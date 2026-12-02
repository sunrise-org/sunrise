//! Entity base state round trips through the server handle and vanilla save tags.
#![cfg(test)]
use crate::game::{ServerGame, native_entity_refs::tests::with_game, server_side::ServerTurn};
use mod_api::EntityRef;
use std::sync::Arc;
use sunrise_core::{geometry::Vec3, nbt::Tag};
use sunrise_gameplay_common::game::{
    SideGame as _,
    boats_common::Boat,
    commands_common::{OtherEntity, Target},
    fishing_common::Hook,
    minecarts::{CartKind, Minecart},
    native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _,
};
use sunrise_level::chunk::Chunk;
use sunrise_sim::projectiles::{Projectile, ProjectileKind};

fn open_chunk(lp: &mut ServerTurn) {
    lp.common
        .lv
        .world
        .chunks
        .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
}

/// Writes every base value through `entity`, and checks the reads answer them.
fn write_and_read_back(game: &mut ServerGame<'_>, lp: &mut ServerTurn, entity: EntityRef) {
    assert_eq!(entity.fire_ticks(&game.at_ref(lp)), Some(0));
    assert!(entity.set_remaining_fire_ticks(&mut game.at(lp), 60));
    assert!(entity.set_no_gravity(&mut game.at(lp), true));
    assert!(entity.set_silent(&mut game.at(lp), true));
    assert!(entity.set_glowing(&mut game.at(lp), true));
    assert!(entity.set_invulnerable(&mut game.at(lp), true));
    let at = game.at_ref(lp);
    assert_eq!(entity.fire_ticks(&at), Some(60));
    assert_eq!(entity.is_on_fire(&at), Some(true));
    assert_eq!(entity.no_gravity(&at), Some(true));
    assert_eq!(entity.is_silent(&at), Some(true));
    assert_eq!(entity.glowing(&at), Some(true));
    assert_eq!(entity.permanently_invulnerable(&at), Some(true));
    assert!(entity.set_no_gravity(&mut game.at(lp), false));
    assert_eq!(entity.no_gravity(&game.at_ref(lp)), Some(false));
    assert!(entity.clear_fire(&mut game.at(lp)));
    assert_eq!(entity.is_on_fire(&game.at_ref(lp)), Some(false));
}

#[test]
#[ignore = "daily"]
fn a_boat_keeps_its_base_state() {
    with_game(|game| {
        game.with_turn(|game, lp| {
            open_chunk(lp);
            lp.common.lv.entities.boats.push(Boat::new(
                31,
                "oak".into(),
                Vec3::new(8.5, 65.0, 8.5),
                0.0,
            ));
            let entity = game.entity(lp, 31).unwrap();
            write_and_read_back(game, lp, entity);
            let raw = lp.common.lv.persist.raw.get(&31).unwrap();
            assert_eq!(raw.get("Silent"), Some(&Tag::Byte(1)));
            assert_eq!(raw.get("Glowing"), Some(&Tag::Byte(1)));
        });
    });
}

#[test]
#[ignore = "daily"]
fn a_minecart_keeps_its_base_state() {
    with_game(|game| {
        game.with_turn(|game, lp| {
            open_chunk(lp);
            lp.common.lv.entities.carts.push(Minecart::new(
                32,
                CartKind::Rideable,
                Vec3::new(8.5, 65.0, 8.5),
            ));
            let entity = game.entity(lp, 32).unwrap();
            write_and_read_back(game, lp, entity);
            let raw = lp.common.lv.persist.raw.get(&32).unwrap();
            assert_eq!(raw.get("Glowing"), Some(&Tag::Byte(1)));
            assert_eq!(raw.get("Invulnerable"), Some(&Tag::Byte(1)));
        });
    });
}

#[test]
#[ignore = "daily"]
fn a_projectile_keeps_its_base_state() {
    with_game(|game| {
        game.with_turn(|game, lp| {
            open_chunk(lp);
            let mut shot =
                Projectile::new(ProjectileKind::Trident, Vec3::new(8.5, 65.0, 8.5), None);
            shot.core.id = game.take_entity_id();
            let id = shot.core.id;
            lp.common.lv.entities.projectiles.push(shot);
            let entity = game.entity(lp, id).unwrap();
            write_and_read_back(game, lp, entity);
            assert_eq!(entity.fire_immune(&game.at_ref(lp)), Some(false));
        });
    });
}

#[test]
#[ignore = "daily"]
fn a_marker_keeps_its_base_state_in_its_saved_tags() {
    with_game(|game| {
        game.with_turn(|game, lp| {
            open_chunk(lp);
            lp.lv.others.0.push(OtherEntity {
                size_answer: None,
                attachment_lifetime: Default::default(),
                knot_check: None,
                eye: None,
                join: Default::default(),
                id: 33,
                kind: "minecraft:marker".into(),
                position: Vec3::new(8.5, 65.0, 8.5),
                yaw: 0.0,
                pitch: 0.0,
                display: None,
                interaction: None,
            });
            let entity = game.entity(lp, 33).unwrap();
            write_and_read_back(game, lp, entity);
            let raw = lp.common.lv.persist.raw.get(&33).unwrap();
            assert_eq!(raw.get("Silent"), Some(&Tag::Byte(1)));
            assert_eq!(raw.get("NoGravity"), None);
        });
    });
}

