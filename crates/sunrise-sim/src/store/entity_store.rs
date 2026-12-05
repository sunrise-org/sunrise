use mod_api::{__private::entity_types as vt, EntityId, EntityTypeKey};
use sunrise_core::{
    LevelKey,
    geometry::{Aabb, Vec3},
};
use sunrise_world::entity_move::MoverType;

use super::{
    barrier::{BarrierActive, StoreBarrier},
    base::{BaseFlags, EntityBase, RemovalReason, SyncedBase},
    classes_generated::{
        AreaEffectCloudSlots, AreaEffectCloudSyncedSlots, AvatarSlots, ClassId, DisplaySlots,
        DragonSyncedSlots, EnderDragonSlots, ItemEntitySlots, ItemEntitySyncedSlots, LivingSlots,
        MobBaseSyncedSlots, MobSlots, PlayerSlots, PlayerSyncedSlots, kind_spec,
    },
    cold::ColdBase,
    column::{Column, OccupantKey, SlotColumn},
    departures::{DepartureEvent, Departures, LiveRecord},
    journal::{CommitOutcome, DerivedUndo, Inverse, LevelJournal},
    key::{EntityKey, Occupant},
    level_lifetime::{LevelInstance, LevelLifetime, LevelPin},
    move_gate::{MoveGate, MoveOutcome, MoveRecord},
    occupant::ServerOccupant,
    owner::{
        DirectoryClash, DirectoryEntry, DirectoryRow, EntityDirectory, PartAlias, ServerClash,
        ServerDirectory,
    },
    riding::{RideRefusal, RideRules, RideUndo, RidingGraph},
    section_index::{SectionIndex, SectionSeat, section_for_position},
    synced::{
        identity::{IdentifiedSlotMut, IdentifiedSlotRef},
        receive::SyncedWireValue,
        types::{Identified, SlotHumanoidArm, SlotItemStack, SyncedHeader},
        write::{
            SyncedHost, SyncedJournalSink, SyncedMut, SyncedSnapshotValue, read_base_slot,
            read_plain_slot, restore_synced_slot, write_base_slot, write_plain_slot,
        },
    },
    tags::LiveTagsMut,
    tick_list::{TickList, TickWalk},
};
use crate::{
    fast_hash::FxHashMap,
    lan::{
        player_record::PlayerBody,
        track::{LevelAtRest, TrackOrder, TrackOutput, TrackerUndo, TrackingView},
    },
};

pub const DISPLAY_LATCH_START_TICK: u32 = 1 << 0;
pub const DISPLAY_LATCH_INTERP_DURATION: u32 = 1 << 1;
pub const DISPLAY_LATCH_RENDER_STATE: u32 = 1 << 2;

