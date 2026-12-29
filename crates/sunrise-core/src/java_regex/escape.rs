//! The `\` escapes of `java.util.regex.Pattern`.
use super::class::{Pred, PredId};
use super::node::Op;
use super::parser::Parser;
use super::property::{self, ASCII_DIGIT, ASCII_SPACE, ASCII_WORD};
use super::source::{CASE_INSENSITIVE, UNICODE_CLASSES, UNIX_LINES, is};
use super::{SyntaxError, unicode};
use crate::java_string::to_lower_char;

/// What one `\` escape stands for.
pub(super) enum Escape {
    Char(u32),
    Class(PredId),
    Node(Op),
    /// Not a character, and the caller only wanted characters.
    Skipped,
}

fn is_vertical_space(cp: u32) -> bool {
    matches!(cp, 0x0A..=0x0D | 0x85 | 0x2028 | 0x2029)
}

fn is_horizontal_space(cp: u32) -> bool {
    matches!(
        cp,
        0x09 | 0x20 | 0xA0 | 0x1680 | 0x180E | 0x2000..=0x200A | 0x202F | 0x205F | 0x3000
    )
}

impl Parser {
    /// `Pattern.escape`, from the backslash; without `create` only characters are of use.
    pub(super) fn escape(
        &mut self,
        in_class: bool,
        create: bool,
        is_range: bool,
    ) -> Result<Escape, SyntaxError> {
        let ch = self.source.skip();
        let Some(letter) = char::from_u32(ch).filter(char::is_ascii_alphanumeric) else {
            return Ok(Escape::Char(ch));
        };
        let literal = match letter {
            '0' => self.source.octal()?,
            'N' => self.source.named_character()?,
            'a' => 0x07,
            'c' => self.source.control()?,
            'e' => 0x1B,
            'f' => 0x0C,
            'n' => 0x0A,
            'r' => 0x0D,
            't' => 0x09,
            'u' => self.source.unicode_escape()?,
            'v' if is_range => 0x0B,
            'x' => self.source.hexadecimal()?,
            _ => {
                if let Some(class) = self.shorthand(letter) {
                    return Ok(if create {
                        let class = self.preds.push(class);
                        Escape::Class(if letter.is_ascii_uppercase() {
                            self.preds.push(Pred::Not(class))
                        } else {
                            class
                        })
                    } else {
                        Escape::Skipped
                    });
                }
                if in_class {
                    return Err(self.source.error("Illegal/unsupported escape sequence"));
                }
                return self.node_escape(letter, create);
            }
        };
        Ok(Escape::Char(literal))
    }

    /// The class of `\d`, `\h`, `\s`, `\v` or `\w`, for either case of `letter`.
    fn shorthand(&self, letter: char) -> Option<Pred> {
        let unicode = self.source.has(UNICODE_CLASSES);
        Some(match to_lower_char(letter) {
            'd' if unicode => Pred::Category(unicode::DECIMAL_DIGIT),
            'd' => ASCII_DIGIT,
            'h' => Pred::Test(is_horizontal_space),
            's' if unicode => Pred::Test(unicode::is_white_space),
            's' => ASCII_SPACE,
            'v' => Pred::Test(is_vertical_space),
            'w' if unicode => Pred::Test(unicode::is_word),
            'w' => ASCII_WORD,
            _ => return None,
        })
    }

    /// The escapes that stand for a position, a back reference or more than one character.
    fn node_escape(&mut self, letter: char, create: bool) -> Result<Escape, SyntaxError> {
        let unicode = self.source.has(UNICODE_CLASSES);
        let op = match letter {
            'k' => {
                if !is(self.source.read(), '<') {
                    let message = "\\k is not followed by '<' for named capturing group";
                    return Err(self.source.error(message));
                }
                let first = self.source.read();
                let name = self.source.group_name(first)?;
                let Some(&group) = self.names.get(&name) else {
                    let message = format!("named capturing group <{name}> does not exist");
                    return Err(self.source.error(message));
                };
                if !create {
                    return Ok(Escape::Skipped);
                }
                self.back_references = true;
                Op::BackReference {
                    group,
                    fold: self.source.fold(),
                }
            }
            '1'..='9' | 'A' | 'B' | 'G' | 'R' | 'X' | 'Z' | 'b' | 'z' if !create => {
                return Ok(Escape::Skipped);
            }
            '1'..='9' => self.numbered_reference(u32::from(letter) - u32::from('0')),
            'A' | 'G' => Op::InputStart,
            'B' => Op::WordBoundary {
                negated: true,
                unicode,
            },
            'R' => Op::LineBreak,
            'X' => {
                self.unsupported("\\X");
                Op::Unsupported
            }
            'Z' => Op::LineEnd {
                multiline: false,
                unix: self.source.has(UNIX_LINES),
            },
            'b' if is(self.source.peek(), '{') && self.braced_boundary()? => {
                self.unsupported("\\b{g}");
                Op::InputStart
            }
            'b' => Op::WordBoundary {
                negated: false,
                unicode,
            },
            'z' => Op::InputEnd,
            _ => return Err(self.source.error("Illegal/unsupported escape sequence")),
        };
        Ok(Escape::Node(op))
    }

    /// Whether `{g}` follows `\b`, which otherwise leaves the brace to a quantifier.
    fn braced_boundary(&mut self) -> Result<bool, SyntaxError> {
        let brace = self.source.cursor;
        if is(self.source.skip(), 'g') {
            if is(self.source.read(), '}') {
                return Ok(true);
            }
            return Err(self.source.error("Illegal/unsupported escape sequence"));
        }
        self.source.cursor = brace;
        Ok(false)
    }

    /// `Pattern.ref`: takes further digits while a group of that number was opened.
    fn numbered_reference(&mut self, mut group: u32) -> Op {
        while let Some(digit) = char::from_u32(self.source.peek()).and_then(|c| c.to_digit(10)) {
            if group * 10 + digit >= self.program.groups {
                break;
            }
            group = group * 10 + digit;
            self.source.read();
        }
        self.back_references = true;
        Op::BackReference {
            group,
            fold: self.source.fold(),
        }
    }

    /// `\p` or `\P` at the cursor (`Pattern.family`); `None` leaves another escape unread.
    pub(super) fn property_escape(&mut self) -> Result<Option<PredId>, SyntaxError> {
        let letter = self.source.next_raw();
        if !is(letter, 'p') && !is(letter, 'P') {
            self.source.unread();
            return Ok(None);
        }
        let braced = is(self.source.next(), '{');
        if !braced {
            self.source.unread();
        }
        self.source.next();
        let name = if braced {
            let Some(name) = self.source.braced() else {
                return Err(self.source.error("Unclosed character family"));
            };
            if name.is_empty() {
                return Err(self.source.error("Empty character family"));
            }
            name
        } else {
            let ch = self.source.at(self.source.cursor);
            self.source.read();
            char::from_u32(ch).map_or_else(String::new, String::from)
        };
        let ignore_case = self.source.has(CASE_INSENSITIVE);
        let unicode = self.source.has(UNICODE_CLASSES);
        let Some(pred) = property::resolve(&name, ignore_case, unicode) else {
            let message = format!("Unknown character property name {{{name}}}");
            return Err(self.source.error(message));
        };
        let class = self.preds.push(pred);
        Ok(Some(if is(letter, 'P') {
            self.preds.push(Pred::Not(class))
        } else {
            class
        }))
    }
}
