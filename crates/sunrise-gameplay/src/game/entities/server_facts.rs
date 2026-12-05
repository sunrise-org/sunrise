use super::actors::Actors;
use mod_api::__private::entity_types as vt;
use mod_api::EntityTypeKey;
use sunrise_sim::store::{
    occupant::ServerOccupant,
    riding_authority::{ControlFacts, MoveFacts},
};

/// The per-occupant reads of a level's store; each answer is for the one occupant asked about.
pub(in crate::game) trait ServerFactSource {
    fn kind(&self, o: ServerOccupant) -> EntityTypeKey;
    fn is_mob(&self, o: ServerOccupant) -> bool;
    fn saddled(&self, o: ServerOccupant) -> bool;
    fn no_ai(&self, o: ServerOccupant) -> bool;
    /// `LivingEntity.isDeadOrDying` of this occupant's own synced health.
    fn dead_or_dying(&self, o: ServerOccupant) -> bool;

    fn can_control_vehicle(&self, _o: ServerOccupant) -> bool {
        true
    }

    fn holding_carrot_on_a_stick(&self, _o: ServerOccupant) -> bool {
        false
    }

    fn holding_warped_fungus_on_a_stick(&self, _o: ServerOccupant) -> bool {
        false
    }

    fn wearing_body_armor(&self, _o: ServerOccupant) -> bool {
        false
    }

    fn on_still_timeout(&self, _o: ServerOccupant) -> bool {
        false
    }
}

/// The server's control and movement facts over the level's store reads and the exact-resolution seam.
pub(in crate::game) struct ServerFacts<'a> {
    source: &'a dyn ServerFactSource,
    actors: &'a dyn Actors,
}

impl<'a> ServerFacts<'a> {
    pub(in crate::game) fn new(source: &'a dyn ServerFactSource, actors: &'a dyn Actors) -> Self {
        Self { source, actors }
    }

    /// A player body answers only while its record still holds that exact body; an entity key is store-checked.
    fn current(&self, o: ServerOccupant) -> bool {
        match o {
            ServerOccupant::Entity(_) => true,
            ServerOccupant::Player(body) => self.actors.mint_player_body(body.key) == Some(body),
        }
    }

    fn read(&self, o: ServerOccupant, read: impl FnOnce(&dyn ServerFactSource) -> bool) -> bool {
        self.current(o) && read(self.source)
    }
}

impl ControlFacts<ServerOccupant> for ServerFacts<'_> {
    fn kind(&self, o: ServerOccupant) -> EntityTypeKey {
        match o {
            ServerOccupant::Player(_) => vt::PLAYER,
            ServerOccupant::Entity(_) => self.source.kind(o),
        }
    }

    fn is_player(&self, o: ServerOccupant) -> bool {
        o.player().is_some()
    }

    fn is_local_player(&self, _o: ServerOccupant) -> bool {
        false
    }

    fn is_mob(&self, o: ServerOccupant) -> bool {
        self.read(o, |s| s.is_mob(o))
    }

    fn saddled(&self, o: ServerOccupant) -> bool {
        self.read(o, |s| s.saddled(o))
    }

    fn no_ai(&self, o: ServerOccupant) -> bool {
        self.read(o, |s| s.no_ai(o))
    }

    fn can_control_vehicle(&self, o: ServerOccupant) -> bool {
        self.current(o) && self.source.can_control_vehicle(o)
    }

    fn holding_carrot_on_a_stick(&self, o: ServerOccupant) -> bool {
        self.read(o, |s| s.holding_carrot_on_a_stick(o))
    }

    fn holding_warped_fungus_on_a_stick(&self, o: ServerOccupant) -> bool {
        self.read(o, |s| s.holding_warped_fungus_on_a_stick(o))
    }

    fn wearing_body_armor(&self, o: ServerOccupant) -> bool {
        self.read(o, |s| s.wearing_body_armor(o))
    }

    fn on_still_timeout(&self, o: ServerOccupant) -> bool {
        self.read(o, |s| s.on_still_timeout(o))
    }
}

impl MoveFacts<ServerOccupant> for ServerFacts<'_> {
    fn dead_or_dying(&self, o: ServerOccupant) -> bool {
        self.read(o, |s| s.dead_or_dying(o))
    }
}
