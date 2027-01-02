//! `register_entity_renderers` for text displays (#1296): a renderer registered for
//! `minecraft:text_display` resolves to its own slot; the route consults it after vanilla
//! visibility and culling for non-empty text, extracts the display payload and draws in
//! place of the glyphs and background. A see-through replacement is sorted by its posed
//! origin and refuses materials the fixed see-through pass cannot bind; an error leaves
//! the stock draw for just that frame.
use super::native_entity_renderers::{EntityRendererTable, RegisteredEntityRenderer};
use crate::game::client_side::replicas::ReplicaReceiveTarget;
use crate::game::text_displays::{SeeThroughCollector, Shows};
use mod_api::__private::entity_types as vt;
use mod_api::{
    Billboard, BlockEntityDrawContext, EntityRenderPayload, EntityRenderState, EntityRenderer,
    Hooks, RegisterEntityRenderersEvent, RegistrationContext, TextAlignment, Transformation,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};
use sunrise_client::gfx::{TEXT_POLYGON_OFFSET_OVERLAY, TEXT_POLYGON_OFFSET_SOLID_OVERLAY};
use sunrise_client::mesher::Vertex;
use sunrise_core::geometry::{Aabb, Vec3};
use sunrise_core::nbt::Tag;
use sunrise_protocol::entity_data::{Value, serializer};
use sunrise_sim::store::base::{DEFAULT_MAX_AIR, EntityBase};
use sunrise_sim::store::cold::ColdBase;
use sunrise_sim::store::synced::receive::{ReceiveCallbacks, WireSyncedEntry, apply_entity_data};

const CAMERA: glam::DVec3 = glam::DVec3::new(0.5, 65.5, 8.5);
const AT: Vec3 = Vec3::new(0.5, 65.5, 3.5);
const ALPHA: f64 = 0.5;

/// One stone quad a block wide, `height` blocks above the entity.
fn raised_quad(draw: &mut dyn BlockEntityDrawContext, height: f32, tint: u32) {
    let (low, high) = (height, height + 1.0);
    let corners = [
        [0.0, high, 0.0],
        [0.0, low, 0.0],
        [1.0, low, 0.0],
        [1.0, high, 0.0],
    ];
    draw.quad("block/stone", corners, [0.0, 0.0, 16.0, 16.0], tint);
}

/// What the display renderer last read, and how many times it was asked.
#[derive(Default)]
struct Heard {
    state: Option<EntityRenderState>,
    calls: u32,
}

/// Draws a marker quad for each display id; id 3 draws a fluid box the see-through pass
/// cannot bind, and id 4 refuses its first call before drawing a quad.
struct Frame {
    heard: Arc<Mutex<Heard>>,
    flaky: Arc<AtomicU32>,
}

