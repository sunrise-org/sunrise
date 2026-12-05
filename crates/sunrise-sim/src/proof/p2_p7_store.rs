//! P2 mutation, store, barrier and tag-reload proofs; P7 synced transactional scope and drop-rollback proofs.
#[cfg(test)]
mod tests {
    use std::mem::{align_of, offset_of, size_of};
    use std::num::NonZeroU32;
    use std::sync::Arc;

    use mod_api::__private::entity_types as vt;
    use mod_api::{EntityId, EntityTypeKey};
    use smallvec::SmallVec;
    use sunrise_core::LevelKey;
    use sunrise_core::geometry::{Aabb, Vec3};
    use sunrise_core::java_hash_map::JavaKey;
    use sunrise_core::nbt::{JavaString, Tag};
    use sunrise_protocol::entity_data::Value;
    use sunrise_protocol::packets::play::AddEntity;
    use sunrise_world::entity_move::MoverType;

    use crate::lan::PlayerKey;
    use crate::lan::player_record::{BodyGuard, PlayerBody};
    use crate::lan::track::{
        Audience, ConnIncarnation, Delivery, PairingInputs, PairingSnapshot, SentState, TrackClock,
        TrackKey, TrackOutput, TrackTag, TrackedRow, ViewerCaps,
    };
    use crate::store::barrier::BarrierActive;
    use crate::store::base::{
        BASE_SLOT_AIR_SUPPLY, BASE_SLOT_CUSTOM_NAME, BASE_SLOT_CUSTOM_NAME_VISIBLE,
        BASE_SLOT_NO_GRAVITY, BASE_SLOT_POSE, BASE_SLOT_SILENT, BASE_SLOT_TICKS_FROZEN,
        DEFAULT_MAX_AIR, EntityBase, EntityPose, RemovalReason, SYNCED_BIT_CUSTOM_NAME_VISIBLE,
        SYNCED_BIT_NO_GRAVITY, SYNCED_BIT_SILENT, SyncedBase,
    };
    use crate::store::classes_generated::{
        EnderDragonC, EntityC, ItemEntityC, LivingEntityC, MobC, PlayerC,
    };
    use crate::store::cold::ColdBase;
    use crate::store::entity_store::{
        Edit, EntityStore, FamilyBody, Notice, PlayerSyncedBody, ServerEdit,
    };
    use crate::store::journal::{CommitOutcome, DerivedUndo, Inverse};
    use crate::store::key::EntityKey;
    use crate::store::level_lifetime::{CloseRefused, LevelLives, LevelRegistryPin};
    use crate::store::move_gate::{MoveGate, MoveOutcome};
    use crate::store::occupant::ServerOccupant;
    use crate::store::owner::{
        DirectoryEntry, PartAlias, ServerClash, ServerDirectory, ServerTarget,
    };
    use crate::store::riding::{RideRules, RideState, RidingGraph};
    use crate::store::riding_authority::Side;
    use crate::store::section_index::{SectionSeat, section_for_position};
    use crate::store::synced::identity::{CanonicalId, IdentityAssign, SlotIdentity};
    use crate::store::synced::receive::{SyncedPackSource, WireSyncedEntry, pack_dirty};
    use crate::store::synced::types::{
        Changed, SlotComponent, SlotItemStack, SlotPose, SyncedHeader,
    };
    use crate::store::synced::write::{SyncedHost, SyncedSnapshotValue};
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

