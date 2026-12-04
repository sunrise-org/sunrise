use super::resident_walk::{
    MembershipBody, MembershipSources, MembershipVisitor, ProjectionMode, WalkEntry, WalkError,
};
use crate::game::ServerGame;
use std::num::NonZeroU32;
use sunrise_gameplay_common::game::{
    Dim,
    commands_common::Target,
    fishing_common::Hook,
    native_lifecycle_common::NativeLifecycle,
    transactions::{OpenTransactions, entities::Removal},
};
use sunrise_sim::{
    join_seq::{
        Joined, ResidentSlot,
        residency::{
            EntitySubtype, IdentityDetails, Kind, Owner, Source,
            table::{
                GuestMembership, Location, MembershipAddress, MembershipAvailability,
                MembershipQualifiers, MembershipRecord, MembershipSourceError, MembershipStorage,
                MembershipView,
            },
        },
    },
    lan::{guest::Guest, playerdata::uuid_ints},
};

struct ActorCtx<'a, 'g, 's> {
    game: &'a ServerGame<'g>,
    dim: Dim,
    sources: &'a MembershipSources<'s>,
    view: &'a MembershipView,
}

struct ResolvedActor<'a> {
    observed: Option<MembershipAddress>,
    body: Option<MembershipBody<'a>>,
    guest: Option<GuestMembership>,
}

struct RecorderPlayerMatch {
    record: MembershipRecord,
    target: Target,
    alias_target: Option<Target>,
    guest: Option<GuestMembership>,
}

/// Share the game, named level sources and prepared view only for this call; append owned actor descriptors and visit validated bodies without extending any borrow.
#[inline(always)]
pub(in crate::game) fn project_actor_membership(
    game: &ServerGame<'_>,
    lp: &crate::game::server_side::ServerTurn,
    dim: Dim,
    sources: &MembershipSources<'_>,
    mode: ProjectionMode,
    view: &MembershipView,
    projected: &mut Vec<WalkEntry>,
    visit: &mut MembershipVisitor<'_>,
) -> Result<(), WalkError> {
    let ctx = ActorCtx {
        game,
        dim,
        sources,
        view,
    };
    match mode {
        ProjectionMode::Walk => project_walk_actors(lp, &ctx, projected, &mut *visit),
        ProjectionMode::Recorder => {
            project_recorder_actors(lp, &ctx, projected, &mut *visit);
            Ok(())
        }
    }
}

#[inline(always)]
fn project_walk_actors(
    lp: &crate::game::server_side::ServerTurn,
    ctx: &ActorCtx<'_, '_, '_>,
    projected: &mut Vec<WalkEntry>,
    visit: &mut MembershipVisitor<'_>,
) -> Result<(), WalkError> {
    check_actor_sources(lp, ctx)?;
    for record in ctx.view.records() {
        if record.address().storage != MembershipStorage::Bound
            || !matches!(record.location.owner.kind, Kind::Player | Kind::Hook)
        {
            continue;
        }
        project_walk_actor_record(lp, ctx, record, projected, &mut *visit)?;
    }
    Ok(())
}

