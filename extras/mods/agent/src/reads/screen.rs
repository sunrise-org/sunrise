//! The player's stacks and the open screen: `inventory`, `screen`, `menu`, and the chat:
//! `messages`, `chat-log`.
use super::item_json::{counts, item_id, menu_stack_value, slot_value, stack_value};
use super::state::{component_json, in_world, screen_label};
use super::title::title_value;
use mod_api::client::widgets::WidgetKind;
use mod_api::{ClientHost, ItemStack, MenuSlotKind, Text};
use serde_json::{Value, json};

/// `Inventory.getItem` numbers: the head, chest, legs and feet slots, and the offhand. The
/// replies number them so too (the engine's 500-503 and 504 were its own scheme).
const ARMOR: [(&str, u32); 4] = [("head", 39), ("chest", 38), ("legs", 37), ("feet", 36)];
const OFFHAND: u32 = 40;

/// `inventory`: the hotbar, the main inventory, the armour, the offhand and the carried stack.
pub fn inventory_value(host: &dyn ClientHost) -> Result<Value, String> {
    let player = in_world(host)?;
    let slots: Vec<Option<ItemStack>> = player
        .with_inventory(host, |view| {
            (0..=OFFHAND)
                .map(|i| view.get(i).and_then(|s| s.project()))
                .collect()
        })
        .unwrap_or_default();
    let slot = |i: u32| slots.get(i as usize).and_then(Option::as_ref);
    let selected = player.selected_slot(host);
    let carried = player
        .container_menu(host)
        .and_then(|menu| menu.carried(host))
        .flatten();
    let armor: Vec<Value> = ARMOR
        .iter()
        .map(|(part, at)| {
            let mut v = slot_value(host, *at as usize, slot(*at));
            v["part"] = json!(part);
            v
        })
        .collect();
    let counted = (0..36)
        .chain(ARMOR.iter().map(|(_, at)| *at))
        .chain([OFFHAND])
        .filter_map(slot)
        .chain(carried.as_ref());
    Ok(json!({
        "selected": selected.map(|s| s + 1),
        "held": selected.and_then(|s| slot(s as u32)).map(|s| stack_value(host, s)),
        "hotbar": (0..9).map(|i| slot_value(host, i, slot(i as u32))).collect::<Vec<_>>(),
        "main": (9..36).map(|i| slot_value(host, i, slot(i as u32))).collect::<Vec<_>>(),
        "armor": armor,
        "offhand": slot_value(host, OFFHAND as usize, slot(OFFHAND)),
        "carried": carried.as_ref().map(|s| stack_value(host, s)),
        "counts": counts(host, counted),
    }))
}

/// The open menu's slots, by the menu's own slot index, and its carried stack.
type MenuSlots = (
    Option<String>,
    Vec<Option<ItemStack>>,
    Vec<String>,
    Option<ItemStack>,
);

fn menu_slots(host: &dyn ClientHost) -> Option<MenuSlots> {
    let menu = host.local_player()?.container_menu(host)?;
    let kind = menu.kind(host)?;
    let count = menu.slot_count(host)?;
    let slots = (0..count).map(|i| menu.slot(host, i).flatten()).collect();
    let roles = menu
        .slot_kinds(host)
        .map(|kinds| kinds.iter().map(slot_role).collect())
        .unwrap_or_default();
    Some((kind, slots, roles, menu.carried(host).flatten()))
}

/// A slot's role as the replies name it (`MenuSlotKind`): `player:N` for the player's own
/// inventory index N (hotbar 0..=8, main 9..=35, armour 36..=39, off hand 40), else `grid`,
/// `result`, `storage`, `input`, `equipment` or `other`. Scripts find a slot by its role, since
/// menu indices differ from menu to menu.
pub fn slot_role(kind: &MenuSlotKind) -> String {
    match kind {
        MenuSlotKind::Player(i) => format!("player:{i}"),
        MenuSlotKind::CraftingGrid => "grid".into(),
        MenuSlotKind::Result => "result".into(),
        MenuSlotKind::Storage => "storage".into(),
        MenuSlotKind::Input => "input".into(),
        MenuSlotKind::Equipment => "equipment".into(),
        // `#[non_exhaustive]` in the mod API: a role added later reads as `other` here.
        _ => "other".into(),
    }
}

