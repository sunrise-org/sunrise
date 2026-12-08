//! The server's loot operands: generation sources, level reads, entity projections and the disjoint splitter.

use crate::game::ServerGame;
use crate::game::server_side::ServerTurn;
use crate::game::server_side::levels::LevelId;
use crate::game::server_side::player_resolve::PlayerView;
use mod_api::__private::entity_types as vt;
use mod_api::EntityId;
use std::cell::OnceCell;
use std::sync::{Arc, Mutex, OnceLock};
use sunrise_core::biome::{BiomeZoom, obfuscate_seed};
use sunrise_core::equipment_slot::EquipmentSlot;
use sunrise_core::fast_hash::FxHashMap;
use sunrise_core::geometry::Vec3;
use sunrise_core::identifier::Identifier;
use sunrise_core::nbt::{Compound, Tag};
use sunrise_core::position::BlockPos;
use sunrise_game_data::tags::TagGeneration;
use sunrise_gameplay_common::game::advancements_common::TagSources;
use sunrise_gameplay_common::game::container_loot_level::OwnedNbt;
use sunrise_gameplay_common::game::global_loot_modifiers::root_caps_with;
use sunrise_gameplay_common::game::location_world::{LevelLocation, LocationRefs};
use sunrise_gameplay_common::game::scoreboard_common::ScoreState;
use sunrise_gameplay_common::game::weather::loot_weather;
use sunrise_gameplay_common::game::{CommonGame, CommonLevel, Dim, WorldTables};
use sunrise_items::LootCandidate;
use sunrise_items::equipment::{BODY, SADDLE};
use sunrise_items::items::{ItemStack, Items};
use sunrise_items::loot_caps::{ItemCaps, ItemRegistries, SequencePool, stack_candidate};
use sunrise_items::random_sequences::RandomSequences;
use sunrise_level::biome::Biomes;
use sunrise_level::dyes::DYE_NAMES;
use sunrise_level::effects::PlayerEffects;
use sunrise_level::loot_caps::{
    LevelLootEffects, LevelLootReads, LootBiomeSource, LootBlockSource, LootEnvSource,
    LootLocationSource, LootMapSource, LootScoreSource, LootSmeltingSource, LootStorageSource,
    LootStructureSearch,
};
use sunrise_level::world::World;
use sunrise_sim::crafting::Recipes;
use sunrise_sim::mobs::ai::brain_target;
use sunrise_sim::mobs::variants::VariantTables;
use sunrise_sim::mobs::{Mob, Species, Who, drops, raider};
use sunrise_sim::store::base::{
    EntityBase, EntityPose, SHARED_FLAG_SPRINTING, SHARED_FLAG_SWIMMING,
};
use sunrise_sim::store::key::EntityKey;
use sunrise_sim::store::occupant::ServerOccupant;
use sunrise_world::loot::access::{
    BlockFacts, BlockPropertyKind, ClockValues, EffectFacts, EntityFlagFacts, EntityKindFacts,
    EnvAttr, EnvValue, HolderSetRef, LevelFacts, LootBlockDefinition, LootEffectsRead,
    LootEntityFacts, LootEntityReads, LootError, LootNbtRead, LootSlotSource, MapId, MapSpec,
    SlotRange, WeatherFacts,
};
use sunrise_world::loot::bind::{GenerationSources, LootGeneration, LootRegistry};
use sunrise_world::loot::global_modifiers::GlobalLootModifiers;
use sunrise_world::loot::kinds::RegistryKind;
use sunrise_world::loot::{LootStackAccess, copy::StorageData};
use sunrise_world::native_load_context::LoopContext;
use sunrise_world::registry::{BlockRegistry, BlockStateId};
use sunrise_world::rows::{BlockRow, EntityTypeRow, RegistryRows, RowRegistry};

/// `GenerationSources` over one tag generation, with the mods' loot codecs when the caller binds rules that name them.
pub(in crate::game) struct ServerGenerationSources<'a> {
    tags: &'a TagGeneration,
    registry: Option<&'a dyn LootRegistry>,
}

pub(in crate::game) fn generation_sources(tags: &TagGeneration) -> ServerGenerationSources<'_> {
    ServerGenerationSources {
        tags,
        registry: None,
    }
}

impl<'a> ServerGenerationSources<'a> {
    #[must_use]
    #[allow(dead_code)]
    pub(in crate::game) fn with_registry(mut self, registry: &'a dyn LootRegistry) -> Self {
        self.registry = Some(registry);
        self
    }
}

const PARAM_SETS: [&str; 30] = [
    "empty",
    "chest",
    "fishing",
    "command",
    "command_compute_default",
    "command_compute_position",
    "command_slot_source",
    "command_compute_entity",
    "selector",
    "equipment",
    "gift",
    "villager_trade",
    "entity",
    "archaeology",
    "vault",
    "shearing",
    "advancement_location",
    "barter",
    "advancement_reward",
    "advancement_entity",
    "block_use",
    "block",
    "entity_interact",
    "block_interact",
    "container_process",
    "enchanted_damage",
    "enchanted_item",
    "enchanted_location",
    "enchanted_entity",
    "hit_block",
];

