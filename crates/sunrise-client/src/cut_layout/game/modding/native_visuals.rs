#![cfg(test)]
#[cfg(test)]
mod tests {
    use sunrise_client_gameplay::game::client_side::native_visuals::rim_target_valid;
    use sunrise_world::registry::BlockStateId;

    /// A rim and a light a mod builds with their constructors and pushes from `visuals` reach
    /// the frame: the rim as outline edges in its colour and width, the light in its colour.
    #[test]
    #[ignore = "daily"]
    fn a_mod_built_rim_and_light_reach_the_frame() {
        use mod_api::{BlockRim, ClientHost, ColoredLight, Hooks, ModEntry, VisualsEvent};
        use mod_platform::testing::with_mods;

        struct Mod;
        #[mod_api::__subscriptions]
        impl Hooks for Mod {
            fn visuals(&self, _: &dyn ClientHost, event: &mut VisualsEvent<'_>) {
                event.rims.push(BlockRim::new([1, 64, 1], 0xFF00_FF00, 2.0));
                let light = ColoredLight::new([1.5, 65.5, 1.5], 0xFF0000, 4.0, 0.5);
                event.lights.push(light);
            }
        }
        let mods: mod_api::Mods = vec![ModEntry::new("visual", Box::new(Mod))].into();
        with_mods(mods, || {
            crate::game::server_side::native_entity_refs::tests::with_client_game(|game| {
                let stone = game
                    .pack
                    .assets
                    .registry
                    .default_state("minecraft:stone")
                    .unwrap();
                let mut chunk = sunrise_level::chunk::Chunk::empty(0, 0);
                chunk.lit = true;
                game.world.chunks.insert((0, 0), std::sync::Arc::new(chunk));
                game.world.set(1, 64, 1, stone).unwrap();
                let mut player = sunrise_sim::motion::PlayerMotion::new(
                    game.motion,
                    sunrise_core::geometry::Vec3::ZERO,
                );
                player.position = sunrise_core::geometry::Vec3::new(0.5, 65.0, 0.5);
                game.player = Some(player);

                let mut lines = Vec::new();
                let camera = glam::DVec3::new(0.5, 66.0, 0.5);
                let lights = game.native_frame_visuals(0.0, &mut lines).finish(camera);
                assert_eq!(lines.len(), 12, "a full block's twelve edges");
                assert!(
                    lines
                        .iter()
                        .all(|l| l.color == 0xFF00_FF00 && l.width == 2.0)
                );
                assert_eq!(lights, [[[1.0, -0.5, 1.0, 4.0], [1.0, 0.0, 0.0, 0.5]]]);
            });
        });
    }

    #[test]
    fn ordinary_loaded_blocks_can_have_rims() {
        let air = BlockStateId(0);
        let stone = BlockStateId(1); // No emission requirement.
        assert!(rim_target_valid(true, stone, air));
        assert!(!rim_target_valid(false, stone, air));
        assert!(!rim_target_valid(true, air, air));
    }

