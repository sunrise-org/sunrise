//! `Holder::Server` over a world's life: hooks, dimensions, block callbacks, aborts and reopening.
use crate::game::ServerGame;
use crate::game::native_entity_refs::tests::with_game_at;
use crate::game::server_side::{ServerAt, ServerTurn};
use crate::game::world_loading::{PreparedWorld, WorldRequest};
use mod_api::{
    AttachmentCodec, AttachmentDescriptor, AttachmentError, AttachmentKey, Holder, Hooks, Mods,
    ServerHost,
};
use std::path::Path;
use sunrise_core::nbt::Tag;
use sunrise_core::prepared_test_support::{SERVER_INPUTS, WORLDGEN_INPUTS};
use sunrise_gameplay_common::game::native_lifecycle_common::NativeLifecycleCommonGameExt1 as _;
use sunrise_gameplay_common::game::{Dim, transactions::TransactionsGameExt as _};

const CODEC: AttachmentCodec<i32> = AttachmentCodec {
    encode: |n, _| Ok(Some([("n".into(), Tag::Int(*n))].into())),
    decode: |c, _| match c.get(&"n".into()) {
        Some(Tag::Int(n)) => Ok(*n),
        _ => Err(AttachmentError::Decode),
    },
};

/// Counts the world's openings in its server map, at the first server hook.
struct CountOpens;
#[mod_api::__subscriptions]
impl Hooks for CountOpens {
    fn register(&self, r: &mut dyn mod_api::Registrar, _: &mod_api::RegistrationContext) {
        r.register_attachment_type(
            AttachmentDescriptor::new("server_test:count", || 0i32).serialize(CODEC),
        )
        .unwrap();
    }
    fn server_about_to_start(
        &self,
        host: &mut dyn ServerHost,
        _: &mut mod_api::ServerAboutToStartEvent,
    ) {
        let opens = key().get(host, Holder::Server, |n| *n).unwrap();
        key().set(host, Holder::Server, opens + 1).unwrap();
    }
}

fn key() -> AttachmentKey<i32> {
    mod_api::testing::attachment_key("server_test", "count")
}

fn count(g: &mut ServerGame<'_>, lp: &mut ServerTurn) -> Result<Option<i32>, AttachmentError> {
    key().get_existing(&mut ServerAt { g, lp }, Holder::Server, |n| n.copied())
}

fn with_counter(f: impl FnOnce(&mut ServerGame<'_>, &mut ServerTurn)) {
    let mods: Mods = vec![mod_api::ModEntry::new("server_test", Box::new(CountOpens))].into();
    let root = crate::prepared_test_root::prepared_root(&[SERVER_INPUTS, WORLDGEN_INPUTS]);
    mod_platform::testing::with_mods(mods, || {
        with_game_at(root, |game| {
            game.with_turn(|game, lp| {
                game.join_world_rest().unwrap();
                f(game, lp);
            })
        })
    });
}

fn prepare(game: &mut ServerGame<'_>, dir: &Path) -> PreparedWorld {
    let rules = game.common.level.rule_registry.clone();
    let mut request = WorldRequest::new("w", Some("w"), Some(1), false, None, rules).unwrap();
    request.save_root = dir.to_path_buf();
    game.prepare_world_and_rules(request).unwrap()
}

/// Vanilla's `MinecraftServer.getDataStorage` is there from the constructor, is written by
/// `saveAllChunks` and is closed by `stopServer`: so a write in the first hook lives through the
/// open, is saved with the world, and is read back by the next open's first hook.
#[test]
#[ignore = "daily"]
fn a_write_in_the_first_hook_is_saved_and_read_by_the_next_open() {
    with_counter(|game, lp| {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("data/sunrise/server_attachments.dat");
        for opens in 1..=2 {
            let prepared = prepare(game, dir.path());
            assert_eq!(count(game, lp), Err(AttachmentError::MissingHolder));
            game.begin_world_open(lp, &prepared, true);
            assert_eq!(count(game, lp), Ok(Some(opens)));
            game.finish_open_world(lp, prepared).unwrap();
            assert_eq!(count(game, lp), Ok(Some(opens)));
            assert_eq!(file.exists(), opens > 1);
            game.save_game(lp).unwrap();
            assert!(file.exists());
            game.close_loaded_levels_for_stop(lp);
            game.native_lifecycle_world_closed(lp);
            game.finish_close_world_server().unwrap();
        }
        assert_eq!(count(game, lp), Err(AttachmentError::MissingHolder));
    });
}

/// One transaction writes the map from two dimensions and from the level host a block callback
/// gets, in either order; an abort puts back what was there before the first of them.
#[test]
#[ignore = "daily"]
fn an_abort_restores_the_one_map_whichever_host_wrote_it_first() {
    with_counter(|game, lp| {
        let dir = tempfile::tempdir().unwrap();
        let root = game.server.session.0.install_fixture_root(dir.path());
        game.server.attachments.0.open(&root);
        key()
            .set(&mut ServerAt { g: game, lp }, Holder::Server, 7)
            .unwrap();
        let overworld = game.server_level(lp, Dim::Overworld.id()).unwrap();
        let block_write = |game: &mut ServerGame<'_>, lp: &mut ServerTurn, n: i32| {
            game.with_level_access(lp, false, |_, level, _| {
                key().set_in(level, Holder::Server, n).unwrap();
            });
        };
        let hook_write = |game: &mut ServerGame<'_>, lp: &mut ServerTurn, n: i32| {
            key()
                .set(&mut ServerAt { g: game, lp }, Holder::Server, n)
                .unwrap();
        };
        game.set_root_dim(lp, Dim::Nether).unwrap();
        for block_first in [true, false] {
            let aborted = game.storage_transaction(lp, |game, lp, _| {
                if block_first {
                    block_write(game, lp, 8);
                } else {
                    hook_write(game, lp, 8);
                }
                game.in_handle_level(lp, overworld, (), (), |game, lp| {
                    assert_eq!(lp.common.lv.dim(), Dim::Overworld);
                    assert_eq!(count(game, lp), Ok(Some(8)));
                    hook_write(game, lp, 9);
                    block_write(game, lp, 10);
                    Ok(())
                })
                .unwrap();
                // A child that commits hands its undo to the parent, which already has an older one.
                game.storage_transaction(lp, |game, lp, _| {
                    hook_write(game, lp, 11);
                    Ok::<(), ()>(())
                })
                .unwrap();
                assert_eq!(count(game, lp), Ok(Some(11)));
                Err::<(), ()>(())
            });
            assert!(aborted.is_err());
            assert_eq!(count(game, lp), Ok(Some(7)));
        }
        // The first write in a child: its commit must reach the parent's abort.
        let aborted = game.storage_transaction(lp, |game, lp, _| {
            game.storage_transaction(lp, |game, lp, _| {
                block_write(game, lp, 12);
                Ok::<(), ()>(())
            })
            .unwrap();
            Err::<(), ()>(())
        });
        assert!(aborted.is_err());
        assert_eq!(count(game, lp), Ok(Some(7)));
        assert!(
            !lp.common
                .lv
                .world
                .attachment_syncs
                .contains(&Holder::Server)
        );
    });
}
