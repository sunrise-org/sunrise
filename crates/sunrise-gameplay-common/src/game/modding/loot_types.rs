//! Direct, owner-scoped adapters for the two loot map-codec registries.
use super::api_values::loot_values::{loot_params, loot_stack_editor};
#[cfg(test)]
#[path = "loot_types/tests.rs"]
mod tests;
use mod_api::__private::{
    LootBlockProperties, LootDamageAccess, LootEntityAccess, LootLevelAccess, LootParamsParts,
    LootStackAccess,
};
use mod_api::{
    BlockKey, DamageTypeKey, FluidKey, Identifier, ItemKey, ModLootCondition,
    ModLootConditionCodec, ModLootFunction, ModLootFunctionCodec, TagKey, TagMembers, Tags,
};
use std::{collections::HashMap, sync::Arc};
use sunrise_core::{equipment_slot::EquipmentSlot, nbt::Tag};
use sunrise_world::loot::{
    self,
    access::{
        BlockFacts, DamageFacts, EntityKindFacts, LootEntityFacts, LootError, LootFacts,
        LootLevelReads, LootParam, LootRegisteredCondition, LootRegisteredFunction, LootRegistries,
        RegisteredCall, WeatherFacts,
    },
    bind::{DecodedRule, LootRegistry},
    types::{
        BoundCondition, BoundFunction, DecodedCondition, DecodedFunction, InvalidBound, Registry,
        RollRandom, Types,
    },
};
use sunrise_world::rows::{RegistryRows, RowRegistry};

fn codecs() -> Codecs {
    let (functions, conditions) = mod_api::__private::loot_type_declarations();
    Codecs {
        functions: functions
            .into_iter()
            .filter(|(id, _)| !sunrise_world::loot::types::is_builtin(id, true))
            .collect(),
        conditions: conditions
            .into_iter()
            .filter(|(id, _)| !sunrise_world::loot::types::is_builtin(id, false))
            .collect(),
    }
}

pub fn capture() -> Types {
    Types::new(Arc::new(codecs()))
}

/// The same codec table for a K-P1 `LootGeneration::bind`, whose rules run over loot facts and the selected stream.
pub fn registry() -> Arc<dyn LootRegistry> {
    Arc::new(codecs())
}

struct Codecs {
    functions: HashMap<String, Arc<dyn ModLootFunctionCodec>>,
    conditions: HashMap<String, Arc<dyn ModLootConditionCodec>>,
}
impl Codecs {
    fn contains(&self, kind: &str, function: bool) -> bool {
        if function {
            self.functions.contains_key(kind)
        } else {
            self.conditions.contains_key(kind)
        }
    }
    fn conditional(&self, kind: &str) -> bool {
        self.functions
            .get(kind)
            .is_none_or(|codec| codec.conditional())
    }
    fn function(
        &self,
        kind: &str,
        data: &serde_json::Value,
    ) -> Result<Arc<dyn ModLootFunction>, String> {
        let codec = self
            .functions
            .get(kind)
            .ok_or_else(|| format!("unknown loot function type {kind}"))?;
        codec.decode(data)
    }
    fn condition(
        &self,
        kind: &str,
        data: &serde_json::Value,
    ) -> Result<Arc<dyn ModLootCondition>, String> {
        let codec = self
            .conditions
            .get(kind)
            .ok_or_else(|| format!("unknown loot condition type {kind}"))?;
        codec.decode(data)
    }
}
impl Registry for Codecs {
    fn contains(&self, kind: &str, function: bool) -> bool {
        Codecs::contains(self, kind, function)
    }
    fn conditional(&self, kind: &str) -> bool {
        Codecs::conditional(self, kind)
    }
    fn decode_function(
        &self,
        kind: &str,
        data: &serde_json::Value,
    ) -> Result<DecodedFunction, String> {
        let rule = self.function(kind, data)?;
        let referenced_params = referenced(&rule.referenced_context_params());
        Ok(DecodedFunction {
            rule: Arc::new(BoundFunctionAdapter(rule)),
            referenced_params,
        })
    }
    fn decode_condition(
        &self,
        kind: &str,
        data: &serde_json::Value,
    ) -> Result<DecodedCondition, String> {
        let rule = self.condition(kind, data)?;
        let referenced_params = referenced(&rule.referenced_context_params());
        Ok(DecodedCondition {
            rule: Arc::new(BoundConditionAdapter(rule)),
            referenced_params,
        })
    }
}
impl LootRegistry for Codecs {
    fn contains(&self, kind: &str, function: bool) -> bool {
        Codecs::contains(self, kind, function)
    }
    fn conditional(&self, kind: &str) -> bool {
        Codecs::conditional(self, kind)
    }
    fn decode_function(
        &self,
        kind: &str,
        data: &serde_json::Value,
    ) -> Result<DecodedRule<dyn LootRegisteredFunction>, String> {
        let rule = self.function(kind, data)?;
        let params = rule.referenced_context_params();
        known_params(&params)?;
        Ok(DecodedRule {
            rule: Arc::new(FactsFunction { rule }),
            referenced_params: referenced(&params),
        })
    }
    fn decode_condition(
        &self,
        kind: &str,
        data: &serde_json::Value,
    ) -> Result<DecodedRule<dyn LootRegisteredCondition>, String> {
        let rule = self.condition(kind, data)?;
        let params = rule.referenced_context_params();
        known_params(&params)?;
        Ok(DecodedRule {
            rule: Arc::new(FactsCondition { rule }),
            referenced_params: referenced(&params),
        })
    }
}

