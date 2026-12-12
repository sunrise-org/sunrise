use super::*;
use smallvec::SmallVec;
use sunrise_gameplay_common::game::resident_state::LevelBodies;
use sunrise_gameplay_common::lan::mob_players::{GuestViews, acts_on_player};
use sunrise_sim::mobs::{
    LiveMobs, MobRead, MobRows, MobSyncedRef, MobSyncedWork, MobTurn,
    ai::{Pause, TickProgress},
    player_selection::{PlayerSelection, TickPlayer},
    write_mob_derived,
};
use sunrise_sim::store::column::SlotColumn;
use sunrise_sim::store::entity_store::{EntityStore, ServerEdit};
use sunrise_sim::store::{
    base::{BaseFlags, EntityBase},
    key::EntityKey,
    occupant::ServerOccupant,
};

/// Drains all non-display server `EFFECT_LATCH_*` bits on `at` into their owning family effects.
pub(crate) fn drain_effect_latches(
    edit: &mut ServerEdit<'_>,
    bodies: &mut LevelBodies,
    at: ServerOccupant,
) {
    let ServerOccupant::Entity(_) = at else {
        return;
    };
    let mask = edit.take_effect_latches(at);
    if mask == 0 {
        return;
    }
    use sunrise_sim::store::synced::effects_server::{
        EFFECT_LATCH_ARMADILLO_STATE, EFFECT_LATCH_ARMOR_STAND_FLAGS, EFFECT_LATCH_ARROW_SHAKE,
        EFFECT_LATCH_CAMEL_DASH, EFFECT_LATCH_CMD_CART_CMD, EFFECT_LATCH_CMD_CART_OUTPUT,
        EFFECT_LATCH_FROG_POSE, EFFECT_LATCH_GUARDIAN_TARGET, EFFECT_LATCH_HOOK_BITING,
        EFFECT_LATCH_HOOK_ENTITY, EFFECT_LATCH_ITEM_FRAME_ITEM, EFFECT_LATCH_MOB_DIMENSIONS,
        EFFECT_LATCH_NAUTILUS_DASH, EFFECT_LATCH_SNIFFER_STATE, EFFECT_LATCH_SULFUR_FUSE,
        EFFECT_LATCH_WARDEN_POSE,
    };
    if mask & EFFECT_LATCH_ARMADILLO_STATE != 0 {
        sunrise_sim::mobs::server_effects::armadillo_reset_state_ticks(edit, &mut bodies.mobs, at);
    }
    if mask & EFFECT_LATCH_CAMEL_DASH != 0 {
        sunrise_sim::mobs::server_effects::camel_sync_dash_cooldown(edit, &mut bodies.mobs, at);
    }
    if mask & EFFECT_LATCH_NAUTILUS_DASH != 0 {
        sunrise_sim::mobs::server_effects::nautilus_sync_dash_cooldown(edit, &mut bodies.mobs, at);
    }
    if mask & EFFECT_LATCH_FROG_POSE != 0 {
        sunrise_sim::mobs::server_effects::frog_pose_animations(edit, &mut bodies.mobs, at);
    }
    if mask & EFFECT_LATCH_SNIFFER_STATE != 0 {
        sunrise_sim::mobs::server_effects::sniffer_sync_state_and_dimensions(
            edit,
            &mut bodies.mobs,
            at,
        );
    }
    if mask & EFFECT_LATCH_ARMOR_STAND_FLAGS != 0 {
        crate::game::server_side::armor_stands::armor_stand_sync_client_flags(edit, bodies, at);
    }
    if mask & EFFECT_LATCH_ITEM_FRAME_ITEM != 0 {
        crate::game::server_side::frames::item_frame_on_item_changed(edit, bodies, at);
    }
    if mask & EFFECT_LATCH_GUARDIAN_TARGET != 0 {
        sunrise_sim::mobs::server_effects::guardian_reset_attack_target(edit, &mut bodies.mobs, at);
    }
    if mask & EFFECT_LATCH_SULFUR_FUSE != 0 {
        sunrise_sim::mobs::server_effects::sulfur_cube_sync_fuse(edit, &mut bodies.mobs, at);
    }
    if mask & EFFECT_LATCH_WARDEN_POSE != 0 {
        sunrise_sim::mobs::server_effects::warden_pose_animations(edit, &mut bodies.mobs, at);
    }
    if mask & EFFECT_LATCH_HOOK_ENTITY != 0 {
        crate::game::server_side::fishing::fishing_hook_sync_hooked_entity(edit, bodies, at);
    }
    if mask & EFFECT_LATCH_HOOK_BITING != 0 {
        crate::game::server_side::fishing::fishing_hook_sync_biting(edit, bodies, at);
    }
    if mask & EFFECT_LATCH_ARROW_SHAKE != 0 {
        crate::game::server_side::deflect::arrow_sync_in_ground_shake(edit, bodies, at);
    }
    if mask & EFFECT_LATCH_CMD_CART_OUTPUT != 0 {
        crate::game::server_side::minecarts_ops_server::command_cart_sync_last_output(
            edit, bodies, at,
        );
    }
    if mask & EFFECT_LATCH_CMD_CART_CMD != 0 {
        crate::game::server_side::minecarts_ops_server::command_cart_sync_command(edit, bodies, at);
    }
    if mask & EFFECT_LATCH_MOB_DIMENSIONS != 0 {
        sunrise_sim::mobs::server_effects::refresh_dimensions(edit, &mut bodies.mobs, at);
    }
}

fn villager_data_slot(m: &Mob) -> sunrise_sim::store::synced::types::SlotVillagerData {
    // Maps VILLAGER_TYPES order (plains, desert, jungle, savanna, snow, swamp, taiga) to vanilla registry ids.
    const TYPE_IDS: [i32; 7] = [2, 0, 1, 3, 4, 5, 6];
    let kind = TYPE_IDS[(m.extra.variant as usize) % TYPE_IDS.len()];
    let profession = match &m.extra.profession {
        sunrise_sim::mobs::villager::ProfessionState::None
        | sunrise_sim::mobs::villager::ProfessionState::Unresolved(_) => 0,
        sunrise_sim::mobs::villager::ProfessionState::Vanilla(i) => i32::from(*i),
        sunrise_sim::mobs::villager::ProfessionState::Registered { slot, .. } => i32::from(*slot),
    };
    sunrise_sim::store::synced::types::SlotVillagerData {
        kind,
        profession,
        level: m.extra.villager_level.max(1),
    }
}

fn assign_effect_particles(
    view: &mut sunrise_sim::store::synced::write::ViewMut<
        '_,
        ServerOccupant,
        sunrise_sim::store::classes_generated::LivingEntityC,
    >,
    next: &[sunrise_protocol::entity_data::Particle],
) {
    use sunrise_sim::store::classes_generated::LivingEntityC;
    use sunrise_sim::store::synced::identity::IdentityAssign;
    use sunrise_sim::store::synced::types::{Identified, SlotParticle, SlotParticles};
    let cur = &view
        .get_identified(LivingEntityC::DATA_EFFECT_PARTICLES)
        .value()
        .0;
    if cur.len() == next.len() && cur.iter().zip(next).all(|(a, b)| a.value().0 == *b) {
        return;
    }
    let assign = if next.is_empty() {
        IdentityAssign::CanonicalDefault
    } else {
        IdentityAssign::Distinct(SlotParticles(
            next.iter()
                .map(|p| Identified::fresh(SlotParticle(p.clone())))
                .collect(),
        ))
    };
    let _ = view.assign(LivingEntityC::DATA_EFFECT_PARTICLES, assign);
}

fn sync_living_effect_particles(
    view: &mut sunrise_sim::store::synced::write::ViewMut<
        '_,
        ServerOccupant,
        sunrise_sim::store::classes_generated::LivingEntityC,
    >,
    m: &Mob,
) {
    use sunrise_protocol::entity_data::{Particle, ParticleData, Value};
    use sunrise_sim::store::classes_generated::LivingEntityC;
    use sunrise_sim::store::synced::identity::IdentityAssign;
    use sunrise_sim::store::synced::types::ENTITY_EFFECT_PARTICLE_ID;
    if let Some(modified) = &m.extra.modified_effect_particles {
        let mut next: SmallVec<[Particle; 4]> = SmallVec::new();
        let mut ambient = false;
        for (index, _, value) in &modified.meta {
            match (*index, value) {
                (10, Value::Particles(list)) => {
                    next.extend(list.iter().map(std::borrow::Cow::into_owned));
                }
                (11, Value::Bool(flag)) => ambient = *flag,
                _ => {}
            }
        }
        let _ = view.set(LivingEntityC::DATA_EFFECT_AMBIENCE_ID, ambient);
        assign_effect_particles(view, &next);
        return;
    }
    if m.extra.effects.is_empty() {
        let _ = view.set(LivingEntityC::DATA_EFFECT_AMBIENCE_ID, false);
        if !view
            .get_identified(LivingEntityC::DATA_EFFECT_PARTICLES)
            .value()
            .is_empty()
        {
            let _ = view.assign(
                LivingEntityC::DATA_EFFECT_PARTICLES,
                IdentityAssign::CanonicalDefault,
            );
        }
        return;
    }
    let mut next: SmallVec<[Particle; 4]> = SmallVec::new();
    let mut all_ambient = true;
    for effect in &m.extra.effects {
        if m.extra.hidden_effects.contains(&effect.id) {
            continue;
        }
        let ambient = m.extra.ambient_effects.contains(&effect.id);
        let name = effect.id.trim_start_matches("minecraft:");
        let particle = match name {
            "trial_omen" => Particle {
                id: 124,
                data: None,
            },
            "raid_omen" => Particle {
                id: 123,
                data: None,
            },
            "wind_charged" => Particle { id: 32, data: None },
            "weaving" => Particle { id: 63, data: None },
            "oozing" => Particle { id: 62, data: None },
            "infested" => Particle { id: 40, data: None },
            _ => {
                let Some(def) = sunrise_game_data::potions::effect(name) else {
                    continue;
                };
                let alpha = if ambient { 38 } else { 255 };
                let argb = (alpha << 24) | def.shown_color() as i32;
                Particle {
                    id: ENTITY_EFFECT_PARTICLE_ID,
                    data: Some(ParticleData::Color(argb)),
                }
            }
        };
        next.push(particle);
        all_ambient &= ambient;
    }
    let _ = view.set(
        LivingEntityC::DATA_EFFECT_AMBIENCE_ID,
        !next.is_empty() && all_ambient,
    );
    assign_effect_particles(view, &next);
}

fn sync_horse_flags(
    synced: &mut sunrise_sim::store::synced::write::SyncedMut<'_, ServerOccupant>,
    species: Species,
    m: &Mob,
) {
    use sunrise_sim::store::classes_generated::AbstractHorseC;
    let e = &m.extra;
    if let Some(mut v) = synced.view::<AbstractHorseC>() {
        let grazes = sunrise_sim::mobs::equine::grazes(species);
        let flags = (if e.tame { 2u8 } else { 0 }
            | if grazes && e.flag { 16 } else { 0 }
            | if grazes && e.counter > 0 { 32 } else { 0 }) as i8;
        let _ = v.set(AbstractHorseC::DATA_ID_FLAGS, flags);
    }
}

fn sync_tamable(
    synced: &mut sunrise_sim::store::synced::write::SyncedMut<'_, ServerOccupant>,
    m: &Mob,
) {
    use sunrise_sim::store::base::uuid_to_u128;
    use sunrise_sim::store::classes_generated::TamableAnimalC;
    let e = &m.extra;
    if let Some(mut v) = synced.view::<TamableAnimalC>() {
        let flags = (u8::from(e.sitting_pose) | if e.tame { 4 } else { 0 }) as i8;
        let _ = v.set(TamableAnimalC::DATA_FLAGS_ID, flags);
        let _ = v.set(TamableAnimalC::DATA_OWNERUUID_ID, e.owner.map(uuid_to_u128));
    }
}

