//! Upgrade metadata of a chunk that reruns some generation statuses, and the
//! below-zero block transformations. Scheduling remains owned by the caller.
use std::io;
use {
    crate::{chunk_status::ChunkStatus, compression::invalid, datafix::dynamic::as_bool_opt},
    sunrise_core::nbt::Tag,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetroGen {
    target: ChunkStatus,
    statuses_to_rerun: Vec<ChunkStatus>,
    has_below_zero: bool,
    missing_bedrock: Vec<u64>,
}
impl RetroGen {
    pub fn new(
        target: ChunkStatus,
        statuses_to_rerun: Vec<ChunkStatus>,
        has_below_zero: bool,
        mut missing_bedrock: Vec<u64>,
    ) -> io::Result<Self> {
        if target == ChunkStatus::Empty {
            return Err(invalid("retrogen target status cannot be empty"));
        }
        if statuses_to_rerun.contains(&ChunkStatus::Empty) {
            return Err(invalid("retrogen cannot rerun the empty status"));
        }
        while missing_bedrock.last() == Some(&0) {
            missing_bedrock.pop();
        }
        Ok(Self {
            target,
            statuses_to_rerun,
            has_below_zero,
            missing_bedrock,
        })
    }
    pub fn target_status(&self) -> ChunkStatus {
        self.target
    }
    pub fn statuses_to_rerun(&self) -> &[ChunkStatus] {
        &self.statuses_to_rerun
    }
    pub fn has_below_zero_retrogen(&self) -> bool {
        self.has_below_zero
    }
    /// The status a chunk has once `status` is done: later ones that need no rerun count, up to the target.
    pub fn next_status(&self, mut status: ChunkStatus) -> ChunkStatus {
        while status < self.target {
            match status.next() {
                Some(next) if !self.statuses_to_rerun.contains(&next) => status = next,
                _ => return status,
            }
        }
        self.target
    }
    /// Whether the light saved with the chunk is still valid.
    pub fn keeps_light(&self) -> bool {
        self.target >= ChunkStatus::InitializeLight
            && !self
                .statuses_to_rerun
                .contains(&ChunkStatus::InitializeLight)
    }
    pub fn has_bedrock_holes(&self) -> bool {
        !self.missing_bedrock.is_empty()
    }
    pub fn has_bedrock_hole(&self, x: i32, z: i32) -> bool {
        let index = ((z & 15) * 16 + (x & 15)) as usize;
        self.missing_bedrock
            .get(index / 64)
            .is_some_and(|word| word & (1_u64 << (index % 64)) != 0)
    }
    pub fn from_nbt(tag: &Tag) -> io::Result<Self> {
        if !matches!(tag, Tag::Compound(_)) {
            return Err(invalid("retrogen is not a compound"));
        }
        let target = ChunkStatus::from_nbt(
            tag.get("target_status")
                .ok_or_else(|| invalid("missing retrogen target status"))?,
        )?;
        let statuses_to_rerun = status_list(
            tag.get("statuses_to_rerun")
                .ok_or_else(|| invalid("missing retrogen statuses to rerun"))?,
        )?;
        // Optional, but not lenient: a present value that is not a number is an error.
        let has_below_zero = match tag.get("has_below_zero_retrogen") {
            value @ Some(_) => as_bool_opt(value)
                .ok_or_else(|| invalid("retrogen has_below_zero_retrogen is not a boolean"))?,
            None => false,
        };
        // The native optional field is lenient: an invalid stream is absent.
        let words = tag
            .get("missing_bedrock")
            .and_then(long_stream)
            .unwrap_or_default();
        Self::new(target, statuses_to_rerun, has_below_zero, words)
    }
    pub fn to_nbt(&self) -> Tag {
        let statuses = self.statuses_to_rerun.iter().map(|status| status.to_nbt());
        let mut fields = vec![
            ("target_status", self.target.to_nbt()),
            ("statuses_to_rerun", Tag::List(statuses.collect())),
        ];
        if self.has_below_zero {
            fields.push(("has_below_zero_retrogen", Tag::Byte(1)));
        }
        if self.has_bedrock_holes() {
            fields.push((
                "missing_bedrock",
                Tag::LongArray(
                    self.missing_bedrock
                        .iter()
                        .map(|word| *word as i64)
                        .collect(),
                ),
            ));
        }
        Tag::compound(fields)
    }
}
/// `NbtOps` reads the primitive arrays as lists too, so an empty one lists no statuses.
fn status_list(tag: &Tag) -> io::Result<Vec<ChunkStatus>> {
    match tag {
        Tag::List(values) => values.iter().map(ChunkStatus::from_nbt).collect(),
        Tag::ByteArray(values) if values.is_empty() => Ok(Vec::new()),
        Tag::IntArray(values) if values.is_empty() => Ok(Vec::new()),
        Tag::LongArray(values) if values.is_empty() => Ok(Vec::new()),
        _ => Err(invalid("retrogen statuses to rerun are not a status list")),
    }
}
fn long_stream(tag: &Tag) -> Option<Vec<u64>> {
    match tag {
        Tag::LongArray(words) => Some(words.iter().map(|v| *v as u64).collect()),
        Tag::IntArray(words) => Some(words.iter().map(|v| i64::from(*v) as u64).collect()),
        Tag::ByteArray(words) => Some(words.iter().map(|v| i64::from(*v as i8) as u64).collect()),
        Tag::List(words) => words
            .iter()
            .map(|word| {
                Some(match word {
                    Tag::Byte(v) => i64::from(*v) as u64,
                    Tag::Short(v) => i64::from(*v) as u64,
                    Tag::Int(v) => i64::from(*v) as u64,
                    Tag::Long(v) => *v as u64,
                    Tag::Float(v) => (f32::from_bits(*v) as i64) as u64,
                    Tag::Double(v) => (f64::from_bits(*v) as i64) as u64,
                    _ => return None,
                })
            })
            .collect(),
        _ => None,
    }
}

impl RetroGen {
    /// Replace the legacy five-layer bedrock band in a resident proto-chunk.
    /// Local X/Z positions and native X-fastest traversal preserve write order.
    pub fn replace_old_bedrock<B: crate::worldgen::terrain::TerrainBlockStates>(
        chunk: &mut crate::worldgen::terrain::TerrainChunk<'_, B>,
    ) -> Result<(), crate::worldgen::terrain::TerrainError> {
        use crate::worldgen::terrain::TerrainError;
        let bedrock = chunk
            .registry()
            .default_state("minecraft:bedrock")
            .ok_or(TerrainError::InvalidState)?;
        let deepslate = chunk
            .registry()
            .default_state("minecraft:deepslate")
            .ok_or(TerrainError::InvalidState)?;
        for z in 0..16 {
            for y in 0..5 {
                for x in 0..16 {
                    if chunk.same_block(chunk.block(x, y, z), bedrock) {
                        chunk.set_block_worldgen(x, y, z, deepslate)?;
                    }
                }
            }
        }
        Ok(())
    }
    /// Clear marked columns through the supplied chunk's current generation
    /// height. The installed upgrade and this mask need not be the same object.
    pub fn apply_bedrock_mask<B: crate::worldgen::terrain::TerrainBlockStates>(
        &self,
        chunk: &mut crate::worldgen::terrain::TerrainChunk<'_, B>,
    ) -> Result<(), crate::worldgen::terrain::TerrainError> {
        use crate::worldgen::terrain::TerrainError;
        let air = chunk
            .registry()
            .default_state("minecraft:air")
            .ok_or(TerrainError::MissingAir)?;
        let (min_y, height) = chunk.height_for_generation();
        let max_y = min_y.wrapping_add(height).wrapping_sub(1);
        for x in 0..16 {
            for z in 0..16 {
                if self.has_bedrock_hole(x, z) {
                    for y in min_y..=max_y {
                        chunk.set_block_worldgen(x, y, z, air)?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// The native decoration decision is captured when the resolver is created.
/// Removing upgrade metadata afterwards does not unwrap an existing resolver.
/// Candidate sampling runs before deciding whether to read an old column biome;
/// eligibility comes from the bound `generated_in_below_zero_retrogen` tag.
pub struct RetrogenBiomeResolver<F> {
    upgrading: bool,
    resolve: F,
}
impl<F> RetrogenBiomeResolver<F> {
    pub fn new<T, E>(upgrading: bool, resolve: F) -> Self
    where
        F: FnMut([i32; 3]) -> Result<T, E>,
    {
        Self { upgrading, resolve }
    }
    pub fn sample<T, E>(
        &mut self,
        quart: [i32; 3],
        biome_key: impl FnOnce(&T) -> Option<&str>,
        generated_in_below_zero_retrogen: impl FnOnce(&str) -> bool,
        old_biome: impl FnOnce([i32; 3]) -> Result<T, E>,
    ) -> Result<T, E>
    where
        F: FnMut([i32; 3]) -> Result<T, E>,
    {
        let candidate = (self.resolve)(quart)?;
        if !self.upgrading || biome_key(&candidate).is_some_and(generated_in_below_zero_retrogen) {
            Ok(candidate)
        } else {
            old_biome([quart[0], 0, quart[2]])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ChunkStatus as S;

    fn string(name: &str) -> Tag {
        Tag::String(name.into())
    }
    fn retrogen(target: S, rerun: &[S]) -> RetroGen {
        RetroGen::new(target, rerun.to_vec(), false, Vec::new()).unwrap()
    }

    #[test]
    fn biome_upgrade_round_trips_tag_exact() {
        let tag = Tag::compound([
            ("target_status", string("minecraft:full")),
            (
                "statuses_to_rerun",
                Tag::List(vec![string("minecraft:biomes")]),
            ),
        ]);
        let data = RetroGen::from_nbt(&tag).unwrap();
        assert_eq!(data, retrogen(S::Full, &[S::Biomes]));
        assert_eq!(data.target_status(), S::Full);
        assert_eq!(data.statuses_to_rerun(), [S::Biomes]);
        assert!(!data.has_below_zero_retrogen() && !data.has_bedrock_holes());
        assert_eq!(data.to_nbt(), tag);
    }

    #[test]
    fn below_zero_upgrade_round_trips_tag_exact() {
        let tag = Tag::compound([
            ("target_status", string("minecraft:spawn")),
            (
                "statuses_to_rerun",
                Tag::List(vec![
                    string("minecraft:noise_biomes"),
                    string("minecraft:biomes"),
                    string("minecraft:terrain"),
                    string("minecraft:features"),
                ]),
            ),
            ("has_below_zero_retrogen", Tag::Byte(1)),
            ("missing_bedrock", Tag::LongArray(vec![0, i64::MIN | 1])),
        ]);
        let data = RetroGen::from_nbt(&tag).unwrap();
        let rerun = [S::NoiseBiomes, S::Biomes, S::Terrain, S::Features];
        assert_eq!(data.statuses_to_rerun(), rerun);
        assert!(data.has_below_zero_retrogen());
        for z in 0..16 {
            for x in 0..16 {
                let hole = [(0, 4), (15, 7)].contains(&(x, z));
                assert_eq!(data.has_bedrock_hole(x, z), hole, "{x} {z}");
            }
        }
        assert_eq!(data.to_nbt(), tag);
    }

    /// `base` with `key` replaced, or removed for `None`.
    fn with(key: &str, value: Option<Tag>) -> Tag {
        let mut fields = vec![
            ("target_status", string("full")),
            ("statuses_to_rerun", Tag::List(vec![string("biomes")])),
        ];
        fields.retain(|(name, _)| *name != key);
        fields.extend(value.map(|value| (key, value)));
        Tag::compound(fields)
    }

    #[test]
    fn required_fields_reject_missing_and_empty_statuses() {
        assert!(RetroGen::from_nbt(&string("full")).is_err());
        for key in ["target_status", "statuses_to_rerun"] {
            assert!(RetroGen::from_nbt(&with(key, None)).is_err(), "{key}");
            for bad in [Tag::Int(1), string("empty"), string("sunrise:full")] {
                let list = Tag::List(vec![string("biomes"), bad.clone()]);
                for value in [bad, list] {
                    assert!(
                        RetroGen::from_nbt(&with(key, Some(value))).is_err(),
                        "{key}"
                    );
                }
            }
        }
        assert!(RetroGen::new(S::Empty, vec![S::Biomes], false, Vec::new()).is_err());
        assert!(RetroGen::new(S::Full, vec![S::Biomes, S::Empty], false, Vec::new()).is_err());
        for none in [
            Tag::List(Vec::new()),
            Tag::ByteArray(Vec::new()),
            Tag::IntArray(Vec::new()),
            Tag::LongArray(Vec::new()),
        ] {
            let data = RetroGen::from_nbt(&with("statuses_to_rerun", Some(none))).unwrap();
            assert_eq!(data, retrogen(S::Full, &[]));
        }
        let numbers = Some(Tag::IntArray(vec![1]));
        assert!(RetroGen::from_nbt(&with("statuses_to_rerun", numbers)).is_err());
    }

    #[test]
    fn optional_fields_default_and_only_bedrock_is_lenient() {
        let flag = |value| RetroGen::from_nbt(&with("has_below_zero_retrogen", value));
        assert!(!flag(None).unwrap().has_below_zero_retrogen());
        for (value, expected) in [
            (Tag::Byte(0), false),
            (Tag::Byte(-1), true),
            (Tag::Int(256), true),
            (Tag::Double(0.5f64.to_bits()), true),
            (Tag::Double((-0.0f64).to_bits()), false),
        ] {
            assert_eq!(
                flag(Some(value)).unwrap().has_below_zero_retrogen(),
                expected
            );
        }
        for bad in [string("true"), Tag::List(vec![Tag::Byte(1)])] {
            assert!(flag(Some(bad)).is_err());
        }
        assert_eq!(
            flag(Some(Tag::Byte(0)))
                .unwrap()
                .to_nbt()
                .get("has_below_zero_retrogen"),
            None
        );

        let bedrock = |value| RetroGen::from_nbt(&with("missing_bedrock", Some(value))).unwrap();
        assert!(!bedrock(string("holes")).has_bedrock_holes());
        assert!(!bedrock(Tag::LongArray(vec![0, 0])).has_bedrock_holes());
        assert_eq!(
            bedrock(Tag::LongArray(vec![1, 0]))
                .to_nbt()
                .get("missing_bedrock"),
            Some(&Tag::LongArray(vec![1]))
        );
    }

    #[test]
    fn next_status_skips_what_needs_no_rerun_up_to_the_target() {
        let upgrade = retrogen(S::Full, &[S::Biomes]);
        for (done, next) in [
            (S::Empty, S::NoiseBiomes),
            (S::NoiseBiomes, S::NoiseBiomes),
            (S::Biomes, S::Full),
            (S::Light, S::Full),
            (S::Full, S::Full),
        ] {
            assert_eq!(upgrade.next_status(done), next, "{done:?}");
        }
        let terrain = retrogen(S::Terrain, &[S::Biomes]);
        assert_eq!(terrain.next_status(S::NoiseBiomes), S::NoiseBiomes);
        assert_eq!(terrain.next_status(S::Biomes), S::Terrain);
        assert_eq!(terrain.next_status(S::Features), S::Terrain);
        let below_zero = retrogen(S::Spawn, &[S::Terrain, S::Features]);
        for (done, next) in [
            (S::Empty, S::Biomes),
            (S::Biomes, S::Biomes),
            (S::Terrain, S::Terrain),
            (S::Features, S::Spawn),
            (S::Full, S::Spawn),
        ] {
            assert_eq!(below_zero.next_status(done), next, "{done:?}");
        }
    }

    #[test]
    fn light_is_kept_when_it_was_done_and_does_not_rerun() {
        assert!(retrogen(S::Full, &[S::Biomes]).keeps_light());
        assert!(retrogen(S::InitializeLight, &[S::Features]).keeps_light());
        assert!(!retrogen(S::Features, &[S::Biomes]).keeps_light());
        assert!(!retrogen(S::Full, &[S::Features, S::InitializeLight]).keeps_light());
    }
}
