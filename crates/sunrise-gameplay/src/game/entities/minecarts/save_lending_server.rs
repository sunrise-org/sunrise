use super::*;

impl crate::game::ServerGame<'_> {
    /// `MinecartTNT.explode`: with explosions disabled, only a primed cart is
    /// discarded. An unprimed cart survives, including its current tick.
    pub fn explode_cart(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        c: &mut Minecart,
        speed_sqr: f64,
    ) -> bool {
        let explodes = self
            .common
            .ui
            .rules
            .bool_at(sunrise_game_data::gamerules::vanilla::TNT_EXPLODES);
        if !explodes && c.fuse < 0 {
            return false;
        }
        let target = super::super::commands::Target::Cart(c.core.id);
        if lp.common.lv.persist.destroying_vehicles.contains(&target) {
            return true;
        }
        let power = if explodes {
            let speed = speed_sqr.sqrt().min(5.0);
            (f64::from(c.explosion_power)
                + f64::from(c.explosion_speed_factor) * c.random.next_double() * 1.5 * speed)
                as f32
        } else {
            0.0
        };
        let at = [c.core.position.x, c.core.position.y, c.core.position.z];
        // Publish the entire tick state, including the random draw, before
        // dismount hooks run. store_back transfers the resident owner's
        // attachment lifetime to the replacement; removing that owner later
        // also preserves any changes made by the hooks.
        if let Some(i) = lp
            .common
            .lv
            .entities
            .carts
            .iter()
            .position(|x| x.core.id == c.core.id)
            && !self.common.store_cart_back(&mut lp.common, i, c.clone())
        {
            return true;
        }
        // The cart is the explosion's source: it is gone before the blast
        // looks for entities, so it can't hit itself.
        let silent = explodes && self.entity_silent(lp, c.core.id);
        if self
            .with_destroying_vehicle(lp, target, |game, lp| {
                if lp
                    .common
                    .lv
                    .entities
                    .carts
                    .iter()
                    .any(|x| x.core.id == c.core.id && x.core.join == c.core.join)
                {
                    game.release_vehicle_container(&mut lp.common, c.core.id);
                }
                if let Some(i) = lp
                    .common
                    .lv
                    .entities
                    .carts
                    .iter()
                    .position(|x| x.core.id == c.core.id && x.core.join == c.core.join)
                {
                    let removed = lp.common.lv.entities.carts.remove(i);
                    crate::game::record_departure!(
                        lp.common.lv.dim(),
                        removed.core.id,
                        removed.kind.id(),
                        Some("killed")
                    );
                    game.retain_removed_vehicle(
                        lp,
                        c.core.id,
                        sunrise_gameplay_common::game::entity_memory::RemovedVehicle::Cart(removed),
                    );
                }
            })
            .is_none()
        {
            return true;
        }
        if !explodes {
            return true;
        }
        // ExplosionInteraction.TNT: the tnt_explosion_drop_decay rule.
        let interaction =
            self.destroy_type(sunrise_game_data::gamerules::vanilla::TNT_EXPLOSION_DROP_DECAY);
        // MinecartTNT.isPrimed (fuse > -1): a cart that ran into a wall or
        // fell unprimed blows rails up like any blast.
        lp.pl.combat.0.rail_proof_blast = c.fuse >= 0;
        lp.pl.combat.0.explosion_in_water = self.bounds_in_water(lp, c.bounds());
        lp.pl.combat.0.explosion_direct = Some((c.core.id, "minecraft:tnt_minecart"));
        let _ = self.with_hive_emptying_blast(lp, |g, lp| {
            g.server_explode_from(
                lp,
                at,
                power,
                interaction,
                false,
                super::super::explosion::ExplosionSource::default()
                    .with_silence(silent)
                    .with_entity(
                        c.core.id,
                        "minecraft:tnt_minecart",
                        sunrise_sim::health::DirectEntity::Other,
                    ),
            )
        });
        lp.pl.combat.0.explosion_direct = None;
        lp.pl.combat.0.explosion_in_water = false;
        lp.pl.combat.0.rail_proof_blast = false;
        true
    }
}