fn default_living_slots() -> LivingSlots {
    LivingSlots {
        data_living_entity_flags: 0,
        data_health_id: 1.0,
        data_effect_particles: Identified::canonical(),
        data_effect_ambience_id: false,
        data_arrow_count_id: 0,
        data_stinger_count_id: 0,
        sleeping_pos_id: None,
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

fn default_avatar_slots() -> AvatarSlots {
    AvatarSlots {
        data_player_main_hand: SlotHumanoidArm(1),
        data_player_mode_customisation: 0,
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

fn read_living_plain(living: &LivingSlots, index: u8) -> Option<SyncedWireValue> {
    match index {
        8 => Some(read_plain_slot(&living.data_living_entity_flags)),
        9 => Some(read_plain_slot(&living.data_health_id)),
        11 => Some(read_plain_slot(&living.data_effect_ambience_id)),
        12 => Some(read_plain_slot(&living.data_arrow_count_id)),
        13 => Some(read_plain_slot(&living.data_stinger_count_id)),
        14 => Some(read_plain_slot(&living.sleeping_pos_id)),
        _ => None,
    }
}

fn write_living_plain(
    living: &mut LivingSlots,
    index: u8,
    value: SyncedWireValue,
) -> Option<SyncedWireValue> {
    match index {
        8 => write_plain_slot(&mut living.data_living_entity_flags, value),
        9 => write_plain_slot(&mut living.data_health_id, value),
        11 => write_plain_slot(&mut living.data_effect_ambience_id, value),
        12 => write_plain_slot(&mut living.data_arrow_count_id, value),
        13 => write_plain_slot(&mut living.data_stinger_count_id, value),
        14 => write_plain_slot(&mut living.sleeping_pos_id, value),
        _ => None,
    }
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
    pub ai_cooldown: u32,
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
            ai_cooldown: 0,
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
}

#[derive(Clone, Debug)]
pub struct DragonBody {
    synced: DragonSyncedSlots,
    pub ai_cooldown: u32,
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
}

#[derive(Clone, Debug)]
pub struct DisplayBody {
    header: SyncedHeader,
    display: DisplaySlots,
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
        Self {
            header: SyncedHeader::default(),
            display: default_display_slots(),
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

/// Typed per-family entity body owned by `EntityStore` alongside `EntityBase` and `ColdBase`.
#[derive(Clone, Debug)]
pub enum FamilyBody {
    Mob(MobBody),
    Dragon(DragonBody),
    Item(ItemBody),
    Display(DisplayBody),
    Cloud(CloudBody),
    Empty(EmptyBody),
}

impl FamilyBody {
    pub fn for_kind(kind: EntityTypeKey) -> Self {
        let Some(spec) = kind_spec(kind) else {
            return Self::Empty(EmptyBody::new());
        };
        if spec.has_class(ClassId::EnderDragon) {
            Self::Dragon(DragonBody::new())
        } else if spec.has_class(ClassId::Mob) {
            Self::Mob(MobBody::new())
        } else if spec.has_class(ClassId::ItemEntity) {
            Self::Item(ItemBody::new())
        } else if spec.has_class(ClassId::Display) {
            Self::Display(DisplayBody::new())
        } else if spec.has_class(ClassId::AreaEffectCloud) {
            Self::Cloud(CloudBody::new())
        } else {
            Self::Empty(EmptyBody::new())
        }
    }

    pub fn header(&self) -> &SyncedHeader {
        match self {
            Self::Mob(b) => &b.synced.header,
            Self::Dragon(b) => &b.synced.header,
            Self::Item(b) => &b.synced.header,
            Self::Display(b) => &b.header,
            Self::Cloud(b) => &b.synced.header,
            Self::Empty(b) => &b.header,
        }
    }

    fn header_mut(&mut self) -> &mut SyncedHeader {
        match self {
            Self::Mob(b) => &mut b.synced.header,
            Self::Dragon(b) => &mut b.synced.header,
            Self::Item(b) => &mut b.synced.header,
            Self::Display(b) => &mut b.header,
            Self::Cloud(b) => &mut b.synced.header,
            Self::Empty(b) => &mut b.header,
        }
    }

    pub fn living(&self) -> Option<&LivingSlots> {
        match self {
            Self::Mob(b) => Some(&b.synced.living),
            Self::Dragon(b) => Some(&b.synced.living),
            Self::Item(_) | Self::Display(_) | Self::Cloud(_) | Self::Empty(_) => None,
        }
    }

    pub fn mob(&self) -> Option<&MobSlots> {
        match self {
            Self::Mob(b) => Some(&b.synced.mob),
            Self::Dragon(b) => Some(&b.synced.mob),
            Self::Item(_) | Self::Display(_) | Self::Cloud(_) | Self::Empty(_) => None,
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

    fn read_plain(&self, index: u8) -> Option<SyncedWireValue> {
        match self {
            Self::Mob(b) => match index {
                8..=14 => read_living_plain(&b.synced.living, index),
                15 => Some(read_plain_slot(&b.synced.mob.data_mob_flags_id)),
                _ => None,
            },
            Self::Dragon(b) => match index {
                8..=14 => read_living_plain(&b.synced.living, index),
                15 => Some(read_plain_slot(&b.synced.mob.data_mob_flags_id)),
                16 => Some(read_plain_slot(&b.synced.dragon.data_phase)),
                _ => None,
            },
            Self::Display(b) => read_display_plain(&b.display, index),
            Self::Cloud(b) => match index {
                8 => Some(read_plain_slot(&b.synced.cloud.data_radius)),
                9 => Some(read_plain_slot(&b.synced.cloud.data_waiting)),
                _ => None,
            },
            Self::Item(_) | Self::Empty(_) => None,
        }
    }

    fn write_plain(&mut self, index: u8, value: SyncedWireValue) -> Option<SyncedWireValue> {
        match self {
            Self::Mob(b) => match index {
                8..=14 => write_living_plain(&mut b.synced.living, index, value),
                15 => write_plain_slot(&mut b.synced.mob.data_mob_flags_id, value),
                _ => None,
            },
            Self::Dragon(b) => match index {
                8..=14 => write_living_plain(&mut b.synced.living, index, value),
                15 => write_plain_slot(&mut b.synced.mob.data_mob_flags_id, value),
                16 => write_plain_slot(&mut b.synced.dragon.data_phase, value),
                _ => None,
            },
            Self::Display(b) => write_display_plain(&mut b.display, index, value),
            Self::Cloud(b) => match index {
                8 => write_plain_slot(&mut b.synced.cloud.data_radius, value),
                9 => write_plain_slot(&mut b.synced.cloud.data_waiting, value),
                _ => None,
            },
            Self::Item(_) | Self::Empty(_) => None,
        }
    }

    fn identified_slot(&self, index: u8) -> Option<IdentifiedSlotRef<'_>> {
        match (self, index) {
            (Self::Mob(b), 10) => Some(IdentifiedSlotRef::Particles(
                &b.synced.living.data_effect_particles,
            )),
            (Self::Dragon(b), 10) => Some(IdentifiedSlotRef::Particles(
                &b.synced.living.data_effect_particles,
            )),
            (Self::Item(b), 8) => Some(IdentifiedSlotRef::ItemStack(&b.synced.item.data_item)),
            (Self::Cloud(b), 10) => {
                Some(IdentifiedSlotRef::Particle(&b.synced.cloud.data_particle))
            }
            _ => None,
        }
    }

    fn identified_slot_mut(&mut self, index: u8) -> Option<IdentifiedSlotMut<'_>> {
        match (self, index) {
            (Self::Mob(b), 10) => Some(IdentifiedSlotMut::Particles(
                &mut b.synced.living.data_effect_particles,
            )),
            (Self::Dragon(b), 10) => Some(IdentifiedSlotMut::Particles(
                &mut b.synced.living.data_effect_particles,
            )),
            (Self::Item(b), 8) => Some(IdentifiedSlotMut::ItemStack(&mut b.synced.item.data_item)),
            (Self::Cloud(b), 10) => Some(IdentifiedSlotMut::Particle(
                &mut b.synced.cloud.data_particle,
            )),
            _ => None,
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
            synced: PlayerSyncedSlots {
                header: SyncedHeader::default(),
                living: default_living_slots(),
                avatar: default_avatar_slots(),
                player: default_player_slots(),
            },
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
        match index {
            8..=14 => read_living_plain(&self.synced.living, index),
            15 => Some(read_plain_slot(&self.synced.avatar.data_player_main_hand)),
            16 => Some(read_plain_slot(
                &self.synced.avatar.data_player_mode_customisation,
            )),
            17 => Some(read_plain_slot(
                &self.synced.player.data_player_absorption_id,
            )),
            18 => Some(read_plain_slot(&self.synced.player.data_score_id)),
            19 => Some(read_plain_slot(
                &self.synced.player.data_shoulder_parrot_left,
            )),
            20 => Some(read_plain_slot(
                &self.synced.player.data_shoulder_parrot_right,
            )),
            _ => None,
        }
    }

    fn write_plain(&mut self, index: u8, value: SyncedWireValue) -> Option<SyncedWireValue> {
        match index {
            8..=14 => write_living_plain(&mut self.synced.living, index, value),
            15 => write_plain_slot(&mut self.synced.avatar.data_player_main_hand, value),
            16 => write_plain_slot(
                &mut self.synced.avatar.data_player_mode_customisation,
                value,
            ),
            17 => write_plain_slot(&mut self.synced.player.data_player_absorption_id, value),
            18 => write_plain_slot(&mut self.synced.player.data_score_id, value),
            19 => write_plain_slot(&mut self.synced.player.data_shoulder_parrot_left, value),
            20 => write_plain_slot(&mut self.synced.player.data_shoulder_parrot_right, value),
            _ => None,
        }
    }

    fn identified_slot(&self, index: u8) -> Option<IdentifiedSlotRef<'_>> {
        match index {
            10 => Some(IdentifiedSlotRef::Particles(
                &self.synced.living.data_effect_particles,
            )),
            _ => None,
        }
    }

    fn identified_slot_mut(&mut self, index: u8) -> Option<IdentifiedSlotMut<'_>> {
        match index {
            10 => Some(IdentifiedSlotMut::Particles(
                &mut self.synced.living.data_effect_particles,
            )),
            _ => None,
        }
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

#[derive(Clone, Debug)]
struct PendingRemoval {
    key: EntityKey,
    directory: Option<DirectoryRow>,
    server_directory: bool,
    part_aliases: Vec<(EntityId, PartAlias)>,
}

#[inline]
fn freeze_ref<T>(r: &mut T) -> &T {
    r
}

/// Restricted live entity body borrow: hides all synced slots behind `Edit::synced`.
pub struct LiveBodyMut<'a> {
    body: &'a mut FamilyBody,
}

impl LiveBodyMut<'_> {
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
        match self.body {
            FamilyBody::Mob(b) => {
                b.ai_cooldown = ticks;
                true
            }
            FamilyBody::Dragon(b) => {
                b.ai_cooldown = ticks;
                true
            }
            _ => false,
        }
    }

    pub fn pickup_delay(&self) -> Option<i16> {
        match &*self.body {
            FamilyBody::Item(b) => Some(b.pickup_delay),
            _ => None,
        }
    }

    pub fn set_pickup_delay(&mut self, ticks: i16) -> bool {
        match self.body {
            FamilyBody::Item(b) => {
                b.pickup_delay = ticks;
                true
            }
            _ => false,
        }
    }

    pub fn display_latch_flags(&self) -> Option<u32> {
        match &*self.body {
            FamilyBody::Display(b) => Some(b.latch_flags),
            _ => None,
        }
    }

    pub fn interpolation_ticks(&self) -> Option<i32> {
        match &*self.body {
            FamilyBody::Display(b) => Some(b.interpolation_ticks),
            _ => None,
        }
    }

    pub fn set_interpolation_ticks(&mut self, ticks: i32) -> bool {
        match self.body {
            FamilyBody::Display(b) => {
                b.interpolation_ticks = ticks;
                true
            }
            _ => false,
        }
    }

    pub fn cloud_wait_time(&self) -> Option<i32> {
        match &*self.body {
            FamilyBody::Cloud(b) => Some(b.wait_time),
            _ => None,
        }
    }

    pub fn set_cloud_wait_time(&mut self, ticks: i32) -> bool {
        match self.body {
            FamilyBody::Cloud(b) => {
                b.wait_time = ticks;
                true
            }
            _ => false,
        }
    }
}

/// Restricted live player borrow: hides `ColdBase` and synced slots behind `Edit::tags` and `Edit::synced`.
pub struct LivePlayerMut<'a> {
    body: &'a mut PlayerSyncedBody,
}

impl LivePlayerMut<'_> {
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
        self.body.position = position;
        self.body.yaw = yaw;
        self.body.pitch = pitch;
    }

    pub fn set_portal_cooldown(&mut self, ticks: i32) {
        self.body.portal_cooldown = ticks;
    }
}

/// Restricted mutable turn borrow of the active actor's unsynced base and body state.
pub struct LiveActorMut<'a> {
    key: EntityKey,
    base: &'a mut EntityBase,
    body: &'a mut FamilyBody,
}

