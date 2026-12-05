//! P8 receive order, P10 tracker order and handoff, P11 identity slots, over a local synced host.
#[cfg(test)]
mod tests {
    use crate::lan::track::{
        Audience, ConnIncarnation, DataEntry, Delivery, LevelAtRest, PairingInputs,
        PairingSnapshot, ScopeSegment, SeenBy, SentState, TrackClock, TrackKey, TrackOrder,
        TrackOutput, TrackTag, TrackedRow, TrackerMap, TrackerMapUndo, TrackerUndo, TrackingView,
        ViewerCaps, data_needs_split, project_data_entries,
    };
    use crate::store::classes_generated::{
        CanonicalId, ClassId, Consumer, DisplayC, EffectId, FireballC, ItemEntityC, LivingEntityC,
        class_spec,
    };
    use crate::store::key::EntityKey;
    use crate::store::synced::identity::{IdentityAssign, IdentitySlotValue, SlotIdentity};
    use crate::store::synced::receive::{
        ReceiveCallbacks, ReceiveError, SyncedPackSource, SyncedReceiveTarget, SyncedWireValue,
        WireSyncedEntry, apply_entity_data, assign_wire_plain, identified_is_default,
        pack_non_default,
    };
    use crate::store::synced::types::{
        Changed, Identified, SlotItemStack, SlotParticle, SlotParticles,
    };
    use crate::store::synced::write::{
        SyncedHost, SyncedJournalSink, SyncedMut, SyncedUndoEntry, identified_ref,
    };
    use smallvec::SmallVec;
    use std::any::Any;
    use std::collections::{BTreeMap, BTreeSet, HashSet};
    use std::sync::Arc;
    use sunrise_protocol::entity_data::{Particle, ParticleData, Particles, Value};
    use sunrise_protocol::packets::play::{
        AddEntity, AttributeSnapshot, Clientbound, SetEntityMotion,
    };

    const KEY: EntityKey = EntityKey::from_parts(0, 1);

    #[derive(Default)]
    struct Journal {
        open: bool,
        captured: HashSet<(EntityKey, u8)>,
        entries: Vec<SyncedUndoEntry<EntityKey>>,
    }

    impl SyncedJournalSink<EntityKey> for Journal {
        fn is_open(&self) -> bool {
            self.open
        }

        fn already_captured(&self, occupant: EntityKey, slot: u8) -> bool {
            self.captured.contains(&(occupant, slot))
        }

        fn record_undo(&mut self, entry: SyncedUndoEntry<EntityKey>) {
            self.captured.insert((entry.occupant, entry.slot));
            self.entries.push(entry);
        }
    }

    struct Host {
        lineage: Vec<ClassId>,
        slots: BTreeMap<u8, Box<dyn Any>>,
        dirty: BTreeSet<u8>,
        journal: Journal,
        on_set: Vec<u8>,
    }

    impl Host {
        fn new(lineage: &[ClassId], slots: Vec<(u8, Box<dyn Any>)>) -> Self {
            Self {
                lineage: lineage.to_vec(),
                slots: slots.into_iter().collect(),
                dirty: BTreeSet::new(),
                journal: Journal::default(),
                on_set: Vec::new(),
            }
        }

        fn open_journal(&mut self) {
            self.journal.open = true;
        }

        fn abort(&mut self) {
            let entries = std::mem::take(&mut self.journal.entries);
            self.journal.captured.clear();
            self.journal.open = false;
            for entry in entries.into_iter().rev() {
                entry.undo(&mut *self);
            }
        }

        fn is_clean(&self, index: u8) -> bool {
            !self.dirty.contains(&index)
        }

        fn held<T: IdentitySlotValue>(&self, index: u8) -> &Identified<T> {
            identified_ref::<EntityKey, T>(self, KEY, index)
        }
    }

    impl SyncedHost<EntityKey> for Host {
        fn has_class(&self, _occupant: EntityKey, class: ClassId) -> Option<bool> {
            Some(self.lineage.contains(&class))
        }

        fn slot(&self, _occupant: EntityKey, index: u8) -> Option<&dyn Any> {
            self.slots.get(&index).map(|slot| &**slot)
        }

        fn slot_mut(&mut self, _occupant: EntityKey, index: u8) -> Option<&mut dyn Any> {
            self.slots.get_mut(&index).map(|slot| &mut **slot)
        }

        fn is_dirty(&self, _occupant: EntityKey, index: u8) -> bool {
            self.dirty.contains(&index)
        }

        fn set_dirty(&mut self, _occupant: EntityKey, index: u8, dirty: bool) {
            if dirty {
                self.dirty.insert(index);
            } else {
                self.dirty.remove(&index);
            }
        }

        fn journal(&mut self) -> Option<&mut dyn SyncedJournalSink<EntityKey>> {
            Some(&mut self.journal)
        }

        fn run_on_set(&mut self, _occupant: EntityKey, index: u8) {
            self.on_set.push(index);
        }
    }

