use super::actors::Actors;
use mod_api::{__private::entity_types as vt, EntityTypeKey};
use sunrise_sim::store::{
    classes_generated::kind_spec,
    entity_store::{FamilyBody, PlayerSyncedBody, StoreView},
    occupant::ServerOccupant,
    riding_authority::{ControlFacts, MoveFacts},
};

/// Optional equipment and saddle control flags not stored on `EntityBase` or synced slots.
pub(in crate::game) trait ServerControlExt {
    fn saddled(&self, _o: ServerOccupant) -> bool {
        false
    }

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

/// Default empty control extensions when all facts come directly from the admitted store.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::game) struct NoControlExt;

impl ServerControlExt for NoControlExt {}

static NO_CONTROL_EXT: NoControlExt = NoControlExt;

/// Server control and movement facts bound directly to the admitted `StoreView` and `Actors`.
pub(in crate::game) struct ServerFacts<'a> {
    store: StoreView<'a, ServerOccupant>,
    actors: &'a dyn Actors,
    ext: &'a dyn ServerControlExt,
}

impl<'a> ServerFacts<'a> {
    pub(in crate::game) fn new(
        store: StoreView<'a, ServerOccupant>,
        actors: &'a dyn Actors,
    ) -> Self {
        Self {
            store,
            actors,
            ext: &NO_CONTROL_EXT,
        }
    }

    pub(in crate::game) fn with_ext(
        store: StoreView<'a, ServerOccupant>,
        actors: &'a dyn Actors,
        ext: &'a dyn ServerControlExt,
    ) -> Self {
        Self { store, actors, ext }
    }

    fn admitted(&self, o: ServerOccupant) -> bool {
        match o {
            ServerOccupant::Entity(key) => self.store.is_live(key),
            ServerOccupant::Player(body) => self.actors.mint_player_body(body.key) == Some(body),
        }
    }
}

impl ControlFacts<ServerOccupant> for ServerFacts<'_> {
    fn kind(&self, o: ServerOccupant) -> EntityTypeKey {
        match o {
            ServerOccupant::Player(_) => vt::PLAYER,
            ServerOccupant::Entity(key) => {
                self.store
                    .base(key)
                    .filter(|b| !b.is_removed())
                    .expect("kind is asked only about an admitted live entity")
                    .kind
            }
        }
    }

    fn is_player(&self, o: ServerOccupant) -> bool {
        o.player().is_some()
    }

    fn is_local_player(&self, _o: ServerOccupant) -> bool {
        false
    }

    fn is_mob(&self, o: ServerOccupant) -> bool {
        match o {
            ServerOccupant::Player(_) => false,
            ServerOccupant::Entity(key) => self
                .store
                .base(key)
                .filter(|b| !b.is_removed())
                .and_then(|b| kind_spec(b.kind))
                .is_some_and(|spec| spec.traits.is_mob),
        }
    }

    fn saddled(&self, o: ServerOccupant) -> bool {
        self.admitted(o) && self.ext.saddled(o)
    }

    fn no_ai(&self, o: ServerOccupant) -> bool {
        match o {
            ServerOccupant::Player(_) => false,
            ServerOccupant::Entity(key) => {
                self.store.is_live(key) && self.store.body(key).is_some_and(FamilyBody::no_ai)
            }
        }
    }

    fn can_control_vehicle(&self, o: ServerOccupant) -> bool {
        self.admitted(o) && self.ext.can_control_vehicle(o)
    }

    fn holding_carrot_on_a_stick(&self, o: ServerOccupant) -> bool {
        self.admitted(o) && self.ext.holding_carrot_on_a_stick(o)
    }

    fn holding_warped_fungus_on_a_stick(&self, o: ServerOccupant) -> bool {
        self.admitted(o) && self.ext.holding_warped_fungus_on_a_stick(o)
    }

    fn wearing_body_armor(&self, o: ServerOccupant) -> bool {
        self.admitted(o) && self.ext.wearing_body_armor(o)
    }

    fn on_still_timeout(&self, o: ServerOccupant) -> bool {
        self.admitted(o) && self.ext.on_still_timeout(o)
    }
}

impl MoveFacts<ServerOccupant> for ServerFacts<'_> {
    fn dead_or_dying(&self, o: ServerOccupant) -> bool {
        match o {
            ServerOccupant::Entity(key) => {
                self.store.is_live(key)
                    && self
                        .store
                        .body(key)
                        .is_some_and(FamilyBody::is_dead_or_dying)
            }
            ServerOccupant::Player(body) => {
                self.actors.mint_player_body(body.key) == Some(body)
                    && self
                        .store
                        .player_body(body)
                        .is_some_and(PlayerSyncedBody::is_dead_or_dying)
            }
        }
    }
}
