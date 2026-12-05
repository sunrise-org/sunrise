#![cfg(test)]
use mod_api::{DragonPhase, DragonRef, EntityRef};
use sunrise_gameplay_common::game::dragon_common::Dragon;
use sunrise_gameplay_common::game::native_entity_motion_values::NativeEntityMotionValuesGameExt1 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt5 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt6 as _;

#[cfg(test)]
mod tests {
    use super::super::native_entity_refs::tests::{with_game, with_resident_game};
    use super::*;
    use mod_api::{EntityReadError, MobRef, WorldEpoch};
    use std::ops::ControlFlow;
    use sunrise_core::geometry::Vec3;
    use sunrise_core::nbt::Tag;
    use sunrise_gameplay_common::game::Dim;
    use sunrise_gameplay_common::game::test_fixtures::{
        collect_entity_visit, fixture_resident_column,
    };
    use sunrise_protocol::entity_data::{Value, serializer};
    use sunrise_sim::{entities::ArmorStand, mobs::Mob};

    fn dragon_in(
        game: &mut sunrise_gameplay::game::ServerGame<'_>,
        lp: &mut sunrise_gameplay::game::server_side::ServerTurn,
    ) -> (EntityRef, DragonRef) {
        let mut dragon = Dragon::new(Vec3::ZERO, 0.0, 0);
        dragon.id = 15;
        lp.common.lv.entities.dragon.replace(dragon);
        let entity = game.entity(lp, 15).unwrap();
        (entity, game.dragon(lp, entity).unwrap())
    }

