//! A resolved damage source: its registry row and the entities it names, over the caller's own operand.
use crate::damage::DamageKind;
use sunrise_core::geometry::Vec3;
use sunrise_game_data::tags::{DamageTypeTag, TagGeneration};
use sunrise_world::rows::DamageTypeRow;

/// `A` is the caller's entity operand (`()` where only the type matters); it never changes the row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DamageSourceRef<A = ()> {
    pub row: DamageTypeRow,
    pub direct: Option<A>,
    pub causing: Option<A>,
    pub at: Option<Vec3>,
}

/// The damage type id vanilla's `DamageSources` constructors pick from which entities are present.
pub fn damage_type_id(kind: DamageKind, has_direct: bool, has_causing: bool) -> &'static str {
    use DamageKind as K;
    match kind {
        K::Named(named) => named.name,
        K::PlayerAttack => "minecraft:player_attack",
        K::MaceSmash => "minecraft:mace_smash",
        K::Spear => "minecraft:spear",
        K::MobAttack => "minecraft:mob_attack",
        K::MobAttackNoAggro => "minecraft:mob_attack_no_aggro",
        K::Arrow => "minecraft:arrow",
        K::Thrown => "minecraft:thrown",
        K::Fireball if has_causing => "minecraft:fireball",
        K::Fireball => "minecraft:unattributed_fireball",
        K::Explosion if has_direct && has_causing => "minecraft:player_explosion",
        K::Explosion => "minecraft:explosion",
        K::Fall => "minecraft:fall",
        K::FlyIntoWall => "minecraft:fly_into_wall",
        K::FallingBlock => "minecraft:falling_block",
        K::FallingStalactite => "minecraft:falling_stalactite",
        K::OnFire => "minecraft:on_fire",
        K::InFire => "minecraft:in_fire",
        K::Campfire => "minecraft:campfire",
        K::Lava => "minecraft:lava",
        K::Drown => "minecraft:drown",
        K::DryOut => "minecraft:dry_out",
        K::Magic => "minecraft:magic",
        K::IndirectMagic => "minecraft:indirect_magic",
        K::Sting => "minecraft:sting",
        K::Cactus => "minecraft:cactus",
        K::SweetBerryBush => "minecraft:sweet_berry_bush",
        K::Generic => "minecraft:generic",
        K::InWall => "minecraft:in_wall",
        K::Thorns => "minecraft:thorns",
        K::SonicBoom => "minecraft:sonic_boom",
        K::Freeze => "minecraft:freeze",
        K::OutOfWorld => "minecraft:out_of_world",
        K::Cramming => "minecraft:cramming",
        K::FallingAnvil => "minecraft:falling_anvil",
        K::Fireworks => "minecraft:fireworks",
        K::GenericKill => "minecraft:generic_kill",
        K::LightningBolt => "minecraft:lightning_bolt",
        K::OutsideBorder => "minecraft:outside_border",
        K::Spit => "minecraft:spit",
        K::Stalagmite => "minecraft:stalagmite",
        K::Starve => "minecraft:starve",
        K::HotFloor => "minecraft:hot_floor",
        K::SulfurCubeHot => "minecraft:sulfur_cube_hot",
        K::WindCharge => "minecraft:wind_charge",
        K::Wither => "minecraft:wither",
        K::WitherSkull => "minecraft:wither_skull",
    }
}

impl<A> DamageSourceRef<A> {
    /// Whether the source's damage type is in `tag` under the level's bound generation.
    pub fn is(&self, tag: DamageTypeTag, tags: &TagGeneration) -> bool {
        tags.damage_has(tag, self.row)
    }

    /// Projects the operands into the caller's own entity type; the row and position stay.
    pub fn map<B>(self, mut f: impl FnMut(A) -> B) -> DamageSourceRef<B> {
        DamageSourceRef {
            row: self.row,
            direct: self.direct.map(&mut f),
            causing: self.causing.map(&mut f),
            at: self.at,
        }
    }
}

/// The level's damage sources (vanilla `level.damageSources()`), over its bound tag generation.
#[derive(Clone, Copy, Debug)]
pub struct DamageSources<'g> {
    tags: &'g TagGeneration,
}

impl<'g> DamageSources<'g> {
    pub fn new(tags: &'g TagGeneration) -> Self {
        Self { tags }
    }

    pub fn tags(&self) -> &'g TagGeneration {
        self.tags
    }
}

impl DamageSources<'_> {
    /// Builds a source the way vanilla's constructors do: the type follows which entities are present.
    pub fn resolve<A>(
        &self,
        kind: DamageKind,
        direct: Option<A>,
        causing: Option<A>,
        at: Option<Vec3>,
    ) -> DamageSourceRef<A> {
        let id = damage_type_id(kind, direct.is_some(), causing.is_some());
        let Some(row) = self.tags.damage_row_of(id) else {
            panic!("damage type {id} is not in the bound registry");
        };
        DamageSourceRef {
            row,
            direct,
            causing,
            at,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sunrise_core::identifier::Identifier;
    use sunrise_game_data::tags::{RegistrySource, TagSources};
    use sunrise_world::rows::{RegistryRows, RowRegistry};

    const TYPES: [&str; 3] = [
        "minecraft:explosion",
        "minecraft:player_explosion",
        "minecraft:generic",
    ];

    struct Types;

    impl RegistryRows for Types {
        fn row(&self, registry: RowRegistry, id: &Identifier) -> Option<u32> {
            let found = TYPES.iter().position(|name| *name == id.as_str());
            found
                .filter(|_| registry == RowRegistry::DAMAGE_TYPE)
                .map(|row| row as u32)
        }
        fn has_tag(&self, _: RowRegistry, _: &Identifier, _: u32) -> bool {
            false
        }
    }

    fn generation(explosions: &[&str]) -> TagGeneration {
        let id = |text: &&str| Identifier::parse(text).unwrap();
        let tags = TagSources {
            damage_type: RegistrySource {
                ids: TYPES.iter().map(id).collect(),
                tags: vec![(
                    Identifier::parse("minecraft:is_explosion").unwrap(),
                    explosions.iter().map(id).collect(),
                )],
            },
            ..TagSources::default()
        };
        TagGeneration::bind(&Types, &tags)
    }

    #[test]
    fn resolve_picks_the_row_from_presence_and_tags_follow_the_generation() {
        let blasts = generation(&["minecraft:explosion", "minecraft:player_explosion"]);
        let sources = DamageSources::new(&blasts);
        let kind = DamageKind::Explosion;
        let lit = sources.resolve(kind, Some(1_u8), Some(2), None);
        let redstone = sources.resolve(kind, Some(1_u8), None, None);
        assert_eq!(lit.row, DamageTypeRow(1));
        assert_eq!(redstone.row, DamageTypeRow(0));
        assert!(lit.is(DamageTypeTag::IsExplosion, &blasts));
        let reloaded = generation(&[]);
        assert!(!lit.is(DamageTypeTag::IsExplosion, &reloaded));
        let mapped = lit.map(|n| u32::from(n) * 10);
        assert_eq!((mapped.direct, mapped.causing), (Some(10), Some(20)));
    }
}
