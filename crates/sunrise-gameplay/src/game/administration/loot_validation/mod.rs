//! Vanilla 26.4 data-pack loot context and command-consumer validation
//! (`ValidationContext`, `Validatable`, `LootContextParamSets`, `ValidationWrapper`).
//!
//! Distinguishes warnings (`AlwaysFalseWarning`, `AlwaysTrueWarning`, `MinBoundsProblem`)
//! from errors (`ParametersNotProvidedProblem`, `RecursiveElementReferenceProblem`,
//! `RecursiveTagReferenceProblem`):
//! - Warning-only entries still load and pass command validation.
//! - Guarded clauses (`condition` on modifiers, pools, entries, dispatcher cases) skip
//!   validating their body when the condition is statically `false` in the consumer's
//!   [`ContextKeySet`].
//! - Recursive element ID and `#tag` references are always reported as errors.

mod constant;
mod context;
mod params;
mod report;
#[cfg(test)]
mod tests;
mod validator;

pub use context::{ContextKey, ContextKeyBits, ContextKeySet};
pub use report::{Severity, ValidationProblem, ValidationReport};

use serde_json::Value;
use std::collections::BTreeMap;
use sunrise_core::fast_hash::FxHashSet;
use sunrise_level::datapack::DataStore;
use sunrise_world::loot::{LootData, RegistryTags};
use validator::Validator;

type LootEntries = BTreeMap<String, Value>; // LOOKUP

/// Lookup surface for named predicates, item modifiers, and their bound tags.
pub struct LootCatalog<'a> {
    pub predicates: &'a LootEntries,
    pub item_modifiers: &'a LootEntries,
    /// `None` before the world's tables bind their tags: a tag's terms are then unknown.
    pub predicate_tags: Option<&'a RegistryTags>,
    pub item_modifier_tags: Option<&'a RegistryTags>,
}

impl<'a> LootCatalog<'a> {
    /// The loaded entries of `store` with the tags `loot` bound over them.
    pub fn new(store: &'a DataStore, loot: Option<&'a LootData>) -> Self {
        let tags = |registry| loot.and_then(|loot| loot.registry_tags(registry));
        Self {
            predicates: &store.predicates,
            item_modifiers: &store.item_modifiers,
            predicate_tags: tags("predicate"),
            item_modifier_tags: tags("item_modifier"),
        }
    }
}

/// The loaded entries a command already validated (`ValidationWrapper.isValidated`). Dropped with
/// the store they were loaded into; a refused or inline entry is validated on each use.
#[derive(Default)]
pub struct CommandValidation {
    predicates: FxHashSet<String>,     // LOOKUP
    item_modifiers: FxHashSet<String>, // LOOKUP
}

impl CommandValidation {
    /// Whether a command may test this predicate.
    pub fn predicate(
        &mut self,
        catalog: &LootCatalog<'_>,
        root_id: Option<&str>,
        value: &Value,
    ) -> bool {
        admit(&mut self.predicates, root_id, || {
            validate_predicate(catalog, root_id, value, ContextKeySet::COMMAND_PREDICATE)
        })
    }

    /// Whether a command may run this item modifier.
    pub fn item_modifier(
        &mut self,
        catalog: &LootCatalog<'_>,
        root_id: Option<&str>,
        value: &Value,
    ) -> bool {
        admit(&mut self.item_modifiers, root_id, || {
            validate_item_modifier(catalog, root_id, value, ContextKeySet::COMMAND_MODIFIER)
        })
    }
}

fn admit(
    validated: &mut FxHashSet<String>, // LOOKUP
    root_id: Option<&str>,
    validate: impl FnOnce() -> ValidationReport,
) -> bool {
    if root_id.is_some_and(|id| validated.contains(id)) {
        return true;
    }
    let report = validate();
    if report.has_errors() {
        let errors: Vec<String> = report
            .errors()
            .map(|error| format!("{}: {}", error.path, error.message))
            .collect();
        log::warn!(
            "Sunrise: failed to validate {}: {}",
            root_id.unwrap_or("<inline>"),
            errors.join("; ")
        );
        return false;
    }
    if let Some(id) = root_id {
        validated.insert(id.to_owned());
    }
    true
}

