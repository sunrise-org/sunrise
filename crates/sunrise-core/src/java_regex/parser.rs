//! `java.util.regex.Pattern`'s parser over an explicit stack, accepting exactly what Java 25 accepts.
use std::collections::BTreeMap;

use super::class::{Pred, PredId, Preds};
use super::escape::Escape;
use super::node::{ACCEPT, EMPTY, Loop, Node, NodeId, Op, Program, Quantifier, Repeat, UNLIMITED};
use super::source::{
    CANON_EQ, CASE_INSENSITIVE, COMMENTS, DOTALL, Fold, MULTILINE, Source, UNICODE_CASE,
    UNICODE_CLASSES, UNIX_LINES, is,
};
use super::{SyntaxError, unicode};

#[derive(Clone, Copy)]
enum GroupKind {
    Capture(u32),
    Plain,
    Independent,
    Ahead { negated: bool },
    Behind { negated: bool, start: usize },
}

/// Consecutive nodes: the first and the last.
#[derive(Clone, Copy)]
struct Chain {
    head: NodeId,
    tail: NodeId,
}

/// A group whose closing parenthesis is still to come, or the whole pattern.
struct Group {
    kind: GroupKind,
    ends: Chain,
    flags: u8,
    /// How many loops were open to remembering positions when the group began.
    memo_loops: usize,
    alternatives: Vec<Option<Chain>>,
    sequence: Option<Chain>,
    /// Java's `TreeInfo.deterministic` for the nodes read so far.
    deterministic: bool,
}

/// A quantifier.
struct Count {
    min: i32,
    max: i32,
    kind: Quantifier,
    /// Written `*`, `+` or `{n,}`.
    open: bool,
}

pub(super) struct Parser {
    pub(super) source: Source,
    pub(super) preds: Preds,
    pub(super) program: Program,
    pub(super) names: BTreeMap<String, u32>, // LOOKUP
    memo_loops: Vec<NodeId>,
    pub(super) back_references: bool,
}

pub(super) fn parse(pattern: &str) -> Result<Program, SyntaxError> {
    let mut parser = Parser {
        source: Source::new(pattern),
        preds: Preds::default(),
        program: Program {
            groups: 1,
            ..Program::default()
        },
        names: BTreeMap::new(),
        memo_loops: Vec::new(),
        back_references: false,
    };
    let accept = parser.node(Op::Accept);
    let mut open = vec![parser.group(GroupKind::Plain, single(accept), 0)];
    while !parser.item(&mut open)? {}
    let root = open.pop().expect("the root stays open");
    if parser.source.overrun || parser.source.cursor != parser.source.len {
        return Err(parser.source.error("Unescaped trailing backslash"));
    }
    parser.program.root = parser.finish(root).0;
    if !parser.back_references {
        for id in std::mem::take(&mut parser.memo_loops) {
            if let Op::Loop(looped) = &mut parser.program.nodes[id as usize].op {
                looped.memo = true;
            }
        }
    }
    Ok(Program {
        preds: parser.preds,
        ..parser.program
    })
}

fn single(node: NodeId) -> Chain {
    Chain {
        head: node,
        tail: node,
    }
}

fn is_dot(cp: u32) -> bool {
    !matches!(cp, 0x0A | 0x0D | 0x85 | 0x2028 | 0x2029)
}

fn is_unix_dot(cp: u32) -> bool {
    cp != 0x0A
}

impl Parser {
    fn node(&mut self, op: Op) -> NodeId {
        self.program.nodes.push(Node { op, next: ACCEPT });
        (self.program.nodes.len() - 1) as NodeId
    }

    fn link(&mut self, from: NodeId, to: NodeId) {
        self.program.nodes[from as usize].next = to;
    }

    fn local(&mut self) -> u32 {
        self.program.locals += 1;
        self.program.locals - 1
    }

    pub(super) fn unsupported(&mut self, what: &'static str) {
        self.program.unsupported.get_or_insert(what);
    }

