//! A mod entity's own saved fields on every route the game saves and loads an entity by.
use crate::game::ServerGame;
use crate::game::commands::data::entity_key;
use crate::game::native_entity_refs::tests::{
    fixture_resident_column, prepare_entity_ticking_neighborhood, ruby_types_root, run_fresh_cases,
    with_game_at,
};
use crate::game::server_side::ServerTurn;
use mod_api::{
    EntityLoadAdditionalEvent, EntityPart, EntityRef, EntitySaveAdditionalEvent,
    GeneralEntityCategory, GeneralSavePolicy, Hooks, Host, Mods, Registrar, RegistrationContext,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use sunrise_core::nbt::{Compound, Limits, Tag, parse_snbt, write_network};
use sunrise_core::position::ChunkPos;
use sunrise_gameplay_common::game::SideGame as _;
use sunrise_gameplay_common::game::chat_common::ChatCommonGameExt1 as _;
use sunrise_gameplay_common::game::side_ops::events::EventsSideGameExt as _;
use sunrise_gameplay_common::game::test_fixtures::tempfile;
use sunrise_gameplay_common::game::{Dim, commands_common::Target};

const CHARGED: &[&str] = &["ruby:bolt", "ruby:robot"];
const DART: &str = "@e[type=ruby:dart,limit=1]";
/// Fields only other vanilla projectiles save, so an arrow type may use the names.
const FREE_NAMES: &str = "Color:1,Target:\"north\",Duration:2,Steps:3,power:4,Item:5,Dir:6,\
     ExplosionPower:7,ShotFromCrossbow:8,dangerous:9,acceleration_power:10,potion:11";
/// `Projectile.addAdditionalSaveData` and `AbstractArrow.addAdditionalSaveData`, and the `Entity`
/// field no family list names.
const ENGINE_ARROW_FIELDS: [&str; 16] = [
    "Owner",
    "LeftOwner",
    "HasBeenShot",
    "can_break",
    "life",
    "inBlockState",
    "shake",
    "inGround",
    "pickup",
    "damage",
    "crit",
    "PierceLevel",
    "SoundEvent",
    "item",
    "weapon",
    "invulnerable_time",
];
/// What a listener writes over a field of the game's: no save may hold it.
const REFUSED: i32 = 7777;
/// What a general entity's record must carry whatever else it says.
const GENERAL: &str = "Motion:[0d,0d,0d],UUID:[I;1,2,3";
const BOLT: &str = "@e[type=ruby:bolt,limit=1]";

/// The chunk record of entities no part of their type asked about, as the game wrote it before the
/// two hooks existed: network NBT in hex.
const UNHOOKED: [(&str, &str); 3] = [
    (
        "ruby:bolt",
        "0a0100094e6f47726176697479010900064d6f74696f6e06000000030000000000000000000000000000\
         000000000000000000000300066368617267650000000701000c496e76756c6e657261626c650006000d\
         66616c6c5f64697374616e63650000000000000000020003416972012c0100084f6e47726f756e640003\
         000e506f7274616c436f6f6c646f776e00000000090008526f746174696f6e0500000002000000000000\
         00000a00044974656d030005636f756e740000000108000269640008727562793a67656d00090003506f\
         73060000000340210000000000004056800000000000402100000000000001000b4861734265656e5368\
         6f740002000446697265000008000269640009727562793a626f6c740b00045555494400000004000000\
         0100000002000000030000000409000454616773080000000100046b65707400",
    ),
    (
        "ruby:crate",
        "0a0100094e6f47726176697479010900064d6f74696f6e06000000030000000000000000000000000000\
         00000000000000000000090003506f730600000003402100000000000040568000000000004021000000\
         00000002000446697265000001000c496e76756c6e657261626c650002000e5061796c6f616456657273\
         696f6e00000700075061796c6f6164000000000800026964000a727562793a63726174650100084f6e47\
         726f756e640006000d66616c6c5f64697374616e636500000000000000000b0004555549440000000400\
         000001000000020000000300000004090008526f746174696f6e0500000002000000000000000000",
    ),
    (
        "minecraft:snowball",
        "0a0100094e6f47726176697479010900064d6f74696f6e06000000030000000000000000000000000000\
         000000000000000000000300066368617267650000000701000c496e76756c6e657261626c650006000d\
         66616c6c5f64697374616e63650000000000000000020003416972012c0100084f6e47726f756e640003\
         000e506f7274616c436f6f6c646f776e00000000090008526f746174696f6e0500000002000000000000\
         00000a00044974656d030005636f756e7400000001080002696400126d696e6563726166743a736e6f77\
         62616c6c00090003506f7306000000034021000000000000405680000000000040210000000000000100\
         0b4861734265656e53686f7400020004466972650000080002696400126d696e6563726166743a736e6f\
         7762616c6c0b000455554944000000040000000100000002000000030000000409000454616773080000\
         000100046b65707400",
    ),
];

/// What the parts keep per entity, and every call they got.
#[derive(Default)]
struct Charges {
    live: Mutex<HashMap<EntityRef, i32>>,
    loads: Mutex<Vec<(EntityRef, Option<i32>)>>,
    saves: Mutex<Vec<EntityRef>>,
    /// The arrow's fields: what its last load gave, and what its next save writes.
    arrow: Mutex<Compound>,
}

impl Charges {
    fn only(&self) -> (EntityRef, i32) {
        let live = self.live.lock().unwrap();
        assert_eq!(live.len(), 1, "{live:?}");
        let (&entity, &charge) = live.iter().next().unwrap();
        (entity, charge)
    }
    fn set(&self, charge: i32) {
        let entity = self.only().0;
        self.live.lock().unwrap().insert(entity, charge);
    }
    /// Forgets every live value, as a stopped server does.
    fn clear(&self) {
        self.live.lock().unwrap().clear();
        self.loads.lock().unwrap().clear();
        self.saves.lock().unwrap().clear();
    }
}

fn int(tag: &Compound, name: &str) -> Option<i32> {
    match tag.get_str(name) {
        Some(&Tag::Int(value)) => Some(value),
        _ => None,
    }
}

/// An entity class with one `int` field, `charge`.
struct Charged(Arc<Charges>);
#[mod_api::sunrise_part]
impl EntityPart for Charged {
    fn entity_save_additional(&self, host: &dyn Host, event: &mut EntitySaveAdditionalEvent<'_>) {
        assert!(event.entity.position(host).is_some());
        for engine in ["Pos", "UUID", "Item", "Passengers", "sunrise:payload"] {
            assert!(event.tag.get_str(engine).is_none(), "{engine}");
        }
        self.0.saves.lock().unwrap().push(event.entity);
        event.tag.remove_str("charge");
        if let Some(&charge) = self.0.live.lock().unwrap().get(&event.entity) {
            event.tag.insert("charge".into(), Tag::Int(charge));
        }
        // The game writes this one itself: it must not be replaced.
        event.tag.insert("Motion".into(), Tag::Int(1));
    }
    fn entity_load_additional(&self, host: &dyn Host, event: &mut EntityLoadAdditionalEvent<'_>) {
        assert!(event.entity.position(host).is_some());
        assert!(event.tag.get_str("Pos").is_none());
        let charge = int(event.tag, "charge");
        self.0.loads.lock().unwrap().push((event.entity, charge));
        if let Some(charge) = charge {
            self.0.live.lock().unwrap().insert(event.entity, charge);
        }
    }
}

/// Keeps every field an arrow is loaded with, and tries to replace each one the game saves.
struct Fletched(Arc<Charges>);
#[mod_api::sunrise_part]
impl EntityPart for Fletched {
    fn entity_save_additional(&self, _: &dyn Host, event: &mut EntitySaveAdditionalEvent<'_>) {
        for name in ENGINE_ARROW_FIELDS {
            assert!(event.tag.get_str(name).is_none(), "{name}");
            event.tag.insert(name.into(), Tag::Int(REFUSED));
        }
        event.tag.extend(self.0.arrow.lock().unwrap().clone());
    }
    fn entity_load_additional(&self, _: &dyn Host, event: &mut EntityLoadAdditionalEvent<'_>) {
        *self.0.arrow.lock().unwrap() = event.tag.clone();
    }
}

/// The `ruby` mod, its part on the entity types listed and [`Fletched`] on its arrow.
struct Ruby(Arc<Charges>, &'static [&'static str]);
#[mod_api::__subscriptions]
impl Hooks for Ruby {
    fn register(&self, r: &mut dyn Registrar, _: &RegistrationContext) {
        for path in ["robot", "crate"] {
            r.declare_general_entity(
                path,
                GeneralEntityCategory::Misc,
                0.8,
                1.9,
                None,
                GeneralSavePolicy::Save,
                true,
                true,
                false,
                None,
                8,
                3,
                1,
                &[],
            )
            .unwrap();
        }
        for kind in self.1 {
            r.entity_part(kind, Charged(self.0.clone()));
        }
        r.entity_part("ruby:dart", Fletched(self.0.clone()));
    }
}

