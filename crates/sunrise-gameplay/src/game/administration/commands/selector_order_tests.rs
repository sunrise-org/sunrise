//! The order `@e` and `@n` list entities in, as vanilla 26.3 `EntitySelector.addEntities` finds
//! them: with a search box, `EntitySectionStorage` order (sections, then the order each entity
//! joined its section); with none, `EntityLookup` order (the order they were added to the level).
use crate::game::native_entity_refs::tests::{prepare_entity_ticking_neighborhood, with_game_at};
use crate::game::server_side::ServerTurn;
use sunrise_core::nbt::Tag;
use sunrise_core::position::ChunkPos;
use sunrise_gameplay_common::game::chat_common::ChatCommonGameExt1 as _;

type Game<'a> = crate::game::ServerGame<'a>;

/// A server level with a stone floor at y 63, entity-ticking around the origin, and no player.
fn with_level(test: impl FnOnce(&mut Game<'_>, &mut ServerTurn)) {
    let root = crate::prepared_test_root::prepared_root(&[
        sunrise_core::prepared_test_support::SERVER_INPUTS,
        sunrise_core::prepared_test_support::WORLDGEN_INPUTS,
    ]);
    with_game_at(root, |game| {
        game.options.dedicated = Some(Vec::new());
        game.with_turn(|game, lp| {
            prepare_entity_ticking_neighborhood(game, lp, ChunkPos::new(0, 0));
            game.build_registries();
            run(game, lp, "forceload add -16 -16 15 15");
            game.sync_tick_chunks(lp);
            assert!(game.entity_ticking_area(lp)(8, 8));
            run(game, lp, "fill 4 63 4 12 63 12 stone");
            test(game, lp);
        });
    });
}

/// Run `command` as the console, which must succeed.
fn run(game: &mut Game<'_>, lp: &mut ServerTurn, command: &str) {
    assert!(
        game.as_console(lp, |g, lp| g.run_command(lp, command)),
        "{command}"
    );
}

/// Summon a `kind` at `at` tagged `tag`, with the further `nbt` fields.
fn summon(game: &mut Game<'_>, lp: &mut ServerTurn, tag: &str, kind: &str, at: &str, nbt: &str) {
    let command = format!("summon minecraft:{kind} {at} {{Tags:[\"{tag}\"]{nbt}}}");
    run(game, lp, &command);
}

/// The tags of what `selector` lists at `origin`, in the order `/execute as` runs them.
fn listed(game: &mut Game<'_>, lp: &mut ServerTurn, origin: &str, selector: &str) -> Vec<String> {
    run(game, lp, "data modify storage test:order seen set value []");
    // An empty selection fails the command.
    let command = format!(
        "execute positioned {origin} as {selector} run data modify storage test:order seen append from entity @s Tags[0]"
    );
    game.as_console(lp, |g, lp| g.run_command(lp, &command));
    let seen = game.score.storage.get("test:order").get("seen").cloned();
    let Some(Tag::List(tags)) = seen else {
        panic!("the list, got {seen:?}");
    };
    tags.into_iter()
        .map(|tag| match tag {
            Tag::String(tag) => tag.to_string().expect("a UTF-16 tag"),
            other => panic!("a tag, got {other:?}"),
        })
        .collect()
}

const SPOT: &str = "8.5 64 8.5";

#[test]
#[ignore = "daily"]
fn items_on_one_spot_keep_their_order_across_ticks_merges_and_respawns() {
    with_level(|game, lp| {
        let item = |game: &mut Game<'_>, lp: &mut ServerTurn, tag: &str, id: &str, more: &str| {
            let nbt = format!(",Item:{{id:\"minecraft:{id}\",{more}}}");
            summon(game, lp, tag, "item", SPOT, &nbt);
        };
        item(game, lp, "a", "stone", "count:1");
        item(game, lp, "b", "dirt", "count:1");
        item(game, lp, "c", "stone", "count:5");
        item(game, lp, "d", "oak_log", "count:1");
        const NEAR: &str = "@e[type=item,distance=..3]";
        let mut merged = false;
        for tick in 0..100 {
            let near = listed(game, lp, SPOT, NEAR);
            // The larger stone stack absorbs `a`; nothing else moves.
            merged |= near.len() == 3;
            let expected: &[&str] = if merged {
                &["b", "c", "d"]
            } else {
                &["a", "b", "c", "d"]
            };
            assert_eq!(near, expected, "tick {tick}");
            assert_eq!(listed(game, lp, SPOT, "@e[type=item]"), expected);
            game.tick_server(lp, false).unwrap();
        }
        assert!(merged, "the stone stacks merged");

        run(game, lp, "kill @e[tag=b]");
        item(game, lp, "e", "redstone", "count:1");
        assert_eq!(listed(game, lp, SPOT, NEAR), ["c", "d", "e"]);

        summon(
            game,
            lp,
            "f",
            "item",
            SPOT,
            ",Age:5998s,Item:{id:\"minecraft:gold_ingot\",count:1}",
        );
        assert_eq!(listed(game, lp, SPOT, NEAR), ["c", "d", "e", "f"]);
        for _ in 0..5 {
            game.tick_server(lp, false).unwrap();
        }
        assert_eq!(listed(game, lp, SPOT, NEAR), ["c", "d", "e"], "despawned");

        item(game, lp, "g", "emerald", "count:1");
        for tick in 0..20 {
            assert_eq!(
                listed(game, lp, SPOT, NEAR),
                ["c", "d", "e", "g"],
                "tick {tick}"
            );
            game.tick_server(lp, false).unwrap();
        }
    });
}

