use super::{HashMap, HashSet, PackOverlay, Path, Result};
use std::sync::Arc;
use sunrise_core::identifier::Identifier;
use sunrise_game_data::tags::{EntityTypeTag, RegistrySource};
use sunrise_world::effect_notifications::EffectImmunity;

/// One generation of bound entity type tags. The ordered view is sent to
/// clients; the membership and type bits answer gameplay queries.
#[derive(Clone, Default)]
pub struct EntityTypeTags {
    ids: Arc<[String]>,
    ordered: HashMap<String, Vec<String>>,
    members: Arc<HashMap<String, HashSet<String>>>,
    bits: Vec<u32>,
}

/// The fixed vanilla tags gameplay asks about, each resolved to one bit per
/// entity type whenever the membership is bound or reloaded.
const FLAGS: [(EntityTypeTag, u32); 25] = [
    (
        EntityTypeTag::BurnInDaylight,
        EntityTypeTags::BURN_IN_DAYLIGHT,
    ),
    (
        EntityTypeTag::PowderSnowWalkableMobs,
        EntityTypeTags::POWDER_SNOW_WALKABLE,
    ),
    (
        EntityTypeTag::CanBreatheUnderWater,
        EntityTypeTags::CAN_BREATHE_UNDER_WATER,
    ),
    (
        EntityTypeTag::DismountsUnderwater,
        EntityTypeTags::DISMOUNTS_UNDERWATER,
    ),
    (
        EntityTypeTag::NonControllingRider,
        EntityTypeTags::NON_CONTROLLING_RIDER,
    ),
    (
        EntityTypeTag::CannotBeAgeLocked,
        EntityTypeTags::CANNOT_BE_AGE_LOCKED,
    ),
    (
        EntityTypeTag::BeehiveInhabitors,
        EntityTypeTags::BEEHIVE_INHABITORS,
    ),
    (
        EntityTypeTag::CannotBePushedOntoBoats,
        EntityTypeTags::CANNOT_BE_PUSHED_ONTO_BOATS,
    ),
    (
        EntityTypeTag::CanTurnInBoats,
        EntityTypeTags::CAN_TURN_IN_BOATS,
    ),
    (
        EntityTypeTag::InvertedHealingAndHarm,
        EntityTypeTags::INVERTED_HEALING_AND_HARM,
    ),
    (
        EntityTypeTag::CanFloatWhileRidden,
        EntityTypeTags::CAN_FLOAT_WHILE_RIDDEN,
    ),
    (
        EntityTypeTag::AxolotlAlwaysHostiles,
        EntityTypeTags::AXOLOTL_ALWAYS_HOSTILES,
    ),
    (
        EntityTypeTag::AxolotlHuntTargets,
        EntityTypeTags::AXOLOTL_HUNT_TARGETS,
    ),
    (
        EntityTypeTag::ImmuneToFreezing,
        EntityTypeTags::IMMUNE_TO_FREEZING,
    ),
    (
        EntityTypeTag::FallDamageImmune,
        EntityTypeTags::FALL_DAMAGE_IMMUNE,
    ),
    (
        EntityTypeTag::ImmuneToInfested,
        EntityTypeTags::IMMUNE_TO_INFESTED,
    ),
    (
        EntityTypeTag::ImmuneToOozing,
        EntityTypeTags::IMMUNE_TO_OOZING,
    ),
    (
        EntityTypeTag::ImmuneToPoison,
        EntityTypeTags::IMMUNE_TO_POISON,
    ),
    (
        EntityTypeTag::ImmuneToRegeneration,
        EntityTypeTags::IMMUNE_TO_REGENERATION,
    ),
    (
        EntityTypeTag::ImmuneToWither,
        EntityTypeTags::IMMUNE_TO_WITHER,
    ),
    (
        EntityTypeTag::ImmuneToWeakness,
        EntityTypeTags::IMMUNE_TO_WEAKNESS,
    ),
    (
        EntityTypeTag::CannotBeDismountedByItemUsage,
        EntityTypeTags::CANNOT_BE_DISMOUNTED_BY_ITEM_USAGE,
    ),
    (EntityTypeTag::Raiders, EntityTypeTags::RAIDERS),
    (
        EntityTypeTag::NotAffectedByGeysers,
        EntityTypeTags::NOT_AFFECTED_BY_GEYSERS,
    ),
    (
        EntityTypeTag::RedirectableProjectile,
        EntityTypeTags::REDIRECTABLE_PROJECTILE,
    ),
];

