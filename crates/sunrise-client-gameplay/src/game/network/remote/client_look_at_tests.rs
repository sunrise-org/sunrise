// `ClientPacketListener.handleLookAt` against pinned 26.3 bits: resolve the anchor and snap every
// angle as `Entity.lookAt`/`LivingEntity.lookAt` do, at eye heights the client must read exactly.
use crate::game::ClientGame;
use sunrise_core::geometry::Vec3;
use sunrise_gameplay_common::game::commands_common::Target;
use sunrise_protocol::{
    connection::Pipe,
    packets::play::{self, Clientbound as C},
};
use sunrise_sim::motion::PlayerMotion;

const EYES: i32 = 1;
const FEET: i32 = 0;

/// A logged-in client whose player stands at (0.5, 64, 0.5) looking at yaw 45, pitch 20.
fn client_player(game: &mut ClientGame<'_>) {
    let (client, _server) = Pipe::pair();
    game.connect_local(client, "LookAtTest").unwrap();
    let remote = game.client.remote.as_mut().unwrap();
    remote.logged_in = true;
    remote.entity_id = 7;
    game.common.player = Some(PlayerMotion::new(game.motion, Vec3::new(0.5, 64.0, 0.5)));
    game.tick_player_model();
    turn_away(game);
}

/// Angles no look-at packet in this file produces, so every snap shows.
fn turn_away(game: &mut ClientGame<'_>) {
    (game.common.yaw, game.common.pitch) = (45.0, 20.0);
    game.client.rope_rot_old = (45.0, 20.0);
    let player = game.common.player.as_mut().unwrap();
    (player.yaw, player.head_yaw) = (45.0, 45.0);
    let model = game.client.player_model.as_mut().unwrap();
    (model.head_pitch, model.previous_head_pitch) = (20.0, -30.0);
    (model.head_yaw, model.previous_head_yaw) = (45.0, 45.0);
    (model.body_yaw, model.previous_body_yaw) = (35.0, 25.0);
}

fn kind_id(game: &ClientGame<'_>, kind: &str) -> i32 {
    game.client
        .remote
        .as_ref()
        .unwrap()
        .builtin
        .get("minecraft:entity_type")
        .unwrap()
        .id(kind)
        .unwrap()
}

fn add(game: &mut ClientGame<'_>, id: i32, kind: &str, at: [f64; 3], data: i32) {
    let kind = kind_id(game, kind);
    game.handle_packet(C::AddEntity(play::AddEntity {
        id,
        uuid: (100 + id) as _,
        kind,
        position: at,
        velocity: [0.0; 3],
        pitch: 0,
        yaw: 0,
        head_yaw: 0,
        data,
    }))
    .unwrap();
}

/// Another player in the level: vanilla discards a hook whose named owner is no player entity.
fn add_remote_player(game: &mut ClientGame<'_>, id: i32, at: [f64; 3]) {
    game.handle_packet(C::PlayerInfoUpdate(play::PlayerInfoUpdate {
        actions: 1 | 4,
        entries: vec![play::PlayerInfo {
            uuid: (100 + id) as u128,
            name: Some(format!("Remote{id}")),
            game_mode: Some(0),
            ..Default::default()
        }],
    }))
    .unwrap();
    add(game, id, "minecraft:player", at, 0);
}

/// Look at `entity`'s `anchor` (or `target` without one) from the player's eyes, and the yaw and
/// pitch bits every snapped endpoint then holds, asserting they all agree.
fn look_at(game: &mut ClientGame<'_>, target: [f64; 3], entity: Option<(i32, i32)>) -> (u32, u32) {
    turn_away(game);
    game.handle_packet(C::PlayerLookAt(play::PlayerLookAt {
        from: EYES,
        target,
        entity: entity.map(|(id, anchor)| play::LookAtEntity { id, anchor }),
    }))
    .unwrap();
    let (yaw, pitch) = (game.common.yaw.to_bits(), game.common.pitch.to_bits());
    let bits = |(a, b): (f32, f32)| (a.to_bits(), b.to_bits());
    assert_eq!(bits(game.client.rope_rot_old), (yaw, pitch), "yRotO/xRotO");
    let player = game.common.player.as_ref().unwrap();
    assert_eq!(
        bits((player.yaw, player.head_yaw)),
        (yaw, yaw),
        "yRot and yHeadRot"
    );
    let model = game.client.player_model.as_ref().unwrap();
    assert_eq!(
        bits((model.previous_head_pitch, model.head_pitch)),
        (pitch, pitch),
        "the third-person model's pitch, both ends"
    );
    assert_eq!(
        bits((model.previous_head_yaw, model.head_yaw)),
        (yaw, yaw),
        "the third-person model's head yaw, both ends"
    );
    assert_eq!(
        bits((model.previous_body_yaw, model.body_yaw)),
        (yaw, yaw),
        "yBodyRot and yBodyRotO"
    );
    (yaw, pitch)
}

