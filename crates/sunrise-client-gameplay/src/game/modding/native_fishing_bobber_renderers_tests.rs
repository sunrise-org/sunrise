//! `register_entity_renderers` for fishing bobbers (#1296): a renderer registered for
//! `minecraft:fishing_bobber` draws in place of the camera-facing quad for own and remote hooks,
//! reading the owner and hooked entity; with no renderer the quad is unchanged; an `Err` rolls
//! back to the quad for that draw only and balances its motion span.
use super::native_entity_renderers::{EntityRendererTable, RegisteredEntityRenderer};
use crate::game::client_side::mods_client::{
    register_entity_renderers, register_render_state_modifiers,
};
use mod_api::__private::entity_types as vt;
use mod_api::{
    BlockEntityDrawContext, ClientHost, EntityRef, EntityRenderPayload, EntityRenderState,
    EntityRenderStateModifier, EntityRenderer, Hooks, LayerTarget, RegisterEntityRenderersEvent,
    RegisterRenderStateModifiersEvent, RegistrationContext,
};
use std::sync::{Arc, Mutex};
use sunrise_client::mesher::Vertex;
use sunrise_core::geometry::Vec3;
use sunrise_gameplay_common::game::execution_role::ExecutionRole;
use sunrise_gameplay_common::game::fishing_common::{Hook, State, bounds};
use sunrise_protocol::entity_data::Value;
use sunrise_sim::store::classes_generated::FishingHookC;
use sunrise_sim::store::key::EntityKey;
use sunrise_sim::store::owner::EntityOwner;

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

#[derive(Default)]
struct Heard {
    renderer: Vec<EntityRenderState>,
    modifier: Vec<EntityRenderState>,
    calls: u32,
    fail: bool,
}

struct Paint(Arc<Mutex<Heard>>);
impl EntityRenderer for Paint {
    fn submit(
        &self,
        entity: &EntityRenderState,
        draw: &mut dyn BlockEntityDrawContext,
    ) -> Result<(), String> {
        {
            let mut heard = self.0.lock().unwrap();
            heard.calls += 1;
            heard.renderer.push(entity.clone());
        }
        raised_quad(draw, 100.0);
        // The replacement owns the line: one straight segment to the hand.
        let offset = entity.bobber().unwrap().line_origin_offset;
        assert!(draw.line([0.0, 0.25, 0.0], offset, 0xFF11_2233));
        Ok(())
    }
}

struct Flaky(Arc<Mutex<Heard>>);
impl EntityRenderer for Flaky {
    fn submit(
        &self,
        entity: &EntityRenderState,
        draw: &mut dyn BlockEntityDrawContext,
    ) -> Result<(), String> {
        let fail = {
            let mut heard = self.0.lock().unwrap();
            heard.calls += 1;
            heard.renderer.push(entity.clone());
            heard.fail
        };
        raised_quad(draw, 400.0);
        if fail {
            return Err("refused this frame".into());
        }
        Ok(())
    }
}

struct CountModifier(Arc<Mutex<Heard>>);
impl EntityRenderStateModifier for CountModifier {
    fn modify(&self, _: &dyn ClientHost, _: Option<EntityRef>, state: &mut EntityRenderState) {
        self.0.lock().unwrap().modifier.push(state.clone());
    }
}

#[derive(Clone, Copy)]
enum Mode {
    Paint,
    Flaky,
    ModifierOnly,
}

struct Scene {
    heard: Arc<Mutex<Heard>>,
    mode: Mode,
}

#[mod_api::__subscriptions]
impl Hooks for Scene {
    fn register_entity_renderers(
        &self,
        _: &RegistrationContext,
        event: &mut RegisterEntityRenderersEvent<'_>,
    ) {
        match self.mode {
            Mode::Paint => event.renderers.register(
                "minecraft:fishing_bobber".into(),
                Arc::new(Paint(self.heard.clone())),
            ),
            Mode::Flaky => event.renderers.register(
                "minecraft:fishing_bobber".into(),
                Arc::new(Flaky(self.heard.clone())),
            ),
            Mode::ModifierOnly => {}
        }
    }
    fn register_render_state_modifiers(
        &self,
        _: &RegistrationContext,
        event: &mut RegisterRenderStateModifiersEvent<'_>,
    ) {
        event
            .modifiers
            .register(
                LayerTarget::Entity("minecraft:fishing_bobber".into()),
                Arc::new(CountModifier(self.heard.clone())),
            )
            .unwrap();
    }
}

