//! Two-arm side dispatchers owned by lane `mobs-rest`.
use crate::game::minecarts;
use crate::game::{
    boats_common::Boat, collision_source::Mover, commands_common::Target,
    entity_common::InsideSources,
};
use std::cell::Ref;
use std::collections::HashMap;
use sunrise_core::{
    geometry::{Aabb, Vec3},
    position::BlockPos,
};
use sunrise_items::items::ItemStack;
use sunrise_sim::{
    entities::ItemEntity,
    entity_solids::{Candidate, Solids},
    motion::BodyRestitution,
};
use sunrise_sim::{join_seq::JoinList, mobs::Mob};
use sunrise_world::ground_support::GroundState;
use sunrise_world::registry::BlockStateId;

pub trait MobsRestSideGameExt<'__sg>: crate::game::SideGame<'__sg> {
    #[inline(always)]
    fn side_remote_general_type_slot(&self, id: u32) -> Option<usize> {
        <Self::State as SideOps>::side_remote_general_type_slot(self.side_state(), id)
    }

    #[inline(always)]
    fn side_move_guest_entity_id(&self, conn: u32) -> Option<u32> {
        <Self::State as SideOps>::side_move_guest_entity_id(self.side_state(), conn)
    }

    fn side_boat_client_controlled(&self, lp: &crate::game::Turn<Self::TurnSide>, id: u32) -> bool {
        <Self::State as SideOps>::side_boat_client_controlled(lp, self, id)
    }

    #[inline(always)]
    fn side_cart_rail_direction(
        &self,
        lp: &crate::game::Turn<Self::TurnSide>,
        cart: Option<u32>,
        state: BlockStateId,
        pos: BlockPos,
        text: &str,
        vanilla: minecarts::Shape,
    ) -> minecarts::Shape {
        <Self::State as SideOps>::side_cart_rail_direction(
            lp, self, cart, state, pos, text, vanilla,
        )
    }

    fn side_passenger_riding_position(
        &self,
        lp: &crate::game::Turn<Self::TurnSide>,
        vehicle: u32,
        me: Option<u32>,
        own_seat: Option<Vec3>,
        index: &HashMap<u32, usize>,
    ) -> Option<glam::DVec3> {
        <Self::State as SideOps>::side_passenger_riding_position(
            lp, self, vehicle, me, own_seat, index,
        )
    }

    fn side_position_riders(&mut self, lp: &mut crate::game::Turn<Self::TurnSide>) {
        <Self::State as SideOps>::side_position_riders(lp, self)
    }

    fn side_general_passenger_position(
        &self,
        lp: &crate::game::Turn<Self::TurnSide>,
        vehicle: u32,
        rider: u32,
    ) -> Option<Vec3> {
        <Self::State as SideOps>::side_general_passenger_position(lp, self, vehicle, rider)
    }

    fn side_play_player_bound_sound(
        &mut self,
        lp: &mut crate::game::Turn<Self::TurnSide>,
        event: &str,
        source: usize,
        volume: f32,
        pitch: f32,
        except_actor: bool,
    ) {
        <Self::State as SideOps>::side_play_player_bound_sound(
            lp,
            self,
            event,
            source,
            volume,
            pitch,
            except_actor,
        )
    }

    fn side_player_equipped(
        &mut self,
        lp: &mut crate::game::Turn<Self::TurnSide>,
        slot: &str,
        new: Option<&ItemStack>,
    ) {
        <Self::State as SideOps>::side_player_equipped(lp, self, slot, new)
    }

    fn side_boat_can_simulate_movement(
        &self,
        lp: &crate::game::Turn<Self::TurnSide>,
        id: u32,
    ) -> bool {
        <Self::State as SideOps>::side_boat_can_simulate_movement(lp, self, id)
    }

    fn side_boat_has_room(&self, lp: &crate::game::Turn<Self::TurnSide>, i: usize) -> bool {
        <Self::State as SideOps>::side_boat_has_room(lp, self, i)
    }

    fn side_player_boat_seat(&self, lp: &crate::game::Turn<Self::TurnSide>, i: usize) -> Vec3 {
        <Self::State as SideOps>::side_player_boat_seat(lp, self, i)
    }

    fn side_tick_boat_leash(&mut self, lp: &mut crate::game::Turn<Self::TurnSide>, b: &mut Boat) {
        <Self::State as SideOps>::side_tick_boat_leash(lp, self, b)
    }

    fn side_finish_body_restitution(
        &mut self,
        lp: &mut crate::game::Turn<Self::TurnSide>,
        entity: (u32, &str),
        feet: Vec3,
        response: BodyRestitution,
    ) -> Vec3 {
        <Self::State as SideOps>::side_finish_body_restitution(lp, self, entity, feet, response)
    }

    fn side_body_step_on(
        &mut self,
        lp: &mut crate::game::Turn<Self::TurnSide>,
        entity: (u32, &str),
        footprint: (Vec3, Aabb),
        ground: &GroundState,
        velocity: &mut Vec3,
    ) -> Vec<mod_api::EntityWrite> {
        <Self::State as SideOps>::side_body_step_on(lp, self, entity, footprint, ground, velocity)
    }