fn referenced(params: &[Identifier]) -> Vec<String> {
    params.iter().map(ToString::to_string).collect()
}

/// A name that is no loot context parameter refuses the rule at decode.
fn known_params(params: &[Identifier]) -> Result<(), String> {
    match params
        .iter()
        .find(|param| LootParam::from_id(param.as_str()).is_none())
    {
        Some(param) => Err(format!("references unknown loot context parameter {param}")),
        None => Ok(()),
    }
}

struct BoundFunctionAdapter(Arc<dyn ModLootFunction>);
impl BoundFunction for BoundFunctionAdapter {
    fn apply(
        &self,
        ctx: &loot::LootContext<'_>,
        random: &mut dyn RollRandom,
        tags: &dyn loot::LootTags,
        stack: &mut dyn loot::LootStackEditAccess,
    ) -> Result<(), String> {
        let mut editor = loot_stack_editor(stack);
        let mut context = Context::new(ctx, random, tags);
        let result = self.0.apply(&mut editor, &mut context);
        context.finish(result)
    }
}

struct BoundConditionAdapter(Arc<dyn ModLootCondition>);
impl BoundCondition for BoundConditionAdapter {
    fn test(
        &self,
        ctx: &loot::LootContext<'_>,
        random: &mut dyn RollRandom,
        tags: &dyn loot::LootTags,
    ) -> Result<bool, String> {
        let mut context = Context::new(ctx, random, tags);
        let result = self.0.test(&mut context);
        context.finish(result)
    }
}

struct Context<'a> {
    facts: &'a loot::LootContext<'a>,
    random: &'a mut dyn RollRandom,
    tags: crate::game::loot_tags::LootTags<'a>,
    invalid: Option<InvalidBound>,
}
impl<'a> Context<'a> {
    fn new(
        facts: &'a loot::LootContext<'a>,
        random: &'a mut dyn RollRandom,
        tags: &'a dyn loot::LootTags,
    ) -> Self {
        Self {
            facts,
            random,
            tags: crate::game::loot_tags::LootTags(tags),
            invalid: None,
        }
    }
    /// A callback that drew with a bound vanilla's `nextInt` rejects fails its call, whatever it returned.
    fn finish<T>(self, result: Result<T, String>) -> Result<T, String> {
        match self.invalid {
            Some(error) => Err(format!(
                "RandomSource::next_int_bound requires a positive bound: {error}"
            )),
            None => result,
        }
    }
}
impl mod_api::LootTypeContext for Context<'_> {
    fn params(&self) -> mod_api::LootParamsView<'_> {
        loot_params(*self.facts)
    }
    fn tags(&self) -> &dyn mod_api::Tags {
        &self.tags
    }
    fn random(&mut self) -> &mut dyn mod_api::RandomSource {
        self
    }
}
impl mod_api::RandomSource for Context<'_> {
    fn next_int(&mut self) -> i32 {
        self.random.next_int()
    }
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        self.random.next_int_bound(bound).unwrap_or_else(|error| {
            self.invalid.get_or_insert(error);
            0
        })
    }
    fn next_long(&mut self) -> i64 {
        self.random.next_long()
    }
    fn next_float(&mut self) -> f32 {
        self.random.next_float()
    }
    fn next_double(&mut self) -> f64 {
        self.random.next_double()
    }
    fn next_boolean(&mut self) -> bool {
        self.random.next_boolean()
    }
    fn next_gaussian(&mut self) -> f64 {
        self.random.next_gaussian()
    }
}

/// A registered function run over K-P1 facts.
struct FactsFunction {
    rule: Arc<dyn ModLootFunction>,
}
impl LootRegisteredFunction for FactsFunction {
    fn apply(
        &self,
        call: RegisteredCall<'_>,
        stack: &mut dyn loot::LootStackEditAccess,
    ) -> Result<(), LootError> {
        let parts = FactsParts::new(call.facts, call.rows, call.reads)?;
        let mut editor = loot_stack_editor(stack);
        let mut context = FactsContext::new(&parts, call.rows, call.stream);
        let result = self.rule.apply(&mut editor, &mut context);
        context.finish(result)
    }
}

/// A registered condition run over K-P1 facts.
struct FactsCondition {
    rule: Arc<dyn ModLootCondition>,
}
impl LootRegisteredCondition for FactsCondition {
    fn test(&self, call: RegisteredCall<'_>) -> Result<bool, LootError> {
        let parts = FactsParts::new(call.facts, call.rows, call.reads)?;
        let mut context = FactsContext::new(&parts, call.rows, call.stream);
        let result = self.rule.test(&mut context);
        context.finish(result)
    }
}

