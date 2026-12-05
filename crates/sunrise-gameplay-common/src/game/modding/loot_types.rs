//! Direct, owner-scoped adapters for the two loot map-codec registries.
use super::api_values::loot_values::{loot_params, loot_stack_editor};
#[cfg(test)]
#[path = "loot_types/tests.rs"]
mod tests;
use mod_api::__private::{LootBlockProperties, LootParamsParts};
use mod_api::{
    BlockKey, DamageTypeKey, FluidKey, Identifier, ItemKey, ModLootCondition,
    ModLootConditionCodec, ModLootFunction, ModLootFunctionCodec, TagKey, TagMembers, Tags,
};
use std::{collections::HashMap, sync::Arc};
use sunrise_core::nbt::Tag;
use sunrise_world::loot::{
    self,
    access::{
        BlockFacts, LootError, LootFacts, LootParam, LootRegisteredCondition,
        LootRegisteredFunction, ParamSet, RegisteredCall,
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
        Ok(DecodedRule {
            rule: Arc::new(FactsFunction {
                declared: declared(&params)?,
                rule,
            }),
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
        Ok(DecodedRule {
            rule: Arc::new(FactsCondition {
                declared: declared(&params)?,
                rule,
            }),
            referenced_params: referenced(&params),
        })
    }
}

fn referenced(params: &[Identifier]) -> Vec<String> {
    params.iter().map(ToString::to_string).collect()
}

/// The declared parameters as a set, once at decode; a name that is no loot context parameter refuses the rule.
fn declared(params: &[Identifier]) -> Result<ParamSet, String> {
    params.iter().try_fold(ParamSet::default(), |set, param| {
        LootParam::from_id(param.as_str())
            .map(|param| set.with(param))
            .ok_or_else(|| format!("references unknown loot context parameter {param}"))
    })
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

/// Parameters the mod view lends as entity or damage rows, which K-P1 facts carry only as rows without ids.
const ROW_ONLY: [LootParam; 4] = [
    LootParam::ThisEntity,
    LootParam::LastDamagePlayer,
    LootParam::InteractingEntity,
    LootParam::DamageSource,
];

/// A registered function run over K-P1 facts; `declared` is its referenced parameter set.
struct FactsFunction {
    rule: Arc<dyn ModLootFunction>,
    declared: ParamSet,
}
impl LootRegisteredFunction for FactsFunction {
    fn apply(
        &self,
        call: RegisteredCall<'_>,
        stack: &mut dyn loot::LootStackEditAccess,
    ) -> Result<(), LootError> {
        let parts = FactsParts::new(call.facts, self.declared)?;
        let mut editor = loot_stack_editor(stack);
        let mut context = FactsContext::new(&parts, call.rows, call.stream);
        let result = self.rule.apply(&mut editor, &mut context);
        context.finish(result)
    }
}

/// A registered condition run over K-P1 facts; `declared` is its referenced parameter set.
struct FactsCondition {
    rule: Arc<dyn ModLootCondition>,
    declared: ParamSet,
}
impl LootRegisteredCondition for FactsCondition {
    fn test(&self, call: RegisteredCall<'_>) -> Result<bool, LootError> {
        let parts = FactsParts::new(call.facts, self.declared)?;
        let mut context = FactsContext::new(&parts, call.rows, call.stream);
        let result = self.rule.test(&mut context);
        context.finish(result)
    }
}

/// What the mod view reads of K-P1 facts: the tool, the block state and entity, the origin and luck.
struct FactsParts<'c> {
    facts: &'c LootFacts<'c>,
    block: Option<(BlockFacts<'c>, StateValues<'c>)>,
    block_entity: Option<Tag>,
}
impl<'c> FactsParts<'c> {
    /// A declared parameter the roll supplies but the mod view cannot lend refuses the call before it runs.
    fn new(facts: &'c LootFacts<'c>, declared: ParamSet) -> Result<Self, LootError> {
        if let Some(param) = ROW_ONLY
            .into_iter()
            .find(|&param| declared.contains(param) && facts.set.contains(param))
        {
            return Err(LootError::Registered(format!(
                "reads {}, which loot facts lend to mods only as an entity or damage row",
                param.id()
            )));
        }
        Ok(Self {
            facts,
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
            tool: self.facts.tool,
            block: self.block.as_ref().map(|(block, values)| {
                mod_api::LootBlockView::new(block.definition.id().as_str(), values)
            }),
            origin: self
                .facts
                .origin
                .map(|origin| [origin.x, origin.y, origin.z]),
            block_entity: self.block_entity.as_ref(),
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
