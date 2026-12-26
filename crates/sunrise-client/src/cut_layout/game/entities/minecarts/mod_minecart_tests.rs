//! A content mod's own hopper minecart: each engine path that knows a cart by its type, and the
//! item rules its entity part answers. The expected answers are `MinecartHopper`'s, with the
//! getters a Java subclass overrides, and `HopperBlockEntity`'s item moves.
use mod_api::{
    ENTITY_AUTOMATION, ENTITY_ITEMS, EntityCanPlaceItemEvent, EntityCanTakeItemEvent, EntityPart,
    EntityRef, Host, HostTransaction as _, ItemResource, ModEntry, Mods, Registrar,
    RegistrationContext,
};
use std::{
    collections::HashSet,
    ops::ControlFlow,
    sync::{Arc, Mutex},
};
use sunrise_core::{
    geometry::{Direction, Vec3},
    nbt::Tag,
};
use sunrise_gameplay::game::server_side::{ServerAt, ServerTurn, minecarts_server::CartHit};
use sunrise_gameplay::game::{ServerGame, persist::EntitySnapshot};
use sunrise_gameplay_common::game::{
    Dim, Hit, commands_common::Target, minecarts::display_offset,
    pick_entity_common::PickEntityCommonGameExt1 as _, tables::WorldTablesExt as _,
};
use sunrise_items::items::ItemStack;
use sunrise_level::containers::BlockEntity;
use sunrise_sim::store::key::EntityKey;

