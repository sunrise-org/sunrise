#[allow(unused_variables)]
impl SideOps for crate::game::server_side::ServerState {
    type Game<'g> = crate::game::ServerGame<'g>;

    fn side_indexed_mob_rider_slots<'a>(
        &'a self,
        mobs: &JoinList<Mob>,
        id: u32,
    ) -> Option<Ref<'a, [usize]>> {
        self.vehicle_mobs.indexed_mob_rider_slots(mobs, id)
    }
    fn side_cart_rail_direction(
        lp: &crate::game::server_side::ServerTurn,
        game: &Self::Game<'_>,
        cart: Option<u32>,
        state: BlockStateId,
        pos: BlockPos,
        text: &str,
        vanilla: minecarts::Shape,
    ) -> minecarts::Shape {
        game.server_cart_rail_direction(lp, cart, state, pos, text, vanilla)
    }
    fn side_remote_general_type_slot(&self, id: u32) -> Option<usize> {
        None
    }
    fn side_move_guest_entity_id(&self, conn: u32) -> Option<u32> {
        self.lan
            .as_ref()?
            .hub
            .guest(conn)
            .map(|g| g.entity_id as u32)
    }
    fn side_boat_client_controlled(
        lp: &crate::game::server_side::ServerTurn,
        game: &Self::Game<'_>,
        id: u32,
    ) -> bool {
        lp.common.pl.riding == Some(id) || game.ridden_by_guest(lp, id)
    }
    fn side_remote_general_rotation(&self, id: u32) -> Option<[f32; 2]> {
        None
    }

    fn side_passenger_riding_position(
        lp: &crate::game::server_side::ServerTurn,
        game: &Self::Game<'_>,
        vehicle: u32,
        me: Option<u32>,
        own_seat: Option<Vec3>,
        index: &HashMap<u32, usize>,
    ) -> Option<glam::DVec3> {
        game.server_passenger_riding_position(lp, vehicle, me, own_seat, index)
    }
    fn side_position_riders(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
    ) {
        {
            game.server_position_riders(lp);
        }
    }
    fn side_general_passenger_position(
        lp: &crate::game::server_side::ServerTurn,
        game: &Self::Game<'_>,
        vehicle: u32,
        rider: u32,
    ) -> Option<Vec3> {
        game.server_general_passenger_position(lp, vehicle, rider)
    }
    fn side_play_player_bound_sound(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
        event: &str,
        source: usize,
        volume: f32,
        pitch: f32,
        except_actor: bool,
    ) {
        {
            game.server_play_player_bound_sound(lp, event, source, volume, pitch, except_actor);
        }
    }
    fn side_player_equipped(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
        slot: &str,
        new: Option<&ItemStack>,
    ) {
        {
            game.server_player_equipped(lp, slot, new);
        }
    }
    fn side_boat_can_simulate_movement(
        lp: &crate::game::server_side::ServerTurn,
        game: &Self::Game<'_>,
        id: u32,
    ) -> bool {
        game.server_boat_can_simulate_movement(lp, id)
    }
    fn side_boat_has_room(
        lp: &crate::game::server_side::ServerTurn,
        game: &Self::Game<'_>,
        i: usize,
    ) -> bool {
        game.server_boat_has_room(lp, i)
    }
    fn side_player_boat_seat(
        lp: &crate::game::server_side::ServerTurn,
        game: &Self::Game<'_>,
        i: usize,
    ) -> Vec3 {
        game.server_player_boat_seat(lp, i)
    }
    fn side_tick_boat_leash(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
        b: &mut Boat,
    ) {
        {
            game.server_tick_boat_leash(lp, b);
        }
    }
    fn side_finish_body_restitution(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
        entity: (u32, &str),
        feet: Vec3,
        response: BodyRestitution,
    ) -> Vec3 {
        game.server_finish_body_restitution(lp, entity, feet, response)
    }
    fn side_body_step_on(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
        entity: (u32, &str),
        footprint: (Vec3, Aabb),
        ground: &GroundState,
        velocity: &mut Vec3,
    ) -> Vec<mod_api::EntityWrite> {
        game.server_body_step_on(lp, entity, footprint, ground, velocity)
    }
    fn side_item_fall_on(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
        id: u32,
        on: BlockPos,
        distance: f64,
    ) {
        {
            game.server_item_fall_on(lp, id, on, distance);
        }
    }
    fn side_item_post_move_contacts(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
        item: &mut ItemEntity,
        client: bool,
        sources: sunrise_gameplay_common::game::entity_common::InsideSources<'_>,
    ) -> bool {
        game.server_item_post_move_contacts(lp, item, client, sources)
    }
    fn side_hurt_lent_item_entity(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
        item: &mut ItemEntity,
        amount: f32,
        damage_type: &str,
    ) {
        game.hurt_lent_item_entity(lp, item, amount, damage_type, None, None, None);
    }
    fn side_queue_boat_contact_hurts(
        game: &mut Self::Game<'_>,
        id: u32,
        hurts: Vec<(&'static str, f32)>,
    ) {
        game.queue_vehicle_contact_hurts(Target::Boat(id), hurts);
    }
    fn side_apply_boat_contact_hurts(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
        id: u32,
    ) -> bool {
        game.apply_vehicle_contact_hurts(lp, Target::Boat(id))
    }
    fn side_boat_collision_root(
        lp: &crate::game::server_side::ServerTurn,
        game: &Self::Game<'_>,
        id: u32,
        target: Target,
    ) -> Option<u32> {
        game.server_boat_collision_root(lp, id, target)
    }
    fn side_vehicle_solids(
        lp: &crate::game::server_side::ServerTurn,
        game: &Self::Game<'_>,
        mover: Mover<'_>,
        solids: &Solids,
        each: &mut dyn FnMut(&Candidate, Option<usize>),
    ) {
        {
            game.server_vehicle_solids(lp, mover, solids, each);
        }
    }
    fn side_resident_dragon_part_index(
        lp: &crate::game::server_side::ServerTurn,
        game: &Self::Game<'_>,
        id: u32,
    ) -> Option<usize> {
        game.server_resident_dragon_part_index(lp, id)
    }
    fn side_entity_in(
        lp: &crate::game::server_side::ServerTurn,
        game: &Self::Game<'_>,
        room: Aabb,
    ) -> bool {
        game.server_entity_in(lp, room)
    }
    fn side_pick_knot_fence(
        lp: &crate::game::server_side::ServerTurn,
        game: &Self::Game<'_>,
        id: u32,
    ) -> Option<[i32; 3]> {
        game.server_pick_knot_fence(lp, id)
    }
    fn side_entity_is_taken(
        lp: &crate::game::server_side::ServerTurn,
        game: &Self::Game<'_>,
        id: u32,
    ) -> bool {
        game.server_entity_is_taken(lp, id)
    }
    fn side_own_passenger_index(
        lp: &crate::game::server_side::ServerTurn,
        game: &Self::Game<'_>,
        mob_id: u32,
    ) -> usize {
        game.server_own_passenger_index(lp, mob_id)
    }
    fn side_game_side_fields<'a>(
        common: &sunrise_gameplay_common::game::CommonTurn,
        _pl: &'a Box<crate::game::server_side::ServerPlayer>,
        game: &'a Self::Game<'_>,
    ) -> sunrise_gameplay_common::game::native_surface::SideMeta<'a> {
        game.server_game_side_meta(common)
    }
}
use std::cell::Ref;
use std::collections::HashMap;
use sunrise_core::geometry::Aabb;
use sunrise_core::geometry::Vec3;
use sunrise_core::position::BlockPos;
use sunrise_gameplay_common::game::boats_common::Boat;
use sunrise_gameplay_common::game::collision_source::Mover;
use sunrise_gameplay_common::game::commands_common::Target;
use sunrise_gameplay_common::game::minecarts;
use sunrise_gameplay_common::game::side_ops::mobs_rest::SideOps;
use sunrise_items::items::ItemStack;
use sunrise_sim::entities::ItemEntity;
use sunrise_sim::entity_solids::Candidate;
use sunrise_sim::entity_solids::Solids;
use sunrise_sim::join_seq::JoinList;
use sunrise_sim::mobs::Mob;
use sunrise_sim::motion::BodyRestitution;
use sunrise_world::ground_support::GroundState;
use sunrise_world::registry::BlockStateId;
