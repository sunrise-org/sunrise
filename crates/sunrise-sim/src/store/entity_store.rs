use std::{cmp::Ordering, fmt};

use mod_api::{__private::entity_types as vt, EntityId, EntityTypeKey};
use sunrise_core::{
    LevelKey,
    geometry::{Aabb, Vec3},
    nbt::Tag,
    random::EntityRandom,
};
use sunrise_world::entity_move::MoverType;

use super::{
    barrier::{BarrierActive, StoreBarrier},
    base::{BaseFlags, EntityBase, RemovalReason, SyncedBase},
    classes_generated::{
        AreaEffectCloudSlots, AreaEffectCloudSyncedSlots, BlockDisplaySlots, ClassId, DisplaySlots,
        DragonSyncedSlots, EnderDragonSlots, ItemDisplaySlots, ItemEntitySlots,
        ItemEntitySyncedSlots, LivingSlots, MobBaseSyncedSlots, MobSlots, PlayerSlots,
        PlayerSyncedSlots, SlotSpec, TextDisplaySlots, VehicleEntitySlots, kind_spec,
    },
    codec::RetainedBranch,
    cold::ColdBase,
    column::{OccupantKey, SlotColumn},
    departures::{DepartureEvent, Departures, LiveRecord},
    journal::{
        CommitOutcome, DerivedUndo, Inverse, LevelJournal, UnsyncedBaseSnapshot,
        UnsyncedBodySnapshot, UnsyncedPlayerSnapshot,
    },
    key::{EntityKey, Occupant},
    level_lifetime::{LevelInstance, LevelLifetime, LevelPin},
    move_gate::{MoveGate, MoveOutcome, MoveRecord},
    occupant::{ClientOccupant, ServerOccupant},
    owner::{
        DirectoryClash, DirectoryEntry, DirectoryRow, EntityDirectory, PartAlias, ServerClash,
        ServerDirectory,
    },
    query::{DragonPartBox, QueryControl, QueryHit, QueryRoute, visit_store},
    riding::{RideRefusal, RideRules, RideUndo, RidingGraph},
    section_index::{SectionIndex, SectionSeat, section_for_position},
    synced::{
        effects_server::{
            self, EFFECT_LATCH_ALL_MASK, EFFECT_LATCH_ARMADILLO_STATE,
            EFFECT_LATCH_ARMOR_STAND_FLAGS, EFFECT_LATCH_ARROW_SHAKE, EFFECT_LATCH_CAMEL_DASH,
            EFFECT_LATCH_CMD_CART_CMD, EFFECT_LATCH_CMD_CART_OUTPUT, EFFECT_LATCH_FROG_POSE,
            EFFECT_LATCH_GUARDIAN_TARGET, EFFECT_LATCH_HOOK_BITING, EFFECT_LATCH_HOOK_ENTITY,
            EFFECT_LATCH_ITEM_FRAME_ITEM, EFFECT_LATCH_MOB_DIMENSIONS, EFFECT_LATCH_NAUTILUS_DASH,
            EFFECT_LATCH_SNIFFER_STATE, EFFECT_LATCH_SULFUR_FUSE, EFFECT_LATCH_WARDEN_POSE,
            ServerEffectBodies, armor_stand_dimensions, centered_aabb, item_frame_aabb,
            painting_aabb,
        },
        family_slots::{
            default_avatar_slots, default_living_slots, read_avatar_plain, read_living_for_pack,
            read_living_plain, write_avatar_plain, write_living_plain,
        },
        identity::{IdentifiedSlotMut, IdentifiedSlotRef, IdentitySlotValue},
        receive::SyncedWireValue,
        types::{
            Identified, SlotBlockState, SlotComponent, SlotDirection, SlotDyeColor,
            SlotHumanoidArm, SlotItemStack, SlotPaintingVariant, SlotParticle, SlotParticles,
            SlotResolvableProfile, SlotValue, SyncedHeader,
        },
        write::{
            SyncedHost, SyncedJournalSink, SyncedMut, SyncedSnapshotValue, read_base_slot,
            read_plain_slot, restore_synced_slot, write_base_slot, write_plain_slot,
        },
    },
    tags::{BodyUndoTags, LiveTagsMut, TagUndoSlot},
    tick_list::{TickList, TickWalk},
};
use crate::{
    fast_hash::FxHashMap,
    lan::{
        PlayerEntity,
        player_record::PlayerBody,
        track::{
            ConnIncarnation, DataEntry, LevelAtRest, TrackKey, TrackOrder, TrackOutput,
            TrackerUndo, TrackingView,
        },
    },
};
use sunrise_items::items::ItemStack;
use sunrise_protocol::entity_data::{PaintingHolder, Value};

pub use super::synced::family_slots::{
    ArmorStandBody, ArrowBody, BoatBody, CushionBody, DisplayKindSlots, EndCrystalBody,
    ExperienceOrbBody, EyeOfEnderBody, FallingBlockBody, FireworkBody, HookBody, InteractionBody,
    ItemFrameBody, MannequinBody, MinecartBody, MinecartExtraSlots, MobSpeciesSlots,
    OminousSpawnerBody, PaintingBody, ProjectileBody, ProjectileSlots, TntBody, TridentBody,
};

pub const DISPLAY_LATCH_START_TICK: u32 = 1 << 0;
pub const DISPLAY_LATCH_INTERP_DURATION: u32 = 1 << 1;
pub const DISPLAY_LATCH_RENDER_STATE: u32 = 1 << 2;

const DISPLAY_KIND_FIRST_INDEX: u8 = DisplaySlots::FIRST_INDEX + DisplaySlots::SLOT_COUNT;

/// Moves a detached working base (a borrowed or not yet admitted entity); live bases move through `ServerEdit::set_position`.
pub fn set_working_base_position(base: &mut EntityBase, position: Vec3) {
    base.set_position_raw(position);
}

impl EntityBase {
    /// Moves an unpublished or detached base before store admission; live bases move through `ServerEdit::set_position`.
    pub fn set_unpublished_position(&mut self, position: Vec3) {
        self.set_position_raw(position);
    }
}

fn clear_synced_header(header: &mut SyncedHeader) {
    for bit in 0..SyncedHeader::BITS {
        header.clear_dirty(bit);
    }
}

fn default_mob_slots() -> MobSlots {
    MobSlots {
        data_mob_flags_id: 0,
    }
}

fn default_dragon_slots() -> EnderDragonSlots {
    EnderDragonSlots { data_phase: 10 }
}

fn default_item_slots() -> ItemEntitySlots {
    ItemEntitySlots {
        data_item: Identified::canonical(),
    }
}

fn default_display_slots() -> DisplaySlots {
    DisplaySlots {
        data_transformation_interpolation_start_delta_ticks_id: 0,
        data_transformation_interpolation_duration_id: 0,
        data_pos_rot_interpolation_duration_id: 0,
        data_translation_id: [0.0, 0.0, 0.0],
        data_scale_id: [1.0, 1.0, 1.0],
        data_left_rotation_id: [0.0, 0.0, 0.0, 1.0],
        data_right_rotation_id: [0.0, 0.0, 0.0, 1.0],
        data_billboard_render_constraints_id: 0,
        data_brightness_override_id: -1,
        data_view_range_id: 1.0,
        data_shadow_radius_id: 0.0,
        data_shadow_strength_id: 1.0,
        data_width_id: 0.0,
        data_height_id: 0.0,
        data_glow_color_override_id: -1,
    }
}

fn default_cloud_slots() -> AreaEffectCloudSlots {
    AreaEffectCloudSlots {
        data_radius: 3.0,
        data_waiting: false,
        data_particle: Identified::canonical(),
    }
}

fn default_player_slots() -> PlayerSlots {
    PlayerSlots {
        data_player_absorption_id: 0.0,
        data_score_id: 0,
        data_shoulder_parrot_left: None,
        data_shoulder_parrot_right: None,
    }
}

/// The synced slots of a player nobody has touched: what a record's inline K4 body and the store's table both start from.
pub(crate) fn default_player_synced_slots() -> PlayerSyncedSlots {
    PlayerSyncedSlots {
        header: SyncedHeader::default(),
        living: default_living_slots(),
        avatar: default_avatar_slots(),
        player: default_player_slots(),
    }
}

fn read_player_plain(synced: &PlayerSyncedSlots, index: u8) -> Option<SyncedWireValue> {
    match index {
        8..=14 => read_living_plain(&synced.living, index),
        15 | 16 => read_avatar_plain(&synced.avatar, index),
        17 => Some(read_plain_slot(&synced.player.data_player_absorption_id)),
        18 => Some(read_plain_slot(&synced.player.data_score_id)),
        19 => Some(read_plain_slot(&synced.player.data_shoulder_parrot_left)),
        20 => Some(read_plain_slot(&synced.player.data_shoulder_parrot_right)),
        _ => None,
    }
}

fn write_player_plain(
    synced: &mut PlayerSyncedSlots,
    index: u8,
    value: SyncedWireValue,
) -> Option<SyncedWireValue> {
    match index {
        8..=14 => write_living_plain(&mut synced.living, index, value),
        15 | 16 => write_avatar_plain(&mut synced.avatar, index, value),
        17 => write_plain_slot(&mut synced.player.data_player_absorption_id, value),
        18 => write_plain_slot(&mut synced.player.data_score_id, value),
        19 => write_plain_slot(&mut synced.player.data_shoulder_parrot_left, value),
        20 => write_plain_slot(&mut synced.player.data_shoulder_parrot_right, value),
        _ => None,
    }
}

fn player_particles_mut(
    synced: &mut PlayerSyncedSlots,
    index: u8,
) -> Option<IdentifiedSlotMut<'_>> {
    match index {
        10 => Some(IdentifiedSlotMut::Particles(
            &mut synced.living.data_effect_particles,
        )),
        _ => None,
    }
}

fn player_particles(synced: &PlayerSyncedSlots, index: u8) -> Option<IdentifiedSlotRef<'_>> {
    match index {
        10 => Some(IdentifiedSlotRef::Particles(
            &synced.living.data_effect_particles,
        )),
        _ => None,
    }
}

/// The tag write borrow of a record-owned cold body, outside any journal frame unless `undo` names one.
pub(crate) fn cold_tags_mut<'a>(
    cold: &'a mut ColdBase,
    undo: Option<TagUndoSlot<'a>>,
) -> LiveTagsMut<'a> {
    LiveTagsMut::new(cold.tags_mut_raw(), undo)
}

/// Puts an exact pre-frame tag set back on a record-owned cold body.
pub(crate) fn cold_restore_tags(cold: &mut ColdBase, undo: BodyUndoTags) {
    cold.restore_tags_raw(undo.0);
}

fn read_display_plain(display: &DisplaySlots, index: u8) -> Option<SyncedWireValue> {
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

fn write_display_plain(
    display: &mut DisplaySlots,
    index: u8,
    value: SyncedWireValue,
) -> Option<SyncedWireValue> {
    match index {
        8 => write_plain_slot(
            &mut display.data_transformation_interpolation_start_delta_ticks_id,
            value,
        ),
        9 => write_plain_slot(
            &mut display.data_transformation_interpolation_duration_id,
            value,
        ),
        10 => write_plain_slot(&mut display.data_pos_rot_interpolation_duration_id, value),
        11 => write_plain_slot(&mut display.data_translation_id, value),
        12 => write_plain_slot(&mut display.data_scale_id, value),
        13 => write_plain_slot(&mut display.data_left_rotation_id, value),
        14 => write_plain_slot(&mut display.data_right_rotation_id, value),
        15 => write_plain_slot(&mut display.data_billboard_render_constraints_id, value),
        16 => write_plain_slot(&mut display.data_brightness_override_id, value),
        17 => write_plain_slot(&mut display.data_view_range_id, value),
        18 => write_plain_slot(&mut display.data_shadow_radius_id, value),
        19 => write_plain_slot(&mut display.data_shadow_strength_id, value),
        20 => write_plain_slot(&mut display.data_width_id, value),
        21 => write_plain_slot(&mut display.data_height_id, value),
        22 => write_plain_slot(&mut display.data_glow_color_override_id, value),
        _ => None,
    }
}

#[derive(Clone, Debug)]
pub struct MobBody {
    synced: MobBaseSyncedSlots,
    species: Option<Box<MobSpeciesSlots>>,
    pub ai_cooldown: u32,
    pub latch_flags: u32,
}

impl Default for MobBody {
    fn default() -> Self {
        Self::new()
    }
}

impl MobBody {
    pub fn new() -> Self {
        Self {
            synced: MobBaseSyncedSlots {
                header: SyncedHeader::default(),
                living: default_living_slots(),
                mob: default_mob_slots(),
            },
            species: None,
            ai_cooldown: 0,
            latch_flags: 0,
        }
    }

    /// The mob body of `kind` with its species slots (index 16 onward) at their vanilla defaults.
    pub fn for_kind(kind: EntityTypeKey) -> Self {
        Self {
            species: MobSpeciesSlots::for_kind(kind).map(Box::new),
            ..Self::new()
        }
    }

    pub fn with_health(health: f32) -> Self {
        let mut body = Self::new();
        body.synced.living.data_health_id = health;
        body
    }

    pub fn synced(&self) -> &MobBaseSyncedSlots {
        &self.synced
    }

    pub fn living(&self) -> &LivingSlots {
        &self.synced.living
    }

    pub fn mob(&self) -> &MobSlots {
        &self.synced.mob
    }

    pub fn species(&self) -> Option<&MobSpeciesSlots> {
        self.species.as_deref()
    }

    pub fn species_mut(&mut self) -> Option<&mut MobSpeciesSlots> {
        self.species.as_deref_mut()
    }

    pub fn health(&self) -> f32 {
        self.synced.living.data_health_id
    }

    pub fn living_flags(&self) -> i8 {
        self.synced.living.data_living_entity_flags
    }

    pub fn effect_particles(&self) -> &SlotParticles {
        self.synced.living.data_effect_particles.value()
    }

    pub fn effect_ambient(&self) -> bool {
        self.synced.living.data_effect_ambience_id
    }

    pub fn arrow_count(&self) -> i32 {
        self.synced.living.data_arrow_count_id
    }

    pub fn stinger_count(&self) -> i32 {
        self.synced.living.data_stinger_count_id
    }

    pub fn sleeping_pos(&self) -> Option<[i32; 3]> {
        self.synced.living.sleeping_pos_id
    }

    pub fn mob_flags(&self) -> i8 {
        self.synced.mob.data_mob_flags_id
    }

    pub fn no_ai(&self) -> bool {
        (self.synced.mob.data_mob_flags_id & 1) != 0
    }

    pub fn left_handed(&self) -> bool {
        (self.synced.mob.data_mob_flags_id & 2) != 0
    }

    pub fn aggressive(&self) -> bool {
        (self.synced.mob.data_mob_flags_id & 4) != 0
    }

    pub fn init_health(mut self, health: f32) -> Self {
        self.synced.living.data_health_id = health;
        self
    }

    pub fn init_living_flags(mut self, flags: i8) -> Self {
        self.synced.living.data_living_entity_flags = flags;
        self
    }

    pub fn init_effect_particles(
        mut self,
        particles: Identified<SlotParticles>,
        ambient: bool,
    ) -> Self {
        self.synced.living.data_effect_particles = particles;
        self.synced.living.data_effect_ambience_id = ambient;
        self
    }

    pub fn init_arrow_count(mut self, count: i32) -> Self {
        self.synced.living.data_arrow_count_id = count;
        self
    }

    pub fn init_stinger_count(mut self, count: i32) -> Self {
        self.synced.living.data_stinger_count_id = count;
        self
    }

    pub fn init_sleeping_pos(mut self, pos: Option<[i32; 3]>) -> Self {
        self.synced.living.sleeping_pos_id = pos;
        self
    }

    pub fn init_mob_flags(mut self, flags: i8) -> Self {
        self.synced.mob.data_mob_flags_id = flags;
        self
    }

    pub fn with_species(mut self, f: impl FnOnce(&mut MobSpeciesSlots)) -> Self {
        if let Some(species) = self.species.as_deref_mut() {
            f(species);
        }
        self
    }

    fn read_plain(&self, index: u8) -> Option<SyncedWireValue> {
        match index {
            8..=14 => read_living_plain(&self.synced.living, index),
            15 => Some(read_plain_slot(&self.synced.mob.data_mob_flags_id)),
            _ => self.species.as_deref()?.read_plain(index),
        }
    }

    fn write_plain(&mut self, index: u8, value: SyncedWireValue) -> Option<SyncedWireValue> {
        match index {
            8..=14 => write_living_plain(&mut self.synced.living, index, value),
            15 => write_plain_slot(&mut self.synced.mob.data_mob_flags_id, value),
            _ => self.species.as_deref_mut()?.write_plain(index, value),
        }
    }

    fn read_for_pack(&self, index: u8) -> Option<Value> {
        match index {
            8..=14 => read_living_for_pack(&self.synced.living, index),
            15 => Some(read_plain_slot(&self.synced.mob.data_mob_flags_id)),
            _ => self.species.as_deref()?.read_for_pack(index),
        }
    }
}

#[derive(Clone, Debug)]
pub struct DragonBody {
    synced: DragonSyncedSlots,
    pub ai_cooldown: u32,
    pub latch_flags: u32,
}

impl Default for DragonBody {
    fn default() -> Self {
        Self::new()
    }
}

impl DragonBody {
    pub fn new() -> Self {
        Self {
            synced: DragonSyncedSlots {
                header: SyncedHeader::default(),
                living: default_living_slots(),
                mob: default_mob_slots(),
                dragon: default_dragon_slots(),
            },
            ai_cooldown: 0,
            latch_flags: 0,
        }
    }

    pub fn with_health(health: f32) -> Self {
        let mut body = Self::new();
        body.synced.living.data_health_id = health;
        body
    }

    pub fn synced(&self) -> &DragonSyncedSlots {
        &self.synced
    }

    pub fn living(&self) -> &LivingSlots {
        &self.synced.living
    }

    pub fn mob(&self) -> &MobSlots {
        &self.synced.mob
    }

    pub fn dragon(&self) -> &EnderDragonSlots {
        &self.synced.dragon
    }

    pub fn health(&self) -> f32 {
        self.synced.living.data_health_id
    }

    pub fn mob_flags(&self) -> i8 {
        self.synced.mob.data_mob_flags_id
    }

    pub fn phase(&self) -> i32 {
        self.synced.dragon.data_phase
    }

    pub fn init_health(mut self, health: f32) -> Self {
        self.synced.living.data_health_id = health;
        self
    }

    pub fn init_mob_flags(mut self, flags: i8) -> Self {
        self.synced.mob.data_mob_flags_id = flags;
        self
    }

    pub fn with_phase(mut self, phase: i32) -> Self {
        self.synced.dragon.data_phase = phase;
        self
    }
}

#[derive(Clone, Debug)]
pub struct ItemBody {
    synced: ItemEntitySyncedSlots,
    pub pickup_delay: i16,
}

impl Default for ItemBody {
    fn default() -> Self {
        Self::new()
    }
}

impl ItemBody {
    pub fn new() -> Self {
        Self {
            synced: ItemEntitySyncedSlots {
                header: SyncedHeader::default(),
                item: default_item_slots(),
            },
            pickup_delay: 0,
        }
    }

    pub fn with_item(item: Identified<SlotItemStack>) -> Self {
        Self {
            synced: ItemEntitySyncedSlots {
                header: SyncedHeader::default(),
                item: ItemEntitySlots { data_item: item },
            },
            pickup_delay: 0,
        }
    }

    pub fn synced(&self) -> &ItemEntitySyncedSlots {
        &self.synced
    }

    pub fn item(&self) -> &SlotItemStack {
        self.synced.item.data_item.value()
    }

    pub fn item_identified(&self) -> &Identified<SlotItemStack> {
        &self.synced.item.data_item
    }

    pub fn init_item(mut self, item: Identified<SlotItemStack>) -> Self {
        self.synced.item.data_item = item;
        self
    }

    pub fn with_pickup_delay(mut self, ticks: i16) -> Self {
        self.pickup_delay = ticks;
        self
    }
}

#[derive(Clone, Debug)]
pub struct DisplayBody {
    header: SyncedHeader,
    display: DisplaySlots,
    kind: DisplayKindSlots,
    pub latch_flags: u32,
    pub interpolation_ticks: i32,
}

impl Default for DisplayBody {
    fn default() -> Self {
        Self::new()
    }
}

impl DisplayBody {
    pub fn new() -> Self {
        Self::with_kind(DisplayKindSlots::None)
    }

    pub fn with_block() -> Self {
        Self::with_kind(DisplayKindSlots::new_block())
    }

    pub fn with_item() -> Self {
        Self::with_kind(DisplayKindSlots::new_item())
    }

    pub fn with_text() -> Self {
        Self::with_kind(DisplayKindSlots::new_text())
    }

    fn with_kind(kind: DisplayKindSlots) -> Self {
        Self {
            header: SyncedHeader::default(),
            display: default_display_slots(),
            kind,
            latch_flags: 0,
            interpolation_ticks: 0,
        }
    }

    pub fn header(&self) -> &SyncedHeader {
        &self.header
    }

    pub fn display(&self) -> &DisplaySlots {
        &self.display
    }

    pub fn kind_slots(&self) -> &DisplayKindSlots {
        &self.kind
    }

    /// The `BlockDisplay` slots; `None` for item, text and bare displays.
    pub fn block(&self) -> Option<&BlockDisplaySlots> {
        self.kind.block()
    }

    /// The `ItemDisplay` slots; `None` for block, text and bare displays.
    pub fn item(&self) -> Option<&ItemDisplaySlots> {
        self.kind.item()
    }

    /// The server-side stack an `ItemDisplay` shows; `None` when empty or not an item display.
    pub fn item_stack(&self) -> Option<&ItemStack> {
        self.kind.item_stack()
    }

    /// Replaces an `ItemDisplay`'s server-side stack; false when this is not an item display.
    pub fn set_item_stack(&mut self, stack: Option<ItemStack>) -> bool {
        self.kind.set_item_stack(stack)
    }

    /// The `TextDisplay` slots; `None` for block, item and bare displays.
    pub fn text(&self) -> Option<&TextDisplaySlots> {
        self.kind.text()
    }

    fn read_plain(&self, index: u8) -> Option<SyncedWireValue> {
        if index < DISPLAY_KIND_FIRST_INDEX {
            read_display_plain(&self.display, index)
        } else {
            self.kind.read_plain(index)
        }
    }

    fn write_plain(&mut self, index: u8, value: SyncedWireValue) -> Option<SyncedWireValue> {
        if index < DISPLAY_KIND_FIRST_INDEX {
            write_display_plain(&mut self.display, index, value)
        } else {
            self.kind.write_plain(index, value)
        }
    }

    fn identified_slot(&self, index: u8) -> Option<IdentifiedSlotRef<'_>> {
        self.kind.identified_slot(index)
    }

    fn identified_slot_mut(&mut self, index: u8) -> Option<IdentifiedSlotMut<'_>> {
        self.kind.identified_slot_mut(index)
    }

    fn read_for_pack(&self, index: u8) -> Option<Value> {
        if index < DISPLAY_KIND_FIRST_INDEX {
            read_display_plain(&self.display, index)
        } else {
            self.kind.read_for_pack(index)
        }
    }
}

#[derive(Clone, Debug)]
pub struct CloudBody {
    synced: AreaEffectCloudSyncedSlots,
    pub wait_time: i32,
}

impl Default for CloudBody {
    fn default() -> Self {
        Self::new()
    }
}

impl CloudBody {
    pub fn new() -> Self {
        Self {
            synced: AreaEffectCloudSyncedSlots {
                header: SyncedHeader::default(),
                cloud: default_cloud_slots(),
            },
            wait_time: 0,
        }
    }

    pub fn synced(&self) -> &AreaEffectCloudSyncedSlots {
        &self.synced
    }

    pub fn cloud(&self) -> &AreaEffectCloudSlots {
        &self.synced.cloud
    }

    pub fn radius(&self) -> f32 {
        self.synced.cloud.data_radius
    }

    pub fn waiting(&self) -> bool {
        self.synced.cloud.data_waiting
    }

    pub fn particle(&self) -> &SlotParticle {
        self.synced.cloud.data_particle.value()
    }

    pub fn particle_identified(&self) -> &Identified<SlotParticle> {
        &self.synced.cloud.data_particle
    }

    pub fn with_radius(mut self, radius: f32) -> Self {
        self.synced.cloud.data_radius = radius;
        self
    }

    pub fn with_waiting(mut self, waiting: bool) -> Self {
        self.synced.cloud.data_waiting = waiting;
        self
    }

    pub fn with_particle(mut self, particle: Identified<SlotParticle>) -> Self {
        self.synced.cloud.data_particle = particle;
        self
    }

    pub fn with_wait_time(mut self, ticks: i32) -> Self {
        self.wait_time = ticks;
        self
    }
}

#[derive(Clone, Debug, Default)]
pub struct EmptyBody {
    header: SyncedHeader,
}

impl EmptyBody {
    pub const fn new() -> Self {
        Self {
            header: SyncedHeader { dirty: 0 },
        }
    }

    pub const fn header(&self) -> &SyncedHeader {
        &self.header
    }
}

/// Client-side player replica synced slots (`LivingEntity` + `Avatar` + `Player`).
#[derive(Clone, Debug)]
pub struct PlayerReplicaBody {
    synced: PlayerSyncedSlots,
    pub latch_flags: u32,
}

impl Default for PlayerReplicaBody {
    fn default() -> Self {
        Self::new()
    }
}

impl PlayerReplicaBody {
    pub fn new() -> Self {
        Self {
            synced: default_player_synced_slots(),
            latch_flags: 0,
        }
    }

