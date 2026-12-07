//! A content mod's arrow type (the `minecraft:arrow` template) through the game's own entry
//! points: a player's bow and crossbow and a dispenser shoot it from its item, `/summon`
//! makes it, it flies and hits with its own base damage, saves and loads with its chunk
//! under its id, `/data` keeps its type, a player picks it up as its item, a skeleton's bow
//! and a pillager's crossbow shoot it through the mob tick's output, and a client spawns it.
//! Each test runs in its own process: the arrow types are registered once per process.
use crate::game::creatures::loaded_arrow_shot_tests::with_game;
use std::collections::{HashMap, HashSet};
use sunrise_core::{geometry::Vec3, nbt::Tag, position::BlockPos};
use sunrise_gameplay::game::ServerGame;
use sunrise_gameplay_common::game::commands_common::Target;
use sunrise_gameplay_common::game::creatures::{MobEvent, MobOutputBatch, NormalMobActions};
use sunrise_items::items::ItemStack;
use sunrise_sim::{
    entities::arrows::Pickup,
    mobs::Who,
    projectiles::{Projectile, ProjectileKind},
};

const PREFIX: &str = "cut_layout::game::creatures::mod_arrow_tests::";
/// The skeleton and pillager [`with_game`]'s world has none of: summoned by these UUIDs.
const SKELETON: [i32; 4] = [114, 0, 0, 50];
const PILLAGER: [i32; 4] = [114, 0, 0, 51];

/// Registers the arrow type `ruby:dart` shot as `ammo` (base damage 3.5), with the arrow's
/// tracking: once per process, so only in a test's own process.
fn register_dart(ammo: &str) {
    assert!(sunrise_sim::projectiles::register_arrow_types([(
        "ruby:dart".into(),
        ammo.into(),
        3.5
    )]));
    assert!(sunrise_sim::lan::tracking::register_templates([(
        "ruby:dart".into(),
        "minecraft:arrow".into()
    )]));
}

/// `#minecraft:arrows` as vanilla's three arrows and `ammo`.
fn tag_ammo(game: &mut ServerGame<'_>, ammo: &str) {
    let arrows = [
        "minecraft:arrow",
        "minecraft:spectral_arrow",
        "minecraft:tipped_arrow",
        ammo,
    ]
    .map(str::to_owned)
    .to_vec();
    let items = game.common.res.items().with_tags(
        None,
        Some(HashMap::from([("minecraft:arrows".to_owned(), arrows)])),
    );
    game.server_items = Some(std::sync::Arc::new(items));
}

/// `ruby:dart` in the command registry's entity types, where the content root's
/// `registries.json` lists a mod's types after vanilla's: `/summon`'s `ResourceArgument`
/// takes only a registered type. [`with_game`]'s world has no content root.
fn command_type_dart(game: &mut ServerGame<'_>) {
    let reg = &mut game.ui.registries;
    reg.entity_types.push("ruby:dart".into());
    reg.entity_types.sort();
    reg.entity_types.dedup();
    if let Some(entry) = reg.by_registry.get_mut("minecraft:entity_type") {
        entry.ids.clone_from(&reg.entity_types);
    }
}