/// Publishes `m`'s S-mux and derived species slots and its effect particles; S-pure slots are `MobSyncedWork::write_back`'s.
fn sync_mob_species_mux(
    synced: &mut sunrise_sim::store::synced::write::SyncedMut<'_, ServerOccupant>,
    m: &Mob,
) {
    use sunrise_sim::store::classes_generated::{
        AbstractCubeMobC, AbstractNautilusC, AbstractPiglinC, AbstractVillagerC, AllayC,
        ArmadilloC, AxolotlC, BatC, BeeC, BlazeC, CamelC, CatC, CopperGolemC, CreakingC, CreeperC,
        DolphinC, EndermanC, FoxC, GhastC, GlowSquidC, GuardianC, HappyGhastC, HoglinC, HorseC,
        LivingEntityC, LlamaC, MushroomCowC, PandaC, ParrotC, PhantomC, PigC, PiglinC, PillagerC,
        PolarBearC, PufferfishC, RabbitC, RaiderC, SalmonC, SheepC, ShulkerC, SkeletonC, SnifferC,
        SpellcasterIllagerC, SpiderC, StriderC, SulfurCubeC, TropicalFishC, TurtleC, VexC,
        VillagerC, WitchC, WitherBossC, WolfC, ZoglinC, ZombieC, ZombieVillagerC,
    };
    use sunrise_sim::store::synced::types::{
        SlotArmadilloState, SlotCopperGolemState, SlotDirection, SlotSnifferState, SlotWeatherState,
    };
    if let Some(mut v) = synced.view::<LivingEntityC>() {
        sync_living_effect_particles(&mut v, m);
    }
    let species = m.species();
    let e = &m.extra;
    match species {
        Species::Pufferfish => {
            if let Some(mut v) = synced.view::<PufferfishC>() {
                let _ = v.set(PufferfishC::PUFF_STATE, e.size.clamp(0, 2));
            }
        }
        Species::Salmon => {
            if let Some(mut v) = synced.view::<SalmonC>() {
                let _ = v.set(SalmonC::DATA_TYPE, i32::from(e.variant.min(2)));
            }
        }
        Species::TropicalFish => {
            if let Some(mut v) = synced.view::<TropicalFishC>() {
                let pattern = e.variant.min(11);
                let packed = i32::from(pattern >= 6)
                    | (i32::from(pattern % 6) << 8)
                    | (i32::from(e.variant2 & 15) << 16)
                    | (i32::from(e.variant3 & 15) << 24);
                let _ = v.set(TropicalFishC::DATA_ID_TYPE_VARIANT, packed);
            }
        }
        Species::PiglinBrute => {
            if let Some(mut v) = synced.view::<AbstractPiglinC>() {
                let _ = v.set(AbstractPiglinC::DATA_IMMUNE_TO_ZOMBIFICATION, e.flag2);
            }
        }
        Species::Piglin => {
            if let Some(mut v) = synced.view::<AbstractPiglinC>() {
                let _ = v.set(AbstractPiglinC::DATA_IMMUNE_TO_ZOMBIFICATION, e.flag2);
            }
            if let Some(mut v) = synced.view::<PiglinC>() {
                let _ = v.set(PiglinC::DATA_BABY_ID, m.is_baby());
                let _ = v.set(PiglinC::DATA_IS_CHARGING_CROSSBOW, e.flag);
                let _ = v.set(PiglinC::DATA_IS_DANCING, e.scratch[0] > 0);
            }
        }
        Species::Slime | Species::MagmaCube => {
            if let Some(mut v) = synced.view::<AbstractCubeMobC>() {
                let _ = v.set(AbstractCubeMobC::ID_SIZE, e.size.clamp(1, 127));
            }
        }
        Species::SulfurCube => {
            if let Some(mut v) = synced.view::<AbstractCubeMobC>() {
                let _ = v.set(AbstractCubeMobC::ID_SIZE, e.size.clamp(1, 127));
            }
            if let Some(mut v) = synced.view::<SulfurCubeC>() {
                let _ = v.set(
                    SulfurCubeC::MAX_FUSE,
                    sunrise_sim::mobs::sulfur_cube::max_fuse(m),
                );
                let _ = v.set(SulfurCubeC::FROM_BUCKET, e.scratch[3] != 0);
            }
        }
        Species::SkeletonHorse | Species::ZombieHorse | Species::Donkey | Species::Mule => {
            sync_horse_flags(synced, species, m)
        }
        Species::Llama | Species::TraderLlama => {
            sync_horse_flags(synced, species, m);
            if let Some(mut v) = synced.view::<LlamaC>() {
                let _ = v.set(LlamaC::DATA_STRENGTH_ID, i32::from(e.variant2.max(1)));
                let _ = v.set(LlamaC::DATA_VARIANT_ID, i32::from(e.variant));
            }
        }
        Species::Camel | Species::CamelHusk => {
            sync_horse_flags(synced, species, m);
            if let Some(mut v) = synced.view::<CamelC>() {
                let _ = v.set(CamelC::DASH, e.flag2);
                let tick = if e.pose_epoch.is_some() {
                    sunrise_sim::mobs::camel::synced_pose_tick(m, 0)
                } else {
                    e.pose_change_tick
                };
                let _ = v.set(CamelC::LAST_POSE_CHANGE_TICK, tick);
            }
        }
        Species::Horse => {
            sync_horse_flags(synced, species, m);
            if let Some(mut v) = synced.view::<HorseC>() {
                let packed = i32::from(e.variant) | (i32::from(e.variant2) << 8);
                let _ = v.set(HorseC::DATA_ID_TYPE_VARIANT, packed);
            }
        }
        Species::WanderingTrader => {
            if let Some(mut v) = synced.view::<AbstractVillagerC>() {
                let _ = v.set(AbstractVillagerC::DATA_UNHAPPY_COUNTER, e.ints[0].max(0));
            }
        }
        Species::Villager => {
            if let Some(mut v) = synced.view::<AbstractVillagerC>() {
                let _ = v.set(AbstractVillagerC::DATA_UNHAPPY_COUNTER, e.ints[0].max(0));
            }
            if let Some(mut v) = synced.view::<VillagerC>() {
                let _ = v.set(VillagerC::DATA_VILLAGER_DATA, villager_data_slot(m));
            }
        }
        Species::Armadillo => {
            if let Some(mut v) = synced.view::<ArmadilloC>() {
                let _ = v.set(
                    ArmadilloC::ARMADILLO_STATE,
                    SlotArmadilloState(i32::from(sunrise_sim::mobs::armadillo::state(m))),
                );
            }
        }
        Species::Axolotl => {
            if let Some(mut v) = synced.view::<AxolotlC>() {
                let _ = v.set(AxolotlC::DATA_VARIANT, i32::from(e.variant.min(4)));
                let _ = v.set(
                    AxolotlC::DATA_PLAYING_DEAD,
                    sunrise_sim::mobs::axolotl::is_playing_dead(m),
                );
            }
        }
        Species::Bee => {
            if let Some(mut v) = synced.view::<BeeC>() {
                let bee = sunrise_sim::mobs::bee::get(m);
                let _ = v.set(BeeC::DATA_FLAGS_ID, bee.map_or(0, |b| b.flags as i8));
                let _ = v.set(BeeC::DATA_ANGER_END_TIME, bee.map_or(-1, |b| b.anger_end));
            }
        }
        Species::Dolphin => {
            if let Some(mut v) = synced.view::<DolphinC>() {
                let _ = v.set(DolphinC::GOT_FISH, e.flag);
                let _ = v.set(DolphinC::MOISTNESS_LEVEL, e.counter);
            }
        }
        Species::Fox => {
            if let Some(mut v) = synced.view::<FoxC>() {
                let _ = v.set(FoxC::DATA_TYPE_ID, i32::from(e.variant));
                let _ = v.set(FoxC::DATA_FLAGS_ID, (e.ints[0] & 0xFF) as u8 as i8);
            }
        }
        Species::GlowSquid => {
            if let Some(mut v) = synced.view::<GlowSquidC>() {
                let _ = v.set(
                    GlowSquidC::DATA_DARK_TICKS_REMAINING,
                    sunrise_sim::mobs::aquatic::dark_ticks(m),
                );
            }
        }
        Species::HappyGhast => {
            if let Some(mut v) = synced.view::<HappyGhastC>() {
                let _ = v.set(
                    HappyGhastC::IS_LEASH_HOLDER,
                    sunrise_sim::mobs::happy_ghast::is_leash_holder(m),
                );
                let _ = v.set(
                    HappyGhastC::STAYS_STILL,
                    sunrise_sim::mobs::happy_ghast::on_still_timeout(m),
                );
            }
        }
        Species::Hoglin => {
            if let Some(mut v) = synced.view::<HoglinC>() {
                let _ = v.set(HoglinC::DATA_IMMUNE_TO_ZOMBIFICATION, e.flag2);
            }
        }
        Species::Mooshroom => {
            if let Some(mut v) = synced.view::<MushroomCowC>() {
                let _ = v.set(MushroomCowC::DATA_TYPE, i32::from(e.variant == 1));
            }
        }
        Species::Panda => {
            if let Some(mut v) = synced.view::<PandaC>() {
                let (flags, counters) = sunrise_sim::mobs::panda::get(m)
                    .map_or((0, [0; 3]), |s| (s.flags, [s.unhappy, s.sneeze, s.eat]));
                let _ = v.set(PandaC::UNHAPPY_COUNTER, counters[0]);
                let _ = v.set(PandaC::SNEEZE_COUNTER, counters[1]);
                let _ = v.set(PandaC::EAT_COUNTER, counters[2]);
                let _ = v.set(PandaC::MAIN_GENE_ID, e.variant as i8);
                let _ = v.set(PandaC::HIDDEN_GENE_ID, e.variant2 as i8);
                let _ = v.set(PandaC::DATA_ID_FLAGS, flags as i8);
            }
        }
        Species::Pig => {
            if let Some(mut v) = synced.view::<PigC>() {
                let _ = v.set(PigC::DATA_BOOST_TIME, e.counter2.max(0));
            }
        }
        Species::PolarBear => {
            if let Some(mut v) = synced.view::<PolarBearC>() {
                let _ = v.set(PolarBearC::DATA_STANDING_ID, e.flag);
            }
        }
        Species::Rabbit => {
            if let Some(mut v) = synced.view::<RabbitC>() {
                let _ = v.set(RabbitC::DATA_TYPE_ID, i32::from(e.variant));
            }
        }
        Species::Sheep => {
            if let Some(mut v) = synced.view::<SheepC>() {
                let sheared = v.get(SheepC::DATA_WOOL_ID) as u8 & 16;
                let _ = v.set(SheepC::DATA_WOOL_ID, (sheared | (e.color & 15)) as i8);
            }
        }
        Species::Sniffer => {
            if let Some(mut v) = synced.view::<SnifferC>() {
                let _ = v.set(
                    SnifferC::DATA_STATE,
                    SlotSnifferState(i32::from(sunrise_sim::mobs::sniffer::state(m))),
                );
                let _ = v.set(SnifferC::DATA_DROP_SEED_AT_TICK, e.ints[3]);
            }
        }
        Species::Strider => {
            if let Some(mut v) = synced.view::<StriderC>() {
                let _ = v.set(StriderC::DATA_BOOST_TIME, e.counter2.max(0));
                let _ = v.set(StriderC::DATA_SUFFOCATING, e.flag);
            }
        }
        Species::Turtle => {
            if let Some(mut v) = synced.view::<TurtleC>() {
                let _ = v.set(TurtleC::HAS_EGG, e.flag);
                let _ = v.set(TurtleC::LAYING_EGG, e.flag2);
            }
        }
        Species::Nautilus | Species::ZombieNautilus => {
            sync_tamable(synced, m);
            if let Some(mut v) = synced.view::<AbstractNautilusC>() {
                let _ = v.set(AbstractNautilusC::DASH, e.flag2);
            }
        }
        Species::Cat => {
            sync_tamable(synced, m);
            if let Some(mut v) = synced.view::<CatC>() {
                let _ = v.set(CatC::IS_LYING, e.flag);
                let _ = v.set(CatC::DATA_COLLAR_COLOR, i32::from(e.color & 15));
            }
        }
        Species::Parrot => {
            sync_tamable(synced, m);
            if let Some(mut v) = synced.view::<ParrotC>() {
                let _ = v.set(ParrotC::DATA_VARIANT_ID, i32::from(e.variant));
            }
        }
        Species::Wolf => {
            sync_tamable(synced, m);
            if let Some(mut v) = synced.view::<WolfC>() {
                let _ = v.set(WolfC::DATA_INTERESTED_ID, e.flag);
                let _ = v.set(WolfC::DATA_COLLAR_COLOR, i32::from(e.color & 15));
                let _ = v.set(WolfC::DATA_ANGER_END_TIME, e.anger_end);
            }
        }
        Species::Ravager | Species::Vindicator => {
            if let Some(mut v) = synced.view::<RaiderC>() {
                let _ = v.set(
                    RaiderC::IS_CELEBRATING,
                    sunrise_sim::mobs::raider::state(m).is_some_and(|s| s.celebrating),
                );
            }
        }
        Species::Pillager => {
            if let Some(mut v) = synced.view::<RaiderC>() {
                let _ = v.set(
                    RaiderC::IS_CELEBRATING,
                    sunrise_sim::mobs::raider::state(m).is_some_and(|s| s.celebrating),
                );
            }
            if let Some(mut v) = synced.view::<PillagerC>() {
                let _ = v.set(PillagerC::IS_CHARGING_CROSSBOW, e.flag);
            }
        }
        Species::Evoker | Species::Illusioner => {
            if let Some(mut v) = synced.view::<RaiderC>() {
                let _ = v.set(
                    RaiderC::IS_CELEBRATING,
                    sunrise_sim::mobs::raider::state(m).is_some_and(|s| s.celebrating),
                );
            }
            if let Some(mut v) = synced.view::<SpellcasterIllagerC>() {
                let _ = v.set(SpellcasterIllagerC::DATA_SPELL_CASTING_ID, e.variant2 as i8);
            }
        }
        Species::Witch => {
            if let Some(mut v) = synced.view::<RaiderC>() {
                let _ = v.set(
                    RaiderC::IS_CELEBRATING,
                    sunrise_sim::mobs::raider::state(m).is_some_and(|s| s.celebrating),
                );
            }
            if let Some(mut v) = synced.view::<WitchC>() {
                let _ = v.set(WitchC::DATA_USING_ITEM, e.flag);
            }
        }
        Species::Zombie | Species::Drowned | Species::Husk | Species::ZombifiedPiglin => {
            if let Some(mut v) = synced.view::<ZombieC>() {
                let _ = v.set(ZombieC::DATA_BABY_ID, m.is_baby());
                let converting =
                    (species == Species::Zombie || species == Species::Husk) && e.counter2 > 0;
                let _ = v.set(ZombieC::DATA_DROWNED_CONVERSION_ID, converting);
            }
        }
        Species::ZombieVillager => {
            if let Some(mut v) = synced.view::<ZombieC>() {
                let _ = v.set(ZombieC::DATA_BABY_ID, m.is_baby());
            }
            if let Some(mut v) = synced.view::<ZombieVillagerC>() {
                let _ = v.set(
                    ZombieVillagerC::DATA_CONVERTING_ID,
                    sunrise_sim::mobs::zombie_villager::is_converting(m),
                );
                let _ = v.set(ZombieVillagerC::DATA_VILLAGER_DATA, villager_data_slot(m));
            }
        }
        Species::Allay => {
            if let Some(mut v) = synced.view::<AllayC>() {
                let _ = v.set(AllayC::DATA_DANCING, e.flag);
                let _ = v.set(AllayC::DATA_CAN_DUPLICATE, e.egg_time <= 0);
            }
        }
        Species::Bat => {
            if let Some(mut v) = synced.view::<BatC>() {
                let kept = v.get(BatC::DATA_ID_FLAGS) as u8 & !1;
                let _ = v.set(BatC::DATA_ID_FLAGS, (kept | u8::from(e.flag)) as i8);
            }
        }
        Species::Blaze => {
            if let Some(mut v) = synced.view::<BlazeC>() {
                let _ = v.set(BlazeC::DATA_FLAGS_ID, i8::from(e.flag));
            }
        }
        Species::CopperGolem => {
            if let Some(mut v) = synced.view::<CopperGolemC>() {
                let weather = SlotWeatherState(i32::from(e.variant.min(3)));
                if v.get_forced(CopperGolemC::DATA_WEATHER_STATE) != weather {
                    v.set_forced(CopperGolemC::DATA_WEATHER_STATE, weather);
                }
                let _ = v.set(
                    CopperGolemC::COPPER_GOLEM_STATE,
                    SlotCopperGolemState(i32::from(e.variant3.min(4))),
                );
            }
        }
        Species::Creaking => {
            if let Some(mut v) = synced.view::<CreakingC>() {
                let _ = v.set(CreakingC::CAN_MOVE, !e.flag2);
                let _ = v.set(CreakingC::IS_ACTIVE, e.flag);
                let _ = v.set(
                    CreakingC::IS_TEARING_DOWN,
                    sunrise_sim::mobs::creaking::tearing_down(m),
                );
                let _ = v.set(CreakingC::HOME_POS, e.home);
            }
        }
        Species::Creeper => {
            if let Some(mut v) = synced.view::<CreeperC>() {
                let _ = v.set(CreeperC::DATA_SWELL_DIR, e.counter);
                let _ = v.set(CreeperC::DATA_IS_POWERED, e.charged);
                let _ = v.set(CreeperC::DATA_IS_IGNITED, e.flag);
            }
        }
        Species::Enderman => {
            if let Some(mut v) = synced.view::<EndermanC>() {
                let _ = v.set(EndermanC::DATA_CREEPY, e.flag);
                let _ = v.set(EndermanC::DATA_STARED_AT, e.flag2);
            }
        }
        Species::Ghast => {
            if let Some(mut v) = synced.view::<GhastC>() {
                let _ = v.set(GhastC::DATA_IS_CHARGING, e.flag);
            }
        }
        Species::Guardian | Species::ElderGuardian => {
            if let Some(mut v) = synced.view::<GuardianC>() {
                let _ = v.set(GuardianC::DATA_ID_MOVING, e.flag2);
                let target = if e.flag {
                    match m.ai.target {
                        Some(Who::Mob(id)) => id as i32,
                        _ => 0,
                    }
                } else {
                    0
                };
                let _ = v.set(GuardianC::DATA_ID_ATTACK_TARGET, target);
            }
        }
        Species::Phantom => {
            if let Some(mut v) = synced.view::<PhantomC>() {
                let _ = v.set(PhantomC::ID_SIZE, e.size.max(0));
            }
        }
        Species::Shulker => {
            if let Some(mut v) = synced.view::<ShulkerC>() {
                let _ = v.set(
                    ShulkerC::DATA_ATTACH_FACE_ID,
                    SlotDirection(i32::from(e.variant3.min(5))),
                );
                let _ = v.set(ShulkerC::DATA_PEEK_ID, e.counter as i8);
                let _ = v.set(ShulkerC::DATA_COLOR_ID, e.color as i8);
            }
        }
        Species::Skeleton => {
            if let Some(mut v) = synced.view::<SkeletonC>() {
                let _ = v.set(SkeletonC::DATA_STRAY_CONVERSION_ID, e.counter2 > 0);
            }
        }
        Species::Spider | Species::CaveSpider => {
            if let Some(mut v) = synced.view::<SpiderC>() {
                let _ = v.set(SpiderC::DATA_FLAGS_ID, i8::from(m.climbing));
            }
        }
        Species::Vex => {
            if let Some(mut v) = synced.view::<VexC>() {
                let _ = v.set(VexC::DATA_FLAGS_ID, i8::from(e.flag));
            }
        }
        Species::Wither => {
            if let Some(mut v) = synced.view::<WitherBossC>() {
                let target_a = match m.ai.target {
                    Some(Who::Mob(id)) => id as i32,
                    _ => 0,
                };
                let _ = v.set(WitherBossC::DATA_TARGET_A, target_a);
                let _ = v.set(WitherBossC::DATA_TARGET_B, e.ints[0].max(0));
                let _ = v.set(WitherBossC::DATA_TARGET_C, e.ints[1].max(0));
                let _ = v.set(WitherBossC::DATA_ID_INV, e.counter.max(0));
            }
        }
        Species::Zoglin => {
            if let Some(mut v) = synced.view::<ZoglinC>() {
                let _ = v.set(ZoglinC::DATA_BABY_ID, m.is_baby());
            }
        }
        _ => {}
    }
}

