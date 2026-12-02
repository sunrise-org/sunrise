//! Accepted melee hits on special targets and their shared attacker tail.
use super::{dragon::Hurt, *};
use crate::game::server_side::minecarts_server::CartHit;
use sunrise_sim::mobs::DamageKind;

impl crate::game::ServerGame<'_> {
    /// Player.attack's cost after an accepted special-entity hurt. Hanging
    /// decorations consume their hit in skipAttackInteraction, before this tail.
    pub(in crate::game::server_side) fn special_attack_exhaustion(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        if let Some(player) = lp.common.pl.player.as_mut() {
            player.cause_food_exhaustion(0.1);
        }
    }
    /// The attacker's side of Player.causeExtraKnockback, including when the
    /// accepted target was removed by its hurt implementation.
    pub(in crate::game::server_side) fn special_attack_slowdown(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        knockback: f32,
    ) {
        if knockback > 0.0 {
            self.common.attacker_slowdown(&mut lp.common);
        }
    }

    pub(in crate::game::server_side) fn attack_dragon(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> bool {
        let Some((id, d)) = self.dragon_hit(lp) else {
            return false;
        };
        if !self.before_block(lp, d) || self.mob_hit(lp).is_some_and(|m| m.1 < d) {
            return false;
        }
        // A dragon part is no LivingEntity: `canCriticalAttack` is false.
        let (amount, scale, _, _) = self.melee_damage(
            lp,
            "minecraft:ender_dragon",
            false,
            lp.common
                .lv
                .entities
                .dragon
                .as_ref()
                .map(|dragon| dragon.id),
        );
        self.swing_arm(lp);
        // The part's box.
        let area = self
            .common
            .special_targets(&lp.common)
            .into_iter()
            .find(|(part, _)| *part == id)
            .map(|(_, b)| b);
        // The sweep and the sounds read the charge, which the hit then spends.
        let sweep = self.sweep_before_hit(lp, "minecraft:ender_dragon", false);
        let hurt = self.hit_special(lp, id, amount, true, DamageKind::PlayerAttack, None);
        if let (Some(area), Hurt::Landed { .. }) = (area, hurt) {
            let (knockback, _) = self.extra_knockback(
                lp,
                "minecraft:ender_dragon",
                lp.common
                    .lv
                    .entities
                    .dragon
                    .as_ref()
                    .map_or(0, |dragon| dragon.id),
                scale,
                None,
            );
            self.attack_effects(
                lp,
                area,
                sweep,
                None,
                false,
                super::mace::Spared::Nothing,
                None,
            );
            self.remember_player_target(lp, None);
            self.post_attack_dragon_burst(lp);
            self.special_attack_slowdown(lp, knockback);
            self.special_attack_exhaustion(lp);
        }
        lp.pl.attack_ticks = 0;
        true
    }
    /// `VehicleEntity.hurtServer` from the player's attack.
    pub(in crate::game::server_side) fn attack_cart(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> bool {
        let Some((i, d)) = self.cart_hit(lp) else {
            return false;
        };
        if !self.before_block(lp, d) || self.mob_hit(lp).is_some_and(|m| m.1 < d) {
            return false;
        }
        let burning = self
            .common
            .held(&lp.common)
            .is_some_and(|s| s.enchantment_level("minecraft:fire_aspect") > 0);
        let area = lp.common.lv.entities.carts[i].bounds();
        // Player.attack's full damage against the cart's entity type.
        let id = lp.common.lv.entities.carts[i].core.id as i32;
        let kind = lp.common.lv.entities.carts[i].kind.id();
        let (damage, scale, _, magic) = self.melee_damage(lp, kind, false, Some(id as u32));
        let sweep = self.sweep_before_hit(lp, kind, false);
        let attacker = self.own_entity_id(lp);
        let source = sunrise_sim::health::HurtSource {
            damage_type: "minecraft:player_attack",
            causing: attacker,
            direct: attacker,
            position: None,
            direct_type: None,
        };
        let vanilla = self.saved_refuses_damage(
            lp,
            id as u32,
            "minecraft:player_attack",
            lp.common.pl.creative,
        );
        if !crate::game::entity_server::damage_level_of!(lp;
            self,
            lp.pl.combat.0.attack(),
            no_push,
            None
        )
        .invulnerability_check(
            sunrise_sim::health::Hurting::Entity(id, kind, source),
            vanilla,
        ) && self.hurt_cart_result(
            lp,
            i,
            damage,
            lp.common.pl.creative,
            burning,
            CartHit::player(),
        ) && damage > 0.0
        {
            let (knockback, _) =
                self.extra_knockback(lp, kind, id as u32, scale, Some("minecraft:player_attack"));
            self.special_attack_slowdown(lp, knockback);
            self.remember_player_target(lp, None);
            self.special_attack_exhaustion(lp);
        }
        self.vehicle_attack_sounds(lp, area, sweep, magic.then_some(id));
        // Player.onAttack: the hit starts the attack strength again.
        lp.pl.attack_ticks = 0;
        self.swing_arm(lp);
        true
    }
}

use sunrise_gameplay_common::game::pick_ray::PickRayGameExt1 as _;

use sunrise_gameplay_common::game::player_identity::PlayerIdentityGameExt1 as _;
