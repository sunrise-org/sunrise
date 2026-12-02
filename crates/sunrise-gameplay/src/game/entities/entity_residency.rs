//! One storage-family dispatch for the server's residency journal.
use super::commands::Target;
#[cfg(any(test, feature = "state-digest"))]
use super::resident_walk::{MembershipBody, MembershipSources, WalkError};
use mod_api::DimensionKey;
#[cfg(any(test, feature = "state-digest"))]
use std::num::NonZeroU32;
use sunrise_sim::join_seq::{
    Joined,
    residency::{
        Journal, Kind, Owner,
        table::{Location, SourceEntity},
    },
};

#[cfg(any(test, feature = "state-digest"))]
use sunrise_sim::join_seq::{
    JoinSeq,
    residency::{
        Source,
        table::{MembershipAddress, MembershipStorage},
    },
};

/// Assign a stored zero-id entity through its residency boundary exactly once.
macro_rules! assign_resident_id {
    ($list:expr, $index:expr, $entity:ident, $next:expr, $lifetime:expr) => {{
        let index = $index;
        if $list[index].id == 0 {
            let id = $list.update(index, |$entity| {
                $crate::game::entity_server::assign_stored_id($next, &mut $entity.id, $lifetime)
            });
            $list.id_assigned(index);
            id
        } else {
            $list[index].id
        }
    }};
}
pub(crate) use assign_resident_id;

macro_rules! assign_resident_ids {
    ($list:expr, $entity:ident, $next:expr, $lifetime:expr) => {
        for index in 0..$list.len() {
            $crate::game::entity_residency::assign_resident_id!(
                $list, index, $entity, $next, $lifetime
            );
        }
    };
}
pub(crate) use assign_resident_ids;

macro_rules! assign_resident_core_id {
    ($list:expr, $index:expr, $entity:ident, $next:expr, $lifetime:expr) => {{
        let index = $index;
        if $list[index].core.id == 0 {
            let id = $list.update(index, |$entity| {
                $crate::game::entity_server::assign_stored_id(
                    $next,
                    &mut $entity.core.id,
                    $lifetime,
                )
            });
            $list.id_assigned(index);
            id
        } else {
            $list[index].core.id
        }
    }};
}
pub(crate) use assign_resident_core_id;

macro_rules! assign_resident_core_ids {
    ($list:expr, $entity:ident, $next:expr, $lifetime:expr) => {
        for index in 0..$list.len() {
            $crate::game::entity_residency::assign_resident_core_id!(
                $list, index, $entity, $next, $lifetime
            );
        }
    };
}
pub(crate) use assign_resident_core_ids;

macro_rules! resident_owners {
    ($then:ident, $this:ident, ($($ent:tt).+), $($others:tt).+) => {
        $then! {
            ($this)
            Mob => Mob: $($ent).+.mobs,
            Item => Item: $($ent).+.dropped,
            Orb => Orb: $($ent).+.orbs,
            Stand => Stand: $($ent).+.armor_stands,
            Frame => Frame: $($ent).+.item_frames,
            Painting => Painting: $($ent).+.paintings,
            Boat => Boat: $($ent).+.boats,
            Cart => Cart: $($ent).+.carts,
            Other => Other: $($others).+,
            Fangs => Fangs: $($ent).+.fangs.list,
            Crystal => Crystal: $($ent).+.crystals,
            Tnt => Tnt: $($ent).+.tnts,
            Cushion => Cushion: $($ent).+.cushions,
            Knot => Knot: $($ent).+.knots,
            Falling => Falling: $($ent).+.falling,
            Rocket => Rocket: $($ent).+.rockets,
            Trident => Trident: $($ent).+.tridents,
            Spawner => Spawner: $($ent).+.ominous_spawners,
            Cloud => Cloud: $($ent).+.breath_clouds,
            Bolt => Bolt: $($ent).+.bolts,
            General => General: $($ent).+.general.rows,
        }
    };
}
pub(crate) use resident_owners;

