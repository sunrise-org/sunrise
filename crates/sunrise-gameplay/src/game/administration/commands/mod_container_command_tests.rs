//! What Java's `Container` callers do with a mod's `ModContainer`: `setItem` with and without
//! `setChanged()`, slots that are only an item handler, and a level no tick has run in.
use super::Owner;
use crate::game::native_entity_refs::tests::{
    prepare_entity_ticking_neighborhood, run_fresh_cases, with_game_at,
};
use crate::game::server_side::ServerTurn;
use crate::game::server_side::commands_server::clone_writes_tests::run;
use mod_api::{
    AnalogOutputEvent, Block, BlockEntityPart, BlockPart, BlocksEvent, HasAnalogOutputEvent, Hooks,
    ITEMS, LevelHost, LevelRandomHost, ModContainer, ModEntry, Mods, Registrar,
    RegistrationContext, STORAGE, ServerHost,
};
use sunrise_core::position::{BlockPos, ChunkPos};
use sunrise_core::ticks::{TickArea, TickTypeId};
use sunrise_gameplay_common::game::chat_common::ChatCommonGameExt1 as _;
use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;
use sunrise_gameplay_common::game::{Dim, GameGameExt1 as _, SideGame as _};
use sunrise_items::items::ItemStack;

type Game<'a> = crate::game::ServerGame<'a>;

const PLAIN: &str = "containerflags:plain";
const SILENT: &str = "containerflags:silent";
const HANDLER: &str = "containerflags:handler";
const COBBLESTONE: &str =
    "loot {pools:[{rolls:1,entries:[{type:\"minecraft:item\",name:\"minecraft:cobblestone\"}]}]}";

/// Three blocks whose comparator output is the vanilla read of their five slots.
#[derive(Clone)]
struct Machines;
#[mod_api::__subscriptions]
impl Hooks for Machines {
    fn register(&self, r: &mut dyn Registrar, _: &RegistrationContext) {
        let kind = r
            .block_entity_type("machine")
            .blocks(&[PLAIN, SILENT, HANDLER])
            .build();
        r.block_entity_part(&kind, self.clone()).unwrap();
        let slots = ModContainer {
            slots: 5,
            faces: std::array::from_fn(|_| (0..5).collect()),
            inputs: (0..5).collect(),
            outputs: (0..5).collect(),
            menu: Some("minecraft:hopper".into()),
            ..Default::default()
        };
        for (block, container) in [
            (PLAIN, slots.clone()),
            (SILENT, slots.clone().with_silent_set_item(true)),
            (HANDLER, slots.with_handler_only(true)),
        ] {
            let block = r.block_key(block);
            r.block_container(&block, container);
        }
    }
    fn blocks(&self, _: &RegistrationContext, event: &mut BlocksEvent<'_>) {
        for block in [PLAIN, SILENT, HANDLER] {
            event
                .register(Block::new(block, "minecraft:stone").with_item(false))
                .unwrap();
        }
    }
}
#[mod_api::sunrise_part]
impl BlockEntityPart for Machines {}
#[mod_api::sunrise_part]
impl BlockPart for Machines {
    fn has_analog_output(&self, _: &dyn LevelHost, event: &mut HasAnalogOutputEvent) {
        event.output = true;
    }
    fn analog_output(&self, host: &mut dyn LevelRandomHost, event: &mut AnalogOutputEvent) {
        let pos = [event.pos.x, event.pos.y, event.pos.z];
        event.output = host.container_signal(pos).unwrap();
    }
}

