//! P2 mutation, store, barrier and tag-reload proofs; P7 synced transactional scope proofs.
#[cfg(test)]
mod tests {
    use std::mem::{align_of, offset_of, size_of};
    use std::num::NonZeroU32;

    use mod_api::__private::entity_types as vt;
    use mod_api::EntityId;
    use sunrise_core::LevelKey;
    use sunrise_core::geometry::{Aabb, Vec3};
    use sunrise_core::java_hash_map::JavaKey;
    use sunrise_core::nbt::{JavaString, Tag};
    use sunrise_world::entity_move::MoverType;

    use crate::lan::PlayerKey;
    use crate::lan::player_record::{BodyGuard, PlayerBody};
    use crate::store::barrier::BarrierActive;
    use crate::store::base::{
        BASE_SLOT_AIR_SUPPLY, BASE_SLOT_CUSTOM_NAME, BASE_SLOT_POSE, BASE_SLOT_TICKS_FROZEN,
        DEFAULT_MAX_AIR, EntityBase, EntityPose, RemovalReason, SyncedBase,
    };
    use crate::store::cold::ColdBase;
    use crate::store::entity_store::{EntityStore, Notice};
    use crate::store::journal::{CommitOutcome, DerivedUndo, HeapValue, Inverse, SlotSnapshot};
    use crate::store::key::EntityKey;
    use crate::store::move_gate::{MoveGate, MoveOutcome};
    use crate::store::occupant::ServerOccupant;
    use crate::store::section_index::{SectionSeat, section_for_position};
    use crate::store::synced::receive::{SyncedPackSource, WireSyncedEntry, pack_dirty};
    use crate::store::synced::types::{SlotPose, SyncedHeader};
    use crate::store::tags::TagSet;

    type Occ = ServerOccupant;
    type Store = EntityStore<Occ>;
    type Offsets = Vec<(Occ, Option<SectionSeat>, Option<u32>)>;

    fn eid(raw: u32) -> EntityId {
        EntityId::new(raw).expect("nonzero entity id")
    }

    fn occ(key: EntityKey) -> Occ {
        ServerOccupant::Entity(key)
    }

    fn js(text: &str) -> JavaString {
        JavaString::from(text)
    }

    fn body(id: u32, uuid: i32, pos: Vec3) -> EntityBase {
        EntityBase::new(
            eid(id),
            vt::PUFFERFISH,
            [0, 0, 0, uuid],
            pos,
            DEFAULT_MAX_AIR,
        )
    }

    fn bounds_at(pos: Vec3) -> Aabb {
        Aabb::new(pos, pos.add_vector(Vec3::new(0.7, 0.7, 0.7)))
    }

    fn spawn_at(store: &mut Store, id: u32, pos: Vec3, ticking: bool) -> EntityKey {
        store
            .edit()
            .spawn(
                body(id, id as i32, pos),
                ColdBase::new(),
                bounds_at(pos),
                ticking,
            )
            .expect("spawn")
    }

    fn new_store() -> Store {
        Store::new(LevelKey::OVERWORLD)
    }

    fn order(store: &Store, section: u64) -> Vec<Occ> {
        store.sections().iter_section(section).collect()
    }

    fn walk_all(store: &mut Store) -> Vec<Occ> {
        let mut walk = store.begin_tick_walk();
        let mut seen = Vec::new();
        while let Some(o) = store.next_tick_occupant(&mut walk) {
            seen.push(o);
        }
        store.end_tick_walk(walk);
        seen
    }

    fn offsets(store: &Store, keys: &[EntityKey]) -> Offsets {
        keys.iter()
            .map(|&k| {
                (
                    occ(k),
                    store.section_of(occ(k)),
                    store.tick_list().index_of(occ(k)),
                )
            })
            .collect()
    }

    fn synced_of(store: &Store, key: EntityKey) -> SyncedBase {
        *store.base(key).expect("live base").synced()
    }

    fn int_slot(base: &mut SyncedBase, slot: u8) -> &mut i32 {
        match slot {
            BASE_SLOT_AIR_SUPPLY => &mut base.air,
            BASE_SLOT_TICKS_FROZEN => &mut base.ticks_frozen,
            other => panic!("not an int slot: {other}"),
        }
    }

    fn write_int(store: &mut Store, key: EntityKey, slot: u8, value: i32) -> bool {
        let mut edit = store.edit();
        let mut was = *edit.synced_base(key).expect("live base");
        let old = *int_slot(&mut was, slot);
        if old == value {
            return false;
        }
        let was_dirty = was.is_slot_dirty(slot);
        edit.record_synced_inverse(occ(key), slot, SlotSnapshot::from_i32(old), was_dirty);
        let synced = edit.synced_base_mut(key).expect("live base");
        *int_slot(synced, slot) = value;
        synced.mark_dirty(slot);
        true
    }

    fn write_pose(store: &mut Store, key: EntityKey, pose: EntityPose) {
        let mut edit = store.edit();
        let was = *edit.synced_base(key).expect("live base");
        if was.pose == pose {
            return;
        }
        edit.record_synced_inverse(
            occ(key),
            BASE_SLOT_POSE,
            SlotSnapshot::from_i32(was.pose.id()),
            was.is_slot_dirty(BASE_SLOT_POSE),
        );
        let synced = edit.synced_base_mut(key).expect("live base");
        synced.pose = pose;
        synced.mark_dirty(BASE_SLOT_POSE);
    }

