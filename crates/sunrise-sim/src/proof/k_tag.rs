//! PR-3 W2: the pure K-TAG authority, its live write borrow, the exact UTF-16 tag view and the record's body route.
#[cfg(test)]
mod tests {
    use crate::lan::player_record::{BodyGuard, PlayerBody};
    use crate::lan::{
        BodyCell, BodyRef, BodyState, HealthApply, PlayerBodies as _, PlayerEntity, TestSlab,
    };
    use crate::motion::PlayerMotion;
    use crate::store::tags::{
        BodyUndoTags, LiveTagsMut, MAX_ENTITY_TAGS, TagAuthority, TagSet, TagUndoSlot,
    };
    use sunrise_core::{geometry::Vec3, nbt::JavaString};

    fn js(text: &str) -> JavaString {
        JavaString::from(text)
    }

    fn order(set: &TagSet) -> Vec<String> {
        set.iter().map(JavaString::to_string_lossy).collect()
    }

    fn numbered(count: usize) -> Vec<JavaString> {
        (0..count).map(|i| js(&format!("t{i}"))).collect()
    }

    fn fillers() -> Vec<JavaString> {
        (0..11).map(|i| js(&format!("filler{i}"))).collect()
    }

    fn with_slot<R>(
        set: &mut TagSet,
        f: impl FnOnce(&mut LiveTagsMut<'_>) -> R,
    ) -> (R, Vec<BodyUndoTags>) {
        let mut taken = false;
        let mut saved = Vec::new();
        let mut sink = |undo: BodyUndoTags| saved.push(undo);
        let out = {
            let mut live = LiveTagsMut::new(set, Some(TagUndoSlot::new(&mut taken, &mut sink)));
            f(&mut live)
        };
        (out, saved)
    }

    fn grown_a_and_p() -> TagSet {
        let mut set = TagAuthority::load_fresh(["a", "p"].map(js));
        let fillers = fillers();
        let mut live = LiveTagsMut::new(&mut set, None);
        for filler in &fillers {
            assert!(live.add(filler.clone()));
        }
        for filler in &fillers {
            assert!(live.remove(filler));
        }
        set
    }

    #[test]
    fn load_fresh_inserts_in_nbt_order_with_no_cap_and_collapses_duplicates() {
        let loaded = TagAuthority::load_fresh(numbered(MAX_ENTITY_TAGS + 76));
        assert_eq!(loaded.len(), MAX_ENTITY_TAGS + 76);
        let twice = TagAuthority::load_fresh(["a", "p", "a"].map(js));
        assert_eq!(twice.len(), 2);
        assert_eq!(order(&twice), ["p", "a"]);
    }

    #[test]
    fn a_lone_surrogate_tag_stays_distinct_and_round_trips_through_save_order() {
        let set = TagAuthority::load_fresh([JavaString(vec![0xFFFD]), JavaString(vec![0xD800])]);
        assert_eq!(set.len(), 2);
        let view = TagAuthority::view(&set);
        let expected: [&[u16]; 2] = [&[0xD800], &[0xFFFD]];
        assert!(view.iter_utf16().eq(expected));
        assert!(view.contains_utf16(&[0xD800]) && view.contains_utf16(&[0xFFFD]));
        let saved = TagAuthority::encode_in_order(&set);
        assert_eq!(saved, [JavaString(vec![0xD800]), JavaString(vec![0xFFFD])]);
        assert_eq!(TagAuthority::load_fresh(saved), set);
        let lone = TagAuthority::load_fresh([JavaString(vec![0xD800])]);
        let lone_view = TagAuthority::view(&lone);
        assert!(!lone_view.contains("\u{fffd}") && !lone_view.contains_utf16(&[0xFFFD]));
    }

    #[test]
    fn respawn_copy_adds_in_traversal_order_and_truncates_at_the_cap() {
        let loaded = TagAuthority::load_fresh(numbered(MAX_ENTITY_TAGS + 76));
        let mut respawned = TagSet::default();
        TagAuthority::copy_by_add(&loaded, &mut respawned);
        assert_eq!(respawned.len(), MAX_ENTITY_TAGS);
        let mut expected = TagSet::default();
        expected.extend(loaded.iter().take(MAX_ENTITY_TAGS).cloned());
        assert_eq!(respawned, expected);
        assert!(
            loaded
                .iter()
                .skip(MAX_ENTITY_TAGS)
                .all(|tag| !respawned.contains(tag))
        );
    }

    #[test]
    fn a_tag_add_that_resized_the_set_rolls_back_to_the_exact_pre_frame_buckets() {
        let mut set = TagAuthority::load_fresh(["a", "p"].map(js));
        assert_eq!(order(&set), ["p", "a"]);
        let pre = set.clone();
        let fillers = fillers();
        let (_, mut saved) = with_slot(&mut set, |live| {
            for filler in &fillers {
                assert!(live.add(filler.clone()));
            }
            for filler in &fillers {
                assert!(live.remove(filler));
            }
        });
        assert_eq!(saved.len(), 1);
        assert_eq!(set.len(), 2);
        assert_eq!(order(&set), ["a", "p"]);
        assert_ne!(set, pre);
        let restored = saved.remove(0).0;
        assert_eq!(restored, pre);
        assert_eq!(order(&restored), ["p", "a"]);
    }

    #[test]
    fn a_refused_add_takes_no_snapshot_and_a_reload_ignores_the_cap() {
        let mut set = TagAuthority::load_fresh(numbered(MAX_ENTITY_TAGS));
        let pre = set.clone();
        let (refusals, saved) = with_slot(&mut set, |live| {
            let at_cap = live.add(js("overflow"));
            live.reload_in_place(numbered(MAX_ENTITY_TAGS + 76));
            (at_cap, live.add(js("overflow-after-reload")))
        });
        assert_eq!(refusals, (false, false));
        assert_eq!(set.len(), MAX_ENTITY_TAGS + 76);
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].0, pre);
    }

    #[test]
    fn two_borrows_in_one_frame_share_the_snapshot_flag() {
        let mut set = TagAuthority::load_fresh([js("x")]);
        let pre = set.clone();
        let mut taken = false;
        let mut saved = Vec::new();
        let mut sink = |undo: BodyUndoTags| saved.push(undo);
        {
            let slot = TagUndoSlot::new(&mut taken, &mut sink);
            assert!(LiveTagsMut::new(&mut set, Some(slot)).add(js("a")));
        }
        {
            let slot = TagUndoSlot::new(&mut taken, &mut sink);
            assert!(LiveTagsMut::new(&mut set, Some(slot)).add(js("b")));
        }
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].0, pre);
        assert_eq!(set.len(), 3);
    }

    #[test]
    fn the_view_compares_by_membership_and_iterates_in_set_traversal_order() {
        let fresh = TagAuthority::load_fresh(["a", "p"].map(js));
        let grown = grown_a_and_p();
        assert_ne!(fresh, grown);
        let (fresh_view, grown_view) = (TagAuthority::view(&fresh), TagAuthority::view(&grown));
        assert_eq!(fresh_view, grown_view);
        assert!(!fresh_view.iter_utf16().eq(grown_view.iter_utf16()));
        let mut live_set = fresh.clone();
        let mut live = LiveTagsMut::new(&mut live_set, None);
        assert!(live.add(js("z")));
        assert!(live.view().contains("z") && live.view().contains_utf16(&[0x7A]));
        let viewed: Vec<Vec<u16>> = live.view().iter_utf16().map(<[u16]>::to_vec).collect();
        let traversal: Vec<Vec<u16>> = live.set().iter().map(|tag| tag.0.clone()).collect();
        assert_eq!(viewed, traversal);
        assert_ne!(live.view(), fresh_view);
    }

    #[test]
    fn a_record_without_a_settled_body_takes_tag_and_food_writes_through_its_cell() {
        let mut state = BodyState::default();
        let mut heard = (20, 5.0);
        let mut cell = BodyCell::new(&mut state, &mut heard);
        {
            let mut tags = cell.tags_mut();
            assert!(tags.add(js("a")) && !tags.add(js("a")));
            for tag in numbered(MAX_ENTITY_TAGS - 1) {
                assert!(tags.add(tag));
            }
            assert!(!tags.add(js("overflow")));
        }
        assert!(cell.tags().contains("a") && cell.view().tags().contains_utf16(&[0x61]));
        assert!(!cell.tags().contains("overflow"));
        assert!(cell.tags_mut().remove(&js("a")));
        assert!(!cell.tags().contains("a"));
        cell.set_food_level(7);
        cell.set_saturation(2.0);
        cell.set_exhaustion(1.5);
        cell.edit_food(|food| food.add_exhaustion(0.5));
        let view = cell.view();
        assert_eq!(
            (view.food(), view.saturation(), view.exhaustion()),
            (7, 2.0, 2.0)
        );
        assert!(cell.motion().is_none() && !cell.pending());
        assert_eq!(heard, (7, 2.0));
        assert!(state.as_ref().is_none() && state.is_none() && state.entity().is_none());
    }

    #[test]
    #[ignore = "daily"]
    fn tag_writes_keep_one_authority_and_set_order_from_bodyless_through_staging_to_live() {
        let Some(v) = crate::test_fixtures::vanilla() else {
            eprintln!("skipped k_tag lifecycle: prepared resources unavailable");
            return;
        };
        let mut state = BodyState::default();
        let mut heard = (20, 5.0);
        let held_order;
        {
            let mut cell = BodyCell::new(&mut state, &mut heard);
            assert!(cell.tags_mut().add(js("a")));
            cell.install(|_| Box::new(PlayerMotion::new(&v.motion, Vec3::ZERO)));
            assert!(cell.pending() && cell.tags().contains("a"));
            assert!(cell.tags_mut().add(js("b")));
            let body = cell.state().staging_entity().expect("a staged body");
            assert!(body.cold().tags().is_empty());
            held_order = order(&TagAuthority::load_fresh(["a", "b"].map(js)));
            cell.settle(HealthApply::Always);
            assert!(!cell.pending() && cell.tags().contains("a") && cell.tags().contains("b"));
            let live = cell.state().entity().expect("a settled body");
            assert_eq!(order(live.cold().tags()), held_order);
            assert!(cell.tags_mut().add(js("c")) && cell.tags_mut().remove(&js("a")));
            assert!(!cell.tags().contains("a") && cell.tags().contains("c"));
            let live = cell.state().entity().expect("a settled body");
            assert!(
                live.cold().tags().contains(&js("c")) && !live.cold().tags().contains(&js("a"))
            );
        }
        let taken = state.take_live().expect("a settled body");
        assert!(state.entity().is_none());
        state.restore_taken(taken);
        assert!(
            state
                .entity()
                .is_some_and(|live| live.cold().tags().contains(&js("c")))
        );
        let wiped = Box::new(PlayerEntity::new(PlayerMotion::new(&v.motion, Vec3::ZERO)));
        let refused = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            state.restore_taken(wiped);
        }));
        assert!(refused.is_err(), "a live body is never replaced whole");
        assert!(
            state
                .entity()
                .is_some_and(|live| live.cold().tags().contains(&js("c")))
        );
        let mut slab = TestSlab::new();
        let (key, other) = (slab.alloc(), slab.alloc());
        slab.record_mut(key).expect("a fresh key is live").body = state;
        let player = PlayerBody {
            key,
            guard: BodyGuard::FIRST,
        };
        let foreign = PlayerBody {
            key: other,
            ..player
        };
        assert_eq!(
            slab.bind_player_body(player).map(|bound| bound.player()),
            Some(player)
        );
        assert!(
            slab.bind_player_body(foreign).is_none(),
            "a record with no settled body never lends the live one of another"
        );
        slab.record_mut(key).expect("live").body.clear();
        assert!(slab.bind_player_body(player).is_none());
        let left = BodyRef::new(&slab.record(key).expect("live").body).tags();
        assert!(left.contains("b") && left.contains("c") && !left.contains("a"));
    }
}
