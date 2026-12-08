//! Entity save routes (K11): one traversal per `SavePurpose`, store admission of loaded bodies, and the retained-branch tree loader.
use std::collections::HashSet;

use mod_api::EntityId;
use smallvec::SmallVec;
use sunrise_core::{
    geometry::{Aabb, Vec3},
    nbt::{Compound, Tag},
    position::{BlockPos, ChunkPos},
};
use sunrise_gameplay_common::game::resident_state::LevelBodies;
use sunrise_sim::{
    entity_nbt,
    save::ownership::{AssignmentToken, HandoffGen, OccurrenceRef, OwnershipAuthority, SaveFile},
    store::{
        base::EntityBase,
        classes_generated::kind_spec,
        codec::{
            Anchor, BASE_KNOWN_KEYS, NESTED_TOP, NodeOutcome, Occurrence, PlanRoot, PlanState,
            Provenance, RecordPlan, RetainedBranch, SavePurpose, SectionLedger, TopEncode,
            capture_unknown_top_level, merge_passenger_order, write_tags, write_unknown_top_level,
        },
        cold::ColdBase,
        entity_store::FamilyBody,
        family::Family,
        key::EntityKey,
        occupant::ServerOccupant,
        query::{AnyKind, QueryControl, QueryHit, QueryRoute},
    },
};

use crate::game::{
    ServerGame,
    server_side::{ServerTurn, persist::ChunkKey},
};

/// One `StructureTemplate.fillEntityList` row: position relative to the box, block position, and the saved compound.
pub(in crate::game) struct StructureCapturedRow {
    pub pos: [f64; 3],
    pub block_pos: [i32; 3],
    pub nbt: Compound,
}

/// `ServerPlayer.saveParentVehicle`'s `RootVehicle`: the mount's UUID and the root's tree when the root saves.
pub(in crate::game) struct RootVehicleSave {
    pub attach_uuid: [i32; 4],
    pub entity: Option<Tag>,
    pub handoff: Option<(HandoffGen, AssignmentToken)>,
}

/// Spawns a loaded body into the level's store and files its family body under the minted key.
#[allow(clippy::too_many_arguments)]
pub fn admit_loaded_body(
    game: &mut ServerGame<'_>,
    lp: &mut ServerTurn,
    base: EntityBase,
    cold: ColdBase,
    bounds: Aabb,
    family_body: FamilyBody,
    part_ids: &[EntityId],
    ticking: bool,
    insert_body: impl FnOnce(&mut LevelBodies, EntityKey),
) -> Option<EntityKey> {
    let pin = game
        .server
        .levels
        .0
        .pin_lifetime(lp.common.lv.store.lifetime())
        .ok()?;
    let mut edit = lp
        .common
        .lv
        .store
        .edit_server(game.server.levels.0.directory_mut(), pin);
    let key =
        match edit.spawn_with_body_and_parts(base, cold, bounds, family_body, part_ids, ticking) {
            Ok(key) => key,
            Err(clash) => {
                log::warn!(
                    "Sunrise: skipped a loaded entity that clashes with a live one: {clash:?}"
                );
                edit.abort();
                return None;
            }
        };
    edit.commit()?;
    insert_body(&mut lp.common.lv.bodies, key);
    Some(key)
}

/// OD-G3(a): keeps every top-level key neither the base nor the family codec owns, to write back verbatim.
pub(in crate::game) fn capture_unknown_on_load(
    tag: &Tag,
    known_keys: &[&str],
    cold: &mut ColdBase,
) {
    let Tag::Compound(fields) = tag else {
        return;
    };
    let mut unknown = capture_unknown_top_level(fields, known_keys);
    unknown.retain(|(key, _)| !BASE_KNOWN_KEYS.contains(&key.as_str()));
    cold.unknown_nbt = unknown;
}

/// OD-G3(a): writes the kept unknown keys after the modelled ones, never over them.
pub(in crate::game) fn overlay_unknown_on_save(cold: &ColdBase, tag: &mut Tag) {
    if let Tag::Compound(out) = tag {
        write_unknown_top_level(&cold.unknown_nbt, out);
    }
}