    fn group(&self, kind: GroupKind, ends: Chain, flags: u8) -> Group {
        Group {
            kind,
            ends,
            flags,
            memo_loops: self.memo_loops.len(),
            alternatives: Vec::new(),
            sequence: None,
            deterministic: true,
        }
    }

    /// Reads one element, alternation bar or parenthesis; `true` at the end of the pattern.
    fn item(&mut self, open: &mut Vec<Group>) -> Result<bool, SyntaxError> {
        let ch = self.source.peek();
        if is(ch, '(') {
            open.extend(self.open_group()?);
            return Ok(false);
        }
        let mut group = open.pop().expect("the root stays open");
        if is(ch, '|') {
            self.source.next();
            let sequence = group.sequence.take();
            group.alternatives.push(sequence);
        } else if ch == 0 && self.source.at_end() {
            if !open.is_empty() {
                return Err(self.source.error("Unclosed group"));
            }
            open.push(group);
            return Ok(true);
        } else if is(ch, ')') {
            let Some(mut outer) = open.pop() else {
                return Err(self.source.error("Unmatched closing ')'"));
            };
            let (chain, deterministic) = self.close_group(group)?;
            self.attach(&mut outer, chain, deterministic);
            group = outer;
        } else if matches!(char::from_u32(ch), Some('?' | '*' | '+')) {
            return Err(self.source.error("Dangling meta character"));
        } else {
            let (op, deterministic) = self.element(ch)?;
            let (node, deterministic) = self.quantify(op, deterministic)?;
            self.attach(&mut group, single(node), deterministic);
        }
        open.push(group);
        Ok(false)
    }

    fn attach(&mut self, group: &mut Group, chain: Chain, deterministic: bool) {
        group.deterministic &= deterministic;
        let head = match group.sequence {
            Some(before) => {
                self.link(before.tail, chain.head);
                before.head
            }
            None => chain.head,
        };
        group.sequence = Some(Chain {
            head,
            tail: chain.tail,
        });
    }

    /// Links a group's alternatives to its end; returns its first node and whether it is deterministic.
    fn finish(&mut self, mut group: Group) -> (NodeId, bool) {
        let end = group.ends.tail;
        if group.alternatives.is_empty() {
            let Some(sequence) = group.sequence else {
                return (end, true);
            };
            self.link(sequence.tail, end);
            return (sequence.head, group.deterministic);
        }
        group.alternatives.push(group.sequence);
        let join = self.node(Op::Join);
        self.link(join, end);
        (self.branch(&group.alternatives, join), false)
    }

    fn branch(&mut self, alternatives: &[Option<Chain>], join: NodeId) -> NodeId {
        let start = self.program.alternatives.len() as u32;
        for alternative in alternatives {
            if let Some(chain) = alternative {
                self.link(chain.tail, join);
            }
            let head = alternative.map_or(EMPTY, |chain| chain.head);
            self.program.alternatives.push(head);
        }
        self.node(Op::Branch {
            start,
            len: alternatives.len() as u32,
            join,
        })
    }

