//! Whose client moves what a blast pushes, and under which entity id.
use super::*;
use crate::game::native_entity_refs::tests::{fixture_root, with_game_role};
use crate::game::native_guest_turn_tests::{add_fixture_guest_listening, open_fixture_hub};
use crate::game::server_side::{lan::tests::put_boat, wind};
use std::sync::mpsc::Receiver;
use sunrise_gameplay_common::game::execution_role::ExecutionRole;
use sunrise_protocol::{
    buf::Reader,
    packets::play::{Clientbound as C, Explode},
};
use sunrise_sim::lan::Out;

const BOAT: u32 = 700;

/// The added motions and explosions `rx` received, in order: an entity id, or none for a blast.
fn received(rx: &Receiver<Out>) -> Vec<Option<i32>> {
    rx.try_iter()
        .flat_map(|out| match out {
            Out::Packet(body) => vec![body],
            Out::Packets(bodies) => bodies,
            Out::Disconnect(reason) => panic!("disconnected: {reason:?}"),
        })
        .filter_map(|body| {
            let mut r = Reader::new(&body);
            let id = r.varint().unwrap();
            match C::decode(id, r.rest()).unwrap() {
                C::AddEntityMotion(motion) => Some(Some(motion.id)),
                C::Explode(_) => Some(None),
                _ => None,
            }
        })
        .collect()
}

/// A guest driving a boat is sent the boat's push under the boat's id and none of its own, and the
/// server leaves the boat alone; a guest on foot is sent its own. The motion comes before the
/// blast's packet, and also to a player too far to see the blast.
#[test]
#[ignore = "daily"]
fn a_blast_sends_a_drivers_client_the_vehicles_motion() {
    with_game_role(fixture_root(), ExecutionRole::IntegratedServer, |game| {
        game.with_turn(|game, lp| {
            open_fixture_hub(game, lp);
            let driver = add_fixture_guest_listening(game, 12);
            let walker = add_fixture_guest_listening(game, 13);
            let hub = &mut game.server.lan.as_mut().unwrap().hub;
            for conn in [12, 13] {
                hub.update_guest(conn, |g| g.loaded = true).unwrap();
            }
            put_boat(game, lp, BOAT, Vec3::new(3.0, 64.0, 5.0));
            game.as_player(lp, 12, |game, lp| game.start_riding(lp, BOAT))
                .expect("guest 12 takes a turn");
            let boat = lp
                .common
                .lv
                .store
                .by_id(EntityId::new(BOAT).unwrap())
                .and_then(ServerOccupant::entity_key)
                .unwrap();
            received(&driver);
            received(&walker);

            let center = [1.5, 64.25, 5.0];
            let mut pushed = game.wind_knockback(
                lp,
                center,
                wind::PLAYER_RADIUS,
                wind::PLAYER_KNOCKBACK,
                wind::Source::charge(false, true),
                &[],
            );
            pushed.sort_by_key(|(conn, _)| *conn);
            let sent: Vec<_> = pushed.iter().map(|(conn, m)| (*conn, m.id)).collect();
            assert_eq!(sent, [(12, BOAT as i32), (13, 13)]);
            assert!(pushed.iter().all(|(_, m)| m.impulse[0] > 0.0));
            let velocity = lp.common.lv.store.base(boat).unwrap().velocity;
            assert_eq!(velocity, Vec3::ZERO, "its driver's client moves the boat");

            for (center, blast) in [(center, true), ([500.0, 64.0, 5.0], false)] {
                let packet = Explode {
                    center,
                    radius: wind::PLAYER_RADIUS,
                    block_count: 0,
                    particle: None,
                    sound: None,
                    block_particles: Vec::new(),
                };
                game.send_explosion(lp, packet, &pushed);
                for (rx, id) in [(&driver, BOAT as i32), (&walker, 13)] {
                    let expected: &[_] = if blast {
                        &[Some(id), None]
                    } else {
                        &[Some(id)]
                    };
                    assert_eq!(received(rx), expected);
                }
            }
        });
    });
}

/// `Entity.isPushedByExplosions`: a blast pushes the boat and the pig on foot, not the pig in the
/// boat, for a wind burst and an ordinary explosion alike.
#[test]
#[ignore = "daily"]
fn a_blast_pushes_no_passenger() {
    with_game_role(fixture_root(), ExecutionRole::IntegratedServer, |game| {
        game.with_turn(|game, lp| {
            open_fixture_hub(game, lp);
            put_boat(game, lp, BOAT, Vec3::new(3.0, 64.0, 5.0));
            let mut pig = |x| {
                game.spawn_mob_raw(lp, "minecraft:pig", [x, 64.0, 5.0], true)
                    .unwrap()
            };
            let (rider, walker) = (pig(3.0), pig(0.0));
            game.seat_pending_rides(
                lp,
                &[sunrise_sim::mobs::finalize::PendingRide {
                    rider,
                    vehicle: BOAT,
                }],
            );
            let key = |lp: &crate::game::server_side::ServerTurn, id| {
                (lp.common.lv.store.by_id(EntityId::new(id).unwrap()))
                    .and_then(ServerOccupant::entity_key)
                    .unwrap()
            };
            let seated = ServerOccupant::Entity(key(lp, rider));
            let center = [1.5, 64.0, 5.0];
            for wind_burst in [true, false] {
                for id in [BOAT, rider, walker] {
                    let key = key(lp, id);
                    let mut base = *lp.common.lv.store.base(key).unwrap();
                    base.velocity = Vec3::ZERO;
                    game.commit_base(lp, key, &base);
                }
                if wind_burst {
                    game.wind_knockback(
                        lp,
                        center,
                        wind::PLAYER_RADIUS,
                        wind::PLAYER_KNOCKBACK,
                        wind::Source::charge(false, true),
                        &[],
                    );
                } else {
                    game.server_explode(lp, center, 1.0, BlockInteraction::Keep, false)
                        .unwrap();
                }
                assert!(
                    lp.common.lv.store.riding().vehicle_of(seated).is_some(),
                    "the boat survives with its pig, wind {wind_burst}"
                );
                let pushed = |id| lp.common.lv.store.base(key(lp, id)).unwrap().velocity;
                assert_eq!(pushed(rider), Vec3::ZERO, "wind {wind_burst}");
                assert!(pushed(BOAT).x > 0.0, "wind {wind_burst}");
                assert!(pushed(walker).x < 0.0, "wind {wind_burst}");
            }
        });
    });
}
