//! PR-1: layering and the disjoint borrow split of the K-P1 loot contract, over proof-local capabilities.
use crate::loot::access::{
    BlockFacts, ClockValues, EnvAttr, EnvValue, HolderSetRef, LootCx, LootDynamic, LootEffects,
    LootError, LootFacts, LootItems, LootLevelReads, LootNbtRead, LootOps, LootRegistries,
    LootRootModifier, LootSequences, LootStreams, MapId, MapSpec, ParamSet, WeatherFacts,
    apply_root_modifiers,
};
use crate::loot::roll_random::RollRandom;
use crate::loot::{LootStack, LootStackEditAccess};
use crate::rows::{BlockRow, ItemRow, RegistryRows, RowRegistry};
use std::sync::Arc;
use sunrise_core::{
    geometry::Vec3, identifier::Identifier, position::BlockPos, random::LegacyRandom,
};

pub struct ProofStack {
    pub item: ItemRow,
    pub count: i32,
}

pub struct ProofCandidate {
    pub row: ItemRow,
    pub stack: LootStack,
}

pub struct ProofRegistries;
impl RegistryRows for ProofRegistries {
    fn row(&self, _registry: RowRegistry, _id: &Identifier) -> Option<u32> {
        None
    }
    fn has_tag(&self, _registry: RowRegistry, _tag: &Identifier, _row: u32) -> bool {
        false
    }
}
impl LootRegistries for ProofRegistries {
    fn item_id(&self, _row: ItemRow) -> Option<&Identifier> {
        None
    }
}

pub struct ProofItems {
    pub modifiers: Vec<Arc<dyn LootRootModifier<ProofItems>>>,
}

fn clock_name(path: &str) -> Result<Identifier, LootError> {
    Identifier::parse(&format!("proof:{path}")).map_err(|e| LootError::Registered(e.to_string()))
}

fn clock_total(reads: &dyn LootLevelReads, path: &str) -> Result<i64, LootError> {
    reads
        .clocks()
        .total_by_name(&clock_name(path)?)
        .ok_or_else(|| LootError::Registered(format!("missing clock proof:{path}")))
}

/// Bumps every candidate's count, then appends one candidate sized by a named clock plus a draw on the active stream.
pub struct ClockedRootModifier;
impl<I: LootItems> LootRootModifier<I> for ClockedRootModifier {
    fn apply(
        &self,
        list: &mut Vec<I::Candidate>,
        cx: &mut LootCx<'_, '_, I>,
    ) -> Result<(), LootError> {
        let LootCx { ops, stream } = cx;
        let items = ops.items;
        let bonus = i32::try_from(clock_total(ops.reads, "bonus")?).unwrap_or(0);
        for candidate in list.iter_mut() {
            let edit = items.edit(candidate);
            let count = edit.count();
            edit.set_count(count + 1);
        }
        let draw = stream.next_int_bound(4)?;
        list.push(items.candidate(ItemRow(7), bonus + draw));
        Ok(())
    }
}

fn proof_stack(row: ItemRow, count: i32) -> LootStack {
    LootStack {
        item: format!("proof:{}", row.0),
        count,
        damage: 0,
        enchantments: Vec::new(),
        potion: None,
        map: false,
        exploration: None,
        ominous_amplifier: None,
        stew_effects: Vec::new(),
        names: Vec::new(),
        components: Vec::new(),
    }
}

impl LootItems for ProofItems {
    type Stack = ProofStack;
    type Candidate = ProofCandidate;
    fn registries(&self) -> &dyn LootRegistries {
        &ProofRegistries
    }
    fn candidate(&self, item: ItemRow, count: i32) -> ProofCandidate {
        ProofCandidate {
            row: item,
            stack: proof_stack(item, count),
        }
    }
    fn from_stack(&self, stack: ProofStack) -> ProofCandidate {
        self.candidate(stack.item, stack.count)
    }
    fn edit<'c>(&self, c: &'c mut ProofCandidate) -> &'c mut dyn LootStackEditAccess {
        &mut c.stack
    }
    fn max_stack(&self, _c: &ProofCandidate) -> i32 {
        16
    }
    fn split(&self, mut c: ProofCandidate, at: i32) -> (ProofCandidate, ProofCandidate) {
        let mut tail = ProofCandidate {
            row: c.row,
            stack: c.stack.clone(),
        };
        tail.stack.count -= at;
        c.stack.count = at;
        (c, tail)
    }
    fn into_stack(&self, c: ProofCandidate) -> ProofStack {
        ProofStack {
            item: c.row,
            count: c.stack.count,
        }
    }
    fn root_modifiers(&self) -> &[Arc<dyn LootRootModifier<ProofItems>>] {
        &self.modifiers
    }
}

