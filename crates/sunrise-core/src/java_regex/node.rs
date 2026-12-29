//! The node graph a pattern becomes, linked as `java.util.regex.Pattern` links its nodes.
use super::class::{PredId, Preds};
use super::source::Fold;

pub(super) type NodeId = u32;
/// The node every chain ends in until it is linked onwards.
pub(super) const ACCEPT: NodeId = 0;
/// An empty alternative of a [`Op::Branch`].
pub(super) const EMPTY: NodeId = u32::MAX;
/// `Pattern.MAX_REPS`.
pub(super) const UNLIMITED: i32 = i32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Quantifier {
    Greedy,
    Lazy,
    Possessive,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Repeat {
    /// Matched on its own each time: a chain that ends in [`ACCEPT`].
    pub(super) atom: NodeId,
    pub(super) min: i32,
    pub(super) max: i32,
    pub(super) kind: Quantifier,
    /// The capturing group each repetition sets, or 0.
    pub(super) group: u32,
}

/// A group repeated through its own links, so that a later failure can re-enter it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Loop {
    pub(super) body: NodeId,
    pub(super) count_local: u32,
    pub(super) begin_local: u32,
    pub(super) min: i32,
    pub(super) max: i32,
    pub(super) lazy: bool,
    /// Whether positions the body failed from are remembered.
    pub(super) memo: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Op {
    Accept,
    /// Succeeds where the enclosing lookbehind started.
    BehindEnd,
    InputStart,
    InputEnd,
    LineStart {
        unix: bool,
    },
    LineEnd {
        multiline: bool,
        unix: bool,
    },
    WordBoundary {
        negated: bool,
        unicode: bool,
    },
    LineBreak,
    Char(PredId),
    Slice {
        start: u32,
        len: u32,
        fold: Fold,
    },
    BackReference {
        group: u32,
        fold: Fold,
    },
    /// `x?`; `(?>x)` is the possessive form that may not skip `x`.
    Optional {
        atom: NodeId,
        kind: Quantifier,
    },
    Independent {
        atom: NodeId,
    },
    CharRepeat {
        pred: PredId,
        min: i32,
    },
    Repeat(Repeat),
    Branch {
        start: u32,
        len: u32,
        join: NodeId,
    },
    Join,
    GroupStart {
        local: u32,
    },
    GroupEnd {
        local: u32,
        group: u32,
    },
    LoopStart {
        looped: NodeId,
    },
    Loop(Loop),
    Ahead {
        condition: NodeId,
        negated: bool,
    },
    Behind {
        condition: NodeId,
        min: i32,
        max: i32,
        negated: bool,
        by_code_point: bool,
    },
    /// Accepted by Java, refused when the pattern is used.
    Unsupported,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Node {
    pub(super) op: Op,
    pub(super) next: NodeId,
}

/// A parsed pattern.
#[derive(Debug, Default)]
pub(super) struct Program {
    pub(super) nodes: Vec<Node>,
    pub(super) root: NodeId,
    pub(super) preds: Preds,
    /// The characters of every [`Op::Slice`].
    pub(super) chars: Vec<u32>,
    /// The first nodes of every [`Op::Branch`]'s alternatives.
    pub(super) alternatives: Vec<NodeId>,
    pub(super) groups: u32,
    pub(super) locals: u32,
    pub(super) unsupported: Option<&'static str>,
}

/// `Pattern.TreeInfo`, with Java's wrapping arithmetic.
#[derive(Clone, Copy, Default)]
struct Lengths {
    min: i32,
    max: i32,
}

/// Who studied a chain and what it does with the result.
enum Study {
    Optional {
        node: NodeId,
        min: i32,
    },
    Independent {
        node: NodeId,
    },
    Repeat {
        node: NodeId,
        before: Lengths,
    },
    Alternative {
        node: NodeId,
        index: u32,
        before: Lengths,
        shortest: i32,
        longest: i32,
    },
    AfterBranch {
        before: Lengths,
    },
}

impl Program {
    /// The shortest and longest text of a lookbehind, or `None` where Java finds no maximum.
    pub(super) fn behind_lengths(&self, head: NodeId) -> Option<(i32, i32)> {
        let mut callers = Vec::new();
        let mut info = Lengths::default();
        let mut at = head;
        loop {
            let Node { op, next } = self.nodes[at as usize];
            let mut ended = false;
            match op {
                Op::Accept | Op::BehindEnd | Op::Join => ended = true,
                Op::LoopStart { .. } | Op::Loop(_) | Op::BackReference { .. } => return None,
                Op::Char(_) => {
                    info.min = info.min.wrapping_add(1);
                    info.max = info.max.wrapping_add(1);
                }
                Op::Unsupported => info.min = info.min.wrapping_add(1),
                Op::LineBreak => {
                    info.min = info.min.wrapping_add(1);
                    info.max = info.max.wrapping_add(2);
                }
                Op::Slice { len, .. } => {
                    info.min = info.min.wrapping_add(len as i32);
                    info.max = info.max.wrapping_add(len as i32);
                }
                Op::CharRepeat { min, .. } => {
                    info.min = info.min.wrapping_add(min);
                    info.max = info.max.wrapping_add(UNLIMITED);
                }
                Op::Optional { atom, .. } => {
                    callers.push(Study::Optional {
                        node: at,
                        min: info.min,
                    });
                    at = atom;
                    continue;
                }
                Op::Independent { atom } => {
                    callers.push(Study::Independent { node: at });
                    at = atom;
                    continue;
                }
                Op::Repeat(repeat) => {
                    callers.push(Study::Repeat {
                        node: at,
                        before: info,
                    });
                    info = Lengths::default();
                    at = repeat.atom;
                    continue;
                }
                Op::Branch { .. } => {
                    callers.push(Study::Alternative {
                        node: at,
                        index: 0,
                        before: info,
                        shortest: i32::MAX,
                        longest: -1,
                    });
                    info = Lengths::default();
                    let first = self.alternative(at, 0).expect("a branch has alternatives");
                    at = if first == EMPTY { ACCEPT } else { first };
                    continue;
                }
                Op::InputStart
                | Op::InputEnd
                | Op::LineStart { .. }
                | Op::LineEnd { .. }
                | Op::WordBoundary { .. }
                | Op::GroupStart { .. }
                | Op::GroupEnd { .. }
                | Op::Ahead { .. }
                | Op::Behind { .. } => {}
            }
            if !ended {
                at = next;
                continue;
            }
            loop {
                match callers.pop() {
                    None => return Some((info.min, info.max)),
                    Some(Study::AfterBranch { before }) => {
                        info.min = info.min.wrapping_add(before.min);
                        info.max = info.max.wrapping_add(before.max);
                        continue;
                    }
                    Some(Study::Optional { node, min }) => {
                        info.min = min;
                        at = self.nodes[node as usize].next;
                    }
                    Some(Study::Independent { node }) => at = self.nodes[node as usize].next,
                    Some(Study::Repeat { node, before }) => {
                        let Op::Repeat(repeat) = self.nodes[node as usize].op else {
                            unreachable!("only a repeat studies as one")
                        };
                        let min = info.min.wrapping_mul(repeat.min).wrapping_add(before.min);
                        let max = info.max.wrapping_mul(repeat.max).wrapping_add(before.max);
                        if max < before.max {
                            return None;
                        }
                        info.min = if min < before.min { 0x0FFF_FFFF } else { min };
                        info.max = max;
                        at = self.nodes[node as usize].next;
                    }
                    Some(Study::Alternative {
                        node,
                        index,
                        before,
                        shortest,
                        longest,
                    }) => {
                        let shortest = shortest.min(info.min);
                        let longest = longest.max(info.max);
                        info = Lengths::default();
                        if let Some(next) = self.alternative(node, index + 1) {
                            callers.push(Study::Alternative {
                                node,
                                index: index + 1,
                                before,
                                shortest,
                                longest,
                            });
                            at = if next == EMPTY { ACCEPT } else { next };
                        } else {
                            callers.push(Study::AfterBranch {
                                before: Lengths {
                                    min: before.min.wrapping_add(shortest),
                                    max: before.max.wrapping_add(longest),
                                },
                            });
                            at = self.after_branch(node);
                        }
                    }
                }
                break;
            }
        }
    }

    /// The first node of a branch's alternative, [`EMPTY`] for one without nodes.
    pub(super) fn alternative(&self, branch: NodeId, index: u32) -> Option<NodeId> {
        let Op::Branch { start, len, .. } = self.nodes[branch as usize].op else {
            unreachable!("only a branch has alternatives")
        };
        (index < len).then(|| self.alternatives[(start + index) as usize])
    }

    /// The node that follows a branch: what its join links to.
    pub(super) fn after_branch(&self, branch: NodeId) -> NodeId {
        let Op::Branch { join, .. } = self.nodes[branch as usize].op else {
            unreachable!("only a branch joins")
        };
        self.nodes[join as usize].next
    }
}
