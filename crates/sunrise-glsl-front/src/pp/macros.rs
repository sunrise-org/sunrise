use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::ops::Range;

use crate::lex::TokenKind;
use crate::lex::lexer::{
    NumberLexeme, is_glsl_whitespace, is_ident_continue as lex_ident_continue,
    is_ident_start as lex_ident_start, match_punct, scan_number,
};

use super::condition::resolve_defined;

pub const MAX_CALL_LINES: usize = 64;

pub const MAX_ARGUMENT_DEPTH: usize = 128;

pub fn calls_too_deep() -> String {
    format!("a macro call sits more than {MAX_ARGUMENT_DEPTH} calls deep in arguments")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    Work,
    Depth,
    Arguments(String),
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Work => f.write_str("macro expansion exceeded work limit"),
            Self::Depth => f.write_str(&calls_too_deep()),
            Self::Arguments(name) => {
                write!(
                    f,
                    "`{name}` called with a number of arguments it doesn't take"
                )
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Macro {
    params: Option<Vec<String>>,
    body: String,
}

#[derive(Clone, Debug)]
pub struct Macros {
    map: BTreeMap<String, Macro>,
    has_functions: bool,
    work: Cell<usize>,
    checked: bool,
    out_of_work: Cell<bool>,
    depth: Cell<usize>,
    condition: Cell<bool>,
    stopped: RefCell<Option<Stop>>,
    #[cfg(test)]
    pub(super) stats: WorkStats,
}

#[cfg(test)]
#[derive(Clone, Debug, Default)]
pub(super) struct WorkStats {
    pub spent: Cell<usize>,
    pub body_bytes: Cell<usize>,
    pub argument_visits: Cell<usize>,
    pub argument_bytes_copied: Cell<usize>,
    pub paste_bytes: Cell<usize>,
    pub placeholders: Cell<usize>,
    pub definition_bytes: Cell<usize>,
}

#[cfg(test)]
impl WorkStats {
    fn add(counter: &Cell<usize>, units: usize) {
        counter.set(counter.get() + units);
    }
}

impl Default for Macros {
    fn default() -> Self {
        Self {
            map: BTreeMap::new(),
            has_functions: false,
            work: Cell::new(usize::MAX),
            checked: false,
            out_of_work: Cell::new(false),
            depth: Cell::new(0),
            condition: Cell::new(false),
            stopped: RefCell::new(None),
            #[cfg(test)]
            stats: WorkStats::default(),
        }
    }
}

impl PartialEq for Macros {
    fn eq(&self, other: &Self) -> bool {
        self.map == other.map
    }
}

impl Macros {
    pub fn checked(work: usize) -> Self {
        Self {
            work: Cell::new(work),
            checked: true,
            ..Self::default()
        }
    }

    pub fn lenient(work: usize) -> Self {
        Self {
            work: Cell::new(work),
            checked: false,
            ..Self::default()
        }
    }

    pub fn stopped(&self) -> Option<Stop> {
        self.stopped.borrow().clone()
    }

    pub(super) fn begin(&self) {
        // Default/lenient mode resets per-expansion stops, but exhausted work stays sticky.
        if !self.checked && !self.out_of_work.get() {
            self.stopped.replace(None);
        }
    }

    fn deeper(&self) -> bool {
        if self.depth.get() >= MAX_ARGUMENT_DEPTH {
            self.stop(Stop::Depth);
            return false;
        }
        self.depth.set(self.depth.get().saturating_add(1));
        true
    }

    fn stop(&self, why: Stop) {
        self.stopped.borrow_mut().get_or_insert(why);
    }

    pub(super) fn remaining_work(&self) -> usize {
        self.work.get()
    }

    pub(super) fn charge(&self, cost: usize) -> bool {
        if self.stopped.borrow().is_some() {
            return false;
        }
        match self.work.get().checked_sub(cost) {
            Some(left) => {
                self.work.set(left);
                #[cfg(test)]
                self.stats.spent.set(self.stats.spent.get() + cost);
                true
            }
            None => {
                self.work.set(0);
                self.out_of_work.set(true);
                self.stop(Stop::Work);
                false
            }
        }
    }

    pub fn defines_alike(&self, rest: &str) -> Option<bool> {
        let mut fresh = Macros::default();
        fresh.define_line(rest).ok()?;
        let (name, new) = fresh.map.into_iter().next()?;
        Some(
            self.map
                .get(&name)
                .is_none_or(|old| old.params == new.params && tokens_alike(&old.body, &new.body)),
        )
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.map.keys().map(String::as_str)
    }

    pub fn mentions(&self, text: &str, name: &str) -> bool {
        let mut pending = vec![text];
        let mut seen = BTreeSet::new();
        while let Some(source) = pending.pop() {
            for word in source.split(|c| !is_ident(c)).filter(|s| !s.is_empty()) {
                if word == name {
                    return true;
                }
                if let Some((key, m)) = self.map.get_key_value(word)
                    && seen.insert(key.as_str())
                {
                    pending.push(&m.body);
                }
            }
        }
        false
    }

    pub fn join_call(&self, line: &mut String, upcoming: &[&str], joined: usize) -> usize {
        let max_extra = MAX_CALL_LINES.saturating_sub(joined.saturating_add(1));
        let (taken, _) = self.probe_call(line, &|n| upcoming.get(n).copied(), max_extra);
        for next in &upcoming[..taken] {
            line.push(' ');
            line.push_str(next);
        }
        taken
    }

    pub(super) fn probe_call<'a>(
        &self,
        line: &str,
        upcoming: &dyn Fn(usize) -> Option<&'a str>,
        max_extra: usize,
    ) -> (usize, bool) {
        self.begin();
        if !self.has_functions || upcoming(0).is_none_or(is_directive) || self.stopped().is_some() {
            return (0, false);
        }
        if !tokens(line).any(|(kind, text)| matches!(kind, PpToken::Ident) && self.is_defined(text))
        {
            return (0, false);
        }
        let mut probe = Probe {
            upcoming,
            taken: 0,
            max_extra,
            hit_cap: false,
        };
        self.expand_tokens(expansion_tokens(line), Some(&mut probe));
        (probe.taken, probe.hit_cap)
    }

    pub fn define(&mut self, name: impl Into<String>, value: impl Into<String>) {
        let body = value.into();
        self.map.insert(name.into(), Macro { params: None, body });
    }

    pub fn define_line(&mut self, rest: &str) -> Result<(), String> {
        self.define_line_with_redefinition_check(rest, false)
    }

    pub(super) fn define_line_with_redefinition_check(
        &mut self,
        rest: &str,
        compare: bool,
    ) -> Result<(), String> {
        let rest = rest.trim_start_matches(is_whitespace);
        let len = rest.find(|c: char| !is_ident(c)).unwrap_or(rest.len());
        let (name, tail) = rest.split_at(len);
        if !is_valid_ident(name) {
            return Err("`#define` without a valid macro name".into());
        }
        let (params, body) = if let Some(params_tail) = tail.strip_prefix('(') {
            let Some((params_raw, body_raw)) = params_tail.split_once(')') else {
                return Err(format!("`#define {name}(` without `)`"));
            };
            (
                Some(parse_macro_params(params_raw)?),
                body_raw.trim_matches(is_whitespace),
            )
        } else {
            (None, tail.trim_matches(is_whitespace))
        };
        #[cfg(test)]
        WorkStats::add(&self.stats.definition_bytes, body.len());
        validate_paste_ends(body)?;
        if compare && let Some(old) = self.map.get(name) {
            // A long prior body can be compared against many short redefinitions.
            let alike = old.params == params && {
                if !self.charge(old.body.len()) {
                    return Err(Stop::Work.to_string());
                }
                tokens_alike(&old.body, body)
            };
            if !alike {
                return Err(format!("`#define {rest}` redefines a macro"));
            }
        }
        if let Some(params) = params {
            self.define_function(name, params, body);
        } else {
            self.define(name, body);
        }
        Ok(())
    }

    pub fn define_function(&mut self, name: &str, params: Vec<String>, body: &str) {
        self.has_functions = true;
        let body = body.to_owned();
        self.map.insert(
            name.to_owned(),
            Macro {
                params: Some(params),
                body,
            },
        );
    }

    pub fn undef(&mut self, name: &str) {
        self.map.remove(name);
    }

    pub fn is_defined(&self, name: &str) -> bool {
        self.map.contains_key(name)
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.map
            .get(name)
            .filter(|m| m.params.is_none())
            .map(|m| m.body.as_str())
    }

    pub fn unfinished_call(&self, text: &str, upcoming: &[&str]) -> bool {
        self.begin();
        if self.stopped.borrow().is_some() {
            return false;
        }
        let (tokens, unfinished) = self.expand_tokens(expansion_tokens(text), None);
        if self.stopped.borrow().is_some() {
            return false;
        }
        unfinished
            || (tokens.iter().rfind(|t| !t.blank()).is_some_and(|t| {
                self.map.get_key_value(&t.text).is_some_and(|(name, m)| {
                    m.params.is_some() && !t.hidden.contains(&MacroId(name))
                })
            }) && upcoming
                .iter()
                .map(|line| line.trim_start_matches(is_whitespace))
                .find(|line| !line.is_empty())
                .is_some_and(|line| line.starts_with('(')))
    }

    pub fn expand(&self, text: &str) -> String {
        self.expand_text(text, "")
    }

    fn expand_text(&self, text: &str, separator: &str) -> String {
        self.begin();
        if self.stopped.borrow().is_some() {
            return String::new();
        }
        let (tokens, _) = self.expand_tokens(expansion_tokens(text), None);
        if self.stopped.borrow().is_some() {
            return String::new();
        }
        let mut expanded = String::with_capacity(text.len());
        if let Some((first, remaining)) = tokens.split_first() {
            expanded.push_str(&first.text);
            for token in remaining {
                expanded.push_str(separator);
                expanded.push_str(&token.text);
            }
        }
        expanded
    }

    pub fn try_expand(&self, text: &str) -> Result<String, String> {
        let expanded = self.expand(text);
        match self.stopped() {
            Some(stop) => Err(stop.to_string()),
            None => Ok(expanded),
        }
    }

    pub fn expand_condition(&self, text: &str) -> Result<String, String> {
        self.expand_condition_text(text, "")
    }

    pub(super) fn expand_condition_separated(&self, text: &str) -> Result<String, String> {
        // Keep replacement boundaries when re-lexing the expanded directive.
        self.expand_condition_text(text, " ")
    }

    fn expand_condition_text(&self, text: &str, separator: &str) -> Result<String, String> {
        self.condition.set(self.checked);
        let expanded = self.expand_text(text, separator);
        self.condition.set(false);
        if let Some(stop) = self.stopped() {
            return Err(stop.to_string());
        }
        if self.checked {
            resolve_defined(&expanded, |name| self.is_defined(name))
        } else {
            Ok(expanded)
        }
    }

    fn expand_tokens<'a>(
        &'a self,
        mut pending: VecDeque<ExpansionToken<'a>>,
        mut probe: Option<&mut Probe<'_, '_>>,
    ) -> (Vec<ExpansionToken<'a>>, bool) {
        let mut out = Vec::new();
        let mut unfinished = false;
        while self.stopped.borrow().is_none()
            && let Some(mut token) = pending.pop_front()
        {
            if token.text == "defined" && self.condition.get() {
                // Keep the identifier read by `defined` unexpanded until `resolve_defined` runs.
                out.push(token);
                let mut open = false;
                while let Some(next) = pending.pop_front() {
                    let done = if next.blank() {
                        false
                    } else if next.text == "(" && !open {
                        open = true;
                        false
                    } else {
                        !open || next.text == ")"
                    };
                    out.push(next);
                    if done {
                        break;
                    }
                }
                continue;
            }
            let Some((name, m)) = self.map.get_key_value(token.text.as_str()) else {
                out.push(token);
                continue;
            };
            let id = MacroId(name);
            if token.hidden.contains(&id) {
                out.push(token);
                continue;
            }
            let mut hidden = std::mem::take(&mut token.hidden);
            let mut body = match &m.params {
                None => {
                    if !self.charge(m.body.len().max(1)) {
                        break;
                    }
                    #[cfg(test)]
                    WorkStats::add(&self.stats.body_bytes, m.body.len());
                    let raw = expansion_tokens(&m.body);
                    if m.body.contains("##") {
                        self.paste_tokens(raw)
                    } else {
                        raw
                    }
                }
                Some(params) => {
                    let (args, used) = match self.arguments(&mut pending, probe.as_deref_mut()) {
                        Call::Absent => {
                            token.hidden = hidden;
                            out.push(token);
                            continue;
                        }
                        Call::Unclosed => {
                            unfinished = true;
                            token.hidden = hidden;
                            out.push(token);
                            continue;
                        }
                        Call::Stopped => break,
                        Call::Complete { args, used } => (args, used),
                    };
                    let empty = args.len() == 1 && args[0].is_empty();
                    if args.len() != params.len() && !(empty && params.is_empty()) {
                        if self.charge(name.len()) {
                            self.stop(Stop::Arguments(name.clone()));
                        }
                        break;
                    }
                    if let Some(close) = pending.get(used - 1) {
                        if !self.charge(intersection_cost(&hidden, &close.hidden)) {
                            break;
                        }
                        hidden.retain(|h| close.hidden.contains(h));
                    }
                    let body = self.substitute(params, &args, &pending, &m.body);
                    pending.drain(..used);
                    body
                }
            };
            if !body.is_empty() {
                hidden.push(id);
            }
            for token in &mut body {
                if !self.charge(
                    hidden
                        .len()
                        .saturating_add(intersection_cost(&hidden, &token.hidden)),
                ) {
                    break;
                }
                let inherited = token.hidden.len();
                for &id in &hidden {
                    if !token.hidden[..inherited].contains(&id) {
                        token.hidden.push(id);
                    }
                }
            }
            if self.stopped.borrow().is_none() {
                for token in body.into_iter().rev() {
                    pending.push_front(token);
                }
            }
        }
        (out, unfinished)
    }

    fn arguments<'a>(
        &self,
        pending: &mut VecDeque<ExpansionToken<'a>>,
        mut probe: Option<&mut Probe<'_, '_>>,
    ) -> Call {
        let mut index = 0;
        loop {
            let Some(t) = pending.get(index) else {
                if let Some(probe) = probe.as_deref_mut()
                    && probe.has_call_start()
                    && probe.append(pending, self)
                {
                    continue;
                }
                return Call::Absent;
            };
            if !self.charge(1) {
                return Call::Stopped;
            }
            #[cfg(test)]
            WorkStats::add(&self.stats.argument_visits, 1);
            index += 1;
            if !t.blank() {
                if t.text != "(" {
                    return Call::Absent;
                }
                break;
            }
        }

        let mut depth = 0;
        let mut args = Vec::new();
        let mut arg = index..index;
        loop {
            let Some(t) = pending.get(index) else {
                if let Some(probe) = probe.as_deref_mut()
                    && probe.append(pending, self)
                {
                    continue;
                }
                return Call::Unclosed;
            };
            if !self.charge(1) {
                return Call::Stopped;
            }
            #[cfg(test)]
            WorkStats::add(&self.stats.argument_visits, 1);
            if t.text == "(" {
                depth += 1;
            } else if t.text == ")" {
                if depth == 0 {
                    args.push(arg);
                    return Call::Complete {
                        args,
                        used: index + 1,
                    };
                }
                depth -= 1;
            } else if t.blank() || (t.text == "," && depth == 0) {
                if !t.blank() {
                    args.push(arg);
                    arg = index + 1..index + 1;
                }
                index += 1;
                continue;
            }
            if arg.is_empty() {
                arg.start = index;
            }
            index += 1;
            arg.end = index;
        }
    }

    fn substitute<'a>(
        &'a self,
        params: &[String],
        args: &[Range<usize>],
        pending: &VecDeque<ExpansionToken<'a>>,
        body: &str,
    ) -> VecDeque<ExpansionToken<'a>> {
        if !self.charge(body.len().max(1)) {
            return VecDeque::new();
        }
        #[cfg(test)]
        WorkStats::add(&self.stats.body_bytes, body.len());
        let mut indices = BTreeMap::new();
        for (i, param) in params.iter().enumerate() {
            if !self.charge(param.len()) {
                return VecDeque::new();
            }
            indices.entry(param.as_str()).or_insert(i);
        }
        let mut out = VecDeque::new();
        let mut previous = "";
        let mut next = tokens(body).peekable();
        while let Some((kind, token)) = next.next() {
            if matches!(kind, PpToken::Whitespace) {
                out.push_back(ExpansionToken::new(token));
                continue;
            }
            if let Some(&i) = indices.get(token) {
                let arg = &args[i];
                let lhs_paste = previous == "##";
                let whitespace = match next.peek() {
                    Some((PpToken::Whitespace, whitespace)) => Some(*whitespace),
                    Some((
                        PpToken::Ident | PpToken::Number(_) | PpToken::Punct(_) | PpToken::Other,
                        _,
                    ))
                    | None => None,
                };
                if whitespace.is_some() {
                    next.next();
                }
                let rhs_paste = next.peek().is_some_and(|(_, token)| *token == "##");
                let mut copied = VecDeque::new();
                for token in pending.range(arg.clone()) {
                    if !self.charge(token.text.len().max(1) + token.hidden.len()) {
                        return VecDeque::new();
                    }
                    #[cfg(test)]
                    WorkStats::add(&self.stats.argument_bytes_copied, token.text.len());
                    copied.push_back(token.clone());
                }
                if lhs_paste || rhs_paste {
                    if copied.is_empty() {
                        // Placeholder stops an empty paste operand from swallowing its neighbor.
                        if !self.charge(1) {
                            return VecDeque::new();
                        }
                        #[cfg(test)]
                        WorkStats::add(&self.stats.placeholders, 1);
                        out.push_back(ExpansionToken::new(""));
                    } else {
                        out.append(&mut copied);
                    }
                } else if self.deeper() {
                    out.extend(self.expand_tokens(copied, None).0);
                    self.depth.set(self.depth.get().saturating_sub(1));
                    if self.stopped.borrow().is_some() {
                        return VecDeque::new();
                    }
                } else {
                    return VecDeque::new();
                }
                if let Some(whitespace) = whitespace {
                    out.push_back(ExpansionToken::new(whitespace));
                }
            } else {
                out.push_back(ExpansionToken::new(token));
            }
            previous = token;
        }
        self.paste_tokens(out)
    }

    fn paste_tokens<'a>(
        &self,
        tokens: VecDeque<ExpansionToken<'a>>,
    ) -> VecDeque<ExpansionToken<'a>> {
        let mut joined: Vec<(ExpansionToken<'a>, bool)> = Vec::new();
        let mut paste = false;
        for token in tokens {
            if token.text == "##" {
                while joined.last().is_some_and(|(token, _)| token.blank()) {
                    joined.pop();
                }
                paste = true;
            } else if paste && token.blank() {
                continue;
            } else {
                if paste && let Some((left, relex)) = joined.last_mut() {
                    // An empty operand leaves the other token and its blue-paint set intact.
                    if left.text.is_empty() {
                        *left = token;
                    } else if !token.text.is_empty() {
                        if !self.charge(
                            token
                                .text
                                .len()
                                .saturating_add(intersection_cost(&left.hidden, &token.hidden)),
                        ) {
                            return VecDeque::new();
                        }
                        #[cfg(test)]
                        WorkStats::add(&self.stats.paste_bytes, token.text.len());
                        left.text.push_str(&token.text);
                        left.hidden.retain(|id| token.hidden.contains(id));
                        *relex = true;
                    }
                } else {
                    joined.push((token, false));
                }
                paste = false;
            }
        }
        let mut out = VecDeque::new();
        for (token, relex) in joined {
            if token.text.is_empty() {
                continue;
            }
            if !relex {
                out.push_back(token);
                continue;
            }
            if !self.charge(token.text.len()) {
                return VecDeque::new();
            }
            #[cfg(test)]
            WorkStats::add(&self.stats.paste_bytes, token.text.len());
            // Split multi-token pastes (e.g. `name ## (`) so the prefix can still call a macro.
            let mut parts = self::tokens(&token.text);
            let Some((_, first)) = parts.next() else {
                continue;
            };
            if first.len() == token.text.len() {
                drop(parts);
                out.push_back(token);
                continue;
            }
            for text in std::iter::once(first).chain(parts.map(|(_, text)| text)) {
                if !self.charge(text.len() + token.hidden.len()) {
                    return VecDeque::new();
                }
                out.push_back(ExpansionToken {
                    text: text.into(),
                    hidden: token.hidden.clone(),
                });
            }
        }
        out
    }
}