    /// Two `visuals` listeners share the single 16-light / 96-block selection without per-listener
    /// truncation or RGB filtering, clamping levels > 15 and ignoring NaN / level 0 / out-of-reach;
    /// stopping submission or closing the world clears `dynamic_lights`.
    #[test]
    #[ignore = "daily"]
    fn visuals_v2_two_listeners_share_selection_and_clear_on_disable() {
        use mod_api::{ClientHost, DynamicLight, Hooks, ModEntry, VisualsEvent};
        use mod_platform::testing::with_mods;
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        struct Listener {
            active: Arc<AtomicBool>,
            offset: usize,
            add_invalid: bool,
        }
        #[mod_api::__subscriptions]
        impl Hooks for Listener {
            fn visuals(&self, _: &dyn ClientHost, event: &mut VisualsEvent<'_>) {
                if !self.active.load(Ordering::Relaxed) {
                    return;
                }
                for i in 0..12 {
                    let dist = (i * 2 + self.offset) as f64;
                    event
                        .block_lights
                        .push(DynamicLight::new([dist, 64.0, 0.0], 12));
                }
                if self.add_invalid {
                    // Ignored: NaN position, level 0, beyond 96 blocks; clamped: level 25 -> 15.
                    event
                        .block_lights
                        .push(DynamicLight::new([f64::NAN, 64.0, 0.0], 15));
                    event
                        .block_lights
                        .push(DynamicLight::new([0.5, 64.0, 0.0], 0));
                    event
                        .block_lights
                        .push(DynamicLight::new([97.0, 64.0, 0.0], 15));
                    event
                        .block_lights
                        .push(DynamicLight::new([0.25, 64.0, 0.0], 25));
                }
            }
        }

        let active = Arc::new(AtomicBool::new(true));
        let mods: mod_api::Mods = vec![
            ModEntry::new(
                "lights_a",
                Box::new(Listener {
                    active: Arc::clone(&active),
                    offset: 1,
                    add_invalid: true,
                }),
            ),
            ModEntry::new(
                "lights_b",
                Box::new(Listener {
                    active: Arc::clone(&active),
                    offset: 2,
                    add_invalid: false,
                }),
            ),
        ]
        .into();

        with_mods(mods, || {
            crate::game::server_side::native_entity_refs::tests::with_client_game(|game| {
                let mut player = sunrise_sim::motion::PlayerMotion::new(
                    game.motion,
                    sunrise_core::geometry::Vec3::ZERO,
                );
                player.position = sunrise_core::geometry::Vec3::new(0.0, 64.0, 0.0);
                game.player = Some(player);

                let camera = glam::DVec3::new(0.0, 64.0, 0.0);
                let mut lines = Vec::new();
                let visuals = game.native_frame_visuals(0.5, &mut lines);
                let mut selected = Vec::new();
                visuals.finish_block_lights(camera, &mut selected);

                assert_eq!(selected.len(), sunrise_client::dynamic_light::MAX);
                // Nearest is [0.25, 64, 0] with level clamped from 25 to 15.
                assert_eq!(selected[0], [0.25, 0.0, 0.0, 15.0]);
                // Next 15 come interleaved from both listeners (x = 1..=15), proving neither
                // listener was truncated at 8 or 16 and the second did not erase the first.
                for (slot, x) in (1..16).enumerate() {
                    assert_eq!(selected[slot + 1], [x as f32, 0.0, 0.0, 12.0]);
                }

                // Turning sources off clears the selected lights.
                active.store(false, Ordering::Relaxed);
                let visuals = game.native_frame_visuals(0.5, &mut lines);
                visuals.finish_block_lights(camera, &mut selected);
                assert!(selected.is_empty());
            });
        });
    }

    /// `visuals` v2 sees this frame's extracted camera, receives the world interpolation fraction
    /// separately from `camera.partial_tick` (including when the world is frozen), and both rims
    /// and dynamic block lights reach the rendered `Frame` and clear when disabled.
    #[test]
    #[ignore = "daily"]
    fn visuals_v2_sees_this_frame_camera_world_partial_tick_and_frozen_world() {
        use mod_api::{BlockRim, ClientHost, DynamicLight, Hooks, ModEntry, VisualsEvent};
        use mod_platform::testing::with_mods;
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        };

        #[derive(Default)]
        struct Seen {
            camera_pos: Option<[f64; 3]>,
            camera_partial: Option<f32>,
            world_partial: Option<f32>,
        }

        struct ProbeMod {
            enabled: Arc<AtomicBool>,
            seen: Arc<Mutex<Seen>>,
        }
        #[mod_api::__subscriptions]
        impl Hooks for ProbeMod {
            fn visuals(&self, host: &dyn ClientHost, event: &mut VisualsEvent<'_>) {
                let cam = host.camera();
                let mut seen = self.seen.lock().unwrap();
                seen.camera_pos = cam.as_ref().map(|c| c.position);
                seen.camera_partial = cam.as_ref().map(|c| c.partial_tick);
                seen.world_partial = Some(event.partial_tick);
                if !self.enabled.load(Ordering::Relaxed) {
                    return;
                }
                event.rims.push(BlockRim::new([1, 64, 1], 0xFF00_FF00, 2.0));
                // Moving light interpolated by world partial_tick (0 -> 2 along x).
                let x = 2.0 * f64::from(event.partial_tick);
                event
                    .block_lights
                    .push(DynamicLight::new([x, 65.0, 2.0], 14));
            }
        }

        let enabled = Arc::new(AtomicBool::new(true));
        let seen = Arc::new(Mutex::new(Seen::default()));
        let mods: mod_api::Mods = vec![ModEntry::new(
            "visual_probe",
            Box::new(ProbeMod {
                enabled: Arc::clone(&enabled),
                seen: Arc::clone(&seen),
            }),
        )]
        .into();

