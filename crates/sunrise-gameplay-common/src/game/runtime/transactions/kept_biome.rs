use std::sync::Arc;
use sunrise_level::chunk::{Chunk, index};

/// A block's biome before a transaction first wrote it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeptBiome {
    pub biome: u16,
    /// Its saved chunk gave the block no biome: `biome` is what it reads as.
    pub missing: bool,
}
impl KeptBiome {
    /// The biome of a block `chunk` holds.
    pub fn of(chunk: &Chunk, [x, y, z]: [i32; 3]) -> Self {
        let section = chunk.section_index(y).expect("a block of the column");
        Self {
            biome: chunk.biome(x, y, z),
            missing: chunk.sections[section]
                .biomes
                .value(index(x, y, z))
                .is_none(),
        }
    }
    /// Puts it back, leaving a block that had none without one: its chunk is not saved then.
    pub fn restore(self, chunk: &mut Chunk, [x, y, z]: [i32; 3]) {
        chunk.set_biome(x, y, z, self.biome);
        if self.missing {
            let section = chunk.section_index(y).expect("a block of the column");
            let biomes = &mut Arc::make_mut(&mut chunk.sections[section]).biomes;
            biomes.unset(index(x, y, z), u32::from(self.biome));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_abort_leaves_a_block_without_a_biome_as_it_was() {
        let (broken, healthy) = ([3, 65, 7], [4, 65, 7]);
        let mut chunk = Chunk::empty(0, 0);
        let section = chunk.section_index(65).unwrap();
        let biomes = &mut Arc::make_mut(&mut chunk.sections[section]).biomes;
        biomes.unset(index(3, 65, 7), 2);
        let before = chunk.sections[section].biomes.clone();
        for block in [broken, healthy] {
            let kept = KeptBiome::of(&chunk, block);
            assert_eq!(kept.missing, block == broken);
            chunk.set_biome(block[0], block[1], block[2], 5);
            assert_eq!(
                chunk.sections[section].biomes.has_missing(),
                block == healthy
            );
            kept.restore(&mut chunk, block);
            assert!(chunk.sections[section].biomes == before);
        }
        assert!(chunk.sections[section].biomes.pack().is_err());
    }
}
