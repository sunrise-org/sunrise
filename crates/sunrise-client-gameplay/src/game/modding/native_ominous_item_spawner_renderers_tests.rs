//! `register_entity_renderers` for ominous item spawners (#1296): a renderer registered for
//! `minecraft:ominous_item_spawner` draws in place of the held item's cluster draw, reading the
//! held stack; with no renderer the family's own geometry is unchanged; a failing renderer
//! leaves that draw until a resource reload resolves it again.
use super::native_entity_renderers::{EntityRendererTable, RegisteredEntityRenderer};
use mod_api::{
    BlockEntityDrawContext, EntityId, EntityRenderState, EntityRenderer, Hooks,
    RegisterEntityRenderersEvent, RegistrationContext,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};
use sunrise_client::mesher::Vertex;
use sunrise_core::geometry::{Aabb, Vec3};
use sunrise_gameplay_common::game::ominous_item_spawner_common::OminousItemSpawner;
use sunrise_items::items::ItemStack;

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

/// What the spawner renderer last read, and whether it was asked.
#[derive(Default)]
struct Heard {
    state: Option<EntityRenderState>,
}

/// Draws a quad 100 blocks up and records the frame it read.
struct Spawner(Arc<Mutex<Heard>>);
impl EntityRenderer for Spawner {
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

/// The camera, south of the spawner and looking at it.
const CAMERA: glam::DVec3 = glam::DVec3::new(0.5, 64.0, -4.5);
const FEET: [f64; 3] = [0.5, 64.0, 0.5];
const ALPHA: f32 = 0.5;
const TICK_COUNT: i64 = 60;

/// How high above the entity's position a vertex is, in blocks.
fn above(v: &Vertex) -> f32 {
    v.pos[1] - (FEET[1] - CAMERA.y) as f32
}

/// The vertex's fields, for a byte-for-byte comparison (`Vertex` is not `PartialEq`).
fn verts(out: &[Vertex]) -> Vec<([f32; 3], [f32; 2], u32, u32, u32, [i8; 4], [f32; 2])> {
    out.iter()
        .map(|v| (v.pos, v.uv, v.layer, v.color, v.light, v.normal, v.glint_uv))
        .collect()
}

fn spawner(item: &str) -> OminousItemSpawner {
    OminousItemSpawner {
        attachment_lifetime: Default::default(),
        item: ItemStack::new(item, 1),
        spawn_item_after: 0,
        tick_count: TICK_COUNT,
        uuid: [0; 4],
        raw: None,
    }
}

/// The vertices one frame of ominous item spawners draws for a single entity.
fn spawner_frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    item: &str,
) -> Vec<Vertex> {
    let key = match game
        .client
        .replicas
        .key_by_wire(EntityId::new(id).expect("spawner wire id"))
    {
        Some(key) => key,
        None => {
            let at = Vec3::new(FEET[0], FEET[1], FEET[2]);
            let bounds = Aabb::new(
                Vec3::new(at.x - 0.125, at.y, at.z - 0.125),
                Vec3::new(at.x + 0.125, at.y + 0.25, at.z + 0.125),
            );
            game.admit_object_replica(
                lp,
                id,
                mod_api::__private::entity_types::OMINOUS_ITEM_SPAWNER,
                at,
                [0.0, 0.0],
                bounds,
            )
        }
    };
    lp.common
        .lv
        .bodies
        .ominous_spawners
        .insert(key, spawner(item));
    let mut out = Vec::new();
    game.ominous_item_spawner_geometry(lp, CAMERA, f64::from(ALPHA), &mut out);
    out
}

#[test]
fn an_ominous_item_spawner_registration_resolves_to_the_spawner_slot() {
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
        "minecraft:ominous_item_spawner".to_owned(),
        RegisteredEntityRenderer::new(Arc::new(Mark), None),
    )]);
    let (table, unknown) = EntityRendererTable::resolve(
        &registered,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| ["minecraft:ominous_item_spawner", "minecraft:oak_boat"].contains(&id),
    );
    assert!(table.ominous_item_spawner().is_some());
    assert_eq!(unknown, Vec::<String>::new());
}