impl GenerationSources for ServerGenerationSources<'_> {
    fn rows(&self) -> &dyn RegistryRows {
        self.tags
    }

    fn has_entry(&self, _registry: RegistryKind, _id: &Identifier) -> bool {
        false
    }

    fn has_tag(&self, _registry: RegistryKind, _tag: &Identifier) -> bool {
        false
    }

    fn has_row_tag(&self, registry: RowRegistry, tag: &Identifier) -> bool {
        let Some(map) = self.tags.rows().map(registry) else {
            return false;
        };
        (0..map.len() as u32).any(|row| self.tags.named(registry, tag, row))
    }

    fn has_param_set(&self, id: &Identifier) -> bool {
        id.namespace() == "minecraft" && PARAM_SETS.contains(&id.path())
    }

    fn registered(&self) -> Option<&dyn LootRegistry> {
        self.registry
    }
}

/// Owned `GenerationSources` over an `Arc<TagGeneration>`, for background sync-data loaders.
pub(in crate::game) struct OwnedGenerationSources(pub(in crate::game) Arc<TagGeneration>);

pub(in crate::game) fn owned_generation_sources(
    tags: Arc<TagGeneration>,
) -> Arc<dyn GenerationSources + Send + Sync> {
    Arc::new(OwnedGenerationSources(tags))
}

impl GenerationSources for OwnedGenerationSources {
    fn rows(&self) -> &dyn RegistryRows {
        &*self.0
    }

    fn has_entry(&self, _registry: RegistryKind, _id: &Identifier) -> bool {
        false
    }

    fn has_tag(&self, _registry: RegistryKind, _tag: &Identifier) -> bool {
        false
    }

    fn has_row_tag(&self, registry: RowRegistry, tag: &Identifier) -> bool {
        generation_sources(&self.0).has_row_tag(registry, tag)
    }

    fn has_param_set(&self, id: &Identifier) -> bool {
        id.namespace() == "minecraft" && PARAM_SETS.contains(&id.path())
    }

    fn registered(&self) -> Option<&dyn LootRegistry> {
        None
    }
}

enum PropertyShape {
    Boolean,
    Integer { min: i32, max: i32 },
    Enum(Box<[&'static str]>),
}

/// One registry state's `StateDefinition` and serialized property values, built once per state and kept for the registry's life.
struct StateDefinition {
    id: Identifier,
    values: Box<[(&'static str, &'static str)]>,
    shapes: Box<[(&'static str, PropertyShape)]>,
}

impl LootBlockDefinition for StateDefinition {
    fn id(&self) -> &Identifier {
        &self.id
    }

    fn property(&self, name: &str) -> Option<BlockPropertyKind<'_>> {
        let (_, shape) = self.shapes.iter().find(|(key, _)| *key == name)?;
        Some(match shape {
            PropertyShape::Boolean => BlockPropertyKind::Boolean,
            PropertyShape::Integer { min, max } => BlockPropertyKind::Integer {
                min: *min,
                max: *max,
            },
            PropertyShape::Enum(values) => BlockPropertyKind::Enum { values },
        })
    }
}

fn shape_of(values: &[&'static str]) -> PropertyShape {
    if values == ["true", "false"] {
        return PropertyShape::Boolean;
    }
    let numbers: Option<Vec<i32>> = values.iter().map(|value| value.parse().ok()).collect();
    match numbers {
        Some(numbers) if !numbers.is_empty() => PropertyShape::Integer {
            min: numbers.iter().copied().min().unwrap_or_default(),
            max: numbers.iter().copied().max().unwrap_or_default(),
        },
        _ => PropertyShape::Enum(values.into()),
    }
}

fn build_definition(registry: &'static BlockRegistry, id: BlockStateId) -> StateDefinition {
    let state = registry
        .state(id)
        .expect("a world block state is in the block registry");
    let values: Box<[(&'static str, &'static str)]> = state
        .properties
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    let shapes = values
        .iter()
        .map(|(key, _)| (*key, shape_of(&registry.property_values(&state.name, key))))
        .collect();
    StateDefinition {
        id: Identifier::parse(&state.name).expect("a registry block name is an identifier"),
        values,
        shapes,
    }
}

type DefinitionCache = Mutex<FxHashMap<(usize, u32), &'static StateDefinition>>;

fn state_definition(
    registry: &'static BlockRegistry,
    id: BlockStateId,
) -> &'static StateDefinition {
    static CACHE: OnceLock<DefinitionCache> = OnceLock::new();
    let key = (std::ptr::from_ref(registry) as usize, id.0);
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(&hit) = cache.get(&key) {
        return hit;
    }
    let built: &'static StateDefinition = Box::leak(Box::new(build_definition(registry, id)));
    cache.insert(key, built);
    built
}

struct StoredCompound(Compound);

impl LootNbtRead for StoredCompound {
    fn compound(&self) -> &Compound {
        &self.0
    }
}

/// The shared level reads of a loot roll over the level's world and the game's tables; none of them reaches `world.random`.
pub(in crate::game) struct ServerLootSources<'a> {
    world: &'a World,
    registry: &'static BlockRegistry,
    biomes: &'a Biomes,
    zoom: BiomeZoom,
    tags: &'a TagGeneration,
    generation: &'a LootGeneration,
    scores: &'a ScoreState,
    stored: OnceCell<FxHashMap<String, StoredCompound>>, // LOOKUP
    location: Option<LevelLocation<'a>>,
    smelting: Option<ServerSmelting<'a>>,
}

/// `FurnaceSmeltFunction`'s `RecipeType.SMELTING` lookup over the world's recipes.
pub(in crate::game) struct ServerSmelting<'a> {
    pub recipes: &'a Recipes,
    pub context: &'a LoopContext,
}

impl LootSmeltingSource for ServerSmelting<'_> {
    fn smelting_result(
        &self,
        input: &dyn LootStackAccess,
    ) -> Result<Option<(Identifier, i32)>, LootError> {
        let stack = ItemStack {
            item: input.item_id().into(),
            count: 1,
            damage: 0,
            extra: None,
        };
        let Some(recipe) = self
            .recipes
            .cook(self.context, "minecraft:smelting", &stack)
        else {
            return Ok(None);
        };
        let id = Identifier::parse(&recipe.result.item).map_err(|error| {
            LootError::Effect(format!("furnace_smelt: smelting result id: {error:?}"))
        })?;
        Ok(Some((id, recipe.result.count as i32)))
    }
}

