//! The unified entity walk: `ServerLevel.tick`'s `entityTickList.forEach` over the level's `TickList`, with `baseTick` inside each turn.

use super::Result;
use super::actors::{ActorRef, Actors as _, Located};
use mod_api::EntityTypeKey;
use sunrise_core::{geometry::Vec3, random::LegacyRandom};
use sunrise_gameplay_common::game::native_ticks::TickRound as HookRound;
use sunrise_level::random_source;
use sunrise_sim::{
    store::{
        classes_generated::kind_spec, family::Family, key::EntityKey,
        level_lifetime::LevelInstance, occupant::ServerOccupant,
    },
    tick_schedule::{Continuation, TickRound, TurnFrame},
};

/// What a level's entity walk keeps between its turns: the heard hooks, the round and the orbs' lava random.
#[derive(Default, Clone)]
pub struct TickWalkState {
    /// Whether the entity tick hooks are heard in this walk.
    pub told: super::native_ticks::Told,
    /// The pass this walk stamps and whether the level runs normally.
    pub round: TickRound,
    lava_random: Option<LegacyRandom>,
}

impl TickWalkState {
    fn begin(&mut self, round: TickRound, told: super::native_ticks::Told) {
        self.round = round;
        self.told = told;
        self.lava_random = None;
    }

    /// The orbs' lava random, made on first use in a walk (`ExperienceOrb` uses the entity's own random).
    pub(in crate::game) fn lava_random(&mut self) -> &mut LegacyRandom {
        self.lava_random.get_or_insert_with(random_source::entity)
    }
}

/// A decision that crosses a hook fire, naming the level and exact actor it was made for.
pub(in crate::game) type TurnContinuation<T> = Continuation<LevelInstance, ActorRef, T>;

/// What must still be true of an actor when a decision made before a fire is applied after it.
pub(in crate::game) trait StillHolds {
    fn still_holds(
        &self,
        game: &crate::game::ServerGame<'_>,
        lp: &crate::game::server_side::ServerTurn,
        at: &Located,
    ) -> bool;
}

/// `Entity.baseTick`'s parts in the order a turn runs them.
#[derive(Clone, Copy)]
enum BaseStep {
    VehicleCheck,
    BoardingCooldown,
    HandlePortal,
    Fluids,
    LavaAndFire,
    CheckBelowWorld,
    Freeze,
    Leash,
    TickCount,
    InvulnerableTime,
}

impl BaseStep {
    const ALL: [Self; 10] = [
        Self::VehicleCheck,
        Self::BoardingCooldown,
        Self::HandlePortal,
        Self::Fluids,
        Self::LavaAndFire,
        Self::CheckBelowWorld,
        Self::Freeze,
        Self::Leash,
        Self::TickCount,
        Self::InvulnerableTime,
    ];
}

type Lp<'a> = &'a mut crate::game::server_side::ServerTurn;

fn family_of(kind: EntityTypeKey) -> Family {
    // A kind a mod registered has no generated spec and is only told its tick.
    kind_spec(kind).map_or(Family::Other, |spec| spec.family)
}

fn occupant_removed(lp: &crate::game::server_side::ServerTurn, at: ServerOccupant) -> bool {
    match at {
        ServerOccupant::Entity(key) => lp.common.lv.store.base(key).is_none_or(|b| b.is_removed()),
        ServerOccupant::Player(body) => lp.common.lv.store.player_body(body).is_none(),
    }
}

