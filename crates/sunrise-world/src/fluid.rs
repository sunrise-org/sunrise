//! Fluid states carried by the pinned vanilla block-state registry.
//! Flow updates, spreading and entity interaction are separate simulation work.
use crate::{
    chunk::BlockState,
    compression::invalid,
    registry::{BlockRegistry, BlockStateId},
};
use std::{
    io,
    sync::{
        RwLock,
        atomic::{AtomicU64, Ordering},
    },
};

/// What a mod's world fluid does when it flows, as `FlowingFluid`'s overridable getters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModFluidRules {
    /// `Fluid.getTickDelay`.
    pub tick_delay: i32,
    /// `FlowingFluid.getDropOff`: the amount lost per block.
    pub drop_off: i32,
    /// `FlowingFluid.getSlopeFindDistance`.
    pub slope_find_distance: i32,
    /// `FlowingFluid.canConvertToSource`.
    pub converts_to_source: bool,
}

/// A world fluid a mod registered: its two registry names, the block that holds it in the
/// world and the bucket that carries it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModFluidType {
    /// `<namespace>:<path>`.
    pub id: String,
    /// `<namespace>:flowing_<path>`.
    pub flowing_id: String,
    /// Its liquid block's id: the fluid's own unless the mod names another.
    pub block_id: String,
    /// The filled bucket, when the fluid has one.
    pub bucket: Option<String>,
    pub rules: ModFluidRules,
}

/// A registered [`ModFluidType`]: small and copied around as vanilla's kinds are. Saved and
/// cached by name, because its number is only good for this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ModFluid(u16);

/// Leaked so that names stay `&'static str`, as vanilla's are; there is one entry per fluid id.
static MOD_FLUIDS: RwLock<Vec<&'static ModFluidType>> = RwLock::new(Vec::new());
static MOD_FLUID_REVISION: AtomicU64 = AtomicU64::new(0);

fn mod_fluid_table() -> std::sync::RwLockReadGuard<'static, Vec<&'static ModFluidType>> {
    MOD_FLUIDS.read().unwrap_or_else(|e| e.into_inner())
}

/// Registers a mod's fluid before any block table is built from the registry. Registering an id
/// again replaces what it does and keeps its number.
pub fn register_mod_fluid(fluid: ModFluidType) -> Result<ModFluid, ModFluidRegistrationError> {
    let mut table = MOD_FLUIDS.write().unwrap_or_else(|e| e.into_inner());
    let registered = register_in(&mut table, fluid)?;
    MOD_FLUID_REVISION.fetch_add(1, Ordering::Relaxed);
    Ok(registered)
}

pub fn mod_fluid_revision() -> u64 {
    MOD_FLUID_REVISION.load(Ordering::Relaxed)
}

/// A fluid registration was refused without changing the registry.
#[derive(Debug, PartialEq, Eq)]
pub enum ModFluidRegistrationError {
    /// Source or flowing names collide.
    NameCollision,
    /// All process-lifetime fluid identifiers are occupied.
    Capacity,
}
impl std::fmt::Display for ModFluidRegistrationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "world fluid registration refused: {self:?}")
    }
}
impl std::error::Error for ModFluidRegistrationError {}

fn register_in(
    table: &mut Vec<&'static ModFluidType>,
    fluid: ModFluidType,
) -> Result<ModFluid, ModFluidRegistrationError> {
    let at = table.iter().position(|known| known.id == fluid.id);
    if fluid.id == fluid.flowing_id
        || table.iter().enumerate().any(|(i, known)| {
            Some(i) != at
                && (known.id == fluid.flowing_id
                    || known.flowing_id == fluid.id
                    || known.flowing_id == fluid.flowing_id)
        })
    {
        return Err(ModFluidRegistrationError::NameCollision);
    }
    if at.is_none() && table.len() > usize::from(u16::MAX) {
        return Err(ModFluidRegistrationError::Capacity);
    }
    let leaked: &'static ModFluidType = Box::leak(Box::new(fluid));
    match at {
        Some(at) => {
            table[at] = leaked;
            Ok(ModFluid(at as u16))
        }
        None => {
            table.push(leaked);
            Ok(ModFluid((table.len() - 1) as u16))
        }
    }
}

