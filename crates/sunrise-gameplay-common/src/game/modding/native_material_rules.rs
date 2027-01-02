//! Native worker adapters for API-owned material condition and rule types: the
//! engine's `ModMaterialConditionType` and `ModMaterialRuleType` around a mod's
//! `MaterialConditionType` and `MaterialRuleType`.
use super::api_values::block_state::Index;
use super::native_worldgen::WorkerResources;
use mod_api::{
    BiomeKey, BlockKey, BlockMetadata, BlockState, CompiledMaterialCondition, CompiledMaterialRule,
    MaterialCompileContext, MaterialCondition, MaterialConditionEvaluator, MaterialConditionRef,
    MaterialConditionType, MaterialDecodeContext, MaterialDensity, MaterialEvalContext,
    MaterialNoise, MaterialRandom, MaterialRandomFactory, MaterialRule, MaterialRuleError,
    MaterialRuleEvaluator, MaterialRuleRef, MaterialRuleType, MaterialVerticalAnchor,
};
use std::any::Any;
use std::sync::Arc;
use sunrise_core::nbt::Tag;
use sunrise_world::registry::BlockStateId;
use sunrise_world::worldgen::anchor::VerticalAnchor;
use sunrise_world::worldgen::material_condition::MaterialCondition as EngineCondition;
use sunrise_world::worldgen::material_condition::MaterialRule as EngineRule;
use sunrise_world::worldgen::material_condition::mod_types::{
    CompiledModCondition, CompiledModRule, ModMaterialCompileContext, ModMaterialCondition,
    ModMaterialConditionEvaluator, ModMaterialConditionType, ModMaterialConditionTypes,
    ModMaterialDecode, ModMaterialError, ModMaterialEvalContext, ModMaterialRandom,
    ModMaterialRule, ModMaterialRuleEvaluator, ModMaterialRuleType, ModMaterialRuleTypes,
};

fn boxed(error: impl std::error::Error + Send + Sync + 'static) -> ModMaterialError {
    Box::new(error)
}

fn material_error(cause: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> MaterialRuleError {
    MaterialRuleError::new(cause)
}

fn message_error(message: impl ToString) -> MaterialRuleError {
    MaterialRuleError::new(std::io::Error::other(message.to_string()))
}

struct Decoding<'a> {
    engine: &'a dyn ModMaterialDecode,
    worker: Option<&'a WorkerResources>,
    from_condition: bool,
}
impl Decoding<'_> {
    fn worker(&self) -> Result<&WorkerResources, MaterialRuleError> {
        self.worker
            .ok_or_else(|| message_error("material block lookup needs prepared worker resources"))
    }
}
fn known_block(metadata: &dyn BlockMetadata, block: BlockKey) -> Result<(), MaterialRuleError> {
    metadata
        .name(block)
        .map(|_| ())
        .map_err(|_| message_error(format!("unknown block {block:?}")))
}
fn known_properties(
    metadata: &dyn BlockMetadata,
    block: BlockKey,
    properties: &[(&str, &str)],
) -> Result<(), MaterialRuleError> {
    if properties.is_empty() {
        return Ok(());
    }
    let definition = metadata.state_definition(block).map_err(material_error)?;
    for (name, value) in properties {
        let Some(property) = definition.iter().find(|property| property.name == *name) else {
            return Err(message_error(format!(
                "unknown block property {name:?} for {block:?}"
            )));
        };
        if !property.values.iter().any(|allowed| allowed == value) {
            return Err(message_error(format!(
                "invalid value {value:?} for block property {name:?}"
            )));
        }
    }
    Ok(())
}
impl MaterialDecodeContext for Decoding<'_> {
    fn metadata(&self) -> &dyn BlockMetadata {
        self.worker
            .map(|worker| worker.metadata as &dyn BlockMetadata)
            .unwrap_or(&EmptyMetadata)
    }
    fn state(&self, block: BlockKey) -> Result<BlockState, MaterialRuleError> {
        let worker = self.worker()?;
        known_block(worker.metadata, block)?;
        Ok(worker.state(block))
    }
    fn state_with(
        &self,
        block: BlockKey,
        properties: &[(&str, &str)],
    ) -> Result<BlockState, MaterialRuleError> {
        let worker = self.worker()?;
        known_block(worker.metadata, block)?;
        known_properties(worker.metadata, block, properties)?;
        let Some(registry) = self.engine.registry() else {
            return Err(message_error(
                "material block lookup needs prepared worker resources",
            ));
        };
        Ok(worker.state_with(registry, block, properties))
    }
    fn decode_block_state(&self, config: &Tag) -> Result<BlockState, MaterialRuleError> {
        let value = sunrise_core::json_nbt::tag_to_json(config).map_err(material_error)?;
        let id = self
            .engine
            .decode_block_state(&value.to_string())
            .map_err(material_error)?;
        self.worker()?
            .index
            .to_api(id)
            .map_err(|e| message_error(format!("invalid block state: {e:?}")))
    }
    fn condition(&self, config: &Tag) -> Result<MaterialConditionRef, MaterialRuleError> {
        let value = sunrise_core::json_nbt::tag_to_json(config).map_err(material_error)?;
        let condition = self
            .engine
            .condition(&value.to_string())
            .map_err(material_error)?;
        Ok(condition_ref(condition))
    }
    fn rule(&self, config: &Tag) -> Result<MaterialRuleRef, MaterialRuleError> {
        if self.from_condition {
            return Err(message_error(
                "a nested material rule cannot be decoded inside a material condition type",
            ));
        }
        let value = sunrise_core::json_nbt::tag_to_json(config).map_err(material_error)?;
        let rule = self
            .engine
            .rule(&value.to_string())
            .map_err(material_error)?;
        Ok(rule_ref(rule))
    }
}

