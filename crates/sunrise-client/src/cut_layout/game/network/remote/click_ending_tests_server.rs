use super::*;

/// EndCrystalItem.useOn ends the click either way: SUCCESS (the arm swings) on obsidian with
/// air and nothing above, FAIL (no swing) on grass or with the player in the space above. Each
/// sends one use_item_on and tries neither UseItem nor the off hand, whose shield stays down.
/// On cooldown its useOn doesn't run, and the click goes on to the item.
#[cfg(feature = "client")]
#[test]
#[ignore = "daily"]
fn an_end_crystal_click_on_a_block_ends_there() {
    crate::game::native_entity_refs::tests::with_client_game(|game| {
        use std::sync::Arc;
        use sunrise_core::geometry::Vec3;
        use sunrise_gameplay_common::game::Hit;
        use sunrise_protocol::packets::play;
        use {
            sunrise_level::chunk::Chunk, sunrise_sim::first_person_sim::Hand,
            sunrise_sim::motion::PlayerMotion,
        };
        let (mut peer, _writer) = connect_menu_test(game);
        peer.set_read_timeout(Some(std::time::Duration::from_millis(50)))
            .unwrap();
        game.set_local_mode(sunrise_command::args::GameMode::Survival);
        game.player = Some(PlayerMotion::new(game.motion, Vec3::new(0.5, 64.0, 0.5)));
        game.world
            .chunks
            .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
        let registry = &game.pack.assets.registry;
        let obsidian = registry.default_state("minecraft:obsidian").unwrap();
        let grass = registry.default_state("minecraft:grass_block").unwrap();
        // Under the player (its own box fills the space above), clear, and grass.
        game.world.set(0, 63, 0, obsidian).unwrap();
        game.world.set(0, 63, 2, obsidian).unwrap();
        game.world.set(0, 63, 4, grass).unwrap();
        let crystal = ItemStack::new("minecraft:end_crystal", 4);
        game.inventory[0] = Some(crystal.clone());
        game.offhand = Some(ItemStack::new("minecraft:shield", 1));
        game.selected = 0;
        while peer.recv().is_ok() {}
        let aim = |game: &mut sunrise_client_gameplay::game::ClientGame<'_>, z: i32| {
            game.set_test_forced_hit(Some(Hit {
                pos: [0, 63, z],
                face: [0, 1, 0],
                point: [0.5, 64.0, f64::from(z) + 0.5],
                inside: false,
            }));
        };
        // The whole click (Minecraft.startUseItem): it ends at the block, so neither the main
        // hand's air use nor the offhand's shield is tried, and nothing is held in use.
        let mut click = |game: &mut sunrise_client_gameplay::game::ClientGame<'_>, z: i32| {
            aim(game, z);
            let swings = game.swings_started;
            game.remote_use(mod_api::InteractionAttempt::Press);
            let mut sent = Vec::new();
            while let Ok((id, bytes)) = peer.recv() {
                match play::Serverbound::decode(id, &bytes) {
                    Ok(play::Serverbound::UseItemOn(_)) => sent.push("use_item_on"),
                    Ok(play::Serverbound::UseItem(_)) => sent.push("use_item"),
                    _ => {}
                }
            }
            assert!(game.using.is_none(), "z={z}");
            (game.swings_started != swings, sent)
        };
        assert_eq!(click(game, 2), (true, vec!["use_item_on"]));
        assert_eq!(click(game, 4), (false, vec!["use_item_on"]));
        assert_eq!(click(game, 0), (false, vec!["use_item_on"]));
        // On cooldown the block use itself passes.
        game.cooldowns
            .add(sunrise_items::cooldowns::group(&crystal, None), 20);
        aim(game, 2);
        assert!(!game.remote_use_block(Hand::Main, mod_api::InteractionAttempt::Press, None));
    });
}