/// Writes `work`'s changed slots (when a turn held them), `m`'s derived base slots and its species mux.
fn sync_mob_turn(edit: &mut ServerEdit<'_>, key: EntityKey, m: &Mob, work: Option<&MobSyncedWork>) {
    if let Some((mut actor, _)) = edit.turn_view(key) {
        actor.set_fire_ticks(m.fire_ticks);
        actor.set_fall_distance(m.fall_distance);
        actor.set_on_ground(m.ground.on_ground);
        actor.set_rotation(m.yaw, m.head_pitch);
        *actor.tick_count_mut() = m.age;
        let flags = actor.flags_mut();
        flags.set(BaseFlags::IN_WATER, m.fluids.in_water);
        flags.set(BaseFlags::IN_LAVA, m.fluids.in_lava);
        flags.set(BaseFlags::NO_PHYSICS, m.no_physics);
    }
    if let Some(pos) = edit.base(key).map(|base| base.position()) {
        let bounds = m.bounds_at(pos);
        if edit.store().bounds(key) != Some(bounds) {
            let (width, height, eye) = m.dims();
            edit.set_bounds(
                ServerOccupant::Entity(key),
                width as f32,
                height as f32,
                eye as f32,
                bounds,
            );
        }
    }
    let Some(mut synced) = edit.synced(ServerOccupant::Entity(key)) else {
        return;
    };
    match work {
        Some(work) => work.write_back(m, &mut synced),
        None => write_mob_derived(m, &mut synced),
    }
    sync_mob_species_mux(&mut synced, m);
}

/// Mob `key`'s stored synced slots, for readers outside any turn.
pub(in crate::game) fn mob_synced_ref(
    store: &EntityStore<ServerOccupant>,
    key: EntityKey,
) -> Option<MobSyncedRef<'_>> {
    let base = store.base(key)?;
    MobSyncedRef::stored(base, store.cold(key)?, store.body(key)?)
}

/// Lends mob `key`'s stored synced slots for an out-of-turn operation that also borrows `self` (pair with `write_back_mob`).
pub(in crate::game) fn lend_mob_synced(
    store: &EntityStore<ServerOccupant>,
    key: EntityKey,
) -> Option<MobSyncedWork> {
    let base = store.base(key)?;
    MobSyncedWork::lend(base, store.cold(key)?, store.body(key)?)
}

/// Mob `key`'s row beside its stored base and synced slots, for readers outside any turn.
pub(in crate::game) fn mob_read<'l>(
    mobs: &'l SlotColumn<Mob>,
    store: &'l EntityStore<ServerOccupant>,
    key: EntityKey,
) -> Option<MobRead<'l>> {
    Some(MobRead {
        mob: mobs.get(key)?,
        base: store.base(key)?,
        synced: mob_synced_ref(store, key)?,
    })
}

/// Route each player event to the player selected when it was emitted.
/// Untagged events retain the previous per-tick guest binding.
pub(in crate::game) fn route_player_events(
    events: &mut Vec<MobEvent>,
    from: usize,
    seen_guest: Option<u32>,
    guest_ids: &[(u32, u32)],
    guest_events: &mut Vec<(u32, u32, MobEvent)>,
    mob: u32,
) {
    let mut k = from;
    while k < events.len() {
        let (conn, tagged) = match &events[k] {
            MobEvent::ForPlayer { conn, .. } => (*conn, true),
            _ => (seen_guest, false),
        };
        if tagged {
            let MobEvent::ForPlayer { event, .. } = events.remove(k) else {
                unreachable!();
            };
            events.insert(k, *event);
        }
        // A hoglin broadcast carries the source's player, not the receiving
        // hoglin's independently selected player.
        if let MobEvent::HoglinAttackTarget {
            target: Who::Player,
            player,
            ..
        } = &mut events[k]
        {
            *player = conn;
        }
        // ShulkerBullet stores a target for later projectile ticks. Preserve
        // the selected guest's entity ID instead of the host-player sentinel.
        if let Some(conn) = conn
            && let MobEvent::Projectile { projectile: p, .. } = &mut events[k]
            && let ProjectileKind::ShulkerBullet { target, .. } = &mut p.kind
            && *target == Some(Who::Player)
        {
            *target = guest_ids
                .iter()
                .find(|g| g.0 == conn)
                .map(|g| Who::Mob(g.1));
        }
        if let Some(conn) = conn
            && acts_on_player(&events[k])
        {
            guest_events.push((conn, mob, events.remove(k)));
        } else {
            k += 1;
        }
    }
}

/// Where one of a stab's events is settled: by the game, or as the guest it acts on.
#[derive(Debug)]
enum StabDelivery {
    Host(MobEvent),
    Guest(u32, u32, MobEvent),
}

/// `KineticWeapon.damageEntities` finishes each contact's `LivingEntity.stabAttack` in turn and
/// broadcasts event 2 after them all: route each of the stab's events as
/// [`route_player_events`] does at the end of a tick, keeping their order across the host and
/// the guests.
fn route_stab_events(
    stabs: Vec<MobEvent>,
    seen_guest: Option<u32>,
    guest_ids: &[(u32, u32)],
    mob: u32,
) -> Vec<StabDelivery> {
    let mut deliveries = Vec::with_capacity(stabs.len());
    for event in stabs {
        let mut one = vec![event];
        let mut routed = Vec::new();
        route_player_events(&mut one, 0, seen_guest, guest_ids, &mut routed, mob);
        deliveries.extend(one.into_iter().map(StabDelivery::Host));
        deliveries.extend(
            routed
                .into_iter()
                .map(|(conn, mob, event)| StabDelivery::Guest(conn, mob, event)),
        );
    }
    deliveries
}

/// The pauses whose callbacks can change the players a tick saw (a hurt, an equipment event, a
/// stab that kills a guest): the tick's saved player selection is refreshed before it resumes.
fn refreshes_selection(pause: Option<&Pause>) -> bool {
    matches!(
        pause,
        Some(
            Pause::AfterDamage(_)
                | Pause::Equipment { .. }
                | Pause::RegisterBehaviors { .. }
                | Pause::Stab { .. }
        )
    )
}

/// The live count a removal leaves in `seen_live_count`: it matches no resident count, so the next turn rebuilds the view.
const SEEN_VIEW_STALE: usize = usize::MAX;

#[cfg(test)]
fn guest_slot_index<T>(guests: &[(u32, T)]) -> sunrise_level::fast_hash::FxHashMap<u32, usize> {
    guests
        .iter()
        .enumerate()
        .map(|(slot, (conn, _))| (*conn, slot))
        .collect()
}

#[cfg(test)]
fn refresh_guest_slot_index<T>(
    slots: &mut sunrise_level::fast_hash::FxHashMap<u32, usize>, // LOOKUP
    previous: &[(u32, T)],
    current: &[(u32, T)],
) {
    if !previous.iter().map(|g| g.0).eq(current.iter().map(|g| g.0)) {
        *slots = guest_slot_index(current);
    }
}

/// The live view of `player`, a saved selection's entry, by identity after a callback: the one
/// lent to the resumed tick for the guest it sees (`seen`), another guest's, or the host's
/// (`host`). A guest the callback killed or took out of play has none, and the selection drops it.
fn live_selection_view(
    player: &TickPlayer,
    seen: (Option<u32>, Option<&PlayerView>, Option<([i32; 4], u32)>),
    guests: &[(u32, PlayerView)],
    guest_slots: &sunrise_level::fast_hash::FxHashMap<u32, usize>, // LOOKUP
    guest_identity: impl Fn(u32) -> Option<([i32; 4], u32)>,
    host: (Option<&PlayerView>, Option<([i32; 4], u32)>),
) -> Option<PlayerView> {
    let (seen_guest, active_player, active_identity) = seen;
    let (view, identity) = if player.connection == seen_guest {
        (active_player, active_identity)
    } else if let Some(conn) = player.connection {
        (
            guest_slots.get(&conn).map(|&slot| &guests[slot].1),
            guest_identity(conn),
        )
    } else {
        host
    };
    view.filter(|_| identity.is_some_and(|(_, id)| id == player.entity_id))
        .cloned()
}

/// A held row's working base and synced slots, and whether its turn may have written them.
struct Held {
    key: EntityKey,
    base: EntityBase,
    synced: MobSyncedWork,
    written: bool,
}

type Working = SmallVec<[Held; 4]>;

fn two_mut<T>(items: &mut [T], i: usize, j: usize) -> (&mut T, &mut T) {
    if i < j {
        let (low, high) = items.split_at_mut(j);
        (&mut low[i], &mut high[0])
    } else {
        let (low, high) = items.split_at_mut(i);
        (&mut high[0], &mut low[j])
    }
}

/// The mob rows seen read-only, each beside the working or stored base and synced slots of its key.
struct RowsView<'v> {
    mobs: &'v SlotColumn<Mob>,
    store: Option<&'v EntityStore<ServerOccupant>>,
    working: &'v [Held],
}

impl<'v> RowsView<'v> {
    fn parts(&self, key: EntityKey) -> Option<(&'v EntityBase, MobSyncedRef<'v>)> {
        let working: &'v [Held] = self.working;
        match working.iter().find(|held| held.key == key) {
            Some(held) => Some((&held.base, held.synced.read())),
            None => {
                let store = self.store?;
                Some((store.base(key)?, mob_synced_ref(store, key)?))
            }
        }
    }

    fn read(&self, key: EntityKey) -> Option<MobRead<'v>> {
        let (base, synced) = self.parts(key)?;
        Some(MobRead {
            mob: self.mobs.get(key)?,
            base,
            synced,
        })
    }

    fn key_of(&self, id: u32) -> Option<EntityKey> {
        match self.store {
            Some(store) => {
                let key = store.by_id(mod_api::EntityId::new(id)?)?.entity_key()?;
                self.mobs.contains(key).then_some(key)
            }
            None => self
                .working
                .iter()
                .find(|held| held.base.id.get() == id && self.mobs.contains(held.key))
                .map(|held| held.key),
        }
    }
}

impl LiveMobs for RowsView<'_> {
    fn find(&self, id: u32) -> Option<MobRead<'_>> {
        self.read(self.key_of(id)?)
    }

    fn for_each(&self, visitor: &mut dyn FnMut(MobRead<'_>)) {
        if self.store.is_some() {
            for (key, _) in self.mobs.iter() {
                if let Some(row) = self.read(key) {
                    visitor(row);
                }
            }
        } else {
            for held in self.working {
                if let Some(mob) = self.mobs.get(held.key) {
                    visitor(MobRead {
                        mob,
                        base: &held.base,
                        synced: held.synced.read(),
                    });
                }
            }
        }
    }
}

/// The level's mob rows lent out of their column, with working copies of the bases and synced slots a turn touches.
pub(in crate::game) struct LentMobs<'s> {
    mobs: SlotColumn<Mob>,
    store: Option<&'s EntityStore<ServerOccupant>>,
    working: Working,
}

/// Lends `key`'s stored base and synced slots for a turn.
fn lend_held(store: &EntityStore<ServerOccupant>, key: EntityKey) -> Option<Held> {
    let base = *store.base(key)?;
    let synced = MobSyncedWork::lend(&base, store.cold(key)?, store.body(key)?)?;
    Some(Held {
        key,
        base,
        synced,
        written: false,
    })
}

impl<'s> LentMobs<'s> {
    fn over(mobs: SlotColumn<Mob>, store: &'s EntityStore<ServerOccupant>) -> Self {
        Self {
            mobs,
            store: Some(store),
            working: Working::new(),
        }
    }

    fn view(&self) -> RowsView<'_> {
        RowsView {
            mobs: &self.mobs,
            store: self.store,
            working: self.working.as_slice(),
        }
    }

    fn hold(&mut self, key: EntityKey) -> Option<usize> {
        if let Some(held) = self.working.iter().position(|held| held.key == key) {
            return Some(held);
        }
        if !self.mobs.contains(key) {
            return None;
        }
        self.working.push(lend_held(self.store?, key)?);
        Some(self.working.len() - 1)
    }

    fn hold_mut(&mut self, key: EntityKey) -> Option<usize> {
        let held = self.hold(key)?;
        self.working[held].written = true;
        Some(held)
    }

    fn take_working(&mut self, key: EntityKey) -> Held {
        let held = self
            .working
            .iter()
            .position(|held| held.key == key)
            .expect("row is held");
        self.working.swap_remove(held)
    }

    fn into_parts(self) -> (SlotColumn<Mob>, Working) {
        (self.mobs, self.working)
    }
}

