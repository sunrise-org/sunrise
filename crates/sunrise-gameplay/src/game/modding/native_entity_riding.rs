//! Vehicles and passengers through an `EntityRef`: what an entity rides, who rides it,
//! getting off, and who holds its lead. Basic topology reads also answer from the client's
//! packet state; riding writes and the remaining reads are server-only.
use super::{commands::Target, mounts_common::steering_item};
use core::ops::ControlFlow;
use mod_api::{EntityReadError, EntityRef, LeashHolder, LivingRef, StartRidingRefusal};
use sunrise_sim::{
    lan::playerdata::ints_uuid,
    mobs::{Mob, Species, equine, happy_ghast, leash::Holder, nautilus},
};

pub(in crate::game) fn visit_passenger_tree(
    root: u32,
    mut next_rider: impl FnMut(u32, Option<u32>) -> Option<u32>,
    parent: impl Fn(u32) -> Option<u32>,
    mut visit: impl FnMut(u32) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let mut vehicle = root;
    let mut after = None;
    loop {
        if let Some(rider) = next_rider(vehicle, after) {
            if rider == root {
                after = Some(rider);
                continue;
            }
            visit(rider)?;
            vehicle = rider;
            after = None;
        } else if vehicle != root
            && let Some(parent) = parent(vehicle)
        {
            after = Some(vehicle);
            vehicle = parent;
        } else {
            return ControlFlow::Continue(());
        }
    }
}

