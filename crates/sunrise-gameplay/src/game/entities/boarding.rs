//! A player's `Entity.boardingCooldown` is always 0: `Player.removeVehicle`
//! zeroes the 60 ticks `Entity.removePassenger` just set (#11158), so
//! `Entity.canRide` only asks that the player is not sneaking, which each
//! vehicle's interaction checks. Mobs keep theirs in `extra.boarding_cooldown`
//! (`boat_passengers::BOARDING_COOLDOWN`).
use crate::game::ServerGame;
use std::ops::ControlFlow;
use sunrise_gameplay_common::game::commands_common::Target;
use sunrise_gameplay_common::game::entity_memory::OffLevel;
use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt2 as _;
use sunrise_sim::{
    join_seq::JoinList,
    lan::{GuestRead, PlayerBodies as _},
    mobs::Mob,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) struct SeatedPassenger {
    pub order: i64,
    pub id: u32,
    pub player: bool,
}

struct LazySeatSources<'a, PG, DP, RP, RM, OM, GP, B> {
    acting: Option<u32>,
    riding: Option<u32>,
    has_player: bool,
    placed_guests: PG,
    displaced_player_seats: DP,
    riding_player: RP,
    resident_mobs: RM,
    lent_mobs: &'a [Mob],
    off_level_mobs: OM,
    general_passengers: GP,
    bolts: B,
}

#[inline(always)]
fn visit_player_seat_sources<'a, D: Iterator<Item = (i64, u32)>>(
    vehicle: u32,
    acting: Option<u32>,
    riding: Option<u32>,
    has_player: bool,
    sources: (impl Iterator<Item = GuestRead<'a>>, impl FnOnce() -> D),
    riding_player: impl FnOnce() -> Option<(u32, i64)>,
    mut matches: impl FnMut(i64, u32) -> bool,
) -> bool {
    let mut acting_listed = false;
    let (placed_guests, displaced) = sources;
    for g in placed_guests {
        let rides = if acting == Some(g.conn) {
            acting_listed = true;
            riding
        } else {
            g.body.vehicle
        };
        if rides == Some(vehicle) && matches(g.body.presence.vehicle_order, g.entity_id as u32) {
            return true;
        }
    }
    if displaced().any(|(order, id)| matches(order, id)) {
        return true;
    }
    riding_player().is_some_and(|(me, place)| {
        !acting_listed && has_player && riding == Some(vehicle) && matches(place, me)
    })
}

#[inline(always)]
fn visit_seat_sources_lazy<'g, 'l, PG, G, DP, D, RP, RM, R, OM, O, GP, P, B, BI>(
    vehicle: u32,
    sources: LazySeatSources<'l, PG, DP, RP, RM, OM, GP, B>,
    mut matches: impl FnMut(SeatedPassenger) -> bool,
) -> bool
where
    PG: FnOnce() -> G,
    G: Iterator<Item = GuestRead<'g>>,
    DP: FnOnce() -> D,
    D: Iterator<Item = (i64, u32)>,
    RP: FnOnce() -> Option<(u32, i64)>,
    RM: FnOnce() -> R,
    R: Iterator<Item = &'g Mob>,
    OM: FnOnce() -> O,
    O: Iterator<Item = &'g Mob>,
    GP: FnOnce() -> P,
    P: Iterator<Item = (i64, u32)>,
    B: FnOnce() -> BI,
    BI: Iterator<Item = (Option<u32>, i64, u32)>,
{
    if visit_player_seat_sources(
        vehicle,
        sources.acting,
        sources.riding,
        sources.has_player,
        ((sources.placed_guests)(), sources.displaced_player_seats),
        sources.riding_player,
        |order, id| {
            matches(SeatedPassenger {
                order,
                id,
                player: true,
            })
        },
    ) {
        return true;
    }
    let mob_hit = {
        let mut seat_mob = |m: &Mob| {
            matches(SeatedPassenger {
                order: m.extra.vehicle_order,
                id: m.core.id,
                player: false,
            })
        };
        (sources.resident_mobs)()
            .filter(|m| !m.removed)
            .any(&mut seat_mob)
            || sources
                .lent_mobs
                .iter()
                .filter(|m| m.extra.mount == Some(vehicle) && !m.removed)
                .any(&mut seat_mob)
            || (sources.off_level_mobs)()
                .filter(|m| m.extra.mount == Some(vehicle) && !m.removed)
                .any(&mut seat_mob)
    };
    if mob_hit {
        return true;
    }
    if (sources.general_passengers)().any(|(order, id)| {
        matches(SeatedPassenger {
            order,
            id,
            player: false,
        })
    }) {
        return true;
    }
    (sources.bolts)()
        .filter(|&(mount, ..)| mount == Some(vehicle))
        .any(|(_, order, id)| {
            matches(SeatedPassenger {
                order,
                id,
                player: false,
            })
        })
}

#[inline(always)]
fn collect_ordered_seats(
    visit: impl FnOnce(&mut dyn FnMut(SeatedPassenger) -> bool),
) -> Vec<SeatedPassenger> {
    let mut seats = Vec::new();
    visit(&mut |seat| {
        seats.push(seat);
        false
    });
    seats.sort_by_key(|seat| seat.order);
    seats
}

#[inline(always)]
fn displaced_player_seats<'a>(
    game: &'a ServerGame<'_>,
    vehicle: u32,
) -> impl Iterator<Item = (i64, u32)> + 'a {
    game.server
        .players
        .console()
        .into_iter()
        .filter_map(move |spare| {
            if spare.common.riding == Some(vehicle)
                && let Some(body) = &spare.common.player
            {
                Some((game.server.riding_order, body.entity_id as u32))
            } else {
                None
            }
        })
}