/// Runs `test` in a process of its own over [`with_game`]'s world (a stone floor at y 199,
/// a still pig at 13.5 200 2.5), with the arrow type `ruby:dart` shot as `ruby:shaft`
/// (base damage 3.5), registered for commands, and the shaft in `#minecraft:arrows` beside
/// vanilla's three arrows.
fn with_mod_arrow(test: &str, body: impl FnOnce(&mut ServerGame<'_>)) {
    sunrise_gameplay_common::game::in_own_process(&format!("{PREFIX}{test}"), || {
        register_dart("ruby:shaft");
        with_game(|game| {
            tag_ammo(game, "ruby:shaft");
            command_type_dart(game);
            body(game);
        });
    });
}

/// The id of the mob summoned with `uuid`.
fn mob_id(game: &ServerGame<'_>, uuid: [i32; 4]) -> u32 {
    game.entities
        .mobs
        .iter()
        .find(|m| game.persist.uuid_of(m.core.id) == Some(uuid))
        .unwrap()
        .core
        .id
}

/// Runs `events` as the mob tick's output (`handle_mob_events_pending`), in the next
/// [`ServerGame::tick_creature_entities`].
fn run_mob_events(game: &mut ServerGame<'_>, events: Vec<MobEvent>) {
    let dim = game.common.dim.id();
    game.common
        .creatures
        .pending
        .entry(dim)
        .or_default()
        .batches
        .push_back(MobOutputBatch {
            normal: NormalMobActions::new(events),
            guests: Vec::new(),
        });
    game.tick_creature_entities().unwrap();
}

/// A mob's arrow as the sim shoots it, with `base_damage` (a skeleton's
/// `setBaseDamageFromMob`, an illager crossbow's `ARROW_BASE_DAMAGE`).
fn mob_arrow(mob: u32, base_damage: f64) -> Projectile {
    Projectile::new(
        ProjectileKind::Arrow {
            base_damage,
            critical: false,
            effect: None,
        },
        Vec3::new(6.5, 201.5, 10.5),
        Some(Who::Mob(mob)),
    )
}

/// The projectile `mob` shot.
fn shot_by<'g>(game: &'g ServerGame<'_>, mob: u32) -> &'g Projectile {
    let shots: Vec<_> = game
        .entities
        .projectiles
        .iter()
        .filter(|p| p.owner == Some(Who::Mob(mob)))
        .collect();
    let [p] = shots.as_slice() else {
        panic!("one shot, not {}", shots.len());
    };
    p
}

fn base_damage(p: &Projectile) -> f64 {
    match p.kind {
        ProjectileKind::Arrow { base_damage, .. } => base_damage,
        _ => f64::NAN,
    }
}

/// The one projectile in the world.
fn only_projectile<'g>(game: &'g ServerGame<'_>) -> &'g Projectile {
    let [p] = &game.entities.projectiles[..] else {
        panic!("one projectile, not {}", game.entities.projectiles.len());
    };
    p
}

/// `BowItem.releaseUsing` through `ProjectileWeaponItem.createProjectile`: the drawn
/// `ruby:shaft` is an `ArrowItem`, whose `createArrow` makes the mod's own arrow, carrying
/// one shaft; `AbstractArrow.setOwner` makes a survival player's arrow `ALLOWED` to pick
/// up, and `useAmmo` takes one shaft of the four. Before, the bow shot a `minecraft:arrow`
/// with vanilla's base damage of 2.
#[test]
#[ignore = "daily"]
fn a_bow_shoots_a_mod_arrow_item_as_its_own_type_with_its_base_damage() {
    with_mod_arrow(
        "a_bow_shoots_a_mod_arrow_item_as_its_own_type_with_its_base_damage",
        |game| {
            game.creative = false;
            *game.held_mut() = Some(ItemStack::new("minecraft:bow", 1));
            game.inventory[9] = Some(ItemStack::new("ruby:shaft", 4));
            let bow = game.held().unwrap().clone();
            game.release_bow(&bow, 20);
            let arrow = only_projectile(game);
            assert_eq!(arrow.entity_type(), "ruby:dart");
            assert_eq!(base_damage(arrow), 3.5);
            let state = arrow.arrow.as_ref().unwrap();
            assert_eq!(state.pickup, Pickup::Allowed);
            assert_eq!(
                (&*state.pickup_item.item, state.pickup_item.count),
                ("ruby:shaft", 1)
            );
            assert_eq!(
                game.inventory[9].as_ref().map(|s| (&*s.item, s.count)),
                Some(("ruby:shaft", 3))
            );
        },
    );
}

/// `CrossbowItem.performShooting` shoots the charged `ruby:shaft` through
/// `ProjectileWeaponItem.createProjectile`'s `createArrow`: the mod's own arrow with its
/// base damage, fired from the crossbow, with the crossbow's hit sound. Before, a
/// `minecraft:arrow` with base damage 2.
#[test]
#[ignore = "daily"]
fn a_crossbow_shoots_its_charged_mod_arrow_item_as_its_own_type() {
    with_mod_arrow(
        "a_crossbow_shoots_its_charged_mod_arrow_item_as_its_own_type",
        |game| {
            let mut crossbow = ItemStack::new("minecraft:crossbow", 1);
            crossbow.data_mut().charged = vec![ItemStack::new("ruby:shaft", 1)];
            *game.held_mut() = Some(crossbow);
            game.shoot_crossbow();
            let arrow = only_projectile(game);
            assert_eq!(arrow.entity_type(), "ruby:dart");
            assert_eq!(base_damage(arrow), 3.5);
            let state = arrow.arrow.as_ref().unwrap();
            assert_eq!(&*state.pickup_item.item, "ruby:shaft");
            assert!(state.crossbow_hit_sound);
            assert_eq!(
                state.fired_from_weapon.as_ref().map(|w| &*w.item),
                Some("minecraft:crossbow")
            );
        },
    );
}

/// `ProjectileDispenseBehavior` with the arrow item's `asProjectile`: the dispensed shaft
/// is the mod's arrow, `ALLOWED` to pick up and carrying the shaft. Before, a dispenser
/// dropped the shaft as an item.
#[test]
#[ignore = "daily"]
fn a_dispenser_shoots_a_mod_arrow_item_as_its_own_type() {
    with_mod_arrow(
        "a_dispenser_shoots_a_mod_arrow_item_as_its_own_type",
        |game| {
            assert!(game.run_command("setblock 5 200 5 minecraft:dispenser[facing=east]"));
            game.world
                .block_entities
                .get_mut(&(5, 200, 5))
                .unwrap()
                .slots_mut()[0] = Some(ItemStack::new("ruby:shaft", 1));
            game.dispense_from(BlockPos::new(5, 200, 5), game.world.block(5, 200, 5))
                .unwrap();
            let arrow = only_projectile(game);
            assert_eq!(arrow.entity_type(), "ruby:dart");
            assert_eq!(base_damage(arrow), 3.5);
            let state = arrow.arrow.as_ref().unwrap();
            assert_eq!(state.pickup, Pickup::Allowed);
            assert_eq!(
                (&*state.pickup_item.item, state.pickup_item.count),
                ("ruby:shaft", 1)
            );
            assert!(
                game.entities.dropped.is_empty(),
                "the shaft is shot, not dropped"
            );
        },
    );
}

/// `/summon ruby:dart` makes the mod's arrow (`AbstractArrow.readAdditionalSaveData`
/// with no `pickup` or `damage`: `DISALLOWED`, the type's base damage, its item as
/// `getDefaultPickupItem`). Shot at the still pig two blocks a tick, it hits on its first
/// tick: `AbstractArrow.onHitEntity` deals `ceil(speed 2 * base damage 3.5)` = 7 of the
/// pig's 10 health (vanilla's own arrow would deal `ceil(2 * 2)` = 4). Before, the
/// summon failed, and the summon list had no arrow types.
#[test]
#[ignore = "daily"]
fn a_summoned_mod_arrow_flies_and_hits_with_its_own_base_damage() {
    with_mod_arrow(
        "a_summoned_mod_arrow_flies_and_hits_with_its_own_base_damage",
        |game| {
            let summonable = sunrise_gameplay_common::game::chat_common::summonable_entities(
                &[],
                std::iter::empty::<&str>(),
            );
            assert!(summonable.iter().any(|id| id == "ruby:dart"));
            assert!(
                game.run_command(
                    "summon ruby:dart 11.5 200.5 2.5 {NoGravity:1b,Motion:[2d,0d,0d]}"
                )
            );
            let arrow = only_projectile(game);
            assert_eq!(arrow.entity_type(), "ruby:dart");
            assert_eq!(base_damage(arrow), 3.5);
            let state = arrow.arrow.as_ref().unwrap();
            assert_eq!(state.pickup, Pickup::Disallowed);
            assert_eq!(&*state.pickup_item.item, "ruby:shaft");
            game.tick_projectiles().unwrap();
            let pig = game
                .entities
                .mobs
                .iter()
                .find(|m| game.persist.uuid_of(m.core.id) == Some([114, 0, 0, 99]))
                .unwrap();
            assert_eq!(pig.health, 3.0);
        },
    );
}

/// The mod's arrow saves with its chunk under its own id with its base damage
/// (`AbstractArrow.addAdditionalSaveData`'s `damage`), loads back as the same type from
/// the chunk's entity records, and a survival player touching it while it is in the
/// ground (`AbstractArrow.playerTouch`, `ALLOWED`) takes its item, the shaft. `/data merge`
/// loads its compound over it as `Entity.load` does, which keeps its type and takes the
/// merged `damage`. Before, the summon failed, a saved `ruby:dart` loaded as nothing, and
/// a merge made it a `minecraft:arrow`, and a reloaded one lost the keys only its loaded
/// compound keeps (`data`).
#[test]
#[ignore = "daily"]
fn a_mod_arrow_saves_and_loads_under_its_id_and_is_picked_up_as_its_item() {
    with_mod_arrow(
        "a_mod_arrow_saves_and_loads_under_its_id_and_is_picked_up_as_its_item",
        |game| {
            const UUID: [i32; 4] = [114, 0, 0, 7];
            assert!(game.run_command(
                "summon ruby:dart 2.5 200 2.5 {UUID:[I;114,0,0,7],NoGravity:1b,Motion:[0d,0d,0d],pickup:1b,inGround:1b}"
            ));
            let id = only_projectile(game).core.id;
            let keys = HashSet::from([(0, 0)]);
            let (_, tag) = game.save_projectile(0, &keys).unwrap();
            assert_eq!(tag.get("id"), Some(&Tag::String("ruby:dart".into())));
            assert_eq!(tag.get("damage"), Some(&Tag::Double(3.5f64.to_bits())));
            assert!(game.kill_target(Target::Projectile(id)));
            assert!(game.entities.projectiles.is_empty());
            // The chunk's copy also carries `data`, which only the loaded compound keeps.
            let queued = sunrise_sim::data_cmd::merged(
                &tag,
                &Tag::compound([("data", Tag::compound([("kept", Tag::Byte(1))]))]),
            );
            game.world.queue_entity_nbt((0, 0), vec![queued.clone()]);
            game.spawn_loaded_entities();
            let arrow = only_projectile(game);
            assert_eq!(game.persist.uuid_of(arrow.core.id), Some(UUID));
            // Saved again, it is the compound it was loaded from, `data` included: the
            // loaded compound is found again under its own type.
            let (_, again) = game.save_projectile(0, &keys).unwrap();
            assert_eq!(again, queued);
            let arrow = only_projectile(game);
            assert_eq!(arrow.entity_type(), "ruby:dart");
            assert_eq!(base_damage(arrow), 3.5);
            let state = arrow.arrow.as_ref().unwrap();
            assert_eq!(state.pickup, Pickup::Allowed);
            assert!(state.in_ground);
            let uuid = sunrise_protocol::crypto::uuid_string(
                sunrise_sim::lan::playerdata::ints_uuid(UUID),
            );
            assert!(game.run_command(&format!("data merge entity {uuid} {{damage:5d}}")));
            let arrow = only_projectile(game);
            assert_eq!(arrow.entity_type(), "ruby:dart");
            assert_eq!(base_damage(arrow), 5.0);
            game.creative = false;
            game.touch_arrows();
            assert!(game.entities.projectiles.is_empty(), "the arrow is taken");
            let taken: Vec<_> = game
                .inventory
                .iter()
                .flatten()
                .map(|s| (&*s.item, s.count))
                .collect();
            assert_eq!(taken, [("ruby:shaft", 1)]);
        },
    );
}

/// A content arrow shot or summoned at the exact point of a loaded vanilla arrow
/// must not copy that arrow's opaque NBT.
#[test]
#[ignore = "daily"]
fn a_mod_arrow_does_not_inherit_a_colocated_vanilla_arrows_data() {
    with_mod_arrow(
        "a_mod_arrow_does_not_inherit_a_colocated_vanilla_arrows_data",
        |game| {
            assert!(game.run_command(
                "summon arrow 2.5 200 2.5 {UUID:[I;114,0,0,8],NoGravity:1b,Motion:[0d,0d,0d],inGround:1b}"
            ));
            let id = only_projectile(game).core.id;
            let keys = HashSet::from([(0, 0)]);
            let (_, tag) = game.save_projectile(0, &keys).unwrap();
            assert!(game.kill_target(Target::Projectile(id)));
            let data = Tag::compound([("kept", Tag::Byte(1))]);
            let queued =
                sunrise_sim::data_cmd::merged(&tag, &Tag::compound([("data", data.clone())]));
            game.world.queue_entity_nbt((0, 0), vec![queued]);
            game.spawn_loaded_entities();
            assert!(game.run_command(
                "summon ruby:dart 2.5 200 2.5 {UUID:[I;114,0,0,9],NoGravity:1b,Motion:[0d,0d,0d],inGround:1b}"
            ));
            let (_, vanilla) = game.save_projectile(0, &keys).unwrap();
            let (_, custom) = game.save_projectile(1, &keys).unwrap();
            assert_eq!(vanilla.get("data"), Some(&data));
            assert_eq!(custom.get("id"), Some(&Tag::String("ruby:dart".into())));
            assert_ne!(custom.get("data"), Some(&data));
        },
    );
}

/// Each loaded mod arrow keeps the compound it was loaded with under its own entity id. Two
/// `ruby:dart` records at one point, with their own UUIDs and `data`, each save and read
/// (`/data get`) their own `data`, and a loaded dart that has moved on still saves and reads
/// its own. Before, the loaded compound was kept by type and position: the second record
/// replaced the first, both saved its `data`, `/data` read none, and a dart that moved lost
/// its own.
#[test]
#[ignore = "daily"]
fn each_loaded_mod_arrow_keeps_its_own_compound_by_its_entity_id() {
    with_mod_arrow(
        "each_loaded_mod_arrow_keeps_its_own_compound_by_its_entity_id",
        |game| {
            assert!(game.run_command(
                "summon ruby:dart 2.5 200 2.5 {UUID:[I;114,0,0,10],NoGravity:1b,Motion:[0d,0d,0d],inGround:1b}"
            ));
            let id = only_projectile(game).core.id;
            let keys = HashSet::from([(0, 0)]);
            let (_, tag) = game.save_projectile(0, &keys).unwrap();
            assert!(game.kill_target(Target::Projectile(id)));
            let which = |n: i8| Tag::compound([("which", Tag::Byte(n))]);
            let record = |uuid: i32, n: i8| {
                sunrise_sim::data_cmd::merged(
                    &tag,
                    &Tag::compound([
                        ("UUID", Tag::IntArray(vec![114, 0, 0, uuid])),
                        ("data", which(n)),
                    ]),
                )
            };
            game.world
                .queue_entity_nbt((0, 0), vec![record(10, 1), record(11, 2)]);
            game.spawn_loaded_entities();
            assert_eq!(game.entities.projectiles.len(), 2);
            let index_of = |game: &ServerGame<'_>, uuid: i32| {
                game.entities
                    .projectiles
                    .iter()
                    .position(|p| game.persist.uuid_of(p.core.id) == Some([114, 0, 0, uuid]))
                    .unwrap()
            };
            // What the chunk save and `/data get` write as the dart's `data`.
            let data_of = |game: &mut ServerGame<'_>, uuid: i32| {
                let i = index_of(game, uuid);
                let id = game.entities.projectiles[i].core.id;
                let (_, saved) = game.save_projectile(i, &keys).unwrap();
                let read = game.entity_nbt_in_level(Target::Projectile(id)).unwrap();
                (saved.get("data").cloned(), read.get("data").cloned())
            };
            for (uuid, n) in [(10, 1), (11, 2)] {
                assert_eq!(
                    data_of(game, uuid),
                    (Some(which(n)), Some(which(n))),
                    "the dart loaded with UUID {uuid}"
                );
            }
            let i = index_of(game, 10);
            game.entities.projectiles.update(i, |p| {
                p.core.position = Vec3::new(4.5, 200.0, 2.5);
            });
            assert_eq!(
                data_of(game, 10),
                (Some(which(1)), Some(which(1))),
                "the dart that moved on"
            );
        },
    );
}

