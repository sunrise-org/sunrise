//! The recording shortcuts, as the engine had them: F3+R starts a repro recording, or stops the
//! running one and writes its bundle; F3+E writes a bundle now, from the running recording or the
//! newest one. Off until the player turns on Recording shortcuts (Options > Mods > Sunrise Agent
//! Control), as the engine's were. The messages are the engine's own (`sunrise.repro.*`).
use mod_api::control::ControlReply;
use mod_api::{ClientHost, Registrar, SettingKey, SettingSpec, Text};
use std::sync::OnceLock;

/// The Recording shortcuts setting.
static SHORTCUTS: OnceLock<SettingKey> = OnceLock::new();

/// Registers the setting (off by default).
pub fn register(registrar: &mut dyn Registrar) {
    match registrar.register_setting(
        SettingSpec::toggle(
            "recording_shortcuts",
            "sunrise_agent.recording_shortcuts",
            false,
        )
        .tooltip("sunrise_agent.recording_shortcuts.tooltip"),
    ) {
        Ok(key) => {
            let _ = SHORTCUTS.set(key);
        }
        Err(e) => log::error!("Sunrise: the Recording shortcuts setting did not register: {e:?}"),
    }
}

/// `debug_key_pressed`: whether F3 with `key` is one of the shortcuts and was used.
pub fn debug_key(host: &mut dyn ClientHost, key: &str) -> bool {
    let on = SHORTCUTS
        .get()
        .is_some_and(|k| host.setting_bool(*k).unwrap_or(false));
    if !on {
        return false;
    }
    let result = match key {
        "key.keyboard.r" if crate::record::recording() => {
            run(host, &["record-stop", "--export"]).map(|()| "sunrise.repro.stopped")
        }
        "key.keyboard.r" => run(host, &["record-start"]).map(|()| "sunrise.repro.started"),
        "key.keyboard.e" => run(host, &["repro-export"]).map(|()| "sunrise.repro.bundle"),
        _ => return false,
    };
    let line = match result {
        Ok("sunrise.repro.started") => Text::translate("sunrise.repro.started", Vec::new()),
        Ok(key) => {
            // The bundle is written on its own thread, into the game home's `repro` folder.
            let folder = crate::record::bundles_dir(host).display().to_string();
            Text::translate(key, vec![Text::literal(folder)])
        }
        Err(e) if e.contains("no recording to export") => {
            Text::translate("sunrise.repro.no_recording", Vec::new())
        }
        Err(e) => Text::translate("sunrise.repro.error", vec![Text::literal(e)]),
    };
    if let Err(e) = host.chat_line(line) {
        log::warn!("Sunrise: the recording shortcut's message: {e:?}");
    }
    true
}

/// One recording command as a control line would run it, its later reply dropped.
fn run(host: &mut dyn ClientHost, words: &[&str]) -> Result<(), String> {
    crate::events::set_current_reply(Some(ControlReply::detached()));
    let result = crate::record::command(host, words).map(|_| ());
    crate::events::set_current_reply(None);
    result
}