    fn body_of(id: u32, kind: EntityTypeKey, pos: Vec3) -> EntityBase {
        EntityBase::new(eid(id), kind, [0, 0, 0, id as i32], pos, DEFAULT_MAX_AIR)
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

    fn spawn_kind(store: &mut Store, id: u32, kind: EntityTypeKey, pos: Vec3) -> EntityKey {
        store
            .edit()
            .spawn(
                body_of(id, kind, pos),
                ColdBase::new(),
                bounds_at(pos),
                false,
            )
            .expect("spawn")
    }

    fn open_store() -> (LevelLives, Store) {
        let mut lives = LevelLives::default();
        let lifetime = lives.open(LevelKey::OVERWORLD);
        (lives, Store::new(lifetime))
    }

    fn new_store() -> Store {
        open_store().1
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

    fn write_int(store: &mut Store, key: EntityKey, slot: u8, value: i32) -> bool {
        let mut edit = store.edit();
        let mut synced = edit.synced(occ(key)).expect("live entity");
        let mut view = synced.view::<EntityC>().expect("entity class");
        let changed = match slot {
            BASE_SLOT_AIR_SUPPLY => view.set(EntityC::DATA_AIR_SUPPLY_ID, value),
            BASE_SLOT_TICKS_FROZEN => view.set(EntityC::DATA_TICKS_FROZEN, value),
            other => panic!("not an int slot: {other}"),
        };
        changed == Changed::Changed
    }

    fn write_pose(store: &mut Store, key: EntityKey, pose: EntityPose) -> Changed {
        let mut edit = store.edit();
        let mut synced = edit.synced(occ(key)).expect("live entity");
        let mut view = synced.view::<EntityC>().expect("entity class");
        view.set(EntityC::DATA_POSE, SlotPose(pose.id()))
    }

    fn write_custom_name(store: &mut Store, key: EntityKey, name: Option<&str>) -> Changed {
        let next = name.map(|n| SlotComponent(Tag::String(js(n))));
        let mut edit = store.edit();
        let mut synced = edit.synced(occ(key)).expect("live entity");
        let mut view = synced.view::<EntityC>().expect("entity class");
        view.set(EntityC::DATA_CUSTOM_NAME, next)
    }

    fn set_air_of(edit: &mut Edit<'_, Occ>, at: Occ, value: i32) -> Changed {
        let mut synced = edit.synced(at).expect("registered occupant");
        let mut view = synced.view::<EntityC>().expect("entity class");
        view.set(EntityC::DATA_AIR_SUPPLY_ID, value)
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

    struct OpenRules;

    impl RideRules<Occ> for OpenRules {
        fn side(&self) -> Side {
            Side::Server
        }

        fn is_player(&self, o: Occ) -> bool {
            o.player().is_some()
        }

        fn same_level(&self, _rider: Occ, _vehicle: Occ) -> bool {
            true
        }

        fn accepts_passengers(&self, _vehicle: Occ) -> bool {
            true
        }

        fn can_ride(&self, _rider: Occ, _vehicle: Occ) -> bool {
            true
        }

        fn can_add_passenger(&self, _graph: &RidingGraph<Occ>, _vehicle: Occ, _rider: Occ) -> bool {
            true
        }
    }

    fn conn(raw: u64) -> ConnIncarnation {
        ConnIncarnation::from_u64(raw).expect("nonzero connection incarnation")
    }

    fn pair_inputs(id: u32) -> Arc<PairingInputs> {
        Arc::new(PairingInputs {
            add: AddEntity {
                id: id as i32,
                uuid: u128::from(id),
                kind: 100,
                position: [0.0; 3],
                velocity: [0.0; 3],
                pitch: 0,
                yaw: 0,
                head_yaw: 0,
                data: 0,
            },
            data: PairingSnapshot::default(),
            attributes: Vec::new(),
            equipment: SmallVec::new(),
            passengers: SmallVec::new(),
            vehicle: None,
            leash_holder: None,
        })
    }

    fn track_row(id: u32) -> TrackedRow<PlayerBody> {
        TrackedRow::new(
            TrackKey::Entity(TrackTag { id }),
            SentState::default(),
            TrackClock::default(),
            Delivery::Trackers,
            PairingSnapshot::default(),
            0,
        )
    }

    struct World {
        lives: LevelLives,
        store: Store,
        boat: EntityKey,
        rider: EntityKey,
        item: EntityKey,
    }

    fn world() -> World {
        let (lives, mut store) = open_store();
        let pos = Vec3::new(1.0, 64.0, 1.0);
        let boat = spawn_kind(&mut store, 1, vt::OAK_BOAT, pos);
        let rider = spawn_kind(&mut store, 2, vt::ZOMBIE, pos);
        let item = spawn_kind(&mut store, 3, vt::ITEM, pos);
        store
            .edit()
            .start_riding(occ(rider), occ(boat), false, &OpenRules)
            .expect("seated");
        assert!(store.edit().latch_jump(occ(boat), 50));
        store.at_rest_tracking().expect("at rest").admit(
            track_row(1),
            Audience::single(conn(1), ViewerCaps::VANILLA),
            pair_inputs(1),
        );
        assert_eq!(store.drain_tracker_stream().count(), 1);
        World {
            lives,
            store,
            boat,
            rider,
            item,
        }
    }

    fn latched() -> Option<RideState> {
        Some(RideState::new(Some(50)))
    }

    fn assert_unwound(lives: &LevelLives, store: &Store) {
        assert_eq!(lives.pins(store.instance()), Some(0));
        assert_eq!(store.barrier().journals(), 0);
        assert!(store.barrier().can_compact());
        assert!(store.level_at_rest().is_some());
        assert!(store.journal().is_empty());
        assert!(!store.journal().is_pinned());
        assert!(store.journal().track_outputs().is_empty());
        assert!(store.notices().staged().is_empty());
        assert!(store.departures().staged().is_empty());
        assert!(store.tracker_stream().is_empty());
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
        store.cold(key).expect("cold row").tags().clone()
    }

    fn tag_order(store: &Store, key: EntityKey) -> Vec<String> {
        store
            .cold(key)
            .expect("cold row")
            .tags()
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
        assert!(store.abort_scope());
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
        assert!(store.abort_scope());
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
        assert!(store.abort_scope());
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
        assert!(store.abort_scope());
        assert!(store.abort_scope());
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
        assert!(store.abort_scope());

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
        assert!(store.abort_scope());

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
        assert!(store.abort_scope());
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
        assert!(store.abort_scope());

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
        assert!(store.abort_scope());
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
        assert!(store.abort_scope());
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
    fn p2_unpublished_cold_bodies_load_tags_in_nbt_order_and_publish_them_unchanged() {
        let nbt: Vec<JavaString> = ["b", "a", "c", "d"].map(js).into();
        let mut expected = TagSet::default();
        expected.extend(nbt.clone());
        let loaded = ColdBase::load_fresh(nbt.clone());
        assert_eq!(loaded.tags(), &expected);
        let built = ColdBase::with_tags(expected.clone());
        assert_eq!(built.tags(), &expected);
        let expected_order: Vec<String> =
            expected.iter().map(JavaString::to_string_lossy).collect();

        let mut store = new_store();
        let pos = Vec3::new(1.0, 64.0, 1.0);
        let key = store
            .edit()
            .spawn(body(1, 1, pos), loaded, bounds_at(pos), false)
            .expect("spawn");
        assert_eq!(tag_order(&store, key), expected_order);
        assert_eq!(tags_of(&store, key), expected);

        store.begin_scope();
        {
            let mut edit = store.edit();
            let mut tags = edit.tags(occ(key)).expect("live body");
            assert!(tags.add(js("e")));
            assert!(tags.remove(&js("b")));
        }
        assert_eq!(store.journal().inverse().len(), 1);
        assert!(store.abort_scope());
        assert_eq!(tag_order(&store, key), expected_order);
        assert_same_bucket_state(&tags_of(&store, key), &expected);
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
        assert!(store.abort_scope());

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
        assert!(store.abort_scope());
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
        assert!(store.abort_scope());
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
        assert_eq!(
            write_custom_name(&mut store, key, Some("Bob")),
            Changed::Changed
        );
        assert_eq!(
            store.cold(key).expect("cold").custom_name(),
            Some(&Tag::String(js("Bob")))
        );
        assert!(synced_of(&store, key).is_slot_dirty(BASE_SLOT_CUSTOM_NAME));
        assert!(store.abort_scope());
        assert!(store.cold(key).expect("cold").custom_name().is_none());
        assert_eq!(synced_of(&store, key).dirty, 0);

        write_custom_name(&mut store, key, Some("Ann"));
        assert!(synced_of(&store, key).is_slot_dirty(BASE_SLOT_CUSTOM_NAME));
        store.begin_scope();
        write_custom_name(&mut store, key, Some("Bob"));
        write_custom_name(&mut store, key, None);
        assert_eq!(store.journal().inverse().len(), 1);
        assert!(store.abort_scope());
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
        assert_eq!(
            write_pose(&mut store, key, EntityPose::Swimming),
            Changed::Changed
        );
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

        assert!(store.abort_scope());
        assert_eq!(synced_of(&store, key), synced_before);
        assert_eq!(store.bounds(key), Some(bounds_before));
        assert_eq!(store.base(key).expect("base").position(), home);
        assert_eq!(store.section_of(o), Some(seat_before));
        assert_eq!(order(&store, s_home), vec![o]);
        assert_eq!(store.sections().section_len(s_next), 0);
        assert!(store.level_at_rest().is_some());
    }

    #[test]
    fn p7_packed_base_bits_and_the_one_byte_pose_write_through_the_real_edit_and_abort() {
        let mut store = new_store();
        let key = spawn_at(&mut store, 1, Vec3::new(1.0, 64.0, 1.0), false);
        let o = occ(key);
        let before = synced_of(&store, key);
        assert_eq!(size_of::<EntityPose>(), 1);
        assert_eq!((before.bits, before.dirty), (0, 0));

        store.begin_scope();
        {
            let mut edit = store.edit();
            let mut synced = edit.synced(o).expect("live entity");
            let mut view = synced.view::<EntityC>().expect("entity class");
            assert_eq!(view.set(EntityC::DATA_SILENT, true), Changed::Changed);
            assert_eq!(view.set(EntityC::DATA_SILENT, true), Changed::Unchanged);
            assert_eq!(view.set(EntityC::DATA_NO_GRAVITY, true), Changed::Changed);
            assert_eq!(
                view.set(EntityC::DATA_CUSTOM_NAME_VISIBLE, true),
                Changed::Changed
            );
            assert_eq!(
                view.set(EntityC::DATA_POSE, SlotPose(EntityPose::Crouching.id())),
                Changed::Changed
            );
            assert!(view.get(EntityC::DATA_SILENT));
            assert!(view.get(EntityC::DATA_NO_GRAVITY));
            assert!(view.get(EntityC::DATA_CUSTOM_NAME_VISIBLE));
            assert_eq!(view.get(EntityC::DATA_POSE), SlotPose(5));
        }
        let during = synced_of(&store, key);
        assert_eq!(
            during.bits,
            SYNCED_BIT_SILENT | SYNCED_BIT_NO_GRAVITY | SYNCED_BIT_CUSTOM_NAME_VISIBLE
        );
        assert!(during.silent() && during.no_gravity() && during.custom_name_visible());
        assert_eq!(during.pose, EntityPose::Crouching);
        assert_eq!(during.pose as u8, 5);
        assert_eq!(
            during.dirty,
            (1 << BASE_SLOT_SILENT)
                | (1 << BASE_SLOT_NO_GRAVITY)
                | (1 << BASE_SLOT_CUSTOM_NAME_VISIBLE)
                | (1 << BASE_SLOT_POSE)
        );
        assert_eq!(
            SyncedHost::read_plain(&store, o, BASE_SLOT_SILENT),
            Some(Value::Bool(true))
        );
        assert_eq!(
            SyncedHost::read_plain(&store, o, BASE_SLOT_POSE),
            Some(Value::Id(5))
        );
        let slots: Vec<u8> = store
            .journal()
            .inverse()
            .iter()
            .map(|inverse| match inverse {
                Inverse::Synced {
                    slot, was_dirty, ..
                } => {
                    assert!(!was_dirty);
                    *slot
                }
                other => panic!("unexpected inverse {other:?}"),
            })
            .collect();
        assert_eq!(
            slots,
            [
                BASE_SLOT_SILENT,
                BASE_SLOT_NO_GRAVITY,
                BASE_SLOT_CUSTOM_NAME_VISIBLE,
                BASE_SLOT_POSE
            ]
        );
        assert!(matches!(
            &store.journal().inverse()[3],
            Inverse::Synced {
                was: SyncedSnapshotValue::Plain(Value::Id(0)),
                ..
            }
        ));

        assert!(store.abort_scope());
        assert_eq!(synced_of(&store, key), before);
        assert_eq!(
            SyncedHost::read_plain(&store, o, BASE_SLOT_NO_GRAVITY),
            Some(Value::Bool(false))
        );
        assert!(store.level_at_rest().is_some());
    }

    #[test]
    fn p7_typed_live_views_turn_view_and_player_journal_routes() {
        let (lives, mut store) = open_store();
        let pos = Vec3::new(1.0, 64.0, 1.0);
        let zombie = spawn_kind(&mut store, 1, vt::ZOMBIE, pos);
        let dragon = spawn_kind(&mut store, 2, vt::ENDER_DRAGON, pos);
        let item = spawn_kind(&mut store, 3, vt::ITEM, pos);
        assert!(matches!(store.body(zombie), Some(FamilyBody::Mob(_))));
        assert!(matches!(store.body(dragon), Some(FamilyBody::Dragon(_))));
        assert!(matches!(store.body(item), Some(FamilyBody::Item(_))));
        assert_eq!(store.body(zombie).expect("body").health(), Some(1.0));

        {
            let pin = lives.pin(store.lifetime()).expect("open instance");
            let mut edit = store.edit_scoped_pinned(pin);
            {
                let mut synced = edit.synced(occ(zombie)).expect("live zombie");
                let mut living = synced.view::<LivingEntityC>().expect("living");
                assert_eq!(
                    living.set(LivingEntityC::DATA_HEALTH_ID, 6.0),
                    Changed::Changed
                );
            }
            {
                let mut synced = edit.synced(occ(zombie)).expect("live zombie");
                let mut mob = synced.view::<MobC>().expect("mob");
                assert_eq!(mob.set(MobC::DATA_MOB_FLAGS_ID, 1), Changed::Changed);
            }
            {
                let mut synced = edit.synced(occ(dragon)).expect("live dragon");
                let mut living = synced.view::<LivingEntityC>().expect("living");
                assert_eq!(
                    living.set(LivingEntityC::DATA_HEALTH_ID, 200.0),
                    Changed::Changed
                );
            }
            {
                let mut synced = edit.synced(occ(dragon)).expect("live dragon");
                let mut d = synced.view::<EnderDragonC>().expect("dragon");
                assert_eq!(d.set(EnderDragonC::DATA_PHASE, 5), Changed::Changed);
            }
            assert!(matches!(
                edit.commit_scope(),
                Some(CommitOutcome::Root { .. })
            ));
        }
        let mob = store.body(zombie).expect("body");
        assert_eq!(
            (mob.health(), mob.no_ai(), mob.is_dead_or_dying()),
            (Some(6.0), true, false)
        );
        assert_eq!(store.body(dragon).expect("body").health(), Some(200.0));
        assert_eq!(
            store
                .body(dragon)
                .expect("body")
                .dragon()
                .expect("dragon")
                .data_phase,
            5
        );

        {
            let mut edit = store.edit();
            let mut z_live = edit.body_live(zombie).expect("live body");
            assert_eq!(z_live.health(), Some(6.0));
            assert!(z_live.set_ai_cooldown(12));
            assert!(!z_live.set_pickup_delay(4));
            assert_eq!(z_live.ai_cooldown(), Some(12));
            let (mut a, mut b) = edit
                .body_pair_live(zombie, item)
                .expect("two disjoint live bodies");
            assert!(a.set_ai_cooldown(20));
            assert!(b.set_pickup_delay(10));
            assert!(edit.body_pair_live(zombie, zombie).is_none());

            let (mut actor, query) = edit.turn_view(zombie).expect("split turn view");
            assert_eq!(actor.key(), zombie);
            assert_eq!(actor.base().position(), pos);
            assert!(query.base(zombie).is_none());
            assert!(query.body(zombie).is_none());
            let neighbour = query.base(dragon).expect("neighbour base visible");
            assert_eq!(neighbour.position(), pos);
            assert_eq!(query.body(dragon).and_then(FamilyBody::health), Some(200.0));
            assert!(query.cold(dragon).is_some());
            assert_eq!(
                query.section_of(occ(dragon)).map(|s| s.section),
                Some(section_for_position(pos))
            );
            assert!(
                query
                    .iter_section(section_for_position(pos))
                    .any(|o| o == occ(dragon))
            );
            assert_eq!(query.iter_bases().len(), 2);
            actor.set_velocity(Vec3::new(0.5, 0.0, -0.25));
            actor.set_rotation(45.0, -10.0);
            actor.set_portal_cooldown(7);
            assert!(actor.body_mut().set_ai_cooldown(33));
            assert!(query.riding().passengers_of(occ(dragon)).is_empty());
        }
        assert_eq!(
            store.base(zombie).expect("base").velocity,
            Vec3::new(0.5, 0.0, -0.25)
        );
        assert_eq!(store.base(zombie).expect("base").portal_cooldown, 7);
        assert_eq!(
            store.edit().body_live(zombie).expect("live").ai_cooldown(),
            Some(33)
        );

        {
            let pin = lives.pin(store.lifetime()).expect("open instance");
            let mut edit = store.edit_scoped_pinned(pin);
            edit.remove(zombie, RemovalReason::Killed).expect("removed");
            assert!(edit.body_live(zombie).is_none() && edit.body(zombie).is_none());
            assert!(edit.body_pair_live(zombie, dragon).is_none());
            assert!(edit.turn_view(zombie).is_none());
        }
        assert!(store.edit().body_live(zombie).is_some());

        let player = PlayerBody {
            key: PlayerKey::from_parts(0, NonZeroU32::MIN),
            guard: BodyGuard::FIRST,
        };
        let at = ServerOccupant::Player(player);
        let init_cold = ColdBase::load_fresh([js("alpha"), js("beta")]);
        let init_tags = init_cold.tags().clone();
        assert!(
            store
                .register_player_body(
                    player,
                    PlayerSyncedBody::with_health_and_cold(20.0, init_cold)
                )
                .is_none()
        );
        {
            let mut edit = store.edit();
            let mut p_live = edit.player_live(player).expect("registered body");
            assert_eq!(p_live.health(), 20.0);
            assert_eq!(p_live.cold().tags(), &init_tags);
            p_live.set_pose(Vec3::new(3.0, 65.0, 4.0), 90.0, 15.0);
            p_live.set_portal_cooldown(5);
        }
        let cell = store.player_body(player).expect("registered body");
        assert_eq!(cell.position(), Vec3::new(3.0, 65.0, 4.0));
        assert_eq!(cell.portal_cooldown(), 5);

        {
            let pin = lives.pin(store.lifetime()).expect("open instance");
            let mut edit = store.edit_scoped_pinned(pin);
            {
                let mut synced = edit.synced(at).expect("player occupant");
                let mut view = synced.view::<LivingEntityC>().expect("living class");
                assert_eq!(
                    view.set(LivingEntityC::DATA_HEALTH_ID, 0.0),
                    Changed::Changed
                );
            }
            {
                let mut synced = edit.synced(at).expect("player occupant");
                let mut view = synced.view::<PlayerC>().expect("player class");
                assert_eq!(view.set(PlayerC::DATA_SCORE_ID, 12), Changed::Changed);
            }
            {
                let mut tags = edit.tags(at).expect("player tags");
                assert!(tags.add(js("gamma")));
                assert!(tags.remove(&js("alpha")));
            }
            let live_cell = edit.player_body(player).expect("registered body");
            assert!(live_cell.is_dead_or_dying());
            assert_eq!(live_cell.score(), 12);
            assert!(
                live_cell
                    .synced_slots()
                    .header
                    .is_dirty(SyncedHeader::bit_of(9))
            );
            assert!(live_cell.cold().tags().contains(&js("gamma")));
            assert!(!live_cell.cold().tags().contains(&js("alpha")));
        }
        assert_unwound(&lives, &store);
        let cell = store.player_body(player).expect("registered body");
        assert_eq!(cell.health(), 20.0);
        assert_eq!(cell.score(), 0);
        assert!(!cell.synced_slots().header.any_dirty());
        assert_same_bucket_state(cell.cold().tags(), &init_tags);
        assert!(store.unregister_player_body(player).is_some());
        assert!(store.edit().synced(at).is_none());
        assert!(store.edit().tags(at).is_none());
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
        let mut store = new_store();
        assert!(
            store
                .register_player_body(first, PlayerSyncedBody::new())
                .is_none()
        );
        assert!(
            store
                .register_player_body(second, PlayerSyncedBody::new())
                .is_none()
        );
        let base_of =
            |store: &Store, body| *store.player_body(body).expect("registered").synced_base();
        assert_eq!(base_of(&store, first), SyncedBase::default());
        assert!(store.level_at_rest().is_some());

        store.begin_scope();
        assert!(store.level_at_rest().is_none());
        assert!(store.journal().level_at_rest().is_none());
        {
            let mut edit = store.edit();
            assert!(edit.is_journal_open());
            assert_eq!(set_air_of(&mut edit, p1, 120), Changed::Changed);
            assert!(edit.is_synced_captured(p1, BASE_SLOT_AIR_SUPPLY));
            assert!(!edit.is_synced_captured(p2, BASE_SLOT_AIR_SUPPLY));
            assert_eq!(set_air_of(&mut edit, p1, 110), Changed::Changed);
            assert_eq!(set_air_of(&mut edit, p2, 80), Changed::Changed);
        }
        assert_eq!(store.journal().inverse().len(), 2);
        assert_eq!(base_of(&store, first).air, 110);
        assert_eq!(base_of(&store, second).air, 80);
        assert!(store.level_at_rest().is_none());

        assert!(store.abort_scope());
        assert_eq!(base_of(&store, first), SyncedBase::default());
        assert_eq!(base_of(&store, second), SyncedBase::default());
        assert!(store.level_at_rest().is_some());
        assert_eq!(store.barrier().journals(), 0);
        assert!(store.journal().is_empty());

        store.begin_scope();
        assert!(store.level_at_rest().is_none());
        {
            let mut edit = store.edit();
            assert_eq!(set_air_of(&mut edit, p1, 60), Changed::Changed);
        }
        assert!(matches!(
            store.commit_scope(),
            Some(CommitOutcome::Root { .. })
        ));
        assert!(store.level_at_rest().is_some());
        assert!(store.journal().is_empty());
        let committed = base_of(&store, first);
        assert_eq!(committed.air, 60);
        assert!(committed.is_slot_dirty(BASE_SLOT_AIR_SUPPLY));
    }

    #[test]
    fn p7_a_pinned_scope_holds_the_level_until_commit_and_a_dropped_edit_releases_it() {
        let World {
            mut lives,
            mut store,
            item,
            ..
        } = world();
        let instance = store.instance();
        assert_eq!(lives.pins(instance), Some(0));
        {
            let pin = lives.pin(store.lifetime()).expect("open instance");
            let mut edit = store.edit_scoped_pinned(pin);
            assert_eq!(lives.pins(instance), Some(1));
            assert_eq!(edit.journal_depth(), 1);
            assert_eq!(lives.close(instance), Err(CloseRefused::Busy { pins: 1 }));
            edit.remove(item, RemovalReason::Killed).expect("removed");
            assert_eq!(edit.view().barrier().journals(), 1);
        }
        assert_unwound(&lives, &store);
        assert!(store.base(item).expect("restored").removal().is_none());

        let pin = lives.pin(store.lifetime()).expect("open instance");
        let mut edit = store.edit_scoped_pinned(pin);
        edit.remove(item, RemovalReason::Killed).expect("removed");
        assert!(matches!(
            edit.commit_scope(),
            Some(CommitOutcome::Root { .. })
        ));
        drop(edit);
        assert_unwound(&lives, &store);
        assert!(store.base(item).is_none());
        assert_eq!(lives.close(instance).map(|l| l.instance), Ok(instance));
    }

    #[test]
    fn p7_a_dropped_edit_unwinds_an_entity_removal_and_its_ride_edges() {
        let World {
            lives,
            mut store,
            boat,
            rider,
            ..
        } = world();
        let (vehicle, passenger) = (occ(boat), occ(rider));
        assert_eq!(store.riding().vehicle_of(passenger), Some(vehicle));
        assert_eq!(store.riding().ride_state_raw(vehicle), latched());
        let seat = store.section_of(passenger);
        {
            let pin = lives.pin(store.lifetime()).expect("open instance");
            let mut edit = store.edit_scoped_pinned(pin);
            edit.remove(rider, RemovalReason::Killed).expect("removed");
            assert!(edit.base(rider).is_none());
            assert_eq!(edit.view().riding().vehicle_of(passenger), None);
            assert_eq!(edit.view().riding().ride_state_raw(vehicle), None);
            assert!(edit.view().riding().passengers_of(vehicle).is_empty());
        }
        assert_unwound(&lives, &store);
        assert_eq!(store.base(rider).expect("restored").removal(), None);
        assert_eq!(store.riding().vehicle_of(passenger), Some(vehicle));
        assert_eq!(store.riding().passengers_of(vehicle), [passenger]);
        assert_eq!(store.riding().ride_state_raw(vehicle), latched());
        assert_eq!(store.section_of(passenger), seat);
        assert_eq!(store.directory().by_id(eid(2)), Some(passenger));
    }

    #[test]
    fn p7_a_dropped_edit_restores_the_replaced_rider_and_the_jump_latch() {
        let World {
            lives,
            mut store,
            boat,
            rider,
            ..
        } = world();
        let (vehicle, first) = (occ(boat), occ(rider));
        let pos = Vec3::new(1.0, 64.0, 1.0);
        {
            let pin = lives.pin(store.lifetime()).expect("open instance");
            let mut edit = store.edit_scoped_pinned(pin);
            edit.remove(rider, RemovalReason::Killed).expect("removed");
            let second = occ(edit
                .spawn(
                    body_of(4, vt::ZOMBIE, pos),
                    ColdBase::new(),
                    bounds_at(pos),
                    false,
                )
                .expect("spawn"));
            edit.start_riding(second, vehicle, false, &OpenRules)
                .expect("seated");
            assert!(edit.latch_jump(vehicle, 77));
            assert_eq!(edit.view().riding().passengers_of(vehicle), [second]);
            assert_eq!(edit.view().riding().vehicle_of(first), None);
            assert_eq!(
                edit.view().riding().ride_state_raw(vehicle),
                Some(RideState::new(Some(77)))
            );
        }
        assert_unwound(&lives, &store);
        assert_eq!(store.riding().passengers_of(vehicle), [first]);
        assert_eq!(store.riding().vehicle_of(first), Some(vehicle));
        assert_eq!(store.riding().ride_state_raw(vehicle), latched());
        assert_eq!(store.directory().by_id(eid(4)), None);
        assert_eq!(store.len(), 3);
    }

    #[test]
    fn p7_a_replacement_slot_generation_never_inherits_a_left_behind_ride_edge() {
        let pos = Vec3::new(1.0, 64.0, 1.0);
        let mut store = new_store();
        let boat = spawn_kind(&mut store, 1, vt::OAK_BOAT, pos);
        let old = spawn_kind(&mut store, 2, vt::ZOMBIE, pos);
        let (vehicle, rider) = (occ(boat), occ(old));
        let successor = occ(EntityKey::from_parts(old.slot(), old.r#gen() + 1));
        let successor_boat = occ(EntityKey::from_parts(boat.slot(), boat.r#gen() + 1));
        assert_ne!(rider, successor);

        let mut graph = RidingGraph::<Occ>::new();
        graph
            .start_riding(rider, vehicle, false, &OpenRules)
            .expect("seated");
        assert_eq!(graph.vehicle_of(rider), Some(vehicle));
        assert_eq!(graph.vehicle_of(successor), None);
        assert!(!graph.is_passenger(successor));
        assert_eq!(graph.seat_of(successor), None);
        assert!(graph.passengers_of(successor_boat).is_empty());
        assert!(!graph.has_passengers(successor_boat));
        assert!(!graph.has_indirect_passenger(successor_boat, rider));
        assert!(graph.stop_riding(successor).is_none());
        assert!(graph.detach_all(successor).is_empty());
        assert_eq!(graph.vehicle_of(rider), Some(vehicle));
        assert_eq!(graph.passengers_of(vehicle), [rider]);

        store
            .edit()
            .start_riding(rider, vehicle, false, &OpenRules)
            .expect("seated");
        assert!(store.edit().remove(old, RemovalReason::Killed).is_some());
        assert!(store.base(old).is_none());
        assert_eq!(store.riding().vehicle_of(rider), None);
        assert_eq!(store.riding().vehicle_of(successor), None);
        assert!(store.riding().passengers_of(vehicle).is_empty());
        let reborn = occ(spawn_kind(&mut store, 5, vt::ZOMBIE, pos));
        assert_eq!(store.riding().vehicle_of(reborn), None);
        assert!(!store.riding().is_passenger(reborn));
    }

    #[test]
    fn p7_a_dropped_edit_unwinds_a_synced_slot_write_and_an_identity_assignment() {
        let World {
            lives,
            mut store,
            item,
            ..
        } = world();
        let o = occ(item);
        let before = synced_of(&store, item);
        let canonical = SlotIdentity::Canonical(CanonicalId::EmptyStack);
        {
            let held = store
                .body(item)
                .and_then(FamilyBody::item)
                .expect("item slots");
            assert_eq!(held.data_item.identity(), canonical);
        }
        {
            let pin = lives.pin(store.lifetime()).expect("open instance");
            let mut edit = store.edit_scoped_pinned(pin);
            {
                let mut synced = edit.synced(o).expect("live entity");
                let mut view = synced.view::<EntityC>().expect("entity class");
                assert_eq!(view.set(EntityC::DATA_SILENT, true), Changed::Changed);
                assert_eq!(
                    view.set(EntityC::DATA_POSE, SlotPose(EntityPose::Sleeping.id())),
                    Changed::Changed
                );
                assert_eq!(view.set(EntityC::DATA_AIR_SUPPLY_ID, 7), Changed::Changed);
            }
            {
                let mut synced = edit.synced(o).expect("live entity");
                let mut view = synced.view::<ItemEntityC>().expect("item class");
                assert_eq!(
                    view.assign(
                        ItemEntityC::DATA_ITEM,
                        IdentityAssign::Distinct(SlotItemStack::new(3, 5))
                    ),
                    Changed::Changed
                );
                assert_eq!(
                    view.get_identified(ItemEntityC::DATA_ITEM).value().count(),
                    5
                );
            }
            assert_eq!(edit.journal_depth(), 1);
            assert_eq!(lives.pins(edit.lifetime().instance), Some(1));
        }
        assert_unwound(&lives, &store);
        assert_eq!(synced_of(&store, item), before);
        let held = store
            .body(item)
            .and_then(FamilyBody::item)
            .expect("item slots");
        assert_eq!(held.data_item.identity(), canonical);
        assert!(held.data_item.value().is_empty());
        assert!(!store.body(item).expect("body").header().any_dirty());
    }

    #[test]
    fn p7_a_dropped_edit_unwinds_a_tracker_admission_and_retirement_with_their_outputs() {
        let World {
            lives, mut store, ..
        } = world();
        let before = store.tracker().clone();
        assert_eq!(before.len(), 1);
        let audience = Audience::single(conn(2), ViewerCaps::SUNRISE);
        {
            let pin = lives.pin(store.lifetime()).expect("open instance");
            let mut edit = store.edit_scoped_pinned(pin);
            {
                let mut tracking = edit.tracking();
                tracking.admit(track_row(2), audience.clone(), pair_inputs(2));
                let admitted = tracking.order().get(2).expect("admitted row");
                assert!(admitted.seen_by().contains(conn(2)));
                assert_eq!(admitted.seen_by().to_audience(), audience);
                assert!(tracking.retire(1));
                assert!(!tracking.order().contains(1));
            }
            assert_eq!(edit.view().tracker().len(), 1);
            assert!(edit.view().tracker().contains(2));
        }
        assert_unwound(&lives, &store);
        assert_eq!(*store.tracker(), before);
        assert!(store.tracker().contains(1) && !store.tracker().contains(2));
        assert!(
            store
                .tracker()
                .get(1)
                .expect("restored row")
                .seen_by()
                .contains(conn(1))
        );

        let pin = lives.pin(store.lifetime()).expect("open instance");
        let mut edit = store.edit_scoped_pinned(pin);
        edit.tracking()
            .admit(track_row(2), audience.clone(), pair_inputs(2));
        assert!(matches!(
            edit.commit_scope(),
            Some(CommitOutcome::Root { .. })
        ));
        drop(edit);
        assert_eq!(lives.pins(store.instance()), Some(0));
        let out = store.drain_tracker_stream().collect::<Vec<_>>();
        assert_eq!(out.len(), 1);
        assert!(matches!(&out[0], TrackOutput::Pair { id: 2, to, .. } if *to == audience));
        assert!(store.tracker().contains(2));
    }

    #[test]
    fn p7_one_dropped_edit_unwinds_removal_rider_replacement_slot_write_and_admission_together() {
        let World {
            lives,
            mut store,
            boat,
            rider,
            item,
        } = world();
        let (vehicle, first) = (occ(boat), occ(rider));
        let pos = Vec3::new(1.0, 64.0, 1.0);
        let synced_before = synced_of(&store, item);
        let tracker_before = store.tracker().clone();
        let len_before = store.len();
        {
            let pin = lives.pin(store.lifetime()).expect("open instance");
            let mut edit = store.edit_scoped_pinned(pin);
            assert_eq!(lives.pins(edit.lifetime().instance), Some(1));
            edit.remove(rider, RemovalReason::Killed).expect("removed");
            let second = occ(edit
                .spawn(
                    body_of(4, vt::ZOMBIE, pos),
                    ColdBase::new(),
                    bounds_at(pos),
                    false,
                )
                .expect("spawn"));
            edit.start_riding(second, vehicle, false, &OpenRules)
                .expect("seated");
            assert!(edit.latch_jump(vehicle, 77));
            {
                let mut synced = edit.synced(occ(item)).expect("live entity");
                let mut view = synced.view::<EntityC>().expect("entity class");
                assert_eq!(view.set(EntityC::DATA_NO_GRAVITY, true), Changed::Changed);
            }
            {
                let mut tracking = edit.tracking();
                tracking.admit(
                    track_row(2),
                    Audience::single(conn(2), ViewerCaps::VANILLA),
                    pair_inputs(2),
                );
                assert!(tracking.retire(1));
            }
            assert_eq!(edit.view().barrier().journals(), 1);
        }
        assert_unwound(&lives, &store);
        assert_eq!(store.len(), len_before);
        assert_eq!(store.base(rider).expect("restored").removal(), None);
        assert_eq!(store.riding().passengers_of(vehicle), [first]);
        assert_eq!(store.riding().ride_state_raw(vehicle), latched());
        assert_eq!(synced_of(&store, item), synced_before);
        assert_eq!(*store.tracker(), tracker_before);
        assert_eq!(store.directory().by_id(eid(4)), None);
    }

    #[test]
    fn p7_server_edit_dragon_spawn_with_parts_and_abort_unwinds_server_directory() {
        let (mut lives, mut store) = open_store();
        let mut dir = ServerDirectory::default();
        let instance = store.instance();
        let pos = Vec3::new(0.0, 80.0, 0.0);
        let dragon_id = eid(100);
        let part_ids: Vec<EntityId> = (101..=108).map(eid).collect();
        let dragon_base = body_of(100, vt::ENDER_DRAGON, pos);
        let dragon_uuid = dragon_base.uuid_u128();

        {
            let pin = lives.pin(store.lifetime()).expect("open instance");
            let mut edit = ServerEdit::open(&mut store, &mut dir, pin);
            assert_eq!(lives.close(instance), Err(CloseRefused::Busy { pins: 1 }));
            let key = edit
                .spawn_with_body_and_parts(
                    dragon_base,
                    ColdBase::new(),
                    bounds_at(pos),
                    FamilyBody::for_kind(vt::ENDER_DRAGON),
                    &part_ids,
                    true,
                )
                .expect("dragon with 8 parts");
            let occ_dragon = occ(key);
            assert_eq!(edit.directory().len(), 1);
            assert_eq!(edit.directory().part_len(), 8);
            assert_eq!(
                edit.directory().resolve_in(instance, dragon_id),
                Some(ServerTarget::Entity(DirectoryEntry {
                    level: instance,
                    occupant: occ_dragon,
                }))
            );
            assert_eq!(
                edit.directory().by_uuid(instance, dragon_uuid),
                Some(occ_dragon)
            );
            for (index, &part_id) in part_ids.iter().enumerate() {
                assert_eq!(
                    edit.directory().resolve_in(instance, part_id),
                    Some(ServerTarget::Part(PartAlias {
                        level: instance,
                        dragon: dragon_id,
                        dragon_occupant: occ_dragon,
                        part: index as u8,
                    }))
                );
            }
            let clash = edit.spawn(
                body_of(101, vt::ZOMBIE, pos),
                ColdBase::new(),
                bounds_at(pos),
                false,
            );
            assert!(matches!(clash, Err(ServerClash::Part(_))));
        }

        assert_unwound(&lives, &store);
        assert!(store.is_empty());
        assert!(dir.is_empty());
        assert_eq!((dir.len(), dir.part_len()), (0, 0));
        assert_eq!(dir.resolve(dragon_id), None);
        assert_eq!(dir.by_uuid(instance, dragon_uuid), None);
        for &part_id in &part_ids {
            assert_eq!(dir.resolve(part_id), None);
        }
        assert_eq!(lives.close(instance).map(|l| l.instance), Ok(instance));
    }

    #[test]
    fn p7_server_edit_deferred_dragon_removal_retires_directory_only_at_root_commit() {
        let (mut lives, mut store) = open_store();
        let mut dir = ServerDirectory::default();
        let instance = store.instance();
        let pos = Vec3::new(0.0, 80.0, 0.0);
        let dragon_id = eid(200);
        let part_ids: Vec<EntityId> = (201..=208).map(eid).collect();
        let dragon_base = body_of(200, vt::ENDER_DRAGON, pos);
        let dragon_uuid = dragon_base.uuid_u128();

        let dragon = {
            let pin = lives.pin(store.lifetime()).expect("open instance");
            let mut edit = store.edit_server(&mut dir, pin);
            let key = edit
                .spawn_with_body_and_parts(
                    dragon_base,
                    ColdBase::new(),
                    bounds_at(pos),
                    FamilyBody::for_kind(vt::ENDER_DRAGON),
                    &part_ids,
                    true,
                )
                .expect("dragon");
            assert!(matches!(edit.commit(), Some(CommitOutcome::Root { .. })));
            key
        };
        assert_eq!((dir.len(), dir.part_len()), (1, 8));
        assert_eq!(lives.pins(instance), Some(0));

        {
            let pin = lives.pin(store.lifetime()).expect("open instance");
            let mut edit = store.edit_server(&mut dir, pin);
            assert!(edit.remove(dragon, RemovalReason::Killed).is_some());
            assert!(edit.base(dragon).is_none());
            assert_eq!(
                (edit.directory().len(), edit.directory().part_len()),
                (1, 8)
            );
            assert_eq!(lives.close(instance), Err(CloseRefused::Busy { pins: 1 }));
        }
        assert_unwound(&lives, &store);
        assert!(store.base(dragon).expect("restored").removal().is_none());
        assert_eq!((dir.len(), dir.part_len()), (1, 8));
        assert!(dir.resolve_in(instance, dragon_id).is_some());

        {
            let pin = lives.pin(store.lifetime()).expect("open instance");
            let mut root = store.edit_server(&mut dir, pin);
            {
                let mut child = root.nested();
                assert!(child.remove(dragon, RemovalReason::Killed).is_some());
                assert!(matches!(child.commit(), Some(CommitOutcome::Nested)));
            }
            assert_eq!(
                (root.directory().len(), root.directory().part_len()),
                (1, 8)
            );
            assert!(matches!(root.commit(), Some(CommitOutcome::Root { .. })));
        }
        assert_unwound(&lives, &store);
        assert!(store.is_empty());
        assert!(dir.is_empty());
        assert_eq!(dir.resolve(dragon_id), None);
        assert_eq!(dir.by_uuid(instance, dragon_uuid), None);
        for &part_id in &part_ids {
            assert_eq!(dir.resolve(part_id), None);
        }
        assert_eq!(lives.close(instance).map(|l| l.instance), Ok(instance));
    }
}
