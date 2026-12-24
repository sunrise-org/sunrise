//! End-to-end checks for content-declared `keep_block_entity_from` across ageing, waxing,
//! axe scraping, `/setblock`, lightning, non-opting content blocks, and vanilla copper groups;
//! and for the block entity a new block keeps but is not valid for, or that its old block lacked.
use crate::game::{
    ServerGame,
    native_entity_refs::tests::{run_fresh_cases, with_game_at},
    server_side::ServerTurn,
};
use mod_api::BlockUpdateFlags;
use std::{fs, path::Path, sync::Arc};
use sunrise_core::{geometry::Vec3, position::BlockPos};
use sunrise_gameplay_common::game::{
    GameGameExt1 as _, SideGame as _, api_values::TryIntoApi as _,
    chat_common::ChatCommonGameExt1 as _,
    native_block_entity_read::NativeBlockEntityReadGameExt1 as _,
    native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _,
    transactions::TransactionsGameExt as _,
};
use sunrise_items::items::ItemStack;
use sunrise_level::{
    chunk::Chunk,
    containers::{BlockEntity, ModBlockEntity, ModBlockEntityFields},
};
use sunrise_sim::motion::PlayerMotion;
use sunrise_world::{
    level::{BlockMapValue, BlockMaps},
    registry::BlockStateId,
};

fn keep_be_root(dir: &Path) -> std::path::PathBuf {
    use sunrise_mod_package::{Package, content::Content};
    let path = dir.join("keepbe.smod");
    let manifest = "id = \"keepbe\"\nname = \"KeepBE\"\nversion = \"1.0\"\napi = \"0.2\"\nside = \"both\"\ncapabilities = [\"registries\"]\n";
    let files: &[(&str, &[u8])] = &[
        (
            "data/keepbe/sunrise/block/copper_box.json",
            br##"{"template":"minecraft:copper_chest","keep_block_entity_from":"#keepbe:boxes"}"##,
        ),
        (
            "data/keepbe/sunrise/block/exposed_box.json",
            br##"{"template":"minecraft:exposed_copper_chest","keep_block_entity_from":"#keepbe:boxes"}"##,
        ),
        (
            "data/keepbe/sunrise/block/waxed_box.json",
            br##"{"template":"minecraft:waxed_copper_chest","keep_block_entity_from":"#keepbe:boxes"}"##,
        ),
        (
            "data/keepbe/tags/block/boxes.json",
            br#"{"values":["keepbe:copper_box","keepbe:exposed_box","keepbe:waxed_box"]}"#,
        ),
        (
            "data/keepbe/sunrise/block/hopper_a.json",
            br##"{"template":"minecraft:hopper","keep_block_entity_from":"#keepbe:hoppers"}"##,
        ),
        (
            "data/keepbe/sunrise/block/hopper_b.json",
            br##"{"template":"minecraft:hopper","keep_block_entity_from":"#keepbe:hoppers"}"##,
        ),
        (
            "data/keepbe/tags/block/hoppers.json",
            br#"{"values":["keepbe:hopper_a","keepbe:hopper_b"]}"#,
        ),
        (
            "data/keepbe/sunrise/block/plain_a.json",
            br#"{"template":"minecraft:hopper"}"#,
        ),
        (
            "data/keepbe/sunrise/block/plain_b.json",
            br#"{"template":"minecraft:hopper"}"#,
        ),
        (
            "data/keepbe/sunrise/block/bare.json",
            br#"{"template":"minecraft:stone"}"#,
        ),
        (
            "data/keepbe/sunrise/block/vault.json",
            br##"{"template":"minecraft:stone","keep_block_entity_from":"#keepbe:vault_from"}"##,
        ),
        (
            "data/keepbe/tags/block/vault_from.json",
            br#"{"values":["keepbe:bare","keepbe:copper_box","minecraft:chest"]}"#,
        ),
        (
            "data/keepbe/sunrise/block/comparator_a.json",
            br#"{"template":"minecraft:comparator"}"#,
        ),
        (
            "data/keepbe/sunrise/block/comparator_b.json",
            br##"{"template":"minecraft:comparator","keep_block_entity_from":"#keepbe:comparators"}"##,
        ),
        (
            "data/keepbe/tags/block/comparators.json",
            br#"{"values":["keepbe:comparator_a"]}"#,
        ),
    ];
    fs::write(&path, Package::write_files(manifest, files).unwrap()).unwrap();
    let package = Package::read(&path).unwrap();
    let mods = [sunrise_sim::mod_content::ContentMod {
        id: "keepbe".into(),
        content: Content::read(&path, &package.manifest).unwrap(),
        jars: Vec::new(),
    }];
    let base = crate::prepared_test_root::prepared_root(&[
        sunrise_core::prepared_test_support::SERVER_INPUTS,
        sunrise_core::prepared_test_support::WORLDGEN_INPUTS,
        &["gameplay-facts.json"],
    ]);
    sunrise_sim::mod_content::test_fixtures::resource_root_fixture(&base, dir, &mods, dir).unwrap()
}

