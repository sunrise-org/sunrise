//! PR-1 production check: the whole K-P1 loot stack over the real item, sequence, level-read and effect capabilities.
use crate::loot_caps::{
    LevelLootEffects, LevelLootReads, LootBiomeSource, LootBlockSource, LootEnvSource,
    LootMapSource, LootScoreSource, LootStorageSource, LootStructureSearch,
};
use serde_json::{Value, json};
use std::sync::Arc;
use sunrise_core::{
    geometry::Vec3,
    identifier::Identifier,
    position::BlockPos,
    random::{LegacyRandom, SeededLootRandom},
};
use sunrise_game_data::tags::{RegistrySource, TagGeneration, TagSources};
use sunrise_items::LootCandidate;
use sunrise_items::items::{ItemStack, Items};
use sunrise_items::loot_caps::{ItemCaps, ItemRegistries};
use sunrise_world::enchant_values::{process, select_enchantment};
use sunrise_world::loot::access::{
    BlockFacts, ClockLayout, ClockValues, ClockValuesMismatch, EnvAttr, EnvValue, HolderSetRef,
    LootCx, LootDynamic, LootError, LootFacts, LootItems, LootNbtRead, LootOps, LootStreams, MapId,
    MapSpec, ParamSet, WeatherFacts,
};
use sunrise_world::loot::bind::{
    BindError, GenerationSources, LootGeneration, NamedFamily, NamedValues,
};
use sunrise_world::loot::eval::{apply_function, roll_table_root};
use sunrise_world::loot::kinds::{EnchantmentTarget, RegistryKind};
use sunrise_world::loot::providers::{
    eval_cooking_fuel, eval_float, eval_int, eval_level_value, eval_value_effect,
};
use sunrise_world::loot::roll_random::RollRandom;
use sunrise_world::loot::schema::ValueEffectBody;
use sunrise_world::loot::tree::EnchantmentValueComponent;
use sunrise_world::loot::types::Registry;
use sunrise_world::loot::visit::VisitStack;
use sunrise_world::rows::{BlockRow, ItemRow, RegistryRows, RowRegistry};

const ITEM_IDS: [&str; 2] = ["minecraft:stick", "minecraft:stone"];
const STICK: ItemRow = ItemRow(0);
const STONE: ItemRow = ItemRow(1);

#[derive(Debug)]
pub enum ProofError {
    Id(String),
    Bind(BindError),
    Loot(LootError),
    Clocks(ClockValuesMismatch),
    Missing(&'static str),
}

impl From<BindError> for ProofError {
    fn from(error: BindError) -> Self {
        Self::Bind(error)
    }
}

impl From<LootError> for ProofError {
    fn from(error: LootError) -> Self {
        Self::Loot(error)
    }
}

impl From<ClockValuesMismatch> for ProofError {
    fn from(error: ClockValuesMismatch) -> Self {
        Self::Clocks(error)
    }
}

fn id(text: &str) -> Result<Identifier, ProofError> {
    Identifier::parse(text).map_err(|error| ProofError::Id(error.to_string()))
}

/// Item rows in `ITEM_IDS` order.
struct ItemOrder;

impl RegistryRows for ItemOrder {
    fn row(&self, registry: RowRegistry, id: &Identifier) -> Option<u32> {
        if registry != RowRegistry::ITEM {
            return None;
        }
        ITEM_IDS
            .iter()
            .position(|name| *name == id.as_str())
            .and_then(|row| u32::try_from(row).ok())
    }

    fn has_tag(&self, _registry: RowRegistry, _tag: &Identifier, _row: u32) -> bool {
        false
    }
}

struct ProofSources<'g> {
    rows: &'g TagGeneration,
}

impl GenerationSources for ProofSources<'_> {
    fn rows(&self) -> &dyn RegistryRows {
        self.rows
    }

    fn has_entry(&self, _registry: RegistryKind, _id: &Identifier) -> bool {
        false
    }

    fn has_tag(&self, _registry: RegistryKind, _tag: &Identifier) -> bool {
        false
    }

    fn has_param_set(&self, id: &Identifier) -> bool {
        id.as_str() == "minecraft:chest"
    }

    fn registered(&self) -> Option<&dyn Registry> {
        None
    }
}

