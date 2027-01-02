//! `register_entity_renderers` for arrows and spectral arrows (#1296): a renderer registered for
//! `minecraft:arrow` or `minecraft:spectral_arrow` draws in place of the vanilla arrow model,
//! reading the projectile payload; with no renderer the family's draw is unchanged; an `Err`
//! leaves the stock draw for that frame; pickup particles never consult renderers or modifiers.
use super::native_entity_renderers::{EntityRendererTable, RegisteredEntityRenderer};
use super::pickups::{Collector, Taken};
use super::replicas::LivePose;
use mod_api::__private::entity_types as vt;
use mod_api::{
    BlockEntityDrawContext, ClientHost, EntityRef, EntityRenderState, EntityRenderStateModifier,
    EntityRenderer, Hooks, LayerTarget, RegisterEntityRenderersEvent,
    RegisterRenderStateModifiersEvent, RegistrationContext,
};
use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};
use sunrise_client::mesher::Vertex;
use sunrise_core::geometry::{Aabb, Vec3};
use sunrise_items::items::ItemStack;
use sunrise_sim::motion::PlayerMotion;
use sunrise_sim::projectiles::{Projectile, ProjectileKind};
use sunrise_sim::store::key::EntityKey;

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

/// What an arrow renderer last read.
#[derive(Default)]
struct Heard {
    state: Option<EntityRenderState>,
}

