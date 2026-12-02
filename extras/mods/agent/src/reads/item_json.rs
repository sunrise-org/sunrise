//! The item JSON the read replies share: `stack_value` (every stack in `state`, `inventory`,
//! `entities`, `screen`), its slot form, and the item counts `inventory` reports.
//!
//! The fields are the engine's: `item`, `count`, `damage` when damaged, `max_damage` and
//! `durability_left` for a damageable stack, and `components`, the stack's component patch as
//! one SNBT compound, when it has one.
use mod_api::{ComponentId, Host, ItemResource, ItemStack, Tag};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The stack's item id (`minecraft:stone`).
pub fn item_id(host: &dyn Host, stack: &ItemStack) -> String {
    stack.item().id(host).unwrap_or_default().to_owned()
}

/// The stack's own or default value of component `id` (`ItemResource.get`).
pub fn component(host: &dyn Host, stack: &ItemStack, id: &str) -> Option<Tag> {
    ItemResource::of(stack).value(host, &ComponentId::new(id)?)
}

/// One stack as every read reply writes it.
pub fn stack_value(host: &dyn Host, stack: &ItemStack) -> Value {
    let mut v = json!({ "item": item_id(host, stack), "count": stack.count() });
    if stack.damage() > 0 {
        v["damage"] = json!(stack.damage());
    }
    // How worn a tool or armour piece is: its durability and what is left.
    if ItemResource::of(stack).damageable(host) {
        let max = if let Some(Tag::Int(max)) = component(host, stack, "minecraft:max_damage") {
            i64::from(max)
        } else {
            0
        };
        v["max_damage"] = json!(max);
        v["durability_left"] = json!((max - i64::from(stack.damage())).max(0));
    }
    // `DataComponentPatch.CODEC`'s SNBT; a stack with no patch writes `{}` and has none.
    let components = host.item_to_snbt(stack);
    if components != "{}" {
        v["components"] = json!(components);
    }
    v
}

/// A slot's stack with its slot id, or `{"slot": N, "item": null}` when it is empty.
pub fn slot_value(host: &dyn Host, slot: usize, stack: Option<&ItemStack>) -> Value {
    match stack {
        Some(stack) => {
            let mut v = stack_value(host, stack);
            v["slot"] = json!(slot);
            v
        }
        None => json!({ "slot": slot, "item": null }),
    }
}

/// How many of each item the stacks hold, by item id.
pub fn counts<'a>(
    host: &dyn Host,
    stacks: impl Iterator<Item = &'a ItemStack>,
) -> BTreeMap<String, i64> {
    let mut map = BTreeMap::new();
    for stack in stacks {
        *map.entry(item_id(host, stack)).or_insert(0) += i64::from(stack.count());
    }
    map
}

/// `[[id, level], ...]` of an enchantments component (`minecraft:enchantments`,
/// `minecraft:stored_enchantments`): its levels map, or the older `{"levels": {...}}` form.
fn enchantment_levels(host: &dyn Host, stack: &ItemStack, id: &str) -> Vec<Value> {
    let Some(tag) = component(host, stack, id) else {
        return Vec::new();
    };
    let Tag::Compound(levels) = tag.get("levels").unwrap_or(&tag) else {
        return Vec::new();
    };
    levels
        .iter()
        .filter_map(|(id, level)| {
            if let Tag::Int(level) = level {
                Some(json!([id.to_string_lossy(), level]))
            } else {
                None
            }
        })
        .collect()
}

/// A text component's plain text, from its NBT form (a string, or a compound).
fn plain_text(host: &dyn Host, tag: &Tag) -> Option<String> {
    if let Tag::String(s) = tag {
        return Some(s.to_string_lossy());
    }
    let text = host.text_from_nbt(tag).ok()??;
    Some(host.text_string(&text))
}

fn string_field(tag: &Tag, key: &str) -> Option<String> {
    if let Tag::String(s) = tag.get(key)? {
        Some(s.to_string_lossy())
    } else {
        None
    }
}

/// The stack as `menu` writes it: item, count and damage, its enchantments, stored
/// enchantments, repair cost, custom name, potion and armour trim.
pub fn menu_stack_value(host: &dyn Host, stack: &ItemStack) -> Value {
    let repair_cost = if let Some(Tag::Int(cost)) = component(host, stack, "minecraft:repair_cost")
    {
        cost
    } else {
        0
    };
    let custom_name =
        component(host, stack, "minecraft:custom_name").and_then(|name| plain_text(host, &name));
    // `PotionContents`: the `potion` field, or the bare id form.
    let potion = component(host, stack, "minecraft:potion_contents").and_then(|p| {
        if let Tag::String(id) = &p {
            Some(id.to_string_lossy())
        } else {
            string_field(&p, "potion")
        }
    });
    let trim = component(host, stack, "minecraft:trim").and_then(|trim| {
        Some(json!([
            string_field(&trim, "material")?,
            string_field(&trim, "pattern")?
        ]))
    });
    json!({
        "item": item_id(host, stack),
        "count": stack.count(),
        "damage": stack.damage(),
        "enchantments": enchantment_levels(host, stack, "minecraft:enchantments"),
        "stored_enchantments": enchantment_levels(host, stack, "minecraft:stored_enchantments"),
        "repair_cost": repair_cost,
        "custom_name": custom_name,
        "potion": potion,
        "trim": trim,
    })
}
