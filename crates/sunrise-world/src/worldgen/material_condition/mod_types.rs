//! Material condition and rule types a mod registers, handed over once at
//! startup and looked up while noise settings decode, after vanilla's kinds.
//! A decoded condition or rule runs on worldgen worker threads, so values are
//! immutable, allocation-light, and a pure function of the evaluation context.
use super::{
    Compiled, Context, MaterialCondition, MaterialConditionRegistry, MaterialRule,
    MaterialSurfaceQueries, rule::CompiledRule,
};
use crate::registry::{BlockStateId, BlockStateJsonCodec};
use crate::worldgen::DecodeError;
use crate::worldgen::anchor::VerticalAnchor;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};
use sunrise_core::position::BlockPos;
use sunrise_core::random::{PositionalRandom, RandomSource};

/// Boxed decode or evaluation failure from a mod material type.
pub type ModMaterialError = Box<dyn std::error::Error + Send + Sync>;

fn boxed(error: impl std::error::Error + Send + Sync + 'static) -> ModMaterialError {
    Box::new(error)
}

/// Nested condition decode against the loader currently resolving definitions.
pub(super) trait NestedConditionDecode {
    fn decode_nested_condition(
        &self,
        json: &str,
        depth: usize,
    ) -> Result<MaterialCondition, DecodeError>;
}

/// Nested rule decode against the library currently resolving definitions.
pub(super) trait NestedRuleDecode {
    fn decode_nested_rule(&self, json: &str, depth: usize) -> Result<MaterialRule, DecodeError>;
}

/// Surface inputs a mod condition or rule reads at one position: the same
/// position, density, biome, noise and surface depth the engine's own kinds
/// read.
pub trait ModMaterialEvalContext {
    /// The surface position being decided.
    fn position(&self) -> BlockPos;
    /// Preliminary surface density of the current column.
    fn preliminary_surface(&mut self) -> Result<f32, ModMaterialError>;
    /// Preliminary surface density of column `(x, z)`.
    fn preliminary_surface_at(&mut self, x: i32, z: i32) -> Result<f32, ModMaterialError>;
    /// Biome name at the current position.
    fn biome(&mut self) -> Result<Option<Arc<str>>, ModMaterialError>;
    /// Vanilla `surface_depth` of the current column.
    fn surface_depth(&mut self) -> i32;
    /// Vanilla `stoneDepthAbove` at the current position.
    fn stone_depth_above(&mut self) -> i32;
    /// Vanilla `stoneDepthBelow` at the current position.
    fn stone_depth_below(&mut self) -> i32;
    /// Vanilla `waterHeight` at the current column, `i32::MIN` when absent.
    fn water_height(&mut self) -> i32;
    /// Vanilla `getSurfaceSecondary` of the current column.
    fn surface_secondary(&mut self) -> f64;
    /// Vanilla `getMinSurfaceLevel` of the current column.
    fn min_surface_level(&mut self) -> Result<i32, ModMaterialError>;
    /// The horizontal surface gradient along X.
    fn surface_gradient_x(&mut self) -> i32;
    /// The horizontal surface gradient along Z.
    fn surface_gradient_z(&mut self) -> i32;
    /// Vanilla `getSeaLevel`.
    fn sea_level(&mut self) -> i32;
    /// Vanilla `getBand`: the terracotta band state at the current position.
    fn band(&mut self) -> Result<BlockStateId, ModMaterialError>;
    /// Sample bound noise `handle` at the current position.
    fn noise(&mut self, handle: usize) -> Result<f64, ModMaterialError>;
    /// Read bound density `handle` at the current position.
    fn density(&mut self, handle: usize) -> Result<f32, ModMaterialError>;
    /// Create a positional random at the current position from bound factory
    /// `factory`. An unknown handle falls back to a deterministic positional
    /// random from the worker root.
    fn random(&mut self, factory: usize) -> Box<dyn ModMaterialRandom>;
    /// Test a compiled condition at the current position.
    fn test_compiled(
        &mut self,
        condition: &mut CompiledModCondition,
    ) -> Result<bool, ModMaterialError>;
    /// Apply a compiled rule at the current position. `None` falls through.
    fn apply_compiled(
        &mut self,
        rule: &mut CompiledModRule,
    ) -> Result<Option<BlockStateId>, ModMaterialError>;
}

/// A positional random source bound to one position, created by
/// [`ModMaterialEvalContext::random`].
pub trait ModMaterialRandom: Send + std::fmt::Debug {
    /// Draw the next `f32` in `[0, 1)`.
    fn next_float(&mut self) -> f32;
    /// Draw the next `f64` in `[0, 1)`.
    fn next_double(&mut self) -> f64;
    /// Draw the next boolean.
    fn next_boolean(&mut self) -> bool;
    /// Draw the next `i32` in `[0, bound)`; `bound` must be positive.
    fn next_int(&mut self, bound: i32) -> Result<i32, ModMaterialError>;
}
struct EngineRandom<R: RandomSource>(R);
impl<R: RandomSource> std::fmt::Debug for EngineRandom<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineRandom").finish_non_exhaustive()
    }
}
impl<R: RandomSource + Send> ModMaterialRandom for EngineRandom<R> {
    fn next_float(&mut self) -> f32 {
        RandomSource::next_float(&mut self.0)
    }
    fn next_double(&mut self) -> f64 {
        RandomSource::next_double(&mut self.0)
    }
    fn next_boolean(&mut self) -> bool {
        RandomSource::next_boolean(&mut self.0)
    }
    fn next_int(&mut self, bound: i32) -> Result<i32, ModMaterialError> {
        self.0.next_int_bound(bound).map_err(boxed)
    }
}

/// A compiled condition bound to one worker, vanilla's or a mod's.
pub struct CompiledModCondition {
    payload: Box<dyn std::any::Any + Send>,
}
impl CompiledModCondition {
    pub(crate) fn new(payload: Box<dyn std::any::Any + Send>) -> Self {
        Self { payload }
    }
    fn payload_mut(&mut self) -> &mut (dyn std::any::Any + Send) {
        &mut *self.payload
    }
}
impl std::fmt::Debug for CompiledModCondition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledModCondition")
            .finish_non_exhaustive()
    }
}

/// A compiled rule bound to one worker, vanilla's or a mod's.
pub struct CompiledModRule {
    payload: Box<dyn std::any::Any + Send>,
}
impl CompiledModRule {
    pub(crate) fn new(payload: Box<dyn std::any::Any + Send>) -> Self {
        Self { payload }
    }
    fn payload_mut(&mut self) -> &mut (dyn std::any::Any + Send) {
        &mut *self.payload
    }
}
impl std::fmt::Debug for CompiledModRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledModRule").finish_non_exhaustive()
    }
}

/// Compile-time lookups a mod type uses once per worker.
pub trait ModMaterialCompileContext {
    /// Bind noise `name` for this worker.
    fn noise(&mut self, name: &str, is_3d: bool) -> Result<usize, ModMaterialError>;
    /// Bind the random factory named `name`.
    fn random_factory(&mut self, name: &str) -> Result<usize, ModMaterialError>;
    /// The densities bound for this chunk when compile runs.
    fn densities_in_chunk(&mut self) -> Result<Vec<usize>, ModMaterialError>;
    /// Compile a nested condition for this worker.
    fn condition(
        &mut self,
        condition: &Arc<MaterialCondition>,
    ) -> Result<CompiledModCondition, ModMaterialError>;
    /// Compile a nested rule for this worker.
    fn rule(&mut self, rule: &Arc<MaterialRule>) -> Result<CompiledModRule, ModMaterialError>;
    /// The world's sea level.
    fn sea_level(&self) -> i32;
    /// Resolve a vertical anchor to a Y coordinate once at compile.
    fn resolve_anchor_y(&self, anchor: crate::worldgen::anchor::VerticalAnchor) -> i32;
    /// The possible biomes at the compile position, if the level knows them.
    fn possible_biomes(&mut self) -> Result<Option<BTreeSet<String>>, ModMaterialError>;
}

/// Decode-time lookups a mod type uses while noise settings load.
pub trait ModMaterialDecode {
    /// Decode a block state JSON value, refusing an unknown block id.
    fn decode_block_state(&self, json: &str) -> Result<BlockStateId, ModMaterialError>;
    /// Decode a nested material condition of any type, vanilla's or a mod's.
    fn condition(&self, json: &str) -> Result<MaterialCondition, ModMaterialError>;
    /// Decode a nested material rule of any type, vanilla's or a mod's.
    fn rule(&self, json: &str) -> Result<MaterialRule, ModMaterialError>;
    /// The block registry this decode reads, when one is bound.
    fn registry(&self) -> Option<&crate::registry::BlockRegistry> {
        None
    }
}

/// A material condition type's engine side.
pub trait ModMaterialConditionType: Send + Sync {
    /// Decode one condition from its JSON entry (`type` included).
    fn decode(
        &self,
        config: &serde_json::Value,
        context: &dyn ModMaterialDecode,
    ) -> Result<Arc<dyn ModMaterialCondition>, ModMaterialError>;
}

/// A decoded material condition of a mod's type. The engine compiles it once
/// per worker through [`ModMaterialCompileContext`], which binds noises,
/// random factories, densities, nested conditions and anchor heights there.
pub trait ModMaterialCondition: std::any::Any + Send + Sync + std::fmt::Debug {
    /// Compile this condition for one worker.
    fn compile(
        &self,
        context: &mut dyn ModMaterialCompileContext,
    ) -> Result<Box<dyn ModMaterialConditionEvaluator>, ModMaterialError>;
}

/// A compiled material condition evaluator bound to one worker.
pub trait ModMaterialConditionEvaluator: Send + std::fmt::Debug {
    /// Answer whether the condition holds at the context's position.
    fn test(&mut self, context: &mut dyn ModMaterialEvalContext) -> Result<bool, ModMaterialError>;
}

/// A material rule type's engine side.
pub trait ModMaterialRuleType: Send + Sync {
    /// Decode one rule from its JSON entry (`type` included).
    fn decode(
        &self,
        config: &serde_json::Value,
        context: &dyn ModMaterialDecode,
    ) -> Result<Arc<dyn ModMaterialRule>, ModMaterialError>;
}

/// A decoded material rule of a mod's type. `None` falls through to the next
/// rule in the sequence.
pub trait ModMaterialRule: std::any::Any + Send + Sync + std::fmt::Debug {
    /// Compile this rule for one worker.
    fn compile(
        &self,
        context: &mut dyn ModMaterialCompileContext,
    ) -> Result<Box<dyn ModMaterialRuleEvaluator>, ModMaterialError>;
}

