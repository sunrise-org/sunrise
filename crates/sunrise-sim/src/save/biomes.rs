//! The paletted containers of a chunk record's sections: `block_states`, `biomes` with a biome
//! per block and `noise_biomes` with one per 4x4x4 cell. Every reader of them in this crate and
//! every writer of the biomes goes through here.
use super::*;
use crate::chunk::{NOISE_BIOME_STRATEGY, NoiseBiomes};
use std::io;
use sunrise_core::paletted::{PaletteError, Strategy};

/// The saved form of a biome container: its palette by name and, past one entry, the indices.
///
/// One with an entry that has no value fails, as in vanilla: a chunk with it is not saved, which
/// keeps the record it was read from.
pub(super) fn encode_container(
    container: &PalettedContainer,
    biomes: &Biomes,
) -> std::result::Result<Tag, PaletteError> {
    let packed = container.pack()?;
    let palette = packed
        .palette
        .iter()
        .map(|&id| string(&biomes.saved_name(id as u16)))
        .collect();
    let mut fields = vec![("palette", Tag::List(palette))];
    if let Some(data) = &packed.data {
        let words = data.iter().map(|&word| word as i64).collect();
        fields.push(("data", Tag::LongArray(words)));
    }
    Ok(Tag::compound(fields))
}
/// Why section `y` of a chunk could not be saved.
pub(super) fn unsaveable(y: i32, key: &str, error: PaletteError) -> io::Error {
    let problem =
        format!("section {y} {key} cannot be packed, so its saved record stays as it is: {error}");
    io::Error::new(io::ErrorKind::InvalidData, problem)
}
/// The biomes of the sections `chunk` is saved with, by section Y. Its column can be wider than
/// the level, whose records hold no biomes past it.
pub(super) fn level_biomes(
    chunk: &Chunk,
    shape: LevelShape,
) -> impl Iterator<Item = (i32, &PalettedContainer)> {
    (chunk.min_y() >> 4..)
        .zip(&chunk.sections)
        .filter(move |&(y, _)| shape.has_section(y))
        .map(|(y, section)| (y, &section.biomes))
}
/// Whether encoding `chunk` with the `noise` it is saved with would fail for a biome that has no
/// value, asked before its record takes the place of the one it was read from.
pub(super) fn check_biomes(
    chunk: &Chunk,
    noise: Option<&NoiseBiomes>,
    shape: LevelShape,
) -> io::Result<()> {
    let check = |y: i32, key: &str, container: &PalettedContainer| {
        container
            .check_values()
            .map_err(|error| unsaveable(y, key, error))
    };
    for (y, biomes) in level_biomes(chunk, shape) {
        check(y, "biomes", biomes)?;
    }
    if let Some(noise) = noise {
        for (y, cells) in (noise.min_section..).zip(&noise.sections) {
            check(y, "noise_biomes", cells)?;
        }
    }
    Ok(())
}

fn biome_entry(biomes: &Biomes) -> impl Fn(&Tag) -> Option<u32> {
    move |entry| match entry {
        Tag::String(name) => Some(u32::from(biomes.saved_id(&name.to_string_lossy()))),
        _ => None,
    }
}

/// Whether a block or biome container may have entries without a value.
#[derive(Clone, Copy, PartialEq)]
enum Entries {
    /// `LevelChunkSection.recalcBlockCounts` reads every block state as the chunk loads.
    Checked,
    /// Nothing reads the biomes then: such an entry has no value (`PalettedContainer::value`),
    /// and reads as the default.
    Unchecked,
}