impl EntityTypeTags {
    pub const REGISTRY: &str = "minecraft:entity_type";
    pub const BURN_IN_DAYLIGHT: u32 = 1;
    pub const POWDER_SNOW_WALKABLE: u32 = 1 << 1;
    pub const CAN_BREATHE_UNDER_WATER: u32 = 1 << 2;
    pub const DISMOUNTS_UNDERWATER: u32 = 1 << 3;
    pub const NON_CONTROLLING_RIDER: u32 = 1 << 4;
    pub const CANNOT_BE_AGE_LOCKED: u32 = 1 << 5;
    pub const BEEHIVE_INHABITORS: u32 = 1 << 6;
    pub const CANNOT_BE_PUSHED_ONTO_BOATS: u32 = 1 << 7;
    pub const CAN_TURN_IN_BOATS: u32 = 1 << 8;
    pub const INVERTED_HEALING_AND_HARM: u32 = 1 << 9;
    pub const CAN_FLOAT_WHILE_RIDDEN: u32 = 1 << 10;
    pub const AXOLOTL_ALWAYS_HOSTILES: u32 = 1 << 11;
    pub const AXOLOTL_HUNT_TARGETS: u32 = 1 << 12;
    pub const IMMUNE_TO_FREEZING: u32 = 1 << 13;
    pub const FALL_DAMAGE_IMMUNE: u32 = 1 << 14;
    pub const IMMUNE_TO_INFESTED: u32 = 1 << 15;
    pub const IMMUNE_TO_OOZING: u32 = 1 << 16;
    pub const IMMUNE_TO_POISON: u32 = 1 << 17;
    pub const CANNOT_BE_DISMOUNTED_BY_ITEM_USAGE: u32 = 1 << 18;
    pub const RAIDERS: u32 = 1 << 19;
    pub const NOT_AFFECTED_BY_GEYSERS: u32 = 1 << 20;
    pub const REDIRECTABLE_PROJECTILE: u32 = 1 << 21;
    pub const IMMUNE_TO_REGENERATION: u32 = 1 << 22;
    pub const IMMUNE_TO_WITHER: u32 = 1 << 23;
    pub const IMMUNE_TO_WEAKNESS: u32 = 1 << 24;

