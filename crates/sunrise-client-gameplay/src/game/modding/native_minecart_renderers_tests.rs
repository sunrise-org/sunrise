//! `register_entity_renderers` for minecarts (#1296): a renderer registered for a minecart
//! entity type draws in place of the vanilla cart geometry and its display block, reading the
//! cart's hurt, display and fuse state; with no renderer the cart's geometry is unchanged; a
//! failing renderer falls back for that frame only.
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
use sunrise_gameplay_common::game::minecarts::{CartKind, Minecart};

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

/// What the cart renderer last read, and whether it was asked.
#[derive(Default)]
struct Heard {
    state: Option<EntityRenderState>,
}

/// Draws a quad 100 blocks up and records the frame it read.
struct Cart(Arc<Mutex<Heard>>);
impl EntityRenderer for Cart {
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

/// The camera, south of the cart and looking at it.
const CAMERA: glam::DVec3 = glam::DVec3::new(0.5, 64.0, -4.5);
const FEET: [f64; 3] = [0.5, 64.0, 0.5];
const ALPHA: f32 = 0.5;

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

/// The vertices one frame of minecarts draws for a single cart of `kind`.
fn cart_frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    kind: CartKind,
) -> Vec<Vertex> {
    lp.common.lv.bodies.clear();
    let at = Vec3::new(FEET[0], FEET[1], FEET[2]);
    let bounds = Aabb::new(
        Vec3::new(at.x - 0.49, at.y, at.z - 0.49),
        Vec3::new(at.x + 0.49, at.y + 0.7, at.z + 0.49),
    );
    let type_key = match kind {
        CartKind::Chest => vt::CHEST_MINECART,
        _ => vt::TNT_MINECART,
    };
    let key = game.admit_object_replica(lp, id, type_key, at, [0.0, 0.0], bounds);
    let mut cart = Minecart::new(kind, at);
    if kind == CartKind::Tnt {
        cart.fuse = 5;
        cart.hurt_time = 3;
        cart.damage = 2.0;
        cart.hurt_dir = -1;
    }
    lp.common.lv.bodies.carts.insert(key, cart);
    let mut out = Vec::new();
    game.cart_geometry(lp, CAMERA, f64::from(ALPHA), &mut out, &[key]);
    out
}

#[test]
fn minecart_registrations_resolve_to_their_kind_slots() {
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
    let ids = [
        "minecraft:minecart",
        "minecraft:chest_minecart",
        "minecraft:hopper_minecart",
        "minecraft:furnace_minecart",
        "minecraft:tnt_minecart",
        "minecraft:command_block_minecart",
        "minecraft:spawner_minecart",
    ];
    let registered = ids
        .iter()
        .map(|id| {
            (
                (*id).to_owned(),
                RegisteredEntityRenderer::new(Arc::new(Mark), None),
            )
        })
        .collect();
    let (table, unknown) = EntityRendererTable::resolve(
        &registered,
        &[],
        &Default::default(),
        &sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap(),
        |id| ids.contains(&id),
    );
    assert!(table.minecart(CartKind::Rideable).is_some());
    assert!(table.minecart(CartKind::Chest).is_some());
    assert!(table.minecart(CartKind::Hopper).is_some());
    assert!(table.minecart(CartKind::Furnace).is_some());
    assert!(table.minecart(CartKind::Tnt).is_some());
    assert!(table.minecart(CartKind::CommandBlock).is_some());
    assert!(table.minecart(CartKind::Spawner).is_some());
    assert_eq!(unknown, Vec::<String>::new());
}

