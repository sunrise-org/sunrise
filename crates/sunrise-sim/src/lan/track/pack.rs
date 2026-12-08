use super::lifecycle::{DataEntry, PairingSnapshot};
use crate::lan::player_body::PlayerEntity;
use crate::store::{
    base::SyncedBase,
    classes_generated::{
        DefaultValue, DisplaySlots, KindSpec, LivingSlots, PlayerSyncedSlots, kind_spec,
    },
    cold::ColdBase,
    entity_store::{EntityStore, FamilyBody},
    key::EntityKey,
    occupant::ServerOccupant,
    synced::{
        identity::{IdentitySlotValue, SlotIdentity},
        receive::{SyncedPackSource, WireSyncedEntry, pack_dirty, pack_non_default},
        types::{SlotItemStack, SlotParticle, SlotParticles, SlotValue, SyncedHeader, java_f32_eq},
        write::{read_base_slot, read_plain_slot},
    },
};
use mod_api::__private::entity_types;
use sunrise_protocol::entity_data::Value;

struct EntityPackSource<'a> {
    spec: &'static KindSpec,
    base: &'a SyncedBase,
    cold: Option<&'a ColdBase>,
    body: &'a FamilyBody,
}

impl SyncedPackSource for EntityPackSource<'_> {
    fn entry(&self, index: u8) -> Option<WireSyncedEntry> {
        let slot = self.spec.layout.slots.iter().find(|s| s.index == index)?;
        let value = if index < 8 {
            read_base_slot(self.base, self.cold, index)?
        } else {
            read_family_slot(self.body, index)?
        };
        Some(WireSyncedEntry {
            index,
            serializer: slot.serializer,
            value,
        })
    }

    fn is_default(&self, index: u8) -> Option<bool> {
        let pos = self
            .spec
            .layout
            .slots
            .iter()
            .position(|s| s.index == index)?;
        let default = self.spec.layout.defaults.get(pos)?;
        if let Some(ident) = family_slot_is_default_identified(self.body, index) {
            return Some(ident);
        }
        let value = if index < 8 {
            read_base_slot(self.base, self.cold, index)?
        } else {
            read_family_slot(self.body, index)?
        };
        Some(value_matches_default(&value, *default))
    }
}

struct PlayerPackSource<'a> {
    spec: &'static KindSpec,
    base: &'a SyncedBase,
    cold: &'a ColdBase,
    slots: &'a PlayerSyncedSlots,
}

impl SyncedPackSource for PlayerPackSource<'_> {
    fn entry(&self, index: u8) -> Option<WireSyncedEntry> {
        let slot = self.spec.layout.slots.iter().find(|s| s.index == index)?;
        let value = if index < 8 {
            read_base_slot(self.base, Some(self.cold), index)?
        } else {
            read_player_slot(self.slots, index)?
        };
        Some(WireSyncedEntry {
            index,
            serializer: slot.serializer,
            value,
        })
    }

    fn is_default(&self, index: u8) -> Option<bool> {
        let pos = self
            .spec
            .layout
            .slots
            .iter()
            .position(|s| s.index == index)?;
        let default = self.spec.layout.defaults.get(pos)?;
        if index == 10 {
            return Some(
                self.slots
                    .living
                    .data_effect_particles
                    .is_set_to_default(&SlotParticles::canonical_default()),
            );
        }
        let value = if index < 8 {
            read_base_slot(self.base, Some(self.cold), index)?
        } else {
            read_player_slot(self.slots, index)?
        };
        Some(value_matches_default(&value, *default))
    }
}

fn read_living(living: &LivingSlots, index: u8) -> Option<Value> {
    match index {
        8 => Some(read_plain_slot(&living.data_living_entity_flags)),
        9 => Some(read_plain_slot(&living.data_health_id)),
        10 => Some(living.data_effect_particles.value().to_wire()),
        11 => Some(read_plain_slot(&living.data_effect_ambience_id)),
        12 => Some(read_plain_slot(&living.data_arrow_count_id)),
        13 => Some(read_plain_slot(&living.data_stinger_count_id)),
        14 => Some(read_plain_slot(&living.sleeping_pos_id)),
        _ => None,
    }
}

