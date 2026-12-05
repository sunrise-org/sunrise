//! Minecraft 1.20: the legacy `smithing` recipe was gone for good (`smithing_transform` and `smithing_trim`).
use crate::Version;

/// The first Minecraft version with this format.
pub const VERSION: Version = Version::new(1, 20, 0);

/// The pre-1.20 `minecraft:smithing` recipe (base and addition, no template): 26.3 has no serializer
/// for it, so a recipe of this type fails its data load, and no `smithing_transform` stands for it
/// without picking a template.
pub fn legacy_smithing(kind: &str) -> bool {
    kind.strip_prefix("minecraft:").unwrap_or(kind) == "smithing"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_template_less_smithing_is_legacy() {
        assert!(legacy_smithing("minecraft:smithing"));
        assert!(legacy_smithing("smithing"));
        assert!(!legacy_smithing("minecraft:smithing_transform"));
        assert!(!legacy_smithing("m:smithing"));
    }
}
