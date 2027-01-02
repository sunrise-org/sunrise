//! `register_entity_renderers` for minecarts (#1296): distinct per-kind renderers draw in place of the cart and its display block, read the payload, and fall back to stock geometry on an error.
//! The stock route is compared with an independent baseline, and render-state modifiers run once per applicable cart on success, failure and modifier-only frames.
use super::native_entity_renderers::{EntityRendererTable, RegisteredEntityRenderer};
use crate::game::native_entity_refs::tests::{run_fresh_cases, with_game_role_client};
use mod_api::__private::entity_types as vt;
use mod_api::{
    BlockEntityDrawContext, ClientHost, EntityRef, EntityRenderState, EntityRenderStateModifier,
    EntityRenderer, Hooks, LayerTarget, RegisterEntityRenderersEvent,
    RegisterRenderStateModifiersEvent, RegistrationContext,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use sunrise_client::mesher::Vertex;
use sunrise_core::geometry::Vec3;
use sunrise_core::mth;
use sunrise_core::nbt::Tag;
use sunrise_gameplay_common::game::api_values::TryIntoApi as _;
use sunrise_gameplay_common::game::execution_role::ExecutionRole;
use sunrise_gameplay_common::game::minecarts::{
    CartKind, Minecart, MinecartRailGameExt as _, display_offset,
};
use sunrise_level::chunk::Chunk;

const KINDS: [CartKind; 7] = [
    CartKind::Rideable,
    CartKind::Chest,
    CartKind::Hopper,
    CartKind::Furnace,
    CartKind::Tnt,
    CartKind::CommandBlock,
    CartKind::Spawner,
];
const CAMERA: glam::DVec3 = glam::DVec3::new(0.5, 64.0, -4.5);
const FEET: [f64; 3] = [0.5, 64.0, 0.5];
const ALPHA: f32 = 0.5;
const SCENE_FLAG: &str = "SUNRISE_MINECART_RENDERERS_CASE";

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

fn cart_type_key(kind: CartKind) -> mod_api::EntityTypeKey {
    match kind {
        CartKind::Rideable => vt::MINECART,
        CartKind::Chest => vt::CHEST_MINECART,
        CartKind::Hopper => vt::HOPPER_MINECART,
        CartKind::Furnace => vt::FURNACE_MINECART,
        CartKind::Tnt => vt::TNT_MINECART,
        CartKind::CommandBlock => vt::COMMAND_BLOCK_MINECART,
        CartKind::Spawner => vt::SPAWNER_MINECART,
    }
}

fn above(v: &Vertex) -> f32 {
    v.pos[1] - (FEET[1] - CAMERA.y) as f32
}

fn verts(out: &[Vertex]) -> Vec<([f32; 3], [f32; 2], u32, u32, u32, [i8; 4], [f32; 2])> {
    out.iter()
        .map(|v| (v.pos, v.uv, v.layer, v.color, v.light, v.normal, v.glint_uv))
        .collect()
}

fn cart_frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    kind: CartKind,
    configure: impl FnOnce(&mut Minecart),
) -> Vec<Vertex> {
    lp.common.lv.bodies.clear();
    let at = Vec3::new(FEET[0], FEET[1], FEET[2]);
    let mut cart = Minecart::new(kind, at);
    configure(&mut cart);
    let key = game.admit_object_replica(
        lp,
        id,
        cart_type_key(kind),
        at,
        [0.0, 0.0],
        cart.bounds_at(at),
    );
    lp.common.lv.bodies.carts.insert(key, cart);
    let mut out = Vec::new();
    game.cart_geometry(lp, CAMERA, f64::from(ALPHA), &mut out, &[key]);
    out
}

