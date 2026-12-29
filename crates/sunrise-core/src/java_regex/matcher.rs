//! `Matcher.lookingAt` over the node graph: Java's recursive `match` calls on an explicit stack.
use std::collections::BTreeSet;

use super::class::{Pending, PredId};
use super::node::{EMPTY, Loop, Node, NodeId, Op, Program, Quantifier, Repeat};
use super::{MAX_STEPS, MatchError};

/// The steps one match may still take.
#[derive(Debug)]
pub(super) struct Budget(u32);

impl Budget {
    pub(super) fn charge(&mut self, steps: usize) -> Result<(), MatchError> {
        let left = u32::try_from(steps)
            .ok()
            .and_then(|steps| self.0.checked_sub(steps));
        self.0 = left.ok_or(MatchError::StepLimit)?;
        Ok(())
    }
}

/// UTF-16 positions, signed as Java's.
pub(super) type Pos = i32;
pub(super) type Span = (Pos, Pos);
const UNSET: Span = (-1, -1);

/// The repetitions of one length that a greedy repeat can give back.
#[derive(Clone, Copy)]
struct Greedy {
    node: NodeId,
    at: Pos,
    count: i32,
    /// The count the run began with, which it does not give back.
    floor: i32,
    length: i32,
    saved: Span,
}

/// What an unfinished call does with the result of the call above it.
#[derive(Clone, Copy)]
enum Frame {
    /// On failure, try `node`.
    Else {
        node: NodeId,
        at: Pos,
    },
    /// Match what follows `node` after its atom, or from `skip` when the atom fails.
    Then {
        node: NodeId,
        skip: Option<Pos>,
    },
    /// `then` in reverse: the atom once skipping it failed.
    LazyOptional {
        node: NodeId,
        atom: NodeId,
        at: Pos,
    },
    CharBack {
        node: NodeId,
        at: Pos,
        count: i32,
        min: i32,
    },
    RepeatMin {
        node: NodeId,
        at: Pos,
        count: i32,
    },
    GreedyFirst(Greedy),
    GreedyMore(Greedy),
    GreedyDeeper(Greedy),
    GreedyBack(Greedy),
    LazyNext {
        node: NodeId,
        at: Pos,
        count: i32,
    },
    LazyAtom {
        node: NodeId,
        at: Pos,
        count: i32,
    },
    PossessiveAtom {
        node: NodeId,
        at: Pos,
        count: i32,
    },
    Alternative {
        node: NodeId,
        at: Pos,
        index: u32,
    },
    RestoreGroup {
        group: u32,
        saved: Span,
    },
    /// Undone on success as well, as Java does.
    RestoreLocal {
        local: u32,
        saved: i32,
    },
    LoopCount {
        local: u32,
        saved: i32,
    },
    LoopBody {
        node: NodeId,
        at: Pos,
        local: u32,
        saved: i32,
    },
    LazyLoopStart {
        node: NodeId,
        at: Pos,
    },
    LazyLoopNext {
        node: NodeId,
        at: Pos,
        count: i32,
    },
    Ahead {
        node: NodeId,
        at: Pos,
        negated: bool,
    },
    Behind {
        node: NodeId,
        at: Pos,
        from: Pos,
        start: Pos,
        saved_end: Pos,
    },
}

enum State {
    Enter(NodeId, Pos),
    Return(bool),
}
use State::{Enter, Return};

pub(super) struct Matcher<'a> {
    pub(super) program: &'a Program,
    pub(super) text: &'a [u16],
    /// Where the region starts; as in Java, some lookups see the text before it.
    pub(super) from: Pos,
    pub(super) budget: Budget,
    frames: Vec<Frame>,
    groups: Vec<Span>,
    locals: Vec<i32>,
    /// Loops and positions their bodies already failed from.
    failed: BTreeSet<(NodeId, Pos)>, // LOOKUP
    pending: Vec<Pending>,
    /// Where the last completed call ended.
    last: Pos,
    behind_end: Pos,
}

/// The UTF-16 end of the match at `from`, the start of the matcher's region.
pub(super) fn looking_at(
    program: &Program,
    text: &[u16],
    from: usize,
) -> Result<Option<usize>, MatchError> {
    let mut matcher = Matcher::new(program, text, from)?;
    Ok(matcher.run()?.then_some(matcher.last as usize))
}

