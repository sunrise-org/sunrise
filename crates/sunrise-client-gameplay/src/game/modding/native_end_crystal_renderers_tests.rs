//! `register_entity_renderers` for end crystals (#1296): a registration for
//! `minecraft:end_crystal` resolves to the end crystal slot.
use super::native_entity_renderers::{EntityRendererTable, RegisteredEntityRenderer};
use mod_api::{BlockEntityDrawContext, EntityRenderState, EntityRenderer};
use std::sync::Arc;

#[test]
fn an_end_crystal_registration_resolves_to_the_end_crystal_slot() {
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
        "minecraft:end_crystal".to_owned(),
        RegisteredEntityRenderer::new(Arc::new(Mark), None),
    )]);
    let (table, unknown) = EntityRendererTable::resolve(
        &registered,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| id == "minecraft:end_crystal",
    );
    assert!(table.end_crystal().is_some());
    assert_eq!(unknown, Vec::<String>::new());
}
