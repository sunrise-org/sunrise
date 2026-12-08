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
        child: Option<(&Mob, &EntityBase)>,
        order: OrbOrder,
        reset_parent: bool,
    ) {
        let parent_id = parent_base.id.get();
        if let Some(cause) = breeding_credit(&mut self.server.love_cause, parent_id, partner) {
            let parent_view = self.mob_entity(lp, parent, parent_base);
            let partner_view = self
                .mob_key_by_id(lp, partner)
                .and_then(|key| {
                    let m = lp.common.lv.bodies.mobs.get(key)?;
                    let base = lp.common.lv.store.base(key)?;
                    Some(self.mob_entity(lp, m, base))
                })
                .unwrap_or_else(|| parent_view.clone());
            let child_view = child.map(|(child, base)| self.mob_entity(lp, child, base));
            let who = cause.map_or(
                super::super::commands::Target::Player,
                super::super::commands::Target::Guest,
            );
            self.for_player(lp, who, |g, lp| {
                g.award_custom_stat(lp, "animals_bred", 1);
                g.trigger_bred(lp, &parent_view, &partner_view, child_view.as_ref());
            });
        }
        if reset_parent
            && let Some(mut base) = lp.common.lv.store.base(parent_key).copied()
            && let Some(p) = lp.common.lv.bodies.mobs.get_mut(parent_key)
        {
            sunrise_sim::mobs::finalize::set_age(p, &mut base, 6000, None);
            p.extra.in_love = 0;
            self.commit_base(lp, parent_key, &base);
        }
        if let Some(key) = self.mob_key_by_id(lp, partner)
            && let Some(mut base) = lp.common.lv.store.base(key).copied()
            && let Some(q) = lp.common.lv.bodies.mobs.get_mut(key)
        {
            sunrise_sim::mobs::finalize::set_age(q, &mut base, 6000, None);
            q.extra.in_love = 0;
            self.commit_base(lp, key, &base);
        }
        // TurtleBreedGoal overrides Animal's finalization and never broadcasts hearts.
        if order == OrbOrder::BeforeChild && parent.species() != Species::Turtle {
            self.mob_event_particles(lp, parent_id, 18);
        }
    }
}