#[inline(always)]
fn visit_game_passenger_seats(
    lp: &crate::game::server_side::ServerTurn,
    game: &ServerGame<'_>,
    vehicle: u32,
    lent_mobs: Option<&JoinList<Mob>>,
    matches: impl FnMut(SeatedPassenger) -> bool,
) -> bool {
    let records = crate::game::server_side::players::ServerPlayersRef::new(
        &game.server.players,
        &lp.common.pl,
        &lp.pl,
    );
    visit_seat_sources_lazy(
        vehicle,
        LazySeatSources {
            acting: game
                .server
                .players
                .actor_conn()
                .filter(|_| lp.common.pl.player.is_some()),
            riding: lp.common.pl.riding,
            has_player: lp.common.pl.player.is_some(),
            placed_guests: || game.placed_seat_guests(lp, &records),
            displaced_player_seats: || displaced_player_seats(game, vehicle),
            riding_player: || game.riding_player(lp),
            resident_mobs: || {
                game.resident_mob_riders(lp, vehicle)
                    .map(|(_, m)| m)
                    .chain(game.lent_mob_riders(lent_mobs, vehicle))
            },
            lent_mobs: &[],
            off_level_mobs: || {
                lp.common
                    .lv
                    .persist
                    .off_level
                    .values()
                    .filter_map(OffLevel::as_mob)
            },
            general_passengers: || {
                game.common
                    .general_passengers(&lp.common, vehicle)
                    .map(|row| (row.vehicle_order, row.core.id))
            },
            bolts: || {
                lp.common
                    .lv
                    .entities
                    .bolts
                    .iter()
                    .map(|b| (b.mount, b.vehicle_order, b.id))
            },
        },
        matches,
    )
}

/// Ordered server passengers for `vehicle`, preserving source encounter order on ties.
#[inline(always)]
pub(in crate::game) fn ordered_passengers(
    lp: &crate::game::server_side::ServerTurn,
    game: &ServerGame<'_>,
    vehicle: u32,
) -> Vec<SeatedPassenger> {
    collect_ordered_seats(|visit| {
        visit_game_passenger_seats(lp, game, vehicle, None, visit);
    })
}

/// Shared non-player rider-parent lookup for resident/off-level mobs and general rows.
#[inline(always)]
pub(in crate::game) fn non_player_vehicle_of(
    lp: &crate::game::server_side::ServerTurn,
    game: &ServerGame<'_>,
    id: u32,
) -> Option<u32> {
    game.native_vehicle_id(lp, Target::Mob(id))
        .or_else(|| game.native_vehicle_id(lp, Target::General(id)))
}

pub(super) fn next_boarded_rider(
    after: Option<u32>,
    mut seats: impl FnMut(&mut dyn FnMut(i64, u32) -> bool),
) -> Option<u32> {
    let mut after_key = None;
    if let Some(after) = after {
        let mut ordinal = 0usize;
        seats(&mut |place, rider| {
            if rider == after {
                after_key = Some((place, ordinal));
                return true;
            }
            ordinal += 1;
            false
        });
        after_key?;
    }
    let mut ordinal = 0usize;
    let mut next = None;
    seats(&mut |place, rider| {
        let key = (place, ordinal);
        ordinal += 1;
        if after_key.is_none_or(|after| key > after) && next.is_none_or(|(best, _)| key < best) {
            next = Some((key, rider));
        }
        false
    });
    next.map(|(_, rider)| rider)
}

