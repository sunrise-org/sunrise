//! Character predicates and `[...]` classes (`Pattern.clazz`).
use super::escape::Escape;
use super::parser::Parser;
use super::source::{CASE_INSENSITIVE, Fold, UNICODE_CASE, is};
use super::unicode::{block, category, fold, script, to_lower, to_upper};
use super::{MatchError, SyntaxError, matcher::Budget};

pub(super) type PredId = u32;

#[derive(Clone, Copy, Debug)]
pub(super) enum Pred {
    One(u32),
    Either(u32, u32),
    /// A code point whose folding is this one.
    Folded(u32),
    Range(u32, u32),
    AsciiFoldedRange(u32, u32),
    FoldedRange(u32, u32),
    Ascii(u128),
    Category(u32),
    Script(u32),
    Block(u32),
    Test(fn(u32) -> bool),
    /// One class level's single characters below 256, an index into [`Preds::bits`].
    Bits(u32),
    Not(PredId),
    And(PredId, PredId),
    Or(PredId, PredId),
}

/// Predicates as a graph: Java shares operands between intersections.
#[derive(Debug, Default)]
pub(super) struct Preds {
    nodes: Vec<Pred>,
    bits: Vec<[u64; 4]>,
}

/// What an operand's value still has to pass through.
#[derive(Clone, Copy, Debug)]
pub(super) enum Pending {
    Not,
    And(PredId),
    Or(PredId),
}

impl Preds {
    pub(super) fn push(&mut self, pred: Pred) -> PredId {
        self.nodes.push(pred);
        (self.nodes.len() - 1) as PredId
    }

    /// How many items the predicates hold.
    pub(super) fn len(&self) -> usize {
        self.nodes.len() + self.bits.len()
    }

    fn union(&mut self, left: Option<PredId>, right: PredId) -> PredId {
        match left {
            Some(left) => self.push(Pred::Or(left, right)),
            None => right,
        }
    }

    /// Whether `cp` satisfies `id`; `pending` is an empty buffer to work in.
    pub(super) fn test(
        &self,
        id: PredId,
        cp: u32,
        pending: &mut Vec<Pending>,
        budget: &mut Budget,
    ) -> Result<bool, MatchError> {
        let within = |low: u32, high: u32, cp: u32| (low..=high).contains(&cp);
        let mut id = id;
        loop {
            budget.charge(1)?;
            let mut value = match self.nodes[id as usize] {
                Pred::Not(inner) => {
                    pending.push(Pending::Not);
                    id = inner;
                    continue;
                }
                Pred::And(left, right) => {
                    pending.push(Pending::And(right));
                    id = left;
                    continue;
                }
                Pred::Or(left, right) => {
                    pending.push(Pending::Or(right));
                    id = left;
                    continue;
                }
                Pred::One(one) => cp == one,
                Pred::Either(one, other) => cp == one || cp == other,
                Pred::Folded(folded) => cp == folded || fold(cp) == folded,
                Pred::Range(low, high) => within(low, high, cp),
                Pred::AsciiFoldedRange(low, high) => {
                    let other = u8::try_from(cp).map(|b| match b {
                        b'a'..=b'z' | b'A'..=b'Z' => b ^ 0x20,
                        _ => b,
                    });
                    within(low, high, cp) || other.is_ok_and(|b| within(low, high, b.into()))
                }
                Pred::FoldedRange(low, high) => {
                    let upper = to_upper(cp);
                    within(low, high, cp)
                        || within(low, high, upper)
                        || within(low, high, to_lower(upper))
                }
                Pred::Ascii(set) => cp < 128 && set >> cp & 1 == 1,
                Pred::Category(mask) => category(cp) & mask != 0,
                Pred::Script(number) => script(cp) == number,
                Pred::Block(number) => block(cp) == number,
                Pred::Test(test) => test(cp),
                Pred::Bits(level) => {
                    cp < 256 && self.bits[level as usize][cp as usize / 64] >> (cp % 64) & 1 == 1
                }
            };
            loop {
                match pending.pop() {
                    None => return Ok(value),
                    Some(Pending::Not) => value = !value,
                    Some(Pending::And(right)) if value => {
                        id = right;
                        break;
                    }
                    Some(Pending::Or(right)) if !value => {
                        id = right;
                        break;
                    }
                    Some(Pending::And(_) | Pending::Or(_)) => {}
                }
            }
        }
    }
}

/// One call of `Pattern.clazz`: a bracketed class, or the operand of `&&` up to its end.
struct Level {
    bracketed: bool,
    negated: bool,
    bits: u32,
    has_bits: bool,
    all: Option<PredId>,
    last: Option<PredId>,
    /// Set while the operands after `&&` are read, with their union so far.
    operand: Option<Option<PredId>>,
}

impl Parser {
    /// Starts a class at the bracket or, for an operand, one before its first character.
    fn open_class(&mut self, bracketed: bool) -> (Level, u32) {
        let mut ch = self.source.next();
        let negated = is(ch, '^') && {
            let before = self.source.cursor - 1;
            is(self.source.at(before), '[')
        };
        if negated {
            ch = self.source.next();
        }
        self.preds.bits.push([0; 4]);
        let level = Level {
            bracketed,
            negated,
            bits: (self.preds.bits.len() - 1) as u32,
            has_bits: false,
            all: None,
            last: None,
            operand: None,
        };
        (level, ch)
    }

