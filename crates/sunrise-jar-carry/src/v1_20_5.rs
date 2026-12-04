//! Minecraft 1.20.5: item stacks became components; a recipe result names its item as `id`.
use crate::Version;
use serde_json::Value;

/// The first Minecraft version with this format.
pub const VERSION: Version = Version::new(1, 20, 5);

/// A recipe result naming its item as `item`, as before 1.20.5; 26.3 reads only `id`
/// (or a bare id), and a recipe it can't decode fails the whole data load.
pub fn result_before_1_20_5(recipe: &Value) -> bool {
    let r = &recipe["result"];
    r.get("item").is_some() && r.get("id").is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_result_naming_item_is_the_old_form() {
        assert!(result_before_1_20_5(&json!({"result": {"item": "m:a"}})));
        assert!(!result_before_1_20_5(&json!({"result": {"id": "m:a"}})));
        assert!(!result_before_1_20_5(&json!({"result": "m:a"})));
    }
}
