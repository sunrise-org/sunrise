use super::chat_common::OVERWORLD_CLOCK;
use sunrise_gameplay::world_clock::WorldClock;

impl crate::game::ServerGame<'_> {
    pub(in crate::game) fn server_sync_hub_clocks(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        if self.server.lan.is_none() {
            return;
        }
        if self
            .common
            .command_clock_state_ref(self.common.active_clock())
            .is_none()
        {
            let active = self.common.active_clock().to_owned();
            self.common.command_clock_state(&active);
        }
        let Some(host) = self.server.lan.as_mut() else {
            return;
        };
        let common = &self.common;
        let active = common.active_clock();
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
        let default_clock = WorldClock::default();
        let rate = guest_rate(
            common
                .command_clock_state_ref(active)
                .unwrap_or(&default_clock),
        );
        if active != "minecraft:the_end" {
            let end_total = common.command_clock_time(&lp.common, "minecraft:the_end");
            host.hub.set_clock_state(
                "minecraft:the_end",
                end_total,
                guest_rate(&common.ui.end_clock),
            );
        }
        for (name, (total, state)) in &common.ui.command_clocks {
            if name.as_str() != active && name.as_str() != OVERWORLD_CLOCK {
                host.hub.set_clock_state(name, *total, guest_rate(state));
            }
        }
        if active == OVERWORLD_CLOCK {
            host.hub.overworld_day = None;
            host.hub.level_clock = None;
        } else {
            host.hub.overworld_day = Some(common.command_clock_time(&lp.common, OVERWORLD_CLOCK));
            match &mut host.hub.level_clock {
                Some((name, stored_rate)) if name.as_str() == active => *stored_rate = rate,
                slot => *slot = Some((active.to_owned(), rate)),
            }
        }
    }

    pub(in crate::game) fn load_world_clocks(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        self.common.ui.clock = WorldClock::default();
        self.common.ui.end_clock = WorldClock::default();
        self.common.ui.command_clocks.clear();
        self.common.ui.active_clock = OVERWORLD_CLOCK.to_owned();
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
                if name == OVERWORLD_CLOCK {
                    self.common.ui.clock = state;
                } else if name == "minecraft:the_end" {
                    self.common.ui.end_clock = state;
                } else {
                    self.common.ui.command_clocks.insert(name, (total, state));
                }
            }
        }
        // The level the world opens in follows its own default clock; level.dat's day time goes to the table.
        let dim = lp.common.lv.dim();
        lp.common.lv.world.day_time = self.common.switch_clock_for_dim(&mut lp.common, dim);
    }

    /// Save the clock beside level.dat (Level.write saves the game rules).
    pub fn save_world_state(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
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
        let mut clocks: Vec<(String, i64, _)> = vec![(
            OVERWORLD_CLOCK.to_owned(),
            self.command_clock_time(&lp.common, OVERWORLD_CLOCK),
            self.ui.clock,
        )];
        clocks.push((
            "minecraft:the_end".to_owned(),
            self.common
                .command_clock_time(&lp.common, "minecraft:the_end"),
            self.common.ui.end_clock,
        ));
        for (name, (_, state)) in &self.common.ui.command_clocks {
            if name != OVERWORLD_CLOCK && name != "minecraft:the_end" {
                clocks.push((
                    name.clone(),
                    self.common.command_clock_time(&lp.common, name),
                    *state,
                ));
            }
        }
        for (name, total, c) in clocks {
            let mut clock = match data.get(&name) {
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
                map.insert(name.as_str().into(), clock);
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
        lp: &crate::game::server_side::ServerTurn,
    ) {
        // level.dat holds the Overworld clock's total, whichever level is in place.
        self.common.level.day_time = self
            .common
            .command_clock_time(&lp.common, "minecraft:overworld");
        self.common.level.end_clock = Some(lp.common.lv.world.end_clock);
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
