//! `register_entity_renderers` for boats, chest boats and rafts (#1296).
//! A replacement renderer owns the water patch and requests it with `draw.boat_water_patch()`,
//! rolled back on `Err`; age is the client tick count plus partial and light is read at the eye
//! position (block light 15 while burning). Replacements still run without vanilla boat assets,
//! while render-state modifiers do not.
use super::native_entity_renderers::{EntityRendererTable, RegisteredEntityRenderer};
use mod_api::{
    BlockEntityDrawContext, EntityRenderState, EntityRenderer, Hooks, RegisterEntityRenderersEvent,
    RegisterRenderStateModifiersEvent, RegistrationContext,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};
use sunrise_client::mesher::Vertex;
use sunrise_core::geometry::{Aabb, Vec3};
use sunrise_gameplay_common::game::boats_common::{Boat, HEIGHT, Status, WIDTH, boat_keys};
use sunrise_sim::mobs::anim::Poses;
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

/// What the boat renderer last read, and what its `boat_water_patch` calls returned.
#[derive(Default)]
struct Heard {
    state: Option<EntityRenderState>,
    patch_returns: Vec<bool>,
}

/// Draws a quad 100 blocks up and records the frame it read.
struct Hull(Arc<Mutex<Heard>>, Arc<AtomicU32>);
impl EntityRenderer for Hull {
    fn submit(
        &self,
        entity: &EntityRenderState,
        draw: &mut dyn BlockEntityDrawContext,
    ) -> Result<(), String> {
        let mode = self.1.load(Ordering::Relaxed);
        let mut heard = self.0.lock().unwrap();
        heard.state = Some(entity.clone());
        if mode >= 1 {
            heard.patch_returns.push(draw.boat_water_patch());
        }
        if mode == 1 {
            heard.patch_returns.push(draw.boat_water_patch());
        }
        drop(heard);
        raised_quad(draw, 100.0);
        Ok(())
    }
}

/// Refuses its first call with an `Err`, then draws a quad 400 blocks up; `calls` counts calls.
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
        let _patch = draw.boat_water_patch();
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
/// Half the boat's width, as `AbstractBoat`'s bounding box.
const HALF: f32 = 0.6875;
/// The frame's partial tick, passed through to `EntityRenderState`.
const ALPHA: f64 = 0.5;

type VertexFields = ([f32; 3], [f32; 2], u32, u32, u32, [i8; 4], [f32; 2]);

/// How high above the entity a vertex position is, in blocks.
fn above_pos(pos: [f32; 3]) -> f32 {
    pos[1] - (FEET[1] - CAMERA.y) as f32
}

/// How high above the entity a vertex is, in blocks.
fn above(v: &Vertex) -> f32 {
    above_pos(v.pos)
}

/// How high above the entity a split vertex is, in blocks.
fn above_fields(v: &VertexFields) -> f32 {
    above_pos(v.0)
}

fn fields(v: &Vertex) -> VertexFields {
    (v.pos, v.uv, v.layer, v.color, v.light, v.normal, v.glint_uv)
}

/// The vertex's fields, for a byte-for-byte comparison (`Vertex` is not `PartialEq`).
fn verts(out: &[Vertex]) -> Vec<VertexFields> {
    out.iter().map(fields).collect()
}

/// The stock hull and renderer vertices, with the water mask separated by its layer.
fn hull_verts(out: &[Vertex]) -> Vec<VertexFields> {
    out.iter()
        .filter(|v| v.layer != sunrise_client::gfx::WATER_MASK_OVERLAY)
        .map(fields)
        .collect()
}

/// The water mask vertices, selected only by `WATER_MASK_OVERLAY`.
fn mask_verts(out: &[Vertex]) -> Vec<VertexFields> {
    out.iter()
        .filter(|v| v.layer == sunrise_client::gfx::WATER_MASK_OVERLAY)
        .map(fields)
        .collect()
}