fn read_display(display: &DisplaySlots, index: u8) -> Option<Value> {
    match index {
        8 => Some(read_plain_slot(
            &display.data_transformation_interpolation_start_delta_ticks_id,
        )),
        9 => Some(read_plain_slot(
            &display.data_transformation_interpolation_duration_id,
        )),
        10 => Some(read_plain_slot(
            &display.data_pos_rot_interpolation_duration_id,
        )),
        11 => Some(read_plain_slot(&display.data_translation_id)),
        12 => Some(read_plain_slot(&display.data_scale_id)),
        13 => Some(read_plain_slot(&display.data_left_rotation_id)),
        14 => Some(read_plain_slot(&display.data_right_rotation_id)),
        15 => Some(read_plain_slot(
            &display.data_billboard_render_constraints_id,
        )),
        16 => Some(read_plain_slot(&display.data_brightness_override_id)),
        17 => Some(read_plain_slot(&display.data_view_range_id)),
        18 => Some(read_plain_slot(&display.data_shadow_radius_id)),
        19 => Some(read_plain_slot(&display.data_shadow_strength_id)),
        20 => Some(read_plain_slot(&display.data_width_id)),
        21 => Some(read_plain_slot(&display.data_height_id)),
        22 => Some(read_plain_slot(&display.data_glow_color_override_id)),
        _ => None,
    }
}

fn read_family_slot(body: &FamilyBody, index: u8) -> Option<Value> {
    match body {
        FamilyBody::Mob(b) => match index {
            8..=14 => read_living(&b.synced().living, index),
            15 => Some(read_plain_slot(&b.synced().mob.data_mob_flags_id)),
            _ => None,
        },
        FamilyBody::Dragon(b) => match index {
            8..=14 => read_living(&b.synced().living, index),
            15 => Some(read_plain_slot(&b.synced().mob.data_mob_flags_id)),
            16 => Some(read_plain_slot(&b.synced().dragon.data_phase)),
            _ => None,
        },
        FamilyBody::Item(b) => match index {
            8 => Some(b.synced().item.data_item.value().to_wire()),
            _ => None,
        },
        FamilyBody::Display(b) => read_display(&b.display(), index),
        FamilyBody::Cloud(b) => match index {
            8 => Some(read_plain_slot(&b.synced().cloud.data_radius)),
            9 => Some(read_plain_slot(&b.synced().cloud.data_waiting)),
            10 => Some(b.synced().cloud.data_particle.value().to_wire()),
            _ => None,
        },
        FamilyBody::Empty(_) => None,
    }
}

fn family_slot_is_default_identified(body: &FamilyBody, index: u8) -> Option<bool> {
    match (body, index) {
        (FamilyBody::Mob(b), 10) => Some(
            b.synced()
                .living
                .data_effect_particles
                .is_set_to_default(&SlotParticles::canonical_default()),
        ),
        (FamilyBody::Dragon(b), 10) => Some(
            b.synced()
                .living
                .data_effect_particles
                .is_set_to_default(&SlotParticles::canonical_default()),
        ),
        (FamilyBody::Item(b), 8) => Some(
            b.synced()
                .item
                .data_item
                .is_set_to_default(&SlotItemStack::canonical_default()),
        ),
        (FamilyBody::Cloud(b), 10) => Some(
            b.synced()
                .cloud
                .data_particle
                .is_set_to_default(&SlotParticle::canonical_default()),
        ),
        _ => None,
    }
}

fn read_player_slot(slots: &PlayerSyncedSlots, index: u8) -> Option<Value> {
    match index {
        8..=14 => read_living(&slots.living, index),
        15 => Some(read_plain_slot(&slots.avatar.data_player_main_hand)),
        16 => Some(read_plain_slot(
            &slots.avatar.data_player_mode_customisation,
        )),
        17 => Some(read_plain_slot(&slots.player.data_player_absorption_id)),
        18 => Some(read_plain_slot(&slots.player.data_score_id)),
        19 => Some(read_plain_slot(&slots.player.data_shoulder_parrot_left)),
        20 => Some(read_plain_slot(&slots.player.data_shoulder_parrot_right)),
        _ => None,
    }
}