impl<'a> ServerLootSources<'a> {
    pub(in crate::game) fn new(
        common: &'a CommonGame<'_>,
        level: &'a CommonLevel,
        tags: &'a TagGeneration,
        generation: &'a LootGeneration,
    ) -> Self {
        let biomes: &Biomes = match &common.world_biomes {
            Some(biomes) => biomes,
            None => common.res.biomes(),
        };
        Self {
            world: &level.world,
            registry: common.pack.assets.registry,
            biomes,
            zoom: BiomeZoom::new(obfuscate_seed(common.level.seed)),
            tags,
            generation,
            scores: &common.score,
            stored: OnceCell::new(),
            location: None,
            smelting: None,
        }
    }

    /// Adds the level's `LocationPredicate` view and the smelting recipes the reads answer from.
    #[must_use]
    pub(in crate::game) fn with_level(
        mut self,
        location: LevelLocation<'a>,
        smelting: ServerSmelting<'a>,
    ) -> Self {
        self.location = Some(location);
        self.smelting = Some(smelting);
        self
    }

    /// `LootLevelReads` over these sources, the level's facts and its clocks.
    pub(in crate::game) fn reads<'s>(
        &'s self,
        level: LevelFacts<'s>,
        clocks: &'s ClockValues,
        weather: WeatherFacts,
    ) -> LevelLootReads<'s> {
        LevelLootReads {
            level,
            clocks,
            weather,
            blocks: self,
            biomes: self,
            env: self,
            storage: self,
            scores: self,
            smelting: self
                .smelting
                .as_ref()
                .map(|smelting| smelting as &dyn LootSmeltingSource),
            locations: self
                .location
                .is_some()
                .then_some(self as &dyn LootLocationSource),
        }
    }
}

impl LootLocationSource for ServerLootSources<'_> {
    fn location_matches(&self, predicate: &serde_json::Value, at: Vec3) -> Result<bool, LootError> {
        let Some(location) = &self.location else {
            return Err(LootError::Effect("location_matches is not supplied".into()));
        };
        Ok(sunrise_sim::advancements::location(
            predicate,
            [at.x, at.y, at.z],
            location,
        ))
    }
}

/// `Level.isRaining` and `isThundering` as `LootContext.getLevel` reads them.
pub(in crate::game) fn level_weather(level: &CommonLevel) -> WeatherFacts {
    let shape = &level.world.shape;
    let can_have_weather = shape.sky_light && !shape.has_ceiling && level.dim() != Dim::End;
    let (raining, thundering) = loot_weather(level.world.weather.levels(1.0), can_have_weather);
    WeatherFacts {
        raining,
        thundering,
    }
}

impl LootBlockSource for ServerLootSources<'_> {
    fn block(&self, at: BlockPos) -> BlockFacts<'_> {
        let id = self.world.block(at.x, at.y, at.z);
        let definition = state_definition(self.registry, id);
        BlockFacts {
            // A block outside the bound rows matches no id and no tag.
            block: self
                .tags
                .rows()
                .row(RowRegistry::BLOCK, definition.id.as_str())
                .map_or(BlockRow(u32::MAX), BlockRow),
            properties: &definition.values,
            definition,
            entity: None,
        }
    }
}

impl LootBiomeSource for ServerLootSources<'_> {
    fn biome_in(&self, at: BlockPos, set: HolderSetRef) -> bool {
        let [x, y, z] = self.zoom.quart_at_block(at).map(|quart| quart << 2);
        let id = self
            .world
            .noise_biome(x, y, z)
            .unwrap_or_else(|| self.biomes.id("minecraft:plains"));
        let name = self.biomes.get(id).name.as_str();
        // No biome registry kind admits a bound tag, so a set here is a list of ids.
        self.generation
            .holder_set(set)
            .ids
            .iter()
            .any(|biome| biome.as_str() == name)
    }
}

impl LootEnvSource for ServerLootSources<'_> {
    fn env(&self, attr: EnvAttr, _at: Vec3) -> EnvValue {
        unreachable!("no lookup mints an EnvAttr yet: {attr:?}")
    }
}

impl LootStorageSource for ServerLootSources<'_> {
    fn storage(&self, id: &Identifier) -> Option<&dyn LootNbtRead> {
        let stored = self.stored.get_or_init(|| {
            let snapshot: Arc<StorageData> = self.scores.storage.snapshot();
            snapshot
                .iter()
                .flat_map(|(namespace, paths)| {
                    paths.iter().filter_map(move |(path, tag)| match tag {
                        Tag::Compound(compound) => Some((
                            format!("{namespace}:{path}"),
                            StoredCompound(compound.clone()),
                        )),
                        _ => None,
                    })
                })
                .collect()
        });
        stored
            .get(id.as_str())
            .map(|compound| compound as &dyn LootNbtRead)
    }
}

