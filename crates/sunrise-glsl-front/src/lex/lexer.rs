use crate::diag::{DiagCode, DiagnosticBag, DialectLeniency};
use crate::lex::keywords::lookup_keyword;
use crate::lex::{IntRadix, Token, TokenKind, TokenStream};
use crate::limits::Limits;
use crate::pp::{DialectPolicy, PreprocessedStage};
use crate::span::{SourceMap, Span};
use crate::stage::StageKind;

pub(crate) fn lex_stage(
    preprocessed: &PreprocessedStage,
    dialect: &DialectPolicy,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> TokenStream {
    lex_source(
        &preprocessed.text,
        Some(preprocessed.stage),
        Some(&preprocessed.source_map),
        dialect,
        limits,
        diags,
    )
}

pub(crate) fn lex_source(
    text: &str,
    stage: Option<StageKind>,
    source_map: Option<&SourceMap>,
    dialect: &DialectPolicy,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> TokenStream {
    let mut lexer = Lexer {
        text,
        bytes: text.as_bytes(),
        pos: 0,
        stage,
        source_map,
        dialect,
        limits,
        diags,
        tokens: Vec::new(),
    };
    lexer.run();
    TokenStream {
        tokens: lexer.tokens,
    }
}

struct Lexer<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
    stage: Option<StageKind>,
    source_map: Option<&'a SourceMap>,
    dialect: &'a DialectPolicy,
    limits: &'a Limits,
    diags: &'a mut DiagnosticBag,
    tokens: Vec<Token>,
}

impl Lexer<'_> {
    fn run(&mut self) {
        if self.limits.max_tokens == 0 {
            self.error(
                DiagCode::TokenLimitExceeded,
                Span::new(0, 0),
                "token limit exceeded",
            );
            return;
        }
        // Reserve one slot so the final Eof token always fits within limits.max_tokens.
        let non_eof_cap = self.limits.max_tokens.saturating_sub(1);
        let text = self.text;
        loop {
            self.skip_whitespace_and_comments();
            let Some(b) = self.peek() else {
                break;
            };
            let has_token_room = self.tokens.len() < non_eof_cap;
            let tok = if is_ident_start(b) {
                Some(self.lex_ident_or_keyword())
            } else if let Some((width, number)) = scan_number(&text[self.pos..]) {
                Some(self.lex_number(width, number, has_token_room))
            } else {
                self.lex_punct_or_invalid()
            };
            if let Some(tok) = tok {
                if !has_token_room {
                    self.error(
                        DiagCode::TokenLimitExceeded,
                        tok.span,
                        format!("token limit of {} exceeded", self.limits.max_tokens),
                    );
                    let eof_pos = tok.span.start;
                    self.tokens.push(Token {
                        kind: TokenKind::Eof,
                        span: Span::new(eof_pos, eof_pos),
                    });
                    return;
                }
                self.tokens.push(tok);
            }
        }
        let eof_pos = to_span_offset(self.pos);
        self.tokens.push(Token {
            kind: TokenKind::Eof,
            span: Span::new(eof_pos, eof_pos),
        });
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    #[inline]
    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.pos
            .checked_add(offset)
            .and_then(|idx| self.bytes.get(idx).copied())
    }

    #[inline]
    fn span(&self, start: usize, end: usize) -> Span {
        Span::new(to_span_offset(start), to_span_offset(end))
    }

    fn error(&mut self, code: DiagCode, span: Span, message: impl Into<String>) {
        self.diags
            .error(code, self.stage, self.source_map, Some(span), message);
    }

    fn skip_whitespace_and_comments(&mut self) {
        loop {
            while self.peek().is_some_and(is_glsl_whitespace) {
                self.pos += 1;
            }
            // WARN(spec-reading): UTF-8 characters are allowed inside // and /* */ comments and rejected outside comments, GLSL 4.60 §3.1 & §3.2
            if self.peek() == Some(b'/') && self.peek_at(1) == Some(b'/') {
                self.pos += 2;
                while let Some(b) = self.peek() {
                    self.pos += 1;
                    if b == b'\n' || b == b'\r' {
                        break;
                    }
                }
                continue;
            }
            if self.peek() == Some(b'/') && self.peek_at(1) == Some(b'*') {
                let comment_start = self.pos;
                self.pos += 2;
                let mut closed = false;
                while self.pos < self.bytes.len() {
                    if self.peek() == Some(b'*') && self.peek_at(1) == Some(b'/') {
                        self.pos += 2;
                        closed = true;
                        break;
                    }
                    self.pos += 1;
                }
                if !closed {
                    self.error(
                        DiagCode::InvalidToken,
                        self.span(comment_start, self.pos),
                        "unterminated block comment",
                    );
                }
                continue;
            }
            break;
        }
    }

    fn lex_ident_or_keyword(&mut self) -> Token {
        let start = self.pos;
        self.pos += 1;
        while self.peek().is_some_and(is_ident_continue) {
            self.pos += 1;
        }
        let word = self.text.get(start..self.pos).unwrap_or("");
        // WARN(spec-reading): identifiers starting with gl_ or containing __ lex as Ident without lexer rejection, GLSL 4.60 §3.7
        let kind = match word {
            "true" => TokenKind::BoolLit(true),
            "false" => TokenKind::BoolLit(false),
            _ => match lookup_keyword(word, self.dialect.desktop_keyword_compat) {
                Some(kw) => TokenKind::Keyword(kw),
                None => TokenKind::Ident,
            },
        };
        Token {
            kind,
            span: self.span(start, self.pos),
        }
    }

    fn lex_number(
        &mut self,
        width: usize,
        number: NumberLexeme<'_>,
        has_token_room: bool,
    ) -> Token {
        let start = self.pos;
        self.pos += width;
        let span = self.span(start, self.pos);
        let parsed = number.parse(self.dialect.allow_legacy_octal, |message| {
            self.error(DiagCode::InvalidToken, span, message);
        });
        let kind = match parsed {
            ParsedNumber::Int {
                magnitude,
                unsigned,
                radix,
            } => {
                // WARN(spec-reading): all integer radices allow up to u32::MAX as raw 32-bit bit patterns and reject >u32::MAX; bare 0 tags as Dec, GLSL 4.60 §4.1.3
                let value = magnitude.and_then(|value| u32::try_from(value).ok());
                let overflow = value.is_none();
                if overflow {
                    self.error(
                        DiagCode::IntLiteralOverflow,
                        span,
                        "integer literal exceeds 32-bit range",
                    );
                } else if has_token_room
                    && self.dialect.allow_legacy_octal
                    && number.uses_legacy_octal()
                    && let (Some(stage), Some(source_map)) = (self.stage, self.source_map)
                {
                    self.diags.warn_leniency(
                        DialectLeniency::LegacyOctal,
                        stage,
                        Some(source_map),
                        span,
                        "interpreting a leading-zero integer as decimal",
                    );
                }
                TokenKind::IntLit {
                    value: value.unwrap_or(u32::MAX),
                    unsigned,
                    radix,
                    overflow,
                }
            }
            ParsedNumber::Float { value, is_double } => TokenKind::FloatLit { value, is_double },
        };
        Token { kind, span }
    }

    fn lex_punct_or_invalid(&mut self) -> Option<Token> {
        let start = self.pos;
        let b0 = self.peek()?;
        let b1 = self.peek_at(1);
        let b2 = self.peek_at(2);

        // WARN(spec-reading): backslash-newline line continuation is not spliced here (delegated to pp) and stray chars fail as InvalidToken, GLSL 4.60 §3.3
        let Some((kind, len)) = match_punct(b0, b1, b2) else {
            // Advance a full UTF-8 scalar value so self.pos stays on a char boundary.
            let ch = self.text.get(self.pos..).and_then(|s| s.chars().next())?;
            self.pos += ch.len_utf8();
            self.error(
                DiagCode::InvalidToken,
                self.span(start, self.pos),
                format!("unexpected character `{ch}`"),
            );
            return None;
        };
        self.pos += len;
        Some(Token {
            kind,
            span: self.span(start, self.pos),
        })
    }
}

