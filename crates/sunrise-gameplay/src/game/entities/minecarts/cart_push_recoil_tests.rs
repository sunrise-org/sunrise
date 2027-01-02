//! `AbstractMinecart.push(player)` runs during `ServerPlayer.doTick` (after the
//! carts' tick), applies the quarter recoil to the player's server copy, and
//! checks the next tick's touch from the recoiled `server_travel_pose`.
use super::{CartKind, Minecart, cart_key};
use crate::game::native_entity_refs::tests::{fixture_root, with_game_role};
use crate::game::native_guest_turn_tests::{
    add_fixture_guest_listening, admit_fixture_guests, open_fixture_hub, with_guest_body,
};
use std::sync::Arc;
use sunrise_core::geometry::Vec3;
use sunrise_gameplay_common::game::chat_common::ChatCommonGameExt1 as _;
use sunrise_gameplay_common::game::execution_role::ExecutionRole;
use sunrise_level::chunk::Chunk;
use sunrise_sim::lan::PlayerBodies as _;
use sunrise_sim::store::{
    base::{DEFAULT_MAX_AIR, EntityBase},
    cold::ColdBase,
};

#[test]
#[ignore = "daily"]
fn guest_cart_push_runs_after_cart_tick_and_recoils_server_touch_check() {
    sunrise_gameplay_common::game::in_own_process(
        concat!(
            module_path!(),
            "::guest_cart_push_runs_after_cart_tick_and_recoils_server_touch_check"
        )
        .split_once("::")
        .unwrap()
        .1,
        || {
            with_game_role(fixture_root(), ExecutionRole::IntegratedServer, |game| {
                game.with_turn(|game, lp| {
                    open_fixture_hub(game, lp);
                    let _rx = add_fixture_guest_listening(game, 12);
                    game.ensure_datapacks(lp);
                    game.build_registries();
                    for cx in -1..=1 {
                        for cz in -1..=1 {
                            lp.common
                                .lv
                                .world
                                .chunks
                                .insert((cx, cz), Arc::new(Chunk::empty(cx, cz)));
                        }
                    }
                    let stone = game.pack.assets.registry.default_state("minecraft:stone").unwrap();
                    let rail = game.pack.assets.registry.default_state("minecraft:rail").unwrap();
                    for x in -2..=3 {
                        for z in -2..=6 {
                            lp.common.lv.world.set(x, 63, z, stone).unwrap();
                        }
                    }
                    for z in 0..=5 {
                        lp.common.lv.world.set(0, 64, z, rail).unwrap();
                    }
                    admit_fixture_guests(game, lp, &[12]);
                    game.server
                        .lan
                        .as_mut()
                        .unwrap()
                        .hub
                        .update_guest(12, |g| {
                            g.loaded = true;
                            g.load_timeout = 0;
                        })
                        .unwrap();

                    let cart_at = Vec3::new(0.5, 64.0625, 0.5);
                    let base = EntityBase::new(
                        mod_api::EntityId::new(9001).unwrap(),
                        cart_key(CartKind::Hopper),
                        [0, 0, 0, 9001],
                        cart_at,
                        DEFAULT_MAX_AIR,
                    );
                    let cart = game.admit_new_cart(
                        lp,
                        base,
                        ColdBase::new(),
                        Minecart::new(CartKind::Hopper, cart_at),
                    );

                    // Place guest touching the cart from -Z on flat stone.
                    with_guest_body(game, 12, |parts| {
                        let m = parts.body.motion_mut().unwrap();
                        m.position = Vec3::new(0.5, 64.0, -0.2);
                        m.velocity = Vec3::ZERO;
                        m.ground.on_ground = true;
                    });

                    // Tick 1: carts tick first (velocity still 0), then guest ticks and pushes.
                    game.tick_mobs(lp).unwrap();
                    game.tick_guest_connections(lp, false).unwrap();

                    let want_push = f64::from(0.1f32) * 0.5;
                    let cart_v1 = lp.common.lv.store.base(cart).unwrap().velocity;
                    assert!(
                        (cart_v1.z - want_push).abs() < 1e-6,
                        "cart should keep full post-tick push {want_push}, got {cart_v1:?}"
                    );
                    let player_v1 = {
                        let host = game.server.lan.as_ref().unwrap();
                        let key = game.server.players.locate(host, 12).unwrap();
                        game.server
                            .players
                            .body_view(key)
                            .unwrap()
                            .body
                            .motion()
                            .unwrap()
                            .velocity
                    };
                    assert!(
                        (player_v1.z + want_push / 4.0).abs() < 1e-6,
                        "guest server copy should receive quarter recoil, got {player_v1:?}"
                    );

                    // Tick 2: cart moves first using its full +0.05 impulse.
                    game.tick_mobs(lp).unwrap();
                    let cart_base2 = *lp.common.lv.store.base(cart).unwrap();
                    let cart_z2 = cart_base2.position().z;
                    let cart_vz_before_guest = cart_base2.velocity.z;

                    // Stand at 0.785 blocks behind the cart (< 0.79 box contact without recoil,
                    // > 0.79 once the -0.0125 recoil moves the server copy during travel).
                    let stand_z = cart_z2 - 0.785;
                    with_guest_body(game, 12, |parts| {
                        let m = parts.body.motion_mut().unwrap();
                        m.position = Vec3::new(0.5, 64.0, stand_z);
                        m.ground.on_ground = true;
                    });
                    game.tick_guest_connections(lp, false).unwrap();

                    let cart_v2 = lp.common.lv.store.base(cart).unwrap().velocity;
                    assert!(
                        (cart_v2.z - cart_vz_before_guest).abs() < 1e-9,
                        "recoil should prevent a second push at 0.785 blocks: before={cart_vz_before_guest} after={}",
                        cart_v2.z
                    );
                    let (pos2, vel2) = {
                        let host = game.server.lan.as_ref().unwrap();
                        let key = game.server.players.locate(host, 12).unwrap();
                        let m = game
                            .server
                            .players
                            .body_view(key)
                            .unwrap()
                            .body
                            .motion()
                            .unwrap();
                        (m.position, m.velocity)
                    };
                    assert!((pos2.z - stand_z).abs() < 1e-9, "absSnapTo restores z: {pos2:?}");
                    assert!(
                        (vel2.z + (want_push / 4.0) * 0.546).abs() < 1e-6,
                        "recoil velocity decays by ground friction 0.546: {vel2:?}"
                    );

                    // Frozen tick (`ServerPlayer.pushEntities` skips unless `runsNormally()`):
                    // standing inside the cart for 20 ticks must not accumulate any push.
                    game.common.clock.set_frozen(true);
                    assert!(!game.common.clock.world_runs());
                    assert!(!game.common.clock.runs_normally());
                    game.put_body_velocity(lp, cart, Vec3::ZERO);
                    let cart_z_frozen = lp.common.lv.store.base(cart).unwrap().position().z;
                    with_guest_body(game, 12, |parts| {
                        let m = parts.body.motion_mut().unwrap();
                        m.position = Vec3::new(0.5, 64.0, cart_z_frozen - 0.5);
                        m.velocity = Vec3::ZERO;
                        m.ground.on_ground = true;
                    });
                    for _ in 0..20 {
                        game.tick_guest_connections(lp, false).unwrap();
                    }
                    assert_eq!(
                        lp.common.lv.store.base(cart).unwrap().velocity,
                        Vec3::ZERO,
                        "frozen level must not accumulate cart pushes"
                    );
                    // A `/tick step` tick counts as running normally and pushes again.
                    assert!(game.common.clock.start_step(1));
                    assert!(game.common.clock.world_runs());
                    game.tick_guest_connections(lp, false).unwrap();
                    assert!(
                        (lp.common.lv.store.base(cart).unwrap().velocity.z - want_push).abs()
                            < 1e-6,
                        "stepped frozen tick should push normally"
                    );
                });
            });
        },
    );
}

