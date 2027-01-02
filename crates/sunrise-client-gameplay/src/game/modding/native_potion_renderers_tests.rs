//! `register_entity_renderers` for splash and lingering potions (#1296): a renderer registered
//! for `minecraft:splash_potion` or `minecraft:lingering_potion` draws in place of the thrown
//! item, reading the stack it flies as; with no renderer the family's own geometry is unchanged;
//! a failing renderer leaves that geometry for that frame only.
use super::native_entity_renderers::{EntityRendererTable, RegisteredEntityRenderer};
use mod_api::{
    BlockEntityDrawContext, ClientHost, EntityId, EntityRef, EntityRenderState,
    EntityRenderStateModifier, EntityRenderer, Hooks, LayerTarget, RegisterEntityRenderersEvent,
    RegisterRenderStateModifiersEvent, RegistrationContext,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};
use sunrise_client::block_entity_render::vertex_light;
use sunrise_client::mesher::Vertex;
use sunrise_core::geometry::{Aabb, Vec3};
use sunrise_items::items::ItemStack;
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

/// What the potion renderer last read, how often it was asked and how often the modifier ran.
#[derive(Default)]
struct Heard {
    state: Option<EntityRenderState>,
    calls: u32,
    modifiers: u32,
}

/// Draws a quad 100 blocks up and records the frame it read.
struct Potion(Arc<Mutex<Heard>>);
impl EntityRenderer for Potion {
    fn submit(
        &self,
        entity: &EntityRenderState,
        draw: &mut dyn BlockEntityDrawContext,
    ) -> Result<(), String> {
        let mut heard = self.0.lock().unwrap();
        heard.state = Some(entity.clone());
        heard.calls += 1;
        raised_quad(draw, 100.0);
        Ok(())
    }
}

/// Counts modifier runs for the potion frame.
struct CountMod(Arc<Mutex<Heard>>);
impl EntityRenderStateModifier for CountMod {
    fn modify(&self, _: &dyn ClientHost, _: Option<EntityRef>, _: &mut EntityRenderState) {
        self.0.lock().unwrap().modifiers += 1;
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

/// Admit the potion replica under wire `id`, replacing the level's projectile bodies with one
/// projectile flying `stack` at the fixture position, optionally carrying a custom thrown item
/// override and starting the frame from `previous`.
fn admit_potion(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    lingering: bool,
    stack: ItemStack,
    custom: Option<ItemStack>,
    previous: Option<Vec3>,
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
            game.admit_object_replica(lp, id, kind, at, [0.0, 0.0], bounds)
        }
    };
    if let Some(previous) = previous
        && let Some(pose) = game.client.replicas.live_pose_mut(key)
    {
        pose.old_pos = previous;
    }
    lp.common.lv.bodies.projectiles.clear();
    let mut proj = Projectile::new(
        ProjectileKind::potion(stack),
        Vec3::new(FEET[0], FEET[1], FEET[2]),
        None,
    );
    proj.age = AGE;
    if let Some(custom) = custom {
        proj.set_thrown_item(Some(custom));
    }
    lp.common.lv.bodies.projectiles.insert(key, proj);
    let mut out = Vec::new();
    game.prepare_entity_culling(lp);
    game.thrown_potion_geometry(lp, CAMERA, f64::from(ALPHA), &mut out);
    out
}

/// The vertices one frame of a thrown potion draws for a single entity.
fn potion_frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    lingering: bool,
) -> Vec<Vertex> {
    let item = if lingering {
        "minecraft:lingering_potion"
    } else {
        "minecraft:splash_potion"
    };
    admit_potion(game, lp, id, lingering, ItemStack::new(item, 1), None, None)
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

    let splash_only =
        std::collections::BTreeMap::from([("minecraft:splash_potion".to_owned(), mark())]);
    let (table, unknown) = EntityRendererTable::resolve(
        &splash_only,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| ["minecraft:splash_potion", "minecraft:lingering_potion"].contains(&id),
    );
    assert!(table.potion(false).is_some());
    assert!(table.potion(true).is_none());
    assert_eq!(unknown, Vec::<String>::new());
}

