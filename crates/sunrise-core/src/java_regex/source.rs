//! The pattern text as `java.util.regex.Pattern` reads it: code points, a cursor and the active flags.
use super::SyntaxError;

pub(super) const CASE_INSENSITIVE: u8 = 1;
pub(super) const MULTILINE: u8 = 1 << 1;
pub(super) const DOTALL: u8 = 1 << 2;
pub(super) const UNIX_LINES: u8 = 1 << 3;
pub(super) const UNICODE_CASE: u8 = 1 << 4;
pub(super) const CANON_EQ: u8 = 1 << 5;
pub(super) const COMMENTS: u8 = 1 << 6;
pub(super) const UNICODE_CLASSES: u8 = 1 << 7;

/// How literals and back references compare characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fold {
    None,
    Ascii,
    Unicode,
}

pub(super) struct Source {
    /// The code points and two zeros, which Java's reads rely on.
    text: Vec<u32>,
    pub(super) len: usize,
    pub(super) cursor: usize,
    pub(super) flags: u8,
    /// Set by a read past the zeros, where Java throws `ArrayIndexOutOfBoundsException`.
    pub(super) overrun: bool,
    last_supplementary: Option<usize>,
}

/// Whether `ch` is the ASCII character `ascii`.
pub(super) fn is(ch: u32, ascii: char) -> bool {
    ch == ascii as u32
}

fn digit(ch: u32, radix: u32) -> Option<u32> {
    char::from_u32(ch).and_then(|c| c.to_digit(radix))
}

fn is_space(ch: u32) -> bool {
    matches!(ch, 0x09..=0x0D | 0x20)
}

impl Source {
    pub(super) fn new(pattern: &str) -> Self {
        let mut text = unquote(pattern.chars().map(u32::from).collect());
        let len = text.len();
        let last_supplementary = text.iter().rposition(|&cp| cp > 0xFFFF);
        text.extend([0, 0]);
        Self {
            text,
            len,
            cursor: 0,
            flags: 0,
            overrun: false,
            last_supplementary,
        }
    }

    pub(super) fn error(&self, message: impl Into<String>) -> SyntaxError {
        SyntaxError {
            message: message.into(),
            index: self.cursor.saturating_sub(1),
        }
    }

    pub(super) fn has(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }

    pub(super) fn fold(&self) -> Fold {
        match (self.has(CASE_INSENSITIVE), self.has(UNICODE_CASE)) {
            (false, _) => Fold::None,
            (true, false) => Fold::Ascii,
            (true, true) => Fold::Unicode,
        }
    }

    pub(super) fn at_end(&self) -> bool {
        self.cursor >= self.len
    }

    pub(super) fn supplementary_since(&self, start: usize) -> bool {
        self.last_supplementary.is_some_and(|last| last >= start)
    }

    pub(super) fn at(&mut self, index: usize) -> u32 {
        let ch = self.text.get(index).copied();
        self.overrun |= ch.is_none();
        ch.unwrap_or(0)
    }

    pub(super) fn peek(&mut self) -> u32 {
        let ch = self.at(self.cursor);
        self.settle(ch)
    }

    pub(super) fn next(&mut self) -> u32 {
        let ch = self.next_raw();
        self.settle(ch)
    }

    pub(super) fn next_raw(&mut self) -> u32 {
        self.cursor += 1;
        self.at(self.cursor)
    }

    pub(super) fn read(&mut self) -> u32 {
        let ch = self.peek();
        self.cursor += 1;
        ch
    }

    /// The character after the cursor, leaving the cursor behind it.
    pub(super) fn skip(&mut self) -> u32 {
        self.cursor += 2;
        self.at(self.cursor - 1)
    }

    pub(super) fn unread(&mut self) {
        self.cursor -= 1;
    }

    /// Moves the cursor from `ch` over the white space and comments that `(?x)` ignores.
    fn settle(&mut self, mut ch: u32) -> u32 {
        while self.has(COMMENTS) && (is_space(ch) || is(ch, '#')) {
            if is(ch, '#') {
                ch = self.next_raw();
                while ch != 0 && !self.is_line_separator(ch) {
                    ch = self.next_raw();
                }
                if ch == 0 && self.cursor > self.len {
                    self.cursor = self.len;
                    ch = self.at(self.cursor);
                }
            } else {
                ch = self.next_raw();
            }
        }
        ch
    }

    fn is_line_separator(&self, ch: u32) -> bool {
        is(ch, '\n') || (!self.has(UNIX_LINES) && matches!(ch, 0x0D | 0x85 | 0x2028 | 0x2029))
    }

    /// The text up to the closing brace, with the cursor behind it.
    pub(super) fn braced(&mut self) -> Option<String> {
        let start = self.cursor;
        self.text[self.len] = u32::from('}');
        while !is(self.read(), '}') && !self.overrun {}
        self.text[self.len] = 0;
        (self.cursor <= self.len && !self.overrun).then(|| {
            let name = &self.text[start..self.cursor - 1];
            name.iter().copied().filter_map(char::from_u32).collect()
        })
    }

    pub(super) fn group_name(&mut self, first: u32) -> Result<String, SyntaxError> {
        let ascii = |ch: u32| u8::try_from(ch).ok();
        if !ascii(first).is_some_and(|b| b.is_ascii_alphabetic()) {
            return Err(self.error("capturing group name does not start with a Latin letter"));
        }
        let mut name = String::new();
        let mut ch = first;
        while let Some(b) = ascii(ch).filter(u8::is_ascii_alphanumeric) {
            name.push(b.into());
            ch = self.read();
        }
        if !is(ch, '>') {
            return Err(self.error("named capturing group is missing trailing '>'"));
        }
        Ok(name)
    }

