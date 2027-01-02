//! Material conditions (`minecraft:worldgen/material_condition`) and material
//! rules (`minecraft:worldgen/material_rule`) that decide a surface block. A
//! trait mod registers a condition type with
//! [`Registrar::register_material_condition_type`](crate::Registrar::register_material_condition_type)
//! and a rule type with
//! [`Registrar::register_material_rule_type`](crate::Registrar::register_material_rule_type).
//! Noise settings that name `"type": "modid:slope_condition"` or
//! `"type": "modid:ash_crust"` then decode by the mod's code and run beside
//! vanilla's kinds.
//!
//! As with structure processors, there is no `Host` here. A type decodes its
//! config once at load, then compiles once per worker through
//! [`MaterialCompileContext`]: noises, random factories, densities, nested
//! conditions and rules, and anchor heights bind there. The compiled
//! evaluator runs on worldgen worker threads, potentially millions of times
//! per chunk. It is `Send` and may cache column or block state in a
//! `LazyXZ` or `LazyY` style cache; each `test` or `apply` is a
//! allocation-light pure function of the evaluation context. No name lookup
//! or allocation happens per position. A condition or rule is `Send + Sync`
//! because neighbouring chunks generate at once.
use crate::{BiomeKey, BlockKey, BlockMetadata, BlockState};
use std::any::Any;
use std::sync::Arc;
use sunrise_core::nbt::Tag;

/// A material condition or rule decode or evaluation failed. The game reports
/// the error with the registering type and refuses the noise settings, naming
/// the type, rather than substituting a vanilla kind.
// no wire: retains the native source chain for this in-process callback.
#[derive(Debug)]
// exhaustive: its field is private, so mods cannot build or destructure it
pub struct MaterialRuleError {
    source: Box<dyn std::error::Error + Send + Sync>,
}
impl MaterialRuleError {
    /// Preserve the original error for [`std::error::Error::source`].
    /// A boxed cause is stored as-is so its source chain stays intact.
    /// For a standalone message, use `std::io::Error::other(message)`.
    pub fn new(cause: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self {
            source: cause.into(),
        }
    }
}
impl std::fmt::Display for MaterialRuleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.source, f)
    }
}
impl std::error::Error for MaterialRuleError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// A mod's material condition type: the codec of a surface condition. The game
/// keeps one instance per registered type. It must be deterministic and
/// stateless.
pub trait MaterialConditionType: Send + Sync + 'static {
    /// Decode one condition. `config` is the condition entry converted from
    /// the data pack's JSON to NBT, with `type` included. Bind block IDs and
    /// decode nested conditions here; decode binds the config only. Noises,
    /// random factories, densities and nested evaluation bind later during
    /// compile, not here.
    ///
    /// Returning `Err` fails the noise settings' decode, naming the type.
    fn decode(
        &self,
        context: &dyn MaterialDecodeContext,
        config: &Tag,
    ) -> Result<Arc<dyn MaterialCondition>, MaterialRuleError>;
}

/// A mod's material rule type: the codec of a surface rule. The game keeps
/// one instance per registered type. It must be deterministic and stateless.
pub trait MaterialRuleType: Send + Sync + 'static {
    /// Decode one rule. `config` is the rule entry converted from the data
    /// pack's JSON to NBT, with `type` included. Bind block IDs and decode
    /// nested rules here; decode binds the config only. Noises, random
    /// factories, densities and nested evaluation bind later during compile,
    /// not here. A config naming a block no loaded pack declared refuses here,
    /// through [`MaterialDecodeContext::decode_block_state`].
    ///
    /// Returning `Err` fails the noise settings' decode, naming the type.
    fn decode(
        &self,
        context: &dyn MaterialDecodeContext,
        config: &Tag,
    ) -> Result<Arc<dyn MaterialRule>, MaterialRuleError>;
}

