//! `register_entity_renderers` for thrown tridents (#1296): a renderer registered for
//! `minecraft:trident` draws in place of the trident model and its emissive overlay, reading
//! the thrown stack, authoritative foil glint and stuck state; with no renderer the family's own
//! geometry is unchanged; modifiers run once per live extraction feeding replacement and stock
//! fallback; a failing renderer leaves that geometry for that frame only; a picked-up trident
//! submits its captured state through the registered renderer.
use super::native_entity_renderers::{EntityRendererTable, RegisteredEntityRenderer};
use mod_api::__private::entity_types as vt;
use mod_api::{
    BlockEntityDrawContext, ClientHost, EntityRef, EntityRenderState, EntityRenderStateModifier,
    EntityRenderer, Hooks, Identifier, LayerTarget, ModEntry, RegisterEntityRenderersEvent,
    RegisterRenderStateModifiersEvent, RegistrationContext, RenderDataKey,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};
use sunrise_client::mesher::Vertex;
use sunrise_core::geometry::{Aabb, Vec3, trig::DEG_TO_RAD};
use sunrise_protocol::entity_data::{Value, serializer};
use sunrise_sim::mobs::anim::Poses;
use sunrise_sim::store::classes_generated::ThrownTridentC;
use sunrise_sim::store::key::EntityKey;
use sunrise_sim::thrown_trident::ThrownTrident;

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

/// What the trident renderer last read, and whether it was asked.
#[derive(Default)]
struct Heard {
    state: Option<EntityRenderState>,
    tag: Option<u32>,
    calls: u32,
}

