use super::{
    ServerGame,
    commands::execute::Source,
    server_side::levels::{LevelId, LevelResidence},
};
use mod_api::WorldEpoch;
use sunrise_gameplay_common::game::{Dim, lan_actions::TurnRefused};
use sunrise_level::{world::World, worldborder::WorldBorder};
use sunrise_sim::{
    join_seq::JoinSeq,
    lan::{bodies::PlayerBodyId, guest::Guest, guest_list::GuestList},
    ticket_levels::ChunkTickets,
};

impl LevelId {
    #[inline(always)]
    pub fn loaded(
        lp: &crate::game::server_side::ServerTurn,
        game: &ServerGame<'_>,
        dim: Dim,
    ) -> Option<Self> {
        if !game.server.levels.0.owns_turn(lp) {
            return None;
        }
        game.server.levels.0.locate_open(
            dim,
            game.common.native_lifecycle.epoch(),
            lp.common.lv.dim(),
        )
    }

    #[inline(always)]
    pub(super) fn residence(
        self,
        lp: &crate::game::server_side::ServerTurn,
        game: &ServerGame<'_>,
    ) -> Option<LevelResidence> {
        if !game.server.levels.0.owns_turn(lp) {
            return None;
        }
        game.server.levels.0.locate_exact(
            self,
            game.common.native_lifecycle.epoch(),
            lp.common.lv.dim(),
        )
    }

    #[inline(always)]
    fn current(self, lp: &crate::game::server_side::ServerTurn, game: &ServerGame<'_>) -> bool {
        self.residence(lp, game).is_some()
    }

    #[inline(always)]
    pub(super) fn restore_dimension(
        self,
        lp: &crate::game::server_side::ServerTurn,
        game: &ServerGame<'_>,
        legacy: Dim,
    ) -> Dim {
        if self.current(lp, game) {
            self.dim
        } else {
            legacy
        }
    }

    #[inline(always)]
    pub(super) fn view<'a>(
        self,
        lp: &'a crate::game::server_side::ServerTurn,
        game: &'a ServerGame<'_>,
    ) -> Option<LevelView<'a>> {
        matches!(self.residence(lp, game), Some(LevelResidence::Installed))
            .then(|| LevelView::active(lp, game))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlayerId {
    Owner(Option<WorldEpoch>, JoinSeq),
    Guest(PlayerBodyId),
}

impl PlayerId {
    #[inline(always)]
    pub(super) fn guest(guest: &Guest) -> Self {
        Self::Guest(PlayerBodyId::of(guest))
    }

    #[inline(always)]
    pub(super) fn acting(
        lp: &crate::game::server_side::ServerTurn,
        game: &ServerGame<'_>,
    ) -> Option<Self> {
        if let Some(conn) = lp.pl.lan_acting {
            return game.server.lan.as_ref()?.hub.guest(conn).map(Self::guest);
        }
        lp.common.pl.player.as_ref()?;
        Some(Self::Owner(
            game.common.native_lifecycle.epoch(),
            game.common.resident_entities.local_player.join(),
        ))
    }

    #[inline(always)]
    fn live_slot(self, guests: &GuestList) -> Option<usize> {
        let Self::Guest(body) = self else {
            return None;
        };
        let index = guests.body_index(body)?;
        let guest = guests.get(index)?;
        let live = if guest.is_fake() {
            !guest.disconnect_pending && guest.left_reason.is_empty()
        } else {
            guest.play_connection_open()
        };
        live.then_some(index)
    }

