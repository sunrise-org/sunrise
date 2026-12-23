//! `register_entity_renderers` for block and item displays (#1296): renderers registered for
//! `minecraft:block_display` and `minecraft:item_display` resolve to their own slots; the route
//! consults them after vanilla visibility and the first render state, replacing the block model
//! or item and its translucent finishing.
use super::native_entity_renderers::{EntityRendererTable, RegisteredEntityRenderer};
use mod_api::{BlockEntityDrawContext, EntityRenderState, EntityRenderer};
use std::sync::Arc;

#[test]
fn a_block_and_item_display_registration_resolves_to_its_own_slot() {
    struct Mark;
    impl EntityRenderer for Mark {
        fn submit(
            &self,
            _: &EntityRenderState,
            _: &mut dyn BlockEntityDrawContext,
        ) -> Result<(), String> {
            Ok(())
        }
    }
    let registered = std::collections::BTreeMap::from([
        (
            "minecraft:block_display".to_owned(),
            RegisteredEntityRenderer::new(Arc::new(Mark), None),
        ),
        (
            "minecraft:item_display".to_owned(),
            RegisteredEntityRenderer::new(Arc::new(Mark), None),
        ),
    ]);
    let (table, unknown) = EntityRendererTable::resolve(
        &registered,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| {
            [
                "minecraft:block_display",
                "minecraft:item_display",
                "minecraft:text_display",
            ]
            .contains(&id)
        },
    );
    assert!(table.block_item_display(true).is_some());
    assert!(table.block_item_display(false).is_some());
    assert_eq!(unknown, Vec::<String>::new());

    let only_block = std::collections::BTreeMap::from([(
        "minecraft:block_display".to_owned(),
        RegisteredEntityRenderer::new(Arc::new(Mark), None),
    )]);
    let (table, unknown) = EntityRendererTable::resolve(
        &only_block,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| id == "minecraft:block_display",
    );
    assert!(table.block_item_display(true).is_some());
    assert!(table.block_item_display(false).is_none());
    assert_eq!(unknown, Vec::<String>::new());
}