    pub(super) fn class(&mut self) -> Result<PredId, SyntaxError> {
        let mut outer = Vec::new();
        let (mut level, mut ch) = self.open_class(true);
        loop {
            if let Some(right) = level.operand {
                if !is(ch, ']') && !is(ch, '&') {
                    let bracketed = is(ch, '[');
                    if !bracketed {
                        self.source.unread();
                    }
                    outer.push(level);
                    (level, ch) = self.open_class(bracketed);
                    continue;
                }
                level.operand = None;
                self.intersect(&mut level, right)?;
            }
            if is(ch, '[') {
                outer.push(level);
                (level, ch) = self.open_class(true);
                continue;
            }
            if is(ch, '&') {
                if is(self.source.next(), '&') {
                    ch = self.source.next();
                    level.operand = Some(None);
                    continue;
                }
                self.source.unread();
            } else if ch == 0 && self.source.at_end() {
                return Err(self.source.error("Unclosed character class"));
            } else if is(ch, ']') && (level.all.is_some() || level.has_bits) {
                if level.bracketed {
                    self.source.next();
                }
                let class = self.close_class(&level);
                let Some(parent) = outer.pop() else {
                    return Ok(class);
                };
                level = parent;
                if let Some(right) = level.operand {
                    level.operand = Some(Some(self.preds.union(right, class)));
                } else {
                    level.last = Some(class);
                    level.all = Some(self.preds.union(level.all, class));
                }
                ch = self.source.peek();
                continue;
            }
            level.last = self.class_range(level.bits)?;
            match level.last {
                Some(range) => level.all = Some(self.preds.union(level.all, range)),
                None => level.has_bits = true,
            }
            ch = self.source.peek();
        }
    }

    fn close_class(&mut self, level: &Level) -> PredId {
        let mut class = level.all;
        if level.has_bits {
            let bits = self.preds.push(Pred::Bits(level.bits));
            class = Some(self.preds.union(class, bits));
        }
        let class = class.expect("a class closes after its first item");
        if level.negated {
            self.preds.push(Pred::Not(class))
        } else {
            class
        }
    }

    /// Joins `right` to what stands before `&&`; without one Java reuses the last item it read.
    fn intersect(&mut self, level: &mut Level, right: Option<PredId>) -> Result<(), SyntaxError> {
        if std::mem::take(&mut level.has_bits) {
            let bits = self.preds.push(Pred::Bits(level.bits));
            if level.all.is_none() {
                level.last = Some(bits);
            }
            level.all = Some(self.preds.union(level.all, bits));
        }
        level.last = right.or(level.last);
        level.all = Some(match (level.all, level.last) {
            (Some(all), Some(last)) => self.preds.push(Pred::And(all, last)),
            (Some(_), None) => return Err(self.source.error("Bad intersection syntax")),
            (None, _) => right.ok_or_else(|| self.source.error("Bad class syntax"))?,
        });
        Ok(())
    }

    /// `Pattern.range`: one item, or `None` when it went into the level's bits.
    fn class_range(&mut self, bits: u32) -> Result<Option<PredId>, SyntaxError> {
        let mut low = self.source.peek();
        if is(low, '\\') {
            if let Some(property) = self.property_escape()? {
                return Ok(Some(property));
            }
            let is_range = {
                let after = self.source.cursor + 2;
                is(self.source.at(after), '-')
            };
            match self.escape(true, true, is_range)? {
                Escape::Char(ch) => low = ch,
                Escape::Class(class) => return Ok(Some(class)),
                Escape::Node(..) | Escape::Skipped => {
                    unreachable!("a class escape is a character or a class")
                }
            }
        } else {
            self.source.next();
        }
        if is(self.source.peek(), '-') {
            let after = self.source.cursor + 1;
            let end = self.source.at(after);
            if !is(end, '[') && !is(end, ']') {
                self.source.next();
                let high = self.source.peek();
                let high = if is(high, '\\') {
                    match self.escape(true, false, true)? {
                        Escape::Char(ch) => Some(ch),
                        _ => None,
                    }
                } else {
                    self.source.next();
                    Some(high)
                };
                let Some(high) = high.filter(|&high| high >= low) else {
                    return Err(self.source.error("Illegal character range"));
                };
                return Ok(Some(self.preds.push(match self.source.fold() {
                    Fold::None => Pred::Range(low, high),
                    Fold::Ascii => Pred::AsciiFoldedRange(low, high),
                    Fold::Unicode => Pred::FoldedRange(low, high),
                })));
            }
        }
        Ok(self.bits_or_single(bits, low))
    }

    /// `Pattern.bitsOrSingle`: a level's low characters share one set that later items still grow.
    fn bits_or_single(&mut self, bits: u32, ch: u32) -> Option<PredId> {
        let unicode_fold = self.source.fold() == Fold::Unicode;
        let folds_out = matches!(
            ch,
            0x49 | 0x69 | 0x53 | 0x73 | 0x4B | 0x6B | 0xB5 | 0xC5 | 0xE5 | 0xFF
        );
        if ch > 0xFF || (unicode_fold && folds_out) {
            return Some(self.single(ch));
        }
        let mut add = |ch: u32| {
            if let Some(word) = self.preds.bits[bits as usize].get_mut(ch as usize / 64) {
                *word |= 1 << (ch % 64);
            }
        };
        add(ch);
        if self.source.has(CASE_INSENSITIVE) && (ch < 128 || self.source.has(UNICODE_CASE)) {
            add(to_lower(ch));
            add(to_upper(ch));
        }
        None
    }

    /// `Pattern.single`: one literal character under the active case flags.
    pub(super) fn single(&mut self, ch: u32) -> PredId {
        let (lower, upper) = (to_lower(to_upper(ch)), to_upper(ch));
        let pred = match self.source.fold() {
            Fold::Unicode if lower != upper => Pred::Folded(lower),
            Fold::Ascii if ch < 128 && lower != upper => Pred::Either(lower, upper),
            _ => Pred::One(ch),
        };
        self.preds.push(pred)
    }
}
