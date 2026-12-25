//! A section's block states and how many of them are not air (`LevelChunkSection.nonEmptyBlockCount`).
use crate::assets::{count_air, is_air_state};
use std::ops::Deref;
use sunrise_core::paletted::PalettedContainer;

/// A section's block container. It is read as a [`PalettedContainer`] and written only through
/// [`Self::set`] or replaced whole, so the non-air count always describes the stored states.
///
/// `air`, `cave_air` and `void_air` all answer `BlockStateBase.isAir` and none of them counts. The
/// container keeps which one a cell holds; a section without a counted block reads as plain air.
#[derive(Clone, Debug)]
pub struct SectionBlocks {
    container: PalettedContainer,
    non_air: u16,
}

impl SectionBlocks {
    /// `container`, which holds `states`.
    pub(super) fn counted(container: PalettedContainer, states: &[u32; 4096]) -> Self {
        Self {
            container,
            non_air: (states.len() - count_air(states)) as u16,
        }
    }
    /// `LevelChunkSection.setBlockState`: stores `state` and returns the state stored before.
    pub fn set(&mut self, i: usize, state: u32) -> u32 {
        let previous = self.container.set(i, state);
        if previous != state {
            self.non_air = after_write(self.non_air, previous, state);
        }
        previous
    }
    /// `LevelChunkSection.hasOnlyAir`.
    #[inline(always)]
    pub fn has_only_air(&self) -> bool {
        self.non_air == 0
    }
    /// The blocks that are not air.
    pub fn non_air(&self) -> u16 {
        self.non_air
    }
    /// The state `LevelChunk.getBlockState` answers for entry `i`: plain air in a section holding
    /// only air, whichever air is stored. `get` reads the stored state.
    #[inline(always)]
    pub fn visible(&self, i: usize) -> u32 {
        if self.has_only_air() {
            return 0;
        }
        self.container.get(i)
    }
}

/// The non-air count `count` once a cell holding `previous` holds `state`.
#[inline]
pub(crate) fn after_write(count: u16, previous: u32, state: u32) -> u16 {
    match (is_air_state(previous), is_air_state(state)) {
        (true, false) => count.saturating_add(1),
        (false, true) => count.saturating_sub(1),
        _ => count,
    }
}

impl From<PalettedContainer> for SectionBlocks {
    /// `LevelChunkSection.recalcBlockCounts`.
    fn from(container: PalettedContainer) -> Self {
        // The global palette would ask about each run of states; a list palette asks once an entry.
        if container.is_global() {
            let mut states = [0; 4096];
            container.unpack(&mut states);
            return Self::counted(container, &states);
        }
        let mut bits = [0u64; 64];
        container.candidate_bits(&mut bits, |state| !is_air_state(state));
        let non_air = bits.iter().map(|word| word.count_ones() as u16).sum();
        Self { container, non_air }
    }
}

impl Deref for SectionBlocks {
    type Target = PalettedContainer;
    #[inline(always)]
    fn deref(&self) -> &PalettedContainer {
        &self.container
    }
}

impl PartialEq for SectionBlocks {
    fn eq(&self, other: &Self) -> bool {
        self.container == other.container
    }
}

#[cfg(test)]
#[path = "section_blocks_tests.rs"]
mod tests;