/// The spans a match at `from` leaves in the groups, the whole match first.
#[cfg(test)]
pub(super) fn spans(
    program: &Program,
    text: &[u16],
    from: usize,
) -> Result<Option<Vec<Span>>, MatchError> {
    let mut matcher = Matcher::new(program, text, from)?;
    Ok(matcher.run()?.then(|| {
        matcher.groups[0] = (matcher.from, matcher.last);
        matcher.groups
    }))
}

impl<'a> Matcher<'a> {
    fn new(program: &'a Program, text: &'a [u16], from: usize) -> Result<Self, MatchError> {
        Pos::try_from(text.len()).map_err(|_| MatchError::StepLimit)?;
        let from = from as Pos;
        Ok(Self {
            program,
            text,
            from,
            budget: Budget(MAX_STEPS),
            frames: Vec::new(),
            groups: vec![UNSET; program.groups as usize],
            locals: vec![-1; program.locals as usize],
            failed: BTreeSet::new(),
            pending: Vec::new(),
            last: from,
            behind_end: from,
        })
    }

    fn run(&mut self) -> Result<bool, MatchError> {
        let mut state = Enter(self.program.root, self.from);
        loop {
            state = match state {
                Enter(node, at) => {
                    self.budget.charge(1)?;
                    self.enter(node, at)?
                }
                Return(matched) => match self.frames.pop() {
                    Some(frame) => self.resume(frame, matched)?,
                    None => return Ok(matched),
                },
            };
        }
    }

    fn test(&mut self, pred: PredId, cp: u32) -> Result<bool, MatchError> {
        self.program
            .preds
            .test(pred, cp, &mut self.pending, &mut self.budget)
    }

    fn next(&self, node: NodeId) -> NodeId {
        self.program.nodes[node as usize].next
    }

    fn set_group(&mut self, group: u32, span: Span) {
        if group != 0 {
            self.groups[group as usize] = span;
        }
    }

    fn step(&self, node: NodeId, to: Option<Pos>) -> State {
        to.map_or(Return(false), |to| Enter(self.next(node), to))
    }

    fn enter(&mut self, id: NodeId, at: Pos) -> Result<State, MatchError> {
        let Node { op, next } = self.program.nodes[id as usize];
        let passes = |passes: bool| {
            if passes {
                Enter(next, at)
            } else {
                Return(false)
            }
        };
        Ok(match op {
            Op::Accept => {
                self.last = at;
                Return(true)
            }
            Op::BehindEnd => Return(at == self.behind_end),
            Op::InputStart => passes(at == self.from),
            Op::InputEnd => passes(at == self.end()),
            Op::LineStart { unix } => passes(self.is_line_start(at, unix)),
            Op::LineEnd { multiline, unix } => passes(self.is_line_end(at, multiline, unix)),
            Op::WordBoundary { negated, unicode } => {
                let before = (at > self.from)
                    .then(|| self.code_point_before(at))
                    .flatten();
                let left = self.is_word(before, at - 1, unicode)?;
                let right = self.is_word(self.code_point(at), at, unicode)?;
                passes((left != right) != negated)
            }
            Op::LineBreak => match self.unit(at) {
                Some(0x0D) if self.unit(at + 1) == Some(0x0A) => {
                    self.frames.push(Frame::Else {
                        node: next,
                        at: at + 1,
                    });
                    Enter(next, at + 2)
                }
                Some(0x0A..=0x0D | 0x85 | 0x2028 | 0x2029) => Enter(next, at + 1),
                _ => Return(false),
            },
            Op::Char(pred) => match self.code_point(at) {
                Some((cp, after)) if self.test(pred, cp)? => Enter(next, after),
                _ => Return(false),
            },
            Op::Slice { start, len, fold } => {
                self.budget.charge(len as usize)?;
                self.step(id, self.slice(at, start, len, fold))
            }
            Op::BackReference { group, fold } => {
                let span = self.groups.get(group as usize).copied().unwrap_or(UNSET);
                self.budget.charge((span.1 - span.0) as usize)?;
                self.step(id, self.back_reference(at, span, fold))
            }
            Op::Optional {
                atom,
                kind: Quantifier::Lazy,
            } => {
                self.frames.push(Frame::LazyOptional { node: id, atom, at });
                Enter(next, at)
            }
            Op::Optional { atom, kind } => {
                if kind == Quantifier::Greedy {
                    self.frames.push(Frame::Else { node: next, at });
                }
                self.frames.push(Frame::Then {
                    node: id,
                    skip: (kind == Quantifier::Possessive).then_some(at),
                });
                Enter(atom, at)
            }
            Op::Independent { atom } => {
                self.frames.push(Frame::Then {
                    node: id,
                    skip: None,
                });
                Enter(atom, at)
            }
            Op::CharRepeat { pred, min } => {
                let (mut count, mut to) = (0, at);
                while let Some((cp, after)) = self.code_point(to) {
                    if !self.test(pred, cp)? {
                        break;
                    }
                    count += 1;
                    to = after;
                }
                self.char_repeat(id, to, count, min)
            }
            Op::Repeat(repeat) => {
                if repeat.group != 0 {
                    self.frames.push(Frame::RestoreGroup {
                        group: repeat.group,
                        saved: self.groups[repeat.group as usize],
                    });
                }
                self.repeat_min(id, at, 0)
            }
            Op::Branch { .. } => self.alternative(id, at, 0),
            Op::Join => Enter(next, at),
            Op::GroupStart { local } => {
                let saved = std::mem::replace(&mut self.locals[local as usize], at);
                self.frames.push(Frame::RestoreLocal { local, saved });
                Enter(next, at)
            }
            Op::GroupEnd { local, group } => {
                if group != 0 {
                    let saved = self.groups[group as usize];
                    self.frames.push(Frame::RestoreGroup { group, saved });
                    self.set_group(group, (self.locals[local as usize], at));
                }
                Enter(next, at)
            }
            Op::LoopStart { looped } => self.loop_start(looped, at),
            Op::Loop(looped) => self.loop_again(id, looped, at),
            Op::Ahead { condition, negated } => {
                self.frames.push(Frame::Ahead {
                    node: id,
                    at,
                    negated,
                });
                Enter(condition, at)
            }
            Op::Behind {
                min,
                max,
                by_code_point,
                ..
            } => {
                let saved_end = std::mem::replace(&mut self.behind_end, at);
                let (longest, shortest) = if by_code_point {
                    (
                        self.units_across(at, max.wrapping_neg())?,
                        self.units_across(at, min.wrapping_neg())?,
                    )
                } else {
                    (max, min)
                };
                let from = at.wrapping_sub(longest).max(self.from);
                let start = at.wrapping_sub(shortest);
                self.behind(id, at, from, start, saved_end)
            }
            Op::Unsupported => unreachable!("an unsupported pattern does not run"),
        })
    }