    pub fn living(&self) -> &LivingSlots {
        &self.synced.living
    }

    pub fn header(&self) -> &SyncedHeader {
        &self.synced.header
    }

    pub fn header_mut(&mut self) -> &mut SyncedHeader {
        &mut self.synced.header
    }

    pub fn read_plain(&self, index: u8) -> Option<SyncedWireValue> {
        read_player_plain(&self.synced, index)
    }

    pub fn write_plain(&mut self, index: u8, value: SyncedWireValue) -> Option<SyncedWireValue> {
        write_player_plain(&mut self.synced, index, value)
    }

    pub fn identified_slot(&self, index: u8) -> Option<IdentifiedSlotRef<'_>> {
        player_particles(&self.synced, index)
    }

    pub fn identified_slot_mut(&mut self, index: u8) -> Option<IdentifiedSlotMut<'_>> {
        player_particles_mut(&mut self.synced, index)
    }

    pub fn read_for_pack(&self, index: u8) -> Option<Value> {
        match index {
            8..=14 => read_living_for_pack(&self.synced.living, index),
            _ => read_player_plain(&self.synced, index),
        }
    }

    pub fn is_default_identified(&self, index: u8) -> Option<bool> {
        match index {
            10 => Some(
                self.synced
                    .living
                    .data_effect_particles
                    .is_set_to_default(&SlotParticles::canonical_default()),
            ),
            _ => None,
        }
    }
}

/// Dispatches one expression over the 20 non-mob family bodies; `$rest` holds the remaining arms.
macro_rules! family_extra {
    ($value:expr, $b:ident => $body:expr, $($rest:tt)*) => {
        match $value {
            FamilyBody::ArmorStand($b) => $body,
            FamilyBody::ItemFrame($b) => $body,
            FamilyBody::Painting($b) => $body,
            FamilyBody::FallingBlock($b) => $body,
            FamilyBody::Tnt($b) => $body,
            FamilyBody::Boat($b) => $body,
            FamilyBody::Minecart($b) => $body,
            FamilyBody::Arrow($b) => $body,
            FamilyBody::Trident($b) => $body,
            FamilyBody::Projectile($b) => $body,
            FamilyBody::Hook($b) => $body,
            FamilyBody::EndCrystal($b) => $body,
            FamilyBody::ExperienceOrb($b) => $body,
            FamilyBody::Firework($b) => $body,
            FamilyBody::EyeOfEnder($b) => $body,
            FamilyBody::Cushion($b) => $body,
            FamilyBody::Interaction($b) => $body,
            FamilyBody::OminousSpawner($b) => $body,
            FamilyBody::Mannequin($b) => $body,
            FamilyBody::PlayerReplica($b) => $body,
            $($rest)*
        }
    };
}

/// Typed per-family entity body owned by `EntityStore` alongside `EntityBase` and `ColdBase`.
#[derive(Clone, Debug)]
pub enum FamilyBody {
    Mob(MobBody),
    Dragon(DragonBody),
    Item(ItemBody),
    Display(DisplayBody),
    Cloud(CloudBody),
    Empty(EmptyBody),
    ArmorStand(Box<ArmorStandBody>),
    ItemFrame(Box<ItemFrameBody>),
    Painting(Box<PaintingBody>),
    FallingBlock(FallingBlockBody),
    Tnt(TntBody),
    Boat(BoatBody),
    Minecart(Box<MinecartBody>),
    Arrow(ArrowBody),
    Trident(TridentBody),
    Projectile(Box<ProjectileBody>),
    Hook(HookBody),
    EndCrystal(EndCrystalBody),
    ExperienceOrb(ExperienceOrbBody),
    Firework(Box<FireworkBody>),
    EyeOfEnder(Box<EyeOfEnderBody>),
    Cushion(CushionBody),
    Interaction(InteractionBody),
    OminousSpawner(Box<OminousSpawnerBody>),
    Mannequin(Box<MannequinBody>),
    PlayerReplica(Box<PlayerReplicaBody>),
}

impl FamilyBody {
    pub fn for_kind(kind: EntityTypeKey) -> Self {
        let Some(spec) = kind_spec(kind) else {
            return Self::Empty(EmptyBody::new());
        };
        let has = |class| spec.has_class(class);
        if has(ClassId::EnderDragon) {
            Self::Dragon(DragonBody::new())
        } else if has(ClassId::Mob) {
            Self::Mob(MobBody::for_kind(kind))
        } else if has(ClassId::ItemEntity) {
            Self::Item(ItemBody::new())
        } else if has(ClassId::BlockDisplay) {
            Self::Display(DisplayBody::with_block())
        } else if has(ClassId::ItemDisplay) {
            Self::Display(DisplayBody::with_item())
        } else if has(ClassId::TextDisplay) {
            Self::Display(DisplayBody::with_text())
        } else if has(ClassId::Display) {
            Self::Display(DisplayBody::new())
        } else if has(ClassId::AreaEffectCloud) {
            Self::Cloud(CloudBody::new())
        } else if has(ClassId::ArmorStand) {
            Self::ArmorStand(Box::default())
        } else if has(ClassId::ItemFrame) {
            Self::ItemFrame(Box::default())
        } else if has(ClassId::Painting) {
            Self::Painting(Box::default())
        } else if has(ClassId::FallingBlockEntity) {
            Self::FallingBlock(FallingBlockBody::new())
        } else if has(ClassId::PrimedTnt) {
            Self::Tnt(TntBody::new())
        } else if has(ClassId::AbstractBoat) {
            Self::Boat(BoatBody::new())
        } else if has(ClassId::AbstractMinecart) {
            Self::Minecart(Box::new(MinecartBody::for_kind(kind)))
        } else if has(ClassId::ThrownTrident) {
            Self::Trident(TridentBody::new())
        } else if has(ClassId::AbstractArrow) {
            Self::Arrow(ArrowBody::for_kind(kind))
        } else if has(ClassId::Fireball)
            || has(ClassId::WitherSkull)
            || has(ClassId::ThrowableItemProjectile)
        {
            Self::Projectile(Box::new(ProjectileBody::for_kind(kind).expect(
                "projectile kind with class slots must map in ProjectileBody::for_kind",
            )))
        } else if has(ClassId::FishingHook) {
            Self::Hook(HookBody::new())
        } else if has(ClassId::EndCrystal) {
            Self::EndCrystal(EndCrystalBody::new())
        } else if has(ClassId::ExperienceOrb) {
            Self::ExperienceOrb(ExperienceOrbBody::new())
        } else if has(ClassId::FireworkRocketEntity) {
            Self::Firework(Box::default())
        } else if has(ClassId::EyeOfEnder) {
            Self::EyeOfEnder(Box::default())
        } else if has(ClassId::Cushion) {
            Self::Cushion(CushionBody::new())
        } else if has(ClassId::Interaction) {
            Self::Interaction(InteractionBody::new())
        } else if has(ClassId::OminousItemSpawner) {
            Self::OminousSpawner(Box::default())
        } else if has(ClassId::Mannequin) {
            Self::Mannequin(Box::default())
        } else if has(ClassId::Player) {
            Self::PlayerReplica(Box::default())
        } else {
            Self::Empty(EmptyBody::new())
        }
    }

    pub fn header(&self) -> &SyncedHeader {
        family_extra!(self, b => b.header(),
            Self::Mob(b) => &b.synced.header,
            Self::Dragon(b) => &b.synced.header,
            Self::Item(b) => &b.synced.header,
            Self::Display(b) => &b.header,
            Self::Cloud(b) => &b.synced.header,
            Self::Empty(b) => &b.header,
        )
    }

    fn header_mut(&mut self) -> &mut SyncedHeader {
        family_extra!(self, b => b.header_mut(),
            Self::Mob(b) => &mut b.synced.header,
            Self::Dragon(b) => &mut b.synced.header,
            Self::Item(b) => &mut b.synced.header,
            Self::Display(b) => &mut b.header,
            Self::Cloud(b) => &mut b.synced.header,
            Self::Empty(b) => &mut b.header,
        )
    }

    pub fn living(&self) -> Option<&LivingSlots> {
        match self {
            Self::Mob(b) => Some(&b.synced.living),
            Self::Dragon(b) => Some(&b.synced.living),
            Self::ArmorStand(b) => Some(b.living()),
            Self::Mannequin(b) => Some(b.living()),
            Self::PlayerReplica(b) => Some(b.living()),
            _ => None,
        }
    }

    pub fn mob(&self) -> Option<&MobSlots> {
        match self {
            Self::Mob(b) => Some(&b.synced.mob),
            Self::Dragon(b) => Some(&b.synced.mob),
            _ => None,
        }
    }

    pub fn dragon(&self) -> Option<&EnderDragonSlots> {
        match self {
            Self::Dragon(b) => Some(&b.synced.dragon),
            _ => None,
        }
    }

    pub fn item(&self) -> Option<&ItemEntitySlots> {
        match self {
            Self::Item(b) => Some(&b.synced.item),
            _ => None,
        }
    }

    pub fn display(&self) -> Option<&DisplaySlots> {
        match self {
            Self::Display(b) => Some(&b.display),
            _ => None,
        }
    }

    pub fn display_body(&self) -> Option<&DisplayBody> {
        match self {
            Self::Display(b) => Some(b),
            _ => None,
        }
    }

    pub fn cloud(&self) -> Option<&AreaEffectCloudSlots> {
        match self {
            Self::Cloud(b) => Some(&b.synced.cloud),
            _ => None,
        }
    }

    pub fn mob_species(&self) -> Option<&MobSpeciesSlots> {
        match self {
            Self::Mob(b) => b.species(),
            _ => None,
        }
    }

    pub fn health(&self) -> Option<f32> {
        self.living().map(|living| living.data_health_id)
    }

    pub fn is_dead_or_dying(&self) -> bool {
        self.health().is_some_and(|health| health <= 0.0)
    }

    pub fn no_ai(&self) -> bool {
        self.mob()
            .is_some_and(|mob| (mob.data_mob_flags_id & 1) != 0)
    }

    pub fn left_handed(&self) -> bool {
        self.mob()
            .is_some_and(|mob| (mob.data_mob_flags_id & 2) != 0)
    }

    pub fn aggressive(&self) -> bool {
        self.mob()
            .is_some_and(|mob| (mob.data_mob_flags_id & 4) != 0)
    }

    pub fn mob_flags(&self) -> Option<i8> {
        self.mob().map(|mob| mob.data_mob_flags_id)
    }

    pub fn living_flags(&self) -> Option<i8> {
        self.living().map(|living| living.data_living_entity_flags)
    }

    pub fn sleeping_pos(&self) -> Option<[i32; 3]> {
        self.living().and_then(|living| living.sleeping_pos_id)
    }

    pub fn arrow_count(&self) -> Option<i32> {
        self.living().map(|living| living.data_arrow_count_id)
    }

    pub fn stinger_count(&self) -> Option<i32> {
        self.living().map(|living| living.data_stinger_count_id)
    }

    pub fn effect_particles(&self) -> Option<&SlotParticles> {
        self.living()
            .map(|living| living.data_effect_particles.value())
    }

    pub fn effect_ambient(&self) -> Option<bool> {
        self.living().map(|living| living.data_effect_ambience_id)
    }

    pub fn vehicle(&self) -> Option<&VehicleEntitySlots> {
        match self {
            Self::Boat(b) => Some(b.vehicle()),
            Self::Minecart(b) => Some(b.vehicle()),
            _ => None,
        }
    }

    pub fn mob_body(&self) -> Option<&MobBody> {
        match self {
            Self::Mob(b) => Some(b),
            _ => None,
        }
    }

    pub fn dragon_body(&self) -> Option<&DragonBody> {
        match self {
            Self::Dragon(b) => Some(b),
            _ => None,
        }
    }

    pub fn item_body(&self) -> Option<&ItemBody> {
        match self {
            Self::Item(b) => Some(b),
            _ => None,
        }
    }

    pub fn cloud_body(&self) -> Option<&CloudBody> {
        match self {
            Self::Cloud(b) => Some(b),
            _ => None,
        }
    }

    pub fn armor_stand_body(&self) -> Option<&ArmorStandBody> {
        match self {
            Self::ArmorStand(b) => Some(b),
            _ => None,
        }
    }

    pub fn item_frame_body(&self) -> Option<&ItemFrameBody> {
        match self {
            Self::ItemFrame(b) => Some(b),
            _ => None,
        }
    }

    pub fn painting_body(&self) -> Option<&PaintingBody> {
        match self {
            Self::Painting(b) => Some(b),
            _ => None,
        }
    }

    pub fn falling_block_body(&self) -> Option<&FallingBlockBody> {
        match self {
            Self::FallingBlock(b) => Some(b),
            _ => None,
        }
    }

    pub fn tnt_body(&self) -> Option<&TntBody> {
        match self {
            Self::Tnt(b) => Some(b),
            _ => None,
        }
    }

    pub fn boat_body(&self) -> Option<&BoatBody> {
        match self {
            Self::Boat(b) => Some(b),
            _ => None,
        }
    }

    pub fn minecart_body(&self) -> Option<&MinecartBody> {
        match self {
            Self::Minecart(b) => Some(b),
            _ => None,
        }
    }

    pub fn arrow_body(&self) -> Option<&ArrowBody> {
        match self {
            Self::Arrow(b) => Some(b),
            _ => None,
        }
    }

    pub fn trident_body(&self) -> Option<&TridentBody> {
        match self {
            Self::Trident(b) => Some(b),
            _ => None,
        }
    }

    pub fn projectile_body(&self) -> Option<&ProjectileBody> {
        match self {
            Self::Projectile(b) => Some(b),
            _ => None,
        }
    }

    pub fn hook_body(&self) -> Option<&HookBody> {
        match self {
            Self::Hook(b) => Some(b),
            _ => None,
        }
    }

    pub fn end_crystal_body(&self) -> Option<&EndCrystalBody> {
        match self {
            Self::EndCrystal(b) => Some(b),
            _ => None,
        }
    }

    pub fn experience_orb_body(&self) -> Option<&ExperienceOrbBody> {
        match self {
            Self::ExperienceOrb(b) => Some(b),
            _ => None,
        }
    }

    pub fn firework_body(&self) -> Option<&FireworkBody> {
        match self {
            Self::Firework(b) => Some(b),
            _ => None,
        }
    }

    pub fn eye_of_ender_body(&self) -> Option<&EyeOfEnderBody> {
        match self {
            Self::EyeOfEnder(b) => Some(b),
            _ => None,
        }
    }

    pub fn cushion_body(&self) -> Option<&CushionBody> {
        match self {
            Self::Cushion(b) => Some(b),
            _ => None,
        }
    }

    pub fn interaction_body(&self) -> Option<&InteractionBody> {
        match self {
            Self::Interaction(b) => Some(b),
            _ => None,
        }
    }

    pub fn ominous_spawner_body(&self) -> Option<&OminousSpawnerBody> {
        match self {
            Self::OminousSpawner(b) => Some(b),
            _ => None,
        }
    }

    pub fn mannequin_body(&self) -> Option<&MannequinBody> {
        match self {
            Self::Mannequin(b) => Some(b),
            _ => None,
        }
    }

    pub fn item_slot(&self) -> Option<&SlotItemStack> {
        self.item_body().map(ItemBody::item)
    }

    pub fn orb_value(&self) -> Option<i32> {
        self.experience_orb_body().map(ExperienceOrbBody::value)
    }

    pub fn painting_facing(&self) -> Option<SlotDirection> {
        self.painting_body().map(PaintingBody::facing)
    }

    pub fn painting_variant(&self) -> Option<&SlotPaintingVariant> {
        self.painting_body().map(PaintingBody::variant)
    }

    pub fn cushion_color(&self) -> Option<SlotDyeColor> {
        self.cushion_body().map(CushionBody::color)
    }

    pub fn item_frame_facing(&self) -> Option<SlotDirection> {
        self.item_frame_body().map(ItemFrameBody::facing)
    }

    pub fn item_frame_rotation(&self) -> Option<i32> {
        self.item_frame_body().map(ItemFrameBody::rotation)
    }

    pub fn item_frame_item(&self) -> Option<&SlotItemStack> {
        self.item_frame_body().map(ItemFrameBody::item)
    }

    pub fn armor_stand_client_flags(&self) -> Option<i8> {
        self.armor_stand_body().map(ArmorStandBody::client_flags)
    }

    pub fn armor_stand_poses(&self) -> Option<[[f32; 3]; 6]> {
        self.armor_stand_body().map(ArmorStandBody::poses)
    }

    pub fn projectile_item(&self) -> Option<&SlotItemStack> {
        self.projectile_body().and_then(ProjectileBody::item)
    }

    pub fn wither_dangerous(&self) -> Option<bool> {
        self.projectile_body()
            .and_then(ProjectileBody::wither_dangerous)
    }

    pub fn arrow_flags(&self) -> Option<i8> {
        match self {
            Self::Arrow(b) => Some(b.flags()),
            Self::Trident(b) => Some(b.flags()),
            _ => None,
        }
    }

    pub fn arrow_pierce(&self) -> Option<i8> {
        match self {
            Self::Arrow(b) => Some(b.pierce_level()),
            Self::Trident(b) => Some(b.pierce_level()),
            _ => None,
        }
    }

    pub fn arrow_in_ground(&self) -> Option<bool> {
        match self {
            Self::Arrow(b) => Some(b.in_ground()),
            Self::Trident(b) => Some(b.in_ground()),
            _ => None,
        }
    }

    pub fn arrow_effect_color(&self) -> Option<i32> {
        self.arrow_body().and_then(ArrowBody::effect_color)
    }

    pub fn trident_loyalty(&self) -> Option<i8> {
        self.trident_body().map(TridentBody::loyalty)
    }

    pub fn trident_foil(&self) -> Option<bool> {
        self.trident_body().map(TridentBody::foil)
    }

    pub fn falling_start_pos(&self) -> Option<[i32; 3]> {
        self.falling_block_body().map(FallingBlockBody::start_pos)
    }

    pub fn tnt_fuse(&self) -> Option<i32> {
        self.tnt_body().map(TntBody::fuse)
    }

    pub fn tnt_block_state(&self) -> Option<SlotBlockState> {
        self.tnt_body().map(TntBody::block_state)
    }

    pub fn boat_hurt(&self) -> Option<(i32, i32)> {
        self.boat_body().map(|b| (b.hurt_time(), b.hurt_dir()))
    }

    pub fn boat_damage(&self) -> Option<f32> {
        self.boat_body().map(BoatBody::damage)
    }

    pub fn boat_bubble_time(&self) -> Option<i32> {
        self.boat_body().map(BoatBody::bubble_time)
    }

    pub fn boat_paddling(&self) -> Option<[bool; 2]> {
        self.boat_body().map(BoatBody::paddling)
    }

    pub fn minecart_hurt(&self) -> Option<(i32, i32)> {
        self.minecart_body().map(|b| (b.hurt_time(), b.hurt_dir()))
    }

    pub fn minecart_damage(&self) -> Option<f32> {
        self.minecart_body().map(MinecartBody::damage)
    }

    pub fn minecart_fuel(&self) -> Option<bool> {
        self.minecart_body().and_then(MinecartBody::fuel)
    }

    pub fn minecart_custom_display(&self) -> Option<SlotBlockState> {
        self.minecart_body().and_then(MinecartBody::custom_display)
    }

    pub fn minecart_display_offset(&self) -> Option<i32> {
        self.minecart_body().map(MinecartBody::display_offset)
    }

    pub fn minecart_command(&self) -> Option<&str> {
        self.minecart_body().and_then(MinecartBody::command)
    }

    pub fn minecart_output(&self) -> Option<&SlotComponent> {
        self.minecart_body().and_then(MinecartBody::last_output)
    }

    pub fn firework_item(&self) -> Option<&SlotItemStack> {
        self.firework_body().map(FireworkBody::item)
    }

    pub fn firework_attached_to(&self) -> Option<u32> {
        self.firework_body().and_then(FireworkBody::attached_to)
    }

    pub fn firework_angled(&self) -> Option<bool> {
        self.firework_body().map(FireworkBody::shot_at_angle)
    }

    pub fn hook_hooked_in(&self) -> Option<u32> {
        self.hook_body().and_then(HookBody::hooked_in)
    }

    pub fn hook_hooked_entity_raw(&self) -> Option<i32> {
        self.hook_body().map(HookBody::hooked_entity_raw)
    }

    pub fn hook_biting(&self) -> Option<bool> {
        self.hook_body().map(HookBody::biting)
    }

    pub fn ominous_item(&self) -> Option<&SlotItemStack> {
        self.ominous_spawner_body().map(OminousSpawnerBody::item)
    }

    pub fn interaction_dims(&self) -> Option<(f32, f32)> {
        self.interaction_body().map(InteractionBody::dims)
    }

    pub fn interaction_response(&self) -> Option<bool> {
        self.interaction_body().map(InteractionBody::response)
    }

    pub fn dragon_phase(&self) -> Option<i32> {
        self.dragon_body().map(DragonBody::phase)
    }

    pub fn crystal_beam(&self) -> Option<[i32; 3]> {
        self.end_crystal_body()
            .and_then(EndCrystalBody::beam_target)
    }

    pub fn crystal_show_bottom(&self) -> Option<bool> {
        self.end_crystal_body().map(EndCrystalBody::show_bottom)
    }

    pub fn cloud_radius(&self) -> Option<f32> {
        self.cloud_body().map(CloudBody::radius)
    }

    pub fn cloud_waiting(&self) -> Option<bool> {
        self.cloud_body().map(CloudBody::waiting)
    }

    pub fn cloud_particle(&self) -> Option<&SlotParticle> {
        self.cloud_body().map(CloudBody::particle)
    }

    pub fn eye_item(&self) -> Option<&SlotItemStack> {
        self.eye_of_ender_body().map(EyeOfEnderBody::item)
    }

    pub fn mannequin_profile(&self) -> Option<&SlotResolvableProfile> {
        self.mannequin_body().map(MannequinBody::profile)
    }

    pub fn mannequin_immovable(&self) -> Option<bool> {
        self.mannequin_body().map(MannequinBody::immovable)
    }

    pub fn mannequin_description(&self) -> Option<&SlotComponent> {
        self.mannequin_body().and_then(MannequinBody::description)
    }

    pub fn mannequin_main_hand(&self) -> Option<SlotHumanoidArm> {
        self.mannequin_body().map(MannequinBody::main_hand)
    }

    pub fn mannequin_model_customisation(&self) -> Option<i8> {
        self.mannequin_body()
            .map(MannequinBody::model_customisation)
    }

    /// The server-side `on_set` latches this body has raised since the tracker last consumed them.
    pub fn latch_flags(&self) -> u32 {
        self.latch_flags_ref().copied().unwrap_or(0)
    }

    fn set_latch_flags(&mut self, flags: u32) {
        if let Some(latch) = self.latch_flags_mut() {
            *latch = flags;
        }
    }

    fn latch_flags_ref(&self) -> Option<&u32> {
        family_extra!(self, b => Some(&b.latch_flags),
            Self::Mob(b) => Some(&b.latch_flags),
            Self::Dragon(b) => Some(&b.latch_flags),
            Self::Display(b) => Some(&b.latch_flags),
            Self::Item(_) | Self::Cloud(_) | Self::Empty(_) => None,
        )
    }

    fn latch_flags_mut(&mut self) -> Option<&mut u32> {
        family_extra!(self, b => Some(&mut b.latch_flags),
            Self::Mob(b) => Some(&mut b.latch_flags),
            Self::Dragon(b) => Some(&mut b.latch_flags),
            Self::Display(b) => Some(&mut b.latch_flags),
            Self::Item(_) | Self::Cloud(_) | Self::Empty(_) => None,
        )
    }

    fn read_plain(&self, index: u8) -> Option<SyncedWireValue> {
        family_extra!(self, b => b.read_plain(index),
            Self::Mob(b) => b.read_plain(index),
            Self::Dragon(b) => match index {
                8..=14 => read_living_plain(&b.synced.living, index),
                15 => Some(read_plain_slot(&b.synced.mob.data_mob_flags_id)),
                16 => Some(read_plain_slot(&b.synced.dragon.data_phase)),
                _ => None,
            },
            Self::Display(b) => b.read_plain(index),
            Self::Cloud(b) => match index {
                8 => Some(read_plain_slot(&b.synced.cloud.data_radius)),
                9 => Some(read_plain_slot(&b.synced.cloud.data_waiting)),
                _ => None,
            },
            Self::Item(_) | Self::Empty(_) => None,
        )
    }

    fn write_plain(&mut self, index: u8, value: SyncedWireValue) -> Option<SyncedWireValue> {
        family_extra!(self, b => b.write_plain(index, value),
            Self::Mob(b) => b.write_plain(index, value),
            Self::Dragon(b) => match index {
                8..=14 => write_living_plain(&mut b.synced.living, index, value),
                15 => write_plain_slot(&mut b.synced.mob.data_mob_flags_id, value),
                16 => write_plain_slot(&mut b.synced.dragon.data_phase, value),
                _ => None,
            },
            Self::Display(b) => b.write_plain(index, value),
            Self::Cloud(b) => match index {
                8 => write_plain_slot(&mut b.synced.cloud.data_radius, value),
                9 => write_plain_slot(&mut b.synced.cloud.data_waiting, value),
                _ => None,
            },
            Self::Item(_) | Self::Empty(_) => None,
        )
    }

