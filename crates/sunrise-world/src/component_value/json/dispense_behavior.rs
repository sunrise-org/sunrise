//! The JSON types of `minecraft:dispense_behavior` (26.4) before its shared codec runs.
use super::{
    JsonValue, expect_holder, expect_list, expect_number, expect_record, expect_sound,
    expect_string,
};
use sunrise_core::nbt::Tag;

pub(super) fn expect(v: &JsonValue) -> Result<Tag, String> {
    expect_holder(v, behaviors)
}

/// `DispenseBehavior.LIST_CODEC`: the inline form, and a registry file's.
pub(super) fn behaviors(v: &JsonValue) -> Result<Tag, String> {
    expect_list(v, |behavior| {
        expect_record(behavior, |k, v| match k {
            "type" | "transformer" => expect_string(v).map(Some),
            "offset" => expect_list(v, expect_number).map(Some),
            "scale" | "uncertainty" | "power" => expect_number(v).map(Some),
            "sound" => expect_record(v, |k, v| match k {
                "sound" => expect_sound(v).map(Some),
                "volume" | "pitch" => expect_float_provider(v).map(Some),
                _ => Ok(None),
            })
            .map(Some),
            _ => Ok(None),
        })
    })
}

fn expect_float_provider(v: &JsonValue) -> Result<Tag, String> {
    if v.is_number() {
        return expect_number(v);
    }
    expect_record(v, |k, v| match k {
        "type" => expect_string(v).map(Some),
        "value" | "min_inclusive" | "max_exclusive" | "min" | "max" | "plateau" | "mean"
        | "deviation" => expect_number(v).map(Some),
        _ => Ok(None),
    })
}

#[cfg(test)]
mod tests {
    use super::super::optional_item_stack_from_json_with;
    use serde_json::json;

    #[test]
    fn dispense_behavior_json_is_a_reference_or_an_inline_list() {
        let decode = |value: serde_json::Value| {
            let stack = json!({
                "id": "minecraft:stone",
                "components": {"minecraft:dispense_behavior": value}
            });
            optional_item_stack_from_json_with(&stack, |_| false, &|_| true)
                .map(|stack| stack.unwrap().to_item_stack_json().unwrap())
                .map(|stack| stack["components"]["minecraft:dispense_behavior"].clone())
        };
        assert_eq!(decode(json!("shears")).unwrap(), json!("minecraft:shears"));
        let inline = json!([
            {"type": "minecraft:transform_block", "transformer": "minecraft:honeycomb"},
            {"type": "minecraft:drop_item"}
        ]);
        assert_eq!(decode(inline.clone()).unwrap(), inline);
        assert!(decode(json!({"type": "minecraft:drop_item"})).is_err());
        assert!(decode(json!([{"type": "minecraft:bogus"}])).is_err());
    }
}
