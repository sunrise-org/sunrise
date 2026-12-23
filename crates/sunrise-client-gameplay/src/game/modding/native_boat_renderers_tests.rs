//! `register_entity_renderers` for boats, chest boats and rafts (#1296): a renderer registered
//! for one of the 22 types draws in place of that hull, reading the hurt, bubble and paddle
//! state, with the water patch still drawn as route finishing; with no renderer the family's
//! own geometry is unchanged; an `Err` leaves the hull for just that draw.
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
use sunrise_gameplay_common::game::boats_common::Boat;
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

/// What the boat renderer last read, and whether it was asked.
#[derive(Default)]
struct Heard {
    state: Option<EntityRenderState>,
}

/// Draws a quad 100 blocks up and records the frame it read.
struct Hull(Arc<Mutex<Heard>>);
impl EntityRenderer for Hull {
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

/// The camera, south of a boat at `FEET` and looking at it.
const CAMERA: glam::DVec3 = glam::DVec3::new(0.5, 64.0, -4.5);
/// The boat's floor position.
const FEET: [f64; 3] = [0.5, 64.0, 0.5];
/// Half the boat's width and height, as `AbstractBoat`'s bounding box.
const HALF: [f64; 3] = [0.6875, 0.0, 0.6875];
const HEIGHT_BOX: f64 = 0.5625;
/// The frame's partial tick, passed through to `EntityRenderState`.
const ALPHA: f64 = 0.5;

/// How high above the entity a vertex is, in blocks.
fn above(v: &Vertex) -> f32 {
    v.pos[1] - (FEET[1] - CAMERA.y) as f32
}

/// The vertex's fields, for a byte-for-byte comparison (`Vertex` is not `PartialEq`).
fn verts(out: &[Vertex]) -> Vec<([f32; 3], [f32; 2], u32, u32, u32, [i8; 4], [f32; 2])> {
    out.iter()
        .map(|v| (v.pos, v.uv, v.layer, v.color, v.light, v.normal, v.glint_uv))
        .collect()
}

/// Admits the boat replica under wire `wire` with a `Boat` body, as the packet path does.
fn admit_boat(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    wire: u32,
    wood: &str,
    chest: bool,
) -> EntityKey {
    let bounds = Aabb::new(
        Vec3::new(FEET[0] - HALF[0], FEET[1] - HALF[1], FEET[2] - HALF[2]),
        Vec3::new(FEET[0] + HALF[0], FEET[1] + HEIGHT_BOX, FEET[2] + HALF[2]),
    );
    let kind = match (wood, chest) {
        ("oak", false) => vt::OAK_BOAT,
        ("oak", true) => vt::OAK_CHEST_BOAT,
        ("bamboo", false) => vt::BAMBOO_RAFT,
        ("bamboo", true) => vt::BAMBOO_CHEST_RAFT,
        _ => unreachable!(),
    };
    let at = Vec3::new(FEET[0], FEET[1], FEET[2]);
    let key = game.admit_object_replica(lp, wire, kind, at, [0.0, 0.0], bounds);
    let mut boat = Boat::new(wood.into(), at, 0.0);
    boat.chest = chest;
    boat.age = 6;
    boat.hurt_time = 3;
    boat.damage = 2.0;
    boat.hurt_dir = -1;
    lp.common.lv.bodies.boats.insert(key, boat);
    key
}

/// The vertices one frame of boats draws for a single entity.
fn boat_frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    wood: &str,
    chest: bool,
) -> Vec<Vertex> {
    lp.common.lv.bodies.clear();
    let key = admit_boat(game, lp, id, wood, chest);
    let mut out = Vec::new();
    game.boat_geometry(lp, CAMERA, ALPHA, &mut out, &[key]);
    out
}

#[test]
fn boat_registrations_resolve_to_their_wood_and_chest_slots() {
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
    let registered = std::collections::BTreeMap::from([
        (
            "minecraft:oak_boat".to_owned(),
            RegisteredEntityRenderer::new(Arc::new(Mark), None),
        ),
        (
            "minecraft:oak_chest_boat".to_owned(),
            RegisteredEntityRenderer::new(Arc::new(Mark), None),
        ),
        (
            "minecraft:bamboo_raft".to_owned(),
            RegisteredEntityRenderer::new(Arc::new(Mark), None),
        ),
        (
            "minecraft:bamboo_chest_raft".to_owned(),
            RegisteredEntityRenderer::new(Arc::new(Mark), None),
        ),
    ]);
    let (table, unknown) = EntityRendererTable::resolve(
        &registered,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| {
            [
                "minecraft:oak_boat",
                "minecraft:oak_chest_boat",
                "minecraft:bamboo_raft",
                "minecraft:bamboo_chest_raft",
                "minecraft:painting",
            ]
            .contains(&id)
        },
    );
    assert!(table.boat("oak", false).is_some());
    assert!(table.boat("oak", true).is_some());
    assert!(table.boat("bamboo", false).is_some());
    assert!(table.boat("bamboo", true).is_some());
    assert!(table.boat("spruce", false).is_none());
    assert!(table.boat("nope", false).is_none());
    assert_eq!(unknown, Vec::<String>::new());
}