/// Runs `check` on a client game with prepared resources, both potion renderers and a potion
/// render-state modifier registered, resolved as the first load does. In a fresh child process
/// running only `test`: the registrations are kept once per process.
fn in_scene(
    test: &str,
    check: impl FnOnce(
        &mut crate::game::ClientGame<'_>,
        &mut crate::game::ClientTurn,
        &Arc<Mutex<Heard>>,
        &Flaky,
    ),
) {
    if super::native_entity_refs::tests::run_fresh_cases(
        &format!("game::native_potion_renderers_tests::{test}"),
        "SUNRISE_POTION_RENDERERS_CHILD",
        &["scene"],
    ) {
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
            event.renderers.register(
                "minecraft:lingering_potion".into(),
                Arc::new(Potion(self.0.clone())),
            );
        }
        fn register_render_state_modifiers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterRenderStateModifiersEvent<'_>,
        ) {
            for id in ["minecraft:splash_potion", "minecraft:lingering_potion"] {
                event
                    .modifiers
                    .register(
                        LayerTarget::Entity(id.into()),
                        Arc::new(CountMod(self.0.clone())),
                    )
                    .unwrap();
            }
        }
    }
    struct RefuseScene {
        flaky: Arc<Flaky>,
        heard: Arc<Mutex<Heard>>,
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
                .register("minecraft:splash_potion".into(), self.flaky.clone());
        }
        fn register_render_state_modifiers(
            &self,
            _: &RegistrationContext,
            event: &mut RegisterRenderStateModifiersEvent<'_>,
        ) {
            event
                .modifiers
                .register(
                    LayerTarget::Entity("minecraft:splash_potion".into()),
                    Arc::new(CountMod(self.heard.clone())),
                )
                .unwrap();
        }
    }
    if test.starts_with("a_failed") {
        let mods = vec![mod_api::ModEntry::new(
            "scene",
            Box::new(RefuseScene {
                flaky: flaky.clone(),
                heard: heard.clone(),
            }),
        )]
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
        crate::game::client_side::mods_client::register_render_state_modifiers(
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
fn a_registered_potion_draws_its_renderer_in_place_of_the_item() {
    in_scene(
        "a_registered_potion_draws_its_renderer_in_place_of_the_item",
        |game, lp, heard, _| {
            for (id, lingering) in [(91u32, false), (94, true)] {
                let drawn = potion_frame(game, lp, id, lingering);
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
                assert_eq!(state.id, id);
                assert_eq!(state.partial, ALPHA);
                assert_eq!(state.age, AGE as f32 + ALPHA);
                assert_eq!(state.living(), None);
                let potion = state.potion().expect("the potion payload");
                let stack = potion.stack.as_ref().expect("the stack it flies as");
                assert_eq!(stack.count(), 1);
            }
            // A custom thrown item override is what the payload carries and the fallback draws.
            let custom = ItemStack::new("minecraft:diamond", 2);
            let drawn = admit_potion(
                game,
                lp,
                95,
                false,
                ItemStack::new("minecraft:splash_potion", 1),
                Some(custom),
                None,
            );
            assert_eq!(drawn.len(), 4);
            let state = heard.lock().unwrap().state.take().unwrap();
            assert_eq!(state.potion().unwrap().stack.as_ref().unwrap().count(), 2);
            // Non-constant interpolation: position is the alpha midpoint of previous and current.
            let drawn = admit_potion(
                game,
                lp,
                96,
                false,
                ItemStack::new("minecraft:splash_potion", 1),
                None,
                Some(Vec3::new(FEET[0] - 2.0, FEET[1], FEET[2])),
            );
            assert_eq!(drawn.len(), 4);
            let state = heard.lock().unwrap().state.take().unwrap();
            assert_eq!(state.position, [FEET[0] - 1.0, FEET[1], FEET[2]]);
            let heard = heard.lock().unwrap();
            assert_eq!(heard.calls, 4);
            assert_eq!(heard.modifiers, 4, "the modifier ran once per frame");
        },
    );
}

/// With no renderer registered, a thrown potion's geometry matches the vanilla item draw at the
/// frame's light probe, and two frames of the same entity match byte for byte.
#[test]
#[ignore = "daily"]
fn an_unregistered_potion_is_byte_identical_to_the_vanilla_route() {
    if super::native_entity_refs::tests::run_fresh_cases(
        "game::native_potion_renderers_tests::an_unregistered_potion_is_byte_identical_to_the_vanilla_route",
        "SUNRISE_POTION_RENDERERS_PLAIN",
        &["plain"],
    ) {
        return;
    }
    super::native_entity_refs::tests::with_client_game(|game| {
        game.with_here(|game, lp| {
            game.resolve_entity_renderers(lp);
            for lingering in [false, true] {
                let first = potion_frame(game, lp, 92, lingering);
                assert!(!first.is_empty(), "its vanilla item");
                assert!(
                    first.iter().all(|v| above(v) < 2.0),
                    "near the entity: {first:?}"
                );
                let light = lp.common.lv.world.light(
                    FEET[0] as i32,
                    (FEET[1] + 0.2125).floor() as i32,
                    FEET[2] as i32,
                );
                let packed = vertex_light(light);
                assert!(
                    first.iter().all(|v| v.light == packed),
                    "light probe {packed:#x}"
                );
                let second = potion_frame(game, lp, 92, lingering);
                assert_eq!(
                    verts(&first),
                    verts(&second),
                    "two frames of the same potion match byte for byte"
                );
            }
        })
    });
}

/// A renderer returning `Err` falls back to the item for that frame only, runs the modifier at
/// most once, and stays active for later frames and after a resource reload.
#[test]
#[ignore = "daily"]
fn a_failed_splash_potion_renderer_falls_back_to_the_item_for_that_frame_only() {
    in_scene(
        "a_failed_splash_potion_renderer_falls_back_to_the_item_for_that_frame_only",
        |game, lp, heard, flaky| {
            let custom = ItemStack::new("minecraft:diamond", 2);
            let drawn = admit_potion(
                game,
                lp,
                93,
                false,
                ItemStack::new("minecraft:splash_potion", 1),
                Some(custom),
                None,
            );
            assert!(!drawn.is_empty(), "the failing frame: its own item");
            assert!(
                drawn.iter().all(|v| above(v) < 2.0),
                "the failing frame: no quad kept: {drawn:?}"
            );
            assert_eq!(flaky.calls(), 1);
            assert_eq!(heard.lock().unwrap().calls, 0);
            assert_eq!(heard.lock().unwrap().modifiers, 1);

            let drawn = potion_frame(game, lp, 93, false);
            assert_eq!(flaky.calls(), 2, "asked again on the next frame");
            assert_eq!(drawn.len(), 4, "one quad and no item: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));
            assert_eq!(heard.lock().unwrap().modifiers, 2);

            crate::game::client_side::model_baking_completed_tests::reload(game, lp);
            let drawn = potion_frame(game, lp, 93, false);
            assert_eq!(flaky.calls(), 3, "the reload resolved it again");
            assert_eq!(drawn.len(), 4, "one quad and no item: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));
            assert_eq!(heard.lock().unwrap().modifiers, 3);
        },
    );
}
