//! The respawn's one owning scope (§3.2): vanilla order, one irreversible removal, placement on every path.
use super::level_life::LevelPin;
use super::levels::LevelId;
use super::levels::level_entry::LevelLocator;
use super::respawn_position::Respawn;
use super::server_travel::{SpawnAction, Trip};
use crate::game::ServerGame;
use crate::game::server_side::ServerTurn;
use crate::game::server_side::players::RetainedAttachments;
use sunrise_gameplay_common::game::transactions::{BodyGuard, LevelKey};
use sunrise_sim::lan::PlayerKey;

/// What a revalidation after a hook found changed; nothing was removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) enum StaleWhich {
    Actor,
    Source,
    Dest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) struct RespawnStale {
    pub(in crate::game) which: StaleWhich,
}

/// How a respawn ended once it passed revalidation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) enum RespawnOutcome {
    Placed,
    PlacedRaw,
    EndExit,
}

/// The player a trip or teleport acts on: the record and the exact body it had at capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) struct ActorLock {
    pub(in crate::game) key: PlayerKey,
    pub(in crate::game) body: BodyGuard,
}

/// The old player between the irreversible removal and its placement; never cloned.
pub(in crate::game) struct RemovedPlayer {
    pub(in crate::game) conn: u32,
    pub(in crate::game) to: Respawn,
    pub(in crate::game) was_death: bool,
    pub(in crate::game) copy: bool,
    pub(in crate::game) missing: bool,
    pub(in crate::game) attachments: Option<RetainedAttachments>,
}

pub(in crate::game) struct RespawnScope<'s, 'g> {
    game: &'s mut ServerGame<'g>,
    lp: &'s mut ServerTurn,
    dest: LevelPin,
    removed: Option<RemovedPlayer>,
}

impl ServerGame<'_> {
    /// The lock for the player on `conn` as it is now.
    pub(in crate::game) fn lock_actor(&self, conn: u32) -> Option<ActorLock> {
        let (key, body) = self.record_of_conn(conn)?;
        Some(ActorLock { key, body })
    }

    /// The connection of the locked player while its record and body are the ones captured.
    pub(in crate::game) fn resolve_lock(&self, lock: &ActorLock) -> Option<u32> {
        let conn = self.server.players.identity(lock.key)?.conn;
        let (key, body) = self.record_of_conn(conn)?;
        (key == lock.key && body == lock.body).then_some(conn)
    }

    /// Moves the old header's map and claim out for the removal and gives the header a fresh empty claim.
    fn retain_attachments(&mut self, actor: &ActorLock) -> Option<RetainedAttachments> {
        let players = &mut self.server.players;
        let current = players.header(actor.key)?.registration;
        let claim = match current {
            Some(claim) => claim,
            None => players.claim_attachments(actor.key, actor.body)?,
        };
        let mut map = std::mem::take(&mut players.header_mut(actor.key)?.attachments);
        map.retire();
        map.unbind_index();
        players.claim_attachments(actor.key, actor.body)?;
        Some(RetainedAttachments { claim, map })
    }

    /// Copies the retained original's eligible entries over the replacement's header map, retires the retained claim and hands back the original's map.
    pub(in crate::game) fn place_retained_attachments(
        &mut self,
        lp: &ServerTurn,
        removed: &mut RemovedPlayer,
        key: PlayerKey,
        uuid: u128,
    ) -> mod_api::Attachments {
        let Some(mut retained) = removed.attachments.take() else {
            return mod_api::Attachments::default();
        };
        let context = self.attachment_codec_context(lp);
        let Some(header) = self.server.players.header_mut(key) else {
            return std::mem::take(&mut *retained.map);
        };
        header.attachments.copy_clone_attachments_from(
            &retained.map,
            removed.was_death,
            context.as_ref(),
            mod_api::__private::registered_clone_attachment_policy,
            |owner, namespace, name, error| {
                mod_api::__private::report_attachment_clone_error(
                    mod_api::Holder::Player(uuid),
                    owner,
                    namespace,
                    name,
                    error,
                );
            },
        );
        std::mem::take(&mut *retained.map)
    }

    /// Why a respawn or teleport from `source` into `dest` is no longer what was captured, if it is not.
    pub(in crate::game) fn transit_stale(
        &self,
        lp: &ServerTurn,
        actor: &ActorLock,
        source: LevelId,
        dest: LevelId,
    ) -> Option<RespawnStale> {
        let which = if self.resolve_lock(actor).is_none() {
            StaleWhich::Actor
        } else if LevelKey::of(&lp.common.lv) != source.key {
            StaleWhich::Source
        } else if LevelLocator::check(&self.server.levels.0, lp, dest).is_err() {
            StaleWhich::Dest
        } else {
            return None;
        };
        Some(RespawnStale { which })
    }
}

