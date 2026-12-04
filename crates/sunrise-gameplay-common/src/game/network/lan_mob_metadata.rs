//! Species-specific entity tracker metadata.
use crate::game::villager_metadata::unhappy_counter;
use sunrise_level::effects::ShownEffect;
use sunrise_protocol::entity_data::{Value, serializer};
use sunrise_sim::{
    lan::{
        entity::{EntityState, StaticDefault, avatar_main_arm_meta},
        hub::{Hub, stuck_meta_values},
    },
    mobs::{Extra, Mob, Species, Who},
};

/// Constant base synched-entity-data defaults shared by every mob, in baseline push order.
pub const MOB_BASE_DEFAULTS: &[(u8, i32, StaticDefault)] = &[
    (
        2,
        serializer::OPTIONAL_COMPONENT,
        StaticDefault::EmptyOptText,
    ),
    (3, serializer::BOOLEAN, StaticDefault::Bool(false)),
    (5, serializer::BOOLEAN, StaticDefault::Bool(false)),
    (8, serializer::BYTE, StaticDefault::Byte(0)),
    (9, serializer::FLOAT, StaticDefault::Float(1.0)),
    (10, serializer::PARTICLES, StaticDefault::EmptyParticles),
    (11, serializer::BOOLEAN, StaticDefault::Bool(false)),
    (12, serializer::INT, StaticDefault::Int(0)),
    (13, serializer::INT, StaticDefault::Int(0)),
    (15, serializer::BYTE, StaticDefault::Byte(0)),
];

/// The SynchedEntityData index of the baby flag: AgeableMob.DATA_BABY_ID and
/// Zombie.DATA_BABY_ID (Zoglin's too) are the first entry after Mob's (16);
/// Piglin's comes after AbstractPiglin's zombification flag (17). Every
/// AgeableMob has one, the happy ghast and the nautilus included (#6133).
pub fn baby_index(species: Species) -> Option<u8> {
    use Species as S;
    match species {
        S::Piglin => Some(17),
        s if sunrise_sim::mobs::finalize::ageable(s)
            || sunrise_sim::mobs::doors::is_zombie(s)
            || s == S::Zoglin =>
        {
            Some(16)
        }
        _ => None,
    }
}