struct EmptyMetadata;
impl BlockMetadata for EmptyMetadata {
    fn name(&self, _: BlockKey) -> Result<&str, mod_api::BlockStateError> {
        Err(mod_api::BlockStateError::Unavailable)
    }
    fn key(&self, _: &str) -> Option<BlockKey> {
        None
    }
    fn default_state(&self, _: BlockKey) -> Result<BlockState, mod_api::BlockStateError> {
        Err(mod_api::BlockStateError::Unavailable)
    }
    fn state_definition(
        &self,
        _: BlockKey,
    ) -> Result<mod_api::StateProperties<'_>, mod_api::BlockStateError> {
        Err(mod_api::BlockStateError::Unavailable)
    }
    fn property(&self, _: BlockState, _: &str) -> Result<Option<&str>, mod_api::BlockStateError> {
        Err(mod_api::BlockStateError::Unavailable)
    }
    fn with(
        &self,
        _: BlockState,
        _: &str,
        _: &str,
    ) -> Result<BlockState, mod_api::BlockStateError> {
        Err(mod_api::BlockStateError::Unavailable)
    }
    fn of(
        &self,
        _: BlockKey,
        _: &[mod_api::StateConstraint],
    ) -> Result<BlockState, mod_api::BlockStateError> {
        Err(mod_api::BlockStateError::Unavailable)
    }
    fn visit_properties(
        &self,
        _: BlockState,
        _: &mut dyn FnMut(&str, &str),
    ) -> Result<(), mod_api::BlockStateError> {
        Err(mod_api::BlockStateError::Unavailable)
    }
}

fn worker_for(context: &dyn ModMaterialDecode) -> Option<&WorkerResources> {
    context
        .registry()
        .and_then(|registry| WorkerResources::get(registry).ok())
}

fn condition_ref(condition: EngineCondition) -> MaterialConditionRef {
    let condition = Arc::new(condition);
    let mod_condition = match condition.as_ref() {
        EngineCondition::Mod { inner, .. } => {
            let inner: &dyn Any = &**inner;
            inner
                .downcast_ref::<ModCondition>()
                .map(|c| c.inner.clone())
        }
        _ => None,
    };
    let payload: Arc<dyn Any + Send + Sync> = Arc::new(condition);
    mod_api::__private::material_condition_ref(payload, mod_condition)
}

fn rule_ref(rule: EngineRule) -> MaterialRuleRef {
    let rule = Arc::new(rule);
    let mod_rule = match rule.as_ref() {
        EngineRule::Mod { inner, .. } => {
            let inner: &dyn Any = &**inner;
            inner.downcast_ref::<ModRule>().map(|r| r.inner.clone())
        }
        EngineRule::Deferred(cell) => cell.filled().and_then(|filled| match filled {
            EngineRule::Mod { inner, .. } => {
                let inner: &dyn Any = &**inner;
                inner.downcast_ref::<ModRule>().map(|r| r.inner.clone())
            }
            _ => None,
        }),
        _ => None,
    };
    let payload: Arc<dyn Any + Send + Sync> = Arc::new(rule);
    mod_api::__private::material_rule_ref(payload, mod_rule)
}