    fn resume(&mut self, frame: Frame, matched: bool) -> Result<State, MatchError> {
        Ok(match frame {
            Frame::Else { node, at } if !matched => Enter(node, at),
            Frame::Else { .. } => Return(true),
            Frame::Then { node, .. } if matched => Enter(self.next(node), self.last),
            Frame::Then { node, skip } => self.step(node, skip),
            Frame::LazyOptional { node, atom, at } if !matched => {
                self.frames.push(Frame::Then { node, skip: None });
                Enter(atom, at)
            }
            Frame::CharBack {
                node,
                at,
                count,
                min,
            } if !matched && count > min => {
                let before = self.code_point_before(at).map_or(at, |(_, before)| before);
                self.char_repeat(node, before, count - 1, min)
            }
            Frame::LazyOptional { .. } | Frame::CharBack { .. } => Return(matched),
            Frame::RepeatMin { node, at, count } if matched => {
                self.set_group(self.repeat(node).group, (at, self.last));
                self.repeat_min(node, self.last, count + 1)
            }
            Frame::RepeatMin { .. } => Return(false),
            Frame::GreedyFirst(run) => {
                let length = self.last - run.at;
                if matched && length > 0 {
                    self.greedy_advance(Greedy { length, ..run })
                } else {
                    Enter(self.next(run.node), run.at)
                }
            }
            Frame::GreedyMore(run) if !matched => self.greedy_back(run),
            Frame::GreedyMore(run) if run.at + run.length == self.last => self.greedy_advance(run),
            Frame::GreedyMore(run) => {
                self.frames.push(Frame::GreedyDeeper(run));
                self.greedy(run.node, run.at, run.count)
            }
            Frame::GreedyDeeper(run) if !matched => self.greedy_back(run),
            Frame::GreedyDeeper(_) => Return(true),
            Frame::GreedyBack(mut run) => {
                if !matched {
                    run.at -= run.length;
                    run.count -= 1;
                }
                let group = self.repeat(run.node).group;
                self.set_group(group, (run.at - run.length, run.at));
                if matched {
                    Return(true)
                } else {
                    self.greedy_back(run)
                }
            }
            Frame::LazyNext { node, at, count } => {
                let repeat = self.repeat(node);
                if matched || count >= repeat.max {
                    return Ok(Return(matched));
                }
                self.frames.push(Frame::LazyAtom { node, at, count });
                Enter(repeat.atom, at)
            }
            Frame::LazyAtom { node, at, count } => {
                if !matched || self.last == at {
                    return Ok(Return(false));
                }
                self.set_group(self.repeat(node).group, (at, self.last));
                self.lazy(node, self.last, count + 1)
            }
            Frame::PossessiveAtom { node, at, count } => {
                if !matched {
                    return Ok(Enter(self.next(node), at));
                }
                self.set_group(self.repeat(node).group, (at, self.last));
                if self.last == at {
                    Enter(self.next(node), at)
                } else {
                    self.possessive(node, self.last, count + 1)
                }
            }
            Frame::Alternative { node, at, index } if !matched => self.alternative(node, at, index),
            Frame::Alternative { .. } => Return(true),
            Frame::RestoreGroup { group, saved } => {
                if !matched {
                    self.set_group(group, saved);
                }
                Return(matched)
            }
            Frame::RestoreLocal { local, saved } => {
                self.locals[local as usize] = saved;
                Return(matched)
            }
            Frame::LoopCount { local, saved } => {
                if !matched {
                    self.locals[local as usize] = saved;
                }
                Return(matched)
            }
            Frame::LoopBody { .. } if matched => Return(true),
            Frame::LoopBody {
                node,
                at,
                local,
                saved,
            } => {
                self.locals[local as usize] = saved;
                if self.looped(node).memo {
                    self.failed.insert((node, at));
                }
                Enter(self.next(node), at)
            }
            Frame::LazyLoopStart { node, at } => {
                let looped = self.looped(node);
                if matched || looped.max == 0 {
                    return Ok(Return(matched));
                }
                self.locals[looped.count_local as usize] = 1;
                Enter(looped.body, at)
            }
            Frame::LazyLoopNext { node, at, count } => {
                let looped = self.looped(node);
                if matched || count >= looped.max {
                    return Ok(Return(matched));
                }
                self.loop_body(&looped, at, count)
            }
            Frame::Ahead { node, at, negated } => {
                if matched == negated {
                    Return(false)
                } else {
                    Enter(self.next(node), at)
                }
            }
            Frame::Behind {
                node,
                at,
                from,
                start,
                saved_end,
            } => {
                let Op::Behind {
                    negated,
                    by_code_point,
                    ..
                } = self.program.nodes[node as usize].op
                else {
                    unreachable!("a lookbehind resumes itself")
                };
                if matched {
                    self.behind_end = saved_end;
                    return Ok(if negated {
                        Return(false)
                    } else {
                        Enter(self.next(node), at)
                    });
                }
                let back = if by_code_point && start > from {
                    self.units_across(start, -1)?
                } else {
                    1
                };
                self.behind(node, at, from, start - back, saved_end)
            }
        })
    }