fn value_matches_default(value: &Value, default: DefaultValue) -> bool {
    match (value, default) {
        (Value::Byte(v), DefaultValue::Byte(d)) => *v == d,
        (Value::Int(v), DefaultValue::Int(d)) => *v == d,
        (Value::Long(v), DefaultValue::Long(d)) => *v == d,
        (Value::Float(v), DefaultValue::Float(d)) => java_f32_eq(*v, d),
        (Value::Bool(v), DefaultValue::Bool(d)) => *v == d,
        (Value::String(v), DefaultValue::Str(d)) => v == d,
        (Value::OptText(None), DefaultValue::OptEmpty) => true,
        (Value::OptPos(None), DefaultValue::OptEmpty) => true,
        (Value::OptUuid(None), DefaultValue::OptEmpty) => true,
        (Value::Id(0), DefaultValue::OptEmpty) => true,
        (Value::Id(v), DefaultValue::Pose(d)) => *v == i32::from(d),
        (Value::Id(v), DefaultValue::HumanoidArm(d)) => *v == i32::from(d),
        (Value::Id(v), DefaultValue::Direction(d)) => *v == i32::from(d),
        (Value::Id(v), DefaultValue::DyeColor(d)) => *v == i32::from(d),
        (Value::Id(v), DefaultValue::EnumId(d)) => *v == i32::from(d),
        (Value::Pos(v), DefaultValue::BlockPos(d)) => *v == d,
        (Value::Floats(v), DefaultValue::Rotations(d))
        | (Value::Floats(v), DefaultValue::Vec3f(d)) => {
            v.len() == 3 && v.iter().zip(d.iter()).all(|(a, b)| java_f32_eq(*a, *b))
        }
        (Value::Floats(v), DefaultValue::Quatf(d)) => {
            v.len() == 4 && v.iter().zip(d.iter()).all(|(a, b)| java_f32_eq(*a, *b))
        }
        (Value::Particles(list), DefaultValue::Canonical(_)) => list.is_empty(),
        _ => false,
    }
}

fn push_wire_entries(wire: &[WireSyncedEntry], out: &mut Vec<DataEntry>) {
    out.extend(wire.iter().map(|entry| DataEntry {
        index: entry.index,
        serializer: entry.serializer,
        value: entry.value.clone(),
    }));
}

pub fn entity_has_dirty_data(store: &EntityStore<ServerOccupant>, key: EntityKey) -> bool {
    let Some(base) = store.base(key) else {
        return false;
    };
    let header = store
        .body(key)
        .map_or(SyncedHeader::default(), |body| *body.header());
    base.synced().dirty != 0 || header.any_dirty()
}

pub fn player_has_dirty_data(
    store: &EntityStore<ServerOccupant>,
    body: crate::lan::player_record::PlayerBody,
) -> bool {
    let Some(player) = store.player_body(body) else {
        return false;
    };
    player.synced_base().dirty != 0 || player.synced_slots().header.any_dirty()
}

pub fn pack_entity_dirty(
    store: &EntityStore<ServerOccupant>,
    key: EntityKey,
    out: &mut Vec<DataEntry>,
) {
    let (Some(base), Some(body)) = (store.base(key), store.body(key)) else {
        return;
    };
    let Some(spec) = kind_spec(base.kind) else {
        return;
    };
    let source = EntityPackSource {
        spec,
        base: base.synced(),
        cold: store.cold(key),
        body,
    };
    let mut wire = Vec::new();
    pack_dirty(base.synced().dirty, *body.header(), &source, &mut wire);
    push_wire_entries(&wire, out);
}