struct ConditionType {
    inner: Arc<dyn MaterialConditionType>,
}
impl ModMaterialConditionType for ConditionType {
    fn decode(
        &self,
        config: &serde_json::Value,
        context: &dyn ModMaterialDecode,
    ) -> Result<Arc<dyn ModMaterialCondition>, ModMaterialError> {
        let tag = sunrise_core::json_nbt::json_to_tag(config).map_err(boxed)?;
        let worker = worker_for(context);
        let decoding = Decoding {
            engine: context,
            worker,
            from_condition: true,
        };
        let inner = self.inner.decode(&decoding, &tag).map_err(boxed)?;
        Ok(Arc::new(ModCondition {
            inner,
            index: worker.map(|worker| worker.index.clone()),
        }))
    }
}

struct RuleType {
    inner: Arc<dyn MaterialRuleType>,
}
impl ModMaterialRuleType for RuleType {
    fn decode(
        &self,
        config: &serde_json::Value,
        context: &dyn ModMaterialDecode,
    ) -> Result<Arc<dyn ModMaterialRule>, ModMaterialError> {
        let tag = sunrise_core::json_nbt::json_to_tag(config).map_err(boxed)?;
        let worker = worker_for(context);
        let decoding = Decoding {
            engine: context,
            worker,
            from_condition: false,
        };
        let inner = self.inner.decode(&decoding, &tag).map_err(boxed)?;
        Ok(Arc::new(ModRule {
            inner,
            index: worker.map(|worker| worker.index.clone()),
        }))
    }
}

struct ModCondition {
    inner: Arc<dyn MaterialCondition>,
    index: Option<Arc<Index>>,
}
impl std::fmt::Debug for ModCondition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModCondition")
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}
impl ModMaterialCondition for ModCondition {
    fn compile(
        &self,
        context: &mut dyn ModMaterialCompileContext,
    ) -> Result<Box<dyn ModMaterialConditionEvaluator>, ModMaterialError> {
        let mut view = CompileView {
            inner: context,
            index: self.index.clone(),
        };
        let evaluator = self.inner.compile(&mut view).map_err(boxed)?;
        Ok(Box::new(ConditionEvaluator {
            inner: evaluator,
            index: self.index.clone(),
        }))
    }
}

struct ModRule {
    inner: Arc<dyn MaterialRule>,
    index: Option<Arc<Index>>,
}
impl std::fmt::Debug for ModRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModRule")
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}
impl ModMaterialRule for ModRule {
    fn compile(
        &self,
        context: &mut dyn ModMaterialCompileContext,
    ) -> Result<Box<dyn ModMaterialRuleEvaluator>, ModMaterialError> {
        let mut view = CompileView {
            inner: context,
            index: self.index.clone(),
        };
        let evaluator = self.inner.compile(&mut view).map_err(boxed)?;
        Ok(Box::new(RuleEvaluator {
            inner: evaluator,
            index: self.index.clone(),
        }))
    }
}

struct ConditionEvaluator {
    inner: Box<dyn MaterialConditionEvaluator>,
    index: Option<Arc<Index>>,
}
impl std::fmt::Debug for ConditionEvaluator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConditionEvaluator")
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}
impl ModMaterialConditionEvaluator for ConditionEvaluator {
    fn test(&mut self, context: &mut dyn ModMaterialEvalContext) -> Result<bool, ModMaterialError> {
        let mut view = EvalView {
            inner: context,
            index: self.index.as_deref(),
        };
        self.inner.test(&mut view).map_err(boxed)
    }
}