/// Three carts: `sorter` overrides everything a subclass can, `relay` only its drop, and
/// `loose` leaves its item to the mod's code.
const FILES: [(&str, &str); 6] = [
    ("item/sorter_cart.json", r#"{"template":"minecraft:stick"}"#),
    ("item/relay_cart.json", r#"{"template":"minecraft:stick"}"#),
    ("item/loose_cart.json", r#"{"template":"minecraft:stick"}"#),
    (
        "entity_type/sorter.json",
        r#"{"template":"minecraft:hopper_minecart","item":"ruby:sorter_cart",
            "pick_item":"ruby:sorter_cart","placement":"bare","dispensable":true,
            "display_block":"minecraft:gold_block","display_block_fixed":true,
            "display_offset":9,"title":"container.ruby.sorter"}"#,
    ),
    (
        "entity_type/relay.json",
        r#"{"template":"minecraft:hopper_minecart","item":"ruby:relay_cart"}"#,
    ),
    (
        "entity_type/loose.json",
        r#"{"template":"minecraft:hopper_minecart","item":"ruby:loose_cart","placement":"none"}"#,
    ),
];

fn with_carts(test: &str, body: impl FnOnce(&mut ServerGame<'_>, &mut ServerTurn)) {
    in_own_process(test, || {
        crate::game::creatures::mod_arrow_tests::with_ruby_game(&FILES, |game| {
            game.with_turn(body);
        });
    });
}

fn in_own_process(test: &str, body: impl FnOnce()) {
    sunrise_gameplay_common::game::in_own_process(
        &format!("cut_layout::game::minecarts::mod_minecart_tests::{test}"),
        body,
    );
}

/// Every cart in the level, by wire id, oldest first.
fn carts(lp: &ServerTurn) -> Vec<(u32, EntityKey)> {
    let mut found: Vec<_> = lp
        .common
        .lv
        .bodies
        .carts
        .iter()
        .map(|(key, _)| (lp.common.lv.store.base(key).unwrap().id.get(), key))
        .collect();
    found.sort_unstable_by_key(|&(id, _)| id);
    found
}

/// The one cart in the level: its wire id, key and entity type.
fn only_cart(lp: &ServerTurn) -> (u32, EntityKey, &'static str) {
    let [(id, key)] = carts(lp)[..] else {
        panic!("expected one cart");
    };
    let cart = lp.common.lv.bodies.carts.get(key).unwrap();
    let kind = lp.common.lv.store.base(key).unwrap().kind;
    assert_eq!(
        Some(kind),
        mod_api::__private::resolved_entity_type_key(cart.id()),
        "the store and the body name one type"
    );
    (id, key, cart.id())
}

/// Takes every cart and item entity out of the level, with what a killed cart spills.
fn clear(game: &mut ServerGame<'_>, lp: &mut ServerTurn) {
    game.run_command(lp, "kill @e[type=!player]");
    assert!(carts(lp).is_empty());
    game.run_command(lp, "kill @e[type=item]");
    assert!(ground(lp).is_empty());
}

fn custom_name(game: &mut ServerGame<'_>, lp: &mut ServerTurn, id: u32) -> Option<Tag> {
    let tag = game.entity_nbt_in_level(lp, Target::Cart(id)).unwrap();
    tag.get("CustomName").cloned()
}

fn named(item: &str) -> ItemStack {
    let mut stack = ItemStack::new(item, 2);
    stack.data_mut().custom_name = Some(Tag::String("Bob".into()));
    stack
}

/// What lies on the ground: each item entity's stack.
fn ground(lp: &ServerTurn) -> Vec<ItemStack> {
    let items = lp.common.lv.bodies.items.iter();
    items.map(|(_, item)| item.stack.clone()).collect()
}

#[test]
#[ignore = "daily"]
fn an_item_places_its_cart_as_the_type_says() {
    with_carts("an_item_places_its_cart_as_the_type_says", |game, lp| {
        assert!(game.run_command(lp, "setblock 5 200 5 rail"));
        lp.common.pl.creative = false;
        let mut use_on_rail = |item: &str| {
            let hit = Hit {
                pos: [5, 200, 5],
                inside: false,
                face: [0, 1, 0],
                point: [5.5, 200.1, 5.5],
            };
            game.server.forced_hit = Some(hit);
            *game.held_mut(&mut lp.common) = Some(named(item));
            game.use_hand(lp, Some(&hit)).unwrap();
            let left = game
                .held_mut(&mut lp.common)
                .take()
                .map_or(0, |held| held.count);
            let placed = (!carts(lp).is_empty()).then(|| {
                let (id, key, kind) = only_cart(lp);
                let at = lp.common.lv.store.base(key).unwrap().position();
                assert_eq!(at, Vec3::new(5.5, 200.0625, 5.5), "{item}");
                (kind, custom_name(game, lp, id).is_some())
            });
            clear(game, lp);
            (placed, left)
        };
        // Vanilla's own item, unchanged: `createDefaultStackConfig` names the cart.
        let vanilla = Some(("minecraft:hopper_minecart", true));
        assert_eq!(use_on_rail("minecraft:hopper_minecart"), (vanilla, 1));
        assert_eq!(
            use_on_rail("ruby:relay_cart"),
            (Some(("ruby:relay", true)), 1)
        );
        assert_eq!(
            use_on_rail("ruby:sorter_cart"),
            (Some(("ruby:sorter", false)), 1)
        );
        assert_eq!(use_on_rail("ruby:loose_cart"), (None, 2));
    });
}

#[test]
#[ignore = "daily"]
fn a_dispenser_places_only_a_dispensable_cart() {
    with_carts("a_dispenser_places_only_a_dispensable_cart", |game, lp| {
        assert!(game.run_command(lp, "setblock 6 200 5 rail"));
        let mut dispense = |item: &str| {
            let left = game
                .dispense_item(lp, (5, 200, 5), Direction::East, ItemStack::new(item, 1))
                .unwrap();
            assert!(matches!(left, ControlFlow::Continue(None)), "{item}");
            let cart = (!carts(lp).is_empty()).then(|| only_cart(lp).2);
            let thrown: Vec<_> = ground(lp).iter().map(|s| s.item.to_string()).collect();
            clear(game, lp);
            (cart, thrown)
        };
        // `DispenseItemBehavior.bootStrap` gives vanilla's own items the cart behavior...
        assert_eq!(
            dispense("minecraft:hopper_minecart"),
            (Some("minecraft:hopper_minecart"), vec![])
        );
        assert_eq!(dispense("ruby:sorter_cart"), (Some("ruby:sorter"), vec![]));
        // ...and a mod's `MinecartItem` none.
        assert_eq!(
            dispense("ruby:relay_cart"),
            (None, vec!["ruby:relay_cart".to_owned()])
        );
    });
}

#[test]
#[ignore = "daily"]
fn a_broken_or_picked_cart_answers_its_own_items() {
    with_carts(
        "a_broken_or_picked_cart_answers_its_own_items",
        |game, lp| {
            let mut answers = |kind: &str, drops: bool| {
                game.run_command(lp, &format!("gamerule entity_drops {drops}"));
                assert!(game.run_command(
                    lp,
                    &format!("summon {kind} 5.5 200 5.5 {{CustomName:\"Bob\"}}")
                ));
                let (id, key, _) = only_cart(lp);
                let picked = game.pick_result_of(lp, id as i32).unwrap().item.to_string();
                assert!(game.hurt_cart_result(lp, key, 100.0, false, false, CartHit::default()));
                assert!(carts(lp).is_empty());
                let dropped: Vec<_> = ground(lp)
                    .iter()
                    .map(|s| {
                        (
                            s.item.to_string(),
                            s.extra.as_ref().is_some_and(|d| d.custom_name.is_some()),
                        )
                    })
                    .collect();
                clear(game, lp);
                (picked, dropped)
            };
            let vanilla = "minecraft:hopper_minecart".to_owned();
            let sorter = "ruby:sorter_cart".to_owned();
            assert_eq!(
                answers("minecraft:hopper_minecart", true),
                (vanilla.clone(), vec![(vanilla.clone(), true)])
            );
            assert_eq!(
                answers("ruby:sorter", true),
                (sorter.clone(), vec![(sorter.clone(), true)])
            );
            assert_eq!(answers("ruby:sorter", false), (sorter, vec![]));
            // `getPickResult` stays `MinecartHopper`'s when only `getDropItem` is overridden.
            assert_eq!(
                answers("ruby:relay", true),
                (vanilla, vec![("ruby:relay_cart".to_owned(), true)])
            );
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_mod_cart_keeps_its_type_and_display_through_commands_and_a_save() {
    with_carts(
        "a_mod_cart_keeps_its_type_and_display_through_commands_and_a_save",
        |game, lp| {
            assert!(game.run_command(
                lp,
                "summon ruby:sorter 5.5 200 5.5 \
                 {NoGravity:1b,DisplayState:{id:\"minecraft:tnt\"},\
                 Items:[{Slot:3b,id:\"minecraft:stone\",count:7}]}"
            ));
            assert!(game.run_command(lp, "execute if entity @e[type=ruby:sorter]"));
            assert!(!game.run_command(lp, "execute if entity @e[type=minecraft:hopper_minecart]"));
            let check = |game: &mut ServerGame<'_>, lp: &mut ServerTurn| {
                let (id, key, kind) = only_cart(lp);
                assert_eq!(kind, "ruby:sorter");
                let cart = lp.common.lv.bodies.carts.get(key).unwrap();
                assert_eq!(cart.items.len(), 5);
                assert_eq!(cart.items[3], Some(ItemStack::new("minecraft:stone", 7)));
                assert_eq!(display_offset(cart), 9.0);
                let tag = game.entity_nbt_in_level(lp, Target::Cart(id)).unwrap();
                assert_eq!(tag.get("id"), Some(&Tag::String("ruby:sorter".into())));
                // Kept although the type never shows it, and the default offset is not written.
                assert!(tag.get("DisplayState").is_some());
                assert!(tag.get("DisplayOffset").is_none());
            };
            check(game, lp);
            assert!(game.run_command(
                lp,
                "data merge entity @e[type=ruby:sorter,limit=1] {CustomDisplayTile:1b}"
            ));
            game.tick_entities_walk(lp, true).unwrap();
            check(game, lp);
            let keys = HashSet::from([(0, 0)]);
            let (chunks, _) = game.snapshot_entity_chunks(lp, &keys, EntitySnapshot::Save);
            let saved: Vec<Tag> = chunks
                .iter()
                .flat_map(|(_, tags)| tags.iter())
                .filter(|tag| tag.get("id") == Some(&Tag::String("ruby:sorter".into())))
                .cloned()
                .collect();
            assert_eq!(saved.len(), 1);
            clear(game, lp);
            lp.common.lv.world.queue_entity_nbt((0, 0), saved);
            game.spawn_loaded_entities(lp);
            check(game, lp);
        },
    );
}

/// A mod's cart, thrown item, arrow and general type beside each other.
const RIDING_FILES: [(&str, &str); 6] = [
    ("item/sorter_cart.json", r#"{"template":"minecraft:stick"}"#),
    ("item/pebble.json", r#"{"template":"minecraft:stick"}"#),
    ("item/shaft.json", r#"{"template":"minecraft:stick"}"#),
    (
        "entity_type/sorter.json",
        r#"{"template":"minecraft:hopper_minecart","item":"ruby:sorter_cart"}"#,
    ),
    (
        "entity_type/pebble.json",
        r#"{"template":"minecraft:snowball","item":"ruby:pebble"}"#,
    ),
    (
        "entity_type/dart.json",
        r#"{"template":"minecraft:arrow","item":"ruby:shaft"}"#,
    ),
];

struct RobotMod;
#[mod_api::__subscriptions]
impl mod_api::Hooks for RobotMod {
    fn register(&self, r: &mut dyn Registrar, _: &RegistrationContext) {
        r.declare_general_entity(
            "robot",
            mod_api::GeneralEntityCategory::Misc,
            0.8,
            1.9,
            None,
            mod_api::GeneralSavePolicy::Save,
            true,
            false,
            false,
            None,
            8,
            3,
            1,
            &[],
        )
        .unwrap();
    }
}

fn with_riding_types(test: &str, body: impl FnOnce(&mut ServerGame<'_>, &mut ServerTurn)) {
    in_own_process(test, || {
        mod_platform::__private::initialize().unwrap();
        let _phase = mod_platform::__private::RegistrationGuard::open();
        let mods: Mods = vec![ModEntry::new("robots", Box::new(RobotMod))].into();
        let packages = ["ruby", "robots"].map(|id| {
            mod_api::PackageInfo::new(
                id.into(),
                "1".into(),
                mod_api::PackageKind::Code,
                mod_api::Side::Both,
                vec![id.into()],
                vec![],
            )
        });
        mod_platform::__private::with_test_package_inventory(packages.into(), || {
            mod_platform::testing::with_registered_mods(mods, || {
                crate::game::creatures::mod_arrow_tests::with_ruby_game(&RIDING_FILES, |game| {
                    game.with_turn(body);
                });
            })
        })
        .unwrap();
    });
}

/// The state each sorter cart below is summoned with, besides its UUID.
const SORTER: &str = "CustomName:\"Bob\",DisplayState:{id:\"minecraft:gold_block\"},\
     DisplayOffset:9,Items:[{Slot:3b,id:\"minecraft:stone\",count:7}]";

fn uuid_number(tag: &Tag) -> i32 {
    sunrise_sim::entity_nbt::uuid(tag).unwrap()[3]
}

/// The entity with UUID number `n`, when it lives.
fn numbered(lp: &ServerTurn, n: i32) -> Option<EntityKey> {
    let uuid = sunrise_sim::store::base::uuid_to_u128([7, 0, 0, n]);
    lp.common.lv.store.by_uuid(uuid)?.entity_key()
}

/// Every live entity as `(UUID number, type, its vehicle's UUID number)`, by number.
fn seating(lp: &ServerTurn) -> Vec<(i32, &'static str, Option<i32>)> {
    use sunrise_sim::store::occupant::ServerOccupant;
    let store = &lp.common.lv.store;
    let mut rows: Vec<_> = store
        .iter_live_bases()
        .filter(|(_, base)| !base.is_removed())
        .map(|(key, base)| {
            let vehicle = store.riding().vehicle_of(ServerOccupant::Entity(key));
            (
                base.uuid[3],
                sunrise_gameplay_common::game::native_entity_refs_common::store_kind_id(base.kind)
                    .unwrap(),
                vehicle.map(|v| store.base(v.entity_key().unwrap()).unwrap().uuid[3]),
            )
        })
        .collect();
    rows.sort_unstable();
    rows
}

/// Unloads chunk (0, 0) and gives the records it saved; nothing stays behind.
fn unload(game: &mut ServerGame<'_>, lp: &mut ServerTurn) -> Vec<Tag> {
    let mut chunks = game.entity_chunks(lp, &HashSet::from([(0, 0)]), true);
    assert_eq!(seating(lp), []);
    chunks.pop().map(|(_, tags)| tags).unwrap_or_default()
}

fn reload(game: &mut ServerGame<'_>, lp: &mut ServerTurn, saved: Vec<Tag>) {
    lp.common.lv.world.queue_entity_nbt((0, 0), saved);
    game.spawn_loaded_entities(lp);
}

/// Summons `kind` with UUID number `n` and the NBT fields `extra`.
fn summon(game: &mut ServerGame<'_>, lp: &mut ServerTurn, n: i32, kind: &str, extra: &str) {
    let nbt = format!("{{UUID:[I;7,0,0,{n}],NoGravity:1b,{extra}}}");
    game.summon_with_nbt(lp, kind, [5.5, 210.0, 5.5], &nbt)
        .unwrap();
    assert!(numbered(lp, n).is_some(), "{kind} was not summoned");
}

fn mount(game: &mut ServerGame<'_>, lp: &mut ServerTurn, rider: i32, vehicle: i32) {
    let id = |n: i32| format!("00000007-0000-0000-0000-{n:012x}");
    let command = format!("ride {} mount {}", id(rider), id(vehicle));
    assert!(game.run_command(lp, &command), "{rider} on {vehicle}");
}

/// The sorter cart with UUID number `n` holds all it was summoned with.
fn assert_sorter(game: &mut ServerGame<'_>, lp: &mut ServerTurn, n: i32) {
    let key = numbered(lp, n).unwrap();
    let id = lp.common.lv.store.base(key).unwrap().id.get();
    let cart = lp.common.lv.bodies.carts.get(key).unwrap();
    assert_eq!(cart.id(), "ruby:sorter");
    assert_eq!(cart.items[3], Some(ItemStack::new("minecraft:stone", 7)));
    assert_eq!(cart.items.iter().flatten().count(), 1);
    assert_eq!(display_offset(cart), 9.0);
    let tag = game.entity_nbt_in_level(lp, Target::Cart(id)).unwrap();
    assert_eq!(tag.get("CustomName"), Some(&Tag::String("Bob".into())));
    assert_eq!(
        tag.get("DisplayState").and_then(|state| state.get("id")),
        Some(&Tag::String("minecraft:gold_block".into()))
    );
}

/// `Entity.saveAsPassenger` and `EntityType.loadPassengersRecursive` filter no kinds.
#[test]
#[ignore = "daily"]
fn a_mod_cart_reloads_riding_its_vehicle() {
    with_riding_types("a_mod_cart_reloads_riding_its_vehicle", |game, lp| {
        for vehicle in [
            "minecraft:oak_boat",
            "minecraft:minecart",
            "minecraft:pig",
            "minecraft:armor_stand",
            "ruby:sorter",
        ] {
            summon(game, lp, 1, vehicle, "NoAI:1b");
            summon(game, lp, 2, "ruby:sorter", SORTER);
            mount(game, lp, 2, 1);
            let seated = [(1, vehicle, None), (2, "ruby:sorter", Some(1))];
            for _ in 0..2 {
                assert_eq!(seating(lp), seated);
                assert_sorter(game, lp, 2);
                let saved = unload(game, lp);
                assert_eq!(saved.len(), 1, "{vehicle}");
                let Some(Tag::List(riders)) = saved[0].get("Passengers") else {
                    panic!("{vehicle} saved without its passenger");
                };
                assert_eq!(riders.iter().map(uuid_number).collect::<Vec<_>>(), [2]);
                reload(game, lp, saved);
            }
            assert_eq!(seating(lp), seated);
            unload(game, lp);
        }
    });
}

/// `EntityType.loadEntityRecursive` seats each passenger on the one read before it, at any depth.
#[test]
#[ignore = "daily"]
fn a_mod_cart_reloads_with_its_passengers() {
    with_riding_types("a_mod_cart_reloads_with_its_passengers", |game, lp| {
        summon(game, lp, 1, "minecraft:oak_boat", "");
        summon(game, lp, 2, "ruby:sorter", SORTER);
        summon(game, lp, 3, "minecraft:pig", "NoAI:1b");
        summon(game, lp, 4, "minecraft:armor_stand", "");
        summon(game, lp, 5, "ruby:sorter", SORTER);
        summon(game, lp, 6, "ruby:pebble", "");
        summon(game, lp, 7, "ruby:dart", "");
        for (rider, vehicle) in [(2, 1), (3, 2), (4, 2), (5, 3), (6, 5), (7, 2)] {
            mount(game, lp, rider, vehicle);
        }
        let seated = [
            (1, "minecraft:oak_boat", None),
            (2, "ruby:sorter", Some(1)),
            (3, "minecraft:pig", Some(2)),
            (4, "minecraft:armor_stand", Some(2)),
            (5, "ruby:sorter", Some(3)),
            (6, "ruby:pebble", Some(5)),
            (7, "ruby:dart", Some(2)),
        ];
        assert_eq!(seating(lp), seated);
        for _ in 0..2 {
            let saved = unload(game, lp);
            assert_eq!(saved.len(), 1);
            reload(game, lp, saved);
            assert_eq!(seating(lp), seated);
            for cart in [2, 5] {
                assert_sorter(game, lp, cart);
            }
        }
    });
}

/// A general type's record holds riders its own loader does not read, and rides a mod's cart.
#[test]
#[ignore = "daily"]
fn a_general_entity_and_a_mod_cart_reload_riding_each_other() {
    with_riding_types(
        "a_general_entity_and_a_mod_cart_reload_riding_each_other",
        |game, lp| {
            summon(game, lp, 1, "robots:robot", "Motion:[0d,0d,0d]");
            summon(game, lp, 2, "ruby:sorter", SORTER);
            summon(game, lp, 3, "robots:robot", "Motion:[0d,0d,0d]");
            summon(game, lp, 4, "minecraft:minecart", "");
            summon(game, lp, 5, "ruby:dart", "");
            for (rider, vehicle) in [(2, 1), (3, 2), (4, 3), (5, 1)] {
                mount(game, lp, rider, vehicle);
            }
            let seated = [
                (1, "robots:robot", None),
                (2, "ruby:sorter", Some(1)),
                (3, "robots:robot", Some(2)),
                (4, "minecraft:minecart", Some(3)),
                (5, "ruby:dart", Some(1)),
            ];
            assert_eq!(seating(lp), seated);
            for _ in 0..2 {
                let saved = unload(game, lp);
                assert_eq!(saved.len(), 1);
                reload(game, lp, saved);
                assert_eq!(seating(lp), seated);
                assert_sorter(game, lp, 2);
            }
        },
    );
}

/// `/summon` refuses a tree when a UUID in it is loaded, a mod cart's riders' too.
#[test]
#[ignore = "daily"]
fn a_mod_carts_loaded_uuid_refuses_the_tree_that_carries_it() {
    with_riding_types(
        "a_mod_carts_loaded_uuid_refuses_the_tree_that_carries_it",
        |game, lp| {
            summon(game, lp, 2, "ruby:sorter", SORTER);
            let live = [(2, "ruby:sorter", None)];
            for (root, rider) in [
                ("minecraft:oak_boat", "ruby:sorter"),
                ("ruby:sorter", "minecraft:pig"),
                ("minecraft:minecart", "ruby:dart"),
            ] {
                let nbt = format!(
                    "{{UUID:[I;7,0,0,1],Passengers:[{{id:\"{rider}\",UUID:[I;7,0,0,2]}}]}}"
                );
                assert!(
                    game.summon_with_nbt(lp, root, [5.5, 210.0, 5.5], &nbt)
                        .is_err(),
                    "{rider} on {root}"
                );
                assert_eq!(seating(lp), live);
            }
        },
    );
}

/// A mod cart keeps a missing mod's record, and drops one its loaded mod has no type for.
#[test]
#[ignore = "daily"]
fn an_unknown_passenger_never_loads_and_only_a_missing_mods_is_kept() {
    with_riding_types(
        "an_unknown_passenger_never_loads_and_only_a_missing_mods_is_kept",
        |game, lp| {
            summon(game, lp, 1, "ruby:sorter", SORTER);
            let live = [(1, "ruby:sorter", None)];
            let mut saved = unload(game, lp);
            let rider = |id: &str, n: i32| {
                Tag::compound([
                    ("id", Tag::String(id.into())),
                    ("UUID", Tag::IntArray(vec![7, 0, 0, n])),
                    (
                        "Pos",
                        Tag::List(
                            [5.5_f64, 210.0, 5.5]
                                .map(|v| Tag::Double(v.to_bits()))
                                .into(),
                        ),
                    ),
                    ("cargo", Tag::Int(n)),
                ])
            };
            let kept = rider("missing:cart", 10);
            sunrise_sim::entity_nbt::add_passengers(
                &mut saved[0],
                vec![kept.clone(), rider("ruby:absent", 11)],
            );
            for _ in 0..2 {
                reload(game, lp, saved);
                assert_eq!(seating(lp), live);
                saved = unload(game, lp);
                assert_eq!(saved.len(), 1);
                assert_eq!(
                    saved[0].get("Passengers"),
                    Some(&Tag::List(vec![kept.clone()]))
                );
            }
        },
    );
}

/// What the item rules were asked, and their answers: `minecraft:dirt` never goes in, nothing
/// goes in slot 0, and slot 1 keeps what it holds.
#[derive(Clone, Default)]
struct Rules(Arc<Mutex<Vec<String>>>);

impl Rules {
    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
    fn hear(&self, host: &dyn Host, ask: String, entity: EntityRef, held: usize) {
        let kind = entity.kind(host).unwrap().id(host).unwrap();
        self.0
            .lock()
            .unwrap()
            .push(format!("{ask} of {held} in {}", kind.as_str()));
    }
}

fn dirt() -> mod_api::ItemKey {
    mod_api::__private::item_key("minecraft:dirt").unwrap()
}

#[mod_api::sunrise_part]
impl EntityPart for Rules {
    fn entity_can_place_item(
        &self,
        host: &dyn Host,
        event: &mut EntityCanPlaceItemEvent<'_>,
    ) -> Option<bool> {
        self.hear(
            host,
            format!("place {} {:?}", event.slot, event.face),
            event.entity,
            event.items.iter().count(),
        );
        (event.slot == 0 || event.stack.item() == dirt()).then_some(false)
    }
    fn entity_can_take_item(
        &self,
        host: &dyn Host,
        event: &mut EntityCanTakeItemEvent<'_>,
    ) -> Option<bool> {
        let resident = event.items.get(event.slot as u32).unwrap();
        assert_eq!(
            (resident.item(), resident.count()),
            (event.stack.item(), event.stack.count())
        );
        self.hear(
            host,
            format!("take {} {:?}", event.slot, event.face),
            event.entity,
            event.items.iter().count(),
        );
        (event.slot == 1).then_some(false)
    }
}

struct RulesMod(Rules);
#[mod_api::__subscriptions]
impl mod_api::Hooks for RulesMod {
    fn register(&self, r: &mut dyn Registrar, _: &RegistrationContext) {
        r.entity_part("ruby:sorter", self.0.clone());
    }
}

/// `with_carts` with the rules on `ruby:sorter`.
fn with_rules(test: &str, body: impl FnOnce(&mut ServerGame<'_>, &mut ServerTurn, &Rules)) {
    in_own_process(test, || {
        mod_platform::__private::test_platform::install();
        let rules = Rules::default();
        let mods: Mods = vec![ModEntry::new("rules", Box::new(RulesMod(rules.clone())))].into();
        mod_platform::testing::with_registered_mods(mods, || {
            crate::game::creatures::mod_arrow_tests::with_ruby_game(&FILES, |game| {
                game.with_turn(|game, lp| {
                    game.native_lifecycle
                        .begin_open(Some(mod_api::Authority::IntegratedServer));
                    game.native_level_opened(lp, Dim::Overworld);
                    game.resolve_parts(lp).unwrap();
                    body(game, lp, &rules);
                });
            });
        })
        .unwrap();
    });
}

fn items(lp: &ServerTurn, key: EntityKey) -> Vec<Option<(String, u32)>> {
    let cart = lp.common.lv.bodies.carts.get(key).unwrap();
    cart.items
        .iter()
        .map(|slot| slot.as_ref().map(|s| (s.item.to_string(), s.count)))
        .collect()
}

fn one(item: &str, count: u32) -> Option<(String, u32)> {
    Some((item.to_owned(), count))
}

fn set_container(lp: &mut ServerTurn, at: (i32, i32, i32), size: usize, held: &[(usize, &str)]) {
    let mut slots = vec![None; size];
    for &(slot, item) in held {
        slots[slot] = Some(ItemStack::new(item, 1));
    }
    let entities = &mut lp.common.lv.world.block_entities;
    entities.insert(at, BlockEntity::Chest(slots));
}

/// How many items the container at `at` holds.
fn held_at(lp: &ServerTurn, at: (i32, i32, i32)) -> u32 {
    let entity = lp.common.lv.world.block_entities.get(&at).unwrap();
    entity.slots().iter().flatten().map(|s| s.count).sum()
}

#[test]
#[ignore = "daily"]
fn a_hopper_above_or_below_asks_the_carts_rules_with_its_face() {
    with_rules(
        "a_hopper_above_or_below_asks_the_carts_rules_with_its_face",
        |game, lp, rules| {
            const ABOVE: (i32, i32, i32) = (5, 201, 5);
            const BELOW: (i32, i32, i32) = (5, 199, 5);
            assert!(game.run_command(lp, "setblock 5 201 5 hopper"));
            let cart = |game: &mut ServerGame<'_>, lp: &mut ServerTurn, kind: &str, items: &str| {
                clear(game, lp);
                assert!(game.run_command(
                    lp,
                    &format!("summon {kind} 5.5 200 5.5 {{NoGravity:1b,Items:[{items}]}}")
                ));
                only_cart(lp).1
            };
            // `ejectItems` into the cart's top: slot 0 refuses, slot 1 takes it.
            let sorter = cart(game, lp, "ruby:sorter", "");
            set_container(lp, ABOVE, 5, &[(0, "minecraft:stone")]);
            game.tick_hopper(lp, ABOVE);
            assert_eq!(
                rules.asked(),
                [
                    "place 0 Some(Up) of 0 in ruby:sorter",
                    "place 1 Some(Up) of 0 in ruby:sorter"
                ]
            );
            assert_eq!(
                items(lp, sorter),
                [None, one("minecraft:stone", 1), None, None, None]
            );
            assert_eq!(held_at(lp, ABOVE), 0);
            // Refused everywhere, the item stays in the hopper.
            set_container(lp, ABOVE, 5, &[(0, "minecraft:dirt")]);
            lp.lv.hoppers.clear();
            game.tick_hopper(lp, ABOVE);
            assert_eq!(rules.asked().len(), 5);
            assert_eq!(held_at(lp, ABOVE), 1);
            // Vanilla's own cart, and a mod's with no part, admit all and are not asked.
            for kind in ["minecraft:hopper_minecart", "ruby:relay"] {
                let plain = cart(game, lp, kind, "");
                lp.lv.hoppers.clear();
                set_container(lp, ABOVE, 5, &[(0, "minecraft:dirt")]);
                game.tick_hopper(lp, ABOVE);
                assert_eq!(items(lp, plain)[0], one("minecraft:dirt", 1), "{kind}");
            }
            assert_eq!(rules.asked(), [""; 0]);

            // `suckInItems` from the cart above: slot 1 keeps its item, slot 2 gives one.
            assert!(game.run_command(lp, "setblock 5 201 5 air"));
            assert!(game.run_command(lp, "setblock 5 199 5 hopper"));
            let sorter = cart(
                game,
                lp,
                "ruby:sorter",
                "{Slot:1b,id:\"minecraft:stone\",count:3},{Slot:2b,id:\"minecraft:dirt\",count:3}",
            );
            set_container(lp, BELOW, 5, &[]);
            lp.lv.hoppers.clear();
            game.tick_hopper(lp, BELOW);
            assert_eq!(
                rules.asked(),
                [
                    "take 1 Down of 2 in ruby:sorter",
                    "take 2 Down of 2 in ruby:sorter"
                ]
            );
            assert_eq!(items(lp, sorter)[1], one("minecraft:stone", 3));
            assert_eq!(items(lp, sorter)[2], one("minecraft:dirt", 2));
            assert_eq!(held_at(lp, BELOW), 1);
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_cart_pulling_or_picking_up_asks_its_rules_with_no_face() {
    with_rules(
        "a_cart_pulling_or_picking_up_asks_its_rules_with_no_face",
        |game, lp, rules| {
            const CHEST: (i32, i32, i32) = (5, 201, 5);
            game.options.dedicated = Some(Vec::new());
            assert!(game.run_command(lp, "setblock 5 200 5 rail"));
            assert!(game.run_command(lp, "setblock 5 201 5 chest"));
            assert!(game.run_command(lp, "summon ruby:sorter 5.5 200.0625 5.5"));
            let key = only_cart(lp).1;
            // One item a tick, as vanilla's cart: dirt is passed over for stone.
            set_container(
                lp,
                CHEST,
                27,
                &[
                    (0, "minecraft:dirt"),
                    (1, "minecraft:stone"),
                    (2, "minecraft:stone"),
                ],
            );
            game.tick_entities_walk(lp, true).unwrap();
            let mut expected: Vec<_> = (0..5)
                .map(|slot| format!("place {slot} None of 0 in ruby:sorter"))
                .collect();
            expected.extend((0..2).map(|slot| format!("place {slot} None of 0 in ruby:sorter")));
            assert_eq!(rules.asked(), expected);
            assert_eq!(items(lp, key)[1], one("minecraft:stone", 1));
            assert_eq!(held_at(lp, CHEST), 2);
            game.tick_entities_walk(lp, true).unwrap();
            assert_eq!(items(lp, key)[1], one("minecraft:stone", 2));
            assert_eq!(held_at(lp, CHEST), 1);

            // Dropped items: the refused stack stays on the ground whole.
            assert!(game.run_command(lp, "setblock 5 201 5 air"));
            for item in ["dirt", "gravel"] {
                assert!(game.run_command(
                    lp,
                    &format!(
                        "summon item 5.5 200.5 5.5 {{NoGravity:1b,\
                         Item:{{id:\"minecraft:{item}\",count:6}}}}"
                    )
                ));
            }
            rules.asked();
            for _ in 0..2 {
                game.tick_entities_walk(lp, true).unwrap();
            }
            assert!(rules.asked().iter().all(|ask| ask.contains(" None of ")));
            assert_eq!(items(lp, key)[2], one("minecraft:gravel", 6));
            assert_eq!(ground(lp), [ItemStack::new("minecraft:dirt", 6)]);
        },
    );
}

#[test]
#[ignore = "daily"]
fn entity_automation_asks_the_rules_and_a_plain_slot_write_does_not() {
    with_rules(
        "entity_automation_asks_the_rules_and_a_plain_slot_write_does_not",
        |game, lp, rules| {
            assert!(game.run_command(lp, "summon ruby:sorter 5.5 200 5.5 {NoGravity:1b}"));
            let (id, key, _) = only_cart(lp);
            // `/item` is `Container.setItem`.
            for (slot, item) in [(0, "dirt"), (1, "stone"), (2, "stone")] {
                assert!(game.run_command(
                    lp,
                    &format!(
                        "item replace entity @e[type=ruby:sorter] container.{slot} with {item} 4"
                    )
                ));
            }
            assert_eq!(rules.asked(), [""; 0]);
            assert_eq!(items(lp, key)[0], one("minecraft:dirt", 4));
            let entity = EntityRef::new(
                game.lend_epoch(),
                mod_api::EntityId::new(id).unwrap(),
                mod_api::Incarnation::ENTITY,
            );
            let stone = ItemResource::of(&mod_api::ItemStack::of(
                mod_api::__private::item_key("minecraft:stone").unwrap(),
            ));
            let dirt = ItemResource::of(&mod_api::ItemStack::of(dirt()));
            let host: &mut dyn mod_api::ServerHost = &mut ServerAt { g: game, lp };
            let up = Some(Direction::Up);
            let sided = entity.capability(host, &ENTITY_AUTOMATION, up).unwrap();
            let unsided = entity.capability(host, &ENTITY_AUTOMATION, None).unwrap();
            let plain = entity.capability(host, &ENTITY_ITEMS, ()).unwrap();
            let moved = host
                .transaction(|host, tx| {
                    let moved = [
                        sided.insert_at(host, tx, 3, &stone, 2).unwrap(),
                        sided.extract_at(host, tx, 1, &stone, 1).unwrap(),
                        sided.extract_at(host, tx, 2, &stone, 1).unwrap(),
                        unsided.insert_at(host, tx, 4, &dirt, 1).unwrap(),
                        unsided.extract_at(host, tx, 1, &stone, 1).unwrap(),
                        plain.extract_at(host, tx, 1, &stone, 1).unwrap(),
                    ];
                    Ok::<_, ()>(moved)
                })
                .unwrap();
            assert_eq!(moved, [2, 0, 1, 0, 1, 1]);
            assert_eq!(
                rules.asked(),
                [
                    "place 3 Some(Up) of 3 in ruby:sorter",
                    "take 1 Up of 4 in ruby:sorter",
                    "take 2 Up of 4 in ruby:sorter",
                    "place 4 None of 4 in ruby:sorter",
                ]
            );
            assert_eq!(
                items(lp, key),
                [
                    one("minecraft:dirt", 4),
                    one("minecraft:stone", 2),
                    one("minecraft:stone", 3),
                    one("minecraft:stone", 2),
                    None
                ]
            );
        },
    );
}
