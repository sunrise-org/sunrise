//! The player resolver: exact record lookups and the targets and views every player read and write goes through.
use crate::game::server_side::ServerTurn;
use crate::game::server_side::players::{Home, Member, ServerPlayers, ServerPlayersRef};
use crate::game::server_side::respawn_scope::ActorLock;
use crate::game::state_seam::PlayerId;
use sunrise_gameplay_common::game::Dim;
use sunrise_gameplay_common::game::transactions::{BodyGuard, LevelKey};
use sunrise_sim::lan::playerdata::ints_uuid;
use sunrise_sim::lan::track::ConnIncarnation;
use sunrise_sim::lan::{GuestRead, PlayerKey};

/// Where a record's boxes and body are now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) enum PlayerHome {
    Actor,
    Parked,
    /// Beneath `depth` open actions: 1 is directly under the actor.
    Suspended {
        depth: u32,
    },
    Console {
        leased: bool,
    },
    Departing,
}

/// The body incarnation a record has, and the level that body is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) struct LiveBody {
    pub guard: BodyGuard,
    pub level: LevelKey,
}

/// Where a record's player is, captured at resolution.
#[derive(Clone, Copy, Debug)]
pub(in crate::game) struct CapturedLocation {
    pub level: LevelKey,
    pub eye: [f64; 3],
}

/// Why a resolved record has no location.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) enum NoLocation {
    Departing,
    Bodyless,
}

/// One record resolved exactly: its key, its body if it has one, its connection and where it is.
#[derive(Clone, Copy, Debug)]
pub(in crate::game) struct PlayerTarget {
    pub key: PlayerKey,
    pub live: Option<LiveBody>,
    pub conn: Option<ConnIncarnation>,
    pub home: PlayerHome,
    pub location: Result<CapturedLocation, NoLocation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) enum PlayerRefusal {
    Stale,
    Gone,
    Client,
}

/// How a class (c) food write reaches a record (P-spec §6.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) enum FoodWrite {
    /// The record's boxes are in the turn: written in place.
    Direct,
    /// A resting record: the write runs as an action on its record.
    RecordAction,
    /// A suspended record: written through its body; `food_heard` publishes at that player's own S3.
    SuspendedBody,
}

/// A read view over one resolved record, the acting one through the turn boxes.
pub(in crate::game) struct PlayerView<'a> {
    pub target: PlayerTarget,
    pub records: ServerPlayersRef<'a>,
}

/// A write view over one resolved record; `food` is how a class (c) food write reaches it.
pub(in crate::game) struct PlayerViewMut<'a> {
    pub target: PlayerTarget,
    pub records: ServerPlayers<'a>,
    pub food: Option<FoodWrite>,
}