/// Runs `test` in a level of the [`keep_be_root`] blocks: stone at y 63, air above, the origin's
/// chunk ticking. The type table it installs is the process's, so each test runs in its own.
fn with_keep_be_game(label: &str, test: impl FnOnce(&mut ServerGame<'_>, &mut ServerTurn)) {
    sunrise_game_data::block_entity_types::install(
        sunrise_game_data::block_entity_types::BlockEntityTypes::new(
            [
                ("keepbe:copper_box".into(), "keepbe:box_be".into()),
                ("keepbe:exposed_box".into(), "keepbe:box_be".into()),
                ("keepbe:waxed_box".into(), "keepbe:box_be".into()),
                ("keepbe:hopper_a".into(), "keepbe:hopper_be".into()),
                ("keepbe:hopper_b".into(), "keepbe:hopper_be".into()),
                ("keepbe:plain_a".into(), "keepbe:plain_be".into()),
                ("keepbe:plain_b".into(), "keepbe:plain_be".into()),
                ("keepbe:vault".into(), "keepbe:vault_be".into()),
            ]
            .into(),
            vec![
                "keepbe:box_be".into(),
                "keepbe:hopper_be".into(),
                "keepbe:plain_be".into(),
                "keepbe:vault_be".into(),
            ],
            [
                "keepbe:box_be".into(),
                "keepbe:hopper_be".into(),
                "keepbe:plain_be".into(),
                "keepbe:vault_be".into(),
            ],
        ),
    )
    .unwrap();
    let dir = std::env::temp_dir().join(format!(
        "sunrise-keep-be-{label}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let root = keep_be_root(&dir);

    with_game_at(root, |game| {
        game.with_turn(|game, lp| {
            game.build_registries();
            game.set_allow_commands(true);
            for x in -1..=1 {
                for z in -1..=1 {
                    let mut chunk = Chunk::empty(x, z);
                    chunk.lit = true;
                    lp.common.lv.world.chunks.insert((x, z), Arc::new(chunk));
                    lp.common
                        .lv
                        .block_ticks
                        .add_empty_chunk(BlockPos::new(x * 16, 0, z * 16).chunk())
                        .unwrap();
                }
            }
            game.hold_console_body(
                lp,
                Box::new(PlayerMotion::new(game.motion, Vec3::new(8.5, 64.0, 8.5))),
            );
            assert!(game.run_command(lp, "forceload add 0 0"));
            assert!(game.run_command(lp, "fill 0 63 0 15 63 15 stone"));
            game.update_chunk_tickets(lp);

            test(game, lp);
        });
    });
    let _ = fs::remove_dir_all(&dir);
}

const AT: [i32; 3] = [4, 64, 4];
const KEY: (i32, i32, i32) = (4, 64, 4);

fn state(game: &ServerGame<'_>, name: &str) -> BlockStateId {
    game.pack.assets.registry.default_state(name).unwrap()
}

/// Puts `name` at [`AT`] with a block entity holding 7 diamonds: a mod's of type `kind`, or a
/// chest's for `minecraft:chest`. No `kind` leaves the block without one.
fn seed(game: &ServerGame<'_>, lp: &mut ServerTurn, name: &str, kind: Option<&str>) {
    let world = &mut lp.common.lv.world;
    world.block_entities.remove(&KEY);
    world.set(AT[0], AT[1], AT[2], state(game, name)).unwrap();
    let mut items = vec![None; 27];
    items[0] = Some(ItemStack::new("minecraft:diamond", 7));
    let entity = match kind {
        None => return,
        Some("minecraft:chest") => BlockEntity::Chest(items),
        Some(kind) => BlockEntity::Mod(Box::new(ModBlockEntity::new(
            kind.to_owned(),
            ModBlockEntityFields {
                items,
                ..Default::default()
            },
        ))),
    };
    world.block_entities.insert(KEY, entity);
}

/// The type of the block entity at [`AT`], and the diamonds in its first slot.
fn entity(lp: &ServerTurn) -> Option<(String, u32)> {
    let entity = lp.common.lv.world.block_entities.get(&KEY)?;
    let first = entity.slots().first().cloned().flatten();
    Some((entity.id().to_owned(), first.map_or(0, |item| item.count)))
}

fn generation(lp: &ServerTurn) -> Option<u64> {
    lp.common.lv.world.block_entities.generation(&KEY)
}

/// The item entities in the level.
fn dropped(lp: &ServerTurn) -> usize {
    lp.common.lv.bodies.items.iter().len()
}

/// A mod's `Level::set_block` at [`AT`].
fn mod_set_block(game: &mut ServerGame<'_>, lp: &mut ServerTurn, name: &str) {
    let state = state(game, name).try_into_api().unwrap();
    let level = game.level(lp, "minecraft:overworld").unwrap();
    assert_eq!(
        level.set_block(&mut game.at(lp), AT, state, BlockUpdateFlags::NEIGHBORS),
        Ok(true)
    );
}

fn fresh_vault() -> Option<(String, u32)> {
    Some(("keepbe:vault_be".to_owned(), 0))
}

#[test]
#[ignore = "daily"]
fn content_keep_block_entity_from_preserves_items_across_transitions_and_preserves_vanilla_rules() {
    if run_fresh_cases(
        "game::server_side::keep_block_entity_tests::content_keep_block_entity_from_preserves_items_across_transitions_and_preserves_vanilla_rules",
        "SUNRISE_KEEP_BE_SERVER_CHILD",
        &["keep_be"],
    ) {
        return;
    }
    with_keep_be_game("transitions", |game, lp| {
        let reg = &game.pack.assets.registry;
        let copper_box = reg.default_state("keepbe:copper_box").unwrap();
        let exposed_box = reg.default_state("keepbe:exposed_box").unwrap();
        let waxed_box = reg.default_state("keepbe:waxed_box").unwrap();
        let hopper_a = reg.default_state("keepbe:hopper_a").unwrap();
        let hopper_b = reg.default_state("keepbe:hopper_b").unwrap();
        let plain_a = reg.default_state("keepbe:plain_a").unwrap();
        let plain_b = reg.default_state("keepbe:plain_b").unwrap();
        let copper_chest = reg.default_state("minecraft:copper_chest").unwrap();
        let exposed_chest = reg.default_state("minecraft:exposed_copper_chest").unwrap();
        let statue = reg.default_state("minecraft:copper_golem_statue").unwrap();
        let weathered_statue = reg
            .default_state("minecraft:weathered_copper_golem_statue")
            .unwrap();
        let stone = reg.default_state("minecraft:stone").unwrap();

        // Verify directional keep_block_entity_from and vanilla groups directly.
        {
            let b = game.common.res.behaviours();
            assert!(!b.tags.copper_chests.contains(b.block(copper_box)));
            assert!(b.keeps_block_entity(copper_box, exposed_box));
            assert!(b.keeps_block_entity(exposed_box, waxed_box));
            assert!(b.keeps_block_entity(waxed_box, copper_box));
            assert!(b.keeps_block_entity(hopper_a, hopper_b));
            assert!(!b.keeps_block_entity(plain_a, plain_b));
            assert!(!b.keeps_block_entity(plain_a, hopper_a));
            assert!(!b.keeps_block_entity(hopper_a, plain_a));
            assert!(b.keeps_block_entity(copper_chest, exposed_chest));
            assert!(!b.keeps_block_entity(copper_chest, stone));
            assert!(b.keeps_block_entity(statue, weathered_statue));
            assert!(!b.keeps_block_entity(statue, stone));

            let rank = |name: &str| {
                b.table
                    .block_by_name(name)
                    .map_or(u32::MAX, |id| u32::from(id.0))
            };
            b.set_block_maps(Some(Arc::new(BlockMaps::from_values(
                [
                    (
                        "keepbe:copper_box",
                        BlockMapValue::Oxidizable {
                            next_oxidation_stage: "keepbe:exposed_box".into(),
                            generate_block_transform: true,
                        },
                    ),
                    (
                        "keepbe:copper_box",
                        BlockMapValue::Waxable {
                            waxed: "keepbe:waxed_box".into(),
                            generate_block_transform: true,
                        },
                    ),
                ],
                rank,
            ))));
        }

        let diamond = ItemStack::new("minecraft:diamond", 7);
        let at = [4, 64, 4];
        let key = (4, 64, 4);
        let seed_mod = |lp: &mut ServerTurn, state, be_type: &str, slots: usize| {
            lp.common.lv.world.set(4, 64, 4, state).unwrap();
            let mut items = vec![None; slots];
            items[0] = Some(diamond.clone());
            lp.common.lv.world.block_entities.insert(
                key,
                BlockEntity::Mod(Box::new(ModBlockEntity::new(
                    be_type.to_owned(),
                    ModBlockEntityFields {
                        items,
                        ..Default::default()
                    },
                ))),
            );
        };
        let seed_box = |lp: &mut ServerTurn, state, slots: usize| {
            lp.common.lv.world.set(4, 64, 4, state).unwrap();
            let mut inv = vec![None; slots];
            inv[0] = Some(diamond.clone());
            lp.common
                .lv
                .world
                .block_entities
                .insert(key, BlockEntity::Chest(inv));
        };
        let slot0 = |lp: &ServerTurn| {
            lp.common
                .lv
                .world
                .block_entities
                .get(&key)
                .and_then(|e| e.slots().first().cloned().flatten())
        };

        // 1. Ageing via weathering_next keeps Mod block entity and items.
        seed_mod(lp, copper_box, "keepbe:box_be", 27);
        let next = game
            .common
            .res
            .behaviours()
            .weathering_next(copper_box)
            .unwrap();
        assert_eq!(next, exposed_box);
        game.level_set(lp, at, next).unwrap();
        assert_eq!(lp.common.lv.world.block(4, 64, 4), exposed_box);
        assert_eq!(slot0(lp), Some(diamond.clone()), "ageing keeps items");

        // 2. Axe scrape (oxidation step back) keeps items.
        let prev = game
            .common
            .res
            .behaviours()
            .weathering_previous(exposed_box)
            .unwrap();
        assert_eq!(prev, copper_box);
        game.level_set(lp, at, prev).unwrap();
        assert_eq!(lp.common.lv.world.block(4, 64, 4), copper_box);
        assert_eq!(slot0(lp), Some(diamond.clone()), "axe scrape keeps items");

        // 3. Honeycomb wax keeps items.
        let waxed = game
            .common
            .res
            .behaviours()
            .mapped_waxed(copper_box)
            .unwrap();
        assert_eq!(waxed, waxed_box);
        game.level_set(lp, at, waxed).unwrap();
        assert_eq!(lp.common.lv.world.block(4, 64, 4), waxed_box);
        assert_eq!(
            slot0(lp),
            Some(diamond.clone()),
            "honeycomb wax keeps items"
        );

        // 4. Axe wax-off keeps items.
        let unwaxed = game
            .common
            .res
            .behaviours()
            .mapped_unwaxed(waxed_box)
            .unwrap();
        assert_eq!(unwaxed, copper_box);
        game.level_set(lp, at, unwaxed).unwrap();
        assert_eq!(lp.common.lv.world.block(4, 64, 4), copper_box);
        assert_eq!(slot0(lp), Some(diamond.clone()), "axe wax-off keeps items");

        // 5. /setblock between opting blocks keeps Mod block entity and items.
        assert!(game.run_command(lp, "setblock 4 64 4 keepbe:exposed_box"));
        assert_eq!(lp.common.lv.world.block(4, 64, 4), exposed_box);
        assert_eq!(
            slot0(lp),
            Some(diamond.clone()),
            "/setblock keeps box items"
        );

        // 6. Lightning cleaning keeps items.
        game.with_level(lp, |b, level, ticks| {
            b.lightning_clear_copper(level, ticks, BlockPos::new(4, 64, 4));
        });
        assert_eq!(lp.common.lv.world.block(4, 64, 4), copper_box);
        assert_eq!(slot0(lp), Some(diamond.clone()), "lightning keeps items");

        // 7. Non-copper template (hopper) opting in keeps items across /setblock and level_set.
        seed_mod(lp, hopper_a, "keepbe:hopper_be", 5);
        game.level_set(lp, at, hopper_b).unwrap();
        assert_eq!(
            slot0(lp),
            Some(diamond.clone()),
            "hopper level_set keeps items"
        );
        assert!(game.run_command(lp, "setblock 4 64 4 keepbe:hopper_a"));
        assert_eq!(
            slot0(lp),
            Some(diamond.clone()),
            "hopper /setblock keeps items"
        );

        // 8. Content block that does NOT opt in still loses its block entity and items,
        // even when both blocks share the same BlockEntityType.
        seed_mod(lp, plain_a, "keepbe:plain_be", 5);
        game.level_set(lp, at, plain_b).unwrap();
        assert_eq!(
            slot0(lp),
            None,
            "non-opting content block loses items on level_set"
        );
        seed_mod(lp, plain_a, "keepbe:plain_be", 5);
        assert!(game.run_command(lp, "setblock 4 64 4 keepbe:plain_b"));
        assert_eq!(
            slot0(lp),
            None,
            "non-opting content block loses items on /setblock"
        );

        // 9. Vanilla copper chest & copper golem statue groups stay unchanged.
        seed_box(lp, copper_chest, 27);
        assert!(game.run_command(lp, "setblock 4 64 4 minecraft:exposed_copper_chest"));
        assert_eq!(
            slot0(lp),
            Some(diamond.clone()),
            "vanilla copper chest keeps items"
        );
        assert!(game.run_command(lp, "setblock 4 64 4 minecraft:stone"));
        assert!(lp.common.lv.world.block_entities.get(&key).is_none());

        lp.common.lv.world.set(4, 64, 4, statue).unwrap();
        lp.common.lv.world.block_entities.insert(
            key,
            BlockEntity::for_block("minecraft:copper_golem_statue").unwrap(),
        );
        let statue_gen = lp.common.lv.world.block_entities.generation(&key);
        assert!(game.run_command(
            lp,
            "setblock 4 64 4 minecraft:weathered_copper_golem_statue"
        ));
        assert_eq!(
            lp.common.lv.world.block_entities.generation(&key),
            statue_gen,
            "vanilla copper golem statue keeps its block entity"
        );
        assert!(game.run_command(lp, "setblock 4 64 4 minecraft:stone"));
        assert!(lp.common.lv.world.block_entities.get(&key).is_none());

        game.common.res.behaviours().set_block_maps(None);
    });
}

/// `LevelChunk.setBlockState`: a block that keeps the old block's entity
/// (`shouldChangedStateKeepBlockEntity`) but that entity is not valid for
/// (`BlockEntity.isValidBlockState`) removes it with no side effects and gets its own, as it does
/// when the old block had none, on every write path.
#[test]
#[ignore = "daily"]
fn a_kept_entity_not_valid_for_the_new_block_goes_without_drops_and_a_missing_one_is_made() {
    if run_fresh_cases(
        "game::server_side::keep_block_entity_tests::a_kept_entity_not_valid_for_the_new_block_goes_without_drops_and_a_missing_one_is_made",
        "SUNRISE_KEEP_BE_MISMATCH_CHILD",
        &["mismatch"],
    ) {
        return;
    }
    with_keep_be_game("mismatch", |game, lp| {
        type Write = fn(&mut ServerGame<'_>, &mut ServerTurn, &str);
        let writes: [(&str, Write); 4] = [
            ("level_set", |game, lp, name| {
                let state = state(game, name);
                game.level_set(lp, AT, state).unwrap();
            }),
            ("Level::set_block", mod_set_block),
            ("/setblock", |game, lp, name| {
                assert!(game.run_command(lp, &format!("setblock 4 64 4 {name}")));
            }),
            ("/fill", |game, lp, name| {
                assert!(game.run_command(lp, &format!("fill 4 64 4 4 64 4 {name}")));
            }),
        ];
        for (path, write) in writes {
            for (old, kind) in [
                // Another mod type, and a vanilla container that would drop its items.
                ("keepbe:copper_box", Some("keepbe:box_be")),
                ("minecraft:chest", Some("minecraft:chest")),
                // In the tag, with no block entity.
                ("keepbe:bare", None),
            ] {
                seed(game, lp, old, kind);
                let custom_name = || sunrise_core::nbt::Tag::String("Larder".into());
                lp.common.lv.world.block_names.insert(KEY, custom_name());
                let before = generation(lp);
                write(game, lp, "keepbe:vault");
                assert_eq!(
                    lp.common.lv.world.block(4, 64, 4),
                    state(game, "keepbe:vault")
                );
                assert_eq!(entity(lp), fresh_vault(), "{path} from {old}");
                assert_ne!(generation(lp), before, "{path} from {old}");
                assert_eq!(dropped(lp), 0, "{path} from {old} drops nothing");
                assert_eq!(
                    lp.common.lv.world.block_names.get(&KEY),
                    None,
                    "{path} from {old} clears custom name"
                );
            }
            // The one it gets is its own: a write of the same block keeps it and its name.
            let own = generation(lp);
            let custom_name = sunrise_core::nbt::Tag::String("Larder".into());
            lp.common
                .lv
                .world
                .block_names
                .insert(KEY, custom_name.clone());
            let vault = state(game, "keepbe:vault");
            game.level_set(lp, AT, vault).unwrap();
            assert_eq!(generation(lp), own, "{path}");
            assert_eq!(
                lp.common.lv.world.block_names.get(&KEY),
                Some(&custom_name),
                "{path} keeps custom name on same block"
            );
        }

        // A block entity taken out for its own tick is kept, and goes back in after the write.
        seed(game, lp, "keepbe:copper_box", Some("keepbe:box_be"));
        let before = generation(lp);
        let (lease, taken) = lp.common.lv.world.block_entities.take(&KEY).unwrap();
        let exposed = state(game, "keepbe:exposed_box");
        game.level_set(lp, AT, exposed).unwrap();
        assert!(lp.common.lv.world.block_entities.is_taken(&KEY));
        assert!(lp.common.lv.world.block_entities.put(lease, taken));
        assert_eq!(entity(lp), Some(("keepbe:box_be".to_owned(), 7)));
        assert_eq!(generation(lp), before);

        // A comparator's stored output goes with its block entity, and stays with a kept one.
        let output = |lp: &ServerTurn| {
            let outputs = &lp.common.lv.block_ticks.comparator_outputs;
            outputs.get(&BlockPos::new(4, 64, 4)).copied()
        };
        seed(game, lp, "keepbe:comparator_a", None);
        (lp.common.lv.block_ticks.comparator_outputs).insert(BlockPos::new(4, 64, 4), 9);
        let kept = state(game, "keepbe:comparator_b");
        game.level_set(lp, AT, kept).unwrap();
        assert_eq!(output(lp), Some(9), "a kept comparator's output stays");
        let other = state(game, "keepbe:comparator_a");
        game.level_set(lp, AT, other).unwrap();
        assert_eq!(output(lp), None, "one not kept takes its output with it");

        // The same chest drops its items when the new block does not keep its block entity.
        seed(game, lp, "minecraft:chest", Some("minecraft:chest"));
        let stone = state(game, "minecraft:stone");
        game.level_set(lp, AT, stone).unwrap();
        assert_eq!(entity(lp), None);
        assert_eq!(dropped(lp), 1);
    });
}

/// The same rules for a mod's `set_block` in a transaction: the block entity is right as soon as
/// the write returns, the commit leaves it and drops nothing, and an abort puts the old one back.
#[test]
#[ignore = "daily"]
fn a_transactional_write_keeps_replaces_or_makes_the_block_entity_at_once() {
    if run_fresh_cases(
        "game::server_side::keep_block_entity_tests::a_transactional_write_keeps_replaces_or_makes_the_block_entity_at_once",
        "SUNRISE_KEEP_BE_TRANSACTION_CHILD",
        &["transaction"],
    ) {
        return;
    }
    with_keep_be_game("transaction", |game, lp| {
        let kept = Some(("keepbe:box_be".to_owned(), 7));
        for (old, kind, new, expected) in [
            (
                "keepbe:copper_box",
                Some("keepbe:box_be"),
                "keepbe:exposed_box",
                kept,
            ),
            (
                "keepbe:copper_box",
                Some("keepbe:box_be"),
                "keepbe:vault",
                fresh_vault(),
            ),
            (
                "minecraft:chest",
                Some("minecraft:chest"),
                "keepbe:vault",
                fresh_vault(),
            ),
            ("keepbe:bare", None, "keepbe:vault", fresh_vault()),
        ] {
            let stays = new == "keepbe:exposed_box";
            for commit in [false, true] {
                let case = format!("{old} to {new}, commit {commit}");
                seed(game, lp, old, kind);
                let (before, first) = (entity(lp), generation(lp));
                let done = game.storage_transaction(lp, |game, lp, _| {
                    mod_set_block(game, lp, new);
                    assert_eq!(entity(lp), expected, "{case}: read right after the write");
                    assert_eq!(generation(lp) == first, stays, "{case}: in the transaction");
                    let level = game.level(lp, "minecraft:overworld").unwrap();
                    assert!(game.block_entity(lp, level, AT).is_some(), "{case}");
                    if commit { Ok(()) } else { Err(()) }
                });
                assert_eq!(done.is_ok(), commit);
                if commit {
                    assert_eq!(lp.common.lv.world.block(4, 64, 4), state(game, new));
                    assert_eq!(entity(lp), expected, "{case}");
                    assert_eq!(generation(lp) == first, stays, "{case}");
                } else {
                    assert_eq!(lp.common.lv.world.block(4, 64, 4), state(game, old));
                    assert_eq!(entity(lp), before, "{case}");
                    assert_eq!(generation(lp), first, "{case}");
                }
                assert_eq!(dropped(lp), 0, "{case} drops nothing");
            }
        }

        // Removed without side effects by the first write, the chest drops nothing for the next.
        seed(game, lp, "minecraft:chest", Some("minecraft:chest"));
        let done = game.storage_transaction(lp, |game, lp, _| {
            mod_set_block(game, lp, "keepbe:vault");
            mod_set_block(game, lp, "minecraft:stone");
            Ok::<_, ()>(())
        });
        assert_eq!(done, Ok(()));
        assert_eq!(entity(lp), None);
        assert_eq!(dropped(lp), 0);

        // A block that does not keep it drops the items once, at the commit.
        seed(game, lp, "minecraft:chest", Some("minecraft:chest"));
        let done = game.storage_transaction(lp, |game, lp, _| {
            mod_set_block(game, lp, "minecraft:stone");
            Ok::<_, ()>(())
        });
        assert_eq!(done, Ok(()));
        assert_eq!(dropped(lp), 1);
    });
}
