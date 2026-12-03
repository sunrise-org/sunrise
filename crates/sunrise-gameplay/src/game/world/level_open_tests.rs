use super::*;
use crate::game::native_entity_refs::tests::with_game;
use mod_api::{AttachmentHolder, ChunkRef, Hooks, ModEntry, ServerHost};
use std::sync::Mutex;
use sunrise_core::nbt::{Compound, Tag};
use sunrise_level::chunk::{Chunk, ChunkExtras};
use sunrise_mod_runtime::attachments::Attachments;

fn saved() -> Attachments {
    let mut names = Compound::new();
    names.insert("mana".into(), Tag::Compound(Compound::new()));
    let mut namespaces = Compound::new();
    namespaces.insert("test".into(), Tag::Compound(names));
    Attachments::from_nbt(namespaces)
}

fn chunk_with_saved(x: i32, z: i32) -> Arc<Chunk> {
    let mut chunk = Chunk::empty(x, z);
    chunk.saved = Some(Arc::new(ChunkExtras {
        attachments: saved(),
        ..Default::default()
    }));
    Arc::new(chunk)
}

struct Loads(Arc<Mutex<Vec<String>>>);

#[mod_api::__subscriptions]
impl Hooks for Loads {
    fn level_load(&self, _: &mut dyn ServerHost, event: &mut mod_api::LevelLoadEvent<'_>) {
        self.0.lock().unwrap().push(event.dimension.to_owned());
    }
}

fn key() -> sunrise_mod_runtime::attachments::index::AttachmentKey {
    ("test".into(), "mana".into())
}

#[test]
#[ignore = "daily"]
fn a_parked_level_binds_its_own_world_under_its_own_dimension() {
    {
        with_game(|game| {
            game.with_turn(|game, lp| {
                game.options.dedicated = Some(Vec::new());
                game.native_level_opened(lp, Dim::Overworld);
                game.enter_level(lp, Dim::Nether).unwrap();
                game.enter_level(lp, Dim::Overworld).unwrap();
                game.native_level_closed(lp, Dim::Nether);
                game.server
                    .levels
                    .0
                    .parked_mut(Dim::Nether)
                    .unwrap()
                    .lv
                    .world
                    .attachments = saved();

                game.native_level_opened(lp, Dim::Nether);

                let nether_level = game.level(lp, Dim::Nether.id()).unwrap();
                let nether = game.attachment_indexes[&Dim::Nether].clone();
                let overworld = game.attachment_indexes[&Dim::Overworld].clone();
                let rows = nether.lock().unwrap().snapshot(&key());
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].holder, AttachmentHolder::Level(nether_level));
                assert!(overworld.lock().unwrap().snapshot(&key()).is_empty());

                lp.common
                    .lv
                    .world
                    .chunks
                    .insert((2, 3), chunk_with_saved(2, 3));
                assert_eq!(nether.lock().unwrap().snapshot(&key()).len(), 1);
                assert_eq!(overworld.lock().unwrap().snapshot(&key()).len(), 1);

                let parked = &mut game.server.levels.0.parked_mut(Dim::Nether).unwrap().lv;
                parked.world.chunks.insert((4, 5), chunk_with_saved(4, 5));
                let rows = nether.lock().unwrap().snapshot(&key());
                assert_eq!(rows.len(), 2);
                assert!(rows.iter().any(|row| row.holder
                    == AttachmentHolder::Chunk(ChunkRef::new(nether_level, [4, 5]))));
                assert_eq!(overworld.lock().unwrap().snapshot(&key()).len(), 1);
            });
        });
    }
}

#[test]
#[ignore = "daily"]
fn opening_a_level_that_is_neither_in_place_nor_parked_announces_nothing() {
    let loads = Arc::new(Mutex::new(Vec::new()));
    let mods = vec![ModEntry::new("watch-loads", Box::new(Loads(loads.clone())))].into();
    mod_platform::testing::with_mods(mods, || {
        with_game(|game| {
            game.with_turn(|game, lp| {
                game.options.dedicated = Some(Vec::new());
                game.native_level_opened(lp, Dim::Overworld);
                assert!(game.native_lifecycle.epoch().is_some());
                assert_ne!(lp.common.lv.dim(), Dim::End);
                assert!(game.server.levels.0.parked_mut(Dim::End).is_none());
                loads.lock().unwrap().clear();
                let announced = game.server.levels.0.order.clone();

                game.native_level_opened(lp, Dim::End);

                assert!(loads.lock().unwrap().is_empty());
                assert_eq!(game.server.levels.0.order, announced);
                assert!(!game.attachment_indexes.contains_key(&Dim::End));
            });
        });
    });
}

#[test]
#[ignore = "daily"]
fn every_adopted_world_lifetime_gets_a_fresh_identity_even_in_the_same_dimension() {
    with_game(|game| {
        game.with_turn(|game, lp| {
            let (dim, before) = (lp.common.lv.dim(), lp.common.lv.instance_id());

            game.adopt_level_dim(lp, dim).unwrap();

            assert_eq!(lp.common.lv.dim(), dim);
            assert_ne!(lp.common.lv.instance_id(), before);
        });
    });
}

#[test]
#[ignore = "daily"]
fn adopting_a_dimension_that_is_already_open_is_refused_before_anything_changes() {
    with_game(|game| {
        game.with_turn(|game, lp| {
            game.enter_level(lp, Dim::Nether).unwrap();
            game.enter_level(lp, Dim::Overworld).unwrap();
            let (dim, before) = (lp.common.lv.dim(), lp.common.lv.instance_id());

            assert!(game.adopt_level_dim(lp, Dim::Nether).is_err());

            assert_eq!(lp.common.lv.dim(), dim);
            assert_eq!(lp.common.lv.instance_id(), before);
            assert!(game.server.levels.0.parked_mut(Dim::Nether).is_some());
        });
    });
}
