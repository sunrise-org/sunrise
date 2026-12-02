//! `state.menu` and `screen.menu` on the title screens: which one is open, the saved worlds
//! where it lists them, and the values its widgets show.
//!
//! A widget is told apart by its message, as the screen's own language draws it: a cycle
//! button reads `options.generic_value` of its caption and its value, a field its caption.
use mod_api::client::widgets::{WidgetKind, WidgetValue};
use mod_api::{ClientHost, GameMode};
use serde_json::{Value, json};

/// One widget of the open screen, as plain text.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    /// What kind of control it is.
    pub kind: WidgetKind,
    /// Its message, as plain text.
    pub label: String,
    /// The text a field holds, or whether a check box is ticked.
    pub value: Option<WidgetValue>,
    /// Whether it has the keyboard focus.
    pub selected: bool,
}

/// The open screen's visible widgets, in the order the screen added them.
pub fn shown(host: &mut dyn ClientHost) -> Vec<Shown> {
    let children: Vec<_> = host
        .screen_widgets()
        .map(|widgets| {
            widgets
                .children()
                .iter()
                .filter(|c| c.visible)
                .map(|c| (c.kind, c.message.clone(), c.value.clone(), c.selected))
                .collect()
        })
        .unwrap_or_default();
    let host: &dyn ClientHost = host;
    children
        .into_iter()
        .map(|(kind, message, value, selected)| Shown {
            kind,
            label: message.map(|m| host.text_string(&m)).unwrap_or_default(),
            value,
            selected,
        })
        .collect()
}

/// `key` in the client's language, the key itself where it has none.
fn tr(host: &dyn ClientHost, key: &str) -> String {
    host.translate(key).unwrap_or_else(|| key.to_owned())
}

/// `options.generic_value`'s "Caption: Value" with its two arguments filled in.
pub fn generic_value(template: &str, caption: &str, value: &str) -> String {
    if template.contains("%1$s") {
        return template.replace("%1$s", caption).replace("%2$s", value);
    }
    template.replacen("%s", caption, 1).replacen("%s", value, 1)
}

/// The value of the cycle button captioned `caption`: the one of `values` (translation keys)
/// whose "Caption: Value" message a shown widget has.
pub fn cycle<T: Copy>(
    shown: &[Shown],
    template: &str,
    caption: &str,
    values: &[(String, T)],
) -> Option<T> {
    shown.iter().find_map(|w| {
        values
            .iter()
            .find(|(value, _)| w.label == generic_value(template, caption, value))
            .map(|(_, t)| *t)
    })
}

/// The text field captioned `label`, if it shows.
fn field<'a>(shown: &'a [Shown], label: &str) -> Option<&'a Shown> {
    shown
        .iter()
        .find(|w| w.kind == WidgetKind::EditBox && w.label == label)
}

fn text(field: Option<&Shown>) -> Option<String> {
    if let Some(WidgetValue::Text(text)) = field.and_then(|f| f.value.as_ref()) {
        Some(text.clone())
    } else {
        None
    }
}

/// Whether the first check box the screen shows is ticked.
fn first_check(shown: &[Shown]) -> Option<bool> {
    shown.iter().find_map(|w| {
        if let Some(WidgetValue::Checked(on)) = w.value {
            Some(on)
        } else {
            None
        }
    })
}

/// The title-screen mode the hook id `id` is.
pub fn mode_of(id: &str) -> &'static str {
    match id {
        "title" => "main",
        "world_select" => "select-world",
        "world_create" => "create-world",
        "world_create_flat" => "customize-flat",
        "world_create_buffet" => "customize-single-biome",
        "world_preset_editor" => "world-preset-editor",
        "world_edit" => "edit-world",
        "adopt_biome_regions" => "adopt-biome-regions",
        "world_backup" => "creating-backup",
        "world_delete" => "delete-world",
        "world_backup_confirm" => "backup-before-upgrade",
        "world_optimize_confirm" => "optimize-world-confirm",
        "world_optimize" => "optimize-world",
        "pack_validation_failed" => "pack-validation-failed",
        "low_disk_space" => "low-disk-space",
        "missing_biome_regions" => "missing-biome-regions",
        "missing_mods" => "missing-mods",
        "world_recover" => "recover-world",
        "world_recovered" => "recovery-done",
        "error" => "world-operation-error",
        "realms" => "realms",
        "multiplayer_warning" => "multiplayer-warning",
        "onboarding" => "accessibility-onboarding",
        "ban_notice" => "ban-notice",
        // The server list and its pages (add, edit, direct connect, disconnected...).
        _ => "multiplayer",
    }
}

