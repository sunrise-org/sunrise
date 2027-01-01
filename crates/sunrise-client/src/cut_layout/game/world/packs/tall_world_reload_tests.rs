use super::core_shaders_reload_tests::window;
use crate::game::server_side::native_entity_refs::tests::with_client_game;
use sunrise_client_gameplay::game::client_side::{
    model_baking_completed_tests::reload, native_entity_refs::tests::run_fresh_cases,
};

const NAME: &str = "cut_layout::game::client_side::packs::tall_world_reload_tests::a_resource_reload_keeps_a_tall_worlds_column";
const CASE: &str = "SUNRISE_TALL_WORLD_RELOAD_CASE";

/// Resource reload (F3+T) remakes the renderer, which places the world's sections by its column:
/// with the vanilla one, a taller world drew nothing (#8340).
#[test]
#[ignore = "daily"]
fn a_resource_reload_keeps_a_tall_worlds_column() {
    if run_fresh_cases(NAME, CASE, &["tall"]) {
        return;
    }
    with_client_game(|game| {
        game.with_here(|game, lp| {
            let _event_loop = window(game);
            lp.common.lv.world.shape.min_y = -128;
            lp.common.lv.world.shape.height = 1024;
            let tall = lp.common.lv.world.layout();
            assert_eq!((tall.min_y(), tall.height()), (-128, 1024));
            game.test_renderer_mut()
                .as_mut()
                .unwrap()
                .clear_sections(tall);
            reload(game, lp);
            assert_eq!(game.test_renderer().unwrap().column_layout(), tall);
        });
    });
}
