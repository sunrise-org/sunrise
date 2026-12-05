//! Display loot functions: `set_name`, `copy_name`, `set_lore`, `fill_player_head`, `exploration_map`, `set_random_dyes`, `toggle_tooltips`.
#![deny(clippy::wildcard_enum_match_arm)]
use super::super::access::{LootCx, LootError, LootFacts, LootItems};
use super::super::bind::LootGeneration;
use super::super::kinds::{ContextArg, EntityTarget};
use super::super::providers::eval_int;
use super::super::schema::FunctionBody;
use super::super::visit::VisitStack;
use super::components::{
    Patched, arg_entity, clear_patch, existing_compound, existing_list, is_empty, json_tag,
    list_op, patched, put_component, target_entity,
};
use super::item::unsupported;
use crate::rows::RowRegistry;
use serde_json::Value;
use sunrise_core::identifier::Identifier;
use sunrise_core::mth;
use sunrise_core::nbt::{JavaString, Tag, numeric_int};
use sunrise_core::position::BlockPos;

const CUSTOM_NAME: &str = "minecraft:custom_name";
const LORE: &str = "minecraft:lore";
const TOOLTIP_DISPLAY: &str = "minecraft:tooltip_display";
const DYED_COLOR: &str = "minecraft:dyed_color";

/// `DyeColor.getTextureDiffuseColor` in `DyeColor.VALUES` order.
const DYE_COLORS: [i32; 16] = [
    16_383_998, 16_351_261, 13_061_821, 3_847_130, 16_701_501, 8_439_583, 15_961_002, 4_673_362,
    10_329_495, 1_481_884, 8_991_416, 3_949_738, 8_606_770, 6_192_150, 11_546_150, 1_908_001,
];

/// Whether `ComponentUtils.resolve` would rewrite this text: it only touches selector, score and nbt contents.
fn needs_resolution(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            ["selector", "score", "nbt"]
                .iter()
                .any(|key| map.contains_key(*key))
                || map.values().any(needs_resolution)
        }
        Value::Array(list) => list.iter().any(needs_resolution),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => false,
    }
}

/// `SetNameFunction.createResolver` is the identity without an entity in context; with one it needs a command source.
fn ensure_resolvable<'a>(
    facts: &LootFacts<'_>,
    entity: Option<EntityTarget>,
    lines: impl IntoIterator<Item = &'a Value>,
    function: &str,
) -> Result<(), LootError> {
    let Some(target) = entity else {
        return Ok(());
    };
    if target_entity(facts, target).is_some() && lines.into_iter().any(needs_resolution) {
        return Err(unsupported(function, "text component resolution"));
    }
    Ok(())
}

