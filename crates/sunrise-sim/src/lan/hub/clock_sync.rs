//! Clock publication: the full time packet, the clock rows every send reads, and the negotiated wire ids (I-CLK.3, I-CLK.4).
use super::*;
use sunrise_world::clock_layout::{ClockId, ClockLayout};

const WORLD_CLOCK: &str = "minecraft:world_clock";

/// A level's clock binding is a layout id; `None` is a level whose dimension type declares no clock.
pub type ClockBinding = Option<ClockId>;

/// Every layout clock's negotiated `minecraft:world_clock` id; only the Overworld's is mandatory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClockWireMap {
    layout: u64,
    wire: Box<[Option<i32>]>,
    overworld: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClockPublishError {
    MissingOverworld,
    UnboundWire(Box<str>),
    LayoutMismatch { expected: u64, got: u64 },
}

impl ClockWireMap {
    /// Resolves every layout clock against the negotiated `minecraft:world_clock` registry.
    pub fn resolve(layout: &ClockLayout, sync: &SyncData) -> Result<Self, ClockPublishError> {
        let overworld = sync
            .id(WORLD_CLOCK, layout.name(ClockId::OVERWORLD))
            .ok_or(ClockPublishError::MissingOverworld)?;
        Ok(Self {
            layout: layout.id(),
            wire: layout
                .ids()
                .map(|id| sync.id(WORLD_CLOCK, layout.name(id)))
                .collect(),
            overworld,
        })
    }

    #[inline]
    pub fn wire(&self, id: ClockId) -> Option<i32> {
        self.wire.get(id.index()).copied().flatten()
    }

    #[inline]
    pub fn overworld(&self) -> i32 {
        self.overworld
    }

    pub fn layout(&self) -> u64 {
        self.layout
    }
}

/// Why a replacement registry kept the negotiated clock ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockRemapRefused {
    WireIdsChanged,
    MissingOverworld,
}

/// Everything a published snapshot depends on; an unchanged key publishes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockSyncKey {
    pub hub: levels::HubIdentity,
    pub world: u64,
    pub layout: u64,
    pub clocks: u64,
    pub advance_time: bool,
    pub wire: u64,
}

/// The clock rows of the last publication, in wire-id order; game time is never stored here.
#[derive(Default)]
pub struct ClockWireSnapshot {
    key: Option<ClockSyncKey>,
    map: Option<ClockWireMap>,
    names: Vec<Box<str>>,
    rows: Vec<play::ClockState>,
    overworld_row: Option<usize>,
}

impl ClockWireSnapshot {
    pub fn map(&self) -> Option<&ClockWireMap> {
        self.map.as_ref()
    }

    /// The layout name of `id` as last published, for refusals.
    pub(super) fn name_of(&self, id: ClockId) -> Option<&str> {
        self.names.get(id.index()).map(|name| &**name)
    }

    /// Whether `new` negotiates the same clock ids as the live map; the live map is kept either way.
    pub(super) fn check_remap(&self, new: &SyncData) -> Result<(), ClockRemapRefused> {
        let Some(map) = &self.map else {
            return Ok(());
        };
        let Some(overworld) = self
            .names
            .first()
            .and_then(|name| new.id(WORLD_CLOCK, name))
        else {
            return Err(ClockRemapRefused::MissingOverworld);
        };
        let same = overworld == map.overworld
            && self.names.len() == map.wire.len()
            && self
                .names
                .iter()
                .zip(map.wire.iter())
                .all(|(name, &wire)| new.id(WORLD_CLOCK, name) == wire);
        if same {
            Ok(())
        } else {
            Err(ClockRemapRefused::WireIdsChanged)
        }
    }
}

impl Hub {
    /// Rewrites the clock rows in place from `fill(id) = (total, partial, rate)`; publishes nothing on any error.
    pub fn publish_clocks(
        &mut self,
        key: ClockSyncKey,
        layout: &ClockLayout,
        fill: impl Fn(ClockId) -> (i64, f32, f32),
    ) -> Result<bool, ClockPublishError> {
        if key.hub != self.identity() || key.layout != layout.id() {
            return Err(ClockPublishError::LayoutMismatch {
                expected: layout.id(),
                got: key.layout,
            });
        }
        let snapshot = &mut self.clocks;
        let fresh_map = match &snapshot.map {
            Some(map) if map.layout == layout.id() => None,
            _ => Some(ClockWireMap::resolve(layout, &self.sync)?),
        };
        if fresh_map.is_none() && snapshot.key == Some(key) {
            return Ok(false);
        }
        if let Some(map) = fresh_map {
            snapshot.names = layout.ids().map(|id| Box::from(layout.name(id))).collect();
            snapshot.rows = Vec::with_capacity(layout.len());
            snapshot.map = Some(map);
        }
        let map = snapshot.map.as_ref().expect("a map was resolved above");
        snapshot.rows.clear();
        for id in layout.ids() {
            let Some(clock) = map.wire(id) else {
                continue;
            };
            let (total_ticks, partial_tick, rate) = fill(id);
            snapshot.rows.push(play::ClockState {
                clock,
                total_ticks,
                partial_tick,
                rate,
            });
        }
        snapshot.rows.sort_unstable_by_key(|row| row.clock);
        snapshot.overworld_row = snapshot
            .rows
            .binary_search_by_key(&map.overworld, |row| row.clock)
            .ok();
        snapshot.key = Some(key);
        Ok(true)
    }

