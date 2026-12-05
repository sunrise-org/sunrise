use super::super::classes_generated::ClassId;
use super::super::key::Occupant;
use super::identity::{IdentityAssign, IdentitySlotValue, SlotIdentity};
use super::types::{
    Accessor, Ancestor, Changed, Class, ForcedAccessor, Identified, IdentityAccessor, SlotValue,
};
use core::marker::PhantomData;
use std::any::Any;
use std::fmt;
use std::mem;

/// A type-erased before-image that writes itself back into the slot it was taken from.
pub struct SyncedValueSnapshot {
    restore: Box<dyn FnOnce(&mut dyn Any) + Send>,
}

impl SyncedValueSnapshot {
    pub fn of_value<T: SlotValue>(was: T) -> Self {
        Self {
            restore: Box::new(move |slot: &mut dyn Any| {
                *slot
                    .downcast_mut::<T>()
                    .expect("snapshot restored into a slot of another type") = was;
            }),
        }
    }

    pub fn of_identified<T: IdentitySlotValue>(was: T, identity: SlotIdentity) -> Self {
        Self {
            restore: Box::new(move |slot: &mut dyn Any| {
                slot.downcast_mut::<Identified<T>>()
                    .expect("snapshot restored into a slot of another type")
                    .restore(was, identity);
            }),
        }
    }

    pub fn restore_into(self, slot: &mut dyn Any) {
        (self.restore)(slot);
    }
}

impl fmt::Debug for SyncedValueSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SyncedValueSnapshot")
    }
}

/// One `Inverse::Synced` record: the slot's value, identity and dirt before the scope's first write.
#[derive(Debug)]
pub struct SyncedUndoEntry<O: Occupant> {
    pub occupant: O,
    pub slot: u8,
    pub was_dirty: bool,
    pub was: SyncedValueSnapshot,
}

impl<O: Occupant> SyncedUndoEntry<O> {
    /// Abort: no equality check, no effect, no dirty marking.
    pub fn undo(self, host: &mut dyn SyncedHost<O>) {
        let slot = host
            .slot_mut(self.occupant, self.slot)
            .unwrap_or_else(|| missing_slot(self.slot));
        self.was.restore_into(slot);
        host.set_dirty(self.occupant, self.slot, self.was_dirty);
    }
}

/// What the level journal gives the writer; implemented on the journal by the store.
pub trait SyncedJournalSink<O: Occupant> {
    fn is_open(&self) -> bool;
    fn already_captured(&self, occupant: O, slot: u8) -> bool;
    fn record_undo(&mut self, entry: SyncedUndoEntry<O>);
}

/// Object-safe slot storage; slot indices are unique per concrete kind, so `(occupant, index)` names one slot.
pub trait SyncedHost<O: Occupant> {
    /// `Some(true)` iff the occupant's kind lineage contains `class`; `None` when the occupant is gone.
    fn has_class(&self, occupant: O, class: ClassId) -> Option<bool>;
    /// The slot as its stored type: `T`, or `Identified<T>` for an identity slot.
    fn slot(&self, occupant: O, index: u8) -> Option<&dyn Any>;
    fn slot_mut(&mut self, occupant: O, index: u8) -> Option<&mut dyn Any>;
    fn is_dirty(&self, occupant: O, index: u8) -> bool;
    fn set_dirty(&mut self, occupant: O, index: u8, dirty: bool);
    fn journal(&mut self) -> Option<&mut dyn SyncedJournalSink<O>>;
    /// Runs the slot's `on_set` effects through the same edit, each recording its own inverse.
    fn run_on_set(&mut self, occupant: O, index: u8);
}

fn missing_slot(index: u8) -> ! {
    panic!("synced slot {index} is missing or holds another type")
}

pub fn slot_ref<O: Occupant, T: SlotValue>(host: &dyn SyncedHost<O>, at: O, index: u8) -> &T {
    host.slot(at, index)
        .and_then(|s| s.downcast_ref::<T>())
        .unwrap_or_else(|| missing_slot(index))
}

pub fn slot_mut<O: Occupant, T: SlotValue>(
    host: &mut dyn SyncedHost<O>,
    at: O,
    index: u8,
) -> &mut T {
    host.slot_mut(at, index)
        .and_then(|s| s.downcast_mut::<T>())
        .unwrap_or_else(|| missing_slot(index))
}

pub fn identified_ref<O: Occupant, T: IdentitySlotValue>(
    host: &dyn SyncedHost<O>,
    at: O,
    index: u8,
) -> &Identified<T> {
    host.slot(at, index)
        .and_then(|s| s.downcast_ref::<Identified<T>>())
        .unwrap_or_else(|| missing_slot(index))
}

pub fn identified_mut<O: Occupant, T: IdentitySlotValue>(
    host: &mut dyn SyncedHost<O>,
    at: O,
    index: u8,
) -> &mut Identified<T> {
    host.slot_mut(at, index)
        .and_then(|s| s.downcast_mut::<Identified<T>>())
        .unwrap_or_else(|| missing_slot(index))
}

pub struct SyncedMut<'a, O: Occupant> {
    host: &'a mut dyn SyncedHost<O>,
    at: O,
}