impl LiveActorMut<'_> {
    pub const fn key(&self) -> EntityKey {
        self.key
    }

    pub fn base(&self) -> &EntityBase {
        self.base
    }

    pub fn body(&self) -> &FamilyBody {
        self.body
    }

    pub fn body_mut(&mut self) -> LiveBodyMut<'_> {
        LiveBodyMut { body: self.body }
    }

    pub fn set_velocity(&mut self, velocity: Vec3) {
        self.base.velocity = velocity;
    }

    pub fn velocity_mut(&mut self) -> &mut Vec3 {
        &mut self.base.velocity
    }

    pub fn set_rotation(&mut self, yaw: f32, pitch: f32) {
        self.base.yaw = yaw;
        self.base.pitch = pitch;
    }

    pub fn set_fall_distance(&mut self, fall_distance: f64) {
        self.base.fall_distance = fall_distance;
    }

    pub fn set_fire_ticks(&mut self, fire_ticks: i32) {
        self.base.fire_ticks = fire_ticks;
    }

    pub fn set_portal_cooldown(&mut self, portal_cooldown: i32) {
        self.base.portal_cooldown = portal_cooldown;
    }

    pub fn tick_count_mut(&mut self) -> &mut u32 {
        &mut self.base.tick_count
    }

    pub fn flags_mut(&mut self) -> &mut BaseFlags {
        &mut self.base.flags
    }
}

/// Immutable neighbour-query view disjoint from the active actor's `LiveActorMut` turn borrow.
pub struct StoreQueryView<'a, O: OccupantKey> {
    lifetime: LevelLifetime,
    actor: EntityKey,
    other_bases: Vec<(EntityKey, &'a EntityBase)>,
    other_bodies: Vec<(EntityKey, &'a FamilyBody)>,
    cold: &'a SlotColumn<ColdBase>,
    bounds: &'a SlotColumn<Aabb>,
    players: &'a FxHashMap<PlayerBody, PlayerSyncedBody>,
    riding: &'a RidingGraph<O>,
    sections: &'a SectionIndex<O>,
    tick_list: &'a TickList<O>,
    directory: &'a EntityDirectory,
}

impl<'a, O: OccupantKey> StoreQueryView<'a, O> {
    pub const fn lifetime(&self) -> LevelLifetime {
        self.lifetime
    }

    pub const fn actor(&self) -> EntityKey {
        self.actor
    }

    pub fn base(&self, key: EntityKey) -> Option<&'a EntityBase> {
        self.other_bases
            .iter()
            .find_map(|&(k, base)| (k == key).then_some(base))
    }

    pub fn cold(&self, key: EntityKey) -> Option<&'a ColdBase> {
        if key != self.actor && self.base(key).is_none() {
            return None;
        }
        self.cold.get(key)
    }

    pub fn bounds(&self, key: EntityKey) -> Option<Aabb> {
        if key != self.actor && self.base(key).is_none() {
            return None;
        }
        self.bounds.get(key).copied()
    }

    pub fn body(&self, key: EntityKey) -> Option<&'a FamilyBody> {
        self.base(key)?;
        self.other_bodies
            .iter()
            .find_map(|&(k, body)| (k == key).then_some(body))
    }

    pub fn player_body(&self, body: PlayerBody) -> Option<&'a PlayerSyncedBody> {
        self.players.get(&body)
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

    pub fn iter_bases(&self) -> impl ExactSizeIterator<Item = (EntityKey, &'a EntityBase)> + '_ {
        self.other_bases.iter().copied()
    }

    pub fn is_ticking(&self, o: O) -> bool {
        self.tick_list.contains(o)
    }

    pub fn directory(&self) -> &'a EntityDirectory {
        self.directory
    }
}