macro_rules! resident_id {
    (Mob, $entity:expr) => {
        $crate::game::entity_residency::resident_id!(@core, $entity)
    };
    (Item, $entity:expr) => {
        $crate::game::entity_residency::resident_id!(@core, $entity)
    };
    (Orb, $entity:expr) => {
        $crate::game::entity_residency::resident_id!(@core, $entity)
    };
    (Stand, $entity:expr) => {
        $crate::game::entity_residency::resident_id!(@core, $entity)
    };
    (Boat, $entity:expr) => {
        $crate::game::entity_residency::resident_id!(@core, $entity)
    };
    (Cart, $entity:expr) => {
        $crate::game::entity_residency::resident_id!(@core, $entity)
    };
    (Tnt, $entity:expr) => {
        $crate::game::entity_residency::resident_id!(@core, $entity)
    };
    (Falling, $entity:expr) => {
        $crate::game::entity_residency::resident_id!(@core, $entity)
    };
    (Rocket, $entity:expr) => {
        $crate::game::entity_residency::resident_id!(@core, $entity)
    };
    (General, $entity:expr) => {
        $crate::game::entity_residency::resident_id!(@core, $entity)
    };
    (Projectile, $entity:expr) => {
        $crate::game::entity_residency::resident_id!(@core, $entity)
    };
    (Trident, $entity:expr) => {
        $crate::game::entity_residency::resident_id!(@core, $entity)
    };
    (@core, $entity:expr) => {
        $entity.core.id
    };
    ($kind:ident, $entity:expr) => {
        $entity.id
    };
}
pub(crate) use resident_id;

macro_rules! resident_visible {
    (Mob, $entity:expr) => {
        !$entity.removed
    };
    ($kind:ident, $entity:expr) => {
        true
    };
}
pub(crate) use resident_visible;

/// Physical lifetime access, not a cached publication or a delivery promise.
#[derive(Debug, PartialEq, Eq)]
pub enum SlotAccess<R> {
    Done(R),
    Taken,
    Missing,
    UnsupportedKind(Kind),
}

macro_rules! resident_lifetime_slot {
    ($kind:ident, $list:expr, $join:expr, $visit:expr) => {{
        let Some(index) = $list.locate($join) else {
            return SlotAccess::Missing;
        };
        SlotAccess::Done($list.update(index, |entity| {
            $visit(
                sunrise_mod_runtime::attachments::HasAttachmentLifetime::attachment_lifetime(
                    entity,
                ),
            )
        }))
    }};
}
pub(crate) use resident_lifetime_slot;

macro_rules! resident_path {
    ($lp:ident; server . $($rest:tt).+) => {
        $lp.$($rest).+
    };
    ($lp:ident; $($field:tt).+) => {
        $lp.common.$($field).+
    };
}
pub(crate) use resident_path;

