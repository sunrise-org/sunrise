//! The general rows' own tick, run by the unified entity walk (`ordered_tick.rs`) after its `baseTick`.

use crate::game::ServerGame;
use mod_api::{EntityId, EntityRef, Incarnation};
use sunrise_gameplay_common::game::{
    general::general_type_catalog, transactions::TransactionsGameExt as _,
};
use sunrise_sim::store::key::EntityKey;

impl ServerGame<'_> {
    /// One general row's turn after `baseTick`: its type's subscribed tick behavior, contained in a transaction.
    pub fn tick_general_body(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
    ) -> sunrise_game_data::Result<()> {
        if !mod_api::__private::has_part_hook(mod_api::HookId::GeneralEntityTick) {
            return Ok(());
        }
        let (Some(row), Some(base)) = (
            lp.common.lv.bodies.general.get(key),
            lp.common.lv.store.base(key).filter(|b| !b.is_removed()),
        ) else {
            return Ok(());
        };
        let (slot, id) = (row.type_slot, base.id);
        let Some(epoch) = self.common.native_lifecycle.epoch() else {
            return Ok(());
        };
        let kind = general_type_catalog().key(slot);
        if !mod_api::__private::entity_part_hooked(
            mod_api::HookId::GeneralEntityTick,
            "general_entity_tick",
            kind,
        ) {
            return Ok(());
        }
        let kind_key = mod_api::__private::resolved_entity_type_key(kind);
        self.dispatch_general_tick(lp, kind, kind_key, epoch, id);
        Ok(())
    }

    /// One row's subscribed behavior, contained: a panic aborts the row's writes without unbalancing the walk.
    fn dispatch_general_tick(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        kind: &str,
        kind_key: Option<mod_api::EntityTypeKey>,
        epoch: mod_api::WorldEpoch,
        id: EntityId,
    ) {
        let failures = mod_api::runtime::isolated_failures();
        let _ = self.storage_transaction(lp, |game, lp, _| {
            game.tick_general_row_scoped(
                lp,
                kind,
                kind_key,
                EntityRef::new(epoch, id, Incarnation::ENTITY),
            );
            if mod_api::runtime::isolated_failures() == failures {
                Ok(())
            } else {
                Err(())
            }
        });
    }
}