enum Call {
    Absent,
    Unclosed,
    Stopped,
    Complete {
        args: Vec<Range<usize>>,
        used: usize,
    },
}

struct Probe<'a, 'b> {
    upcoming: &'b dyn Fn(usize) -> Option<&'a str>,
    taken: usize,
    max_extra: usize,
    hit_cap: bool,
}

impl Probe<'_, '_> {
    fn has_call_start(&self) -> bool {
        let mut index = self.taken;
        while let Some(line) = (self.upcoming)(index) {
            let text = line.trim_start_matches(is_whitespace);
            if !text.is_empty() {
                return text.starts_with('(');
            }
            index += 1;
        }
        false
    }

    fn append<'a>(&mut self, pending: &mut VecDeque<ExpansionToken<'a>>, macros: &Macros) -> bool {
        let Some(line) = (self.upcoming)(self.taken) else {
            return false;
        };
        if is_directive(line) {
            return false;
        }
        if self.taken >= self.max_extra {
            self.hit_cap = true;
            macros.stop(Stop::Work);
            return false;
        }
        pending.push_back(ExpansionToken::new(" "));
        pending.extend(expansion_tokens(line));
        self.taken += 1;
        true
    }
}

fn is_directive(line: &str) -> bool {
    trim_directive_padding(line).starts_with('#')
}

