use sunrise_gameplay::world_clock::WorldClock;
use sunrise_gameplay_common::game::clocks::{ClockId, ClocksGameExt1 as _, WorldClocks};

impl crate::game::ServerGame<'_> {
    /// Registers `dim`'s hub row and binds its resolved clock so ticked and view-only levels share one owner.
    pub(in crate::game) fn hub_register_level(
        hub: &mut sunrise_sim::lan::hub::Hub,
        clocks: &WorldClocks,
        dim: sunrise_gameplay_common::game::Dim,
        clock: ClockId,
    ) -> sunrise_sim::lan::hub::levels::HubLevelId {
        let id = hub.register_level(sunrise_core::level_key::LevelKey::from_interned_id(
            dim.id(),
        ));
        hub.set_level_clock(
            id,
            (clock != ClockId::OVERWORLD).then(|| clocks.name(clock)),
        );
        id
    }

    pub(in crate::game) fn server_sync_hub_clocks(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        let Some(host) = self.server.lan.as_mut() else {
            return;
        };
        let common = &self.common;
        let clocks = &common.ui.clocks;
        let level_clock = lp.common.lv.clock();
        let advancing = common
            .ui
            .rules
            .bool_at(sunrise_game_data::gamerules::vanilla::ADVANCE_TIME);
        let guest_rate = |state: &WorldClock| {
            if advancing && !state.paused {
                state.rate
            } else {
                0.0
            }
        };
        host.hub.overworld_day = clocks.total(ClockId::OVERWORLD);
        for (id, name, total, state) in clocks.iter() {
            if id != ClockId::OVERWORLD {
                host.hub.set_clock_state(name, total, guest_rate(state));
            }
        }
        host.hub.set_level_clock(
            lp.lv.hub_level(),
            (level_clock != ClockId::OVERWORLD).then(|| clocks.name(level_clock)),
        );
    }

    pub(in crate::game) fn load_world_clocks(
        &mut self,
        _lp: &mut crate::game::server_side::ServerTurn,
    ) {
        self.common.ui.clocks.reset_states_for_load();
        self.common
            .ui
            .clocks
            .set_total(ClockId::OVERWORLD, self.common.level.day_time);
        self.common.ui.clocks.set_total(
            ClockId::END,
            self.common
                .level
                .end_clock
                .unwrap_or(self.common.level.time),
        );
        if let Ok(bytes) = std::fs::read(
            self.server
                .world_root
                .join("data/minecraft/world_clocks.dat"),
        ) && let Ok(raw) = sunrise_world::compression::Compression::Gzip.decode(&bytes, 1 << 20)
            && let Ok((root, _)) =
                sunrise_core::nbt::read_named(&raw, sunrise_core::nbt::Limits::default())
            && let Some(sunrise_core::nbt::Tag::Compound(clocks)) = root.tag.get("data")
        {
            use sunrise_core::nbt::Tag;
            // Built-in totals were already applied through `level.dat`'s decode.
            for (name, c) in clocks {
                let mut state = WorldClock::default();
                if let Some(Tag::Float(r)) = c.get("rate") {
                    state.rate = f32::from_bits(*r);
                }
                if let Some(Tag::Float(p)) = c.get("partial_tick") {
                    state.partial = f32::from_bits(*p);
                }
                if let Some(Tag::Byte(p)) = c.get("paused") {
                    state.paused = *p != 0;
                }
                let total = match c.get("total_ticks") {
                    Some(Tag::Long(t)) => *t,
                    _ => 0,
                };
                let name = name.to_string_lossy();
                self.common.ui.clocks.ensure([name.as_str()]);
                if let Some(id) = self.common.ui.clocks.resolve(&name) {
                    *self.common.ui.clocks.state_mut(id) = state;
                    if id != ClockId::OVERWORLD && id != ClockId::END {
                        self.common.ui.clocks.set_total(id, total);
                    }
                }
            }
        }
        self.common.ensure_known_clocks();
    }

    /// Save the clock beside level.dat (Level.write saves the game rules).
    pub fn save_world_state(&mut self, _lp: &mut crate::game::server_side::ServerTurn) {
        if self.server.world_root.as_os_str().is_empty() {
            return;
        }
        use sunrise_core::nbt::Tag;
        let path = self
            .server
            .world_root
            .join("data/minecraft/world_clocks.dat");
        let existing = sunrise_sim::save::read_dat(&path);
        let mut data = match existing.as_ref().and_then(|r| r.get("data")) {
            Some(d @ Tag::Compound(_)) => d.clone(),
            _ => Tag::Compound(Default::default()),
        };
        for (_, name, total, c) in self.common.ui.clocks.iter() {
            let mut clock = match data.get(name) {
                Some(c @ Tag::Compound(_)) => c.clone(),
                _ => Tag::Compound(Default::default()),
            };
            if let Tag::Compound(map) = &mut clock {
                map.insert("total_ticks".into(), Tag::Long(total));
                for (key, value, default) in [
                    (
                        "partial_tick",
                        Tag::Float(c.partial.to_bits()),
                        c.partial == 0.0,
                    ),
                    ("rate", Tag::Float(c.rate.to_bits()), c.rate == 1.0),
                    ("paused", Tag::Byte(i8::from(c.paused)), !c.paused),
                ] {
                    if default {
                        map.remove(&key.into());
                    } else {
                        map.insert(key.into(), value);
                    }
                }
            }
            if let Tag::Compound(map) = &mut data {
                map.insert(name.into(), clock);
            }
        }
        let root = Tag::compound([
            ("data", data),
            ("DataVersion", Tag::Int(sunrise_world::DATA_VERSION)),
        ]);
        if let Err(e) = sunrise_sim::save::write_dat(&path, root) {
            log::warn!("the world clocks were not written: {e}");
        }
    }

    pub(in crate::game) fn write_level_dat_clocks(
        &mut self,
        _lp: &crate::game::server_side::ServerTurn,
    ) {
        self.common.level.day_time = self.common.ui.clocks.total(ClockId::OVERWORLD);
        self.common.level.end_clock = Some(self.common.ui.clocks.total(ClockId::END));
    }

    /// Advance every world clock (`ServerClockManager.tick`) when `advance_time` allows it.
    pub fn advance_clock(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        if !self
            .common
            .ui
            .rules
            .bool_at(sunrise_game_data::gamerules::vanilla::ADVANCE_TIME)
        {
            // The rule may have just been turned off: tell the guests the clock stopped.
            self.sync_hub_clocks(lp);
            return;
        }
        self.common.ui.clocks.advance();
        self.sync_hub_clocks(lp);
    }

    /// `ServerClockInstance.packNetworkState`: overworld clock rate sent to clients.
    pub(in crate::game) fn network_clock_rate(&self) -> f32 {
        let overworld = self.common.ui.clocks.state(ClockId::OVERWORLD);
        if self
            .common
            .ui
            .rules
            .bool_at(sunrise_game_data::gamerules::vanilla::ADVANCE_TIME)
            && !overworld.paused
        {
            overworld.rate
        } else {
            0.0
        }
    }
}
