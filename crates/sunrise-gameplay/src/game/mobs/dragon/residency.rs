//! Dragon-owned identity and attachment metadata.
use super::*;
use sunrise_gameplay_common::game::resident_state::LevelBodies;
use sunrise_sim::store::classes_generated::{EnderDragonC, LivingEntityC, MobC};

/// The key of the level's one dragon body, if it holds one.
pub(in crate::game) fn dragon_key(lp: &crate::game::server_side::ServerTurn) -> Option<EntityKey> {
    lp.common
        .lv
        .bodies
        .dragons
        .iter()
        .next()
        .map(|(key, _)| key)
}

pub(in crate::game) fn dragon_ref(lp: &crate::game::server_side::ServerTurn) -> Option<&Dragon> {
    dragon_in(&lp.common.lv.bodies)
}

pub(in crate::game) fn dragon_mut(
    lp: &mut crate::game::server_side::ServerTurn,
) -> Option<&mut Dragon> {
    dragon_in_mut(&mut lp.common.lv.bodies)
}

/// The level's one dragon body, borrowing only the bodies so the rest of the turn stays usable.
pub(in crate::game) fn dragon_in(bodies: &LevelBodies) -> Option<&Dragon> {
    bodies.dragons.iter().next().map(|(_, dragon)| dragon)
}

pub(in crate::game) fn dragon_in_mut(bodies: &mut LevelBodies) -> Option<&mut Dragon> {
    bodies.dragons.iter_mut().next().map(|(_, dragon)| dragon)
}

/// `EntityType.ENDER_DRAGON`: sized 16 by 8.
pub(in crate::game) fn dragon_box(at: Vec3) -> Aabb {
    Aabb::new(
        Vec3::new(at.x - 8.0, at.y, at.z - 8.0),
        Vec3::new(at.x + 8.0, at.y + 8.0, at.z + 8.0),
    )
}

