//! Enchantment loot functions: `enchant_with_levels`, `enchant_randomly`, `set_enchantments`.
#![deny(clippy::wildcard_enum_match_arm)]
use super::super::access::{LootCx, LootError, LootItems};
use super::super::bind::LootGeneration;
use super::super::providers::eval_int;
use super::super::schema::FunctionBody;
use super::super::visit::VisitStack;
use super::item::unsupported;

const BOOK: &str = "minecraft:book";
const ENCHANTED_BOOK: &str = "minecraft:enchanted_book";

pub(super) fn apply<I: LootItems>(
    gen_: &LootGeneration,
    body: &FunctionBody,
    mut stack: I::Candidate,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
) -> Result<I::Candidate, LootError> {
    let items = cx.ops.items;
    match body {
        FunctionBody::EnchantWithLevels { .. } => {
            return Err(unsupported(
                "enchant_with_levels",
                "enchantment registry (enchantable value, costs, weights, exclusivity)",
            ));
        }
        FunctionBody::EnchantRandomly { .. } => {
            return Err(unsupported(
                "enchant_randomly",
                "enchantment registry (levels, item support, exclusivity)",
            ));
        }
        FunctionBody::SetEnchantments { enchantments, add } => {
            if items.edit(&mut stack).item_id() == BOOK {
                items.edit(&mut stack).set_item_id(ENCHANTED_BOOK);
            }
            let mut levels = items.edit(&mut stack).enchantments().to_vec();
            // Map.copyOf order is salted per JVM run, so the bound order is the stable choice.
            for (id, provider) in enchantments.iter() {
                let drawn = eval_int(gen_, *provider, cx, visit)?;
                let slot = levels.iter().position(|(name, _)| name == id.as_str());
                let base = if *add {
                    slot.map_or(0, |at| levels[at].1)
                } else {
                    0
                };
                let level = base.wrapping_add(drawn).clamp(0, 255);
                match (slot, level) {
                    (Some(at), 0) => {
                        levels.remove(at);
                    }
                    (Some(at), level) => levels[at].1 = level,
                    (None, 0) => {}
                    (None, level) => levels.push((id.as_str().to_owned(), level)),
                }
            }
            items.edit(&mut stack).set_enchantments(levels);
        }
        FunctionBody::SetCount { .. }
        | FunctionBody::SetItem { .. }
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
                "function {:?} was routed to the enchant module",
                body.kind()
            )));
        }
    }
    Ok(stack)
}