    /// Tries the condition of a lookbehind from `start` down to `from`.
    fn behind(&mut self, node: NodeId, at: Pos, from: Pos, start: Pos, saved_end: Pos) -> State {
        let Op::Behind {
            condition, negated, ..
        } = self.program.nodes[node as usize].op
        else {
            unreachable!("a lookbehind tries itself")
        };
        if start < from {
            self.behind_end = saved_end;
            return if negated {
                Enter(self.next(node), at)
            } else {
                Return(false)
            };
        }
        self.frames.push(Frame::Behind {
            node,
            at,
            from,
            start,
            saved_end,
        });
        Enter(condition, start)
    }

    fn alternative(&mut self, node: NodeId, at: Pos, index: u32) -> State {
        let Some(head) = self.program.alternative(node, index) else {
            return Return(false);
        };
        if self.program.alternative(node, index + 1).is_some() {
            self.frames.push(Frame::Alternative {
                node,
                at,
                index: index + 1,
            });
        }
        if head == EMPTY {
            Enter(self.program.after_branch(node), at)
        } else {
            Enter(head, at)
        }
    }

    fn char_repeat(&mut self, node: NodeId, at: Pos, count: i32, min: i32) -> State {
        if count < min {
            return Return(false);
        }
        self.frames.push(Frame::CharBack {
            node,
            at,
            count,
            min,
        });
        Enter(self.next(node), at)
    }