/// What [`MaterialConditionType::decode`] and [`MaterialRuleType::decode`] see
/// while noise settings load.
///
/// Block lookup uses the completed block registry of the load, which holds
/// every block a loaded mod declared. An id no such block has is refused. The
/// decode context does not keep a separate "declared by this mod" list: an
/// undeclared id is unknown to the registry and refuses the same way.
///
/// Decode binds config only. Noises, random factories, densities and nested
/// evaluation bind in compile through [`MaterialCompileContext`].
///
/// A condition type's decode context decodes nested conditions through
/// [`Self::condition`] against the condition definitions being loaded,
/// including forward references. It refuses every nested rule at load,
/// through [`Self::rule`]: a nested rule inside a condition type is not
/// supported. A rule type's decode context keeps full nested decode,
/// including named rule definitions and `minecraft:ore_vein`.
pub trait MaterialDecodeContext {
    /// Immutable, load-owned block metadata.
    fn metadata(&self) -> &dyn BlockMetadata;
    /// The block's default state; resolve once at decode rather than per
    /// position. An unknown block returns `Err`, never air.
    ///
    /// Returning `Err` fails the decode, naming the type. A condition type's
    /// decode has no worker resources, so this lookup refuses there.
    fn state(&self, block: BlockKey) -> Result<BlockState, MaterialRuleError>;
    /// A block state with partial properties; missing properties keep
    /// defaults. An unknown block returns `Err`, never air.
    ///
    /// Returning `Err` fails the decode, naming the type. Missing worker
    /// resources or a missing block registry refuse; this does not fall back
    /// to [`Self::state`].
    fn state_with(
        &self,
        block: BlockKey,
        properties: &[(&str, &str)],
    ) -> Result<BlockState, MaterialRuleError>;
    /// Decode a vanilla block state (`"minecraft:stone"` or
    /// `{"id": "...", "properties": {...}}`), binding its block ID at load.
    /// Returns `Err` for a missing or unknown block ID.
    fn decode_block_state(&self, config: &Tag) -> Result<BlockState, MaterialRuleError>;
    /// Decode a nested material condition of any type, vanilla's or a mod's.
    /// Named condition references resolve against the definitions being loaded,
    /// including forward references. A cycle through a mod condition refuses.
    fn condition(&self, config: &Tag) -> Result<MaterialConditionRef, MaterialRuleError>;
    /// Decode a nested material rule. A rule type's context accepts every
    /// vanilla kind, a named rule definition, and mod rules. A condition
    /// type's context refuses every nested rule at load, naming what is
    /// unavailable: a nested rule inside a condition type is not supported.
    fn rule(&self, config: &Tag) -> Result<MaterialRuleRef, MaterialRuleError>;
}

/// A bound noise handle owned by one compile context. Opaque: mods receive one
/// from [`MaterialCompileContext::noise`] and pass it back to
/// [`MaterialEvalContext::noise`] at each position with no name lookup.
#[derive(Clone, Copy, Debug)]
pub struct MaterialNoise {
    index: usize,
}
impl MaterialNoise {
    /// Build a noise handle for the game adapter.
    // hidden: only the game's adapter builds a handle; mods receive one from MaterialCompileContext::noise.
    #[doc(hidden)]
    pub fn material_noise_handle(index: usize) -> Self {
        Self { index }
    }
    /// The handle's index, for the game adapter.
    // hidden: only the game's adapter reads a handle index.
    #[doc(hidden)]
    pub fn material_noise_index(self) -> usize {
        self.index
    }
}

/// A bound random factory handle owned by one compile context. Opaque: mods
/// receive one from [`MaterialCompileContext::random_factory`] and pass it
/// back to [`MaterialEvalContext::random`] at each position with no name
/// lookup.
#[derive(Clone, Copy, Debug)]
pub struct MaterialRandomFactory {
    index: usize,
}
impl MaterialRandomFactory {
    /// Build a random factory handle for the game adapter.
    // hidden: only the game's adapter builds a handle; mods receive one from MaterialCompileContext::random_factory.
    #[doc(hidden)]
    pub fn material_random_factory_handle(index: usize) -> Self {
        Self { index }
    }
    /// The handle's index, for the game adapter.
    // hidden: only the game's adapter reads a handle index.
    #[doc(hidden)]
    pub fn material_random_factory_index(self) -> usize {
        self.index
    }
}

/// A bound density handle owned by one compile context. Opaque: mods receive
/// one from [`MaterialCompileContext::densities_in_chunk`] and pass it back
/// to [`MaterialEvalContext::density`] at each position with no lookup.
#[derive(Clone, Copy, Debug)]
pub struct MaterialDensity {
    index: usize,
}
impl MaterialDensity {
    /// Build a density handle for the game adapter.
    // hidden: only the game's adapter builds a handle; mods receive one from MaterialCompileContext::densities_in_chunk.
    #[doc(hidden)]
    pub fn material_density_handle(index: usize) -> Self {
        Self { index }
    }
    /// The handle's index, for the game adapter.
    // hidden: only the game's adapter reads a handle index.
    #[doc(hidden)]
    pub fn material_density_index(self) -> usize {
        self.index
    }
}