/// Thrown types register once per process: true when `test` ran in its own.
fn ran_alone(test: &str) -> bool {
    let module = module_path!().split_once("::").unwrap().1;
    run_fresh_cases(
        &format!("{module}::{test}"),
        "SUNRISE_ENTITY_ADDITIONAL_CASE",
        &["game"],
    )
}

/// Runs `test` with the `ruby` mod: thrown `bolt`, arrow `dart`, general `robot` and `crate`, the
/// part on those `charged`.
fn with_ruby(charged: &'static [&'static str], test: impl FnOnce(PathBuf, Arc<Charges>)) {
    let dir = tempfile::tempdir().unwrap();
    let thrown = r#"{"template":"minecraft:snowball","item":"ruby:gem","damage":2}"#;
    let arrow = r#"{"template":"minecraft:arrow","item":"ruby:shaft","base_damage":3.5}"#;
    let root = ruby_types_root(dir.path(), &[("bolt", thrown), ("dart", arrow)]);
    let charges = Arc::new(Charges::default());
    mod_platform::__private::initialize().expect("the mod API runtime");
    let _phase = mod_platform::__private::RegistrationGuard::open();
    let mods: Mods = vec![mod_api::ModEntry::new(
        "ruby",
        Box::new(Ruby(charges.clone(), charged)),
    )]
    .into();
    mod_platform::testing::with_mods(mods, || test(root, charges));
}

