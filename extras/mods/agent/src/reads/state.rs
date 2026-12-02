//! `state` and `status`: the player, the world and the screen in one reply, and the names the
//! replies give the open screen.
use super::entities::looking_at;
use super::item_json::stack_value;
use super::title::title_value;
use mod_api::{
    BlockBreakingState, ClientHost, DialogAfterAction, DialogInputValue, DialogKind, DisplaySlot,
    GameMode, Hand, PlayerRef, Tag,
};
use serde_json::{Value, json};
use std::ops::ControlFlow;

/// What `state` and `status` report that other parts of this mod keep.
pub struct Extras<'a> {
    /// `input`: who caused the input and whether a repro recording runs.
    pub input: Value,
    /// `busy`: the name of the agent task running (`goto`, `break`, `wait`...).
    pub busy: Option<&'a str>,
}

/// This mod's input trace, recorder and tasks, as `state` and `status` report them.
pub fn extras() -> Extras<'static> {
    Extras {
        input: crate::record::input_section(),
        busy: crate::actions::busy(),
    }
}

/// The local player, or the engine's error for a read that needs a world.
pub fn in_world(host: &dyn ClientHost) -> Result<PlayerRef, String> {
    host.local_player()
        .ok_or_else(|| "no world open (title screen); use: open WORLD [SEED] [creative]".into())
}

/// What a container screen's menu is, as the engine's `screen_label` told them apart: a
/// `station` when the game had a `Station` open (`StationKind`), a `container` when a block
/// entity's container was open (`container_kind`), else the `inventory` (the player's own,
/// the crafting table's grid, a mount's inventory).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuClass {
    /// The player's inventory, the crafting table, a mount's inventory.
    Inventory,
    /// A block entity's container: chests, barrels, dispensers, hoppers, shulker boxes,
    /// furnaces, brewing stands, crafters.
    Container,
    /// A station: the enchanting table, anvil, grindstone, smithing table, stonecutter,
    /// merchant, beacon, cartography table and loom.
    Station,
}

/// The menu types of the engine's `StationKind`s.
const STATION_MENUS: [&str; 9] = [
    "minecraft:enchantment",
    "minecraft:anvil",
    "minecraft:grindstone",
    "minecraft:smithing",
    "minecraft:stonecutter",
    "minecraft:merchant",
    "minecraft:beacon",
    "minecraft:cartography_table",
    "minecraft:loom",
];

/// The menu types a block entity's container opens (the engine's `container_kind` arms with
/// slots: `Chest`, `Furnace`, `Brewing`, `Crafter`), past the `generic_*` chest layouts.
const CONTAINER_MENUS: [&str; 7] = [
    "minecraft:hopper",
    "minecraft:shulker_box",
    "minecraft:furnace",
    "minecraft:blast_furnace",
    "minecraft:smoker",
    "minecraft:brewing_stand",
    "minecraft:crafter_3x3",
];

/// What a menu of `kind` (its `MenuType` id; none for the player's inventory) is.
pub fn menu_class(kind: Option<&str>) -> MenuClass {
    match kind {
        Some(kind) if STATION_MENUS.contains(&kind) => MenuClass::Station,
        Some(kind) if kind.starts_with("minecraft:generic_") || CONTAINER_MENUS.contains(&kind) => {
            MenuClass::Container
        }
        Some(_) | None => MenuClass::Inventory,
    }
}

/// The open container menu's class, if the player has one.
fn open_menu_class(host: &dyn ClientHost) -> MenuClass {
    host.local_player()
        .and_then(|player| player.container_menu(host))
        .and_then(|menu| menu.kind(host))
        .map_or(MenuClass::Inventory, |kind| menu_class(kind.as_deref()))
}

/// The name a reply gives the screen whose hook id (`ScreenView.id`) is `id`: the engine's
/// `screen_label`, which tells a container and a station apart and names books and signs.
pub fn label_of(id: &str, menu: MenuClass) -> String {
    let label = match id {
        "dialog" => "dialog",
        "book_sign" | "book_edit" | "lectern" | "book_view" => "book",
        "sign_editor" => "sign",
        "game_mode_switcher" => "gamemode-switcher",
        "inventory" => match menu {
            MenuClass::Inventory => "inventory",
            MenuClass::Container => "container",
            MenuClass::Station => "station",
        },
        other => return other.replace('_', "-"),
    };
    label.to_owned()
}

