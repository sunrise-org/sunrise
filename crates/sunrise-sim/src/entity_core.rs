use sunrise_core::geometry::Vec3;

/// Runtime identity, type key, list order, and motion shared by entity rows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EntityCore {
    /// Server entity ID (0 until tracked or assigned).
    pub id: u32,
    /// Registry key of the entity's type, written once at construction.
    pub kind: mod_api::EntityTypeKey,
    /// Insertion order stamped by the owning list.
    pub join: crate::join_seq::JoinSeq,
    pub position: Vec3,
    pub velocity: Vec3,
}

const _: () = assert!(size_of::<EntityCore>() == 64);

impl EntityCore {
    /// Creates an unjoined core for the owning list to stamp on insertion.
    #[inline]
    #[rustfmt::skip]
    pub const fn new(kind: mod_api::EntityTypeKey, id: u32, position: Vec3, velocity: Vec3) -> Self {
        Self {
            id,
            kind,
            join: crate::join_seq::JoinSeq::UNJOINED,
            position,
            velocity,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::EntityCore;
    use sunrise_core::geometry::Vec3;

    #[test]
    fn entity_core_layout() {
        assert_eq!(size_of::<EntityCore>(), 64);
        assert_eq!(align_of::<EntityCore>(), 8);
    }

    #[test]
    fn new_stores_kind() {
        type Core = EntityCore;
        let kind = mod_api::__private::entity_types::ITEM;
        let core = Core::new(kind, 7, Vec3::ZERO, Vec3::ZERO);
        assert_eq!(core.kind, kind);
        assert_eq!(core.id, 7);
    }
}
