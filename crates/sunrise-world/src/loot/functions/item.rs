//! Item-shaping loot functions: `set_item`, `set_damage`, `furnace_smelt`, `set_potion`, `set_random_potion`, `set_stew_effect`, `set_ominous_bottle_amplifier`.
#![deny(clippy::wildcard_enum_match_arm)]
use super::super::access::{LootCx, LootError, LootItems};
use super::super::bind::LootGeneration;
use super::super::providers::eval_int;
use super::super::schema::FunctionBody;
use super::super::visit::VisitStack;

/// A function whose vanilla step reads a fact `LootItems` does not expose yet: it fails loudly instead of guessing.
pub(super) fn unsupported(function: &str, capability: &str) -> LootError {
    LootError::Effect(format!("{function} needs the {capability} capability"))
}

pub(super) fn apply<I: LootItems>(
    gen_: &LootGeneration,
    body: &FunctionBody,
    mut stack: I::Candidate,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
) -> Result<I::Candidate, LootError> {
    let items = cx.ops.items;
    match body {
        FunctionBody::SetItem { item } => {
            let id = items.registries().item_id(*item).ok_or_else(|| {
                LootError::Effect(format!(
                    "set_item: item row {} has no registered id",
                    item.0
                ))
            })?;
            items.edit(&mut stack).set_item_id(id.as_str());
        }
        FunctionBody::SetDamage { .. } => {
            return Err(unsupported("set_damage", "item max damage"));
        }
        FunctionBody::FurnaceSmelt { .. } => {
            return Err(unsupported("furnace_smelt", "smelting recipe"));
        }
        FunctionBody::SetPotion { id } => {
            items
                .edit(&mut stack)
                .set_potion_id(Some(id.as_str().to_owned()));
        }
        FunctionBody::SetRandomPotion { options } => {
            let Some(set) = options else {
                return Err(unsupported("set_random_potion", "potion registry listing"));
            };
            let node = gen_.holder_set(*set);
            if node.tag.is_some() {
                return Err(unsupported("set_random_potion", "holder set tag listing"));
            }
            if !node.ids.is_empty() {
                let size = i32::try_from(node.ids.len()).map_err(|_| {
                    LootError::Effect("set_random_potion: option list exceeds i32".into())
                })?;
                let pick = cx.stream.next_int_bound(size)?;
                let potion = &node.ids[pick as usize];
                items
                    .edit(&mut stack)
                    .set_potion_id(Some(potion.as_str().to_owned()));
            }
        }
        FunctionBody::SetStewEffect { .. } => {
            return Err(unsupported(
                "set_stew_effect",
                "mob effect instantaneous flag",
            ));
        }
        FunctionBody::SetOminousBottleAmplifier { amplifier } => {
            let value = eval_int(gen_, *amplifier, cx, visit)?.clamp(0, 4);
            items.edit(&mut stack).set_ominous_amplifier(Some(value));
        }
        FunctionBody::SetCount { .. }
        | FunctionBody::EnchantWithLevels { .. }
        | FunctionBody::EnchantRandomly { .. }
        | FunctionBody::SetEnchantments { .. }
        | FunctionBody::SetCustomData { .. }
        | FunctionBody::SetComponents { .. }
        | FunctionBody::EnchantedCountIncrease { .. }
        | FunctionBody::SetAttributes { .. }
        | FunctionBody::SetName { .. }
        | FunctionBody::ExplorationMap { .. }
        | FunctionBody::CopyName { .. }
        | FunctionBody::SetContents { .. }
        | FunctionBody::ModifyContents { .. }
        | FunctionBody::Filtered { .. }
        | FunctionBody::LimitCount { .. }
        | FunctionBody::ApplyBonus { .. }
        | FunctionBody::SetLootTable { .. }
        | FunctionBody::ExplosionDecay
        | FunctionBody::SetLore { .. }
        | FunctionBody::FillPlayerHead { .. }
        | FunctionBody::CopyCustomData { .. }
        | FunctionBody::CopyState { .. }
        | FunctionBody::SetBannerPattern { .. }
        | FunctionBody::SetRandomDyes { .. }
        | FunctionBody::SetInstrument { .. }
        | FunctionBody::Sequence { .. }
        | FunctionBody::CopyComponents { .. }
        | FunctionBody::SetFireworks { .. }
        | FunctionBody::SetFireworkExplosion { .. }
        | FunctionBody::SetBookCover { .. }
        | FunctionBody::SetWrittenBookPages { .. }
        | FunctionBody::SetWritableBookPages { .. }
        | FunctionBody::ToggleTooltips { .. }
        | FunctionBody::SetCustomModelData { .. }
        | FunctionBody::Discard
        | FunctionBody::Registered(_) => {
            return Err(LootError::Effect(format!(
                "function {:?} was routed to the item module",
                body.kind()
            )));
        }
    }
    Ok(stack)
}
