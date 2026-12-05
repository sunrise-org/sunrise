use crate::save::ownership::{CommitId, OccPath, RecordGen, Uuid};
use sunrise_core::nbt::Compound;
use sunrise_core::position::{BlockPos, ChunkPos};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SavePurpose {
    ChunkSave,
    PlayerLogout,
    Structure,
    Inspect { with_id: bool },
    Transfer,
    Clone,
}

impl SavePurpose {
    pub const ALL: [SavePurpose; 7] = [
        Self::ChunkSave,
        Self::PlayerLogout,
        Self::Structure,
        Self::Inspect { with_id: false },
        Self::Inspect { with_id: true },
        Self::Transfer,
        Self::Clone,
    ];

    pub const fn route(self) -> SaveRoute {
        match self {
            Self::ChunkSave => SaveRoute {
                purpose: self,
                select: OccurrenceSelection::SectionRoots,
                top: TopEncode::Save,
                eligibility: Eligibility::ChunkRoot,
                on_refusal: RefusalOutput::Omit,
            },
            Self::PlayerLogout => SaveRoute {
                purpose: self,
                select: OccurrenceSelection::RootVehicle,
                top: TopEncode::Save,
                eligibility: Eligibility::SolePlayerRoot,
                on_refusal: RefusalOutput::Omit,
            },
            Self::Structure => SaveRoute {
                purpose: self,
                select: OccurrenceSelection::TypedBox,
                top: TopEncode::Save,
                eligibility: Eligibility::EverySelected,
                on_refusal: RefusalOutput::EmptyTopRow,
            },
            Self::Inspect { with_id } => SaveRoute {
                purpose: self,
                select: OccurrenceSelection::RequestedLive { mounted: true },
                top: TopEncode::SaveWithoutId { with_id },
                eligibility: Eligibility::AnyLive,
                on_refusal: RefusalOutput::Omit,
            },
            Self::Transfer | Self::Clone => SaveRoute {
                purpose: self,
                select: OccurrenceSelection::RequestedLive { mounted: true },
                top: TopEncode::SaveWithoutId { with_id: false },
                eligibility: Eligibility::AnyLive,
                on_refusal: RefusalOutput::Omit,
            },
        }
    }
}

/// The top-level operation of one traversal; nested rows always use `SaveAsPassenger`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TopEncode {
    /// Vanilla `Entity.save`: id plus `saveWithoutId`; a passenger refuses.
    Save,
    /// Vanilla `saveWithoutId`, mounted or not.
    SaveWithoutId { with_id: bool },
    /// Vanilla `saveAsPassenger`: refuses a non-saving removal reason or a missing encode id.
    SaveAsPassenger,
}

impl TopEncode {
    pub const fn can_refuse(self) -> bool {
        matches!(self, Self::Save | Self::SaveAsPassenger)
    }
}

