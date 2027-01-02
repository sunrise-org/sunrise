//! `register_entity_renderers` for dropped items (#1296): a renderer registered for
//! `minecraft:item` draws in place of the vanilla dropped item draw, reading the carried stack
//! and bob offset; with no renderer the family's own draw is unchanged; an `Err` leaves that draw
//! for just that frame; pickups consult the renderer with the state captured at pick-up.
use super::native_entity_renderers::{EntityRendererTable, RegisteredEntityRenderer};
use crate::game::client_side::pickups::{Collector, Taken};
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
use sunrise_items::items::ItemStack;
use sunrise_sim::entities::ItemEntity;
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

/// What the dropped item renderer last read.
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

/// The camera, north of the entity and looking at it.
const CAMERA: glam::DVec3 = glam::DVec3::new(0.5, 64.0, -4.5);
/// The dropped entity's feet.
const FEET: [f64; 3] = [0.5, 64.0, 0.5];
/// The frame's partial tick.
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

fn dropped_item(item: &str, count: u32, age: i32, bob_offset: f32) -> ItemEntity {
    let at = Vec3::new(FEET[0], FEET[1], FEET[2]);
    ItemEntity {
        attachment_lifetime: Default::default(),
        health: 5,
        synced_fire: false,
        stack: ItemStack::new(item, count),
        thrower: None,
        target: None,
        previous: at,
        last_move: None,
        ground: Default::default(),
        age,
        lifespan: 6000,
        pickup_delay: 0,
        bob_offset,
        stack_revision: 0,
        sync_delta: Default::default(),
        stuck: Vec3::ZERO,
        was_touching_water: false,
        no_gravity: false,
        vertical_collision: false,
        size_answer: None,
    }
}

/// Admits the replica under wire `id` with `item` as its body, as the packet path does.
fn admit_item(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    item: ItemEntity,
) -> EntityKey {
    let at = Vec3::new(FEET[0], FEET[1], FEET[2]);
    let [width, height, _] = ItemEntity::DIMENSIONS;
    let half = f64::from(width) / 2.0;
    let bounds = Aabb::new(
        Vec3::new(at.x - half, at.y, at.z - half),
        Vec3::new(at.x + half, at.y + f64::from(height), at.z + half),
    );
    let key = game.admit_object_replica(lp, id, vt::ITEM, at, [0.0, 0.0], bounds);
    lp.common.lv.bodies.items.insert(key, item);
    key
}

/// The vertices one frame of dropped items draws for a single entity.
fn dropped_frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    item: ItemEntity,
) -> Vec<Vertex> {
    lp.common.lv.bodies.clear();
    let key = admit_item(game, lp, id, item);
    let mut out = Vec::new();
    game.dropped_item_geometry(lp, CAMERA, ALPHA, &mut out, &[key]);
    out
}

#[test]
fn a_registered_dropped_item_resolves_to_its_slot() {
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
        "minecraft:item".to_owned(),
        RegisteredEntityRenderer::new(Arc::new(Mark), None),
    )]);
    let catalog = sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap();
    let (table, unknown) =
        EntityRendererTable::resolve(&registered, &[], &Default::default(), &catalog, |id| {
            ["minecraft:item", "minecraft:oak_boat"].contains(&id)
        });
    assert!(table.item().is_some());
    assert_eq!(unknown, Vec::<String>::new());
    let (table, _) = EntityRendererTable::resolve(
        &Default::default(),
        &[],
        &Default::default(),
        &catalog,
        |_| true,
    );
    assert!(table.item().is_none());
}

