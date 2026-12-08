//! Pools and entries: lazy expansion into weighted offers, luck and quality, and creating the chosen offer.
#![deny(clippy::wildcard_enum_match_arm)]
use super::LootStackAccess;
use super::access::{
    HolderSetRef, LootCx, LootError, LootFacts, LootItems, LootSlotSource, SlotRange,
};
use super::bind::LootGeneration;
use super::conditions::{target_facts, test_optional};
use super::eval::{self, Out};
use super::functions::{contains_tag, filter_holds};
use super::item_predicates::{self, ComponentStack};
use super::kinds::{ContextArg, EntityTarget};
use super::providers::{eval_float, eval_int};
use super::schema::{EntryBody, SlotSourceBody};
use super::tree::{EntryId, EntryNode, FunctionId, PoolId, PoolNode, SlotSourceId, TableId};
use super::visit::VisitStack;
use crate::rows::{ItemRow, RowRegistry};
use std::borrow::Cow;
use sunrise_core::{identifier::Identifier, mth, nbt::Compound};

/// Where an expanded entry sends each offer, with the context it must keep using.
pub(super) type Emit<'o, 'g, I> = &'o mut dyn FnMut(
    &mut LootCx<'_, '_, I>,
    &mut VisitStack,
    Offered<'g>,
) -> Result<(), LootError>;

#[derive(Clone, Copy)]
enum Source<'g> {
    Empty,
    Item(ItemRow),
    Dynamic(&'g Identifier),
    Slots(SlotSourceId),
    Table(TableId),
    Tables(&'g [TableId]),
    Members(HolderSetRef),
}

/// A `LootPoolEntry`: its weight at the roll's luck, what it creates and the modifiers it passes through.
pub(super) struct Offered<'g> {
    weight: i32,
    source: Source<'g>,
    modifiers: Box<[FunctionId]>,
}

/// `UniformContainerBase.EntryBase.getWeight`: `max(floor(weight + quality * luck), 0)` in f32.
fn entry_weight(weight: i32, quality: i32, luck: f32) -> i32 {
    mth::floor_f32(weight as f32 + quality as f32 * luck).max(0)
}

/// `LootPool.addRandomItems`: the pool condition, the pool modifier, then `rolls + floor(bonus_rolls * luck)` weighted picks.
pub(super) fn roll_pool<I: LootItems>(
    gen_: &LootGeneration,
    id: PoolId,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
    out: Out<'_, I>,
) -> Result<(), LootError> {
    let node = gen_.pool(id);
    if !test_optional(gen_, node.condition, cx, visit)? {
        return Ok(());
    }
    eval::chain(gen_, node.modifier.as_slice(), out, |out| {
        let rolls = eval_int(gen_, node.rolls, cx, visit)?;
        let bonus = eval_float(gen_, node.bonus_rolls, cx, visit)?;
        let count = rolls.wrapping_add(mth::floor_f32(bonus * cx.ops.facts.luck));
        for _ in 0..count {
            add_random_item(gen_, node, cx, visit, out)?;
        }
        Ok(())
    })
}

/// `LootPool.addRandomItem`: expand every entry, then pick one by weight; a single offer is made without a draw.
fn add_random_item<I: LootItems>(
    gen_: &LootGeneration,
    pool: &PoolNode,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
    out: Out<'_, I>,
) -> Result<(), LootError> {
    let mut offered = Vec::new();
    let mut parents = Vec::new();
    for &entry in pool.entries.iter() {
        expand_into(gen_, entry, cx, visit, &mut parents, &mut |_, _, offer| {
            if offer.weight > 0 {
                offered.push(offer);
            }
            Ok(())
        })?;
    }
    let total = offered
        .iter()
        .fold(0_i32, |sum, offer| sum.wrapping_add(offer.weight));
    if total == 0 || offered.is_empty() {
        return Ok(());
    }
    if let [only] = offered.as_slice() {
        return create(gen_, only, cx, visit, out);
    }
    let mut index = cx.stream.next_int_bound(total)?;
    for offer in &offered {
        index = index.wrapping_sub(offer.weight);
        if index < 0 {
            return create(gen_, offer, cx, visit, out);
        }
    }
    Ok(())
}