    fn write_custom_name(store: &mut Store, key: EntityKey, name: Option<&str>) {
        let mut edit = store.edit();
        let (was_dirty, was) = {
            let (synced, cold) = edit
                .synced_base_and_cold_mut(key)
                .expect("live base and cold");
            (
                synced.is_slot_dirty(BASE_SLOT_CUSTOM_NAME),
                cold.custom_name().cloned(),
            )
        };
        let next = name.map(|n| Tag::String(js(n)));
        if was == next {
            return;
        }
        edit.record_synced_inverse(
            occ(key),
            BASE_SLOT_CUSTOM_NAME,
            SlotSnapshot::Heap(HeapValue::OptTag(was)),
            was_dirty,
        );
        let (synced, cold) = edit
            .synced_base_and_cold_mut(key)
            .expect("live base and cold");
        cold.set_custom_name_raw(next.map(Box::new));
        synced.mark_dirty(BASE_SLOT_CUSTOM_NAME);
    }

    fn snap_i32(snapshot: &SlotSnapshot) -> i32 {
        let bytes = snapshot.as_inline().expect("inline snapshot");
        i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
    }

    fn apply_external(store: &mut Store, externals: Vec<Inverse<Occ>>) {
        for inverse in externals {
            let Inverse::Synced {
                at: ServerOccupant::Entity(key),
                slot,
                was,
                was_dirty,
            } = inverse
            else {
                panic!("only entity-slot synced inverses are external here");
            };
            let mut edit = store.edit();
            match slot {
                BASE_SLOT_AIR_SUPPLY | BASE_SLOT_TICKS_FROZEN => {
                    *int_slot(edit.synced_base_mut(key).expect("live base"), slot) = snap_i32(&was);
                }
                BASE_SLOT_POSE => {
                    edit.synced_base_mut(key).expect("live base").pose =
                        EntityPose::from_id(snap_i32(&was));
                }
                BASE_SLOT_CUSTOM_NAME => {
                    let SlotSnapshot::Heap(HeapValue::OptTag(prev)) = was else {
                        panic!("custom name snapshot is an OptTag");
                    };
                    edit.cold_mut(key)
                        .expect("live cold")
                        .set_custom_name_raw(prev.map(Box::new));
                }
                other => panic!("unexpected synced slot {other}"),
            }
            edit.synced_base_mut(key)
                .expect("live base")
                .set_slot_dirty(slot, was_dirty);
        }
    }

