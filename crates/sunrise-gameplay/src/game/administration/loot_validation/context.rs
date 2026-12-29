//! The loot context parameters and the sets of them each consumer provides.
use super::normalize_id;

/// `net.minecraft.world.level.storage.loot.parameters.LootContextParams`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum ContextKey {
    ThisEntity = 0,
    LastDamagePlayer = 1,
    DamageSource = 2,
    AttackingEntity = 3,
    DirectAttackingEntity = 4,
    Origin = 5,
    BlockState = 6,
    BlockEntity = 7,
    Tool = 8,
    ExplosionRadius = 9,
    AdditionalCostComponentAllowed = 10,
    Container = 11,
    InteractingEntity = 12,
    TargetEntity = 13,
    EnchantmentActive = 14,
    EnchantmentLevel = 15,
}

impl ContextKey {
    const fn bit(self) -> u32 {
        1u32 << (self as u8)
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::ThisEntity => "minecraft:this_entity",
            Self::LastDamagePlayer => "minecraft:last_damage_player",
            Self::DamageSource => "minecraft:damage_source",
            Self::AttackingEntity => "minecraft:attacking_entity",
            Self::DirectAttackingEntity => "minecraft:direct_attacking_entity",
            Self::Origin => "minecraft:origin",
            Self::BlockState => "minecraft:block_state",
            Self::BlockEntity => "minecraft:block_entity",
            Self::Tool => "minecraft:tool",
            Self::ExplosionRadius => "minecraft:explosion_radius",
            Self::AdditionalCostComponentAllowed => "minecraft:additional_cost_component_allowed",
            Self::Container => "minecraft:container",
            Self::InteractingEntity => "minecraft:interacting_entity",
            Self::TargetEntity => "minecraft:target_entity",
            Self::EnchantmentActive => "minecraft:enchantment_active",
            Self::EnchantmentLevel => "minecraft:enchantment_level",
        }
    }

    const ALL: [Self; 16] = [
        Self::ThisEntity,
        Self::LastDamagePlayer,
        Self::DamageSource,
        Self::AttackingEntity,
        Self::DirectAttackingEntity,
        Self::Origin,
        Self::BlockState,
        Self::BlockEntity,
        Self::Tool,
        Self::ExplosionRadius,
        Self::AdditionalCostComponentAllowed,
        Self::Container,
        Self::InteractingEntity,
        Self::TargetEntity,
        Self::EnchantmentActive,
        Self::EnchantmentLevel,
    ];
}

/// Bitset of [`ContextKey`]s.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ContextKeyBits(u32);

impl ContextKeyBits {
    pub const EMPTY: Self = Self(0);
    pub const ALL: Self = Self((1u32 << 16) - 1);

    pub const fn of(keys: &[ContextKey]) -> Self {
        let mut bits = 0u32;
        let mut i = 0;
        while i < keys.len() {
            bits |= keys[i].bit();
            i += 1;
        }
        Self(bits)
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn contains_all(self, required: Self) -> bool {
        (self.0 & required.0) == required.0
    }

    pub const fn difference(self, allowed: Self) -> Self {
        Self(self.0 & !allowed.0)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn keys(self) -> Vec<ContextKey> {
        ContextKey::ALL
            .into_iter()
            .filter(|k| (self.0 & k.bit()) != 0)
            .collect()
    }
}

/// `net.minecraft.util.context.ContextKeySet` / `LootContextParamSets`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContextKeySet {
    pub name: &'static str,
    pub allowed: ContextKeyBits,
}

impl ContextKeySet {
    pub const EMPTY: Self = Self {
        name: "minecraft:empty",
        allowed: ContextKeyBits::EMPTY,
    };
    pub const ALL_PARAMS: Self = Self {
        name: "minecraft:generic",
        allowed: ContextKeyBits::ALL,
    };
    pub const COMMAND_PREDICATE: Self = Self {
        name: "minecraft:command_predicate",
        allowed: ContextKeyBits::of(&[ContextKey::Origin, ContextKey::ThisEntity]),
    };
    pub const COMMAND_MODIFIER: Self = Self {
        name: "minecraft:command_modifier",
        allowed: ContextKeyBits::of(&[ContextKey::Origin, ContextKey::ThisEntity]),
    };
    pub const COMMAND_SLOT_SOURCE: Self = Self {
        name: "minecraft:command_slot_source",
        allowed: ContextKeyBits::of(&[
            ContextKey::Origin,
            ContextKey::Container,
            ContextKey::ThisEntity,
        ]),
    };
    pub const COMMAND_COMPUTE_DEFAULT: Self = Self {
        name: "minecraft:command_compute_default",
        allowed: ContextKeyBits::of(&[ContextKey::Origin, ContextKey::ThisEntity]),
    };
    pub const COMMAND_COMPUTE_POSITION: Self = Self {
        name: "minecraft:command_compute_position",
        allowed: ContextKeyBits::of(&[
            ContextKey::Origin,
            ContextKey::BlockState,
            ContextKey::ThisEntity,
            ContextKey::BlockEntity,
        ]),
    };
    pub const COMMAND_COMPUTE_ENTITY: Self = Self {
        name: "minecraft:command_compute_entity",
        allowed: ContextKeyBits::of(&[
            ContextKey::Origin,
            ContextKey::TargetEntity,
            ContextKey::ThisEntity,
        ]),
    };
    pub const CHEST: Self = Self {
        name: "minecraft:chest",
        allowed: ContextKeyBits::of(&[ContextKey::Origin, ContextKey::ThisEntity]),
    };
    pub const ENTITY: Self = Self {
        name: "minecraft:entity",
        allowed: ContextKeyBits::of(&[
            ContextKey::ThisEntity,
            ContextKey::Origin,
            ContextKey::DamageSource,
            ContextKey::AttackingEntity,
            ContextKey::DirectAttackingEntity,
            ContextKey::LastDamagePlayer,
        ]),
    };
    pub const BLOCK: Self = Self {
        name: "minecraft:block",
        allowed: ContextKeyBits::of(&[
            ContextKey::BlockState,
            ContextKey::Origin,
            ContextKey::Tool,
            ContextKey::ThisEntity,
            ContextKey::BlockEntity,
            ContextKey::ExplosionRadius,
        ]),
    };
    pub const FISHING: Self = Self {
        name: "minecraft:fishing",
        allowed: ContextKeyBits::of(&[
            ContextKey::Origin,
            ContextKey::Tool,
            ContextKey::ThisEntity,
        ]),
    };

    pub fn from_name(name: &str) -> Option<Self> {
        let normalized = normalize_id(name);
        match normalized.as_str() {
            "minecraft:empty" => Some(Self::EMPTY),
            "minecraft:generic" => Some(Self::ALL_PARAMS),
            "minecraft:command_predicate" => Some(Self::COMMAND_PREDICATE),
            "minecraft:command_modifier" => Some(Self::COMMAND_MODIFIER),
            "minecraft:command_slot_source" => Some(Self::COMMAND_SLOT_SOURCE),
            "minecraft:command_compute_default" => Some(Self::COMMAND_COMPUTE_DEFAULT),
            "minecraft:command_compute_position" => Some(Self::COMMAND_COMPUTE_POSITION),
            "minecraft:command_compute_entity" => Some(Self::COMMAND_COMPUTE_ENTITY),
            "minecraft:chest" => Some(Self::CHEST),
            "minecraft:entity" => Some(Self::ENTITY),
            "minecraft:block" => Some(Self::BLOCK),
            "minecraft:fishing" => Some(Self::FISHING),
            _ => None,
        }
    }
}