/// `LootPoolEntryContainer.expand`: the entry condition, then its offers; the result says whether the entry ran.
pub(super) fn expand_into<'g, I: LootItems>(
    gen_: &'g LootGeneration,
    id: EntryId,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
    parents: &mut Vec<FunctionId>,
    emit: Emit<'_, 'g, I>,
) -> Result<bool, LootError> {
    let node = gen_.entry(id);
    if !test_optional(gen_, node.condition, cx, visit)? {
        return Ok(false);
    }
    let depth = parents.len();
    parents.extend(node.modifier);
    let ran = expand_body(gen_, node, cx, visit, parents, emit);
    parents.truncate(depth);
    ran
}

fn expand_body<'g, I: LootItems>(
    gen_: &'g LootGeneration,
    node: &'g EntryNode,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
    parents: &mut Vec<FunctionId>,
    emit: Emit<'_, 'g, I>,
) -> Result<bool, LootError> {
    match &node.body {
        EntryBody::Empty { weight, quality } => {
            leaf(cx, visit, parents, emit, *weight, *quality, Source::Empty)
        }
        EntryBody::Item {
            name,
            weight,
            quality,
        } => leaf(
            cx,
            visit,
            parents,
            emit,
            *weight,
            *quality,
            Source::Item(*name),
        ),
        EntryBody::LootTable {
            value,
            expand,
            weight,
            quality,
        } => {
            if *expand {
                for &table in value.iter() {
                    leaf(
                        cx,
                        visit,
                        parents,
                        emit,
                        *weight,
                        *quality,
                        Source::Table(table),
                    )?;
                }
                Ok(true)
            } else {
                leaf(
                    cx,
                    visit,
                    parents,
                    emit,
                    *weight,
                    *quality,
                    Source::Tables(&value[..]),
                )
            }
        }
        EntryBody::Dynamic {
            name,
            weight,
            quality,
        } => leaf(
            cx,
            visit,
            parents,
            emit,
            *weight,
            *quality,
            Source::Dynamic(name),
        ),
        EntryBody::Tag {
            items,
            expand,
            weight,
            quality,
        } => {
            if *expand {
                let rows = member_rows(gen_, cx.ops.items, *items);
                for &row in rows.iter() {
                    leaf(
                        cx,
                        visit,
                        parents,
                        emit,
                        *weight,
                        *quality,
                        Source::Item(ItemRow(row)),
                    )?;
                }
                Ok(true)
            } else {
                leaf(
                    cx,
                    visit,
                    parents,
                    emit,
                    *weight,
                    *quality,
                    Source::Members(*items),
                )
            }
        }
        EntryBody::Slots {
            slot_source,
            weight,
            quality,
        } => leaf(
            cx,
            visit,
            parents,
            emit,
            *weight,
            *quality,
            Source::Slots(*slot_source),
        ),
        EntryBody::Alternatives { children } => {
            for &child in children.iter() {
                if expand_into(gen_, child, cx, visit, parents, emit)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        EntryBody::Sequence { children } => {
            for &child in children.iter() {
                if !expand_into(gen_, child, cx, visit, parents, emit)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        EntryBody::Group { children } => {
            for &child in children.iter() {
                expand_into(gen_, child, cx, visit, parents, emit)?;
            }
            Ok(true)
        }
    }
}

/// Emits one offer, carrying the enclosing containers' modifiers innermost first.
fn leaf<'g, I: LootItems>(
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
    parents: &[FunctionId],
    emit: Emit<'_, 'g, I>,
    weight: i32,
    quality: i32,
    source: Source<'g>,
) -> Result<bool, LootError> {
    let offer = Offered {
        weight: entry_weight(weight, quality, cx.ops.facts.luck),
        source,
        modifiers: parents.iter().rev().copied().collect(),
    };
    emit(cx, visit, offer)?;
    Ok(true)
}

/// The item rows of a holder set; a `#tag` lists its members as `Registry.getTagOrEmpty` does.
fn member_rows<'g, I: LootItems>(
    gen_: &'g LootGeneration,
    items: &I,
    set: HolderSetRef,
) -> Cow<'g, [u32]> {
    let node = gen_.holder_set(set);
    match &node.tag {
        Some(tag) => Cow::Owned(items.tag_rows(RowRegistry::ITEM, tag).unwrap_or_default()),
        None => Cow::Borrowed(&node.rows[..]),
    }
}

/// `LootPoolEntry.createItemStack`: every stack the offer makes passes through its modifiers before `out`.
pub(super) fn create<I: LootItems>(
    gen_: &LootGeneration,
    offer: &Offered<'_>,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
    out: Out<'_, I>,
) -> Result<(), LootError> {
    eval::chain(gen_, &offer.modifiers, out, |out| {
        produce(gen_, offer.source, cx, visit, out)
    })
}

fn produce<I: LootItems>(
    gen_: &LootGeneration,
    source: Source<'_>,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
    out: Out<'_, I>,
) -> Result<(), LootError> {
    match source {
        Source::Empty => Ok(()),
        Source::Item(row) => {
            let candidate = cx.ops.items.candidate(row, 1);
            out(cx, visit, candidate)
        }
        Source::Members(set) => {
            for &row in member_rows(gen_, cx.ops.items, set).iter() {
                let candidate = cx.ops.items.candidate(ItemRow(row), 1);
                out(cx, visit, candidate)?;
            }
            Ok(())
        }
        Source::Dynamic(name) => {
            let mut drops = Vec::new();
            if let Some(dynamic) = cx.ops.dynamic.as_deref_mut() {
                dynamic.drops(name, &mut |candidate| drops.push(candidate));
            }
            for candidate in drops {
                out(cx, visit, candidate)?;
            }
            Ok(())
        }
        Source::Slots(slot_source) => {
            let copies = provide_slots(gen_, slot_source, cx)?;
            for candidate in copies.into_iter().flatten() {
                out(cx, visit, candidate)?;
            }
            Ok(())
        }
        Source::Table(table) => eval::table_into(gen_, table, cx, visit, out),
        Source::Tables(tables) => {
            for &table in tables {
                eval::table_into(gen_, table, cx, visit, out)?;
            }
            Ok(())
        }
    }
}

/// `SlotSource.provide(...).itemCopies()`: one entry per slot in order, `None` for an empty stack's copy.
fn provide_slots<I: LootItems>(
    gen_: &LootGeneration,
    id: SlotSourceId,
    cx: &mut LootCx<'_, '_, I>,
) -> Result<Vec<Option<I::Candidate>>, LootError> {
    let items = cx.ops.items;
    match gen_.slot_source(id) {
        SlotSourceBody::Empty => Ok(Vec::new()),
        SlotSourceBody::Group { terms } => {
            let mut copies = Vec::new();
            for &term in terms.iter() {
                copies.extend(provide_slots(gen_, term, cx)?);
            }
            Ok(copies)
        }
        SlotSourceBody::Filtered {
            slot_source,
            item_filter,
        } => {
            let mut kept = Vec::new();
            for copy in provide_slots(gen_, *slot_source, cx)? {
                let held = match copy {
                    Some(mut candidate) => {
                        filter_holds(item_filter, &mut candidate, cx)?.then_some(Some(candidate))
                    }
                    None => item_predicates::matches(item_filter, &empty_stack(), |r, t, i| {
                        contains_tag(items, r, t, i)
                    })
                    .then_some(None),
                };
                kept.extend(held);
            }
            Ok(kept)
        }
        SlotSourceBody::LimitSlots { slot_source, limit } => {
            let mut copies = provide_slots(gen_, *slot_source, cx)?;
            copies.truncate(usize::try_from(*limit).unwrap_or(0));
            Ok(copies)
        }
        SlotSourceBody::Contents {
            slot_source,
            component,
        } => {
            let mut contents = Vec::new();
            for mut candidate in provide_slots(gen_, *slot_source, cx)?.into_iter().flatten() {
                let view = items.edit(&mut candidate).as_view();
                for mut inner in items.slot_contents(view, *component)? {
                    let empty = stack_is_empty(items.edit(&mut inner).as_view());
                    contents.push((!empty).then_some(inner));
                }
            }
            Ok(contents)
        }
        SlotSourceBody::SlotRange { source, slots } => {
            let name = slots.as_str().ok_or_else(|| {
                LootError::Effect(format!(
                    "slot_range slots is not a slot range name: {slots}"
                ))
            })?;
            let ids = slot_range_ids(name).ok_or_else(|| {
                LootError::Effect(format!("slot_range names an unknown slot range {name}"))
            })?;
            let facts = cx.ops.facts;
            let provider: Option<&dyn LootSlotSource> = match source {
                ContextArg::Container | ContextArg::BlockEntity => facts.container,
                ContextArg::Tool => None,
                ContextArg::This => entity_slots(facts, EntityTarget::This, &ids),
                ContextArg::Attacker => entity_slots(facts, EntityTarget::Attacker, &ids),
                ContextArg::DirectAttacker => {
                    entity_slots(facts, EntityTarget::DirectAttacker, &ids)
                }
                ContextArg::AttackingPlayer => {
                    entity_slots(facts, EntityTarget::AttackingPlayer, &ids)
                }
                ContextArg::TargetEntity => entity_slots(facts, EntityTarget::TargetEntity, &ids),
                ContextArg::InteractingEntity => {
                    entity_slots(facts, EntityTarget::InteractingEntity, &ids)
                }
            };
            let Some(provider) = provider else {
                return Ok(Vec::new());
            };
            let mut copies = Vec::new();
            for &slot in &ids {
                let Some(stack) = provider.stack(slot) else {
                    continue;
                };
                copies.push(if stack_is_empty(stack) {
                    None
                } else {
                    Some(items.from_view(stack)?)
                });
            }
            Ok(copies)
        }
    }
}

/// `SlotProvider.getSlotsFromRange` on an entity: its slots spanning `ids`, addressed by absolute slot id.
fn entity_slots<'a>(
    facts: &LootFacts<'a>,
    target: EntityTarget,
    ids: &[i32],
) -> Option<&'a dyn LootSlotSource> {
    let entity = target_facts(facts, target)?;
    Some(entity.lazy.slots(slot_span(ids)?))
}

