//! World-owned POI identities and compiled custom block-state membership.
use super::{PoiType, saved_poi};
use crate::chunk::BlockState;
use std::collections::BTreeMap;

/// A POI identity scoped to one prepared snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoiIdentity {
    Vanilla(PoiType),
    Custom(u32),
}
impl From<PoiType> for PoiIdentity {
    fn from(value: PoiType) -> Self {
        Self::Vanilla(value)
    }
}

/// A mod's `PoiType`: its block states, `maxTickets` and `validRange`.
#[derive(Clone, Debug)]
pub struct CustomPoi {
    pub name: String,
    pub states: Vec<BlockState>,
    pub max_tickets: i32,
    pub valid_range: i32,
}

static MOD_TYPES: std::sync::RwLock<Option<std::sync::Arc<[String]>>> =
    std::sync::RwLock::new(None);

/// Installs the names the mods add to `minecraft:point_of_interest_type`, once they are declared.
pub fn install_mod_types(mut names: Vec<String>) {
    names.sort();
    names.dedup();
    *MOD_TYPES
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(names.into());
}

/// The names the mods add to `minecraft:point_of_interest_type`, sorted.
pub fn mod_types() -> std::sync::Arc<[String]> {
    MOD_TYPES
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .unwrap_or_default()
}

/// Custom membership is resolved before publication, never on a villager tick.
#[derive(Debug, Default)]
pub struct PoiSnapshot {
    names: Vec<String>,
    /// `maxTickets` and `validRange` by slot.
    limits: Vec<(i32, i32)>,
    by_name: sunrise_core::fast_hash::FxHashMap<String, u32>, // LOOKUP
    states: BTreeMap<BlockState, PoiIdentity>,                // LOOKUP
}
impl PoiSnapshot {
    /// Compile all custom types in canonical order before assigning their slots.
    pub fn prepare(mut types: Vec<CustomPoi>) -> Result<Self, String> {
        types.sort_by(|a, b| a.name.cmp(&b.name));
        let mut snapshot = Self::default();
        for poi in types {
            snapshot.add(poi)?;
        }
        Ok(snapshot)
    }
    /// The custom names, by slot.
    pub fn names(&self) -> &[String] {
        &self.names
    }
    pub fn max_tickets(&self, poi: PoiIdentity) -> i32 {
        match poi {
            PoiIdentity::Vanilla(p) => p.max_tickets() as i32,
            PoiIdentity::Custom(i) => self.limits.get(i as usize).map_or(1, |limits| limits.0),
        }
    }
    pub fn valid_range(&self, poi: PoiIdentity) -> i32 {
        match poi {
            PoiIdentity::Vanilla(p) => p.valid_range(),
            PoiIdentity::Custom(i) => self.limits.get(i as usize).map_or(1, |limits| limits.1),
        }
    }
    pub fn resolve(&self, name: &str) -> Option<PoiIdentity> {
        PoiType::from_id(name)
            .map(PoiIdentity::Vanilla)
            .or_else(|| self.by_name.get(name).copied().map(PoiIdentity::Custom))
    }
    pub fn name(&self, poi: PoiIdentity) -> Option<&str> {
        match poi {
            PoiIdentity::Vanilla(p) => Some(p.id()),
            PoiIdentity::Custom(i) => self.names.get(i as usize).map(String::as_str),
        }
    }
    pub fn custom(&self, state: &BlockState) -> Option<PoiIdentity> {
        if self.states.is_empty() {
            None
        } else {
            self.states.get(state).copied()
        }
    }
    pub fn classify(&self, state: &BlockState) -> Option<PoiIdentity> {
        saved_poi(state)
            .map(PoiIdentity::Vanilla)
            .or_else(|| self.custom(state))
    }
    fn add(&mut self, poi: CustomPoi) -> Result<(), String> {
        let name = poi.name.as_str();
        let limits = (poi.max_tickets, poi.valid_range);
        if name.starts_with("minecraft:") {
            return Err(format!("reserved POI {name}"));
        }
        let index = if let Some(index) = self.by_name.get(name) {
            if self.limits[*index as usize] != limits {
                return Err(format!(
                    "{name} is declared with different tickets or range"
                ));
            }
            *index
        } else {
            let index = u32::try_from(self.names.len()).map_err(|_| "POI slots exhausted")?;
            self.names.push(name.into());
            self.limits.push(limits);
            self.by_name.insert(name.into(), index);
            index
        };
        let identity = PoiIdentity::Custom(index);
        // ORDER-FREE: caller's sequence, not a hash collection
        for state in poi.states {
            if let Some(old) = self.classify(&state)
                && old != identity
            {
                return Err(format!(
                    "{} already belongs to {}",
                    state.name,
                    self.name(old).unwrap_or("unknown POI")
                ));
            }
            self.states.insert(state, identity);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(name: &str, max_tickets: i32, valid_range: i32) -> CustomPoi {
        CustomPoi {
            name: name.into(),
            states: vec![BlockState {
                name: name.into(),
                properties: Default::default(),
            }],
            max_tickets,
            valid_range,
        }
    }

    #[test]
    fn a_custom_type_keeps_its_tickets_and_range() {
        let snapshot =
            PoiSnapshot::prepare(vec![site("test:z", 3, 2), site("other:a", 1, 5)]).unwrap();
        let [a, z] = ["other:a", "test:z"].map(|name| snapshot.resolve(name).unwrap());
        assert_eq!((snapshot.max_tickets(a), snapshot.valid_range(a)), (1, 5));
        assert_eq!((snapshot.max_tickets(z), snapshot.valid_range(z)), (3, 2));
        let bell = PoiType::Meeting.into();
        assert_eq!(
            (snapshot.max_tickets(bell), snapshot.valid_range(bell)),
            (32, 6)
        );
        assert!(PoiSnapshot::prepare(vec![site("test:z", 3, 2), site("test:z", 1, 2)]).is_err());
        assert!(PoiSnapshot::prepare(vec![site("test:z", 3, 2), site("test:z", 3, 2)]).is_ok());
    }

    #[test]
    fn custom_poi_slots_are_canonical() {
        for names in [["test:z", "other:a"], ["other:a", "test:z"]] {
            let snapshot =
                PoiSnapshot::prepare(names.into_iter().map(|name| site(name, 1, 1)).collect())
                    .unwrap();
            assert_eq!(snapshot.resolve("other:a"), Some(PoiIdentity::Custom(0)));
            assert_eq!(snapshot.resolve("test:z"), Some(PoiIdentity::Custom(1)));
            assert_eq!(
                snapshot.custom(&BlockState {
                    name: "test:z".into(),
                    properties: Default::default()
                }),
                Some(PoiIdentity::Custom(1))
            );
        }
    }
}