/// The biome containers under `key` of the `count` sections from `min_section` up, or `None`
/// when no section has one. A section without one is plains, vanilla's default container.
pub(super) fn read_containers(
    root: &Tag,
    key: &str,
    strategy: Strategy,
    min_section: i32,
    count: usize,
    biomes: &Biomes,
) -> std::result::Result<Option<Vec<PalettedContainer>>, String> {
    let empty = PalettedContainer::new(strategy, u32::from(biomes.id("minecraft:plains")));
    let entry = biome_entry(biomes);
    let sections = (min_section, count);
    read_paletted(root, key, sections, &empty, entry, Entries::Unchecked)
}
/// The block states, as [`read_containers`]; a section without any is air.
pub(super) fn read_blocks(
    root: &Tag,
    min_section: i32,
    count: usize,
    registry: &BlockRegistry,
    air: u32,
) -> std::result::Result<Option<Vec<PalettedContainer>>, String> {
    let empty = PalettedContainer::new(block_strategy(), air);
    let entry = |tag: &Tag| registry.saved_state_id(tag).map(|id| id.0);
    let sections = (min_section, count);
    read_paletted(
        root,
        "block_states",
        sections,
        &empty,
        entry,
        Entries::Checked,
    )
}

/// Reads one saved container of any kind. An entry that `entry` does not know reads as
/// `default`, and those are told to `partial`, as vanilla promotes a partial result. The error
/// beside the container is that of `Unchecked` entries without a value.
fn decode_paletted(
    tag: &Tag,
    strategy: Strategy,
    default: u32,
    entry: impl Fn(&Tag) -> Option<u32>,
    entries: Entries,
    partial: impl FnOnce(String),
) -> std::result::Result<(PalettedContainer, Option<PaletteError>), String> {
    let Some(Tag::List(names)) = tag.get("palette") else {
        return Err("no palette".into());
    };
    let mut unknown = Vec::new();
    let mut palette = Vec::with_capacity(names.len());
    for tag in names {
        palette.push(match entry(tag) {
            Some(id) => id,
            None => {
                unknown.push(text(Some(tag)).or_else(|| text(tag.get("id"))));
                default
            }
        });
    }
    let words: Option<Vec<u64>> = match tag.get("data") {
        Some(Tag::LongArray(data)) => Some(data.iter().map(|&word| word as u64).collect()),
        _ => None,
    };
    let words = words.as_deref();
    let read = match entries {
        Entries::Checked => {
            PalettedContainer::from_packed(strategy, palette, words).map(|read| (read, None))
        }
        Entries::Unchecked => {
            PalettedContainer::from_packed_unchecked(strategy, palette, words, default)
        }
    }
    .map_err(|error| error.to_string())?;
    if !unknown.is_empty() {
        let names: Vec<&str> = unknown
            .iter()
            .map(|name| name.as_deref().unwrap_or("(no name)"))
            .collect();
        partial(format!(
            "unknown palette entries [{}] read as the default",
            names.join(", ")
        ));
    }
    Ok(read)
}
/// The containers under `key` of the sections in range, `empty` for one without; `None` when no
/// section has one. An unreadable container is an error, as it is for vanilla.
fn read_paletted(
    root: &Tag,
    key: &str,
    (min_section, count): (i32, usize),
    empty: &PalettedContainer,
    entry: impl Fn(&Tag) -> Option<u32>,
    entries: Entries,
) -> std::result::Result<Option<Vec<PalettedContainer>>, String> {
    let Some(Tag::List(sections)) = root.get("sections") else {
        return Ok(None);
    };
    let (strategy, default) = (empty.strategy(), empty.get(0));
    let mut found: Option<Vec<PalettedContainer>> = None;
    for section in sections {
        let Some((y, index)) = section_at(section, min_section, count) else {
            continue;
        };
        let Some(tag @ Tag::Compound(_)) = section.get(key) else {
            continue;
        };
        let (container, error) =
            decode_paletted(tag, strategy, default, &entry, entries, |problem| {
                log::warn!(
                    "Sunrise: saved {} section {y} {key}: {problem}",
                    place(root)
                );
            })
            .map_err(|error| format!("section {y} {key} is unreadable: {error}"))?;
        found.get_or_insert_with(|| vec![empty.clone(); count])[index] = container;
        if let Some(error) = error {
            log::error!(
                "Sunrise: saved {} section {y} {key} has entries without a value, which read as the default: {error}",
                place(root)
            );
        }
    }
    Ok(found)
}

