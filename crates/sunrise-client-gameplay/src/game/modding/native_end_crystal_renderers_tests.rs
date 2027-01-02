//! `register_entity_renderers` for end crystals (#1296): a renderer registered for
//! `minecraft:end_crystal` draws in place of the crystal, reading its base and beam state; a
//! successful replacement draws the vanilla beam only when it calls `end_crystal_beam`, even
//! without stock body assets; with no renderer the crystal is unchanged; a failing renderer falls
//! back to the crystal; missing stock assets never run modifiers or draw the respawn beam without
//! a successful replacement.
use super::native_entity_renderers::{EntityRendererTable, RegisteredEntityRenderer};
use crate::game::client_side::end_client::CrystalDrawFrame;
use mod_api::__private::entity_types as vt;
use mod_api::{
    BlockEntityDrawContext, EntityRenderState, EntityRenderer, Hooks, RegisterEntityRenderersEvent,
    RegisterRenderStateModifiersEvent, RegistrationContext,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};
use sunrise_client::mesher::Vertex;
use sunrise_core::geometry::Vec3;
use sunrise_gameplay_common::game::dragon_common::Crystal;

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

#[derive(Default)]
struct Heard {
    state: Option<EntityRenderState>,
    beam_returns: Vec<bool>,
}

const PAINT_CALL_TWICE: u32 = 1;
const PAINT_CALL_ONCE: u32 = 2;

struct Paint {
    heard: Arc<Mutex<Heard>>,
    mode: Arc<AtomicU32>,
}
impl EntityRenderer for Paint {
    fn submit(
        &self,
        entity: &EntityRenderState,
        draw: &mut dyn BlockEntityDrawContext,
    ) -> Result<(), String> {
        let calls = match self.mode.load(Ordering::Relaxed) {
            PAINT_CALL_TWICE => 2,
            PAINT_CALL_ONCE => 1,
            _ => 0,
        };
        let returns: Vec<bool> = (0..calls).map(|_| draw.end_crystal_beam()).collect();
        let mut heard = self.heard.lock().unwrap();
        heard.state = Some(entity.clone());
        heard.beam_returns.extend(returns);
        drop(heard);
        raised_quad(draw, 100.0);
        Ok(())
    }
}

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
        entity: &EntityRenderState,
        draw: &mut dyn BlockEntityDrawContext,
    ) -> Result<(), String> {
        let first = self.calls.fetch_add(1, Ordering::Relaxed) == 0;
        raised_quad(draw, 400.0);
        let sentinel = entity
            .end_crystal()
            .is_some_and(|c| c.beam_target == Some([7, 7, 7]));
        if first || sentinel {
            draw.end_crystal_beam();
            return Err("refused this frame".into());
        }
        Ok(())
    }
}

struct CrystalModifier {
    calls: Arc<AtomicU32>,
    seen: Arc<Mutex<Option<(bool, Option<[i32; 3]>)>>>,
}
impl mod_api::EntityRenderStateModifier for CrystalModifier {
    fn modify(
        &self,
        _: &dyn mod_api::ClientHost,
        _: Option<mod_api::EntityRef>,
        state: &mut EntityRenderState,
    ) {
        self.calls.fetch_add(1, Ordering::Relaxed);
        *self.seen.lock().unwrap() = state.end_crystal().map(|c| (c.show_bottom, c.beam_target));
    }
}

/// The camera, south of the crystal and looking at it.
const CAMERA: glam::DVec3 = glam::DVec3::new(0.5, 66.0, 4.5);
const FEET: [f64; 3] = [0.5, 64.0, 0.5];
const ALPHA: f32 = 0.5;
const BEAM_TARGET: [i32; 3] = [0, 64, 0];
const BEAM_LAYER: u32 = 6;

fn above(v: &Vertex) -> f32 {
    v.pos[1] - (FEET[1] - CAMERA.y) as f32
}

fn bright(v: &Vertex) -> bool {
    v.layer & (u32::from(sunrise_client::mesher::BRIGHT) << 16) != 0
}