/// Draws a quad 100 blocks up and records the arrow frame it read.
struct ArrowPaint(Arc<Mutex<Heard>>);
impl EntityRenderer for ArrowPaint {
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

/// Draws a quad 200 blocks up and records the spectral arrow frame it read.
struct SpectralPaint(Arc<Mutex<Heard>>);
impl EntityRenderer for SpectralPaint {
    fn submit(
        &self,
        entity: &EntityRenderState,
        draw: &mut dyn BlockEntityDrawContext,
    ) -> Result<(), String> {
        self.0.lock().unwrap().state = Some(entity.clone());
        raised_quad(draw, 200.0);
        Ok(())
    }
}

/// An earlier arrow renderer that draws a quad 300 blocks up; replacement keeps it uncalled.
struct OldArrow(Arc<AtomicU32>);
impl EntityRenderer for OldArrow {
    fn submit(
        &self,
        _: &EntityRenderState,
        draw: &mut dyn BlockEntityDrawContext,
    ) -> Result<(), String> {
        self.0.fetch_add(1, Ordering::Relaxed);
        raised_quad(draw, 300.0);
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

/// Counts how many times extract-plus-modify ran for an arrow.
struct CountModifier(Arc<AtomicU32>);
impl EntityRenderStateModifier for CountModifier {
    fn modify(&self, _: &dyn ClientHost, _: Option<EntityRef>, _: &mut EntityRenderState) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

fn register_count_modifiers(
    calls: Arc<AtomicU32>,
    event: &mut RegisterRenderStateModifiersEvent<'_>,
) {
    for id in ["minecraft:arrow", "minecraft:spectral_arrow"] {
        event
            .modifiers
            .register(
                LayerTarget::Entity(id.into()),
                Arc::new(CountModifier(Arc::clone(&calls))),
            )
            .unwrap();
    }
}

/// The camera, north of the arrow and looking at it.
const CAMERA: glam::DVec3 = glam::DVec3::new(0.5, 64.0, -4.5);
/// The arrow's feet.
const FEET: [f64; 3] = [0.5, 64.0, 0.5];
/// The frame's partial tick.
const ALPHA: f64 = 0.5;
/// The arrow's yaw and pitch at the frame's current tick.
const YAW: f32 = 30.0;
const PITCH: f32 = -10.0;

/// How high above the arrow a vertex is, in blocks.
fn above(v: &Vertex) -> f32 {
    v.pos[1] - (FEET[1] - CAMERA.y) as f32
}

/// The vertex's fields, for a byte-for-byte comparison (`Vertex` is not `PartialEq`).
fn verts(out: &[Vertex]) -> Vec<([f32; 3], [f32; 2], u32, u32, u32, [i8; 4], [f32; 2])> {
    out.iter()
        .map(|v| (v.pos, v.uv, v.layer, v.color, v.light, v.normal, v.glint_uv))
        .collect()
}

fn arrow_at(kind: ProjectileKind, age: u32) -> Projectile {
    let mut arrow = Projectile::new(kind, Vec3::new(FEET[0], FEET[1], FEET[2]), None);
    arrow.age = age;
    arrow
}

/// Admits the arrow replica and leaves it moving from `old` to `at` over the frame.
fn admit_arrow(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    wire: u32,
    arrow: &Projectile,
) -> EntityKey {
    let [width, height, _] = arrow.kind.dimensions();
    let half = f64::from(width) / 2.0;
    let at = Vec3::new(FEET[0], FEET[1], FEET[2]);
    let bounds = Aabb::new(
        Vec3::new(at.x - half, at.y, at.z - half),
        Vec3::new(at.x + half, at.y + f64::from(height), at.z + half),
    );
    let kind = if matches!(arrow.kind, ProjectileKind::SpectralArrow { .. }) {
        vt::SPECTRAL_ARROW
    } else {
        vt::ARROW
    };
    let key = game.admit_object_replica(lp, wire, kind, at, [YAW, PITCH], bounds);
    let old_at = Vec3::new(at.x - 0.25, at.y + 0.5, at.z - 0.75);
    game.client
        .replicas
        .set_live_pose(key, LivePose::new(old_at, 10.0, 0.0));
    key
}

/// One frame of a live arrow, returning its replica key and vertices.
fn live_arrow_frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    wire: u32,
    arrow: Projectile,
) -> (EntityKey, Vec<Vertex>) {
    lp.common.lv.bodies.clear();
    let key = admit_arrow(game, lp, wire, &arrow);
    lp.common.lv.bodies.projectiles.insert(key, arrow);
    let live = lp.common.lv.bodies.projectiles.iter().map(|(key, a)| {
        let base = game
            .client
            .replica_store
            .view()
            .base(key)
            .expect("arrow base");
        let old = game
            .client
            .replicas
            .old_living(key)
            .expect("arrow old pose")
            .pos;
        let to = base.position();
        let at = [
            old.x + (to.x - old.x) * ALPHA,
            old.y + (to.y - old.y) * ALPHA,
            old.z + (to.z - old.z) * ALPHA,
        ];
        (key, a, at)
    });
    let mut out = Vec::new();
    game.projectile_geometry(lp, CAMERA, ALPHA, live, &mut out);
    (key, out)
}

fn arrow_frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    wire: u32,
    arrow: Projectile,
) -> Vec<Vertex> {
    live_arrow_frame(game, lp, wire, arrow).1
}

/// The scene's renderers, modifier counter and replacement probe.
struct Scene {
    arrow: Arc<Mutex<Heard>>,
    spectral: Arc<Mutex<Heard>>,
    old_calls: Arc<AtomicU32>,
    flaky: Arc<Flaky>,
    modifier_calls: Arc<AtomicU32>,
}

/// Runs `check` on a client game with prepared resources and the scene's arrow renderers,
/// resolved as the first load does. In a child process running only `test`: the registrations
/// and modifiers are kept once per process.
fn in_scene(
    test: &str,
    check: impl FnOnce(&mut crate::game::ClientGame<'_>, &mut crate::game::ClientTurn, &Scene),
) {
    if std::env::var_os("SUNRISE_ARROW_RENDERERS_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("game::client_side::native_arrow_renderers_tests::{test}"),
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_ARROW_RENDERERS_CHILD", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let scene = Scene {
        arrow: Arc::new(Mutex::new(Heard::default())),
        spectral: Arc::new(Mutex::new(Heard::default())),
        old_calls: Arc::new(AtomicU32::new(0)),
        flaky: Arc::new(Flaky::default()),
        modifier_calls: Arc::new(AtomicU32::new(0)),
    };
    struct OldScene(Arc<AtomicU32>);
    #[mod_api::__subscriptions]
    impl Hooks for OldScene {
        fn register_entity_renderers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterEntityRenderersEvent<'_>,
        ) {
            event.renderers.register(
                "minecraft:arrow".into(),
                Arc::new(OldArrow(Arc::clone(&self.0))),
            );
        }
    }
    struct CallScene {
        arrow: Arc<Mutex<Heard>>,
        spectral: Arc<Mutex<Heard>>,
        modifier_calls: Arc<AtomicU32>,
    }
    #[mod_api::__subscriptions]
    impl Hooks for CallScene {
        fn register_entity_renderers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterEntityRenderersEvent<'_>,
        ) {
            event.renderers.register(
                "minecraft:arrow".into(),
                Arc::new(ArrowPaint(self.arrow.clone())),
            );
            event.renderers.register(
                "minecraft:spectral_arrow".into(),
                Arc::new(SpectralPaint(self.spectral.clone())),
            );
        }
        fn register_render_state_modifiers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterRenderStateModifiersEvent<'_>,
        ) {
            register_count_modifiers(Arc::clone(&self.modifier_calls), event);
        }
    }
    struct RefuseScene {
        flaky: Arc<Flaky>,
        modifier_calls: Arc<AtomicU32>,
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
                .register("minecraft:arrow".into(), self.flaky.clone());
        }
        fn register_render_state_modifiers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterRenderStateModifiersEvent<'_>,
        ) {
            register_count_modifiers(Arc::clone(&self.modifier_calls), event);
        }
    }
    let mods = if test.starts_with("a_failed") {
        vec![mod_api::ModEntry::new(
            "scene",
            Box::new(RefuseScene {
                flaky: scene.flaky.clone(),
                modifier_calls: scene.modifier_calls.clone(),
            }),
        )]
    } else {
        vec![
            mod_api::ModEntry::new("old_scene", Box::new(OldScene(scene.old_calls.clone()))),
            mod_api::ModEntry::new(
                "scene",
                Box::new(CallScene {
                    arrow: scene.arrow.clone(),
                    spectral: scene.spectral.clone(),
                    modifier_calls: scene.modifier_calls.clone(),
                }),
            ),
        ]
    }
    .into();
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
fn arrow_and_spectral_arrow_renderers_resolve_to_their_own_slots() {
    let arrow: Arc<dyn EntityRenderer> = Arc::new(ArrowPaint(Default::default()));
    let spectral: Arc<dyn EntityRenderer> = Arc::new(SpectralPaint(Default::default()));
    let catalog = sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap();
    let known = |id: &str| {
        [
            "minecraft:arrow",
            "minecraft:spectral_arrow",
            "minecraft:snowball",
        ]
        .contains(&id)
    };
    let registered = BTreeMap::from([
        (
            "minecraft:arrow".to_owned(),
            RegisteredEntityRenderer::new(arrow.clone(), None),
        ),
        (
            "minecraft:spectral_arrow".to_owned(),
            RegisteredEntityRenderer::new(spectral.clone(), None),
        ),
    ]);
    let (table, unknown) =
        EntityRendererTable::resolve(&registered, &[], &Default::default(), &catalog, known);
    assert_eq!(unknown, Vec::<String>::new());
    let got_arrow = table.arrow(false).expect("arrow slot");
    assert!(Arc::ptr_eq(&got_arrow.renderer, &arrow));
    let got_spectral = table.arrow(true).expect("spectral arrow slot");
    assert!(Arc::ptr_eq(&got_spectral.renderer, &spectral));
    assert!(!Arc::ptr_eq(&got_arrow.renderer, &got_spectral.renderer));

    let only_arrow = BTreeMap::from([(
        "minecraft:arrow".to_owned(),
        RegisteredEntityRenderer::new(arrow.clone(), None),
    )]);
    let (table, unknown) =
        EntityRendererTable::resolve(&only_arrow, &[], &Default::default(), &catalog, known);
    assert_eq!(unknown, Vec::<String>::new());
    assert!(table.arrow(false).is_some());
    assert!(table.arrow(true).is_none());

    let only_spectral = BTreeMap::from([(
        "minecraft:spectral_arrow".to_owned(),
        RegisteredEntityRenderer::new(spectral.clone(), None),
    )]);
    let (table, unknown) =
        EntityRendererTable::resolve(&only_spectral, &[], &Default::default(), &catalog, known);
    assert_eq!(unknown, Vec::<String>::new());
    assert!(table.arrow(false).is_none());
    assert!(table.arrow(true).is_some());

    let other_projectile = BTreeMap::from([(
        "minecraft:snowball".to_owned(),
        RegisteredEntityRenderer::new(arrow.clone(), None),
    )]);
    let (table, unknown) =
        EntityRendererTable::resolve(&other_projectile, &[], &Default::default(), &catalog, known);
    assert_eq!(unknown, Vec::<String>::new());
    assert!(table.arrow(false).is_none());
    assert!(table.arrow(true).is_none());

    let (table, unknown) = EntityRendererTable::resolve(
        &Default::default(),
        &[],
        &Default::default(),
        &catalog,
        known,
    );
    assert_eq!(unknown, Vec::<String>::new());
    assert!(table.arrow(false).is_none());
    assert!(table.arrow(true).is_none());
}