/// The id `row` names in `registry`; a row with no id is a producer fault that refuses the call.
fn id_of(rows: &dyn LootRegistries, registry: RowRegistry, row: u32) -> Result<&str, LootError> {
    rows.id_of(registry, row)
        .map(|id| id.as_str())
        .ok_or_else(|| {
            LootError::Registered(format!(
                "registry {} row {row} has no id in this generation",
                registry.0
            ))
        })
}

fn lend<'a>(row: &'a Option<EntityRow<'_>>) -> Option<&'a dyn LootEntityAccess> {
    row.as_ref().map(|row| row as &dyn LootEntityAccess)
}

/// One entity operand as the mod view reads it: its facts, its type id and its vehicle chain, resolved once per call.
struct EntityRow<'c> {
    kind: &'c str,
    facts: LootEntityFacts<'c>,
    vehicle: Option<Box<EntityRow<'c>>>,
}
impl<'c> EntityRow<'c> {
    fn new(facts: LootEntityFacts<'c>, rows: &'c dyn LootRegistries) -> Result<Self, LootError> {
        let vehicle = match facts.lazy.vehicle() {
            Some(vehicle) => Some(Box::new(Self::new(vehicle, rows)?)),
            None => None,
        };
        Ok(Self {
            kind: id_of(rows, RowRegistry::ENTITY_TYPE, facts.row.0)?,
            facts,
            vehicle,
        })
    }

    fn kind_facts(&self) -> EntityKindFacts<'c> {
        self.facts.lazy.kind_facts()
    }
}
impl LootEntityAccess for EntityRow<'_> {
    fn kind(&self) -> &str {
        self.kind
    }
    fn living(&self) -> bool {
        self.kind_facts().living
    }
    fn on_fire(&self) -> bool {
        self.facts.flags.on_fire
    }
    fn baby(&self) -> bool {
        self.facts.flags.baby
    }
    fn vehicle(&self) -> Option<&dyn LootEntityAccess> {
        self.vehicle
            .as_deref()
            .map(|vehicle| vehicle as &dyn LootEntityAccess)
    }
    fn cube_size(&self) -> Option<i32> {
        self.kind_facts().cube_size
    }
    fn sheep(&self) -> Option<(&str, bool)> {
        self.kind_facts().sheep
    }
    fn captain(&self) -> Option<bool> {
        self.kind_facts().captain
    }
    fn frog_variant(&self) -> Option<&str> {
        self.kind_facts().frog_variant
    }
    fn chicken_variant(&self) -> Option<&str> {
        self.kind_facts().chicken_variant
    }
    fn powered(&self) -> bool {
        self.kind_facts().powered
    }
    fn equipment(&self, slot: &str) -> Option<&dyn LootStackAccess> {
        let at = loot::EQUIPMENT_SLOTS
            .iter()
            .position(|name| *name == slot)?;
        self.facts.lazy.equipment(EquipmentSlot::ALL[at])
    }
    fn equipment_at(&self, index: usize) -> Option<(&str, &dyn LootStackAccess)> {
        loot::EQUIPMENT_SLOTS
            .iter()
            .zip(EquipmentSlot::ALL)
            .filter_map(|(name, slot)| Some((*name, self.facts.lazy.equipment(slot)?)))
            .nth(index)
    }
}

/// The damage operand: its type id and the entities it names.
struct DamageRow<'c> {
    kind: &'c str,
    source: Option<EntityRow<'c>>,
    direct: Option<EntityRow<'c>>,
}
impl<'c> DamageRow<'c> {
    fn new(facts: DamageFacts<'c>, rows: &'c dyn LootRegistries) -> Result<Self, LootError> {
        Ok(Self {
            kind: id_of(rows, RowRegistry::DAMAGE_TYPE, facts.row.0)?,
            source: facts
                .causing
                .map(|entity| EntityRow::new(entity, rows))
                .transpose()?,
            direct: facts
                .direct
                .map(|entity| EntityRow::new(entity, rows))
                .transpose()?,
        })
    }
}
impl LootDamageAccess for DamageRow<'_> {
    fn kind(&self) -> &str {
        self.kind
    }
    fn source(&self) -> Option<&dyn LootEntityAccess> {
        self.source
            .as_ref()
            .map(|entity| entity as &dyn LootEntityAccess)
    }
    fn direct(&self) -> Option<&dyn LootEntityAccess> {
        self.direct
            .as_ref()
            .map(|entity| entity as &dyn LootEntityAccess)
    }
}

/// The level operand: the reads' dimension, times and weather.
struct LevelRow<'c> {
    dimension: &'c str,
    game_time: i64,
    day_time: i64,
    weather: WeatherFacts,
}
impl<'c> LevelRow<'c> {
    fn new(reads: &'c dyn LootLevelReads) -> Self {
        let level = reads.level();
        Self {
            dimension: level.id.as_str(),
            game_time: level.game_time,
            day_time: level.day_time,
            weather: reads.weather(),
        }
    }
}
impl LootLevelAccess for LevelRow<'_> {
    fn dimension(&self) -> &str {
        self.dimension
    }
    fn game_time(&self) -> i64 {
        self.game_time
    }
    fn day_time(&self) -> i64 {
        self.day_time
    }
    fn raining(&self) -> bool {
        self.weather.raining
    }
    fn thundering(&self) -> bool {
        self.weather.thundering
    }
}