impl LentMobs<'static> {
    fn owned(mobs: SlotColumn<Mob>, store: &EntityStore<ServerOccupant>) -> Self {
        let working = mobs
            .iter()
            .filter_map(|(key, _)| lend_held(store, key))
            .collect();
        Self {
            mobs,
            store: None,
            working,
        }
    }
}

impl MobRows for LentMobs<'_> {
    fn key_of(&self, id: u32) -> Option<EntityKey> {
        self.view().key_of(id)
    }

    fn row(&self, key: EntityKey) -> Option<MobRead<'_>> {
        self.view().read(key)
    }

    fn row_mut(&mut self, key: EntityKey) -> Option<MobTurn<'_>> {
        let held = self.hold_mut(key)?;
        let mob = self.mobs.get_mut(key)?;
        let Held { base, synced, .. } = &mut self.working[held];
        Some(MobTurn { mob, base, synced })
    }

    fn pair_mut(&mut self, a: EntityKey, b: EntityKey) -> Option<(MobTurn<'_>, MobTurn<'_>)> {
        if a == b {
            return None;
        }
        let held_a = self.hold_mut(a)?;
        let held_b = self.hold_mut(b)?;
        let (mob_a, mob_b) = self.mobs.get_pair_mut(a, b)?;
        let (held_a, held_b) = two_mut(self.working.as_mut_slice(), held_a, held_b);
        Some((
            MobTurn {
                mob: mob_a,
                base: &mut held_a.base,
                synced: &mut held_a.synced,
            },
            MobTurn {
                mob: mob_b,
                base: &mut held_b.base,
                synced: &mut held_b.synced,
            },
        ))
    }

    fn for_each(&self, visitor: &mut dyn FnMut(MobRead<'_>)) {
        LiveMobs::for_each(&self.view(), visitor);
    }

    fn with_rest<R>(
        &mut self,
        a: EntityKey,
        b: Option<EntityKey>,
        f: impl FnOnce(&mut MobTurn<'_>, Option<&mut MobTurn<'_>>, &dyn LiveMobs) -> R,
    ) -> Option<R> {
        if b == Some(a) {
            return None;
        }
        self.hold_mut(a)?;
        if let Some(b) = b {
            self.hold_mut(b)?;
        }
        let mut mob_a = self.mobs.remove(a)?;
        let mut mob_b = match b {
            Some(b) => match self.mobs.remove(b) {
                Some(mob) => Some((b, mob)),
                None => {
                    self.mobs.insert(a, mob_a);
                    return None;
                }
            },
            None => None,
        };
        let mut held_a = self.take_working(a);
        let mut held_b = b.map(|b| self.take_working(b));
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let view = self.view();
            let mut turn_a = MobTurn {
                mob: &mut mob_a,
                base: &mut held_a.base,
                synced: &mut held_a.synced,
            };
            let mut turn_b = match (mob_b.as_mut(), held_b.as_mut()) {
                (Some((_, mob)), Some(held)) => Some(MobTurn {
                    mob,
                    base: &mut held.base,
                    synced: &mut held.synced,
                }),
                _ => None,
            };
            f(&mut turn_a, turn_b.as_mut(), &view)
        }));
        self.mobs.insert(a, mob_a);
        self.working.push(held_a);
        if let (Some((b, mob)), Some(held)) = (mob_b, held_b) {
            self.mobs.insert(b, mob);
            self.working.push(held);
        }
        match outcome {
            Ok(result) => Some(result),
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
}

/// One mob's turn carried across its stretches: what the tick resumes from and what its tail settles.
struct TurnState {
    id: u32,
    level_id: &'static str,
    capture: bool,
    events: Vec<MobEvent>,
    guest_events: Vec<(u32, u32, MobEvent)>,
    guests: GuestViews,
    guest_slots: sunrise_level::fast_hash::FxHashMap<u32, usize>, // LOOKUP
    guest_ids: Vec<(u32, u32)>,
    spare: Option<PlayerView>,
    resume: Option<Pause>,
    movement: Option<sunrise_sim::mobs::ai::MobMovement>,
    air_answer: Option<sunrise_sim::breathing::Breath>,
    selection: Option<PlayerSelection>,
    resume_from: usize,
    resume_guest: Option<u32>,
    brain_from: usize,
    brain_pending: bool,
    paused_hurt: Option<Box<sunrise_sim::mobs::PausedMobHurt>>,
    moves: Vec<sunrise_sim::mobs::living::section_writes::PositionWrite>,
    restocks: Vec<sunrise_sim::mobs::villager_brain::RestockNotice>,
    pending_effects: Vec<MobEvent>,
    binding: Option<Option<u32>>,
    outcome: Option<Outcome>,
}

/// What a finished tick leaves for its tail, read while its rows were still lent.
struct Outcome {
    kept: bool,
    was_removed: bool,
    removal: Option<bool>,
    poof: Option<(u32, Vec3, f64, f64)>,
    lid_push: Option<MobEvent>,
    mounted: bool,
}

enum StretchRun {
    Paused(Pause),
    Settled(Option<sunrise_sim::mobs::PufferfishReaction>),
    Panicked(Box<dyn std::any::Any + Send>),
}