/// A mod arrow is an `Arrow` whatever its pickup item: carrying a `minecraft:spectral_arrow`
/// item, its hit deals its own damage (`ceil(2 * 3.5)` = 7 of the pig's 10) and gives the pig
/// no Glowing, as `Arrow.doPostHurtEffects` reads only the item's potion contents. Before,
/// the spectral item alone gave it `SpectralArrow.doPostHurtEffects`' Glowing.
#[test]
#[ignore = "daily"]
fn a_mod_arrow_carrying_a_spectral_arrow_item_hits_without_glowing() {
    with_mod_arrow(
        "a_mod_arrow_carrying_a_spectral_arrow_item_hits_without_glowing",
        |game| {
            assert!(game.run_command(
                "summon ruby:dart 11.5 200.5 2.5 {NoGravity:1b,Motion:[2d,0d,0d],item:{id:\"minecraft:spectral_arrow\",count:1}}"
            ));
            let arrow = only_projectile(game);
            assert_eq!(arrow.entity_type(), "ruby:dart");
            assert_eq!(
                &*arrow.arrow.as_ref().unwrap().pickup_item.item,
                "minecraft:spectral_arrow"
            );
            game.tick_projectiles().unwrap();
            let pig = game
                .entities
                .mobs
                .iter()
                .find(|m| game.persist.uuid_of(m.core.id) == Some([114, 0, 0, 99]))
                .unwrap();
            assert_eq!(pig.health, 3.0);
            assert!(!pig.is_currently_glowing());
        },
    );
}

