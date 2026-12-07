use super::*;
use crate::game::server_side::players::{PlayerKey, PlayerRestFault};
use mod_api::{EntityRef, LevelRef, PlayerAbilities, PlayerRef};
use sunrise_command::args::GameMode;
use sunrise_core::geometry::{Aabb, Vec3};
use sunrise_game_data::text::Text;
use sunrise_gameplay_common::game::{
    Hit,
    commands_common::Target,
    entity::Entity as _,
    held_items::attack_reach,
    pick_entity_common::{AttackRangePickResult, CrosshairDecision, aabb_extents},
    pick_ray::{PickAccumulator, PickCandidate, pick_ray_segment},
    remote::movement::MovePacket,
    view_vector,
};
use sunrise_items::items::ItemStack;
use sunrise_sim::{
    join_seq::residency::{Kind, Owner, Source},
    lan::playerdata::ints_uuid,
};
use sunrise_world::stepped_interpolation::PosRot;

fn v3(a: [f64; 3]) -> Vec3 {
    Vec3::new(a[0], a[1], a[2])
}

fn server_knot_bounds(block: [i32; 3]) -> Aabb {
    let knot = sunrise_sim::mobs::leash::knot_state(block);
    let p = knot.position;
    let half = knot.width / 2.0;
    Aabb::new(
        Vec3::new(p.x - half, p.y, p.z - half),
        Vec3::new(p.x + half, p.y + knot.height, p.z + half),
    )
}