/// What the mod view reads of K-P1 facts: the entities, the damage, the level, the tool, the block, the origin and luck.
struct FactsParts<'c> {
    facts: &'c LootFacts<'c>,
    this: Option<EntityRow<'c>>,
    last_damage_player: Option<EntityRow<'c>>,
    interacting: Option<EntityRow<'c>>,
    damage: Option<DamageRow<'c>>,
    level: LevelRow<'c>,
    block: Option<(BlockFacts<'c>, StateValues<'c>)>,
    block_entity: Option<Tag>,
}
impl<'c> FactsParts<'c> {
    /// Resolves every supplied operand against the generation's rows; a row with no id refuses the call before it runs.
    fn new(
        facts: &'c LootFacts<'c>,
        rows: &'c dyn LootRegistries,
        reads: &'c dyn LootLevelReads,
    ) -> Result<Self, LootError> {
        let entity = |facts: Option<LootEntityFacts<'c>>| {
            facts.map(|facts| EntityRow::new(facts, rows)).transpose()
        };
        Ok(Self {
            facts,
            this: entity(facts.this)?,
            last_damage_player: entity(facts.last_damage_player)?,
            interacting: entity(facts.interacting)?,
            damage: facts
                .damage
                .map(|damage| DamageRow::new(damage, rows))
                .transpose()?,
            level: LevelRow::new(reads),
            block: facts
                .block
                .map(|block| (block, StateValues(block.properties))),
            block_entity: facts
                .block
                .and_then(|block| block.entity)
                .map(|entity| Tag::Compound(entity.compound().clone())),
        })
    }

    fn view(&self) -> LootParamsParts<'_> {
        LootParamsParts {
            entity: lend(&self.this),
            last_damage_player: lend(&self.last_damage_player),
            interacting_entity: lend(&self.interacting),
            damage: self
                .damage
                .as_ref()
                .map(|damage| damage as &dyn LootDamageAccess),
            tool: self.facts.tool,
            block: self.block.as_ref().map(|(block, values)| {
                mod_api::LootBlockView::new(block.definition.id().as_str(), values)
            }),
            origin: self
                .facts
                .origin
                .map(|origin| [origin.x, origin.y, origin.z]),
            block_entity: self.block_entity.as_ref(),
            level: Some(&self.level),
            luck: self.facts.luck,
            ..LootParamsParts::default()
        }
    }
}

/// The block state's serialized values, as `LootBlockView` reads them.
struct StateValues<'c>(&'c [(&'c str, &'c str)]);
impl LootBlockProperties for StateValues<'_> {
    fn property(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(property, _)| *property == name)
            .map(|&(_, value)| value)
    }
}

struct FactsContext<'c> {
    parts: &'c FactsParts<'c>,
    random: &'c mut dyn RollRandom,
    tags: RowTags<'c>,
    invalid: Option<InvalidBound>,
}
impl<'c> FactsContext<'c> {
    fn new(
        parts: &'c FactsParts<'c>,
        rows: &'c dyn RegistryRows,
        random: &'c mut dyn RollRandom,
    ) -> Self {
        Self {
            parts,
            random,
            tags: RowTags(rows),
            invalid: None,
        }
    }
    /// A draw with a bound vanilla's `nextInt` rejects fails the roll with that bound error, whatever the rule returned.
    fn finish<T>(self, result: Result<T, String>) -> Result<T, LootError> {
        match self.invalid {
            Some(error) => Err(LootError::Bound(error)),
            None => result.map_err(LootError::Registered),
        }
    }
}
impl mod_api::LootTypeContext for FactsContext<'_> {
    fn params(&self) -> mod_api::LootParamsView<'_> {
        mod_api::LootParamsView::new(self.parts.view(), sunrise_sim::api_text::captured_text)
    }
    fn tags(&self) -> &dyn mod_api::Tags {
        &self.tags
    }
    fn random(&mut self) -> &mut dyn mod_api::RandomSource {
        self
    }
}
impl mod_api::RandomSource for FactsContext<'_> {
    fn next_int(&mut self) -> i32 {
        self.random.next_int()
    }
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        self.random.next_int_bound(bound).unwrap_or_else(|error| {
            self.invalid.get_or_insert(error);
            0
        })
    }
    fn next_long(&mut self) -> i64 {
        self.random.next_long()
    }
    fn next_float(&mut self) -> f32 {
        self.random.next_float()
    }
    fn next_double(&mut self) -> f64 {
        self.random.next_double()
    }
    fn next_boolean(&mut self) -> bool {
        self.random.next_boolean()
    }
    fn next_gaussian(&mut self) -> f64 {
        self.random.next_gaussian()
    }
}