/// `LivingEntity.pushEntities` pushes a boat from a LAN guest's post-travel pose, once per tick.
#[test]
#[ignore = "daily"]
fn guest_boat_push_runs_after_boat_tick_from_post_travel_pose() {
    sunrise_gameplay_common::game::in_own_process(
        concat!(
            module_path!(),
            "::guest_boat_push_runs_after_boat_tick_from_post_travel_pose"
        )
        .split_once("::")
        .unwrap()
        .1,
        || {
            with_game_role(fixture_root(), ExecutionRole::IntegratedServer, |game| {
                game.with_turn(|game, lp| {
                    open_fixture_hub(game, lp);
                    let _rx = add_fixture_guest_listening(game, 12);
                    game.ensure_datapacks(lp);
                    game.build_registries();
                    for cx in -1..=1 {
                        for cz in -1..=1 {
                            lp.common
                                .lv
                                .world
                                .chunks
                                .insert((cx, cz), Arc::new(Chunk::empty(cx, cz)));
                        }
                    }
                    let stone = game
                        .pack
                        .assets
                        .registry
                        .default_state("minecraft:stone")
                        .unwrap();
                    for x in -3..=4 {
                        for z in -3..=4 {
                            lp.common.lv.world.set(x, 63, z, stone).unwrap();
                        }
                    }
                    admit_fixture_guests(game, lp, &[12]);
                    game.server
                        .lan
                        .as_mut()
                        .unwrap()
                        .hub
                        .update_guest(12, |g| {
                            g.loaded = true;
                            g.load_timeout = 0;
                        })
                        .unwrap();

                    game.summon_with_nbt(lp, "minecraft:oak_boat", [0.7, 64.0, 0.0], "{}")
                        .unwrap()
                        .expect("summon oak_boat");
                    let boat = lp.common.lv.bodies.boats.iter().last().unwrap().0;

                    with_guest_body(game, 12, |parts| {
                        let m = parts.body.motion_mut().unwrap();
                        m.position = Vec3::new(0.0, 64.0, 0.0);
                        m.velocity = Vec3::ZERO;
                        m.ground.on_ground = true;
                    });

                    // Boat tick applies only the boat's own contact push, not the guest's push.
                    game.tick_mobs(lp).unwrap();
                    let after_boat = lp.common.lv.store.base(boat).unwrap().velocity.x;
                    assert_eq!(
                        after_boat, 0.04183300195006407,
                        "expected single boat push before guest tick, got {after_boat}"
                    );

                    // Guest tick applies the guest's own push from its post-travel pose.
                    game.tick_guest_connections(lp, false).unwrap();
                    let after_guest = lp.common.lv.store.base(boat).unwrap().velocity.x;
                    assert_eq!(
                        after_guest, 0.08489786651673868,
                        "expected guest post-travel push to accumulate, got {after_guest}"
                    );

                    // A guest that travels out of the boat's box during its tick does not push it.
                    game.put_body_velocity(lp, boat, Vec3::ZERO);
                    let boat_x = lp.common.lv.store.base(boat).unwrap().position().x;
                    with_guest_body(game, 12, |parts| {
                        let m = parts.body.motion_mut().unwrap();
                        m.position = Vec3::new(boat_x - 0.95, 64.0, 0.0);
                        m.velocity = Vec3::new(-0.2, 0.0, 0.0);
                        m.ground.on_ground = true;
                    });
                    game.tick_guest_connections(lp, false).unwrap();
                    assert_eq!(
                        lp.common.lv.store.base(boat).unwrap().velocity.x,
                        0.0,
                        "guest that travelled away from the boat must not push it"
                    );
                });
            });
        },
    );
}

