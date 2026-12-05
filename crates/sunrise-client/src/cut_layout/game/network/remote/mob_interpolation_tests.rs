use crate::game::native_entity_refs::tests::with_game_role_client;
use sunrise_client_gameplay::game::ClientGame;
use sunrise_gameplay_common::game::execution_role::ExecutionRole;
use sunrise_gameplay_common::game::test_fixtures::fixture_root;
use sunrise_level::chunk::Chunk;
use sunrise_protocol::packets::play::{self, Clientbound as C};
use sunrise_sim::mobs::Mob;

/// Joins a local pipe and loads the chunks x 0 and x 7, so distance rather than chunk availability decides whether a sync interpolates.
fn join(game: &mut ClientGame<'_>) {
    let (client, _server) = sunrise_protocol::connection::Pipe::pair();
    game.connect_local(client, "MobInterpolation").unwrap();
    let remote = game.client.remote.as_mut().unwrap();
    remote.logged_in = true;
    remote.loaded_sent = true;
    remote.entity_id = 7;
    for x in [0, 7] {
        game.client
            .streaming
            .insert_remote(&mut game.common.world, Chunk::empty(x, 0));
    }
}

fn add(game: &mut ClientGame<'_>, id: i32, kind: &str, position: [f64; 3]) {
    let kind = game
        .client
        .remote
        .as_ref()
        .unwrap()
        .builtin
        .get("minecraft:entity_type")
        .unwrap()
        .id(kind)
        .unwrap();
    game.handle_packet(C::AddEntity(play::AddEntity {
        id,
        uuid: id.try_into().unwrap(),
        kind,
        position,
        velocity: [0.0; 3],
        pitch: 0,
        yaw: 0,
        head_yaw: 0,
        data: 0,
    }))
    .unwrap();
}

fn sync(game: &mut ClientGame<'_>, id: i32, to: [f64; 3], yaw: f32) {
    game.handle_packet(C::EntityPositionSync(play::EntityPositionSync {
        id,
        path: play::PositionPath::Linear(to),
        yaw,
        pitch: 0.0,
        on_ground: false,
    }))
    .unwrap();
}

fn mob<'a>(game: &'a ClientGame<'_>, id: u32) -> &'a Mob {
    game.common
        .entities
        .mobs
        .iter()
        .find(|m| m.core.id == id)
        .unwrap()
}

/// A far sync's `snapTo` leaves the interpolation running (its next step carries the jump) and the mob's motion undecayed.
#[test]
#[ignore = "daily"]
fn a_far_position_sync_keeps_the_interpolation_and_the_motion() {
    with_game_role_client(fixture_root(), ExecutionRole::Client, |game| {
        join(game);
        add(game, 60, "minecraft:pig", [10.0, 64.0, 5.0]);
        game.handle_packet(C::SetEntityMotion(play::SetEntityMotion {
            id: 60,
            velocity: [3.0, 0.0, 0.0],
        }))
        .unwrap();
        sync(game, 60, [11.0, 64.0, 5.0], 0.0);
        sync(game, 60, [120.0, 64.0, 5.0], 0.0);
        game.tick_remote_entities(true);
        let pig = mob(game, 60);
        // A third of the way to the target the jump carried to x 121.
        assert!((pig.core.position.x - (120.0 + 1.0 / 3.0)).abs() < 1e-6);
        assert_eq!(pig.core.velocity.x, 3.0);
    });
}

/// `adjustInterpolationPosition`: a mob's own move carries its target only where `level.noCollision(mob, box)` holds, a solid mob and a boat included.
#[test]
#[ignore = "daily"]
fn an_observed_mobs_own_move_carries_its_target_only_where_it_fits() {
    with_game_role_client(fixture_root(), ExecutionRole::Client, |game| {
        join(game);
        add(game, 60, "minecraft:pig", [10.0, 64.0, 5.0]);
        add(game, 61, "minecraft:pig", [10.0, 64.0, 12.5]);
        add(game, 62, "minecraft:shulker", [13.5, 64.0, 12.5]);
        add(game, 63, "minecraft:pig", [10.0, 64.0, 1.5]);
        add(game, 64, "minecraft:oak_boat", [13.5, 64.0, 1.5]);
        for (id, z) in [(60, 5.0), (61, 12.5), (63, 1.5)] {
            sync(game, id, [11.0, 64.0, z], 0.0);
            let m = game
                .common
                .mob_index
                .get_mut(&mut game.common.entities.mobs, id as u32)
                .unwrap();
            m.core.position.x += 2.5;
        }
        game.tick_remote_entities(true);
        // Free: the target moved to x 13.5 with it. Inside the shulker's block or the boat: it stayed at x 11, and the step pulls the mob back toward it.
        assert!((mob(game, 60).core.position.x - (12.5 + 1.0 / 3.0)).abs() < 1e-6);
        assert!((mob(game, 61).core.position.x - (10.0 + 1.0 / 3.0)).abs() < 1e-6);
        assert!((mob(game, 63).core.position.x - (10.0 + 1.0 / 3.0)).abs() < 1e-6);
    });
}

/// `handleEntityPositionSync` measures `tooBigToInterpolate` from the entity, which a shulker's `setPos` placed at its block's centre.
#[test]
#[ignore = "daily"]
fn a_shulkers_sync_is_measured_from_where_it_stands() {
    with_game_role_client(fixture_root(), ExecutionRole::Client, |game| {
        join(game);
        add(game, 61, "minecraft:shulker", [10.0, 64.0, 5.0]);
        sync(game, 61, [10.0, 64.0, 5.0], 0.0);
        // 63.9 blocks from x 10.5, 64.4 from the packet's x 10: not a snap, so setRot turns it within a turn instead of taking the raw angle.
        sync(game, 61, [74.4, 64.0, 5.0], 570.0);
        assert_eq!(mob(game, 61).yaw.rem_euclid(360.0), 210.0);
        assert_ne!(mob(game, 61).yaw, 570.0);
    });
}

