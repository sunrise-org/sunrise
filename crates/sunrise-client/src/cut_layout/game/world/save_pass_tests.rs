//! Disk regression for saves requested by native listeners during entity passes.
use super::*;
use mod_api::{Hooks, ItemPickedUpEvent, ServerHost};
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use sunrise_core::geometry::Vec3;
use sunrise_items::items::ItemStack;

#[derive(Default)]
struct SaveOnPickup {
    line: &'static str,
    calls: Arc<AtomicUsize>,
}
#[mod_api::sunrise_mod]
impl Hooks for SaveOnPickup {
    fn item_picked_up(&self, host: &mut dyn ServerHost, event: &mut ItemPickedUpEvent<'_>) {
        assert!(
            host.commands()
                .run_command("summon minecraft:armor_stand 5 64 5")
        );
        assert!(!host.commands().run_command(self.line));
        self.calls.fetch_add(1, Ordering::SeqCst);
        *event.can_pickup = mod_api::TriState::False;
    }
}

#[test]
#[ignore = "daily"]
fn save_requested_during_pickup_keeps_lifted_items_on_disk() {
    use sunrise_level::chunk::Chunk;
    use sunrise_server_files::user_lists::{BanList, IpBanList, OpList, WhiteList};
    use sunrise_sim::{
        motion::PlayerMotion,
        save::{LevelShape, SaveDir},
    };
    let mut missing = Vec::new();
    for (case, line) in ["save-all flush", "execute run save-all flush"]
        .into_iter()
        .enumerate()
    {
        let root = PathBuf::from(std::env::var_os("SUNRISE_HOME").unwrap())
            .join(format!("save-pass-{case}"));
        std::fs::create_dir_all(&root).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        native_guest_turn_tests::with_guests(|game| {
            game.with_turn(|game, lp| {
            game.server.session.install_fixture_root(root.clone());
            lp.lv.save.0 = Arc::new(SaveDir::new(
                root.clone(),
                LevelShape::OVERWORLD,
                Some(Default::default()),
            ));
            game.options.dedicated = Some(Vec::new());
            game.server.server_lists.0 = Some(Arc::new(Mutex::new(
                sunrise_gameplay::game::dedicated::Lists {
                    ops: OpList::new(root.join("ops.json")),
                    white: WhiteList::new(root.join("whitelist.json")),
                    bans: BanList::new(root.join("bans.json")),
                    ip_bans: IpBanList::new(root.join("ip-bans.json")),
                    use_whitelist: false,
                    enforce_whitelist: false,
                    op_level: 4,
                    player_idle_timeout: 0,
                    stop: false,
                    autosave: true,
                },
            )));
            game.build_registries();
            game.ui.dispatcher = sunrise_gameplay_common::game::chat_common::SessionDispatcher(
                Arc::new(sunrise_command::vanilla::build_for(false, true)),
            );
            lp.common.lv
                .world
                .chunks
                .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
            lp.common.lv.world.modified.insert((0, 0));
            // Each intrinsic family must refuse both full and single-level snapshots.
            macro_rules! refuses {
                ($($field:ident).+) => {{
                    let pass = lp.common.$($field).+.lift();
                    assert!(game.save_game(lp).is_err(), stringify!($($field).+));
                    assert!(game.save_level(lp, true).is_err());
                    lp.common.$($field).+.restore(pass, sunrise_sim::join_seq::RestoreOrder::SurvivorsFirst);
                }};
            }
            refuses!(lv.entities.mobs);
            refuses!(lv.entities.dropped);
            refuses!(lv.entities.boats);
            refuses!(lv.entities.carts);
            refuses!(lv.entities.armor_stands);
            refuses!(lv.entities.tnts);
            refuses!(lv.entities.falling);
            refuses!(lv.entities.orbs);
            refuses!(lv.entities.projectiles);
            refuses!(lv.entities.rockets);
            refuses!(lv.entities.tridents);
            game.with_entity_held_out(lp, 999, |game, lp| assert!(game.save_game(lp).is_err()));
            lp.common.pl.player = Some(Box::new(PlayerMotion::new(
                game.motion,
                Vec3::new(2.0, 64.0, 2.0),
            )));
            game.level.player_uuid = Some([0, 0, 0, 99]);
            game.spawn_item(
                lp, ItemStack::new("minecraft:diamond", 7),
                [2.0, 64.0, 2.0],
                [0.0; 3],
                0,
            );
            game.spawn_item(
                lp, ItemStack::new("minecraft:iron_ingot", 11),
                [8.0, 64.0, 8.0],
                [0.0; 3],
                20,
            );
            let mods: mod_api::Mods = vec![mod_api::ModEntry::new(
                "save-pass",
                Box::new(SaveOnPickup {
                    line,
                    calls: calls.clone(),
                }),
            )]
            .into();
            mod_platform::testing::with_mods(mods, || {
                mod_api::__private::mark_game_thread();
                game.tick_items(lp);
            });
            assert_eq!(calls.load(Ordering::SeqCst), 1, "listener must really run");
            assert_eq!(
                lp.common.lv.entities.dropped.len(),
                2,
                "refused pickup and untouched row survive"
            );
            assert_eq!(lp.common.lv.entities.dropped[0].stack.count, 7);
            lp.lv.save.0.flush().unwrap();
            assert!(
                lp.lv
                    .save
                    .0
                    .load_entities(0, 0)
                    .unwrap()
                    .is_empty(),
                "refused save wrote rows"
            );
            game.save_game(lp).unwrap();
        });
        });
        let disk = SaveDir::new(
            root.clone(),
            LevelShape::OVERWORLD,
            Some(Default::default()),
        );
        let tags = disk.load_entities(0, 0).unwrap();
        std::fs::write(root.join("entity-evidence.txt"), format!("{tags:#?}")).unwrap();
        let kinds: Vec<_> = tags
            .iter()
            .filter_map(|t| match t.get("id") {
                Some(sunrise_core::nbt::Tag::String(s)) => Some(s.to_string_lossy()),
                _ => None,
            })
            .collect();
        assert!(
            kinds.iter().any(|s| s == "minecraft:armor_stand"),
            "real nonlifted control missing: {tags:?}"
        );
        if kinds.iter().filter(|s| *s == "minecraft:item").count() != 2 {
            missing.push(format!(
                "{line}: lifted items missing from actual disk snapshot: {tags:?}"
            ));
        }
    }
    assert!(missing.is_empty(), "{}", missing.join("\n"));
}

use sunrise_gameplay_common::game::chat_common::ChatCommonGameExt1 as _;