/// A vanilla vertical anchor, resolved to a Y coordinate once during compile
/// through [`MaterialCompileContext::resolve_anchor_y`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaterialVerticalAnchor {
    /// A fixed Y coordinate.
    Absolute(i32),
    /// An offset above the minimum build height.
    AboveBottom(i32),
    /// An offset below the maximum build height.
    BelowTop(i32),
    /// An offset relative to the sea level.
    RelativeToSeaLevel(i32),
}

/// A positional random source bound to one position, created by
/// [`MaterialEvalContext::random`]. It is the mod-facing counterpart of
/// vanilla's positional random.
pub trait MaterialRandom: Send + std::fmt::Debug {
    /// Draw the next `f32` in `[0, 1)`.
    fn next_float(&mut self) -> f32;
    /// Draw the next `f64` in `[0, 1)`.
    fn next_double(&mut self) -> f64;
    /// Draw the next boolean.
    fn next_boolean(&mut self) -> bool;
    /// Draw the next `i32` in `[0, bound)`. Returning `Err` fails the
    /// evaluation, naming the type, when `bound` is not positive.
    fn next_int(&mut self, bound: i32) -> Result<i32, MaterialRuleError>;
}

/// What [`MaterialCondition::compile`] and [`MaterialRule::compile`] see once
/// per worker. Bind noises, random factories, densities, nested conditions and
/// rules, and anchor heights here; the compiled evaluator must not look any
/// of them up per position.
///
/// Returning `Err` from any method fails this compilation, naming the type.
pub trait MaterialCompileContext {
    /// Bind noise `name` for this worker. A bare name resolves in the
    /// `minecraft:` namespace, so `"surface"` resolves `minecraft:surface`.
    ///
    /// Returning `Err` fails this compilation, naming the type.
    fn noise(&mut self, name: &str, is_3d: bool) -> Result<MaterialNoise, MaterialRuleError>;
    /// Bind the random factory named `name`, the counterpart of vanilla's
    /// `getOrCreateRandomFactory`. A bare name resolves in the `minecraft:`
    /// namespace.
    ///
    /// Returning `Err` fails this compilation, naming the type.
    fn random_factory(
        &mut self,
        name: &str,
    ) -> Result<MaterialRandomFactory, MaterialRuleError>;
    /// The densities bound for this chunk when compile runs, the counterpart
    /// of vanilla's `getDensitiesInChunk`.
    ///
    /// Returning `Err` fails this compilation, naming the type.
    fn densities_in_chunk(&mut self) -> Result<Vec<MaterialDensity>, MaterialRuleError>;
    /// Compile a nested condition for this worker.
    ///
    /// Returning `Err` fails this compilation, naming the type.
    fn condition(
        &mut self,
        condition: &MaterialConditionRef,
    ) -> Result<CompiledMaterialCondition, MaterialRuleError>;
    /// Compile a nested rule for this worker.
    ///
    /// Returning `Err` fails this compilation, naming the type.
    fn rule(
        &mut self,
        rule: &MaterialRuleRef,
    ) -> Result<CompiledMaterialRule, MaterialRuleError>;
    /// The world's sea level.
    fn sea_level(&self) -> i32;
    /// Resolve a vertical anchor to a Y coordinate once at compile.
    fn resolve_anchor_y(&self, anchor: MaterialVerticalAnchor) -> i32;
    /// The possible biomes at the compile position, if the level knows them.
    ///
    /// Returning `Err` fails this compilation, naming the type.
    fn possible_biomes(&mut self) -> Result<Option<Vec<BiomeKey>>, MaterialRuleError>;
}

/// A condition bound during compile. Opaque: the payload is created by
/// [`MaterialCompileContext::condition`], evaluated through
/// [`MaterialEvalContext::test_compiled`], and never looked up per position.
pub struct CompiledMaterialCondition {
    payload: Box<dyn Any + Send>,
}
impl std::fmt::Debug for CompiledMaterialCondition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledMaterialCondition")
            .finish_non_exhaustive()
    }
}
impl CompiledMaterialCondition {
    /// Build a compiled condition for the game adapter.
    // hidden: only the game's adapter builds a compiled condition; mods receive one from MaterialCompileContext::condition.
    #[doc(hidden)]
    pub fn from_payload(payload: Box<dyn Any + Send>) -> CompiledMaterialCondition {
        CompiledMaterialCondition { payload }
    }
    /// The compiled condition's payload, for the game adapter.
    // hidden: only the game's adapter reads the payload back out.
    #[doc(hidden)]
    pub fn compiled_material_condition_payload(
        compiled: &mut CompiledMaterialCondition,
    ) -> &mut (dyn Any + Send) {
        &mut *compiled.payload
    }
}

