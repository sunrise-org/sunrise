//! Falling blocks on a running client, and through the storage lifecycle both games share.
use std::sync::{Arc, Mutex};
use sunrise_core::{geometry::Vec3, position::BlockPos};
use sunrise_gameplay_common::game::{CommonGame, CommonTurn, FallingBlock};
use sunrise_mod_runtime::attachments::{
    AttachmentType, Attachments, HasAttachmentLifetime, Holder, index::AttachmentIndex,
};

static VALUE: AttachmentType<i32> = AttachmentType {
    namespace: "test",
    name: "falling_lifetime",
    default: || 0,
    codec: None,
    copy_on_death: false,
    sync_codec: None,
};

fn seed(game: &CommonGame, lp: &mut CommonTurn, entries: &[(u32, [f64; 3])]) {
    lp.lv.entities.falling.clear();
    let state = game
        .pack
        .assets
        .registry
        .default_state("minecraft:sand")
        .unwrap();
    for &(id, at) in entries {
        let pos = Vec3::new(at[0], at[1], at[2]);
        lp.lv.entities.falling.push(FallingBlock {
            size_answer: None,
            ground: Default::default(),
            fire_ticks: 0,
            sync_velocity: false,
            attachment_lifetime: Default::default(),
            rotation: [0.0; 2],
            core: sunrise_sim::entity_core::EntityCore::new(
                mod_api::__private::entity_types::FALLING_BLOCK,
                id,
                pos,
                Vec3::ZERO,
            ),
            state,
            blocks_building: true,
            start_pos: BlockPos::new(
                at[0].floor() as i32,
                at[1].floor() as i32,
                at[2].floor() as i32,
            ),
            previous: pos,
            age: 0,
            no_gravity: false,
            portal: Default::default(),
            drop_item: false,
            fall_distance: 0.0,
            stuck: Vec3::ZERO,
            damage: Default::default(),
            saved: None,
        });
    }
}

fn seed_remote(
    game: &mut sunrise_client_gameplay::game::ClientGame<'_>,
    entries: &[(u32, [f64; 3])],
) {
    game.with_here(|game, lp| {
        lp.common.lv.entities.falling.clear();
        let state = game
            .pack
            .assets
            .registry
            .default_state("minecraft:sand")
            .unwrap();
        for &(id, at) in entries {
            assert!(game.spawn_remote_projectile(
                lp,
                "minecraft:falling_block",
                &sunrise_protocol::packets::play::AddEntity {
                    id: id as i32,
                    uuid: u128::from(id),
                    kind: 0,
                    position: at,
                    velocity: [0.0; 3],
                    pitch: 0,
                    yaw: 0,
                    head_yaw: 0,
                    data: state.0 as i32,
                },
                (0.0, 0.0),
            ));
        }
    })
}

fn ids(lp: &CommonTurn) -> Vec<u32> {
    lp.lv.entities.falling.iter().map(|f| f.core.id).collect()
}

#[test]
#[ignore = "daily"]
fn falling_client_tick_commits_state_without_detaching_its_owner() {
    sunrise_client_gameplay::game::native_entity_refs::tests::with_game_role_client(
        crate::prepared_test_root::prepared_root(&[]),
        sunrise_gameplay_common::game::execution_role::ExecutionRole::Client,
        |game| {
            game.with_here(|game, lp| {
                lp.common
                    .lv
                    .world
                    .chunks
                    .insert((0, 0), Arc::new(sunrise_level::chunk::Chunk::empty(0, 0)));
                seed(game, &mut lp.common, &[(71, [0.5, 70.0, 0.5])]);
                let holder = mod_api::EntityRef::new(game.native_lifecycle.epoch().unwrap(), 71);
                let index = Arc::new(Mutex::new(AttachmentIndex::default()));
                let mut values = Attachments::default();
                VALUE.set(&mut values, Holder::Entity(71), 10).unwrap();
                let original = lp.common.lv.entities.falling.update(0, |f| {
                    f.attachment_lifetime().bind(&mut values, &index, holder);
                    f.attachment_lifetime().registration().unwrap()
                });
                let key = ("test".into(), "falling_lifetime".into());
                let before = index.lock().unwrap().snapshot(&key);
                assert_eq!(before.len(), 1);

                game.remote_projectile_data(
                    lp,
                    71,
                    &[(
                        8,
                        10,
                        sunrise_protocol::entity_data::Value::Pos([8, 90, -4]),
                    )],
                );
                assert_eq!(
                    lp.common.lv.entities.falling[0].start_pos,
                    BlockPos::new(8, 90, -4)
                );
                for age in 1..=3 {
                    let previous = lp.common.lv.entities.falling[0].core.position;
                    game.tick_remote_projectiles(lp, |_, at| at);
                    assert_eq!(lp.common.lv.entities.falling[0].age, age);
                    assert_eq!(lp.common.lv.entities.falling[0].previous, previous);
                    assert!(lp.common.lv.entities.falling[0].core.position.y < previous.y);
                    assert!(lp.common.lv.entities.falling[0].core.velocity.y < 0.0);
                }

                let current = lp
                    .common
                    .lv
                    .entities
                    .falling
                    .update(0, |f| f.attachment_lifetime().registration().unwrap());
                assert!(original.same_registration(&current));
                assert_eq!(index.lock().unwrap().snapshot(&key).len(), 1);
                assert_eq!(VALUE.get(&mut values, Holder::Entity(71)), Ok(10));
                // Exercise the production clear before any fixture cleanup can mask it.
                game.clear_remote_projectiles(lp);
                assert!(lp.common.lv.entities.falling.is_empty());
                assert!(index.lock().unwrap().snapshot(&key).is_empty());
                assert_eq!(before[0].entry.read(&VALUE), Ok(&10));
            });
        },
    );
}

#[test]
#[ignore = "daily"]
fn falling_lifecycle_commands_unload_park_and_remote() {
    use crate::game::server_side::entity_server::taken_pass_tests::{
        LifecycleFixture, RemoteLifecycle, SlotIdentities, run_remote_lifecycle,
    };
    let mut identities = SlotIdentities::default();
    LifecycleFixture {
        seed: |game, lp, entries| seed(game, &mut lp.common, entries),
        ids: |_, lp| ids(&lp.common),
        target: sunrise_gameplay_common::game::commands_common::Target::Falling,
        unloads_with_chunk: true,
        remote: None,
    }
    .run_with(|game, lp| {
        let epoch = game.native_lifecycle.epoch().unwrap();
        identities.observe(&mut lp.common.lv.entities.falling, epoch, |f| f.core.id);
    });
    run_remote_lifecycle(
        seed_remote,
        |game| game.with_here(|_game, lp| ids(&lp.common)),
        RemoteLifecycle {
            prepare: |game| game.with_here(|game, lp| game.clear_remote_projectiles(lp)),
            apply: |game, remove, _| {
                game.with_here(|game, lp| game.remove_remote_projectile(lp, remove))
            },
        },
    );
}