macro_rules! define_punctuators {
    (
        len3: [ $( ($s3:literal, $k3:ident) ),* $(,)? ],
        len2: [ $( ($s2:literal, $k2:ident) ),* $(,)? ],
        len1: [ $( ($s1:literal, $k1:ident) ),* $(,)? ] $(,)?
    ) => {
        #[allow(non_upper_case_globals)]
        mod punct_pat {
            $(
                pub const $k3: (u8, u8, u8) = {
                    let b = $s3.as_bytes();
                    assert!(b.len() == 3);
                    (b[0], b[1], b[2])
                };
            )*
            $(
                pub const $k2: (u8, u8) = {
                    let b = $s2.as_bytes();
                    assert!(b.len() == 2);
                    (b[0], b[1])
                };
            )*
            $(
                pub const $k1: u8 = {
                    let b = $s1.as_bytes();
                    assert!(b.len() == 1);
                    b[0]
                };
            )*
        }

        #[inline]
        pub(crate) fn match_punct(b0: u8, b1: Option<u8>, b2: Option<u8>) -> Option<(TokenKind, usize)> {
            if let (Some(b1), Some(b2)) = (b1, b2) {
                match (b0, b1, b2) {
                    $( punct_pat::$k3 => return Some((TokenKind::$k3, 3)), )*
                    _ => {}
                }
            }
            if let Some(b1) = b1 {
                match (b0, b1) {
                    $( punct_pat::$k2 => return Some((TokenKind::$k2, 2)), )*
                    _ => {}
                }
            }
            match b0 {
                $( punct_pat::$k1 => Some((TokenKind::$k1, 1)), )*
                _ => None,
            }
        }

        pub(crate) fn punct_spelling(kind: TokenKind) -> Option<&'static str> {
            match kind {
                $( TokenKind::$k3 => Some($s3), )*
                $( TokenKind::$k2 => Some($s2), )*
                $( TokenKind::$k1 => Some($s1), )*
                TokenKind::Eof
                | TokenKind::Ident
                | TokenKind::Keyword(_)
                | TokenKind::BoolLit(_)
                | TokenKind::IntLit { .. }
                | TokenKind::FloatLit { .. } => None,
            }
        }

        #[cfg(test)]
        const PUNCTUATORS: &[(&str, TokenKind)] = &[
            $( ($s3, TokenKind::$k3), )*
            $( ($s2, TokenKind::$k2), )*
            $( ($s1, TokenKind::$k1), )*
        ];
    };
}

define_punctuators!(
    len3: [
        ("<<=", ShlEq),
        (">>=", ShrEq),
    ],
    len2: [
        ("++", PlusPlus),
        ("--", MinusMinus),
        ("&&", AmpAmp),
        ("||", PipePipe),
        ("^^", CaretCaret),
        ("<<", Shl),
        (">>", Shr),
        ("<=", Le),
        (">=", Ge),
        ("==", EqEq),
        ("!=", BangEq),
        ("+=", PlusEq),
        ("-=", MinusEq),
        ("*=", StarEq),
        ("/=", SlashEq),
        ("%=", PercentEq),
        ("&=", AmpEq),
        ("^=", CaretEq),
        ("|=", PipeEq),
    ],
    len1: [
        ("(", LParen),
        (")", RParen),
        ("[", LBracket),
        ("]", RBracket),
        ("{", LBrace),
        ("}", RBrace),
        (".", Dot),
        (",", Comma),
        (":", Colon),
        (";", Semi),
        ("?", Question),
        ("+", Plus),
        ("-", Minus),
        ("*", Star),
        ("/", Slash),
        ("%", Percent),
        ("!", Bang),
        ("~", Tilde),
        ("&", Amp),
        ("|", Pipe),
        ("^", Caret),
        ("<", Lt),
        (">", Gt),
        ("=", Eq),
    ],
);

#[inline]
pub(crate) fn is_glsl_whitespace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C)
}

#[inline]
pub(crate) fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