/// Draws a quad 100 blocks up and records the frame it read.
struct TridentRenderer {
    heard: Arc<Mutex<Heard>>,
    key: RenderDataKey<u32>,
}
impl EntityRenderer for TridentRenderer {
    fn submit(
        &self,
        entity: &EntityRenderState,
        draw: &mut dyn BlockEntityDrawContext,
    ) -> Result<(), String> {
        let mut heard = self.heard.lock().unwrap();
        heard.calls += 1;
        heard.tag = entity.render_data(&self.key).copied();
        heard.state = Some(entity.clone());
        drop(heard);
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

/// Counts modifier calls and tags each state with its id so the renderer can prove order.
struct CountingModifier {
    key: RenderDataKey<u32>,
    calls: Arc<AtomicU32>,
}
impl EntityRenderStateModifier for CountingModifier {
    fn modify(&self, _: &dyn ClientHost, _: Option<EntityRef>, state: &mut EntityRenderState) {
        self.calls.fetch_add(1, Ordering::Relaxed);
        state.set_render_data(&self.key, state.id);
    }
}

/// The camera, south of the trident and looking at it.
const CAMERA: glam::DVec3 = glam::DVec3::new(0.5, 64.0, -4.5);
/// The trident's interpolated position.
const FEET: [f64; 3] = [0.5, 64.0, 0.5];
/// The frame's partial tick, passed through to `EntityRenderState`.
const ALPHA: f32 = 0.5;
/// `AbstractArrow.life`, kept distinct from the client tick count so age assertions
/// prove age does not derive from it.
const LIFE: i32 = 12;
/// The client `Entity.tickCount` the admitted replica carries; age is this plus partial.
const TICK_COUNT: i32 = 7;
/// The yaw at the frame.
const YAW: f32 = 90.0;
/// The pitch at the frame.
const PITCH: f32 = -10.0;

/// How high above the trident's position a vertex is, in blocks.
fn above(v: &Vertex) -> f32 {
    v.pos[1] - (FEET[1] - CAMERA.y) as f32
}

/// The vertex's fields, for a byte-for-byte comparison (`Vertex` is not `PartialEq`).
fn verts(out: &[Vertex]) -> Vec<([f32; 3], [f32; 2], u32, u32, u32, [i8; 4], [f32; 2])> {
    out.iter()
        .map(|v| (v.pos, v.uv, v.layer, v.color, v.light, v.normal, v.glint_uv))
        .collect()
}

fn trident_at(foil: bool) -> ThrownTrident {
    let mut t = ThrownTrident::remote(Vec3::new(FEET[0], FEET[1], FEET[2]), YAW, PITCH);
    t.life = LIFE;
    t.in_ground = true;
    t.shake = 3;
    t.foil = foil;
    t
}

/// Admits the trident replica under wire `id` with `t` as its body, as the packet path does.
fn admit_trident(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    t: ThrownTrident,
) -> EntityKey {
    lp.common.lv.bodies.clear();
    let at = Vec3::new(FEET[0], FEET[1], FEET[2]);
    let bounds = Aabb::new(
        Vec3::new(at.x - 0.25, at.y, at.z - 0.25),
        Vec3::new(at.x + 0.25, at.y + 0.5, at.z + 0.25),
    );
    let key = game.admit_object_replica(lp, id, vt::TRIDENT, at, [YAW, PITCH], bounds);
    lp.common.lv.bodies.tridents.insert(key, t);
    if let Some(pose) = game.client.replicas.live_pose_mut(key) {
        pose.tick_count = TICK_COUNT;
    }
    key
}

/// The vertices one frame of thrown tridents draws for a single entity.
fn trident_frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
) -> Vec<Vertex> {
    let key = admit_trident(game, lp, id, trident_at(true));
    let mut out = Vec::new();
    game.trident_geometry(lp, CAMERA, f64::from(ALPHA), &mut out, &[key]);
    out
}

/// An independent stock baseline of the trident model and emissive overlay for `t`, not going
/// through `trident_geometry`, so a deterministic change to the route cannot pass by matching
/// itself.
fn expected_stock(
    game: &crate::game::ClientGame<'_>,
    lp: &crate::game::ClientTurn,
    t: &ThrownTrident,
) -> Vec<Vertex> {
    let model = &game.client.trident_model;
    let uv = game
        .client
        .gui
        .atlas
        .sprites
        .get("entity/trident/trident")
        .map(|r| [r.u0, r.v0, r.u1, r.v1]);
    let glow = game
        .client_res()
        .client_mob_data()
        .emissive
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .overlay("entity/trident/trident")
        .and_then(|e| game.client.gui.atlas.sprites.get(e))
        .map(|r| [r.u0, r.v0, r.u1, r.v1]);
    let (Some(model), Some(uv)) = (model, uv) else {
        return Vec::new();
    };
    let at = [
        FEET[0] + (t.previous.x - FEET[0]),
        FEET[1] + (t.previous.y - FEET[1]),
        FEET[2] + (t.previous.z - FEET[2]),
    ];
    let light = lp.common.lv.world.light(
        at[0].floor() as i32,
        at[1].floor() as i32,
        at[2].floor() as i32,
    );
    let packed = (u32::from(light >> 4) * 16) | ((u32::from(light & 15) * 16) << 8);
    let p = glam::DVec3::from_array(at) - CAMERA;
    let base = glam::Mat4::from_translation(p.as_vec3())
        * glam::Mat4::from_rotation_y((YAW - 90.0) * DEG_TO_RAD)
        * glam::Mat4::from_rotation_z((PITCH + 90.0) * DEG_TO_RAD);
    let poses = Poses::new(model);
    let mut out = Vec::new();
    sunrise_client::mobs::render::draw(model, base, &poses, uv, 0xFFFF_FFFF, packed, 0, &mut out);
    if let Some(glow) = glow {
        let full = sunrise_client::mobs::render::FULL_BRIGHT;
        sunrise_client::mobs::render::draw(
            model,
            base,
            &poses,
            glow,
            0xFFFF_FFFF,
            full,
            0,
            &mut out,
        );
    }
    out
}

#[test]
fn a_trident_registration_resolves_to_the_trident_slot() {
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
        "minecraft:trident".to_owned(),
        RegisteredEntityRenderer::new(Arc::new(Mark), None),
    )]);
    let (table, unknown) = EntityRendererTable::resolve(
        &registered,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| ["minecraft:trident", "minecraft:oak_boat"].contains(&id),
    );
    assert!(table.trident().is_some());
    assert_eq!(unknown, Vec::<String>::new());
}

fn in_fresh_process(test: &str, flag: &str, cases: &[&str]) -> bool {
    super::native_entity_refs::tests::run_fresh_cases(
        &format!("game::client_side::native_trident_renderers_tests::{test}"),
        flag,
        cases,
    )
}

/// Shared fields a scene test checks after its frame.
struct Scene {
    heard: Arc<Mutex<Heard>>,
    flaky: Arc<Flaky>,
    modifier_calls: Arc<AtomicU32>,
}

