//! World clocks shared by server and client.
use sunrise_gameplay_common::world_clock::{END_CLOCK, OVERWORLD_CLOCK, WorldClock};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ClockId(u32);

impl ClockId {
    pub const OVERWORLD: ClockId = ClockId(0);
    pub const END: ClockId = ClockId(1);
    /// Sentinel for a level whose dimension type declares no default clock.
    pub const NONE: ClockId = ClockId(u32::MAX);

    #[inline(always)]
    fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Clone, Debug)]
pub struct ClockSlot {
    name: Box<str>,
    total: i64,
    clock: WorldClock,
}

/// `ServerClockManager`: every clock the world has met, by stable id; no clock is "active".
#[derive(Clone, Debug)]
pub struct WorldClocks {
    slots: Vec<ClockSlot>,
    by_name: Vec<(Box<str>, ClockId)>,
    epoch: u64,
    layout: u64,
}

impl Default for WorldClocks {
    fn default() -> Self {
        let overworld: Box<str> = Box::from(OVERWORLD_CLOCK);
        let end: Box<str> = Box::from(END_CLOCK);
        let clocks = Self {
            slots: vec![
                ClockSlot {
                    name: overworld.clone(),
                    total: 1000,
                    clock: WorldClock::default(),
                },
                ClockSlot {
                    name: end.clone(),
                    total: 0,
                    clock: WorldClock::default(),
                },
            ],
            by_name: vec![(overworld, ClockId::OVERWORLD), (end, ClockId::END)],
            epoch: 0,
            layout: 0,
        };
        clocks.debug_assert_invariants();
        clocks
    }
}

impl WorldClocks {
    fn debug_assert_invariants(&self) {
        debug_assert!(self.slots.len() >= 2);
        debug_assert_eq!(
            self.slots[ClockId::OVERWORLD.index()].name.as_ref(),
            OVERWORLD_CLOCK
        );
        debug_assert_eq!(self.slots[ClockId::END.index()].name.as_ref(), END_CLOCK);
        debug_assert_eq!(self.by_name.len(), self.slots.len());
        debug_assert!(self.by_name.windows(2).all(|w| w[0].0 < w[1].0));
        debug_assert!(self.by_name.iter().all(|(name, id)| {
            self.slots
                .get(id.index())
                .is_some_and(|slot| slot.name == *name)
        }));
    }

    #[inline]
    pub fn resolve(&self, name: &str) -> Option<ClockId> {
        if name == OVERWORLD_CLOCK {
            return Some(ClockId::OVERWORLD);
        }
        if name == END_CLOCK {
            return Some(ClockId::END);
        }
        self.by_name
            .binary_search_by(|(n, _)| n.as_ref().cmp(name))
            .ok()
            .map(|i| self.by_name[i].1)
    }

    #[inline]
    pub fn name(&self, id: ClockId) -> &str {
        &self.slots[id.index()].name
    }

    #[inline(always)]
    pub fn total(&self, id: ClockId) -> i64 {
        self.slots.get(id.index()).map_or(0, |slot| slot.total)
    }

    #[inline]
    pub fn total_by_name(&self, name: &str) -> Option<i64> {
        self.resolve(name).map(|id| self.total(id))
    }

    /// `setTotalTicks`/`addTicks` total write; callers reset `state_mut(id).partial` for `time set` only.
    pub fn set_total(&mut self, id: ClockId, total: i64) {
        let Some(slot) = self.slots.get_mut(id.index()) else {
            return;
        };
        slot.total = total;
        self.epoch = self.epoch.wrapping_add(1);
        self.debug_assert_invariants();
    }

    #[inline]
    pub fn state(&self, id: ClockId) -> &WorldClock {
        &self.slots[id.index()].clock
    }

    pub fn state_mut(&mut self, id: ClockId) -> &mut WorldClock {
        self.epoch = self.epoch.wrapping_add(1);
        self.debug_assert_invariants();
        &mut self.slots[id.index()].clock
    }

    fn ensure_one(&mut self, name: &str) -> ClockId {
        if name == OVERWORLD_CLOCK {
            return ClockId::OVERWORLD;
        }
        if name == END_CLOCK {
            return ClockId::END;
        }
        match self.by_name.binary_search_by(|(n, _)| n.as_ref().cmp(name)) {
            Ok(i) => self.by_name[i].1,
            Err(pos) => {
                let id = ClockId(u32::try_from(self.slots.len()).expect("world clock id overflow"));
                let owned: Box<str> = Box::from(name);
                self.slots.push(ClockSlot {
                    name: owned.clone(),
                    total: 0,
                    clock: WorldClock::default(),
                });
                self.by_name.insert(pos, (owned, id));
                self.epoch = self.epoch.wrapping_add(1);
                self.layout = self.layout.wrapping_add(1);
                id
            }
        }
    }