#[test]
#[ignore = "daily"]
fn a_registered_arrow_draws_its_renderer_with_synced_tipped_color() {
    in_scene(
        "a_registered_arrow_draws_its_renderer_with_synced_tipped_color",
        |game, lp, scene| {
            let mut arrow = arrow_at(
                ProjectileKind::Arrow {
                    base_damage: 2.0,
                    critical: true,
                    effect: Some(("minecraft:poison", 100)),
                },
                7,
            );
            let state = arrow.arrow.as_mut().expect("arrow state");
            state.effect_color = 0x0033_6699;
            state.in_ground = true;
            state.shake = 5;
            state.pickup_item = ItemStack::new("minecraft:arrow", 1);
            let drawn = arrow_frame(game, lp, 91, arrow);
            assert_eq!(drawn.len(), 4, "one quad and no arrow model: {drawn:?}");
            assert!(drawn.iter().all(|v| (100.0..=101.0).contains(&above(v))));
            assert_eq!(
                scene.old_calls.load(Ordering::Relaxed),
                0,
                "the later renderer replaced the earlier one"
            );
            assert_eq!(scene.modifier_calls.load(Ordering::Relaxed), 1);
            assert!(
                scene.spectral.lock().unwrap().state.is_none(),
                "spectral slot was not asked for an arrow"
            );
            let state = scene
                .arrow
                .lock()
                .unwrap()
                .state
                .take()
                .expect("the arrow renderer was asked");
            assert_eq!(state.id, 91);
            assert_eq!(state.partial, ALPHA as f32);
            assert_eq!(state.age, 7.5);
            assert_eq!(state.yaw, 20.0);
            assert_eq!(state.pitch, -5.0);
            assert!(state.living().is_none());
            let payload = state.projectile().expect("projectile payload");
            assert!(payload.item.is_some(), "the pickup stack is carried");
            assert_eq!(
                payload.effect_color,
                Some(0x0033_6699),
                "the synced colour wins over the local pickup stack and effect"
            );
            assert!(payload.critical);
            assert!(payload.in_ground);
            assert_eq!(payload.shake, 5);
            assert!(!payload.dangerous);
            assert_eq!(payload.velocity, [0.25, -0.5, 0.75]);

            let mut untipped = arrow_at(
                ProjectileKind::Arrow {
                    base_damage: 2.0,
                    critical: false,
                    effect: None,
                },
                7,
            );
            untipped
                .arrow
                .as_mut()
                .expect("arrow state")
                .pickup_item
                .count = 0;
            let drawn = arrow_frame(game, lp, 92, untipped);
            assert!(drawn.iter().all(|v| (100.0..=101.0).contains(&above(v))));
            assert_eq!(scene.modifier_calls.load(Ordering::Relaxed), 2);
            let state = scene
                .arrow
                .lock()
                .unwrap()
                .state
                .take()
                .expect("the arrow renderer was asked again");
            let payload = state.projectile().expect("projectile payload");
            assert_eq!(
                payload.effect_color, None,
                "an untipped arrow has no colour"
            );
            assert!(payload.item.is_none(), "an empty pickup stack is none");
        },
    );
}

