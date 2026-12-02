use crate::game::commands::Target;
use sunrise_core::geometry::{Aabb, Vec3};

#[derive(Clone, Copy)]
pub enum TrackedTarget {
    Stand(u32),
    Painting(u32),
    Frame(u32),
    Cushion(u32),
    Falling(u32),
    ExplicitKnot(u32),
    NaturalKnot { id: u32, pig_id: u32 },
}

pub fn clear_entities(
    game: &mut crate::game::ServerGame<'_>,
    lp: &mut crate::game::server_side::ServerTurn,
) {
    lp.common.lv.entities.mobs.clear();
    lp.common.lv.entities.dropped.clear();
    lp.common.lv.entities.boats.clear();
    lp.common.lv.entities.carts.clear();
    lp.common.lv.entities.armor_stands.clear();
    lp.common.lv.entities.tnts.clear();
    lp.common.lv.entities.falling.clear();
    lp.common.lv.entities.orbs.clear();
    lp.common.lv.entities.projectiles.clear();
    lp.common.lv.entities.rockets.clear();
    lp.common.lv.entities.tridents.clear();
    lp.common.lv.entities.item_frames.clear();
    lp.common.lv.entities.paintings.clear();
    lp.common.lv.entities.cushions.clear();
    lp.lv.others.0.clear();
    lp.lv.knot_state.knot_ids.clear();
    lp.lv.knot_state.broken_knots.clear();
    lp.common.lv.entities.knots.clear();
    game.reset_entity_residency(lp);
    game.bind_local_player_residency(lp);
}

pub fn summon_target(
    game: &mut crate::game::ServerGame<'_>,
    lp: &mut crate::game::server_side::ServerTurn,
    target: &str,
) -> TrackedTarget {
    match target {
        "armor_stand" => {
            assert!(game.run_command(lp, "summon minecraft:armor_stand 3.5 64.0 4.5 {}"));
            TrackedTarget::Stand(lp.common.lv.entities.armor_stands.last().unwrap().core.id)
        }
        "armor_stand_equipped" => {
            assert!(game.run_command(lp,
                r#"summon minecraft:armor_stand 3.5 64.0 4.5 {equipment:{head:{id:"minecraft:iron_helmet",count:1}}}"#
            ));
            TrackedTarget::Stand(lp.common.lv.entities.armor_stands.last().unwrap().core.id)
        }
        "armor_stand_marker" => {
            assert!(game.run_command(lp, "summon minecraft:armor_stand 3.5 64.0 4.5 {Marker:1b}"));
            TrackedTarget::Stand(lp.common.lv.entities.armor_stands.last().unwrap().core.id)
        }
        "armor_stand_small" | "armor_stand_small_high" => {
            assert!(game.run_command(lp, "summon minecraft:armor_stand 3.5 64.0 4.5 {Small:1b}"));
            TrackedTarget::Stand(lp.common.lv.entities.armor_stands.last().unwrap().core.id)
        }
        "armor_stand_nogravity" => {
            assert!(game.run_command(
                lp,
                "summon minecraft:armor_stand 3.5 64.0 4.5 {NoGravity:1b}"
            ));
            TrackedTarget::Stand(lp.common.lv.entities.armor_stands.last().unwrap().core.id)
        }
        "armor_stand_invisible" => {
            assert!(game.run_command(
                lp,
                "summon minecraft:armor_stand 3.5 64.0 4.5 {Invisible:1b}"
            ));
            TrackedTarget::Stand(lp.common.lv.entities.armor_stands.last().unwrap().core.id)
        }
        "painting" => {
            assert!(game.run_command(lp,
                r#"summon minecraft:painting 3.5 64.5 4.5 {block_pos:[I;3,64,4],facing:1b,variant:"minecraft:kebab"}"#
            ));
            TrackedTarget::Painting(lp.common.lv.entities.paintings.last().unwrap().id)
        }
        "item_frame" => {
            assert!(game.run_command(lp,
                r#"summon minecraft:item_frame 3.5 64.5 4.5 {block_pos:[I;3,64,4],Facing:4b,Item:{id:"minecraft:diamond",count:1}}"#
            ));
            TrackedTarget::Frame(lp.common.lv.entities.item_frames.last().unwrap().id)
        }
        "item_frame_empty" => {
            assert!(game.run_command(
                lp,
                "summon minecraft:item_frame 3.5 64.5 4.5 {block_pos:[I;3,64,4],Facing:4b}"
            ));
            TrackedTarget::Frame(lp.common.lv.entities.item_frames.last().unwrap().id)
        }
        "item_frame_fixed" => {
            assert!(game.run_command(lp,
                r#"summon minecraft:item_frame 3.5 64.5 4.5 {block_pos:[I;3,64,4],Facing:4b,Fixed:1b,Item:{id:"minecraft:diamond",count:1}}"#
            ));
            TrackedTarget::Frame(lp.common.lv.entities.item_frames.last().unwrap().id)
        }
        "glow_item_frame" => {
            assert!(game.run_command(lp,
                r#"summon minecraft:glow_item_frame 3.5 64.5 4.5 {block_pos:[I;3,64,4],Facing:4b,Item:{id:"minecraft:diamond",count:1}}"#
            ));
            TrackedTarget::Frame(lp.common.lv.entities.item_frames.last().unwrap().id)
        }
        "glow_item_frame_empty" => {
            assert!(game.run_command(
                lp,
                "summon minecraft:glow_item_frame 3.5 64.5 4.5 {block_pos:[I;3,64,4],Facing:4b}"
            ));
            TrackedTarget::Frame(lp.common.lv.entities.item_frames.last().unwrap().id)
        }
        "leash_knot" => {
            assert!(game.run_command(lp, "summon minecraft:leash_knot 3.5 64.375 4.5 {}"));
            TrackedTarget::ExplicitKnot(lp.lv.others.0.last().unwrap().id)
        }
        "leash_knot_tied" => {
            assert!(game.run_command(
                lp,
                "summon minecraft:pig 3.5 64.0 6.5 {NoAI:1b,Silent:1b,leash:[I;3,64,4]}"
            ));
            let pig_id = lp.common.lv.entities.mobs.last().unwrap().core.id;
            game.tick_server(lp, false).unwrap();
            let id = *lp
                .lv
                .knot_state
                .knot_ids
                .get(&[3, 64, 4])
                .expect("natural leash knot created on fence");
            TrackedTarget::NaturalKnot { id, pig_id }
        }
        "falling_block" => {
            assert!(game.run_command(lp,
                r#"summon minecraft:falling_block 3.5 65.0 4.5 {BlockState:"minecraft:sand",Time:1,Motion:[0.0d,0.0d,0.0d]}"#
            ));
            TrackedTarget::Falling(lp.common.lv.entities.falling.last().unwrap().core.id)
        }
        "cushion" => {
            assert!(game.run_command(
                lp,
                r#"summon minecraft:cushion 3.5 64.0 4.5 {block_pos:[I;3,64,4],color:"white"}"#
            ));
            TrackedTarget::Cushion(lp.common.lv.entities.cushions.last().unwrap().id)
        }
        other => panic!("unexpected witness target {other}"),
    }
}

