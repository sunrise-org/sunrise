use super::*;
use sunrise_mod_runtime::attachments::{AttachmentType, Holder};

static VALUE: AttachmentType<i32> = AttachmentType {
    namespace: "lease_test",
    name: "value",
    default: || 0,
    codec: None,
    copy_on_death: false,
    sync_codec: None,
};

const P: Pos = (1, 64, 1);
const Q: Pos = (17, 64, 1);
fn chest(size: usize) -> BlockEntity {
    BlockEntity::Chest(vec![None; size])
}
fn level() -> BlockEntities {
    let mut entities = BlockEntities::default();
    entities.set_states(vec![Ticking::Yes, Ticking::Idle]);
    entities
}

#[test]
fn retired_leases_never_restore_removed_or_unloaded_instances() {
    let retirements: [fn(&mut BlockEntities); 4] = [
        |b| {
            b.remove(&P);
        },
        |b| b.unload(|p| *p == P),
        BlockEntities::clear,
        |b| {
            b.tickers(|_| 0);
        },
    ];
    for retire in retirements {
        let mut entities = level();
        entities.insert(P, chest(1));
        VALUE
            .set(entities.attachments_mut(P).unwrap(), Holder::Level, 7)
            .unwrap();
        let slots = entities.tickers(|_| 0);
        let (mut lease, taken) = entities.take(&P).unwrap();
        assert!(entities.rekey(&P, &mut lease));
        retire(&mut entities);
        assert!(!entities.rekey(&P, &mut lease));
        assert!(!entities.put(lease, taken));
        assert!(entities.get(&P).is_none());
        assert!(entities.attachments_mut(P).is_none());
        assert!(entities.attachments(P).is_none());
        assert!(!entities.is_live(slots[0]));
        assert!(entities.tickers(|_| 0).is_empty());
    }
}

#[test]
fn replacement_taken_before_old_put_rejects_aba_without_changing_tick_order() {
    let replacements: [fn(&mut BlockEntities); 3] = [
        |b| {
            b.insert(P, chest(2));
        },
        |b| b.load_chunk(vec![(P, chest(2))]),
        |b| {
            b.get_or_insert_with(P, || chest(2));
        },
    ];
    for replace in replacements {
        let mut entities = level();
        entities.insert(P, BlockEntity::Mod(Box::default()));
        entities.insert(Q, chest(3));
        let before = entities.tickers(|_| 0);
        assert_eq!(before.iter().map(|(p, _)| *p).collect::<Vec<_>>(), [P, Q]);
        let (old_lease, old) = entities.take(&P).unwrap();
        replace(&mut entities);
        VALUE
            .set(entities.attachments_mut(P).unwrap(), Holder::Level, 9)
            .unwrap();
        assert!(entities.mods_near(0.0, 0.0, 64.0).next().is_none());
        assert!(!entities.put(old_lease, old));
        assert!(matches!(entities.get(&P), Some(BlockEntity::Chest(items)) if items.len() == 2));
        let (mut old_lease, old) = entities.take(&P).unwrap();
        replace(&mut entities);
        VALUE
            .set(entities.attachments_mut(P).unwrap(), Holder::Level, 9)
            .unwrap();
        assert!(!entities.rekey(&P, &mut old_lease));
        let (new_lease, new) = entities.take(&P).unwrap();
        assert!(!entities.put(old_lease, old));
        assert!(entities.get(&P).is_none());
        assert!(entities.put(new_lease, new));
        assert_eq!(
            VALUE.get(entities.attachments_mut(P).unwrap(), Holder::Level),
            Ok(9)
        );
        assert!(matches!(entities.get(&P), Some(BlockEntity::Chest(items)) if items.len() == 2));
        assert_eq!(*entities.tickers(|_| 0), *before);
        let (lease, entity) = entities.take(&P).unwrap();
        assert!(entities.put(lease, entity));
        assert_eq!(*entities.tickers(|_| 0), *before);
    }
}

#[test]
fn a_loaded_replacement_can_stop_ticking_without_restoring_the_taken_instance() {
    let mut entities = level();
    entities.insert(P, chest(1));
    entities.insert(Q, chest(3));
    let before = entities.tickers(|_| 0);
    let (lease, entity) = entities.take(&P).unwrap();
    entities.load_chunk(vec![(P, chest(2))]);
    let after = entities.tickers(|p| u32::from(p == P));
    assert_eq!(*after, [before[1]]);
    assert!(!entities.put(lease, entity));
    assert!(matches!(entities.get(&P), Some(BlockEntity::Chest(items)) if items.len() == 2));
}

#[test]
fn remote_column_retirement_revokes_taken_instances_including_omitted_replacements() {
    for replacement in [false, true] {
        let mut entities = level();
        entities.insert(P, chest(1));
        entities.insert(Q, chest(2));
        let (lease, entity) = entities.take(&P).unwrap();
        entities.unload(|p| chunk_of(*p) == (0, 0));
        if replacement {
            entities.insert((2, 64, 1), chest(3));
        }
        assert!(!entities.put(lease, entity));
        assert!(entities.get(&P).is_none());
        assert!(matches!(entities.get(&Q), Some(BlockEntity::Chest(items)) if items.len() == 2));
    }
}

#[test]
fn a_lease_from_another_store_cannot_consume_the_current_lease() {
    let mut first = level();
    let mut second = level();
    first.insert(P, chest(1));
    second.insert(P, chest(2));
    let (mut foreign, old) = first.take(&P).unwrap();
    let (current, new) = second.take(&P).unwrap();
    assert!(!second.rekey(&P, &mut foreign));
    assert!(!second.put(foreign, old));
    assert!(second.put(current, new));
    assert!(matches!(second.get(&P), Some(BlockEntity::Chest(items)) if items.len() == 2));
}