fn hear(heard: &Arc<Mutex<Vec<(CartKind, EntityRenderState)>>>) -> (CartKind, EntityRenderState) {
    heard.lock().unwrap().pop().expect("the renderer was asked")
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
    let catalog = sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap();
    for kind in KINDS {
        let only = std::collections::BTreeMap::from([(
            kind.id().to_owned(),
            RegisteredEntityRenderer::new(Arc::new(Mark), None),
        )]);
        let (table, unknown) =
            EntityRendererTable::resolve(&only, &[], &Default::default(), &catalog, |id| {
                KINDS.iter().any(|kind| kind.id() == id)
            });
        assert!(
            table.minecart(kind).is_some(),
            "{kind:?} resolves to its slot"
        );
        for other in KINDS {
            if other != kind {
                assert!(
                    table.minecart(other).is_none(),
                    "{other:?} stays empty for {kind:?}"
                );
            }
        }
        assert!(unknown.is_empty());
    }
    let expected: Vec<Arc<dyn EntityRenderer>> = KINDS
        .iter()
        .map(|_| Arc::new(Mark) as Arc<dyn EntityRenderer>)
        .collect();
    let all = KINDS
        .iter()
        .zip(&expected)
        .map(|(kind, renderer)| {
            (
                kind.id().to_owned(),
                RegisteredEntityRenderer::new(renderer.clone(), None),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let (table, unknown) =
        EntityRendererTable::resolve(&all, &[], &Default::default(), &catalog, |id| {
            KINDS.iter().any(|kind| kind.id() == id)
        });
    for (kind, renderer) in KINDS.iter().zip(&expected) {
        assert!(Arc::ptr_eq(
            &table.minecart(*kind).unwrap().renderer,
            renderer
        ));
    }
    assert!(unknown.is_empty());
}

struct KindRenderer {
    kind: CartKind,
    height: f32,
    heard: Arc<Mutex<Vec<(CartKind, EntityRenderState)>>>,
}

impl EntityRenderer for KindRenderer {
    fn submit(
        &self,
        entity: &EntityRenderState,
        draw: &mut dyn BlockEntityDrawContext,
    ) -> Result<(), String> {
        self.heard.lock().unwrap().push((self.kind, entity.clone()));
        raised_quad(draw, self.height);
        Ok(())
    }
}

struct AllKinds(Arc<Mutex<Vec<(CartKind, EntityRenderState)>>>);

#[mod_api::__subscriptions]
impl Hooks for AllKinds {
    fn register_entity_renderers(
        &self,
        _: &RegistrationContext,
        event: &mut RegisterEntityRenderersEvent<'_>,
    ) {
        for (slot, kind) in KINDS.into_iter().enumerate() {
            event.renderers.register(
                kind.id().into(),
                Arc::new(KindRenderer {
                    kind,
                    height: 100.0 + slot as f32 * 10.0,
                    heard: self.0.clone(),
                }),
            );
        }
    }
}

#[test]
#[ignore = "daily"]
fn minecart_renderers_draw_distinct_kinds_and_read_payloads() {
    const NAME: &str = "game::native_minecart_renderers_tests::minecart_renderers_draw_distinct_kinds_and_read_payloads";
    if run_fresh_cases(NAME, SCENE_FLAG, &["scene"]) {
        return;
    }
    let root = crate::prepared_test_root::prepared_root(&[]);
    let heard = Arc::new(Mutex::new(Vec::new()));
    let mods = vec![mod_api::ModEntry::new(
        "scene",
        Box::new(AllKinds(heard.clone())),
    )]
    .into();
    mod_platform::testing::with_mods(mods, || {
        crate::game::client_side::mods_client::register_entity_renderers(ExecutionRole::Client);
        with_game_role_client(root, ExecutionRole::Client, |game| {
            game.with_here(|game, lp| {
                game.resolve_entity_renderers(lp);
                for (slot, kind) in KINDS.into_iter().enumerate() {
                    let drawn = cart_frame(game, lp, 100 + slot as u32, kind, |_| {});
                    let height = 100.0 + slot as f32 * 10.0;
                    assert_eq!(drawn.len(), 4, "{kind:?} draws its own quad: {drawn:?}");
                    assert!(
                        drawn
                            .iter()
                            .all(|v| (height..=height + 1.0).contains(&above(v)))
                    );
                    let (heard_kind, _) = hear(&heard);
                    assert_eq!(heard_kind, kind, "the type's own renderer was asked");
                }

                let drawn = cart_frame(game, lp, 91, CartKind::Tnt, |cart| {
                    cart.fuse = 4;
                    cart.tick_count = 7;
                    cart.hurt_time = 3;
                    cart.damage = 2.0;
                    cart.hurt_dir = -1;
                });
                assert_eq!(drawn.len(), 4);
                assert!(drawn.iter().all(|v| (140.0..=141.0).contains(&above(v))));
                assert!(
                    drawn.iter().all(|v| v.layer != 5),
                    "no stock white flash on the renderer quad"
                );
                let (_, state) = hear(&heard);
                assert_eq!(state.id, 91);
                assert_eq!(state.partial, ALPHA);
                assert_eq!(state.age, 7.0 + ALPHA);
                assert_eq!(state.position, FEET);
                assert_eq!(state.yaw, 0.0);
                assert_eq!(state.pitch, 0.0);
                assert!(state.living().is_none());
                let minecart = state.minecart().expect("minecart payload");
                assert_eq!(minecart.hurt, 3.0 - ALPHA);
                assert_eq!(minecart.damage, (2.0 - ALPHA).max(0.0));
                assert_eq!(minecart.hurt_dir, -1);
                let tnt = game.block_state_id("minecraft:tnt").unwrap();
                assert_eq!(minecart.display_block, Some(tnt.try_into_api().unwrap()));
                assert_eq!(minecart.display_offset, 6);
                assert_eq!(minecart.fuse, Some(4.0 - ALPHA + 1.0));
                assert_eq!(minecart.pos_on_rail, None);
                assert_eq!(minecart.front, None);
                assert_eq!(minecart.back, None);
                assert!(!minecart.is_new_render);

                let drawn = cart_frame(game, lp, 92, CartKind::Chest, |cart| {
                    cart.custom_display =
                        Some(Tag::compound([("id", Tag::String("minecraft:tnt".into()))]));
                    cart.custom_offset = Some(24);
                });
                assert_eq!(drawn.len(), 4);
                assert!(drawn.iter().all(|v| (110.0..=111.0).contains(&above(v))));
                let (_, state) = hear(&heard);
                let minecart = state.minecart().expect("chest payload");
                assert_eq!(minecart.display_block, Some(tnt.try_into_api().unwrap()));
                assert_eq!(minecart.display_offset, 24);
                assert_eq!(minecart.fuse, None);

                let drawn = cart_frame(game, lp, 93, CartKind::Furnace, |cart| {
                    cart.fuel = 20;
                });
                assert_eq!(drawn.len(), 4);
                assert!(drawn.iter().all(|v| (130.0..=131.0).contains(&above(v))));
                let (_, state) = hear(&heard);
                let minecart = state.minecart().expect("furnace payload");
                let lit = game
                    .block_state_id("minecraft:furnace[facing=north,lit=true]")
                    .unwrap();
                assert_eq!(minecart.display_block, Some(lit.try_into_api().unwrap()));
                assert_eq!(minecart.fuse, None);
            })
        });
    });
}

#[test]
#[ignore = "daily"]
fn a_minecart_on_a_sloped_rail_reads_plain_base_and_rail_data() {
    const NAME: &str = "game::native_minecart_renderers_tests::a_minecart_on_a_sloped_rail_reads_plain_base_and_rail_data";
    if run_fresh_cases(NAME, SCENE_FLAG, &["scene"]) {
        return;
    }
    let root = crate::prepared_test_root::prepared_root(&[]);
    let heard = Arc::new(Mutex::new(Vec::new()));
    let mods = vec![mod_api::ModEntry::new(
        "scene",
        Box::new(AllKinds(heard.clone())),
    )]
    .into();
    mod_platform::testing::with_mods(mods, || {
        crate::game::client_side::mods_client::register_entity_renderers(ExecutionRole::Client);
        with_game_role_client(root, ExecutionRole::Client, |game| {
            game.with_here(|game, lp| {
                lp.common
                    .lv
                    .world
                    .chunks
                    .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
                let rail = game
                    .block_state_id("minecraft:rail[shape=ascending_east]")
                    .unwrap();
                lp.common.lv.world.set(0, 64, 0, rail).unwrap();
                game.resolve_entity_renderers(lp);
                let drawn = cart_frame(game, lp, 95, CartKind::Rideable, |_| {});
                assert_eq!(drawn.len(), 4);
                assert!(drawn.iter().all(|v| (100.0..=101.0).contains(&above(v))));
                let (king, state) = hear(&heard);
                assert_eq!(king, CartKind::Rideable);
                assert_eq!(state.position, FEET);
                assert_eq!(state.yaw, 0.0);
                assert_eq!(state.pitch, 0.0);
                let minecart = state.minecart().expect("minecart payload");
                assert!(!minecart.is_new_render);
                let pos = minecart.pos_on_rail.expect("pos_on_rail");
                assert_eq!(pos[0], 0.5);
                assert_eq!(pos[2], 0.5);
                assert!((pos[1] - 64.5625).abs() < 1e-4);
                let front = minecart.front.expect("front");
                let back = minecart.back.expect("back");
                assert!(front[0] > back[0]);
                assert!(((front[1] + back[1]) / 2.0 - 64.5625).abs() < 1e-4);
            })
        });
    });
}

struct CountModifier {
    calls: Arc<AtomicU32>,
    saw_payload: Arc<AtomicBool>,
}

impl EntityRenderStateModifier for CountModifier {
    fn modify(&self, _: &dyn ClientHost, _: Option<EntityRef>, state: &mut EntityRenderState) {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if state.minecart().is_some() {
            self.saw_payload.store(true, Ordering::Relaxed);
        }
    }
}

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

struct FallbackScene {
    flaky: Arc<Flaky>,
    tnt_calls: Arc<AtomicU32>,
    chest_calls: Arc<AtomicU32>,
    saw_payload: Arc<AtomicBool>,
}

#[mod_api::__subscriptions]
impl Hooks for FallbackScene {
    fn register_entity_renderers(
        &self,
        _: &RegistrationContext,
        event: &mut RegisterEntityRenderersEvent<'_>,
    ) {
        event
            .renderers
            .register("minecraft:tnt_minecart".into(), self.flaky.clone());
    }

    fn register_render_state_modifiers(
        &self,
        _: &RegistrationContext,
        event: &mut RegisterRenderStateModifiersEvent<'_>,
    ) {
        for (id, calls) in [
            ("minecraft:tnt_minecart", self.tnt_calls.clone()),
            ("minecraft:chest_minecart", self.chest_calls.clone()),
        ] {
            event
                .modifiers
                .register(
                    LayerTarget::Entity(id.into()),
                    Arc::new(CountModifier {
                        calls,
                        saw_payload: self.saw_payload.clone(),
                    }),
                )
                .unwrap();
        }
    }
}

#[test]
#[ignore = "daily"]
fn minecart_modifiers_run_once_and_failure_falls_back_for_that_frame() {
    const NAME: &str = "game::native_minecart_renderers_tests::minecart_modifiers_run_once_and_failure_falls_back_for_that_frame";
    if run_fresh_cases(NAME, SCENE_FLAG, &["scene"]) {
        return;
    }
    let root = crate::prepared_test_root::prepared_root(&[]);
    let flaky = Arc::new(Flaky {
        calls: AtomicU32::new(0),
    });
    let tnt_calls = Arc::new(AtomicU32::new(0));
    let chest_calls = Arc::new(AtomicU32::new(0));
    let saw_payload = Arc::new(AtomicBool::new(false));
    let mods = vec![mod_api::ModEntry::new(
        "scene",
        Box::new(FallbackScene {
            flaky: flaky.clone(),
            tnt_calls: tnt_calls.clone(),
            chest_calls: chest_calls.clone(),
            saw_payload: saw_payload.clone(),
        }),
    )]
    .into();
    mod_platform::testing::with_mods(mods, || {
        crate::game::client_side::mods_client::register_entity_renderers(ExecutionRole::Client);
        crate::game::client_side::mods_client::register_render_state_modifiers(
            ExecutionRole::Client,
        );
        with_game_role_client(root, ExecutionRole::Client, |game| {
            game.with_here(|game, lp| {
                game.resolve_entity_renderers(lp);
                let drawn = cart_frame(game, lp, 94, CartKind::Tnt, |_| {});
                assert!(!drawn.is_empty(), "the failing frame draws the stock cart");
                assert!(
                    drawn.iter().all(|v| above(v) < 2.0),
                    "no renderer quad kept: {drawn:?}"
                );
                assert_eq!(flaky.calls(), 1);
                assert_eq!(
                    tnt_calls.load(Ordering::Relaxed),
                    1,
                    "modifier once on failure"
                );
                assert!(saw_payload.load(Ordering::Relaxed));

                let drawn = cart_frame(game, lp, 94, CartKind::Tnt, |_| {});
                assert_eq!(flaky.calls(), 2, "asked again on the next frame");
                assert_eq!(
                    tnt_calls.load(Ordering::Relaxed),
                    2,
                    "modifier once on success"
                );
                assert_eq!(drawn.len(), 4, "one quad and no cart: {drawn:?}");
                assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));

                let drawn = cart_frame(game, lp, 95, CartKind::Chest, |_| {});
                assert!(
                    !drawn.is_empty(),
                    "a modifier-only chest draws stock geometry"
                );
                assert_eq!(
                    chest_calls.load(Ordering::Relaxed),
                    1,
                    "modifier once without a renderer"
                );
                assert!(saw_payload.load(Ordering::Relaxed));
            })
        });
    });
}

fn expected_stock_tnt(
    game: &crate::game::ClientGame<'_>,
    lp: &crate::game::ClientTurn,
    cart: &Minecart,
    id: u32,
) -> Vec<Vertex> {
    let a = ALPHA;
    let yaw = 0.0f32;
    let pitch = 0.0f32;
    let seed = i64::from(id).wrapping_mul(493_286_711);
    let seed = seed
        .wrapping_mul(seed)
        .wrapping_mul(4_392_167_121)
        .wrapping_add(seed.wrapping_mul(98_761));
    let jitter = |shift: i64| (((seed >> shift & 7) as f32 + 0.5) / 8.0 - 0.5) * 0.004;
    let p = glam::DVec3::new(FEET[0], FEET[1], FEET[2]) - CAMERA;
    let jittered = p.as_vec3() + glam::Vec3::new(jitter(16), jitter(20), jitter(24));
    let matrix = if game.minecart_improvements() {
        glam::Mat4::from_translation(jittered)
            * glam::Mat4::from_rotation_y(yaw * mth::DEG_TO_RAD)
            * glam::Mat4::from_rotation_z(-pitch * mth::DEG_TO_RAD)
            * glam::Mat4::from_translation(glam::Vec3::new(0.0, 0.375, 0.0))
    } else {
        glam::Mat4::from_translation(jittered + glam::Vec3::new(0.0, 0.375, 0.0))
            * glam::Mat4::from_rotation_y((180.0 - yaw) * mth::DEG_TO_RAD)
            * glam::Mat4::from_rotation_z(-pitch * mth::DEG_TO_RAD)
    };
    let light = lp.common.lv.world.light(
        FEET[0].floor() as i32,
        (FEET[1] + 0.595).floor() as i32,
        FEET[2].floor() as i32,
    );
    let packed = (u32::from(light >> 4) * 16) | ((u32::from(light & 15) * 16) << 8);
    let state = game.block_state_id("minecraft:tnt").unwrap();
    let display = matrix
        * glam::Mat4::from_scale(glam::Vec3::splat(0.75))
        * glam::Mat4::from_translation(glam::Vec3::new(
            -0.5,
            (display_offset(cart) as f32 - 8.0) / 16.0,
            0.5,
        ))
        * glam::Mat4::from_rotation_y(90.0 * mth::DEG_TO_RAD);
    let fuse = cart.fuse as f32 - a + 1.0;
    let swell = if fuse < 10.0 {
        let g = (1.0 - fuse / 10.0).clamp(0.0, 1.0);
        1.0 + g * g * g * g * 0.3
    } else {
        1.0
    };
    let m = display
        * glam::Mat4::from_translation(glam::Vec3::splat(0.5))
        * glam::Mat4::from_scale(glam::Vec3::splat(swell))
        * glam::Mat4::from_translation(glam::Vec3::splat(-0.5));
    let mut expected = Vec::new();
    let start = expected.len();
    game.block_model_vertices(state, 0, m, packed, false, &mut expected);
    if cart.kind == CartKind::Tnt && cart.fuse > -1 && (cart.fuse / 5) % 2 == 0 {
        for v in &mut expected[start..] {
            v.layer = 5;
        }
    }
    let model = game
        .client
        .cart_models
        .models
        .get(&cart.kind)
        .expect("the TNT cart model");
    let sprite = game
        .client
        .gui
        .atlas
        .sprites
        .get("entity/minecart/minecart")
        .expect("the minecart sprite");
    let uv = [sprite.u0, sprite.v0, sprite.u1, sprite.v1];
    let m = matrix * glam::Mat4::from_scale(glam::Vec3::new(-1.0, -1.0, 1.0));
    let poses = sunrise_sim::mobs::anim::Poses::new(model);
    sunrise_client::mobs::render::draw(model, m, &poses, uv, 0xFFFF_FFFF, packed, 0, &mut expected);
    expected
}

#[test]
#[ignore = "daily"]
fn an_unregistered_tnt_minecart_matches_the_independent_stock_geometry() {
    const NAME: &str = "game::native_minecart_renderers_tests::an_unregistered_tnt_minecart_matches_the_independent_stock_geometry";
    if run_fresh_cases(NAME, SCENE_FLAG, &["scene"]) {
        return;
    }
    let root = crate::prepared_test_root::prepared_root(&[]);
    with_game_role_client(root, ExecutionRole::Client, |game| {
        game.with_here(|game, lp| {
            game.resolve_entity_renderers(lp);
            let mut cart = Minecart::new(CartKind::Tnt, Vec3::new(FEET[0], FEET[1], FEET[2]));
            cart.fuse = 4;
            let first = cart_frame(game, lp, 96, CartKind::Tnt, |c| c.fuse = 4);
            assert!(!first.is_empty(), "its stock cart and display block");
            assert!(
                first.iter().all(|v| above(v) < 2.0),
                "near the entity: {first:?}"
            );
            assert!(
                first.iter().any(|v| v.layer == 5),
                "the primed TNT display flashes white"
            );
            assert_eq!(
                verts(&first),
                verts(&expected_stock_tnt(game, lp, &cart, 96)),
                "matches the independent stock baseline"
            );
            let second = cart_frame(game, lp, 96, CartKind::Tnt, |c| c.fuse = 4);
            assert_eq!(
                verts(&first),
                verts(&second),
                "two frames match byte for byte"
            );
        })
    });
}
