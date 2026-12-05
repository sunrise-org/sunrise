//! P4 save routes and record plans, P5 ownership authority over fences, recovery and exact lineage.
#[cfg(test)]
mod tests {
    use crate::save::handoff::{
        ForwardRefusal, HandoffTransition, ObligationRefusal, OccurrenceOwner, ReceiptRefusal,
        SubmitRefusal,
    };
    use crate::save::ownership::{
        AssignmentToken, CommitId, DecideRefusal, Decision, FenceRefusal, FileFenceState,
        Generation, HeldOccurrence, IntentRefusal, Location, LogEntry, Obligations, OccPath,
        OccurrenceRef, OwnershipAuthority, PublishIntent, Receipt, RecordGen, SaveFile, Selected,
        Uuid,
    };
    use crate::store::codec::{
        Anchor, BranchId, Eligibility, NESTED_TOP, NodeOutcome, OccurrenceSelection, PlanRoot,
        PlanState, Provenance, RecordOrigin, RecordPlan, RefusalOutput, RetainedBranch, Revision,
        SavePurpose, SectionLedger, SiblingMark, TopEncode,
    };
    use smallvec::SmallVec;
    use std::collections::BTreeMap;
    use sunrise_core::nbt::{Compound, JavaString, Tag};
    use sunrise_core::position::ChunkPos;

    fn file(x: i32) -> SaveFile {
        SaveFile::Region {
            dimension: "minecraft:overworld".into(),
            region: [x, 0],
        }
    }

    fn uuid(n: i32) -> Uuid {
        [0, 0, 0, n]
    }

    fn gen_of(file: SaveFile, seq: u64) -> RecordGen {
        RecordGen { file, seq }
    }

    fn at(r#gen: &RecordGen, path: &[u16], root: Uuid) -> OccurrenceRef {
        OccurrenceRef {
            r#gen: r#gen.clone(),
            path: OccPath::from_slice(path),
            root_uuid: root,
        }
    }

    fn generation(tag: u8) -> Generation {
        Generation {
            at: Location::Absent,
            digest: [tag; 16],
            len: u32::from(tag),
        }
    }

    fn blank(id: CommitId, target: RecordGen) -> PublishIntent {
        PublishIntent {
            id,
            target,
            old: generation(1),
            prepared: generation(2),
            receives: SmallVec::new(),
            retires: SmallVec::new(),
            holds: SmallVec::new(),
        }
    }

    fn stage(
        auth: &mut OwnershipAuthority,
        target_file: &SaveFile,
        edit: impl FnOnce(&mut PublishIntent),
    ) -> Result<(CommitId, RecordGen), SubmitRefusal> {
        let id = auth.fresh_commit();
        auth.acquire_fence(target_file, id)
            .expect("the fence is free");
        let target = auth.reserve_target(target_file);
        let mut intent = blank(id, target.clone());
        edit(&mut intent);
        auth.submit(intent)?;
        Ok((id, target))
    }

    fn open_handoff(
        auth: &mut OwnershipAuthority,
        to: SaveFile,
    ) -> (
        OccurrenceRef,
        crate::save::ownership::HandoffGen,
        AssignmentToken,
    ) {
        let source = at(&gen_of(file(0), 0), &[0], uuid(7));
        let (handoff, assign) = auth.begin(source.clone(), SmallVec::from_slice(&[uuid(7)]), to);
        (source, handoff, assign)
    }

    #[test]
    fn inspect_encodes_a_mounted_occurrence_with_or_without_its_id() {
        for with_id in [true, false] {
            let route = SavePurpose::Inspect { with_id }.route();
            assert_eq!(
                route.select,
                OccurrenceSelection::RequestedLive { mounted: true }
            );
            assert_eq!(route.top, TopEncode::SaveWithoutId { with_id });
            assert_eq!(route.eligibility, Eligibility::AnyLive);
            assert!(!route.can_refuse());
            assert_eq!(route.refusal_output(), None);
        }
        for purpose in [SavePurpose::Transfer, SavePurpose::Clone] {
            let route = purpose.route();
            assert_eq!(
                route.select,
                OccurrenceSelection::RequestedLive { mounted: true }
            );
            assert_eq!(route.top, TopEncode::SaveWithoutId { with_id: false });
        }
    }

