//! The names `\p{...}` takes and the predicates they stand for (`java.util.regex.CharPredicates`).
use super::class::Pred;
use super::unicode::{self as uni, category};

const fn ascii(low: u8, high: u8) -> u128 {
    (u128::MAX >> (127 - (high - low))) << low
}

const DIGIT: u128 = ascii(b'0', b'9');
const LOWER: u128 = ascii(b'a', b'z');
const UPPER: u128 = ascii(b'A', b'Z');
const ALNUM: u128 = DIGIT | LOWER | UPPER;
const GRAPH: u128 = ascii(b'!', b'~');
pub(super) const ASCII_DIGIT: Pred = Pred::Ascii(DIGIT);
pub(super) const ASCII_SPACE: Pred = Pred::Ascii(ascii(9, 13) | ascii(b' ', b' '));
/// `Character.isEmojiModifier`: the skin tones.
const EMOJI_MODIFIER: Pred = Pred::Range(0x1F3FB, 0x1F3FF);
pub(super) const ASCII_WORD: Pred = Pred::Ascii(ALNUM | ascii(b'_', b'_'));

/// The predicate for the name between the braces, if Java knows it.
pub(super) fn resolve(name: &str, ignore_case: bool, unicode_classes: bool) -> Option<Pred> {
    if let Some((key, value)) = name.split_once('=') {
        return match key.to_lowercase().as_str() {
            "sc" | "script" => script(value),
            "blk" | "block" => block(value),
            "gc" | "general_category" => java_property(value, ignore_case),
            _ => None,
        };
    }
    if let Some(name) = name.strip_prefix("In") {
        return block(name);
    }
    if let Some(name) = name.strip_prefix("Is") {
        return unicode_property(&name.to_uppercase(), ignore_case)
            .or_else(|| posix(&name.to_uppercase(), ignore_case))
            .or_else(|| java_property(name, ignore_case))
            .or_else(|| script(name));
    }
    unicode_classes
        .then(|| posix(&name.to_uppercase(), ignore_case))
        .flatten()
        .or_else(|| java_property(name, ignore_case))
}

fn script(name: &str) -> Option<Pred> {
    uni::script_number(name).map(Pred::Script)
}

fn block(name: &str) -> Option<Pred> {
    uni::block_number(name).map(Pred::Block)
}

fn cased(ignore_case: bool, exact: fn(u32) -> bool) -> Pred {
    Pred::Test(if ignore_case { uni::is_cased } else { exact })
}

fn is_title_case(cp: u32) -> bool {
    category(cp) == uni::TITLE
}

fn is_alnum(cp: u32) -> bool {
    uni::is_alphabetic(cp) || category(cp) == uni::DECIMAL_DIGIT
}

/// The POSIX names under `(?U)` or `\p{Is...}`.
fn posix(upper_name: &str, ignore_case: bool) -> Option<Pred> {
    const GRAPH: u32 = !(uni::SEPARATOR | uni::CONTROL | uni::SURROGATE | uni::UNASSIGNED);
    Some(match upper_name {
        "ALPHA" => Pred::Test(uni::is_alphabetic),
        "LOWER" => cased(ignore_case, uni::is_lower_case),
        "UPPER" => cased(ignore_case, uni::is_upper_case),
        "SPACE" => Pred::Test(uni::is_white_space),
        "PUNCT" => Pred::Category(uni::PUNCTUATION),
        "XDIGIT" => Pred::Test(uni::is_hex_digit),
        "ALNUM" => Pred::Test(is_alnum),
        "CNTRL" => Pred::Category(uni::CONTROL),
        "DIGIT" => Pred::Category(uni::DECIMAL_DIGIT),
        "BLANK" => Pred::Test(|cp| cp == 9 || category(cp) == uni::SPACE_SEPARATOR),
        "GRAPH" => Pred::Category(GRAPH),
        "PRINT" => Pred::Category(GRAPH | uni::SPACE_SEPARATOR),
        _ => return None,
    })
}

