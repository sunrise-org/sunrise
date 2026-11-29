use super::*;
use sunrise_gameplay_common::game::GameGameExt3 as _;

/// Who takes an orb in `take_orb`.
pub(in crate::game) enum OrbTaker {
    /// The host's own player.
    Host,
    /// Guest `conn`: its entity `id`, its UUID `player` and its `name`.
    Guest {
        conn: u32,
        id: i32,
        player: u128,
        name: String,
    },
}

impl crate::game::ServerGame<'_> {
    /// `Player.aiStep` touching arrows in the guest's box grown by (1, 0.5, 1):
    /// `AbstractArrow.playerTouch` for a guest, as `touch_arrows` does for the
    /// host's player. `LivingEntity.take` sends the take to every guest tracking the arrow
    /// (`ServerChunkCache.sendToTrackingPlayers`), whose client plays the pickup sound
    /// (`handleTakeItemEntity`).
    pub fn guest_arrows(&mut self, gi: usize) {
        use sunrise_sim::entities::arrows::Touch;
        let Some(host) = self.server.lan.as_ref() else {
            return;
        };
        let (conn, id, at, creative, unable, dims, player, name) = {
            let g = &host.hub.guests[gi];
            (
                g.conn,
                g.entity_id,
                g.position,
                g.creative(),
                g.spectator() || g.dead || g.health <= 0.0,
                g.dimensions(),
                g.uuid,
                g.name.clone(),
            )
        };
        if unable || self.common.entities.projectiles.is_empty() {
            return;
        }
        let w = f64::from(dims.width) / 2.0;
        let reach = Aabb::new(
            Vec3::new(at[0] - w, at[1], at[2] - w),
            Vec3::new(at[0] + w, at[1] + f64::from(dims.height), at[2] + w),
        )
        .inflate(Vec3::new(1.0, 0.5, 1.0));
        let picked = self.with_lifted_projectiles(
            sunrise_sim::join_seq::RestoreOrder::SurvivorsFirst,
            |game, projectiles| {
                #[cfg(any(test, feature = "test-support"))]
                crate::game::server_side::entity_server::taken_pass_tests::after_take(game);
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
                            game.as_guest(conn, |g| g.add_stack_to_inventory(stack))
                                .flatten()
                                .is_none()
                                || creative
                        }
                    };
                    if taken {
                        crate::game::record_departure!(
                            game.common.dim,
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
                    player,
                    &name,
                    shot.core.id,
                    &arrow.pickup_item.item,
                );
            }
            if let Some(host) = self.server.lan.as_ref() {
                host.hub.take_item_tracked(shot.core.id as i32, id, 1);
            }
        }
    }
    /// `Player.tick`'s takeXpDelay and `Player.aiStep`'s touch of experience orbs.
    pub fn guest_orbs(&mut self, gi: usize) {
        let Some(host) = self.server.lan.as_mut() else {
            return;
        };
        let g = &host.hub.guests[gi];
        let own = g.bounds();
        let vehicle = g.vehicle;
        let (conn, id, player, name) = (g.conn, g.entity_id, g.uuid, g.name.clone());
        let unable = g.spectator() || g.dead || g.health <= 0.0;
        let play = host.play.entry(conn).or_default();
        let cooldown = if play.xp_delay > 0 {
            play.xp_delay -= 1;
            Some(play.xp_delay)
        } else {
            None
        };
        if let Some(cooldown) = cooldown {
            self.native_player_exp_cooldown_change(player, &name, cooldown);
        }
        let delayed = self
            .server
            .lan
            .as_ref()
            .is_none_or(|host| host.play.get(&conn).is_some_and(|play| play.xp_delay > 0));
        if unable {
            return;
        }
        let area = match vehicle.and_then(|v| self.guest_target_box(gi, v as i32)) {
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
        // `Util.getRandom(orbs, this.random)`, as the host's pass: the guest's own random, its
        // body's, drawn whether or not takeXpDelay runs (`ExperienceOrb.playerTouch` then takes
        // nothing). A guest with no body yet (before its first turn builds one) draws from a
        // fresh entity random instead, as a new body's would be, and never from the level's.
        let orbs = &self.common.entities.orbs;
        let Some(host) = self.server.lan.as_mut() else {
            return;
        };
        let pick =
            crate::game::server_side::item_entities::pick_touching_orb(orbs, (min, max), |count| {
                use sunrise_core::random::RandomSource;
                host.hub
                    .guests
                    .update(gi, |g| match g.motion.as_mut() {
                        Some(body) => body.random.next_int_bound(count),
                        None => sunrise_level::random_source::entity().next_int_bound(count),
                    })
                    .unwrap_or(0)
            });
        let Some(index) = pick.filter(|_| !delayed) else {
            return;
        };
        self.take_orb(
            OrbTaker::Guest {
                conn,
                id,
                player,
                name,
            },
            index,
            false,
        );
    }

    /// The `takeXpDelay` of `taker`, the player whose inventory and experience `take_orb` reaches.
    fn orb_taker_delay(&self, taker: &OrbTaker) -> u32 {
        match taker {
            OrbTaker::Guest { conn, .. } if self.server.lan_acting != Some(*conn) => self
                .server
                .lan
                .as_ref()
                .and_then(|host| host.play.get(conn))
                .map_or(0, |play| play.xp_delay),
            // The guest whose turn it is, or the host's own: in place.
            OrbTaker::Guest { .. } | OrbTaker::Host => self.server.xp_delay,
        }
    }

    /// Runs `f` as `taker`: in place for the host's own player, in the guest's turn for a guest
    /// (`as_guest_here`). None when the guest's turn is refused.
    fn as_orb_taker<R>(&mut self, taker: &OrbTaker, f: impl FnOnce(&mut Self) -> R) -> Option<R> {
        match taker {
            OrbTaker::Host => Some(f(self)),
            OrbTaker::Guest { conn, .. } => self.as_guest_here(*conn, f),
        }
    }

    /// `ExperienceOrb.playerTouch` for `taker` and the orb at `index`, the one sequence of the
    /// host's pass, the guests' pass and `touch_orb` (`api`): `pickup_xp` when a mod hears it,
    /// then `takeXpDelay = 2`, `LivingEntity.take`, Mending with the orb's signed value and the
    /// rest as points, then one off the orb's count, discarding it at 0. After a listener ran,
    /// the taker's `takeXpDelay` and the orb are checked again, as the listener may have taken
    /// another orb or this one. True once the delay is set: the pickup has committed, whatever a
    /// later listener does to the orb. False when a mod vetoed, a delay started meanwhile or the
    /// orb is gone.
    ///
    /// From the start to the count's update the orb is in `touching_orbs`, so a `touch_orb` of
    /// it from any callback on the way (`pickup_xp`, `player_exp_cooldown_change`,
    /// `player_item_mend`, `player_xp_change`), for any player, is refused (`player_touch_orb`):
    /// one count gives its value once. A callback that discards the orb leaves its row until
    /// removals flush, and one that kills it takes the row out at once; the checks after the
    /// callbacks and after Mending see either and leave the take and the count alone.
    ///
    /// The take goes to every guest tracking the orb (`LivingEntity.take` through
    /// `ServerChunkCache.sendToTrackingPlayers`), wherever the collector stands, the collector's
    /// own client included (single player's owner is a placed guest too), and is the pickup's
    /// sound and animation (`ClientPacketListener.handleTakeItemEntity` plays them): no
    /// positional sound is queued besides. None goes for an orb a `player_exp_cooldown_change`
    /// listener discarded, as `LivingEntity.take` sends only `if (!entity.isRemoved())`.
    pub(in crate::game) fn take_orb(&mut self, taker: OrbTaker, index: usize, api: bool) -> bool {
        let orb_id = self.common.entities.orbs[index].core.id;
        self.server.touching_orbs.push(orb_id);
        let taken = self.take_orb_sequence(taker, index, api);
        self.server.touching_orbs.pop();
        taken
    }

    /// `take_orb`'s sequence.
    fn take_orb_sequence(&mut self, taker: OrbTaker, index: usize, api: bool) -> bool {
        let join = self.common.entities.orbs[index].core.join;
        let orb_id = self.common.entities.orbs[index].core.id;
        // Swapping the guest in costs: only when a mod hears the pickup.
        let server = self.server.serving.is_some()
            || self.common.options.dedicated.is_some()
            || (matches!(taker, OrbTaker::Host) && self.common.is_logical_server());
        let listened = server && mod_api::__private::listened(mod_api::HookId::PickupXp);
        if listened && let Some(epoch) = self.common.native_lifecycle.epoch() {
            let orb = mod_api::ExperienceOrbRef::new(mod_api::EntityRef::new(epoch, orb_id));
            let mut canceled = false;
            let dimension = self.common.dim.id();
            let called = self.as_orb_taker(&taker, |game| {
                let player = game.native_acting_id();
                game.native_pickup_xp(player, dimension, orb, &mut canceled);
            });
            // A listener that took an orb for this player started its delay: this one waits.
            if called.is_none() || canceled || self.orb_taker_delay(&taker) > 0 {
                return false;
            }
        }
        // `Entity.isRemoved` of the orb after a callback: a discard marks the row and it stays
        // until removals flush, while a kill takes the row out at once with no mark.
        let live = |game: &Self| {
            game.common.entities.orbs.locate(join).is_some()
                && !game.server.held_out.contains(&orb_id)
                && game.resident_source_target_visible(
                    game.common.dim.key(),
                    crate::game::commands::Target::Orb(orb_id),
                )
        };
        if !live(self) {
            return false;
        }
        let Some(index) = self.common.entities.orbs.locate(join) else {
            return false;
        };
        let orb_value = self.common.entities.orbs[index].value;
        // ExperienceOrb.playerTouch: delay, take, repair/award positive value,
        // then decrement count and discard at zero.
        match &taker {
            OrbTaker::Guest { conn, .. } if self.server.lan_acting != Some(*conn) => {
                if let Some(host) = self.server.lan.as_mut() {
                    host.play.entry(*conn).or_default().xp_delay = 2;
                }
            }
            // In the guest's own turn its `takeXpDelay` is in place; the turn's end saves it.
            OrbTaker::Guest { .. } | OrbTaker::Host => self.server.xp_delay = 2,
        }
        // `player_exp_cooldown_change` for a guest, and for the host's own player on
        // `touch_orb`. The host's own pass keeps its behaviour: its `tick_experience` never fires
        // the hook, not on the countdown either.
        let collector = match &taker {
            OrbTaker::Guest {
                id, player, name, ..
            } => {
                self.native_player_exp_cooldown_change(*player, name, 2);
                *id
            }
            OrbTaker::Host => {
                if api {
                    let player = self.native_acting_id();
                    let name = self.common.options.player_name();
                    self.native_player_exp_cooldown_change(player, &name, 2);
                }
                self.own_entity_id()
            }
        };
        // `LivingEntity.take` sends only `if (!entity.isRemoved())`: a cooldown listener may have
        // discarded the orb.
        if live(self)
            && let Some(host) = self.server.lan.as_ref()
        {
            host.hub.take_item_tracked(orb_id as i32, collector, 1);
        }
        self.as_orb_taker(&taker, |game| {
            let rest = game.mending(orb_value);
            if rest > 0 {
                game.give_experience_points(rest);
            }
        });
        if live(self)
            && let Some(index) = self.common.entities.orbs.locate(join)
        {
            if self.common.entities.orbs[index].count <= 1 {
                self.remove_orb(index);
            } else {
                self.common.entities.orbs[index].count -= 1;
            }
        }
        true
    }
    /// Dropped items touching a guest go into their inventory
    /// (`ItemEntity.playerTouch`, then `ServerPlayer.onItemPickup`).
    pub fn guest_pickups(&mut self, gi: usize) {
        let Some(host) = self.server.lan.as_ref() else {
            return;
        };
        let (conn, mode, position, id, uuid) = {
            let g = &host.hub.guests[gi];
            (
                g.conn,
                g.game_mode,
                g.position,
                g.entity_id,
                sunrise_sim::lan::playerdata::uuid_ints(g.uuid),
            )
        };
        if mode == SPECTATOR || self.common.entities.dropped.is_empty() {
            return;
        }
        // The test below takes items whose position is less than 1.5 from
        // the player's on x and z: their boxes reach these columns.
        if let Some(columns) = self.server.pickup_columns.as_mut()
            && !columns.may_reach_area(
                &self.common.entities.dropped,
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
        let near: Vec<_> = self
            .common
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
        // Each pickup sends its own take in order (`LivingEntity.take` after the Post notice,
        // before the statistic and the criterion), to every guest tracking the item.
        for item_id in near.into_iter().rev() {
            self.native_guest_pickup(conn, item_id, uuid, id);
        }
    }
}

use sunrise_gameplay_common::game::held_items::HeldItemsGameExt1 as _;

use sunrise_gameplay_common::game::native_hooks::ModGameExt1 as _;

use sunrise_gameplay_common::game::GameGameExt1 as _;

use sunrise_gameplay_common::game::player_identity::PlayerIdentityGameExt1 as _;
