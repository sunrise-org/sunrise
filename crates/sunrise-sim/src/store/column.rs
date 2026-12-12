use std::cmp::Ordering;

use crate::lan::player_record::PlayerBody;

use super::{
    barrier::{BarrierActive, StoreBarrier},
    key::{EntityKey, Occupant},
    occupant::{ClientOccupant, ServerOccupant},
    riding::RideAddress,
};

const NOT_DENSE: u32 = u32::MAX;

pub trait OccupantKey: Occupant + RideAddress {
    fn entity_key(self) -> Option<EntityKey>;
    fn from_entity_key(key: EntityKey) -> Self;
    fn as_server_occupant(self) -> Option<ServerOccupant>;
    fn player_body(self) -> Option<PlayerBody>;
}

impl OccupantKey for EntityKey {
    #[inline]
    fn entity_key(self) -> Option<EntityKey> {
        Some(self)
    }

    #[inline]
    fn from_entity_key(key: EntityKey) -> Self {
        key
    }

    #[inline]
    fn as_server_occupant(self) -> Option<ServerOccupant> {
        None
    }

    #[inline]
    fn player_body(self) -> Option<PlayerBody> {
        None
    }
}

impl OccupantKey for ClientOccupant {
    #[inline]
    fn entity_key(self) -> Option<EntityKey> {
        Some(self.key())
    }

    #[inline]
    fn from_entity_key(key: EntityKey) -> Self {
        Self(key)
    }

    #[inline]
    fn as_server_occupant(self) -> Option<ServerOccupant> {
        None
    }

    #[inline]
    fn player_body(self) -> Option<PlayerBody> {
        None
    }
}

impl OccupantKey for ServerOccupant {
    #[inline]
    fn entity_key(self) -> Option<EntityKey> {
        ServerOccupant::entity_key(self)
    }

    #[inline]
    fn from_entity_key(key: EntityKey) -> Self {
        Self::Entity(key)
    }

    #[inline]
    fn as_server_occupant(self) -> Option<ServerOccupant> {
        Some(self)
    }

