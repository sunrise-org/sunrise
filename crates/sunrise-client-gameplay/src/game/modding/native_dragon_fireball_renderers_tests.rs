//! `register_entity_renderers` for dragon fireballs (#1296): a renderer registered for
//! `minecraft:dragon_fireball` draws in place of the camera-facing sprite, reading the shared
//! projectile payload; with no renderer the sprite is unchanged; an `Err` leaves that frame's
//! sprite as fallback; a panicking renderer is disabled for later frames.
use super::native_entity_renderers::{EntityRendererTable, RegisteredEntityRenderer};
use mod_api::__private::entity_types as vt;
use mod_api::{
    BlockEntityDrawContext, EntityRenderState, EntityRenderer, Hooks, RegisterEntityRenderersEvent,
    RegistrationContext,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};
use sunrise_client::mesher::Vertex;
use sunrise_core::geometry::Vec3;
use sunrise_sim::projectiles::{Projectile, ProjectileKind};
use sunrise_sim::store::key::EntityKey;
use sunrise_sim::store::occupant::ClientOccupant;

/// One stone quad a block wide, `height` blocks above the entity.
fn raised_quad(draw: &mut dyn BlockEntityDrawContext, height: f32) {
    let (low, high) = (height, height + 1.0);
    let corners = [
        [0.0, high, 0.0],
        [0.0, low, 0.0],
        [1.0, low, 0.0],
        [1.0, high, 0.0],
    ];
    draw.quad("block/stone", corners, [0.0, 0.0, 16.0, 16.0], 0xFF_FFFF);
}

/// What the fireball renderer last read.
#[derive(Default)]
struct Heard {
    state: Option<EntityRenderState>,
}

/// Draws a quad 100 blocks up and records the frame it read.
struct Paint(Arc<Mutex<Heard>>);
impl EntityRenderer for Paint {
    fn submit(
        &self,
        entity: &EntityRenderState,
        draw: &mut dyn BlockEntityDrawContext,
    ) -> Result<(), String> {
        self.0.lock().unwrap().state = Some(entity.clone());
        raised_quad(draw, 100.0);
        Ok(())
    }
}

/// Refuses its first call with an `Err`, then draws a quad 400 blocks up; `calls` counts the
/// calls.
#[derive(Default)]
struct Flaky {
    calls: AtomicU32,
}
impl Flaky {
    fn calls(&self) -> u32 {
        self.calls.load(Ordering::Relaxed)
    }
}
impl EntityRenderer for Flaky {
    fn submit(
        &self,
        _: &EntityRenderState,
        draw: &mut dyn BlockEntityDrawContext,
    ) -> Result<(), String> {
        let first = self.calls.fetch_add(1, Ordering::Relaxed) == 0;
        raised_quad(draw, 400.0);
        if first {
            return Err("refused its first frame".into());
        }
        Ok(())
    }
}

/// Panics on every call; `calls` counts the calls.
#[derive(Default)]
struct Panics {
    calls: AtomicU32,
}
impl Panics {
    fn calls(&self) -> u32 {
        self.calls.load(Ordering::Relaxed)
    }
}
impl EntityRenderer for Panics {
    fn submit(
        &self,
        _: &EntityRenderState,
        _: &mut dyn BlockEntityDrawContext,
    ) -> Result<(), String> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        panic!("fireball renderer panicked");
    }
}

/// The camera, north of the fireball and looking at it.
const CAMERA: glam::DVec3 = glam::DVec3::new(0.5, 64.0, -4.5);
/// The fireball's previous position.
const OLD_POS: [f64; 3] = [1.0, 64.0, 3.0];
/// The fireball's current position; at alpha 0.5 it draws at [1.5, 64.0, 3.0].
const POS: [f64; 3] = [2.0, 64.0, 3.0];
/// The interpolated pose relative to the camera.
const REL: [f32; 3] = [1.0, 0.0, 7.5];
const ALPHA: f64 = 0.5;
const FIXED_LIGHT: u32 = 240 | 240 << 8;