    /// Appends a default slot (total 0) for each unknown name; never reorders or removes.
    pub fn ensure<'n>(&mut self, names: impl IntoIterator<Item = &'n str>) {
        for name in names {
            if !name.is_empty() {
                self.ensure_one(name);
            }
        }
        self.debug_assert_invariants();
    }

    /// The level's clock for a dimension type's `default_clock` (None -> OVERWORLD), appending it if unknown.
    pub fn clock_for(&mut self, default_clock: Option<&str>) -> ClockId {
        let id = match default_clock {
            Some(name) if !name.is_empty() => self.ensure_one(name),
            _ => ClockId::OVERWORLD,
        };
        self.debug_assert_invariants();
        id
    }

    /// `ServerClockManager.tick`: every unpaused slot advances by its rate.
    pub fn advance(&mut self) {
        let mut changed = false;
        for slot in &mut self.slots {
            if slot.clock.paused {
                continue;
            }
            slot.clock.partial += slot.clock.rate;
            let whole = slot.clock.partial.floor();
            slot.clock.partial -= whole;
            slot.total += whole as i64;
            changed = true;
        }
        if changed {
            self.epoch = self.epoch.wrapping_add(1);
        }
        self.debug_assert_invariants();
    }

    /// Name order (`by_name`), for save and hub sync.
    pub fn iter(&self) -> impl Iterator<Item = (ClockId, &str, i64, &WorldClock)> + '_ {
        self.by_name.iter().map(|(_, id)| {
            let slot = &self.slots[id.index()];
            (*id, slot.name.as_ref(), slot.total, &slot.clock)
        })
    }

    #[inline]
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    #[inline]
    pub fn layout(&self) -> u64 {
        self.layout
    }

    /// Every clock's total by name: one map per call, as `loot_clock_ticks` builds today.
    pub fn to_map(&self) -> std::collections::BTreeMap<String, i64> {
        self.slots
            .iter()
            .map(|slot| (slot.name.as_ref().to_owned(), slot.total))
            .collect()
    }

    /// The canonical totals a loot roll reads (I-CLK.1), one per layout clock; never the wire snapshot.
    pub fn loot_values(&self) -> sunrise_world::clock_layout::ClockValues {
        use sunrise_world::clock_layout::{ClockLayout, ClockValues};
        let layout = ClockLayout::new(self.slots.iter().skip(2).map(|slot| slot.name.clone()));
        let mut totals = vec![0; layout.len()];
        for slot in &self.slots {
            if let Some(id) = layout.resolve(&slot.name) {
                totals[id.index()] = slot.total;
            }
        }
        ClockValues::new(layout, totals.into()).expect("one total per layout clock")
    }

    /// World-open load: default states for every slot, custom totals 0, OVERWORLD/END totals kept, ids kept.
    pub fn reset_states_for_load(&mut self) {
        for (idx, slot) in self.slots.iter_mut().enumerate() {
            slot.clock = WorldClock::default();
            if idx >= 2 {
                slot.total = 0;
            }
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.debug_assert_invariants();
    }
}

impl crate::game::CommonGame<'_> {
    #[inline]
    pub fn day_time(&self, lv: &crate::game::CommonLevel) -> i64 {
        self.ui.clocks.total(lv.clock())
    }

    #[inline]
    pub fn set_day_time(&mut self, lv: &crate::game::CommonLevel, total: i64) {
        self.ui.clocks.set_total(lv.clock(), total);
    }

    /// Ensures slots for registry clocks, mod clock declarations, and loaded dimension defaults.
    pub fn ensure_known_clocks(&mut self) {
        let mod_clocks = mod_api::__private::world_clock_declarations();
        let dim_clocks: Vec<&'static str> = crate::game::Dim::all()
            .into_iter()
            .filter_map(|dim| self.dimension_type_of(dim).default_clock.as_deref())
            .collect();
        let reg_clocks = &self.ui.registries.clocks;
        self.ui.clocks.ensure(
            reg_clocks
                .iter()
                .map(String::as_str)
                .chain(mod_clocks.iter().map(String::as_str))
                .chain(dim_clocks),
        );
    }
}

