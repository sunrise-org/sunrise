//! A client's living reads of the entities it tracks and `client_damage_event`, through a
//! logged-in client's packet handler (sunrise#7300, P9). Each case runs in a process of its own.
use crate::game::ClientGame;
use mod_api::{ClientDamageEventEvent, ClientHost};
use std::sync::{Arc, Mutex};
use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;
use sunrise_protocol::entity_data::{Value, serializer};
use sunrise_protocol::packets::play::{self, Clientbound as C};

/// The local player's network id in `logged_client`.
const LOCAL: i32 = 7;

/// A logged-in client with its own player's body and the server's two damage types,
/// `minecraft:generic` (0) and `minecraft:arrow` (1).
fn joined(game: &mut ClientGame<'_>) -> sunrise_protocol::connection::Pipe {
    use crate::game::client_side::native_client_session::tests::logged_client;
    let server = logged_client(game);
    game.common.player = Some(sunrise_sim::motion::PlayerMotion::new(
        game.common.motion,
        sunrise_core::geometry::Vec3::ZERO,
    ));
    let mut registries = (*game.client.remote.as_ref().unwrap().registries).clone();
    registries.registries.insert(
        "minecraft:damage_type".into(),
        vec![
            ("minecraft:generic".into(), None),
            ("minecraft:arrow".into(), None),
        ],
    );
    game.set_registries(Arc::new(registries)).unwrap();
    server
}

fn add(game: &mut ClientGame<'_>, id: i32, kind: &str) {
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
        uuid: 0x7300_0000 + id as u128,
        kind,
        position: [1.5, 64.0, 1.5],
        velocity: [0.0; 3],
        pitch: 0,
        yaw: 0,
        head_yaw: 0,
        data: 0,
    }))
    .unwrap();
}

fn damage(
    game: &mut ClientGame<'_>,
    id: i32,
    source_type: i32,
    cause: Option<i32>,
    direct: Option<i32>,
) {
    game.handle_packet(C::DamageEvent(play::DamageEvent {
        id,
        source_type,
        cause,
        direct,
        position: None,
    }))
    .unwrap();
}

/// A tracked cow is a living entity on a client: its health and baby flag are the ones the
/// server synced, its hurt flash restarts at 10 from the damage event and it has not died. The
/// reads a client keeps for its own player alone read None for it; an orb is not living. The
/// local player's hurt time follows its own damage event.
#[test]
#[ignore = "daily"]
fn a_client_reads_the_living_data_of_entities_it_tracks() {
    sunrise_gameplay_common::game::in_own_process(
        "game::native_hooks::client_damage_event_tests::a_client_reads_the_living_data_of_entities_it_tracks",
        || {
            use crate::game::native_entity_refs::tests::with_client_game;
            mod_platform::testing::with_mods(Default::default(), || {
                with_client_game(|game| {
                    let _server = joined(game);
                    add(game, 60, "minecraft:cow");
                    add(game, 61, "minecraft:experience_orb");
                    game.handle_packet(C::SetEntityData(play::SetEntityData {
                        id: 60,
                        values: vec![
                            // LivingEntity.DATA_HEALTH_ID and AgeableMob.DATA_BABY_ID.
                            (9, serializer::FLOAT, Value::Float(6.5)),
                            (16, serializer::BOOLEAN, Value::Bool(true)),
                        ],
                    }))
                    .unwrap();
                    let cow = game
                        .living(game.entity(60).unwrap())
                        .expect("a tracked cow");
                    let me = game.living(game.entity(LOCAL as u32).unwrap()).unwrap();
                    assert!(game.living(game.entity(61).unwrap()).is_none(), "an orb");
                    let host = &*game as &dyn ClientHost;
                    assert_eq!(cow.health(host), Some(6.5));
                    assert_eq!(cow.baby(host), Some(true));
                    assert_eq!(cow.hurt_time(host), Some(0));
                    assert_eq!(cow.death_time(host), Some(0));
                    assert_eq!(cow.absorption(host), None);
                    assert_eq!(cow.gliding_ticks(host), None);
                    assert_eq!(me.baby(host), Some(false));
                    assert_eq!(me.hurt_time(host), Some(0));
                    assert_eq!(me.death_time(host), Some(0));

                    damage(game, 60, 1, None, None);
                    let host = &*game as &dyn ClientHost;
                    assert_eq!(cow.hurt_time(host), Some(10));
                    assert_eq!(me.hurt_time(host), Some(0));
                    damage(game, LOCAL, 0, None, None);
                    let host = &*game as &dyn ClientHost;
                    assert_eq!(me.hurt_time(host), Some(10));

                    // EntityEvent.DEATH: the death animation starts at health 0.
                    game.handle_packet(C::EntityEvent(play::EntityEvent { id: 60, event: 3 }))
                        .unwrap();
                    let host = &*game as &dyn ClientHost;
                    assert_eq!(cow.health(host), Some(0.0));
                });
            });
        },
    );
}