impl EntityRenderer for Frame {
    fn submit(
        &self,
        entity: &EntityRenderState,
        draw: &mut dyn BlockEntityDrawContext,
    ) -> Result<(), String> {
        {
            let mut heard = self.heard.lock().unwrap();
            heard.calls += 1;
            heard.state = Some(entity.clone());
        }
        if entity.id == 3 {
            let stack = mod_api::FluidStack::new(
                mod_api::__private::fluid_key("minecraft:water").unwrap(),
                1000,
            );
            draw.fluid_box(
                &stack,
                [0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
                mod_api::FluidBoxOptions::new(false, 0.0),
            );
            return Ok(());
        }
        if entity.id == 4 {
            let first = self.flaky.fetch_add(1, Ordering::Relaxed) == 0;
            raised_quad(draw, 400.0, 0xFF_FFFF);
            if first {
                return Err("refused its first frame".into());
            }
            return Ok(());
        }
        let tint = if entity.id == 2 { 0x00_00FF } else { 0xFF_0000 };
        raised_quad(draw, 100.0, tint);
        Ok(())
    }
}

fn spawn_display(game: &mut crate::game::ClientGame<'_>, wire: u32) {
    let id = mod_api::EntityId::new(wire).unwrap();
    let base = EntityBase::new(id, vt::TEXT_DISPLAY, [0; 4], AT, DEFAULT_MAX_AIR);
    let key = game
        .client
        .replica_store
        .edit()
        .spawn(base, ColdBase::new(), Aabb::new(AT, AT), true)
        .expect("a free display replica");
    let _ = game
        .client
        .replicas
        .attach(&mut game.client.replica_serials, id, key);
    game.client.replicas.set_live_pose(
        key,
        crate::game::client_side::replicas::LivePose::new(AT, 0.0, 0.0),
    );
    game.admit_display(key, Shows::Text);
}

fn write_display(game: &mut crate::game::ClientGame<'_>, wire: i32, values: &[(u8, i32, Value)]) {
    struct Assigned;
    impl ReceiveCallbacks<ReplicaReceiveTarget<'_>> for Assigned {
        fn on_assign(&mut self, _: &mut ReplicaReceiveTarget<'_>, _: u8) {}
        fn on_batch_end(&mut self, _: &mut ReplicaReceiveTarget<'_>) {}
    }
    let key = game.client.replicas.key_by_wire_i32(wire).unwrap();
    let entries = values
        .iter()
        .map(|(index, serializer, value)| WireSyncedEntry {
            index: *index,
            serializer: *serializer,
            value: value.clone(),
        });
    let mut target =
        ReplicaReceiveTarget::new(&mut game.client.replica_store, key, vt::TEXT_DISPLAY);
    assert!(
        apply_entity_data(&mut target, entries, &mut Assigned).is_ok(),
        "display data is accepted"
    );
    game.client
        .replicas
        .ensure_presentation_mut(key)
        .latches
        .update_render_state = true;
}

fn sync_display(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    wire: i32,
    values: &[(u8, i32, Value)],
) {
    write_display(game, wire, values);
    game.consume_display_latches();
    game.tick_displays(lp, game.clock.runs_normally());
}

fn text_values(text: &str, translation: [f32; 3], flags: i8) -> Vec<(u8, i32, Value)> {
    vec![
        (
            23,
            serializer::COMPONENT,
            Value::Text(Tag::String(text.into())),
        ),
        (24, serializer::INT, Value::Int(120)),
        (25, serializer::INT, Value::Int(0x4000_0000)),
        (26, serializer::BYTE, Value::Byte(-1)),
        (27, serializer::BYTE, Value::Byte(flags)),
        (11, serializer::VECTOR3, Value::Floats(translation.to_vec())),
    ]
}

fn empty_see_through() -> SeeThroughCollector {
    SeeThroughCollector {
        verts: Vec::new(),
        submits: Vec::new(),
    }
}

fn assert_block_stone_uv(game: &crate::game::ClientGame<'_>, vertices: &[Vertex]) {
    let r = game
        .client
        .gui
        .atlas
        .sprites
        .get("block/stone")
        .expect("the stone sprite");
    let min_u = vertices
        .iter()
        .map(|v| v.uv[0])
        .fold(f32::INFINITY, f32::min);
    let max_u = vertices
        .iter()
        .map(|v| v.uv[0])
        .fold(f32::NEG_INFINITY, f32::max);
    let min_v = vertices
        .iter()
        .map(|v| v.uv[1])
        .fold(f32::INFINITY, f32::min);
    let max_v = vertices
        .iter()
        .map(|v| v.uv[1])
        .fold(f32::NEG_INFINITY, f32::max);
    assert!((min_u - r.u0).abs() < 1e-5, "u0 {min_u} vs {}", r.u0);
    assert!((max_u - r.u1).abs() < 1e-5, "u1 {max_u} vs {}", r.u1);
    assert!((min_v - r.v0).abs() < 1e-5, "v0 {min_v} vs {}", r.v0);
    assert!((max_v - r.v1).abs() < 1e-5, "v1 {max_v} vs {}", r.v1);
}

fn in_scene(
    test: &str,
    check: impl FnOnce(
        &mut crate::game::ClientGame<'_>,
        &mut crate::game::ClientTurn,
        &Arc<Mutex<Heard>>,
        &Arc<AtomicU32>,
    ),
) {
    if std::env::var_os("SUNRISE_TEXT_DISPLAY_RENDERERS_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("game::native_text_display_renderers_tests::{test}"),
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_TEXT_DISPLAY_RENDERERS_CHILD", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let heard = Arc::new(Mutex::new(Heard::default()));
    let flaky = Arc::new(AtomicU32::new(0));
    struct CallScene {
        heard: Arc<Mutex<Heard>>,
        flaky: Arc<AtomicU32>,
    }
    #[mod_api::__subscriptions]
    impl Hooks for CallScene {
        fn register_entity_renderers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterEntityRenderersEvent<'_>,
        ) {
            event.renderers.register(
                "minecraft:text_display".into(),
                Arc::new(Frame {
                    heard: self.heard.clone(),
                    flaky: self.flaky.clone(),
                }),
            );
        }
    }
    let mods = vec![mod_api::ModEntry::new(
        "scene",
        Box::new(CallScene {
            heard: heard.clone(),
            flaky: flaky.clone(),
        }),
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
fn a_text_display_registration_resolves_to_the_text_display_slot() {
    struct TextMark;
    struct BlockMark;
    impl EntityRenderer for TextMark {
        fn submit(
            &self,
            _: &EntityRenderState,
            _: &mut dyn BlockEntityDrawContext,
        ) -> Result<(), String> {
            Ok(())
        }
    }
    impl EntityRenderer for BlockMark {
        fn submit(
            &self,
            _: &EntityRenderState,
            _: &mut dyn BlockEntityDrawContext,
        ) -> Result<(), String> {
            Ok(())
        }
    }
    let text: Arc<dyn EntityRenderer> = Arc::new(TextMark);
    let block: Arc<dyn EntityRenderer> = Arc::new(BlockMark);
    let registered = std::collections::BTreeMap::from([
        (
            "minecraft:text_display".to_owned(),
            RegisteredEntityRenderer::new(text.clone(), None),
        ),
        (
            "minecraft:block_display".to_owned(),
            RegisteredEntityRenderer::new(block.clone(), None),
        ),
    ]);
    let (table, unknown) = EntityRendererTable::resolve(
        &registered,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| {
            [
                "minecraft:text_display",
                "minecraft:block_display",
                "minecraft:item_display",
            ]
            .contains(&id)
        },
    );
    let resolved = table
        .text_display()
        .expect("minecraft:text_display is the text display slot");
    assert!(Arc::ptr_eq(&resolved.renderer, &text));
    assert!(!Arc::ptr_eq(&resolved.renderer, &block));
    assert_eq!(unknown, Vec::<String>::new());
}

#[test]
#[ignore = "daily"]
fn a_registered_text_display_replaces_the_glyphs_and_reads_live_state() {
    in_scene(
        "a_registered_text_display_replaces_the_glyphs_and_reads_live_state",
        |game, lp, heard, _| {
            spawn_display(game, 1);
            sync_display(game, lp, 1, &text_values("A", [0.25, 0.0, 0.0], 1));
            write_display(
                game,
                1,
                &[
                    (15, serializer::BYTE, Value::Byte(1)),
                    (
                        16,
                        serializer::INT,
                        Value::Int(((15u32) << 20 | (8u32 << 4)) as i32),
                    ),
                ],
            );
            game.consume_display_latches();
            game.tick_displays(lp, game.clock.runs_normally());
            // Live culling and glow metadata change after the latched frame state.
            write_display(
                game,
                1,
                &[
                    (17, serializer::FLOAT, Value::Float(2.0)),
                    (20, serializer::FLOAT, Value::Float(2.5)),
                    (21, serializer::FLOAT, Value::Float(3.5)),
                    (22, serializer::INT, Value::Int(0x11_2233)),
                ],
            );
            let mut normal = Vec::new();
            let mut see_through = empty_see_through();
            game.text_display_geometry(lp, CAMERA, ALPHA, &mut normal, &mut see_through);
            assert_eq!(normal.len(), 4, "one replacement quad");
            assert!(see_through.verts.is_empty() && see_through.submits.is_empty());
            assert_block_stone_uv(game, &normal);
            assert!(normal.iter().all(|v| v.glint_uv == [0.0, 0.0]));

            let heard_guard = heard.lock().unwrap();
            assert_eq!(heard_guard.calls, 1);
            let state = heard_guard.state.clone().expect("the renderer was asked");
            assert_eq!(state.id, 1);
            assert_eq!(state.partial, ALPHA as f32);
            let key = game.display_key(1).unwrap();
            let tick_count = game.client.replicas.live_pose(key).unwrap().tick_count;
            assert_eq!(state.age, tick_count as f32 + ALPHA as f32);
            assert_eq!(state.position, [AT.x, AT.y, AT.z]);
            assert_eq!(state.size, [0.0, 0.0]);
            assert_eq!(state.eye_height, 0.0);
            assert!((state.distance_to_camera_sq - 25.0).abs() < 1e-9);
            assert!(matches!(state.payload, EntityRenderPayload::TextDisplay(_)));
            let td = state.text_display().expect("text display payload");
            assert_eq!(state.display(), Some(&td.display));
            let display = state.display().expect("shared display payload");
            assert_eq!(
                display.transformation,
                Transformation {
                    translation: [0.25, 0.0, 0.0],
                    left_rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: [1.0; 3],
                    right_rotation: [0.0, 0.0, 0.0, 1.0],
                }
            );
            assert_eq!(display.billboard, Billboard::Vertical);
            assert_eq!(display.brightness, Some([8, 15]));
            assert_eq!(display.view_range, 2.0);
            assert_eq!(display.width, 2.5);
            assert_eq!(display.height, 3.5);
            assert_eq!(display.glow_color, Some(0x11_2233));
            assert_eq!(display.block, None);
            assert_eq!(display.item, None);
            assert_eq!(display.item_display, None);
            assert_eq!(display.shadow_radius, 0.0);
            assert_eq!(display.shadow_strength, 1.0);
            assert_eq!(td.line_width, 120);
            assert_eq!(td.background, 0x4000_0000);
            assert_eq!(td.opacity, -1);
            assert!(td.text_shadow);
            assert!(!td.see_through);
            assert!(!td.default_background);
            assert_eq!(td.alignment, TextAlignment::Center);
            assert!(format!("{:?}", td.text).contains('A'));
            drop(heard_guard);

            // Empty text skips the view, pose and renderer.
            spawn_display(game, 9);
            sync_display(game, lp, 9, &text_values("", [0.0; 3], 0));
            let calls_before = heard.lock().unwrap().calls;
            let mut empty_normal = Vec::new();
            let mut empty_see_through = empty_see_through();
            game.text_display_geometry(
                lp,
                CAMERA,
                ALPHA,
                &mut empty_normal,
                &mut empty_see_through,
            );
            assert!(empty_normal.is_empty() && empty_see_through.verts.is_empty());
            assert_eq!(heard.lock().unwrap().calls, calls_before);
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_see_through_text_display_sorts_by_posed_origin_and_refuses_unbindable_materials() {
    in_scene(
        "a_see_through_text_display_sorts_by_posed_origin_and_refuses_unbindable_materials",
        |game, lp, heard, _| {
            spawn_display(game, 1);
            spawn_display(game, 2);
            sync_display(game, lp, 1, &text_values("A", [0.0, 0.0, 3.0], 2));
            sync_display(game, lp, 2, &text_values("A", [0.0, 0.0, -3.0], 2));
            let mut normal = Vec::new();
            let mut see_through = empty_see_through();
            game.text_display_geometry(lp, CAMERA, ALPHA, &mut normal, &mut see_through);
            assert!(normal.is_empty());
            assert_eq!(see_through.verts.len(), 8, "two see-through quads");
            assert_eq!(see_through.submits.len(), 2);
            let mut distances: Vec<f32> = see_through.submits.iter().map(|s| s.0).collect();
            distances.sort_by(f32::total_cmp);
            assert!((distances[0] - 4.0).abs() < 1e-4, "near {distances:?}");
            assert!((distances[1] - 64.0).abs() < 1e-4, "far {distances:?}");
            assert_block_stone_uv(game, &see_through.verts);
            let mut flushed = Vec::new();
            see_through.flush(&mut flushed);
            assert_eq!(flushed.len(), 8);
            let first = &flushed[..4];
            let last = &flushed[4..];
            assert!(
                first.iter().all(|v| {
                    let (r, b) = ((v.color >> 16) & 0xFF, v.color & 0xFF);
                    b > r
                }),
                "far blue display draws first: {first:?}"
            );
            assert!(
                last.iter().all(|v| {
                    let (r, b) = ((v.color >> 16) & 0xFF, v.color & 0xFF);
                    r > b
                }),
                "near red display draws last: {last:?}"
            );

            // A fluid submit is refused by the fixed see-through pass; the stock text draws.
            spawn_display(game, 3);
            sync_display(game, lp, 3, &text_values("A", [0.0; 3], 2));
            let calls_before = heard.lock().unwrap().calls;
            let mut normal = Vec::new();
            let mut refused = empty_see_through();
            game.text_display_geometry(lp, CAMERA, ALPHA, &mut normal, &mut refused);
            assert!(normal.is_empty());
            assert!(
                !refused.verts.is_empty(),
                "the stock see-through glyphs remain"
            );
            assert!(refused.verts.iter().all(|v| v.layer == 2));
            assert_eq!(heard.lock().unwrap().calls, calls_before + 1);
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_failed_text_display_renderer_falls_back_to_the_stock_draw_for_that_frame_only() {
    in_scene(
        "a_failed_text_display_renderer_falls_back_to_the_stock_draw_for_that_frame_only",
        |game, lp, heard, flaky| {
            spawn_display(game, 4);
            sync_display(game, lp, 4, &text_values("A", [0.0; 3], 0));
            let mut normal = Vec::new();
            let mut see_through = empty_see_through();
            game.text_display_geometry(lp, CAMERA, ALPHA, &mut normal, &mut see_through);
            assert!(!normal.is_empty(), "the stock glyphs remain");
            assert!(
                normal.iter().all(|v| v.layer == TEXT_POLYGON_OFFSET_OVERLAY
                    || v.layer == TEXT_POLYGON_OFFSET_SOLID_OVERLAY),
                "the failed marker quad was rolled back"
            );
            assert!(normal.iter().all(|v| v.pos[1] < 50.0));
            assert_eq!(flaky.load(Ordering::Relaxed), 1);
            assert_eq!(heard.lock().unwrap().calls, 1);

            let mut normal = Vec::new();
            let mut see_through = empty_see_through();
            game.text_display_geometry(lp, CAMERA, ALPHA, &mut normal, &mut see_through);
            assert_eq!(normal.len(), 4, "the next frame keeps its replacement");
            assert!(normal.iter().all(|v| v.layer == 0));
            assert!(normal.iter().all(|v| (400.0..=401.0).contains(&v.pos[1])));
            assert_eq!(flaky.load(Ordering::Relaxed), 2);
            assert_eq!(heard.lock().unwrap().calls, 2);
        },
    );
}
