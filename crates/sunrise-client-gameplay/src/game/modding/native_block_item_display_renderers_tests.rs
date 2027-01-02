//! `register_entity_renderers` for block and item displays (#1296): renderers registered for
//! `minecraft:block_display` and `minecraft:item_display` resolve to their own slots; the route
//! consults them after vanilla visibility and the first render state, replacing the block model
//! or item and its translucent finishing; a failed draw falls back to the stock geometry for that
//! frame, and replacement motion covers only the replacement vertices.
use super::native_entity_renderers::{EntityRendererTable, RegisteredEntityRenderer};
use crate::game::client_side::replicas::{LivePose, ReplicaReceiveTarget};
use crate::game::text_displays::Shows;
use mod_api::__private::entity_types as vt;
use mod_api::{
    Billboard, BlockEntityDrawContext, BlockState, EntityRenderState, EntityRenderer,
    EntityTypeKey, Hooks, ItemDisplayContext, RegisterEntityRenderersEvent, RegistrationContext,
    Transformation,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};
use sunrise_client::display_render::TextDisplayData;
use sunrise_client::mesher::Vertex;
use sunrise_core::geometry::{Aabb, Vec3};
use sunrise_gameplay_common::game::api_values::TryIntoApi;
use sunrise_items::items::ItemStack;
use sunrise_protocol::entity_data::{Value, serializer};
use sunrise_sim::store::{
    base::{DEFAULT_MAX_AIR, EntityBase},
    cold::ColdBase,
    entity_store::FamilyBody,
    key::EntityKey,
    synced::receive::{ReceiveCallbacks, WireSyncedEntry, apply_entity_data},
};
use sunrise_world::registry::BlockStateId;

const CAMERA: glam::DVec3 = glam::DVec3::new(0.5, 64.5, 4.5);
const AT: Vec3 = Vec3::new(0.5, 64.0, 0.5);
const ALPHA: f64 = 0.5;
const TICK_COUNT: i32 = 6;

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

/// What a display renderer last read.
#[derive(Default)]
struct Heard {
    state: Option<EntityRenderState>,
}

/// Draws a quad 100 blocks up and records the block display frame it read.
struct BlockProbe(Arc<Mutex<Heard>>);
impl EntityRenderer for BlockProbe {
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

/// Draws a quad 200 blocks up and records the item display frame it read.
struct ItemProbe(Arc<Mutex<Heard>>);
impl EntityRenderer for ItemProbe {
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
        raised_quad(draw, 400.0);
        if first {
            return Err("refused its first frame".into());
        }
        Ok(())
    }
}

/// Replaces the block display with id 91 and refuses every other block display, so another
/// display draws stock translucent geometry after the replacement in the same frame.
#[derive(Default)]
struct Selective {
    calls: AtomicU32,
}
impl Selective {
    fn calls(&self) -> u32 {
        self.calls.load(Ordering::Relaxed)
    }
}
impl EntityRenderer for Selective {
    fn submit(
        &self,
        entity: &EntityRenderState,
        draw: &mut dyn BlockEntityDrawContext,
    ) -> Result<(), String> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if entity.id == 91 {
            raised_quad(draw, 100.0);
            Ok(())
        } else {
            raised_quad(draw, 400.0);
            Err("refused this display".into())
        }
    }
}

#[test]
fn a_block_item_display_registration_resolves_to_its_own_slot() {
    struct BlockMark;
    impl EntityRenderer for BlockMark {
        fn submit(
            &self,
            _: &EntityRenderState,
            _: &mut dyn BlockEntityDrawContext,
        ) -> Result<(), String> {
            Ok(())
        }
    }
    struct ItemMark;
    impl EntityRenderer for ItemMark {
        fn submit(
            &self,
            _: &EntityRenderState,
            _: &mut dyn BlockEntityDrawContext,
        ) -> Result<(), String> {
            Ok(())
        }
    }
    let block: Arc<dyn EntityRenderer> = Arc::new(BlockMark);
    let item: Arc<dyn EntityRenderer> = Arc::new(ItemMark);
    let registered = std::collections::BTreeMap::from([
        (
            "minecraft:block_display".to_owned(),
            RegisteredEntityRenderer::new(block.clone(), None),
        ),
        (
            "minecraft:item_display".to_owned(),
            RegisteredEntityRenderer::new(item.clone(), None),
        ),
    ]);
    let (table, unknown) = EntityRendererTable::resolve(
        &registered,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| {
            [
                "minecraft:block_display",
                "minecraft:item_display",
                "minecraft:text_display",
            ]
            .contains(&id)
        },
    );
    assert!(Arc::ptr_eq(
        &table.block_item_display(true).unwrap().renderer,
        &block
    ));
    assert!(Arc::ptr_eq(
        &table.block_item_display(false).unwrap().renderer,
        &item
    ));
    assert_eq!(unknown, Vec::<String>::new());

    let only_block = std::collections::BTreeMap::from([(
        "minecraft:block_display".to_owned(),
        RegisteredEntityRenderer::new(block, None),
    )]);
    let (table, unknown) = EntityRendererTable::resolve(
        &only_block,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| id == "minecraft:block_display",
    );
    assert!(table.block_item_display(true).is_some());
    assert!(table.block_item_display(false).is_none());
    assert_eq!(unknown, Vec::<String>::new());
}

