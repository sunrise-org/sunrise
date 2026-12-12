//! Mob metadata and live attributes, built on the owning server thread.
use super::*;

pub(in crate::game) fn take_mob_dirty_attributes(
    lp: &mut crate::game::server_side::ServerTurn,
    after: u32,
    out: &mut States,
) {
    let lv = &mut lp.common.lv;
    for (key, m) in lv.bodies.mobs.iter_mut() {
        let Some(id) = lv.store.base(key).map(|base| base.id.get()) else {
            continue;
        };
        if id <= after {
            continue;
        }
        let Some(live) = m.extra.live.built_mut() else {
            continue;
        };
        let dirty = sunrise_sim::lan::attributes::take_dirty(live);
        if dirty.is_empty() {
            continue;
        }
        if let Some(e) = out.as_mut_slice().iter_mut().find(|e| e.id == id as i32) {
            e.dirty_attributes = dirty;
        }
    }
}

impl crate::game::ServerGame<'_> {
    pub(in crate::game::server_side) fn fill_mob_state(
        &self,
        _lp: &crate::game::server_side::ServerTurn,
        m: &Mob,
        synced: sunrise_sim::mobs::MobSyncedRef<'_>,
        _hub: &Hub,
        _player_entity: Option<i32>,
        speeds: &mut super::super::lan_attributes::SpeedByType,
        e: &mut sunrise_sim::lan::entity::EntityState,
    ) {
        // HappyGhast.aiStep: precise while on a still timeout; the tracker syncs its 0 -> >0 edge at once.
        let ghast = m.species() == sunrise_sim::mobs::Species::HappyGhast;
        e.precise = ghast && sunrise_sim::mobs::happy_ghast::on_still_timeout(m);
        e.sync_when_precise = ghast;
        self.mob_attributes(m, synced, speeds, &mut e.attributes);
    }
}