/// A compiled material rule evaluator bound to one worker.
pub trait ModMaterialRuleEvaluator: Send + std::fmt::Debug {
    /// Answer a block state, or `None` to fall through.
    fn apply(
        &mut self,
        context: &mut dyn ModMaterialEvalContext,
    ) -> Result<Option<BlockStateId>, ModMaterialError>;
}

/// Installed condition types, `modid:slope_condition` → type.
pub type ModMaterialConditionTypes = BTreeMap<String, Arc<dyn ModMaterialConditionType>>;
/// Installed rule types, `modid:ash_crust` → type.
pub type ModMaterialRuleTypes = BTreeMap<String, Arc<dyn ModMaterialRuleType>>;

static MOD_CONDITION_TYPES: OnceLock<ModMaterialConditionTypes> = OnceLock::new();
static MOD_RULE_TYPES: OnceLock<ModMaterialRuleTypes> = OnceLock::new();

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_CONDITION_TYPES: std::cell::RefCell<Option<ModMaterialConditionTypes>> =
        const { std::cell::RefCell::new(None) };
    static TEST_RULE_TYPES: std::cell::RefCell<Option<ModMaterialRuleTypes>> =
        const { std::cell::RefCell::new(None) };
}

/// Install the process-wide condition table once.
pub fn install_mod_material_condition_types(
    types: ModMaterialConditionTypes,
) -> Result<(), ModMaterialConditionTypes> {
    MOD_CONDITION_TYPES.set(types)
}

/// Install the process-wide rule table once.
pub fn install_mod_material_rule_types(
    types: ModMaterialRuleTypes,
) -> Result<(), ModMaterialRuleTypes> {
    MOD_RULE_TYPES.set(types)
}

/// The installed condition type `id`.
pub fn mod_material_condition_type(id: &str) -> Option<Arc<dyn ModMaterialConditionType>> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(found) =
        TEST_CONDITION_TYPES.with(|cell| cell.borrow().as_ref().map(|types| types.get(id).cloned()))
    {
        return found;
    }
    MOD_CONDITION_TYPES.get()?.get(id).cloned()
}

/// The installed rule type `id`.
pub fn mod_material_rule_type(id: &str) -> Option<Arc<dyn ModMaterialRuleType>> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(found) =
        TEST_RULE_TYPES.with(|cell| cell.borrow().as_ref().map(|types| types.get(id).cloned()))
    {
        return found;
    }
    MOD_RULE_TYPES.get()?.get(id).cloned()
}

/// Runs `with` over a test's own material types.
#[cfg(any(test, feature = "test-support"))]
pub fn with_test_material_types<T>(
    conditions: &ModMaterialConditionTypes,
    rules: &ModMaterialRuleTypes,
    with: impl FnOnce() -> T,
) -> T {
    struct Guard {
        conditions: Option<ModMaterialConditionTypes>,
        rules: Option<ModMaterialRuleTypes>,
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            TEST_CONDITION_TYPES.with(|cell| *cell.borrow_mut() = self.conditions.take());
            TEST_RULE_TYPES.with(|cell| *cell.borrow_mut() = self.rules.take());
        }
    }
    let prev_conditions =
        TEST_CONDITION_TYPES.with(|cell| cell.borrow_mut().replace(conditions.clone()));
    let prev_rules = TEST_RULE_TYPES.with(|cell| cell.borrow_mut().replace(rules.clone()));
    let _guard = Guard {
        conditions: prev_conditions,
        rules: prev_rules,
    };
    with()
}

/// Decode context over a block codec and the condition or rule loader.
pub struct MaterialDecodeScope<'a> {
    blocks: Option<&'a BlockStateJsonCodec<'a>>,
    conditions: Option<&'a dyn NestedConditionDecode>,
    registry: Option<&'a MaterialConditionRegistry>,
    rules: Option<&'a dyn NestedRuleDecode>,
    depth: usize,
    from_condition: bool,
}
impl<'a> MaterialDecodeScope<'a> {
    /// Scope with optional block lookup, nested condition decode and nested rule decode.
    pub(super) fn new(
        blocks: Option<&'a BlockStateJsonCodec<'a>>,
        conditions: Option<&'a dyn NestedConditionDecode>,
        rules: Option<&'a dyn NestedRuleDecode>,
    ) -> Self {
        Self {
            blocks,
            conditions,
            registry: None,
            rules,
            depth: 0,
            from_condition: false,
        }
    }
    /// Bind the accepted condition registry used while rules load.
    pub(super) fn with_registry(mut self, registry: &'a MaterialConditionRegistry) -> Self {
        self.registry = Some(registry);
        self
    }
    /// Scope used when no library is loading a nested rule.
    pub(super) fn standalone(
        blocks: Option<&'a BlockStateJsonCodec<'a>>,
        conditions: Option<&'a dyn NestedConditionDecode>,
        registry: Option<&'a MaterialConditionRegistry>,
    ) -> Self {
        Self {
            blocks,
            conditions,
            registry,
            rules: None,
            depth: 0,
            from_condition: false,
        }
    }
    /// The nested decode depth this scope's standalone rule decode starts at.
    pub(super) fn with_depth(mut self, depth: usize) -> Self {
        self.depth = depth;
        self
    }
    /// A condition type's scope: nested rule decode refuses at load.
    pub(super) fn mark_from_condition(mut self) -> Self {
        self.from_condition = true;
        self
    }
}
impl ModMaterialDecode for MaterialDecodeScope<'_> {
    fn decode_block_state(&self, json: &str) -> Result<BlockStateId, ModMaterialError> {
        let Some(blocks) = self.blocks else {
            return Err(boxed(std::io::Error::other(
                "material block lookup is unavailable",
            )));
        };
        blocks.decode(json, false).map_err(boxed)
    }
    fn condition(&self, json: &str) -> Result<MaterialCondition, ModMaterialError> {
        if let Some(conditions) = self.conditions {
            return conditions
                .decode_nested_condition(json, self.depth)
                .map_err(boxed);
        }
        match self.registry {
            Some(registry) => registry
                .decode_at_depth_nested(json, self.depth)
                .map_err(boxed),
            None => MaterialCondition::from_json_at_depth_nested(json, self.depth).map_err(boxed),
        }
    }
    fn rule(&self, json: &str) -> Result<MaterialRule, ModMaterialError> {
        if self.from_condition {
            return Err(boxed(std::io::Error::other(
                "a nested material rule cannot be decoded inside a material condition type",
            )));
        }
        if let Some(rules) = self.rules {
            return rules.decode_nested_rule(json, self.depth).map_err(boxed);
        }
        super::library::decode_rule_without_library(
            json,
            self.blocks,
            self.conditions,
            self.registry,
            self.depth,
        )
        .map_err(boxed)
    }
    fn registry(&self) -> Option<&crate::registry::BlockRegistry> {
        self.blocks.map(BlockStateJsonCodec::registry)
    }
}

fn canonical_config(kind: &str, config: &serde_json::Value) -> Arc<serde_json::Value> {
    let mut value = config.clone();
    if let Some(object) = value.as_object_mut() {
        object.insert("type".into(), serde_json::Value::String(kind.to_owned()));
    }
    Arc::new(value)
}

/// Decode a mod condition type named `kind`.
pub fn decode_mod_condition(
    kind: &str,
    config: &serde_json::Value,
    context: &dyn ModMaterialDecode,
) -> Result<MaterialCondition, DecodeError> {
    let Some(ty) = mod_material_condition_type(kind) else {
        return Err(DecodeError::Registry(format!(
            "unknown material condition type {kind}"
        )));
    };
    ty.decode(config, context)
        .map(|inner| MaterialCondition::Mod {
            id: kind.into(),
            inner,
            config: canonical_config(kind, config),
        })
        .map_err(|source| DecodeError::Mod {
            id: kind.to_owned(),
            source,
        })
}

/// Decode a mod rule type named `kind`.
pub fn decode_mod_rule(
    kind: &str,
    config: &serde_json::Value,
    context: &dyn ModMaterialDecode,
) -> Result<MaterialRule, DecodeError> {
    let Some(ty) = mod_material_rule_type(kind) else {
        return Err(DecodeError::Registry(format!(
            "unknown material rule type {kind}"
        )));
    };
    ty.decode(config, context)
        .map(|inner| MaterialRule::Mod {
            id: kind.into(),
            inner,
        })
        .map_err(|source| DecodeError::Mod {
            id: kind.to_owned(),
            source,
        })
}

/// Compile-time view over a worker's context: binds noises, factories,
/// densities and nested handles for one mod type's compile.
pub(super) struct CompileView<'a, R: RandomSource, S> {
    context: &'a mut Context<R, S>,
    root: &'a R::Positional,
    depth: usize,
}
impl<'a, R: RandomSource, S> CompileView<'a, R, S> {
    pub(super) fn new(
        context: &'a mut Context<R, S>,
        root: &'a R::Positional,
        depth: usize,
    ) -> Self {
        Self {
            context,
            root,
            depth,
        }
    }
}
impl<R, S> ModMaterialCompileContext for CompileView<'_, R, S>
where
    R: RandomSource + Send + 'static,
    R::Positional: 'static + Send,
    S: MaterialSurfaceQueries,
{
    fn noise(&mut self, name: &str, is_3d: bool) -> Result<usize, ModMaterialError> {
        self.context.bind_noise(name, is_3d).map_err(boxed)
    }
    fn random_factory(&mut self, name: &str) -> Result<usize, ModMaterialError> {
        self.context
            .bind_random_factory(name, self.root)
            .map_err(boxed)
    }
    fn densities_in_chunk(&mut self) -> Result<Vec<usize>, ModMaterialError> {
        Ok((0..self.context.surface.bound_densities()).collect())
    }
    fn condition(
        &mut self,
        condition: &Arc<MaterialCondition>,
    ) -> Result<CompiledModCondition, ModMaterialError> {
        let compiled =
            Compiled::compile((**condition).clone(), self.root, self.context, self.depth)
                .map_err(boxed)?;
        Ok(CompiledModCondition::new(Box::new(compiled)))
    }
    fn rule(&mut self, rule: &Arc<MaterialRule>) -> Result<CompiledModRule, ModMaterialError> {
        let mut nodes = 0usize;
        let compiled = CompiledRule::compile(
            (**rule).clone(),
            self.root,
            self.context,
            self.depth,
            &mut nodes,
        )
        .map_err(boxed)?;
        Ok(CompiledModRule::new(Box::new(compiled)))
    }
    fn sea_level(&self) -> i32 {
        self.context.generation.sea_level
    }
    fn resolve_anchor_y(&self, anchor: VerticalAnchor) -> i32 {
        anchor.resolve(self.context.generation)
    }
    fn possible_biomes(&mut self) -> Result<Option<BTreeSet<String>>, ModMaterialError> {
        Ok(self.context.possible_biomes.clone())
    }
}