pub(super) fn apply<I: LootItems>(
    gen_: &LootGeneration,
    body: &FunctionBody,
    mut stack: I::Candidate,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
) -> Result<I::Candidate, LootError> {
    let items = cx.ops.items;
    let facts = cx.ops.facts;
    match body {
        FunctionBody::SetName {
            name,
            entity,
            target,
        } => {
            let Some(name) = name else {
                return Ok(stack);
            };
            ensure_resolvable(facts, *entity, std::slice::from_ref(name), "set_name")?;
            let id = format!("minecraft:{}", target.id());
            let edit = items.edit(&mut stack);
            clear_patch(edit, &id);
            edit.set_name_value(id, name.clone());
        }
        FunctionBody::CopyName { source } => {
            let custom_name = match source {
                ContextArg::This
                | ContextArg::Attacker
                | ContextArg::DirectAttacker
                | ContextArg::AttackingPlayer
                | ContextArg::TargetEntity
                | ContextArg::InteractingEntity => arg_entity(facts, *source).map(|entity| {
                    entity
                        .lazy
                        .nbt()
                        .and_then(|nbt| nbt.compound().get_str("CustomName"))
                        .cloned()
                }),
                ContextArg::BlockEntity => facts
                    .block
                    .and_then(|block| block.entity)
                    .and_then(|entity| entity.compound().get_str("CustomName"))
                    .map(|name| Some(name.clone())),
                ContextArg::Tool | ContextArg::Container => None,
            };
            if let Some(name) = custom_name {
                put_component(items.edit(&mut stack), CUSTOM_NAME, name);
            }
        }
        FunctionBody::SetLore {
            lore,
            operation,
            entity,
        } => {
            ensure_resolvable(facts, *entity, lore.iter(), "set_lore")?;
            let lines = lore
                .iter()
                .map(|line| json_tag("set_lore", line))
                .collect::<Result<Vec<_>, _>>()?;
            let edit = items.edit(&mut stack);
            let old = existing_list(edit.as_view(), LORE);
            put_component(
                edit,
                LORE,
                Some(Tag::List(list_op(*operation, old, lines, 256))),
            );
        }
        FunctionBody::FillPlayerHead { entity } => {
            let head = items.edit(&mut stack).as_view().item_id() == "minecraft:player_head";
            if let (true, Some(donor)) = (head, target_entity(facts, *entity)) {
                let player = Identifier::parse("minecraft:player")
                    .map_err(|error| LootError::Registered(error.to_string()))?;
                let row = items.registries().row(RowRegistry::ENTITY_TYPE, &player);
                if row == Some(donor.row.0) {
                    return Err(unsupported("fill_player_head", "player game profile read"));
                }
            }
        }
        FunctionBody::ExplorationMap {
            destination,
            search_radius,
            skip_existing_chunks,
            ..
        } => {
            if is_empty(items.edit(&mut stack).as_view()) {
                return Ok(stack);
            }
            let Some(origin) = facts.origin else {
                return Ok(stack);
            };
            let at = BlockPos::new(
                mth::floor(origin.x),
                mth::floor(origin.y),
                mth::floor(origin.z),
            );
            let found = cx.ops.effects.nearest_structure(
                *destination,
                at,
                *search_radius,
                *skip_existing_chunks,
            );
            if found.is_some() {
                return Err(unsupported("exploration_map", "map centre in MapSpec"));
            }
        }
        FunctionBody::SetRandomDyes { number_of_dyes } => {
            let rolls = eval_int(gen_, *number_of_dyes, cx, visit)?;
            if rolls <= 0 {
                return Ok(stack);
            }
            let current = match patched(items.edit(&mut stack).as_view(), DYED_COLOR) {
                Patched::Set(tag) => Some(numeric_int(tag).ok_or_else(|| {
                    LootError::Effect("set_random_dyes: dyed_color is not a colour".into())
                })?),
                Patched::Removed | Patched::Untouched => None,
            };
            let (mut red, mut green, mut blue, mut intensity, mut count) =
                (0i32, 0i32, 0i32, 0i32, 0i32);
            let mut add = |rgb: i32| {
                let (r, g, b) = ((rgb >> 16) & 255, (rgb >> 8) & 255, rgb & 255);
                red = red.wrapping_add(r);
                green = green.wrapping_add(g);
                blue = blue.wrapping_add(b);
                intensity = intensity.wrapping_add(r.max(g.max(b)));
                count = count.wrapping_add(1);
            };
            if let Some(rgb) = current {
                add(rgb);
            }
            for _ in 0..rolls {
                let pick = usize::try_from(cx.stream.next_int_bound(16)?).unwrap_or(0);
                let dye = DYE_COLORS.get(pick).copied().ok_or_else(|| {
                    LootError::Effect("set_random_dyes: dye pick out of range".into())
                })?;
                add(dye);
            }
            let (r, g, b) = (red / count, green / count, blue / count);
            let average = intensity as f32 / count as f32;
            let top = r.max(g.max(b)) as f32;
            let scale = |channel: i32| (channel as f32 * average / top) as i32;
            let rgb = (scale(r) << 16) | (scale(g) << 8) | scale(b);
            let edit = items.edit(&mut stack);
            edit.set_count(1);
            put_component(edit, DYED_COLOR, Some(Tag::Int(rgb)));
        }
        FunctionBody::ToggleTooltips { toggles } => {
            let edit = items.edit(&mut stack);
            let mut display = existing_compound(edit.as_view(), TOOLTIP_DISPLAY);
            let mut hidden = if let Some(Tag::List(list)) = display.remove_str("hidden_components")
            {
                list
            } else {
                Vec::new()
            };
            for (component, shown) in toggles.iter() {
                let name = component.as_str();
                let at = hidden.iter().position(
                    |tag| matches!(tag, Tag::String(value) if *value == JavaString::from(name)),
                );
                match (*shown, at) {
                    (true, Some(position)) => {
                        hidden.remove(position);
                    }
                    (false, None) => hidden.push(Tag::String(name.into())),
                    (true, None) | (false, Some(_)) => {}
                }
            }
            if !hidden.is_empty() {
                display.insert("hidden_components".into(), Tag::List(hidden));
            }
            if display.is_empty() {
                clear_patch(edit, TOOLTIP_DISPLAY);
            } else {
                put_component(edit, TOOLTIP_DISPLAY, Some(Tag::Compound(display)));
            }
        }
        FunctionBody::SetCount { .. }
        | FunctionBody::SetItem { .. }
        | FunctionBody::EnchantWithLevels { .. }
        | FunctionBody::EnchantRandomly { .. }
        | FunctionBody::SetEnchantments { .. }
        | FunctionBody::SetCustomData { .. }
        | FunctionBody::SetComponents { .. }
        | FunctionBody::FurnaceSmelt { .. }
        | FunctionBody::EnchantedCountIncrease { .. }
        | FunctionBody::SetDamage { .. }
        | FunctionBody::SetAttributes { .. }
        | FunctionBody::SetStewEffect { .. }
        | FunctionBody::SetContents { .. }
        | FunctionBody::ModifyContents { .. }
        | FunctionBody::Filtered { .. }
        | FunctionBody::LimitCount { .. }
        | FunctionBody::ApplyBonus { .. }
        | FunctionBody::SetLootTable { .. }
        | FunctionBody::ExplosionDecay
        | FunctionBody::CopyCustomData { .. }
        | FunctionBody::CopyState { .. }
        | FunctionBody::SetBannerPattern { .. }
        | FunctionBody::SetPotion { .. }
        | FunctionBody::SetRandomPotion { .. }
        | FunctionBody::SetInstrument { .. }
        | FunctionBody::Sequence { .. }
        | FunctionBody::CopyComponents { .. }
        | FunctionBody::SetFireworks { .. }
        | FunctionBody::SetFireworkExplosion { .. }
        | FunctionBody::SetBookCover { .. }
        | FunctionBody::SetWrittenBookPages { .. }
        | FunctionBody::SetWritableBookPages { .. }
        | FunctionBody::SetOminousBottleAmplifier { .. }
        | FunctionBody::SetCustomModelData { .. }
        | FunctionBody::Discard
        | FunctionBody::Registered(_) => {
            return Err(LootError::Effect(format!(
                "function {:?} was routed to the display module",
                body.kind()
            )));
        }
    }
    Ok(stack)
}