#[derive(Debug)]
pub struct EntityStore<O: OccupantKey> {
    lifetime: LevelLifetime,
    bases: Column<EntityBase>,
    cold: SlotColumn<ColdBase>,
    bounds: SlotColumn<Aabb>,
    bodies: SlotColumn<FamilyBody>,
    players: FxHashMap<PlayerBody, PlayerSyncedBody>,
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
    part_aliases: FxHashMap<EntityKey, Vec<(EntityId, PartAlias)>>,
}

impl<O: OccupantKey> EntityStore<O> {
    pub fn new(lifetime: LevelLifetime) -> Self {
        Self {
            lifetime,
            bases: Column::new(),
            cold: SlotColumn::new(),
            bounds: SlotColumn::new(),
            bodies: SlotColumn::new(),
            players: FxHashMap::default(),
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
        self.players.get(&body)
    }

    pub fn register_player_body(
        &mut self,
        body: PlayerBody,
        state: PlayerSyncedBody,
    ) -> Option<PlayerSyncedBody> {
        self.players.insert(body, state)
    }

    pub fn unregister_player_body(&mut self, body: PlayerBody) -> Option<PlayerSyncedBody> {
        self.players.remove(&body)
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

    pub fn edit(&mut self) -> Edit<'_, O> {
        Edit {
            store: self,
            opened_scopes: 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn edit_scoped(&mut self) -> Edit<'_, O> {
        self.begin_scope();
        Edit {
            store: self,
            opened_scopes: 1,
        }
    }

    pub fn edit_scoped_pinned(&mut self, pin: LevelPin) -> Edit<'_, O> {
        self.begin_scope_pinned(pin);
        Edit {
            store: self,
            opened_scopes: 1,
        }
    }

    #[cfg(test)]
    pub(crate) fn begin_scope(&mut self) -> usize {
        self.barrier.acquire_journal();
        let notices_start = self.notices.mark();
        let departures_mark = self.departures.mark();
        let removals_start = self.pending_removals.len();
        self.journal
            .begin_scope_unpinned(notices_start, departures_mark, removals_start)
    }

    pub fn begin_scope_pinned(&mut self, pin: LevelPin) -> usize {
        self.barrier.acquire_journal();
        let notices_start = self.notices.mark();
        let departures_mark = self.departures.mark();
        let removals_start = self.pending_removals.len();
        self.journal
            .begin_scope_pinned(notices_start, departures_mark, removals_start, pin)
    }

    pub fn begin_nested_scope(&mut self) -> usize {
        self.barrier.acquire_journal();
        let notices_start = self.notices.mark();
        let departures_mark = self.departures.mark();
        let removals_start = self.pending_removals.len();
        self.journal
            .begin_nested_scope(notices_start, departures_mark, removals_start)
    }

    pub fn commit_scope(&mut self) -> Option<CommitOutcome> {
        self.commit_scope_inner(None)
    }

    fn commit_scope_inner(
        &mut self,
        mut server_dir: Option<&mut ServerDirectory>,
    ) -> Option<CommitOutcome> {
        let (outcome, released_pin) = self.journal.commit_scope_keep_pin()?;
        self.barrier.release_journal();
        if let CommitOutcome::Root { mut track_outputs } = outcome {
            let pending: Vec<PendingRemoval> = std::mem::take(&mut self.pending_removals);
            for item in pending {
                if item.server_directory
                    && let Some(dir) = server_dir.as_deref_mut()
                {
                    for &(part_id, alias) in &item.part_aliases {
                        dir.remove_part_exact(part_id, alias);
                    }
                    if let Some(row) = item.directory {
                        dir.remove_exact(self.lifetime.instance, row);
                    }
                }
                self.part_aliases.remove(&item.key);
                if let Some(row) = item.directory {
                    self.directory.remove_exact(row);
                }
                self.bases.remove(item.key, &self.barrier);
                self.cold.remove(item.key);
                self.bounds.remove(item.key);
                self.bodies.remove(item.key);
            }
            self.departures.release_at_root_commit();
            self.notices.release_at_root_commit();
            track_outputs.drain_into(&mut self.tracker_stream);
            drop(released_pin);
            return Some(CommitOutcome::Root { track_outputs });
        }
        drop(released_pin);
        Some(outcome)
    }

    /// Unwinds every inverse in reverse order before releasing `StoreBarrier` and any held `LevelPin`.
    pub fn abort_scope(&mut self) -> bool {
        self.abort_scope_inner(None)
    }

    fn abort_scope_inner(&mut self, mut server_dir: Option<&mut ServerDirectory>) -> bool {
        let Some(aborted) = self.journal.abort_scope() else {
            return false;
        };
        self.notices.abort_to(aborted.frame.notices_start);
        self.departures.abort_to(aborted.frame.departures_mark);
        self.pending_removals.truncate(aborted.frame.removals_start);
        for inv in aborted.reversed {
            match inv {
                Inverse::Spawned {
                    key,
                    directory,
                    server_directory,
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
                    if server_directory {
                        debug_assert!(
                            server_dir.is_some(),
                            "server directory spawn must unwind through ServerEdit"
                        );
                        if let Some(dir) = server_dir.as_deref_mut() {
                            for &(part_id, alias) in &part_aliases {
                                dir.remove_part_exact(part_id, alias);
                            }
                            if let Some(row) = directory {
                                dir.remove_exact(self.lifetime.instance, row);
                            }
                        }
                    }
                    self.part_aliases.remove(&key);
                    if let Some(row) = directory {
                        self.directory.remove_exact(row);
                    }
                    self.bases.remove(key, &self.barrier);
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
                        && let Some(player) = self.players.get_mut(&body)
                    {
                        player.cold.restore_tags_raw(was.0);
                    }
                }
                Inverse::RemovalFlag { key, was } => {
                    if let Some(base) = self.bases.get_mut(key) {
                        base.set_removal_raw(was);
                    }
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
                            && let Some(FamilyBody::Display(display)) = self.bodies.get_mut(key)
                        {
                            display.latch_flags = was;
                        }
                    }
                    DerivedUndo::PositionCodecBase(_) => {}
                },
            }
        }
        self.barrier.release_journal();
        drop(aborted.released_pin);
        true
    }

