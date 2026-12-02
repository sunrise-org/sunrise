#![cfg(test)]
#[cfg(test)]
mod tests {

    use sunrise_core::geometry::Vec3;
    use sunrise_gameplay_common::game::minecarts::{CartKind, Minecart};

    #[test]
    #[ignore = "daily"]
    fn scoped_cart_commands_keep_tick_and_self_removal_rules() {
        sunrise_gameplay::game::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
                lp.common.lv.world.game_time = 10;
                lp.common.lv.entities.carts.push(Minecart::new(
                    41,
                    CartKind::CommandBlock,
                    Vec3::ZERO,
                ));
                lp.common
                    .lv
                    .entities
                    .carts
                    .push(Minecart::new(42, CartKind::Rideable, Vec3::ZERO));
                lp.common
                    .lv
                    .entities
                    .carts
                    .update(0, |c| c.command.set_command("Searge"));
                assert!(game.perform_cart_command(lp, 41));
                assert_eq!(lp.common.lv.entities.carts[0].command.success_count, 1);
                lp.common
                    .lv
                    .entities
                    .carts
                    .update(0, |c| c.command.set_command(""));
                assert!(game.perform_cart_command(lp, 41));
                assert_eq!(lp.common.lv.entities.carts[0].command.success_count, 0);
                assert_eq!(lp.common.lv.entities.carts[0].command.last_execution, 10);
                assert!(!game.perform_cart_command(lp, 41));
                assert!(!game.perform_cart_command(lp, 42));
                assert!(!game.perform_cart_command(lp, 99));
                lp.common.lv.world.game_time = 11;
                lp.common
                    .lv
                    .entities
                    .carts
                    .update(0, |c| c.command.set_command("kill @s"));
                assert!(game.perform_cart_command(lp, 41));
                assert_eq!(lp.common.lv.entities.carts.len(), 1);
                assert_eq!(lp.common.lv.entities.carts[0].core.id, 42);
                assert_eq!(lp.common.lv.entities.carts[0].command.success_count, 0);
            });
        });
    }
}