/// Every registered mod fluid, in registration order.
pub fn mod_fluids() -> Vec<(ModFluid, &'static ModFluidType)> {
    mod_fluid_table()
        .iter()
        .enumerate()
        .map(|(at, fluid)| (ModFluid(at as u16), *fluid))
        .collect()
}

/// The mod fluid whose source fluid is `id` (its registry name as a fluid). A liquid block's
/// name goes through [`mod_fluid_of_block_name`]: the two differ when the mod names its block.
pub fn mod_fluid_named(id: &str) -> Option<ModFluid> {
    named_in(&mod_fluid_table(), id)
}

/// The mod fluid whose liquid block is named `name` ([`ModFluidType::block_id`]).
pub fn mod_fluid_of_block_name(name: &str) -> Option<ModFluid> {
    of_block_name_in(&mod_fluid_table(), name)
}

/// [`mod_fluid_named`] over `table`.
fn named_in(table: &[&ModFluidType], id: &str) -> Option<ModFluid> {
    table
        .iter()
        .position(|fluid| fluid.id == id)
        .map(|at| ModFluid(at as u16))
}

/// [`mod_fluid_of_block_name`] over `table`.
fn of_block_name_in(table: &[&ModFluidType], name: &str) -> Option<ModFluid> {
    table
        .iter()
        .position(|fluid| fluid.block_id == name)
        .map(|at| ModFluid(at as u16))
}

/// The mod fluid a filled bucket holds.
pub fn mod_fluid_of_bucket(bucket: &str) -> Option<ModFluid> {
    mod_fluid_table()
        .iter()
        .position(|fluid| fluid.bucket.as_deref() == Some(bucket))
        .map(|at| ModFluid(at as u16))
}

