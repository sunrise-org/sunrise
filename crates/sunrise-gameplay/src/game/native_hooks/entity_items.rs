use super::*;

/// Server-side native hook points for the item rules of container entities.
impl crate::game::ServerGame<'_> {
    /// `HopperBlockEntity.canPlaceItemInContainer` as the entity's parts answer it. Server-side.
    pub(in crate::game) fn native_entity_can_place_item(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        call: mod_api::__private::EntityCanPlaceItemCall<'_>,
        entity_kind: &str,
    ) {
        self.fire_entity_can_place_item(lp, call, entity_kind);
    }

    /// `HopperBlockEntity.canTakeItemFromContainer` as the entity's parts answer it. Server-side.
    pub(in crate::game) fn native_entity_can_take_item(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        call: mod_api::__private::EntityCanTakeItemCall<'_>,
        entity_kind: &str,
    ) {
        self.fire_entity_can_take_item(lp, call, entity_kind);
    }
}
