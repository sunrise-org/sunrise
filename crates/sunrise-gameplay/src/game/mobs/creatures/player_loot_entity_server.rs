use super::to_loot;

impl crate::game::ServerGame<'_> {
    /// The acting player as `INTERACTING_ENTITY`: [`Self::killer_loot_entity`]
    /// with the fire and vehicle state the loot predicates test.
    pub(in crate::game) fn interacting_loot_entity(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> sunrise_world::loot::LootEntity {
        let mut entity = self.killer_loot_entity(lp, None);
        entity.on_fire = lp
            .common
            .pl
            .player
            .as_ref()
            .is_some_and(|p| sunrise_sim::motion::PlayerMotion::is_on_fire(p));
        entity.vehicle = lp
            .common
            .pl
            .riding
            .and_then(|id| self.vehicle_loot_entity(lp, id))
            .map(Box::new);
        entity
    }
    /// The vehicle `id` (`Entity.getVehicle`) as loot predicates read it.
    pub(in crate::game) fn vehicle_loot_entity(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
    ) -> Option<sunrise_world::loot::LootEntity> {
        use sunrise_world::loot::LootEntity;
        if let Some(mob) = lp
            .common
            .lv
            .entities
            .mobs
            .iter()
            .find(|mob| mob.core.id == id)
        {
            let vehicle = mob
                .extra
                .mount
                .and_then(|mount| self.vehicle_loot_entity(lp, mount));
            return Some(sunrise_sim::mobs::drops::loot_entity_with_variants(
                mob,
                vehicle,
                Some(self.world_variants()),
            ));
        }
        if let Some(boat) = lp
            .common
            .lv
            .entities
            .boats
            .iter()
            .find(|boat| boat.core.id == id)
        {
            return Some(LootEntity {
                kind: boat.entity_type(),
                on_fire: boat.fire_ticks > 0,
                ..LootEntity::default()
            });
        }
        lp.common
            .lv
            .entities
            .carts
            .iter()
            .find(|cart| cart.core.id == id)
            .map(|cart| LootEntity {
                kind: cart.kind.id().into(),
                ..LootEntity::default()
            })
    }
    /// `Player.getLuck`: the luck attribute (the Luck and Bad Luck effects).
    pub(in crate::game) fn acting_luck(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> f32 {
        lp.common
            .pl
            .player
            .as_mut()
            .and_then(|p| p.attribute("minecraft:luck").ok())
            .unwrap_or(0.0) as f32
    }
    /// The killing player as a loot entity: their worn and held items, read
    /// from the guest who struck the last blow when a server's player did
    /// (on the server thread that is every player, the window's too), so
    /// Looting on their weapon counts.
    pub(in crate::game) fn killer_loot_entity(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        guest: Option<u32>,
    ) -> sunrise_world::loot::LootEntity {
        let capture_nbt = self
            .server
            .server_loot
            .0
            .get()
            .is_some_and(|data| data.copies_entity_nbt());
        let own = |g: &mut Self, lp: &mut crate::game::server_side::ServerTurn| {
            let mut e = sunrise_world::loot::LootEntity::new("minecraft:player");
            let slots = [
                ("mainhand", g.stack_in(&lp.common, lp.common.pl.selected)),
                (
                    "offhand",
                    g.stack_in(&lp.common, crate::game::shield::OFFHAND_SLOT),
                ),
                ("head", lp.common.pl.armor[0].as_ref()),
                ("chest", lp.common.pl.armor[1].as_ref()),
                ("legs", lp.common.pl.armor[2].as_ref()),
                ("feet", lp.common.pl.armor[3].as_ref()),
            ];
            for (slot, stack) in slots {
                if let Some(stack) = stack {
                    e.equipment.push((slot.into(), to_loot(stack)));
                }
            }
            if capture_nbt {
                e.nbt = g
                    .command_target_nbt(lp, crate::game::commands::Target::Player)
                    .map(std::sync::Arc::new);
            }
            e
        };
        if let Some(conn) = guest.filter(|_| self.server.players.actor_conn().is_none())
            && let Some(entity) = self.as_player(lp, conn, |g, lp| own(g, lp))
        {
            return entity;
        }
        own(self, lp)
    }
}
