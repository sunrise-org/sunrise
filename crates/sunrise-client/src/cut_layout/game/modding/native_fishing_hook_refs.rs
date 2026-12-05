#![cfg(test)]
use mod_api::EntityRef;
use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;

#[cfg(test)]
mod tests {
    use super::super::native_entity_refs::tests::{collect_game_entities_in, with_resident_game};
    use super::*;
    use mod_api::FishingHookRef;
    use mod_api::WorldEpoch;
    use sunrise_core::geometry::Vec3;
    use sunrise_gameplay_common::game::fishing_common::Hook;
    use sunrise_sim::{mobs::Mob, motion::PlayerMotion};

    #[test]
    #[ignore = "daily"]
    fn real_hook_lifetime_survives_a_body_loan_and_retires_only_at_physical_sweep() {
        use std::sync::{Arc, Mutex};
        use sunrise_mod_runtime::attachments::{
            AttachmentType, Attachments, HasAttachmentLifetime, Holder, index::AttachmentIndex,
        };
        static VALUE: AttachmentType<i32> = AttachmentType {
            namespace: "test",
            name: "hook_lifetime",
            default: || 0,
            codec: None,
            copy_on_death: false,
            sync_codec: None,
        };
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                game.options.dedicated = Some(Vec::new());
                let id = game.take_entity_id();
                game.install_fishing_hook(lp, Hook::remote(id, Vec3::ZERO, [1, 2, 3, 4]));
                let entity = game.entity(lp, id).unwrap();
                let index = Arc::new(Mutex::new(AttachmentIndex::<u32>::default()));
                let mut map = Attachments::default();
                VALUE.set(&mut map, Holder::Level, 7).unwrap();
                lp.common
                    .pl
                    .hook
                    .as_mut()
                    .unwrap()
                    .attachment_lifetime()
                    .bind(&mut map, &index, id);
                let key = ("test".into(), "hook_lifetime".into());
                let retained = index.lock().unwrap().snapshot(&key);
                assert_eq!(retained[0].holder, id);
                assert_eq!(retained[0].entry.read(&VALUE), Ok(&7));
                let held = lp.common.pl.hook.extract().unwrap();
                assert_eq!(index.lock().unwrap().snapshot(&key).len(), 1);
                lp.common.pl.hook.put_back(held);
                assert!(
                    entity.discard(&mut sunrise_gameplay::game::server_side::ServerAt {
                        g: game,
                        lp
                    })
                );
                assert!(lp.common.pl.hook.is_some());
                assert_eq!(index.lock().unwrap().snapshot(&key).len(), 1);
                game.native_removals_flush(lp);
                assert!(lp.common.pl.hook.is_none());
                assert!(index.lock().unwrap().snapshot(&key).is_empty());
                VALUE.set(&mut map, Holder::Level, 23).unwrap();
                assert!(index.lock().unwrap().snapshot(&key).is_empty());
                assert_eq!(VALUE.get(&mut map, Holder::Level), Ok(23));
                assert_eq!(retained[0].entry.read(&VALUE), Ok(&7));
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_cast_hook_narrows_reads_its_catch_and_goes_when_discarded() {
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                game.options.dedicated = Some(Vec::new());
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
                    .push(Mob::new(99, kind, Vec3::ZERO, 0.0));
                let mob = game.entity(lp, 99).unwrap();
                assert!(game.fishing_hook(lp, mob).is_none());

                let id = game.take_entity_id();
                game.install_fishing_hook(
                    lp,
                    Hook::remote(id, Vec3::new(3.0, 64.0, 3.0), [0, 0, 0, id as i32]),
                );
                let entity = game.entity(lp, id).unwrap();
                let hook = game.fishing_hook(lp, entity).unwrap();
                assert_eq!(hook.entity(), entity);
                assert_eq!(
                    hook.hooked_in(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );

                lp.common.pl.hook.as_mut().unwrap().set_hooked_in(99);
                assert_eq!(
                    hook.hooked_in(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(mob)
                );
                lp.common.lv.entities.mobs.clear();
                assert_eq!(
                    hook.hooked_in(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );

                // A box query finds it, as `Level.getEntities` does.
                let level = game.level(lp, lp.common.lv.dim().id()).unwrap();
                let found =
                    collect_game_entities_in(game, lp, level, [0.0, 60.0, 0.0], [6.0, 70.0, 6.0])
                        .unwrap();
                assert_eq!(found, vec![entity]);

                let stale = FishingHookRef::new(EntityRef::new(
                    WorldEpoch::new(entity.epoch().get() + 1),
                    id,
                ));
                assert_eq!(
                    stale.open_water(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );

                assert!(
                    entity.discard(&mut sunrise_gameplay::game::server_side::ServerAt {
                        g: game,
                        lp
                    })
                );
                assert!(game.fishing_hook(lp, entity).is_none());
                assert_eq!(
                    hook.open_water(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    None
                );
                game.native_removals_flush(lp);
                assert!(lp.common.pl.hook.is_none());
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_live_hook_keeps_its_uuid_across_memory_pruning() {
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                game.options.dedicated = Some(Vec::new());
                let id = game.take_entity_id();
                game.install_fishing_hook(lp, Hook::remote(id, Vec3::ZERO, [0, 0, 0, id as i32]));
                let entity = game.entity(lp, id).unwrap();
                let before = game.entity_uuid(lp, entity).unwrap();
                assert_eq!(before, u128::from(id));
                game.prune_entity_memory(lp);
                assert!(game.entity(lp, id).is_some());
                assert_eq!(game.entity_uuid(lp, entity), Some(before));
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_hook_belongs_to_the_player_who_cast_it() {
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                game.options.dedicated = Some(Vec::new());
                lp.common
                    .pl
                    .player
                    .set_live(PlayerMotion::new(game.motion, Vec3::ZERO));
                sunrise_gameplay::game::native_entity_refs::tests::bind_local_player(
                    game, lp, 20, 123,
                );
                let player = game.entity(lp, 20).unwrap();
                let id = game.take_entity_id();
                game.install_fishing_hook(lp, Hook::remote(id, Vec3::ZERO, [0, 0, 0, id as i32]));
                let hook = game.fishing_hook(lp, game.entity(lp, id).unwrap()).unwrap();
                assert_eq!(
                    hook.player_owner(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(player)
                );
                assert_eq!(
                    hook.open_water(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                    Some(true)
                );
            });
        });
    }
}
