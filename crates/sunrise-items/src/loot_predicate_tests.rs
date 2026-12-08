//! `Registries.PREDICATE` for block loot tables: a pack replaces `minecraft:tool/can_silk_touch` and adds its own predicate ids.
use crate::items::{ItemStack, Items};
use crate::loot_caps::{ItemCaps, ItemRegistries};
use serde_json::Value;
use std::fs;
use std::sync::Arc;
use sunrise_core::geometry::Vec3;
use sunrise_core::identifier::Identifier;
use sunrise_core::nbt::Compound;
use sunrise_core::position::BlockPos;
use sunrise_core::random::LegacyRandom;
use sunrise_game_data::tags::{RegistrySource, TagGeneration, TagSources};
use sunrise_world::loot::PackOverlay;
use sunrise_world::loot::access::{
    BlockFacts, BlockPropertyKind, ClockLayout, ClockValues, EnvAttr, EnvValue, HolderSetRef,
    LevelFacts, LootBlockDefinition, LootEffects, LootError, LootFacts, LootLevelReads,
    LootNbtRead, LootOps, LootStreams, MapId, MapSpec, ParamSet, WeatherFacts,
};
use sunrise_world::loot::kinds::RegistryKind;
use sunrise_world::loot::roll_random::RollRandom;
use sunrise_world::loot::{LootAbilityTool, LootToolAccess};
use sunrise_world::loot::{bind, eval};
use sunrise_world::registry::{BlockRegistry, BlockStateId};
use sunrise_world::rows::{BlockRow, RegistryRows, RowRegistry};

/// A block table whose first two branches name predicates by id: vanilla's silk touch one and a pack's own.
const TABLE: &str = r#"{"type":"minecraft:block","pools":[{"rolls":1,"entries":[
    {"type":"minecraft:alternatives","children":[
        {"type":"minecraft:item","condition":"minecraft:tool/can_silk_touch","name":"minecraft:diamond"},
        {"type":"minecraft:item","condition":"mypack:my_silk","name":"minecraft:emerald"},
        {"type":"minecraft:item","condition":{"type":"minecraft:survives_explosion"},"name":"minecraft:cobblestone"}]}]}],
    "random_sequence":"minecraft:blocks/stone"}"#;

const ITEMS: &str = r#"{"minecraft:diamond":{},"minecraft:emerald":{},"minecraft:cobblestone":{},
    "minecraft:diamond_pickaxe":{},"minecraft:golden_pickaxe":{},"minecraft:stick":{},"minecraft:shears":{}}"#;

fn match_tool(items: &str) -> Vec<u8> {
    format!(r#"{{"type":"minecraft:match_tool","predicate":{{"items":"{items}"}}}}"#).into_bytes()
}

/// One item registry generation: every id's row is its position, answering both the bind and the roll.
pub(crate) struct Rows(TagGeneration);

impl Rows {
    pub(crate) fn of<'a>(items: impl IntoIterator<Item = &'a str>) -> Self {
        let ids: Vec<&str> = items.into_iter().collect();
        let sources = TagSources {
            item: RegistrySource {
                ids: ids
                    .iter()
                    .map(|id| Identifier::parse(id).expect("valid item id"))
                    .collect(),
                tags: Vec::new(),
            },
            ..TagSources::default()
        };
        let rows = ids
            .iter()
            .enumerate()
            .map(|(row, id)| (RowRegistry::ITEM, *id, row as u32));
        Self(TagGeneration::bind_with_rows(rows, &sources))
    }

    pub(crate) fn of_items(items: &Items) -> Self {
        Self::of(items.registry_order.iter().map(|id| &**id))
    }

    fn registries(&self) -> ItemRegistries<'_> {
        ItemRegistries::bind(&self.0)
    }
}

impl bind::GenerationSources for Rows {
    fn rows(&self) -> &dyn RegistryRows {
        &self.0
    }

    fn has_entry(&self, _registry: RegistryKind, _id: &Identifier) -> bool {
        true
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

    fn registered(&self) -> Option<&dyn bind::LootRegistry> {
        None
    }
}

pub(crate) struct Nbt(pub(crate) Compound);

impl LootNbtRead for Nbt {
    fn compound(&self) -> &Compound {
        &self.0
    }
}

struct StoneDefinition(Identifier);

impl LootBlockDefinition for StoneDefinition {
    fn id(&self) -> &Identifier {
        &self.0
    }

    fn property(&self, _name: &str) -> Option<BlockPropertyKind<'_>> {
        None
    }
}

pub(crate) struct StubReads {
    clocks: ClockValues,
    level: Identifier,
    stone: StoneDefinition,
    pub(crate) storage: Vec<(Identifier, Nbt)>,
}