fn unicode_property(upper_name: &str, ignore_case: bool) -> Option<Pred> {
    Some(match upper_name {
        "ALPHABETIC" => Pred::Test(uni::is_alphabetic),
        "ASSIGNED" => Pred::Category(!uni::UNASSIGNED),
        "CONTROL" => Pred::Category(uni::CONTROL),
        "HEXDIGIT" | "HEX_DIGIT" => Pred::Test(uni::is_hex_digit),
        "JOINCONTROL" | "JOIN_CONTROL" => Pred::Range(0x200C, 0x200D),
        "LETTER" => Pred::Category(uni::LETTER),
        "LOWERCASE" => cased(ignore_case, uni::is_lower_case),
        "UPPERCASE" => cased(ignore_case, uni::is_upper_case),
        "TITLECASE" => cased(ignore_case, is_title_case),
        "NONCHARACTERCODEPOINT" | "NONCHARACTER_CODE_POINT" => {
            Pred::Test(|cp| cp & 0xFFFE == 0xFFFE || matches!(cp, 0xFDD0..=0xFDEF))
        }
        "PUNCTUATION" => Pred::Category(uni::PUNCTUATION),
        "WHITESPACE" | "WHITE_SPACE" => Pred::Test(uni::is_white_space),
        "WORD" => Pred::Test(uni::is_word),
        "IDEOGRAPHIC" => Pred::Test(uni::is_ideographic),
        "EMOJI" => Pred::Test(uni::is_emoji),
        "EMOJI_PRESENTATION" => Pred::Test(uni::is_emoji_presentation),
        "EMOJI_MODIFIER" => EMOJI_MODIFIER,
        "EMOJI_MODIFIER_BASE" => Pred::Test(uni::is_emoji_modifier_base),
        "EMOJI_COMPONENT" => Pred::Test(uni::is_emoji_component),
        "EXTENDED_PICTOGRAPHIC" => Pred::Test(uni::is_extended_pictographic),
        _ => return None,
    })
}