impl LootScoreSource for ServerLootSources<'_> {
    fn score(&self, holder: &str, objective: &str) -> Option<i32> {
        self.scores
            .board
            .score(holder, objective)
            .map(|score| score.value)
    }
}

/// `findNearestMapStructure` finds nothing here: the server has no structure search a loot roll may call.
pub(in crate::game) struct UnsearchedStructures;

impl LootStructureSearch for UnsearchedStructures {
    fn nearest(
        &mut self,
        _tag: HolderSetRef,
        _from: BlockPos,
        _radius: i32,
        _skip_known: bool,
    ) -> Option<BlockPos> {
        None
    }
}

/// A filled map cannot be made inside a loot roll, so the function fails loudly.
pub(in crate::game) struct UnmappedLoot;

impl LootMapSource for UnmappedLoot {
    fn create(&mut self, _spec: MapSpec) -> Result<MapId, LootError> {
        Err(LootError::Effect(
            "exploration_map: no map source in a server loot roll".into(),
        ))
    }
}

/// The mutating half of a loot roll; it borrows no level state, so it stays disjoint from the sources.
pub(in crate::game) struct ServerLootEffects {
    pub structures: UnsearchedStructures,
    pub maps: UnmappedLoot,
}

impl ServerLootEffects {
    pub(in crate::game) const fn new() -> Self {
        Self {
            structures: UnsearchedStructures,
            maps: UnmappedLoot,
        }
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

macro_rules! quiet_entity_reads {
    () => {
        fn kind_facts(&self) -> EntityKindFacts<'_> {
            EntityKindFacts::default()
        }
        fn equipment(&self, _slot: EquipmentSlot) -> Option<&dyn LootStackAccess> {
            None
        }
        fn effects(&self) -> &dyn LootEffectsRead {
            &Quiet
        }
        fn vehicle(&self) -> Option<LootEntityFacts<'_>> {
            None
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
    };
}

/// Entity reads that answer nothing beyond the basic facts, for callers that hold no scoreboard.
pub(in crate::game) struct EmptyEntityReads;

impl LootEntityReads for EmptyEntityReads {
    quiet_entity_reads!();

    fn team(&self) -> Option<&str> {
        None
    }

    fn score(&self, _objective: &str) -> Option<i32> {
        None
    }
}

/// The team and scores one score holder's name carries on the scoreboard.
struct HolderScores<'a> {
    scores: &'a ScoreState,
    name: String,
}

impl HolderScores<'_> {
    fn team(&self) -> Option<&str> {
        self.scores
            .board
            .players_team(&self.name)
            .map(|team| team.name.as_str())
    }

    fn score(&self, objective: &str) -> Option<i32> {
        self.scores
            .board
            .score(&self.name, objective)
            .map(|score| score.value)
    }
}

/// `SlotRanges` ids of `Player.getSlot`: inventory, hands, armour, body and saddle, ender chest, cursor and crafting grid.
const PLAYER_SLOT_RANGES: [(i32, usize); 7] = [
    (0, 36),
    (98, 2),
    (100, 4),
    (105, 2),
    (200, 27),
    (499, 1),
    (500, 4),
];
const PLAYER_SLOT_COUNT: usize = 76;

fn player_slot_index(slot: i32) -> Option<usize> {
    let mut base = 0;
    for (first, count) in PLAYER_SLOT_RANGES {
        if let Some(offset) = slot
            .checked_sub(first)
            .and_then(|offset| usize::try_from(offset).ok())
            .filter(|offset| *offset < count)
        {
            return Some(base + offset);
        }
        base += count;
    }
    None
}

fn player_slot_ids() -> impl Iterator<Item = i32> {
    PLAYER_SLOT_RANGES
        .into_iter()
        .flat_map(|(first, count)| (first..).take(count))
}

/// `LivingEntity.getSlot`'s id of an equipment slot.
const fn equipment_slot_id(slot: EquipmentSlot) -> i32 {
    match slot {
        EquipmentSlot::MainHand => 98,
        EquipmentSlot::OffHand => 99,
        EquipmentSlot::Feet => 100,
        EquipmentSlot::Legs => 101,
        EquipmentSlot::Chest => 102,
        EquipmentSlot::Head => 103,
        EquipmentSlot::Body => 105,
        EquipmentSlot::Saddle => 106,
    }
}

fn slot_equipment(slot: i32) -> Option<EquipmentSlot> {
    EquipmentSlot::ALL
        .into_iter()
        .find(|equipment| equipment_slot_id(*equipment) == slot)
}

fn kept_stack(stack: &&ItemStack) -> bool {
    stack.count > 0 && &*stack.item != "minecraft:air"
}

/// The stack `Player.getSlot(slot)` reads on the record `player`.
fn player_slot_stack<'a>(player: &PlayerView<'a>, slot: i32) -> Option<&'a ItemStack> {
    let parts = player.items();
    let items = parts.items;
    let index = |first: i32| usize::try_from(slot - first).ok();
    match slot {
        0..=35 => items.inventory.get(index(0)?)?.as_ref(),
        98 => parts.main_hand(),
        99 => items.offhand.as_ref(),
        100..=103 => items.armor[index(100).map(|feet| 3 - feet)?].as_ref(),
        105 => items.equipment[BODY].as_ref(),
        106 => items.equipment[SADDLE].as_ref(),
        200..=226 => parts.ender.get(index(200)?)?.as_ref(),
        499 => items.carried.as_ref(),
        500..=503 => parts.craft2[index(500)?].as_ref(),
        _ => None,
    }
    .filter(kept_stack)
}

