use sunrise_core::{java_hash_set::JavaHashSet, nbt::JavaString};

/// Vanilla `Entity.addTag` refuses a tag once the set holds this many.
pub const MAX_ENTITY_TAGS: usize = 1024;

pub type TagSet = JavaHashSet<JavaString>;

/// The exact pre-frame tag set a journal restores on abort, bucket history included.
#[derive(Clone, Debug, PartialEq)]
pub struct BodyUndoTags(pub TagSet);

/// A journal frame's once-only snapshot slot for one body's tag set.
pub struct TagUndoSlot<'j> {
    taken: &'j mut bool,
    sink: &'j mut dyn FnMut(BodyUndoTags),
}

impl<'j> TagUndoSlot<'j> {
    pub(crate) fn new(taken: &'j mut bool, sink: &'j mut dyn FnMut(BodyUndoTags)) -> Self {
        Self { taken, sink }
    }

    /// Pushes a clone of `current` the first time in the frame; later calls do nothing.
    fn save_once(&mut self, current: &TagSet) {
        if !*self.taken {
            *self.taken = true;
            (self.sink)(BodyUndoTags(current.clone()));
        }
    }
}

/// The only live write borrow of a body's tag set; its first write in a frame snapshots the set.
pub struct LiveTagsMut<'a> {
    set: &'a mut TagSet,
    undo: Option<TagUndoSlot<'a>>,
}

impl<'a> LiveTagsMut<'a> {
    pub(crate) fn new(set: &'a mut TagSet, undo: Option<TagUndoSlot<'a>>) -> Self {
        Self { set, undo }
    }

    fn save(&mut self) {
        if let Some(undo) = self.undo.as_mut() {
            undo.save_once(self.set);
        }
    }

    /// Vanilla `addTag`: false at the cap or when already present.
    pub fn add(&mut self, tag: JavaString) -> bool {
        if self.set.len() >= MAX_ENTITY_TAGS || self.set.contains(&tag) {
            return false;
        }
        self.save();
        self.set.insert(tag)
    }

    /// Vanilla `removeTag`: false when absent.
    pub fn remove(&mut self, tag: &JavaString) -> bool {
        if !self.set.contains(tag) {
            return false;
        }
        self.save();
        self.set.remove(tag)
    }

    /// `Entity.load` on a live set: `clear()` keeps the bucket count, then insert in NBT order, no cap.
    pub fn reload_in_place(&mut self, nbt_order: impl IntoIterator<Item = JavaString>) {
        self.save();
        self.set.clear();
        self.set.extend(nbt_order);
    }

    pub fn set(&self) -> &TagSet {
        self.set
    }
}