    /// The wire value of class slot `index` (8 onward, plain or identity) as the tracker packs it.
    pub fn read_slot_for_pack(&self, index: u8) -> Option<Value> {
        family_extra!(self, b => b.read_for_pack(index),
            Self::Mob(b) => b.read_for_pack(index),
            Self::Dragon(b) => match index {
                8..=14 => read_living_for_pack(&b.synced.living, index),
                _ => self.read_plain(index),
            },
            Self::Item(b) => match index {
                8 => Some(b.synced.item.data_item.value().to_wire()),
                _ => None,
            },
            Self::Display(b) => b.read_for_pack(index),
            Self::Cloud(b) => match index {
                10 => Some(b.synced.cloud.data_particle.value().to_wire()),
                _ => self.read_plain(index),
            },
            Self::Empty(_) => None,
        )
    }

    /// `Some(true)` iff identity slot `index` still holds its initial default object; `None` for any other slot.
    pub fn is_default_identified(&self, index: u8) -> Option<bool> {
        family_extra!(self, b => b.is_default_identified(index),
            Self::Mob(_) | Self::Dragon(_) => match index {
                10 => Some(
                    self.living()?
                        .data_effect_particles
                        .is_set_to_default(&SlotParticles::canonical_default()),
                ),
                _ => None,
            },
            Self::Item(b) => match index {
                8 => Some(
                    b.synced
                        .item
                        .data_item
                        .is_set_to_default(&SlotItemStack::canonical_default()),
                ),
                _ => None,
            },
            Self::Display(b) => b.kind.is_default_identified(index),
            Self::Cloud(b) => match index {
                10 => Some(
                    b.synced
                        .cloud
                        .data_particle
                        .is_set_to_default(&SlotParticle::canonical_default()),
                ),
                _ => None,
            },
            Self::Empty(_) => None,
        )
    }

    fn identified_slot(&self, index: u8) -> Option<IdentifiedSlotRef<'_>> {
        family_extra!(self, b => b.identified_slot(index),
            Self::Mob(b) => match index {
                10 => Some(IdentifiedSlotRef::Particles(&b.synced.living.data_effect_particles)),
                _ => None,
            },
            Self::Dragon(b) => match index {
                10 => Some(IdentifiedSlotRef::Particles(&b.synced.living.data_effect_particles)),
                _ => None,
            },
            Self::Item(b) => match index {
                8 => Some(IdentifiedSlotRef::ItemStack(&b.synced.item.data_item)),
                _ => None,
            },
            Self::Display(b) => b.identified_slot(index),
            Self::Cloud(b) => match index {
                10 => Some(IdentifiedSlotRef::Particle(&b.synced.cloud.data_particle)),
                _ => None,
            },
            Self::Empty(_) => None,
        )
    }

    fn identified_slot_mut(&mut self, index: u8) -> Option<IdentifiedSlotMut<'_>> {
        family_extra!(self, b => b.identified_slot_mut(index),
            Self::Mob(b) => match index {
                10 => Some(IdentifiedSlotMut::Particles(
                    &mut b.synced.living.data_effect_particles,
                )),
                _ => None,
            },
            Self::Dragon(b) => match index {
                10 => Some(IdentifiedSlotMut::Particles(
                    &mut b.synced.living.data_effect_particles,
                )),
                _ => None,
            },
            Self::Item(b) => match index {
                8 => Some(IdentifiedSlotMut::ItemStack(&mut b.synced.item.data_item)),
                _ => None,
            },
            Self::Display(b) => b.identified_slot_mut(index),
            Self::Cloud(b) => match index {
                10 => Some(IdentifiedSlotMut::Particle(&mut b.synced.cloud.data_particle)),
                _ => None,
            },
            Self::Empty(_) => None,
        )
    }

    fn unsynced_snapshot(&self) -> UnsyncedBodySnapshot {
        match self {
            Self::Mob(b) => UnsyncedBodySnapshot::Mob {
                ai_cooldown: b.ai_cooldown,
            },
            Self::Dragon(b) => UnsyncedBodySnapshot::Dragon {
                ai_cooldown: b.ai_cooldown,
            },
            Self::Item(b) => UnsyncedBodySnapshot::Item {
                pickup_delay: b.pickup_delay,
            },
            Self::Display(b) => UnsyncedBodySnapshot::Display {
                interpolation_ticks: b.interpolation_ticks,
            },
            Self::Cloud(b) => UnsyncedBodySnapshot::Cloud {
                wait_time: b.wait_time,
            },
            _ => UnsyncedBodySnapshot::Empty,
        }
    }

    fn restore_unsynced_snapshot(&mut self, before: UnsyncedBodySnapshot) {
        match (self, before) {
            (Self::Mob(b), UnsyncedBodySnapshot::Mob { ai_cooldown }) => {
                b.ai_cooldown = ai_cooldown;
            }
            (Self::Dragon(b), UnsyncedBodySnapshot::Dragon { ai_cooldown }) => {
                b.ai_cooldown = ai_cooldown;
            }
            (Self::Item(b), UnsyncedBodySnapshot::Item { pickup_delay }) => {
                b.pickup_delay = pickup_delay;
            }
            (
                Self::Display(b),
                UnsyncedBodySnapshot::Display {
                    interpolation_ticks,
                },
            ) => {
                b.interpolation_ticks = interpolation_ticks;
            }
            (Self::Cloud(b), UnsyncedBodySnapshot::Cloud { wait_time }) => {
                b.wait_time = wait_time;
            }
            _ => {}
        }
    }
}

/// Level-bound player synced body cell owned by `EntityStore` for `ServerOccupant::Player`.
#[derive(Debug)]
pub struct PlayerSyncedBody {
    base: SyncedBase,
    cold: ColdBase,
    synced: PlayerSyncedSlots,
    position: Vec3,
    yaw: f32,
    pitch: f32,
    portal_cooldown: i32,
}

impl Default for PlayerSyncedBody {
    fn default() -> Self {
        Self::new()
    }
}

impl PlayerSyncedBody {
    pub fn new() -> Self {
        Self::with_cold(ColdBase::new())
    }

    pub fn with_health(health: f32) -> Self {
        Self::with_health_and_cold(health, ColdBase::new())
    }

    /// Constructs an unpublished player body holding an initial cold state before store admission.
    pub fn with_cold(cold: ColdBase) -> Self {
        Self {
            base: SyncedBase::default(),
            cold,
            synced: default_player_synced_slots(),
            position: Vec3::ZERO,
            yaw: 0.0,
            pitch: 0.0,
            portal_cooldown: 0,
        }
    }

    /// Constructs an unpublished player body with initial health and cold state before store admission.
    pub fn with_health_and_cold(health: f32, cold: ColdBase) -> Self {
        let mut body = Self::with_cold(cold);
        body.synced.living.data_health_id = health;
        body
    }

    pub fn with_pose(mut self, position: Vec3, yaw: f32, pitch: f32) -> Self {
        self.position = position;
        self.yaw = yaw;
        self.pitch = pitch;
        self
    }

    pub fn synced_base(&self) -> &SyncedBase {
        &self.base
    }

    pub fn cold(&self) -> &ColdBase {
        &self.cold
    }

    pub fn synced_slots(&self) -> &PlayerSyncedSlots {
        &self.synced
    }

    pub fn health(&self) -> f32 {
        self.synced.living.data_health_id
    }

    pub fn score(&self) -> i32 {
        self.synced.player.data_score_id
    }

    pub fn is_dead_or_dying(&self) -> bool {
        self.synced.living.data_health_id <= 0.0
    }

    pub const fn position(&self) -> Vec3 {
        self.position
    }

    pub const fn yaw(&self) -> f32 {
        self.yaw
    }

    pub const fn pitch(&self) -> f32 {
        self.pitch
    }

    pub const fn portal_cooldown(&self) -> i32 {
        self.portal_cooldown
    }

    fn read_plain(&self, index: u8) -> Option<SyncedWireValue> {
        read_player_plain(&self.synced, index)
    }

    fn write_plain(&mut self, index: u8, value: SyncedWireValue) -> Option<SyncedWireValue> {
        write_player_plain(&mut self.synced, index, value)
    }

    fn identified_slot(&self, index: u8) -> Option<IdentifiedSlotRef<'_>> {
        player_particles(&self.synced, index)
    }

    fn unsynced_snapshot(&self) -> UnsyncedPlayerSnapshot {
        UnsyncedPlayerSnapshot {
            position: self.position,
            yaw: self.yaw,
            pitch: self.pitch,
            portal_cooldown: self.portal_cooldown,
        }
    }

    fn restore_unsynced_snapshot(&mut self, before: UnsyncedPlayerSnapshot) {
        self.position = before.position;
        self.yaw = before.yaw;
        self.pitch = before.pitch;
        self.portal_cooldown = before.portal_cooldown;
    }

    fn identified_slot_mut(&mut self, index: u8) -> Option<IdentifiedSlotMut<'_>> {
        player_particles_mut(&mut self.synced, index)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Notice<O: Occupant> {
    Joined {
        at: O,
        id: EntityId,
        kind: EntityTypeKey,
    },
    Left {
        at: O,
        id: EntityId,
        reason: RemovalReason,
    },
    Moved {
        at: O,
        from: Vec3,
        to: Vec3,
        section_changed: bool,
    },
    Rode {
        rider: O,
        vehicle: Option<O>,
    },
    Ticking {
        at: O,
        active: bool,
    },
}

#[derive(Clone, Debug)]
pub struct Notices<O: Occupant> {
    staged: Vec<Notice<O>>,
    released: Vec<Notice<O>>,
}

impl<O: Occupant> Default for Notices<O> {
    fn default() -> Self {
        Self::new()
    }
}

impl<O: Occupant> Notices<O> {
    pub const fn new() -> Self {
        Self {
            staged: Vec::new(),
            released: Vec::new(),
        }
    }

    #[inline]
    pub fn mark(&self) -> usize {
        self.staged.len()
    }

    pub fn push_staged(&mut self, notice: Notice<O>) {
        self.staged.push(notice);
    }

    pub fn push_released(&mut self, notice: Notice<O>) {
        self.released.push(notice);
    }

    pub fn abort_to(&mut self, mark: usize) {
        self.staged.truncate(mark);
    }

    pub fn release_at_root_commit(&mut self) {
        self.released.append(&mut self.staged);
    }

    #[inline]
    pub fn staged(&self) -> &[Notice<O>] {
        &self.staged
    }

    #[inline]
    pub fn released(&self) -> &[Notice<O>] {
        &self.released
    }

    pub fn drain_released(&mut self) -> std::vec::Drain<'_, Notice<O>> {
        self.released.drain(..)
    }

    fn take_staged_from(&mut self, mark: usize) -> Vec<Notice<O>> {
        self.staged.split_off(mark)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CompactionReport {
    pub base_slots: usize,
    pub cold_slots: usize,
    pub bounds_slots: usize,
    pub body_slots: usize,
    pub section_tombstones: usize,
    pub tick_entries: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemovedEntity {
    pub key: EntityKey,
    pub id: EntityId,
    pub kind: EntityTypeKey,
    pub reason: RemovalReason,
    pub seat: Option<SectionSeat>,
    pub tick: Option<u32>,
}

/// Why player-body admission or retirement was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerBodyError {
    AlreadyRegistered(PlayerBody),
    NotRegistered(PlayerBody),
}

impl fmt::Display for PlayerBodyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRegistered(body) => write!(f, "player body {body:?} already registered"),
            Self::NotRegistered(body) => write!(f, "player body {body:?} is not registered"),
        }
    }
}

impl std::error::Error for PlayerBodyError {}

#[derive(Clone, Debug)]
struct PendingRemoval {
    key: EntityKey,
    directory: Option<DirectoryRow>,
    part_aliases: Vec<(EntityId, PartAlias)>,
}

const NOT_DENSE: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SparseState {
    Vacant,
    Occupied(u32),
    PendingFree,
}

#[derive(Clone, Copy, Debug)]
struct SparseSlot {
    r#gen: u32,
    state: SparseState,
}

#[derive(Clone, Debug)]
struct SplitColumn<T> {
    sparse: Vec<SparseSlot>,
    values: Vec<T>,
    dense_keys: Vec<EntityKey>,
    free_list: Vec<u32>,
    pending_free: Vec<u32>,
    len: usize,
}

impl<T> SplitColumn<T> {
    const fn new() -> Self {
        Self {
            sparse: Vec::new(),
            values: Vec::new(),
            dense_keys: Vec::new(),
            free_list: Vec::new(),
            pending_free: Vec::new(),
            len: 0,
        }
    }

    #[inline]
    const fn len(&self) -> usize {
        self.len
    }

    #[inline]
    const fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn alloc(&mut self, value: T) -> EntityKey {
        let dense_idx = u32::try_from(self.values.len()).expect("SplitColumn dense index overflow");
        if let Some(slot_idx) = self.free_list.pop() {
            let slot = &mut self.sparse[slot_idx as usize];
            debug_assert_eq!(slot.state, SparseState::Vacant);
            let key = EntityKey::from_parts(slot_idx, slot.r#gen);
            slot.state = SparseState::Occupied(dense_idx);
            self.values.push(value);
            self.dense_keys.push(key);
            self.len += 1;
            return key;
        }
        let slot_idx = u32::try_from(self.sparse.len()).expect("SplitColumn slot index overflow");
        let r#gen = 1;
        let key = EntityKey::from_parts(slot_idx, r#gen);
        self.sparse.push(SparseSlot {
            r#gen,
            state: SparseState::Occupied(dense_idx),
        });
        self.values.push(value);
        self.dense_keys.push(key);
        self.len += 1;
        key
    }

    #[inline]
    fn dense_index(&self, key: EntityKey) -> Option<usize> {
        let slot = self.sparse.get(key.slot() as usize)?;
        if slot.r#gen != key.r#gen() {
            return None;
        }
        match slot.state {
            SparseState::Occupied(dense_idx) => Some(dense_idx as usize),
            SparseState::Vacant | SparseState::PendingFree => None,
        }
    }

    #[inline]
    fn get(&self, key: EntityKey) -> Option<&T> {
        let dense_idx = self.dense_index(key)?;
        self.values.get(dense_idx)
    }

    #[inline]
    fn get_mut(&mut self, key: EntityKey) -> Option<&mut T> {
        let dense_idx = self.dense_index(key)?;
        self.values.get_mut(dense_idx)
    }

    fn split_around_mut(&mut self, key: EntityKey) -> Option<(&mut T, SplitColumnView<'_, T>)> {
        let active_dense = self.dense_index(key)?;
        let (before, rest) = self.values.split_at_mut(active_dense);
        let (active, after) = rest.split_first_mut()?;
        Some((
            active,
            SplitColumnView {
                sparse: &self.sparse,
                dense_keys: &self.dense_keys,
                before,
                after,
                active_dense,
            },
        ))
    }

    fn remove(&mut self, key: EntityKey, barrier: &StoreBarrier) -> Option<T> {
        let idx = key.slot() as usize;
        let slot = self.sparse.get(idx)?;
        if slot.r#gen != key.r#gen() {
            return None;
        }
        let SparseState::Occupied(dense_idx) = slot.state else {
            return None;
        };
        let pos = dense_idx as usize;
        let removed = self.values.swap_remove(pos);
        self.dense_keys.swap_remove(pos);
        if pos < self.dense_keys.len() {
            let moved_key = self.dense_keys[pos];
            self.sparse[moved_key.slot() as usize].state = SparseState::Occupied(dense_idx);
        }
        let can_compact = barrier.can_compact();
        let slot = &mut self.sparse[idx];
        slot.state = if can_compact {
            SparseState::Vacant
        } else {
            SparseState::PendingFree
        };
        self.len -= 1;
        if can_compact {
            if let Some(next_gen) = slot.r#gen.checked_add(1) {
                slot.r#gen = next_gen;
                self.free_list.push(key.slot());
            }
        } else {
            self.pending_free.push(key.slot());
        }
        Some(removed)
    }

    #[inline]
    fn needs_compact(&self) -> bool {
        !self.pending_free.is_empty()
    }

    fn compact(&mut self, barrier: &StoreBarrier) -> Result<usize, BarrierActive> {
        barrier.check_compact()?;
        let mut reclaimed = 0;
        for slot_idx in self.pending_free.drain(..) {
            let slot = &mut self.sparse[slot_idx as usize];
            if slot.state == SparseState::PendingFree {
                slot.state = SparseState::Vacant;
                if let Some(next_gen) = slot.r#gen.checked_add(1) {
                    slot.r#gen = next_gen;
                    self.free_list.push(slot_idx);
                }
                reclaimed += 1;
            }
        }
        Ok(reclaimed)
    }

    fn iter(&self) -> impl ExactSizeIterator<Item = (EntityKey, &T)> {
        self.dense_keys.iter().copied().zip(self.values.iter())
    }
}

struct SplitColumnView<'a, T> {
    sparse: &'a [SparseSlot],
    dense_keys: &'a [EntityKey],
    before: &'a [T],
    after: &'a [T],
    active_dense: usize,
}

impl<'a, T> SplitColumnView<'a, T> {
    #[inline]
    fn get(&self, key: EntityKey) -> Option<&'a T> {
        let slot = self.sparse.get(key.slot() as usize)?;
        if slot.r#gen != key.r#gen() {
            return None;
        }
        let SparseState::Occupied(dense_idx) = slot.state else {
            return None;
        };
        let pos = dense_idx as usize;
        match pos.cmp(&self.active_dense) {
            Ordering::Less => self.before.get(pos),
            Ordering::Equal => None,
            Ordering::Greater => self.after.get(pos - self.active_dense - 1),
        }
    }
}

#[derive(Clone, Debug)]
struct SplitSlotColumn<T> {
    sparse_dense: Vec<u32>,
    sparse_gen: Vec<u32>,
    values: Vec<T>,
    dense_keys: Vec<EntityKey>,
}

impl<T> SplitSlotColumn<T> {
    const fn new() -> Self {
        Self {
            sparse_dense: Vec::new(),
            sparse_gen: Vec::new(),
            values: Vec::new(),
            dense_keys: Vec::new(),
        }
    }

    #[inline]
    fn dense_index(&self, key: EntityKey) -> Option<usize> {
        let idx = key.slot() as usize;
        if self.sparse_gen.get(idx) != Some(&key.r#gen()) {
            return None;
        }
        let &dense = self.sparse_dense.get(idx)?;
        (dense != NOT_DENSE).then_some(dense as usize)
    }

    fn insert(&mut self, key: EntityKey, value: T) -> Option<T> {
        let idx = key.slot() as usize;
        if idx >= self.sparse_dense.len() {
            self.sparse_dense.resize(idx + 1, NOT_DENSE);
            self.sparse_gen.resize(idx + 1, 0);
        }
        let existing_dense = self.sparse_dense[idx];
        if existing_dense != NOT_DENSE {
            let pos = existing_dense as usize;
            let prev_same_gen = self.sparse_gen[idx] == key.r#gen();
            self.sparse_gen[idx] = key.r#gen();
            self.dense_keys[pos] = key;
            let prev = std::mem::replace(&mut self.values[pos], value);
            if prev_same_gen { Some(prev) } else { None }
        } else {
            let dense_idx =
                u32::try_from(self.values.len()).expect("SplitSlotColumn dense index overflow");
            self.sparse_dense[idx] = dense_idx;
            self.sparse_gen[idx] = key.r#gen();
            self.values.push(value);
            self.dense_keys.push(key);
            None
        }
    }

    #[inline]
    fn get(&self, key: EntityKey) -> Option<&T> {
        let pos = self.dense_index(key)?;
        self.values.get(pos)
    }

    #[inline]
    fn get_mut(&mut self, key: EntityKey) -> Option<&mut T> {
        let pos = self.dense_index(key)?;
        self.values.get_mut(pos)
    }

    fn get_pair_mut(&mut self, a: EntityKey, b: EntityKey) -> Option<(&mut T, &mut T)> {
        if a.slot() == b.slot() {
            return None;
        }
        let da = self.dense_index(a)?;
        let db = self.dense_index(b)?;
        match da.cmp(&db) {
            Ordering::Less => {
                let (left, right) = self.values.split_at_mut(db);
                Some((&mut left[da], &mut right[0]))
            }
            Ordering::Greater => {
                let (left, right) = self.values.split_at_mut(da);
                Some((&mut right[0], &mut left[db]))
            }
            Ordering::Equal => None,
        }
    }

    fn split_around_mut(&mut self, key: EntityKey) -> Option<(&mut T, SplitSlotView<'_, T>)> {
        let active_dense = self.dense_index(key)?;
        let (before, rest) = self.values.split_at_mut(active_dense);
        let (active, after) = rest.split_first_mut()?;
        Some((
            active,
            SplitSlotView {
                sparse_dense: &self.sparse_dense,
                sparse_gen: &self.sparse_gen,
                before,
                after,
                active_dense,
            },
        ))
    }

    fn remove(&mut self, key: EntityKey) -> Option<T> {
        let idx = key.slot() as usize;
        if self.sparse_gen.get(idx) != Some(&key.r#gen()) {
            return None;
        }
        let dense = *self.sparse_dense.get(idx)?;
        if dense == NOT_DENSE {
            return None;
        }
        let pos = dense as usize;
        let removed = self.values.swap_remove(pos);
        self.dense_keys.swap_remove(pos);
        if pos < self.dense_keys.len() {
            let moved_key = self.dense_keys[pos];
            self.sparse_dense[moved_key.slot() as usize] = dense;
        }
        self.sparse_dense[idx] = NOT_DENSE;
        Some(removed)
    }

    #[inline]
    fn needs_compact(&self) -> bool {
        self.sparse_dense.last() == Some(&NOT_DENSE)
    }

    fn compact(&mut self, barrier: &StoreBarrier) -> Result<usize, BarrierActive> {
        barrier.check_compact()?;
        let before = self.sparse_dense.len();
        while self.sparse_dense.last() == Some(&NOT_DENSE) {
            self.sparse_dense.pop();
            self.sparse_gen.pop();
        }
        Ok(before - self.sparse_dense.len())
    }
}

struct SplitSlotView<'a, T> {
    sparse_dense: &'a [u32],
    sparse_gen: &'a [u32],
    before: &'a [T],
    after: &'a [T],
    active_dense: usize,
}

impl<'a, T> SplitSlotView<'a, T> {
    #[inline]
    fn get(&self, key: EntityKey) -> Option<&'a T> {
        let idx = key.slot() as usize;
        if self.sparse_gen.get(idx) != Some(&key.r#gen()) {
            return None;
        }
        let &dense = self.sparse_dense.get(idx)?;
        if dense == NOT_DENSE {
            return None;
        }
        let pos = dense as usize;
        match pos.cmp(&self.active_dense) {
            Ordering::Less => self.before.get(pos),
            Ordering::Equal => None,
            Ordering::Greater => self.after.get(pos - self.active_dense - 1),
        }
    }
}

#[derive(Debug, Default)]
struct PlayerTable {
    dense: Vec<(PlayerBody, PlayerSyncedBody)>,
    // LOOKUP
    index: FxHashMap<PlayerBody, usize>,
}

impl PlayerTable {
    #[inline]
    fn contains(&self, body: PlayerBody) -> bool {
        self.index.contains_key(&body)
    }

    #[inline]
    fn get(&self, body: PlayerBody) -> Option<&PlayerSyncedBody> {
        let &idx = self.index.get(&body)?;
        self.dense.get(idx).map(|(_, state)| state)
    }

    #[inline]
    fn get_mut(&mut self, body: PlayerBody) -> Option<&mut PlayerSyncedBody> {
        let &idx = self.index.get(&body)?;
        self.dense.get_mut(idx).map(|(_, state)| state)
    }

    fn insert_new(
        &mut self,
        body: PlayerBody,
        state: PlayerSyncedBody,
    ) -> Result<(), PlayerBodyError> {
        if self.index.contains_key(&body) {
            return Err(PlayerBodyError::AlreadyRegistered(body));
        }
        let idx = self.dense.len();
        self.dense.push((body, state));
        self.index.insert(body, idx);
        Ok(())
    }

    fn remove(&mut self, body: PlayerBody) -> Option<PlayerSyncedBody> {
        let idx = self.index.remove(&body)?;
        let (_, removed) = self.dense.swap_remove(idx);
        if let Some((moved_body, _)) = self.dense.get(idx) {
            self.index.insert(*moved_body, idx);
        }
        Some(removed)
    }

    fn split_around_mut(
        &mut self,
        body: PlayerBody,
    ) -> Option<(&mut PlayerSyncedBody, SplitPlayerView<'_>)> {
        let &active_dense = self.index.get(&body)?;
        let (before, rest) = self.dense.split_at_mut(active_dense);
        let ((_, active), after) = rest.split_first_mut()?;
        Some((
            active,
            SplitPlayerView {
                index: &self.index,
                before,
                after,
                active_dense,
            },
        ))
    }
}

struct SplitPlayerView<'a> {
    // LOOKUP
    index: &'a FxHashMap<PlayerBody, usize>,
    before: &'a [(PlayerBody, PlayerSyncedBody)],
    after: &'a [(PlayerBody, PlayerSyncedBody)],
    active_dense: usize,
}

impl<'a> SplitPlayerView<'a> {
    #[inline]
    fn get(&self, body: PlayerBody) -> Option<&'a PlayerSyncedBody> {
        let &pos = self.index.get(&body)?;
        match pos.cmp(&self.active_dense) {
            Ordering::Less => self.before.get(pos).map(|(_, state)| state),
            Ordering::Equal => None,
            Ordering::Greater => self
                .after
                .get(pos - self.active_dense - 1)
                .map(|(_, state)| state),
        }
    }
}

