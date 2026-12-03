//! The players' boxes the guests' turns of one tick share (`building_cache`):
//! a guest teleported, killed or put in spectator mode in the middle of the
//! tick blocks placement where it is now, as when each turn built the boxes
//! afresh, not at its box from the start of the tick. A killed guest's body
//! still blocks until `LivingEntity.tickDeath` removes it at death tick 20.
use crate::settings::Settings;
use std::sync::{Arc, atomic::AtomicI32, mpsc};
use sunrise_level::chunk::Chunk;
use sunrise_protocol::packets::configuration::ClientInformation;
use sunrise_sim::{
    lan::{Joined, NetConfig, PlayerSender, guest::Guest, hub::HubConfig},
    motion::PlayerMotion,
};
use {
    crate::game::*,
    sunrise_gameplay_common::game::{Dim, Options, Progress, Vec3},
};

pub(crate) type Boxes = Vec<([f64; 3], [f64; 3])>;

pub(crate) fn game<'a>(
    resources: &'a mut Option<std::sync::Arc<sunrise_gameplay_common::game::Resources>>,
) -> sunrise_gameplay::game::ServerGame<'a> {
    let root = crate::prepared_test_root::prepared_root(&[]);
    let settings = Settings::default();
    let loaded = load_resources(
        sunrise_assets::resource_source::ResourceRoot::directory(root.clone()),
        Vec::new(),
        None,
        &root,
        &settings,
        std::time::Instant::now(),
        false,
        sunrise_gameplay_common::game::execution_role::ExecutionRole::IntegratedServer,
        &Progress::new(),
        &mut |_, _| unreachable!(),
    )
    .unwrap();
    let mut options = Options::parse(std::iter::empty()).unwrap().unwrap();
    options.resources = root.clone();
    options.execution_role =
        sunrise_gameplay_common::game::execution_role::ExecutionRole::IntegratedServer;
    let res = resources.insert(loaded.resources);
    let mut game = sunrise_gameplay::game::ServerGame::new(
        res,
        loaded.pack,
        options,
        settings.sim_settings(),
        None,
        crate::game::profile_resolver,
    )
    .unwrap();
    game.with_turn(|game, lp| {
        game.build_registries();
        game.set_allow_commands(true);
        for x in 0..2 {
            lp.common
                .lv
                .world
                .chunks
                .insert((x, 0), Arc::new(Chunk::empty(x, 0)));
            lp.common
                .lv
                .block_ticks
                .add_empty_chunk(sunrise_core::position::ChunkPos::new(x, 0))
                .unwrap();
        }
        assert!(game.run_command(lp, "fill 0 99 0 31 99 15 stone"));
        lp.common.pl.player = Some(Box::new(PlayerMotion::new(
            game.motion,
            Vec3::new(2.5, 100.0, 2.5),
        )));
        let net = NetConfig {
            announce: false,
            ..NetConfig::lan(0, "building-cache-test".into(), 3)
        };
        game.lan_host(
            lp,
            sunrise_gameplay::game::lan::LanSettings {
                port: 0,
                guest_commands: true,
                force_game_mode: false,
            },
            net,
            HubConfig {
                default_game_mode: 0,
                guest_commands: true,
                force_game_mode: false,
                hardcore: false,
                view_distance: 2,
                simulation_distance: 2,
                dimension: Dim::Overworld.id().into(),
                allow_flight: false,
                seed: 0,
                max_players: 3,
                integrated: false,
                levels: Default::default(),
                level_seeds: Default::default(),
            },
        )
        .unwrap();
        for (conn, name, x) in [(2, "Mover", 8.5), (3, "Builder", 14.5)] {
            let (tx, _rx) = mpsc::channel();
            let key = sunrise_sim::lan::PlayerSlab::allocate(
                &mut game.server.players,
                sunrise_sim::lan::ActorIdentity {
                    conn,
                    uuid: conn as u128,
                    entity_id: conn as i32,
                    fake: false,
                    name: name.into(),
                },
            )
            .unwrap();
            let mut guest = Guest::new(
                key,
                Joined {
                    conn,
                    uuid: conn as u128,
                    name: name.into(),
                    properties: Vec::new(),
                    info: ClientInformation::new(2),
                    brand: "test".into(),
                    sender: PlayerSender::new(tx, Arc::default()),
                    latency: Arc::new(AtomicI32::new(0)),
                    address: "127.0.0.1:25565".parse().unwrap(),
                    expected: false,
                },
                conn as i32,
                [x, 100.0, 8.5],
                0,
            );
            guest.placed = true;
            guest.loaded = true;
            let server = &mut game.server;
            server
                .players
                .get_mut(key)
                .unwrap()
                .body_parts()
                .seed([x, 100.0, 8.5]);
            server
                .lan
                .as_mut()
                .unwrap()
                .hub
                .guests
                .push(guest, &mut server.players);
        }
    });
    game
}

#[allow(unused_imports)]
pub(crate) use sunrise_gameplay::game::server_side::lan_actions_server::tick::building_cache_tests::seen_by_builder;