/// The contiguous `SlotRange` covering `ids`, whose stacks are then read by absolute slot id.
pub(super) fn slot_span(ids: &[i32]) -> Option<SlotRange> {
    let first = ids.iter().copied().min()?;
    let last = ids.iter().copied().max()?;
    Some(SlotRange {
        first,
        count: last - first + 1,
    })
}

/// `ItemStack.isEmpty`: air or a count of zero or less.
pub(super) fn stack_is_empty(stack: &dyn LootStackAccess) -> bool {
    stack.count() <= 0 || stack.item_id() == "minecraft:air"
}

/// `ItemStack.EMPTY` as an item predicate reads it.
pub(super) fn empty_stack() -> ComponentStack {
    ComponentStack::new("minecraft:air", 0, &Compound::new())
}

/// `SlotRanges.nameToIds`: the slot ids a range name stands for, in vanilla order.
pub(super) fn slot_range_ids(name: &str) -> Option<Vec<i32>> {
    const RANGES: [(&str, i32, i32); 7] = [
        ("container.", 0, 54),
        ("hotbar.", 0, 9),
        ("inventory.", 9, 27),
        ("enderchest.", 200, 27),
        ("mob.inventory.", 300, 8),
        ("horse.", 500, 15),
        ("player.crafting.", 500, 4),
    ];
    const SINGLE: [(&str, &[i32]); 14] = [
        ("contents", &[0]),
        ("weapon", &[98]),
        ("weapon.mainhand", &[98]),
        ("weapon.offhand", &[99]),
        ("weapon.*", &[98, 99]),
        ("armor.head", &[103]),
        ("armor.chest", &[102]),
        ("armor.legs", &[101]),
        ("armor.feet", &[100]),
        ("armor.body", &[105]),
        ("armor.*", &[103, 102, 101, 100, 105]),
        ("saddle", &[106]),
        ("horse.chest", &[499]),
        ("player.cursor", &[499]),
    ];
    if let Some((_, ids)) = SINGLE.iter().find(|(single, _)| *single == name) {
        return Some(ids.to_vec());
    }
    RANGES.iter().find_map(|&(prefix, offset, size)| {
        let rest = name.strip_prefix(prefix)?;
        if rest == "*" {
            return Some((offset..offset + size).collect());
        }
        let index: i32 = rest.parse().ok()?;
        (rest == index.to_string() && (0..size).contains(&index)).then(|| vec![offset + index])
    })
}