impl ModFluid {
    /// Constructs a [`ModFluid`] handle for unit tests that supply their own
    /// local fluid table without mutating the process-wide fluid registry.
    #[cfg(any(test, feature = "test-support"))]
    pub const fn for_test(index: u16) -> Self {
        Self(index)
    }
    /// Its place in [`mod_fluids`], for a table built from that list.
    pub const fn index(self) -> usize {
        self.0 as usize
    }
    /// What was registered for this fluid.
    pub fn get(self) -> &'static ModFluidType {
        mod_fluid_table()[usize::from(self.0)]
    }
}
impl serde::Serialize for ModFluid {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.get().id)
    }
}
impl<'de> serde::Deserialize<'de> for ModFluid {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let id = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        mod_fluid_named(&id)
            .ok_or_else(|| serde::de::Error::custom(format!("unregistered mod fluid {id}")))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FluidKind {
    Empty,
    FlowingWater,
    Water,
    FlowingLava,
    Lava,
    /// A mod's fluid, as a source.
    Mod(ModFluid),
    /// A mod's fluid, flowing.
    ModFlowing(ModFluid),
}
impl FluidKind {
    /// Vanilla's 26.4 fluid registry, in its order. Flowing states share their source fluid's
    /// registry entry; mod fluids come after these (`mod_fluids`).
    pub const ALL: [Self; 3] = [Self::Empty, Self::Water, Self::Lava];
    pub fn name(self) -> &'static str {
        match self {
            Self::Empty => "minecraft:empty",
            Self::FlowingWater | Self::Water => "minecraft:water",
            Self::FlowingLava | Self::Lava => "minecraft:lava",
            Self::Mod(fluid) => &fluid.get().id,
            Self::ModFlowing(fluid) => &fluid.get().flowing_id,
        }
    }
    /// Vanilla's three first; the mod-fluid table is locked only on a miss.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::vanilla_named(name).or_else(|| Self::mod_named_in(&mod_fluid_table(), name))
    }
    fn vanilla_named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }
    /// The mod fluid in `table` that `name` is the source or flowing form of.
    fn mod_named_in(table: &[&ModFluidType], name: &str) -> Option<Self> {
        table.iter().enumerate().find_map(|(at, fluid)| {
            let id = ModFluid(at as u16);
            (fluid.id == name)
                .then_some(Self::Mod(id))
                .or((fluid.flowing_id == name).then_some(Self::ModFlowing(id)))
        })
    }
    /// [`Self::from_name`] over a table a test builds, leaving the process's fluids alone.
    #[cfg(test)]
    pub(crate) fn from_name_in_test_table(table: &[&ModFluidType], name: &str) -> Option<Self> {
        Self::vanilla_named(name).or_else(|| Self::mod_named_in(table, name))
    }
    /// Its place in vanilla's fluid registry; flowing states share their source's index.
    pub const fn vanilla_index(self) -> Option<u8> {
        Some(match self {
            Self::Empty => 0,
            Self::FlowingWater | Self::Water => 1,
            Self::FlowingLava | Self::Lava => 2,
            Self::Mod(_) | Self::ModFlowing(_) => return None,
        })
    }
    /// The number a scheduled tick carries: vanilla's registry id, then the mods' fluids. Only
    /// good within a process; a save holds [`Self::name`].
    pub const fn tick_id(self) -> u32 {
        match self {
            Self::Mod(fluid) => Self::ALL.len() as u32 + 2 * fluid.0 as u32,
            Self::ModFlowing(fluid) => Self::ALL.len() as u32 + 1 + 2 * fluid.0 as u32,
            Self::Empty => 0,
            Self::FlowingWater | Self::Water => 1,
            Self::FlowingLava | Self::Lava => 2,
        }
    }
    /// The kind whose [`Self::tick_id`] is `id`.
    pub fn from_tick_id(id: u32) -> Option<Self> {
        if let Some(&kind) = Self::ALL.get(id as usize) {
            return Some(kind);
        }
        let offset = id.checked_sub(Self::ALL.len() as u32)?;
        let at = offset / 2;
        let fluid = ModFluid(u16::try_from(at).ok()?);
        (usize::from(fluid.0) < mod_fluid_table().len()).then_some(if offset % 2 == 0 {
            Self::Mod(fluid)
        } else {
            Self::ModFlowing(fluid)
        })
    }
    /// The mod fluid this is a form of.
    pub const fn mod_fluid(self) -> Option<ModFluid> {
        match self {
            Self::Mod(fluid) | Self::ModFlowing(fluid) => Some(fluid),
            _ => None,
        }
    }
    /// The kind of this fluid's state whose `source` property is `source`.
    pub const fn with_source(self, source: bool) -> Self {
        match (self, source) {
            (Self::Empty, _) => Self::Empty,
            (Self::Water | Self::FlowingWater, true) => Self::Water,
            (Self::Water | Self::FlowingWater, false) => Self::FlowingWater,
            (Self::Lava | Self::FlowingLava, true) => Self::Lava,
            (Self::Lava | Self::FlowingLava, false) => Self::FlowingLava,
            (Self::Mod(fluid) | Self::ModFlowing(fluid), true) => Self::Mod(fluid),
            (Self::Mod(fluid) | Self::ModFlowing(fluid), false) => Self::ModFlowing(fluid),
        }
    }
    pub const fn same_family(self, other: Self) -> bool {
        matches!(
            (self, other),
            (Self::Empty, Self::Empty)
                | (
                    Self::Water | Self::FlowingWater,
                    Self::Water | Self::FlowingWater
                )
                | (
                    Self::Lava | Self::FlowingLava,
                    Self::Lava | Self::FlowingLava
                )
        ) || match (self.mod_fluid(), other.mod_fluid()) {
            (Some(a), Some(b)) => a.0 == b.0,
            _ => false,
        }
    }
    /// Legacy vanilla bit in a 3-bit fluid mask; mod fluids return 0.
    pub const fn mask(self) -> u8 {
        match self.vanilla_index() {
            Some(index) => 1 << index,
            None => 0,
        }
    }
    /// Process-local fluid registry index: vanilla's three, then each mod fluid's source and flowing.
    pub const fn registry_index(self) -> u32 {
        self.tick_id()
    }
}

