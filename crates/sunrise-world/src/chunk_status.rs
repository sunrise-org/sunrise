//! Pinned generation-status identities and ordering. A status describes progress;
//! assigning one does not execute its generation task or implement lighting.
use std::io;
use {
    crate::{compression::invalid, heightmap::HeightmapType},
    sunrise_core::nbt::Tag,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum ChunkStatus {
    #[default]
    Empty,
    StructureStarts,
    StructureReferences,
    NoiseBiomes,
    Biomes,
    Terrain,
    Features,
    InitializeLight,
    Light,
    Spawn,
    Full,
}
impl ChunkStatus {
    pub const MAX_STRUCTURE_DISTANCE: i32 = 8;
    pub const FINAL_HEIGHTMAPS: [HeightmapType; 4] = [
        HeightmapType::WorldSurface,
        HeightmapType::OceanFloor,
        HeightmapType::MotionBlocking,
        HeightmapType::MotionBlockingNoLeaves,
    ];
    pub const ALL: [Self; 11] = [
        Self::Empty,
        Self::StructureStarts,
        Self::StructureReferences,
        Self::NoiseBiomes,
        Self::Biomes,
        Self::Terrain,
        Self::Features,
        Self::InitializeLight,
        Self::Light,
        Self::Spawn,
        Self::Full,
    ];
    pub fn index(self) -> usize {
        self as usize
    }
    pub fn parent(self) -> Self {
        Self::ALL[self.index().saturating_sub(1)]
    }
    /// The status generated after this one; `None` for a full chunk.
    pub fn next(self) -> Option<Self> {
        Self::ALL.get(self.index() + 1).copied()
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Empty => "minecraft:empty",
            Self::StructureStarts => "minecraft:structure_starts",
            Self::StructureReferences => "minecraft:structure_references",
            Self::NoiseBiomes => "minecraft:noise_biomes",
            Self::Biomes => "minecraft:biomes",
            Self::Terrain => "minecraft:terrain",
            Self::Features => "minecraft:features",
            Self::InitializeLight => "minecraft:initialize_light",
            Self::Light => "minecraft:light",
            Self::Spawn => "minecraft:spawn",
            Self::Full => "minecraft:full",
        }
    }
    /// Registry-codec lookup: unknown or invalid identifiers are errors.
    pub fn parse(name: &str) -> io::Result<Self> {
        let path = match name.split_once(':') {
            Some(("" | "minecraft", path)) => path,
            None => name,
            _ => return Err(invalid("unknown chunk status namespace")),
        };
        Self::ALL
            .into_iter()
            .find(|status| status.name().strip_prefix("minecraft:") == Some(path))
            .ok_or_else(|| invalid("unknown chunk status"))
    }
    /// Direct native byName lookup uses the registry's empty-status fallback.
    pub fn by_name(name: &str) -> Self {
        Self::parse(name).unwrap_or_default()
    }
    pub fn from_nbt(tag: &Tag) -> io::Result<Self> {
        let Tag::String(name) = tag else {
            return Err(invalid("chunk status is not a string"));
        };
        Self::parse(
            &name
                .to_string()
                .map_err(|error| invalid(error.to_string()))?,
        )
    }
    pub fn to_nbt(self) -> Tag {
        Tag::String(self.name().into())
    }
    pub fn is_level_chunk(self) -> bool {
        self == Self::Full
    }
    pub fn heightmaps(self) -> &'static [HeightmapType] {
        if self >= Self::Terrain {
            &Self::FINAL_HEIGHTMAPS
        } else {
            &[HeightmapType::WorldSurfaceWg, HeightmapType::OceanFloorWg]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORDER: [&str; 11] = [
        "minecraft:empty",
        "minecraft:structure_starts",
        "minecraft:structure_references",
        "minecraft:noise_biomes",
        "minecraft:biomes",
        "minecraft:terrain",
        "minecraft:features",
        "minecraft:initialize_light",
        "minecraft:light",
        "minecraft:spawn",
        "minecraft:full",
    ];

    #[test]
    fn statuses_keep_the_26_4_order_and_names() {
        assert_eq!(ChunkStatus::ALL.map(ChunkStatus::name), ORDER);
        for (index, status) in ChunkStatus::ALL.into_iter().enumerate() {
            assert_eq!(status.index(), index);
            assert_eq!(status.next(), ChunkStatus::ALL.get(index + 1).copied());
            assert_eq!(status.next().map_or(status, ChunkStatus::parent), status);
        }
        assert!(ChunkStatus::ALL.is_sorted());
        assert_eq!(
            ChunkStatus::StructureReferences.next(),
            Some(ChunkStatus::NoiseBiomes)
        );
        assert_eq!(ChunkStatus::NoiseBiomes.next(), Some(ChunkStatus::Biomes));
        assert_eq!(ChunkStatus::Full.next(), None);
        assert_eq!(ChunkStatus::Empty.parent(), ChunkStatus::Empty);
    }

    #[test]
    fn statuses_parse_with_or_without_the_vanilla_namespace() {
        for status in ChunkStatus::ALL {
            let path = status.name().strip_prefix("minecraft:").unwrap();
            for name in [
                status.name().to_owned(),
                path.to_owned(),
                format!(":{path}"),
            ] {
                assert_eq!(ChunkStatus::parse(&name).unwrap(), status);
            }
            assert_eq!(ChunkStatus::from_nbt(&status.to_nbt()).unwrap(), status);
        }
        for name in [
            "",
            "sunrise:noise_biomes",
            "minecraft:noise",
            "NOISE_BIOMES",
        ] {
            assert!(ChunkStatus::parse(name).is_err(), "{name}");
            assert_eq!(ChunkStatus::by_name(name), ChunkStatus::Empty);
        }
        assert!(ChunkStatus::from_nbt(&Tag::Int(3)).is_err());
    }

    #[test]
    fn noise_biomes_keep_the_worldgen_heightmaps() {
        for status in ChunkStatus::ALL {
            let maps = status.heightmaps();
            if status < ChunkStatus::Terrain {
                assert_eq!(
                    maps,
                    [HeightmapType::WorldSurfaceWg, HeightmapType::OceanFloorWg]
                );
            } else {
                assert_eq!(maps, ChunkStatus::FINAL_HEIGHTMAPS);
            }
        }
    }
}