impl<'s, 'g> RespawnScope<'s, 'g> {
    /// Inside `run_in_level(trip.departure)`: the hook, the pre-removal callbacks, revalidation, one removal, placement.
    pub(in crate::game) fn run(
        game: &'s mut ServerGame<'g>,
        lp: &'s mut ServerTurn,
        trip: &Trip,
        action: SpawnAction,
        found: Respawn,
    ) -> Result<RespawnOutcome, RespawnStale> {
        let Some(conn) = game.resolve_lock(trip.actor()) else {
            return Err(RespawnStale {
                which: StaleWhich::Actor,
            });
        };
        let (dest, was_death, to, copy) = match action {
            SpawnAction::Replace { was_death } => {
                let decision = game.respawn_position(lp, conn, found, trip.missing(), !was_death);
                let (to, copy) =
                    decision.map_or((found, trip.missing().is_none()), |d| (d.to, d.copy));
                let dest = if to.dim == trip.arrival().key.dim {
                    trip.arrival()
                } else {
                    LevelId::loaded(lp, game, to.dim).ok_or(RespawnStale {
                        which: StaleWhich::Dest,
                    })?
                };
                (dest, was_death, to, copy)
            }
            SpawnAction::EndExit => (trip.arrival(), false, found, false),
        };
        let entity = match action {
            SpawnAction::Replace { was_death } => {
                game.prepare_old_player_removal(lp, conn, was_death)
            }
            SpawnAction::EndExit => None,
        };
        if let Some(stale) = game.transit_stale(lp, trip.actor(), trip.departure(), dest) {
            log::warn!("respawn of connection {conn} went stale: {:?}", stale.which);
            return Err(stale);
        }
        let pin = game
            .server
            .levels
            .0
            .pin(lp, dest)
            .map_err(|_| RespawnStale {
                which: StaleWhich::Dest,
            })?;
        let mut scope = RespawnScope {
            game,
            lp,
            dest: pin,
            removed: None,
        };
        if matches!(action, SpawnAction::EndExit) {
            scope.game.apply_end_exit(scope.lp, trip, found);
            return Ok(RespawnOutcome::EndExit);
        }
        let attachments = scope.game.retain_attachments(trip.actor());
        let removed = RemovedPlayer {
            conn,
            to,
            was_death,
            copy,
            missing: trip.missing().is_some(),
            attachments,
        };
        scope
            .game
            .remove_record_raw(scope.lp, entity, removed, &mut scope.removed);
        let RespawnScope {
            game, lp, removed, ..
        } = &mut scope;
        let placed = game.run_in_level(lp, dest, |g, lp| {
            g.place_cloned_player(lp, removed.take().expect("removed once"));
        });
        match placed {
            Ok(()) => Ok(RespawnOutcome::Placed),
            Err(refused) => {
                log::error!("respawn placement was refused ({refused:?}); placing raw");
                Ok(RespawnOutcome::PlacedRaw)
            }
        }
    }
}

impl Drop for RespawnScope<'_, '_> {
    fn drop(&mut self) {
        if let Some(removed) = self.removed.take() {
            self.game
                .place_retained_raw(self.lp, removed, self.dest.key());
        }
    }
}