#[inline(always)]
fn check_actor_sources(
    lp: &crate::game::server_side::ServerTurn,
    ctx: &ActorCtx<'_, '_, '_>,
) -> Result<(), WalkError> {
    let dimension = ctx.dim.key();
    let check = |address: MembershipAddress| {
        if address.location.owner.dimension != dimension {
            return Ok(());
        }
        if !address.location.join.is_joined() {
            return Err(WalkError::Unjoined(address));
        }
        ctx.view.get(address).map(|_| ()).ok_or(WalkError::Source {
            address,
            error: MembershipSourceError::UnknownAddress,
        })
    };
    if let Some(address) = ctx
        .game
        .common
        .resident_entities
        .local_player
        .membership_address()
    {
        check(address)?;
    }
    let check_hook = |slot: &ResidentSlot<Hook>, in_scope, caster| {
        if let Some(hook) = slot.as_ref() {
            if let Some(address) = slot.membership_address() {
                check(address)?;
            } else if in_scope {
                let address = bound_address(
                    Location {
                        owner: Owner {
                            dimension,
                            kind: Kind::Hook,
                        },
                        join: hook.join_seq(),
                        source: Source::Hook { caster },
                    },
                    hook.id(),
                );
                if !address.location.join.is_joined() {
                    return Err(WalkError::Unjoined(address));
                }
                return Err(WalkError::Source {
                    address,
                    error: MembershipSourceError::UnknownAddress,
                });
            }
        }
        Ok(())
    };
    let acting = ctx.game.server.players.actor_conn();
    check_hook(&lp.common.pl.hook, lp.common.lv.dim() == ctx.dim, acting)?;
    if let Some(host) = ctx.game.server.lan.as_ref() {
        for guest in host.hub.guests.iter() {
            if let Some(address) = guest.residency.membership_address() {
                check(address)?;
            }
            if acting != Some(guest.conn)
                && !ctx.game.server.players.conn_in_action(guest.conn)
                && let Some(play) = ctx.game.server.players.get(guest.player)
            {
                check_hook(
                    &play.common.hook,
                    guest.dimension == ctx.dim.id(),
                    Some(guest.conn),
                )?;
            }
        }
    }
    Ok(())
}

#[inline(always)]
fn source_mismatch(address: MembershipAddress, observed: MembershipAddress) -> WalkError {
    WalkError::Source {
        address,
        error: MembershipSourceError::Mismatch { observed },
    }
}

#[inline(always)]
fn project_walk_actor_record(
    lp: &crate::game::server_side::ServerTurn,
    ctx: &ActorCtx<'_, '_, '_>,
    record: &MembershipRecord,
    projected: &mut Vec<WalkEntry>,
    visit: &mut MembershipVisitor<'_>,
) -> Result<(), WalkError> {
    let address = record.address();
    if !record.location.join.is_joined() {
        return Err(WalkError::Unjoined(address));
    }
    match (record.location.owner.kind, record.location.source) {
        (Kind::Player, Source::LocalPlayer) => {
            let resolved = resolve_local_player_source(ctx.game, lp, record)?;
            let availability = ctx
                .view
                .availability(address, resolved.observed)
                .map_err(|error| WalkError::Source { address, error })?;
            let qualifiers = actor_qualifiers(
                ctx.sources,
                ctx.dim,
                Some(Target::Player),
                None,
                record.id,
                None,
            );
            emit_actor_entry(
                record,
                qualifiers,
                availability,
                resolved.body,
                projected,
                &mut *visit,
            );
            Ok(())
        }
        (Kind::Player, Source::Guest(conn)) => {
            let resolved = resolve_guest_player_source(ctx.game, lp, record, conn)?;
            let availability = ctx
                .view
                .availability(address, resolved.observed)
                .map_err(|error| WalkError::Source { address, error })?;
            let alias_target =
                (ctx.game.server.players.actor_conn() == Some(conn)).then_some(Target::Player);
            let qualifiers = actor_qualifiers(
                ctx.sources,
                ctx.dim,
                Some(Target::Guest(conn)),
                alias_target,
                record.id,
                resolved.guest,
            );
            emit_actor_entry(
                record,
                qualifiers,
                availability,
                resolved.body,
                projected,
                &mut *visit,
            );
            Ok(())
        }
        (Kind::Hook, Source::Hook { caster }) => {
            let resolved = resolve_hook_source(ctx.game, lp, record, caster)?;
            let availability = ctx
                .view
                .availability(address, resolved.observed)
                .map_err(|error| WalkError::Source { address, error })?;
            let qualifiers = actor_qualifiers(
                ctx.sources,
                ctx.dim,
                record.id.map(|id| Target::Hook(id.get())),
                None,
                record.id,
                None,
            );
            emit_actor_entry(
                record,
                qualifiers,
                availability,
                resolved.body,
                projected,
                &mut *visit,
            );
            Ok(())
        }
        _ => {
            let availability = ctx
                .view
                .availability(address, None)
                .map_err(|error| WalkError::Source { address, error })?;
            emit_actor_entry(
                record,
                record.qualifiers,
                availability,
                None,
                projected,
                &mut *visit,
            );
            Ok(())
        }
    }
}