/// Runs `test` in an opened Overworld with a stone floor at y 63, before any tick. The parts are
/// process-wide, so each test is its own process.
fn with_machines(name: &str, test: impl FnOnce(&mut Game<'_>, &mut ServerTurn)) {
    let path = format!("{}::{name}", module_path!().split_once("::").unwrap().1);
    if run_fresh_cases(&path, "SUNRISE_MOD_CONTAINER_COMMANDS_CHILD", &["run"]) {
        return;
    }
    let mods: Mods = vec![ModEntry::new("containerflags", Box::new(Machines))].into();
    mod_platform::__private::install(mods.clone());
    sunrise_gameplay_common::game::api_values::install_parts(&mods).unwrap();
    let base = crate::prepared_test_root::prepared_root(&[]);
    let root =
        sunrise_gameplay_common::game::mods::content_root(&base, &Default::default()).unwrap();
    with_game_at(root.prepared().to_path_buf(), |game| {
        game.with_turn(|game, lp| {
            game.options.dedicated = Some(Vec::new());
            prepare_entity_ticking_neighborhood(game, lp, ChunkPos::new(0, 0));
            game.set_allow_commands(true);
            game.load_server_loot();
            game.build_registries();
            game.native_level_opened(lp, Dim::Overworld);
            ok(game, lp, "fill 0 63 0 15 63 15 minecraft:stone");
            test(game, lp);
        });
    });
}

fn ok(game: &mut Game<'_>, lp: &mut ServerTurn, command: &str) {
    let (worked, said) = run(game, lp, command);
    assert!(worked, "{command}: {said:?}");
}

/// The stack in the first slot of the block at `pos`, whatever Java calls the block entity.
fn first(lp: &ServerTurn, pos: [i32; 3]) -> Option<(String, u32)> {
    let entity = lp.common.lv.world.block_entities.get(&pos.into())?;
    let stack = entity.slots().first()?.as_ref()?;
    Some((stack.item.to_string(), stack.count))
}

fn stack(item: &str, count: u32) -> Option<(String, u32)> {
    Some((item.to_owned(), count))
}

/// A comparator south of the block at `x`, reading it: settled, then whether a write woke it.
struct Comparator(BlockPos);
impl Comparator {
    fn beside(game: &mut Game<'_>, lp: &mut ServerTurn, block: &str, x: i32) -> Self {
        ok(game, lp, &format!("setblock {x} 64 4 {block}"));
        ok(
            game,
            lp,
            &format!("setblock {x} 64 5 minecraft:comparator[facing=north]"),
        );
        let comparator = Self(BlockPos::new(x, 64, 5));
        comparator.tick(game, lp);
        assert!(!comparator.woken(game, lp), "{block}: not settled");
        comparator
    }
    fn woken(&self, game: &Game<'_>, lp: &ServerTurn) -> bool {
        let state = lp.common.lv.world.block(self.0.x, self.0.y, self.0.z);
        let kind = TickTypeId(u32::from(game.res.behaviours().block(state).0));
        lp.common.lv.block_ticks.blocks.has_scheduled(self.0, kind)
    }
    /// Runs the comparator's scheduled tick: its output.
    fn tick(&self, game: &mut Game<'_>, lp: &mut ServerTurn) -> i32 {
        let area = TickArea::new(self.0, self.0);
        lp.common.lv.block_ticks.blocks.clear_area(area);
        game.with_level(lp, |b, level, ticks| {
            b.scheduled_block_tick(level, ticks, self.0)
        });
        let outputs = &lp.common.lv.block_ticks.comparator_outputs;
        outputs.get(&self.0).copied().unwrap_or(0)
    }
}

/// `HopperBlockEntity.setItem` and a mod's like it leave `setChanged()` out, so `/item replace` and
/// `/loot replace` wake no comparator; `LootCommand.blockDistribute` calls `setChanged()` itself.
#[test]
#[ignore = "daily"]
fn a_silent_set_item_wakes_no_comparator() {
    with_machines("a_silent_set_item_wakes_no_comparator", |game, lp| {
        for (x, block, announces) in [
            (2, PLAIN, true),
            (4, SILENT, false),
            (6, "minecraft:hopper", false),
            (8, "minecraft:dropper", true),
        ] {
            let comparator = Comparator::beside(game, lp, block, x);
            let pos = [x, 64, 4];

            lp.common.lv.world.modified.clear();
            let item = format!("item replace block {x} 64 4 container.0 with minecraft:stone 64");
            ok(game, lp, &item);
            assert_eq!(first(lp, pos), stack("minecraft:stone", 64), "{block}");
            assert_eq!(comparator.woken(game, lp), announces, "{block}: /item");
            assert_eq!(
                lp.common.lv.world.modified.contains(&(0, 0)),
                announces,
                "{block}: chunk dirty matches setChanged()"
            );
            comparator.tick(game, lp);

            lp.common.lv.world.modified.clear();
            let loot = format!("loot replace block {x} 64 4 container.0 {COBBLESTONE}");
            ok(game, lp, &loot);
            assert_eq!(first(lp, pos), stack("minecraft:cobblestone", 1), "{block}");
            assert_eq!(
                comparator.woken(game, lp),
                announces,
                "{block}: /loot replace"
            );
            assert_eq!(
                lp.common.lv.world.modified.contains(&(0, 0)),
                announces,
                "{block}: /loot replace dirty matches setChanged()"
            );
            comparator.tick(game, lp);

            // Empty again, so the inserted item changes the comparator's output.
            let empty = format!("item replace block {x} 64 4 container.0 with minecraft:air");
            ok(game, lp, &empty);
            assert_eq!(comparator.tick(game, lp), 0, "{block}");
            lp.common.lv.world.modified.clear();
            ok(game, lp, &format!("loot insert {x} 64 4 {COBBLESTONE}"));
            assert_eq!(first(lp, pos), stack("minecraft:cobblestone", 1), "{block}");
            assert!(comparator.woken(game, lp), "{block}: /loot insert");
            assert!(
                lp.common.lv.world.modified.contains(&(0, 0)),
                "{block}: /loot insert marks chunk dirty"
            );
            assert_eq!(comparator.tick(game, lp), 1, "{block}");
        }
    });
}

/// `BlockItemAccessor.getContainer`, `getRedstoneSignalFromBlockEntity` and `preRemoveSideEffects`
/// ask `instanceof Container`; the menu, `ITEMS`, `STORAGE` and a hopper do not.
#[test]
#[ignore = "daily"]
fn handler_only_slots_are_no_container() {
    with_machines("handler_only_slots_are_no_container", |game, lp| {
        ok(game, lp, "setblock 14 64 14 minecraft:barrel");
        let not_a =
            |role: &str, x: i32| Some(format!("{role} position {x}, 64, 4 is not a container"));
        for (x, block, container) in [
            (2, PLAIN, true),
            (4, HANDLER, false),
            (8, "minecraft:dropper", true),
        ] {
            let comparator = Comparator::beside(game, lp, block, x);
            let at = format!("{x} 64 4");
            for (role, command) in [
                (
                    "Target",
                    format!("item replace block {at} container.0 with minecraft:stone"),
                ),
                (
                    "Target",
                    format!(
                        "item modify block {at} container.0 {{type:\"minecraft:set_count\",count:7}}"
                    ),
                ),
                (
                    "Source",
                    format!("item replace block 14 64 14 container.0 from block {at} container.0"),
                ),
                (
                    "Target",
                    format!("loot replace block {at} container.0 {COBBLESTONE}"),
                ),
                ("Target", format!("loot insert {at} {COBBLESTONE}")),
                (
                    "Source",
                    format!("execute if items block {at} container.0 minecraft:cobblestone"),
                ),
            ] {
                let (worked, said) = run(game, lp, &command);
                assert_eq!(worked, container, "{block}: {command}: {said:?}");
                if !container {
                    assert_eq!(said, not_a(role, x), "{command}");
                }
            }
            assert_eq!(
                first(lp, [x, 64, 4]).is_some(),
                container,
                "{block}: only a container was written"
            );

            // A hopper above gives the block its one item, whether it is a container or a handler.
            ok(
                game,
                lp,
                &format!("setblock {x} 65 4 minecraft:hopper[facing=down]"),
            );
            ok(
                game,
                lp,
                &format!("item replace block {x} 65 4 container.0 with minecraft:diamond"),
            );
            let count = |lp: &ServerTurn| -> u32 {
                let entity = &lp.common.lv.world.block_entities.get(&(x, 64, 4)).unwrap();
                entity.slots().iter().flatten().map(|s| s.count).sum()
            };
            let before = count(lp);
            game.hopper_try_move_items(lp, (x, 65, 4));
            assert_eq!(
                count(lp),
                before + 1,
                "{block}: the hopper reaches the slots"
            );
            ok(game, lp, &format!("setblock {x} 65 4 minecraft:air"));

            let level = game.level(lp, "minecraft:overworld").unwrap();
            {
                let host: &mut dyn ServerHost = &mut game.at(lp);
                let items = level.capability(host, &ITEMS, [x, 64, 4], None).unwrap();
                let held: u32 = (0..items.size(host)).map(|i| items.amount(host, i)).sum();
                assert_eq!(held, before + 1, "{block}: ITEMS");
                assert!(
                    level.capability(host, &STORAGE, [x, 64, 4], None).is_some(),
                    "{block}: STORAGE"
                );
            }
            if block != "minecraft:dropper" {
                let key = (x, 64, 4);
                assert_eq!(
                    game.common.mod_menu_at(&lp.common, key),
                    Some("minecraft:hopper"),
                    "{block}"
                );
                assert!(game.common.open_mod_menu(&mut lp.common, key), "{block}");
                assert_eq!(lp.common.lv.world.container_slot_count(key), Some(5));
            }

            assert_eq!(
                comparator.tick(game, lp) > 0,
                container,
                "{block}: the vanilla comparator read"
            );

            let entities = &mut lp.common.lv.world.block_entities;
            let entity = entities.get_mut(&(x, 64, 4)).unwrap();
            let full = vec![Some(ItemStack::new("minecraft:emerald", 3)); entity.slots().len()];
            entity.replace_slots(&full);
            let emeralds = |lp: &ServerTurn| {
                let items = lp.common.lv.bodies.items.iter();
                items
                    .filter(|(_, item)| &*item.stack.item == "minecraft:emerald")
                    .count()
            };
            let before = emeralds(lp);
            let air = game
                .pack
                .assets
                .registry
                .default_state("minecraft:air")
                .unwrap();
            game.level_set(lp, [x, 64, 4], air).unwrap();
            assert_eq!(
                emeralds(lp) > before,
                container,
                "{block}: only a container scatters its slots"
            );
        }
    });
}

/// `/tick freeze` before the first tick: no block entity pass has run, and `/item` still knows the
/// mod's container.
#[test]
#[ignore = "daily"]
fn a_level_frozen_before_its_first_tick_knows_its_mod_containers() {
    with_machines(
        "a_level_frozen_before_its_first_tick_knows_its_mod_containers",
        |game, lp| {
            ok(game, lp, "tick freeze");
            ok(game, lp, &format!("setblock 2 64 4 {PLAIN}"));
            assert_eq!(
                game.slots_named(lp, &Owner::Block([2, 64, 4]), "container.*")
                    .len(),
                5
            );
            ok(
                game,
                lp,
                "item replace block 2 64 4 container.0 with minecraft:stone",
            );
            assert_eq!(first(lp, [2, 64, 4]), stack("minecraft:stone", 1));
        },
    );
}
