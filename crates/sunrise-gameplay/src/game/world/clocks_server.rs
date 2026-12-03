use super::chat_common::OVERWORLD_CLOCK;

impl crate::game::ServerGame<'_> {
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
        let is_builtin = |name: &str| name == OVERWORLD_CLOCK || name == "minecraft:the_end";
        let mod_clocks = mod_api::__private::world_clock_declarations();
        let builtin_only = is_builtin(self.common.active_clock())
            && self.common.ui.command_clocks.keys().all(|k| is_builtin(k))
            && self
                .common
                .ui
                .registries
                .clocks
                .iter()
                .all(|k| is_builtin(k))
            && mod_clocks.is_empty();
        if builtin_only {
            let order = if self
                .common
                .ui
                .command_clocks
                .keys()
                .next()
                .map(String::as_str)
                == Some("minecraft:the_end")
            {
                ["minecraft:the_end", OVERWORLD_CLOCK]
            } else {
                [OVERWORLD_CLOCK, "minecraft:the_end"]
            };
            for name in order {
                let state = self.common.command_clock_state(name);
                if state.paused {
                    continue;
                }
                state.partial += state.rate;
                let whole = state.partial.floor();
                state.partial -= whole;
                let total = self.common.command_clock_time(&lp.common, name) + whole as i64;
                self.common
                    .set_command_clock_time(&mut lp.common, name, total);
            }
            self.sync_hub_clocks(lp);
            return;
        }
        let mut names: Vec<String> = self.common.ui.command_clocks.keys().cloned().collect();
        let active = self.common.active_clock().to_owned();
        // ServerClockManager.init holds every `minecraft:world_clock` entry, including mod clocks.
        for name in [
            OVERWORLD_CLOCK.to_owned(),
            "minecraft:the_end".to_owned(),
            active,
        ]
        .into_iter()
        .chain(self.common.ui.registries.clocks.iter().cloned())
        .chain(mod_clocks)
        {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        for name in names {
            let state = self.common.command_clock_state(&name);
            if state.paused {
                continue;
            }
            state.partial += state.rate;
            let whole = state.partial.floor();
            state.partial -= whole;
            let total = self.common.command_clock_time(&lp.common, &name) + whole as i64;
            self.common
                .set_command_clock_time(&mut lp.common, &name, total);
        }
        self.sync_hub_clocks(lp);
    }
    /// `ServerClockInstance.packNetworkState`: overworld clock rate sent to clients.
    pub(in crate::game) fn network_clock_rate(&self) -> f32 {
        if self
            .common
            .ui
            .rules
            .bool_at(sunrise_game_data::gamerules::vanilla::ADVANCE_TIME)
            && !self.common.ui.clock.paused
        {
            self.common.ui.clock.rate
        } else {
            0.0
        }
    }
}

use sunrise_gameplay_common::game::clocks::ClocksGameExt1 as _;
