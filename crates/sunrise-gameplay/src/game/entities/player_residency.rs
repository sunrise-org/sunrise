//! Specialized authoritative owners that are not homogeneous entity lists.
use super::commands::Target;
use sunrise_gameplay_common::game::fishing_common::Hook;

pub(in crate::game) enum SpecializedSource<'a> {
    Player(&'a sunrise_sim::motion::PlayerMotion),
    Guest(&'a sunrise_sim::lan::guest::Guest),
    Hook(&'a Hook),
}
use sunrise_sim::join_seq::{
    Joined,
    residency::{
        Journal, Kind, Owner, Source,
        table::{Location, SourceEntity},
    },
};

impl SpecializedSource<'_> {
    fn id(&self) -> u32 {
        match self {
            Self::Player(player) => player.entity_id as u32,
            Self::Guest(guest) => guest.entity_id as u32,
            Self::Hook(hook) => hook.id(),
        }
    }
}

impl crate::game::ServerGame<'_> {
    pub(in crate::game::server_side) fn current_player_resident_location(
        &self,
        _lp: &crate::game::server_side::ServerTurn,
    ) -> Option<Location> {
        match self.server.players.actor_conn() {
            Some(conn) => self.command_guest(conn)?.residency.location(),
            None => self.common.resident_entities.local_player.location(),
        }
    }

    /// Engine UUID consumers retain a specialized owner's immutable identity
    /// even through a real loan. Public I access applies its policy beforehand.
    pub(in crate::game) fn known_resident_entity_uuid_at(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        dimension: mod_api::DimensionKey,
        id: u32,
    ) -> Option<[i32; 4]> {
        let mut table = self.common.resident_entities.table.borrow_mut();
        let (at, _, details) =
            table.server_admitted_identity(id, |at| self.locate_server_resident_owner(lp, at))?;
        let uuid = details.known_uuid;
        (at.owner.dimension == dimension).then_some(uuid).flatten()
    }

    pub fn resident_target_id(
        &self,
        _lp: &crate::game::server_side::ServerTurn,
        target: Target,
    ) -> Option<u32> {
        match target {
            Target::Player => match self.server.players.actor_conn() {
                Some(conn) => self
                    .command_guest(conn)?
                    .residency
                    .identity()
                    .map(|identity| identity.id.get()),
                None => self
                    .common
                    .resident_entities
                    .local_player
                    .identity()
                    .map(|identity| identity.id.get()),
            },
            Target::Guest(conn) => self
                .command_guest(conn)?
                .residency
                .identity()
                .map(|identity| identity.id.get()),
            _ => sunrise_gameplay_common::game::commands_common::target_id(target),
        }
    }

    pub(in crate::game::server_side) fn acting_player_join(
        &self,
        _lp: &crate::game::server_side::ServerTurn,
    ) -> sunrise_sim::join_seq::JoinSeq {
        self.server
            .players
            .actor_conn()
            .and_then(|conn| self.command_guest(conn))
            .map_or_else(
                || self.common.resident_entities.local_player.join(),
                |guest| guest.residency.join(),
            )
    }

    pub fn install_fishing_hook(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        mut hook: Hook,
    ) {
        hook.caster = self.server.players.actor_conn();
        hook.caster_generation = self.acting_player_join(lp);
        lp.common.pl.hook.discard();
        self.bind_current_hook_residency(lp);
        lp.common.pl.hook.replace(hook);
    }

    pub(in crate::game::server_side) fn bind_current_hook_residency(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
    ) {
        let journal = self.common.resident_entities.table.borrow().producer();
        let (owner, source) = lp
            .common
            .pl
            .hook
            .resident_location()
            .map(|at| (at.owner, at.source))
            .unwrap_or_else(|| {
                let dimension = self
                    .current_player_resident_location(lp)
                    .map_or(lp.common.lv.dim().key(), |at| at.owner.dimension);
                (
                    Owner {
                        dimension,
                        kind: Kind::Hook,
                    },
                    Source::Hook {
                        caster: self.server.players.actor_conn(),
                    },
                )
            });
        lp.common.pl.hook.bind_residency_specialized(
            &journal,
            owner,
            |hook| (hook.id(), hook.join_seq()),
            source,
            None,
            Some(|hook| Some(hook.uuid)),
        );
    }

    pub(in crate::game::server_side) fn bind_specialized_resident_owners(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        journal: &Journal,
    ) {
        self.common.resident_entities.local_player.rebind(journal);
        let body_id = lp
            .common
            .pl
            .player
            .as_ref()
            .map(|player| player.entity_id as u32);
        if self.server.players.actor_conn().is_some()
            || self
                .common
                .resident_entities
                .local_player
                .identity()
                .is_some_and(|identity| Some(identity.id.get()) != body_id)
        {
            self.common.resident_entities.local_player.extract();
        }
        self.bind_current_hook_residency(lp);
        if lp.common.pl.hook.resident_location().is_some_and(|at| {
            at.source
                != (Source::Hook {
                    caster: self.server.players.actor_conn(),
                })
        }) {
            lp.common.pl.hook.begin_loan();
        }
        if let Some(host) = &mut self.server.lan {
            host.hub
                .guests
                .bind_residency(journal, |id| super::Dim::from_id(id).key());
            for conn in self.server.players.stack_conns() {
                if let Some(index) = host.hub.guests.connection_index(conn) {
                    let guest = &host.hub.guests[index];
                    if self.server.players.actor_conn() != Some(conn)
                        || body_id != Some(guest.entity_id as u32)
                    {
                        guest.residency.extract();
                    }
                }
            }
            for guest in host.hub.guests.iter() {
                let conn = guest.conn;
                let in_action = self.server.players.conn_in_action(conn);
                let Some(play) = self.server.players.get_mut(guest.player) else {
                    continue;
                };
                let (owner, source) = play
                    .common
                    .hook
                    .resident_location()
                    .map(|at| (at.owner, at.source))
                    .unwrap_or((
                        Owner {
                            dimension: super::Dim::from_id(&guest.dimension).key(),
                            kind: Kind::Hook,
                        },
                        Source::Hook { caster: Some(conn) },
                    ));
                play.common.hook.bind_residency_specialized(
                    journal,
                    owner,
                    |hook| (hook.id(), hook.join_seq()),
                    source,
                    None,
                    Some(|hook| Some(hook.uuid)),
                );
                // A guest suspended in a turn has its hook on loan, as its entry left it.
                if in_action {
                    play.common.hook.begin_loan();
                }
            }
        }
    }

    pub(in crate::game::server_side) fn with_specialized_resident_slot<R>(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        at: Location,
        visit: impl FnOnce(&mut sunrise_mod_runtime::attachments::AttachmentLifetime) -> R,
    ) -> super::entity_residency::SlotAccess<R> {
        use super::entity_residency::SlotAccess;
        use sunrise_mod_runtime::attachments::HasAttachmentLifetime;
        match at.source {
            Source::LocalPlayer => {
                SlotAccess::Done(visit(lp.common.pl.player_attachments.attachment_lifetime()))
            }
            Source::Guest(conn) => {
                if self.server.players.actor_conn() == Some(conn) {
                    return SlotAccess::Done(visit(
                        lp.common.pl.player_attachments.attachment_lifetime(),
                    ));
                }
                let Some(attachments) = self
                    .server
                    .lan
                    .as_mut()
                    .and_then(|host| host.hub.guests.attachments_mut(conn))
                else {
                    return SlotAccess::Missing;
                };
                SlotAccess::Done(visit(attachments.attachment_lifetime()))
            }
            Source::Hook { caster } => {
                let hook = if caster == self.server.players.actor_conn() {
                    lp.common.pl.hook.as_mut()
                } else {
                    caster.and_then(|conn| {
                        let host = self.server.lan.as_ref()?;
                        self.server
                            .players
                            .by_conn_mut(host, conn)?
                            .common
                            .hook
                            .as_mut()
                    })
                };
                let Some(hook) = hook else {
                    return SlotAccess::Missing;
                };
                SlotAccess::Done(visit(hook.attachment_lifetime()))
            }
            Source::DragonPart(_) | Source::Ordinary => SlotAccess::Missing,
        }
    }
}

