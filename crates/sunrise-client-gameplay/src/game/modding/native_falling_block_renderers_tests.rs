//! `register_entity_renderers` for falling blocks (#1296): a renderer registered for
//! `minecraft:falling_block` resolves to its own slot; the route consults it only after vanilla
//! visibility checks, replacing the baked model and its tint/offset finishing.
use super::native_entity_renderers::{EntityRendererTable, RegisteredEntityRenderer};
use mod_api::{BlockEntityDrawContext, EntityRenderState, EntityRenderer};
use std::sync::Arc;

#[test]
fn a_falling_block_registration_resolves_to_the_falling_block_slot() {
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
    let registered = std::collections::BTreeMap::from([(
        "minecraft:falling_block".to_owned(),
        RegisteredEntityRenderer::new(Arc::new(Mark), None),
    )]);
    let (table, unknown) = EntityRendererTable::resolve(
        &registered,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| ["minecraft:falling_block", "minecraft:oak_boat"].contains(&id),
    );
    assert!(table.falling_block().is_some());
    assert_eq!(unknown, Vec::<String>::new());
}
