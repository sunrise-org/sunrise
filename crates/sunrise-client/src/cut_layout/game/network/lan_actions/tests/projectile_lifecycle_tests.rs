//! Production residency regressions for projectile ownership.
#![cfg(feature = "client")]
#![cfg(test)]
use std::sync::{Arc, Mutex};
use sunrise_core::geometry::Vec3;
use sunrise_gameplay_common::game::{SideGame, Turn};
use sunrise_mod_runtime::attachments::{
    AttachmentType, Attachments, HasAttachmentLifetime, Holder, index::AttachmentIndex,
};
use sunrise_sim::{
    motion::PlayerMotion,
    projectiles::{Projectile, ProjectileKind},
};

fn arrow(id: u32, at: [f64; 3]) -> Projectile {
    let mut p = Projectile::new(
        ProjectileKind::Arrow {
            base_damage: 2.0,
            critical: false,
            effect: None,
        },
        Vec3::new(at[0], at[1], at[2]),
        None,
    );
    p.core.id = id;
    p
}

static VALUE: AttachmentType<i32> = AttachmentType {
    namespace: "test",
    name: "projectile_restore",
    default: || 0,
    codec: None,
    copy_on_death: false,
    sync_codec: None,
};

fn exercise_restore<'g, G: SideGame<'g>>(
    game: &mut G,
    lp: &mut Turn<G::TurnSide>,
    path: usize,
    step: impl FnOnce(&mut G, &mut Turn<G::TurnSide>, [f64; 3]),
) {
    let at = [3.0, 64.0, 5.0];
    lp.common
        .lv
        .world
        .chunks
        .insert((0, 0), Arc::new(sunrise_level::chunk::Chunk::empty(0, 0)));
    lp.common
        .lv
        .block_ticks
        .add_empty_chunk(sunrise_core::position::ChunkPos::new(0, 0))
        .unwrap();
    lp.common.lv.entities.projectiles.push(arrow(71, at));
    lp.common
        .lv
        .entities
        .projectiles
        .update(0, |p| p.core.velocity = Vec3::new(0.3, 0.0, 0.0));
    let index = Arc::new(Mutex::new(AttachmentIndex::default()));
    let mut values = Attachments::default();
    VALUE.set(&mut values, Holder::Entity(71), 10).unwrap();
    let holder = mod_api::EntityRef::new(game.native_lifecycle.epoch().unwrap(), 71);
    let original = lp.common.lv.entities.projectiles.update(0, |p| {
        p.attachment_lifetime().bind(&mut values, &index, holder);
        p.attachment_lifetime().registration().unwrap()
    });
    let key = ("test".into(), "projectile_restore".into());
    let before = index.lock().unwrap().snapshot(&key);
    assert_eq!(before.len(), 1);
    step(game, lp, at);
    let current = lp
        .common
        .lv
        .entities
        .projectiles
        .update(0, |p| p.attachment_lifetime().registration().unwrap());
    assert!(original.same_registration(&current), "restore path {path}");
    assert_eq!(
        index.lock().unwrap().snapshot(&key).len(),
        1,
        "restore path {path}"
    );
    lp.common.lv.entities.projectiles.clear();
    assert!(index.lock().unwrap().snapshot(&key).is_empty());
    assert_eq!(before[0].entry.read(&VALUE), Ok(&10));
}

#[test]
#[ignore = "daily"]
fn projectile_restore_entries_keep_the_bound_arrow() {
    crate::game::native_entity_refs::tests::with_client_game(|game| {
        game.with_here(|game, lp| {
            exercise_restore(game, lp, 0, |game, lp, at| {
                game.tick_remote_projectiles(lp, |_, at| at);
                assert!(lp.common.lv.entities.projectiles[0].core.position.x > at[0]);
            });
        });
    });
    for path in 1..3 {
        sunrise_gameplay::game::native_guest_turn_tests::with_guests(|game| {
            game.with_turn(|game, lp| {
                exercise_restore(game, lp, path, |game, lp, at| {
                    // One takeable unbound arrow exercises the pickup branch while
                    // the bound, disallowed arrow must survive the same retain.
                    let mut picked = arrow(72, at);
                    let state = picked.arrow.as_mut().unwrap();
                    state.in_ground = true;
                    state.pickup = sunrise_sim::entities::arrows::Pickup::Allowed;
                    for id in [73, 74] {
                        lp.common.lv.entities.projectiles.push(arrow(id, at));
                    }
                    lp.common.lv.entities.projectiles.push(picked);
                    if path == 1 {
                        sunrise_gameplay::game::entity_server::taken_pass_tests::assert_projectile_spawn_survives(
                            game,
                            lp,
                            |game, lp| {
                                game.guest_arrows(lp, 0);
                            },
                        );
                    } else {
                        lp.common.pl.player = Some(Box::new(PlayerMotion::new(
                            game.motion,
                            Vec3::new(at[0], at[1], at[2]),
                        )));
                        sunrise_gameplay::game::entity_server::taken_pass_tests::assert_projectile_spawn_survives(
                            game,
                            lp,
                            |game, lp| {
                                game.touch_arrows(lp);
                            },
                        );
                    }
                    assert_eq!(
                        lp.common
                            .lv
                            .entities
                            .projectiles
                            .iter()
                            .map(|p| p.core.id)
                            .collect::<Vec<_>>(),
                        [71, 73, 74]
                    );
                });
            });
        });
    }
}