/// Independent glass state so the stock translucent fallback has geometry to draw.
fn glass_state(game: &crate::game::ClientGame<'_>) -> BlockStateId {
    let facts = game.common.res.facts();
    (0..facts.states.len() as u32)
        .map(BlockStateId)
        .find(|&state| &*facts.get(state).name == "minecraft:glass")
        .expect("the resources carry minecraft:glass")
}

/// Spawns display `wire` as a replica at the test position, lifts its tick count and admits its
/// display render state.
fn spawn_display(game: &mut crate::game::ClientGame<'_>, wire: u32, shows: Shows) -> EntityKey {
    let kind = match shows {
        Shows::Block => vt::BLOCK_DISPLAY,
        Shows::Item => vt::ITEM_DISPLAY,
        Shows::Text => vt::TEXT_DISPLAY,
    };
    let id = mod_api::EntityId::new(wire).unwrap();
    let base = EntityBase::new(id, kind, [0; 4], AT, DEFAULT_MAX_AIR);
    let mut edit = game.client.replica_store.edit();
    let key = edit
        .spawn_with_body(
            base,
            ColdBase::new(),
            Aabb::new(AT, AT),
            FamilyBody::for_kind(kind),
            true,
        )
        .expect("a free display replica");
    edit.commit();
    let _ = game
        .client
        .replicas
        .attach(&mut game.client.replica_serials, id, key);
    game.client
        .replicas
        .set_live_pose(key, LivePose::new(AT, 0.0, 0.0));
    if let Some(pose) = game.client.replicas.live_pose_mut(key) {
        pose.tick_count = TICK_COUNT;
    }
    game.admit_display(key, shows);
    key
}

/// Writes synced display slots into display `wire`'s body, as `SynchedEntityData.assignValues`
/// does.
fn write_display(
    game: &mut crate::game::ClientGame<'_>,
    wire: i32,
    kind: EntityTypeKey,
    values: &[(u8, i32, Value)],
) {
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
    let mut target = ReplicaReceiveTarget::new(&mut game.client.replica_store, key, kind);
    assert!(
        apply_entity_data(&mut target, entries, &mut Assigned).is_ok(),
        "display data is accepted"
    );
}

/// Installs the frame state a first tick after a render-state sync would leave and the chosen
/// shown block or item.
fn ready_display(
    game: &mut crate::game::ClientGame<'_>,
    wire: u32,
    data: TextDisplayData,
    shown_block: Option<BlockStateId>,
    shown_item: Option<ItemStack>,
    shown_item_display: u8,
) {
    let render = game
        .display_render_mut(wire as i32)
        .expect("display render state");
    render.from = data.clone();
    render.shown = data;
    render.interpolated = false;
    render.render_state_ready = true;
    render.start = 0;
    render.duration = 0;
    render.shown_block = shown_block;
    render.shown_item = shown_item;
    render.shown_item_display = shown_item_display;
}

/// How high above the entity position a vertex is, in blocks.
fn above(v: &Vertex) -> f32 {
    v.pos[1] - (AT.y - CAMERA.y) as f32
}

fn assert_display_state(state: &EntityRenderState, id: u32) {
    assert_eq!(state.id, id);
    assert_eq!(state.partial, ALPHA as f32);
    assert_eq!(state.age, TICK_COUNT as f32 + ALPHA as f32);
    // EntityTypes.BLOCK_DISPLAY and ITEM_DISPLAY: sized(0.0F, 0.0F), eye height 0.
    assert_eq!(state.size, [0.0, 0.0]);
    assert_eq!(state.eye_height, 0.0);
    assert_eq!(state.living(), None);
    assert_eq!(state.painting(), None);
    assert_eq!(state.item_frame(), None);
}

