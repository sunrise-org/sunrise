//! Where the level's dropped items lie, in 8-block cells, for the passes that
//! test each mob's reach against every item (`Mob.aiStep`'s looting, the
//! foxes' and dolphins' item searches). A reach that meets no cell holding an
//! item meets no item, so its scan, which would find nothing, is skipped; a
//! reach near an item scans as before, in the same order, with the same tests,
//! jumping over the items of the cells it doesn't meet ([`ItemScan`]).
use sunrise_core::geometry::Aabb;
use sunrise_level::fast_hash::FxHashMap;
use sunrise_sim::{
    entities::ItemEntity,
    join_seq::{JoinList, ListStamp},
};

/// Cells of 8 blocks on each axis.
const SHIFT: i32 = 3;

#[derive(Default)]
pub struct ItemAreas {
    /// The items in each cell, by index, in the list's order.
    cells: FxHashMap<[i32; 3], Vec<u32>>,
    /// Recycled cell vectors from vacated cells.
    free_lists: Vec<Vec<u32>>,
    /// Scratch keys removed at the end of a rebuild.
    vacated: Vec<[i32; 3]>,
    /// The dropped-item list stamp `cells` were built from.
    built: Option<ListStamp>,
}

impl ItemAreas {
    /// Build the grid for villager item sensors only when many due sensors
    /// would otherwise repeatedly scan a large, spatially spread item list.
    /// Sampling a few 32-block columns avoids overhead for crowded piles.
    pub fn worthwhile(items: &[ItemEntity], queries: usize) -> bool {
        if items.len() < 2048 || queries < 32 {
            return false;
        }
        let stride = (items.len() / 32).max(1);
        let mut columns = std::collections::HashSet::new();
        for item in items.iter().step_by(stride) {
            let p = item.core.position;
            if p.is_finite() {
                columns.insert((cell(p.x) >> 2, cell(p.z) >> 2));
                if columns.len() >= 9 {
                    return true;
                }
            }
        }
        false
    }

    /// Whether the cached cells already match `stamp`.
    pub fn is_valid_for(&self, stamp: ListStamp) -> bool {
        self.built == Some(stamp)
    }

    /// Whether an item of `items` may meet `area`: false only when none can.
    pub fn may_meet(&mut self, items: &JoinList<ItemEntity>, area: Aabb) -> bool {
        self.build(items);
        if self.cells.is_empty() {
            return false;
        }
        let Some((from, to)) = cell_span(area) else {
            return true;
        };
        if span(from, to) > self.cells.len() as i64 {
            return self
                .cells
                .keys()
                .any(|c| (0..3).all(|a| (from[a]..=to[a]).contains(&c[a])));
        }
        (from[2]..=to[2]).any(|z| {
            (from[1]..=to[1])
                .any(|y| (from[0]..=to[0]).any(|x| self.cells.contains_key(&[x, y, z])))
        })
    }

    /// A scan of `items` for `area` using a fresh candidate buffer.
    pub fn scan(&mut self, items: &JoinList<ItemEntity>, area: Aabb) -> ItemScan {
        self.scan_with(items, area, Vec::new())
    }

    /// A scan of `items` for `area`, reusing `buf` and jumping over non-meeting cells.
    pub fn scan_with(
        &mut self,
        items: &JoinList<ItemEntity>,
        area: Aabb,
        mut buf: Vec<usize>,
    ) -> ItemScan {
        buf.clear();
        let stamp = items.stamp();
        let len = items.len();
        if !self.may_meet(items, area) {
            return ItemScan {
                buf,
                indexed: true,
                passed: 0,
                len,
                stamp,
            };
        }
        let Some((from, to)) = cell_span(area) else {
            return ItemScan {
                buf,
                indexed: false,
                passed: 0,
                len,
                stamp,
            };
        };
        if span(from, to) > self.cells.len() as i64 {
            return ItemScan {
                buf,
                indexed: false,
                passed: 0,
                len,
                stamp,
            };
        }
        for z in from[2]..=to[2] {
            for y in from[1]..=to[1] {
                for x in from[0]..=to[0] {
                    if let Some(list) = self.cells.get(&[x, y, z]) {
                        buf.extend(list.iter().map(|&i| i as usize));
                    }
                }
            }
        }
        buf.sort_unstable();
        ItemScan {
            buf,
            indexed: true,
            passed: 0,
            len,
            stamp,
        }
    }