    fn side_item_fall_on(
        &mut self,
        lp: &mut crate::game::Turn<Self::TurnSide>,
        id: u32,
        on: BlockPos,
        distance: f64,
    ) {
        <Self::State as SideOps>::side_item_fall_on(lp, self, id, on, distance)
    }

    fn side_item_post_move_contacts(
        &mut self,
        lp: &mut crate::game::Turn<Self::TurnSide>,
        item: &mut ItemEntity,
        client: bool,
        sources: InsideSources<'_>,
    ) -> bool {
        <Self::State as SideOps>::side_item_post_move_contacts(lp, self, item, client, sources)
    }

    fn side_hurt_lent_item_entity(
        &mut self,
        lp: &mut crate::game::Turn<Self::TurnSide>,
        item: &mut ItemEntity,
        amount: f32,
        damage_type: &str,
    ) {
        <Self::State as SideOps>::side_hurt_lent_item_entity(lp, self, item, amount, damage_type);
    }

    fn side_queue_boat_contact_hurts(&mut self, id: u32, hurts: Vec<(&'static str, f32)>) {
        <Self::State as SideOps>::side_queue_boat_contact_hurts(self, id, hurts);
    }

    fn side_apply_boat_contact_hurts(
        &mut self,
        lp: &mut crate::game::Turn<Self::TurnSide>,
        id: u32,
    ) -> bool {
        <Self::State as SideOps>::side_apply_boat_contact_hurts(lp, self, id)
    }

    fn side_boat_collision_root(
        &self,
        lp: &crate::game::Turn<Self::TurnSide>,
        id: u32,
        target: Target,
    ) -> Option<u32> {
        <Self::State as SideOps>::side_boat_collision_root(lp, self, id, target)
    }

    fn side_vehicle_solids(
        &self,
        lp: &crate::game::Turn<Self::TurnSide>,
        mover: Mover<'_>,
        solids: &Solids,
        each: &mut dyn FnMut(&Candidate, Option<usize>),
    ) {
        <Self::State as SideOps>::side_vehicle_solids(lp, self, mover, solids, each)
    }

    fn side_resident_dragon_part_index(
        &self,
        lp: &crate::game::Turn<Self::TurnSide>,
        id: u32,
    ) -> Option<usize> {
        <Self::State as SideOps>::side_resident_dragon_part_index(lp, self, id)
    }

    fn side_entity_in(&self, lp: &crate::game::Turn<Self::TurnSide>, room: Aabb) -> bool {
        <Self::State as SideOps>::side_entity_in(lp, self, room)
    }

    fn side_pick_knot_fence(
        &self,
        lp: &crate::game::Turn<Self::TurnSide>,
        id: u32,
    ) -> Option<[i32; 3]> {
        <Self::State as SideOps>::side_pick_knot_fence(lp, self, id)
    }

    fn side_entity_is_taken(&self, lp: &crate::game::Turn<Self::TurnSide>, id: u32) -> bool {
        <Self::State as SideOps>::side_entity_is_taken(lp, self, id)
    }

    fn side_own_passenger_index(
        &self,
        lp: &crate::game::Turn<Self::TurnSide>,
        mob_id: u32,
    ) -> usize {
        <Self::State as SideOps>::side_own_passenger_index(lp, self, mob_id)
    }

    #[inline(always)]
    fn side_game_side_fields<'a>(
        &'a self,
        common: &crate::game::CommonTurn,
        pl: &'a <Self::TurnSide as crate::game::TurnSide>::Pl,
    ) -> crate::game::native_surface::SideMeta<'a> {
        <Self::State as SideOps>::side_game_side_fields(common, pl, self)
    }
}
impl<'__sg, T: crate::game::SideGame<'__sg>> MobsRestSideGameExt<'__sg> for T {}

// Generated by Shape G codemod from side_* role dispatchers.
pub trait SideOps: Sized + crate::game::HasTurn {
    type Game<'g>;

