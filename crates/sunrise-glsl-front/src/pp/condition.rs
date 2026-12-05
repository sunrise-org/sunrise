use crate::diag::DialectLeniency;
use crate::lex::lexer::{NumberValue, punct_spelling, scan_number};

use super::macros::{self, Macros, PpToken, is_ident, is_valid_ident, is_whitespace};

pub const MAX_CONDITION_DEPTH: usize = 64;
pub(super) const FLOAT_OPERAND_DISABLED: &str =
    "floating-point operands are not allowed in GLSL preprocessor conditions";
pub(super) const LEGACY_OCTAL_DISABLED: &str = "digit 8 or 9 in octal integer literal";

pub fn too_deep() -> String {
    format!("parentheses and unary operators nest more than {MAX_CONDITION_DEPTH} deep")
}

pub fn eval_condition(expr: &str, macros: &Macros) -> Result<i64, String> {
    eval_condition_with_float(expr, macros, true)
}

pub fn eval_condition_with_float(
    expr: &str,
    macros: &Macros,
    allow_float: bool,
) -> Result<i64, String> {
    eval_condition_with_policy(expr, macros, allow_float, false, &mut |_| {})
}

pub(super) fn eval_condition_with_policy(
    expr: &str,
    macros: &Macros,
    allow_float: bool,
    allow_legacy_octal: bool,
    on_leniency: &mut dyn FnMut(DialectLeniency),
) -> Result<i64, String> {
    let (tokens, real, legacy_octal) = tokens(expr, macros, allow_float, allow_legacy_octal)?;
    let mut parser = Parser::new(&tokens, real);
    let value = parser.binary(0)?;
    match parser.tokens.get(parser.at) {
        Some(t) => return Err(format!("unexpected `{}`", t.text())),
        None if !value.is_finite() => {
            return Err("condition evaluated to a non-finite value".into());
        }
        None => {}
    }
    if real {
        on_leniency(DialectLeniency::FloatInIf);
    }
    if legacy_octal {
        on_leniency(DialectLeniency::LegacyOctal);
    }
    // Any non-zero fraction evaluates as truthy rather than truncating to 0.
    if value != 0.0 && value.abs() < 1.0 {
        Ok(value.signum() as i64)
    } else {
        Ok(value as i64)
    }
}

pub fn eval_line(expr: &str, macros: &Macros) -> Result<i64, String> {
    eval_line_numbers(expr, macros, false, &mut |_| {}).map(|(line, _)| line)
}

pub(super) fn eval_line_numbers(
    expr: &str,
    macros: &Macros,
    allow_legacy_octal: bool,
    on_leniency: &mut dyn FnMut(DialectLeniency),
) -> Result<(i64, Option<i64>), String> {
    let (tokens, real, legacy_octal) = tokens(expr, macros, true, allow_legacy_octal)?;
    if real {
        return Err("a line number is an integer".into());
    }
    let mut parser = Parser::new(&tokens, real);
    let line = parser.binary(0)?;
    let file = if parser.at < parser.tokens.len() {
        Some(parser.binary(0)?)
    } else {
        None
    };
    match parser.tokens.get(parser.at) {
        Some(t) => Err(format!("unexpected `{}`", t.text())),
        None if !line.is_finite() => Err("line number evaluated to a non-finite value".into()),
        None if file.is_some_and(|n| !n.is_finite()) => {
            Err("source string number evaluated to a non-finite value".into())
        }
        None => {
            if legacy_octal {
                on_leniency(DialectLeniency::LegacyOctal);
            }
            Ok((line as i64, file.map(|n| n as i64)))
        }
    }
}

#[derive(Clone, Debug)]
struct Branch {
    on: bool,
    taken: bool,
    outer: bool,
    seen_else: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Conditionals(Vec<Branch>);

impl Conditionals {
    pub fn active(&self) -> bool {
        self.0.last().is_none_or(|b| b.on)
    }

    pub fn open(&self) -> bool {
        !self.0.is_empty()
    }