    fn repeat(&self, node: NodeId) -> Repeat {
        let Op::Repeat(repeat) = self.program.nodes[node as usize].op else {
            unreachable!("a repeat resumes itself")
        };
        repeat
    }

    fn repeat_min(&mut self, node: NodeId, at: Pos, count: i32) -> State {
        let Repeat {
            atom, min, kind, ..
        } = self.repeat(node);
        if count < min {
            self.frames.push(Frame::RepeatMin { node, at, count });
            return Enter(atom, at);
        }
        match kind {
            Quantifier::Greedy => self.greedy(node, at, count),
            Quantifier::Lazy => self.lazy(node, at, count),
            Quantifier::Possessive => self.possessive(node, at, count),
        }
    }

    /// `GroupCurly.match0`, which `Curly.match0` equals without a group.
    fn greedy(&mut self, node: NodeId, at: Pos, count: i32) -> State {
        let Repeat {
            atom, max, group, ..
        } = self.repeat(node);
        if count >= max {
            return Enter(self.next(node), at);
        }
        self.frames.push(Frame::GreedyFirst(Greedy {
            node,
            at,
            count,
            floor: count,
            length: 0,
            saved: self.groups[group as usize],
        }));
        Enter(atom, at)
    }

    fn greedy_advance(&mut self, mut run: Greedy) -> State {
        let Repeat {
            atom, max, group, ..
        } = self.repeat(run.node);
        self.set_group(group, (run.at, run.at + run.length));
        run.at += run.length;
        run.count += 1;
        if run.count >= max {
            return self.greedy_back(run);
        }
        self.frames.push(Frame::GreedyMore(run));
        Enter(atom, run.at)
    }

    fn greedy_back(&mut self, run: Greedy) -> State {
        if run.count > run.floor {
            self.frames.push(Frame::GreedyBack(run));
        } else {
            self.set_group(self.repeat(run.node).group, run.saved);
        }
        Enter(self.next(run.node), run.at)
    }

    fn lazy(&mut self, node: NodeId, at: Pos, count: i32) -> State {
        self.frames.push(Frame::LazyNext { node, at, count });
        Enter(self.next(node), at)
    }

    fn possessive(&mut self, node: NodeId, at: Pos, count: i32) -> State {
        let Repeat { atom, max, .. } = self.repeat(node);
        if count >= max {
            return Enter(self.next(node), at);
        }
        self.frames.push(Frame::PossessiveAtom { node, at, count });
        Enter(atom, at)
    }

    fn looped(&self, node: NodeId) -> Loop {
        let Op::Loop(looped) = self.program.nodes[node as usize].op else {
            unreachable!("a loop resumes itself")
        };
        looped
    }

    fn loop_start(&mut self, node: NodeId, at: Pos) -> State {
        let looped = self.looped(node);
        let local = looped.count_local;
        let saved = self.locals[local as usize];
        self.frames.push(Frame::RestoreLocal { local, saved });
        if looped.min <= 0 {
            if looped.lazy {
                self.frames.push(Frame::LazyLoopStart { node, at });
                return Enter(self.next(node), at);
            }
            if looped.max == 0 {
                return Enter(self.next(node), at);
            }
            self.frames.push(Frame::Else {
                node: self.next(node),
                at,
            });
        }
        self.locals[local as usize] = 1;
        Enter(looped.body, at)
    }

    fn loop_body(&mut self, looped: &Loop, at: Pos, count: i32) -> State {
        let local = looped.count_local;
        self.locals[local as usize] = count + 1;
        self.frames.push(Frame::LoopCount {
            local,
            saved: count,
        });
        Enter(looped.body, at)
    }

    /// `Loop.match`: an iteration ended at `at`; one without progress ends the loop.
    fn loop_again(&mut self, node: NodeId, looped: Loop, at: Pos) -> State {
        let local = looped.count_local;
        let count = self.locals[local as usize];
        if at <= self.locals[looped.begin_local as usize] {
            return Enter(self.next(node), at);
        }
        if count < looped.min {
            return self.loop_body(&looped, at, count);
        }
        if looped.lazy {
            self.frames.push(Frame::LazyLoopNext { node, at, count });
            return Enter(self.next(node), at);
        }
        if count >= looped.max || (looped.memo && self.failed.contains(&(node, at))) {
            return Enter(self.next(node), at);
        }
        self.locals[local as usize] = count + 1;
        self.frames.push(Frame::LoopBody {
            node,
            at,
            local,
            saved: count,
        });
        Enter(looped.body, at)
    }
}