/// The open screen as `state`, `screen` and the command replies name it.
pub fn screen_label(host: &dyn ClientHost) -> String {
    if host.open_dialog().is_some() {
        return "dialog".into();
    }
    if host.local_player().is_none() {
        return "title".into();
    }
    match host.observed_screen_id() {
        Some(screen) => label_of(&screen.id, open_menu_class(host)),
        None => "playing".into(),
    }
}

/// The open screen as `status` names it: a container screen is `inventory` whatever it holds.
fn screen_name(host: &dyn ClientHost) -> String {
    if host.local_player().is_none() {
        return "title".into();
    }
    match host.observed_screen_id() {
        Some(screen) => label_of(&screen.id, MenuClass::Inventory),
        None => "playing".into(),
    }
}

/// The game mode as the replies name it.
pub fn game_mode_name(mode: GameMode) -> &'static str {
    match mode {
        GameMode::Survival => "survival",
        GameMode::Creative => "creative",
        GameMode::Adventure => "adventure",
        GameMode::Spectator => "spectator",
    }
}

/// `ControlDialog`'s text value of an input, as a dialog's action substitutes it: escaped as
/// `StringTag` quotes it.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' | '\'' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if c < ' ' => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// A number range's value as its action substitutes it: whole numbers without a fraction.
pub fn number_string(v: f32) -> String {
    if v == (v as i32) as f32 {
        (v as i32).to_string()
    } else {
        v.to_string()
    }
}

/// `state.dialog`: the open dialog and its inputs' values, and the warning screen over it.
fn dialog_status(host: &dyn ClientHost) -> Value {
    let open = host.open_dialog().map(|dialog| {
        // Each is non_exhaustive: a kind added later reads as its debug name.
        let kind = match dialog.kind {
            DialogKind::Notice => "notice".to_owned(),
            DialogKind::Confirmation => "confirmation".to_owned(),
            DialogKind::MultiAction => "multi_action".to_owned(),
            DialogKind::ServerLinks => "server_links".to_owned(),
            DialogKind::DialogList => "dialog_list".to_owned(),
            other => format!("{other:?}"),
        };
        let inputs: Vec<Value> = dialog
            .inputs
            .iter()
            .map(|input| {
                let (kind, value) = match &input.value {
                    DialogInputValue::Text(s) => ("text".to_owned(), escape(s)),
                    DialogInputValue::Boolean(b) => ("boolean".to_owned(), b.to_string()),
                    DialogInputValue::SingleOption(id) => ("single_option".to_owned(), id.clone()),
                    DialogInputValue::NumberRange(v) => {
                        ("number_range".to_owned(), number_string(*v))
                    }
                    other => (format!("{other:?}"), String::new()),
                };
                json!({ "key": input.key, "type": kind, "value": value })
            })
            .collect();
        let body: Vec<String> = dialog
            .body
            .iter()
            .map(|body| match body {
                mod_api::DialogBody::Message(text) => host.text_string(text),
                mod_api::DialogBody::Item(id) => id.clone(),
                other => format!("{other:?}"),
            })
            .collect();
        let after_action = match dialog.after_action {
            DialogAfterAction::Close => "close".to_owned(),
            DialogAfterAction::None => "none".to_owned(),
            DialogAfterAction::WaitForResponse => "wait_for_response".to_owned(),
            other => format!("{other:?}"),
        };
        json!({
            "type": kind,
            "title": host.text_string(&dialog.title),
            "body": body,
            "inputs": inputs,
            "buttons": dialog.buttons.iter().map(|b| host.text_string(b)).collect::<Vec<_>>(),
            "can_close_with_escape": dialog.can_close_with_escape,
            "after_action": after_action,
        })
    });
    let warning = host
        .observed_screen_id()
        .is_some_and(|screen| screen.id == "dialog_warning");
    json!({ "open": open, "screen": warning.then_some("warning") })
}

