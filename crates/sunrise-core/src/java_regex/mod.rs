//! `java.util.regex` for text a server sends: Java 25's syntax and prefix matching, within fixed limits.
use std::alloc::Layout;
use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

mod class;
mod escape;
mod lookup;
mod matcher;
mod node;
mod parser;
mod property;
mod property_tables;
mod source;
#[cfg(test)]
mod tests;
mod unicode;
mod unicode_tables;

use node::Program;

/// The most nodes and class items a pattern may compile to and still be used.
pub const MAX_NODES: usize = 8192;
/// The most steps one match may take.
pub const MAX_STEPS: u32 = 500_000;
/// The most compiled patterns kept, shared by the whole process.
pub const MAX_COMPILED: usize = 32;
/// The most patterns sharing one [`Reports`] that are logged one by one.
pub const MAX_REPORTS: u32 = 8;

/// Why `Pattern.compile` refuses a pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyntaxError {
    pub message: String,
    /// The code point index Java reports, in the pattern with its `\Q...\E` rewritten.
    pub index: usize,
}

impl fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} near index {}", self.message, self.index)
    }
}

impl std::error::Error for SyntaxError {}

/// Why a pattern Java accepts gave no answer here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchError {
    /// A construct this module parses but cannot match.
    Unsupported(&'static str),
    /// More than [`MAX_NODES`].
    TooLarge,
    /// More than [`MAX_STEPS`].
    StepLimit,
}

impl fmt::Display for MatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(what) => write!(f, "{what} is not supported"),
            Self::TooLarge => write!(f, "it compiles to more than {MAX_NODES} nodes"),
            Self::StepLimit => write!(f, "the match took more than {MAX_STEPS} steps"),
        }
    }
}

impl std::error::Error for MatchError {}

/// The failures of patterns that share a log, such as those of one server's command tree.
#[derive(Clone, Debug, Default)]
pub struct Reports(Arc<AtomicU32>);

/// What to log for a pattern that gave no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Report {
    Pattern,
    /// Only that this many patterns were left out of the log so far.
    LeftOut(u32),
}

struct Source {
    text: Box<str>,
    /// Why the pattern can never match, found when it was checked.
    refused: Option<MatchError>,
    reported: AtomicBool,
}

/// What one [`Pattern`] keeps on the heap besides its text; clones share both.
pub const PATTERN_DATA_LAYOUT: Layout = Layout::new::<Source>();

/// A pattern Java accepts. It holds its text; the compiled form is made on use and kept in a bounded cache.
#[derive(Clone)]
pub struct Pattern {
    source: Arc<Source>,
    reports: Option<Reports>,
}

impl Pattern {
    /// Checks `text` as `Pattern.compile` does.
    pub fn new(text: &str) -> Result<Self, SyntaxError> {
        let program = parser::parse(text)?;
        let too_large = program.nodes.len() + program.preds.len() > MAX_NODES;
        let refused = match program.unsupported {
            Some(what) => Some(MatchError::Unsupported(what)),
            None => too_large.then_some(MatchError::TooLarge),
        };
        Ok(Self {
            source: Arc::new(Source {
                text: text.into(),
                refused,
                reported: AtomicBool::new(false),
            }),
            reports: None,
        })
    }

    /// The same pattern, counting its failure among those of `reports`.
    pub fn reporting_to(self, reports: &Reports) -> Self {
        Self {
            reports: Some(reports.clone()),
            ..self
        }
    }

    pub fn as_str(&self) -> &str {
        &self.source.text
    }

    /// The end of the match at `start` (`Matcher.region(start, input.length()).lookingAt()`), in bytes.
    pub fn looking_at(&self, input: &str, start: usize) -> Result<Option<usize>, MatchError> {
        let program = compiled(&self.source)?;
        let mut units: Vec<u16> = input[..start].encode_utf16().collect();
        let from = units.len();
        units.extend(input[start..].encode_utf16());
        let Some(end) = matcher::looking_at(&program, &units, from)? else {
            return Ok(None);
        };
        let mut unit = from;
        let after = input[start..].char_indices().find(|(_, ch)| {
            let reached = unit >= end;
            unit += ch.len_utf16();
            reached
        });
        Ok(Some(after.map_or(input.len(), |(byte, _)| start + byte)))
    }

    /// What the caller has to log for a [`MatchError`], once per pattern and bounded by its [`Reports`].
    pub fn report(&self) -> Option<Report> {
        if self.source.reported.swap(true, Ordering::Relaxed) {
            return None;
        }
        let Some(Reports(failed)) = &self.reports else {
            return Some(Report::Pattern);
        };
        match failed.fetch_add(1, Ordering::Relaxed) {
            before if before < MAX_REPORTS => Some(Report::Pattern),
            before => {
                let left_out = before - MAX_REPORTS + 1;
                left_out
                    .is_power_of_two()
                    .then_some(Report::LeftOut(left_out))
            }
        }
    }
}

impl PartialEq for Pattern {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl fmt::Debug for Pattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Pattern").field(&self.as_str()).finish()
    }
}

/// The patterns used last, the latest first.
static RECENT: Mutex<VecDeque<(Arc<Source>, Arc<Program>)>> = Mutex::new(VecDeque::new());

/// The compiled form of `source`, kept until [`MAX_COMPILED`] others were used.
fn compiled(source: &Arc<Source>) -> Result<Arc<Program>, MatchError> {
    if let Some(refused) = source.refused {
        return Err(refused);
    }
    let mut recent = RECENT.lock().unwrap_or_else(PoisonError::into_inner);
    let entry = match recent.iter().position(|(kept, _)| kept.text == source.text) {
        Some(index) => recent.remove(index).expect("the index was just found"),
        None => {
            let program = parser::parse(&source.text).expect("a Pattern holds valid syntax");
            (Arc::clone(source), Arc::new(program))
        }
    };
    let program = Arc::clone(&entry.1);
    recent.truncate(MAX_COMPILED - 1);
    recent.push_front(entry);
    Ok(program)
}