/// `MobEffectInstance` of `id` on a player's effects, whose vanilla ids carry no namespace.
fn player_effect(effects: &PlayerEffects, id: &Identifier) -> Option<EffectFacts> {
    let key = if id.namespace() == "minecraft" {
        id.path()
    } else {
        id.as_str()
    };
    effects.get(key).map(|effect| EffectFacts {
        amplifier: effect.amplifier,
        duration: effect.duration,
        ambient: effect.ambient,
        visible: effect.visible,
    })
}

/// `ResolvableProfile.createResolved(player.getGameProfile())` as the `minecraft:profile` component encodes it.
fn profile_tag(name: &str, uuid: u128) -> Tag {
    Tag::compound([
        ("name", Tag::String(name.into())),
        (
            "id",
            Tag::IntArray(vec![
                (uuid >> 96) as i32,
                (uuid >> 64) as i32,
                (uuid >> 32) as i32,
                uuid as i32,
            ]),
        ),
        ("properties", Tag::List(Vec::new())),
    ])
}

fn player_profile(player: &PlayerView<'_>) -> Option<Tag> {
    let identity = player.records.identity(player.key())?;
    Some(profile_tag(&identity.name, identity.uuid))
}

type SlotCache = OnceCell<Box<[OnceCell<Option<LootCandidate>>]>>;

fn cached_slot(
    cache: &SlotCache,
    index: usize,
    fill: impl FnOnce() -> Option<LootCandidate>,
) -> Option<&dyn LootStackAccess> {
    cache.get_or_init(|| (0..PLAYER_SLOT_COUNT).map(|_| OnceCell::new()).collect())[index]
        .get_or_init(fill)
        .as_ref()
        .map(|candidate| candidate as &dyn LootStackAccess)
}

/// What every store entity projection of one roll reads: the level, the tag rows, the scoreboard and the variant tables.
#[derive(Clone, Copy)]
pub(in crate::game) struct EntityReadScope<'a> {
    pub level: &'a CommonLevel,
    pub tags: &'a TagGeneration,
    pub scores: &'a ScoreState,
    pub variants: &'a VariantTables,
}

/// `LootEntityFacts` of one live store entity, projected from its `EntityBase` and body; the scoreboard holder is its UUID text.
pub(in crate::game) struct StoreEntityReads<'a> {
    scope: EntityReadScope<'a>,
    key: EntityKey,
    base: &'a EntityBase,
    mob: Option<&'a Mob>,
    row: EntityTypeRow,
    baby: bool,
    holder: HolderScores<'a>,
    gear: [OnceCell<Option<LootCandidate>>; EquipmentSlot::ALL.len()],
    vehicle: OnceCell<Option<Box<StoreEntityReads<'a>>>>,
    passenger: OnceCell<Option<Box<StoreEntityReads<'a>>>>,
    targeted: OnceCell<Option<Box<StoreEntityReads<'a>>>>,
    nbt: Option<OwnedNbt>,
}

impl<'a> StoreEntityReads<'a> {
    /// `None` when `key` is not a live entity of the store or its type has no row in `tags`.
    pub(in crate::game) fn new(
        scope: EntityReadScope<'a>,
        key: EntityKey,
        baby: bool,
    ) -> Option<Self> {
        let base = scope
            .level
            .store
            .base(key)
            .filter(|base| !base.is_removed())?;
        Some(Self {
            scope,
            key,
            base,
            mob: scope.level.bodies.mobs.get(key),
            row: scope.tags.entity_row(base.kind)?,
            baby,
            holder: HolderScores {
                scores: scope.scores,
                name: sunrise_protocol::crypto::uuid_string(base.uuid_u128()),
            },
            gear: std::array::from_fn(|_| OnceCell::new()),
            vehicle: OnceCell::new(),
            passenger: OnceCell::new(),
            targeted: OnceCell::new(),
            nbt: None,
        })
    }

    /// The entity's `saveWithoutId`, captured by a caller that may encode it before the roll.
    #[must_use]
    #[allow(dead_code)]
    pub(in crate::game) fn with_nbt(mut self, nbt: Compound) -> Self {
        self.nbt = Some(OwnedNbt(nbt));
        self
    }

    fn related(&self, occupant: Option<ServerOccupant>) -> Option<Box<Self>> {
        let key = occupant?.entity_key()?;
        let baby = self
            .scope
            .level
            .bodies
            .mobs
            .get(key)
            .is_some_and(|mob| mob.is_baby());
        Self::new(self.scope, key, baby).map(Box::new)
    }

    pub(in crate::game) fn facts(&self) -> LootEntityFacts<'_> {
        let base = self.base;
        LootEntityFacts {
            row: self.row,
            uuid: base.uuid,
            pos: base.position(),
            flags: EntityFlagFacts {
                on_fire: base.fire_ticks > 0,
                crouching: base.synced().pose == EntityPose::Crouching,
                sprinting: base.synced().shared_flag(SHARED_FLAG_SPRINTING),
                swimming: base.synced().shared_flag(SHARED_FLAG_SWIMMING),
                baby: self.baby,
            },
            lazy: self,
        }
    }
}

