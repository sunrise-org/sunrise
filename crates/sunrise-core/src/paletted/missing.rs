//! Entries without a value, as a saved container has them where its indices name no palette entry.
//!
//! Vanilla throws once such an entry is read or packed. Here `get` reads a stand-in, and `pack`
//! fails until every one of them is `set`: no copy of the container can save the stand-in.
use super::{MAX_ENTRIES, Palette, PaletteError, PalettedContainer};

/// One bit for each entry, set where it has no value; at least one is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Missing([u64; MAX_ENTRIES / 64]);

impl Missing {
    fn holds(&self, i: usize) -> bool {
        self.0[i / 64] >> (i % 64) & 1 != 0
    }
    fn first(&self) -> Option<usize> {
        let word = self.0.iter().position(|&word| word != 0)?;
        Some(word * 64 + self.0[word].trailing_zeros() as usize)
    }
}

impl PalettedContainer {
    /// Whether some entry has no value.
    #[inline]
    pub fn has_missing(&self) -> bool {
        self.missing.is_some()
    }
    /// `get`, or `None` where the entry has no value.
    pub fn value(&self, i: usize) -> Option<u32> {
        let missing = self
            .missing
            .as_deref()
            .is_some_and(|missing| missing.holds(i));
        (!missing).then(|| self.get(i))
    }
    /// The container with the entries `is_missing` names left without a value: what they hold
    /// becomes their stand-in. Entries that had none already still have none.
    pub fn with_missing(self, is_missing: impl Fn(usize) -> bool) -> Self {
        let mut missing = [0u64; MAX_ENTRIES / 64];
        for i in 0..self.strategy.entries() {
            if self.value(i).is_none() || is_missing(i) {
                missing[i / 64] |= 1 << (i % 64);
            }
        }
        let any = missing.iter().any(|&word| word != 0);
        self.marked(any.then(|| Box::new(Missing(missing))))
    }
    /// Takes the value of entry `i` away again, `stand_in` being what it reads as.
    pub fn unset(&mut self, i: usize, stand_in: u32) {
        self.set(i, stand_in);
        let container = std::mem::replace(self, Self::new(self.strategy, stand_in));
        *self = container.with_missing(|entry| entry == i);
    }
    /// The container with exactly `missing`. One that has any is never a `Single` palette, which
    /// stands for one value everywhere.
    pub(super) fn marked(self, missing: Option<Box<Missing>>) -> Self {
        let container = match self.palette {
            Palette::Single(value) if missing.is_some() => Self::with_bits(self.strategy, value, 1),
            _ => self,
        };
        Self {
            missing,
            ..container
        }
    }
    /// The error `pack` gives a container with an entry that has no value.
    pub fn check_values(&self) -> Result<(), PaletteError> {
        match self.missing.as_deref().and_then(Missing::first) {
            Some(entry) => Err(PaletteError::MissingValue { entry }),
            None => Ok(()),
        }
    }
    /// `set` gave entry `i` a value.
    #[cold]
    pub(super) fn found_value(&mut self, i: usize) {
        if let Some(missing) = &mut self.missing {
            missing.0[i / 64] &= !(1 << (i % 64));
            if missing.first().is_none() {
                self.missing = None;
            }
        }
    }
}