enum BaseQueryRef<'a> {
    Whole(&'a SplitColumn<EntityBase>),
    Split(SplitColumnView<'a, EntityBase>),
}

impl<'a> BaseQueryRef<'a> {
    #[inline]
    fn get(&self, key: EntityKey) -> Option<&'a EntityBase> {
        let base = match self {
            Self::Whole(col) => col.get(key)?,
            Self::Split(view) => view.get(key)?,
        };
        (!base.is_removed()).then_some(base)
    }

    #[inline]
    fn slices(
        &self,
    ) -> (
        &'a [EntityKey],
        &'a [EntityBase],
        &'a [EntityKey],
        &'a [EntityBase],
    ) {
        match self {
            Self::Whole(col) => (&col.dense_keys, &col.values, &[], &[]),
            Self::Split(view) => (
                &view.dense_keys[..view.active_dense],
                view.before,
                &view.dense_keys[view.active_dense + 1..],
                view.after,
            ),
        }
    }
}

enum BodyQueryRef<'a> {
    Whole(&'a SplitSlotColumn<FamilyBody>),
    Split(SplitSlotView<'a, FamilyBody>),
}

impl<'a> BodyQueryRef<'a> {
    #[inline]
    fn get(&self, key: EntityKey) -> Option<&'a FamilyBody> {
        match self {
            Self::Whole(col) => col.get(key),
            Self::Split(view) => view.get(key),
        }
    }
}

enum PlayerQueryRef<'a> {
    Whole(&'a PlayerTable),
    Split(SplitPlayerView<'a>),
}

impl<'a> PlayerQueryRef<'a> {
    #[inline]
    fn get(&self, body: PlayerBody) -> Option<&'a PlayerSyncedBody> {
        match self {
            Self::Whole(table) => table.get(body),
            Self::Split(view) => view.get(body),
        }
    }
}

#[inline]
fn unsynced_base_snapshot(base: &EntityBase) -> UnsyncedBaseSnapshot {
    UnsyncedBaseSnapshot {
        velocity: base.velocity,
        yaw: base.yaw,
        pitch: base.pitch,
        fall_distance: base.fall_distance,
        fire_ticks: base.fire_ticks,
        portal_cooldown: base.portal_cooldown,
        tick_count: base.tick_count,
        flags: base.flags,
    }
}

#[inline]
fn restore_unsynced_base(base: &mut EntityBase, before: UnsyncedBaseSnapshot) {
    base.velocity = before.velocity;
    base.yaw = before.yaw;
    base.pitch = before.pitch;
    base.fall_distance = before.fall_distance;
    base.fire_ticks = before.fire_ticks;
    base.portal_cooldown = before.portal_cooldown;
    base.tick_count = before.tick_count;
    base.flags = before.flags;
}

/// Restricted live entity body borrow: hides all synced slots behind `synced` and journals first writes.
pub struct LiveBodyMut<'a, O: Occupant> {
    key: EntityKey,
    body: &'a mut FamilyBody,
    journal: Option<&'a mut LevelJournal<O>>,
}

impl<O: Occupant> LiveBodyMut<'_, O> {
    fn capture(&mut self) {
        if let Some(journal) = self.journal.as_deref_mut() {
            journal.record_body_snapshot(self.key, self.body.unsynced_snapshot());
        }
    }

    pub fn body(&self) -> &FamilyBody {
        self.body
    }

    pub fn health(&self) -> Option<f32> {
        self.body.health()
    }

    pub fn is_dead_or_dying(&self) -> bool {
        self.body.is_dead_or_dying()
    }

    pub fn no_ai(&self) -> bool {
        self.body.no_ai()
    }

    pub fn ai_cooldown(&self) -> Option<u32> {
        match &*self.body {
            FamilyBody::Mob(b) => Some(b.ai_cooldown),
            FamilyBody::Dragon(b) => Some(b.ai_cooldown),
            _ => None,
        }
    }

    pub fn set_ai_cooldown(&mut self, ticks: u32) -> bool {
        if !matches!(self.body, FamilyBody::Mob(_) | FamilyBody::Dragon(_)) {
            return false;
        }
        self.capture();
        match self.body {
            FamilyBody::Mob(b) => b.ai_cooldown = ticks,
            FamilyBody::Dragon(b) => b.ai_cooldown = ticks,
            _ => unreachable!(),
        }
        true
    }

    pub fn pickup_delay(&self) -> Option<i16> {
        match &*self.body {
            FamilyBody::Item(b) => Some(b.pickup_delay),
            _ => None,
        }
    }

    pub fn set_pickup_delay(&mut self, ticks: i16) -> bool {
        if !matches!(self.body, FamilyBody::Item(_)) {
            return false;
        }
        self.capture();
        if let FamilyBody::Item(b) = self.body {
            b.pickup_delay = ticks;
        }
        true
    }

    pub fn display_latch_flags(&self) -> Option<u32> {
        match &*self.body {
            FamilyBody::Display(b) => Some(b.latch_flags),
            _ => None,
        }
    }

    /// Replaces an `ItemDisplay`'s server-side stack; false when this body is not an item display.
    pub fn set_display_item_stack(&mut self, stack: Option<ItemStack>) -> bool {
        if !matches!(&*self.body, FamilyBody::Display(b) if b.item().is_some()) {
            return false;
        }
        self.capture();
        match self.body {
            FamilyBody::Display(b) => b.set_item_stack(stack),
            _ => false,
        }
    }

    pub fn interpolation_ticks(&self) -> Option<i32> {
        match &*self.body {
            FamilyBody::Display(b) => Some(b.interpolation_ticks),
            _ => None,
        }
    }

    pub fn set_interpolation_ticks(&mut self, ticks: i32) -> bool {
        if !matches!(self.body, FamilyBody::Display(_)) {
            return false;
        }
        self.capture();
        if let FamilyBody::Display(b) = self.body {
            b.interpolation_ticks = ticks;
        }
        true
    }

    pub fn cloud_wait_time(&self) -> Option<i32> {
        match &*self.body {
            FamilyBody::Cloud(b) => Some(b.wait_time),
            _ => None,
        }
    }

    pub fn set_cloud_wait_time(&mut self, ticks: i32) -> bool {
        if !matches!(self.body, FamilyBody::Cloud(_)) {
            return false;
        }
        self.capture();
        if let FamilyBody::Cloud(b) = self.body {
            b.wait_time = ticks;
        }
        true
    }
}

/// Restricted live player borrow: hides tags and synced slots behind `tags`/`synced` and journals first writes.
pub struct LivePlayerMut<'a, O: Occupant> {
    player: PlayerBody,
    body: &'a mut PlayerSyncedBody,
    journal: &'a mut LevelJournal<O>,
}

impl<O: Occupant> LivePlayerMut<'_, O> {
    fn capture(&mut self) {
        self.journal
            .record_player_base_snapshot(self.player, self.body.unsynced_snapshot());
    }

    pub fn cold(&self) -> &ColdBase {
        self.body.cold()
    }

    pub fn synced_base(&self) -> &SyncedBase {
        self.body.synced_base()
    }

    pub fn synced_slots(&self) -> &PlayerSyncedSlots {
        self.body.synced_slots()
    }

    pub fn health(&self) -> f32 {
        self.body.health()
    }

    pub fn score(&self) -> i32 {
        self.body.score()
    }

    pub fn is_dead_or_dying(&self) -> bool {
        self.body.is_dead_or_dying()
    }

    pub fn position(&self) -> Vec3 {
        self.body.position()
    }

    pub fn yaw(&self) -> f32 {
        self.body.yaw()
    }

    pub fn pitch(&self) -> f32 {
        self.body.pitch()
    }

    pub fn portal_cooldown(&self) -> i32 {
        self.body.portal_cooldown()
    }

    pub fn set_pose(&mut self, position: Vec3, yaw: f32, pitch: f32) {
        self.capture();
        self.body.position = position;
        self.body.yaw = yaw;
        self.body.pitch = pitch;
    }

    pub fn set_pos(&mut self, position: Vec3) {
        self.capture();
        self.body.position = position;
    }

    pub fn set_rotation(&mut self, yaw: f32, pitch: f32) {
        self.capture();
        self.body.yaw = yaw;
        self.body.pitch = pitch;
    }

    pub fn set_portal_cooldown(&mut self, ticks: i32) {
        self.capture();
        self.body.portal_cooldown = ticks;
    }

    pub fn set_unknown_nbt(&mut self, unknown_nbt: Vec<(String, Tag)>) {
        let prev = std::mem::replace(&mut self.body.cold.unknown_nbt, unknown_nbt);
        self.journal.record_player_unknown_nbt(self.player, prev);
    }

    pub fn set_retained(&mut self, retained: Vec<RetainedBranch<EntityId>>) {
        let prev = std::mem::replace(&mut self.body.cold.retained, retained);
        self.journal.record_player_retained(self.player, prev);
    }
}

/// One record's settled body with the exact `(key, guard)` its owner minted it for: one operand, so A's identity never pairs with B's entity.
pub struct BoundPlayerBody<'a> {
    player: PlayerBody,
    entity: &'a mut PlayerEntity,
}

impl<'a> BoundPlayerBody<'a> {
    /// Only the record owner mints this (`PlayerBodies::bind_player_body`), from the body of `player.key`'s own record.
    pub(crate) fn mint(player: PlayerBody, entity: &'a mut PlayerEntity) -> Self {
        Self { player, entity }
    }

    pub const fn player(&self) -> PlayerBody {
        self.player
    }
}

/// The synced host of one bound player: slots live on the record's `PlayerEntity`, mirrored onto the store's table that a store abort restores.
struct BoundPlayerSyncedHost<'s, 'b, 'e> {
    store: &'s mut EntityStore<ServerOccupant>,
    bound: &'b mut BoundPlayerBody<'e>,
}

impl BoundPlayerSyncedHost<'_, '_, '_> {
    fn owns(&self, occupant: ServerOccupant) -> bool {
        occupant == ServerOccupant::Player(self.bound.player)
    }

    fn mirror(&mut self) -> Option<&mut PlayerSyncedBody> {
        self.store.players.get_mut(self.bound.player)
    }

    fn mirror_identified(&mut self, index: u8) {
        let Some(IdentifiedSlotRef::Particles(src)) =
            player_particles(&self.bound.entity.synced, index)
        else {
            return;
        };
        if let Some(player) = self.store.players.get_mut(self.bound.player)
            && let Some(IdentifiedSlotMut::Particles(dst)) =
                player_particles_mut(&mut player.synced, index)
        {
            dst.restore(src.value().clone(), src.identity());
        }
    }
}

impl SyncedHost<ServerOccupant> for BoundPlayerSyncedHost<'_, '_, '_> {
    fn has_class(&self, occupant: ServerOccupant, class: ClassId) -> Option<bool> {
        if !self.owns(occupant) {
            return None;
        }
        Some(kind_spec(vt::PLAYER).is_some_and(|spec| spec.has_class(class)))
    }

    fn read_plain(&self, occupant: ServerOccupant, index: u8) -> Option<SyncedWireValue> {
        if !self.owns(occupant) {
            return None;
        }
        let entity = &*self.bound.entity;
        if index < 8 {
            read_base_slot(entity.base.synced(), Some(entity.cold()), index)
        } else {
            read_player_plain(&entity.synced, index)
        }
    }

    fn write_plain(
        &mut self,
        occupant: ServerOccupant,
        index: u8,
        value: SyncedWireValue,
    ) -> Option<SyncedWireValue> {
        if !self.owns(occupant) {
            return None;
        }
        let entity = &mut *self.bound.entity;
        let prev = if index < 8 {
            let (base, cold) = entity.synced_base_and_cold_mut();
            write_base_slot(base, Some(cold), index, value.clone())
        } else {
            write_player_plain(&mut entity.synced, index, value.clone())
        }?;
        if let Some(player) = self.mirror() {
            if index < 8 {
                write_base_slot(&mut player.base, Some(&mut player.cold), index, value);
            } else {
                write_player_plain(&mut player.synced, index, value);
            }
        }
        Some(prev)
    }

    fn identified_slot(
        &self,
        occupant: ServerOccupant,
        index: u8,
    ) -> Option<IdentifiedSlotRef<'_>> {
        if !self.owns(occupant) {
            return None;
        }
        player_particles(&self.bound.entity.synced, index)
    }

    fn identified_slot_mut(
        &mut self,
        occupant: ServerOccupant,
        index: u8,
    ) -> Option<IdentifiedSlotMut<'_>> {
        if !self.owns(occupant) {
            return None;
        }
        player_particles_mut(&mut self.bound.entity.synced, index)
    }

    fn is_dirty(&self, occupant: ServerOccupant, index: u8) -> bool {
        if !self.owns(occupant) {
            return false;
        }
        let entity = &*self.bound.entity;
        if index < 8 {
            entity.base.synced().is_slot_dirty(index)
        } else {
            entity.synced.header.is_dirty(SyncedHeader::bit_of(index))
        }
    }

    fn set_dirty(&mut self, occupant: ServerOccupant, index: u8, dirty: bool) {
        if !self.owns(occupant) {
            return;
        }
        let entity = &mut *self.bound.entity;
        if index < 8 {
            entity.base.synced_mut().set_slot_dirty(index, dirty);
        } else {
            entity
                .synced
                .header
                .set_dirty_bit(SyncedHeader::bit_of(index), dirty);
        }
        if let Some(player) = self.mirror() {
            if index < 8 {
                player.base.set_slot_dirty(index, dirty);
            } else {
                player
                    .synced
                    .header
                    .set_dirty_bit(SyncedHeader::bit_of(index), dirty);
            }
        }
    }

    fn journal(&mut self) -> Option<&mut dyn SyncedJournalSink<ServerOccupant>> {
        if self.store.players.contains(self.bound.player) {
            Some(&mut self.store.journal)
        } else {
            None
        }
    }

    fn run_on_set(&mut self, occupant: ServerOccupant, index: u8) {
        self.mirror_identified(index);
        if let Some(slot) = self.store.slot_spec(occupant, index) {
            effects_server::run_on_set(&mut StoreEffects(&mut *self.store), occupant, slot);
        }
    }
}

/// A registered player body resolved onto its record's inline K4 state: reads, and the tag write with the once-per-frame snapshot the record's frame applies on abort.
pub struct RecordPlayerMut<'a> {
    player: PlayerBody,
    entity: &'a mut PlayerEntity,
    tag_snapshot: Option<BodyUndoTags>,
}

impl RecordPlayerMut<'_> {
    pub const fn player(&self) -> PlayerBody {
        self.player
    }

    pub fn entity(&self) -> &PlayerEntity {
        self.entity
    }

    pub fn cold(&self) -> &ColdBase {
        self.entity.cold()
    }

    pub fn synced_base(&self) -> &SyncedBase {
        self.entity.synced_base()
    }

    pub fn synced_slots(&self) -> &PlayerSyncedSlots {
        self.entity.synced_slots()
    }

    /// Runs `f` on the record's tag set; the first write in this handle's frame keeps the exact pre-frame set.
    pub fn with_tags<R>(&mut self, f: impl FnOnce(&mut LiveTagsMut<'_>) -> R) -> R {
        let mut taken = self.tag_snapshot.is_some();
        let mut saved = None;
        let mut sink = |undo: BodyUndoTags| saved = Some(undo);
        let out = {
            let slot = TagUndoSlot::new(&mut taken, &mut sink);
            let mut live = self.entity.tag_authority_in_frame(slot);
            f(&mut live)
        };
        if let Some(undo) = saved {
            self.tag_snapshot = Some(undo);
        }
        out
    }

    /// The pre-frame tag set the first write kept, for the record's frame to restore on abort.
    pub fn take_tag_snapshot(&mut self) -> Option<BodyUndoTags> {
        self.tag_snapshot.take()
    }

    /// Puts back an exact pre-frame tag set, bucket history included.
    pub fn restore_tags(&mut self, undo: BodyUndoTags) {
        self.entity.restore_tags(undo);
    }
}

/// Restricted mutable turn borrow of the active actor's unsynced base and body state with first-write capture.
pub struct LiveActorMut<'a, O: Occupant> {
    key: EntityKey,
    base: &'a mut EntityBase,
    body: &'a mut FamilyBody,
    journal: &'a mut LevelJournal<O>,
}

impl<O: Occupant> LiveActorMut<'_, O> {
    fn capture_base(&mut self) {
        self.journal
            .record_base_snapshot(self.key, unsynced_base_snapshot(self.base));
    }

    pub const fn key(&self) -> EntityKey {
        self.key
    }

    pub fn base(&self) -> &EntityBase {
        self.base
    }

    pub fn body(&self) -> &FamilyBody {
        self.body
    }

    pub fn body_mut(&mut self) -> LiveBodyMut<'_, O> {
        LiveBodyMut {
            key: self.key,
            body: self.body,
            journal: Some(&mut *self.journal),
        }
    }

    pub fn set_pickup_delay(&mut self, ticks: i16) -> bool {
        self.body_mut().set_pickup_delay(ticks)
    }

    pub fn set_ai_cooldown(&mut self, ticks: u32) -> bool {
        self.body_mut().set_ai_cooldown(ticks)
    }

    pub fn set_velocity(&mut self, velocity: Vec3) {
        self.capture_base();
        self.base.velocity = velocity;
    }

    pub fn velocity_mut(&mut self) -> &mut Vec3 {
        self.capture_base();
        &mut self.base.velocity
    }

    pub fn set_rotation(&mut self, yaw: f32, pitch: f32) {
        self.capture_base();
        self.base.yaw = yaw;
        self.base.pitch = pitch;
    }

    pub fn set_fall_distance(&mut self, fall_distance: f64) {
        self.capture_base();
        self.base.fall_distance = fall_distance;
    }

    pub fn set_on_ground(&mut self, on_ground: bool) {
        self.capture_base();
        self.base.flags.set(BaseFlags::ON_GROUND, on_ground);
    }

    pub fn set_in_water(&mut self, value: bool) {
        self.capture_base();
        self.base.flags.set(BaseFlags::IN_WATER, value);
    }

    pub fn set_in_lava(&mut self, value: bool) {
        self.capture_base();
        self.base.flags.set(BaseFlags::IN_LAVA, value);
    }

    pub fn set_no_physics(&mut self, value: bool) {
        self.capture_base();
        self.base.flags.set(BaseFlags::NO_PHYSICS, value);
    }

    pub fn set_fire_ticks(&mut self, fire_ticks: i32) {
        self.capture_base();
        self.base.fire_ticks = fire_ticks;
    }

    pub fn set_portal_cooldown(&mut self, portal_cooldown: i32) {
        self.capture_base();
        self.base.portal_cooldown = portal_cooldown;
    }

    pub fn tick_count_mut(&mut self) -> &mut u32 {
        self.capture_base();
        &mut self.base.tick_count
    }

    pub fn flags_mut(&mut self) -> &mut BaseFlags {
        self.capture_base();
        &mut self.base.flags
    }
}

/// Zero-allocation O(1) neighbour-query view split disjointly from the active turn borrow.
pub struct StoreQueryView<'a, O: OccupantKey> {
    lifetime: LevelLifetime,
    actor: O,
    bases: BaseQueryRef<'a>,
    bodies: BodyQueryRef<'a>,
    cold: &'a SlotColumn<ColdBase>,
    bounds: &'a SlotColumn<Aabb>,
    players: PlayerQueryRef<'a>,
    riding: &'a RidingGraph<O>,
    sections: &'a SectionIndex<O>,
    tick_list: &'a TickList<O>,
    directory: &'a EntityDirectory,
}

impl<'a, O: OccupantKey> StoreQueryView<'a, O> {
    pub const fn lifetime(&self) -> LevelLifetime {
        self.lifetime
    }

    pub const fn actor(&self) -> O {
        self.actor
    }

    pub fn base(&self, key: EntityKey) -> Option<&'a EntityBase> {
        self.bases.get(key)
    }

    pub fn cold(&self, key: EntityKey) -> Option<&'a ColdBase> {
        if self.actor.entity_key() != Some(key) && self.base(key).is_none() {
            return None;
        }
        self.cold.get(key)
    }

    pub fn bounds(&self, key: EntityKey) -> Option<Aabb> {
        if self.actor.entity_key() != Some(key) && self.base(key).is_none() {
            return None;
        }
        self.bounds.get(key).copied()
    }

    pub fn body(&self, key: EntityKey) -> Option<&'a FamilyBody> {
        self.base(key)?;
        self.bodies.get(key)
    }

    pub fn player_body(&self, body: PlayerBody) -> Option<&'a PlayerSyncedBody> {
        self.players.get(body)
    }

    pub fn section_of(&self, o: O) -> Option<SectionSeat> {
        self.sections.section_of(o)
    }

    pub fn riding(&self) -> &'a RidingGraph<O> {
        self.riding
    }

    pub fn sections(&self) -> &'a SectionIndex<O> {
        self.sections
    }

    pub fn iter_section(&self, section: u64) -> impl Iterator<Item = O> + '_ {
        self.sections.iter_section(section)
    }

    pub fn iter_bases(&self) -> impl Iterator<Item = (EntityKey, &'a EntityBase)> + '_ {
        let (ka, va, kb, vb) = self.bases.slices();
        ka.iter()
            .copied()
            .zip(va.iter())
            .chain(kb.iter().copied().zip(vb.iter()))
            .filter(|(_, base)| !base.is_removed())
    }

    pub fn is_ticking(&self, o: O) -> bool {
        self.tick_list.contains(o)
    }

    pub fn directory(&self) -> &'a EntityDirectory {
        self.directory
    }
}

/// Read-only view of entity synced columns split out from `EntityStore`'s tracker for at-rest K9 passes.
pub struct StoreTrackRead<'a> {
    bases: &'a SplitColumn<EntityBase>,
    cold: &'a SlotColumn<ColdBase>,
    bodies: &'a SplitSlotColumn<FamilyBody>,
    players: &'a PlayerTable,
    directory: &'a EntityDirectory,
}

impl StoreTrackRead<'_> {
    pub fn pack_non_default(
        &self,
        id: u32,
        player_entity: Option<&PlayerEntity>,
        out: &mut Vec<DataEntry>,
    ) -> bool {
        if let Some(entity) = player_entity {
            crate::lan::track::pack_player_entity_non_default(entity, out);
            return true;
        }
        let Some(eid) = EntityId::new(id) else {
            return false;
        };
        match self.directory.by_id(eid) {
            Some(ServerOccupant::Entity(key)) => {
                if let (Some(base), Some(body)) = (self.bases.get(key), self.bodies.get(key)) {
                    crate::lan::track::pack::pack_entity_non_default_parts(
                        base.kind,
                        base.synced(),
                        self.cold.get(key),
                        body,
                        out,
                    );
                    return true;
                }
            }
            Some(ServerOccupant::Player(body)) => {
                if let Some(player) = self.players.get(body) {
                    crate::lan::track::pack::pack_player_parts_non_default(
                        player.synced_base(),
                        player.cold(),
                        player.synced_slots(),
                        out,
                    );
                    return true;
                }
            }
            None => {}
        }
        false
    }

    pub fn has_dirty(&self, id: u32) -> bool {
        let Some(eid) = EntityId::new(id) else {
            return false;
        };
        match self.directory.by_id(eid) {
            Some(ServerOccupant::Entity(key)) => {
                if let (Some(base), Some(body)) = (self.bases.get(key), self.bodies.get(key)) {
                    return base.synced().dirty != 0 || body.header().any_dirty();
                }
            }
            Some(ServerOccupant::Player(body)) => {
                if let Some(player) = self.players.get(body) {
                    return player.synced_base().dirty != 0
                        || player.synced_slots().header.any_dirty();
                }
            }
            None => {}
        }
        false
    }
}

const NOT_LINKED: u32 = u32::MAX;

#[derive(Clone, Copy, Debug)]
struct LookupNode {
    key: EntityKey,
    prev: u32,
    next: u32,
    linked: bool,
}

impl Default for LookupNode {
    fn default() -> Self {
        Self {
            key: EntityKey::from_parts(0, 0),
            prev: NOT_LINKED,
            next: NOT_LINKED,
            linked: false,
        }
    }
}

/// Intrusive doubly-linked list indexed by `EntityKey::slot()` preserving vanilla `EntityLookup` insertion order.
#[derive(Clone, Debug)]
struct LookupOrder {
    nodes: Vec<LookupNode>,
    head: u32,
    tail: u32,
}

impl LookupOrder {
    const fn new() -> Self {
        Self {
            nodes: Vec::new(),
            head: NOT_LINKED,
            tail: NOT_LINKED,
        }
    }

    fn push_back(&mut self, key: EntityKey) {
        let slot = key.slot();
        debug_assert_ne!(slot, NOT_LINKED);
        let idx = slot as usize;
        if idx >= self.nodes.len() {
            self.nodes.resize(idx + 1, LookupNode::default());
        }
        debug_assert!(!self.nodes[idx].linked);
        let prev = self.tail;
        self.nodes[idx] = LookupNode {
            key,
            prev,
            next: NOT_LINKED,
            linked: true,
        };
        if prev != NOT_LINKED {
            self.nodes[prev as usize].next = slot;
        } else {
            self.head = slot;
        }
        self.tail = slot;
    }

    fn remove(&mut self, key: EntityKey) {
        let idx = key.slot() as usize;
        let Some(node) = self.nodes.get(idx).copied() else {
            return;
        };
        if !node.linked || node.key != key {
            return;
        }
        if node.prev != NOT_LINKED {
            self.nodes[node.prev as usize].next = node.next;
        } else {
            self.head = node.next;
        }
        if node.next != NOT_LINKED {
            self.nodes[node.next as usize].prev = node.prev;
        } else {
            self.tail = node.prev;
        }
        self.nodes[idx] = LookupNode::default();
    }

    fn iter(&self) -> LookupOrderIter<'_> {
        LookupOrderIter {
            nodes: &self.nodes,
            next: self.head,
        }
    }
}