/// Set of fluids for a fluid tag or holder set (`HolderSet<Fluid>`), covering vanilla and mod fluids.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FluidSet {
    vanilla: u8,
    /// Mod fluids' registry indices, sorted.
    mods: Vec<u32>,
}
impl FluidSet {
    pub fn insert(&mut self, kind: FluidKind) {
        self.insert_index(kind.registry_index());
    }
    /// Adds the fluid at registry index `index` ([`FluidKind::registry_index`]).
    pub fn insert_index(&mut self, index: u32) {
        if index < FluidKind::ALL.len() as u32 {
            self.vanilla |= 1 << index;
        } else if let Err(at) = self.mods.binary_search(&index) {
            self.mods.insert(at, index);
        }
    }
    /// `FluidState.is(HolderSet)` for a state of `kind`.
    pub fn contains(&self, kind: FluidKind) -> bool {
        match kind.vanilla_index() {
            Some(_) => self.vanilla & kind.mask() != 0,
            None => self.mods.binary_search(&kind.registry_index()).is_ok(),
        }
    }
    /// Its members' registry indices, vanilla's first.
    pub fn indices(&self) -> Vec<u32> {
        (0..FluidKind::ALL.len() as u32)
            .filter(|bit| self.vanilla & (1 << bit) != 0)
            .chain(self.mods.iter().copied())
            .collect()
    }
    /// Every fluid this process has registered: vanilla's and each mod fluid's two.
    pub fn every() -> Self {
        let mut set = Self::default();
        for index in 0..FluidKind::ALL.len() as u32 + 2 * mod_fluids().len() as u32 {
            set.insert_index(index);
        }
        set
    }
}
impl FromIterator<FluidKind> for FluidSet {
    fn from_iter<I: IntoIterator<Item = FluidKind>>(kinds: I) -> Self {
        let mut set = Self::default();
        for kind in kinds {
            set.insert(kind);
        }
        set
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FluidState {
    kind: FluidKind,
    amount: u8,
    falling: bool,
}
impl FluidState {
    /// Native fluid states require an object; properties decode leniently.
    pub fn from_json(json: &str) -> io::Result<Self> {
        let value: serde_json::Value =
            serde_json::from_str(json).map_err(|e| invalid(e.to_string()))?;
        let name = value
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| invalid("missing fluid identifier"))?;
        let (namespace, path) = name.split_once(':').unwrap_or(("minecraft", name));
        let name = format!(
            "{}:{path}",
            if namespace.is_empty() {
                "minecraft"
            } else {
                namespace
            }
        );
        let kind = FluidKind::from_name(&name)
            .ok_or_else(|| invalid(format!("unknown fluid identifier {name}")))?;
        if kind == FluidKind::Empty {
            return Ok(Self::EMPTY);
        }
        let property = |name: &str| value.get("properties")?.get(name)?.as_str();
        // A mod's flowing id defaults to a flowing state, every other fluid to its source.
        let flowing_id = matches!(kind, FluidKind::ModFlowing(_));
        let source = match property("source") {
            Some("true") => true,
            Some("false") => false,
            _ => !flowing_id,
        };
        let amount = property("level")
            .and_then(crate::registry::java_integer)
            .and_then(|level| u8::try_from(level).ok())
            .filter(|level| (1..=8).contains(level))
            .unwrap_or(if flowing_id { 1 } else { 8 });
        Ok(Self {
            kind: kind.with_source(source),
            amount,
            falling: Self::falls(source, amount),
        })
    }
    /// The state's properties in name order; the empty fluid has none.
    pub fn properties(self) -> Option<[(&'static str, String); 2]> {
        (self.kind != FluidKind::Empty).then(|| {
            [
                ("level", self.amount.to_string()),
                ("source", self.is_source().to_string()),
            ]
        })
    }
    pub fn to_json(self) -> io::Result<String> {
        let mut value = serde_json::json!({"id": self.kind.name()});
        for (name, text) in self.properties().into_iter().flatten() {
            value["properties"][name] = text.into();
        }
        serde_json::to_string(&value).map_err(|e| invalid(e.to_string()))
    }
    /// `FlowingFluid.isFalling`: only a full state that is no source falls.
    const fn falls(source: bool, amount: u8) -> bool {
        !source && amount == 8
    }
    /// The state a registry entry has at `amount`: a full one that does not fall is the source.
    pub const fn of_entry(kind: FluidKind, amount: u8, falling: bool) -> Self {
        Self::new(kind.with_source(amount == 8 && !falling), amount, falling)
    }
    /// The state with these parts, or none when no fluid can be in it. Vanilla's entries hold
    /// both source and flowing states; a mod's two entries hold one form each.
    pub fn checked(kind: FluidKind, amount: u8, falling: bool, source: bool) -> Option<Self> {
        let kind = match kind.mod_fluid() {
            Some(_) => kind,
            None => kind.with_source(source),
        };
        let state = Self::new(kind, amount, falling);
        let valid = match kind {
            FluidKind::Empty => amount == 0,
            _ => {
                state.is_source() == source
                    && falling == Self::falls(source, amount)
                    && if source {
                        amount == 8
                    } else {
                        (1..=8).contains(&amount)
                    }
            }
        };
        valid.then_some(state)
    }
    /// A fluid state from its parts; the empty fluid ignores amount and falling.
    pub const fn new(kind: FluidKind, amount: u8, falling: bool) -> Self {
        if matches!(kind, FluidKind::Empty) {
            return Self::EMPTY;
        }
        Self {
            kind,
            amount,
            falling,
        }
    }
    pub const EMPTY: Self = Self {
        kind: FluidKind::Empty,
        amount: 0,
        falling: false,
    };
    pub const WATER: Self = Self {
        kind: FluidKind::Water,
        amount: 8,
        falling: false,
    };
    pub const fn kind(self) -> FluidKind {
        self.kind
    }
    pub const fn amount(self) -> u8 {
        self.amount
    }
    pub const fn falling(self) -> bool {
        self.falling
    }
    pub const fn is_source(self) -> bool {
        matches!(
            self.kind,
            FluidKind::Water | FluidKind::Lava | FluidKind::Mod(_)
        )
    }
    pub const fn is_full(self) -> bool {
        self.amount == 8
    }
    pub fn height_at<W: FluidHeightWorld>(
        self,
        world: &mut W,
        position: [i32; 3],
    ) -> Result<f32, W::Error> {
        if self.kind == FluidKind::Empty {
            return Ok(0.0);
        }
        let above = [position[0], position[1].wrapping_add(1), position[2]];
        Ok(if self.kind.same_family(world.fluid(above)?.kind) {
            1.0
        } else {
            self.own_height()
        })
    }
    pub fn camera_height_at<W: FluidHeightWorld>(
        self,
        world: &mut W,
        position: [i32; 3],
    ) -> Result<f32, W::Error> {
        if self.is_source() {
            let above = [position[0], position[1].wrapping_add(1), position[2]];
            if world.sturdy_down(above)? {
                return Ok(1.0);
            }
        }
        self.height_at(world, position)
    }
    pub fn own_height(self) -> f32 {
        f32::from(self.amount) / 9.0
    }
    pub fn from_block(state: &BlockState) -> io::Result<Self> {
        Self::from_block_with(state, mod_fluid_of_block_name)
    }
    /// [`Self::from_block`] with `mod_fluid_of_block` naming the mod fluid a block holds.
    pub fn from_block_with(
        state: &BlockState,
        mod_fluid_of_block: impl Fn(&str) -> Option<ModFluid>,
    ) -> io::Result<Self> {
        let water = state.name == "minecraft:water";
        let mod_fluid = mod_fluid_of_block(&state.name);
        if water || state.name == "minecraft:lava" || mod_fluid.is_some() {
            let level = state
                .properties
                .get("level")
                .and_then(|v| v.parse::<u8>().ok())
                .filter(|v| *v <= 15)
                .ok_or_else(|| invalid("invalid liquid block level"))?;
            let kind = match (mod_fluid, water, level == 0) {
                (Some(fluid), _, true) => FluidKind::Mod(fluid),
                (Some(fluid), _, false) => FluidKind::ModFlowing(fluid),
                (None, true, true) => FluidKind::Water,
                (None, true, false) => FluidKind::FlowingWater,
                (None, false, true) => FluidKind::Lava,
                (None, false, false) => FluidKind::FlowingLava,
            };
            return Ok(Self {
                kind,
                amount: if level == 0 || level >= 8 {
                    8
                } else {
                    8 - level
                },
                falling: level >= 8,
            });
        }
        if matches!(
            state.name.as_str(),
            "minecraft:kelp"
                | "minecraft:kelp_plant"
                | "minecraft:seagrass"
                | "minecraft:tall_seagrass"
                | "minecraft:bubble_column"
        ) {
            return Ok(Self::WATER);
        }
        match state.properties.get("waterlogged").map(String::as_str) {
            Some("true") => Ok(Self::WATER),
            None | Some("false") => Ok(Self::EMPTY),
            _ => Err(invalid("invalid waterlogged block property")),
        }
    }
}
/// `state`'s fluid when its block is a mod fluid's, whose rows copy a vanilla liquid's.
pub fn mod_fluid_of_block(state: &BlockState) -> io::Result<Option<FluidState>> {
    match mod_fluid_of_block_name(&state.name) {
        Some(_) => FluidState::from_block(state).map(Some),
        None => Ok(None),
    }
}
/// Queries required by fluid surface height and camera immersion. The caller
/// owns block shape/support behavior and world-query failures.
pub trait FluidHeightWorld {
    type Error;
    fn fluid(&mut self, position: [i32; 3]) -> Result<FluidState, Self::Error>;
    fn sturdy_down(&mut self, position: [i32; 3]) -> Result<bool, Self::Error>;
}
#[derive(Debug)]
pub struct FluidStateTable(Vec<FluidState>);
impl FluidStateTable {
    pub fn new(registry: &BlockRegistry) -> io::Result<Self> {
        (0..registry.len())
            .map(|i| FluidState::from_block(registry.state(BlockStateId(i as u32)).unwrap()))
            .collect::<io::Result<Vec<_>>>()
            .map(Self)
    }
    pub fn get(&self, state: BlockStateId) -> Option<FluidState> {
        self.0.get(state.0 as usize).copied()
    }
}

/// Bound identities for converting fluid states into their legacy liquid blocks.
pub struct FluidBlockBindings {
    air: BlockStateId,
    water: [BlockStateId; 16],
    lava: [BlockStateId; 16],
    /// Each mod fluid's block by level, by registration order; none when this registry lacks it.
    mods: Vec<Option<[BlockStateId; 16]>>,
}
impl FluidBlockBindings {
    pub fn new(registry: &BlockRegistry) -> io::Result<Self> {
        let levels = |name: &str| -> io::Result<[BlockStateId; 16]> {
            let default = registry
                .default_state(name)
                .ok_or_else(|| invalid("missing liquid block"))?;
            let mut state = registry.state(default).unwrap().clone();
            let mut result = [default; 16];
            for (level, id) in result.iter_mut().enumerate() {
                state.properties.insert("level".into(), level.to_string());
                *id = registry
                    .id(&state)
                    .ok_or_else(|| invalid("missing liquid block level"))?;
            }
            Ok(result)
        };
        Ok(Self {
            air: registry
                .default_state("minecraft:air")
                .ok_or_else(|| invalid("missing air block"))?,
            water: levels("minecraft:water")?,
            lava: levels("minecraft:lava")?,
            mods: mod_fluids()
                .into_iter()
                .map(|(_, fluid)| levels(&fluid.block_id).ok())
                .collect(),
        })
    }
    pub fn block(&self, state: FluidState) -> BlockStateId {
        if state.kind == FluidKind::Empty {
            return self.air;
        }
        let level = if state.is_source() {
            0
        } else {
            8 - state.amount.min(8) + if state.falling { 8 } else { 0 }
        } as usize;
        if let Some(fluid) = state.kind.mod_fluid() {
            return self
                .mods
                .get(usize::from(fluid.0))
                .copied()
                .flatten()
                .map_or(self.air, |levels| levels[level]);
        }
        if state.kind.same_family(FluidKind::Water) {
            self.water[level]
        } else {
            self.lava[level]
        }
    }
}

/// A fluid state as its parts: kind, amount and falling.
impl From<&FluidState> for (FluidKind, u8, bool) {
    fn from(state: &FluidState) -> Self {
        (state.kind, state.amount, state.falling)
    }
}

/// A fluid state from its parts (`FluidState::new`).
impl From<(FluidKind, u8, bool)> for FluidState {
    fn from((kind, amount, falling): (FluidKind, u8, bool)) -> Self {
        Self::new(kind, amount, falling)
    }
}

#[cfg(test)]
mod mod_fluid_tests;