impl StubReads {
    pub(crate) fn new() -> Self {
        let layout = ClockLayout::builtin();
        let totals: Arc<[i64]> = layout.ids().map(|_| 0).collect();
        Self {
            clocks: ClockValues::new(layout, totals).expect("builtin clock layout"),
            level: Identifier::parse("minecraft:overworld").expect("valid overworld id"),
            stone: StoneDefinition(Identifier::parse("minecraft:stone").expect("valid stone id")),
            storage: Vec::new(),
        }
    }
}

impl LootLevelReads for StubReads {
    fn level(&self) -> LevelFacts<'_> {
        LevelFacts {
            id: &self.level,
            game_time: 0,
            day_time: 0,
        }
    }

    fn clocks(&self) -> &ClockValues {
        &self.clocks
    }

    fn weather(&self) -> WeatherFacts {
        WeatherFacts::default()
    }

    fn block(&self, _at: BlockPos) -> BlockFacts<'_> {
        BlockFacts {
            block: BlockRow(0),
            properties: &[],
            definition: &self.stone,
            entity: None,
        }
    }

    fn biome_in(&self, _at: BlockPos, _set: HolderSetRef) -> bool {
        false
    }

    fn env(&self, _attr: EnvAttr, _at: Vec3) -> EnvValue {
        EnvValue::Bool(false)
    }

    fn storage(&self, id: &Identifier) -> Option<&dyn LootNbtRead> {
        self.storage
            .iter()
            .find(|(name, _)| name == id)
            .map(|(_, nbt)| nbt as &dyn LootNbtRead)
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
        Err(LootError::Effect("no maps in item loot tests".into()))
    }
}

/// A roll's facts with nothing in context.
pub(crate) fn blank_facts<'a>() -> LootFacts<'a> {
    LootFacts {
        set: ParamSet(0),
        origin: None,
        this: None,
        interacting: None,
        target: None,
        attacker: None,
        direct_attacker: None,
        last_damage_player: None,
        damage: None,
        tool: None,
        tool_extra: None,
        explosion_radius: None,
        block: None,
        enchantment_level: None,
        enchantment_active: None,
        container: None,
        luck: 0.0,
    }
}

fn run(
    generation: &bind::LootGeneration,
    table: sunrise_world::loot::tree::TableId,
    items: &Items,
    rows: &Rows,
    reads: &StubReads,
    facts: &LootFacts<'_>,
    random: &mut dyn RollRandom,
) -> Result<Vec<ItemStack>, LootError> {
    let registries = rows.registries();
    let caps = ItemCaps::new(items, &registries);
    let mut effects = NoEffects;
    let ops = LootOps {
        facts,
        reads,
        items: &caps,
        dynamic: None,
        effects: &mut effects,
    };
    eval::roll_root(generation, table, LootStreams::Given(random), ops).map(|root| root.stacks)
}

/// Rolls the bound table `id` of `items` on `random`.
pub(crate) fn roll_named(
    items: &Items,
    rows: &Rows,
    reads: &StubReads,
    facts: &LootFacts<'_>,
    id: &str,
    random: &mut dyn RollRandom,
) -> Result<Vec<ItemStack>, LootError> {
    let generation = items.loot_generation();
    let table = generation
        .table_id(&Identifier::parse(id).expect("valid table id"))
        .expect("table is bound");
    run(generation, table, items, rows, reads, facts, random)
}

/// Binds `table` over the generation of `items` as a command argument would, then rolls it on `random`.
pub(crate) fn roll_inline(
    items: &Items,
    rows: &Rows,
    reads: &StubReads,
    facts: &LootFacts<'_>,
    table: &Value,
    random: &mut dyn RollRandom,
) -> Result<Vec<ItemStack>, LootError> {
    let node = items
        .loot_generation()
        .bind_inline(bind::InlineKind::Table, table, rows, "table")
        .expect("inline table binds");
    let bind::InlineRoot::Table(root) = node.root else {
        unreachable!("a table binds to a table root")
    };
    run(&node.generation, root, items, rows, reads, facts, random)
}

/// One block-table roll of `state` with `held` through the K-P1 root `Items` uses for block drops.
fn block_drops(
    items: &Items,
    registry: &BlockRegistry,
    state: BlockStateId,
    held: Option<&ItemStack>,
) -> Vec<String> {
    let Some(table) = items.block_loot_table(registry, state) else {
        return Vec::new();
    };
    let facts = LootFacts {
        tool: held.map(|stack| stack as &dyn LootToolAccess),
        tool_extra: held.map(|stack| stack as &dyn LootAbilityTool),
        ..blank_facts()
    };
    let rows = Rows::of_items(items);
    let mut random = LegacyRandom::new(7);
    roll_named(items, &rows, &StubReads::new(), &facts, &table, &mut random)
        .expect("block table rolls")
        .into_iter()
        .map(|stack| stack.item.to_string())
        .collect()
}