pub struct ProofReads {
    pub clocks: ClockValues,
}
impl LootLevelReads for ProofReads {
    fn clocks(&self) -> &ClockValues {
        &self.clocks
    }
    fn weather(&self) -> WeatherFacts {
        WeatherFacts::default()
    }
    fn block(&self, _at: BlockPos) -> BlockFacts<'_> {
        BlockFacts {
            block: BlockRow(1),
            properties: &[],
            entity: None,
        }
    }
    fn biome_in(&self, _at: BlockPos, _set: HolderSetRef) -> bool {
        false
    }
    fn env(&self, _attr: EnvAttr, _at: Vec3) -> EnvValue {
        EnvValue::Bool(false)
    }
    fn storage(&self, _id: &Identifier) -> Option<&dyn LootNbtRead> {
        None
    }
    fn score(&self, _holder: &str, _objective: &str) -> Option<i32> {
        None
    }
}

pub struct ProofSequences {
    pub named: LegacyRandom,
    pub other: LegacyRandom,
}
impl LootSequences for ProofSequences {
    fn sequence(&mut self, id: &Identifier) -> &mut dyn RollRandom {
        if id.path() == "named" {
            &mut self.named
        } else {
            &mut self.other
        }
    }
}

#[derive(Default)]
pub struct ProofEffects {
    pub searches: u32,
}
impl LootEffects for ProofEffects {
    fn nearest_structure(
        &mut self,
        _tag: HolderSetRef,
        from: BlockPos,
        _radius: i32,
        _skip_known: bool,
    ) -> Option<BlockPos> {
        self.searches += 1;
        Some(from)
    }
    fn create_map(&mut self, _spec: MapSpec) -> Result<MapId, LootError> {
        Ok(MapId(0))
    }
}

pub struct ProofDynamic;
impl LootDynamic<ProofCandidate> for ProofDynamic {
    fn drops(&mut self, _name: &Identifier, out: &mut dyn FnMut(ProofCandidate)) {
        out(ProofCandidate {
            row: ItemRow(9),
            stack: proof_stack(ItemRow(9), 40),
        });
    }
}

/// One raw roll on `cx.stream`; depth 0 then nests a second raw roll on the same stream.
fn raw_roll<I: LootItems>(
    cx: &mut LootCx<'_, '_, I>,
    id: &Identifier,
    depth: u8,
    out: &mut dyn FnMut(I::Candidate),
) -> Result<(), LootError> {
    let LootCx { ops, stream } = cx;
    let reads = ops.reads;
    let items = ops.items;
    let day_time = clock_total(reads, "day")?;
    let total = i32::try_from(day_time % 7).map_or(0, |t| t + 1);
    let draw = stream.next_int_bound(total)?;
    let at = BlockPos::new(draw, 0, 0);
    let block = reads.block(at);
    let _stored = reads.storage(id);
    let near = ops.effects.nearest_structure(HolderSetRef(0), at, 16, true);
    let mut candidate = items.candidate(ItemRow(block.block.0), 1);
    let bonus = i32::from(near.is_some() && clock_total(reads, "game")? == 0);
    items.edit(&mut candidate).set_count(draw + 1 + bonus);
    out(candidate);
    if let Some(dynamic) = ops.dynamic.as_deref_mut() {
        dynamic.drops(id, out);
    }
    if depth == 0 {
        raw_roll(cx, id, 1, out)?;
    }
    Ok(())
}

