use super::{Selector, Target};
use sunrise_command::args::Sort;
use sunrise_core::random::RandomSource;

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
    /// EntitySelector.findEntities.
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
        let mut source_candidates: Vec<Target> = Vec::new();
        match (s.kind, self.server.command_source.as_ref()) {
            // @s: the executing entity (none for a server source).
            ('s', Some(source)) => source_candidates.extend(source.entity),
            ('s', None) => source_candidates.extend(self.source_entity(lp)),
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
                source_candidates.push(Target::Player);
            }
            _ => {}
        }
        if s.kind != 's' {
            source_candidates.extend(self.player_candidates(lp, s, alive_only));
        }
        let source_dim = lp.common.lv.dim();
        // EntitySelectorParser.getSelector: dx, dy, dz or a distance maximum give the search box
        // `EntitySelector.addEntities` walks the entity sections with.
        let boxed =
            s.delta.iter().any(Option::is_some) || s.distance.is_some_and(|(_, hi)| hi.is_some());
        // EntitySelector.findPlayers: a selector of players never walks a level's entities.
        let walks_entities = s.kind != 's'
            && s.include_entities
            && !s
                .types
                .iter()
                .any(|(ty, negated)| !negated && ty == "minecraft:player");
        // A selector with a spatial constraint reaches the level the command
        // runs in only; an unbounded one reaches every loaded level
        // (EntitySelector.findEntities).
        let dims = if s.world_limited() || !walks_entities {
            vec![source_dim]
        } else {
            self.loaded_level_order(lp)
        };
        let mut out: Vec<(Target, f64)> = Vec::new();
        for dim in dims {
            let kept = self.in_open_level(lp, dim, |g, lp| {
                let mut candidates = Vec::new();
                if dim == source_dim {
                    candidates.append(&mut source_candidates);
                }
                if walks_entities {
                    candidates.extend(g.level_candidates(lp, alive_only));
                }
                let mut kept = g.select_in_level(lp, candidates, s, origin);
                if walks_entities {
                    // The sorts are stable, so this order also breaks their ties.
                    let players = kept.partition_point(|(target, _)| target.is_player());
                    Self::order_selected(lp, &mut kept[players..], boxed);
                }
                if s.token.is_none() {
                    return kept;
                }
                // A mod's type is asked in the listed order.
                let listed = kept.into_iter().map(|(target, _)| target).collect();
                g.native_selector_kept(lp, s, listed, origin)
            });
            out.extend(kept.into_iter().flatten());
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

#[cfg(test)]
#[path = "selector_order_tests.rs"]
mod selector_order_tests;
