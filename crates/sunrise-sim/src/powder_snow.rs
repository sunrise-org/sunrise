//! `PowderSnowBlock.entityInside`, shared by living and other entities.
use sunrise_core::{
    geometry::{Aabb, Vec3, sweep_intersected_blocks},
    position::BlockPos,
    random::RandomSource,
};

/// Living entities must have their feet in snow; other entities only need
/// their swept box to touch it. Preserve callback order and visit each cell once.
pub fn contacts(
    from: Vec3,
    to: Vec3,
    bounds: Aabb,
    living: bool,
    mut is_snow: impl FnMut(BlockPos) -> bool,
) -> Vec<BlockPos> {
    if living && !is_snow(BlockPos::containing(to)) {
        return Vec::new();
    }
    let epsilon = f64::from(1.0e-5_f32);
    let bounds = bounds.deflate(Vec3::new(epsilon, epsilon, epsilon));
    let mut contacts = Vec::new();
    let _ = sweep_intersected_blocks(from, to, bounds, 1_000_000, |p, step| {
        if step >= 16 {
            return false;
        }
        if is_snow(p) {
            contacts.push(p);
        }
        true
    });
    contacts
}

/// The server's movement gate and Boolean/float draws, in Java order.
pub fn particle_velocity(known_movement: Vec3, random: &mut impl RandomSource) -> Option<[f64; 3]> {
    if (known_movement.x == 0.0 && known_movement.z == 0.0) || !random.next_boolean() {
        return None;
    }
    let x = (random.next_float() * 2.0 - 1.0) * 0.083_333_336_f32;
    let z = (random.next_float() * 2.0 - 1.0) * 0.083_333_336_f32;
    Some([f64::from(x), f64::from(0.05_f32), f64::from(z)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swept_contacts_cover_nonliving_entities_and_gate_living_feet() {
        let from = Vec3::new(0.5, 0.0, 0.5);
        let to = Vec3::new(3.5, 0.0, 0.5);
        let bounds = Aabb::new(Vec3::new(3.25, 0.0, 0.25), Vec3::new(3.75, 0.5, 0.75));
        let snow = BlockPos::new(1, 0, 0);
        assert_eq!(contacts(from, to, bounds, false, |p| p == snow), vec![snow]);
        assert!(contacts(from, to, bounds, true, |p| p == snow).is_empty());
        let feet = BlockPos::new(3, 0, 0);
        assert_eq!(contacts(to, to, bounds, true, |p| p == feet), vec![feet]);
    }

    #[test]
    fn single_dedup_matches_oracle_for_wide_boxes_and_allocates_nothing_without_snow() {
        let oracle = |from: Vec3,
                      to: Vec3,
                      bounds: Aabb,
                      living: bool,
                      is_snow: fn(BlockPos) -> bool| {
            if living && !is_snow(BlockPos::containing(to)) {
                return Vec::new();
            }
            let epsilon = f64::from(1.0e-5_f32);
            let bounds = bounds.deflate(Vec3::new(epsilon, epsilon, epsilon));
            let mut seen = std::collections::HashSet::new();
            let mut out = Vec::new();
            let _ = sweep_intersected_blocks(from, to, bounds, 1_000_000, |p, step| {
                if step >= 16 {
                    return false;
                }
                if seen.insert(p) && is_snow(p) {
                    out.push(p);
                }
                true
            });
            out
        };
        let all_snow: fn(BlockPos) -> bool = |_| true;
        let checker_snow: fn(BlockPos) -> bool = |p| (p.x + p.z) & 1 == 0;
        let wide_from = Vec3::new(0.25, 0.0, 0.25);
        let wide_to = Vec3::new(2.75, 0.0, 1.75);
        let wide_bounds = Aabb::new(Vec3::new(0.0, 0.0, 0.0), Vec3::new(20.0, 1.0, 2.0));
        for living in [false, true] {
            for pred in [all_snow, checker_snow] {
                let got = contacts(wide_from, wide_to, wide_bounds, living, pred);
                let expected = oracle(wide_from, wide_to, wide_bounds, living, pred);
                assert_eq!(got, expected, "living={living}");
                let unique: std::collections::HashSet<_> = got.iter().copied().collect();
                assert_eq!(got.len(), unique.len(), "no duplicate contacts");
            }
        }
        // Short non-snow sweep (<= 16 unique cells) allocates nothing.
        let from = Vec3::new(0.5, 0.0, 0.5);
        let to = Vec3::new(1.5, 0.0, 0.5);
        let bounds = Aabb::new(Vec3::new(1.25, 0.0, 0.25), Vec3::new(1.75, 0.5, 0.75));
        let (found, counts) = sunrise_threads::allocation_probe::measure(|| {
            contacts(from, to, bounds, false, |_| false)
        });
        assert!(found.is_empty());
        assert_eq!(counts.calls, 0, "unexpected allocations: {counts:?}");
    }
}