/// A rule bound during compile. Opaque: the payload is created by
/// [`MaterialCompileContext::rule`], evaluated through
/// [`MaterialEvalContext::apply_compiled`], and never looked up per position.
pub struct CompiledMaterialRule {
    payload: Box<dyn Any + Send>,
}
impl std::fmt::Debug for CompiledMaterialRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledMaterialRule").finish_non_exhaustive()
    }
}
impl CompiledMaterialRule {
    /// Build a compiled rule for the game adapter.
    // hidden: only the game's adapter builds a compiled rule; mods receive one from MaterialCompileContext::rule.
    #[doc(hidden)]
    pub fn from_payload(payload: Box<dyn Any + Send>) -> CompiledMaterialRule {
        CompiledMaterialRule { payload }
    }
    /// The compiled rule's payload, for the game adapter.
    // hidden: only the game's adapter reads the payload back out.
    #[doc(hidden)]
    pub fn compiled_material_rule_payload(
        compiled: &mut CompiledMaterialRule,
    ) -> &mut (dyn Any + Send) {
        &mut *compiled.payload
    }
}

/// Surface inputs the engine's own kinds read, handed to a mod evaluator at one
/// position.
///
/// Evaluation is allocation-light, thread-safe, and a pure function of this
/// context: the same position and world state give the same answer. Do not
/// allocate, lock, or write world state here. A cache across positions keys
/// by chunk.
pub trait MaterialEvalContext {
    /// The surface position being decided, as `[x, y, z]`.
    fn position(&self) -> [i32; 3];
    /// The raw preliminary surface value of the current column. This is not a
    /// density. Vanilla's `min_surface_level` is
    /// `floor(value) + surface_depth - 8`.
    ///
    /// Returning `Err` fails this evaluation, naming the type.
    fn preliminary_surface(&mut self) -> Result<f32, MaterialRuleError>;
    /// The raw preliminary surface value of neighbouring column `(x, z)`. For
    /// slope checks prefer [`Self::surface_gradient_x`] and
    /// [`Self::surface_gradient_z`]; vanilla treats a slope as steep when
    /// `gradient_x <= -4` or `gradient_z >= 4`.
    ///
    /// Returning `Err` fails this evaluation, naming the type.
    fn preliminary_surface_at(&mut self, x: i32, z: i32) -> Result<f32, MaterialRuleError>;
    /// The biome at the current position. `Ok(None)` only where the biome is
    /// genuinely absent.
    ///
    /// Returning `Err` fails this evaluation, naming the type.
    fn biome(&mut self) -> Result<Option<BiomeKey>, MaterialRuleError>;
    /// Vanilla's `surface_depth` of the current column.
    fn surface_depth(&mut self) -> i32;
    /// Vanilla's `stoneDepthAbove` at the current position.
    fn stone_depth_above(&mut self) -> i32;
    /// Vanilla's `stoneDepthBelow` at the current position.
    fn stone_depth_below(&mut self) -> i32;
    /// Vanilla's `waterHeight` at the current column, `i32::MIN` when there is
    /// no water.
    fn water_height(&mut self) -> i32;
    /// Vanilla's `getSurfaceSecondary` of the current column.
    fn surface_secondary(&mut self) -> f64;
    /// Vanilla's `getMinSurfaceLevel` of the current column.
    ///
    /// Returning `Err` fails this evaluation, naming the type.
    fn min_surface_level(&mut self) -> Result<i32, MaterialRuleError>;
    /// The horizontal surface gradient along X.
    fn surface_gradient_x(&mut self) -> i32;
    /// The horizontal surface gradient along Z.
    fn surface_gradient_z(&mut self) -> i32;
    /// Vanilla's `getSeaLevel`.
    fn sea_level(&mut self) -> i32;
    /// Vanilla's `getBand`: the terracotta band state at the current position.
    ///
    /// Returning `Err` fails this evaluation, naming the type.
    fn band(&mut self) -> Result<BlockState, MaterialRuleError>;
    /// Sample the bound noise `noise` at the current position.
    ///
    /// Returning `Err` fails this evaluation, naming the type.
    fn noise(&mut self, noise: MaterialNoise) -> Result<f64, MaterialRuleError>;
    /// Read the bound density `density` at the current position.
    ///
    /// Returning `Err` fails this evaluation, naming the type.
    fn density(&mut self, density: MaterialDensity) -> Result<f32, MaterialRuleError>;
    /// Create a positional random at the current position from the bound
    /// factory `factory`.
    fn random(&mut self, factory: MaterialRandomFactory) -> Box<dyn MaterialRandom>;
    /// Test a compiled condition at the current position. No lookup per
    /// position.
    ///
    /// Returning `Err` fails this evaluation, naming the type.
    fn test_compiled(
        &mut self,
        condition: &mut CompiledMaterialCondition,
    ) -> Result<bool, MaterialRuleError>;
    /// Apply a compiled rule at the current position. `None` falls through.
    /// No lookup per position.
    ///
    /// Returning `Err` fails this evaluation, naming the type.
    fn apply_compiled(
        &mut self,
        rule: &mut CompiledMaterialRule,
    ) -> Result<Option<BlockState>, MaterialRuleError>;
}