/// [`with_ruby`] in the open fixture level, with the chunks around the origin ticking.
fn in_level(
    charged: &'static [&'static str],
    test: impl FnOnce(&mut ServerGame<'_>, &mut ServerTurn, &Charges),
) {
    with_ruby(charged, |root, charges| {
        with_game_at(root, |game| {
            game.with_turn(|game, lp| {
                game.native_level_opened(lp, Dim::Overworld);
                game.build_registries();
                prepare_entity_ticking_neighborhood(game, lp, ChunkPos::new(0, 0));
                test(game, lp, &charges);
            })
        })
    });
}

fn run(game: &mut ServerGame<'_>, lp: &mut ServerTurn, command: &str) -> bool {
    game.as_console(lp, |game, lp| game.run_command(lp, command))
}

fn has(game: &mut ServerGame<'_>, lp: &mut ServerTurn, who: &str, nbt: &str) -> bool {
    run(game, lp, &format!("execute if data entity {who} {nbt}"))
}

#[test]
#[ignore = "daily"]
fn data_get_shows_what_the_part_saves() {
    if ran_alone("data_get_shows_what_the_part_saves") {
        return;
    }
    in_level(CHARGED, |game, lp, charges| {
        assert!(run(
            game,
            lp,
            "summon ruby:bolt 8.5 90 8.5 {Motion:[0d,0.5d,0d],charge:7}"
        ));
        charges.set(9);
        assert!(run(game, lp, &format!("data get entity {BOLT} charge")));
        assert!(has(game, lp, BOLT, "{charge:9,Motion:[0d,0.5d,0d]}"));
        assert!(!has(game, lp, BOLT, "{charge:7}"));
        // A field the part no longer writes is gone from the save.
        charges.live.lock().unwrap().clear();
        assert!(!run(game, lp, &format!("data get entity {BOLT} charge")));
    });
}

