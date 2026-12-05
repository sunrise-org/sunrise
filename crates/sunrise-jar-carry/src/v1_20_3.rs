//! Minecraft 1.20.3: the `grass` block and item became `short_grass`.
use crate::Version;
use serde_json::Value;

/// The first Minecraft version with this format.
pub const VERSION: Version = Version::new(1, 20, 3);

/// Block and item ids 1.20.3 renamed: `minecraft:grass` (the plant, not `grass_block`) is
/// `minecraft:short_grass`.
const RENAMED_IDS: [(&str, &str); 1] = [("minecraft:grass", "minecraft:short_grass")];

/// Every string of a data file that is a renamed id set to the new one, in place; whether any was.
pub fn renamed_ids(v: &mut Value) -> bool {
    match v {
        Value::String(s) => match RENAMED_IDS.iter().find(|(old, _)| s == old) {
            Some((_, new)) => {
                *s = (*new).to_owned();
                true
            }
            None => false,
        },
        Value::Array(a) => a.iter_mut().fold(false, |c, x| renamed_ids(x) | c),
        Value::Object(o) => o.values_mut().fold(false, |c, x| renamed_ids(x) | c),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn grass_is_short_grass_but_the_block_is_not() {
        let mut v = json!({"key": {"g": "minecraft:grass", "b": "minecraft:grass_block"},
            "values": ["minecraft:grass", "#minecraft:grass", "m:grass"]});
        assert!(renamed_ids(&mut v));
        assert_eq!(
            v,
            json!({"key": {"g": "minecraft:short_grass", "b": "minecraft:grass_block"},
            "values": ["minecraft:short_grass", "#minecraft:grass", "m:grass"]})
        );
        assert!(!renamed_ids(&mut v));
    }
}