/// A mod answering `living_get_projectile` with the arrow type's ammo for a skeleton.
struct SkeletonAmmo;
#[mod_api::__subscriptions]
impl mod_api::Hooks for SkeletonAmmo {
    fn living_get_projectile(
        &self,
        _: mod_api::HostSide<'_>,
        event: &mut mod_api::LivingGetProjectileEvent<'_>,
    ) {
        if event.kind == "minecraft:skeleton" {
            let flint = mod_api::__private::item_key("minecraft:flint").unwrap();
            *event.projectile = mod_api::ItemStack::new(flint, 1);
        }
    }
}

/// `AbstractSkeleton.performRangedAttack` through the mob tick's `BowShot`: the skeleton's
/// `getProjectile`, as a mod answers it, is the arrow type's ammo, so
/// `ProjectileUtil.getMobArrow` makes the mod's arrow (`createArrow`) and then sets the
/// skeleton's own base damage on it (`setBaseDamageFromMob`), the 4.25 the shot carries,
/// not the type's 3.5. The ammo is `minecraft:flint` here: the test world registers no
/// mod items, and a mod's answer names an item the game has a key for. Before, the shot
/// stayed a `minecraft:arrow`; with `createArrow`'s damage alone it would be 3.5.
#[test]
#[ignore = "daily"]
fn a_skeletons_bow_shot_of_mod_ammo_is_its_arrow_type_with_the_skeletons_damage() {
    sunrise_gameplay_common::game::in_own_process(
        &format!(
            "{PREFIX}a_skeletons_bow_shot_of_mod_ammo_is_its_arrow_type_with_the_skeletons_damage"
        ),
        || {
            register_dart("minecraft:flint");
            let mods: mod_api::Mods =
                vec![mod_api::ModEntry::new("ammo", Box::new(SkeletonAmmo))].into();
            mod_platform::testing::with_mods(mods.clone(), || {
                sunrise_gameplay_common::game::api_values::install_parts(&mods).unwrap();
                with_game(|game| {
                    tag_ammo(game, "minecraft:flint");
                    assert!(
                        game.run_command(
                            "summon skeleton 6.5 200 10.5 {NoAI:1b,UUID:[I;114,0,0,50]}"
                        )
                    );
                    let skeleton = mob_id(game, SKELETON);
                    run_mob_events(
                        game,
                        vec![MobEvent::BowShot {
                            mob: skeleton,
                            weapon: ItemStack::new("minecraft:bow", 1),
                            arrow: mob_arrow(skeleton, 4.25),
                        }],
                    );
                    let arrow = shot_by(game, skeleton);
                    assert_eq!(arrow.entity_type(), "ruby:dart");
                    assert_eq!(base_damage(arrow), 4.25);
                    let state = arrow.arrow.as_ref().unwrap();
                    assert_eq!(&*state.pickup_item.item, "minecraft:flint");
                });
            });
        },
    );
}

