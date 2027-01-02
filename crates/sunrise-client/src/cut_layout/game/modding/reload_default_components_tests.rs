//! `reload_default_components` over a real world with data packs, `/reload` and a joined client.
#![cfg(all(test, feature = "client"))]

use super::data_map_daily_proofs_tests::{PLAYER, item, pump_until, with_joined_pair, write};
use mod_api::{
    DataLoadContext, DefaultComponentError, FileToIdConverter, Hooks, Host, Identifier,
    ItemIdLookup as _, ModEntry, ReloadDefaultComponentsEvent, ServerReloadContext, Tag,
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use sunrise_client_gameplay::game::{ClientGame, ClientTurn};
use sunrise_gameplay::game::{ServerGame, server_side::ServerTurn};
use sunrise_gameplay_common::game::SideGame as _;
use sunrise_items::items::ItemStack;
use sunrise_level::{block_entities::Pos, containers::BlockEntity};

const RULES: &str = "data/proof/stack_rules/rules.json";
const HOPPER: Pos = (4, 100, 4);

fn id(text: &str) -> Identifier {
    Identifier::parse(text).unwrap()
}

fn rules(event: &ReloadDefaultComponentsEvent<'_>) -> ServerReloadContext {
    event
        .defaults
        .files(&FileToIdConverter::json("stack_rules").unwrap())
}

/// Sets `minecraft:max_stack_size` for each item id or `#tag` a `stack_rules` file names.
struct Rules;

#[mod_api::__subscriptions]
impl Hooks for Rules {
    fn reload_default_components(
        &self,
        context: &dyn DataLoadContext,
        event: &mut ReloadDefaultComponentsEvent<'_>,
    ) {
        let size = id("minecraft:max_stack_size");
        let files = rules(event);
        for file in files.list() {
            let rules: serde_json::Map<String, Value> =
                serde_json::from_slice(files.read(file).unwrap()).unwrap();
            for (target, value) in rules {
                let items = match target.strip_prefix('#') {
                    Some(tag) => event.defaults.items_in_tag(&id(tag)).unwrap().to_vec(),
                    None => vec![context.item_key_of(&id(&target)).unwrap()],
                };
                for item in items {
                    event.defaults.set(item, &size, value.clone()).unwrap();
                }
            }
        }
    }
}

/// Records what the surface answers and what it refuses.
struct Checks(Arc<Mutex<Vec<&'static str>>>);

#[mod_api::__subscriptions]
impl Hooks for Checks {
    fn reload_default_components(
        &self,
        context: &dyn DataLoadContext,
        event: &mut ReloadDefaultComponentsEvent<'_>,
    ) {
        // The game fixture loads its own world, without the packs, first.
        if rules(event).list().next().is_none() {
            return;
        }
        let defaults = &mut *event.defaults;
        let size = id("minecraft:max_stack_size");
        let key = |name| context.item_key_of(&id(name)).unwrap();
        let (iron, log, stone) = (
            key("minecraft:iron_ingot"),
            key("minecraft:oak_log"),
            key("minecraft:stone"),
        );

        assert_eq!(defaults.is_in_tag(log, &id("minecraft:logs")), Some(true));
        assert_eq!(defaults.is_in_tag(iron, &id("minecraft:logs")), Some(false));
        assert_eq!(defaults.is_in_tag(iron, &id("proof:absent")), None);
        assert_eq!(defaults.items_in_tag(&id("proof:absent")), None);
        assert_eq!(defaults.component(log, &size), Some(&json!(32)));
        assert_eq!(defaults.component(stone, &size), Some(&json!(64)));

        assert!(matches!(
            defaults.set(stone, &size, json!(0)),
            Err(DefaultComponentError::InvalidValue { .. })
        ));
        assert!(matches!(
            defaults.set(stone, &id("proof:absent"), json!(1)),
            Err(DefaultComponentError::UnknownComponent { .. })
        ));
        assert_eq!(defaults.component(stone, &size), Some(&json!(64)));
        self.0.lock().unwrap().push("checked");
    }
}

/// Edits a default and then fails.
struct Fails;

#[mod_api::__subscriptions]
impl Hooks for Fails {
    fn reload_default_components(
        &self,
        context: &dyn DataLoadContext,
        event: &mut ReloadDefaultComponentsEvent<'_>,
    ) {
        if rules(event).list().next().is_none() {
            return;
        }
        let stone = context.item_key_of(&id("minecraft:stone")).unwrap();
        event
            .defaults
            .set(stone, &id("minecraft:max_stack_size"), json!(7))
            .unwrap();
        panic!("this listener's edits are dropped");
    }
}

fn pack(root: &Path, name: &str) {
    write(
        &root.join("datapacks").join(name).join("pack.mcmeta"),
        r#"{"pack":{"description":"stack rules","min_format":94,"max_format":94}}"#,
    );
}

/// The pack `high` wins over `low`, which also names iron ingots.
fn write_packs(root: &Path) {
    pack(root, "low");
    pack(root, "high");
    write(
        &root.join("datapacks.json"),
        r#"{"enabled":["vanilla","file/low","file/high"],"disabled":[]}"#,
    );
    write(
        &root.join("datapacks/low").join(RULES),
        r#"{"minecraft:iron_ingot":16}"#,
    );
    write(
        &root.join("datapacks/high").join(RULES),
        r##"{"minecraft:iron_ingot":75,"#minecraft:logs":32}"##,
    );
}

fn with_rules(
    test_path: &str,
    more: impl FnOnce() -> Vec<ModEntry>,
    test: impl FnOnce(&Path, &mut ServerGame<'_>, &mut ServerTurn, &mut ClientGame<'_>, &mut ClientTurn),
) {
    sunrise_gameplay_common::game::in_own_process(test_path, || {
        let _data_maps = sunrise_sim::data_map_net::isolate_server_publication();
        let _datapacks = sunrise_sim::datapack_net::isolate_server_publication();
        let scratch = tempfile::tempdir().unwrap();
        write_packs(scratch.path());
        let mut mods = vec![ModEntry::new("rules", Box::new(Rules))];
        mods.extend(more());
        with_joined_pair(scratch.path(), mods.into(), |server, slp, client, clp| {
            test(scratch.path(), server, slp, client, clp);
        });
    });
}

fn limit(host: &dyn Host, name: &str) -> u32 {
    let key = item(host, name);
    let size = host.max_stack_size(key).unwrap();
    assert_eq!(
        host.item_default_component(key, "minecraft:max_stack_size"),
        Some(Tag::Int(size.try_into().unwrap())),
        "{name}"
    );
    size
}

fn counts<'a>(slots: impl IntoIterator<Item = &'a Option<ItemStack>>, name: &str) -> Vec<u32> {
    slots
        .into_iter()
        .flatten()
        .filter(|stack| &*stack.item == name)
        .map(|stack| stack.count)
        .collect()
}

fn inventory(server: &ServerGame<'_>, name: &str) -> Vec<u32> {
    let guest = server.server.lan.as_ref().unwrap().hub.guests[0].player;
    let common = &server.server.players.get(guest).unwrap().common;
    counts(&common.inventory, name)
}

fn hopper(lp: &ServerTurn, name: &str) -> Vec<u32> {
    match lp.common.lv.world.block_entities.get(&HOPPER) {
        Some(BlockEntity::Chest(slots)) => counts(slots, name),
        other => panic!("no hopper: {other:?}"),
    }
}

#[test]
#[ignore = "daily"]
fn data_pack_overrides_limit_stacks_and_reload_recomputes_them() {
    let checks = Arc::new(Mutex::new(Vec::new()));
    let heard = Arc::clone(&checks);
    with_rules(
        "cut_layout::game::reload_default_components_tests::data_pack_overrides_limit_stacks_and_reload_recomputes_them",
        || {
            vec![
                ModEntry::new("checks", Box::new(Checks(heard))),
                ModEntry::new("fails", Box::new(Fails)),
            ]
        },
        |root, server, slp, _, _| {
            assert_eq!(*checks.lock().unwrap(), ["checked"]);
            let limits = |server: &ServerGame<'_>, slp: &ServerTurn| {
                let at = server.at_ref(slp);
                [
                    limit(&at, "minecraft:iron_ingot"),
                    limit(&at, "minecraft:oak_log"),
                    limit(&at, "minecraft:stone"),
                ]
            };
            assert_eq!(limits(server, slp), [75, 32, 64]);

            // Inventory: /give fills each slot up to the item's limit.
            assert!(server.run_command(slp, &format!("give {PLAYER} minecraft:iron_ingot 150")));
            assert!(server.run_command(slp, &format!("give {PLAYER} minecraft:oak_log 40")));
            assert_eq!(inventory(server, "minecraft:iron_ingot"), [75, 75]);
            assert_eq!(inventory(server, "minecraft:oak_log"), [32, 8]);

            // Commands: the count one container slot accepts.
            assert!(server.run_command(slp, "setblock 4 100 4 minecraft:hopper"));
            assert!(server.run_command(slp, "setblock 4 101 4 minecraft:chest"));
            let put =
                |server: &mut ServerGame<'_>, slp: &mut ServerTurn, slot: &str, stack: &str| {
                    server.run_command(
                        slp,
                        &format!("item replace block 4 {slot} with minecraft:{stack}"),
                    )
                };
            assert!(!put(server, slp, "100 4 container.0", "iron_ingot 76"));
            assert!(!put(server, slp, "100 4 container.0", "oak_log 33"));

            // Hopper: a full vanilla stack still takes one more.
            assert!(put(server, slp, "100 4 container.0", "iron_ingot 64"));
            assert!(put(server, slp, "101 4 container.0", "iron_ingot 1"));
            for _ in 0..20 {
                server.tick_block_entities(slp).unwrap();
            }
            assert_eq!(hopper(slp, "minecraft:iron_ingot"), [65]);

            // The higher pack's file goes, so the lower pack's answers.
            std::fs::remove_file(root.join("datapacks/high").join(RULES)).unwrap();
            assert!(server.run_command(slp, "reload"));
            assert_eq!(limits(server, slp), [16, 64, 64]);
            assert_eq!(inventory(server, "minecraft:iron_ingot"), [75, 75]);
            assert_eq!(hopper(slp, "minecraft:iron_ingot"), [65]);
            assert!(server.run_command(slp, &format!("give {PLAYER} minecraft:iron_ingot 20")));
            assert_eq!(inventory(server, "minecraft:iron_ingot"), [75, 75, 16, 4]);

            // No file: every item is back at its startup default, and no stack lost anything.
            std::fs::remove_file(root.join("datapacks/low").join(RULES)).unwrap();
            assert!(server.run_command(slp, "reload"));
            assert_eq!(limits(server, slp), [64, 64, 64]);
            assert!(Arc::ptr_eq(
                server.res.item_data(),
                server.res.startup().item_data()
            ));
            assert_eq!(inventory(server, "minecraft:iron_ingot"), [75, 75, 16, 4]);
            assert_eq!(inventory(server, "minecraft:oak_log"), [32, 8]);
            assert_eq!(hopper(slp, "minecraft:iron_ingot"), [65]);
            assert!(!put(server, slp, "101 4 container.1", "iron_ingot 65"));
            assert!(put(server, slp, "101 4 container.1", "oak_log 64"));
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_joined_client_follows_the_overrides_until_it_leaves() {
    with_rules(
        "cut_layout::game::reload_default_components_tests::a_joined_client_follows_the_overrides_until_it_leaves",
        Vec::new,
        |root, server, slp, client, clp| {
            let limits = |client: &ClientGame<'_>, clp: &ClientTurn| {
                let at = client.at_ref(clp);
                [
                    limit(&at, "minecraft:iron_ingot"),
                    limit(&at, "minecraft:oak_log"),
                ]
            };
            assert_eq!(limits(client, clp), [75, 32], "at join");

            let high = root.join("datapacks/high").join(RULES);
            write(&high, r#"{"minecraft:iron_ingot":99}"#);
            assert!(server.run_command(slp, "reload"));
            pump_until(server, slp, client, clp, |client, clp| {
                limits(client, clp) == [99, 64]
            });

            write(&high, "{}");
            assert!(server.run_command(slp, "reload"));
            pump_until(server, slp, client, clp, |client, clp| {
                limits(client, clp) == [64, 64]
            });

            write(&high, r#"{"minecraft:iron_ingot":75}"#);
            assert!(server.run_command(slp, "reload"));
            pump_until(server, slp, client, clp, |client, clp| {
                limits(client, clp) == [75, 64]
            });

            client
                .leave_server(clp, Some(sunrise_game_data::text::Text::literal("left")))
                .unwrap();
            assert_eq!(limits(client, clp), [64, 64], "after leaving");
            assert_eq!(limit(&server.at_ref(slp), "minecraft:iron_ingot"), 75);
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_world_without_a_listener_plays_on_the_startup_defaults() {
    sunrise_gameplay_common::game::in_own_process(
        "cut_layout::game::reload_default_components_tests::a_world_without_a_listener_plays_on_the_startup_defaults",
        || {
            let scratch = tempfile::tempdir().unwrap();
            write_packs(scratch.path());
            with_joined_pair(
                scratch.path(),
                Vec::<ModEntry>::new().into(),
                |server, slp, _, _| {
                    let startup = Arc::clone(&server.res);
                    assert!(server.run_command(slp, "reload"));
                    assert!(Arc::ptr_eq(&server.res, &startup));
                    assert_eq!(limit(&server.at_ref(slp), "minecraft:iron_ingot"), 64);
                },
            );
        },
    );
}