fn frame_state() -> TextDisplayData {
    TextDisplayData {
        translation: [1.0, 2.0, 3.0],
        scale: [1.5, 2.0, 2.5],
        left_rotation: [0.0, 0.0, 0.0, 1.0],
        right_rotation: [0.0, 0.0, 0.0, 1.0],
        billboard: 2,
        brightness: (10 << 4) | (7 << 20),
        shadow_radius: 0.25,
        shadow_strength: 0.5,
        // Stale latched copies: the route reads live view range, culling size and glow instead.
        view_range: 0.001,
        width: 0.0,
        height: 0.0,
        glow_color: 0x00AA_0000,
        ..Default::default()
    }
}

/// Writes live view range, culling width and height, and glow into the display's body.
fn write_live_display_slots(
    game: &mut crate::game::ClientGame<'_>,
    wire: u32,
    kind: EntityTypeKey,
) {
    write_display(
        game,
        wire as i32,
        kind,
        &[
            (17, serializer::FLOAT, Value::Float(2.0)),
            (20, serializer::FLOAT, Value::Float(2.0)),
            (21, serializer::FLOAT, Value::Float(3.0)),
            (22, serializer::INT, Value::Int(0x0011_2233)),
        ],
    );
}

fn assert_live_display_fields(display: &mod_api::DisplayRenderState) {
    assert_eq!(display.view_range, 2.0);
    assert_eq!(display.width, 2.0);
    assert_eq!(display.height, 3.0);
    assert_eq!(display.glow_color, Some(0x0011_2233));
}

struct Probes {
    block: Arc<Mutex<Heard>>,
    item: Arc<Mutex<Heard>>,
    flaky: Arc<Flaky>,
    selective: Arc<Selective>,
}

/// Runs `check` on a client game with prepared resources and the scene's display renderers,
/// resolved as the first load does. In a child process running only `test`: the registrations are
/// kept once per process.
fn in_scene(
    test: &str,
    check: impl FnOnce(&mut crate::game::ClientGame<'_>, &mut crate::game::ClientTurn, &Probes),
) {
    if std::env::var_os("SUNRISE_BLOCK_ITEM_DISPLAY_RENDERERS_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("game::client_side::native_block_item_display_renderers_tests::{test}"),
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_BLOCK_ITEM_DISPLAY_RENDERERS_CHILD", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let probes = Probes {
        block: Arc::new(Mutex::new(Heard::default())),
        item: Arc::new(Mutex::new(Heard::default())),
        flaky: Arc::new(Flaky::default()),
        selective: Arc::new(Selective::default()),
    };
    struct CallScene(Arc<Mutex<Heard>>, Arc<Mutex<Heard>>);
    #[mod_api::__subscriptions]
    impl Hooks for CallScene {
        fn register_entity_renderers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterEntityRenderersEvent<'_>,
        ) {
            event.renderers.register(
                "minecraft:block_display".into(),
                Arc::new(BlockProbe(self.0.clone())),
            );
            event.renderers.register(
                "minecraft:item_display".into(),
                Arc::new(ItemProbe(self.1.clone())),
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
                .register("minecraft:block_display".into(), self.0.clone());
        }
    }
    struct SelectiveScene(Arc<Selective>);
    #[mod_api::__subscriptions]
    impl Hooks for SelectiveScene {
        fn register_entity_renderers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterEntityRenderersEvent<'_>,
        ) {
            event
                .renderers
                .register("minecraft:block_display".into(), self.0.clone());
        }
    }
    let mods = if test.starts_with("a_failed") {
        vec![mod_api::ModEntry::new(
            "scene",
            Box::new(RefuseScene(probes.flaky.clone())),
        )]
        .into()
    } else if test.starts_with("a_stock") {
        vec![mod_api::ModEntry::new(
            "scene",
            Box::new(SelectiveScene(probes.selective.clone())),
        )]
        .into()
    } else {
        vec![mod_api::ModEntry::new(
            "scene",
            Box::new(CallScene(probes.block.clone(), probes.item.clone())),
        )]
        .into()
    };
    mod_platform::testing::with_mods(mods, || {
        crate::game::client_side::mods_client::register_entity_renderers(
            crate::game::client_side::execution_role::ExecutionRole::Client,
        );
        super::native_entity_refs::tests::with_client_game(|game| {
            game.with_here(|game, lp| {
                game.resolve_entity_renderers(lp);
                check(game, lp, &probes);
            })
        });
    });
}