fn is_beam(v: &Vertex) -> bool {
    v.layer & 0xffff == BEAM_LAYER
}

type VertexFields = ([f32; 3], [f32; 2], u32, u32, u32, [i8; 4], [f32; 2]);

fn verts(out: &[Vertex]) -> Vec<VertexFields> {
    out.iter()
        .map(|v| (v.pos, v.uv, v.layer, v.color, v.light, v.normal, v.glint_uv))
        .collect()
}

fn body_verts(out: &[Vertex]) -> Vec<VertexFields> {
    verts(
        &out.iter()
            .filter(|v| !is_beam(v))
            .cloned()
            .collect::<Vec<_>>(),
    )
}

fn make_crystal(beam: Option<[i32; 3]>, show_bottom: bool, time: i32) -> Crystal {
    let mut crystal = Crystal::new(0, Vec3::new(FEET[0], FEET[1], FEET[2]), show_bottom, time);
    crystal.beam = beam;
    crystal
}

#[derive(Clone, Copy, PartialEq)]
enum Assets {
    Full,
    NoModel,
    NoSprite,
}

fn crystal_frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    wire: u32,
    crystal: Crystal,
    assets: Assets,
    camera: glam::DVec3,
) -> (
    Vec<Vertex>,
    Vec<super::native_render_pair_tests::BodyWitness>,
) {
    lp.common.lv.bodies.clear();
    let key = game.admit_object_replica(
        lp,
        wire,
        vt::END_CRYSTAL,
        crystal.position,
        [0.0; 2],
        crystal.bounds(),
    );
    lp.common.lv.bodies.crystals.insert(key, crystal);
    let crystal = lp.common.lv.bodies.crystals.get(key).unwrap().clone();
    let model = match assets {
        Assets::NoModel => None,
        _ => game.client.crystal_model.as_ref(),
    };
    let uv = match assets {
        Assets::NoSprite => None,
        _ => game
            .client
            .gui
            .atlas
            .sprites
            .get("entity/end_crystal/end_crystal")
            .map(|r| [r.u0, r.v0, r.u1, r.v1]),
    };
    let frame = CrystalDrawFrame {
        model,
        uv,
        partial: ALPHA,
    };
    let game = &*game;
    super::native_render_pair_tests::capture_body_witnesses(|| {
        let mut out = Vec::new();
        game.end_crystal_geometry(lp, key, &crystal, &frame, camera, &mut out);
        out
    })
}

fn expected_crystal(
    game: &crate::game::ClientGame<'_>,
    lp: &crate::game::ClientTurn,
    crystal: &Crystal,
    camera: glam::DVec3,
) -> Vec<Vertex> {
    let model = game.client.crystal_model.as_ref().expect("crystal model");
    let sprite = game
        .client
        .gui
        .atlas
        .sprites
        .get("entity/end_crystal/end_crystal")
        .expect("crystal sprite");
    let age = crystal.time as f32 + ALPHA;
    let poses = sunrise_client::end_crystal::poses(model, age, crystal.show_bottom);
    let feet = glam::DVec3::new(FEET[0], FEET[1], FEET[2]);
    let rel = feet - camera;
    let light = lp
        .common
        .lv
        .world
        .light(FEET[0] as i32, FEET[1] as i32, FEET[2] as i32);
    let packed = (u32::from(light >> 4) * 16) | ((u32::from(light & 15) * 16) << 8);
    let base = glam::Mat4::from_translation(rel.as_vec3())
        * glam::Mat4::from_scale(glam::Vec3::splat(2.0))
        * glam::Mat4::from_translation(glam::Vec3::new(0.0, -0.5, 0.0));
    let mut out = Vec::new();
    sunrise_client::mobs::render::draw(
        model,
        base,
        &poses,
        [sprite.u0, sprite.v0, sprite.u1, sprite.v1],
        0xFFFF_FFFF,
        packed,
        0,
        &mut out,
    );
    for v in &mut out {
        v.layer |= u32::from(sunrise_client::mesher::BRIGHT) << 16;
    }
    out
}