/// The sidebar the HUD shows: its objective, its title and every score in it.
fn sidebar_status(host: &dyn ClientHost) -> Value {
    let Ok(Some(board)) = host.client_scoreboard() else {
        return Value::Null;
    };
    let mut sidebar = Value::Null;
    board.with_slot(DisplaySlot::Sidebar, &mut |objective| {
        let mut scores = serde_json::Map::new();
        let _ = objective.visit_scores(&mut |score| {
            scores.insert(score.holder().to_owned(), score.value().into());
            ControlFlow::Continue(())
        });
        let title = objective
            .copy_display_name()
            .map(|text| host.text_string(&text))
            .ok();
        sidebar = json!({ "objective": objective.name(), "title": title, "scores": scores });
    });
    sidebar
}

/// `state`: the player, the world, the screen and the crosshair target in one reply.
pub fn state_value(host: &mut dyn ClientHost, extras: Extras<'_>) -> Value {
    // The title screen's widgets are read first: their list needs the host mutably.
    let menu = host.local_player().is_none().then(|| title_value(host));
    let host: &dyn ClientHost = host;
    let player = host.local_player();
    let entity = player.map(PlayerRef::entity);
    let living = entity.and_then(|e| host.living(e));
    let level = player.and_then(|p| p.level(host));
    let player_value = player.zip(entity).map(|(p, e)| {
        let position = e.position(host);
        let rotation = e.rotation(host);
        let health = living.and_then(|l| l.health(host));
        let food = p.food(host);
        let xp = p.experience(host);
        let mut effects = Vec::new();
        if let Some(living) = living {
            let _ = living.visit_effects(host, &mut |effect| {
                effects.push(json!({
                    "id": effect.id.id(host),
                    "duration_ticks": effect.duration,
                    "amplifier": effect.amplifier,
                }));
                ControlFlow::Continue(())
            });
        }
        json!({
            "position": position,
            "block_pos": e.block_position(host),
            "eye": e.eye_position(host),
            "yaw": rotation.map(|r| r[0]),
            "pitch": rotation.map(|r| r[1]),
            "velocity": e.delta_movement(host),
            "on_ground": e.on_ground(host),
            "flying": p.abilities(host).map(|a| a.flying),
            "fall_flying": living.and_then(|l| l.is_gliding(host)),
            "sneaking": host
                .vanilla_key_mapping("key.sneak")
                .and_then(|m| m.is_down(host))
                .unwrap_or(false),
            "sprinting": e.is_sprinting(host),
            "health": health,
            "absorption": living.and_then(|l| l.absorption(host)),
            // The hurt animation's ticks left (the camera's hurt tilt).
            "hurt_time": living.and_then(|l| l.hurt_time(host)),
            // LivingEntity.deathTime while dead (the camera's death roll).
            "death_time": health
                .filter(|h| *h <= 0.0)
                .and_then(|_| living.and_then(|l| l.death_time(host))),
            "air": e.air_supply(host),
            "food": food.map(|f| f.level),
            "saturation": food.map(|f| f.saturation),
            "xp": xp.map(|xp| json!({ "level": xp.level, "progress": xp.progress, "total": xp.total })),
            "effects": effects,
        })
    });
    let day_time = level.and_then(|l| l.day_time(host));
    let weather = level.and_then(|l| l.weather(host));
    let selected = player.and_then(|p| p.selected_slot(host));
    let held = player.zip(selected).and_then(|(p, slot)| {
        p.with_inventory(host, |view| view.get(slot as u32).and_then(|s| s.project()))
            .flatten()
    });
    let using = host
        .local_item_use()
        .zip(selected)
        .map(|(using, selected)| {
            let slot = match using.hand {
                Hand::Main => selected,
                Hand::Off => 40,
            };
            json!({ "slot": slot, "ticks": using.ticks_used })
        });
    let mining = player
        .and_then(|p| p.block_breaking(host))
        .and_then(|state| {
            if let BlockBreakingState::Breaking {
                position,
                progress,
                ticks,
                ..
            } = state
            {
                Some(json!({
                    "pos": [position.x, position.y, position.z],
                    "progress": progress,
                    "ticks": ticks,
                }))
            } else {
                None
            }
        });
    let mut state = json!({
        "dialog": dialog_status(host),
        "screen": screen_label(host),
        "menu": menu,
        "world": player.and_then(|_| host.client_session().client_server().and_then(|s| s.name.map(str::to_owned))),
        "dimension": host.dimension(),
        "gamemode": player.and_then(|p| p.game_mode(host)).map(game_mode_name),
        // The bed (its head) the player sleeps in.
        "sleeping": living.and_then(|l| l.sleeping_pos(host)),
        // The item in use: its slot and for how many ticks.
        "using": using,
        // The block being dug: how far along, after how many ticks.
        "mining": mining,
        "time": day_time.map(|t| json!({ "day_time": t, "day": t.div_euclid(24000), "time_of_day": t.rem_euclid(24000) })),
        // `Level.isRaining` and `isThundering`: the rain and thunder levels past their thresholds.
        "weather": weather.map(|(rain, thunder)| json!({ "raining": rain > 0.2, "thundering": thunder > 0.9 })),
        "paused": host.is_paused(),
        // Mouse movement turns the camera: the window holds the real pointer
        // (`MouseHandler.isMouseGrabbed`). The agent's own turns go through `Entity.turn`
        // and need no grab, so there is no stand-in pointer to report.
        "pointer_grabbed": host.is_mouse_grabbed(),
        "player": player_value,
        "selected": selected.map(|s| s + 1),
        "held": held.as_ref().map(|s| stack_value(host, s)),
        "looking_at": looking_at(host),
        "busy": extras.busy,
        "ticks": crate::events::ticks(),
    });
    state["input"] = extras.input;
    state
}