/// A decoded material condition of any type, vanilla's or a mod's: a handle
/// the game resolves with no lookup per position. Clone freely; clones share
/// one condition.
#[derive(Clone)]
#[non_exhaustive]
// no wire: a handle to a condition the game holds on the worldgen workers.
pub struct MaterialConditionRef {
    engine: Arc<dyn Any + Send + Sync>,
    mod_condition: Option<Arc<dyn MaterialCondition>>,
}
impl std::fmt::Debug for MaterialConditionRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MaterialConditionRef")
            .field("mod_condition", &self.mod_condition)
            .finish_non_exhaustive()
    }
}
impl MaterialConditionRef {
    /// The condition as a mod's condition of type `T`, when it is one.
    /// Vanilla's conditions and other mod types give `None`.
    pub fn downcast_ref<T: MaterialCondition>(&self) -> Option<&T> {
        let condition: &dyn Any = self.mod_condition.as_deref()?;
        condition.downcast_ref()
    }
}

/// Construct the handle the game answers nested condition decodes with.
// hidden: only the game's adapter builds a condition handle; mods receive one from decode.
#[doc(hidden)]
pub fn material_condition_ref(
    engine: Arc<dyn Any + Send + Sync>,
    mod_condition: Option<Arc<dyn MaterialCondition>>,
) -> MaterialConditionRef {
    MaterialConditionRef {
        engine,
        mod_condition,
    }
}

/// The game's own condition behind a handle.
// hidden: only the game's adapter reads its condition back from a handle.
#[doc(hidden)]
pub fn material_condition_payload(condition: &MaterialConditionRef) -> &Arc<dyn Any + Send + Sync> {
    &condition.engine
}

/// A decoded material rule of any type, vanilla's or a mod's: a handle the
/// game resolves with no lookup per position. Clone freely; clones share one
/// rule.
#[derive(Clone)]
#[non_exhaustive]
// no wire: a handle to a rule the game holds on the worldgen workers.
pub struct MaterialRuleRef {
    engine: Arc<dyn Any + Send + Sync>,
    mod_rule: Option<Arc<dyn MaterialRule>>,
}
impl std::fmt::Debug for MaterialRuleRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MaterialRuleRef")
            .field("mod_rule", &self.mod_rule)
            .finish_non_exhaustive()
    }
}
impl MaterialRuleRef {
    /// The rule as a mod's rule of type `T`, when it is one. Vanilla's rules
    /// and other mod types give `None`.
    pub fn downcast_ref<T: MaterialRule>(&self) -> Option<&T> {
        let rule: &dyn Any = self.mod_rule.as_deref()?;
        rule.downcast_ref()
    }
}

/// Construct the handle the game answers nested rule decodes with.
// hidden: only the game's adapter builds a rule handle; mods receive one from decode.
#[doc(hidden)]
pub fn material_rule_ref(
    engine: Arc<dyn Any + Send + Sync>,
    mod_rule: Option<Arc<dyn MaterialRule>>,
) -> MaterialRuleRef {
    MaterialRuleRef { engine, mod_rule }
}

/// The game's own rule behind a handle.
// hidden: only the game's adapter reads its rule back from a handle.
#[doc(hidden)]
pub fn material_rule_payload(rule: &MaterialRuleRef) -> &Arc<dyn Any + Send + Sync> {
    &rule.engine
}