#[derive(Clone, Copy)]
struct MacroId<'a>(&'a str);

impl PartialEq for MacroId<'_> {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.0, other.0)
    }
}

fn intersection_cost(a: &[MacroId<'_>], b: &[MacroId<'_>]) -> usize {
    a.len().saturating_mul(b.len().max(1))
}

fn parse_macro_params(raw: &str) -> Result<Vec<String>, String> {
    if raw.trim_matches(is_whitespace).is_empty() {
        return Ok(Vec::new());
    }
    let mut params = Vec::new();
    for part in raw.split(',') {
        let p = part.trim_matches(is_whitespace);
        if !is_valid_ident(p) {
            return Err(format!("invalid macro parameter `{p}`"));
        }
        params.push(p.to_owned());
    }
    Ok(params)
}

fn validate_paste_ends(body: &str) -> Result<(), String> {
    let mut non_blank = tokens(body)
        .filter(|(kind, _)| !matches!(kind, PpToken::Whitespace))
        .map(|(_, text)| text);
    let first = non_blank.next();
    let last = non_blank.last().or(first);
    if first == Some("##") || last == Some("##") {
        return Err("`##` cannot appear at either end of a macro expansion".into());
    }
    Ok(())
}

#[derive(Clone)]
struct ExpansionToken<'a> {
    text: String,
    hidden: Vec<MacroId<'a>>,
}

