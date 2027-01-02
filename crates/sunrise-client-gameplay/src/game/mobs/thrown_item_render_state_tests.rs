//! `EntityRenderState::thrown_item`: the synced item of a thrown-item entity, as mods read it each frame.
use crate::game::client_side::mods_client::{
    register_entity_renderers, register_render_state_modifiers,
};
use crate::game::native_entity_refs::tests::{run_fresh_cases, with_game_role_client};
use crate::game::{ClientGame, ClientTurn};
use mod_api::{
    BlockEntityDrawContext, ClientHost, EntityRef, EntityRenderPayload, EntityRenderState,
    EntityRenderStateModifier, EntityRenderer, Hooks, ItemDisplayContext, LayerTarget, ModEntry,
    RegisterEntityRenderersEvent, RegisterRenderStateModifiersEvent, RegistrationContext,
};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use sunrise_client::mesher::Vertex;
use sunrise_gameplay_common::game::api_values::TryIntoApi as _;
use sunrise_gameplay_common::game::execution_role::ExecutionRole;
use sunrise_items::items::ItemStack;
use sunrise_protocol::{
    entity_data::{Value, serializer},
    packets::play,
};

/// What one entity's state says of its item.
#[derive(Clone, Debug, PartialEq)]
enum Seen {
    /// The state has another family's payload, or none.
    NotThrown,
    /// A thrown-item entity's payload and what `thrown_item()` answers.
    Item(Option<mod_api::ItemStack>),
}

/// What each entity id's state said in one pass.
type Frame = BTreeMap<u32, Seen>;

fn seen(state: &EntityRenderState) -> Seen {
    let item = state.thrown_item().cloned();
    if matches!(state.payload, EntityRenderPayload::ThrownItem { .. }) {
        return Seen::Item(item);
    }
    assert_eq!(item, None);
    Seen::NotThrown
}

/// Records every state it is given, as a renderer that draws the item and as a modifier.
#[derive(Default)]
struct Recorder {
    drawn: Mutex<Frame>,
    modified: Mutex<Frame>,
}

impl EntityRenderer for Recorder {
    fn submit(
        &self,
        entity: &EntityRenderState,
        draw: &mut dyn BlockEntityDrawContext,
    ) -> Result<(), String> {
        self.drawn.lock().unwrap().insert(entity.id, seen(entity));
        if let Some(stack) = entity.thrown_item() {
            draw.item(stack, ItemDisplayContext::Ground, None, 0);
        }
        Ok(())
    }
}

impl EntityRenderStateModifier for Recorder {
    fn modify(&self, _: &dyn ClientHost, _: Option<EntityRef>, state: &mut EntityRenderState) {
        self.modified.lock().unwrap().insert(state.id, seen(state));
    }
}

const BOLT: i32 = 11;
/// Every vanilla type `EntityRenderers` gives a `ThrownItemRenderer`, but the eye of ender, whose
/// state no mod is handed: the id it is spawned with, and the item it holds of its own.
const THROWN: [(i32, &str, &str); 8] = [
    (21, "minecraft:snowball", "minecraft:snowball"),
    (22, "minecraft:egg", "minecraft:egg"),
    (23, "minecraft:ender_pearl", "minecraft:ender_pearl"),
    (24, SMALL_FIREBALL, "minecraft:fire_charge"),
    (25, "minecraft:fireball", "minecraft:fire_charge"),
    (26, BOTTLE, BOTTLE),
    (27, SPLASH, SPLASH),
    (28, LINGERING, LINGERING),
];
const SMALL_FIREBALL: &str = "minecraft:small_fireball";
const BOTTLE: &str = "minecraft:experience_bottle";
const SPLASH: &str = "minecraft:splash_potion";
const LINGERING: &str = "minecraft:lingering_potion";
/// The types `thrown_potion_geometry` hands to modifiers too.
const POTION_PASS: [u32; 3] = [26, 27, 28];
/// Types that are no `ItemSupplier`; a dropped item holds a stack all the same.
const OTHERS: [(i32, &str); 5] = [
    (31, "minecraft:arrow"),
    (32, "minecraft:zombie"),
    (33, "minecraft:dragon_fireball"),
    (34, "minecraft:llama_spit"),
    (35, "minecraft:item"),
];

