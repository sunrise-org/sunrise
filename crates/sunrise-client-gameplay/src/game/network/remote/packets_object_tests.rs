use super::HeadRotationStep;
use crate::game::client_side::native_client_session::tests::logged_client;
use crate::game::client_side::native_entity_refs::tests::with_client_game;
use crate::game::{ClientGame, ClientTurn};
use sunrise_core::geometry::Vec3;
use sunrise_protocol::packets::play::{self, Clientbound as C, PositionPath, VecDelta};
use sunrise_sim::store::key::EntityKey;

fn add_zombie(game: &mut ClientGame<'_>, lp: &mut ClientTurn, id: i32) -> EntityKey {
    let remote = game.client.remote.as_mut().unwrap();
    // A sync interpolates only an entity whose chunk ticks, or a listed player.
    remote.level_players.insert(id, id as u128);
    let types = remote.builtin.get("minecraft:entity_type").unwrap();
    let kind = types.id("minecraft:zombie").unwrap();
    game.handle_packet(
        lp,
        C::AddEntity(play::AddEntity {
            id,
            uuid: id as u128,
            kind,
            position: [2.5, 64.0, 2.5],
            velocity: [0.0; 3],
            pitch: 0,
            yaw: 0,
            head_yaw: 0,
            data: 0,
        }),
    )
    .unwrap();
    let remote = game.client.remote.as_mut().unwrap();
    remote.level_players.insert(id, id as u128);
    game.client.replicas.key_by_wire_i32(id).unwrap()
}

fn move_to(id: i32, delta: VecDelta) -> C {
    C::MoveEntityPos(play::MoveEntityPos(play::MoveEntity {
        id,
        delta: Some(delta),
        rotation: None,
        on_ground: true,
    }))
}

fn sync(id: i32, path: PositionPath, head_yaw: f32) -> C {
    C::EntityPositionSync(play::EntityPositionSync {
        id,
        path,
        yaw: 0.0,
        pitch: 0.0,
        head_yaw,
        on_ground: true,
    })
}

#[test]
#[ignore = "daily"]
fn position_packets_start_immediately_turn_the_head_and_add_motion() {
    with_client_game(|game| {
        game.with_here(|game, lp| {
            let _server = logged_client(game, lp);
            // One tick into a walk from x 2.5 to 5.5, a stepped path to 8.5 arrives.
            for (id, synced, start_immediately, expected) in [
                (701, false, false, [4.5, 5.5, 8.5]),
                (702, false, true, [4.5, 6.5, 8.5]),
                (703, true, false, [4.5, 5.5, 8.5]),
                (704, true, true, [4.5, 6.5, 8.5]),
            ] {
                let key = add_zombie(game, lp, id);
                let walk = VecDelta::Linear([3 * 4096, 0, 0]);
                game.handle_packet(lp, move_to(id, walk)).unwrap();
                let step = |game: &mut ClientGame<'_>| {
                    let pose = game.client.replicas.live_pose_mut(key).unwrap();
                    let at = pose.stepped.as_mut().unwrap().interpolate().unwrap();
                    (at.position[0] * 1000.0).round() / 1000.0
                };
                assert_eq!(step(game), 3.5);
                let packet = if synced {
                    let steps = vec![([8.5, 64.0, 2.5], 1)];
                    sync(id, PositionPath::Stepped(steps, start_immediately), 0.0)
                } else {
                    let steps = vec![([3 * 4096, 0, 0], 1)];
                    move_to(id, VecDelta::Stepped(steps, start_immediately))
                };
                game.handle_packet(lp, packet).unwrap();
                assert_eq!([0; 3].map(|_| step(game)), expected, "entity {id}");
            }

            let key = add_zombie(game, lp, 705);
            let at = PositionPath::Linear([2.5, 64.0, 2.5]);
            game.handle_packet(lp, sync(705, at, 33.3)).unwrap();
            let pose = game.client.replicas.live_pose_mut(key).unwrap();
            let target = HeadRotationStep {
                target: 33.3,
                steps: 3,
            };
            assert_eq!(pose.head_step, Some(target));
            let head = pose.head_step.as_mut().unwrap();
            let turned = (0..3).fold(0.0, |yaw, _| head.step(yaw));
            assert_eq!(turned, 33.3);

            for impulse in [[1.0, 2.0, -3.0], [f64::MAX, f64::INFINITY, 0.0]] {
                game.handle_packet(
                    lp,
                    C::AddEntityMotion(play::AddEntityMotion { id: 705, impulse }),
                )
                .unwrap();
                let base = game.client.replica_store.view().base(key).unwrap();
                assert_eq!(base.velocity, Vec3::new(1.0, 2.0, -3.0));
            }
        });
    });
}
