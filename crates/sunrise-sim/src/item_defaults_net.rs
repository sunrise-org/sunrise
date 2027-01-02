//! Play-phase sync of a world's item default components (`sunrise:item_defaults`).
//! Vanilla has no such packet, so only a client that negotiated the channel gets one.
use std::collections::BTreeMap;
use sunrise_core::vanilla_bytes::Writer;
use sunrise_protocol::{
    buf::Reader,
    packets::{configuration as cfg, play},
};
use sunrise_world::item_defaults::DefaultOverrides;

/// Play S->C channel holding every override of the server's world, replacing the last set.
pub use sunrise_protocol::packets::custom_payload::ITEM_DEFAULTS_CHANNEL as CHANNEL;

const MAX_ID_LEN: usize = 32767;

/// Encode `sunrise:item_defaults`: by item, each component with its JSON value, or none when removed.
pub fn encode(overrides: &DefaultOverrides) -> Result<Vec<u8>, String> {
    let count = |len: usize| i32::try_from(len).map_err(|_| "too many default overrides");
    let mut w = Writer::new();
    w.varint(count(overrides.len())?);
    // ORDER-FREE: sorted keys
    for (item, components) in overrides {
        w.string(item);
        w.varint(count(components.len())?);
        // ORDER-FREE: sorted keys
        for (component, value) in components {
            w.string(component);
            w.bool(value.is_some());
            if let Some(value) = value {
                let json = value.to_string();
                w.varint(count(json.len())?);
                w.bytes(json.as_bytes());
            }
        }
    }
    Ok(w.data)
}

/// Decode `sunrise:item_defaults`, refusing the whole payload for one malformed entry.
pub fn decode(bytes: &[u8]) -> Result<DefaultOverrides, String> {
    let text = |e: sunrise_protocol::Error| e.to_string();
    let count = |r: &mut Reader| {
        let n = r.varint().map_err(text)?;
        usize::try_from(n).map_err(|_| format!("negative count {n}"))
    };
    let mut r = Reader::new(bytes);
    let mut overrides = DefaultOverrides::new();
    for _ in 0..count(&mut r)? {
        let item = r.string(MAX_ID_LEN).map_err(text)?;
        let mut components = BTreeMap::new(); // LOOKUP
        for _ in 0..count(&mut r)? {
            let component = r.string(MAX_ID_LEN).map_err(text)?;
            let value = if r.bool().map_err(text)? {
                let len = count(&mut r)?;
                let json = r.bytes(len).map_err(text)?;
                let value = serde_json::from_slice(json)
                    .map_err(|error| format!("{item}: {component}: {error}"))?;
                Some(value)
            } else {
                None
            };
            if components.contains_key(&component) {
                return Err(format!("{item}: duplicate component {component}"));
            }
            components.insert(component, value);
        }
        if overrides.contains_key(&item) {
            return Err(format!("duplicate item {item}"));
        }
        overrides.insert(item, components);
    }
    if r.remaining() != 0 {
        return Err("trailing bytes".into());
    }
    Ok(overrides)
}

/// Send `overrides`, an empty set included, to one connection that negotiated the channel.
pub fn send(sender: &crate::lan::PlayerSender, overrides: &DefaultOverrides) {
    if !crate::raw_payloads::negotiated(sender.payload_transport(), CHANNEL) {
        return;
    }
    let packet = encode(overrides).and_then(|data| {
        play::Clientbound::CustomPayload(cfg::CustomPayload {
            channel: CHANNEL.into(),
            data,
        })
        .try_encode()
        .map_err(|error| error.to_string())
    });
    match packet {
        Ok(bytes) => sender.send(bytes),
        Err(error) => log::error!("Sunrise: failed to encode item default overrides: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn overrides() -> DefaultOverrides {
        BTreeMap::from([
            (
                "minecraft:iron_ingot".to_owned(),
                BTreeMap::from([
                    ("minecraft:max_stack_size".to_owned(), Some(json!(75))),
                    ("minecraft:rarity".to_owned(), None),
                ]),
            ),
            (
                "minecraft:oak_log".to_owned(),
                BTreeMap::from([("minecraft:max_stack_size".to_owned(), Some(json!(32)))]),
            ),
        ])
    }

    #[test]
    fn overrides_round_trip_with_removals_and_an_empty_set() {
        for set in [overrides(), DefaultOverrides::new()] {
            assert_eq!(decode(&encode(&set).unwrap()).unwrap(), set);
        }
    }

    #[test]
    fn malformed_payloads_are_refused_whole() {
        let good = encode(&overrides()).unwrap();
        for end in 0..good.len() {
            assert!(decode(&good[..end]).is_err(), "cut at {end}");
        }
        let mut trailing = good;
        trailing.push(0);
        assert!(decode(&trailing).is_err());

        let write = |items: &[&str], components: &[&str], json: &str| {
            let mut w = Writer::new();
            w.varint(items.len() as i32);
            for item in items {
                w.string(item);
                w.varint(components.len() as i32);
                for component in components {
                    w.string(component);
                    w.bool(true);
                    w.varint(json.len() as i32);
                    w.bytes(json.as_bytes());
                }
            }
            w.data
        };
        assert!(decode(&write(&["a:b"], &["c:d"], "1")).is_ok());
        assert!(decode(&write(&["a:b", "a:b"], &["c:d"], "1")).is_err());
        assert!(decode(&write(&["a:b"], &["c:d", "c:d"], "1")).is_err());
        assert!(decode(&write(&["a:b"], &["c:d"], "{")).is_err());
        let mut negative = Writer::new();
        negative.varint(-1);
        assert!(decode(&negative.data).is_err());
    }
}
