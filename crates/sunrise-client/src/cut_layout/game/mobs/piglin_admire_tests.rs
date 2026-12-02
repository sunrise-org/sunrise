use sunrise_gameplay::game::native_entity_refs::tests::with_game;
use sunrise_items::items::ItemStack;
use sunrise_sim::mobs::finalize::{OFFHAND, item_stack};

fn stack(sword: bool) -> ItemStack {
    sunrise_items::item_data::parse_stack(if sword {
        r#"{id:"minecraft:golden_sword",count:1,components:{"minecraft:custom_name":"Blade","minecraft:enchantments":{"minecraft:sharpness":3}}}"#
    } else {
        r#"{id:"minecraft:gold_ingot",count:1,components:{"minecraft:custom_name":"Tribute"}}"#
    }).unwrap().unwrap()
}

#[test]
#[ignore = "daily"]
fn piglin_admire_preserves_components_on_death_and_finish() {
    mod_platform::testing::with_mods(Vec::new().into(), || {
        with_game(|g| {
            g.with_turn(|g, lp| {
                g.build_registries();
                let loot = sunrise_world::loot::LootData::load(
                    &g.options.resources,
                    &Default::default(),
                    g.res.item_defaults(),
                )
                .unwrap();
                g.server.server_loot.0.set(Some(std::sync::Arc::new(loot)));
                g.set_allow_commands(true);
                lp.common.lv.world.chunks.insert(
                    (0, 0),
                    std::sync::Arc::new(sunrise_level::chunk::Chunk::empty(0, 0)),
                );
                for sword in [true, false] {
                    lp.common.lv.entities.mobs.clear();
                    lp.common.lv.entities.dropped.clear();
                    assert!(g.run_command(
                        lp,
                        "summon minecraft:piglin 0 100 0 {IsImmuneToZombification:1b}"
                    ));
                    lp.common.lv.entities.mobs[0].extra.set_main_hand(None);
                    lp.common.lv.entities.mobs[0].extra.age = 0;
                    let expected = stack(sword);
                    if sword {
                        let id = lp.common.lv.entities.mobs[0].core.id;
                        g.creatures.ticked.insert(id);
                        g.spawn_item(lp, expected.clone(), [0.0, 100.0, 0.0], [0.0; 3], 0);
                        g.piglin_pickups(lp);
                    } else {
                        assert!(g.give_piglin(lp, 0, &expected));
                    }
                    let held = item_stack(&lp.common.lv.entities.mobs[0], OFFHAND).unwrap();
                    assert!(held.same_item_same_components(&expected));
                    assert_eq!(held.count, 1);
                    let corpse = lp.common.lv.entities.mobs[0].clone();
                    g.mob_die(lp, &corpse);
                    assert!(lp.common.lv.entities.dropped.iter().any(
                        |d| d.stack.count == 1 && d.stack.same_item_same_components(&expected)
                    ));
                    if sword {
                        let id = lp.common.lv.entities.mobs[0].core.id;
                        g.finish_admiring(lp, id);
                        let kept = item_stack(&lp.common.lv.entities.mobs[0], 0).unwrap();
                        assert!(kept.same_item_same_components(&expected));
                        assert_eq!(kept.count, 1);
                    }
                }
            })
        })
    });
}

#[test]
#[ignore = "daily"]
fn piglin_admire_hit_keeps_baby_gold_and_cancels_adult_barter() {
    mod_platform::testing::with_mods(Vec::new().into(), || {
        with_game(|g| {
            g.with_turn(|g, lp| {
                g.build_registries();
                let loot = sunrise_world::loot::LootData::load(
                    &g.options.resources,
                    &Default::default(),
                    g.res.item_defaults(),
                )
                .unwrap();
                g.server.server_loot.0.set(Some(std::sync::Arc::new(loot)));
                g.set_allow_commands(true);
                lp.common.lv.world.chunks.insert(
                    (0, 0),
                    std::sync::Arc::new(sunrise_level::chunk::Chunk::empty(0, 0)),
                );
                for baby in [true, false] {
                    lp.common.lv.entities.mobs.clear();
                    lp.common.lv.entities.dropped.clear();
                    assert!(g.run_command(
                        lp,
                        "summon minecraft:piglin 0 100 0 {IsImmuneToZombification:1b}"
                    ));
                    lp.common.lv.entities.mobs[0].extra.age = if baby { -24000 } else { 0 };
                    lp.common.lv.entities.mobs[0].extra.set_main_hand(None);
                    let id = lp.common.lv.entities.mobs[0].core.id;
                    g.creatures.ticked.insert(id);
                    g.spawn_item(
                        lp,
                        ItemStack::new("minecraft:gold_ingot", 1),
                        [0.0, 100.0, 0.0],
                        [0.0; 3],
                        0,
                    );
                    g.piglin_pickups(lp);
                    assert!(item_stack(&lp.common.lv.entities.mobs[0], OFFHAND).is_some());
                    sunrise_sim::mobs::ai::after_hurt(
                        &mut lp.common.lv.entities.mobs[0],
                        &sunrise_sim::mobs::Damage::player([1.0, 100.0, 0.0]),
                    );
                    let events = std::mem::take(&mut lp.common.lv.entities.mobs[0].outbox);
                    g.handle_mob_events(lp, events).unwrap();
                    assert!(item_stack(&lp.common.lv.entities.mobs[0], OFFHAND).is_none());
                    assert_eq!(
                        lp.common.lv.entities.mobs[0].extra.main_hand_id(),
                        baby.then_some("minecraft:gold_ingot")
                    );
                    assert!(lp.common.lv.entities.dropped.is_empty());
                }
            })
        })
    });
}

use sunrise_gameplay_common::game::chat_common::ChatCommonGameExt1 as _;

use sunrise_gameplay_common::game::creatures::ModGameExt1 as _;