    fn build(&mut self, items: &JoinList<ItemEntity>) {
        let stamp = items.stamp();
        if self.built == Some(stamp) {
            return;
        }
        for list in self.cells.values_mut() {
            list.clear();
        }
        for (i, e) in items.iter().enumerate() {
            let p = e.core.position;
            let at = [cell(p.x), cell(p.y), cell(p.z)];
            let free = &mut self.free_lists;
            self.cells
                .entry(at)
                .or_insert_with(|| free.pop().unwrap_or_default())
                .push(i as u32);
        }
        self.vacated.clear();
        for (&key, list) in &self.cells {
            if list.is_empty() {
                self.vacated.push(key);
            }
        }
        for key in self.vacated.drain(..) {
            if let Some(list) = self.cells.remove(&key) {
                self.free_lists.push(list);
            }
        }
        self.built = Some(stamp);
    }
}

/// One reach's walk over `items`, degrading to a live suffix walk on any list write.
pub struct ItemScan {
    /// Candidate item indices when `indexed` is true; capacity is always retained for reuse.
    buf: Vec<usize>,
    /// Whether `buf` still covers every item that can meet the reach.
    indexed: bool,
    /// The first entry of `buf` not yet passed.
    passed: usize,
    /// The list length when this scan was created.
    len: usize,
    /// The list stamp when this scan was created.
    stamp: ListStamp,
}

impl ItemScan {
    /// Whether no item can meet the reach.
    pub fn is_empty(&self) -> bool {
        self.indexed && self.buf.is_empty()
    }
    /// Switch the remainder of this scan to a live linear suffix walk while retaining `buf`.
    pub fn degrade_to_live_walk(&mut self) {
        self.indexed = false;
    }
    /// The first index from `j` the walk must test (`len` or more: done).
    pub fn next_from(&mut self, j: usize, len: usize, stamp: ListStamp) -> usize {
        if len != self.len || stamp != self.stamp {
            self.indexed = false;
        }
        if !self.indexed {
            return j;
        }
        while self.buf.get(self.passed).is_some_and(|&i| i < j) {
            self.passed += 1;
        }
        self.buf.get(self.passed).copied().unwrap_or(len).max(j)
    }
    /// Return the reusable candidate buffer to the caller.
    pub fn into_buf(self) -> Vec<usize> {
        self.buf
    }
}

/// The cells an item meeting `area` may lie in: an item's box spans its width
/// sideways and upwards from its position, and a margin of a whole width
/// keeps rounding on the safe side. `None` for an area that isn't finite.
fn cell_span(area: Aabb) -> Option<([i32; 3], [i32; 3])> {
    let (lo, hi) = (area.min_position(), area.max_position());
    if !lo.is_finite() || !hi.is_finite() {
        return None;
    }
    let m = ItemEntity::WIDTH;
    let from = [cell(lo.x - m), cell(lo.y - 2.0 * m), cell(lo.z - m)];
    let to = [cell(hi.x + m), cell(hi.y + m), cell(hi.z + m)];
    Some((from, to))
}

fn span(from: [i32; 3], to: [i32; 3]) -> i64 {
    (0..3)
        .map(|a| i64::from(to[a]) - i64::from(from[a]) + 1)
        .product()
}

fn cell(v: f64) -> i32 {
    (v.floor() as i32) >> SHIFT
}

#[cfg(test)]
mod tests {
    use super::*;
    use sunrise_core::geometry::Vec3;

    fn item_at(x: f64, y: f64, z: f64) -> ItemEntity {
        let p = Vec3::new(x, y, z);
        ItemEntity {
            size_answer: None,
            attachment_lifetime: Default::default(),
            fall_distance: 0.0,
            random: sunrise_core::random::LegacyRandom::new(0),
            rotation: [0.0, 0.0],
            core: sunrise_sim::entity_core::EntityCore::new(
                mod_api::__private::entity_types::ITEM,
                1,
                p,
                Vec3::ZERO,
            ),
            health: 5,
            fire_ticks: 0,
            stack: sunrise_items::items::ItemStack::new("minecraft:egg", 1),
            thrower: None,
            target: None,
            previous: p,
            ground: sunrise_world::ground_support::GroundState {
                on_ground: true,
                ..Default::default()
            },
            age: 0,
            synced_fire: false,
            stack_revision: 0,
            lifespan: ItemEntity::LIFETIME,
            pickup_delay: 0,
            bob_offset: 0.0,
            ticks: 0,
            needs_sync: false,
            stuck: Vec3::ZERO,
            was_touching_water: false,
            no_gravity: false,
            vertical_collision: false,
        }
    }