#[test]
#[ignore = "daily"]
fn a_fishing_hook_keeps_its_base_state_in_memory() {
    with_game(|game| {
        game.with_turn(|game, lp| {
            open_chunk(lp);
            game.common.options.dedicated = Some(Vec::new());
            let id = game.take_entity_id();
            game.install_fishing_hook(lp, Hook::remote(id, Vec3::ZERO, [1, 2, 3, 4]));
            let entity = game.entity(lp, id).unwrap();
            write_and_read_back(game, lp, entity);
            assert_eq!(entity.fire_immune(&game.at_ref(lp)), Some(false));
            // A bobber is never saved: nothing lands in a saved compound.
            assert!(!lp.common.lv.persist.raw.contains_key(&id));
        });
    });
}

#[test]
#[ignore = "daily"]
fn a_leash_knot_keeps_its_base_state_in_its_saved_tags() {
    with_game(|game| {
        game.with_turn(|game, lp| {
            open_chunk(lp);
            let id = game.tie_knot(lp, [8, 70, 8]);
            let entity = game.entity(lp, id).unwrap();
            write_and_read_back(game, lp, entity);
            assert_eq!(entity.fire_immune(&game.at_ref(lp)), Some(false));
            assert!(entity.set_silent(&mut game.at(lp), true));
            assert!(entity.set_remaining_fire_ticks(&mut game.at(lp), 40));
            let tag = game.command_target_nbt(lp, Target::Knot(id)).unwrap();
            assert_eq!(tag.get("Silent"), Some(&Tag::Byte(1)));
            assert_eq!(tag.get("Glowing"), Some(&Tag::Byte(1)));
            assert_eq!(tag.get("Invulnerable"), Some(&Tag::Byte(1)));
            assert_eq!(tag.get("NoGravity"), None);
            assert_eq!(tag.get("Fire"), Some(&Tag::Short(40)));
        });
    });
}

#[test]
#[ignore = "daily"]
fn an_end_crystal_keeps_the_fire_ticks_it_was_given() {
    with_game(|game| {
        game.with_turn(|game, lp| {
            open_chunk(lp);
            game.summon_with_nbt(lp, "minecraft:end_crystal", [8.5, 65.0, 8.5], "{}")
                .unwrap();
            game.lan_assign_ids(lp);
            let id = lp.common.lv.entities.crystals[0].id;
            let entity = game.entity(lp, id).unwrap();
            assert!(entity.set_remaining_fire_ticks(&mut game.at(lp), 40_000));
            assert_eq!(entity.fire_ticks(&game.at_ref(lp)), Some(40_000));
            // The save truncates to a short, as `Entity.saveWithoutId` does.
            let tag = game.command_target_nbt(lp, Target::Crystal(id)).unwrap();
            assert_eq!(tag.get("Fire"), Some(&Tag::Short(40_000_i32 as i16)));
        });
    });
}

/// `WitherSkull.isOnFire` and `ShulkerBullet.isOnFire` answer false though their types are not `.fireImmune()`; `END_CRYSTAL` is.
#[test]
#[ignore = "daily"]
fn a_skull_and_a_bullet_never_burn_but_are_not_fire_immune_and_a_crystal_is() {
    with_game(|game| {
        game.with_turn(|game, lp| {
            open_chunk(lp);
            for kind in [
                ProjectileKind::WitherSkull { dangerous: false },
                ProjectileKind::ShulkerBullet {
                    target: None,
                    dir: None,
                    steps: 0,
                    delta: [0.0; 3],
                    seed: 0,
                },
            ] {
                let mut shot = Projectile::new(kind, Vec3::new(8.5, 65.0, 8.5), None);
                shot.core.id = game.take_entity_id();
                let id = shot.core.id;
                lp.common.lv.entities.projectiles.push(shot);
                let entity = game.entity(lp, id).unwrap();
                assert!(entity.set_remaining_fire_ticks(&mut game.at(lp), 60));
                let at = game.at_ref(lp);
                assert_eq!(entity.fire_ticks(&at), Some(60));
                assert_eq!(entity.fire_immune(&at), Some(false));
                assert_eq!(entity.is_on_fire(&at), Some(false));
            }
            game.summon_with_nbt(lp, "minecraft:end_crystal", [8.5, 65.0, 8.5], "{}")
                .unwrap();
            game.lan_assign_ids(lp);
            let id = lp.common.lv.entities.crystals[0].id;
            let crystal = game.entity(lp, id).unwrap();
            assert_eq!(crystal.fire_immune(&game.at_ref(lp)), Some(true));
        });
    });
}
