//! A mod's `teleport_to_level` into another level, kind by kind
//! (`Entity.teleportCrossDimension`): what each kind keeps, and a kind it cannot move.
use sunrise_core::geometry::Vec3;
use sunrise_core::position::ChunkPos;
use sunrise_gameplay::game::native_entity_refs::tests::{
    prepare_entity_ticking_neighborhood, with_resident_game,
};
use sunrise_gameplay_common::game::Dim;

/// A mod's `teleport_to_level` into another level carries an item and an arrow there as
/// vanilla's `Entity.teleportCrossDimension` does: recreated with their stack, thrower, owner
/// and motion (`Relative.DELTA`), gone from the source, and the old handle refused as a
/// removed entity's is (`Entity.teleport` returns null when `isRemoved`).
#[test]
#[ignore = "daily"]
fn a_mod_sends_an_item_and_an_arrow_to_another_level_with_their_motion() {
    with_resident_game(|game| {
        game.with_turn(|game, lp| {
        game.native_lifecycle.world_open_ready().unwrap();
        game.summon_with_nbt(
            lp, "minecraft:item",
            [0.5, 80.0, 0.5],
            r#"{Item:{id:"minecraft:diamond",count:7},Thrower:[I;1,2,3,4],Motion:[0.1d,0.2d,-0.3d]}"#,
        )
        .unwrap();
        game.summon_with_nbt(
            lp, "minecraft:arrow",
            [2.5, 80.0, 0.5],
            "{Owner:[I;5,6,7,8],Motion:[0.5d,0.0d,0.25d]}",
        )
        .unwrap();
        game.lan_assign_ids(lp);
        let thrower = Some([1, 2, 3, 4]);
        let owner = Some([5, 6, 7, 8]);
        let item = lp.common.lv
            .entities
            .dropped
            .iter()
            .find(|e| e.thrower == thrower)
            .unwrap()
            .core
            .id;
        let arrow = lp.common.lv
            .entities
            .projectiles
            .iter()
            .find(|p| p.owner_uuid == owner)
            .unwrap()
            .core
            .id;
        let (item, arrow) = (game.entity(lp, item).unwrap(), game.entity(lp, arrow).unwrap());
        let nether = "minecraft:the_nether";
        assert!(game.entity_teleport_to_level(lp, item, nether, [3.5, 70.0, -2.5], None));
        assert!(game.entity_teleport_to_level(lp, arrow, nether, [4.5, 71.0, -2.5], None));
        assert_eq!(lp.common.lv.dim(), Dim::Overworld);
        assert!(
            !lp.common.lv
                .entities
                .dropped
                .iter()
                .any(|e| e.thrower == thrower)
        );
        assert!(
            !lp.common.lv
                .entities
                .projectiles
                .iter()
                .any(|p| p.owner_uuid == owner)
        );
        assert!(!game.entity_teleport_to_level(lp, item, nether, [0.5, 70.0, 0.5], None));

        game.set_root_dim(lp, Dim::Nether).unwrap();
        let e = lp.common.lv
            .entities
            .dropped
            .iter()
            .find(|e| e.thrower == thrower)
            .unwrap();
        assert_eq!((&*e.stack.item, e.stack.count), ("minecraft:diamond", 7));
        assert_eq!(e.core.position, Vec3::new(3.5, 70.0, -2.5));
        assert_eq!(e.core.velocity, Vec3::new(0.1, 0.2, -0.3));
        let p = lp.common.lv
            .entities
            .projectiles
            .iter()
            .find(|p| p.owner_uuid == owner)
            .unwrap();
        assert_eq!(p.core.position, Vec3::new(4.5, 71.0, -2.5));
        assert_eq!(p.core.velocity, Vec3::new(0.5, 0.0, 0.25));
    });
    });
}

