//! `entity_set_hanging_direction` and `entity_set_item_frame_rotation` on a server: a frame and a
//! painting turn and their bounds follow, a painting refuses up and down, a frame's item turns
//! with vanilla's wrap, and another kind is refused.
use super::native_entity_refs::tests::with_resident_game;
use sunrise_core::geometry::Direction;
use sunrise_sim::entities::{ItemFrame, Painting};

const FRAME: u32 = 900;
const PAINTING: u32 = 901;

/// A server's game with a south-facing item frame and painting hanging at 4, 70, 4 and 4, 70, 6.
fn with_hanging(test: impl FnOnce(&mut sunrise_gameplay::game::ServerGame<'_>)) {
    with_resident_game(|game| {
        game.options.dedicated = Some(Vec::new());
        game.with_turn(|game, lp| with_hanging_in(game, lp));
        test(game);
    });
}

fn with_hanging_entities<S: sunrise_gameplay_common::game::TurnSide>(
    lp: &mut sunrise_gameplay_common::game::Turn<S>,
) {
    lp.common.lv.entities.item_frames.push(ItemFrame {
        attachment_lifetime: Default::default(),
        join: Default::default(),
        id: FRAME,
        pos: [4, 70, 4],
        facing: 3,
        glow: false,
        item: None,
        rotation: 0,
        drop_chance: 1.0,
        fixed: false,
        invisible: false,
        custom_name: None,
        random: sunrise_core::random::LegacyRandom::new(0),
        check_interval: 0,
        ticks: 0,
    });
    lp.common.lv.entities.paintings.push(Painting {
        attachment_lifetime: Default::default(),
        join: Default::default(),
        id: PAINTING,
        pos: [4, 70, 6],
        facing: 0,
        variant: Some("minecraft:kebab".into()),
        asset: None,
        width: 1,
        height: 1,
        check_interval: 0,
        ticks: 0,
    });
}

fn with_hanging_in(
    game: &mut sunrise_gameplay::game::ServerGame<'_>,
    lp: &mut sunrise_gameplay::game::server_side::ServerTurn,
) {
    with_hanging_entities(lp);
    game.server.next_entity = game.server.next_entity.max(PAINTING);
}

/// Which axes of a box are thin (a hanging entity's depth).
fn thin((lo, hi): ([f64; 3], [f64; 3])) -> [bool; 3] {
    std::array::from_fn(|axis| hi[axis] - lo[axis] < 0.1)
}

#[test]
#[ignore = "daily"]
fn a_frame_turns_to_every_direction_and_its_bounds_follow() {
    with_hanging(|game| {
        game.with_turn(|game, lp| {
            let frame = game.entity(lp, FRAME).expect("the frame's handle");
            assert_eq!(
                thin(lp.common.lv.entities.item_frames[0].bounds()),
                [false, false, true]
            );
            assert!(game.entity_set_hanging_direction(lp, frame, Direction::West));
            assert_eq!(lp.common.lv.entities.item_frames[0].facing, 4);
            assert_eq!(
                thin(lp.common.lv.entities.item_frames[0].bounds()),
                [true, false, false]
            );
            assert!(game.entity_set_hanging_direction(lp, frame, Direction::Up));
            assert_eq!(lp.common.lv.entities.item_frames[0].facing, 1);
            assert_eq!(
                thin(lp.common.lv.entities.item_frames[0].bounds()),
                [false, true, false]
            );
            assert!(game.entity_set_hanging_direction(lp, frame, Direction::Down));
            assert_eq!(lp.common.lv.entities.item_frames[0].facing, 0);
            assert!(game.entity_set_hanging_direction(lp, frame, Direction::South));
            assert_eq!(lp.common.lv.entities.item_frames[0].facing, 3);
        });
    });
}

#[test]
#[ignore = "daily"]
fn a_painting_turns_only_to_a_horizontal_direction() {
    with_hanging(|game| {
        game.with_turn(|game, lp| {
            let painting = game.entity(lp, PAINTING).expect("the painting's handle");
            // Its 2D data value: south 0, west 1, north 2, east 3.
            assert!(game.entity_set_hanging_direction(lp, painting, Direction::East));
            assert_eq!(lp.common.lv.entities.paintings[0].facing, 3);
            assert_eq!(
                thin(lp.common.lv.entities.paintings[0].bounds()),
                [true, false, false]
            );
            assert!(game.entity_set_hanging_direction(lp, painting, Direction::North));
            assert_eq!(lp.common.lv.entities.paintings[0].facing, 2);
            assert!(!game.entity_set_hanging_direction(lp, painting, Direction::Up));
            assert!(!game.entity_set_hanging_direction(lp, painting, Direction::Down));
            assert_eq!(
                lp.common.lv.entities.paintings[0].facing, 2,
                "a refused direction changes nothing"
            );
        });
    });
}

#[test]
#[ignore = "daily"]
fn a_frames_item_turns_with_vanillas_wrap_and_other_kinds_are_refused() {
    with_hanging(|game| {
        game.with_turn(|game, lp| {
            let frame = game.entity(lp, FRAME).expect("the frame's handle");
            let painting = game.entity(lp, PAINTING).expect("the painting's handle");
            assert!(game.entity_set_item_frame_rotation(lp, frame, 5));
            assert_eq!(lp.common.lv.entities.item_frames[0].rotation, 5);
            // ItemFrame.setRotation keeps `rotation % 8`.
            assert!(game.entity_set_item_frame_rotation(lp, frame, 13));
            assert_eq!(lp.common.lv.entities.item_frames[0].rotation, 5);
            assert!(game.entity_set_item_frame_rotation(lp, frame, 8));
            assert_eq!(lp.common.lv.entities.item_frames[0].rotation, 0);
            // A painting has no item to turn.
            assert!(!game.entity_set_item_frame_rotation(lp, painting, 2));
        });
    });
}

/// The facing (`HangingEntity.DATA_DIRECTION`, entry 8) the tracker holds for entity `id`: its
/// value, or the default it sends once the value is left out (`ServerEntity.sendDirtyEntityData`).
fn tracked_facing(
    game: &mut sunrise_gameplay::game::ServerGame<'_>,
    lp: &mut sunrise_gameplay::game::server_side::ServerTurn,
    id: u32,
) -> Option<i32> {
    use sunrise_protocol::entity_data::Value;
    let mut states = sunrise_sim::lan::entity::States::default();
    game.lan_object_states(lp, &mut states, false, 0);
    let state = states
        .as_slice()
        .iter()
        .find(|e| e.id == id as i32)
        .expect("the hanging entity is tracked");
    let entry = state
        .meta
        .iter()
        .chain(&state.defaults)
        .find(|m| m.0 == 8)?;
    match entry.2 {
        Value::Id(facing) => Some(facing),
        _ => None,
    }
}

#[test]
#[ignore = "daily"]
fn a_hanging_entity_turned_back_to_south_is_sent_south() {
    super::native_guest_turn_tests::with_resident_guests(|game| {
        game.with_turn(|game, lp| {
            game.options.dedicated = Some(Vec::new());
            with_hanging_in(game, lp);
            let frame = game.entity(lp, FRAME).expect("the frame's handle");
            let painting = game.entity(lp, PAINTING).expect("the painting's handle");
            for (entity, id, away) in [(frame, FRAME, 4), (painting, PAINTING, 4)] {
                assert!(game.entity_set_hanging_direction(lp, entity, Direction::West));
                assert_eq!(tracked_facing(game, lp, id), Some(away));
                // South is the default, left out of the entity's data: the clients still hold west
                // unless the default is sent.
                assert!(game.entity_set_hanging_direction(lp, entity, Direction::South));
                assert_eq!(tracked_facing(game, lp, id), Some(3));
            }
        })
    });
}

#[cfg(feature = "client")]
#[test]
#[ignore = "daily"]
fn a_client_turns_its_painting_with_the_servers_direction() {
    use sunrise_protocol::entity_data::{Value, serializer};
    super::native_entity_refs::tests::with_client_game(|game| {
        game.with_here(|game, lp| {
            let (pipe, _server) = sunrise_protocol::connection::Pipe::pair();
            game.connect_local(lp, pipe, "Paintings").unwrap();
            with_hanging_entities(lp);
            let direction = |d| [(8, serializer::DIRECTION, Value::Id(d))];
            // West (3D value 4): the painting keeps its 2D value, 1.
            game.remote_object_data(lp, PAINTING as i32, &direction(4));
            assert_eq!(lp.common.lv.entities.paintings[0].facing, 1);
            // Up is no direction a painting takes: it stays.
            game.remote_object_data(lp, PAINTING as i32, &direction(1));
            assert_eq!(lp.common.lv.entities.paintings[0].facing, 1);
            // Back to south, the default the server sends: 0.
            game.remote_object_data(lp, PAINTING as i32, &direction(3));
            assert_eq!(lp.common.lv.entities.paintings[0].facing, 0);
        });
    });
}

/// `Entity.setInvisible` on an item frame (#5358): the handle reads and writes the frame's flag,
/// the tracker sends it in the shared flags (entry 0, bit `0x20`), and a painting, which keeps no
/// flag, is refused.
#[test]
#[ignore = "daily"]
fn a_frame_is_hidden_and_shown_through_its_handle() {
    use sunrise_protocol::entity_data::Value;
    sunrise_gameplay::game::native_guest_turn_tests::with_resident_guests(|game| {
        game.with_turn(|game, lp| {
            game.options.dedicated = Some(Vec::new());
            with_hanging_in(game, lp);
            let frame = game.entity(lp, FRAME).expect("the frame's handle");
            let painting = game.entity(lp, PAINTING).expect("the painting's handle");
            let tracked_flags =
                |game: &mut sunrise_gameplay::game::ServerGame<'_>,
                 lp: &mut sunrise_gameplay::game::server_side::ServerTurn| {
                    let mut states = sunrise_sim::lan::entity::States::default();
                    game.lan_object_states(lp, &mut states, false, 0);
                    let state = states
                        .as_slice()
                        .iter()
                        .find(|e| e.id == FRAME as i32)
                        .expect("the frame is tracked");
                    state.meta.iter().find_map(|m| match m {
                        (0, _, Value::Byte(flags)) => Some(*flags),
                        _ => None,
                    })
                };
            assert_eq!(game.entity_is_invisible(lp, frame), Some(false));
            assert!(game.entity_set_invisible(lp, frame, true));
            assert!(lp.common.lv.entities.item_frames[0].invisible);
            assert_eq!(game.entity_is_invisible(lp, frame), Some(true));
            assert_eq!(tracked_flags(game, lp), Some(0x20));
            assert!(game.entity_set_invisible(lp, frame, false));
            assert_eq!(game.entity_is_invisible(lp, frame), Some(false));
            assert_eq!(tracked_flags(game, lp), None);
            assert!(!game.entity_set_invisible(lp, painting, true));
            assert_eq!(game.entity_is_invisible(lp, painting), None);
        });
    });
}

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;
