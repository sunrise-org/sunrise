//! World-owned loot capabilities: items, level reads, sequences and effects are supplied by their owners.
use super::roll_random::{InvalidBound, RollRandom};
use super::{LootStackAccess, LootStackEditAccess, LootToolAccess};
use crate::rows::{BlockRow, DamageTypeRow, EntityTypeRow, ItemRow, RegistryRows};
use std::num::NonZeroI64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use sunrise_core::{
    equipment_slot::EquipmentSlot, geometry::Vec3, identifier::Identifier, nbt::Compound,
    position::BlockPos,
};

/// Which loot context parameters a roll was given, one bit per parameter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ParamSet(pub u32);

/// One of the vanilla 26.3 loot context parameters, in `LootContextParams` order; its bit in a `ParamSet` is its index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LootParam {
    ThisEntity,
    InteractingEntity,
    TargetEntity,
    LastDamagePlayer,
    DamageSource,
    AttackingEntity,
    DirectAttackingEntity,
    Origin,
    BlockState,
    BlockEntity,
    Tool,
    ExplosionRadius,
    EnchantmentLevel,
    EnchantmentActive,
    AdditionalCostComponentAllowed,
    Container,
}

impl LootParam {
    pub const ALL: [Self; 16] = [
        Self::ThisEntity,
        Self::InteractingEntity,
        Self::TargetEntity,
        Self::LastDamagePlayer,
        Self::DamageSource,
        Self::AttackingEntity,
        Self::DirectAttackingEntity,
        Self::Origin,
        Self::BlockState,
        Self::BlockEntity,
        Self::Tool,
        Self::ExplosionRadius,
        Self::EnchantmentLevel,
        Self::EnchantmentActive,
        Self::AdditionalCostComponentAllowed,
        Self::Container,
    ];

    pub const fn bit(self) -> u32 {
        1 << self as u32
    }

    /// The bare vanilla name, as a context-set `required` or `optional` list spells it.
    pub const fn id(self) -> &'static str {
        match self {
            Self::ThisEntity => "this_entity",
            Self::InteractingEntity => "interacting_entity",
            Self::TargetEntity => "target_entity",
            Self::LastDamagePlayer => "last_damage_player",
            Self::DamageSource => "damage_source",
            Self::AttackingEntity => "attacking_entity",
            Self::DirectAttackingEntity => "direct_attacking_entity",
            Self::Origin => "origin",
            Self::BlockState => "block_state",
            Self::BlockEntity => "block_entity",
            Self::Tool => "tool",
            Self::ExplosionRadius => "explosion_radius",
            Self::EnchantmentLevel => "enchantment_level",
            Self::EnchantmentActive => "enchantment_active",
            Self::AdditionalCostComponentAllowed => "additional_cost_component_allowed",
            Self::Container => "container",
        }
    }

    /// Accepts the bare name or `minecraft:name`.
    pub fn from_id(id: &str) -> Option<Self> {
        let bare = id.strip_prefix("minecraft:").unwrap_or(id);
        Self::ALL.into_iter().find(|param| param.id() == bare)
    }
}

impl ParamSet {
    pub const fn contains(self, param: LootParam) -> bool {
        self.0 & param.bit() != 0
    }

    #[must_use]
    pub const fn with(self, param: LootParam) -> Self {
        Self(self.0 | param.bit())
    }
}

/// An arena id of a bound holder set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HolderSetRef(pub u32);

const OVERWORLD_CLOCK: &str = "minecraft:overworld";
const END_CLOCK: &str = "minecraft:the_end";
static NEXT_LAYOUT_ID: AtomicU64 = AtomicU64::new(0);

/// A clock's slot in a `ClockLayout`; `NONE` is the defined "no clock" state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ClockId(u32);

impl ClockId {
    pub const OVERWORLD: ClockId = ClockId(0);
    pub const END: ClockId = ClockId(1);
    /// A level whose dimension type declares no default clock.
    pub const NONE: ClockId = ClockId(u32::MAX);

    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    fn at(index: usize) -> Self {
        Self(u32::try_from(index).expect("clock count fits u32"))
    }
}

/// The frozen clock names of one data generation, built once and shared by `Arc`.
#[derive(Debug)]
pub struct ClockLayout {
    names: Box<[Box<str>]>,
    by_name: Box<[(Box<str>, ClockId)]>,
    id: u64,
}

