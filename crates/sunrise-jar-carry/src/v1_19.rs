//! Minecraft 1.19: a dimension type holds the light a monster needs to spawn, and `infiniburn` names
//! its tag with the `#` the other tags of world generation have.
use crate::Version;
use serde_json::{Value, json};

/// The first Minecraft version with this format.
pub const VERSION: Version = Version::new(1, 19, 0);

/// A dimension type with the fields 1.19 added. 1.18.2 tested a monster's light in code: the sky
/// light under a random 0 to 31, then the light under a random 0 to 7, which is
/// `monster_spawn_light_level` uniform 0 to 7 and `monster_spawn_block_light_limit` 0; its
/// `infiniburn` was a tag id without the `#`.
pub fn dimension_type(v: &mut Value) {
    let Some(o) = v.as_object_mut() else { return };
    o.entry("monster_spawn_light_level").or_insert_with(
        || json!({"type": "minecraft:uniform", "value": {"min_inclusive": 0, "max_inclusive": 7}}),
    );
    o.entry("monster_spawn_block_light_limit")
        .or_insert_with(|| json!(0));
    if let Some(Value::String(tag)) = o.get_mut("infiniburn")
        && !tag.starts_with('#')
    {
        tag.insert(0, '#');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_1_18_dimension_type_gets_the_1_19_fields() {
        let mut v = json!({"infiniburn": "minecraft:infiniburn_overworld", "min_y": 0});
        dimension_type(&mut v);
        assert_eq!(
            v,
            json!({"infiniburn": "#minecraft:infiniburn_overworld", "min_y": 0,
                "monster_spawn_block_light_limit": 0,
                "monster_spawn_light_level": {"type": "minecraft:uniform",
                    "value": {"min_inclusive": 0, "max_inclusive": 7}}})
        );
        let kept = v.clone();
        dimension_type(&mut v);
        assert_eq!(v, kept);
    }
}