impl crate::game::ServerGame<'_> {
    /// The acting record and body (`players.actor()`, else the console's).
    pub(in crate::game) fn acting_record(&self, lp: &ServerTurn) -> (PlayerKey, BodyGuard) {
        let key = self.server.players.actor().unwrap_or(PlayerKey::CONSOLE);
        let body = PlayerId::acting(lp, self)
            .map_or_else(|| self.console_guard(), PlayerId::journal_guard);
        (key, body)
    }

    fn console_guard(&self) -> BodyGuard {
        BodyGuard::Console(self.common.resident_entities.local_player.join())
    }

    /// The body `key`'s record has now; none once the record or its row is gone.
    pub(in crate::game) fn record_body(&self, key: PlayerKey) -> Option<BodyGuard> {
        if key == PlayerKey::CONSOLE {
            return Some(self.console_guard());
        }
        let conn = self.server.players.identity(key)?.conn;
        let guest = self.server.lan.as_ref()?.hub.guest(conn)?;
        Some(PlayerId::guest(guest).journal_guard())
    }

    /// The record and current body behind a listed conn.
    pub(in crate::game) fn record_of_conn(&self, conn: u32) -> Option<(PlayerKey, BodyGuard)> {
        let guest = self.server.lan.as_ref()?.hub.guest(conn)?;
        Some((guest.player, PlayerId::guest(guest).journal_guard()))
    }

    /// The record behind a UUID: the actor's first, then the listed row in the turn's level, then any listed row.
    pub(in crate::game) fn record_of_uuid(&self, lp: &ServerTurn, uuid: u128) -> Option<PlayerKey> {
        let players = &self.server.players;
        if let Some(actor) = players.actor()
            && players.actor_uuid() == Some(uuid)
        {
            return Some(actor);
        }
        if let Some(guest) = self.native_player_holder(lp, uuid) {
            return Some(guest.player);
        }
        let local = self.common.level.player_uuid.map(ints_uuid);
        (local == Some(uuid)).then_some(PlayerKey::CONSOLE)
    }

    /// The record behind a UUID in the one pinned order: the actor, placed rows here, other placed rows, unplaced rows, then the console.
    pub(in crate::game) fn select_player_by_uuid(
        &self,
        lp: &ServerTurn,
        uuid: u128,
    ) -> Option<PlayerKey> {
        let players = &self.server.players;
        if let Some(actor) = players.actor()
            && players.actor_uuid() == Some(uuid)
        {
            return Some(actor);
        }
        if let Some(host) = self.server.lan.as_ref() {
            let here = lp.common.lv.dim().id();
            let rows = || {
                host.hub
                    .guests
                    .iter()
                    .filter(|g| g.uuid == uuid && players.identity(g.player).is_some())
            };
            let row = rows()
                .find(|g| g.placed && g.dimension == here)
                .or_else(|| rows().find(|g| g.placed))
                .or_else(|| rows().find(|g| !g.placed));
            if let Some(row) = row {
                return Some(row.player);
            }
        }
        let local = self.common.level.player_uuid.map(ints_uuid);
        (local == Some(uuid)).then_some(PlayerKey::CONSOLE)
    }

    /// The record `uuid` names, resolved; only genuine UUID-only APIs call this.
    pub(in crate::game) fn resolve_uuid(
        &self,
        lp: &ServerTurn,
        uuid: u128,
    ) -> Result<PlayerTarget, PlayerRefusal> {
        let key = self
            .select_player_by_uuid(lp, uuid)
            .ok_or(PlayerRefusal::Gone)?;
        self.resolve_player(lp, key)
    }

    /// The locked record while its body is still the one captured.
    pub(in crate::game) fn resolve_lock_target(
        &self,
        lp: &ServerTurn,
        lock: ActorLock,
    ) -> Result<PlayerTarget, PlayerRefusal> {
        let target = self.resolve_player(lp, lock.key)?;
        match target.live {
            Some(body) if body.guard == lock.body => Ok(target),
            _ => Err(PlayerRefusal::Stale),
        }
    }

    /// `key`'s record in every home, acting and suspended included.
    pub(in crate::game) fn resolve_player(
        &self,
        lp: &ServerTurn,
        key: PlayerKey,
    ) -> Result<PlayerTarget, PlayerRefusal> {
        if self.common.options.execution_role.is_client() {
            return Err(PlayerRefusal::Client);
        }
        let home = self.player_home(lp, key).ok_or(PlayerRefusal::Gone)?;
        let row = (key != PlayerKey::CONSOLE)
            .then(|| {
                let conn = self.server.players.identity(key)?.conn;
                self.server.lan.as_ref()?.hub.guest(conn)
            })
            .flatten();
        let conn = row.map(|row| row.incarnation());
        let in_turn = self.server.players.home(key) == Home::Turn;
        let present = if in_turn {
            lp.common.pl.player.is_some()
        } else if key == PlayerKey::CONSOLE {
            self.server
                .players
                .console()
                .is_some_and(|record| record.common.player.is_some())
        } else {
            row.and_then(|row| GuestRead::of(row, &self.server.players))
                .is_some_and(|read| read.body_present())
        };
        let dim = if in_turn {
            Some(lp.common.lv.dim())
        } else if key == PlayerKey::CONSOLE {
            self.server
                .players
                .suspension(Member::Console)
                .map(|suspension| suspension.level)
        } else {
            row.and_then(|row| Dim::try_from_id(&row.dimension))
        };
        let level = dim.and_then(|dim| {
            let instance = self.server.levels.0.level_instance(&lp.common.lv, dim)?;
            Some(LevelKey { dim, instance })
        });
        let live = match (present, level, self.record_body(key)) {
            (true, Some(level), Some(guard)) => Some(LiveBody { guard, level }),
            _ => None,
        };
        let eye = if in_turn {
            self.common.eye_position(&lp.common)
        } else {
            row.and_then(|row| GuestRead::of(row, &self.server.players))
                .map(|read| read.eye())
        };
        let location = match (home, live, eye) {
            (PlayerHome::Departing, ..) => Err(NoLocation::Departing),
            (_, Some(body), Some(eye)) => Ok(CapturedLocation {
                level: body.level,
                eye,
            }),
            _ => Err(NoLocation::Bodyless),
        };
        Ok(PlayerTarget {
            key,
            live,
            conn,
            home,
            location,
        })
    }

    fn player_home(&self, lp: &ServerTurn, key: PlayerKey) -> Option<PlayerHome> {
        let players = &self.server.players;
        players.header(key)?;
        let member = match key {
            PlayerKey::CONSOLE => Member::Console,
            key => Member::Player(key),
        };
        if let Some(at) = players.suspensions().position(|s| s.member == member) {
            return Some(PlayerHome::Suspended {
                depth: at as u32 + 1,
            });
        }
        if key == PlayerKey::CONSOLE {
            let leased = players.actor().is_none()
                && self.server.console_lease_depth > 0
                && lp.common.pl.player.is_some();
            return Some(PlayerHome::Console { leased });
        }
        Some(if players.actor() == Some(key) {
            PlayerHome::Actor
        } else if players.is_departing(key) {
            PlayerHome::Departing
        } else {
            PlayerHome::Parked
        })
    }

    /// A read view over `key`'s record wherever it lives.
    pub(in crate::game) fn view_player<'a>(
        &'a self,
        lp: &'a ServerTurn,
        key: PlayerKey,
    ) -> Result<PlayerView<'a>, PlayerRefusal> {
        let target = self.resolve_player(lp, key)?;
        Ok(PlayerView {
            target,
            records: ServerPlayersRef::new(&self.server.players, &lp.common.pl, &lp.pl),
        })
    }

    /// A write view over `key`'s record wherever it lives; a departing record takes no food write.
    pub(in crate::game) fn view_player_mut<'a>(
        &'a mut self,
        lp: &'a mut ServerTurn,
        key: PlayerKey,
    ) -> Result<PlayerViewMut<'a>, PlayerRefusal> {
        let target = self.resolve_player(lp, key)?;
        let food = match target.home {
            PlayerHome::Departing => None,
            PlayerHome::Suspended { .. } => Some(FoodWrite::SuspendedBody),
            _ if self.server.players.home(key) == Home::Turn => Some(FoodWrite::Direct),
            _ => Some(FoodWrite::RecordAction),
        };
        Ok(PlayerViewMut {
            target,
            records: ServerPlayers::new(&mut self.server.players, &mut lp.common.pl, &mut lp.pl),
            food,
        })
    }
}
