//! `Entity.isAffectedByBlocks` over item entities: `ItemEntity.tick` sets `noPhysics` while the item's box meets
//! a collision shape, and `applyEffectsFromBlocks` then runs no `entityInside`, nor does `Entity.move` collide.
use super::*;
use crate::game::native_entity_refs::tests::{prepare_entity_ticking_neighborhood, with_game_at};
use crate::game::server_side::ServerTurn;
use sunrise_core::position::ChunkPos;
use sunrise_core::random::{EntityRandom, LegacyRandom};
use sunrise_gameplay_common::game::Dim;
use sunrise_gameplay_common::game::chat_common::ChatCommonGameExt1 as _;
use sunrise_sim::store::{base::BaseFlags, key::EntityKey};
use sunrise_world::entity_move::MoverType;

/// The middle of the block under test, at (4, 200, 4).
const FREE: f64 = 4.5;
/// In the same block, with the item's box 0.115 into the stone at (5, 200, 4).
const STUCK: f64 = 4.99;

/// A server level in `dim` that ticks entities in chunk (0, 0), with no player, after `commands`.
fn with_level(
    dim: Dim,
    commands: &[&str],
    test: impl FnOnce(&mut ServerGame<'_>, &mut ServerTurn),
) {
    let root = crate::prepared_test_root::prepared_root(&[
        sunrise_core::prepared_test_support::SERVER_INPUTS,
        sunrise_core::prepared_test_support::WORLDGEN_INPUTS,
    ]);
    with_game_at(root, |game| {
        game.options.dedicated = Some(Vec::new());
        game.with_turn(|game, lp| {
            if dim != lp.common.lv.dim() {
                game.adopt_level_dim(lp, dim).unwrap();
            }
            prepare_entity_ticking_neighborhood(game, lp, ChunkPos::new(0, 0));
            game.build_registries();
            run(game, lp, "forceload add 0 0");
            for command in commands {
                run(game, lp, command);
            }
            game.sync_tick_chunks(lp);
            assert!(game.entity_ticking_area(lp)(4, 4));
            test(game, lp);
        });
    });
}

/// [`with_level`] holding `block` at (4, 200, 4) on stone and beside stone.
fn with_block(dim: Dim, block: &str, test: impl FnOnce(&mut ServerGame<'_>, &mut ServerTurn)) {
    let block = format!("setblock 4 200 4 {block}");
    let commands = ["setblock 4 199 4 stone", "setblock 5 200 4 stone", &block];
    with_level(dim, &commands, test);
}

fn run(game: &mut ServerGame<'_>, lp: &mut ServerTurn, command: &str) {
    assert!(
        game.as_console(lp, |g, lp| g.run_command(lp, command)),
        "{command}"
    );
}

/// Summon a floating stack of `item` at (`x`, `y`, 4.5); its store key.
fn summon(
    game: &mut ServerGame<'_>,
    lp: &mut ServerTurn,
    item: &str,
    [x, y]: [f64; 2],
) -> EntityKey {
    let before: Vec<EntityKey> = lp.common.lv.bodies.items.iter().map(|(k, _)| k).collect();
    let nbt = format!(r#"{{Item:{{id:"{item}",count:9}},PickupDelay:0s,NoGravity:1b}}"#);
    game.summon_with_nbt(lp, "minecraft:item", [x, y, 4.5], &nbt)
        .unwrap()
        .expect("the summoned item");
    let mut keys = lp.common.lv.bodies.items.iter().map(|(k, _)| k);
    keys.find(|k| !before.contains(k)).expect("a new item")
}

/// The block, entity and portal phases of one level tick, in `LEVEL_SCHEDULE`'s order.
fn tick(game: &mut ServerGame<'_>, lp: &mut ServerTurn) {
    game.level_data.game_time += 1;
    game.tick_blocks(lp).unwrap();
    game.tick_block_events(lp).unwrap();
    game.begin_level_entity_walk(lp);
    game.server.ticked_entities_through = u32::MAX;
    game.tick_entities_walk(lp, true).unwrap();
    game.find_entity_portals(lp);
    game.find_end_gateway_portals(lp);
}

fn no_physics(lp: &ServerTurn, item: EntityKey) -> bool {
    let base = lp.common.lv.store.base(item).expect("the item is live");
    base.flags.contains(BaseFlags::NO_PHYSICS)
}

fn id(lp: &ServerTurn, item: EntityKey) -> u32 {
    lp.common.lv.store.base(item).unwrap().id.get()
}

fn property(game: &ServerGame<'_>, lp: &ServerTurn, name: &str) -> String {
    let state = lp.common.lv.world.block(4, 200, 4);
    let def = game.pack.assets.registry.state(state).unwrap();
    def.properties[name].to_string()
}

/// Ticks until the stuck item has left the stone, checking after every tick that `triggered` is false.
fn never_triggers(
    game: &mut ServerGame<'_>,
    lp: &mut ServerTurn,
    item: EntityKey,
    triggered: impl Fn(&ServerGame<'_>, &ServerTurn) -> bool,
) {
    tick(game, lp);
    assert!(no_physics(lp, item), "the item starts in the stone");
    for n in 0..30 {
        assert!(!triggered(game, lp), "tick {n}");
        tick(game, lp);
    }
    assert!(!no_physics(lp, item), "the item was pushed out");
    assert!(!triggered(game, lp));
}

#[test]
#[ignore = "daily"]
fn an_item_without_physics_presses_no_weighted_plate() {
    let plate = "light_weighted_pressure_plate";
    with_block(Dim::Overworld, plate, |game, lp| {
        let item = summon(game, lp, "minecraft:coal", [STUCK, 200.02]);
        never_triggers(game, lp, item, |g, lp| property(g, lp, "power") != "0");
    });
    with_block(Dim::Overworld, plate, |game, lp| {
        summon(game, lp, "minecraft:coal", [FREE, 200.02]);
        tick(game, lp);
        tick(game, lp);
        assert_eq!(property(game, lp, "power"), "1");
    });
}

/// `BasePressurePlateBlock.getEntityCount` has no `noPhysics` check: once another item presses the
/// plate, the stuck one counts too.
#[test]
#[ignore = "daily"]
fn a_pressed_plate_counts_an_item_without_physics() {
    let plate = "light_weighted_pressure_plate";
    with_block(Dim::Overworld, plate, |game, lp| {
        let stuck = summon(game, lp, "minecraft:coal", [STUCK, 200.02]);
        summon(game, lp, "minecraft:stick", [FREE, 200.02]);
        tick(game, lp);
        assert!(no_physics(lp, stuck));
        tick(game, lp);
        assert_eq!(property(game, lp, "power"), "2");
    });
}

#[test]
#[ignore = "daily"]
fn an_item_without_physics_trips_no_tripwire() {
    with_block(Dim::Overworld, "tripwire", |game, lp| {
        let item = summon(game, lp, "minecraft:coal", [STUCK, 200.02]);
        never_triggers(game, lp, item, |g, lp| property(g, lp, "powered") == "true");
    });
    with_block(Dim::Overworld, "tripwire", |game, lp| {
        summon(game, lp, "minecraft:coal", [FREE, 200.02]);
        tick(game, lp);
        tick(game, lp);
        assert_eq!(property(game, lp, "powered"), "true");
    });
}

#[test]
#[ignore = "daily"]
fn an_item_without_physics_enters_no_end_portal() {
    with_block(Dim::Overworld, "end_portal", |game, lp| {
        let item = summon(game, lp, "minecraft:coal", [STUCK, 200.5]);
        let id = id(lp, item);
        never_triggers(game, lp, item, |_, lp| {
            lp.lv.portal_states.entities.contains_key(&id)
        });
    });
    with_block(Dim::Overworld, "end_portal", |game, lp| {
        let item = summon(game, lp, "minecraft:coal", [FREE, 200.5]);
        tick(game, lp);
        let id = id(lp, item);
        assert!(lp.lv.portal_states.entities.contains_key(&id));
    });
}

#[test]
#[ignore = "daily"]
fn an_item_without_physics_enters_no_end_gateway() {
    with_block(Dim::End, "end_gateway", |game, lp| {
        let item = summon(game, lp, "minecraft:coal", [STUCK, 200.5]);
        let id = id(lp, item);
        never_triggers(game, lp, item, |g, _| g.end.gateways.contains_key(&id));
    });
    with_block(Dim::End, "end_gateway", |game, lp| {
        let item = summon(game, lp, "minecraft:coal", [FREE, 200.5]);
        tick(game, lp);
        let id = id(lp, item);
        assert!(game.end.gateways.contains_key(&id));
    });
}

/// `WebBlock.entityInside` (`makeStuckInBlock`) and `BubbleColumnBlock.entityInside`.
#[test]
#[ignore = "daily"]
fn an_item_without_physics_is_not_held_by_a_cobweb_or_lifted_by_a_bubble_column() {
    for (x, stuck) in [(STUCK, true), (FREE, false)] {
        with_block(Dim::Overworld, "cobweb", |game, lp| {
            let item = summon(game, lp, "minecraft:coal", [x, 200.3]);
            tick(game, lp);
            assert_eq!(no_physics(lp, item), stuck);
            let held = lp.common.lv.bodies.items.get(item).unwrap().stuck;
            assert_eq!(held == Vec3::ZERO, stuck, "{held:?}");
        });
        with_block(Dim::Overworld, "bubble_column[drag=false]", |game, lp| {
            let item = summon(game, lp, "minecraft:coal", [x, 200.3]);
            tick(game, lp);
            assert_eq!(no_physics(lp, item), stuck);
            let rise = lp.common.lv.store.base(item).unwrap().velocity.y;
            assert_eq!(rise < 0.01, stuck, "{rise}");
        });
    }
}

fn motion(lp: &ServerTurn, item: EntityKey) -> (Vec3, Vec3) {
    let base = lp.common.lv.store.base(item).expect("the item is live");
    (base.position(), base.velocity)
}

/// The moving pistons' phase; the item's position and velocity before and after it.
fn push(
    game: &mut ServerGame<'_>,
    lp: &mut ServerTurn,
    item: EntityKey,
) -> ((Vec3, Vec3), (Vec3, Vec3)) {
    let before = motion(lp, item);
    game.tick_moving_pistons(lp).unwrap();
    (before, motion(lp, item))
}

/// `Entity.move` with `noPhysics` is `setPos` alone: a retracting piston moves an item stuck in it
/// and leaves its velocity, so the item flies on.
#[test]
#[ignore = "daily"]
fn a_piston_keeps_the_velocity_of_an_item_without_physics() {
    let mut pushes = 0;
    for seed in 0..4 {
        let mut commands = Vec::new();
        for x in [5, 6] {
            for (y, z) in [(199, 4), (201, 4), (200, 3), (200, 5)] {
                commands.push(format!("setblock {x} {y} {z} bedrock"));
            }
        }
        commands.push("setblock 4 200 4 piston[facing=east]".to_owned());
        commands.push("setblock 4 201 4 redstone_block".to_owned());
        let commands: Vec<&str> = commands.iter().map(String::as_str).collect();
        with_level(Dim::Overworld, &commands, |game, lp| {
            for _ in 0..5 {
                tick(game, lp);
                game.tick_moving_pistons(lp).unwrap();
            }
            assert_eq!(property(game, lp, "extended"), "true");
            let item = summon(game, lp, "minecraft:coal", [4.8, 200.4]);
            *lp.common.lv.store.random_mut(item).unwrap() =
                EntityRandom::own(LegacyRandom::new(seed));
            tick(game, lp);
            game.tick_moving_pistons(lp).unwrap();
            assert!(no_physics(lp, item), "the item is in the piston");
            run(game, lp, "setblock 4 201 4 bedrock");
            for _ in 0..4 {
                tick(game, lp);
                let ((from, velocity), (to, after)) = push(game, lp, item);
                if no_physics(lp, item) {
                    assert_ne!(velocity.x, 0.0);
                    assert_eq!(after, velocity, "seed {seed}");
                    pushes += usize::from(from != to);
                }
            }
        });
    }
    assert!(pushes > 0, "the piston moved a stuck item");
}

/// An item with physics still collides: a piston pushes it up to a wall, which stops it.
#[test]
#[ignore = "daily"]
fn a_piston_stops_an_item_with_physics_at_a_wall() {
    let commands = [
        "setblock 6 200 4 bedrock",
        "setblock 4 200 4 piston[facing=east]",
    ];
    with_level(Dim::Overworld, &commands, |game, lp| {
        let item = summon(game, lp, "minecraft:coal", [5.5, 200.4]);
        {
            let mut edit = game.edit_server(lp);
            let (mut actor, _) = edit.turn_view(item).unwrap();
            actor.set_velocity(Vec3::new(0.02, 0.0, 0.0));
        }
        run(game, lp, "setblock 4 201 4 redstone_block");
        for _ in 0..4 {
            tick(game, lp);
            let ((_, velocity), (to, after)) = push(game, lp, item);
            assert!(!no_physics(lp, item));
            if after.x == 0.0 {
                assert!(velocity.x > 0.0, "{velocity:?}");
                assert!((to.x - 5.875).abs() < 1.0e-6, "{to:?}");
                return;
            }
        }
        panic!("the piston never pushed the item to the wall");
    });
}

/// `moveEntityByPiston` calls `applyEffectsFromBlocks` after the move, which skips an item with `noPhysics`.
#[test]
#[ignore = "daily"]
fn a_pushed_item_without_physics_presses_no_plate() {
    for (x, stuck) in [(STUCK, true), (FREE, false)] {
        with_block(
            Dim::Overworld,
            "light_weighted_pressure_plate",
            |game, lp| {
                let item = summon(game, lp, "minecraft:coal", [x, 200.02]);
                tick(game, lp);
                assert_eq!(no_physics(lp, item), stuck);
                let velocity = motion(lp, item).1;
                let step = Vec3::new(0.0, 0.0, -0.0625);
                game.move_listed_entity(lp, item, MoverType::Piston, step);
                assert_eq!(motion(lp, item).1, velocity);
                assert_eq!(property(game, lp, "power") == "0", stuck);
            },
        );
    }
}