#[test]
#[ignore = "daily"]
fn every_entity_kind_on_one_spot_is_listed_in_the_order_it_was_added() {
    with_level(|game, lp| {
        const AT: &str = "8.5 68 8.5";
        // Unlike the order the storage families are walked in.
        let kinds = [
            ("armor_stand", ""),
            ("tnt", ",fuse:20000s"),
            ("item", ",Item:{id:\"minecraft:stone\",count:1}"),
            ("arrow", ""),
            ("pig", ",NoAI:1b"),
            ("experience_orb", ""),
            ("minecart", ""),
            ("marker", ""),
            ("oak_boat", ""),
            ("item_display", ""),
            (
                "falling_block",
                ",Time:1,BlockState:{Name:\"minecraft:sand\"}",
            ),
            ("interaction", ""),
            ("snowball", ""),
            ("trident", ""),
            ("end_crystal", ""),
            ("area_effect_cloud", ",Duration:100000"),
            ("zombie", ",NoAI:1b"),
        ];
        for (kind, more) in kinds {
            summon(game, lp, kind, kind, AT, &format!(",NoGravity:1b{more}"));
        }
        let mut expected: Vec<&str> = kinds.iter().map(|(kind, _)| *kind).collect();
        for tick in 0..20 {
            for selector in ["@e[distance=..6]", "@e"] {
                assert_eq!(
                    listed(game, lp, AT, selector),
                    expected,
                    "{selector} at tick {tick}"
                );
            }
            game.tick_server(lp, false).unwrap();
        }

        // A new entity goes last, whichever storage slot it takes.
        for kind in ["armor_stand", "minecart", "arrow"] {
            run(game, lp, &format!("kill @e[tag={kind}]"));
            expected.retain(|&tag| tag != kind);
        }
        for (tag, kind) in [("late_arrow", "arrow"), ("late_stand", "armor_stand")] {
            summon(game, lp, tag, kind, AT, ",NoGravity:1b");
            expected.push(tag);
        }
        for selector in ["@e[distance=..6]", "@e"] {
            // A killed mob-like entity can linger through its death; only the living are listed.
            assert_eq!(listed(game, lp, AT, selector), expected, "{selector}");
        }
    });
}

#[test]
#[ignore = "daily"]
fn a_search_box_lists_by_section_and_no_box_by_addition_with_ties_keeping_that_order() {
    with_level(|game, lp| {
        const ORIGIN: &str = "0.0 66.0 0.0";
        // `a`, `b` and `c` are equally far from the origin, `e` is nearer and `d` farther.
        for (tag, at) in [
            ("a", "1.5 66 1.5"),
            ("b", "1.5 66 -1.5"),
            ("c", "-1.5 66 1.5"),
            ("d", "1.5 62 1.5"),
            ("e", "1.25 66 1.25"),
        ] {
            summon(game, lp, tag, "marker", at, "");
        }
        // Section x -1 first; in x 0, z 0 before z -1, and y 3 before y 4.
        let sections = ["c", "d", "a", "e", "b"];
        let added = ["a", "b", "c", "d", "e"];
        for (selector, expected) in [
            ("@e[distance=..10]", &sections[..]),
            ("@e[x=-8,y=60,z=-8,dx=16,dy=16,dz=16]", &sections[..]),
            ("@e", &added[..]),
            // Limited to the level, with no search box.
            ("@e[x=0]", &added[..]),
            ("@e[distance=0..]", &added[..]),
            ("@e[distance=..10,limit=2]", &["c", "d"]),
            ("@e[limit=2]", &["a", "b"]),
            ("@e[distance=..10,sort=arbitrary,limit=3]", &["c", "d", "a"]),
            ("@e[distance=..10,sort=nearest]", &["e", "c", "a", "b", "d"]),
            ("@e[sort=nearest]", &["e", "a", "b", "c", "d"]),
            (
                "@e[distance=..10,sort=furthest]",
                &["d", "c", "a", "b", "e"],
            ),
            ("@e[sort=furthest]", &["d", "a", "b", "c", "e"]),
            ("@n[distance=..10,tag=!e]", &["c"]),
            ("@n[tag=!e]", &["a"]),
        ] {
            assert_eq!(listed(game, lp, ORIGIN, selector), expected, "{selector}");
        }

        const NEAR: &str = "@e[distance=..20]";
        run(game, lp, "tp @e[tag=a] 1.75 66 1.75");
        assert_eq!(listed(game, lp, ORIGIN, NEAR), sections, "the same section");
        run(game, lp, "tp @e[tag=a] 1.5 82 1.5");
        assert_eq!(listed(game, lp, ORIGIN, NEAR), ["c", "d", "e", "a", "b"]);
        run(game, lp, "tp @e[tag=a] 1.5 66 1.5");
        assert_eq!(
            listed(game, lp, ORIGIN, NEAR),
            ["c", "d", "e", "a", "b"],
            "it joined the section anew, after `e`"
        );
        assert_eq!(listed(game, lp, ORIGIN, "@e"), added);
    });
}

#[test]
#[ignore = "daily"]
fn a_selector_of_players_never_reads_the_other_entities() {
    with_level(|game, lp| {
        summon(game, lp, "a", "marker", SPOT, "");
        // `scores=` tracks every entity it reads.
        let mut tracked = |selector: &str| {
            let command = format!("execute if entity {selector}");
            game.as_console(lp, |g, lp| g.run_command(lp, &command));
            lp.common.lv.persist.scored_entities.len()
        };
        for selector in [
            "@a[scores={none=1}]",
            "@p[scores={none=1}]",
            "@r[scores={none=1}]",
            "@e[type=player,scores={none=1}]",
            "@e[level=0..,scores={none=1}]",
        ] {
            assert_eq!(tracked(selector), 0, "{selector}");
        }
        assert_eq!(tracked("@e[scores={none=1}]"), 1);
    });
}
