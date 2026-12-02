use super::*;

/// Adds a tracked entity of `kind` with network id `id` from the server.
fn add_tracked(game: &mut sunrise_client_gameplay::game::ClientGame<'_>, id: i32, kind: &str) {
    use sunrise_protocol::packets::play::{self, Clientbound as C};
    let kind = game
        .client
        .remote
        .as_ref()
        .unwrap()
        .builtin
        .get("minecraft:entity_type")
        .unwrap()
        .id(kind)
        .unwrap();
    game.handle_packet(C::AddEntity(play::AddEntity {
        id,
        uuid: id as u128,
        kind,
        position: [0.5, 64.0, 0.5],
        velocity: [0.0; 3],
        pitch: 0,
        yaw: 0,
        head_yaw: 0,
        data: 0,
    }))
    .unwrap();
}

/// A client answers the dropped item's stack, the orb's value and the villager's
/// `VillagerData` from the entity data the server synced, and narrows only the right kinds.
#[test]
#[ignore = "daily"]
fn client_reads_synced_item_orb_and_villager_data() {
    sunrise_gameplay_common::game::in_own_process(
        "cut_layout::game::remote::tests::agent_reads_tests::client_reads_synced_item_orb_and_villager_data",
        || {
            use crate::game::server_side::native_entity_refs::tests::with_client_game;
            use mod_api::Host;
            use sunrise_protocol::{
                entity_data::{Value, serializer as s},
                item::Stack,
                packets::play::{self, Clientbound as C},
            };

            with_client_game(|game| {
                let (_reader, _writer) = connect_menu_test(game);
                spawn_menu_test(game);
                add_tracked(game, 20, "minecraft:item");
                add_tracked(game, 21, "minecraft:experience_orb");
                add_tracked(game, 22, "minecraft:villager");
                add_tracked(game, 23, "minecraft:wandering_trader");
                let stone = game.item_id("minecraft:stone");
                let registry = |game: &sunrise_client_gameplay::game::ClientGame<'_>,
                                registry: &str,
                                name: &str| {
                    game.client
                        .remote
                        .as_ref()
                        .unwrap()
                        .builtin
                        .get(registry)
                        .unwrap()
                        .id(name)
                        .unwrap()
                };
                let desert = registry(game, "minecraft:villager_type", "minecraft:desert");
                let librarian =
                    registry(game, "minecraft:villager_profession", "minecraft:librarian");
                for (id, values) in [
                    (
                        20,
                        vec![(8, s::ITEM_STACK, Value::Item(Some(Stack::new(stone, 3))))],
                    ),
                    (21, vec![(8, s::INT, Value::Int(7))]),
                    (
                        22,
                        vec![(19, s::VILLAGER_DATA, Value::Ids(vec![desert, librarian, 4]))],
                    ),
                ] {
                    game.handle_packet(C::SetEntityData(play::SetEntityData { id, values }))
                        .unwrap();
                }
                let host: &dyn Host = game;
                let entity = |id| host.entity(id).unwrap();

                let item = host.item_entity(entity(20)).unwrap();
                assert_eq!(
                    item.with_stack(host, |stack| (
                        mod_api::__private::item_key_id(stack.item()).map(str::to_owned),
                        stack.count()
                    )),
                    Some((Some("minecraft:stone".to_owned()), 3))
                );
                assert_eq!(host.item_entity(entity(21)), None);

                let orb = host.experience_orb(entity(21)).unwrap().unwrap();
                assert_eq!(orb.value(host), Ok(7));
                assert_eq!(host.experience_orb(entity(20)), Ok(None));

                let villager = host.merchant(entity(22)).unwrap();
                assert_eq!(
                    villager.profession(host).as_deref(),
                    Some("minecraft:librarian")
                );
                assert_eq!(villager.level(host), Some(4));
                assert_eq!(
                    villager.villager_type(host).as_deref(),
                    Some("minecraft:desert")
                );
                // A wandering trader is a merchant without VillagerData.
                let trader = host.merchant(entity(23)).unwrap();
                assert_eq!(trader.profession(host), None);
                assert_eq!(trader.level(host), None);
                assert_eq!(host.merchant(entity(21)), None);
            });
        },
    );
}

/// `item_to_snbt` prints the component patch the control replies print: sets (an override
/// equal to the default included), removals, and `{}` for a stack with no patch.
#[test]
#[ignore = "daily"]
fn item_to_snbt_prints_the_component_patch() {
    sunrise_gameplay_common::game::in_own_process(
        "cut_layout::game::remote::tests::agent_reads_tests::item_to_snbt_prints_the_component_patch",
        || {
            use crate::game::server_side::native_entity_refs::tests::with_client_game;
            use mod_api::Host;

            with_client_game(|game| {
                let (_reader, _writer) = connect_menu_test(game);
                spawn_menu_test(game);
                let host: &dyn Host = game;
                let snbt = |item: &str| host.item_to_snbt(&host.item_from_snbt(item).unwrap());
                assert_eq!(snbt(r#"{id:"minecraft:stone",count:64}"#), "{}");
                assert_eq!(
                    snbt(
                        r#"{id:"minecraft:diamond_sword",count:1,components:{"minecraft:damage":5,"minecraft:custom_data":{v:1b}}}"#
                    ),
                    r#"{"minecraft:custom_data":{v:1b},"minecraft:damage":5}"#
                );
                assert_eq!(
                    snbt(r#"{id:"minecraft:apple",count:1,components:{"!minecraft:food":{}}}"#),
                    r#"{"!minecraft:food":{}}"#
                );
            });
        },
    );
}

/// A lectern's menu, which the client shows as a book, answers as `minecraft:lectern` with
/// its one book slot; the slot itself reads as unavailable.
#[test]
#[ignore = "daily"]
fn client_container_menu_answers_for_a_lectern() {
    sunrise_gameplay_common::game::in_own_process(
        "cut_layout::game::remote::tests::agent_reads_tests::client_container_menu_answers_for_a_lectern",
        || {
            use crate::game::server_side::native_entity_refs::tests::with_client_game;
            use sunrise_core::nbt::Tag;
            use sunrise_protocol::packets::play::{self, Clientbound as C};

            with_client_game(|game| {
                let (_reader, _writer) = connect_menu_test(game);
                spawn_menu_test(game);
                let lectern = game
                    .client
                    .remote
                    .as_ref()
                    .unwrap()
                    .builtin
                    .get("minecraft:menu")
                    .unwrap()
                    .id("minecraft:lectern")
                    .unwrap();
                game.handle_packet(C::OpenScreen(play::OpenScreen {
                    container: 9,
                    menu: lectern,
                    title: Tag::String("Lectern".into()),
                }))
                .unwrap();
                let host: &mut dyn mod_api::ClientHost = game;
                let menu = host
                    .local_player()
                    .and_then(|player| player.container_menu(host))
                    .unwrap();
                let game = host;
                assert_eq!(menu.kind(game), Some(Some("minecraft:lectern".to_owned())));
                assert_eq!(menu.slot_count(game), Some(1));
                assert_eq!(menu.slot(game, 0), None);
            });
        },
    );
}
