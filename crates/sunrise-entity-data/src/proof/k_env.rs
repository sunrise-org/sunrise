//! PR-4: `DamageSourceRef<A>` over two operand types and the two-entity type rule.
use crate::damage::DamageKind;
use crate::damage_source::{DamageSourceRef, damage_type_id};
use sunrise_core::geometry::Vec3;
use sunrise_world::rows::DamageTypeRow;

pub fn type_only(row: DamageTypeRow) -> DamageSourceRef {
    DamageSourceRef {
        row,
        direct: None,
        causing: None,
        at: None,
    }
}

pub fn with_entities(
    row: DamageTypeRow,
    direct: u64,
    causing: u64,
    at: Vec3,
) -> DamageSourceRef<u64> {
    DamageSourceRef {
        row,
        direct: Some(direct),
        causing: Some(causing),
        at: Some(at),
    }
}

/// The id a source resolves to from which operands it carries.
pub fn id_of<A>(kind: DamageKind, source: &DamageSourceRef<A>) -> &'static str {
    damage_type_id(kind, source.direct.is_some(), source.causing.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explosion_needs_both_entities_for_player_explosion() {
        let k = DamageKind::Explosion;
        assert_eq!(damage_type_id(k, true, true), "minecraft:player_explosion");
        assert_eq!(damage_type_id(k, true, false), "minecraft:explosion");
        assert_eq!(damage_type_id(k, false, true), "minecraft:explosion");
        assert_eq!(damage_type_id(k, false, false), "minecraft:explosion");
    }

    #[test]
    fn fireball_is_unattributed_without_an_owner() {
        let k = DamageKind::Fireball;
        assert_eq!(damage_type_id(k, true, true), "minecraft:fireball");
        assert_eq!(
            damage_type_id(k, true, false),
            "minecraft:unattributed_fireball"
        );
        assert_eq!(
            damage_type_id(k, false, false),
            "minecraft:unattributed_fireball"
        );
    }

    #[test]
    fn operand_type_does_not_change_the_id() {
        let unit = type_only(DamageTypeRow(3));
        let both = with_entities(DamageTypeRow(3), 1, 2, Vec3::ZERO);
        assert_eq!(id_of(DamageKind::Explosion, &unit), "minecraft:explosion");
        assert_eq!(
            id_of(DamageKind::Explosion, &both),
            "minecraft:player_explosion"
        );
    }
}