macro_rules! define_resident_access {
    (($this:ident) $($kind:ident => $target:ident: $($field:tt).+,)*) => {
        pub(in crate::game::server_side) fn bind_resident_owners(&mut $this, lp: &mut crate::game::server_side::ServerTurn, journal: &Journal, dimension: DimensionKey, track_saved_uuids: bool) {
            if track_saved_uuids {
                lp.common.lv.persist.uuids.bind(journal, dimension);
            }
            $(sunrise_gameplay_common::game::resident_state::bind_resident_list!($kind, $crate::game::entity_residency::resident_path!(lp; $($field).+), journal, Owner { dimension, kind: Kind::$kind });)*
            lp.common.lv.entities.projectiles.bind_residency(journal, Owner { dimension, kind: Kind::Projectile }, |entity| (entity.core.id, entity.join_seq()));
            lp.common.lv.entities.dragon.bind_residency_specialized(journal, Owner { dimension, kind: Kind::Dragon }, |entity| (entity.id, entity.join_seq()), sunrise_sim::join_seq::residency::Source::Ordinary, Some((Kind::DragonPart, 8, |dragon, offset| dragon.parts.get(usize::from(offset)).map(|part| part.3))), None);
        }
        pub(in crate::game::server_side) fn with_resident_owner_slot<R>(
            &mut $this,
            lp: &mut crate::game::server_side::ServerTurn,
            at: Location,
            visit: impl FnOnce(&mut sunrise_mod_runtime::attachments::AttachmentLifetime) -> R,
        ) -> $crate::game::entity_residency::SlotAccess<R> {
            use $crate::game::entity_residency::SlotAccess;
            match at.owner.kind {
                $(Kind::$kind => $crate::game::entity_residency::resident_lifetime_slot!($kind, $crate::game::entity_residency::resident_path!(lp; $($field).+), at.join, visit),)*
                Kind::Projectile => $crate::game::entity_residency::resident_lifetime_slot!(Projectile, lp.common.lv.entities.projectiles, at.join, visit),
                Kind::Dragon => {
                    lp.common.lv.entities.dragon.locate(at.join).map_or(SlotAccess::Missing, |_| {
                        use sunrise_mod_runtime::attachments::HasAttachmentLifetime;
                        SlotAccess::Done(visit(lp.common.lv.entities.dragon.as_mut().unwrap().attachment_lifetime()))
                    })
                },
                Kind::DragonPart => {
                    use sunrise_sim::join_seq::residency::Source;
                    use sunrise_mod_runtime::attachments::HasAttachmentLifetime;
                    let Source::DragonPart(offset) = at.source else { return SlotAccess::Missing; };
                    if lp.common.lv.entities.dragon.locate(at.join).is_none() { return SlotAccess::Missing; }
                    let Some(part) = lp.common.lv.entities.dragon.as_mut().and_then(|dragon| dragon.parts.get_mut(usize::from(offset))) else { return SlotAccess::Missing; };
                    SlotAccess::Done(visit(part.attachment_lifetime()))
                },
                Kind::Player | Kind::Hook => SlotAccess::UnsupportedKind(at.owner.kind),
            }
        }
        pub(in crate::game::server_side) fn locate_resident_attachment_owner(&$this, lp: &crate::game::server_side::ServerTurn, at: Location) -> Option<SourceEntity<(Target, bool)>> {
            let source = match at.owner.kind {
                $(Kind::$kind => {
                    let list = &$crate::game::entity_residency::resident_path!(lp; $($field).+);
                    let index = list.locate(at.join)?;
                    let entity = &list[index];
                    let visible = $crate::game::entity_residency::resident_visible!($kind, entity);
                    let id = $crate::game::entity_residency::resident_id!($kind, entity);
                    Some(SourceEntity { id, value: (Target::$target(id), visible) })
                })*
                Kind::Projectile => {
                    let index = lp.common.lv.entities.projectiles.locate(at.join)?;
                    let id = lp.common.lv.entities.projectiles[index].core.id;
                    Some(SourceEntity { id, value: (Target::Projectile(id), true) })
                }
                Kind::Dragon => {
                    lp.common.lv.entities.dragon.locate(at.join)?;
                    let id = lp.common.lv.entities.dragon.as_ref()?.id;
                    Some(SourceEntity { id, value: (Target::Dragon(id), true) })
                }
                Kind::DragonPart => {
                    let sunrise_sim::join_seq::residency::Source::DragonPart(offset) = at.source else { return None; };
                    lp.common.lv.entities.dragon.locate(at.join)?;
                    let dragon = lp.common.lv.entities.dragon.as_ref()?;
                    if dragon.id == 0 { return None; }
                    dragon.parts.get(usize::from(offset))?;
                    let id = sunrise_gameplay_common::game::dragon_common::dragon_part_id(dragon.id, usize::from(offset));
                    let visible = true;
                    Some(SourceEntity { id, value: (Target::DragonPart(id), visible) })
                }
                Kind::Player | Kind::Hook => None,
            };
            source
        }
        pub(in crate::game::server_side) fn locate_resident_owner(&$this, lp: &crate::game::server_side::ServerTurn, at: Location) -> Option<SourceEntity<(Target, bool)>> {
            let source = $this.locate_resident_attachment_owner(lp, at).map(|mut source| {
                if let Target::DragonPart(_) = source.value.0 {
                    source.value.1 &= lp.common.lv.entities.dragon.as_ref().is_some_and(|dragon| !lp.common.lv.persist.removals.contains(&Target::Dragon(dragon.id)));
                }
                source
            });
            // Logical visibility is not physical absence: filtering here would
            // incorrectly evict reversible conversion rows or report Taken.
            source.map(|mut source| {
                source.value.1 &= !lp.common.lv.persist.removals.contains(&source.value.0);
                source.value.1 &= !lp.common.lv.persist.destroying_vehicles.contains(&source.value.0);
                source
            })
        }
    };
}
pub(crate) use define_resident_access;