/// Runs `check` on a client game with prepared resources and the scene's item renderer, resolved
/// as the first load does. In a child process running only `test`: the registrations are kept
/// once per process.
fn in_scene(
    test: &str,
    check: impl FnOnce(
        &mut crate::game::ClientGame<'_>,
        &mut crate::game::ClientTurn,
        &Arc<Mutex<Heard>>,
        &Flaky,
    ),
) {
    if std::env::var_os("SUNRISE_DROPPED_ITEM_RENDERERS_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("game::client_side::native_dropped_item_renderers_tests::{test}"),
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_DROPPED_ITEM_RENDERERS_CHILD", "1")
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
                .register("minecraft:item".into(), Arc::new(Paint(self.0.clone())));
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
                .register("minecraft:item".into(), self.0.clone());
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
            super::execution_role::ExecutionRole::Client,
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
fn a_registered_dropped_item_draws_its_renderer_and_reads_the_payload() {
    in_scene(
        "a_registered_dropped_item_draws_its_renderer_and_reads_the_payload",
        |game, lp, heard, _| {
            let item = dropped_item("minecraft:stick", 40, 6, 0.25);
            let drawn = dropped_frame(game, lp, 91, item.clone());
            assert_eq!(drawn.len(), 4, "one quad and no item model: {drawn:?}");
            assert!(drawn.iter().all(|v| (100.0..=101.0).contains(&above(v))));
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
            assert_eq!(state.size, [0.25, 0.25]);
            assert!((state.eye_height - 0.2125).abs() < 1e-6);
            assert!(state.living().is_none());
            let payload = state.item().expect("dropped item state");
            assert!(payload.stack.is_some());
            assert_eq!(payload.bob_offset, 0.25);
            assert_eq!(payload.count, 4);
            assert_eq!(
                payload.seed,
                i64::from(game.common.item_number("minecraft:stick").unwrap_or(0))
            );
            let resolved = game.resolve_item(
                lp,
                &item.stack,
                sunrise_assets::item_model::DisplayContext::Ground,
                None,
                91,
            );
            let (lo, hi) = resolved.bounding_box();
            assert_eq!(payload.model_bounding_box, [lo.to_array(), hi.to_array()]);
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_failed_dropped_item_renderer_falls_back_to_the_stock_draw_for_that_frame_only() {
    in_scene(
        "a_failed_dropped_item_renderer_falls_back_to_the_stock_draw_for_that_frame_only",
        |game, lp, _, flaky| {
            let drawn = dropped_frame(game, lp, 93, dropped_item("minecraft:stick", 1, 6, 0.25));
            assert!(
                !drawn.is_empty(),
                "the failing frame falls back to the item model"
            );
            assert!(
                drawn.iter().all(|v| above(v) < 2.0),
                "the failing frame keeps no raised renderer quad: {drawn:?}"
            );
            assert_eq!(flaky.calls(), 1);

            let drawn = dropped_frame(game, lp, 93, dropped_item("minecraft:stick", 1, 6, 0.25));
            assert_eq!(flaky.calls(), 2, "asked again on the next frame");
            assert_eq!(drawn.len(), 4, "one quad and no item model: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_glowing_dropped_item_keeps_the_rendered_outline() {
    in_scene(
        "a_glowing_dropped_item_keeps_the_rendered_outline",
        |game, lp, _, _| {
            game.init_remote_for_replay(lp).unwrap();
            game.client.remote.as_mut().unwrap().glowing.insert(96);
            game.client.glowing_vertices.borrow_mut().clear();
            let drawn = dropped_frame(game, lp, 96, dropped_item("minecraft:stick", 1, 6, 0.25));
            assert_eq!(drawn.len(), 4, "one quad and no item model: {drawn:?}");
            let outline = game.client.glowing_vertices.borrow();
            assert_eq!(
                outline.len(),
                4,
                "the renderer geometry carries the outline"
            );
            let expected = sunrise_client::mobs::render::abgr(0xFF_FFFF);
            assert!(outline.iter().all(|v| v.color == expected));
        },
    );
}

#[test]
#[ignore = "daily"]
fn pickup_particle_consults_the_dropped_item_renderer_with_captured_state() {
    in_scene(
        "pickup_particle_consults_the_dropped_item_renderer_with_captured_state",
        |game, lp, heard, _| {
            lp.common
                .pl
                .player
                .set_live(sunrise_sim::motion::PlayerMotion::new(
                    game.common.motion,
                    Vec3::new(FEET[0] + 3.0, FEET[1], FEET[2]),
                ));
            let item = dropped_item("minecraft:stick", 1, 6, 0.25);
            lp.common.lv.bodies.clear();
            let key = admit_item(game, lp, 95, item.clone());
            let mut live = Vec::new();
            game.dropped_item_geometry(lp, CAMERA, ALPHA, &mut live, &[key]);
            assert!(
                heard.lock().unwrap().state.take().is_some(),
                "the live frame asks the renderer"
            );
            assert!(!live.is_empty());
            let pose = game.replica_snapshot_pose(lp, key).unwrap();
            game.add_pickup(lp, Taken::Item(Box::new(item)), Collector::Player, 95, pose);
            game.tick_pickups(lp);
            lp.common.lv.bodies.clear();
            let mut pickup = Vec::new();
            game.pickup_item_geometry(lp, CAMERA, ALPHA, &mut pickup);
            let state = heard
                .lock()
                .unwrap()
                .state
                .take()
                .expect("a pickup particle consults the renderer");
            assert_eq!(state.id, 95);
            assert_eq!(state.partial, 1.0);
            assert_eq!(state.age, 7.0);
            assert!(state.position[0] > FEET[0]);
            assert!(state.position[0] < FEET[0] + 0.2);
            let payload = state.item().expect("dropped item state");
            assert!(payload.stack.is_some());
            assert_eq!(payload.count, 1);
            assert_eq!(
                payload.seed,
                i64::from(game.common.item_number("minecraft:stick").unwrap_or(0))
            );
            assert!(payload.model_bounding_box[0][1] < payload.model_bounding_box[1][1]);
            assert_eq!(pickup.len(), 4, "the renderer's quad only: {pickup:?}");
            assert!(pickup.iter().all(|v| above(v) > 99.0));
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_failed_dropped_item_renderer_keeps_a_posed_cluster_straddling_an_occluder() {
    in_scene(
        "a_failed_dropped_item_renderer_keeps_a_posed_cluster_straddling_an_occluder",
        |game, lp, _, flaky| {
            let item = dropped_item("minecraft:stone", 40, 6, 0.25);
            let drawn = dropped_frame(game, lp, 97, item.clone());
            assert!(
                !drawn.is_empty(),
                "the failing renderer falls back to the clustered model"
            );
            assert!(drawn.iter().all(|v| above(v) < 2.0));
            assert_eq!(flaky.calls(), 1);

            let state = game.resolve_item(
                lp,
                &item.stack,
                sunrise_assets::item_model::DisplayContext::Ground,
                None,
                97,
            );
            let age = item.age as f32 + ALPHA as f32;
            let (lo, hi) = state.bounding_box();
            let min_offset_y = -lo.y + 0.0625;
            let bob = sunrise_client::item_render::item_bob(age, item.bob_offset, true);
            let spin = sunrise_client::item_render::item_spin(age, item.bob_offset);
            let pose = glam::Mat4::from_translation(glam::Vec3::new(0.0, bob + min_offset_y, 0.0))
                * glam::Mat4::from_rotation_y(spin);
            let copies = sunrise_client::item_render::dropped_copy_poses(
                pose,
                sunrise_client::item_render::rendered_amount(item.stack.count),
                97,
                hi.z - lo.z,
                true,
            );
            let (lo, hi) = state.posed_bounds(copies.as_slice()).unwrap();
            assert!(
                lo.x < -0.14,
                "the posed cluster extends past the 0.25 collision box: {lo:?}"
            );
            const SHIFT: f64 = 4.14;
            const WALL: i32 = 4;
            let box_bounds = Aabb::new(
                Vec3::new(SHIFT - 0.125, 0.0, 0.0),
                Vec3::new(SHIFT + 0.125, 0.25, 0.25),
            );
            let cluster_bounds = Aabb::new(
                Vec3::new(SHIFT + f64::from(lo.x), f64::from(lo.y), f64::from(lo.z)),
                Vec3::new(SHIFT + f64::from(hi.x), f64::from(hi.y), f64::from(hi.z)),
            );
            let wall = |pos: [i32; 3]| pos[0] == WALL;
            assert!(
                sunrise_client::voxel_occlusion::Culler::new([0.0; 3], 1_000)
                    .hidden_bounds(box_bounds, wall),
                "the 0.25 box is hidden behind the wall"
            );
            assert!(
                !sunrise_client::voxel_occlusion::Culler::new([0.0; 3], 1_000)
                    .hidden_bounds(cluster_bounds, wall),
                "the posed cluster straddles the wall and stays visible"
            );
        },
    );
}

#[test]
#[ignore = "daily"]
fn an_unregistered_dropped_item_is_byte_identical_to_the_stock_draw() {
    if std::env::var_os("SUNRISE_DROPPED_ITEM_RENDERERS_PLAIN").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "game::client_side::native_dropped_item_renderers_tests::an_unregistered_dropped_item_is_byte_identical_to_the_stock_draw",
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_DROPPED_ITEM_RENDERERS_PLAIN", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    super::native_entity_refs::tests::with_client_game(|game| {
        game.with_here(|game, lp| {
            game.resolve_entity_renderers(lp);
            let first = dropped_frame(game, lp, 98, dropped_item("minecraft:stick", 1, 6, 0.25));
            assert!(!first.is_empty(), "its vanilla item model");
            assert!(
                first.iter().all(|v| above(v) < 2.0),
                "near the entity: {first:?}"
            );
            let second = dropped_frame(game, lp, 98, dropped_item("minecraft:stick", 1, 6, 0.25));
            assert_eq!(
                verts(&first),
                verts(&second),
                "two frames of the same dropped item match byte for byte"
            );
        })
    });
}