struct Scene {
    heard: Arc<Mutex<Heard>>,
    paint_mode: Arc<AtomicU32>,
    flaky: Arc<Flaky>,
    modifier_calls: Arc<AtomicU32>,
    modifier_seen: Arc<Mutex<Option<(bool, Option<[i32; 3]>)>>>,
}

fn in_scene(
    test: &str,
    check: impl FnOnce(&mut crate::game::ClientGame<'_>, &mut crate::game::ClientTurn, &Scene),
) {
    if std::env::var_os("SUNRISE_END_CRYSTAL_RENDERERS_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("game::native_end_crystal_renderers_tests::{test}"),
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_END_CRYSTAL_RENDERERS_CHILD", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let scene = Scene {
        heard: Arc::new(Mutex::new(Heard::default())),
        paint_mode: Arc::new(AtomicU32::new(0)),
        flaky: Arc::new(Flaky::default()),
        modifier_calls: Arc::new(AtomicU32::new(0)),
        modifier_seen: Arc::new(Mutex::new(None)),
    };
    let modifier = || CrystalModifier {
        calls: scene.modifier_calls.clone(),
        seen: scene.modifier_seen.clone(),
    };
    struct CallScene {
        heard: Arc<Mutex<Heard>>,
        paint_mode: Arc<AtomicU32>,
        modifier: CrystalModifier,
    }
    #[mod_api::__subscriptions]
    impl Hooks for CallScene {
        fn register_entity_renderers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterEntityRenderersEvent<'_>,
        ) {
            event.renderers.register(
                "minecraft:end_crystal".into(),
                Arc::new(Paint {
                    heard: self.heard.clone(),
                    mode: self.paint_mode.clone(),
                }),
            );
        }
        fn register_render_state_modifiers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterRenderStateModifiersEvent<'_>,
        ) {
            event
                .modifiers
                .register(
                    mod_api::LayerTarget::Entity("minecraft:end_crystal".into()),
                    Arc::new(CrystalModifier {
                        calls: self.modifier.calls.clone(),
                        seen: self.modifier.seen.clone(),
                    }),
                )
                .unwrap();
        }
    }
    struct RefuseScene {
        flaky: Arc<Flaky>,
        modifier: CrystalModifier,
    }
    #[mod_api::__subscriptions]
    impl Hooks for RefuseScene {
        fn register_entity_renderers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterEntityRenderersEvent<'_>,
        ) {
            event
                .renderers
                .register("minecraft:end_crystal".into(), self.flaky.clone());
        }
        fn register_render_state_modifiers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterRenderStateModifiersEvent<'_>,
        ) {
            event
                .modifiers
                .register(
                    mod_api::LayerTarget::Entity("minecraft:end_crystal".into()),
                    Arc::new(CrystalModifier {
                        calls: self.modifier.calls.clone(),
                        seen: self.modifier.seen.clone(),
                    }),
                )
                .unwrap();
        }
    }
    struct ModifierOnlyScene {
        modifier: CrystalModifier,
    }
    #[mod_api::__subscriptions]
    impl Hooks for ModifierOnlyScene {
        fn register_render_state_modifiers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterRenderStateModifiersEvent<'_>,
        ) {
            event
                .modifiers
                .register(
                    mod_api::LayerTarget::Entity("minecraft:end_crystal".into()),
                    Arc::new(CrystalModifier {
                        calls: self.modifier.calls.clone(),
                        seen: self.modifier.seen.clone(),
                    }),
                )
                .unwrap();
        }
    }
    let entry: mod_api::ModEntry = if test.starts_with("a_failed") {
        mod_api::ModEntry::new(
            "scene",
            Box::new(RefuseScene {
                flaky: scene.flaky.clone(),
                modifier: modifier(),
            }),
        )
    } else if test.starts_with("a_modifier") {
        mod_api::ModEntry::new(
            "scene",
            Box::new(ModifierOnlyScene {
                modifier: modifier(),
            }),
        )
    } else {
        mod_api::ModEntry::new(
            "scene",
            Box::new(CallScene {
                heard: scene.heard.clone(),
                paint_mode: scene.paint_mode.clone(),
                modifier: modifier(),
            }),
        )
    };
    let mods = vec![entry].into();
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
                check(game, lp, &scene);
            })
        });
    });
}

