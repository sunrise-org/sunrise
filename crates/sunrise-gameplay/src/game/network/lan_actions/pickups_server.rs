use super::*;
use crate::game::server_side::players::ServerPlayersRef;
use sunrise_gameplay_common::game::GameGameExt3 as _;

impl crate::game::ServerGame<'_> {
    /// `Player.aiStep` touching arrows in the guest's box grown by (1, 0.5, 1):
    /// `AbstractArrow.playerTouch` for a guest, as `touch_arrows` does for the
    /// host's player. The guest's own client plays the pickup sound
    /// (`handleTakeItemEntity`).
    pub fn guest_arrows(&mut self, lp: &mut crate::game::server_side::ServerTurn, gi: usize) {
        use sunrise_sim::entities::arrows::Touch;
        let Some(conn) = self
            .server
            .lan
            .as_ref()
            .map(|host| host.hub.guests[gi].conn)
        else {
            return;
        };
        let Some((id, at, creative, unable, dims, player, name)) =
            self.command_guest_read(lp, conn).map(|g| {
                (
                    g.entity_id,
                    g.position(),
                    g.creative(),
                    g.spectator() || g.body.death.dead || g.body.body.health() <= 0.0,
                    g.dimensions(),
                    g.uuid,
                    g.name.clone(),
                )
            })
        else {
            return;
        };
        if unable || lp.common.lv.entities.projectiles.is_empty() {
            return;
        }
        let w = f64::from(dims.width) / 2.0;
        let reach = Aabb::new(
            Vec3::new(at[0] - w, at[1], at[2] - w),
            Vec3::new(at[0] + w, at[1] + f64::from(dims.height), at[2] + w),
        )
        .inflate(Vec3::new(1.0, 0.5, 1.0));
        let picked = self.with_lifted_projectiles(
            lp,
            sunrise_sim::join_seq::RestoreOrder::SurvivorsFirst,
            |game, lp, projectiles| {
                #[cfg(any(test, feature = "test-support"))]
                crate::game::server_side::entity_server::taken_pass_tests::after_take(game, lp);
                let mut picked = Vec::new();
                projectiles.retain(|shot| {
                    let Some(a) = shot.arrow.as_ref().filter(|a| !a.removed) else {
                        return true;
                    };
                    let p = shot.core.position;
                    let bounds = Aabb::new(
                        Vec3::new(p.x - 0.25, p.y, p.z - 0.25),
                        Vec3::new(p.x + 0.25, p.y + 0.5, p.z + 0.25),
                    );
                    if !bounds.intersects(reach) {
                        return true;
                    }
                    let taken = match a.player_touch(creative) {
                        Touch::Ignore => false,
                        Touch::Take => true,
                        // Inventory.add: a creative player takes what does not fit.
                        Touch::Give(stack) => {
                            game.as_player(lp, conn, |g, lp| g.add_stack_to_inventory(lp, stack))
                                .flatten()
                                .is_none()
                                || creative
                        }
                    };
                    if taken {
                        crate::game::record_departure!(
                            lp.common.lv.dim(),
                            shot.core.id,
                            shot.entity_type(),
                            Some("discarded")
                        );
                        picked.push(shot.clone());
                    }
                    !taken
                });
                picked
            },
        );
        for shot in picked {
            if let Some(arrow) = shot.arrow.as_ref() {
                self.native_player_pickup_arrow(
                    lp,
                    player,
                    &name,
                    shot.core.id,
                    &arrow.pickup_item.item,
                );
            }
            if let Some(host) = self.server.lan.as_ref() {
                let players = ServerPlayersRef::new(&self.server.players, &lp.common.pl, &lp.pl);
                host.hub
                    .take_item(lp.lv.hub_level(), shot.core.id as i32, id, 1, at, &players);
            }
        }
    }
    /// `Player.tick`'s takeXpDelay and `Player.aiStep`'s touch of experience orbs.
    pub fn guest_orbs(&mut self, lp: &mut crate::game::server_side::ServerTurn, gi: usize) {
        let Some(conn) = self
            .server
            .lan
            .as_ref()
            .map(|host| host.hub.guests[gi].conn)
        else {
            return;
        };
        let Some(g) = self.command_guest_read(lp, conn) else {
            return;
        };
        let own = g.bounds();
        let vehicle = g.body.vehicle;
        let (key, id, at, player, name) = (
            g.row.player,
            g.entity_id,
            g.position(),
            g.uuid,
            g.name.clone(),
        );
        let unable = g.spectator() || g.body.death.dead || g.body.body.health() <= 0.0;
        let Some(play) = self.server.players.get_mut(key) else {
            return;
        };
        let cooldown = if play.server.xp_delay > 0 {
            play.server.xp_delay -= 1;
            Some(play.server.xp_delay)
        } else {
            None
        };
        if let Some(cooldown) = cooldown {
            self.native_player_exp_cooldown_change(lp, player, &name, cooldown);
        }
        let delayed = self
            .server
            .players
            .get(key)
            .is_some_and(|play| play.server.xp_delay > 0);
        if unable || delayed {
            return;
        }
        let area = match vehicle.and_then(|v| self.guest_target_box(lp, gi, v as i32)) {
            Some(vehicle) => own.union_bounds(vehicle).inflate(Vec3::new(1.0, 0.0, 1.0)),
            None => own.inflate(Vec3::new(1.0, 0.5, 1.0)),
        };
        let (min, max) = (
            [
                area.min_position().x,
                area.min_position().y,
                area.min_position().z,
            ],
            [
                area.max_position().x,
                area.max_position().y,
                area.max_position().z,
            ],
        );
        let touching: Vec<usize> = lp
            .common
            .lv
            .entities
            .orbs
            .iter()
            .enumerate()
            .filter(|(_, o)| {
                o.core.position.x + 0.25 > min[0]
                    && o.core.position.x - 0.25 < max[0]
                    && o.core.position.y + 0.5 > min[1]
                    && o.core.position.y < max[1]
                    && o.core.position.z + 0.25 > min[2]
                    && o.core.position.z - 0.25 < max[2]
            })
            .map(|(i, _)| i)
            .collect();
        if touching.is_empty() {
            return;
        }
        let pick = lp
            .common
            .lv
            .world
            .random
            .next_int_bound(touching.len() as i32)
            .unwrap_or(0) as usize;
        self.guest_take_orb(lp, conn, id, at, player, &name, touching[pick]);
    }

    /// `ExperienceOrb.playerTouch` for guest `conn` (entity `id`, at `at`, named `name`) and the
    /// orb at `index`: the `pickup_xp` hook, then the delay, the take, Mending and the points. False
    /// when a mod vetoed or removed the orb.
    pub(in crate::game) fn guest_take_orb(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        conn: u32,
        id: i32,
        at: [f64; 3],
        player: u128,
        name: &str,
        index: usize,
    ) -> bool {
        // A merged orb gives its value once per count and goes at zero.
        let join = lp.common.lv.entities.orbs[index].core.join;
        let orb_id = lp.common.lv.entities.orbs[index].core.id;
        // Swapping the guest in costs: only when a mod hears the pickup.
        let listened = (self.server.serving.is_some() || self.common.options.dedicated.is_some())
            && mod_api::__private::listened(mod_api::HookId::PickupXp);
        if listened && let Some(epoch) = self.common.native_lifecycle.epoch() {
            let orb = mod_api::ExperienceOrbRef::new(mod_api::EntityRef::new(epoch, orb_id));
            let mut canceled = false;
            let dimension = lp.common.lv.dim().id();
            let called = self.as_player_here(lp, conn, |game, lp| {
                let player = game.native_acting_id(lp);
                game.native_pickup_xp(lp, player, dimension, orb, &mut canceled);
            });
            if called.is_none() || canceled {
                return false;
            }
        }
        // A callback may have committed a discard: the row stays until removals flush.
        let live = |game: &Self, lp: &crate::game::server_side::ServerTurn| {
            !game.server.held_out.contains(&orb_id)
                && game.resident_source_target_visible(
                    lp,
                    lp.common.lv.dim().key(),
                    crate::game::commands::Target::Orb(orb_id),
                )
        };
        if !live(self, lp) {
            return false;
        }
        let Some(index) = lp.common.lv.entities.orbs.locate(join) else {
            return false;
        };
        let (orb_value, orb_pos) = {
            let orb = &lp.common.lv.entities.orbs[index];
            (orb.value, orb.core.position)
        };
        // ExperienceOrb.playerTouch: delay, take, repair/award positive value,
        // then decrement count and discard at zero.
        if self.server.players.actor_conn() == Some(conn) {
            // In the guest's own turn its `takeXpDelay` is in place; the turn's end saves it.
            lp.pl.xp_delay = 2;
        } else if let Some(host) = self.server.lan.as_ref()
            && let Some(play) = self.server.players.by_conn_mut(host, conn)
        {
            play.server.xp_delay = 2;
        }
        self.native_player_exp_cooldown_change(lp, player, name, 2);
        if let Some(host) = self.server.lan.as_ref() {
            let players = ServerPlayersRef::new(&self.server.players, &lp.common.pl, &lp.pl);
            host.hub
                .take_item(lp.lv.hub_level(), orb_id as i32, id, 1, at, &players);
        }
        let mut random = sunrise_level::random_source::create();
        let pitch = (random.next_float() - random.next_float()) * 0.35 + 0.9;
        self.server_play_sound(
            "minecraft:entity.experience_orb.pickup",
            [orb_pos.x, orb_pos.y, orb_pos.z],
            0.1,
            pitch,
        );
        self.as_player_here(lp, conn, |game, lp| {
            let rest = game.mending(lp, orb_value);
            if rest > 0 {
                game.give_experience_points(lp, rest);
            }
        });
        if !live(self, lp) {
            return false;
        }
        if let Some(index) = lp.common.lv.entities.orbs.locate(join) {
            if lp.common.lv.entities.orbs[index].count <= 1 {
                self.remove_orb(lp, index);
            } else {
                lp.common.lv.entities.orbs[index].count -= 1;
            }
        }
        true
    }
    /// Dropped items touching a guest go into their inventory
    /// (`ItemEntity.playerTouch`, then `ServerPlayer.onItemPickup`).
    pub fn guest_pickups(&mut self, lp: &mut crate::game::server_side::ServerTurn, gi: usize) {
        let Some(conn) = self
            .server
            .lan
            .as_ref()
            .map(|host| host.hub.guests[gi].conn)
        else {
            return;
        };
        let Some((mode, position, id, uuid)) = self.command_guest_read(lp, conn).map(|g| {
            (
                g.game_mode(),
                g.position(),
                g.entity_id,
                sunrise_sim::lan::playerdata::uuid_ints(g.uuid),
            )
        }) else {
            return;
        };
        if mode == SPECTATOR || lp.common.lv.entities.dropped.is_empty() {
            return;
        }
        // The test below takes items whose position is less than 1.5 from
        // the player's on x and z: their boxes reach these columns.
        if let Some(columns) = self.server.pickup_columns.as_mut()
            && !columns.may_reach_area(
                &lp.common.lv.entities.dropped,
                (
                    (position[0] - 1.5).floor() as i32,
                    (position[0] + 1.5).floor() as i32,
                ),
                (
                    (position[2] - 1.5).floor() as i32,
                    (position[2] + 1.5).floor() as i32,
                ),
            )
        {
            return;
        }
        let listens = mod_api::__private::listened(mod_api::HookId::ItemPickedUp);
        let near: Vec<_> = lp
            .common
            .lv
            .entities
            .dropped
            .iter()
            .filter(|d| {
                (listens
                    || Self::pickup_decision(
                        d.pickup_delay,
                        d.target,
                        uuid,
                        mod_api::TriState::Default,
                    ))
                    && (d.core.position.x - position[0]).abs() < 1.5
                    && (d.core.position.z - position[2]).abs() < 1.5
                    && d.core.position.y > position[1] - 0.6
                    && d.core.position.y < position[1] + 2.4
            })
            .map(|d| d.core.id)
            .collect();
        let mut taken = Vec::new();
        for item_id in near.into_iter().rev() {
            self.native_guest_pickup(lp, conn, item_id, uuid, &mut taken);
        }
        // Entity.take: the clients play the pickup sound themselves
        // (handleTakeItemEntity).
        if let Some(host) = self.server.lan.as_ref() {
            let players = ServerPlayersRef::new(&self.server.players, &lp.common.pl, &lp.pl);
            let level = lp.lv.hub_level();
            for (item, count) in taken {
                host.hub
                    .take_item(level, item as i32, id, count as i32, position, &players);
            }
        }
    }
}

use sunrise_gameplay_common::game::held_items::HeldItemsGameExt1 as _;

use sunrise_gameplay_common::game::native_hooks::ModGameExt1 as _;

use sunrise_gameplay_common::game::GameGameExt1 as _;

use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt2 as _;