/// What a listener heard: the hurt entity's id, the damage type, the cause's and the direct
/// entity's kinds, and the entity's hurt time read from the listener.
type Heard = (u32, String, Option<String>, Option<String>, Option<i32>);

struct Notifier(Arc<Mutex<Vec<Heard>>>);

#[mod_api::__subscriptions]
impl mod_api::Hooks for Notifier {
    fn client_damage_event(&self, host: &dyn ClientHost, event: &mut ClientDamageEventEvent<'_>) {
        let hurt_time = host
            .living(event.entity)
            .and_then(|living| living.hurt_time(host));
        self.0.lock().unwrap().push((
            event.entity.id(),
            event.damage_type.to_owned(),
            event.cause.map(str::to_owned),
            event.direct.map(str::to_owned),
            hurt_time,
        ));
    }
}

/// A skeleton's arrow hitting a tracked cow, and a hit of the local player with no source, are
/// each told once after the flash restarted; an untracked cause reads None. A hit of an untracked
/// entity, of an orb or of an unknown damage type is not told.
#[test]
#[ignore = "daily"]
fn a_client_hears_damage_events_of_living_entities_it_tracks() {
    sunrise_gameplay_common::game::in_own_process(
        "game::native_hooks::client_damage_event_tests::a_client_hears_damage_events_of_living_entities_it_tracks",
        || {
            use crate::game::native_entity_refs::tests::with_client_game;
            let heard = Arc::new(Mutex::new(Vec::new()));
            let mods = vec![mod_api::ModEntry::new(
                "notifier",
                Box::new(Notifier(heard.clone())),
            )]
            .into();
            mod_platform::testing::with_mods(mods, || {
                with_client_game(|game| {
                    let _server = joined(game);
                    add(game, 60, "minecraft:cow");
                    add(game, 61, "minecraft:experience_orb");
                    add(game, 62, "minecraft:skeleton");
                    add(game, 63, "minecraft:arrow");
                    damage(game, 60, 1, Some(62), Some(63));
                    damage(game, LOCAL, 0, None, None);
                    damage(game, 60, 1, Some(99), Some(63));
                    damage(game, 98, 0, None, None);
                    damage(game, 61, 0, None, None);
                    damage(game, 60, 5, None, None);
                    let text = |s: &str| Some(s.to_owned());
                    assert_eq!(
                        *heard.lock().unwrap(),
                        [
                            (
                                60,
                                "minecraft:arrow".to_owned(),
                                text("minecraft:skeleton"),
                                text("minecraft:arrow"),
                                Some(10),
                            ),
                            (
                                LOCAL as u32,
                                "minecraft:generic".to_owned(),
                                None,
                                None,
                                Some(10)
                            ),
                            (
                                60,
                                "minecraft:arrow".to_owned(),
                                None,
                                text("minecraft:arrow"),
                                Some(10),
                            ),
                        ]
                    );
                });
            });
        },
    );
}
