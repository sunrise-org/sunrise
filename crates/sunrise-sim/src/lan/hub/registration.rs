//! Level rows: validated, staged registration bound to one instance (§3.6), and fixture registration by name.
use super::clock_sync::{ClockBinding, ClockPublishError};
use super::levels::{HubLevel, HubLevelId, HubRowState};
use super::*;
use crate::chunk::LevelShape;
use crate::store::level_lifetime::LevelInstance;

/// A dimension's wire and registry name: it addresses hub rows.
pub type DimName = sunrise_core::level_key::LevelKey;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistrationError {
    UnknownDimensionType(DimName),
    UnknownClock(Box<str>),
    UnknownShape(DimName),
    /// No validated clock wire map is live: the negotiated registry lacks the mandatory Overworld clock, or none was resolved.
    Clocks(ClockPublishError),
}

/// Why a row's publication step was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowRefused {
    /// Another hub's id, an older `row_gen`, or no such row.
    Stale,
    NotStaged(HubRowState),
}

impl Hub {
    /// The negotiated dimension type and configured shape of `name`; a level the hub was not configured with is refused.
    fn level_facts(&self, name: DimName) -> Result<(i32, LevelShape), RegistrationError> {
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
        Ok((dimension_type, shape))
    }

    /// Fixture registration: the row for `key`, live at once with no clock validation; a known key gets its shape and dimension type refreshed.
    #[cfg(any(test, feature = "test-support"))]
    pub fn register_level(&mut self, key: sunrise_core::level_key::LevelKey) -> HubLevelId {
        let (dimension_type, shape) = self.level_facts(key).unwrap_or_else(|error| {
            panic!("the hub cannot register level {}: {error:?}", key.id())
        });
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

    /// Refuses any row while no validated clock map is live, and a clock the negotiated registry does not carry; `None` (a level with no clock) is bound.
    fn check_clock_bound(&self, clock: ClockBinding) -> Result<(), RegistrationError> {
        let Some(map) = self.clocks.map() else {
            return Err(RegistrationError::Clocks(
                ClockPublishError::MissingOverworld,
            ));
        };
        let Some(id) = clock else {
            return Ok(());
        };
        if map.wire(id).is_some() {
            return Ok(());
        }
        let name = self
            .clocks
            .name_of(id)
            .map_or_else(|| format!("clock #{}", id.index()), str::to_owned);
        Err(RegistrationError::UnknownClock(name.into()))
    }

    /// Binds `level` to `clock`; an unbound clock is refused and the row keeps its binding.
    pub fn bind_level_clock(
        &mut self,
        level: HubLevelId,
        clock: ClockBinding,
    ) -> Result<(), RegistrationError> {
        self.check_clock_bound(clock)?;
        self.levels
            .row_any_mut(level)
            .expect("the caller holds an id this hub handed out")
            .binding = clock;
        Ok(())
    }

    /// The one validated publication of a level row at startup and world adoption: the clock wire map of `layout` resolves (Overworld mandatory), the row stages with its checked binding, then commits. Any refusal publishes nothing.
    pub fn register_row(
        &mut self,
        name: DimName,
        instance: LevelInstance,
        layout: &sunrise_world::clock_layout::ClockLayout,
        clock: ClockBinding,
    ) -> Result<HubLevelId, RegistrationError> {
        self.resolve_clock_map(layout)
            .map_err(RegistrationError::Clocks)?;
        let id = self.stage_row(name, instance, clock)?;
        self.commit_row(id)
            .expect("a row staged by this call commits");
        Ok(id)
    }

    /// Stages `name`'s row for `instance` from the hub's own level configuration (§3.3 open step 3): views, tracking and joins skip it until `commit_row`. Refused while no validated clock map is live.
    pub fn stage_row(
        &mut self,
        name: DimName,
        instance: LevelInstance,
        clock: ClockBinding,
    ) -> Result<HubLevelId, RegistrationError> {
        let (dimension_type, shape) = self.level_facts(name)?;
        self.check_clock_bound(clock)?;
        let id = match self.level_ids.get(name.id()) {
            Some(&old) => {
                self.levels
                    .rebind_at(old.index(), dimension_type, shape, HubRowState::Staged)
            }
            None => self.levels.push(HubLevel::new(
                name,
                dimension_type,
                shape,
                HubRowState::Staged,
            )),
        };
        let row = self
            .levels
            .row_any_mut(id)
            .expect("the row was just staged");
        row.instance = Some(instance);
        row.binding = clock;
        self.level_ids.insert(name.id(), id);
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