/// Admits the boat replica under wire `wire` with a `Boat` body, as the packet path does.
fn admit_boat(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    wire: u32,
    wood: &str,
    chest: bool,
    configure: impl FnOnce(&mut Boat),
) -> EntityKey {
    let bounds = Aabb::new(
        Vec3::new(
            FEET[0] - f64::from(HALF),
            FEET[1],
            FEET[2] - f64::from(HALF),
        ),
        Vec3::new(
            FEET[0] + f64::from(HALF),
            FEET[1] + HEIGHT,
            FEET[2] + f64::from(HALF),
        ),
    );
    let kind = boat_keys(wood).expect("canonical boat wood")[usize::from(chest)];
    let at = Vec3::new(FEET[0], FEET[1], FEET[2]);
    let key = game.admit_object_replica(lp, wire, kind, at, [0.0, 0.0], bounds);
    let mut boat = Boat::new(wood.into(), at, 0.0);
    boat.chest = chest;
    configure(&mut boat);
    lp.common.lv.bodies.boats.insert(key, boat);
    key
}

/// Sets a replica boat's base tick count and fire ticks through the replica store.
fn set_replica(
    game: &mut crate::game::ClientGame<'_>,
    key: EntityKey,
    tick_count: u32,
    fire_ticks: i32,
) {
    let mut edit = game.client.replica_store.edit();
    if let Some((mut live, _)) = edit.turn_view(key) {
        *live.tick_count_mut() = tick_count;
        live.set_fire_ticks(fire_ticks);
    }
    edit.commit();
}

/// The vertices one frame of boats draws for a single configured entity with replica base fields.
fn boat_frame_full(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    wood: &str,
    chest: bool,
    tick_count: u32,
    fire_ticks: i32,
    configure: impl FnOnce(&mut Boat),
) -> Vec<Vertex> {
    lp.common.lv.bodies.clear();
    let key = admit_boat(game, lp, id, wood, chest, configure);
    set_replica(game, key, tick_count, fire_ticks);
    let mut out = Vec::new();
    game.boat_geometry(lp, CAMERA, ALPHA, &mut out, &[key]);
    out
}

/// The vertices one frame of boats draws for a single configured entity.
fn boat_frame_with(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    wood: &str,
    chest: bool,
    configure: impl FnOnce(&mut Boat),
) -> Vec<Vertex> {
    boat_frame_full(game, lp, id, wood, chest, 0, 0, configure)
}

/// The vertices one frame of boats draws for a single default-state entity.
fn boat_frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    wood: &str,
    chest: bool,
) -> Vec<Vertex> {
    boat_frame_with(game, lp, id, wood, chest, |_| {})
}

/// An independent baseline of the stock hull at the default fixture pose, not through `boat_geometry`.
fn expected_stock_hull(
    game: &crate::game::ClientGame<'_>,
    lp: &crate::game::ClientTurn,
    camera: glam::DVec3,
    wood: &str,
    chest: bool,
) -> Vec<Vertex> {
    let models = if chest {
        &game.client.boat_models.chest_models
    } else {
        &game.client.boat_models.models
    };
    let model = models.get(wood).expect("stock boat model");
    let folder = if chest { "chest_boat" } else { "boat" };
    let uv = game
        .client
        .gui
        .atlas
        .sprites
        .get(&format!("entity/{folder}/{wood}"))
        .map(|r| [r.u0, r.v0, r.u1, r.v1])
        .expect("stock boat sprite");
    let at = Vec3::new(FEET[0], FEET[1], FEET[2]);
    let p = glam::DVec3::from_array(FEET) - camera;
    let light = lp.common.lv.world.light(
        at.x.floor() as i32,
        (at.y + 0.3).floor() as i32,
        at.z.floor() as i32,
    );
    let packed = (u32::from(light >> 4) * 16) | ((u32::from(light & 15) * 16) << 8);
    let base = glam::Mat4::from_translation(p.as_vec3() + glam::Vec3::new(0.0, 0.375, 0.0))
        * glam::Mat4::from_rotation_y(180.0 * sunrise_core::geometry::trig::DEG_TO_RAD)
        * glam::Mat4::from_scale(glam::Vec3::new(-1.0, -1.0, 1.0))
        * glam::Mat4::from_rotation_y(90.0 * sunrise_core::geometry::trig::DEG_TO_RAD);
    let mut out = Vec::new();
    sunrise_client::mobs::render::draw(
        model,
        base,
        &Poses::new(model),
        uv,
        0xFFFF_FFFF,
        packed,
        0,
        &mut out,
    );
    out
}

