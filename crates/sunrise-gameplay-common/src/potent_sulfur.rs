//! Potent sulfur's pass grid, geyser states, level-seed random and areas, which need no Game.
use sunrise_core::{
    geometry::{Aabb, Vec3},
    position::BlockPos,
    random::{PositionalRandom, RandomSource, XoroshiroRandom},
};
use sunrise_level::block_entities::Pos;
use sunrise_sim::{
    join_seq::{JoinList, ListStamp},
    mobs::{Mob, seen_grid::SeenGrid},
};

/// The mobs' boxes for one block entity pass, built when a geyser's gas first
/// looks for mobs and kept until the mob list's next write (a spawner's mob, a
/// launch), so every geyser of the pass reads its neighbours, not every mob.
#[derive(Default)]
pub struct PassMobs {
    stamp: Option<ListStamp>,
    grid: SeenGrid,
}
impl PassMobs {
    /// The list was written without moving, adding or removing a mob.
    pub fn wrote(&mut self, mobs: &JoinList<Mob>) {
        if self.stamp.is_some() {
            self.stamp = Some(mobs.stamp());
        }
    }

    /// Forget the grid: mobs may have moved, been added or removed unseen.
    pub fn clear(&mut self) {
        self.stamp = None;
    }

    /// The grid of the mobs' boxes, rebuilt when the list was written since it was built.
    pub fn grid_for(&mut self, mobs: &JoinList<Mob>) -> &SeenGrid {
        let stamp = mobs.stamp();
        if self.stamp != Some(stamp) {
            self.grid.rebuild(mobs.iter().map(Mob::bounds));
            self.stamp = Some(stamp);
        }
        &self.grid
    }
}

/// `PotentSulfurBlockEntity.GEYSER_SALT`.
pub const GEYSER_SALT: i64 = -904_011_478;
/// `PotentSulfurBlockEntity.EFFECT_APPLICATION_FREQUENCY_TICKS`.
pub const EFFECT_APPLICATION_FREQUENCY_TICKS: i64 = 10;
/// `PotentSulfurBlockEntity.EFFECT_DURATION_IN_TICKS`.
pub const EFFECT_DURATION_IN_TICKS: i32 = 80;
/// `PotentSulfurBlockEntity.PARTICLE_FREQUENCY_TICKS`.
pub const PARTICLE_FREQUENCY_TICKS: i64 = 20;
/// `PotentSulfurBlockEntity.SOUND_FREQUENCY_TICKS`.
pub const SOUND_FREQUENCY_TICKS: i64 = 40;
/// `PotentSulfurState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Geyser {
    Dry,
    Wet,
    Dormant,
    Erupting,
    Continuous,
}

/// `PotentSulfurBlockEntity.geyserPositional`: the random of the sulfur block
/// at `pos`, forked from the level seed and the geyser salt.
pub fn geyser_positional(seed: i64, pos: Pos) -> XoroshiroRandom {
    let mut base = XoroshiroRandom::new(seed ^ GEYSER_SALT);
    base.fork_positional()
        .at(BlockPos::new(pos.0, pos.1, pos.2))
}

/// `PotentSulfurBlockEntity.getNearbyLivingEntities`: the box of the source
/// block grown 2.5 blocks sideways.
pub fn nearby_living_area(source: [i32; 3]) -> Aabb {
    let [x, y, z] = source.map(f64::from);
    Aabb::new(
        Vec3::new(x - 2.5, y, z - 2.5),
        Vec3::new(x + 1.0 + 2.5, y + 1.0, z + 1.0 + 2.5),
    )
}

/// The box `PotentSulfurBlockEntity.LAUNCH_ENTITY_TICKER` pushes entities in:
/// the block above the sulfur, `expandTowards` the unobstructed height.
pub fn launch_area(pos: Pos, height: i32) -> Aabb {
    let (x, y, z) = (f64::from(pos.0), f64::from(pos.1 + 1), f64::from(pos.2));
    let up = f64::from(height - 1);
    let (min_y, max_y) = if up < 0.0 {
        (y + up, y + 1.0)
    } else {
        (y, y + 1.0 + up)
    };
    Aabb::new(Vec3::new(x, min_y, z), Vec3::new(x + 1.0, max_y, z + 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mob_at(id: u32, x: f64, y: f64, z: f64) -> Mob {
        Mob::new(
            id,
            sunrise_sim::mobs::sensor_scan_tests::kind(),
            Vec3::new(x, y, z),
            0.0,
        )
    }

    #[test]
    fn pass_mobs_rebuild_matches_fresh_grid_and_reuses_storage() {
        let mut mobs: JoinList<Mob> = JoinList::default();
        for i in 0..48u32 {
            let x = f64::from(i % 8) * 3.0;
            let z = f64::from(i / 8) * 3.0;
            mobs.push(mob_at(i + 1, x, 64.0, z));
        }
        let mut pass = PassMobs::default();
        let (mut got, mut expected) = (Vec::new(), Vec::new());
        let areas = [
            nearby_living_area([4, 64, 4]),
            nearby_living_area([14, 64, 10]),
            launch_area((8, 63, 8), 5),
        ];

        for step in 0..6 {
            if step == 1 {
                mobs[5].core.position = Vec3::new(14.5, 64.0, 10.5);
            } else if step == 2 {
                pass.clear();
            } else if step == 3 {
                mobs.push(mob_at(100, 4.2, 64.0, 4.2));
            } else if step == 4 {
                mobs.remove(2);
            } else if step == 5 {
                mobs[0].core.velocity.y += 0.2;
                pass.wrote(&mobs);
            }
            let grid = pass.grid_for(&mobs);
            let mut fresh = SeenGrid::default();
            fresh.rebuild(mobs.iter().map(Mob::bounds));
            grid.assert_same_projection(&fresh);
            for area in areas {
                assert_eq!(
                    grid.candidates(area, &mut got),
                    fresh.candidates(area, &mut expected)
                );
                assert_eq!(got, expected, "step {step} area {area:?}");
            }
        }

        // Steady-state rebuild after clear on unchanged positions allocates nothing.
        pass.clear();
        let _ = pass.grid_for(&mobs);
        pass.clear();
        let (indexed, allocs) = sunrise_threads::allocation_count::measure(|| {
            pass.grid_for(&mobs).candidates(areas[0], &mut got)
        });
        assert!(indexed);
        assert_eq!(allocs, 0);
    }
}
