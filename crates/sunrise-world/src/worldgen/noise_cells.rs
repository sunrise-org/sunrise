//! What the noise fill found in each cell of a chunk, kept for the material rule and the carvers.
use super::{
    aquifer::WAY_BELOW_MIN_Y,
    terrain::{TerrainBlockStates, TerrainChunk},
};
use crate::heightmap::HeightmapState;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum NoiseCell {
    #[default]
    Air,
    /// A block the aquifer placed.
    Fluid,
    /// Terrain without a block yet: a positive density, or a barrier the aquifer keeps between fluids.
    Solid,
}

/// A chunk's 16×16 columns of cells, and the height each column had when the fill ended.
#[derive(Debug, Default)]
pub struct NoiseCells {
    min_y: i32,
    height: usize,
    /// Columns X first, then Z, each from the bottom up.
    cells: Vec<NoiseCell>,
    /// The y above each column's highest non-air cell, `min_y` for an empty column.
    tops: Vec<i32>,
}
impl NoiseCells {
    /// All air, over `height` cells from `min_y`, reusing the storage.
    pub(super) fn reset(&mut self, min_y: i32, height: usize) {
        self.min_y = min_y;
        self.height = height;
        self.cells.clear();
        self.cells.resize(256 * height, NoiseCell::Air);
        self.tops.clear();
        self.tops.resize(256, min_y);
    }
    /// The cells of blocks already in `chunk`, for terrain that no density filled.
    pub fn read_blocks<B: TerrainBlockStates>(
        &mut self,
        chunk: &TerrainChunk<'_, B>,
        min_y: i32,
        height: usize,
    ) {
        self.reset(min_y, height);
        if height == 0 {
            return;
        }
        let high = min_y + height as i32 - 1;
        for column in 0..256 {
            let (x, z) = (column as i32 & 15, column as i32 >> 4);
            let mut index = 0;
            chunk.column_runs(x, z, min_y, high, |state, run| {
                let state = chunk.block_properties(state);
                let cell = if state.is_air() {
                    NoiseCell::Air
                } else if state.has_fluid() {
                    NoiseCell::Fluid
                } else {
                    NoiseCell::Solid
                };
                if cell != NoiseCell::Air {
                    self.mark(column, index, run, cell);
                }
                index += run;
            });
        }
    }
    /// Sets `run` cells of `column` (X + Z * 16) from cell `low` up, raising the column's height.
    #[inline]
    pub(super) fn mark(&mut self, column: usize, low: usize, run: usize, cell: NoiseCell) {
        let base = column * self.height;
        self.cells[base + low..base + low + run].fill(cell);
        let top = self.min_y + (low + run) as i32;
        self.tops[column] = self.tops[column].max(top);
    }
    pub fn min_y(&self) -> i32 {
        self.min_y
    }
    pub fn height(&self) -> usize {
        self.height
    }
    pub(super) fn release(&mut self) {
        *self = Self::default();
    }
    /// The y above the highest non-air cell the fill left in a local column.
    pub fn top(&self, x: i32, z: i32) -> i32 {
        self.tops[(x + z * 16) as usize]
    }
    /// The y above the chunk's highest non-air cell.
    pub fn highest_top(&self) -> i32 {
        self.tops.iter().copied().max().unwrap_or(self.min_y)
    }
    /// The height differences across a local column, clamped to the chunk's edges.
    pub fn gradient(&self, x: i32, z: i32) -> [i32; 2] {
        [
            self.top((x + 1).min(15), z) - self.top((x - 1).max(0), z),
            self.top(x, (z + 1).min(15)) - self.top(x, (z - 1).max(0)),
        ]
    }
    pub fn column(&self, x: i32, z: i32) -> &[NoiseCell] {
        let base = (x + z * 16) as usize * self.height;
        &self.cells[base..base + self.height]
    }
    /// For cells the badlands extension adds; the column keeps the height the fill gave it.
    pub(super) fn column_mut(&mut self, x: i32, z: i32) -> &mut [NoiseCell] {
        let base = (x + z * 16) as usize * self.height;
        &mut self.cells[base..base + self.height]
    }
}

/// The lowest index of the solid run that ends at `index`, or far below the world when nothing ends it.
pub(super) fn ceiling_below(column: &[NoiseCell], index: usize) -> i32 {
    column[..index]
        .iter()
        .rposition(|&cell| cell != NoiseCell::Solid)
        .map_or(WAY_BELOW_MIN_Y, |probe| probe as i32 + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heights_and_gradients_are_those_of_the_fill() {
        let mut cells = NoiseCells::default();
        cells.reset(-64, 32);
        assert_eq!((cells.top(3, 4), cells.highest_top()), (-64, -64));
        cells.mark(3 + 4 * 16, 0, 10, NoiseCell::Solid);
        cells.mark(3 + 4 * 16, 12, 1, NoiseCell::Fluid);
        cells.mark(4 + 4 * 16, 0, 5, NoiseCell::Solid);
        // The last column is not the highest one.
        cells.mark(255, 0, 1, NoiseCell::Solid);
        assert_eq!(cells.top(3, 4), -51);
        assert_eq!(cells.highest_top(), -51);
        assert_eq!(cells.gradient(3, 4), [5, 0]);
        assert_eq!(cells.gradient(3, 5), [0, -13]);
        assert_eq!(cells.gradient(15, 15), [1, 1]);
        cells.column_mut(3, 4)[20] = NoiseCell::Solid;
        assert_eq!(cells.top(3, 4), -51, "an extension keeps the fill's height");
        cells.reset(0, 4);
        assert!(
            cells
                .column(3, 4)
                .iter()
                .all(|&cell| cell == NoiseCell::Air)
        );
    }

    #[test]
    fn a_solid_run_ends_at_the_first_other_cell_and_never_at_the_bottom() {
        use NoiseCell::{Air, Fluid, Solid};
        let column = [Solid, Solid, Fluid, Solid, Solid, Air, Solid];
        assert_eq!(ceiling_below(&column, 6), 6);
        assert_eq!(ceiling_below(&column, 4), 3);
        assert_eq!(ceiling_below(&column, 1), -32_512);
        assert_eq!(ceiling_below(&column, 0), -32_512);
    }
}