/// One bound data generation: its tag rows, the item ids those rows name and the loot tree.
pub struct Bound {
    tags: TagGeneration,
    item_ids: Vec<Identifier>,
    loot: LootGeneration,
}

fn chest_table() -> Value {
    json!({
        "type": "minecraft:chest",
        "random_sequence": "proof:named",
        "pools": [{
            "rolls": {"type": "minecraft:uniform", "min": 1, "max": 3},
            "entries": [
                {
                    "type": "minecraft:item",
                    "name": "minecraft:stick",
                    "weight": 3,
                    "modifier": {
                        "type": "minecraft:set_count",
                        "count": {"type": "minecraft:uniform", "min": 1, "max": 70}
                    }
                },
                {"type": "minecraft:dynamic", "name": "minecraft:contents", "weight": 1}
            ]
        }]
    })
}

/// Two offers whose weights wrap the `i32` total negative.
fn negative_table() -> Value {
    json!({
        "pools": [{
            "rolls": 1,
            "entries": [
                {"type": "minecraft:item", "name": "minecraft:stick", "weight": 1_073_741_824},
                {"type": "minecraft:item", "name": "minecraft:stone", "weight": 1_073_741_824}
            ]
        }]
    })
}

fn sharp_effects() -> Value {
    json!({
        "minecraft:damage": [
            {"effect": {
                "type": "minecraft:add",
                "value": {"type": "minecraft:linear", "base": 1.0, "per_level_above_first": 0.5}
            }},
            {"effect": {"type": "minecraft:remove_binomial", "chance": 0.5}}
        ]
    })
}

/// Binds the proof's tables, modifier, providers, cooking fuel and enchantment effects.
pub fn bind() -> Result<Bound, ProofError> {
    let item_ids = ITEM_IDS
        .iter()
        .map(|name| id(name))
        .collect::<Result<Vec<_>, _>>()?;
    let sources = TagSources {
        item: RegistrySource {
            ids: item_ids.clone(),
            tags: Vec::new(),
        },
        ..TagSources::default()
    };
    let tags = TagGeneration::bind(&ItemOrder, &sources);
    let mut named = NamedValues::default();
    named.insert(NamedFamily::Table, &id("proof:chest")?, chest_table());
    named.insert(NamedFamily::Table, &id("proof:negative")?, negative_table());
    named.insert(
        NamedFamily::Modifier,
        &id("proof:bump")?,
        json!({"type": "minecraft:set_count", "count": 2, "add": true}),
    );
    named.insert(
        NamedFamily::IntProvider,
        &id("proof:burn")?,
        json!({"type": "minecraft:uniform", "min": 100, "max": 200}),
    );
    named.insert(
        NamedFamily::FloatProvider,
        &id("proof:chance")?,
        json!({"type": "minecraft:uniform", "min": 0.0, "max": 1.0}),
    );
    named.insert(
        NamedFamily::CookingFuel,
        &id("proof:fuel")?,
        json!({"burn_time": "proof:burn", "speed_multiplier": 1.25}),
    );
    named.insert_enchantment_effects(&id("proof:sharp")?, sharp_effects());
    let loot = LootGeneration::bind(&named, &ProofSources { rows: &tags })?;
    Ok(Bound {
        tags,
        item_ids,
        loot,
    })
}

struct ProofWorld;

impl LootBlockSource for ProofWorld {
    fn block(&self, _at: BlockPos) -> BlockFacts<'_> {
        BlockFacts {
            block: BlockRow(0),
            properties: &[],
            entity: None,
        }
    }
}

impl LootBiomeSource for ProofWorld {
    fn biome_in(&self, _at: BlockPos, _set: HolderSetRef) -> bool {
        false
    }
}

impl LootEnvSource for ProofWorld {
    fn env(&self, _attr: EnvAttr, _at: Vec3) -> EnvValue {
        EnvValue::Bool(false)
    }
}

impl LootStorageSource for ProofWorld {
    fn storage(&self, _id: &Identifier) -> Option<&dyn LootNbtRead> {
        None
    }
}

impl LootScoreSource for ProofWorld {
    fn score(&self, _holder: &str, _objective: &str) -> Option<i32> {
        None
    }
}

struct ProofStructures;

impl LootStructureSearch for ProofStructures {
    fn nearest(
        &mut self,
        _tag: HolderSetRef,
        from: BlockPos,
        _radius: i32,
        _skip_known: bool,
    ) -> Option<BlockPos> {
        Some(from)
    }
}