/// `StructureTemplate.fillEntityList`: every non-player in the box, in query order; a refused row keeps an empty compound (BR-G-18).
pub(in crate::game) fn capture_structure_entities(
    game: &mut ServerGame<'_>,
    lp: &mut ServerTurn,
    min: [f64; 3],
    max: [f64; 3],
) -> Vec<StructureCapturedRow> {
    let route = SavePurpose::Structure.route();
    let bounds = Aabb::new(
        Vec3::new(min[0], min[1], min[2]),
        Vec3::new(max[0], max[1], max[2]),
    );
    let mut keys = Vec::new();
    lp.common.lv.store.visit(
        bounds,
        QueryRoute::Typed {
            test: &AnyKind,
            max: 0,
        },
        |hit| {
            if let QueryHit::Occupant(ServerOccupant::Entity(key)) = hit {
                keys.push(key);
            }
            QueryControl::Continue
        },
    );
    let corner = BlockPos::containing(Vec3::new(min[0], min[1], min[2]));
    let mut rows = Vec::with_capacity(keys.len());
    for key in keys {
        let Some(base) = lp.common.lv.store.base(key) else {
            continue;
        };
        let at = base.position();
        let pos = [at.x - min[0], at.y - min[1], at.z - min[2]];
        let block_pos = match lp.common.lv.bodies.paintings.get(key) {
            Some(painting) => [
                painting.pos[0] - corner.x,
                painting.pos[1] - corner.y,
                painting.pos[2] - corner.z,
            ],
            None => {
                let b = BlockPos::containing(Vec3::new(pos[0], pos[1], pos[2]));
                [b.x, b.y, b.z]
            }
        };
        let nbt = match encode_entity_with_children(game, lp, key, route.top, None) {
            Some(Tag::Compound(mut fields)) => {
                fields.remove(&"UUID".into());
                fields
            }
            _ => Compound::new(),
        };
        rows.push(StructureCapturedRow {
            pos,
            block_pos,
            nbt,
        });
    }
    rows
}

/// `Entity.saveWithoutId` for `/data get entity`, mounted or not; a hook or a general row has no inspectable compound.
pub(in crate::game) fn inspect_entity_nbt(
    game: &mut ServerGame<'_>,
    lp: &mut ServerTurn,
    key: EntityKey,
    with_id: bool,
) -> Option<Tag> {
    let family = family_of(lp, key)?;
    if matches!(family, Family::Hook | Family::General) {
        return None;
    }
    let route = SavePurpose::Inspect { with_id }.route();
    encode_entity_with_children(game, lp, key, route.top, None)
}

/// `Entity.saveWithoutId` of a live entity for a clone or a transfer.
pub(in crate::game) fn copy_entity_nbt(
    game: &mut ServerGame<'_>,
    lp: &mut ServerTurn,
    key: EntityKey,
) -> Option<Tag> {
    let route = SavePurpose::Clone.route();
    encode_entity_with_children(game, lp, key, route.top, None)
}

/// `ServerPlayer.saveParentVehicle` (BR-G-7/8); the K11.O handoff is opened by the caller that holds the source occurrence.
pub(in crate::game) fn save_root_vehicle_for_logout(
    game: &mut ServerGame<'_>,
    lp: &mut ServerTurn,
    player_body: sunrise_sim::lan::player_record::PlayerBody,
) -> Option<RootVehicleSave> {
    let me = ServerOccupant::Player(player_body);
    let riding = lp.common.lv.store.riding();
    let vehicle = riding.vehicle_of(me)?;
    let root = riding.root_of(me);
    if root == me || riding.count_player_passengers(root, |o| o.player().is_some()) != 1 {
        return None;
    }
    let attach_uuid = lp.common.lv.store.base(vehicle.entity_key()?)?.uuid;
    let root = root.entity_key()?;
    let route = SavePurpose::PlayerLogout.route();
    let entity = encode_entity_with_children(game, lp, root, route.top, None);
    Some(RootVehicleSave {
        attach_uuid,
        entity,
        handoff: None,
    })
}

/// K11.O: opens the handoff that moves a logged-out root vehicle's tree from its chunk record to the player's file.
pub(in crate::game) fn begin_root_vehicle_handoff(
    authority: &mut OwnershipAuthority,
    source: OccurrenceRef,
    nodes: SmallVec<[sunrise_sim::save::ownership::Uuid; 4]>,
    player_uuid: u128,
) -> Result<(HandoffGen, AssignmentToken), sunrise_sim::save::handoff::RetargetRefusal> {
    let player = sunrise_sim::lan::playerdata::uuid_ints(player_uuid);
    authority.begin(source, nodes, SaveFile::Player(player))
}