fn normalize_id(id: &str) -> String {
    if id.contains(':') {
        id.to_owned()
    } else {
        format!("minecraft:{id}")
    }
}

fn condition_type(obj: &serde_json::Map<String, Value>) -> Option<String> {
    obj.get("type")
        .or_else(|| obj.get("condition"))
        .and_then(Value::as_str)
        .map(normalize_id)
}

fn modifier_type(obj: &serde_json::Map<String, Value>) -> Option<String> {
    obj.get("function")
        .or_else(|| obj.get("type"))
        .and_then(Value::as_str)
        .map(normalize_id)
}

/// Validates a predicate (inline or named) in the given [`ContextKeySet`].
pub fn validate_predicate(
    catalog: &LootCatalog<'_>,
    root_id: Option<&str>,
    value: &Value,
    context_set: ContextKeySet,
) -> ValidationReport {
    let mut v = Validator::new(catalog, context_set);
    let path = root_id.unwrap_or("<inline>");
    if let Some(id) = root_id {
        if v.enter_element("minecraft:predicate", id, path) {
            v.validate_condition_holder(value, path, true);
            v.leave_element("minecraft:predicate", id);
        }
    } else {
        v.validate_condition_holder(value, path, true);
    }
    v.report
}

/// Validates an item modifier (inline or named) in the given [`ContextKeySet`].
pub fn validate_item_modifier(
    catalog: &LootCatalog<'_>,
    root_id: Option<&str>,
    value: &Value,
    context_set: ContextKeySet,
) -> ValidationReport {
    let mut v = Validator::new(catalog, context_set);
    let path = root_id.unwrap_or("<inline>");
    if let Some(id) = root_id {
        if v.enter_element("minecraft:item_modifier", id, path) {
            v.validate_modifier_value(value, path);
            v.leave_element("minecraft:item_modifier", id);
        }
    } else {
        v.validate_modifier_value(value, path);
    }
    v.report
}

/// Each refused entry's errors by id.
type InvalidEntries = BTreeMap<String, Vec<String>>; // LOOKUP

/// Validates all named predicates and item modifiers in a pack catalog under `ALL_PARAMS`,
/// returning per-entry reports. Warning-only entries are kept; entries with errors are
/// reported in `invalid_predicates` / `invalid_modifiers`.
#[derive(Clone, Debug, Default)]
pub struct PackValidationSummary {
    pub warnings: Vec<(String, String)>,
    pub invalid_predicates: InvalidEntries,
    pub invalid_modifiers: InvalidEntries,
}

pub fn validate_pack_catalog(catalog: &LootCatalog<'_>) -> PackValidationSummary {
    let mut summary = PackValidationSummary::default();

    // ORDER-FREE: each entry is judged alone; only the log lines follow the ids.
    for (id, value) in catalog.predicates {
        let report = validate_predicate(catalog, Some(id), value, ContextKeySet::ALL_PARAMS);
        for w in report.warnings() {
            summary
                .warnings
                .push((id.clone(), format!("{}: {}", w.path, w.message)));
        }
        if report.has_errors() {
            summary.invalid_predicates.insert(
                id.clone(),
                report
                    .errors()
                    .map(|e| format!("{}: {}", e.path, e.message))
                    .collect(),
            );
        }
    }

    // ORDER-FREE: each entry is judged alone; only the log lines follow the ids.
    for (id, value) in catalog.item_modifiers {
        let report = validate_item_modifier(catalog, Some(id), value, ContextKeySet::ALL_PARAMS);
        for w in report.warnings() {
            summary
                .warnings
                .push((id.clone(), format!("{}: {}", w.path, w.message)));
        }
        if report.has_errors() {
            summary.invalid_modifiers.insert(
                id.clone(),
                report
                    .errors()
                    .map(|e| format!("{}: {}", e.path, e.message))
                    .collect(),
            );
        }
    }

    summary
}
