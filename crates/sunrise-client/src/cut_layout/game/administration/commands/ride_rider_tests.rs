//! `/ride <rider> mount <vehicle>` (`RideCommand.mount`) force-mounts
//! (`Entity.startRiding(vehicle, true, true)`), so any entity can ride, not only
//! players and mobs. The command's own refusals stay: riding a player, riding
//! already, and a riding loop.
use std::collections::HashSet;
use sunrise_core::geometry::Vec3;
use sunrise_core::nbt::Tag;
use sunrise_core::position::ChunkPos;
use sunrise_gameplay::game::native_entity_refs::tests::{
    bind_local_player, prepare_entity_ticking_neighborhood, with_game,
};
use sunrise_gameplay::game::server_side::ServerTurn;
use sunrise_gameplay_common::game::GameGameExt1;
use sunrise_gameplay_common::game::chat_common::ChatCommonGameExt1;
use sunrise_sim::motion::PlayerMotion;
use sunrise_sim::store::{key::EntityKey, occupant::ServerOccupant};

type Game<'a> = sunrise_gameplay::game::ServerGame<'a>;

/// Each rider kind and the NBT its summon needs. None is a `Mob`.
const RIDERS: [(&str, &str); 5] = [
    ("minecraft:armor_stand", ""),
    ("minecraft:minecart", ""),
    ("minecraft:oak_boat", ""),
    (
        "minecraft:item",
        r#",Item:{id:"minecraft:stone",count:1},PickupDelay:32767"#,
    ),
    ("minecraft:snowball", ""),
];

const PIG: (&str, &str) = ("minecraft:pig", ",NoAI:1b");

/// Each vehicle kind, its NBT and its `passengerAttachments` height (`EntityTypes`).
const VEHICLES: [(&str, &str, f32); 3] = [
    ("minecraft:minecart", "", 0.1875),
    // Switched off: a working one takes in the item that rides it.
    ("minecraft:hopper_minecart", ",Enabled:0b", 0.1875),
    ("minecraft:pig", ",NoAI:1b", 0.86875),
];

