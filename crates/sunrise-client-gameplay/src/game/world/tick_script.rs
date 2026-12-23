//! `SUNRISE_TICK_SCRIPT=PATH` (tools/test_wire_stream_parity.py): a server's client plays a tick-indexed script, the one the vanilla client plays in `VanillaTickScript.java`, so the two clients' serverbound streams can be compared tick by tick. The harness writes the scenario to PATH (JSON `{"name", "ticks", "steps": {"TICK": [LINE...]}}`, LINE a sunrise-ctl line: `key w down`, `mouse left click`, `look 90 0`, or one of the script's own: `click-slot`, `mouse-move`, `menu-button`, `select-trade`, `beacon`, `open-stats`, `close`), then creates PATH with the extension `go`. From the next client tick the script plays: its first tick sends `/wire-mark`, which marks it in the capture, then each tick's lines act before the tick runs, as a player's input in the frame before it; when its ticks have run, the client writes the scenario's name to PATH with the extension `done`.
use super::event_loop::EventLoopCtl;
use crate::game::ClientGame;
pub(in crate::game) use sunrise_client_gameplay::tick_script::{TickScript, parse};

impl ClientGame<'_> {
    /// Before a client tick: start the scenario the harness handed over, or play this tick's lines.
    pub(in crate::game::client_side) fn tick_script_step(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        event_loop: &dyn EventLoopCtl,
    ) {
        let Some(path) = self
            .client
            .tick_script
            .path()
            .map(std::path::Path::to_path_buf)
        else {
            return;
        };
        if !self.client.tick_script.playing() {
            let go = path.with_extension("go");
            if self.client.remote.is_none() || !go.exists() {
                return;
            }
            let _ = std::fs::remove_file(&go);
            let Some(script) = std::fs::read_to_string(&path).ok().and_then(|t| parse(&t)) else {
                Self::fail_tick_script(&path, "parse", "not a scenario");
                return;
            };
            self.client.tick_script.start(script);
            let mark = self
                .client
                .tick_script
                .id()
                .map_or_else(|| "wire-mark".to_owned(), |id| format!("wire-mark {id}"));
            if self.chat_abilities().allows("/wire-mark") {
                let _ = self.send_server_command(lp, &mark);
            }
        }
        let Some((lines, finished)) = self.client.tick_script.advance() else {
            return;
        };
        // One menu session per tick, so a quick craft keeps its state from start to end.
        let mut clicks = Vec::new();
        for line in lines {
            let result = match sunrise_client_gameplay::tick_script::click(&line) {
                Some(Some(click)) => {
                    clicks.push(click);
                    continue;
                }
                Some(None) => Err("click-slot argument is out of range".to_owned()),
                None => {
                    // A beacon's payment click goes before its confirm.
                    self.tick_script_clicks(lp, &mut clicks)
                        .and_then(|()| self.tick_script_line(lp, event_loop, &line))
                }
            };
            if let Err(why) = result {
                Self::fail_tick_script(&path, &line, why);
                self.client.tick_script.finish();
                return;
            }
        }
        if let Err(why) = self.tick_script_clicks(lp, &mut clicks) {
            Self::fail_tick_script(&path, "click-slot batch", why);
            self.client.tick_script.finish();
            return;
        }
        if let Some(name) = finished {
            self.client.tick_script.finish();
            let _ = std::fs::write(path.with_extension("done"), name);
        }
    }
}

