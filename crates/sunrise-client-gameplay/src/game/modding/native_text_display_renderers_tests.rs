//! `register_entity_renderers` for text displays (#1296): a renderer registered for
//! `minecraft:text_display` resolves to its own slot; the route consults it after vanilla
//! visibility and culling, replacing the glyph and background draw.
use super::native_entity_renderers::{EntityRendererTable, RegisteredEntityRenderer};
use mod_api::{BlockEntityDrawContext, EntityRenderState, EntityRenderer};
use std::sync::Arc;

#[test]
fn a_text_display_registration_resolves_to_the_text_display_slot() {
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
        "minecraft:text_display".to_owned(),
        RegisteredEntityRenderer::new(Arc::new(Mark), None),
    )]);
    let (table, unknown) = EntityRendererTable::resolve(
        &registered,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| ["minecraft:text_display", "minecraft:block_display"].contains(&id),
    );
    assert!(table.text_display().is_some());
    assert_eq!(unknown, Vec::<String>::new());
}