impl crate::game::ServerGame<'_> {
    /// The dismount search with a vehicle or passenger lent out of `self.entities.mobs`.
    pub(in crate::game::server_side) fn scoped_mob_dismount_location(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: Option<&Mob>,
        vehicle_id: u32,
        rider: Option<&Mob>,
        passenger: EntityRef,
    ) -> Option<[f64; 3]> {
        let at = if let Some(rider) = rider {
            if let Some(boat) = lp
                .common
                .lv
                .entities
                .boats
                .iter()
                .find(|boat| boat.core.id == vehicle_id)
            {
                Some(self.boat_dismount_target(lp, boat, f64::from(rider.width()), rider.yaw))
            } else if let Some(mount) = vehicle {
                Some(
                    self.horse_dismount_mobs(lp, mount, rider)
                        .unwrap_or_else(|| super::mounts::on_top(mount)),
                )
            } else {
                self.cart_dismount_mob(lp, vehicle_id, rider)
            }
        } else if let Some(mount) = vehicle {
            match self.native_entity_target(lp, passenger)? {
                Target::Player => Some(self.player_dismount_from_lent_mob(
                    lp,
                    mount,
                    lp.common.pl.yaw,
                    lp.common.pl.player.as_ref()?,
                )),
                Target::Guest(conn) => {
                    let guest = self.command_guest(conn)?;
                    Some(self.player_dismount_from_lent_mob(
                        lp,
                        mount,
                        guest.yaw,
                        guest.motion.as_deref()?,
                    ))
                }
                _ => None,
            }
        } else {
            let vehicle = self.entity(lp, vehicle_id)?;
            return self.entity_dismount_location(lp, vehicle, LivingRef::new(passenger));
        };
        if let Some(at) = at {
            return Some([at.x, at.y, at.z]);
        }
        let vehicle = self.entity(lp, vehicle_id)?;
        let [x, _, z] = self.entity_position(lp, vehicle)?;
        let [_, [_, top, _]] = self.entity_bounding_box(lp, vehicle)?;
        Some([x, top, z])
    }

    /// A live portal root carries a direct or indirect mount through complete objects.
    pub(in crate::game::server_side) fn vehicle_tree_contains_mount(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        root: u32,
        mount: u32,
    ) -> bool {
        // A retained mob has no handle: its own object is its target.
        let target = self
            .entity(lp, mount)
            .and_then(|entity| self.native_entity_target(lp, entity))
            .or_else(|| {
                self.common
                    .mob_object(&lp.common, mount)
                    .filter(|mob| !mob.removed)
                    .map(|_| Target::Mob(mount))
            });
        self.entity(lp, root).is_some()
            && target
                .is_some_and(|target| self.native_root_vehicle_id(lp, mount, target) == Some(root))
    }

    /// Whether the player `t` holds the stick that steers `species` in either hand.
    pub(in crate::game::server_side) fn native_player_steers(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        species: Species,
        t: Target,
    ) -> bool {
        let (main, offhand) = match t {
            Target::Player => (self.common.held(&lp.common), lp.common.pl.offhand.as_ref()),
            Target::Guest(conn) => {
                let Some(guest) = self.command_guest(conn) else {
                    return false;
                };
                let Some(record) = self.server.players.get(guest.player) else {
                    return false;
                };
                let items = record.view();
                (items.main_hand(), items.items.offhand.as_ref())
            }
            _ => return false,
        };
        steering_item(
            species,
            main.map(|s| s.item.as_ref()),
            offhand.map(|s| s.item.as_ref()),
        )
    }
    /// The overrides of `getControllingPassenger` on `mob`: whether the player `rider`, its
    /// first passenger, steers it.
    pub(in crate::game::server_side) fn native_player_controls(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        mob: &Mob,
        rider: Target,
    ) -> bool {
        let species = mob.species();
        match species {
            Species::Pig | Species::Strider => {
                mob.extra.saddled() && self.native_player_steers(lp, species, rider)
            }
            Species::HappyGhast => {
                happy_ghast::wearing_harness(mob) && !happy_ghast::on_still_timeout(mob)
            }
            s if equine::is_equine(s) || nautilus::is_nautilus(s) => mob.extra.saddled(),
            _ => false,
        }
    }
    /// The first passenger, when it steers the entity (`Entity.getControllingPassenger`): a
    /// player in a boat, a player on a mount that is ready for one, or a mob on a mob with AI
    /// unless `#non_controlling_rider` names it. `None` when nothing steers it, or for a stale
    /// handle.
    pub(in crate::game) fn entity_controlling_passenger(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> Option<LivingRef> {
        let vehicle = self.native_entity_target(lp, entity)?;
        let first_id = self.first_seated_passenger(lp, entity.id())?.1;
        let first = self.entity(lp, first_id)?;
        let rider = self.native_entity_target(lp, first)?;
        let is_player = matches!(rider, Target::Player | Target::Guest(_));
        match vehicle {
            Target::Boat(_) if is_player => Some(LivingRef::new(first)),
            Target::Mob(id) => {
                let mob = lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter()
                    .find(|m| m.core.id == id)?;
                if is_player {
                    return self
                        .native_player_controls(lp, mob, rider)
                        .then(|| LivingRef::new(first));
                }
                let rider = lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter()
                    .find(|m| m.core.id == first.id())?;
                let tagged = self.items().entity_type_tags.has_bit(
                    rider.kind.flags.entity_tag_slot,
                    sunrise_items::items::EntityTypeTags::NON_CONTROLLING_RIDER,
                );
                (!mob.no_ai && !tagged).then(|| LivingRef::new(first))
            }
            _ => None,
        }
    }
    /// Whether both entities share a root vehicle (`Entity.isPassengerOfSameVehicle`): true for
    /// an entity and itself, false for two entities riding nothing. `None` for a stale handle.
    pub(in crate::game) fn entity_is_passenger_of_same_vehicle(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: EntityRef,
        other: EntityRef,
    ) -> Option<bool> {
        let target = self.native_entity_target(lp, entity)?;
        let other_target = self.native_entity_target(lp, other)?;
        Some(
            self.native_root_vehicle_id(lp, entity.id(), target)?
                == self.native_root_vehicle_id(lp, other.id(), other_target)?,
        )
    }
    /// Where getting off this vehicle puts `passenger` as it stands now, riding it or not. This
    /// is the game's own placement, from the code `stop_riding` runs, so it can differ from
    /// `Entity.getDismountLocationForPassenger`. A player leaves a boat ahead of them or on top
    /// of it, a cart beside or on top of it, a strider by vanilla's search, a happy ghast on
    /// top, and any other mob beside or on top of it. A mob leaves a boat as a player does, a
    /// cart by vanilla's search, a horse, camel or llama at its side or feet, and any other mob
    /// on top: vanilla's searches for `Animal` and the strider don't reach mobs yet, and those
    /// for horses, `Animal` and the cart don't reach players. Nothing rides anything else, so
    /// there it is the top of the box. Reads only: no `mob_ride` or dismount veto is asked and
    /// the passenger's pose stays. `None` for a stale handle, a passenger other than a player
    /// or a mob, a player with no motion state, or a vehicle whose box Sunrise does not keep.
    pub(in crate::game) fn entity_dismount_location(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        vehicle: EntityRef,
        passenger: LivingRef,
    ) -> Option<[f64; 3]> {
        self.native_entity_target(lp, vehicle)?;
        let id = vehicle.id();
        let at = match self.native_entity_target(lp, passenger.entity())? {
            Target::Mob(rider) => self.mob_dismount_point(lp, id, rider),
            Target::Player => {
                self.player_dismount_point(lp, id, lp.common.pl.yaw, lp.common.pl.player.as_ref()?)
            }
            Target::Guest(conn) => {
                let guest = self.command_guest(conn)?;
                self.player_dismount_point(lp, id, guest.yaw, guest.motion.as_deref()?)
            }
            _ => return None,
        };
        if let Some(at) = at {
            return Some([at.x, at.y, at.z]);
        }
        let [x, _, z] = self.entity_position(lp, vehicle)?;
        let [_, [_, top, _]] = self.entity_bounding_box(lp, vehicle)?;
        Some([x, top, z])
    }
    /// A lead's live holder as a handle: `None` when it is out of reach.
    pub(in crate::game::server_side) fn native_leash_holder(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        holder: Option<Holder>,
        player: Option<[i32; 4]>,
    ) -> Option<LeashHolder> {
        Some(match holder {
            None => LeashHolder::Unleashed,
            Some(Holder::Knot(pos)) => LeashHolder::Knot(pos),
            Some(Holder::Mob(id)) => {
                let entity = self.entity(lp, id)?;
                if !matches!(self.native_entity_target(lp, entity), Some(Target::Mob(_))) {
                    return None;
                }
                LeashHolder::Entity(entity)
            }
            Some(Holder::Boat(id)) => {
                let entity = self.entity(lp, id)?;
                if !matches!(self.native_entity_target(lp, entity), Some(Target::Boat(_))) {
                    return None;
                }
                LeashHolder::Entity(entity)
            }
            Some(Holder::Player) => {
                LeashHolder::Entity(self.player(lp, ints_uuid(player?))?.entity())
            }
        })
    }
    /// The live holder of a mob's or boat's lead (`Leashable.getLeashHolder`), or `Unleashed`
    /// when no lead exists. `None` means an entity that takes no lead, or that the entity,
    /// holder or saved holder is unavailable, stale or in a parked level. Does not load a level.
    pub(in crate::game) fn entity_leash_holder(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> Option<LeashHolder> {
        match self.native_entity_target(lp, entity)? {
            Target::Mob(id) => {
                let mob = lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter()
                    .find(|m| m.core.id == id)?;
                if mob.extra.leash_pending.is_some() {
                    return None;
                }
                self.native_leash_holder(lp, mob.extra.leash, mob.extra.leash_player)
            }
            Target::Boat(id) => {
                let boat = lp
                    .common
                    .lv
                    .entities
                    .boats
                    .iter()
                    .find(|b| b.core.id == id)?;
                if boat.leash_pending.is_some() {
                    return None;
                }
                self.native_leash_holder(lp, boat.leash, self.boat_leash_player(boat))
            }
            _ => None,
        }
    }
    /// Gives the holder the mob's or boat's lead (`Leashable.setLeashedTo`): the entity lets go
    /// of any other holder and gets off its vehicle, where a mod's `mob_ride` lets it. As
    /// there, neither `canBeLeashed` nor the distance is asked: a holder too far away snaps
    /// the lead on the next tick. False for a stale handle, the entity itself, a holder other
    /// than a player, mob or boat, or an entity that takes no lead.
    pub(in crate::game) fn entity_leash_to(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        entity: EntityRef,
        holder: EntityRef,
    ) -> bool {
        let (Some(target), Some(by)) = (
            self.native_entity_target(lp, entity),
            self.native_entity_target(lp, holder),
        ) else {
            return false;
        };
        if entity == holder {
            return false;
        }
        let (holder, player) = match by {
            Target::Mob(id) => (Holder::Mob(id), None),
            Target::Boat(id) => (Holder::Boat(id), None),
            Target::Player | Target::Guest(_) => match self.native_player_facts(lp, by) {
                Some(facts) => (Holder::Player, Some(facts.uuid)),
                None => return false,
            },
            _ => return false,
        };
        self.native_set_leash(lp, entity, target, holder, player)
    }
    /// Ties the mob's or boat's lead to the fence at `pos`, as `entity_leash_to` does to
    /// an entity; the knot is there while a lead hangs on it. False for a stale handle, an
    /// entity that takes no lead, or no fence at `pos`.
    pub(in crate::game) fn entity_leash_to_knot(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        entity: EntityRef,
        pos: [i32; 3],
    ) -> bool {
        let Some(target) = self.native_entity_target(lp, entity) else {
            return false;
        };
        let block = self
            .common
            .res
            .facts()
            .get(lp.common.lv.world.block(pos[0], pos[1], pos[2]));
        if !self.named_block_in_tag("minecraft:fences", &block.name) {
            return false;
        }
        self.native_set_leash(lp, entity, target, Holder::Knot(pos), None)
    }
    /// `Leashable.setLeashedTo` from a handle: the lead first, then off the vehicle.
    pub(in crate::game::server_side) fn native_set_leash(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        entity: EntityRef,
        target: Target,
        holder: Holder,
        player: Option<[i32; 4]>,
    ) -> bool {
        let leashed = self.set_leash(lp, target, holder, player);
        if leashed {
            self.entity_stop_riding(lp, entity);
        }
        leashed
    }
    /// Takes the lead off a mob or boat: the lead falls as an item with `drop_lead`
    /// (`Leashable.dropLeash`), and is gone without it (`removeLeash`). A mob's removal is heard
    /// by `entity_unleash`. False when no holder has the lead, for a stale handle, or for an
    /// entity that takes no lead. A holder still unresolved from a save is left alone.
    pub(in crate::game) fn entity_detach_leash(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        entity: EntityRef,
        drop_lead: bool,
    ) -> bool {
        self.native_entity_target(lp, entity)
            .is_some_and(|target| self.detach_leash(lp, target, drop_lead))
    }
    /// Attempts one mount, shared by handle writes and the ride command.
    pub fn start_riding_target(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        rider: Target,
        vehicle: Target,
        force: bool,
    ) -> bool {
        self.try_start_riding_target(lp, rider, vehicle, force)
            .is_ok()
    }

    /// `start_riding_target` with its refusal named (`StartRidingRefusal`).
    pub fn try_start_riding_target(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        rider: Target,
        vehicle: Target,
        force: bool,
    ) -> Result<(), StartRidingRefusal> {
        self.try_start_riding_with(lp, rider, vehicle, force, false)
    }

    /// `try_start_riding_target`, where `onto_player` admits a player vehicle for a mob rider:
    /// only `entity_ride_player` passes true, so every other call keeps refusing one, as
    /// vanilla's `startRiding` callers and `/ride` do.
    pub(in crate::game::server_side) fn try_start_riding_with(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        rider: Target,
        vehicle: Target,
        force: bool,
        onto_player: bool,
    ) -> Result<(), StartRidingRefusal> {
        if let Target::Guest(conn) = rider {
            if self
                .command_guest(conn)
                .is_none_or(|guest| guest.dimension != lp.common.lv.dim().id())
            {
                return Err(StartRidingRefusal::NoEntity);
            }
            return self
                .for_player(lp, rider, |game, lp| {
                    game.try_start_riding_with(lp, Target::Player, vehicle, force, onto_player)
                })
                .unwrap_or(Err(StartRidingRefusal::NoEntity));
        }
        let vehicle_id =
            self.native_riding_preconditions(lp, rider, vehicle, force, onto_player)?;
        let previous_vehicle = self.native_vehicle_id(lp, rider);
        let allowed = match rider {
            Target::Player => self.native_may_board(lp, vehicle_id),
            Target::Mob(id) | Target::General(id) => {
                self.native_mob_may_ride(lp, id, vehicle_id, true)
            }
            _ => false,
        };
        if !allowed || self.native_vehicle_id(lp, rider) != previous_vehicle {
            return Err(StartRidingRefusal::Canceled);
        }
        self.native_riding_preconditions(lp, rider, vehicle, force, onto_player)?;
        if let Some(previous) = previous_vehicle {
            match rider {
                Target::Player => self.stop_riding(lp),
                Target::Mob(id) => {
                    if lp.common.lv.persist.mount_notifications.contains(&(id, previous, false))
                        && lp.common.lv.persist.removals.iter().any(|target| {
                            matches!(*target, Target::Boat(n) | Target::Cart(n) if n == previous)
                        })
                    {
                        // This explicit callback mutation completes the in-flight edge,
                        // rather than recursively notifying it a second time.
                        self.dismount_mob_reentrant(lp, id);
                    } else {
                        self.dismount_mob(lp, id);
                    }
                }
                Target::General(id) => self.dismount_general(lp, id, previous),
                _ => return Err(StartRidingRefusal::UnsupportedRider),
            }
            if self.native_vehicle_id(lp, rider).is_some() {
                return Err(StartRidingRefusal::Canceled);
            }
        }
        // Dismount dispatch can also discard, remount or fill the target vehicle.
        self.native_riding_preconditions(lp, rider, vehicle, force, onto_player)?;
        match rider {
            Target::Player => {
                match vehicle {
                    // `ServerPlayer.startRiding` teleports with `Relative.ROTATION`: the
                    // rider keeps their view, whatever the vehicle's yaw.
                    Target::Boat(_) => {}
                    Target::Mob(id) => {
                        if let Some(mob) = lp
                            .common
                            .lv
                            .entities
                            .mobs
                            .iter_mut()
                            .find(|m| m.core.id == id)
                        {
                            mob.extra.flag = false;
                            mob.extra.counter = 0;
                        }
                        lp.common.pl.mount.jump_ticks = 0;
                        lp.common.pl.mount.jump_scale = 0.0;
                    }
                    Target::Stand(id) | Target::Other(id) | Target::General(id) => {
                        let Some(seat) = self.seat(lp, id) else {
                            return Err(StartRidingRefusal::UnsupportedVehicle);
                        };
                        self.board_seat(lp, id, seat);
                        return self.native_seated(lp, rider, vehicle_id);
                    }
                    _ => {}
                }
                lp.common.pl.riding = Some(vehicle_id);
                self.seat_player(lp, vehicle_id);
                self.trigger_player(lp, "minecraft:started_riding");
                self.mounted_player(lp, vehicle_id);
            }
            Target::Mob(id) => {
                sunrise_sim::mobs::riders::link(&mut lp.common.lv.entities.mobs, id, vehicle_id);
                self.seat_mob(lp, id);
                self.break_leash(lp, id, true, false);
            }
            Target::General(id) => {
                let order = self.boarding_order(lp, vehicle_id, id, false);
                if !self.set_general_mount(lp, id, Some((vehicle_id, order))) {
                    return Err(StartRidingRefusal::NoEntity);
                }
                self.note_started_riding(lp, vehicle_id);
            }
            _ => return Err(StartRidingRefusal::UnsupportedRider),
        }
        self.native_seated(lp, rider, vehicle_id)
    }

    /// The mount's last check: the rider sits on the vehicle, or a hook it
    /// dispatched took it off again.
    pub(in crate::game::server_side) fn native_seated(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        rider: Target,
        vehicle_id: u32,
    ) -> Result<(), StartRidingRefusal> {
        if self.native_vehicle_id(lp, rider) == Some(vehicle_id) {
            Ok(())
        } else {
            Err(StartRidingRefusal::Canceled)
        }
    }

    /// Validate the captured relationship at each callback boundary, naming
    /// the first check that fails, in the order the checks have always run.
    pub(in crate::game::server_side) fn native_riding_preconditions(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        rider: Target,
        vehicle: Target,
        force: bool,
        onto_player: bool,
    ) -> Result<u32, StartRidingRefusal> {
        use StartRidingRefusal as R;
        let vehicle_id = match vehicle {
            Target::Mob(id)
            | Target::Boat(id)
            | Target::Cart(id)
            | Target::Stand(id)
            | Target::General(id)
            | Target::Other(id) => id,
            // Only `ride_player` seats a mob on a player (`native_ride_player.rs`), at each
            // re-check too: the plain call refuses a player vehicle.
            Target::Player | Target::Guest(_) if onto_player && matches!(rider, Target::Mob(_)) => {
                self.player_vehicle_id(lp, vehicle).ok_or(R::NoEntity)?
            }
            // `Entity.startRiding` refuses an unsaved vehicle type, the player's, before `force`.
            Target::Player | Target::Guest(_) => return Err(R::PlayerVehicle),
            _ => return Err(R::UnsupportedVehicle),
        };
        if self.entity(lp, vehicle_id).is_none()
            || matches!(rider, Target::Mob(id) if lp.common.lv.entities.mobs.iter().all(|m| m.core.id != id || m.removed))
            || matches!(rider, Target::General(id) if self.general_row(&lp.common, id).is_none())
        {
            return Err(R::NoEntity);
        }
        if !matches!(rider, Target::Player | Target::Mob(_) | Target::General(_)) {
            return Err(R::UnsupportedRider);
        }
        if rider == vehicle {
            return Err(R::SameEntity);
        }
        if self.native_vehicle_id(lp, rider) == Some(vehicle_id) {
            return Err(R::AlreadyRiding);
        }
        if let Target::General(id) = vehicle {
            let slot = self
                .common
                .general_row(&lp.common, id)
                .ok_or(R::NoEntity)?
                .type_slot;
            if super::general::general_type_catalog().save_policy(slot)
                == mod_api::GeneralSavePolicy::NoSave
            {
                return Err(R::UnsupportedVehicle);
            }
        }
        // Intermediate vehicles can be retained objects, not ordinary handles.
        let mut current = Some(vehicle_id);
        for _ in 0..=self.riding_link_limit(lp) {
            let Some(id) = current else { break };
            if rider == Target::Mob(id)
                || rider == Target::General(id)
                || (rider == Target::Player && self.player_vehicle_id(lp, rider) == Some(id))
            {
                return Err(R::Cycle);
            }
            current = self.vehicle_of_any(lp, id);
        }
        if current.is_some() {
            return Err(R::Cycle);
        }
        if !force {
            match rider {
                Target::Player if self.server_acting_sneak(lp) => {
                    return Err(R::CannotRide);
                }
                Target::Mob(id)
                    if lp
                        .common
                        .lv
                        .entities
                        .mobs
                        .iter()
                        .find(|m| m.core.id == id)
                        .is_none_or(|m| {
                            m.extra.boarding_cooldown > 0
                                || matches!(
                                    m.species(),
                                    sunrise_sim::mobs::Species::Warden
                                        | sunrise_sim::mobs::Species::Wither
                                )
                        }) =>
                {
                    return Err(R::CannotRide);
                }
                Target::General(id)
                    if self
                        .common
                        .general_row(&lp.common, id)
                        .is_some_and(|row| row.boarding_cooldown > 0) =>
                {
                    return Err(R::CannotRide);
                }
                _ => {}
            }
        }
        match vehicle {
            Target::Boat(id) => {
                let index = lp
                    .common
                    .lv
                    .entities
                    .boats
                    .iter()
                    .position(|b| b.core.id == id)
                    .ok_or(R::NoEntity)?;
                let full = if force {
                    self.seated_passenger_count(lp, id)
                        >= lp.common.lv.entities.boats[index].max_passengers()
                } else {
                    !self.boat_has_room(lp, index)
                };
                if full {
                    return Err(R::Full);
                }
            }
            Target::Cart(id) => {
                if !lp
                    .common
                    .lv
                    .entities
                    .carts
                    .iter()
                    .any(|cart| cart.core.id == id)
                {
                    return Err(R::NoEntity);
                }
                if self.has_seated_passengers(lp, id) {
                    return Err(R::Full);
                }
            }
            Target::Mob(id) => {
                let mob = lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter()
                    .find(|m| m.core.id == id && m.alive())
                    .ok_or(R::NoEntity)?;
                let (mut players, mut others) = (0usize, 0usize);
                self.any_passenger_seat(lp, id, None, |(_, _, player)| {
                    if player {
                        players += 1;
                    } else {
                        others += 1;
                    }
                    false
                });
                let passengers = players.max(usize::from(mob.rider.is_some())) + others;
                if !force && !sunrise_sim::mobs::riders::can_add_passenger(mob, passengers) {
                    return Err(R::Full);
                }
            }
            Target::Stand(id) | Target::Other(id) | Target::General(id) => {
                if self.seat(lp, id).is_none() {
                    return Err(R::UnsupportedVehicle);
                }
                if !force && self.has_seated_passengers(lp, id) {
                    return Err(R::Full);
                }
            }
            // `Player` keeps `Entity.canAddPassenger`: one passenger unless forced.
            Target::Player | Target::Guest(_) => {
                if !force && self.has_seated_passengers(lp, vehicle_id) {
                    return Err(R::Full);
                }
            }
            _ => return Err(R::UnsupportedVehicle),
        }
        Ok(vehicle_id)
    }

    /// Attempts to board a vehicle through the shared server mount path.
    ///
    /// General rows use the same admission and cancellable mount notifications
    /// as players and mobs. Only the explicit `entity_ride_player` route lets a
    /// mob ride a player; force does not make unsaved vehicles eligible.
    pub fn entity_start_riding(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        entity: EntityRef,
        vehicle: EntityRef,
        force: bool,
    ) -> Result<(), StartRidingRefusal> {
        let rider = self
            .native_entity_target(lp, entity)
            .ok_or(StartRidingRefusal::NoEntity)?;
        let vehicle = self
            .native_entity_target(lp, vehicle)
            .ok_or(StartRidingRefusal::NoEntity)?;
        self.try_start_riding_target(lp, rider, vehicle, force)
    }

    /// Gets the entity off its vehicle (`Entity.stopRiding`), where the
    /// vehicle lets it out, as `/ride ... dismount` does. False when it rode
    /// nothing, a mod's `mob_ride` hook kept it on, or for a stale handle.
    pub fn entity_stop_riding(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> bool {
        let Some(t) = self.native_entity_target(lp, entity) else {
            return false;
        };
        let Some(vehicle) = self.native_vehicle_id(lp, t) else {
            return false;
        };
        match t {
            Target::Mob(id) => self.dismount_mob(lp, id),
            Target::Player | Target::Guest(_) => {
                self.for_player(lp, t, |g, lp| g.stop_riding(lp));
            }
            Target::General(id) => self.dismount_general(lp, id, vehicle),
            _ => return false,
        }
        let stopped = self.native_vehicle_id(lp, t).is_none();
        if stopped {
            self.release_removed_vehicle(lp, vehicle);
        }
        stopped
    }
    pub(in crate::game::server_side) fn dismount_general(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        vehicle: u32,
    ) {
        if self.native_mob_may_ride(lp, id, vehicle, false)
            && self.native_vehicle_id(lp, Target::General(id)) == Some(vehicle)
        {
            self.set_general_mount(lp, id, None);
            self.release_removed_vehicle(lp, vehicle);
        }
    }

    /// `Entity.setRemoved`: stop each direct passenger in list order, not
    /// the reverse order of `ejectPassengers`. A callback can move a later
    /// passenger, so check each edge again before asking it to stop riding.
    pub(in crate::game::server_side) fn dismount_removed_passengers(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        vehicle: u32,
        y: f64,
    ) {
        let passengers = self.seated_passengers(lp, vehicle);
        let own = lp
            .common
            .pl
            .player
            .as_ref()
            .filter(|_| lp.pl.lan_acting.is_none())
            .map(|player| player.entity_id as u32);
        // An own-player edge that has no seat entry still needs to dismount.
        if let Some(own) = own
            && lp.common.pl.riding == Some(vehicle)
            && !passengers
                .iter()
                .any(|&(_, id, player)| player && id == own)
        {
            self.stop_riding_from_removed_vehicle(lp, vehicle, y);
        }
        for (_, id, player) in passengers {
            if player {
                let target = if own == Some(id) {
                    Some(Target::Player)
                } else {
                    self.player_vehicle(lp, id)
                };
                if let Some(target) = target
                    && self.native_vehicle_id(lp, target) == Some(vehicle)
                {
                    self.for_player(lp, target, |g, lp| {
                        g.stop_riding_from_removed_vehicle(lp, vehicle, y)
                    });
                }
            } else if self.native_vehicle_id(lp, Target::Mob(id)) == Some(vehicle) {
                self.dismount_mob_from_removed_vehicle(lp, id, y);
            } else if self.native_vehicle_id(lp, Target::General(id)) == Some(vehicle) {
                self.dismount_general(lp, id, vehicle);
            }
        }
    }

    pub(in crate::game::server_side) fn dismount_general_passengers(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        vehicle: u32,
    ) {
        let mut passengers: Vec<_> = self
            .common
            .general_passengers(&lp.common, vehicle)
            .map(|row| (row.vehicle_order, row.core.id))
            .collect();
        passengers.sort_unstable();
        for (_, rider) in passengers.into_iter().rev() {
            if self.native_vehicle_id(lp, Target::General(rider)) == Some(vehicle) {
                self.dismount_general(lp, rider, vehicle);
            }
        }
    }

    /// Gets every passenger off the entity (`Entity.ejectPassengers`), last
    /// first as vanilla walks the list, so `mob_ride` hears them in its
    /// order. False when nothing rode it, or for a stale handle.
    pub fn entity_eject_passengers(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> bool {
        // Dismount hooks may change the live seat list, so take the initial handles first.
        let mut passengers = Vec::new();
        if self
            .entity_visit_passengers(lp, entity, &mut |rider| {
                passengers.push(rider);
                ControlFlow::Continue(())
            })
            .is_err()
        {
            return false;
        }
        let mut any = false;
        for p in passengers.into_iter().rev() {
            any |= self.entity_stop_riding(lp, p);
        }
        any
    }
}

impl crate::game::ServerGame<'_> {
    /// What the entity rides (`Entity.getVehicle`), if its vehicle has a handle.
    pub fn entity_vehicle(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> Option<EntityRef> {
        let target = self.native_entity_target(lp, entity)?;
        self.entity(lp, self.native_vehicle_id(lp, target)?)
    }

    /// Whether the entity rides another object, even one without a handle.
    pub fn entity_is_passenger(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> Option<bool> {
        let target = self.native_entity_target(lp, entity)?;
        let vehicle = self.native_vehicle_id(lp, target);
        Some(vehicle.is_some())
    }

    /// Whether the HUD draws this entity's hearts while the local player rides it
    /// (`Entity.showVehicleHealth`, which is `instanceof LivingEntity`).
    pub fn entity_shows_vehicle_health(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> Option<bool> {
        Some(self.native_entity_target(lp, entity)?.is_living())
    }

    /// The lowest vehicle under the entity (`Entity.getRootVehicle`): the
    /// entity itself when it rides nothing. Off-level intermediaries are traversed;
    /// an off-level root or a cycle returns no handle, never a descendant substitute.
    pub(in crate::game) fn entity_root_vehicle(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> Option<EntityRef> {
        let target = self.native_entity_target(lp, entity)?;
        self.entity(lp, self.native_root_vehicle_id(lp, entity.id(), target)?)
    }

    /// `Entity.getPassengers`: resident handles in boarding order.
    pub fn entity_visit_passengers(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: EntityRef,
        visit: &mut dyn FnMut(EntityRef) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>, EntityReadError> {
        self.native_server_entity_target(lp, entity)?;
        Ok(self.visit_ordered_passengers(lp, entity.id(), |seat| {
            self.entity(lp, seat.id)
                .map_or(ControlFlow::Continue(()), &mut *visit)
        }))
    }

    /// Whether any object rides the entity, even one without a handle.
    pub fn entity_is_vehicle(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> Option<bool> {
        self.native_entity_target(lp, entity)?;
        Some(self.has_seated_passengers(lp, entity.id()))
    }

    /// `Entity.getIndirectPassengers`: traverse retained riders, but lend only resident handles.
    pub(in crate::game) fn entity_visit_indirect_passengers(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: EntityRef,
        visit: &mut dyn FnMut(EntityRef) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>, EntityReadError> {
        self.native_server_entity_target(lp, entity)?;
        Ok(visit_passenger_tree(
            entity.id(),
            |vehicle, after| self.next_passenger_seat(lp, vehicle, after),
            |rider| self.seated_passenger_vehicle(lp, rider),
            |rider| {
                self.entity(lp, rider)
                    .map_or(ControlFlow::Continue(()), &mut *visit)
            },
        ))
    }

    /// Follow full object links, returning no root for a cycle without allocating a visited set.
    pub(in crate::game) fn native_root_vehicle_id(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
        target: Target,
    ) -> Option<u32> {
        let mut root = id;
        let mut next = self.native_vehicle_id(lp, target);
        for _ in 0..=self.riding_link_limit(lp) {
            let Some(vehicle) = next else {
                return Some(root);
            };
            root = vehicle;
            next = self.vehicle_of_any(lp, vehicle);
        }
        None
    }

    /// The number of objects that could themselves have a mount, bounding a
    /// walk of valid links. Only mobs, general rows and players can be riders.
    pub(in crate::game) fn riding_link_limit(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> usize {
        lp.common.lv.entities.mobs.len()
            + lp.common.lv.persist.off_level.len()
            + lp.common.lv.entities.general.rows.len()
            + self
                .server
                .lan
                .as_ref()
                .map_or(0, |host| host.hub.guests.len())
            + 1
    }
}

use sunrise_gameplay_common::game::tables::GameItems as _;

use sunrise_gameplay_common::game::tables::WorldTablesExt as _;

use sunrise_gameplay_common::game::boats_common::BoatsCommonGameExt1 as _;

use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt2 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt2 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt5 as _;

use sunrise_gameplay_common::game::native_server::NativeServerGameExt1 as _;

#[cfg(test)]
pub mod tests {
    use super::super::{commands::Target, native_entity_refs::tests::fixture_resident_column};
    use crate::game::ServerGame;
    use mod_api::{
        self, EntityMountEvent, EntityReadError, EntityRef, EntityUnleashEvent, Flow, Hooks,
        LivingRef, ServerHost, StartRidingRefusal,
    };
    use std::{
        ops::ControlFlow,
        sync::{Arc, Mutex},
    };
    use sunrise_core::geometry::Vec3;
    use sunrise_gameplay_common::game::{
        SideGame as _,
        native_entity_refs_common::{
            NativeEntityRefsCommonGameExt1 as _, NativeEntityRefsCommonGameExt5 as _,
        },
        native_server::NativeServerGameExt1 as _,
    };
    use sunrise_level::chunk::Chunk;
    use sunrise_sim::mobs::Mob;

    fn collect_entity_visit<E>(
        visit: impl FnOnce(&mut dyn FnMut(EntityRef) -> ControlFlow<()>) -> Result<ControlFlow<()>, E>,
    ) -> Result<Vec<EntityRef>, E> {
        let mut entities = Vec::new();
        let _ = visit(&mut |entity| {
            entities.push(entity);
            ControlFlow::Continue(())
        })?;
        Ok(entities)
    }

    pub(in crate::game) struct MountObserver(pub(in crate::game) Arc<Mutex<Vec<bool>>>);
    #[mod_api::__subscriptions]
    impl Hooks for MountObserver {
        fn entity_mount(&self, _: &mut dyn ServerHost, event: &mut EntityMountEvent<'_>) -> Flow {
            self.0.lock().unwrap().push(event.mounting);
            if event.mounting {
                Flow::Continue
            } else {
                Flow::Cancel
            }
        }
    }

    #[derive(Debug, PartialEq)]
    pub(in crate::game) struct SeatMountPayload {
        pub(in crate::game) entity: u32,
        pub(in crate::game) kind: String,
        pub(in crate::game) vehicle: u32,
        pub(in crate::game) vehicle_kind: String,
        pub(in crate::game) mounting: bool,
    }

    pub(in crate::game) struct SeatMountObserver {
        pub(in crate::game) events: Arc<Mutex<Vec<SeatMountPayload>>>,
        pub(in crate::game) cancel: Arc<std::sync::atomic::AtomicBool>,
    }
    #[mod_api::__subscriptions]
    impl Hooks for SeatMountObserver {
        fn entity_mount(&self, _: &mut dyn ServerHost, event: &mut EntityMountEvent<'_>) -> Flow {
            self.events.lock().unwrap().push(SeatMountPayload {
                entity: event.entity,
                kind: event.kind.into(),
                vehicle: event.vehicle,
                vehicle_kind: event.vehicle_kind.into(),
                mounting: event.mounting,
            });
            if self.cancel.load(std::sync::atomic::Ordering::SeqCst) {
                Flow::Cancel
            } else {
                Flow::Continue
            }
        }
    }

    #[test]
    #[ignore = "daily"]
    fn generic_seat_mount_payloads_cancellation_and_capacity() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use sunrise_sim::entities::ArmorStand;

        let events = Arc::new(Mutex::new(Vec::new()));
        let cancel = Arc::new(AtomicBool::new(false));
        let mods: mod_api::Mods = vec![mod_api::ModEntry::new(
            "seat_mount_observer",
            Box::new(SeatMountObserver {
                events: events.clone(),
                cancel: cancel.clone(),
            }),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            super::super::native_entity_refs::tests::with_game(|game| {
                game.with_turn(|game, lp| {
                    fixture_resident_column(&mut lp.common.lv.world, (0, 0));
                    game.options.dedicated = Some(Vec::new());
                    for (index, vehicle_kind) in [
                        "minecraft:armor_stand",
                        "minecraft:block_display",
                        "minecraft:item_display",
                        "minecraft:text_display",
                        "minecraft:marker",
                        "minecraft:interaction",
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        let id = 200 + index as u32 * 3;
                        if vehicle_kind == "minecraft:armor_stand" {
                            lp.common.lv.entities.armor_stands.push(ArmorStand::new(
                                id,
                                Vec3::ZERO,
                                0.0,
                            ));
                        } else {
                            lp.lv.others.0.push(super::super::commands::OtherEntity {
                                size_answer: None,
                                attachment_lifetime: Default::default(),
                                knot_check: None,
                                eye: None,
                                join: Default::default(),
                                display: None,
                                interaction: None,
                                id,
                                kind: vehicle_kind.into(),
                                position: Vec3::ZERO,
                                yaw: 0.0,
                                pitch: 0.0,
                            });
                        }
                        let vehicle = game.entity(lp, id).unwrap();
                        let rider = add_mob(game, lp, id + 1, "minecraft:zombie", Vec3::ZERO);
                        let second = add_mob(game, lp, id + 2, "minecraft:skeleton", Vec3::ZERO);
                        let payload = |entity, kind: &str, mounting| SeatMountPayload {
                            entity,
                            kind: kind.into(),
                            vehicle: id,
                            vehicle_kind: vehicle_kind.into(),
                            mounting,
                        };
                        events.lock().unwrap().clear();
                        if vehicle_kind == "minecraft:marker" {
                            // Marker.couldAcceptPassenger refuses even a forced mount,
                            // before the cancellable mount notification.
                            assert!(game.entity_start_riding(lp, rider, vehicle, false).is_err());
                            assert!(game.entity_start_riding(lp, rider, vehicle, true).is_err());
                            assert_eq!(rider.vehicle(&game.at_ref(lp)), None);
                            assert_eq!(
                                collect_entity_visit(
                                    |visit| vehicle.visit_passengers(&game.at_ref(lp), visit)
                                ),
                                Ok(vec![])
                            );
                            assert!(events.lock().unwrap().is_empty());
                            continue;
                        }

                        // A canceled handle write reports the type but changes neither side.
                        cancel.store(true, Ordering::SeqCst);
                        assert!(game.entity_start_riding(lp, rider, vehicle, false).is_err());
                        assert_eq!(rider.vehicle(&game.at_ref(lp)), None);
                        assert_eq!(
                            collect_entity_visit(
                                |visit| vehicle.visit_passengers(&game.at_ref(lp), visit)
                            ),
                            Ok(vec![])
                        );
                        assert_eq!(
                            *events.lock().unwrap(),
                            [payload(id + 1, "minecraft:zombie", true)]
                        );

                        cancel.store(false, Ordering::SeqCst);
                        assert!(game.entity_start_riding(lp, rider, vehicle, false).is_ok());
                        assert_eq!(rider.vehicle(&game.at_ref(lp)), Some(vehicle));
                        // Default Entity.canAddPassenger requires an empty seat. No hook for refusal.
                        assert!(
                            game.entity_start_riding(lp, second, vehicle, false)
                                .is_err()
                        );
                        assert_eq!(second.vehicle(&game.at_ref(lp)), None);
                        assert_eq!(
                            collect_entity_visit(
                                |visit| vehicle.visit_passengers(&game.at_ref(lp), visit)
                            ),
                            Ok(vec![rider])
                        );
                        assert_eq!(events.lock().unwrap().len(), 2);
                        // /ride uses the same forced path, which permits more generic passengers.
                        assert!(game.entity_start_riding(lp, second, vehicle, true).is_ok());
                        assert_eq!(second.vehicle(&game.at_ref(lp)), Some(vehicle));
                        assert_eq!(
                            collect_entity_visit(
                                |visit| vehicle.visit_passengers(&game.at_ref(lp), visit)
                            ),
                            Ok(vec![rider, second])
                        );

                        cancel.store(true, Ordering::SeqCst);
                        assert!(!game.entity_stop_riding(lp, rider));
                        assert_eq!(rider.vehicle(&game.at_ref(lp)), Some(vehicle));
                        assert_eq!(
                            collect_entity_visit(
                                |visit| vehicle.visit_passengers(&game.at_ref(lp), visit)
                            ),
                            Ok(vec![rider, second])
                        );
                        cancel.store(false, Ordering::SeqCst);
                        assert!(game.entity_stop_riding(lp, rider));
                        assert!(game.entity_stop_riding(lp, second));
                        assert_eq!(rider.vehicle(&game.at_ref(lp)), None);
                        assert_eq!(second.vehicle(&game.at_ref(lp)), None);
                        assert_eq!(
                            collect_entity_visit(
                                |visit| vehicle.visit_passengers(&game.at_ref(lp), visit)
                            ),
                            Ok(vec![])
                        );
                        assert_eq!(
                            *events.lock().unwrap(),
                            [
                                payload(id + 1, "minecraft:zombie", true),
                                payload(id + 1, "minecraft:zombie", true),
                                payload(id + 2, "minecraft:skeleton", true),
                                payload(id + 1, "minecraft:zombie", false),
                                payload(id + 1, "minecraft:zombie", false),
                                payload(id + 2, "minecraft:skeleton", false),
                            ]
                        );
                    }
                })
            });
        });
    }

    pub(in crate::game) struct UnleashObserver(pub(in crate::game) Arc<Mutex<u32>>);
    #[mod_api::__subscriptions]
    impl Hooks for UnleashObserver {
        fn entity_unleash(&self, _: &mut dyn ServerHost, _: &mut EntityUnleashEvent<'_>) {
            *self.0.lock().unwrap() += 1;
        }
    }

    #[test]
    #[ignore = "daily"]
    fn canceled_dismount_keeps_old_mount_and_mount_hook_fires_once() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let mods: mod_api::Mods = vec![mod_api::ModEntry::new(
            "mount_observer",
            Box::new(MountObserver(events.clone())),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            super::super::native_entity_refs::tests::with_resident_game(|game| {
                game.with_turn(|game, lp| {
                    game.options.dedicated = Some(Vec::new());
                    for id in [40, 41, 42] {
                        let kind = game.res.mob_types().get("minecraft:pig").unwrap().clone();
                        lp.common
                            .lv
                            .entities
                            .mobs
                            .push(Mob::new(id, kind, Vec3::ZERO, 0.0));
                    }
                    assert!(game.start_riding_target(lp, Target::Mob(40), Target::Mob(41), true));
                    assert!(!game.start_riding_target(lp, Target::Mob(40), Target::Mob(42), true));
                    assert_eq!(lp.common.lv.entities.mobs[0].extra.mount, Some(41));
                    assert_eq!(*events.lock().unwrap(), [true, true, false]);
                })
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn full_vehicle_checks_distinguish_forced_mobs_from_storage_limits() {
        use super::super::boats_common::Boat;
        let events = Arc::new(Mutex::new(Vec::new()));
        let mods: mod_api::Mods = vec![mod_api::ModEntry::new(
            "mount_observer",
            Box::new(MountObserver(events.clone())),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            super::super::native_entity_refs::tests::with_resident_game(|game| {
                game.with_turn(|game, lp| {
                game.options.dedicated = Some(Vec::new());
                game.ui.registries.permission = 4;
                for (id, name) in [
                    (40, "minecraft:zombie"),
                    (41, "minecraft:pig"),
                    (42, "minecraft:sheep"),
                    (43, "minecraft:cow"),
                ] {
                    let kind = game.res.mob_types().get(name).unwrap().clone();
                    lp.common.lv
                        .entities
                        .mobs
                        .push(Mob::new(id, kind, Vec3::ZERO, 0.0));
                }
                lp.common.lv
                    .entities
                    .boats
                    .push(Boat::new(44, "oak".into(), Vec3::ZERO, 0.0));
                let pig =
                    "ride @e[type=minecraft:zombie,limit=1] mount @e[type=minecraft:pig,limit=1]";
                let boat = "ride @e[type=minecraft:zombie,limit=1] mount @e[type=minecraft:oak_boat,limit=1]";
                assert!(game.run_command(lp, pig));
                lp.common.lv.entities.mobs[0].extra.mount = None;
                lp.common.lv.entities.mobs[1].extra.rider = None;
                assert!(game.run_command(lp, boat));
                lp.common.lv.entities.mobs[0].extra.mount = None;
                lp.common.lv.entities.mobs[2].extra.mount = Some(41);
                lp.common.lv.entities.mobs[1].extra.rider = Some(42);
                lp.common.lv.entities.mobs[3].extra.mount = Some(44);
                add_riding_guest(game, lp);
                game.server
                    .lan
                    .as_mut()
                    .unwrap()
                    .hub
                    .guests
                    .update(0, |guest| guest.vehicle = Some(44));
                events.lock().unwrap().clear();
                let rider = game.entity(lp, 40).unwrap();
                for id in [41, 44] {
                    let vehicle = game.entity(lp, id).unwrap();
                    assert_eq!(
                        game.entity_start_riding(lp, rider, vehicle, false),
                        Err(StartRidingRefusal::Full),
                        "vehicle {id} is full"
                    );
                }
                // Boats keep their storage limit even for commands and forced handles.
                assert!(!game.run_command(lp, boat));
                let vehicle = game.entity(lp, 44).unwrap();
                assert_eq!(
                    game.entity_start_riding(lp, rider, vehicle, true),
                    Err(StartRidingRefusal::Full)
                );
                assert!(events.lock().unwrap().is_empty());
                // /ride forces mob boarding: capacity alone must not suppress its hook.
                assert!(game.run_command(lp, pig));
                assert_eq!(*events.lock().unwrap(), [true]);
                assert_eq!(lp.common.lv.entities.mobs[0].extra.mount, Some(41));
                assert_eq!(lp.common.lv.entities.mobs[2].extra.mount, Some(41));
            })
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn camel_admits_multiple_mob_passengers_but_not_a_fourth() {
        super::super::native_entity_refs::tests::with_resident_game(|game| {
            game.with_turn(|game, lp| {
                for (id, name) in [
                    (70, "minecraft:camel"),
                    (71, "minecraft:camel_husk"),
                    (72, "minecraft:happy_ghast"),
                ] {
                    let kind = game.res.mob_types().get(name).unwrap().clone();
                    lp.common
                        .lv
                        .entities
                        .mobs
                        .push(Mob::new(id, kind, Vec3::ZERO, 0.0));
                }
                for id in 73..=76 {
                    let kind = game.res.mob_types().get("minecraft:pig").unwrap().clone();
                    lp.common
                        .lv
                        .entities
                        .mobs
                        .push(Mob::new(id, kind, Vec3::ZERO, 0.0));
                }
                // Capacity counts real player bodies, not an unbound `riding` pointer.
                let player = add_riding_guest(game, lp);
                let player_id = player.entity().id() as i32;
                game.server
                    .lan
                    .as_mut()
                    .unwrap()
                    .hub
                    .guests
                    .update(0, |guest| guest.vehicle = Some(70));
                assert!(game.start_riding_target(lp, Target::Mob(73), Target::Mob(70), false));
                assert!(game.start_riding_target(lp, Target::Mob(74), Target::Mob(70), false));
                assert!(!game.start_riding_target(lp, Target::Mob(75), Target::Mob(70), false));
                let mut riding = sunrise_sim::lan::entity::Riding::default();
                game.lan_riding(lp, &[(70, player_id)], &mut riding);
                assert_eq!(riding.passengers(70), &[player_id, 73, 74]);
                // Force bypasses mob capacity, without losing any existing passenger.
                assert!(game.start_riding_target(lp, Target::Mob(75), Target::Mob(70), true));
                game.lan_riding(lp, &[(70, player_id)], &mut riding);
                assert_eq!(riding.passengers(70), &[player_id, 73, 74, 75]);
                game.dismount_mob(lp, 73);
                game.dismount_mob(lp, 74);
                game.dismount_mob(lp, 75);
                game.server
                    .lan
                    .as_mut()
                    .unwrap()
                    .hub
                    .guests
                    .update(0, |guest| guest.vehicle = None);
                for vehicle in [70, 71, 72] {
                    let capacity = if vehicle == 72 { 4 } else { 3 };
                    // Entity.removePassenger sets a 60-tick boarding cooldown. Fresh
                    // riders isolate canAddPassenger from that unrelated refusal.
                    let first = 100 + vehicle * 10;
                    for id in first..=first + capacity {
                        let kind = game.res.mob_types().get("minecraft:pig").unwrap().clone();
                        lp.common
                            .lv
                            .entities
                            .mobs
                            .push(Mob::new(id, kind, Vec3::ZERO, 0.0));
                    }
                    for rider in first..first + capacity {
                        assert!(
                            game.start_riding_target(
                                lp,
                                Target::Mob(rider),
                                Target::Mob(vehicle),
                                false
                            ),
                            "ordinary passenger {rider} must fit vehicle {vehicle}"
                        );
                    }
                    assert!(
                        !game.start_riding_target(
                            lp,
                            Target::Mob(first + capacity),
                            Target::Mob(vehicle),
                            false
                        ),
                        "a fresh passenger must not fit beyond vehicle {vehicle}'s capacity"
                    );
                    for rider in first..first + capacity {
                        game.dismount_mob(lp, rider);
                    }
                }
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn boat_and_cart_interactions_use_shared_mount_path() {
        use super::super::{
            InteractTarget,
            boats_common::Boat,
            minecarts::{CartKind, Minecart},
        };
        use sunrise_sim::motion::PlayerMotion;
        super::super::native_entity_refs::tests::with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let console_body = Box::new(PlayerMotion::new(game.motion, Vec3::ZERO));
                game.with_console_body(lp, console_body, |game, lp| {
                    lp.common.pl.yaw = 10.0;
                    lp.common
                        .lv
                        .entities
                        .boats
                        .push(Boat::new(60, "oak".into(), Vec3::ZERO, 45.0));
                    assert!(game.interact_boat(
                        lp,
                        Some(InteractTarget {
                            id: 60,
                            location: [0.0; 3]
                        })
                    ));
                    assert_eq!(lp.common.pl.riding, Some(60));
                    assert_eq!(lp.common.pl.yaw, 10.0, "mounting keeps the rider's view");
                    lp.common.pl.riding = None;
                    lp.common.lv.entities.carts.push(Minecart::new(
                        61,
                        CartKind::Rideable,
                        Vec3::ZERO,
                    ));
                    assert!(game.interact_cart(
                        lp,
                        Some(InteractTarget {
                            id: 61,
                            location: [0.0; 3]
                        })
                    ));
                    assert_eq!(lp.common.pl.riding, Some(61));
                })
            })
        });
    }

    /// `Entity.showVehicleHealth` is `instanceof LivingEntity`: a horse shows its hearts, a
    /// boat does not.
    #[test]
    #[ignore = "daily"]
    fn a_living_vehicle_shows_its_health_and_a_boat_does_not() {
        use super::super::boats_common::Boat;
        super::super::native_entity_refs::tests::with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let kind = game.res.mob_types().get("minecraft:horse").unwrap().clone();
                lp.common
                    .lv
                    .entities
                    .mobs
                    .push(Mob::new(70, kind, Vec3::ZERO, 0.0));
                lp.common
                    .lv
                    .entities
                    .boats
                    .push(Boat::new(71, "oak".into(), Vec3::ZERO, 0.0));
                let host = game.at_ref(lp);
                let shows = |id| game.entity(lp, id).unwrap().shows_vehicle_health(&host);
                assert_eq!(shows(70), Some(true));
                assert_eq!(shows(71), Some(false));
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn handles_reject_held_out_and_stale_entities() {
        super::super::native_entity_refs::tests::with_resident_game(|game| {
            game.with_turn(|game, lp| {
                for id in [50, 51] {
                    let kind = game.res.mob_types().get("minecraft:pig").unwrap().clone();
                    lp.common
                        .lv
                        .entities
                        .mobs
                        .push(Mob::new(id, kind, Vec3::ZERO, 0.0));
                }
                let rider = game.entity(lp, 50).unwrap();
                let vehicle = game.entity(lp, 51).unwrap();
                let stale = mod_api::EntityRef::new(
                    mod_api::WorldEpoch::new(rider.epoch().get().wrapping_add(1)),
                    rider.id(),
                );
                assert!(game.entity_start_riding(lp, stale, vehicle, true).is_err());
                game.server.held_out.push(51);
                assert!(game.entity_start_riding(lp, rider, vehicle, true).is_err());
                game.server.held_out.pop();
                assert!(game.entity_start_riding(lp, rider, vehicle, true).is_ok());
                assert_eq!(lp.common.lv.entities.mobs[0].extra.mount, Some(51));
            })
        });
    }

    fn new_riding_guest(conn: u32, uuid: u128) -> sunrise_sim::lan::guest::Guest {
        use std::sync::{atomic::AtomicI32, mpsc};
        use sunrise_protocol::packets::configuration::ClientInformation;
        use sunrise_sim::lan::{Joined, PlayerSender, guest::Guest};

        let (tx, _rx) = mpsc::channel();
        let mut guest = Guest::new(
            sunrise_sim::lan::TestSlab::new().alloc(),
            Joined {
                conn,
                uuid,
                name: "guest".into(),
                properties: Vec::new(),
                info: ClientInformation::new(8),
                brand: String::new(),
                sender: PlayerSender::new(tx, Arc::default()),
                latency: Arc::new(AtomicI32::new(0)),
                address: "127.0.0.1:1".parse().unwrap(),
                expected: false,
            },
            20,
            [0.0; 3],
            8,
        );
        guest.placed = true;
        guest
    }

    /// Opens a fixture LAN host with one placed guest (UUID 123, conn 1).
    fn add_riding_guest(
        game: &mut ServerGame<'_>,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> mod_api::PlayerRef {
        use sunrise_sim::lan::{NetConfig, hub::HubConfig};

        let settings = super::super::lan::LanSettings {
            port: 0,
            guest_commands: false,
            force_game_mode: false,
        };
        let net = NetConfig {
            announce: false,
            ..NetConfig::lan(0, "EntityRidingTest".into(), 2)
        };
        let config = HubConfig {
            default_game_mode: 0,
            guest_commands: false,
            force_game_mode: false,
            hardcore: false,
            view_distance: 10,
            simulation_distance: 10,
            dimension: "minecraft:overworld".into(),
            allow_flight: false,
            seed: 0,
            max_players: 2,
            integrated: false,
            levels: Default::default(),
            level_seeds: Default::default(),
        };
        game.lan_host(lp, settings, net, config).unwrap();
        let mut guest = new_riding_guest(1, 123);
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
        let lan = game.server.lan.as_mut().unwrap();
        lan.hub.guests.push(guest, &mut game.server.players);
        game.player(lp, 123).unwrap()
    }

    fn add_mob(
        game: &mut ServerGame<'_>,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        name: &str,
        at: Vec3,
    ) -> EntityRef {
        let kind = game.res.mob_types().get(name).unwrap().clone();
        lp.common.lv.entities.mobs.push(Mob::new(id, kind, at, 0.0));
        game.entity(lp, id).unwrap()
    }
    pub(in crate::game::server_side) fn stale(entity: EntityRef) -> EntityRef {
        EntityRef::new(
            mod_api::WorldEpoch::new(entity.epoch().get().wrapping_add(1)),
            entity.id(),
        )
    }
    /// A floor of stone at y 63 around the origin, with air above it.
    pub(in crate::game::server_side) fn lay_floor(
        game: &mut crate::game::ServerGame<'_>,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        for (x, z) in [(-1, -1), (-1, 0), (0, -1), (0, 0)] {
            lp.common
                .lv
                .world
                .chunks
                .insert((x, z), Arc::new(Chunk::empty(x, z)));
        }
        let stone = game
            .pack
            .assets
            .registry
            .default_state("minecraft:stone")
            .unwrap();
        for x in -4..=4 {
            for z in -4..=4 {
                lp.common.lv.world.set(x, 63, z, stone).unwrap();
            }
        }
    }

    #[test]
    #[ignore = "daily"]
    fn a_nested_tree_lists_passengers_depth_first_and_shares_its_root() {
        super::super::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
                fixture_resident_column(&mut lp.common.lv.world, (0, 0));
                let camel = add_mob(game, lp, 80, "minecraft:camel", Vec3::ZERO);
                let first = add_mob(game, lp, 81, "minecraft:pig", Vec3::ZERO);
                let second = add_mob(game, lp, 82, "minecraft:pig", Vec3::ZERO);
                let top = add_mob(game, lp, 83, "minecraft:zombie", Vec3::ZERO);
                let apart = add_mob(game, lp, 84, "minecraft:cow", Vec3::ZERO);
                for (rider, vehicle) in [(81, 80), (82, 80), (83, 81)] {
                    assert!(game.start_riding_target(
                        lp,
                        Target::Mob(rider),
                        Target::Mob(vehicle),
                        true
                    ));
                }
                assert_eq!(
                    collect_entity_visit(|visit| camel.visit_passengers(&game.at_ref(lp), visit)),
                    Ok(vec![first, second])
                );
                assert_eq!(
                    collect_entity_visit(
                        |visit| camel.visit_indirect_passengers(&game.at_ref(lp), visit)
                    ),
                    Ok(vec![first, top, second])
                );
                assert_eq!(
                    collect_entity_visit(
                        |visit| first.visit_indirect_passengers(&game.at_ref(lp), visit)
                    ),
                    Ok(vec![top])
                );
                assert_eq!(
                    top.visit_indirect_passengers(&game.at_ref(lp), &mut |_| panic!(
                        "empty tree visited"
                    )),
                    Ok(ControlFlow::Continue(()))
                );

                assert_eq!(
                    top.is_passenger_of_same_vehicle(&game.at_ref(lp), second),
                    Some(true)
                );
                assert_eq!(
                    top.is_passenger_of_same_vehicle(&game.at_ref(lp), camel),
                    Some(true)
                );
                assert_eq!(
                    top.is_passenger_of_same_vehicle(&game.at_ref(lp), apart),
                    Some(false)
                );
                assert_eq!(
                    apart.is_passenger_of_same_vehicle(&game.at_ref(lp), apart),
                    Some(true)
                );
                assert_eq!(
                    top.is_passenger_of_same_vehicle(&game.at_ref(lp), stale(camel)),
                    None
                );
                assert_eq!(
                    stale(camel).visit_indirect_passengers(&game.at_ref(lp), &mut |_| panic!(
                        "stale tree visited"
                    )),
                    Err(EntityReadError::Stale)
                );
                assert_eq!(stale(camel).controlling_passenger(&game.at_ref(lp)), None);
                // Dying is not removal: a dead first passenger still owns its place.
                game.mob_object_mut(lp, 81).unwrap().health = 0.0;
                assert_eq!(
                    collect_entity_visit(|visit| camel.visit_passengers(&game.at_ref(lp), visit)),
                    Ok(vec![first, second])
                );
                assert_eq!(
                    camel
                        .controlling_passenger(&game.at_ref(lp))
                        .map(|r| r.entity()),
                    Some(first)
                );
                game.mob_object_mut(lp, 81).unwrap().health = 1.0;
                let index = lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter()
                    .position(|m| m.core.id == 81)
                    .unwrap();
                let ghost = lp.common.lv.entities.mobs.remove(index);
                lp.common.lv.persist.off_level.insert(
                    81,
                    sunrise_gameplay_common::game::entity_memory::OffLevel::Mob(ghost),
                );
                assert!(game.entity(lp, 81).is_none());
                assert_eq!(
                    collect_entity_visit(|visit| camel.visit_passengers(&game.at_ref(lp), visit)),
                    Ok(vec![second])
                );
                assert_eq!(
                    camel.controlling_passenger(&game.at_ref(lp)),
                    None,
                    "never skip the actual first rider"
                );
                assert_eq!(
                    top.vehicle(&game.at_ref(lp)),
                    None,
                    "off-level vehicle has no public handle"
                );
                assert_eq!(top.is_passenger(&game.at_ref(lp)), Some(true));
                assert_eq!(top.root_vehicle(&game.at_ref(lp)), Some(camel));
                assert_eq!(
                    collect_entity_visit(
                        |visit| camel.visit_indirect_passengers(&game.at_ref(lp), visit)
                    ),
                    Ok(vec![top, second])
                );
                let mut visited = None;
                assert_eq!(
                    camel.visit_indirect_passengers(&game.at_ref(lp), &mut |rider| {
                        assert!(visited.replace(rider).is_none());
                        ControlFlow::Break(())
                    }),
                    Ok(ControlFlow::Break(()))
                );
                assert_eq!(visited, Some(top));
                assert_eq!(
                    first.is_passenger(&game.at_ref(lp)),
                    None,
                    "retained objects cannot revive stale handles"
                );
                let index = lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter()
                    .position(|m| m.core.id == 82)
                    .unwrap();
                let ghost = lp.common.lv.entities.mobs.remove(index);
                lp.common.lv.persist.off_level.insert(
                    82,
                    sunrise_gameplay_common::game::entity_memory::OffLevel::Mob(ghost),
                );
                assert_eq!(
                    collect_entity_visit(|visit| camel.visit_passengers(&game.at_ref(lp), visit)),
                    Ok(Vec::new())
                );
                assert_eq!(
                    camel.is_vehicle(&game.at_ref(lp)),
                    Some(true),
                    "ghost-only children still ride"
                );
                assert_eq!(
                    collect_entity_visit(
                        |visit| camel.visit_indirect_passengers(&game.at_ref(lp), visit)
                    ),
                    Ok(vec![top])
                );
                let index = lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter()
                    .position(|m| m.core.id == 80)
                    .unwrap();
                let ghost = lp.common.lv.entities.mobs.remove(index);
                lp.common.lv.persist.off_level.insert(
                    80,
                    sunrise_gameplay_common::game::entity_memory::OffLevel::Mob(ghost),
                );
                assert_eq!(
                    top.root_vehicle(&game.at_ref(lp)),
                    None,
                    "an off-level root is not its resident descendant"
                );
                game.mob_object_mut(lp, 84).unwrap().extra.mount = Some(80);
                assert_eq!(
                    top.is_passenger_of_same_vehicle(&game.at_ref(lp), apart),
                    Some(true)
                );
                assert_eq!(apart.root_vehicle(&game.at_ref(lp)), None);
                assert_eq!(
                    top.is_passenger_of_same_vehicle(&game.at_ref(lp), top),
                    Some(true)
                );
                assert_eq!(stale(top).root_vehicle(&game.at_ref(lp)), None);
                assert_eq!(stale(top).is_passenger(&game.at_ref(lp)), None);
                assert_eq!(stale(top).is_vehicle(&game.at_ref(lp)), None);
                let other_root = add_mob(game, lp, 85, "minecraft:cow", Vec3::ZERO);
                let index = lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter()
                    .position(|m| m.core.id == other_root.id())
                    .unwrap();
                let ghost = lp.common.lv.entities.mobs.remove(index);
                lp.common.lv.persist.off_level.insert(
                    85,
                    sunrise_gameplay_common::game::entity_memory::OffLevel::Mob(ghost),
                );
                lp.common.lv.persist.uuids.insert(80, [1, 2, 3, 4]);
                lp.common.lv.persist.uuids.insert(85, [1, 2, 3, 4]);
                game.mob_object_mut(lp, 84).unwrap().extra.mount = Some(85);
                assert_eq!(
                    top.is_passenger_of_same_vehicle(&game.at_ref(lp), apart),
                    Some(false),
                    "equal UUIDs are not the same object root"
                );
                // The topology walk must not truncate a valid tree at an arbitrary depth.
                let root = add_mob(game, lp, 200, "minecraft:pig", Vec3::ZERO);
                let mut leaf = root;
                for id in 201..=270 {
                    let rider = add_mob(game, lp, id, "minecraft:pig", Vec3::ZERO);
                    game.mob_object_mut(lp, id).unwrap().extra.mount = Some(leaf.id());
                    leaf = rider;
                }
                assert_eq!(leaf.root_vehicle(&game.at_ref(lp)), Some(root));
                game.mob_object_mut(lp, 200).unwrap().extra.mount = Some(leaf.id());
                assert_eq!(
                    leaf.root_vehicle(&game.at_ref(lp)),
                    None,
                    "cycles have no root"
                );
                assert_eq!(
                    collect_entity_visit(
                        |visit| root.visit_indirect_passengers(&game.at_ref(lp), visit)
                    )
                    .unwrap()
                    .into_iter()
                    .map(|rider| rider.id())
                    .collect::<Vec<_>>(),
                    (201..=270).collect::<Vec<_>>()
                );
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn passengers_keep_the_order_they_boarded_in_not_the_mob_list() {
        use sunrise_core::nbt::Tag;
        super::super::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
                fixture_resident_column(&mut lp.common.lv.world, (0, 0));
                let camel = add_mob(game, lp, 80, "minecraft:camel", Vec3::ZERO);
                let first = add_mob(game, lp, 81, "minecraft:pig", Vec3::ZERO);
                let second = add_mob(game, lp, 82, "minecraft:pig", Vec3::ZERO);
                let top = add_mob(game, lp, 83, "minecraft:zombie", Vec3::ZERO);
                for (rider, vehicle) in [(82, 80), (81, 80), (83, 81)] {
                    assert!(game.start_riding_target(
                        lp,
                        Target::Mob(rider),
                        Target::Mob(vehicle),
                        true
                    ));
                }
                assert_eq!(
                    collect_entity_visit(|visit| camel.visit_passengers(&game.at_ref(lp), visit)),
                    Ok(vec![second, first])
                );
                assert_eq!(
                    collect_entity_visit(
                        |visit| camel.visit_indirect_passengers(&game.at_ref(lp), visit)
                    ),
                    Ok(vec![second, first, top])
                );

                // The first rider going leaves the next in line first, whatever the mob list says.
                let driver = add_mob(game, lp, 85, "minecraft:zombie", Vec3::ZERO);
                let vehicle = add_mob(game, lp, 86, "minecraft:camel", Vec3::ZERO);
                let next = add_mob(game, lp, 87, "minecraft:skeleton", Vec3::ZERO);
                let last = add_mob(game, lp, 88, "minecraft:husk", Vec3::ZERO);
                for rider in [last, next, driver] {
                    assert!(game.entity_start_riding(lp, rider, vehicle, true).is_ok());
                }
                assert_eq!(
                    collect_entity_visit(|visit| vehicle.visit_passengers(&game.at_ref(lp), visit)),
                    Ok(vec![last, next, driver])
                );
                // `Entity.saveWithoutId` writes `getPassengers`, so a reload keeps the order.
                let index = lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter()
                    .position(|m| m.core.id == 86)
                    .unwrap();
                let saved = game.mob_tree_nbt(lp, index);
                let Some(Tag::List(riders)) = saved.get("Passengers") else {
                    panic!("no Passengers in {saved:?}");
                };
                let kinds: Vec<_> = riders.iter().map(|r| r.get("id").cloned()).collect();
                let kind = |name: &str| Some(Tag::String(name.into()));
                assert_eq!(
                    kinds,
                    [
                        kind("minecraft:husk"),
                        kind("minecraft:skeleton"),
                        kind("minecraft:zombie")
                    ]
                );
                assert_eq!(
                    vehicle.controlling_passenger(&game.at_ref(lp)),
                    Some(LivingRef::new(last))
                );
                assert!(game.entity_stop_riding(lp, last));
                assert_eq!(lp.common.lv.entities.mobs[index].extra.rider, Some(87));
                assert_eq!(
                    vehicle.controlling_passenger(&game.at_ref(lp)),
                    Some(LivingRef::new(next))
                );
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_player_boards_ahead_of_a_mob_and_behind_a_player_as_add_passenger_says() {
        use sunrise_sim::motion::PlayerMotion;
        super::super::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
                lay_floor(game, lp);
                let at = Vec3::new(0.5, 64.0, 0.5);
                let one = add_riding_guest(game, lp).entity();
                let mut guest = new_riding_guest(2, 456);
                guest.entity_id = 21;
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
                let hub = &mut game.server.lan.as_mut().unwrap().hub;
                hub.guests.push(guest, &mut game.server.players);
                for conn in [1, 2] {
                    let motion = PlayerMotion::new(game.motion, at);
                    let hub = &mut game.server.lan.as_mut().unwrap().hub;
                    hub.update_guest(conn, |g| g.motion = Some(Box::new(motion)))
                        .unwrap();
                }
                let two = game.player(lp, 456).unwrap().entity();
                let ghast = add_mob(game, lp, 140, "minecraft:happy_ghast", at);
                let cow = add_mob(game, lp, 141, "minecraft:cow", at);
                let pig = add_mob(game, lp, 142, "minecraft:pig", at);

                // Ahead of a mob, behind the mobs once a player is first: `[one, cow, pig, two]`.
                assert!(game.entity_start_riding(lp, cow, ghast, true).is_ok());
                assert!(game.entity_start_riding(lp, one, ghast, true).is_ok());
                assert_eq!(
                    collect_entity_visit(|visit| ghast.visit_passengers(&game.at_ref(lp), visit)),
                    Ok(vec![one, cow])
                );
                assert!(game.entity_start_riding(lp, pig, ghast, true).is_ok());
                assert_eq!(
                    collect_entity_visit(|visit| ghast.visit_passengers(&game.at_ref(lp), visit)),
                    Ok(vec![one, cow, pig])
                );
                // On its own turn too, before the turn's end writes the record back.
                game.as_player(lp, 2, |game, lp| {
                    assert!(game.start_riding_target(lp, Target::Player, Target::Mob(140), true));
                    assert_eq!(
                        collect_entity_visit(
                            |visit| ghast.visit_passengers(&game.at_ref(lp), visit)
                        ),
                        Ok(vec![one, cow, pig, two])
                    );
                })
                .unwrap();
                assert_eq!(
                    collect_entity_visit(|visit| ghast.visit_passengers(&game.at_ref(lp), visit)),
                    Ok(vec![one, cow, pig, two])
                );

                // The first player leaving leaves a mob first, and the next player goes ahead of it.
                assert!(game.entity_stop_riding(lp, one));
                assert_eq!(
                    collect_entity_visit(|visit| ghast.visit_passengers(&game.at_ref(lp), visit)),
                    Ok(vec![cow, pig, two])
                );
                assert!(game.entity_start_riding(lp, one, ghast, true).is_ok());
                assert_eq!(
                    collect_entity_visit(|visit| ghast.visit_passengers(&game.at_ref(lp), visit)),
                    Ok(vec![one, cow, pig, two])
                );
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn the_first_passenger_controls_only_what_it_can_steer() {
        use super::super::boats_common::Boat;
        use sunrise_items::items::ItemStack;
        super::super::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
                fixture_resident_column(&mut lp.common.lv.world, (0, 0));
                let ravager = add_mob(game, lp, 90, "minecraft:ravager", Vec3::ZERO);
                let zombie = add_mob(game, lp, 91, "minecraft:zombie", Vec3::ZERO);
                assert_eq!(ravager.controlling_passenger(&game.at_ref(lp)), None);
                assert!(game.start_riding_target(lp, Target::Mob(91), Target::Mob(90), true));
                assert_eq!(
                    ravager.controlling_passenger(&game.at_ref(lp)),
                    Some(LivingRef::new(zombie))
                );
                lp.common.lv.entities.mobs[0].no_ai = true;
                assert_eq!(ravager.controlling_passenger(&game.at_ref(lp)), None);
                lp.common.lv.entities.mobs[0].no_ai = false;

                // `#non_controlling_rider` keeps a mob from steering.
                let cow = add_mob(game, lp, 92, "minecraft:cow", Vec3::ZERO);
                let slime = add_mob(game, lp, 93, "minecraft:slime", Vec3::ZERO);
                assert!(game.start_riding_target(lp, Target::Mob(93), Target::Mob(92), true));
                assert_eq!(
                    collect_entity_visit(|visit| cow.visit_passengers(&game.at_ref(lp), visit)),
                    Ok(vec![slime])
                );
                assert_eq!(cow.controlling_passenger(&game.at_ref(lp)), None);

                // A player steers a boat at once, a pig only saddled and with the stick in hand.
                let player = add_riding_guest(game, lp).entity();
                let conn = 1;
                lp.common
                    .lv
                    .entities
                    .boats
                    .push(Boat::new(95, "oak".into(), Vec3::ZERO, 0.0));
                let boat = game.entity(lp, 95).unwrap();
                // A mob in a boat steers nothing, and a player boarding after it goes first.
                let sailor = add_mob(game, lp, 88, "minecraft:zombie", Vec3::ZERO);
                assert!(game.start_riding_target(lp, Target::Mob(88), Target::Boat(95), true));
                assert_eq!(
                    collect_entity_visit(|visit| boat.visit_passengers(&game.at_ref(lp), visit)),
                    Ok(vec![sailor])
                );
                assert_eq!(boat.controlling_passenger(&game.at_ref(lp)), None);
                let pig = add_mob(game, lp, 96, "minecraft:pig", Vec3::ZERO);
                let ride = |game: &mut crate::game::ServerGame<'_>, vehicle| {
                    game.server
                        .lan
                        .as_mut()
                        .unwrap()
                        .hub
                        .update_guest(conn, |g| g.vehicle = Some(vehicle))
                        .unwrap();
                };
                ride(game, 95);
                assert_eq!(
                    boat.controlling_passenger(&game.at_ref(lp)),
                    Some(LivingRef::new(player))
                );
                ride(game, 96);
                assert_eq!(
                    collect_entity_visit(|visit| pig.visit_passengers(&game.at_ref(lp), visit)),
                    Ok(vec![player])
                );
                assert_eq!(pig.controlling_passenger(&game.at_ref(lp)), None);
                let index = lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter()
                    .position(|m| m.core.id == 96)
                    .unwrap();
                lp.common.lv.entities.mobs[index].extra.set_saddled(true);
                assert_eq!(pig.controlling_passenger(&game.at_ref(lp)), None);
                let host = game.server.lan.as_ref().unwrap();
                game.server
                    .players
                    .by_conn_mut(host, conn)
                    .unwrap()
                    .common
                    .offhand = Some(ItemStack::new("minecraft:carrot_on_a_stick", 1));
                let steered = Some(LivingRef::new(player));
                assert_eq!(pig.controlling_passenger(&game.at_ref(lp)), steered);

                // A horse and a nautilus ask for the saddle alone, a strider for its own stick too,
                // and a happy ghast for a harness and no still timeout.
                let mount = |game: &mut crate::game::ServerGame<'_>,
                             lp: &mut crate::game::server_side::ServerTurn,
                             id,
                             name| {
                    let entity = add_mob(game, lp, id, name, Vec3::ZERO);
                    ride(game, id);
                    assert_eq!(
                        entity.controlling_passenger(&game.at_ref(lp)),
                        None,
                        "{name}"
                    );
                    (
                        entity,
                        lp.common
                            .lv
                            .entities
                            .mobs
                            .iter()
                            .position(|m| m.core.id == id)
                            .unwrap(),
                    )
                };
                for (id, name) in [(97, "minecraft:horse"), (98, "minecraft:nautilus")] {
                    let (entity, index) = mount(game, lp, id, name);
                    lp.common.lv.entities.mobs[index].extra.set_saddled(true);
                    assert_eq!(
                        entity.controlling_passenger(&game.at_ref(lp)),
                        steered,
                        "{name}"
                    );
                }
                let (strider, index) = mount(game, lp, 99, "minecraft:strider");
                lp.common.lv.entities.mobs[index].extra.set_saddled(true);
                assert_eq!(strider.controlling_passenger(&game.at_ref(lp)), None);
                let host = game.server.lan.as_ref().unwrap();
                game.server
                    .players
                    .by_conn_mut(host, conn)
                    .unwrap()
                    .common
                    .offhand = Some(ItemStack::new("minecraft:warped_fungus_on_a_stick", 1));
                assert_eq!(strider.controlling_passenger(&game.at_ref(lp)), steered);
                let (ghast, index) = mount(game, lp, 89, "minecraft:happy_ghast");
                lp.common.lv.entities.mobs[index]
                    .extra
                    .set_body(Some("minecraft:white_harness".into()));
                assert_eq!(ghast.controlling_passenger(&game.at_ref(lp)), steered);
                lp.common.lv.entities.mobs[index].extra.counter = 10;
                assert_eq!(ghast.controlling_passenger(&game.at_ref(lp)), None);
                // Both endpoints can be non-Mobs: even with no Mob objects, the
                // root walk must visit the player's boat before its terminal step.
                lp.common.lv.entities.mobs.clear();
                ride(game, 95);
                assert_eq!(player.root_vehicle(&game.at_ref(lp)), Some(boat));
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn entity_drops_gates_a_dying_mobs_lead_in_the_tick_not_in_detach() {
        use sunrise_game_data::gamerules::Value;
        use sunrise_sim::{
            mobs::{MobEvent, leash::Holder},
            motion::PlayerMotion,
        };
        super::super::native_entity_refs::tests::with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let at = Vec3::new(0.5, 64.0, 0.5);
                let cow = add_mob(game, lp, 160, "minecraft:cow", at);
                let holder = add_mob(game, lp, 161, "minecraft:sheep", at);
                lp.common.lv.entities.mobs[0].health = 0.0;
                let tick_cleanup =
                    |game: &mut crate::game::ServerGame<'_>,
                     lp: &mut crate::game::server_side::ServerTurn| {
                        lp.common.lv.entities.mobs[0].extra.leash = Some(Holder::Mob(161));
                        // What `leash::tick` sends for a mob that is not alive.
                        let event = MobEvent::LeashBreak {
                            mob: 160,
                            drop: true,
                            sound: false,
                        };
                        let mut events = vec![event];
                        game.server_handle_mob_events_reusable(lp, &mut events)
                            .unwrap();
                        assert_eq!(lp.common.lv.entities.mobs[0].extra.leash, None);
                    };

                // `tickLeash`: `removeLeash` with the rule off, `dropLeash` with it on.
                game.ui.rules.set("entity_drops", Value::Bool(false));
                tick_cleanup(game, lp);
                assert!(lp.common.lv.entities.dropped.is_empty());
                game.ui.rules.set("entity_drops", Value::Bool(true));
                tick_cleanup(game, lp);
                take_one_lead(lp, at);

                // `Leashable.dropLeash` asks no rule: the lead falls as promised.
                game.ui.rules.set("entity_drops", Value::Bool(false));
                assert!(cow.leash_to(&mut game.at(lp), holder));
                assert!(cow.detach_leash(&mut game.at(lp), true));
                take_one_lead(lp, at);

                // Neither does `Entity.dropAllLeashConnections`, which calls it for a player's mobs.
                let player = add_riding_guest(game, lp).entity();
                let motion = PlayerMotion::new(game.motion, at);
                let hub = &mut game.server.lan.as_mut().unwrap().hub;
                hub.update_guest(1, |g| {
                    g.motion = Some(Box::new(motion));
                    g.position = [at.x, at.y, at.z];
                })
                .unwrap();
                assert!(cow.leash_to(&mut game.at(lp), player));
                let dropped = game.as_player(lp, 1, |game, lp| game.drop_all_leash_connections(lp));
                assert_eq!(dropped, Some(true));
                assert_eq!(lp.common.lv.entities.mobs[0].extra.leash, None);
                take_one_lead(lp, at);
            })
        });
    }

    /// Asks where `rider` gets off `vehicle`, on foot and riding, then has it really get off:
    /// all three must agree. Returns the spot.
    pub(in crate::game::server_side) fn get_off(
        game: &mut crate::game::ServerGame<'_>,
        lp: &mut crate::game::server_side::ServerTurn,
        rider: EntityRef,
        vehicle: EntityRef,
    ) -> [f64; 3] {
        let living = LivingRef::new(rider);
        let asked = vehicle.dismount_location(&game.at_ref(lp), living).unwrap();
        assert!(game.entity_start_riding(lp, rider, vehicle, true).is_ok());
        assert_eq!(
            vehicle.dismount_location(&game.at_ref(lp), living),
            Some(asked)
        );
        assert!(game.entity_stop_riding(lp, rider));
        assert_eq!(game.entity_position(lp, rider), Some(asked));
        asked
    }
    /// The level holds exactly one dropped item, a single lead at `at`; takes it away.
    fn take_one_lead(lp: &mut crate::game::server_side::ServerTurn, at: Vec3) {
        assert_eq!(lp.common.lv.entities.dropped.len(), 1);
        let item = lp.common.lv.entities.dropped.iter().next().unwrap();
        assert_eq!(&*item.stack.item, "minecraft:lead");
        assert_eq!(item.stack.count, 1);
        assert_eq!(item.core.position, at);
        lp.common.lv.entities.dropped.clear();
    }
    pub(in crate::game::server_side) fn assert_near(at: [f64; 3], expected: [f64; 3]) {
        let near = at.iter().zip(expected).all(|(a, b)| (a - b).abs() < 1e-4);
        assert!(near, "{at:?} is not {expected:?}");
    }

    #[test]
    #[ignore = "daily"]
    fn a_mob_gets_off_where_the_query_says() {
        use super::super::{
            boats_common::Boat,
            minecarts::{CartKind, Minecart},
        };
        super::super::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
                lay_floor(game, lp);
                let at = Vec3::new(0.5, 64.0, 0.5);
                let rider = add_mob(game, lp, 100, "minecraft:zombie", at);
                // On top of every mob with no rule of its own, the floor beside it free or not: an
                // `Animal` and a strider included, whose vanilla searches mobs don't use yet.
                for (id, name, height) in [
                    (101, "minecraft:cow", 1.4),
                    (102, "minecraft:strider", 1.7),
                    (103, "minecraft:spider", 0.9),
                    (104, "minecraft:happy_ghast", 4.0),
                ] {
                    let vehicle = add_mob(game, lp, id, name, at);
                    assert_near(get_off(game, lp, rider, vehicle), [0.5, 64.0 + height, 0.5]);
                }
                // At a right-handed rider's right, `(1.3964844 + 0.6 + 1e-5) / 2` from a horse's centre.
                let index = lp
                    .common
                    .lv
                    .entities
                    .mobs
                    .iter()
                    .position(|m| m.core.id == 100)
                    .unwrap();
                lp.common.lv.entities.mobs[index].extra.left_handed = false;
                let horse = add_mob(game, lp, 105, "minecraft:horse", at);
                assert_near(get_off(game, lp, rider, horse), [-0.49825, 64.0, 0.5]);
                // Ahead of it past a boat's side, `(1.375 * sqrt 2 + 0.6 + 1e-5) / 2` from its centre.
                lp.common
                    .lv
                    .entities
                    .boats
                    .push(Boat::new(106, "oak".into(), at, 0.0));
                let boat = game.entity(lp, 106).unwrap();
                assert_near(get_off(game, lp, rider, boat), [0.5, 64.0, 1.77229]);
                // A cart facing south lets it off to the north.
                lp.common
                    .lv
                    .entities
                    .carts
                    .push(Minecart::new(107, CartKind::Rideable, at));
                let cart = game.entity(lp, 107).unwrap();
                assert_near(get_off(game, lp, rider, cart), [0.5, 64.0, -0.5]);
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_player_gets_off_where_the_query_says() {
        use super::super::{
            boats_common::Boat,
            minecarts::{CartKind, Minecart},
        };
        use sunrise_sim::motion::PlayerMotion;
        super::super::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
                lay_floor(game, lp);
                let at = Vec3::new(0.5, 64.0, 0.5);
                let player = add_riding_guest(game, lp).entity();
                let motion = PlayerMotion::new(game.motion, at);
                let hub = &mut game.server.lan.as_mut().unwrap().hub;
                hub.update_guest(1, |g| g.motion = Some(Box::new(motion)))
                    .unwrap();

                // Animal searches neighbouring block centres, then the other side past a wall.
                let cow = add_mob(game, lp, 120, "minecraft:cow", at);
                assert_near(get_off(game, lp, player, cow), [-0.5, 64.0, 0.5]);
                let registry = game.pack.assets.registry;
                let stone = registry.default_state("minecraft:stone").unwrap();
                let air = registry.default_state("minecraft:air").unwrap();
                for y in [64, 65] {
                    lp.common.lv.world.set(-1, y, 0, stone).unwrap();
                }
                assert_near(get_off(game, lp, player, cow), [1.5, 64.0, 0.5]);
                for y in [64, 65] {
                    lp.common.lv.world.set(-1, y, 0, air).unwrap();
                }

                // A strider's search starts along the player's facing, a block's centre on the floor.
                let strider = add_mob(game, lp, 121, "minecraft:strider", at);
                assert_near(get_off(game, lp, player, strider), [0.5, 64.0, 1.5]);
                let ghast = add_mob(game, lp, 122, "minecraft:happy_ghast", at);
                assert_near(get_off(game, lp, player, ghast), [0.5, 68.0, 0.5]);
                lp.common
                    .lv
                    .entities
                    .boats
                    .push(Boat::new(123, "oak".into(), at, 0.0));
                let boat = game.entity(lp, 123).unwrap();
                assert_near(get_off(game, lp, player, boat), [0.5, 64.0, 1.77229]);
                // As for a mob, a cart facing south lets it off to the north.
                lp.common
                    .lv
                    .entities
                    .carts
                    .push(Minecart::new(124, CartKind::Rideable, at));
                let cart = game.entity(lp, 124).unwrap();
                assert_near(get_off(game, lp, player, cart), [0.5, 64.0, -0.5]);
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_player_gets_off_along_their_own_yaw_on_their_turn_or_not() {
        use super::super::boats_common::Boat;
        use sunrise_sim::motion::PlayerMotion;
        super::super::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
                lay_floor(game, lp);
                let at = Vec3::new(0.5, 64.0, 0.5);
                let player = add_riding_guest(game, lp).entity();
                let motion = PlayerMotion::new(game.motion, at);
                let hub = &mut game.server.lan.as_mut().unwrap().hub;
                hub.update_guest(1, |g| {
                    g.motion = Some(Box::new(motion));
                    g.yaw = 45.0;
                })
                .unwrap();
                // Boarding turns the player to the vehicle, so it faces the same way.
                let mut boat = Boat::new(150, "oak".into(), at, 45.0);
                boat.previous_yaw = 45.0;
                lp.common.lv.entities.boats.push(boat);
                let boat = game.entity(lp, 150).unwrap();
                let strider = add_mob(game, lp, 151, "minecraft:strider", at);
                lp.common.lv.entities.mobs[0].yaw = 45.0;

                // `getCollisionHorizontalEscapeVector` at 45 degrees: the longer axis reaches the
                // distance, so both do, `(1.375 * sqrt 2 + 0.6 + 1e-5) / 2` out from a boat's centre.
                let past_boat = [-0.77229, 64.0, 1.77229];
                // `(0.9 + 0.6 + 1e-5) / 2` from a strider's: the centre of the block there.
                let past_strider = [-0.5, 64.0, 1.5];
                assert_near(get_off(game, lp, player, boat), past_boat);
                assert_near(get_off(game, lp, player, strider), past_strider);
                game.as_player(lp, 1, |game, lp| {
                    assert_eq!(game.native_entity_target(lp, player), Some(Target::Player));
                    assert_near(get_off(game, lp, player, boat), past_boat);
                    assert_near(get_off(game, lp, player, strider), past_strider);
                })
                .unwrap();
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn dismount_location_answers_without_a_ride_or_a_live_handle() {
        super::super::native_entity_refs::tests::with_game(|game| {
            game.with_turn(|game, lp| {
                fixture_resident_column(&mut lp.common.lv.world, (0, 0));
                let at = Vec3::new(0.5, 64.0, 0.5);
                let cow = add_mob(game, lp, 130, "minecraft:cow", at);
                let rider = add_mob(game, lp, 131, "minecraft:zombie", at);
                let living = LivingRef::new(rider);
                // Nothing rides a player: the top of its box.
                let player = add_riding_guest(game, lp).entity();
                let [_, [_, top, _]] = game.entity_bounding_box(lp, player).unwrap();
                let [x, _, z] = game.entity_position(lp, player).unwrap();
                assert_eq!(
                    player.dismount_location(&game.at_ref(lp), living),
                    Some([x, top, z])
                );

                assert_eq!(stale(cow).dismount_location(&game.at_ref(lp), living), None);
                assert_eq!(
                    cow.dismount_location(&game.at_ref(lp), LivingRef::new(stale(rider))),
                    None
                );
                // A player with no motion state has nothing to measure.
                assert_eq!(
                    cow.dismount_location(&game.at_ref(lp), LivingRef::new(player)),
                    None
                );
                // A marker has a zero-sized box. Entity's default dismount answer is
                // still its position with the box's top as Y, even without a current ride.
                lp.lv.others.0.push(super::super::commands::OtherEntity {
                    size_answer: None,
                    attachment_lifetime: Default::default(),
                    knot_check: None,
                    eye: None,
                    join: Default::default(),
                    display: None,
                    interaction: None,
                    id: 132,
                    kind: "minecraft:marker".into(),
                    position: at,
                    yaw: 0.0,
                    pitch: 0.0,
                });
                let marker = game.entity(lp, 132).unwrap();
                assert_eq!(
                    marker.dismount_location(&game.at_ref(lp), living),
                    Some([0.5, 64.0, 0.5])
                );
            })
        });
    }

    #[test]
    #[ignore = "daily"]
    fn leash_writes_change_the_holder_and_tell_the_mods() {
        use super::super::boats_common::Boat;
        use mod_api::LeashHolder;
        use sunrise_sim::{mobs::leash::Pending, motion::PlayerMotion};
        let unleashed = Arc::new(Mutex::new(0));
        let mods: mod_api::Mods = vec![mod_api::ModEntry::new(
            "unleash_observer",
            Box::new(UnleashObserver(unleashed.clone())),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            super::super::native_entity_refs::tests::with_game(|game| {
                game.with_turn(|game, lp| {
                    game.options.dedicated = Some(Vec::new());
                    lay_floor(game, lp);
                    let registry = game.pack.assets.registry;
                    let fence = registry.default_state("minecraft:oak_fence").unwrap();
                    lp.common.lv.world.set(2, 64, 2, fence).unwrap();
                    let at = Vec3::new(0.5, 64.0, 0.5);
                    let cow = add_mob(game, lp, 110, "minecraft:cow", at);
                    let holder = add_mob(game, lp, 111, "minecraft:sheep", at);
                    let vehicle = add_mob(game, lp, 112, "minecraft:pig", at);
                    lp.common
                        .lv
                        .entities
                        .boats
                        .push(Boat::new(113, "oak".into(), at, 0.0));
                    let boat = game.entity(lp, 113).unwrap();

                    // A mob's lead goes to a mob, and the leashed mob gets off its vehicle.
                    assert!(game.entity_start_riding(lp, cow, vehicle, true).is_ok());
                    assert!(cow.leash_to(&mut game.at(lp), holder));
                    assert_eq!(
                        cow.leash_holder(&game.at_ref(lp)),
                        Some(LeashHolder::Entity(holder))
                    );
                    assert_eq!(cow.vehicle(&game.at_ref(lp)), None);

                    // Taking the lead over is no removal; a fence holds it by position.
                    assert!(cow.leash_to(&mut game.at(lp), boat));
                    assert_eq!(
                        cow.leash_holder(&game.at_ref(lp)),
                        Some(LeashHolder::Entity(boat))
                    );
                    assert!(cow.leash_to_knot(&mut game.at(lp), [2, 64, 2]));
                    assert_eq!(
                        cow.leash_holder(&game.at_ref(lp)),
                        Some(LeashHolder::Knot([2, 64, 2]))
                    );
                    assert_eq!(*unleashed.lock().unwrap(), 0);

                    // Refused: the entity itself, a block that is no fence, a stale side.
                    assert!(!cow.leash_to(&mut game.at(lp), cow));
                    assert!(!cow.leash_to_knot(&mut game.at(lp), [0, 63, 0]));
                    assert!(!cow.leash_to(&mut game.at(lp), stale(holder)));
                    assert!(!stale(cow).leash_to(&mut game.at(lp), holder));
                    assert!(!stale(cow).leash_to_knot(&mut game.at(lp), [2, 64, 2]));
                    assert!(!stale(cow).detach_leash(&mut game.at(lp), true));
                    assert_eq!(stale(cow).leash_holder(&game.at_ref(lp)), None);
                    assert_eq!(
                        cow.leash_holder(&game.at_ref(lp)),
                        Some(LeashHolder::Knot([2, 64, 2]))
                    );

                    // `removeLeash` leaves no item, `dropLeash` drops one; both tell `entity_unleash`.
                    assert!(cow.detach_leash(&mut game.at(lp), false));
                    assert!(lp.common.lv.entities.dropped.is_empty());
                    assert_eq!(
                        cow.leash_holder(&game.at_ref(lp)),
                        Some(LeashHolder::Unleashed)
                    );
                    assert_eq!(*unleashed.lock().unwrap(), 1);
                    assert!(!cow.detach_leash(&mut game.at(lp), false));
                    assert!(cow.leash_to(&mut game.at(lp), holder));
                    assert!(cow.detach_leash(&mut game.at(lp), true));
                    // At the cow's feet, on top of the pig it was taken off.
                    take_one_lead(lp, Vec3::new(0.5, 64.0 + f64::from(0.9_f32), 0.5));
                    assert_eq!(*unleashed.lock().unwrap(), 2);

                    // A boat is leashable too, and a player is not.
                    assert_eq!(
                        boat.leash_holder(&game.at_ref(lp)),
                        Some(LeashHolder::Unleashed)
                    );
                    assert!(boat.leash_to(&mut game.at(lp), holder));
                    assert_eq!(
                        boat.leash_holder(&game.at_ref(lp)),
                        Some(LeashHolder::Entity(holder))
                    );
                    assert!(boat.detach_leash(&mut game.at(lp), false));
                    assert_eq!(
                        boat.leash_holder(&game.at_ref(lp)),
                        Some(LeashHolder::Unleashed)
                    );
                    assert!(lp.common.lv.entities.dropped.is_empty());
                    assert!(boat.leash_to(&mut game.at(lp), holder));
                    assert!(boat.detach_leash(&mut game.at(lp), true));
                    assert_eq!(
                        boat.leash_holder(&game.at_ref(lp)),
                        Some(LeashHolder::Unleashed)
                    );
                    take_one_lead(lp, at);

                    // A player holds it by UUID, whether in the hub's record or on their own turn.
                    let player = add_riding_guest(game, lp).entity();
                    assert!(cow.leash_to(&mut game.at(lp), player));
                    assert_eq!(
                        cow.leash_holder(&game.at_ref(lp)),
                        Some(LeashHolder::Entity(player))
                    );
                    assert!(!player.leash_to(&mut game.at(lp), cow));
                    assert_eq!(player.leash_holder(&game.at_ref(lp)), None);
                    let motion = PlayerMotion::new(game.motion, at);
                    let hub = &mut game.server.lan.as_mut().unwrap().hub;
                    hub.update_guest(1, |g| g.motion = Some(Box::new(motion)))
                        .unwrap();
                    assert!(cow.detach_leash(&mut game.at(lp), false));
                    game.as_player(lp, 1, |game, lp| {
                        assert!(cow.leash_to(&mut game.at(lp), player));
                        assert_eq!(
                            cow.leash_holder(&game.at_ref(lp)),
                            Some(LeashHolder::Entity(player))
                        );
                    })
                    .unwrap();
                    assert_eq!(
                        cow.leash_holder(&game.at_ref(lp)),
                        Some(LeashHolder::Entity(player))
                    );
                    assert!(cow.detach_leash(&mut game.at(lp), false));

                    // A holder unresolved from a save reads as unknown, and `dropLeash` leaves it;
                    // `setLeashedTo` replaces it.
                    let index = lp
                        .common
                        .lv
                        .entities
                        .mobs
                        .iter()
                        .position(|m| m.core.id == 110)
                        .unwrap();
                    lp.common.lv.entities.mobs[index].extra.leash_pending =
                        Some(Pending::Uuid([0, 0, 0, 99]));
                    assert_eq!(cow.leash_holder(&game.at_ref(lp)), None);
                    assert!(!cow.detach_leash(&mut game.at(lp), true));
                    assert!(
                        lp.common.lv.entities.mobs[index]
                            .extra
                            .leash_pending
                            .is_some()
                    );
                    assert!(cow.leash_to(&mut game.at(lp), holder));
                    assert_eq!(
                        cow.leash_holder(&game.at_ref(lp)),
                        Some(LeashHolder::Entity(holder))
                    );
                    let index = lp
                        .common
                        .lv
                        .entities
                        .boats
                        .iter()
                        .position(|b| b.core.id == 113)
                        .unwrap();
                    lp.common.lv.entities.boats.update(index, |boat| {
                        boat.leash_pending = Some(Pending::Uuid([0, 0, 0, 99]));
                    });
                    assert_eq!(boat.leash_holder(&game.at_ref(lp)), None);
                    assert!(!boat.detach_leash(&mut game.at(lp), true));
                    assert!(lp.common.lv.entities.boats[index].leash_pending.is_some());
                    assert!(boat.leash_to(&mut game.at(lp), holder));
                    assert_eq!(
                        boat.leash_holder(&game.at_ref(lp)),
                        Some(LeashHolder::Entity(holder))
                    );
                })
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn mount_rejects_cycles_and_respects_cooldown_unless_forced() {
        super::super::native_entity_refs::tests::with_resident_game(|game| {
            game.with_turn(|game, lp| {
                for id in [30, 31, 32] {
                    let kind = game.res.mob_types().get("minecraft:pig").unwrap().clone();
                    lp.common
                        .lv
                        .entities
                        .mobs
                        .push(Mob::new(id, kind, Vec3::ZERO, 0.0));
                }
                lp.common.lv.entities.mobs[0].extra.boarding_cooldown = 10;
                assert!(!game.start_riding_target(lp, Target::Mob(30), Target::Mob(31), false));
                assert!(game.start_riding_target(lp, Target::Mob(30), Target::Mob(31), true));
                assert!(!game.start_riding_target(lp, Target::Mob(30), Target::Mob(31), true));
                assert!(!game.start_riding_target(lp, Target::Mob(31), Target::Mob(30), true));
                assert!(!game.start_riding_target(lp, Target::Mob(32), Target::Mob(31), false));
                assert!(game.start_riding_target(lp, Target::Mob(32), Target::Mob(31), true));
                assert_eq!(lp.common.lv.entities.mobs[0].extra.mount, Some(31));
                assert_eq!(lp.common.lv.entities.mobs[1].extra.rider, Some(30));
                assert_eq!(lp.common.lv.entities.mobs[2].extra.mount, Some(31));
                game.dismount_mob(lp, 30);
                assert_eq!(lp.common.lv.entities.mobs[0].extra.mount, None);
                assert_eq!(lp.common.lv.entities.mobs[0].extra.boarding_cooldown, 60);
                assert!(!game.start_riding_target(lp, Target::Mob(30), Target::Mob(32), false));
                assert!(game.start_riding_target(lp, Target::Mob(30), Target::Mob(32), true));
                assert_eq!(lp.common.lv.entities.mobs[0].extra.mount, Some(32));
            })
        });
    }
}
