use super::*;

/// Opens the server's menu `id` in window `container`, as `ClientboundOpenScreenPacket` does.
fn open(game: &mut sunrise_client_gameplay::game::ClientGame<'_>, container: i32, id: &str) {
    use sunrise_core::nbt::Tag;
    use sunrise_protocol::packets::play::{self, Clientbound as C};
    let menu = game
        .client
        .remote
        .as_ref()
        .unwrap()
        .builtin
        .get("minecraft:menu")
        .unwrap()
        .id(id)
        .unwrap();
    game.handle_packet(C::OpenScreen(play::OpenScreen {
        container,
        menu,
        title: Tag::String(id.into()),
    }))
    .unwrap();
}

/// The server's `ClientboundContainerSetDataPacket`.
fn set_data(
    game: &mut sunrise_client_gameplay::game::ClientGame<'_>,
    container: i32,
    id: i16,
    value: i16,
) {
    use sunrise_protocol::packets::play::{self, Clientbound as C};
    game.handle_packet(C::ContainerSetData(play::ContainerSetData {
        container,
        id,
        value,
    }))
    .unwrap();
}

/// The open menu's handle.
fn live(game: &sunrise_client_gameplay::game::ClientGame<'_>) -> mod_api::MenuRef {
    let host: &dyn mod_api::ClientHost = game;
    host.local_player()
        .and_then(|player| player.container_menu(host))
        .unwrap()
}

/// `MenuRef::data_slot` reads back the values the server's `ContainerSetData` packets set, in
/// vanilla's per-menu slot order (an anvil's cost, a brewing stand's brew time and fuel, an
/// enchanting table's costs, a stonecutter's selection), and `stonecutter_recipes` the
/// stonecutter's visible recipes for the input the server put in its slot.
#[test]
#[ignore = "daily"]
fn data_slots_and_stonecutter_recipes_follow_the_servers_packets() {
    sunrise_gameplay_common::game::in_own_process(
        "cut_layout::game::remote::tests::menu_data_slots_tests::data_slots_and_stonecutter_recipes_follow_the_servers_packets",
        || {
            use crate::game::server_side::native_entity_refs::tests::with_client_game;
            use sunrise_protocol::{
                item::Stack,
                packets::play::{self, Clientbound as C},
            };

            with_client_game(|game| {
                let (_reader, _writer) = connect_menu_test(game);
                spawn_menu_test(game);
                // InventoryMenu has no data slots.
                let inventory = live(game);
                assert_eq!(inventory.data_slot(game, 0), None);
                assert_eq!(inventory.stonecutter_recipes(game), None);

                // AnvilMenu.cost is data slot 0, its only one.
                open(game, 1, "minecraft:anvil");
                set_data(game, 1, 0, 7);
                let anvil = live(game);
                assert_eq!(anvil.data_slot(game, 0), Some(7));
                assert_eq!(anvil.data_slot(game, 1), None);
                assert_eq!(anvil.stonecutter_recipes(game), None);
                assert_eq!(
                    inventory.data_slot(game, 0),
                    None,
                    "a replaced menu is stale"
                );

                // BrewingStandMenu: 0 brewTime, 1 fuel.
                open(game, 2, "minecraft:brewing_stand");
                set_data(game, 2, 1, 20);
                set_data(game, 2, 0, 312);
                let brewing = live(game);
                assert_eq!(brewing.data_slot(game, 0), Some(312));
                assert_eq!(brewing.data_slot(game, 1), Some(20));
                assert_eq!(brewing.data_slot(game, 2), None);

                // EnchantmentMenu: 0..=2 the costs, 7..=9 the level clues (-1 before any).
                open(game, 3, "minecraft:enchantment");
                for (slot, cost) in [(0, 3), (1, 9), (2, 30)] {
                    set_data(game, 3, slot, cost);
                }
                let table = live(game);
                assert_eq!(
                    (0..3).map(|i| table.data_slot(game, i)).collect::<Vec<_>>(),
                    [Some(3), Some(9), Some(30)]
                );
                assert_eq!(table.data_slot(game, 7), Some(-1));
                assert_eq!(table.data_slot(game, 10), None);

                // StonecutterMenu: the input's recipes, then selectedRecipeIndex.
                open(game, 4, "minecraft:stonecutter");
                let cutter = live(game);
                assert_eq!(cutter.data_slot(game, 0), Some(-1));
                assert_eq!(cutter.stonecutter_recipes(game), Some(Vec::new()));
                let stone = game.item_id("minecraft:stone");
                game.handle_packet(C::ContainerSetSlot(play::ContainerSetSlot {
                    container: 4,
                    state: 1,
                    slot: 0,
                    item: Some(Stack::new(stone, 1)),
                }))
                .unwrap();
                set_data(game, 4, 0, 2);
                let results: Vec<(String, u32)> = cutter
                    .stonecutter_recipes(game)
                    .unwrap()
                    .iter()
                    .map(|stack| {
                        (
                            mod_api::__private::item_key_id(stack.item())
                                .unwrap()
                                .to_owned(),
                            stack.count(),
                        )
                    })
                    .collect();
                let results: Vec<(&str, u32)> =
                    results.iter().map(|(id, n)| (id.as_str(), *n)).collect();
                assert_eq!(results, STONE_RESULTS);
                assert_eq!(cutter.data_slot(game, 0), Some(2));
                assert_eq!(cutter.data_slot(game, 1), None);
            });
        },
    );
}

/// Stone's stonecutting results in `StonecutterMenu.getVisibleRecipes` order.
const STONE_RESULTS: &[(&str, u32)] = &[
    ("minecraft:chiseled_stone_bricks", 1),
    ("minecraft:cobblestone", 1),
    ("minecraft:cobblestone_slab", 2),
    ("minecraft:cobblestone_stairs", 1),
    ("minecraft:cobblestone_wall", 1),
    ("minecraft:stone_brick_slab", 2),
    ("minecraft:stone_brick_stairs", 1),
    ("minecraft:stone_brick_wall", 1),
    ("minecraft:stone_bricks", 1),
    ("minecraft:stone_slab", 2),
    ("minecraft:stone_stairs", 1),
];