    #[test]
    #[ignore = "daily"]
    fn dragon_target_change_can_be_cancelled() {
        struct Cancel;
        #[mod_api::__subscriptions]
        impl mod_api::Hooks for Cancel {
            fn living_change_target(
                &self,
                host: &dyn mod_api::Host,
                event: &mut mod_api::LivingChangeTargetEvent<'_>,
            ) -> mod_api::Flow {
                assert!(event.mob.living().health(host).is_some());
                mod_api::Flow::Cancel
            }
        }
        let mods = vec![mod_api::ModEntry::new("cancel-target", Box::new(Cancel))].into();
        mod_platform::testing::with_mods(mods, || {
            with_resident_game(|game| {
                game.with_turn(|game, lp| {
                    let (_, dragon) = dragon_in(game, lp);
                    assert!(!dragon.mob().set_target(
                        &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                        None
                    ));
                    assert_eq!(lp.common.lv.entities.dragon.as_ref().unwrap().target, None);
                });
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn the_dragon_is_a_mob_with_mob_state() {
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let kind = game
                    .res
                    .mob_types()
                    .get("minecraft:zombie")
                    .unwrap()
                    .clone();
                lp.common
                    .lv
                    .entities
                    .mobs
                    .push(Mob::new(12, kind.clone(), Vec3::ZERO, 0.0));
                let mut shielded = Mob::new(13, kind, Vec3::ZERO, 0.0);
                shielded.invulnerable_flag = true;
                lp.common.lv.entities.mobs.push(shielded);
                lp.common
                    .lv
                    .entities
                    .armor_stands
                    .push(ArmorStand::new(14, Vec3::ZERO, 0.0));
                let (entity, dragon) = dragon_in(game, lp);
                assert!(game.dragon(lp, game.entity(lp, 12).unwrap()).is_none());
                let mob = game.mob(lp, entity).unwrap();
                assert_eq!(mob, dragon.mob());
                assert_eq!(mob.living().entity(), entity);

                // Aggression is a synced mob flag; persistence is saved.
                assert_eq!(
                    mob.is_aggressive(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(false)
                );
                assert!(mob.set_aggressive(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    true
                ));
                assert_eq!(
                    mob.is_aggressive(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(true)
                );
                let state = game.lan_dragon_state(lp).unwrap();
                assert!(state.meta.contains(&(15, serializer::BYTE, Value::Byte(4))));
                assert!(mob.set_aggressive(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    false
                ));
                let state = game.lan_dragon_state(lp).unwrap();
                assert!(state.meta.iter().all(|m| m.0 != 15));
                assert_eq!(
                    mob.persistence_required(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(false)
                );
                assert!(mob.set_persistence_required(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp }
                ));
                assert_eq!(
                    mob.persistence_required(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(true)
                );
                let saved = lp.common.lv.entities.dragon.as_ref().unwrap().to_nbt(
                    [0; 4],
                    None,
                    &Default::default(),
                );
                assert_eq!(saved.get("PersistenceRequired"), Some(&Tag::Byte(1)));
                assert!(Dragon::from_nbt(&saved, 0).unwrap().persistent);
                // `getBooleanOr` takes any nonzero number as true.
                for (value, want) in [
                    (Tag::Byte(2), true),
                    (Tag::Int(1), true),
                    (Tag::Byte(0), false),
                ] {
                    let mut tag = saved.clone();
                    if let Tag::Compound(map) = &mut tag {
                        map.insert("PersistenceRequired".into(), value);
                    }
                    assert_eq!(Dragon::from_nbt(&tag, 0).unwrap().persistent, want);
                }

                // A target a mod set: valid mobs only, and it goes stale.
                let zombie = game.living(lp, game.entity(lp, 12).unwrap()).unwrap();
                let shield = game.living(lp, game.entity(lp, 13).unwrap()).unwrap();
                let stand = game.living(lp, game.entity(lp, 14).unwrap()).unwrap();
                assert_eq!(
                    mob.target(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );
                assert!(mob.set_target(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    Some(zombie)
                ));
                assert_eq!(
                    mob.target(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(zombie)
                );
                assert!(!mob.set_target(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    Some(shield)
                ));
                assert!(!mob.set_target(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    Some(stand)
                ));
                assert!(!mob.set_target(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    Some(dragon.mob().living())
                ));
                assert_eq!(
                    mob.target(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(zombie)
                );
                lp.common.lv.entities.mobs[0].invulnerable_flag = true;
                assert_eq!(
                    mob.target(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );
                lp.common.lv.entities.mobs[0].invulnerable_flag = false;
                assert_eq!(
                    mob.target(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(zombie)
                );
                assert!(mob.set_target(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    None
                ));
                assert_eq!(
                    mob.target(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );

                // The dragon flies by phase, so MobRef navigation calls are unavailable.
                assert!(!mob.move_to(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    [1.0, 1.0, 1.0],
                    1.0
                ));
                assert!(
                    !mob.stop(&mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp })
                );
                assert_eq!(
                    mob.is_done(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );

                let stale = MobRef::new(EntityRef::new(
                    WorldEpoch::new(entity.epoch().get() + 1),
                    15,
                ));
                assert!(!stale.set_aggressive(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    true
                ));
                assert_eq!(
                    stale.persistence_required(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );
                assert!(!stale.set_target(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    None
                ));
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn the_phase_is_read_set_synced_and_saved() {
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let (entity, dragon) = dragon_in(game, lp);
                // A constructed dragon (as with /summon) hovers; only the fight's
                // create_new_dragon switches it to the holding pattern.
                assert_eq!(
                    dragon.phase(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(DragonPhase::Hover)
                );
                for (i, phase) in [
                    DragonPhase::HoldingPattern,
                    DragonPhase::StrafePlayer,
                    DragonPhase::LandingApproach,
                    DragonPhase::Landing,
                    DragonPhase::Takeoff,
                    DragonPhase::SittingFlaming,
                    DragonPhase::SittingScanning,
                    DragonPhase::SittingAttacking,
                    DragonPhase::ChargingPlayer,
                    DragonPhase::Dying,
                    DragonPhase::Hover,
                ]
                .into_iter()
                .enumerate()
                {
                    assert_eq!(phase.id(), i as i32);
                    assert_eq!(DragonPhase::from_id(i as i32), Some(phase));
                    assert!(dragon.set_phase(
                        &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                        phase
                    ));
                    assert_eq!(
                        dragon.phase(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        Some(phase)
                    );
                    let state = game.lan_dragon_state(lp).unwrap();
                    let synced = state.meta.iter().find(|m| m.0 == 16);
                    if phase == DragonPhase::Hover {
                        assert_eq!(synced, None);
                    } else {
                        assert_eq!(synced, Some(&(16, serializer::INT, Value::Int(i as i32))));
                    }
                    let saved = lp.common.lv.entities.dragon.as_ref().unwrap().to_nbt(
                        [0; 4],
                        None,
                        &Default::default(),
                    );
                    assert_eq!(saved.get("DragonPhase"), Some(&Tag::Int(i as i32)));
                    let loaded = Dragon::from_nbt(&saved, 0).unwrap();
                    assert_eq!(loaded.native_phase(), phase);
                }
                assert_eq!(DragonPhase::from_id(11), None);
                assert_eq!(DragonPhase::from_id(-1), None);

                // Setting the phase it holds changes nothing, a strafe included.
                assert!(dragon.set_phase(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    DragonPhase::Hover
                ));
                assert_eq!(
                    dragon.phase(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(DragonPhase::Hover)
                );

                // The fight: unloaded until the End loads it, and only the End's.
                assert_eq!(
                    dragon.alive_crystals(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );
                assert_eq!(
                    dragon.previously_killed(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );
                lp.lv.fight.loaded = true;
                lp.lv.fight.alive_crystals = 3;
                lp.lv.fight.previously_killed = true;
                assert_eq!(
                    dragon.alive_crystals(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None,
                    "not in the End"
                );
                assert_eq!(
                    dragon.previously_killed(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );
                game.adopt_level_dim(lp, Dim::End).unwrap();
                // This fixture relocates the level in place rather than loading
                // another one. Rebind its owners to the new dimension as well.
                game.reset_entity_residency(lp);
                assert_eq!(
                    dragon.alive_crystals(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(3)
                );
                assert_eq!(
                    dragon.previously_killed(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(true)
                );

                let stale = DragonRef::new(EntityRef::new(
                    WorldEpoch::new(entity.epoch().get() + 1),
                    15,
                ));
                assert!(!stale.set_phase(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    DragonPhase::Landing
                ));
                assert_eq!(
                    stale.phase(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );
                assert_eq!(
                    stale.alive_crystals(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );
                lp.common.lv.entities.dragon.discard();
                assert_eq!(
                    dragon.phase(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );
                assert!(!dragon.set_phase(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    DragonPhase::Landing
                ));
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn leaving_flaming_discards_the_cloud_at_once() {
        use sunrise_gameplay_common::game::dragon_common::Breath;
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let (_, dragon) = dragon_in(game, lp);
                let cloud = |from_dragon| Breath {
                    attachment_lifetime: Default::default(),
                    join: Default::default(),
                    id: 0,
                    at: [0.0; 3],
                    motion: [0.0; 3],
                    fall_distance: 0.0,
                    fire_ticks: 0,
                    first_tick: true,
                    radius: 5.0,
                    age: 0,
                    duration: 200,
                    from_dragon,
                    victims: Vec::new(),
                    potion: None,
                };
                assert!(dragon.set_phase(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    DragonPhase::SittingFlaming
                ));
                lp.common.lv.entities.breath_clouds.push(cloud(true));
                lp.common.lv.entities.breath_clouds.push(cloud(false));
                assert!(dragon.set_phase(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    DragonPhase::Hover
                ));
                assert_eq!(
                    lp.common.lv.entities.breath_clouds.len(),
                    1,
                    "the flame cloud is gone"
                );
                assert!(!lp.common.lv.entities.breath_clouds[0].from_dragon);
                // Back in and out within one hook leaves nothing of the old cloud.
                assert!(dragon.set_phase(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    DragonPhase::SittingFlaming
                ));
                lp.common.lv.entities.breath_clouds.push(cloud(true));
                assert!(dragon.set_phase(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    DragonPhase::Hover
                ));
                assert!(dragon.set_phase(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    DragonPhase::SittingFlaming
                ));
                assert_eq!(lp.common.lv.entities.breath_clouds.len(), 1);
                // The gameplay path leaves the flag for the tick.
                lp.common.lv.entities.breath_clouds.push(cloud(true));
                lp.common
                    .lv
                    .entities
                    .dragon
                    .as_mut()
                    .unwrap()
                    .set_native_phase(DragonPhase::Hover);
                lp.common
                    .lv
                    .entities
                    .dragon
                    .as_mut()
                    .unwrap()
                    .set_native_phase(DragonPhase::SittingFlaming);
                game.tick_breath(lp);
                assert!(
                    lp.common
                        .lv
                        .entities
                        .breath_clouds
                        .iter()
                        .all(|c| !c.from_dragon)
                );
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn an_invulnerable_player_is_not_a_target() {
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let (entity, _) = dragon_in(game, lp);
                let mob = game.mob(lp, entity).unwrap();
                lp.common
                    .pl
                    .player
                    .set_live(sunrise_sim::motion::PlayerMotion::new(
                        game.motion,
                        Vec3::ZERO,
                    ));
                sunrise_gameplay::game::native_entity_refs::tests::bind_local_player(
                    game, lp, 30, 7,
                );
                let target = game.entity(lp, 30).unwrap();
                let living = game.living(lp, target).unwrap();
                assert!(mob.set_target(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    Some(living)
                ));
                lp.common.pl.player.as_mut().unwrap().invulnerable = true;
                assert_eq!(
                    mob.target(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );
                assert!(!mob.set_target(
                    &mut sunrise_gameplay::game::server_side::ServerAt { g: game, lp },
                    Some(living)
                ));
            });
        });
    }

    /// Part `i` of the test dragon: a position nothing else shares and, from
    /// vanilla's `EnderDragon` constructor, the part's width and height.
    fn part_fixture(i: usize) -> ([f64; 3], [f64; 2]) {
        const SIZES: [[f64; 2]; 8] = [
            [1.0, 1.0],
            [3.0, 3.0],
            [5.0, 3.0],
            [2.0, 2.0],
            [2.0, 2.0],
            [2.0, 2.0],
            [4.0, 2.0],
            [4.0, 2.0],
        ];
        let i_f = i as f64;
        (
            [100.0 + 10.0 * i_f, 70.0 + i_f, -20.0 + 0.5 * i_f],
            SIZES[i],
        )
    }

    fn place_parts(lp: &mut sunrise_gameplay_common::game::CommonTurn) {
        for i in 0..8 {
            let [x, y, z] = part_fixture(i).0;
            lp.lv.entities.dragon.as_mut().unwrap().parts[i].0 = Vec3::new(x, y, z);
        }
    }

    fn assert_parts_are_the_dragons_own<'g, G: sunrise_gameplay_common::game::SideGame<'g>>(
        game: &G,
        lp: &sunrise_gameplay_common::game::Turn<G::TurnSide>,
        dragon: EntityRef,
    ) {
        let at = game.at_ref(lp);
        let host = sunrise_gameplay_common::game::SideAtRef::as_host(&at);
        let parts = collect_entity_visit(|visit| dragon.visit_parts(host, visit)).unwrap();
        let ids: Vec<u32> = parts.iter().map(|part| part.id()).collect();
        assert_eq!(ids, (dragon.id() + 1..=dragon.id() + 8).collect::<Vec<_>>());
        assert_eq!(game.entity_is_multipart(lp, dragon), Some(true));
        for (i, part) in parts.iter().enumerate() {
            let ([x, y, z], [width, height]) = part_fixture(i);
            // The handle `entity` gives is the one `parts` listed.
            assert_eq!(game.entity(lp, part.id()), Some(*part));
            assert_ne!(*part, dragon);
            assert_eq!(game.entity_position(lp, *part), Some([x, y, z]));
            assert_eq!(
                game.entity_bounding_box(lp, *part),
                Some([
                    [x - width / 2.0, y, z - width / 2.0],
                    [x + width / 2.0, y + height, z + width / 2.0]
                ])
            );
            assert_eq!(
                game.entity_kind(lp, *part)
                    .and_then(|kind| kind.id(host))
                    .as_deref(),
                Some("minecraft:ender_dragon")
            );
            assert_eq!(game.entity_rotation(lp, *part), Some([0.0, 0.0]));
            assert_eq!(game.entity_delta_movement(lp, *part), Some([0.0; 3]));
            assert_eq!(game.entity_level(lp, *part), game.entity_level(lp, dragon));
            assert_eq!(game.entity_is_multipart(lp, *part), Some(false));
            assert_eq!(
                collect_entity_visit(|visit| part.visit_parts(host, visit)),
                Ok(Vec::new())
            );
            // Its rotation is none, so what is up for it is up.
            assert!(game.entity_up_vector(lp, *part).unwrap()[1] > 0.999_999);
            // No living entity, mob or dragon behind it.
            assert!(game.living(lp, *part).is_none());
            assert!(game.mob(lp, *part).is_none());
        }
        // The parent keeps its own place and has no box.
        assert_eq!(game.entity_position(lp, dragon), Some([0.0; 3]));
        assert_eq!(game.entity_bounding_box(lp, dragon), None);
    }

    #[test]
    #[ignore = "daily"]
    fn the_dragons_parts_resolve_as_entities_of_their_own() {
        with_game(|game| {
            game.with_turn(|game, lp| {
                fixture_resident_column(&mut lp.common.lv.world, (0, 0));
                let (entity, _) = dragon_in(game, lp);
                place_parts(&mut lp.common);
                assert_parts_are_the_dragons_own(game, lp, entity);
                let parts = collect_entity_visit(|visit| {
                    entity.visit_parts(
                        &sunrise_gameplay::game::server_side::ServerAtRef { g: game, lp: &*lp },
                        visit,
                    )
                })
                .unwrap();
                let mut visited = None;
                assert_eq!(
                    entity.visit_parts(
                        &sunrise_gameplay::game::server_side::ServerAtRef { g: game, lp: &*lp },
                        &mut |part| {
                            assert!(visited.replace(part).is_none());
                            ControlFlow::Break(())
                        }
                    ),
                    Ok(ControlFlow::Break(()))
                );
                assert_eq!(visited, Some(parts[0]));
                // If one part is temporarily out of the readable view, do not visit an earlier part.
                game.server.held_out.push(parts[7].id());
                assert_eq!(
                    entity.visit_parts(
                        &sunrise_gameplay::game::server_side::ServerAtRef { g: game, lp: &*lp },
                        &mut |_| panic!("partial dragon was visited")
                    ),
                    Err(EntityReadError::Unavailable)
                );
                assert_eq!(game.server.held_out.pop(), Some(parts[7].id()));
                assert!(parts.iter().all(|part| game.dragon(lp, *part).is_none()));
                // Only the eight ids after the dragon's are its parts.
                assert!(game.entity(lp, entity.id() - 1).is_none());
                assert!(game.entity(lp, entity.id() + 9).is_none());
                // A part cannot leave alone.
                assert!(!game.entity_discard(lp, parts[0]));
                assert!(
                    !game.entity_remove(lp, parts[7], mod_api::RemovalReason::Killed)
                        && game.entity(lp, parts[7].id()).is_some()
                );
                // A handle of an earlier open names nothing.
                let stale =
                    EntityRef::new(WorldEpoch::new(entity.epoch().get() + 1), parts[0].id());
                assert_eq!(game.entity_position(lp, stale), None);
                assert_eq!(game.entity_bounding_box(lp, stale), None);
                assert_eq!(game.entity_is_multipart(lp, stale), None);
                let stale_dragon = EntityRef::new(stale.epoch(), entity.id());
                assert_eq!(
                    collect_entity_visit(|visit| stale_dragon.visit_parts(
                        &sunrise_gameplay::game::server_side::ServerAtRef { g: game, lp: &*lp },
                        visit
                    )),
                    Err(EntityReadError::Stale)
                );
                // Parts cannot move independently of their parent, even without rotation.
                let before = game.entity_position(lp, parts[2]);
                assert!(!game.entity_teleport_to(lp, parts[2], [10.0, 80.0, 10.0], None));
                assert_eq!(game.entity_position(lp, parts[2]), before);
                // A dragon that is dying still has its parts.
                lp.common.lv.entities.dragon.as_mut().unwrap().health = 0.0;
                assert_eq!(game.entity_position(lp, parts[2]), Some(part_fixture(2).0));
                // A dragon a mod removed takes its parts with it, before the sweep.
                assert!(game.entity_discard(lp, entity));
                for part in &parts {
                    assert_eq!(game.entity_position(lp, *part), None);
                    assert!(game.entity(lp, part.id()).is_none());
                }
                assert_eq!(
                    collect_entity_visit(|visit| entity.visit_parts(
                        &sunrise_gameplay::game::server_side::ServerAtRef { g: game, lp: &*lp },
                        visit
                    )),
                    Err(EntityReadError::Stale)
                );
                game.native_removals_flush(lp);
                assert!(lp.common.lv.entities.dragon.is_none());
                for part in &parts {
                    assert_eq!(game.entity_bounding_box(lp, *part), None);
                }
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_dragon_that_has_no_id_yet_has_no_parts() {
        with_game(|game| {
            game.with_turn(|game, lp| {
                lp.common
                    .lv
                    .entities
                    .dragon
                    .replace(Dragon::new(Vec3::ZERO, 0.0, 0));
                // The ids after 0 are the player's and its neighbours', not parts.
                for id in 1..=8 {
                    assert!(game.level_dragon_part(lp, id).is_none());
                }
            })
        });
    }

    #[cfg(feature = "client")]
    #[test]
    #[ignore = "daily"]
    fn a_clients_dragon_parts_resolve_through_its_own_copy() {
        use super::super::native_entity_refs::tests::with_client_game;
        use sunrise_protocol::connection::Pipe;
        with_client_game(|game| {
            game.with_here(|game, lp| {
                let (client, _server) = Pipe::pair();
                game.connect_local(lp, client, "PartReadTest").unwrap();
                let remote = game.client.remote.as_mut().unwrap();
                remote.logged_in = true;
                remote.entity_id = 7;
                remote.profile = 42;
                lp.common
                    .pl
                    .player
                    .set_live(sunrise_sim::motion::PlayerMotion::new(
                        game.motion,
                        Vec3::ZERO,
                    ));
                game.spawn_entity(lp, 15, "minecraft:ender_dragon", [0.0; 3], [0.0; 3]);
                place_parts(&mut lp.common);
                // The server tells this client of the dragon alone; the parts are its copies of it.
                let dragon = game.entity(lp, 15).unwrap();
                assert_parts_are_the_dragons_own(game, lp, dragon);
                let parts = collect_entity_visit(|visit| {
                    dragon.visit_parts(
                        &sunrise_client_gameplay::game::client_side::ClientAtRef {
                            g: game,
                            lp: &*lp,
                        },
                        visit,
                    )
                })
                .unwrap();
                for part in &parts {
                    assert_eq!(
                        part.vehicle(&sunrise_client_gameplay::game::client_side::ClientAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        None
                    );
                    assert_eq!(
                        part.root_vehicle(
                            &sunrise_client_gameplay::game::client_side::ClientAtRef {
                                g: game,
                                lp: &*lp
                            }
                        ),
                        Some(*part)
                    );
                    assert_eq!(
                        part.is_passenger(
                            &sunrise_client_gameplay::game::client_side::ClientAtRef {
                                g: game,
                                lp: &*lp
                            }
                        ),
                        Some(false)
                    );
                    assert_eq!(
                        part.is_vehicle(&sunrise_client_gameplay::game::client_side::ClientAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        Some(false)
                    );
                    assert_eq!(
                        collect_entity_visit(|visit| part.visit_passengers(
                            &sunrise_client_gameplay::game::client_side::ClientAtRef {
                                g: game,
                                lp: &*lp
                            },
                            visit
                        )),
                        Ok(Vec::new())
                    );
                }
                // The window's own player is not one, and a stale handle is none.
                assert_eq!(game.entity(lp, 7).map(|e| e.id()), Some(7));
                let stale =
                    EntityRef::new(WorldEpoch::new(dragon.epoch().get() + 1), parts[3].id());
                assert_eq!(game.entity_position(lp, stale), None);
                game.client.remote.as_mut().unwrap().logged_in = false;
                assert_eq!(game.entity_position(lp, parts[3]), None);
            });
        });
    }
}