/// A decoded material condition of a mod's type. The game compiles it once per
/// worldgen worker through [`MaterialCompileContext`], which binds noises,
/// random factories, densities, nested conditions and anchor heights there.
/// The compiled evaluator then runs on worldgen worker threads and is a pure
/// function of the evaluation context.
pub trait MaterialCondition: Any + Send + Sync + std::fmt::Debug {
    /// Compile this condition for one worker. Bind noises, random factories,
    /// densities, nested conditions and anchor heights here, never per
    /// position.
    ///
    /// Returning `Err` fails this compilation, naming the type.
    fn compile(&self, context: &mut dyn MaterialCompileContext)
        -> Result<Box<dyn MaterialConditionEvaluator>, MaterialRuleError>;
}
/// A compiled material condition evaluator bound to one worker. Runs on
/// worldgen worker threads, may cache column or block state (a `LazyXZ` or
/// `LazyY` style cache), and is allocation-light per position. It is a pure
/// function of the evaluation context: the same context twice gives the same
/// answer.
pub trait MaterialConditionEvaluator: Send + std::fmt::Debug {
    /// Answer whether the condition holds at the context's position.
    ///
    /// The same context twice gives the same answer. Returning `Err` fails
    /// this evaluation, naming the type.
    fn test(&mut self, context: &mut dyn MaterialEvalContext) -> Result<bool, MaterialRuleError>;
}
/// A decoded material rule of a mod's type. The game compiles it once per
/// worldgen worker through [`MaterialCompileContext`], which binds noises,
/// random factories, densities, nested rules and anchor heights there. The
/// compiled evaluator then runs on worldgen worker threads and is a pure
/// function of the evaluation context.
pub trait MaterialRule: Any + Send + Sync + std::fmt::Debug {
    /// Compile this rule for one worker. Bind noises, random factories,
    /// densities, nested rules and anchor heights here, never per position.
    ///
    /// Returning `Err` fails this compilation, naming the type.
    fn compile(&self, context: &mut dyn MaterialCompileContext)
        -> Result<Box<dyn MaterialRuleEvaluator>, MaterialRuleError>;
}
/// A compiled material rule evaluator bound to one worker. Runs on worldgen
/// worker threads, may cache column or block state (a `LazyXZ` or `LazyY`
/// style cache), and is allocation-light per position. It is a pure function
/// of the evaluation context: the same context twice gives the same answer.
pub trait MaterialRuleEvaluator: Send + std::fmt::Debug {
    /// Answer a block state for the context's position, or `None` to fall
    /// through to the next rule in the sequence, as vanilla sequence rules
    /// compose.
    ///
    /// The same context twice gives the same answer. Returning `Err` fails
    /// this evaluation, naming the type.
    fn apply(&mut self, context: &mut dyn MaterialEvalContext)
        -> Result<Option<BlockState>, MaterialRuleError>;
}

/// A registered API behaviour; the game builds its engine adapter at startup.
pub(crate) struct MaterialConditionTypeInfo {
    pub(crate) id: Box<str>,
    pub(crate) mod_id: &'static str,
    pub(crate) ty: Arc<dyn MaterialConditionType>,
}

/// A registered API behaviour; the game builds its engine adapter at startup.
pub(crate) struct MaterialRuleTypeInfo {
    pub(crate) id: Box<str>,
    pub(crate) mod_id: &'static str,
    pub(crate) ty: Arc<dyn MaterialRuleType>,
}

/// Registered material condition types, for the hidden game integration
/// boundary.
// hidden: the game's startup adapter reads the registered behaviours; mods declare them through the registrar.
#[doc(hidden)]
pub fn material_condition_type_declarations()
-> Vec<(String, &'static str, Arc<dyn MaterialConditionType>)> {
    crate::parts::installed_material_condition_type_list()
        .iter()
        .map(|info| (info.id.to_string(), info.mod_id, info.ty.clone()))
        .collect()
}

/// Registered material rule types, for the hidden game integration boundary.
// hidden: the game's startup adapter reads the registered behaviours; mods declare them through the registrar.
#[doc(hidden)]
pub fn material_rule_type_declarations() -> Vec<(String, &'static str, Arc<dyn MaterialRuleType>)> {
    crate::parts::installed_material_rule_type_list()
        .iter()
        .map(|info| (info.id.to_string(), info.mod_id, info.ty.clone()))
        .collect()
}