/// General categories, ASCII classes and `java*` methods (`CharPredicates.forProperty`).
fn java_property(name: &str, ignore_case: bool) -> Option<Pred> {
    let ascii_cased = |exact: u128| if ignore_case { LOWER | UPPER } else { exact };
    let predicate = match name {
        "Lu" | "Ll" | "Lt" if ignore_case => Pred::Category(uni::CASED),
        "Cn" => Pred::Category(uni::UNASSIGNED),
        "Lu" => Pred::Category(uni::UPPER),
        "Ll" => Pred::Category(uni::LOWER),
        "Lt" => Pred::Category(uni::TITLE),
        "Lm" => Pred::Category(uni::MODIFIER_LETTER),
        "Lo" => Pred::Category(uni::OTHER_LETTER),
        "Mn" => Pred::Category(uni::NON_SPACING_MARK),
        "Me" => Pred::Category(uni::ENCLOSING_MARK),
        "Mc" => Pred::Category(uni::SPACING_MARK),
        "Nd" | "javaDigit" => Pred::Category(uni::DECIMAL_DIGIT),
        "Nl" => Pred::Category(uni::LETTER_NUMBER),
        "No" => Pred::Category(uni::OTHER_NUMBER),
        "Zs" => Pred::Category(uni::SPACE_SEPARATOR),
        "Zl" => Pred::Category(uni::LINE_SEPARATOR),
        "Zp" => Pred::Category(uni::PARAGRAPH_SEPARATOR),
        "Cc" | "javaISOControl" => Pred::Category(uni::CONTROL),
        "Cf" => Pred::Category(uni::FORMAT),
        "Co" => Pred::Category(uni::PRIVATE_USE),
        "Cs" => Pred::Category(uni::SURROGATE),
        "Pd" => Pred::Category(uni::DASH),
        "Ps" => Pred::Category(uni::OPENING),
        "Pe" => Pred::Category(uni::CLOSING),
        "Pc" => Pred::Category(uni::CONNECTOR),
        "Po" => Pred::Category(uni::OTHER_PUNCTUATION),
        "Sm" => Pred::Category(uni::MATH_SYMBOL),
        "Sc" => Pred::Category(uni::CURRENCY_SYMBOL),
        "Sk" => Pred::Category(uni::MODIFIER_SYMBOL),
        "So" => Pred::Category(uni::OTHER_SYMBOL),
        "Pi" => Pred::Category(uni::INITIAL_QUOTE),
        "Pf" => Pred::Category(uni::FINAL_QUOTE),
        "L" | "javaLetter" => Pred::Category(uni::LETTER),
        "M" => Pred::Category(uni::MARK),
        "N" => Pred::Category(uni::NUMBER),
        "Z" | "javaSpaceChar" => Pred::Category(uni::SEPARATOR),
        "C" => Pred::Category(uni::OTHER),
        "P" => Pred::Category(uni::PUNCTUATION),
        "S" => Pred::Category(uni::SYMBOL),
        "LC" => Pred::Category(uni::CASED),
        "LD" | "javaLetterOrDigit" => Pred::Category(uni::LETTER | uni::DECIMAL_DIGIT),
        "L1" => Pred::Range(0, 0xFF),
        "all" => Pred::Range(0, 0x10_FFFF),
        "ASCII" => Pred::Range(0, 0x7F),
        "Alnum" => Pred::Ascii(ALNUM),
        "Alpha" => Pred::Ascii(LOWER | UPPER),
        "Blank" => Pred::Ascii(ascii(9, 9) | ascii(b' ', b' ')),
        "Cntrl" => Pred::Ascii(ascii(0, 0x1F) | ascii(0x7F, 0x7F)),
        "Digit" => ASCII_DIGIT,
        "Graph" => Pred::Ascii(GRAPH),
        "Lower" => Pred::Ascii(ascii_cased(LOWER)),
        "Print" => Pred::Ascii(ascii(b' ', b'~')),
        "Punct" => Pred::Ascii(GRAPH & !ALNUM),
        "Space" => ASCII_SPACE,
        "Upper" => Pred::Ascii(ascii_cased(UPPER)),
        "XDigit" => Pred::Ascii(DIGIT | ascii(b'a', b'f') | ascii(b'A', b'F')),
        "javaLowerCase" => cased(ignore_case, uni::is_lower_case),
        "javaUpperCase" => cased(ignore_case, uni::is_upper_case),
        "javaTitleCase" => cased(ignore_case, is_title_case),
        "javaAlphabetic" => Pred::Test(uni::is_alphabetic),
        "javaDefined" => Pred::Category(!uni::UNASSIGNED),
        "javaWhitespace" => Pred::Test(uni::is_java_whitespace),
        "javaIdentifierIgnorable" => Pred::Test(uni::is_identifier_ignorable),
        "javaJavaIdentifierStart" => Pred::Category(IDENTIFIER_START),
        "javaJavaIdentifierPart" => Pred::Test(|cp| {
            category(cp)
                & (IDENTIFIER_START
                    | uni::DECIMAL_DIGIT
                    | uni::SPACING_MARK
                    | uni::NON_SPACING_MARK)
                != 0
                || uni::is_identifier_ignorable(cp)
        }),
        "javaIdeographic" => Pred::Test(uni::is_ideographic),
        "javaUnicodeIdentifierStart" => Pred::Test(uni::is_unicode_identifier_start),
        "javaUnicodeIdentifierPart" => Pred::Test(uni::is_unicode_identifier_part),
        "javaMirrored" => Pred::Test(uni::is_mirrored),
        _ => return None,
    };
    Some(predicate)
}

const IDENTIFIER_START: u32 =
    uni::LETTER | uni::LETTER_NUMBER | uni::CURRENCY_SYMBOL | uni::CONNECTOR;