#[inline(always)]
fn project_recorder_actors(
    lp: &crate::game::server_side::ServerTurn,
    ctx: &ActorCtx<'_, '_, '_>,
    projected: &mut Vec<WalkEntry>,
    visit: &mut MembershipVisitor<'_>,
) {
    let local_here = local_player_in_dim(ctx.game, ctx.dim);
    let mut local_player_id = None;
    if local_here && let Some(player) = lp.common.pl.player.as_ref() {
        let id = player.entity_id as u32;
        local_player_id = Some(id);
        let matched = recorder_in_place_player_record(lp, ctx, id);
        let qualifiers = actor_qualifiers(
            ctx.sources,
            ctx.dim,
            Some(matched.target),
            matched.alias_target,
            matched.record.id,
            matched.guest,
        );
        emit_actor_entry(
            &matched.record,
            qualifiers,
            MembershipAvailability::Present,
            Some(MembershipBody::InPlacePlayer(player)),
            projected,
            &mut *visit,
        );
    }

    let dim_id = ctx.dim.id();
    if let Some(host) = ctx.game.server.lan.as_ref() {
        for guest in host
            .hub
            .guests
            .iter()
            .filter(|guest| guest.placed && guest.dimension == dim_id)
        {
            let id = guest.entity_id as u32;
            if local_player_id == Some(id) {
                continue;
            }
            let record = recorder_guest_record(ctx.dim, ctx.view, guest);
            let alias_target = (ctx.game.server.players.actor_conn() == Some(guest.conn))
                .then_some(Target::Player);
            let qualifiers = actor_qualifiers(
                ctx.sources,
                ctx.dim,
                Some(Target::Guest(guest.conn)),
                alias_target,
                record.id,
                Some(guest_membership(guest)),
            );
            emit_actor_entry(
                &record,
                qualifiers,
                MembershipAvailability::Present,
                Some(MembershipBody::Guest(guest)),
                projected,
                &mut *visit,
            );
        }
    }

    // Legacy recorder inspects common.hook only when the local Member locates in this dimension.
    if local_here && let Some(hook) = lp.common.pl.hook.as_ref() {
        let record = recorder_hook_record(
            ctx.dim,
            ctx.view,
            &lp.common.pl.hook,
            hook,
            ctx.game.server.players.actor_conn(),
        );
        let qualifiers = actor_qualifiers(
            ctx.sources,
            ctx.dim,
            Some(Target::Hook(hook.id())),
            None,
            record.id,
            None,
        );
        emit_actor_entry(
            &record,
            qualifiers,
            MembershipAvailability::Present,
            Some(MembershipBody::Hook(hook)),
            projected,
            &mut *visit,
        );
    }

    if let Some(host) = ctx.game.server.lan.as_ref() {
        for guest in host.hub.guests.iter().filter(|guest| {
            guest.placed
                && guest.dimension == dim_id
                && ctx.game.server.players.actor_conn() != Some(guest.conn)
                && !ctx.game.server.players.conn_in_action(guest.conn)
        }) {
            let Some(play) = ctx.game.server.players.get(guest.player) else {
                continue;
            };
            let Some(hook) = play.common.hook.as_ref() else {
                continue;
            };
            let record =
                recorder_hook_record(ctx.dim, ctx.view, &play.common.hook, hook, Some(guest.conn));
            let qualifiers = actor_qualifiers(
                ctx.sources,
                ctx.dim,
                Some(Target::Hook(hook.id())),
                None,
                record.id,
                None,
            );
            emit_actor_entry(
                &record,
                qualifiers,
                MembershipAvailability::Present,
                Some(MembershipBody::Hook(hook)),
                projected,
                &mut *visit,
            );
        }
    }
}