    fn side_indexed_mob_rider_slots<'a>(
        &'a self,
        mobs: &JoinList<Mob>,
        id: u32,
    ) -> Option<Ref<'a, [usize]>>;
    fn side_cart_rail_direction(
        lp: &crate::game::Turn<Self::TurnSide>,
        game: &Self::Game<'_>,
        cart: Option<u32>,
        state: BlockStateId,
        pos: BlockPos,
        text: &str,
        vanilla: minecarts::Shape,
    ) -> minecarts::Shape;
    fn side_remote_general_type_slot(&self, id: u32) -> Option<usize>;
    fn side_move_guest_entity_id(&self, conn: u32) -> Option<u32>;
    fn side_boat_client_controlled(
        lp: &crate::game::Turn<Self::TurnSide>,
        game: &Self::Game<'_>,
        id: u32,
    ) -> bool;
    fn side_remote_general_rotation(&self, id: u32) -> Option<[f32; 2]>;

    fn side_passenger_riding_position(
        lp: &crate::game::Turn<Self::TurnSide>,
        game: &Self::Game<'_>,
        vehicle: u32,
        me: Option<u32>,
        own_seat: Option<Vec3>,
        index: &HashMap<u32, usize>,
    ) -> Option<glam::DVec3>;
    fn side_position_riders(lp: &mut crate::game::Turn<Self::TurnSide>, game: &mut Self::Game<'_>);
    fn side_general_passenger_position(
        lp: &crate::game::Turn<Self::TurnSide>,
        game: &Self::Game<'_>,
        vehicle: u32,
        rider: u32,
    ) -> Option<Vec3>;
    fn side_play_player_bound_sound(
        lp: &mut crate::game::Turn<Self::TurnSide>,
        game: &mut Self::Game<'_>,
        event: &str,
        source: usize,
        volume: f32,
        pitch: f32,
        except_actor: bool,
    );
    fn side_player_equipped(
        lp: &mut crate::game::Turn<Self::TurnSide>,
        game: &mut Self::Game<'_>,
        slot: &str,
        new: Option<&ItemStack>,
    );
    fn side_boat_can_simulate_movement(
        lp: &crate::game::Turn<Self::TurnSide>,
        game: &Self::Game<'_>,
        id: u32,
    ) -> bool;
    fn side_boat_has_room(
        lp: &crate::game::Turn<Self::TurnSide>,
        game: &Self::Game<'_>,
        i: usize,
    ) -> bool;
    fn side_player_boat_seat(
        lp: &crate::game::Turn<Self::TurnSide>,
        game: &Self::Game<'_>,
        i: usize,
    ) -> Vec3;
    fn side_tick_boat_leash(
        lp: &mut crate::game::Turn<Self::TurnSide>,
        game: &mut Self::Game<'_>,
        b: &mut Boat,
    );
    fn side_finish_body_restitution(
        lp: &mut crate::game::Turn<Self::TurnSide>,
        game: &mut Self::Game<'_>,
        entity: (u32, &str),
        feet: Vec3,
        response: BodyRestitution,
    ) -> Vec3;
    fn side_body_step_on(
        lp: &mut crate::game::Turn<Self::TurnSide>,
        game: &mut Self::Game<'_>,
        entity: (u32, &str),
        footprint: (Vec3, Aabb),
        ground: &GroundState,
        velocity: &mut Vec3,
    ) -> Vec<mod_api::EntityWrite>;
    fn side_item_fall_on(
        lp: &mut crate::game::Turn<Self::TurnSide>,
        game: &mut Self::Game<'_>,
        id: u32,
        on: BlockPos,
        distance: f64,
    );
    fn side_item_post_move_contacts(
        lp: &mut crate::game::Turn<Self::TurnSide>,
        game: &mut Self::Game<'_>,
        item: &mut ItemEntity,
        client: bool,
        sources: InsideSources<'_>,
    ) -> bool;
    fn side_hurt_lent_item_entity(
        lp: &mut crate::game::Turn<Self::TurnSide>,
        game: &mut Self::Game<'_>,
        item: &mut ItemEntity,
        amount: f32,
        damage_type: &str,
    );
    fn side_queue_boat_contact_hurts(
        game: &mut Self::Game<'_>,
        id: u32,
        hurts: Vec<(&'static str, f32)>,
    );
    fn side_apply_boat_contact_hurts(
        lp: &mut crate::game::Turn<Self::TurnSide>,
        game: &mut Self::Game<'_>,
        id: u32,
    ) -> bool;
    fn side_boat_collision_root(
        lp: &crate::game::Turn<Self::TurnSide>,
        game: &Self::Game<'_>,
        id: u32,
        target: Target,
    ) -> Option<u32>;
    fn side_vehicle_solids(
        lp: &crate::game::Turn<Self::TurnSide>,
        game: &Self::Game<'_>,
        mover: Mover<'_>,
        solids: &Solids,
        each: &mut dyn FnMut(&Candidate, Option<usize>),
    );
    fn side_resident_dragon_part_index(
        lp: &crate::game::Turn<Self::TurnSide>,
        game: &Self::Game<'_>,
        id: u32,
    ) -> Option<usize>;
    fn side_entity_in(
        lp: &crate::game::Turn<Self::TurnSide>,
        game: &Self::Game<'_>,
        room: Aabb,
    ) -> bool;
    fn side_pick_knot_fence(
        lp: &crate::game::Turn<Self::TurnSide>,
        game: &Self::Game<'_>,
        id: u32,
    ) -> Option<[i32; 3]>;
    fn side_entity_is_taken(
        lp: &crate::game::Turn<Self::TurnSide>,
        game: &Self::Game<'_>,
        id: u32,
    ) -> bool;
    fn side_own_passenger_index(
        lp: &crate::game::Turn<Self::TurnSide>,
        game: &Self::Game<'_>,
        mob_id: u32,
    ) -> usize;
    fn side_game_side_fields<'a>(
        common: &crate::game::CommonTurn,
        pl: &'a <Self::TurnSide as crate::game::TurnSide>::Pl,
        game: &'a Self::Game<'_>,
    ) -> crate::game::native_surface::SideMeta<'a>;
}