/// The Builder's view at the start of a tick, after `command` (and, with
/// `turns`, the guests' turns that follow it in the tick), and the same
/// without the shared boxes.
pub(crate) fn the_mover_changed_mid_tick(command: &str, turns: bool) -> (Boxes, Boxes, Boxes) {
    let mut resources = None;
    let mut game = game(&mut resources);
    game.with_turn(|game, lp| {
        sunrise_gameplay::game::server_side::lan_actions_server::building_cache(
            game.server.lan.as_ref(),
            &game.server.players,
        );
        let before = seen_by_builder(game, lp);
        assert!(game.run_command(lp, command), "{command}");
        if turns {
            game.tick_guests_inner(lp);
        }
        let cached = seen_by_builder(game, lp);
        sunrise_gameplay::game::server_side::lan_actions_server::building_cache(
            None,
            &game.server.players,
        );
        let fresh = seen_by_builder(game, lp);
        (before, cached, fresh)
    })
}

pub(crate) fn mover_at(boxes: &Boxes, x: f64) -> bool {
    boxes
        .iter()
        .any(|(min, max)| min[0] <= x && x <= max[0] && min[1] <= 100.5 && 100.5 <= max[1])
}

#[test]
#[ignore = "daily"]
fn a_teleported_guest_blocks_where_it_went_not_where_the_tick_began() {
    let (before, cached, fresh) = the_mover_changed_mid_tick("tp Mover 24.5 100 8.5", false);
    assert!(mover_at(&before, 8.5));
    assert!(!mover_at(&cached, 8.5) && mover_at(&cached, 24.5));
    assert_eq!(cached, fresh);
}

#[test]
#[ignore = "daily"]
fn a_guest_killed_mid_tick_still_blocks_until_its_body_is_removed() {
    // The kill takes its health; the guest dies in its own turn of the tick.
    // `ServerPlayer.die` leaves the body in the level (its pose may shrink the box).
    let (before, cached, fresh) = the_mover_changed_mid_tick("kill Mover", true);
    assert!(mover_at(&before, 8.5));
    assert!(
        cached
            .iter()
            .any(|(min, max)| min[0] <= 8.5 && 8.5 <= max[0])
    );
    assert_eq!(cached, fresh);
}

/// `BlockItem.canPlace` in a guest's turn: the Builder's stone is refused in the
/// cell of the Mover's dead body for its death ticks 0 to 19 and placed at tick
/// 20, when `LivingEntity.tickDeath` has removed the body (`EntityGetter.isUnobstructed`
/// skips only removed entities and spectators).
#[test]
#[ignore = "daily"]
fn a_guests_placement_is_refused_at_a_dead_guests_body_until_it_is_removed() {
    use sunrise_gameplay_common::game::{GuestUse, Hit};
    use sunrise_items::items::ItemStack;
    use sunrise_sim::first_person_sim::Hand;
    let mut resources = None;
    let mut game = game(&mut resources);
    let (floor, cell) = ([8, 99, 8], [8, 100, 8]);
    game.with_turn(|game, lp| {
        let keys = {
            let guests = &game.server.lan.as_ref().unwrap().hub.guests;
            [guests[0].player, guests[1].player]
        };
        game.server
            .players
            .get_mut(keys[1])
            .unwrap()
            .body_parts()
            .body
            .set_position([10.5, 100.0, 8.5]);
        let air = lp.common.lv.world.block(cell[0], cell[1], cell[2]);
        let hit = Hit {
            pos: floor,
            face: [0, 1, 0],
            point: [8.5, 100.0, 8.5],
            inside: false,
        };
        for death_time in [0, 19, 20] {
            let mut mover = game.server.players.get_mut(keys[0]).unwrap().body_parts();
            mover.body.set_health(0.0);
            mover.death.dead = true;
            mover.death.death_time = death_time;
            game.as_player(lp, 3, |g, lp| {
                lp.common.pl.using = None;
                lp.common.pl.cooldowns = Default::default();
                *g.held_mut(&mut lp.common) = Some(ItemStack::new("minecraft:stone", 1));
                g.server.forced_hit = Some(hit);
                g.server.guest_use = Some(GuestUse::on_block(Hand::Main));
                g.with_player_actor(lp, |g, lp| g.use_hand(lp, Some(&hit)))
                    .unwrap();
                g.server.guest_use = None;
            })
            .unwrap();
            let placed = lp.common.lv.world.block(cell[0], cell[1], cell[2]) != air;
            assert_eq!(placed, death_time >= 20, "death tick {death_time}");
        }
    })
}

#[test]
#[ignore = "daily"]
fn a_guest_put_in_spectator_mid_tick_no_longer_blocks() {
    let (before, cached, fresh) = the_mover_changed_mid_tick("gamemode spectator Mover", false);
    assert!(mover_at(&before, 8.5));
    assert!(!mover_at(&cached, 8.5));
    assert_eq!(cached, fresh);
}

use sunrise_gameplay_common::game::chat_common::ChatCommonGameExt1 as _;