/// The block turn of a click (`Minecraft.startUseItem`) with an Eye of Ender, a compass or a
/// minecart. EnderEyeItem.useOn is SUCCESS into a frame without an eye: the arm swings and the
/// click ends with one use_item_on. On a frame with an eye it passes to Item.use, which PASSes
/// too while the eye's own ray (no fluids) meets a frame, so the off hand's torch gets its turn;
/// with only the cached crosshair on the frame and the live ray elsewhere, the eye's use starts.
/// CompassItem.useOn on a lodestone is SUCCESS. MinecartItem.useOn ends the click either way:
/// SUCCESS (swing) on a rail, FAIL (no swing) on any other block and, with the
/// minecart_improvements experiment, onto a rail another cart already fills.
#[cfg(feature = "client")]
#[test]
#[ignore = "daily"]
fn an_ender_eye_a_compass_and_a_minecart_end_the_click_where_vanilla_does() {
    crate::game::native_entity_refs::tests::with_client_game(|game| {
        use std::sync::Arc;
        use sunrise_core::geometry::Vec3;
        use sunrise_gameplay_common::game::Hit;
        use sunrise_protocol::packets::play;
        use {sunrise_level::chunk::Chunk, sunrise_sim::motion::PlayerMotion};
        let (mut peer, _writer) = connect_menu_test(game);
        peer.set_read_timeout(Some(std::time::Duration::from_millis(50)))
            .unwrap();
        game.set_local_mode(sunrise_command::args::GameMode::Survival);
        game.player = Some(PlayerMotion::new(game.motion, Vec3::new(0.5, 64.0, 0.5)));
        game.world
            .chunks
            .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
        let registry = &game.pack.assets.registry;
        let frame = |eye: &str| {
            registry
                .resolve(&sunrise_world::chunk::BlockState {
                    name: "minecraft:end_portal_frame".into(),
                    properties: [
                        ("eye".into(), eye.into()),
                        ("facing".into(), "north".into()),
                    ]
                    .into_iter()
                    .collect(),
                })
                .unwrap()
        };
        let (empty, filled) = (frame("false"), frame("true"));
        let rail = registry.default_state("minecraft:rail").unwrap();
        let stone = registry.default_state("minecraft:stone").unwrap();
        let lodestone = registry.default_state("minecraft:lodestone").unwrap();
        // Underfoot, where a look straight down meets it; then a row along +z.
        game.world.set(0, 63, 0, filled).unwrap();
        game.world.set(0, 63, 2, empty).unwrap();
        game.world.set(0, 63, 4, filled).unwrap();
        game.world.set(0, 64, 6, rail).unwrap();
        game.world.set(0, 63, 8, stone).unwrap();
        game.world.set(0, 63, 10, lodestone).unwrap();
        game.world.set(2, 64, 6, rail).unwrap();
        game.world.set(4, 64, 6, rail).unwrap();
        game.world.set(6, 64, 6, rail).unwrap();
        game.offhand = Some(ItemStack::new("minecraft:torch", 8));
        game.selected = 0;
        while peer.recv().is_ok() {}
        let mut click = |game: &mut sunrise_client_gameplay::game::ClientGame<'_>,
                         item: &str,
                         pos: [i32; 3]| {
            game.inventory[0] = Some(ItemStack::new(item, 4));
            game.set_test_forced_hit(Some(Hit {
                pos,
                face: [0, 1, 0],
                point: [
                    f64::from(pos[0]) + 0.5,
                    f64::from(pos[1]) + 1.0,
                    f64::from(pos[2]) + 0.5,
                ],
                inside: false,
            }));
            let swings = game.swings_started;
            game.remote_use(mod_api::InteractionAttempt::Press);
            let mut sent = Vec::new();
            while let Ok((id, bytes)) = peer.recv() {
                match play::Serverbound::decode(id, &bytes) {
                    Ok(play::Serverbound::UseItemOn(p)) => sent.push(if p.hand == 0 {
                        "use_item_on"
                    } else {
                        "off_hand_use_item_on"
                    }),
                    Ok(play::Serverbound::UseItem(_)) => sent.push("use_item"),
                    _ => {}
                }
            }
            (game.swings_started != swings, sent)
        };
        // Looking along +z, level: the eye's own ray meets nothing.
        (game.yaw, game.pitch) = (0.0, 0.0);
        assert_eq!(
            click(game, "minecraft:ender_eye", [0, 63, 2]),
            (true, vec!["use_item_on"]),
            "into an empty frame"
        );
        assert_eq!(
            click(game, "minecraft:compass", [0, 63, 10]),
            (true, vec!["use_item_on"]),
            "on a lodestone"
        );
        assert_eq!(
            click(game, "minecraft:minecart", [0, 64, 6]),
            (true, vec!["use_item_on"]),
            "on a rail"
        );
        assert_eq!(
            game.inventory[0].as_ref().map(|s| s.count),
            Some(3),
            "MinecartItem.useOn shrinks the stack on this client too"
        );
        assert_eq!(
            click(game, "minecraft:minecart", [0, 63, 8]),
            (false, vec!["use_item_on"]),
            "off a rail"
        );
        // minecart_improvements: a cart already in the new cart's box makes useOn FAIL.
        game.client.remote.as_mut().unwrap().features =
            Arc::from(["minecraft:minecart_improvements".to_owned()]);
        game.entities
            .carts
            .push(sunrise_gameplay_common::game::minecarts::Minecart::new(
                900,
                sunrise_gameplay_common::game::minecarts::CartKind::Rideable,
                Vec3::new(2.5, 64.0625, 6.5),
            ));
        assert_eq!(
            click(game, "minecraft:minecart", [2, 64, 6]),
            (false, vec!["use_item_on"]),
            "onto another cart"
        );
        // AbstractMinecart.createMinecart snaps the new cart 0.1 up before the box is tested:
        // a cart under that box's floor is no obstacle, one in the snapped box's top is.
        for (y, x, swings) in [(63.38, 4, true), (64.78, 6, false)] {
            game.entities
                .carts
                .push(sunrise_gameplay_common::game::minecarts::Minecart::new(
                    901 + x as u32,
                    sunrise_gameplay_common::game::minecarts::CartKind::Rideable,
                    Vec3::new(f64::from(x) + 0.5, y, 6.5),
                ));
            assert_eq!(
                click(game, "minecraft:minecart", [x, 64, 6]),
                (swings, vec!["use_item_on"]),
                "a cart at y={y} against the snapped box"
            );
        }
        // Looking straight down at the filled frame underfoot: the eye's useOn and its use
        // both PASS, so the off hand's torch is tried.
        (game.yaw, game.pitch) = (0.0, 90.0);
        assert_eq!(
            click(game, "minecraft:ender_eye", [0, 63, 0]).1,
            ["use_item_on", "use_item", "off_hand_use_item_on"],
            "its own ray meets a frame"
        );
        // The cached crosshair on a filled frame, the live ray elsewhere: the use starts.
        (game.yaw, game.pitch) = (0.0, 0.0);
        let (_, sent) = click(game, "minecraft:ender_eye", [0, 63, 4]);
        assert_eq!(
            sent,
            ["use_item_on", "use_item"],
            "only the crosshair on a frame"
        );
        assert!(game.using.is_some(), "the eye's use starts");
    });
}