/// The camera, south of the hooks and looking at them.
const CAMERA: glam::DVec3 = glam::DVec3::new(0.5, 64.0, -4.5);
const HOOK_Y: f64 = 65.0;
const ALPHA: f64 = 0.5;
const OWN_AT: [f64; 3] = [1.0, HOOK_Y, 1.0];
const REMOTE_AT: [f64; 3] = [3.0, HOOK_Y, 2.0];
const OWN_ID: u32 = 101;
const REMOTE_ID: u32 = 102;
const OWN_WIRE: i32 = -7;
const REMOTE_OWNER_WIRE: i32 = -9;
const HOOKED: u32 = 77;

/// How high above the hooks' height a vertex is, in blocks.
fn above(v: &Vertex) -> f32 {
    v.pos[1] - (HOOK_Y - CAMERA.y) as f32
}

/// The vertex's fields, for a byte-for-byte comparison (`Vertex` is not `PartialEq`).
fn verts(out: &[Vertex]) -> Vec<([f32; 3], [f32; 2], u32, u32, u32, [i8; 4], [f32; 2])> {
    out.iter()
        .map(|v| (v.pos, v.uv, v.layer, v.color, v.light, v.normal, v.glint_uv))
        .collect()
}

fn spawn_hooks(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
) -> (EntityKey, EntityKey) {
    game.client
        .remote
        .as_mut()
        .expect("replay remote")
        .entity_id = OWN_WIRE;
    let own_at = Vec3::new(OWN_AT[0], OWN_AT[1], OWN_AT[2]);
    let own_key = game.admit_object_replica(
        lp,
        OWN_ID,
        vt::FISHING_BOBBER,
        own_at,
        [30.0, 15.0],
        bounds(own_at),
    );
    let mut own = Hook::remote(own_at);
    own.yaw = 30.0;
    own.pitch = 15.0;
    own.owner_ref = game.client_own_profile_uuid().map(EntityOwner::new);
    lp.common.lv.bodies.hooks.insert(own_key, own);
    if let Some(pose) = game.client.replicas.live_pose_mut(own_key) {
        pose.tick_count = 6;
        pose.old_yaw = 10.0;
        pose.old_pitch = 5.0;
    }
    super::native_render_pair_tests::spawn_entity(
        game,
        lp,
        "minecraft:cow",
        REMOTE_OWNER_WIRE,
        [4.0, 70.0, 6.0],
        0,
    );
    let remote_at = Vec3::new(REMOTE_AT[0], REMOTE_AT[1], REMOTE_AT[2]);
    let remote_key = game.admit_object_replica(
        lp,
        REMOTE_ID,
        vt::FISHING_BOBBER,
        remote_at,
        [0.0, 0.0],
        bounds(remote_at),
    );
    lp.common
        .lv
        .bodies
        .hooks
        .insert(remote_key, Hook::remote(remote_at));
    game.client
        .replicas
        .register_remote_hook_owner(remote_key, REMOTE_OWNER_WIRE as u32);
    if let Some(pose) = game.client.replicas.live_pose_mut(remote_key) {
        pose.tick_count = 4;
    }
    (own_key, remote_key)
}

fn hook_frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
) -> Vec<Vertex> {
    let mut out = Vec::new();
    game.fishing_geometry(lp, CAMERA, ALPHA, &mut out);
    out
}

fn hook_detach_value(raw: i32) -> [(u8, i32, Value); 1] {
    [(FishingHookC::DATA_HOOKED_ENTITY.index(), 0, Value::Int(raw))]
}

#[test]
fn a_registered_fishing_bobber_resolves_to_its_slot() {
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
        "minecraft:fishing_bobber".to_owned(),
        RegisteredEntityRenderer::new(Arc::new(Mark), None),
    )]);
    let (table, unknown) = EntityRendererTable::resolve(
        &registered,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| ["minecraft:fishing_bobber", "minecraft:oak_boat"].contains(&id),
    );
    assert!(table.fishing_bobber().is_some());
    assert_eq!(unknown, Vec::<String>::new());
    let unregistered = std::collections::BTreeMap::new();
    let (table, _) = EntityRendererTable::resolve(
        &unregistered,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| ["minecraft:fishing_bobber"].contains(&id),
    );
    assert!(table.fishing_bobber().is_none());
}