    struct OneSlot<'a, T: IdentitySlotValue> {
        index: u8,
        serializer: i32,
        slot: &'a Identified<T>,
        default: T,
    }

    impl<T: IdentitySlotValue> SyncedPackSource for OneSlot<'_, T> {
        fn entry(&self, index: u8) -> Option<WireSyncedEntry> {
            (index == self.index)
                .then(|| WireSyncedEntry::of_identified(index, self.serializer, self.slot))
        }

        fn is_default(&self, index: u8) -> Option<bool> {
            (index == self.index).then(|| identified_is_default(self.slot, &self.default))
        }
    }

    fn packed<T: IdentitySlotValue>(
        index: u8,
        serializer: i32,
        slot: &Identified<T>,
        default: T,
    ) -> Vec<WireSyncedEntry> {
        let mut out = Vec::new();
        pack_non_default(
            [index],
            &OneSlot {
                index,
                serializer,
                slot,
                default,
            },
            &mut out,
        );
        out
    }

    fn boxed<T: Any>(value: T) -> Box<dyn Any> {
        Box::new(value)
    }

    fn item_host() -> Host {
        Host::new(
            &[ClassId::Entity, ClassId::ItemEntity],
            vec![(8, boxed(Identified::<SlotItemStack>::canonical()))],
        )
    }

    fn assign_item(host: &mut Host, assign: IdentityAssign<SlotItemStack>) -> Changed {
        let mut synced = SyncedMut::new(host, KEY).unwrap();
        let mut view = synced.view::<ItemEntityC>().unwrap();
        view.assign(ItemEntityC::DATA_ITEM, assign)
    }

    fn item_packed(host: &Host) -> Vec<WireSyncedEntry> {
        packed(8, 7, host.held::<SlotItemStack>(8), SlotItemStack::empty())
    }

    #[test]
    fn an_absent_item_assigns_the_canonical_default_and_stays_clean() {
        let mut host = item_host();
        host.open_journal();
        assert_eq!(
            assign_item(&mut host, IdentityAssign::CanonicalDefault),
            Changed::Unchanged
        );
        assert!(host.is_clean(8) && host.on_set.is_empty());
        assert!(item_packed(&host).is_empty());
        assert_eq!(
            assign_item(&mut host, IdentityAssign::ReuseCurrent),
            Changed::Unchanged
        );
        assert!(host.is_clean(8) && item_packed(&host).is_empty());
        assert!(host.journal.entries.is_empty());
    }

    #[test]
    fn a_distinct_equal_content_stack_changes_dirties_and_packs() {
        let mut host = item_host();
        host.open_journal();
        let changed = assign_item(&mut host, IdentityAssign::Distinct(SlotItemStack::empty()));
        assert_eq!(changed, Changed::Changed);
        assert!(!host.is_clean(8));
        assert_eq!(host.on_set, [8]);
        assert!(matches!(
            host.held::<SlotItemStack>(8).identity(),
            SlotIdentity::Instance(_)
        ));
        let entries = item_packed(&host);
        assert_eq!(entries.len(), 1);
        assert_eq!(
            (entries[0].index, entries[0].serializer, &entries[0].value),
            (8, 7, &Value::Item(None))
        );
    }

    #[test]
    fn aborting_a_distinct_assignment_restores_the_canonical_empty_stack() {
        let mut host = item_host();
        host.open_journal();
        assign_item(&mut host, IdentityAssign::Distinct(SlotItemStack::empty()));
        host.abort();
        assert_eq!(
            host.held::<SlotItemStack>(8).identity(),
            SlotIdentity::Canonical(CanonicalId::EmptyStack)
        );
        assert!(host.is_clean(8));
        assert!(item_packed(&host).is_empty());
    }

    #[test]
    fn aborting_the_first_in_place_shrink_restores_count_identity_and_clean_state() {
        let mut host = item_host();
        assign_item(
            &mut host,
            IdentityAssign::Distinct(SlotItemStack::new(3, 5)),
        );
        host.dirty.clear();
        let identity = host.held::<SlotItemStack>(8).identity();
        host.open_journal();
        {
            let mut synced = SyncedMut::new(&mut host, KEY).unwrap();
            let mut view = synced.view::<ItemEntityC>().unwrap();
            view.mutate_held(ItemEntityC::DATA_ITEM, |stack| stack.shrink(2));
            view.mutate_held(ItemEntityC::DATA_ITEM, |stack| stack.shrink(1));
        }
        assert_eq!(host.held::<SlotItemStack>(8).value().count(), 2);
        assert_eq!(host.held::<SlotItemStack>(8).identity(), identity);
        assert!(host.is_clean(8));
        assert_eq!(host.journal.entries.len(), 1);
        host.abort();
        assert_eq!(host.held::<SlotItemStack>(8).value().count(), 5);
        assert_eq!(host.held::<SlotItemStack>(8).identity(), identity);
        assert!(host.is_clean(8));
    }

    #[test]
    fn a_distinct_empty_particle_list_equals_the_empty_default() {
        let mut host = Host::new(
            &[ClassId::Entity, ClassId::LivingEntity],
            vec![(10, boxed(Identified::<SlotParticles>::canonical()))],
        );
        let assign = |host: &mut Host, list: SlotParticles| {
            let mut synced = SyncedMut::new(host, KEY).unwrap();
            let mut view = synced.view::<LivingEntityC>().unwrap();
            view.assign(
                LivingEntityC::DATA_EFFECT_PARTICLES,
                IdentityAssign::Distinct(list),
            )
        };
        assert_eq!(assign(&mut host, SlotParticles::new()), Changed::Unchanged);
        assert!(host.is_clean(10));
        assert!(packed(10, 17, host.held::<SlotParticles>(10), SlotParticles::new()).is_empty());
        let one = SlotParticles(vec![Identified::fresh(SlotParticle::default())]);
        assert_eq!(assign(&mut host, one), Changed::Changed);
        assert!(!host.is_clean(10));
        assert_eq!(
            packed(10, 17, host.held::<SlotParticles>(10), SlotParticles::new()).len(),
            1
        );
    }

    #[test]
    fn copy_of_an_empty_stack_is_canonical_and_a_fresh_default_dirties() {
        assert!(matches!(
            IdentityAssign::copy_of(&SlotItemStack::empty()),
            IdentityAssign::CanonicalDefault
        ));
        let stack = SlotItemStack::new(3, 2);
        match IdentityAssign::copy_of(&stack) {
            IdentityAssign::Distinct(copy) => assert_eq!(copy, stack),
            other => panic!("a non-empty copy is distinct, got {other:?}"),
        }
        let mut host = Host::new(
            &[
                ClassId::Entity,
                ClassId::Projectile,
                ClassId::AbstractHurtingProjectile,
                ClassId::Fireball,
            ],
            vec![(8, boxed(Identified::fresh(SlotItemStack::new(1, 1))))],
        );
        assert!(
            packed(
                8,
                7,
                host.held::<SlotItemStack>(8),
                SlotItemStack::new(1, 1)
            )
            .is_empty()
        );
        let mut synced = SyncedMut::new(&mut host, KEY).unwrap();
        let mut view = synced.view::<FireballC>().unwrap();
        let changed = view.assign(
            FireballC::DATA_ITEM_STACK,
            IdentityAssign::Distinct(SlotItemStack::new(1, 1)),
        );
        assert_eq!(changed, Changed::Changed);
        assert!(!host.is_clean(8));
        assert_eq!(
            packed(
                8,
                7,
                host.held::<SlotItemStack>(8),
                SlotItemStack::new(1, 1)
            )
            .len(),
            1
        );
    }

    struct Wire {
        width: f32,
        height: f32,
        glow: i32,
    }

    impl SyncedReceiveTarget for Wire {
        fn serializer_of(&self, index: u8) -> Option<i32> {
            match index {
                20 | 21 => Some(3),
                22 => Some(1),
                _ => None,
            }
        }

        fn assign_wire(&mut self, index: u8, value: SyncedWireValue) -> bool {
            match index {
                20 => assign_wire_plain(&mut self.width, value),
                21 => assign_wire_plain(&mut self.height, value),
                22 => assign_wire_plain(&mut self.glow, value),
                _ => false,
            }
        }
    }

    #[derive(Default)]
    struct Calls {
        assigned: Vec<u8>,
        effects: Vec<EffectId>,
        batch_ends: u32,
    }

    impl ReceiveCallbacks for Calls {
        fn on_assign(&mut self, index: u8) {
            self.assigned.push(index);
            let spec = class_spec(ClassId::Display)
                .slots
                .iter()
                .find(|slot| slot.index == index)
                .unwrap();
            self.effects.extend_from_slice(spec.on_assign);
        }

        fn on_batch_end(&mut self) {
            self.batch_ends += 1;
        }
    }

    fn entry(index: u8, serializer: i32, value: Value) -> WireSyncedEntry {
        WireSyncedEntry {
            index,
            serializer,
            value,
        }
    }

    #[test]
    fn a_width_height_packet_recomputes_culling_twice_in_order_even_when_equal() {
        let mut wire = Wire {
            width: 1.0,
            height: 2.0,
            glow: -1,
        };
        let mut calls = Calls::default();
        let packet = vec![
            entry(20, 3, Value::Float(1.0)),
            entry(21, 3, Value::Float(2.0)),
        ];
        assert_eq!(apply_entity_data(&mut wire, packet, &mut calls), Ok(()));
        assert_eq!(calls.assigned, [20, 21]);
        assert_eq!(
            calls.effects,
            [
                EffectId::DisplayUpdateCulling,
                EffectId::DisplayUpdateCulling
            ]
        );
        assert_eq!(calls.batch_ends, 1);
        assert_eq!((wire.width, wire.height), (1.0, 2.0));
    }

    #[test]
    fn a_glow_color_alone_runs_no_render_state_effect() {
        let glow = class_spec(ClassId::Display)
            .slots
            .iter()
            .find(|slot| slot.index == 22)
            .unwrap();
        assert!(glow.on_set.is_empty() && glow.on_assign.is_empty());
        assert_eq!(glow.consumers, [Consumer::Live]);
        let mut wire = Wire {
            width: 0.0,
            height: 0.0,
            glow: -1,
        };
        let mut calls = Calls::default();
        apply_entity_data(
            &mut wire,
            vec![entry(22, 1, Value::Int(0xFF00))],
            &mut calls,
        )
        .unwrap();
        assert_eq!(
            (
                wire.glow,
                calls.assigned.as_slice(),
                calls.effects.is_empty()
            ),
            (0xFF00, [22].as_slice(), true)
        );
    }

    #[test]
    fn a_serializer_mismatch_stops_the_batch_without_ending_it() {
        let mut wire = Wire {
            width: 0.0,
            height: 0.0,
            glow: -1,
        };
        let mut calls = Calls::default();
        let packet = vec![
            entry(20, 3, Value::Float(4.0)),
            entry(21, 1, Value::Float(5.0)),
        ];
        assert_eq!(
            apply_entity_data(&mut wire, packet, &mut calls),
            Err(ReceiveError::SerializerMismatch {
                index: 21,
                expected: 3,
                got: 1
            })
        );
        assert_eq!(
            (calls.assigned.as_slice(), calls.batch_ends),
            ([20].as_slice(), 0)
        );
        assert_eq!(
            apply_entity_data(&mut wire, vec![entry(99, 3, Value::Float(0.0))], &mut calls),
            Err(ReceiveError::UnknownSlot(99))
        );
        assert_eq!(
            apply_entity_data(&mut wire, vec![entry(20, 3, Value::Int(1))], &mut calls),
            Err(ReceiveError::ValueMismatch(20))
        );
    }

    #[test]
    fn a_forced_start_delta_dirties_on_an_equal_value_and_a_plain_set_does_not() {
        let mut host = Host::new(
            &[ClassId::Entity, ClassId::Display],
            vec![(8, boxed(0i32)), (20, boxed(0.0f32))],
        );
        let mut synced = SyncedMut::new(&mut host, KEY).unwrap();
        let mut view = synced.view::<DisplayC>().unwrap();
        view.set_forced(
            DisplayC::DATA_TRANSFORMATION_INTERPOLATION_START_DELTA_TICKS_ID,
            0,
        );
        assert_eq!(view.set(DisplayC::DATA_WIDTH_ID, 0.0), Changed::Unchanged);
        assert_eq!(view.set(DisplayC::DATA_WIDTH_ID, -0.0), Changed::Changed);
        assert_eq!(
            view.set(DisplayC::DATA_WIDTH_ID, f32::NAN),
            Changed::Changed
        );
        assert_eq!(
            view.set(DisplayC::DATA_WIDTH_ID, f32::NAN),
            Changed::Unchanged
        );
        assert_eq!(host.on_set, [8, 20, 20]);
        assert!(!host.is_clean(8) && !host.is_clean(20));
    }

    fn conn(raw: u64) -> ConnIncarnation {
        ConnIncarnation::from_u64(raw).unwrap()
    }

    fn byte_entry(index: u8, value: i8) -> DataEntry {
        DataEntry {
            index,
            serializer: 0,
            value: Value::Byte(value),
        }
    }

    fn inputs(id: i32, position: [f64; 3], data: Vec<DataEntry>) -> Arc<PairingInputs> {
        Arc::new(PairingInputs {
            add: AddEntity {
                id,
                uuid: id as u128,
                kind: 100,
                position,
                velocity: [0.0; 3],
                pitch: 0,
                yaw: 0,
                head_yaw: 0,
                data: 0,
            },
            data: PairingSnapshot::new(data),
            attributes: Vec::new(),
            equipment: SmallVec::new(),
            passengers: SmallVec::new(),
            vehicle: None,
            leash_holder: None,
        })
    }

    fn row(id: u32) -> TrackedRow<u64> {
        TrackedRow {
            key: TrackKey::Entity(TrackTag { id }),
            seen_by: SeenBy::new(),
            last_sent: SentState::default(),
            clock: TrackClock::default(),
            delivery: Delivery::Trackers,
            pairing: PairingSnapshot::default(),
            last_section: 0,
        }
    }

    fn seen_by(row_id: u32, viewers: &[(ConnIncarnation, ViewerCaps)]) -> TrackedRow<u64> {
        let mut tracked = row(row_id);
        for &(conn, caps) in viewers {
            tracked.seen_by.insert(conn, caps);
        }
        tracked
    }

    struct Rig {
        order: TrackOrder<u64>,
        scope: ScopeSegment,
        stream: Vec<TrackOutput>,
        undo: Vec<TrackerUndo<u64>>,
    }

    impl Rig {
        fn new() -> Self {
            Self {
                order: TrackOrder::new(),
                scope: ScopeSegment::new(),
                stream: Vec::new(),
                undo: Vec::new(),
            }
        }

        fn view(&mut self) -> TrackingView<'_, u64> {
            TrackingView::scoped(
                &mut self.order,
                &mut self.scope,
                &mut self.stream,
                &mut self.undo,
            )
        }
    }

    fn pair_inputs(output: &TrackOutput) -> &Arc<PairingInputs> {
        match output {
            TrackOutput::Pair { inputs, .. } => inputs,
            other => panic!("expected a Pair, got {other:?}"),
        }
    }

    #[test]
    fn a_pair_delivers_admission_time_inputs_through_changes_crossings_and_removal() {
        let (first, mid, leaver) = (conn(1), conn(2), conn(3));
        let mut rig = Rig::new();
        let admitted = inputs(1, [1.0, 64.0, 1.0], vec![byte_entry(0, 0)]);
        let mut audience = Audience::single(first, ViewerCaps::SUNRISE);
        audience.push(leaver, ViewerCaps::VANILLA);
        let tracked = seen_by(
            1,
            &[(first, ViewerCaps::SUNRISE), (leaver, ViewerCaps::VANILLA)],
        );
        rig.view()
            .admit(tracked, audience.clone(), admitted.clone());
        assert!(
            rig.view()
                .set_pairing(1, PairingSnapshot::new(vec![byte_entry(0, 9)]))
        );
        assert!(rig.view().set_last_section(1, 42));
        assert!(!rig.view().set_last_section(1, 42));
        let at_move = inputs(1, [5.0, 64.0, 5.0], vec![byte_entry(0, 9)]);
        assert!(
            rig.view()
                .add_viewer(1, mid, ViewerCaps::SUNRISE, at_move.clone())
        );
        assert!(
            !rig.view()
                .add_viewer(1, mid, ViewerCaps::SUNRISE, at_move.clone())
        );
        assert!(rig.view().remove_viewer(1, leaver));
        assert!(rig.view().retire(1));
        assert!(!rig.view().retire(1));
        assert!(rig.order.is_empty() && rig.stream.is_empty());
        let out = rig.scope.outputs();
        assert_eq!(out.len(), 4);
        assert!(Arc::ptr_eq(pair_inputs(&out[0]), &admitted));
        assert_eq!(pair_inputs(&out[0]).add.position, [1.0, 64.0, 1.0]);
        assert_eq!(pair_inputs(&out[0]).data.as_slice(), [byte_entry(0, 0)]);
        assert_eq!(out[0].audience(), &audience);
        assert!(Arc::ptr_eq(pair_inputs(&out[1]), &at_move));
        assert_eq!(
            out[1].audience(),
            &Audience::single(mid, ViewerCaps::SUNRISE)
        );
        assert_eq!(
            out[2],
            TrackOutput::Unpair {
                id: 1,
                to: Audience::single(leaver, ViewerCaps::VANILLA)
            }
        );
        let TrackOutput::Unpair { id: 1, to } = &out[3] else {
            panic!("the last output unpairs")
        };
        assert_eq!(to.iter().map(|&(c, _)| c).collect::<Vec<_>>(), [first, mid]);
    }

    #[test]
    fn a_same_tick_pair_then_unpair_leaves_both_outputs_in_order() {
        let first = conn(1);
        let mut rig = Rig::new();
        let tracked = seen_by(7, &[(first, ViewerCaps::VANILLA)]);
        rig.view().admit(
            tracked,
            Audience::single(first, ViewerCaps::VANILLA),
            inputs(7, [0.0; 3], Vec::new()),
        );
        assert!(rig.view().retire(7));
        let out = rig.scope.outputs();
        assert!(matches!(out[0], TrackOutput::Pair { id: 7, .. }));
        assert_eq!(
            out[1],
            TrackOutput::Unpair {
                id: 7,
                to: Audience::single(first, ViewerCaps::VANILLA)
            }
        );
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn a_broadcast_before_and_after_a_pair_has_a_different_audience() {
        let (first, second) = (conn(1), conn(2));
        let mut rig = Rig::new();
        let tracked = seen_by(3, &[(first, ViewerCaps::VANILLA)]);
        let motion = || {
            Clientbound::SetEntityMotion(SetEntityMotion {
                id: 3,
                velocity: [0.0; 3],
            })
        };
        rig.view().admit(
            tracked,
            Audience::single(first, ViewerCaps::VANILLA),
            inputs(3, [0.0; 3], Vec::new()),
        );
        let before = rig.order.get(3).unwrap().seen_by.to_audience();
        rig.view().emit(TrackOutput::Broadcast {
            id: 3,
            to: before.clone(),
            packet: motion(),
        });
        assert!(rig.view().add_viewer(
            3,
            second,
            ViewerCaps::VANILLA,
            inputs(3, [0.0; 3], Vec::new())
        ));
        let after = rig.order.get(3).unwrap().seen_by.to_audience();
        rig.view().emit(TrackOutput::Broadcast {
            id: 3,
            to: after.clone(),
            packet: motion(),
        });
        let lens: Vec<usize> = rig
            .scope
            .outputs()
            .iter()
            .map(|o| o.audience().len())
            .collect();
        assert_eq!(lens, [1, 1, 1, 2]);
        assert_ne!(before, after);
    }

    #[test]
    fn a_replaced_connection_incarnation_is_never_in_the_final_audience() {
        let (old, new) = (conn(4), conn(5));
        assert!(ConnIncarnation::from_u64(0).is_none());
        assert_ne!(old, new);
        let mut rig = Rig::new();
        let tracked = seen_by(2, &[(old, ViewerCaps::SUNRISE)]);
        rig.view()
            .admit(tracked, Audience::new(), inputs(2, [0.0; 3], Vec::new()));
        assert!(rig.view().remove_viewer(2, old));
        assert!(rig.view().add_viewer(
            2,
            new,
            ViewerCaps::SUNRISE,
            inputs(2, [0.0; 3], Vec::new())
        ));
        assert!(!rig.order.get(2).unwrap().seen_by.contains(old));
        assert!(rig.view().retire(2));
        let out = rig.scope.outputs();
        assert_eq!(
            out[0],
            TrackOutput::Unpair {
                id: 2,
                to: Audience::single(old, ViewerCaps::SUNRISE)
            }
        );
        assert_eq!(
            out[2],
            TrackOutput::Unpair {
                id: 2,
                to: Audience::single(new, ViewerCaps::SUNRISE)
            }
        );
    }

    fn filled(count: u32) -> TrackOrder<u64> {
        let mut order = TrackOrder::<u64>::new();
        let mut stream = Vec::new();
        let mut view = TrackingView::unscoped(&mut order, &mut stream);
        for id in 1..=count {
            view.admit(
                row(id),
                Audience::new(),
                inputs(id as i32, [0.0; 3], Vec::new()),
            );
        }
        order
    }

    #[test]
    fn an_aborted_admission_restores_the_arrays_across_a_grow() {
        let mut order = filled(12);
        let before = order.clone();
        assert_eq!(order.map().table_len(), 16);
        let (mut scope, mut undo, mut stream) = (ScopeSegment::new(), Vec::new(), Vec::new());
        TrackingView::scoped(&mut order, &mut scope, &mut stream, &mut undo).admit(
            row(13),
            Audience::single(conn(1), ViewerCaps::VANILLA),
            inputs(13, [0.0; 3], Vec::new()),
        );
        assert_eq!((order.map().table_len(), scope.len()), (32, 1));
        order.unwind(&mut undo, 0);
        scope.truncate(0);
        assert_eq!(order, before);
        assert_eq!(order.map().table_len(), 16);
        assert!(scope.is_empty() && undo.is_empty() && stream.is_empty());
    }

    #[test]
    fn an_aborted_retirement_restores_the_arrays_across_a_shrink() {
        let mut order = filled(49);
        assert_eq!(order.map().table_len(), 128);
        let mut stream = Vec::new();
        for id in 1..=25 {
            assert!(TrackingView::unscoped(&mut order, &mut stream).retire(id));
        }
        assert_eq!((order.len(), order.map().table_len()), (24, 128));
        let before = order.clone();
        let (mut scope, mut undo) = (ScopeSegment::new(), Vec::new());
        assert!(TrackingView::scoped(&mut order, &mut scope, &mut stream, &mut undo).retire(26));
        assert_eq!((order.len(), order.map().table_len()), (23, 64));
        order.unwind(&mut undo, 0);
        assert_eq!(order, before);
        assert_eq!(order.map().table_len(), 128);
    }

    #[test]
    fn an_aborted_viewer_change_restores_the_viewer_set_and_pairing() {
        let (a, b) = (conn(1), conn(2));
        let mut order = TrackOrder::<u64>::new();
        let mut stream = Vec::new();
        TrackingView::unscoped(&mut order, &mut stream).admit(
            seen_by(1, &[(a, ViewerCaps::SUNRISE)]),
            Audience::new(),
            inputs(1, [0.0; 3], Vec::new()),
        );
        let before = order.clone();
        let (mut scope, mut undo) = (ScopeSegment::new(), Vec::new());
        {
            let mut view = TrackingView::scoped(&mut order, &mut scope, &mut stream, &mut undo);
            assert!(view.add_viewer(1, b, ViewerCaps::VANILLA, inputs(1, [0.0; 3], Vec::new())));
            assert!(view.remove_viewer(1, a));
            assert!(view.set_pairing(1, PairingSnapshot::new(vec![byte_entry(0, 1)])));
            assert!(view.set_last_section(1, 5));
            assert!(view.set_delivery(1, Delivery::TrackersAndSelf(b)));
            assert!(view.set_clock(
                1,
                TrackClock {
                    tick_count: 9,
                    ..TrackClock::default()
                }
            ));
            assert!(!view.set_last_section(99, 1));
        }
        assert_ne!(order, before);
        order.unwind(&mut undo, 0);
        assert_eq!(order, before);
    }

    fn mod_particle() -> Particle {
        Particle {
            id: -1,
            data: Some(ParticleData::Mod {
                name: "mod:spark".into(),
                options: Vec::new(),
            }),
        }
    }

    fn vanilla_particle() -> Particle {
        Particle { id: 5, data: None }
    }

    fn particle_entries() -> Vec<DataEntry> {
        vec![
            byte_entry(0, 1),
            DataEntry {
                index: 10,
                serializer: 16,
                value: Value::Particle(mod_particle()),
            },
            DataEntry {
                index: 11,
                serializer: 17,
                value: Value::Particles(Particles::from(vec![vanilla_particle(), mod_particle()])),
            },
        ]
    }

    #[test]
    fn a_sunrise_only_particle_splits_a_mixed_audience_into_two_projections() {
        let entries = particle_entries();
        assert!(data_needs_split(&entries));
        let vanilla = project_data_entries(&entries, ViewerCaps::VANILLA);
        assert_eq!(
            vanilla
                .iter()
                .map(|(index, _, _)| *index)
                .collect::<Vec<_>>(),
            [0, 11]
        );
        assert_eq!(
            vanilla[1].2,
            Value::Particles(Particles::from(vec![vanilla_particle()]))
        );
        let sunrise = project_data_entries(&entries, ViewerCaps::SUNRISE);
        assert_eq!(
            sunrise,
            entries.iter().map(DataEntry::to_wire).collect::<Vec<_>>()
        );
        let mut mixed = Audience::single(conn(1), ViewerCaps::SUNRISE);
        mixed.push(conn(2), ViewerCaps::VANILLA);
        assert!(mixed.has_mixed_caps());
        assert_eq!(
            mixed
                .iter()
                .map(|&(_, caps)| caps)
                .collect::<HashSet<_>>()
                .len(),
            2
        );
        let pair = TrackOutput::Pair {
            id: 1,
            to: mixed.clone(),
            inputs: inputs(1, [0.0; 3], entries.clone()),
        };
        let dirty = TrackOutput::DirtyData {
            id: 1,
            to: mixed,
            entries,
        };
        assert!(pair.needs_capability_split() && dirty.needs_capability_split());
    }

    #[test]
    fn without_a_sunrise_only_particle_one_encode_serves_every_viewer() {
        let entries = vec![
            byte_entry(0, 1),
            DataEntry {
                index: 11,
                serializer: 17,
                value: Value::Particles(Particles::from(vec![vanilla_particle()])),
            },
        ];
        assert!(!data_needs_split(&entries));
        assert_eq!(
            project_data_entries(&entries, ViewerCaps::VANILLA),
            project_data_entries(&entries, ViewerCaps::SUNRISE)
        );
        let mut mixed = Audience::single(conn(1), ViewerCaps::SUNRISE);
        mixed.push(conn(2), ViewerCaps::VANILLA);
        let pair = TrackOutput::Pair {
            id: 1,
            to: mixed,
            inputs: inputs(1, [0.0; 3], entries),
        };
        assert!(!pair.needs_capability_split());
    }

    #[test]
    fn an_attribute_only_change_sends_attributes_and_no_entity_data() {
        let mut rig = Rig::new();
        let viewer = conn(1);
        let snapshot = AttributeSnapshot {
            attribute: 3,
            base: 20.0,
            modifiers: Vec::new(),
        };
        rig.view().admit(
            seen_by(1, &[(viewer, ViewerCaps::VANILLA)]),
            Audience::new(),
            inputs(1, [0.0; 3], vec![byte_entry(0, 1)]),
        );
        let clean_before = rig.order.get(1).unwrap().pairing.clone();
        let to = rig.order.get(1).unwrap().seen_by.to_audience();
        rig.view().emit(TrackOutput::DirtyAttributes {
            id: 1,
            to,
            attributes: vec![snapshot.clone()],
        });
        let out = rig.scope.outputs();
        assert_eq!(out.len(), 1);
        assert!(
            matches!(&out[0], TrackOutput::DirtyAttributes { attributes, .. } if *attributes == [snapshot.clone()])
        );
        assert!(!out[0].needs_capability_split());
        assert_eq!(rig.order.get(1).unwrap().pairing, clean_before);
    }

    #[test]
    fn a_pairing_snapshot_in_flight_is_not_edited_by_the_next_refresh() {
        let mut current = PairingSnapshot::new(vec![byte_entry(0, 1)]);
        let in_flight = current.clone();
        current.refresh(|entries| entries.push(byte_entry(0, 2)));
        assert_eq!(in_flight.as_slice(), [byte_entry(0, 1)]);
        assert_eq!(current.as_slice(), [byte_entry(0, 2)]);
        current.refresh(|entries| entries.push(byte_entry(1, 3)));
        assert_eq!(current.as_slice(), [byte_entry(0, 2), byte_entry(1, 3)]);
    }

    #[test]
    fn a_sync_position_advance_lands_on_the_next_interval_and_requests_a_sync() {
        let mut clock = TrackClock {
            tick_count: 4,
            update_interval: 3,
            ..TrackClock::default()
        };
        assert!(!clock.interval_due());
        clock.advance_sync_position();
        assert_eq!(
            (clock.tick_count, clock.needs_sync, clock.interval_due()),
            (6, true, true)
        );
        assert!(LevelAtRest::assert_at_rest(0).is_some());
        assert!(LevelAtRest::assert_at_rest(1).is_none());
    }

    fn mix(key: u32) -> usize {
        let h = key.wrapping_mul(0x9E37_79B9);
        (h ^ (h >> 16)) as usize
    }

    fn array_size(expected: usize) -> usize {
        ((expected as f64 / 0.75).ceil() as usize)
            .max(2)
            .next_power_of_two()
    }

    fn max_fill(n: usize) -> usize {
        ((n as f64 * 0.75).ceil() as usize).min(n - 1)
    }

    struct Reference {
        key: Vec<u32>,
        size: usize,
        max_fill: usize,
    }

    impl Reference {
        fn new() -> Self {
            Self {
                key: vec![0; 16],
                size: 0,
                max_fill: 12,
            }
        }

        fn insert(&mut self, key: u32) {
            let mask = self.key.len() - 1;
            let mut pos = mix(key) & mask;
            while self.key[pos] != 0 {
                pos = (pos + 1) & mask;
            }
            self.key[pos] = key;
            let old = self.size;
            self.size += 1;
            if old >= self.max_fill {
                self.rehash(array_size(self.size + 1));
            }
        }

        fn rehash(&mut self, new_n: usize) {
            let mut next = vec![0; new_n];
            for i in (0..self.key.len()).rev() {
                let key = self.key[i];
                if key == 0 {
                    continue;
                }
                let mut pos = mix(key) & (new_n - 1);
                while next[pos] != 0 {
                    pos = (pos + 1) & (new_n - 1);
                }
                next[pos] = key;
            }
            self.key = next;
            self.max_fill = max_fill(new_n);
        }

        fn descending(&self) -> Vec<u32> {
            self.key.iter().rev().copied().filter(|&k| k != 0).collect()
        }
    }

    fn map_of(count: u32) -> TrackerMap<u32> {
        let mut map = TrackerMap::new();
        for key in 1..=count {
            assert_eq!(map.insert(key, key * 10), None);
        }
        map
    }

    #[test]
    fn the_tracker_map_grows_and_iterates_like_fastutil() {
        let mut map = TrackerMap::new();
        let mut reference = Reference::new();
        let mut sizes = Vec::new();
        for key in 1..=49u32 {
            map.insert(key, key * 10);
            reference.insert(key);
            assert_eq!(&map.raw_keys()[..map.table_len()], reference.key.as_slice());
            assert_eq!(map.keys().collect::<Vec<_>>(), reference.descending());
            if sizes.last() != Some(&map.table_len()) {
                sizes.push(map.table_len());
            }
        }
        assert_eq!(sizes, [16, 32, 64, 128]);
        assert_eq!(map_of(12).table_len(), 16);
        assert_eq!(map_of(13).table_len(), 32);
        assert_eq!(map.get(30), Some(&300));
        assert_eq!(map.insert(30, 1), Some(300));
    }

    #[test]
    fn the_tracker_map_shrinks_at_a_quarter_of_the_fill_and_never_below_its_start() {
        let mut map = map_of(49);
        for key in 1..=25 {
            assert_eq!(map.remove(key), Some(key * 10));
        }
        assert_eq!((map.len(), map.table_len()), (24, 128));
        assert_eq!(map.remove(26), Some(260));
        assert_eq!((map.len(), map.table_len()), (23, 64));
        for key in 27..=38 {
            map.remove(key);
        }
        assert_eq!((map.len(), map.table_len()), (11, 32));
        for key in 39..=44 {
            map.remove(key);
        }
        assert_eq!((map.len(), map.table_len()), (5, 16));
        assert_eq!(map.remove(45), Some(450));
        assert_eq!(map.table_len(), 16);
        let mut left: Vec<u32> = map.keys().collect();
        left.sort_unstable();
        assert_eq!(left, [46, 47, 48, 49]);
        assert!(left.iter().all(|&k| map.get(k) == Some(&(k * 10))));
    }

    fn colliding(home: usize, count: usize) -> Vec<u32> {
        (1u32..)
            .filter(|&key| mix(key) & 15 == home)
            .take(count)
            .collect()
    }

    #[test]
    fn a_removal_shifts_its_cluster_back_and_the_undo_returns_the_exact_slots() {
        let keys = colliding(3, 4);
        let mut map = TrackerMap::new();
        for &key in &keys {
            map.insert(key, key);
        }
        assert_eq!(&map.raw_keys()[3..7], keys.as_slice());
        assert_eq!(
            map.keys().collect::<Vec<_>>(),
            keys.iter().rev().copied().collect::<Vec<_>>()
        );
        let before = map.clone();
        let undo = map.remove_journaled(keys[0]).unwrap();
        assert!(matches!(&undo, TrackerMapUndo::Removed { shifts, .. } if !shifts.is_empty()));
        assert_eq!(&map.raw_keys()[3..7], [keys[1], keys[2], keys[3], 0]);
        assert_eq!(map.keys().collect::<Vec<_>>(), [keys[3], keys[2], keys[1]]);
        map.apply_undo(undo);
        assert_eq!(map, before);
    }

    #[test]
    fn journaled_inserts_and_removes_undo_across_grow_shrink_replace_and_null() {
        let mut map = map_of(12);
        let before = map.clone();
        let undo = map.insert_journaled(13, 130);
        assert!(matches!(undo, TrackerMapUndo::InsertedWithGrow { .. }));
        assert_eq!(map.table_len(), 32);
        map.apply_undo(undo);
        assert_eq!(map, before);
        let undo = map.insert_journaled(5, 999);
        assert_eq!(undo.replaced_value(), Some(&50));
        map.apply_undo(undo);
        assert_eq!(map, before);
        assert_eq!(map.remove_journaled(500), None);

        let mut small = map_of(3);
        let small_before = small.clone();
        let undo = small.insert_journaled(0, 7);
        assert!(matches!(undo, TrackerMapUndo::Inserted { key: 0, .. }));
        let null_held = small.clone();
        let removed = small.remove_journaled(0).unwrap();
        assert!(matches!(removed, TrackerMapUndo::RemovedNull { value: 7 }));
        small.apply_undo(removed);
        assert_eq!(small, null_held);
        small.apply_undo(undo);
        assert_eq!(small, small_before);

        let mut big = map_of(49);
        for key in 1..=25 {
            big.remove(key);
        }
        let snapshot = big.clone();
        let undo = big.remove_journaled(30).unwrap();
        assert!(matches!(undo, TrackerMapUndo::RemovedWithShrink { .. }));
        assert_eq!(undo.removed_value(), Some(&300));
        assert_eq!(big.table_len(), 64);
        big.apply_undo(undo);
        assert_eq!(big, snapshot);
        assert_eq!(big.table_len(), 128);
    }
}
