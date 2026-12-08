//! Happy ghasts on the game side: putting a harness on (and shearing it
//! off), riding, getting off on top, and the ghastling a dried ghast block
//! hatches.
use crate::game::ServerGame;
use mod_api::SoundSource;
use sunrise_core::geometry::Vec3;
use sunrise_gameplay_common::game::level_sounds_common::LevelSound;
use sunrise_sim::mobs::{MobEvent, happy_ghast};
use sunrise_world::registry::BlockStateId;

impl ServerGame<'_> {
    /// Getting off lands on top of it.
    pub(in crate::game) fn dismount_happy_ghast(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
    ) {
        // removePassenger: held still for half a second, and with no one
        // aboard the ghast forgets its home.
        if let Some(m) = self.mob_object_mut(lp, id) {
            m.extra.counter = 10;
            m.ai.clear_home();
        }
        let Some((_, m, base)) = self.mob_and_base(lp, id) else {
            return;
        };
        let top = crate::game::mounts::on_top(m, base);
        let up: MobEvent = happy_ghast::goggles(false, m, base);
        if let Some(p) = lp.common.pl.player.as_mut() {
            p.position = top;
            p.velocity = Vec3::ZERO;
        }
        let _ = self.handle_mob_events(lp, vec![up]);
    }
    /// `DriedGhastBlock.spawnGhastling`: a ghastling facing the way the block did.
    pub(in crate::game) fn spawn_ghastling(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        pos: [i32; 3],
        state: BlockStateId,
    ) {
        let at = [
            f64::from(pos[0]) + 0.5,
            f64::from(pos[1]),
            f64::from(pos[2]) + 0.5,
        ];
        let facing = self
            .common
            .pack
            .assets
            .registry
            .state(state)
            .and_then(|s| s.properties.get("facing").cloned());
        let yaw = match facing.as_deref() {
            Some("north") => 180.0,
            Some("east") => 270.0,
            Some("west") => 90.0,
            _ => 0.0,
        };
        if let Some(id) = self.spawn_mob_raw(lp, "minecraft:happy_ghast", at, false)
            && let Some(key) = self.mob_key_by_id(lp, id)
            && let Some(mut base) = lp.common.lv.store.base(key).copied()
            && let Some(m) = lp.common.lv.bodies.mobs.get_mut(key)
        {
            // The baby age lands before the first tick, so the ghastling setup runs now.
            sunrise_sim::mobs::finalize::set_age(m, &mut base, -24000, None);
            m.yaw = yaw;
            m.body_yaw = yaw;
            m.head_yaw = yaw;
            base.yaw = yaw;
            let at = base.position();
            self.commit_base(lp, key, &base);
            // DriedGhastBlock.spawnGhastling: level.playSound(null, ghastling, GHASTLING_SPAWN, BLOCKS, 1, 1).
            let sound = LevelSound::new(
                "minecraft:entity.ghastling.spawn",
                [at.x, at.y, at.z],
                1.0,
                1.0,
            )
            .in_source(SoundSource::Blocks);
            self.play_bound_sound(sound, id, None);
        }
    }
}

use sunrise_gameplay_common::game::creatures::ModGameExt1 as _;
