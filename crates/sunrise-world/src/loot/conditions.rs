//! Loot conditions: one exhaustive match over the bound condition bodies, drawing in vanilla order.
#![deny(clippy::wildcard_enum_match_arm)]
use super::access::{LootCx, LootEntityFacts, LootError, LootFacts, LootItems, LootParam};
use super::bind::LootGeneration;
use super::eval::unsupported;
use super::kinds::EntityTarget;
use super::providers::{eval_float, eval_int};
use super::schema::ConditionBody;
use super::tree::{ConditionId, FloatRange, IntRange};
use super::visit::VisitStack;
use sunrise_core::identifier::Identifier;

/// Tests one bound predicate; a predicate already on the visit stack is false.
pub fn test_condition<I: LootItems>(
    gen_: &LootGeneration,
    id: ConditionId,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
) -> Result<bool, LootError> {
    if !visit.enter_predicate(id) {
        return Ok(false);
    }
    let held = evaluate(gen_, &gen_.condition(id).body, cx, visit);
    visit.exit_predicate(id);
    held
}

/// Every id holds, in order, stopping at the first that does not; an empty list holds.
pub fn test_all<I: LootItems>(
    gen_: &LootGeneration,
    ids: &[ConditionId],
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
) -> Result<bool, LootError> {
    for &id in ids {
        if !test_condition(gen_, id, cx, visit)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// An absent condition holds.
pub(super) fn test_optional<I: LootItems>(
    gen_: &LootGeneration,
    id: Option<ConditionId>,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
) -> Result<bool, LootError> {
    match id {
        None => Ok(true),
        Some(id) => test_condition(gen_, id, cx, visit),
    }
}

fn evaluate<I: LootItems>(
    gen_: &LootGeneration,
    body: &ConditionBody,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
) -> Result<bool, LootError> {
    match body {
        ConditionBody::Inverted { term } => Ok(!test_condition(gen_, *term, cx, visit)?),
        ConditionBody::AnyOf { terms } => {
            for &term in terms.iter() {
                if test_condition(gen_, term, cx, visit)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        ConditionBody::AllOf { terms } => test_all(gen_, terms, cx, visit),
        ConditionBody::RandomChance { chance } => {
            let chance = eval_float(gen_, *chance, cx, visit)?;
            Ok(cx.stream.next_float() < chance)
        }
        ConditionBody::RandomChanceWithEnchantedBonus {
            unenchanted_chance,
            enchantment,
            ..
        } => {
            if cx.ops.facts.attacker.is_some() {
                return Err(unsupported(&format!(
                    "random_chance_with_enchanted_bonus on {enchantment}: the attacker's enchantment level"
                )));
            }
            Ok(cx.stream.next_float() < *unenchanted_chance)
        }
        ConditionBody::EntityProperties { predicate, .. } => match predicate {
            None => Ok(true),
            Some(_) => Err(unsupported("entity_properties with a predicate")),
        },
        ConditionBody::KilledByPlayer => Ok(cx.ops.facts.set.contains(LootParam::LastDamagePlayer)),
        ConditionBody::EntityScores { scores, entity } => {
            let facts = cx.ops.facts;
            let Some(target) = target_facts(facts, *entity)? else {
                return Ok(false);
            };
            for (objective, range) in scores.iter() {
                let Some(score) = target.lazy.score(objective) else {
                    return Ok(false);
                };
                if !int_range_holds(gen_, range, cx, visit, |_, _| Ok(score))? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        ConditionBody::MatchBlock { .. } => Err(unsupported("match_block")),
        ConditionBody::MatchTool { predicate } => match (cx.ops.facts.tool, predicate) {
            (None, _) => Ok(false),
            (Some(_), None) => Ok(true),
            (Some(_), Some(_)) => Err(unsupported("match_tool with a predicate")),
        },
        ConditionBody::TableBonus {
            enchantment,
            chances,
        } => {
            let level = match cx.ops.facts.tool {
                Some(tool) => (0..)
                    .map_while(|index| tool.enchantment_at(index))
                    .find(|(id, _)| *id == enchantment.as_str())
                    .map_or(0, |(_, level)| level),
                None => 0,
            };
            let chance = usize::try_from(level)
                .ok()
                .and_then(|level| chances.get(level.min(chances.len().wrapping_sub(1))))
                .copied()
                .ok_or_else(|| {
                    LootError::Effect(format!(
                        "table_bonus for {enchantment} has no chance at level {level}"
                    ))
                })?;
            Ok(cx.stream.next_float() < chance)
        }
        ConditionBody::SurvivesExplosion => match cx.ops.facts.explosion_radius {
            Some(radius) => Ok(cx.stream.next_float() <= 1.0_f32 / radius),
            None => Ok(true),
        },
        ConditionBody::DamageSourceProperties { predicate } => {
            let facts = cx.ops.facts;
            match (facts.origin, facts.damage, predicate) {
                (None, _, _) | (_, None, _) => Ok(false),
                (Some(_), Some(_), None) => Ok(true),
                (Some(_), Some(_), Some(_)) => {
                    Err(unsupported("damage_source_properties with a predicate"))
                }
            }
        }
        ConditionBody::LocationCheck { predicate, .. } => match (cx.ops.facts.origin, predicate) {
            (None, _) => Ok(false),
            (Some(_), None) => Ok(true),
            (Some(_), Some(_)) => Err(unsupported("location_check with a predicate")),
        },
        ConditionBody::WeatherCheck {
            raining,
            thundering,
        } => {
            let weather = cx.ops.reads.weather();
            Ok(!raining.is_some_and(|want| want != weather.raining)
                && thundering.is_none_or(|want| want == weather.thundering))
        }
        ConditionBody::TimeCheck {
            clock,
            period,
            value,
        } => {
            let Some(total) = cx.ops.reads.clocks().total_by_name(clock.as_str()) else {
                return Ok(false);
            };
            let time = clock_time(clock, total, *period)?;
            int_range_holds(gen_, value, cx, visit, |_, _| Ok(time as i32))
        }
        ConditionBody::IntValueCheck { value, test } => {
            int_range_holds(gen_, test, cx, visit, |cx, visit| {
                eval_int(gen_, *value, cx, visit)
            })
        }
        ConditionBody::FloatValueCheck { value, test } => {
            float_range_holds(gen_, test, cx, visit, |cx, visit| {
                eval_float(gen_, *value, cx, visit)
            })
        }
        ConditionBody::EnchantmentActiveCheck { .. } => Err(unsupported(
            "enchantment_active_check: LootFacts carries no enchantment_active parameter",
        )),
        ConditionBody::EnvironmentAttributeCheck { attribute, .. } => Err(unsupported(&format!(
            "environment_attribute_check on {attribute}: no attribute id resolver"
        ))),
        ConditionBody::Registered(rule) => Err(LootError::Registered(format!(
            "condition {} at {}: callbacks still take the legacy LootContext",
            rule.kind, rule.location
        ))),
    }
}

fn clock_time(clock: &Identifier, total: i64, period: Option<i64>) -> Result<i64, LootError> {
    match period {
        None => Ok(total),
        Some(period) => total
            .checked_rem(period)
            .ok_or_else(|| LootError::Effect(format!("time_check on {clock} has period {period}"))),
    }
}

fn target_facts<'a>(
    facts: &LootFacts<'a>,
    target: EntityTarget,
) -> Result<Option<LootEntityFacts<'a>>, LootError> {
    match target {
        EntityTarget::This => Ok(facts.this),
        EntityTarget::Attacker => Ok(facts.attacker),
        EntityTarget::DirectAttacker => Ok(facts.direct_attacker),
        EntityTarget::AttackingPlayer => Ok(facts.last_damage_player),
        EntityTarget::TargetEntity => Err(unsupported("the target_entity loot parameter")),
        EntityTarget::InteractingEntity => {
            Err(unsupported("the interacting_entity loot parameter"))
        }
    }
}

/// `IntRangePredicate.test`: a bare line holds without reading the input; a point reads input, then bound.
fn int_range_holds<I: LootItems>(
    gen_: &LootGeneration,
    range: &IntRange,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
    input: impl FnOnce(&mut LootCx<'_, '_, I>, &mut VisitStack) -> Result<i32, LootError>,
) -> Result<bool, LootError> {
    match *range {
        IntRange::Point(point) => {
            let input = input(cx, visit)?;
            Ok(eval_int(gen_, point, cx, visit)? == input)
        }
        IntRange::Line {
            min: None,
            max: None,
        } => Ok(true),
        IntRange::Line { min, max } => {
            let input = input(cx, visit)?;
            if let Some(min) = min
                && input < eval_int(gen_, min, cx, visit)?
            {
                return Ok(false);
            }
            if let Some(max) = max
                && input > eval_int(gen_, max, cx, visit)?
            {
                return Ok(false);
            }
            Ok(true)
        }
    }
}

/// `FloatRangePredicate.test`, with the same evaluation order as the int form.
fn float_range_holds<I: LootItems>(
    gen_: &LootGeneration,
    range: &FloatRange,
    cx: &mut LootCx<'_, '_, I>,
    visit: &mut VisitStack,
    input: impl FnOnce(&mut LootCx<'_, '_, I>, &mut VisitStack) -> Result<f32, LootError>,
) -> Result<bool, LootError> {
    match *range {
        FloatRange::Point(point) => {
            let input = input(cx, visit)?;
            Ok(eval_float(gen_, point, cx, visit)? == input)
        }
        FloatRange::Line {
            min: None,
            max: None,
        } => Ok(true),
        FloatRange::Line { min, max } => {
            let input = input(cx, visit)?;
            if let Some(min) = min
                && input < eval_float(gen_, min, cx, visit)?
            {
                return Ok(false);
            }
            if let Some(max) = max
                && input > eval_float(gen_, max, cx, visit)?
            {
                return Ok(false);
            }
            Ok(true)
        }
    }
}