impl ExpansionToken<'_> {
    fn new(text: &str) -> Self {
        Self {
            text: text.into(),
            hidden: Vec::new(),
        }
    }

    fn blank(&self) -> bool {
        self.text
            .as_bytes()
            .first()
            .is_some_and(|&b| is_glsl_whitespace(b))
    }
}

fn expansion_tokens<'a>(text: &str) -> VecDeque<ExpansionToken<'a>> {
    tokens(text)
        .map(|(_, spelling)| ExpansionToken::new(spelling))
        .collect()
}

pub fn lex(text: &str) -> Vec<&str> {
    tokens(text).map(|(_, spelling)| spelling).collect()
}

pub(super) enum PpToken<'a> {
    Ident,
    Number(NumberLexeme<'a>),
    Punct(TokenKind),
    Whitespace,
    Other,
}

pub(super) fn tokens(mut rest: &str) -> impl Iterator<Item = (PpToken<'_>, &str)> {
    std::iter::from_fn(move || {
        let bytes = rest.as_bytes();
        let &first = bytes.first()?;
        // WARN(spec-reading): use GLSL numeric boundaries but defer validation of numeric fragments until use, GLSL 4.60 §3.1, §3.3 & §4.1.3–4.
        let (kind, width) = if lex_ident_start(first) {
            (
                PpToken::Ident,
                bytes.iter().take_while(|&&b| lex_ident_continue(b)).count(),
            )
        } else if let Some((width, number)) = scan_number(rest) {
            (PpToken::Number(number), width)
        } else if is_glsl_whitespace(first) {
            (
                PpToken::Whitespace,
                bytes.iter().take_while(|&&b| is_glsl_whitespace(b)).count(),
            )
        } else if rest.starts_with("##") {
            (PpToken::Other, 2)
        } else if let Some((kind, width)) =
            match_punct(first, bytes.get(1).copied(), bytes.get(2).copied())
        {
            (PpToken::Punct(kind), width)
        } else {
            (PpToken::Other, rest.chars().next()?.len_utf8())
        };
        let (spelling, tail) = rest.split_at(width);
        rest = tail;
        Some((kind, spelling))
    })
}