/// `setValuesFromPositionPacket` calls `setPos` before the angles, so `Shulker.setPos` sees the block it leaves and starts its slide from there.
#[test]
#[ignore = "daily"]
fn a_far_teleport_slides_a_shulker_from_the_block_it_left() {
    with_game_role_client(fixture_root(), ExecutionRole::Client, |game| {
        join(game);
        add(game, 61, "minecraft:shulker", [10.0, 64.0, 5.0]);
        game.tick_remote_entities(true);
        game.handle_packet(C::TeleportEntity(play::TeleportEntity {
            id: 61,
            position: [200.2, 64.0, 5.2],
            delta: [0.0; 3],
            yaw: 0.0,
            pitch: 0.0,
            relatives: 0,
            on_ground: false,
        }))
        .unwrap();
        let offset = sunrise_sim::mobs::shulker::render_offset(mob(game, 61), 0.0);
        assert_eq!(offset.x, -190.0);
    });
}

/// `HappyGhast.canBeCollidedWith`'s client branch: a moving ghast stops another player's carried target from above, not a mob's.
#[test]
#[ignore = "daily"]
fn a_happy_ghast_stops_a_remote_players_carried_target_from_above() {
    with_game_role_client(fixture_root(), ExecutionRole::Client, |game| {
        join(game);
        add(game, 70, "minecraft:happy_ghast", [13.5, 64.0, 5.0]);
        super::camera_parity_red_tests::add_player_info(game, 41, 41);
        add(game, 41, "minecraft:player", [10.0, 68.0, 5.0]);
        add(game, 60, "minecraft:pig", [10.0, 68.0, 5.0]);
        for id in [41, 60] {
            sync(game, id, [11.0, 68.0, 5.0], 0.0);
            let m = game
                .common
                .mob_index
                .get_mut(&mut game.common.entities.mobs, id as u32)
                .unwrap();
            m.core.position.x += 2.5;
        }
        game.tick_remote_entities(true);
        // The player's two-tick step from x 10 toward the kept x 11; the pig's three-tick one from x 12.5 toward the carried x 13.5.
        assert_eq!(mob(game, 41).core.position.x, 10.5);
        assert!((mob(game, 60).core.position.x - (12.5 + 1.0 / 3.0)).abs() < 1e-6);
    });
}

fn stand<'a>(game: &'a mut ClientGame<'_>, id: u32) -> &'a mut sunrise_sim::entities::ArmorStand {
    game.common
        .entities
        .armor_stands
        .iter_mut()
        .find(|a| a.core.id == id)
        .unwrap()
}

/// A stand's queue follows its continuous yaw: across 360 a repeated packet changes nothing.
#[test]
#[ignore = "daily"]
fn a_stands_queue_follows_its_continuous_yaw() {
    with_game_role_client(fixture_root(), ExecutionRole::Client, |game| {
        join(game);
        add(game, 80, "minecraft:armor_stand", [10.0, 64.0, 5.0]);
        stand(game, 80).yaw = 359.0;
        sync(game, 80, [10.3, 64.0, 5.0], 365.0);
        for _ in 0..2 {
            game.tick_remote_entities(true);
        }
        sync(game, 80, [10.3, 64.0, 5.0], 365.0);
        game.tick_remote_entities(true);
        let remote = game.client.remote.as_ref().unwrap();
        assert!(!remote.interpolating_for_test(80));
        let a = stand(game, 80);
        assert_eq!(a.core.position.x, 10.3);
        assert!((a.yaw - 365.0).abs() < 1e-3, "{}", a.yaw);
    });
}

/// `adjustInterpolationPosition` for a stand: its own move into a boat leaves the target behind.
#[test]
#[ignore = "daily"]
fn a_boat_stops_a_stands_carried_target() {
    with_game_role_client(fixture_root(), ExecutionRole::Client, |game| {
        join(game);
        add(game, 81, "minecraft:armor_stand", [10.0, 64.0, 12.5]);
        add(game, 82, "minecraft:oak_boat", [13.5, 64.0, 12.5]);
        sync(game, 81, [11.0, 64.0, 12.5], 0.0);
        stand(game, 81).core.position.x += 2.5;
        game.tick_remote_entities(true);
        assert!((stand(game, 81).core.position.x - (10.0 + 1.0 / 3.0)).abs() < 1e-6);
    });
}

/// `setValuesFromPositionPacket` reads `oldPosition()` after `setPos`: a shulker that left its block counts a relative old X from where it now stands.
#[test]
#[ignore = "daily"]
fn a_relative_far_teleport_counts_a_shulkers_old_pose_after_set_pos() {
    with_game_role_client(fixture_root(), ExecutionRole::Client, |game| {
        join(game);
        add(game, 61, "minecraft:shulker", [10.0, 64.0, 5.0]);
        game.tick_remote_entities(true);
        game.handle_packet(C::TeleportEntity(play::TeleportEntity {
            id: 61,
            position: [190.0, 64.0, 5.0],
            delta: [0.0; 3],
            yaw: 0.0,
            pitch: 0.0,
            relatives: play::relative::X,
            on_ground: false,
        }))
        .unwrap();
        let shulker = mob(game, 61);
        assert_eq!(shulker.core.position.x, 200.5);
        assert_eq!(shulker.previous.x, 390.5);
        let offset = sunrise_sim::mobs::shulker::render_offset(shulker, 0.0);
        assert_eq!(offset.x, -190.0);
    });
}