#[test]
#[ignore = "daily"]
fn summon_loads_the_field_from_its_nbt() {
    if ran_alone("summon_loads_the_field_from_its_nbt") {
        return;
    }
    in_level(CHARGED, |game, lp, charges| {
        for (n, kind) in CHARGED.iter().copied().enumerate() {
            assert!(run(
                game,
                lp,
                &format!("summon {kind} 8.5 90 8.5 {{{GENERAL},{n}],charge:7}}")
            ));
            let (entity, charge) = charges.only();
            assert_eq!(charge, 7, "{kind}");
            let key = mod_api::__private::resolved_entity_type_key(kind);
            assert!(key.is_some());
            assert_eq!(entity.kind(&game.at(lp)), key);
            assert_eq!(*charges.loads.lock().unwrap(), [(entity, Some(7))]);
            charges.clear();
        }
        // Without the field the load is still told, with nothing in it.
        assert!(run(game, lp, "summon ruby:bolt 8.5 90 8.5"));
        assert!(matches!(charges.loads.lock().unwrap()[..], [(_, None)]));
    });
}

#[test]
#[ignore = "daily"]
fn data_merge_reads_and_reloads_the_field() {
    if ran_alone("data_merge_reads_and_reloads_the_field") {
        return;
    }
    in_level(CHARGED, |game, lp, charges| {
        assert!(run(game, lp, "summon ruby:bolt 8.5 90 8.5 {charge:7}"));
        let entity = charges.only().0;
        charges.set(9);
        // The merge starts from the live value the part saves, not from what was summoned.
        assert!(run(
            game,
            lp,
            &format!("data merge entity {BOLT} {{Silent:1b}}")
        ));
        assert_eq!(charges.only(), (entity, 9));
        assert!(run(
            game,
            lp,
            &format!("data merge entity {BOLT} {{charge:3}}")
        ));
        assert_eq!(charges.only(), (entity, 3));
        assert_eq!(charges.loads.lock().unwrap().len(), 3);
        assert!(has(game, lp, BOLT, "{charge:3,Silent:1b}"));
    });
}

#[test]
#[ignore = "daily"]
fn a_dimension_change_carries_the_field_to_the_new_entity() {
    if ran_alone("a_dimension_change_carries_the_field_to_the_new_entity") {
        return;
    }
    in_level(CHARGED, |game, lp, charges| {
        game.set_root_dim(lp, Dim::Nether).unwrap();
        game.set_root_dim(lp, Dim::Overworld).unwrap();
        for (n, kind) in CHARGED.iter().copied().enumerate() {
            assert!(run(
                game,
                lp,
                &format!("summon {kind} 8.5 90 8.5 {{{GENERAL},{n}],charge:7}}")
            ));
            let old = charges.only().0;
            charges.set(9);
            let id = old.id().get();
            let target = match kind {
                "ruby:bolt" => Target::Projectile(id),
                _ => Target::General(id),
            };
            // The transfer every portal, gateway and cross-level teleport raises.
            game.as_console(lp, |game, lp| {
                game.teleport_to_level(lp, target, Dim::Nether, [8.5, 100.0, 8.5], None)
            });
            game.drain_raised_transfers(lp);
            assert_eq!(charges.saves.lock().unwrap().last(), Some(&old), "{kind}");
            let &(new, charge) = charges.loads.lock().unwrap().last().unwrap();
            assert_eq!(charge, Some(9), "{kind}");
            assert_ne!(new, old, "the arriving copy is another entity");
            assert_eq!(charges.live.lock().unwrap().get(&new), Some(&9));
            game.set_root_dim(lp, Dim::Nether).unwrap();
            assert!(entity_key(lp, new.id().get()).is_some(), "{kind} arrived");
            game.set_root_dim(lp, Dim::Overworld).unwrap();
            charges.clear();
        }
    });
}