struct LookupOrderIter<'a> {
    nodes: &'a [LookupNode],
    next: u32,
}

impl Iterator for LookupOrderIter<'_> {
    type Item = EntityKey;

    #[inline]
    fn next(&mut self) -> Option<EntityKey> {
        if self.next == NOT_LINKED {
            return None;
        }
        let node = self.nodes[self.next as usize];
        self.next = node.next;
        Some(node.key)
    }
}

#[derive(Debug)]
pub struct EntityStore<O: OccupantKey> {
    lifetime: LevelLifetime,
    bases: SplitColumn<EntityBase>,
    lookup_order: LookupOrder,
    cold: SlotColumn<ColdBase>,
    bounds: SlotColumn<Aabb>,
    bodies: SplitSlotColumn<FamilyBody>,
    players: PlayerTable,
    riding: RidingGraph<O>,
    sections: SectionIndex<O>,
    tick_list: TickList<O>,
    directory: EntityDirectory,
    departures: Departures,
    notices: Notices<O>,
    journal: LevelJournal<O>,
    barrier: StoreBarrier,
    pending_removals: Vec<PendingRemoval>,
    tracker: TrackOrder<PlayerBody>,
    tracker_stream: Vec<TrackOutput>,
    // LOOKUP
    part_aliases: FxHashMap<EntityKey, Vec<(EntityId, PartAlias)>>,
    dragon_parts: Vec<DragonPartBox>,
}

impl<O: OccupantKey> EntityStore<O> {
    pub fn new(lifetime: LevelLifetime) -> Self {
        Self {
            lifetime,
            bases: SplitColumn::new(),
            lookup_order: LookupOrder::new(),
            cold: SlotColumn::new(),
            bounds: SlotColumn::new(),
            bodies: SplitSlotColumn::new(),
            players: PlayerTable::default(),
            riding: RidingGraph::new(),
            sections: SectionIndex::new(),
            tick_list: TickList::new(),
            directory: EntityDirectory::default(),
            departures: Departures::default(),
            notices: Notices::new(),
            journal: LevelJournal::new(lifetime),
            barrier: StoreBarrier::new(),
            pending_removals: Vec::new(),
            tracker: TrackOrder::new(),
            tracker_stream: Vec::new(),
            part_aliases: FxHashMap::default(),
            dragon_parts: Vec::new(),
        }
    }

    #[inline]
    pub const fn lifetime(&self) -> LevelLifetime {
        self.lifetime
    }

    #[inline]
    pub const fn instance(&self) -> LevelInstance {
        self.lifetime.instance
    }

    #[inline]
    pub const fn level(&self) -> LevelKey {
        self.lifetime.key
    }

    #[inline]
    pub fn view(&self) -> StoreView<'_, O> {
        StoreView { store: self }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.bases.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.bases.is_empty()
    }

    #[inline]
    pub fn base(&self, key: EntityKey) -> Option<&EntityBase> {
        self.bases.get(key)
    }

    #[inline]
    pub fn cold(&self, key: EntityKey) -> Option<&ColdBase> {
        self.cold.get(key)
    }

    /// The entity's own random (`Entity.random`); `None` when it is gone or was stored without one.
    pub fn random_mut(&mut self, key: EntityKey) -> Option<&mut EntityRandom> {
        self.cold.get_mut(key)?.random.as_mut()
    }

    /// The branches retained under a live entity (`Anchor::Live`), which its saves emit among its seats.
    pub fn retained_mut(
        &mut self,
        key: EntityKey,
    ) -> Option<&mut Vec<super::codec::RetainedBranch<EntityId>>> {
        Some(&mut self.cold.get_mut(key)?.retained)
    }

    /// Clears `occupant`'s synced dirty bits once the tracker has packed them; at rest nothing journals.
    pub fn clear_synced_dirty_at_rest(&mut self, occupant: O, _rest: &LevelAtRest) {
        if let Some(key) = occupant.entity_key() {
            if let Some(base) = self.bases.get_mut(key) {
                base.synced_mut().clear_dirty();
            }
            if let Some(body) = self.bodies.get_mut(key) {
                clear_synced_header(body.header_mut());
            }
        } else if let Some(body) = occupant.player_body()
            && let Some(player) = self.players.get_mut(body)
        {
            player.base.clear_dirty();
            clear_synced_header(&mut player.synced.header);
        }
    }

    #[inline]
    pub fn bounds(&self, key: EntityKey) -> Option<Aabb> {
        self.bounds.get(key).copied()
    }

    #[inline]
    pub fn body(&self, key: EntityKey) -> Option<&FamilyBody> {
        self.bodies.get(key)
    }

    #[inline]
    pub fn part_aliases(&self, key: EntityKey) -> &[(EntityId, PartAlias)] {
        self.part_aliases.get(&key).map_or(&[], Vec::as_slice)
    }

    #[inline]
    pub fn player_body(&self, body: PlayerBody) -> Option<&PlayerSyncedBody> {
        self.players.get(body)
    }

    /// Every dragon part box of the level, in part-table order.
    #[inline]
    pub fn dragon_parts(&self) -> &[DragonPartBox] {
        &self.dragon_parts
    }

    /// Runs one route-owned query over `bounds` (`query::visit_store`).
    pub fn visit(
        &self,
        bounds: Aabb,
        route: QueryRoute<'_, O>,
        visitor: impl FnMut(QueryHit<O>) -> QueryControl,
    ) {
        visit_store(self.view(), bounds, route, visitor);
    }

    pub fn iter_live_bases(&self) -> impl Iterator<Item = (EntityKey, &EntityBase)> {
        self.bases.iter().filter(|(_, b)| !b.is_removed())
    }

    /// Live entities in vanilla `EntityLookup` insertion order, preserved across removals.
    pub fn iter_live_lookup_order(&self) -> impl Iterator<Item = (EntityKey, &EntityBase)> {
        let bases = &self.bases;
        self.lookup_order
            .iter()
            .filter_map(move |key| bases.get(key).filter(|b| !b.is_removed()).map(|b| (key, b)))
    }

    pub fn iter_live_keys(&self) -> impl Iterator<Item = EntityKey> + '_ {
        self.iter_live_bases().map(|(key, _)| key)
    }

    /// The number of entities not yet flagged removed.
    pub fn live_count(&self) -> usize {
        self.iter_live_bases().count()
    }

    #[inline]
    pub fn by_id(&self, id: EntityId) -> Option<ServerOccupant> {
        self.directory.by_id(id)
    }

    #[inline]
    pub fn by_uuid(&self, uuid: u128) -> Option<ServerOccupant> {
        self.directory.by_uuid(uuid)
    }

    fn forget_dragon_parts(&mut self, key: EntityKey) {
        if self.part_aliases.contains_key(&key) {
            self.dragon_parts.retain(|part| part.dragon != key);
        }
    }

    #[inline]
    pub fn riding(&self) -> &RidingGraph<O> {
        &self.riding
    }

    #[inline]
    pub fn sections(&self) -> &SectionIndex<O> {
        &self.sections
    }

    #[inline]
    pub fn tick_list(&self) -> &TickList<O> {
        &self.tick_list
    }

    #[inline]
    pub fn directory(&self) -> &EntityDirectory {
        &self.directory
    }

    #[inline]
    pub fn departures(&self) -> &Departures {
        &self.departures
    }

    #[inline]
    pub fn departures_mut(&mut self) -> &mut Departures {
        &mut self.departures
    }

    #[inline]
    pub fn notices(&self) -> &Notices<O> {
        &self.notices
    }

    #[inline]
    pub fn notices_mut(&mut self) -> &mut Notices<O> {
        &mut self.notices
    }

    #[inline]
    pub fn journal(&self) -> &LevelJournal<O> {
        &self.journal
    }

    #[inline]
    pub fn barrier(&self) -> &StoreBarrier {
        &self.barrier
    }

    #[inline]
    pub fn tracker(&self) -> &TrackOrder<PlayerBody> {
        &self.tracker
    }

    #[inline]
    pub fn level_at_rest(&self) -> Option<LevelAtRest> {
        self.journal.level_at_rest()
    }

    /// Returns an at-rest tracking view only when no journal scope is open.
    pub fn at_rest_tracking(&mut self) -> Option<TrackingView<'_, PlayerBody>> {
        let rest = self.journal.level_at_rest()?;
        Some(TrackingView::at_rest(
            &mut self.tracker,
            &rest,
            &mut self.tracker_stream,
        ))
    }

    #[inline]
    pub fn tracking_with_rest(&mut self, rest: &LevelAtRest) -> TrackingView<'_, PlayerBody> {
        TrackingView::at_rest(&mut self.tracker, rest, &mut self.tracker_stream)
    }

    #[inline]
    pub fn tracker_mut_at_rest(&mut self, _rest: &LevelAtRest) -> &mut TrackOrder<PlayerBody> {
        &mut self.tracker
    }

    #[inline]
    pub fn split_tracker_at_rest(
        &mut self,
        _rest: &LevelAtRest,
    ) -> (&mut TrackOrder<PlayerBody>, &mut Vec<TrackOutput>) {
        (&mut self.tracker, &mut self.tracker_stream)
    }

    pub fn remove_viewer_from_tracker_at_rest(
        &mut self,
        conn: ConnIncarnation,
        rest: &LevelAtRest,
    ) {
        let ids: Vec<u32> = self
            .tracker
            .iter()
            .filter_map(|(id, row)| row.seen_by().contains(conn).then_some(id))
            .collect();
        if ids.is_empty() {
            return;
        }
        let mut discard = Vec::new();
        let mut view = TrackingView::at_rest(&mut self.tracker, rest, &mut discard);
        for id in ids {
            view.remove_viewer(id, conn);
        }
    }

    #[inline]
    pub fn tracker_stream(&self) -> &[TrackOutput] {
        &self.tracker_stream
    }

    pub fn drain_tracker_stream(&mut self) -> std::vec::Drain<'_, TrackOutput> {
        self.tracker_stream.drain(..)
    }

    pub fn begin_tick_walk(&mut self) -> TickWalk {
        self.barrier.acquire_walk();
        self.tick_list.begin_walk_raw()
    }

    pub fn next_tick_occupant(&self, walk: &mut TickWalk) -> Option<O> {
        self.tick_list.next_in_walk(walk)
    }

    pub fn end_tick_walk(&mut self, _walk: TickWalk) {
        self.barrier.release_walk();
    }

    #[inline]
    pub fn section_of(&self, o: O) -> Option<SectionSeat> {
        self.sections.section_of(o)
    }

    fn begin_scope_pinned(&mut self, pin: LevelPin) -> usize {
        self.barrier.acquire_journal();
        let notices_start = self.notices.mark();
        let departures_mark = self.departures.mark();
        let removals_start = self.pending_removals.len();
        self.journal
            .begin_scope_pinned(notices_start, departures_mark, removals_start, pin)
    }

    fn begin_nested_scope(&mut self) -> usize {
        self.barrier.acquire_journal();
        let notices_start = self.notices.mark();
        let departures_mark = self.departures.mark();
        let removals_start = self.pending_removals.len();
        self.journal
            .begin_nested_scope(notices_start, departures_mark, removals_start)
    }

    fn commit_scope_with<A: MembershipAuthority<O>>(
        &mut self,
        authority: &mut A,
    ) -> Option<(CommitOutcome, Option<LevelPin>)> {
        let (outcome, released_pin) = self.journal.commit_scope_keep_pin()?;
        self.barrier.release_journal();
        if let CommitOutcome::Root { mut track_outputs } = outcome {
            let pending: Vec<PendingRemoval> = std::mem::take(&mut self.pending_removals);
            for item in pending {
                authority.on_remove_retire(item.directory, &item.part_aliases);
                self.forget_dragon_parts(item.key);
                self.part_aliases.remove(&item.key);
                if let Some(row) = item.directory {
                    self.directory.remove_exact(row);
                }
                self.bases.remove(item.key, &self.barrier);
                self.lookup_order.remove(item.key);
                self.cold.remove(item.key);
                self.bounds.remove(item.key);
                self.bodies.remove(item.key);
            }
            self.departures.release_at_root_commit();
            self.notices.release_at_root_commit();
            track_outputs.drain_into(&mut self.tracker_stream);
            return Some((CommitOutcome::Root { track_outputs }, released_pin));
        }
        Some((outcome, released_pin))
    }

    fn abort_scope_with<A: MembershipAuthority<O>>(
        &mut self,
        authority: &mut A,
    ) -> (bool, Option<LevelPin>) {
        let Some(aborted) = self.journal.abort_scope() else {
            return (false, None);
        };
        self.notices.abort_to(aborted.frame.notices_start);
        self.departures.abort_to(aborted.frame.departures_mark);
        self.pending_removals.truncate(aborted.frame.removals_start);
        for inv in aborted.reversed {
            match inv {
                Inverse::Spawned {
                    key,
                    directory,
                    part_aliases,
                    seat,
                    ticked,
                } => {
                    let o = O::from_entity_key(key);
                    if ticked {
                        self.tick_list.undo_add(o);
                    }
                    if let Some(s) = seat {
                        self.sections.undo_insert(o, s);
                    }
                    authority.on_spawn_unwind(directory, &part_aliases);
                    self.forget_dragon_parts(key);
                    self.part_aliases.remove(&key);
                    if let Some(row) = directory {
                        self.directory.remove_exact(row);
                    }
                    self.bases.remove(key, &self.barrier);
                    self.lookup_order.remove(key);
                    self.cold.remove(key);
                    self.bounds.remove(key);
                    self.bodies.remove(key);
                }
                Inverse::Removed {
                    key,
                    was_reason,
                    seat,
                    tick,
                    ..
                } => {
                    let o = O::from_entity_key(key);
                    if let Some(base) = self.bases.get_mut(key) {
                        base.set_removal_raw(was_reason);
                    }
                    if let Some(s) = seat {
                        self.sections.undo_remove(o, s);
                    }
                    if let Some(t) = tick {
                        self.tick_list.undo_remove(o, t);
                    }
                }
                Inverse::Moved {
                    at,
                    from_pos,
                    from_seat,
                    to_seat,
                } => {
                    if let Some(key) = at.entity_key()
                        && let Some(base) = self.bases.get_mut(key)
                    {
                        base.set_position_raw(from_pos);
                    }
                    if let (Some(from), Some(to)) = (from_seat, to_seat) {
                        self.sections.undo_move(at, from, to);
                    }
                }
                Inverse::Rode(undo) => {
                    self.riding.undo(undo);
                }
                Inverse::RideState { vehicle, was } => {
                    self.riding.restore_ride_state(vehicle, was);
                }
                Inverse::Ticking { o, was } => {
                    self.tick_list.undo_tick(o, was);
                }
                Inverse::Synced {
                    at,
                    slot,
                    was,
                    was_dirty,
                } => {
                    restore_synced_slot(self, at, slot, was, was_dirty);
                }
                Inverse::Tracker(undo) => {
                    self.tracker.apply_undo(undo);
                }
                Inverse::BodyTags { at, was } => {
                    if let Some(key) = at.entity_key() {
                        if let Some(cold) = self.cold.get_mut(key) {
                            cold.restore_tags_raw(was.0);
                        }
                    } else if let Some(body) = at.player_body()
                        && let Some(player) = self.players.get_mut(body)
                    {
                        player.cold.restore_tags_raw(was.0);
                    }
                }
                Inverse::RemovalFlag { key, was } => {
                    if let Some(base) = self.bases.get_mut(key) {
                        base.set_removal_raw(was);
                    }
                }
                Inverse::BaseSnapshot { key, before } => {
                    if let Some(base) = self.bases.get_mut(key) {
                        restore_unsynced_base(base, before);
                    }
                }
                Inverse::BodySnapshot { key, before } => {
                    if let Some(body) = self.bodies.get_mut(key) {
                        body.restore_unsynced_snapshot(before);
                    }
                }
                Inverse::PlayerBaseSnapshot { body, before } => {
                    if let Some(player) = self.players.get_mut(body) {
                        player.restore_unsynced_snapshot(before);
                    }
                }
                Inverse::PlayerUnknownNbt { body, before } => {
                    if let Some(player) = self.players.get_mut(body) {
                        player.cold.unknown_nbt = before;
                    }
                }
                Inverse::PlayerRetained { body, before } => {
                    if let Some(player) = self.players.get_mut(body) {
                        player.cold.retained = before;
                    }
                }
                Inverse::PlayerBodyRegistered { body } => {
                    self.players.remove(body);
                }
                Inverse::PlayerBodyUnregistered { body, data } => {
                    self.players
                        .insert_new(body, *data)
                        .expect("unwound player body slot must be vacant");
                }
                Inverse::Derived { at, undo } => match undo {
                    DerivedUndo::Bounds { aabb, .. } => {
                        if let Some(key) = at.entity_key() {
                            self.bounds.insert(key, aabb);
                        }
                    }
                    DerivedUndo::Position(pos) => {
                        if let Some(key) = at.entity_key()
                            && let Some(base) = self.bases.get_mut(key)
                        {
                            base.set_position_raw(pos);
                        }
                    }
                    DerivedUndo::LatchFlags(was) => {
                        if let Some(key) = at.entity_key()
                            && let Some(body) = self.bodies.get_mut(key)
                        {
                            body.set_latch_flags(was);
                        }
                    }
                    DerivedUndo::PositionCodecBase(_) => {}
                    DerivedUndo::DragonPartBounds { part, aabb } => {
                        if let Some(key) = at.entity_key()
                            && let Some(entry) = self
                                .dragon_parts
                                .iter_mut()
                                .find(|p| p.dragon == key && p.part == part)
                        {
                            entry.bounds = aabb;
                        }
                    }
                },
            }
        }
        self.barrier.release_journal();
        (true, aborted.released_pin)
    }

    #[inline]
    pub fn needs_compact(&self) -> bool {
        self.bases.needs_compact()
            || self.cold.needs_compact()
            || self.bounds.needs_compact()
            || self.bodies.needs_compact()
            || self.sections.needs_compact()
            || self.tick_list.needs_compact()
    }

    pub fn compact(&mut self) -> Result<CompactionReport, BarrierActive> {
        self.barrier.check_compact()?;
        if !self.needs_compact() {
            return Ok(CompactionReport::default());
        }
        let base_slots = self.bases.compact(&self.barrier)?;
        let cold_slots = self.cold.compact(&self.barrier)?;
        let bounds_slots = self.bounds.compact(&self.barrier)?;
        let body_slots = self.bodies.compact(&self.barrier)?;
        let section_tombstones = self.sections.compact(&self.barrier)?;
        let tick_entries = self.tick_list.compact(&self.barrier)?;
        Ok(CompactionReport {
            base_slots,
            cold_slots,
            bounds_slots,
            body_slots,
            section_tombstones,
            tick_entries,
        })
    }

    fn tags_inner(&mut self, o: O) -> Option<LiveTagsMut<'_>> {
        if let Some(key) = o.entity_key() {
            if !self.bases.get(key).is_some_and(|b| !b.is_removed()) {
                return None;
            }
            let undo = self.journal.prepare_tag_slot(o);
            let cold = self.cold.get_mut(key)?;
            return Some(LiveTagsMut::new(cold.tags_mut_raw(), undo));
        }
        if let Some(body) = o.player_body() {
            if !self.players.contains(body) {
                return None;
            }
            let undo = self.journal.prepare_tag_slot(o);
            let player = self.players.get_mut(body)?;
            return Some(LiveTagsMut::new(player.cold.tags_mut_raw(), undo));
        }
        None
    }

    fn synced_inner(&mut self, o: O) -> Option<SyncedMut<'_, O>> {
        self.journal.flush_pending_tag_undo();
        SyncedMut::new(self, o)
    }

    fn tracking_inner(&mut self) -> TrackingView<'_, PlayerBody> {
        self.journal.flush_pending_tag_undo();
        if self.journal.is_open() {
            TrackingView::with_sink(&mut self.tracker, &mut self.journal)
        } else {
            TrackingView::unscoped(&mut self.tracker, &mut self.tracker_stream)
        }
    }

    fn body_live_inner(&mut self, key: EntityKey) -> Option<LiveBodyMut<'_, O>> {
        self.journal.flush_pending_tag_undo();
        if !self.bases.get(key).is_some_and(|b| !b.is_removed()) {
            return None;
        }
        let body = self.bodies.get_mut(key)?;
        Some(LiveBodyMut {
            key,
            body,
            journal: Some(&mut self.journal),
        })
    }

    fn body_pair_live_inner(
        &mut self,
        a: EntityKey,
        b: EntityKey,
    ) -> Option<(LiveBodyMut<'_, O>, LiveBodyMut<'_, O>)> {
        self.journal.flush_pending_tag_undo();
        if !self.bases.get(a).is_some_and(|base| !base.is_removed())
            || !self.bases.get(b).is_some_and(|base| !base.is_removed())
        {
            return None;
        }
        let (ba, bb) = self.bodies.get_pair_mut(a, b)?;
        if self.journal.is_open() {
            self.journal.record_body_snapshot(a, ba.unsynced_snapshot());
            self.journal.record_body_snapshot(b, bb.unsynced_snapshot());
        }
        Some((
            LiveBodyMut {
                key: a,
                body: ba,
                journal: None,
            },
            LiveBodyMut {
                key: b,
                body: bb,
                journal: None,
            },
        ))
    }

    fn player_live_inner(&mut self, body: PlayerBody) -> Option<LivePlayerMut<'_, O>> {
        self.journal.flush_pending_tag_undo();
        let state = self.players.get_mut(body)?;
        Some(LivePlayerMut {
            player: body,
            body: state,
            journal: &mut self.journal,
        })
    }

    fn turn_view_inner(
        &mut self,
        actor: EntityKey,
    ) -> Option<(LiveActorMut<'_, O>, StoreQueryView<'_, O>)> {
        self.journal.flush_pending_tag_undo();
        if !self.bases.get(actor).is_some_and(|b| !b.is_removed()) {
            return None;
        }
        let (base, other_bases) = self.bases.split_around_mut(actor)?;
        let (body, other_bodies) = self.bodies.split_around_mut(actor)?;
        Some((
            LiveActorMut {
                key: actor,
                base,
                body,
                journal: &mut self.journal,
            },
            StoreQueryView {
                lifetime: self.lifetime,
                actor: O::from_entity_key(actor),
                bases: BaseQueryRef::Split(other_bases),
                bodies: BodyQueryRef::Split(other_bodies),
                cold: &self.cold,
                bounds: &self.bounds,
                players: PlayerQueryRef::Whole(&self.players),
                riding: &self.riding,
                sections: &self.sections,
                tick_list: &self.tick_list,
                directory: &self.directory,
            },
        ))
    }

    fn remove_inner<A: MembershipAuthority<O>>(
        &mut self,
        key: EntityKey,
        reason: RemovalReason,
        persistent: bool,
        authority: &mut A,
    ) -> Option<RemovedEntity> {
        self.journal.flush_pending_tag_undo();
        let (id, kind, uuid, was_reason) = {
            let base = self.bases.get(key)?;
            if base.is_removed() {
                return None;
            }
            (base.id, base.kind, base.uuid_u128(), base.removal())
        };
        let o = O::from_entity_key(key);
        let ride_undos = self.riding.detach_all(o);
        for undo in ride_undos {
            let rider = undo.rider;
            if self.journal.is_open() {
                self.journal.record_rode(undo);
                self.notices.push_staged(Notice::Rode {
                    rider,
                    vehicle: None,
                });
            } else {
                self.notices.push_released(Notice::Rode {
                    rider,
                    vehicle: None,
                });
            }
        }
        let dir_row = o
            .as_server_occupant()
            .map(|at| DirectoryRow { id, uuid, at });
        let part_aliases = self.part_aliases.get(&key).cloned().unwrap_or_default();
        if let Some(base) = self.bases.get_mut(key) {
            base.set_removal_raw(Some(reason));
        }
        let seat = self.sections.remove(o, &self.barrier);
        let tick = self.tick_list.remove(o);
        if self.tracker.contains(id.get()) {
            self.tracking_inner().retire(id.get());
        }
        let record = LiveRecord {
            id,
            kind,
            persistent,
        };
        let departure = if reason == RemovalReason::ChangedDimension {
            DepartureEvent::Transferred(record)
        } else {
            DepartureEvent::Removed(record)
        };
        let notice = Notice::Left { at: o, id, reason };
        if self.journal.is_open() {
            self.departures.stage(departure);
            self.notices.push_staged(notice);
            self.pending_removals.push(PendingRemoval {
                key,
                directory: dir_row,
                part_aliases,
            });
            self.journal.push_inverse(Inverse::Removed {
                key,
                was_reason,
                directory: dir_row,
                seat,
                tick,
            });
        } else {
            authority.on_remove_retire(dir_row, &part_aliases);
            self.forget_dragon_parts(key);
            self.part_aliases.remove(&key);
            if let Some(row) = dir_row {
                self.directory.remove_exact(row);
            }
            self.departures.stage(departure);
            self.departures.release_at_root_commit();
            self.notices.push_released(notice);
            self.bases.remove(key, &self.barrier);
            self.lookup_order.remove(key);
            self.cold.remove(key);
            self.bounds.remove(key);
            self.bodies.remove(key);
        }
        Some(RemovedEntity {
            key,
            id,
            kind,
            reason,
            seat,
            tick,
        })
    }
}

/// Entities whose store-side spawn or removal was unwound by `abort_host_scope`.
#[derive(Debug, Default)]
pub struct AbortedHostScope {
    pub unwound_spawns: Vec<(EntityKey, EntityTypeKey, u32)>,
    pub restored_removals: Vec<EntityKey>,
}