pub fn pack_entity_non_default(
    store: &EntityStore<ServerOccupant>,
    key: EntityKey,
    out: &mut Vec<DataEntry>,
) {
    let (Some(base), Some(body)) = (store.base(key), store.body(key)) else {
        return;
    };
    let Some(spec) = kind_spec(base.kind) else {
        return;
    };
    let source = EntityPackSource {
        spec,
        base: base.synced(),
        cold: store.cold(key),
        body,
    };
    let indices = spec
        .layout
        .slots
        .iter()
        .map(|s| s.index)
        .filter(|&index| source.entry(index).is_some());
    let mut wire = Vec::new();
    pack_non_default(indices, &source, &mut wire);
    push_wire_entries(&wire, out);
}

pub fn entity_pairing_snapshot(
    store: &EntityStore<ServerOccupant>,
    key: EntityKey,
) -> PairingSnapshot {
    let mut entries = Vec::new();
    pack_entity_non_default(store, key, &mut entries);
    PairingSnapshot::new(entries)
}

fn pack_player_parts_dirty(
    base: &SyncedBase,
    cold: &ColdBase,
    slots: &PlayerSyncedSlots,
    out: &mut Vec<DataEntry>,
) {
    let Some(spec) = kind_spec(entity_types::PLAYER) else {
        return;
    };
    let source = PlayerPackSource {
        spec,
        base,
        cold,
        slots,
    };
    let mut wire = Vec::new();
    pack_dirty(base.dirty, slots.header, &source, &mut wire);
    push_wire_entries(&wire, out);
}

fn pack_player_parts_non_default(
    base: &SyncedBase,
    cold: &ColdBase,
    slots: &PlayerSyncedSlots,
    out: &mut Vec<DataEntry>,
) {
    let Some(spec) = kind_spec(entity_types::PLAYER) else {
        return;
    };
    let source = PlayerPackSource {
        spec,
        base,
        cold,
        slots,
    };
    let indices = spec
        .layout
        .slots
        .iter()
        .map(|s| s.index)
        .filter(|&index| source.entry(index).is_some());
    let mut wire = Vec::new();
    pack_non_default(indices, &source, &mut wire);
    push_wire_entries(&wire, out);
}

pub fn pack_player_dirty(
    store: &EntityStore<ServerOccupant>,
    body: crate::lan::player_record::PlayerBody,
    out: &mut Vec<DataEntry>,
) {
    let Some(player) = store.player_body(body) else {
        return;
    };
    pack_player_parts_dirty(
        player.synced_base(),
        player.cold(),
        player.synced_slots(),
        out,
    );
}

pub fn pack_player_non_default(
    store: &EntityStore<ServerOccupant>,
    body: crate::lan::player_record::PlayerBody,
    out: &mut Vec<DataEntry>,
) {
    let Some(player) = store.player_body(body) else {
        return;
    };
    pack_player_parts_non_default(
        player.synced_base(),
        player.cold(),
        player.synced_slots(),
        out,
    );
}

pub fn player_pairing_snapshot(
    store: &EntityStore<ServerOccupant>,
    body: crate::lan::player_record::PlayerBody,
) -> PairingSnapshot {
    let mut entries = Vec::new();
    pack_player_non_default(store, body, &mut entries);
    PairingSnapshot::new(entries)
}

pub fn player_entity_has_dirty_data(entity: &PlayerEntity) -> bool {
    entity.synced_base().dirty != 0 || entity.synced_slots().header.any_dirty()
}

pub fn pack_player_entity_dirty(entity: &PlayerEntity, out: &mut Vec<DataEntry>) {
    pack_player_parts_dirty(
        entity.synced_base(),
        entity.cold(),
        entity.synced_slots(),
        out,
    );
}

pub fn pack_player_entity_non_default(entity: &PlayerEntity, out: &mut Vec<DataEntry>) {
    pack_player_parts_non_default(
        entity.synced_base(),
        entity.cold(),
        entity.synced_slots(),
        out,
    );
}

pub fn player_entity_pairing_snapshot(entity: &PlayerEntity) -> PairingSnapshot {
    let mut entries = Vec::new();
    pack_player_entity_non_default(entity, &mut entries);
    PairingSnapshot::new(entries)
}

pub fn is_canonical_identity(identity: SlotIdentity) -> bool {
    matches!(identity, SlotIdentity::Canonical(_))
}
