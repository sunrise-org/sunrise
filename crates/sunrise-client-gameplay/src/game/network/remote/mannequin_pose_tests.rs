//! A mannequin's synched pose animates it as a player's does: `LivingEntity.isVisuallySwimming`
//! lays it down and `AvatarRenderer.getRenderOffset` lowers it while it crouches.
use super::previous_tests::add_entity;
use crate::game::client_side::native_client_session::tests::logged_client;
use crate::game::client_side::native_entity_refs::tests::with_client_game;
use sunrise_level::chunk::Chunk;
use sunrise_protocol::{
    entity_data::{Value, serializer},
    packets::play::{self, Clientbound},
};
use sunrise_sim::{pose::Pose, store::classes_generated::EntityC};

#[test]
#[ignore = "daily"]
fn a_mannequins_pose_lays_it_down_or_lowers_it() {
    const WIRE: i32 = 601;
    mod_platform::testing::with_mods(Default::default(), || {
        with_client_game(|game| {
            game.with_here(|game, lp| {
                let _server = logged_client(game, lp);
                game.client
                    .streaming
                    .insert_remote(&mut lp.common.lv.world, Chunk::empty(0, 0));
                let key = add_entity(game, lp, WIRE, "minecraft:mannequin");
                for (pose, lying, drop) in [
                    (Pose::Swimming, 1.0, 0.0),
                    (Pose::Crouching, 0.0, -0.125),
                    (Pose::FallFlying, 1.0, 0.0),
                    (Pose::Standing, 0.0, 0.0),
                ] {
                    game.handle_packet(
                        lp,
                        Clientbound::SetEntityData(play::SetEntityData {
                            id: WIRE,
                            values: vec![(
                                EntityC::DATA_POSE.index(),
                                serializer::POSE,
                                Value::Id(pose.id()),
                            )],
                        }),
                    )
                    .unwrap();
                    // `updateSwimAmount` takes 12 ticks at 0.09 each, and one more for the old amount.
                    for _ in 0..13 {
                        game.tick_remote_entities(lp, true);
                    }
                    let mob = lp.common.lv.bodies.mobs.get(key).unwrap();
                    let base = game.replica_base(key).unwrap();
                    assert_eq!(mob.extra.swim.amount(0.0), lying, "{pose:?}");
                    let offset =
                        sunrise_client::mobs::render::sample_render_offset(mob, &base, 0.0);
                    assert_eq!(offset.y, drop, "{pose:?}");
                }
            })
        })
    });
}
