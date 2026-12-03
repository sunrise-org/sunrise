//! JEI 26.3 client configuration and edit-mode ingredient blacklist persistence.
//!
//! Mirrors:
//! - `mezz.jei.common.config.{ClientConfig, IngredientFilterConfig, IngredientGridConfig, SearchMode}`
//!   persisted under `config/jei/client.json`
//! - `mezz.jei.library.config.EditModeConfig` and `mezz.jei.api.runtime.IEditModeConfig.HideMode`
//!   persisted under `config/jei/blacklist.json`

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;

/// Minimum, default, and maximum ingredient grid columns from Java JEI 26.3
/// `mezz.jei.common.config.IngredientGridConfig` (`minNumColumns`, `defaultNumColumns`,
/// `largestNumColumns`).
pub const MIN_MAX_COLUMNS: i32 = 2;
pub const DEFAULT_MAX_COLUMNS: i32 = 9;
pub const LARGEST_MAX_COLUMNS: i32 = 100;

/// Search prefix matching mode (`mezz.jei.common.config.SearchMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SearchMode {
    /// Matched both with the prefix and by plain unprefixed terms.
    Enabled,
    /// Matched only when the prefix character is typed.
    RequirePrefix,
    /// Disabled; never matched.
    Disabled,
}

impl SearchMode {
    /// Cycle `Enabled -> RequirePrefix -> Disabled -> Enabled` (for the options screen).
    pub const fn cycle(self) -> Self {
        match self {
            Self::Enabled => Self::RequirePrefix,
            Self::RequirePrefix => Self::Disabled,
            Self::Disabled => Self::Enabled,
        }
    }

    /// Translation key for this mode's short label.
    pub const fn label_key(self) -> &'static str {
        match self {
            Self::Enabled => "options.on",
            Self::RequirePrefix => "jei.config.client.search.matching",
            Self::Disabled => "options.off",
        }
    }
}

/// Persisted JEI client options (`config/jei/client.json`), matching Java JEI 26.3 defaults
/// (`ClientConfig`, `IngredientFilterConfig`, `IngredientGridConfig`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct JeiClientConfig {
    pub overlays_enabled: bool,
    pub center_search: bool,
    pub show_hidden_ingredients: bool,
    pub max_columns: i32,
    pub mod_name_search_mode: SearchMode,
    pub tag_search_mode: SearchMode,
    pub tooltip_search_mode: SearchMode,
    pub color_search_mode: SearchMode,
    pub identifier_search_mode: SearchMode,
    pub creative_tab_search_mode: SearchMode,
}

impl Default for JeiClientConfig {
    fn default() -> Self {
        Self {
            overlays_enabled: true,
            center_search: false,
            show_hidden_ingredients: false,
            max_columns: DEFAULT_MAX_COLUMNS,
            // Exact defaults from Java JEI `IngredientFilterConfig.java`.
            mod_name_search_mode: SearchMode::RequirePrefix,
            tag_search_mode: SearchMode::RequirePrefix,
            tooltip_search_mode: SearchMode::Enabled,
            color_search_mode: SearchMode::Disabled,
            identifier_search_mode: SearchMode::Disabled,
            creative_tab_search_mode: SearchMode::Disabled,
        }
    }
}

impl JeiClientConfig {
    /// Clamp numeric settings to Java JEI's valid bounds.
    pub fn clamp(&mut self) {
        self.max_columns = self.max_columns.clamp(MIN_MAX_COLUMNS, LARGEST_MAX_COLUMNS);
    }

    /// Load client config from `path`; missing or invalid files fall back to defaults.
    pub fn load_from_file(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let mut cfg: Self = serde_json::from_str(&text).unwrap_or_default();
        cfg.clamp();
        cfg
    }

    /// Persist client config to `path` as pretty JSON.
    pub fn save_to_file(&self, path: &Path) -> Result<(), std::io::Error> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(path, json)
    }
}

/// Edit-mode hide granularity (`mezz.jei.api.runtime.IEditModeConfig.HideMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum HideMode {
    /// Hide only this specific subtype (`UidContext::Ingredient` UID).
    Single,
    /// Hide every subtype sharing the same canonical resource ID.
    Wildcard,
}