struct ProofMaps;

impl LootMapSource for ProofMaps {
    fn create(&mut self, _spec: MapSpec) -> Result<MapId, LootError> {
        Ok(MapId(0))
    }
}

/// Every dynamic entry drops one stone stack of 40.
struct ProofDynamic<'c, 'a> {
    caps: &'c ItemCaps<'a>,
}

impl LootDynamic<LootCandidate> for ProofDynamic<'_, '_> {
    fn drops(&mut self, _name: &Identifier, out: &mut dyn FnMut(LootCandidate)) {
        out(self.caps.candidate(STONE, 40));
    }
}

/// Builds every operand over the real capability types and runs `run` on the context.
fn with_cx<R>(
    items: &Items,
    bound: &Bound,
    stream: &mut dyn RollRandom,
    run: impl FnOnce(&mut LootCx<'_, '_, ItemCaps<'_>>) -> Result<R, ProofError>,
) -> Result<R, ProofError> {
    let registries = ItemRegistries::bind(&bound.tags, &bound.item_ids);
    let caps = ItemCaps::new(items, &registries);
    let layout = ClockLayout::builtin();
    let totals: Arc<[i64]> = layout.ids().map(|_| 24_000).collect();
    let clocks = ClockValues::new(layout, totals)?;
    let world = ProofWorld;
    let reads = LevelLootReads {
        clocks: &clocks,
        weather: WeatherFacts::default(),
        blocks: &world,
        biomes: &world,
        env: &world,
        storage: &world,
        scores: &world,
    };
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
    let mut structures = ProofStructures;
    let mut maps = ProofMaps;
    let mut effects = LevelLootEffects {
        structures: &mut structures,
        maps: &mut maps,
    };
    let mut dynamic = ProofDynamic { caps: &caps };
    let mut cx = LootCx {
        ops: LootOps {
            facts: &facts,
            reads: &reads,
            items: &caps,
            dynamic: Some(&mut dynamic),
            effects: &mut effects,
        },
        stream,
    };
    run(&mut cx)
}

/// `LootTable.getRandomItems`: stream selection, then the raw roll and its completion on that stream.
pub fn roll_root(
    items: &Items,
    bound: &Bound,
    table: &str,
    streams: LootStreams<'_>,
) -> Result<Vec<ItemStack>, ProofError> {
    let table_id = bound
        .loot
        .table_id(&id(table)?)
        .ok_or(ProofError::Missing("table"))?;
    let mut seeded;
    let stream: &mut dyn RollRandom = match streams {
        LootStreams::Seeded(seed) => {
            seeded = SeededLootRandom::for_loot(LegacyRandom::new(seed.get()));
            &mut seeded
        }
        LootStreams::Given(random) => random,
        LootStreams::Level { level, sequences } => {
            match bound.loot.table(table_id).random_sequence() {
                Some(sequence) => sequences.sequence(sequence),
                None => level,
            }
        }
    };
    with_cx(items, bound, stream, |cx| {
        Ok(roll_table_root(&bound.loot, table_id, cx, &[])?)
    })
}

#[derive(Debug)]
pub struct ValueReport {
    pub int: i32,
    pub float: f32,
    pub fuel: i32,
    pub level: f32,
    pub effect: f32,
    pub processed: f32,
    pub picks: Vec<i32>,
    pub modified: i32,
    pub structure_found: bool,
    pub overworld_clock: Option<i64>,
}

/// Providers, level values, value effects, cooking fuel, enchantment selection and a bound modifier on one stream.
pub fn run_values(
    items: &Items,
    bound: &Bound,
    stream: &mut dyn RollRandom,
) -> Result<ValueReport, ProofError> {
    let loot = &bound.loot;
    with_cx(items, bound, stream, |cx| {
        let mut visit = VisitStack::default();
        let int_id = loot
            .int_provider_id(&id("proof:burn")?)
            .ok_or(ProofError::Missing("int provider"))?;
        let int = eval_int(loot, int_id, cx, &mut visit)?;
        let float_id = loot
            .float_provider_id(&id("proof:chance")?)
            .ok_or(ProofError::Missing("float provider"))?;
        let float = eval_float(loot, float_id, cx, &mut visit)?;
        let fuel_id = loot
            .cooking_fuel_id(&id("proof:fuel")?)
            .ok_or(ProofError::Missing("cooking fuel"))?;
        let fuel = eval_cooking_fuel(loot, fuel_id, cx, &mut visit)?;
        let effects = loot
            .enchantment_effects(&id("proof:sharp")?)
            .ok_or(ProofError::Missing("enchantment effects"))?;
        let component = effects
            .component(&id("minecraft:damage")?)
            .ok_or(ProofError::Missing("damage component"))?;
        let EnchantmentValueComponent::Conditional(entries) = component else {
            return Err(ProofError::Missing("conditional damage component"));
        };
        let effect_id = entries
            .first()
            .map(|entry| entry.effect)
            .ok_or(ProofError::Missing("damage effect"))?;
        let ValueEffectBody::Add { value } = loot.value_effect(effect_id) else {
            return Err(ProofError::Missing("add effect"));
        };
        let level = eval_level_value(loot, *value, 3, cx, &mut visit)?;
        let effect = eval_value_effect(loot, effect_id, 3, 1.0, cx, &mut visit)?;
        let processed = process(
            loot,
            component,
            EnchantmentTarget::Attacker,
            3,
            1.0,
            cx,
            None,
            &mut visit,
        )?;
        let picks = select_enchantment(
            &mut *cx.stream,
            10,
            15,
            |_cost| vec![(1_i32, 10_u32), (2, 5), (3, 1)],
            |last, next| last != next,
        )?;
        let modifier = loot
            .modifier_id(&id("proof:bump")?)
            .ok_or(ProofError::Missing("modifier"))?;
        let candidate = cx.ops.items.candidate(STICK, 5);
        let mut candidate = apply_function(loot, modifier, candidate, cx, &mut visit)?;
        let modified = cx.ops.items.edit(&mut candidate).count();
        let structure_found = cx
            .ops
            .effects
            .nearest_structure(HolderSetRef(0), BlockPos::new(0, 64, 0), 16, true)
            .is_some();
        let overworld_clock = cx.ops.reads.clocks().total_by_name("minecraft:overworld");
        Ok(ValueReport {
            int,
            float,
            fuel,
            level,
            effect,
            processed,
            picks,
            modified,
            structure_found,
            overworld_clock,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use sunrise_core::random::RandomSource;
    use sunrise_items::loot_caps::SequencePool;
    use sunrise_items::random_sequences::RandomSequences;
    use sunrise_world::loot::roll_random::InvalidBound;

    fn items() -> Items {
        Items::for_tests(HashMap::new())
    }

    #[test]
    fn named_sequence_serves_the_root_and_the_level_stream_is_untouched() {
        let bound = bind().unwrap();
        let mut level = LegacyRandom::new(1);
        let mut sequences = RandomSequences::default();
        let before = sequences.to_nbt();
        let mut pool = SequencePool::new(&mut sequences, 42);
        let stacks = roll_root(
            &items(),
            &bound,
            "proof:chest",
            LootStreams::Level {
                level: &mut level,
                sequences: &mut pool,
            },
        )
        .unwrap();
        assert!(!stacks.is_empty());
        assert_eq!(
            RandomSource::next_long(&mut level),
            RandomSource::next_long(&mut LegacyRandom::new(1))
        );
        assert_ne!(sequences.to_nbt(), before);
    }

    #[test]
    fn negative_total_pool_surfaces_the_bound_error() {
        let bound = bind().unwrap();
        let mut random = LegacyRandom::new(5);
        let error = roll_root(
            &items(),
            &bound,
            "proof:negative",
            LootStreams::Given(&mut random),
        )
        .err();
        assert!(matches!(
            error,
            Some(ProofError::Loot(LootError::Bound(InvalidBound)))
        ));
    }

    #[test]
    fn providers_values_and_modifier_run_over_the_real_capabilities() {
        let bound = bind().unwrap();
        let report = run_values(&items(), &bound, &mut LegacyRandom::new(3)).unwrap();
        assert!((100..=200).contains(&report.int));
        assert!((100..=200).contains(&report.fuel));
        assert!((0.0..1.0).contains(&report.float));
        assert_eq!(report.level, 2.0);
        assert_eq!(report.effect, 3.0);
        assert_eq!(report.modified, 7);
        assert!(report.structure_found);
        assert_eq!(report.overworld_clock, Some(24_000));
    }
}
