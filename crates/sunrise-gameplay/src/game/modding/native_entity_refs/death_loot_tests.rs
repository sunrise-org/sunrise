use crate::game::native_entity_refs::tests::{
    bind_local_player, run_fresh_cases, with_resident_game,
};
use crate::game::server_side::ride_transitions::RideCause;
use crate::game::{
    ServerGame,
    server_side::{ServerTurn, loot_facts::OffWorldMob},
};
use mod_api::{
    DeathLootError, EnchantedEntityLootEvent, EntityId, EntityPart, EntityRef, Hooks, Identifier,
    Incarnation, LivingRef, LootDamageSource, ModEntry, RegisterBehaviorsEvent, RegisterGoalsEvent,
    Registrar, RegistrationContext, ServerHost,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use sunrise_core::{
    geometry::Vec3,
    random::{LegacyRandom, LevelRandom, RandomSource as _},
};
use sunrise_gameplay_common::game::{
    SideGame as _, commands_common::entity_id_of,
    native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _,
    native_server::NativeServerGameExt1 as _,
};
use sunrise_items::items::ItemStack;
use sunrise_sim::{
    mobs::{Mob, MobSyncedWork, mob_synced_ref},
    motion::PlayerMotion,
    store::{
        base::{DEFAULT_MAX_AIR, EntityBase},
        cold::ColdBase,
        key::EntityKey,
    },
};

fn admit(
    game: &mut ServerGame<'_>,
    lp: &mut ServerTurn,
    id: u32,
    mob: Mob,
    position: Vec3,
) -> EntityKey {
    let base = EntityBase::new(
        EntityId::new(id).unwrap(),
        mob.kind.type_key,
        [0, 0, 0, id as i32],
        position,
        DEFAULT_MAX_AIR,
    );
    game.admit_new_mob(lp, base, ColdBase::new(), mob)
}

#[test]
#[ignore = "daily"]
fn rolls_live_death_context_without_dropping() {
    if run_fresh_cases(
        concat!(
            module_path!(),
            "::rolls_live_death_context_without_dropping"
        )
        .split_once("::")
        .unwrap()
        .1,
        "SUNRISE_ROLL_DEATH_LOOT_CHILD",
        &["entity_context"],
    ) {
        return;
    }
    with_resident_game(|game| {
        game.server.serving = Some(crate::game::server_side::integrated::Serving::fixture(0));
        game.with_turn(|game, lp| {
            let files: [(String, Vec<Vec<u8>>); 3] = [
                ("loot_table/test:death_preview".into(), vec![br#"{
                "type":"minecraft:entity","pools":[
                  {"rolls":1,"condition":{"type":"minecraft:entity_properties","entity":"this",
                      "predicate":{"minecraft:entity_type":"minecraft:pig"}},
                   "entries":[{"type":"minecraft:item","name":"minecraft:leather"}]},
                  {"rolls":1,"condition":{"type":"minecraft:killed_by_player"},
                   "entries":[{"type":"minecraft:item","name":"minecraft:emerald"}]},
                  {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:iron_ingot",
                      "modifier":{"type":"minecraft:enchanted_count_increase","enchantment":"minecraft:looting","count":1}}]},
                  {"rolls":1,"condition":{"type":"minecraft:damage_source_properties","predicate":{
                      "tags":[{"id":"minecraft:mob_attack","expected":true}],"is_direct":false,
                      "source_entity":{"minecraft:entity_type":"minecraft:zombie"},
                      "direct_entity":{"minecraft:entity_type":"minecraft:zombie"}}},
                   "entries":[{"type":"minecraft:item","name":"minecraft:paper"}]},
                  {"rolls":0,"bonus_rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:gold_ingot"}]}
                ]}"#.to_vec()]),
                ("loot_table/test:seeded".into(), vec![br#"{
                "type":"minecraft:entity","random_sequence":"test:seeded","pools":[
                  {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:diamond",
                      "modifier":{"type":"minecraft:set_count","count":{"type":"minecraft:uniform","min":1,"max":4}}}]}
                ]}"#.to_vec()]),
                ("loot_table/test:ridden".into(), vec![br#"{
                "type":"minecraft:entity","pools":[
                  {"rolls":1,"condition":{"type":"minecraft:entity_properties","entity":"this",
                      "predicate":{"minecraft:vehicle":{"minecraft:entity_type":"minecraft:zombie"}}},
                   "entries":[{"type":"minecraft:item","name":"minecraft:saddle"}]}
                ]}"#.to_vec()]),
            ];
            game.install_test_loot_overlay(&files).unwrap();
            let console_body = Box::new(PlayerMotion::new(game.motion, Vec3::ZERO));
            game.with_console_body(lp, console_body, |game, lp| {
                bind_local_player(game, lp, 11, 123);
                let credited = game.player(lp, 123).unwrap();
                let player_entity = game.entity(lp, 11).unwrap();
                assert!(game.living_set_attribute_base(
                    lp,
                    LivingRef::new(player_entity),
                    "minecraft:luck",
                    2.0
                ));

                let pig = game.res.mob_types().get("minecraft:pig").unwrap().clone();
                let zombie = game
                    .res
                    .mob_types()
                    .get("minecraft:zombie")
                    .unwrap()
                    .clone();
                let mut victim = Mob::new(pig, 0.0);
                victim.extra.death_loot_table = Some("test:death_preview".into());
                victim.extra.death_table_seed = 1;
                let health = MobSyncedWork::for_mob(&victim, None).health();
                let mut killer = Mob::new(zombie.clone(), 0.0);
                let mut sword = ItemStack::new("minecraft:iron_sword", 1);
                sword.enchant("minecraft:looting", 3);
                killer.set_equipment_stack(0, Some(sword));
                let victim_key = admit(game, lp, 12, victim, Vec3::new(8.0, 64.0, 8.0));
                admit(game, lp, 13, killer, Vec3::ZERO);
                admit(game, lp, 14, Mob::new(zombie, 0.0), Vec3::ZERO);
                game.server.next_entity = game.server.next_entity.max(14);
                let victim = game.entity(lp, 12).unwrap();
                let killer = game.entity(lp, 13).unwrap();
                let direct = game.entity(lp, 14).unwrap();
                let mob_attack = Identifier::parse("minecraft:mob_attack").unwrap();
                let source = LootDamageSource::new(&mob_attack, Some(killer), Some(direct));
                let seeded = Identifier::parse("test:seeded").unwrap();
                let mut roll = |table, source, credited| {
                    let stacks = victim
                        .roll_death_loot(&mut game.at(lp), table, source, credited)
                        .unwrap();
                    stacks
                        .iter()
                        .map(|stack| {
                            (
                                mod_api::__private::item_key_id(stack.item()).unwrap(),
                                stack.count(),
                            )
                        })
                        .collect::<Vec<_>>()
                };
                assert_eq!(
                    roll(None, source, None),
                    [
                        ("minecraft:leather", 1),
                        ("minecraft:iron_ingot", 4),
                        ("minecraft:paper", 1),
                    ]
                );
                assert_eq!(
                    roll(None, source, Some(credited)),
                    [
                        ("minecraft:leather", 1),
                        ("minecraft:emerald", 1),
                        ("minecraft:iron_ingot", 4),
                        ("minecraft:paper", 1),
                        ("minecraft:gold_ingot", 1),
                        ("minecraft:gold_ingot", 1),
                    ]
                );
                assert_eq!(
                    roll(None, LootDamageSource::new(&mob_attack, None, None), None),
                    [("minecraft:leather", 1), ("minecraft:iron_ingot", 1),]
                );
                assert_eq!(
                    roll(Some(&seeded), source, None),
                    [("minecraft:diamond", 3)]
                );
                assert_eq!(
                    roll(Some(&seeded), source, None),
                    [("minecraft:diamond", 3)]
                );
                // The victim's vehicle is read as at its death.
                let ridden = Identifier::parse("test:ridden").unwrap();
                let saddles = |game: &mut ServerGame<'_>, lp: &mut ServerTurn| {
                    victim
                        .roll_death_loot(&mut game.at(lp), Some(&ridden), source, None)
                        .unwrap()
                        .iter()
                        .map(|stack| mod_api::__private::item_key_id(stack.item()).unwrap())
                        .collect::<Vec<_>>()
                };
                assert!(saddles(game, lp).is_empty());
                assert!(game.mount_with_cause(lp, 12, 14, RideCause::Load));
                assert_eq!(saddles(game, lp), ["minecraft:saddle"]);
                assert!(game.entity_stop_riding(lp, victim));
                assert!(lp.common.lv.bodies.items.is_empty());
                assert!(lp.common.lv.bodies.orbs.is_empty());
                assert_eq!(
                    mob_synced_ref(&lp.common.lv.store, victim_key).unwrap().health(),
                    health
                );

                game.spawn_item(
                    lp,
                    ItemStack::new("minecraft:stick", 1),
                    [8.0, 64.0, 8.0],
                    [0.0; 3],
                    0,
                );
                let (item_key, _) = lp.common.lv.bodies.items.iter().next().unwrap();
                let item_id = entity_id_of(&lp.common.lv.store, item_key).unwrap();
                let item = game.entity(lp, item_id).unwrap();
                lp.common.lv.bodies.mobs.get_mut(victim_key).unwrap().extra.death_table_seed = 0;
                *lp.common.lv.world.random.get_mut() = LevelRandom::for_level(LegacyRandom::new(741));
                let expected_next = lp.common.lv.world.random.get().clone().next_long();
                let unknown_type = Identifier::parse("test:no_damage_type").unwrap();
                let unknown_table = Identifier::parse("test:no_table").unwrap();
                let stale = EntityRef::new(
                    victim.epoch(),
                    EntityId::new(9999).unwrap(),
                    Incarnation::ENTITY,
                );
                assert_eq!(
                    stale.roll_death_loot(&mut game.at(lp), None, source, None),
                    Err(DeathLootError::StaleEntity)
                );
                assert_eq!(
                    item.roll_death_loot(&mut game.at(lp), None, source, None),
                    Err(DeathLootError::NotLiving)
                );
                assert_eq!(
                    victim.roll_death_loot(
                        &mut game.at(lp),
                        None,
                        LootDamageSource::new(&unknown_type, None, None),
                        None
                    ),
                    Err(DeathLootError::UnknownDamageType)
                );
                assert_eq!(
                    victim.roll_death_loot(
                        &mut game.at(lp),
                        Some(&unknown_table),
                        source,
                        None
                    ),
                    Err(DeathLootError::UnknownTable)
                );
                assert_eq!(lp.common.lv.world.random.get_mut().next_long(), expected_next);

                game.options.execution_role =
                    sunrise_gameplay_common::game::execution_role::ExecutionRole::Client;
                assert_eq!(
                    victim.roll_death_loot(&mut game.at(lp), None, source, None),
                    Err(DeathLootError::Unavailable)
                );
            })
        });
    });
}