/// Tag membership answered by the generation's rows; rows cannot list members, so list reads are unavailable.
struct RowTags<'c>(&'c dyn RegistryRows);
impl RowTags<'_> {
    fn member<K>(&self, registry: RowRegistry, id: Option<&str>, tag: TagKey<K>) -> Option<bool> {
        let id = Identifier::parse(id?).ok()?;
        let row = self.0.row(registry, &id)?;
        mod_api::__private::with_tag_name(tag.untyped(), |name| {
            let tag = Identifier::parse(name?).ok()?;
            Some(self.0.has_tag(registry, &tag, row))
        })
    }
}
impl Tags for RowTags<'_> {
    fn key(&self, id: &Identifier) -> Option<TagKey> {
        mod_api::__private::tag_key(id)
    }
    fn is_in_tag(&self, item: ItemKey, tag: TagKey<ItemKey>) -> Option<bool> {
        self.member(
            RowRegistry::ITEM,
            mod_api::__private::item_key_id(item),
            tag,
        )
    }
    fn damage_type_in_tag(&self, damage_type: &str, tag: TagKey<DamageTypeKey>) -> Option<bool> {
        self.member(RowRegistry::DAMAGE_TYPE, Some(damage_type), tag)
    }
    fn item_tags(&self, _item: ItemKey) -> Option<Vec<Identifier>> {
        None
    }
    fn item_tag_names(&self) -> Option<Vec<Identifier>> {
        None
    }
    fn block_in_tag(&self, block: BlockKey, tag: TagKey<BlockKey>) -> Option<bool> {
        self.member(
            RowRegistry::BLOCK,
            mod_api::__private::block_key_id(block),
            tag,
        )
    }
    fn fluid_in_tag(&self, _fluid: FluidKey, _tag: TagKey<FluidKey>) -> Option<bool> {
        None
    }
    fn items(&self, _tag: TagKey<ItemKey>) -> TagMembers<ItemKey> {
        TagMembers::Unavailable
    }
    fn fluids(&self, _tag: TagKey<FluidKey>) -> TagMembers<FluidKey> {
        TagMembers::Unavailable
    }
    fn blocks(&self, _tag: TagKey<BlockKey>) -> TagMembers<BlockKey> {
        TagMembers::Unavailable
    }
}

#[cfg(test)]
mod registered_facts_tests {
    use mod_api::{
        Hooks, Identifier, LootStackEditor, LootTypeContext, ModEntry, ModLootCondition,
        ModLootConditionCodec, ModLootFunction, ModLootFunctionCodec, Registrar,
        RegistrationContext,
    };
    use serde_json::json;
    use std::sync::Arc;
    use sunrise_core::{
        equipment_slot::EquipmentSlot,
        geometry::Vec3,
        position::BlockPos,
        random::{LegacyRandom, RandomSource},
    };
    use sunrise_world::loot::{
        LootStack, LootStackAccess, LootStackEditAccess,
        access::{
            BlockFacts, BlockPropertyKind, ClockLayout, ClockValues, DamageFacts, EffectFacts,
            EntityFlagFacts, EntityKindFacts, EnvAttr, EnvValue, HolderSetRef, LevelFacts,
            LootBlockDefinition, LootEffects, LootEffectsRead, LootEntityFacts, LootEntityReads,
            LootError, LootFacts, LootItems, LootLevelReads, LootNbtRead, LootOps, LootParam,
            LootRegistries, LootRootModifier, LootSlotSource, LootStreams, MapId, MapSpec,
            ParamSet, SlotRange, WeatherFacts,
        },
        bind::{GenerationSources, LootGeneration, LootRegistry, NamedFamily, NamedValues},
        eval::roll_root,
        kinds::RegistryKind,
    };
    use sunrise_world::rows::{
        BlockRow, DamageTypeRow, EntityTypeRow, ItemRow, RegistryRows, RowRegistry,
    };

    const ENTITIES: [&str; 6] = [
        "test:victim",
        "test:mount",
        "test:hunter",
        "test:arrow",
        "test:player",
        "test:visitor",
    ];
    const DAMAGES: [&str; 1] = ["test:spear"];
    const ITEMS: [&str; 1] = ["minecraft:stick"];

    struct Registries {
        entities: Vec<Identifier>,
        damages: Vec<Identifier>,
        items: Vec<Identifier>,
    }
    impl Registries {
        fn new() -> Self {
            let ids = |names: &[&str]| {
                names
                    .iter()
                    .map(|name| Identifier::parse(name).unwrap())
                    .collect()
            };
            Self {
                entities: ids(&ENTITIES),
                damages: ids(&DAMAGES),
                items: ids(&ITEMS),
            }
        }
        fn table(&self, registry: RowRegistry) -> &[Identifier] {
            match registry {
                RowRegistry::ENTITY_TYPE => &self.entities,
                RowRegistry::DAMAGE_TYPE => &self.damages,
                RowRegistry::ITEM => &self.items,
                _ => &[],
            }
        }
    }
    impl RegistryRows for Registries {
        fn row(&self, registry: RowRegistry, id: &Identifier) -> Option<u32> {
            let at = self.table(registry).iter().position(|known| known == id)?;
            u32::try_from(at).ok()
        }
        fn has_tag(&self, _registry: RowRegistry, _tag: &Identifier, _row: u32) -> bool {
            false
        }
    }
    impl LootRegistries for Registries {
        fn item_id(&self, row: ItemRow) -> Option<&Identifier> {
            self.id_of(RowRegistry::ITEM, row.0)
        }
        fn id_of(&self, registry: RowRegistry, row: u32) -> Option<&Identifier> {
            self.table(registry).get(usize::try_from(row).ok()?)
        }
    }