impl crate::game::ServerGame<'_> {
    /// The killing blow of a mob as the death hooks name it: its damage
    /// type and the causing entity's id (0 for none).
    pub(in crate::game) fn mob_damage_source(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
        m: &Mob,
    ) -> (&'static str, u32) {
        let (damage_type, attacker) = match m.last_damage {
            Some((d, _)) => (source_damage_type(d), d.attacker),
            None => ("minecraft:generic", None),
        };
        let attacker = match attacker {
            Some(Who::Mob(id)) => id,
            Some(Who::Player) => self
                .server
                .last_hurt_by_player
                .get(&id)
                .and_then(|credit| self.resolve_player_credit(lp, *credit))
                .and_then(|conn| self.player_entity_id_by_connection(lp, conn))
                .map_or(0, |id| id as u32),
            None => 0,
        };
        (damage_type, attacker)
    }

    /// Publishes one mob's derived and species-mux slots and drains any triggered server effect latches.
    pub fn sync_and_drain_mob(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
    ) {
        self.write_back_mob(lp, key, None);
    }

    /// [`Self::sync_and_drain_mob`] that first writes the slots `work` changed, in the same pinned edit.
    pub fn write_back_mob(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
        work: Option<&MobSyncedWork>,
    ) {
        if !lp.common.lv.bodies.mobs.contains(key) || lp.common.lv.store.base(key).is_none() {
            return;
        }
        self.ensure_host_store_scope(lp);
        let pin = self
            .server
            .levels
            .0
            .pin_lifetime(lp.common.lv.store.lifetime())
            .expect("installed level lifetime is open");
        let lv = &mut lp.common.lv;
        if let Some(m) = lv.bodies.mobs.get(key)
            && let Some(slot) = lv.store.random_mut(key)
        {
            *slot = sunrise_core::random::EntityRandom::own(m.random.clone());
        }
        let mut edit = lv
            .store
            .edit_server(self.server.levels.0.directory_mut(), pin);
        if let Some(m) = lv.bodies.mobs.get(key) {
            sync_mob_turn(&mut edit, key, m, work);
        }
        drain_effect_latches(&mut edit, &mut lv.bodies, ServerOccupant::Entity(key));
        edit.commit();
    }

    /// Runs `f` on mob `key` out of any turn: its row, its stored base and its lent synced slots; then commits a changed base and writes the slots back with the latches drained, so the wire sees them this tick.
    pub fn with_mob_turn<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
        f: impl FnOnce(&mut MobTurn<'_>) -> R,
    ) -> Option<R> {
        let Held {
            base: before,
            mut synced,
            ..
        } = lend_held(&lp.common.lv.store, key)?;
        let mut base = before;
        let cold_random = lp
            .common
            .lv
            .store
            .cold(key)
            .and_then(|c| c.random.as_ref())
            .map(|r| (r.state(), r.cached_gaussian()));
        let mob = lp.common.lv.bodies.mobs.get_mut(key)?;
        if let Some(state) = cold_random {
            mob.random = sunrise_core::random::LegacyRandom::from(state);
        }
        let out = f(&mut MobTurn {
            mob,
            base: &mut base,
            synced: &mut synced,
        });
        if base != before {
            self.commit_base(lp, key, &base);
        }
        self.write_back_mob(lp, key, Some(&synced));
        Some(out)
    }

    /// [`Self::with_mob_turn`] for a synced write alone (`ServerGame::with_mob_synced(lp, key, |w| w.set_no_ai(true))`).
    pub fn with_mob_synced<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
        f: impl FnOnce(&mut MobSyncedWork) -> R,
    ) -> Option<R> {
        self.with_mob_turn(lp, key, |t| f(t.synced))
    }

    /// Writes back the rows lent out of the level's mob column and the bases and synced slots their turn changed.
    fn return_lent_mobs(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mobs: SlotColumn<Mob>,
        working: Working,
    ) {
        let mut spawned = std::mem::replace(&mut lp.common.lv.bodies.mobs, mobs);
        let mut spawned_keys = Vec::new();
        if !spawned.is_empty() {
            spawned_keys.extend(spawned.iter().map(|(key, _)| key));
            for &key in &spawned_keys {
                if let Some(mob) = spawned.remove(key) {
                    lp.common.lv.bodies.mobs.insert(key, mob);
                }
            }
        }
        for Held {
            key,
            base,
            synced,
            written,
        } in working
        {
            if !written {
                continue;
            }
            if lp
                .common
                .lv
                .store
                .base(key)
                .is_some_and(|stored| *stored != base)
            {
                self.commit_base(lp, key, &base);
            }
            self.write_back_mob(lp, key, Some(&synced));
        }
        for key in spawned_keys {
            self.sync_and_drain_mob(lp, key);
        }
    }

    /// Runs `f` with the level's mob rows lent out of their column, then returns them.
    pub(in crate::game) fn with_lent_mobs<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        f: impl FnOnce(
            &mut Self,
            &mut crate::game::server_side::ServerTurn,
            &mut LentMobs<'static>,
        ) -> R,
    ) -> R {
        let column = std::mem::take(&mut lp.common.lv.bodies.mobs);
        let mut rows = LentMobs::owned(column, &lp.common.lv.store);
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self, lp, &mut rows)));
        let (column, working) = rows.into_parts();
        self.return_lent_mobs(lp, column, working);
        match outcome {
            Ok(result) => result,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    fn mob_ticks_on(&self, lp: &crate::game::server_side::ServerTurn, key: EntityKey) -> bool {
        let lv = &lp.common.lv;
        lv.store.base(key).is_some_and(|base| !base.is_removed())
            && lv.bodies.mobs.get(key).is_some_and(|m| !m.removed)
    }

    fn mob_has_tick_enchantments(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        key: EntityKey,
    ) -> bool {
        lp.common.lv.bodies.mobs.get(key).is_some_and(|m| {
            mod_api::EquipmentSlot::ALL.into_iter().any(|slot| {
                sunrise_sim::mobs::finalize::equipment_slot(m, slot).is_some_and(|stack| {
                    world_stations!(self)
                        .enchantments
                        .has_component(&stack.project(), "minecraft:tick")
                })
            })
        })
    }

    /// Rebuilds the others' view every mob of the tick reads: rows, index, grid, villager and solid slots.
    fn rebuild_seen_cache(&mut self, lp: &crate::game::server_side::ServerTurn) {
        let uuid = self.common.level.player_uuid;
        let mut seen_buf = std::mem::take(&mut self.common.creatures.seen_buf);
        let mut index = std::mem::take(&mut self.common.creatures.seen_index);
        let mut villagers = std::mem::take(&mut self.common.creatures.villager_slots_buf);
        let mut solids = std::mem::take(&mut self.common.creatures.solid_slots_buf);
        let mut grid = std::mem::take(&mut self.common.creatures.seen_grid);
        seen_buf.clear();
        index.clear();
        villagers.clear();
        solids.clear();
        {
            let lv = &lp.common.lv;
            let items = self.items();
            let rides = self.mob_rides(lp);
            seen_buf.extend(lv.bodies.mobs.iter().filter_map(|(key, m)| {
                let base = lv.store.base(key)?;
                let synced = mob_synced_ref(&lv.store, key)?;
                Some(m.seen(base, synced, &rides, uuid, items))
            }));
        }
        for (slot, s) in seen_buf.iter().enumerate() {
            index.entry(s.id).or_insert(slot as u32);
            if s.may_block_mobs() {
                solids.push(slot as u32);
            }
            if s.species == Species::Villager {
                villagers.push(slot as u32);
            }
        }
        grid.rebuild(seen_buf.iter().map(|s| s.bounds));
        self.server.ordered.seen_live_count = seen_buf.len();
        self.common.creatures.seen_buf = seen_buf;
        self.common.creatures.seen_index = index;
        self.common.creatures.villager_slots_buf = villagers;
        self.common.creatures.solid_slots_buf = solids;
        self.common.creatures.seen_grid = grid;
    }

    /// Rebuilds the others' view unless it is current and holds mob `id`.
    fn ensure_seen_cache(&mut self, lp: &crate::game::server_side::ServerTurn, id: u32) {
        let creatures = &self.common.creatures;
        if creatures.seen_buf.is_empty()
            || self.server.ordered.seen_live_count != lp.common.lv.bodies.mobs.len()
            || !creatures.seen_index.contains_key(&id)
        {
            self.rebuild_seen_cache(lp);
        }
    }

    /// Marks mob `id`'s row of the others' view as gone and stale, so the next turn rebuilds the view without it in resident order.
    pub(in crate::game) fn mark_seen_removed(&mut self, id: u32) {
        let creatures = &mut self.common.creatures;
        let Some(slot) = creatures.seen_index.remove(&id) else {
            return;
        };
        if let Some(row) = creatures.seen_buf.get_mut(slot as usize) {
            row.alive = false;
            row.removed = true;
        }
        self.server.ordered.seen_live_count = SEEN_VIEW_STALE;
    }

    /// Removes mob `key`'s store row and its resident body together.
    pub(crate) fn remove_mob_row(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
        reason: sunrise_sim::store::base::RemovalReason,
    ) {
        let _ = self.edit_server(lp).remove(key, reason);
        lp.common
            .lv
            .bodies
            .remove(sunrise_sim::store::family::Family::Mob, key);
    }

    /// Re-reads one mob's row of the others' view after its turn; a mob that left stays as a removed row.
    fn refresh_seen_slot(
        &mut self,
        lp: &crate::game::server_side::ServerTurn,
        key: EntityKey,
        id: u32,
        kept: bool,
    ) {
        let Some(slot) = self
            .common
            .creatures
            .seen_index
            .get(&id)
            .map(|&s| s as usize)
        else {
            return;
        };
        let lv = &lp.common.lv;
        let rides = self.mob_rides(lp);
        let current = mob_read(&lv.bodies.mobs, &lv.store, key).map(|r| {
            r.mob.seen(
                r.base,
                r.synced,
                &rides,
                self.common.level.player_uuid,
                self.items(),
            )
        });
        let creatures = &mut self.common.creatures;
        let Some(row) = creatures.seen_buf.get_mut(slot) else {
            return;
        };
        let gone = !kept || current.is_none();
        if let Some(mut seen) = current {
            seen.alive &= kept;
            seen.removed |= !kept;
            creatures.seen_grid.update(slot, seen.bounds);
            *row = seen;
        }
        if gone {
            self.mark_seen_removed(id);
        }
    }

    /// One mob's whole tick with its pauses: the lent stretches, the callbacks between them, then its tail.
    pub(in crate::game) fn mob_turn(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
    ) -> Result<()> {
        let Some(id) = lp
            .common
            .lv
            .store
            .base(key)
            .filter(|b| !b.is_removed())
            .map(|b| b.id.get())
        else {
            return Ok(());
        };
        if !lp.common.lv.bodies.mobs.contains(key) {
            return Ok(());
        }
        let has_passengers = !lp
            .common
            .lv
            .store
            .riding()
            .passengers_of(ServerOccupant::Entity(key))
            .is_empty();
        let existing_rider = lp.common.lv.bodies.mobs.get(key).and_then(|m| m.rider);
        if has_passengers || existing_rider.is_some() {
            let host_keys = existing_rider.filter(|r| !r.client).map_or_else(
                sunrise_sim::sprint::Keys::default,
                |r| sunrise_sim::sprint::Keys {
                    forward: r.forward > 0.0,
                    backward: r.forward < 0.0,
                    left: r.strafe > 0.0,
                    right: r.strafe < 0.0,
                    jump: r.jumping,
                    shift: r.sneak,
                    sprint: r.sprint,
                    analog: Some([r.strafe, r.forward]),
                },
            );
            let rider = self.controller_rider(lp, id, host_keys);
            if let Some(m) = lp.common.lv.bodies.mobs.get_mut(key) {
                m.rider = rider;
            }
        }
        let level_id = lp.common.lv.dim().id();
        let entries = self.common.is_logical_server();
        if entries && self.mob_has_tick_enchantments(lp, key) {
            self.tick_equipment_enchantments(lp, crate::game::commands::Target::Mob(id), id);
            self.server.ordered.invalidate_all();
            if !self.mob_ticks_on(lp, key) {
                return Ok(());
            }
        }
        {
            let lv = &mut lp.common.lv;
            if let Some(m) = lv.bodies.mobs.get_mut(key) {
                super::super::inventory_tick::equipment_inventory_tick(
                    &lv.world,
                    self.common.res.facts(),
                    level_id,
                    &mut m.extra.equipment,
                );
            }
        }
        self.common.creatures.ticked.insert(id);
        self.ensure_seen_cache(lp, id);
        let capture = entries || self.entity_section_scope(lp).is_some();
        let force_refresh = crate::game::server_side::lan_mobs::guest_views_must_refresh();
        let first_loan = !std::mem::replace(&mut self.server.ordered.guest_views_lent, true);
        let mut guests = std::mem::take(&mut self.server.ordered.guests);
        let mut guest_ids = std::mem::take(&mut self.server.ordered.guest_ids);
        let mut guest_slots = std::mem::take(&mut self.server.ordered.guest_slots);
        let mut spare = self.server.ordered.spare.take();
        if first_loan || force_refresh || self.server.ordered.guests_dirty {
            let mut conns_buf = std::mem::take(&mut self.server.ordered.guest_conns_scratch);
            if first_loan || force_refresh {
                self.fill_lan_guest_views(lp, &mut conns_buf, &mut guests);
            } else {
                self.fill_resume_guest_views(lp, &mut conns_buf, &mut guests);
            }
            self.server.ordered.guest_conns_scratch = conns_buf;
            guest_ids.clear();
            if let Some(host) = self.server.lan.as_ref() {
                guest_ids.extend(host.hub.guests.iter().map(|g| (g.conn, g.entity_id as u32)));
            }
            guest_slots.clear();
            guest_slots.extend(
                guests
                    .iter()
                    .enumerate()
                    .map(|(slot, (conn, _))| (*conn, slot)),
            );
            spare = guests.first().map(|g| g.1.clone());
            self.server.ordered.guests_dirty = false;
        }
        let mut guest_events = std::mem::take(&mut self.server.ordered.turn_guest_events);
        let mut moves = std::mem::take(&mut self.server.ordered.turn_moves);
        let mut restocks = std::mem::take(&mut self.server.ordered.turn_restocks);
        let mut pending_effects = std::mem::take(&mut self.server.ordered.turn_pending_effects);
        guest_events.clear();
        moves.clear();
        restocks.clear();
        pending_effects.clear();
        let mut st = TurnState {
            id,
            level_id,
            capture,
            events: std::mem::take(&mut self.common.creatures.event_buf),
            guest_events,
            guest_slots,
            guest_ids,
            spare,
            guests,
            resume: None,
            movement: None,
            air_answer: None,
            selection: None,
            resume_from: 0,
            resume_guest: None,
            brain_from: 0,
            brain_pending: false,
            paused_hurt: None,
            moves,
            restocks,
            pending_effects,
            binding: None,
            outcome: None,
        };
        sunrise_sim::mobs::living::section_writes::begin(capture);
        let driven = self.drive_mob_turn(lp, key, &mut st);
        sunrise_sim::mobs::living::section_writes::finish();
        if let Some(binding) = st.binding
            && let Some(host) = self.server.lan.as_mut()
        {
            match binding {
                Some(conn) => host.mob_players.insert(id, conn),
                None => host.mob_players.remove(&id),
            };
        }
        if st.events.is_empty() && st.guest_events.is_empty() {
            st.events.clear();
            self.common.creatures.event_buf = st.events;
        } else {
            self.common
                .creatures
                .pending
                .entry(level_id)
                .or_default()
                .batches
                .push_back(MobOutputBatch {
                    normal: NormalMobActions::new(std::mem::take(&mut st.events)),
                    guests: std::mem::take(&mut st.guest_events),
                });
        }
        let stale_spare = st.spare.is_none() && !st.guests.is_empty();
        st.moves.clear();
        st.restocks.clear();
        st.pending_effects.clear();
        let ordered = &mut self.server.ordered;
        ordered.guests = st.guests;
        ordered.guest_ids = st.guest_ids;
        ordered.guest_slots = st.guest_slots;
        ordered.spare = st.spare;
        ordered.turn_guest_events = st.guest_events;
        ordered.turn_moves = st.moves;
        ordered.turn_restocks = st.restocks;
        ordered.turn_pending_effects = st.pending_effects;
        if stale_spare || !matches!(driven, Ok(None)) {
            ordered.invalidate_all();
        }
        if let Some(payload) = driven? {
            std::panic::resume_unwind(payload);
        }
        Ok(())
    }

    fn drive_mob_turn(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
        st: &mut TurnState,
    ) -> Result<Option<Box<dyn std::any::Any + Send>>> {
        loop {
            let run = self.mob_stretch(lp, key, st)?;
            #[cfg(any(test, feature = "test-support"))]
            if !matches!(run, StretchRun::Settled(None) | StretchRun::Panicked(_)) {
                BORROWED_MOB_YIELDS.with(|count| count.set(count.get() + 1));
            }
            let called = match run {
                StretchRun::Panicked(payload) => return Ok(Some(payload)),
                StretchRun::Settled(None) => break,
                StretchRun::Paused(paused) => {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.mob_pause_callbacks(lp, key, st, paused)
                    }))
                }
                StretchRun::Settled(Some(sting)) => {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.settle_sting(lp, st, sting)
                    }))
                }
            };
            if let Err(payload) = called {
                return Ok(Some(payload));
            }
            if !lp.common.lv.bodies.mobs.contains(key) {
                return Ok(None);
            }
            if st.resume.is_none() && !st.brain_pending {
                break;
            }
        }
        let tail = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.finish_mob_outcome(lp, key, st)
        }));
        Ok(tail.err())
    }

    /// One lent stretch of the mob's tick: the rows and the level's random go out, the tick runs to its end or pause, they come back.
    fn mob_stretch(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
        st: &mut TurnState,
    ) -> Result<StretchRun> {
        use sunrise_gameplay_common::game::{
            GameGameExt1 as _, end_common::EndGameExt as _,
            side_ops::tables::TablesSideGameExt as _, tables::WorldTablesExt as _,
        };
        use sunrise_sim::mobs::world::{EnvInputs, MobEnv};
        let id = st.id;
        let level_id = st.level_id;
        self.ensure_walk_mob_world_inputs(lp);
        let mut lent = sunrise_sim::health::LentLevel::take(&mut lp.common.lv.world)
            .map_err(|r| format!("mob {id}: level random lent: {r:?}"))?;
        if let Some(state) = lp
            .common
            .lv
            .store
            .cold(key)
            .and_then(|c| c.random.as_ref())
            .map(|r| (r.state(), r.cached_gaussian()))
            && let Some(m) = lp.common.lv.bodies.mobs.get_mut(key)
        {
            m.random = sunrise_core::random::LegacyRandom::from(state);
        }
        let column = std::mem::take(&mut lp.common.lv.bodies.mobs);
        let mut credit = std::mem::take(&mut self.server.last_hurt_by_player);
        let mut pushes = self
            .common
            .creatures
            .pending
            .get_mut(level_id)
            .map(|pending| std::mem::take(&mut pending.pushes))
            .unwrap_or_default();
        let mut hit_sounds = std::mem::take(&mut self.server.ordered.turn_hit_sounds);
        hit_sounds.clear();
        let mut paused_hurt = None;
        if self.server.ordered.leash_boats_dirty {
            let mut leash_boats = std::mem::take(&mut self.server.leash_boats);
            leash_boats.clear();
            {
                let lv = &lp.common.lv;
                leash_boats.extend(lv.bodies.boats.iter().filter_map(|(boat, state)| {
                    Some(super::super::boat_leads::boat_state(
                        lv.store.base(boat)?,
                        state,
                    ))
                }));
            }
            self.server.leash_boats = leash_boats;
            self.server.ordered.leash_boats_dirty = false;
        }
        let host_player = self
            .server
            .ordered
            .world_inputs
            .as_mut()
            .and_then(|inputs| inputs.host_player.take());
        sunrise_sim::mobs::living::section_writes::set_enabled(st.capture);
        let (parts, run, host_back) = {
            let mob_at = crate::game::server_side::ServerAtRef {
                g: &*self,
                lp: &*lp,
            };
            let at = &mob_at;
            let inputs = self
                .server
                .ordered
                .world_inputs
                .as_ref()
                .expect("walk mob world inputs");
            let creatures = &self.common.creatures;
            let dimension_type = self.dimension_type(lp);
            let hooks_asked = |asked: bool| inputs.authoritative && asked;
            let w = MobWorld {
                side: at,
                variant_tables: Some(self.world_variants()),
                mob_maps: self.mob_maps(),
                section_writer: None,
                trading_players: Some(at),
                professions: self.stations().professions.as_ref(),
                loop_context: &self.common.loop_context,
                world: &lp.common.lv.world,
                registry: self.common.pack.assets.registry,
                facts: self.common.res.facts(),
                fluid_tables: &self.common.motion.fluids,
                attributes: self.common.motion.attributes(),
                movement: &self.common.motion.blocks,
                collision: self.common.collision,
                suffocation: self.level_suffocation(),
                data: self.common.res.mob_data(),
                controlling_player_movement: None,
                nearest_player: host_player
                    .as_ref()
                    .filter(|p| !p.spectator)
                    .map(|p| p.position),
                player: host_player,
                player_identity: inputs.host_identity,
                player_selection: None,
                others: &creatures.seen_buf,
                live_mobs: None,
                dragon: inputs.dragon,
                armor_stands: Some(at),
                leash_boats: &self.server.leash_boats,
                others_grid: Some(&creatures.seen_grid),
                others_index: Some(&creatures.seen_index),
                passenger_objects: &[],
                rides: at,
                others_villagers: Some(&creatures.villager_slots_buf),
                others_solid: Some(&creatures.solid_slots_buf),
                daylight: inputs.daylight,
                monsters_burn: inputs.monsters_burn,
                env: MobEnv {
                    sky_darken: inputs.sky_darken,
                    bees_stay_in_hive: inputs.bees_stay_in_hive,
                    inputs: Some(EnvInputs {
                        environment: self.dim_environment(lp),
                        rain: inputs.rain,
                        thunder: inputs.thunder,
                        clocks: inputs.clocks.clone(),
                        dim: dimension_type,
                        biome_zoom: Some(inputs.biome_zoom),
                    }),
                },
                game_time: inputs.game_time,
                day_time: inputs.day_time,
                raining: inputs.raining,
                thundering: inputs.thundering,
                level: inputs.level,
                block_tags: &self.items().block_tags,
                block_tag_flags: self.items().block_tag_flags.bits(),
                landing: &self.common.motion.landing,
                biomes: world_biomes!(self.common),
                mob_griefing: inputs.mob_griefing,
                universal_anger: inputs.universal_anger,
                pvp: inputs.pvp,
                mob_drops: inputs.mob_drops,
                max_entity_cramming: inputs.max_entity_cramming,
                difficulty: inputs.default_difficulty,
                dimension_type,
                world_seed: inputs.world_seed,
                sea_level: inputs.sea_level,
                teams: at.teams_view(),
                items: Some(self.items()),
                tags: self
                    .side_world_tables()
                    .map(|tables| &**tables.tag_generation()),
                lid_openers: &lp.lv.lid_openers,
                mod_effects: Some(at),
                mob_hooks: hooks_asked(inputs.mob_hooks)
                    .then_some(at as &dyn sunrise_sim::mobs::MobHooks),
                goal_host: hooks_asked(inputs.goal_host)
                    .then_some(at as &dyn sunrise_sim::mobs::part_goals::GoalHost),
                asks_animal_tame: inputs.asks_animal_tame,
                asks_living_destroy_block: inputs.asks_living_destroy_block,
                asks_baby_spawn: true,
                who_lookup: Some(at),
                border: Some(lp.common.lv.border.geometry()),
            };
            let rides = self.mob_rides(lp);
            let mut level = sunrise_sim::health::DamageLevel::lent(
                &lp.common.lv.world,
                self.common.level_data.game_time,
                self.common.pack.assets.registry,
                &mut lent,
                Some(world_items!(self)),
                Some(&self.common.pack.block_registries),
                &self.common.damage_hooks,
                server_damage_tags!(self),
                &rides,
            )
            .with_clocks(self.common.ui.clocks.loot_values())
            .with_variants(world_variants!(self))
            .with_mob_hurt_handoff(&mut paused_hurt)
            .with_player_resolver(
                crate::game::server_side::entity_server::player_resolver!(lp; self),
                &mut credit,
            )
            .with_effects(crate::game::server_side::entity_server::hit_effects_of!(lp;
                self,
                None,
                in hit_sounds
            ))
            .with_reads(crate::game::server_side::entity_server::hit_reads_of!(lp; self));
            let mut rows = LentMobs::over(column, &lp.common.lv.store);
            let sampled = rows
                .row(key)
                .and_then(|r| super::super::tick_profile::start_mob(&r.mob.kind));
            let (run, host_back) =
                self.tick_lent_mob(lp, key, st, &mut rows, &mut level, w, &mut pushes);
            super::super::tick_profile::end_mob(level_id, sampled);
            (rows.into_parts(), run, host_back)
        };
        sunrise_sim::mobs::living::section_writes::set_enabled(false);
        if let Some(inputs) = self.server.ordered.world_inputs.as_mut() {
            inputs.host_player = host_back;
        }
        if matches!(run, StretchRun::Panicked(_)) {
            self.server.ordered.world_inputs_dirty = true;
        }
        let (column, working) = parts;
        self.return_lent_mobs(lp, column, working);
        let settled = lent
            .give_back(&mut lp.common.lv.world)
            .map_err(|r| format!("mob {id}: level random not settled: {:?}", r.reason));
        self.server.last_hurt_by_player = credit;
        if !pushes.is_empty() {
            self.common
                .creatures
                .pending
                .entry(level_id)
                .or_default()
                .pushes = pushes;
        } else if let Some(pending) = self.common.creatures.pending.get_mut(level_id) {
            pending.pushes = pushes;
        }
        self.server.pending_native_sounds.append(&mut hit_sounds);
        self.server.ordered.turn_hit_sounds = hit_sounds;
        st.paused_hurt = paused_hurt;
        settled?;
        if !st.moves.is_empty() {
            for write in &st.moves {
                let _ = self
                    .edit_server(lp)
                    .set_position(ServerOccupant::Entity(key), write.to);
            }
            let _ = self.entity_sections_ticked_live(lp, &mut st.moves);
        }
        Ok(run)
    }

    /// The tick itself (or the brain events a sting left half applied) over the lent rows.
    #[allow(clippy::too_many_arguments)]
    fn tick_lent_mob(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        key: EntityKey,
        st: &mut TurnState,
        rows: &mut LentMobs<'_>,
        level: &mut sunrise_sim::health::DamageLevel<'_>,
        mut w: MobWorld<'_>,
        pushes: &mut sunrise_sim::mobs::PendingPushes,
    ) -> (StretchRun, Option<PlayerView>) {
        let id = st.id;
        let teams = w.teams;
        if st.brain_pending {
            st.brain_pending = false;
            let sting = sunrise_sim::mobs::apply_brain_events_until_hurt(
                &mut *rows,
                &mut *level,
                &mut st.events,
                st.brain_from,
                teams,
                true,
            );
            return (StretchRun::Settled(sting), w.player.take());
        }
        let resuming = st.resume.is_some();
        let from = if resuming {
            st.resume_from
        } else {
            st.events.len()
        };
        let (mut host_player, host_identity) = (w.player.take(), w.player_identity);
        let seen_guest = if resuming {
            st.resume_guest
        } else if st.guests.is_empty() {
            None
        } else {
            let bound = self
                .server
                .lan
                .as_ref()
                .and_then(|host| host.mob_players.get(&id).copied());
            let conn = rows.row(key).and_then(|r| {
                super::super::lan_mobs::player_for(
                    r.mob,
                    r.base.position(),
                    host_player.as_ref(),
                    &st.guests,
                    bound,
                )
            });
            st.binding = Some(conn);
            conn
        };
        let controlling_player_movement = rows
            .row(key)
            .and_then(|r| {
                sunrise_sim::mobs::equine::controlled(r.mob).then(|| {
                    let first_player = lp
                        .common
                        .lv
                        .store
                        .riding()
                        .passengers_of(ServerOccupant::Entity(key))
                        .first()
                        .copied()
                        .and_then(ServerOccupant::player);
                    let guest_conn = first_player.and_then(|body| {
                        self.server.lan.as_ref().and_then(|host| {
                            host.hub
                                .guests
                                .iter()
                                .find(|g| g.player == body.key)
                                .map(|g| g.conn)
                        })
                    });
                    match guest_conn {
                        Some(conn) => st
                            .guest_slots
                            .get(&conn)
                            .and_then(|&slot| st.guests.get(slot))
                            .map(|(_, p)| p.velocity),
                        None => host_player
                            .as_ref()
                            .filter(|p| p.riding_vehicle == Some(id))
                            .map(|p| p.velocity),
                    }
                })
            })
            .flatten();
        let guest_slot = seen_guest.and_then(|conn| st.guest_slots.get(&conn).copied());
        let active_player = match (seen_guest, guest_slot) {
            (None, _) => host_player.take(),
            (Some(_), Some(k)) => st
                .spare
                .take()
                .map(|stand_in| std::mem::replace(&mut st.guests[k].1, stand_in)),
            (Some(_), None) => None,
        };
        let active_identity = match seen_guest {
            None => host_identity,
            Some(conn) => self.guest_identity(conn),
        };
        let selection = if resuming {
            let mut selection = st.selection.take();
            if refreshes_selection(st.resume.as_ref())
                && let Some(selection) = &mut selection
            {
                selection.refresh_views(|player| {
                    live_selection_view(
                        player,
                        (seen_guest, active_player.as_ref(), active_identity),
                        &st.guests,
                        &st.guest_slots,
                        |conn| self.guest_identity(conn),
                        (host_player.as_ref(), host_identity),
                    )
                });
            }
            selection
        } else if mod_api::__private::listened(mod_api::HookId::LivingChangeTarget)
            || rows.row(key).is_some_and(|r| {
                sunrise_sim::mobs::tame::reads_another_player(
                    r.mob,
                    active_player.as_ref(),
                    seen_guest.and(host_player.as_ref()).into_iter().chain(
                        st.guests
                            .iter()
                            .enumerate()
                            .filter(|(k, _)| Some(*k) != guest_slot)
                            .map(|(_, (_, view))| view),
                    ),
                    |entity| {
                        host_identity.is_some_and(|(_, own)| own == entity)
                            || st.guests.iter().any(|(conn, _)| {
                                self.guest_identity(*conn)
                                    .is_some_and(|(_, guest)| guest == entity)
                            })
                    },
                )
            })
        {
            let mut players = Vec::new();
            if let (Some(view), Some((_, entity_id))) = (&active_player, active_identity) {
                players.push(TickPlayer {
                    entity_id,
                    connection: seen_guest,
                    view: view.clone(),
                });
            }
            if seen_guest.is_some()
                && let (Some(view), Some((_, entity_id))) = (&host_player, host_identity)
            {
                players.push(TickPlayer {
                    entity_id,
                    connection: None,
                    view: view.clone(),
                });
            }
            for (index, (conn, view)) in st.guests.iter().enumerate() {
                if Some(index) == guest_slot {
                    continue;
                }
                if let Some((_, entity_id)) = self.guest_identity(*conn) {
                    players.push(TickPlayer {
                        entity_id,
                        connection: Some(*conn),
                        view: view.clone(),
                    });
                }
            }
            PlayerSelection::new(players, active_identity.map(|(_, id)| id))
        } else {
            None
        };
        let difficulty = rows.row(key).map_or(w.difficulty, |r| {
            let at = r.base.position();
            self.common.local_difficulty(&lp.common, [at.x, at.y, at.z])
        });
        let mut w = MobWorld {
            difficulty,
            player: active_player,
            player_identity: active_identity,
            player_selection: selection.as_ref(),
            controlling_player_movement,
            ..w
        };
        if !resuming {
            let writes = lp.common.lv.world.path_writes.as_deref().unwrap_or(&[]);
            let changes = sunrise_sim::mobs::collision_changes(&w, writes);
            if let Some(MobTurn { mob, base, .. }) = rows.row_mut(key) {
                sunrise_sim::mobs::apply_mob_pushes(mob, base, pushes);
                sunrise_sim::mobs::blocks_changed(mob, base, &changes);
            }
        }
        let was_removed = rows.row(key).is_some_and(|r| r.mob.removed);
        let progress =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match st.resume.take() {
                Some(Pause::Breathing { air, known_speed }) => {
                    sunrise_sim::mobs::riders::resume_after_breathing(
                        &mut *rows,
                        key,
                        &w,
                        &mut *level,
                        air,
                        known_speed,
                        st.air_answer.take(),
                        &mut st.events,
                        &mut st.movement,
                    )
                }
                Some(Pause::Drink { resume, .. }) => sunrise_sim::mobs::riders::resume_after_drink(
                    &mut *rows,
                    key,
                    &w,
                    &mut *level,
                    resume,
                    &mut st.events,
                    &mut st.movement,
                ),
                Some(Pause::Equipment { .. }) => sunrise_sim::mobs::riders::resume_after_equipment(
                    &mut *rows,
                    key,
                    &w,
                    &mut *level,
                    &mut st.events,
                    &mut st.movement,
                ),
                Some(Pause::RegisterBehaviors { stage }) => {
                    sunrise_sim::mobs::riders::resume_after_register_behaviors(
                        &mut *rows,
                        key,
                        &w,
                        &mut *level,
                        stage,
                        &mut st.events,
                        &mut st.movement,
                    )
                }
                Some(Pause::AfterDamage(damage)) => sunrise_sim::mobs::riders::resume_after_damage(
                    &mut *rows,
                    key,
                    &w,
                    &mut *level,
                    damage,
                    &mut st.events,
                    &mut st.movement,
                ),
                Some(Pause::Breeding { resume, .. }) => {
                    sunrise_sim::mobs::riders::resume_after_birth(
                        &mut *rows,
                        key,
                        &w,
                        &mut *level,
                        resume,
                        &mut st.events,
                        &mut st.movement,
                    )
                }
                Some(Pause::Trample(_) | Pause::FallToPassengers(_)) => {
                    sunrise_sim::mobs::riders::resume_movement(
                        &mut *rows,
                        key,
                        &w,
                        &mut *level,
                        &mut st.movement,
                        &mut st.events,
                    )
                }
                Some(Pause::InsideEffects(paused)) => {
                    sunrise_sim::mobs::riders::resume_after_inside_effects(
                        &mut *rows,
                        key,
                        &w,
                        &mut *level,
                        paused,
                        &mut st.events,
                    )
                }
                Some(Pause::Stab { .. }) => sunrise_sim::mobs::riders::resume_after_stab(
                    &mut *rows,
                    key,
                    &w,
                    &mut *level,
                    &mut st.events,
                    &mut st.movement,
                ),
                Some(Pause::Consumption { .. }) => {
                    sunrise_sim::mobs::riders::resume_after_consumption(
                        &mut *rows,
                        key,
                        &w,
                        &mut *level,
                        &mut st.events,
                        &mut st.movement,
                    )
                }
                None => sunrise_sim::mobs::riders::tick_until_consumption(
                    &mut *rows,
                    key,
                    &w,
                    &mut *level,
                    &mut st.events,
                    &mut st.movement,
                ),
            }));
        if rows
            .row(key)
            .is_some_and(|r| r.mob.species() == Species::Villager)
        {
            for event in st.events.extract_if(from.., |event| {
                matches!(event, MobEvent::VillagerRestockStep(_))
            }) {
                let MobEvent::VillagerRestockStep(restock) = event else {
                    unreachable!()
                };
                st.restocks.push(restock);
            }
        }
        let returned = w.player.take();
        let switched = selection
            .as_ref()
            .filter(|selection| selection.has_switched())
            .and_then(|selection| selection.selected())
            .map(|player| player.connection);
        drop(w);
        let (host_back, guest_returned) = if seen_guest.is_none() {
            (returned, None)
        } else {
            (host_player, returned)
        };
        if let (Some(_), Some(k)) = (seen_guest, guest_slot) {
            if matches!(progress, Ok(TickProgress::Paused(_))) {
                if let Some(player) = guest_returned {
                    st.guests[k].1 = player;
                }
            } else {
                st.spare = guest_returned.map(|v| std::mem::replace(&mut st.guests[k].1, v));
            }
        }
        let progress = match progress {
            Ok(progress) => progress,
            Err(payload) => {
                if let Some(t) = rows.row_mut(key) {
                    t.mob.despawn = mod_api::Despawn::default();
                }
                sunrise_sim::mobs::take_mob_pushes(&mut st.events, from, pushes);
                route_player_events(
                    &mut st.events,
                    from,
                    seen_guest,
                    &st.guest_ids,
                    &mut st.guest_events,
                    id,
                );
                return (StretchRun::Panicked(payload), host_back);
            }
        };
        let kept = match progress {
            TickProgress::Complete(kept) => {
                st.movement = None;
                kept
            }
            TickProgress::Paused(paused) => {
                if matches!(paused, Pause::Breeding { .. }) {
                    sunrise_sim::mobs::apply_brain_events(
                        &mut *rows,
                        &mut *level,
                        &mut st.events,
                        from,
                        teams,
                    );
                }
                st.resume_from = from;
                st.resume_guest = seen_guest;
                st.selection = selection;
                sunrise_threads::work::clear_work();
                return (StretchRun::Paused(paused), host_back);
            }
        };
        let mut lid_push = None;
        if rows
            .row(key)
            .is_some_and(|r| r.mob.species() == Species::Shulker)
            && let Some(offset) = st.events[from..]
                .iter()
                .position(|event| matches!(event, MobEvent::LidPush { .. }))
        {
            lid_push = Some(st.events.remove(from + offset));
        }
        if st.capture
            && let Some(MobRead { mob: m, base, .. }) = rows.row(key)
        {
            let captured = sunrise_sim::mobs::living::section_writes::drain_for(id, &mut st.moves);
            if kept && !m.removed && captured == 0 && m.previous != base.position() {
                st.moves.push(
                    sunrise_sim::mobs::living::section_writes::PositionWrite::captured(
                        id,
                        key,
                        m.previous,
                        base.position(),
                    ),
                );
            }
        }
        if let Some(connection) = switched {
            st.binding = Some(connection);
        }
        if let Some(t) = rows.row_mut(key) {
            t.mob.despawn = mod_api::Despawn::default();
        }
        sunrise_sim::mobs::take_mob_pushes(&mut st.events, from, pushes);
        let (removal, poof) = rows.row(key).map_or((None, None), |r| {
            let (m, base) = (r.mob, r.base);
            if kept || m.removed || r.synced.alive() {
                return (None, None);
            }
            let split = m.death_time >= 20
                && m.extra.size > 1
                && sunrise_sim::mobs::ai::family(m.species())
                    == sunrise_sim::mobs::ai::Family::Cube;
            let poof = (m.death_time >= 20).then(|| {
                (
                    id,
                    base.position(),
                    f64::from(m.width()),
                    f64::from(m.height()),
                )
            });
            (
                (split || !m.extra.effects.is_empty()).then_some(split),
                poof,
            )
        });
        route_player_events(
            &mut st.events,
            from,
            seen_guest,
            &st.guest_ids,
            &mut st.guest_events,
            id,
        );
        st.brain_from = from;
        let sting = sunrise_sim::mobs::apply_brain_events_until_hurt(
            &mut *rows,
            &mut *level,
            &mut st.events,
            from,
            teams,
            true,
        );
        if sting.is_none()
            && st.events[from..]
                .iter()
                .any(|event| matches!(event, MobEvent::EffectMob { .. }))
        {
            let mut idx = from;
            while idx < st.events.len() {
                if matches!(st.events[idx], MobEvent::EffectMob { .. }) {
                    let event = st.events.remove(idx);
                    st.pending_effects.push(event);
                } else {
                    idx += 1;
                }
            }
        }
        st.outcome = Some(Outcome {
            kept,
            was_removed,
            removal,
            poof,
            lid_push,
            mounted: lp
                .common
                .lv
                .store
                .riding()
                .is_passenger(ServerOccupant::Entity(key)),
        });
        (StretchRun::Settled(sting), host_back)
    }
}