/// Root entry: stream selection, a raw roll on it, `max_stack` splitting, then the list-level root modifiers on the same stream.
pub fn sequenced_root<I: LootItems>(
    table_sequence: Option<&Identifier>,
    id: &Identifier,
    streams: LootStreams<'_>,
    ops: LootOps<'_, I>,
) -> Result<Vec<I::Stack>, LootError> {
    let mut seeded;
    let stream: &mut dyn RollRandom = match streams {
        LootStreams::Seeded(seed) => {
            seeded = LegacyRandom::new(seed.get());
            &mut seeded
        }
        LootStreams::Given(random) => random,
        LootStreams::Level { level, sequences } => match table_sequence {
            Some(sequence) => sequences.sequence(sequence),
            None => level,
        },
    };
    let mut cx = LootCx { ops, stream };
    let mut rolled = Vec::new();
    raw_roll(&mut cx, id, 0, &mut |c| rolled.push(c))?;
    let items = cx.ops.items;
    let mut generated = Vec::new();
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
    apply_root_modifiers(&mut generated, &mut cx)?;
    Ok(generated.into_iter().map(|c| items.into_stack(c)).collect())
}

/// Runs `sequenced_root` over the proof-local capabilities on the level stream.
pub fn run_level(
    day_time: i64,
    sequence: Option<&Identifier>,
) -> Result<Vec<ProofStack>, LootError> {
    let mut level = LegacyRandom::new(1);
    let mut sequences = ProofSequences {
        named: LegacyRandom::new(2),
        other: LegacyRandom::new(3),
    };
    run_on(
        day_time,
        sequence,
        Vec::new(),
        LootStreams::Level {
            level: &mut level,
            sequences: &mut sequences,
        },
    )
}

/// Runs `sequenced_root` with the given root modifiers on the given stream selection.
pub fn run_on(
    day_time: i64,
    sequence: Option<&Identifier>,
    modifiers: Vec<Arc<dyn LootRootModifier<ProofItems>>>,
    streams: LootStreams<'_>,
) -> Result<Vec<ProofStack>, LootError> {
    let id = Identifier::parse("proof:table").map_err(|e| LootError::Registered(e.to_string()))?;
    let items = ProofItems { modifiers };
    let mut clocks = ClockValues::new();
    clocks.insert(clock_name("game")?, 0);
    clocks.insert(clock_name("day")?, day_time);
    clocks.insert(clock_name("bonus")?, 5);
    let reads = ProofReads { clocks };
    let facts = LootFacts {
        set: ParamSet::default(),
        origin: None,
        this: None,
        attacker: None,
        direct_attacker: None,
        last_damage_player: None,
        damage: None,
        tool: None,
        explosion_radius: None,
        block: None,
        enchantment_level: None,
        luck: 0.0,
    };
    let mut effects = ProofEffects::default();
    let mut dynamic = ProofDynamic;
    let ops = LootOps {
        facts: &facts,
        reads: &reads,
        items: &items,
        dynamic: Some(&mut dynamic),
        effects: &mut effects,
    };
    sequenced_root(sequence, &id, streams, ops)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loot::roll_random::InvalidBound;

    #[test]
    fn dynamic_drops_split_by_max_stack_and_bound_errors_surface() {
        let stacks = run_level(3, None).unwrap();
        assert_eq!(
            stacks
                .iter()
                .filter(|s| s.item == ItemRow(9))
                .map(|s| s.count)
                .sum::<i32>(),
            80
        );
        assert_eq!(
            run_level(-1, None).err(),
            Some(LootError::Bound(InvalidBound))
        );
    }

    #[test]
    fn list_level_root_modifier_edits_the_whole_list_and_draws_from_the_active_stream() {
        let mut plain = LegacyRandom::new(5);
        let mut modified = LegacyRandom::new(5);
        let base = run_on(3, None, Vec::new(), LootStreams::Given(&mut plain)).unwrap();
        let draw = plain.next_int_bound(4).unwrap();
        let modifier: Arc<dyn LootRootModifier<ProofItems>> = Arc::new(ClockedRootModifier);
        let out = run_on(3, None, vec![modifier], LootStreams::Given(&mut modified)).unwrap();
        let counts = |stacks: &[ProofStack], row| {
            stacks
                .iter()
                .filter(|s| s.item == row)
                .map(|s| s.count)
                .collect::<Vec<_>>()
        };
        assert_eq!(out.len(), base.len() + 1);
        assert_eq!(counts(&out, ItemRow(7)), vec![5 + draw]);
        let dropped = base.iter().filter(|s| s.item == ItemRow(9)).count();
        assert_eq!(
            counts(&out, ItemRow(9)).iter().sum::<i32>(),
            80 + i32::try_from(dropped).unwrap()
        );
        assert_eq!(plain.next_int(), modified.next_int());
    }
}