impl LootEffectsRead for StoreEntityReads<'_> {
    fn effect(&self, id: &Identifier) -> Option<EffectFacts> {
        let extra = &self.mob?.extra;
        let effect = extra
            .effects
            .iter()
            .find(|effect| effect.id == id.as_str())?;
        Some(EffectFacts {
            amplifier: effect.amplifier,
            duration: effect.duration,
            ambient: extra.ambient_effects.contains(&effect.id),
            visible: !extra.hidden_effects.contains(&effect.id),
        })
    }
}

impl LootSlotSource for StoreEntityReads<'_> {
    fn stack(&self, slot: i32) -> Option<&dyn LootStackAccess> {
        self.equipment(slot_equipment(slot)?)
    }
}

impl LootEntityReads for StoreEntityReads<'_> {
    fn kind_facts(&self) -> EntityKindFacts<'_> {
        let living = self.mob.is_some()
            || self.scope.level.bodies.armor_stands.get(self.key).is_some()
            || self.scope.level.bodies.dragons.get(self.key).is_some();
        let Some(mob) = self.mob else {
            return EntityKindFacts {
                living,
                ..EntityKindFacts::default()
            };
        };
        let species = mob.species();
        let variants = self.scope.variants;
        EntityKindFacts {
            living,
            cube_size: matches!(
                species,
                Species::Slime | Species::MagmaCube | Species::SulfurCube
            )
            .then(|| mob.extra.size.max(1)),
            sheep: (species == Species::Sheep).then(|| {
                (
                    DYE_NAMES[usize::from(mob.extra.color) & 15],
                    mob.extra.sheared,
                )
            }),
            captain: raider::is_raider(species).then(|| raider::is_captain(mob)),
            frog_variant: (species == Species::Frog)
                .then(|| {
                    mob.frog_variant(&variants.frog)
                        .and_then(|variant| variants.frog.id(variant))
                })
                .flatten(),
            chicken_variant: (species == Species::Chicken)
                .then(|| {
                    mob.chicken_variant(&variants.chicken)
                        .and_then(|variant| variants.chicken.id(variant))
                })
                .flatten(),
            powered: species == Species::Creeper && mob.extra.charged,
        }
    }

    fn equipment(&self, slot: EquipmentSlot) -> Option<&dyn LootStackAccess> {
        let mob = self.mob?;
        self.gear[slot as usize]
            .get_or_init(|| drops::slot_item(mob, drops::SLOTS[slot as usize]).map(stack_candidate))
            .as_ref()
            .map(|candidate| candidate as &dyn LootStackAccess)
    }

    fn effects(&self) -> &dyn LootEffectsRead {
        self
    }

    fn vehicle(&self) -> Option<LootEntityFacts<'_>> {
        self.vehicle
            .get_or_init(|| {
                let riding = self.scope.level.store.riding();
                self.related(riding.vehicle_of(ServerOccupant::Entity(self.key)))
            })
            .as_deref()
            .map(StoreEntityReads::facts)
    }

    fn passenger(&self) -> Option<LootEntityFacts<'_>> {
        self.passenger
            .get_or_init(|| {
                let riding = self.scope.level.store.riding();
                self.related(riding.first_passenger(ServerOccupant::Entity(self.key)))
            })
            .as_deref()
            .map(StoreEntityReads::facts)
    }

    fn targeted(&self) -> Option<LootEntityFacts<'_>> {
        self.targeted
            .get_or_init(|| {
                let mob = self.mob?;
                let Who::Mob(id) = brain_target(mob, self.base).unwrap_or(mob.ai.target)? else {
                    return None;
                };
                self.related(self.scope.level.store.by_id(EntityId::new(id)?))
            })
            .as_deref()
            .map(StoreEntityReads::facts)
    }

    fn nbt(&self) -> Option<&dyn LootNbtRead> {
        self.nbt.as_ref().map(|nbt| nbt as &dyn LootNbtRead)
    }

    fn slots(&self, _range: SlotRange) -> &dyn LootSlotSource {
        self
    }

    fn team(&self) -> Option<&str> {
        self.holder.team()
    }

    fn score(&self, objective: &str) -> Option<i32> {
        self.holder.score(objective)
    }

    fn fishing_hook_in_open_water(&self) -> Option<bool> {
        self.scope
            .level
            .bodies
            .hooks
            .get(self.key)
            .map(|hook| hook.open_water)
    }
}

/// `LootEntityFacts` of one resolved player record, projected by its `PlayerView`; the scoreboard holder is the player's name.
pub(in crate::game) struct PlayerLootReads<'a> {
    player: PlayerView<'a>,
    row: EntityTypeRow,
    holder: HolderScores<'a>,
    slots: SlotCache,
}

impl<'a> PlayerLootReads<'a> {
    /// `None` when `tags` has no entity row for the player type.
    pub(in crate::game) fn new(
        player: PlayerView<'a>,
        tags: &TagGeneration,
        scores: &'a ScoreState,
        holder: &str,
    ) -> Option<Self> {
        Some(Self {
            player,
            row: tags.entity_row(vt::PLAYER)?,
            holder: HolderScores {
                scores,
                name: holder.to_owned(),
            },
            slots: OnceCell::new(),
        })
    }

    pub(in crate::game) fn facts(&self) -> Option<LootEntityFacts<'_>> {
        self.player.loot_entity_facts(self.row, self)
    }
}

impl LootEffectsRead for PlayerLootReads<'_> {
    fn effect(&self, id: &Identifier) -> Option<EffectFacts> {
        player_effect(&self.player.common().potion_effects, id)
    }
}