use sunrise_gameplay_common::game::tables::GameItems as _;

use sunrise_gameplay_common::game::entity_sections::EntitySectionsGameExt1 as _;

impl crate::game::ServerGame<'_> {
    fn flush_restocks(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        st: &mut TurnState,
    ) {
        if st.restocks.is_empty() {
            return;
        }
        self.server.ordered.invalidate_all();
        for restock in st.restocks.drain(..) {
            self.villager_offers_open(lp, restock);
        }
    }

    fn settle_mob_pushes(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        level_id: &'static str,
    ) {
        let mut pushes = self
            .common
            .creatures
            .pending
            .get_mut(level_id)
            .map(|pending| std::mem::take(&mut pending.pushes))
            .unwrap_or_default();
        if !pushes.is_empty() {
            let mut keys = std::mem::take(&mut self.server.ordered.mob_keys_scratch);
            keys.clear();
            keys.extend(lp.common.lv.bodies.mobs.iter().map(|(key, _)| key));
            for &key in &keys {
                let Some(before) = lp.common.lv.store.base(key).copied() else {
                    continue;
                };
                let mut base = before;
                if let Some(m) = lp.common.lv.bodies.mobs.get_mut(key) {
                    sunrise_sim::mobs::apply_mob_pushes(m, &mut base, &mut pushes);
                }
                if base != before {
                    self.commit_base(lp, key, &base);
                }
            }
            self.server.ordered.mob_keys_scratch = keys;
            self.common
                .creatures
                .pending
                .entry(level_id)
                .or_default()
                .pushes = pushes;
        } else if let Some(pending) = self.common.creatures.pending.get_mut(level_id) {
            pending.pushes = pushes;
        }
    }

    fn refresh_turn_views(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
        st: &mut TurnState,
        whole: bool,
    ) {
        let mut conns_buf = std::mem::take(&mut self.server.ordered.guest_conns_scratch);
        self.fill_resume_guest_views(lp, &mut conns_buf, &mut st.guests);
        self.server.ordered.guest_conns_scratch = conns_buf;
        st.guest_slots.clear();
        st.guest_slots.extend(
            st.guests
                .iter()
                .enumerate()
                .map(|(slot, (conn, _))| (*conn, slot)),
        );
        st.guest_ids.clear();
        if let Some(host) = self.server.lan.as_ref() {
            st.guest_ids
                .extend(host.hub.guests.iter().map(|g| (g.conn, g.entity_id as u32)));
        }
        st.spare = st.guests.first().map(|g| g.1.clone());
        self.server.ordered.invalidate_world();
        if whole {
            self.rebuild_seen_cache(lp);
        } else {
            self.refresh_seen_slot(lp, key, st.id, true);
        }
    }

    /// Runs the owning-level step a pause asked for, with the rows and the level's random back in place.
    fn mob_pause_callbacks(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
        st: &mut TurnState,
        mut paused: Pause,
    ) {
        let id = st.id;
        self.flush_restocks(lp, st);
        if !matches!(paused, Pause::Equipment { .. }) {
            self.settle_mob_pushes(lp, st.level_id);
        }
        if lp
            .common
            .lv
            .bodies
            .mobs
            .get(key)
            .is_some_and(|m| !m.removed)
        {
            match &mut paused {
                Pause::Consumption { decision, .. } => {
                    self.apply_fox_consumption(lp, decision);
                }
                Pause::Drink { stack, .. } => {
                    self.finish_mob_drink(lp, id, stack);
                }
                Pause::Breathing { air, .. } => {
                    st.air_answer = self.ask_mob_breath(lp, air);
                }
                Pause::Equipment { first, .. } => {
                    self.detect_mob_equipment_updates(lp, id, *first);
                }
                Pause::RegisterBehaviors { .. } => {
                    self.flush_resident_mob_parts(lp, id);
                }
                Pause::Breeding { event, .. } => {
                    if let Some(event) = event.take() {
                        self.deliver_breed(lp, *event, true);
                    }
                }
                Pause::AfterDamage(_) => {
                    if lp.common.lv.bodies.mobs.get(key).is_some_and(|m| {
                        m.has_protected_hurt() || sunrise_sim::mobs::creaking::has_pending_hurt(m)
                    }) {
                        let before_hurt = st.events.split_off(st.resume_from);
                        let _ = self.handle_mob_events(lp, before_hurt);
                    }
                    if lp
                        .common
                        .lv
                        .bodies
                        .mobs
                        .get(key)
                        .is_some_and(|m| !m.removed)
                    {
                        self.server.paused_mob_hurt.0 = st.paused_hurt.take();
                        self.finish_mob_damage_at(lp, key);
                        self.settle_creaking_hurt(lp, id);
                    }
                }
                Pause::Trample(trample) => {
                    self.trample_farmland(lp, id, false, *trample);
                }
                Pause::FallToPassengers(fall) => {
                    self.fall_to_passengers(lp, id, fall.distance, fall.modifier);
                }
                Pause::InsideEffects(inside) => {
                    let effects = std::mem::take(&mut inside.effects);
                    self.flush_mob_inside_live(lp, inside.mob, inside.join, effects);
                }
                Pause::Stab { events: raised } => {
                    let stabs = st.events.split_off(st.events.len() - *raised);
                    for delivery in route_stab_events(stabs, st.resume_guest, &st.guest_ids, id) {
                        match delivery {
                            StabDelivery::Host(event) => {
                                let _ = self.handle_mob_events(lp, vec![event]);
                            }
                            StabDelivery::Guest(conn, mob, event) => {
                                self.lan_guest_mob_events(lp, &mut vec![(conn, mob, event)]);
                            }
                        }
                    }
                }
            }
        }
        let whole = !matches!(paused, Pause::Breathing { .. });
        st.resume = Some(paused);
        self.refresh_turn_views(lp, key, st, whole);
    }

    /// `Pufferfish.touch` after its hurt: settle the hit, the poison and the sound, then let the brain events go on.
    fn settle_sting(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        st: &mut TurnState,
        mut sting: sunrise_sim::mobs::PufferfishReaction,
    ) {
        self.server.ordered.invalidate_all();
        self.flush_restocks(lp, st);
        self.settle_mob_pushes(lp, st.level_id);
        let before_hurt = st.events.drain(st.brain_from..sting.at).collect();
        let _ = self.handle_mob_events(lp, before_hurt);
        let target = sting.target_key();
        let fish = sting.fish_key();
        if lp
            .common
            .lv
            .bodies
            .mobs
            .get(target)
            .is_some_and(|m| sting.same_target(target, m))
        {
            if let Some(hit) = st.paused_hurt.take() {
                self.server.paused_mob_hurt.0 = Some(hit);
                if let Some((hurt_key, hurt)) = self.complete_mob_hurt(lp, target, false) {
                    sting.resolved_hit(hurt);
                    self.finish_mob_damage_at(lp, hurt_key);
                } else {
                    sting.resolved_hit(false);
                }
            } else {
                self.finish_mob_damage_at(lp, target);
            }
            self.settle_creaking_hurt(lp, sting.target);
        }
        if lp
            .common
            .lv
            .bodies
            .mobs
            .get(fish)
            .is_some_and(|m| sting.same_fish(fish, m))
        {
            if let Some(ticks) = sting.poison_ticks()
                && lp
                    .common
                    .lv
                    .bodies
                    .mobs
                    .get(target)
                    .is_some_and(|m| sting.same_target(target, m))
            {
                let source = self.entity(lp, sting.fish);
                self.add_mob_effect(
                    lp,
                    sting.target,
                    sunrise_level::effects::EffectInstance::new("poison", ticks, 0),
                    source,
                );
            }
            let lv = &lp.common.lv;
            let sound =
                mob_read(&lv.bodies.mobs, &lv.store, fish).and_then(|r| sting.sound(fish, r));
            if let Some(sound) = sound {
                let _ = self.handle_mob_events(lp, vec![sound]);
            }
            st.brain_pending = true;
        } else {
            st.events.truncate(st.brain_from);
        }
    }

    /// What follows a finished tick once its rows are home: the effects, the lid push, the death and the removal.
    fn finish_mob_outcome(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
        st: &mut TurnState,
    ) {
        let id = st.id;
        self.flush_restocks(lp, st);
        let Some(Outcome {
            kept,
            was_removed,
            removal,
            poof,
            lid_push,
            mounted,
        }) = st.outcome.take()
        else {
            return;
        };
        let had_effects = !st.pending_effects.is_empty();
        if had_effects {
            let effects = std::mem::take(&mut st.pending_effects);
            let _ = self.handle_mob_events(lp, effects);
        }
        let had_lid_push = lid_push.is_some();
        if let Some(MobEvent::LidPush {
            shulker,
            area,
            delta,
        }) = lid_push
        {
            self.server_shulker_lid_push(lp, shulker, area, delta);
        }
        let dead = {
            let lv = &lp.common.lv;
            mob_read(&lv.bodies.mobs, &lv.store, key)
                .filter(|r| !r.synced.alive() && !r.mob.removed)
                .map(|r| (r.mob.clone(), *r.base))
        }
        .filter(|_| self.server.died.insert(id));
        if had_effects || had_lid_push || dead.is_some() || !kept {
            self.server.ordered.invalidate_all();
        }
        if let Some(poof) = poof {
            self.emit_death_poofs(lp, [poof]);
        }
        let mut dead_synced = None;
        if kept {
            self.sync_and_drain_mob(lp, key);
        } else {
            let killed = mob_synced_ref(&lp.common.lv.store, key).is_some_and(|s| !s.alive());
            if dead.is_some() {
                dead_synced = lend_mob_synced(&lp.common.lv.store, key);
            }
            #[cfg_attr(not(feature = "state-digest"), allow(unused_variables))]
            if !was_removed && let Some(m) = lp.common.lv.bodies.mobs.get(key) {
                crate::game::record_departure!(
                    lp.common.lv.dim(),
                    id,
                    crate::game::native_hooks::mob_kind(m),
                    if killed {
                        Some("killed")
                    } else {
                        Some("discarded")
                    }
                );
            }
            self.server.died.remove(&id);
            self.server.last_hurt_by_player.remove(&id);
            if let Some(split) = removal {
                self.complete_mob_removal(lp, key, split);
            } else if mounted || self.has_seated_passengers(lp, id) {
                self.remove_mob_after(lp, id, false, |_, _| {});
            }
            let reason = if killed {
                sunrise_sim::store::base::RemovalReason::Killed
            } else {
                sunrise_sim::store::base::RemovalReason::Discarded
            };
            self.remove_mob_row(lp, key, reason);
        }
        if let Some((body, base)) = dead
            && let Some(synced) = dead_synced.or_else(|| lend_mob_synced(&lp.common.lv.store, key))
        {
            self.mob_die(lp, &body, &base, synced.read());
        }
        self.refresh_seen_slot(lp, key, id, kept);
    }

    fn mob_can_freeze(&self, m: &Mob) -> bool {
        if m.species() == Species::Skeleton {
            return false;
        }
        if m.species() == Species::SulfurCube && sunrise_sim::mobs::sulfur_cube::has_body(m) {
            return false;
        }
        if world_items!(self)
            .entity_type_tags
            .contains("minecraft:freeze_immune_entity_types", &m.kind.id)
        {
            return false;
        }
        let immune = world_items!(self)
            .item_tags
            .get("minecraft:freeze_immune_wearables");
        ![
            m.extra.body_id(),
            m.extra.head_id(),
            m.extra.slot_id(sunrise_items::equipment::CHEST),
            m.extra.slot_id(sunrise_items::equipment::LEGS),
            m.extra.slot_id(sunrise_items::equipment::FEET),
        ]
        .into_iter()
        .flatten()
        .any(|item| immune.is_some_and(|t| t.contains(item)))
    }

    pub(in crate::game) fn flush_mob_inside_live(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mob_id: u32,
        key: EntityKey,
        mut effects: mod_api::InsideEffects,
    ) {
        if effects.is_empty() || !lp.common.lv.bodies.mobs.contains(key) {
            return;
        }
        let mut access = GameMobInsideAccess {
            game: self,
            mob_id,
            key,
            lp: &mut *lp,
        };
        effects.apply_and_clear(&mut access);
        self.sync_and_drain_mob(lp, key);
    }
}

