use mod_api::{EntityRef, LivingRef};
use std::sync::Arc;
use sunrise_core::geometry::Vec3;
use sunrise_gameplay::game::creatures::last_hurt_mob_tests::MOB;
use sunrise_gameplay::game::creatures::last_hurt_mob_tests::MOB_AGE;
use sunrise_gameplay::game::creatures::last_hurt_mob_tests::PIG;
use sunrise_gameplay::game::creatures::last_hurt_mob_tests::PLAYER;
use sunrise_gameplay::game::creatures::last_hurt_mob_tests::PLAYER_AGE;
use sunrise_gameplay::game::creatures::last_hurt_mob_tests::WOLF;
use sunrise_gameplay::game::creatures::last_hurt_mob_tests::add_mob;
use sunrise_gameplay::game::creatures::last_hurt_mob_tests::arrow;
use sunrise_gameplay::game::creatures::last_hurt_mob_tests::living;
use sunrise_gameplay::game::creatures::last_hurt_mob_tests::shoot;
use sunrise_gameplay_common::game::Dim;
use sunrise_level::chunk::Chunk;
use sunrise_sim::mobs::Damage;
use sunrise_sim::mobs::MobEvent;
use sunrise_sim::mobs::Who;
use sunrise_sim::motion::PlayerMotion;
use sunrise_sim::projectiles::ProjectileKind;
use {
    sunrise_gameplay::game::native_entity_refs::tests::bind_local_player,
    sunrise_gameplay::game::native_entity_refs::tests::run_fresh_cases,
    sunrise_gameplay::game::native_entity_refs::tests::with_game,
};

