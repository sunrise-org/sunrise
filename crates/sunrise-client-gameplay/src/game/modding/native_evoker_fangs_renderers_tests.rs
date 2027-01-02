//! `register_entity_renderers` for evoker fangs (#1296): a renderer registered for
//! `minecraft:evoker_fangs` draws in place of the jaw model, reading the bite progress; with no
//! renderer the family's own geometry is unchanged; a failing renderer leaves that geometry
//! until a resource reload resolves it again.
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
use sunrise_core::geometry::{Aabb, Vec3, trig::Mth as _};
use sunrise_gameplay_common::game::fangs_common::Fangs;
use sunrise_sim::mobs::anim::Poses;

/// Module path used to launch one test alone in a fresh child process.
const MODULE: &str = "game::native_evoker_fangs_renderers_tests::";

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

/// What the fangs renderer last read, and whether it was asked.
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

/// The camera, south of the fangs and looking at them.
const CAMERA: glam::DVec3 = glam::DVec3::new(0.5, 64.0, -4.5);
/// The fangs' feet.
const FEET: [f64; 3] = [0.5, 64.0, 0.5];
/// The frame's partial tick, passed through to `EntityRenderState`.
const ALPHA: f32 = 0.5;

/// How high above the entity's position a vertex is, in blocks.
fn above(v: &Vertex) -> f32 {
    v.pos[1] - (FEET[1] - CAMERA.y) as f32
}

/// The vertex's fields, for a byte-for-byte comparison (`Vertex` is not `PartialEq`).
fn verts(out: &[Vertex]) -> Vec<([f32; 3], [f32; 2], u32, u32, u32, [i8; 4], [f32; 2])> {
    out.iter()
        .map(|v| (v.pos, v.uv, v.layer, v.color, v.light, v.normal, v.glint_uv))
        .collect()
}

/// Admits the fangs replica under wire `id` and inserts its body.
fn admit_fangs(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    life: i32,
    started: bool,
) -> sunrise_sim::store::key::EntityKey {
    lp.common.lv.bodies.fangs.clear();
    let at = Vec3::new(FEET[0], FEET[1], FEET[2]);
    let bounds = Aabb::new(
        Vec3::new(FEET[0] - 0.25, FEET[1], FEET[2] - 0.25),
        Vec3::new(FEET[0] + 0.25, FEET[1] + 0.8, FEET[2] + 0.25),
    );
    let key = game.admit_object_replica(lp, id, vt::EVOKER_FANGS, at, [90.0, -10.0], bounds);
    let mut fangs = Fangs::new(0, 0);
    fangs.life = life;
    fangs.started = started;
    lp.common.lv.bodies.fangs.insert(key, fangs);
    key
}

/// The vertices one frame of evoker fangs draws for a single entity.
fn fangs_frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    life: i32,
    started: bool,
    alpha: f64,
) -> Vec<Vertex> {
    admit_fangs(game, lp, id, life, started);
    let mut out = Vec::new();
    game.fangs_geometry(lp, CAMERA, alpha, &mut out);
    out
}

/// An independent baseline of the stock jaw model at the fixture pose, not going through
/// `fangs_geometry`.
fn expected_stock_vertices(
    game: &crate::game::ClientGame<'_>,
    lp: &crate::game::ClientTurn,
    bite: f32,
) -> Vec<Vertex> {
    let Some(model) = game.client.entity_models.evoker_fangs.as_ref() else {
        return Vec::new();
    };
    let Some(r) = game
        .client
        .gui
        .atlas
        .sprites
        .get("entity/illager/evoker_fangs")
        .copied()
    else {
        return Vec::new();
    };
    let mut poses = Poses::new(model);
    let amount = (bite * 2.0).min(1.0);
    let amount = 1.0 - amount * amount * amount;
    let pi = std::f32::consts::PI;
    poses.zrot("upper_jaw", pi - amount * 0.35 * pi);
    poses.zrot("lower_jaw", pi + amount * 0.35 * pi);
    poses.get("base")[1] -= (bite + (bite * 2.7).msin()) * 7.2;
    let pre = if bite > 0.9 { (1.0 - bite) / 0.1 } else { 1.0 };
    let root = poses.get("root");
    root[1] = 24.0 - 20.0 * pre;
    root[6] = pre;
    root[7] = pre;
    root[8] = pre;
    let at = glam::DVec3::new(FEET[0], FEET[1], FEET[2]);
    let base_matrix = glam::Mat4::from_translation((at - CAMERA).as_vec3())
        * glam::Mat4::from_rotation_y(0.0)
        * glam::Mat4::from_scale(glam::Vec3::new(-1.0, -1.0, 1.0))
        * glam::Mat4::from_translation(glam::Vec3::new(0.0, -1.501, 0.0));
    let light = lp.common.lv.world.light(0, 64, 0);
    let packed = (u32::from(light >> 4) * 16) | ((u32::from(light & 15) * 16) << 8);
    let mut out = Vec::new();
    sunrise_client::mobs::render::draw(
        model,
        base_matrix,
        &poses,
        [r.u0, r.v0, r.u1, r.v1],
        0xFFFF_FFFF,
        packed,
        0,
        &mut out,
    );
    out
}