fn assert_stock_hull(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    wood: &str,
    chest: bool,
    drawn: &[Vertex],
) {
    assert!(
        !drawn.is_empty(),
        "the default fixture draws its stock hull: {drawn:?}"
    );
    assert_eq!(
        hull_verts(drawn),
        verts(&expected_stock_hull(game, lp, CAMERA, wood, chest)),
        "the non-mask vertices match the independent stock hull baseline"
    );
    assert!(
        hull_verts(drawn).iter().all(|v| v.2 == 0),
        "hull vertices use layer 0, not the mask layer: {drawn:?}"
    );
    assert!(
        !mask_verts(drawn).is_empty(),
        "the stock water patch still draws for a boat above water: {drawn:?}"
    );
    assert!(
        drawn.iter().all(|v| above(v) < 2.0),
        "the hull and patch stay near the entity: {drawn:?}"
    );
}

#[test]
fn boat_registrations_resolve_to_their_canonical_slots() {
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
            "minecraft:spruce_boat".to_owned(),
            RegisteredEntityRenderer::new(Arc::new(Mark), None),
        ),
        (
            "minecraft:spruce_chest_boat".to_owned(),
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
        (
            "minecraft:dark_oak_chest_boat".to_owned(),
            RegisteredEntityRenderer::new(Arc::new(Mark), None),
        ),
        (
            "minecraft:poplar_boat".to_owned(),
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
                "minecraft:spruce_boat",
                "minecraft:spruce_chest_boat",
                "minecraft:bamboo_raft",
                "minecraft:bamboo_chest_raft",
                "minecraft:dark_oak_chest_boat",
                "minecraft:poplar_boat",
                "minecraft:acacia_boat",
                "minecraft:painting",
            ]
            .contains(&id)
        },
    );
    assert!(table.boat("oak", false).is_some());
    assert!(table.boat("oak", true).is_some());
    assert!(table.boat("spruce", false).is_some());
    assert!(table.boat("spruce", true).is_some());
    assert!(table.boat("bamboo", false).is_some());
    assert!(table.boat("bamboo", true).is_some());
    assert!(table.boat("dark_oak", true).is_some());
    assert!(table.boat("dark_oak", false).is_none());
    assert!(table.boat("poplar", false).is_some());
    assert!(table.boat("poplar", true).is_none());
    assert!(table.boat("acacia", false).is_none());
    assert!(table.boat("nope", false).is_none());
    assert_eq!(unknown, Vec::<String>::new());
}

/// Runs `check` on a client game with prepared resources and the scene's boat renderer.
fn in_scene(
    test: &str,
    check: impl FnOnce(
        &mut crate::game::ClientGame<'_>,
        &mut crate::game::ClientTurn,
        &Arc<Mutex<Heard>>,
        &Flaky,
        &Arc<AtomicU32>,
        &Arc<AtomicU32>,
    ),
) {
    if super::native_entity_refs::tests::run_fresh_cases(
        &format!("game::native_boat_renderers_tests::{test}"),
        "SUNRISE_BOAT_RENDERERS_CHILD",
        &["scene"],
    ) {
        return;
    }
    let heard = Arc::new(Mutex::new(Heard::default()));
    let flaky = Arc::new(Flaky::default());
    let patch_mode = Arc::new(AtomicU32::new(0));
    let modifier_calls = Arc::new(AtomicU32::new(0));
    struct CountingModifier(Arc<AtomicU32>);
    impl mod_api::EntityRenderStateModifier for CountingModifier {
        fn modify(
            &self,
            _: &dyn mod_api::ClientHost,
            _: Option<mod_api::EntityRef>,
            _: &mut EntityRenderState,
        ) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
    struct CallScene(Arc<Mutex<Heard>>, Arc<AtomicU32>, Arc<AtomicU32>);
    #[mod_api::__subscriptions]
    impl Hooks for CallScene {
        fn register_entity_renderers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterEntityRenderersEvent<'_>,
        ) {
            event.renderers.register(
                "minecraft:oak_boat".into(),
                Arc::new(Hull(self.0.clone(), self.1.clone())),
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
                    mod_api::LayerTarget::Entity("minecraft:oak_boat".into()),
                    Arc::new(CountingModifier(self.2.clone())),
                )
                .unwrap();
        }
    }
    struct RefuseScene(Arc<Flaky>, Arc<AtomicU32>);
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
        fn register_render_state_modifiers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterRenderStateModifiersEvent<'_>,
        ) {
            event
                .modifiers
                .register(
                    mod_api::LayerTarget::Entity("minecraft:oak_boat".into()),
                    Arc::new(CountingModifier(self.1.clone())),
                )
                .unwrap();
        }
    }
    let mods = if test.starts_with("a_failed") {
        vec![mod_api::ModEntry::new(
            "scene",
            Box::new(RefuseScene(flaky.clone(), modifier_calls.clone())),
        )]
        .into()
    } else {
        vec![mod_api::ModEntry::new(
            "scene",
            Box::new(CallScene(
                heard.clone(),
                patch_mode.clone(),
                modifier_calls.clone(),
            )),
        )]
        .into()
    };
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
                check(game, lp, &heard, &flaky, &patch_mode, &modifier_calls);
            })
        });
    });
}

