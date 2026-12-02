#![cfg(test)]

#[cfg(test)]
pub(crate) mod held_break_slot_tests {

    use sunrise_gameplay_common::game::tables::GameItems;
    #[test]
    #[ignore = "daily"]
    fn held_durability_retains_the_stack_hand_and_explicit_break_slot() {
        use sunrise_core::equipment_slot::EquipmentSlot;
        use sunrise_core::geometry::Vec3;
        use sunrise_items::items::ItemStack;
        use sunrise_sim::motion::PlayerMotion;
        use {
            crate::game::load_resources, crate::settings::Settings,
            sunrise_gameplay_common::game::Hand, sunrise_gameplay_common::game::Options,
            sunrise_gameplay_common::game::Progress,
        };
        let root = std::path::PathBuf::from(
            std::env::var_os("SUNRISE_TEST_RESOURCES").expect("prepared resources required"),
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
            sunrise_gameplay_common::game::execution_role::ExecutionRole::IntegratedServer,
            &Progress::new(),
            &mut |_, _| unreachable!(),
        )
        .unwrap();
        let mut options = Options::parse(std::iter::empty()).unwrap().unwrap();
        options.resources = root.clone();
        options.execution_role =
            sunrise_gameplay_common::game::execution_role::ExecutionRole::IntegratedServer;
        let mut game = sunrise_gameplay::game::ServerGame::new(
            &loaded.resources,
            loaded.pack,
            options,
            settings.sim_settings(),
            None,
            crate::game::profile_resolver,
        )
        .unwrap();
        game.pl.player = Some(Box::new(PlayerMotion::new(
            game.motion,
            Vec3::new(0.0, 70.0, 0.0),
        )));
        game.set_mode_id(0);
        // Stage an acting guest: break events are queued instead of rendering local crumbs.
        game.server.pl.lan_acting = Some(1);
        game.hand = Hand::Off;
        let main = ItemStack::new("minecraft:stick", 3);
        game.common.pl.inventory[game.common.pl.selected] = Some(main.clone());
        let max = game
            .items()
            .get("minecraft:flint_and_steel")
            .unwrap()
            .max_damage;
        game.pl.offhand = Some(ItemStack::new("minecraft:flint_and_steel", 1));
        game.damage_held_in_slot(1, EquipmentSlot::OffHand);
        assert_eq!(game.pl.offhand.as_ref().unwrap().damage, 1);
        assert!(game.server.pl.guest_equipment_breaks.is_empty());
        for (explicit, event) in [(true, 48), (false, 47)] {
            let mut tool = ItemStack::new("minecraft:flint_and_steel", 1);
            tool.damage = max - 1;
            game.pl.offhand = Some(tool);
            if explicit {
                game.damage_held_in_slot(1, EquipmentSlot::OffHand);
            } else {
                game.damage_held(1);
            }
            assert!(game.pl.offhand.is_none());
            assert_eq!(game.pl.inventory[game.pl.selected], Some(main.clone()));
            assert_eq!(
                *game.server.pl.guest_equipment_breaks.last().unwrap(),
                event
            );
        }
        game.set_mode_id(1);
        game.pl.offhand = Some(ItemStack::new("minecraft:flint_and_steel", 1));
        game.damage_held_in_slot(1, EquipmentSlot::OffHand);
        assert_eq!(game.pl.offhand.as_ref().unwrap().damage, 0);
    }
}
