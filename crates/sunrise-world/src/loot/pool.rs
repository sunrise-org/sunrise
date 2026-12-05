//! Pools and entries: lazy expansion into weighted offers, luck and quality, and creating the chosen offer.
#![deny(clippy::wildcard_enum_match_arm)]
use super::access::{HolderSetRef, LootCx, LootError, LootItems};
use super::bind::LootGeneration;
use super::conditions::test_optional;
use super::eval::{self, Out, unsupported};
use super::providers::{eval_float, eval_int};
use super::schema::EntryBody;
use super::tree::{EntryId, EntryNode, FunctionId, PoolId, PoolNode, SlotSourceId, TableId};
use super::visit::VisitStack;
use crate::rows::ItemRow;
use sunrise_core::{identifier::Identifier, mth};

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
                for &row in member_rows(gen_, *items)? {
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

/// The item rows of a listed holder set; a `#tag` has no member list in `LootRegistries`.
fn member_rows(gen_: &LootGeneration, set: HolderSetRef) -> Result<&[u32], LootError> {
    let node = gen_.holder_set(set);
    match &node.tag {
        Some(tag) => Err(unsupported(&format!(
            "listing the members of the tag entry #{tag}"
        ))),
        None => Ok(&node.rows),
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
            for &row in member_rows(gen_, set)? {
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
        Source::Slots(slot_source) => Err(unsupported(&format!(
            "a slots entry ({slot_source:?}): copying a slot's stack into a candidate"
        ))),
        Source::Table(table) => eval::table_into(gen_, table, cx, visit, out),
        Source::Tables(tables) => {
            for &table in tables {
                eval::table_into(gen_, table, cx, visit, out)?;
            }
            Ok(())
        }
    }
}
