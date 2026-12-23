//! Enchantment definitions mods register into the data-loaded enchantment registry.

use super::types::EquipmentSlotGroup;

/// Vanilla `Enchantment.Cost`: the enchanting-table cost at level 1, plus a
/// per-level increment for every level above the first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, sunrise_mod_api_macros::Wire)]
pub struct EnchantmentCost {
    /// Cost at level 1.
    pub base: i32,
    /// Added for each level above the first.
    pub per_level_above_first: i32,
}

impl EnchantmentCost {
    /// A cost of `base` at level 1, increasing by `per_level_above_first` each
    /// further level.
    pub const fn new(base: i32, per_level_above_first: i32) -> Self {
        Self {
            base,
            per_level_above_first,
        }
    }
}

/// An enchantment a mod registers. Fields match vanilla's data-driven
/// enchantment definition.
///
/// A bare `id` path uses the registering mod's namespace; `namespace:path` is
/// kept as given. The `minecraft` namespace is refused at registration.
#[derive(Clone, Debug, PartialEq, sunrise_mod_api_macros::Wire)]
#[non_exhaustive]
pub struct EnchantmentDefinition {
    /// Bare path, or explicit `namespace:path`. The `minecraft` namespace is
    /// refused at registration.
    pub id: String,
    /// Translation key for the enchantment name. Empty means
    /// `enchantment.<namespace>.<path>`.
    pub description_key: String,
    /// Item ids or `#item-tags` this enchantment can apply to. Must be
    /// non-empty.
    pub supported_items: Vec<String>,
    /// Item ids or `#item-tags` for which this enchantment is primary, when
    /// they differ from [`Self::supported_items`].
    pub primary_items: Option<Vec<String>>,
    /// Relative weight in the enchanting table. Must be in `1..=1024`.
    pub weight: u32,
    /// Highest level this enchantment can reach. Must be in `1..=255`.
    pub max_level: u32,
    /// Minimum enchanting-table cost.
    pub min_cost: EnchantmentCost,
    /// Maximum enchanting-table cost.
    pub max_cost: EnchantmentCost,
    /// Anvil repair/combine cost per level.
    pub anvil_cost: u32,
    /// Equipment slot groups this enchantment occupies. Must be non-empty.
    pub slots: Vec<EquipmentSlotGroup>,
    /// Enchantment ids or `#enchantment-tags` this enchantment cannot coexist
    /// with.
    pub exclusive_set: Vec<String>,
    /// Vanilla enchantment `effects` component-map JSON object text, bound by
    /// the existing effect decoder at load. `None` means no effects.
    pub effects_json: Option<String>,
}

impl EnchantmentDefinition {
    /// A definition for `id` with vanilla-like defaults: empty
    /// `description_key`, empty `supported_items`, no `primary_items`,
    /// `weight` 1, `max_level` 1, `min_cost` and `max_cost` of
    /// `EnchantmentCost::new(1, 0)`, `anvil_cost` 1, `slots` of
    /// [`EquipmentSlotGroup::Any`], empty `exclusive_set`, and no
    /// `effects_json`.
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            description_key: String::new(),
            supported_items: Vec::new(),
            primary_items: None,
            weight: 1,
            max_level: 1,
            min_cost: EnchantmentCost::new(1, 0),
            max_cost: EnchantmentCost::new(1, 0),
            anvil_cost: 1,
            slots: vec![EquipmentSlotGroup::Any],
            exclusive_set: Vec::new(),
            effects_json: None,
        }
    }
}