    pub fn apply_with(
        &mut self,
        word: &str,
        mut evaluate: impl FnMut(&str) -> Result<bool, String>,
    ) -> Result<bool, String> {
        let on = self.active();
        match word {
            "if" | "ifdef" | "ifndef" => {
                let value = if on { evaluate(word) } else { Ok(false) };
                let v = *value.as_ref().unwrap_or(&false);
                // Always push a branch so lenient callers stay balanced through `#endif`.
                self.0.push(Branch {
                    on: v,
                    taken: v,
                    outer: on,
                    seen_else: false,
                });
                value.map(|_| true)
            }
            "elif" | "else" => {
                let b = self
                    .0
                    .last_mut()
                    .ok_or_else(|| format!("`#{word}` without `#if`"))?;
                if b.seen_else {
                    return Err(format!("`#{word}` after `#else`"));
                }
                b.seen_else = word == "else";
                let take = b.outer && !b.taken;
                let value = match word {
                    "else" => Ok(take),
                    _ if take => evaluate("if"),
                    _ => Ok(false),
                };
                b.on = *value.as_ref().unwrap_or(&false);
                b.taken |= b.on;
                value.map(|_| true)
            }
            "endif" => self
                .0
                .pop()
                .map(|_| true)
                .ok_or_else(|| "`#endif` without `#if`".into()),
            _ => Ok(false),
        }
    }
}

pub fn resolve_defined(expr: &str, is_defined: impl Fn(&str) -> bool) -> Result<String, String> {
    let mut out = String::with_capacity(expr.len());
    let mut rest = expr;
    while let Some(at) = find_word(rest, "defined") {
        let Some(before) = rest.get(..at) else {
            break;
        };
        out.push_str(before);
        let after = rest
            .get(at + "defined".len()..)
            .unwrap_or("")
            .trim_start_matches(is_whitespace);
        let (inner, tail) = match after.strip_prefix('(') {
            Some(open) => {
                let Some((inside, after_close)) = open.split_once(')') else {
                    return Err("`defined(` without `)`".into());
                };
                (inside.trim_matches(is_whitespace), after_close)
            }
            None => {
                let len = after.find(|c: char| !is_ident(c)).unwrap_or(after.len());
                (
                    after.get(..len).unwrap_or(""),
                    after.get(len..).unwrap_or(""),
                )
            }
        };
        if !is_valid_ident(inner) {
            return Err("`defined` needs a macro name".into());
        }
        out.push_str(if is_defined(inner) { " 1 " } else { " 0 " });
        rest = tail;
    }
    out.push_str(rest);
    Ok(out)
}

fn find_word(text: &str, word: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(offset) = text.get(from..)?.find(word) {
        let i = from + offset;
        let end = i + word.len();
        let before = text
            .get(..i)
            .and_then(|s| s.chars().next_back())
            .is_some_and(is_ident);
        let after = text
            .get(end..)
            .and_then(|s| s.chars().next())
            .is_some_and(is_ident);
        if !before && !after {
            return Some(i);
        }
        from = end;
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Token {
    Num(f64),
    Op(&'static str),
}

impl Token {
    fn text(&self) -> String {
        match self {
            Token::Num(n) => n.to_string(),
            Token::Op(op) => (*op).to_owned(),
        }
    }
}

fn tokens(
    expr: &str,
    macros: &Macros,
    allow_float: bool,
    allow_legacy_octal: bool,
) -> Result<(Vec<Token>, bool, bool), String> {
    let resolved = resolve_defined(expr, |name| macros.is_defined(name))?;
    let expanded = macros.expand_condition_separated(&resolved)?;
    let mut out = Vec::new();
    let mut real = false;
    let mut legacy_octal = false;
    for (kind, text) in macros::tokens(&expanded) {
        let token = match kind {
            PpToken::Whitespace => continue,
            PpToken::Number(number) => {
                // WARN(spec-reading): use the host-width integer literal range in directives, GLSL 4.60 §3.3.
                match number.parse_for_pp(allow_legacy_octal).map_err(|why| {
                    if why == LEGACY_OCTAL_DISABLED {
                        why
                    } else {
                        format!("invalid number `{text}`: {why}")
                    }
                })? {
                    NumberValue::Int(value) => {
                        legacy_octal |= allow_legacy_octal && number.uses_legacy_octal();
                        Token::Num(value as f64)
                    }
                    NumberValue::Float(_) if !allow_float => {
                        return Err(FLOAT_OPERAND_DISABLED.into());
                    }
                    // WARN(spec-reading): the opt-in float directive dialect rejects non-finite literals before evaluation, GLSL 4.60 §3.3 & §4.1.4.
                    NumberValue::Float(value) if !value.is_finite() => {
                        return Err(format!("non-finite floating-point literal `{text}`"));
                    }
                    NumberValue::Float(value) => {
                        real = true;
                        Token::Num(value)
                    }
                }
            }
            PpToken::Ident => Token::Num(0.0),
            PpToken::Punct(kind) => {
                Token::Op(punct_spelling(kind).ok_or_else(|| format!("unexpected `{text}`"))?)
            }
            PpToken::Other => return Err(format!("unexpected `{text}`")),
        };
        out.push(token);
    }
    Ok((out, real, legacy_octal))
}

pub fn int_literal(text: &str) -> Result<i64, String> {
    if let Some((width, number)) = scan_number(text)
        && width == text.len()
        && let Ok(NumberValue::Int(value)) = number.parse_for_pp(false)
    {
        return Ok(value);
    }
    Err(format!("`{text}` is not an integer"))
}

struct Parser<'a> {
    tokens: &'a [Token],
    at: usize,
    real: bool,
    quiet: bool,
    depth: usize,
}

// WARN(spec-reading): ^^ is a shader punctuator but is outside the explicit GLSL 4.60 §3.3 directive operator list.
const LEVELS: [&[&str]; 10] = [
    &["||"],
    &["&&"],
    &["|"],
    &["^"],
    &["&"],
    &["==", "!="],
    &["<", ">", "<=", ">="],
    &["<<", ">>"],
    &["+", "-"],
    &["*", "/", "%"],
];

impl<'a> Parser<'a> {
    fn new(tokens: &'a [Token], real: bool) -> Self {
        Self {
            tokens,
            at: 0,
            real,
            quiet: false,
            depth: 0,
        }
    }

    fn next(&mut self) -> Option<Token> {
        let t = self.tokens.get(self.at).copied();
        if t.is_some() {
            self.at += 1;
        }
        t
    }

    fn binary(&mut self, level: usize) -> Result<f64, String> {
        let Some(&ops) = LEVELS.get(level) else {
            return self.unary();
        };
        let mut left = self.binary(level + 1)?;
        while let Some(&Token::Op(op)) = self.tokens.get(self.at) {
            if !ops.contains(&op) {
                break;
            }
            self.at += 1;
            // Short-circuiting suppresses division-by-zero errors on the untaken side.
            let skipped = (op == "||" && left != 0.0) || (op == "&&" && left == 0.0);
            let outer = self.quiet;
            self.quiet |= skipped;
            let right = self.binary(level + 1);
            self.quiet = outer;
            left = apply(op, left, right?, self.real, skipped || outer)?;
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<f64, String> {
        let token = self.next();
        let opens = matches!(token, Some(Token::Op("(" | "-" | "+" | "!" | "~")));
        if opens {
            if self.depth == MAX_CONDITION_DEPTH {
                return Err(too_deep());
            }
            self.depth += 1;
        }
        let value = self.operand(token);
        if opens {
            self.depth -= 1;
        }
        value
    }

    fn operand(&mut self, token: Option<Token>) -> Result<f64, String> {
        match token {
            Some(Token::Num(n)) => Ok(n),
            Some(Token::Op("(")) => {
                let value = self.binary(0)?;
                match self.next() {
                    Some(Token::Op(")")) => Ok(value),
                    _ => Err("missing `)`".into()),
                }
            }
            Some(Token::Op("-")) => Ok(-self.unary()?),
            Some(Token::Op("+")) => self.unary(),
            Some(Token::Op("!")) => Ok(f64::from(u8::from(self.unary()? == 0.0))),
            Some(Token::Op("~")) => Ok(!(self.unary()? as i64) as f64),
            Some(t) => Err(format!("unexpected `{}`", t.text())),
            None => Err("the condition ends too early".into()),
        }
    }
}

fn apply(op: &str, a: f64, b: f64, real: bool, quiet: bool) -> Result<f64, String> {
    let truth = |v: bool| f64::from(u8::from(v));
    let (i, j) = (a as i64, b as i64);
    let zero_divisor = if real { b == 0.0 } else { j == 0 };
    Ok(match op {
        "||" => truth(a != 0.0 || b != 0.0),
        "&&" => truth(a != 0.0 && b != 0.0),
        "|" => (i | j) as f64,
        "^" => (i ^ j) as f64,
        "&" => (i & j) as f64,
        "==" => truth(a == b),
        "!=" => truth(a != b),
        "<" => truth(a < b),
        ">" => truth(a > b),
        "<=" => truth(a <= b),
        ">=" => truth(a >= b),
        "<<" => i.wrapping_shl(j as u32) as f64,
        ">>" => i.wrapping_shr(j as u32) as f64,
        "+" => a + b,
        "-" => a - b,
        "*" => a * b,
        // Only reachable inside a short-circuited `&&`/`||` branch whose value is discarded.
        "/" | "%" if zero_divisor && quiet => 0.0,
        "/" | "%" if zero_divisor => return Err("division by zero".into()),
        "/" if real => a / b,
        "%" if real => a % b,
        "/" => i.wrapping_div(j) as f64,
        "%" => i.wrapping_rem(j) as f64,
        other => return Err(format!("unexpected `{other}`")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pp::macros::{MAX_ARGUMENT_DEPTH, calls_too_deep};

    fn eval(expr: &str) -> Result<i64, String> {
        let mut m = Macros::default();
        m.define("SHADOW_RES", "2048");
        m.define("WAVES", "");
        m.define("QUALITY", "SHADOW_RES / 1024");
        eval_condition(expr, &m)
    }

    fn on_small_thread<T: Send + 'static>(run: impl FnOnce() -> T + Send + 'static) -> T {
        std::thread::Builder::new()
            .stack_size(1 << 20)
            .spawn(run)
            .unwrap()
            .join()
            .unwrap()
    }

    #[test]
    fn precedence_and_operators_follow_glsl() {
        assert_eq!(eval("1 + 2 * 3"), Ok(7));
        assert_eq!(eval("(1 + 2) * 3"), Ok(9));
        assert_eq!(eval("1 << 2 + 1"), Ok(8));
        assert_eq!(eval("6 & 3 == 3"), Ok(0));
        assert_eq!(eval("1 || 0 && 0"), Ok(1));
        assert_eq!(eval("-7 / 2"), Ok(-3));
        assert_eq!(eval("-7 % 2"), Ok(-1));
        assert_eq!(eval("!0 + ~0"), Ok(0));
        assert_eq!(eval("0x10 + 010 + 3u"), Ok(27));
    }

    #[test]
    fn macros_and_defined_in_default_and_checked_modes() {
        assert_eq!(eval("QUALITY == 2"), Ok(1));
        assert_eq!(eval("defined WAVES && defined(SHADOW_RES)"), Ok(1));
        assert_eq!(eval("!defined NOPE"), Ok(1));
        assert_eq!(eval("NOPE == 0"), Ok(1));
        assert_eq!(eval("undefinedFeature"), Ok(0));

        let mut checked = Macros::checked(1000);
        checked.define("X", "42");
        checked.define("HAS_X", "defined(X)");
        assert_eq!(eval_condition("HAS_X", &checked), Ok(1));
    }

    #[test]
    fn float_values_allowed_and_disallowed() {
        assert_eq!(eval("0. != 0"), Ok(0));
        assert_eq!(eval("4. != 0"), Ok(1));
        assert_eq!(eval("0.7 > 0.5"), Ok(1));
        assert_eq!(eval(".25 * 4.0 == 1"), Ok(1));
        assert_eq!(eval("1.5f"), Ok(1));
        assert_eq!(eval("1.5lf"), Ok(1));
        assert_eq!(eval("0.25"), Ok(1));
        assert_eq!(eval("-0.25"), Ok(-1));
        assert_eq!(eval("7 / 2"), Ok(3));
        assert_eq!(eval("SHADOW_RES == 2048.0"), Ok(1));

        for expr in [
            "1e-3 > 0",
            "1.0e-3 == 0.001",
            "1.0e+3 == 1000",
            ".25E2 == 25",
            "1E3 / 4e2 == 2.5",
            "1e0 / 2 > 0",
            "1e-3+1e-3 == 2e-3",
            "1e+3-1 == 999",
            "0x1E-1 == 29",
            "0xEE+010 == 246",
        ] {
            assert_eq!(eval(expr), Ok(1), "{expr}");
        }

        let mut macros = Macros::default();
        macros.define("TINY", "1e-3");
        macros.define("WHOLE_REAL", "1e0");
        assert_eq!(eval_condition("TINY > 0", &macros), Ok(1));
        assert_eq!(eval_condition("WHOLE_REAL / 2 > 0", &macros), Ok(1));
        assert!(eval_condition_with_float("TINY > 0", &macros, false).is_err());
        assert!(eval_condition_with_float("0 && 1.5", &macros, false).is_err());
        assert_eq!(
            eval_condition_with_float("0x1E - 1 == 29", &macros, false),
            Ok(1)
        );
        for expr in ["1e", "1e+", "1e--3"] {
            assert!(eval(expr).is_err(), "{expr}");
        }
    }

    #[test]
    fn directive_integer_literals_keep_host_range() {
        assert_eq!(eval("0x100000000 == 4294967296"), Ok(1));
        assert!(eval("9223372036854775808").is_err());
    }

    #[test]
    fn literal_helper_leaves_unary_signs_to_the_expression_parser() {
        assert!(int_literal("-1").is_err());
        assert_eq!(eval("-1"), Ok(-1));
    }

    #[test]
    fn invalid_number_suffix_is_reported_as_part_of_its_token() {
        let error = eval("1_foo").unwrap_err();
        assert!(error.contains("`1_foo`"), "{error}");
    }

    #[test]
    fn overflowing_float_literal_cannot_be_hidden_by_comparison() {
        let error = eval("1e309 > 0").unwrap_err();
        assert_eq!(error, "non-finite floating-point literal `1e309`");
    }

    #[test]
    fn unsupported_directive_punctuators_are_reported_whole() {
        assert_eq!(eval("1 ^^ 0"), Err("unexpected `^^`".into()));
        assert_eq!(eval("++1"), Err("unexpected `++`".into()));
        assert_eq!(eval("+ +1"), Ok(1));

        let mut macros = Macros::default();
        macros.define("PLUS", "+");
        assert_eq!(eval_condition("+PLUS 1", &macros), Ok(1));
    }

    #[test]
    fn short_circuit_skips_guarded_division() {
        let mut m = Macros::default();
        m.define("AMOUNT", "0");
        assert_eq!(eval_condition("AMOUNT != 0 && 100 / AMOUNT > 5", &m), Ok(0));
        assert_eq!(eval_condition("AMOUNT == 0 || 100 / AMOUNT > 5", &m), Ok(1));
        assert_eq!(eval_condition("AMOUNT && (1 % AMOUNT)", &m), Ok(0));
        assert!(eval_condition("AMOUNT == 0 && 100 / AMOUNT > 5", &m).is_err());
        assert!(eval_condition("AMOUNT != 0 || 100 / AMOUNT > 5", &m).is_err());
        assert!(eval("1 / 0").is_err());
        assert!(eval("SHADOW_RES == 0.5 0").is_err());
        assert!(eval("(1 + 2").is_err());
        assert!(eval("1 2").is_err());
        assert!(eval("").is_err());
        assert!(eval("defined").is_err());
        assert!(eval("1 @ 2").is_err());
        // Overflowed f64 NaN/Inf values must error rather than panicking or saturating.
        let huge = vec!["1000000000000000000"; 20].join(" * ");
        assert!(eval(&format!("1 / (({huge}) - ({huge}))")).is_err());
        assert!(eval(&format!("({huge}) - ({huge})")).is_err());
        assert!(eval(&huge).is_err());
        assert_eq!(eval(&format!("0 && (({huge}) - ({huge}))")), Ok(0));
        assert!(eval_line(&huge, &m).is_err());
        assert!(eval_line(&format!("10 ({huge})"), &m).is_err());
    }

    #[test]
    fn eval_line_and_conditionals_behave_as_specified() {
        let m = Macros::default();
        assert_eq!(eval_line("10", &m), Ok(10));
        assert_eq!(eval_line("10 2", &m), Ok(10));
        assert!(eval_line("10.5", &m).is_err());
        assert!(eval_line("10 2 3", &m).is_err());
        assert_eq!(int_literal("0x10"), Ok(16));
        assert_eq!(int_literal("010"), Ok(8));
        assert_eq!(int_literal("0"), Ok(0));
        assert_eq!(int_literal("7U"), Ok(7));
        assert!(int_literal("08").is_err());

        let mut cond = Conditionals::default();
        assert!(cond.active());
        assert!(!cond.open());
        assert_eq!(cond.apply_with("if", |_| Ok(false)), Ok(true));
        assert!(!cond.active());
        assert!(cond.open());
        let mut called = false;
        assert_eq!(
            cond.apply_with("if", |_| {
                called = true;
                Ok(true)
            }),
            Ok(true)
        );
        assert!(!called);
        assert_eq!(cond.apply_with("endif", |_| Ok(true)), Ok(true));
        assert_eq!(cond.apply_with("elif", |_| Ok(true)), Ok(true));
        assert!(cond.active());
        assert_eq!(cond.apply_with("else", |_| Ok(true)), Ok(true));
        assert!(!cond.active());
        assert!(cond.apply_with("else", |_| Ok(true)).is_err());
        assert!(cond.apply_with("elif", |_| Ok(true)).is_err());
        assert_eq!(cond.apply_with("endif", |_| Ok(true)), Ok(true));
        assert!(!cond.open());
        assert!(cond.apply_with("endif", |_| Ok(true)).is_err());
    }

    #[test]
    fn deep_conditions_fit_a_small_thread() {
        let at = MAX_CONDITION_DEPTH;
        let parens = |n: usize| format!("{}7{}", "(".repeat(n), ")".repeat(n));
        let negated = |pairs: usize| format!("{}7{}", "-(".repeat(pairs), ")".repeat(pairs));
        let cases = [
            (parens(at), Ok(7)),
            (parens(at + 1), Err(too_deep())),
            (format!("{}5", "~".repeat(at)), Ok(5)),
            (format!("{}5", "~".repeat(at + 1)), Err(too_deep())),
            (format!("{}3", "!".repeat(at)), Ok(1)),
            (format!("{}3", "!".repeat(at + 1)), Err(too_deep())),
            (format!("{}6", "+ ".repeat(at)), Ok(6)),
            (format!("{}6", "- ".repeat(at + 1)), Err(too_deep())),
            (negated(at / 2), Ok(7)),
            (format!("- {}", negated(at / 2)), Err(too_deep())),
            (format!("0 && {}", parens(at + 1)), Err(too_deep())),
        ];
        let got = on_small_thread(move || {
            cases
                .into_iter()
                .map(|(expr, want)| (eval(&expr), want))
                .collect::<Vec<_>>()
        });
        for (n, (got, want)) in got.into_iter().enumerate() {
            assert_eq!(got, want, "case {n}");
        }
    }

    #[test]
    fn long_shallow_conditions_and_macro_nesting() {
        let many = 4 * MAX_CONDITION_DEPTH;
        let sums = vec!["(1)"; many].join(" + ");
        assert_eq!(eval(&format!("{sums} == {many}")), Ok(1));
        let tests = vec!["!defined NOPE"; many].join(" && ");
        assert_eq!(eval(&tests), Ok(1));
        let unary = vec!["-(-2)"; many].join(" + ");
        assert_eq!(eval(&format!("{unary} == {}", 2 * many)), Ok(1));

        let mut m = Macros::default();
        m.define_line("P(x) (x)").unwrap();
        let wrapped = |n: usize| format!("{}9{}", "P(".repeat(n), ")".repeat(n));
        let at = MAX_CONDITION_DEPTH;
        let parens = |n: usize| format!("{}4{}", "(".repeat(n), ")".repeat(n));
        let (deepest, past, line, line_past) = on_small_thread(move || {
            (
                eval_condition(&wrapped(at), &m),
                eval_condition(&wrapped(at + 1), &m),
                eval_line(&format!("{} {}", parens(at), parens(at)), &m),
                eval_line(&format!("{} {}", parens(at), parens(at + 1)), &m),
            )
        });
        assert_eq!(deepest, Ok(9));
        assert_eq!(past, Err(too_deep()));
        assert_eq!(line, Ok(4));
        assert_eq!(line_past, Err(too_deep()));

        let nested = |depth: usize| format!("{}5{}", "F(".repeat(depth), ")".repeat(depth));
        let (arg_deepest, arg_past) = on_small_thread(move || {
            let mut m = Macros::default();
            m.define_line("F(x) x").unwrap();
            (
                eval_condition(&nested(MAX_ARGUMENT_DEPTH), &m),
                eval_condition(&nested(400), &m),
            )
        });
        assert_eq!(arg_deepest, Ok(5));
        assert_eq!(arg_past, Err(calls_too_deep()));
    }
}
