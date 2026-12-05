//! Row indices into one bound registry generation, shared by every layer above world.
use sunrise_core::identifier::Identifier;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EntityTypeRow(pub u32);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DamageTypeRow(pub u32);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlockRow(pub u32);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ItemRow(pub u32);

/// Names a registry for `RegistryRows`; not `sunrise_command::args::RegistryId`, which is a string.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RowRegistry(pub u16);
impl RowRegistry {
    pub const ENTITY_TYPE: Self = Self(0);
    pub const DAMAGE_TYPE: Self = Self(1);
    pub const BLOCK: Self = Self(2);
    pub const ITEM: Self = Self(3);
}

pub trait RegistryRows {
    fn row(&self, registry: RowRegistry, id: &Identifier) -> Option<u32>;
    fn has_tag(&self, registry: RowRegistry, tag: &Identifier, row: u32) -> bool;
}