pub(super) fn tokens_alike(a: &str, b: &str) -> bool {
    fn non_blank(text: &str) -> impl Iterator<Item = &str> {
        tokens(text)
            .filter(|(kind, _)| !matches!(kind, PpToken::Whitespace))
            .map(|(_, spelling)| spelling)
    }
    non_blank(a).eq(non_blank(b))
}

pub(super) fn is_valid_ident(text: &str) -> bool {
    text.starts_with(is_ident_start) && text.chars().all(is_ident)
}

pub fn is_ident_start(c: char) -> bool {
    u8::try_from(u32::from(c)).is_ok_and(lex_ident_start)
}

pub fn is_ident(c: char) -> bool {
    u8::try_from(u32::from(c)).is_ok_and(lex_ident_continue)
}

pub(super) fn is_whitespace(c: char) -> bool {
    u8::try_from(u32::from(c)).is_ok_and(is_glsl_whitespace)
}

pub(super) fn trim_directive_padding(text: &str) -> &str {
    // WARN(spec-reading): only space and horizontal tab can pad a directive’s number sign, GLSL 4.60 §3.3.
    text.trim_start_matches([' ', '\t'])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boundary_macros() -> Macros {
        let mut macros = Macros::default();
        macros.define_function("OFFSET", vec!["x".into()], "((x) + 3)");
        macros.define("ROUTE", "OFFSET");
        macros.define_function("SELECT", vec![], "ROUTE");
        macros.define_function("PASS", vec!["x".into()], "x");
        macros.define_function("CAT", vec!["a".into(), "b".into()], "a ## b");
        macros
    }

    fn compact(text: &str) -> String {
        text.split_whitespace().collect()
    }

    #[test]
    fn expansion_replaces_whole_words_and_stops_on_recursion() {
        let mut m = Macros::default();
        m.define("RES", "SIZE");
        m.define("SIZE", "512");
        m.define("LOOP", "LOOP + 1");
        assert_eq!(m.expand("RES RES 0.5"), "512 512 0.5");
        assert_eq!(
            m.expand("RESOLUTION colortex4 LOOP"),
            "RESOLUTION colortex4 LOOP + 1"
        );
        m.define("e5", "x");
        assert_eq!(m.expand("1e5"), "1e5");
    }

    #[test]
    fn hex_digits_do_not_absorb_signs_and_macro_names() {
        let mut macros = Macros::default();
        macros.define("N", "4");
        assert_eq!(macros.expand("0x1e+N 0x1E-N"), "0x1e+4 0x1E-4");
    }

    #[test]
    fn second_dot_starts_a_separate_token() {
        let mut macros = Macros::default();
        macros.define("FOO", "xy");
        assert_eq!(macros.expand("1.0.FOO"), "1.0.xy");
        assert_eq!(lex("1.0.2"), ["1.0", ".2"]);
    }

    #[test]
    fn macro_replacements_keep_glsl_punctuators_whole() {
        let mut macros = Macros::default();
        macros.define_line("F a < = b").unwrap();
        assert_eq!(macros.defines_alike("F a <= b"), Some(false));
        assert_eq!(macros.defines_alike("F a   <  = b"), Some(true));
        assert_eq!(lex("a>>=b^^c<=d"), ["a", ">>=", "b", "^^", "c", "<=", "d"]);
    }

    #[test]
    fn vertical_tab_joins_glsl_whitespace_runs() {
        assert_eq!(lex("a \x0b\t b"), ["a", " \x0b\t ", "b"]);
    }

    #[test]
    fn numeric_fragments_are_valid_token_paste_operands() {
        let macros = boundary_macros();
        assert_eq!(
            macros.try_expand("CAT(0x, 10) CAT(1e+, 3)"),
            Ok("0x10 1e+3".into())
        );
    }

    #[test]
    fn function_like_macros_take_arguments_and_paste() {
        let mut m = Macros::default();
        m.define("N", "4");
        m.define_function("SQ", vec!["x".into()], "((x) * (x))");
        m.define_function("CAT", vec!["a".into(), "b".into()], "a ## b");
        m.define_function("PI", vec![], "3.14");
        m.define("OBJ_PASTE", "foo ## bar");
        m.define("foobar", "99");
        assert_eq!(m.expand("SQ(N + 1)"), "((4 + 1) * (4 + 1))");
        assert_eq!(m.expand("SQ(min(N, 2))"), "((min(4, 2)) * (min(4, 2)))");
        assert_eq!(m.expand("CAT(N, 2) CAT(col, ortex4)"), "N2 colortex4");
        assert_eq!(m.expand("PI() SQ SQ(1"), "3.14 SQ SQ(1");
        assert_eq!(m.expand("OBJ_PASTE"), "99");
        assert_eq!(m.get("SQ"), None);
        assert_eq!(m.get("N"), Some("4"));
    }

    #[test]
    fn callable_macro_boundary_aliases_and_rescan() {
        let macros = boundary_macros();
        assert_eq!(macros.expand("ROUTE(9)"), "((9) + 3)");
        for (source, expected) in [
            ("SELECT()(4)", "((4) + 3)"),
            ("PASS(ROUTE)(OFFSET(2))", "((((2) + 3)) + 3)"),
            ("CAT(OFF, SET)(6)", "((6) + 3)"),
            ("PASS(PASS(ROUTE))(1)", "((1) + 3)"),
            ("PASS(ROUTE(2))", "((2) + 3)"),
            ("CAT(, ROUTE)(3)", "((3) + 3)"),
            ("CAT(ROUTE, )(3)", "((3) + 3)"),
            ("PASS(SELECT())(5)", "((5) + 3)"),
        ] {
            assert_eq!(
                compact(&macros.expand(source)),
                compact(expected),
                "{source}"
            );
        }
    }

    #[test]
    fn callable_macro_boundary_blue_paint_and_empty_paste() {
        let mut macros = boundary_macros();
        macros.define("NAME", "FUNC");
        macros.define_function("FUNC", vec!["x".into()], "NAME");
        macros.define_function("SELF", vec!["x".into()], "x SELF");
        macros.define("LEFT", "RIGHT");
        macros.define("RIGHT", "LEFT");
        macros.define("OPEN", "(");
        macros.define_function("SPIN", vec![], "SPIN");
        macros.define_function("KEEP_LEFT", vec!["x".into()], "CAT(x, )");
        macros.define_function("KEEP_RIGHT", vec!["x".into()], "CAT(, x)");
        for (source, expected) in [
            ("NAME(1)(2)", "FUNC(2)"),
            ("PASS(NAME)(1)(2)", "FUNC(2)"),
            ("CAT(FU, NC)(1)(2)", "FUNC(2)"),
            ("SELF(SELF)(3)", "SELF SELF(3)"),
            ("PASS(SELF(2))(3)", "2 SELF(3)"),
            ("LEFT(8)", "LEFT(8)"),
            ("PASS(PASS)(6)", "PASS(6)"),
            ("ROUTE(1) ROUTE(2)", "((1) + 3) ((2) + 3)"),
            ("KEEP_LEFT(SPIN())()", "SPIN()"),
            ("KEEP_RIGHT(SPIN())()", "SPIN()"),
            ("OFFSET ROUTE suffix(5)", "OFFSET OFFSET suffix(5)"),
            ("ROUTE + (7)", "OFFSET + (7)"),
            ("ROUTE(1", "OFFSET(1"),
            ("OFFSET OPEN 7)", "OFFSET ( 7)"),
            ("ROUTE_suffix(7)", "ROUTE_suffix(7)"),
        ] {
            assert_eq!(macros.expand(source), expected, "{source}");
        }
    }

    #[test]
    fn join_call_spans_lines_and_respects_directives_and_limit() {
        let mut macros = Macros::default();
        macros.define("ROUTE", "OFFSET");
        macros.define_function("OFFSET", vec!["x".into()], "x");

        let mut line = "ROUTE".to_owned();
        let taken = macros.join_call(&mut line, &["", "(9)", "float after;"], 0);
        assert_eq!(taken, 2);
        assert_eq!(macros.expand(&line).trim_matches(is_whitespace), "9");

        let mut dir_line = "ROUTE(".to_owned();
        let dir_taken = macros.join_call(&mut dir_line, &["#define VALUE 9", "VALUE", ")"], 0);
        assert_eq!(dir_taken, 0);

        let mut long_line = "OFFSET(".to_owned();
        let many: Vec<&str> = vec!["1 +"; MAX_CALL_LINES + 10];
        let capped = macros.join_call(&mut long_line, &many, 0);
        assert_eq!(capped, MAX_CALL_LINES - 1);
        assert_eq!(macros.stopped(), Some(Stop::Work));

        let mut exact_line = "OFFSET(".to_owned();
        let mut exact_upcoming: Vec<&str> = vec!["1 +"; MAX_CALL_LINES - 2];
        exact_upcoming.push("1)");
        exact_upcoming.push("float after;");
        let exact_taken = macros.join_call(&mut exact_line, &exact_upcoming, 0);
        assert_eq!(exact_taken, MAX_CALL_LINES - 1);
        assert_eq!(macros.stopped(), None);
    }

    #[test]
    fn default_mode_and_lenient_preprocess_reject_wrong_macro_arity() {
        let mut macros = Macros::default();
        macros.define_line("ADD(a, b) ((a) + (b))").unwrap();
        assert!(macros.try_expand("ADD(1.0, 2.0, 3.0)").is_err());
        assert_eq!(macros.stopped(), Some(Stop::Arguments("ADD".into())));
        assert!(macros.try_expand("ADD(1.0)").is_err());
        assert_eq!(macros.stopped(), Some(Stop::Arguments("ADD".into())));
        assert_eq!(
            macros.try_expand("ADD(1.0, 2.0)"),
            Ok("((1.0) + (2.0))".into())
        );

        let dialect = crate::pp::DialectPolicy {
            lenient_conditionals: true,
            ..crate::pp::DialectPolicy::default()
        };
        let limits = crate::limits::Limits::default();
        let err = crate::preprocess_stage(
            &crate::pp::PreprocessInput {
                stage: crate::stage::StageKind::Fragment,
                file: "test.fsh",
                dir: "",
                source: "#version 450\n#define ADD(a,b) ((a)+(b))\nvoid main() { float x = ADD(1.0, 2.0, 3.0); }\n",
                defines: &[],
                dialect: &dialect,
                limits: &limits,
            },
            &crate::pp::NoIncludes,
        )
        .unwrap_err();
        assert!(err.diagnostics.iter().any(|d| {
            d.severity == crate::diag::Severity::Error
                && d.code == crate::diag::DiagCode::PreprocessorSyntax
                && d.line == 3
                && d.message.contains("ADD")
        }));
    }

    #[test]
    fn define_line_rejects_invalid_params_names_and_edge_pastes() {
        let mut macros = Macros::default();
        for bad in [
            "",
            "123 foo",
            "F(a, , b) a + b",
            "F(a, ) a",
            "F(a, ...) a",
            "BAD ## a",
            "BAD a ##",
            "BAD(a) ## a",
            "BAD(a) a ##",
        ] {
            assert!(macros.define_line(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn checked_mode_enforces_work_arity_and_definitions() {
        let mut m = Macros::checked(5 * 2050);
        m.define("W", "1.0");
        let line = vec!["W"; 2050].join(" + ");
        assert_eq!(m.expand(&line), vec!["1.0"; 2050].join(" + "));
        assert_eq!(m.stopped(), None);

        let mut exp = Macros::checked(10_000);
        exp.define("M0", "x");
        for n in 1..40 {
            exp.define(format!("M{n}"), format!("M{} M{}", n - 1, n - 1));
        }
        exp.expand("M39");
        assert_eq!(exp.stopped(), Some(Stop::Work));

        let mut copies = Macros::checked(100_000);
        copies.define_function("F", vec!["x".into()], &vec!["x"; 20_000].join(" "));
        let argument = vec!["a"; 20_000].join(" ");
        copies.expand(&format!("F({argument})"));
        assert_eq!(copies.stopped(), Some(Stop::Work));

        let mut probe = Macros::checked(100_000);
        probe.define_function("G", vec!["x".into()], "x");
        probe.define("M0", "y");
        for n in 1..=14 {
            probe.define(format!("M{n}"), format!("M{} M{}", n - 1, n - 1));
        }
        let lines: Vec<&str> = ["G(M14", ")"].repeat(100);
        let mut n = 0;
        while n < lines.len() && probe.stopped().is_none() {
            let mut line = lines[n].to_owned();
            n += 1 + probe.join_call(&mut line, &lines[n + 1..], 0);
        }
        assert_eq!(probe.stopped(), Some(Stop::Work));

        let mut arity = Macros::checked(1000);
        arity.define_line("TWO(a, b) a + b").unwrap();
        arity.define_line("ZERO() 1").unwrap();
        assert_eq!(arity.try_expand("ZERO()"), Ok("1".into()));
        assert_eq!(arity.defines_alike("TWO(a, b) a+b"), Some(true));
        assert_eq!(arity.defines_alike("TWO(a, b) a - b"), Some(false));
        assert_eq!(arity.defines_alike(""), None);
        assert!(arity.mentions("TWO", "b"));
        assert_eq!(arity.names().collect::<Vec<_>>(), vec!["TWO", "ZERO"]);
        assert!(arity.try_expand("TWO(1)").is_err());
        assert_eq!(arity.stopped(), Some(Stop::Arguments("TWO".into())));
    }

    #[test]
    fn argument_nesting_to_bound_fits_small_thread() {
        let nested = |depth: usize| format!("{}5{}", "F(".repeat(depth), ")".repeat(depth));
        let (deepest, past, condition, after) = std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(move || {
                let mut m = Macros::default();
                m.define_function("F", vec!["x".into()], "x");
                (
                    m.try_expand(&nested(MAX_ARGUMENT_DEPTH)),
                    m.try_expand(&nested(400)),
                    m.expand_condition(&nested(MAX_ARGUMENT_DEPTH + 1)),
                    m.try_expand("F(2)"),
                )
            })
            .unwrap()
            .join()
            .unwrap();
        let why = calls_too_deep();
        assert_eq!(deepest, Ok("5".into()));
        assert_eq!(past, Err(why.clone()));
        assert_eq!(condition, Err(why));
        assert_eq!(after, Ok("2".into()));
    }

    #[test]
    fn lenient_mode_enforces_work_limit_without_sticky_depth_or_arity() {
        let mut bomb = Macros::lenient(10_000);
        bomb.define("M0", "1");
        for n in 1..40 {
            bomb.define(format!("M{n}"), format!("M{} M{}", n - 1, n - 1));
        }
        let err = bomb.try_expand("M39").unwrap_err();
        assert_eq!(bomb.stopped(), Some(Stop::Work));
        assert!(err.contains("work limit"), "{err}");
        // Exhausted work budget stays sticky across subsequent expansions.
        assert!(bomb.try_expand("M0").is_err());
        assert_eq!(bomb.stopped(), Some(Stop::Work));

        let mut cond_bomb = Macros::lenient(10_000);
        cond_bomb.define("M0", "1");
        for n in 1..40 {
            cond_bomb.define(format!("M{n}"), format!("M{} + M{}", n - 1, n - 1));
        }
        assert!(crate::pp::condition::eval_condition("M39", &cond_bomb).is_err());
        assert_eq!(cond_bomb.stopped(), Some(Stop::Work));

        let mut probe = Macros::lenient(100_000);
        probe.define_function("G", vec!["x".into()], "x");
        probe.define("M0", "y");
        for n in 1..=14 {
            probe.define(format!("M{n}"), format!("M{} M{}", n - 1, n - 1));
        }
        let lines: Vec<&str> = ["G(M14", ")"].repeat(100);
        let mut n = 0;
        while n < lines.len() && probe.stopped().is_none() {
            let mut line = lines[n].to_owned();
            n += 1 + probe.join_call(&mut line, &lines[n + 1..], 0);
        }
        assert_eq!(probe.stopped(), Some(Stop::Work));

        // Non-work stops recover on the next expansion in lenient mode.
        let mut recoverable = Macros::lenient(10_000);
        recoverable.define_function("F", vec!["x".into()], "x");
        assert!(recoverable.try_expand("F(1, 2)").is_err());
        assert_eq!(recoverable.stopped(), Some(Stop::Arguments("F".into())));
        assert_eq!(recoverable.try_expand("F(7)"), Ok("7".into()));
        assert_eq!(recoverable.stopped(), None);
    }
}