impl crate::game::ServerGame<'_> {
    /// Install a replacement only after retiring the previous parts' sidecars.
    pub fn replace_resident_dragon(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        dragon: Dragon,
    ) -> Option<EntityKey> {
        if let Some(key) = dragon_key(lp) {
            self.discard_resident_dragon(lp, key);
        }
        self.admit_dragon(lp, dragon, None)
    }

    /// Files a dragon body and its eight parts in the store, minting nine ids when `dragon.id == 0`.
    pub fn admit_dragon(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mut dragon: Dragon,
        uuid: Option<[i32; 4]>,
    ) -> Option<EntityKey> {
        if dragon.id == 0 {
            dragon.id = candidate_entity_id(self.server.next_entity);
            commit_dragon_and_part_ids(&mut self.server.next_entity);
        }
        let id = dragon.id;
        let kind = sunrise_sim::lan::track::settings::kind_by_name("minecraft:ender_dragon")?;
        let uuid = uuid
            .or_else(|| lp.common.lv.persist.uuids.get(&id).copied())
            .unwrap_or_else(|| sunrise_sim::save::insecure_uuid(&mut random_source::entity()));
        lp.common.lv.persist.uuids.insert(id, uuid);
        let base = EntityBase::new(
            EntityId::new(id)?,
            kind,
            uuid,
            dragon.position,
            DEFAULT_MAX_AIR,
        );
        let bounds = dragon_box(dragon.position);
        let parts: Vec<EntityId> = (1..=8).filter_map(|n| EntityId::new(id + n)).collect();
        let key = crate::game::server_side::entity_io::admit_loaded_body(
            self,
            lp,
            base,
            ColdBase::new(),
            bounds,
            FamilyBody::for_kind(kind),
            &parts,
            true,
            move |bodies, key| {
                bodies.dragons.insert(key, dragon);
            },
        )?;
        self.sync_dragon_pose(lp);
        Some(key)
    }

    /// Publishes the dragon's position and its eight part boxes to the store.
    pub(in crate::game) fn sync_dragon_pose(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        let Some(key) = dragon_key(lp) else {
            return;
        };
        let Some(d) = dragon_ref(lp) else {
            return;
        };
        let position = d.position;
        let boxes: [Aabb; 8] = std::array::from_fn(|part| d.part_box(part));
        let mut edit = self.edit_server(lp);
        let _ = edit.set_position(ServerOccupant::Entity(key), position);
        for (part, bounds) in boxes.into_iter().enumerate() {
            edit.set_dragon_part_bounds(key, part as u8, bounds);
        }
        drop(edit);
        self.sync_dragon_synced(lp);
    }

    /// Files `DATA_PHASE`, `DATA_HEALTH_ID` and `DATA_MOB_FLAGS_ID` of the dragon into its store row.
    pub(in crate::game) fn sync_dragon_synced(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        let Some(key) = dragon_key(lp) else {
            return;
        };
        let Some(d) = dragon_ref(lp) else {
            return;
        };
        let (phase, health, flags) = (
            d.phase.id(),
            d.health.max(0.0),
            sunrise_gameplay_common::game::dragon_common::mob_flags(d),
        );
        let mut edit = self.edit_server(lp);
        let Some(mut synced) = edit.synced(ServerOccupant::Entity(key)) else {
            return;
        };
        if let Some(mut view) = synced.view::<EnderDragonC>() {
            view.set(EnderDragonC::DATA_PHASE, phase);
        }
        if let Some(mut view) = synced.view::<LivingEntityC>() {
            view.set(LivingEntityC::DATA_HEALTH_ID, health);
        }
        if let Some(mut view) = synced.view::<MobC>() {
            view.set(MobC::DATA_MOB_FLAGS_ID, flags);
        }
    }

    /// Physical retirement must forget sidecar data before IDs can be reused, not merely unregister the attachment index when the parts are dropped.
    pub fn discard_resident_dragon(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
    ) {
        self.forget_dragon_sidecars_before_discard(lp, key);
        let mut edit = self.edit_server(lp);
        edit.remove(key, RemovalReason::Discarded);
        drop(edit);
        lp.common.lv.bodies.dragons.remove(key);
    }

    #[inline(always)]
    fn forget_dragon_sidecars_before_discard(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
    ) {
        if let Some(id) = lp
            .common
            .lv
            .bodies
            .dragons
            .get(key)
            .filter(|dragon| dragon.id != 0)
            .map(|dragon| dragon.id)
        {
            for part in 0..8 {
                self.forget_entity(lp, dragon_part_id(id, part));
            }
            self.forget_entity(lp, id);
        }
    }

    /// The dragon the level holds and the index (`getSubEntities` order) of its part with that entity id, while the dragon is there, dying or not: a part is an entity for as long as its parent is.
    pub(in crate::game::server_side) fn resident_dragon_part_source<'a>(
        &self,
        lp: &'a crate::game::server_side::ServerTurn,
        id: u32,
    ) -> Option<(&'a Dragon, usize)> {
        let entry = lp
            .common
            .lv
            .store
            .dragon_parts()
            .iter()
            .find(|entry| entry.part_id.get() == id)?;
        let dragon = lp.common.lv.bodies.dragons.get(entry.dragon)?;
        Some((dragon, usize::from(entry.part)))
    }

    pub(in crate::game) fn server_resident_dragon_part_index(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
    ) -> Option<usize> {
        self.resident_dragon_part_source(lp, id)
            .map(|(_, part)| part)
    }
}

#[cfg(test)]
mod departure_order_tests {
    use super::*;
    use crate::game::native_entity_refs::tests::with_resident_game;

    #[test]
    #[ignore = "daily"]
    fn dragon_discard_forgets_part_sidecars_while_the_dragon_is_present() {
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let mut dragon = Dragon::new(
                    Vec3::ZERO,
                    0.0,
                    sunrise_level::random_source::fresh_entity_random(),
                );
                dragon.id = 100;
                game.replace_resident_dragon(lp, dragon);
                let ids = (0..8).map(|part| dragon_part_id(100, part)).chain([100]);
                for id in ids.clone() {
                    lp.common.lv.persist.no_physics.insert(id, true);
                    lp.common.lv.persist.uuids.insert(id, [0, 0, 0, id as i32]);
                }

                let key = dragon_key(lp).expect("the dragon is resident");
                game.discard_resident_dragon(lp, key);

                assert!(dragon_key(lp).is_none());
                for id in ids {
                    assert!(!lp.common.lv.persist.no_physics.contains_key(&id));
                    assert!(!lp.common.lv.persist.uuids.contains_key(&id));
                }
            });
        });
    }
}