/// Check that `definition` can be registered. Error strings name the offending
/// field and value. Registration validation is engine-side.
// hidden: engine registration validation; mods register definitions through Registrar.
#[doc(hidden)]
pub fn validate_enchantment_definition(
    definition: &EnchantmentDefinition,
) -> Result<(), String> {
    if !(1..=1024).contains(&definition.weight) {
        return Err(format!("weight {} is outside 1..=1024", definition.weight));
    }
    if !(1..=255).contains(&definition.max_level) {
        return Err(format!(
            "max_level {} is outside 1..=255",
            definition.max_level
        ));
    }
    if definition.supported_items.is_empty() {
        return Err("supported_items is empty".to_string());
    }
    if definition.slots.is_empty() {
        return Err("slots is empty".to_string());
    }
    for entry in &definition.supported_items {
        if !is_valid_holder_entry(entry) {
            return Err(format!(
                "supported_items entry {entry:?} is not a valid namespaced id or #tag"
            ));
        }
    }
    if let Some(primary) = &definition.primary_items {
        for entry in primary {
            if !is_valid_holder_entry(entry) {
                return Err(format!(
                    "primary_items entry {entry:?} is not a valid namespaced id or #tag"
                ));
            }
        }
    }
    for entry in &definition.exclusive_set {
        if !is_valid_holder_entry(entry) {
            return Err(format!(
                "exclusive_set entry {entry:?} is not a valid namespaced id or #tag"
            ));
        }
    }
    if let Some(effects) = &definition.effects_json {
        match serde_json::from_str::<serde_json::Value>(effects) {
            Ok(serde_json::Value::Object(_)) => {}
            Ok(_) => {
                return Err(format!("effects_json {effects:?} is not a JSON object"));
            }
            Err(error) => {
                return Err(format!(
                    "effects_json {effects:?} is not valid JSON: {error}"
                ));
            }
        }
    }
    Ok(())
}

fn is_valid_holder_entry(entry: &str) -> bool {
    let id = entry.strip_prefix('#').unwrap_or(entry);
    crate::Identifier::parse_namespaced(id).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_definition() -> EnchantmentDefinition {
        let mut definition = EnchantmentDefinition::new("modid:sharpness");
        definition.supported_items = vec!["minecraft:diamond_sword".to_string()];
        definition
    }

    #[test]
    fn ok_definition_passes() {
        validate_enchantment_definition(&ok_definition()).expect("valid definition");
    }

    #[test]
    fn weight_zero_refuses() {
        let mut definition = ok_definition();
        definition.weight = 0;
        let error = validate_enchantment_definition(&definition).unwrap_err();
        assert!(error.contains("weight"), "{error}");
    }

    #[test]
    fn max_level_zero_refuses() {
        let mut definition = ok_definition();
        definition.max_level = 0;
        let error = validate_enchantment_definition(&definition).unwrap_err();
        assert!(error.contains("max_level"), "{error}");
    }

    #[test]
    fn max_level_256_refuses() {
        let mut definition = ok_definition();
        definition.max_level = 256;
        let error = validate_enchantment_definition(&definition).unwrap_err();
        assert!(error.contains("max_level"), "{error}");
    }

    #[test]
    fn empty_supported_refuses() {
        let mut definition = ok_definition();
        definition.supported_items.clear();
        let error = validate_enchantment_definition(&definition).unwrap_err();
        assert!(error.contains("supported_items"), "{error}");
    }

    #[test]
    fn empty_slots_refuses() {
        let mut definition = ok_definition();
        definition.slots.clear();
        let error = validate_enchantment_definition(&definition).unwrap_err();
        assert!(error.contains("slots"), "{error}");
    }

    #[test]
    fn bad_holder_entry_refuses() {
        let mut definition = ok_definition();
        definition.supported_items = vec!["Not A Valid Id".to_string()];
        let error = validate_enchantment_definition(&definition).unwrap_err();
        assert!(error.contains("supported_items"), "{error}");
    }

    #[test]
    fn bad_effects_json_refuses() {
        let mut definition = ok_definition();
        definition.effects_json = Some("[1, 2]".to_string());
        let error = validate_enchantment_definition(&definition).unwrap_err();
        assert!(error.contains("effects_json"), "{error}");
    }
}