impl crate::game::ServerGame<'_> {
    // Hands, inventory & equipment.
    pub(in crate::game) fn server_wear_glider(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        points: u32,
    ) {
        let mut pieces: Vec<usize> = sunrise_gameplay_common::game::glide_wear::gliding_slots(
            self.common.res.items(),
            &lp.common.pl.armor,
            lp.common.pl.inventory[lp.common.pl.selected].as_ref(),
            lp.common.pl.offhand.as_ref(),
        )
        .collect();
        if pieces.is_empty() {
            return;
        }
        pieces.sort_unstable_by_key(|&slot| [5, 4, 3, 2, 0, 1][slot]);
        let pick = sunrise_level::random_source::entity().next_int_bound(pieces.len() as i32);
        let slot = pieces[pick.unwrap_or(0) as usize];
        let stack = match slot {
            4 => lp.common.pl.inventory[lp.common.pl.selected].clone(),
            5 => lp.common.pl.offhand.clone(),
            i => lp.common.pl.armor[i].clone(),
        };
        if let Some(stack) = stack
            && sunrise_sim::stations::is_damageable(self.common.res.items(), &stack)
        {
            let loss = self.wear(lp, &stack, points);
            let target = match slot {
                4 => &mut lp.common.pl.inventory[lp.common.pl.selected],
                5 => &mut lp.common.pl.offhand,
                i => &mut lp.common.pl.armor[i],
            };
            if let Some(piece) = target.as_mut() {
                piece.damage += loss;
            }
        }
    }

    pub(in crate::game) fn server_on_inventory_item_added(&mut self, _stack: &ItemStack) {}

    pub(in crate::game) fn server_reset_attack_strength(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        lp.pl.attack_ticks = 0;
    }

    pub(in crate::game) fn server_main_hand_attack_speed(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> f64 {
        if let Some(player) = lp.common.pl.player.as_ref()
            && let Ok(speed) = player
                .attributes
                .computed_value_of("minecraft:attack_speed")
            && (!lp.pl.applied_modifiers.is_empty()
                || lp.common.pl.potion_effects.get("haste").is_some()
                || lp.common.pl.potion_effects.get("mining_fatigue").is_some())
        {
            return speed;
        }
        let base = lp
            .common
            .pl
            .player
            .as_ref()
            .and_then(|p| {
                p.attributes
                    .computed_value_of("minecraft:attack_speed")
                    .ok()
            })
            .unwrap_or(sunrise_sim::attack_strength::BASE_ATTACK_SPEED);
        let value = base
            + self
                .attack_item_info(lp)
                .map_or(0.0, |i| f64::from(i.attack_speed));
        let value = lp
            .common
            .pl
            .potion_effects
            .modifiers()
            .into_iter()
            .filter(|m| m.0 == "minecraft:attack_speed")
            .fold(value, |v, m| v * (1.0 + m.2));
        self.common.sanitize_attack_speed(value)
    }

    pub(in crate::game) fn server_known_player_movement(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> Vec3 {
        if let Some(i) = lp.common.pl.riding.and_then(|v| {
            lp.common
                .lv
                .entities
                .mobs
                .iter()
                .position(|m| m.core.id == v)
        }) {
            return self.common.mob_speed(&lp.common, i).scale(1.0 / 20.0);
        }
        if self.server.players.actor_conn().is_some() {
            return lp.pl.known_movement;
        }
        lp.common.pl.player.as_ref().map_or(Vec3::ZERO, |p| {
            p.position.subtract(self.common.previous_position)
        })
    }

    pub(in crate::game) fn server_apply_equipment(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        if self.server.players.in_player_action() {
            return;
        }
        self.put_equipment_modifiers(lp);
    }

    // Game mode & abilities.
    pub(in crate::game) fn server_may_build(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> bool {
        if self.server.players.actor_conn().is_some() {
            lp.common.pl.abilities.may_build
        } else {
            matches!(lp.common.pl.mode, GameMode::Survival | GameMode::Creative)
        }
    }

    pub(in crate::game) fn server_instabuild(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> bool {
        if self.server.players.actor_conn().is_some() {
            lp.common.pl.abilities.instabuild
        } else {
            lp.common.pl.creative
        }
    }

    pub(in crate::game) fn server_player_info_game_mode(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> Option<GameMode> {
        Some(lp.common.pl.mode)
    }

    pub(in crate::game) fn server_player_abilities(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        player: PlayerRef,
    ) -> Option<PlayerAbilities> {
        self.player_read_both(lp, player)?.abilities()
    }

    /// Server handler for `Serverbound::ChangeGameMode` (called by `lan_actions/packets_server.rs`).
    pub(in crate::game::server_side) fn server_change_game_mode(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mode: GameMode,
    ) {
        if self.set_game_mode(lp, mode) {
            let name = Text::translate(&format!("gameMode.{}", mode.name()), &[]);
            self.feedback(
                lp,
                Text::translate("commands.gamemode.success.self", &[name]),
            );
        }
    }

    // Player identity & residency.
    pub(in crate::game) fn server_own_entity_id(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> i32 {
        lp.common.pl.player.as_ref().map_or(0, |p| p.entity_id)
    }

    /// Acting guest's UUID during a turn; legacy local body's saved UUID only when that body exists.
    pub(in crate::game) fn server_own_profile_uuid(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> Option<u128> {
        self.server.players.actor_uuid().or_else(|| {
            lp.common
                .pl
                .player
                .as_ref()
                .and(self.common.level.player_uuid)
                .map(ints_uuid)
        })
    }

    pub(in crate::game) fn server_own_profile_name(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> String {
        self.acting_player_name(lp).to_owned()
    }

    pub(in crate::game) fn server_local_player(&self) -> Option<PlayerRef> {
        None
    }

    pub(in crate::game) fn server_remove_local_player_body(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        lp.common.pl.hook.discard();
        self.common.resident_entities.local_player.retire();
        if let Some(header) = self.server.players.header_mut(PlayerKey::CONSOLE) {
            header.attachments.retire();
        }
        lp.common.pl.player.clear();
    }

    /// Runs `f` with `body` leased as the console's, binding its residency and retiring it on return, error and unwind.
    pub(in crate::game) fn with_console_body<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        body: Box<sunrise_sim::motion::PlayerMotion>,
        f: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn) -> R,
    ) -> R {
        ConsoleLease::begin(self, lp, body).run(f)
    }

    /// Installs `body` as the console's for the rest of a test fixture's life, replacing any held one.
    #[cfg(any(test, feature = "test-support"))]
    pub fn hold_console_body(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        body: Box<sunrise_sim::motion::PlayerMotion>,
    ) {
        lp.common.pl.player.clear();
        lp.common.pl.player.set_live_boxed(body);
        if self.server.players.hold_console() {
            self.server.console_lease_depth += 1;
        }
    }

    /// The console's lease at rest, panic-free: only a fixture's hold is open, and no body sits in its place outside one.
    pub(in crate::game) fn check_console_lease(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> std::result::Result<(), PlayerRestFault> {
        let held = self.server.players.console_held();
        let depth = self.server.console_lease_depth;
        if depth != u32::from(held) {
            return Err(PlayerRestFault::LeaseOpen(depth));
        }
        if lp.common.pl.player.is_some() && !held && self.server.players.actor().is_none() {
            return Err(PlayerRestFault::ConsoleBody);
        }
        Ok(())
    }

    pub(in crate::game) fn server_bind_local_player_residency(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        if self.server.players.actor_conn().is_some() {
            return;
        }
        let journal = self.common.resident_entities.table.borrow().producer();
        let Some(player) = lp.common.pl.player.as_ref() else {
            self.common.resident_entities.local_player.retire();
            return;
        };
        let id = player.entity_id as u32;
        let _ = self.common.resident_entities.local_player.bind(
            &journal,
            Owner {
                dimension: lp.common.lv.dim().key(),
                kind: Kind::Player,
            },
            id,
            Source::LocalPlayer,
            self.common.level.player_uuid,
        );
    }

    // Aim, raycast & targeting.
    pub(in crate::game) fn server_aim(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> Option<([f64; 3], [f64; 3])> {
        let eye = self.common.eye_position(&lp.common)?;
        Some((eye, view_vector(lp.common.pl.yaw, lp.common.pl.pitch)))
    }

    pub(in crate::game) fn server_pick_unfiltered(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> Option<Hit> {
        if let Some(hit) = self.server.forced_hit {
            return Some(hit);
        }
        let (origin, dir) = self.server_aim(lp)?;
        self.clip_ray(
            lp,
            origin,
            dir,
            lp.common.pl.block_reach.max(lp.common.pl.entity_reach),
        )
    }

    /// Visits every authoritative server pickable entity intersecting `search_box`.
    fn server_for_each_pickable_in_bounds(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        search_box: Aabb,
        mut visit: impl FnMut(u32, Aabb, f64),
    ) {
        let mut emit = |id: u32, raw_bb: Aabb, radius: f64| {
            if !self.server_is_pick_camera(lp, id) && raw_bb.intersects(search_box) {
                visit(id, raw_bb, radius);
            }
        };
        for m in lp.common.lv.entities.mobs.iter() {
            if m.is_pickable() {
                emit(m.core.id, m.bounds(), 0.0);
            }
        }
        for b in lp.common.lv.entities.boats.iter() {
            emit(b.core.id, b.bounds(), 0.0);
        }
        for c in lp.common.lv.entities.carts.iter() {
            emit(c.core.id, c.bounds(), 0.0);
        }
        for a in lp.common.lv.entities.armor_stands.iter() {
            if a.is_pickable() {
                emit(a.core.id, a.bounds(), 0.0);
            }
        }
        for t in lp.common.lv.entities.tnts.iter() {
            emit(t.core.id, t.bounds(), 0.0);
        }
        for f in lp.common.lv.entities.falling.iter() {
            emit(f.core.id, f.bounds(), 0.0);
        }
        for p in lp.common.lv.entities.projectiles.iter() {
            if self.projectile_is_pickable(p) {
                emit(p.core.id, p.bounds(), self.projectile_pick_radius(p));
            }
        }
        for t in lp.common.lv.entities.tridents.iter() {
            if self.trident_is_pickable(t) {
                emit(t.core.id, t.bounds(), 1.0);
            }
        }
        if self.rocket_is_pickable() {
            for r in lp.common.lv.entities.rockets.iter() {
                emit(r.core.id, r.bounds(), 1.0);
            }
        }
        for row in lp.common.lv.entities.general.rows.iter() {
            if row.is_pickable() {
                emit(row.core.id, row.bounds(), 0.0);
            }
        }
        for p in lp.common.lv.entities.paintings.iter() {
            emit(p.id, aabb_extents(p.bounds()), 0.0);
        }
        for f in lp.common.lv.entities.item_frames.iter() {
            emit(f.id, aabb_extents(f.bounds()), 0.0);
        }
        for c in lp.common.lv.entities.cushions.iter() {
            emit(c.id, aabb_extents(c.bounds()), 0.0);
        }
        for k in lp.common.lv.entities.knots.iter() {
            emit(k.id, server_knot_bounds(k.fence), 0.0);
        }
        for c in lp.common.lv.entities.crystals.iter() {
            emit(c.id, c.bounds(), 0.0);
        }
        if let Some(d) = lp
            .common
            .lv
            .entities
            .dragon
            .as_ref()
            .filter(|d| !self.server_is_pick_camera(lp, d.id))
        {
            let has_wire_id = d.id != 0;
            for i in 0..8 {
                let part_id = if has_wire_id {
                    sunrise_gameplay_common::game::dragon_common::dragon_part_id(d.id, i)
                } else {
                    sunrise_gameplay_common::game::dragon_common::SPECIAL + i as u32
                };
                emit(part_id, d.part_geometry(i).1, 0.0);
            }
        }
    }

    /// Authoritative `AttackRange.getClosestHit` + block reach filter.
    fn server_attack_range_pick_result(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        range: &serde_json::Value,
    ) -> AttackRangePickResult {
        let Some((eye_arr, look_arr)) = self.server_aim(lp) else {
            return AttackRangePickResult::Miss;
        };
        let eye = v3(eye_arr);
        let look = v3(look_arr);
        let (min, max, margin) = attack_reach(range, self.own_player_is_creative(lp));
        let movement = self.server_known_player_movement(lp);
        let from = eye.add_vector(look.scale(f64::from(min)));
        let max_len = f64::from(max) + movement.dot(look).max(0.0);
        let mut to = eye.add_vector(look.scale(max_len));

        let filter_block = |hit: Hit| {
            let d2 = eye.distance_squared(v3(hit.point));
            if d2 < lp.common.pl.block_reach * lp.common.pl.block_reach {
                AttackRangePickResult::Block(hit)
            } else {
                AttackRangePickResult::Miss
            }
        };

        let block_hit = (max_len > 0.0)
            .then(|| self.clip_ray(lp, eye_arr, look_arr, max_len))
            .flatten();
        if let Some(hit) = block_hit {
            to = v3(hit.point);
            if eye.distance_squared(to) < eye.distance_squared(from) {
                return filter_block(hit);
            }
        }

        let clip = |a: Vec3, b: Vec3| {
            let length = a.distance_squared(b).sqrt();
            if length <= 0.0 {
                return None;
            }
            let d = b.subtract(a).scale(1.0 / length);
            self.clip_ray(lp, [a.x, a.y, a.z], [d.x, d.y, d.z], length)
                .map(|hit| v3(hit.point))
        };

        let half = f64::from(margin) * 0.5;
        let search_area = Aabb::new(
            Vec3::new(from.x - half, from.y - half, from.z - half),
            Vec3::new(from.x + half, from.y + half, from.z + half),
        )
        .expand_towards(to.subtract(from))
        .inflate(Vec3::new(1.0, 1.0, 1.0));
        let grow = Vec3::new(f64::from(margin), f64::from(margin), f64::from(margin));

        let mut nearest: Option<PickCandidate> = None;
        self.server_for_each_pickable_in_bounds(lp, search_area, |id, raw_bb, _radius| {
            let inside = raw_bb.contains(from);
            let hit_point = if inside {
                Some(from)
            } else if let Some(at) = raw_bb.clip(from, to) {
                Some(at)
            } else if margin > 0.0 {
                raw_bb.inflate(grow).clip(from, to).and_then(|outside| {
                    let centre = raw_bb.center();
                    let toward = clip(outside, centre).unwrap_or(centre);
                    raw_bb.clip(outside, toward)
                })
            } else {
                None
            };
            if let Some(at) = hit_point {
                let distance_sq = eye.distance_squared(at);
                if nearest.is_none_or(|best| distance_sq < best.distance_sq) {
                    nearest = Some(PickCandidate {
                        id,
                        point: [at.x, at.y, at.z],
                        distance_sq,
                        inside,
                    });
                }
            }
        });

        if let Some(hit) = nearest {
            AttackRangePickResult::Entity(hit)
        } else if let Some(hit) = block_hit {
            filter_block(hit)
        } else {
            AttackRangePickResult::Miss
        }
    }

    /// Authoritative server `compute_crosshair_decision` equivalent.
    pub(in crate::game::server_side) fn server_pick_ray_decision(
        &self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> CrosshairDecision {
        if let Some(range) = self.common.active_attack_range(&lp.common) {
            match self.server_attack_range_pick_result(lp, &range) {
                AttackRangePickResult::Entity(hit) => return CrosshairDecision::Entity(hit),
                AttackRangePickResult::Block(hit) => return CrosshairDecision::Block(hit),
                AttackRangePickResult::Miss => {}
            }
        }
        let Some((eye, dir)) = self.server_aim(lp) else {
            return CrosshairDecision::Miss;
        };
        let from = v3(eye);
        let max_distance = lp.common.pl.block_reach.max(lp.common.pl.entity_reach);
        let block_hit = self.server_pick_unfiltered(lp);
        let (entity_max_distance, search_max_distance_sq, block_distance_sq) = match block_hit {
            Some(block) => {
                let d2 = from.distance_squared(v3(block.point));
                (d2.sqrt(), d2, d2)
            }
            None => (
                max_distance,
                max_distance * max_distance,
                pick_ray_segment(eye, dir, max_distance)
                    .1
                    .distance_squared(from),
            ),
        };
        let (seg_from, seg_to) = pick_ray_segment(eye, dir, entity_max_distance);
        let search_box = lp
            .common
            .pl
            .player
            .as_ref()
            .map_or_else(|| Aabb::new(seg_from, seg_from), |p| p.bounds())
            .expand_towards(Vec3::new(
                dir[0] * entity_max_distance,
                dir[1] * entity_max_distance,
                dir[2] * entity_max_distance,
            ))
            .inflate(Vec3::new(1.0, 1.0, 1.0));
        let mut pick = PickAccumulator::new(search_max_distance_sq);
        self.server_for_each_pickable_in_bounds(lp, search_box, |id, raw_bb, radius| {
            let bb = if radius == 0.0 {
                raw_bb
            } else {
                raw_bb.inflate(Vec3::new(radius, radius, radius))
            };
            pick.consider_box(lp, self, id, seg_from, seg_to, bb);
        });
        if let Some(hit) = pick.hovered
            && hit.distance_sq < block_distance_sq
        {
            return if hit.distance_sq < lp.common.pl.entity_reach * lp.common.pl.entity_reach {
                CrosshairDecision::Entity(hit)
            } else {
                CrosshairDecision::Miss
            };
        }
        if let Some(block) = block_hit
            && from.distance_squared(v3(block.point))
                < lp.common.pl.block_reach * lp.common.pl.block_reach
        {
            CrosshairDecision::Block(block)
        } else {
            CrosshairDecision::Miss
        }
    }

    pub(in crate::game) fn server_pick(
        &self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> Option<Hit> {
        if let Some(hit) = self.server.forced_hit {
            return Some(hit);
        }
        match self.server_pick_ray_decision(lp) {
            CrosshairDecision::Block(hit) => Some(hit),
            _ => None,
        }
    }

    pub(in crate::game) fn server_mob_hit(
        &self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> Option<(usize, f64, [f64; 3])> {
        let CrosshairDecision::Entity(hit) = self.server_pick_ray_decision(lp) else {
            return None;
        };
        let i = self
            .common
            .mob_index
            .find_ref(&lp.common.lv.entities.mobs, hit.id)?;
        let point = v3(hit.point);
        let feet = lp.common.lv.entities.mobs[i].core.position;
        Some((
            i,
            hit.distance_sq.sqrt(),
            [point.x - feet.x, point.y - feet.y, point.z - feet.z],
        ))
    }

    pub(in crate::game) fn server_block_distance(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> Option<f64> {
        self.server_pick_unfiltered(lp).map(|h| {
            let eye = self.server_aim(lp).map(|(eye, _)| eye).unwrap_or_default();
            (0..3)
                .map(|a| (h.point[a] - eye[a]).powi(2))
                .sum::<f64>()
                .sqrt()
        })
    }

    pub(in crate::game) fn server_frame_hit(
        &self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> Option<(usize, f64)> {
        let (eye, dir) = self.server_aim(lp)?;
        let reach = lp.common.pl.entity_reach;
        let (from, to) = pick_ray_segment(eye, dir, reach);
        let mut pick = PickAccumulator::new(reach * reach);
        let mut best = None;
        for (i, f) in lp.common.lv.entities.item_frames.iter().enumerate() {
            if pick.consider_box(lp, self, f.id, from, to, aabb_extents(f.bounds())) {
                best = Some((i, pick.hovered.unwrap().distance_sq.sqrt()));
            }
        }
        best
    }

    pub(in crate::game) fn server_boat_hit(
        &self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> Option<(usize, f64)> {
        let (eye, dir) = self.server_aim(lp)?;
        let reach = lp.common.pl.entity_reach;
        let (from, to) = pick_ray_segment(eye, dir, reach);
        let mut pick = PickAccumulator::new(reach * reach);
        let mut best = None;
        for (i, b) in lp.common.lv.entities.boats.iter().enumerate() {
            if pick.consider_box(lp, self, b.core.id, from, to, b.bounds()) {
                best = Some((i, pick.hovered.unwrap().distance_sq.sqrt()));
            }
        }
        best
    }

    pub(in crate::game) fn server_cart_hit(
        &self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> Option<(usize, f64)> {
        let (eye, dir) = self.server_aim(lp)?;
        let reach = lp.common.pl.entity_reach;
        let (from, to) = pick_ray_segment(eye, dir, reach);
        let mut pick = PickAccumulator::new(reach * reach);
        let mut best = None;
        for (i, c) in lp.common.lv.entities.carts.iter().enumerate() {
            if pick.consider_box(lp, self, c.core.id, from, to, c.bounds()) {
                best = Some((i, pick.hovered.unwrap().distance_sq.sqrt()));
            }
        }
        best
    }

    pub(in crate::game) fn server_armor_stand_hit(
        &self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> Option<(usize, f64, [f64; 3])> {
        let (eye, dir) = self.server_aim(lp)?;
        let reach = lp.common.pl.entity_reach;
        let (from, to) = pick_ray_segment(eye, dir, reach);
        let mut pick = PickAccumulator::new(reach * reach);
        let mut best = None;
        for (i, a) in lp.common.lv.entities.armor_stands.iter().enumerate() {
            if a.marker {
                continue;
            }
            if pick.consider_box(lp, self, a.core.id, from, to, a.bounds()) {
                let hit = pick.hovered.unwrap();
                best = Some((i, hit.distance_sq.sqrt(), hit.point));
            }
        }
        best
    }

    pub(in crate::game) fn server_painting_hit(
        &self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> Option<(usize, f64)> {
        let (eye, dir) = self.server_aim(lp)?;
        let reach = lp.common.pl.entity_reach;
        let (from, to) = pick_ray_segment(eye, dir, reach);
        let mut pick = PickAccumulator::new(reach * reach);
        let mut best = None;
        for (i, p) in lp.common.lv.entities.paintings.iter().enumerate() {
            if pick.consider_box(lp, self, p.id, from, to, aabb_extents(p.bounds())) {
                best = Some((i, pick.hovered.unwrap().distance_sq.sqrt()));
            }
        }
        best
    }

    pub(in crate::game) fn server_dragon_hit(
        &self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) -> Option<(u32, f64)> {
        let (eye, dir) = self.server_aim(lp)?;
        let reach = lp.common.pl.entity_reach;
        let (from, to) = pick_ray_segment(eye, dir, reach);
        let mut pick = PickAccumulator::new(reach * reach);
        let mut best = None;
        for (id, b) in self.common.special_targets(&lp.common) {
            if pick.consider_box(lp, self, id, from, to, b) {
                best = Some((id, pick.hovered.unwrap().distance_sq.sqrt()));
            }
        }
        best
    }

    pub(in crate::game) fn server_uses_stored_pick(&self) -> bool {
        false
    }

    fn server_pick_vehicle_step(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: u32,
    ) -> Option<u32> {
        if self.server_pick_camera_id(lp) == Some(entity) {
            return lp.common.pl.riding;
        }
        self.vehicle_of_any(lp, entity).or_else(|| {
            lp.common
                .lv
                .entities
                .armor_stands
                .iter()
                .find(|a| a.core.id == entity)
                .and_then(|a| a.vehicle)
        })
    }

    #[cfg(test)]
    pub(in crate::game) fn test_pick_vehicle_step(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: u32,
    ) -> Option<u32> {
        self.server_pick_vehicle_step(lp, entity)
    }

    fn server_pick_vehicle_root(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
    ) -> Option<u32> {
        let mut slow = id;
        let mut fast = id;
        loop {
            let Some(next) = self.server_pick_vehicle_step(lp, fast) else {
                return Some(fast);
            };
            let Some(next2) = self.server_pick_vehicle_step(lp, next) else {
                return Some(next);
            };
            fast = next2;
            slow = self.server_pick_vehicle_step(lp, slow)?;
            if slow == fast {
                return None;
            }
        }
    }

    pub(in crate::game) fn server_pick_shares_vehicle(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        id: u32,
    ) -> bool {
        let actor_root = self
            .server_pick_camera_id(lp)
            .and_then(|actor| self.server_pick_vehicle_root(lp, actor))
            .or_else(|| {
                lp.common
                    .pl
                    .riding
                    .and_then(|v| self.server_pick_vehicle_root(lp, v))
            });
        actor_root.is_some() && self.server_pick_vehicle_root(lp, id) == actor_root
    }

    pub(in crate::game) fn server_refresh_client_pick(&mut self, _partial: f32) {}
    #[allow(dead_code)]
    pub(in crate::game) fn server_release_tick_targets(&mut self) {}

    #[cfg(any(test, feature = "test-support"))]
    pub(in crate::game) fn server_set_test_forced_hit(&mut self, hit: Option<Hit>) {
        self.server.forced_hit = hit;
    }

    // Client item-use hooks (no-ops on server).
    pub(in crate::game) fn server_reset_client_item_use(&mut self) {}
    pub(in crate::game) fn server_tick_client_item_use(&mut self) {}

    // Dual-role entity & level lookups.
    pub(in crate::game) fn server_client_display_position(
        &self,
        _entity: EntityRef,
    ) -> Option<[f64; 3]> {
        None
    }

    pub(in crate::game) fn server_entity_position(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> Option<[f64; 3]> {
        match self.native_entity_target(lp, entity) {
            Some(target) => self.target_position(lp, target),
            None => self
                .native_orb_ref(lp, entity)
                .ok()
                .map(|orb| orb.core.position.components()),
        }
    }

    pub(in crate::game) fn server_client_copy_box(
        &self,
        _id: u32,
        _position: Vec3,
        vanilla: Aabb,
    ) -> Aabb {
        vanilla
    }

    pub(in crate::game) fn server_native_entity_read_target(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        entity: EntityRef,
    ) -> Option<Target> {
        self.native_entity_target(lp, entity)
    }

    pub(in crate::game) fn server_level(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        dimension: &str,
    ) -> Option<LevelRef> {
        let epoch = self.common.native_lifecycle.epoch()?;
        let levels = &self.server.levels.0;
        let dim = std::iter::once(lp.common.lv.dim())
            .chain(levels.iter_home().map(|(d, _)| d))
            .filter(|d| !levels.is_shell(*d))
            .find(|d| d.id() == dimension)?;
        Some(self.level_ref(epoch, dim.key()))
    }

    pub(in crate::game) fn server_native_current_level(
        &self,
        lp: &crate::game::server_side::ServerTurn,
    ) -> Option<LevelRef> {
        Some(self.level_ref(
            self.common.native_lifecycle.epoch()?,
            lp.common.lv.dim().key(),
        ))
    }

    // Remote motion client helpers (no-ops on server).
    pub(in crate::game) fn server_move_remote_interaction(
        &mut self,
        _id: i32,
        _position: [f64; 3],
        _has_path: bool,
        _rotation: Option<(f32, f32)>,
        _packet: MovePacket,
        _snap_old: Option<PosRot>,
    ) -> bool {
        false
    }
    pub(in crate::game) fn server_move_remote_hook(
        &mut self,
        _id: u32,
        _position: [f64; 3],
        _on_ground: bool,
    ) -> bool {
        false
    }
    pub(in crate::game) fn server_has_remote_text_display(&self, _id: i32) -> bool {
        false
    }
}

use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt2 as _;

use sunrise_gameplay_common::game::game_mode_common::GameModeCommonGameExt1 as _;

use sunrise_gameplay_common::game::held_items::HeldItemsGameExt1 as _;

use sunrise_gameplay_common::game::native_entity_refs_common::NativeEntityRefsCommonGameExt5 as _;

use sunrise_gameplay_common::game::native_server::NativeServerGameExt1 as _;

/// The console's body lease, held above both operands like `ActorScope`; the body is retired on every exit.
pub(in crate::game) struct ConsoleLease<'s, 'g> {
    game: &'s mut crate::game::ServerGame<'g>,
    lp: &'s mut crate::game::server_side::ServerTurn,
}

impl<'s, 'g> ConsoleLease<'s, 'g> {
    /// Installs `body` as the console's, binds its residency and keeps the console header's identity in step.
    pub(in crate::game) fn begin(
        game: &'s mut crate::game::ServerGame<'g>,
        lp: &'s mut crate::game::server_side::ServerTurn,
        body: Box<sunrise_sim::motion::PlayerMotion>,
    ) -> Self {
        assert!(
            game.server.players.actor_conn().is_none(),
            "a console body is leased outside a player action"
        );
        assert!(
            lp.common.pl.player.is_none(),
            "the console already holds a body"
        );
        let entity_id = body.entity_id;
        lp.common.pl.player.set_live_boxed(body);
        game.server.console_lease_depth += 1;
        let lease = Self { game, lp };
        lease.game.common.resident_entities.local_player.renew();
        lease.game.server_bind_local_player_residency(lease.lp);
        let uuid = lease.game.common.level.player_uuid.map_or(0, ints_uuid);
        let name = lease.game.acting_player_name(lease.lp).to_owned();
        lease.game.server.players.sync_identity(
            PlayerKey::CONSOLE,
            u32::MAX,
            uuid,
            entity_id,
            false,
            &name,
        );
        lease
    }

    pub(in crate::game) fn run<R>(
        &mut self,
        f: impl FnOnce(&mut crate::game::ServerGame<'g>, &mut crate::game::server_side::ServerTurn) -> R,
    ) -> R {
        f(&mut *self.game, &mut *self.lp)
    }
}

impl Drop for ConsoleLease<'_, '_> {
    /// Every exit retires the body; an unwinding one, or a depth that does not balance, skips the console's crash save.
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.game.server.players.console_faulted = true;
        }
        self.game.server_remove_local_player_body(self.lp);
        let server = &mut self.game.server;
        match server.console_lease_depth.checked_sub(1) {
            Some(depth) => server.console_lease_depth = depth,
            None => server.players.console_faulted = true,
        }
    }
}
