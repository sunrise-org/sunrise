//! `Math.clamp` rejecting inverted or NaN bounds: the engine's clamps answer, the oracles print `range`.
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use sunrise_world::item_durability::DurabilityStorage;

struct RangeError;

/// Whether `Math.clamp` rejects these bounds.
pub fn rejects(min: f64, max: f64) -> bool {
    min.is_nan() || max.is_nan() || min.total_cmp(&max).is_gt()
}

/// Throws to [`catch_range`] where `Math.clamp` throws for these bounds.
pub fn check_range(min: f64, max: f64) {
    if rejects(min, max) {
        resume_unwind(Box::new(RangeError));
    }
}

/// What `run` returns, or None when it met bounds `Math.clamp` rejects.
pub fn catch_range<T>(run: impl FnOnce() -> T) -> Option<T> {
    match catch_unwind(AssertUnwindSafe(run)) {
        Ok(value) => Some(value),
        Err(thrown) if thrown.is::<RangeError>() => None,
        Err(thrown) => resume_unwind(thrown),
    }
}

/// The oracles' `result` field.
pub fn result_name<T, E>(result: &Option<Result<T, E>>) -> &'static str {
    match result {
        Some(Ok(_)) => "ok",
        Some(Err(_)) => "error",
        None => "range",
    }
}

/// A stack whose damage throws while its maximum is negative, as `ItemStack.getDamageValue` does.
#[derive(Clone)]
pub struct Ranged<S>(pub S);
impl<S> std::ops::Deref for Ranged<S> {
    type Target = S;
    fn deref(&self) -> &S {
        &self.0
    }
}
impl<S> std::ops::DerefMut for Ranged<S> {
    fn deref_mut(&mut self) -> &mut S {
        &mut self.0
    }
}
impl<S: DurabilityStorage> DurabilityStorage for Ranged<S> {
    type Error = S::Error;
    fn is_damageable(&self) -> bool {
        self.0.is_damageable()
    }
    fn damage(&self) -> i32 {
        check_range(0.0, self.0.max_damage().into());
        self.0.damage()
    }
    fn max_damage(&self) -> i32 {
        self.0.max_damage()
    }
    fn set_damage(&mut self, value: i32) -> Result<(), Self::Error> {
        check_range(0.0, self.0.max_damage().into());
        self.0.set_damage(value)
    }
    fn is_broken(&self) -> bool {
        if self.0.is_damageable() {
            check_range(0.0, self.0.max_damage().into());
        }
        self.0.is_broken()
    }
    fn shrink(&mut self, amount: i32) {
        self.0.shrink(amount);
    }
}

/// A damage read as `VanillaStackDamage` prints it, `reads` telling whether it reaches the clamp.
pub fn damage_text<T: ToString>(max_damage: i32, reads: bool, value: T) -> String {
    if reads && max_damage < 0 {
        "range".into()
    } else {
        value.to_string()
    }
}