struct Watcher(Arc<Recorder>);
#[mod_api::__subscriptions]
impl Hooks for Watcher {
    fn register_entity_renderers(
        &self,
        _: &RegistrationContext,
        event: &mut RegisterEntityRenderersEvent<'_>,
    ) {
        event.renderers.register("ruby:bolt".into(), self.0.clone());
    }
    fn register_render_state_modifiers(
        &self,
        _: &RegistrationContext,
        event: &mut RegisterRenderStateModifiersEvent<'_>,
    ) {
        let thrown = THROWN.iter().map(|(_, kind, _)| *kind);
        for kind in thrown.chain(OTHERS.iter().map(|(_, kind)| *kind)) {
            let target = LayerTarget::Entity(kind.into());
            event.modifiers.register(target, self.0.clone()).unwrap();
        }
    }
}

fn sync(game: &mut ClientGame<'_>, lp: &mut ClientTurn, id: i32, stack: Option<ItemStack>) {
    let stack = game.to_network(&stack);
    let values = vec![(8, serializer::ITEM_STACK, Value::Item(stack))];
    game.apply_set_entity_data_packet(lp, play::SetEntityData { id, values })
        .unwrap();
}

const CAMERA: glam::DVec3 = glam::DVec3::new(0.0, 65.0, 0.0);

/// What one frame's passes told the renderer and the modifier.
#[derive(Debug, PartialEq)]
struct Passes {
    drawn: Frame,
    modified: Frame,
    /// What `thrown_potion_geometry` alone told the modifier.
    potions: Frame,
}

fn frame(game: &ClientGame<'_>, lp: &mut ClientTurn, recorder: &Recorder) -> Passes {
    let taken = |frame: &Mutex<Frame>| std::mem::take(&mut *frame.lock().unwrap());
    game.mob_geometry(lp, CAMERA, 1.0, &mut Vec::new());
    let dropped: Vec<_> = lp
        .common
        .lv
        .bodies
        .items
        .iter()
        .map(|(key, _)| key)
        .collect();
    game.dropped_item_geometry(lp, CAMERA, 1.0, &mut Vec::new(), &dropped);
    let (drawn, modified) = (taken(&recorder.drawn), taken(&recorder.modified));
    game.thrown_potion_geometry(lp, CAMERA, 1.0, &mut Vec::new());
    Passes {
        drawn,
        modified,
        potions: taken(&recorder.modified),
    }
}

/// Asserts what every entity's next frame says: `items` by id, and nothing for [`OTHERS`].
fn assert_frame(
    game: &ClientGame<'_>,
    lp: &mut ClientTurn,
    recorder: &Recorder,
    items: &BTreeMap<i32, Option<ItemStack>>,
    case: &str,
) {
    let passes = frame(game, lp, recorder);
    let mut modified: Frame = items
        .iter()
        .map(|(id, stack)| {
            let stack = stack.as_ref().map(|s| s.try_into_api().unwrap());
            (*id as u32, Seen::Item(stack))
        })
        .collect();
    let bolt = modified.remove_entry(&(BOLT as u32)).unwrap();
    assert_eq!(passes.drawn, [bolt].into(), "{case}");
    let potions: Frame = POTION_PASS
        .iter()
        .map(|id| (*id, modified[id].clone()))
        .collect();
    assert_eq!(passes.potions, potions, "{case}");
    modified.extend(OTHERS.map(|(id, _)| (id as u32, Seen::NotThrown)));
    assert_eq!(passes.modified, modified, "{case}");
}