#[test]
fn restoring_a_taken_lease_after_aborted_removal_accepts_the_original_put() {
    let mut entities = level();
    entities.insert(P, BlockEntity::Mod(Box::default()));
    VALUE
        .set(entities.attachments_mut(P).unwrap(), Holder::Level, 7)
        .unwrap();
    entities.defer_retirement();
    let (lease, taken) = entities.take(&P).unwrap();
    let snapshot = entities.taken_lease_snapshot(&P).unwrap();
    let generation = entities.generation(&P);
    let attachments = entities.attachments(P).cloned();

    entities.remove(&P);
    entities.insert(P, chest(2));
    assert_ne!(entities.generation(&P), generation);
    assert!(entities.mods_near(0.0, 0.0, 64.0).next().is_none());

    entities.remove(&P);
    entities.restore_taken_lease(P, snapshot);
    entities.put_back_attachments(P, generation, attachments);
    entities.publish_retirement();

    assert_eq!(entities.generation(&P), generation);
    assert_eq!(entities.mods_near(0.0, 0.0, 64.0).next(), Some(&P));
    assert!(entities.put(lease, taken));
    assert_eq!(entities.in_chunk((0, 0)).next(), Some(&P));
    assert_eq!(
        VALUE.get(entities.attachments_mut(P).unwrap(), Holder::Level),
        Ok(7)
    );
    assert!(matches!(entities.get(&P), Some(BlockEntity::Mod(_))));
}

/// 24 in one chunk fill its map as far as it goes before it grows.
fn crowded() -> (BlockEntities, Vec<Pos>) {
    let mut entities = level();
    for i in 0..24 {
        entities.insert((i * 7 % 16, 60 + i, i * 5 % 16), chest(1));
    }
    let order = listed(&entities);
    (entities, order)
}

fn listed(entities: &BlockEntities) -> Vec<Pos> {
    entities.in_chunk((0, 0)).copied().collect()
}

#[test]
fn an_abort_gives_a_chunk_its_order_back() {
    let (_, order) = crowded();
    let mut moved = 0;
    for &pos in &order {
        // Away and back for good, it can land in another slot.
        let (mut entities, _) = crowded();
        let old = entities.remove(&pos).unwrap();
        entities.insert(pos, old);
        moved += usize::from(listed(&entities) != order);

        // Removed in a nested transaction, whose abort restores it.
        let (mut entities, _) = crowded();
        entities.defer_retirement();
        let outer = entities.retirement_mark();
        let first = entities.remove(&order[0]).unwrap();
        entities.insert(order[0], first);
        let before = listed(&entities);
        let inner = entities.retirement_mark();
        let old = entities.remove(&pos).unwrap();
        entities.insert((0, 0, 0), chest(1));
        entities.remove_without_retirement(&(0, 0, 0));
        entities.insert(pos, old);
        entities.rewind_columns(inner);
        assert_eq!(listed(&entities), before);
        entities.rewind_columns(outer);
        assert_eq!(listed(&entities), order);

        // The same while its owner holds it.
        let (mut entities, _) = crowded();
        entities.defer_retirement();
        let mark = entities.retirement_mark();
        let (lease, taken) = entities.take(&pos).unwrap();
        let snapshot = entities.taken_lease_snapshot(&pos).unwrap();
        entities.remove(&pos);
        entities.restore_taken_lease(pos, snapshot);
        entities.rewind_columns(mark);
        assert!(entities.put(lease, taken));
        assert_eq!(listed(&entities), order);
        entities.publish_retirement();

        // Another came for good meanwhile: nothing is lost.
        let (mut entities, _) = crowded();
        entities.defer_retirement();
        let mark = entities.retirement_mark();
        entities.insert((0, 0, 0), chest(1));
        entities.rewind_columns(mark);
        assert_eq!(listed(&entities).len(), 25);
    }
    assert!(moved > 0, "no position of these can move");
}

/// The save lists a chunk by its map: whatever comes and goes, that holds all there is.
#[test]
fn every_block_entity_is_in_its_chunks_map() {
    let mut entities = level();
    let mut leases = Vec::new();
    let mut seed = 1u32;
    let mut next = |bound: u32| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (seed >> 16) % bound
    };
    for _ in 0..4000 {
        let pos = (next(24) as i32, 64, next(2) as i32);
        match next(9) {
            0 | 1 => drop(entities.insert(pos, chest(1))),
            2 => drop(entities.replace(pos, BlockEntity::Mod(Box::default()))),
            3 => drop(entities.remove(&pos)),
            4 => drop(entities.get_or_insert_with(pos, || chest(1))),
            5 => leases.extend(entities.take(&pos)),
            6 => {
                if let Some((lease, entity)) = leases.pop() {
                    entities.put(lease, entity);
                }
            }
            7 if !entities.contains_key(&pos) => {
                if let Some(snapshot) = entities.taken_lease_snapshot(&pos) {
                    entities.remove(&pos);
                    entities.restore_taken_lease(pos, snapshot);
                }
            }
            _ if next(40) == 0 => entities.unload_column((0, 0)),
            _ => {}
        }
        let all: Vec<_> = [(0, 0), (1, 0)]
            .into_iter()
            .flat_map(|chunk| entities.in_chunk(chunk))
            .collect();
        assert!(entities.keys().all(|pos| all.contains(&pos)));
        let out = all.iter().filter(|pos| entities.taken_type(pos).is_some());
        assert_eq!(all.len(), entities.len() + out.count());
    }
}