pub(super) struct EvalView<'a, R: RandomSource, S> {
    context: &'a mut Context<R, S>,
    root: &'a R::Positional,
}
impl<'a, R: RandomSource, S> EvalView<'a, R, S> {
    pub(super) fn new(context: &'a mut Context<R, S>, root: &'a R::Positional) -> Self {
        Self { context, root }
    }
}

impl<R, S> ModMaterialEvalContext for EvalView<'_, R, S>
where
    R: RandomSource + Send + 'static,
    R::Positional: 'static + Send,
    S: MaterialSurfaceQueries,
{
    fn position(&self) -> BlockPos {
        self.context.position
    }
    fn preliminary_surface(&mut self) -> Result<f32, ModMaterialError> {
        let position = self.context.position;
        self.context
            .surface
            .preliminary_surface(BlockPos::new(position.x, 0, position.z))
            .map_err(boxed)
    }
    fn preliminary_surface_at(&mut self, x: i32, z: i32) -> Result<f32, ModMaterialError> {
        self.context
            .surface
            .preliminary_surface(BlockPos::new(x, 0, z))
            .map_err(boxed)
    }
    fn biome(&mut self) -> Result<Option<Arc<str>>, ModMaterialError> {
        self.context.biome().map_err(boxed)
    }
    fn surface_depth(&mut self) -> i32 {
        self.context.depth
    }
    fn stone_depth_above(&mut self) -> i32 {
        self.context.stone_above
    }
    fn stone_depth_below(&mut self) -> i32 {
        self.context.stone_below
    }
    fn water_height(&mut self) -> i32 {
        self.context.water_height
    }
    fn surface_secondary(&mut self) -> f64 {
        self.context.secondary()
    }
    fn min_surface_level(&mut self) -> Result<i32, ModMaterialError> {
        self.context.minimum_surface_level().map_err(boxed)
    }
    fn surface_gradient_x(&mut self) -> i32 {
        self.context.gradient[0]
    }
    fn surface_gradient_z(&mut self) -> i32 {
        self.context.gradient[1]
    }
    fn sea_level(&mut self) -> i32 {
        self.context.generation.sea_level
    }
    fn band(&mut self) -> Result<BlockStateId, ModMaterialError> {
        let position = self.context.position;
        self.context.surface.band(position).map_err(boxed)
    }
    fn noise(&mut self, handle: usize) -> Result<f64, ModMaterialError> {
        if handle >= self.context.noises.len() {
            return Err(boxed(std::io::Error::other(
                "material noise handle out of range",
            )));
        }
        Ok(self.context.noise(handle))
    }
    fn density(&mut self, handle: usize) -> Result<f32, ModMaterialError> {
        let bound = self.context.surface.bound_densities();
        if bound > 0 && handle >= bound {
            return Err(boxed(std::io::Error::other(
                "material density handle out of range",
            )));
        }
        let position = self.context.position;
        self.context
            .surface
            .density(handle, position)
            .map_err(boxed)
    }
    fn random(&mut self, factory: usize) -> Box<dyn ModMaterialRandom> {
        let root = self.root;
        let context = &mut *self.context;
        let position = context.position;
        let random = match context.factories.get(factory) {
            Some(factory) => factory.at(position),
            None => root
                .from_hash_of("minecraft:invalid_material_random_factory")
                .fork_positional()
                .at(position),
        };
        Box::new(EngineRandom(random))
    }
    fn test_compiled(
        &mut self,
        condition: &mut CompiledModCondition,
    ) -> Result<bool, ModMaterialError> {
        let Some(compiled) = condition.payload_mut().downcast_mut::<Compiled<R>>() else {
            return Err(boxed(std::io::Error::other(
                "compiled material condition context mismatch",
            )));
        };
        let root = self.root;
        let context = &mut *self.context;
        context
            .with_nested(|context| compiled.test(context, root))
            .map_err(boxed)
    }
    fn apply_compiled(
        &mut self,
        rule: &mut CompiledModRule,
    ) -> Result<Option<BlockStateId>, ModMaterialError> {
        let position = self.context.position;
        let Some(compiled) = rule.payload_mut().downcast_mut::<CompiledRule<R>>() else {
            return Err(boxed(std::io::Error::other(
                "compiled material rule context mismatch",
            )));
        };
        let root = self.root;
        let context = &mut *self.context;
        context
            .with_nested(|context| compiled.apply(position, context, root))
            .map_err(boxed)
    }
}

/// Compile a mod condition for the worker context.
pub(super) fn compile_mod_condition<R, S>(
    inner: &dyn ModMaterialCondition,
    root: &R::Positional,
    context: &mut Context<R, S>,
    depth: usize,
) -> Result<Box<dyn ModMaterialConditionEvaluator>, ModMaterialError>
where
    R: RandomSource + Send + 'static,
    R::Positional: 'static + Send,
    S: MaterialSurfaceQueries,
{
    let mut view = CompileView::new(context, root, depth);
    inner.compile(&mut view)
}

/// Evaluate a compiled mod condition against the worker context.
pub(super) fn test_mod_condition<R: RandomSource + Send + 'static, S: MaterialSurfaceQueries>(
    evaluator: &mut dyn ModMaterialConditionEvaluator,
    context: &mut Context<R, S>,
    root: &R::Positional,
) -> Result<bool, super::MaterialRuleError>
where
    R::Positional: 'static + Send,
{
    let mut eval = |context: &mut Context<R, S>| {
        let mut view = EvalView::new(context, root);
        evaluator
            .test(&mut view)
            .map_err(|cause| super::MaterialRuleError::Mod(Arc::from(cause)))
    };
    // Nested compiled handles already counted this crossing.
    if context.nested_depth == 0 {
        context.with_nested(eval)
    } else {
        eval(context)
    }
}

/// Compile a mod rule for the worker context.
pub(super) fn compile_mod_rule<R, S>(
    inner: &dyn ModMaterialRule,
    root: &R::Positional,
    context: &mut Context<R, S>,
    depth: usize,
) -> Result<Box<dyn ModMaterialRuleEvaluator>, ModMaterialError>
where
    R: RandomSource + Send + 'static,
    R::Positional: 'static + Send,
    S: MaterialSurfaceQueries,
{
    let mut view = CompileView::new(context, root, depth);
    inner.compile(&mut view)
}

