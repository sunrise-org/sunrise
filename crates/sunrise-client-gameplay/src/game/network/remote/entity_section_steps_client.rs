use crate::game::ClientGame;
use sunrise_core::geometry::Vec3;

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
    game.with_lifted_dropped(lp, |game, lp, items| {
        let mut i = 0;
        while i < items.len() {
            let (_, discarded) = game.tick_item_with_block_contacts(
                lp,
                &mut items[i],
                None,
                &[],
                true,
                None,
                &mut |splash| entered.push(splash),
            );
            let from = items[i].previous;
            let to = items[i].core.position;
            if !discarded {
                let live = game.entity_section_step_visible(
                    lp,
                    items[i].core.id,
                    [from.x, from.y, from.z],
                    [to.x, to.y, to.z],
                );
                if !live {
                    items.remove(i);
                    continue;
                }
            }
            if discarded {
                items.remove(i);
            } else {
                i += 1;
            }
        }
    });
}

#[cfg(feature = "client")]
impl ClientGame<'_> {
    #[inline(always)]
    fn with_lifted_dropped<R>(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        work: impl FnOnce(
            &mut Self,
            &mut crate::game::ClientTurn,
            &mut sunrise_sim::join_seq::JoinList<sunrise_sim::entities::ItemEntity>,
        ) -> R,
    ) -> R {
        let mut items = lp.common.lv.entities.dropped.lift();
        let result = work(self, lp, &mut items);
        self.put_back_dropped(&mut lp.common, items);
        result
    }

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
        let pos = if let Some(m) = self
            .common
            .mob_index
            .get_ref(&lp.common.lv.entities.mobs, id as u32)
        {
            [m.core.position.x, m.core.position.z]
        } else if let Some(i) = self.client.interactions.get(&id) {
            [i.position.x, i.position.z]
        } else if let Some(a) = lp
            .common
            .lv
            .entities
            .armor_stands
            .iter()
            .find(|a| a.core.id == id as u32)
        {
            [a.core.position.x, a.core.position.z]
        } else if let Some(b) = lp
            .common
            .lv
            .entities
            .boats
            .iter()
            .find(|b| b.core.id == id as u32)
        {
            [b.core.position.x, b.core.position.z]
        } else if let Some(c) = lp
            .common
            .lv
            .entities
            .carts
            .iter()
            .find(|c| c.core.id == id as u32)
        {
            [c.core.position.x, c.core.position.z]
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
    /// The driven vehicle put at `position` with `rotation`, its section crossing filed.
    pub(in crate::game::client_side) fn remote_move_vehicle_and_file(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        position: [f64; 3],
        rotation: (f32, f32),
    ) {
        self.remote_move_vehicle(lp, position, rotation);
        let boat = lp.common.pl.riding.filter(|&id| self.controls_boat(lp, id));
        if let Some(id) = self.driven_mount(lp).map(|m| m.core.id).or(boat) {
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