fn scene(check: impl FnOnce(&mut Game<'_>, &mut ServerTurn)) {
    with_game(|game| {
        game.with_turn(|game, lp| {
            prepare_entity_ticking_neighborhood(game, lp, ChunkPos::new(0, 0));
            game.hold_console_body(
                lp,
                Box::new(PlayerMotion::new(game.motion, Vec3::new(40.5, 64.0, 40.5))),
            );
            game.update_chunk_tickets(lp);
            bind_local_player(game, lp, 1, 99);
            game.set_allow_commands(true);
            game.build_registries();
            assert!(game.run_command(lp, "forceload add 0 0 15 15"));
            assert!(game.run_command(lp, "fill 0 63 0 15 63 15 minecraft:stone"));
            check(game, lp);
        });
    });
}

fn uuid(n: u32) -> String {
    format!("0000ca3e-0000-0000-0000-{n:012x}")
}

/// Summons `kind` with UUID number `n` and returns that UUID as a selector.
fn summon(
    game: &mut Game<'_>,
    lp: &mut ServerTurn,
    (kind, extra): (&str, &str),
    at: [f64; 3],
    n: u32,
) -> String {
    let nbt = format!("{{UUID:[I;51774,0,0,{n}]{extra}}}");
    game.summon_with_nbt(lp, kind, at, &nbt).unwrap();
    assert!(find(lp, n).is_some(), "{kind} was not summoned");
    uuid(n)
}

/// The live entity with UUID number `n`.
fn find(lp: &ServerTurn, n: u32) -> Option<EntityKey> {
    match lp
        .common
        .lv
        .store
        .by_uuid((51774_u128 << 96) | u128::from(n))?
    {
        ServerOccupant::Entity(key) => Some(key),
        _ => None,
    }
}

fn vehicle_of(lp: &ServerTurn, n: u32) -> Option<EntityKey> {
    let rider = ServerOccupant::Entity(find(lp, n).expect("a live rider"));
    match lp.common.lv.store.riding().vehicle_of(rider)? {
        ServerOccupant::Entity(key) => Some(key),
        _ => None,
    }
}

fn position(lp: &ServerTurn, n: u32) -> Vec3 {
    let key = find(lp, n).expect("a live entity");
    lp.common.lv.store.base(key).unwrap().position()
}

fn assert_seated(lp: &ServerTurn, rider: u32, vehicle: u32, height: f32, case: &str) {
    assert!(find(lp, rider).is_some(), "{case}: rider gone");
    assert_eq!(vehicle_of(lp, rider), find(lp, vehicle), "{case}: vehicle");
    let at = position(lp, vehicle);
    let want = Vec3::new(at.x, at.y + f64::from(height), at.z);
    assert_eq!(position(lp, rider), want, "{case}: seat");
}

#[test]
#[ignore = "daily"]
fn a_non_living_rider_mounts_carts_and_pigs_and_gets_off() {
    scene(|game, lp| {
        let mut n = 100;
        for (row, rider) in RIDERS.into_iter().enumerate() {
            for (column, (vehicle, extra, height)) in VEHICLES.into_iter().enumerate() {
                let case = format!("{} on {vehicle}", rider.0);
                let x = 1.5 + 5.0 * column as f64;
                let z = 1.5 + 3.0 * row as f64;
                let (v, r) = (n, n + 1);
                n += 2;
                let mount = summon(game, lp, (vehicle, extra), [x, 64.0, z], v);
                // In the air: a snowball on the floor hits it in its first ride tick.
                let passenger = summon(game, lp, rider, [x + 2.0, 66.0, z], r);
                let command = format!("ride {passenger} mount {mount}");
                assert!(game.run_command(lp, &command), "{case}: mount");
                assert_eq!(vehicle_of(lp, r), find(lp, v), "{case}: mounted");
                for _ in 0..3 {
                    game.tick_entities_walk(lp, true).unwrap();
                }
                assert_seated(lp, r, v, height, &case);
                let command = format!("ride {passenger} dismount");
                assert!(game.run_command(lp, &command), "{case}: dismount");
                assert_eq!(vehicle_of(lp, r), None, "{case}: dismounted");
                game.tick_entities_walk(lp, true).unwrap();
                assert_eq!(vehicle_of(lp, r), None, "{case}: stays off");
            }
        }
    });
}

/// `Entity.startRiding` links the rider without moving it; `Entity.rideTick`
/// then has the vehicle position it. `ServerPlayer.startRiding` calls
/// `positionRider` itself, so a player is seated at once.
#[test]
#[ignore = "daily"]
fn a_rider_takes_its_seat_on_its_first_ride_tick_and_a_player_at_once() {
    scene(|game, lp| {
        let riders = [PIG, ("minecraft:marker", "")];
        for (row, rider) in riders.into_iter().chain(RIDERS).enumerate() {
            let n = 100 + 2 * row as u32;
            let (v, r) = (n, n + 1);
            let z = 1.5 + 2.0 * row as f64;
            let pig = summon(game, lp, PIG, [1.5, 64.0, z], v);
            let passenger = summon(game, lp, rider, [6.5, 66.0, z], r);
            let command = format!("ride {passenger} mount {pig}");
            assert!(game.run_command(lp, &command), "{}: mount", rider.0);
            assert_eq!(vehicle_of(lp, r), find(lp, v), "{}: mounted", rider.0);
            assert_eq!(
                position(lp, r),
                Vec3::new(6.5, 66.0, z),
                "{}: moved before its ride tick",
                rider.0
            );
            game.tick_entities_walk(lp, true).unwrap();
            assert_seated(lp, r, v, 0.86875, rider.0);
        }

        let pig = summon(game, lp, PIG, [12.5, 64.0, 8.5], 1);
        assert!(game.run_command(lp, &format!("ride @p mount {pig}")));
        let at = lp.common.pl.player.as_ref().unwrap().position;
        // The pig's passenger point less the player's own 0.6 vehicle attachment.
        let y = 64.0 + f64::from(0.86875_f32) - 0.6;
        assert_eq!((at.x, at.z), (12.5, 8.5));
        assert!((at.y - y).abs() < 1e-6, "{} is not {y}", at.y);
    });
}

#[test]
#[ignore = "daily"]
fn a_non_living_rider_still_meets_rides_refusals() {
    scene(|game, lp| {
        let cart = summon(game, lp, ("minecraft:minecart", ""), [2.5, 64.0, 2.5], 1);
        let other = summon(game, lp, ("minecraft:minecart", ""), [6.5, 64.0, 2.5], 2);
        let stand = summon(game, lp, ("minecraft:armor_stand", ""), [2.5, 64.0, 6.5], 3);
        assert!(!game.run_command(lp, &format!("ride {stand} mount @p")));
        assert_eq!(vehicle_of(lp, 3), None);
        assert!(game.run_command(lp, &format!("ride {stand} mount {cart}")));
        assert!(!game.run_command(lp, &format!("ride {stand} mount {other}")));
        assert!(!game.run_command(lp, &format!("ride {cart} mount {stand}")));
        assert_eq!(vehicle_of(lp, 3), find(lp, 1));
        assert_eq!(vehicle_of(lp, 1), None);
        // A third level still sees the loop through a non-living passenger.
        assert!(game.run_command(lp, &format!("ride {other} mount {stand}")));
        assert!(!game.run_command(lp, &format!("ride {cart} mount {other}")));
        assert_eq!(vehicle_of(lp, 1), None);
    });
}

/// `Entity.teleport` stops the rider's ride, and a removed vehicle stops its
/// passengers' (`Entity.setRemoved`).
#[test]
#[ignore = "daily"]
fn non_living_riders_get_off_on_a_teleport_and_when_their_vehicle_is_killed() {
    scene(|game, lp| {
        for (row, rider) in RIDERS.into_iter().enumerate() {
            let n = 100 + 2 * row as u32;
            let (v, r) = (n, n + 1);
            let z = 1.5 + 3.0 * row as f64;
            let cart = summon(game, lp, ("minecraft:minecart", ""), [1.5, 64.0, z], v);
            let passenger = summon(game, lp, rider, [3.5, 66.0, z], r);
            let mount = format!("ride {passenger} mount {cart}");
            let case = rider.0;

            assert!(game.run_command(lp, &mount), "{case}: mount");
            assert!(game.run_command(lp, &format!("tp {passenger} 10.5 66 {z}")));
            assert_eq!(vehicle_of(lp, r), None, "{case}: off after the teleport");
            assert_eq!(position(lp, r), Vec3::new(10.5, 66.0, z), "{case}");

            assert!(game.run_command(lp, &mount), "{case}: mount again");
            assert!(game.run_command(lp, &format!("kill {cart}")));
            assert_eq!(vehicle_of(lp, r), None, "{case}: off the killed cart");
        }
    });
}

/// `Entity.save` writes every passenger under `Passengers`, and loading seats
/// each again (`EntityType.loadEntityRecursive`).
#[test]
#[ignore = "daily"]
fn non_living_riders_unload_with_their_vehicle_and_load_back_riding_it() {
    scene(|game, lp| {
        let pig = summon(game, lp, ("minecraft:pig", ",NoAI:1b"), [8.5, 64.0, 8.5], 1);
        for (n, rider) in (2..).zip(RIDERS) {
            // The riders start in another chunk: they leave with their vehicle's.
            let passenger = summon(game, lp, rider, [18.5, 66.0, 8.5], n);
            assert!(game.run_command(lp, &format!("ride {passenger} mount {pig}")));
        }
        game.tick_entities_walk(lp, true).unwrap();
        let mut chunks = game.entity_chunks(lp, &HashSet::from([(0, 0)]), true);
        assert_eq!(chunks.len(), 1);
        let (_, mut records) = chunks.remove(0);
        assert_eq!(records.len(), 1, "one tree: {records:?}");
        let record = records.remove(0);
        let Some(Tag::List(saved)) = record.get("Passengers") else {
            panic!("saved without passengers: {record:?}");
        };
        assert_eq!(saved.len(), RIDERS.len());
        for n in 1..=6 {
            assert_eq!(find(lp, n), None, "entity {n} stayed behind");
        }
        game.spawn_loaded_entity(lp, (0, 0), record);
        for (n, (kind, _)) in (2..).zip(RIDERS) {
            assert!(find(lp, n).is_some(), "{kind} did not load");
            assert_eq!(vehicle_of(lp, n), find(lp, 1), "{kind} loaded off the pig");
        }
        game.tick_entities_walk(lp, true).unwrap();
        for (n, (kind, _)) in (2..).zip(RIDERS) {
            assert_seated(lp, n, 1, 0.86875, kind);
        }
    });
}

/// The client seats passengers itself (`ClientLevel.tickPassenger`): the server
/// sends no positions for them.
#[test]
#[ignore = "daily"]
fn the_client_seats_non_living_riders_on_a_minecart() {
    use sunrise_client_lib::audio::Audio;
    use sunrise_gameplay_common::game::execution_role::ExecutionRole;
    use sunrise_gameplay_common::game::{Options, Progress};
    use sunrise_protocol::packets::play::{self, Clientbound as C};

    let root = sunrise_gameplay_common::game::test_fixtures::fixture_root();
    let settings = crate::settings::Settings::default();
    let loaded = crate::game::load_resources(
        sunrise_assets::resource_source::ResourceRoot::directory(root.clone()),
        Vec::new(),
        None,
        &root,
        &settings,
        std::time::Instant::now(),
        false,
        ExecutionRole::Client,
        &Progress::new(),
        &mut |_, _| unreachable!(),
    )
    .unwrap();
    let mut options = Options::parse(std::iter::empty()).unwrap().unwrap();
    options.resources = root.clone();
    options.execution_role = ExecutionRole::Client;
    let mut game = sunrise_client_gameplay::game::ClientGame::new(
        &loaded.resources,
        loaded.client_res.unwrap(),
        loaded.pack,
        loaded.client_pack.unwrap(),
        loaded.gui.unwrap(),
        options,
        settings,
        Audio::silent(&sunrise_assets::resource_source::ResourceSource::directory(
            root.clone(),
        )),
        None,
        sunrise_gameplay::game::server_side::integrated::serve,
        sunrise_gameplay::game::server_side::integrated::run_component_harness_on_server,
        crate::game::session_verifier(),
        crate::game::profile_resolver,
    )
    .unwrap();
    let (client, _server) = sunrise_protocol::connection::Pipe::pair();
    game.with_here(|game, lp| {
        game.connect_local(lp, client, "SeatTest").unwrap();
        game.client.remote.as_mut().unwrap().entity_id = 7;
        lp.common
            .pl
            .player
            .set_live(PlayerMotion::new(game.motion, Vec3::ZERO));
        let add = |g: &mut sunrise_client_gameplay::game::ClientGame<'_>,
                   lp: &mut sunrise_client_gameplay::game::ClientTurn,
                   id: i32,
                   kind: &str,
                   position: [f64; 3]| {
            let types = &g.client.remote.as_ref().unwrap().builtin;
            let kind = types
                .get("minecraft:entity_type")
                .unwrap()
                .id(kind)
                .unwrap();
            g.handle_packet(
                lp,
                C::AddEntity(play::AddEntity {
                    id,
                    uuid: u128::from(id.cast_unsigned()) + 1000,
                    kind,
                    position,
                    velocity: [0.0; 3],
                    pitch: 0,
                    yaw: 0,
                    head_yaw: 0,
                    data: 0,
                }),
            )
            .unwrap();
        };
        add(game, lp, 40, "minecraft:minecart", [2.0, 64.0, 3.0]);
        let riders: Vec<i32> = (41..).take(RIDERS.len()).collect();
        for (&id, (kind, _)) in riders.iter().zip(RIDERS) {
            add(game, lp, id, kind, [9.0, 70.0, 9.0]);
        }
        game.handle_packet(
            lp,
            C::SetPassengers(play::SetPassengers {
                vehicle: 40,
                passengers: riders.clone(),
            }),
        )
        .unwrap();
        game.client_position_riders(lp);
        for (&id, (kind, _)) in riders.iter().zip(RIDERS) {
            let key = game.client.replicas.key_by_wire_i32(id).unwrap();
            let at = game.client.replica_store.base(key).unwrap().position();
            assert_eq!(
                at,
                Vec3::new(2.0, 64.0 + f64::from(0.1875_f32), 3.0),
                "{kind}"
            );
        }
    });
}
