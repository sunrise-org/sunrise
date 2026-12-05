use super::Dim;
use mod_api::{AttachmentHolder, EntityRef};

impl crate::game::ServerGame<'_> {
    /// Publish a placed player's saved map, or bind before its first store.
    /// Scope changes always replace the registration, even for an emptied map.
    pub fn bind_player_attachments(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        conn: u32,
        first_store: bool,
    ) {
        if !self.native_authoritative() {
            return;
        }
        let Some(epoch) = self.common.native_lifecycle.epoch() else {
            return;
        };
        let Some(guest) = self.server.lan.as_ref().and_then(|host| {
            host.hub
                .guests
                .connection_index(conn)
                .map(|i| &host.hub.guests[i])
        }) else {
            return;
        };
        if !guest.placed || !guest.participates_online() {
            return;
        }
        let Some(dim) = Dim::try_from_id(&guest.dimension) else {
            return;
        };
        let uuid = guest.uuid;
        let holder = AttachmentHolder::Player(mod_api::__private::game::player_ref(
            EntityRef::new(epoch, guest.entity_id as u32),
            uuid,
        ));
        let acting = self.server.players.actor_uuid() == Some(uuid);
        if !acting && self.server.players.conn_in_action(conn) {
            return;
        }
        let map = if acting {
            &mut lp.common.pl.player_attachments
        } else {
            let Some(map) = self
                .server
                .lan
                .as_mut()
                .and_then(|host| host.hub.guests.attachments_mut(conn))
            else {
                return;
            };
            map
        };
        if first_store && map.has_index_binding() {
            return;
        }
        if first_store || map.has_index_entries() || map.has_index_binding() {
            map.bind_index(
                self.common.attachment_indexes.entry(dim).or_default(),
                holder,
            );
        }
    }
}