    #[cfg(test)]
    #[inline(always)]
    fn view_at<'a>(self, game: &'a ServerGame<'_>, index: usize) -> Option<PlayerView<'a>> {
        let guests = &game.server.lan.as_ref()?.hub.guests;
        (self.live_slot(guests)? == index).then(|| PlayerView {
            guest: &guests[index],
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ActorInLevel {
    pub(super) player: PlayerId,
    pub(super) level: LevelId,
}

impl ActorInLevel {
    #[inline(always)]
    fn live_slot(
        self,
        lp: &crate::game::server_side::ServerTurn,
        game: &ServerGame<'_>,
    ) -> Option<usize> {
        self.level.view(lp, game)?;
        let guests = &game.server.lan.as_ref()?.hub.guests;
        let index = self.player.live_slot(guests)?;
        (guests[index].dimension == self.level.dim.id()).then_some(index)
    }

    #[cfg(test)]
    #[inline(always)]
    fn view_at<'a>(
        self,
        lp: &crate::game::server_side::ServerTurn,
        game: &'a ServerGame<'_>,
        index: usize,
    ) -> Option<PlayerView<'a>> {
        (self.live_slot(lp, game)? == index).then_some(())?;
        self.player.view_at(game, index)
    }

    #[inline(always)]
    pub(super) fn resume_connection(
        self,
        lp: &crate::game::server_side::ServerTurn,
        game: &ServerGame<'_>,
        legacy: u32,
    ) -> u32 {
        let slot = self.live_slot(lp, game);
        #[cfg(test)]
        tests::record_resume(self, slot.is_some());
        slot.and_then(|index| {
            let conn = game.server.lan.as_ref()?.hub.guests[index].conn;
            (conn == legacy).then_some(conn)
        })
        .unwrap_or(legacy)
    }

    #[inline(always)]
    pub(super) fn resume_slot(
        self,
        lp: &crate::game::server_side::ServerTurn,
        game: &ServerGame<'_>,
        legacy: usize,
    ) -> usize {
        // A row change still takes the parent adapter's slot and outcome.
        let slot = self.live_slot(lp, game).filter(|&slot| slot == legacy);
        #[cfg(test)]
        tests::record_resume(self, slot.is_some());
        slot.unwrap_or(legacy)
    }

    #[inline(always)]
    pub(super) fn resume_transfer_slot(
        self,
        lp: &crate::game::server_side::ServerTurn,
        game: &ServerGame<'_>,
        source: Option<LevelId>,
        legacy: usize,
    ) -> usize {
        let slot = self.level.view(lp, game).and_then(|_| {
            let source = source.filter(|level| level.current(lp, game))?;
            let guests = &game.server.lan.as_ref()?.hub.guests;
            let slot = self.player.live_slot(guests)?;
            (slot == legacy && guests[slot].dimension == source.dim.id()).then_some(slot)
        });
        slot.unwrap_or(legacy)
    }

    #[inline(always)]
    pub(super) fn resume_level<'a>(
        self,
        lp: &'a crate::game::server_side::ServerTurn,
        game: &'a ServerGame<'_>,
    ) -> LevelView<'a> {
        let slot = self.live_slot(lp, game);
        #[cfg(test)]
        tests::record_resume(self, slot.is_some());
        LevelView::resume(lp, game, slot.map(|_| self.level))
    }

    #[inline(always)]
    pub(super) fn with_guest<'g, R>(
        self,
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut ServerGame<'g>,
        legacy: usize,
        conn: u32,
        f: impl FnOnce(&mut ServerGame<'g>, &mut crate::game::server_side::ServerTurn) -> R,
    ) -> Result<R, TurnRefused> {
        let slot = self.resume_slot(lp, game, legacy);
        game.as_player_at(lp, slot, conn, f)
    }
}

pub(super) enum CommandOrigin<'a> {
    Function(&'a str),
    Block((i32, i32, i32), Dim),
    Cart(u32),
    Player(Option<PlayerId>),
    Console,
}

impl<'a> CommandOrigin<'a> {
    #[inline(always)]
    pub(super) fn read(
        lp: &crate::game::server_side::ServerTurn,
        game: &'a ServerGame<'_>,
        source: &Source,
    ) -> Self {
        if let Some(id) = game.server.exec.0.functions.last() {
            Self::Function(id)
        } else if let Some(pos) = source.block {
            Self::Block(pos, source.origin_dimension)
        } else if let Some(id) = source.cart {
            Self::Cart(id)
        } else if source.origin_player {
            Self::Player(PlayerId::acting(lp, game))
        } else {
            Self::Console
        }
    }
}