#[test]
#[ignore = "daily"]
fn look_at_aims_at_the_clients_live_copy_and_snaps_every_old_angle() {
    crate::game::native_entity_refs::tests::with_client_game(|game| {
        client_player(game);
        // Player 8's hook: the server's last packet put it at (4.5, 64, 0.5); the
        // client's copy has since moved on, as a hook does between packets.
        add_remote_player(game, 8, [4.5, 64.0, 4.5]);
        add(game, 40, "minecraft:fishing_bobber", [4.5, 64.0, 0.5], 8);
        game.set_remote_hook_position_for_test(40, Vec3::new(2.25, 65.375, -1.75));
        assert_eq!(
            game.client
                .remote
                .as_ref()
                .unwrap()
                .tracked_entity(40)
                .unwrap()
                .1,
            [4.5, 64.0, 0.5],
            "the tracked row still holds the packet's position"
        );

        let packet_point = [-1.5, 66.0, 4.0];
        assert_eq!(
            look_at(game, packet_point, Some((40, FEET))),
            (0xc30e2002, 0x409d3409),
            "the hook's live feet, not its row or the packet's point"
        );
        // Anchor.EYES: the bobber's 0.2125F eye height on its live y.
        let eyes = game.look_at_anchor(40, true).unwrap();
        assert_eq!(eyes[1].to_bits(), 0x4050659999a00000);
        assert_eq!(
            look_at(game, packet_point, Some((40, EYES))),
            (0xc30e2002, 0x3f273b6b)
        );

        // Projectile copies move between packets while their tracking rows retain the last pose.
        let at = Vec3::new(2.25, 65.375, -1.75);
        for (id, kind) in [
            (42, "minecraft:splash_potion"),
            (44, "minecraft:experience_bottle"),
        ] {
            add(game, id, kind, [4.5, 64.0, 0.5], 0);
            assert!(game.move_remote_thrown_for_test(id as u32, at));
        }
        add(game, 43, "minecraft:eye_of_ender", [4.5, 64.0, 0.5], 0);
        assert!(game.common.end.move_remote_eye(43, [at.x, at.y, at.z]));
        for (id, label) in [
            (42, "potion"),
            (43, "eye of ender"),
            (44, "experience bottle"),
        ] {
            assert_eq!(
                game.client
                    .remote
                    .as_ref()
                    .unwrap()
                    .tracked_entity(id)
                    .unwrap()
                    .1,
                [4.5, 64.0, 0.5],
                "{label}: the tracked row still holds the packet's position"
            );
            assert_eq!(
                look_at(game, packet_point, Some((id, FEET))),
                (0xc30e2002, 0x409d3409),
                "{label}"
            );
        }

        // A display eases through a teleport: its own copy is where the packet aims.
        add(game, 46, "minecraft:text_display", [4.5, 64.0, 0.5], 0);
        game.client.text_displays.0.get_mut(&46).unwrap().position =
            glam::DVec3::new(2.25, 65.375, -1.75);
        let live = [2.25f64, 65.375, -1.75];
        assert_eq!(game.look_at_anchor(46, false).unwrap(), live);
        assert_eq!(
            game.look_at_anchor(46, true).unwrap(),
            live,
            "no eye height"
        );

        // The local player is a client-level entity too: ClientPacketListener adds it on login.
        let feet = [0.5f64, 64.0, 0.5];
        assert_eq!(game.look_at_anchor(7, false).unwrap(), feet);
        let mut player_eyes = feet;
        player_eyes[1] = 64.0 + f64::from(1.62_f32);
        assert_eq!(game.look_at_anchor(7, true).unwrap(), player_eyes);

        // No entity 99 here: the packet's point.
        assert_eq!(
            look_at(game, packet_point, Some((99, FEET))),
            (0x41edf580, 0xc0ac531e)
        );

        let (_, level_pitch) = look_at(game, [0.5, 64.0 + f64::from(1.62_f32), 4.0], None);
        assert_eq!(level_pitch, (-0.0_f32).to_bits());

        // A mob's eyes: getEyeY's own 1.445F at a y a position subtraction would not round-trip.
        add(game, 41, "minecraft:creeper", [3.0, 64.1, 2.0], 0);
        let eyes = game.look_at_anchor(41, true).unwrap();
        assert_eq!(
            eyes.map(f64::to_bits),
            [3.0f64.to_bits(), 0x405062e147e66666, 2.0f64.to_bits()]
        );
        assert_eq!(
            look_at(game, packet_point, Some((41, EYES))),
            (0xc26c2510, 0x3fbca0e5)
        );

        // 63.1 is where `(y + 1.445F) - y` loses the offset's last bits.
        add(game, 45, "minecraft:creeper", [3.0, 63.1, 2.0], 0);
        assert_eq!(
            game.target_eye_height(Target::Mob(45)).to_bits(),
            f64::from(1.445_f32).to_bits()
        );

        // LeashFenceKnotEntity's packet carries the fence block; its copy sits recentred on it.
        add(game, 48, "minecraft:leash_knot", [4.0, 64.0, 0.0], 0);
        assert_eq!(game.look_at_anchor(48, false).unwrap(), [4.5, 64.375, 0.5]);
        let knot_feet = look_at(game, [4.5, 64.375, 0.5], None);
        assert_eq!(look_at(game, packet_point, Some((48, FEET))), knot_feet);

        // A scaled stand: LivingEntity.getDimensions doubles its 1.7775F eye height.
        add(game, 47, "minecraft:armor_stand", [3.0, 64.0, 2.0], 0);
        let scale = game
            .common
            .motion
            .attributes()
            .id("minecraft:scale")
            .unwrap();
        game.client
            .remote
            .as_mut()
            .unwrap()
            .synced_attributes
            .entry(47)
            .or_default()
            .insert(scale, 2.0);
        assert_eq!(
            game.target_eye_height(Target::Stand(47)).to_bits(),
            f64::from(1.7775_f32 * 2.0).to_bits()
        );
    });
}
