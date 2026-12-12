//! Entities that join a level between tracking passes (`ChunkMap.addEntity`): paired via K9 admission.
use super::{Hub, entity_type, levels::HubLevelId, take_tracking, tracking_pass};
use crate::lan::{
    PlayerBodies,
    entity::EntityState,
    guest::Guest,
    player_record::PlayerBody,
    track::{LevelAtRest, TrackOrder, TrackOutput, ViewerCaps},
};
use crate::store::{entity_store::EntityStore, occupant::ServerOccupant};

impl Hub {
    /// `ChunkMap.addEntity` for late arrivals against `store`'s K9 tracker at rest.
    pub fn note_joined_in_store(
        &mut self,
        level: HubLevelId,
        store: &mut EntityStore<ServerOccupant>,
        rest: &LevelAtRest,
        entities: &[EntityState],
        entity_attachments: Option<
            &crate::fast_hash::FxHashMap<u32, sunrise_mod_runtime::attachments::Attachments>,
        >,
        players: &mut impl PlayerBodies,
    ) {
        self.levels[level].store_backed = true;
        if entities.is_empty() {
            return;
        }
        let (order, stream) = store.split_tracker_at_rest(rest);
        self.note_joined_with_order(
            level,
            order,
            stream,
            rest,
            true,
            entities,
            entity_attachments,
            players,
        );
    }

    /// `ChunkMap.addEntity` for late arrivals when the caller has no `EntityStore` handle.
    pub fn note_joined(
        &mut self,
        level: HubLevelId,
        entities: &[EntityState],
        entity_attachments: Option<
            &crate::fast_hash::FxHashMap<u32, sunrise_mod_runtime::attachments::Attachments>,
        >,
        players: &mut impl PlayerBodies,
    ) {
        if entities.is_empty() {
            return;
        }
        let mut order = TrackOrder::default();
        let mut stream = Vec::new();
        let rest = LevelAtRest::assert_at_rest(0).expect("hub level tracker at rest");
        let include_world = !self.levels[level].store_backed;
        self.seed_transient_k9_order(level, &mut order, &rest, players, include_world);
        self.note_joined_with_order(
            level,
            &mut order,
            &mut stream,
            &rest,
            false,
            entities,
            entity_attachments,
            players,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn note_joined_with_order(
        &mut self,
        level: HubLevelId,
        order: &mut TrackOrder<PlayerBody>,
        stream: &mut Vec<TrackOutput>,
        rest: &LevelAtRest,
        is_store: bool,
        entities: &[EntityState],
        entity_attachments: Option<
            &crate::fast_hash::FxHashMap<u32, sunrise_mod_runtime::attachments::Attachments>,
        >,
        players: &mut impl PlayerBodies,
    ) {
        if is_store || !self.levels[level].store_backed {
            self.apply_pending_k9_removals(level, order, rest);
        }
        let dimension = self.row(level).key.id();
        let watches = |g: &Guest| g.watches_level(dimension);
        let mut viewer_meta = std::mem::take(&mut self.track_viewer_conns);
        viewer_meta.clear();
        for g in self.guests.iter() {
            if watches(g) {
                viewer_meta.push((
                    g.incarnation(),
                    ViewerCaps {
                        sunrise_mod_particles: g.is_sunrise(),
                    },
                ));
            }
        }
        let mut outs: Vec<Vec<crate::lan::Body>> = self
            .guests
            .iter()
            .filter(|g| watches(g))
            .map(|_| Vec::new())
            .collect();
        let (mut viewers, player_attachments) = self.guests.tracking_viewers(
            watches,
            outs.iter_mut(),
            false,
            self.sync_attachments,
            &*players,
        );
        debug_assert_eq!(viewer_meta.len(), viewers.len());
        let attachment_lookup = |e: &EntityState| {
            if e.kind == mod_api::__private::entity_types::PLAYER {
                player_attachments.get(&e.id).map(|&(uuid, map)| {
                    (sunrise_mod_runtime::attachments::Holder::Player(uuid), map)
                })
            } else {
                let id = u32::try_from(e.id).ok()?;
                entity_attachments
                    .and_then(|maps| maps.get(&id))
                    .map(|map| (sunrise_mod_runtime::attachments::Holder::Entity(id), map))
            }
        };
        let attachments: Option<&crate::lan::entity::InitialAttachmentLookup<'_>> =
            self.sync_attachments.then_some(&attachment_lookup);
        let row = &mut self.levels[level].entities;
        row.range_percent = Some(self.entity_range_percent);
        let (types, sync, codec_context) = (
            &mut self.entity_types,
            &self.sync,
            &self.attachment_codec_context,
        );
        row.admit_k9_batch(
            order,
            stream,
            rest,
            entities,
            &self.riding,
            codec_context,
            &mut viewers,
            &viewer_meta,
            attachments,
            |kind, custom| entity_type(types, sync, kind, custom),
        );
        drop(viewers);
        drop(player_attachments);
        self.track_viewer_conns = viewer_meta;
        let hold = tracking_pass::tracking_listened();
        let mut rows = outs.iter_mut();
        for i in 0..self.guests.len() {
            if !watches(&self.guests[i]) {
                continue;
            }
            let out = rows.next().expect("one output per visible guest");
            if hold && self.guests[i].tracker.cut() {
                self.guests.update(i, |g| {
                    take_tracking(
                        g,
                        &mut self.native_tracking,
                        &mut self.attachment_snapshots,
                        self.sync_attachments,
                        Some(std::mem::take(out)),
                    );
                });
            } else {
                self.guests[i].sender.send_tracking_bodies(out);
            }
        }
    }
}
