//! Immutable material-rule definitions with a world-seeded density compiler.
use super::{
    DeferredMaterialRule, MaterialCondition, MaterialConditionRegistry, MaterialRule,
    codec::identifier,
};
use crate::{
    registry::{BlockStateId, BlockStateJsonCodec},
    worldgen::{
        DecodeError, Object,
        aquifer::{AquiferConfig, AquiferSamplers},
        density::DensityRegistry,
        number_text, required,
        router::{NoiseRouter, RouterSamplers},
    },
};
use serde_json::value::RawValue;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use sunrise_core::density::{
    DensitySampler,
    graph::{DensityCompiler, FunctionId},
};

#[derive(Debug)]
enum Definition {
    Block(BlockStateId),
    Bandlands,
    Sequence(Vec<Arc<Self>>),
    Condition(MaterialCondition, Arc<Self>),
    Reference(Arc<Self>),
    Ore {
        blocks: [BlockStateId; 3],
        chance: f32,
        roots: [usize; 3],
    },
    Mod {
        id: Box<str>,
        inner: Arc<dyn super::mod_types::ModMaterialRule>,
    },
}

/// Definitions are decoded atomically. Density samplers are compiled lazily for
/// this world's seed; create workers with the same seed/random mode and a fresh
/// cached SamplerContext per worker. The library does not own mutable chunk data.
#[derive(Debug)]
pub struct MaterialRuleLibrary {
    definitions: BTreeMap<String, Arc<Definition>>, // LOOKUP
    roots: Vec<FunctionId>,
    compiler: DensityCompiler,
    compiled: BTreeMap<usize, Arc<MaterialRule>>, // LOOKUP
}
impl MaterialRuleLibrary {
    pub fn from_json(
        definitions: &BTreeMap<String, String>, // LOOKUP
        conditions: &MaterialConditionRegistry,
        blocks: &BlockStateJsonCodec<'_>,
        mut densities: DensityRegistry,
        seed: i64,
        legacy: bool,
    ) -> Result<Self, DecodeError> {
        if definitions.len() > 8192 {
            return Err(DecodeError::Field("material rule registry size"));
        }
        let mut raw = BTreeMap::new(); // LOOKUP
        // ORDER-FREE: sorted keys
        for (name, json) in definitions {
            let value: Box<RawValue> = serde_json::from_str(json)?;
            if raw.insert(identifier(name)?, value).is_some() {
                return Err(DecodeError::Field("duplicate material rule"));
            }
        }
        let session = RuleSession {
            loader: RefCell::new(Loader {
                raw,
                values: BTreeMap::new(),
                active: BTreeSet::new(),
                conditions,
                blocks,
                roots: Vec::new(),
                nodes: 0,
            }),
            pending: RefCell::new(Vec::new()),
        };
        let names: Vec<_> = session.loader.borrow().raw.keys().cloned().collect(); // ORDER-FREE: sorted keys
        // ORDER-FREE: sorted keys
        for name in names {
            session.resolve(&name, 0)?;
        }
        let roots = {
            let loader = session.loader.borrow();
            densities
                .decode_functions(&loader.roots.iter().map(String::as_str).collect::<Vec<_>>())?
        };
        let pending = session.pending.into_inner();
        let loader = session.loader.into_inner();
        let mut library = Self {
            definitions: loader.values,
            roots,
            compiler: DensityCompiler::new_seeded(densities.into_graph(), seed, legacy),
            compiled: BTreeMap::new(),
        };
        for (cell, definition) in pending {
            let compiled = library.compile(&definition)?;
            cell.fill((*compiled).clone());
        }
        Ok(library)
    }
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.definitions.keys().map(String::as_str) // ORDER-FREE: sorted keys
    }
    /// Resolve a named rule without sampling chunk densities yet. Binding the
    /// returned rule to MaterialConditions performs eager per-chunk sampling.
    pub fn rule(&mut self, name: &str) -> Result<MaterialRule, DecodeError> {
        let definition = self
            .definitions
            .get(&identifier(name)?)
            .ok_or(DecodeError::Field("unknown material rule"))?
            .clone();
        Ok(MaterialRule::Reference(self.compile(&definition)?))
    }
    /// Share this compiler's cache namespace with preliminary surface sampling.
    pub fn named_density(&mut self, name: &str) -> Result<Arc<dyn DensitySampler>, DecodeError> {
        let id = self
            .compiler
            .graph()
            .function(&identifier(name)?)
            .ok_or(DecodeError::Field("unknown material density"))?;
        Ok(self.compiler.get_sampler(id)?)
    }
    /// The sampler of a function decoded into the density registry passed to
    /// `from_json`, sharing this compiler's cache namespace.
    pub fn function_sampler(
        &mut self,
        id: FunctionId,
    ) -> Result<Arc<dyn DensitySampler>, DecodeError> {
        Ok(self.compiler.get_sampler(id)?)
    }
    /// Compile a router decoded into the density registry passed to `from_json`.
    /// Its roots share cache IDs with all material and aquifer samplers.
    pub fn compile_router(&mut self, router: NoiseRouter) -> Result<RouterSamplers, DecodeError> {
        Ok(router.compile(&mut self.compiler)?)
    }
    /// Compile an aquifer decoded into the same density registry as this library.
    /// Reuse the returned roots and the router in one worker's sampler context.
    pub fn compile_aquifer(
        &mut self,
        config: AquiferConfig,
    ) -> Result<AquiferSamplers, DecodeError> {
        Ok(config.compile(&mut self.compiler)?)
    }
    fn compile(&mut self, definition: &Arc<Definition>) -> Result<Arc<MaterialRule>, DecodeError> {
        let key = Arc::as_ptr(definition) as usize;
        if let Some(value) = self.compiled.get(&key) {
            return Ok(value.clone());
        }
        let value = Arc::new(match definition.as_ref() {
            Definition::Block(id) => MaterialRule::Block(*id),
            Definition::Bandlands => MaterialRule::Bandlands,
            Definition::Reference(value) => MaterialRule::Reference(self.compile(value)?),
            Definition::Sequence(children) => MaterialRule::Sequence(
                children
                    .iter()
                    .map(|child| self.compile(child).map(MaterialRule::Reference))
                    .collect::<Result<_, _>>()?,
            ),
            Definition::Condition(condition, child) => MaterialRule::Condition {
                if_true: condition.clone(),
                then_run: Box::new(MaterialRule::Reference(self.compile(child)?)),
            },
            Definition::Ore {
                blocks,
                chance,
                roots,
            } => MaterialRule::OreVein {
                ore: blocks[0],
                raw_ore: blocks[1],
                filler: blocks[2],
                raw_ore_chance: *chance,
                density: self.compiler.get_sampler(self.roots[roots[0]])?,
                richness: self.compiler.get_sampler(self.roots[roots[1]])?,
                filler_gap: self.compiler.get_sampler(self.roots[roots[2]])?,
                positive_y: self
                    .compiler
                    .graph()
                    .positive_y_bounds(self.roots[roots[0]])?
                    .unwrap_or([i32::MIN, i32::MAX]),
            },
            Definition::Mod { id, inner } => MaterialRule::Mod {
                id: id.clone(),
                inner: inner.clone(),
            },
        });
        self.compiled.insert(key, value.clone());
        Ok(value)
    }
}
struct Loader<'a, 'b> {
    raw: BTreeMap<String, Box<RawValue>>,      // LOOKUP
    values: BTreeMap<String, Arc<Definition>>, // LOOKUP
    active: BTreeSet<String>,                  // LOOKUP
    conditions: &'a MaterialConditionRegistry,
    blocks: &'a BlockStateJsonCodec<'b>,
    roots: Vec<String>,
    nodes: usize,
}
struct RuleSession<'a, 'b> {
    loader: RefCell<Loader<'a, 'b>>,
    pending: RefCell<Vec<(Arc<DeferredMaterialRule>, Arc<Definition>)>>,
}
impl RuleSession<'_, '_> {
    fn resolve(&self, name: &str, depth: usize) -> Result<Arc<Definition>, DecodeError> {
        if depth >= 256 {
            return Err(DecodeError::Field("material rule depth"));
        }
        let existing = self.loader.borrow().values.get(name).cloned();
        if let Some(value) = existing {
            return Ok(value);
        }
        {
            let mut loader = self.loader.borrow_mut();
            if !loader.active.insert(name.to_owned()) {
                return Err(DecodeError::Field("cyclic material rule"));
            }
        }
        let raw = self.loader.borrow().raw.get(name).cloned();
        let Some(raw) = raw else {
            self.loader.borrow_mut().active.remove(name);
            return Err(DecodeError::Field("missing material rule"));
        };
        if !raw.get().starts_with('{') {
            self.loader.borrow_mut().active.remove(name);
            return Err(DecodeError::Field(
                "material rule definition must be direct",
            ));
        }
        let decoded = self.node(&raw, depth + 1, false);
        let mut loader = self.loader.borrow_mut();
        loader.active.remove(name);
        let value = decoded?;
        loader.values.insert(name.to_owned(), value.clone());
        Ok(value)
    }
    fn node(
        &self,
        raw: &RawValue,
        depth: usize,
        allow_nbt: bool,
    ) -> Result<Arc<Definition>, DecodeError> {
        {
            let mut loader = self.loader.borrow_mut();
            loader.nodes += 1;
            if depth >= 256 || loader.nodes > 65536 {
                return Err(DecodeError::Field("material rule size"));
            }
        }
        if raw.get().starts_with('"') {
            let name = identifier(&serde_json::from_str::<String>(raw.get())?)?;
            return Ok(Arc::new(Definition::Reference(
                self.resolve(&name, depth + 1)?,
            )));
        }
        let object: Object = serde_json::from_str(raw.get())?;
        let kind = identifier(&serde_json::from_str::<String>(
            required(&object, "type")?.get(),
        )?)?;
        let decode_block = |name| {
            self.loader
                .borrow()
                .blocks
                .decode(required(&object, name)?.get(), false)
                .map_err(|e| DecodeError::Registry(e.to_string()))
        };
        let value = match kind.as_str() {
            "minecraft:block" => Definition::Block(decode_block("result_state")?),
            "minecraft:bandlands" => Definition::Bandlands,
            "minecraft:sequence" => {
                let children: Vec<Box<RawValue>> =
                    serde_json::from_str(required(&object, "sequence")?.get())?;
                Definition::Sequence(
                    children
                        .iter()
                        .map(|child| self.node(child, depth + 1, allow_nbt))
                        .collect::<Result<_, _>>()?,
                )
            }
            "minecraft:condition" => {
                let conditions = self.loader.borrow().conditions;
                let if_true = required(&object, "if_true")?.get();
                let condition = if allow_nbt {
                    conditions.decode_at_depth_nested(if_true, depth + 1)?
                } else {
                    conditions.decode_at_depth(if_true, depth + 1)?
                };
                Definition::Condition(
                    condition,
                    self.node(required(&object, "then_run")?, depth + 1, allow_nbt)?,
                )
            }
            "minecraft:ore_vein" => {
                let blocks = [
                    decode_block("ore_block")?,
                    decode_block("raw_ore_block")?,
                    decode_block("filler_block")?,
                ];
                let chance = number_text(required(&object, "raw_ore_chance")?)?
                    .parse::<f32>()
                    .map_err(|_| DecodeError::Field("raw ore chance"))?;
                if !(0.0..=1.0).contains(&chance) {
                    return Err(DecodeError::Field("raw ore chance"));
                }
                let mut loader = self.loader.borrow_mut();
                let base = loader.roots.len();
                for name in ["density", "richness", "filler_gap"] {
                    loader.roots.push(required(&object, name)?.get().to_owned());
                }
                Definition::Ore {
                    blocks,
                    chance,
                    roots: [base, base + 1, base + 2],
                }
            }
            other => {
                let value: serde_json::Value = serde_json::from_str(raw.get())?;
                let (blocks, conditions) = {
                    let loader = self.loader.borrow();
                    (loader.blocks, loader.conditions)
                };
                let scope =
                    super::mod_types::MaterialDecodeScope::new(Some(blocks), None, Some(self))
                        .with_registry(conditions)
                        .with_depth(depth + 1);
                match super::mod_types::decode_mod_rule(other, &value, &scope)? {
                    MaterialRule::Mod { id, inner } => Definition::Mod { id, inner },
                    _ => return Err(DecodeError::Field("material rule type")),
                }
            }
        };
        Ok(Arc::new(value))
    }
    fn decode_nested_rule_inner(
        &self,
        json: &str,
        depth: usize,
    ) -> Result<MaterialRule, DecodeError> {
        if depth >= 256 {
            return Err(DecodeError::Field("material rule depth"));
        }
        let raw: Box<RawValue> = serde_json::from_str(json)?;
        let definition = self.node(&raw, depth, true)?;
        // A mod rule is already decoded; deferring it would hide the inner
        // type from MaterialRuleRef::downcast_ref until the library fills.
        if let Definition::Mod { id, inner } = definition.as_ref() {
            return Ok(MaterialRule::Mod {
                id: id.clone(),
                inner: inner.clone(),
            });
        }
        Ok(self.defer(definition))
    }
    fn defer(&self, definition: Arc<Definition>) -> MaterialRule {
        let cell = DeferredMaterialRule::new();
        self.pending.borrow_mut().push((cell.clone(), definition));
        MaterialRule::Deferred(cell)
    }
}
impl super::mod_types::NestedRuleDecode for RuleSession<'_, '_> {
    fn decode_nested_rule(&self, json: &str, depth: usize) -> Result<MaterialRule, DecodeError> {
        self.decode_nested_rule_inner(json, depth)
    }
}

