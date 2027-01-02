//! A chunk is loaded for commands and its entities are found while its ticket level is `FULL`
//! (33) or better (`ServerChunkCache.hasChunk`, `Visibility.fromFullChunkStatus`), however many
//! columns the level keeps past that.
use super::clone_writes_tests::{game, load_chunk, run};
use sunrise_gameplay::game::{ServerGame, server_side::ServerTurn};
use sunrise_sim::ticket_levels::Sources;

fn said(game: &mut ServerGame<'_>, lp: &mut ServerTurn, command: &str) -> Option<String> {
    match run(game, lp, command) {
        (true, _) => None,
        (false, said) => Some(said.expect("a refusal says why")),
    }
}

/// `/forceload` holds level 31: `FULL` ends two chunks out, and the columns at three and four are
/// kept but not loaded.
#[test]
#[ignore = "daily"]
fn commands_reach_two_chunks_from_a_force_loaded_one() {
    let mut resources = None;
    let mut game = game(&mut resources);
    game.with_turn(|game, lp| {
        lp.lv.chunk_ticking.tickets.update(Some(Sources::default()));
        for x in -4..=4 {
            load_chunk(game, lp, x, 0);
        }
        let not_loaded = Some("That position is not loaded".to_owned());
        assert_eq!(said(game, lp, "setblock 0 100 0 barrel"), not_loaded);
        // The ticket counts at once, as the `getChunk` of `ServerLevel.setChunkForced` has it.
        assert!(game.run_command(lp, "forceload add 0 0"));
        for chunk in -4..=4 {
            let expected = (i32::abs(chunk) > 2).then(|| not_loaded.clone()).flatten();
            let x = chunk * 16;
            for command in [
                format!("setblock {x} 100 0 barrel"),
                format!("data get block {x} 100 0"),
                format!("fill {x} 101 0 {x} 102 0 stone"),
                format!("clone {x} 101 0 {x} 102 0 {x} 110 0"),
                format!("fillbiome {x} 100 0 {x} 100 0 minecraft:desert"),
                format!("execute positioned {x} 0 0 positioned over world_surface run seed"),
            ] {
                assert_eq!(said(game, lp, &command), expected, "{command}");
            }
        }
    });
}

/// A view distance of 4 has its `FULL` ring six chunks from the player: a stand seven or eight
/// chunks away is out of every lookup while its column is kept, and back when the player is.
#[test]
#[ignore = "daily"]
fn entities_past_the_full_ring_are_hidden_from_commands() {
    let mut resources = None;
    let mut game = game(&mut resources);
    game.with_turn(|game, lp| {
        load_chunk(game, lp, 0, 0);
        for summon in [
            "summon armor_stand 8 64 8 {Tags:[\"edge\"],NoGravity:1b,UUID:[I;1,2,3,4]}",
            "summon pig 8 64 8 {Tags:[\"edge\"],NoAI:1b}",
            "summon item 8 64 8 {Tags:[\"edge\"],Item:{id:\"minecraft:stone\"}}",
        ] {
            assert!(game.run_command(lp, summon), "{summon}");
        }
        for away in [0, 6, 7, 8, 6] {
            lp.lv.chunk_ticking.tickets.update(Some(Sources {
                players: vec![(away, 0)],
                view_distance: 4,
                simulation_distance: 4,
                ..Default::default()
            }));
            let found = away <= 6;
            for command in [
                "execute if entity @e[tag=edge,type=armor_stand]",
                "execute if entity @e[tag=edge,type=pig,distance=..1000]",
                "execute if entity @e[tag=edge,type=item,sort=nearest,limit=1]",
                "data get entity 00000001-0000-0002-0000-000300000004 Pos",
            ] {
                assert_eq!(run(game, lp, command).0, found, "{away} away: {command}");
            }
            let count = run(game, lp, "execute if entity @e[tag=edge]").1;
            let passed = found.then(|| "Test passed. Count: 3".to_owned());
            assert_eq!(
                count,
                passed.or(Some("Test failed".to_owned())),
                "{away} away"
            );
        }
    });
}
