use crate::game::client_side::native_hotbar_slot::hotbar_slot_tests::logged_in;
use crate::game::remote::tests::client_explosion_tests::registry_id;
use crate::game::remote::tests::client_explosion_tests::roundtrip;
use crate::game::remote::tests::client_explosion_tests::with_isolated_client;
use sunrise_level::particle_options::ParticleType;
use sunrise_sim::store::entity_store::SyncBits;
use {
    sunrise_core::geometry::Vec3, sunrise_protocol::packets::play,
    sunrise_protocol::packets::play::Clientbound as C,
};

#[test]
#[ignore = "daily"]
fn explosion_validates_impulse_and_result_without_suppressing_effects() {
    with_isolated_client(
        "cut_layout::game::client_side::remote_client::tests::client_explosion_tests::explosion_validates_impulse_and_result_without_suppressing_effects",
        |game| {
            game.with_here(|game, lp| {
            let _reader = logged_in(game, lp);
            game.client.streaming.insert_remote(
                &mut lp.common.lv.world,
                sunrise_level::chunk::Chunk::empty(0, 0),
            );
            game.client.particles.0.particle_level = 0;
            game.client.particles.0.seed_randoms(719, 11, 12);
            game.client.particles.0.seed_particle_randoms(719);
            let center = [8.5, 65.0, 8.5];
            game.client.particles.0.camera = center;
            let particle = |key| sunrise_protocol::entity_data::Particle {
                id: registry_id(game, "minecraft:particle_type", key),
                data: None,
            };
            let explosion = play::Explode {
                center,
                radius: 2.0,
                block_count: 4,
                particle: Some(particle("minecraft:explosion")),
                block_particles: vec![play::ExplosionParticle {
                    particle: particle("minecraft:smoke"),
                    scaling: 1.0,
                    speed: 0.25,
                    weight: 1,
                }],
                sound: Some((0, Some(("minecraft:entity.generic.explode".into(), None)))),
            };
            let start = [2.0_f64, -0.0, 1.5];
            let large = [f64::MAX, 1.0, -0.0];
            // What vanilla 26.4's `LpVec3.read` gives for each impulse its `write` sent.
            for (initial, impulse) in [
                (start, None),
                (start, Some(([f64::NAN, 1.0, -2.0], [0.0, 1.0000610388817677, -2.0]))),
                (start, Some(([1.0, f64::INFINITY, -2.0], [0.0, 1.7179869183E10, 0.0]))),
                (start, Some(([1.0, 2.0, f64::NEG_INFINITY], [0.0, 0.0, -1.7179869183E10]))),
                (start, Some(([1.0, 0.0, -2.0], [1.0000610388817677, 0.0, -2.0]))),
                (large, Some(([f64::MAX, -1.0, 1.0], [1.7179869183E10, 0.0, 0.0]))),
            ] {
                game.client.particles.0.clear();
                game.client.audio.0.capture = Some(Vec::new());
                let player = lp.common.pl.player.as_mut().unwrap();
                let player_id = player.entity_id;
                let [x, y, z] = initial;
                player.velocity = Vec3::new(x, y, z);
                player.sync.remove(SyncBits::NEEDS);
                let packet = roundtrip(C::Explode(explosion.clone()));
                game.handle_packet(lp, packet).unwrap();
                let mut expected = initial;
                if let Some((impulse, read)) = impulse {
                    let motion = roundtrip(C::AddEntityMotion(play::AddEntityMotion {
                        id: player_id,
                        impulse,
                    }));
                    let C::AddEntityMotion(decoded) = &motion else {
                        unreachable!()
                    };
                    assert_eq!(decoded.impulse.map(f64::to_bits), read.map(f64::to_bits));
                    expected = [0, 1, 2].map(|i| initial[i] + read[i]);
                    game.handle_packet(lp, motion).unwrap();
                }
                let player = lp.common.pl.player.as_ref().unwrap();
                let Vec3 { x, y, z } = player.velocity;
                assert_eq!(
                    [x, y, z].map(f64::to_bits),
                    expected.map(f64::to_bits),
                    "impulse {impulse:?}"
                );
                assert_eq!(
                    player.sync.contains(SyncBits::NEEDS),
                    impulse.is_some(),
                    "impulse {impulse:?}"
                );
                let sound = &game.client.audio.0.capture.as_ref().unwrap()[..];
                assert!(
                    matches!(sound, [sound] if sound.event == "minecraft:entity.generic.explode" && sound.position == center)
                );
                assert!(game.client.particles.0.pending_len() > 0);
                game.tick_particle_engine(lp);
                assert!(
                    game.client
                        .particles
                        .0
                        .live()
                        .any(|p| p.ty == ParticleType::Explosion)
                );
                assert!(
                    game.client
                        .particles
                        .0
                        .live()
                        .any(|p| p.ty == ParticleType::Smoke)
                );
            }
            let player = lp.common.pl.player.as_mut().unwrap();
            player.velocity = Vec3::new(2.0, 0.5, 1.5);
            let id = player.entity_id;
            let motion = play::AddEntityMotion { id, impulse: [f64::NAN, 1.0, -2.0] };
            game.handle_packet(lp, C::AddEntityMotion(motion)).unwrap();
            let player = lp.common.pl.player.as_ref().unwrap();
            assert_eq!(player.velocity, Vec3::new(2.0, 0.5, 1.5), "no component is added");
        })
        },
    );
}

#[test]
#[ignore = "daily"]
fn an_unknown_explosion_sound_is_silent_and_warned_about_once() {
    with_isolated_client(
        "cut_layout::game::client_side::remote_client::tests::client_explosion_tests::an_unknown_explosion_sound_is_silent_and_warned_about_once",
        |game| {
            game.with_here(|game, lp| {
                let _reader = logged_in(game, lp);
                game.client.audio.0.capture = Some(Vec::new());
                let ((), warnings) = sunrise_level::test_log::capture(|| {
                    for id in [1_000_000, 1_000_000, 1_000_001] {
                        let packet = roundtrip(C::Explode(play::Explode {
                            center: [8.5, 65.0, 8.5],
                            radius: 2.0,
                            block_count: 0,
                            particle: None,
                            block_particles: Vec::new(),
                            sound: Some((id, None)),
                        }));
                        game.handle_packet(lp, packet).unwrap();
                    }
                });
                assert!(game.client.audio.0.capture.as_ref().unwrap().is_empty());
                let warned = |id: &str| warnings.iter().filter(|w| w.contains(id)).count();
                assert_eq!((warned("1000000"), warned("1000001")), (1, 1));
            })
        },
    );
}