impl EntityStore<ServerOccupant> {
    pub fn split_for_k9_pass(
        &mut self,
        _rest: &LevelAtRest,
    ) -> (
        &mut TrackOrder<PlayerBody>,
        &mut Vec<TrackOutput>,
        StoreTrackRead<'_>,
    ) {
        let Self {
            bases,
            cold,
            bodies,
            players,
            directory,
            tracker,
            tracker_stream,
            ..
        } = self;
        (
            tracker,
            tracker_stream,
            StoreTrackRead {
                bases,
                cold,
                bodies,
                players,
                directory,
            },
        )
    }

    /// Opens a pinned transactional server root scope bound to the shared `ServerDirectory`.
    pub fn edit_server<'a>(
        &'a mut self,
        directory: &'a mut ServerDirectory,
        pin: LevelPin,
    ) -> ServerEdit<'a> {
        let level = self.lifetime.instance;
        self.begin_scope_pinned(pin);
        ServerEdit {
            core: EditCore {
                store: self,
                authority: ServerMembership { directory, level },
                opened_scopes: 1,
            },
            pin: None,
            root_depth: 1,
        }
    }

    /// Opens a pinned direct server edit bound to the shared `ServerDirectory` for immediate root commits.
    pub fn edit_server_direct<'a>(
        &'a mut self,
        directory: &'a mut ServerDirectory,
        pin: LevelPin,
    ) -> ServerEdit<'a> {
        assert_eq!(
            pin.lifetime(),
            self.lifetime,
            "server edit pin must match exact level lifetime"
        );
        let level = self.lifetime.instance;
        ServerEdit {
            core: EditCore {
                store: self,
                authority: ServerMembership { directory, level },
                opened_scopes: 0,
            },
            pin: Some(pin),
            root_depth: 0,
        }
    }

    /// Opens one atomic two-level transfer boundary sharing `ServerDirectory` across source and destination.
    pub fn edit_server_transfer<'a>(
        source: &'a mut Self,
        dest: &'a mut Self,
        directory: &'a mut ServerDirectory,
        from_pin: LevelPin,
        to_pin: LevelPin,
    ) -> ServerTransferEdit<'a> {
        ServerTransferEdit::open(source, dest, directory, from_pin, to_pin)
    }

    /// Opens a host-transaction journal scope pinned to this level's lifetime, nesting if already open.
    pub fn begin_host_scope_pinned(&mut self, pin: LevelPin) -> usize {
        if self.journal.is_open() {
            assert_eq!(
                pin.lifetime(),
                self.lifetime,
                "host scope pin must match exact level lifetime"
            );
            drop(pin);
            self.begin_nested_scope()
        } else {
            self.begin_scope_pinned(pin)
        }
    }

    /// Commits one host-transaction journal scope, retiring pending removals and pin at the root.
    pub fn commit_host_scope(&mut self, directory: &mut ServerDirectory) -> Option<CommitOutcome> {
        let mut authority = ServerMembership {
            directory,
            level: self.lifetime.instance,
        };
        let (outcome, released_pin) = self.commit_scope_with(&mut authority)?;
        drop(released_pin);
        Some(outcome)
    }

    /// Aborts one host-transaction journal scope and returns unwound spawns and restored removals for body sync.
    pub fn abort_host_scope(
        &mut self,
        directory: &mut ServerDirectory,
    ) -> Option<AbortedHostScope> {
        self.journal.flush_pending_tag_undo();
        let start = self.journal.current_frame()?.inverse_start;
        let mut report = AbortedHostScope::default();
        for inv in self.journal.inverse()[start..].iter().rev() {
            match inv {
                Inverse::Spawned { key, directory, .. } => {
                    if let Some(base) = self.bases.get(*key) {
                        let id = directory.map_or(base.id.get(), |row| row.id.get());
                        report.unwound_spawns.push((*key, base.kind, id));
                    }
                }
                Inverse::Removed {
                    key, was_reason, ..
                } if was_reason.is_none() => {
                    report.restored_removals.push(*key);
                }
                _ => {}
            }
        }
        let mut authority = ServerMembership {
            directory,
            level: self.lifetime.instance,
        };
        let (ok, released_pin) = self.abort_scope_with(&mut authority);
        drop(released_pin);
        ok.then_some(report)
    }

    fn player_turn_view_inner(
        &mut self,
        body: PlayerBody,
    ) -> Option<(
        LivePlayerMut<'_, ServerOccupant>,
        StoreQueryView<'_, ServerOccupant>,
    )> {
        self.journal.flush_pending_tag_undo();
        let (active_player, other_players) = self.players.split_around_mut(body)?;
        Some((
            LivePlayerMut {
                player: body,
                body: active_player,
                journal: &mut self.journal,
            },
            StoreQueryView {
                lifetime: self.lifetime,
                actor: ServerOccupant::Player(body),
                bases: BaseQueryRef::Whole(&self.bases),
                bodies: BodyQueryRef::Whole(&self.bodies),
                cold: &self.cold,
                bounds: &self.bounds,
                players: PlayerQueryRef::Split(other_players),
                riding: &self.riding,
                sections: &self.sections,
                tick_list: &self.tick_list,
                directory: &self.directory,
            },
        ))
    }
}

impl EntityStore<ClientOccupant> {
    /// Opens a direct local client edit capability over this replica store.
    pub fn edit(&mut self) -> ClientEdit<'_> {
        ClientEdit {
            core: EditCore {
                store: self,
                authority: ClientMembership,
                opened_scopes: 0,
            },
        }
    }

    /// Opens a pinned transactional client edit scope that auto-aborts on drop unless committed.
    pub fn edit_scoped(&mut self, pin: LevelPin) -> ClientEdit<'_> {
        self.begin_scope_pinned(pin);
        ClientEdit {
            core: EditCore {
                store: self,
                authority: ClientMembership,
                opened_scopes: 1,
            },
        }
    }
}

impl<O: OccupantKey> SyncedHost<O> for EntityStore<O> {
    fn has_class(&self, occupant: O, class: ClassId) -> Option<bool> {
        if let Some(key) = occupant.entity_key() {
            let base = self.bases.get(key)?;
            if base.is_removed() {
                return None;
            }
            return Some(
                kind_spec(base.kind).map_or(class == ClassId::Entity, |spec| spec.has_class(class)),
            );
        }
        if let Some(body) = occupant.player_body() {
            if !self.players.contains(body) {
                return None;
            }
            return Some(kind_spec(vt::PLAYER).is_some_and(|spec| spec.has_class(class)));
        }
        None
    }

    fn read_plain(&self, occupant: O, index: u8) -> Option<SyncedWireValue> {
        if let Some(key) = occupant.entity_key() {
            let base = self.bases.get(key)?;
            return if index < 8 {
                read_base_slot(base.synced(), self.cold.get(key), index)
            } else {
                self.bodies.get(key)?.read_plain(index)
            };
        }
        if let Some(body) = occupant.player_body() {
            let player = self.players.get(body)?;
            return if index < 8 {
                read_base_slot(&player.base, Some(&player.cold), index)
            } else {
                player.read_plain(index)
            };
        }
        None
    }

    fn write_plain(
        &mut self,
        occupant: O,
        index: u8,
        value: SyncedWireValue,
    ) -> Option<SyncedWireValue> {
        if let Some(key) = occupant.entity_key() {
            return if index < 8 {
                let base = self.bases.get_mut(key)?;
                let cold = self.cold.get_mut(key);
                write_base_slot(base.synced_mut(), cold, index, value)
            } else {
                self.bodies.get_mut(key)?.write_plain(index, value)
            };
        }
        if let Some(body) = occupant.player_body() {
            let player = self.players.get_mut(body)?;
            return if index < 8 {
                write_base_slot(&mut player.base, Some(&mut player.cold), index, value)
            } else {
                player.write_plain(index, value)
            };
        }
        None
    }

    fn identified_slot(&self, occupant: O, index: u8) -> Option<IdentifiedSlotRef<'_>> {
        if let Some(key) = occupant.entity_key() {
            return self.bodies.get(key)?.identified_slot(index);
        }
        if let Some(body) = occupant.player_body() {
            return self.players.get(body)?.identified_slot(index);
        }
        None
    }

    fn identified_slot_mut(&mut self, occupant: O, index: u8) -> Option<IdentifiedSlotMut<'_>> {
        if let Some(key) = occupant.entity_key() {
            return self.bodies.get_mut(key)?.identified_slot_mut(index);
        }
        if let Some(body) = occupant.player_body() {
            return self.players.get_mut(body)?.identified_slot_mut(index);
        }
        None
    }

    fn is_dirty(&self, occupant: O, index: u8) -> bool {
        if let Some(key) = occupant.entity_key() {
            return if index < 8 {
                self.bases
                    .get(key)
                    .is_some_and(|b| b.synced().is_slot_dirty(index))
            } else {
                self.bodies
                    .get(key)
                    .is_some_and(|b| b.header().is_dirty(SyncedHeader::bit_of(index)))
            };
        }
        if let Some(body) = occupant.player_body() {
            return if index < 8 {
                self.players
                    .get(body)
                    .is_some_and(|p| p.base.is_slot_dirty(index))
            } else {
                self.players
                    .get(body)
                    .is_some_and(|p| p.synced.header.is_dirty(SyncedHeader::bit_of(index)))
            };
        }
        false
    }

    fn set_dirty(&mut self, occupant: O, index: u8, dirty: bool) {
        if let Some(key) = occupant.entity_key() {
            if index < 8 {
                if let Some(base) = self.bases.get_mut(key) {
                    base.synced_mut().set_slot_dirty(index, dirty);
                }
            } else if let Some(body) = self.bodies.get_mut(key) {
                body.header_mut()
                    .set_dirty_bit(SyncedHeader::bit_of(index), dirty);
            }
            return;
        }
        if let Some(body) = occupant.player_body()
            && let Some(player) = self.players.get_mut(body)
        {
            if index < 8 {
                player.base.set_slot_dirty(index, dirty);
            } else {
                player
                    .synced
                    .header
                    .set_dirty_bit(SyncedHeader::bit_of(index), dirty);
            }
        }
    }

    fn journal(&mut self) -> Option<&mut dyn SyncedJournalSink<O>> {
        Some(&mut self.journal)
    }

    fn run_on_set(&mut self, occupant: O, index: u8) {
        if let Some(slot) = self.slot_spec(occupant, index) {
            effects_server::run_on_set(&mut StoreEffects(self), occupant, slot);
        }
    }
}

impl<O: OccupantKey> EntityStore<O> {
    fn slot_spec(&self, occupant: O, index: u8) -> Option<&'static SlotSpec> {
        let kind = match occupant.entity_key() {
            Some(key) => self.bases.get(key)?.kind,
            None => vt::PLAYER,
        };
        kind_spec(kind)?.layout.slots.get(usize::from(index))
    }

    /// The latches `key`'s body has raised; zero for a gone entity or a body that carries none.
    pub fn derived_latch_flags(&self, key: EntityKey) -> u32 {
        self.bodies.get(key).map_or(0, FamilyBody::latch_flags)
    }

    /// Raises `bit` on the occupant's body latches, journaling the previous flags when a scope is open.
    fn latch_body(&mut self, occupant: O, bit: u32) {
        let Some(key) = occupant.entity_key() else {
            return;
        };
        let Some(body) = self.bodies.get_mut(key) else {
            return;
        };
        let Some(latch) = body.latch_flags_mut() else {
            return;
        };
        let was = *latch;
        if (was & bit) != 0 {
            return;
        }
        *latch = was | bit;
        if self.journal.is_open() {
            self.journal
                .record_derived(occupant, DerivedUndo::LatchFlags(was));
        }
    }

    /// Reads and clears non-display `EFFECT_LATCH_*` bits on `occupant`, journaling previous flags when scoped.
    fn take_effect_latches(&mut self, occupant: O) -> u32 {
        self.journal.flush_pending_tag_undo();
        let Some(key) = occupant.entity_key() else {
            return 0;
        };
        let Some(body) = self.bodies.get_mut(key) else {
            return 0;
        };
        let Some(latch) = body.latch_flags_mut() else {
            return 0;
        };
        let was = *latch;
        let taken = was & EFFECT_LATCH_ALL_MASK;
        if taken == 0 {
            return 0;
        }
        *latch = was & !EFFECT_LATCH_ALL_MASK;
        if self.journal.is_open() {
            self.journal
                .record_derived(occupant, DerivedUndo::LatchFlags(was));
        }
        taken
    }

    /// Replaces `key`'s box with one an `on_set` effect derived, journaling the previous box when a scope is open.
    fn set_derived_bounds(
        &mut self,
        occupant: O,
        key: EntityKey,
        new_aabb: Aabb,
        width: f32,
        height: f32,
    ) {
        let prev = self.bounds.insert(key, new_aabb);
        if self.journal.is_open()
            && let Some(aabb) = prev
            && aabb != new_aabb
        {
            self.journal.record_derived(
                occupant,
                DerivedUndo::Bounds {
                    width,
                    height,
                    eye_height: 0.0,
                    aabb,
                },
            );
        }
    }

    /// `Entity.refreshDimensions` for the store-owned bodies whose size follows a synced slot.
    fn refresh_dimensions(&mut self, occupant: O) {
        let Some(key) = occupant.entity_key() else {
            return;
        };
        let (Some(base), Some(body)) = (self.bases.get(key), self.bodies.get(key)) else {
            return;
        };
        let pos = base.position();
        let sized =
            |(width, height): (f32, f32)| (centered_aabb(pos, width, height), width, height);
        let mut defer_mob = false;
        let derived = match body {
            FamilyBody::Cloud(b) => Some(sized((b.radius() * 2.0, 0.5))),
            FamilyBody::Interaction(b) => Some(sized(b.dims())),
            FamilyBody::ArmorStand(b) => Some(sized(armor_stand_dimensions(b.client_flags()))),
            FamilyBody::Mob(_) | FamilyBody::Mannequin(_) | FamilyBody::PlayerReplica(_) => {
                defer_mob = true;
                None
            }
            _ => None,
        };
        if let Some((aabb, width, height)) = derived {
            self.set_derived_bounds(occupant, key, aabb, width, height);
        } else if defer_mob {
            self.latch_body(occupant, EFFECT_LATCH_MOB_DIMENSIONS);
        }
    }

    /// `HangingEntity.recalculateBoundingBox` for item frames and paintings.
    fn recalculate_hanging_box(&mut self, occupant: O) {
        let Some(key) = occupant.entity_key() else {
            return;
        };
        let Some(pos) = self.bases.get(key).map(EntityBase::position) else {
            return;
        };
        let aabb = match self.bodies.get(key) {
            Some(FamilyBody::ItemFrame(b)) => item_frame_aabb(pos, b.hanging().data_direction.0),
            Some(FamilyBody::Painting(b)) => {
                let (width, height) = match &b.painting().data_painting_variant_id.0 {
                    PaintingHolder::Direct(variant) | PaintingHolder::Reference { variant, .. } => {
                        (variant.width, variant.height)
                    }
                };
                painting_aabb(pos, b.hanging().data_direction.0, width, height)
            }
            _ => return,
        };
        let size = aabb.size();
        self.set_derived_bounds(occupant, key, aabb, size.x as f32, size.y as f32);
    }

    /// `Display.updateCulling`: the box spans the display's width and height from its position.
    fn update_display_culling(&mut self, occupant: O) {
        let Some(key) = occupant.entity_key() else {
            return;
        };
        let Some(FamilyBody::Display(display)) = self.bodies.get(key) else {
            return;
        };
        let Some(pos) = self.bases.get(key).map(EntityBase::position) else {
            return;
        };
        let width = display.display.data_width_id;
        let height = display.display.data_height_id;
        let new_aabb = if width > 0.0 && height > 0.0 {
            let half = f64::from(width) * 0.5;
            Aabb::new(
                Vec3::new(pos.x - half, pos.y, pos.z - half),
                Vec3::new(pos.x + half, pos.y + f64::from(height), pos.z + half),
            )
        } else {
            Aabb::new(pos, pos)
        };
        self.set_derived_bounds(occupant, key, new_aabb, width, height);
    }
}

/// The server `on_set` bodies, each writing only store-owned derived state through the store's journal.
struct StoreEffects<'a, O: OccupantKey>(&'a mut EntityStore<O>);

impl<O: OccupantKey> ServerEffectBodies<O> for StoreEffects<'_, O> {
    fn refresh_dimensions(&mut self, at: O) {
        self.0.refresh_dimensions(at);
    }
    fn display_update_culling(&mut self, at: O) {
        self.0.update_display_culling(at);
    }
    fn display_latch_start_tick(&mut self, at: O) {
        self.0.latch_body(at, DISPLAY_LATCH_START_TICK);
    }
    fn display_latch_interpolation_duration(&mut self, at: O) {
        self.0.latch_body(at, DISPLAY_LATCH_INTERP_DURATION);
    }
    fn display_latch_render_state(&mut self, at: O) {
        self.0.latch_body(at, DISPLAY_LATCH_RENDER_STATE);
    }
    fn armadillo_reset_state_ticks(&mut self, at: O) {
        self.0.latch_body(at, EFFECT_LATCH_ARMADILLO_STATE);
    }
    fn camel_sync_dash_cooldown(&mut self, at: O) {
        self.0.latch_body(at, EFFECT_LATCH_CAMEL_DASH);
    }
    fn nautilus_sync_dash_cooldown(&mut self, at: O) {
        self.0.latch_body(at, EFFECT_LATCH_NAUTILUS_DASH);
    }
    fn frog_pose_animations(&mut self, at: O) {
        self.0.latch_body(at, EFFECT_LATCH_FROG_POSE);
    }
    fn sniffer_sync_state_and_dimensions(&mut self, at: O) {
        self.0.latch_body(at, EFFECT_LATCH_SNIFFER_STATE);
        self.0.refresh_dimensions(at);
    }
    fn armor_stand_sync_client_flags(&mut self, at: O) {
        self.0.refresh_dimensions(at);
        self.0.latch_body(at, EFFECT_LATCH_ARMOR_STAND_FLAGS);
    }
    fn hanging_set_direction(&mut self, at: O) {
        self.0.recalculate_hanging_box(at);
    }
    fn item_frame_on_item_changed(&mut self, at: O) {
        self.0.latch_body(at, EFFECT_LATCH_ITEM_FRAME_ITEM);
    }
    fn hanging_recalculate_bounding_box(&mut self, at: O) {
        self.0.recalculate_hanging_box(at);
    }
    fn guardian_reset_attack_target(&mut self, at: O) {
        self.0.latch_body(at, EFFECT_LATCH_GUARDIAN_TARGET);
    }
    fn phantom_update_size_info(&mut self, at: O) {
        self.0.latch_body(at, EFFECT_LATCH_MOB_DIMENSIONS);
    }
    fn shulker_rebuild_bounding_box(&mut self, at: O) {
        self.0.latch_body(at, EFFECT_LATCH_MOB_DIMENSIONS);
    }
    fn cube_mob_sync_size(&mut self, at: O) {
        self.0.latch_body(at, EFFECT_LATCH_MOB_DIMENSIONS);
    }
    fn sulfur_cube_sync_fuse(&mut self, at: O) {
        self.0.latch_body(at, EFFECT_LATCH_SULFUR_FUSE);
    }
    fn warden_pose_animations(&mut self, at: O) {
        self.0.latch_body(at, EFFECT_LATCH_WARDEN_POSE);
    }
    fn fishing_hook_sync_hooked_entity(&mut self, at: O) {
        self.0.latch_body(at, EFFECT_LATCH_HOOK_ENTITY);
    }
    fn fishing_hook_sync_biting(&mut self, at: O) {
        self.0.latch_body(at, EFFECT_LATCH_HOOK_BITING);
    }
    fn arrow_sync_in_ground_shake(&mut self, at: O) {
        self.0.latch_body(at, EFFECT_LATCH_ARROW_SHAKE);
    }
    fn command_cart_sync_last_output(&mut self, at: O) {
        self.0.latch_body(at, EFFECT_LATCH_CMD_CART_OUTPUT);
    }
    fn command_cart_sync_command(&mut self, at: O) {
        self.0.latch_body(at, EFFECT_LATCH_CMD_CART_CMD);
    }
}

#[derive(Debug)]
pub struct StoreView<'a, O: OccupantKey> {
    store: &'a EntityStore<O>,
}

impl<O: OccupantKey> Copy for StoreView<'_, O> {}

impl<O: OccupantKey> Clone for StoreView<'_, O> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'a, O: OccupantKey> StoreView<'a, O> {
    #[inline]
    pub const fn lifetime(&self) -> LevelLifetime {
        self.store.lifetime
    }

    #[inline]
    pub const fn instance(&self) -> LevelInstance {
        self.store.lifetime.instance
    }

    #[inline]
    pub const fn level(&self) -> LevelKey {
        self.store.lifetime.key
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.store.bases.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.store.bases.is_empty()
    }

    #[inline]
    pub fn base(&self, key: EntityKey) -> Option<&'a EntityBase> {
        self.store.bases.get(key)
    }

    #[inline]
    pub fn is_live(&self, key: EntityKey) -> bool {
        self.store.bases.get(key).is_some_and(|b| !b.is_removed())
    }

    #[inline]
    pub fn cold(&self, key: EntityKey) -> Option<&'a ColdBase> {
        self.store.cold.get(key)
    }

    #[inline]
    pub fn bounds(&self, key: EntityKey) -> Option<Aabb> {
        self.store.bounds.get(key).copied()
    }

    #[inline]
    pub fn body(&self, key: EntityKey) -> Option<&'a FamilyBody> {
        self.store.bodies.get(key)
    }

    #[inline]
    pub fn player_body(&self, body: PlayerBody) -> Option<&'a PlayerSyncedBody> {
        self.store.players.get(body)
    }

    #[inline]
    pub fn riding(&self) -> &'a RidingGraph<O> {
        &self.store.riding
    }

    #[inline]
    pub fn tracker(&self) -> &'a TrackOrder<PlayerBody> {
        &self.store.tracker
    }

    #[inline]
    pub fn is_ticking(&self, o: O) -> bool {
        self.store.tick_list.contains(o)
    }

    #[inline]
    pub fn sections(&self) -> &'a SectionIndex<O> {
        &self.store.sections
    }

    #[inline]
    pub fn tick_list(&self) -> &'a TickList<O> {
        &self.store.tick_list
    }

    #[inline]
    pub fn directory(&self) -> &'a EntityDirectory {
        &self.store.directory
    }

    #[inline]
    pub fn barrier(&self) -> &'a StoreBarrier {
        &self.store.barrier
    }

    #[inline]
    pub fn section_of(&self, o: O) -> Option<SectionSeat> {
        self.store.sections.section_of(o)
    }

    #[inline]
    pub fn iter_bases(&self) -> impl ExactSizeIterator<Item = (EntityKey, &'a EntityBase)> {
        self.store.bases.iter()
    }

    #[inline]
    pub fn part_aliases(&self, key: EntityKey) -> &'a [(EntityId, PartAlias)] {
        self.store.part_aliases(key)
    }

    #[inline]
    pub fn dragon_parts(&self) -> &'a [DragonPartBox] {
        &self.store.dragon_parts
    }

    /// Runs one route-owned query over `bounds` (`query::visit_store`).
    pub fn visit(
        &self,
        bounds: Aabb,
        route: QueryRoute<'_, O>,
        visitor: impl FnMut(QueryHit<O>) -> QueryControl,
    ) {
        visit_store(*self, bounds, route, visitor);
    }

    pub fn iter_live_bases(
        &self,
    ) -> impl Iterator<Item = (EntityKey, &'a EntityBase)> + use<'a, O> {
        self.store.iter_live_bases()
    }

    pub fn iter_live_lookup_order(
        &self,
    ) -> impl Iterator<Item = (EntityKey, &'a EntityBase)> + use<'a, O> {
        self.store.iter_live_lookup_order()
    }

    pub fn iter_live_keys(&self) -> impl Iterator<Item = EntityKey> + use<'a, O> {
        self.store.iter_live_keys()
    }

    pub fn live_count(&self) -> usize {
        self.store.live_count()
    }

    #[inline]
    pub fn by_id(&self, id: EntityId) -> Option<ServerOccupant> {
        self.store.by_id(id)
    }

    #[inline]
    pub fn by_uuid(&self, uuid: u128) -> Option<ServerOccupant> {
        self.store.by_uuid(uuid)
    }
}

trait MembershipAuthority<O: OccupantKey> {
    fn on_spawn_unwind(
        &mut self,
        row: Option<DirectoryRow>,
        part_aliases: &[(EntityId, PartAlias)],
    );

    fn on_remove_retire(
        &mut self,
        row: Option<DirectoryRow>,
        part_aliases: &[(EntityId, PartAlias)],
    );
}

struct ServerMembership<'a> {
    directory: &'a mut ServerDirectory,
    level: LevelInstance,
}

impl MembershipAuthority<ServerOccupant> for ServerMembership<'_> {
    fn on_spawn_unwind(
        &mut self,
        row: Option<DirectoryRow>,
        part_aliases: &[(EntityId, PartAlias)],
    ) {
        // ORDER-FREE: slice in fixed part-index order
        for &(part_id, alias) in part_aliases {
            self.directory.remove_part_exact(part_id, alias);
        }
        if let Some(row) = row {
            self.directory.remove_exact(self.level, row);
        }
    }

    fn on_remove_retire(
        &mut self,
        row: Option<DirectoryRow>,
        part_aliases: &[(EntityId, PartAlias)],
    ) {
        // ORDER-FREE: slice in fixed part-index order
        for &(part_id, alias) in part_aliases {
            self.directory.remove_part_exact(part_id, alias);
        }
        if let Some(row) = row {
            self.directory.remove_exact(self.level, row);
        }
    }
}

struct ClientMembership;