/// The item ids and counts of a roll, in its order.
fn named(stacks: Vec<mod_api::ItemStack>) -> Vec<(String, u32)> {
    stacks
        .iter()
        .map(|stack| {
            let id = mod_api::__private::item_key_id(stack.item()).unwrap();
            (id.to_string(), stack.count())
        })
        .collect()
}

fn items(expected: &[(&str, u32)]) -> Vec<(String, u32)> {
    expected
        .iter()
        .map(|(id, count)| ((*id).to_owned(), *count))
        .collect()
}

const FARM: &[u8] = br#"{
    "type":"minecraft:entity","pools":[
      {"rolls":1,"condition":{"type":"minecraft:entity_properties","entity":"this",
          "predicate":{"minecraft:entity_type":"minecraft:pig"}},
       "entries":[{"type":"minecraft:item","name":"minecraft:leather"}]},
      {"rolls":1,"condition":{"type":"minecraft:entity_properties","entity":"this",
          "predicate":{"minecraft:nbt":"{Health:10.0f}"}},
       "entries":[{"type":"minecraft:item","name":"minecraft:bone"}]},
      {"rolls":1,"condition":{"type":"minecraft:entity_properties","entity":"this",
          "predicate":{"minecraft:vehicle":{}}},
       "entries":[{"type":"minecraft:item","name":"minecraft:saddle"}]},
      {"rolls":1,"condition":{"type":"minecraft:killed_by_player"},
       "entries":[{"type":"minecraft:item","name":"minecraft:emerald"}]},
      {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:iron_ingot",
          "modifier":{"type":"minecraft:enchanted_count_increase","enchantment":"minecraft:looting","count":1}}]},
      {"rolls":1,"condition":{"type":"minecraft:damage_source_properties","predicate":{
          "tags":[{"id":"minecraft:mob_attack","expected":true}],
          "source_entity":{"minecraft:entity_type":"minecraft:zombie"}}},
       "entries":[{"type":"minecraft:item","name":"minecraft:paper"}]}
    ]}"#;

