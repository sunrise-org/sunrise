//! Removing entities a server dropped (`RemoveEntities`), out of remote.rs,
//! which may not grow.
use super::replicas::{DetachedCamera, OwnedPose, replica_kind_name};
use crate::game::ClientGame;
use mod_api::EntityId;
use sunrise_gameplay_common::game::entity_sections::EntitySectionsGameExt1 as _;
use sunrise_gameplay_common::game::native_hooks::entity_leave_level::GameHooks as _;
use sunrise_sim::store::{
    base::RemovalReason, classes_generated::kind_spec, key::EntityKey, occupant::ClientOccupant,
};

impl ClientGame<'_> {
    pub fn remove_entity(&mut self, lp: &mut crate::game::ClientTurn, id: i32) {
        self.remove_entities(lp, &[id]);
    }

    /// Retires the replica holding `wire` with its family body; a camera subject leaves its last pose behind.
    pub(in crate::game::client_side) fn retire_replica(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        wire: i32,
    ) -> bool {
        let Some(id) = EntityId::from_wire(wire) else {
            return false;
        };
        let Some(key) = self.client.replicas.key_by_wire(id) else {
            return false;
        };
        self.detach_camera_if_matching(lp, |camera| camera == wire);
        self.snapshot_detached_pose(wire, id, key);
        let family = self
            .client
            .replica_store
            .view()
            .base(key)
            .and_then(|base| kind_spec(base.kind))
            .map(|spec| spec.family);
        self.client.replicas.retire_local(
            &mut self.client.replica_store,
            &mut self.client.endpoint_facts,
            id,
            RemovalReason::Discarded,
        );
        self.client.display_render.0.remove(key);
        if let Some(family) = family {
            lp.common.lv.bodies.remove(family, key);
        }
        // Remote players (Family::Other) and mod mobs (no kind_spec) also live in `bodies.mobs`.
        lp.common.lv.bodies.mobs.remove(key);
        true
    }

    /// `Minecraft.cameraEntity` outlives its removal until `SetCamera`: its owned pose is kept for the view.
    fn snapshot_detached_pose(&mut self, wire: i32, id: EntityId, key: EntityKey) {
        let Some(eye_height) = self.client.remote.as_ref().and_then(|r| {
            (r.camera == Some(wire) && r.detached_camera_pose.is_none())
                .then(|| r.detached_camera.as_deref().map(|d| d.camera.eye_height))
                .flatten()
        }) else {
            return;
        };
        let Some(subject) = self.client.replicas.mint_by_wire(id) else {
            return;
        };
        let view = self.client.replica_store.view();
        let (Some(base), Some(pose)) = (view.base(key), self.client.replicas.live_pose(key)) else {
            return;
        };
        let snapshot = OwnedPose {
            pos: base.position(),
            old_pos: pose.old_pos,
            yaw: base.yaw,
            old_yaw: pose.old_yaw,
            pitch: base.pitch,
            old_pitch: pose.old_pitch,
            head_yaw: pose.head_yaw,
            old_head_yaw: pose.old_head_yaw,
            eye_height,
            kind: base.kind,
        };
        if let Some(r) = self.client.remote.as_mut() {
            r.detached_camera_pose = Some(DetachedCamera {
                subject: Some(subject),
                snapshot,
            });
        }
    }

    /// `ClientboundRemoveEntitiesPacket`: a packet's ids go together, the big
    /// entity lists filtered once (#13007), each id's own cleanup in order.
    pub(in crate::game::client_side) fn remove_entities(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        ids: &[i32],
    ) {
        // LOOKUP: membership tests only.
        let removed: sunrise_level::fast_hash::FxHashSet<u32> =
            ids.iter().map(|&id| id as u32).collect();
        // LOOKUP: membership tests only.
        let mut vehicles = sunrise_level::fast_hash::FxHashSet::default();
        let mut include = |id| {
            if removed.contains(&id) {
                vehicles.insert(id);
            }
        };
        for &id in ids {
            if self.client.replicas.key_by_wire_i32(id).is_some_and(|key| {
                self.client
                    .replica_store
                    .view()
                    .riding()
                    .has_passengers(ClientOccupant(key))
            }) {
                include(id as u32);
            }
        }
        // Passenger caches of other entities can name a vehicle the graph no longer holds.
        for id in lp
            .common
            .lv
            .bodies
            .armor_stands
            .iter()
            .filter_map(|(_, a)| a.vehicle)
            .chain(self.client.interactions.values().filter_map(|i| i.vehicle))
            .chain(self.local_vehicle())
        {
            include(id);
        }
        // Retain removed camera entity snapshot until SetCamera replaces it (vanilla 26.3).
        self.detach_camera_if_matching(lp, |cam_id| removed.contains(&(cam_id as u32)));
        let notify_leave = mod_api::__private::listened(mod_api::HookId::EntityLeaveLevel);
        let mut left: Vec<(u32, String)> = Vec::new();
        let mut removed_holders: Vec<u32> = Vec::new();
        let mut removed_knots: Vec<[i32; 3]> = Vec::new();
        for &id in ids {
            self.entity_section_forget(lp, id as u32);
            if let Some(knot) = self
                .client
                .replicas
                .key_by_wire_i32(id)
                .and_then(|key| lp.common.lv.bodies.knots.get(key))
            {
                removed_knots.push(knot.fence);
            }
            let was_present = self.client.replicas.key_by_wire_i32(id).is_some()
                || self
                    .client
                    .remote
                    .as_ref()
                    .is_some_and(|r| r.level_entity_uuids.contains_key(&id));
            if was_present {
                removed_holders.push(id as u32);
            }
            self.detach_remote_tracking_entity(lp, id);
            self.client.audio.0.remove_sound_entity(id as u32);
            // Entity.setRemoved detaches every passenger, even when no empty
            // SetPassengers packet preceded the vehicle's removal. Otherwise
            // mobs and other players keep their passenger pose after it is gone.
            if vehicles.contains(&(id as u32)) {
                self.remote_clear_passengers(id);
            }
            if notify_leave
                && self.client.remote.is_some()
                && let Some((kind, _)) = self.client.tracked(id)
            {
                left.push((id as u32, kind.to_owned()));
            }
            // Before the crystals go: the dragon's beam index follows them.
            self.remove_remote_dragon(lp, id);
            self.remove_remote_object(lp, id as u32);
            self.remove_remote_small_projectiles(lp, id as u32);
            if let Some(r) = self.client.remote.as_mut() {
                Self::forget_remote_general(r, id);
                if let Some(old_uuid) = r.level_entity_uuids.remove(&id)
                    && r.level_uuids.get(&old_uuid) == Some(&id)
                {
                    r.level_uuids.remove(&old_uuid);
                }
                r.glowing.remove(&id);
                r.synced_attributes.remove(&id);
            }
            self.retire_replica(lp, id);
        }
        if !removed_holders.is_empty() || !removed_knots.is_empty() {
            use sunrise_sim::mobs::leash::Holder;
            let bodies = &mut lp.common.lv.bodies;
            let (mobs, boats, knots) = (&mut bodies.mobs, &mut bodies.boats, &bodies.knots);
            let evicted = |holder: &Holder| match holder {
                Holder::Mob(id) | Holder::Boat(id) => removed_holders.contains(id),
                Holder::Knot(block) => {
                    removed_knots.contains(block) && !knots.iter().any(|(_, k)| k.fence == *block)
                }
                Holder::Player => false,
            };
            for (_, mob) in mobs.iter_mut() {
                if mob.extra.leash.as_ref().is_some_and(evicted) {
                    mob.extra.leash = None;
                }
            }
            for (_, boat) in boats.iter_mut() {
                if boat.leash.as_ref().is_some_and(evicted) {
                    boat.leash = None;
                }
            }
        }
        if !left.is_empty()
            && let Some(dimension) = self
                .client
                .remote
                .as_ref()
                .and_then(|r| r.heard_level.clone())
        {
            for (id, kind) in left {
                self.native_entity_leave_level(lp, &dimension, id, &kind);
            }
        }
    }

    /// Fire client-side `entity_leave_level` for every tracked remote replica in ascending ID order after retiring them.
    pub(in crate::game::client_side) fn notify_all_remote_entities_leave(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        dimension: &str,
    ) {
        if self.client.remote.is_none() {
            return;
        }
        let listen = mod_api::__private::listened(mod_api::HookId::EntityLeaveLevel);
        let mut left: Vec<(u32, Option<String>)> = {
            let view = self.client.replica_store.view();
            self.client
                .replicas
                .iter_wire()
                .filter(|&(_, key, _)| !self.client.replicas.is_local_key(key))
                .map(|(wire, key, _)| {
                    let kind = listen
                        .then(|| {
                            let base = view.base(key)?;
                            Some(replica_kind_name(base.kind)?.to_owned())
                        })
                        .flatten();
                    (wire.get(), kind)
                })
                .collect()
        };
        for &(id, _) in &left {
            self.retire_replica(lp, id as i32);
        }
        if !listen {
            return;
        }
        left.sort_unstable_by_key(|(id, _)| *id);
        for (id, kind) in left {
            if let Some(kind) = kind {
                self.native_entity_leave_level(lp, dimension, id, &kind);
            }
        }
    }
}