/// `status`: the game-state part of the engine's reply (its census moved to the `Driver`).
pub fn status_value(host: &dyn ClientHost, input: Value) -> Value {
    let player = host.local_player();
    let entity = player.map(PlayerRef::entity);
    let living = entity.and_then(|e| host.living(e));
    let level = player.and_then(|p| p.level(host));
    let player_value = player.zip(entity).map(|(p, e)| {
        json!({
            "position": e.position(host),
            "velocity": e.delta_movement(host),
            "on_ground": e.on_ground(host),
            "health": living.and_then(|l| l.health(host)),
            // The maximum the HUD's hearts read.
            "max_health": living.and_then(|l| l.max_health(host)),
            "food": p.food(host).map(|f| f.level),
        })
    });
    // The block in reach along the view, as `looking-at` finds it.
    let target = looking_at(host)
        .get("block")
        .filter(|block| !block.is_null())
        .map(|block| json!({ "pos": block["pos"], "block": block["block"] }));
    let rotation = entity.and_then(|e| e.rotation(host));
    let selected = player.and_then(|p| p.selected_slot(host));
    let (held, offhand) = player
        .and_then(|p| {
            p.with_inventory(host, |view| {
                let held = selected
                    .and_then(|s| view.get(s as u32))
                    .and_then(|s| s.project());
                (held, view.get(40).and_then(|s| s.project()))
            })
        })
        .unwrap_or((None, None));
    let item = |s: &mod_api::ItemStack| super::item_json::item_id(host, s);
    let using = host
        .local_item_use()
        .zip(selected)
        .map(|(using, selected)| {
            let slot = match using.hand {
                Hand::Main => selected,
                Hand::Off => 40,
            };
            json!([slot, using.ticks_used])
        });
    let gui = host.gui_options();
    let frames = host.client_session().client_frame_stats();
    let mut status = json!({
        "screen": screen_name(host),
        "debug": {
            "overlay": host.debug_overlay_visible(),
            "advanced_tooltips": gui.advanced_item_tooltips,
            "pause_on_lost_focus": host.input_options().pause_on_lost_focus,
            "clipboard": host.clipboard_text(),
        },
        "dimension": host.dimension(),
        "creative": player.and_then(|p| p.is_creative(host)).unwrap_or(false),
        "player": player_value,
        // The player has spawned, no title is up and every chunk in view is drawn.
        "ready": host.level_ready(),
        "yaw": rotation.map(|r| r[0]),
        "pitch": rotation.map(|r| r[1]),
        "target": target,
        "selected": selected.map(|s| s + 1),
        "held": held.as_ref().map(|s| json!({ "item": item(s), "count": s.count() })),
        "offhand": offhand.as_ref().map(|s| json!({ "item": item(s), "count": s.count(), "damage": s.damage() })),
        "fps": frames.as_ref().map(|f| f.fps),
        "frames": frames.as_ref().map(|f| f.rendered_frames),
        "ticks": crate::events::ticks(),
        "day_time": level.and_then(|l| l.day_time(host)),
        "riding": entity.and_then(|e| e.vehicle(host)).map(|v| v.id()),
        "using": using,
        "render_distance": host.graphics_options().render_distance,
        // The scoreboard sidebar the HUD shows.
        "sidebar": sidebar_status(host),
    });
    status["input"] = input;
    status
}