impl<'a, O: Occupant> SyncedMut<'a, O> {
    /// `None` when the occupant is gone.
    pub fn new(host: &'a mut dyn SyncedHost<O>, at: O) -> Option<Self> {
        host.has_class(at, ClassId::Entity)?;
        Some(Self { host, at })
    }

    pub fn occupant(&self) -> O {
        self.at
    }

    /// `Some` iff the occupant's kind lineage contains `C`.
    pub fn view<C: Class>(&mut self) -> Option<ViewMut<'_, O, C>> {
        if self.host.has_class(self.at, C::ID)? {
            Some(ViewMut {
                host: &mut *self.host,
                at: self.at,
                _class: PhantomData,
            })
        } else {
            None
        }
    }
}

pub struct ViewMut<'a, O: Occupant, C: Class> {
    host: &'a mut dyn SyncedHost<O>,
    at: O,
    _class: PhantomData<fn() -> C>,
}

impl<O: Occupant, C: Class> ViewMut<'_, O, C> {
    pub fn get<T: SlotValue, D: Ancestor<C>>(&self, a: Accessor<T, D>) -> &T {
        slot_ref::<O, T>(&*self.host, self.at, a.index())
    }

    /// Vanilla `set(a, v)`: `Unchanged` when `v` equals the current value by Java `equals`.
    pub fn set<T: SlotValue, D: Ancestor<C>>(&mut self, a: Accessor<T, D>, v: T) -> Changed {
        self.write(a.index(), v, false)
    }

    /// Vanilla `set(a, v, true)`: no equality check, effects and dirt always.
    pub fn set_forced<T: SlotValue, D: Ancestor<C>>(&mut self, a: ForcedAccessor<T, D>, v: T) {
        self.write(a.index(), v, true);
    }

    pub fn get_identified<T: IdentitySlotValue, D: Ancestor<C>>(
        &self,
        a: IdentityAccessor<T, D>,
    ) -> &Identified<T> {
        identified_ref::<O, T>(&*self.host, self.at, a.index())
    }

    /// Vanilla `set` on an identity slot; the replaced value moves into the undo record uncloned.
    pub fn assign<T: IdentitySlotValue, D: Ancestor<C>>(
        &mut self,
        a: IdentityAccessor<T, D>,
        m: IdentityAssign<T>,
    ) -> Changed {
        let index = a.index();
        if !identified_ref::<O, T>(&*self.host, self.at, index).would_change(&m) {
            return Changed::Unchanged;
        }
        let capture = self.begin_capture(index);
        let replaced = identified_mut::<O, T>(&mut *self.host, self.at, index).replace_with(m);
        if let (Some(was_dirty), Some((value, identity))) = (capture, replaced) {
            self.record(
                index,
                was_dirty,
                SyncedValueSnapshot::of_identified(value, identity),
            );
        }
        self.finish(index);
        Changed::Changed
    }

    /// Vanilla in-place change of the held object: no comparison, no effect, no dirt, identity untouched.
    pub fn mutate_held<T: IdentitySlotValue, D: Ancestor<C>, R>(
        &mut self,
        a: IdentityAccessor<T, D>,
        f: impl FnOnce(&mut T) -> R,
    ) -> R {
        let index = a.index();
        if let Some(was_dirty) = self.begin_capture(index) {
            let held = identified_ref::<O, T>(&*self.host, self.at, index);
            let was = SyncedValueSnapshot::of_identified(held.value().clone(), held.identity());
            self.record(index, was_dirty, was);
        }
        f(identified_mut::<O, T>(&mut *self.host, self.at, index).value_mut())
    }

    fn write<T: SlotValue>(&mut self, index: u8, value: T, forced: bool) -> Changed {
        if !forced && T::java_eq(&value, slot_ref::<O, T>(&*self.host, self.at, index)) {
            return Changed::Unchanged;
        }
        let capture = self.begin_capture(index);
        let old = mem::replace(slot_mut::<O, T>(&mut *self.host, self.at, index), value);
        if let Some(was_dirty) = capture {
            self.record(index, was_dirty, SyncedValueSnapshot::of_value(old));
        }
        self.finish(index);
        Changed::Changed
    }

    /// `Some(was_dirty)` iff a journal is open and this scope has not captured `(at, index)` yet.
    fn begin_capture(&mut self, index: u8) -> Option<bool> {
        let at = self.at;
        let was_dirty = self.host.is_dirty(at, index);
        let journal = self.host.journal()?;
        (journal.is_open() && !journal.already_captured(at, index)).then_some(was_dirty)
    }

    fn record(&mut self, index: u8, was_dirty: bool, was: SyncedValueSnapshot) {
        let at = self.at;
        let journal = self
            .host
            .journal()
            .expect("journal closed between capture check and record");
        journal.record_undo(SyncedUndoEntry {
            occupant: at,
            slot: index,
            was_dirty,
            was,
        });
    }

    fn finish(&mut self, index: u8) {
        self.host.run_on_set(self.at, index);
        self.host.set_dirty(self.at, index, true);
    }
}