#[cfg(test)]
mod client_entity_leave_level_tests {
    use crate::game::client_side::native_client_session::tests::logged_client;
    use crate::game::client_side::native_entity_refs::tests::with_client_game;
    use mod_api::{EntityLeaveLevelEvent, Hooks, HostSide, ModEntry};
    use std::sync::{Arc, Mutex};
    use sunrise_protocol::packets::play::{self, Clientbound as C};

    struct LeaveRecorder(Arc<Mutex<Vec<(bool, String, u32, String)>>>);

    #[mod_api::__subscriptions]
    impl Hooks for LeaveRecorder {
        fn entity_leave_level(&self, host: HostSide<'_>, event: &mut EntityLeaveLevelEvent<'_>) {
            let is_client = matches!(host, HostSide::Client(_));
            self.0.lock().unwrap().push((
                is_client,
                event.dimension.to_owned(),
                event.entity,
                event.kind.to_owned(),
            ));
        }
    }

    #[test]
    #[ignore = "daily"]
    fn client_remove_entities_and_level_unload_fire_entity_leave_level_on_client_side() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mods: mod_api::Mods = vec![ModEntry::new(
            "leave_recorder",
            Box::new(LeaveRecorder(Arc::clone(&log))),
        )]
        .into();
        mod_platform::testing::with_mods(mods, || {
            with_client_game(|game| {
                game.with_here(|game, lp| {
                    let _server = logged_client(game, lp);
                    game.client.remote.as_mut().unwrap().heard_level =
                        Some("minecraft:overworld".to_owned());
                    let entity_type_id = |game: &crate::game::ClientGame<'_>, name: &str| {
                        game.client
                            .remote
                            .as_ref()
                            .unwrap()
                            .builtin
                            .get("minecraft:entity_type")
                            .and_then(|t| t.id(name))
                            .unwrap()
                    };
                    let add = |game: &mut crate::game::ClientGame<'_>,
                               lp: &mut crate::game::ClientTurn,
                               id: i32,
                               kind_name: &str| {
                        let kind_id = entity_type_id(game, kind_name);
                        game.handle_packet(
                            lp,
                            C::AddEntity(play::AddEntity {
                                id,
                                uuid: id as u128,
                                kind: kind_id,
                                position: [0.0, 64.0, 0.0],
                                velocity: [0.0; 3],
                                pitch: 0,
                                yaw: 0,
                                head_yaw: 0,
                                data: 0,
                            }),
                        )
                        .unwrap();
                    };

                    // 1. RemoveEntities fires client-side entity_leave_level for mobs, items, and
                    //    projectiles after removing them from the client level.
                    add(game, lp, 41, "minecraft:zombie");
                    add(game, lp, 42, "minecraft:item");
                    add(game, lp, 43, "minecraft:arrow");
                    game.handle_packet(
                        lp,
                        C::RemoveEntities(play::RemoveEntities {
                            ids: vec![41, 42, 43],
                        }),
                    )
                    .unwrap();
                    assert!(!game.client.has_remote_replica(41));
                    assert!(!game.client.has_remote_replica(42));
                    assert!(!game.client.has_remote_replica(43));
                    assert_eq!(
                        *log.lock().unwrap(),
                        vec![
                            (
                                true,
                                "minecraft:overworld".to_owned(),
                                41,
                                "minecraft:zombie".to_owned()
                            ),
                            (
                                true,
                                "minecraft:overworld".to_owned(),
                                42,
                                "minecraft:item".to_owned()
                            ),
                            (
                                true,
                                "minecraft:overworld".to_owned(),
                                43,
                                "minecraft:arrow".to_owned()
                            ),
                        ]
                    );

                    // 2. Real level-change path (C::Respawn -> session_client.rs) fires client-side
                    //    entity_leave_level for entities left behind in the old dimension.
                    log.lock().unwrap().clear();
                    add(game, lp, 44, "minecraft:cow");
                    game.handle_packet(
                        lp,
                        C::Respawn(play::Respawn {
                            spawn: play::SpawnInfo {
                                dimension_type: 0,
                                dimension: "minecraft:the_nether".into(),
                                seed: 0,
                                game_type: 0,
                                previous_game_type: None,
                                debug: false,
                                flat: false,
                                last_death: None,
                                portal_cooldown: 0,
                                sea_level: 63,
                            },
                            keep: 0,
                        }),
                    )
                    .unwrap();
                    assert_eq!(
                        *log.lock().unwrap(),
                        vec![(
                            true,
                            "minecraft:overworld".to_owned(),
                            44,
                            "minecraft:cow".to_owned()
                        )]
                    );

                    // 3. Real disconnect path (finish_leave_server -> session_client.rs) fires
                    //    client-side entity_leave_level for remaining tracked entities.
                    log.lock().unwrap().clear();
                    add(game, lp, 45, "minecraft:pig");
                    game.finish_leave_server(lp, None).unwrap();
                    assert_eq!(
                        *log.lock().unwrap(),
                        vec![(
                            true,
                            "minecraft:the_nether".to_owned(),
                            45,
                            "minecraft:pig".to_owned()
                        )]
                    );
                });
            });
        });
    }
}
