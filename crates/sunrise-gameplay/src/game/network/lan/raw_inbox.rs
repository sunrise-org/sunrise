//! Reborrow live world state after a turn that ran outside the Hub.
use super::*;
use sunrise_gameplay_common::game::Dim;

impl crate::game::ServerGame<'_> {
    pub(in crate::game::server_side) fn resume_raw_inbox(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        hub: &mut Hub,
        entities: &[sunrise_sim::lan::entity::EntityState],
        spawn: [f64; 3],
    ) -> Vec<HostEvent> {
        // Raw transactions finished above. Reborrow current world state only
        // now; no callback captures a TickCtx or an as_player world swap.
        let clock_rate = self.network_clock_rate();
        let mut ctx = TickCtx {
            sea_level: lp
                .common
                .lv
                .end
                .locator()
                .map_or(63, |terrain| terrain.sea_level()),
            world: &mut lp.common.lv.world,
            entities,
            next_entity: &mut self.server.next_entity,
            game_time: self.common.level_data.game_time,
            spawn,
            spawn_angle: self.common.level.world_spawn_angle,
            spawn_dimension: sunrise_gameplay_common::game::Dim::of_world_spawn(&self.common.level)
                .id(),
            difficulty: i32::from(self.common.ui.difficulty),
            difficulty_locked: self.common.level.difficulty_locked,
            clock_rate,
            tick_rate: self.common.clock.rate(),
            tick_frozen: self.common.clock.frozen(),
            tick_steps: self.common.clock.step_state(),
            collision: Some(self.common.collision),
            border: &lp.common.lv.border,
            streaming: Some(&lp.lv.streaming),
            ticking: Some(lp.lv.chunk_ticking.tickets.levels()),
        };
        hub.drain_packets(&mut ctx, &mut self.server.players)
    }
}

impl crate::game::ServerGame<'_> {
    pub(in crate::game::server_side) fn drain_raw_turns(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mut host: LanHost,
        mut events: Vec<HostEvent>,
        entities: &[sunrise_sim::lan::entity::EntityState],
        spawn: [f64; 3],
    ) -> Option<LanHost> {
        let source = lp.common.lv.dim();
        let mut other_entities = States::default();
        let mut active_spawn = spawn;
        loop {
            let active_entities = if lp.common.lv.dim() == source {
                entities
            } else {
                other_entities.as_slice()
            };
            let back = sunrise_level::spans::time("lan_events", || {
                self.lan_process_events(lp, host, events, active_entities, active_spawn)
            });
            let Some(back) = back else {
                if lp.common.lv.dim() != source {
                    lp.lv.lan_states = std::mem::take(&mut other_entities);
                    if let Err(error) = self.enter_level(lp, source) {
                        log::error!("could not reopen {}: {error}", source.id());
                    }
                }
                return None;
            };
            host = back;

            let next = host
                .hub
                .packet_resume_dimension()
                .map_or(source, Dim::from_id);
            if next != lp.common.lv.dim() {
                if lp.common.lv.dim() != source {
                    lp.lv.lan_states = std::mem::take(&mut other_entities);
                }
                // The teleport has already opened its destination. Resume only the
                // travelling connection there, with that level's world and solids.
                self.server.lan = Some(host);
                if let Err(error) = self.enter_level(lp, next) {
                    log::error!("could not reopen {}: {error}", next.id());
                    return None;
                }
                host = self.server.lan.take()?;
                active_spawn = if next == source {
                    spawn
                } else {
                    other_entities = std::mem::take(&mut lp.lv.lan_states);
                    self.world_spawn_position()
                };
                let mut solids = std::mem::take(&mut host.hub.move_solids);
                self.fill_move_solids(lp, &mut solids, !host.hub.guests.is_empty());
                host.hub.move_solids = solids;
            }
            if !host.hub.packets_paused() {
                return Some(host);
            }
            let active_entities = if lp.common.lv.dim() == source {
                entities
            } else {
                other_entities.as_slice()
            };
            events = sunrise_level::spans::time("lan_drain", || {
                self.resume_raw_inbox(lp, &mut host.hub, active_entities, active_spawn)
            });
        }
    }
}
