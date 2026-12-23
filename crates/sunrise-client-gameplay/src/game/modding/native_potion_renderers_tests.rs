//! `register_entity_renderers` for splash and lingering potions (#1296): a renderer registered
//! for `minecraft:splash_potion` or `minecraft:lingering_potion` draws in place of the thrown
//! item, reading the stack it flies as; with no renderer the family's own geometry is unchanged;
//! a failing renderer leaves that geometry for that frame only.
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
use sunrise_sim::items::ItemStack;
use sunrise_sim::projectiles::{Projectile, ProjectileKind};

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

/// What the potion renderer last read, and whether it was asked.
#[derive(Default)]
struct Heard {
    state: Option<EntityRenderState>,
}

/// Draws a quad 100 blocks up and records the frame it read.
struct Potion(Arc<Mutex<Heard>>);
impl EntityRenderer for Potion {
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

/// The camera, south of the potion and looking at it.
const CAMERA: glam::DVec3 = glam::DVec3::new(0.5, 64.0, -4.5);
const FEET: [f64; 3] = [0.5, 64.0, 0.5];
const ALPHA: f32 = 0.5;
const AGE: u32 = 6;
const LIGHT: u32 = 0xF000F0;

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

/// The vertices one frame of a thrown potion draws for a single entity.
fn potion_frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    lingering: bool,
) -> Vec<Vertex> {
    let key = match game
        .client
        .replicas
        .key_by_wire(EntityId::new(id).expect("potion wire id"))
    {
        Some(key) => key,
        None => {
            let at = Vec3::new(FEET[0], FEET[1], FEET[2]);
            let bounds = Aabb::new(
                Vec3::new(at.x - 0.25, at.y, at.z - 0.25),
                Vec3::new(at.x + 0.25, at.y + 0.5, at.z + 0.25),
            );
            let kind = if lingering {
                mod_api::__private::entity_types::LINGERING_POTION
            } else {
                mod_api::__private::entity_types::SPLASH_POTION
            };
            game.admit_object_replica(lp, id, kind, at, [90.0, -10.0], bounds)
        }
    };
    let item = if lingering {
        "minecraft:lingering_potion"
    } else {
        "minecraft:splash_potion"
    };
    let mut proj = Projectile::new(
        ProjectileKind::potion(ItemStack::new(item, 1)),
        Vec3::new(FEET[0], FEET[1], FEET[2]),
        None,
    );
    proj.age = AGE;
    let mut out = Vec::new();
    game.thrown_item_geometry(
        lp,
        key,
        &proj,
        f64::from(ALPHA),
        FEET,
        CAMERA,
        (glam::DVec3::new(FEET[0], FEET[1], FEET[2]) - CAMERA).as_vec3(),
        LIGHT,
        &mut out,
    );
    out
}

#[test]
fn a_potion_registration_resolves_to_the_potion_slots() {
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
    let mark = || RegisteredEntityRenderer::new(Arc::new(Mark), None);
    let registered = std::collections::BTreeMap::from([
        ("minecraft:splash_potion".to_owned(), mark()),
        ("minecraft:lingering_potion".to_owned(), mark()),
    ]);
    let (table, unknown) = EntityRendererTable::resolve(
        &registered,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| {
            [
                "minecraft:splash_potion",
                "minecraft:lingering_potion",
                "minecraft:oak_boat",
            ]
            .contains(&id)
        },
    );
    assert!(table.potion(false).is_some());
    assert!(table.potion(true).is_some());
    assert_eq!(unknown, Vec::<String>::new());
}

/// Runs `check` on a client game with prepared resources and the scene's splash potion renderer,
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
    if std::env::var_os("SUNRISE_POTION_RENDERERS_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("game::native_potion_renderers_tests::{test}"),
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_POTION_RENDERERS_CHILD", "1")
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
                "minecraft:splash_potion".into(),
                Arc::new(Potion(self.0.clone())),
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
                .register("minecraft:splash_potion".into(), self.0.clone());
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
fn a_registered_splash_potion_draws_its_renderer_in_place_of_the_item() {
    in_scene(
        "a_registered_splash_potion_draws_its_renderer_in_place_of_the_item",
        |game, lp, heard, _| {
            // The entity stands at camera-relative (0, 0, 5); the quad's corners, in blocks from
            // the entity: x 0 and 1, y 100 and 101, z 0.
            let drawn = potion_frame(game, lp, 91, false);
            assert_eq!(drawn.len(), 4, "one quad and no item: {drawn:?}");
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
            assert_eq!(state.age, AGE as f32 + ALPHA);
            assert_eq!(state.yaw, 90.0);
            assert_eq!(state.pitch, -10.0);
            assert_eq!(state.living, None);
            let potion = state.potion.expect("the potion state");
            let stack = potion.stack.expect("the stack it flies as");
            assert_eq!(stack.count(), 1);
        },
    );
}

/// With no renderer registered, a throwable potion's geometry is byte-identical to the family's
/// own route (the item near the entity, no raised quad), and two frames of the same entity match.
#[test]
#[ignore = "daily"]
fn an_unregistered_splash_potion_is_byte_identical_to_the_vanilla_route() {
    if std::env::var_os("SUNRISE_POTION_RENDERERS_PLAIN").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "game::native_potion_renderers_tests::an_unregistered_splash_potion_is_byte_identical_to_the_vanilla_route",
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_POTION_RENDERERS_PLAIN", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    super::native_entity_refs::tests::with_client_game(|game| {
        game.with_here(|game, lp| {
            game.resolve_entity_renderers(lp);
            let first = potion_frame(game, lp, 92, false);
            assert!(!first.is_empty(), "its vanilla item");
            assert!(
                first.iter().all(|v| above(v) < 2.0),
                "near the entity: {first:?}"
            );
            let second = potion_frame(game, lp, 92, false);
            assert_eq!(
                verts(&first),
                verts(&second),
                "two frames of the same potion match byte for byte"
            );
        })
    });
}

/// A renderer returning `Err` falls back to the item for that frame only and stays active for
/// later frames and after a resource reload.
#[test]
#[ignore = "daily"]
fn a_failed_splash_potion_renderer_falls_back_to_the_item_for_that_frame_only() {
    in_scene(
        "a_failed_splash_potion_renderer_falls_back_to_the_item_for_that_frame_only",
        |game, lp, _, flaky| {
            let drawn = potion_frame(game, lp, 93, false);
            assert!(!drawn.is_empty(), "the failing frame: its own item");
            assert!(
                drawn.iter().all(|v| above(v) < 2.0),
                "the failing frame: no quad kept: {drawn:?}"
            );
            assert_eq!(flaky.calls(), 1);

            let drawn = potion_frame(game, lp, 93, false);
            assert_eq!(flaky.calls(), 2, "asked again on the next frame");
            assert_eq!(drawn.len(), 4, "one quad and no item: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));

            crate::game::client_side::model_baking_completed_tests::reload(game, lp);
            let drawn = potion_frame(game, lp, 93, false);
            assert_eq!(flaky.calls(), 3, "the reload resolved it again");
            assert_eq!(drawn.len(), 4, "one quad and no item: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));
        },
    );
}