// The two builtin clocks keep it from ever being empty.
#[allow(clippy::len_without_is_empty)]
impl ClockLayout {
    /// OVERWORLD = 0 and END = 1 always; the remaining names sorted and deduplicated; a process-unique `id`.
    pub fn new(extra: impl IntoIterator<Item = Box<str>>) -> Arc<Self> {
        let mut rest: Vec<Box<str>> = extra
            .into_iter()
            .filter(|name| &**name != OVERWORLD_CLOCK && &**name != END_CLOCK)
            .collect();
        rest.sort();
        rest.dedup();
        let names: Box<[Box<str>]> = [OVERWORLD_CLOCK, END_CLOCK]
            .into_iter()
            .map(Box::<str>::from)
            .chain(rest)
            .collect();
        let mut by_name: Vec<(Box<str>, ClockId)> = names
            .iter()
            .enumerate()
            .map(|(index, name)| (name.clone(), ClockId::at(index)))
            .collect();
        by_name.sort();
        Arc::new(Self {
            names,
            by_name: by_name.into(),
            id: NEXT_LAYOUT_ID.fetch_add(1, Ordering::Relaxed),
        })
    }

    pub fn builtin() -> Arc<Self> {
        Self::new(std::iter::empty())
    }

    pub fn resolve(&self, name: &str) -> Option<ClockId> {
        let at = self
            .by_name
            .binary_search_by(|(known, _)| known.as_ref().cmp(name))
            .ok()?;
        Some(self.by_name[at].1)
    }

    /// Panics on an id that did not come from this layout.
    pub fn name(&self, id: ClockId) -> &str {
        &self.names[id.index()]
    }

    pub fn ids(&self) -> impl ExactSizeIterator<Item = ClockId> + '_ {
        (0..self.names.len()).map(ClockId::at)
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn id(&self) -> u64 {
        self.id
    }
}

/// `totals` did not hold exactly one entry per layout clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockValuesMismatch {
    pub layout: usize,
    pub totals: usize,
}

/// The clock totals a roll reads (K8): one `i64` per layout clock, borrowed through `LootLevelReads`.
#[derive(Clone, Debug)]
pub struct ClockValues {
    layout: Arc<ClockLayout>,
    totals: Arc<[i64]>,
}

impl ClockValues {
    pub fn new(layout: Arc<ClockLayout>, totals: Arc<[i64]>) -> Result<Self, ClockValuesMismatch> {
        if layout.len() != totals.len() {
            return Err(ClockValuesMismatch {
                layout: layout.len(),
                totals: totals.len(),
            });
        }
        Ok(Self { layout, totals })
    }

    /// `None` for `ClockId::NONE` or an id past this layout.
    pub fn total(&self, id: ClockId) -> Option<i64> {
        self.totals.get(id.index()).copied()
    }

    pub fn total_by_name(&self, name: &str) -> Option<i64> {
        self.total(self.layout.resolve(name)?)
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
    ) -> Result<(), RootModifierError>;
}

/// `Refused` is the callback declining and stays local to it; `Fatal` is an evaluator failure that ends the root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RootModifierError {
    Refused(String),
    Fatal(LootError),
}

impl From<LootError> for RootModifierError {
    fn from(error: LootError) -> Self {
        Self::Fatal(error)
    }
}

impl From<InvalidBound> for RootModifierError {
    fn from(error: InvalidBound) -> Self {
        Self::Fatal(error.into())
    }
}

/// A modifier that declined, by its position in application order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootModifierRefusal {
    pub index: usize,
    pub reason: String,
}

/// Applies every installed root modifier in order; a refusal is recorded and keeps its edits and draws, a fatal error aborts.
pub fn apply_root_modifiers<I: LootItems>(
    list: &mut Vec<I::Candidate>,
    cx: &mut LootCx<'_, '_, I>,
) -> Result<Vec<RootModifierRefusal>, LootError> {
    let items = cx.ops.items;
    let mut refusals = Vec::new();
    for (index, modifier) in items.root_modifiers().iter().enumerate() {
        match modifier.apply(list, cx) {
            Ok(()) => {}
            Err(RootModifierError::Refused(reason)) => {
                refusals.push(RootModifierRefusal { index, reason });
            }
            Err(RootModifierError::Fatal(error)) => return Err(error),
        }
    }
    Ok(refusals)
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
