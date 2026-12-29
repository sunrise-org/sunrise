//! #968/#3720: crack effects wait for commit; explicit block-update requests survive abort.
use crate::game::native_entity_refs::tests::with_game;
use mod_api::{HostTransaction, TransactionError};
use std::sync::Arc;
use sunrise_gameplay_common::game::chat_common::ChatCommonGameExt1 as _;
use sunrise_level::chunk::Chunk;

#[test]
#[ignore = "daily"]
fn crack_packets_wait_for_root_commit_and_preserve_fifo() {
    use crate::game::native_guest_turn_tests::with_guests;
    use sunrise_protocol::{buf::Reader, packets::play::Clientbound};
    use sunrise_sim::lan::{Out, PlayerSender};
    with_guests(|game| {
        game.with_turn(|game, lp| {
            game.options.dedicated = Some(Vec::new());
            lp.common
                .lv
                .world
                .chunks
                .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
            let (tx, rx) = std::sync::mpsc::channel();
            game.server
                .lan
                .as_mut()
                .unwrap()
                .hub
                .update_guest(12, |guest| {
                    guest.sender = PlayerSender::new(tx, Arc::default());
                })
                .unwrap();
            let level = game.level(lp, lp.common.lv.dim().id()).unwrap();
            let host: &mut dyn mod_api::ServerHost = &mut game.at(lp);
            let aborted: Result<(), TransactionError<()>> = host.transaction(|host, _| {
                host.transaction(|host, _| {
                    assert!(level.set_break_progress(host, -7, [1, 64, 1], 2));
                    Ok::<_, ()>(())
                })
                .unwrap();
                assert!(rx.try_recv().is_err());
                Err(())
            });
            assert!(aborted.is_err());
            assert!(rx.try_recv().is_err());
            let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let host: &mut dyn mod_api::ServerHost = &mut game.at(lp);
                let _: Result<(), TransactionError<()>> = host.transaction(|host, _| {
                    assert!(level.set_break_progress(host, -7, [1, 64, 1], 4));
                    assert!(rx.try_recv().is_err());
                    panic!("abort crack transaction");
                });
            }));
            assert!(panic.is_err());
            assert!(rx.try_recv().is_err());
            let host: &mut dyn mod_api::ServerHost = &mut game.at(lp);
            host.transaction(|host, _| {
                assert!(level.set_break_progress(host, -7, [1, 64, 1], 1));
                host.transaction(|host, _| {
                    assert!(level.set_break_progress(host, -7, [1, 64, 1], 6));
                    Ok::<_, ()>(())
                })
                .unwrap();
                assert!(level.set_break_progress(host, -7, [1, 64, 1], -1));
                assert!(rx.try_recv().is_err());
                Ok::<_, ()>(())
            })
            .unwrap();
            let stages: Vec<_> = rx
                .try_iter()
                .map(|out| {
                    let Out::Packet(body) = out else {
                        panic!("expected packet")
                    };
                    let mut reader = Reader::new(&body);
                    let id = reader.varint().unwrap();
                    let Clientbound::BlockDestruction(packet) =
                        Clientbound::decode(id, reader.rest()).unwrap()
                    else {
                        panic!("expected crack packet")
                    };
                    assert_eq!(packet.id, -7);
                    assert_eq!(packet.pos, [1, 64, 1]);
                    packet.progress
                })
                .collect();
            assert_eq!(stages, [1, 6, 255]);
        })
    });
}

