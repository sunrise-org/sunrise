use std::cmp::Ordering;

use super::{
    barrier::{BarrierActive, StoreBarrier},
    key::{EntityKey, Occupant},
    occupant::{ClientOccupant, ServerOccupant},
};

pub trait OccupantKey: Occupant {
    fn entity_key(self) -> Option<EntityKey>;
    fn from_entity_key(key: EntityKey) -> Self;
    fn as_server_occupant(self) -> Option<ServerOccupant>;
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
}

#[derive(Clone, Debug)]
enum SlotState<T> {
    Vacant,
    Occupied(T),
    PendingFree,
}

#[derive(Clone, Debug)]
struct Slot<T> {
    r#gen: u32,
    state: SlotState<T>,
}

#[derive(Clone, Debug)]
pub struct Column<T> {
    slots: Vec<Slot<T>>,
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
            slots: Vec::new(),
            free_list: Vec::new(),
            pending_free: Vec::new(),
            len: 0,
        }
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            slots: Vec::with_capacity(capacity),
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
        self.slots.len()
    }

    #[inline]
    pub fn pending_free_len(&self) -> usize {
        self.pending_free.len()
    }

    pub fn alloc(&mut self, value: T) -> EntityKey {
        if let Some(slot_idx) = self.free_list.pop() {
            let slot = &mut self.slots[slot_idx as usize];
            debug_assert!(matches!(slot.state, SlotState::Vacant));
            slot.state = SlotState::Occupied(value);
            self.len += 1;
            return EntityKey::from_parts(slot_idx, slot.r#gen);
        }
        let slot_idx = u32::try_from(self.slots.len()).expect("Column slot index overflow");
        let r#gen = 1;
        self.slots.push(Slot {
            r#gen,
            state: SlotState::Occupied(value),
        });
        self.len += 1;
        EntityKey::from_parts(slot_idx, r#gen)
    }

    #[inline]
    pub fn contains(&self, key: EntityKey) -> bool {
        let Some(slot) = self.slots.get(key.slot() as usize) else {
            return false;
        };
        slot.r#gen == key.r#gen() && matches!(slot.state, SlotState::Occupied(_))
    }

    #[inline]
    pub fn get(&self, key: EntityKey) -> Option<&T> {
        let slot = self.slots.get(key.slot() as usize)?;
        if slot.r#gen != key.r#gen() {
            return None;
        }
        match &slot.state {
            SlotState::Occupied(val) => Some(val),
            SlotState::Vacant | SlotState::PendingFree => None,
        }
    }

    #[inline]
    pub fn get_mut(&mut self, key: EntityKey) -> Option<&mut T> {
        let slot = self.slots.get_mut(key.slot() as usize)?;
        if slot.r#gen != key.r#gen() {
            return None;
        }
        match &mut slot.state {
            SlotState::Occupied(val) => Some(val),
            SlotState::Vacant | SlotState::PendingFree => None,
        }
    }

    pub fn get_pair_mut(&mut self, a: EntityKey, b: EntityKey) -> Option<(&mut T, &mut T)> {
        if a.slot() == b.slot() {
            return None;
        }
        let ia = a.slot() as usize;
        let ib = b.slot() as usize;
        if ia >= self.slots.len() || ib >= self.slots.len() {
            return None;
        }
        let (sa, sb) = match ia.cmp(&ib) {
            Ordering::Less => {
                let (left, right) = self.slots.split_at_mut(ib);
                (&mut left[ia], &mut right[0])
            }
            Ordering::Greater => {
                let (left, right) = self.slots.split_at_mut(ia);
                (&mut right[0], &mut left[ib])
            }
            Ordering::Equal => return None,
        };
        if sa.r#gen != a.r#gen() || sb.r#gen != b.r#gen() {
            return None;
        }
        match (&mut sa.state, &mut sb.state) {
            (SlotState::Occupied(va), SlotState::Occupied(vb)) => Some((va, vb)),
            _ => None,
        }
    }

    pub fn remove(&mut self, key: EntityKey, barrier: &StoreBarrier) -> Option<T> {
        let idx = key.slot() as usize;
        let slot = self.slots.get_mut(idx)?;
        if slot.r#gen != key.r#gen() || !matches!(slot.state, SlotState::Occupied(_)) {
            return None;
        }
        let can_compact = barrier.can_compact();
        let next_state = if can_compact {
            SlotState::Vacant
        } else {
            SlotState::PendingFree
        };
        let prev = std::mem::replace(&mut slot.state, next_state);
        self.len -= 1;
        if can_compact {
            if let Some(next_gen) = slot.r#gen.checked_add(1) {
                slot.r#gen = next_gen;
                self.free_list.push(key.slot());
            }
        } else {
            self.pending_free.push(key.slot());
        }
        match prev {
            SlotState::Occupied(val) => Some(val),
            SlotState::Vacant | SlotState::PendingFree => None,
        }
    }

    pub fn restore(&mut self, key: EntityKey, value: T) -> bool {
        let Some(slot) = self.slots.get_mut(key.slot() as usize) else {
            return false;
        };
        if slot.r#gen != key.r#gen() || !matches!(slot.state, SlotState::PendingFree) {
            return false;
        }
        slot.state = SlotState::Occupied(value);
        self.len += 1;
        true
    }

    pub fn compact(&mut self, barrier: &StoreBarrier) -> Result<usize, BarrierActive> {
        barrier.check_compact()?;
        let mut reclaimed = 0;
        for slot_idx in self.pending_free.drain(..) {
            let slot = &mut self.slots[slot_idx as usize];
            if matches!(slot.state, SlotState::PendingFree) {
                slot.state = SlotState::Vacant;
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
        self.slots.get(slot as usize).map(|s| s.r#gen)
    }

    pub fn iter(&self) -> impl Iterator<Item = (EntityKey, &T)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| match &s.state {
                SlotState::Occupied(val) => Some((EntityKey::from_parts(i as u32, s.r#gen), val)),
                SlotState::Vacant | SlotState::PendingFree => None,
            })
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (EntityKey, &mut T)> {
        self.slots
            .iter_mut()
            .enumerate()
            .filter_map(|(i, s)| match &mut s.state {
                SlotState::Occupied(val) => Some((EntityKey::from_parts(i as u32, s.r#gen), val)),
                SlotState::Vacant | SlotState::PendingFree => None,
            })
    }

    pub fn keys(&self) -> impl Iterator<Item = EntityKey> + '_ {
        self.iter().map(|(key, _)| key)
    }
}

#[derive(Clone, Debug)]
pub struct SlotColumn<T> {
    entries: Vec<Option<T>>,
    gens: Vec<u32>,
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
            entries: Vec::new(),
            gens: Vec::new(),
            len: 0,
        }
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity),
            gens: Vec::with_capacity(capacity),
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
        self.entries.len()
    }

    pub fn insert(&mut self, key: EntityKey, value: T) -> Option<T> {
        let idx = key.slot() as usize;
        if idx >= self.entries.len() {
            self.entries.resize_with(idx + 1, || None);
            self.gens.resize(idx + 1, 0);
        }
        let prev_same_gen = self.gens[idx] == key.r#gen();
        self.gens[idx] = key.r#gen();
        let prev = self.entries[idx].replace(value);
        if prev.is_none() {
            self.len += 1;
            None
        } else if prev_same_gen {
            prev
        } else {
            None
        }
    }

    #[inline]
    pub fn contains(&self, key: EntityKey) -> bool {
        let idx = key.slot() as usize;
        self.gens.get(idx) == Some(&key.r#gen())
            && self.entries.get(idx).is_some_and(Option::is_some)
    }

    #[inline]
    pub fn get(&self, key: EntityKey) -> Option<&T> {
        let idx = key.slot() as usize;
        if self.gens.get(idx) != Some(&key.r#gen()) {
            return None;
        }
        self.entries.get(idx)?.as_ref()
    }

    #[inline]
    pub fn get_mut(&mut self, key: EntityKey) -> Option<&mut T> {
        let idx = key.slot() as usize;
        if self.gens.get(idx) != Some(&key.r#gen()) {
            return None;
        }
        self.entries.get_mut(idx)?.as_mut()
    }

    #[inline]
    pub fn get_by_slot(&self, slot: u32) -> Option<&T> {
        self.entries.get(slot as usize)?.as_ref()
    }

    #[inline]
    pub fn get_by_slot_mut(&mut self, slot: u32) -> Option<&mut T> {
        self.entries.get_mut(slot as usize)?.as_mut()
    }

    pub fn get_pair_mut(&mut self, a: EntityKey, b: EntityKey) -> Option<(&mut T, &mut T)> {
        if a.slot() == b.slot() {
            return None;
        }
        let ia = a.slot() as usize;
        let ib = b.slot() as usize;
        if self.gens.get(ia) != Some(&a.r#gen()) || self.gens.get(ib) != Some(&b.r#gen()) {
            return None;
        }
        let (ea, eb) = match ia.cmp(&ib) {
            Ordering::Less => {
                let (left, right) = self.entries.split_at_mut(ib);
                (&mut left[ia], &mut right[0])
            }
            Ordering::Greater => {
                let (left, right) = self.entries.split_at_mut(ia);
                (&mut right[0], &mut left[ib])
            }
            Ordering::Equal => return None,
        };
        match (ea.as_mut(), eb.as_mut()) {
            (Some(va), Some(vb)) => Some((va, vb)),
            _ => None,
        }
    }

    pub fn remove(&mut self, key: EntityKey) -> Option<T> {
        let idx = key.slot() as usize;
        if self.gens.get(idx) != Some(&key.r#gen()) {
            return None;
        }
        let prev = self.entries.get_mut(idx)?.take();
        if prev.is_some() {
            self.len -= 1;
        }
        prev
    }

    pub fn compact(&mut self, barrier: &StoreBarrier) -> Result<usize, BarrierActive> {
        barrier.check_compact()?;
        let before = self.entries.len();
        while self.entries.last().is_some_and(Option::is_none) {
            self.entries.pop();
            self.gens.pop();
        }
        Ok(before - self.entries.len())
    }

    pub fn iter(&self) -> impl Iterator<Item = (EntityKey, &T)> {
        self.entries
            .iter()
            .zip(self.gens.iter())
            .enumerate()
            .filter_map(|(i, (entry, &g))| {
                entry
                    .as_ref()
                    .map(|val| (EntityKey::from_parts(i as u32, g), val))
            })
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (EntityKey, &mut T)> {
        self.entries
            .iter_mut()
            .zip(self.gens.iter())
            .enumerate()
            .filter_map(|(i, (entry, &g))| {
                entry
                    .as_mut()
                    .map(|val| (EntityKey::from_parts(i as u32, g), val))
            })
    }
}