/// The single scene mod: always registers the counting modifier, and registers the renderer the
/// test name asks for (none for the modifier-only case).
struct SceneMod {
    renderer: Option<Arc<dyn EntityRenderer>>,
    modifier: Arc<dyn EntityRenderStateModifier>,
}
#[mod_api::__subscriptions]
impl Hooks for SceneMod {
    fn register_render_state_modifiers(
        &self,
        _: &RegistrationContext,
        event: &mut RegisterRenderStateModifiersEvent<'_>,
    ) {
        event
            .modifiers
            .register(
                LayerTarget::Entity("minecraft:trident".into()),
                Arc::clone(&self.modifier),
            )
            .unwrap();
    }
    fn register_entity_renderers(
        &self,
        _: &RegistrationContext,
        event: &mut RegisterEntityRenderersEvent<'_>,
    ) {
        if let Some(renderer) = &self.renderer {
            event
                .renderers
                .register("minecraft:trident".into(), Arc::clone(renderer));
        }
    }
}

/// Runs `check` on a client game in a fresh child process with prepared resources and the scene's
/// trident renderer and modifier resolved as the first load does.
fn in_scene(
    test: &str,
    check: impl FnOnce(&mut crate::game::ClientGame<'_>, &mut crate::game::ClientTurn, &Scene),
) {
    let _ = crate::prepared_test_root::prepared_root(&[]);
    if in_fresh_process(test, "SUNRISE_TRIDENT_RENDERERS_CHILD", &[test]) {
        return;
    }
    let heard = Arc::new(Mutex::new(Heard::default()));
    let flaky = Arc::new(Flaky::default());
    let modifier_calls = Arc::new(AtomicU32::new(0));
    let key: RenderDataKey<u32> =
        RenderDataKey::new(Identifier::parse("test:trident_tag").unwrap());
    let modifier_only = test.starts_with("modifier_only");
    let renderer: Option<Arc<dyn EntityRenderer>> = if modifier_only {
        None
    } else if test.starts_with("a_failed") {
        Some(Arc::clone(&flaky) as Arc<dyn EntityRenderer>)
    } else {
        Some(Arc::new(TridentRenderer {
            heard: Arc::clone(&heard),
            key: key.clone(),
        }) as Arc<dyn EntityRenderer>)
    };
    let scene_mod = SceneMod {
        renderer,
        modifier: Arc::new(CountingModifier {
            key,
            calls: Arc::clone(&modifier_calls),
        }),
    };
    let mods = vec![ModEntry::new("scene", Box::new(scene_mod))].into();
    mod_platform::testing::with_mods(mods, || {
        crate::game::client_side::mods_client::register_entity_renderers(
            sunrise_gameplay_common::game::execution_role::ExecutionRole::Client,
        );
        crate::game::client_side::mods_client::register_render_state_modifiers(
            sunrise_gameplay_common::game::execution_role::ExecutionRole::Client,
        );
        super::native_entity_refs::tests::with_client_game(|game| {
            game.with_here(|game, lp| {
                game.resolve_entity_renderers(lp);
                let scene = Scene {
                    heard: Arc::clone(&heard),
                    flaky: Arc::clone(&flaky),
                    modifier_calls: Arc::clone(&modifier_calls),
                };
                check(game, lp, &scene);
            })
        });
    });
}

#[test]
#[ignore = "daily"]
fn a_registered_trident_draws_its_renderer_and_reads_the_payload() {
    in_scene(
        "a_registered_trident_draws_its_renderer_and_reads_the_payload",
        |game, lp, scene| {
            let drawn = trident_frame(game, lp, 91);
            assert_eq!(drawn.len(), 4, "one quad and no model: {drawn:?}");
            for v in &drawn {
                assert!(
                    (100.0..=101.0).contains(&above(v)),
                    "quad 100 blocks above the entity: {v:?}"
                );
            }
            let (state, calls, tag) = {
                let heard = scene.heard.lock().unwrap();
                (heard.state.clone(), heard.calls, heard.tag)
            };
            assert_eq!(calls, 1, "the renderer was asked once");
            assert_eq!(tag, Some(91), "the modifier ran before the renderer");
            assert_eq!(
                scene.modifier_calls.load(Ordering::Relaxed),
                1,
                "the modifier ran once for the replacement"
            );
            let state = state.expect("the renderer was asked");
            assert_eq!(state.id, 91);
            assert_eq!(state.partial, ALPHA);
            assert_eq!(state.age, TICK_COUNT as f32 + ALPHA);
            assert_eq!(state.yaw, YAW);
            assert_eq!(state.pitch, PITCH);
            assert_eq!(state.size, [0.5, 0.5]);
            assert_eq!(state.eye_height, 0.13);
            assert!(state.living().is_none());
            let trident = state.trident().expect("the trident frame");
            assert!(trident.in_ground);
            assert_eq!(trident.shake, 3);
            assert!(trident.foil, "the local foil flag");
            let stack = trident.stack.as_ref().expect("the thrown stack");
            assert_eq!(stack.count(), 1);
        },
    );
}

/// With no renderer registered, a thrown trident matches an independent stock baseline and two
/// frames of the same entity match byte for byte.
#[test]
#[ignore = "daily"]
fn an_unregistered_trident_is_byte_identical_to_the_vanilla_route() {
    let _ = crate::prepared_test_root::prepared_root(&[]);
    if in_fresh_process(
        "an_unregistered_trident_is_byte_identical_to_the_vanilla_route",
        "SUNRISE_TRIDENT_RENDERERS_PLAIN",
        &["stock"],
    ) {
        return;
    }
    super::native_entity_refs::tests::with_client_game(|game| {
        game.with_here(|game, lp| {
            game.resolve_entity_renderers(lp);
            let t = trident_at(true);
            let first = trident_frame(game, lp, 92);
            assert!(!first.is_empty(), "its stock trident model");
            assert!(
                first.iter().all(|v| above(v).abs() < 3.0),
                "near the entity: {first:?}"
            );
            assert_eq!(
                verts(&first),
                verts(&expected_stock(game, lp, &t)),
                "matches the independent stock baseline"
            );
            let second = trident_frame(game, lp, 92);
            assert_eq!(
                verts(&first),
                verts(&second),
                "two frames of the same trident match byte for byte"
            );
        })
    });
}

/// A renderer returning `Err` falls back to the model for that frame only, stays active for later
/// frames and after a resource reload, and runs the modifier once per frame.
#[test]
#[ignore = "daily"]
fn a_failed_trident_renderer_falls_back_to_the_model_for_that_frame_only() {
    in_scene(
        "a_failed_trident_renderer_falls_back_to_the_model_for_that_frame_only",
        |game, lp, scene| {
            let t = trident_at(true);
            let drawn = trident_frame(game, lp, 93);
            assert_eq!(
                verts(&drawn),
                verts(&expected_stock(game, lp, &t)),
                "the failing frame falls back to the stock model"
            );
            assert_eq!(scene.flaky.calls(), 1);
            assert_eq!(
                scene.modifier_calls.load(Ordering::Relaxed),
                1,
                "the modifier ran once for the failed replacement, not again for the fallback"
            );

            let drawn = trident_frame(game, lp, 93);
            assert_eq!(scene.flaky.calls(), 2, "asked again on the next frame");
            assert_eq!(
                scene.modifier_calls.load(Ordering::Relaxed),
                2,
                "one modifier call on the next frame"
            );
            assert_eq!(drawn.len(), 4, "one quad and no model: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));

            crate::game::client_side::model_baking_completed_tests::reload(game, lp);
            let drawn = trident_frame(game, lp, 93);
            assert_eq!(scene.flaky.calls(), 3, "the reload resolved it again");
            assert_eq!(
                scene.modifier_calls.load(Ordering::Relaxed),
                3,
                "one modifier call after the reload frame"
            );
            assert_eq!(drawn.len(), 4, "one quad and no model: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));
        },
    );
}

/// A modifier for a stock trident runs once per frame and the falling stock geometry matches the
/// independent baseline; no renderer is registered in this case.
#[test]
#[ignore = "daily"]
fn modifier_only_trident_runs_once_and_keeps_the_stock_model() {
    in_scene(
        "modifier_only_trident_runs_once_and_keeps_the_stock_model",
        |game, lp, scene| {
            let t = trident_at(true);
            let first = trident_frame(game, lp, 94);
            assert_eq!(
                verts(&first),
                verts(&expected_stock(game, lp, &t)),
                "matches the independent stock baseline"
            );
            assert_eq!(
                scene.modifier_calls.load(Ordering::Relaxed),
                1,
                "the modifier ran once, not once for extraction and once for stock"
            );
            assert_eq!(scene.heard.lock().unwrap().calls, 0);
            let second = trident_frame(game, lp, 94);
            assert_eq!(
                verts(&second),
                verts(&expected_stock(game, lp, &t)),
                "second frame matches the stock baseline"
            );
            assert_eq!(scene.modifier_calls.load(Ordering::Relaxed), 2);
        },
    );
}

/// A picked-up trident flying to its collector submits the state captured at pick-up through
/// the registered renderer; modifiers ran once at extraction and are not rerun per frame.
#[test]
#[ignore = "daily"]
fn a_pickup_trident_asks_the_registered_renderer_with_captured_state() {
    in_scene(
        "a_pickup_trident_asks_the_registered_renderer_with_captured_state",
        |game, lp, scene| {
            let key = admit_trident(game, lp, 95, trident_at(true));
            let pose = game
                .replica_snapshot_pose(lp, key)
                .expect("the pickup snapshot pose");
            let t = lp
                .common
                .lv
                .bodies
                .tridents
                .remove(key)
                .expect("the trident body");
            game.add_pickup_toward(
                lp,
                super::pickups::Taken::Trident(Box::new(t)),
                super::pickups::Collector::Player,
                95,
                pose,
                [2.0, 64.0, 0.5],
            );
            game.tick_pickups(lp);
            let mut out = Vec::new();
            game.pickup_trident_geometry(lp, CAMERA, f64::from(ALPHA), &mut out);
            assert_eq!(out.len(), 4, "one renderer quad and no model: {out:?}");
            assert!(
                out.iter().all(|v| (100.0..=101.0).contains(&above(v))),
                "renderer quad on the pickup: {out:?}"
            );
            {
                let heard = scene.heard.lock().unwrap();
                assert_eq!(heard.calls, 1, "the pickup asks the registered renderer");
                assert_eq!(heard.tag, Some(95), "the modifier ran at extraction");
                let state = heard.state.as_ref().expect("the captured state");
                assert_eq!(state.partial, 1.0, "extracted at partial 1.0");
                assert_eq!(
                    state.age,
                    TICK_COUNT as f32 + 1.0,
                    "captured age is tickCount plus 1.0, not life"
                );
            }
            assert_eq!(
                scene.modifier_calls.load(Ordering::Relaxed),
                1,
                "the modifier ran once at extraction"
            );
            let mut second = Vec::new();
            game.pickup_trident_geometry(lp, CAMERA, f64::from(ALPHA), &mut second);
            assert_eq!(
                second.len(),
                4,
                "the captured state draws again: {second:?}"
            );
            assert_eq!(scene.heard.lock().unwrap().calls, 2);
            assert_eq!(
                scene.modifier_calls.load(Ordering::Relaxed),
                1,
                "modifiers are not rerun for the captured state"
            );
        },
    );
}

/// A remote trident carries the synced `ID_FOIL` glint through the replica data path; its stack is
/// only the placeholder plain trident, not authoritative, and its age is client tickCount plus
/// partial, not life.
#[test]
#[ignore = "daily"]
fn a_remote_trident_carries_synced_foil_not_a_full_stack() {
    in_scene(
        "a_remote_trident_carries_synced_foil_not_a_full_stack",
        |game, lp, scene| {
            let key = admit_trident(game, lp, 96, trident_at(false));
            game.remote_projectile_data(
                lp,
                96,
                &[(
                    ThrownTridentC::ID_FOIL.index(),
                    serializer::BOOLEAN,
                    Value::Bool(true),
                )],
            );
            assert!(
                lp.common
                    .lv
                    .bodies
                    .tridents
                    .get(key)
                    .expect("the trident body")
                    .foil
            );
            let mut out = Vec::new();
            game.trident_geometry(lp, CAMERA, f64::from(ALPHA), &mut out, &[key]);
            assert_eq!(out.len(), 4, "the renderer replaced the model: {out:?}");
            let state = scene
                .heard
                .lock()
                .unwrap()
                .state
                .clone()
                .expect("the renderer was asked");
            assert_eq!(
                state.age,
                TICK_COUNT as f32 + ALPHA,
                "tickCount plus partial, not life"
            );
            let trident = state.trident().expect("the trident frame");
            assert!(trident.foil, "the authoritative synced foil bit");
            let stack = trident
                .stack
                .as_ref()
                .expect("the remote placeholder stack");
            assert_eq!(stack.count(), 1);
            assert!(
                stack.components().is_none(),
                "remote stack is a placeholder, not the enchanted stack"
            );
        },
    );
}