    #[test]
    fn structure_keeps_a_refused_row_as_an_empty_top_row() {
        let route = SavePurpose::Structure.route();
        assert_eq!(route.top, TopEncode::Save);
        assert_eq!(route.select, OccurrenceSelection::TypedBox);
        assert!(route.can_refuse());
        assert_eq!(route.on_refusal, RefusalOutput::EmptyTopRow);
        assert_eq!(route.refusal_output(), Some(RefusalOutput::EmptyTopRow));
        assert_eq!(
            SavePurpose::ChunkSave.route().refusal_output(),
            Some(RefusalOutput::Omit)
        );
        assert_eq!(
            SavePurpose::PlayerLogout.route().select,
            OccurrenceSelection::RootVehicle
        );
        assert_eq!(
            SavePurpose::PlayerLogout.route().eligibility,
            Eligibility::SolePlayerRoot
        );
    }

    #[test]
    fn nested_rows_use_save_as_passenger_under_every_route() {
        assert_eq!(NESTED_TOP, TopEncode::SaveAsPassenger);
        assert!(NESTED_TOP.can_refuse());
        assert_eq!(SavePurpose::ALL.len(), 7);
        for purpose in SavePurpose::ALL {
            let route = purpose.route();
            assert_eq!(route.purpose, purpose);
            assert_ne!(route.top, NESTED_TOP);
        }
    }

    fn branch(
        id: u64,
        anchor: Anchor<u32>,
        after: Option<SiblingMark<u32>>,
        ordinal: u16,
    ) -> RetainedBranch<u32> {
        let mut tag = Compound::new();
        tag.insert(
            JavaString::from("id"),
            Tag::String(JavaString::from("minecraft:zombie")),
        );
        let intake = Provenance {
            origin: RecordOrigin::Pending { rev: 1 },
            path: OccPath::from_slice(&[ordinal]),
        };
        RetainedBranch {
            id: BranchId(id),
            anchor,
            after,
            ordinal,
            tag,
            intake,
        }
    }

    #[test]
    fn retained_branches_keep_their_captured_order_through_sibling_marks() {
        let root = Anchor::Root {
            chunk: ChunkPos::new(3, -2),
            rank: 4,
        };
        let ledger = SectionLedger {
            roots: vec![
                branch(1, root, None, 0),
                branch(2, root, Some(SiblingMark::Branch(BranchId(1))), 1),
                branch(3, root, Some(SiblingMark::Live(77)), 2),
                branch(4, Anchor::Branch(BranchId(2)), None, 0),
            ],
        };
        let ordinals: Vec<u16> = ledger
            .roots
            .iter()
            .filter(|b| b.anchor == root)
            .map(|b| b.ordinal)
            .collect();
        assert_eq!(ordinals, [0, 1, 2]);
        let follows: Vec<Option<SiblingMark<u32>>> = ledger.roots.iter().map(|b| b.after).collect();
        assert_eq!(follows[0], None);
        assert_eq!(follows[1], Some(SiblingMark::Branch(BranchId(1))));
        assert_eq!(follows[2], Some(SiblingMark::Live(77)));
        assert_eq!(ledger.roots[3].anchor, Anchor::Branch(BranchId(2)));
        assert!(SectionLedger::<u32>::default().roots.is_empty());
        assert!(BranchId(1) < BranchId(2) && Revision(1) < Revision(2));
    }

    #[test]
    fn a_record_plan_keeps_root_order_and_fences_the_previous_generation() {
        let source = Provenance {
            origin: RecordOrigin::Region {
                chunk: ChunkPos::new(0, 0),
                rev: 5,
            },
            path: OccPath::new(),
        };
        let mut plan = RecordPlan::<u32> {
            source,
            revision: 5,
            roots: vec![
                PlanRoot {
                    uuid: uuid(1),
                    outcome: NodeOutcome::Accepted(10),
                },
                PlanRoot {
                    uuid: uuid(2),
                    outcome: NodeOutcome::Opaque {
                        branch: BranchId(1),
                    },
                },
                PlanRoot {
                    uuid: uuid(3),
                    outcome: NodeOutcome::Refused {
                        why: (),
                        branch: BranchId(2),
                    },
                },
            ],
            state: PlanState::Staged,
            target: None,
        };
        let uuids: Vec<Uuid> = plan.roots.iter().map(|r| r.uuid).collect();
        assert_eq!(uuids, [uuid(1), uuid(2), uuid(3)]);
        assert_eq!(plan.roots[0].outcome, NodeOutcome::Accepted(10));
        for (state, authoritative) in [
            (PlanState::Staged, false),
            (PlanState::Published, false),
            (PlanState::Committing(CommitId(9)), true),
            (PlanState::Durable(Revision(6)), false),
            (PlanState::Retired, false),
        ] {
            plan.state = state;
            assert_eq!(plan.previous_generation_authoritative(), authoritative);
        }
    }