/// Runs `check` on a client game with prepared resources and the scene's fishing bobber hooks,
/// resolved as the first load does. In a child process running only `test`: the registrations are
/// kept once per process.
fn in_scene(
    test: &str,
    check: impl FnOnce(
        &mut crate::game::ClientGame<'_>,
        &mut crate::game::ClientTurn,
        &Arc<Mutex<Heard>>,
    ),
) {
    if super::native_entity_refs::tests::run_fresh_cases(
        &format!("game::native_fishing_bobber_renderers_tests::{test}"),
        "SUNRISE_FISHING_BOBBER_RENDERERS_CHILD",
        &["scene"],
    ) {
        return;
    }
    let heard = Arc::new(Mutex::new(Heard::default()));
    let mode = if test.starts_with("a_failed") {
        Mode::Flaky
    } else if test.starts_with("a_modifier") {
        Mode::ModifierOnly
    } else {
        Mode::Paint
    };
    let mods = vec![mod_api::ModEntry::new(
        "scene",
        Box::new(Scene {
            heard: heard.clone(),
            mode,
        }),
    )]
    .into();
    mod_platform::testing::with_mods(mods, || {
        register_entity_renderers(ExecutionRole::Client);
        register_render_state_modifiers(ExecutionRole::Client);
        super::native_entity_refs::tests::with_client_game(|game| {
            game.with_here(|game, lp| {
                game.init_remote_for_replay(lp).unwrap();
                game.resolve_entity_renderers(lp);
                check(game, lp, &heard);
            })
        });
    });
}

/// A registered fishing bobber renderer draws own and remote hooks in place of the camera-facing
/// quad, reads signed owner wire ids, the hooked entity and the maintained replica's age and
/// rotation, runs modifiers once per hook, closes its motion span at the draw boundary, and
/// owns the fishing line, so no stock line is drawn.
#[test]
#[ignore = "daily"]
fn a_registered_fishing_bobber_draws_own_and_remote_hooks() {
    in_scene(
        "a_registered_fishing_bobber_draws_own_and_remote_hooks",
        |game, lp, heard| {
            let (_own_key, remote_key) = spawn_hooks(game, lp);
            game.remote_hook_data(lp, REMOTE_ID, &hook_detach_value(HOOKED as i32 + 1));
            assert_eq!(
                lp.common.lv.bodies.hooks.get(remote_key).unwrap().state,
                State::Hooked(HOOKED)
            );
            game.client.entity_motion.borrow_mut().clear();
            let out = hook_frame(game, lp);
            assert_eq!(out.len(), 8, "one quad per hook: {out:?}");
            assert!(
                out.iter().all(|v| (100.0..=101.0).contains(&above(v))),
                "both replacements drawn high: {out:?}"
            );
            let (renderer, modifier, calls) = {
                let heard = heard.lock().unwrap();
                (heard.renderer.clone(), heard.modifier.clone(), heard.calls)
            };
            assert_eq!(calls, 2);
            assert_eq!(renderer.len(), 2);
            assert_eq!(modifier.len(), 2, "modifier once per hook");
            let own = renderer.iter().find(|s| s.id == OWN_ID).unwrap();
            let remote = renderer.iter().find(|s| s.id == REMOTE_ID).unwrap();
            let own_bobber = own.bobber().expect("own bobber payload");
            assert_eq!(own_bobber.owner, Some(OWN_WIRE as u32));
            assert_eq!(own_bobber.hooked_entity, None);
            assert!(matches!(own.payload, EntityRenderPayload::Bobber(_)));
            assert_eq!(own.partial, ALPHA as f32);
            assert_eq!(own.age, 6.5);
            assert!((own.yaw - 30.0).abs() < 1e-5, "yaw {}", own.yaw);
            assert!((own.pitch - 15.0).abs() < 1e-5, "pitch {}", own.pitch);
            assert_eq!(own.position, OWN_AT);
            assert_eq!(own.size, [0.25, 0.25]);
            assert!((own.eye_height - 0.2125).abs() < 1e-6);
            assert!(own.living().is_none());
            let remote_bobber = remote.bobber().expect("remote bobber payload");
            assert_eq!(remote_bobber.owner, Some(REMOTE_OWNER_WIRE as u32));
            assert_eq!(remote_bobber.hooked_entity, Some(HOOKED));
            assert_eq!(remote.age, 4.5);
            assert_eq!(remote.position, REMOTE_AT);
            assert_eq!(modifier[0].id, OWN_ID);
            assert_eq!(modifier[1].id, REMOTE_ID);
            {
                let motion = game.client.entity_motion.borrow();
                let tracked: Vec<u64> = motion
                    .iter()
                    .filter(|&&(_, id)| id != 0)
                    .map(|&(_, id)| id)
                    .collect();
                assert_eq!(
                    tracked,
                    [
                        sunrise_gameplay_common::game::MOTION_OBJECT | u64::from(OWN_ID),
                        sunrise_gameplay_common::game::MOTION_OBJECT | u64::from(REMOTE_ID),
                    ]
                );
                assert_eq!(
                    motion.last().copied(),
                    Some((out.len() as u32, 0)),
                    "motion span closed at the draw boundary"
                );
            }
            let lines_before = heard.lock().unwrap().renderer.len();
            let lines = game.fishing_line(lp, ALPHA, [320, 240]);
            assert_eq!(
                lines.len(),
                2,
                "one replacement line per hook, no stock line: {lines:?}"
            );
            assert!(lines.iter().all(|line| line.color == 0xFF11_2233));
            assert!(
                lines
                    .iter()
                    .all(|line| line.width == sunrise_client::gfx::outline_width(320)),
                "replacement lines take the window line width"
            );
            let remote_line = lines
                .iter()
                .find(|line| (line.start[0] - REMOTE_AT[0]).abs() < 1e-4)
                .expect("remote replacement line");
            assert!((remote_line.start[1] - (REMOTE_AT[1] + 0.25)).abs() < 1e-4);
            for axis in 0..3 {
                let drawn = remote_line.end[axis] - remote_line.start[axis];
                let offset =
                    f64::from(remote_bobber.line_origin_offset[axis]) - [0.0, 0.25, 0.0][axis];
                assert!(
                    (drawn - offset).abs() < 1e-4,
                    "line end follows line_origin_offset on axis {axis}"
                );
            }
            assert_eq!(
                heard.lock().unwrap().renderer.len(),
                lines_before,
                "the line does not consult the renderer again"
            );

            game.remote_hook_data(lp, REMOTE_ID, &hook_detach_value(0));
            assert_eq!(
                lp.common.lv.bodies.hooks.get(remote_key).unwrap().state,
                State::Hooked(HOOKED),
                "vanilla leaves currentState HOOKED_IN_ENTITY on detach"
            );
            heard.lock().unwrap().renderer.clear();
            heard.lock().unwrap().modifier.clear();
            game.client.entity_motion.borrow_mut().clear();
            let detached = hook_frame(game, lp);
            assert_eq!(detached.len(), 8);
            let renderer = heard.lock().unwrap().renderer.clone();
            let remote = renderer.iter().find(|s| s.id == REMOTE_ID).unwrap();
            assert_eq!(remote.bobber().unwrap().hooked_entity, None);
            assert_eq!(
                heard.lock().unwrap().modifier.len(),
                2,
                "modifier still once per hook after detach"
            );
            assert_eq!(
                game.client.entity_motion.borrow().last().copied(),
                Some((detached.len() as u32, 0))
            );
        },
    );
}