/// The variant and look entries of `mob_meta`'s mobs (registry holders, the
/// fish's, the bee's, the copper golem's weathering...), in a match of their
/// own: `mob_meta`'s arms hold these mobs' other entries.
fn mob_variant_meta(
    m: &Mob,
    hub: &Hub,
    meta: &mut Vec<(u8, i32, Value)>,
    copy_defaults: &mut Vec<(u8, i32, StaticDefault)>,
) {
    let (kind, e) = (m.kind.id.as_str(), &m.extra);
    match kind {
        // Axolotl.DATA_VARIANT (after AgeableMob's two).
        "minecraft:axolotl" => {
            if e.variant != 0 {
                meta.push((18, serializer::INT, Value::Int(i32::from(e.variant))));
            }
        }
        "minecraft:pig" | "minecraft:cow" | "minecraft:chicken" => {
            let defaults = hub.default_mob_variants();
            let (v_idx, v_ser, default_v, s_idx, s_ser, default_s, v_id, s_id) = match kind {
                "minecraft:pig" => (
                    19,
                    serializer::PIG_VARIANT,
                    defaults.pig,
                    20,
                    serializer::PIG_SOUND_VARIANT,
                    defaults.pig_sound,
                    e.pig_variant.map(|r| r.network_id() as i32),
                    e.pig_sound_variant.map(|r| r.network_id() as i32),
                ),
                "minecraft:cow" => (
                    18,
                    serializer::COW_VARIANT,
                    defaults.cow,
                    19,
                    serializer::COW_SOUND_VARIANT,
                    defaults.cow_sound,
                    e.cow_variant.map(|r| r.network_id() as i32),
                    e.cow_sound_variant.map(|r| r.network_id() as i32),
                ),
                _ => (
                    18,
                    serializer::CHICKEN_VARIANT,
                    defaults.chicken,
                    19,
                    serializer::CHICKEN_SOUND_VARIANT,
                    defaults.chicken_sound,
                    e.chicken_variant.map(|r| r.network_id() as i32),
                    e.chicken_sound_variant.map(|r| r.network_id() as i32),
                ),
            };
            if let Some(v) = v_id.or(default_v)
                && Some(v) != default_v
            {
                meta.push((v_idx, v_ser, Value::Id(v)));
            }
            if let Some(v) = default_v {
                copy_defaults.push((v_idx, v_ser, StaticDefault::Id(v)));
            }
            if let Some(v) = s_id.or(default_s)
                && Some(v) != default_s
            {
                meta.push((s_idx, s_ser, Value::Id(v)));
            }
            if let Some(v) = default_s {
                copy_defaults.push((s_idx, s_ser, StaticDefault::Id(v)));
            }
        }
        // Frog.DATA_VARIANT_ID: the world table's network id directly (`RegistryRef<FrogVariant>`).
        "minecraft:frog" => {
            let default_id = hub.default_mob_variants().frog;
            let variant_id = e.frog_variant.map(|r| r.network_id() as i32).or(default_id);
            if let Some(v) = variant_id
                && Some(v) != default_id
            {
                meta.push((18, serializer::FROG_VARIANT, Value::Id(v)));
            }
            if let Some(v) = default_id {
                copy_defaults.push((18, serializer::FROG_VARIANT, StaticDefault::Id(v)));
            }
        }
        // ZombieNautilus.DATA_VARIANT_ID carries the world table's network id
        // directly (`RegistryRef<ZombieNautilusVariant>`).
        "minecraft:zombie_nautilus" => {
            let default = hub.default_mob_variants().zombie_nautilus;
            let variant_id = e
                .zombie_nautilus_variant
                .map(|r| r.network_id() as i32)
                .or(default);
            if let Some(v) = variant_id
                && Some(v) != default
            {
                meta.push((21, serializer::ZOMBIE_NAUTILUS_VARIANT, Value::Id(v)));
            }
            if let Some(v) = default {
                copy_defaults.push((
                    21,
                    serializer::ZOMBIE_NAUTILUS_VARIANT,
                    StaticDefault::Id(v),
                ));
            }
        }
        // Rabbit.DATA_TYPE_ID (after AgeableMob's two) and
        // Parrot.DATA_VARIANT_ID (after TamableAnimal's two and its flags and
        // owner). The fox's type goes with its flags (#2538).
        "minecraft:rabbit" | "minecraft:parrot" => {
            let index = if kind == "minecraft:parrot" { 20 } else { 18 };
            if e.variant != 0 {
                meta.push((index, serializer::INT, Value::Int(i32::from(e.variant))));
            }
        }
        // Bee.DATA_FLAGS_ID (rolling 2, stung 4, nectar 8) and
        // DATA_ANGER_END_TIME: the texture shows the nectar and the anger.
        "minecraft:bee" => {
            let bee = sunrise_sim::mobs::bee::get(m);
            let flags = bee.map_or(0, |b| b.flags);
            if flags != 0 {
                meta.push((18, serializer::BYTE, Value::Byte(flags as i8)));
            }
            copy_defaults.push((18, serializer::BYTE, StaticDefault::Byte(0)));
            let anger_end = bee.map_or(-1, |b| b.anger_end);
            if anger_end != -1 {
                meta.push((19, serializer::LONG, Value::Long(anger_end)));
            }
            copy_defaults.push((19, serializer::LONG, StaticDefault::Long(-1)));
        }
        // AbstractFish.FROM_BUCKET takes 16: Salmon.DATA_TYPE (small 0,
        // medium 1, large 2; medium is the data's default, so always sent),
        // Pufferfish.PUFF_STATE and TropicalFish.DATA_ID_TYPE_VARIANT: the
        // pattern's packed id (size, then index << 8), base colour << 16 and
        // pattern colour << 24.
        "minecraft:salmon" => {
            meta.push((17, serializer::INT, Value::Int(i32::from(e.variant.min(2)))));
        }
        "minecraft:pufferfish" => {
            if e.size > 0 {
                meta.push((17, serializer::INT, Value::Int(e.size)));
            }
            copy_defaults.push((17, serializer::INT, StaticDefault::Int(0)));
        }
        "minecraft:tropical_fish" => {
            let pattern = e.variant.min(11);
            let packed = i32::from(pattern >= 6)
                | i32::from(pattern % 6) << 8
                | i32::from(e.variant2 & 15) << 16
                | i32::from(e.variant3 & 15) << 24;
            if packed != 0 {
                meta.push((17, serializer::INT, Value::Int(packed)));
            }
        }
        // Tadpole.AGE_LOCKED (after AbstractFish's FROM_BUCKET).
        "minecraft:tadpole" => {
            if e.age_locked {
                meta.push((17, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((17, serializer::BOOLEAN, StaticDefault::Bool(false)));
        }
        // CopperGolem.DATA_WEATHER_STATE: unaffected 0 to oxidized 3, and it
        // goes back down when the golem is scraped.
        "minecraft:copper_golem" => {
            if e.variant != 0 {
                meta.push((
                    16,
                    serializer::WEATHERING_COPPER_STATE,
                    Value::Id(i32::from(e.variant.min(3))),
                ));
            }
            copy_defaults.push((
                16,
                serializer::WEATHERING_COPPER_STATE,
                StaticDefault::Id(0),
            ));
        }
        // Ghast.DATA_IS_CHARGING: the shooting texture.
        "minecraft:ghast" => {
            if e.flag {
                meta.push((16, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((16, serializer::BOOLEAN, StaticDefault::Bool(false)));
        }
        // WitherBoss.DATA_ID_INV (after the three head targets): the
        // invulnerable ticks, the blinking texture and the growing scale.
        "minecraft:wither" => {
            if e.counter > 0 {
                meta.push((19, serializer::INT, Value::Int(e.counter)));
            }
            copy_defaults.push((19, serializer::INT, StaticDefault::Int(0)));
        }
        _ => {}
    }
}

/// A mob's synched data as ServerEntity sends it (only the values that differ
/// from the defaults the client constructs), with vanilla's entry indices:
/// Entity 0..=7, LivingEntity 8..=14, Mob 15, then the subclasses.
/// Writes metadata and tiered defaults directly into `state`.
pub fn mob_meta(
    m: &Mob,
    hub: &Hub,
    player_entity: Option<i32>,
    game_time: i64,
    state: &mut EntityState,
) {
    state.static_defaults = MOB_BASE_DEFAULTS;
    let meta = &mut state.meta;
    let copy_defaults = &mut state.copy_defaults;
    let defaults = &mut state.defaults;
    // The entries are the class's: a content mod's living type has its template's.
    let kind = m.kind.class_id();
    // Entity.DATA_SHARED_FLAGS_ID: on fire 0x01, sprinting 0x08, swimming 0x10, invisible 0x20, glowing 0x40.
    let shared = i8::from(m.is_on_fire())
        | i8::from(m.extra.sprinting) << 3
        | i8::from(m.species() == Species::Drowned && m.extra.flag) << 4
        | i8::from(m.is_invisible()) << 5
        | i8::from(m.is_currently_glowing()) << 6;
    if shared != 0 {
        meta.push((0, serializer::BYTE, Value::Byte(shared)));
    }
    // Entity.DATA_POSE: the pose the species keeps in its own fields.
    let pose = sunrise_sim::mobs::sync::pose_id(m);
    if pose != 0 {
        meta.push((6, serializer::POSE, Value::Id(i32::from(pose))));
    }
    // LivingEntity.DATA_SLEEPING_POS_ID: the bed a sleeping villager lies in.
    if let Some(bed) = sunrise_sim::mobs::villager::sleeping_pos(m) {
        meta.push((14, serializer::OPTIONAL_BLOCK_POS, Value::OptPos(Some(bed))));
    }
    if let Some(name) = &m.custom_name {
        meta.push((
            2,
            serializer::OPTIONAL_COMPONENT,
            Value::OptText(Some(crate::game::name_component::name_component(m, name))),
        ));
    }
    if m.name_visible {
        meta.push((3, serializer::BOOLEAN, Value::Bool(true)));
    }
    // Entity.DATA_NO_GRAVITY (`setNoGravity`: `/data`, a summon's NoGravity, a mod).
    if m.no_gravity {
        meta.push((5, serializer::BOOLEAN, Value::Bool(true)));
    }
    // A witch drinking and a piglin admiring do not use the active hand.
    let uses_item = sunrise_sim::mobs::spear_use::is_using_item(m);
    let using = i8::from(uses_item) | i8::from(m.extra.using_off_hand) << 1;
    if using != 0 {
        meta.push((8, serializer::BYTE, Value::Byte(using)));
    }
    // LivingEntity.DATA_HEALTH_ID: defined as 1, then set to the max health.
    let health = m.health.max(0.0);
    if health != 1.0 {
        meta.push((9, serializer::FLOAT, Value::Float(health)));
    }
    // LivingEntity.DATA_EFFECT_PARTICLES and DATA_EFFECT_AMBIENCE_ID.
    match &m.extra.modified_effect_particles {
        Some(modified) => meta.extend_from_slice(&modified.meta),
        None => meta.extend(hub.effect_meta(mob_effects(m))),
    }
    // LivingEntity.DATA_ARROW_COUNT_ID and DATA_STINGER_COUNT_ID.
    stuck_meta_values(meta, (m.extra.stuck.arrows, m.extra.stuck.stingers));
    // Mob.DATA_MOB_FLAGS_ID: no AI 1, left-handed 2, aggressive 4.
    let flags =
        i8::from(m.no_ai) | i8::from(m.extra.left_handed) << 1 | i8::from(m.ai.aggressive) << 2;
    if flags != 0 {
        meta.push((15, serializer::BYTE, Value::Byte(flags)));
    }
    // AgeableMob.DATA_BABY_ID (and Zombie's, Zoglin's, Piglin's).
    if let Some(index) = baby_index(m.species()) {
        if m.is_baby() {
            meta.push((index, serializer::BOOLEAN, Value::Bool(true)));
        }
        copy_defaults.push((index, serializer::BOOLEAN, StaticDefault::Bool(false)));
        // AgeableMob.AGE_LOCKED, the entry after it (not Zombie's or Piglin's).
        if index == 16 && sunrise_sim::mobs::finalize::ageable(m.species()) {
            if m.extra.age_locked {
                meta.push((17, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((17, serializer::BOOLEAN, StaticDefault::Bool(false)));
        }
    }
    let e = &m.extra;
    // Pig.DATA_BOOST_TIME and Strider.DATA_BOOST_TIME (18, first after AgeableMob).
    if matches!(kind, "minecraft:pig" | "minecraft:strider") && e.counter2 > 0 {
        meta.push((18, serializer::INT, Value::Int(e.counter2)));
    }
    mob_variant_meta(m, hub, meta, copy_defaults);
    mob_raider_meta(m, meta, copy_defaults);
    match kind {
        "minecraft:guardian" | "minecraft:elder_guardian" => {
            // Guardian.DATA_ID_MOVING and DATA_ID_ATTACK_TARGET.
            if e.flag2 {
                meta.push((16, serializer::BOOLEAN, Value::Bool(true)));
            }
            let target = if e.flag {
                m.ai.target.and_then(|who| match who {
                    Who::Player => player_entity,
                    Who::Mob(id) => Some(id as i32),
                })
            } else {
                None
            };
            if let Some(target) = target {
                meta.push((17, serializer::INT, Value::Int(target)));
            }
            copy_defaults.push((16, serializer::BOOLEAN, StaticDefault::Bool(false)));
            copy_defaults.push((17, serializer::INT, StaticDefault::Int(0)));
        }
        // Bat.DATA_ID_FLAGS: resting in bit 0, flying by default.
        "minecraft:bat" => {
            if e.flag {
                meta.push((16, serializer::BYTE, Value::Byte(1)));
            }
            copy_defaults.push((16, serializer::BYTE, StaticDefault::Byte(0)));
        }
        // SnowGolem.DATA_PUMPKIN_ID: 16 while the pumpkin is on (the default).
        "minecraft:snow_golem" => {
            if e.sheared {
                meta.push((16, serializer::BYTE, Value::Byte(0)));
            }
            copy_defaults.push((16, serializer::BYTE, StaticDefault::Byte(16)));
        }
        // MushroomCow.DATA_TYPE (after AgeableMob's two): 0 red, 1 brown.
        "minecraft:mooshroom" => {
            if e.variant == 1 {
                meta.push((18, serializer::INT, Value::Int(1)));
            }
            copy_defaults.push((18, serializer::INT, StaticDefault::Int(0)));
        }
        // AbstractPiglin.DATA_IMMUNE_TO_ZOMBIFICATION (16) and Piglin.DATA_IS_DANCING (19).
        "minecraft:piglin" => {
            if e.flag2 {
                meta.push((16, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((16, serializer::BOOLEAN, StaticDefault::Bool(false)));
            if e.scratch[0] > 0 {
                meta.push((19, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((19, serializer::BOOLEAN, StaticDefault::Bool(false)));
        }
        // Sheep.DATA_WOOL_ID: the colour in the low nibble, 16 when sheared.
        "minecraft:sheep" => {
            let value = (e.color & 15) | if e.sheared { 16 } else { 0 };
            if value != 0 {
                meta.push((18, serializer::BYTE, Value::Byte(value as i8)));
            }
            copy_defaults.push((18, serializer::BYTE, StaticDefault::Byte(0)));
        }
        // Fox.DATA_TYPE_ID and DATA_FLAGS_ID (after AgeableMob's two; sleeping 32, ...).
        "minecraft:fox" => {
            if e.variant != 0 {
                meta.push((18, serializer::INT, Value::Int(i32::from(e.variant))));
            }
            copy_defaults.push((18, serializer::INT, StaticDefault::Int(0)));
            let flags = (e.ints[0] & 0xff) as u8 as i8;
            if flags != 0 {
                meta.push((19, serializer::BYTE, Value::Byte(flags)));
            }
            copy_defaults.push((19, serializer::BYTE, StaticDefault::Byte(0)));
        }
        "minecraft:parrot" => {
            // TamableAnimal.DATA_FLAGS_ID: in the sitting pose 1, tame 4.
            let flags = i8::from(e.sitting_pose) | if e.tame { 4 } else { 0 };
            if flags != 0 {
                meta.push((18, serializer::BYTE, Value::Byte(flags)));
            }
        }
        "minecraft:cat" | "minecraft:wolf" => {
            // TamableAnimal.DATA_FLAGS_ID: in the sitting pose 1, tame 4.
            let flags = i8::from(e.sitting_pose) | if e.tame { 4 } else { 0 };
            if flags != 0 {
                meta.push((18, serializer::BYTE, Value::Byte(flags)));
            }
            if kind == "minecraft:cat" {
                // Cat.DATA_VARIANT_ID and DATA_SOUND_VARIANT_ID carry world network ids.
                if let Some(r) = e.cat_variant {
                    meta.push((
                        20,
                        serializer::CAT_VARIANT,
                        Value::Id(r.network_id() as i32),
                    ));
                }
                if let Some(r) = e.cat_sound_variant {
                    meta.push((
                        24,
                        serializer::CAT_SOUND_VARIANT,
                        Value::Id(r.network_id() as i32),
                    ));
                }
            } else {
                // Wolf.DATA_VARIANT_ID and DATA_SOUND_VARIANT_ID carry world network ids.
                if let Some(r) = e.wolf_variant {
                    meta.push((
                        23,
                        serializer::WOLF_VARIANT,
                        Value::Id(r.network_id() as i32),
                    ));
                }
                if let Some(r) = e.wolf_sound_variant {
                    meta.push((
                        24,
                        serializer::WOLF_SOUND_VARIANT,
                        Value::Id(r.network_id() as i32),
                    ));
                }
            }
            // Cat.IS_LYING and RELAX_STATE_ONE.
            if kind == "minecraft:cat" {
                for (index, on) in [(21, e.flag), (22, e.relax_one)] {
                    if on {
                        meta.push((index, serializer::BOOLEAN, Value::Bool(true)));
                    }
                    copy_defaults.push((index, serializer::BOOLEAN, StaticDefault::Bool(false)));
                }
            }
            // Wolf.DATA_COLLAR_COLOR and Cat's, red by default.
            let collar = if kind == "minecraft:cat" { 23 } else { 21 };
            let red = i32::from(sunrise_sim::mobs::tame::RED);
            if i32::from(e.color & 15) != red {
                meta.push((collar, serializer::INT, Value::Int(i32::from(e.color & 15))));
            }
            copy_defaults.push((collar, serializer::INT, StaticDefault::Int(red)));
            // Wolf.DATA_ANGER_END_TIME: the game time the anger ends, -1 when calm.
            if kind == "minecraft:wolf" {
                // Wolf.DATA_INTERESTED_ID: BegGoal's flag, the head tilt.
                if e.flag {
                    meta.push((20, serializer::BOOLEAN, Value::Bool(true)));
                }
                copy_defaults.push((20, serializer::BOOLEAN, StaticDefault::Bool(false)));
                if e.anger > 0 {
                    let end = game_time + i64::from(e.anger);
                    meta.push((22, serializer::LONG, Value::Long(end)));
                }
                copy_defaults.push((22, serializer::LONG, StaticDefault::Long(-1)));
            }
        }
        "minecraft:horse"
        | "minecraft:donkey"
        | "minecraft:mule"
        | "minecraft:llama"
        | "minecraft:trader_llama"
        | "minecraft:skeleton_horse"
        | "minecraft:zombie_horse"
        | "minecraft:camel" => {
            // AbstractHorse.DATA_ID_FLAGS: tame 2, eating 16 (grazing), standing 32 (rearing).
            let grazes = sunrise_sim::mobs::equine::grazes(m.species());
            let flags = if e.tame { 2 } else { 0 }
                | if grazes && e.flag { 16 } else { 0 }
                | if grazes && e.counter > 0 { 32 } else { 0 };
            if flags != 0 {
                meta.push((18, serializer::BYTE, Value::Byte(flags)));
            }
            copy_defaults.push((18, serializer::BYTE, StaticDefault::Byte(0)));
            if kind == "minecraft:horse" {
                let v = i32::from(e.variant) | i32::from(e.variant2) << 8;
                if v != 0 {
                    meta.push((19, serializer::INT, Value::Int(v)));
                }
            } else if kind.ends_with("llama") {
                if e.chested {
                    meta.push((19, serializer::BOOLEAN, Value::Bool(true)));
                }
                meta.push((
                    20,
                    serializer::INT,
                    Value::Int(i32::from(e.variant2.max(1))),
                ));
                if e.variant != 0 {
                    meta.push((21, serializer::INT, Value::Int(i32::from(e.variant))));
                }
            } else if (kind == "minecraft:donkey" || kind == "minecraft:mule") && e.chested {
                meta.push((19, serializer::BOOLEAN, Value::Bool(true)));
            }
        }
        // HappyGhast.STAYS_STILL (after AgeableMob's two and IS_LEASH_HOLDER).
        "minecraft:happy_ghast" => {
            // HappyGhast.IS_LEASH_HOLDER (`setLeashHolder` in `tick`).
            if sunrise_sim::mobs::happy_ghast::is_leash_holder(m) {
                meta.push((18, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((18, serializer::BOOLEAN, StaticDefault::Bool(false)));
            if sunrise_sim::mobs::happy_ghast::on_still_timeout(m) {
                meta.push((19, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((19, serializer::BOOLEAN, StaticDefault::Bool(false)));
        }
        // Villager.DATA_VILLAGER_DATA and ZombieVillager's (after Zombie's three).
        "minecraft:villager" | "minecraft:zombie_villager" => {
            use sunrise_sim::mobs::villager::VILLAGER_TYPES;
            if kind == "minecraft:villager" {
                unhappy_counter(m, meta, defaults);
            } else {
                // ZombieVillager.DATA_CONVERTING_ID: the cure's shaking.
                if sunrise_sim::mobs::zombie_villager::is_converting(m) {
                    meta.push((19, serializer::BOOLEAN, Value::Bool(true)));
                }
                copy_defaults.push((19, serializer::BOOLEAN, StaticDefault::Bool(false)));
            }
            let villager_type = VILLAGER_TYPES[e.variant as usize % VILLAGER_TYPES.len()];
            let profession =
                sunrise_sim::mobs::villager::profession_id(e.profession.index().unwrap_or(0));
            if let (Some(t), Some(p)) = (
                hub.registry_id_minecraft("minecraft:villager_type", villager_type),
                hub.registry_id_minecraft("minecraft:villager_profession", profession),
            ) {
                let index = if kind == "minecraft:villager" { 19 } else { 20 };
                let level = e.villager_level.max(1);
                meta.push((
                    index,
                    serializer::VILLAGER_DATA,
                    Value::Ids(vec![t, p, level]),
                ));
            }
        }
        // Phantom.ID_SIZE (after Mob's flags).
        "minecraft:phantom" => {
            if e.size > 0 {
                meta.push((16, serializer::INT, Value::Int(e.size)));
            }
            copy_defaults.push((16, serializer::INT, StaticDefault::Int(0)));
        }
        // AbstractCubeMob.ID_SIZE; SulfurCube then syncs MAX_FUSE and FROM_BUCKET (#13721).
        "minecraft:slime" | "minecraft:magma_cube" | "minecraft:sulfur_cube" => {
            if e.size > 1 {
                meta.push((18, serializer::INT, Value::Int(e.size)));
            }
            copy_defaults.push((18, serializer::INT, StaticDefault::Int(1)));
            if kind == "minecraft:sulfur_cube" {
                // Synced MAX_FUSE, not the countdown, for late trackers and updates.
                let max = sunrise_sim::mobs::sulfur_cube::max_fuse(m);
                if max != -1 {
                    meta.push((19, serializer::INT, Value::Int(max)));
                }
                copy_defaults.push((19, serializer::INT, StaticDefault::Int(-1)));
                if e.scratch[3] != 0 {
                    meta.push((20, serializer::BOOLEAN, Value::Bool(true)));
                }
                copy_defaults.push((20, serializer::BOOLEAN, StaticDefault::Bool(false)));
            }
        }
        // Creeper.DATA_SWELL_DIR, DATA_IS_POWERED and DATA_IS_IGNITED.
        "minecraft:creeper" => {
            meta.push((16, serializer::INT, Value::Int(e.counter)));
            if e.charged {
                meta.push((17, serializer::BOOLEAN, Value::Bool(true)));
            }
            if e.flag {
                meta.push((18, serializer::BOOLEAN, Value::Bool(true)));
            }
        }
        // Pillager.IS_CHARGING_CROSSBOW: charge pose and loading animation.
        "minecraft:pillager" => {
            if e.flag {
                meta.push((17, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((17, serializer::BOOLEAN, StaticDefault::Bool(false)));
        }
        // Panda counters, genes, and flags after AgeableMob's two.
        "minecraft:panda" => {
            let (flags, counters) = sunrise_sim::mobs::panda::get(m)
                .map_or((0, [0; 3]), |s| (s.flags, [s.unhappy, s.sneeze, s.eat]));
            for (index, value) in (18..).zip(counters) {
                if value != 0 {
                    meta.push((index, serializer::INT, Value::Int(value)));
                }
                copy_defaults.push((index, serializer::INT, StaticDefault::Int(0)));
            }
            for (index, gene) in [(21, e.variant), (22, e.variant2)] {
                if gene != 0 {
                    meta.push((index, serializer::BYTE, Value::Byte(gene as i8)));
                }
                copy_defaults.push((index, serializer::BYTE, StaticDefault::Byte(0)));
            }
            if flags != 0 {
                meta.push((23, serializer::BYTE, Value::Byte(flags as i8)));
            }
            copy_defaults.push((23, serializer::BYTE, StaticDefault::Byte(0)));
        }
        // PolarBear.DATA_STANDING_ID (after AgeableMob's two).
        "minecraft:polar_bear" => {
            if e.flag {
                meta.push((18, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((18, serializer::BOOLEAN, StaticDefault::Bool(false)));
        }
        // SpellcasterIllager.DATA_SPELL_CASTING_ID: the casting pose.
        "minecraft:evoker" | "minecraft:illusioner" => {
            if e.variant2 != 0 {
                meta.push((17, serializer::BYTE, Value::Byte(e.variant2 as i8)));
            }
            copy_defaults.push((17, serializer::BYTE, StaticDefault::Byte(0)));
        }
        // Warden.CLIENT_ANGER_LEVEL: the heartbeat's pace.
        "minecraft:warden" => {
            let anger = e.warden.as_ref().map_or(0, |w| w.client_anger);
            if anger != 0 {
                meta.push((16, serializer::INT, Value::Int(anger)));
            }
            copy_defaults.push((16, serializer::INT, StaticDefault::Int(0)));
        }
        // Sniffer.DATA_STATE (after AgeableMob's two).
        "minecraft:sniffer" => {
            if e.variant != 0 {
                meta.push((
                    18,
                    serializer::SNIFFER_STATE,
                    Value::Id(i32::from(e.variant)),
                ));
            }
            copy_defaults.push((18, serializer::SNIFFER_STATE, StaticDefault::Id(0)));
        }
        // Shulker.DATA_ATTACH_FACE_ID, DATA_PEEK_ID and DATA_COLOR_ID (16 for none).
        "minecraft:shulker" => {
            if e.variant3 != 0 {
                meta.push((16, serializer::DIRECTION, Value::Id(i32::from(e.variant3))));
            }
            copy_defaults.push((16, serializer::DIRECTION, StaticDefault::Id(0)));
            if e.counter != 0 {
                meta.push((17, serializer::BYTE, Value::Byte(e.counter as i8)));
            }
            copy_defaults.push((17, serializer::BYTE, StaticDefault::Byte(0)));
            if e.color != 16 {
                meta.push((18, serializer::BYTE, Value::Byte(e.color as i8)));
            }
            copy_defaults.push((18, serializer::BYTE, StaticDefault::Byte(16)));
        }
        // Vex.DATA_FLAGS_ID: charging in bit 0.
        "minecraft:vex" => {
            if e.flag {
                meta.push((16, serializer::BYTE, Value::Byte(1)));
            }
            copy_defaults.push((16, serializer::BYTE, StaticDefault::Byte(0)));
        }
        // GlowSquid.DATA_DARK_TICKS_REMAINING (after AgeableMob's two).
        "minecraft:glow_squid" => {
            let ticks = sunrise_sim::mobs::aquatic::dark_ticks(m);
            if ticks != 0 {
                meta.push((18, serializer::INT, Value::Int(ticks)));
            }
            copy_defaults.push((18, serializer::INT, StaticDefault::Int(0)));
        }
        // Ocelot.DATA_TRUSTING (after AgeableMob's two).
        "minecraft:ocelot" => {
            if e.trusting {
                meta.push((18, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((18, serializer::BOOLEAN, StaticDefault::Bool(false)));
        }
        // Mannequin inherits Avatar's main arm, plus DATA_PROFILE, DATA_IMMOVABLE, DATA_DESCRIPTION.
        "minecraft:mannequin" => {
            avatar_main_arm_meta(e.main_hand_left, meta, copy_defaults);
            if let Some(profile) = &m.profile {
                meta.push((
                    17,
                    serializer::RESOLVABLE_PROFILE,
                    Value::Profile(profile.clone()),
                ));
            }
            if e.immovable {
                meta.push((18, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((18, serializer::BOOLEAN, StaticDefault::Bool(false)));
            let default = sunrise_sim::mobs::MannequinDescription::Default.component();
            let shown = e.description.component();
            if shown != default {
                meta.push((19, serializer::OPTIONAL_COMPONENT, Value::OptText(shown)));
            }
            defaults.push((19, serializer::OPTIONAL_COMPONENT, Value::OptText(default)));
        }
        // Creaking.CAN_MOVE, IS_ACTIVE and IS_TEARING_DOWN.
        "minecraft:creaking" => {
            if e.flag2 {
                meta.push((16, serializer::BOOLEAN, Value::Bool(false)));
            }
            copy_defaults.push((16, serializer::BOOLEAN, StaticDefault::Bool(true)));
            if e.flag {
                meta.push((17, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((17, serializer::BOOLEAN, StaticDefault::Bool(false)));
            if sunrise_sim::mobs::creaking::tearing_down(m) {
                meta.push((18, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((18, serializer::BOOLEAN, StaticDefault::Bool(false)));
        }
        // Allay.DATA_DANCING and DATA_CAN_DUPLICATE.
        "minecraft:allay" => {
            if e.flag {
                meta.push((16, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((16, serializer::BOOLEAN, StaticDefault::Bool(false)));
            if e.egg_time > 0 {
                meta.push((17, serializer::BOOLEAN, Value::Bool(false)));
            }
            copy_defaults.push((17, serializer::BOOLEAN, StaticDefault::Bool(true)));
        }
        // Axolotl.DATA_PLAYING_DEAD (after DATA_VARIANT).
        "minecraft:axolotl" => {
            if sunrise_sim::mobs::axolotl::is_playing_dead(m) {
                meta.push((19, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((19, serializer::BOOLEAN, StaticDefault::Bool(false)));
        }
        // CopperGolem.COPPER_GOLEM_STATE (after DATA_WEATHER_STATE).
        "minecraft:copper_golem" => {
            if e.variant3 != 0 {
                meta.push((
                    17,
                    serializer::COPPER_GOLEM_STATE,
                    Value::Id(i32::from(e.variant3)),
                ));
            }
            copy_defaults.push((17, serializer::COPPER_GOLEM_STATE, StaticDefault::Id(0)));
        }
        // Armadillo.ARMADILLO_STATE (after AgeableMob's two).
        "minecraft:armadillo" => {
            let state = sunrise_sim::mobs::armadillo::state(m);
            if state != 0 {
                meta.push((18, serializer::ARMADILLO_STATE, Value::Id(i32::from(state))));
            }
            copy_defaults.push((18, serializer::ARMADILLO_STATE, StaticDefault::Id(0)));
        }
        // Frog.DATA_TONGUE_TARGET_ID (after variant): entity id + 1 wrapping, 0 for none.
        "minecraft:frog" => {
            if let Some(target) = e.frog.tongue_target {
                let id = (target as i32).wrapping_add(1);
                meta.push((19, serializer::OPTIONAL_UNSIGNED_INT, Value::Id(id)));
            }
            copy_defaults.push((19, serializer::OPTIONAL_UNSIGNED_INT, StaticDefault::Id(0)));
        }
        // Goat.DATA_HAS_LEFT_HORN and DATA_HAS_RIGHT_HORN: both true by default.
        "minecraft:goat" => {
            for (index, lost) in [(19, e.lost_horns[0]), (20, e.lost_horns[1])] {
                if lost {
                    meta.push((index, serializer::BOOLEAN, Value::Bool(false)));
                }
                copy_defaults.push((index, serializer::BOOLEAN, StaticDefault::Bool(true)));
            }
        }
        "minecraft:enderman" => enderman(e, meta, copy_defaults),
        // Zombie.DATA_DROWNED_CONVERSION_ID (after DATA_BABY_ID and DATA_SPECIAL_TYPE_ID).
        "minecraft:zombie" | "minecraft:husk" => {
            if e.counter2 > 0 {
                meta.push((18, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((18, serializer::BOOLEAN, StaticDefault::Bool(false)));
        }
        // Skeleton.DATA_STRAY_CONVERSION_ID (first entry after Mob's).
        "minecraft:skeleton" => {
            if e.counter2 > 0 {
                meta.push((16, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((16, serializer::BOOLEAN, StaticDefault::Bool(false)));
        }
        // Bogged.DATA_SHEARED (first entry after Mob's).
        "minecraft:bogged" => {
            if e.sheared {
                meta.push((16, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((16, serializer::BOOLEAN, StaticDefault::Bool(false)));
        }
        // AbstractVillager.DATA_UNHAPPY_COUNTER (after AgeableMob's two).
        "minecraft:wandering_trader" => unhappy_counter(m, meta, defaults),
        // Hoglin.DATA_IMMUNE_TO_ZOMBIFICATION and AbstractPiglin's.
        "minecraft:hoglin" | "minecraft:piglin_brute" => {
            let index = if kind == "minecraft:hoglin" { 18 } else { 16 };
            if e.flag2 {
                meta.push((index, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((index, serializer::BOOLEAN, StaticDefault::Bool(false)));
        }
        // Blaze.DATA_FLAGS_ID: charged 1, which makes it burn.
        "minecraft:blaze" => {
            if e.flag {
                meta.push((16, serializer::BYTE, Value::Byte(1)));
            }
            copy_defaults.push((16, serializer::BYTE, StaticDefault::Byte(0)));
        }
        // Turtle.HAS_EGG and LAYING_EGG (after AgeableMob's two).
        "minecraft:turtle" => {
            if e.flag {
                meta.push((18, serializer::BOOLEAN, Value::Bool(true)));
            }
            if e.flag2 {
                meta.push((19, serializer::BOOLEAN, Value::Bool(true)));
            }
            copy_defaults.push((18, serializer::BOOLEAN, StaticDefault::Bool(false)));
            copy_defaults.push((19, serializer::BOOLEAN, StaticDefault::Bool(false)));
        }
        // WitherBoss.DATA_TARGET_B and DATA_TARGET_C (after DATA_TARGET_A).
        "minecraft:wither" => {
            for (k, index) in [(0, 17), (1, 18)] {
                let target = match e.ints[k] {
                    0 => None,
                    -1 => player_entity,
                    id => Some(id),
                };
                if let Some(target) = target {
                    meta.push((index, serializer::INT, Value::Int(target)));
                }
                copy_defaults.push((index, serializer::INT, StaticDefault::Int(0)));
            }
        }
        _ => {}
    }
    // Camel.DASH and LAST_POSE_CHANGE_TICK (after AbstractHorse's flags).
    if sunrise_sim::mobs::camel::is_camel(m.species()) {
        if e.flag2 {
            meta.push((19, serializer::BOOLEAN, Value::Bool(true)));
        }
        copy_defaults.push((19, serializer::BOOLEAN, StaticDefault::Bool(false)));
        let tick = sunrise_sim::mobs::camel::synced_pose_tick(m, game_time);
        if tick != 0 {
            meta.push((20, serializer::LONG, Value::Long(tick)));
        }
        copy_defaults.push((20, serializer::LONG, StaticDefault::Long(0)));
    }
}

/// A mob's effects as its swirls are computed from.
pub fn mob_effects(m: &Mob) -> impl Iterator<Item = ShownEffect> + '_ {
    (m.extra.effects.iter()).map(|e| ShownEffect {
        effect: e.id,
        amplifier: e.amplifier,
        visible: !m.extra.hidden_effects.contains(&e.id),
        ambient: m.extra.ambient_effects.contains(&e.id),
    })
}

/// Raider.IS_CELEBRATING, and a witch's Witch.DATA_USING_ITEM (17, after it):
/// `isDrinkingPotion`, set for the drink and cleared when it is done. Both also
/// list false, so tracking sends the end of a celebration or a drink.
pub fn mob_raider_meta(
    m: &Mob,
    meta: &mut Vec<(u8, i32, Value)>,
    copy_defaults: &mut Vec<(u8, i32, StaticDefault)>,
) {
    use sunrise_sim::mobs::raider;
    if raider::is_raider(m.species()) {
        if raider::state(m).is_some_and(|state| state.celebrating) {
            meta.push((16, serializer::BOOLEAN, Value::Bool(true)));
        }
        copy_defaults.push((16, serializer::BOOLEAN, StaticDefault::Bool(false)));
    }
    if m.species() == Species::Witch {
        if m.extra.flag {
            meta.push((17, serializer::BOOLEAN, Value::Bool(true)));
        }
        copy_defaults.push((17, serializer::BOOLEAN, StaticDefault::Bool(false)));
    }
}

/// What a client shakes a mob by: Entity.DATA_TICKS_FROZEN (7), whose full
/// count is `isFullyFrozen`, and Strider.DATA_SUFFOCATING (19, after
/// AgeableMob's two and DATA_BOOST_TIME).
pub fn mob_freeze_meta(
    m: &Mob,
    meta: &mut Vec<(u8, i32, Value)>,
    copy_defaults: &mut Vec<(u8, i32, StaticDefault)>,
) {
    // `setTicksFrozen` can go negative (a mob warming up), so anything non-zero goes out.
    if m.ticks_frozen != 0 {
        meta.push((7, serializer::INT, Value::Int(m.ticks_frozen)));
    }
    copy_defaults.push((7, serializer::INT, StaticDefault::Int(0)));
    // Every Entity tracks air, including changes back to its species' default.
    let max = m.max_air_supply();
    if m.air != max {
        meta.push((1, serializer::INT, Value::Int(m.air)));
    }
    copy_defaults.push((1, serializer::INT, StaticDefault::Int(max)));
    if m.kind.id == "minecraft:strider" {
        if m.extra.flag {
            meta.push((19, serializer::BOOLEAN, Value::Bool(true)));
        }
        copy_defaults.push((19, serializer::BOOLEAN, StaticDefault::Bool(false)));
    }
}

/// Enderman carried block, creepy and stared-at data, including reset defaults.
fn enderman(
    extra: &Extra,
    meta: &mut Vec<(u8, i32, Value)>,
    copy_defaults: &mut Vec<(u8, i32, StaticDefault)>,
) {
    if let Some(state) = extra.carried {
        meta.push((
            16,
            serializer::OPTIONAL_BLOCK_STATE,
            Value::Id(state.0 as i32),
        ));
    }
    if extra.flag {
        meta.push((17, serializer::BOOLEAN, Value::Bool(true)));
    }
    copy_defaults.push((17, serializer::BOOLEAN, StaticDefault::Bool(false)));
    if extra.flag2 {
        meta.push((18, serializer::BOOLEAN, Value::Bool(true)));
    }
    copy_defaults.push((18, serializer::BOOLEAN, StaticDefault::Bool(false)));
    copy_defaults.push((16, serializer::OPTIONAL_BLOCK_STATE, StaticDefault::Id(0)));
}