/// The Create World screen's fields, from the widgets of the tab it shows: a field on a tab
/// that isn't shown is null.
fn create_world(host: &dyn ClientHost, shown: &[Shown], v: &mut Value) {
    let template = host
        .translate("options.generic_value")
        .unwrap_or_else(|| "%s: %s".to_owned());
    let keys = |keys: &[(&str, &'static str)]| -> Vec<(String, &'static str)> {
        keys.iter().map(|(k, t)| (tr(host, k), *t)).collect()
    };
    let on_off = vec![
        (tr(host, "options.on"), true),
        (tr(host, "options.off"), false),
    ];
    let name = field(shown, &tr(host, "selectWorld.enterName"));
    let seed = field(shown, &tr(host, "selectWorld.enterSeed"));
    let tab = if name.is_some() {
        "game"
    } else if seed.is_some() {
        "world"
    } else {
        "more"
    };
    let focus = if name.is_some_and(|f| f.selected) {
        "name"
    } else if seed.is_some_and(|f| f.selected) {
        "seed"
    } else {
        "none"
    };
    let mode = cycle(
        shown,
        &template,
        &tr(host, "selectWorld.gameMode"),
        &keys(&[
            ("selectWorld.gameMode.survival", "survival"),
            ("selectWorld.gameMode.creative", "creative"),
            ("selectWorld.gameMode.hardcore", "hardcore"),
        ]),
    );
    let difficulty = cycle(
        shown,
        &template,
        &tr(host, "options.difficulty"),
        &keys(&[
            ("options.difficulty.peaceful", "peaceful"),
            ("options.difficulty.easy", "easy"),
            ("options.difficulty.normal", "normal"),
            ("options.difficulty.hard", "hard"),
        ]),
    );
    let commands = cycle(
        shown,
        &template,
        &tr(host, "selectWorld.allowCommands"),
        &on_off,
    );
    let world_type = cycle(
        shown,
        &template,
        &tr(host, "selectWorld.mapType"),
        &keys(&[
            ("generator.minecraft.normal", "minecraft:normal"),
            ("generator.minecraft.flat", "minecraft:flat"),
            ("generator.minecraft.large_biomes", "minecraft:large_biomes"),
            ("generator.minecraft.amplified", "minecraft:amplified"),
            (
                "generator.minecraft.single_biome_surface",
                "minecraft:single_biome_surface",
            ),
            (
                "generator.minecraft.debug_all_block_states",
                "minecraft:debug_all_block_states",
            ),
        ]),
    );
    // The World tab's SwitchGrid: value-only buttons, structures then the bonus chest.
    let switches: Vec<bool> = if tab == "world" {
        shown
            .iter()
            .filter_map(|w| {
                on_off
                    .iter()
                    .find(|(l, _)| *l == w.label)
                    .map(|(_, on)| *on)
            })
            .collect()
    } else {
        Vec::new()
    };
    v["tab"] = json!(tab);
    v["fields"] = json!({ "name": text(name), "seed": text(seed) });
    v["focus"] = json!(focus);
    v["creative"] = json!(mode.map(|m| m == "creative"));
    v["hardcore"] = json!(mode.map(|m| m == "hardcore"));
    v["difficulty"] = json!(difficulty);
    v["allow_commands"] = json!(commands);
    v["world_type"] = json!(world_type);
    v["generate_structures"] = json!(switches.first());
    v["bonus_chest"] = json!(switches.get(1));
}

/// The title screen open now, built from the screen id, the saved worlds and the widgets.
pub fn title_value(host: &mut dyn ClientHost) -> Value {
    let Some(id) = host.observed_screen_id().map(|screen| screen.id) else {
        return Value::Null;
    };
    let mode = mode_of(&id);
    let shown = shown(host);
    let host: &dyn ClientHost = host;
    let mut v = json!({ "mode": mode });
    match mode {
        "main" | "select-world" => {
            let worlds: Vec<Value> = host
                .saved_worlds()
                .iter()
                .map(|w| {
                    json!({ "folder": w.folder, "name": w.name, "creative": w.mode == GameMode::Creative })
                })
                .collect();
            v["worlds"] = json!(worlds);
        }
        "create-world" => create_world(host, &shown, &mut v),
        "edit-world" => {
            let name = shown.iter().find(|w| w.kind == WidgetKind::EditBox);
            v["fields"] = json!({ "name": text(name) });
            v["focus"] = json!(if name.is_some_and(|f| f.selected) {
                "name"
            } else {
                "none"
            });
        }
        "optimize-world-confirm" => v["erase_cache"] = json!(first_check(&shown)),
        "multiplayer-warning" => v["check"] = json!(first_check(&shown)),
        _ => {}
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn button(label: &str) -> Shown {
        Shown {
            kind: WidgetKind::Button,
            label: label.to_owned(),
            value: None,
            selected: false,
        }
    }

    #[test]
    fn generic_values_fill_both_template_forms() {
        assert_eq!(
            generic_value("%s: %s", "Game Mode", "Creative"),
            "Game Mode: Creative"
        );
        assert_eq!(generic_value("%2$s ← %1$s", "A", "B"), "B ← A");
    }

    #[test]
    fn a_cycle_reads_the_value_its_message_shows() {
        let shown = [button("Difficulty: Hard"), button("Game Mode: Creative")];
        let values = [("Survival".to_owned(), 0), ("Creative".to_owned(), 1)];
        assert_eq!(cycle(&shown, "%s: %s", "Game Mode", &values), Some(1));
        assert_eq!(cycle(&shown, "%s: %s", "Allow Commands", &values), None);
    }

    #[test]
    fn title_ids_name_their_modes() {
        assert_eq!(mode_of("title"), "main");
        assert_eq!(mode_of("world_create"), "create-world");
        assert_eq!(mode_of("direct_connect"), "multiplayer");
    }
}
