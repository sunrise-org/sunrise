//! `LivingEntity.onAttributeUpdated(SCALE)`: the tick after a write to
//! `minecraft:scale` resizes the mob (`refreshDimensions`), and one that grew
//! into a block is moved out of it (`fudgePositionAfterSizeChange`).
use super::effect_attribute_tests::with_game;
use sunrise_core::geometry::{Aabb, Vec3};
use sunrise_gameplay::game::{ServerGame, server_side::ServerTurn};
use sunrise_sim::store::key::EntityKey;

/// `/attribute`'s write of the scale, and a load of it into the live mob.
fn writes(scale: f64) -> [String; 2] {
    [
        format!("attribute @e[tag=t,limit=1] minecraft:scale base set {scale}"),
        format!(
            "data merge entity @e[tag=t,limit=1] {{attributes:[{{id:\"minecraft:scale\",base:{scale}d}}]}}"
        ),
    ]
}

fn run(game: &mut ServerGame<'_>, lp: &mut ServerTurn, commands: &[&str]) {
    for command in commands {
        assert!(game.run_command(lp, command), "{command}");
    }
}

/// Summons `mob` with `nbt`, standing still at `at`, and gives it its first tick.
fn summon(
    game: &mut ServerGame<'_>,
    lp: &mut ServerTurn,
    mob: &str,
    at: Vec3,
    nbt: &str,
) -> EntityKey {
    let command = format!(
        "summon minecraft:{mob} {} {} {} {{NoAI:1b,NoGravity:1b,Tags:[\"t\"]{nbt}}}",
        at.x, at.y, at.z
    );
    run(game, lp, &[&command]);
    game.tick_creature_entities(lp).unwrap();
    let id = format!("minecraft:{mob}");
    let mut mobs = lp.common.lv.bodies.mobs.iter();
    let (key, _) = mobs.find(|(_, m)| m.kind.id == id).expect("the mob");
    key
}

/// Where a mob stands, its box and its health.
#[derive(Debug, PartialEq)]
struct State {
    at: [f64; 3],
    bounds: Aabb,
    health: f32,
}

fn state(game: &mut ServerGame<'_>, lp: &mut ServerTurn, key: EntityKey) -> State {
    let health = game
        .with_mob_synced(lp, key, |synced| synced.health())
        .unwrap();
    let base = lp.common.lv.store.base(key).unwrap();
    let mob = lp.common.lv.bodies.mobs.get(key).unwrap();
    State {
        at: base.position().components(),
        bounds: mob.bounds(base),
        health,
    }
}

/// Runs each of [`writes`] on a fresh mob, ticks it, and hands `check` its state before and after.
fn resized(
    blocks: &[&str],
    (mob, nbt): (&str, &str),
    at: Vec3,
    scale: f64,
    check: impl Fn(State, State),
) {
    for write in writes(scale) {
        with_game(|game| {
            game.with_turn(|game, lp| {
                run(game, lp, blocks);
                let key = summon(game, lp, mob, at, nbt);
                let before = state(game, lp, key);
                assert_eq!(before.at, at.components(), "{write}");
                run(game, lp, &[&write]);
                // The write only dirties the attribute.
                assert_eq!(state(game, lp, key), before, "{write}");
                game.tick_creature_entities(lp).unwrap();
                check(before, state(game, lp, key));
            });
        });
    }
}

fn assert_near(at: [f64; 3], expected: [f64; 3]) {
    let near = at.iter().zip(expected).all(|(a, b)| (a - b).abs() < 1.0e-7);
    assert!(near, "{at:?}, not {expected:?}");
}

const FLOOR: &str = "fill 0 63 0 8 63 8 stone";
const WALL: &str = "fill 4 64 0 4 68 8 stone";