    /// Whether some item's own box meets `area`, as the scans test it.
    fn scan_meets(items: &[ItemEntity], area: Aabb) -> bool {
        items.iter().any(|e| area.intersects(e.bounds()))
    }

    #[test]
    fn a_reach_that_meets_an_item_is_never_skipped() {
        let mut items = JoinList::default();
        for &x in &[-16.13, -8.0, -7.9, -0.125, 0.0, 7.87, 8.0, 15.99] {
            for &y in &[-64.0, -1.0, 0.0, 7.75, 64.3] {
                items.push(item_at(x, y, x * 0.5));
            }
        }
        let mut cells = ItemAreas::default();
        for &x in &[-17.0, -9.0, -8.3, -1.0, -0.4, 0.2, 7.0, 7.9, 8.2, 15.0] {
            for &y in &[-65.0, -2.0, -0.3, 6.9, 7.6, 63.0] {
                for &w in &[0.3, 1.3, 8.3] {
                    let area = Aabb::new(
                        Vec3::new(x - w, y, x * 0.5 - w),
                        Vec3::new(x + w, y + 1.95, x * 0.5 + w),
                    );
                    if scan_meets(&items, area) {
                        assert!(cells.may_meet(&items, area), "{area:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_reach_far_from_every_item_is_skipped() {
        let items: JoinList<_> = [item_at(100.5, 64.0, 100.5)].into_iter().collect();
        let empty = JoinList::default();
        let mut cells = ItemAreas::default();
        let near = Aabb::new(Vec3::new(98.0, 63.0, 98.0), Vec3::new(101.0, 65.0, 101.0));
        let far = Aabb::new(Vec3::new(0.0, 63.0, 0.0), Vec3::new(2.6, 65.0, 2.6));
        assert!(cells.may_meet(&items, near));
        assert!(!cells.may_meet(&items, far));
        assert!(!cells.may_meet(&empty, near));
    }

    /// The items a walk tests that meet `area`, by position: `take` removes the named item.
    fn walk(items: &mut JoinList<ItemEntity>, area: Aabb, take: Option<f64>) -> Vec<f64> {
        let mut cells = ItemAreas::default();
        let mut scan = cells.scan(items, area);
        let (mut met, mut j) = (Vec::new(), 0);
        loop {
            j = scan.next_from(j, items.len(), items.stamp());
            let Some(e) = items.get(j) else {
                break;
            };
            if !area.intersects(e.bounds()) {
                j += 1;
                continue;
            }
            met.push(e.core.position.x);
            if take == Some(e.core.position.x) {
                items.remove(j);
                scan.degrade_to_live_walk();
            } else {
                j += 1;
            }
        }
        met
    }

    #[test]
    fn a_walk_meets_what_a_full_scan_meets_in_the_same_order() {
        let mut items = JoinList::default();
        for i in 0..60 {
            let x = -40.0 + f64::from(i) * 1.37;
            items.push(item_at(
                x,
                64.0 + f64::from(i % 3) * 0.6,
                (x * 0.7).sin() * 9.0,
            ));
        }
        for k in 0..40 {
            let x = -42.0 + f64::from(k) * 2.11;
            let area = Aabb::new(Vec3::new(x, 63.5, -10.0), Vec3::new(x + 3.3, 65.5, 10.0));
            let full: Vec<f64> = items
                .iter()
                .filter(|e| area.intersects(e.bounds()))
                .map(|e| e.core.position.x)
                .collect();
            assert_eq!(walk(&mut items.clone(), area, None), full, "{area:?}");
        }
    }

    #[test]
    fn a_walk_keeps_up_with_the_items_it_removes() {
        let xs = [1.0, 30.0, 1.5, 31.0, 2.0, 2.5];
        let mut items: JoinList<ItemEntity> = xs.iter().map(|&x| item_at(x, 64.0, 1.0)).collect();
        let area = Aabb::new(Vec3::new(0.0, 63.0, 0.0), Vec3::new(3.0, 65.0, 2.0));
        assert_eq!(walk(&mut items, area, Some(1.5)), vec![1.0, 1.5, 2.0, 2.5]);
        assert_eq!(items.len(), 5);
    }

    #[test]
    fn a_walk_tests_an_item_that_joins_during_it() {
        let mut items: JoinList<_> = [item_at(1.0, 64.0, 1.0), item_at(40.0, 64.0, 1.0)]
            .into_iter()
            .collect();
        let area = Aabb::new(Vec3::new(0.0, 63.0, 0.0), Vec3::new(3.0, 65.0, 2.0));
        let mut cells = ItemAreas::default();
        let mut scan = cells.scan(&items, area);
        assert_eq!(scan.next_from(0, items.len(), items.stamp()), 0);
        // One joins at the end, inside the reach, after the walk began.
        items.push(item_at(2.0, 64.0, 1.0));
        assert_eq!(scan.next_from(1, items.len(), items.stamp()), 1);
        assert_eq!(scan.next_from(2, items.len(), items.stamp()), 2);
    }

    #[test]
    fn villager_sensing_candidates_match_full_scan_order() {
        let items: JoinList<_> = (0..2600)
            .map(|i| {
                let x = f64::from(i % 52) * 31.0 - 800.0;
                let z = f64::from(i / 52) * 31.0 - 750.0;
                item_at(x, 64.0 + f64::from(i % 3) * 0.25, z)
            })
            .collect();
        assert!(ItemAreas::worthwhile(&items, 32));
        assert!(!ItemAreas::worthwhile(&items, 31));

        let clustered: JoinList<_> = (0..2048).map(|_| item_at(1.0, 64.0, 1.0)).collect();
        assert!(!ItemAreas::worthwhile(&clustered, 32));

        let mut cells = ItemAreas::default();
        let mut buf = Vec::new();
        for (x, z) in [
            (-800.0, -750.0),
            (-80.0, 40.0),
            (0.0, 0.0),
            (220.0, -130.0),
            (790.0, 770.0),
        ] {
            let area = Aabb::new(
                Vec3::new(x - 32.4, 48.0, z - 32.4),
                Vec3::new(x + 32.4, 80.0, z + 32.4),
            );
            let expected: Vec<usize> = items
                .iter()
                .enumerate()
                .filter_map(|(i, e)| area.intersects(e.bounds()).then_some(i))
                .collect();
            let mut scan = cells.scan_with(&items, area, std::mem::take(&mut buf));
            let mut actual = Vec::new();
            let mut j = 0;
            loop {
                j = scan.next_from(j, items.len(), items.stamp());
                let Some(e) = items.get(j) else {
                    break;
                };
                if area.intersects(e.bounds()) {
                    actual.push(j);
                }
                j += 1;
            }
            buf = scan.into_buf();
            assert_eq!(actual, expected, "sensor at {x}, {z}");
        }
    }

    #[test]
    fn an_item_spawned_or_moved_after_the_cells_were_built_is_seen() {
        let mut items: JoinList<_> = [item_at(100.5, 64.0, 100.5)].into_iter().collect();
        let mut cells = ItemAreas::default();
        let area = Aabb::new(Vec3::new(0.0, 63.0, 0.0), Vec3::new(2.6, 65.0, 2.6));
        assert!(!cells.may_meet(&items, area));
        // Same-length replacement updates ListStamp.
        items[0] = item_at(1.0, 64.0, 1.0);
        assert!(cells.may_meet(&items, area));
        // In-place move back out and in also updates ListStamp.
        items[0].core.position = Vec3::new(90.0, 64.0, 90.0);
        assert!(!cells.may_meet(&items, area));
        items[0].core.position = Vec3::new(1.5, 64.0, 1.5);
        assert!(cells.may_meet(&items, area));
    }

    #[test]
    fn random_add_move_remove_sequences_match_live_walk() {
        let mut seed = 0x517c_c1b7_2722_0a95u64;
        let next_u64 = |state: &mut u64| {
            *state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            *state
        };
        let next_f = |state: &mut u64, lo: f64, hi: f64| {
            let unit = (next_u64(state) >> 11) as f64 / (1u64 << 53) as f64;
            lo + unit * (hi - lo)
        };
        let mut items = JoinList::default();
        for _ in 0..80 {
            items.push(item_at(
                next_f(&mut seed, -40.0, 40.0),
                next_f(&mut seed, 60.0, 70.0),
                next_f(&mut seed, -40.0, 40.0),
            ));
        }
        let mut cells = ItemAreas::default();
        let mut buf = Vec::new();
        for step in 0..200 {
            match step % 4 {
                0 => items.push(item_at(
                    next_f(&mut seed, -40.0, 40.0),
                    next_f(&mut seed, 60.0, 70.0),
                    next_f(&mut seed, -40.0, 40.0),
                )),
                1 if !items.is_empty() => {
                    let idx = (next_u64(&mut seed) as usize) % items.len();
                    items[idx].core.position = Vec3::new(
                        next_f(&mut seed, -40.0, 40.0),
                        next_f(&mut seed, 60.0, 70.0),
                        next_f(&mut seed, -40.0, 40.0),
                    );
                }
                2 if items.len() > 20 => {
                    let idx = (next_u64(&mut seed) as usize) % items.len();
                    items.remove(idx);
                }
                _ => {}
            }
            let x = next_f(&mut seed, -42.0, 42.0);
            let y = next_f(&mut seed, 59.0, 70.0);
            let z = next_f(&mut seed, -42.0, 42.0);
            let area = Aabb::new(Vec3::new(x, y, z), Vec3::new(x + 4.5, y + 3.0, z + 4.5));
            let expected: Vec<usize> = items
                .iter()
                .enumerate()
                .filter_map(|(i, e)| area.intersects(e.bounds()).then_some(i))
                .collect();
            let mut scan = cells.scan_with(&items, area, std::mem::take(&mut buf));
            let mut actual = Vec::new();
            let mut j = 0;
            loop {
                j = scan.next_from(j, items.len(), items.stamp());
                let Some(e) = items.get(j) else {
                    break;
                };
                if area.intersects(e.bounds()) {
                    actual.push(j);
                }
                j += 1;
            }
            buf = scan.into_buf();
            assert_eq!(actual, expected, "step {step}");
        }
    }

    #[test]
    fn warmed_scans_and_unequal_cell_rebuilds_do_not_allocate() {
        let mut items = JoinList::default();
        for _ in 0..200 {
            items.push(item_at(2.0, 66.0, 2.0));
        }
        items.push(item_at(20.0, 66.0, 20.0));
        let pile_area = Aabb::new(Vec3::new(1.0, 65.0, 1.0), Vec3::new(3.0, 67.0, 3.0));
        let mut cells = ItemAreas::default();
        let mut buf = Vec::new();
        // Warm up occupied-cell capacities, free_lists, vacated, and scan_buf.
        let scan = cells.scan_with(&items, pile_area, std::mem::take(&mut buf));
        buf = scan.into_buf();
        items[200].core.position = Vec3::new(40.0, 64.0, 40.0);
        let scan = cells.scan_with(&items, pile_area, std::mem::take(&mut buf));
        buf = scan.into_buf();
        items[200].core.position = Vec3::new(20.0, 64.0, 20.0);
        let scan = cells.scan_with(&items, pile_area, std::mem::take(&mut buf));
        buf = scan.into_buf();

        let (hit, cache_hit_allocs) = sunrise_threads::allocation_count::measure(|| {
            let met = cells.may_meet(&items, pile_area);
            let mut scan = cells.scan_with(&items, pile_area, std::mem::take(&mut buf));
            let first = scan.next_from(0, items.len(), items.stamp());
            buf = scan.into_buf();
            (met, first)
        });
        assert_eq!(hit, (true, 0));
        assert_eq!(cache_hit_allocs, 0);

        items[200].core.position = Vec3::new(40.0, 64.0, 40.0);
        let (rebuilt_len, rebuild_allocs) = sunrise_threads::allocation_count::measure(|| {
            let mut scan = cells.scan_with(&items, pile_area, std::mem::take(&mut buf));
            let mut count = 0;
            let mut j = 0;
            loop {
                j = scan.next_from(j, items.len(), items.stamp());
                if j >= items.len() {
                    break;
                }
                count += 1;
                j += 1;
            }
            buf = scan.into_buf();
            count
        });
        assert_eq!(rebuilt_len, 200);
        assert_eq!(rebuild_allocs, 0);
    }
}
