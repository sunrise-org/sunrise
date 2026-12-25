//! The `entity_can_place_item` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// Whether `slot` of container entity `entity` (a minecart with slots, a chest boat) admits
    /// the offered `stack`: `Container.canPlaceItem`, and `WorldlyContainer.canPlaceItemThroughFace`
    /// through `face`. `Some(false)` refuses the slot; `Some(true)` and `None` keep vanilla's
    /// answer, which is yes. Slot and stack limits still apply.
    ///
    /// Asked slot by slot where the game itself moves items in
    /// (`HopperBlockEntity.canPlaceItemInContainer`): a hopper, dropper or crafter pushing through
    /// `face`, and with no `face` a hopper minecart pulling from the container above it or picking
    /// up a dropped item. Inserts through `ENTITY_AUTOMATION` ask with the side of the lookup.
    /// `Container.setItem` asks nothing, so `/item`, `ENTITY_ITEMS` and `ItemPlace` writes do not
    /// either. Menus use `menu_slot_rules` instead (`Slot.mayPlace`).
    ///
    /// This is a read-only query. `items` lends the entity's current slots: read them there and
    /// not through `host`, which sees no slots while the entity's items are being moved. A hopper
    /// minecart asks from inside its own tick, so `host` still reads its position and motion as
    /// they were before that tick. A stack the API cannot represent is refused.
    #[hook(
        target = "sunrise_gameplay::game::native_hooks::entity_items::ServerGame<'_>::native_entity_can_place_item",
        receiver = "read",
        dispatch = "api_carrier",
        side = "server",
        host = "read",
        contract = "replace",
        out = "allowed",
        scope = "entity",
        key = "entity",
        neoforge = "none (vanilla Container.canPlaceItem and WorldlyContainer.canPlaceItemThroughFace)"
    )]
    fn entity_can_place_item(
        entity: EntityRef,
        slot: usize,
        stack: ItemStackView<'_>,
        face: Option<Direction>,
        items: InventoryView<'_>,
        allowed: &mut Option<bool>,
    );
}
