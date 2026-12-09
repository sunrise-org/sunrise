use crate::game::ClientGame;
use mod_api::{EntityId, Pose};
use sunrise_core::geometry::{Aabb, Vec3};
use sunrise_gameplay_common::game::entity_sizes_common::synced_pose;
use sunrise_sim::pose::SizeAnswer;
use sunrise_sim::store::classes_generated::kind_spec;
use sunrise_sim::store::key::EntityKey;
use sunrise_sim::store::occupant::ClientOccupant;

impl ClientGame<'_> {
    /// The replica key of the client copy with wire id `id`.
    fn copy_key(&self, id: u32) -> Option<EntityKey> {
        self.client.replicas.key_by_wire(EntityId::new(id)?)
    }

    /// The type id (`EntityType`'s name) of the replica at `key`.
    fn copy_kind(&self, key: EntityKey) -> Option<&'static str> {
        let base = self.client.replica_store.base(key)?;
        kind_spec(base.kind).map(|spec| spec.id)
    }

    /// What the client copy `id`'s size refresh computes now: its pose and vanilla size, with
    /// the answer it holds.
    pub(in crate::game::client_side) fn client_copy_size(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        id: u32,
        pose: Option<Pose>,
    ) -> Option<(Pose, [f32; 3], Option<SizeAnswer>)> {
        let key = self.copy_key(id)?;
        if let Some(m) = lp.common.lv.bodies.mobs.get(key) {
            let pose = synced_pose(m);
            return Some((pose, m.vanilla_dims_in(pose), m.size_answer));
        }
        let previous = self.client.replicas.live_pose(key)?.size_answer;
        let kind = self.copy_kind(key)?;
        let pose = pose
            .or(previous.map(|answer| answer.pose))
            .unwrap_or(Pose::Standing);
        Some((pose, self.client_object_dimensions(lp, id, kind)?, previous))
    }

    pub(in crate::game::client_side) fn set_client_copy_size(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        id: u32,
        answer: SizeAnswer,
    ) {
        let Some(key) = self.copy_key(id) else {
            return;
        };
        if let Some(m) = lp.common.lv.bodies.mobs.get_mut(key) {
            m.size_answer = Some(answer);
            // `refreshDimensions` ends in `setBoundingBox(makeBoundingBox())` with the size it took.
            if let Some(position) = self.client.replica_store.base(key).map(|b| b.position()) {
                let (width, height, eye) = m.dims();
                self.client.replica_store.edit().set_bounds(
                    ClientOccupant(key),
                    width as f32,
                    height as f32,
                    eye as f32,
                    m.bounds_at(position),
                );
            }
        } else if let Some(row) = self.client.replicas.live_pose_mut(key) {
            row.size_answer = Some(answer);
        }
    }

    /// `refreshDimensions` on a client's copy `id` of a server entity.
    pub(in crate::game) fn native_client_copy_size(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        id: u32,
        pose: Option<Pose>,
    ) {
        if !mod_api::__private::listened(mod_api::HookId::EntitySize) {
            return;
        }
        if let Some((pose, vanilla, previous)) = self.client_copy_size(lp, id, pose)
            && let Some(answer) = self.ask_entity_size(lp, id, pose, vanilla, previous)
        {
            self.set_client_copy_size(lp, id, answer);
        }
    }

    /// `EntityEvent.Size` from the constructor of a client's copy `id` of type `kind`.
    pub(in crate::game) fn native_constructing_size(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        id: u32,
        kind: &str,
    ) -> Option<SizeAnswer> {
        if !mod_api::__private::listened(mod_api::HookId::EntitySize) {
            return None;
        }
        let vanilla = super::entity_type_rows::entity_type_rows(&self.common.options.resources)
            .dimensions(kind)?;
        let entity = self.client_entity_ref_by_wire(id)?;
        let kind = mod_api::__private::resolved_entity_type_key(kind);
        let previous = self.client.constructing_size_kind.replace((entity, kind));
        let answer = self.ask_entity_size(lp, id, Pose::Standing, vanilla, None);
        self.client.constructing_size_kind = previous;
        answer
    }

    /// Keep the constructor's answer on the copy it was asked for, now that it exists.
    pub(in crate::game) fn native_constructed_size(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        id: u32,
        answer: Option<SizeAnswer>,
    ) {
        if let Some(answer) = answer {
            self.set_client_copy_size(lp, id, answer);
        }
    }

    /// The pose and vanilla size of the client copy `id` before a synched value lands.
    pub(in crate::game) fn synched_size_key(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        id: u32,
    ) -> Option<(Pose, [f32; 3])> {
        if !mod_api::__private::listened(mod_api::HookId::EntitySize) {
            return None;
        }
        self.client_copy_size(lp, id, None)
            .map(|(pose, vanilla, _)| (pose, vanilla))
    }

    /// After a synched value `(index, value)` landed on the client copy `id`.
    pub(in crate::game) fn native_synched_size(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        id: u32,
        before: Option<(Pose, [f32; 3])>,
        index: u8,
        value: &sunrise_protocol::entity_data::Value,
    ) {
        let Some(before) = before else {
            return;
        };
        let pose = match (index, value) {
            // `Pose.STREAM_CODEC`: an unknown id is standing, as `from_id` reads it.
            (6, sunrise_protocol::entity_data::Value::Id(pose)) => Some(Pose::from_id(*pose)),
            _ => None,
        };
        if self
            .client_copy_size(lp, id, pose)
            .is_some_and(|(pose, vanilla, _)| (pose, vanilla) != before)
        {
            self.native_client_copy_size(lp, id, pose);
        }
    }

    /// Resolve candidate sizes with the read Host before borrowing the body for motion.
    pub(in crate::game) fn native_local_player_fit_sizes(
        &mut self,
        lp: &mut crate::game::ClientTurn,
    ) {
        if !mod_api::__private::listened(mod_api::HookId::EntitySize) {
            return;
        }
        let Some(id) = self
            .client
            .remote
            .as_ref()
            .map(|remote| remote.entity_id as u32)
        else {
            return;
        };
        let Some(answers) = lp
            .common
            .pl
            .player
            .as_ref()
            .map(|body| self.body_fit_sizes(lp, id, body, body.size_answer))
        else {
            return;
        };
        if let Some(body) = lp.common.pl.player.as_mut() {
            body.pose_fit_sizes = answers;
        }
    }

    /// The client's own body, after its tick (`LocalPlayer.tick` set its pose).
    pub(in crate::game) fn native_local_player_size(&mut self, lp: &mut crate::game::ClientTurn) {
        if !mod_api::__private::listened(mod_api::HookId::EntitySize) {
            return;
        }
        let Some(id) = self
            .client
            .remote
            .as_ref()
            .map(|remote| remote.entity_id as u32)
        else {
            return;
        };
        let Some(answer) = lp
            .common
            .pl
            .player
            .as_ref()
            .and_then(|body| self.ask_body_size(lp, id, body))
        else {
            return;
        };
        if let Some(body) = lp.common.pl.player.as_mut() {
            sunrise_gameplay_common::game::CommonGame::apply_body_size(body, answer);
        }
    }

    /// The vanilla size of a client's copy `id` of a non-mob entity of type `kind`
    /// (`Entity.getDimensions(pose)`): its type's, or what its synched values make it.
    pub(in crate::game) fn client_object_dimensions(
        &self,
        lp: &crate::game::ClientTurn,
        id: u32,
        kind: &str,
    ) -> Option<[f32; 3]> {
        if let Some(key) = self.copy_key(id)
            && let Some(a) = lp.common.lv.bodies.armor_stands.get(key)
        {
            return Some(a.default_dimensions());
        }
        if let Some(i) = self.client.interactions.get(&(id as i32)) {
            // Interaction.getDimensions: EntityDimensions.scalable(width, height).
            return Some([i.width, i.height, i.height * 0.85]);
        }
        if let Some(c) = self.client.remote_clouds.iter().find(|c| c.id == id) {
            // AreaEffectCloud.getDimensions: scalable(radius * 2, 0.5).
            return Some([c.radius * 2.0, 0.5, 0.5 * 0.85]);
        }
        super::entity_type_rows::entity_type_rows(&self.common.options.resources).dimensions(kind)
    }

    /// Size a client's copy `id` takes from its `entity_size` answer while its vanilla size holds.
    pub(in crate::game::client_side) fn client_copy_answer(
        &self,
        lp: &crate::game::ClientTurn,
        id: u32,
    ) -> Option<[f32; 3]> {
        let key = self.copy_key(id)?;
        let answer = self.client.replicas.live_pose(key)?.size_answer?;
        let size = answer.size?;
        let kind = self.copy_kind(key)?;
        (self.client_object_dimensions(lp, id, kind)? == answer.vanilla).then_some(size)
    }

    /// Bounding box of a client's copy `id` at `position`, preserving `vanilla`'s bottom.
    pub(in crate::game::client_side) fn client_copy_box_inner(
        &self,
        lp: &crate::game::ClientTurn,
        id: u32,
        position: Vec3,
        vanilla: Aabb,
    ) -> Aabb {
        let Some([width, height, _]) = self.client_copy_answer(lp, id) else {
            return vanilla;
        };
        let half = f64::from(width / 2.0);
        let bottom = vanilla.min_position().y;
        Aabb::new(
            Vec3::new(position.x - half, bottom, position.z - half),
            Vec3::new(
                position.x + half,
                bottom + f64::from(height),
                position.z + half,
            ),
        )
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod tests {
    /// The F3+B outline's white edges: their lowest and highest corner.
    pub fn white_outline(
        game: &mut crate::game::ClientGame<'_>,
        lp: &mut crate::game::ClientTurn,
    ) -> ([f64; 3], [f64; 3]) {
        // F3+B, on entries with no file behind them: nothing is saved.
        game.client.debug_entries.0 = sunrise_client::debug_entries::DebugEntries::default();
        game.client
            .debug_entries
            .0
            .toggle_status("entity_hitboxes", false);
        let gizmos = game.debug_gizmos(lp, 1.0, [0.0; 3]);
        let ends: Vec<[f64; 3]> = gizmos
            .lines
            .iter()
            .filter(|line| line.color == sunrise_client::gizmos::WHITE)
            .flat_map(|line| [line.start, line.end])
            .collect();
        assert_eq!(ends.len(), 24, "one white cuboid");
        let extent = |pick: fn(f64, f64) -> f64, from: f64| {
            std::array::from_fn(|axis| ends.iter().map(|end| end[axis]).fold(from, pick))
        };
        (
            extent(f64::min, f64::INFINITY),
            extent(f64::max, f64::NEG_INFINITY),
        )
    }
}

use sunrise_gameplay_common::game::entity_sizes_common::EntitySizesCommonGameExt1 as _;

#[cfg(test)]
mod construction_tests {
    use crate::game::client_side::{
        native_client_session::tests::logged_client,
        native_entity_refs::tests::{run_fresh_cases, with_client_game},
    };
    use mod_api::{EntitySizeEvent, Hooks, Host, ModEntry};
    use sunrise_protocol::packets::play::{AddEntity, Clientbound};

    struct SizeZombie;

    #[mod_api::__subscriptions]
    impl Hooks for SizeZombie {
        fn entity_size(&self, host: &dyn Host, event: &mut EntitySizeEvent<'_>) {
            if event
                .entity
                .kind(host)
                .and_then(|kind| kind.id(host))
                .is_some_and(|id| id == "minecraft:zombie")
            {
                *event.size = [1.5, 4.0, 3.5];
            }
        }
    }

    #[test]
    #[ignore = "daily"]
    fn a_type_specific_size_applies_on_the_first_client_box() {
        if run_fresh_cases(
            &format!(
                "{}::a_type_specific_size_applies_on_the_first_client_box",
                module_path!().split_once("::").unwrap().1,
            ),
            "SUNRISE_TEST_CLIENT_CONSTRUCTION_SIZE",
            &["a_type_specific_size_applies_on_the_first_client_box"],
        ) {
            return;
        }
        let mods = vec![ModEntry::new("size_zombie", Box::new(SizeZombie))].into();
        mod_platform::testing::with_mods(mods, || {
            with_client_game(|game| {
                game.with_here(|game, lp| {
                    let _server = logged_client(game, lp);
                    game.common.native_lifecycle.begin_open(None);
                    let kind = game
                        .client
                        .remote
                        .as_ref()
                        .unwrap()
                        .builtin
                        .get("minecraft:entity_type")
                        .unwrap()
                        .id("minecraft:zombie")
                        .unwrap();
                    game.handle_packet(
                        lp,
                        Clientbound::AddEntity(AddEntity {
                            id: 32,
                            uuid: 32,
                            kind,
                            position: [8.5, 70.0, 8.5],
                            velocity: [0.0; 3],
                            pitch: 0,
                            yaw: 0,
                            head_yaw: 0,
                            data: 0,
                        }),
                    )
                    .unwrap();
                    let entity = game.client_entity_ref_by_wire(32).unwrap();
                    assert_eq!(
                        game.client_entity_bounding_box(lp, entity),
                        Some([[7.75, 70.0, 7.75], [9.25, 74.0, 9.25]]),
                    );
                })
            });
        });
    }
}
