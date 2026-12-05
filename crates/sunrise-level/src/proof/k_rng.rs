//! PR-2: the K-RNG owner types over W0 and W1 only; no `LevelLoanScope` call exists in this wave.
use crate::world::loan::{DamageLevelRandom, Lendable, RandomField, RandomLoan, ReadOnlyLevel};
use sunrise_core::random::LevelRandom;
use sunrise_world::loot::roll_random::{InvalidBound, RollRandom};

pub type LevelRandomField = Lendable<LevelRandom, RandomField>;

/// Reads through `get_mut` and coerces the owner to `&mut dyn RollRandom` with no deref.
pub fn draw_through_get_mut(field: &mut LevelRandomField, bound: i32) -> Result<i32, InvalidBound> {
    let stream: &mut dyn RollRandom = field.get_mut();
    stream.next_int_bound(bound)
}

fn inner(stream: &mut dyn RollRandom, bound: i32) -> Result<i32, InvalidBound> {
    Ok(stream.next_int_bound(bound)? + i32::from(stream.next_boolean()))
}

fn outer(stream: &mut dyn RollRandom, bound: i32) -> Result<i32, InvalidBound> {
    Ok(inner(stream, bound)? + inner(stream, bound)?)
}

/// One loan, two levels of internal `&mut` stream nesting, then the owner goes back to the field.
pub fn loaned_draw(field: &mut LevelRandomField, bound: i32) -> Result<i32, InvalidBound> {
    let mut loan = RandomLoan::lend_from(field);
    let drawn = outer(&mut loan.random, bound);
    loan.settle_into(field);
    drawn
}

pub struct LoanedHit(pub RandomLoan);
impl DamageLevelRandom for LoanedHit {
    fn random(&mut self) -> Result<&mut LevelRandom, ReadOnlyLevel> {
        Ok(&mut self.0.random)
    }
}

pub struct ReadOnlyHit;
impl DamageLevelRandom for ReadOnlyHit {
    fn random(&mut self) -> Result<&mut LevelRandom, ReadOnlyLevel> {
        Err(ReadOnlyLevel)
    }
}

/// `None` when the level refuses its random: the draw does not run.
pub fn hit_draw<L: DamageLevelRandom>(
    level: &mut L,
    bound: i32,
) -> Option<Result<i32, InvalidBound>> {
    let random = level.random().ok()?;
    Some(random.next_int_bound(bound))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sunrise_core::random::LegacyRandom;

    fn field() -> LevelRandomField {
        Lendable::new(LevelRandom::for_level(LegacyRandom::new(7)))
    }

    #[test]
    fn loan_returns_the_owner_and_bound_errors_propagate() {
        let mut f = field();
        assert!(loaned_draw(&mut f, 10).is_ok());
        assert!(!f.is_lent());
        assert_eq!(loaned_draw(&mut f, 0), Err(InvalidBound));
        assert!(!f.is_lent());
        assert_eq!(draw_through_get_mut(&mut f, -1), Err(InvalidBound));
    }

    #[test]
    #[should_panic(expected = "is lent")]
    fn reading_a_lent_field_faults() {
        let mut f = field();
        let _loan = RandomLoan::lend_from(&mut f);
        f.get_mut();
    }

    #[test]
    fn read_only_hit_does_not_draw() {
        assert_eq!(hit_draw(&mut ReadOnlyHit, 6), None);
        let mut hit = LoanedHit(RandomLoan {
            random: LevelRandom::for_level(LegacyRandom::new(1)),
        });
        assert!(matches!(hit_draw(&mut hit, 6), Some(Ok(_))));
    }
}