#[test]
fn an_end_crystal_registration_resolves_to_the_end_crystal_slot() {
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
        "minecraft:end_crystal".to_owned(),
        RegisteredEntityRenderer::new(Arc::new(Mark), None),
    )]);
    let (table, unknown) = EntityRendererTable::resolve(
        &registered,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| ["minecraft:end_crystal", "minecraft:oak_boat"].contains(&id),
    );
    assert!(table.end_crystal().is_some());
    assert_eq!(unknown, Vec::<String>::new());
}

#[test]
#[ignore = "daily"]
fn a_registered_end_crystal_draws_its_renderer_in_place_of_the_crystal() {
    in_scene(
        "a_registered_end_crystal_draws_its_renderer_in_place_of_the_crystal",
        |game, lp, scene| {
            let crystal = make_crystal(Some(BEAM_TARGET), true, 6);
            let far = glam::DVec3::new(FEET[0] + 257.0, FEET[1], FEET[2]);
            let (culled, witnesses) =
                crystal_frame(game, lp, 91, crystal.clone(), Assets::Full, far);
            assert!(culled.is_empty(), "culled beyond 256 blocks: {culled:?}");
            assert!(witnesses.iter().all(|w| w.vertices.start == w.vertices.end));
            assert!(
                scene.heard.lock().unwrap().state.is_none(),
                "renderer not asked when culled"
            );
            assert_eq!(scene.modifier_calls.load(Ordering::Relaxed), 0);

            let (drawn, witnesses) = crystal_frame(game, lp, 91, crystal, Assets::Full, CAMERA);
            let raised: Vec<_> = drawn
                .iter()
                .filter(|v| !is_beam(v) && (100.0..=101.0).contains(&above(v)))
                .collect();
            assert_eq!(raised.len(), 4, "only the renderer quad: {drawn:?}");
            for v in &raised {
                assert!((0.0..=1.0).contains(&v.pos[0]), "quad x at the pose: {v:?}");
                assert_eq!(v.pos[2], -4.0, "quad z at the pose: {v:?}");
                assert!(!bright(v), "renderer vertices stay un-brightened: {v:?}");
            }
            assert!(
                drawn.iter().all(|v| !is_beam(v)),
                "a successful replacement draws no beam without calling end_crystal_beam"
            );
            assert!(
                witnesses
                    .iter()
                    .any(|w| w.id == 91 && w.vertices.start < w.vertices.end),
                "body witness observes the successful replacement: {} witnesses",
                witnesses.len()
            );
            let state = scene
                .heard
                .lock()
                .unwrap()
                .state
                .take()
                .expect("the renderer was asked");
            assert_eq!(state.id, 91);
            assert_eq!(state.partial, ALPHA);
            assert_eq!(state.age, 6.5);
            assert_eq!((state.yaw, state.pitch), (0.0, 0.0));
            assert_eq!(state.position, FEET);
            assert_eq!(state.size, [2.0, 2.0]);
            assert_eq!(state.eye_height, 1.7);
            assert_eq!(state.living(), None);
            assert_eq!(state.tnt_fuse(), None);
            assert_eq!(state.orb_value(), None);
            assert_eq!(state.painting(), None);
            assert_eq!(state.item_frame(), None);
            let payload = state.end_crystal().copied().expect("end crystal payload");
            assert!(payload.show_bottom);
            assert_eq!(payload.beam_target, Some(BEAM_TARGET));
            assert_eq!(scene.modifier_calls.load(Ordering::Relaxed), 1);
            assert_eq!(
                *scene.modifier_seen.lock().unwrap(),
                Some((true, Some(BEAM_TARGET)))
            );

            let (missing_asset, _) = crystal_frame(
                game,
                lp,
                94,
                make_crystal(None, false, 2),
                Assets::NoModel,
                CAMERA,
            );
            assert_eq!(
                missing_asset
                    .iter()
                    .filter(|v| !is_beam(v) && (100.0..=101.0).contains(&above(v)))
                    .count(),
                4,
                "a successful replacement still draws without stock assets: {missing_asset:?}"
            );
            assert_eq!(
                scene.modifier_calls.load(Ordering::Relaxed),
                1,
                "missing stock assets do not run modifiers"
            );
            let state = scene
                .heard
                .lock()
                .unwrap()
                .state
                .take()
                .expect("the renderer was asked without stock assets");
            let payload = state.end_crystal().copied().expect("end crystal payload");
            assert!(!payload.show_bottom);
            assert_eq!(payload.beam_target, None);

            scene.paint_mode.store(PAINT_CALL_ONCE, Ordering::Relaxed);
            let (single, _) = crystal_frame(
                game,
                lp,
                101,
                make_crystal(Some(BEAM_TARGET), true, 6),
                Assets::Full,
                CAMERA,
            );
            let single_beam = single.iter().filter(|v| is_beam(v)).count();
            assert!(single_beam > 0, "asking for the beam draws it: {single:?}");
            assert_eq!(
                std::mem::take(&mut scene.heard.lock().unwrap().beam_returns),
                vec![true],
                "the beam was drawn once"
            );
            assert_eq!(scene.modifier_calls.load(Ordering::Relaxed), 2);

            scene.paint_mode.store(PAINT_CALL_TWICE, Ordering::Relaxed);
            let (double, _) = crystal_frame(
                game,
                lp,
                102,
                make_crystal(Some(BEAM_TARGET), true, 6),
                Assets::Full,
                CAMERA,
            );
            assert_eq!(
                double.iter().filter(|v| is_beam(v)).count(),
                single_beam,
                "calling end_crystal_beam twice still draws exactly one beam: {double:?}"
            );
            assert_eq!(
                std::mem::take(&mut scene.heard.lock().unwrap().beam_returns),
                vec![true, true],
                "both beams requests succeeded"
            );
            assert_eq!(scene.modifier_calls.load(Ordering::Relaxed), 3);

            scene.paint_mode.store(PAINT_CALL_ONCE, Ordering::Relaxed);
            let (no_target, _) = crystal_frame(
                game,
                lp,
                103,
                make_crystal(None, true, 6),
                Assets::Full,
                CAMERA,
            );
            assert!(
                no_target.iter().all(|v| !is_beam(v)),
                "no beam target draws no beam: {no_target:?}"
            );
            assert_eq!(
                std::mem::take(&mut scene.heard.lock().unwrap().beam_returns),
                vec![false],
                "end_crystal_beam refuses without a beam target"
            );
            assert_eq!(scene.modifier_calls.load(Ordering::Relaxed), 4);

            let (beam_without_model, _) = crystal_frame(
                game,
                lp,
                104,
                make_crystal(Some(BEAM_TARGET), true, 6),
                Assets::NoModel,
                CAMERA,
            );
            assert!(
                beam_without_model.iter().any(is_beam),
                "a successful replacement draws the beam without stock assets: {beam_without_model:?}"
            );
            assert_eq!(
                std::mem::take(&mut scene.heard.lock().unwrap().beam_returns),
                vec![true],
                "end_crystal_beam succeeds without stock assets"
            );
            assert_eq!(
                scene.modifier_calls.load(Ordering::Relaxed),
                4,
                "missing stock assets do not run modifiers"
            );
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_failed_end_crystal_renderer_falls_back_to_the_crystal_for_that_frame_only() {
    in_scene(
        "a_failed_end_crystal_renderer_falls_back_to_the_crystal_for_that_frame_only",
        |game, lp, scene| {
            let crystal = make_crystal(Some(BEAM_TARGET), true, 6);
            let (drawn, witnesses) =
                crystal_frame(game, lp, 93, crystal.clone(), Assets::Full, CAMERA);
            assert!(drawn.iter().any(is_beam), "the fallback keeps the beam");
            let body: Vec<_> = drawn.iter().filter(|v| !is_beam(v)).collect();
            assert!(!body.is_empty(), "the fallback draws the crystal");
            assert!(
                body.iter().all(|v| !(50.0..=150.0).contains(&above(v))),
                "the failing frame keeps no raised quad: {drawn:?}"
            );
            assert!(
                body.iter().all(|v| bright(v)),
                "vanilla body keeps HDR BRIGHT"
            );
            assert_eq!(
                body_verts(&drawn),
                verts(&expected_crystal(game, lp, &crystal, CAMERA)),
                "the fallback body is the vanilla crystal"
            );
            assert_eq!(scene.flaky.calls(), 1);
            assert_eq!(scene.modifier_calls.load(Ordering::Relaxed), 1);
            assert!(
                witnesses
                    .iter()
                    .any(|w| w.id == 93 && w.vertices.start < w.vertices.end),
                "body witness observes the fallback: {} witnesses",
                witnesses.len()
            );

            let (drawn, witnesses) = crystal_frame(
                game,
                lp,
                93,
                make_crystal(Some(BEAM_TARGET), true, 6),
                Assets::Full,
                CAMERA,
            );
            assert_eq!(scene.flaky.calls(), 2, "asked again on the next frame");
            let raised: Vec<_> = drawn
                .iter()
                .filter(|v| !is_beam(v) && (400.0..=401.0).contains(&above(v)))
                .collect();
            assert_eq!(
                raised.len(),
                4,
                "the next frame keeps the renderer quad: {drawn:?}"
            );
            assert!(
                raised.iter().all(|v| !bright(v)),
                "mod vertices stay un-brightened"
            );
            assert!(
                drawn.iter().all(|v| !is_beam(v)),
                "the successful replacement draws no beam without calling end_crystal_beam"
            );
            assert_eq!(scene.modifier_calls.load(Ordering::Relaxed), 2);
            assert!(
                witnesses
                    .iter()
                    .any(|w| w.id == 93 && w.vertices.start < w.vertices.end),
                "body witness observes the successful replacement: {} witnesses",
                witnesses.len()
            );

            let (missing, witnesses) = crystal_frame(
                game,
                lp,
                95,
                make_crystal(Some([7, 7, 7]), false, 3),
                Assets::NoModel,
                CAMERA,
            );
            assert_eq!(scene.flaky.calls(), 3);
            assert!(
                missing.is_empty(),
                "a failed missing-asset draw leaves nothing: {missing:?}"
            );
            assert!(witnesses.iter().all(|w| w.vertices.start == w.vertices.end));
            assert_eq!(
                scene.modifier_calls.load(Ordering::Relaxed),
                2,
                "a failed missing-asset replacement does not run modifiers"
            );

            crate::game::client_side::model_baking_completed_tests::reload(game, lp);
            let (drawn, _) = crystal_frame(
                game,
                lp,
                93,
                make_crystal(None, true, 6),
                Assets::Full,
                CAMERA,
            );
            assert_eq!(scene.flaky.calls(), 4, "the reload resolved it again");
            assert_eq!(
                drawn
                    .iter()
                    .filter(|v| !is_beam(v) && (400.0..=401.0).contains(&above(v)))
                    .count(),
                4,
                "the renderer draws again after reload: {drawn:?}"
            );
            assert_eq!(scene.modifier_calls.load(Ordering::Relaxed), 3);
        },
    );
}

#[test]
#[ignore = "daily"]
fn an_unregistered_end_crystal_is_byte_identical_to_the_vanilla_route() {
    if std::env::var_os("SUNRISE_END_CRYSTAL_RENDERERS_PLAIN").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "game::native_end_crystal_renderers_tests::an_unregistered_end_crystal_is_byte_identical_to_the_vanilla_route",
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_END_CRYSTAL_RENDERERS_PLAIN", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    super::native_entity_refs::tests::with_client_game(|game| {
        game.with_here(|game, lp| {
            game.resolve_entity_renderers(lp);
            let fixture = make_crystal(None, true, 6);
            let (first, witnesses) =
                crystal_frame(game, lp, 92, fixture.clone(), Assets::Full, CAMERA);
            assert!(!first.is_empty(), "its vanilla crystal");
            assert!(first.iter().all(|v| !is_beam(v)));
            assert!(first.iter().filter(|v| !is_beam(v)).all(bright));
            assert_eq!(
                verts(&first),
                verts(&expected_crystal(game, lp, &fixture, CAMERA)),
                "matches the independent crystal baseline"
            );
            assert!(
                witnesses
                    .iter()
                    .any(|w| w.id == 92 && w.vertices.start < w.vertices.end),
                "body witness observes the vanilla body: {} witnesses",
                witnesses.len()
            );
            let (second, _) = crystal_frame(game, lp, 92, fixture, Assets::Full, CAMERA);
            assert_eq!(
                verts(&first),
                verts(&second),
                "two frames of the same crystal match byte for byte"
            );

            let (with_beam, _) = crystal_frame(
                game,
                lp,
                92,
                make_crystal(Some(BEAM_TARGET), true, 6),
                Assets::Full,
                CAMERA,
            );
            assert_eq!(
                body_verts(&with_beam),
                verts(&first),
                "the beam does not change the vanilla crystal body"
            );
            assert!(with_beam.iter().any(is_beam), "the beam draws");

            let far = glam::DVec3::new(FEET[0] + 257.0, FEET[1], FEET[2]);
            let (culled, _) = crystal_frame(
                game,
                lp,
                92,
                make_crystal(Some(BEAM_TARGET), true, 6),
                Assets::Full,
                far,
            );
            assert!(culled.is_empty(), "culled beyond 256 blocks: {culled:?}");

            for assets in [Assets::NoModel, Assets::NoSprite] {
                let (missing, _) = crystal_frame(
                    game,
                    lp,
                    92,
                    make_crystal(Some(BEAM_TARGET), true, 6),
                    assets,
                    CAMERA,
                );
                assert!(
                    missing.is_empty(),
                    "missing stock assets draw nothing and no beam: {missing:?}"
                );
            }
        })
    });
}

#[test]
#[ignore = "daily"]
fn a_modifier_runs_once_with_assets_and_never_without_them() {
    in_scene(
        "a_modifier_runs_once_with_assets_and_never_without_them",
        |game, lp, scene| {
            let fixture = make_crystal(Some(BEAM_TARGET), false, 6);
            let (drawn, _) = crystal_frame(game, lp, 96, fixture.clone(), Assets::Full, CAMERA);
            assert_eq!(scene.modifier_calls.load(Ordering::Relaxed), 1);
            assert_eq!(
                *scene.modifier_seen.lock().unwrap(),
                Some((false, Some(BEAM_TARGET)))
            );
            assert_eq!(
                body_verts(&drawn),
                verts(&expected_crystal(game, lp, &fixture, CAMERA)),
                "the modifier leaves the unregistered geometry byte-identical"
            );
            assert!(
                drawn.iter().any(is_beam),
                "the unregistered beam stays vanilla"
            );

            for (wire, assets) in [(97, Assets::NoModel), (98, Assets::NoSprite)] {
                let (missing, _) = crystal_frame(
                    game,
                    lp,
                    wire,
                    make_crystal(Some(BEAM_TARGET), false, 6),
                    assets,
                    CAMERA,
                );
                assert!(
                    missing.is_empty(),
                    "missing assets skip modifiers, body and beam: {missing:?}"
                );
                assert_eq!(
                    scene.modifier_calls.load(Ordering::Relaxed),
                    1,
                    "missing assets do not run modifiers"
                );
            }
        },
    );
}