    #[test]
    fn pinned_generations_stay_until_decided_and_recovery_is_repeatable() {
        let f = file(0);
        let mut before = OwnershipAuthority::new();
        let (id, target) = stage(&mut before, &f, |_| {}).unwrap();
        assert!(!before.may_cleanup(id));
        assert!(!before.may_cleanup(CommitId(999)));
        let log = before.take_log();
        assert_eq!(log.len(), 1);
        for _ in 0..2 {
            let mut reopened = OwnershipAuthority::new();
            for entry in &log {
                reopened.replay(entry).unwrap();
            }
            assert!(reopened.blocks_readers(&f));
            assert!(!reopened.may_cleanup(id));
            assert_eq!(
                reopened.publications().fence_state(&f),
                FileFenceState::Uncertain { commit: id }
            );
            assert_eq!(reopened.reconcile_order(), vec![id]);
            assert_eq!(
                reopened.select_install(id, Selected::Old).unwrap(),
                &generation(1)
            );
            assert_eq!(
                reopened.select_install(id, Selected::New).unwrap(),
                &generation(2)
            );
            assert!(!reopened.may_cleanup(id));
        }
        let mut reopened = OwnershipAuthority::new();
        for entry in &log {
            reopened.replay(entry).unwrap();
        }
        let kept = gen_of(f.clone(), target.seq);
        reopened
            .decide(id, Decision::RolledBack(kept.clone()))
            .unwrap();
        assert!(reopened.may_cleanup(id));
        assert!(!reopened.blocks_readers(&f));
        assert_eq!(
            reopened.publications().fence_state(&f),
            FileFenceState::Free
        );
        assert_eq!(
            reopened.publications().decision(id),
            Some(&Decision::RolledBack(kept))
        );
        assert!(reopened.select_install(id, Selected::Old).is_err());
        let mut full = log.clone();
        full.extend(reopened.take_log());
        let mut third = OwnershipAuthority::new();
        for entry in &full {
            third.replay(entry).unwrap();
        }
        assert!(third.may_cleanup(id) && !third.blocks_readers(&f));
        assert_eq!(third.publications().fence_state(&f), FileFenceState::Free);
    }

    #[test]
    fn a_failed_intent_force_stays_fenced_and_the_decided_sequence_fences_older_targets() {
        let mut auth = OwnershipAuthority::new();
        let f = file(0);
        let (first, t0) = stage(&mut auth, &f, |_| {}).unwrap();
        assert!(auth.mark_uncertain(first));
        assert_eq!(
            auth.publications().fence_state(&f),
            FileFenceState::Uncertain { commit: first }
        );
        assert!(auth.blocks_readers(&f));
        let other = auth.fresh_commit();
        assert_eq!(
            auth.acquire_fence(&f, other),
            Err(FenceRefusal::Uncertain { by: first })
        );
        assert_eq!(auth.supersession_fence(&t0), None);
        auth.decide(first, Decision::Durable(t0.clone())).unwrap();
        assert_eq!(auth.publications().fence_state(&f), FileFenceState::Free);
        assert!(!auth.blocks_readers(&f));
        assert_eq!(auth.supersession_fence(&t0), Some(t0.clone()));
        let (second, t1) = stage(&mut auth, &f, |_| {}).unwrap();
        assert_eq!(t1.seq, 1);
        auth.decide(second, Decision::Durable(t1.clone())).unwrap();
        let late = auth.fresh_commit();
        auth.acquire_fence(&f, late).unwrap();
        assert_eq!(
            auth.submit(blank(late, t0.clone())),
            Err(SubmitRefusal::Publication(IntentRefusal::StaleTarget {
                last_decided_seq: 1
            }))
        );
        assert_eq!(auth.supersession_fence(&t0), Some(t1.clone()));
        assert_eq!(auth.supersession_fence(&gen_of(f, 2)), None);
    }

