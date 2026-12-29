//! The context parameters each condition, modifier and number provider needs.
use super::{
    context::{ContextKey, ContextKeyBits},
    normalize_id,
};
use serde_json::Value;

fn entity_target_key(target: &str) -> Option<ContextKey> {
    match target {
        "this" => Some(ContextKey::ThisEntity),
        "attacker" => Some(ContextKey::AttackingEntity),
        "direct_attacker" => Some(ContextKey::DirectAttackingEntity),
        "attacking_player" => Some(ContextKey::LastDamagePlayer),
        "interacting_entity" => Some(ContextKey::InteractingEntity),
        "target_entity" => Some(ContextKey::TargetEntity),
        _ => None,
    }
}

fn block_entity_or_entity_source_key(source: &str) -> Option<ContextKey> {
    match source {
        "block_entity" => Some(ContextKey::BlockEntity),
        other => entity_target_key(other),
    }
}

/// Required context keys for `LootItemCondition.ContextUser` implementations in 26.4.
pub(super) fn condition_required_params(
    kind: &str,
    obj: &serde_json::Map<String, Value>,
) -> ContextKeyBits {
    match kind {
        "minecraft:match_tool" => ContextKeyBits::of(&[ContextKey::Tool]),
        "minecraft:match_block" => {
            let reads_block_entity = obj.contains_key("nbt")
                || ["components", "predicates"].iter().any(|field| {
                    obj.get(*field)
                        .and_then(Value::as_object)
                        .is_some_and(|matchers| !matchers.is_empty())
                });
            if reads_block_entity {
                ContextKeyBits::of(&[ContextKey::BlockState, ContextKey::BlockEntity])
            } else {
                ContextKeyBits::of(&[ContextKey::BlockState])
            }
        }
        "minecraft:damage_source_properties" => {
            ContextKeyBits::of(&[ContextKey::Origin, ContextKey::DamageSource])
        }
        "minecraft:killed_by_player" => ContextKeyBits::of(&[ContextKey::LastDamagePlayer]),
        "minecraft:enchantment_active_check" => {
            ContextKeyBits::of(&[ContextKey::EnchantmentActive])
        }
        "minecraft:location_check" | "minecraft:environment_attribute_check" => {
            ContextKeyBits::of(&[ContextKey::Origin])
        }
        "minecraft:entity_properties" | "minecraft:entity_scores" => obj
            .get("entity")
            .and_then(Value::as_str)
            .and_then(entity_target_key)
            .map_or(ContextKeyBits::EMPTY, |k| ContextKeyBits::of(&[k])),
        _ => ContextKeyBits::EMPTY,
    }
}

/// An inline SNBT boolean arrives as its number.
fn is_true(value: &Value) -> bool {
    value
        .as_bool()
        .unwrap_or_else(|| value.as_i64().is_some_and(|number| number != 0))
}

/// Required context keys for `LootItemFunction` implementations in 26.4.
pub(super) fn modifier_required_params(
    kind: &str,
    obj: &serde_json::Map<String, Value>,
) -> ContextKeyBits {
    let mut required = match kind {
        "minecraft:copy_state" => ContextKeyBits::of(&[ContextKey::BlockState]),
        "minecraft:copy_components"
            if obj.get("source").and_then(Value::as_str) == Some("tool") =>
        {
            ContextKeyBits::of(&[ContextKey::Tool])
        }
        "minecraft:copy_name" | "minecraft:copy_components" => obj
            .get("source")
            .and_then(Value::as_str)
            .and_then(block_entity_or_entity_source_key)
            .map_or(ContextKeyBits::EMPTY, |k| ContextKeyBits::of(&[k])),
        "minecraft:copy_custom_data" => match obj.get("source") {
            Some(Value::String(s)) => block_entity_or_entity_source_key(s)
                .map_or(ContextKeyBits::EMPTY, |k| ContextKeyBits::of(&[k])),
            Some(Value::Object(src)) => {
                if src
                    .get("type")
                    .and_then(Value::as_str)
                    .map(normalize_id)
                    .as_deref()
                    == Some("minecraft:context")
                {
                    src.get("target")
                        .and_then(Value::as_str)
                        .and_then(block_entity_or_entity_source_key)
                        .map_or(ContextKeyBits::EMPTY, |k| ContextKeyBits::of(&[k]))
                } else {
                    ContextKeyBits::EMPTY
                }
            }
            _ => ContextKeyBits::EMPTY,
        },
        "minecraft:enchanted_count_increase" => ContextKeyBits::of(&[ContextKey::AttackingEntity]),
        "minecraft:exploration_map" => ContextKeyBits::of(&[ContextKey::Origin]),
        "minecraft:set_name" | "minecraft:set_lore" | "minecraft:fill_player_head" => obj
            .get("entity")
            .and_then(Value::as_str)
            .and_then(entity_target_key)
            .map_or(ContextKeyBits::EMPTY, |k| ContextKeyBits::of(&[k])),
        "minecraft:enchant_randomly" | "minecraft:enchant_with_levels"
            if obj
                .get("include_additional_cost_component")
                .is_some_and(is_true) =>
        {
            ContextKeyBits::of(&[ContextKey::AdditionalCostComponentAllowed])
        }
        "minecraft:apply_bonus" => ContextKeyBits::of(&[ContextKey::Tool]),
        _ => ContextKeyBits::EMPTY,
    };

    // Nested number providers (e.g. `set_count.count`, `set_damage.damage`, `limit_count.limit`).
    for field in ["count", "damage", "limit", "levels", "amount"] {
        if let Some(sub) = obj.get(field) {
            required = required.union(number_provider_required_params(sub));
        }
    }
    required
}

fn number_provider_required_params(value: &Value) -> ContextKeyBits {
    let Value::Object(obj) = value else {
        return ContextKeyBits::EMPTY;
    };
    let kind = obj.get("type").and_then(Value::as_str).map(normalize_id);
    match kind.as_deref() {
        Some("minecraft:enchantment_level") => ContextKeyBits::of(&[ContextKey::EnchantmentLevel]),
        Some("minecraft:score") => match obj.get("target") {
            Some(Value::String(s)) => {
                entity_target_key(s).map_or(ContextKeyBits::EMPTY, |k| ContextKeyBits::of(&[k]))
            }
            Some(Value::Object(t)) => {
                if t.get("type")
                    .and_then(Value::as_str)
                    .map(normalize_id)
                    .as_deref()
                    == Some("minecraft:context")
                {
                    t.get("target")
                        .and_then(Value::as_str)
                        .and_then(entity_target_key)
                        .map_or(ContextKeyBits::EMPTY, |k| ContextKeyBits::of(&[k]))
                } else {
                    ContextKeyBits::EMPTY
                }
            }
            _ => ContextKeyBits::EMPTY,
        },
        _ => ContextKeyBits::EMPTY,
    }
}
