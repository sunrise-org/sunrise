//! The game's shared read-only tables: `Resources` (blocks, items, recipes, mob types, biomes),
//! `PackResources`.
use super::*;
use sunrise_level::chunk_streamer::ChunkWorkerContext;

/// A world's effective item defaults, which its data packs layered over the startup ones.
#[derive(Clone)]
pub(in crate::game) struct WorldItems {
    data: Arc<sunrise_world::item_defaults::ItemData>,
    items: Arc<Items>,
}

impl Resources {
    /// These resources with `overrides` over the startup item defaults, never over a previous
    /// world's: no overrides gives back the startup tables themselves.
    pub fn with_item_overrides(
        self: &Arc<Self>,
        overrides: &sunrise_world::item_defaults::DefaultOverrides,
    ) -> Result<Arc<Self>> {
        if overrides.is_empty() {
            return Ok(self.startup());
        }
        let rest = self
            .rest
            .get()
            .ok_or("item default overrides need the loaded item table")?;
        let data = self.core.item_data.with_overrides(overrides)?;
        data.prototypes()?;
        let items = rest
            .items
            .with_item_defaults(data.defaults(), overrides.keys().map(String::as_str))?;
        Ok(Arc::new(Self {
            core: Arc::clone(&self.core),
            rest: Arc::clone(&self.rest),
            world_items: Some(WorldItems {
                data: Arc::new(data),
                items: Arc::new(items),
            }),
        }))
    }
    /// These resources as they were loaded, without a world's item defaults.
    pub fn startup(self: &Arc<Self>) -> Arc<Self> {
        if self.world_items.is_none() {
            return Arc::clone(self);
        }
        Arc::new(Self {
            core: Arc::clone(&self.core),
            rest: Arc::clone(&self.rest),
            world_items: None,
        })
    }
    /// The item defaults and load metadata in effect.
    pub fn item_data(&self) -> &Arc<sunrise_world::item_defaults::ItemData> {
        self.world_items
            .as_ref()
            .map_or(&self.core.item_data, |world| &world.data)
    }
    pub fn rest(&self) -> &WorldRest {
        self.rest
            .get()
            .expect("world resources joined before entry")
    }
    pub fn facts(&self) -> &BlockFacts {
        &self.core.facts
    }
    pub fn shared_facts(&self) -> Arc<BlockFacts> {
        self.core.facts.clone()
    }
    pub fn item_defaults(&self) -> &sunrise_world::item_defaults::ItemDefaults {
        self.item_data().defaults()
    }
    pub fn items(&self) -> &Items {
        self.world_items
            .as_ref()
            .map_or_else(|| &self.rest().items, |world| &world.items)
    }
    pub fn shared_items(&self) -> Arc<Items> {
        self.world_items
            .as_ref()
            .map_or_else(|| &self.rest().items, |world| &world.items)
            .clone()
    }
    pub fn recipes(&self) -> &Recipes {
        &self.rest().recipes
    }
    pub fn transformers(&self) -> Arc<sunrise_sim::block_transform::Transformers> {
        self.rest()
            .transformers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
    /// Publish the open world's `block_transformer` registry, replacing the last world's.
    pub fn set_transformers(&self, transformers: Arc<sunrise_sim::block_transform::Transformers>) {
        *self
            .rest()
            .transformers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = transformers;
    }
    pub fn biomes(&self) -> &Arc<Biomes> {
        &self.core.biomes
    }
    pub fn environment(&self) -> &Environment {
        &self.core.environment
    }
    /// The environment of a dimension type id; a type with no table of its own gets the overworld's.
    pub fn environment_of(&self, dimension_type: &str) -> &Environment {
        match dimension_type {
            "minecraft:the_nether" => self.nether_environment(),
            "minecraft:the_end" => self.end_environment(),
            _ => self.environment(),
        }
    }
    pub fn mob_types(&self) -> &HashMap<String, Arc<MobType>> {
        &self.rest().mob_types
    }
    /// The player's, the armor stand's and the dragon's registry keys, resolved with these
    /// resources.
    pub fn living_type_keys(&self) -> sunrise_sim::health::LivingTypeKeys {
        self.rest().living_type_keys
    }
    pub fn mob_data(&self) -> &sunrise_sim::mobs::MobData {
        &self.rest().mob_data
    }
    pub fn providers(&self) -> &Providers {
        &self.rest().providers
    }
    pub fn test_environments(&self) -> &HashMap<String, crate::test_environments::Environment> {
        &self.rest().test_environments
    }
    pub fn test_instances(&self) -> &HashMap<String, crate::test_instances::TestDef> {
        &self.rest().test_instances
    }
    pub fn nether_environment(&self) -> &Environment {
        &self.rest().nether_environment
    }
    pub(in crate::game) fn end_environment(&self) -> &Environment {
        &self.rest().end_environment
    }
    pub fn behaviours(&self) -> &Behaviours {
        &self.rest().behaviours
    }
    pub fn collision(&self) -> &BlockCollisionRegistry<'static> {
        &self.core.collision
    }
    pub(in crate::game) fn suffocation(
        &self,
    ) -> &sunrise_world::suffocation::SuffocationRegistry<'static> {
        &self.core.suffocation
    }
    pub fn motion(&self) -> &MotionResources {
        &self.core.motion
    }
    /// The prepared vanilla variant tables for families on `REGISTRY_KINDS`.
    pub fn variants(&self) -> &sunrise_sim::mobs::variants::VariantTables {
        &self.core.variants
    }
    pub fn threads(&self) -> usize {
        self.core.threads
    }
    pub fn stations(&self) -> &sunrise_sim::stations::StationData {
        &self.rest().stations
    }
}

