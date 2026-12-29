//! 26.4's serializable suggestion providers (`SerializableSuggestionTypes`).
use crate::{
    Error, Result,
    buf::{Codec, List, Reader, Str},
};
use serde_json::{Value, json};
use sunrise_core::vanilla_bytes::Writer;

/// `SerializableCustomSuggestion`: how the client completes an argument node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CustomSuggestion {
    AskServer,
    AvailableSounds,
    SummonableEntities,
    PostEffects,
    /// `SuggestLiteralString`: a fixed list the server names.
    Literal(Vec<String>),
}

impl CustomSuggestion {
    /// The node field of the commands report that holds the provider.
    pub const REPORT_KEY: &'static str = "custom_suggestion";

    /// The type's `minecraft:command_suggestion_type` protocol id and name.
    fn wire_type(&self) -> (i32, &'static str) {
        match self {
            Self::AskServer => (0, "minecraft:ask_server"),
            Self::AvailableSounds => (1, "minecraft:available_sounds"),
            Self::SummonableEntities => (2, "minecraft:summonable_entities"),
            Self::PostEffects => (3, "minecraft:post_effects"),
            Self::Literal(_) => (4, "minecraft:literal"),
        }
    }

    /// `SerializableSuggestionTypes.CODEC` encoding, as the commands report writes it.
    pub fn to_json(&self) -> Value {
        let (_, name) = self.wire_type();
        match self {
            Self::Literal(values) => json!({"type": name, "values": values}),
            _ => json!({"type": name}),
        }
    }

    /// `SerializableSuggestionTypes.CODEC` decoding: an unknown type or a bad list is refused.
    pub fn from_json(value: &Value) -> Result<Self> {
        let refuse = || Error::new(format!("invalid command suggestion {value}"));
        Ok(match value["type"].as_str().ok_or_else(refuse)? {
            "minecraft:ask_server" => Self::AskServer,
            "minecraft:available_sounds" => Self::AvailableSounds,
            "minecraft:summonable_entities" => Self::SummonableEntities,
            "minecraft:post_effects" => Self::PostEffects,
            "minecraft:literal" => Self::Literal(
                value["values"]
                    .as_array()
                    .ok_or_else(refuse)?
                    .iter()
                    .map(|text| text.as_str().map(str::to_owned).ok_or_else(refuse))
                    .collect::<Result<_>>()?,
            ),
            _ => return Err(refuse()),
        })
    }
}

impl Codec<CustomSuggestion> for CustomSuggestion {
    fn read(r: &mut Reader) -> Result<Self> {
        Ok(match r.varint()? {
            0 => Self::AskServer,
            1 => Self::AvailableSounds,
            2 => Self::SummonableEntities,
            3 => Self::PostEffects,
            4 => Self::Literal(<List<Str> as Codec<Vec<String>>>::read(r)?),
            other => {
                return Err(Error::new(format!(
                    "unknown command suggestion type id {other}"
                )));
            }
        })
    }
    fn write(v: &Self, w: &mut Writer) {
        w.varint(v.wire_type().0);
        if let Self::Literal(values) = v {
            <List<Str> as Codec<Vec<String>>>::write(values, w);
        }
    }
}

// Generated retained-allocation traversals; regenerate with protocol-retained-gen.
impl crate::retained::OwnedHeap for CustomSuggestion {
    fn owned_heap_bytes(&self) -> usize {
        match self {
            Self::AskServer => 0usize,
            Self::AvailableSounds => 0usize,
            Self::SummonableEntities => 0usize,
            Self::PostEffects => 0usize,
            Self::Literal(field_0) => {
                0usize.saturating_add(crate::retained::OwnedHeap::owned_heap_bytes(field_0))
            }
        }
    }
}
// End generated retained traversals.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_suggestion_type_has_vanillas_bytes_and_report_form() {
        for (suggestion, bytes, report) in [
            (
                CustomSuggestion::AskServer,
                vec![0],
                json!({"type": "minecraft:ask_server"}),
            ),
            (
                CustomSuggestion::AvailableSounds,
                vec![1],
                json!({"type": "minecraft:available_sounds"}),
            ),
            (
                CustomSuggestion::SummonableEntities,
                vec![2],
                json!({"type": "minecraft:summonable_entities"}),
            ),
            (
                CustomSuggestion::PostEffects,
                vec![3],
                json!({"type": "minecraft:post_effects"}),
            ),
            (
                CustomSuggestion::Literal(vec!["1t".into(), "1s".into()]),
                vec![4, 2, 2, b'1', b't', 2, b'1', b's'],
                json!({"type": "minecraft:literal", "values": ["1t", "1s"]}),
            ),
            // One empty value is not an empty list, and a separator is an ordinary character.
            (
                CustomSuggestion::Literal(vec![String::new()]),
                vec![4, 1, 0],
                json!({"type": "minecraft:literal", "values": [""]}),
            ),
            (
                CustomSuggestion::Literal(vec!["a\u{1f}b".into()]),
                vec![4, 1, 3, b'a', 0x1f, b'b'],
                json!({"type": "minecraft:literal", "values": ["a\u{1f}b"]}),
            ),
        ] {
            let mut w = Writer::new();
            CustomSuggestion::write(&suggestion, &mut w);
            assert_eq!(w.data, bytes, "{suggestion:?}");
            let mut r = Reader::new(&bytes);
            assert_eq!(CustomSuggestion::read(&mut r).unwrap(), suggestion);
            assert_eq!(r.remaining(), 0, "{suggestion:?}");
            assert_eq!(suggestion.to_json(), report);
            assert_eq!(CustomSuggestion::from_json(&report).unwrap(), suggestion);
        }
    }

    #[test]
    fn unknown_and_malformed_suggestions_are_refused() {
        for bytes in [
            &[5][..],
            // -1 as a VarInt.
            &[0xff, 0xff, 0xff, 0xff, 0x0f],
            &[],
            // A list of more strings than the packet holds, and a cut-off string.
            &[4, 0xff, 0xff, 0xff, 0xff, 0x07],
            &[4, 1, 5, b'a'],
        ] {
            assert!(
                CustomSuggestion::read(&mut Reader::new(bytes)).is_err(),
                "{bytes:?}"
            );
        }
        for report in [
            json!(null),
            json!("minecraft:ask_server"),
            json!({}),
            json!({"type": "test:custom"}),
            json!({"type": "minecraft:literal"}),
            json!({"type": "minecraft:literal", "values": ["1t", 1]}),
        ] {
            assert!(CustomSuggestion::from_json(&report).is_err(), "{report}");
        }
    }
}