    pub(super) fn control(&mut self) -> Result<u32, SyntaxError> {
        if self.at_end() {
            return Err(self.error("Illegal control escape sequence"));
        }
        Ok(self.read() ^ 64)
    }

    pub(super) fn octal(&mut self) -> Result<u32, SyntaxError> {
        let first = self.read();
        let Some(first) = digit(first, 8) else {
            return Err(self.error("Illegal octal escape sequence"));
        };
        let second = self.read();
        let Some(second) = digit(second, 8) else {
            self.unread();
            return Ok(first);
        };
        let third = self.read();
        if let (Some(third), 0..=3) = (digit(third, 8), first) {
            return Ok(first * 64 + second * 8 + third);
        }
        self.unread();
        Ok(first * 8 + second)
    }

    pub(super) fn hexadecimal(&mut self) -> Result<u32, SyntaxError> {
        let first = self.read();
        if let Some(high) = digit(first, 16) {
            let second = self.read();
            if let Some(low) = digit(second, 16) {
                return Ok(high * 16 + low);
            }
        } else if is(first, '{') && digit(self.peek(), 16).is_some() {
            let mut value = 0;
            loop {
                let ch = self.read();
                let Some(next) = digit(ch, 16) else {
                    return if is(ch, '}') {
                        Ok(value)
                    } else {
                        Err(self.error("Unclosed hexadecimal escape sequence"))
                    };
                };
                value = value * 16 + next;
                if value > 0x10_FFFF {
                    return Err(self.error("Hexadecimal codepoint is too big"));
                }
            }
        }
        Err(self.error("Illegal hexadecimal escape sequence"))
    }

    fn unicode_unit(&mut self) -> Result<u32, SyntaxError> {
        let mut value = 0;
        for _ in 0..4 {
            let read = self.read();
            let Some(next) = digit(read, 16) else {
                return Err(self.error("Illegal Unicode escape sequence"));
            };
            value = value * 16 + next;
        }
        Ok(value)
    }

    pub(super) fn unicode_escape(&mut self) -> Result<u32, SyntaxError> {
        let high = self.unicode_unit()?;
        if matches!(high, 0xD800..=0xDBFF) {
            let after = self.cursor;
            if is(self.read(), '\\') && is(self.read(), 'u') {
                let low = self.unicode_unit()?;
                if matches!(low, 0xDC00..=0xDFFF) {
                    return Ok(0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00));
                }
            }
            self.cursor = after;
        }
        Ok(high)
    }

    pub(super) fn named_character(&mut self) -> Result<u32, SyntaxError> {
        if !is(self.read(), '{') {
            return Err(self.error("Illegal character name escape sequence"));
        }
        let start = self.cursor;
        while !is(self.read(), '}') {
            if self.at_end() {
                return Err(self.error("Unclosed character name escape sequence"));
            }
        }
        let name = &self.text[start..self.cursor - 1];
        let name: String = name.iter().copied().filter_map(char::from_u32).collect();
        crate::character_names::code_point_of(&name)
            .ok_or_else(|| self.error(format!("Unknown character name [{name}]")))
    }

    /// The decimal number whose first digit is `ch`, and the character read after it.
    pub(super) fn count(&mut self, mut ch: u32) -> Result<(i32, u32), SyntaxError> {
        let mut value = 0i32;
        while let Some(next) = digit(ch, 10) {
            value = value
                .checked_mul(10)
                .and_then(|value| value.checked_add(next as i32))
                .ok_or_else(|| self.error("Illegal repetition range"))?;
            ch = self.read();
        }
        Ok((value, ch))
    }
}

/// `Pattern.RemoveQEQuoting`: rewrites `\Q...\E` with an escape before each ASCII character that needs one.
fn unquote(text: Vec<u32>) -> Vec<u32> {
    let mut start = 0;
    while start + 1 < text.len() && !(is(text[start], '\\') && is(text[start + 1], 'Q')) {
        start += if is(text[start], '\\') { 2 } else { 1 };
    }
    if start + 1 >= text.len() {
        return text;
    }
    let mut out = text[..start].to_vec();
    let mut rest = text[start + 2..].iter().copied().peekable();
    let mut quoted = true;
    let mut begins = true;
    while let Some(ch) = rest.next() {
        let begun = std::mem::replace(&mut begins, false);
        let ascii = u8::try_from(ch).ok().filter(u8::is_ascii);
        if ascii.is_none_or(|b| b.is_ascii_alphabetic()) {
            out.push(ch);
        } else if ascii.is_some_and(|b| b.is_ascii_digit()) {
            if begun {
                out.extend("\\x3".chars().map(u32::from));
            }
            out.push(ch);
        } else if !is(ch, '\\') {
            if quoted {
                out.push(u32::from('\\'));
            }
            out.push(ch);
        } else if quoted {
            if rest.next_if(|&next| is(next, 'E')).is_some() {
                quoted = false;
            } else {
                out.extend([u32::from('\\'); 2]);
            }
        } else if rest.next_if(|&next| is(next, 'Q')).is_some() {
            quoted = true;
            begins = true;
        } else {
            out.push(ch);
            out.extend(rest.next());
        }
    }
    out
}