/// The vertex's fields, for a byte-for-byte comparison (`Vertex` is not `PartialEq`).
fn verts(out: &[Vertex]) -> Vec<([f32; 3], [f32; 2], u32, u32, u32, [i8; 4], [f32; 2])> {
    out.iter()
        .map(|v| (v.pos, v.uv, v.layer, v.color, v.light, v.normal, v.glint_uv))
        .collect()
}

fn fireball() -> Projectile {
    Projectile::new(
        ProjectileKind::DragonFireball,
        Vec3::new(OLD_POS[0], OLD_POS[1], OLD_POS[2]),
        None,
    )
}

/// Admits a dragon fireball replica under wire `wire`, its base at `POS` and its old pose at
/// `OLD_POS`.
fn admit_fireball(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    wire: u32,
) -> EntityKey {
    let old = Vec3::new(OLD_POS[0], OLD_POS[1], OLD_POS[2]);
    let pos = Vec3::new(POS[0], POS[1], POS[2]);
    let body = fireball();
    let bounds = body.bounds_at(pos);
    let key = game.admit_object_replica(lp, wire, vt::DRAGON_FIREBALL, pos, [0.0, 0.0], bounds);
    lp.common.lv.bodies.projectiles.insert(key, body);
    {
        let mut edit = game.client.replica_store.edit();
        edit.set_position(ClientOccupant(key), pos);
        edit.commit();
    }
    game.client.replicas.live_pose_mut(key).unwrap().old_pos = old;
    key
}

/// One frame of dragon fireballs, with the body admitted at `POS`.
fn fireball_frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    wire: u32,
) -> Vec<Vertex> {
    lp.common.lv.bodies.clear();
    admit_fireball(game, lp, wire);
    let mut out = Vec::new();
    game.dragon_fireball_geometry(lp, CAMERA, ALPHA, &mut out);
    out
}

/// Runs `check` on a client game with prepared resources and the scene's dragon fireball
/// renderer, resolved as the first load does. In a child process running only `test`: the
/// registrations are kept once per process.
fn in_scene(
    test: &str,
    check: impl FnOnce(
        &mut crate::game::ClientGame<'_>,
        &mut crate::game::ClientTurn,
        &Arc<Mutex<Heard>>,
        &Flaky,
        &Panics,
    ),
) {
    if std::env::var_os("SUNRISE_DRAGON_FIREBALL_RENDERERS_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("game::native_dragon_fireball_renderers_tests::{test}"),
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_DRAGON_FIREBALL_RENDERERS_CHILD", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let heard = Arc::new(Mutex::new(Heard::default()));
    let flaky = Arc::new(Flaky::default());
    let panics = Arc::new(Panics::default());
    struct CallScene(Arc<Mutex<Heard>>);
    #[mod_api::__subscriptions]
    impl Hooks for CallScene {
        fn register_entity_renderers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterEntityRenderersEvent<'_>,
        ) {
            event.renderers.register(
                "minecraft:dragon_fireball".into(),
                Arc::new(Paint(self.0.clone())),
            );
        }
    }
    struct RefuseScene(Arc<Flaky>);
    #[mod_api::__subscriptions]
    impl Hooks for RefuseScene {
        fn register_entity_renderers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterEntityRenderersEvent<'_>,
        ) {
            event
                .renderers
                .register("minecraft:dragon_fireball".into(), self.0.clone());
        }
    }
    struct PanicScene(Arc<Panics>);
    #[mod_api::__subscriptions]
    impl Hooks for PanicScene {
        fn register_entity_renderers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterEntityRenderersEvent<'_>,
        ) {
            event
                .renderers
                .register("minecraft:dragon_fireball".into(), self.0.clone());
        }
    }
    if test.starts_with("a_disabled") {
        let mods = vec![mod_api::ModEntry::new(
            "scene",
            Box::new(PanicScene(panics.clone())),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            crate::game::client_side::mods_client::register_entity_renderers(
                sunrise_gameplay_common::game::execution_role::ExecutionRole::Client,
            );
            super::native_entity_refs::tests::with_client_game(|game| {
                game.with_here(|game, lp| {
                    game.resolve_entity_renderers(lp);
                    check(game, lp, &heard, &flaky, &panics);
                })
            });
        });
        return;
    }
    if test.starts_with("a_failed") {
        let mods = vec![mod_api::ModEntry::new(
            "scene",
            Box::new(RefuseScene(flaky.clone())),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            crate::game::client_side::mods_client::register_entity_renderers(
                sunrise_gameplay_common::game::execution_role::ExecutionRole::Client,
            );
            super::native_entity_refs::tests::with_client_game(|game| {
                game.with_here(|game, lp| {
                    game.resolve_entity_renderers(lp);
                    check(game, lp, &heard, &flaky, &panics);
                })
            });
        });
        return;
    }
    let mods = vec![mod_api::ModEntry::new(
        "scene",
        Box::new(CallScene(heard.clone())),
    )]
    .into();
    mod_platform::testing::with_mods(mods, || {
        crate::game::client_side::mods_client::register_entity_renderers(
            sunrise_gameplay_common::game::execution_role::ExecutionRole::Client,
        );
        super::native_entity_refs::tests::with_client_game(|game| {
            game.with_here(|game, lp| {
                game.resolve_entity_renderers(lp);
                check(game, lp, &heard, &flaky, &panics);
            })
        });
    });
}