#[test]
fn block_tables_resolve_predicate_ids_from_the_packs() {
    let root = std::env::temp_dir().join(format!("sunrise-loot-predicates-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("data/minecraft/loot_table/blocks")).unwrap();
    fs::create_dir_all(root.join("data/minecraft/predicate/tool")).unwrap();
    fs::write(root.join("items.json"), ITEMS).unwrap();
    fs::write(
        root.join("data/minecraft/loot_table/blocks/stone.json"),
        TABLE,
    )
    .unwrap();
    // The root's own file for the built-in id: what the pack has to replace.
    fs::write(
        root.join("data/minecraft/predicate/tool/can_silk_touch.json"),
        match_tool("minecraft:diamond_pickaxe"),
    )
    .unwrap();
    // A referenced holder must also bind without packs (RegistryDataLoader).
    fs::create_dir_all(root.join("data/mypack/predicate")).unwrap();
    fs::write(
        root.join("data/mypack/predicate/my_silk.json"),
        match_tool("minecraft:golden_pickaxe"),
    )
    .unwrap();
    // The pack replaces both predicates, including the custom id with shears.
    let pack = [
        (
            "predicate/minecraft:tool/can_silk_touch".to_owned(),
            vec![match_tool("minecraft:stick")],
        ),
        (
            "predicate/mypack:my_silk".to_owned(),
            vec![match_tool("minecraft:shears")],
        ),
    ];
    let defaults = sunrise_world::item_defaults::shared(&root).unwrap();
    let items = Items::catalog(
        &root,
        &PackOverlay {
            files: &pack,
            ..PackOverlay::default()
        },
        &defaults,
    )
    .unwrap();
    let facts = br#"{"defaults":{"minecraft:air":0,"minecraft:stone":1},
        "states":[["air",true,false,"","minecraft:air"],
                  ["stone",false,false,"","minecraft:stone"]]}"#;
    let registry = BlockRegistry::from_facts_json(&facts[..]).unwrap();
    let pick = ItemStack::new("minecraft:diamond_pickaxe", 1);
    let stick = ItemStack::new("minecraft:stick", 1);
    let shears = ItemStack::new("minecraft:shears", 1);
    // The pack's stick file replaces the root's pickaxe one.
    assert_eq!(
        block_drops(&items, &registry, BlockStateId(1), Some(&pick)),
        ["minecraft:cobblestone"]
    );
    assert_eq!(
        block_drops(&items, &registry, BlockStateId(1), Some(&stick)),
        ["minecraft:diamond"]
    );
    // The pack's own id resolves, and only for the tool it names.
    assert_eq!(
        block_drops(&items, &registry, BlockStateId(1), Some(&shears)),
        ["minecraft:emerald"]
    );
    assert_eq!(
        block_drops(&items, &registry, BlockStateId(1), None),
        ["minecraft:cobblestone"]
    );
    // Without the pack the root's own predicate file is the id's content.
    let base = Items::catalog(&root, &PackOverlay::NONE, &defaults).unwrap();
    assert_eq!(
        block_drops(&base, &registry, BlockStateId(1), Some(&pick)),
        ["minecraft:diamond"]
    );
    assert_eq!(
        block_drops(&base, &registry, BlockStateId(1), Some(&stick)),
        ["minecraft:cobblestone"]
    );
    assert_eq!(
        block_drops(&base, &registry, BlockStateId(1), Some(&shears)),
        ["minecraft:cobblestone"]
    );
    fs::remove_dir_all(root).unwrap();
}

/// The game's own silk touch predicate file: stone drops itself only under Silk Touch.
#[test]
#[ignore = "daily"]
fn the_games_own_silk_touch_predicate_still_drops_stone() {
    let root = crate::prepared_test_root::prepared_root(&[&[
        "items.json",
        "facts.json",
        "block-behaviours.json",
        "data/minecraft/loot_table/blocks/stone.json",
        "data/minecraft/predicate/tool/can_silk_touch.json",
    ]]);
    let (registry, _) =
        BlockRegistry::from_facts_json_with_flags(fs::File::open(root.join("facts.json")).unwrap())
            .unwrap();
    let facts = crate::blocks::BlockFacts::load(&root, &registry).unwrap();
    let defaults = sunrise_world::item_defaults::read(&root).unwrap();
    let items = Items::load(&root, &registry, &facts, &PackOverlay::NONE, &defaults).unwrap();
    let stone = registry.default_state("minecraft:stone").unwrap();
    let mut pick = ItemStack::new("minecraft:diamond_pickaxe", 1);
    assert_eq!(
        block_drops(&items, &registry, stone, Some(&pick)),
        ["minecraft:cobblestone"]
    );
    pick.enchant("minecraft:silk_touch", 1);
    assert_eq!(
        block_drops(&items, &registry, stone, Some(&pick)),
        ["minecraft:stone"]
    );
}