/// The noise biomes of a record for a level of `count` sections from `min_section` up.
pub(super) fn read_noise_biomes(
    root: &Tag,
    min_section: i32,
    count: usize,
    biomes: &Biomes,
) -> std::result::Result<Option<NoiseBiomes>, String> {
    let read = read_containers(
        root,
        "noise_biomes",
        NOISE_BIOME_STRATEGY,
        min_section,
        count,
        biomes,
    )?;
    Ok(read.map(|sections| NoiseBiomes {
        min_section,
        sections,
    }))
}

/// The noise biomes a chunk gives to its own biomes step and its neighbours'.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Cells {
    pub(crate) noise: NoiseBiomes,
    /// The quarts over the top one, by `z * 4 + x`; `None` for one without a value.
    above: [Option<u16>; 16],
    /// Whether `noise` is what the record holds, rather than its blocks' biomes.
    pub(super) kept: bool,
}
impl Cells {
    /// Those of a chunk that holds noise biomes, whose edge quarts go on past its ends.
    pub(super) fn of_noise(noise: NoiseBiomes) -> Self {
        let highest = noise.sections.last().expect("a level has sections");
        let above = std::array::from_fn(|i| highest.value(3 << 4 | i).map(|biome| biome as u16));
        Self {
            noise,
            above,
            kept: true,
        }
    }
    /// Those of a chunk without: the biome at each quart's lowest block, whose Y is clamped to the
    /// chunk, so its highest blocks answer for the quarts over it.
    pub(super) fn of_blocks<'a>(
        min_section: i32,
        blocks: impl IntoIterator<Item = &'a PalettedContainer>,
    ) -> Self {
        let blocks: Vec<_> = blocks.into_iter().collect();
        let highest = blocks.last().expect("a level has sections");
        Self {
            above: std::array::from_fn(|i| {
                let block = crate::chunk::index(i as i32 % 4 * 4, 15, i as i32 / 4 * 4);
                highest.value(block).map(|biome| biome as u16)
            }),
            noise: NoiseBiomes {
                min_section,
                sections: blocks.into_iter().map(origin_cells).collect(),
            },
            kept: false,
        }
    }
    /// The biome at a world quart, its X and Z taken in the chunk; `None` for one without a value.
    pub(super) fn get(&self, [qx, qy, qz]: [i32; 3]) -> Option<u16> {
        let column = ((qz & 3) << 2 | (qx & 3)) as usize;
        let row = (qy - self.noise.min_section * 4).max(0) as usize;
        match self.noise.sections.get(row / 4) {
            Some(cells) => cells
                .value((row & 3) << 4 | column)
                .map(|biome| biome as u16),
            None => self.above[column],
        }
    }
    /// Whether some cell has no value.
    pub(super) fn has_missing(&self) -> bool {
        self.above.contains(&None) || self.noise.sections.iter().any(|cells| cells.has_missing())
    }
}
fn origin_cells(blocks: &PalettedContainer) -> PalettedContainer {
    if let Some(biome) = blocks.uniform() {
        return PalettedContainer::new(NOISE_BIOME_STRATEGY, biome);
    }
    let origin = |cell: usize| {
        let [x, y, z] = [cell & 3, cell >> 4, cell >> 2 & 3].map(|quart| quart as i32 * 4);
        crate::chunk::index(x, y, z)
    };
    let cells: [u32; 64] = std::array::from_fn(|cell| blocks.get(origin(cell)));
    PalettedContainer::from_values(NOISE_BIOME_STRATEGY, &cells)
        .with_missing(|cell| blocks.value(origin(cell)).is_none())
}

/// A saved section's Y and its index among the `count` sections from `min_section` up.
pub(super) fn section_at(section: &Tag, min_section: i32, count: usize) -> Option<(i64, usize)> {
    let y = number(section.get("Y"))?;
    let index = usize::try_from(y.checked_sub(i64::from(min_section))?).ok()?;
    (index < count).then_some((y, index))
}

/// Names a record's chunk in a log line.
pub(super) fn place(root: &Tag) -> String {
    let coordinate = |key| number(root.get(key)).map_or_else(|| "?".to_owned(), |v| v.to_string());
    format!("chunk {} {}", coordinate("xPos"), coordinate("zPos"))
}