/// A cow (0.9 by 1.4) with its side on the wall at x = 4 grows to 1.8 by 2.8:
/// its middle goes to 0.9 from the wall, still on the floor, and the wall
/// never hurts it.
#[test]
#[ignore = "daily"]
fn a_mob_that_grows_beside_a_wall_moves_off_it() {
    let at = Vec3::new(4.0 - f64::from(0.9_f32) / 2.0, 64.0, 2.5);
    resized(&[FLOOR, WALL], ("cow", ""), at, 2.0, |before, after| {
        assert_near(after.at, [4.0 - f64::from(1.8_f32) / 2.0, 64.0, 2.5]);
        assert!(
            after.bounds.max_position().x <= 4.0 + 1.0e-7,
            "{:?}",
            after.bounds
        );
        assert!((after.bounds.max_position().y - 66.8).abs() < 1.0e-5);
        assert_eq!(after.health, before.health);
    });
}

/// In open air every spot is free, so the mob keeps the middle of its box: it
/// does not move sideways, and its feet go down by half of what it grew.
#[test]
#[ignore = "daily"]
fn a_mob_that_grows_in_the_air_keeps_its_middle() {
    let at = Vec3::new(2.5, 100.0, 2.5);
    resized(&[], ("cow", ""), at, 2.0, |_, after| {
        assert_near(after.at, [2.5, 100.0 - f64::from(1.4_f32) / 2.0, 2.5]);
        assert_eq!([after.at[0], after.at[2]], [2.5, 2.5]);
    });
}

#[test]
#[ignore = "daily"]
fn a_mob_that_shrinks_stays() {
    let at = Vec3::new(4.0 - f64::from(0.9_f32) / 2.0, 64.0, 2.5);
    resized(&[FLOOR, WALL], ("cow", ""), at, 0.5, |before, after| {
        assert_eq!(after.at, at.components());
        assert!(after.bounds.max_position().y < before.bounds.max_position().y);
    });
}

/// Boxed in on all sides, no spot takes the bigger cow at either height: it stays.
#[test]
#[ignore = "daily"]
fn a_mob_with_no_free_spot_stays() {
    let boxed = ["fill 0 62 0 6 68 6 stone", "fill 2 64 2 2 65 2 air"];
    let at = Vec3::new(2.5, 64.0, 2.5);
    resized(&boxed, ("cow", ""), at, 2.0, |_, after| {
        assert_eq!(after.at, at.components());
        assert!(after.bounds.max_position().x > 3.0);
    });
}

/// Under a ceiling two blocks up the 2.8 high cow fits nowhere, but its new
/// width does at its old height: it moves off the wall, a hair above the floor.
#[test]
#[ignore = "daily"]
fn a_mob_too_tall_for_the_room_still_moves_off_the_wall() {
    let ceiling = "fill 0 66 0 8 66 8 stone";
    let at = Vec3::new(4.0 - f64::from(0.9_f32) / 2.0, 64.0, 2.5);
    resized(&[FLOOR, WALL, ceiling], ("cow", ""), at, 2.0, |_, after| {
        assert_near(
            after.at,
            [4.0 - f64::from(1.8_f32) / 2.0, 64.0 + 1.0e-6, 2.5],
        );
        assert!(after.at[1] > 64.0);
    });
}

/// `refreshDimensions` nudges nothing over 4 blocks: a cow of 4.5 by 7 stays.
#[test]
#[ignore = "daily"]
fn a_mob_that_grows_past_four_blocks_stays() {
    let at = Vec3::new(4.0 - f64::from(0.9_f32) / 2.0, 64.0, 2.5);
    resized(&[FLOOR, WALL], ("cow", ""), at, 5.0, |_, after| {
        assert_eq!(after.at, at.components());
    });
}

/// `AbstractCubeMob.refreshDimensions` puts a cube back where it stood.
#[test]
#[ignore = "daily"]
fn a_cube_that_grows_beside_a_wall_stays() {
    let at = Vec3::new(3.5, 64.0, 2.5);
    resized(&[FLOOR, WALL], ("slime", ",Size:1"), at, 2.0, |_, after| {
        assert_eq!(after.at, at.components());
        assert!(after.bounds.max_position().x > 4.0);
    });
}