    pub fn compact(&mut self) -> Result<CompactionReport, BarrierActive> {
        self.barrier.check_compact()?;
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
            if !self.players.contains_key(&body) {
                return None;
            }
            let undo = self.journal.prepare_tag_slot(o);
            let player = self.players.get_mut(&body)?;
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

    fn body_live_inner(&mut self, key: EntityKey) -> Option<LiveBodyMut<'_>> {
        if !self.bases.get(key).is_some_and(|b| !b.is_removed()) {
            return None;
        }
        let body = self.bodies.get_mut(key)?;
        Some(LiveBodyMut { body })
    }

    fn body_pair_live_inner(
        &mut self,
        a: EntityKey,
        b: EntityKey,
    ) -> Option<(LiveBodyMut<'_>, LiveBodyMut<'_>)> {
        if !self.bases.get(a).is_some_and(|base| !base.is_removed())
            || !self.bases.get(b).is_some_and(|base| !base.is_removed())
        {
            return None;
        }
        let (ba, bb) = self.bodies.get_pair_mut(a, b)?;
        Some((LiveBodyMut { body: ba }, LiveBodyMut { body: bb }))
    }

    fn player_live_inner(&mut self, body: PlayerBody) -> Option<LivePlayerMut<'_>> {
        let body = self.players.get_mut(&body)?;
        Some(LivePlayerMut { body })
    }

    fn turn_view_inner(
        &mut self,
        actor: EntityKey,
    ) -> Option<(LiveActorMut<'_>, StoreQueryView<'_, O>)> {
        self.journal.flush_pending_tag_undo();
        if !self.bases.get(actor).is_some_and(|b| !b.is_removed()) {
            return None;
        }
        let mut actor_base: Option<&mut EntityBase> = None;
        let mut other_bases: Vec<(EntityKey, &EntityBase)> =
            Vec::with_capacity(self.bases.len().saturating_sub(1));
        for (key, base) in self.bases.iter_mut() {
            if key == actor {
                actor_base = Some(base);
            } else if !base.is_removed() {
                other_bases.push((key, freeze_ref(base)));
            }
        }
        let mut actor_body: Option<&mut FamilyBody> = None;
        let mut other_bodies: Vec<(EntityKey, &FamilyBody)> =
            Vec::with_capacity(self.bodies.len().saturating_sub(1));
        for (key, body) in self.bodies.iter_mut() {
            if key == actor {
                actor_body = Some(body);
            } else {
                other_bodies.push((key, freeze_ref(body)));
            }
        }
        let base = actor_base?;
        let body = actor_body?;
        Some((
            LiveActorMut {
                key: actor,
                base,
                body,
            },
            StoreQueryView {
                lifetime: self.lifetime,
                actor,
                other_bases,
                other_bodies,
                cold: &self.cold,
                bounds: &self.bounds,
                players: &self.players,
                riding: &self.riding,
                sections: &self.sections,
                tick_list: &self.tick_list,
                directory: &self.directory,
            },
        ))
    }

    fn remove_inner(
        &mut self,
        key: EntityKey,
        reason: RemovalReason,
        persistent: bool,
        server_dir: Option<&mut ServerDirectory>,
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
        let server_directory = server_dir.is_some();
        let part_aliases = self.part_aliases.get(&key).cloned().unwrap_or_default();
        if let Some(base) = self.bases.get_mut(key) {
            base.set_removal_raw(Some(reason));
        }
        let seat = self.sections.remove(o, &self.barrier);
        let tick = self.tick_list.remove(o);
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
                server_directory,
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
            if let Some(dir) = server_dir {
                for &(part_id, alias) in &part_aliases {
                    dir.remove_part_exact(part_id, alias);
                }
                if let Some(row) = dir_row {
                    dir.remove_exact(self.lifetime.instance, row);
                }
            }
            self.part_aliases.remove(&key);
            if let Some(row) = dir_row {
                self.directory.remove_exact(row);
            }
            self.departures.stage(departure);
            self.departures.release_at_root_commit();
            self.notices.push_released(notice);
            self.bases.remove(key, &self.barrier);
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

impl EntityStore<ServerOccupant> {
    /// Opens a pinned server root scope bound to the shared `ServerDirectory`.
    pub fn edit_server<'a>(
        &'a mut self,
        directory: &'a mut ServerDirectory,
        pin: LevelPin,
    ) -> ServerEdit<'a> {
        self.begin_scope_pinned(pin);
        ServerEdit {
            store: self,
            directory,
            opened_scopes: 1,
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
            if !self.players.contains_key(&body) {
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
            let player = self.players.get(&body)?;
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
            let player = self.players.get_mut(&body)?;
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
            return self.players.get(&body)?.identified_slot(index);
        }
        None
    }

    fn identified_slot_mut(&mut self, occupant: O, index: u8) -> Option<IdentifiedSlotMut<'_>> {
        if let Some(key) = occupant.entity_key() {
            return self.bodies.get_mut(key)?.identified_slot_mut(index);
        }
        if let Some(body) = occupant.player_body() {
            return self.players.get_mut(&body)?.identified_slot_mut(index);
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
                    .get(&body)
                    .is_some_and(|p| p.base.is_slot_dirty(index))
            } else {
                self.players
                    .get(&body)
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
            && let Some(player) = self.players.get_mut(&body)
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
        let Some(key) = occupant.entity_key() else {
            return;
        };
        let Some(FamilyBody::Display(display)) = self.bodies.get_mut(key) else {
            return;
        };
        let latch_bit = match index {
            8 => Some(DISPLAY_LATCH_START_TICK),
            9 => Some(DISPLAY_LATCH_INTERP_DURATION),
            11..=16 | 18 | 19 => Some(DISPLAY_LATCH_RENDER_STATE),
            _ => None,
        };
        if let Some(bit) = latch_bit {
            let was = display.latch_flags;
            if (was & bit) == 0 {
                display.latch_flags = was | bit;
                if self.journal.is_open() {
                    self.journal
                        .record_derived(occupant, DerivedUndo::LatchFlags(was));
                }
            }
            return;
        }
        if matches!(index, 20 | 21)
            && let Some(pos) = self.bases.get(key).map(EntityBase::position)
        {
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
            let prev = self.bounds.insert(key, new_aabb);
            if self.journal.is_open()
                && let Some(aabb) = prev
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
        self.store.players.get(&body)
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
}

pub struct Edit<'a, O: OccupantKey> {
    store: &'a mut EntityStore<O>,
    opened_scopes: usize,
}

impl<'a, O: OccupantKey> Edit<'a, O> {
    #[inline]
    pub fn view(&self) -> StoreView<'_, O> {
        StoreView { store: self.store }
    }

    #[inline]
    pub const fn lifetime(&self) -> LevelLifetime {
        self.store.lifetime
    }

    #[inline]
    pub fn is_journal_open(&self) -> bool {
        self.store.journal.is_open()
    }

    #[inline]
    pub fn journal_depth(&self) -> usize {
        self.store.journal.depth()
    }

    pub fn begin_scope_pinned(&mut self, pin: LevelPin) -> usize {
        let depth = self.store.begin_scope_pinned(pin);
        self.opened_scopes += 1;
        depth
    }

    pub fn nested(&mut self) -> Edit<'_, O> {
        self.store.begin_nested_scope();
        Edit {
            store: self.store,
            opened_scopes: 1,
        }
    }

    pub fn commit_scope(&mut self) -> Option<CommitOutcome> {
        let outcome = self.store.commit_scope()?;
        self.opened_scopes = self.opened_scopes.saturating_sub(1);
        Some(outcome)
    }

    pub fn abort_scope(&mut self) -> bool {
        let ok = self.store.abort_scope();
        if ok {
            self.opened_scopes = self.opened_scopes.saturating_sub(1);
        }
        ok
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
        self.store.journal.flush_pending_tag_undo();
        let id = base.id;
        let kind = base.kind;
        let uuid = base.uuid_u128();
        let pos = base.position();
        if let Some(held) = self.store.directory.by_id(id) {
            return Err(DirectoryClash::Id(held));
        }
        if let Some(held) = self.store.directory.by_uuid(uuid) {
            return Err(DirectoryClash::Uuid(held));
        }
        let key = self.store.bases.alloc(base);
        if let Some(slot) = self.store.bases.get_mut(key) {
            slot.set_key(key);
        }
        self.store.cold.insert(key, cold);
        self.store.bounds.insert(key, bounds);
        self.store.bodies.insert(key, body);
        let o = O::from_entity_key(key);
        let dir_row = o
            .as_server_occupant()
            .map(|at| DirectoryRow { id, uuid, at });
        if let Some(row) = dir_row {
            self.store
                .directory
                .insert(row)
                .expect("prechecked directory clash");
        }
        let seat = self.store.sections.insert(o, section_for_position(pos));
        let added_tick = ticking && self.store.tick_list.add(o);
        let notice = Notice::Joined { at: o, id, kind };
        if self.store.journal.is_open() {
            self.store.journal.push_inverse(Inverse::Spawned {
                key,
                directory: dir_row,
                server_directory: false,
                part_aliases: Vec::new(),
                seat: Some(seat),
                ticked: added_tick,
            });
            self.store.notices.push_staged(notice);
        } else {
            self.store.notices.push_released(notice);
        }
        Ok(key)
    }

    pub fn remove(&mut self, key: EntityKey, reason: RemovalReason) -> Option<RemovedEntity> {
        self.remove_with_persistence(key, reason, reason.should_save())
    }

    pub fn remove_with_persistence(
        &mut self,
        key: EntityKey,
        reason: RemovalReason,
        persistent: bool,
    ) -> Option<RemovedEntity> {
        self.store.remove_inner(key, reason, persistent, None)
    }

    pub fn set_position(&mut self, at: O, to: Vec3) -> MoveOutcome {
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
        gate.resolve(delta, self.store.bounds.get(key).copied());
        self.apply_entity_move(at, key, from_pos, to, &gate)
    }

    pub fn move_entity(&mut self, at: O, gate: &MoveGate) -> MoveOutcome {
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

    pub fn move_occupant_section(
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

    pub fn set_ticking(&mut self, o: O, on: bool) -> bool {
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

    pub fn start_riding(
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

    pub fn stop_riding(&mut self, rider: O) -> bool {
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

    pub fn eject_passengers(&mut self, vehicle: O) -> usize {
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

    pub fn latch_jump(&mut self, vehicle: O, power: u8) -> bool {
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

    pub fn take_jump(&mut self, vehicle: O) -> Option<u8> {
        self.store.journal.flush_pending_tag_undo();
        let was = self.store.riding.ride_state_raw(vehicle);
        let power = self.store.riding.take_jump(vehicle)?;
        if self.store.journal.is_open() {
            self.store.journal.record_ride_state(vehicle, was);
        }
        Some(power)
    }

    /// The sole live write borrow of a body's tag set; captures once per journal scope.
    pub fn tags(&mut self, o: O) -> Option<LiveTagsMut<'_>> {
        self.store.tags_inner(o)
    }

    /// The sole synced-data writer over packed base, cold, class slots and player cells.
    pub fn synced(&mut self, o: O) -> Option<SyncedMut<'_, O>> {
        self.store.synced_inner(o)
    }

    /// Tracker view routed directly through `LevelJournal` while a scope is open.
    pub fn tracking(&mut self) -> TrackingView<'_, PlayerBody> {
        self.store.tracking_inner()
    }

    #[inline]
    pub fn base(&self, key: EntityKey) -> Option<&EntityBase> {
        let base = self.store.bases.get(key)?;
        (!base.is_removed()).then_some(base)
    }

    #[inline]
    pub fn cold(&self, key: EntityKey) -> Option<&ColdBase> {
        if !self.store.bases.get(key).is_some_and(|b| !b.is_removed()) {
            return None;
        }
        self.store.cold.get(key)
    }

    #[inline]
    pub fn body(&self, key: EntityKey) -> Option<&FamilyBody> {
        if !self.store.bases.get(key).is_some_and(|b| !b.is_removed()) {
            return None;
        }
        self.store.bodies.get(key)
    }

    pub fn body_live(&mut self, key: EntityKey) -> Option<LiveBodyMut<'_>> {
        self.store.body_live_inner(key)
    }

    pub fn body_pair_live(
        &mut self,
        a: EntityKey,
        b: EntityKey,
    ) -> Option<(LiveBodyMut<'_>, LiveBodyMut<'_>)> {
        self.store.body_pair_live_inner(a, b)
    }

    /// Splits the active actor's mutable unsynced state from a simultaneous neighbour-query view.
    pub fn turn_view(
        &mut self,
        actor: EntityKey,
    ) -> Option<(LiveActorMut<'_>, StoreQueryView<'_, O>)> {
        self.store.turn_view_inner(actor)
    }

    pub fn player_body(&self, body: PlayerBody) -> Option<&PlayerSyncedBody> {
        self.store.players.get(&body)
    }

    pub fn player_live(&mut self, body: PlayerBody) -> Option<LivePlayerMut<'_>> {
        self.store.player_live_inner(body)
    }

    pub fn register_player_body(
        &mut self,
        body: PlayerBody,
        state: PlayerSyncedBody,
    ) -> Option<PlayerSyncedBody> {
        self.store.players.insert(body, state)
    }

    pub fn unregister_player_body(&mut self, body: PlayerBody) -> Option<PlayerSyncedBody> {
        self.store.players.remove(&body)
    }

    pub fn synced_base(&self, key: EntityKey) -> Option<&SyncedBase> {
        self.store.bases.get(key).map(EntityBase::synced)
    }

    pub fn is_synced_captured(&mut self, at: O, slot: u8) -> bool {
        self.store
            .journal
            .is_captured_in_current(super::journal::CaptureKey::Synced { at, slot })
    }

    pub fn record_synced_inverse(
        &mut self,
        at: O,
        slot: u8,
        was: SyncedSnapshotValue,
        was_dirty: bool,
    ) -> bool {
        self.store.journal.record_synced(at, slot, was, was_dirty)
    }

    pub fn record_derived_inverse(&mut self, at: O, undo: DerivedUndo) {
        self.store.journal.record_derived(at, undo);
    }

    pub fn record_rode_inverse(&mut self, undo: RideUndo<O>) {
        self.store.journal.record_rode(undo);
    }

    pub fn record_tracker_undo(&mut self, undo: TrackerUndo<PlayerBody>) {
        self.store.journal.record_tracker(undo);
    }

    pub fn emit_track_output(&mut self, output: TrackOutput) {
        if self.store.journal.is_open() {
            self.store.journal.push_track_output(output);
        } else {
            self.store.tracker_stream.push(output);
        }
    }

    pub fn push_notice(&mut self, notice: Notice<O>) {
        if self.store.journal.is_open() {
            self.store.notices.push_staged(notice);
        } else {
            self.store.notices.push_released(notice);
        }
    }

    pub fn set_bounds(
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

    pub fn flush(&mut self) {
        self.store.journal.flush_pending_tag_undo();
    }
}

impl<O: OccupantKey> Drop for Edit<'_, O> {
    fn drop(&mut self) {
        self.store.journal.flush_pending_tag_undo();
        while self.opened_scopes > 0 {
            self.store.abort_scope();
            self.opened_scopes -= 1;
        }
    }
}

/// Pinned server edit operand borrowing the shared `ServerDirectory` across spawn, removal, commit and abort.
pub struct ServerEdit<'a> {
    store: &'a mut EntityStore<ServerOccupant>,
    directory: &'a mut ServerDirectory,
    opened_scopes: usize,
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
        StoreView { store: self.store }
    }

    #[inline]
    pub fn directory(&self) -> &ServerDirectory {
        self.directory
    }

    #[inline]
    pub const fn lifetime(&self) -> LevelLifetime {
        self.store.lifetime
    }

    #[inline]
    pub fn is_journal_open(&self) -> bool {
        self.store.journal.is_open()
    }

    #[inline]
    pub fn journal_depth(&self) -> usize {
        self.store.journal.depth()
    }

    pub fn nested(&mut self) -> ServerEdit<'_> {
        self.store.begin_nested_scope();
        ServerEdit {
            store: self.store,
            directory: self.directory,
            opened_scopes: 1,
        }
    }

    pub fn commit_scope(&mut self) -> Option<CommitOutcome> {
        if self.opened_scopes == 0 {
            return None;
        }
        let outcome = self.store.commit_scope_inner(Some(self.directory))?;
        self.opened_scopes -= 1;
        Some(outcome)
    }

    pub fn commit(mut self) -> Option<CommitOutcome> {
        self.commit_scope()
    }

    pub fn abort_scope(&mut self) -> bool {
        if self.opened_scopes == 0 {
            return false;
        }
        let ok = self.store.abort_scope_inner(Some(self.directory));
        if ok {
            self.opened_scopes -= 1;
        }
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
        self.store.journal.flush_pending_tag_undo();
        let level = self.store.lifetime.instance;
        let id = base.id;
        let kind = base.kind;
        let uuid = base.uuid_u128();
        let pos = base.position();
        if let Some(held) = self.directory.entry(id) {
            return Err(ServerClash::Id(held));
        }
        if let Some(held) = self.directory.part(id) {
            return Err(ServerClash::Part(held));
        }
        if let Some(held) = self.directory.by_uuid(level, uuid) {
            return Err(ServerClash::Uuid(held));
        }
        if let Some(held) = self.store.directory.by_id(id) {
            return Err(ServerClash::Id(DirectoryEntry {
                level,
                occupant: held,
            }));
        }
        if let Some(held) = self.store.directory.by_uuid(uuid) {
            return Err(ServerClash::Uuid(held));
        }
        for (index, &part_id) in part_ids.iter().enumerate() {
            if let Some(held) = self.directory.entry(part_id) {
                return Err(ServerClash::Id(held));
            }
            if let Some(held) = self.directory.part(part_id) {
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
        let key = self.store.bases.alloc(base);
        if let Some(slot) = self.store.bases.get_mut(key) {
            slot.set_key(key);
        }
        self.store.cold.insert(key, cold);
        self.store.bounds.insert(key, bounds);
        self.store.bodies.insert(key, body);
        let o = ServerOccupant::Entity(key);
        let row = DirectoryRow { id, uuid, at: o };
        self.store
            .directory
            .insert(row)
            .expect("prechecked local directory clash");
        self.directory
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
            self.directory
                .insert_part(part_id, alias)
                .expect("prechecked part alias clash");
            aliases.push((part_id, alias));
        }
        if !aliases.is_empty() {
            self.store.part_aliases.insert(key, aliases.clone());
        }
        let seat = self.store.sections.insert(o, section_for_position(pos));
        let added_tick = ticking && self.store.tick_list.add(o);
        let notice = Notice::Joined { at: o, id, kind };
        if self.store.journal.is_open() {
            self.store.journal.push_inverse(Inverse::Spawned {
                key,
                directory: Some(row),
                server_directory: true,
                part_aliases: aliases,
                seat: Some(seat),
                ticked: added_tick,
            });
            self.store.notices.push_staged(notice);
        } else {
            self.store.notices.push_released(notice);
        }
        Ok(key)
    }

    pub fn remove(&mut self, key: EntityKey, reason: RemovalReason) -> Option<RemovedEntity> {
        self.remove_with_persistence(key, reason, reason.should_save())
    }

    pub fn remove_with_persistence(
        &mut self,
        key: EntityKey,
        reason: RemovalReason,
        persistent: bool,
    ) -> Option<RemovedEntity> {
        self.store
            .remove_inner(key, reason, persistent, Some(self.directory))
    }

    pub fn set_position(&mut self, at: ServerOccupant, to: Vec3) -> MoveOutcome {
        Edit {
            store: self.store,
            opened_scopes: 0,
        }
        .set_position(at, to)
    }

    pub fn move_entity(&mut self, at: ServerOccupant, gate: &MoveGate) -> MoveOutcome {
        Edit {
            store: self.store,
            opened_scopes: 0,
        }
        .move_entity(at, gate)
    }

    pub fn move_occupant_section(
        &mut self,
        at: ServerOccupant,
        from_pos: Vec3,
        to_pos: Vec3,
    ) -> Option<(SectionSeat, SectionSeat)> {
        Edit {
            store: self.store,
            opened_scopes: 0,
        }
        .move_occupant_section(at, from_pos, to_pos)
    }

    pub fn set_ticking(&mut self, o: ServerOccupant, on: bool) -> bool {
        Edit {
            store: self.store,
            opened_scopes: 0,
        }
        .set_ticking(o, on)
    }

    pub fn start_riding(
        &mut self,
        rider: ServerOccupant,
        vehicle: ServerOccupant,
        force: bool,
        rules: &dyn RideRules<ServerOccupant>,
    ) -> Result<(), RideRefusal> {
        Edit {
            store: self.store,
            opened_scopes: 0,
        }
        .start_riding(rider, vehicle, force, rules)
    }

    pub fn stop_riding(&mut self, rider: ServerOccupant) -> bool {
        Edit {
            store: self.store,
            opened_scopes: 0,
        }
        .stop_riding(rider)
    }

    pub fn eject_passengers(&mut self, vehicle: ServerOccupant) -> usize {
        Edit {
            store: self.store,
            opened_scopes: 0,
        }
        .eject_passengers(vehicle)
    }

    pub fn latch_jump(&mut self, vehicle: ServerOccupant, power: u8) -> bool {
        Edit {
            store: self.store,
            opened_scopes: 0,
        }
        .latch_jump(vehicle, power)
    }

    pub fn take_jump(&mut self, vehicle: ServerOccupant) -> Option<u8> {
        Edit {
            store: self.store,
            opened_scopes: 0,
        }
        .take_jump(vehicle)
    }

    pub fn tags(&mut self, o: ServerOccupant) -> Option<LiveTagsMut<'_>> {
        self.store.tags_inner(o)
    }

    pub fn synced(&mut self, o: ServerOccupant) -> Option<SyncedMut<'_, ServerOccupant>> {
        self.store.synced_inner(o)
    }

    pub fn tracking(&mut self) -> TrackingView<'_, PlayerBody> {
        self.store.tracking_inner()
    }

    #[inline]
    pub fn base(&self, key: EntityKey) -> Option<&EntityBase> {
        let base = self.store.bases.get(key)?;
        (!base.is_removed()).then_some(base)
    }

    #[inline]
    pub fn cold(&self, key: EntityKey) -> Option<&ColdBase> {
        if !self.store.bases.get(key).is_some_and(|b| !b.is_removed()) {
            return None;
        }
        self.store.cold.get(key)
    }

    #[inline]
    pub fn body(&self, key: EntityKey) -> Option<&FamilyBody> {
        if !self.store.bases.get(key).is_some_and(|b| !b.is_removed()) {
            return None;
        }
        self.store.bodies.get(key)
    }

    #[inline]
    pub fn part_aliases(&self, key: EntityKey) -> &[(EntityId, PartAlias)] {
        self.store.part_aliases(key)
    }

    pub fn body_live(&mut self, key: EntityKey) -> Option<LiveBodyMut<'_>> {
        self.store.body_live_inner(key)
    }

    pub fn body_pair_live(
        &mut self,
        a: EntityKey,
        b: EntityKey,
    ) -> Option<(LiveBodyMut<'_>, LiveBodyMut<'_>)> {
        self.store.body_pair_live_inner(a, b)
    }

    pub fn turn_view(
        &mut self,
        actor: EntityKey,
    ) -> Option<(LiveActorMut<'_>, StoreQueryView<'_, ServerOccupant>)> {
        self.store.turn_view_inner(actor)
    }

    pub fn player_body(&self, body: PlayerBody) -> Option<&PlayerSyncedBody> {
        self.store.players.get(&body)
    }

    pub fn player_live(&mut self, body: PlayerBody) -> Option<LivePlayerMut<'_>> {
        self.store.player_live_inner(body)
    }

    pub fn register_player_body(
        &mut self,
        body: PlayerBody,
        state: PlayerSyncedBody,
    ) -> Option<PlayerSyncedBody> {
        self.store.players.insert(body, state)
    }

    pub fn unregister_player_body(&mut self, body: PlayerBody) -> Option<PlayerSyncedBody> {
        self.store.players.remove(&body)
    }

    pub fn set_bounds(
        &mut self,
        at: ServerOccupant,
        width: f32,
        height: f32,
        eye_height: f32,
        new_aabb: Aabb,
    ) -> Option<Aabb> {
        Edit {
            store: self.store,
            opened_scopes: 0,
        }
        .set_bounds(at, width, height, eye_height, new_aabb)
    }

    pub fn flush(&mut self) {
        self.store.journal.flush_pending_tag_undo();
    }
}

impl Drop for ServerEdit<'_> {
    fn drop(&mut self) {
        self.store.journal.flush_pending_tag_undo();
        while self.opened_scopes > 0 {
            self.store.abort_scope_inner(Some(self.directory));
            self.opened_scopes -= 1;
        }
    }
}
