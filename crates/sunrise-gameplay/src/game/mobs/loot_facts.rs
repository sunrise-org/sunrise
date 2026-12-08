//! The server's loot operands: generation sources, level reads, entity projections and the disjoint splitter.

use crate::game::ServerGame;
use crate::game::server_side::ServerTurn;
use crate::game::server_side::levels::LevelId;
use crate::game::server_side::player_resolve::PlayerView;
use mod_api::__private::entity_types as vt;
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
use sunrise_gameplay_common::game::scoreboard_common::ScoreState;
use sunrise_gameplay_common::game::weather::loot_weather;
use sunrise_gameplay_common::game::{CommonGame, CommonLevel, Dim};
use sunrise_items::items::Items;
use sunrise_items::loot_caps::{ItemCaps, ItemRegistries, SequencePool};
use sunrise_items::random_sequences::RandomSequences;
use sunrise_level::biome::Biomes;
use sunrise_level::loot_caps::{
    LevelLootEffects, LevelLootReads, LootBiomeSource, LootBlockSource, LootEnvSource,
    LootMapSource, LootScoreSource, LootStorageSource, LootStructureSearch,
};
use sunrise_level::world::World;
use sunrise_sim::store::base::{
    EntityBase, EntityPose, SHARED_FLAG_SPRINTING, SHARED_FLAG_SWIMMING,
};
use sunrise_sim::store::entity_store::StoreView;
use sunrise_sim::store::key::EntityKey;
use sunrise_sim::store::occupant::ServerOccupant;
use sunrise_world::loot::access::{
    BlockFacts, BlockPropertyKind, ClockValues, EffectFacts, EntityFlagFacts, EntityKindFacts,
    EnvAttr, EnvValue, HolderSetRef, LevelFacts, LootBlockDefinition, LootEffectsRead,
    LootEntityFacts, LootEntityReads, LootError, LootNbtRead, LootSlotSource, MapId, MapSpec,
    SlotRange, WeatherFacts,
};
use sunrise_world::loot::bind::{GenerationSources, LootGeneration, LootRegistry};
use sunrise_world::loot::kinds::RegistryKind;
use sunrise_world::loot::{LootStackAccess, copy::StorageData};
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
    *cache
        .entry(key)
        .or_insert_with(|| &*Box::leak(Box::new(build_definition(registry, id))))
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
    stored: OnceCell<FxHashMap<String, StoredCompound>>,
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
        }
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
        }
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

/// `LootEntityFacts` of one live store entity, projected from its `EntityBase`; the scoreboard holder is its UUID text.
pub(in crate::game) struct StoreEntityReads<'a> {
    base: &'a EntityBase,
    row: EntityTypeRow,
    baby: bool,
    holder: HolderScores<'a>,
}

impl<'a> StoreEntityReads<'a> {
    /// `None` when `key` is not a live entity of the store or its type has no row in `tags`.
    pub(in crate::game) fn new(
        store: StoreView<'a, ServerOccupant>,
        key: EntityKey,
        tags: &TagGeneration,
        scores: &'a ScoreState,
        baby: bool,
    ) -> Option<Self> {
        let base = store.base(key).filter(|base| !base.is_removed())?;
        Some(Self {
            base,
            row: tags.entity_row(base.kind)?,
            baby,
            holder: HolderScores {
                scores,
                name: sunrise_protocol::crypto::uuid_string(base.uuid_u128()),
            },
        })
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

impl LootEntityReads for StoreEntityReads<'_> {
    quiet_entity_reads!();

    fn team(&self) -> Option<&str> {
        self.holder.team()
    }

    fn score(&self, objective: &str) -> Option<i32> {
        self.holder.score(objective)
    }
}

/// `LootEntityFacts` of one resolved player record, projected by its `PlayerView`; the scoreboard holder is the player's name.
pub(in crate::game) struct PlayerLootReads<'a> {
    player: PlayerView<'a>,
    row: EntityTypeRow,
    holder: HolderScores<'a>,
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
        })
    }

    pub(in crate::game) fn facts(&self) -> Option<LootEntityFacts<'_>> {
        self.player.loot_entity_facts(self.row, self)
    }
}

impl LootEntityReads for PlayerLootReads<'_> {
    quiet_entity_reads!();

    fn team(&self) -> Option<&str> {
        self.holder.team()
    }

    fn score(&self, objective: &str) -> Option<i32> {
        self.holder.score(objective)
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
}

impl OwnedPlayerSnapshot {
    pub(in crate::game) fn from_view(
        player: &PlayerView<'_>,
        tags: &TagGeneration,
        holder: &str,
    ) -> Option<Self> {
        let row = tags.entity_row(vt::PLAYER)?;
        let facts = player.loot_entity_facts(row, &EmptyEntityReads)?;
        Some(Self {
            row: facts.row,
            uuid: facts.uuid,
            pos: facts.pos,
            flags: facts.flags,
            holder: holder.to_owned(),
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

impl LootEntityReads for OwnedPlayerReads<'_> {
    quiet_entity_reads!();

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
}

/// Every operand of a server loot roll, as disjoint borrows of the game and the turn's level; `world.random` is never touched.
pub(in crate::game) struct LootOperands<'a> {
    pub generation: Arc<LootGeneration>,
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
    pub(in crate::game) fn scores(&self) -> &'a ScoreState {
        self.scores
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
            ..
        } = self;
        let level = LevelFacts {
            id: &*level_id,
            game_time: *game_time,
            day_time: *day_time,
        };
        let reads = sources.reads(level, &*clocks, *weather);
        let pool = SequencePool::new(&mut **sequences, *seed);
        let effects = LevelLootEffects {
            structures: &mut effects.structures,
            maps: &mut effects.maps,
        };
        let caps = ItemCaps::new(*items, &*registries);
        (reads, pool, effects, caps)
    }

    pub(in crate::game) fn generation_sources(&self) -> ServerGenerationSources<'_> {
        generation_sources(self.tags)
    }
}

/// Builds loot operands from already-split borrows so callers can keep `PlayerView` live beside `&mut RandomSequences`.
pub(in crate::game) fn loot_operands_with<'a>(
    common: &'a CommonGame<'_>,
    tags: &'a TagGeneration,
    items: &'a Items,
    sequences: &'a mut RandomSequences,
    lp: &'a ServerTurn,
) -> LootOperands<'a> {
    let level: &'a CommonLevel = &lp.common.lv;
    let generation = items.loot_generation();
    LootOperands {
        generation: items.loot_generation_arc(),
        clocks: common.ui.clocks.loot_values(),
        level_id: Identifier::parse(level.dim().id()).expect("a dimension id is an identifier"),
        game_time: common.level_data.game_time,
        day_time: common.day_time(level),
        weather: level_weather(level),
        sources: ServerLootSources::new(common, level, tags, generation),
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
    let tags: &'a TagGeneration = tables.tag_generation();
    let items: &'a Items = match &common.server_items {
        Some(items) => items,
        None => &tables.items,
    };
    Some(loot_operands_with(
        common,
        tags,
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
