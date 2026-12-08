//! K-P1 entry 5: enchantment value effects and menu selection over the bound loot tree.
#![deny(clippy::wildcard_enum_match_arm)]
use crate::loot::access::{LootCx, LootError, LootItems};
use crate::loot::bind::LootGeneration;
use crate::loot::conditions::test_condition;
use crate::loot::kinds::EnchantmentTarget;
use crate::loot::providers::{eval_level_value, eval_value_effect, level_calc, run_value_effect};
use crate::loot::roll_random::RollRandom;
use crate::loot::tree::{ConditionId, EnchantmentValueComponent, LevelValueId, ValueEffectId};
use crate::loot::visit::VisitStack;
use std::sync::Arc;
use sunrise_core::jmath;

/// `LevelBasedValue.calculate` through the provider engine.
pub fn level_value<I: LootItems>(
    gen_: &LootGeneration,
    id: LevelValueId,
    level: i32,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
) -> Result<f32, LootError> {
    eval_level_value(gen_, id, level, cx, visit)
}

/// A JSON `LevelBasedValue` bound once, for repeated `calculate`; one that does not bind reads as 0.
#[derive(Clone)]
pub struct BoundJsonLevelValue(JsonLevelValue);

#[derive(Clone)]
enum JsonLevelValue {
    Constant(f32),
    Bound(Arc<(LootGeneration, LevelValueId)>),
    Unbound,
}

impl BoundJsonLevelValue {
    /// Binds `value` alone, logging a value that does not bind.
    pub fn bind(value: &serde_json::Value) -> Self {
        if let Some(constant) = value.as_f64() {
            return Self(JsonLevelValue::Constant(constant as f32));
        }
        match LootGeneration::bind_level_value(value, &crate::loot::EmptySources, "level_value") {
            Ok(bound) => Self(JsonLevelValue::Bound(Arc::new(bound))),
            Err(error) => {
                log::warn!("level based value does not bind: {error}");
                Self(JsonLevelValue::Unbound)
            }
        }
    }

    /// `LevelBasedValue.calculate`.
    pub fn calculate(&self, level: u32) -> f32 {
        match &self.0 {
            JsonLevelValue::Constant(constant) => *constant,
            JsonLevelValue::Bound(bound) => {
                let level = i32::try_from(level).unwrap_or(i32::MAX);
                level_calc(&bound.0, bound.1, level).unwrap_or_else(|error| {
                    log::warn!("level based value refused: {error}");
                    0.0
                })
            }
            JsonLevelValue::Unbound => 0.0,
        }
    }
}

/// `LevelBasedValue.calculate` of a JSON value bound alone; a value that does not bind reads as 0.
pub fn eval_json_level_value(v: &serde_json::Value, level: u32) -> f32 {
    BoundJsonLevelValue::bind(v).calculate(level)
}

/// A JSON enchantment value effect bound once, for repeated `process`; one that does not bind leaves the value.
#[derive(Clone)]
pub struct BoundJsonValueEffect(Option<Arc<(LootGeneration, ValueEffectId)>>);

impl BoundJsonValueEffect {
    /// Binds `effect` alone, logging an effect that does not bind.
    pub fn bind(effect: &serde_json::Value) -> Self {
        match LootGeneration::bind_value_effect(effect, &crate::loot::EmptySources, "effect") {
            Ok(bound) => Self(Some(Arc::new(bound))),
            Err(error) => {
                log::warn!("enchantment value effect does not bind: {error}");
                Self(None)
            }
        }
    }

    /// `EnchantmentValueEffect.process`.
    pub fn process(&self, level: u32, random: &mut dyn RollRandom, value: f32) -> f32 {
        let Some(bound) = &self.0 else { return value };
        let level = i32::try_from(level).unwrap_or(i32::MAX);
        run_value_effect(&bound.0, bound.1, level, value, random).unwrap_or_else(|error| {
            log::warn!("enchantment value effect refused: {error}");
            value
        })
    }
}

/// `EnchantmentValueEffect.process` of a JSON effect bound alone; an effect that does not bind leaves `value`.
pub fn eval_json_value_effect(
    effect: &serde_json::Value,
    level: u32,
    random: &mut dyn RollRandom,
    value: f32,
) -> f32 {
    BoundJsonValueEffect::bind(effect).process(level, random, value)
}

fn requirements_hold<I: LootItems>(
    gen_: &LootGeneration,
    requirements: Option<ConditionId>,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
) -> Result<bool, LootError> {
    match requirements {
        None => Ok(true),
        Some(id) => test_condition(gen_, id, cx, visit),
    }
}

/// Runs one effect on `effect_stream` when given, then puts the context's own stream back even on error.
fn apply_effect<'s, I: LootItems>(
    gen_: &LootGeneration,
    effect: ValueEffectId,
    level: i32,
    value: f32,
    cx: &mut LootCx<'_, 's, I>,
    effect_stream: &mut Option<&'s mut dyn RollRandom>,
    visit: &mut VisitStack,
) -> Result<f32, LootError> {
    let Some(stream) = effect_stream.as_mut() else {
        return eval_value_effect(gen_, effect, level, value, cx, visit);
    };
    std::mem::swap(&mut cx.stream, stream);
    let result = eval_value_effect(gen_, effect, level, value, cx, visit);
    std::mem::swap(&mut cx.stream, stream);
    result
}