/// `Entity.getIndirectPassengersStream` for `vehicle`: the vehicle and every
/// vehicle riding it, directly or through another rider. `mounts` holds
/// `(vehicle, its vehicle)` for every mob.
pub(in crate::game::server_side) fn passenger_vehicles(
    vehicle: u32,
    mounts: &[(u32, Option<u32>)],
) -> Vec<u32> {
    let mut ids = vec![vehicle];
    let mut i = 0;
    while i < ids.len() {
        let v = ids[i];
        i += 1;
        for &(id, mount) in mounts {
            if mount == Some(v) && !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids
}

impl ServerGame<'_> {
    /// `Entity.passengers` of `vehicle`, first passenger first: each one's place, id and whether
    /// it is a player. Places tie only for those that never boarded through `addPassenger` (a
    /// load keeps its list order), players ahead.
    pub fn seated_passengers(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
    ) -> Vec<(i64, u32, bool)> {
        ordered_passengers(lp, self, vehicle)
            .into_iter()
            .map(|seat| (seat.order, seat.id, seat.player))
            .collect()
    }

    /// `Entity.isVehicle`: any kind of rider makes this a vehicle.
    pub fn has_seated_passengers(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
    ) -> bool {
        self.any_passenger_seat(lp, vehicle, None, |_| true)
    }

    /// Visit direct passengers of `vehicle` in boarding order without heap
    /// allocation for the common `<= 8` passenger case.
    pub(in crate::game) fn visit_ordered_passengers(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
        mut visit: impl FnMut(SeatedPassenger) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        const INLINE_CAP: usize = 8;
        let mut inline = [SeatedPassenger {
            order: 0,
            id: 0,
            player: false,
        }; INLINE_CAP];
        let mut len = 0usize;
        let mut overflow = false;
        visit_game_passenger_seats(lp, self, vehicle, None, |seat| {
            if len < INLINE_CAP {
                inline[len] = seat;
                len += 1;
                false
            } else {
                overflow = true;
                true
            }
        });
        if !overflow {
            inline[..len].sort_by_key(|seat| seat.order);
            for &seat in &inline[..len] {
                if visit(seat).is_break() {
                    return ControlFlow::Break(());
                }
            }
            return ControlFlow::Continue(());
        }
        for seat in ordered_passengers(lp, self, vehicle) {
            if visit(seat).is_break() {
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    }

    /// The same check while the mob tick holds the resident list out of `Game`.
    pub(in crate::game) fn has_seated_passengers_with_lent_mobs(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
        lent_mobs: &JoinList<Mob>,
    ) -> bool {
        self.any_passenger_seat(lp, vehicle, Some(lent_mobs), |_| true)
    }

    /// Shared seat enumeration; visit only until `matches` returns true. The
    /// enumeration order breaks ties for passengers with the same seat order.
    pub(in crate::game) fn any_passenger_seat(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
        lent_mobs: Option<&JoinList<Mob>>,
        mut matches: impl FnMut((i64, u32, bool)) -> bool,
    ) -> bool {
        visit_game_passenger_seats(lp, self, vehicle, lent_mobs, |seat| {
            matches((seat.order, seat.id, seat.player))
        })
    }

    /// Player seats in source encounter order, shared with the mob tick's live loan.
    pub(super) fn any_player_passenger_seat(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
        matches: impl FnMut(i64, u32) -> bool,
    ) -> bool {
        let records = crate::game::server_side::players::ServerPlayersRef::new(
            &self.server.players,
            &lp.common.pl,
            &lp.pl,
        );
        visit_player_seat_sources(
            vehicle,
            self.server
                .players
                .actor_conn()
                .filter(|_| lp.common.pl.player.is_some()),
            lp.common.pl.riding,
            lp.common.pl.player.is_some(),
            (self.placed_seat_guests(lp, &records), || {
                displaced_player_seats(self, vehicle)
            }),
            || self.riding_player(lp),
            matches,
        )
    }

    fn placed_seat_guests<'a>(
        &'a self,
        lp: &'a crate::game::server_side::ServerTurn,
        records: &'a crate::game::server_side::players::ServerPlayersRef<'a>,
    ) -> impl Iterator<Item = GuestRead<'a>> {
        self.server
            .lan
            .iter()
            .flat_map(|h| h.hub.guests.iter())
            .filter(move |g| g.placed && g.dimension == lp.common.lv.dim().id())
            .filter_map(move |g| GuestRead::of(g, records))
    }

    /// The parent behind a boarded seat. A displaced player's handle can be hidden during a
    /// nested guest turn, but the player's seat still has a parent in the hub.
    pub(super) fn seated_passenger_vehicle(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        rider: u32,
    ) -> Option<u32> {
        if lp.common.pl.player.is_some()
            && self.riding_player(lp).is_some_and(|(id, _)| id == rider)
        {
            return lp.common.pl.riding;
        }
        let records = crate::game::server_side::players::ServerPlayersRef::new(
            &self.server.players,
            &lp.common.pl,
            &lp.pl,
        );
        if let Some(guest) = self
            .placed_seat_guests(lp, &records)
            .find(|g| g.entity_id as u32 == rider)
        {
            return guest.body.vehicle;
        }
        if let Some(spare) = self.server.players.console().filter(|spare| {
            spare
                .common
                .player
                .as_ref()
                .is_some_and(|b| b.entity_id as u32 == rider)
        }) {
            return spare.common.riding;
        }
        self.vehicle_of_any(lp, rider)
    }

    /// The first actual rider, or the rider directly after `after`, even off-level.
    pub(super) fn next_passenger_seat(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
        after: Option<u32>,
    ) -> Option<u32> {
        next_boarded_rider(after, |visit| {
            self.any_passenger_seat(lp, vehicle, None, |(place, id, _)| visit(place, id));
        })
    }

    /// `Entity.startRiding` for the acting player: the rider link, then
    /// `CriteriaTriggers.START_RIDING_TRIGGER` for every server player the
    /// vehicle carries.
    pub fn start_riding(&mut self, lp: &mut crate::game::server_side::ServerTurn, vehicle: u32) {
        lp.common.pl.riding = Some(vehicle);
        self.seat_player(lp, vehicle);
        self.note_started_riding(lp, vehicle);
        self.mounted_player(lp, vehicle);
    }

    /// `ServerPlayer.startRiding` once the acting player is on `vehicle`: the vehicle seats it
    /// (`positionRider`), and its client hears, in this order and at once, the seat as a teleport
    /// that keeps its look (`Relative.ROTATION`, no motion), a living vehicle's effects
    /// (`PlayerList.sendActiveEffects`) and the vehicle's passengers.
    pub(in crate::game) fn mounted_player(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        vehicle: u32,
    ) {
        let Some(conn) = self.server.players.actor_conn() else {
            return;
        };
        let Some(p) = lp.common.pl.player.as_ref() else {
            return;
        };
        let before = p.position;
        let seat = if let Some(i) = lp
            .common
            .lv
            .entities
            .boats
            .iter()
            .position(|b| b.core.id == vehicle)
        {
            self.position_boat_player(lp, i)
        } else if let Some(c) = lp
            .common
            .lv
            .entities
            .carts
            .iter()
            .find(|c| c.core.id == vehicle)
        {
            sunrise_gameplay_common::game::minecarts::player_cart_seat(c.core.position)
        } else if let Some(c) = lp
            .common
            .lv
            .entities
            .cushions
            .iter()
            .find(|c| c.id == vehicle)
        {
            c.seat()
        } else if lp
            .common
            .lv
            .entities
            .mobs
            .iter()
            .any(|m| m.core.id == vehicle)
        {
            self.position_rider(lp);
            let Some(p) = lp.common.pl.player.as_mut() else {
                return;
            };
            std::mem::replace(&mut p.position, before)
        } else if let Some(seat) = self.seat(lp, vehicle) {
            seat.player_seat()
        } else {
            before
        };
        let Some(p) = lp.common.pl.player.as_mut() else {
            return;
        };
        // `teleportSetPosition` with `Vec3.ZERO` and no relative motion.
        p.velocity = sunrise_core::geometry::Vec3::ZERO;
        let seat = [seat.x, seat.y, seat.z];
        let effects: Vec<_> = lp
            .common
            .lv
            .entities
            .mobs
            .iter()
            .find(|m| m.core.id == vehicle)
            .map(|m| m.extra.effects.iter().map(|e| m.active_effect(e)).collect())
            .unwrap_or_default();
        let passengers = self.passenger_order(lp, vehicle);
        let Some(host) = self.server.lan.as_mut() else {
            return;
        };
        let Some(i) = host.hub.guests.connection_index(conn) else {
            return;
        };
        let mut players = crate::game::server_side::players::ServerPlayers::new(
            &mut self.server.players,
            &mut lp.common.pl,
            &mut lp.pl,
        );
        host.hub
            .teleport_rider(i, seat, [false; 3], true, &mut players);
        for e in &effects {
            host.hub.send_entity_effect(i, vehicle as i32, e, false);
        }
        host.hub.send_to(
            conn,
            &sunrise_protocol::packets::play::Clientbound::SetPassengers(
                sunrise_protocol::packets::play::SetPassengers {
                    vehicle: vehicle as i32,
                    passengers: passengers.into_iter().map(|id| id as i32).collect(),
                },
            ),
        );
    }

    /// The first seat, preserving enumeration order on a tie without sorting or allocating.
    pub(in crate::game::server_side) fn first_seated_passenger(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
    ) -> Option<(i64, u32, bool)> {
        let mut first: Option<(i64, u32, bool)> = None;
        self.any_passenger_seat(lp, vehicle, None, |seat| {
            if first.is_none_or(|old| seat.0 < old.0) {
                first = Some(seat);
            }
            false
        });
        first
    }

    /// `getPassengers().size()` without allocating or sorting the seats.
    pub fn seated_passenger_count(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
    ) -> usize {
        let mut count = 0;
        self.any_passenger_seat(lp, vehicle, None, |_| {
            count += 1;
            false
        });
        count
    }

    /// `Entity.addPassenger`: the place of `rider` getting on `vehicle`. On a server a player
    /// goes ahead of a first passenger that is no player; everything else goes last.
    pub fn boarding_order(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: u32,
        rider: u32,
        player: bool,
    ) -> i64 {
        let mut first: Option<(i64, bool)> = None;
        let mut last: Option<i64> = None;
        self.any_passenger_seat(lp, vehicle, None, |(order, id, is_player)| {
            if id != rider {
                if first.is_none_or(|(min_order, _)| order < min_order) {
                    first = Some((order, is_player));
                }
                if last.is_none_or(|max_order| order > max_order) {
                    last = Some(order);
                }
            }
            false
        });
        match (first, last) {
            (Some((first, false)), _) if player => first - 1,
            (_, Some(last)) => last + 1,
            _ => 0,
        }
    }
    /// `addPassenger` for the mob `id`, linked to its vehicle just now.
    pub fn seat_mob(&mut self, lp: &mut crate::game::server_side::ServerTurn, id: u32) {
        let mount = self.common.mob_object(&lp.common, id);
        let Some(vehicle) = mount.and_then(|m| m.extra.mount) else {
            return;
        };
        let order = self.boarding_order(lp, vehicle, id, false);
        if let Some(m) = self.mob_object_mut(lp, id) {
            m.extra.vehicle_order = order;
        }
    }
    /// `addPassenger` for the player riding through `riding`, now in `vehicle`: the acting
    /// guest's place goes to the hub, this game's own player's to `riding_order`.
    pub(in crate::game::server_side) fn seat_player(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        vehicle: u32,
    ) {
        match (
            self.server.players.actor_conn(),
            self.server.players.actor_entity(),
        ) {
            (Some(conn), Some(me)) => {
                let order = self.boarding_order(lp, vehicle, me, true);
                let key = self
                    .server
                    .lan
                    .as_ref()
                    .and_then(|host| host.hub.guest(conn))
                    .map(|g| g.player);
                if let Some(key) = key {
                    let mut players = crate::game::server_side::players::ServerPlayers::new(
                        &mut self.server.players,
                        &mut lp.common.pl,
                        &mut lp.pl,
                    );
                    if let Some(body) = players.body_parts(key) {
                        body.presence.vehicle_order = order;
                    }
                }
            }
            (None, _) => {
                if let Some((me, _)) = self.riding_player(lp) {
                    self.server.riding_order = self.boarding_order(lp, vehicle, me, true);
                }
            }
            _ => {}
        }
    }

    /// A rider link changed on `vehicle` (`sendEventAndTriggers`). Every
    /// player aboard hears the trigger; a host's turn can fire it now, while
    /// a guest's turn (the hub held by its action) leaves it for
    /// [`Self::flush_started_riding`] once every player is back in place.
    pub(in crate::game) fn note_started_riding(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        vehicle: u32,
    ) {
        self.server.started_riding.push(vehicle);
        if self.server.lan.is_some() && self.server.players.actor_conn().is_none() {
            self.flush_started_riding(lp);
        }
    }

    /// Fires the queued `started_riding` triggers with every player in place.
    pub(in crate::game::server_side) fn flush_started_riding(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        for vehicle in std::mem::take(&mut self.server.started_riding) {
            self.trigger_started_riding(lp, vehicle);
        }
    }
}

use sunrise_gameplay_common::game::mounts_common::MountsCommonGameExt1 as _;
use sunrise_gameplay_common::game::passengers_common::PassengersCommonGameExt2 as _;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicI32, AtomicUsize},
    };
    use sunrise_core::geometry::Vec3;
    use sunrise_protocol::packets::configuration::ClientInformation;
    use sunrise_sim::lan::{Joined, PlayerKey, PlayerSender, guest::Guest};

    /// Guests with their records: each row's seat lives in the record it names.
    struct SeatGuests {
        rows: Vec<Guest>,
        slab: sunrise_sim::lan::TestSlab,
    }

    impl SeatGuests {
        fn new(specs: &[(u32, i32, Option<u32>, i64)]) -> Self {
            let mut slab = sunrise_sim::lan::TestSlab::new();
            let rows = specs
                .iter()
                .map(|&(conn, entity_id, vehicle, order)| {
                    let mut guest = test_guest(conn, entity_id);
                    guest.player = slab.alloc();
                    let body = slab.body_parts(guest.player).unwrap();
                    *body.vehicle = vehicle;
                    body.presence.vehicle_order = order;
                    guest
                })
                .collect();
            Self { rows, slab }
        }

        fn iter(&self) -> impl Iterator<Item = GuestRead<'_>> {
            self.rows
                .iter()
                .map(|g| GuestRead::of(g, &self.slab).unwrap())
        }
    }

    fn seat_guest(
        players: &mut crate::game::server_side::players::Players,
        key: PlayerKey,
        vehicle: Option<u32>,
        order: i64,
    ) {
        let body = players.body_parts(key).unwrap();
        *body.vehicle = vehicle;
        body.presence.vehicle_order = order;
    }

    fn test_guest(conn: u32, entity_id: i32) -> Guest {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut guest = Guest::new(
            sunrise_sim::lan::TestSlab::new().alloc(),
            Joined {
                conn,
                uuid: u128::from(conn),
                name: format!("guest-{conn}"),
                properties: Vec::new(),
                info: ClientInformation::new(8),
                brand: String::new(),
                sender: PlayerSender::new(tx, Arc::new(AtomicUsize::new(0))),
                latency: Arc::new(AtomicI32::new(0)),
                address: "127.0.0.1:1".parse().unwrap(),
                expected: false,
            },
            entity_id,
            [0.0, 64.0, 0.0],
            10,
        );
        guest.placed = true;
        guest.dimension = "minecraft:overworld".to_owned();
        guest
    }

    fn test_mob(id: u32, mount: Option<u32>, order: i64, removed: bool) -> Mob {
        let mut mob = Mob::new(
            id,
            sunrise_sim::mobs::sensor_scan_tests::kind(),
            Vec3::new(0.0, 64.0, 0.0),
            0.0,
        );
        mob.extra.mount = mount;
        mob.extra.vehicle_order = order;
        mob.removed = removed;
        mob
    }

    fn test_general_row(
        id: u32,
        mount: Option<u32>,
        order: i64,
    ) -> sunrise_gameplay_common::game::general::GeneralRow {
        sunrise_gameplay_common::game::general::GeneralRow {
            core: sunrise_sim::entity_core::EntityCore::new(
                id,
                Vec3::new(0.0, 64.0, 0.0),
                Vec3::ZERO,
            ),
            uuid: [id as i32, 0, 0, 1],
            type_slot: 0,
            previous: Vec3::new(0.0, 64.0, 0.0),
            rotation: [0.0; 2],
            previous_rotation: [0.0; 2],
            owner: None,
            fall_distance: 0.0,
            on_ground: false,
            tick_count: 0,
            no_physics: false,
            horizontal_collision: false,
            vertical_collision: false,
            vertical_collision_below: false,
            fluids: Default::default(),
            under_water: false,
            custom_name: None,
            custom_name_visible: false,
            base: Default::default(),
            payload_version: 0,
            payload_bytes: Vec::new(),
            mount,
            vehicle_order: order,
            boarding_cooldown: 0,
            attachment_lifetime: Default::default(),
        }
    }

    #[test]
    fn started_riding_reaches_every_rider_of_the_vehicle() {
        // Entity.startRiding: START_RIDING_TRIGGER for every ServerPlayer in
        // entityToRide.getIndirectPassengersStream(). A mob between two
        // riders is still part of that stream, and another vehicle is not.
        let mounts = [(7, Some(5)), (8, Some(7)), (9, Some(4))];
        let aboard = passenger_vehicles(5, &mounts);
        assert!(aboard.contains(&5), "the rider on the vehicle itself");
        assert!(aboard.contains(&7), "the mob in the vehicle's seat");
        assert!(aboard.contains(&8), "the rider of that mob");
        assert!(!aboard.contains(&9), "a mob riding another vehicle");
        assert!(!aboard.contains(&6), "a mob riding nothing");
    }

    #[test]
    fn ordered_passengers_preserves_source_tie_order_for_equal_places() {
        let vehicle = 500;
        let other = 999;

        // Acting guest rides `vehicle` through `riding`, overriding its stale hub vehicle.
        let guests = SeatGuests::new(&[
            (1, 101, Some(other), 0),
            (2, 102, Some(vehicle), 0),
            (3, 103, Some(other), 0),
        ]);
        let resident_mobs = [
            test_mob(201, Some(vehicle), 0, false),
            test_mob(202, Some(vehicle), 0, true),
        ];
        let lent_mobs = [
            test_mob(203, Some(vehicle), 0, false),
            test_mob(204, Some(vehicle), 0, true),
            test_mob(205, Some(other), 0, false),
        ];
        let off_level_mobs = [
            test_mob(206, Some(vehicle), 0, false),
            test_mob(207, Some(vehicle), 0, true),
        ];
        let general = [(0, 301)];
        let bolts = [(Some(vehicle), 0, 401), (Some(other), 0, 402)];

        let with_acting_guest = collect_ordered_seats(|visit| {
            visit_seat_sources_lazy(
                vehicle,
                LazySeatSources {
                    acting: Some(1),
                    riding: Some(vehicle),
                    has_player: true,
                    placed_guests: || guests.iter(),
                    displaced_player_seats: std::iter::empty,
                    riding_player: || Some((101, i64::MIN)),
                    resident_mobs: || resident_mobs.iter(),
                    lent_mobs: &lent_mobs,
                    off_level_mobs: || off_level_mobs.iter(),
                    general_passengers: || general.iter().copied(),
                    bolts: || bolts.iter().copied(),
                },
                visit,
            );
        });
        assert_eq!(
            with_acting_guest,
            vec![
                SeatedPassenger {
                    order: 0,
                    id: 101,
                    player: true,
                },
                SeatedPassenger {
                    order: 0,
                    id: 102,
                    player: true,
                },
                SeatedPassenger {
                    order: 0,
                    id: 201,
                    player: false,
                },
                SeatedPassenger {
                    order: 0,
                    id: 203,
                    player: false,
                },
                SeatedPassenger {
                    order: 0,
                    id: 206,
                    player: false,
                },
                SeatedPassenger {
                    order: 0,
                    id: 301,
                    player: false,
                },
                SeatedPassenger {
                    order: 0,
                    id: 401,
                    player: false,
                },
            ]
        );

        // Unlisted own player ties after placed guests and ahead of mobs.
        let with_own_player = collect_ordered_seats(|visit| {
            visit_seat_sources_lazy(
                vehicle,
                LazySeatSources {
                    acting: None,
                    riding: Some(vehicle),
                    has_player: true,
                    placed_guests: || guests.iter(),
                    displaced_player_seats: std::iter::empty,
                    riding_player: || Some((110, 0)),
                    resident_mobs: || resident_mobs.iter(),
                    lent_mobs: &lent_mobs,
                    off_level_mobs: || off_level_mobs.iter(),
                    general_passengers: || general.iter().copied(),
                    bolts: || bolts.iter().copied(),
                },
                visit,
            );
        });
        let expected_ids = vec![102, 110, 201, 203, 206, 301, 401];
        assert_eq!(
            with_own_player.iter().map(|s| s.id).collect::<Vec<_>>(),
            expected_ids
        );

        // Cursor stepping matches the ordered list verbatim.
        let mut cursor_ids = Vec::new();
        let mut after = None;
        while let Some(id) = next_boarded_rider(after, |visit| {
            visit_seat_sources_lazy(
                vehicle,
                LazySeatSources {
                    acting: None,
                    riding: Some(vehicle),
                    has_player: true,
                    placed_guests: || guests.iter(),
                    displaced_player_seats: std::iter::empty,
                    riding_player: || Some((110, 0)),
                    resident_mobs: || resident_mobs.iter(),
                    lent_mobs: &lent_mobs,
                    off_level_mobs: || off_level_mobs.iter(),
                    general_passengers: || general.iter().copied(),
                    bolts: || bolts.iter().copied(),
                },
                |seat| visit(seat.order, seat.id),
            );
        }) {
            cursor_ids.push(id);
            after = Some(id);
        }
        assert_eq!(cursor_ids, expected_ids);
    }

    #[test]
    fn ordered_passengers_sorts_mixed_and_tied_places_across_sources() {
        let vehicle = 600;
        let guests = SeatGuests::new(&[(1, 101, Some(vehicle), 2), (2, 102, Some(vehicle), 0)]);
        let resident_mobs = [
            test_mob(201, Some(vehicle), 2, false),
            test_mob(202, Some(vehicle), -1, false),
        ];
        let off_level_mobs = [test_mob(203, Some(vehicle), 0, false)];
        let general = [(0, 301), (-1, 302)];
        let bolts = [(Some(vehicle), 2, 401), (Some(vehicle), -2, 402)];

        let ordered = collect_ordered_seats(|visit| {
            visit_seat_sources_lazy(
                vehicle,
                LazySeatSources {
                    acting: None,
                    riding: Some(vehicle),
                    has_player: true,
                    placed_guests: || guests.iter(),
                    displaced_player_seats: std::iter::empty,
                    riding_player: || Some((110, 0)),
                    resident_mobs: || resident_mobs.iter(),
                    lent_mobs: &[],
                    off_level_mobs: || off_level_mobs.iter(),
                    general_passengers: || general.iter().copied(),
                    bolts: || bolts.iter().copied(),
                },
                visit,
            );
        });
        assert_eq!(
            ordered,
            vec![
                SeatedPassenger {
                    order: -2,
                    id: 402,
                    player: false,
                },
                SeatedPassenger {
                    order: -1,
                    id: 202,
                    player: false,
                },
                SeatedPassenger {
                    order: -1,
                    id: 302,
                    player: false,
                },
                SeatedPassenger {
                    order: 0,
                    id: 102,
                    player: true,
                },
                SeatedPassenger {
                    order: 0,
                    id: 110,
                    player: true,
                },
                SeatedPassenger {
                    order: 0,
                    id: 203,
                    player: false,
                },
                SeatedPassenger {
                    order: 0,
                    id: 301,
                    player: false,
                },
                SeatedPassenger {
                    order: 2,
                    id: 101,
                    player: true,
                },
                SeatedPassenger {
                    order: 2,
                    id: 201,
                    player: false,
                },
                SeatedPassenger {
                    order: 2,
                    id: 401,
                    player: false,
                },
            ]
        );
    }

    #[test]
    #[ignore = "daily"]
    fn ordered_passengers_matches_seated_passengers_on_live_game() {
        use sunrise_gameplay_common::game::lightning_common::Bolt;
        use sunrise_sim::lan::{NetConfig, hub::HubConfig};

        crate::game::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
                let vehicle = 500;
                let dimension = lp.common.lv.dim().id().to_owned();
                game.lan_host(
                    lp,
                    crate::game::server_side::lan::LanSettings {
                        port: 0,
                        guest_commands: false,
                        force_game_mode: false,
                    },
                    NetConfig {
                        listen: false,
                        announce: false,
                        ..NetConfig::lan(0, String::new(), 2)
                    },
                    HubConfig {
                        default_game_mode: 0,
                        guest_commands: false,
                        force_game_mode: false,
                        hardcore: false,
                        view_distance: 2,
                        simulation_distance: 2,
                        dimension,
                        allow_flight: true,
                        seed: 0,
                        max_players: 4,
                        integrated: true,
                        levels: game.server.level_shapes.clone(),
                        level_seeds: game.server.levels.0.runtime.seeds(),
                    },
                )
                .unwrap();

                let mut player = sunrise_sim::motion::PlayerMotion::new(game.motion, Vec3::ZERO);
                player.entity_id = 511;
                let console_body = Box::new(player);
                game.with_console_body(lp, console_body, |game, lp| {
                    let forged = game.server.players.forged_actor();
                    forged.conn = None;
                    forged.entity = None;
                    forged.uuid = None;
                    lp.common.pl.riding = Some(vehicle);
                    game.server.riding_order = 0;

                    let mut guest = test_guest(1, 510);
                    guest.player = sunrise_sim::lan::PlayerSlab::allocate(
                        &mut game.server.players,
                        sunrise_sim::lan::ActorIdentity {
                            conn: guest.conn,
                            uuid: guest.uuid,
                            entity_id: guest.entity_id,
                            fake: guest.is_fake(),
                            name: guest.name.as_str().into(),
                        },
                    )
                    .unwrap();
                    let guest_key = guest.player;
                    let lan = game.server.lan.as_mut().unwrap();
                    lan.hub.guests.push(guest, &mut game.server.players);
                    seat_guest(&mut game.server.players, guest_key, Some(vehicle), 0);
                    let mob_index = lp.common.lv.entities.mobs.len();
                    lp.common
                        .lv
                        .entities
                        .mobs
                        .push(test_mob(520, Some(vehicle), 0, false));
                    lp.common
                        .lv
                        .entities
                        .mobs
                        .push(test_mob(521, Some(vehicle), 0, true));
                    lp.common
                        .lv
                        .persist
                        .off_level
                        .insert(522, OffLevel::Mob(test_mob(522, Some(vehicle), 0, false)));
                    let general_index = lp.common.lv.entities.general.rows.len();
                    lp.common.lv.entities.general.rows.push(test_general_row(
                        530,
                        Some(vehicle),
                        0,
                    ));
                    let bolt_index = lp.common.lv.entities.bolts.len();
                    let (mut bolt, _) = Bolt::new(540, [0.0, 64.0, 0.0], false);
                    bolt.mount = Some(vehicle);
                    bolt.vehicle_order = 0;
                    lp.common.lv.entities.bolts.push(bolt);

                    assert_eq!(
                        game.seated_passengers(lp, vehicle),
                        vec![
                            (0, 510, true),
                            (0, 511, true),
                            (0, 520, false),
                            (0, 522, false),
                            (0, 530, false),
                            (0, 540, false),
                        ]
                    );
                    assert_eq!(
                        game.passenger_order(lp, vehicle),
                        vec![510, 511, 520, 522, 530, 540]
                    );
                    assert_eq!(
                        game.first_seated_passenger(lp, vehicle),
                        Some((0, 510, true))
                    );
                    assert_eq!(game.seated_passenger_count(lp, vehicle), 6);
                    assert!(game.has_seated_passengers(lp, vehicle));

                    for rider in [510, 511, 520, 522, 530] {
                        assert_eq!(game.seated_passenger_vehicle(lp, rider), Some(vehicle));
                    }
                    assert_eq!(game.seated_passenger_vehicle(lp, 521), None);
                    assert_eq!(game.seated_passenger_vehicle(lp, 540), None);
                    assert_eq!(game.vehicle_of_any(lp, 540), None);

                    // Reassign places with mixed and equal orders across sources.
                    game.server.riding_order = 1;
                    seat_guest(&mut game.server.players, guest_key, Some(vehicle), 1);
                    lp.common
                        .lv
                        .entities
                        .mobs
                        .update(mob_index, |m| m.extra.vehicle_order = -1);
                    lp.common
                        .lv
                        .entities
                        .general
                        .rows
                        .update(general_index, |r| r.vehicle_order = -1);
                    lp.common
                        .lv
                        .entities
                        .bolts
                        .update(bolt_index, |b| b.vehicle_order = 0);

                    assert_eq!(
                        game.seated_passengers(lp, vehicle),
                        vec![
                            (-1, 520, false),
                            (-1, 530, false),
                            (0, 522, false),
                            (0, 540, false),
                            (1, 510, true),
                            (1, 511, true),
                        ]
                    );
                    assert_eq!(
                        game.passenger_order(lp, vehicle),
                        vec![520, 530, 522, 540, 510, 511]
                    );
                })
            });
        });
    }

    #[test]
    fn visit_seat_sources_lazy_skips_later_sources_on_early_hit() {
        use std::cell::Cell;

        let vehicle = 700;
        let guests = SeatGuests::new(&[(1, 710, Some(vehicle), 0)]);
        let none = SeatGuests::new(&[]);
        let resident_mobs = [test_mob(720, Some(vehicle), 0, false)];
        let general = [(0, 730)];
        let bolts = [(Some(vehicle), 0, 740)];

        let run = |guest_slice: &SeatGuests,
                   has_own: bool,
                   mob_slice: &[Mob],
                   gen_slice: &[(i64, u32)]| {
            let rp = Cell::new(0usize);
            let rm = Cell::new(0usize);
            let om = Cell::new(0usize);
            let gp = Cell::new(0usize);
            let bl = Cell::new(0usize);
            let hit = visit_seat_sources_lazy(
                vehicle,
                LazySeatSources {
                    acting: None,
                    riding: has_own.then_some(vehicle),
                    has_player: has_own,
                    placed_guests: || guest_slice.iter(),
                    displaced_player_seats: std::iter::empty,
                    riding_player: || {
                        rp.set(rp.get() + 1);
                        has_own.then_some((711, 0))
                    },
                    resident_mobs: || {
                        rm.set(rm.get() + 1);
                        mob_slice.iter()
                    },
                    lent_mobs: &[],
                    off_level_mobs: || {
                        om.set(om.get() + 1);
                        std::iter::empty()
                    },
                    general_passengers: || {
                        gp.set(gp.get() + 1);
                        gen_slice.iter().copied()
                    },
                    bolts: || {
                        bl.set(bl.get() + 1);
                        bolts.iter().copied()
                    },
                },
                |_| true,
            );
            assert!(hit);
            (rp.get(), rm.get(), om.get(), gp.get(), bl.get())
        };

        assert_eq!(
            run(&guests, true, &resident_mobs, &general),
            (0, 0, 0, 0, 0)
        );
        assert_eq!(run(&none, true, &resident_mobs, &general), (1, 0, 0, 0, 0));
        assert_eq!(run(&none, false, &resident_mobs, &general), (1, 1, 0, 0, 0));
        assert_eq!(run(&none, false, &[], &general), (1, 1, 1, 1, 0));
        assert_eq!(run(&none, false, &[], &[]), (1, 1, 1, 1, 1));
    }

    #[test]
    #[ignore = "daily"]
    fn rider_parent_policies_and_cache_laziness_match_base() {
        use sunrise_gameplay_common::game::lightning_common::Bolt;
        use sunrise_sim::entities::ArmorStand;
        use sunrise_sim::join_seq::RestoreOrder;
        use sunrise_sim::lan::{NetConfig, hub::HubConfig};

        crate::game::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
                let vehicle = 800;
                let hub_vehicle = 801;
                let mob_only_vehicle = 802;
                let gen_vehicle = 803;

                let dimension = lp.common.lv.dim().id().to_owned();
                game.lan_host(
                    lp,
                    crate::game::server_side::lan::LanSettings {
                        port: 0,
                        guest_commands: false,
                        force_game_mode: false,
                    },
                    NetConfig {
                        listen: false,
                        announce: false,
                        ..NetConfig::lan(0, String::new(), 2)
                    },
                    HubConfig {
                        default_game_mode: 0,
                        guest_commands: false,
                        force_game_mode: false,
                        hardcore: false,
                        view_distance: 2,
                        simulation_distance: 2,
                        dimension,
                        allow_flight: true,
                        seed: 0,
                        max_players: 4,
                        integrated: true,
                        levels: game.server.level_shapes.clone(),
                        level_seeds: game.server.levels.0.runtime.seeds(),
                    },
                )
                .unwrap();

                // Local player admitted via residency, riding `vehicle`.
                let console_body = Box::new(sunrise_sim::motion::PlayerMotion::new(
                    game.motion,
                    Vec3::ZERO,
                ));
                game.with_console_body(lp, console_body, |game, lp| {
                    crate::game::native_entity_refs::tests::bind_local_player(game, lp, 810, 0x810);
                    let forged = game.server.players.forged_actor();
                    forged.conn = None;
                    forged.entity = None;
                    forged.uuid = None;
                    lp.common.pl.riding = Some(vehicle);
                    game.server.riding_order = 0;

                    let hub_guest = test_guest(1, 811);
                    // Placed guest in another dimension: excluded from same-dimension seat scans.
                    let mut nether_guest = test_guest(2, 812);
                    nether_guest.dimension = "minecraft:the_nether".to_owned();
                    // Guest whose hub vehicle differs from `common.riding` when acting.
                    let acting_guest = test_guest(3, 813);
                    for (mut guest, seat) in [
                        (hub_guest, vehicle),
                        (nether_guest, vehicle),
                        (acting_guest, hub_vehicle),
                    ] {
                        guest.player = sunrise_sim::lan::PlayerSlab::allocate(
                            &mut game.server.players,
                            sunrise_sim::lan::ActorIdentity {
                                conn: guest.conn,
                                uuid: guest.uuid,
                                entity_id: guest.entity_id,
                                fake: guest.is_fake(),
                                name: guest.name.as_str().into(),
                            },
                        )
                        .unwrap();
                        let key = guest.player;
                        let lan = game.server.lan.as_mut().unwrap();
                        lan.hub.guests.push(guest, &mut game.server.players);
                        seat_guest(&mut game.server.players, key, Some(seat), 0);
                    }

                    // Resident mobs, bolt, and armor stand with a vehicle link.
                    lp.common
                        .lv
                        .entities
                        .mobs
                        .push(test_mob(820, Some(vehicle), 0, false));
                    lp.common.lv.entities.mobs.push(test_mob(
                        821,
                        Some(mob_only_vehicle),
                        0,
                        false,
                    ));
                    let (mut bolt, _) = Bolt::new(840, [0.0, 64.0, 0.0], false);
                    bolt.mount = Some(vehicle);
                    bolt.vehicle_order = 0;
                    lp.common.lv.entities.bolts.push(bolt);
                    let mut stand = ArmorStand::new(850, Vec3::new(0.0, 64.0, 0.0), 0.0);
                    stand.vehicle = Some(vehicle);
                    lp.common.lv.entities.armor_stands.push(stand);

                    // Stale VehicleMobs cache stays unbuilt on early player hit, builds on full scan.
                    game.vehicles_ticking(lp, true);
                    assert_eq!(game.server.vehicle_mobs.riders_cache_stamp(), None);
                    assert!(game.has_seated_passengers(lp, vehicle));
                    assert_eq!(game.server.vehicle_mobs.riders_cache_stamp(), None);
                    let full = game.seated_passengers(lp, vehicle);
                    assert_eq!(
                        game.server.vehicle_mobs.riders_cache_stamp(),
                        Some(lp.common.lv.entities.mobs.stamp())
                    );
                    assert_eq!(
                        full,
                        vec![
                            (0, 811, true),
                            (0, 810, true),
                            (0, 820, false),
                            (0, 840, false),
                        ]
                    );

                    assert_eq!(game.passenger_order(lp, vehicle), vec![811, 810, 820, 840]);

                    // Physically lent mob list works with VehicleMobs indexing active.
                    let lent = lp.common.lv.entities.mobs.lift();
                    assert!(!game.has_seated_passengers(lp, mob_only_vehicle));
                    assert!(game.has_seated_passengers_with_lent_mobs(lp, mob_only_vehicle, &lent));
                    lp.common
                        .lv
                        .entities
                        .mobs
                        .restore(lent, RestoreOrder::SurvivorsFirst);
                    game.vehicles_ticking(lp, false);

                    // Fresh vs stale RiderIndex ordering for equal-place general rows.
                    lp.common.lv.entities.general.rows.push(test_general_row(
                        831,
                        Some(gen_vehicle),
                        0,
                    ));
                    lp.common.lv.entities.general.rows.push(test_general_row(
                        830,
                        Some(gen_vehicle),
                        0,
                    ));
                    assert_eq!(
                        game.seated_passengers(lp, gen_vehicle),
                        vec![(0, 831, false), (0, 830, false)]
                    );
                    lp.common.lv.entities.general.riders.refresh(
                        &lp.common.lv.entities.general.rows,
                        lp.common.lv.entities.general.mount_writes,
                    );
                    assert_eq!(
                        game.seated_passengers(lp, gen_vehicle),
                        vec![(0, 830, false), (0, 831, false)]
                    );

                    assert_eq!(game.vehicle_of_any(lp, 811), Some(vehicle));
                    // Hiding the handle leaves the guest's seat in the hub.
                    game.server.held_out.push(811);
                    assert_eq!(game.seated_passenger_vehicle(lp, 811), Some(vehicle));
                    assert_eq!(game.vehicle_of_any(lp, 811), None);
                    game.server.held_out.pop();

                    // Placed guest in another dimension: excluded from placed same-level lookup.
                    assert_eq!(game.seated_passenger_vehicle(lp, 812), None);
                    assert_eq!(game.vehicle_of_any(lp, 812), None);

                    // Bolt is excluded from both reverse lookups; ArmorStand is camera-step only.
                    assert_eq!(game.seated_passenger_vehicle(lp, 840), None);
                    assert_eq!(game.vehicle_of_any(lp, 840), None);
                    assert_eq!(game.seated_passenger_vehicle(lp, 850), None);
                    assert_eq!(game.vehicle_of_any(lp, 850), None);
                    assert_eq!(game.test_pick_vehicle_step(lp, 850), Some(vehicle));

                    // Acting guest with distinct live/hub links: riding_player match uses live link;
                    // unmatched riding_player falls back to stored hub link.
                    let forged = game.server.players.forged_actor();
                    forged.conn = Some(3);
                    forged.entity = Some(813);
                    forged.uuid = Some(0x813);
                    lp.common.pl.riding = Some(vehicle);
                    assert_eq!(game.seated_passenger_vehicle(lp, 813), Some(vehicle));
                    game.server.players.forged_actor().uuid = None;
                    assert_eq!(game.seated_passenger_vehicle(lp, 813), Some(hub_vehicle));
                    let forged = game.server.players.forged_actor();
                    forged.conn = None;
                    forged.entity = None;

                    // Held-out local player: ordinary lookup returns None; seated lookup still sees riding.
                    assert_eq!(game.vehicle_of_any(lp, 810), Some(vehicle));
                    game.server.held_out.push(810);
                    assert_eq!(game.vehicle_of_any(lp, 810), None);
                    assert_eq!(game.seated_passenger_vehicle(lp, 810), Some(vehicle));
                    game.server.held_out.clear();

                    // No active epoch: ordinary lookup returns None; seated lookup still sees riding.
                    assert!(game.common.native_lifecycle.retire());
                    assert_eq!(game.vehicle_of_any(lp, 810), None);
                    assert_eq!(game.seated_passenger_vehicle(lp, 810), Some(vehicle));
                })
            });
        });
    }
}