    #[test]
    fn a_replayed_older_intent_cannot_decide_durable_after_a_newer_one() {
        let f = file(0);
        let (old, new) = (CommitId(1), CommitId(2));
        let mut auth = OwnershipAuthority::new();
        auth.replay(&LogEntry::Intent(blank(old, gen_of(f.clone(), 0))))
            .unwrap();
        auth.replay(&LogEntry::Intent(blank(new, gen_of(f.clone(), 1))))
            .unwrap();
        assert_eq!(auth.reconcile_order(), vec![old, new]);
        auth.decide(new, Decision::Durable(gen_of(f.clone(), 1)))
            .unwrap();
        assert_eq!(
            auth.decide(old, Decision::Durable(gen_of(f.clone(), 0))),
            Err(DecideRefusal::Superseded {
                last_decided_seq: 1
            })
        );
        assert!(auth.decide(old, Decision::RolledBack(gen_of(f, 1))).is_ok());
    }

    #[test]
    fn a_retarget_back_to_an_earlier_destination_mints_a_fresh_token() {
        let mut auth = OwnershipAuthority::new();
        let (source, handoff, first_b) = open_handoff(&mut auth, file(1));
        let (to_c, via_c) = auth.retarget(handoff, file(2)).unwrap();
        let (second_b, via_b) = auth.retarget(handoff, file(1)).unwrap();
        assert_eq!(
            (via_c, via_b),
            (HandoffTransition::Retargeted, HandoffTransition::Retargeted)
        );
        assert!(first_b != to_c && to_c != second_b && first_b != second_b);
        assert!(!auth.assignment_active(handoff, first_b));
        assert!(auth.assignment_active(handoff, second_b));
        let dest = at(&gen_of(file(1), 0), &[0], uuid(7));
        let stale = Receipt {
            handoff,
            assign: first_b,
            dest_occurrence: dest.clone(),
            subtree: [0; 16],
        };
        assert_eq!(
            auth.record_receipt(stale.clone()),
            Err(ReceiptRefusal::StaleAssignment { active: second_b })
        );
        let late = stale.clone();
        let refused = stage(&mut auth, &file(1), |intent| {
            let mut receipt = late.clone();
            receipt.dest_occurrence = at(&intent.target, &[0], uuid(7));
            intent.receives.push(receipt);
        });
        let Err(SubmitRefusal::Obligation(ObligationRefusal::Receipt(receipt, why))) = refused
        else {
            panic!("a stale first-B snapshot must be refused at submit");
        };
        assert_eq!(
            (receipt.assign, why),
            (
                first_b,
                ReceiptRefusal::StaleAssignment { active: second_b }
            )
        );
        let fresh = Receipt {
            assign: second_b,
            ..stale
        };
        assert_eq!(auth.record_receipt(fresh.clone()), Ok(()));
        assert_eq!(auth.owner_of_occurrence(&source), OccurrenceOwner::Stale);
        assert_eq!(auth.owner_of_occurrence(&dest), OccurrenceOwner::Durable);
        assert_eq!(auth.record_receipt(fresh), Err(ReceiptRefusal::NotOpen));
    }

    #[test]
    fn a_retarget_to_the_origin_collapses_to_a_cancellation() {
        let mut auth = OwnershipAuthority::new();
        let (_, handoff, first) = open_handoff(&mut auth, file(1));
        let (closing, transition) = auth.retarget(handoff, file(0)).unwrap();
        assert_eq!(transition, HandoffTransition::CancelledToSource);
        assert_ne!(closing, first);
        assert!(auth.retarget(handoff, file(2)).is_err());
    }

    #[test]
    fn an_independent_same_uuid_occurrence_in_an_untouched_level_is_unmanaged() {
        let mut auth = OwnershipAuthority::new();
        let (source, handoff, assign) = open_handoff(&mut auth, file(1));
        let untouched = at(&gen_of(file(9), 0), &[0], uuid(7));
        assert_eq!(source.root_uuid, untouched.root_uuid);
        assert_eq!(auth.owner_of_occurrence(&source), OccurrenceOwner::Durable);
        assert_eq!(
            auth.owner_of_occurrence(&untouched),
            OccurrenceOwner::Unmanaged
        );
        let (id, target) = stage(&mut auth, &file(1), |intent| {
            let occurrence = at(&intent.target, &[0], uuid(7));
            intent.holds.push(HeldOccurrence {
                handoff,
                assign,
                occurrence,
            });
        })
        .unwrap();
        let held = at(&target, &[0], uuid(7));
        auth.decide(id, Decision::Durable(target)).unwrap();
        assert_eq!(
            auth.owner_of_occurrence(&held),
            OccurrenceOwner::Pending {
                handoff,
                assign,
                dest: file(1)
            }
        );
        assert_eq!(
            auth.owner_of_occurrence(&untouched),
            OccurrenceOwner::Unmanaged
        );
        assert_eq!(auth.owner_of_occurrence(&source), OccurrenceOwner::Durable);
    }