#[inline]
pub(crate) fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
fn to_span_offset(offset: usize) -> u32 {
    // Clamp below u32::MAX so real offsets never collide with Span::SYNTHETIC.
    u32::try_from(offset)
        .unwrap_or(u32::MAX - 1)
        .min(u32::MAX - 1)
}

#[derive(Clone, Copy)]
pub(crate) struct NumberLexeme<'a> {
    text: &'a str,
    body_end: usize,
    form: NumberForm,
}

#[derive(Clone, Copy)]
enum NumberForm {
    Integer(IntegerForm),
    Float,
    MalformedExponent { had_sign: bool },
}

#[derive(Clone, Copy)]
enum IntegerForm {
    Radix(IntRadix),
    LegacyOctal,
}

pub(crate) enum NumberValue {
    Int(i64),
    Float(f64),
}

enum ParsedNumber {
    Int {
        magnitude: Option<u64>,
        unsigned: bool,
        radix: IntRadix,
    },
    Float {
        value: f64,
        is_double: bool,
    },
}

pub(crate) fn scan_number(text: &str) -> Option<(usize, NumberLexeme<'_>)> {
    let bytes = text.as_bytes();
    let &first = bytes.first()?;
    if !(first.is_ascii_digit() || first == b'.' && bytes.get(1).is_some_and(u8::is_ascii_digit)) {
        return None;
    }

    // WARN(spec-reading): macro fragments follow GLSL literal boundaries and defer validation until use, GLSL 4.60 §3.1, §3.3 & §§4.1.3–4.1.4
    let (body_end, form) = if matches!(bytes, [b'0', b'x' | b'X', ..]) {
        let end = 2 + bytes[2..]
            .iter()
            .take_while(|b| b.is_ascii_hexdigit())
            .count();
        (end, NumberForm::Integer(IntegerForm::Radix(IntRadix::Hex)))
    } else {
        let digit_end = |start: usize| {
            start
                + bytes[start..]
                    .iter()
                    .take_while(|b| b.is_ascii_digit())
                    .count()
        };
        let mut end = digit_end(0);
        let has_dot = bytes.get(end) == Some(&b'.');
        if has_dot {
            end = digit_end(end + 1);
        }
        if matches!(bytes.get(end), Some(b'e' | b'E')) {
            let had_sign = matches!(bytes.get(end + 1), Some(b'+' | b'-'));
            let exp_start = end + 1 + usize::from(had_sign);
            end = digit_end(exp_start);
            let form = if end == exp_start {
                NumberForm::MalformedExponent { had_sign }
            } else {
                NumberForm::Float
            };
            (end, form)
        } else if has_dot {
            (end, NumberForm::Float)
        } else {
            let form = if first == b'0' && end > 1 {
                if bytes[1..end].iter().any(|b| matches!(b, b'8' | b'9')) {
                    IntegerForm::LegacyOctal
                } else {
                    IntegerForm::Radix(IntRadix::Oct)
                }
            } else {
                IntegerForm::Radix(IntRadix::Dec)
            };
            (end, NumberForm::Integer(form))
        }
    };
    let width = match form {
        NumberForm::MalformedExponent { had_sign: true } => body_end,
        NumberForm::Integer(_)
        | NumberForm::Float
        | NumberForm::MalformedExponent { had_sign: false } => {
            body_end
                + bytes[body_end..]
                    .iter()
                    .take_while(|&&b| is_ident_continue(b))
                    .count()
        }
    };
    Some((
        width,
        NumberLexeme {
            text: &text[..width],
            body_end,
            form,
        },
    ))
}

impl NumberLexeme<'_> {
    pub(crate) fn uses_legacy_octal(self) -> bool {
        matches!(self.form, NumberForm::Integer(IntegerForm::LegacyOctal))
            && integer_suffix(&self.text[self.body_end..]).is_some()
    }

    pub(crate) fn parse_for_pp(self, allow_legacy_octal: bool) -> Result<NumberValue, String> {
        let mut error = None;
        let parsed = self.parse(allow_legacy_octal, |message| {
            if error.is_none() {
                error = Some(message);
            }
        });
        if let Some(error) = error {
            return Err(error);
        }

        match parsed {
            // WARN(spec-reading): directives use a signed 64-bit magnitude limit for every integer suffix under the host model, GLSL 4.60 §3.3
            ParsedNumber::Int { magnitude, .. } => magnitude
                .and_then(|value| i64::try_from(value).ok())
                .map(NumberValue::Int)
                .ok_or_else(|| "integer literal exceeds signed 64-bit range".to_owned()),
            ParsedNumber::Float { value, .. } => Ok(NumberValue::Float(value)),
        }
    }

    fn parse(self, allow_legacy_octal: bool, mut invalid: impl FnMut(String)) -> ParsedNumber {
        let (body, suffix) = self.text.split_at(self.body_end);
        match self.form {
            NumberForm::MalformedExponent { .. } => {
                invalid("malformed floating-point exponent".to_owned());
                ParsedNumber::Float {
                    value: 0.0,
                    is_double: false,
                }
            }
            NumberForm::Float => {
                // WARN(spec-reading): float literals accept only f/F/lf/LF (case-sensitive) and consume trailing ident chars as suffix (rejecting 1.xy), GLSL 4.60 §4.1.4
                let is_double = match suffix {
                    "" | "f" | "F" => false,
                    "lf" | "LF" => true,
                    invalid_suffix => {
                        invalid(format!(
                            "invalid floating-point literal suffix `{invalid_suffix}`"
                        ));
                        false
                    }
                };
                // WARN(spec-reading): float literals parse as IEEE-754 f64 (allowing inf overflow here for sema to check), GLSL 4.60 §4.1.4
                let value = body.parse::<f64>().unwrap_or_else(|_| {
                    invalid("invalid floating-point literal".to_owned());
                    0.0
                });
                ParsedNumber::Float { value, is_double }
            }
            NumberForm::Integer(form) => {
                let hex = matches!(form, IntegerForm::Radix(IntRadix::Hex));
                let digits = if hex { &body[2..] } else { body };
                if digits.is_empty() {
                    invalid("invalid hexadecimal integer literal".to_owned());
                    return ParsedNumber::Int {
                        magnitude: Some(0),
                        unsigned: false,
                        radix: IntRadix::Hex,
                    };
                }

                let unsigned = integer_suffix(suffix).unwrap_or_else(|| {
                    invalid(format!("invalid integer literal suffix `{suffix}`"));
                    false
                });
                let radix = match form {
                    IntegerForm::Radix(radix) => radix,
                    // WARN(spec-reading): opt-in allow_legacy_octal parses leading-zero literals with 8/9 as decimal beyond the octal grammar, GLSL 4.60 §4.1.3
                    IntegerForm::LegacyOctal if allow_legacy_octal => IntRadix::Dec,
                    IntegerForm::LegacyOctal => {
                        invalid("digit 8 or 9 in octal integer literal".to_owned());
                        return ParsedNumber::Int {
                            magnitude: Some(0),
                            unsigned,
                            radix: IntRadix::Oct,
                        };
                    }
                };
                let base = match radix {
                    IntRadix::Dec => 10,
                    IntRadix::Oct => 8,
                    IntRadix::Hex => 16,
                };
                ParsedNumber::Int {
                    magnitude: u64::from_str_radix(digits, base).ok(),
                    unsigned,
                    radix,
                }
            }
        }
    }
}

