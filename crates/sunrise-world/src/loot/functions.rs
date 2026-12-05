//! Exhaustive routing of every bound loot function body to its owning submodule.
#![deny(clippy::wildcard_enum_match_arm)]
pub mod books;
pub mod components;
pub mod contents;
pub mod count;
pub mod display;
pub mod enchant;
pub mod item;

use super::access::{LootCx, LootError, LootItems, LootRegistries, RegisteredCall};
use super::bind::LootGeneration;
use super::eval::{apply_function, registered_failure, unsupported};
use super::item_predicates;
use super::schema::FunctionBody;
use super::visit::VisitStack;
use crate::rows::RowRegistry;
use std::cell::Cell;
use sunrise_core::identifier::Identifier;

/// Applies one function body to a candidate; its condition and visit-stack entry were handled by `apply_function`.
pub(super) fn route<I: LootItems>(
    gen_: &LootGeneration,
    body: &FunctionBody,
    stack: I::Candidate,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
) -> Result<I::Candidate, LootError> {
    match body {
        FunctionBody::Sequence { functions } => {
            let mut stack = stack;
            for &function in functions.iter() {
                stack = apply_function(gen_, function, stack, cx, visit)?;
            }
            Ok(stack)
        }
        FunctionBody::Filtered {
            item_filter,
            on_pass,
            on_fail,
        } => {
            let mut stack = stack;
            let held = filter_holds(item_filter, &mut stack, cx)?;
            let branch = if held { on_pass } else { on_fail };
            match branch {
                Some(function) => apply_function(gen_, *function, stack, cx, visit),
                None => Ok(stack),
            }
        }
        FunctionBody::Discard => {
            let mut stack = stack;
            let edit = cx.ops.items.edit(&mut stack);
            edit.set_item_id("minecraft:air");
            edit.set_count(0);
            Ok(stack)
        }
        FunctionBody::Registered(rule) => {
            let mut stack = stack;
            let items = cx.ops.items;
            let call = RegisteredCall {
                facts: cx.ops.facts,
                rows: items.registries(),
                reads: cx.ops.reads,
                stream: &mut *cx.stream,
            };
            rule.rule
                .apply(call, items.edit(&mut stack))
                .map_err(|error| {
                    registered_failure(error, "function", &rule.kind, &rule.location)
                })?;
            Ok(stack)
        }
        FunctionBody::SetCount { .. }
        | FunctionBody::LimitCount { .. }
        | FunctionBody::ApplyBonus { .. }
        | FunctionBody::EnchantedCountIncrease { .. }
        | FunctionBody::ExplosionDecay => count::apply(gen_, body, stack, cx, visit),
        FunctionBody::EnchantWithLevels { .. }
        | FunctionBody::EnchantRandomly { .. }
        | FunctionBody::SetEnchantments { .. } => enchant::apply(gen_, body, stack, cx, visit),
        FunctionBody::SetItem { .. }
        | FunctionBody::SetDamage { .. }
        | FunctionBody::FurnaceSmelt { .. }
        | FunctionBody::SetPotion { .. }
        | FunctionBody::SetRandomPotion { .. }
        | FunctionBody::SetStewEffect { .. }
        | FunctionBody::SetOminousBottleAmplifier { .. } => {
            item::apply(gen_, body, stack, cx, visit)
        }
        FunctionBody::SetComponents { .. }
        | FunctionBody::SetCustomData { .. }
        | FunctionBody::CopyCustomData { .. }
        | FunctionBody::CopyComponents { .. }
        | FunctionBody::CopyState { .. }
        | FunctionBody::SetAttributes { .. }
        | FunctionBody::SetInstrument { .. }
        | FunctionBody::SetCustomModelData { .. } => {
            components::apply(gen_, body, stack, cx, visit)
        }
        FunctionBody::SetContents { .. }
        | FunctionBody::ModifyContents { .. }
        | FunctionBody::SetLootTable { .. } => contents::apply(gen_, body, stack, cx, visit),
        FunctionBody::SetBookCover { .. }
        | FunctionBody::SetWrittenBookPages { .. }
        | FunctionBody::SetWritableBookPages { .. }
        | FunctionBody::SetBannerPattern { .. }
        | FunctionBody::SetFireworks { .. }
        | FunctionBody::SetFireworkExplosion { .. } => books::apply(gen_, body, stack, cx, visit),
        FunctionBody::SetName { .. }
        | FunctionBody::CopyName { .. }
        | FunctionBody::SetLore { .. }
        | FunctionBody::FillPlayerHead { .. }
        | FunctionBody::ExplorationMap { .. }
        | FunctionBody::SetRandomDyes { .. }
        | FunctionBody::ToggleTooltips { .. } => display::apply(gen_, body, stack, cx, visit),
    }
}

/// `FilteredFunction`'s `item_filter`, with tag membership answered by the registry rows.
fn filter_holds<I: LootItems>(
    filter: &serde_json::Value,
    stack: &mut I::Candidate,
    cx: &mut LootCx<'_, '_, I>,
) -> Result<bool, LootError> {
    let items = cx.ops.items;
    let registries = items.registries();
    let unanswered = Cell::new(None::<String>);
    let held = {
        let view = items.edit(stack).as_view();
        item_predicates::matches(filter, view, |registry, tag, id| {
            member(registries, registry, tag, id).unwrap_or_else(|| {
                unanswered.set(Some(registry.to_owned()));
                false
            })
        })
    };
    match unanswered.take() {
        Some(registry) => Err(unsupported(&format!(
            "item_filter membership in a {registry} tag"
        ))),
        None => Ok(held),
    }
}

/// Whether `id` is in `tag` of `registry`, or `None` for a registry that has no row table.
fn member(registries: &dyn LootRegistries, registry: &str, tag: &str, id: &str) -> Option<bool> {
    let registry = match registry.strip_prefix("minecraft:").unwrap_or(registry) {
        "item" => RowRegistry::ITEM,
        "block" => RowRegistry::BLOCK,
        "entity_type" => RowRegistry::ENTITY_TYPE,
        "damage_type" => RowRegistry::DAMAGE_TYPE,
        _ => return None,
    };
    let tag = Identifier::parse(tag.strip_prefix('#').unwrap_or(tag)).ok()?;
    let id = Identifier::parse(id).ok()?;
    match registries.row(registry, &id) {
        Some(row) => Some(registries.has_tag(registry, &tag, row)),
        None => Some(false),
    }
}