/// A text component's NBT form as JSON, with its style flags as booleans: the chat lines'
/// `styled` form (`ComponentSerialization`'s JSON).
pub fn component_json(tag: &Tag) -> Value {
    const FLAGS: [&str; 6] = [
        "bold",
        "italic",
        "underlined",
        "strikethrough",
        "obfuscated",
        "interpret",
    ];
    match tag {
        Tag::End => Value::Null,
        Tag::Byte(b) => json!(b),
        Tag::Short(s) => json!(s),
        Tag::Int(i) => json!(i),
        Tag::Long(l) => json!(l),
        Tag::Float(bits) => json!(f32::from_bits(*bits)),
        Tag::Double(bits) => json!(f64::from_bits(*bits)),
        Tag::ByteArray(bytes) => json!(bytes.iter().map(|b| *b as i8).collect::<Vec<_>>()),
        Tag::String(s) => json!(s.to_string_lossy()),
        Tag::List(list) => Value::Array(list.iter().map(component_json).collect()),
        Tag::Compound(map) => Value::Object(
            map.iter()
                .map(|(key, value)| {
                    let key = key.to_string_lossy();
                    let value = match value {
                        Tag::Byte(b) if FLAGS.contains(&key.as_str()) => json!(*b != 0),
                        value => component_json(value),
                    };
                    (key, value)
                })
                .collect(),
        ),
        Tag::IntArray(ints) => json!(ints),
        Tag::LongArray(longs) => json!(longs),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_ids_name_the_screens_as_the_engine_did() {
        assert_eq!(label_of("paused", MenuClass::Inventory), "paused");
        assert_eq!(
            label_of("game_mode_switcher", MenuClass::Inventory),
            "gamemode-switcher"
        );
        assert_eq!(
            label_of("world_options", MenuClass::Inventory),
            "world-options"
        );
        assert_eq!(label_of("lectern", MenuClass::Inventory), "book");
        assert_eq!(label_of("sign_editor", MenuClass::Inventory), "sign");
        assert_eq!(label_of("inventory", MenuClass::Station), "station");
        assert_eq!(label_of("inventory", MenuClass::Container), "container");
        assert_eq!(label_of("inventory", MenuClass::Inventory), "inventory");
    }

    #[test]
    fn menus_are_inventories_containers_or_stations() {
        assert_eq!(menu_class(None), MenuClass::Inventory);
        assert_eq!(
            menu_class(Some("minecraft:generic_9x3")),
            MenuClass::Container
        );
        assert_eq!(
            menu_class(Some("minecraft:shulker_box")),
            MenuClass::Container
        );
        assert_eq!(menu_class(Some("minecraft:furnace")), MenuClass::Container);
        assert_eq!(
            menu_class(Some("minecraft:generic_3x3")),
            MenuClass::Container
        );
        assert_eq!(menu_class(Some("minecraft:anvil")), MenuClass::Station);
        assert_eq!(menu_class(Some("minecraft:merchant")), MenuClass::Station);
        assert_eq!(menu_class(Some("minecraft:crafting")), MenuClass::Inventory);
    }

    #[test]
    fn dialog_values_substitute_as_actions_do() {
        assert_eq!(escape("a\"b\n"), "a\\\"b\\n");
        assert_eq!(number_string(3.0), "3");
        assert_eq!(number_string(0.5), "0.5");
    }

    #[test]
    fn style_flags_are_booleans() {
        let tag = Tag::compound([
            ("text", Tag::String("hi".into())),
            ("bold", Tag::Byte(1)),
            ("color", Tag::String("red".into())),
        ]);
        assert_eq!(
            component_json(&tag),
            json!({ "text": "hi", "bold": true, "color": "red" })
        );
    }
}
