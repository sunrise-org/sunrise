//! A level field lent to one operation at a time, read only through named accessors.
use std::marker::PhantomData;
use sunrise_core::random::LevelRandom;

pub trait LoanField {
    const NAME: &'static str;
}

pub struct RandomField;
impl LoanField for RandomField {
    const NAME: &'static str = "random";
}

pub struct Lendable<T, F> {
    value: Option<T>,
    field: PhantomData<fn() -> F>,
}

impl<T, F: LoanField> Lendable<T, F> {
    pub const fn new(value: T) -> Self {
        Self {
            value: Some(value),
            field: PhantomData,
        }
    }

    pub fn is_lent(&self) -> bool {
        self.value.is_none()
    }

    #[track_caller]
    pub fn get(&self) -> &T {
        match &self.value {
            Some(value) => value,
            None => lent_access(F::NAME),
        }
    }

    #[track_caller]
    pub fn get_mut(&mut self) -> &mut T {
        match &mut self.value {
            Some(value) => value,
            None => lent_access(F::NAME),
        }
    }

    #[track_caller]
    pub fn lend(&mut self) -> T {
        match self.value.take() {
            Some(value) => value,
            None => lent_access(F::NAME),
        }
    }

    #[track_caller]
    pub fn settle(&mut self, value: T) {
        if self.value.replace(value).is_some() {
            settle_unlent(F::NAME);
        }
    }
}

#[cold]
#[inline(never)]
#[track_caller]
fn lent_access(name: &'static str) -> ! {
    panic!("level field `{name}` is lent to a loan and cannot be accessed")
}

#[cold]
#[inline(never)]
#[track_caller]
fn settle_unlent(name: &'static str) -> ! {
    panic!("level field `{name}` was settled while it was not lent")
}

/// The level's random while one operation holds it; every nested draw reborrows `random`.
pub struct RandomLoan {
    pub random: LevelRandom,
}

impl RandomLoan {
    #[track_caller]
    pub fn lend_from(field: &mut Lendable<LevelRandom, RandomField>) -> Self {
        Self {
            random: field.lend(),
        }
    }

    #[track_caller]
    pub fn settle_into(self, field: &mut Lendable<LevelRandom, RandomField>) {
        field.settle(self.random);
    }
}

/// A hit evaluated without the level's random, as a preview does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadOnlyLevel;

impl std::fmt::Display for ReadOnlyLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the level is read-only and has no random to draw from")
    }
}
impl std::error::Error for ReadOnlyLevel {}

/// A caller that gets `Err` does not run its draw.
pub trait DamageLevelRandom {
    fn random(&mut self) -> Result<&mut LevelRandom, ReadOnlyLevel>;
}
