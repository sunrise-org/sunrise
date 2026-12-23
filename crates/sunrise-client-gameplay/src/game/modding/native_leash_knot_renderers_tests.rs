//! `register_entity_renderers` for leash knots (#1296): a renderer registered for
//! `minecraft:leash_knot` draws in place of the knot model, reading the fence; with no renderer
//! the knot geometry is unchanged; an `Err` leaves the model for just that draw; the ropes stay
//! vanilla either way.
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
use sunrise_core::geometry::{Aabb, Vec3};
use sunrise_gameplay_common::leash_knot::Knot;

/// One stone quad a block wide, `height` blocks above the entity.
fn raised_quad(draw: &mut dyn BlockEntityDrawContext, height: f32) {
    let (low, high) = (height, height + 1.0);
    let corners = [
        [0.0, high, 0.0],
        [0.0, low, 0.0],
        [1.0, low, 0.0],
        [1.0, high, 0.0],
    ];
    draw.quad("block/stone", corners, [0.0, 0.0, 12.0, 16.0], 0xFF_FFFF);
}

/// What the knot renderer last read, and whether it was asked.
#[derive(Default)]
struct Heard {
    state: Option<EntityRenderState>,
}

/// Draws a quad 100 blocks up and records the frame it read.
struct KnotRenderer(Arc<Mutex<Heard>>);
impl EntityRenderer for KnotRenderer {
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

/// The camera, west of a knot on the fence at `[0, 64, 0]`.
const CAMERA: glam::DVec3 = glam::DVec3::new(-4.0, 64.875, 0.5);
const FENCE: [i32; 3] = [0, 64, 0];
/// The knot's position: the fence centre, 0.375 up.
const KNOT: [f64; 3] = [0.5, 64.375, 0.5];
/// The frame's partial tick, passed through to `EntityRenderState`.
const ALPHA: f64 = 0.5;

/// How high above the knot a vertex is, in blocks.
fn above(v: &Vertex) -> f32 {
    v.pos[1] - (KNOT[1] - CAMERA.y) as f32
}

/// The vertex's fields, for a byte-for-byte comparison (`Vertex` is not `PartialEq`).
fn verts(out: &[Vertex]) -> Vec<([f32; 3], [f32; 2], u32, u32, u32, [i8; 4], [f32; 2])> {
    out.iter()
        .map(|v| (v.pos, v.uv, v.layer, v.color, v.light, v.normal, v.glint_uv))
        .collect()
}

fn knotted() -> Knot {
    Knot {
        attachment_lifetime: Default::default(),
        fence: FENCE,
        check_interval: 0,
        fire_ticks: 0,
        invulnerable: false,
        no_gravity: false,
        silent: false,
        glowing: false,
    }
}

/// Admits the knot replica under wire `wire` with `knot` as its body, as the packet path does.
fn admit_knot(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    wire: u32,
    knot: Knot,
) {
    let at = Vec3::new(KNOT[0], KNOT[1], KNOT[2]);
    let bounds = Aabb::new(
        Vec3::new(KNOT[0] - 0.1875, KNOT[1] - 0.25, KNOT[2] - 0.1875),
        Vec3::new(KNOT[0] + 0.1875, KNOT[1] + 0.25, KNOT[2] + 0.1875),
    );
    let key = game.admit_object_replica(lp, wire, vt::LEASH_KNOT, at, [0.0, 0.0], bounds);
    lp.common.lv.bodies.knots.insert(key, knot);
}

/// The vertices one frame of knots draws for a single knot.
fn knot_frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
) -> Vec<Vertex> {
    lp.common.lv.bodies.clear();
    admit_knot(game, lp, id, knotted());
    let mut out = Vec::new();
    game.leash_geometry(lp, CAMERA, ALPHA, &mut out);
    out
}

#[test]
fn a_leash_knot_registration_resolves_to_the_leash_knot_slot() {
    struct Mark;
    impl EntityRenderer for Mark {
        fn submit(
            &self,
            _: &EntityRenderState,
            _: &mut dyn BlockEntityDrawContext,
        ) -> Result<(), String> {
            Ok(())
        }
    }
    let registered = std::collections::BTreeMap::from([(
        "minecraft:leash_knot".to_owned(),
        RegisteredEntityRenderer::new(Arc::new(Mark), None),
    )]);
    let (table, unknown) = EntityRendererTable::resolve(
        &registered,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| ["minecraft:leash_knot", "minecraft:oak_boat"].contains(&id),
    );
    assert!(table.leash_knot().is_some());
    assert_eq!(unknown, Vec::<String>::new());
}

