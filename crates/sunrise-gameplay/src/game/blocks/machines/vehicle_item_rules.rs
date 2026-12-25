//! What a container entity lets the game move in and out of its slots
//! (`HopperBlockEntity.canPlaceItemInContainer` and `canTakeItemFromContainer`), as the entity
//! parts of its type answer. Vanilla's container entities refuse nothing. Every ask only reads:
//! the entity's items are lent out of it while they move, so the parts get them with the call.
use super::View;
use crate::game::ServerGame;
use crate::game::commands::entity_key_of;
use crate::game::native_item_places::vehicle_slots;
use crate::game::server_side::ServerTurn;
use mod_api::{EntityRef, HookId, InventoryView, ItemStackView};
use sunrise_core::geometry::Direction;
use sunrise_gameplay_common::game::api_values::{project_stack, stack_read_metadata};
use sunrise_gameplay_common::game::minecarts::CART_KEY_Y;
use sunrise_gameplay_common::game::native_entity_refs_common::store_kind_id;
use sunrise_items::items::ItemStack;

/// The entity whose lent slots `view` shows, if it shows one's.
pub(super) fn lent_entity(view: &View) -> Option<u32> {
    let (x, y, z) = view.first.0;
    (x == i32::MAX - 15 && y == CART_KEY_Y).then_some(z as u32)
}

impl ServerGame<'_> {
    /// Whether the container `view` shows admits `stack` into `slot` through `face`, as far as an
    /// entity's parts have a say: always for a block's container.
    pub(super) fn view_admits(
        &self,
        lp: &ServerTurn,
        view: &View,
        slot: usize,
        stack: &ItemStack,
        face: Option<Direction>,
    ) -> bool {
        if !mod_api::__private::has_scoped_hook(HookId::EntityCanPlaceItem) {
            return true;
        }
        let Some(entity) = lent_entity(view) else {
            return true;
        };
        let Ok(metadata) = stack_read_metadata(stack) else {
            return false;
        };
        let project = |metadata| project_stack(stack, metadata).ok();
        let stack = ItemStackView::resident(metadata, &project);
        self.ask_can_place(lp, entity, slot, stack, face)
    }

    /// Whether the container `view` shows lets the stack in `slot` out through `face`, as far as
    /// an entity's parts have a say: always for a block's container.
    pub(super) fn view_yields(
        &self,
        lp: &ServerTurn,
        view: &View,
        slot: usize,
        face: Direction,
    ) -> bool {
        !mod_api::__private::has_scoped_hook(HookId::EntityCanTakeItem)
            || lent_entity(view)
                .is_none_or(|entity| self.entity_can_take_item(lp, entity, slot, face))
    }

    /// `EntityPart::entity_can_place_item` of container entity `entity`: yes unless a part refuses.
    pub(in crate::game) fn entity_can_place_item(
        &self,
        lp: &ServerTurn,
        entity: u32,
        slot: usize,
        stack: &mod_api::ItemStack,
        face: Option<Direction>,
    ) -> bool {
        self.ask_can_place(lp, entity, slot, ItemStackView::from_stack(stack), face)
    }

    fn ask_can_place(
        &self,
        lp: &ServerTurn,
        entity: u32,
        slot: usize,
        stack: ItemStackView<'_>,
        face: Option<Direction>,
    ) -> bool {
        self.ask_item_rule(
            lp,
            entity,
            (HookId::EntityCanPlaceItem, "entity_can_place_item"),
            |entity, items, kind, allowed| {
                let call = mod_api::__private::EntityCanPlaceItemCall {
                    entity,
                    slot,
                    stack,
                    face,
                    items,
                    allowed,
                };
                self.native_entity_can_place_item(lp, call, kind);
            },
        )
    }

    /// `EntityPart::entity_can_take_item` of container entity `entity` for the stack in `slot`:
    /// yes unless a part refuses, and for an empty slot.
    pub(in crate::game) fn entity_can_take_item(
        &self,
        lp: &ServerTurn,
        entity: u32,
        slot: usize,
        face: Direction,
    ) -> bool {
        let held = vehicle_slots(lp, entity)
            .and_then(|slots| slots.get(slot))
            .and_then(Option::as_ref);
        let Some(held) = held else {
            return true;
        };
        let Ok(metadata) = stack_read_metadata(held) else {
            return false;
        };
        let project = |metadata| project_stack(held, metadata).ok();
        self.ask_item_rule(
            lp,
            entity,
            (HookId::EntityCanTakeItem, "entity_can_take_item"),
            |entity, items, kind, allowed| {
                let call = mod_api::__private::EntityCanTakeItemCall {
                    entity,
                    slot,
                    stack: ItemStackView::resident(metadata, &project),
                    face,
                    items,
                    allowed,
                };
                self.native_entity_can_take_item(lp, call, kind);
            },
        )
    }

    /// Lends `entity`'s slots to `ask` when a part of its type subscribes to `hook`: the answer,
    /// yes for none.
    fn ask_item_rule(
        &self,
        lp: &ServerTurn,
        entity: u32,
        (hook, name): (HookId, &'static str),
        ask: impl FnOnce(EntityRef, InventoryView<'_>, &str, &mut Option<bool>),
    ) -> bool {
        let store = &lp.common.lv.store;
        let Some(kind) = entity_key_of(store, entity)
            .and_then(|key| store.base(key))
            .and_then(|base| store_kind_id(base.kind))
            .filter(|kind| {
                mod_api::__private::has_scoped_hook(hook)
                    && mod_api::__private::entity_part_hooked(hook, name, kind)
            })
        else {
            return true;
        };
        let (Some(slots), Some(entity)) = (
            vehicle_slots(lp, entity),
            self.server_mint_entity(lp, entity),
        ) else {
            return true;
        };
        let stack_at = |slot: u32| slots.get(slot as usize)?.as_ref();
        let mut allowed = None;
        ask(
            entity,
            InventoryView::new(
                0..slots.len() as u32,
                &|slot| stack_read_metadata(stack_at(slot)?).ok(),
                &|slot, metadata| project_stack(stack_at(slot)?, metadata).ok(),
            ),
            kind,
            &mut allowed,
        );
        allowed.unwrap_or(true)
    }
}
