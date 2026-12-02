use super::super::entity::{Entity, with_entity};
use sunrise_core::geometry::Vec3;
use sunrise_game_data::scoreboard::teams_allow_damage;
use sunrise_gameplay_common::game::creatures::{KnownCause, pufferfish_player::PUFFER_FISH_STING};
use sunrise_protocol::packets::play::{Clientbound, GameEvent};
use sunrise_sim::mobs::Species;

impl crate::game::ServerGame<'_> {
    /// `Pufferfish.playerTouch`: accepted player damage, the sting game event, then poison with
    /// this fish as source.
    pub fn touch_pufferfish(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        if self.common.spectator(&lp.common) {
            return;
        }
        let Some(player) = lp
            .common
            .pl
            .player
            .as_ref()
            .filter(|p| !p.health.dead_or_dying())
        else {
            return;
        };
        let mut fish = lp
            .common
            .lv
            .entities
            .mobs
            .iter()
            .filter(|m| m.species() == Species::Pufferfish && m.alive() && m.extra.size > 0)
            .peekable();
        if fish.peek().is_none() {
            return;
        }
        let own = player.bounds();
        let vehicle = lp.common.pl.riding.and_then(|id| {
            self.entity_handles(&lp.common).find_map(
                |h| with_entity!(lp.common,h,e => (e.id()==id && !e.is_removed()).then(||e.bounds())),
            )
        });
        let query = vehicle.map_or_else(
            || own.inflate(Vec3::new(1.0, 0.5, 1.0)),
            |b| own.union_bounds(b).inflate(Vec3::new(1.0, 0.0, 1.0)),
        );
        let touching: Vec<_> = fish
            .filter(|m| {
                query.intersects(m.bounds())
                    && teams_allow_damage(self.mob_team_of(lp, m), self.player_team(lp))
            })
            .map(|m| {
                (
                    m.core.id,
                    m.extra.size,
                    [m.core.position.x, m.core.position.y, m.core.position.z],
                    self.mob_entity(lp, m),
                    m.silent,
                )
            })
            .collect();
        for (id, puff, at, source, silent) in touching {
            if !self.hurt_player_from(
                lp,
                (1 + puff) as f32,
                Some(at),
                "minecraft:mob_attack",
                KnownCause::Entity(id),
                false,
            ) {
                continue;
            }
            if !silent {
                self.puffer_fish_sting(lp);
            }
            let changes = lp.common.pl.potion_effects.changes;
            self.give_player_effect(lp, "minecraft:poison", 60 * puff, 0);
            if lp.common.pl.potion_effects.changes != changes {
                self.trigger_effects_changed_by(lp, Some(source));
            }
        }
    }
    /// `ServerPlayer.connection.send(ClientboundGameEventPacket(PUFFER_FISH_STING, 0.0F))`: the
    /// stung player's own client plays it (`ClientPacketListener.handleGameEvent`). A server has
    /// no player of its own, so the packet is the only way to reach it.
    pub(in crate::game) fn puffer_fish_sting(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        lp.pl.guest_packets.push(Clientbound::GameEvent(GameEvent {
            event: PUFFER_FISH_STING,
            param: 0.0,
        }));
    }
}

use sunrise_gameplay_common::game::scoreboard_common::CommonGameExt1 as _;