impl crate::game::ServerGame<'_> {
    /// One level tick's walk over the tick list: each entity or player that was listed when it began and still is, in listing order, then the transfers its turns raised.
    pub fn tick_entities_walk(&mut self, lp: Lp<'_>, running: bool) -> Result<()> {
        let _span = sunrise_level::spans::guard("tick_entities_walk");
        self.common.creatures.seen_buf.clear();
        if let Some(writes) = &mut lp.common.lv.world.path_writes {
            writes.clear();
        }
        let mut hooks = self.native_tick_round(lp);
        let ticking = self.entity_ticking_area(lp);
        let mut walk = lp.common.lv.store.begin_tick_walk();
        self.server
            .ordered
            .begin(TickRound::new(walk.pass(), running), hooks.told);
        let mut first_error = None;
        while let Some(at) = lp.common.lv.store.next_tick_occupant(&mut walk) {
            if let Err(e) = self.tick_walk_root(lp, at, &ticking, &mut hooks) {
                first_error.get_or_insert(e);
            }
        }
        lp.common.lv.store.end_tick_walk(walk);
        self.drain_transfers(lp);
        first_error.map_or(Ok(()), Err)
    }

    fn tick_walk_root(
        &mut self,
        lp: Lp<'_>,
        at: ServerOccupant,
        ticking: &impl Fn(i32, i32) -> bool,
        hooks: &mut HookRound,
    ) -> Result<()> {
        let is_player = matches!(at, ServerOccupant::Player(_));
        if occupant_removed(lp, at) || (!self.server.ordered.round.running && !is_player) {
            return Ok(());
        }
        if let ServerOccupant::Entity(key) = at {
            let Some(base) = lp.common.lv.store.base(key) else {
                return Ok(());
            };
            if family_of(base.kind) == Family::Mob {
                self.mob_check_despawn(lp, key);
            }
            let Some(base) = lp.common.lv.store.base(key).filter(|b| !b.is_removed()) else {
                return Ok(());
            };
            let pos = base.position();
            if !ticking(pos.x.floor() as i32, pos.z.floor() as i32)
                || !self.entity_position_accessible(lp, [pos.x, pos.y, pos.z])
            {
                return Ok(());
            }
        }
        if lp.common.lv.store.riding().vehicle_of(at).is_some() {
            return Ok(());
        }
        let root = TurnFrame {
            occupant: at,
            parent: None,
            seats: (),
            continuation: (),
        };
        self.tick_turn(lp, &root, hooks)
    }

    /// One turn, then its passengers, as `ServerLevel.tickNonPassenger` and `tickPassenger` do.
    fn tick_turn(
        &mut self,
        lp: Lp<'_>,
        frame: &TurnFrame<()>,
        hooks: &mut HookRound,
    ) -> Result<()> {
        let turn = match frame.occupant {
            ServerOccupant::Entity(key) => self.tick_entity_turn(lp, frame, key, hooks),
            // A player's own tick runs in its guest turn; here it only takes `baseTick` and its seat.
            ServerOccupant::Player(_) => self.turn_seam(lp, frame, |_, _| Ok(())),
        };
        let passengers = self.tick_passengers(lp, frame, hooks);
        turn.and(passengers)
    }

    fn tick_entity_turn(
        &mut self,
        lp: Lp<'_>,
        frame: &TurnFrame<()>,
        key: EntityKey,
        hooks: &mut HookRound,
    ) -> Result<()> {
        let Some(base) = lp.common.lv.store.base(key) else {
            return Ok(());
        };
        let (id, kind) = (base.id.wire() as u32, base.kind);
        let family = family_of(kind);
        let name = mod_api::__private::entity_type_key_id(kind);
        let name = name.as_deref().unwrap_or_default();
        crate::game::record_turn!(
            lp.common.lv.dim(),
            id,
            name,
            frame
                .parent
                .and_then(|parent| self.occupant_wire_id(lp, parent))
        );
        if !self.native_tick_pre_one(lp, hooks, id, name) {
            return Ok(());
        }
        let result = self.turn_seam(lp, frame, |game, lp| game.tick_entity_body(lp, key, family));
        if !occupant_removed(lp, frame.occupant) {
            self.native_tick_post_one(lp, hooks, id, name);
        }
        result
    }

    /// The single seam every turn runs through: `rideTick`'s reset for a passenger, `baseTick`, the family's tick, then the passenger's seat.
    fn turn_seam(
        &mut self,
        lp: Lp<'_>,
        frame: &TurnFrame<()>,
        body: impl FnOnce(&mut Self, Lp<'_>) -> Result<()>,
    ) -> Result<()> {
        let at = frame.occupant;
        if frame.parent.is_some() {
            self.ride_tick_enter(lp, at);
        }
        self.base_tick_occupant(lp, at);
        if occupant_removed(lp, at) {
            return Ok(());
        }
        let result = body(self, lp);
        if let Some(vehicle) = frame.parent
            && !occupant_removed(lp, at)
        {
            self.ride_tick_leave(lp, vehicle, at);
        }
        result
    }

    /// `rideTick`'s reset: a passenger starts its turn with no motion and no fall.
    fn ride_tick_enter(&mut self, lp: Lp<'_>, at: ServerOccupant) {
        let ServerOccupant::Entity(key) = at else {
            return;
        };
        let mut edit = self.edit_server(lp);
        if let Some((mut actor, _)) = edit.turn_view(key) {
            actor.set_velocity(Vec3::ZERO);
            actor.set_fall_distance(0.0);
        }
    }

    /// `rideTick`'s end: the vehicle positions the passenger it just ticked.
    fn ride_tick_leave(&mut self, lp: Lp<'_>, vehicle: ServerOccupant, at: ServerOccupant) {
        self.position_passenger(lp, vehicle, at);
    }

    /// `Entity.baseTick`: the same parts, in the same order, for an entity and a player.
    fn base_tick_occupant(&mut self, lp: Lp<'_>, at: ServerOccupant) {
        for step in BaseStep::ALL {
            if occupant_removed(lp, at) {
                return;
            }
            match step {
                BaseStep::BoardingCooldown => self.base_boarding_cooldown(lp, at),
                BaseStep::HandlePortal => self.base_handle_portal(lp, at),
                // The store detaches riders when their vehicle goes, and each family's body runs the other parts.
                BaseStep::VehicleCheck
                | BaseStep::Fluids
                | BaseStep::LavaAndFire
                | BaseStep::CheckBelowWorld
                | BaseStep::Freeze
                | BaseStep::Leash
                | BaseStep::TickCount
                | BaseStep::InvulnerableTime => {}
            }
        }
    }

    /// `if (boardingCooldown > 0) --boardingCooldown`, for a mob's own count.
    fn base_boarding_cooldown(&mut self, lp: Lp<'_>, at: ServerOccupant) {
        if let ServerOccupant::Entity(key) = at
            && let Some(mob) = lp.common.lv.bodies.mobs.get_mut(key)
        {
            mob.extra.boarding_cooldown = (mob.extra.boarding_cooldown - 1).max(0);
        }
    }

    /// `ServerLevel.tickPassenger` for each rider that still rides this turn's vehicle and is listed or a player.
    fn tick_passengers(
        &mut self,
        lp: Lp<'_>,
        frame: &TurnFrame<()>,
        hooks: &mut HookRound,
    ) -> Result<()> {
        let vehicle = frame.occupant;
        let riders = lp.common.lv.store.riding().passengers_of(vehicle);
        if riders.is_empty() {
            return Ok(());
        }
        let riders = riders.to_vec();
        let mut first_error = None;
        for rider in riders {
            let store = &lp.common.lv.store;
            let listed =
                matches!(rider, ServerOccupant::Player(_)) || store.tick_list().contains(rider);
            if store.riding().vehicle_of(rider) != Some(vehicle)
                || occupant_removed(lp, rider)
                || !listed
            {
                continue;
            }
            let child = TurnFrame {
                occupant: rider,
                parent: Some(vehicle),
                seats: (),
                continuation: (),
            };
            if let Err(e) = self.tick_turn(lp, &child, hooks) {
                first_error.get_or_insert(e);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    /// Each of the 25 families' own tick, run inside a turn after `baseTick`.
    fn tick_entity_body(&mut self, lp: Lp<'_>, key: EntityKey, family: Family) -> Result<()> {
        match family {
            Family::Mob => self.tick_mob_body(lp, key),
            Family::Item => Ok(self.tick_item_body(lp, key)?),
            Family::Orb => Ok(self.tick_orb_body(lp, key)?),
            Family::Projectile => self.tick_projectile_body(lp, key),
            Family::Trident => self.tick_trident_body(lp, key),
            Family::Rocket => self.tick_rocket_body(lp, key),
            Family::Tnt => self.tick_tnt_body(lp, key),
            Family::Falling => self.tick_falling_body(lp, key),
            Family::Boat => self.tick_boat_body(lp, key),
            Family::Cart => self.tick_cart_body(lp, key),
            Family::ArmorStand => self.tick_armor_stand_body(lp, key),
            Family::ItemFrame => self.tick_item_frame_body(lp, key),
            Family::Painting => self.tick_painting_body(lp, key),
            Family::Cushion => self.tick_cushion_body(lp, key),
            Family::Knot => self.tick_knot_body(lp, key),
            Family::EyeOfEnder => {
                self.tick_summoned_eye(lp, key);
                Ok(())
            }
            Family::Hook => self.tick_hook_body(lp, key),
            Family::Bolt => self.tick_bolt_body(lp, key),
            Family::Crystal => self.tick_crystal_body(lp, key),
            Family::Fangs => self.tick_fangs_body(lp, key),
            Family::OminousSpawner => self.tick_ominous_spawner_body(lp, key),
            Family::Cloud => self.tick_cloud_body(lp, key),
            Family::Dragon => self.tick_dragon_body(lp, key),
            // Display, marker and mod-registered rows have no tick of their own beyond the hooks told in the turn.
            Family::Other => Ok(()),
            Family::General => self.tick_general_body(lp, key),
        }
    }

    /// The live holder of a continuation's actor, or none once the actor, its level or what the decision relied on changed.
    pub(in crate::game) fn revalidate_continuation<T: StillHolds>(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        continuation: &TurnContinuation<T>,
    ) -> Option<Located> {
        let located = (crate::game::server_side::ServerAtRef { g: self, lp })
            .resolve_exact(continuation.actor)
            .ok()?;
        (located.level == continuation.level && continuation.then.still_holds(self, lp, &located))
            .then_some(located)
    }

    fn occupant_wire_id(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        at: ServerOccupant,
    ) -> Option<u32> {
        match at {
            ServerOccupant::Entity(key) => lp.common.lv.store.base(key).map(|b| b.id.wire() as u32),
            ServerOccupant::Player(body) => self
                .server
                .players
                .header(body.key)
                .map(|header| header.identity.entity_id as u32),
        }
    }
}

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt5 as _;
use sunrise_gameplay_common::game::native_ticks::NativeTicksGameExt1 as _;