/// A pillager's crossbow through the mob tick's output: `CrossbowLoad` charges it from the
/// pillager's hands (`Monster.getProjectile`, the shaft in its off hand), and `CrossbowShot`
/// shoots the charged shaft through `ProjectileWeaponItem.createProjectile`, whose
/// `createArrow` makes the mod's arrow with the type's base damage, 3.5, and no
/// `setBaseDamageFromMob`. Before, the shot was a `minecraft:arrow` with 2.
#[test]
#[ignore = "daily"]
fn a_pillagers_crossbow_loads_and_shoots_mod_ammo_as_its_arrow_type() {
    with_mod_arrow(
        "a_pillagers_crossbow_loads_and_shoots_mod_ammo_as_its_arrow_type",
        |game| {
            assert!(game.run_command("summon pillager 6.5 200 10.5 {NoAI:1b,UUID:[I;114,0,0,51]}"));
            let pillager = mob_id(game, PILLAGER);
            let crossbow = ItemStack::new("minecraft:crossbow", 1);
            for m in &mut game.entities.mobs {
                if m.core.id == pillager {
                    m.extra.set_main_hand_stack(Some(crossbow.clone()));
                    m.extra.set_slot_stack(
                        sunrise_items::equipment::OFFHAND,
                        Some(ItemStack::new("ruby:shaft", 1)),
                    );
                }
            }
            run_mob_events(
                game,
                vec![MobEvent::CrossbowLoad {
                    mob: pillager,
                    weapon: crossbow,
                    at: [6.5, 200.0, 10.5],
                    pitch: 1.0,
                }],
            );
            let loaded = game
                .entities
                .mobs
                .iter()
                .find(|m| m.core.id == pillager)
                .and_then(|m| m.extra.main_hand_stack().cloned())
                .unwrap();
            let charged: Vec<_> = loaded
                .data()
                .map(|d| d.charged.iter().map(|s| (&*s.item, s.count)).collect())
                .unwrap_or_default();
            assert_eq!(charged, [("ruby:shaft", 1)]);
            let ammo = loaded.data().unwrap().charged[0].clone();
            run_mob_events(
                game,
                vec![MobEvent::CrossbowShot {
                    ammo,
                    arrow: mob_arrow(pillager, sunrise_sim::projectiles::ARROW_BASE_DAMAGE),
                }],
            );
            let arrow = shot_by(game, pillager);
            assert_eq!(arrow.entity_type(), "ruby:dart");
            assert_eq!(base_damage(arrow), 3.5);
            assert_eq!(
                &*arrow.arrow.as_ref().unwrap().pickup_item.item,
                "ruby:shaft"
            );
        },
    );
}