    #[allow(dead_code)]
    pub(in crate::lan) fn clock_rows(&self) -> &[play::ClockState] {
        &self.clocks.rows
    }

    #[allow(dead_code)]
    pub(in crate::lan) fn clock_row(&self, id: ClockId) -> Option<&play::ClockState> {
        let snapshot = &self.clocks;
        if id == ClockId::OVERWORLD {
            return snapshot.overworld_row.and_then(|at| snapshot.rows.get(at));
        }
        let wire = snapshot.map.as_ref()?.wire(id)?;
        let at = snapshot
            .rows
            .binary_search_by_key(&wire, |row| row.clock)
            .ok()?;
        snapshot.rows.get(at)
    }

    /// PlayerList.sendLevelInfo; `load_start` false holds back
    /// LEVEL_CHUNKS_LOAD_START for a player who has no position yet
    /// ([`Self::land`] sends it).
    pub(in crate::lan) fn send_level_info(
        &mut self,
        i: usize,
        ctx: &TickCtx,
        load_start: bool,
        viewed_weather: Option<weather::State>,
    ) {
        let spawn = ctx.spawn;
        let g = &self.guests[i];
        if self.sync_attachments {
            queue_snapshots(
                &mut self.attachment_snapshots,
                g.uuid,
                [Holder::Level, Holder::Player(g.uuid)],
            );
        }
        g.send(&C::InitializeBorder(crate::lan::border::initialize(
            ctx.border,
        )));
        g.send(&self.time_packet(ctx.game_time, ctx.clock_rate));
        g.send(&self.default_spawn(spawn, ctx.spawn_angle, ctx.spawn_dimension));
        let weather = weather::state(ctx.world, &g.dimension);
        if let Some(previous) = viewed_weather {
            // Unlike a fresh ClientLevel, a promoted view may still hold the old strengths.
            weather::send_updates(Some(previous), weather, |packet| g.send(packet));
        } else if weather.0 {
            // PlayerList uses the getters for a fresh world, including thunder scaled by rain.
            let (rain, thunder) = ctx.world.weather.levels(1.0);
            weather::send_updates(None, (true, rain, thunder), |packet| g.send(packet));
        }
        if load_start {
            g.send(&C::GameEvent(play::GameEvent {
                event: game_event::LEVEL_CHUNKS_LOAD_START,
                param: 0.0,
            }));
        }
        // TickRateManager.updateJoiningPlayer.
        g.send(&ticking_state(ctx.tick_rate, ctx.tick_frozen));
        g.send(&C::TickingStep(play::TickingStep {
            steps: ctx.tick_steps.remaining,
        }));
    }

    /// ServerClockManager.createFullSyncPacket: every clock, each with its own total and rate
    /// (the Overworld's and every other clock from `set_clock_state`). Clocks do not advance
    /// without the advance_time rule.
    pub(in crate::lan) fn time_packet(&self, game_time: i64, rate: f32) -> C {
        let overworld = self
            .sync
            .id("minecraft:world_clock", "minecraft:overworld")
            .unwrap_or(0);
        C::SetTime(play::SetTime {
            game_time,
            clocks: self
                .clock_ids
                .iter()
                .map(|&id| {
                    if id == overworld {
                        play::ClockState {
                            clock: id,
                            total_ticks: self.overworld_day,
                            partial_tick: 0.0,
                            rate,
                        }
                    } else {
                        let (total_ticks, rate) =
                            self.clock_states.get(&id).copied().unwrap_or((0, 0.0));
                        play::ClockState {
                            clock: id,
                            total_ticks,
                            partial_tick: 0.0,
                            rate,
                        }
                    }
                })
                .collect(),
        })
    }

    /// The total of `clock` (a `minecraft:world_clock` id) and the rate its guests see, 0 while it
    /// is paused or `advance_time` is off, for the full time packet. A clock no client was sent
    /// is not kept.
    pub fn set_clock_state(&mut self, clock: &str, total: i64, rate: f32) {
        if let Some(id) = self.sync.id("minecraft:world_clock", clock) {
            self.clock_states.insert(id, (total, rate));
        }
    }
}