#[test]
#[ignore = "daily"]
fn rolls_a_kind_that_is_never_spawned() {
    if run_fresh_cases(
        concat!(module_path!(), "::rolls_a_kind_that_is_never_spawned")
            .split_once("::")
            .unwrap()
            .1,
        "SUNRISE_ROLL_ENTITY_LOOT_CHILD",
        &["kind_context"],
    ) {
        return;
    }
    with_resident_game(|game| {
        game.server.serving = Some(crate::game::server_side::integrated::Serving::fixture(0));
        game.with_turn(|game, lp| {
            let files: [(String, Vec<Vec<u8>>); 2] = [
                ("loot_table/test:farm".into(), vec![FARM.to_vec()]),
                ("loot_table/test:random".into(), vec![br#"{
                "type":"minecraft:entity","pools":[
                  {"rolls":1,"entries":[{"type":"minecraft:item","name":"minecraft:diamond",
                      "modifier":{"type":"minecraft:set_count","count":{"type":"minecraft:uniform","min":1,"max":60}}}]}
                ]}"#.to_vec()]),
            ];
            game.install_test_loot_overlay(&files).unwrap();
            let console_body = Box::new(PlayerMotion::new(game.motion, Vec3::ZERO));
            game.with_console_body(lp, console_body, |game, lp| {
                bind_local_player(game, lp, 11, 123);
                let credited = game.player(lp, 123).unwrap();
                let kind = |game: &ServerGame<'_>, id: &str| game.res.mob_types()[id].clone();
                let mut killer = Mob::new(kind(game, "minecraft:zombie"), 0.0);
                let mut sword = ItemStack::new("minecraft:iron_sword", 1);
                sword.enchant("minecraft:looting", 3);
                killer.set_equipment_stack(0, Some(sword));
                let live = Mob::new(kind(game, "minecraft:pig"), 0.0);
                admit(game, lp, 13, killer, Vec3::ZERO);
                admit(game, lp, 14, live, Vec3::new(8.5, 64.0, 8.5));
                game.server.next_entity = game.server.next_entity.max(14);
                let killer = game.entity(lp, 13).unwrap();
                let live = game.entity(lp, 14).unwrap();
                let level = game.level(lp, "minecraft:overworld").unwrap();
                let id = |id: &str| Identifier::parse(id).unwrap();
                let [pig, cow, sheep] = ["pig", "cow", "sheep"].map(id);
                let [farm, random] = ["test:farm", "test:random"].map(id);
                let mob_attack = id("minecraft:mob_attack");
                let by_zombie = LootDamageSource::new(&mob_attack, Some(killer), Some(killer));
                let unarmed = LootDamageSource::new(&mob_attack, None, None);
                let at = [8.5, 64.0, 8.5];
                let next_entity = game.server.next_entity;
                let mobs = lp.common.lv.bodies.mobs.iter().count();

                let mut roll = |kind, source, credited| {
                    level
                        .roll_entity_loot(&mut game.at(lp), kind, Some(&farm), at, source, credited)
                        .map(named)
                        .unwrap()
                };
                assert_eq!(
                    roll(&pig, unarmed, None),
                    items(&[
                        ("minecraft:leather", 1),
                        ("minecraft:bone", 1),
                        ("minecraft:iron_ingot", 1),
                    ])
                );
                assert_eq!(
                    roll(&pig, by_zombie, Some(credited)),
                    items(&[
                        ("minecraft:leather", 1),
                        ("minecraft:bone", 1),
                        ("minecraft:emerald", 1),
                        ("minecraft:iron_ingot", 4),
                        ("minecraft:paper", 1),
                    ])
                );
                assert_eq!(
                    roll(&sheep, unarmed, None),
                    items(&[("minecraft:iron_ingot", 1)])
                );
                // With no table named, the kind's own: a sheep's, for the white one it starts as.
                let own = level
                    .roll_entity_loot(&mut game.at(lp), &sheep, None, at, unarmed, None)
                    .map(named)
                    .unwrap();
                assert!(own.contains(&("minecraft:white_wool".to_owned(), 1)), "{own:?}");

                // It draws from the level random exactly what a live entity's roll does.
                let seeded = |game: &mut ServerGame<'_>, lp: &mut ServerTurn, live_roll: bool| {
                    *lp.common.lv.world.random.get_mut() =
                        LevelRandom::for_level(LegacyRandom::new(741));
                    let host = &mut game.at(lp);
                    let stacks = if live_roll {
                        live.roll_death_loot(host, Some(&random), unarmed, None)
                    } else {
                        level.roll_entity_loot(host, &cow, Some(&random), at, unarmed, None)
                    };
                    let next = lp.common.lv.world.random.get_mut().next_long();
                    (named(stacks.unwrap()), next)
                };
                assert_eq!(seeded(game, lp, false), seeded(game, lp, true));

                assert_eq!(game.server.next_entity, next_entity);
                assert_eq!(lp.common.lv.bodies.mobs.iter().count(), mobs);
                assert!(lp.common.lv.bodies.items.is_empty());
                assert!(lp.common.lv.bodies.orbs.is_empty());

                *lp.common.lv.world.random.get_mut() =
                    LevelRandom::for_level(LegacyRandom::new(741));
                let expected_next = lp.common.lv.world.random.get().clone().next_long();
                let unknown_type = id("test:no_damage_type");
                let unknown_table = id("test:no_table");
                let stale = EntityRef::new(
                    killer.epoch(),
                    EntityId::new(9999).unwrap(),
                    Incarnation::ENTITY,
                );
                let mut refused = |kind: &str, table, source| {
                    level
                        .roll_entity_loot(&mut game.at(lp), &id(kind), table, at, source, None)
                        .unwrap_err()
                };
                for kind in ["stick", "player", "armor_stand", "ender_dragon"] {
                    let error = refused(kind, Some(&farm), unarmed);
                    assert_eq!(error, DeathLootError::UnknownKind, "{kind}");
                }
                assert_eq!(
                    refused("pig", Some(&unknown_table), unarmed),
                    DeathLootError::UnknownTable
                );
                assert_eq!(
                    refused("pig", None, LootDamageSource::new(&unknown_type, None, None)),
                    DeathLootError::UnknownDamageType
                );
                assert_eq!(
                    refused("pig", None, LootDamageSource::new(&mob_attack, Some(stale), None)),
                    DeathLootError::StaleEntity
                );
                assert_eq!(
                    lp.common.lv.world.random.get_mut().next_long(),
                    expected_next
                );

                game.options.execution_role =
                    sunrise_gameplay_common::game::execution_role::ExecutionRole::Client;
                assert_eq!(
                    level.roll_entity_loot(&mut game.at(lp), &pig, None, at, unarmed, None),
                    Err(DeathLootError::Unavailable)
                );
            })
        });
    });
}