/// A mod's minecart keeps its motion into another level as `PositionMoveRotation.of(this)`
/// has it: `OldMinecartBehavior.getKnownMovement`, 0.4 at most along x and z.
#[test]
#[ignore = "daily"]
fn a_mod_sends_a_minecart_to_another_level_with_its_known_movement() {
    with_resident_game(|game| {
        game.with_turn(|game, lp| {
            game.native_lifecycle.world_open_ready().unwrap();
            game.summon_with_nbt(
                lp,
                "minecraft:minecart",
                [0.5, 80.0, 0.5],
                "{Motion:[0.3d,0.1d,-0.6d]}",
            )
            .unwrap();
            game.lan_assign_ids(lp);
            let cart = game
                .entity(lp, lp.common.lv.entities.carts[0].core.id)
                .unwrap();
            assert!(game.entity_teleport_to_level(
                lp,
                cart,
                "minecraft:the_nether",
                [3.5, 70.0, -2.5],
                None
            ));
            assert!(lp.common.lv.entities.carts.is_empty());
            game.set_root_dim(lp, Dim::Nether).unwrap();
            assert_eq!(lp.common.lv.entities.carts.len(), 1);
            assert_eq!(
                lp.common.lv.entities.carts[0].core.velocity,
                Vec3::new(0.3, 0.1, -0.4)
            );
        });
    });
}

/// Summons `kind` with `nbt` at 0.5 80 0.5 in the Overworld, where `id` finds it, and sends
/// it to 3.5 70 -2.5 in the Nether by a mod's `teleport_to_level`: the call is true and the
/// Overworld holds it no more. The Nether is left in place.
#[cfg(test)]
fn sent_to_the_nether(
    game: &mut sunrise_gameplay::game::ServerGame<'_>,
    lp: &mut sunrise_gameplay::game::server_side::ServerTurn,
    kind: &str,
    nbt: &str,
    id: impl Fn(&sunrise_gameplay::game::server_side::ServerTurn) -> Option<u32>,
) {
    game.native_lifecycle.world_open_ready().unwrap();
    game.summon_with_nbt(lp, kind, [0.5, 80.0, 0.5], nbt)
        .unwrap();
    game.lan_assign_ids(lp);
    let entity = game.entity(lp, id(lp).expect("summoned")).unwrap();
    assert!(game.entity_teleport_to_level(
        lp,
        entity,
        "minecraft:the_nether",
        [3.5, 70.0, -2.5],
        None
    ));
    assert!(id(lp).is_none(), "the Overworld still holds it");
    game.set_root_dim(lp, Dim::Nether).unwrap();
}

/// A primed TNT is recreated in the other level with its fuse and motion
/// (`PrimedTnt.restoreFrom`, `Relative.DELTA`).
#[test]
#[ignore = "daily"]
fn a_mod_sends_a_primed_tnt_to_another_level_with_its_fuse_and_motion() {
    with_resident_game(|game| {
        game.with_turn(|game, lp| {
            sent_to_the_nether(
                game,
                lp,
                "minecraft:tnt",
                "{fuse:200s,Motion:[0.1d,0.2d,-0.3d]}",
                |lp| lp.common.lv.entities.tnts.first().map(|t| t.core.id),
            );
            assert_eq!(lp.common.lv.entities.tnts.len(), 1);
            let tnt = &lp.common.lv.entities.tnts[0];
            assert_eq!(tnt.fuse, 200);
            assert_eq!(tnt.core.position, Vec3::new(3.5, 70.0, -2.5));
            assert_eq!(tnt.core.velocity, Vec3::new(0.1, 0.2, -0.3));
        });
    });
}

/// An experience orb is recreated in the other level with its value, count and motion.
#[test]
#[ignore = "daily"]
fn a_mod_sends_an_experience_orb_to_another_level_with_its_value_and_motion() {
    with_resident_game(|game| {
        game.with_turn(|game, lp| {
            sent_to_the_nether(
                game,
                lp,
                "minecraft:experience_orb",
                "{Value:7s,Count:2,Motion:[0.1d,0.2d,-0.3d]}",
                |lp| lp.common.lv.entities.orbs.first().map(|o| o.core.id),
            );
            assert_eq!(lp.common.lv.entities.orbs.len(), 1);
            let orb = &lp.common.lv.entities.orbs[0];
            assert_eq!((orb.value, orb.count), (7, 2));
            assert_eq!(orb.core.position, Vec3::new(3.5, 70.0, -2.5));
            assert_eq!(orb.core.velocity, Vec3::new(0.1, 0.2, -0.3));
        });
    });
}