#[test]
fn a_registered_dragon_fireball_resolves_to_its_slot() {
    struct Mark(u32);
    impl EntityRenderer for Mark {
        fn submit(
            &self,
            _: &EntityRenderState,
            draw: &mut dyn BlockEntityDrawContext,
        ) -> Result<(), String> {
            draw.set_light(self.0);
            Ok(())
        }
    }
    #[derive(Default)]
    struct Light(u32);
    impl BlockEntityDrawContext for Light {
        fn set_light(&mut self, light: u32) {
            self.0 = light;
        }
        fn entity(&mut self, _: &mod_api::GuiEntity) -> Result<(), mod_api::GuiEntityError> {
            Err(mod_api::GuiEntityError::Unavailable)
        }
    }
    let dragon = Arc::new(Mark(701));
    let snowball = Arc::new(Mark(702));
    let registered = std::collections::BTreeMap::from([
        (
            "minecraft:dragon_fireball".to_owned(),
            RegisteredEntityRenderer::new(dragon.clone(), None),
        ),
        (
            "minecraft:snowball".to_owned(),
            RegisteredEntityRenderer::new(snowball, None),
        ),
    ]);
    let catalog = sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap();
    let known = |id: &str| ["minecraft:dragon_fireball", "minecraft:snowball"].contains(&id);
    let (table, unknown) =
        EntityRendererTable::resolve(&registered, &[], &Default::default(), &catalog, known);
    assert_eq!(unknown, Vec::<String>::new());
    let resolved = table.dragon_fireball().expect("the fireball slot");
    let state = mod_api::EntityRenderStateBuilder::new(1, 0.5, [0.0; 3], [0.0; 3]).build();
    let mut light = Light::default();
    resolved.renderer.submit(&state, &mut light).unwrap();
    assert_eq!(
        light.0, 701,
        "the dragon fireball renderer, not the sibling"
    );

    let (empty, unknown) = EntityRendererTable::resolve(
        &Default::default(),
        &[],
        &Default::default(),
        &catalog,
        known,
    );
    assert!(empty.dragon_fireball().is_none());
    assert_eq!(unknown, Vec::<String>::new());
}

