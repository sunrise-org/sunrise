//! Vanilla's `minecraft:mod_list` payload (`ModListPayload`), which is not Sunrise's own
//! [`crate::mod_list`] exchange.
use super::{
    VANILLA_MOD_LIST_MAX_ENTRIES, VANILLA_MOD_LIST_MAX_PROPERTIES, VANILLA_MOD_LIST_MAX_VALUE_LEN,
};
use crate::{
    Error, Result,
    buf::{Codec, Ident, Reader},
};
use std::collections::BTreeMap;

/// Each mod's properties by id, a repeated key keeping its last value. A tree, not a hash table:
/// the client picks the keys.
pub type ModEntries = BTreeMap<String, BTreeMap<String, String>>;

/// `ModListPayload.STREAM_CODEC` over a whole body. Neither count reserves memory: entries are
/// held as their bytes are read, so a body holds no more than it carries.
pub fn decode(body: &[u8]) -> Result<ModEntries> {
    let mut reader = Reader::new(body);
    let mut entries = ModEntries::new();
    for _ in 0..reader.count(VANILLA_MOD_LIST_MAX_ENTRIES)? {
        let id = Ident::read(&mut reader)?;
        let mut properties = BTreeMap::new();
        for _ in 0..reader.count(VANILLA_MOD_LIST_MAX_PROPERTIES)? {
            let key = Ident::read(&mut reader)?;
            properties.insert(key, reader.string(VANILLA_MOD_LIST_MAX_VALUE_LEN)?);
        }
        entries.insert(id, properties);
    }
    if reader.remaining() != 0 {
        return Err(Error::new("mod_list payload has trailing bytes"));
    }
    Ok(entries)
}