/// One value component in vanilla order: each entry's requirements on `cx.stream`, then its effect on `effect_stream` (default `cx.stream`); `enchanted` selects `Targeted` entries.
pub fn process<'s, I: LootItems>(
    gen_: &LootGeneration,
    component: &EnchantmentValueComponent,
    enchanted: EnchantmentTarget,
    level: i32,
    mut value: f32,
    cx: &mut LootCx<'_, 's, I>,
    mut effect_stream: Option<&'s mut dyn RollRandom>,
    visit: &mut VisitStack,
) -> Result<f32, LootError> {
    match component {
        EnchantmentValueComponent::Conditional(entries) => {
            for entry in entries.iter() {
                if requirements_hold(gen_, entry.requirements, cx, visit)? {
                    value = apply_effect(
                        gen_,
                        entry.effect,
                        level,
                        value,
                        cx,
                        &mut effect_stream,
                        visit,
                    )?;
                }
            }
        }
        EnchantmentValueComponent::Targeted(entries) => {
            for entry in entries.iter().filter(|entry| entry.enchanted == enchanted) {
                if requirements_hold(gen_, entry.requirements, cx, visit)? {
                    value = apply_effect(
                        gen_,
                        entry.effect,
                        level,
                        value,
                        cx,
                        &mut effect_stream,
                        visit,
                    )?;
                }
            }
        }
        EnchantmentValueComponent::Direct(effect) => {
            value = apply_effect(gen_, *effect, level, value, cx, &mut effect_stream, visit)?;
        }
    }
    Ok(value)
}

/// `WeightedRandom.getRandomItem`: the index picked, `None` for a zero total (no draw); a total above `i32::MAX` is `LootError::Weight`.
pub fn weighted_pick(
    random: &mut dyn RollRandom,
    weights: &[u32],
) -> Result<Option<usize>, LootError> {
    let total: i64 = weights.iter().map(|&weight| i64::from(weight)).sum();
    if total > i64::from(i32::MAX) {
        return Err(LootError::Weight { total });
    }
    if total == 0 {
        return Ok(None);
    }
    let mut index = i64::from(random.next_int_bound(total as i32)?);
    for (at, &weight) in weights.iter().enumerate() {
        index -= i64::from(weight);
        if index < 0 {
            return Ok(Some(at));
        }
    }
    Ok(None)
}

fn pick_weighted<T: Clone>(
    random: &mut dyn RollRandom,
    candidates: &[(T, u32)],
) -> Result<Option<T>, LootError> {
    let weights: Vec<u32> = candidates.iter().map(|(_, weight)| *weight).collect();
    Ok(weighted_pick(random, &weights)?.map(|at| candidates[at].0.clone()))
}

/// `EnchantmentHelper.selectEnchantment`: `available(cost)` lists the weighted picks at the final cost, `compatible(last, next)` filters after each pick.
pub fn select_enchantment<T: Clone>(
    random: &mut dyn RollRandom,
    cost: i32,
    enchantable: i32,
    available: impl FnOnce(i32) -> Vec<(T, u32)>,
    compatible: impl Fn(&T, &T) -> bool,
) -> Result<Vec<T>, LootError> {
    let mut results = Vec::new();
    if enchantable <= 0 {
        return Ok(results);
    }
    let bound = enchantable / 4 + 1;
    let first = random.next_int_bound(bound)?;
    let second = random.next_int_bound(bound)?;
    let mut cost = cost
        .wrapping_add(1)
        .wrapping_add(first)
        .wrapping_add(second);
    let span = (random.next_float() + random.next_float() - 1.0) * 0.15;
    cost = jmath::round_f32(cost as f32 + cost as f32 * span).max(1);
    let mut candidates = available(cost);
    if candidates.is_empty() {
        return Ok(results);
    }
    if let Some(pick) = pick_weighted(random, &candidates)? {
        results.push(pick);
    }
    while random.next_int_bound(50)? <= cost {
        if let Some(last) = results.last() {
            candidates.retain(|(candidate, _)| compatible(last, candidate));
        }
        if candidates.is_empty() {
            break;
        }
        if let Some(pick) = pick_weighted(random, &candidates)? {
            results.push(pick);
        }
        cost /= 2;
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::weighted_pick;
    use crate::loot::access::LootError;
    use sunrise_core::random::{LegacyRandom, RandomSource};

    #[test]
    fn weighted_pick_draws_one_bounded_int_and_refuses_oversized_totals() {
        for weights in [[0, 0, 0], [1, 2, 3], [7, 0, 11]] {
            let total: i32 = weights.iter().sum::<u32>() as i32;
            for seed in 0..64 {
                let mut expected = LegacyRandom::new(seed);
                let pick = (total != 0).then(|| {
                    let mut at = i64::from(expected.next_int_bound(total).unwrap());
                    weights
                        .iter()
                        .position(|&w| {
                            at -= i64::from(w);
                            at < 0
                        })
                        .unwrap()
                });
                let mut random = LegacyRandom::new(seed);
                assert_eq!(weighted_pick(&mut random, &weights), Ok(pick));
                assert_eq!(random.next_long(), expected.next_long());
            }
        }
        for weights in [[i32::MAX as u32; 3], [u32::MAX; 3]] {
            let total: i64 = weights.iter().map(|&w| i64::from(w)).sum();
            let mut random = LegacyRandom::new(0);
            assert_eq!(
                weighted_pick(&mut random, &weights),
                Err(LootError::Weight { total })
            );
            assert_eq!(random.next_long(), LegacyRandom::new(0).next_long());
        }
        assert_eq!(weighted_pick(&mut LegacyRandom::new(0), &[]), Ok(None));
    }
}