    struct BaseSource<'a>(&'a SyncedBase);

    impl SyncedPackSource for BaseSource<'_> {
        fn entry(&self, index: u8) -> Option<WireSyncedEntry> {
            match index {
                BASE_SLOT_AIR_SUPPLY => Some(WireSyncedEntry::of(index, 1, &self.0.air)),
                BASE_SLOT_POSE => Some(WireSyncedEntry::of(index, 20, &SlotPose(self.0.pose.id()))),
                BASE_SLOT_TICKS_FROZEN => Some(WireSyncedEntry::of(index, 1, &self.0.ticks_frozen)),
                _ => None,
            }
        }

        fn is_default(&self, _index: u8) -> Option<bool> {
            None
        }
    }

    fn sent(base: &SyncedBase) -> Vec<WireSyncedEntry> {
        let mut out = Vec::new();
        pack_dirty(
            base.dirty,
            SyncedHeader::default(),
            &BaseSource(base),
            &mut out,
        );
        out
    }

    fn spread(tag: &JavaString) -> u32 {
        let h = tag.java_hash() as u32;
        h ^ (h >> 16)
    }

    fn seed_tags() -> (Vec<JavaString>, JavaString, JavaString) {
        let mut early_high = None;
        let mut late_low = None;
        for i in 0u32.. {
            let tag = js(&format!("seed{i}"));
            let s = spread(&tag);
            if early_high.is_none() && (s >> 4) & 1 == 1 && s & 15 <= 3 {
                early_high = Some(tag);
            } else if late_low.is_none() && (s >> 4) & 1 == 0 && s & 15 >= 8 {
                late_low = Some(tag);
            }
            if early_high.is_some() && late_low.is_some() {
                break;
            }
        }
        let high = early_high.expect("a tag in a low bucket of the grown table");
        let low = late_low.expect("a tag in a high bucket of the small table");
        let mut all = vec![high.clone(), low.clone()];
        all.extend((0..10).map(|i| js(&format!("fill{i}"))));
        (all, high, low)
    }

    fn position_of(set: &TagSet, tag: &JavaString) -> usize {
        set.iter().position(|t| t == tag).expect("tag is a member")
    }

    fn tags_of(store: &Store, key: EntityKey) -> TagSet {
        store.cold(key).expect("cold row").tags.clone()
    }

    fn tag_order(store: &Store, key: EntityKey) -> Vec<String> {
        store
            .cold(key)
            .expect("cold row")
            .tags
            .iter()
            .map(JavaString::to_string_lossy)
            .collect()
    }

    fn seeded_tag_store() -> (Store, EntityKey, TagSet, JavaString, JavaString) {
        let (seed, high, low) = seed_tags();
        let mut store = new_store();
        let key = spawn_at(&mut store, 1, Vec3::new(1.0, 64.0, 1.0), false);
        for tag in &seed {
            assert!(
                store
                    .edit()
                    .tags(occ(key))
                    .expect("live body")
                    .add(tag.clone())
            );
        }
        let pre = tags_of(&store, key);
        assert_eq!(pre.len(), 12);
        assert!(position_of(&pre, &high) < position_of(&pre, &low));
        let mut grown = pre.clone();
        assert!(grown.insert(js("extra")));
        assert!(position_of(&grown, &low) < position_of(&grown, &high));
        (store, key, pre, high, low)
    }

    fn assert_same_bucket_state(restored: &TagSet, pre: &TagSet) {
        assert_eq!(restored, pre);
        let mut a = restored.clone();
        let mut b = pre.clone();
        assert!(a.insert(js("probe")));
        assert!(b.insert(js("probe")));
        assert_eq!(a, b);
    }

    #[test]
    fn p2_layout_entity_base_is_128_and_synced_base_is_12() {
        assert_eq!(size_of::<EntityBase>(), 128);
        assert_eq!(align_of::<EntityBase>(), 8);
        assert_eq!(size_of::<SyncedBase>(), 12);
        assert_eq!(align_of::<SyncedBase>(), 4);
        assert_eq!(size_of::<EntityPose>(), 1);
        assert_eq!(size_of::<Option<RemovalReason>>(), 1);

        assert_eq!(offset_of!(EntityBase, id), 0);
        assert_eq!(offset_of!(EntityBase, kind), 4);
        assert_eq!(offset_of!(EntityBase, velocity), 40);
        assert_eq!(offset_of!(EntityBase, uuid), 64);
        assert_eq!(offset_of!(EntityBase, yaw), 80);
        assert_eq!(offset_of!(EntityBase, pitch), 84);
        assert_eq!(offset_of!(EntityBase, fall_distance), 88);
        assert_eq!(offset_of!(EntityBase, fire_ticks), 96);
        assert_eq!(offset_of!(EntityBase, portal_cooldown), 100);
        assert_eq!(offset_of!(EntityBase, tick_count), 104);
        assert_eq!(offset_of!(EntityBase, flags), 120);

        assert_eq!(offset_of!(SyncedBase, air), 0);
        assert_eq!(offset_of!(SyncedBase, ticks_frozen), 4);
        assert_eq!(offset_of!(SyncedBase, shared_flags), 8);
        assert_eq!(offset_of!(SyncedBase, pose), 9);
        assert_eq!(offset_of!(SyncedBase, bits), 10);
        assert_eq!(offset_of!(SyncedBase, dirty), 11);

        let probe = body(1, 1, Vec3::ZERO);
        let origin = &probe as *const EntityBase as usize;
        let synced = probe.synced() as *const SyncedBase as usize;
        assert_eq!(synced - origin, 108);
        assert_eq!(probe.synced().air, DEFAULT_MAX_AIR);
        assert!(!probe.synced().is_dirty());
    }

    #[test]
    fn p2_move_then_query_overlay_order() {
        let mut store = new_store();
        let home = Vec3::new(1.0, 64.0, 1.0);
        let far = Vec3::new(40.0, 64.0, 1.0);
        let s_home = section_for_position(home);
        let s_far = section_for_position(far);
        assert_ne!(s_home, s_far);
        let a = spawn_at(&mut store, 1, home, false);
        let b = spawn_at(&mut store, 2, Vec3::new(2.0, 64.0, 2.0), false);
        assert_eq!(order(&store, s_home), vec![occ(a), occ(b)]);

        let out = store.edit().set_position(occ(a), far);
        assert!(out.moved());
        assert!(out.section_changed());
        let record = out.record().expect("moved record");
        assert_eq!(record.from_section.expect("from seat").section, s_home);
        assert_eq!(record.to_section.expect("to seat").section, s_far);
        assert_eq!(record.to_pos, far);
        assert!(matches!(record.cause, MoverType::SelfMovement));
        assert_eq!(order(&store, s_home), vec![occ(b)]);
        assert_eq!(order(&store, s_far), vec![occ(a)]);
        assert_eq!(
            store.section_of(occ(a)),
            Some(SectionSeat {
                section: s_far,
                at: 0
            })
        );
        assert_eq!(store.sections().tombstone_count(), 1);

        let back = far.vector_to(home);
        let mut gate = MoveGate::arm(MoverType::SelfMovement, back);
        gate.resolve(back, None);
        let returned = store.edit().move_entity(occ(a), &gate);
        assert!(returned.moved());
        assert!(returned.section_changed());
        assert_eq!(store.base(a).expect("base").position(), home);
        assert_eq!(order(&store, s_home), vec![occ(b), occ(a)]);
        assert!(order(&store, s_far).is_empty());
        let seat_back = store.section_of(occ(a)).expect("seated");
        assert_eq!(
            seat_back,
            SectionSeat {
                section: s_home,
                at: 2
            }
        );
        assert_eq!(store.sections().tombstone_count(), 2);
        assert_eq!(store.sections().len(), 2);

        let nan = Vec3::new(f64::NAN, 64.0, 1.0);
        assert!(matches!(
            store.edit().set_position(occ(a), nan),
            MoveOutcome::Skipped
        ));
        let ghost = occ(EntityKey::from_parts(99, 1));
        assert!(matches!(
            store.edit().set_position(ghost, far),
            MoveOutcome::Missing
        ));

        store.begin_scope();
        assert!(store.edit().set_position(occ(a), far).section_changed());
        assert_eq!(order(&store, s_far), vec![occ(a)]);
        assert_eq!(order(&store, s_home), vec![occ(b)]);
        let external = store.abort_scope().expect("open scope");
        assert!(external.is_empty());
        assert_eq!(order(&store, s_home), vec![occ(b), occ(a)]);
        assert!(order(&store, s_far).is_empty());
        assert_eq!(store.section_of(occ(a)), Some(seat_back));
        assert_eq!(store.base(a).expect("base").position(), home);
        assert_eq!(store.sections().tombstone_count(), 2);
    }

    #[test]
    fn p2_tick_walk_is_a_frozen_snapshot_across_removal_and_reentry() {
        let mut store = new_store();
        let keys: Vec<EntityKey> = (1..=4u32)
            .map(|n| spawn_at(&mut store, n, Vec3::new(f64::from(n), 64.0, 1.0), true))
            .collect();
        let [a, b, c, d] = [occ(keys[0]), occ(keys[1]), occ(keys[2]), occ(keys[3])];
        assert_eq!(walk_all(&mut store), vec![a, b, c, d]);

        let mut walk = store.begin_tick_walk();
        assert_eq!(store.barrier().walks(), 1);
        assert_eq!(store.next_tick_occupant(&mut walk), Some(a));
        store.begin_scope();
        assert!(
            store
                .edit()
                .remove(keys[2], RemovalReason::Killed)
                .is_some()
        );
        assert!(!store.view().is_ticking(c));
        store.abort_scope().expect("open scope");
        assert!(store.view().is_ticking(c));
        let mut rest = Vec::new();
        while let Some(o) = store.next_tick_occupant(&mut walk) {
            rest.push(o);
        }
        store.end_tick_walk(walk);
        assert_eq!(rest, vec![b, c, d]);
        assert_eq!(store.barrier().walks(), 0);
        assert_eq!(store.base(keys[2]).expect("restored").removal(), None);
        assert_eq!(store.tick_list().index_of(c), Some(2));

        let mut walk = store.begin_tick_walk();
        assert_eq!(store.next_tick_occupant(&mut walk), Some(a));
        let removed = store
            .edit()
            .remove(keys[2], RemovalReason::Killed)
            .expect("victim removed in the hook");
        assert_eq!(removed.tick, Some(2));
        assert!(!store.view().is_ticking(c));
        let mut rest = Vec::new();
        while let Some(o) = store.next_tick_occupant(&mut walk) {
            rest.push(o);
        }
        store.end_tick_walk(walk);
        assert_eq!(rest, vec![b, c, d]);
        assert!(store.base(keys[2]).is_none());
        let report = store.compact().expect("walk ended");
        assert_eq!(report.tick_entries, 1);
        assert_eq!(report.base_slots, 1);
        assert_eq!(walk_all(&mut store), vec![a, b, d]);

        let mut walk = store.begin_tick_walk();
        assert_eq!(store.next_tick_occupant(&mut walk), Some(a));
        assert!(store.edit().set_ticking(b, false));
        assert!(store.edit().set_ticking(b, true));
        let mut rest = Vec::new();
        while let Some(o) = store.next_tick_occupant(&mut walk) {
            rest.push(o);
        }
        store.end_tick_walk(walk);
        assert_eq!(rest, vec![b, d]);
        assert_eq!(walk_all(&mut store), vec![a, d, b]);

        store.begin_scope();
        assert!(store.edit().set_ticking(b, false));
        assert!(store.edit().set_ticking(b, true));
        store.abort_scope().expect("open scope");
        assert_eq!(walk_all(&mut store), vec![a, d, b]);
        assert_eq!(store.tick_list().index_of(b), Some(3));
        assert_eq!(store.tick_list().len(), 3);
    }

    #[test]
    fn p2_store_barrier_blocks_compact_while_walk_or_journal_is_open() {
        let mut store = new_store();
        let keys: Vec<EntityKey> = (1..=3u32)
            .map(|n| spawn_at(&mut store, n, Vec3::new(f64::from(n), 64.0, 1.0), true))
            .collect();
        store
            .edit()
            .remove(keys[1], RemovalReason::Killed)
            .expect("removed");
        assert!(store.barrier().can_compact());

        let walk = store.begin_tick_walk();
        assert_eq!(
            store.compact().unwrap_err(),
            BarrierActive {
                walks: 1,
                journals: 0
            }
        );
        store.begin_scope();
        assert_eq!(
            store.compact().unwrap_err(),
            BarrierActive {
                walks: 1,
                journals: 1
            }
        );
        store.begin_scope();
        assert_eq!(store.barrier().journals(), 2);
        store.abort_scope().expect("inner scope");
        store.abort_scope().expect("outer scope");
        assert_eq!(
            store.compact().unwrap_err(),
            BarrierActive {
                walks: 1,
                journals: 0
            }
        );
        store.end_tick_walk(walk);
        assert!(store.compact().is_ok());

        store.begin_scope();
        assert_eq!(
            store.compact().unwrap_err(),
            BarrierActive {
                walks: 0,
                journals: 1
            }
        );
        assert!(matches!(
            store.commit_scope(),
            Some(CommitOutcome::Root { .. })
        ));
        assert!(store.compact().is_ok());
    }

    #[test]
    fn p2_abort_after_would_be_compaction_point_restores_exact_offsets() {
        let mut store = new_store();
        let far = Vec3::new(40.0, 64.0, 1.0);
        let keys: Vec<EntityKey> = (1..=5u32)
            .map(|n| spawn_at(&mut store, n, Vec3::new(f64::from(n), 64.0, 1.0), true))
            .collect();
        store
            .edit()
            .remove(keys[0], RemovalReason::Killed)
            .expect("pre-existing hole");
        let live = &keys[1..];
        let before = offsets(&store, live);
        let tombstones = store.sections().tombstone_count();
        let stamped = store.tick_list().stamped_len();
        assert_eq!(tombstones, 1);
        assert_eq!(stamped, 1);

        store.begin_scope();
        store
            .edit()
            .remove(keys[2], RemovalReason::Killed)
            .expect("removed in scope");
        assert!(
            store
                .edit()
                .set_position(occ(keys[1]), far)
                .section_changed()
        );
        assert!(store.edit().set_ticking(occ(keys[3]), false));
        assert_eq!(
            store.compact().unwrap_err(),
            BarrierActive {
                walks: 0,
                journals: 1
            }
        );
        assert_ne!(offsets(&store, live), before);
        let external = store.abort_scope().expect("open scope");
        assert!(external.is_empty());

        assert_eq!(offsets(&store, live), before);
        assert_eq!(store.sections().tombstone_count(), tombstones);
        assert_eq!(store.tick_list().stamped_len(), stamped);
        assert_eq!(store.base(keys[2]).expect("restored").removal(), None);
        assert_eq!(store.barrier().journals(), 0);
        assert!(store.level_at_rest().is_some());

        let report = store.compact().expect("barrier released");
        assert_eq!(report.tick_entries, 1);
        for &k in live {
            let seat = store.section_of(occ(k)).expect("seated");
            assert!(
                store
                    .sections()
                    .iter_section(seat.section)
                    .any(|o| o == occ(k))
            );
            let idx = store.tick_list().index_of(occ(k)).expect("ticking");
            assert!((idx as usize) < store.tick_list().len());
        }
    }

    #[test]
    fn p2_aborted_spawn_leaves_no_row_seat_departure_or_notice() {
        let mut store = new_store();
        let pos = Vec3::new(1.0, 64.0, 1.0);

        store.begin_scope();
        let key = store
            .edit()
            .spawn(body(7, 7, pos), ColdBase::new(), bounds_at(pos), true)
            .expect("spawn");
        let o = occ(key);
        let uuid = store.base(key).expect("base").uuid_u128();
        assert_eq!(store.directory().by_id(eid(7)), Some(o));
        assert_eq!(store.directory().by_uuid(uuid), Some(o));
        assert_eq!(
            store.section_of(o).map(|s| s.section),
            Some(section_for_position(pos))
        );
        assert!(store.view().is_ticking(o));
        assert_eq!(
            store.notices().staged().to_vec(),
            vec![Notice::Joined {
                at: o,
                id: eid(7),
                kind: vt::PUFFERFISH
            }]
        );
        assert!(store.level_at_rest().is_none());
        store.abort_scope().expect("open scope");

        assert_eq!(store.directory().by_id(eid(7)), None);
        assert_eq!(store.directory().by_uuid(uuid), None);
        assert!(store.directory().is_empty());
        assert_eq!(store.section_of(o), None);
        assert!(store.sections().is_empty());
        assert!(store.tick_list().is_empty());
        assert!(store.base(key).is_none());
        assert!(store.cold(key).is_none());
        assert!(store.bounds(key).is_none());
        assert!(store.is_empty());
        assert!(store.notices().staged().is_empty());
        assert!(store.notices().released().is_empty());
        assert!(store.departures().staged().is_empty());
        assert_eq!(store.barrier().journals(), 0);
        assert!(store.level_at_rest().is_some());

        store.begin_scope();
        let doomed = store
            .edit()
            .spawn(body(8, 8, pos), ColdBase::new(), bounds_at(pos), true)
            .expect("spawn");
        store
            .edit()
            .remove(doomed, RemovalReason::Discarded)
            .expect("removed in the same scope");
        assert_eq!(store.departures().staged().len(), 1);
        assert_eq!(store.notices().staged().len(), 2);
        store.abort_scope().expect("open scope");
        assert!(store.departures().staged().is_empty());
        assert!(store.notices().staged().is_empty());
        assert!(store.notices().released().is_empty());
        assert!(store.directory().is_empty());
        assert!(store.sections().is_empty());
        assert!(store.tick_list().is_empty());

        let again = store
            .edit()
            .spawn(body(7, 7, pos), ColdBase::new(), bounds_at(pos), false)
            .expect("same id and uuid spawn again without a clash");
        assert_eq!(store.directory().by_id(eid(7)), Some(occ(again)));
        assert_eq!(store.notices().released().len(), 1);
    }

    #[test]
    fn p2_single_key_tag_writes_abort_to_identical_traversal() {
        let (mut store, key, pre, _, _) = seeded_tag_store();
        let o = occ(key);
        let pre_order = tag_order(&store, key);

        store.begin_scope();
        {
            let mut edit = store.edit();
            let mut tags = edit.tags(o).expect("live body");
            assert!(tags.add(js("extra")));
            assert!(tags.remove(&js("fill3")));
            assert!(tags.add(js("later")));
            assert!(!tags.add(js("later")));
            assert_eq!(tags.set().len(), 13);
        }
        assert_eq!(store.journal().inverse().len(), 1);
        assert!(matches!(
            store.journal().inverse()[0],
            Inverse::BodyTags { .. }
        ));
        assert_ne!(tags_of(&store, key), pre);
        let external = store.abort_scope().expect("open scope");
        assert!(external.is_empty());

        assert_eq!(tag_order(&store, key), pre_order);
        assert_same_bucket_state(&tags_of(&store, key), &pre);
        assert!(store.level_at_rest().is_some());
    }

    #[test]
    fn p2_bulk_tag_reload_aborts_after_resize_to_identical_traversal() {
        let (mut store, key, pre, high, low) = seeded_tag_store();
        let o = occ(key);
        let pre_order = tag_order(&store, key);
        let bulk: Vec<JavaString> = (0..20).map(|i| js(&format!("bulk{i}"))).collect();

        store.begin_scope();
        store
            .edit()
            .tags(o)
            .expect("live body")
            .reload_in_place(bulk.clone());
        assert_eq!(store.journal().inverse().len(), 1);
        let reloaded = tags_of(&store, key);
        assert_eq!(reloaded.len(), 20);
        assert_ne!(reloaded, pre);
        let external = store.abort_scope().expect("open scope");
        assert!(external.is_empty());
        assert_eq!(tag_order(&store, key), pre_order);
        assert_same_bucket_state(&tags_of(&store, key), &pre);

        store.begin_scope();
        {
            let mut edit = store.edit();
            let mut tags = edit.tags(o).expect("live body");
            assert!(tags.add(js("extra")));
            tags.reload_in_place(bulk);
            assert!(tags.remove(&js("bulk0")));
        }
        assert_eq!(store.journal().inverse().len(), 1);
        store.abort_scope().expect("open scope");
        assert_same_bucket_state(&tags_of(&store, key), &pre);

        store.begin_scope();
        store
            .edit()
            .tags(o)
            .expect("live body")
            .reload_in_place([low.clone(), high.clone()]);
        assert!(matches!(
            store.commit_scope(),
            Some(CommitOutcome::Root { .. })
        ));
        let mut control = pre.cleared();
        control.extend([low, high]);
        assert_eq!(tags_of(&store, key), control);
        assert_eq!(tags_of(&store, key).len(), 2);
    }

    #[test]
    fn p7_pre_existing_dirt_survives_abort_and_new_value_is_undone() {
        let mut store = new_store();
        let key = spawn_at(&mut store, 1, Vec3::new(1.0, 64.0, 1.0), false);
        assert!(write_int(&mut store, key, BASE_SLOT_AIR_SUPPLY, 250));
        let before = synced_of(&store, key);
        assert_eq!(before.air, 250);
        assert_eq!(before.dirty, 1 << BASE_SLOT_AIR_SUPPLY);

        store.begin_scope();
        assert!(write_int(&mut store, key, BASE_SLOT_AIR_SUPPLY, 100));
        assert!(write_int(&mut store, key, BASE_SLOT_TICKS_FROZEN, 40));
        assert!(write_int(&mut store, key, BASE_SLOT_AIR_SUPPLY, 90));
        assert!(!write_int(&mut store, key, BASE_SLOT_TICKS_FROZEN, 40));
        assert_eq!(store.journal().inverse().len(), 2);
        assert!(matches!(
            &store.journal().inverse()[0],
            Inverse::Synced { slot, was_dirty: true, .. } if *slot == BASE_SLOT_AIR_SUPPLY
        ));
        assert!(matches!(
            &store.journal().inverse()[1],
            Inverse::Synced { slot, was_dirty: false, .. } if *slot == BASE_SLOT_TICKS_FROZEN
        ));
        let external = store.abort_scope().expect("open scope");
        assert_eq!(external.len(), 2);
        apply_external(&mut store, external);

        let after = synced_of(&store, key);
        assert_eq!(after, before);
        assert_eq!(after.air, 250);
        assert_eq!(after.ticks_frozen, 0);
        assert_eq!(after.dirty, 1 << BASE_SLOT_AIR_SUPPLY);
        assert!(store.level_at_rest().is_some());
    }

    #[test]
    fn p7_nested_abort_inside_committed_parent_keeps_the_parent_write() {
        let mut store = new_store();
        let key = spawn_at(&mut store, 1, Vec3::new(1.0, 64.0, 1.0), false);

        store.begin_scope();
        assert!(write_int(&mut store, key, BASE_SLOT_AIR_SUPPLY, 250));
        store.begin_scope();
        assert_eq!(store.journal().depth(), 2);
        assert!(write_int(&mut store, key, BASE_SLOT_AIR_SUPPLY, 200));
        assert!(write_int(&mut store, key, BASE_SLOT_TICKS_FROZEN, 40));
        assert_eq!(store.journal().inverse().len(), 3);
        let external = store.abort_scope().expect("child scope");
        assert_eq!(external.len(), 2);
        apply_external(&mut store, external);
        let mid = synced_of(&store, key);
        assert_eq!(mid.air, 250);
        assert_eq!(mid.ticks_frozen, 0);
        assert_eq!(mid.dirty, 1 << BASE_SLOT_AIR_SUPPLY);
        assert_eq!(store.journal().inverse().len(), 1);
        assert!(store.level_at_rest().is_none());
        assert!(matches!(
            store.commit_scope(),
            Some(CommitOutcome::Root { .. })
        ));
        assert!(store.level_at_rest().is_some());
        assert!(store.journal().is_empty());
        let committed = synced_of(&store, key);
        assert_eq!(committed.air, 250);
        assert_eq!(committed.dirty, 1 << BASE_SLOT_AIR_SUPPLY);

        store.begin_scope();
        store.begin_scope();
        assert!(write_int(&mut store, key, BASE_SLOT_AIR_SUPPLY, 100));
        assert!(write_int(&mut store, key, BASE_SLOT_TICKS_FROZEN, 9));
        assert!(matches!(store.commit_scope(), Some(CommitOutcome::Nested)));
        assert_eq!(store.journal().inverse().len(), 2);
        let external = store.abort_scope().expect("parent scope");
        assert_eq!(external.len(), 2);
        apply_external(&mut store, external);
        assert_eq!(synced_of(&store, key), committed);
    }

    #[test]
    fn p7_committed_a_to_b_to_a_stays_dirty_and_sends_a() {
        let mut store = new_store();
        let key = spawn_at(&mut store, 1, Vec3::new(1.0, 64.0, 1.0), false);
        assert_eq!(synced_of(&store, key).air, DEFAULT_MAX_AIR);
        assert!(!synced_of(&store, key).is_dirty());

        store.begin_scope();
        assert!(write_int(&mut store, key, BASE_SLOT_AIR_SUPPLY, 200));
        assert!(write_int(
            &mut store,
            key,
            BASE_SLOT_AIR_SUPPLY,
            DEFAULT_MAX_AIR
        ));
        assert!(matches!(
            store.commit_scope(),
            Some(CommitOutcome::Root { .. })
        ));

        let base = synced_of(&store, key);
        assert_eq!(base.air, DEFAULT_MAX_AIR);
        assert!(base.is_slot_dirty(BASE_SLOT_AIR_SUPPLY));
        assert_eq!(
            sent(&base),
            vec![WireSyncedEntry::of(
                BASE_SLOT_AIR_SUPPLY,
                1,
                &DEFAULT_MAX_AIR
            )]
        );
        assert!(store.journal().is_empty());
        assert!(store.level_at_rest().is_some());
    }

    #[test]
    fn p7_cold_custom_name_set_and_aborted() {
        let mut store = new_store();
        let key = spawn_at(&mut store, 1, Vec3::new(1.0, 64.0, 1.0), false);

        store.begin_scope();
        write_custom_name(&mut store, key, Some("Bob"));
        assert_eq!(
            store.cold(key).expect("cold").custom_name(),
            Some(&Tag::String(js("Bob")))
        );
        assert!(synced_of(&store, key).is_slot_dirty(BASE_SLOT_CUSTOM_NAME));
        let external = store.abort_scope().expect("open scope");
        assert_eq!(external.len(), 1);
        apply_external(&mut store, external);
        assert!(store.cold(key).expect("cold").custom_name().is_none());
        assert_eq!(synced_of(&store, key).dirty, 0);

        write_custom_name(&mut store, key, Some("Ann"));
        assert!(synced_of(&store, key).is_slot_dirty(BASE_SLOT_CUSTOM_NAME));
        store.begin_scope();
        write_custom_name(&mut store, key, Some("Bob"));
        write_custom_name(&mut store, key, None);
        assert_eq!(store.journal().inverse().len(), 1);
        let external = store.abort_scope().expect("open scope");
        apply_external(&mut store, external);
        assert_eq!(
            store.cold(key).expect("cold").custom_name(),
            Some(&Tag::String(js("Ann")))
        );
        assert_eq!(synced_of(&store, key).dirty, 1 << BASE_SLOT_CUSTOM_NAME);
    }

    #[test]
    fn p7_pose_change_with_derived_bounds_and_section_move_aborts_whole() {
        let mut store = new_store();
        let home = Vec3::new(15.5, 64.0, 1.0);
        let next = Vec3::new(16.5, 64.0, 1.0);
        let s_home = section_for_position(home);
        let s_next = section_for_position(next);
        assert_ne!(s_home, s_next);
        let key = spawn_at(&mut store, 1, home, false);
        let o = occ(key);
        let bounds_before = store.bounds(key).expect("bounds");
        let seat_before = store.section_of(o).expect("seated");
        let synced_before = synced_of(&store, key);
        assert_eq!(synced_before.pose, EntityPose::Standing);

        let swim_home = Aabb::new(home, home.add_vector(Vec3::new(0.6, 0.6, 0.6)));
        let swim_next = Aabb::new(next, next.add_vector(Vec3::new(0.6, 0.6, 0.6)));
        store.begin_scope();
        write_pose(&mut store, key, EntityPose::Swimming);
        assert_eq!(
            store.edit().set_bounds(o, 0.6, 0.6, 0.4, swim_home),
            Some(bounds_before)
        );
        let delta = home.vector_to(next);
        let mut gate = MoveGate::arm(MoverType::SelfMovement, delta);
        gate.resolve(delta, Some(swim_next));
        let moved = store.edit().move_entity(o, &gate);
        assert!(moved.moved());
        assert!(moved.section_changed());
        assert_eq!(store.bounds(key), Some(swim_next));
        assert_eq!(order(&store, s_next), vec![o]);

        let inverse = store.journal().inverse();
        assert!(
            inverse
                .iter()
                .any(|i| matches!(i, Inverse::Synced { slot, .. } if *slot == BASE_SLOT_POSE))
        );
        let derived = inverse
            .iter()
            .filter(|i| {
                matches!(
                    i,
                    Inverse::Derived {
                        undo: DerivedUndo::Bounds { .. },
                        ..
                    }
                )
            })
            .count();
        assert_eq!(derived, 2);
        assert!(inverse.iter().any(|i| matches!(
            i,
            Inverse::Moved {
                from_seat: Some(_),
                to_seat: Some(_),
                ..
            }
        )));
        let during = synced_of(&store, key);
        assert_eq!(during.pose, EntityPose::Swimming);
        assert_eq!(
            sent(&during),
            vec![WireSyncedEntry::of(BASE_SLOT_POSE, 20, &SlotPose(3))]
        );

        let external = store.abort_scope().expect("open scope");
        assert_eq!(external.len(), 1);
        apply_external(&mut store, external);
        assert_eq!(synced_of(&store, key), synced_before);
        assert_eq!(store.bounds(key), Some(bounds_before));
        assert_eq!(store.base(key).expect("base").position(), home);
        assert_eq!(store.section_of(o), Some(seat_before));
        assert_eq!(order(&store, s_home), vec![o]);
        assert_eq!(store.sections().section_len(s_next), 0);
        assert!(store.level_at_rest().is_some());
    }

    #[test]
    fn p7_exact_player_body_synced_write_aborts_and_level_rest_follows_the_journal() {
        let record = PlayerKey::from_parts(0, NonZeroU32::MIN);
        let first = PlayerBody {
            key: record,
            guard: BodyGuard::FIRST,
        };
        let second = PlayerBody {
            key: record,
            guard: BodyGuard::FIRST.next().expect("second body guard"),
        };
        let (p1, p2) = (
            ServerOccupant::Player(first),
            ServerOccupant::Player(second),
        );
        assert_ne!(p1, p2);
        let mut base1 = SyncedBase::default();
        let mut base2 = SyncedBase::default();
        let mut store = new_store();
        assert!(store.level_at_rest().is_some());

        store.begin_scope();
        assert!(store.level_at_rest().is_none());
        assert!(store.journal().level_at_rest().is_none());
        {
            let mut edit = store.edit();
            assert!(edit.is_journal_open());
            let was1 = base1;
            assert!(edit.record_synced_inverse(
                p1,
                BASE_SLOT_AIR_SUPPLY,
                SlotSnapshot::from_i32(was1.air),
                was1.is_slot_dirty(BASE_SLOT_AIR_SUPPLY),
            ));
            base1.air = 120;
            base1.mark_dirty(BASE_SLOT_AIR_SUPPLY);
            assert!(!edit.record_synced_inverse(
                p1,
                BASE_SLOT_AIR_SUPPLY,
                SlotSnapshot::from_i32(120),
                true,
            ));
            assert!(edit.is_synced_captured(p1, BASE_SLOT_AIR_SUPPLY));
            assert!(!edit.is_synced_captured(p2, BASE_SLOT_AIR_SUPPLY));
            let was2 = base2;
            assert!(edit.record_synced_inverse(
                p2,
                BASE_SLOT_AIR_SUPPLY,
                SlotSnapshot::from_i32(was2.air),
                was2.is_slot_dirty(BASE_SLOT_AIR_SUPPLY),
            ));
            base2.air = 80;
            base2.mark_dirty(BASE_SLOT_AIR_SUPPLY);
        }
        assert_eq!(store.journal().inverse().len(), 2);
        assert!(store.level_at_rest().is_none());

        let mut applied = 0;
        assert!(store.abort_scope_with(|inverse| match inverse {
            Inverse::Synced {
                at: target,
                slot,
                was,
                was_dirty,
            } => {
                let base = if target == p1 {
                    &mut base1
                } else if target == p2 {
                    &mut base2
                } else {
                    panic!("external inverse names an unknown body");
                };
                base.air = snap_i32(&was);
                base.set_slot_dirty(slot, was_dirty);
                applied += 1;
            }
            other => panic!("unexpected external inverse {other:?}"),
        }));
        assert_eq!(applied, 2);
        assert_eq!(base1, SyncedBase::default());
        assert_eq!(base2, SyncedBase::default());
        assert!(store.level_at_rest().is_some());
        assert_eq!(store.barrier().journals(), 0);
        assert!(store.journal().is_empty());

        store.begin_scope();
        assert!(store.level_at_rest().is_none());
        assert!(store.edit().record_synced_inverse(
            p1,
            BASE_SLOT_AIR_SUPPLY,
            SlotSnapshot::from_i32(base1.air),
            false,
        ));
        base1.air = 60;
        base1.mark_dirty(BASE_SLOT_AIR_SUPPLY);
        assert!(matches!(
            store.commit_scope(),
            Some(CommitOutcome::Root { .. })
        ));
        assert!(store.level_at_rest().is_some());
        assert!(store.journal().is_empty());
        assert_eq!(base1.air, 60);
        assert!(base1.is_slot_dirty(BASE_SLOT_AIR_SUPPLY));
    }
}
