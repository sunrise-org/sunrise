use super::*;
use crate::mobs::world::with_prepared_built_test_world;
use std::sync::Arc;
use sunrise_core::geometry::border::BorderGeometry;

/// A zombie (0.6 by 1.95) whose side is on a wall at x = 4 is given an effect
/// that makes it 1.5 times as big: the effect resizes it at once
/// (`onEffectAdded`), and it ends its tick 0.45 from the wall. Outside a world
/// border the wall does not count (`findFreePosition` keeps the blocks
/// `isWithinBounds` holds): the zombie only keeps to its old middle.
#[test]
#[ignore = "daily"]
fn an_effects_scale_moves_a_mob_off_a_wall_inside_the_border() {
    let _effects = sunrise_game_data::potions::register_test_mod_effects();
    let stun = crate::brewing::effect("testfx:stun").unwrap().id;
    let build = |world: &mut crate::world::World,
                 registry: &sunrise_world::registry::BlockRegistry| {
        let chunk = Arc::new(crate::chunk::Chunk::empty(0, 0));
        world.chunks.insert((0, 0), chunk);
        let stone = registry.default_state("minecraft:stone").unwrap();
        for (y, z) in (62..68).flat_map(|y| (0..6).map(move |z| (y, z))) {
            world.set(4, y, z, stone).unwrap();
        }
    };
    let border = BorderGeometry::new([0.0, 0.0], 8.0, 29_999_984).unwrap();
    with_prepared_built_test_world(&[], build, |w, types| {
        let width = f64::from(0.6_f32 * 1.5);
        for (border, expected) in [(None, 4.0 - width / 2.0), (Some(&border), 3.7)] {
            let w = &MobWorld {
                border,
                ..w.clone()
            };
            let mut m = Mob::new(Arc::new(types.types["minecraft:zombie"].clone()), 0.0);
            let mut base = crate::mobs::living::test_base(&m, 1, Vec3::new(3.7, 64.0, 2.5));
            base.tick_count = 5;
            let mut synced = MobSyncedWork::for_mob(&m, None);
            synced.set_no_ai(true);
            synced.set_no_gravity(true);
            m.persistent = true;
            m.add_effect(&mut synced, stun, -1, 0);
            assert!((m.dims().0 - width).abs() < 1.0e-6);
            assert_eq!(base.position().x, 3.7);
            let old_pos = m.server_old().pos;
            let mut turn = MobTurn {
                mob: &mut m,
                base: &mut base,
                synced: &mut synced,
            };
            let mut level = crate::health::TestLevel::new(0);
            tick(&mut turn, old_pos, w, &mut level.level(), &mut Vec::new());
            let x = base.position().x;
            assert!((x - expected).abs() < 1.0e-5, "{x}, not {expected}");
        }
    });
}