    /// `Pattern.group0` up to the group's content; `None` for flags such as `(?i)`.
    fn open_group(&mut self) -> Result<Option<Group>, SyntaxError> {
        let flags = self.source.flags;
        let mut name = None;
        let kind = if is(self.source.next(), '?') {
            match char::from_u32(self.source.skip()) {
                Some(':') => GroupKind::Plain,
                Some('>') => GroupKind::Independent,
                Some('=') => GroupKind::Ahead { negated: false },
                Some('!') => GroupKind::Ahead { negated: true },
                Some('<') => {
                    let ch = self.source.read();
                    if is(ch, '=') || is(ch, '!') {
                        GroupKind::Behind {
                            negated: is(ch, '!'),
                            start: self.source.cursor,
                        }
                    } else {
                        let read = self.source.group_name(ch)?;
                        if self.names.contains_key(&read) {
                            let message =
                                format!("Named capturing group <{read}> is already defined");
                            return Err(self.source.error(message));
                        }
                        name = Some(read);
                        GroupKind::Capture(self.program.groups)
                    }
                }
                Some('$' | '@') => return Err(self.source.error("Unknown group type")),
                _ => {
                    self.source.unread();
                    self.inline_flags();
                    let ch = self.source.read();
                    if is(ch, ')') {
                        return Ok(None);
                    }
                    if !is(ch, ':') {
                        return Err(self.source.error("Unknown inline modifier"));
                    }
                    GroupKind::Plain
                }
            }
        } else {
            GroupKind::Capture(self.program.groups)
        };
        let number = if let GroupKind::Capture(number) = kind {
            self.program.groups += 1;
            self.names.extend(name.map(|name| (name, number)));
            number
        } else {
            0
        };
        let local = self.local();
        let ends = Chain {
            head: self.node(Op::GroupStart { local }),
            tail: self.node(Op::GroupEnd {
                local,
                group: number,
            }),
        };
        Ok(Some(self.group(kind, ends, flags)))
    }

    fn inline_flags(&mut self) {
        let mut adding = true;
        let mut ch = self.source.peek();
        loop {
            let flag = match char::from_u32(ch) {
                Some('i') => CASE_INSENSITIVE,
                Some('m') => MULTILINE,
                Some('s') => DOTALL,
                Some('d') => UNIX_LINES,
                Some('u') => UNICODE_CASE,
                Some('c') => CANON_EQ,
                Some('x') => COMMENTS,
                Some('U') => UNICODE_CLASSES | UNICODE_CASE,
                Some('-') if adding => {
                    adding = false;
                    0
                }
                _ => return,
            };
            if adding {
                self.source.flags |= flag;
            } else {
                self.source.flags &= !flag;
            }
            ch = self.source.next();
        }
    }

    /// `Pattern.group0` from the closing parenthesis on, quantifier included.
    fn close_group(&mut self, group: Group) -> Result<(Chain, bool), SyntaxError> {
        let Group {
            kind,
            ends,
            flags,
            memo_loops,
            ..
        } = group;
        let (body, deterministic) = self.finish(group);
        self.link(ends.head, body);
        self.source.read();
        self.source.flags = flags;
        let condition = ends.head;
        let (op, deterministic) = match kind {
            GroupKind::Capture(_) | GroupKind::Plain => {
                let Some(count) = self.count()? else {
                    return Ok((ends, deterministic));
                };
                self.memo_loops.truncate(memo_loops);
                let number = if let GroupKind::Capture(number) = kind {
                    number
                } else {
                    0
                };
                return Ok(self.repeat_group(ends, number, deterministic, &count));
            }
            GroupKind::Independent => (Op::Independent { atom: condition }, deterministic),
            GroupKind::Ahead { negated } => (Op::Ahead { condition, negated }, true),
            GroupKind::Behind { negated, start } => {
                let behind_end = self.node(Op::BehindEnd);
                self.link(ends.tail, behind_end);
                self.memo_loops.truncate(memo_loops);
                let Some((min, max)) = self.program.behind_lengths(condition) else {
                    return Err(self
                        .source
                        .error("Look-behind group does not have an obvious maximum length"));
                };
                let by_code_point = self.source.supplementary_since(start);
                let op = Op::Behind {
                    condition,
                    min,
                    max,
                    negated,
                    by_code_point,
                };
                (op, true)
            }
        };
        let (node, deterministic) = self.quantify(op, deterministic)?;
        Ok((single(node), deterministic))
    }