/// A renderer returning `Err` rolls back to the vanilla sprite quad for that frame only, keeps its
/// motion span empty and closed, runs the modifier once per hook, and draws again next frame.
#[test]
#[ignore = "daily"]
fn a_failed_fishing_bobber_renderer_falls_back_to_the_sprite_and_closes_motion() {
    in_scene(
        "a_failed_fishing_bobber_renderer_falls_back_to_the_sprite_and_closes_motion",
        |game, lp, heard| {
            heard.lock().unwrap().fail = true;
            let _ = spawn_hooks(game, lp);
            game.client.entity_motion.borrow_mut().clear();
            let out = hook_frame(game, lp);
            assert_eq!(out.len(), 8, "both hooks fall back to their quad: {out:?}");
            assert!(
                out.iter().all(|v| above(v).abs() < 1.0),
                "the fallback quad is at the hook: {out:?}"
            );
            let sprite = game
                .client
                .gui
                .atlas
                .sprites
                .get("entity/fishing/fishing_hook")
                .copied()
                .expect("fixture hook sprite");
            assert_eq!(
                out[0].uv,
                [sprite.u0, sprite.v1],
                "fallback keeps the vanilla sprite UV"
            );
            assert_eq!(heard.lock().unwrap().calls, 2, "asked once per hook");
            assert_eq!(
                heard.lock().unwrap().modifier.len(),
                2,
                "modifier once per hook on a failed replacement"
            );
            {
                let motion = game.client.entity_motion.borrow();
                for (i, &(start, id)) in motion.iter().enumerate() {
                    let end = motion.get(i + 1).map_or(out.len() as u32, |s| s.0);
                    if id != 0 {
                        assert_eq!(start, end, "failed replacement leaves no motion span");
                    }
                }
                assert_eq!(
                    motion.last().map(|&(_, id)| id),
                    Some(0),
                    "motion is closed before the fallback and later leash vertices"
                );
            }
            let lines = game.fishing_line(lp, ALPHA, [320, 240]);
            assert_eq!(
                lines.len(),
                16,
                "failed replacement falls back to the remote stock line: {lines:?}"
            );
            assert!(lines.iter().all(|line| line.color == 0xFF00_0000));
            heard.lock().unwrap().fail = false;
            game.client.entity_motion.borrow_mut().clear();
            let out = hook_frame(game, lp);
            assert_eq!(out.len(), 8);
            assert!(
                out.iter().all(|v| (400.0..=401.0).contains(&above(v))),
                "the next frame draws the renderer: {out:?}"
            );
            assert_eq!(heard.lock().unwrap().calls, 4);
            assert_eq!(heard.lock().unwrap().modifier.len(), 4);
            assert_eq!(
                game.client.entity_motion.borrow().last().copied(),
                Some((out.len() as u32, 0)),
                "successful replacement closes its motion span"
            );
        },
    );
}