#[inline(always)]
fn resolve_local_player_source<'a>(
    game: &'a ServerGame<'_>,
    lp: &'a crate::game::server_side::ServerTurn,
    record: &MembershipRecord,
) -> Result<ResolvedActor<'a>, WalkError> {
    let local = &game.common.resident_entities.local_player;
    let Some(member_addr) = local.membership_address() else {
        return Ok(absent_actor(None));
    };
    let member_loc = member_addr.location;
    if member_addr != record.address() {
        return Err(source_mismatch(record.address(), member_addr));
    }
    if game.server.players.actor_conn().is_some() {
        let players = &game.server.players;
        let (Some(console), Some(suspension)) = (
            players.console(),
            players.suspension(crate::game::server_side::players::Member::Console),
        ) else {
            return Ok(absent_actor(None));
        };
        let Some(body) = console.common.player.as_deref() else {
            return Ok(absent_actor(None));
        };
        let observed = bound_address(
            Location {
                owner: Owner {
                    dimension: suspension.level.key(),
                    ..member_loc.owner
                },
                ..member_loc
            },
            body.entity_id as u32,
        );
        return Ok(ResolvedActor {
            observed: Some(observed),
            body: Some(MembershipBody::DisplacedPlayer(body)),
            guest: None,
        });
    }
    let Some(player) = lp.common.pl.player.as_ref() else {
        return Ok(absent_actor(None));
    };
    let observed = bound_address(member_loc, player.entity_id as u32);
    Ok(ResolvedActor {
        observed: Some(observed),
        body: Some(MembershipBody::InPlacePlayer(player)),
        guest: None,
    })
}

#[inline(always)]
fn resolve_guest_player_source<'a>(
    game: &'a ServerGame<'_>,
    lp: &'a crate::game::server_side::ServerTurn,
    record: &MembershipRecord,
    conn: u32,
) -> Result<ResolvedActor<'a>, WalkError> {
    let Some(host) = game.server.lan.as_ref() else {
        return Ok(absent_actor(None));
    };
    let Some(index) = host.hub.guests.connection_index(conn) else {
        return Ok(absent_actor(None));
    };
    let guest = &host.hub.guests[index];
    let info = Some(guest_membership(guest));
    let Some(member_addr) = guest.residency.membership_address() else {
        return Ok(absent_actor(info));
    };
    let guest_loc = member_addr.location;
    if member_addr != record.address() {
        return Err(source_mismatch(record.address(), member_addr));
    }
    let guest_addr = bound_address(guest_loc, guest.entity_id as u32);
    if guest_addr != record.address() {
        return Err(source_mismatch(record.address(), guest_addr));
    }
    if game.server.players.actor_conn() == Some(conn) {
        let Some(player) = lp.common.pl.player.as_ref() else {
            return Ok(absent_actor(info));
        };
        let observed = bound_address(guest_loc, player.entity_id as u32);
        return Ok(ResolvedActor {
            observed: Some(observed),
            body: Some(MembershipBody::InPlacePlayer(player)),
            guest: info,
        });
    }
    if let Some(suspension) = game.server.players.suspension_of_conn(conn) {
        let players = &game.server.players;
        let Some(body) = players
            .record(suspension.member)
            .and_then(|record| record.common.player.as_deref())
        else {
            return Ok(absent_actor(info));
        };
        let observed = bound_address(
            Location {
                owner: Owner {
                    dimension: suspension.level.key(),
                    ..guest_loc.owner
                },
                ..guest_loc
            },
            body.entity_id as u32,
        );
        let suspended_uuid = match suspension.member {
            crate::game::server_side::players::Member::Player(key) => {
                players.identity(key).map(|identity| identity.uuid)
            }
            crate::game::server_side::players::Member::Console => None,
        };
        if suspended_uuid != Some(guest.uuid) {
            return Err(source_mismatch(member_addr, observed));
        }
        return Ok(ResolvedActor {
            observed: Some(observed),
            body: Some(MembershipBody::DisplacedPlayer(body)),
            guest: info,
        });
    }
    Ok(ResolvedActor {
        observed: Some(guest_addr),
        body: Some(MembershipBody::Guest(guest)),
        guest: info,
    })
}