#[test]
fn an_evoker_fangs_registration_resolves_to_the_fangs_slot() {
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
        "minecraft:evoker_fangs".to_owned(),
        RegisteredEntityRenderer::new(Arc::new(Mark), None),
    )]);
    let (table, unknown) = EntityRendererTable::resolve(
        &registered,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| ["minecraft:evoker_fangs", "minecraft:oak_boat"].contains(&id),
    );
    assert!(table.evoker_fangs().is_some());
    assert_eq!(unknown, Vec::<String>::new());
}

/// Runs `check` on a client game with prepared resources and the scene's fangs renderer,
/// resolved as the first load does. In a fresh child process: the registrations are kept once
/// per process.
fn in_scene(
    test: &str,
    check: impl FnOnce(
        &mut crate::game::ClientGame<'_>,
        &mut crate::game::ClientTurn,
        &Arc<Mutex<Heard>>,
        &Flaky,
    ),
) {
    if super::native_entity_refs::tests::run_fresh_cases(
        &format!("{MODULE}{test}"),
        "SUNRISE_EVOKER_FANGS_RENDERERS_CHILD",
        &[test],
    ) {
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
                "minecraft:evoker_fangs".into(),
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
                .register("minecraft:evoker_fangs".into(), self.0.clone());
        }
    }
    let mods = if test.starts_with("a_failed") {
        vec![mod_api::ModEntry::new(
            "scene",
            Box::new(RefuseScene(flaky.clone())),
        )]
    } else {
        vec![mod_api::ModEntry::new(
            "scene",
            Box::new(CallScene(heard.clone())),
        )]
    }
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

/// A registered fangs renderer draws in place of the jaws, reads both bite endpoints, and sees
/// `age` advance after a real client turn.
#[test]
#[ignore = "daily"]
fn a_registered_evoker_fangs_draws_its_renderer_and_reads_the_payload() {
    in_scene(
        "a_registered_evoker_fangs_draws_its_renderer_and_reads_the_payload",
        |game, lp, heard, _| {
            let _server =
                crate::game::client_side::native_client_session::tests::logged_client(game, lp);
            game.client.streaming.insert_remote(
                &mut lp.common.lv.world,
                sunrise_level::chunk::Chunk::empty(0, 0),
            );
            // Life 2 makes i <= 0, the snap endpoint bite == 1.
            let key = admit_fangs(game, lp, 91, 2, true);
            let mut drawn = Vec::new();
            game.fangs_geometry(lp, CAMERA, f64::from(ALPHA), &mut drawn);
            assert_eq!(drawn.len(), 4, "one quad and no jaws: {drawn:?}");
            let corners: Vec<[f32; 3]> = drawn.iter().map(|v| v.pos).collect();
            assert_eq!(
                corners,
                [
                    [0.0, 101.0, 5.0],
                    [0.0, 100.0, 5.0],
                    [1.0, 100.0, 5.0],
                    [1.0, 101.0, 5.0],
                ]
            );
            let state = heard
                .lock()
                .unwrap()
                .state
                .take()
                .expect("the renderer was asked");
            assert_eq!(state.id, 91);
            assert_eq!(state.partial, ALPHA);
            assert_eq!(state.age, 0.5);
            assert_eq!(state.yaw, 90.0);
            assert_eq!(state.pitch, -10.0);
            assert_eq!(state.size, [0.5, 0.8]);
            assert!((state.eye_height - 0.68).abs() < 1e-6);
            assert_eq!(state.distance_to_camera_sq, 25.0);
            assert!(state.living().is_none());
            let fangs = state.fangs().expect("the fangs frame");
            assert_eq!(fangs.bite, 1.0);
            assert!(fangs.started);

            // A real client turn advances LivePose.tick_count, so age moves to ticks + partial.
            game.tick_remote_entities(lp, true);
            assert!(
                lp.common.lv.bodies.fangs.get(key).is_some(),
                "the fangs body survives the turn"
            );
            let mut next = Vec::new();
            game.fangs_geometry(lp, CAMERA, f64::from(ALPHA), &mut next);
            let state = heard
                .lock()
                .unwrap()
                .state
                .take()
                .expect("the renderer was asked again");
            assert_eq!(state.age, 1.5);

            // Life 22 at partial 0 gives bite == 0: fully sunk fangs are never asked.
            let sunk = fangs_frame(game, lp, 91, 22, true, 0.0);
            assert!(sunk.is_empty(), "sunk fangs draw nothing: {sunk:?}");
            assert!(
                heard.lock().unwrap().state.is_none(),
                "the bite == 0 gate keeps the renderer off"
            );
            // Unstarted fangs are never asked either.
            let unstarted = fangs_frame(game, lp, 91, 12, false, f64::from(ALPHA));
            assert!(
                unstarted.is_empty(),
                "unstarted fangs draw nothing: {unstarted:?}"
            );
            assert!(
                heard.lock().unwrap().state.is_none(),
                "the started gate keeps the renderer off"
            );
        },
    );
}