/// Runs `check` on a client game with prepared resources and the scene's knot renderer,
/// resolved as the first load does. In a child process running only `test`: the registrations are
/// kept once per process.
fn in_scene(
    test: &str,
    check: impl FnOnce(
        &mut crate::game::ClientGame<'_>,
        &mut crate::game::ClientTurn,
        &Arc<Mutex<Heard>>,
        &Flaky,
    ),
) {
    if std::env::var_os("SUNRISE_LEASH_KNOT_RENDERERS_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("game::native_leash_knot_renderers_tests::{test}"),
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_LEASH_KNOT_RENDERERS_CHILD", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let heard = Arc::new(Mutex::new(Heard::default()));
    let flaky = Arc::new(Flaky::default());
    struct CallScene(Arc<Mutex<Heard>>);
    #[mod_api::__subscriptions]
    impl Hooks for CallScene {
        fn register_entity_renderers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterEntityRenderersEvent<'_>,
        ) {
            event.renderers.register(
                "minecraft:leash_knot".into(),
                Arc::new(KnotRenderer(self.0.clone())),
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
                .register("minecraft:leash_knot".into(), self.0.clone());
        }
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
                    check(game, lp, &heard, &flaky);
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
                check(game, lp, &heard, &flaky);
            })
        });
    });
}

#[test]
#[ignore = "daily"]
fn a_registered_leash_knot_draws_its_renderer_in_place_of_the_model() {
    in_scene(
        "a_registered_leash_knot_draws_its_renderer_in_place_of_the_model",
        |game, lp, heard, _| {
            lp.common.lv.bodies.clear();
            admit_knot(game, lp, 91, knotted());
            let mut drawn = Vec::new();
            game.leash_geometry(lp, CAMERA, ALPHA, &mut drawn);
            assert_eq!(drawn.len(), 4, "one quad and no knot model: {drawn:?}");
            // Knot [0.5, 64.375, 0.5] minus CAMERA [-4.0, 64.875, 0.5] is [4.5, -0.5, 0.0];
            // the raised quad sits 100..101 above that origin, 0..1 in x, at z.
            for v in &drawn {
                assert!(
                    (4.5..=5.5).contains(&v.pos[0]),
                    "quad x at the knot pose: {v:?}"
                );
                assert!(
                    (100.0..=101.0).contains(&above(v)),
                    "quad y 100 blocks above the knot pose: {v:?}"
                );
                assert!(v.pos[2].abs() < 1e-5, "quad z at the knot pose: {v:?}");
            }
            let state = heard
                .lock()
                .unwrap()
                .state
                .take()
                .expect("the renderer was asked");
            assert_eq!(state.id, 91);
            assert_eq!(state.partial, 0.5);
            assert_eq!(state.yaw, 0.0);
            assert_eq!(state.pitch, 0.0);
            assert_eq!(state.living, None);
            let knot_state = state.leash_knot.expect("leash knot state");
            assert_eq!(knot_state.fence, FENCE);
            assert_eq!(state.position, KNOT);
            assert_eq!(state.size, [0.375, 0.5]);
            assert!(
                state.age >= 0.5 && state.age.fract() == 0.5,
                "age: {}",
                state.age
            );
        },
    );
}

/// With no renderer registered, the knot's model matches across two frames byte for byte.
#[test]
#[ignore = "daily"]
fn an_unregistered_leash_knot_is_byte_identical_to_the_vanilla_route() {
    if std::env::var_os("SUNRISE_LEASH_KNOT_RENDERERS_PLAIN").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "game::native_leash_knot_renderers_tests::an_unregistered_leash_knot_is_byte_identical_to_the_vanilla_route",
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_LEASH_KNOT_RENDERERS_PLAIN", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    super::native_entity_refs::tests::with_client_game(|game| {
        game.with_here(|game, lp| {
            game.resolve_entity_renderers(lp);
            let first = knot_frame(game, lp, 92);
            assert!(!first.is_empty(), "its vanilla model quads");
            assert!(
                first.iter().all(|v| above(v) < 2.0),
                "near the knot: {first:?}"
            );
            let second = knot_frame(game, lp, 92);
            assert_eq!(
                verts(&first),
                verts(&second),
                "two frames of the same knot match byte for byte"
            );
        })
    });
}

/// A renderer returning `Err` falls back to the model for that frame only and stays active for
/// later frames and after a resource reload.
#[test]
#[ignore = "daily"]
fn a_failed_leash_knot_renderer_falls_back_to_the_model_for_that_frame_only() {
    in_scene(
        "a_failed_leash_knot_renderer_falls_back_to_the_model_for_that_frame_only",
        |game, lp, _, flaky| {
            let drawn = knot_frame(game, lp, 93);
            assert!(!drawn.is_empty(), "the failing frame: its own model quads");
            assert!(
                drawn.iter().all(|v| above(v) < 2.0),
                "the failing frame: no quad kept: {drawn:?}"
            );
            assert_eq!(flaky.calls(), 1);

            let drawn = knot_frame(game, lp, 93);
            assert_eq!(flaky.calls(), 2, "asked again on the next frame");
            assert_eq!(drawn.len(), 4, "one quad and no knot model: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));

            crate::game::client_side::model_baking_completed_tests::reload(game, lp);
            let drawn = knot_frame(game, lp, 93);
            assert_eq!(flaky.calls(), 3, "the reload resolved it again");
            assert_eq!(drawn.len(), 4, "one quad and no knot model: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));
        },
    );
}