#[inline(always)]
fn resolve_hook_source<'a>(
    game: &'a ServerGame<'_>,
    lp: &'a crate::game::server_side::ServerTurn,
    record: &MembershipRecord,
    caster: Option<u32>,
) -> Result<ResolvedActor<'a>, WalkError> {
    let (slot, expected_generation) = match caster {
        None => {
            if game.server.players.actor_conn().is_some() {
                return Ok(absent_actor(None));
            }
            (
                &lp.common.pl.hook,
                Some(game.common.resident_entities.local_player.join()),
            )
        }
        Some(conn) => {
            let Some(host) = game.server.lan.as_ref() else {
                return Ok(absent_actor(None));
            };
            let expected = host
                .hub
                .guests
                .connection_index(conn)
                .map(|index| host.hub.guests[index].residency.join());
            let slot = if game.server.players.actor_conn() == Some(conn) {
                &lp.common.pl.hook
            } else {
                if game.server.players.conn_in_action(conn) {
                    return Ok(absent_actor(None));
                }
                let Some(play) = game.server.players.by_conn(host, conn) else {
                    return Ok(absent_actor(None));
                };
                &play.common.hook
            };
            (slot, expected)
        }
    };
    let Some(hook) = slot.as_ref() else {
        return Ok(absent_actor(None));
    };
    let address = record.address();
    let observed = bound_address(
        Location {
            join: hook.join_seq(),
            source: Source::Hook {
                caster: hook.caster,
            },
            ..record.location
        },
        hook.id(),
    );
    let Some(binding) = slot.membership_address() else {
        return Err(source_mismatch(address, observed));
    };
    if expected_generation.is_some_and(|generation| hook.caster_generation != generation)
        || binding.location.source != observed.location.source
    {
        return Err(source_mismatch(address, observed));
    }
    Ok(ResolvedActor {
        observed: Some(binding),
        body: Some(MembershipBody::Hook(hook)),
        guest: None,
    })
}

#[inline(always)]
fn recorder_in_place_player_record(
    _lp: &crate::game::server_side::ServerTurn,
    ctx: &ActorCtx<'_, '_, '_>,
    id: u32,
) -> RecorderPlayerMatch {
    let known_uuid = ctx.game.server.players.actor_uuid().map(uuid_ints).or(ctx
        .game
        .common
        .level
        .player_uuid);
    if let Some(conn) = ctx.game.server.players.actor_conn() {
        let guest = ctx.game.server.lan.as_ref().and_then(|host| {
            let index = host.hub.guests.connection_index(conn)?;
            Some(&host.hub.guests[index])
        });
        let guest_info = guest.map(guest_membership);
        let from_view = guest
            .and_then(|guest| guest.residency.location())
            .filter(|location| location.owner.dimension == ctx.dim.key())
            .and_then(|location| ctx.view.get(bound_address(location, id)).copied())
            .or_else(|| {
                NonZeroU32::new(id)
                    .and_then(|id| ctx.view.by_id(id))
                    .filter(|record| {
                        record.location.owner.kind == Kind::Player
                            && record.location.source == Source::Guest(conn)
                    })
                    .copied()
            });
        let mut record = from_view.unwrap_or_else(|| {
            let join = guest.map_or_else(
                || ctx.game.common.resident_entities.local_player.join(),
                |guest| guest.residency.join(),
            );
            MembershipRecord::bound(
                Location {
                    owner: Owner {
                        dimension: ctx.dim.key(),
                        kind: Kind::Player,
                    },
                    join,
                    source: Source::Guest(conn),
                },
                NonZeroU32::new(id),
                IdentityDetails {
                    known_uuid,
                    subtype: EntitySubtype::Ordinary,
                },
            )
        });
        record.details.known_uuid = known_uuid;
        return RecorderPlayerMatch {
            record,
            target: Target::Guest(conn),
            alias_target: Some(Target::Player),
            guest: guest_info,
        };
    }

    let local = &ctx.game.common.resident_entities.local_player;
    let from_view = local
        .location()
        .filter(|location| location.owner.dimension == ctx.dim.key())
        .and_then(|location| ctx.view.get(bound_address(location, id)).copied())
        .or_else(|| {
            NonZeroU32::new(id)
                .and_then(|id| ctx.view.by_id(id))
                .filter(|record| {
                    record.location.owner.kind == Kind::Player
                        && record.location.source == Source::LocalPlayer
                })
                .copied()
        });
    let mut record = from_view.unwrap_or_else(|| {
        MembershipRecord::bound(
            Location {
                owner: Owner {
                    dimension: ctx.dim.key(),
                    kind: Kind::Player,
                },
                join: local.join(),
                source: Source::LocalPlayer,
            },
            NonZeroU32::new(id),
            IdentityDetails {
                known_uuid: ctx.game.common.level.player_uuid,
                subtype: EntitySubtype::Ordinary,
            },
        )
    });
    record.details.known_uuid = known_uuid;
    RecorderPlayerMatch {
        record,
        target: Target::Player,
        alias_target: None,
        guest: None,
    }
}