/// Steps 2-3 of every route: the top encode, unknown keys, tags, then passengers (live seats merged with retained branches) as `SaveAsPassenger`; `None` is a refusal.
pub(in crate::game) fn encode_entity_with_children(
    game: &mut ServerGame<'_>,
    lp: &mut ServerTurn,
    key: EntityKey,
    top: TopEncode,
    chunks: Option<&HashSet<ChunkKey>>,
) -> Option<Tag> {
    let base = lp.common.lv.store.base(key)?;
    let me = ServerOccupant::Entity(key);
    if let Some(chunks) = chunks {
        let at = base.position();
        let chunk = ((at.x.floor() as i32) >> 4, (at.z.floor() as i32) >> 4);
        if !chunks.contains(&chunk) {
            return None;
        }
    }
    if top.can_refuse() {
        let passenger =
            matches!(top, TopEncode::Save) && lp.common.lv.store.riding().is_passenger(me);
        if passenger || base.removal().is_some_and(|reason| !reason.should_save()) {
            return None;
        }
    }
    let mut tag = game.own_entity_nbt(lp, key)?;
    let Tag::Compound(out) = &mut tag else {
        return None;
    };
    let held = match out.remove(&"Passengers".into()) {
        Some(Tag::List(rows)) => rows,
        _ => Vec::new(),
    };
    match top {
        TopEncode::SaveWithoutId { with_id: false } => {
            out.remove(&"id".into());
        }
        _ if !out.contains_key(&"id".into()) => return None,
        _ => {}
    }
    let cold = lp.common.lv.store.cold(key)?;
    out.remove(&"Tags".into());
    write_tags(cold, out);
    overlay_unknown_on_save(cold, &mut tag);
    let mut passengers = passenger_rows(game, lp, key);
    // Riders no loader took stay in the vehicle's kept compound until ColdBase can take them after spawn.
    passengers.extend(held);
    if !passengers.is_empty()
        && let Tag::Compound(out) = &mut tag
    {
        out.insert("Passengers".into(), Tag::List(passengers));
    }
    let id = lp.common.lv.store.base(key)?.id.get();
    game.write_entity_attachments(lp, &mut tag, id);
    Some(tag)
}

/// The passenger rows of `key` in the one merged order: live non-player seats and retained branches, each nested row saved as a passenger.
pub(in crate::game) fn passenger_rows(
    game: &mut ServerGame<'_>,
    lp: &mut ServerTurn,
    key: EntityKey,
) -> Vec<Tag> {
    let store = &lp.common.lv.store;
    let Some(cold) = store.cold(key) else {
        return Vec::new();
    };
    let live: Vec<EntityId> = store
        .riding()
        .passengers_of(ServerOccupant::Entity(key))
        .iter()
        .filter_map(|o| store.base(o.entity_key()?).map(|b| b.id))
        .collect();
    let order = merge_passenger_order(&live, &cold.retained);
    let mut rows = Vec::with_capacity(order.len());
    for occurrence in order {
        let row = match occurrence {
            Occurrence::Live(id) => lp
                .common
                .lv
                .store
                .by_id(id)
                .and_then(ServerOccupant::entity_key)
                .and_then(|rider| encode_entity_with_children(game, lp, rider, NESTED_TOP, None)),
            Occurrence::Retained(branch) => lp
                .common
                .lv
                .store
                .cold(key)
                .and_then(|cold| cold.retained.iter().find(|b| b.id == branch))
                .map(|b| Tag::Compound(b.tag.clone())),
        };
        rows.extend(row);
    }
    rows
}

/// K11 root loader: each root is accepted, refused or opaque; refused and opaque roots stay in the ledger at their rank.
pub(in crate::game) fn load_entity_tree(
    game: &mut ServerGame<'_>,
    lp: &mut ServerTurn,
    chunk: ChunkPos,
    source: Provenance,
    revision: u64,
    roots: Vec<Tag>,
    ledger: &mut SectionLedger<EntityId>,
    mut load: impl FnMut(&mut ServerGame<'_>, &mut ServerTurn, Tag) -> Result<Option<EntityId>, Tag>,
) -> RecordPlan<EntityId> {
    let mut plan = Vec::with_capacity(roots.len());
    for (rank, tag) in roots.into_iter().enumerate() {
        let uuid = entity_nbt::uuid(&tag).unwrap_or_default();
        let kept = tag.clone();
        let outcome = match load(game, lp, tag) {
            Ok(Some(id)) => NodeOutcome::Accepted(id),
            Ok(None) => NodeOutcome::Refused {
                why: (),
                branch: retain_root(ledger, chunk, rank, &source, kept),
            },
            Err(opaque) => NodeOutcome::Opaque {
                branch: retain_root(ledger, chunk, rank, &source, opaque),
            },
        };
        plan.push(PlanRoot { uuid, outcome });
    }
    RecordPlan {
        source,
        revision,
        roots: plan,
        state: PlanState::Staged,
        target: None,
    }
}

fn retain_root(
    ledger: &mut SectionLedger<EntityId>,
    chunk: ChunkPos,
    rank: usize,
    source: &Provenance,
    tag: Tag,
) -> sunrise_sim::store::codec::BranchId {
    let id = ledger.next_branch_id();
    let rank = u32::try_from(rank).unwrap_or(u32::MAX);
    ledger.insert_root(RetainedBranch {
        id,
        anchor: Anchor::Root { chunk, rank },
        after: None,
        ordinal: 0,
        tag: match tag {
            Tag::Compound(fields) => fields,
            _ => Compound::new(),
        },
        intake: source.clone(),
    });
    id
}

fn family_of(lp: &ServerTurn, key: EntityKey) -> Option<Family> {
    let base = lp.common.lv.store.base(key)?;
    kind_spec(base.kind).map(|spec| spec.family)
}
