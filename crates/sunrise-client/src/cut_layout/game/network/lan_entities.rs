#![cfg(test)]
#[cfg(test)]
pub(crate) mod tests {
    macro_rules! pending {
        ($list:expr) => {{
            let list = &mut $list;
            let mut owner = list.remove(list.len() - 1);
            owner.id = 0;
            list.push(owner);
        }};
    }

    macro_rules! pending_core {
        ($list:expr) => {{
            let list = &mut $list;
            let mut owner = list.remove(list.len() - 1);
            owner.core.id = 0;
            list.push(owner);
        }};
    }

    #[cfg(feature = "client")]
    #[test]
    #[ignore = "daily"]
    fn tracking_ids_preserve_all_family_interleaving() {
        sunrise_gameplay::game::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
                for (kind, nbt) in [
                    ("minecraft:tnt", "{fuse:80s}"),
                    (
                        "minecraft:falling_block",
                        "{BlockState:{Name:\"minecraft:sand\"},Time:1}",
                    ),
                    ("minecraft:arrow", "{}"),
                    ("minecraft:trident", "{}"),
                    ("minecraft:firework_rocket", "{LifeTime:20}"),
                    ("minecraft:end_crystal", "{}"),
                    (
                        "minecraft:ominous_item_spawner",
                        "{item:{id:\"minecraft:stone\",count:1}}",
                    ),
                    ("minecraft:area_effect_cloud", "{Duration:200,Radius:3.0f}"),
                ] {
                    game.summon_with_nbt(lp, kind, [1.0, 70.0, 1.0], nbt)
                        .unwrap();
                }
                pending_core!(lp.common.lv.entities.tnts);
                pending_core!(lp.common.lv.entities.falling);
                pending_core!(lp.common.lv.entities.projectiles);
                pending_core!(lp.common.lv.entities.tridents);
                pending_core!(lp.common.lv.entities.rockets);
                pending!(lp.common.lv.entities.crystals);
                pending!(lp.common.lv.entities.ominous_spawners);
                pending!(lp.common.lv.entities.breath_clouds);
                lp.common.lv.entities.bolts.push(
                    sunrise_gameplay_common::game::lightning_common::Bolt::new(
                        0,
                        [1.0, 70.0, 1.0],
                        true,
                    )
                    .0,
                );
                sunrise_client_gameplay::game::client_side::potions::add_remote_thrown(
                    &mut game.potions,
                    0,
                    "minecraft:splash_potion",
                    Default::default(),
                    Default::default(),
                );
                game.end.add_remote_eye(0, [1.0, 70.0, 1.0], [0.0; 3]);
                let base = game.server.next_entity;
                let joined = lp.common.lv.persist.joined_seq;
                let announced = lp.common.lv.persist.live.clone();
                let mut slots =
                    crate::game::entity_server::taken_pass_tests::SlotIdentities::default();
                for _ in 0..2 {
                    game.lan_assign_ids(lp);
                    let ids = [
                        lp.common.lv.entities.tnts[0].core.id,
                        lp.common.lv.entities.falling[0].core.id,
                        lp.common.lv.entities.projectiles[0].core.id,
                        lp.common.lv.entities.tridents[0].core.id,
                        lp.common.lv.entities.rockets[0].core.id,
                        lp.common.lv.entities.crystals[0].id,
                        lp.common.lv.entities.bolts[0].id,
                        lp.common.lv.entities.ominous_spawners[0].id,
                        *sunrise_gameplay::game::server_side::potions_server::thrown_ids(
                            &mut game.common.potions,
                        )
                        .next()
                        .unwrap(),
                        *game.common.end.eye_ids().next().unwrap(),
                        lp.common.lv.entities.breath_clouds[0].id,
                    ];
                    assert_eq!(
                        ids,
                        std::array::from_fn::<_, 11, _>(|i| base + i as u32 + 1)
                    );
                    assert_eq!(game.server.next_entity, base + 11);
                    assert_eq!(lp.common.lv.persist.joined_seq, joined);
                    assert_eq!(lp.common.lv.persist.live, announced);
                    let epoch = game.native_lifecycle.epoch().unwrap();
                    slots.observe(&mut lp.common.lv.entities.falling, epoch, |f| f.core.id);
                    lp.common.lv.entities.projectiles.for_each_mut(|p| {
                        let id = p.core.id;
                        slots.observe_one(p, epoch, id);
                    });
                }
            })
        });
    }
    #[test]
    #[ignore = "daily"]
    fn tracking_ids_refuse_bound_zero_owners() {
        for kind in ["minecraft:falling_block", "minecraft:arrow"] {
            sunrise_gameplay::game::native_entity_refs::tests::with_game(|game| {
                game.with_turn(|game, lp| {
                    let nbt = if kind == "minecraft:arrow" {
                        "{}"
                    } else {
                        "{BlockState:{Name:\"minecraft:sand\"},Time:1}"
                    };
                    game.summon_with_nbt(lp, kind, [1.0, 70.0, 1.0], nbt)
                        .unwrap();
                    let epoch = game.native_lifecycle.epoch().unwrap();
                    let mut slots =
                        crate::game::entity_server::taken_pass_tests::SlotIdentities::default();
                    if kind == "minecraft:arrow" {
                        pending_core!(lp.common.lv.entities.projectiles);
                        lp.common
                            .lv
                            .entities
                            .projectiles
                            .for_each_mut(|p| slots.observe_one(p, epoch, 0));
                    } else {
                        pending_core!(lp.common.lv.entities.falling);
                        slots.observe(&mut lp.common.lv.entities.falling, epoch, |f| f.core.id);
                    }
                    let before = game.server.next_entity;
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        game.lan_assign_ids(lp)
                    }));
                    assert!(result.is_err());
                    assert_eq!(game.server.next_entity, before);
                });
            });
        }
    }
    #[test]
    #[ignore = "daily"]
    fn tracking_ids_only_number_the_spawn_buffer_during_a_taken_pass() {
        macro_rules! check {
            ($game:ident, $lp:ident, $kind:expr, $nbt:expr, $list:expr) => {
                $game
                    .summon_with_nbt($lp, $kind, [1.0, 70.0, 1.0], $nbt)
                    .unwrap();
                pending!($list);
                let taken = $list.lift();
                $game
                    .summon_with_nbt($lp, $kind, [2.0, 70.0, 1.0], $nbt)
                    .unwrap();
                pending!($list);
                let base = $game.server.next_entity;
                $game.lan_assign_ids($lp);
                assert_eq!(taken[0].id, 0);
                assert_eq!($list[0].id, base + 1);
                $list.restore(taken, sunrise_sim::join_seq::RestoreOrder::SurvivorsFirst);
                $game.lan_assign_ids($lp);
                assert_eq!(
                    $list.iter().map(|p| p.id).collect::<Vec<_>>(),
                    [base + 2, base + 1]
                );
                assert_eq!($game.server.next_entity, base + 2);
            };
        }
        sunrise_gameplay::game::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
                game.summon_with_nbt(lp, "minecraft:arrow", [1.0, 70.0, 1.0], "{}")
                    .unwrap();
                pending_core!(lp.common.lv.entities.projectiles);
                let taken = game.take_entities(lp);
                game.summon_with_nbt(lp, "minecraft:arrow", [2.0, 70.0, 1.0], "{}")
                    .unwrap();
                pending_core!(lp.common.lv.entities.projectiles);
                let base = game.server.next_entity;
                game.lan_assign_ids(lp);
                assert_eq!(lp.common.lv.entities.projectiles[0].core.id, base + 1);
                game.restore_entities(lp, taken);
                assert_eq!(lp.common.lv.entities.projectiles[0].core.id, 0);
                game.lan_assign_ids(lp);
                assert_eq!(
                    lp.common
                        .lv
                        .entities
                        .projectiles
                        .iter()
                        .map(|p| p.core.id)
                        .collect::<Vec<_>>(),
                    [base + 2, base + 1]
                );
                assert_eq!(game.server.next_entity, base + 2);
            });
        });
        sunrise_gameplay::game::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
                check!(
                    game,
                    lp,
                    "minecraft:area_effect_cloud",
                    "{Duration:200,Radius:3.0f}",
                    lp.common.lv.entities.breath_clouds
                );
            });
        });
        sunrise_gameplay::game::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
                check!(
                    game,
                    lp,
                    "minecraft:ominous_item_spawner",
                    "{}",
                    lp.common.lv.entities.ominous_spawners
                );
            });
        });
    }
    #[test]
    #[ignore = "daily"]
    fn late_dragon_ids_reserve_parts_before_crystals() {
        sunrise_gameplay::game::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
                game.summon_with_nbt(lp, "minecraft:ender_dragon", [1.0, 70.0, 1.0], "{}")
                    .unwrap();
                let mut dragon = lp.common.lv.entities.dragon.extract().unwrap();
                dragon.id = 0;
                assert!(lp.common.lv.entities.dragon.install(dragon).is_ok());
                for _ in 0..2 {
                    game.summon_with_nbt(lp, "minecraft:end_crystal", [1.0, 70.0, 1.0], "{}")
                        .unwrap();
                    pending!(lp.common.lv.entities.crystals);
                }
                let base = game.server.next_entity;
                for _ in 0..2 {
                    game.assign_dragon_and_crystal_ids(lp);
                    assert_eq!(lp.common.lv.entities.dragon.as_ref().unwrap().id, base + 1);
                    assert_eq!(
                        lp.common
                            .lv
                            .entities
                            .crystals
                            .iter()
                            .map(|c| c.id)
                            .collect::<Vec<_>>(),
                        [base + 10, base + 11]
                    );
                    assert_eq!(game.server.next_entity, base + 11);
                    game.lan_assign_ids(lp);
                    assert_eq!(game.server.next_entity, base + 11);
                }
            })
        });
    }
    #[test]
    #[ignore = "daily"]
    fn resident_display_metadata_matches_the_loaded_fields() {
        use sunrise_protocol::{
            entity_data::{Value, serializer},
            item::Stack,
        };

        sunrise_gameplay::game::native_entity_refs::tests::with_game(|game| {
            let stairs = game
                .block_state_id("minecraft:oak_stairs[facing=east]")
                .unwrap();
            let glass = game.block_state_id("minecraft:glass").unwrap();
            let cases = [
                (
                    "minecraft:text_display",
                    r#"{text:{text:"Shop",color:"gold"},billboard:"center",line_width:120}"#,
                    (24, serializer::INT, Value::Int(120)),
                    r#"{text:{text:"Sold out",bold:1b},billboard:"center",background:0}"#,
                    (25, serializer::INT, Value::Int(0)),
                ),
                (
                    "minecraft:block_display",
                    r#"{block_state:{Name:"minecraft:oak_stairs",Properties:{facing:"east"}}}"#,
                    (23, serializer::BLOCK_STATE, Value::Id(stairs.0 as i32)),
                    r#"{block_state:{Name:"minecraft:glass"},brightness:{sky:15,block:3}}"#,
                    (23, serializer::BLOCK_STATE, Value::Id(glass.0 as i32)),
                ),
                (
                    "minecraft:item_display",
                    r#"{item:{id:"minecraft:diamond",count:3},item_display:"gui"}"#,
                    (
                        23,
                        serializer::ITEM_STACK,
                        Value::Item(Some(Stack::new(1, 3))),
                    ),
                    r#"{item:{id:"minecraft:apple",count:1},item_display:"head",glow_color_override:255}"#,
                    (
                        23,
                        serializer::ITEM_STACK,
                        Value::Item(Some(Stack::new(2, 1))),
                    ),
                ),
            ];
            for (kind, first, first_meta, second, second_meta) in cases {
                for (nbt, expected) in [
                    (first, &first_meta),
                    (second, &second_meta),
                    (first, &first_meta),
                ] {
                    let tag = sunrise_command::snbt::parse_fully(nbt).unwrap();
                    let display = game.read_display_nbt(kind, &tag).unwrap();
                    // Each new viewer gets the live fields, even when pairing is repeated.
                    for _ in 0..2 {
                        let mut metadata = Vec::new();
                        display.append_metadata(
                            None,
                            false,
                            |stack| {
                                let id = match &*stack.item {
                                    "minecraft:diamond" => 1,
                                    "minecraft:apple" => 2,
                                    item => panic!("unexpected stack {item}"),
                                };
                                Some(Stack::new(id, stack.count as i32))
                            },
                            &mut metadata,
                        );
                        assert!(metadata.contains(expected), "{kind}: {metadata:?}");
                    }
                }
            }
        });
    }
}