pub struct PackParts {
    pub assets: Arc<Assets>,
    pub biomes: Arc<Biomes>,
    pub light: Arc<LightTables>,
    pub item_models: Arc<sunrise_assets::item_model::ItemModels>,
    pub item_ids: Arc<HashMap<String, i32>>,
}

impl CommonGame<'_> {
    /// Play with `res`, whose item defaults the stack models and names follow.
    pub fn install_resources(&mut self, res: Arc<Resources>) {
        res.item_data().defaults().install_stack_ceilings();
        self.pack.bind_item_defaults(res.item_data());
        self.res = res;
    }
}

impl PackResources {
    /// Read the items' default components from `item_data`.
    pub fn bind_item_defaults(&mut self, item_data: &sunrise_world::item_defaults::ItemData) {
        let prototypes = item_data
            .prototypes()
            .expect("checked when these defaults were loaded");
        if Arc::ptr_eq(prototypes, &self.item_models.prototypes) {
            return;
        }
        if let Some(names) = self.names.rebound_item_names(prototypes) {
            self.names = Arc::new(names);
        }
        self.item_models = Arc::new(sunrise_assets::item_model::ItemModels {
            definitions: self.item_models.definitions.clone(),
            prototypes: Arc::clone(prototypes),
        });
    }

    pub fn chunk_context_with(&self, biomes: Arc<Biomes>) -> Arc<ChunkWorkerContext> {
        let old = &self.chunk_context;
        if Arc::ptr_eq(&old.biomes, &biomes) {
            return old.clone();
        }
        Arc::new(ChunkWorkerContext {
            assets: old.assets.clone(),
            biomes,
            light: old.light.clone(),
        })
    }

    pub fn assemble(
        root: &sunrise_assets::resource_source::ResourceRoot,
        parts: PackParts,
    ) -> Result<Self> {
        let PackParts {
            assets,
            biomes,
            light,
            item_models,
            item_ids,
        } = parts;
        let names =
            Names::load(root.source()).with_item_names(&item_models.prototypes, assets.registry);
        Ok(Self {
            chunk_context: Arc::new(ChunkWorkerContext {
                assets: assets.clone(),
                biomes,
                light,
            }),
            block_registries: native_block_states::block_registries(assets.registry),
            assets,
            source: root.source().clone(),
            data_source: root.data().clone(),
            data_changes: root.data_changes().clone(),
            additional_data: Arc::from([]),
            mod_layers: root.mod_layers().clone(),
            names: Arc::new(names),
            item_models,
            item_ids,
        })
    }

    pub(in crate::game) fn item_registry_id(&self, item: &str) -> Option<u32> {
        sunrise_sim::item_models::item_registry_id(&self.item_ids, item)
    }
}
