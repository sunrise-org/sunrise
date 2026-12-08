use crate::game::ClientGame;
use sunrise_core::geometry::Vec3;
#[cfg(feature = "client")]
use sunrise_sim::store::{base::EntityBase, key::EntityKey, occupant::ClientOccupant};

#[cfg(feature = "client")]
pub(in crate::game) fn player_teleport(
    lp: &mut crate::game::ClientTurn,
    game: &mut crate::game::ClientGame<'_>,
    had_player: bool,
    from: Vec3,
    to: Vec3,
) {
    if had_player && let Ok(id) = u32::try_from(game.own_entity_id(lp)) {
        game.remote_entity_section_step(lp, id, from, to);
    }
}

#[cfg(feature = "client")]
pub(in crate::game) fn tick_items(
    lp: &mut crate::game::ClientTurn,
    game: &mut crate::game::ClientGame<'_>,
    entered: &mut Vec<sunrise_sim::entities::ItemSplash>,
) {
    let keys: Vec<EntityKey> = lp
        .common
        .lv
        .bodies
        .items
        .iter()
        .map(|(key, _)| key)
        .collect();
    for key in keys {
        let Some(id) = game.client.replicas.wire_of_key(key) else {
            continue;
        };
        let Some(mut item) = lp.common.lv.bodies.items.remove(key) else {
            continue;
        };
        let base = *game
            .client
            .replica_store
            .view()
            .base(key)
            .expect("a live item has a base");
        let (mut pos, mut vel, mut fall, mut fire, mut ticks) = (
            base.position(),
            base.velocity,
            base.fall_distance,
            base.fire_ticks,
            base.tick_count,
        );
        let (_, discarded) = game.tick_item_with_block_contacts(
            lp,
            &mut item,
            id.get(),
            (&mut pos, &mut vel, &mut fall, &mut fire, &mut ticks),
            None,
            &[],
            true,
            &mut |splash| entered.push(splash),
        );
        let on_ground = item.ground.on_ground;
        lp.common.lv.bodies.items.insert(key, item);
        {
            let mut edit = game.client.replica_store.edit();
            let _ = edit.set_position(ClientOccupant(key), pos);
            if let Some((mut actor, _)) = edit.turn_view(key) {
                actor.set_velocity(vel);
                actor.set_fall_distance(fall);
                actor.set_fire_ticks(fire);
                actor.set_on_ground(on_ground);
            }
        }
        if discarded {
            game.retire_replica(lp, id.wire());
            continue;
        }
        let from = game.client.replicas.live_pose(key).map(|pose| pose.old_pos);
        let to = game
            .client
            .replica_store
            .view()
            .base(key)
            .map(EntityBase::position);
        if let (Some(from), Some(to)) = (from, to)
            && !game.entity_section_step_visible(
                lp,
                id.get(),
                [from.x, from.y, from.z],
                [to.x, to.y, to.z],
            )
        {
            game.retire_replica(lp, id.wire());
        }
    }
}

#[cfg(feature = "client")]
impl ClientGame<'_> {
    /// `ClientLevel.isTickingEntity`: players always tick; other entities tick while their chunk is loaded.
    pub(in crate::game::client_side) fn remote_entity_is_ticking(
        &self,
        lp: &crate::game::ClientTurn,
        id: i32,
    ) -> bool {
        let Some(r) = self.client.remote.as_ref() else {
            return true;
        };
        if r.entity_id == id || r.level_players.contains_key(&id) {
            return true;
        }
        let stored = self
            .client
            .replicas
            .key_by_wire_i32(id)
            .and_then(|key| self.client.replica_store.view().base(key))
            .map(|base| {
                let at = base.position();
                [at.x, at.z]
            });
        let pos = if let Some(at) = stored {
            at
        } else if let Some(i) = self.client.interactions.get(&id) {
            [i.position.x, i.position.z]
        } else if let Some(t) = r.entities.get(&id) {
            [t.position[0], t.position[2]]
        } else {
            return false;
        };
        lp.common
            .lv
            .world
            .chunks
            .contains_key(&((pos[0].floor() as i32) >> 4, (pos[1].floor() as i32) >> 4))
    }
    pub(in crate::game) fn remote_entity_section_step(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        id: u32,
        from: Vec3,
        to: Vec3,
    ) {
        self.entity_section_step(lp, id, [from.x, from.y, from.z], [to.x, to.y, to.z]);
    }
    pub(in crate::game) fn remote_move_entity_and_file(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        id: i32,
        path: Option<super::Path>,
        rotation: Option<(f32, f32)>,
        on_ground: bool,
    ) {
        self.move_entity(lp, id, path, rotation, on_ground, super::MovePacket::Move);
        self.entity_section_moved_id(lp, id as u32);
    }
    /// The driven vehicle put at `position` with `rotation`, its interpolation cancelled and its section crossing filed.
    pub(in crate::game::client_side) fn remote_move_vehicle_and_file(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        position: [f64; 3],
        rotation: (f32, f32),
    ) {
        let Some(root) = self.remote_move_vehicle(position, rotation) else {
            return;
        };
        if let Some(interp) = self
            .client
            .replicas
            .live_pose_mut(root)
            .and_then(|pose| pose.interp.as_mut())
        {
            interp.cancel();
        }
        if let Some(id) = self.client.replicas.wire_of_key(root).map(|w| w.get()) {
            self.entity_section_moved_id(lp, id);
        }
    }
    pub(in crate::game::client_side) fn remote_position_sync_and_file(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        id: i32,
        path: super::Path,
        yaw: f32,
        pitch: f32,
        on_ground: bool,
    ) {
        let packet = if self.remote_entity_is_ticking(lp, id) {
            super::MovePacket::PositionSync
        } else {
            super::MovePacket::PositionSyncSnap
        };
        self.move_entity(lp, id, Some(path), Some((yaw, pitch)), on_ground, packet);
        self.entity_section_moved_id(lp, id as u32);
    }
}

use sunrise_gameplay_common::game::entity_common::EntityCommonGameExt1 as _;

use sunrise_gameplay_common::game::entity_sections::EntitySectionsGameExt1 as _;

use sunrise_gameplay_common::game::player_identity::PlayerIdentityGameExt1 as _;