impl MembershipAuthority<ClientOccupant> for ClientMembership {
    fn on_spawn_unwind(
        &mut self,
        _row: Option<DirectoryRow>,
        _part_aliases: &[(EntityId, PartAlias)],
    ) {
    }

    fn on_remove_retire(
        &mut self,
        _row: Option<DirectoryRow>,
        _part_aliases: &[(EntityId, PartAlias)],
    ) {
    }
}

struct EditCore<'a, O: OccupantKey, A: MembershipAuthority<O>> {
    store: &'a mut EntityStore<O>,
    authority: A,
    opened_scopes: usize,
}

impl<'a, O: OccupantKey, A: MembershipAuthority<O>> EditCore<'a, O, A> {
    #[inline]
    fn view(&self) -> StoreView<'_, O> {
        StoreView { store: self.store }
    }

    #[inline]
    const fn lifetime(&self) -> LevelLifetime {
        self.store.lifetime
    }

    #[inline]
    fn is_journal_open(&self) -> bool {
        self.store.journal.is_open()
    }

    #[inline]
    fn journal_depth(&self) -> usize {
        self.store.journal.depth()
    }

    fn commit_scope_keep_pin(&mut self) -> Option<(CommitOutcome, Option<LevelPin>)> {
        if self.opened_scopes == 0 {
            return None;
        }
        let result = self.store.commit_scope_with(&mut self.authority)?;
        self.opened_scopes -= 1;
        Some(result)
    }

    fn abort_scope_keep_pin(&mut self) -> (bool, Option<LevelPin>) {
        if self.opened_scopes == 0 {
            return (false, None);
        }
        let (ok, pin) = self.store.abort_scope_with(&mut self.authority);
        if ok {
            self.opened_scopes -= 1;
        }
        (ok, pin)
    }

    fn remove(&mut self, key: EntityKey, reason: RemovalReason) -> Option<RemovedEntity> {
        self.remove_with_persistence(key, reason, reason.should_save())
    }

    fn remove_with_persistence(
        &mut self,
        key: EntityKey,
        reason: RemovalReason,
        persistent: bool,
    ) -> Option<RemovedEntity> {
        self.store
            .remove_inner(key, reason, persistent, &mut self.authority)
    }

    fn set_position(&mut self, at: O, to: Vec3) -> MoveOutcome {
        if !MoveGate::is_finite(to) {
            return MoveOutcome::Skipped;
        }
        let Some(key) = at.entity_key() else {
            return MoveOutcome::Missing;
        };
        let Some(from_pos) = self
            .store
            .bases
            .get(key)
            .filter(|b| !b.is_removed())
            .map(EntityBase::position)
        else {
            return MoveOutcome::Missing;
        };
        let delta = from_pos.vector_to(to);
        let mut gate = MoveGate::arm(MoverType::SelfMovement, delta);
        let moved_bounds = self
            .store
            .bounds
            .get(key)
            .copied()
            .map(|aabb| aabb.move_by(delta));
        gate.resolve(delta, moved_bounds);
        self.apply_entity_move(at, key, from_pos, to, &gate)
    }

    fn move_entity(&mut self, at: O, gate: &MoveGate) -> MoveOutcome {
        if gate.skipped() {
            return MoveOutcome::Skipped;
        }
        let Some(key) = at.entity_key() else {
            return MoveOutcome::Missing;
        };
        let Some(from_pos) = self
            .store
            .bases
            .get(key)
            .filter(|b| !b.is_removed())
            .map(EntityBase::position)
        else {
            return MoveOutcome::Missing;
        };
        let to_pos = from_pos.add_vector(gate.resolved());
        if !MoveGate::is_finite(to_pos) {
            return MoveOutcome::Skipped;
        }
        self.apply_entity_move(at, key, from_pos, to_pos, gate)
    }

    fn apply_entity_move(
        &mut self,
        at: O,
        key: EntityKey,
        from_pos: Vec3,
        to_pos: Vec3,
        gate: &MoveGate,
    ) -> MoveOutcome {
        self.store.journal.flush_pending_tag_undo();
        if let Some(base) = self.store.bases.get_mut(key) {
            base.set_position_raw(to_pos);
        }
        let old_bounds = self.store.bounds.get(key).copied();
        if let Some(new_bounds) = gate.bounds() {
            self.store.bounds.insert(key, new_bounds);
            if self.store.journal.is_open()
                && let Some(was_aabb) = old_bounds
            {
                self.store.journal.record_derived(
                    at,
                    DerivedUndo::Bounds {
                        width: 0.0,
                        height: 0.0,
                        eye_height: 0.0,
                        aabb: was_aabb,
                    },
                );
            }
        }
        let from_seat = self.store.sections.section_of(at);
        let to_section = section_for_position(to_pos);
        let moved_seats = match from_seat {
            Some(from) if from.section != to_section => {
                self.store.sections.move_section(at, to_section)
            }
            _ => None,
        };
        let (record_from, record_to) = match moved_seats {
            Some((from, to)) => (Some(from), Some(to)),
            None => (from_seat, from_seat),
        };
        let section_changed = moved_seats.is_some();
        let notice = Notice::Moved {
            at,
            from: from_pos,
            to: to_pos,
            section_changed,
        };
        if self.store.journal.is_open() {
            let (undo_from, undo_to) = match moved_seats {
                Some((from, to)) => (Some(from), Some(to)),
                None => (None, None),
            };
            self.store.journal.push_inverse(Inverse::Moved {
                at,
                from_pos,
                from_seat: undo_from,
                to_seat: undo_to,
            });
            self.store.notices.push_staged(notice);
        } else {
            self.store.notices.push_released(notice);
        }
        MoveOutcome::Moved(MoveRecord {
            cause: gate.cause(),
            requested: gate.requested(),
            applied: gate.resolved(),
            from_pos,
            to_pos,
            from_section: record_from,
            to_section: record_to,
            bounds: gate.bounds().or(old_bounds),
            overridden: gate.overridden(),
        })
    }

    fn move_occupant_section(
        &mut self,
        at: O,
        from_pos: Vec3,
        to_pos: Vec3,
    ) -> Option<(SectionSeat, SectionSeat)> {
        self.store.journal.flush_pending_tag_undo();
        let to_section = section_for_position(to_pos);
        let moved = self.store.sections.move_section(at, to_section);
        let section_changed = moved.is_some();
        let notice = Notice::Moved {
            at,
            from: from_pos,
            to: to_pos,
            section_changed,
        };
        if self.store.journal.is_open() {
            let (undo_from, undo_to) = match moved {
                Some((from, to)) => (Some(from), Some(to)),
                None => (None, None),
            };
            self.store.journal.push_inverse(Inverse::Moved {
                at,
                from_pos,
                from_seat: undo_from,
                to_seat: undo_to,
            });
            self.store.notices.push_staged(notice);
        } else {
            self.store.notices.push_released(notice);
        }
        moved
    }

    fn set_ticking(&mut self, o: O, on: bool) -> bool {
        self.store.journal.flush_pending_tag_undo();
        let changed = if on {
            let added = self.store.tick_list.add(o);
            if added && self.store.journal.is_open() {
                self.store
                    .journal
                    .push_inverse(Inverse::Ticking { o, was: None });
            }
            added
        } else {
            let removed = self.store.tick_list.remove(o);
            if let Some(idx) = removed
                && self.store.journal.is_open()
            {
                self.store
                    .journal
                    .push_inverse(Inverse::Ticking { o, was: Some(idx) });
            }
            removed.is_some()
        };
        if changed {
            let notice = Notice::Ticking { at: o, active: on };
            if self.store.journal.is_open() {
                self.store.notices.push_staged(notice);
            } else {
                self.store.notices.push_released(notice);
            }
        }
        changed
    }

    fn start_riding(
        &mut self,
        rider: O,
        vehicle: O,
        force: bool,
        rules: &dyn RideRules<O>,
    ) -> Result<(), RideRefusal> {
        self.store.journal.flush_pending_tag_undo();
        let undo = self
            .store
            .riding
            .start_riding(rider, vehicle, force, rules)?;
        let notice = Notice::Rode {
            rider,
            vehicle: Some(vehicle),
        };
        if self.store.journal.is_open() {
            self.store.journal.record_rode(undo);
            self.store.notices.push_staged(notice);
        } else {
            self.store.notices.push_released(notice);
        }
        Ok(())
    }

    fn stop_riding(&mut self, rider: O) -> bool {
        self.store.journal.flush_pending_tag_undo();
        let Some(undo) = self.store.riding.stop_riding(rider) else {
            return false;
        };
        let notice = Notice::Rode {
            rider,
            vehicle: None,
        };
        if self.store.journal.is_open() {
            self.store.journal.record_rode(undo);
            self.store.notices.push_staged(notice);
        } else {
            self.store.notices.push_released(notice);
        }
        true
    }

    fn eject_passengers(&mut self, vehicle: O) -> usize {
        self.store.journal.flush_pending_tag_undo();
        let undos = self.store.riding.eject_passengers(vehicle);
        let count = undos.len();
        for undo in undos {
            let notice = Notice::Rode {
                rider: undo.rider,
                vehicle: None,
            };
            if self.store.journal.is_open() {
                self.store.journal.record_rode(undo);
                self.store.notices.push_staged(notice);
            } else {
                self.store.notices.push_released(notice);
            }
        }
        count
    }

    fn latch_jump(&mut self, vehicle: O, power: u8) -> bool {
        self.store.journal.flush_pending_tag_undo();
        let was = self.store.riding.ride_state_raw(vehicle);
        if !self.store.riding.latch_jump(vehicle, power) {
            return false;
        }
        if self.store.journal.is_open() {
            self.store.journal.record_ride_state(vehicle, was);
        }
        true
    }

    fn take_jump(&mut self, vehicle: O) -> Option<u8> {
        self.store.journal.flush_pending_tag_undo();
        let was = self.store.riding.ride_state_raw(vehicle);
        let power = self.store.riding.take_jump(vehicle)?;
        if self.store.journal.is_open() {
            self.store.journal.record_ride_state(vehicle, was);
        }
        Some(power)
    }

    fn tags(&mut self, o: O) -> Option<LiveTagsMut<'_>> {
        self.store.tags_inner(o)
    }

    fn synced(&mut self, o: O) -> Option<SyncedMut<'_, O>> {
        self.store.synced_inner(o)
    }

    fn tracking(&mut self) -> TrackingView<'_, PlayerBody> {
        self.store.tracking_inner()
    }

    #[inline]
    fn base(&self, key: EntityKey) -> Option<&EntityBase> {
        let base = self.store.bases.get(key)?;
        (!base.is_removed()).then_some(base)
    }

    #[inline]
    fn cold(&self, key: EntityKey) -> Option<&ColdBase> {
        if !self.store.bases.get(key).is_some_and(|b| !b.is_removed()) {
            return None;
        }
        self.store.cold.get(key)
    }

    #[inline]
    fn body(&self, key: EntityKey) -> Option<&FamilyBody> {
        if !self.store.bases.get(key).is_some_and(|b| !b.is_removed()) {
            return None;
        }
        self.store.bodies.get(key)
    }

    fn body_live(&mut self, key: EntityKey) -> Option<LiveBodyMut<'_, O>> {
        self.store.body_live_inner(key)
    }

    fn body_pair_live(
        &mut self,
        a: EntityKey,
        b: EntityKey,
    ) -> Option<(LiveBodyMut<'_, O>, LiveBodyMut<'_, O>)> {
        self.store.body_pair_live_inner(a, b)
    }

    fn turn_view(
        &mut self,
        actor: EntityKey,
    ) -> Option<(LiveActorMut<'_, O>, StoreQueryView<'_, O>)> {
        self.store.turn_view_inner(actor)
    }

    fn synced_base(&self, key: EntityKey) -> Option<&SyncedBase> {
        self.store.bases.get(key).map(EntityBase::synced)
    }

    fn is_synced_captured(&mut self, at: O, slot: u8) -> bool {
        self.store
            .journal
            .is_captured_in_current(super::journal::CaptureKey::Synced { at, slot })
    }

    fn record_synced_inverse(
        &mut self,
        at: O,
        slot: u8,
        was: SyncedSnapshotValue,
        was_dirty: bool,
    ) -> bool {
        self.store.journal.record_synced(at, slot, was, was_dirty)
    }

    fn record_derived_inverse(&mut self, at: O, undo: DerivedUndo) {
        self.store.journal.record_derived(at, undo);
    }

    fn record_rode_inverse(&mut self, undo: RideUndo<O>) {
        self.store.journal.record_rode(undo);
    }

    fn record_tracker_undo(&mut self, undo: TrackerUndo<PlayerBody>) {
        self.store.journal.record_tracker(undo);
    }

    fn emit_track_output(&mut self, output: TrackOutput) {
        if self.store.journal.is_open() {
            self.store.journal.push_track_output(output);
        } else {
            self.store.tracker_stream.push(output);
        }
    }

    fn push_notice(&mut self, notice: Notice<O>) {
        if self.store.journal.is_open() {
            self.store.notices.push_staged(notice);
        } else {
            self.store.notices.push_released(notice);
        }
    }

    fn set_bounds(
        &mut self,
        at: O,
        width: f32,
        height: f32,
        eye_height: f32,
        new_aabb: Aabb,
    ) -> Option<Aabb> {
        let key = at.entity_key()?;
        let prev = self.store.bounds.insert(key, new_aabb);
        if self.store.journal.is_open()
            && let Some(aabb) = prev
        {
            self.store.journal.record_derived(
                at,
                DerivedUndo::Bounds {
                    width,
                    height,
                    eye_height,
                    aabb,
                },
            );
        }
        prev
    }

    fn flush(&mut self) {
        self.store.journal.flush_pending_tag_undo();
    }
}

impl<O: OccupantKey, A: MembershipAuthority<O>> Drop for EditCore<'_, O, A> {
    fn drop(&mut self) {
        self.store.journal.flush_pending_tag_undo();
        while self.opened_scopes > 0 {
            let (_, pin) = self.store.abort_scope_with(&mut self.authority);
            drop(pin);
            self.opened_scopes -= 1;
        }
    }
}

/// Client-only local membership edit capability sharing `EditCore` with `ServerEdit`.
pub struct ClientEdit<'a> {
    core: EditCore<'a, ClientOccupant, ClientMembership>,
}

impl ClientEdit<'_> {
    #[inline]
    pub fn view(&self) -> StoreView<'_, ClientOccupant> {
        self.core.view()
    }

    #[inline]
    pub const fn lifetime(&self) -> LevelLifetime {
        self.core.lifetime()
    }

    #[inline]
    pub fn is_journal_open(&self) -> bool {
        self.core.is_journal_open()
    }

    #[inline]
    pub fn journal_depth(&self) -> usize {
        self.core.journal_depth()
    }

    pub fn begin_scope_pinned(&mut self, pin: LevelPin) -> usize {
        let depth = self.core.store.begin_scope_pinned(pin);
        self.core.opened_scopes += 1;
        depth
    }

    pub fn nested(&mut self) -> ClientEdit<'_> {
        self.core.store.begin_nested_scope();
        ClientEdit {
            core: EditCore {
                store: self.core.store,
                authority: ClientMembership,
                opened_scopes: 1,
            },
        }
    }

    pub fn commit_scope(&mut self) -> Option<CommitOutcome> {
        let (outcome, pin) = self.core.commit_scope_keep_pin()?;
        drop(pin);
        Some(outcome)
    }

    pub fn commit(mut self) -> Option<CommitOutcome> {
        self.commit_scope()
    }

    pub fn abort_scope(&mut self) -> bool {
        let (ok, pin) = self.core.abort_scope_keep_pin();
        drop(pin);
        ok
    }

    pub fn abort(mut self) -> bool {
        self.abort_scope()
    }

    pub fn spawn(
        &mut self,
        base: EntityBase,
        cold: ColdBase,
        bounds: Aabb,
        ticking: bool,
    ) -> Result<EntityKey, DirectoryClash> {
        let body = FamilyBody::for_kind(base.kind);
        self.spawn_with_body(base, cold, bounds, body, ticking)
    }

    pub fn spawn_with_body(
        &mut self,
        base: EntityBase,
        cold: ColdBase,
        bounds: Aabb,
        body: FamilyBody,
        ticking: bool,
    ) -> Result<EntityKey, DirectoryClash> {
        self.core.store.journal.flush_pending_tag_undo();
        let id = base.id;
        let kind = base.kind;
        let pos = base.position();
        let key = self.core.store.bases.alloc(base);
        if let Some(slot) = self.core.store.bases.get_mut(key) {
            slot.set_key(key);
        }
        self.core.store.lookup_order.push_back(key);
        self.core.store.cold.insert(key, cold);
        self.core.store.bounds.insert(key, bounds);
        self.core.store.bodies.insert(key, body);
        let o = ClientOccupant(key);
        let seat = self
            .core
            .store
            .sections
            .insert(o, section_for_position(pos));
        let added_tick = ticking && self.core.store.tick_list.add(o);
        let notice = Notice::Joined { at: o, id, kind };
        if self.core.store.journal.is_open() {
            self.core.store.journal.push_inverse(Inverse::Spawned {
                key,
                directory: None,
                part_aliases: Vec::new(),
                seat: Some(seat),
                ticked: added_tick,
            });
            self.core.store.notices.push_staged(notice);
        } else {
            self.core.store.notices.push_released(notice);
        }
        Ok(key)
    }

    pub fn remove(&mut self, key: EntityKey, reason: RemovalReason) -> Option<RemovedEntity> {
        self.core.remove(key, reason)
    }

    pub fn remove_with_persistence(
        &mut self,
        key: EntityKey,
        reason: RemovalReason,
        persistent: bool,
    ) -> Option<RemovedEntity> {
        self.core.remove_with_persistence(key, reason, persistent)
    }

    pub fn set_position(&mut self, at: ClientOccupant, to: Vec3) -> MoveOutcome {
        self.core.set_position(at, to)
    }

    pub fn move_entity(&mut self, at: ClientOccupant, gate: &MoveGate) -> MoveOutcome {
        self.core.move_entity(at, gate)
    }

    pub fn move_occupant_section(
        &mut self,
        at: ClientOccupant,
        from_pos: Vec3,
        to_pos: Vec3,
    ) -> Option<(SectionSeat, SectionSeat)> {
        self.core.move_occupant_section(at, from_pos, to_pos)
    }

    pub fn set_ticking(&mut self, o: ClientOccupant, on: bool) -> bool {
        self.core.set_ticking(o, on)
    }

    pub fn start_riding(
        &mut self,
        rider: ClientOccupant,
        vehicle: ClientOccupant,
        force: bool,
        rules: &dyn RideRules<ClientOccupant>,
    ) -> Result<(), RideRefusal> {
        self.core.start_riding(rider, vehicle, force, rules)
    }

    pub fn stop_riding(&mut self, rider: ClientOccupant) -> bool {
        self.core.stop_riding(rider)
    }

    pub fn eject_passengers(&mut self, vehicle: ClientOccupant) -> usize {
        self.core.eject_passengers(vehicle)
    }

    pub fn latch_jump(&mut self, vehicle: ClientOccupant, power: u8) -> bool {
        self.core.latch_jump(vehicle, power)
    }

    pub fn take_jump(&mut self, vehicle: ClientOccupant) -> Option<u8> {
        self.core.take_jump(vehicle)
    }

    pub fn tags(&mut self, o: ClientOccupant) -> Option<LiveTagsMut<'_>> {
        self.core.tags(o)
    }

    pub fn synced(&mut self, o: ClientOccupant) -> Option<SyncedMut<'_, ClientOccupant>> {
        self.core.synced(o)
    }

    pub fn tracking(&mut self) -> TrackingView<'_, PlayerBody> {
        self.core.tracking()
    }

    #[inline]
    pub fn base(&self, key: EntityKey) -> Option<&EntityBase> {
        self.core.base(key)
    }

    #[inline]
    pub fn cold(&self, key: EntityKey) -> Option<&ColdBase> {
        self.core.cold(key)
    }

    #[inline]
    pub fn body(&self, key: EntityKey) -> Option<&FamilyBody> {
        self.core.body(key)
    }

    pub fn body_live(&mut self, key: EntityKey) -> Option<LiveBodyMut<'_, ClientOccupant>> {
        self.core.body_live(key)
    }

    pub fn body_pair_live(
        &mut self,
        a: EntityKey,
        b: EntityKey,
    ) -> Option<(
        LiveBodyMut<'_, ClientOccupant>,
        LiveBodyMut<'_, ClientOccupant>,
    )> {
        self.core.body_pair_live(a, b)
    }

    pub fn turn_view(
        &mut self,
        actor: EntityKey,
    ) -> Option<(
        LiveActorMut<'_, ClientOccupant>,
        StoreQueryView<'_, ClientOccupant>,
    )> {
        self.core.turn_view(actor)
    }

    pub fn set_bounds(
        &mut self,
        at: ClientOccupant,
        width: f32,
        height: f32,
        eye_height: f32,
        new_aabb: Aabb,
    ) -> Option<Aabb> {
        self.core
            .set_bounds(at, width, height, eye_height, new_aabb)
    }

    pub fn flush(&mut self) {
        self.core.flush();
    }
}

/// Sole pinned server membership authority holding `&mut ServerDirectory` across every mutation and unwind.
pub struct ServerEdit<'a> {
    core: EditCore<'a, ServerOccupant, ServerMembership<'a>>,
    pin: Option<LevelPin>,
    root_depth: usize,
}

impl<'a> ServerEdit<'a> {
    pub fn open(
        store: &'a mut EntityStore<ServerOccupant>,
        directory: &'a mut ServerDirectory,
        pin: LevelPin,
    ) -> Self {
        store.edit_server(directory, pin)
    }