fn assert_raised_quad(drawn: &[Vertex], height: f32) {
    let hull = hull_verts(drawn);
    assert_eq!(
        hull.len(),
        4,
        "one renderer quad and no stock hull: {drawn:?}"
    );
    assert!(
        hull.iter()
            .all(|v| (height..=height + 1.0).contains(&above_fields(v))),
        "the renderer quad is {height} blocks above the boat: {drawn:?}"
    );
}

#[test]
#[ignore = "daily"]
fn a_registered_boat_draws_its_renderer_in_place_of_the_hull() {
    in_scene(
        "a_registered_boat_draws_its_renderer_in_place_of_the_hull",
        |game, lp, heard, _, patch_mode, modifier_calls| {
            let drawn = boat_frame_full(game, lp, 91, "oak", false, 6, 0, |boat| {
                boat.age = 99;
                boat.hurt_time = 3;
                boat.damage = 2.0;
                boat.hurt_dir = -1;
                boat.bubble_angle_old = 2.0;
                boat.bubble_angle = 6.0;
                boat.paddling = [true, false];
                boat.paddle_controller = true;
                boat.paddles = [std::f32::consts::PI / 4.0, 0.0];
            });
            assert_raised_quad(&drawn, 100.0);
            assert!(
                mask_verts(&drawn).is_empty(),
                "the replacement owns and hides the water patch: {drawn:?}"
            );
            assert_eq!(
                modifier_calls.load(Ordering::Relaxed),
                1,
                "the oak boat render-state modifier runs once"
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
            assert_eq!(state.size, [WIDTH as f32, HEIGHT as f32]);
            assert_eq!(state.eye_height, 0.5625);
            assert!(state.living().is_none());
            let boat = state.boat().expect("boat state");
            assert_eq!(boat.hurt, 2.5);
            assert_eq!(boat.damage, 1.5);
            assert_eq!(boat.hurt_dir, -1);
            assert_eq!(boat.bubble_angle, 4.0);
            assert!(
                (boat.rowing_time[0] - 3.0 * std::f32::consts::PI / 16.0).abs() < 1.0e-5,
                "left paddle phase: {:?}",
                boat.rowing_time
            );
            assert_eq!(boat.rowing_time[1], 0.0);
            assert!(!boat.under_water);

            patch_mode.store(1, Ordering::Relaxed);
            let with_patch = boat_frame_with(game, lp, 95, "oak", false, |boat| {
                boat.age = 99;
            });
            assert_raised_quad(&with_patch, 100.0);
            assert_eq!(
                heard.lock().unwrap().patch_returns,
                vec![true, true],
                "both patch requests succeed"
            );
            assert_eq!(modifier_calls.load(Ordering::Relaxed), 2);
            let mask = mask_verts(&with_patch);
            assert!(
                !mask.is_empty(),
                "the requested water patch draws: {with_patch:?}"
            );
            assert!(
                mask.iter().all(|v| above_fields(v) < 2.0),
                "the water patch still draws near the boat: {with_patch:?}"
            );
            heard.lock().unwrap().state = None;

            // Another boat type with no renderer stays on the stock route and never asks it.
            let spruce = boat_frame(game, lp, 92, "spruce", false);
            assert_stock_hull(game, lp, "spruce", false, &spruce);
            assert_eq!(
                mask.len(),
                mask_verts(&spruce).len(),
                "the replacement draws exactly one water patch"
            );
            assert_eq!(
                modifier_calls.load(Ordering::Relaxed),
                2,
                "the unregistered spruce boat does not bump the oak modifier counter"
            );
            assert!(
                heard.lock().unwrap().state.is_none(),
                "an unregistered variant does not dispatch to the oak renderer"
            );
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_submerged_boat_reads_its_state_and_skips_the_water_patch() {
    in_scene(
        "a_submerged_boat_reads_its_state_and_skips_the_water_patch",
        |game, lp, heard, _, patch_mode, _| {
            patch_mode.store(2, Ordering::Relaxed);
            let drawn = boat_frame_with(game, lp, 94, "oak", false, |boat| {
                boat.status = Status::UnderWater;
                boat.bubble_angle_old = 1.0;
                boat.bubble_angle = 3.0;
                boat.paddling = [false, true];
                boat.paddle_controller = true;
                boat.paddles = [0.0, std::f32::consts::PI / 4.0];
            });
            assert_raised_quad(&drawn, 100.0);
            assert!(
                mask_verts(&drawn).is_empty(),
                "no water patch under water: {drawn:?}"
            );
            let (state, patch_returns) = {
                let mut heard = heard.lock().unwrap();
                (
                    heard.state.take().expect("the renderer was asked"),
                    heard.patch_returns.clone(),
                )
            };
            assert_eq!(
                patch_returns,
                vec![false],
                "under water the patch is unavailable"
            );
            let boat = state.boat().expect("boat state");
            assert_eq!(boat.bubble_angle, 2.0);
            assert_eq!(boat.rowing_time[0], 0.0);
            assert!(
                (boat.rowing_time[1] - 3.0 * std::f32::consts::PI / 16.0).abs() < 1.0e-5,
                "right paddle phase: {:?}",
                boat.rowing_time
            );
            assert!(boat.under_water);
        },
    );
}

/// With no renderer, the hull matches an independent baseline and the water mask is separate.
#[test]
#[ignore = "daily"]
fn an_unregistered_boat_is_byte_identical_to_the_vanilla_route() {
    if super::native_entity_refs::tests::run_fresh_cases(
        "game::native_boat_renderers_tests::an_unregistered_boat_is_byte_identical_to_the_vanilla_route",
        "SUNRISE_BOAT_RENDERERS_PLAIN",
        &["plain"],
    ) {
        return;
    }
    super::native_entity_refs::tests::with_client_game(|game| {
        game.with_here(|game, lp| {
            game.resolve_entity_renderers(lp);
            let first = boat_frame(game, lp, 92, "oak", false);
            assert_stock_hull(game, lp, "oak", false, &first);
            let second = boat_frame(game, lp, 92, "oak", false);
            assert_eq!(
                verts(&first),
                verts(&second),
                "two frames of the same boat match byte for byte"
            );
        })
    });
}

/// A renderer returning `Err` falls back to the hull for that frame only.
#[test]
#[ignore = "daily"]
fn a_failed_boat_renderer_falls_back_to_the_hull_for_that_frame_only() {
    in_scene(
        "a_failed_boat_renderer_falls_back_to_the_hull_for_that_frame_only",
        |game, lp, _, flaky, _, modifier_calls| {
            let drawn = boat_frame(game, lp, 93, "oak", false);
            assert_stock_hull(game, lp, "oak", false, &drawn);
            assert_eq!(flaky.calls(), 1);
            assert_eq!(modifier_calls.load(Ordering::Relaxed), 1);

            let drawn = boat_frame(game, lp, 93, "oak", false);
            assert_eq!(flaky.calls(), 2, "asked again on the next frame");
            assert_eq!(modifier_calls.load(Ordering::Relaxed), 2);
            assert_raised_quad(&drawn, 400.0);
            assert!(
                !mask_verts(&drawn).is_empty(),
                "the water patch still draws after the replacement hull: {drawn:?}"
            );
            assert!(
                mask_verts(&drawn).iter().all(|v| above_fields(v) < 2.0),
                "the water patch stays near the boat: {drawn:?}"
            );

            crate::game::client_side::model_baking_completed_tests::reload(game, lp);
            let drawn = boat_frame(game, lp, 93, "oak", false);
            assert_eq!(flaky.calls(), 3, "the reload resolved it again");
            assert_eq!(modifier_calls.load(Ordering::Relaxed), 3);
            assert_raised_quad(&drawn, 400.0);
            assert!(
                !mask_verts(&drawn).is_empty(),
                "the water patch still draws after the reload: {drawn:?}"
            );
        },
    );
}

/// A replacement renderer is still asked when the vanilla boat model or water patch is missing.
#[test]
#[ignore = "daily"]
fn a_boat_renderer_is_asked_without_vanilla_assets() {
    in_scene(
        "a_boat_renderer_is_asked_without_vanilla_assets",
        |game, lp, heard, _, patch_mode, modifier_calls| {
            patch_mode.store(2, Ordering::Relaxed);
            game.client.boat_models.models.remove("oak");
            let drawn = boat_frame(game, lp, 96, "oak", false);
            assert_raised_quad(&drawn, 100.0);
            assert_eq!(heard.lock().unwrap().patch_returns, vec![true]);
            assert!(
                !mask_verts(&drawn).is_empty(),
                "the water patch still draws without the oak model: {drawn:?}"
            );
            assert_eq!(
                modifier_calls.load(Ordering::Relaxed),
                0,
                "render-state modifiers do not run without vanilla assets"
            );

            heard.lock().unwrap().patch_returns.clear();
            heard.lock().unwrap().state = None;
            game.client.boat_models.water_patch = None;
            let drawn = boat_frame(game, lp, 97, "oak", false);
            assert_raised_quad(&drawn, 100.0);
            {
                let heard = heard.lock().unwrap();
                assert_eq!(heard.patch_returns, vec![false]);
                assert_eq!(heard.state.as_ref().expect("the renderer was asked").id, 97);
            }
            assert!(
                mask_verts(&drawn).is_empty(),
                "no water patch without the patch model: {drawn:?}"
            );
            assert_eq!(
                modifier_calls.load(Ordering::Relaxed),
                0,
                "render-state modifiers stay off without assets"
            );
        },
    );
}

/// A burning boat reads block light 15 at the eye; an unlit boat reads the eye cell's level light.
#[test]
#[ignore = "daily"]
fn a_burning_boat_is_lit_at_block_light_15() {
    in_scene(
        "a_burning_boat_is_lit_at_block_light_15",
        |game, lp, _, _, patch_mode, _| {
            patch_mode.store(0, Ordering::Relaxed);
            let burning = boat_frame_full(game, lp, 98, "oak", false, 0, 100, |_| {});
            let hull = hull_verts(&burning);
            assert!(!hull.is_empty(), "the renderer drew a hull: {burning:?}");
            assert!(
                hull.iter().all(|v| (v.4 >> 8) & 0xff == 15 * 16),
                "a burning boat uses block light 15: {burning:?}"
            );

            let level = lp.common.lv.world.light(0, 64, 0);
            let expected_block = u32::from(level & 15) * 16;
            let unlit = boat_frame_full(game, lp, 99, "oak", false, 0, 0, |_| {});
            let hull = hull_verts(&unlit);
            assert!(!hull.is_empty(), "the renderer drew a hull: {unlit:?}");
            assert!(
                hull.iter().all(|v| (v.4 >> 8) & 0xff == expected_block),
                "an unlit boat reads block light {expected_block} at the eye: {unlit:?}"
            );
        },
    );
}
