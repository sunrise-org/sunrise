//! `register_entity_renderers` for firework rockets (#1296): a renderer registered for
//! `minecraft:firework_rocket` draws in place of the ground-item draw, reading `rocket()`; with no
//! renderer the ground-item draw is unchanged; render-state modifiers run once per eligible rocket
//! across absent, successful and failed outcomes.
use mod_api::__private::entity_types as vt;
use mod_api::{
    BlockEntityDrawContext, ClientHost, EntityRef, EntityRenderState, EntityRenderStateModifier,
    EntityRenderer, Hooks, LayerTarget, ModEntry, RegisterEntityRenderersEvent,
    RegisterRenderStateModifiersEvent, RegistrationContext,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};
use sunrise_client::mesher::Vertex;
use sunrise_core::geometry::Vec3;
use sunrise_gameplay_common::game::fireworks::Rocket;

const CAMERA: glam::DVec3 = glam::DVec3::new(0.5, 64.0, 0.5);
const START: [f64; 3] = [0.5, 64.0, 4.5];
const ALPHA: f64 = 0.5;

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
}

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

struct Counting {
    calls: Arc<AtomicU32>,
    heard: Arc<Mutex<Heard>>,
}
impl EntityRenderStateModifier for Counting {
    fn modify(&self, _: &dyn ClientHost, _: Option<EntityRef>, state: &mut EntityRenderState) {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.heard.lock().unwrap().state = Some(state.clone());
    }
}

fn start() -> Vec3 {
    Vec3::new(START[0], START[1], START[2])
}

fn rocket() -> Rocket {
    Rocket::remote(start())
}

/// Admits the rocket replica under wire `id` and draws one frame of rockets for it.
fn frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    rocket: Rocket,
) -> Vec<Vertex> {
    let start = start();
    lp.common.lv.bodies.clear();
    let key = game.admit_object_replica(
        lp,
        id,
        vt::FIREWORK_ROCKET,
        start,
        [0.0; 2],
        Rocket::bounds_at(start),
    );
    lp.common.lv.bodies.rockets.insert(key, rocket);
    game.client.entity_motion.borrow_mut().clear();
    let mut out = Vec::new();
    game.rocket_geometry(lp, CAMERA, ALPHA, &mut out, &[key]);
    out
}

fn verts(out: &[Vertex]) -> Vec<([f32; 3], [f32; 2], u32, u32, u32, [i8; 4], [f32; 2])> {
    out.iter()
        .map(|v| (v.pos, v.uv, v.layer, v.color, v.light, v.normal, v.glint_uv))
        .collect()
}

fn motion_marks(game: &crate::game::ClientGame<'_>) -> Vec<(u32, u64)> {
    game.client.entity_motion.borrow().clone()
}

fn id_mark(id: u32) -> u64 {
    sunrise_gameplay_common::game::MOTION_OBJECT | u64::from(id)
}

fn empty_stack(rocket: &mut Rocket) {
    let mut stack = (*rocket.item).clone();
    stack.count = 0;
    rocket.item = Arc::new(stack);
}

/// Spawn the test body in a child process: renderer and modifier registrations are kept once per
/// process.
fn in_child(test: &str) -> bool {
    if std::env::var_os("SUNRISE_FIREWORK_ROCKET_RENDERERS_CHILD").is_some() {
        return false;
    }
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("game::native_firework_rocket_renderers_tests::{test}"),
            "--include-ignored",
            "--nocapture",
        ])
        .env("SUNRISE_FIREWORK_ROCKET_RENDERERS_CHILD", "1")
        .status()
        .unwrap();
    assert!(status.success());
    true
}