#[test]
#[ignore = "daily"]
fn a_saved_vehicle_keeps_its_riders_field() {
    if ran_alone("a_saved_vehicle_keeps_its_riders_field") {
        return;
    }
    in_level(CHARGED, |game, lp, charges| {
        fixture_resident_column(&mut lp.common.lv.world, (0, 0));
        assert!(run(
            game,
            lp,
            &format!(
                "summon minecart 8.5 90 8.5 {{Passengers:[{{id:\"ruby:robot\",\
                 Pos:[8.5d,90d,8.5d],{GENERAL},4],charge:7}}]}}"
            )
        ));
        let old = charges.only().0;
        charges.set(9);
        assert!(has(
            game,
            lp,
            "@e[type=minecart,limit=1]",
            "{Passengers:[{id:\"ruby:robot\",charge:9}]}"
        ));
        // The chunk unloads with the cart's one record, then loads it back.
        let mut chunks = game.entity_chunks(lp, &HashSet::from([(0, 0)]), true);
        let (_, mut records) = chunks.pop().unwrap();
        assert_eq!(records.len(), 1);
        charges.clear();
        game.load_listed(lp, "minecraft:minecart", None, None, records.remove(0))
            .unwrap();
        let (new, charge) = charges.only();
        assert_eq!(charge, 9);
        assert_ne!(new, old);
    });
}

/// An arrow type keeps every field its superclasses do not save, whatever another projectile
/// saves under that name, and none of theirs.
#[test]
#[ignore = "daily"]
fn an_arrow_keeps_fields_only_other_projectiles_save() {
    if ran_alone("an_arrow_keeps_fields_only_other_projectiles_save") {
        return;
    }
    in_level(&[], |game, lp, charges| {
        fixture_resident_column(&mut lp.common.lv.world, (0, 0));
        let Tag::Compound(free) = parse_snbt(&format!("{{{FREE_NAMES}}}")).unwrap().0 else {
            panic!("a compound");
        };
        assert!(run(
            game,
            lp,
            &format!(
                "summon ruby:dart 8.5 90 8.5 {{{FREE_NAMES},life:5s,shake:1b,pickup:1b,damage:6d,\
                 crit:1b,PierceLevel:2b,LeftOwner:1b,HasBeenShot:1b,Owner:[I;1,2,3,4],\
                 inBlockState:\"minecraft:stone\",item:{{id:\"ruby:shaft\",count:1}},\
                 weapon:{{id:\"minecraft:bow\",count:1}},invulnerable_time:12,\
                 can_break:{{blocks:\"minecraft:stone\"}},inGround:0b,\
                 SoundEvent:\"minecraft:entity.arrow.hit\"}}"
            )
        ));
        assert_eq!(*charges.arrow.lock().unwrap(), free, "/summon");
        // The live value the part saves, not the one summoned.
        let steps = Tag::Int(30);
        charges
            .arrow
            .lock()
            .unwrap()
            .insert("Steps".into(), steps.clone());
        assert!(run(game, lp, &format!("data get entity {DART} Color")));
        assert!(has(
            game,
            lp,
            DART,
            &format!("{{{}}}", FREE_NAMES.replace("Steps:3", "Steps:30"))
        ));
        assert!(has(
            game,
            lp,
            DART,
            "{damage:6d,PierceLevel:2b,crit:1b,Owner:[I;1,2,3,4],invulnerable_time:12}"
        ));

        let mut chunks = game.entity_chunks(lp, &HashSet::from([(0, 0)]), true);
        let (_, mut records) = chunks.pop().unwrap();
        assert_eq!(records.len(), 1);
        let record = records.remove(0);
        for name in ENGINE_ARROW_FIELDS {
            let saved = record.get(name);
            assert!(saved.is_some(), "{name} is the game's to save");
            assert_ne!(saved, Some(&Tag::Int(REFUSED)), "{name}");
        }
        charges.arrow.lock().unwrap().clear();
        game.load_listed(lp, "ruby:dart", None, None, record)
            .unwrap();
        let mut reloaded = free;
        reloaded.insert("Steps".into(), steps);
        assert_eq!(*charges.arrow.lock().unwrap(), reloaded, "chunk reload");
    });
}