#[test]
#[ignore = "daily"]
fn last_hurt_mob_follows_the_attacking_entity() {
    const CASE: &str = "SUNRISE_LAST_HURT_MOB_CASE";
    if run_fresh_cases(
        "cut_layout::game::server_side::creatures_server::last_hurt_mob_tests::last_hurt_mob_follows_the_attacking_entity",
        CASE,
        &[
            "arrow",
            "wind_charge",
            "melee",
            "spear_order",
            "other_level",
            "wolf",
        ],
    ) {
        return;
    }
    with_game(|game| {
        game.with_turn(|game, lp| {
            game.enter_level(lp, Dim::Overworld).unwrap();
            game.options.dedicated = Some(Vec::new());
            lp.common
                .lv
                .world
                .chunks
                .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
            assert!(game.entity_ticking_area(lp)(1, 0));
            lp.common.lv.world.game_time = 6000;
            lp.common.pl.player = Some(Box::new(PlayerMotion::new(
                game.motion,
                Vec3::new(0.5, 80.0, 0.5),
            )));
            bind_local_player(game, lp, PLAYER, 123);
            lp.common.pl.player.as_mut().unwrap().health.tick_count = PLAYER_AGE;
            add_mob(game, lp, PIG, "minecraft:pig", 4.0);
            let player = living(game, lp, PLAYER);
            let pig = game.entity(lp, PIG).unwrap();
            assert_eq!(
                player
                    .entity()
                    .tick_count(&sunrise_gameplay::game::server_side::ServerAtRef {
                        g: game,
                        lp: &*lp
                    }),
                Some(PLAYER_AGE)
            );
            assert_eq!(
                player.last_hurt_mob(&sunrise_gameplay::game::server_side::ServerAtRef {
                    g: game,
                    lp: &*lp
                }),
                None
            );
            assert_eq!(
                living(game, lp, PIG).last_hurt_mob(
                    &sunrise_gameplay::game::server_side::ServerAtRef { g: game, lp: &*lp }
                ),
                None
            );

            match std::env::var(CASE).unwrap().as_str() {
                "arrow" => {
                    lp.common.lv.entities.mobs[0].invulnerable_flag = true;
                    let health = lp.common.lv.entities.mobs[0].health;
                    shoot(game, lp, Who::Player, arrow());
                    assert_eq!(
                        lp.common.lv.entities.mobs[0].health, health,
                        "the pig refused damage"
                    );
                    assert_eq!(
                        player.last_hurt_mob(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        Some((pig, PLAYER_AGE))
                    );
                    lp.common.pl.player.as_mut().unwrap().health.tick_count += 200;
                    game.tick_mob_effects(lp);
                    assert_eq!(
                        player.last_hurt_mob(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        Some((pig, PLAYER_AGE)),
                        "no expiry"
                    );
                    lp.common.lv.entities.mobs[0].health = 0.0;
                    assert_eq!(
                        player.last_hurt_mob(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        None,
                        "dead targets read as absent immediately"
                    );
                    game.tick_mob_effects(lp);
                    lp.common.lv.entities.mobs[0].health = health;
                    assert_eq!(
                        player.last_hurt_mob(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        None,
                        "the player's base tick cleared it"
                    );
                    let stale = LivingRef::new(EntityRef::new(player.entity().epoch(), 111));
                    assert_eq!(
                        stale.last_hurt_mob(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        None
                    );
                }
                "wind_charge" => {
                    add_mob(game, lp, MOB, "minecraft:breeze", 2.0);
                    lp.common.lv.entities.mobs[1].age = MOB_AGE;
                    lp.common.lv.entities.mobs[0].invulnerable_flag = true;
                    let health = lp.common.lv.entities.mobs[0].health;
                    shoot(game, lp, Who::Mob(MOB), ProjectileKind::BreezeWindCharge);
                    let breeze = living(game, lp, MOB);
                    assert_eq!(
                        lp.common.lv.entities.mobs[0].health, health,
                        "the pig refused damage"
                    );
                    assert_eq!(
                        breeze.entity().tick_count(
                            &sunrise_gameplay::game::server_side::ServerAtRef { g: game, lp: &*lp }
                        ),
                        Some(MOB_AGE as i32)
                    );
                    assert_eq!(
                        breeze.last_hurt_mob(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        Some((pig, MOB_AGE as i32))
                    );
                    assert_eq!(
                        player.last_hurt_mob(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        None,
                        "the shooter was the breeze"
                    );
                    lp.common.lv.entities.mobs[0].health = 0.0;
                    assert_eq!(
                        breeze.last_hurt_mob(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        None
                    );
                    game.tick_creature_entities(lp).unwrap();
                    let breeze = lp
                        .common
                        .lv
                        .entities
                        .mobs
                        .iter()
                        .find(|m| m.core.id == MOB)
                        .unwrap();
                    assert_eq!(breeze.last_hurt_mob, None, "the mob's base tick cleared it");
                }
                "melee" => {
                    lp.common.lv.entities.mobs[0].invulnerable_flag = true;
                    lp.pl.attack_ticks = 20;
                    game.attack_mob(lp, 0);
                    assert_eq!(
                        player.last_hurt_mob(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        None,
                        "a refused hit cannot set it"
                    );
                    lp.common.lv.entities.mobs[0].invulnerable_flag = false;
                    lp.pl.attack_ticks = 20;
                    game.attack_mob(lp, 0);
                    assert_eq!(
                        player.last_hurt_mob(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        Some((pig, PLAYER_AGE))
                    );

                    add_mob(game, lp, MOB, "minecraft:zombie", 3.0);
                    lp.common.lv.entities.mobs[1].age = MOB_AGE;
                    let zombie = living(game, lp, MOB);
                    let swing = MobEvent::AttackMob {
                        target: PIG,
                        amount: 1.0,
                        source: Damage::mob(MOB, [3.0, 80.0, 0.5]),
                        remember_target: true,
                    };
                    lp.common.lv.entities.mobs[0].invulnerable_flag = true;
                    game.handle_mob_events(lp, vec![swing.clone()]).unwrap();
                    assert_eq!(
                        zombie.last_hurt_mob(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        None
                    );
                    lp.common.lv.entities.mobs[0].invulnerable_flag = false;
                    lp.common.lv.entities.mobs[0].invulnerable = 0;
                    game.handle_mob_events(lp, vec![swing]).unwrap();
                    assert_eq!(
                        zombie.last_hurt_mob(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        Some((pig, MOB_AGE as i32))
                    );
                }
                "spear_order" => {
                    add_mob(game, lp, MOB, "minecraft:zombie", 3.0);
                    lp.common.lv.entities.mobs[1].age = MOB_AGE;
                    let zombie = living(game, lp, MOB);
                    let stab = |target, contact, attempted_damage, otherwise_affected| {
                        vec![MobEvent::StabMemory {
                            attacker: MOB,
                            target,
                            contact,
                            attempted_damage,
                            otherwise_affected,
                        }]
                    };
                    // The pig was the second contact; the player's row, the first contact, is
                    // delivered after it with that player's actions and must not overwrite it.
                    game.handle_mob_events(lp, stab(Who::Mob(PIG), 1, false, true))
                        .unwrap();
                    game.handle_mob_events(lp, stab(Who::Player, 0, false, true))
                        .unwrap();
                    assert_eq!(
                        zombie.last_hurt_mob(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        Some((pig, MOB_AGE as i32))
                    );
                    // A later contact whose only effect was a refused hurt writes nothing.
                    lp.pl.combat.0.hit_landed = false;
                    game.handle_mob_events(lp, stab(Who::Player, 2, true, false))
                        .unwrap();
                    assert_eq!(
                        zombie.last_hurt_mob(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        Some((pig, MOB_AGE as i32))
                    );
                    // A later contact that pushed the player is the last one.
                    game.handle_mob_events(lp, stab(Who::Player, 2, false, true))
                        .unwrap();
                    assert_eq!(
                        zombie.last_hurt_mob(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        Some((player.entity(), MOB_AGE as i32))
                    );
                }
                "other_level" => {
                    lp.pl.attack_ticks = 20;
                    game.attack_mob(lp, 0);
                    assert_eq!(
                        player.last_hurt_mob(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        Some((pig, PLAYER_AGE))
                    );
                    game.enter_level(lp, Dim::Nether).unwrap();
                    game.tick_mob_effects(lp);
                    assert_eq!(
                        lp.common.pl.player.as_ref().unwrap().health.last_hurt_mob,
                        Some((PIG, PLAYER_AGE)),
                        "the pig is alive in the level the player left"
                    );
                    game.enter_level(lp, Dim::Overworld).unwrap();
                    assert_eq!(
                        player.last_hurt_mob(&sunrise_gameplay::game::server_side::ServerAtRef {
                            g: game,
                            lp: &*lp
                        }),
                        Some((pig, PLAYER_AGE))
                    );
                }
                "wolf" => {
                    add_mob(game, lp, WOLF, "minecraft:wolf", 1.5);
                    let owner = game.acting_uuid(lp);
                    let wolf = &mut lp.common.lv.entities.mobs[1];
                    sunrise_sim::mobs::tame::set_tame(wolf, true);
                    wolf.extra.owner = Some(owner);
                    wolf.no_ai = false;
                    game.tick_creature_entities(lp).unwrap();
                    assert!(
                        lp.common
                            .lv
                            .entities
                            .mobs
                            .iter()
                            .find(|m| m.core.id == WOLF)
                            .unwrap()
                            .ai
                            .target
                            .is_none()
                    );
                    shoot(game, lp, Who::Player, arrow());
                    for _ in 0..2 {
                        game.tick_creature_entities(lp).unwrap();
                    }
                    let wolf = lp
                        .common
                        .lv
                        .entities
                        .mobs
                        .iter()
                        .find(|m| m.core.id == WOLF)
                        .unwrap();
                    assert_eq!(wolf.ai.target, Some(Who::Mob(PIG)));
                }
                case => panic!("unexpected fixture case {case}"),
            }
        })
    });
}

use sunrise_gameplay_common::game::creatures::ModGameExt1 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;