    fn repeat_group(
        &mut self,
        ends: Chain,
        number: u32,
        deterministic: bool,
        count: &Count,
    ) -> (Chain, bool) {
        let &Count { min, max, kind, .. } = count;
        if count.is_optional() {
            if kind == Quantifier::Possessive {
                let atom = ends.head;
                return (single(self.node(Op::Optional { atom, kind })), false);
            }
            let tail = self.node(Op::Join);
            let mut alternatives = [Some(ends), None];
            if kind == Quantifier::Lazy {
                alternatives.reverse();
            }
            let head = self.branch(&alternatives, tail);
            return (Chain { head, tail }, false);
        }
        let mut repeat = Repeat {
            atom: ends.head,
            min,
            max,
            kind,
            group: 0,
        };
        if kind != Quantifier::Possessive {
            if !deterministic {
                return (self.loop_group(ends, count), false);
            }
            self.program.nodes[ends.tail as usize].op = Op::Accept;
            repeat.atom = self.program.nodes[ends.head as usize].next;
            repeat.group = number;
        }
        let node = self.node(Op::Repeat(repeat));
        (single(node), deterministic && min == max)
    }

    fn loop_group(&mut self, ends: Chain, count: &Count) -> Chain {
        let Op::GroupStart { local: begin_local } = self.program.nodes[ends.head as usize].op
        else {
            unreachable!("a group begins with its start")
        };
        let count_local = self.local();
        let looped = self.node(Op::Loop(Loop {
            body: ends.head,
            count_local,
            begin_local,
            min: count.min,
            max: count.max,
            lazy: count.kind == Quantifier::Lazy,
            memo: false,
        }));
        self.link(ends.tail, looped);
        if count.kind == Quantifier::Greedy && count.max == UNLIMITED {
            self.memo_loops.push(looped);
        }
        Chain {
            head: self.node(Op::LoopStart { looped }),
            tail: looped,
        }
    }

    /// `Pattern.closure` over one node.
    fn quantify(&mut self, op: Op, deterministic: bool) -> Result<(NodeId, bool), SyntaxError> {
        let Some(count) = self.count()? else {
            return Ok((self.node(op), deterministic));
        };
        let Count { min, max, kind, .. } = count;
        if let (Op::Char(pred), true, Quantifier::Greedy) = (op, count.open, kind) {
            return Ok((self.node(Op::CharRepeat { pred, min }), false));
        }
        let atom = self.node(op);
        if count.is_optional() {
            return Ok((self.node(Op::Optional { atom, kind }), false));
        }
        let node = self.node(Op::Repeat(Repeat {
            atom,
            min,
            max,
            kind,
            group: 0,
        }));
        Ok((node, deterministic && min == max))
    }

    fn count(&mut self) -> Result<Option<Count>, SyntaxError> {
        let ch = self.source.peek();
        let (min, max, open) = match char::from_u32(ch) {
            Some('?') => (0, 1, false),
            Some('*') => (0, UNLIMITED, true),
            Some('+') => (1, UNLIMITED, true),
            Some('{') => self.braced_count()?,
            _ => return Ok(None),
        };
        let kind = match char::from_u32(self.source.next()) {
            Some('?') => Quantifier::Lazy,
            Some('+') => Quantifier::Possessive,
            _ => Quantifier::Greedy,
        };
        if kind != Quantifier::Greedy {
            self.source.next();
        }
        Ok(Some(Count {
            min,
            max,
            kind,
            open,
        }))
    }

    /// Reads `{n}`, `{n,}` or `{n,m}`, leaving the cursor on the closing brace.
    fn braced_count(&mut self) -> Result<(i32, i32, bool), SyntaxError> {
        let first = self.source.skip();
        if !matches!(char::from_u32(first), Some('0'..='9')) {
            return Err(self.source.error("Illegal repetition"));
        }
        let (min, mut ch) = self.source.count(first)?;
        let mut max = min;
        let mut open = false;
        if is(ch, ',') {
            ch = self.source.read();
            if is(ch, '}') {
                (max, open) = (UNLIMITED, true);
            } else {
                (max, ch) = self.source.count(ch)?;
            }
        }
        if !is(ch, '}') {
            return Err(self.source.error("Unclosed counted closure"));
        }
        if max < min {
            return Err(self.source.error("Illegal repetition range"));
        }
        self.source.unread();
        Ok((min, max, open))
    }