#[test]
#[ignore = "daily"]
fn break_progress_waits_for_commit_but_explicit_block_updates_survive_abort() {
    use crate::game::native_guest_turn_tests::with_guests;
    use sunrise_protocol::{buf::Reader, packets::play::Clientbound};
    use sunrise_sim::lan::{Out, PlayerSender};
    with_guests(|game| {
        game.with_turn(|game, lp| {
            game.options.dedicated = Some(Vec::new());
            lp.common
                .lv
                .world
                .chunks
                .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
            lp.common.lv.world.block_log = Some(Vec::new());
            let (tx, rx) = std::sync::mpsc::channel();
            game.server
                .lan
                .as_mut()
                .unwrap()
                .hub
                .update_guest(12, |guest| {
                    guest.sender = PlayerSender::new(tx, Arc::default());
                })
                .unwrap();
            let drain_cracks = || -> Vec<([i32; 3], u8)> {
                rx.try_iter()
                    .filter_map(|out| {
                        let Out::Packet(body) = out else {
                            return None;
                        };
                        let mut reader = Reader::new(&body);
                        let id = reader.varint().unwrap();
                        match Clientbound::decode(id, reader.rest()).unwrap() {
                            Clientbound::BlockDestruction(packet) if packet.id == -7 => {
                                Some((packet.pos, packet.progress))
                            }
                            _ => None,
                        }
                    })
                    .collect()
            };
            let level = game.level(lp, lp.common.lv.dim().id()).unwrap();
            let host: &mut dyn mod_api::ServerHost = &mut game.at(lp);
            let aborted: Result<(), TransactionError<()>> = host.transaction(|host, _| {
                assert!(level.set_break_progress(host, -7, [1, 64, 1], 3));
                assert!(level.send_block_updated(host, [2, 64, 2]));
                Err(())
            });
            assert!(aborted.is_err());
            assert!(drain_cracks().is_empty(), "no crack after abort");
            assert!(
                lp.common
                    .lv
                    .world
                    .block_log
                    .as_ref()
                    .unwrap()
                    .contains(&(2, 64, 2))
            );

            let host: &mut dyn mod_api::ServerHost = &mut game.at(lp);
            host.transaction(|host, _| {
                assert!(level.set_break_progress(host, -7, [1, 64, 1], 3));
                assert!(level.send_block_updated(host, [2, 64, 2]));
                Ok::<_, ()>(())
            })
            .unwrap();
            assert_eq!(drain_cracks(), [([1, 64, 1], 3)]);
            assert_eq!(
                lp.common.lv.world.block_log.as_ref().unwrap(),
                &vec![(2, 64, 2)]
            );

            // Outside a transaction the crack is cleared at once (any stage outside 0..10).
            assert!(game.level_set_break_progress(lp, level, -7, [1, 64, 1], -1));
            assert_eq!(drain_cracks(), [([1, 64, 1], 255)]);
        })
    });
}

#[test]
#[ignore = "daily"]
fn bone_meal_on_an_invalid_block_changes_nothing() {
    with_game(|game| {
        game.with_turn(|game, lp| {
            game.options.dedicated = Some(Vec::new());
            lp.common
                .lv
                .world
                .chunks
                .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
            let stone = game
                .pack
                .assets
                .registry
                .default_state("minecraft:stone")
                .unwrap();
            lp.common.lv.world.set(5, 64, 5, stone).unwrap();
            lp.common.lv.world.modified.clear();
            let level = game.level(lp, lp.common.lv.dim().id()).unwrap();
            assert!(!game.level_bone_meal(lp, level, [5, 64, 5]));
            assert!(!game.level_bone_meal(lp, level, [100_000, 64, 0]));
            assert_eq!(lp.common.lv.world.block(5, 64, 5), stone);
            assert!(lp.common.lv.world.modified.is_empty());
        })
    });
}

