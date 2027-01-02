//! `register_entity_renderers` for hurting projectiles (#1296): a renderer registered for
//! `minecraft:fireball`, `minecraft:small_fireball`, `minecraft:wither_skull`,
//! `minecraft:wind_charge`, `minecraft:breeze_wind_charge` or `minecraft:shulker_bullet`
//! draws in place of the vanilla model, item or sprite; with no renderer the stock draw is
//! unchanged; a refused draw falls back to the stock draw for that frame only.
use super::native_entity_renderers::{EntityRendererTable, RegisteredEntityRenderer};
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
use sunrise_gameplay_common::game::api_values::TryIntoApi;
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

/// What the projectile renderer last read, and which tagged renderer was asked.
#[derive(Default)]
struct Heard {
    seen: Vec<(u32, EntityRenderState)>,
}

impl Heard {
    fn take_last(&mut self) -> (u32, EntityRenderState) {
        self.seen.pop().expect("the renderer was asked")
    }
}

/// Draws a quad at `100 * tag` blocks up, tagging the renderer that ran.
struct Tagged {
    tag: u32,
    heard: Arc<Mutex<Heard>>,
}
impl EntityRenderer for Tagged {
    fn submit(
        &self,
        entity: &EntityRenderState,
        draw: &mut dyn BlockEntityDrawContext,
    ) -> Result<(), String> {
        self.heard
            .lock()
            .unwrap()
            .seen
            .push((self.tag, entity.clone()));
        raised_quad(draw, 100.0 * self.tag as f32);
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

/// The camera, north of the projectile and looking at it.
const CAMERA: glam::DVec3 = glam::DVec3::new(0.5, 64.0, -4.5);
/// The projectile's feet.
const FEET: [f64; 3] = [0.5, 64.0, 0.5];
/// The frame's partial tick.
const ALPHA: f64 = 0.5;

/// The six hurting projectile ids and the distinct renderer tag each is registered with.
const TYPES: [(&str, u32); 6] = [
    ("minecraft:fireball", 1),
    ("minecraft:small_fireball", 2),
    ("minecraft:wither_skull", 3),
    ("minecraft:wind_charge", 4),
    ("minecraft:breeze_wind_charge", 5),
    ("minecraft:shulker_bullet", 6),
];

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

fn projectile(kind: ProjectileKind, yaw: f32, pitch: f32, age: u32) -> Projectile {
    let at = Vec3::new(FEET[0], FEET[1], FEET[2]);
    let mut p = Projectile::new(kind, at, None);
    p.yaw = yaw;
    p.pitch = pitch;
    p.age = age;
    p
}

/// Admits the replica under wire `id` with `p` as its body, its current rotation and the
/// previous tick's rotation `old_rotation`, as the tick path leaves them.
fn admit_projectile(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    p: Projectile,
    old_rotation: [f32; 2],
) -> sunrise_sim::store::key::EntityKey {
    let at = Vec3::new(FEET[0], FEET[1], FEET[2]);
    let bounds = p.bounds_at(at);
    let kind = p.kind.type_key();
    let key = game.admit_object_replica(lp, id, kind, at, [p.yaw, p.pitch], bounds);
    {
        let pose = game
            .client
            .replicas
            .live_pose_mut(key)
            .expect("projectile live pose");
        pose.old_pos = at;
        pose.old_yaw = old_rotation[0];
        pose.old_pitch = old_rotation[1];
    }
    lp.common.lv.bodies.projectiles.insert(key, p);
    key
}

/// The vertices one frame of projectiles draws for a single entity.
fn projectile_frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    p: Projectile,
) -> Vec<Vertex> {
    let old_rotation = [p.yaw, p.pitch];
    projectile_frame_from(game, lp, id, p, old_rotation)
}

fn projectile_frame_from(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
    id: u32,
    p: Projectile,
    old_rotation: [f32; 2],
) -> Vec<Vertex> {
    lp.common.lv.bodies.clear();
    let key = admit_projectile(game, lp, id, p, old_rotation);
    let mut out = Vec::new();
    game.projectile_geometry(
        lp,
        CAMERA,
        ALPHA,
        std::iter::once((
            key,
            lp.common
                .lv
                .bodies
                .projectiles
                .get(key)
                .expect("projectile"),
            FEET,
        )),
        &mut out,
    );
    out
}

#[test]
fn hurting_projectile_registrations_resolve_to_distinct_slots() {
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
    let marks: Vec<Arc<dyn EntityRenderer>> = TYPES
        .iter()
        .map(|_| Arc::new(Mark) as Arc<dyn EntityRenderer>)
        .collect();
    let mut registered = std::collections::BTreeMap::new();
    for ((id, _), mark) in TYPES.iter().zip(&marks) {
        registered.insert(
            (*id).to_owned(),
            RegisteredEntityRenderer::new(mark.clone(), None),
        );
    }
    let catalog = sunrise_gameplay_common::game::general::GeneralTypeCatalog::freeze(&[]).unwrap();
    let (table, unknown) =
        EntityRendererTable::resolve(&registered, &[], &Default::default(), &catalog, |id| {
            TYPES.iter().any(|(known, _)| *known == id)
                || [
                    "minecraft:arrow",
                    "minecraft:dragon_fireball",
                    "minecraft:llama_spit",
                ]
                .contains(&id)
        });
    for (i, (id, _)) in TYPES.iter().enumerate() {
        let resolved = table.hurting_projectile(id).expect(id);
        assert!(
            Arc::ptr_eq(&resolved.renderer, &marks[i]),
            "{id} resolved to its distinct renderer"
        );
    }
    for unrouted in [
        "minecraft:arrow",
        "minecraft:fireball_extra",
        "minecraft:dragon_fireball",
        "minecraft:llama_spit",
    ] {
        assert!(table.hurting_projectile(unrouted).is_none(), "{unrouted}");
    }
    assert_eq!(unknown, Vec::<String>::new());

    let (table, unknown) = EntityRendererTable::resolve(
        &Default::default(),
        &[],
        &Default::default(),
        &catalog,
        |id| TYPES.iter().any(|(known, _)| *known == id),
    );
    for (id, _) in TYPES {
        assert!(table.hurting_projectile(id).is_none(), "{id}");
    }
    assert_eq!(unknown, Vec::<String>::new());
}

/// Runs `check` on a client game with prepared resources and the scene's renderer, resolved as
/// the first load does. In a child process running only `test`: registrations are kept once per
/// process.
fn in_scene(
    test: &str,
    check: impl FnOnce(
        &mut crate::game::ClientGame<'_>,
        &mut crate::game::ClientTurn,
        &Arc<Mutex<Heard>>,
        &Flaky,
    ),
) {
    let child = std::env::var_os("SUNRISE_HURTING_PROJECTILE_RENDERERS_CHILD");
    if child.is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("game::native_hurting_projectile_renderers_tests::{test}"),
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_HURTING_PROJECTILE_RENDERERS_CHILD", "1")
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
            for (id, tag) in TYPES {
                event.renderers.register(
                    id.into(),
                    Arc::new(Tagged {
                        tag,
                        heard: self.0.clone(),
                    }),
                );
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
                .register("minecraft:fireball".into(), self.0.clone());
        }
    }
    let mods = if test.starts_with("a_failed") || test.starts_with("an_unregistered") {
        Vec::new()
    } else if test.starts_with("a_refused") {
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
        if !test.starts_with("a_failed") && !test.starts_with("an_unregistered") {
            crate::game::client_side::mods_client::register_entity_renderers(
                sunrise_gameplay_common::game::execution_role::ExecutionRole::Client,
            );
        }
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
fn a_registered_hurting_projectile_replaces_the_vanilla_draw() {
    in_scene(
        "a_registered_hurting_projectile_replaces_the_vanilla_draw",
        |game, lp, heard, _| {
            for (i, (id, tag)) in TYPES.iter().enumerate() {
                let kind = match *id {
                    "minecraft:fireball" => ProjectileKind::LargeFireball { power: 1 },
                    "minecraft:small_fireball" => ProjectileKind::SmallFireball,
                    "minecraft:wither_skull" => ProjectileKind::WitherSkull { dangerous: false },
                    "minecraft:wind_charge" => ProjectileKind::WindCharge,
                    "minecraft:breeze_wind_charge" => ProjectileKind::BreezeWindCharge,
                    _ => ProjectileKind::ShulkerBullet {
                        target: None,
                        dir: None,
                        steps: 0,
                        delta: [0.0; 3],
                    },
                };
                let drawn =
                    projectile_frame(game, lp, 110 + i as u32, projectile(kind, 0.0, 0.0, 6));
                assert_eq!(drawn.len(), 4, "{id}: only the renderer quad: {drawn:?}");
                let h = 100.0 * *tag as f32;
                assert!(
                    drawn.iter().all(|v| (h..=h + 1.0).contains(&above(v))),
                    "{id}: its own renderer drew: {drawn:?}"
                );
                let (seen_tag, state) = heard.lock().unwrap().take_last();
                assert_eq!(seen_tag, *tag, "{id}");
                assert_eq!(state.id, 110 + i as u32);
                assert_eq!(state.partial, 0.5);
                assert_eq!(state.age, 6.5);
                assert!(state.living().is_none());
                let payload = state.projectile().expect("projectile state");
                assert_eq!(payload.effect_color, None);
                assert!(!payload.critical);
                assert!(!payload.in_ground);
                assert_eq!(payload.shake, 0);
                assert!(!payload.dangerous);
                assert_eq!(payload.velocity, [0.0; 3]);
            }
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_dangerous_wither_skull_sets_its_flag_and_interpolates_angles() {
    in_scene(
        "a_dangerous_wither_skull_sets_its_flag_and_interpolates_angles",
        |game, lp, heard, _| {
            for (dangerous, id, tag) in [(true, 121, 3), (false, 122, 3)] {
                let p = projectile(ProjectileKind::WitherSkull { dangerous }, 50.0, 20.0, 8);
                let drawn = projectile_frame_from(game, lp, id, p, [10.0, 0.0]);
                assert_eq!(drawn.len(), 4, "renderer quad: {drawn:?}");
                assert!(drawn.iter().all(|v| (300.0..=301.0).contains(&above(v))));
                let (seen_tag, state) = heard.lock().unwrap().take_last();
                assert_eq!(seen_tag, tag);
                let payload = state.projectile().expect("projectile state");
                assert_eq!(payload.dangerous, dangerous);
                assert_eq!(state.yaw, 30.0, "old 10 to current 50 at half");
                assert_eq!(state.pitch, 10.0, "old 0 to current 20 at half");
            }
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_shulker_bullet_receives_interpolated_tumbling_angles() {
    in_scene(
        "a_shulker_bullet_receives_interpolated_tumbling_angles",
        |game, lp, heard, _| {
            let p = projectile(
                ProjectileKind::ShulkerBullet {
                    target: None,
                    dir: None,
                    steps: 0,
                    delta: [0.0; 3],
                },
                70.0,
                30.0,
                9,
            );
            let drawn = projectile_frame_from(game, lp, 123, p, [10.0, -10.0]);
            assert_eq!(drawn.len(), 4, "renderer quad: {drawn:?}");
            assert!(drawn.iter().all(|v| (600.0..=601.0).contains(&above(v))));
            let (seen_tag, state) = heard.lock().unwrap().take_last();
            assert_eq!(seen_tag, 6);
            assert_eq!(state.yaw, 40.0, "old 10 to current 70 at half");
            assert_eq!(state.pitch, 10.0, "old -10 to current 30 at half");
            assert_eq!(state.age, 9.5);
        },
    );
}

#[test]
#[ignore = "daily"]
fn both_wind_charge_ids_resolve_to_their_own_renderers() {
    in_scene(
        "both_wind_charge_ids_resolve_to_their_own_renderers",
        |game, lp, heard, _| {
            let wind = projectile_frame(
                game,
                lp,
                124,
                projectile(ProjectileKind::WindCharge, 0.0, 0.0, 1),
            );
            assert_eq!(wind.len(), 4, "wind renderer quad: {wind:?}");
            assert!(wind.iter().all(|v| (400.0..=401.0).contains(&above(v))));
            assert_eq!(heard.lock().unwrap().take_last().0, 4);

            let breeze = projectile_frame(
                game,
                lp,
                125,
                projectile(ProjectileKind::BreezeWindCharge, 0.0, 0.0, 1),
            );
            assert_eq!(breeze.len(), 4, "breeze renderer quad: {breeze:?}");
            assert!(breeze.iter().all(|v| (500.0..=501.0).contains(&above(v))));
            assert_eq!(heard.lock().unwrap().take_last().0, 5);
        },
    );
}

#[test]
#[ignore = "daily"]
fn fireball_renderer_reads_the_default_and_custom_item() {
    in_scene(
        "fireball_renderer_reads_the_default_and_custom_item",
        |game, lp, heard, _| {
            let default_expected = ItemStack::new("minecraft:fire_charge", 1)
                .try_into_api()
                .unwrap();
            let default = projectile(ProjectileKind::LargeFireball { power: 1 }, 0.0, 0.0, 4);
            let drawn = projectile_frame(game, lp, 126, default);
            assert_eq!(drawn.len(), 4, "renderer quad: {drawn:?}");
            let (_, state) = heard.lock().unwrap().take_last();
            let payload = state.projectile().expect("projectile state");
            assert_eq!(payload.item.as_ref(), Some(&default_expected));

            let custom_expected = ItemStack::new("minecraft:diamond", 1)
                .try_into_api()
                .unwrap();
            let mut custom = projectile(ProjectileKind::SmallFireball, 0.0, 0.0, 4);
            custom.set_item(ItemStack::new("minecraft:diamond", 5));
            let drawn = projectile_frame(game, lp, 127, custom);
            assert_eq!(drawn.len(), 4, "renderer quad: {drawn:?}");
            let (seen_tag, state) = heard.lock().unwrap().take_last();
            assert_eq!(seen_tag, 2, "small fireball slot");
            let payload = state.projectile().expect("projectile state");
            assert_eq!(payload.item.as_ref(), Some(&custom_expected));
            assert_ne!(payload.item.as_ref(), Some(&default_expected));
        },
    );
}

#[test]
#[ignore = "daily"]
fn a_refused_fireball_renderer_falls_back_to_the_stock_draw_for_that_frame_only() {
    in_scene(
        "a_refused_fireball_renderer_falls_back_to_the_stock_draw_for_that_frame_only",
        |game, lp, _, flaky| {
            let drawn = projectile_frame(
                game,
                lp,
                128,
                projectile(ProjectileKind::LargeFireball { power: 1 }, 0.0, 0.0, 4),
            );
            assert!(
                !drawn.is_empty(),
                "the refused frame keeps the stock fireball draw"
            );
            assert!(
                drawn.iter().all(|v| above(v) < 2.0),
                "no raised renderer quad survives the rollback: {drawn:?}"
            );
            assert_eq!(flaky.calls(), 1);

            let drawn = projectile_frame(
                game,
                lp,
                128,
                projectile(ProjectileKind::LargeFireball { power: 1 }, 0.0, 0.0, 4),
            );
            assert_eq!(flaky.calls(), 2, "asked again on the next frame");
            assert_eq!(drawn.len(), 4, "renderer quad: {drawn:?}");
            assert!(drawn.iter().all(|v| (400.0..=401.0).contains(&above(v))));
        },
    );
}

#[test]
#[ignore = "daily"]
fn an_unregistered_hurting_projectile_keeps_the_stock_draw_byte_identical() {
    if std::env::var_os("SUNRISE_HURTING_PROJECTILE_RENDERERS_PLAIN").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "game::native_hurting_projectile_renderers_tests::an_unregistered_hurting_projectile_keeps_the_stock_draw_byte_identical",
                "--include-ignored",
                "--nocapture",
            ])
            .env("SUNRISE_HURTING_PROJECTILE_RENDERERS_PLAIN", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    in_scene(
        "an_unregistered_hurting_projectile_keeps_the_stock_draw_byte_identical",
        |game, lp, _, _| {
            let p = || projectile(ProjectileKind::WindCharge, 0.0, 0.0, 3);
            let first = projectile_frame(game, lp, 129, p());
            assert!(!first.is_empty(), "the vanilla wind charge sprite");
            assert!(
                first.iter().all(|v| above(v) < 2.0),
                "near the entity: {first:?}"
            );
            let second = projectile_frame(game, lp, 129, p());
            assert_eq!(
                verts(&first),
                verts(&second),
                "two frames of the same wind charge match byte for byte"
            );
        },
    );
}
