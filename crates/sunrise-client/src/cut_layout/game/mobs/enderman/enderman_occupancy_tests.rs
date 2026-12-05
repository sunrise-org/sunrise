//! `EndermanLeaveBlockGoal.canPlaceBlock`'s `level.getEntities(this.enderman,
//! cube)`: every entity but the enderman blocks the cube, not just mobs.
use crate::game::load_resources;
use crate::settings::Settings;
use std::sync::Arc;
use sunrise_core::geometry::Vec3;
use sunrise_gameplay_common::game::{Options, execution_role, resource_load::Progress};
use sunrise_level::chunk::Chunk;
use sunrise_sim::{mobs::Mob, motion::PlayerMotion};

#[test]
#[ignore = "daily"]
fn a_carried_block_is_not_placed_into_an_entity() {
    let root = std::path::PathBuf::from(std::env::var_os("SUNRISE_TEST_RESOURCES").unwrap());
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
    options.execution_role = execution_role::ExecutionRole::IntegratedServer;
    let mut game = sunrise_gameplay::game::ServerGame::new(
        &loaded.resources,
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
        lp.common
            .lv
            .world
            .chunks
            .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
        assert!(game.run_command(lp, "fill 0 99 0 15 99 15 stone"));
        let registry = game.pack.assets.registry;
        let (air, stone) = (
            registry.default_state("minecraft:air").unwrap(),
            registry.default_state("minecraft:stone").unwrap(),
        );
        let kind = game
            .res
            .mob_types()
            .get("minecraft:enderman")
            .unwrap()
            .clone();
        let summons: [(&str, Option<&str>); 4] = [
            ("nothing", None),
            (
                "a dropped item",
                Some("summon minecraft:item 5.5 100 5.5 {Item:{id:\"minecraft:stick\",count:1}}"),
            ),
            (
                "an armor stand",
                Some("summon minecraft:armor_stand 5.5 100 5.5"),
            ),
            ("the player", None),
        ];
        for (what, summon) in summons {
            lp.common.lv.entities.dropped.clear();
            lp.common.lv.entities.armor_stands.clear();
            if what == "the player" {
                lp.common
                    .pl
                    .player
                    .set_live(PlayerMotion::new(game.motion, Vec3::new(5.5, 100.0, 5.5)));
            } else {
                lp.common.pl.player.clear();
            }
            if let Some(command) = summon {
                assert!(game.run_command(lp, command), "{what}");
            }
            lp.common.lv.world.set(5, 100, 5, air).unwrap();
            let mut mob = Mob::new(900, kind.clone(), Vec3::new(9.5, 100.0, 9.5), 0.0);
            mob.extra.carried = Some(stone);
            lp.common.lv.entities.mobs.clear();
            lp.common.lv.entities.mobs.push(mob);
            game.enderman_place_block(lp, 900, [5, 100, 5], stone, &[])
                .unwrap();
            let placed = lp.common.lv.world.block(5, 100, 5) == stone;
            assert_eq!(placed, what == "nothing", "{what}");
            assert_eq!(
                lp.common.lv.entities.mobs[0].extra.carried.is_none(),
                placed,
                "{what}"
            );
        }
    })
}

use sunrise_gameplay_common::game::chat_common::ChatCommonGameExt1 as _;
