#![cfg(test)]
use sunrise_gameplay_common::game::player_identity::PlayerIdentityGameExt1 as _;

#[cfg(test)]
mod attachment_membership_tests {
    use sunrise_core::geometry::Vec3;
    use sunrise_sim::{join_seq::Joined, mobs::Mob};
    use {
        crate::game::mod_api_host::*, sunrise_gameplay_common::game::mod_api_host::AttachmentAccess,
    };
    use {
        sunrise_gameplay::game::native_entity_refs::tests::with_game,
        sunrise_gameplay_common::game::commands_common::Target,
    };

    fn old_membership(
        game: &sunrise_gameplay::game::ServerGame<'_>,
        lp: &sunrise_gameplay::game::server_side::ServerTurn,
        id: u32,
    ) -> bool {
        use {
            sunrise_gameplay_common::game::entity::Entity as _,
            sunrise_gameplay_common::game::entity::entity_lists_of,
            sunrise_gameplay_common::game::entity::for_each_entity,
        };
        let mut found = false;
        for_each_entity!(entity_lists_of!(&lp.common), entity => {
            found |= entity.id() == id && !entity.is_removed();
        });
        found
            || game.entity_ids_off_walk(lp).any(|e| e == id)
            || game.level_dragon_part(lp, id).is_some()
    }
    fn assert_membership(
        game: &mut sunrise_gameplay::game::ServerGame<'_>,
        lp: &mut sunrise_gameplay::game::server_side::ServerTurn,
        id: u32,
    ) {
        assert_eq!(
            game.attachment_entity_exists(lp, id),
            old_membership(game, lp, id),
            "id {id}"
        );
    }
    #[test]
    #[ignore = "daily"]
    fn attachment_off_walk_membership_matches_old_walk() {
        with_game(|game| {
            game.with_turn(|game, lp| {
            game.reset_entity_residency(lp);
            macro_rules! summon {
                ($name:literal, $($field:tt).+ $(; $core:ident)?) => {{
                    game.summon_with_nbt(lp, concat!("minecraft:", $name), [0.5, 70.0, 0.5], "{}").unwrap();
                    game.lan_assign_ids(lp);
                    let id = lp.common$(.$field)+.last().unwrap().$($core .)?id;
                    assert_membership(game, lp, id);
                }};
            }
            summon!("pig", lv.entities.mobs; core);
            summon!("item_frame", lv.entities.item_frames);
            summon!("painting", lv.entities.paintings);
            for name in ["marker", "leash_knot"] {
                game.summon_with_nbt(lp, &format!("minecraft:{name}"), [0.5, 70.0, 0.5], "{}")
                    .unwrap();
                game.lan_assign_ids(lp);
                let id = game.test_last_other_id(lp);
                assert_membership(game, lp, id);
            }
            summon!("area_effect_cloud", lv.entities.breath_clouds);
            summon!("end_crystal", lv.entities.crystals);
            summon!("cushion", lv.entities.cushions);
            game.add_fangs(lp, [0.5, 70.0, 0.5], 0.0, 0, 0);
            let id = lp.common.lv.entities.fangs.list[0].id;
            assert_membership(game, lp, id);
            game.add_ominous_item_spawner(
                lp, sunrise_items::items::ItemStack::new("minecraft:stone", 1),
                [0.5, 70.0, 0.5],
                60,
            );
            let id = lp.common.lv.entities.ominous_spawners[0].id;
            assert_membership(game, lp, id);
            let fence = [0, 70, 0];
            game.tie_knot(lp, fence);
            let mob = lp.common.lv.entities.mobs[0].core.id;
            assert!(game.set_leash(
                lp, Target::Mob(mob),
                sunrise_sim::mobs::leash::Holder::Knot(fence),
                None
            ));
            let id = lp.common.lv.entities.knots[0].id;
            assert_membership(game, lp, id);
            // Also cover a player-tied natural knot, besides the explicitly summoned knot.
            let natural_fence = [3, 70, 3];
            assert!(game.set_leash(
                lp, Target::Mob(mob),
                sunrise_sim::mobs::leash::Holder::Player,
                None
            ));
            assert!(game.use_knot(lp, natural_fence, false));
            let id = lp.lv.knot_state.knot_ids[&natural_fence];
            assert_membership(game, lp, id);
            let mut player = sunrise_sim::motion::PlayerMotion::new(game.motion, Vec3::ZERO);
            player.entity_id = 880;
            lp.common.pl.player = Some(Box::new(player));
            game.bind_local_player_residency(lp);
            let player_id = lp.common.pl.player.as_ref().unwrap().entity_id as u32;
            assert_membership(game, lp, player_id);
            assert!(!old_membership(game, lp, player_id));
            game.install_fishing_hook(lp, sunrise_gameplay_common::game::fishing_common::Hook::remote(
                900,
                Vec3::ZERO,
                [1, 2, 3, 4],
            ));
            assert_membership(game, lp, 900);
            assert!(
                game.attachment_slot(lp, mod_api::Holder::Entity(900), AttachmentAccess::Existing)
                    .is_ok()
            );
            lp.common.lv.persist.removals.push(Target::Hook(900));
            assert_membership(game, lp, 900);
        });
        });
    }
    #[test]
    #[ignore = "daily"]
    fn attachment_guest_hook_membership_matches_old_walk() {
        sunrise_gameplay::game::native_guest_turn_tests::with_guests(|game| {
            game.with_turn(|game, lp| {
                for id in [12, 13] {
                    assert_membership(game, lp, id);
                    assert!(
                        !old_membership(game, lp, id),
                        "players are not entity attachment holders"
                    );
                }
                game.as_player(lp, 12, |game, lp| {
                    game.install_fishing_hook(
                        lp,
                        sunrise_gameplay_common::game::fishing_common::Hook::remote(
                            901,
                            Vec3::ZERO,
                            [5, 6, 7, 8],
                        ),
                    );
                    assert_membership(game, lp, 901);
                    assert!(
                        game.attachment_slot(
                            lp,
                            mod_api::Holder::Entity(901),
                            AttachmentAccess::Existing
                        )
                        .is_ok()
                    );
                })
                .unwrap();
                assert_membership(game, lp, 901);
                assert!(
                    game.attachment_slot(
                        lp,
                        mod_api::Holder::Entity(901),
                        AttachmentAccess::Existing
                    )
                    .is_ok()
                );
            });
        });
    }
    #[test]
    #[ignore = "daily"]
    fn attachment_membership_matches_old_walk() {
        with_game(|game| {
            game.with_turn(|game, lp| {
                game.reset_entity_residency(lp);
                let kind = game.res.mob_types().get("minecraft:pig").unwrap().clone();
                lp.common
                    .lv
                    .entities
                    .mobs
                    .push(Mob::new(410, kind, Vec3::ZERO, 0.0));
                let check =
                    |game: &sunrise_gameplay::game::ServerGame<'_>,
                     lp: &sunrise_gameplay::game::server_side::ServerTurn| {
                        for id in [0, 410, 999] {
                            assert_eq!(
                                game.attachment_entity_exists(lp, id),
                                old_membership(game, lp, id),
                                "id {id}"
                            );
                        }
                    };
                check(game, lp);
                lp.common
                    .lv
                    .entities
                    .paintings
                    .push(sunrise_sim::entities::Painting {
                        attachment_lifetime: Default::default(),
                        join: Default::default(),
                        id: 420,
                        pos: [0, 64, 0],
                        facing: 2,
                        variant: Some("minecraft:kebab".into()),
                        asset: None,
                        width: 1,
                        height: 1,
                        check_interval: 0,
                        ticks: 0,
                    });
                lp.common.lv.persist.removals.push(Target::Painting(420));
                assert_eq!(
                    game.attachment_entity_exists(lp, 420),
                    old_membership(game, lp, 420)
                );
                assert!(
                    game.attachment_slot(
                        lp,
                        mod_api::Holder::Entity(420),
                        AttachmentAccess::Existing
                    )
                    .is_ok()
                );
                assert!(
                    game.attachment_slot(lp, mod_api::Holder::Entity(420), AttachmentAccess::Store)
                        .is_err()
                );
                let join = lp.common.lv.entities.mobs[0].join_seq();
                let taken = lp.common.lv.entities.mobs.extract(join).unwrap();
                assert!(matches!(
                    game.attachment_slot(
                        lp,
                        mod_api::Holder::Entity(410),
                        AttachmentAccess::Existing
                    ),
                    Err(mod_api::AttachmentError::HolderBusy)
                ));
                lp.common.lv.entities.mobs.put_back(0, taken);
                let mut dragon =
                    sunrise_gameplay_common::game::dragon_common::Dragon::new(Vec3::ZERO, 0.0, 0);
                dragon.id = 500;
                lp.common.lv.entities.dragon.replace(dragon);
                for id in 500..=508 {
                    assert_eq!(
                        game.attachment_entity_exists(lp, id),
                        old_membership(game, lp, id)
                    );
                }
                lp.common.lv.persist.removals.push(Target::Dragon(500));
                for id in 500..=508 {
                    assert_eq!(
                        game.attachment_entity_exists(lp, id),
                        old_membership(game, lp, id)
                    );
                }
                lp.common.lv.persist.removals.push(Target::Mob(410));
                check(game, lp);
                lp.common
                    .lv
                    .persist
                    .destroying_vehicles
                    .insert(Target::Mob(410));
                check(game, lp);
                lp.common
                    .lv
                    .entities
                    .mobs
                    .update(0, |mob| mob.removed = true);
                check(game, lp);
                game.set_root_dim(lp, sunrise_gameplay_common::game::Dim::Nether)
                    .unwrap();
                check(game, lp);
                game.set_root_dim(lp, sunrise_gameplay_common::game::Dim::Overworld)
                    .unwrap();
                let holder = mod_api::Holder::Entity(999);
                game.entity_initialization.active = Some(
                sunrise_gameplay_common::game::entity_initialization_common::Construction::Holder(
                    holder,
                ),
            );
                assert!(
                    game.attachment_slot(lp, holder, AttachmentAccess::Existing)
                        .is_ok()
                );
                game.entity_initialization.active = None;
                assert!(
                    game.attachment_slot(lp, holder, AttachmentAccess::Existing)
                        .is_err()
                );
            });
        });
    }
    #[test]
    #[ignore = "manual attachment scaling benchmark; needs SUNRISE_TEST_RESOURCES"]
    fn attachment_entity_read_bench() {
        with_game(|game| {
            game.with_turn(|game, lp| {
                game.reset_entity_residency(lp);
                let kind = game.res.mob_types().get("minecraft:pig").unwrap().clone();
                for population in [300, 3000, 10000] {
                    while lp.common.lv.entities.mobs.len() < population {
                        let id = lp.common.lv.entities.mobs.len() as u32 + 100;
                        lp.common.lv.entities.mobs.push(Mob::new(
                            id,
                            kind.clone(),
                            Vec3::ZERO,
                            0.0,
                        ));
                    }
                    let holder = mod_api::Holder::Entity(100);
                    game.attachment_slot(lp, holder, AttachmentAccess::Existing)
                        .unwrap();
                    let start = std::time::Instant::now();
                    for _ in 0..100_000 {
                        std::hint::black_box(
                            game.attachment_slot(lp, holder, AttachmentAccess::Existing)
                                .unwrap(),
                        );
                    }
                    println!(
                        "attachment entity population={population} ns/read={:.2}",
                        start.elapsed().as_nanos() as f64 / 100_000.0
                    );
                }
            })
        });
    }
}
