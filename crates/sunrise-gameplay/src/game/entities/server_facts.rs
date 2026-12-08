use super::actors::Actors;
use mod_api::{__private::entity_types as vt, EntityTypeKey};
use sunrise_core::fast_hash::FxHashMap;
use sunrise_sim::store::{
    classes_generated::kind_spec,
    entity_store::{FamilyBody, PlayerSyncedBody, StoreView},
    occupant::ServerOccupant,
    riding::RidingGraph,
    riding_authority::{self, ControlFacts, MoveFacts, Side},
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

/// One occupant's equipment, hand and still-timeout control facts as server gameplay last recorded them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) struct ServerControlSnapshot {
    pub(in crate::game) saddled: bool,
    pub(in crate::game) can_control_vehicle: bool,
    pub(in crate::game) holding_carrot_on_a_stick: bool,
    pub(in crate::game) holding_warped_fungus_on_a_stick: bool,
    pub(in crate::game) wearing_body_armor: bool,
    pub(in crate::game) on_still_timeout: bool,
}

impl ServerControlSnapshot {
    pub(in crate::game) const fn default_entity() -> Self {
        Self {
            saddled: false,
            can_control_vehicle: true,
            holding_carrot_on_a_stick: false,
            holding_warped_fungus_on_a_stick: false,
            wearing_body_armor: false,
            on_still_timeout: false,
        }
    }

    pub(in crate::game) const fn default_player() -> Self {
        Self {
            saddled: false,
            can_control_vehicle: true,
            holding_carrot_on_a_stick: false,
            holding_warped_fungus_on_a_stick: false,
            wearing_body_armor: false,
            on_still_timeout: false,
        }
    }

    const fn default_for(o: ServerOccupant) -> Self {
        match o {
            ServerOccupant::Entity(_) => Self::default_entity(),
            ServerOccupant::Player(_) => Self::default_player(),
        }
    }
}

/// Per-occupant control facts server gameplay feeds into `ServerFacts::with_ext`.
#[derive(Clone, Debug, Default)]
pub(in crate::game) struct ServerControlTable {
    entries: FxHashMap<ServerOccupant, ServerControlSnapshot>, // LOOKUP
}

impl ServerControlTable {
    pub(in crate::game) fn insert(
        &mut self,
        o: ServerOccupant,
        snapshot: ServerControlSnapshot,
    ) -> Option<ServerControlSnapshot> {
        self.entries.insert(o, snapshot)
    }

    pub(in crate::game) fn get(&self, o: ServerOccupant) -> Option<ServerControlSnapshot> {
        self.entries.get(&o).copied()
    }

    pub(in crate::game) fn remove(&mut self, o: ServerOccupant) -> Option<ServerControlSnapshot> {
        self.entries.remove(&o)
    }

    pub(in crate::game) fn clear(&mut self) {
        self.entries.clear();
    }

    fn snapshot(&self, o: ServerOccupant) -> ServerControlSnapshot {
        self.get(o)
            .unwrap_or_else(|| ServerControlSnapshot::default_for(o))
    }
}

impl ServerControlExt for ServerControlTable {
    fn saddled(&self, o: ServerOccupant) -> bool {
        self.snapshot(o).saddled
    }

    fn can_control_vehicle(&self, o: ServerOccupant) -> bool {
        self.snapshot(o).can_control_vehicle
    }

    fn holding_carrot_on_a_stick(&self, o: ServerOccupant) -> bool {
        self.snapshot(o).holding_carrot_on_a_stick
    }

    fn holding_warped_fungus_on_a_stick(&self, o: ServerOccupant) -> bool {
        self.snapshot(o).holding_warped_fungus_on_a_stick
    }

    fn wearing_body_armor(&self, o: ServerOccupant) -> bool {
        self.snapshot(o).wearing_body_armor
    }

    fn on_still_timeout(&self, o: ServerOccupant) -> bool {
        self.snapshot(o).on_still_timeout
    }
}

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

    pub(in crate::game) fn is_admitted(&self, o: ServerOccupant) -> bool {
        self.admitted(o)
    }

    /// Vanilla `getControllingPassenger` of `vehicle`.
    pub(in crate::game) fn controlling_occupant(
        &self,
        g: &RidingGraph<ServerOccupant>,
        vehicle: ServerOccupant,
    ) -> Option<ServerOccupant> {
        riding_authority::controlling(g, vehicle, self)
    }

    /// Vanilla `handleMoveVehicle`'s acceptance of the sender's root.
    pub(in crate::game) fn accepts_move_vehicle(
        &self,
        g: &RidingGraph<ServerOccupant>,
        sender: ServerOccupant,
        last_vehicle: Option<ServerOccupant>,
    ) -> Option<ServerOccupant> {
        riding_authority::accepts_move_vehicle(g, sender, last_vehicle, self)
    }

    pub(in crate::game) fn can_simulate_server(
        &self,
        g: &RidingGraph<ServerOccupant>,
        o: ServerOccupant,
    ) -> bool {
        riding_authority::can_simulate_movement(g, o, Side::Server, self)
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