struct GameMobInsideAccess<'a, 'g> {
    game: &'a mut crate::game::ServerGame<'g>,
    mob_id: u32,
    key: EntityKey,
    pub lp: &'a mut crate::game::server_side::ServerTurn,
}

impl GameMobInsideAccess<'_, '_> {
    fn mob(&self) -> Option<&Mob> {
        self.lp
            .common
            .lv
            .bodies
            .mobs
            .get(self.key)
            .filter(|m| !m.removed)
    }

    fn base(&self) -> Option<&EntityBase> {
        self.mob()?;
        self.lp.common.lv.store.base(self.key)
    }

    fn mob_mut(&mut self) -> Option<&mut Mob> {
        self.lp
            .common
            .lv
            .bodies
            .mobs
            .get_mut(self.key)
            .filter(|m| !m.removed)
    }

    /// Runs `f` on the live mob through [`crate::game::ServerGame::with_mob_turn`]; nothing for a removed one.
    fn with_turn(&mut self, f: impl FnOnce(&mut MobTurn<'_>)) {
        if self.mob().is_some() {
            let _ = self.game.with_mob_turn(self.lp, self.key, f);
        }
    }

    fn set_velocity(&mut self, velocity: Vec3) -> bool {
        if self.mob().is_none() {
            return false;
        }
        let mut edit = self.game.edit_server(self.lp);
        let Some((mut actor, _)) = edit.turn_view(self.key) else {
            return false;
        };
        actor.set_velocity(velocity);
        true
    }
}

impl mod_api::InsideEntityAccess for GameMobInsideAccess<'_, '_> {
    #[inline]
    fn id(&self) -> u32 {
        self.mob_id
    }

    #[inline]
    fn kind(&self) -> &str {
        self.mob().map_or("", |m| m.kind.id.as_str())
    }

    #[inline]
    fn is_alive(&self) -> bool {
        self.mob().is_some()
            && mob_synced_ref(&self.lp.common.lv.store, self.key).is_some_and(MobSyncedRef::alive)
    }

    #[inline]
    fn position(&self) -> [f64; 3] {
        self.base().map_or([0.0; 3], |b| {
            let at = b.position();
            [at.x, at.y, at.z]
        })
    }

    #[inline]
    fn bounding_box(&self) -> [[f64; 3]; 2] {
        self.mob()
            .zip(self.base())
            .map_or([[0.0; 3]; 2], |(m, base)| {
                let b = m.bounds(base);
                let (lo, hi) = (b.min_position(), b.max_position());
                [[lo.x, lo.y, lo.z], [hi.x, hi.y, hi.z]]
            })
    }