impl LootSlotSource for PlayerLootReads<'_> {
    fn stack(&self, slot: i32) -> Option<&dyn LootStackAccess> {
        cached_slot(&self.slots, player_slot_index(slot)?, || {
            player_slot_stack(&self.player, slot)
                .cloned()
                .map(stack_candidate)
        })
    }
}

impl LootEntityReads for PlayerLootReads<'_> {
    fn kind_facts(&self) -> EntityKindFacts<'_> {
        EntityKindFacts {
            living: true,
            ..EntityKindFacts::default()
        }
    }

    fn equipment(&self, slot: EquipmentSlot) -> Option<&dyn LootStackAccess> {
        self.stack(equipment_slot_id(slot))
    }

    fn effects(&self) -> &dyn LootEffectsRead {
        self
    }

    fn vehicle(&self) -> Option<LootEntityFacts<'_>> {
        None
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
        self
    }

    fn team(&self) -> Option<&str> {
        self.holder.team()
    }

    fn score(&self, objective: &str) -> Option<i32> {
        self.holder.score(objective)
    }

    fn game_profile(&self) -> Option<Tag> {
        player_profile(&self.player)
    }
}

/// Owned snapshot extracted from RB-5 `PlayerView::loot_entity_facts` before borrowing `&mut RandomSequences`.
#[derive(Clone, Debug)]
pub(in crate::game) struct OwnedPlayerSnapshot {
    pub row: EntityTypeRow,
    pub uuid: [i32; 4],
    pub pos: Vec3,
    pub flags: EntityFlagFacts,
    pub holder: String,
    effects: Vec<(Identifier, EffectFacts)>,
    slots: Box<[Option<LootCandidate>]>,
    profile: Option<Tag>,
}

impl OwnedPlayerSnapshot {
    pub(in crate::game) fn from_view(
        player: &PlayerView<'_>,
        tags: &TagGeneration,
        holder: &str,
    ) -> Option<Self> {
        let row = tags.entity_row(vt::PLAYER)?;
        let facts = player.loot_entity_facts(row, &EmptyEntityReads)?;
        let effects = player
            .common()
            .potion_effects
            .list
            .iter()
            .filter_map(|effect| {
                let id = if effect.id.contains(':') {
                    Identifier::parse(effect.id)
                } else {
                    Identifier::parse(&format!("minecraft:{}", effect.id))
                };
                Some((
                    id.ok()?,
                    EffectFacts {
                        amplifier: effect.amplifier,
                        duration: effect.duration,
                        ambient: effect.ambient,
                        visible: effect.visible,
                    },
                ))
            })
            .collect();
        Some(Self {
            row: facts.row,
            uuid: facts.uuid,
            pos: facts.pos,
            flags: facts.flags,
            holder: holder.to_owned(),
            effects,
            slots: player_slot_ids()
                .map(|slot| {
                    player_slot_stack(player, slot)
                        .cloned()
                        .map(stack_candidate)
                })
                .collect(),
            profile: player_profile(player),
        })
    }

    pub(in crate::game) fn reads<'a>(&'a self, scores: &'a ScoreState) -> OwnedPlayerReads<'a> {
        OwnedPlayerReads {
            snapshot: self,
            scores,
        }
    }
}

/// `LootEntityReads` pairing an `OwnedPlayerSnapshot` with live `ScoreState` during a loaned roll.
pub(in crate::game) struct OwnedPlayerReads<'a> {
    snapshot: &'a OwnedPlayerSnapshot,
    scores: &'a ScoreState,
}

impl OwnedPlayerReads<'_> {
    pub(in crate::game) fn facts(&self) -> LootEntityFacts<'_> {
        LootEntityFacts {
            row: self.snapshot.row,
            uuid: self.snapshot.uuid,
            pos: self.snapshot.pos,
            flags: self.snapshot.flags,
            lazy: self,
        }
    }
}

impl LootEffectsRead for OwnedPlayerReads<'_> {
    fn effect(&self, id: &Identifier) -> Option<EffectFacts> {
        self.snapshot
            .effects
            .iter()
            .find(|(effect, _)| effect == id)
            .map(|(_, facts)| *facts)
    }
}

impl LootSlotSource for OwnedPlayerReads<'_> {
    fn stack(&self, slot: i32) -> Option<&dyn LootStackAccess> {
        self.snapshot.slots[player_slot_index(slot)?]
            .as_ref()
            .map(|candidate| candidate as &dyn LootStackAccess)
    }
}

impl LootEntityReads for OwnedPlayerReads<'_> {
    fn kind_facts(&self) -> EntityKindFacts<'_> {
        EntityKindFacts {
            living: true,
            ..EntityKindFacts::default()
        }
    }

    fn equipment(&self, slot: EquipmentSlot) -> Option<&dyn LootStackAccess> {
        self.stack(equipment_slot_id(slot))
    }

    fn effects(&self) -> &dyn LootEffectsRead {
        self
    }

    fn vehicle(&self) -> Option<LootEntityFacts<'_>> {
        None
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
        self
    }

    fn team(&self) -> Option<&str> {
        self.scores
            .board
            .players_team(&self.snapshot.holder)
            .map(|team| team.name.as_str())
    }

    fn score(&self, objective: &str) -> Option<i32> {
        self.scores
            .board
            .score(&self.snapshot.holder, objective)
            .map(|score| score.value)
    }

    fn game_profile(&self) -> Option<Tag> {
        self.snapshot.profile.clone()
    }
}

