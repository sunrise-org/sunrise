use super::*;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static ROCKET_IMPACT_PREPARES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl crate::game::ServerGame<'_> {
    /// Let listeners inspect and remove the live rocket, preserving its identity
    /// across the detached tick. Refuse a stale hit after writes.
    pub(in crate::game::server_side) fn rocket_impact(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        index: usize,
        r: Rocket,
        hit: ProjectileHit,
    ) -> Option<(Rocket, bool)> {
        if matches!(hit, ProjectileHit::None) || !self.native_hears_impacts() {
            return Some((r, false));
        }
        #[cfg(any(test, feature = "test-support"))]
        ROCKET_IMPACT_PREPARES.with(|count| count.set(count.get() + 1));
        let (id, join, position, velocity) =
            (r.core.id, r.core.join, r.core.position, r.core.velocity);
        let owner = self.rocket_owner(&r);
        let target = self.native_impact_target(lp, hit);
        // The resident owner keeps its slot during the tick: publish the advanced
        // state for the listeners, then read it back as the next tick clone.
        if !self.store_rocket_back(lp, index, r) {
            return None;
        }
        let canceled =
            self.native_separate_projectile_impact(lp, id, "minecraft:firework_rocket", owner, hit);
        let at = lp.common.lv.entities.rockets.locate(join)?;
        if lp
            .common
            .lv
            .persist
            .removals
            .contains(&super::super::commands::Target::Rocket(id))
        {
            drop(lp.common.lv.entities.rockets.extract(join)?);
            lp.common.lv.entities.rockets.retire_extracted(id, join);
            crate::game::record_departure!(
                lp.common.lv.dim(),
                id,
                "minecraft:firework_rocket",
                Some("discarded")
            );
            return None;
        }
        let r = lp.common.lv.entities.rockets[at].clone();
        let changed = r.core.position != position
            || r.core.velocity != velocity
            || target != self.native_impact_target(lp, hit);
        Some((r, canceled || changed))
    }
}