#[test]
#[ignore = "daily"]
fn biome_writes_roll_back_and_only_the_root_commit_notifies_clients() {
    use crate::game::native_guest_turn_tests::with_guests;
    use sunrise_sim::lan::PlayerSender;

    with_guests(|game| {
        game.with_turn(|game, lp| {
            game.options.dedicated = Some(Vec::new());
            lp.common
                .lv
                .world
                .chunks
                .insert((0, 0), Arc::new(Chunk::empty(0, 0)));
            lp.common.lv.world.modified.clear();
            lp.common.lv.world.dirty_sections.clear();
            let (tx, rx) = std::sync::mpsc::channel();
            game.server
                .lan
                .as_mut()
                .unwrap()
                .hub
                .update_guest(12, |guest| {
                    guest.sender = PlayerSender::new(tx, Arc::default());
                    guest.sent_chunks.insert((0, 0));
                })
                .unwrap();
            let level = game.level(lp, lp.common.lv.dim().id()).unwrap();
            let pos = [0, 64, 0];
            let old = 0_u16;
            assert_eq!(lp.common.lv.world.chunks[&(0, 0)].biome(0, 64, 0), 0);
            let target = 1_u16;
            let name = world_biomes!(game).list[usize::from(target)].name.clone();
            let old_name = world_biomes!(game).list[usize::from(old)].name.clone();
            let host: &mut dyn mod_api::ServerHost = &mut game.at(lp);
            let aborted: Result<(), TransactionError<()>> = host.transaction(|host, _| {
                assert!(level.set_biome(host, pos, &name));
                assert!(rx.try_recv().is_err());
                host.transaction(|host, _| {
                    assert!(level.set_biome(host, [1, 64, 0], &name));
                    Ok::<_, ()>(())
                })
                .unwrap();
                assert!(
                    !level.set_biome(host, pos, &name),
                    "an unchanged block is refused"
                );
                Err(())
            });
            assert!(aborted.is_err());
            assert_eq!(lp.common.lv.world.chunks[&(0, 0)].biome(0, 64, 0), 0);
            assert_eq!(lp.common.lv.world.chunks[&(0, 0)].biome(1, 64, 0), 0);
            assert!(lp.common.lv.world.modified.is_empty());
            assert!(lp.common.lv.world.dirty_sections.is_empty());
            assert!(rx.try_recv().is_err());

            let host: &mut dyn mod_api::ServerHost = &mut game.at(lp);
            host.transaction(|host, _| {
                assert!(level.set_biome(host, pos, &name));
                let inner: Result<(), TransactionError<()>> = host.transaction(|host, _| {
                    assert!(level.set_biome(host, pos, &old_name));
                    assert!(level.set_biome(host, [1, 64, 0], &name));
                    Err(())
                });
                assert!(inner.is_err());
                assert_eq!(level.biome_at(host, pos).as_deref(), Some(name.as_str()));
                assert_eq!(
                    level.biome_at(host, [1, 64, 0]).as_deref(),
                    Some(old_name.as_str()),
                    "the neighbour in the same quart kept its own biome"
                );
                host.transaction(|host, _| {
                    assert!(level.set_biome(host, pos, &old_name));
                    assert!(level.set_biome(host, [3, 67, 3], &name));
                    Ok::<_, ()>(())
                })
                .unwrap();
                assert!(rx.try_recv().is_err());
                Ok::<_, ()>(())
            })
            .unwrap();
            assert_eq!(lp.common.lv.world.chunks[&(0, 0)].biome(3, 67, 3), target);
            assert_eq!(lp.common.lv.world.chunks[&(0, 0)].biome(0, 64, 0), old);
            assert!(lp.common.lv.world.modified.contains(&(0, 0)));
            assert!(!lp.common.lv.world.dirty_sections.is_empty());
            let sunrise_sim::lan::Out::Packet(body) = rx.try_recv().unwrap() else {
                panic!("expected a biome packet");
            };
            let mut reader = sunrise_protocol::buf::Reader::new(&body);
            let id = reader.varint().unwrap();
            let packet =
                sunrise_protocol::packets::play::Clientbound::decode(id, reader.rest()).unwrap();
            let sunrise_protocol::packets::play::Clientbound::ChunksBiomes(packet) = packet else {
                panic!("expected biome contents");
            };
            assert_eq!(packet.chunks.len(), 1);
            assert_eq!(packet.chunks[0].pos, [0, 0]);
            let sections = packet.chunks[0].biomes(24, 8).unwrap();
            // Y = 64 is section 8 above min-y -64, so the block is local (3, 3, 3).
            assert_eq!(sections[8].get(3 << 8 | 3 << 4 | 3), 1);
            assert_eq!(sections[8].get(3 << 8 | 3 << 4 | 2), 0);
            assert_eq!(sections[8].get(0), 0);
            assert_eq!(sections[0].get(0), 0);
            assert!(rx.try_recv().is_err(), "one biome notification per column");
        })
    });
}

