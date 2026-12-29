//! What a condition always answers in a context, whatever the parameters hold.
use super::{
    condition_type,
    context::{ContextKey, ContextKeyBits},
    normalize_id,
    params::condition_required_params,
    validator::{Validator, VisitedRef, VisitedRefs},
};
use serde_json::Value;

impl Validator<'_> {
    /// `LootItemCondition.constantValue`: `None` where the answer depends on the parameters.
    pub(super) fn constant_condition_value(
        &self,
        value: &Value,
        visited: &mut VisitedRefs,
    ) -> Option<bool> {
        let obj = match value {
            Value::String(id) if !id.starts_with('#') => {
                return self.constant_predicate_id(id, visited);
            }
            Value::String(_) | Value::Array(_) => {
                return self.constant_terms(value, false, visited);
            }
            Value::Object(obj) => obj,
            _ => return None,
        };
        let kind = condition_type(obj)?;
        match kind.as_str() {
            "minecraft:reference" => {
                let name = obj.get("name").and_then(Value::as_str)?;
                self.constant_predicate_id(name, visited)
            }
            "minecraft:inverted" => self
                .constant_condition_value(obj.get("term")?, visited)
                .map(|answer| !answer),
            "minecraft:all_of" => self.constant_terms(obj.get("terms")?, false, visited),
            "minecraft:any_of" => self.constant_terms(obj.get("terms")?, true, visited),
            "minecraft:survives_explosion" => {
                let radius = ContextKeyBits::of(&[ContextKey::ExplosionRadius]);
                (!self.context_set.allowed.contains_all(radius)).then_some(true)
            }
            _ => {
                let required = condition_required_params(&kind, obj);
                (!self.context_set.allowed.contains_all(required)).then_some(false)
            }
        }
    }

    fn constant_predicate_id(&self, raw_id: &str, visited: &mut VisitedRefs) -> Option<bool> {
        let id = normalize_id(raw_id);
        let key = VisitedRef::Element("minecraft:predicate", id.clone());
        if !visited.insert(key.clone()) {
            return None;
        }
        let answer = self
            .catalog
            .predicates
            .get(&id)
            .and_then(|value| self.constant_condition_value(value, visited));
        visited.remove(&key);
        answer
    }

    /// A term answering `decides` decides the whole set; an unresolved tag's terms are unknown.
    fn constant_terms(
        &self,
        terms: &Value,
        decides: bool,
        visited: &mut VisitedRefs,
    ) -> Option<bool> {
        match terms {
            Value::Array(items) => combine(
                items
                    .iter()
                    .map(|item| self.constant_condition_value(item, visited)),
                decides,
            ),
            Value::String(name) if name.starts_with('#') => {
                self.constant_tag(&name[1..], decides, visited)
            }
            single => self.constant_condition_value(single, visited),
        }
    }

    fn constant_tag(
        &self,
        raw_tag: &str,
        decides: bool,
        visited: &mut VisitedRefs,
    ) -> Option<bool> {
        let tag = normalize_id(raw_tag);
        let members = self.catalog.predicate_tags?.get(&tag)?;
        let key = VisitedRef::Tag("minecraft:predicate", tag);
        if !visited.insert(key.clone()) {
            return None;
        }
        let answer = combine(
            members.iter().map(|member| match member.strip_prefix('#') {
                Some(nested) => self.constant_tag(nested, decides, visited),
                None => self.constant_predicate_id(member, visited),
            }),
            decides,
        );
        visited.remove(&key);
        answer
    }
}

fn combine(answers: impl Iterator<Item = Option<bool>>, decides: bool) -> Option<bool> {
    let mut unknown = false;
    for answer in answers {
        match answer {
            Some(answer) if answer == decides => return Some(decides),
            Some(_) => {}
            None => unknown = true,
        }
    }
    (!unknown).then_some(!decides)
}