/// With no renderer registered, evoker fangs match an independent stock baseline and two frames
/// of the same entity match byte for byte.
#[test]
#[ignore = "daily"]
fn an_unregistered_evoker_fangs_is_byte_identical_to_the_vanilla_route() {
    if super::native_entity_refs::tests::run_fresh_cases(
        &format!("{MODULE}an_unregistered_evoker_fangs_is_byte_identical_to_the_vanilla_route"),
        "SUNRISE_EVOKER_FANGS_RENDERERS_PLAIN",
        &["plain"],
    ) {
        return;
    }
    super::native_entity_refs::tests::with_client_game(|game| {
        game.with_here(|game, lp| {
            game.resolve_entity_renderers(lp);
            // Life 12 at partial 0.5: 1 - (10 - 0.5) / 20.
            let bite = 1.0 - (10.0 - ALPHA) / 20.0;
            let first = fangs_frame(game, lp, 92, 12, true, f64::from(ALPHA));
            assert!(!first.is_empty(), "its vanilla jaws");
            assert!(
                first.iter().all(|v| above(v).abs() < 3.0),
                "near the entity: {first:?}"
            );
            assert_eq!(
                verts(&first),
                verts(&expected_stock_vertices(game, lp, bite)),
                "matches the independent stock baseline"
            );
            let second = fangs_frame(game, lp, 92, 12, true, f64::from(ALPHA));
            assert_eq!(
                verts(&first),
                verts(&second),
                "two frames of the same fangs match byte for byte"
            );
        })
    });
}

/// A renderer returning `Err` falls back to the jaws for that frame only and stays active for
/// later frames and after a resource reload.
#[test]
#[ignore = "daily"]
fn a_failed_evoker_fangs_renderer_falls_back_to_the_jaws_for_that_frame_only() {
    in_scene(
        "a_failed_evoker_fangs_renderer_falls_back_to_the_jaws_for_that_frame_only",
        |game, lp, _, flaky| {
            let drawn = fangs_frame(game, lp, 93, 12, true, f64::from(ALPHA));
            assert!(!drawn.is_empty(), "the failing frame: its own jaws");
            assert!(
                drawn.iter().all(|v| above(v).abs() < 3.0),
                "the failing frame: no quad kept: {drawn:?}"
            );
            assert_eq!(flaky.calls(), 1);

            let drawn = fangs_frame(game, lp, 93, 12, true, f64::from(ALPHA));
            assert_eq!(flaky.calls(), 2, "asked again on the next frame");
            assert_eq!(drawn.len(), 4, "one quad and no jaws: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));

            crate::game::client_side::model_baking_completed_tests::reload(game, lp);
            let drawn = fangs_frame(game, lp, 93, 12, true, f64::from(ALPHA));
            assert_eq!(flaky.calls(), 3, "the reload resolved it again");
            assert_eq!(drawn.len(), 4, "one quad and no jaws: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));
        },
    );
}
