//! Particle types (`ParticleTypes`): every vanilla particle type by registry name
//! and network id, the option data each carries, and their per-type flags.

macro_rules! particle_types {
    ($($variant:ident = $name:literal),* $(,)?) => {
        /// The `minecraft:particle_type` registry in 26.4 registration order: a
        /// variant's position is its network id.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum ParticleType { $($variant),* }
        impl ParticleType {
            pub const ALL: &'static [ParticleType] = &[$(ParticleType::$variant),*];
            /// Registry path (`minecraft:<name>`), also the sprite-set file name.
            pub fn name(self) -> &'static str {
                match self { $(ParticleType::$variant => $name),* }
            }
            pub fn from_name(name: &str) -> Option<Self> {
                let name = name.strip_prefix("minecraft:").unwrap_or(name);
                match name { $($name => Some(ParticleType::$variant),)* _ => None }
            }
        }
    };
}
particle_types! {
    AngryVillager = "angry_villager",
    Block = "block",
    BlockMarker = "block_marker",
    Bubble = "bubble",
    SulfurBubbles = "sulfur_bubbles",
    NoxiousGas = "noxious_gas",
    NoxiousGasCloud = "noxious_gas_cloud",
    Geyser = "geyser",
    GeyserBase = "geyser_base",
    GeyserPoof = "geyser_poof",
    GeyserPlume = "geyser_plume",
    Cloud = "cloud",
    CopperFireFlame = "copper_fire_flame",
    Crit = "crit",
    DamageIndicator = "damage_indicator",
    DragonBreath = "dragon_breath",
    DrippingLava = "dripping_lava",
    FallingLava = "falling_lava",
    LandingLava = "landing_lava",
    DrippingWater = "dripping_water",
    FallingWater = "falling_water",
    Dust = "dust",
    DustColorTransition = "dust_color_transition",
    Effect = "effect",
    ElderGuardian = "elder_guardian",
    EnchantedHit = "enchanted_hit",
    Enchant = "enchant",
    EndRod = "end_rod",
    EntityEffect = "entity_effect",
    ExplosionEmitter = "explosion_emitter",
    Explosion = "explosion",
    Freezing = "freezing",
    Gust = "gust",
    SmallGust = "small_gust",
    GustEmitterLarge = "gust_emitter_large",
    GustEmitterSmall = "gust_emitter_small",
    SonicBoom = "sonic_boom",
    FallingDust = "falling_dust",
    Firework = "firework",
    Fishing = "fishing",
    Flame = "flame",
    Infested = "infested",
    CherryLeaves = "cherry_leaves",
    PaleOakLeaves = "pale_oak_leaves",
    RedPoplarLeaves = "red_poplar_leaves",
    OrangePoplarLeaves = "orange_poplar_leaves",
    YellowPoplarLeaves = "yellow_poplar_leaves",
    TintedLeaves = "tinted_leaves",
    SculkSoul = "sculk_soul",
    SculkCharge = "sculk_charge",
    SculkChargePop = "sculk_charge_pop",
    SoulFireFlame = "soul_fire_flame",
    Soul = "soul",
    Flash = "flash",
    HappyVillager = "happy_villager",
    Composter = "composter",
    Heart = "heart",
    InstantEffect = "instant_effect",
    Item = "item",
    Vibration = "vibration",
    Trail = "trail",
    PauseMobGrowth = "pause_mob_growth",
    ResetMobGrowth = "reset_mob_growth",
    ItemSlime = "item_slime",
    ItemCobweb = "item_cobweb",
    LargeSmoke = "large_smoke",
    Lava = "lava",
    Mycelium = "mycelium",
    Note = "note",
    Poof = "poof",
    Portal = "portal",
    Rain = "rain",
    Smoke = "smoke",
    WhiteSmoke = "white_smoke",
    Sneeze = "sneeze",
    Spit = "spit",
    SquidInk = "squid_ink",
    SweepAttack = "sweep_attack",
    TotemOfUndying = "totem_of_undying",
    Underwater = "underwater",
    Splash = "splash",
    Witch = "witch",
    BubblePop = "bubble_pop",
    CurrentDown = "current_down",
    BubbleColumnUp = "bubble_column_up",
    Nautilus = "nautilus",
    Dolphin = "dolphin",
    CampfireCosySmoke = "campfire_cosy_smoke",
    CampfireSignalSmoke = "campfire_signal_smoke",
    DrippingHoney = "dripping_honey",
    FallingHoney = "falling_honey",
    LandingHoney = "landing_honey",
    FallingNectar = "falling_nectar",
    FallingSporeBlossom = "falling_spore_blossom",
    Ash = "ash",
    CrimsonSpore = "crimson_spore",
    WarpedSpore = "warped_spore",
    SporeBlossomAir = "spore_blossom_air",
    DrippingObsidianTear = "dripping_obsidian_tear",
    FallingObsidianTear = "falling_obsidian_tear",
    LandingObsidianTear = "landing_obsidian_tear",
    ReversePortal = "reverse_portal",
    WhiteAsh = "white_ash",
    SmallFlame = "small_flame",
    Snowflake = "snowflake",
    DrippingDripstoneLava = "dripping_dripstone_lava",
    FallingDripstoneLava = "falling_dripstone_lava",
    DrippingDripstoneWater = "dripping_dripstone_water",
    FallingDripstoneWater = "falling_dripstone_water",
    GlowSquidInk = "glow_squid_ink",
    Glow = "glow",
    WaxOn = "wax_on",
    WaxOff = "wax_off",
    ElectricSpark = "electric_spark",
    Scrape = "scrape",
    Shriek = "shriek",
    EggCrack = "egg_crack",
    DustPlume = "dust_plume",
    TrialSpawnerDetection = "trial_spawner_detection",
    TrialSpawnerDetectionOminous = "trial_spawner_detection_ominous",
    VaultConnection = "vault_connection",
    DustPillar = "dust_pillar",
    OminousSpawning = "ominous_spawning",
    RaidOmen = "raid_omen",
    TrialOmen = "trial_omen",
    BlockCrumble = "block_crumble",
    Firefly = "firefly",
    SulfurCubeGoo = "sulfur_cube_goo",
}

