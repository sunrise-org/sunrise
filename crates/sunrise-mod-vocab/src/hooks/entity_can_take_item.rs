//! The `entity_can_take_item` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// Whether the `stack` in `slot` of container entity `entity` (a minecart with slots, a chest
    /// boat) may leave through `face`: `Container.canTakeItem`, and
    /// `WorldlyContainer.canTakeItemThroughFace`. `Some(false)` keeps it there; `Some(true)` and
    /// `None` keep vanilla's answer, which is yes.
    ///
    /// Asked slot by slot where the game itself moves items out
    /// (`HopperBlockEntity.canTakeItemFromContainer`): a hopper or hopper minecart pulling through
    /// `Down`. Extracts through `ENTITY_AUTOMATION` ask with the side of the lookup; an extract
    /// with no side skips the rule, as `can_take_item_through_face` does. `/item`, `ENTITY_ITEMS`
    /// and `ItemPlace` writes ask nothing. Menus use `menu_slot_rules` instead (`Slot.mayPickup`).
    ///
    /// `items` and `host` answer as they do for [`EntityPart::entity_can_place_item`].
    #[hook(
        target = "sunrise_gameplay::game::native_hooks::entity_items::ServerGame<'_>::native_entity_can_take_item",
        receiver = "read",
        dispatch = "api_carrier",
        side = "server",
        host = "read",
        contract = "replace",
        out = "allowed",
        scope = "entity",
        key = "entity",
        neoforge = "none (vanilla Container.canTakeItem and WorldlyContainer.canTakeItemThroughFace)"
    )]
    fn entity_can_take_item(
        entity: EntityRef,
        slot: usize,
        stack: ItemStackView<'_>,
        face: Direction,
        items: InventoryView<'_>,
        allowed: &mut Option<bool>,
    );
}