/// Runs `test` in its own process with the mod's thrown type bound and [`Watcher`] registered.
fn with_watcher(
    name: &str,
    test: impl FnOnce(&mut ClientGame<'_>, &mut ClientTurn, &Recorder) + Send + 'static,
) {
    let name = format!("{}::{name}", module_path!());
    let name = name.split_once("::").unwrap().1;
    if run_fresh_cases(name, "SUNRISE_THROWN_ITEM_STATE_CHILD", &["run"]) {
        return;
    }
    mod_platform::__private::test_platform::install();
    let home = tempfile::tempdir().unwrap();
    let ruby = home.path().join("ruby");
    for (path, text) in [
        (
            "sunrise-mod.toml",
            "id = \"ruby\"\nname = \"Ruby\"\nversion = \"1.0.0\"\napi = \"0.2\"\nside = \"both\"\ncapabilities = [\"registries\"]\n",
        ),
        (
            "data/ruby/sunrise/item/gem.json",
            r#"{"template":"minecraft:stick"}"#,
        ),
        (
            "data/ruby/sunrise/entity_type/bolt.json",
            r#"{"template":"minecraft:snowball","item":"ruby:gem"}"#,
        ),
    ] {
        let path = ruby.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let mut sources = sunrise_gameplay_common::game::mods::ModsState {
        dev: vec![ruby],
        ..Default::default()
    };
    sources.select(home.path(), &Default::default());
    let resources = crate::prepared_test_root::prepared_root(&[]);
    let root = sunrise_gameplay_common::game::mods::content_root(&resources, &sources).unwrap();
    let prepared = root.prepared().to_owned();
    let recorder = Arc::new(Recorder::default());
    let mods = vec![ModEntry::new("ruby", Box::new(Watcher(recorder.clone())))].into();
    with_game_role_client(prepared, ExecutionRole::Client, |game| {
        game.with_here(|game, lp| {
            mod_platform::testing::with_mods(mods, || {
                register_entity_renderers(ExecutionRole::Client);
                register_render_state_modifiers(ExecutionRole::Client);
                game.resolve_entity_renderers(lp);
                game.init_remote_for_replay(lp).unwrap();
                test(game, lp, &recorder);
            });
        });
    });
}

/// Spawns the mod's bolt.
fn spawn_bolt(game: &mut ClientGame<'_>, lp: &mut ClientTurn) {
    let bolt = play::AddEntity {
        id: BOLT,
        uuid: 0x6120,
        kind: 0,
        position: AT,
        velocity: [0.0; 3],
        pitch: 0,
        yaw: 0,
        head_yaw: 0,
        data: 0,
    };
    game.add_entity_of_kind(lp, bolt, "ruby:bolt");
}

/// Where every entity is, out of the thrown items' 3.5-block blind spot.
const AT: [f64; 3] = [0.0, 64.0, 4.0];

/// A flying item whose components the server changes is read with them on the next frame, by a
/// renderer and by a modifier; an entity that is no thrown item has none.
#[test]
#[ignore = "daily"]
fn a_flying_items_new_components_are_read_on_the_next_frame() {
    with_watcher(
        "a_flying_items_new_components_are_read_on_the_next_frame",
        |game, lp, recorder| {
            for (id, kind, _) in THROWN {
                super::native_render_pair_tests::spawn_entity(game, lp, kind, id, AT, 0);
            }
            for (id, kind) in OTHERS {
                super::native_render_pair_tests::spawn_entity(game, lp, kind, id, AT, 0);
            }
            sync(game, lp, 35, Some(ItemStack::new("minecraft:snowball", 1)));
            spawn_bolt(game, lp);

            // Before any item arrives, each holds its type's own.
            let own: BTreeMap<_, _> = THROWN
                .iter()
                .map(|(id, _, item)| (*id, *item))
                .chain([(BOLT, "ruby:gem")])
                .collect();
            let held = own.iter();
            let held = held.map(|(id, item)| (*id, Some(ItemStack::new(item, 1))));
            assert_frame(game, lp, recorder, &held.collect(), "its own");

            // The components change in flight, twice: each next frame has the new ones, one of it.
            for (name, potion) in [
                ("Warm", "minecraft:swiftness"),
                ("Hot", "minecraft:healing"),
            ] {
                let mut held = BTreeMap::new();
                for (id, item) in &own {
                    let mut stack = ItemStack::new(item, 1);
                    if [SPLASH, LINGERING].contains(item) {
                        stack = stack.with_potion(potion);
                    }
                    let json = serde_json::json!(name);
                    let data = stack.data_mut();
                    data.set_loot_name("minecraft:custom_name", &json);
                    let mut sent = stack.clone();
                    sent.count = 3;
                    sync(game, lp, *id, Some(sent));
                    held.insert(*id, Some(stack));
                }
                assert_frame(game, lp, recorder, &held, name);
            }

            // Another item altogether: the type stays the entity's, not the item's.
            let held: BTreeMap<_, _> = own
                .keys()
                .map(|id| (*id, Some(ItemStack::new("minecraft:stick", 1))))
                .collect();
            for (id, stack) in &held {
                sync(game, lp, *id, stack.clone());
            }
            assert_frame(game, lp, recorder, &held, "a stick");

            // An empty stack is no item, a fireball's too: a packet does not call `Fireball.setItem`,
            // which would put its fire charge back.
            let held: BTreeMap<_, _> = own.keys().map(|id| (*id, None)).collect();
            for id in own.keys() {
                sync(game, lp, *id, None);
            }
            assert_frame(game, lp, recorder, &held, "empty");
        },
    );
}

/// The colours of what `draw` draws.
fn colours(draw: impl FnOnce(&mut Vec<Vertex>)) -> Vec<u32> {
    let mut out = Vec::new();
    draw(&mut out);
    out.iter().map(|v| v.color).collect()
}

/// A potion's tint follows its contents in flight, in the game's drawing and in that of a mod
/// renderer that draws `thrown_item()`; an empty stack draws nothing, for a fireball too.
#[test]
#[ignore = "daily"]
fn a_flying_potions_new_contents_are_drawn_on_the_next_frame() {
    with_watcher(
        "a_flying_potions_new_contents_are_drawn_on_the_next_frame",
        |game, lp, _| {
            spawn_bolt(game, lp);
            let potion = |id| Some(ItemStack::new(SPLASH, 1).with_potion(id));
            let mut of_the_mod = |game: &mut ClientGame<'_>, stack| {
                sync(game, lp, BOLT, stack);
                colours(|out| game.mob_geometry(lp, CAMERA, 1.0, out))
            };
            let swift = of_the_mod(game, potion("minecraft:swiftness"));
            let healing = of_the_mod(game, potion("minecraft:healing"));
            assert_eq!(swift.len(), healing.len());
            assert!(!swift.is_empty());
            assert_ne!(swift, healing);
            assert_eq!(of_the_mod(game, potion("minecraft:swiftness")), swift);
            assert!(of_the_mod(game, None).is_empty());

            lp.common.lv.bodies.clear();
            for (id, kind) in [(26, BOTTLE), (27, SPLASH), (28, LINGERING)] {
                super::native_render_pair_tests::spawn_entity(game, lp, kind, id, AT, 0);
                let mut of_the_game = |stack| {
                    sync(game, lp, id, stack);
                    [
                        colours(|out| game.mob_geometry(lp, CAMERA, 1.0, out)),
                        colours(|out| game.thrown_potion_geometry(lp, CAMERA, 1.0, out)),
                    ]
                };
                let swift = of_the_game(potion("minecraft:swiftness"));
                let healing = of_the_game(potion("minecraft:healing"));
                for (swift, healing) in swift.iter().zip(&healing) {
                    assert!(!swift.is_empty(), "{kind}");
                    assert_ne!(swift, healing, "{kind}");
                }
                assert_eq!(of_the_game(None), [Vec::<u32>::new(), Vec::new()], "{kind}");
                assert_eq!(of_the_game(potion("minecraft:healing")), healing, "{kind}");
                lp.common.lv.bodies.clear();
            }

            for (id, kind) in [(24, SMALL_FIREBALL), (25, "minecraft:fireball")] {
                super::native_render_pair_tests::spawn_entity(game, lp, kind, id, AT, 0);
                let own = colours(|out| game.mob_geometry(lp, CAMERA, 1.0, out));
                assert!(!own.is_empty(), "{kind}");
                let mut sent = |stack| {
                    sync(game, lp, id, stack);
                    colours(|out| game.mob_geometry(lp, CAMERA, 1.0, out))
                };
                assert!(sent(None).is_empty(), "{kind}");
                let charge = ItemStack::new("minecraft:fire_charge", 1);
                assert_eq!(sent(Some(charge)), own, "{kind}");
                lp.common.lv.bodies.clear();
            }
        },
    );
}