#[test]
#[ignore = "daily"]
fn a_registered_dragon_fireball_draws_its_renderer_and_reads_the_payload() {
    in_scene(
        "a_registered_dragon_fireball_draws_its_renderer_and_reads_the_payload",
        |game, lp, heard, _, _| {
            lp.common.lv.bodies.clear();
            let key = admit_fireball(game, lp, 91);
            {
                let mut edit = game.client.replica_store.edit();
                if let Some((mut live, _)) = edit.turn_view(key) {
                    live.set_velocity(Vec3::new(0.25, -0.125, 1.5));
                    live.set_rotation(30.0, 10.0);
                }
                edit.commit();
            }
            let pose = game.client.replicas.live_pose_mut(key).unwrap();
            pose.old_yaw = 10.0;
            pose.old_pitch = -10.0;
            pose.tick_count = 6;
            let mut drawn = Vec::new();
            game.dragon_fireball_geometry(lp, CAMERA, ALPHA, &mut drawn);

            assert_eq!(drawn.len(), 4, "one quad and no sprite: {drawn:?}");
            for v in &drawn {
                assert!(
                    (REL[0]..=REL[0] + 1.0).contains(&v.pos[0]),
                    "quad x at the interpolated pose: {v:?}"
                );
                assert!(
                    (REL[1] + 100.0..=REL[1] + 101.0).contains(&v.pos[1]),
                    "quad y 100 blocks above the pose: {v:?}"
                );
                assert!(
                    (v.pos[2] - REL[2]).abs() < 1e-5,
                    "quad z at the pose: {v:?}"
                );
                assert_eq!(v.light, FIXED_LIGHT, "fixed full-sky light");
            }
            let state = heard
                .lock()
                .unwrap()
                .state
                .take()
                .expect("the renderer was asked");
            assert_eq!(state.id, 91);
            assert_eq!(state.partial, 0.5);
            assert_eq!(state.age, 6.5);
            assert_eq!(state.position, [1.5, 64.0, 3.0]);
            assert_eq!((state.yaw, state.pitch), (20.0, 0.0));
            assert_eq!(state.size, [1.0, 1.0]);
            assert_eq!(state.eye_height, 0.85);
            let expected_distance = 1.0_f64.powi(2) + 7.5_f64.powi(2);
            assert!((state.distance_to_camera_sq - expected_distance).abs() < 1e-9);
            assert!(state.living().is_none());
            let projectile = state.projectile().expect("shared projectile payload");
            assert!(projectile.item.is_none());
            assert!(projectile.effect_color.is_none());
            assert!(!projectile.critical);
            assert!(!projectile.in_ground);
            assert_eq!(projectile.shake, 0);
            assert!(!projectile.dangerous);
            assert_eq!(projectile.velocity, [0.25, -0.125, 1.5]);
        },
    );
}

