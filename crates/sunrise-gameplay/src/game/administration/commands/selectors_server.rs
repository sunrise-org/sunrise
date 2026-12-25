use super::{Dim, Selector, Target};
use crate::game::server_side::ServerState;
use sunrise_command::args::Sort;
use sunrise_core::{fast_hash::FxHashMap, random::RandomSource};
use sunrise_sim::store::{occupant::ServerOccupant, section_index::unpack_section};

impl crate::game::ServerGame<'_> {
    /// `f` in a scope of `dim`'s level when it is open and enterable; a level that is not contributes nothing and is never opened.
    pub(in crate::game) fn in_open_level<T>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        dim: super::Dim,
        f: impl FnOnce(&mut Self, &mut crate::game::server_side::ServerTurn) -> T,
    ) -> Option<T> {
        if dim == lp.common.lv.dim() {
            return Some(f(self, lp));
        }
        let id = crate::game::server_side::levels::LevelId::loaded(lp, self, dim)?;
        self.run_in_level(lp, id, f).ok()
    }
    /// What `target` is in the store of the level in place; none when it is in another level.
    fn stored_occupant(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        target: Target,
    ) -> Option<ServerOccupant> {
        let id = ServerState::side_resident_target_id(lp, self, target)?;
        lp.common.lv.store.by_id(mod_api::EntityId::new(id)?)
    }

    /// Sorts `candidates` in `EntityLookup.getEntities` order, the order the entities and the
    /// players were added to the level: a selector with no search box. It is also the order of
    /// `ServerLevel.players`.
    fn sort_by_lookup(&self, lp: &crate::game::server_side::ServerTurn, candidates: &mut [Target]) {
        let added: FxHashMap<ServerOccupant, usize> = lp // LOOKUP: each one's place in the lookup
            .common
            .lv
            .store
            .iter_live_lookup_occupants()
            .enumerate()
            .map(|(at, occupant)| (occupant, at))
            .collect();
        candidates.sort_by_cached_key(|&target| {
            self.stored_occupant(lp, target)
                .and_then(|occupant| added.get(&occupant).copied())
                .unwrap_or(usize::MAX)
        });
    }

    /// Sorts `candidates` in `EntitySectionStorage.getEntities` order, a selector with a search
    /// box: sections by x, then by z and y as their packed keys sort (negative after
    /// non-negative), each in the order its entities and players joined it.
    fn sort_by_section(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        candidates: &mut [Target],
    ) {
        let sections = lp.common.lv.store.sections();
        candidates.sort_by_cached_key(|&target| {
            self.stored_occupant(lp, target)
                .and_then(|occupant| sections.section_of(occupant))
                .map_or((i32::MAX, u32::MAX, u32::MAX, u32::MAX), |seat| {
                    let section = unpack_section(seat.section);
                    (section.x, section.z as u32, section.y as u32, seat.at)
                })
        });
    }

    /// The level whose store holds the player `t`.
    fn player_dim(&self, lp: &crate::game::server_side::ServerTurn, t: Target) -> Option<Dim> {
        let id = ServerState::side_resident_target_id(lp, self, t)?;
        ServerState::side_server_resident_entity(lp, self, id).map(|resident| resident.dim)
    }

    /// EntitySelector.findEntities, and findPlayers for a selector of players only.
    pub fn select(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        s: &Selector,
    ) -> Vec<Target> {
        if let Some(name) = &s.player_name {
            return self.player_named(lp, name).into_iter().collect();
        }
        if let Some(uuid) = s.uuid {
            return self.target_by_uuid(lp, uuid).into_iter().collect();
        }
        let origin = {
            let p = self.source_position(lp);
            [
                s.pos[0].unwrap_or(p[0]),
                s.pos[1].unwrap_or(p[1]),
                s.pos[2].unwrap_or(p[2]),
            ]
        };
        // EntitySelectorParser: `@e` and `@n` keep only `Entity::isAlive`. A
        // registered selector type decides for itself (`native_selector_kept`).
        let alive_only = matches!(s.kind, 'e' | 'n') && s.token.is_none();
        let mut players: Vec<Target> = Vec::new();
        match (s.kind, self.server.command_source.as_ref()) {
            // @s: the executing entity (none for a server source).
            ('s', Some(source)) => players.extend(source.entity),
            ('s', None) => players.extend(self.source_entity(lp)),
            // A guest in place is among the players, in join order.
            _ if lp.common.pl.player.is_some()
                && self.server.players.actor_conn().is_none()
                && (!alive_only
                    || lp
                        .common
                        .pl
                        .player
                        .as_ref()
                        .is_some_and(|p| p.health.health() > 0.0)) =>
            {
                players.push(Target::Player);
            }
            _ => {}
        }
        if s.kind != 's' {
            players.extend(self.player_candidates(lp, s, alive_only));
        }
        let source_dim = lp.common.lv.dim();
        // EntitySelectorParser.getSelector: dx, dy, dz or a distance maximum give the search box
        // `EntitySelector.addEntities` walks the entity sections with.
        let boxed =
            s.delta.iter().any(Option::is_some) || s.distance.is_some_and(|(_, hi)| hi.is_some());
        let mut out: Vec<(Target, f64)> = Vec::new();
        if s.kind == 's' {
            out = self.native_selector_kept(lp, s, players, origin);
        } else if !s.include_entities {
            // EntitySelector.findPlayers: `ServerLevel.players` in the order they joined the
            // level the command runs in, else `PlayerList.players`.
            if s.world_limited() {
                players.retain(|&t| self.player_dim(lp, t).is_none_or(|dim| dim == source_dim));
                self.sort_by_lookup(lp, &mut players);
            }
            out = self.native_selector_kept(lp, s, players, origin);
        } else {
            // A selector with a spatial constraint reaches the level the command
            // runs in only; an unbounded one reaches every loaded level
            // (EntitySelector.findEntities), each with its own players.
            let dims = if s.world_limited() {
                vec![source_dim]
            } else {
                self.loaded_level_order(lp)
            };
            let players: Vec<(Dim, Target)> = players
                .into_iter()
                .map(|t| (self.player_dim(lp, t).unwrap_or(source_dim), t))
                .collect();
            for dim in dims {
                let mut candidates: Vec<Target> = players
                    .iter()
                    .filter(|(at, _)| *at == dim)
                    .map(|&(_, t)| t)
                    .collect();
                let kept = self.in_open_level(lp, dim, |g, lp| {
                    candidates.extend(g.level_candidates(lp, alive_only));
                    // The sorts are stable, so this order also breaks their ties.
                    if boxed {
                        g.sort_by_section(lp, &mut candidates);
                    } else {
                        g.sort_by_lookup(lp, &mut candidates);
                    }
                    g.native_selector_kept(lp, s, candidates, origin)
                });
                out.extend(kept.into_iter().flatten());
            }
        }
        match s.sort {
            Sort::Nearest => out.sort_by(|a, b| a.1.total_cmp(&b.1)),
            Sort::Furthest => out.sort_by(|a, b| b.1.total_cmp(&a.1)),
            Sort::Random => {
                for i in (1..out.len()).rev() {
                    let j = lp
                        .common
                        .lv
                        .world
                        .random
                        .get_mut()
                        .next_int_bound(i as i32 + 1)
                        .unwrap_or(0) as usize;
                    out.swap(i, j);
                }
            }
            Sort::Arbitrary => {}
        }
        out.into_iter()
            .take(s.limit.max(1))
            .map(|(t, _)| t)
            .collect()
    }
}

use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt2 as _;

use sunrise_gameplay_common::game::side_ops::world::SideOps as _;

#[cfg(test)]
#[path = "selector_order_tests.rs"]
mod selector_order_tests;