struct RuleEvaluator {
    inner: Box<dyn MaterialRuleEvaluator>,
    index: Option<Arc<Index>>,
}
impl std::fmt::Debug for RuleEvaluator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuleEvaluator")
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}
impl ModMaterialRuleEvaluator for RuleEvaluator {
    fn apply(
        &mut self,
        context: &mut dyn ModMaterialEvalContext,
    ) -> Result<Option<BlockStateId>, ModMaterialError> {
        let mut view = EvalView {
            inner: context,
            index: self.index.as_deref(),
        };
        let Some(state) = self.inner.apply(&mut view).map_err(boxed)? else {
            return Ok(None);
        };
        let Some(index) = &self.index else {
            return Err(boxed(std::io::Error::other(
                "mod material rule answered a block state without prepared worker resources",
            )));
        };
        index
            .to_engine(state)
            .map(Some)
            .map_err(|e| boxed(std::io::Error::other(format!("invalid block state: {e:?}"))))
    }
}

struct CompileView<'a> {
    inner: &'a mut dyn ModMaterialCompileContext,
    #[allow(dead_code)]
    index: Option<Arc<Index>>,
}
impl MaterialCompileContext for CompileView<'_> {
    fn noise(&mut self, name: &str, is_3d: bool) -> Result<MaterialNoise, MaterialRuleError> {
        self.inner
            .noise(name, is_3d)
            .map(MaterialNoise::material_noise_handle)
            .map_err(material_error)
    }
    fn random_factory(&mut self, name: &str) -> Result<MaterialRandomFactory, MaterialRuleError> {
        self.inner
            .random_factory(name)
            .map(MaterialRandomFactory::material_random_factory_handle)
            .map_err(material_error)
    }
    fn densities_in_chunk(&mut self) -> Result<Vec<MaterialDensity>, MaterialRuleError> {
        self.inner
            .densities_in_chunk()
            .map(|indices| {
                indices
                    .into_iter()
                    .map(MaterialDensity::material_density_handle)
                    .collect()
            })
            .map_err(material_error)
    }
    fn condition(
        &mut self,
        condition: &MaterialConditionRef,
    ) -> Result<CompiledMaterialCondition, MaterialRuleError> {
        let payload = mod_api::__private::material_condition_payload(condition);
        let condition = payload
            .downcast_ref::<Arc<EngineCondition>>()
            .ok_or_else(|| {
                message_error("nested material condition payload is not an engine condition")
            })?;
        let compiled = self.inner.condition(condition).map_err(material_error)?;
        Ok(CompiledMaterialCondition::from_payload(Box::new(compiled)))
    }
    fn rule(&mut self, rule: &MaterialRuleRef) -> Result<CompiledMaterialRule, MaterialRuleError> {
        let payload = mod_api::__private::material_rule_payload(rule);
        let rule = payload
            .downcast_ref::<Arc<EngineRule>>()
            .ok_or_else(|| message_error("nested material rule payload is not an engine rule"))?;
        let compiled = self.inner.rule(rule).map_err(material_error)?;
        Ok(CompiledMaterialRule::from_payload(Box::new(compiled)))
    }
    fn sea_level(&self) -> i32 {
        self.inner.sea_level()
    }
    fn resolve_anchor_y(&self, anchor: MaterialVerticalAnchor) -> i32 {
        let anchor = match anchor {
            MaterialVerticalAnchor::Absolute(y) => VerticalAnchor::Absolute(y),
            MaterialVerticalAnchor::AboveBottom(offset) => VerticalAnchor::AboveBottom(offset),
            MaterialVerticalAnchor::BelowTop(offset) => VerticalAnchor::BelowTop(offset),
            MaterialVerticalAnchor::RelativeToSeaLevel(offset) => {
                VerticalAnchor::RelativeToSeaLevel(offset)
            }
        };
        self.inner.resolve_anchor_y(anchor)
    }
    fn possible_biomes(&mut self) -> Result<Option<Vec<BiomeKey>>, MaterialRuleError> {
        match self.inner.possible_biomes().map_err(material_error)? {
            None => Ok(None),
            Some(names) => names
                .into_iter()
                .map(|name| BiomeKey::parse(&name).map_err(material_error))
                .collect::<Result<Vec<_>, _>>()
                .map(Some),
        }
    }
}

#[derive(Debug)]
struct RandomAdapter(Box<dyn ModMaterialRandom>);
impl MaterialRandom for RandomAdapter {
    fn next_float(&mut self) -> f32 {
        self.0.next_float()
    }
    fn next_double(&mut self) -> f64 {
        self.0.next_double()
    }
    fn next_boolean(&mut self) -> bool {
        self.0.next_boolean()
    }
    fn next_int(&mut self, bound: i32) -> Result<i32, MaterialRuleError> {
        self.0.next_int(bound).map_err(material_error)
    }
}

