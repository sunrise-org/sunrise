//! Block biomes of a whole chunk from the noise biomes around it (`CachedChunkBiomeResolver`).
use super::BiomeZoom;
use crate::paletted::{PalettedContainer, Strategy, ceil_log2};
use crate::position::ChunkPos;

/// Quarts read on each side of a section: its four and one more at either end.
const SIZE: usize = 6;
/// Interpolation cells per axis a section's blocks lie in.
const CELLS: usize = SIZE - 1;
/// Noise biomes a section can depend on, all of which a one-byte palette id can name.
const NEIGHBOURHOOD: usize = SIZE * SIZE * SIZE;
/// A corner's biome before its palette id is known.
const NO_ID: u32 = u32::MAX;

/// The noise biomes around one chunk, read once, and the jitter of the quarts that needed it.
pub struct ChunkBiomeUpscaler {
    zoom: BiomeZoom,
    min_quart: [i32; 3],
    /// Quarts per column: the chunk's and one more at either end.
    rows: usize,
    /// Biomes by `(x * SIZE + z) * rows + y`.
    noise: Vec<u32>,
    /// Jitter by the same index, NaN until a mixed cell asks; empty while none did.
    jitter: Vec<[f64; 3]>,
}
impl ChunkBiomeUpscaler {
    /// Reads `noise` at each quart around `chunk`, whose Y runs one past the column at both ends.
    pub fn new<E>(
        zoom: BiomeZoom,
        chunk: ChunkPos,
        min_section: i32,
        sections: usize,
        mut noise: impl FnMut([i32; 3]) -> Result<u32, E>,
    ) -> Result<Self, E> {
        let min_quart =
            [chunk.x, min_section, chunk.z].map(|section| section.wrapping_mul(4).wrapping_sub(1));
        let rows = sections * 4 + 2;
        let mut read = Vec::with_capacity(SIZE * SIZE * rows);
        for x in 0..SIZE {
            for z in 0..SIZE {
                for y in 0..rows {
                    read.push(noise(quart_at(min_quart, [x, y, z]))?);
                }
            }
        }
        Ok(Self {
            zoom,
            min_quart,
            rows,
            noise: read,
            jitter: Vec::new(),
        })
    }
    /// The 4096 block biomes of section `index`, counted from the chunk's lowest.
    ///
    /// Palette ids follow vanilla's fill order, after the section's own first noise biome.
    pub fn section(&mut self, index: usize, strategy: Strategy) -> PalettedContainer {
        assert_eq!(strategy.entries(), 4096, "biomes are stored per block");
        let bottom = index * 4;
        assert!(
            bottom + SIZE <= self.rows,
            "section {index} is outside the chunk"
        );
        let own = self.noise[self.at([1, bottom + 1, 1])];
        let distinct = self.distinct_biomes(bottom, own);
        if distinct == 1 {
            return PalettedContainer::new(strategy, own);
        }
        let mut palette = Vec::with_capacity(distinct);
        palette.push(own);
        let mut ids = [0u8; 4096];
        for x in 0..CELLS {
            for z in 0..CELLS {
                for y in 0..CELLS {
                    self.fill_cell([x, bottom + y, z], [x, y, z], &mut palette, &mut ids);
                }
            }
        }
        let ids = ids.into_iter().map(u32::from);
        PalettedContainer::from_ids(strategy, ceil_log2(distinct), palette, ids)
    }
    /// How many biomes the 6x6x6 quarts from row `bottom` hold, `own` being one of them.
    fn distinct_biomes(&self, bottom: usize, own: u32) -> usize {
        let mut seen = [own; NEIGHBOURHOOD];
        let mut count = 1;
        for column in self.noise.chunks_exact(self.rows) {
            for &biome in &column[bottom..bottom + SIZE] {
                if biome != own && !seen[1..count].contains(&biome) {
                    seen[count] = biome;
                    count += 1;
                }
            }
        }
        count
    }
    /// Writes the palette ids of one interpolation cell, whose lowest corner is the quart `corner`.
    fn fill_cell(
        &mut self,
        corner: [usize; 3],
        cell: [usize; 3],
        palette: &mut Vec<u32>,
        ids: &mut [u8; 4096],
    ) {
        let quarts: [usize; 8] = std::array::from_fn(|i| {
            self.at(std::array::from_fn(|axis| corner[axis] + bit(i, axis)))
        });
        let biomes = quarts.map(|quart| self.noise[quart]);
        // Cells are centred on quart corners: the first and last of an axis are cut in half.
        let [xs, ys, zs] = cell.map(|cell| (cell * 4).saturating_sub(2)..(cell * 4 + 2).min(16));
        if biomes.iter().all(|&biome| biome == biomes[0]) {
            let id = id_for(palette, biomes[0]) as u8;
            for y in ys {
                for z in zs.clone() {
                    let row = y << 8 | z << 4;
                    ids[row + xs.start..row + xs.end].fill(id);
                }
            }
            return;
        }
        let squares = self.corner_squares(corner, quarts);
        let mut corner_ids = [NO_ID; 8];
        for x in xs {
            for z in zs.clone() {
                for y in ys.clone() {
                    let nearest = nearest_corner(&squares, [x, y, z].map(|v| (v + 2) & 3));
                    let id = &mut corner_ids[nearest];
                    if *id == NO_ID {
                        *id = id_for(palette, biomes[nearest]);
                    }
                    ids[y << 8 | z << 4 | x] = *id as u8;
                }
            }
        }
    }
    /// Per corner and axis, the squared distance from each of the cell's four block positions.
    fn corner_squares(&mut self, corner: [usize; 3], quarts: [usize; 8]) -> [[[f64; 4]; 3]; 8] {
        if self.jitter.is_empty() {
            self.jitter = vec![[f64::NAN; 3]; self.noise.len()];
        }
        std::array::from_fn(|i| {
            let jitter = &mut self.jitter[quarts[i]];
            if jitter[0].is_nan() {
                let quart = std::array::from_fn(|axis| corner[axis] + bit(i, axis));
                *jitter = self.zoom.quart_jitter(quart_at(self.min_quart, quart));
            }
            std::array::from_fn(|axis| {
                std::array::from_fn(|step| {
                    let distance = step as f64 / 4. - bit(i, axis) as f64 + jitter[axis];
                    distance * distance
                })
            })
        })
    }
    fn at(&self, [x, y, z]: [usize; 3]) -> usize {
        (x * SIZE + z) * self.rows + y
    }
}
/// The world quart `offset` quarts from `min`.
fn quart_at(min: [i32; 3], offset: [usize; 3]) -> [i32; 3] {
    std::array::from_fn(|axis| min[axis].wrapping_add(offset[axis] as i32))
}
/// Whether corner `corner` of a cell is the far one on `axis`: X is the slowest to change.
fn bit(corner: usize, axis: usize) -> usize {
    corner >> (2 - axis) & 1
}
/// The first corner no other is nearer than. Summed x, y, z, unlike `quart_at_block`.
fn nearest_corner(squares: &[[[f64; 4]; 3]; 8], [x, y, z]: [usize; 3]) -> usize {
    let mut nearest = 0;
    let mut best = f64::INFINITY;
    for (corner, [dx, dy, dz]) in squares.iter().enumerate() {
        let distance = dx[x] + dy[y] + dz[z];
        if best > distance {
            best = distance;
            nearest = corner;
        }
    }
    nearest
}
/// `biome`'s place in `palette`, added at the end when it is new.
fn id_for(palette: &mut Vec<u32>, biome: u32) -> u32 {
    let id = palette.iter().position(|&known| known == biome);
    id.unwrap_or_else(|| {
        palette.push(biome);
        palette.len() - 1
    }) as u32
}

#[cfg(test)]
mod tests;