/// The option data a particle type's stream codec carries after its id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParticlePayload {
    /// `SimpleParticleType`: nothing.
    None,
    /// `BlockParticleOption`: a block state id.
    BlockState,
    /// `ColorParticleOption`: an ARGB int.
    Color,
    /// `DustParticleOptions`: a colour and a scale.
    Dust,
    /// `DustColorTransitionOptions`: two colours and a scale.
    DustTransition,
    /// `SpellParticleOption`: a colour and a power.
    Spell,
    /// One bare float: a power, roll, radius or pop chance.
    Scalar,
    /// `ShriekParticleOption`: a VarInt delay.
    Delay,
    /// `TrailParticleOption`: a target, a colour and a duration.
    Trail,
    /// `ItemParticleOption`: an item stack template.
    Item,
    /// `VibrationParticleOption`: a position source and an arrival time.
    Vibration,
    /// `GeyserParticleOptions`: the water blocks.
    Geyser,
    /// `GeyserBaseParticleOptions`: the water blocks and the burst impulse.
    GeyserBase,
}

impl ParticleType {
    /// The `minecraft:particle_type` network id.
    pub const fn id(self) -> i32 {
        self as i32
    }
    /// The type a network id names, none outside the registry.
    pub fn from_id(id: i32) -> Option<Self> {
        Self::ALL.get(usize::try_from(id).ok()?).copied()
    }
    /// What the type's stream codec reads and writes after its id.
    pub const fn payload(self) -> ParticlePayload {
        match self {
            Self::Block
            | Self::BlockMarker
            | Self::FallingDust
            | Self::DustPillar
            | Self::BlockCrumble => ParticlePayload::BlockState,
            Self::EntityEffect | Self::TintedLeaves | Self::Flash => ParticlePayload::Color,
            Self::Dust => ParticlePayload::Dust,
            Self::DustColorTransition => ParticlePayload::DustTransition,
            Self::Effect | Self::InstantEffect => ParticlePayload::Spell,
            Self::DragonBreath | Self::SculkCharge | Self::CurrentDown | Self::BubbleColumnUp => {
                ParticlePayload::Scalar
            }
            Self::Shriek => ParticlePayload::Delay,
            Self::Trail => ParticlePayload::Trail,
            Self::Item => ParticlePayload::Item,
            Self::Vibration => ParticlePayload::Vibration,
            Self::Geyser | Self::GeyserPlume => ParticlePayload::Geyser,
            Self::GeyserBase | Self::GeyserPoof => ParticlePayload::GeyserBase,
            _ => ParticlePayload::None,
        }
    }
    /// The breaking-item crumbs (`BreakingItemParticle`), which take their colour from the
    /// spawn's `ParticleOptions::color`.
    pub fn is_item_crumb(self) -> bool {
        matches!(self, Self::Item | Self::ItemSlime | Self::ItemCobweb)
    }
    /// `ParticleType.getOverrideLimiter` (`ParticleTypes.register(name, true)`):
    /// spawned regardless of distance.
    pub fn override_limiter(self) -> bool {
        matches!(
            self,
            Self::BlockMarker
                | Self::Geyser
                | Self::GeyserBase
                | Self::GeyserPoof
                | Self::GeyserPlume
                | Self::DamageIndicator
                | Self::ElderGuardian
                | Self::ExplosionEmitter
                | Self::Explosion
                | Self::Gust
                | Self::GustEmitterLarge
                | Self::GustEmitterSmall
                | Self::SonicBoom
                | Self::SculkCharge
                | Self::SculkChargePop
                | Self::Vibration
                | Self::Poof
                | Self::Spit
                | Self::SquidInk
                | Self::SweepAttack
                | Self::CampfireCosySmoke
                | Self::CampfireSignalSmoke
                | Self::GlowSquidInk
                | Self::Glow
                | Self::WaxOn
                | Self::WaxOff
                | Self::ElectricSpark
                | Self::Scrape
                | Self::TrialSpawnerDetection
                | Self::TrialSpawnerDetectionOminous
                | Self::VaultConnection
                | Self::OminousSpawning
        )
    }
    /// `SingleQuadParticle.Layer.translucent`: types whose vanilla particle class
    /// hardcodes the translucent layer, drawn after translucent terrain.
    /// `TerrainParticle`, `BreakingItemParticle` and `BlockMarker` resolve their
    /// layer from the sprite instead (`Layer.bySprite`); see the `translucent`
    /// sprite set on the engine.
    pub fn translucent_layer(self) -> bool {
        match self {
            // CampfireSmokeParticle.
            Self::CampfireCosySmoke | Self::CampfireSignalSmoke
            // PlayerCloudParticle.
            | Self::Cloud | Self::Sneeze
            // SpellParticle.
            | Self::Effect | Self::InstantEffect | Self::EntityEffect
            | Self::Witch | Self::Infested | Self::TrialOmen | Self::RaidOmen
            // NoxiousGasParticle.
            | Self::NoxiousGas
            // EmissiveRisingParticle.
            | Self::Soul | Self::SculkSoul
            // SculkChargeParticle, SculkChargePopParticle, ShriekParticle,
            // VibrationSignalParticle, FireflyParticle, OverlayParticle.
            | Self::SculkCharge | Self::SculkChargePop | Self::Shriek
            | Self::Vibration | Self::Firefly | Self::Flash
            // SimpleAnimatedParticle and its subclasses: EndRodParticle,
            // SparkParticle (firework), SquidInkParticle, TotemParticle.
            | Self::EndRod | Self::Firework | Self::SquidInk | Self::GlowSquidInk
            | Self::TotemOfUndying
            // FlyTowardsPositionParticle: its LifetimeAlpha(0, 0.6, 0.25, 1) is not opaque.
            | Self::VaultConnection => true,
            _ => false,
        }
    }
}