struct EvalView<'a> {
    inner: &'a mut dyn ModMaterialEvalContext,
    index: Option<&'a Index>,
}
impl MaterialEvalContext for EvalView<'_> {
    fn position(&self) -> [i32; 3] {
        let p = self.inner.position();
        [p.x, p.y, p.z]
    }
    fn preliminary_surface(&mut self) -> Result<f32, MaterialRuleError> {
        self.inner.preliminary_surface().map_err(material_error)
    }
    fn preliminary_surface_at(&mut self, x: i32, z: i32) -> Result<f32, MaterialRuleError> {
        self.inner
            .preliminary_surface_at(x, z)
            .map_err(material_error)
    }
    fn biome(&mut self) -> Result<Option<BiomeKey>, MaterialRuleError> {
        match self.inner.biome().map_err(material_error)? {
            None => Ok(None),
            Some(name) => Ok(Some(BiomeKey::parse(&name).map_err(material_error)?)),
        }
    }
    fn surface_depth(&mut self) -> i32 {
        self.inner.surface_depth()
    }
    fn stone_depth_above(&mut self) -> i32 {
        self.inner.stone_depth_above()
    }
    fn stone_depth_below(&mut self) -> i32 {
        self.inner.stone_depth_below()
    }
    fn water_height(&mut self) -> i32 {
        self.inner.water_height()
    }
    fn surface_secondary(&mut self) -> f64 {
        self.inner.surface_secondary()
    }
    fn min_surface_level(&mut self) -> Result<i32, MaterialRuleError> {
        self.inner.min_surface_level().map_err(material_error)
    }
    fn surface_gradient_x(&mut self) -> i32 {
        self.inner.surface_gradient_x()
    }
    fn surface_gradient_z(&mut self) -> i32 {
        self.inner.surface_gradient_z()
    }
    fn sea_level(&mut self) -> i32 {
        self.inner.sea_level()
    }
    fn band(&mut self) -> Result<BlockState, MaterialRuleError> {
        let state = self.inner.band().map_err(material_error)?;
        let Some(index) = self.index else {
            return Err(message_error(
                "material band needs prepared worker resources",
            ));
        };
        index
            .to_api(state)
            .map_err(|e| message_error(format!("invalid block state: {e:?}")))
    }
    fn noise(&mut self, noise: MaterialNoise) -> Result<f64, MaterialRuleError> {
        self.inner
            .noise(noise.material_noise_index())
            .map_err(material_error)
    }
    fn density(&mut self, density: MaterialDensity) -> Result<f32, MaterialRuleError> {
        self.inner
            .density(density.material_density_index())
            .map_err(material_error)
    }
    fn random(&mut self, factory: MaterialRandomFactory) -> Box<dyn MaterialRandom> {
        Box::new(RandomAdapter(
            self.inner.random(factory.material_random_factory_index()),
        ))
    }
    fn test_compiled(
        &mut self,
        condition: &mut CompiledMaterialCondition,
    ) -> Result<bool, MaterialRuleError> {
        let payload = CompiledMaterialCondition::compiled_material_condition_payload(condition);
        let condition = payload
            .downcast_mut::<CompiledModCondition>()
            .ok_or_else(|| {
                message_error("compiled material condition payload is not an engine condition")
            })?;
        self.inner.test_compiled(condition).map_err(material_error)
    }
    fn apply_compiled(
        &mut self,
        rule: &mut CompiledMaterialRule,
    ) -> Result<Option<BlockState>, MaterialRuleError> {
        let payload = CompiledMaterialRule::compiled_material_rule_payload(rule);
        let rule = payload
            .downcast_mut::<CompiledModRule>()
            .ok_or_else(|| message_error("compiled material rule payload is not an engine rule"))?;
        let Some(state) = self.inner.apply_compiled(rule).map_err(material_error)? else {
            return Ok(None);
        };
        let Some(index) = self.index else {
            return Err(message_error(
                "nested material rule answered a block state without prepared worker resources",
            ));
        };
        index
            .to_api(state)
            .map(Some)
            .map_err(|e| message_error(format!("invalid block state: {e:?}")))
    }
}