/// `Player.interactOn` on a mob: its own `mobInteract` answers first, and only when it passes
/// does the held stack's own `equippable` (`ItemStack.interactLivingEntity`,
/// `Equippable.equipOnTarget`) get its turn. A saddle on an adult pig with none is the equip's
/// answer; a stick a server's data makes a saddle equips too, and one whose component is removed
/// or allows only cows does not. A baby pig can't wear it, and a saddled pig's slot takes
/// nothing. A carrot made equippable is still the pig's food first: the mob's answer. A cookie
/// poisons any parrot: the mob's answer. Each click through `remote_use` ends at the mob with one
/// interact, and swings only for a SUCCESS: the equip and the poisoned parrot.
#[cfg(feature = "client")]
#[test]
#[ignore = "daily"]
fn a_mob_answers_first_and_then_the_stacks_own_equippable() {
    use sunrise_core::nbt::Tag;
    use sunrise_sim::{first_person_sim::Hand, mobs::Mob};
    mod_platform::testing::with_mods(Vec::new().into(), || {
        crate::game::native_entity_refs::tests::with_client_game(|game| {
            let (mut peer, _writer) = connect_menu_test(game);
            peer.set_read_timeout(Some(std::time::Duration::from_millis(50)))
                .unwrap();
            game.player = Some(sunrise_sim::motion::PlayerMotion::new(
                game.motion,
                sunrise_core::geometry::Vec3::new(4.5, 100.0, 4.5),
            ));
            // Looking down at the mob two blocks ahead (+z) of the player.
            (game.yaw, game.pitch) = (0.0, 30.0);
            game.offhand = None;
            game.selected = 0;
            let place = |game: &mut sunrise_client_gameplay::game::ClientGame<'_>, kind: &str| {
                let kind = game.res.mob_types().get(kind).unwrap().clone();
                game.entities.mobs.clear();
                game.entities.mobs.push(Mob::new(
                    7,
                    kind,
                    sunrise_core::geometry::Vec3::new(4.5, 100.0, 6.5),
                    0.0,
                ));
            };
            // The server's data for a stack's `equippable`: the saddle slot, equip_on_interact,
            // and `allowed` entities when given; None removes the component.
            let patched = |item: &str, component: Option<Option<&str>>| {
                let mut stack = ItemStack::new(item, 1);
                match component {
                    Some(allowed) => {
                        let mut fields = vec![
                            ("slot", Tag::String("saddle".into())),
                            ("equip_on_interact", Tag::Byte(1)),
                        ];
                        if let Some(allowed) = allowed {
                            fields.push(("allowed_entities", Tag::String(allowed.into())));
                        }
                        stack
                            .data_mut()
                            .set_other("minecraft:equippable", Some(Tag::compound(fields)));
                    }
                    None => stack.data_mut().set_other(
                        "!minecraft:equippable",
                        Some(Tag::Compound(Default::default())),
                    ),
                }
                stack
            };
            let answer = |game: &mut sunrise_client_gameplay::game::ClientGame<'_>,
                          stack: ItemStack| {
                game.common.inventory[game.common.selected] = Some(stack);
                format!("{:?}", game.remote_mob_takes(0, Hand::Main))
            };
            // The whole click: whether the arm swung, and what the server was sent.
            let mut click = |game: &mut sunrise_client_gameplay::game::ClientGame<'_>,
                             stack: ItemStack| {
                game.common.inventory[game.common.selected] = Some(stack);
                while peer.recv().is_ok() {}
                let swings = game.swings_started;
                game.remote_use(mod_api::InteractionAttempt::Press);
                let mut sent = Vec::new();
                while let Ok((id, bytes)) = peer.recv() {
                    match sunrise_protocol::packets::play::Serverbound::decode(id, &bytes) {
                        Ok(sunrise_protocol::packets::play::Serverbound::Interact(_)) => {
                            sent.push("interact")
                        }
                        Ok(sunrise_protocol::packets::play::Serverbound::UseItem(_)) => {
                            sent.push("use_item")
                        }
                        _ => {}
                    }
                }
                (game.swings_started != swings, sent)
            };
            let saddle = || ItemStack::new("minecraft:saddle", 1);
            place(game, "minecraft:pig");
            assert_eq!(
                answer(game, saddle()),
                "Some(Equip)",
                "a saddle on an adult pig"
            );
            assert_eq!(
                click(game, saddle()),
                (true, vec!["interact"]),
                "the equip swings and ends the click"
            );
            assert_eq!(
                answer(game, patched("minecraft:stick", Some(None))),
                "Some(Equip)",
                "a stick the server made a saddle"
            );
            assert_eq!(
                answer(game, patched("minecraft:saddle", None)),
                "None",
                "a saddle without its equippable"
            );
            assert_eq!(
                answer(
                    game,
                    patched("minecraft:saddle", Some(Some("minecraft:cow")))
                ),
                "None",
                "one only cows may wear"
            );
            game.entities.mobs[0].extra.age = -24000;
            assert_eq!(answer(game, saddle()), "None", "a baby pig can't wear it");
            place(game, "minecraft:pig");
            game.entities.mobs[0].extra.set_saddled(true);
            assert_eq!(
                answer(game, saddle()),
                "Some(Mob)",
                "a saddled pig nobody rides is ridden"
            );
            // A rider makes it a vehicle, so the click reaches the occupied slot.
            let kind = game.res.mob_types().get("minecraft:pig").unwrap().clone();
            let mut rider = Mob::new(
                8,
                kind,
                sunrise_core::geometry::Vec3::new(4.5, 100.0, 6.5),
                0.0,
            );
            rider.extra.mount = Some(7);
            game.entities.mobs.push(rider);
            assert_eq!(
                answer(game, saddle()),
                "None",
                "the occupied slot takes nothing"
            );
            place(game, "minecraft:pig");
            assert_eq!(
                answer(game, patched("minecraft:carrot", Some(None))),
                "Some(Mob)",
                "the pig's food comes first"
            );
            assert_eq!(
                click(game, patched("minecraft:carrot", Some(None))),
                (false, vec!["interact"]),
                "Animal.mobInteract's food is CONSUME: no swing"
            );
            place(game, "minecraft:parrot");
            assert_eq!(
                answer(game, ItemStack::new("minecraft:cookie", 1)),
                "Some(Mob)",
                "a cookie poisons any parrot"
            );
            assert_eq!(
                click(game, ItemStack::new("minecraft:cookie", 1)),
                (true, vec!["interact"]),
                "the poisoned parrot swings"
            );
        })
    });
}
/// #14773: Flint and steel and fire charge useOn on a client level ends the
/// click (returning true), so when held with an unusable off-hand item, the
/// click does not fall through to UseItem or try the off hand.
#[cfg(feature = "client")]
#[test]
#[ignore = "daily"]
fn flint_and_steel_use_on_ends_the_click() {
    use sunrise_core::geometry::Vec3;
    use sunrise_gameplay_common::game::Hit;
    use {
        crate::game::load_resources, crate::settings::Settings, sunrise_client_lib::audio::Audio,
        sunrise_gameplay_common::game::Options, sunrise_gameplay_common::game::Progress,
        sunrise_gameplay_common::game::execution_role::ExecutionRole,
    };
    use {sunrise_sim::first_person_sim::Hand, sunrise_sim::motion::PlayerMotion};

    let root = std::path::PathBuf::from(
        std::env::var_os("SUNRISE_TEST_RESOURCES")
            .expect("set SUNRISE_TEST_RESOURCES to prepared resources"),
    );
    let settings = Settings::default();
    let loaded = load_resources(
        sunrise_assets::resource_source::ResourceRoot::directory(root.clone()),
        Vec::new(),
        None,
        &root,
        &settings,
        std::time::Instant::now(),
        false,
        sunrise_gameplay_common::game::execution_role::ExecutionRole::Client,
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
    game.connect_local(client, "FlintTest").unwrap();
    game.client.remote.as_mut().unwrap().entity_id = 7;
    game.player = Some(PlayerMotion::new(game.motion, Vec3::new(0.5, 64.0, 0.5)));
    game.inventory[0] = Some(ItemStack::new("minecraft:flint_and_steel", 1));
    game.offhand = Some(ItemStack::new("minecraft:stick", 1));
    game.selected = 0;
    game.set_test_forced_hit(Some(Hit {
        pos: [0, 63, 0],
        face: [0, 1, 0],
        point: [0.5, 64.0, 0.5],
        inside: false,
    }));

    let done = game.remote_use_block(Hand::Main, mod_api::InteractionAttempt::Press, None);
    assert!(done, "flint and steel useOn must end the click");
}

use sunrise_gameplay_common::game::pick_ray::PickRayGameExt1 as _;
