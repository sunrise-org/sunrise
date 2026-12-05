//! Level rows: legacy registration by name, and staged registration bound to one instance (§3.6).
use super::clock_sync::ClockBinding;
use super::levels::{HubLevel, HubLevelId, HubRowState};
use super::*;
use crate::chunk::LevelShape;
use crate::store::level_lifetime::LevelInstance;
use sunrise_world::clock_layout::ClockId;

/// A dimension's wire and registry name: it addresses hub rows.
pub type DimName = sunrise_core::level_key::LevelKey;

/// Everything a row needs before it is staged, resolved by the opener.
#[derive(Clone, Copy, Debug)]
pub struct LevelRegistration {
    pub name: DimName,
    pub instance: LevelInstance,
    pub dimension_type: i32,
    pub shape: LevelShape,
    pub clock: ClockBinding,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistrationError {
    UnknownDimensionType(DimName),
    UnknownClock(Box<str>),
    UnknownShape(DimName),
}

/// Why a row's publication step was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowRefused {
    /// Another hub's id, an older `row_gen`, or no such row.
    Stale,
    NotStaged(HubRowState),
}

impl Hub {
    /// The row for `key`, made on first sight; a known key gets its shape and dimension type refreshed from `config.levels`.
    pub fn register_level(&mut self, key: sunrise_core::level_key::LevelKey) -> HubLevelId {
        let dimension_type = self
            .sync
            .id(
                "minecraft:dimension_type",
                self.config.levels.dimension_type(key.id()),
            )
            .unwrap_or(0);
        let shape = self.config.levels.get(key.id());
        if let Some(&id) = self.level_ids.get(key.id()) {
            let row = &mut self.levels[id];
            row.dimension_type = dimension_type;
            row.shape = shape;
            return id;
        }
        let id = self
            .levels
            .push(HubLevel::new(key, dimension_type, shape, HubRowState::Live));
        self.level_ids.insert(key.id(), id);
        id
    }

    /// The clock `level` follows (`None`: the Overworld's), by `minecraft:world_clock` name.
    pub fn set_level_clock(&mut self, level: HubLevelId, clock: Option<&str>) {
        self.levels[level].clock =
            clock.and_then(|name| self.sync.id("minecraft:world_clock", name));
    }

    /// Stages `name` for `instance` from the hub's own level configuration; the integration commit folds it into `stage_row`.
    pub fn register_level_staged(
        &mut self,
        name: DimName,
        instance: LevelInstance,
        clock: ClockBinding,
    ) -> Result<HubLevelId, RegistrationError> {
        let dimension_type = self
            .sync
            .id(
                "minecraft:dimension_type",
                self.config.levels.dimension_type(name.id()),
            )
            .ok_or(RegistrationError::UnknownDimensionType(name))?;
        let shape = self
            .config
            .levels
            .try_get(name.id())
            .ok_or(RegistrationError::UnknownShape(name))?;
        self.stage_row(LevelRegistration {
            name,
            instance,
            dimension_type,
            shape,
            clock,
        })
    }

    /// Stages the row (§3.3 open step 3): views, tracking and joins skip it until `commit_row`.
    pub fn stage_row(&mut self, reg: LevelRegistration) -> Result<HubLevelId, RegistrationError> {
        let types = self.sync.dynamic.len("minecraft:dimension_type");
        if usize::try_from(reg.dimension_type).map_or(true, |ty| ty >= types) {
            return Err(RegistrationError::UnknownDimensionType(reg.name));
        }
        let wire = match reg.clock {
            Some(id) => {
                let bound = self.clocks.map().and_then(|map| map.wire(id));
                let Some(wire) = bound else {
                    let name = self
                        .clocks
                        .name_of(id)
                        .map_or_else(|| format!("clock #{}", id.index()), str::to_owned);
                    return Err(RegistrationError::UnknownClock(name.into()));
                };
                (id != ClockId::OVERWORLD).then_some(wire)
            }
            None => None,
        };
        let id = match self.level_ids.get(reg.name.id()) {
            Some(&old) => self.levels.rebind_at(
                old.index(),
                reg.dimension_type,
                reg.shape,
                HubRowState::Staged,
            ),
            None => self.levels.push(HubLevel::new(
                reg.name,
                reg.dimension_type,
                reg.shape,
                HubRowState::Staged,
            )),
        };
        let row = self
            .levels
            .row_any_mut(id)
            .expect("the row was just staged");
        row.instance = Some(reg.instance);
        row.binding = reg.clock;
        row.clock = wire;
        self.level_ids.insert(reg.name.id(), id);
        Ok(id)
    }

    /// Publishes a staged row (`Staged -> Live`); callback-free.
    pub fn commit_row(&mut self, id: HubLevelId) -> Result<(), RowRefused> {
        let row = self.levels.row_any_mut(id).ok_or(RowRefused::Stale)?;
        match row.state {
            HubRowState::Staged => {
                row.state = HubRowState::Live;
                Ok(())
            }
            state => Err(RowRefused::NotStaged(state)),
        }
    }

    /// Retires a staged row that never published (`Staged -> Quarantined`); its `row_gen` never resolves again.
    pub fn quarantine_row(&mut self, id: HubLevelId) -> Result<(), RowRefused> {
        let row = self.levels.row_any_mut(id).ok_or(RowRefused::Stale)?;
        match row.state {
            HubRowState::Staged => {
                row.state = HubRowState::Quarantined;
                row.row_gen = row
                    .row_gen
                    .checked_add(1)
                    .expect("hub row generations exhausted");
                Ok(())
            }
            state => Err(RowRefused::NotStaged(state)),
        }
    }
}