pub trait ClocksGameExt1<'__sg>: crate::game::SideGame<'__sg> {
    fn sync_hub_clocks(&mut self, lp: &mut crate::game::Turn<Self::TurnSide>) {
        self.side_sync_hub_clocks(lp);
    }
}
impl<'__sg, G: crate::game::SideGame<'__sg>> ClocksGameExt1<'__sg> for G {}

use crate::game::side_ops::presentation::PresentationSideGameExt as _;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_has_builtin_slots_and_totals() {
        let clocks = WorldClocks::default();
        assert_eq!(clocks.resolve(OVERWORLD_CLOCK), Some(ClockId::OVERWORLD));
        assert_eq!(clocks.resolve(END_CLOCK), Some(ClockId::END));
        assert_eq!(clocks.name(ClockId::OVERWORLD), OVERWORLD_CLOCK);
        assert_eq!(clocks.name(ClockId::END), END_CLOCK);
        assert_eq!(clocks.total(ClockId::OVERWORLD), 1000);
        assert_eq!(clocks.total(ClockId::END), 0);
        assert_eq!(clocks.total_by_name(OVERWORLD_CLOCK), Some(1000));
        assert_eq!(clocks.total_by_name(END_CLOCK), Some(0));
        assert_eq!(clocks.total_by_name("demo:missing"), None);
    }

    #[test]
    fn ensure_and_clock_for_preserve_stable_ids_and_sorted_iter() {
        let mut clocks = WorldClocks::default();
        let layout0 = clocks.layout();
        let zeta = clocks.clock_for(Some("demo:zeta"));
        let alpha = clocks.clock_for(Some("demo:alpha"));
        assert_eq!(clocks.clock_for(None), ClockId::OVERWORLD);
        assert_eq!(clocks.clock_for(Some(END_CLOCK)), ClockId::END);
        assert_eq!(clocks.layout(), layout0 + 2);
        clocks.ensure(["demo:alpha", "demo:zeta", OVERWORLD_CLOCK, "demo:mid"]);
        assert_eq!(clocks.layout(), layout0 + 3);
        assert_eq!(clocks.resolve("demo:zeta"), Some(zeta));
        assert_eq!(clocks.resolve("demo:alpha"), Some(alpha));
        let names: Vec<&str> = clocks.iter().map(|(_, name, _, _)| name).collect();
        assert_eq!(
            names,
            vec![
                "demo:alpha",
                "demo:mid",
                "demo:zeta",
                OVERWORLD_CLOCK,
                END_CLOCK,
            ]
        );
    }

    #[test]
    fn advance_ticks_unpaused_slots_and_skips_paused() {
        let mut clocks = WorldClocks::default();
        let custom = clocks.clock_for(Some("demo:half"));
        clocks.state_mut(custom).rate = 0.5;
        clocks.state_mut(ClockId::END).paused = true;
        clocks.advance();
        assert_eq!(clocks.total(ClockId::OVERWORLD), 1001);
        assert_eq!(clocks.total(ClockId::END), 0);
        assert_eq!(clocks.total(custom), 0);
        assert_eq!(clocks.state(custom).partial.to_bits(), 0.5_f32.to_bits());
        clocks.advance();
        assert_eq!(clocks.total(ClockId::OVERWORLD), 1002);
        assert_eq!(clocks.total(ClockId::END), 0);
        assert_eq!(clocks.total(custom), 1);
        assert_eq!(clocks.state(custom).partial.to_bits(), 0.0_f32.to_bits());
    }

    #[test]
    fn reset_states_for_load_keeps_builtin_totals_and_ids() {
        let mut clocks = WorldClocks::default();
        let custom = clocks.clock_for(Some("demo:moon"));
        clocks.set_total(ClockId::OVERWORLD, 4200);
        clocks.set_total(ClockId::END, 777);
        clocks.set_total(custom, 99);
        clocks.state_mut(ClockId::OVERWORLD).paused = true;
        clocks.state_mut(custom).rate = 2.0;
        clocks.reset_states_for_load();
        assert_eq!(clocks.resolve("demo:moon"), Some(custom));
        assert_eq!(clocks.total(ClockId::OVERWORLD), 4200);
        assert_eq!(clocks.total(ClockId::END), 777);
        assert_eq!(clocks.total(custom), 0);
        assert!(!clocks.state(ClockId::OVERWORLD).paused);
        assert_eq!(clocks.state(custom).rate.to_bits(), 1.0_f32.to_bits());
        let map = clocks.to_map();
        assert_eq!(map.get(OVERWORLD_CLOCK), Some(&4200));
        assert_eq!(map.get(END_CLOCK), Some(&777));
        assert_eq!(map.get("demo:moon"), Some(&0));
    }
}