impl ClientGame<'_> {
    /// A scenario's step failed: report it to the harness instead of playing on as if the line had acted.
    fn fail_tick_script(path: &std::path::Path, line: &str, why: impl std::fmt::Display) {
        log::error!("Sunrise: tick script line `{line}` failed: {why}");
        let _ = std::fs::write(path.with_extension("error"), format!("{line}: {why}\n"));
    }

    /// `click-slot` lines without a renderer, where sunrise-ctl's version needs the slot drawn. The script's slots are the menu's own (-999 outside it), which `remote_menu_ops` takes as game slots, so they are mapped first; one batch per tick.
    fn tick_script_clicks(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        clicks: &mut Vec<(i16, i32, sunrise_sim::menu::Input)>,
    ) -> Result<(), String> {
        if clicks.is_empty() {
            return Ok(());
        }
        let menu = self.remote_menu().1;
        let mut ops = Vec::with_capacity(clicks.len());
        for (slot, button, input) in clicks.drain(..) {
            if slot == -999 {
                ops.push((None, button, input));
                continue;
            }
            if slot < 0 {
                return Err(format!(
                    "click-slot {slot} is outside the menu only as -999"
                ));
            }
            let Some(internal) =
                sunrise_gameplay_common::game::inventory_screen_slot(&menu, i32::from(slot))
            else {
                return Err(format!("the open menu {menu} has no slot {slot}"));
            };
            ops.push((Some(internal), button, input));
        }
        if !self.remote_menu_ops(lp, &ops) {
            return Err(format!("the open menu {menu} could not submit {ops:?}"));
        }
        Ok(())
    }

    /// The script's own lines, which a player does on a screen sunrise-ctl can't reach headless.
    fn tick_script_line(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        event_loop: &dyn EventLoopCtl,
        line: &str,
    ) -> Result<(), String> {
        let trimmed = line.trim();
        if trimmed == "mouse-move" || trimmed.starts_with("mouse-move ") {
            let Some((dx, dy)) = sunrise_client_gameplay::tick_script::mouse_move(line) else {
                return Err("mouse-move takes DX DY".into());
            };
            self.client.mouse.add_motion(dx, dy);
            self.client.agent_pointer = true;
            return Ok(());
        }
        if trimmed == "menu-button" || trimmed.starts_with("menu-button ") {
            let button = trimmed
                .strip_prefix("menu-button ")
                .and_then(|n| n.trim().parse::<i32>().ok())
                .ok_or("menu-button takes N")?;
            let mut taken = false;
            let handled = {
                let flag = &mut taken;
                self.menu_session(lp, |menu, env, _| {
                    *flag = menu.button(env, button);
                    Some(*flag)
                })
            };
            if !handled {
                return Err(format!("menu-button {button}: no modelled menu is open"));
            }
            if !taken {
                return Err(format!(
                    "menu-button {button}: the open menu took no such button"
                ));
            }
            self.remote_station_button(lp, button);
            return Ok(());
        }
        if trimmed == "select-trade" || trimmed.starts_with("select-trade ") {
            let n = trimmed
                .strip_prefix("select-trade ")
                .and_then(|n| n.trim().parse::<usize>().ok())
                .ok_or("select-trade takes N")?;
            let Some(merchant) = lp
                .common
                .pl
                .station
                .as_ref()
                .and_then(|s| s.merchant.as_ref())
            else {
                return Err("select-trade: no merchant screen is open".into());
            };
            if n >= merchant.session.offers.len() {
                return Err(format!(
                    "select-trade {n}: the merchant has {} offers",
                    merchant.session.offers.len()
                ));
            }
            self.try_move_items(lp, n);
            return Ok(());
        }
        if trimmed == "beacon" || trimmed.starts_with("beacon ") {
            let effect = trimmed
                .strip_prefix("beacon ")
                .map(str::trim)
                .filter(|e| !e.is_empty())
                .ok_or("beacon takes EFFECT")?;
            let open = lp
                .common
                .pl
                .station
                .as_ref()
                .is_some_and(|s| s.kind == super::stations::Kind::Beacon);
            if !open {
                return Err("beacon: no beacon screen is open".into());
            }
            let Some(i) = super::beacon::EFFECTS.iter().position(|e| e.0 == effect) else {
                return Err(format!("beacon {effect}: not a beacon power"));
            };
            self.confirm_beacon(lp, [Some(i), None]);
            self.close_beacon_screen(lp);
            return Ok(());
        }
        match trimmed {
            "open-stats" => {
                if !matches!(
                    self.client.screen,
                    super::Screen::Playing | super::Screen::Paused
                ) {
                    return Err(format!(
                        "open-stats: cannot open statistics from {:?}",
                        self.client.screen
                    ));
                }
                self.open_stats(lp);
                if self.client.screen != super::Screen::Stats {
                    return Err("open-stats: the statistics screen did not open".into());
                }
                Ok(())
            }
            // The open screen's `onClose()`; sunrise-ctl's `close` sends a container close whatever is open.
            "close" => {
                if !self.close_screen(lp) {
                    return Err("close: no closable screen is open".into());
                }
                Ok(())
            }
            _ => {
                let (reply, _) = std::sync::mpsc::channel();
                self.control_command(lp, line, &reply, event_loop)
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            }
        }
    }
}