/// Evaluate a compiled mod rule against the worker context.
pub(super) fn apply_mod_rule<R: RandomSource + Send + 'static, S: MaterialSurfaceQueries>(
    evaluator: &mut dyn ModMaterialRuleEvaluator,
    context: &mut Context<R, S>,
    root: &R::Positional,
) -> Result<Option<BlockStateId>, super::MaterialRuleError>
where
    R::Positional: 'static + Send,
{
    let mut eval = |context: &mut Context<R, S>| {
        let mut view = EvalView::new(context, root);
        evaluator
            .apply(&mut view)
            .map_err(|cause| super::MaterialRuleError::Mod(Arc::from(cause)))
    };
    // Nested compiled handles already counted this crossing.
    if context.nested_depth == 0 {
        context.with_nested(eval)
    } else {
        eval(context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DATA_VERSION;
    use crate::registry::BlockRegistry;
    use crate::worldgen::anchor::WorldGenerationContext;
    use crate::worldgen::density::DensityRegistry;
    use crate::worldgen::material_condition::{
        MaterialConditionRegistry, MaterialConditions, MaterialRuleLibrary, MaterialSurfaceQueries,
    };
    use std::collections::{BTreeMap, BTreeSet};
    use std::error::Error;
    use sunrise_core::nbt::Tag;
    use sunrise_core::random::{LegacyRandom, RandomSource};

    struct Surface {
        depth: i32,
        densities: usize,
    }
    impl MaterialSurfaceQueries for Surface {
        fn preliminary_surface(
            &mut self,
            p: BlockPos,
        ) -> Result<f32, crate::worldgen::material_condition::MaterialRuleError> {
            Ok(p.x as f32)
        }
        fn biome(
            &mut self,
            _: BlockPos,
        ) -> Result<Option<Arc<str>>, crate::worldgen::material_condition::MaterialRuleError>
        {
            Ok(Some(Arc::from("minecraft:plains")))
        }
        fn bind_noise(
            &mut self,
            _: &str,
        ) -> Result<Arc<dyn sunrise_core::noise::Noise>, DecodeError> {
            Ok(Arc::new(HighNoise))
        }
        fn bind_density(
            &mut self,
            _: Arc<dyn sunrise_core::density::DensitySampler>,
            _: bool,
        ) -> Result<usize, DecodeError> {
            let index = self.densities;
            self.densities += 1;
            Ok(index)
        }
        fn density(
            &mut self,
            index: usize,
            _: BlockPos,
        ) -> Result<f32, crate::worldgen::material_condition::MaterialRuleError> {
            Ok(if index == 2 { -1.0 } else { 1.0 })
        }
        fn surface_depth(&mut self, _: i32, _: i32) -> i32 {
            self.depth
        }
        fn surface_secondary(&mut self, _: i32, _: i32) -> f64 {
            0.0
        }
    }
    #[derive(Debug)]
    struct HighNoise;
    impl sunrise_core::noise::Noise for HighNoise {
        fn range(&self) -> Result<[f32; 2], sunrise_core::noise::NanRange> {
            Ok([1.0, 1.0])
        }
        fn get2(&self, _: f64, _: f64) -> f32 {
            1.0
        }
        fn get3(&self, _: f64, _: f64, _: f64) -> f32 {
            1.0
        }
    }

    /// Slope is gentle when neighbouring preliminary-surface samples differ by
    /// at most `max_step`.
    #[derive(Debug)]
    struct Slope {
        max_step: f32,
    }
    #[derive(Debug)]
    struct SlopeEvaluator {
        max_step: f32,
    }
    impl ModMaterialCondition for Slope {
        fn compile(
            &self,
            _: &mut dyn ModMaterialCompileContext,
        ) -> Result<Box<dyn ModMaterialConditionEvaluator>, ModMaterialError> {
            Ok(Box::new(SlopeEvaluator {
                max_step: self.max_step,
            }))
        }
    }
    impl ModMaterialConditionEvaluator for SlopeEvaluator {
        fn test(
            &mut self,
            context: &mut dyn ModMaterialEvalContext,
        ) -> Result<bool, ModMaterialError> {
            let p = context.position();
            let here = context.preliminary_surface()?;
            let east = context.preliminary_surface_at(p.x + 1, p.z)?;
            Ok((east - here).abs() <= self.max_step)
        }
    }
    struct SlopeType;
    impl ModMaterialConditionType for SlopeType {
        fn decode(
            &self,
            config: &serde_json::Value,
            _: &dyn ModMaterialDecode,
        ) -> Result<Arc<dyn ModMaterialCondition>, ModMaterialError> {
            let max_step = config
                .get("max_step")
                .and_then(|v| v.as_f64())
                .unwrap_or(2.0) as f32;
            Ok(Arc::new(Slope { max_step }))
        }
    }

    /// Ash when the named noise is high and the slope condition holds;
    /// otherwise fall through.
    #[derive(Debug)]
    struct Ash {
        block: BlockStateId,
        noise: String,
        threshold: f64,
        slope: Arc<dyn ModMaterialCondition>,
    }
    #[derive(Debug)]
    struct AshEvaluator {
        block: BlockStateId,
        noise: usize,
        threshold: f64,
        slope: Box<dyn ModMaterialConditionEvaluator>,
    }
    impl ModMaterialRule for Ash {
        fn compile(
            &self,
            context: &mut dyn ModMaterialCompileContext,
        ) -> Result<Box<dyn ModMaterialRuleEvaluator>, ModMaterialError> {
            let noise = context.noise(&self.noise, false)?;
            let slope = self.slope.compile(context)?;
            Ok(Box::new(AshEvaluator {
                block: self.block,
                noise,
                threshold: self.threshold,
                slope,
            }))
        }
    }
    impl ModMaterialRuleEvaluator for AshEvaluator {
        fn apply(
            &mut self,
            context: &mut dyn ModMaterialEvalContext,
        ) -> Result<Option<BlockStateId>, ModMaterialError> {
            if context.noise(self.noise)? < self.threshold {
                return Ok(None);
            }
            if !self.slope.test(context)? {
                return Ok(None);
            }
            Ok(Some(self.block))
        }
    }
    struct AshType;
    impl ModMaterialRuleType for AshType {
        fn decode(
            &self,
            config: &serde_json::Value,
            context: &dyn ModMaterialDecode,
        ) -> Result<Arc<dyn ModMaterialRule>, ModMaterialError> {
            let block = context.decode_block_state(
                &config
                    .get("result_state")
                    .ok_or_else(|| boxed(std::io::Error::other("missing result_state")))?
                    .to_string(),
            )?;
            let noise = config
                .get("noise")
                .and_then(|v| v.as_str())
                .unwrap_or("minecraft:surface")
                .to_owned();
            let threshold = config
                .get("threshold")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let max_step = config
                .get("max_step")
                .and_then(|v| v.as_f64())
                .unwrap_or(2.0) as f32;
            Ok(Arc::new(Ash {
                block,
                noise,
                threshold,
                slope: Arc::new(Slope { max_step }),
            }))
        }
    }

    fn blocks() -> BlockStateJsonCodec<'static> {
        let registry = BlockRegistry::from_nbt(&Tag::compound([
            ("DataVersion", Tag::Int(DATA_VERSION)),
            (
                "states",
                Tag::List(vec![
                    Tag::compound([("id", Tag::String("minecraft:stone".into()))]),
                    Tag::compound([("id", Tag::String("minecraft:dirt".into()))]),
                ]),
            ),
            (
                "defaults",
                Tag::compound([
                    ("minecraft:stone", Tag::Int(0)),
                    ("minecraft:dirt", Tag::Int(1)),
                ]),
            ),
        ]))
        .unwrap();
        BlockStateJsonCodec::new(Box::leak(Box::new(registry)), BTreeSet::new()).unwrap()
    }

    fn install() -> (ModMaterialConditionTypes, ModMaterialRuleTypes) {
        let mut conditions = ModMaterialConditionTypes::new();
        conditions.insert("example:slope_condition".into(), Arc::new(SlopeType));
        let mut rules = ModMaterialRuleTypes::new();
        rules.insert("example:ash_crust".into(), Arc::new(AshType));
        (conditions, rules)
    }

    #[test]
    fn slope_condition_and_ash_rule_decode_evaluate_and_fall_through() {
        let blocks = blocks();
        let (conditions, rules) = install();
        with_test_material_types(&conditions, &rules, || {
            let condition = MaterialConditionRegistry::default()
                .decode(r#"{"type":"example:slope_condition","max_step":2}"#)
                .unwrap();
            let unknown = MaterialConditionRegistry::default()
                .decode(r#"{"type":"example:missing_condition"}"#)
                .unwrap_err();
            assert!(
                unknown.to_string().contains("example:missing_condition"),
                "{unknown}"
            );

            let definitions = BTreeMap::from([(
                "example:surface".to_owned(),
                r#"{"type":"sequence","sequence":[{"type":"example:ash_crust","result_state":"minecraft:dirt","noise":"minecraft:surface","threshold":0.5},{"type":"block","result_state":"minecraft:stone"}]}"#
                    .to_owned(),
            )]);
            let mut library = MaterialRuleLibrary::from_json(
                &definitions,
                &MaterialConditionRegistry::default(),
                &blocks,
                DensityRegistry::from_json(&BTreeMap::new(), &BTreeMap::new()).unwrap(),
                0,
                false,
            )
            .unwrap();
            let missing_block = BTreeMap::from([(
                "example:bad".to_owned(),
                r#"{"type":"example:ash_crust","result_state":"example:ash"}"#.to_owned(),
            )]);
            let refused = MaterialRuleLibrary::from_json(
                &missing_block,
                &MaterialConditionRegistry::default(),
                &blocks,
                DensityRegistry::from_json(&BTreeMap::new(), &BTreeMap::new()).unwrap(),
                0,
                false,
            )
            .unwrap_err();
            assert!(
                refused.to_string().contains("unknown block")
                    || refused.to_string().contains("example:ash"),
                "{refused}"
            );

            let mut random = LegacyRandom::new(0);
            let mut worker = MaterialConditions::<LegacyRandom, _>::new(
                WorldGenerationContext::new(-64, 384, 63),
                random.fork_positional(),
                Surface {
                    depth: 3,
                    densities: 0,
                },
            );
            let condition_index = worker.add(condition).unwrap();
            worker.update_xz(0, 0, 0, 0);
            worker.update_y(0, 0, 0, 64);
            let first = worker.test(condition_index).unwrap();
            let second = worker.test(condition_index).unwrap();
            assert_eq!(first, second);
            // preliminary_surface is x, so x=0 vs x=1 differs by 1: gentle.
            assert!(first);
            worker.update_xz(0, 0, 0, 0);
            // Force a steep neighbour by using a type with max_step 0.
            let steep = MaterialConditionRegistry::default()
                .decode(r#"{"type":"example:slope_condition","max_step":0}"#)
                .unwrap();
            let steep_index = worker.add(steep).unwrap();
            worker.update_xz(0, 0, 0, 0);
            worker.update_y(0, 0, 0, 64);
            assert!(!worker.test(steep_index).unwrap());

            let rule = library.rule("example:surface").unwrap();
            let rule_index = worker.add_rule(rule).unwrap();
            worker.update_xz(0, 0, 0, 0);
            worker.update_y(0, 0, 0, 64);
            let placed = worker
                .try_apply(rule_index, BlockPos::new(0, 64, 0))
                .unwrap();
            assert_eq!(placed, Some(BlockStateId(1)));
            let again = worker
                .try_apply(rule_index, BlockPos::new(0, 64, 0))
                .unwrap();
            assert_eq!(placed, again);

            let fall = BTreeMap::from([(
                "example:surface".to_owned(),
                r#"{"type":"sequence","sequence":[{"type":"example:ash_crust","result_state":"minecraft:dirt","noise":"minecraft:surface","threshold":0.5,"max_step":0},{"type":"block","result_state":"minecraft:stone"}]}"#
                    .to_owned(),
            )]);
            let mut fall_library = MaterialRuleLibrary::from_json(
                &fall,
                &MaterialConditionRegistry::default(),
                &blocks,
                DensityRegistry::from_json(&BTreeMap::new(), &BTreeMap::new()).unwrap(),
                0,
                false,
            )
            .unwrap();
            let fall_index = worker
                .add_rule(fall_library.rule("example:surface").unwrap())
                .unwrap();
            worker.update_xz(0, 0, 0, 0);
            worker.update_y(0, 0, 0, 64);
            assert_eq!(
                worker
                    .try_apply(fall_index, BlockPos::new(0, 64, 0))
                    .unwrap(),
                Some(BlockStateId(0))
            );
        });
    }

    #[test]
    fn missing_mod_type_refuses_naming_the_type() {
        let err = MaterialConditionRegistry::default()
            .decode(r#"{"type":"gone:slope_condition"}"#)
            .unwrap_err();
        assert!(err.to_string().contains("gone:slope_condition"), "{err}");
        let blocks = blocks();
        let definitions = BTreeMap::from([(
            "gone:surface".to_owned(),
            r#"{"type":"gone:ash_crust","result_state":"minecraft:stone"}"#.to_owned(),
        )]);
        let err = MaterialRuleLibrary::from_json(
            &definitions,
            &MaterialConditionRegistry::default(),
            &blocks,
            DensityRegistry::from_json(&BTreeMap::new(), &BTreeMap::new()).unwrap(),
            0,
            false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("gone:ash_crust"), "{err}");
    }

    #[derive(Debug)]
    struct Nested {
        vanilla: Arc<MaterialCondition>,
        nested_mod: Arc<MaterialCondition>,
    }
    #[derive(Debug)]
    struct NestedEvaluator {
        vanilla: CompiledModCondition,
        nested_mod: CompiledModCondition,
    }
    impl ModMaterialCondition for Nested {
        fn compile(
            &self,
            context: &mut dyn ModMaterialCompileContext,
        ) -> Result<Box<dyn ModMaterialConditionEvaluator>, ModMaterialError> {
            let vanilla = context.condition(&self.vanilla)?;
            let nested_mod = context.condition(&self.nested_mod)?;
            Ok(Box::new(NestedEvaluator {
                vanilla,
                nested_mod,
            }))
        }
    }
    impl ModMaterialConditionEvaluator for NestedEvaluator {
        fn test(
            &mut self,
            context: &mut dyn ModMaterialEvalContext,
        ) -> Result<bool, ModMaterialError> {
            Ok(context.test_compiled(&mut self.vanilla)?
                && context.test_compiled(&mut self.nested_mod)?)
        }
    }
    struct NestedType;
    impl ModMaterialConditionType for NestedType {
        fn decode(
            &self,
            config: &serde_json::Value,
            context: &dyn ModMaterialDecode,
        ) -> Result<Arc<dyn ModMaterialCondition>, ModMaterialError> {
            let vanilla = context.condition(
                &config
                    .get("vanilla")
                    .ok_or_else(|| boxed(std::io::Error::other("missing vanilla")))?
                    .to_string(),
            )?;
            let nested_mod = context.condition(
                &config
                    .get("nested")
                    .ok_or_else(|| boxed(std::io::Error::other("missing nested")))?
                    .to_string(),
            )?;
            Ok(Arc::new(Nested {
                vanilla: Arc::new(vanilla),
                nested_mod: Arc::new(nested_mod),
            }))
        }
    }

    #[derive(Debug)]
    struct HoleWrap {
        inner: Arc<MaterialCondition>,
    }
    #[derive(Debug)]
    struct HoleWrapEvaluator {
        inner: CompiledModCondition,
    }
    impl ModMaterialCondition for HoleWrap {
        fn compile(
            &self,
            context: &mut dyn ModMaterialCompileContext,
        ) -> Result<Box<dyn ModMaterialConditionEvaluator>, ModMaterialError> {
            let inner = context.condition(&self.inner)?;
            Ok(Box::new(HoleWrapEvaluator { inner }))
        }
    }
    impl ModMaterialConditionEvaluator for HoleWrapEvaluator {
        fn test(
            &mut self,
            context: &mut dyn ModMaterialEvalContext,
        ) -> Result<bool, ModMaterialError> {
            context.test_compiled(&mut self.inner)
        }
    }
    struct HoleWrapType;
    impl ModMaterialConditionType for HoleWrapType {
        fn decode(
            &self,
            config: &serde_json::Value,
            context: &dyn ModMaterialDecode,
        ) -> Result<Arc<dyn ModMaterialCondition>, ModMaterialError> {
            let inner = context.condition(
                &config
                    .get("condition")
                    .ok_or_else(|| boxed(std::io::Error::other("missing condition")))?
                    .to_string(),
            )?;
            Ok(Arc::new(HoleWrap {
                inner: Arc::new(inner),
            }))
        }
    }

    #[derive(Debug)]
    struct Keep;
    #[derive(Debug)]
    struct KeepEvaluator;
    impl ModMaterialCondition for Keep {
        fn compile(
            &self,
            _: &mut dyn ModMaterialCompileContext,
        ) -> Result<Box<dyn ModMaterialConditionEvaluator>, ModMaterialError> {
            Ok(Box::new(KeepEvaluator))
        }
    }
    impl ModMaterialConditionEvaluator for KeepEvaluator {
        fn test(&mut self, _: &mut dyn ModMaterialEvalContext) -> Result<bool, ModMaterialError> {
            Ok(true)
        }
    }
    struct KeepType;
    impl ModMaterialConditionType for KeepType {
        fn decode(
            &self,
            _: &serde_json::Value,
            _: &dyn ModMaterialDecode,
        ) -> Result<Arc<dyn ModMaterialCondition>, ModMaterialError> {
            Ok(Arc::new(Keep))
        }
    }

    #[derive(Debug)]
    struct CauseInner;
    impl std::fmt::Display for CauseInner {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("inner cause")
        }
    }
    impl std::error::Error for CauseInner {}
    #[derive(Debug)]
    struct CauseOuter {
        source: CauseInner,
    }
    impl std::fmt::Display for CauseOuter {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("outer cause")
        }
    }
    impl std::error::Error for CauseOuter {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.source)
        }
    }
    struct FailDecodeType;
    impl ModMaterialConditionType for FailDecodeType {
        fn decode(
            &self,
            _: &serde_json::Value,
            _: &dyn ModMaterialDecode,
        ) -> Result<Arc<dyn ModMaterialCondition>, ModMaterialError> {
            Err(Box::new(CauseOuter { source: CauseInner }))
        }
    }
    #[derive(Debug)]
    struct FailEval;
    #[derive(Debug)]
    struct FailEvalEvaluator;
    impl ModMaterialCondition for FailEval {
        fn compile(
            &self,
            _: &mut dyn ModMaterialCompileContext,
        ) -> Result<Box<dyn ModMaterialConditionEvaluator>, ModMaterialError> {
            Ok(Box::new(FailEvalEvaluator))
        }
    }
    impl ModMaterialConditionEvaluator for FailEvalEvaluator {
        fn test(&mut self, _: &mut dyn ModMaterialEvalContext) -> Result<bool, ModMaterialError> {
            Err(Box::new(CauseOuter { source: CauseInner }))
        }
    }
    struct FailEvalType;
    impl ModMaterialConditionType for FailEvalType {
        fn decode(
            &self,
            _: &serde_json::Value,
            _: &dyn ModMaterialDecode,
        ) -> Result<Arc<dyn ModMaterialCondition>, ModMaterialError> {
            Ok(Arc::new(FailEval))
        }
    }

    #[derive(Debug)]
    struct NestedSeq {
        rule: Arc<MaterialRule>,
    }
    #[derive(Debug)]
    struct NestedSeqEvaluator {
        rule: CompiledModRule,
    }
    impl ModMaterialRule for NestedSeq {
        fn compile(
            &self,
            context: &mut dyn ModMaterialCompileContext,
        ) -> Result<Box<dyn ModMaterialRuleEvaluator>, ModMaterialError> {
            let rule = context.rule(&self.rule)?;
            Ok(Box::new(NestedSeqEvaluator { rule }))
        }
    }
    impl ModMaterialRuleEvaluator for NestedSeqEvaluator {
        fn apply(
            &mut self,
            context: &mut dyn ModMaterialEvalContext,
        ) -> Result<Option<BlockStateId>, ModMaterialError> {
            context.apply_compiled(&mut self.rule)
        }
    }
    struct NestedSeqType;
    impl ModMaterialRuleType for NestedSeqType {
        fn decode(
            &self,
            config: &serde_json::Value,
            context: &dyn ModMaterialDecode,
        ) -> Result<Arc<dyn ModMaterialRule>, ModMaterialError> {
            let rule = context.rule(
                &config
                    .get("rule")
                    .ok_or_else(|| boxed(std::io::Error::other("missing rule")))?
                    .to_string(),
            )?;
            Ok(Arc::new(NestedSeq {
                rule: Arc::new(rule),
            }))
        }
    }
    #[derive(Debug)]
    struct FallThrough;
    #[derive(Debug)]
    struct FallThroughEvaluator;
    impl ModMaterialRule for FallThrough {
        fn compile(
            &self,
            _: &mut dyn ModMaterialCompileContext,
        ) -> Result<Box<dyn ModMaterialRuleEvaluator>, ModMaterialError> {
            Ok(Box::new(FallThroughEvaluator))
        }
    }
    impl ModMaterialRuleEvaluator for FallThroughEvaluator {
        fn apply(
            &mut self,
            _: &mut dyn ModMaterialEvalContext,
        ) -> Result<Option<BlockStateId>, ModMaterialError> {
            Ok(None)
        }
    }
    struct FallThroughType;
    impl ModMaterialRuleType for FallThroughType {
        fn decode(
            &self,
            _: &serde_json::Value,
            _: &dyn ModMaterialDecode,
        ) -> Result<Arc<dyn ModMaterialRule>, ModMaterialError> {
            Ok(Arc::new(FallThrough))
        }
    }

    fn nested_install() -> (ModMaterialConditionTypes, ModMaterialRuleTypes) {
        let mut conditions = ModMaterialConditionTypes::new();
        conditions.insert("example:nested".into(), Arc::new(NestedType));
        conditions.insert("example:wrap".into(), Arc::new(HoleWrapType));
        conditions.insert("example:keep".into(), Arc::new(KeepType));
        conditions.insert("example:fail_decode".into(), Arc::new(FailDecodeType));
        conditions.insert("example:fail_eval".into(), Arc::new(FailEvalType));
        conditions.insert("example:slope_condition".into(), Arc::new(SlopeType));
        let mut rules = ModMaterialRuleTypes::new();
        rules.insert("example:nested_seq".into(), Arc::new(NestedSeqType));
        rules.insert("example:fall".into(), Arc::new(FallThroughType));
        rules.insert("example:ash_crust".into(), Arc::new(AshType));
        (conditions, rules)
    }

    fn source_chain_has_inner(error: &dyn std::error::Error) -> bool {
        let mut current = Some(error);
        while let Some(error) = current {
            if error.to_string() == "inner cause" {
                return true;
            }
            current = error.source();
        }
        false
    }

    #[test]
    fn nested_conditions_evaluate_and_named_references_resolve() {
        let (conditions, rules) = nested_install();
        with_test_material_types(&conditions, &rules, || {
            let definitions = BTreeMap::from([
                (
                    "example:a_wrap".to_owned(),
                    r#"{"type":"example:wrap","condition":"example:z_later"}"#.to_owned(),
                ),
                (
                    "example:z_later".to_owned(),
                    r#"{"type":"minecraft:hole"}"#.to_owned(),
                ),
            ]);
            let registry = MaterialConditionRegistry::from_json(&definitions).unwrap();
            let decoded = registry
                .decode(
                    r#"{"type":"example:nested","vanilla":{"type":"minecraft:hole"},"nested":{"type":"example:slope_condition","max_step":2}}"#,
                )
                .unwrap();
            let mut random = LegacyRandom::new(0);
            let mut worker = MaterialConditions::<LegacyRandom, _>::new(
                WorldGenerationContext::new(-64, 384, 63),
                random.fork_positional(),
                Surface {
                    depth: 0,
                    densities: 0,
                },
            );
            let index = worker.add(decoded).unwrap();
            worker.update_xz(0, 0, 0, 0);
            worker.update_y(0, 0, 0, 64);
            assert!(worker.test(index).unwrap());
            worker.surface_mut().depth = 3;
            worker.update_xz(0, 0, 0, 0);
            worker.update_y(0, 0, 0, 64);
            assert!(!worker.test(index).unwrap());

            let mut random = LegacyRandom::new(0);
            let mut worker = MaterialConditions::<LegacyRandom, _>::new(
                WorldGenerationContext::new(-64, 384, 63),
                random.fork_positional(),
                Surface {
                    depth: 0,
                    densities: 0,
                },
            );
            let wrapped = registry.get("example:a_wrap").unwrap().value().clone();
            let wrap_index = worker.add(wrapped).unwrap();
            worker.update_xz(0, 0, 0, 0);
            worker.update_y(0, 0, 0, 64);
            assert!(worker.test(wrap_index).unwrap());

            let cyclic = BTreeMap::from([(
                "example:loop".to_owned(),
                r#"{"type":"example:wrap","condition":"example:loop"}"#.to_owned(),
            )]);
            let err = MaterialConditionRegistry::from_json(&cyclic).unwrap_err();
            assert!(
                err.to_string().contains("cyclic material condition"),
                "{err}"
            );
        });
    }

    #[test]
    fn nested_rules_decode_evaluate_and_fall_through() {
        let blocks = blocks();
        let (conditions, rules) = nested_install();
        with_test_material_types(&conditions, &rules, || {
            let definitions = BTreeMap::from([
                (
                    "example:named".to_owned(),
                    r#"{"type":"minecraft:block","result_state":"minecraft:stone"}"#.to_owned(),
                ),
                (
                    "example:surface".to_owned(),
                    r#"{"type":"example:nested_seq","rule":{"type":"minecraft:sequence","sequence":[{"type":"minecraft:condition","if_true":{"type":"minecraft:hole"},"then_run":{"type":"minecraft:block","result_state":"minecraft:dirt"}},{"type":"example:fall"},{"type":"minecraft:block","result_state":"minecraft:stone"}]}}"#
                        .to_owned(),
                ),
                (
                    "example:named_use".to_owned(),
                    r#"{"type":"example:nested_seq","rule":"example:named"}"#.to_owned(),
                ),
                (
                    "example:vein".to_owned(),
                    r#"{"type":"example:nested_seq","rule":{"type":"minecraft:ore_vein","ore_block":"minecraft:dirt","raw_ore_block":"minecraft:dirt","filler_block":"minecraft:stone","raw_ore_chance":0.0,"density":1.0,"richness":1.0,"filler_gap":-1.0}}"#
                        .to_owned(),
                ),
            ]);
            let mut library = MaterialRuleLibrary::from_json(
                &definitions,
                &MaterialConditionRegistry::default(),
                &blocks,
                DensityRegistry::from_json(&BTreeMap::new(), &BTreeMap::new()).unwrap(),
                0,
                false,
            )
            .unwrap();
            let mut random = LegacyRandom::new(0);
            let mut worker = MaterialConditions::<LegacyRandom, _>::new(
                WorldGenerationContext::new(-64, 384, 63),
                random.fork_positional(),
                Surface {
                    depth: 0,
                    densities: 0,
                },
            );
            let index = worker
                .add_rule(library.rule("example:surface").unwrap())
                .unwrap();
            worker.update_xz(0, 0, 0, 0);
            worker.update_y(0, 0, 0, 64);
            assert_eq!(
                worker.try_apply(index, BlockPos::new(0, 64, 0)).unwrap(),
                Some(BlockStateId(1))
            );
            worker.surface_mut().depth = 3;
            worker.update_xz(0, 0, 0, 0);
            worker.update_y(0, 0, 0, 64);
            assert_eq!(
                worker.try_apply(index, BlockPos::new(0, 64, 0)).unwrap(),
                Some(BlockStateId(0))
            );

            let named = worker
                .add_rule(library.rule("example:named_use").unwrap())
                .unwrap();
            worker.update_xz(0, 0, 0, 0);
            worker.update_y(0, 0, 0, 64);
            assert_eq!(
                worker.try_apply(named, BlockPos::new(0, 64, 0)).unwrap(),
                Some(BlockStateId(0))
            );

            let vein = worker
                .add_rule(library.rule("example:vein").unwrap())
                .unwrap();
            worker.update_xz(0, 0, 0, 0);
            worker.update_y(0, 0, 0, 64);
            assert_eq!(
                worker.try_apply(vein, BlockPos::new(0, 64, 0)).unwrap(),
                Some(BlockStateId(1))
            );
        });
    }

    #[test]
    fn mod_condition_encodes_full_config_including_under_not() {
        let (conditions, rules) = nested_install();
        with_test_material_types(&conditions, &rules, || {
            let decoded = MaterialConditionRegistry::default()
                .decode(r#"{"type":"example:keep","n":1,"obj":{"a":2},"arr":[3,4]}"#)
                .unwrap();
            let encoded: serde_json::Value =
                serde_json::from_str(&decoded.to_json().unwrap()).unwrap();
            assert_eq!(encoded["type"], "example:keep");
            assert_eq!(encoded["n"], 1);
            assert_eq!(encoded["obj"]["a"], 2);
            assert_eq!(encoded["arr"], serde_json::json!([3, 4]));

            let inverted = MaterialConditionRegistry::default()
                .decode(
                    r#"{"type":"minecraft:not","invert":{"type":"example:keep","n":1,"obj":{"a":2},"arr":[3,4]}}"#,
                )
                .unwrap();
            let encoded: serde_json::Value =
                serde_json::from_str(&inverted.to_json().unwrap()).unwrap();
            assert_eq!(encoded["type"], "minecraft:not");
            assert_eq!(encoded["invert"]["type"], "example:keep");
            assert_eq!(encoded["invert"]["n"], 1);
            assert_eq!(encoded["invert"]["obj"]["a"], 2);
            assert_eq!(encoded["invert"]["arr"], serde_json::json!([3, 4]));
        });
    }

    #[test]
    fn mod_error_source_survives_decode_and_evaluation() {
        let (conditions, rules) = nested_install();
        with_test_material_types(&conditions, &rules, || {
            let err = MaterialConditionRegistry::default()
                .decode(r#"{"type":"example:fail_decode"}"#)
                .unwrap_err();
            assert!(source_chain_has_inner(&err), "{err}");
            assert!(err.source().is_some());

            let decoded = MaterialConditionRegistry::default()
                .decode(r#"{"type":"example:fail_eval"}"#)
                .unwrap();
            let mut random = LegacyRandom::new(0);
            let mut worker = MaterialConditions::<LegacyRandom, _>::new(
                WorldGenerationContext::new(-64, 384, 63),
                random.fork_positional(),
                Surface {
                    depth: 0,
                    densities: 0,
                },
            );
            let index = worker.add(decoded).unwrap();
            worker.update_xz(0, 0, 0, 0);
            worker.update_y(0, 0, 0, 64);
            let err = worker.test(index).unwrap_err();
            assert!(source_chain_has_inner(&err), "{err}");
        });
    }

    #[test]
    fn nested_vanilla_conditions_decode_nbt_booleans_through_a_mod_wrap() {
        let (conditions, rules) = nested_install();
        with_test_material_types(&conditions, &rules, || {
            MaterialConditionRegistry::default()
                .decode(
                    r#"{"type":"example:wrap","condition":{"type":"minecraft:stone_depth","offset":0,"add_surface_depth":1,"secondary_depth_range":0,"surface_type":"floor"}}"#,
                )
                .unwrap();
            MaterialConditionRegistry::default()
                .decode(
                    r#"{"type":"example:wrap","condition":{"type":"minecraft:y_above","anchor":{"absolute":0},"surface_depth_multiplier":0,"add_stone_depth":0}}"#,
                )
                .unwrap();
        });
    }

    /// Each level decodes fifteen vanilla `not` wrappers around the next mod
    /// level from a shallow generated entry, so only a running depth counter
    /// (not a per-segment reset, and not serde's container limit) can refuse
    /// a chain whose segments are each far under the limit.
    struct RecurseType;
    impl ModMaterialConditionType for RecurseType {
        fn decode(
            &self,
            config: &serde_json::Value,
            context: &dyn ModMaterialDecode,
        ) -> Result<Arc<dyn ModMaterialCondition>, ModMaterialError> {
            let levels = config
                .get("levels")
                .and_then(serde_json::Value::as_u64)
                .ok_or_else(|| boxed(std::io::Error::other("missing levels")))?;
            if levels == 0 {
                return Ok(Arc::new(Keep));
            }
            let mut json = format!(r#"{{"type":"example:recurse","levels":{}}}"#, levels - 1);
            for _ in 0..15 {
                json = format!(r#"{{"type":"minecraft:not","invert":{json}}}"#);
            }
            let inner = context.condition(&json)?;
            Ok(Arc::new(HoleWrap {
                inner: Arc::new(inner),
            }))
        }
    }

    #[test]
    fn alternating_vanilla_and_mod_wrappers_share_one_decode_depth() {
        // Decode recursion near the limit needs a game-thread-sized stack;
        // the default test thread stack is a quarter of that.
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let mut conditions = ModMaterialConditionTypes::new();
                conditions.insert("example:recurse".into(), Arc::new(RecurseType));
                let rules = ModMaterialRuleTypes::new();
                with_test_material_types(&conditions, &rules, || {
                    MaterialConditionRegistry::default()
                        .decode(r#"{"type":"example:recurse","levels":15}"#)
                        .expect("total depth stays under the limit");
                    let err = MaterialConditionRegistry::default()
                        .decode(r#"{"type":"example:recurse","levels":17}"#)
                        .unwrap_err();
                    let text = format!("{err:?}");
                    assert!(text.contains("depth") || text.contains("size"), "{err}");
                });
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[derive(Debug)]
    struct Cycle {
        slot: Arc<std::sync::OnceLock<Arc<MaterialCondition>>>,
    }
    #[derive(Debug)]
    struct CycleEvaluator {
        inner: CompiledModCondition,
    }
    impl ModMaterialCondition for Cycle {
        fn compile(
            &self,
            context: &mut dyn ModMaterialCompileContext,
        ) -> Result<Box<dyn ModMaterialConditionEvaluator>, ModMaterialError> {
            let inner = self
                .slot
                .get()
                .ok_or_else(|| boxed(std::io::Error::other("cycle slot empty")))?;
            let inner = context.condition(inner)?;
            Ok(Box::new(CycleEvaluator { inner }))
        }
    }
    impl ModMaterialConditionEvaluator for CycleEvaluator {
        fn test(
            &mut self,
            context: &mut dyn ModMaterialEvalContext,
        ) -> Result<bool, ModMaterialError> {
            context.test_compiled(&mut self.inner)
        }
    }

    #[test]
    fn compilation_crossing_mod_boundaries_refuses_past_the_depth_limit() {
        let slot = Arc::new(std::sync::OnceLock::new());
        let cycle = MaterialCondition::Mod {
            id: "example:cycle".into(),
            inner: Arc::new(Cycle { slot: slot.clone() }),
            config: Arc::new(serde_json::json!({"type": "example:cycle"})),
        };
        let wrapped = MaterialCondition::Not(Box::new(cycle.clone()));
        slot.set(Arc::new(wrapped)).unwrap();

        let mut random = LegacyRandom::new(0);
        let mut worker = MaterialConditions::<LegacyRandom, _>::new(
            WorldGenerationContext::new(-64, 384, 63),
            random.fork_positional(),
            Surface {
                depth: 0,
                densities: 0,
            },
        );
        let err = match worker.add(cycle) {
            Err(err) => err.to_string(),
            Ok(index) => {
                worker.update_xz(0, 0, 0, 0);
                worker.update_y(0, 0, 0, 64);
                worker.test(index).unwrap_err().to_string()
            }
        };
        assert!(err.contains("depth") || err.contains("size"), "{err}");

        let mut deep = MaterialCondition::Hole;
        for _ in 0..256 {
            deep = MaterialCondition::Not(Box::new(deep));
        }
        let wrap_slot = Arc::new(std::sync::OnceLock::new());
        wrap_slot.set(Arc::new(deep)).unwrap();
        let stored = MaterialCondition::Mod {
            id: "example:cycle".into(),
            inner: Arc::new(Cycle { slot: wrap_slot }),
            config: Arc::new(serde_json::json!({"type": "example:cycle"})),
        };
        let compile_err = match worker.add(stored) {
            Err(err) => err.to_string(),
            Ok(stored_index) => {
                worker.update_xz(0, 0, 0, 0);
                worker.update_y(0, 0, 0, 64);
                worker.test(stored_index).unwrap_err().to_string()
            }
        };
        assert!(
            compile_err.contains("depth") || compile_err.contains("size"),
            "{compile_err}"
        );
    }

    struct FailSurface;
    impl MaterialSurfaceQueries for FailSurface {
        fn surface_depth(&mut self, _: i32, _: i32) -> i32 {
            0
        }
        fn surface_secondary(&mut self, _: i32, _: i32) -> f64 {
            0.0
        }
    }

    struct ReadFailsSurface;
    impl MaterialSurfaceQueries for ReadFailsSurface {
        fn bind_noise(
            &mut self,
            _: &str,
        ) -> Result<Arc<dyn sunrise_core::noise::Noise>, DecodeError> {
            Ok(Arc::new(HighNoise))
        }
        fn surface_depth(&mut self, _: i32, _: i32) -> i32 {
            0
        }
        fn surface_secondary(&mut self, _: i32, _: i32) -> f64 {
            0.0
        }
    }

    #[derive(Debug)]
    struct ReadInputs;
    #[derive(Debug)]
    struct ReadInputsEvaluator {
        noise: usize,
    }
    impl ModMaterialCondition for ReadInputs {
        fn compile(
            &self,
            context: &mut dyn ModMaterialCompileContext,
        ) -> Result<Box<dyn ModMaterialConditionEvaluator>, ModMaterialError> {
            let noise = context.noise("minecraft:surface", false)?;
            Ok(Box::new(ReadInputsEvaluator { noise }))
        }
    }
    impl ModMaterialConditionEvaluator for ReadInputsEvaluator {
        fn test(
            &mut self,
            context: &mut dyn ModMaterialEvalContext,
        ) -> Result<bool, ModMaterialError> {
            let _ = context.preliminary_surface()?;
            let _ = context.preliminary_surface_at(1, 0)?;
            let _ = context.biome()?;
            let _ = context.noise(self.noise)?;
            Ok(true)
        }
    }
    struct ReadInputsType;
    impl ModMaterialConditionType for ReadInputsType {
        fn decode(
            &self,
            _: &serde_json::Value,
            _: &dyn ModMaterialDecode,
        ) -> Result<Arc<dyn ModMaterialCondition>, ModMaterialError> {
            Ok(Arc::new(ReadInputs))
        }
    }
    #[derive(Debug)]
    struct ReadInputsRule;
    #[derive(Debug)]
    struct ReadInputsRuleEvaluator {
        noise: usize,
    }
    impl ModMaterialRule for ReadInputsRule {
        fn compile(
            &self,
            context: &mut dyn ModMaterialCompileContext,
        ) -> Result<Box<dyn ModMaterialRuleEvaluator>, ModMaterialError> {
            let noise = context.noise("minecraft:surface", false)?;
            Ok(Box::new(ReadInputsRuleEvaluator { noise }))
        }
    }
    impl ModMaterialRuleEvaluator for ReadInputsRuleEvaluator {
        fn apply(
            &mut self,
            context: &mut dyn ModMaterialEvalContext,
        ) -> Result<Option<BlockStateId>, ModMaterialError> {
            let _ = context.preliminary_surface()?;
            let _ = context.biome()?;
            let _ = context.noise(self.noise)?;
            Ok(None)
        }
    }
    struct ReadInputsRuleType;
    impl ModMaterialRuleType for ReadInputsRuleType {
        fn decode(
            &self,
            _: &serde_json::Value,
            _: &dyn ModMaterialDecode,
        ) -> Result<Arc<dyn ModMaterialRule>, ModMaterialError> {
            Ok(Arc::new(ReadInputsRule))
        }
    }

    #[test]
    fn failing_surface_reads_fail_mod_evaluation() {
        let mut conditions = ModMaterialConditionTypes::new();
        conditions.insert("example:read_inputs".into(), Arc::new(ReadInputsType));
        let mut rules = ModMaterialRuleTypes::new();
        rules.insert(
            "example:read_inputs_rule".into(),
            Arc::new(ReadInputsRuleType),
        );
        with_test_material_types(&conditions, &rules, || {
            let decoded = MaterialConditionRegistry::default()
                .decode(r#"{"type":"example:read_inputs"}"#)
                .unwrap();
            let mut random = LegacyRandom::new(0);
            let mut worker = MaterialConditions::<LegacyRandom, _>::new(
                WorldGenerationContext::new(-64, 384, 63),
                random.fork_positional(),
                FailSurface,
            );
            let compile_err = worker.add(decoded.clone()).unwrap_err().to_string();
            assert!(
                compile_err.contains("example:read_inputs")
                    && compile_err.contains("missing material noise provider"),
                "{compile_err}"
            );
            let mut random = LegacyRandom::new(0);
            let mut worker = MaterialConditions::<LegacyRandom, _>::new(
                WorldGenerationContext::new(-64, 384, 63),
                random.fork_positional(),
                ReadFailsSurface,
            );
            let index = worker.add(decoded).unwrap();
            worker.update_xz(0, 0, 0, 0);
            worker.update_y(0, 0, 0, 64);
            assert!(worker.test(index).is_err());

            let blocks = blocks();
            let definitions = BTreeMap::from([(
                "example:surface".to_owned(),
                r#"{"type":"example:read_inputs_rule"}"#.to_owned(),
            )]);
            let mut library = MaterialRuleLibrary::from_json(
                &definitions,
                &MaterialConditionRegistry::default(),
                &blocks,
                DensityRegistry::from_json(&BTreeMap::new(), &BTreeMap::new()).unwrap(),
                0,
                false,
            )
            .unwrap();
            let mut random = LegacyRandom::new(0);
            let mut worker = MaterialConditions::<LegacyRandom, _>::new(
                WorldGenerationContext::new(-64, 384, 63),
                random.fork_positional(),
                FailSurface,
            );
            let compile_err = worker
                .add_rule(library.rule("example:surface").unwrap())
                .unwrap_err()
                .to_string();
            assert!(
                compile_err.contains("example:read_inputs_rule")
                    && compile_err.contains("missing material noise provider"),
                "{compile_err}"
            );
            let mut random = LegacyRandom::new(0);
            let mut worker = MaterialConditions::<LegacyRandom, _>::new(
                WorldGenerationContext::new(-64, 384, 63),
                random.fork_positional(),
                ReadFailsSurface,
            );
            let rule_index = worker
                .add_rule(library.rule("example:surface").unwrap())
                .unwrap();
            worker.update_xz(0, 0, 0, 0);
            worker.update_y(0, 0, 0, 64);
            assert!(
                worker
                    .try_apply(rule_index, BlockPos::new(0, 64, 0))
                    .is_err()
            );
        });
    }

    #[derive(Debug)]
    struct FixtureNoise {
        ridge: bool,
    }
    impl sunrise_core::noise::Noise for FixtureNoise {
        fn range(&self) -> Result<[f32; 2], sunrise_core::noise::NanRange> {
            Ok([-8.0, 8.0])
        }
        fn get2(&self, x: f64, z: f64) -> f32 {
            ((x + z) / 16.0) as f32
        }
        fn get3(&self, x: f64, y: f64, z: f64) -> f32 {
            if self.ridge {
                ((x + y * 2.0 + z) / 32.0) as f32
            } else {
                ((x + z) / 16.0) as f32
            }
        }
    }

    struct FixtureSurface {
        densities: usize,
        names: Vec<String>,
    }
    impl MaterialSurfaceQueries for FixtureSurface {
        fn preliminary_surface(
            &mut self,
            position: BlockPos,
        ) -> Result<f32, crate::worldgen::material_condition::MaterialRuleError> {
            Ok(60.0 + position.x as f32 * 0.5 - position.z as f32)
        }
        fn biome(
            &mut self,
            _: BlockPos,
        ) -> Result<Option<Arc<str>>, crate::worldgen::material_condition::MaterialRuleError>
        {
            Ok(Some(Arc::from("minecraft:plains")))
        }
        fn possible_biomes(&self) -> Option<BTreeSet<String>> {
            Some(BTreeSet::from(["minecraft:plains".to_owned()]))
        }
        fn bind_noise(
            &mut self,
            name: &str,
        ) -> Result<Arc<dyn sunrise_core::noise::Noise>, DecodeError> {
            self.names.push(name.to_owned());
            match name {
                "minecraft:surface" => Ok(Arc::new(FixtureNoise { ridge: false })),
                "minecraft:ridge" => Ok(Arc::new(FixtureNoise { ridge: true })),
                _ => Err(DecodeError::Field("unexpected fixture noise")),
            }
        }
        fn bind_density(
            &mut self,
            _: Arc<dyn sunrise_core::density::DensitySampler>,
            _: bool,
        ) -> Result<usize, DecodeError> {
            let index = self.densities;
            self.densities += 1;
            Ok(index)
        }
        fn bound_densities(&self) -> usize {
            self.densities
        }
        fn density(
            &mut self,
            _: usize,
            _: BlockPos,
        ) -> Result<f32, crate::worldgen::material_condition::MaterialRuleError> {
            Ok(0.25)
        }
        fn surface_depth(&mut self, x: i32, z: i32) -> i32 {
            (x + z).rem_euclid(5)
        }
        fn surface_secondary(&mut self, x: i32, z: i32) -> f64 {
            ((x * 3 + z).rem_euclid(7) as f64) / 7.0 - 0.5
        }
        fn band(
            &mut self,
            _: BlockPos,
        ) -> Result<BlockStateId, crate::worldgen::material_condition::MaterialRuleError> {
            Ok(BlockStateId(1))
        }
    }

    #[derive(Debug, Default)]
    struct FixtureReport {
        possible_biomes: Option<usize>,
        densities: usize,
        sea_level: i32,
        anchor_y: i32,
        compiles: usize,
    }

    #[derive(Debug)]
    struct FixtureCondition {
        report: Arc<std::sync::Mutex<FixtureReport>>,
    }
    #[derive(Debug)]
    struct FixtureConditionEvaluator {
        surface_noise: usize,
        ridge_noise: usize,
        random_factory: usize,
        anchor_y: i32,
        sea_level: i32,
        possible_biomes: usize,
        densities: usize,
    }
    impl ModMaterialCondition for FixtureCondition {
        fn compile(
            &self,
            context: &mut dyn ModMaterialCompileContext,
        ) -> Result<Box<dyn ModMaterialConditionEvaluator>, ModMaterialError> {
            let surface_noise = context.noise("surface", false)?;
            let ridge_noise = context.noise("minecraft:ridge", true)?;
            let random_factory = context.random_factory("example:fixture")?;
            let anchor_y = context.resolve_anchor_y(VerticalAnchor::RelativeToSeaLevel(2));
            let sea_level = context.sea_level();
            let possible_biomes = context.possible_biomes()?;
            let densities = context.densities_in_chunk()?;
            {
                let mut report = self.report.lock().unwrap();
                report.possible_biomes = possible_biomes.as_ref().map(BTreeSet::len);
                report.densities = densities.len();
                report.sea_level = sea_level;
                report.anchor_y = anchor_y;
                report.compiles += 1;
            }
            Ok(Box::new(FixtureConditionEvaluator {
                surface_noise,
                ridge_noise,
                random_factory,
                anchor_y,
                sea_level,
                possible_biomes: possible_biomes.map_or(0, |set| set.len()),
                densities: densities.len(),
            }))
        }
    }
    impl ModMaterialConditionEvaluator for FixtureConditionEvaluator {
        fn test(
            &mut self,
            context: &mut dyn ModMaterialEvalContext,
        ) -> Result<bool, ModMaterialError> {
            let position = context.position();
            let steep = context.surface_gradient_x() <= -4 || context.surface_gradient_z() >= 4;
            let stone = context.stone_depth_above() <= 3 && context.stone_depth_below() <= 15;
            let water = context.water_height();
            let water_ok = water == i32::MIN || position.y >= water;
            let secondary_ok = context.surface_secondary() >= -0.4;
            let minimum_ok = position.y >= context.min_surface_level()? + 8;
            let preliminary_ok = context.preliminary_surface()? >= 55.0;
            let noise_ok =
                context.noise(self.surface_noise)? > 0.25 && context.noise(self.ridge_noise)? > 4.6;
            let mut random = context.random(self.random_factory);
            let random_ok = random.next_float() < 0.9;
            let anchor_ok = position.y >= self.anchor_y - 40;
            let sea_ok = self.sea_level == 63;
            let _ = (self.possible_biomes, self.densities);
            Ok(steep
                && stone
                && water_ok
                && secondary_ok
                && minimum_ok
                && preliminary_ok
                && noise_ok
                && random_ok
                && anchor_ok
                && sea_ok)
        }
    }
    struct FixtureConditionType {
        report: Arc<std::sync::Mutex<FixtureReport>>,
    }
    impl ModMaterialConditionType for FixtureConditionType {
        fn decode(
            &self,
            _: &serde_json::Value,
            _: &dyn ModMaterialDecode,
        ) -> Result<Arc<dyn ModMaterialCondition>, ModMaterialError> {
            Ok(Arc::new(FixtureCondition {
                report: self.report.clone(),
            }))
        }
    }

    #[derive(Debug)]
    struct FixtureRule {
        block: BlockStateId,
        condition: Arc<MaterialCondition>,
    }
    #[derive(Debug)]
    struct FixtureRuleEvaluator {
        block: BlockStateId,
        condition: CompiledModCondition,
        noise: usize,
    }
    impl ModMaterialRule for FixtureRule {
        fn compile(
            &self,
            context: &mut dyn ModMaterialCompileContext,
        ) -> Result<Box<dyn ModMaterialRuleEvaluator>, ModMaterialError> {
            let condition = context.condition(&self.condition)?;
            let noise = context.noise("surface", false)?;
            Ok(Box::new(FixtureRuleEvaluator {
                block: self.block,
                condition,
                noise,
            }))
        }
    }
    impl ModMaterialRuleEvaluator for FixtureRuleEvaluator {
        fn apply(
            &mut self,
            context: &mut dyn ModMaterialEvalContext,
        ) -> Result<Option<BlockStateId>, ModMaterialError> {
            if context.test_compiled(&mut self.condition)? && context.noise(self.noise)? >= -1.0 {
                Ok(Some(self.block))
            } else {
                Ok(None)
            }
        }
    }
    struct FixtureRuleType;
    impl ModMaterialRuleType for FixtureRuleType {
        fn decode(
            &self,
            config: &serde_json::Value,
            context: &dyn ModMaterialDecode,
        ) -> Result<Arc<dyn ModMaterialRule>, ModMaterialError> {
            let block = context.decode_block_state(
                &config
                    .get("result_state")
                    .ok_or_else(|| boxed(std::io::Error::other("missing result_state")))?
                    .to_string(),
            )?;
            let condition = context.condition(
                &config
                    .get("condition")
                    .ok_or_else(|| boxed(std::io::Error::other("missing condition")))?
                    .to_string(),
            )?;
            Ok(Arc::new(FixtureRule {
                block,
                condition: Arc::new(condition),
            }))
        }
    }

    #[test]
    fn custom_condition_and_rule_read_surface_getters_over_a_chunk_grid() {
        // Expected values are hand-derived from the fixture formulas, not from code under test.
        use sunrise_core::random::PositionalRandom;

        let report = Arc::new(std::sync::Mutex::new(FixtureReport::default()));
        let mut condition_types = ModMaterialConditionTypes::new();
        condition_types.insert(
            "example:fixture_condition".into(),
            Arc::new(FixtureConditionType {
                report: report.clone(),
            }),
        );
        let mut rule_types = ModMaterialRuleTypes::new();
        rule_types.insert("example:fixture_rule".into(), Arc::new(FixtureRuleType));
        with_test_material_types(&condition_types, &rule_types, || {
            let blocks = blocks();
            let registry = MaterialConditionRegistry::default();
            let condition_json = r#"{"type":"example:fixture_condition"}"#;
            let condition = registry.decode(condition_json).unwrap();
            let definitions = BTreeMap::from([(
                "example:surface".to_owned(),
                format!(
                    r#"{{"type":"minecraft:sequence","sequence":[{{"type":"example:fixture_rule","result_state":"minecraft:dirt","condition":{condition_json}}},{{"type":"minecraft:block","result_state":"minecraft:stone"}}]}}"#
                ),
            )]);
            let mut library = MaterialRuleLibrary::from_json(
                &definitions,
                &registry,
                &blocks,
                DensityRegistry::from_json(&BTreeMap::new(), &BTreeMap::new()).unwrap(),
                0,
                false,
            )
            .unwrap();
            let mut random = LegacyRandom::new(0);
            let root = random.fork_positional();
            let mut worker = MaterialConditions::<LegacyRandom, _>::new(
                WorldGenerationContext::new(-64, 384, 63),
                root,
                FixtureSurface {
                    densities: 0,
                    names: Vec::new(),
                },
            );
            let condition_index = worker.add(condition).unwrap();
            let rule_index = worker
                .add_rule(library.rule("example:surface").unwrap())
                .unwrap();

            let mut expected_random = LegacyRandom::new(0);
            let expected_root = expected_random.fork_positional();
            let expected_factory = expected_root
                .from_hash_of("example:fixture")
                .fork_positional();
            let ys = [56, 60, 63, 64, 70, 80];
            let mut dirt = 0usize;
            let mut stone = 0usize;
            for x in 0..16 {
                for z in 0..16 {
                    worker.update_xz(x, z, x - 8, 8 - z);
                    let depth = (x + z).rem_euclid(5);
                    let preliminary = 60.0 + x as f32 * 0.5 - z as f32;
                    for y in ys {
                        let stone_above = (70 - y).max(0);
                        let stone_below = (y - 60).max(0);
                        let water_height = if (x + z) % 3 == 0 { i32::MIN } else { 63 };
                        worker.update_y(stone_above, stone_below, water_height, y);
                        let expected_float =
                            expected_factory.at(BlockPos::new(x, y, z)).next_float();
                        let secondary = ((x * 3 + z).rem_euclid(7) as f64) / 7.0 - 0.5;
                        let minimum_surface = preliminary.floor() as i32 + depth - 8;
                        let surface_noise = f64::from(((x + z) as f64 / 16.0) as f32);
                        let ridge_noise =
                            f64::from(((x as f64 + y as f64 * 2.0 + z as f64) / 32.0) as f32);
                        let expected_condition = (x - 8 <= -4 || 8 - z >= 4)
                            && stone_above <= 3
                            && stone_below <= 15
                            && (water_height == i32::MIN || y >= water_height)
                            && secondary >= -0.4
                            && y >= minimum_surface + 8
                            && preliminary >= 55.0
                            && surface_noise > 0.25
                            && ridge_noise > 4.6
                            && expected_float < 0.9
                            && y >= (63 + 2) - 40
                            && 63 == 63;
                        assert_eq!(
                            worker.test(condition_index).unwrap(),
                            expected_condition,
                            "condition at ({x},{y},{z})"
                        );
                        let expected_block = if expected_condition {
                            dirt += 1;
                            BlockStateId(1)
                        } else {
                            stone += 1;
                            BlockStateId(0)
                        };
                        assert_eq!(
                            worker
                                .try_apply(rule_index, BlockPos::new(x, y, z))
                                .unwrap(),
                            Some(expected_block),
                            "rule at ({x},{y},{z})"
                        );
                    }
                }
            }
            assert!(dirt > 0);
            assert!(stone > 0);
            let surface = worker.surface_mut();
            assert_eq!(
                surface.names,
                vec!["minecraft:surface".to_owned(), "minecraft:ridge".to_owned()]
            );
            assert_eq!(surface.densities, 0);
            let recorded = report.lock().unwrap();
            assert_eq!(recorded.possible_biomes, Some(1));
            assert_eq!(recorded.densities, 0);
            assert_eq!(recorded.sea_level, 63);
            assert_eq!(recorded.anchor_y, 65);
            assert!(recorded.compiles >= 2);
        });
    }
}