/// How a passenger row is encoded under any route.
pub const NESTED_TOP: TopEncode = TopEncode::SaveAsPassenger;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RefusalOutput {
    Omit,
    /// Keeps the top-level row with its position, block pos and an empty compound.
    EmptyTopRow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OccurrenceSelection {
    SectionRoots,
    RootVehicle,
    TypedBox,
    RequestedLive { mounted: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Eligibility {
    /// Not a passenger, saving removal reason, not a sole-player tree, not owned elsewhere by K11.O.
    ChunkRoot,
    /// `root != player && count_player_passengers(root) == 1`.
    SolePlayerRoot,
    EverySelected,
    AnyLive,
}

/// Declares occurrence selection and the top-level operation for one purpose.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SaveRoute {
    pub purpose: SavePurpose,
    pub select: OccurrenceSelection,
    pub top: TopEncode,
    pub eligibility: Eligibility,
    pub on_refusal: RefusalOutput,
}

impl SaveRoute {
    pub const fn can_refuse(&self) -> bool {
        self.top.can_refuse()
    }

    /// The row a refused top-level occurrence leaves, or none when the route never refuses.
    pub const fn refusal_output(&self) -> Option<RefusalOutput> {
        if self.can_refuse() {
            Some(self.on_refusal)
        } else {
            None
        }
    }
}

const _: () = {
    let mut i = 0;
    while i < SavePurpose::ALL.len() {
        let route = SavePurpose::ALL[i].route();
        assert!(route.can_refuse() || matches!(route.on_refusal, RefusalOutput::Omit));
        assert!(!matches!(route.top, TopEncode::SaveAsPassenger));
        i += 1;
    }
    assert!(matches!(
        SavePurpose::Structure.route().on_refusal,
        RefusalOutput::EmptyTopRow
    ));
    assert!(matches!(
        SavePurpose::Inspect { with_id: true }.route().top,
        TopEncode::SaveWithoutId { with_id: true }
    ));
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BranchId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Revision(pub u64);

/// A persistent occurrence a retained branch hangs from; `E` is the live entity id of the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Anchor<E> {
    Live(E),
    Branch(BranchId),
    Root { chunk: ChunkPos, rank: u32 },
}

/// The sibling occurrence a retained branch followed in its source record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SiblingMark<E> {
    Live(E),
    Branch(BranchId),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RecordOrigin {
    Region { chunk: ChunkPos, rev: u64 },
    Pending { rev: u64 },
    LegacyTerrain,
    Generated,
    PlayerFile { player: Uuid, rev: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Provenance {
    pub origin: RecordOrigin,
    pub path: OccPath,
}

pub struct RetainedBranch<E> {
    pub id: BranchId,
    pub anchor: Anchor<E>,
    pub after: Option<SiblingMark<E>>,
    pub ordinal: u16,
    pub tag: Compound,
    pub intake: Provenance,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanState {
    Staged,
    Published,
    Committing(CommitId),
    Durable(Revision),
    Retired,
}

/// How one decoded root ended; refused and opaque nodes keep their compound as a retained branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeOutcome<E, W> {
    Accepted(E),
    Refused { why: W, branch: BranchId },
    Opaque { branch: BranchId },
}

pub struct PlanRoot<E> {
    pub uuid: Uuid,
    pub outcome: NodeOutcome<E, ()>,
}

pub struct RecordPlan<E> {
    pub source: Provenance,
    pub revision: u64,
    pub roots: Vec<PlanRoot<E>>,
    pub state: PlanState,
    pub target: Option<RecordGen>,
}

impl<E> RecordPlan<E> {
    /// A chunk whose plan is `Committing` keeps the previous generation authoritative.
    pub const fn previous_generation_authoritative(&self) -> bool {
        matches!(self.state, PlanState::Committing(_))
    }
}

/// Opaque roots and the branches anchored to them, in captured root rank.
pub struct SectionLedger<E> {
    pub roots: Vec<RetainedBranch<E>>,
}

impl<E> Default for SectionLedger<E> {
    fn default() -> Self {
        Self { roots: Vec::new() }
    }
}

/// Position data the `EmptyTopRow` output keeps for a refused structure row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EmptyRowAnchor {
    pub pos: [f64; 3],
    pub block_pos: BlockPos,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decoded<T> {
    Known(T),
    Opaque,
    Disabled,
    Invalid,
}

/// Fields of the entity body in vanilla `saveWithoutId` order, with `Entity.load` clamps; never selects, admits or retains.
pub trait BaseCodec {
    type Body;
    type Error;

    fn write_base(&self, body: &Self::Body, out: &mut Compound);
    fn read_base(&self, tag: &Compound, body: &mut Self::Body) -> Result<(), Self::Error>;
}

/// One family's leaf codec; `finalize` runs on every load route including `/data merge`.
pub trait FamilyCodec<T> {
    const OWNS: &'static [&'static str];

    fn write_fields(value: &T, out: &mut Compound);
    fn read_fields(tag: &Compound) -> Decoded<T>;
    fn finalize(value: &mut T);
}