    #[test]
    fn a_superseding_write_moves_the_held_occurrence_to_its_new_path() {
        let mut auth = OwnershipAuthority::new();
        let (source, handoff, assign) = open_handoff(&mut auth, file(1));
        let first_target = auth.reserve_target(&file(1));
        let second_target = auth.reserve_target(&file(1));
        let old = at(&first_target, &[0], uuid(7));
        let new = at(&second_target, &[1], uuid(7));
        let cancelled = Obligations {
            receives: SmallVec::new(),
            retires: SmallVec::from_vec(vec![(handoff, assign, source.clone())]),
            holds: SmallVec::from_vec(vec![HeldOccurrence {
                handoff,
                assign,
                occurrence: old.clone(),
            }]),
        };
        let remap = BTreeMap::from([(old.clone(), new.clone())]);
        let mut into = Obligations::default();
        auth.forward_supersession(cancelled.clone(), &mut into, &remap)
            .unwrap();
        auth.forward_supersession(cancelled.clone(), &mut into, &remap)
            .unwrap();
        assert_eq!(into.holds.len(), 1);
        assert_eq!(
            into.holds[0],
            HeldOccurrence {
                handoff,
                assign,
                occurrence: new.clone()
            }
        );
        assert_eq!(into.retires, cancelled.retires);
        assert_eq!(
            auth.forward_supersession(
                cancelled.clone(),
                &mut Obligations::default(),
                &BTreeMap::new()
            ),
            Err(ForwardRefusal::MissingRemap(old.clone()))
        );
        let id = auth.fresh_commit();
        auth.acquire_fence(&file(1), id).unwrap();
        let mut intent = blank(id, second_target.clone());
        intent.holds = into.holds.clone();
        auth.submit(intent).unwrap();
        let effects = auth.decide(id, Decision::Durable(second_target)).unwrap();
        assert_eq!(effects.held, into.holds.to_vec());
        assert_eq!(
            auth.trees().handoff(handoff).unwrap().dest_occ,
            Some(new.clone())
        );
        assert_eq!(
            auth.owner_of_occurrence(&new),
            OccurrenceOwner::Pending {
                handoff,
                assign,
                dest: file(1)
            }
        );
        assert_eq!(auth.owner_of_occurrence(&old), OccurrenceOwner::Unmanaged);
        assert_eq!(auth.owner_of_occurrence(&source), OccurrenceOwner::Durable);
    }

    #[test]
    fn a_durable_first_write_goes_stale_when_the_second_moves_the_occurrence() {
        let mut auth = OwnershipAuthority::new();
        let (_, handoff, assign) = open_handoff(&mut auth, file(1));
        let hold_at = |path: &'static [u16]| {
            move |intent: &mut PublishIntent| {
                let occurrence = at(&intent.target, path, uuid(7));
                intent.holds.push(HeldOccurrence {
                    handoff,
                    assign,
                    occurrence,
                });
            }
        };
        let (first, t1) = stage(&mut auth, &file(1), hold_at(&[0])).unwrap();
        auth.decide(first, Decision::Durable(t1.clone())).unwrap();
        let (second, t2) = stage(&mut auth, &file(1), hold_at(&[1])).unwrap();
        auth.decide(second, Decision::Durable(t2.clone())).unwrap();
        let (one, two) = (at(&t1, &[0], uuid(7)), at(&t2, &[1], uuid(7)));
        assert_eq!(auth.owner_of_occurrence(&one), OccurrenceOwner::Stale);
        assert_eq!(
            auth.owner_of_occurrence(&two),
            OccurrenceOwner::Pending {
                handoff,
                assign,
                dest: file(1)
            }
        );
        assert_eq!(auth.trees().handoff(handoff).unwrap().dest_occ, Some(two));
    }
}