fn draw_displays(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
) -> Vec<Vertex> {
    let mut out = Vec::new();
    game.block_item_display_geometry(lp, CAMERA, ALPHA, &mut out);
    out
}

#[test]
#[ignore = "daily"]
fn a_registered_block_display_draws_its_renderer_in_place_of_the_block_model() {
    in_scene(
        "a_registered_block_display_draws_its_renderer_in_place_of_the_block_model",
        |game, lp, probes| {
            let glass = glass_state(game);
            let key = spawn_display(game, 91, Shows::Block);
            write_live_display_slots(game, 91, vt::BLOCK_DISPLAY);
            ready_display(game, 91, frame_state(), Some(glass), None, 0);
            let _ = key;
            let drawn = draw_displays(game, lp);
            assert_eq!(drawn.len(), 4, "one quad and no block model: {drawn:?}");
            assert!(
                drawn.iter().all(|v| (100.0..=101.0).contains(&above(v))),
                "the block renderer's raised quad: {drawn:?}"
            );
            let state = probes
                .block
                .lock()
                .unwrap()
                .state
                .take()
                .expect("the block display renderer was asked");
            assert_display_state(&state, 91);
            let display = state.display().expect("display payload");
            assert_eq!(
                display.transformation,
                Transformation {
                    translation: [1.0, 2.0, 3.0],
                    left_rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: [1.5, 2.0, 2.5],
                    right_rotation: [0.0, 0.0, 0.0, 1.0],
                }
            );
            assert_eq!(display.billboard, Billboard::Horizontal);
            assert_eq!(display.brightness, Some([10, 7]));
            assert_eq!(display.shadow_radius, 0.25);
            assert_eq!(display.shadow_strength, 0.5);
            assert_live_display_fields(display);
            let expected_block = glass.try_into_api().unwrap();
            assert_eq!(display.block, Some(expected_block));
            assert_eq!(display.item, None);
            assert_eq!(display.item_display, None);
            assert_eq!(
                display.block.map(BlockState::ordinal),
                Some(expected_block.ordinal())
            );
            let marks = game.client.entity_motion.borrow().clone();
            assert_eq!(
                marks,
                vec![
                    (0, sunrise_gameplay_common::game::MOTION_OBJECT | 91),
                    (4, 0)
                ]
            );
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_registered_item_display_draws_its_renderer_in_place_of_the_item() {
    in_scene(
        "a_registered_item_display_draws_its_renderer_in_place_of_the_item",
        |game, lp, probes| {
            let stack = ItemStack::new("minecraft:diamond", 2);
            let _ = spawn_display(game, 91, Shows::Item);
            write_live_display_slots(game, 91, vt::ITEM_DISPLAY);
            ready_display(game, 91, frame_state(), None, Some(stack.clone()), 5);
            let drawn = draw_displays(game, lp);
            assert_eq!(drawn.len(), 4, "one quad and no item model: {drawn:?}");
            assert!(
                drawn.iter().all(|v| (200.0..=201.0).contains(&above(v))),
                "the item renderer's raised quad: {drawn:?}"
            );
            let state = probes
                .item
                .lock()
                .unwrap()
                .state
                .take()
                .expect("the item display renderer was asked");
            assert_display_state(&state, 91);
            let display = state.display().expect("display payload");
            assert_eq!(display.billboard, Billboard::Horizontal);
            assert_eq!(display.brightness, Some([10, 7]));
            assert_live_display_fields(display);
            assert_eq!(display.block, None);
            let expected_item = stack.try_into_api().unwrap();
            assert_eq!(display.item, Some(expected_item));
            assert_eq!(display.item_display, Some(ItemDisplayContext::Head));
            let marks = game.client.entity_motion.borrow().clone();
            assert_eq!(
                marks,
                vec![
                    (0, sunrise_gameplay_common::game::MOTION_OBJECT | 91),
                    (4, 0)
                ]
            );
        },
    );
}

#[test]
#[ignore = "daily"]
fn an_empty_block_and_item_display_still_consults_its_renderer() {
    in_scene(
        "an_empty_block_and_item_display_still_consults_its_renderer",
        |game, lp, probes| {
            let _ = spawn_display(game, 91, Shows::Block);
            ready_display(game, 91, frame_state(), None, None, 0);
            let _ = spawn_display(game, 92, Shows::Item);
            ready_display(game, 92, frame_state(), None, None, 8);
            let drawn = draw_displays(game, lp);
            assert_eq!(drawn.len(), 8, "one quad per empty display: {drawn:?}");
            assert!(
                drawn[..4]
                    .iter()
                    .all(|v| (100.0..=101.0).contains(&above(v))),
                "the empty block display still asks its renderer: {drawn:?}"
            );
            assert!(
                drawn[4..]
                    .iter()
                    .all(|v| (200.0..=201.0).contains(&above(v))),
                "the empty item display still asks its renderer: {drawn:?}"
            );
            let block = probes
                .block
                .lock()
                .unwrap()
                .state
                .take()
                .expect("the empty block display was asked");
            assert_display_state(&block, 91);
            let block_display = block.display().expect("block display payload");
            assert_eq!(block_display.block, None);
            assert_eq!(block_display.item, None);
            assert_eq!(block_display.item_display, None);
            let item = probes
                .item
                .lock()
                .unwrap()
                .state
                .take()
                .expect("the empty item display was asked");
            assert_display_state(&item, 92);
            let item_display = item.display().expect("item display payload");
            assert_eq!(item_display.block, None);
            assert_eq!(item_display.item, None);
            assert_eq!(item_display.item_display, Some(ItemDisplayContext::Fixed));
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_failed_block_display_renderer_falls_back_to_the_block_model_for_that_frame_only() {
    in_scene(
        "a_failed_block_display_renderer_falls_back_to_the_block_model_for_that_frame_only",
        |game, lp, probes| {
            let glass = glass_state(game);
            let _ = spawn_display(game, 93, Shows::Block);
            ready_display(game, 93, frame_state(), Some(glass), None, 0);
            let drawn = draw_displays(game, lp);
            assert!(!drawn.is_empty(), "the failing frame draws the stock model");
            assert!(
                drawn.iter().all(|v| above(v) < 2.0),
                "the failed renderer's quad was rolled back: {drawn:?}"
            );
            assert_eq!(probes.flaky.calls(), 1);
            assert!(
                game.client
                    .entity_motion
                    .borrow()
                    .iter()
                    .all(|&(_, id)| id != sunrise_gameplay_common::game::MOTION_OBJECT | 93),
                "a refused draw leaves no replacement motion span"
            );
            let drawn = draw_displays(game, lp);
            assert_eq!(probes.flaky.calls(), 2, "asked again on the next frame");
            assert_eq!(drawn.len(), 4, "one quad and no block model: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));
            crate::game::client_side::model_baking_completed_tests::reload(game, lp);
            let drawn = draw_displays(game, lp);
            assert_eq!(probes.flaky.calls(), 3, "the reload resolved it again");
            assert_eq!(drawn.len(), 4, "one quad and no block model: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_stock_translucent_display_after_a_replacement_keeps_its_own_motion() {
    in_scene(
        "a_stock_translucent_display_after_a_replacement_keeps_its_own_motion",
        |game, lp, probes| {
            let glass = glass_state(game);
            let _ = spawn_display(game, 91, Shows::Block);
            ready_display(game, 91, frame_state(), Some(glass), None, 0);
            let _ = spawn_display(game, 92, Shows::Block);
            ready_display(game, 92, frame_state(), Some(glass), None, 0);
            game.client.entity_motion.borrow_mut().clear();
            let drawn = draw_displays(game, lp);
            assert_eq!(probes.selective.calls(), 2, "both displays were asked");
            assert!(
                drawn.len() > 4,
                "the stock glass display draws after the replacement: {drawn:?}"
            );
            assert!(
                drawn[..4]
                    .iter()
                    .all(|v| (100.0..=101.0).contains(&above(v))),
                "the replacement quad comes first: {drawn:?}"
            );
            assert!(
                drawn[4..].iter().all(|v| above(v) < 2.0),
                "the stock glass display draws near the entity: {drawn:?}"
            );
            let marks = game.client.entity_motion.borrow().clone();
            assert_eq!(
                marks,
                vec![
                    (0, sunrise_gameplay_common::game::MOTION_OBJECT | 91),
                    (4, 0)
                ],
                "the replacement motion closes before the stock translucent display"
            );
        },
    );
}
