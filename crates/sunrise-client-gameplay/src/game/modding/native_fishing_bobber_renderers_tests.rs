//! `register_entity_renderers` for fishing bobbers (#1296): a renderer registered for
//! `minecraft:fishing_bobber` resolves to the bobber slot, and with none registered the slot stays
//! empty.
use super::native_entity_renderers::{EntityRendererTable, RegisteredEntityRenderer};
use mod_api::{BlockEntityDrawContext, EntityRenderState, EntityRenderer};
use std::sync::Arc;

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

fn resolve(
    registered: &std::collections::BTreeMap<String, RegisteredEntityRenderer>,
) -> EntityRendererTable {
    let catalog = sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap();
    let (table, unknown) =
        EntityRendererTable::resolve(registered, &[], &Default::default(), &catalog, |id| {
            ["minecraft:fishing_bobber", "minecraft:oak_boat"].contains(&id)
        });
    assert_eq!(unknown, Vec::<String>::new());
    table
}

#[test]
fn a_registered_fishing_bobber_resolves_to_its_slot() {
    let registered = std::collections::BTreeMap::from([(
        "minecraft:fishing_bobber".to_owned(),
        RegisteredEntityRenderer::new(Arc::new(Mark), None),
    )]);
    let table = resolve(&registered);
    assert!(table.fishing_bobber().is_some());

    let unregistered = std::collections::BTreeMap::new();
    let table = resolve(&unregistered);
    assert!(table.fishing_bobber().is_none());
}