/// Runs `check` on a client game with prepared resources and the scene's cart renderer, resolved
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
    if std::env::var_os("SUNRISE_MINECART_RENDERERS_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("game::native_minecart_renderers_tests::{test}"),
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_MINECART_RENDERERS_CHILD", "1")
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
            for id in ["minecraft:tnt_minecart", "minecraft:chest_minecart"] {
                event
                    .renderers
                    .register(id.into(), Arc::new(Cart(self.0.clone())));
            }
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
                .register("minecraft:tnt_minecart".into(), self.0.clone());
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
fn a_registered_minecart_draws_its_renderer_in_place_of_the_cart() {
    in_scene(
        "a_registered_minecart_draws_its_renderer_in_place_of_the_cart",
        |game, lp, heard, _| {
            let drawn = cart_frame(game, lp, 91, CartKind::Tnt);
            assert_eq!(drawn.len(), 4, "one quad and no cart: {drawn:?}");
            assert!(drawn.iter().all(|v| (100.0..=101.0).contains(&above(v))));
            let state = heard
                .lock()
                .unwrap()
                .state
                .take()
                .expect("the renderer was asked");
            assert_eq!(state.id, 91);
            assert_eq!(state.partial, ALPHA);
            assert_eq!(state.age, ALPHA);
            assert_eq!(state.living, None);
            let minecart = state.minecart.expect("a minecart frame");
            assert_eq!(minecart.hurt, 3.0 - ALPHA);
            assert_eq!(minecart.damage, (2.0 - ALPHA).max(0.0));
            assert_eq!(minecart.hurt_dir, -1);
            assert!(minecart.display_block.is_some(), "the TNT display block");
            assert_eq!(minecart.fuse, Some(5.0 - ALPHA + 1.0));
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_registered_chest_minecart_reads_its_display_block() {
    in_scene(
        "a_registered_chest_minecart_reads_its_display_block",
        |game, lp, heard, _| {
            let drawn = cart_frame(game, lp, 92, CartKind::Chest);
            assert_eq!(drawn.len(), 4, "one quad and no cart: {drawn:?}");
            let state = heard
                .lock()
                .unwrap()
                .state
                .take()
                .expect("the renderer was asked");
            let minecart = state.minecart.expect("a minecart frame");
            assert!(minecart.display_block.is_some(), "the chest display block");
            assert_eq!(minecart.fuse, None);
        },
    );
}

/// With no renderer registered, a minecart's geometry is byte-identical to the family's own
/// route, and two frames of the same cart match.
#[test]
#[ignore = "daily"]
fn an_unregistered_minecart_is_byte_identical_to_the_vanilla_route() {
    if std::env::var_os("SUNRISE_MINECART_RENDERERS_PLAIN").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "game::native_minecart_renderers_tests::an_unregistered_minecart_is_byte_identical_to_the_vanilla_route",
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_MINECART_RENDERERS_PLAIN", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    super::native_entity_refs::tests::with_client_game(|game| {
        game.with_here(|game, lp| {
            game.resolve_entity_renderers(lp);
            let first = cart_frame(game, lp, 93, CartKind::Tnt);
            assert!(!first.is_empty(), "its vanilla cart");
            assert!(
                first.iter().all(|v| above(v) < 2.0),
                "near the entity: {first:?}"
            );
            let second = cart_frame(game, lp, 93, CartKind::Tnt);
            assert_eq!(
                verts(&first),
                verts(&second),
                "two frames of the same cart match byte for byte"
            );
        })
    });
}

/// A renderer returning `Err` falls back to the cart for that frame only and stays active for
/// later frames.
#[test]
#[ignore = "daily"]
fn a_failed_minecart_renderer_falls_back_to_the_cart_for_that_frame_only() {
    in_scene(
        "a_failed_minecart_renderer_falls_back_to_the_cart_for_that_frame_only",
        |game, lp, _, flaky| {
            let drawn = cart_frame(game, lp, 94, CartKind::Tnt);
            assert!(!drawn.is_empty(), "the failing frame: its own cart");
            assert!(
                drawn.iter().all(|v| above(v) < 2.0),
                "the failing frame: no quad kept: {drawn:?}"
            );
            assert_eq!(flaky.calls(), 1);

            let drawn = cart_frame(game, lp, 94, CartKind::Tnt);
            assert_eq!(flaky.calls(), 2, "asked again on the next frame");
            assert_eq!(drawn.len(), 4, "one quad and no cart: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));
        },
    );
}
