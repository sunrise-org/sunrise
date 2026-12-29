//! What a client says of itself with `minecraft:brand` and vanilla's `minecraft:mod_list`
//! (`ClientDebugInfo`), kept from configuration into play.
use std::collections::{BTreeMap, btree_map::Entry};
use sunrise_protocol::packets::{configuration::CustomPayload, custom_payload as wire};

/// `ClientDebugInfo.MAX_ALLOWED_PROPERTIES`, over the whole connection.
const MAX_PROPERTIES: usize = 262_144;

#[derive(Default)]
pub(super) struct ClientDebugInfo {
    brand: Option<String>,
    /// Each property's value by mod and property id, once a list named a mod.
    properties: Option<BTreeMap<(String, String), String>>, // LOOKUP
}

/// Whether `ClientDebugInfo` records payloads on `channel`.
pub(super) fn records(channel: &str) -> bool {
    matches!(
        channel,
        wire::BRAND_CHANNEL | wire::VANILLA_MOD_LIST_CHANNEL
    )
}

impl ClientDebugInfo {
    /// Whether `payload` was a brand or mod list and is recorded, or why handling it fails: the
    /// client is then disconnected with `disconnect.packetError`.
    pub fn receive(&mut self, payload: &CustomPayload) -> Result<bool, String> {
        if !records(&payload.channel) {
            return Ok(false);
        }
        if payload.channel == wire::BRAND_CHANNEL {
            let brand = sunrise_protocol::buf::Reader::new(&payload.data)
                .string(32_767)
                .map_err(|e| e.to_string())?;
            return self.set_brand(brand).map(|()| true);
        }
        let entries = wire::vanilla_mod_list::decode(&payload.data).map_err(|e| e.to_string())?;
        if !entries.is_empty() {
            self.properties.get_or_insert_default();
        }
        for (id, properties) in entries {
            // ORDER-FREE: every entry is kept, or the client is refused.
            for (key, value) in properties {
                self.append(&id, key, value)?;
            }
        }
        Ok(true)
    }

    /// `ClientDebugInfo.setBrand`: a connection names its brand once.
    fn set_brand(&mut self, brand: String) -> Result<(), String> {
        if let Some(set) = &self.brand {
            return Err(format!("Brand already set to {set}"));
        }
        self.brand = Some(brand);
        Ok(())
    }

    pub fn brand(&self) -> Option<&str> {
        self.brand.as_deref()
    }

    /// `ClientDebugInfo.appendModInfo` for one property.
    fn append(&mut self, id: &str, key: String, value: String) -> Result<(), String> {
        let properties = self.properties.get_or_insert_default();
        if properties.len() >= MAX_PROPERTIES {
            return Err("Max number of mod properties reached".to_owned());
        }
        match properties.entry((id.to_owned(), key)) {
            Entry::Vacant(entry) => {
                entry.insert(value);
                Ok(())
            }
            Entry::Occupied(entry) => Err(format!(
                "Duplicate mod property: {id}/{}, old: {}, new: {value}",
                entry.key().1,
                entry.get()
            )),
        }
    }

    /// `ClientDebugInfo.print`.
    pub fn print(&self) -> String {
        if self.brand.is_none() && self.properties.is_none() {
            return "none".to_owned();
        }
        let brand = self.brand.as_deref().unwrap_or("<unknown>");
        // ORDER-FREE: only the number of mods is shown.
        let ids = self.properties.iter().flat_map(|p| p.keys());
        let mut mods: Vec<&str> = ids.map(|(id, _)| id.as_str()).collect();
        mods.dedup();
        format!("{brand}({} mods)", mods.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sunrise_core::vanilla_bytes::Writer;

    fn list(mods: usize, properties: usize, prefix: &str) -> CustomPayload {
        let mut w = Writer::new();
        w.varint(mods as i32);
        for id in 0..mods {
            w.string(&format!("{prefix}:m{id}"));
            w.varint(properties as i32);
            for key in 0..properties {
                w.string(&format!("p{key}"));
                w.string("1");
            }
        }
        CustomPayload {
            channel: wire::VANILLA_MOD_LIST_CHANNEL.into(),
            data: w.data,
        }
    }

    fn brand(name: &str) -> CustomPayload {
        let mut w = Writer::new();
        w.string(name);
        CustomPayload {
            channel: wire::BRAND_CHANNEL.into(),
            data: w.data,
        }
    }

    #[test]
    fn a_second_brand_is_refused_even_when_it_repeats_the_first() {
        let mut info = ClientDebugInfo::default();
        assert_eq!(info.receive(&brand("vanilla")), Ok(true));
        for again in ["vanilla", "sunrise"] {
            assert_eq!(
                info.receive(&brand(again)),
                Err("Brand already set to vanilla".to_owned())
            );
        }
        assert_eq!(info.brand(), Some("vanilla"));
    }

    #[test]
    fn mods_add_up_across_payloads_and_a_repeated_property_is_refused() {
        let mut info = ClientDebugInfo::default();
        assert_eq!(info.receive(&list(0, 0, "a")), Ok(true));
        assert_eq!(info.print(), "none");
        assert_eq!(info.receive(&list(1, 0, "a")), Ok(true));
        assert_eq!(info.print(), "<unknown>(0 mods)");
        assert_eq!(info.receive(&brand("fabric")), Ok(true));
        assert_eq!(info.print(), "fabric(0 mods)");
        assert_eq!(info.receive(&list(2, 3, "a")), Ok(true));
        // A mod without properties leaves nothing behind.
        assert_eq!(info.receive(&list(4, 0, "b")), Ok(true));
        assert_eq!(info.receive(&list(1, 1, "c")), Ok(true));
        assert_eq!(info.print(), "fabric(3 mods)");
        let error = info.receive(&list(1, 1, "c")).unwrap_err();
        assert!(error.contains("Duplicate mod property: c:m0/minecraft:p0"));
    }

    #[test]
    fn a_connection_keeps_at_most_vanillas_property_count() {
        let mut info = ClientDebugInfo::default();
        assert_eq!(info.receive(&list(8192, 32, "a")), Ok(true));
        assert_eq!(info.receive(&list(1, 0, "b")), Ok(true));
        assert!(info.receive(&list(1, 1, "b")).is_err());
    }

    #[test]
    fn other_channels_are_left_alone() {
        let mut payload = list(1, 1, "a");
        payload.channel = sunrise_protocol::mod_list::CHANNEL.into();
        assert_eq!(ClientDebugInfo::default().receive(&payload), Ok(false));
    }
}
