use super::entity_save_additional::{hears, own_field};
use mod_api::HookId;
use sunrise_core::nbt::{Compound, Tag};
use sunrise_sim::store::key::EntityKey;

impl crate::game::ServerGame<'_> {
    /// `Entity.readAdditionalSaveData` as the entity type's parts hear it. Server-side.
    pub(in crate::game) fn native_entity_load_additional(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        call: mod_api::__private::EntityLoadAdditionalCall<'_>,
        kind: &str,
    ) {
        self.fire_entity_load_additional(lp, call, kind);
    }

    /// Tells the parts of the live mod entity `key` that `saved` was loaded into it.
    pub(in crate::game) fn tell_entity_load_additional(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        key: EntityKey,
        saved: &Tag,
    ) {
        let Some((kind, engine)) = lp
            .common
            .lv
            .store
            .base(key)
            .and_then(|base| hears(HookId::EntityLoadAdditional, base.kind))
        else {
            return;
        };
        let Tag::Compound(saved) = saved else {
            return;
        };
        let own: Compound = saved
            .iter()
            .filter(|(name, _)| own_field(name, engine))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        let Some(entity) = self.saved_entity_ref(lp, key) else {
            return;
        };
        self.native_entity_load_additional(
            lp,
            mod_api::__private::EntityLoadAdditionalCall { entity, tag: &own },
            kind,
        );
    }
}
