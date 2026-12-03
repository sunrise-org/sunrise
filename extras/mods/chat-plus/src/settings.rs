//! Settings and one-time carry-over from `sunrise-extras.txt`.
use mod_api::{ClientHost, Registrar, SettingKey, SettingSpec, SettingValue};
use std::path::Path;

pub const KEY_TIMESTAMPS: &str = "timestamps";
pub const KEY_COMPACT: &str = "compact";
pub const KEY_COPY: &str = "copy";
pub const KEY_SEARCH: &str = "search";
pub const KEY_SLIDE_IN: &str = "slide_in";

const CATEGORY_CHAT: &str = "sunrise_chat_plus.category.chat";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub timestamps: bool,
    pub compact: bool,
    pub copy: bool,
    pub search: bool,
    pub slide_in: bool,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            timestamps: true,
            compact: true,
            copy: true,
            search: true,
            slide_in: true,
        }
    }
}

#[derive(Default)]
pub struct ChatPlusSettings {
    pub timestamps: Option<SettingKey>,
    pub compact: Option<SettingKey>,
    pub copy: Option<SettingKey>,
    pub search: Option<SettingKey>,
    pub slide_in: Option<SettingKey>,
    migrated: bool,
}

impl ChatPlusSettings {
    pub fn register(&mut self, registrar: &mut dyn Registrar) {
        let specs = [
            (
                KEY_TIMESTAMPS,
                "sunrise_chat_plus.setting.timestamps",
                "sunrise_chat_plus.setting.timestamps.tooltip",
            ),
            (
                KEY_COMPACT,
                "sunrise_chat_plus.setting.compact",
                "sunrise_chat_plus.setting.compact.tooltip",
            ),
            (
                KEY_COPY,
                "sunrise_chat_plus.setting.copy",
                "sunrise_chat_plus.setting.copy.tooltip",
            ),
            (
                KEY_SEARCH,
                "sunrise_chat_plus.setting.search",
                "sunrise_chat_plus.setting.search.tooltip",
            ),
            (
                KEY_SLIDE_IN,
                "sunrise_chat_plus.setting.slide_in",
                "sunrise_chat_plus.setting.slide_in.tooltip",
            ),
        ];
        for (key_name, label, tooltip) in specs {
            if let Ok(key) = registrar
                .register_setting(SettingSpec::toggle(key_name, label, true).tooltip(tooltip))
            {
                match key_name {
                    KEY_TIMESTAMPS => self.timestamps = Some(key),
                    KEY_COMPACT => self.compact = Some(key),
                    KEY_COPY => self.copy = Some(key),
                    KEY_SEARCH => self.search = Some(key),
                    KEY_SLIDE_IN => self.slide_in = Some(key),
                    _ => {}
                }
                let _ = registrar.categorize_setting(key_name, CATEGORY_CHAT);
            }
        }
    }

    /// Carry over an existing player's `sunrise-extras.txt` chat settings once
    /// on the first client tick if `sunrise-mods.txt` has no saved
    /// `sunrise_chat_plus` settings yet.
    pub fn migrate_if_needed(&mut self, host: &mut dyn ClientHost) {
        if self.migrated {
            return;
        }
        self.migrated = true;
        let game_dir = host.instance_dir();
        if let Some(legacy) = LegacyExtras::load_if_unmigrated(&game_dir) {
            for (slot, value) in [
                (self.timestamps, legacy.timestamps),
                (self.compact, legacy.compact),
                (self.copy, legacy.copy),
                (self.search, legacy.search),
                (self.slide_in, legacy.slide_in),
            ] {
                if let Some(key) = slot {
                    let _ = host.set_setting(key, SettingValue::Toggle(value));
                }
            }
        }
    }

    pub fn snapshot(&self, host: &dyn ClientHost) -> Snapshot {
        let read =
            |slot: Option<SettingKey>| slot.and_then(|k| host.setting_bool(k).ok()).unwrap_or(true);
        Snapshot {
            timestamps: read(self.timestamps),
            compact: read(self.compact),
            copy: read(self.copy),
            search: read(self.search),
            slide_in: read(self.slide_in),
        }
    }
}

/// Legacy `sunrise-extras.txt` chat settings carried over once so existing
/// players keep their exact opt-in choices.
#[derive(Debug, PartialEq, Eq)]
pub struct LegacyExtras {
    pub timestamps: bool,
    pub compact: bool,
    pub copy: bool,
    pub search: bool,
    pub slide_in: bool,
}

impl LegacyExtras {
    /// Parse legacy chat lines from `sunrise-extras.txt`. Returns `Some` only
    /// when the player had explicitly opted into at least one of the five
    /// Chat+ features.
    pub fn parse(text: &str) -> Option<Self> {
        let mut timestamps = false;
        let mut compact = false;
        let mut copy = false;
        let mut search = false;
        let mut slide_in = false;
        for raw in text.lines() {
            let Some((key, value)) = raw.split_once(':') else {
                continue;
            };
            let flag = |cur: bool| match value.trim() {
                "true" => true,
                "false" => false,
                _ => cur,
            };
            match key.trim() {
                "chatTimestamps" => timestamps = flag(timestamps),
                "chatCompact" => compact = flag(compact),
                "chatCopy" => copy = flag(copy),
                "chatSearch" => search = flag(search),
                "chatAnimation" => slide_in = flag(slide_in),
                _ => {}
            }
        }
        if !timestamps && !compact && !copy && !search && !slide_in {
            return None;
        }
        Some(Self {
            timestamps,
            compact,
            copy,
            search,
            slide_in,
        })
    }

    /// Read `sunrise-extras.txt` in `game_dir` only when `sunrise-mods.txt` has
    /// no saved `sunrise_chat_plus` settings yet.
    pub fn load_if_unmigrated(game_dir: &Path) -> Option<Self> {
        let mods_file = game_dir.join("sunrise-mods.txt");
        if let Ok(mods_text) = std::fs::read_to_string(&mods_file) {
            let prefix = format!("{}:", crate::MOD_ID);
            if mods_text
                .lines()
                .any(|l| l.trim_start().starts_with(&prefix))
            {
                return None;
            }
        }
        let extras = std::fs::read_to_string(game_dir.join("sunrise-extras.txt")).ok()?;
        Self::parse(&extras)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_parse_requires_an_opt_in_and_preserves_individual_flags() {
        assert_eq!(LegacyExtras::parse(""), None);
        assert_eq!(
            LegacyExtras::parse("chatTimestamps:false\nchatAnimation:false\n"),
            None
        );
        assert_eq!(
            LegacyExtras::parse("chatTimestamps:true\nchatSearch:true\nchatCompact:maybe\n"),
            Some(LegacyExtras {
                timestamps: true,
                compact: false,
                copy: false,
                search: true,
                slide_in: false,
            })
        );
    }

    #[test]
    fn legacy_migration_skips_when_mods_file_already_has_entries() {
        let dir = std::env::temp_dir().join(format!("chat-plus-mig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("sunrise-extras.txt"), "chatCopy:true\n").unwrap();
        assert_eq!(
            LegacyExtras::load_if_unmigrated(&dir),
            Some(LegacyExtras {
                timestamps: false,
                compact: false,
                copy: true,
                search: false,
                slide_in: false,
            })
        );
        std::fs::write(
            dir.join("sunrise-mods.txt"),
            "sunrise_chat_plus:copy=false\n",
        )
        .unwrap();
        assert_eq!(LegacyExtras::load_if_unmigrated(&dir), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
