//! `register_entity_renderers` for falling blocks (#1296): a renderer registered for
//! `minecraft:falling_block` draws in place of the baked model and its tint/offset finishing,
//! reading the carried block and start position; with no renderer the route is unchanged; an
//! `Err` leaves the model for just that draw.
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
use sunrise_core::geometry::Vec3;
use sunrise_core::position::BlockPos;
use sunrise_gameplay_common::game::FallingBlock;
use sunrise_level::chunk::{Chunk, Light, index};
use sunrise_world::registry::BlockStateId;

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

/// What the falling block renderer last read, and whether it was asked.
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

/// Draws a quad at the entity using level light and records the frame it read.
struct Flat(Arc<Mutex<Heard>>);
impl EntityRenderer for Flat {
    fn submit(
        &self,
        entity: &EntityRenderState,
        draw: &mut dyn BlockEntityDrawContext,
    ) -> Result<(), String> {
        self.0.lock().unwrap().state = Some(entity.clone());
        draw.level_light();
        draw.translate([0.25, 0.0, 0.0]);
        raised_quad(draw, 0.0);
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
/// The falling entity's feet.
const FEET: [f64; 3] = [0.5, 64.0, 0.5];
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

fn hanging(state: BlockStateId, start_pos: BlockPos, at: Vec3, rotation: [f32; 2]) -> FallingBlock {
    FallingBlock {
        size_answer: None,
        attachment_lifetime: Default::default(),
        rotation,
        state,
        blocks_building: true,
        start_pos,
        previous: at,
        age: 6,
        no_gravity: false,
        portal: Default::default(),
        drop_item: true,
        fall_distance: 0.0,
        ground: Default::default(),
        fire_ticks: 0,
        sync_delta: Default::default(),
        stuck: Vec3::ZERO,
        damage: Default::default(),
        saved: None,
    }
}

/// The vertices one frame of falling blocks draws for a single entity at `at`.
fn falling_frame_at(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    state: BlockStateId,
    start_pos: BlockPos,
    at: Vec3,
    camera: glam::DVec3,
    rotation: [f32; 2],
) -> Vec<Vertex> {
    lp.common.lv.bodies.clear();
    let falling = hanging(state, start_pos, at, rotation);
    let bounds = falling.bounds_at(at);
    let key = game.admit_object_replica(lp, id, vt::FALLING_BLOCK, at, [0.0, 0.0], bounds);
    lp.common.lv.bodies.falling.insert(key, falling);
    let setup = crate::game::FallingSetup {
        view: None,
        forward: glam::Vec3::ZERO,
    };
    let mut out = Vec::new();
    game.falling_geometry(lp, camera, ALPHA, &setup, &[key], &mut out);
    out
}

/// The vertices one frame of falling blocks draws at the standard fixture pose.
fn falling_frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    state: BlockStateId,
    start_pos: BlockPos,
    rotation: [f32; 2],
) -> Vec<Vertex> {
    let at = Vec3::new(FEET[0], FEET[1], FEET[2]);
    falling_frame_at(game, lp, id, state, start_pos, at, CAMERA, rotation)
}

/// An independent stock baseline of the falling model vertices at the standard fixture pose.
fn expected_stock_vertices(
    game: &crate::game::ClientGame<'_>,
    lp: &crate::game::ClientTurn,
    state: BlockStateId,
    start_pos: BlockPos,
) -> Vec<Vertex> {
    let p = glam::DVec3::new(FEET[0] - 0.5, FEET[1], FEET[2] - 0.5) - CAMERA;
    let light = lp.common.lv.world.light(0, 65, 0);
    let packed = (u32::from(light >> 4) * 16) | ((u32::from(light & 15) * 16) << 8);
    let mut out = Vec::new();
    game.falling_model_vertices(state, start_pos, p.as_vec3(), packed, &mut out);
    let tint = sunrise_client::mobs::render::abgr(0xFFFFFF);
    for vertex in &mut out {
        vertex.color = sunrise_client::hud_layout::multiply(vertex.color, tint);
    }
    out
}

#[test]
fn a_falling_block_registration_resolves_to_the_falling_block_slot() {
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
        "minecraft:falling_block".to_owned(),
        RegisteredEntityRenderer::new(Arc::new(Mark), None),
    )]);
    let (table, unknown) = EntityRendererTable::resolve(
        &registered,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| ["minecraft:falling_block", "minecraft:oak_boat"].contains(&id),
    );
    assert!(table.falling_block().is_some());
    assert_eq!(unknown, Vec::<String>::new());
}

