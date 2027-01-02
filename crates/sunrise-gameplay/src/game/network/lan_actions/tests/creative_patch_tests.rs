//! A stack a creative client sends keeps no component that its item already has.

use sunrise_protocol::packets::play::{self, Serverbound as S};
use sunrise_sim::items::ItemStack;

const CASE: &str = "SUNRISE_CREATIVE_PATCH_CASE";

#[test]
#[ignore = "daily"]
fn a_creative_stack_keeps_only_what_its_item_does_not_say() {
    const TEST: &str = "game::server_side::lan_actions_server::packets::creative_patch_tests::a_creative_stack_keeps_only_what_its_item_does_not_say";
    if sunrise_gameplay_common::game::test_fixtures::run_fresh_cases(TEST, CASE, &["creative"]) {
        return;
    }
    sunrise_protocol::item::custom::install(1000, vec![], vec!["example:secret".into()]).unwrap();
    let mut resources = None;
    let mut fixture = crate::game::game_tests::tests::server_game(&mut resources);
    fixture.game_mut().with_turn(|game, lp| {
        let _rx = crate::game::lan::world_spawn_sync_tests::host_for(game, lp);
        let key = game.server.lan.as_ref().unwrap().hub.guests[0].player;
        let mut mode = game.server.players.get_mut(key).unwrap().mode_parts();
        mode.set_mode(sunrise_core::game_mode::GameMode::Creative);
        let mut set = |slot: i16, item_name: &str, patch: &str, seed: Option<ItemStack>| {
            if let Some(seed) = seed {
                game.server.players.get_mut(key).unwrap().common.inventory[(slot - 36) as usize] =
                    Some(seed);
            }
            let (patch, _) = sunrise_core::nbt::parse_snbt(patch).unwrap();
            let (damage, extra) = sunrise_items::item_data::decode_components(Some(&patch));
            let sent = ItemStack {
                damage,
                extra,
                ..ItemStack::new(item_name, 3)
            };
            let hub = &game.server.lan.as_ref().unwrap().hub;
            let item = sunrise_sim::item_sync::net_stack::stack_to_network(
                |name| {
                    hub.sync()
                        .builtin
                        .get("minecraft:item")
                        .unwrap()
                        .id(name)
                        .unwrap()
                },
                |_, _| None,
                &Some(sent),
            );
            game.lan_guest_packet(
                lp,
                1,
                S::SetCreativeModeSlot(play::SetCreativeModeSlot { slot, item }),
            );
            let play = game.server.players.get(key).unwrap();
            play.common.inventory[(slot - 36) as usize]
                .clone()
                .expect("the slot is set")
        };
        let plain = ItemStack::new("minecraft:ender_pearl", 3);
        let same = set(
            36,
            "minecraft:ender_pearl",
            "{\"minecraft:max_stack_size\":16}",
            None,
        );
        assert_eq!(same.count, 3);
        assert!(same.same_item_same_components(&plain), "{same:?}");
        let other = set(
            36,
            "minecraft:ender_pearl",
            "{\"minecraft:max_stack_size\":17}",
            None,
        );
        assert!(!other.same_item_same_components(&plain), "{other:?}");

        let (patch, _) = sunrise_core::nbt::parse_snbt("{\"example:secret\":7}").unwrap();
        let (damage, extra) = sunrise_items::item_data::decode_components(Some(&patch));
        let held = ItemStack {
            damage,
            extra,
            ..ItemStack::new("minecraft:ender_pearl", 3)
        };
        let kept = set(
            36,
            "minecraft:ender_pearl",
            "{\"minecraft:max_stack_size\":16}",
            Some(held.clone()),
        );
        assert_eq!(
            kept.data().and_then(|data| data.other("example:secret")),
            Some(&sunrise_core::nbt::Tag::Int(7))
        );

        // Moving the redacted copy to an empty slot restores the secret.
        let moved = set(
            37,
            "minecraft:ender_pearl",
            "{\"minecraft:max_stack_size\":16}",
            None,
        );
        assert_eq!(
            moved.data().and_then(|data| data.other("example:secret")),
            Some(&sunrise_core::nbt::Tag::Int(7))
        );

        // An unrelated stack of the same item, with different redacted
        // components, does not inherit the secret.
        let unrelated = set(
            38,
            "minecraft:ender_pearl",
            "{\"minecraft:max_stack_size\":17}",
            None,
        );
        assert!(
            unrelated
                .data()
                .and_then(|data| data.other("example:secret"))
                .is_none()
        );

        // Swapping two same-item stacks keeps each secret with its stack:
        // slot 36 holds max_stack_size 17 with secret 7, slot 37 holds
        // max_stack_size 18 with secret 9, and the client writes each
        // slot with the other's redacted copy in slot order.
        let stack_with = |patch: &str| {
            let (patch, _) = sunrise_core::nbt::parse_snbt(patch).unwrap();
            let (damage, extra) = sunrise_items::item_data::decode_components(Some(&patch));
            ItemStack {
                damage,
                extra,
                ..ItemStack::new("minecraft:ender_pearl", 3)
            }
        };
        let first = stack_with("{\"minecraft:max_stack_size\":17,\"example:secret\":7}");
        let second = stack_with("{\"minecraft:max_stack_size\":18,\"example:secret\":9}");
        let seeded = set(
            37,
            "minecraft:ender_pearl",
            "{\"minecraft:max_stack_size\":18}",
            Some(second),
        );
        assert_eq!(
            seeded.data().and_then(|data| data.other("example:secret")),
            Some(&sunrise_core::nbt::Tag::Int(9))
        );
        let swapped_first = set(
            36,
            "minecraft:ender_pearl",
            "{\"minecraft:max_stack_size\":18}",
            Some(first),
        );
        assert_eq!(
            swapped_first
                .data()
                .and_then(|data| data.other("example:secret")),
            Some(&sunrise_core::nbt::Tag::Int(9))
        );
        let swapped_second = set(
            37,
            "minecraft:ender_pearl",
            "{\"minecraft:max_stack_size\":17}",
            None,
        );
        assert_eq!(
            swapped_second
                .data()
                .and_then(|data| data.other("example:secret")),
            Some(&sunrise_core::nbt::Tag::Int(7))
        );

        let replaced = set(
            36,
            "minecraft:stone",
            "{\"minecraft:max_stack_size\":16}",
            Some(held),
        );
        assert_eq!(&*replaced.item, "minecraft:stone");
        assert!(
            replaced
                .data()
                .and_then(|data| data.other("example:secret"))
                .is_none()
        );
    });
}