/// Decode a nested rule when no library is loading: kinds that need neither
/// block lookup nor density compilation still decode; others refuse.
pub(super) fn decode_rule_without_library(
    json: &str,
    blocks: Option<&BlockStateJsonCodec<'_>>,
    conditions: Option<&dyn super::mod_types::NestedConditionDecode>,
    registry: Option<&MaterialConditionRegistry>,
    depth: usize,
) -> Result<MaterialRule, DecodeError> {
    let raw: Box<RawValue> = serde_json::from_str(json)?;
    decode_standalone_rule(&raw, depth, &mut 0, blocks, conditions, registry, true)
}

fn decode_standalone_rule(
    raw: &RawValue,
    depth: usize,
    nodes: &mut usize,
    blocks: Option<&BlockStateJsonCodec<'_>>,
    conditions: Option<&dyn super::mod_types::NestedConditionDecode>,
    registry: Option<&MaterialConditionRegistry>,
    allow_nbt: bool,
) -> Result<MaterialRule, DecodeError> {
    *nodes += 1;
    if depth >= 256 || *nodes > 65536 {
        return Err(DecodeError::Field("material rule size"));
    }
    if raw.get().starts_with('"') {
        return Err(DecodeError::Field("material rule library is unavailable"));
    }
    if raw.get().starts_with('"') {
        return Err(DecodeError::Field("material rule library is unavailable"));
    }
    let object: Object = serde_json::from_str(raw.get())?;
    let kind = identifier(&serde_json::from_str::<String>(
        required(&object, "type")?.get(),
    )?)?;
    let decode_block = |name| {
        let Some(blocks) = blocks else {
            return Err(DecodeError::Field("material block lookup is unavailable"));
        };
        blocks
            .decode(required(&object, name)?.get(), false)
            .map_err(|e| DecodeError::Registry(e.to_string()))
    };
    Ok(match kind.as_str() {
        "minecraft:block" => MaterialRule::Block(decode_block("result_state")?),
        "minecraft:bandlands" => MaterialRule::Bandlands,
        "minecraft:sequence" => {
            let children: Vec<Box<RawValue>> =
                serde_json::from_str(required(&object, "sequence")?.get())?;
            MaterialRule::Sequence(
                children
                    .iter()
                    .map(|child| {
                        decode_standalone_rule(
                            child,
                            depth + 1,
                            nodes,
                            blocks,
                            conditions,
                            registry,
                            allow_nbt,
                        )
                    })
                    .collect::<Result<_, _>>()?,
            )
        }
        "minecraft:condition" => {
            let if_true = required(&object, "if_true")?.get();
            let condition = if let Some(conditions) = conditions {
                conditions.decode_nested_condition(if_true, depth + 1)?
            } else if let Some(registry) = registry {
                if allow_nbt {
                    registry.decode_at_depth_nested(if_true, depth + 1)?
                } else {
                    registry.decode_at_depth(if_true, depth + 1)?
                }
            } else if allow_nbt {
                MaterialCondition::from_json_at_depth_nested(if_true, depth + 1)?
            } else {
                MaterialCondition::from_json_at_depth(if_true, depth + 1)?
            };
            MaterialRule::Condition {
                if_true: condition,
                then_run: Box::new(decode_standalone_rule(
                    required(&object, "then_run")?,
                    depth + 1,
                    nodes,
                    blocks,
                    conditions,
                    registry,
                    allow_nbt,
                )?),
            }
        }
        "minecraft:ore_vein" => {
            return Err(DecodeError::Field("material rule library is unavailable"));
        }
        other => {
            let value: serde_json::Value = serde_json::from_str(raw.get())?;
            let scope =
                super::mod_types::MaterialDecodeScope::standalone(blocks, conditions, registry)
                    .with_depth(depth + 1);
            super::mod_types::decode_mod_rule(other, &value, &scope)?
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sunrise_core::{
        position::BlockPos,
        random::{LegacyRandom, RandomSource},
    };
    use {
        crate::{
            DATA_VERSION,
            registry::BlockRegistry,
            worldgen::{
                anchor::WorldGenerationContext,
                material_condition::{MaterialConditions, MaterialSurfaceQueries},
            },
        },
        sunrise_core::nbt::Tag,
    };
    struct Surface;
    impl MaterialSurfaceQueries for Surface {
        fn surface_depth(&mut self, _: i32, _: i32) -> i32 {
            0
        }
        fn surface_secondary(&mut self, _: i32, _: i32) -> f64 {
            0.0
        }
    }
    #[test]
    fn forward_rule_holders_and_invalid_graphs_are_atomic() {
        let registry = BlockRegistry::from_nbt(&Tag::compound([
            ("DataVersion", Tag::Int(DATA_VERSION)),
            (
                "states",
                Tag::List(vec![Tag::compound([(
                    "id",
                    Tag::String("minecraft:stone".into()),
                )])]),
            ),
            (
                "defaults",
                Tag::compound([("minecraft:stone", Tag::Int(0))]),
            ),
        ]))
        .unwrap();
        let blocks = BlockStateJsonCodec::new(&registry, BTreeSet::new()).unwrap();
        let conditions = MaterialConditionRegistry::default();
        let definitions = BTreeMap::from([
            (
                "sunrise:a".to_owned(),
                r#"{"type":"condition","if_true":{"type":"hole"},"then_run":"sunrise:z"}"#
                    .to_owned(),
            ),
            (
                "sunrise:z".to_owned(),
                r#"{"type":"block","result_state":"stone"}"#.to_owned(),
            ),
        ]);
        let load = |definitions: &BTreeMap<String, String>| {
            MaterialRuleLibrary::from_json(
                definitions,
                &conditions,
                &blocks,
                DensityRegistry::from_json(&BTreeMap::new(), &BTreeMap::new()).unwrap(),
                0,
                false,
            )
        };
        let mut valid = load(&definitions).unwrap();
        for bad in [
            r#"{"type":"condition","if_true":{"type":"hole"},"then_run":"sunrise:a"}"#,
            r#"{"type":"condition","if_true":{"type":"hole"},"then_run":"sunrise:missing"}"#,
            r#""sunrise:z""#,
            r#"{"type":"ore_vein","ore_block":"stone","raw_ore_block":"stone","filler_block":"stone","raw_ore_chance":0.1,"density":"sunrise:missing","richness":0,"filler_gap":0}"#,
        ] {
            let mut invalid = definitions.clone();
            invalid.insert("sunrise:z".to_owned(), bad.to_owned());
            assert!(load(&invalid).is_err());
        }
        let mut duplicate = definitions;
        duplicate.insert("z".to_owned(), r#"{"type":"bandlands"}"#.to_owned());
        duplicate.insert(
            "minecraft:z".to_owned(),
            r#"{"type":"bandlands"}"#.to_owned(),
        );
        assert!(load(&duplicate).is_err());
        assert_eq!(
            valid.names().collect::<Vec<_>>(),
            vec!["sunrise:a", "sunrise:z"]
        );
        let mut random = LegacyRandom::new(0);
        let mut worker = MaterialConditions::<LegacyRandom, _>::new(
            WorldGenerationContext::new(-64, 384, 63),
            random.fork_positional(),
            Surface,
        );
        let index = worker.add_rule(valid.rule("sunrise:a").unwrap()).unwrap();
        assert_eq!(
            worker.try_apply(index, BlockPos::new(0, 64, 0)).unwrap(),
            Some(BlockStateId(0))
        );
    }
}
