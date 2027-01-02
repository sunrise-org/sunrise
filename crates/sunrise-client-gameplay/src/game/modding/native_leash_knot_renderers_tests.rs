//! `register_entity_renderers` for leash knots (#1296): a renderer registered for
//! `minecraft:leash_knot` draws in place of the knot model, reading the fence; with no renderer the
//! knot geometry is unchanged; an `Err` leaves the model for just that draw; the ropes stay vanilla
//! either way.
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
use sunrise_sim::mobs::leash::{self, Holder};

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

/// What the knot renderer last read and how often it was asked.
#[derive(Default)]
struct Heard {
    state: Option<EntityRenderState>,
    calls: u32,
}

/// Draws a quad 100 blocks up and records the frame it read.
struct KnotRenderer(Arc<Mutex<Heard>>);
impl EntityRenderer for KnotRenderer {
    fn submit(
        &self,
        entity: &EntityRenderState,
        draw: &mut dyn BlockEntityDrawContext,
    ) -> Result<(), String> {
        let mut heard = self.0.lock().unwrap();
        heard.state = Some(entity.clone());
        heard.calls += 1;
        raised_quad(draw, 100.0);
        Ok(())
    }
}

/// Refuses its first call with an `Err`, then draws a quad 400 blocks up; `calls` counts the calls.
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

/// Panics on every call; `calls` counts how often it was reached.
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
        panic!("leash knot renderer panicked");
    }
}

/// The camera, west of a knot on the fence at `[0, 64, 0]`.
const CAMERA: glam::DVec3 = glam::DVec3::new(-4.0, 64.875, 0.5);
/// The fence block the knot hangs on.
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
) -> sunrise_sim::store::key::EntityKey {
    let at = Vec3::new(KNOT[0], KNOT[1], KNOT[2]);
    let bounds = Aabb::new(
        Vec3::new(KNOT[0] - 0.1875, KNOT[1] - 0.25, KNOT[2] - 0.1875),
        Vec3::new(KNOT[0] + 0.1875, KNOT[1] + 0.25, KNOT[2] + 0.1875),
    );
    let key = game.admit_object_replica(lp, wire, vt::LEASH_KNOT, at, [0.0, 0.0], bounds);
    lp.common.lv.bodies.knots.insert(key, knot);
    key
}

/// Spawns a leashed cow through the client's `AddEntity` path and sets its lead holder.
fn admit_leashed_mob(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    wire: u32,
    position: [f64; 3],
    holder: Holder,
) {
    crate::game::native_render_pair_tests::spawn_entity(
        game,
        lp,
        "minecraft:cow",
        wire as i32,
        position,
        0,
    );
    let key = game
        .client
        .replicas
        .key_by_wire_i32(wire as i32)
        .expect("mob replica");
    lp.common
        .lv
        .bodies
        .mobs
        .get_mut(key)
        .expect("mob body")
        .extra
        .leash = Some(holder);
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

/// An independent baseline of the vanilla knot model at `camera`, not going through
/// `leash_geometry`, so a deterministic change to the route cannot pass by matching itself.
fn expected_stock(
    game: &crate::game::ClientGame<'_>,
    lp: &crate::game::ClientTurn,
    camera: glam::DVec3,
) -> Vec<Vertex> {
    let Some(model) = game.client.entity_models.leash_knot.as_ref() else {
        return Vec::new();
    };
    let Some(r) = game
        .client
        .gui
        .atlas
        .sprites
        .get("entity/lead_knot/lead_knot")
        .copied()
    else {
        return Vec::new();
    };
    let state = leash::knot_state(FENCE);
    let at = glam::DVec3::new(state.position.x, state.position.y, state.position.z) - camera;
    let base = glam::Mat4::from_translation(at.as_vec3())
        * glam::Mat4::from_scale(glam::Vec3::new(-1.0, -1.0, 1.0));
    let poses = sunrise_sim::mobs::anim::Poses::new(model);
    let light = lp.common.lv.world.light(FENCE[0], FENCE[1], FENCE[2]);
    let packed = (u32::from(light >> 4) * 16) | ((u32::from(light & 15) * 16) << 8);
    let mut out = Vec::new();
    sunrise_client::mobs::render::draw(
        model,
        base,
        &poses,
        [r.u0, r.v0, r.u1, r.v1],
        0xFFFF_FFFF,
        packed,
        0,
        &mut out,
    );
    out
}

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
            .register("minecraft:leash_knot".into(), self.0.clone());
    }
}