#[test]
#[ignore = "daily"]
fn spectral_arrow_uses_its_own_slot_and_reports_no_effect_color() {
    in_scene(
        "spectral_arrow_uses_its_own_slot_and_reports_no_effect_color",
        |game, lp, scene| {
            let mut spectral = arrow_at(
                ProjectileKind::SpectralArrow {
                    base_damage: 2.0,
                    critical: false,
                },
                4,
            );
            spectral
                .arrow
                .as_mut()
                .expect("spectral arrow state")
                .effect_color = 0x0044_5566;
            let drawn = arrow_frame(game, lp, 93, spectral);
            assert_eq!(drawn.len(), 4, "one quad and no arrow model: {drawn:?}");
            assert!(
                drawn.iter().all(|v| (200.0..=201.0).contains(&above(v))),
                "the spectral arrow renderer drew, not the arrow one: {drawn:?}"
            );
            assert!(scene.arrow.lock().unwrap().state.is_none());
            assert_eq!(scene.modifier_calls.load(Ordering::Relaxed), 1);
            let state = scene
                .spectral
                .lock()
                .unwrap()
                .state
                .take()
                .expect("the spectral arrow renderer was asked");
            assert_eq!(state.id, 93);
            let payload = state.projectile().expect("projectile payload");
            assert_eq!(
                payload.effect_color, None,
                "spectral arrows report no tipped colour"
            );
            assert!(!payload.critical);
            assert!(!payload.in_ground);
            assert_eq!(payload.shake, 0);
            assert!(!payload.dangerous);
            assert_eq!(payload.velocity, [0.25, -0.5, 0.75]);

            let arrow = arrow_at(
                ProjectileKind::Arrow {
                    base_damage: 1.0,
                    critical: false,
                    effect: None,
                },
                4,
            );
            let drawn = arrow_frame(game, lp, 94, arrow);
            assert!(drawn.iter().all(|v| (100.0..=101.0).contains(&above(v))));
            let state = scene
                .arrow
                .lock()
                .unwrap()
                .state
                .take()
                .expect("the arrow renderer was asked");
            assert!(state.projectile().is_some());
            assert!(
                scene.spectral.lock().unwrap().state.is_none(),
                "arrow draw did not use the spectral slot"
            );
            assert_eq!(scene.modifier_calls.load(Ordering::Relaxed), 2);
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_failed_arrow_renderer_falls_back_to_the_stock_arrow_for_that_frame_only() {
    in_scene(
        "a_failed_arrow_renderer_falls_back_to_the_stock_arrow_for_that_frame_only",
        |game, lp, scene| {
            let arrow = arrow_at(
                ProjectileKind::Arrow {
                    base_damage: 2.0,
                    critical: false,
                    effect: None,
                },
                7,
            );
            let drawn = arrow_frame(game, lp, 95, arrow.clone());
            assert!(
                !drawn.is_empty(),
                "the failing frame falls back to the arrow model"
            );
            assert!(
                drawn.iter().all(|v| above(v) < 10.0),
                "the failing frame keeps no raised renderer quad: {drawn:?}"
            );
            assert_eq!(scene.flaky.calls(), 1);
            assert_eq!(scene.modifier_calls.load(Ordering::Relaxed), 1);

            let drawn = arrow_frame(game, lp, 95, arrow);
            assert_eq!(scene.flaky.calls(), 2, "asked again on the next frame");
            assert_eq!(scene.modifier_calls.load(Ordering::Relaxed), 2);
            assert_eq!(drawn.len(), 4, "one quad and no arrow model: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));
        },
    );
}

#[test]
#[ignore = "daily"]
fn pickup_arrow_never_consults_the_arrow_renderer_or_modifiers() {
    in_scene(
        "pickup_arrow_never_consults_the_arrow_renderer_or_modifiers",
        |game, lp, scene| {
            lp.common.pl.player.set_live(PlayerMotion::new(
                game.common.motion,
                Vec3::new(FEET[0] + 3.0, FEET[1], FEET[2]),
            ));
            let arrow = arrow_at(
                ProjectileKind::Arrow {
                    base_damage: 2.0,
                    critical: false,
                    effect: None,
                },
                7,
            );
            let (key, live) = live_arrow_frame(game, lp, 96, arrow.clone());
            assert!(live.iter().all(|v| (100.0..=101.0).contains(&above(v))));
            assert_eq!(scene.modifier_calls.load(Ordering::Relaxed), 1);
            assert!(scene.arrow.lock().unwrap().state.take().is_some());

            let pose = game.replica_snapshot_pose(lp, key).expect("arrow pose");
            lp.common.lv.bodies.clear();
            game.add_pickup(
                lp,
                Taken::Arrow(Box::new(arrow)),
                Collector::Player,
                96,
                pose,
            );
            game.tick_pickups(lp);
            let mut out = Vec::new();
            game.pickup_arrow_geometry(lp, CAMERA, ALPHA, &mut out);
            assert_eq!(
                scene.modifier_calls.load(Ordering::Relaxed),
                1,
                "pickup did not run modifiers"
            );
            assert!(
                scene.arrow.lock().unwrap().state.is_none(),
                "pickup did not consult the renderer"
            );
            assert!(!out.is_empty(), "the stock pickup arrow draws");
            assert!(
                out.iter().all(|v| above(v) < 10.0),
                "the pickup kept the stock arrow, not a raised renderer quad: {out:?}"
            );
        },
    );
}

#[test]
#[ignore = "daily"]
fn an_unregistered_arrow_is_byte_identical_to_the_stock_draw() {
    if std::env::var_os("SUNRISE_ARROW_RENDERERS_PLAIN").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "game::client_side::native_arrow_renderers_tests::an_unregistered_arrow_is_byte_identical_to_the_stock_draw",
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_ARROW_RENDERERS_PLAIN", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    super::native_entity_refs::tests::with_client_game(|game| {
        game.with_here(|game, lp| {
            game.resolve_entity_renderers(lp);
            let arrow = arrow_at(
                ProjectileKind::Arrow {
                    base_damage: 2.0,
                    critical: false,
                    effect: None,
                },
                7,
            );
            let first = arrow_frame(game, lp, 97, arrow.clone());
            assert!(!first.is_empty(), "its stock arrow model");
            assert!(
                first.iter().all(|v| above(v) < 10.0),
                "near the arrow: {first:?}"
            );
            let second = arrow_frame(game, lp, 97, arrow);
            assert_eq!(
                verts(&first),
                verts(&second),
                "two frames of the same arrow match byte for byte"
            );
        })
    });
}
