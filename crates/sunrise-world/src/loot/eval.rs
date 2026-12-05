//! The loot evaluator core: nested tables, function application and root completion on one stream.
#![deny(clippy::wildcard_enum_match_arm)]
use super::access::{
    LootCx, LootError, LootItems, LootRootModifier, RootModifierError, apply_root_modifiers,
};
use super::bind::LootGeneration;
use super::conditions::test_optional;
use super::functions;
use super::pool;
use super::tree::{EntryId, FunctionId, TableId};
use super::visit::VisitStack;

/// Where a producer sends each candidate, with the context it must keep using.
pub(super) type Out<'o, I> = &'o mut dyn FnMut(
    &mut LootCx<'_, '_, I>,
    &mut VisitStack,
    <I as LootItems>::Candidate,
) -> Result<(), LootError>;

/// A capability the declared loot access traits cannot answer: the evaluator refuses instead of guessing.
pub(super) fn unsupported(what: &str) -> LootError {
    LootError::Effect(format!(
        "{what} is not backed by the declared loot access traits"
    ))
}

/// Routes every candidate through `modifiers` (innermost first) before it reaches `out`, as `LootItemFunction.decorate` nests.
pub(super) fn chain<I: LootItems, R>(
    gen_: &LootGeneration,
    modifiers: &[FunctionId],
    out: Out<'_, I>,
    run: R,
) -> Result<(), LootError>
where
    R: FnOnce(Out<'_, I>) -> Result<(), LootError>,
{
    match modifiers.split_last() {
        None => run(out),
        Some((&outer, inner)) => chain::<I, R>(
            gen_,
            inner,
            &mut |cx, visit, candidate| {
                let candidate = apply_function(gen_, outer, candidate, cx, visit)?;
                out(cx, visit, candidate)
            },
            run,
        ),
    }
}

/// `LootTable.getRandomItemsRaw`: pools in order, then the table modifier on each stack; a table already on the stack yields nothing.
pub(super) fn table_into<I: LootItems>(
    gen_: &LootGeneration,
    id: TableId,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
    out: Out<'_, I>,
) -> Result<(), LootError> {
    if !visit.enter_table(id) {
        return Ok(());
    }
    let node = gen_.table(id);
    let result = chain(gen_, node.modifier.as_slice(), out, |out| {
        for &pool_id in node.pools.iter() {
            pool::roll_pool(gen_, pool_id, cx, visit, out)?;
        }
        Ok(())
    });
    visit.exit_table(id);
    result
}

/// One raw roll on `cx.stream`: no completion and no stream reselection.
pub fn roll_table_raw<I: LootItems>(
    gen_: &LootGeneration,
    id: TableId,
    cx: &mut LootCx<'_, '_, I>,
) -> Result<Vec<I::Candidate>, LootError> {
    let mut visit = VisitStack::default();
    let mut rolled = Vec::new();
    table_into(gen_, id, cx, &mut visit, &mut |_, _, candidate| {
        rolled.push(candidate);
        Ok(())
    })?;
    Ok(rolled)
}

/// Raw roll, then `max_stack` splitting, the installed root modifiers and `root_modifiers`, all on `cx.stream`.
pub fn roll_table_root<I: LootItems>(
    gen_: &LootGeneration,
    id: TableId,
    cx: &mut LootCx<'_, '_, I>,
    root_modifiers: &[&dyn LootRootModifier<I>],
) -> Result<Vec<I::Stack>, LootError> {
    let rolled = roll_table_raw(gen_, id, cx)?;
    let items = cx.ops.items;
    let mut generated = Vec::with_capacity(rolled.len());
    for mut rest in rolled {
        let max = items.max_stack(&rest);
        loop {
            let count = items.edit(&mut rest).count();
            if max <= 0 || count <= max {
                generated.push(rest);
                break;
            }
            let (head, tail) = items.split(rest, max);
            generated.push(head);
            rest = tail;
        }
    }
    apply_root_modifiers(&mut generated, cx)?;
    for modifier in root_modifiers {
        match modifier.apply(&mut generated, cx) {
            Ok(()) | Err(RootModifierError::Refused(_)) => {}
            Err(RootModifierError::Fatal(error)) => return Err(error),
        }
    }
    Ok(generated
        .into_iter()
        .map(|candidate| items.into_stack(candidate))
        .collect())
}

/// `SetContainerContents`: expands one entry and creates every offered item in place, with no weighted choice.
pub fn expand_entry<I: LootItems>(
    gen_: &LootGeneration,
    id: EntryId,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
    out: &mut Vec<I::Candidate>,
) -> Result<(), LootError> {
    let mut parents = Vec::new();
    pool::expand_into(
        gen_,
        id,
        cx,
        visit,
        &mut parents,
        &mut |cx, visit, offered| {
            pool::create(gen_, &offered, cx, visit, &mut |_, _, candidate| {
                out.push(candidate);
                Ok(())
            })
        },
    )?;
    Ok(())
}

/// Applies one bound modifier; its condition gates it, and a modifier already on the stack leaves the stack unchanged.
pub fn apply_function<I: LootItems>(
    gen_: &LootGeneration,
    id: FunctionId,
    stack: I::Candidate,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
) -> Result<I::Candidate, LootError> {
    if !visit.enter_modifier(id) {
        return Ok(stack);
    }
    let result = run_function(gen_, id, stack, cx, visit);
    visit.exit_modifier(id);
    result
}

fn run_function<I: LootItems>(
    gen_: &LootGeneration,
    id: FunctionId,
    stack: I::Candidate,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
) -> Result<I::Candidate, LootError> {
    let node = gen_.function(id);
    if !test_optional(gen_, node.condition, cx, visit)? {
        return Ok(stack);
    }
    functions::route(gen_, &node.body, stack, cx, visit)
}

/// Applies the modifiers in order, each to the previous result.
pub fn apply_functions<I: LootItems>(
    gen_: &LootGeneration,
    ids: &[FunctionId],
    stack: I::Candidate,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
) -> Result<I::Candidate, LootError> {
    let mut stack = stack;
    for &id in ids {
        stack = apply_function(gen_, id, stack, cx, visit)?;
    }
    Ok(stack)
}