/// Every operand of a server loot roll, as disjoint borrows of the game and the turn's level; `world.random` is never touched.
pub(in crate::game) struct LootOperands<'a> {
    pub generation: Arc<LootGeneration>,
    pub modifiers: Arc<GlobalLootModifiers>,
    pub level: &'a CommonLevel,
    pub variants: &'a VariantTables,
    pub clocks: ClockValues,
    pub level_id: Identifier,
    pub game_time: i64,
    pub day_time: i64,
    pub weather: WeatherFacts,
    pub sources: ServerLootSources<'a>,
    pub effects: ServerLootEffects,
    pub sequences: &'a mut RandomSequences,
    pub seed: i64,
    pub registries: ItemRegistries<'a>,
    pub items: &'a Items,
    pub tags: &'a TagGeneration,
    pub scores: &'a ScoreState,
}

impl<'a> LootOperands<'a> {
    #[allow(dead_code)]
    pub(in crate::game) fn scores(&self) -> &'a ScoreState {
        self.scores
    }

    /// The level reads a store entity projection of this roll answers from.
    pub(in crate::game) fn entity_scope(&self) -> EntityReadScope<'a> {
        EntityReadScope {
            level: self.level,
            tags: self.tags,
            scores: self.scores,
            variants: self.variants,
        }
    }

    /// The reads, the sequence pool, the effects and the item caps as four independent borrows.
    pub(in crate::game) fn split(
        &mut self,
    ) -> (
        LevelLootReads<'_>,
        SequencePool<'_>,
        LevelLootEffects<'_>,
        ItemCaps<'_>,
    ) {
        let Self {
            clocks,
            level_id,
            game_time,
            day_time,
            weather,
            sources,
            effects,
            sequences,
            seed,
            registries,
            items,
            generation,
            modifiers,
            ..
        } = self;
        let level = LevelFacts {
            id: &*level_id,
            game_time: *game_time,
            day_time: *day_time,
        };
        let reads = sources.reads(level, &*clocks, *weather);
        let pool = SequencePool::new(sequences, *seed);
        let effects = LevelLootEffects {
            structures: &mut effects.structures,
            maps: &mut effects.maps,
        };
        let caps = root_caps_with(items, &*registries, &*generation, &*modifiers);
        (reads, pool, effects, caps)
    }

    pub(in crate::game) fn generation_sources(&self) -> ServerGenerationSources<'_> {
        generation_sources(self.tags)
    }
}

/// Builds loot operands from already-split borrows so callers can keep `PlayerView` live beside `&mut RandomSequences`.
pub(in crate::game) fn loot_operands_with<'a>(
    common: &'a CommonGame<'_>,
    tables: &'a WorldTables,
    items: &'a Items,
    sequences: &'a mut RandomSequences,
    lp: &'a ServerTurn,
) -> LootOperands<'a> {
    let level: &'a CommonLevel = &lp.common.lv;
    let tags: &'a TagGeneration = tables.tag_generation();
    let generation = items.loot_generation();
    let weather = level_weather(level);
    let sources = ServerLootSources::new(common, level, tags, generation);
    let location = LevelLocation {
        world: &level.world,
        registry: common.pack.assets.registry,
        facts: common.res.facts(),
        biomes: sources.biomes,
        items,
        collision: common.collision,
        hoppers: &lp.lv.hoppers,
        raining: weather.raining,
        thundering: weather.thundering,
        refs: LocationRefs {
            dimension: level.dim().id(),
            end: &level.end,
            tags: TagSources {
                pack_tags: Some(&*tables.pack_tags),
                items,
                mob_data: common.res.mob_data(),
                damage: &common.health_resources.damage,
                resources: &common.options.resources,
            },
        },
    };
    let smelting = ServerSmelting {
        recipes: &tables.recipes,
        context: &common.loop_context,
    };
    LootOperands {
        generation: items.loot_generation_arc(),
        modifiers: Arc::clone(tables.loot.global_modifiers()),
        level,
        variants: &tables.variants,
        clocks: common.ui.clocks.loot_values(),
        level_id: Identifier::parse(level.dim().id()).expect("a dimension id is an identifier"),
        game_time: common.level_data.game_time,
        day_time: common.day_time(level),
        weather,
        sources: sources.with_level(location, smelting),
        effects: ServerLootEffects::new(),
        sequences,
        seed: common.level.seed,
        registries: ItemRegistries::bind(tags),
        items,
        tags,
        scores: &common.score,
    }
}

/// Splits the game and the turn's level into loot operands; `None` without the world's tag generation.
pub(in crate::game) fn loot_operands<'a>(
    game: &'a mut ServerGame<'_>,
    lp: &'a ServerTurn,
) -> Option<LootOperands<'a>> {
    let ServerGame { common, server } = game;
    let tables = server.world_tables.0.as_ref()?;
    let items: &'a Items = match &common.server_items {
        Some(items) => items,
        None => &tables.items,
    };
    Some(loot_operands_with(
        common,
        tables,
        items,
        &mut server.rand_sequences,
        lp,
    ))
}

/// The turn's level as a `LevelLoanScope` names it, for callers that open a loan before splitting operands.
pub(in crate::game) fn level_id_for_loan(
    game: &ServerGame<'_>,
    lp: &ServerTurn,
) -> Option<LevelId> {
    LevelId::loaded(lp, game, lp.common.lv.dim())
}