        with_mods(mods, || {
            crate::game::server_side::native_entity_refs::tests::with_client_game(|game| {
                let _event_loop =
                    sunrise_client_gameplay::game::native_hooks::particle_count_tests::frame_scene(
                        game,
                    );
                let stone = game
                    .pack
                    .assets
                    .registry
                    .default_state("minecraft:stone")
                    .unwrap();
                game.world.set(1, 64, 1, stone).unwrap();

                // Moving camera while world is frozen: tick() + end_frame(false) freezes the
                // world timer (world_partial == 1.0), then advance(30ms) advances camera_partial to 0.6.
                game.common.clock = sunrise_sim::clock::FixedStep::client();
                game.common.clock.set_frozen(true);
                assert!(!game.common.clock.world_runs());
                game.common.clock.end_frame(false);
                game.common
                    .clock
                    .advance(std::time::Duration::from_millis(30), 50.0);
                game.common.previous_position = sunrise_core::geometry::Vec3::new(0.0, 64.0, 0.0);
                game.common.player.as_mut().unwrap().position =
                    sunrise_core::geometry::Vec3::new(4.0, 64.0, 0.0);

                let mut seen_frame_camera = None;
                let mut seen_lights = Vec::new();
                let mut seen_debug_lines = 0usize;
                game.render_with(|_, frame| {
                    seen_frame_camera = Some(frame.camera.to_array());
                    seen_lights = frame.dynamic_lights.to_vec();
                    seen_debug_lines = frame.debug_lines.len();
                    Ok(true)
                })
                .unwrap();

                let observed = seen.lock().unwrap();
                assert_eq!(
                    observed.camera_pos, seen_frame_camera,
                    "visuals must observe this frame's extracted camera"
                );
                assert!(
                    (observed.world_partial.unwrap() - 1.0).abs() < 1e-5,
                    "frozen world passes 1.0 world partial_tick: {:?}",
                    observed.world_partial
                );
                assert!(
                    (observed.camera_partial.unwrap() - 0.6).abs() < 1e-5,
                    "camera.partial_tick advances to 0.6 independently of frozen world: {:?}",
                    observed.camera_partial
                );
                assert!(
                    seen_debug_lines >= 12,
                    "rims appended in visuals must reach this frame's debug_lines"
                );
                assert_eq!(seen_lights.len(), 1);
                let cam = seen_frame_camera.unwrap();
                assert!((seen_lights[0][0] - (2.0 - cam[0]) as f32).abs() < 1e-3);
                assert_eq!(seen_lights[0][3], 14.0);
                drop(observed);

                // Turning the light off clears frame.dynamic_lights on the next frame.
                enabled.store(false, Ordering::Relaxed);
                game.render_with(|_, frame| {
                    assert!(
                        frame.dynamic_lights.is_empty(),
                        "disabling dynamic lights must clear Frame::dynamic_lights"
                    );
                    Ok(true)
                })
                .unwrap();
            });
        });
    }

    /// Client tracked dropped-item stack reads and living equipment reads follow real server
    /// packets (including item components and slot updates), become `None` on removal, and keep
    /// local-player-only living reads (`health`, `max_health`, `absorption`, `attribute_value`)
    /// returning `None` for non-local entities.
    #[test]
    #[ignore = "daily"]
    fn client_tracked_item_entity_and_living_equipment_follow_packets_and_removal() {
        use mod_api::{
            EquipmentSlot, Hand,
            prelude::{EntitiesHost as _, ItemEntitiesHost as _, LivingHost as _},
        };
        use sunrise_protocol::{
            connection::Pipe,
            entity_data::Value,
            item::{Component, Stack},
            packets::play::{self, Clientbound as C},
        };

        crate::game::server_side::native_entity_refs::tests::with_client_game(|game| {
            let (client, _server) = Pipe::pair();
            game.connect_local(client, "ClientEntityEquipmentTest")
                .unwrap();
            let remote = game.client.remote.as_mut().unwrap();
            remote.logged_in = true;
            remote.entity_id = 7;

            let entity_type_id = |g: &sunrise_client_gameplay::game::ClientGame<'_>, name: &str| {
                g.client
                    .remote
                    .as_ref()
                    .unwrap()
                    .builtin
                    .get("minecraft:entity_type")
                    .unwrap()
                    .id(name)
                    .unwrap()
            };
            let item_protocol_id = |g: &sunrise_client_gameplay::game::ClientGame<'_>,
                                    name: &str| {
                g.client
                    .remote
                    .as_ref()
                    .unwrap()
                    .builtin
                    .get("minecraft:item")
                    .unwrap()
                    .id(name)
                    .unwrap()
            };

            let item_kind = entity_type_id(game, "minecraft:item");
            let zombie_kind = entity_type_id(game, "minecraft:zombie");
            let stand_kind = entity_type_id(game, "minecraft:armor_stand");
            let torch_id = item_protocol_id(game, "minecraft:torch");
            let lantern_id = item_protocol_id(game, "minecraft:lantern");
            let glowstone_id = item_protocol_id(game, "minecraft:glowstone");

            for (id, kind, pos) in [
                (21, item_kind, [2.0, 64.0, 2.0]),
                (22, zombie_kind, [4.0, 64.0, 2.0]),
                (23, stand_kind, [6.0, 64.0, 2.0]),
            ] {
                game.handle_packet(C::AddEntity(play::AddEntity {
                    id,
                    uuid: id as u128,
                    kind,
                    position: pos,
                    velocity: [0.0; 3],
                    yaw: 0,
                    pitch: 0,
                    head_yaw: 0,
                    data: 0,
                }))
                .unwrap();
            }

            // Send dropped item stack with a component (damage = 3) via SetEntityData (index 8).
            let mut dropped_stack = Stack::new(torch_id, 5);
            dropped_stack
                .added
                .push((sunrise_protocol::item::component::DAMAGE, Component::Int(3)));
            game.handle_packet(C::SetEntityData(play::SetEntityData {
                id: 21,
                values: vec![(8, 7, Value::Item(Some(dropped_stack)))],
            }))
            .unwrap();

            // Send zombie main-hand lantern (with damage component) and off-hand glowstone.
            let mut lantern_stack = Stack::new(lantern_id, 1);
            lantern_stack
                .added
                .push((sunrise_protocol::item::component::DAMAGE, Component::Int(7)));
            game.handle_packet(C::SetEquipment(play::SetEquipment {
                id: 22,
                slots: vec![
                    (0, Some(lantern_stack)),
                    (1, Some(Stack::new(glowstone_id, 2))),
                ],
            }))
            .unwrap();

            // Send armor stand main-hand torch.
            game.handle_packet(C::SetEquipment(play::SetEquipment {
                id: 23,
                slots: vec![(0, Some(Stack::new(torch_id, 1)))],
            }))
            .unwrap();

            let dropped_ref = game.entity(21).unwrap();
            let zombie_ref = game.entity(22).unwrap();
            let stand_ref = game.entity(23).unwrap();

            // Wrong-kind narrowing stays None.
            assert!(game.item_entity(zombie_ref).is_none());
            assert!(game.living(dropped_ref).is_none());

            // Dropped item stack + component read.
            let item_ent = game.item_entity(dropped_ref).expect("tracked item entity");
            let projected = item_ent
                .with_stack(game, |view| {
                    assert_eq!(view.item().id(game), Some("minecraft:torch"));
                    assert_eq!(view.count(), 5);
                    view.project().unwrap()
                })
                .expect("dropped stack");
            assert_eq!(projected.damage(), 3);

            // Zombie equipment read (main hand + off hand + components).
            let zombie_living = game.living(zombie_ref).expect("tracked zombie living");
            let zombie_main = zombie_living
                .with_hand_item(game, Hand::Main, |view| {
                    assert_eq!(view.item().id(game), Some("minecraft:lantern"));
                    view.project().unwrap()
                })
                .expect("zombie main hand");
            assert_eq!(zombie_main.damage(), 7);
            assert_eq!(
                zombie_living.with_hand_item(game, Hand::Off, |v| v.item().id(game)),
                Some(Some("minecraft:glowstone"))
            );

            // Armor stand equipment read.
            let stand_living = game.living(stand_ref).expect("tracked stand living");
            assert_eq!(
                stand_living.with_equipment(game, EquipmentSlot::MainHand, |v| v.item().id(game)),
                Some(Some("minecraft:torch"))
            );

            // Local-player-only reads must NOT be widened to tracked mobs or armor stands.
            assert_eq!(zombie_living.health(game), None);
            assert_eq!(zombie_living.max_health(game), None);
            assert_eq!(zombie_living.absorption(game), None);
            assert_eq!(
                zombie_living.attribute_value(game, "minecraft:max_health"),
                None
            );
            assert_eq!(stand_living.health(game), None);
            assert_eq!(stand_living.max_health(game), None);

            // Live packet update: swap dropped stack to glowstone and clear zombie main hand.
            game.handle_packet(C::SetEntityData(play::SetEntityData {
                id: 21,
                values: vec![(8, 7, Value::Item(Some(Stack::new(glowstone_id, 1))))],
            }))
            .unwrap();
            game.handle_packet(C::SetEquipment(play::SetEquipment {
                id: 22,
                slots: vec![(0, None)],
            }))
            .unwrap();
            assert_eq!(
                item_ent.with_stack(game, |v| v.item().id(game)),
                Some(Some("minecraft:glowstone"))
            );
            assert_eq!(
                zombie_living.with_hand_item(game, Hand::Main, |v| v.item().id(game)),
                None
            );

            // Removal makes all tracked handles unavailable.
            game.handle_packet(C::RemoveEntities(play::RemoveEntities {
                ids: vec![21, 22, 23],
            }))
            .unwrap();
            assert!(game.item_entity(dropped_ref).is_none());
            assert!(item_ent.with_stack(game, |v| v.count()).is_none());
            assert!(game.living(zombie_ref).is_none());
            assert!(
                zombie_living
                    .with_hand_item(game, Hand::Off, |v| v.count())
                    .is_none()
            );
            assert!(game.living(stand_ref).is_none());
        });
    }
}
