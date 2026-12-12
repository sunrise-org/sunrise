use super::*;
use sunrise_sim::store::{base::EntityBase, key::EntityKey};

impl crate::game::ServerGame<'_> {
    /// `Animal.finalizeSpawnChildFromBreeding` before the experience orb.
    pub(in crate::game) fn finalize_breeding(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        parent_key: EntityKey,
        parent: &Mob,
        parent_base: &EntityBase,
        partner: u32,
        child: Option<(&Mob, &EntityBase, sunrise_sim::mobs::MobSyncedRef<'_>)>,
        order: OrbOrder,
        reset_parent: bool,
    ) {
        let parent_id = parent_base.id.get();
        let parent_synced = sunrise_sim::mobs::mob_synced_ref(&lp.common.lv.store, parent_key);
        if let (Some(cause), Some(parent_synced)) = (
            breeding_credit(&mut self.server.love_cause, parent_id, partner),
            parent_synced,
        ) {
            let parent_view = self.mob_entity(lp, parent, parent_base, parent_synced);
            let partner_view = self
                .mob_key_by_id(lp, partner)
                .and_then(|key| {
                    let read = sunrise_sim::mobs::mob_read(
                        &lp.common.lv.bodies.mobs,
                        &lp.common.lv.store,
                        key,
                    )?;
                    Some(self.mob_entity(lp, read.mob, read.base, read.synced))
                })
                .unwrap_or_else(|| parent_view.clone());
            let child_view =
                child.map(|(child, base, synced)| self.mob_entity(lp, child, base, synced));
            let who = cause.map_or(
                super::super::commands::Target::Player,
                super::super::commands::Target::Guest,
            );
            self.for_player(lp, who, |g, lp| {
                g.award_custom_stat(lp, "animals_bred", 1);
                g.trigger_bred(lp, &parent_view, &partner_view, child_view.as_ref());
            });
        }
        if reset_parent {
            self.with_mob_turn(lp, parent_key, |t| {
                sunrise_sim::mobs::finalize::set_age(t.mob, t.base, t.synced, 6000, None);
                t.mob.extra.in_love = 0;
            });
        }
        if let Some(key) = self.mob_key_by_id(lp, partner) {
            self.with_mob_turn(lp, key, |t| {
                sunrise_sim::mobs::finalize::set_age(t.mob, t.base, t.synced, 6000, None);
                t.mob.extra.in_love = 0;
            });
        }
        // TurtleBreedGoal overrides Animal's finalization and never broadcasts hearts.
        if order == OrbOrder::BeforeChild && parent.species() != Species::Turtle {
            self.mob_event_particles(lp, parent_id, 18);
        }
    }
}
