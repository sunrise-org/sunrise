//! The living-entity render adapter uses a cat's registry variant to choose its texture.
use super::{HiddenLayersData, StockLayerMask};
use crate::game::native_entity_refs::tests::with_client_game;
use sunrise_client::mobs::render;
use sunrise_sim::mobs::{Mob, MobSyncedWork};

#[test]
#[ignore = "daily"]
fn the_world_draw_paints_a_cat_with_its_variant_coat() {
    with_client_game(|game| {
        let kind = game.res.mob_types()["minecraft:cat"].clone();
        let cat = Mob::new(kind, 0.0);
        let ragdoll = game.world_variants().cat.lookup("minecraft:ragdoll");
        let mut synced = MobSyncedWork::for_mob(&cat, None);
        assert!(
            ragdoll.is_some_and(|v| synced.species_mut().is_some_and(|s| s.set_cat_variant(v))),
            "vanilla has the ragdoll coat"
        );
        assert!(
            synced
                .read()
                .species()
                .and_then(|s| s.cat_variant())
                .is_some(),
            "vanilla has the ragdoll coat"
        );
        game.with_here(|game, lp| {
            let data = HiddenLayersData {
                game,
                hidden_layers: StockLayerMask::EMPTY,
                lp,
            };
            assert_eq!(
                render::drawn_textures(&cat, synced.read(), &data)
                    .first()
                    .map(String::as_str),
                Some("entity/cat/cat_ragdoll")
            );
        });
    });
}