#[inline(always)]
fn recorder_guest_record(dim: Dim, view: &MembershipView, guest: &Guest) -> MembershipRecord {
    let id = guest.entity_id as u32;
    let from_view = guest
        .residency
        .location()
        .filter(|location| location.owner.dimension == dim.key())
        .and_then(|location| view.get(bound_address(location, id)).copied())
        .or_else(|| {
            NonZeroU32::new(id)
                .and_then(|id| view.by_id(id))
                .filter(|record| {
                    record.location.owner.kind == Kind::Player
                        && record.location.source == Source::Guest(guest.conn)
                })
                .copied()
        });
    let mut record = from_view.unwrap_or_else(|| {
        MembershipRecord::bound(
            Location {
                owner: Owner {
                    dimension: dim.key(),
                    kind: Kind::Player,
                },
                join: guest.residency.join(),
                source: Source::Guest(guest.conn),
            },
            NonZeroU32::new(id),
            IdentityDetails {
                known_uuid: Some(uuid_ints(guest.uuid)),
                subtype: EntitySubtype::Ordinary,
            },
        )
    });
    record.details.known_uuid = Some(uuid_ints(guest.uuid));
    record
}

#[inline(always)]
fn recorder_hook_record(
    dim: Dim,
    view: &MembershipView,
    slot: &ResidentSlot<Hook>,
    hook: &Hook,
    fallback_caster: Option<u32>,
) -> MembershipRecord {
    let id = hook.id();
    let join = hook.join_seq();
    let source = Source::Hook {
        caster: hook.caster.or(fallback_caster),
    };
    let from_view = slot
        .resident_location()
        .filter(|location| location.owner.dimension == dim.key() && location.join == join)
        .and_then(|location| view.get(bound_address(location, id)).copied())
        .or_else(|| {
            NonZeroU32::new(id)
                .and_then(|id| view.by_id(id))
                .filter(|record| {
                    record.location.owner.kind == Kind::Hook
                        && record.location.join == join
                        && record.location.source == source
                })
                .copied()
        });
    let mut record = from_view.unwrap_or_else(|| {
        MembershipRecord::bound(
            Location {
                owner: Owner {
                    dimension: dim.key(),
                    kind: Kind::Hook,
                },
                join,
                source,
            },
            NonZeroU32::new(id),
            IdentityDetails {
                known_uuid: Some(hook.uuid),
                subtype: EntitySubtype::Ordinary,
            },
        )
    });
    record.details.known_uuid = Some(hook.uuid);
    record
}

