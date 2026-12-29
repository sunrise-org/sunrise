//! What the matcher's nodes read from the text around a position.
use super::MatchError;
use super::matcher::{Matcher, Pos, Span};
use super::source::Fold;
use super::unicode::{self, category, fold, to_lower, to_upper};

impl Matcher<'_> {
    pub(super) fn end(&self) -> Pos {
        self.text.len() as Pos
    }

    pub(super) fn unit(&self, at: Pos) -> Option<u32> {
        usize::try_from(at)
            .ok()
            .and_then(|at| self.text.get(at))
            .map(|&unit| unit.into())
    }

    /// `Character.codePointAt` and the position behind it.
    pub(super) fn code_point(&self, at: Pos) -> Option<(u32, Pos)> {
        let first = self.unit(at)?;
        if matches!(first, 0xD800..=0xDBFF)
            && let Some(second @ 0xDC00..=0xDFFF) = self.unit(at + 1)
        {
            return Some((join(first, second), at + 2));
        }
        Some((first, at + 1))
    }

    /// `Character.codePointBefore` and the position it starts at.
    pub(super) fn code_point_before(&self, at: Pos) -> Option<(u32, Pos)> {
        let second = self.unit(at - 1)?;
        if matches!(second, 0xDC00..=0xDFFF)
            && let Some(first @ 0xD800..=0xDBFF) = self.unit(at - 2)
        {
            return Some((join(first, second), at - 2));
        }
        Some((second, at - 1))
    }

    pub(super) fn slice(&self, at: Pos, start: u32, len: u32, folding: Fold) -> Option<Pos> {
        let chars = &self.program.chars[start as usize..(start + len) as usize];
        let mut at = at;
        for &expected in chars {
            let (cp, after) = self.code_point(at)?;
            let same = expected == cp
                || match folding {
                    Fold::None => false,
                    Fold::Ascii => cp < 128 && expected == to_lower(cp),
                    Fold::Unicode => expected == fold(cp),
                };
            if !same {
                return None;
            }
            at = after;
        }
        Some(at)
    }

    pub(super) fn back_reference(&self, at: Pos, (start, end): Span, folding: Fold) -> Option<Pos> {
        let after = at + (end - start);
        if start < 0 || after > self.end() {
            return None;
        }
        let (mut here, mut there) = (at, start);
        while there < end {
            let ((cp, next_here), (seen, next_there)) = if folding == Fold::None {
                ((self.unit(here)?, here + 1), (self.unit(there)?, there + 1))
            } else {
                (self.code_point(here)?, self.code_point(there)?)
            };
            let same = cp == seen
                || match folding {
                    Fold::None => false,
                    Fold::Ascii => cp < 128 && seen < 128 && to_lower(cp) == to_lower(seen),
                    Fold::Unicode => {
                        let (cp, seen) = (to_upper(cp), to_upper(seen));
                        cp == seen || to_lower(cp) == to_lower(seen)
                    }
                };
            if !same {
                return None;
            }
            (here, there) = (next_here, next_there);
        }
        Some(after)
    }

    pub(super) fn is_line_start(&self, at: Pos, unix: bool) -> bool {
        if at == self.end() {
            return false;
        }
        match self.unit(at - 1) {
            _ if at == self.from => true,
            None | Some(0x0A) => true,
            Some(0x0D) => !unix && self.unit(at) != Some(0x0A),
            Some(0x85 | 0x2028 | 0x2029) => !unix,
            Some(_) => false,
        }
    }

    pub(super) fn is_line_end(&self, at: Pos, multiline: bool, unix: bool) -> bool {
        let left = self.end() - at;
        let crlf = self.unit(at) == Some(0x0D) && self.unit(at + 1) == Some(0x0A);
        if !multiline && left > if crlf && !unix { 2 } else { 1 } {
            return false;
        }
        match self.unit(at) {
            None => true,
            Some(0x0A) => unix || self.unit(at - 1) != Some(0x0D),
            Some(0x0D | 0x85 | 0x2028 | 0x2029) => !unix,
            Some(_) => false,
        }
    }

    /// Whether a word boundary counts this character, a mark at `at` counting as the letter it follows.
    pub(super) fn is_word(
        &mut self,
        found: Option<(u32, Pos)>,
        at: Pos,
        unicode: bool,
    ) -> Result<bool, MatchError> {
        let Some((cp, _)) = found else {
            return Ok(false);
        };
        let word = if unicode {
            unicode::is_word(cp)
        } else {
            matches!(
                u8::try_from(cp),
                Ok(b'0'..=b'9' | b'A'..=b'Z' | b'_' | b'a'..=b'z')
            )
        };
        if word || category(cp) != unicode::NON_SPACING_MARK {
            return Ok(word);
        }
        let mut at = at;
        while at >= self.from
            && let Some((cp, _)) = self.code_point(at)
        {
            self.budget.charge(1)?;
            let kind = category(cp);
            if kind != unicode::NON_SPACING_MARK {
                return Ok(kind & (unicode::LETTER | unicode::DECIMAL_DIGIT) != 0);
            }
            at -= 1;
        }
        Ok(false)
    }

    /// `Pattern.countChars`: the units of `code_points` characters, counted backwards when negative.
    pub(super) fn units_across(&mut self, at: Pos, code_points: i32) -> Result<Pos, MatchError> {
        let mut to = at;
        let mut left = code_points.unsigned_abs();
        if code_points == i32::MIN {
            left = 0;
        }
        while left > 0 {
            let step = if code_points > 0 {
                self.code_point(to)
            } else {
                self.code_point_before(to)
            };
            let Some((_, reached)) = step else { break };
            self.budget.charge(1)?;
            to = reached;
            left -= 1;
        }
        Ok((to - at).abs())
    }
}

fn join(high: u32, low: u32) -> u32 {
    0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00)
}