/// Runs `check` on a client game with prepared resources and the scene's boat renderer,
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
    if std::env::var_os("SUNRISE_BOAT_RENDERERS_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("game::native_boat_renderers_tests::{test}"),
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_BOAT_RENDERERS_CHILD", "1")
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
            event
                .renderers
                .register("minecraft:oak_boat".into(), Arc::new(Hull(self.0.clone())));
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
                .register("minecraft:oak_boat".into(), self.0.clone());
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
fn a_registered_boat_draws_its_renderer_in_place_of_the_hull() {
    in_scene(
        "a_registered_boat_draws_its_renderer_in_place_of_the_hull",
        |game, lp, heard, _| {
            let drawn = boat_frame(game, lp, 91, "oak", false);
            let raised = drawn
                .iter()
                .filter(|v| (100.0..=101.0).contains(&above(v)))
                .count();
            assert_eq!(raised, 4, "one raised quad: {drawn:?}");
            assert!(
                drawn
                    .iter()
                    .filter(|v| !(100.0..=101.0).contains(&above(v)))
                    .all(|v| above(v) < 2.0),
                "the water patch may draw near the boat: {drawn:?}"
            );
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
            assert_eq!(state.living, None);
            let boat = state.boat.expect("boat state");
            assert_eq!(boat.hurt, 2.5);
            assert_eq!(boat.damage, 1.5);
            assert_eq!(boat.hurt_dir, -1);
            assert_eq!(boat.bubble_angle, 0.0);
            assert_eq!(boat.rowing_time, [0.0, 0.0]);
            assert!(!boat.under_water);
        },
    );
}

/// With no renderer registered, a boat's hull is unchanged: there is no independent baseline
/// because the hull model is data, so the check is two frames byte-identical and all near the
/// entity.
#[test]
#[ignore = "daily"]
fn an_unregistered_boat_is_byte_identical_to_the_vanilla_route() {
    if std::env::var_os("SUNRISE_BOAT_RENDERERS_PLAIN").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "game::native_boat_renderers_tests::an_unregistered_boat_is_byte_identical_to_the_vanilla_route",
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_BOAT_RENDERERS_PLAIN", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    super::native_entity_refs::tests::with_client_game(|game| {
        game.with_here(|game, lp| {
            game.resolve_entity_renderers(lp);
            let first = boat_frame(game, lp, 92, "oak", false);
            assert!(!first.is_empty(), "its vanilla hull");
            assert!(
                first.iter().all(|v| above(v) < 2.0),
                "near the entity: {first:?}"
            );
            let second = boat_frame(game, lp, 92, "oak", false);
            assert_eq!(
                verts(&first),
                verts(&second),
                "two frames of the same boat match byte for byte"
            );
        })
    });
}

/// A renderer returning `Err` falls back to the hull for that frame only and stays active for
/// later frames and after a resource reload.
#[test]
#[ignore = "daily"]
fn a_failed_boat_renderer_falls_back_to_the_hull_for_that_frame_only() {
    in_scene(
        "a_failed_boat_renderer_falls_back_to_the_hull_for_that_frame_only",
        |game, lp, _, flaky| {
            let drawn = boat_frame(game, lp, 93, "oak", false);
            assert!(!drawn.is_empty(), "the failing frame: its own hull");
            assert!(
                drawn.iter().all(|v| above(v) < 2.0),
                "the failing frame: no raised quad kept: {drawn:?}"
            );
            assert_eq!(flaky.calls(), 1);

            let drawn = boat_frame(game, lp, 93, "oak", false);
            assert_eq!(flaky.calls(), 2, "asked again on the next frame");
            let raised = drawn
                .iter()
                .filter(|v| (400.0..=401.0).contains(&above(v)))
                .count();
            assert_eq!(raised, 4, "one raised quad and no hull: {drawn:?}");
            assert!(
                drawn
                    .iter()
                    .filter(|v| !(400.0..=401.0).contains(&above(v)))
                    .all(|v| above(v) < 2.0),
                "the water patch may draw near the boat: {drawn:?}"
            );

            crate::game::client_side::model_baking_completed_tests::reload(game, lp);
            let drawn = boat_frame(game, lp, 93, "oak", false);
            assert_eq!(flaky.calls(), 3, "the reload resolved it again");
            let raised = drawn
                .iter()
                .filter(|v| (400.0..=401.0).contains(&above(v)))
                .count();
            assert_eq!(raised, 4, "one raised quad and no hull: {drawn:?}");
            assert!(
                drawn
                    .iter()
                    .filter(|v| !(400.0..=401.0).contains(&above(v)))
                    .all(|v| above(v) < 2.0),
                "the water patch may draw near the boat: {drawn:?}"
            );
        },
    );
}