    #[inline]
    fn delta_movement(&self) -> [f64; 3] {
        self.base()
            .map_or([0.0; 3], |b| [b.velocity.x, b.velocity.y, b.velocity.z])
    }

    #[inline]
    fn fire_ticks(&self) -> i32 {
        self.mob().map_or(0, |m| m.fire_ticks)
    }

    #[inline]
    fn is_on_fire(&self) -> bool {
        self.mob().is_some_and(Mob::is_on_fire)
    }

    #[inline]
    fn fall_distance(&self) -> f64 {
        self.mob().map_or(0.0, |m| m.fall_distance)
    }

    #[inline]
    fn block_state(&self, pos: [i32; 3]) -> Option<mod_api::BlockState> {
        use sunrise_gameplay_common::game::api_values::TryIntoApi as _;
        let level = self.game.level(&*self.lp, self.lp.common.lv.dim().id())?;
        self.game
            .level_block_state(&*self.lp, level, pos)
            .and_then(|id| id.try_into_api().ok())
    }

    #[inline]
    fn push(&mut self, delta: [f64; 3]) -> bool {
        if !delta.iter().all(|v| v.is_finite()) {
            return false;
        }
        let Some(velocity) = self.base().map(|b| b.velocity) else {
            return false;
        };
        self.set_velocity(velocity.add_vector(Vec3::new(delta[0], delta[1], delta[2])))
    }

    #[inline]
    fn set_delta_movement(&mut self, velocity: [f64; 3]) -> bool {
        if !velocity.iter().all(|v| v.is_finite()) {
            return false;
        }
        self.set_velocity(Vec3::new(velocity[0], velocity[1], velocity[2]))
    }

    #[inline]
    fn make_stuck_in_block(&mut self, speed_multiplier: [f64; 3]) -> bool {
        if !speed_multiplier.iter().all(|v| v.is_finite()) {
            return false;
        }
        let Some(m) = self.mob_mut() else {
            return false;
        };
        m.fall_distance = 0.0;
        m.stuck_multiplier = Vec3::new(
            speed_multiplier[0],
            speed_multiplier[1],
            speed_multiplier[2],
        );
        true
    }

    #[inline]
    fn reset_fall_distance(&mut self) {
        if let Some(m) = self.mob_mut() {
            m.fall_distance = 0.0;
        }
    }

    #[inline]
    fn set_remaining_fire_ticks(&mut self, ticks: i32) {
        if let Some(m) = self.mob_mut() {
            m.fire_ticks = ticks;
        } else {
            return;
        }
        if let Some((mut actor, _)) = self.game.edit_server(self.lp).turn_view(self.key) {
            actor.set_fire_ticks(ticks);
        }
    }

    #[inline]
    fn add_effect(&mut self, effect: mod_api::EffectKey, duration: i32, amplifier: u8) -> bool {
        let Some(def) = mod_api::__private::effect_index(effect)
            .and_then(sunrise_game_data::potions::effect_by_index)
        else {
            return false;
        };
        let instance =
            sunrise_level::effects::EffectInstance::from_def(def, duration, i32::from(amplifier));
        self.game
            .add_mob_effect(self.lp, self.mob_id, instance, None)
    }

    #[inline]
    fn hurt_with_source(
        &mut self,
        damage_type: &str,
        amount: f32,
        direct: Option<mod_api::EntityRef>,
        causing: Option<mod_api::EntityRef>,
    ) -> bool {
        if self.mob().is_none() {
            return false;
        }
        let Some(at) = self.base().map(|b| b.position()) else {
            return false;
        };
        let subject_pos = [at.x, at.y, at.z];
        let Some((direct, causing, from)) = self.game.resolve_inside_damage_sources(
            self.lp,
            self.mob_id,
            crate::game::commands::Target::Mob(self.mob_id),
            subject_pos,
            direct,
            causing,
        ) else {
            return false;
        };
        self.game.hurt_target(
            self.lp,
            crate::game::commands::Target::Mob(self.mob_id),
            amount,
            damage_type,
            direct,
            causing,
            from,
        )
    }

    #[inline]
    fn set_block(&mut self, pos: [i32; 3], state: mod_api::BlockState) -> bool {
        use sunrise_gameplay_common::game::api_values::TryIntoEngine as _;
        let Some(level) = self.game.level(&*self.lp, self.lp.common.lv.dim().id()) else {
            return false;
        };
        let Ok(id) = state.try_into_engine(&*self.game) else {
            return false;
        };
        let flags = mod_api::BlockUpdateFlags::NEIGHBORS | mod_api::BlockUpdateFlags::CLIENTS;
        self.game
            .level_set_block(&mut *self.lp, level, pos, id, flags)
            .unwrap_or(false)
    }

    #[inline]
    fn destroy_block(&mut self, pos: [i32; 3], drop: bool) -> bool {
        let Some(level) = self.game.level(&*self.lp, self.lp.common.lv.dim().id()) else {
            return false;
        };
        self.game
            .level_destroy_block(self.lp, level, pos, drop, None, None, false)
            .is_some()
    }

    #[inline]
    fn apply_effect(&mut self, effect: mod_api::InsideEffect) {
        match effect {
            mod_api::InsideEffect::Freeze => {
                let can_freeze = self.mob().is_some_and(|m| self.game.mob_can_freeze(m));
                self.with_turn(|t| {
                    t.mob.in_powder_snow = true;
                    if can_freeze {
                        t.synced.set_ticks_frozen(
                            (t.synced.ticks_frozen() + 1)
                                .min(sunrise_sim::motion::PlayerMotion::TICKS_REQUIRED_TO_FREEZE),
                        );
                    }
                });
            }
            mod_api::InsideEffect::ClearFreeze => {
                self.with_turn(|t| t.synced.set_ticks_frozen(0));
            }
            mod_api::InsideEffect::FireIgnite => {
                self.with_turn(|t| t.mob.fire_ignite_contact(t.synced));
            }
            mod_api::InsideEffect::LavaIgnite => {
                self.with_turn(|t| {
                    if !t.mob.fire_immune() {
                        t.mob.ignite_for_ticks(t.synced, 300);
                    }
                });
            }
            mod_api::InsideEffect::Extinguish => {
                let Some(m) = self.mob_mut() else {
                    return;
                };
                let ticks = m.fire_ticks.min(0);
                m.fire_ticks = ticks;
                if let Some((mut actor, _)) = self.game.edit_server(self.lp).turn_view(self.key) {
                    actor.set_fire_ticks(ticks);
                }
            }
        }
    }

    #[inline]
    fn apply_builtin(&mut self, action: mod_api::__private::BuiltinInsideAction) {
        match action {
            mod_api::__private::BuiltinInsideAction::PowderSnowMelt(pos) => {
                if self.mob().is_some_and(Mob::is_on_fire)
                    && self.game.can_entity_grief(&*self.lp, Some(self.mob_id))
                    && let Some(level) = self.game.level(&*self.lp, self.lp.common.lv.dim().id())
                {
                    let _ = self
                        .game
                        .level_destroy_block(self.lp, level, pos, false, None, None, false);
                }
            }
            mod_api::__private::BuiltinInsideAction::LayeredCauldronExtinguish { pos, state } => {
                if self.mob().is_some_and(Mob::is_on_fire) {
                    let [x, y, z] = pos;
                    self.game.cauldron_extinguish_at(
                        self.lp,
                        sunrise_core::position::BlockPos::new(x, y, z),
                        sunrise_world::registry::BlockStateId(state),
                    );
                }
            }
            mod_api::__private::BuiltinInsideAction::FireHurt(damage) => {
                self.hurt_with_source("minecraft:in_fire", damage, None, None);
            }
            mod_api::__private::BuiltinInsideAction::LavaHurt => {
                if self.mob().is_some_and(|m| !m.fire_immune())
                    && self.hurt_with_source("minecraft:lava", 4.0, None, None)
                    && let Some(at) = self.base().map(|b| b.position().components())
                    && !mob_synced_ref(&self.lp.common.lv.store, self.key)
                        .is_some_and(MobSyncedRef::silent)
                    && let Some(random) = self.lp.common.lv.store.random_mut(self.key)
                {
                    let pitch = 2.0 + random.next_float() * 0.4;
                    let state = (random.state(), random.cached_gaussian());
                    if let Some(m) = self.lp.common.lv.bodies.mobs.get_mut(self.key) {
                        m.random = sunrise_core::random::LegacyRandom::from(state);
                    }
                    self.game
                        .server_play_sound("minecraft:entity.generic.burn", at, 0.4, pitch);
                }
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static BORROWED_MOB_YIELDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod guest_slot_tests {
    use super::{guest_slot_index, refresh_guest_slot_index};

    #[test]
    fn guest_slot_index_matches_rebuild_after_view_list_changes() {
        let initial = [(11, 1), (12, 2), (13, 3)];
        let mut previous = initial.as_slice();
        let mut slots = guest_slot_index(previous);
        for current in [
            &[(11, 4), (12, 5), (13, 6)][..],
            &[(13, 6), (11, 4), (12, 5)],
            &[(13, 6), (11, 4)],
            &[(13, 6), (11, 4), (14, 7)],
            &[(13, 6), (11, 4), (11, 5)],
            &[],
        ] {
            refresh_guest_slot_index(&mut slots, previous, current);
            assert_eq!(slots, guest_slot_index(current));
            previous = current;
        }
    }
}

#[cfg(test)]
mod turn_tests {
    use super::*;
    use crate::game::native_entity_refs::tests::with_resident_game;
    use crate::game::server_side::lan::tests::put_mob_key;
    use mod_api::__private::entity_types as vt;
    use mod_api::EntityTypeKey;
    use sunrise_sim::mobs::{Species, cube, phantom, sensor_scan_tests, sniffer};
    use sunrise_sim::store::classes_generated::MobC;

    fn put_as(
        game: &mut crate::game::ServerGame<'_>,
        lp: &mut crate::game::server_side::ServerTurn,
        id: u32,
        species: Species,
        type_key: EntityTypeKey,
    ) -> EntityKey {
        let mut mob = Mob::new(sensor_scan_tests::kind(), 0.0);
        let kind = std::sync::Arc::make_mut(&mut mob.kind);
        kind.species = species;
        kind.type_key = type_key;
        put_mob_key(game, lp, id, type_key, Vec3::new(0.5, 64.0, 0.5), mob)
    }

    fn settle(lp: &mut crate::game::server_side::ServerTurn, key: EntityKey) {
        let rest = lp.common.lv.store.level_at_rest().expect("no open edit");
        lp.common
            .lv
            .store
            .clear_synced_dirty_at_rest(ServerOccupant::Entity(key), &rest);
    }

    fn dirty_slots(lp: &crate::game::server_side::ServerTurn, key: EntityKey) -> Vec<u8> {
        let mut entries = Vec::new();
        sunrise_sim::lan::track::pack_entity_dirty(&lp.common.lv.store, key, &mut entries);
        entries.iter().map(|e| e.index).collect()
    }

    fn box_size(lp: &crate::game::server_side::ServerTurn, key: EntityKey) -> (f64, f64) {
        let size = lp
            .common
            .lv
            .store
            .bounds(key)
            .expect("the mob is live")
            .size();
        (size.x, size.y)
    }

    fn assert_box(lp: &crate::game::server_side::ServerTurn, key: EntityKey, want: (f64, f64)) {
        let (width, height) = box_size(lp, key);
        assert!(
            (width - want.0).abs() < 1e-5 && (height - want.1).abs() < 1e-5,
            "box {width} x {height}, want {} x {}",
            want.0,
            want.1
        );
    }

    #[test]
    #[ignore = "daily"]
    fn a_synced_write_outside_a_turn_reaches_the_wire_without_a_tick() {
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let key = put_as(game, lp, 1, Species::Cow, vt::COW);
                settle(lp, key);
                assert_eq!(dirty_slots(lp, key), Vec::<u8>::new());
                game.with_mob_synced(lp, key, |work| work.set_no_ai(true))
                    .expect("the mob is live");
                assert!(mob_synced_ref(&lp.common.lv.store, key).is_some_and(|s| s.no_ai()));
                assert!(dirty_slots(lp, key).contains(&MobC::DATA_MOB_FLAGS_ID.index()));
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_size_change_inside_a_turn_moves_the_box_when_the_turn_returns() {
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let slime = put_as(game, lp, 1, Species::Slime, vt::SLIME);
                game.with_mob_turn(lp, slime, |t| cube::set_size(t.mob, t.synced, 4))
                    .expect("the slime is live");
                assert_box(lp, slime, (2.08, 2.08));
                assert_eq!(
                    lp.common
                        .lv
                        .store
                        .body(slime)
                        .and_then(|body| body.mob_species())
                        .and_then(|species| species.cube_size()),
                    Some(4)
                );

                let phantom_key = put_as(game, lp, 2, Species::Phantom, vt::PHANTOM);
                game.with_mob_turn(lp, phantom_key, |t| phantom::set_size(t.mob, 3))
                    .expect("the phantom is live");
                assert_box(lp, phantom_key, (0.9 * 1.45, 0.5 * 1.45));

                let sniffer_key = put_as(game, lp, 3, Species::Sniffer, vt::SNIFFER);
                let (width, height) = box_size(lp, sniffer_key);
                game.with_mob_turn(lp, sniffer_key, |t| {
                    sniffer::set_state(t.mob, sniffer::DIGGING)
                })
                .expect("the sniffer is live");
                assert_box(lp, sniffer_key, (width, height - 0.4));
            });
        });
    }

    #[test]
    #[ignore = "daily"]
    fn a_despawned_mob_is_gone_from_both_spatial_reads_in_the_same_walk() {
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                let gone = put_as(game, lp, 1, Species::Cow, vt::COW);
                put_as(game, lp, 2, Species::Sheep, vt::SHEEP);
                game.ensure_seen_cache(lp, 2);
                assert_eq!(game.common.creatures.seen_buf.len(), 2);

                game.remove_mob_row(lp, gone, sunrise_sim::store::base::RemovalReason::Discarded);
                game.mark_seen_removed(1);
                game.ensure_seen_cache(lp, 2);

                let creatures = &game.common.creatures;
                let area = creatures.seen_buf[0]
                    .bounds
                    .inflate(Vec3::new(4.0, 4.0, 4.0));
                let mut near = Vec::new();
                let indexed = creatures.seen_grid.candidates(area, &mut near);
                assert!(indexed, "the grid answers a small area");
                let ids: Vec<u32> = near
                    .iter()
                    .map(|&i| creatures.seen_buf[i as usize].id)
                    .collect();
                assert_eq!(ids, [2], "indexed read");
                let all: Vec<u32> = creatures.seen_buf.iter().map(|s| s.id).collect();
                assert_eq!(all, [2], "scan-all read");
                assert!(!creatures.seen_index.contains_key(&1));
                assert_eq!(creatures.seen_index.get(&2), Some(&0));
            });
        });
    }
}

#[cfg(test)]
#[path = "stab_pause_tests.rs"]
mod stab_pause_tests;