    #[inline]
    fn player_body(self) -> Option<PlayerBody> {
        ServerOccupant::player(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SparseState {
    Vacant,
    Occupied(u32),
    PendingFree,
}

#[derive(Clone, Copy, Debug)]
struct SparseSlot {
    r#gen: u32,
    state: SparseState,
}

#[derive(Clone, Debug)]
pub struct Column<T> {
    sparse: Vec<SparseSlot>,
    values: Vec<T>,
    dense_keys: Vec<EntityKey>,
    free_list: Vec<u32>,
    pending_free: Vec<u32>,
    len: usize,
}

impl<T> Default for Column<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Column<T> {
    pub const fn new() -> Self {
        Self {
            sparse: Vec::new(),
            values: Vec::new(),
            dense_keys: Vec::new(),
            free_list: Vec::new(),
            pending_free: Vec::new(),
            len: 0,
        }
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            sparse: Vec::with_capacity(capacity),
            values: Vec::with_capacity(capacity),
            dense_keys: Vec::with_capacity(capacity),
            free_list: Vec::new(),
            pending_free: Vec::new(),
            len: 0,
        }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn slot_count(&self) -> usize {
        self.sparse.len()
    }

    #[inline]
    pub fn pending_free_len(&self) -> usize {
        self.pending_free.len()
    }

    #[inline]
    pub fn values(&self) -> &[T] {
        &self.values
    }

    #[inline]
    pub fn values_mut(&mut self) -> &mut [T] {
        &mut self.values
    }

    pub fn alloc(&mut self, value: T) -> EntityKey {
        let dense_idx = u32::try_from(self.values.len()).expect("Column dense index overflow");
        if let Some(slot_idx) = self.free_list.pop() {
            let slot = &mut self.sparse[slot_idx as usize];
            debug_assert_eq!(slot.state, SparseState::Vacant);
            let key = EntityKey::from_parts(slot_idx, slot.r#gen);
            slot.state = SparseState::Occupied(dense_idx);
            self.values.push(value);
            self.dense_keys.push(key);
            self.len += 1;
            return key;
        }
        let slot_idx = u32::try_from(self.sparse.len()).expect("Column slot index overflow");
        let r#gen = 1;
        let key = EntityKey::from_parts(slot_idx, r#gen);
        self.sparse.push(SparseSlot {
            r#gen,
            state: SparseState::Occupied(dense_idx),
        });
        self.values.push(value);
        self.dense_keys.push(key);
        self.len += 1;
        key
    }

    #[inline]
    fn dense_index(&self, key: EntityKey) -> Option<usize> {
        let slot = self.sparse.get(key.slot() as usize)?;
        if slot.r#gen != key.r#gen() {
            return None;
        }
        match slot.state {
            SparseState::Occupied(dense_idx) => Some(dense_idx as usize),
            SparseState::Vacant | SparseState::PendingFree => None,
        }
    }

    #[inline]
    pub fn contains(&self, key: EntityKey) -> bool {
        self.dense_index(key).is_some()
    }

    #[inline]
    pub fn get(&self, key: EntityKey) -> Option<&T> {
        let dense_idx = self.dense_index(key)?;
        self.values.get(dense_idx)
    }

    #[inline]
    pub fn get_mut(&mut self, key: EntityKey) -> Option<&mut T> {
        let dense_idx = self.dense_index(key)?;
        self.values.get_mut(dense_idx)
    }

    pub fn get_pair_mut(&mut self, a: EntityKey, b: EntityKey) -> Option<(&mut T, &mut T)> {
        if a.slot() == b.slot() {
            return None;
        }
        let da = self.dense_index(a)?;
        let db = self.dense_index(b)?;
        match da.cmp(&db) {
            Ordering::Less => {
                let (left, right) = self.values.split_at_mut(db);
                Some((&mut left[da], &mut right[0]))
            }
            Ordering::Greater => {
                let (left, right) = self.values.split_at_mut(da);
                Some((&mut right[0], &mut left[db]))
            }
            Ordering::Equal => None,
        }
    }

    pub fn remove(&mut self, key: EntityKey, barrier: &StoreBarrier) -> Option<T> {
        let idx = key.slot() as usize;
        let slot = self.sparse.get(idx)?;
        if slot.r#gen != key.r#gen() {
            return None;
        }
        let SparseState::Occupied(dense_idx) = slot.state else {
            return None;
        };
        let pos = dense_idx as usize;
        let removed = self.values.swap_remove(pos);
        self.dense_keys.swap_remove(pos);
        if pos < self.dense_keys.len() {
            let moved_key = self.dense_keys[pos];
            self.sparse[moved_key.slot() as usize].state = SparseState::Occupied(dense_idx);
        }
        let can_compact = barrier.can_compact();
        let slot = &mut self.sparse[idx];
        slot.state = if can_compact {
            SparseState::Vacant
        } else {
            SparseState::PendingFree
        };
        self.len -= 1;
        if can_compact {
            if let Some(next_gen) = slot.r#gen.checked_add(1) {
                slot.r#gen = next_gen;
                self.free_list.push(key.slot());
            }
        } else {
            self.pending_free.push(key.slot());
        }
        Some(removed)
    }

    pub fn restore(&mut self, key: EntityKey, value: T) -> bool {
        let Some(slot) = self.sparse.get_mut(key.slot() as usize) else {
            return false;
        };
        if slot.r#gen != key.r#gen() || slot.state != SparseState::PendingFree {
            return false;
        }
        let dense_idx = u32::try_from(self.values.len()).expect("Column dense index overflow");
        slot.state = SparseState::Occupied(dense_idx);
        self.values.push(value);
        self.dense_keys.push(key);
        self.len += 1;
        true
    }

    #[inline]
    pub fn needs_compact(&self) -> bool {
        !self.pending_free.is_empty()
    }

    pub fn compact(&mut self, barrier: &StoreBarrier) -> Result<usize, BarrierActive> {
        barrier.check_compact()?;
        if !self.needs_compact() {
            return Ok(0);
        }
        let mut reclaimed = 0;
        for slot_idx in self.pending_free.drain(..) {
            let slot = &mut self.sparse[slot_idx as usize];
            if slot.state == SparseState::PendingFree {
                slot.state = SparseState::Vacant;
                if let Some(next_gen) = slot.r#gen.checked_add(1) {
                    slot.r#gen = next_gen;
                    self.free_list.push(slot_idx);
                }
                reclaimed += 1;
            }
        }
        Ok(reclaimed)
    }

    pub fn slot_gen(&self, slot: u32) -> Option<u32> {
        self.sparse.get(slot as usize).map(|s| s.r#gen)
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = (EntityKey, &T)> {
        self.dense_keys.iter().copied().zip(self.values.iter())
    }

    pub fn iter_mut(&mut self) -> impl ExactSizeIterator<Item = (EntityKey, &mut T)> {
        self.dense_keys.iter().copied().zip(self.values.iter_mut())
    }

    pub fn keys(&self) -> impl ExactSizeIterator<Item = EntityKey> + '_ {
        self.dense_keys.iter().copied()
    }
}

#[derive(Clone, Debug)]
pub struct SlotColumn<T> {
    sparse_dense: Vec<u32>,
    sparse_gen: Vec<u32>,
    values: Vec<T>,
    dense_keys: Vec<EntityKey>,
    len: usize,
}

impl<T> Default for SlotColumn<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> SlotColumn<T> {
    pub const fn new() -> Self {
        Self {
            sparse_dense: Vec::new(),
            sparse_gen: Vec::new(),
            values: Vec::new(),
            dense_keys: Vec::new(),
            len: 0,
        }
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            sparse_dense: Vec::with_capacity(capacity),
            sparse_gen: Vec::with_capacity(capacity),
            values: Vec::with_capacity(capacity),
            dense_keys: Vec::with_capacity(capacity),
            len: 0,
        }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn slot_capacity(&self) -> usize {
        self.sparse_dense.len()
    }