fn request(world: &Path, create: bool) -> crate::game::world_loading::WorldRequest {
    let rules = Arc::new(sunrise_game_data::gamerules::RuleRegistry::vanilla());
    let options = sunrise_sim::world_options::WorldOptions {
        world_type: sunrise_sim::save::WorldPreset::Flat,
        rules: sunrise_game_data::gamerules::GameRules::with_registry(rules.clone(), &[]),
        ..Default::default()
    };
    let mut request = crate::game::world_loading::WorldRequest::new(
        "charge",
        Some("charge"),
        Some(1),
        true,
        create.then_some(&options),
        rules,
    )
    .unwrap();
    request.save_root = world.to_owned();
    request
}

/// Streams chunk (0, 0) in under a `/forceload` ticket, then ticks the server until `done`.
fn play(
    game: &mut ServerGame<'_>,
    lp: &mut ServerTurn,
    mut done: impl FnMut(&mut ServerGame<'_>, &mut ServerTurn) -> bool,
) {
    assert!(
        game.run_command(lp, "forceload add 8 8") || game.run_command(lp, "forceload query 8 8")
    );
    let deadline = Instant::now() + Duration::from_secs(120);
    while !lp.common.lv.world.chunks.contains_key(&(0, 0)) || !done(game, lp) {
        assert!(Instant::now() < deadline, "the level did not get there");
        lp.lv.streaming.wait(Duration::from_millis(5));
        game.side_update_world(lp);
        game.tick_world(lp, true).unwrap();
    }
}

#[test]
#[ignore = "daily"]
fn a_flying_entity_keeps_the_field_over_a_server_restart() {
    if ran_alone("a_flying_entity_keeps_the_field_over_a_server_restart") {
        return;
    }
    with_ruby(CHARGED, |root, charges| {
        let saves = tempfile::tempdir().unwrap();
        with_game_at(root.clone(), |game| {
            game.with_turn(|game, lp| {
                game.load_world(lp, request(saves.path(), true)).unwrap();
                game.set_allow_commands(true);
                play(game, lp, |_, _| true);
                assert!(game.run_command(
                    lp,
                    "summon ruby:bolt 8.5 200 8.5 {NoGravity:1b,Motion:[0d,0.01d,0d],charge:7}"
                ));
                for _ in 0..5 {
                    game.tick_world(lp, true).unwrap();
                }
                charges.set(9);
                game.save_game(lp).unwrap();
            });
        });
        // A new game on the same folder: nothing of the first one is in memory.
        charges.clear();
        with_game_at(root, |game| {
            game.with_turn(|game, lp| {
                game.load_world(lp, request(saves.path(), false)).unwrap();
                game.set_allow_commands(true);
                play(game, lp, |_, _| !charges.loads.lock().unwrap().is_empty());
                let (entity, charge) = charges.only();
                assert_eq!(charge, 9);
                let [_, y, _] = entity.position(&game.at(lp)).expect("still in the level");
                assert!(y > 200.0, "it was saved in flight: {y}");
                assert!(has(game, lp, BOLT, "{charge:9}"));
            });
        });
    });
}

#[test]
#[ignore = "daily"]
fn an_entity_without_the_part_saves_the_same_bytes() {
    if ran_alone("an_entity_without_the_part_saves_the_same_bytes") {
        return;
    }
    in_level(&["ruby:robot"], |game, lp, charges| {
        let uuid = "UUID:[I;1,2,3,4],NoGravity:1b,Motion:[0d,0d,0d]";
        let mut saved = Vec::new();
        for (kind, _) in UNHOOKED {
            let summon = format!("summon {kind} 8.5 90 8.5 {{{uuid},charge:7,Tags:[\"kept\"]}}");
            assert!(run(game, lp, &summon), "{kind}");
            let mut chunks = game.entity_chunks(lp, &HashSet::from([(0, 0)]), true);
            let (_, records) = chunks.pop().unwrap();
            let [record] = &records[..] else {
                panic!("{kind}: {records:?}");
            };
            let bytes = write_network(record, Limits::saved()).unwrap();
            let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            saved.push((kind, hex));
        }
        let expected = UNHOOKED.map(|(kind, hex)| (kind, hex.to_owned()));
        assert_eq!(saved, expected);
        assert!(charges.loads.lock().unwrap().is_empty());
        assert!(charges.saves.lock().unwrap().is_empty());
    });
}
