//! The walk over conditions and modifiers, with recursion through ids and tags reported.
use super::{
    LootCatalog, condition_type,
    context::{ContextKey, ContextKeyBits, ContextKeySet},
    modifier_type, normalize_id,
    params::modifier_required_params,
    report::{Severity, ValidationReport},
};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum VisitedRef {
    Element(&'static str, String),
    Tag(&'static str, String),
}

pub(super) type VisitedRefs = BTreeSet<VisitedRef>; // LOOKUP

pub(super) struct Validator<'a> {
    pub(super) catalog: &'a LootCatalog<'a>,
    pub(super) context_set: ContextKeySet,
    visited: VisitedRefs,
    pub(super) report: ValidationReport,
}

impl<'a> Validator<'a> {
    pub(super) fn new(catalog: &'a LootCatalog<'a>, context_set: ContextKeySet) -> Self {
        Self {
            catalog,
            context_set,
            visited: VisitedRefs::new(),
            report: ValidationReport::default(),
        }
    }

    pub(super) fn enter_element(&mut self, registry: &'static str, id: &str, path: &str) -> bool {
        let key = VisitedRef::Element(registry, normalize_id(id));
        if self.visited.contains(&key) {
            self.report.report(
                Severity::Error,
                path,
                format!(
                    "{} of type {registry} is recursively called",
                    normalize_id(id)
                ),
            );
            return false;
        }
        self.visited.insert(key);
        true
    }

    pub(super) fn leave_element(&mut self, registry: &'static str, id: &str) {
        self.visited
            .remove(&VisitedRef::Element(registry, normalize_id(id)));
    }

    fn enter_tag(&mut self, registry: &'static str, tag: &str, path: &str) -> bool {
        let key = VisitedRef::Tag(registry, normalize_id(tag));
        if self.visited.contains(&key) {
            self.report.report(
                Severity::Error,
                path,
                format!(
                    "#{} of type {registry} is recursively called",
                    normalize_id(tag)
                ),
            );
            return false;
        }
        self.visited.insert(key);
        true
    }

    fn leave_tag(&mut self, registry: &'static str, tag: &str) {
        self.visited
            .remove(&VisitedRef::Tag(registry, normalize_id(tag)));
    }

    fn check_required_params(&mut self, required: ContextKeyBits, path: &str) {
        let missing = required.difference(self.context_set.allowed);
        if !missing.is_empty() {
            let names: Vec<&str> = missing.keys().into_iter().map(ContextKey::id).collect();
            self.report.report(
                Severity::Error,
                path,
                format!(
                    "Parameters [{}] are not provided in this context",
                    names.join(", ")
                ),
            );
        }
    }

    pub(super) fn validate_condition_holder(
        &mut self,
        value: &Value,
        path: &str,
        check_constant: bool,
    ) -> bool {
        self.validate_condition_value(value, path);
        if check_constant {
            let mut const_visited = VisitedRefs::new();
            let constant = self.constant_condition_value(value, &mut const_visited);
            if constant == Some(false) {
                self.report.report(
                    Severity::Warning,
                    path,
                    format!(
                        "Condition is always false in context {}",
                        self.context_set.name
                    ),
                );
                return false;
            }
            if constant == Some(true) {
                self.report.report(
                    Severity::Warning,
                    path,
                    format!(
                        "Condition is always true in context {}",
                        self.context_set.name
                    ),
                );
            }
        }
        true
    }

    fn validate_condition_value(&mut self, value: &Value, path: &str) {
        match value {
            Value::String(s) => {
                if let Some(tag) = s.strip_prefix('#') {
                    self.validate_predicate_tag(tag, path);
                } else {
                    self.validate_predicate_id(s, path);
                }
            }
            Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    self.validate_condition_value(item, &format!("{path}[{i}]"));
                }
            }
            Value::Object(obj) => {
                let kind = condition_type(obj);
                match kind.as_deref() {
                    Some("minecraft:reference") => {
                        if let Some(name) = obj.get("name").and_then(Value::as_str) {
                            self.validate_predicate_id(name, &format!("{path}.name"));
                        }
                    }
                    Some("minecraft:inverted") => {
                        if let Some(term) = obj.get("term") {
                            self.validate_condition_value(term, &format!("{path}.term"));
                        }
                    }
                    Some("minecraft:all_of" | "minecraft:any_of") => {
                        if let Some(terms) = obj.get("terms") {
                            self.validate_condition_holder_set(terms, &format!("{path}.terms"));
                        }
                    }
                    _ => {
                        // Other conditions (`ContextUser` etc.) do not report
                        // `ParametersNotProvidedProblem` as an error on `validate`;
                        // their missing params are surfaced via `constantValue` -> `AlwaysFalseWarning`.
                    }
                }
            }
            _ => {}
        }
    }

    fn validate_condition_holder_set(&mut self, value: &Value, path: &str) {
        match value {
            Value::String(s) => {
                if let Some(tag) = s.strip_prefix('#') {
                    self.validate_predicate_tag(tag, path);
                } else {
                    self.validate_predicate_id(s, path);
                }
            }
            Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    self.validate_condition_value(item, &format!("{path}[{i}]"));
                }
            }
            Value::Object(_) => self.validate_condition_value(value, path),
            _ => {}
        }
    }

    fn validate_predicate_id(&mut self, raw_id: &str, path: &str) {
        let id = normalize_id(raw_id);
        if !self.enter_element("minecraft:predicate", &id, path) {
            return;
        }
        if let Some(target) = self.catalog.predicates.get(&id) {
            self.validate_condition_value(target, path);
        }
        self.leave_element("minecraft:predicate", &id);
    }

    fn validate_predicate_tag(&mut self, raw_tag: &str, path: &str) {
        let tag = normalize_id(raw_tag);
        if !self.enter_tag("minecraft:predicate", &tag, path) {
            return;
        }
        if let Some(entries) = self.catalog.predicate_tags.and_then(|tags| tags.get(&tag)) {
            for (i, entry) in entries.iter().enumerate() {
                if let Some(nested_tag) = entry.strip_prefix('#') {
                    self.validate_predicate_tag(nested_tag, &format!("{path}[{i}]"));
                } else {
                    self.validate_predicate_id(entry, &format!("{path}[{i}]"));
                }
            }
        }
        self.leave_tag("minecraft:predicate", &tag);
    }

    pub(super) fn validate_modifier_value(&mut self, value: &Value, path: &str) {
        match value {
            Value::String(s) => {
                if let Some(tag) = s.strip_prefix('#') {
                    self.validate_modifier_tag(tag, path);
                } else {
                    self.validate_modifier_id(s, path);
                }
            }
            Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    self.validate_modifier_value(item, &format!("{path}[{i}]"));
                }
            }
            Value::Object(obj) => {
                // Guarded clause check (`LootItemConditionalFunction.validate`).
                let can_pass = if let Some(cond) = obj.get("condition") {
                    self.validate_condition_holder(cond, &format!("{path}.condition"), true)
                } else if let Some(conds) = obj.get("conditions") {
                    self.validate_condition_holder(conds, &format!("{path}.conditions"), true)
                } else {
                    true
                };
                if !can_pass {
                    return;
                }
                let Some(kind) = modifier_type(obj) else {
                    return;
                };
                match kind.as_str() {
                    "minecraft:reference" => {
                        if let Some(name) = obj.get("name").and_then(Value::as_str) {
                            self.validate_modifier_id(name, &format!("{path}.name"));
                        }
                    }
                    "minecraft:sequence" => {
                        if let Some(functions) = obj.get("functions") {
                            self.validate_modifier_holder_set(
                                functions,
                                &format!("{path}.functions"),
                            );
                        }
                    }
                    "minecraft:filtered" => {
                        if let Some(on_pass) = obj.get("on_pass") {
                            self.validate_modifier_value(on_pass, &format!("{path}.on_pass"));
                        }
                        if let Some(on_fail) = obj.get("on_fail") {
                            self.validate_modifier_value(on_fail, &format!("{path}.on_fail"));
                        }
                        if let Some(modifier) = obj.get("modifier") {
                            self.validate_modifier_value(modifier, &format!("{path}.modifier"));
                        }
                    }
                    "minecraft:modify_contents" => {
                        if let Some(modifier) = obj.get("modifier") {
                            self.validate_modifier_value(modifier, &format!("{path}.modifier"));
                        }
                    }
                    _ => {
                        let required = modifier_required_params(&kind, obj);
                        self.check_required_params(required, path);
                    }
                }
            }
            _ => {}
        }
    }

    fn validate_modifier_holder_set(&mut self, value: &Value, path: &str) {
        match value {
            Value::String(s) => {
                if let Some(tag) = s.strip_prefix('#') {
                    self.validate_modifier_tag(tag, path);
                } else {
                    self.validate_modifier_id(s, path);
                }
            }
            Value::Array(items) => {
                for (i, item) in items.iter().enumerate() {
                    self.validate_modifier_value(item, &format!("{path}[{i}]"));
                }
            }
            Value::Object(_) => self.validate_modifier_value(value, path),
            _ => {}
        }
    }

    fn validate_modifier_id(&mut self, raw_id: &str, path: &str) {
        let id = normalize_id(raw_id);
        if !self.enter_element("minecraft:item_modifier", &id, path) {
            return;
        }
        if let Some(target) = self.catalog.item_modifiers.get(&id) {
            self.validate_modifier_value(target, path);
        }
        self.leave_element("minecraft:item_modifier", &id);
    }

    fn validate_modifier_tag(&mut self, raw_tag: &str, path: &str) {
        let tag = normalize_id(raw_tag);
        if !self.enter_tag("minecraft:item_modifier", &tag, path) {
            return;
        }
        if let Some(entries) = self
            .catalog
            .item_modifier_tags
            .and_then(|tags| tags.get(&tag))
        {
            for (i, entry) in entries.iter().enumerate() {
                if let Some(nested_tag) = entry.strip_prefix('#') {
                    self.validate_modifier_tag(nested_tag, &format!("{path}[{i}]"));
                } else {
                    self.validate_modifier_id(entry, &format!("{path}[{i}]"));
                }
            }
        }
        self.leave_tag("minecraft:item_modifier", &tag);
    }
}