/// A particle type as its registry name.
impl From<&ParticleType> for String {
    fn from(particle: &ParticleType) -> Self {
        particle.name().to_owned()
    }
}

/// The particle type of a registry name; an unknown name is refused as itself.
impl TryFrom<String> for ParticleType {
    type Error = String;
    fn try_from(name: String) -> Result<Self, String> {
        Self::from_name(&name).ok_or(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `minecraft:particle_type` in id order, from the 26.4 data generator's `registries.json`.
    const REGISTRY_26_4: &str = "
        angry_villager block block_marker bubble sulfur_bubbles noxious_gas noxious_gas_cloud
        geyser geyser_base geyser_poof geyser_plume cloud copper_fire_flame crit
        damage_indicator dragon_breath dripping_lava falling_lava landing_lava dripping_water
        falling_water dust dust_color_transition effect elder_guardian enchanted_hit enchant
        end_rod entity_effect explosion_emitter explosion freezing gust small_gust
        gust_emitter_large gust_emitter_small sonic_boom falling_dust firework fishing flame
        infested cherry_leaves pale_oak_leaves red_poplar_leaves orange_poplar_leaves
        yellow_poplar_leaves tinted_leaves sculk_soul sculk_charge sculk_charge_pop
        soul_fire_flame soul flash happy_villager composter heart instant_effect item vibration
        trail pause_mob_growth reset_mob_growth item_slime item_cobweb large_smoke lava mycelium
        note poof portal rain smoke white_smoke sneeze spit squid_ink sweep_attack
        totem_of_undying underwater splash witch bubble_pop current_down bubble_column_up
        nautilus dolphin campfire_cosy_smoke campfire_signal_smoke dripping_honey falling_honey
        landing_honey falling_nectar falling_spore_blossom ash crimson_spore warped_spore
        spore_blossom_air dripping_obsidian_tear falling_obsidian_tear landing_obsidian_tear
        reverse_portal white_ash small_flame snowflake dripping_dripstone_lava
        falling_dripstone_lava dripping_dripstone_water falling_dripstone_water glow_squid_ink
        glow wax_on wax_off electric_spark scrape shriek egg_crack dust_plume
        trial_spawner_detection trial_spawner_detection_ominous vault_connection dust_pillar
        ominous_spawning raid_omen trial_omen block_crumble firefly sulfur_cube_goo
    ";

    #[test]
    fn every_id_names_its_26_4_registry_entry() {
        let names: Vec<_> = REGISTRY_26_4.split_whitespace().collect();
        assert_eq!(names.len(), 128);
        assert_eq!(ParticleType::ALL.len(), names.len());
        for (id, name) in (0..).zip(names) {
            let ty = ParticleType::from_id(id).unwrap();
            assert_eq!((ty.name(), ty.id()), (name, id));
            assert_eq!(ParticleType::from_name(name), Some(ty));
        }
        assert_eq!(ParticleType::from_id(-1), None);
        assert_eq!(ParticleType::from_id(128), None);
        assert_eq!(ParticleType::from_name("item_snowball"), None);
    }
}