#[test]
#[ignore = "daily"]
fn a_registered_firework_rocket_draws_its_renderer_and_runs_modifiers_once() {
    if in_child("a_registered_firework_rocket_draws_its_renderer_and_runs_modifiers_once") {
        return;
    }
    let renderer_heard = Arc::new(Mutex::new(Heard::default()));
    let modifier_heard = Arc::new(Mutex::new(Heard::default()));
    let modifier_calls = Arc::new(AtomicU32::new(0));
    struct Scene {
        renderer_heard: Arc<Mutex<Heard>>,
        modifier_heard: Arc<Mutex<Heard>>,
        modifier_calls: Arc<AtomicU32>,
    }
    #[mod_api::__subscriptions]
    impl Hooks for Scene {
        fn register_entity_renderers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterEntityRenderersEvent<'_>,
        ) {
            event.renderers.register(
                "minecraft:firework_rocket".into(),
                Arc::new(Paint(self.renderer_heard.clone())),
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
                    LayerTarget::Entity("minecraft:firework_rocket".into()),
                    Arc::new(Counting {
                        calls: self.modifier_calls.clone(),
                        heard: self.modifier_heard.clone(),
                    }),
                )
                .unwrap();
        }
    }
    mod_platform::testing::with_mods(
        vec![ModEntry::new(
            "scene",
            Box::new(Scene {
                renderer_heard: renderer_heard.clone(),
                modifier_heard: modifier_heard.clone(),
                modifier_calls: modifier_calls.clone(),
            }),
        )]
        .into(),
        || {
            crate::game::client_side::mods_client::register_entity_renderers(
                sunrise_gameplay_common::game::execution_role::ExecutionRole::Client,
            );
            crate::game::client_side::mods_client::register_render_state_modifiers(
                sunrise_gameplay_common::game::execution_role::ExecutionRole::Client,
            );
            super::native_entity_refs::tests::with_client_game(|game| {
                game.with_here(|game, lp| {
                    game.resolve_entity_renderers(lp);
                    let mut base = rocket();
                    base.life = 6;
                    let drawn = frame(game, lp, 81, base.clone());
                    assert_eq!(drawn.len(), 4, "the renderer's quad: {drawn:?}");
                    assert!(drawn.iter().all(|v| (100.0..=101.0).contains(&v.pos[1])));
                    assert_eq!(modifier_calls.load(Ordering::Relaxed), 1);
                    let state = modifier_heard
                        .lock()
                        .unwrap()
                        .state
                        .take()
                        .expect("the modifier was asked");
                    assert_eq!(state.id, 81);
                    assert_eq!(state.partial, 0.5);
                    assert_eq!(state.age, 6.5);
                    assert_eq!((state.yaw, state.pitch), (0.0, 0.0));
                    let payload = state.rocket().expect("rocket payload");
                    assert!(!payload.angled);
                    assert_eq!(payload.stack.as_ref().expect("launched stack").count(), 1);
                    let state = renderer_heard
                        .lock()
                        .unwrap()
                        .state
                        .take()
                        .expect("the renderer was asked");
                    assert_eq!(state.id, 81);
                    assert_eq!(state.age, 6.5);
                    assert!(state.rocket().is_some());
                    assert!(state.living().is_none());

                    let mut angled = base.clone();
                    angled.angled = true;
                    let drawn = frame(game, lp, 82, angled);
                    assert_eq!(drawn.len(), 4, "the renderer's quad: {drawn:?}");
                    assert_eq!(modifier_calls.load(Ordering::Relaxed), 2);
                    assert!(
                        modifier_heard
                            .lock()
                            .unwrap()
                            .state
                            .take()
                            .unwrap()
                            .rocket()
                            .unwrap()
                            .angled
                    );
                    assert!(
                        renderer_heard
                            .lock()
                            .unwrap()
                            .state
                            .take()
                            .unwrap()
                            .rocket()
                            .unwrap()
                            .angled
                    );

                    let mut empty = base.clone();
                    empty_stack(&mut empty);
                    let drawn = frame(game, lp, 83, empty);
                    assert_eq!(drawn.len(), 4, "an empty stack still asks the renderer");
                    assert_eq!(modifier_calls.load(Ordering::Relaxed), 3);
                    assert!(
                        modifier_heard
                            .lock()
                            .unwrap()
                            .state
                            .take()
                            .unwrap()
                            .rocket()
                            .unwrap()
                            .stack
                            .is_none()
                    );
                    assert!(
                        renderer_heard
                            .lock()
                            .unwrap()
                            .state
                            .take()
                            .unwrap()
                            .rocket()
                            .unwrap()
                            .stack
                            .is_none()
                    );

                    let mut attached = base;
                    attached.attached = true;
                    let drawn = frame(game, lp, 84, attached);
                    assert!(drawn.is_empty(), "attached rockets are never asked");
                    assert_eq!(modifier_calls.load(Ordering::Relaxed), 3);
                    assert!(modifier_heard.lock().unwrap().state.take().is_none());
                    assert!(renderer_heard.lock().unwrap().state.take().is_none());

                    let mut attached_to = rocket();
                    attached_to.attached_to = Some(9);
                    let drawn = frame(game, lp, 85, attached_to);
                    assert!(drawn.is_empty(), "attached_to rockets are never asked");
                    assert_eq!(modifier_calls.load(Ordering::Relaxed), 3);
                });
            });
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_failed_firework_rocket_renderer_falls_back_once_and_runs_modifiers_once() {
    if in_child("a_failed_firework_rocket_renderer_falls_back_once_and_runs_modifiers_once") {
        return;
    }
    let flaky = Arc::new(Flaky::default());
    let modifier_heard = Arc::new(Mutex::new(Heard::default()));
    let modifier_calls = Arc::new(AtomicU32::new(0));
    struct Scene {
        flaky: Arc<Flaky>,
        modifier_heard: Arc<Mutex<Heard>>,
        modifier_calls: Arc<AtomicU32>,
    }
    #[mod_api::__subscriptions]
    impl Hooks for Scene {
        fn register_entity_renderers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterEntityRenderersEvent<'_>,
        ) {
            event
                .renderers
                .register("minecraft:firework_rocket".into(), self.flaky.clone());
        }
        fn register_render_state_modifiers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterRenderStateModifiersEvent<'_>,
        ) {
            event
                .modifiers
                .register(
                    LayerTarget::Entity("minecraft:firework_rocket".into()),
                    Arc::new(Counting {
                        calls: self.modifier_calls.clone(),
                        heard: self.modifier_heard.clone(),
                    }),
                )
                .unwrap();
        }
    }
    mod_platform::testing::with_mods(
        vec![ModEntry::new(
            "scene",
            Box::new(Scene {
                flaky: flaky.clone(),
                modifier_heard: modifier_heard.clone(),
                modifier_calls: modifier_calls.clone(),
            }),
        )]
        .into(),
        || {
            crate::game::client_side::mods_client::register_entity_renderers(
                sunrise_gameplay_common::game::execution_role::ExecutionRole::Client,
            );
            crate::game::client_side::mods_client::register_render_state_modifiers(
                sunrise_gameplay_common::game::execution_role::ExecutionRole::Client,
            );
            super::native_entity_refs::tests::with_client_game(|game| {
                game.with_here(|game, lp| {
                    game.resolve_entity_renderers(lp);
                    let base = rocket();
                    let drawn = frame(game, lp, 91, base.clone());
                    assert_eq!(flaky.calls(), 1);
                    assert_eq!(modifier_calls.load(Ordering::Relaxed), 1);
                    assert!(!drawn.is_empty(), "the stock ground item falls back");
                    assert!(
                        drawn.iter().all(|v| v.pos[1] < 50.0),
                        "the refused renderer's quad is rolled back: {drawn:?}"
                    );
                    let marks = motion_marks(game);
                    assert_eq!(
                        marks.iter().filter(|m| m.1 == id_mark(91)).count(),
                        1,
                        "motion marked once on fallback: {marks:?}"
                    );
                    assert_eq!(marks.last(), Some(&(drawn.len() as u32, 0)));

                    let drawn = frame(game, lp, 91, base);
                    assert_eq!(flaky.calls(), 2, "asked again on the next frame");
                    assert_eq!(modifier_calls.load(Ordering::Relaxed), 2);
                    assert_eq!(drawn.len(), 4, "the later renderer: {drawn:?}");
                    assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&v.pos[1])));
                    let marks = motion_marks(game);
                    assert_eq!(marks.iter().filter(|m| m.1 == id_mark(91)).count(), 1);
                    assert_eq!(marks.last(), Some(&(drawn.len() as u32, 0)));
                });
            });
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_modifier_only_firework_rocket_keeps_stock_geometry_and_runs_modifier_once() {
    if in_child("a_modifier_only_firework_rocket_keeps_stock_geometry_and_runs_modifier_once") {
        return;
    }
    let modifier_heard = Arc::new(Mutex::new(Heard::default()));
    let modifier_calls = Arc::new(AtomicU32::new(0));
    struct Scene {
        modifier_heard: Arc<Mutex<Heard>>,
        modifier_calls: Arc<AtomicU32>,
    }
    #[mod_api::__subscriptions]
    impl Hooks for Scene {
        fn register_render_state_modifiers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterRenderStateModifiersEvent<'_>,
        ) {
            event
                .modifiers
                .register(
                    LayerTarget::Entity("minecraft:firework_rocket".into()),
                    Arc::new(Counting {
                        calls: self.modifier_calls.clone(),
                        heard: self.modifier_heard.clone(),
                    }),
                )
                .unwrap();
        }
    }
    mod_platform::testing::with_mods(
        vec![ModEntry::new(
            "scene",
            Box::new(Scene {
                modifier_heard: modifier_heard.clone(),
                modifier_calls: modifier_calls.clone(),
            }),
        )]
        .into(),
        || {
            crate::game::client_side::mods_client::register_entity_renderers(
                sunrise_gameplay_common::game::execution_role::ExecutionRole::Client,
            );
            crate::game::client_side::mods_client::register_render_state_modifiers(
                sunrise_gameplay_common::game::execution_role::ExecutionRole::Client,
            );
            super::native_entity_refs::tests::with_client_game(|game| {
                game.with_here(|game, lp| {
                    game.resolve_entity_renderers(lp);
                    let mut base = rocket();
                    base.life = 2;
                    let drawn = frame(game, lp, 101, base.clone());
                    assert!(!drawn.is_empty(), "the stock ground item still draws");
                    assert!(drawn.iter().all(|v| v.pos[1] < 50.0));
                    assert_eq!(modifier_calls.load(Ordering::Relaxed), 1);
                    let state = modifier_heard
                        .lock()
                        .unwrap()
                        .state
                        .take()
                        .expect("the modifier was asked");
                    assert_eq!(state.age, 2.5);
                    let payload = state.rocket().expect("rocket payload");
                    assert!(!payload.angled);
                    assert_eq!(payload.stack.as_ref().expect("launched stack").count(), 1);
                    let marks = motion_marks(game);
                    assert_eq!(marks.iter().filter(|m| m.1 == id_mark(101)).count(), 1);

                    let mut angled = base.clone();
                    angled.angled = true;
                    let _ = frame(game, lp, 102, angled);
                    assert_eq!(modifier_calls.load(Ordering::Relaxed), 2);
                    assert!(
                        modifier_heard
                            .lock()
                            .unwrap()
                            .state
                            .take()
                            .unwrap()
                            .rocket()
                            .unwrap()
                            .angled
                    );

                    let mut empty = base;
                    empty_stack(&mut empty);
                    let drawn = frame(game, lp, 103, empty);
                    assert!(drawn.is_empty(), "an empty stack draws nothing");
                    assert_eq!(modifier_calls.load(Ordering::Relaxed), 3);
                    assert!(
                        modifier_heard
                            .lock()
                            .unwrap()
                            .state
                            .take()
                            .unwrap()
                            .rocket()
                            .unwrap()
                            .stack
                            .is_none()
                    );
                });
            });
        },
    );
}