#[inline(always)]
pub(super) fn active_views<'a>(
    lp: &'a crate::game::server_side::ServerTurn,
    game: &'a ServerGame<'_>,
    level: Option<LevelId>,
    index: usize,
) -> Option<(LevelView<'a>, PlayerView<'a>)> {
    let guests = &game.server.lan.as_ref()?.hub.guests;
    Some((
        LevelView::resume(lp, game, level),
        PlayerView {
            guest: &guests[index],
        },
    ))
}

pub(super) struct LevelView<'a> {
    world: &'a World,
    border: &'a WorldBorder,
}

impl<'a> LevelView<'a> {
    #[inline(always)]
    pub(super) fn active(
        lp: &'a crate::game::server_side::ServerTurn,
        _game: &'a ServerGame<'_>,
    ) -> Self {
        Self {
            world: &lp.common.lv.world,
            border: &lp.common.lv.border,
        }
    }

    #[inline(always)]
    pub(super) fn resume(
        lp: &'a crate::game::server_side::ServerTurn,
        game: &'a ServerGame<'_>,
        level: Option<LevelId>,
    ) -> Self {
        level
            .and_then(|id| id.view(lp, game))
            .unwrap_or_else(|| Self::active(lp, game))
    }

    #[inline(always)]
    pub(super) fn world(&self) -> &'a World {
        self.world
    }

    #[inline(always)]
    pub(super) fn build_limits(&self) -> (i32, i32) {
        (self.world.shape.min_y, self.world.shape.max_y() - 1)
    }

    #[inline(always)]
    pub(super) fn contains(&self, x: f64, z: f64) -> bool {
        self.border.contains(x, z)
    }
}

pub(super) struct LevelWrite<'a> {
    tickets: &'a mut ChunkTickets,
}

impl<'a> LevelWrite<'a> {
    #[inline(always)]
    pub(super) fn resolve(
        lp: &'a mut crate::game::server_side::ServerTurn,
        game: &'a mut ServerGame<'_>,
        level: LevelId,
    ) -> Option<Self> {
        let tickets = match level.residence(lp, game)? {
            LevelResidence::Installed => &mut lp.lv.chunk_ticking.tickets,
            LevelResidence::Parked(dim) => {
                &mut game
                    .server
                    .levels
                    .0
                    .parked_mut(dim)?
                    .server
                    .chunk_ticking
                    .tickets
            }
        };
        Some(Self { tickets })
    }

    #[inline(always)]
    pub(super) fn add_portal(&mut self, chunk: (i32, i32)) {
        self.tickets.add_portal(chunk);
    }
}

pub(super) struct EntitiesWrite<'a> {
    pub(super) entities: &'a mut sunrise_gameplay_common::game::entity_store::EntityStore,
}

impl<'a> EntitiesWrite<'a> {
    #[inline(always)]
    pub(super) fn resolve(
        lp: &'a mut crate::game::server_side::ServerTurn,
        game: &'a mut ServerGame<'_>,
        level: LevelId,
    ) -> Option<Self> {
        let entities = match level.residence(lp, game)? {
            LevelResidence::Installed => &mut lp.common.lv.entities,
            LevelResidence::Parked(dim) => &mut game.server.levels.0.parked_mut(dim)?.lv.entities,
        };
        Some(Self { entities })
    }
}

pub(super) struct PlayerView<'a> {
    pub(super) guest: &'a Guest,
}

pub(super) struct PlayerWrite<'a> {
    pub(super) guest: &'a mut Guest,
}

impl PlayerWrite<'_> {
    #[inline(always)]
    pub(super) fn update<R>(
        guests: &mut GuestList,
        slot: usize,
        f: impl FnOnce(PlayerWrite<'_>) -> R,
    ) -> R {
        guests.update(slot, |guest| f(PlayerWrite { guest }))
    }
}

#[cfg(test)]
#[path = "state_seam/tests.rs"]
pub(super) mod tests;