/// Runs `check` on a client game with prepared resources and the scene's falling block renderer,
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
    if std::env::var_os("SUNRISE_FALLING_BLOCK_RENDERERS_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("game::native_falling_block_renderers_tests::{test}"),
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_FALLING_BLOCK_RENDERERS_CHILD", "1")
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
            event.renderers.register(
                "minecraft:falling_block".into(),
                Arc::new(Paint(self.0.clone())),
            );
        }
    }
    struct FlatScene(Arc<Mutex<Heard>>);
    #[mod_api::__subscriptions]
    impl Hooks for FlatScene {
        fn register_entity_renderers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterEntityRenderersEvent<'_>,
        ) {
            event.renderers.register(
                "minecraft:falling_block".into(),
                Arc::new(Flat(self.0.clone())),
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
                .register("minecraft:falling_block".into(), self.0.clone());
        }
    }
    let mods = if test.starts_with("a_failed") {
        vec![mod_api::ModEntry::new(
            "scene",
            Box::new(RefuseScene(flaky.clone())),
        )]
    } else if test.starts_with("a_lit") {
        vec![mod_api::ModEntry::new(
            "scene",
            Box::new(FlatScene(heard.clone())),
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

/// A registered falling block renderer draws in place of the baked model, reads the carried block
/// and start position, and keeps its own color and pose instead of vanilla tint and model offset.
#[test]
#[ignore = "daily"]
fn a_registered_falling_block_draws_its_renderer_and_reads_the_payload() {
    in_scene(
        "a_registered_falling_block_draws_its_renderer_and_reads_the_payload",
        |game, lp, heard, _| {
            let leaves = game
                .block_state_id("minecraft:oak_leaves")
                .expect("oak leaves state");
            let (_, face_tint) = game
                .falling_block_face_sprite(leaves)
                .expect("leaves face sprite");
            assert_ne!(face_tint, 0xFFFFFF, "the fixture is tinted");
            let drawn = falling_frame(game, lp, 91, leaves, BlockPos::new(3, 70, -2), [10.0, 20.0]);
            assert_eq!(drawn.len(), 4, "one quad and no model: {drawn:?}");
            for v in &drawn {
                assert!(
                    (0.0..=1.0).contains(&v.pos[0]),
                    "quad at the entity origin, not the centred model origin: {v:?}"
                );
                assert!(
                    (100.0..=101.0).contains(&above(v)),
                    "quad 100 blocks above the entity pose: {v:?}"
                );
                assert!(
                    (v.pos[2] - 5.0).abs() < 1e-5,
                    "quad at the entity pose without the model offset: {v:?}"
                );
                assert_eq!(
                    v.color, 0xFFFF_FFFF,
                    "renderer quad keeps its own color, not the vanilla face tint"
                );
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
            assert_eq!(state.yaw, 10.0);
            assert_eq!(state.pitch, 20.0);
            assert_eq!(state.size, [0.98, 0.98]);
            assert!((state.eye_height - 0.98 * 0.85).abs() < 1e-6);
            assert!(state.living().is_none());
            let falling = state.falling_block().expect("falling block state");
            assert_eq!(falling.start_pos, [3, 70, -2]);
            let expected =
                sunrise_gameplay_common::game::api_values::TryIntoApi::try_into_api(&leaves)
                    .expect("leaves mapping");
            assert_eq!(falling.block, Some(expected));
        },
    );
}

/// A block vanilla hides inside the landing cell is never asked about.
#[test]
#[ignore = "daily"]
fn a_hidden_falling_block_stays_off_the_renderer() {
    in_scene(
        "a_hidden_falling_block_stays_off_the_renderer",
        |game, lp, heard, _| {
            let cell = lp.common.lv.world.block(0, 64, 0);
            let drawn = falling_frame(game, lp, 92, cell, BlockPos::new(0, 64, 0), [0.0, 0.0]);
            assert!(drawn.is_empty(), "hidden block draws nothing: {drawn:?}");
            assert!(
                heard.lock().unwrap().state.is_none(),
                "vanilla visibility wins: the renderer was not asked"
            );
        },
    );
}

/// A renderer draws even when the stock face sprite lookup fails.
#[test]
#[ignore = "daily"]
fn a_sprite_less_falling_block_draws_its_renderer() {
    in_scene(
        "a_sprite_less_falling_block_draws_its_renderer",
        |game, lp, heard, _| {
            let barrier = game
                .block_state_id("minecraft:barrier")
                .expect("barrier state");
            assert!(
                game.falling_block_face_sprite(barrier).is_none(),
                "the fixture state has no face sprite"
            );
            let drawn = falling_frame(game, lp, 94, barrier, BlockPos::new(0, 64, 0), [0.0, 0.0]);
            assert_eq!(
                drawn.len(),
                4,
                "renderer draws instead of a missing sprite: {drawn:?}"
            );
            assert!(drawn.iter().all(|v| (100.0..=101.0).contains(&above(v))));
            let state = heard
                .lock()
                .unwrap()
                .state
                .take()
                .expect("the renderer was asked");
            assert!(
                state
                    .falling_block()
                    .expect("falling block state")
                    .block
                    .is_some(),
                "barrier maps to a mod-facing state"
            );
        },
    );
}

/// A renderer returning `Err` falls back to the baked model for that frame only and stays active
/// for later frames and after a resource reload.
#[test]
#[ignore = "daily"]
fn a_failed_falling_block_renderer_falls_back_to_the_model_for_that_frame_only() {
    in_scene(
        "a_failed_falling_block_renderer_falls_back_to_the_model_for_that_frame_only",
        |game, lp, _, flaky| {
            let stone = game.block_state_id("minecraft:stone").expect("stone state");
            let drawn = falling_frame(game, lp, 93, stone, BlockPos::new(0, 64, 0), [0.0, 0.0]);
            assert!(!drawn.is_empty(), "the failing frame: the baked model");
            assert!(
                drawn.iter().all(|v| above(v) < 2.0),
                "the failing frame keeps no renderer quad: {drawn:?}"
            );
            assert_eq!(flaky.calls(), 1);

            let drawn = falling_frame(game, lp, 93, stone, BlockPos::new(0, 64, 0), [0.0, 0.0]);
            assert_eq!(flaky.calls(), 2, "asked again on the next frame");
            assert_eq!(drawn.len(), 4, "one quad and no model: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));

            crate::game::client_side::model_baking_completed_tests::reload(game, lp);
            let drawn = falling_frame(game, lp, 93, stone, BlockPos::new(0, 64, 0), [0.0, 0.0]);
            assert_eq!(flaky.calls(), 3, "the reload resolved it again");
            assert_eq!(drawn.len(), 4, "one quad and no model: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));
        },
    );
}

/// A renderer that samples level light keeps that light; the route adds no vanilla tint or model
/// offset to its vertices.
#[test]
#[ignore = "daily"]
fn a_lit_falling_block_keeps_world_light_without_vanilla_tint_or_offset() {
    in_scene(
        "a_lit_falling_block_keeps_world_light_without_vanilla_tint_or_offset",
        |game, lp, heard, _| {
            let mut chunk = Chunk::empty(0, 1);
            let mut cells = Box::new([0u8; 4096]);
            cells[index(11, 64, 4)] = 0x37;
            let section = chunk.section_index(64).unwrap();
            Arc::make_mut(&mut chunk.sections[section]).light = Light::packed(cells);
            lp.common.lv.world.chunks.insert((0, 1), Arc::new(chunk));
            let stone = game.block_state_id("minecraft:stone").expect("stone state");
            let at = Vec3::new(10.875, 64.25, 20.375);
            let camera = glam::DVec3::new(6.5, 63.0, 25.5);
            let drawn = falling_frame_at(
                game,
                lp,
                95,
                stone,
                BlockPos::new(10, 64, 20),
                at,
                camera,
                [0.0, 0.0],
            );
            assert_eq!(drawn.len(), 4, "one lit quad: {drawn:?}");
            assert_eq!(
                drawn.iter().map(|v| v.light).collect::<Vec<_>>(),
                [0x7030; 4],
                "the renderer keeps the sampled world light"
            );
            assert!(
                drawn.iter().all(|v| v.color == 0xFFFF_FFFF),
                "no vanilla tint over the renderer quad: {drawn:?}"
            );
            assert_eq!(
                heard
                    .lock()
                    .unwrap()
                    .state
                    .take()
                    .expect("the renderer was asked")
                    .falling_block()
                    .expect("falling block state")
                    .block,
                Some(
                    sunrise_gameplay_common::game::api_values::TryIntoApi::try_into_api(&stone)
                        .expect("stone mapping")
                )
            );
        },
    );
}

/// With no renderer registered, a falling block's vertices match an independent baseline for a
/// fixed fixture, and two frames of the same entity match byte for byte.
#[test]
#[ignore = "daily"]
fn an_unregistered_falling_block_is_byte_identical_to_the_vanilla_route() {
    if std::env::var_os("SUNRISE_FALLING_BLOCK_RENDERERS_PLAIN").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "game::native_falling_block_renderers_tests::an_unregistered_falling_block_is_byte_identical_to_the_vanilla_route",
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_FALLING_BLOCK_RENDERERS_PLAIN", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    super::native_entity_refs::tests::with_client_game(|game| {
        game.with_here(|game, lp| {
            game.resolve_entity_renderers(lp);
            let stone = game.block_state_id("minecraft:stone").expect("stone state");
            let start_pos = BlockPos::new(0, 64, 0);
            let first = falling_frame(game, lp, 96, stone, start_pos, [0.0, 0.0]);
            assert!(!first.is_empty(), "its baked model vertices");
            assert!(
                first.iter().all(|v| above(v) < 2.0),
                "near the entity: {first:?}"
            );
            assert_eq!(
                verts(&first),
                verts(&expected_stock_vertices(game, lp, stone, start_pos)),
                "matches the independent stock baseline"
            );
            let second = falling_frame(game, lp, 96, stone, start_pos, [0.0, 0.0]);
            assert_eq!(
                verts(&first),
                verts(&second),
                "two frames of the same falling block match byte for byte"
            );
        })
    });
}
