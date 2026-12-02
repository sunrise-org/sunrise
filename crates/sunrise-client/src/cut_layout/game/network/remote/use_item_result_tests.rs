#![cfg(feature = "client")]
use super::*;

#[test]
#[ignore = "daily"]
fn default_part_answer_preserves_vanilla_shield_use() {
    fn run<'g, S: InteractionSide<'g>>(game: &mut S) {
        game.with_side_turn(|game, lp| {
            let selected = lp.common.pl.selected;
            lp.common.pl.inventory[selected] = Some(ItemStack::new("minecraft:shield", 1));
            lp.common.pl.swing = Default::default();
            assert!(S::interaction_use_item_as_player(game, lp));
            assert!(lp.common.pl.using.is_some());
            assert!(!lp.common.pl.swing.swinging());
        })
    }

    mod_platform::testing::with_mods(Vec::<mod_api::ModEntry>::new().into(), || {
        with_interaction_server_game(|game| run(game));
        with_interaction_client_game(|game| run(game));
    });
}