/// Registered API condition declarations become engine adapters once.
pub fn installed_material_condition_types() -> ModMaterialConditionTypes {
    mod_api::__private::material_condition_type_declarations()
        .into_iter()
        .map(|(id, _mod_id, inner)| {
            let ty: Arc<dyn ModMaterialConditionType> = Arc::new(ConditionType { inner });
            (id, ty)
        })
        .collect()
}

/// Registered API rule declarations become engine adapters once.
pub fn installed_material_rule_types() -> ModMaterialRuleTypes {
    mod_api::__private::material_rule_type_declarations()
        .into_iter()
        .map(|(id, _mod_id, inner)| {
            let ty: Arc<dyn ModMaterialRuleType> = Arc::new(RuleType { inner });
            (id, ty)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sunrise_world::registry::BlockStateId;
    use sunrise_world::worldgen::material_condition::MaterialCondition as EngineCondition;
    use sunrise_world::worldgen::material_condition::MaterialRule as EngineRule;

    struct StubDecode;
    impl ModMaterialDecode for StubDecode {
        fn decode_block_state(&self, _: &str) -> Result<BlockStateId, ModMaterialError> {
            Err(boxed(std::io::Error::other("no blocks")))
        }
        fn condition(&self, _: &str) -> Result<EngineCondition, ModMaterialError> {
            Err(boxed(std::io::Error::other("no conditions")))
        }
        fn rule(&self, _: &str) -> Result<EngineRule, ModMaterialError> {
            Err(boxed(std::io::Error::other("no rules")))
        }
    }

    #[derive(Debug)]
    struct StubRandom;
    impl ModMaterialRandom for StubRandom {
        fn next_float(&mut self) -> f32 {
            0.0
        }
        fn next_double(&mut self) -> f64 {
            0.0
        }
        fn next_boolean(&mut self) -> bool {
            false
        }
        fn next_int(&mut self, _: i32) -> Result<i32, ModMaterialError> {
            Ok(0)
        }
    }

    struct FailEval {
        biome_name: Option<&'static str>,
    }
    impl ModMaterialEvalContext for FailEval {
        fn position(&self) -> sunrise_core::position::BlockPos {
            sunrise_core::position::BlockPos::new(0, 0, 0)
        }
        fn preliminary_surface(&mut self) -> Result<f32, ModMaterialError> {
            Err(boxed(std::io::Error::other("preliminary_surface failed")))
        }
        fn preliminary_surface_at(&mut self, _: i32, _: i32) -> Result<f32, ModMaterialError> {
            Err(boxed(std::io::Error::other(
                "preliminary_surface_at failed",
            )))
        }
        fn biome(&mut self) -> Result<Option<Arc<str>>, ModMaterialError> {
            match self.biome_name {
                Some(name) => Ok(Some(Arc::from(name))),
                None => Err(boxed(std::io::Error::other("biome failed"))),
            }
        }
        fn surface_depth(&mut self) -> i32 {
            0
        }
        fn stone_depth_above(&mut self) -> i32 {
            0
        }
        fn stone_depth_below(&mut self) -> i32 {
            0
        }
        fn water_height(&mut self) -> i32 {
            0
        }
        fn surface_secondary(&mut self) -> f64 {
            0.0
        }
        fn min_surface_level(&mut self) -> Result<i32, ModMaterialError> {
            Err(boxed(std::io::Error::other("min_surface_level failed")))
        }
        fn surface_gradient_x(&mut self) -> i32 {
            0
        }
        fn surface_gradient_z(&mut self) -> i32 {
            0
        }
        fn sea_level(&mut self) -> i32 {
            0
        }
        fn band(&mut self) -> Result<BlockStateId, ModMaterialError> {
            Err(boxed(std::io::Error::other("band failed")))
        }
        fn noise(&mut self, _: usize) -> Result<f64, ModMaterialError> {
            Err(boxed(std::io::Error::other("noise failed")))
        }
        fn density(&mut self, _: usize) -> Result<f32, ModMaterialError> {
            Err(boxed(std::io::Error::other("density failed")))
        }
        fn random(&mut self, _: usize) -> Box<dyn ModMaterialRandom> {
            Box::new(StubRandom)
        }
        fn test_compiled(
            &mut self,
            _: &mut CompiledModCondition,
        ) -> Result<bool, ModMaterialError> {
            Err(boxed(std::io::Error::other("test_compiled failed")))
        }
        fn apply_compiled(
            &mut self,
            _: &mut CompiledModRule,
        ) -> Result<Option<BlockStateId>, ModMaterialError> {
            Err(boxed(std::io::Error::other("apply_compiled failed")))
        }
    }

    #[derive(Debug)]
    struct StateOnDecode;
    impl MaterialConditionType for StateOnDecode {
        fn decode(
            &self,
            context: &dyn MaterialDecodeContext,
            _: &Tag,
        ) -> Result<Arc<dyn MaterialCondition>, MaterialRuleError> {
            let _ = context.state(mod_api::__private::parts_installation::block_key(0))?;
            let _ =
                context.state_with(mod_api::__private::parts_installation::block_key(0), &[])?;
            Err(MaterialRuleError::new(std::io::Error::other(
                "state should have refused",
            )))
        }
    }

    #[derive(Debug)]
    struct RuleInCondition;
    impl MaterialConditionType for RuleInCondition {
        fn decode(
            &self,
            context: &dyn MaterialDecodeContext,
            _: &Tag,
        ) -> Result<Arc<dyn MaterialCondition>, MaterialRuleError> {
            let _ = context.rule(&Tag::End)?;
            Err(MaterialRuleError::new(std::io::Error::other(
                "rule should have refused",
            )))
        }
    }

    #[test]
    fn decode_state_without_worker_resources_returns_err() {
        let adapter = ConditionType {
            inner: Arc::new(StateOnDecode),
        };
        let err = adapter
            .decode(&serde_json::json!({"type": "example:state"}), &StubDecode)
            .unwrap_err();
        let text = err.to_string();
        assert!(
            text.contains("worker resources") || text.contains("prepared worker"),
            "{text}"
        );
    }

    #[test]
    fn condition_type_refuses_nested_rule_at_decode() {
        let adapter = ConditionType {
            inner: Arc::new(RuleInCondition),
        };
        let err = adapter
            .decode(
                &serde_json::json!({"type": "example:rule_condition"}),
                &StubDecode,
            )
            .unwrap_err();
        let text = err.to_string();
        assert!(text.contains("nested material rule"), "{text}");
    }

    #[test]
    fn known_block_refuses_unknown_block() {
        let block = mod_api::__private::parts_installation::block_key(0);
        let err = known_block(&EmptyMetadata, block).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("unknown block"), "{text}");
    }

    #[test]
    fn eval_reads_propagate_inner_errors() {
        let mut fail = FailEval { biome_name: None };
        let mut view = EvalView {
            inner: &mut fail,
            index: None,
        };
        assert!(
            view.preliminary_surface()
                .unwrap_err()
                .to_string()
                .contains("preliminary_surface failed")
        );
        assert!(
            view.preliminary_surface_at(1, 0)
                .unwrap_err()
                .to_string()
                .contains("preliminary_surface_at failed")
        );
        assert!(
            view.biome()
                .unwrap_err()
                .to_string()
                .contains("biome failed")
        );
        assert!(
            view.min_surface_level()
                .unwrap_err()
                .to_string()
                .contains("min_surface_level failed")
        );
        assert!(view.band().unwrap_err().to_string().contains("band failed"));
        assert!(
            view.noise(MaterialNoise::material_noise_handle(0))
                .unwrap_err()
                .to_string()
                .contains("noise failed")
        );
        assert!(
            view.density(MaterialDensity::material_density_handle(0))
                .unwrap_err()
                .to_string()
                .contains("density failed")
        );
        let mut random = view.random(MaterialRandomFactory::material_random_factory_handle(0));
        assert_eq!(random.next_float(), 0.0);
        assert_eq!(random.next_int(1).unwrap(), 0);
        let mut condition = CompiledMaterialCondition::from_payload(Box::new(()));
        assert!(
            view.test_compiled(&mut condition)
                .unwrap_err()
                .to_string()
                .contains("payload")
        );
        let mut rule = CompiledMaterialRule::from_payload(Box::new(()));
        assert!(
            view.apply_compiled(&mut rule)
                .unwrap_err()
                .to_string()
                .contains("payload")
        );

        let mut bad_name = FailEval {
            biome_name: Some("NOT A BIOME"),
        };
        let mut view = EvalView {
            inner: &mut bad_name,
            index: None,
        };
        assert!(view.biome().is_err());
    }
}