/// A firework rocket is recreated in the other level with its stack, owner and motion
/// (`Projectile.restoreFrom`).
#[test]
#[ignore = "daily"]
fn a_mod_sends_a_firework_to_another_level_with_its_owner_and_motion() {
    with_resident_game(|game| {
        game.with_turn(|game, lp| {
        sent_to_the_nether(
            game,
            lp,
            "minecraft:firework_rocket",
            r#"{LifeTime:40,Owner:[I;5,6,7,8],Motion:[0.1d,0.2d,-0.3d],FireworksItem:{id:"minecraft:firework_rocket",count:1}}"#,
            |lp| lp.common.lv.entities.rockets.first().map(|r| r.core.id),
        );
        assert_eq!(lp.common.lv.entities.rockets.len(), 1);
        let rocket = &lp.common.lv.entities.rockets[0];
        assert_eq!(&*rocket.item.item, "minecraft:firework_rocket");
        assert_eq!(rocket.owner_uuid, Some([5, 6, 7, 8]));
        assert_eq!(rocket.core.position, Vec3::new(3.5, 70.0, -2.5));
        assert_eq!(rocket.core.velocity, Vec3::new(0.1, 0.2, -0.3));
    });
    });
}

/// A thrown trident is recreated in the other level with its stack and motion.
#[test]
#[ignore = "daily"]
fn a_mod_sends_a_trident_to_another_level_with_its_stack_and_motion() {
    with_resident_game(|game| {
        game.with_turn(|game, lp| {
            sent_to_the_nether(
                game,
                lp,
                "minecraft:trident",
                r#"{Motion:[0.1d,0.2d,-0.3d],item:{id:"minecraft:trident",count:1}}"#,
                |lp| lp.common.lv.entities.tridents.first().map(|t| t.core.id),
            );
            assert_eq!(lp.common.lv.entities.tridents.len(), 1);
            let trident = &lp.common.lv.entities.tridents[0];
            assert_eq!(&*trident.stack.item, "minecraft:trident");
            assert_eq!(trident.core.position, Vec3::new(3.5, 70.0, -2.5));
            assert_eq!(trident.core.velocity, Vec3::new(0.1, 0.2, -0.3));
        });
    });
}

/// Armor stands use Entity.teleportCrossDimension, keeping their position on arrival.
#[test]
#[ignore = "daily"]
fn a_mod_sends_an_armor_stand_to_another_level() {
    with_resident_game(|game| {
        game.with_turn(|game, lp| {
            game.native_lifecycle.world_open_ready().unwrap();
            game.summon_with_nbt(lp, "minecraft:armor_stand", [0.5, 80.0, 0.5], "{}")
                .unwrap();
            game.lan_assign_ids(lp);
            let stand = game
                .entity(lp, lp.common.lv.entities.armor_stands[0].core.id)
                .unwrap();
            assert!(game.entity_teleport_to_level(
                lp,
                stand,
                "minecraft:the_nether",
                [3.5, 70.0, -2.5],
                None
            ));
            assert!(lp.common.lv.entities.armor_stands.is_empty());
            game.set_root_dim(lp, Dim::Nether).unwrap();
            assert_eq!(lp.common.lv.entities.armor_stands.len(), 1);
            assert_eq!(
                lp.common.lv.entities.armor_stands[0].core.position,
                Vec3::new(3.5, 70.0, -2.5)
            );
        });
    });
}

#[test]
#[ignore = "daily"]
fn portal_arrival_effects_mod_items_merge_immediately() {
    run_portal_arrival_effects_mod_items_merge_immediately();
}

