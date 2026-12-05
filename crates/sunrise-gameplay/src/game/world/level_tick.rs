//! The level tick: what `Game::tick` runs after the local player's own update (`tick_world`),
//! and the mob batch inside it (`tick_mobs`). Entities other than mobs tick from their own files;
//! `ordered_tick.rs` interleaves orbs, primed TNT and falling blocks by join order.
use super::tick_schedule::{LEGACY_LEVEL_SCHEDULE, LegacyPhase, LegacyStep};
use super::*;

impl crate::game::ServerGame<'_> {
    /// What the tick runs after the local player's own update: effects, the
    /// world's entities and blocks, and the network hub.
    pub fn tick_world(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        running: bool,
    ) -> Result<()> {
        let mut sent = None;
        for phase in LEGACY_LEVEL_SCHEDULE {
            let steps = match phase {
                LegacyPhase::Always(steps) => steps,
                LegacyPhase::Running(steps) if running => steps,
                LegacyPhase::Frozen(steps) if !running => steps,
                _ => continue,
            };
            for &step in *steps {
                match step {
                    LegacyStep::PrepareLevel => {
                        span("mods_joins_flush", || self.native_joins_flush(lp, false, 0));
                        span("share_spawn_conditions", || self.share_spawn_conditions(lp));
                        sunrise_sim::mobs::sulfur_cube::set_tnt_explodes(
                            self.common
                                .ui
                                .rules
                                .bool_at(sunrise_game_data::gamerules::vanilla::TNT_EXPLODES),
                        );
                        self.update_chunk_tickets(lp);
                        self.score_destroyed_entities(lp);
                    }
                    LegacyStep::Effects => {
                        sunrise_level::spans::time("tick_effects", || {
                            self.tick_effects(lp, running)
                        });
                    }
                    LegacyStep::PlayerUsing => {
                        lp.pl.shield_cooldown = lp.pl.shield_cooldown.saturating_sub(1);
                        lp.common.pl.cooldowns.tick();
                        sunrise_level::spans::time("tick_using", || {
                            crate::rng_count::in_consumer(
                                crate::rng_count::Consumer::PlayerUsing,
                                || self.tick_using_server(lp),
                            )
                        });
                    }
                    LegacyStep::PostprocessChunks => {
                        sunrise_level::spans::time("postprocess_chunks", || {
                            self.postprocess_chunks(lp)
                        })?;
                    }
                    LegacyStep::Blocks => {
                        sunrise_level::spans::time("tick_lan_packets", || {
                            crate::rng_count::in_consumer(
                                crate::rng_count::Consumer::LanPackets,
                                || self.tick_lan_packets(lp),
                            )
                        });
                        sent = sunrise_level::spans::time("tick_blocks", || self.tick_blocks(lp))?;
                        span("mods_joins_flush", || self.native_joins_flush(lp, false, 0));
                    }
                    LegacyStep::DragonFight => {
                        if self.owns_fight(lp.common.lv.dim())
                            && self.fight_ticks(lp, lp.common.lv.dim())
                        {
                            span("tick_dragon_fight", || self.tick_fight(lp));
                            span("mods_joins_flush", || self.native_joins_flush(lp, false, 0));
                        }
                    }
                    LegacyStep::MarkLanUpdates => {
                        span("lan_mark_synced", || self.lan_mark_synced(lp));
                    }
                    LegacyStep::EntityTickCutoff => {
                        self.server.ticked_entities_through = self.server.next_entity;
                    }
                    LegacyStep::SaveFrozenChunks => {
                        span("save_chunks_eagerly", || self.save_chunks_eagerly(lp));
                    }
                    LegacyStep::BeginOrderedTicks => {
                        self.begin_ordered_ticks(lp);
                    }
                    LegacyStep::Paintings => {
                        sunrise_level::spans::time("tick_paintings", || self.tick_paintings(lp));
                    }
                    LegacyStep::ItemFrames => {
                        sunrise_level::spans::time("tick_item_frames", || {
                            self.tick_item_frames(lp)
                        });
                    }
                    LegacyStep::ExplicitKnots => {
                        self.tick_explicit_knots(lp);
                    }
                    LegacyStep::SummonedEyes => {
                        self.tick_summoned_eyes(lp);
                    }
                    LegacyStep::OrderedBefore(batch) => {
                        self.ordered_before(lp, batch)?;
                    }
                    LegacyStep::ArmorStands => {
                        sunrise_level::spans::time("tick_armor_stands", || {
                            self.begin_armor_stand_ticks(lp)
                        })?;
                    }
                    LegacyStep::Cushions => {
                        sunrise_level::spans::time("tick_cushions", || self.tick_cushions(lp));
                    }
                    LegacyStep::VehiclePortals => {
                        span("portal_arrivals", || self.land_portal_arrivals(lp));
                        span("vehicle_portals", || self.handle_vehicle_portals(lp));
                    }
                    LegacyStep::Boats => {
                        sunrise_level::spans::time("tick_boats", || self.tick_boats(lp));
                    }
                    LegacyStep::Carts => {
                        sunrise_level::spans::time("tick_carts", || self.tick_carts(lp));
                    }
                    LegacyStep::VehicleWatch => {
                        self.tick_vehicle_watch(lp);
                    }
                    LegacyStep::Thunder => {
                        let from = self.lan_synced_from(lp);
                        sunrise_level::spans::time("tick_thunder", || {
                            crate::rng_count::in_consumer(
                                crate::rng_count::Consumer::Thunder,
                                || self.tick_thunder(lp),
                            )
                        });
                        self.lan_synced_since(lp, from);
                    }
                    LegacyStep::Lecterns => {
                        sunrise_level::spans::time("tick_lecterns", || self.tick_lecterns(lp));
                    }
                    LegacyStep::MapsAndCompasses => {
                        sunrise_level::spans::time("tick_maps", || self.tick_maps(lp));
                        self.tick_lodestone_compasses(lp);
                    }
                    LegacyStep::Bolts => {
                        sunrise_level::spans::time("tick_bolts", || self.server_tick_bolts(lp));
                    }
                    LegacyStep::Fishing => {
                        sunrise_level::spans::time("tick_fishing", || self.tick_fishing(lp));
                    }
                    LegacyStep::Tridents => {
                        sunrise_level::spans::time("tick_tridents", || self.tick_tridents(lp));
                    }
                    LegacyStep::Rockets => {
                        sunrise_level::spans::time("tick_rockets", || self.tick_rockets(lp));
                    }
                    LegacyStep::OminousItemSpawners => {
                        sunrise_level::spans::time("tick_ominous_item_spawners", || {
                            self.tick_ominous_item_spawners(lp)
                        });
                    }
                    LegacyStep::HandleEntityPortals => {
                        sunrise_level::spans::time("entity_portals", || {
                            self.handle_entity_portals(lp);
                            self.handle_end_gateway_portals(lp);
                        });
                    }
                    LegacyStep::Items => {
                        sunrise_level::spans::time("tick_items", || self.tick_items(lp));
                    }
                    LegacyStep::AfterItems => {
                        if self.common.is_logical_server() {
                            span("hoppers_catch_items", || self.hoppers_catch_items(lp));
                        }
                        // Merged, burnt, despawned or picked up.
                        span("mods_leaves_flush", || self.native_leaves_flush(lp));
                        span("mods_joins_flush", || self.native_joins_flush(lp, false, 0));
                        sunrise_level::spans::time("touch_arrows", || self.touch_arrows(lp));
                    }
                    LegacyStep::LoadEntitiesAndVehicle => {
                        sunrise_level::spans::time("spawn_loaded_entities", || {
                            self.spawn_loaded_entities(lp)
                        });
                        // The ride the player's file names, once the vehicle is in the world.
                        self.restore_root_vehicle(lp);
                    }
                    LegacyStep::Mobs => {
                        sunrise_level::spans::time("tick_mobs", || self.tick_mobs(lp))?;
                        // Dead, despawned or gone into a hive.
                        span("mods_leaves_flush", || self.native_leaves_flush(lp));
                    }
                    LegacyStep::ContainerViewers => {
                        sunrise_level::spans::time("recheck_golem_openers", || {
                            self.recheck_golem_openers(lp)
                        });
                        span("mod_viewers", || self.tick_mod_container_viewers(lp));
                    }
                    LegacyStep::General => {
                        sunrise_level::spans::time("tick_general", || self.tick_general(lp))?;
                    }
                    LegacyStep::OrderedRemainder => {
                        self.run_ordered_ticks(lp, sunrise_sim::join_seq::JoinSeq::MAX, false)?;
                    }
                    LegacyStep::Experience => {
                        sunrise_level::spans::time("tick_experience", || self.tick_experience(lp));
                        // Merged, despawned or picked up.
                        span("mods_leaves_flush", || self.native_leaves_flush(lp));
                    }
                    LegacyStep::ResolveEntityPortals => {
                        sunrise_level::spans::time("entity_portals", || {
                            self.find_entity_portals(lp);
                            self.resolve_arrivals(lp);
                        });
                    }
                    LegacyStep::FlushEntityChanges => {
                        span("mods_joins_flush", || self.native_joins_flush(lp, false, 0));
                        span("mods_leaves_flush", || self.native_leaves_flush(lp));
                    }
                    LegacyStep::PublishLan => {
                        // Hold block changes made after the block broadcast until the next tick (#8430).
                        if let Some(sent_blocks) = sent
                            && let Some(log) = lp.common.lv.world.block_log.as_mut()
                        {
                            lp.common.lv.world.block_log_held =
                                log.split_off(sent_blocks.min(log.len()));
                        }
                        sunrise_level::spans::time("tick_lan", || self.tick_lan(lp, false));
                        let held = std::mem::take(&mut lp.common.lv.world.block_log_held);
                        if let Some(log) = lp.common.lv.world.block_log.as_mut() {
                            log.extend(held);
                        }
                    }
                    LegacyStep::Sleep => {
                        sunrise_level::spans::time("tick_sleep", || self.tick_sleep(lp));
                        span("sleep_status", || self.announce_sleep_status(lp));
                        span("sleep_status", || self.free_left_beds(lp));
                    }
                    LegacyStep::End => {
                        sunrise_level::spans::time("tick_end", || self.tick_end(lp))?;
                        sunrise_level::spans::time("end_gateways", || {
                            self.find_end_gateway_portals(lp);
                            self.resolve_end_gateway_arrivals(lp)
                        })?;
                        span("end_gateways", || self.keep_gateway_destinations(lp));
                    }
                    LegacyStep::OrderedLate => {
                        self.run_ordered_ticks(lp, sunrise_sim::join_seq::JoinSeq::MAX, true)?;
                    }
                    LegacyStep::LateWindPushes => {
                        span("late_wind_pushes", || self.apply_late_wind_pushes(lp));
                    }
                    LegacyStep::AdvanceOrderedLateCutoff => {
                        // Preserve the late-pass boundary on frozen ticks too.
                        self.server.ordered.late_from = sunrise_sim::join_seq::JoinSeq::upcoming();
                    }
                    LegacyStep::MovingPistons => {
                        sunrise_level::spans::time("tick_moving_pistons", || {
                            crate::rng_count::in_consumer(
                                crate::rng_count::Consumer::MovingPistons,
                                || self.tick_moving_pistons(lp),
                            )
                        })?;
                    }
                    LegacyStep::BlockEntities => {
                        sunrise_level::spans::time("tick_block_entities", || {
                            crate::rng_count::in_consumer(
                                crate::rng_count::Consumer::BlockEntities,
                                || self.tick_block_entities(lp),
                            )
                        })?;
                    }
                    LegacyStep::Sculk => {
                        let _rng =
                            crate::rng_count::guard_consumer(crate::rng_count::Consumer::Sculk);
                        sunrise_level::spans::time("tick_sculk_entities", || {
                            self.tick_sculk_entities(lp)
                        });
                        sunrise_level::spans::time("tick_sculk_blocks", || {
                            self.tick_sculk_blocks(lp)
                        })?;
                    }
                    LegacyStep::BlockEntityServers => {
                        sunrise_level::spans::time("tick_block_entity_servers", || {
                            crate::rng_count::in_consumer(
                                crate::rng_count::Consumer::BlockEntityServers,
                                || self.tick_block_entity_servers(lp),
                            )
                        });
                        // A conduit's hurt teleports an enderman now (`Enderman.hurtServer`).
                        span("settle_hurt_teleports", || {
                            crate::rng_count::in_consumer(
                                crate::rng_count::Consumer::ConduitHurtTeleports,
                                || self.settle_hurt_teleports(lp),
                            )
                        })?;
                    }
                    LegacyStep::ClearPendingEntities => {
                        // Entity loading follows every block entity ticker, even on a frozen level.
                        lp.common.lv.world.entities_pending.clear();
                    }
                    LegacyStep::GameTests => {
                        span("tick_game_tests", || self.tick_game_tests(lp));
                    }
                    LegacyStep::PublishBossBars => {
                        span("publish_boss_bars", || self.publish_boss_bars(lp));
                    }
                    LegacyStep::LanNoteJoined => {
                        sunrise_level::spans::time("lan_note_joined", || self.lan_note_joined(lp));
                    }
                }
            }
        }
        Ok(())
    }

    pub fn tick_mobs(&mut self, lp: &mut crate::game::server_side::ServerTurn) -> Result<()> {
        self.tick_creatures(lp)?;
        if !self.common.entity_attachments.is_empty() {
            self.prune_entity_attachments(lp);
        }
        self.refresh_stand_and_dragon_equipment_attributes(lp);
        self.position_rider(lp);
        self.tick_player_stat_counters(lp);
        self.tick_scoreboard(lp);
        self.load_bossbars();
        self.common.player_border(&mut lp.common);
        self.border_damage(lp);
        self.tick_advancements(lp);
        Ok(())
    }
}

use sunrise_gameplay_common::game::mounts_common::MountsCommonGameExt1 as _;
