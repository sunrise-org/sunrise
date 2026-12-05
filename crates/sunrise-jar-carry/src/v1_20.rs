//! Minecraft 1.20: the legacy `smithing` recipe was gone for good (`smithing_transform` and `smithing_trim`).
use crate::Version;
use serde_json::Value;

/// The first Minecraft version with this format.
pub const VERSION: Version = Version::new(1, 20, 0);

/// The pre-1.20 `minecraft:smithing` recipe (base and addition, no template): 26.3 has no serializer
/// for it, so a recipe of this type fails its data load, and no `smithing_transform` stands for it
/// without picking a template.
pub fn legacy_smithing(kind: &str) -> bool {
    kind.strip_prefix("minecraft:").unwrap_or(kind) == "smithing"
}

/// A font without its `legacy_unicode` providers (the glyph pages 1.19 and before read), which 26.3 has
/// no reader for. How many went.
pub fn font(v: &mut Value) -> usize {
    let Some(Value::Array(providers)) = v.get_mut("providers") else {
        return 0;
    };
    let before = providers.len();
    providers.retain(|p| {
        p["type"]
            .as_str()
            .map(|t| t.strip_prefix("minecraft:").unwrap_or(t))
            != Some("legacy_unicode")
    });
    before - providers.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_unicode_providers_go() {
        let mut v = json!({"providers": [{"type": "bitmap", "file": "m:a.png", "chars": ["a"]},
            {"type": "legacy_unicode", "sizes": "m:sizes.bin", "template": "m:p%s.png"}]});
        assert_eq!(font(&mut v), 1);
        assert_eq!(v["providers"].as_array().unwrap().len(), 1);
        assert_eq!(font(&mut v), 0);
    }

    #[test]
    fn only_the_template_less_smithing_is_legacy() {
        assert!(legacy_smithing("minecraft:smithing"));
        assert!(legacy_smithing("smithing"));
        assert!(!legacy_smithing("minecraft:smithing_transform"));
        assert!(!legacy_smithing("m:smithing"));
    }
}