pub(crate) fn run_portal_arrival_effects_mod_items_merge_immediately() {
    with_resident_game(|game| {
        game.with_turn(|game, lp| {
            game.native_lifecycle.world_open_ready().unwrap();
            game.spawn_item_own(
                lp,
                sunrise_items::items::ItemStack::new("minecraft:diamond", 3),
                [0.5, 80.0, 0.5],
                10,
            );
            lp.common.lv.entities.dropped[0].age = 7;
            lp.common.lv.entities.dropped[0].core.velocity = Vec3::new(0.1, 0.2, -0.3);
            let item = game
                .entity(lp, lp.common.lv.entities.dropped[0].core.id)
                .unwrap();
            game.set_root_dim(lp, Dim::Nether).unwrap();
            prepare_entity_ticking_neighborhood(game, lp, ChunkPos::new(0, -1));
            game.spawn_item_own(
                lp,
                sunrise_items::items::ItemStack::new("minecraft:diamond", 5),
                [3.5, 70.0, -2.5],
                10,
            );
            lp.common.lv.entities.dropped[0].age = 41;
            let waiting = lp.common.lv.entities.dropped[0].core.id;
            game.set_root_dim(lp, Dim::Overworld).unwrap();
            assert!(game.entity_teleport_to_level(
                lp,
                item,
                "minecraft:the_nether",
                [3.5, 70.0, -2.5],
                None
            ));
            assert!(lp.common.lv.entities.dropped.is_empty());
            game.set_root_dim(lp, Dim::Nether).unwrap();
            assert_eq!(lp.common.lv.entities.dropped.len(), 1);
            let survivor = &lp.common.lv.entities.dropped[0];
            assert_eq!(survivor.core.id, waiting);
            assert_eq!(
                (survivor.stack.count, survivor.age, survivor.ticks),
                (8, 7, 0)
            );
        });
    });
}

#[test]
#[ignore = "daily"]
fn portal_arrival_effects_explicit_tnt_teleports_protect_portals() {
    run_portal_arrival_effects_explicit_tnt_teleports_protect_portals();
}

pub(crate) fn run_portal_arrival_effects_explicit_tnt_teleports_protect_portals() {
    for command in [false, true] {
        with_resident_game(|game| {
            game.with_turn(|game, lp| {
                game.build_registries();
                game.set_allow_commands(true);
                game.native_lifecycle.world_open_ready().unwrap();
                game.set_root_dim(lp, Dim::Nether).unwrap();
                prepare_entity_ticking_neighborhood(game, lp, ChunkPos::new(0, 0));
                game.set_root_dim(lp, Dim::Overworld).unwrap();
                game.summon_with_nbt(
                    lp,
                    "minecraft:tnt",
                    [0.5, 80.0, 0.5],
                    "{fuse:200s,NoGravity:1b}",
                )
                .unwrap();
                let old = lp.common.lv.entities.tnts[0].core.id;
                assert!(!lp.common.lv.entities.tnts[0].used_portal);
                if command {
                    assert!(game.run_command(
                        lp,
                        "execute in minecraft:the_nether run tp @e[type=minecraft:tnt] 8.5 70 8.5"
                    ));
                } else {
                    let entity = game.entity(lp, old).unwrap();
                    assert!(game.entity_teleport_to_level(
                        lp,
                        entity,
                        "minecraft:the_nether",
                        [8.5, 70.0, 8.5],
                        None,
                    ));
                }
                assert!(lp.common.lv.entities.tnts.is_empty());
                game.set_root_dim(lp, Dim::Nether).unwrap();
                assert_eq!(lp.common.lv.entities.tnts.len(), 1);
                assert_ne!(lp.common.lv.entities.tnts[0].core.id, old);
                assert!(lp.common.lv.entities.tnts[0].used_portal);
                crate::game::server_side::nether_portal::arrival_effects_tests::assert_tnt_blast(
                    game, lp, true,
                );
                game.summon_with_nbt(
                    lp,
                    "minecraft:tnt",
                    [8.5, 70.0, 8.5],
                    "{fuse:200s,NoGravity:1b}",
                )
                .unwrap();
                assert!(!lp.common.lv.entities.tnts[0].used_portal);
                crate::game::server_side::nether_portal::arrival_effects_tests::assert_tnt_blast(
                    game, lp, false,
                );
            });
        });
    }
}

use sunrise_gameplay_common::game::chat_common::ChatCommonGameExt1 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;