impl crate::game::ServerGame<'_> {
    resident_owners!(
        define_resident_access,
        self,
        (lv.entities),
        server.lv.others.0
    );
}

#[cfg(any(test, feature = "state-digest"))]
pub(in crate::game) struct LevelBody<'a> {
    pub(in crate::game) address: MembershipAddress,
    pub(in crate::game) body: MembershipBody<'a>,
}

#[cfg(any(test, feature = "state-digest"))]
impl<'a> LevelBody<'a> {
    #[inline(always)]
    fn new(owner: Owner, join: JoinSeq, id: u32, body: MembershipBody<'a>) -> Self {
        Self {
            address: MembershipAddress {
                location: Location {
                    owner,
                    join,
                    source: Source::Ordinary,
                },
                id: NonZeroU32::new(id),
                storage: MembershipStorage::Bound,
            },
            body,
        }
    }
}

#[cfg(any(test, feature = "state-digest"))]
macro_rules! define_level_sources {
    (($sources:ident) $($kind:ident => $target:ident: $($field:tt).+,)*) => {
        #[inline(always)]
        pub(in crate::game) fn visit_level_bodies<'a>(
            $sources: &MembershipSources<'a>,
            dimension: DimensionKey,
            mut visit: impl FnMut(LevelBody<'a>) -> Result<(), WalkError>,
        ) -> Result<(), WalkError> {
            $(for row in $sources$(.$field)+.iter() {
                let owner = Owner { dimension, kind: Kind::$kind };
                visit(LevelBody::new(owner, row.join_seq(), resident_id!($kind, row), MembershipBody::$kind(row)))?;
            })*
            if let Some(row) = $sources.entities.dragon.as_ref() {
                let owner = Owner { dimension, kind: Kind::Dragon };
                visit(LevelBody::new(owner, row.join_seq(), row.id, MembershipBody::Dragon(row)))?;
            }
            Ok(())
        }

        #[inline(always)]
        pub(in crate::game) fn level_target(kind: Kind, id: u32) -> Target {
            match kind {
                $(Kind::$kind => Target::$target(id),)*
                Kind::Dragon => Target::Dragon(id),
                Kind::DragonPart => Target::DragonPart(id),
                Kind::Player | Kind::Hook => unreachable!(),
            }
        }
    };
}

#[cfg(any(test, feature = "state-digest"))]
macro_rules! with_projectile_source {
    (($sources:ident) $($owners:tt)*) => {
        define_level_sources! {
            ($sources)
            $($owners)*
            Projectile => Projectile: entities.projectiles,
        }
    };
}

#[cfg(any(test, feature = "state-digest"))]
resident_owners!(with_projectile_source, sources, (entities), others);

#[cfg(any(test, feature = "state-digest"))]
#[inline(always)]
pub(in crate::game) fn locate_dragon_part(
    sources: &MembershipSources<'_>,
    at: Location,
) -> Option<MembershipAddress> {
    let Source::DragonPart(offset) = at.source else {
        return None;
    };
    let dragon = &sources.entities.dragon;
    dragon.locate(at.join)?;
    let root = dragon.as_ref()?;
    root.parts.get(usize::from(offset))?;
    Some(MembershipAddress {
        location: Location {
            owner: at.owner,
            join: root.join_seq(),
            source: Source::DragonPart(offset),
        },
        id: NonZeroU32::new(root.id).and_then(|id| {
            NonZeroU32::new(id.get().wrapping_add(1).wrapping_add(u32::from(offset)))
        }),
        storage: MembershipStorage::Bound,
    })
}