    #[inline]
    pub fn view(&self) -> StoreView<'_, ServerOccupant> {
        self.core.view()
    }

    #[inline]
    pub fn store(&self) -> &EntityStore<ServerOccupant> {
        self.core.store
    }

    #[inline]
    pub fn needs_compact(&self) -> bool {
        self.core.store.needs_compact()
    }

    pub fn compact(&mut self) -> Result<CompactionReport, BarrierActive> {
        self.core.store.compact()
    }

    #[inline]
    pub fn directory(&self) -> &ServerDirectory {
        self.core.authority.directory
    }

    #[inline]
    pub const fn lifetime(&self) -> LevelLifetime {
        self.core.lifetime()
    }

    #[inline]
    pub fn is_journal_open(&self) -> bool {
        self.core.is_journal_open()
    }

    #[inline]
    pub fn journal_depth(&self) -> usize {
        self.core.journal_depth()
    }

    /// Opens a root scope (moving a direct edit's pin into the journal) or a nested scope when one is open.
    pub fn begin_scope(&mut self) -> usize {
        let depth = if self.core.store.journal.is_open() {
            self.core.store.begin_nested_scope()
        } else {
            let pin = self.pin.take().expect("direct server edit holds level pin");
            self.core.store.begin_scope_pinned(pin)
        };
        self.core.opened_scopes += 1;
        depth
    }

    pub fn nested(&mut self) -> ServerEdit<'_> {
        self.core.store.begin_nested_scope();
        ServerEdit {
            core: EditCore {
                store: self.core.store,
                authority: ServerMembership {
                    directory: self.core.authority.directory,
                    level: self.core.authority.level,
                },
                opened_scopes: 1,
            },
            pin: None,
            root_depth: 1,
        }
    }

    /// Settles one nested scope while keeping the edit's root scope and level pin held for the full borrow.
    pub fn commit_scope(&mut self) -> Option<CommitOutcome> {
        if self.core.opened_scopes <= self.root_depth {
            return None;
        }
        let (outcome, released_pin) = self.core.commit_scope_keep_pin()?;
        if let Some(pin) = released_pin {
            self.pin = Some(pin);
        }
        Some(outcome)
    }

    /// Consumes this edit, settling its active scope and releasing its level pin on return.
    pub fn commit(mut self) -> Option<CommitOutcome> {
        let (outcome, released_pin) = self.core.commit_scope_keep_pin()?;
        drop(released_pin);
        Some(outcome)
    }

    /// Aborts one nested scope while keeping the edit's root scope and level pin held for the full borrow.
    pub fn abort_scope(&mut self) -> bool {
        if self.core.opened_scopes <= self.root_depth {
            return false;
        }
        let (ok, released_pin) = self.core.abort_scope_keep_pin();
        if let Some(pin) = released_pin {
            self.pin = Some(pin);
        }
        ok
    }

    /// Consumes this edit, aborting its active scope and releasing its level pin on return.
    pub fn abort(mut self) -> bool {
        let (ok, released_pin) = self.core.abort_scope_keep_pin();
        drop(released_pin);
        ok
    }

    pub fn spawn(
        &mut self,
        base: EntityBase,
        cold: ColdBase,
        bounds: Aabb,
        ticking: bool,
    ) -> Result<EntityKey, ServerClash> {
        let body = FamilyBody::for_kind(base.kind);
        self.spawn_with_body_and_parts(base, cold, bounds, body, &[], ticking)
    }

    pub fn spawn_with_body(
        &mut self,
        base: EntityBase,
        cold: ColdBase,
        bounds: Aabb,
        body: FamilyBody,
        ticking: bool,
    ) -> Result<EntityKey, ServerClash> {
        self.spawn_with_body_and_parts(base, cold, bounds, body, &[], ticking)
    }

    /// Spawns an entity and any dragon part aliases atomically across the store and `ServerDirectory`.
    pub fn spawn_with_body_and_parts(
        &mut self,
        base: EntityBase,
        cold: ColdBase,
        bounds: Aabb,
        body: FamilyBody,
        part_ids: &[EntityId],
        ticking: bool,
    ) -> Result<EntityKey, ServerClash> {
        self.core.store.journal.flush_pending_tag_undo();
        let level = self.core.authority.level;
        let id = base.id;
        let kind = base.kind;
        let uuid = base.uuid_u128();
        let pos = base.position();
        if let Some(held) = self.core.authority.directory.entry(id) {
            return Err(ServerClash::Id(held));
        }
        if let Some(held) = self.core.authority.directory.part(id) {
            return Err(ServerClash::Part(held));
        }
        if let Some(held) = self.core.authority.directory.by_uuid(level, uuid) {
            return Err(ServerClash::Uuid(held));
        }
        if let Some(held) = self.core.store.directory.by_id(id) {
            return Err(ServerClash::Id(DirectoryEntry {
                level,
                occupant: held,
            }));
        }
        if let Some(held) = self.core.store.directory.by_uuid(uuid) {
            return Err(ServerClash::Uuid(held));
        }
        for (index, &part_id) in part_ids.iter().enumerate() {
            if let Some(held) = self.core.authority.directory.entry(part_id) {
                return Err(ServerClash::Id(held));
            }
            if let Some(held) = self.core.authority.directory.part(part_id) {
                return Err(ServerClash::Part(held));
            }
            if part_id == id {
                return Err(ServerClash::Id(DirectoryEntry {
                    level,
                    occupant: ServerOccupant::Entity(EntityKey::from_parts(0, 0)),
                }));
            }
            if let Some(prev) = part_ids[..index].iter().position(|&seen| seen == part_id) {
                return Err(ServerClash::Part(PartAlias {
                    level,
                    dragon: id,
                    dragon_occupant: ServerOccupant::Entity(EntityKey::from_parts(0, 0)),
                    part: prev as u8,
                }));
            }
        }
        let key = self.core.store.bases.alloc(base);
        if let Some(slot) = self.core.store.bases.get_mut(key) {
            slot.set_key(key);
        }
        self.core.store.lookup_order.push_back(key);
        self.core.store.cold.insert(key, cold);
        self.core.store.bounds.insert(key, bounds);
        self.core.store.bodies.insert(key, body);
        let o = ServerOccupant::Entity(key);
        let row = DirectoryRow { id, uuid, at: o };
        self.core
            .store
            .directory
            .insert(row)
            .expect("prechecked local directory clash");
        self.core
            .authority
            .directory
            .insert(level, row)
            .expect("prechecked server directory clash");
        let mut aliases = Vec::with_capacity(part_ids.len());
        for (index, &part_id) in part_ids.iter().enumerate() {
            let part = u8::try_from(index).expect("dragon part index fits u8");
            let alias = PartAlias {
                level,
                dragon: id,
                dragon_occupant: o,
                part,
            };
            self.core
                .authority
                .directory
                .insert_part(part_id, alias)
                .expect("prechecked part alias clash");
            aliases.push((part_id, alias));
        }
        if !aliases.is_empty() {
            let at_spawn = Aabb::new(pos, pos);
            self.core
                .store
                .dragon_parts
                .extend(aliases.iter().map(|&(part_id, alias)| DragonPartBox {
                    dragon: key,
                    dragon_id: id,
                    part_id,
                    part: alias.part,
                    bounds: at_spawn,
                }));
            self.core.store.part_aliases.insert(key, aliases.clone());
        }
        let seat = self
            .core
            .store
            .sections
            .insert(o, section_for_position(pos));
        let added_tick = ticking && self.core.store.tick_list.add(o);
        let notice = Notice::Joined { at: o, id, kind };
        if self.core.store.journal.is_open() {
            self.core.store.journal.push_inverse(Inverse::Spawned {
                key,
                directory: Some(row),
                part_aliases: aliases,
                seat: Some(seat),
                ticked: added_tick,
            });
            self.core.store.notices.push_staged(notice);
        } else {
            self.core.store.notices.push_released(notice);
        }
        Ok(key)
    }

    pub fn remove(&mut self, key: EntityKey, reason: RemovalReason) -> Option<RemovedEntity> {
        self.core.remove(key, reason)
    }

    pub fn remove_with_persistence(
        &mut self,
        key: EntityKey,
        reason: RemovalReason,
        persistent: bool,
    ) -> Option<RemovedEntity> {
        self.core.remove_with_persistence(key, reason, persistent)
    }

    pub fn set_position(&mut self, at: ServerOccupant, to: Vec3) -> MoveOutcome {
        self.core.set_position(at, to)
    }

    pub fn move_entity(&mut self, at: ServerOccupant, gate: &MoveGate) -> MoveOutcome {
        self.core.move_entity(at, gate)
    }

    pub fn move_occupant_section(
        &mut self,
        at: ServerOccupant,
        from_pos: Vec3,
        to_pos: Vec3,
    ) -> Option<(SectionSeat, SectionSeat)> {
        self.core.move_occupant_section(at, from_pos, to_pos)
    }

    pub fn set_ticking(&mut self, o: ServerOccupant, on: bool) -> bool {
        self.core.set_ticking(o, on)
    }

    pub fn start_riding(
        &mut self,
        rider: ServerOccupant,
        vehicle: ServerOccupant,
        force: bool,
        rules: &dyn RideRules<ServerOccupant>,
    ) -> Result<(), RideRefusal> {
        self.core.start_riding(rider, vehicle, force, rules)
    }

    pub fn stop_riding(&mut self, rider: ServerOccupant) -> bool {
        self.core.stop_riding(rider)
    }

    pub fn eject_passengers(&mut self, vehicle: ServerOccupant) -> usize {
        self.core.eject_passengers(vehicle)
    }

    pub fn latch_jump(&mut self, vehicle: ServerOccupant, power: u8) -> bool {
        self.core.latch_jump(vehicle, power)
    }

    pub fn take_jump(&mut self, vehicle: ServerOccupant) -> Option<u8> {
        self.core.take_jump(vehicle)
    }

    pub fn tags(&mut self, o: ServerOccupant) -> Option<LiveTagsMut<'_>> {
        self.core.tags(o)
    }

    pub fn synced(&mut self, o: ServerOccupant) -> Option<SyncedMut<'_, ServerOccupant>> {
        self.core.synced(o)
    }

    /// Reads and clears non-display `EFFECT_LATCH_*` bits on `at`, preserving display latches and recording undo if scoped.
    pub fn take_effect_latches(&mut self, at: ServerOccupant) -> u32 {
        self.core.store.take_effect_latches(at)
    }

    pub fn tracking(&mut self) -> TrackingView<'_, PlayerBody> {
        self.core.tracking()
    }

    #[inline]
    pub fn base(&self, key: EntityKey) -> Option<&EntityBase> {
        self.core.base(key)
    }

    #[inline]
    pub fn cold(&self, key: EntityKey) -> Option<&ColdBase> {
        self.core.cold(key)
    }

    #[inline]
    pub fn body(&self, key: EntityKey) -> Option<&FamilyBody> {
        self.core.body(key)
    }

    #[inline]
    pub fn part_aliases(&self, key: EntityKey) -> &[(EntityId, PartAlias)] {
        self.core.store.part_aliases(key)
    }

    /// Moves one dragon part's box (vanilla `EnderDragon.tickPart`); false when the dragon has no such part.
    pub fn set_dragon_part_bounds(&mut self, dragon: EntityKey, part: u8, bounds: Aabb) -> bool {
        let store = &mut *self.core.store;
        store.journal.flush_pending_tag_undo();
        let Some(entry) = store
            .dragon_parts
            .iter_mut()
            .find(|p| p.dragon == dragon && p.part == part)
        else {
            return false;
        };
        let was = std::mem::replace(&mut entry.bounds, bounds);
        if store.journal.is_open() && was != bounds {
            store.journal.record_derived(
                ServerOccupant::Entity(dragon),
                DerivedUndo::DragonPartBounds { part, aabb: was },
            );
        }
        true
    }

    pub fn body_live(&mut self, key: EntityKey) -> Option<LiveBodyMut<'_, ServerOccupant>> {
        self.core.body_live(key)
    }

    pub fn body_pair_live(
        &mut self,
        a: EntityKey,
        b: EntityKey,
    ) -> Option<(
        LiveBodyMut<'_, ServerOccupant>,
        LiveBodyMut<'_, ServerOccupant>,
    )> {
        self.core.body_pair_live(a, b)
    }

    pub fn turn_view(
        &mut self,
        actor: EntityKey,
    ) -> Option<(
        LiveActorMut<'_, ServerOccupant>,
        StoreQueryView<'_, ServerOccupant>,
    )> {
        self.core.turn_view(actor)
    }

    /// `Entity.setRemainingFireTicks` through the journal; false for a player or a gone entity.
    pub fn set_fire_ticks(&mut self, at: ServerOccupant, ticks: i32) -> bool {
        let Some((mut actor, _)) = at.entity_key().and_then(|key| self.turn_view(key)) else {
            return false;
        };
        actor.set_fire_ticks(ticks);
        true
    }

    pub fn player_turn_view(
        &mut self,
        body: PlayerBody,
    ) -> Option<(
        LivePlayerMut<'_, ServerOccupant>,
        StoreQueryView<'_, ServerOccupant>,
    )> {
        self.core.store.player_turn_view_inner(body)
    }

    pub fn player_body(&self, body: PlayerBody) -> Option<&PlayerSyncedBody> {
        self.core.store.players.get(body)
    }

    pub fn player_live(&mut self, body: PlayerBody) -> Option<LivePlayerMut<'_, ServerOccupant>> {
        self.core.store.player_live_inner(body)
    }

    /// Resolves the record's bound body onto its inline K4 state for this edit's scope; none when the body is not admitted.
    pub fn record_player<'e>(
        &'e mut self,
        bound: &'e mut BoundPlayerBody<'_>,
    ) -> Option<RecordPlayerMut<'e>> {
        self.core.store.journal.flush_pending_tag_undo();
        let player = bound.player;
        if !self.core.store.players.contains(player) {
            return None;
        }
        Some(RecordPlayerMut {
            player,
            entity: &mut *bound.entity,
            tag_snapshot: None,
        })
    }

    /// Runs `f` on the bound record's synced slots: `PlayerEntity` is the live writer, mirrored and journaled on the store when admitted.
    pub fn with_synced_bound_player<R>(
        &mut self,
        bound: &mut BoundPlayerBody<'_>,
        f: impl FnOnce(SyncedMut<'_, ServerOccupant>) -> R,
    ) -> Option<R> {
        let store = &mut *self.core.store;
        store.journal.flush_pending_tag_undo();
        let at = ServerOccupant::Player(bound.player);
        let mut host = BoundPlayerSyncedHost { store, bound };
        let synced = SyncedMut::new(&mut host, at)?;
        Some(f(synced))
    }

    /// Admits one unpublished player body; refuses duplicate identity and journals admission when scoped.
    pub fn register_player_body(
        &mut self,
        body: PlayerBody,
        state: PlayerSyncedBody,
    ) -> Result<(), PlayerBodyError> {
        self.core.store.journal.flush_pending_tag_undo();
        self.core.store.players.insert_new(body, state)?;
        if self.core.store.journal.is_open() {
            self.core
                .store
                .journal
                .push_inverse(Inverse::PlayerBodyRegistered { body });
        }
        Ok(())
    }

    /// Retires one registered player body, moving its exact prior state into the journal when scoped.
    pub fn unregister_player_body(&mut self, body: PlayerBody) -> Result<(), PlayerBodyError> {
        self.core.store.journal.flush_pending_tag_undo();
        let removed = self
            .core
            .store
            .players
            .remove(body)
            .ok_or(PlayerBodyError::NotRegistered(body))?;
        let tracked_id = self
            .core
            .store
            .tracker
            .iter()
            .find_map(|(id, row)| match row.key {
                TrackKey::Player(player) if player.body == body => Some(id),
                _ => None,
            });
        if let Some(id) = tracked_id {
            self.core.store.tracking_inner().retire(id);
        }
        if self.core.store.journal.is_open() {
            self.core
                .store
                .journal
                .push_inverse(Inverse::PlayerBodyUnregistered {
                    body,
                    data: Box::new(removed),
                });
        }
        Ok(())
    }

    pub fn synced_base(&self, key: EntityKey) -> Option<&SyncedBase> {
        self.core.synced_base(key)
    }

    pub fn is_synced_captured(&mut self, at: ServerOccupant, slot: u8) -> bool {
        self.core.is_synced_captured(at, slot)
    }

    pub fn record_synced_inverse(
        &mut self,
        at: ServerOccupant,
        slot: u8,
        was: SyncedSnapshotValue,
        was_dirty: bool,
    ) -> bool {
        self.core.record_synced_inverse(at, slot, was, was_dirty)
    }

    pub fn record_derived_inverse(&mut self, at: ServerOccupant, undo: DerivedUndo) {
        self.core.record_derived_inverse(at, undo);
    }

    pub fn record_rode_inverse(&mut self, undo: RideUndo<ServerOccupant>) {
        self.core.record_rode_inverse(undo);
    }

    pub fn record_tracker_undo(&mut self, undo: TrackerUndo<PlayerBody>) {
        self.core.record_tracker_undo(undo);
    }

    pub fn emit_track_output(&mut self, output: TrackOutput) {
        self.core.emit_track_output(output);
    }

    pub fn push_notice(&mut self, notice: Notice<ServerOccupant>) {
        self.core.push_notice(notice);
    }

    pub fn set_bounds(
        &mut self,
        at: ServerOccupant,
        width: f32,
        height: f32,
        eye_height: f32,
        new_aabb: Aabb,
    ) -> Option<Aabb> {
        self.core
            .set_bounds(at, width, height, eye_height, new_aabb)
    }

    pub fn flush(&mut self) {
        self.core.flush();
    }
}

/// Notices and departures moved out together by one atomic two-level `ServerTransferEdit::commit`.
#[derive(Clone, Debug, PartialEq)]
pub struct TransferCommitEffects {
    pub source_notices: Vec<Notice<ServerOccupant>>,
    pub dest_notices: Vec<Notice<ServerOccupant>>,
    pub departures: Vec<DepartureEvent>,
}

/// Atomic two-level transfer edit holding pinned root scopes on both stores over one `ServerDirectory`.
pub struct ServerTransferEdit<'a> {
    source: &'a mut EntityStore<ServerOccupant>,
    dest: &'a mut EntityStore<ServerOccupant>,
    directory: &'a mut ServerDirectory,
    opened: bool,
}

impl<'a> ServerTransferEdit<'a> {
    pub fn open(
        source: &'a mut EntityStore<ServerOccupant>,
        dest: &'a mut EntityStore<ServerOccupant>,
        directory: &'a mut ServerDirectory,
        from_pin: LevelPin,
        to_pin: LevelPin,
    ) -> Self {
        assert_ne!(
            source.instance(),
            dest.instance(),
            "transfer edit requires two distinct level instances"
        );
        assert!(
            !source.journal.is_open() && !dest.journal.is_open(),
            "transfer edit requires both stores at rest"
        );
        source.begin_scope_pinned(from_pin);
        dest.begin_scope_pinned(to_pin);
        Self {
            source,
            dest,
            directory,
            opened: true,
        }
    }

    pub fn source_edit(&mut self) -> ServerEdit<'_> {
        let level = self.source.lifetime.instance;
        ServerEdit {
            core: EditCore {
                store: self.source,
                authority: ServerMembership {
                    directory: self.directory,
                    level,
                },
                opened_scopes: 0,
            },
            pin: None,
            root_depth: 0,
        }
    }

    pub fn dest_edit(&mut self) -> ServerEdit<'_> {
        let level = self.dest.lifetime.instance;
        ServerEdit {
            core: EditCore {
                store: self.dest,
                authority: ServerMembership {
                    directory: self.directory,
                    level,
                },
                opened_scopes: 0,
            },
            pin: None,
            root_depth: 0,
        }
    }

    pub fn commit(mut self) -> TransferCommitEffects {
        self.opened = false;
        assert_eq!(
            self.source.journal.depth(),
            1,
            "transfer source must be at root scope depth"
        );
        assert_eq!(
            self.dest.journal.depth(),
            1,
            "transfer dest must be at root scope depth"
        );
        let src_frame = *self
            .source
            .journal
            .current_frame()
            .expect("transfer source root scope open");
        let source_notices = self
            .source
            .notices
            .take_staged_from(src_frame.notices_start);
        let mut departures = self.source.departures.staged().to_vec();
        self.source.departures.abort_to(src_frame.departures_mark);
        let mut src_auth = ServerMembership {
            directory: self.directory,
            level: self.source.lifetime.instance,
        };
        let (_, src_pin) = self
            .source
            .commit_scope_with(&mut src_auth)
            .expect("transfer source root scope commits");
        drop(src_pin);

        let dst_frame = *self
            .dest
            .journal
            .current_frame()
            .expect("transfer dest root scope open");
        let dest_notices = self.dest.notices.take_staged_from(dst_frame.notices_start);
        departures.extend_from_slice(self.dest.departures.staged());
        self.dest.departures.abort_to(dst_frame.departures_mark);
        let mut dst_auth = ServerMembership {
            directory: self.directory,
            level: self.dest.lifetime.instance,
        };
        let (_, dst_pin) = self
            .dest
            .commit_scope_with(&mut dst_auth)
            .expect("transfer dest root scope commits");
        drop(dst_pin);

        TransferCommitEffects {
            source_notices,
            dest_notices,
            departures,
        }
    }
}

impl Drop for ServerTransferEdit<'_> {
    fn drop(&mut self) {
        if !self.opened {
            return;
        }
        self.opened = false;
        self.dest.journal.flush_pending_tag_undo();
        let mut dst_auth = ServerMembership {
            directory: self.directory,
            level: self.dest.lifetime.instance,
        };
        let (_, dst_pin) = self.dest.abort_scope_with(&mut dst_auth);
        drop(dst_pin);
        self.source.journal.flush_pending_tag_undo();
        let mut src_auth = ServerMembership {
            directory: self.directory,
            level: self.source.lifetime.instance,
        };
        let (_, src_pin) = self.source.abort_scope_with(&mut src_auth);
        drop(src_pin);
    }
}

#[cfg(test)]
mod family_body_coverage_tests {
    use super::*;
    use crate::store::classes_generated::{EqRule, KINDS};

    #[test]
    fn every_vanilla_kind_family_body_covers_all_declared_class_slots() {
        for spec in KINDS {
            let mut body = FamilyBody::for_kind(spec.kind);
            for slot in spec.layout.slots {
                if slot.index < 8 {
                    continue;
                }
                match slot.eq {
                    EqRule::Equals => {
                        let current = body.read_plain(slot.index).unwrap_or_else(|| {
                            panic!("{} missing plain slot {}", spec.id, slot.index)
                        });
                        assert!(
                            body.write_plain(slot.index, current).is_some(),
                            "{} failed to write plain slot {}",
                            spec.id,
                            slot.index
                        );
                    }
                    EqRule::Identity => {
                        assert!(
                            body.identified_slot(slot.index).is_some(),
                            "{} missing identity slot {}",
                            spec.id,
                            slot.index
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn lookup_order_preserves_insertion_order_across_removals_and_journal_rollbacks() {
        use crate::store::{
            base::DEFAULT_MAX_AIR,
            level_lifetime::{LevelLives, LevelRegistryPin as _},
        };

        let mut lives = LevelLives::default();
        let lifetime = lives.open(LevelKey::OVERWORLD);
        let mut store = EntityStore::<ClientOccupant>::new(lifetime);
        let make_base = |id: u32| {
            EntityBase::new(
                EntityId::new(id).unwrap(),
                vt::PIG,
                [0, 0, 0, id as i32],
                Vec3::ZERO,
                DEFAULT_MAX_AIR,
            )
        };
        let bounds = Aabb::new(Vec3::ZERO, Vec3::ZERO);
        let ids = |store: &EntityStore<ClientOccupant>| -> Vec<u32> {
            store
                .iter_live_lookup_order()
                .map(|(_, base)| base.id.get())
                .collect()
        };

        let mut keys = Vec::new();
        {
            let mut edit = store.edit();
            for id in 1..=5 {
                let key = edit
                    .spawn(make_base(id), ColdBase::new(), bounds, true)
                    .unwrap();
                keys.push(key);
            }
        }
        assert_eq!(ids(&store), vec![1, 2, 3, 4, 5]);

        {
            let mut edit = store.edit();
            assert!(edit.remove(keys[0], RemovalReason::Discarded).is_some());
            assert!(edit.remove(keys[2], RemovalReason::Discarded).is_some());
            assert!(edit.remove(keys[4], RemovalReason::Discarded).is_some());
        }
        assert_eq!(ids(&store), vec![2, 4]);

        {
            let mut edit = store.edit();
            let k6 = edit
                .spawn(make_base(6), ColdBase::new(), bounds, true)
                .unwrap();
            let k7 = edit
                .spawn(make_base(7), ColdBase::new(), bounds, true)
                .unwrap();
            keys.push(k6);
            keys.push(k7);
        }
        assert_eq!(ids(&store), vec![2, 4, 6, 7]);

        // Journaled remove + spawn abort restores the removed entity at its original slot in lookup order.
        {
            let pin = lives.pin(lifetime).unwrap();
            let mut edit = store.edit_scoped(pin);
            assert!(edit.remove(keys[1], RemovalReason::Discarded).is_some());
            let _ = edit
                .spawn(make_base(8), ColdBase::new(), bounds, true)
                .unwrap();
            assert_eq!(
                edit.view()
                    .iter_live_lookup_order()
                    .map(|(_, b)| b.id.get())
                    .collect::<Vec<_>>(),
                vec![4, 6, 7, 8]
            );
            assert!(edit.abort());
        }
        assert_eq!(ids(&store), vec![2, 4, 6, 7]);

        // Journaled remove commit unlinks the removed entity while preserving remaining order.
        {
            let pin = lives.pin(lifetime).unwrap();
            let mut edit = store.edit_scoped(pin);
            assert!(edit.remove(keys[1], RemovalReason::Discarded).is_some());
            let _ = edit
                .spawn(make_base(9), ColdBase::new(), bounds, true)
                .unwrap();
            assert!(edit.commit().is_some());
        }
        assert_eq!(ids(&store), vec![4, 6, 7, 9]);
    }

    #[test]
    fn mob_dimension_synced_effects_latch_without_clobbering_scaled_bounds() {
        use crate::store::{
            base::DEFAULT_MAX_AIR,
            classes_generated::{AbstractCubeMobC, PhantomC, PufferfishC, SalmonC, ShulkerC},
            level_lifetime::{LevelLives, LevelRegistryPin as _},
        };

        let mut lives = LevelLives::default();
        let lifetime = lives.open(LevelKey::OVERWORLD);
        let mut store = EntityStore::<ServerOccupant>::new(lifetime);
        let mut directory = ServerDirectory::default();
        let scaled_bounds = Aabb::new(Vec3::new(-5.0, 10.0, -5.0), Vec3::new(5.0, 20.0, 5.0));

        let make_base = |id: u32, kind: EntityTypeKey| {
            EntityBase::new(
                EntityId::new(id).unwrap(),
                kind,
                [0, 0, 0, id as i32],
                Vec3::new(0.0, 10.0, 0.0),
                DEFAULT_MAX_AIR,
            )
        };

        let pin = lives.pin(lifetime).unwrap();
        let mut edit = store.edit_server_direct(&mut directory, pin);
        let puffer = edit
            .spawn(
                make_base(1, vt::PUFFERFISH),
                ColdBase::new(),
                scaled_bounds,
                true,
            )
            .unwrap();
        let salmon = edit
            .spawn(
                make_base(2, vt::SALMON),
                ColdBase::new(),
                scaled_bounds,
                true,
            )
            .unwrap();
        let phantom = edit
            .spawn(
                make_base(3, vt::PHANTOM),
                ColdBase::new(),
                scaled_bounds,
                true,
            )
            .unwrap();
        let shulker = edit
            .spawn(
                make_base(4, vt::SHULKER),
                ColdBase::new(),
                scaled_bounds,
                true,
            )
            .unwrap();
        let slime = edit
            .spawn(
                make_base(5, vt::SLIME),
                ColdBase::new(),
                scaled_bounds,
                true,
            )
            .unwrap();

        edit.synced(ServerOccupant::Entity(puffer))
            .unwrap()
            .view::<PufferfishC>()
            .unwrap()
            .set(PufferfishC::PUFF_STATE, 2);
        edit.synced(ServerOccupant::Entity(salmon))
            .unwrap()
            .view::<SalmonC>()
            .unwrap()
            .set(SalmonC::DATA_TYPE, 2);
        edit.synced(ServerOccupant::Entity(phantom))
            .unwrap()
            .view::<PhantomC>()
            .unwrap()
            .set(PhantomC::ID_SIZE, 3);
        edit.synced(ServerOccupant::Entity(shulker))
            .unwrap()
            .view::<ShulkerC>()
            .unwrap()
            .set(ShulkerC::DATA_ATTACH_FACE_ID, SlotDirection(1));
        edit.synced(ServerOccupant::Entity(slime))
            .unwrap()
            .view::<AbstractCubeMobC>()
            .unwrap()
            .set(AbstractCubeMobC::ID_SIZE, 4);

        for key in [puffer, salmon, phantom, shulker, slime] {
            let latches = edit.take_effect_latches(ServerOccupant::Entity(key));
            assert_ne!(
                latches & EFFECT_LATCH_MOB_DIMENSIONS,
                0,
                "expected EFFECT_LATCH_MOB_DIMENSIONS for {key:?}"
            );
        }
        drop(edit);

        for key in [puffer, salmon, phantom, shulker, slime] {
            assert_eq!(store.bounds(key), Some(scaled_bounds));
        }
    }
}