/// `screen`: the open screen or menu, its slots and its buttons.
pub fn screen_value(host: &mut dyn ClientHost) -> Value {
    // The buttons of the screen as it was last drawn.
    let children: Vec<(Option<Text>, bool, [f32; 4])> = host
        .screen_widgets()
        .map(|widgets| {
            widgets
                .children()
                .iter()
                .filter(|c| c.visible && matches!(c.kind, WidgetKind::Button | WidgetKind::Cycle))
                .map(|c| (c.message.clone(), c.active, c.rect))
                .collect()
        })
        .unwrap_or_default();
    let menu = host.local_player().is_none().then(|| title_value(host));
    let host: &dyn ClientHost = host;
    let buttons: Vec<Value> = children
        .iter()
        .map(|(message, enabled, [x, y, w, h])| {
            let label = message
                .as_ref()
                .map(|m| host.text_string(m))
                .unwrap_or_default();
            json!({ "label": label, "enabled": enabled, "x": x, "y": y, "w": w, "h": h })
        })
        .collect();
    let label = screen_label(host);
    let mut v = json!({ "screen": label, "buttons": buttons });
    if let Some(chat) = host.chat_input() {
        v["chat_input"] = json!(chat.text);
        v["chat_suggestions"] = json!(chat.suggestions.is_some());
    }
    if let Some(menu) = menu {
        v["menu"] = menu;
    }
    if matches!(label.as_str(), "inventory" | "station" | "container")
        && let Some((kind, slots, roles, carried)) = menu_slots(host)
    {
        let slots: Vec<Value> = slots
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let mut v = slot_value(host, i, s.as_ref());
                v["kind"] = json!(roles.get(i));
                v
            })
            .collect();
        v["slots"] = json!(slots);
        v["carried"] = json!(carried.as_ref().map(|s| stack_value(host, s)));
        v["craft_size"] = json!(if kind.as_deref() == Some("minecraft:crafting") {
            3
        } else {
            2
        });
        // The title the menu was given, as plain text.
        if let Some(title) = host.screen_title() {
            v["title"] = json!(title);
        }
        if let Some(book) = host.recipe_book() {
            v["recipe_book"] = json!({ "open": book.visible });
        }
        v["slot_ids"] = json!("menu slot index (AbstractContainerMenu.slots order)");
    }
    v
}

/// `menu`: the open menu, its carried stack and its slots, with the stacks' enchantments,
/// names, potions and trims.
pub fn menu_value(host: &dyn ClientHost) -> Value {
    let label = screen_label(host);
    let (slots, roles, carried) = menu_slots(host)
        .map(|(_, slots, roles, carried)| (slots, roles, carried))
        .unwrap_or_default();
    let slots: Vec<Value> = slots
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            s.as_ref().map(
                |s| json!({ "slot": i, "kind": roles.get(i), "stack": menu_stack_value(host, s) }),
            )
        })
        .collect();
    let level = host
        .local_player()
        .and_then(|p| p.experience(host))
        .map(|xp| xp.level);
    json!({
        "screen": if matches!(label.as_str(), "inventory" | "station" | "container") { "inventory" } else { "other" },
        "carried": carried.as_ref().map(|s| menu_stack_value(host, s)),
        "level": level,
        "slots": slots,
        "info": menu_info(host),
    })
}

/// `menu`'s `info`: the open station's synced data slots (`MenuRef::data_slot`), under the
/// names the engine's reply gave them: a brewing stand's `brew_time` and `fuel`, an enchanting
/// table's `costs`, an anvil's `anvil_cost`, and a stonecutter's `recipe_results` (item ids in
/// button order) and `selected` (null for none). Null for any other menu. The engine reply's
/// `bookcases`, `clues` text, `recipes` ids and `result` have no vanilla menu source and are
/// left out.
fn menu_info(host: &dyn ClientHost) -> Value {
    let Some(menu) = host.local_player().and_then(|p| p.container_menu(host)) else {
        return Value::Null;
    };
    let data = |index: usize| menu.data_slot(host, index);
    match menu.kind(host).flatten().as_deref() {
        Some("minecraft:brewing_stand") => json!({ "brew_time": data(0), "fuel": data(1) }),
        Some("minecraft:enchantment") => json!({
            "costs": [data(0).unwrap_or(0), data(1).unwrap_or(0), data(2).unwrap_or(0)],
        }),
        Some("minecraft:anvil") => json!({ "anvil_cost": data(0) }),
        Some("minecraft:stonecutter") => json!({
            "recipe_results": menu
                .stonecutter_recipes(host)
                .unwrap_or_default()
                .iter()
                .map(|stack| item_id(host, stack))
                .collect::<Vec<_>>(),
            "selected": data(0).filter(|&i| i >= 0),
        }),
        _ => Value::Null,
    }
}

/// The newest `n` chat messages, newest first.
fn recent_chat(host: &dyn ClientHost, n: usize) -> Vec<Text> {
    let mut lines = host.chat_lines(u32::try_from(n).unwrap_or(u32::MAX));
    lines.reverse();
    lines
}

/// `messages [N]`: the recent chat and system messages, plain and styled, and the title,
/// subtitle and action bar on screen.
pub fn messages_value(host: &dyn ClientHost, n: usize) -> Value {
    let lines = recent_chat(host, n);
    let titles = host.client_session().client_titles().ok().flatten();
    let plain = |text: Option<&Text>| text.map(|t| host.text_string(t));
    json!({
        "chat": lines.iter().map(|t| host.text_string(t)).collect::<Vec<_>>(),
        "order": "newest first",
        // The chat lines as drawn: colours, click and hover events.
        "styled": lines
            .iter()
            .map(|t| host.text_to_nbt(t).map_or(Value::Null, |tag| component_json(&tag)))
            .collect::<Vec<_>>(),
        "title": plain(titles.as_ref().and_then(|t| t.title.as_ref())),
        "subtitle": plain(titles.as_ref().and_then(|t| t.subtitle.as_ref())),
        "actionbar": plain(titles.as_ref().and_then(|t| t.action_bar.as_ref())),
    })
}

/// `chat-log [N]`: the newest `n` chat messages, newest first.
pub fn chat_log_value(host: &dyn ClientHost, n: usize) -> Value {
    let lines: Vec<String> = recent_chat(host, n)
        .iter()
        .map(|t| host.text_string(t))
        .collect();
    json!({ "chat": lines })
}