impl crate::game::ServerGame<'_> {
    pub(in crate::game) fn specialized_resident_source<'a>(
        &'a self,
        lp: &'a crate::game::server_side::ServerTurn,
        at: Location,
    ) -> Option<SourceEntity<(SpecializedSource<'a>, Target)>> {
        let (source, id, target) = match (at.owner.kind, at.source) {
            (Kind::Player, Source::LocalPlayer) => {
                if sunrise_gameplay_common::game::Side::actor_conn(&self.server).is_some()
                    || self.common.resident_entities.local_player.location() != Some(at)
                {
                    return None;
                }
                let player = lp.common.pl.player.as_ref()?;
                if self
                    .common
                    .resident_entities
                    .local_player
                    .identity()?
                    .id
                    .get()
                    != player.entity_id as u32
                {
                    return None;
                }
                (
                    SpecializedSource::Player(player),
                    player.entity_id as u32,
                    Target::Player,
                )
            }
            (Kind::Player, Source::Guest(conn)) => {
                let host = self.server.lan.as_ref()?;
                let guest = &host.hub.guests[host.hub.guests.connection_index(conn)?];
                if guest.residency.location() != Some(at) || guest.released {
                    return None;
                }
                if sunrise_gameplay_common::game::Side::actor_conn(&self.server) == Some(conn) {
                    let player = lp.common.pl.player.as_ref()?;
                    if player.entity_id != guest.entity_id {
                        return None;
                    }
                    (
                        SpecializedSource::Player(player),
                        guest.entity_id as u32,
                        Target::Player,
                    )
                } else {
                    if sunrise_gameplay_common::game::Side::conn_in_action(&self.server, conn) {
                        return None;
                    }
                    (
                        SpecializedSource::Guest(guest),
                        guest.entity_id as u32,
                        Target::Guest(conn),
                    )
                }
            }
            (Kind::Hook, Source::Hook { caster }) => {
                let hook = match caster {
                    None => {
                        if sunrise_gameplay_common::game::Side::actor_conn(&self.server).is_some() {
                            return None;
                        }
                        let hook = lp.common.pl.hook.as_ref()?;
                        if hook.caster_generation
                            != self.common.resident_entities.local_player.join()
                        {
                            return None;
                        }
                        hook
                    }
                    Some(conn) => {
                        let host = self.server.lan.as_ref()?;
                        let guest = host
                            .hub
                            .guests
                            .connection_index(conn)
                            .map(|index| &host.hub.guests[index]);
                        let hook = if sunrise_gameplay_common::game::Side::actor_conn(&self.server)
                            == Some(conn)
                        {
                            lp.common.pl.hook.as_ref()?
                        } else {
                            if sunrise_gameplay_common::game::Side::conn_in_action(
                                &self.server,
                                conn,
                            ) {
                                return None;
                            }
                            self.server
                                .players
                                .by_conn(host, conn)?
                                .common
                                .hook
                                .as_ref()?
                        };
                        if guest
                            .is_some_and(|guest| hook.caster_generation != guest.residency.join())
                        {
                            return None;
                        }
                        hook
                    }
                };
                if hook.join_seq() != at.join || hook.caster != caster {
                    return None;
                }
                (
                    SpecializedSource::Hook(hook),
                    hook.id(),
                    Target::Hook(hook.id()),
                )
            }
            _ => return None,
        };
        Some(SourceEntity {
            id,
            value: (source, target),
        })
    }

    pub(in crate::game) fn locate_specialized_resident_owner(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        at: Location,
    ) -> Option<SourceEntity<(Target, bool)>> {
        let source = self.specialized_resident_source(lp, at)?;
        let (_, target) = source.value;
        Some(SourceEntity {
            id: source.value.0.id(),
            value: (
                target,
                self.resident_source_target_visible(lp, at.owner.dimension, target),
            ),
        })
    }
}

use sunrise_gameplay_common::game::GameGameExt3 as _;

use sunrise_gameplay_common::game::commands_common::CommandsCommonGameExt2 as _;