#[inline(always)]
fn emit_actor_entry(
    record: &MembershipRecord,
    qualifiers: MembershipQualifiers,
    availability: MembershipAvailability,
    body: Option<MembershipBody<'_>>,
    projected: &mut Vec<WalkEntry>,
    visit: &mut MembershipVisitor<'_>,
) {
    let mut member = *record;
    member.qualifiers.mob_removed |= qualifiers.mob_removed;
    member.qualifiers.level_removal |= qualifiers.level_removal;
    member.qualifiers.destroying_vehicle |= qualifiers.destroying_vehicle;
    member.qualifiers.transaction_removal |= qualifiers.transaction_removal;
    member.qualifiers.provisional_admission |= qualifiers.provisional_admission;
    if qualifiers.guest.is_some() {
        member.qualifiers.guest = qualifiers.guest;
    }
    member.state = member.state_at(availability);
    member.policy = member.effective_policy(availability);
    let entry = WalkEntry {
        member,
        availability,
    };
    projected.push(entry);
    if availability == MembershipAvailability::Present
        && let Some(body) = body
    {
        visit(entry, body);
    }
}

#[inline(always)]
fn actor_qualifiers(
    sources: &MembershipSources<'_>,
    dim: Dim,
    target: Option<Target>,
    alias_target: Option<Target>,
    id: Option<NonZeroU32>,
    guest: Option<GuestMembership>,
) -> MembershipQualifiers {
    let level_removal = target.is_some_and(|target| sources.persist.removals.contains(&target))
        || alias_target.is_some_and(|target| sources.persist.removals.contains(&target));
    let destroying_vehicle = target
        .is_some_and(|target| sources.persist.destroying_vehicles.contains(&target))
        || alias_target.is_some_and(|target| sources.persist.destroying_vehicles.contains(&target));
    MembershipQualifiers {
        mob_removed: false,
        level_removal,
        destroying_vehicle,
        transaction_removal: id
            .is_some_and(|id| transaction_removal_pending(sources.transactions, dim, id.get())),
        provisional_admission: id
            .is_some_and(|id| provisional_admission_pending(sources.native_lifecycle, id.get())),
        guest,
    }
}

#[inline(always)]
fn transaction_removal_pending(transactions: &OpenTransactions, dim: Dim, id: u32) -> bool {
    let open = transactions.frames.iter().any(|frame| {
        frame.levels.iter().any(|journal| {
            journal.key.dim == dim
                && journal.lifetimes.removals.iter().any(
                    |removal| matches!(removal, Removal::Other(e) | Removal::Kill(e) if e.id() == id),
                )
        })
    });
    open || transactions.committing.iter().any(|commit| {
        commit.level.dim == dim && commit.removed.contains(&id) && commit.removing != Some(id)
    })
}

#[inline(always)]
fn provisional_admission_pending(lifecycle: &NativeLifecycle, id: u32) -> bool {
    lifecycle.admitting_joins.contains(&id)
        || lifecycle.held_joins.contains(&id)
        || lifecycle.membership_admissions.contains(&id)
}

#[inline(always)]
fn local_player_in_dim(game: &ServerGame<'_>, dim: Dim) -> bool {
    game.common
        .resident_entities
        .local_player
        .location()
        .is_some_and(|location| location.owner.dimension == dim.key())
}

#[inline(always)]
fn guest_membership(guest: &Guest) -> GuestMembership {
    GuestMembership {
        kind: guest.kind,
        placed: guest.placed,
        held: guest.held,
        respawning: guest.respawning,
        released: guest.released,
    }
}

#[inline(always)]
fn bound_address(location: Location, id: u32) -> MembershipAddress {
    MembershipAddress {
        location,
        id: NonZeroU32::new(id),
        storage: MembershipStorage::Bound,
    }
}

#[inline(always)]
fn absent_actor<'a>(guest: Option<GuestMembership>) -> ResolvedActor<'a> {
    ResolvedActor {
        observed: None,
        body: None,
        guest,
    }
}