    /// One node of `Pattern.sequence` and whether it is deterministic.
    fn element(&mut self, ch: u32) -> Result<(Op, bool), SyntaxError> {
        let unix = self.source.has(UNIX_LINES);
        let multiline = self.source.has(MULTILINE);
        let op = match char::from_u32(ch) {
            Some('[') => {
                let class = self.class()?;
                return Ok(self.canonical(class));
            }
            Some('\\') => {
                if let Some(property) = self.property_escape()? {
                    return Ok(self.canonical(property));
                }
                self.atom()?
            }
            Some('^') => {
                self.source.next();
                if multiline {
                    Op::LineStart { unix }
                } else {
                    Op::InputStart
                }
            }
            Some('$') => {
                self.source.next();
                Op::LineEnd { multiline, unix }
            }
            Some('.') => {
                self.source.next();
                Op::Char(self.preds.push(if self.source.has(DOTALL) {
                    Pred::Range(0, 0x10_FFFF)
                } else if unix {
                    Pred::Test(is_unix_dot)
                } else {
                    Pred::Test(is_dot)
                }))
            }
            _ => self.atom()?,
        };
        Ok((op, !matches!(op, Op::Unsupported)))
    }

    /// A class or property, which `(?c)` would match against composed text.
    fn canonical(&mut self, pred: PredId) -> (Op, bool) {
        if self.source.has(CANON_EQ) {
            self.unsupported("(?c)");
            return (Op::Unsupported, false);
        }
        (Op::Char(pred), true)
    }

    /// `Pattern.atom`: one escape, or literals up to the last one a quantifier belongs to.
    fn atom(&mut self) -> Result<Op, SyntaxError> {
        let start = self.program.chars.len();
        let mut before_last = self.source.cursor;
        let mut ch = self.source.peek();
        loop {
            let count = self.program.chars.len() - start;
            match char::from_u32(ch) {
                Some('*' | '+' | '?' | '{') => {
                    if count > 1 {
                        self.source.cursor = before_last;
                        self.program.chars.pop();
                    }
                    break;
                }
                Some('$' | '.' | '^' | '(' | '[' | '|' | ')') => break,
                Some('\\') => {
                    let letter = self.source.next_raw();
                    self.source.unread();
                    if is(letter, 'p') || is(letter, 'P') {
                        break;
                    }
                    before_last = self.source.cursor;
                    match self.escape(false, count == 0, false)? {
                        Escape::Char(literal) => {
                            self.program.chars.push(literal);
                            ch = self.source.peek();
                        }
                        Escape::Class(class) => return Ok(Op::Char(class)),
                        Escape::Node(op) => return Ok(op),
                        Escape::Skipped => {
                            self.source.cursor = before_last;
                            break;
                        }
                    }
                }
                Some('\0') if self.source.at_end() => break,
                _ => {
                    before_last = self.source.cursor;
                    self.program.chars.push(ch);
                    ch = self.source.next();
                }
            }
        }
        let literals = &mut self.program.chars[start..];
        if let [only] = *literals {
            self.program.chars.truncate(start);
            return Ok(Op::Char(self.single(only)));
        }
        let fold = self.source.fold();
        for ch in literals.iter_mut() {
            *ch = match fold {
                Fold::None => *ch,
                Fold::Ascii if *ch < 128 => unicode::to_lower(*ch),
                Fold::Ascii => *ch,
                Fold::Unicode => unicode::fold(*ch),
            };
        }
        Ok(Op::Slice {
            start: start as u32,
            len: literals.len() as u32,
            fold,
        })
    }
}

impl Count {
    /// Java builds `{0,1}` as `?`.
    fn is_optional(&self) -> bool {
        self.min == 0 && self.max == 1
    }
}