fn integer_suffix(suffix: &str) -> Option<bool> {
    // WARN(spec-reading): integer literals accept only u/U suffix and reject float suffixes like 1f without dot or exponent, GLSL 4.60 §4.1.3 & §4.1.4
    match suffix {
        "" => Some(false),
        "u" | "U" => Some(true),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{NumberValue, PUNCTUATORS, lex_source, lex_stage, punct_spelling, scan_number};
    use crate::diag::{DiagCode, DiagnosticBag, DialectLeniency, Severity};
    use crate::lex::{IntRadix, Keyword, TokenKind};
    use crate::limits::Limits;
    use crate::pp::{DialectPolicy, PreprocessedStage};
    use crate::span::Span;
    use crate::stage::{StageKind, VersionDirective};
    use crate::test_util::make_source_map;

    fn lex_with(
        text: &str,
        dialect: &DialectPolicy,
        limits: &Limits,
    ) -> (Vec<TokenKind>, DiagnosticBag) {
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let stream = lex_source(
            text,
            Some(StageKind::Fragment),
            None,
            dialect,
            limits,
            &mut diags,
        );
        let kinds = stream.tokens.into_iter().map(|t| t.kind).collect();
        (kinds, diags)
    }

    #[test]
    fn desktop_vs_vulkan_keyword_switch() {
        let src = "sampler samplerShadow texture2D texture3D utexture2DArray sampler2D";
        let limits = Limits::default();

        let desktop = DialectPolicy {
            desktop_keyword_compat: true,
            ..DialectPolicy::default()
        };
        let (kinds, diags) = lex_with(src, &desktop, &limits);
        assert!(!diags.has_errors());
        assert_eq!(
            kinds,
            vec![
                TokenKind::Ident,
                TokenKind::Ident,
                TokenKind::Ident,
                TokenKind::Ident,
                TokenKind::Ident,
                TokenKind::Keyword(Keyword::Sampler2D),
                TokenKind::Eof,
            ]
        );

        let vulkan = DialectPolicy {
            desktop_keyword_compat: false,
            ..DialectPolicy::default()
        };
        let (kinds, diags) = lex_with(src, &vulkan, &limits);
        assert!(!diags.has_errors());
        assert_eq!(
            kinds,
            vec![
                TokenKind::Keyword(Keyword::Sampler),
                TokenKind::Keyword(Keyword::SamplerShadow),
                TokenKind::Keyword(Keyword::Texture2D),
                TokenKind::Keyword(Keyword::Texture3D),
                TokenKind::Keyword(Keyword::UTexture2DArray),
                TokenKind::Keyword(Keyword::Sampler2D),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn integer_32bit_boundaries_and_overflow() {
        let dialect = DialectPolicy::default();
        let limits = Limits::default();

        let (kinds, diags) = lex_with(
            "0 0u 0xFFFFFFFF 2147483648 4294967295 4294967295u 037777777777",
            &dialect,
            &limits,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_eq!(
            kinds,
            vec![
                TokenKind::IntLit {
                    value: 0,
                    unsigned: false,
                    radix: IntRadix::Dec,
                    overflow: false
                },
                TokenKind::IntLit {
                    value: 0,
                    unsigned: true,
                    radix: IntRadix::Dec,
                    overflow: false
                },
                TokenKind::IntLit {
                    value: u32::MAX,
                    unsigned: false,
                    radix: IntRadix::Hex,
                    overflow: false
                },
                TokenKind::IntLit {
                    value: 2_147_483_648,
                    unsigned: false,
                    radix: IntRadix::Dec,
                    overflow: false
                },
                TokenKind::IntLit {
                    value: u32::MAX,
                    unsigned: false,
                    radix: IntRadix::Dec,
                    overflow: false
                },
                TokenKind::IntLit {
                    value: u32::MAX,
                    unsigned: true,
                    radix: IntRadix::Dec,
                    overflow: false
                },
                TokenKind::IntLit {
                    value: u32::MAX,
                    unsigned: false,
                    radix: IntRadix::Oct,
                    overflow: false
                },
                TokenKind::Eof,
            ]
        );

        for src in [
            "4294967296",
            "4294967297",
            "0x100000000",
            "040000000000",
            "18446744073709551615",
        ] {
            let (kinds, diags) = lex_with(src, &dialect, &limits);
            assert!(diags.has_errors(), "{src}");
            assert_eq!(
                diags.as_slice()[0].code,
                DiagCode::IntLiteralOverflow,
                "{src}"
            );
            assert!(
                matches!(
                    kinds[0],
                    TokenKind::IntLit {
                        value: u32::MAX,
                        overflow: true,
                        ..
                    }
                ),
                "{src}: {kinds:?}"
            );
        }
    }

    #[test]
    fn hex_octal_and_legacy_octal_08() {
        let limits = Limits::default();
        let strict = DialectPolicy::strict();
        let (kinds, diags) = lex_with("0x1a 0XFFU 010 077u", &strict, &limits);
        assert!(diags.is_empty());
        assert_eq!(
            kinds,
            vec![
                TokenKind::IntLit {
                    value: 0x1a,
                    unsigned: false,
                    radix: IntRadix::Hex,
                    overflow: false
                },
                TokenKind::IntLit {
                    value: 0xFF,
                    unsigned: true,
                    radix: IntRadix::Hex,
                    overflow: false
                },
                TokenKind::IntLit {
                    value: 8,
                    unsigned: false,
                    radix: IntRadix::Oct,
                    overflow: false
                },
                TokenKind::IntLit {
                    value: 63,
                    unsigned: true,
                    radix: IntRadix::Oct,
                    overflow: false
                },
                TokenKind::Eof,
            ]
        );

        assert!(!DialectPolicy::default().allow_legacy_octal);
        let strict_stage = fragment_stage("08");
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        lex_stage(&strict_stage, &strict, &limits, &mut diags);
        let [error] = diags.as_slice() else {
            panic!("expected one strict-octal diagnostic, got {diags:?}");
        };
        assert_eq!(error.severity, Severity::Error);
        assert_eq!(error.code, DiagCode::InvalidToken);
        assert_eq!(error.span, Some(Span::new(0, 2)));
        assert_eq!(error.message, "digit 8 or 9 in octal integer literal");

        let legacy = DialectPolicy {
            allow_legacy_octal: true,
            ..DialectPolicy::default()
        };
        let stage = fragment_stage("  08 09 018u 010");
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let tokens = lex_stage(&stage, &legacy, &limits, &mut diags);
        let [warn] = diags.as_slice() else {
            panic!("expected one legacy-octal warning, got {diags:?}");
        };
        assert_eq!(warn.severity, Severity::Warning);
        assert_eq!(
            warn.code,
            DiagCode::DialectLeniency(DialectLeniency::LegacyOctal)
        );
        assert_eq!(warn.stage, Some(StageKind::Fragment));
        assert_eq!(warn.span, Some(Span::new(2, 4)));
        assert_eq!(warn.file, "test.fsh");
        assert_eq!((warn.line, warn.column), (7, 3));
        assert_eq!(
            warn.message,
            "interpreting a leading-zero integer as decimal"
        );
        let kinds: Vec<_> = tokens.tokens.into_iter().map(|tok| tok.kind).collect();
        assert_eq!(
            kinds,
            vec![
                TokenKind::IntLit {
                    value: 8,
                    unsigned: false,
                    radix: IntRadix::Dec,
                    overflow: false
                },
                TokenKind::IntLit {
                    value: 9,
                    unsigned: false,
                    radix: IntRadix::Dec,
                    overflow: false
                },
                TokenKind::IntLit {
                    value: 18,
                    unsigned: true,
                    radix: IntRadix::Dec,
                    overflow: false
                },
                TokenKind::IntLit {
                    value: 8,
                    unsigned: false,
                    radix: IntRadix::Oct,
                    overflow: false
                },
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn legacy_octal_warns_only_for_accepted_authored_literals() {
        let legacy = DialectPolicy {
            allow_legacy_octal: true,
            ..DialectPolicy::default()
        };
        let limits = Limits::default();
        let (_, diags) = lex_with("08", &legacy, &limits);
        assert!(diags.is_empty());

        let stage = fragment_stage("010 08.0 08e1 0x08 08bad 04294967298");
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        lex_stage(&stage, &legacy, &limits, &mut diags);
        let codes: Vec<_> = diags.as_slice().iter().map(|d| d.code).collect();
        assert_eq!(
            codes,
            [DiagCode::InvalidToken, DiagCode::IntLiteralOverflow]
        );

        let limits = Limits {
            max_tokens: 2,
            ..limits
        };
        let stage = fragment_stage("010 08");
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        lex_stage(&stage, &legacy, &limits, &mut diags);
        let codes: Vec<_> = diags.as_slice().iter().map(|d| d.code).collect();
        assert_eq!(codes, [DiagCode::TokenLimitExceeded]);
    }

    #[test]
    fn float_and_double_literals_and_swizzles() {
        let dialect = DialectPolicy::default();
        let limits = Limits::default();
        let (kinds, diags) = lex_with(
            "1. .5 1.25f 2.5F 4.0lf 8.0LF 1e3 1.5e-2 08.5 09e1 1.0.xy",
            &dialect,
            &limits,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_eq!(
            kinds,
            vec![
                TokenKind::FloatLit {
                    value: 1.0,
                    is_double: false
                },
                TokenKind::FloatLit {
                    value: 0.5,
                    is_double: false
                },
                TokenKind::FloatLit {
                    value: 1.25,
                    is_double: false
                },
                TokenKind::FloatLit {
                    value: 2.5,
                    is_double: false
                },
                TokenKind::FloatLit {
                    value: 4.0,
                    is_double: true
                },
                TokenKind::FloatLit {
                    value: 8.0,
                    is_double: true
                },
                TokenKind::FloatLit {
                    value: 1000.0,
                    is_double: false
                },
                TokenKind::FloatLit {
                    value: 0.015,
                    is_double: false
                },
                TokenKind::FloatLit {
                    value: 8.5,
                    is_double: false
                },
                TokenKind::FloatLit {
                    value: 90.0,
                    is_double: false
                },
                TokenKind::FloatLit {
                    value: 1.0,
                    is_double: false
                },
                TokenKind::Dot,
                TokenKind::Ident,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn number_scanner_stops_at_glsl_token_boundaries() {
        for (text, expected) in [
            ("0x1e+N", "0x1e"),
            ("0x1E-N", "0x1E"),
            ("1.0.xy", "1.0"),
            ("1.0.2", "1.0"),
            ("1_foo.bar", "1_foo"),
            ("0x1_name+N", "0x1_name"),
            ("1.0_f*2", "1.0_f"),
            (".2.foo", ".2"),
            ("1e3+N", "1e3"),
            ("1.E-2+N", "1.E-2"),
            (".5e+2,3", ".5e+2"),
            ("1e", "1e"),
            ("1efoo+N", "1efoo"),
            ("1e+foo", "1e+"),
            ("1.0E-_foo", "1.0E-"),
            ("0xG+N", "0xG"),
            ("1u+N", "1u"),
            ("1U+N", "1U"),
            ("1.0f+N", "1.0f"),
            ("1.0F+N", "1.0F"),
            ("1.0lf+N", "1.0lf"),
            ("1.0LF+N", "1.0LF"),
            ("1é", "1"),
        ] {
            let (width, _) = scan_number(text).unwrap();
            assert_eq!(&text[..width], expected, "{text}");
        }

        for text in ["", ".", ".x", "..2", "name", " 1", "-1", "é"] {
            assert!(scan_number(text).is_none(), "{text}");
        }
    }

    #[test]
    fn directive_number_parsing_keeps_the_signed_64_bit_range() {
        for (text, expected) in [
            ("4294967296", 4_294_967_296),
            ("0x100000000u", 4_294_967_296),
            ("040000000000U", 4_294_967_296),
            ("9223372036854775807", i64::MAX),
            ("0x7fffffffffffffffU", i64::MAX),
        ] {
            let (width, number) = scan_number(text).unwrap();
            assert_eq!(width, text.len());
            assert!(
                matches!(number.parse_for_pp(false), Ok(NumberValue::Int(value)) if value == expected),
                "{text}"
            );
        }

        for text in [
            "9223372036854775808",
            "0x8000000000000000u",
            "18446744073709551616",
        ] {
            let (_, number) = scan_number(text).unwrap();
            assert_eq!(
                number.parse_for_pp(false).err().as_deref(),
                Some("integer literal exceeds signed 64-bit range"),
                "{text}"
            );
        }
    }

    #[test]
    fn directive_number_parsing_shares_the_legacy_octal_policy() {
        for (text, expected) in [("08", 8), ("09", 9), ("018u", 18)] {
            let (_, number) = scan_number(text).unwrap();
            assert!(number.uses_legacy_octal(), "{text}");
            assert_eq!(
                number.parse_for_pp(false).err().as_deref(),
                Some("digit 8 or 9 in octal integer literal"),
                "{text}"
            );
            assert!(
                matches!(number.parse_for_pp(true), Ok(NumberValue::Int(value)) if value == expected),
                "{text}"
            );
        }
        for text in [
            "0", "010", "88", "0x08", "08.0", "08e1", "08e+", "08bad", "08uu",
        ] {
            let (_, number) = scan_number(text).unwrap();
            assert!(!number.uses_legacy_octal(), "{text}");
        }
        for policy in [false, true] {
            let (_, number) = scan_number("010").unwrap();
            assert!(matches!(
                number.parse_for_pp(policy),
                Ok(NumberValue::Int(8))
            ));
        }
    }

    #[test]
    fn directive_number_parsing_classifies_floats_and_reports_malformed_candidates() {
        for (text, expected) in [
            (".5", 0.5),
            ("1e3", 1000.0),
            ("1.0f", 1.0),
            ("1.0F", 1.0),
            ("1.0lf", 1.0),
            ("1.0LF", 1.0),
            ("1e309", f64::INFINITY),
        ] {
            let (_, number) = scan_number(text).unwrap();
            assert!(
                matches!(number.parse_for_pp(false), Ok(NumberValue::Float(value)) if value == expected),
                "{text}"
            );
        }

        for (text, expected) in [
            ("0x", "invalid hexadecimal integer literal"),
            ("0xG", "invalid hexadecimal integer literal"),
            ("1f", "invalid integer literal suffix `f`"),
            ("1_foo", "invalid integer literal suffix `_foo`"),
            ("1.0Lf", "invalid floating-point literal suffix `Lf`"),
            ("1.0_f", "invalid floating-point literal suffix `_f`"),
            ("1e", "malformed floating-point exponent"),
            ("1e+foo", "malformed floating-point exponent"),
            ("1.0E-", "malformed floating-point exponent"),
            ("1efoo", "malformed floating-point exponent"),
        ] {
            let (_, number) = scan_number(text).unwrap();
            assert_eq!(
                number.parse_for_pp(false).err().as_deref(),
                Some(expected),
                "{text}"
            );
        }
    }

    #[test]
    fn shader_lexer_and_number_scanner_consume_the_same_width() {
        let limits = Limits::default();
        let dialect = DialectPolicy::default();
        for text in [
            "0x1e+N",
            "0x1E-N",
            "1.0.xy",
            "1.0.2",
            ".2",
            "1_foo",
            "08u",
            "0x",
            "0xG",
            "1e",
            "1efoo",
            "1e+foo",
            "1e-2",
            "1e309",
            "1u",
            "1U",
            "1.0f",
            "1.0F",
            "1.0lf",
            "1.0LF",
            "4294967296",
            "1é",
        ] {
            let (width, _) = scan_number(text).unwrap();
            let mut diags = DiagnosticBag::new(limits.max_diagnostics);
            let stream = lex_source(text, None, None, &dialect, &limits, &mut diags);
            let first = &stream.tokens[0];
            assert!(
                matches!(
                    first.kind,
                    TokenKind::IntLit { .. } | TokenKind::FloatLit { .. }
                ),
                "{text}"
            );
            assert_eq!(
                first.span,
                Span::new(0, u32::try_from(width).unwrap()),
                "{text}"
            );
        }
    }

    #[test]
    fn shader_integer_recovery_reports_suffix_before_radix_or_range() {
        let dialect = DialectPolicy::default();
        let limits = Limits::default();
        for (text, radix, overflow, value, second_code) in [
            ("08_bad", IntRadix::Oct, false, 0, DiagCode::InvalidToken),
            (
                "4294967296_bad",
                IntRadix::Dec,
                true,
                u32::MAX,
                DiagCode::IntLiteralOverflow,
            ),
        ] {
            let (kinds, diags) = lex_with(text, &dialect, &limits);
            assert_eq!(
                kinds,
                [
                    TokenKind::IntLit {
                        value,
                        unsigned: false,
                        radix,
                        overflow,
                    },
                    TokenKind::Eof,
                ],
                "{text}"
            );
            let [suffix, second] = diags.as_slice() else {
                panic!("{text}: {:?}", diags.as_slice());
            };
            assert_eq!(suffix.code, DiagCode::InvalidToken);
            assert_eq!(suffix.message, "invalid integer literal suffix `_bad`");
            assert_eq!(second.code, second_code);
            let span = Some(Span::new(0, u32::try_from(text.len()).unwrap()));
            assert_eq!(suffix.span, span);
            assert_eq!(second.span, span);
        }
    }

    #[test]
    fn all_operators_and_punctuators() {
        let dialect = DialectPolicy::default();
        let limits = Limits::default();
        let src = "( ) [ ] { } . , : ; ? + - * / % ++ -- ! ~ & | ^ && || ^^ << >> < > <= >= == != = += -= *= /= %= <<= >>= &= ^= |=";
        let (kinds, diags) = lex_with(src, &dialect, &limits);
        assert!(!diags.has_errors());
        assert_eq!(
            kinds,
            vec![
                TokenKind::LParen,
                TokenKind::RParen,
                TokenKind::LBracket,
                TokenKind::RBracket,
                TokenKind::LBrace,
                TokenKind::RBrace,
                TokenKind::Dot,
                TokenKind::Comma,
                TokenKind::Colon,
                TokenKind::Semi,
                TokenKind::Question,
                TokenKind::Plus,
                TokenKind::Minus,
                TokenKind::Star,
                TokenKind::Slash,
                TokenKind::Percent,
                TokenKind::PlusPlus,
                TokenKind::MinusMinus,
                TokenKind::Bang,
                TokenKind::Tilde,
                TokenKind::Amp,
                TokenKind::Pipe,
                TokenKind::Caret,
                TokenKind::AmpAmp,
                TokenKind::PipePipe,
                TokenKind::CaretCaret,
                TokenKind::Shl,
                TokenKind::Shr,
                TokenKind::Lt,
                TokenKind::Gt,
                TokenKind::Le,
                TokenKind::Ge,
                TokenKind::EqEq,
                TokenKind::BangEq,
                TokenKind::Eq,
                TokenKind::PlusEq,
                TokenKind::MinusEq,
                TokenKind::StarEq,
                TokenKind::SlashEq,
                TokenKind::PercentEq,
                TokenKind::ShlEq,
                TokenKind::ShrEq,
                TokenKind::AmpEq,
                TokenKind::CaretEq,
                TokenKind::PipeEq,
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn token_limit_cutoff_always_ends_with_eof() {
        let dialect = DialectPolicy::default();
        let limits = Limits {
            max_tokens: 4,
            ..Limits::default()
        };

        let (kinds, diags) = lex_with("a + b", &dialect, &limits);
        assert!(!diags.has_errors());
        assert_eq!(kinds.len(), 4);
        assert_eq!(kinds.last(), Some(&TokenKind::Eof));

        let (kinds, diags) = lex_with("a + b + c", &dialect, &limits);
        assert!(diags.has_errors());
        assert_eq!(diags.as_slice()[0].code, DiagCode::TokenLimitExceeded);
        assert_eq!(kinds.len(), 4);
        assert_eq!(
            kinds,
            vec![
                TokenKind::Ident,
                TokenKind::Plus,
                TokenKind::Ident,
                TokenKind::Eof
            ]
        );

        let zero_limits = Limits {
            max_tokens: 0,
            ..Limits::default()
        };
        let (kinds, diags) = lex_with("a", &dialect, &zero_limits);
        assert!(diags.has_errors());
        assert_eq!(diags.as_slice()[0].code, DiagCode::TokenLimitExceeded);
        assert!(kinds.is_empty());
    }

    #[test]
    fn malformed_numbers_comments_and_utf8_never_panic() {
        let dialect = DialectPolicy::default();
        let limits = Limits::default();

        for bad in [
            "1e",
            "1e+",
            "1.0E-",
            "1efoo",
            "0x",
            "0xG",
            "1.0Lf",
            "1f",
            "1.xy",
            "\\\n",
            "/* unterminated",
        ] {
            let (kinds, diags) = lex_with(bad, &dialect, &limits);
            assert!(diags.has_errors(), "{bad}");
            assert_eq!(diags.as_slice()[0].code, DiagCode::InvalidToken, "{bad}");
            assert_eq!(kinds.last(), Some(&TokenKind::Eof), "{bad}");
        }

        let (kinds, diags) = lex_with(
            "true // café\r/* € */ false gl_Position foo__bar @ € x",
            &dialect,
            &limits,
        );
        assert_eq!(diags.as_slice().len(), 2);
        assert_eq!(diags.as_slice()[0].code, DiagCode::InvalidToken);
        assert_eq!(diags.as_slice()[1].code, DiagCode::InvalidToken);
        assert_eq!(
            kinds,
            vec![
                TokenKind::BoolLit(true),
                TokenKind::BoolLit(false),
                TokenKind::Ident,
                TokenKind::Ident,
                TokenKind::Ident,
                TokenKind::Eof,
            ]
        );

        let (kinds, diags) = lex_with("1e309", &dialect, &limits);
        assert!(!diags.has_errors());
        assert!(matches!(
            kinds[0],
            TokenKind::FloatLit {
                value,
                is_double: false
            } if value.is_infinite()
        ));
    }

    fn fragment_stage(text: &str) -> PreprocessedStage {
        let source_map = make_source_map("test.fsh", &[(0, text.len() as u32, 7, 1)]);
        PreprocessedStage {
            stage: StageKind::Fragment,
            text: text.to_owned(),
            source_map,
            version: VersionDirective::default(),
            extensions: Vec::new(),
            pragmas: Vec::new(),
            comments: Vec::new(),
            diagnostics: Vec::new(),
        }
    }

    #[test]
    fn lex_stage_maps_diagnostic_location_through_source_map() {
        let stage = fragment_stage("int x = 4294967297;");
        let dialect = DialectPolicy::default();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let stream = lex_stage(&stage, &dialect, &limits, &mut diags);
        assert_eq!(stream.tokens.last().map(|t| t.kind), Some(TokenKind::Eof));
        assert_eq!(diags.as_slice().len(), 1);
        let diag = &diags.as_slice()[0];
        assert_eq!(diag.code, DiagCode::IntLiteralOverflow);
        assert_eq!(diag.file, "test.fsh");
        assert_eq!(diag.line, 7);
        assert_eq!(diag.column, 9);
        assert_eq!(diag.span, Some(Span::new(8, 18)));
    }

    #[test]
    fn every_punctuator_has_spelling_and_round_trips_through_lexer() {
        let dialect = DialectPolicy::default();
        let limits = Limits::default();

        for &(spell, kind) in PUNCTUATORS {
            assert_eq!(punct_spelling(kind), Some(spell), "{kind:?}");
            let (kinds, diags) = lex_with(spell, &dialect, &limits);
            assert!(
                !diags.has_errors(),
                "lexing `{spell}` failed: {:?}",
                diags.as_slice()
            );
            assert_eq!(kinds, vec![kind, TokenKind::Eof], "`{spell}`");
        }

        for non_punct in [
            TokenKind::Eof,
            TokenKind::Ident,
            TokenKind::Keyword(Keyword::If),
            TokenKind::BoolLit(true),
            TokenKind::IntLit {
                value: 0,
                unsigned: false,
                radix: IntRadix::Dec,
                overflow: false,
            },
            TokenKind::FloatLit {
                value: 0.0,
                is_double: false,
            },
        ] {
            assert_eq!(punct_spelling(non_punct), None, "{non_punct:?}");
        }
    }

    #[test]
    fn punctuator_maximal_munch_adjacent_pairs() {
        let dialect = DialectPolicy::default();
        let limits = Limits::default();
        let cases: &[(&str, &[TokenKind])] = &[
            ("<<=", &[TokenKind::ShlEq]),
            ("<<", &[TokenKind::Shl]),
            ("<=", &[TokenKind::Le]),
            ("<", &[TokenKind::Lt]),
            ("<<==", &[TokenKind::ShlEq, TokenKind::Eq]),
            ("<<<", &[TokenKind::Shl, TokenKind::Lt]),
            ("<<<=", &[TokenKind::Shl, TokenKind::Le]),
            ("<==", &[TokenKind::Le, TokenKind::Eq]),
            ("<=<", &[TokenKind::Le, TokenKind::Lt]),
            (">>=", &[TokenKind::ShrEq]),
            (">>", &[TokenKind::Shr]),
            (">=", &[TokenKind::Ge]),
            (">", &[TokenKind::Gt]),
            (">>==", &[TokenKind::ShrEq, TokenKind::Eq]),
            (">>>", &[TokenKind::Shr, TokenKind::Gt]),
            (">>>=", &[TokenKind::Shr, TokenKind::Ge]),
            (">==", &[TokenKind::Ge, TokenKind::Eq]),
            (">=>", &[TokenKind::Ge, TokenKind::Gt]),
            ("++", &[TokenKind::PlusPlus]),
            ("+=", &[TokenKind::PlusEq]),
            ("+", &[TokenKind::Plus]),
            ("+++", &[TokenKind::PlusPlus, TokenKind::Plus]),
            ("++=", &[TokenKind::PlusPlus, TokenKind::Eq]),
            ("+==", &[TokenKind::PlusEq, TokenKind::Eq]),
            ("+-+", &[TokenKind::Plus, TokenKind::Minus, TokenKind::Plus]),
            ("--", &[TokenKind::MinusMinus]),
            ("-=", &[TokenKind::MinusEq]),
            ("-", &[TokenKind::Minus]),
            ("---", &[TokenKind::MinusMinus, TokenKind::Minus]),
            ("--=", &[TokenKind::MinusMinus, TokenKind::Eq]),
            ("-==", &[TokenKind::MinusEq, TokenKind::Eq]),
            ("&&", &[TokenKind::AmpAmp]),
            ("&=", &[TokenKind::AmpEq]),
            ("&", &[TokenKind::Amp]),
            ("&&&", &[TokenKind::AmpAmp, TokenKind::Amp]),
            ("&&=", &[TokenKind::AmpAmp, TokenKind::Eq]),
            ("&==", &[TokenKind::AmpEq, TokenKind::Eq]),
            ("||", &[TokenKind::PipePipe]),
            ("|=", &[TokenKind::PipeEq]),
            ("|", &[TokenKind::Pipe]),
            ("|||", &[TokenKind::PipePipe, TokenKind::Pipe]),
            ("||=", &[TokenKind::PipePipe, TokenKind::Eq]),
            ("|==", &[TokenKind::PipeEq, TokenKind::Eq]),
            ("^^", &[TokenKind::CaretCaret]),
            ("^=", &[TokenKind::CaretEq]),
            ("^", &[TokenKind::Caret]),
            ("^^^", &[TokenKind::CaretCaret, TokenKind::Caret]),
            ("^^=", &[TokenKind::CaretCaret, TokenKind::Eq]),
            ("^==", &[TokenKind::CaretEq, TokenKind::Eq]),
            ("===", &[TokenKind::EqEq, TokenKind::Eq]),
            ("!==", &[TokenKind::BangEq, TokenKind::Eq]),
            ("!!=", &[TokenKind::Bang, TokenKind::BangEq]),
            ("*==", &[TokenKind::StarEq, TokenKind::Eq]),
            ("**=", &[TokenKind::Star, TokenKind::StarEq]),
            ("/==", &[TokenKind::SlashEq, TokenKind::Eq]),
            ("/+", &[TokenKind::Slash, TokenKind::Plus]),
            ("%==", &[TokenKind::PercentEq, TokenKind::Eq]),
            ("%%=", &[TokenKind::Percent, TokenKind::PercentEq]),
        ];

        for &(src, expected) in cases {
            let (kinds, diags) = lex_with(src, &dialect, &limits);
            assert!(!diags.has_errors(), "`{src}`: {:?}", diags.as_slice());
            let mut want = expected.to_vec();
            want.push(TokenKind::Eof);
            assert_eq!(kinds, want, "`{src}`");
        }
    }
}