/// A render-state modifier alone extracts the bobber payload once per hook and leaves the stock
/// quad untouched.
#[test]
#[ignore = "daily"]
fn a_modifier_only_fishing_bobber_route_extracts_its_payload() {
    in_scene(
        "a_modifier_only_fishing_bobber_route_extracts_its_payload",
        |game, lp, heard| {
            let (_own_key, _remote_key) = spawn_hooks(game, lp);
            let out = hook_frame(game, lp);
            assert_eq!(out.len(), 8, "stock quad drawn without a renderer: {out:?}");
            assert!(out.iter().all(|v| above(v).abs() < 1.0));
            {
                let heard = heard.lock().unwrap();
                assert_eq!(heard.renderer.len(), 0);
                assert_eq!(heard.calls, 0);
                assert_eq!(heard.modifier.len(), 2, "modifier once per hook");
                let own = heard.modifier.iter().find(|s| s.id == OWN_ID).unwrap();
                assert_eq!(own.bobber().unwrap().owner, Some(OWN_WIRE as u32));
                assert_eq!(own.bobber().unwrap().hooked_entity, None);
                assert_eq!(own.age, 6.5);
                let remote = heard.modifier.iter().find(|s| s.id == REMOTE_ID).unwrap();
                assert_eq!(
                    remote.bobber().unwrap().owner,
                    Some(REMOTE_OWNER_WIRE as u32)
                );
            }
            let first = verts(&out);
            let second = hook_frame(game, lp);
            assert_eq!(first, verts(&second), "stock quad is byte-identical");
            assert_eq!(
                heard.lock().unwrap().modifier.len(),
                4,
                "modifier runs once per hook each frame"
            );
        },
    );
}

/// With no renderer or modifier registered, fishing bobbers draw the vanilla sprite quad with no
/// motion marks, and two frames match byte for byte.
#[test]
#[ignore = "daily"]
fn an_unregistered_fishing_bobber_is_byte_identical_to_the_vanilla_route() {
    if super::native_entity_refs::tests::run_fresh_cases(
        "game::native_fishing_bobber_renderers_tests::an_unregistered_fishing_bobber_is_byte_identical_to_the_vanilla_route",
        "SUNRISE_FISHING_BOBBER_RENDERERS_PLAIN",
        &["plain"],
    ) {
        return;
    }
    super::native_entity_refs::tests::with_client_game(|game| {
        game.with_here(|game, lp| {
            game.init_remote_for_replay(lp).unwrap();
            game.resolve_entity_renderers(lp);
            let _ = spawn_hooks(game, lp);
            game.client.entity_motion.borrow_mut().clear();
            let out = hook_frame(game, lp);
            assert_eq!(out.len(), 8, "one quad per hook: {out:?}");
            assert!(
                out.iter().all(|v| above(v).abs() < 1.0),
                "near the hooks: {out:?}"
            );
            assert!(out.iter().all(|v| v.color == 0xFFFF_FFFF && v.layer == 0));
            let sprite = game
                .client
                .gui
                .atlas
                .sprites
                .get("entity/fishing/fishing_hook")
                .copied()
                .expect("fixture hook sprite");
            assert_eq!(out[0].uv, [sprite.u0, sprite.v1]);
            assert!(
                game.client.entity_motion.borrow().is_empty(),
                "the unregistered route adds no motion marks"
            );
            let second = hook_frame(game, lp);
            assert_eq!(verts(&out), verts(&second), "frames match byte for byte");
        })
    });
}