    /// The component registry's entity type index, including content-mod types.
    pub fn registry_ids(
        rows: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<Arc<[String]>> {
        let mut ids = rows
            .keys()
            .map(|name| sunrise_core::identifier::Identifier::parse(name).map(|id| id.to_string()))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        ids.sort_unstable();
        ids.dedup();
        Ok(ids.into())
    }

    pub fn ids(&self) -> &Arc<[String]> {
        &self.ids
    }

    /// Bind pack tags to the prepared or frozen entity registry's sorted IDs.
    pub fn load(root: &Path, overlay: &PackOverlay, ids: Arc<[String]>) -> Result<Self> {
        let ordered = sunrise_world::tag_layers::load(root, "entity_type", overlay, |name| {
            ids.binary_search_by(|id| id.as_str().cmp(name)).is_ok()
        })?;
        Ok(Self::from_ordered(ordered, ids))
    }

    pub fn from_ordered(ordered: HashMap<String, Vec<String>>, ids: Arc<[String]>) -> Self {
        let members: HashMap<String, HashSet<String>> = ordered
            .iter()
            .map(|(tag, values)| (tag.clone(), values.iter().cloned().collect()))
            .collect();
        let flags = FLAGS.map(|(tag, bit)| (members.get(tag.id()), bit));
        let bits = ids
            .iter()
            .map(|id| {
                flags.iter().fold(0, |bits, &(tag, bit)| {
                    bits | (u32::from(tag.is_some_and(|tag| tag.contains(id))) * bit)
                })
            })
            .collect();
        Self {
            ids,
            ordered,
            members: Arc::new(members),
            bits,
        }
    }

    /// The bound ids and flattened membership, as `TagGeneration::bind` reads them.
    pub fn registry_source(&self) -> RegistrySource {
        let parse = |id: &String| Identifier::parse(id).ok();
        let tags = self.ordered.iter().filter_map(|(tag, values)| {
            Some((parse(tag)?, values.iter().filter_map(parse).collect()))
        });
        RegistrySource {
            ids: self.ids.iter().filter_map(parse).collect(),
            tags: tags.collect(),
        }
    }

    pub fn ordered(&self) -> &HashMap<String, Vec<String>> {
        &self.ordered
    }

    pub fn members(&self) -> &Arc<HashMap<String, HashSet<String>>> {
        &self.members
    }

    pub fn contains(&self, tag: &str, id: &str) -> bool {
        self.members
            .get(tag)
            .is_some_and(|members| members.contains(id))
    }

    #[inline]
    pub fn has_bit(&self, slot: Option<usize>, flag: u32) -> bool {
        slot.and_then(|slot| self.bits.get(slot))
            .is_some_and(|bits| bits & flag != 0)
    }

    /// Whether the type in `slot` may be given `effect`: only the tag governing that effect
    /// is read, so the seven immunities are independent.
    pub fn can_be_affected(&self, slot: Option<usize>, effect: &str) -> bool {
        !EffectImmunity::of_effect(effect)
            .is_some_and(|immunity| self.has_bit(slot, Self::immunity_flag(immunity)))
    }

    const fn immunity_flag(immunity: EffectImmunity) -> u32 {
        match immunity {
            EffectImmunity::Infested => Self::IMMUNE_TO_INFESTED,
            EffectImmunity::Freezing => Self::IMMUNE_TO_FREEZING,
            EffectImmunity::Oozing => Self::IMMUNE_TO_OOZING,
            EffectImmunity::Regeneration => Self::IMMUNE_TO_REGENERATION,
            EffectImmunity::Poison => Self::IMMUNE_TO_POISON,
            EffectImmunity::Wither => Self::IMMUNE_TO_WITHER,
            EffectImmunity::Weakness => Self::IMMUNE_TO_WEAKNESS,
        }
    }

    /// A type's slot for [`Self::has_bit`]: its place in the sorted registry
    /// IDs, found by a binary search. A mob's type keeps its slot from load
    /// (`MobType.flags.entity_tag_slot`); this is for a type known only by its ID.
    pub fn slot(&self, id: &str) -> Option<usize> {
        self.ids
            .binary_search_by(|known| known.as_str().cmp(id))
            .ok()
    }

    /// [`Self::has_bit`] for a type known only by its ID, through [`Self::slot`]:
    /// for per-event reads, not per-tick ones.
    pub fn has_flag(&self, id: &str, flag: u32) -> bool {
        self.has_bit(self.slot(id), flag)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each fixed tag's bit follows the bound membership, and a rebind (a
    /// `/reload` or the server's tags) moves it with the membership.
    #[test]
    fn every_flag_follows_a_rebound_membership() {
        let ids: Arc<[String]> = ["test:a".to_owned(), "test:b".to_owned()].into();
        let bind = |member: &str| {
            EntityTypeTags::from_ordered(
                FLAGS
                    .iter()
                    .map(|(tag, _)| (tag.id().to_owned(), vec![member.to_owned()]))
                    .collect(),
                ids.clone(),
            )
        };
        let (first, reloaded) = (bind("test:a"), bind("test:b"));
        for (tag, bit) in FLAGS {
            let tag = tag.id();
            assert!(first.has_flag("test:a", bit), "{tag}");
            assert!(!first.has_flag("test:b", bit), "{tag}");
            assert!(!reloaded.has_flag("test:a", bit), "{tag}");
            assert!(reloaded.has_flag("test:b", bit), "{tag}");
            assert_eq!(
                reloaded.has_bit(Some(1), bit),
                reloaded.contains(tag, "test:b")
            );
        }
        assert!(!first.has_flag("test:unknown", EntityTypeTags::RAIDERS));
        assert_eq!(
            FLAGS.iter().fold(0, |all, (_, bit)| all | bit).count_ones(),
            25
        );
    }

    const EFFECT_TAGS: [(&str, &str); 7] = [
        ("minecraft:immune_to_infested", "infested"),
        ("minecraft:immune_to_freezing", "freezing"),
        ("minecraft:immune_to_oozing", "oozing"),
        ("minecraft:immune_to_regeneration", "regeneration"),
        ("minecraft:immune_to_poison", "poison"),
        ("minecraft:immune_to_wither", "wither"),
        ("minecraft:immune_to_weakness", "weakness"),
    ];

    fn mob_in(tags: &[&str]) -> EntityTypeTags {
        EntityTypeTags::from_ordered(
            tags.iter()
                .map(|tag| ((*tag).to_owned(), vec!["test:mob".to_owned()]))
                .collect(),
            ["test:mob".to_owned()].into(),
        )
    }

    #[test]
    fn each_immunity_tag_blocks_only_its_effect() {
        for (tag, blocked) in EFFECT_TAGS {
            let tags = mob_in(&[tag]);
            for (_, effect) in EFFECT_TAGS {
                for id in [effect.to_owned(), format!("minecraft:{effect}")] {
                    assert_eq!(
                        tags.can_be_affected(Some(0), &id),
                        effect != blocked,
                        "{tag} {id}"
                    );
                }
            }
            assert!(tags.can_be_affected(Some(0), "minecraft:speed"));
            assert!(tags.can_be_affected(Some(0), &format!("test:{blocked}")));
            assert!(tags.can_be_affected(None, blocked));
        }
    }

    #[test]
    fn overlapping_immunity_tags_are_all_honoured() {
        let tags = mob_in(&EFFECT_TAGS.map(|(tag, _)| tag));
        for (_, effect) in EFFECT_TAGS {
            assert!(!tags.can_be_affected(Some(0), effect), "{effect}");
        }
        assert!(tags.can_be_affected(Some(0), "strength"));
    }
}