/// Runs `check` on a client game with the scene's registered knot renderer resolved as the first
/// load does.
fn with_scene(
    mods: mod_api::Mods,
    check: impl FnOnce(&mut crate::game::ClientGame<'_>, &mut crate::game::ClientTurn),
) {
    mod_platform::testing::with_mods(mods, || {
        crate::game::client_side::mods_client::register_entity_renderers(
            sunrise_gameplay_common::game::execution_role::ExecutionRole::Client,
        );
        super::native_entity_refs::tests::with_client_game(|game| {
            game.with_here(|game, lp| {
                game.resolve_entity_renderers(lp);
                check(game, lp);
            })
        });
    });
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

/// A registered knot renderer draws in place of the knot model, reads the fence and identity, and
/// reads age from the live pose past the first tick.
#[test]
#[ignore = "daily"]
fn a_registered_leash_knot_draws_its_renderer_and_reads_the_payload() {
    let name = "game::native_leash_knot_renderers_tests::a_registered_leash_knot_draws_its_renderer_and_reads_the_payload";
    let flag = "SUNRISE_LEASH_KNOT_REGISTERED_CHILD";
    if super::native_entity_refs::tests::run_fresh_cases(name, flag, &["scene"]) {
        return;
    }
    let heard = Arc::new(Mutex::new(Heard::default()));
    let mods = vec![mod_api::ModEntry::new(
        "scene",
        Box::new(CallScene(heard.clone())),
    )]
    .into();
    with_scene(mods, |game, lp| {
        lp.common.lv.bodies.clear();
        let key = admit_knot(game, lp, 91, knotted());
        game.client
            .replicas
            .live_pose_mut(key)
            .expect("knot pose")
            .tick_count = 6;
        let mut drawn = Vec::new();
        game.leash_geometry(lp, CAMERA, ALPHA, &mut drawn);
        assert_eq!(drawn.len(), 4, "one quad and no knot model: {drawn:?}");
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
        assert_eq!(state.age, 6.5);
        assert_eq!(state.yaw, 0.0);
        assert_eq!(state.pitch, 0.0);
        assert_eq!(state.size, [0.375, 0.5]);
        assert!((state.eye_height - 0.0625).abs() < 1e-6);
        assert_eq!(state.living(), None);
        let knot_state = state.leash_knot().expect("leash knot state");
        assert_eq!(knot_state.fence, FENCE);
        assert_eq!(state.position, KNOT);
    });
}

/// With no renderer registered, a knot's vertices match an independent stock baseline and two
/// frames match byte for byte.
#[test]
#[ignore = "daily"]
fn an_unregistered_leash_knot_is_byte_identical_to_the_vanilla_route() {
    let name = "game::native_leash_knot_renderers_tests::an_unregistered_leash_knot_is_byte_identical_to_the_vanilla_route";
    let flag = "SUNRISE_LEASH_KNOT_PLAIN_CHILD";
    if super::native_entity_refs::tests::run_fresh_cases(name, flag, &["scene"]) {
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
            assert_eq!(
                verts(&first),
                verts(&expected_stock(game, lp, CAMERA)),
                "matches the independent stock baseline"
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
    let name = "game::native_leash_knot_renderers_tests::a_failed_leash_knot_renderer_falls_back_to_the_model_for_that_frame_only";
    let flag = "SUNRISE_LEASH_KNOT_FAILED_CHILD";
    if super::native_entity_refs::tests::run_fresh_cases(name, flag, &["scene"]) {
        return;
    }
    let flaky = Arc::new(Flaky::default());
    let mods = vec![mod_api::ModEntry::new(
        "scene",
        Box::new(RefuseScene(flaky.clone())),
    )]
    .into();
    with_scene(mods, |game, lp| {
        let drawn = knot_frame(game, lp, 93);
        assert!(!drawn.is_empty(), "the failing frame: its own model quads");
        assert!(
            drawn.iter().all(|v| above(v) < 2.0),
            "the failing frame: no quad kept: {drawn:?}"
        );
        assert_eq!(
            verts(&drawn),
            verts(&expected_stock(game, lp, CAMERA)),
            "the failing frame falls back to the stock model"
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
    });
}

/// Ropes still draw beside a replacement knot; a fence named by more than one holder is drawn
/// once; a holder-only knot is asked with id 0 and age the partial tick alone.
#[test]
#[ignore = "daily"]
fn a_leash_knot_draws_ropes_and_dedups_holder_only_knots() {
    let name = "game::native_leash_knot_renderers_tests::a_leash_knot_draws_ropes_and_dedups_holder_only_knots";
    let flag = "SUNRISE_LEASH_KNOT_DEDUP_CHILD";
    if super::native_entity_refs::tests::run_fresh_cases(
        name,
        flag,
        &["holder-only", "body-and-rope"],
    ) {
        return;
    }
    let case = std::env::var(flag).unwrap_or_else(|_| "holder-only".into());
    let heard = Arc::new(Mutex::new(Heard::default()));
    let mods = vec![mod_api::ModEntry::new(
        "scene",
        Box::new(CallScene(heard.clone())),
    )]
    .into();
    with_scene(mods, |game, lp| {
        lp.common.lv.bodies.clear();
        if case == "holder-only" {
            admit_leashed_mob(game, lp, 201, [2.5, 64.0, 0.5], Holder::Knot(FENCE));
            admit_leashed_mob(game, lp, 202, [3.5, 64.0, 0.5], Holder::Knot(FENCE));
        } else {
            admit_knot(game, lp, 203, knotted());
            admit_leashed_mob(game, lp, 204, [2.5, 64.0, 0.5], Holder::Knot(FENCE));
        }
        let mut drawn = Vec::new();
        game.leash_geometry(lp, CAMERA, ALPHA, &mut drawn);
        let raised: Vec<_> = drawn.iter().filter(|v| above(v) >= 50.0).collect();
        assert_eq!(raised.len(), 4, "one renderer quad and no knot model");
        assert!(
            drawn.len() > raised.len(),
            "the ropes stay drawn beside the replacement knot"
        );
        let heard = heard.lock().unwrap();
        assert_eq!(heard.calls, 1, "one knot draw per fence position");
        let state = heard.state.as_ref().expect("the renderer was asked");
        assert_eq!(state.leash_knot().expect("leash knot state").fence, FENCE);
        if case == "holder-only" {
            assert_eq!(state.id, 0);
            assert_eq!(state.age, 0.5);
        } else {
            assert_eq!(state.id, 203);
            assert_eq!(state.age, 0.5);
        }
    });
}

/// A panicking renderer rolls back its draw, falls back to the model, and stays disabled for the
/// session and across a reload.
#[test]
#[ignore = "daily"]
fn a_panicking_leash_knot_renderer_is_quarantined_for_the_session() {
    let name = "game::native_leash_knot_renderers_tests::a_panicking_leash_knot_renderer_is_quarantined_for_the_session";
    let flag = "SUNRISE_LEASH_KNOT_PANIC_CHILD";
    if super::native_entity_refs::tests::run_fresh_cases(name, flag, &["scene"]) {
        return;
    }
    let panics = Arc::new(Panics::default());
    let mods = vec![mod_api::ModEntry::new(
        "scene",
        Box::new(PanicScene(panics.clone())),
    )]
    .into();
    with_scene(mods, |game, lp| {
        let first = knot_frame(game, lp, 94);
        assert!(
            !first.is_empty(),
            "the panicking frame: its own model quads"
        );
        assert!(
            first.iter().all(|v| above(v) < 2.0),
            "the panicking frame: no quad kept: {first:?}"
        );
        assert_eq!(
            verts(&first),
            verts(&expected_stock(game, lp, CAMERA)),
            "the panicking frame falls back to the stock model"
        );
        assert_eq!(panics.calls(), 1);

        let second = knot_frame(game, lp, 94);
        assert_eq!(panics.calls(), 1, "the renderer stays disabled");
        assert!(!second.is_empty(), "the disabled frame: its model quads");
        assert!(second.iter().all(|v| above(v) < 2.0));

        crate::game::client_side::model_baking_completed_tests::reload(game, lp);
        let reloaded = knot_frame(game, lp, 94);
        assert_eq!(panics.calls(), 1, "the reload keeps it disabled");
        assert!(!reloaded.is_empty(), "the reloaded frame: its model quads");
        assert!(reloaded.iter().all(|v| above(v) < 2.0));
    });
}