/// A seated guest still pushes a nearby boat, and a guest on a ladder gets no push back.
#[test]
#[ignore = "daily"]
fn a_seated_guest_and_a_climbing_guest_push_boats() {
    sunrise_gameplay_common::game::in_own_process(
        concat!(
            module_path!(),
            "::a_seated_guest_and_a_climbing_guest_push_boats"
        )
        .split_once("::")
        .unwrap()
        .1,
        || {
            with_game_role(fixture_root(), ExecutionRole::IntegratedServer, |game| {
                game.with_turn(|game, lp| {
                    open_fixture_hub(game, lp);
                    let _rx = add_fixture_guest_listening(game, 12);
                    game.ensure_datapacks(lp);
                    game.build_registries();
                    for cx in -1..=1 {
                        for cz in -1..=1 {
                            lp.common
                                .lv
                                .world
                                .chunks
                                .insert((cx, cz), Arc::new(Chunk::empty(cx, cz)));
                        }
                    }
                    let registry = &game.pack.assets.registry;
                    let stone = registry.default_state("minecraft:stone").unwrap();
                    let ladder = registry.default_state("minecraft:ladder").unwrap();
                    for x in -3..=4 {
                        for z in -3..=4 {
                            lp.common.lv.world.set(x, 63, z, stone).unwrap();
                        }
                    }
                    admit_fixture_guests(game, lp, &[12]);
                    game.server
                        .lan
                        .as_mut()
                        .unwrap()
                        .hub
                        .update_guest(12, |g| {
                            g.loaded = true;
                            g.load_timeout = 0;
                        })
                        .unwrap();
                    let stand = |game: &mut crate::game::ServerGame<'_>| {
                        with_guest_body(game, 12, |parts| {
                            let m = parts.body.motion_mut().unwrap();
                            m.position = Vec3::new(0.0, 64.0, 0.0);
                            m.velocity = Vec3::ZERO;
                            m.ground.on_ground = true;
                        });
                    };
                    let boat = |game: &mut crate::game::ServerGame<'_>,
                                lp: &mut crate::game::server_side::ServerTurn,
                                x: f64| {
                        game.summon_with_nbt(lp, "minecraft:oak_boat", [x, 64.0, 0.0], "{}")
                            .unwrap()
                            .expect("summon oak_boat");
                        lp.common.lv.bodies.boats.iter().last().unwrap().0
                    };

                    stand(game);
                    let beside = boat(game, lp, 0.7);
                    lp.common.lv.world.set(0, 64, 0, ladder).unwrap();
                    game.tick_mobs(lp).unwrap();
                    let velocity = |lp: &crate::game::server_side::ServerTurn, key| {
                        lp.common.lv.store.base(key).unwrap().velocity.x
                    };
                    assert_eq!(velocity(lp, beside), 0.0, "a climber is not picked to push");
                    game.tick_guest_connections(lp, false).unwrap();
                    assert!(velocity(lp, beside) > 0.0, "the climber pushes the boat");
                    let recoil = game
                        .as_player(lp, 12, |_, lp| {
                            lp.common.pl.player.as_ref().unwrap().velocity.x
                        })
                        .unwrap();
                    assert_eq!(recoil, 0.0, "a climber is not pushed back");

                    lp.common
                        .lv
                        .world
                        .set(0, 64, 0, sunrise_world::registry::BlockStateId(0))
                        .unwrap();
                    stand(game);
                    game.put_body_velocity(lp, beside, Vec3::ZERO);
                    let seat = boat(game, lp, -0.2);
                    let seat_id = lp.common.lv.store.base(seat).unwrap().id.get();
                    let key = game.server.lan.as_ref().unwrap().hub.guests[0].player;
                    let rider = game.server.players.player_body_of(key).unwrap();
                    let vehicle = game.mint_wire_actor(lp, seat_id).unwrap();
                    game.start_riding_actor(
                        lp,
                        crate::game::server_side::actors::ActorRef::Player(rider),
                        vehicle,
                        true,
                        crate::game::server_side::ride_transitions::RideCause::Load,
                    )
                    .unwrap();
                    game.tick_guest_connections(lp, false).unwrap();
                    assert!(
                        velocity(lp, beside) > 0.0,
                        "a seated guest pushes the boat beside"
                    );
                    assert_eq!(velocity(lp, seat), 0.0, "never its own vehicle");
                });
            });
        },
    );
}
