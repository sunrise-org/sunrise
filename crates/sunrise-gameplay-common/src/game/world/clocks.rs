//! World clocks shared by server and client.
use super::chat_common::OVERWORLD_CLOCK;
use sunrise_gameplay_common::world_clock::WorldClock;

impl crate::game::CommonGame<'_> {
    pub fn day_time(&self, lv: &crate::game::CommonLevel) -> i64 {
        lv.world.day_time
    }

    pub fn set_day_time(&mut self, lv: &mut crate::game::CommonLevel, total: i64) {
        lv.world.day_time = total;
    }

    /// The clock `World.day_time` follows (`WorldCommandState::active_clock`).
    pub fn active_clock(&self) -> &str {
        if self.ui.active_clock.is_empty() {
            OVERWORLD_CLOCK
        } else {
            &self.ui.active_clock
        }
    }

    /// `ServerClockManager.getTotalTicks` of `clock`.
    pub fn command_clock_time(&self, lp: &crate::game::CommonTurn, clock: &str) -> i64 {
        if clock == self.active_clock() {
            lp.lv.world.day_time
        } else if clock == "minecraft:the_end" {
            lp.lv.world.end_clock
        } else {
            self.ui.command_clocks.get(clock).map_or(0, |c| c.0)
        }
    }

    pub fn set_command_clock_time(
        &mut self,
        lp: &mut crate::game::CommonTurn,
        clock: &str,
        total: i64,
    ) {
        if clock == "minecraft:the_end" {
            lp.lv.world.end_clock = total;
        }
        if clock == self.active_clock() {
            lp.lv.world.day_time = total;
        } else if let Some(entry) = self.ui.command_clocks.get_mut(clock) {
            entry.0 = total;
        } else {
            self.ui
                .command_clocks
                .insert(clock.to_owned(), (total, WorldClock::default()));
        }
    }

    /// Read-only view of `clock`'s rate and pause state, if initialized.
    pub fn command_clock_state_ref(&self, clock: &str) -> Option<&WorldClock> {
        if clock == OVERWORLD_CLOCK {
            Some(&self.ui.clock)
        } else if clock == "minecraft:the_end" {
            Some(&self.ui.end_clock)
        } else {
            self.ui.command_clocks.get(clock).map(|(_, state)| state)
        }
    }

    /// `ServerClockManager.getInstance`: the rate, partial tick and pause of `clock`.
    pub fn command_clock_state(&mut self, clock: &str) -> &mut WorldClock {
        if clock == OVERWORLD_CLOCK {
            &mut self.ui.clock
        } else if clock == "minecraft:the_end" {
            &mut self.ui.end_clock
        } else {
            &mut self
                .ui
                .command_clocks
                .entry(clock.to_owned())
                .or_default()
                .1
        }
    }

    /// The clock the day time of `dim`'s level follows: its default clock, else the Overworld's.
    pub fn level_clock_name(&self, dim: crate::game::Dim) -> String {
        self.dimension_type_of(dim)
            .default_clock
            .clone()
            .unwrap_or_else(|| OVERWORLD_CLOCK.to_owned())
    }

    /// Makes `to` the clock `World.day_time` follows and returns its new total.
    pub fn switch_clock(&mut self, lp: &mut crate::game::CommonTurn, to: &str) -> i64 {
        if self.active_clock() == to {
            return lp.lv.world.day_time;
        }
        let from = self.active_clock().to_owned();
        let total = lp.lv.world.day_time;
        if from == "minecraft:the_end" {
            lp.lv.world.end_clock = total;
        }
        self.ui.command_clocks.entry(from).or_default().0 = total;
        self.ui.active_clock = to.to_owned();
        if to == "minecraft:the_end" {
            lp.lv.world.end_clock
        } else if let Some(entry) = self.ui.command_clocks.get(to) {
            entry.0
        } else {
            self.ui.command_clocks.entry(to.to_owned()).or_default().0
        }
    }

    /// Makes `dim`'s default clock the active clock without allocating when unchanged.
    pub fn switch_clock_for_dim(
        &mut self,
        lp: &mut crate::game::CommonTurn,
        dim: crate::game::Dim,
    ) -> i64 {
        let target = self
            .dimension_type_of(dim)
            .default_clock
            .as_deref()
            .unwrap_or(OVERWORLD_CLOCK);
        if self.active_clock() == target {
            return lp.lv.world.day_time;
        }
        let owned = target.to_owned();
        self.switch_clock(lp, &owned)
    }
}

pub trait ClocksGameExt1<'__sg>: crate::game::SideGame<'__sg> {
    fn sync_hub_clocks(&mut self, lp: &mut crate::game::Turn<Self::TurnSide>) {
        self.side_sync_hub_clocks(lp);
    }
}
impl<'__sg, G: crate::game::SideGame<'__sg>> ClocksGameExt1<'__sg> for G {}

use crate::game::side_ops::presentation::PresentationSideGameExt as _;