pub fn target_alive(
    _game: &crate::game::ServerGame<'_>,
    lp: &crate::game::server_side::ServerTurn,
    target: TrackedTarget,
) -> bool {
    match target {
        TrackedTarget::Stand(id) => lp
            .common
            .lv
            .entities
            .armor_stands
            .iter()
            .any(|a| a.core.id == id),
        TrackedTarget::Painting(id) => lp.common.lv.entities.paintings.iter().any(|p| p.id == id),
        TrackedTarget::Frame(id) => lp.common.lv.entities.item_frames.iter().any(|f| f.id == id),
        TrackedTarget::Cushion(id) => lp.common.lv.entities.cushions.iter().any(|c| c.id == id),
        TrackedTarget::Falling(id) => lp
            .common
            .lv
            .entities
            .falling
            .iter()
            .any(|f| f.core.id == id),
        TrackedTarget::ExplicitKnot(id) => lp.lv.others.0.iter().any(|o| o.id == id),
        TrackedTarget::NaturalKnot { id, .. } => {
            lp.common.lv.entities.knots.iter().any(|k| k.id == id)
        }
    }
}

pub fn target_bounds(
    game: &crate::game::ServerGame<'_>,
    lp: &crate::game::server_side::ServerTurn,
    target: TrackedTarget,
) -> Aabb {
    match target {
        TrackedTarget::Stand(id) => {
            let a = lp
                .common
                .lv
                .entities
                .armor_stands
                .iter()
                .find(|a| a.core.id == id)
                .unwrap();
            if a.marker {
                Aabb::new(a.core.position, a.core.position)
            } else {
                a.bounds()
            }
        }
        TrackedTarget::Painting(id) => game
            .selector_target_bounds(lp, Target::Painting(id))
            .expect("painting bounds"),
        TrackedTarget::Frame(id) => game
            .selector_target_bounds(lp, Target::Frame(id))
            .expect("frame bounds"),
        TrackedTarget::Cushion(id) => game
            .selector_target_bounds(lp, Target::Cushion(id))
            .expect("cushion bounds"),
        TrackedTarget::Falling(id) => game
            .selector_target_bounds(lp, Target::Falling(id))
            .expect("falling block bounds"),
        TrackedTarget::ExplicitKnot(id) => {
            let o = lp.lv.others.0.iter().find(|o| o.id == id).unwrap();
            let b = sunrise_core::position::BlockPos::containing(o.position);
            let k = sunrise_sim::mobs::leash::knot_state([b.x, b.y, b.z]);
            let half = k.width / 2.0;
            Aabb::new(
                Vec3::new(k.position.x - half, k.position.y, k.position.z - half),
                Vec3::new(
                    k.position.x + half,
                    k.position.y + k.height,
                    k.position.z + half,
                ),
            )
        }
        TrackedTarget::NaturalKnot { id, .. } => game
            .selector_target_bounds(lp, Target::Knot(id))
            .expect("natural knot bounds"),
    }
}

use sunrise_gameplay_common::game::player_identity::PlayerIdentityGameExt1 as _;