    struct Sources<'a> {
        rows: &'a Registries,
        rules: Arc<dyn LootRegistry>,
    }
    impl GenerationSources for Sources<'_> {
        fn rows(&self) -> &dyn RegistryRows {
            self.rows
        }
        fn has_entry(&self, _registry: RegistryKind, _id: &Identifier) -> bool {
            false
        }
        fn has_tag(&self, _registry: RegistryKind, _tag: &Identifier) -> bool {
            false
        }
        fn has_row_tag(&self, _registry: RowRegistry, _tag: &Identifier) -> bool {
            false
        }
        fn has_param_set(&self, _id: &Identifier) -> bool {
            false
        }
        fn registered(&self) -> Option<&dyn LootRegistry> {
            Some(&*self.rules)
        }
    }

    fn stack(item: &str, count: i32) -> LootStack {
        LootStack {
            item: item.to_owned(),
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

    struct Candidate(ItemRow, LootStack);
    struct Items {
        registries: Registries,
    }
    impl LootItems for Items {
        type Stack = (ItemRow, i32);
        type Candidate = Candidate;
        fn registries(&self) -> &dyn LootRegistries {
            &self.registries
        }
        fn candidate(&self, item: ItemRow, count: i32) -> Candidate {
            Candidate(item, stack(ITEMS[item.0 as usize], count))
        }
        fn from_stack(&self, stack: (ItemRow, i32)) -> Candidate {
            self.candidate(stack.0, stack.1)
        }
        fn edit<'c>(&self, c: &'c mut Candidate) -> &'c mut dyn LootStackEditAccess {
            &mut c.1
        }
        fn max_stack(&self, _c: &Candidate) -> i32 {
            i32::MAX
        }
        fn split(&self, mut c: Candidate, at: i32) -> (Candidate, Candidate) {
            let tail = Candidate(c.0, stack(ITEMS[c.0.0 as usize], c.1.count - at));
            c.1.count = at;
            (c, tail)
        }
        fn into_stack(&self, c: Candidate) -> (ItemRow, i32) {
            (c.0, c.1.count)
        }
        fn root_modifiers(&self) -> &[Arc<dyn LootRootModifier<Self>>] {
            &[]
        }
    }

    struct NoBlock(Identifier);
    impl LootBlockDefinition for NoBlock {
        fn id(&self) -> &Identifier {
            &self.0
        }
        fn property(&self, _name: &str) -> Option<BlockPropertyKind<'_>> {
            None
        }
    }

    struct Reads {
        clocks: ClockValues,
        level: Identifier,
        block: NoBlock,
    }
    impl Reads {
        fn new() -> Self {
            let layout = ClockLayout::builtin();
            let totals: Arc<[i64]> = layout.ids().map(|_| 0).collect();
            Self {
                clocks: ClockValues::new(layout, totals).unwrap(),
                level: Identifier::parse("test:level").unwrap(),
                block: NoBlock(Identifier::parse("minecraft:air").unwrap()),
            }
        }
    }
    impl LootLevelReads for Reads {
        fn level(&self) -> LevelFacts<'_> {
            LevelFacts {
                id: &self.level,
                game_time: 17,
                day_time: -3,
            }
        }
        fn clocks(&self) -> &ClockValues {
            &self.clocks
        }
        fn weather(&self) -> WeatherFacts {
            WeatherFacts {
                raining: true,
                thundering: false,
            }
        }
        fn block(&self, _at: BlockPos) -> BlockFacts<'_> {
            BlockFacts {
                block: BlockRow(0),
                properties: &[],
                definition: &self.block,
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

    struct NoEffects;
    impl LootEffects for NoEffects {
        fn nearest_structure(
            &mut self,
            _tag: HolderSetRef,
            _from: BlockPos,
            _radius: i32,
            _skip_known: bool,
        ) -> Option<BlockPos> {
            None
        }
        fn create_map(&mut self, _spec: MapSpec) -> Result<MapId, LootError> {
            Err(LootError::Effect("no maps".into()))
        }
    }

    struct Quiet;
    impl LootEffectsRead for Quiet {
        fn effect(&self, _id: &Identifier) -> Option<EffectFacts> {
            None
        }
    }
    impl LootSlotSource for Quiet {
        fn stack(&self, _slot: i32) -> Option<&dyn LootStackAccess> {
            None
        }
    }

    /// One entity's owner-side reads: its type-specific facts, held item and mount.
    struct Beast {
        row: EntityTypeRow,
        flags: EntityFlagFacts,
        kind: EntityKindFacts<'static>,
        mainhand: Option<LootStack>,
        mount: Option<Box<Beast>>,
    }
    impl Beast {
        fn new(row: u32) -> Self {
            Self {
                row: EntityTypeRow(row),
                flags: EntityFlagFacts::default(),
                kind: EntityKindFacts {
                    living: true,
                    ..EntityKindFacts::default()
                },
                mainhand: None,
                mount: None,
            }
        }
        fn facts(&self) -> LootEntityFacts<'_> {
            LootEntityFacts {
                row: self.row,
                uuid: [0; 4],
                pos: Vec3::new(0.0, 0.0, 0.0),
                flags: self.flags,
                lazy: self,
            }
        }
    }
    impl LootEntityReads for Beast {
        fn kind_facts(&self) -> EntityKindFacts<'_> {
            self.kind
        }
        fn equipment(&self, slot: EquipmentSlot) -> Option<&dyn LootStackAccess> {
            if slot != EquipmentSlot::MainHand {
                return None;
            }
            self.mainhand
                .as_ref()
                .map(|held| held as &dyn LootStackAccess)
        }
        fn effects(&self) -> &dyn LootEffectsRead {
            &Quiet
        }
        fn vehicle(&self) -> Option<LootEntityFacts<'_>> {
            self.mount.as_deref().map(Beast::facts)
        }
        fn passenger(&self) -> Option<LootEntityFacts<'_>> {
            None
        }
        fn targeted(&self) -> Option<LootEntityFacts<'_>> {
            None
        }
        fn nbt(&self) -> Option<&dyn LootNbtRead> {
            None
        }
        fn slots(&self, _range: SlotRange) -> &dyn LootSlotSource {
            &Quiet
        }
        fn team(&self) -> Option<&str> {
            None
        }
        fn score(&self, _objective: &str) -> Option<i32> {
            None
        }
    }

    /// A killed sheep on a mount, hit by a hunter's arrow, with a player and a visitor in the roll.
    struct Scene {
        victim: Beast,
        hunter: Beast,
        arrow: Beast,
        player: Beast,
        visitor: Beast,
    }
    impl Scene {
        fn new() -> Self {
            let mut victim = Beast::new(0);
            victim.flags.on_fire = true;
            victim.kind.sheep = Some(("red", true));
            victim.mainhand = Some(stack("minecraft:stick", 3));
            victim.mount = Some(Box::new(Beast::new(1)));
            Self {
                victim,
                hunter: Beast::new(2),
                arrow: Beast::new(3),
                player: Beast::new(4),
                visitor: Beast::new(5),
            }
        }
        fn facts(&self, damage_row: u32) -> LootFacts<'_> {
            let set = [
                LootParam::ThisEntity,
                LootParam::LastDamagePlayer,
                LootParam::InteractingEntity,
                LootParam::DamageSource,
                LootParam::Origin,
            ]
            .into_iter()
            .fold(ParamSet::default(), ParamSet::with);
            LootFacts {
                set,
                origin: Some(Vec3::new(1.0, 2.0, 3.0)),
                this: Some(self.victim.facts()),
                interacting: Some(self.visitor.facts()),
                attacker: None,
                direct_attacker: None,
                last_damage_player: Some(self.player.facts()),
                damage: Some(DamageFacts {
                    row: DamageTypeRow(damage_row),
                    direct: Some(self.arrow.facts()),
                    causing: Some(self.hunter.facts()),
                    source_pos: None,
                }),
                tool: None,
                explosion_radius: None,
                block: None,
                enchantment_level: None,
                luck: 1.5,
            }
        }
    }

    const PARAMS: [&str; 5] = [
        "minecraft:this_entity",
        "minecraft:damage_source",
        "minecraft:last_damage_player",
        "minecraft:interacting_entity",
        "minecraft:origin",
    ];

    /// The mod's rules: the condition reads every projected operand, the function draws from the roll's stream.
    #[derive(Clone, Copy)]
    struct Rules;
    #[mod_api::__subscriptions]
    impl Hooks for Rules {
        fn register(&self, r: &mut dyn Registrar, _: &RegistrationContext) {
            r.register_loot_function_type(&Identifier::parse("proof:read").unwrap(), Rules);
            r.register_loot_condition_type(&Identifier::parse("proof:spear_hit").unwrap(), Rules);
        }
    }
    impl ModLootFunctionCodec for Rules {
        fn decode(&self, _: &serde_json::Value) -> Result<Arc<dyn ModLootFunction>, String> {
            Ok(Arc::new(Rules))
        }
    }
    impl ModLootConditionCodec for Rules {
        fn decode(&self, _: &serde_json::Value) -> Result<Arc<dyn ModLootCondition>, String> {
            Ok(Arc::new(Rules))
        }
    }
    fn declared() -> Vec<Identifier> {
        PARAMS
            .iter()
            .map(|param| Identifier::parse(param).unwrap())
            .collect()
    }
    impl ModLootCondition for Rules {
        fn referenced_context_params(&self) -> Vec<Identifier> {
            declared()
        }
        fn test(&self, context: &mut dyn LootTypeContext) -> Result<bool, String> {
            let params = context.params();
            let (Some(victim), Some(damage)) = (params.entity(), params.damage()) else {
                return Ok(false);
            };
            let (Some(mount), Some(source), Some(direct), Some(level)) = (
                victim.vehicle(),
                damage.source(),
                damage.direct(),
                params.level(),
            ) else {
                return Ok(false);
            };
            Ok(victim.kind() == "test:victim"
                && victim.living()
                && victim.on_fire()
                && !victim.baby()
                && victim.sheep() == Some(("red", true))
                && victim.equipment_iter().next().map(|(slot, _)| slot) == Some("mainhand")
                && mount.kind() == "test:mount"
                && damage.kind() == "test:spear"
                && source.kind() == "test:hunter"
                && direct.kind() == "test:arrow"
                && params.last_damage_player().map(|player| player.kind()) == Some("test:player")
                && params.interacting_entity().map(|entity| entity.kind()) == Some("test:visitor")
                && params.origin() == Some([1.0, 2.0, 3.0])
                && params.luck() == 1.5
                && (level.dimension(), level.game_time(), level.day_time())
                    == ("test:level", 17, -3)
                && level.raining()
                && !level.thundering())
        }
    }
    impl ModLootFunction for Rules {
        fn referenced_context_params(&self) -> Vec<Identifier> {
            declared()
        }
        fn apply(
            &self,
            stack: &mut LootStackEditor<'_>,
            context: &mut dyn LootTypeContext,
        ) -> Result<(), String> {
            let held = context
                .params()
                .entity()
                .and_then(|victim| victim.equipment("mainhand"))
                .map(|held| held.count())
                .ok_or("the victim holds nothing")?;
            let draw = context.random().next_int_bound(1000);
            stack.set_count(draw + held);
            Ok(())
        }
    }

    fn table() -> serde_json::Value {
        json!({"pools": [{
            "rolls": 1,
            "entries": [{
                "type": "minecraft:item",
                "name": "minecraft:stick",
                "modifier": [{"type": "proof:read", "condition": {"type": "proof:spear_hit"}}]
            }]
        }]})
    }

    /// Binds the mod rules through `registry()` and rolls the root on a `Given` stream seeded with 5, with the mod installed.
    fn roll(facts: &LootFacts<'_>) -> (Result<Vec<(ItemRow, i32)>, LootError>, LegacyRandom) {
        let mut out = None;
        mod_platform::testing::with_mods(
            vec![ModEntry::new("proof", Box::new(Rules))].into(),
            || {
                mod_platform::__private::part_tests::install_parts_fixture(
                    mod_api::__private::mods(),
                )
                .unwrap();
                let items = Items {
                    registries: Registries::new(),
                };
                let id = Identifier::parse("proof:table").unwrap();
                let mut named = NamedValues::default();
                named.insert(NamedFamily::Table, &id, table());
                let loot = LootGeneration::bind(
                    &named,
                    &Sources {
                        rows: &items.registries,
                        rules: super::registry(),
                    },
                )
                .unwrap();
                let reads = Reads::new();
                let mut effects = NoEffects;
                let mut random = LegacyRandom::new(5);
                let rolled = roll_root(
                    &loot,
                    loot.table_id(&id).unwrap(),
                    LootStreams::Given(&mut random),
                    LootOps {
                        facts,
                        reads: &reads,
                        items: &items,
                        dynamic: None,
                        effects: &mut effects,
                    },
                )
                .map(|root| root.stacks);
                out = Some((rolled, random));
            },
        );
        out.unwrap()
    }

    #[test]
    fn registered_rules_read_entity_damage_and_level_and_draw_from_the_selected_stream() {
        let scene = Scene::new();
        let (rolled, mut random) = roll(&scene.facts(0));
        let mut reference = LegacyRandom::new(5);
        let draw = RandomSource::next_int_bound(&mut reference, 1000).unwrap();
        assert_eq!(rolled.unwrap(), vec![(ItemRow(0), draw + 3)]);
        assert_eq!(
            RandomSource::next_long(&mut random),
            RandomSource::next_long(&mut reference)
        );
    }

    #[test]
    fn a_registered_condition_sees_an_absent_entity_as_absent_and_draws_nothing() {
        let scene = Scene::new();
        let mut facts = scene.facts(0);
        facts.this = None;
        let (rolled, mut random) = roll(&facts);
        assert_eq!(rolled.unwrap(), vec![(ItemRow(0), 1)]);
        assert_eq!(
            RandomSource::next_long(&mut random),
            RandomSource::next_long(&mut LegacyRandom::new(5))
        );
    }

    #[test]
    fn a_damage_row_with_no_id_refuses_the_roll_before_the_rule_runs() {
        let scene = Scene::new();
        let (rolled, mut random) = roll(&scene.facts(99));
        assert!(matches!(
            rolled,
            Err(LootError::Registered(ref message)) if message.contains("has no id")
        ));
        assert_eq!(
            RandomSource::next_long(&mut random),
            RandomSource::next_long(&mut LegacyRandom::new(5))
        );
    }
}
