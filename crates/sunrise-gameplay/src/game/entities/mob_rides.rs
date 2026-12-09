//! The server's riding graph by wire id, as the mob code reads it.
use crate::game::server_side::{ServerTurn, players::Players};
use mod_api::EntityId;
use sunrise_sim::mobs::MobRides;
use sunrise_sim::store::{
    entity_store::StoreView,
    occupant::ServerOccupant,
    owner::{ServerDirectory, ServerTarget},
};

/// One level's riding graph over its store, with wire ids from the server directory and player records.
#[derive(Clone, Copy)]
pub(in crate::game) struct ServerMobRides<'a> {
    store: StoreView<'a, ServerOccupant>,
    directory: &'a ServerDirectory,
    players: &'a Players,
}

impl<'a> ServerMobRides<'a> {
    /// The riding graph over a level's store and the server's directory and players, for a caller that already borrows those apart.
    pub(in crate::game) fn from_parts(
        store: StoreView<'a, ServerOccupant>,
        directory: &'a ServerDirectory,
        players: &'a Players,
    ) -> Self {
        Self {
            store,
            directory,
            players,
        }
    }

    /// The occupant of this level wire id `id` names now; none for a dragon part or another level.
    fn occupant(&self, id: u32) -> Option<ServerOccupant> {
        match self
            .directory
            .resolve_in(self.store.instance(), EntityId::new(id)?)?
        {
            ServerTarget::Entity(entry) => Some(entry.occupant),
            ServerTarget::Part(_) => None,
        }
    }

    /// The wire id of an occupant of this level.
    fn wire(&self, o: ServerOccupant) -> Option<u32> {
        match o {
            ServerOccupant::Entity(key) => self.store.base(key).map(|base| base.id.get()),
            ServerOccupant::Player(body) => self
                .players
                .identity(body.key)
                .map(|identity| identity.entity_id as u32),
        }
    }
}

impl MobRides for ServerMobRides<'_> {
    fn vehicle(&self, id: u32) -> Option<u32> {
        let vehicle = self.store.riding().vehicle_of(self.occupant(id)?)?;
        self.wire(vehicle)
    }

    fn first_passenger(&self, id: u32) -> Option<u32> {
        let passenger = self.store.riding().first_passenger(self.occupant(id)?)?;
        self.wire(passenger)
    }

    fn passenger_count(&self, id: u32) -> usize {
        self.occupant(id).map_or(0, |vehicle| {
            self.store.riding().passengers_of(vehicle).len()
        })
    }
}

impl crate::game::ServerGame<'_> {
    /// The riding graph of `lp`'s level by wire id.
    pub(in crate::game) fn mob_rides<'a>(&'a self, lp: &'a ServerTurn) -> ServerMobRides<'a> {
        ServerMobRides {
            store: lp.common.lv.store.view(),
            directory: self.server.levels.0.directory(),
            players: &self.server.players,
        }
    }
}
