//! Container loot functions: `set_contents`, `modify_contents`, `set_loot_table`.
#![deny(clippy::wildcard_enum_match_arm)]
use super::super::access::{LootCx, LootError, LootItems};
use super::super::bind::LootGeneration;
use super::super::schema::FunctionBody;
use super::super::visit::VisitStack;
use super::components::{is_empty, put_component};
use super::item::unsupported;
use sunrise_core::nbt::{Compound, Tag};

const CONTAINER_LOOT: &str = "minecraft:container_loot";

pub(super) fn apply<I: LootItems>(
    _gen_: &LootGeneration,
    body: &FunctionBody,
    mut stack: I::Candidate,
    cx: &mut LootCx<'_, '_, I>,
    _visit: &mut VisitStack,
) -> Result<I::Candidate, LootError> {
    let items = cx.ops.items;
    match body {
        FunctionBody::SetContents { .. } => {
            if is_empty(items.edit(&mut stack).as_view()) {
                return Ok(stack);
            }
            return Err(unsupported(
                "set_contents",
                "candidate-to-component encoding",
            ));
        }
        FunctionBody::ModifyContents { .. } => {
            if is_empty(items.edit(&mut stack).as_view()) {
                return Ok(stack);
            }
            return Err(unsupported(
                "modify_contents",
                "component-to-candidate decoding",
            ));
        }
        FunctionBody::SetLootTable {
            loot_table_id,
            seed,
        } => {
            let edit = items.edit(&mut stack);
            if is_empty(edit.as_view()) {
                return Ok(stack);
            }
            let mut loot = Compound::new();
            loot.insert(
                "loot_table".into(),
                Tag::String(loot_table_id.as_str().into()),
            );
            if *seed != 0 {
                loot.insert("seed".into(), Tag::Long(*seed));
            }
            put_component(edit, CONTAINER_LOOT, Some(Tag::Compound(loot)));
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
        | FunctionBody::SetName { .. }
        | FunctionBody::ExplorationMap { .. }
        | FunctionBody::SetStewEffect { .. }
        | FunctionBody::CopyName { .. }
        | FunctionBody::Filtered { .. }
        | FunctionBody::LimitCount { .. }
        | FunctionBody::ApplyBonus { .. }
        | FunctionBody::ExplosionDecay
        | FunctionBody::SetLore { .. }
        | FunctionBody::FillPlayerHead { .. }
        | FunctionBody::CopyCustomData { .. }
        | FunctionBody::CopyState { .. }
        | FunctionBody::SetBannerPattern { .. }
        | FunctionBody::SetPotion { .. }
        | FunctionBody::SetRandomDyes { .. }
        | FunctionBody::SetRandomPotion { .. }
        | FunctionBody::SetInstrument { .. }
        | FunctionBody::Sequence { .. }
        | FunctionBody::CopyComponents { .. }
        | FunctionBody::SetFireworks { .. }
        | FunctionBody::SetFireworkExplosion { .. }
        | FunctionBody::SetBookCover { .. }
        | FunctionBody::SetWrittenBookPages { .. }
        | FunctionBody::SetWritableBookPages { .. }
        | FunctionBody::ToggleTooltips { .. }
        | FunctionBody::SetOminousBottleAmplifier { .. }
        | FunctionBody::SetCustomModelData { .. }
        | FunctionBody::Discard
        | FunctionBody::Registered(_) => {
            return Err(LootError::Effect(format!(
                "function {:?} was routed to the contents module",
                body.kind()
            )));
        }
    }
    Ok(stack)
}
