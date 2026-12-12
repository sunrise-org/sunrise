//! Save visibility while authoritative rows are lent out.
use super::*;
use sunrise_sim::{
    save::{
        handoff::OccurrenceOwner,
        ownership::{OccPath, OccurrenceRef, RecordGen, RegionFolder, SaveFile},
    },
    store::codec::{Provenance, RecordOrigin, SectionLedger},
};

/// A load tree after feature-disabled branches have been removed.
pub struct StagedEntityTree(Tag);

impl StagedEntityTree {
    pub(in crate::game) fn tag(&self) -> &Tag {
        &self.0
    }
    /// The staged tag, for what a caller sets after staging (a spawner's yaw).
    pub(in crate::game) fn tag_mut(&mut self) -> &mut Tag {
        &mut self.0
    }
}

/// What adds a fresh tree, for the notifications that only it sends.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::game) enum FreshTree {
    /// A command or a structure placement: `entities_load` with its one record, and a
    /// lightning bolt's `lightning_strike` with cause `command`.
    Command,
    /// A spawner's `tryAddFreshEntityWithPassengers`: neither, as no record was read from a save
    /// and no command struck.
    Spawner,
}

impl crate::game::ServerGame<'_> {
    pub(in crate::game) fn stage_entity_tree(&self, mut tag: Tag) -> Option<StagedEntityTree> {
        self.retain_feature_eligible_entity_tree(&mut tag)
            .then_some(StagedEntityTree(tag))
    }

    /// Publish just this command, structure placement or spawner spawn (`origin`, which picks
    /// the notifications), not any completed chunk loads still waiting for
    /// `PersistentEntitySectionManager.processPendingLoads`.
    pub(in crate::game) fn spawn_fresh_entity_tree(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: ChunkKey,
        mut tree: StagedEntityTree,
        origin: FreshTree,
    ) {
        let _save_lease = sunrise_gameplay_common::game::transactions::SaveGateLease::enter();
        let mut waiting = std::mem::take(&mut lp.common.lv.world.loaded_entities);
        mark_fresh(&mut tree.0);
        let command = origin == FreshTree::Command;
        self.publish_entity_tree(
            lp,
            key,
            tree,
            sunrise_level::world::EntityLoadReason::Ordinary,
            command,
        );
        if command {
            self.native_entities_load(lp, lp.common.lv.dim().id(), [key.0, key.1], 1);
        }
        waiting.append(&mut lp.common.lv.world.loaded_entities);
        lp.common.lv.world.loaded_entities = waiting;
    }

    /// Spawn the entities of chunks that finished loading.
    pub fn spawn_loaded_entities(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        let _save_lease = sunrise_gameplay_common::game::transactions::SaveGateLease::enter();
        let loaded = std::mem::take(&mut lp.common.lv.world.loaded_entities);
        for (key, tags) in loaded {
            let owns_disk_section = lp.common.lv.persist.hidden_entity_sections.contains(&key);
            let count = tags.len();
            let mut skipped = 0usize;
            let mut disk_rank = 0usize;
            let mut ordinary_rank = 0usize;
            let mut roots = Vec::with_capacity(tags.len());
            let mut reasons = Vec::with_capacity(tags.len());
            let mut check_ranks = Vec::with_capacity(tags.len());
            for pending in tags {
                let (tag, reason) = pending.into_parts();
                if reason == sunrise_level::world::EntityLoadReason::DiskSection {
                    let rank = disk_rank;
                    disk_rank += 1;
                    // Skip worker snapshots once a save already admitted this disk section.
                    if owns_disk_section {
                        skipped += 1;
                        continue;
                    }
                    check_ranks.push(Some(rank));
                } else if reason == sunrise_level::world::EntityLoadReason::Ordinary {
                    let rank = ordinary_rank;
                    ordinary_rank += 1;
                    let check = tag.get(FRESH_ADD).is_none()
                        && tag.get(SAME_LEVEL_MOVE).is_none()
                        && !entity_nbt::uuid(&tag)
                            .is_some_and(|u| lp.common.lv.persist.restored.contains(&u));
                    check_ranks.push(check.then_some(rank));
                } else {
                    check_ranks.push(None);
                }
                roots.push(tag);
                reasons.push(reason);
            }
            let chunk = ChunkPos::new(key.0, key.1);
            let chunk_file = SaveFile::Region {
                dimension: lp.common.lv.dim().id().into(),
                folder: RegionFolder::Entities,
                chunk_x: key.0,
                chunk_z: key.1,
            };
            let (revision, stale_flags): (u64, Vec<bool>) = match self
                .server
                .session
                .0
                .root()
                .ok()
                .and_then(|r| r.ownership())
            {
                Some(ownership) => match ownership.lock() {
                    Ok(world) => {
                        let auth = world.authority();
                        let seq = auth
                            .publications()
                            .last_decided_seq(&chunk_file)
                            .unwrap_or(0);
                        let flags = roots
                            .iter()
                            .zip(&check_ranks)
                            .map(|(tag, check_rank)| {
                                let Some(rank) = *check_rank else {
                                    return false;
                                };
                                let Some(uuid) = entity_nbt::uuid(tag) else {
                                    return false;
                                };
                                let occ = OccurrenceRef {
                                    r#gen: RecordGen {
                                        file: chunk_file.clone(),
                                        seq,
                                    },
                                    path: OccPath::from_slice(&[
                                        u16::try_from(rank).unwrap_or(u16::MAX)
                                    ]),
                                    root_uuid: uuid,
                                };
                                let owner = auth.owner_of_occurrence(&occ);
                                matches!(owner, OccurrenceOwner::Stale)
                                    || (rank != 0
                                        && matches!(owner, OccurrenceOwner::Unmanaged)
                                        && matches!(
                                            auth.owner_of_occurrence(&OccurrenceRef {
                                                path: OccPath::from_slice(&[0]),
                                                ..occ
                                            }),
                                            OccurrenceOwner::Stale
                                        ))
                            })
                            .collect();
                        (seq, flags)
                    }
                    Err(_) => (0, vec![false; roots.len()]),
                },
                None => (0, vec![false; roots.len()]),
            };
            let has_disk_section =
                reasons.contains(&sunrise_level::world::EntityLoadReason::DiskSection);
            let source = Provenance {
                origin: if has_disk_section || owns_disk_section {
                    RecordOrigin::Region {
                        chunk,
                        rev: revision,
                    }
                } else {
                    RecordOrigin::Pending { rev: revision }
                },
                path: OccPath::new(),
            };
            let mut ledger = SectionLedger::<mod_api::EntityId>::new();
            let mut stale_dropped = 0usize;
            let _plan = entity_io::load_entity_tree(
                self,
                lp,
                chunk,
                source,
                revision,
                roots,
                &mut ledger,
                |game, lp, idx, tag| {
                    if stale_flags[idx] {
                        stale_dropped += 1;
                        return entity_io::RootLoad::Dropped;
                    }
                    // A legacy portal tree stays put while the legacy file still lists its landing, or a reopen could land it twice.
                    if game
                        .server
                        .portals
                        .holds_legacy_root(lp.common.lv.dim(), &tag)
                    {
                        return entity_io::RootLoad::Opaque(tag);
                    }
                    let Some(tree) = game.stage_entity_tree(tag) else {
                        return entity_io::RootLoad::Dropped;
                    };
                    game.publish_entity_tree_outcome(lp, key, tree, reasons[idx], true)
                },
            );
            let retained = ledger.drain_chunk(chunk);
            if !retained.is_empty() {
                let unknown = lp.common.lv.persist.unknown.entry(key).or_default();
                for branch in retained {
                    unknown.push(Tag::Compound(branch.tag));
                }
            }
            if skipped == 0 || skipped < count {
                self.native_entities_load(
                    lp,
                    lp.common.lv.dim().id(),
                    [key.0, key.1],
                    count - skipped - stale_dropped,
                );
            }
        }
    }

    /// Install one fixture record through the same metadata and join boundary.
    #[cfg(any(test, feature = "test-support"))]
    pub fn spawn_loaded_entity(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: ChunkKey,
        tag: Tag,
    ) {
        self.spawn_loaded_entity_reason(
            lp,
            key,
            tag,
            sunrise_level::world::EntityLoadReason::Ordinary,
        );
    }

    pub fn spawn_loaded_entity_reason(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: ChunkKey,
        tag: Tag,
        reason: sunrise_level::world::EntityLoadReason,
    ) {
        if let Some(tree) = self.stage_entity_tree(tag) {
            self.publish_entity_tree(lp, key, tree, reason, true);
        }
    }

    fn publish_entity_tree(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: ChunkKey,
        tree: StagedEntityTree,
        reason: sunrise_level::world::EntityLoadReason,
        command: bool,
    ) {
        if let entity_io::RootLoad::Refused(tag) | entity_io::RootLoad::Opaque(tag) =
            self.publish_entity_tree_outcome(lp, key, tree, reason, command)
        {
            lp.common
                .lv
                .persist
                .unknown
                .entry(key)
                .or_default()
                .push(tag);
        }
    }

    fn publish_entity_tree_outcome(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: ChunkKey,
        StagedEntityTree(mut tag): StagedEntityTree,
        reason: sunrise_level::world::EntityLoadReason,
        command: bool,
    ) -> entity_io::RootLoad {
        let player_uuid = self.common.level.player_uuid;
        // Migrate legacy offline-profile owner UUIDs on load so the next chunk save keeps the account UUID.
        if let Some((old, new)) = self.server.owner_migration {
            entity_nbt::migrate_player_uuid(
                &mut tag,
                sunrise_sim::lan::playerdata::uuid_ints(old),
                sunrise_sim::lan::playerdata::uuid_ints(new),
            );
        }
        // PersistentEntitySectionManager.addEntity's `loaded`.
        let from_disk = !take_fresh(&mut tag);
        // An End gateway's traveller never left the level: nothing joins.
        let moved = take_moved(&mut tag);
        // Whatever was added since the last tick joins before this one.
        self.native_joins_flush(lp, false, 0);
        let kind = entity_nbt::kind(&tag).unwrap_or_default();
        let is_mob = self.common.res.mob_types().contains_key(kind.as_str());
        if from_disk
            && is_mob
            && entity_nbt::position(&tag).is_none()
            && !lp.common.lv.world.chunks.contains_key(&(0, 0))
        {
            // Keep non-duplicate origin-less disk mobs until chunk (0, 0) loads rather than admitting at zero.
            let duplicate = entity_nbt::uuid(&tag)
                .is_some_and(|uuid| self.target_with_uuid(lp, uuid).is_some());
            return if duplicate {
                entity_io::RootLoad::Dropped
            } else {
                entity_io::RootLoad::Refused(tag)
            };
        }
        if !sunrise_gameplay_common::game::general::quarantined_kind(&kind) {
            drop_unleashable_leash(&mut tag, &kind, is_mob);
        }
        let uuid = entity_nbt::uuid(&tag);
        if matches!(
            kind.as_str(),
            "minecraft:experience_orb"
                | "minecraft:arrow"
                | "minecraft:spectral_arrow"
                | "minecraft:llama_spit"
                | "minecraft:shulker_bullet"
                | "minecraft:fireball"
                | "minecraft:small_fireball"
                | "minecraft:dragon_fireball"
                | "minecraft:wind_charge"
                | "minecraft:breeze_wind_charge"
                | "minecraft:wither_skull"
                | "minecraft:falling_block"
                | "minecraft:firework_rocket"
                | "minecraft:trident"
                | "minecraft:end_crystal"
                | "minecraft:ender_dragon"
        ) && let Some(at) = entity_nbt::position(&tag)
        {
            let key = anon_key(&kind, at);
            let was = lp
                .common
                .lv
                .persist
                .anon
                .insert(key.clone(), (at, tag.clone()));
            self.common.journal_anon(&mut lp.common, (key, was));
        }
        let next_before = self.server.next_entity;
        let unknown_before = lp.common.lv.persist.unknown.get(&key).map_or(0, Vec::len);
        // Dispatch unlisted kinds first, then listed kinds, then any unclaimed compound.
        let unloaded = if kind == "minecraft:lightning_bolt" && !is_mob {
            let _ = self.load_bolt(lp, tag, !from_disk && command);
            Ok(())
        } else if kind == "minecraft:ender_dragon" && !is_mob {
            self.load_dragon_from_disk(lp, tag, uuid, from_disk);
            Ok(())
        } else if kind == "minecraft:tnt"
            && !is_mob
            && reason == sunrise_level::world::EntityLoadReason::TeleportedTnt
        {
            self.load_tnt_with_portal(lp, tag, uuid, true);
            Ok(())
        } else {
            self.load_unlisted(lp, key, &kind, uuid, tag)
                .or_else(|tag| self.load_listed(lp, &kind, uuid, player_uuid, tag))
        };
        let mut retained = None;
        if let Err(tag) = unloaded {
            if !kind.is_empty() && entity_nbt::position(&tag).is_some() {
                // Ask the missing-mod gate before keeping an unclaimed record on the unknown-kind path.
                let at = entity_nbt::position(&tag).unwrap();
                if self.general_quarantine_admits(lp, &tag, &kind, at) {
                    self.load_other(lp, tag, &kind);
                }
            } else if matches!(tag, Tag::Compound(_)) {
                retained = Some(entity_io::RootLoad::Opaque(tag));
            } else {
                lp.common
                    .lv
                    .persist
                    .unknown
                    .entry(key)
                    .or_default()
                    .push(tag);
            }
        }
        // Every newly joined kind notifies mods; a moved entity does not join again.
        if moved {
            self.native_joins_skip(lp);
        } else {
            self.native_joins_flush(lp, from_disk, 0);
        }
        if let Some(outcome) = retained {
            return outcome;
        }
        if let Some(list) = lp.common.lv.persist.unknown.get_mut(&key)
            && list.len() > unknown_before
            && let Some(kept) = list.pop()
        {
            if matches!(kept, Tag::Compound(_)) {
                return entity_io::RootLoad::Refused(kept);
            }
            list.push(kept);
        }
        if self.server.next_entity != next_before
            && let Some(id) = mod_api::EntityId::new(candidate_entity_id(next_before))
            && lp.common.lv.store.by_id(id).is_some()
        {
            return entity_io::RootLoad::Accepted(id);
        }
        entity_io::RootLoad::Dropped
    }
}

use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt2 as _;