/// Counts everything a mod could be asked about a mob or its loot.
#[derive(Clone, Default)]
struct Asked(Arc<AtomicUsize>);

#[mod_api::sunrise_part]
impl EntityPart for Asked {
    fn register_goals(&self, _: &mut dyn ServerHost, _: &mut RegisterGoalsEvent<'_, '_>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
    fn register_behaviors(&self, _: &mut dyn ServerHost, _: &mut RegisterBehaviorsEvent<'_, '_>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[mod_api::__subscriptions]
impl Hooks for Asked {
    fn register(&self, r: &mut dyn Registrar, _: &RegistrationContext) {
        r.entity_part("minecraft:zombie", self.clone());
    }
    fn enchanted_entity_loot(&self, _: &mut dyn ServerHost, _: &mut EnchantedEntityLootEvent<'_>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
#[ignore = "daily"]
fn a_kind_with_subscribed_parts_rolls_without_asking_them() {
    if run_fresh_cases(
        concat!(
            module_path!(),
            "::a_kind_with_subscribed_parts_rolls_without_asking_them"
        )
        .split_once("::")
        .unwrap()
        .1,
        "SUNRISE_ROLL_ENTITY_LOOT_PARTS_CHILD",
        &["subscribed_parts"],
    ) {
        return;
    }
    let asked = Asked::default();
    let entries = || vec![ModEntry::new("asked", Box::new(asked.clone()))];
    mod_platform::testing::with_mods(entries().into(), || {
        sunrise_gameplay_common::game::api_values::install_parts(&entries()).unwrap();
        with_resident_game(|game| {
            game.server.serving = Some(crate::game::server_side::integrated::Serving::fixture(0));
            game.with_turn(|game, lp| {
                let files: [(String, Vec<Vec<u8>>); 1] =
                    [("loot_table/test:farm".into(), vec![FARM.to_vec()])];
                game.install_test_loot_overlay(&files).unwrap();
                let kind = game.res.mob_types()["minecraft:zombie"].clone();
                let mut spawned = Mob::new(kind.clone(), 0.0);
                assert!(
                    spawned.has_pending_mod_parts(),
                    "the zombie's parts are subscribed"
                );
                let off_world = OffWorldMob::new(kind, Vec3::ZERO, game.world_variants());
                assert!(!off_world.mob().has_pending_mod_parts());

                let level = game.level(lp, "minecraft:overworld").unwrap();
                let [zombie, farm, mob_attack] =
                    ["zombie", "test:farm", "mob_attack"].map(|id| Identifier::parse(id).unwrap());
                let source = LootDamageSource::new(&mob_attack, None, None);
                let stacks = level
                    .roll_entity_loot(
                        &mut game.at(lp),
                        &zombie,
                        Some(&farm),
                        [8.5, 64.0, 8.5],
                        source,
                        None,
                    )
                    .unwrap();
                assert_eq!(named(stacks), items(&[("minecraft:iron_ingot", 1)]));
                assert_eq!(asked.0.load(Ordering::Relaxed), 0);
                game.flush_unjoined_mob_parts(lp, 201, &mut spawned);
                assert_eq!(
                    asked.0.load(Ordering::Relaxed),
                    2,
                    "a spawned one asks both"
                );
            });
        });
    });
}
