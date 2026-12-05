//! World-owned loot capabilities: items, level reads, sequences and effects are supplied by their owners.
use super::roll_random::{InvalidBound, RollRandom};
use super::{LootStackAccess, LootStackEditAccess, LootToolAccess};
use crate::rows::{BlockRow, DamageTypeRow, EntityTypeRow, ItemRow, RegistryRows};
use std::collections::BTreeMap;
use std::num::NonZeroI64;
use std::sync::Arc;
use sunrise_core::{
    equipment_slot::EquipmentSlot, geometry::Vec3, identifier::Identifier, nbt::Compound,
    position::BlockPos,
};

/// Which loot context parameters a roll was given, one bit per parameter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ParamSet(pub u32);

/// An arena id of a bound holder set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HolderSetRef(pub u32);

/// The named-clock totals a roll reads (K8): one `i64` per clock name, borrowed through `LootLevelReads`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClockValues {
    totals: BTreeMap<Identifier, i64>,
}

impl ClockValues {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the total this name held before, if any.
    pub fn insert(&mut self, name: Identifier, total: i64) -> Option<i64> {
        self.totals.insert(name, total)
    }

    pub fn total_by_name(&self, name: &Identifier) -> Option<i64> {
        self.totals.get(name).copied()
    }

    /// `None` for an unparsable or unknown name.
    pub fn get(&self, name: &str) -> Option<i64> {
        self.total_by_name(&Identifier::parse(name).ok()?)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WeatherFacts {
    pub raining: bool,
    pub thundering: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EnvAttr(pub u32);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EnvValue {
    Bool(bool),
    Float(f32),
    Color(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MapId(pub i32);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapSpec {
    pub destination: HolderSetRef,
    pub decoration: Identifier,
    pub zoom: u8,
    pub search_radius: i32,
    pub skip_known: bool,
}

pub trait LootNbtRead {
    fn compound(&self) -> &Compound;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EffectFacts {
    pub amplifier: i32,
    pub duration: i32,
    pub ambient: bool,
    pub visible: bool,
}

pub trait LootEffectsRead {
    fn effect(&self, id: &Identifier) -> Option<EffectFacts>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotRange {
    pub first: i32,
    pub count: i32,
}

pub trait LootSlotSource {
    fn stack(&self, slot: i32) -> Option<&dyn LootStackAccess>;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EntityFlagFacts {
    pub on_fire: bool,
    pub crouching: bool,
    pub sprinting: bool,
    pub swimming: bool,
    pub baby: bool,
}

pub trait LootEntityReads {
    fn equipment(&self, slot: EquipmentSlot) -> Option<&dyn LootStackAccess>;
    fn effects(&self) -> &dyn LootEffectsRead;
    fn vehicle(&self) -> Option<LootEntityFacts<'_>>;
    fn passenger(&self) -> Option<LootEntityFacts<'_>>;
    fn targeted(&self) -> Option<LootEntityFacts<'_>>;
    fn nbt(&self) -> Option<&dyn LootNbtRead>;
    fn slots(&self, range: SlotRange) -> &dyn LootSlotSource;
    fn team(&self) -> Option<&str>;
    fn score(&self, objective: &str) -> Option<i32>;
}

#[derive(Clone, Copy)]
pub struct LootEntityFacts<'a> {
    pub row: EntityTypeRow,
    pub uuid: [i32; 4],
    pub pos: Vec3,
    pub flags: EntityFlagFacts,
    pub lazy: &'a dyn LootEntityReads,
}

#[derive(Clone, Copy)]
pub struct DamageFacts<'a> {
    pub row: DamageTypeRow,
    pub direct: Option<LootEntityFacts<'a>>,
    pub causing: Option<LootEntityFacts<'a>>,
    pub source_pos: Option<Vec3>,
}

#[derive(Clone, Copy)]
pub struct BlockFacts<'a> {
    pub block: BlockRow,
    pub properties: &'a [(&'a str, &'a str)],
    pub entity: Option<&'a dyn LootNbtRead>,
}

#[derive(Clone, Copy)]
pub struct LootFacts<'a> {
    pub set: ParamSet,
    pub origin: Option<Vec3>,
    pub this: Option<LootEntityFacts<'a>>,
    pub attacker: Option<LootEntityFacts<'a>>,
    pub direct_attacker: Option<LootEntityFacts<'a>>,
    pub last_damage_player: Option<LootEntityFacts<'a>>,
    pub damage: Option<DamageFacts<'a>>,
    pub tool: Option<&'a dyn LootToolAccess>,
    pub explosion_radius: Option<f32>,
    pub block: Option<BlockFacts<'a>>,
    pub enchantment_level: Option<i32>,
    pub luck: f32,
}

pub trait LootRegistries: RegistryRows {
    fn item_id(&self, row: ItemRow) -> Option<&Identifier>;
}

/// Used generically (`I: LootItems`), never as `dyn`; world names neither `ItemStack` nor `LootCandidate`.
pub trait LootItems {
    type Stack;
    type Candidate;
    fn registries(&self) -> &dyn LootRegistries;
    fn candidate(&self, item: ItemRow, count: i32) -> Self::Candidate;
    #[allow(clippy::wrong_self_convention)]
    fn from_stack(&self, stack: Self::Stack) -> Self::Candidate;
    fn edit<'c>(&self, c: &'c mut Self::Candidate) -> &'c mut dyn LootStackEditAccess;
    fn max_stack(&self, c: &Self::Candidate) -> i32;
    fn split(&self, c: Self::Candidate, at: i32) -> (Self::Candidate, Self::Candidate);
    #[allow(clippy::wrong_self_convention)]
    fn into_stack(&self, c: Self::Candidate) -> Self::Stack;
    /// The installed root modifiers in application order; single-stack `BoundFunction`s stay in their own role.
    fn root_modifiers(&self) -> &[Arc<dyn LootRootModifier<Self>>]
    where
        Self: Sized;
}

/// A list-level root modifier: it sees the whole post-split candidate list and draws from the active roll.
pub trait LootRootModifier<I: LootItems> {
    fn apply(
        &self,
        list: &mut Vec<I::Candidate>,
        cx: &mut LootCx<'_, '_, I>,
    ) -> Result<(), LootError>;
}

/// Applies every installed root modifier in order; an error keeps the earlier edits and draws.
pub fn apply_root_modifiers<I: LootItems>(
    list: &mut Vec<I::Candidate>,
    cx: &mut LootCx<'_, '_, I>,
) -> Result<(), LootError> {
    let items = cx.ops.items;
    for modifier in items.root_modifiers() {
        modifier.apply(list, cx)?;
    }
    Ok(())
}

/// Shared `&self` reads only: no method reaches a random stream.
pub trait LootLevelReads {
    fn clocks(&self) -> &ClockValues;
    fn weather(&self) -> WeatherFacts;
    fn block(&self, at: BlockPos) -> BlockFacts<'_>;
    fn biome_in(&self, at: BlockPos, set: HolderSetRef) -> bool;
    fn env(&self, attr: EnvAttr, at: Vec3) -> EnvValue;
    fn storage(&self, id: &Identifier) -> Option<&dyn LootNbtRead>;
    fn score(&self, holder: &str, objective: &str) -> Option<i32>;
}

/// The sequence pool as its own `&mut` operand, apart from the reads.
pub trait LootSequences {
    fn sequence(&mut self, id: &Identifier) -> &mut dyn RollRandom;
}

pub trait LootDynamic<C> {
    fn drops(&mut self, name: &Identifier, out: &mut dyn FnMut(C));
}

/// Mutating level operations: a structure search may load structure-start chunks.
pub trait LootEffects {
    fn nearest_structure(
        &mut self,
        tag: HolderSetRef,
        from: BlockPos,
        radius: i32,
        skip_known: bool,
    ) -> Option<BlockPos>;
    fn create_map(&mut self, spec: MapSpec) -> Result<MapId, LootError>;
}

/// `facts`, `reads` and `items` are shared; `dynamic` and `effects` are unique.
pub struct LootOps<'a, I: LootItems> {
    pub facts: &'a LootFacts<'a>,
    pub reads: &'a dyn LootLevelReads,
    pub items: &'a I,
    pub dynamic: Option<&'a mut dyn LootDynamic<I::Candidate>>,
    pub effects: &'a mut dyn LootEffects,
}

/// `'s` is the selected stream's own lifetime, so pairing it with `ops` never shortens `'a`.
pub struct LootCx<'a, 's, I: LootItems> {
    pub ops: LootOps<'a, I>,
    pub stream: &'s mut dyn RollRandom,
}

/// `Seeded` is a non-zero container seed, `Given` ignores the table's sequence, `Level` selects it.
pub enum LootStreams<'r> {
    Seeded(NonZeroI64),
    Given(&'r mut dyn RollRandom),
    Level {
        level: &'r mut dyn RollRandom,
        sequences: &'r mut dyn LootSequences,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LootError {
    Bound(InvalidBound),
    Weight { total: i64 },
    Registered(String),
    Effect(String),
}

impl From<InvalidBound> for LootError {
    fn from(error: InvalidBound) -> Self {
        Self::Bound(error)
    }
}

impl std::fmt::Display for LootError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bound(error) => write!(f, "loot draw: {error}"),
            Self::Weight { total } => write!(f, "loot weights total {total}, above i32::MAX"),
            Self::Registered(message) => write!(f, "registered loot callback: {message}"),
            Self::Effect(message) => write!(f, "loot effect: {message}"),
        }
    }
}

impl std::error::Error for LootError {}