#[test]
#[ignore = "daily"]
fn an_unregistered_firework_rocket_is_byte_identical_to_the_vanilla_route() {
    if in_child("an_unregistered_firework_rocket_is_byte_identical_to_the_vanilla_route") {
        return;
    }
    super::native_entity_refs::tests::with_client_game(|game| {
        game.with_here(|game, lp| {
            game.resolve_entity_renderers(lp);
            let base = rocket();
            let first = frame(game, lp, 111, base.clone());
            assert!(!first.is_empty(), "the vanilla ground item");
            assert!(first.iter().all(|v| v.pos[1] < 50.0));
            let marks = motion_marks(game);
            assert_eq!(marks.iter().filter(|m| m.1 == id_mark(111)).count(), 1);
            assert_eq!(marks.last(), Some(&(first.len() as u32, 0)));

            let second = frame(game, lp, 111, base);
            assert_eq!(
                verts(&first),
                verts(&second),
                "two frames of the same rocket match byte for byte"
            );

            let mut angled = rocket();
            angled.angled = true;
            let turned = frame(game, lp, 112, angled);
            assert!(!turned.is_empty(), "the angled ground item");
            assert_ne!(
                verts(&first),
                verts(&turned),
                "the angled pose differs from the level pose"
            );
        })
    });
}