#[test]
#[ignore = "daily"]
fn dragon_fireball_age_advances_from_the_client_tick_counter() {
    in_scene(
        "dragon_fireball_age_advances_from_the_client_tick_counter",
        |game, lp, heard, _, _| {
            lp.common.lv.bodies.clear();
            let key = admit_fireball(game, lp, 92);
            for (ticks, expected_age) in [(3, 3.5), (8, 8.5)] {
                game.client.replicas.live_pose_mut(key).unwrap().tick_count = ticks;
                let mut drawn = Vec::new();
                game.dragon_fireball_geometry(lp, CAMERA, ALPHA, &mut drawn);
                assert_eq!(drawn.len(), 4);
                let state = heard
                    .lock()
                    .unwrap()
                    .state
                    .take()
                    .expect("the renderer was asked");
                assert_eq!(state.age, expected_age);
                assert_eq!(
                    game.client.replica_store.base(key).unwrap().tick_count,
                    0,
                    "the base counter stays zero on client projectiles"
                );
            }
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_dragon_fireball_renderer_is_consulted_when_the_sprite_is_absent() {
    in_scene(
        "a_dragon_fireball_renderer_is_consulted_when_the_sprite_is_absent",
        |game, lp, heard, _, _| {
            let sprite = game
                .client
                .gui
                .atlas
                .sprites
                .remove("entity/enderdragon/dragon_fireball")
                .expect("the stock fireball sprite");
            let drawn = fireball_frame(game, lp, 93);
            assert_eq!(drawn.len(), 4, "the renderer still draws: {drawn:?}");
            assert!(
                drawn
                    .iter()
                    .all(|v| (REL[1] + 100.0..=REL[1] + 101.0).contains(&v.pos[1]))
            );
            assert!(
                heard.lock().unwrap().state.take().is_some(),
                "the renderer was asked without the sprite"
            );
            game.client
                .gui
                .atlas
                .sprites
                .insert("entity/enderdragon/dragon_fireball".into(), sprite);
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_disabled_dragon_fireball_renderer_falls_back_to_the_sprite() {
    in_scene(
        "a_disabled_dragon_fireball_renderer_falls_back_to_the_sprite",
        |game, lp, _, _, panics| {
            let first = fireball_frame(game, lp, 95);
            assert_eq!(panics.calls(), 1);
            assert_eq!(first.len(), 4, "the failing frame draws the sprite");
            assert!(
                first.iter().all(|v| v.light == FIXED_LIGHT),
                "the stock sprite keeps fixed full-sky light: {first:?}"
            );
            assert!(first.iter().all(|v| v.pos[1].abs() < 2.0));

            let second = fireball_frame(game, lp, 95);
            assert_eq!(panics.calls(), 1, "the panicking callback is disabled");
            assert_eq!(
                verts(&first),
                verts(&second),
                "every later frame draws the untouched stock sprite"
            );
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_failed_dragon_fireball_renderer_falls_back_to_the_sprite_for_that_frame_only() {
    in_scene(
        "a_failed_dragon_fireball_renderer_falls_back_to_the_sprite_for_that_frame_only",
        |game, lp, _, flaky, _| {
            let drawn = fireball_frame(game, lp, 96);
            assert_eq!(flaky.calls(), 1);
            assert_eq!(drawn.len(), 4, "the failing frame: the sprite: {drawn:?}");
            assert!(
                drawn.iter().all(|v| v.light == FIXED_LIGHT),
                "the stock sprite keeps fixed full-sky light: {drawn:?}"
            );
            assert!(
                drawn.iter().all(|v| v.pos[1].abs() < 2.0),
                "the failing frame keeps no raised quad: {drawn:?}"
            );
            let sprite = *game
                .client
                .gui
                .atlas
                .sprites
                .get("entity/enderdragon/dragon_fireball")
                .unwrap();
            assert_eq!(
                drawn.iter().map(|v| v.uv).collect::<Vec<_>>(),
                vec![
                    [sprite.u0, sprite.v1],
                    [sprite.u1, sprite.v1],
                    [sprite.u1, sprite.v0],
                    [sprite.u0, sprite.v0],
                ]
            );

            let drawn = fireball_frame(game, lp, 96);
            assert_eq!(flaky.calls(), 2, "asked again on the next frame");
            assert_eq!(drawn.len(), 4, "one quad and no sprite: {drawn:?}");
            assert!(
                drawn
                    .iter()
                    .all(|v| (REL[1] + 400.0..=REL[1] + 401.0).contains(&v.pos[1]))
            );
        },
    );
}

#[test]
#[ignore = "daily"]
fn an_unregistered_dragon_fireball_is_byte_identical_to_the_stock_sprite() {
    if std::env::var_os("SUNRISE_DRAGON_FIREBALL_RENDERERS_PLAIN").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "game::native_dragon_fireball_renderers_tests::an_unregistered_dragon_fireball_is_byte_identical_to_the_stock_sprite",
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_DRAGON_FIREBALL_RENDERERS_PLAIN", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    super::native_entity_refs::tests::with_client_game(|game| {
        game.with_here(|game, lp| {
            game.resolve_entity_renderers(lp);
            let first = fireball_frame(game, lp, 97);
            assert_eq!(first.len(), 4, "its stock sprite quad");
            assert!(
                first.iter().all(|v| v.light == FIXED_LIGHT),
                "fixed full-sky sprite light"
            );
            assert!(
                first
                    .iter()
                    .all(|v| v.color == 0xFFFF_FFFF && v.layer == 0 && v.pos[1].abs() < 2.0),
                "untinted stock sprite: {first:?}"
            );
            let second = fireball_frame(game, lp, 97);
            assert_eq!(
                verts(&first),
                verts(&second),
                "two frames of the same fireball match byte for byte"
            );

            lp.common.lv.bodies.clear();
            admit_fireball(game, lp, 98);
            let sprite = game
                .client
                .gui
                .atlas
                .sprites
                .remove("entity/enderdragon/dragon_fireball")
                .unwrap();
            let mut absent = Vec::new();
            game.dragon_fireball_geometry(lp, CAMERA, ALPHA, &mut absent);
            assert!(
                absent.is_empty(),
                "an unregistered fireball without its sprite returns early"
            );
            game.client
                .gui
                .atlas
                .sprites
                .insert("entity/enderdragon/dragon_fireball".into(), sprite);
        })
    });
}