    #[inline]
    fn dense_index(&self, key: EntityKey) -> Option<usize> {
        let idx = key.slot() as usize;
        if self.sparse_gen.get(idx) != Some(&key.r#gen()) {
            return None;
        }
        let &dense = self.sparse_dense.get(idx)?;
        (dense != NOT_DENSE).then_some(dense as usize)
    }

    pub fn insert(&mut self, key: EntityKey, value: T) -> Option<T> {
        let idx = key.slot() as usize;
        if idx >= self.sparse_dense.len() {
            self.sparse_dense.resize(idx + 1, NOT_DENSE);
            self.sparse_gen.resize(idx + 1, 0);
        }
        let existing_dense = self.sparse_dense[idx];
        if existing_dense != NOT_DENSE {
            let pos = existing_dense as usize;
            let prev_same_gen = self.sparse_gen[idx] == key.r#gen();
            self.sparse_gen[idx] = key.r#gen();
            self.dense_keys[pos] = key;
            let prev = std::mem::replace(&mut self.values[pos], value);
            if prev_same_gen { Some(prev) } else { None }
        } else {
            let dense_idx =
                u32::try_from(self.values.len()).expect("SlotColumn dense index overflow");
            self.sparse_dense[idx] = dense_idx;
            self.sparse_gen[idx] = key.r#gen();
            self.values.push(value);
            self.dense_keys.push(key);
            self.len += 1;
            None
        }
    }

    #[inline]
    pub fn contains(&self, key: EntityKey) -> bool {
        self.dense_index(key).is_some()
    }

    #[inline]
    pub fn get(&self, key: EntityKey) -> Option<&T> {
        let pos = self.dense_index(key)?;
        self.values.get(pos)
    }

    #[inline]
    pub fn get_mut(&mut self, key: EntityKey) -> Option<&mut T> {
        let pos = self.dense_index(key)?;
        self.values.get_mut(pos)
    }

    #[inline]
    pub fn get_by_slot(&self, slot: u32) -> Option<&T> {
        let &dense = self.sparse_dense.get(slot as usize)?;
        (dense != NOT_DENSE)
            .then(|| self.values.get(dense as usize))
            .flatten()
    }

    #[inline]
    pub fn get_by_slot_mut(&mut self, slot: u32) -> Option<&mut T> {
        let &dense = self.sparse_dense.get(slot as usize)?;
        (dense != NOT_DENSE)
            .then(|| self.values.get_mut(dense as usize))
            .flatten()
    }

    pub fn get_pair_mut(&mut self, a: EntityKey, b: EntityKey) -> Option<(&mut T, &mut T)> {
        if a.slot() == b.slot() {
            return None;
        }
        let da = self.dense_index(a)?;
        let db = self.dense_index(b)?;
        match da.cmp(&db) {
            Ordering::Less => {
                let (left, right) = self.values.split_at_mut(db);
                Some((&mut left[da], &mut right[0]))
            }
            Ordering::Greater => {
                let (left, right) = self.values.split_at_mut(da);
                Some((&mut right[0], &mut left[db]))
            }
            Ordering::Equal => None,
        }
    }

    pub fn remove(&mut self, key: EntityKey) -> Option<T> {
        let idx = key.slot() as usize;
        if self.sparse_gen.get(idx) != Some(&key.r#gen()) {
            return None;
        }
        let dense = *self.sparse_dense.get(idx)?;
        if dense == NOT_DENSE {
            return None;
        }
        let pos = dense as usize;
        let removed = self.values.swap_remove(pos);
        self.dense_keys.swap_remove(pos);
        if pos < self.dense_keys.len() {
            let moved_key = self.dense_keys[pos];
            self.sparse_dense[moved_key.slot() as usize] = dense;
        }
        self.sparse_dense[idx] = NOT_DENSE;
        self.len -= 1;
        Some(removed)
    }

    #[inline]
    pub fn needs_compact(&self) -> bool {
        self.sparse_dense.last() == Some(&NOT_DENSE)
    }

    pub fn compact(&mut self, barrier: &StoreBarrier) -> Result<usize, BarrierActive> {
        barrier.check_compact()?;
        if !self.needs_compact() {
            return Ok(0);
        }
        let before = self.sparse_dense.len();
        while self.sparse_dense.last() == Some(&NOT_DENSE) {
            self.sparse_dense.pop();
            self.sparse_gen.pop();
        }
        Ok(before - self.sparse_dense.len())
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = (EntityKey, &T)> {
        self.dense_keys.iter().copied().zip(self.values.iter())
    }

    pub fn iter_mut(&mut self) -> impl ExactSizeIterator<Item = (EntityKey, &mut T)> {
        self.dense_keys.iter().copied().zip(self.values.iter_mut())
    }
}
