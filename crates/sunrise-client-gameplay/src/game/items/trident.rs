#[cfg(test)]
pub(in crate::game) mod tests {
    use crate::game::client_side::replicas::LivePose;
    use crate::game::client_side::trident_client::remote_tick;
    use sunrise_core::{
        geometry::{Aabb, Vec3},
        position::BlockPos,
    };
    use sunrise_sim::thrown_trident::ThrownTrident;
    use sunrise_sim::{mobs::Who, projectiles::ProjectileWorld};

    struct Air;
    impl ProjectileWorld for Air {
        fn clip(&self, _: Vec3, _: Vec3) -> Option<(Vec3, [i32; 3], [i32; 3])> {
            None
        }
        fn in_water(&self, _: Aabb) -> bool {
            false
        }
        fn targets(&self) -> &[(Who, Aabb)] {
            &[]
        }
    }

    #[test]
    #[ignore = "daily"]
    fn remote_trident_waits_for_a_non_self_move_to_leave_its_block() {
        crate::game::native_entity_refs::tests::with_client_game(|game| {
            game.with_here(|game, lp| {
                let rain = |_: BlockPos| false;
                let scene = game.client_arrow_scene(lp, &rain);
                let mut trident = ThrownTrident::remote(Vec3::new(0.5, 100.0, 0.5), 0.0, 0.0);
                trident.in_ground = true;
                let (mut position, mut velocity) =
                    (Vec3::new(0.5, 100.0, 0.5), Vec3::new(1.0, -2.0, 3.0));
                let mut pose = LivePose::new(position, 0.0, 0.0);
                let mut events = Vec::new();
                let discarded = remote_tick(
                    &mut trident,
                    &mut pose,
                    (&mut position, &mut velocity),
                    &scene,
                    &Air,
                    None,
                    &mut events,
                );
                assert!(!discarded);
                assert!(trident.in_ground);
                assert_eq!(velocity, Vec3::new(1.0, -2.0, 3.0));
            });
        });
    }
}
