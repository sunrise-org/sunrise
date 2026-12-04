//! A player's collision exclusions for mods (#3717): boxes of its own level in which that level's
//! blocks don't stop it, as a portal in a wall needs. The server keeps them on the guest, and its
//! body takes them at each turn; a client keeps its own player's on the body it moves. Neither
//! side sends its set to the other: a mod sets both.
use super::commands::Target;
use mod_api::{CollisionExclusionsError, EntityRef};
use sunrise_gameplay_common::game::native_collision_exclusions::refused;
use sunrise_sim::lan::PlayerBodies;

impl crate::game::ServerGame<'_> {
    /// For a server mod: the player's collision exclusions, in place of the last ones (the
    /// guest's, which its moves are checked against, and its body's). Refused for a stale handle,
    /// an entity that isn't a player, and boxes the set refuses; the set there was stays.
    pub(in crate::game) fn entity_set_collision_exclusions(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        entity: EntityRef,
        boxes: &[[f64; 6]],
    ) -> Result<(), CollisionExclusionsError> {
        let conn = match self
            .native_entity_target(lp, entity)
            .ok_or(CollisionExclusionsError::Stale)?
        {
            Target::Guest(conn) => conn,
            Target::Player => self
                .server
                .players
                .actor_conn()
                .ok_or(CollisionExclusionsError::Stale)?,
            _ => return Err(CollisionExclusionsError::NotAPlayer),
        };
        let key = self
            .server
            .lan
            .as_ref()
            .and_then(|host| host.hub.guest(conn))
            .ok_or(CollisionExclusionsError::Stale)?
            .player;
        // During the guest's own turn its body is the game's player, and the record lends it.
        let mut players = crate::game::server_side::players::ServerPlayers::new(
            &mut self.server.players,
            &mut lp.common.pl,
            &mut lp.pl,
        );
        let mut parts = players
            .body_parts(key)
            .ok_or(CollisionExclusionsError::Stale)?;
        parts
            .presence
            .collision_exclusions
            .set(boxes)
            .map_err(refused)?;
        if let Some(body) = parts.body.motion_mut() {
            body.collision_exclusions
                .clone_from(&parts.presence.collision_exclusions);
        }
        Ok(())
    }
}

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt5 as _;