/// Player-configured ingredient blacklist persisted under `config/jei/blacklist.json`
/// (`mezz.jei.library.config.EditModeConfig`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IngredientBlacklist {
    /// Exact subtype UIDs (`HideMode::Single`).
    pub single: HashSet<String>,
    /// Canonical resource IDs hiding all subtypes (`HideMode::Wildcard`).
    pub wildcard: HashSet<String>,
}

impl IngredientBlacklist {
    /// Whether an ingredient with `(uid, resource_id)` is hidden by this blacklist.
    pub fn is_hidden(&self, uid: &str, resource_id: &str) -> bool {
        self.single.contains(uid) || self.wildcard.contains(resource_id)
    }

    /// Toggle hiding for `(uid, resource_id)` using `mode`.
    /// Returns `true` if the ingredient is now hidden, `false` if unhidden.
    pub fn toggle(&mut self, uid: &str, resource_id: &str, mode: HideMode) -> bool {
        match mode {
            HideMode::Single => {
                if self.single.remove(uid) || self.wildcard.remove(resource_id) {
                    false
                } else {
                    self.single.insert(uid.to_owned());
                    true
                }
            }
            HideMode::Wildcard => {
                if self.wildcard.remove(resource_id) {
                    self.single.remove(uid);
                    false
                } else {
                    self.single.remove(uid);
                    self.wildcard.insert(resource_id.to_owned());
                    true
                }
            }
        }
    }

    /// True if no ingredients are blacklisted.
    pub fn is_empty(&self) -> bool {
        self.single.is_empty() && self.wildcard.is_empty()
    }

    /// Load blacklist from `path`; missing or invalid files return an empty blacklist.
    pub fn load_from_file(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&text).unwrap_or_default()
    }

    /// Persist blacklist to `path` as pretty JSON.
    pub fn save_to_file(&self, path: &Path) -> Result<(), std::io::Error> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(path, json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blacklist_toggles_single_and_wildcard_and_roundtrips() {
        let mut bl = IngredientBlacklist::default();
        assert!(!bl.is_hidden("item:minecraft:potion#healing", "minecraft:potion"));

        // Single hides only that subtype.
        assert!(bl.toggle(
            "item:minecraft:potion#healing",
            "minecraft:potion",
            HideMode::Single
        ));
        assert!(bl.is_hidden("item:minecraft:potion#healing", "minecraft:potion"));
        assert!(!bl.is_hidden("item:minecraft:potion#swiftness", "minecraft:potion"));

        // Wildcard hides all subtypes of that resource ID.
        assert!(bl.toggle(
            "item:minecraft:potion#healing",
            "minecraft:potion",
            HideMode::Wildcard
        ));
        assert!(bl.is_hidden("item:minecraft:potion#swiftness", "minecraft:potion"));

        // Round-trip through JSON.
        let json = serde_json::to_string(&bl).unwrap();
        let decoded: IngredientBlacklist = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, bl);

        // Toggling again unhides.
        assert!(!bl.toggle(
            "item:minecraft:potion#swiftness",
            "minecraft:potion",
            HideMode::Wildcard
        ));
        assert!(!bl.is_hidden("item:minecraft:potion#swiftness", "minecraft:potion"));
    }

    #[test]
    fn client_config_defaults_match_jei_and_clamp_columns() {
        let mut cfg = JeiClientConfig::default();
        assert_eq!(cfg.max_columns, DEFAULT_MAX_COLUMNS);
        assert_eq!(cfg.mod_name_search_mode, SearchMode::RequirePrefix);
        assert_eq!(cfg.tooltip_search_mode, SearchMode::Enabled);
        assert_eq!(cfg.color_search_mode, SearchMode::Disabled);

        cfg.max_columns = 999;
        cfg.clamp();
        assert_eq!(cfg.max_columns, LARGEST_MAX_COLUMNS);
        cfg.max_columns = 0;
        cfg.clamp();
        assert_eq!(cfg.max_columns, MIN_MAX_COLUMNS);
    }
}