/// Runs `check` on a client game with prepared resources and the scene's spawner renderer,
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
    if std::env::var_os("SUNRISE_OMINOUS_ITEM_SPAWNER_RENDERERS_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("game::native_ominous_item_spawner_renderers_tests::{test}"),
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_OMINOUS_ITEM_SPAWNER_RENDERERS_CHILD", "1")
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
                "minecraft:ominous_item_spawner".into(),
                Arc::new(Spawner(self.0.clone())),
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
                .register("minecraft:ominous_item_spawner".into(), self.0.clone());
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
fn a_registered_ominous_item_spawner_draws_its_renderer_in_place_of_the_cluster() {
    in_scene(
        "a_registered_ominous_item_spawner_draws_its_renderer_in_place_of_the_cluster",
        |game, lp, heard, _| {
            // The spawner stands at FEET, so from the camera at (0.5, 64, -4.5) it is at
            // (0, 0, 5). The quad's corners, in blocks from the entity: x 0 and 1, y 100 and
            // 101, z 0.
            let drawn = spawner_frame(game, lp, 91, "minecraft:stick");
            assert_eq!(drawn.len(), 4, "one quad and no cluster: {drawn:?}");
            let corners: Vec<[f32; 3]> = drawn.iter().map(|v| v.pos).collect();
            assert_eq!(
                corners,
                [
                    [0.0, 101.0, 5.0],
                    [0.0, 100.0, 5.0],
                    [1.0, 100.0, 5.0],
                    [1.0, 101.0, 5.0],
                ]
            );
            let state = heard
                .lock()
                .unwrap()
                .state
                .take()
                .expect("the renderer was asked");
            assert_eq!(state.id, 91);
            assert_eq!(state.partial, ALPHA);
            assert_eq!(state.age, TICK_COUNT as f32 + ALPHA);
            assert_eq!(state.yaw, 0.0);
            assert_eq!(state.pitch, 0.0);
            assert_eq!(state.living, None);
            assert!(
                state
                    .ominous_item_spawner
                    .as_ref()
                    .is_some_and(|s| s.stack.is_some()),
                "the held stack: {:?}",
                state.ominous_item_spawner
            );

            // An empty held stack still asks the renderer. Both spawners are in range, so the
            // frame draws the raised quad twice; the last recorded state is the later spawner,
            // id 94.
            heard.lock().unwrap().state = None;
            let drawn = spawner_frame(game, lp, 94, "minecraft:air");
            assert_eq!(drawn.len(), 8, "two quads and no clusters: {drawn:?}");
            let raised = drawn
                .iter()
                .filter(|v| (100.0..=101.0).contains(&above(v)))
                .count();
            assert_eq!(raised, 8, "both draws stay raised: {drawn:?}");
            let state = heard
                .lock()
                .unwrap()
                .state
                .take()
                .expect("the renderer was asked for the empty stack");
            assert_eq!(state.id, 94);
            assert_eq!(
                state
                    .ominous_item_spawner
                    .as_ref()
                    .map(|s| s.stack.is_some()),
                Some(false)
            );
        },
    );
}

/// With no renderer registered, an ominous item spawner's geometry is byte-identical to the
/// family's own route (the cluster near the entity, no raised quad), and two frames of the same
/// entity match.
#[test]
#[ignore = "daily"]
fn an_unregistered_ominous_item_spawner_is_byte_identical_to_the_vanilla_route() {
    if std::env::var_os("SUNRISE_OMINOUS_ITEM_SPAWNER_RENDERERS_PLAIN").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "game::native_ominous_item_spawner_renderers_tests::an_unregistered_ominous_item_spawner_is_byte_identical_to_the_vanilla_route",
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_OMINOUS_ITEM_SPAWNER_RENDERERS_PLAIN", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    super::native_entity_refs::tests::with_client_game(|game| {
        game.with_here(|game, lp| {
            game.resolve_entity_renderers(lp);
            let first = spawner_frame(game, lp, 92, "minecraft:stick");
            assert!(!first.is_empty(), "its vanilla cluster");
            assert!(
                first.iter().all(|v| above(v) < 2.0),
                "near the entity: {first:?}"
            );
            let second = spawner_frame(game, lp, 92, "minecraft:stick");
            assert_eq!(
                verts(&first),
                verts(&second),
                "two frames of the same spawner match byte for byte"
            );
        })
    });
}

/// A renderer returning `Err` falls back to the cluster for that frame only and stays active for
/// later frames and after a resource reload.
#[test]
#[ignore = "daily"]
fn a_failed_ominous_item_spawner_renderer_falls_back_to_the_cluster_for_that_frame_only() {
    in_scene(
        "a_failed_ominous_item_spawner_renderer_falls_back_to_the_cluster_for_that_frame_only",
        |game, lp, _, flaky| {
            let drawn = spawner_frame(game, lp, 93, "minecraft:stick");
            assert!(!drawn.is_empty(), "the failing frame: its own cluster");
            assert!(
                drawn.iter().all(|v| above(v) < 2.0),
                "the failing frame: no quad kept: {drawn:?}"
            );
            assert_eq!(flaky.calls(), 1);

            let drawn = spawner_frame(game, lp, 93, "minecraft:stick");
            assert_eq!(flaky.calls(), 2, "asked again on the next frame");
            assert_eq!(drawn.len(), 4, "one quad and no cluster: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));

            crate::game::client_side::model_baking_completed_tests::reload(game, lp);
            let drawn = spawner_frame(game, lp, 93, "minecraft:stick");
            assert_eq!(flaky.calls(), 3, "the reload resolved it again");
            assert_eq!(drawn.len(), 4, "one quad and no cluster: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));
        },
    );
}