#[test]
#[ignore = "daily"]
fn fillbiome_changes_exactly_the_blocks_of_an_unaligned_box() {
    use crate::game::server_side::commands_server::clone_writes_tests::run;
    with_game(|game| {
        game.with_turn(|game, lp| {
            for x in 0..2 {
                lp.common
                    .lv
                    .world
                    .chunks
                    .insert((x, 0), Arc::new(Chunk::empty(x, 0)));
            }
            game.build_registries();
            let untouched = Arc::clone(&lp.common.lv.world.chunks[&(0, 0)].sections[0]);
            let target = world_biomes!(game).id("minecraft:desert");
            let first = world_biomes!(game).name(0).to_owned();
            assert_ne!(target, 0);
            let (ok, said) = game.as_console(lp, |game, lp| {
                run(game, lp, "fillbiome 17 65 6 13 62 5 minecraft:desert")
            });
            assert!(ok, "{said:?}");
            assert_eq!(
                said.as_deref(),
                Some("40 biome entry/entries set between 13, 62, 5 and 17, 65, 6")
            );
            for x in 0..32 {
                for y in 56..72 {
                    for z in 0..16 {
                        let inside = (13..=17).contains(&x)
                            && (62..=65).contains(&y)
                            && (5..=6).contains(&z);
                        assert_eq!(
                            lp.common.lv.world.biome_at(x, y, z),
                            Some(if inside { target } else { 0 }),
                            "{x} {y} {z}"
                        );
                    }
                }
            }
            assert!(Arc::ptr_eq(
                &untouched,
                &lp.common.lv.world.chunks[&(0, 0)].sections[0]
            ));
            // Only the replaced biome counts, and a box with none of it changes nothing.
            let refill = format!("fillbiome 13 62 5 18 65 6 {first} replace minecraft:desert");
            let (ok, said) = game.as_console(lp, |game, lp| run(game, lp, &refill));
            assert!(ok && said.as_ref().unwrap().contains("40"), "{said:?}");
            assert_eq!(lp.common.lv.world.biome_at(13, 62, 5), Some(0));
            assert!(!game.as_console(lp, |game, lp| run(game, lp, &refill)).0);
        })
    });
}

#[test]
#[ignore = "daily"]
fn biome_negative_min_y_and_unwind_restore_without_publication() {
    use crate::game::native_guest_turn_tests::with_guests;
    use sunrise_sim::lan::PlayerSender;
    with_guests(|game| {
        game.with_turn(|game, lp| {
            game.options.dedicated = Some(Vec::new());
            // The block written below has no biome in its saved chunk, and reads as biome 0.
            let mut chunk = Chunk::empty(-1, -1);
            let block = sunrise_level::chunk::index(-1, -64, -1);
            Arc::make_mut(&mut chunk.sections[0]).biomes.unset(block, 0);
            lp.common.lv.world.chunks.insert((-1, -1), Arc::new(chunk));
            lp.common.lv.world.modified.clear();
            lp.common.lv.world.dirty_sections.clear();
            let (tx, rx) = std::sync::mpsc::channel();
            game.server
                .lan
                .as_mut()
                .unwrap()
                .hub
                .update_guest(12, |guest| {
                    guest.sender = PlayerSender::new(tx, Arc::default());
                    guest.sent_chunks.insert((-1, -1));
                })
                .unwrap();
            assert_eq!(lp.common.lv.world.bottom_y(), -64);
            assert_eq!(lp.common.lv.world.chunks[&(-1, -1)].biome(-1, -64, -1), 0);
            let name = world_biomes!(game).list[1].name.clone();
            let level = game.level(lp, lp.common.lv.dim().id()).unwrap();
            let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let host: &mut dyn mod_api::ServerHost = &mut game.at(lp);
                let _: Result<(), TransactionError<()>> = host.transaction(|host, _| {
                    assert!(!level.set_biome(host, [-1, -65, -1], &name));
                    assert!(!level.set_biome(host, [-1, 320, -1], &name));
                    assert!(level.set_biome(host, [-1, -64, -1], &name));
                    assert_eq!(
                        level.biome_at(host, [-1, -64, -1]).as_deref(),
                        Some(name.as_str())
                    );
                    assert!(rx.try_recv().is_err());
                    panic!("abort biome transaction");
                });
            }));
            assert!(panic.is_err());
            let restored = &lp.common.lv.world.chunks[&(-1, -1)];
            assert_eq!(restored.biome(-1, -64, -1), 0);
            assert_eq!(restored.sections[0].biomes.value(block), None);
            assert!(lp.common.lv.world.modified.is_empty());
            assert!(lp.common.lv.world.dirty_sections.is_empty());
            assert!(rx.try_recv().is_err());
        })
    });
}

use sunrise_gameplay_common::game::SideGame as _;
use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt1 as _;