/// `ClientPacketListener.handleAddEntity` for the arrow type: the client spawns an arrow
/// of the mod's type, so it is drawn with the type's texture. Before, a `ruby:dart`
/// `AddEntity` spawned nothing.
#[cfg(feature = "client")]
#[test]
#[ignore = "daily"]
fn a_client_spawns_a_mod_arrow_as_an_arrow_of_its_type() {
    sunrise_gameplay_common::game::in_own_process(
        &format!("{PREFIX}a_client_spawns_a_mod_arrow_as_an_arrow_of_its_type"),
        || {
            register_dart("ruby:shaft");
            sunrise_client_gameplay::game::native_entity_refs::tests::with_client_game(|game| {
                assert!(game.spawn_remote_projectile(
                    "ruby:dart",
                    &sunrise_protocol::packets::play::AddEntity {
                        id: 42,
                        uuid: 42,
                        kind: 0,
                        position: [0.0, 80.0, 0.0],
                        velocity: [0.0; 3],
                        pitch: 0,
                        yaw: 0,
                        head_yaw: 0,
                        data: 0,
                    },
                    (0.0, 0.0),
                ));
                let [p] = &game.entities.projectiles[..] else {
                    panic!("one projectile, not {}", game.entities.projectiles.len());
                };
                assert!(matches!(p.kind, ProjectileKind::Arrow { .. }));
                assert_eq!(
                    p.arrow.as_ref().unwrap().mod_type,
                    sunrise_sim::projectiles::arrow_type("ruby:dart")
                );
                assert_eq!(p.entity_type(), "ruby:dart");
                assert_eq!(
                    p.arrow_texture(),
                    sunrise_sim::projectiles::ArrowTexture::Custom("ruby:entity/projectiles/dart")
                );
            });
        },
    );
}
