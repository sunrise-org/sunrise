//! `java.lang.Character` queries over the Unicode version Java 25 ships.
use super::property_tables::{
    BLOCK_RUNS, BLOCKS, EMOJI, EMOJI_COMPONENT, EMOJI_MODIFIER_BASE, EMOJI_PRESENTATION,
    EXTENDED_PICTOGRAPHIC, IDEOGRAPHIC, MIRRORED, SCRIPT_RUNS, SCRIPTS,
};
use super::unicode_tables::CATEGORY_RUNS;

pub(super) const UNASSIGNED: u32 = 1;
pub(super) const UPPER: u32 = 1 << 1;
pub(super) const LOWER: u32 = 1 << 2;
pub(super) const TITLE: u32 = 1 << 3;
pub(super) const MODIFIER_LETTER: u32 = 1 << 4;
pub(super) const OTHER_LETTER: u32 = 1 << 5;
pub(super) const NON_SPACING_MARK: u32 = 1 << 6;
pub(super) const ENCLOSING_MARK: u32 = 1 << 7;
pub(super) const SPACING_MARK: u32 = 1 << 8;
pub(super) const DECIMAL_DIGIT: u32 = 1 << 9;
pub(super) const LETTER_NUMBER: u32 = 1 << 10;
pub(super) const OTHER_NUMBER: u32 = 1 << 11;
pub(super) const SPACE_SEPARATOR: u32 = 1 << 12;
pub(super) const LINE_SEPARATOR: u32 = 1 << 13;
pub(super) const PARAGRAPH_SEPARATOR: u32 = 1 << 14;
pub(super) const CONTROL: u32 = 1 << 15;
pub(super) const FORMAT: u32 = 1 << 16;
pub(super) const PRIVATE_USE: u32 = 1 << 18;
pub(super) const SURROGATE: u32 = 1 << 19;
pub(super) const DASH: u32 = 1 << 20;
pub(super) const OPENING: u32 = 1 << 21;
pub(super) const CLOSING: u32 = 1 << 22;
pub(super) const CONNECTOR: u32 = 1 << 23;
pub(super) const OTHER_PUNCTUATION: u32 = 1 << 24;
pub(super) const MATH_SYMBOL: u32 = 1 << 25;
pub(super) const CURRENCY_SYMBOL: u32 = 1 << 26;
pub(super) const MODIFIER_SYMBOL: u32 = 1 << 27;
pub(super) const OTHER_SYMBOL: u32 = 1 << 28;
pub(super) const INITIAL_QUOTE: u32 = 1 << 29;
pub(super) const FINAL_QUOTE: u32 = 1 << 30;

pub(super) const CASED: u32 = UPPER | LOWER | TITLE;
pub(super) const LETTER: u32 = CASED | MODIFIER_LETTER | OTHER_LETTER;
pub(super) const MARK: u32 = NON_SPACING_MARK | ENCLOSING_MARK | SPACING_MARK;
pub(super) const NUMBER: u32 = DECIMAL_DIGIT | LETTER_NUMBER | OTHER_NUMBER;
pub(super) const SEPARATOR: u32 = SPACE_SEPARATOR | LINE_SEPARATOR | PARAGRAPH_SEPARATOR;
pub(super) const OTHER: u32 = UNASSIGNED | CONTROL | FORMAT | PRIVATE_USE | SURROGATE;
pub(super) const PUNCTUATION: u32 =
    DASH | OPENING | CLOSING | CONNECTOR | OTHER_PUNCTUATION | INITIAL_QUOTE | FINAL_QUOTE;
pub(super) const SYMBOL: u32 = MATH_SYMBOL | CURRENCY_SYMBOL | MODIFIER_SYMBOL | OTHER_SYMBOL;

const ALTERNATING_FROM_LOWER: u32 = 17;
const ALTERNATING_FROM_UPPER: u32 = 31;

/// The bit of `Character.getType`, one of the constants above.
pub(super) fn category(cp: u32) -> u32 {
    let run = CATEGORY_RUNS[CATEGORY_RUNS.partition_point(|run| run >> 5 <= cp) - 1];
    let odd = (cp - (run >> 5)) % 2 == 1;
    match run & 31 {
        ALTERNATING_FROM_LOWER => [LOWER, UPPER][usize::from(odd)],
        ALTERNATING_FROM_UPPER => [UPPER, LOWER][usize::from(odd)],
        kind => 1 << kind,
    }
}

/// A `char` property of the standard library, cut back to the code points Java 25 assigns.
fn assigned(cp: u32, property: fn(char) -> bool) -> bool {
    char::from_u32(cp).is_some_and(property) && category(cp) != UNASSIGNED
}

pub(super) fn is_alphabetic(cp: u32) -> bool {
    assigned(cp, char::is_alphabetic)
}

pub(super) fn is_lower_case(cp: u32) -> bool {
    category(cp) == LOWER || assigned(cp, char::is_lowercase)
}

pub(super) fn is_upper_case(cp: u32) -> bool {
    category(cp) == UPPER || assigned(cp, char::is_uppercase)
}

pub(super) fn is_cased(cp: u32) -> bool {
    is_lower_case(cp) || is_upper_case(cp) || category(cp) == TITLE
}

pub(super) fn is_white_space(cp: u32) -> bool {
    matches!(cp, 0x09..=0x0D | 0x85) || category(cp) & SEPARATOR != 0
}

pub(super) fn is_java_whitespace(cp: u32) -> bool {
    matches!(cp, 0x09..=0x0D | 0x1C..=0x1F)
        || (category(cp) & SEPARATOR != 0 && !matches!(cp, 0xA0 | 0x2007 | 0x202F))
}

pub(super) fn is_word(cp: u32) -> bool {
    is_alphabetic(cp)
        || category(cp) & (MARK | DECIMAL_DIGIT | CONNECTOR) != 0
        || matches!(cp, 0x200C | 0x200D)
}

pub(super) fn is_hex_digit(cp: u32) -> bool {
    matches!(cp, 0x41..=0x46 | 0x61..=0x66 | 0xFF21..=0xFF26 | 0xFF41..=0xFF46)
        || category(cp) == DECIMAL_DIGIT
}

pub(super) fn is_identifier_ignorable(cp: u32) -> bool {
    matches!(cp, 0x00..=0x08 | 0x0E..=0x1B | 0x7F..=0x9F) || category(cp) == FORMAT
}

/// `Character.toUpperCase(int)`: the simple mapping, where `char` offers the full one.
pub(super) fn to_upper(cp: u32) -> u32 {
    let title_only = match cp {
        0x1F80..=0x1F87 | 0x1F90..=0x1F97 | 0x1FA0..=0x1FA7 => Some(cp + 8),
        0x1FB3 | 0x1FC3 | 0x1FF3 => Some(cp + 9),
        _ => None,
    };
    title_only.unwrap_or_else(|| simple(cp, char::from_u32(cp).map(char::to_uppercase)))
}

/// The simple lowercase mapping, where `char` offers the full one.
pub(super) fn to_lower(cp: u32) -> u32 {
    if cp == 0x130 {
        return 0x69;
    }
    simple(cp, char::from_u32(cp).map(char::to_lowercase))
}

fn simple(cp: u32, mapped: Option<impl Iterator<Item = char>>) -> u32 {
    let Some(mut mapped) = mapped else { return cp };
    match (mapped.next(), mapped.next()) {
        (Some(only), None) if category(cp) != UNASSIGNED && category(only.into()) != UNASSIGNED => {
            only.into()
        }
        _ => cp,
    }
}

/// The folding Java's case-insensitive nodes compare: lowercase of uppercase.
pub(super) fn fold(cp: u32) -> u32 {
    to_lower(to_upper(cp))
}

/// Whether `cp` is behind an odd number of `edges`.
fn within(edges: &[u32], cp: u32) -> bool {
    edges.partition_point(|&edge| edge <= cp) % 2 == 1
}

pub(super) fn is_ideographic(cp: u32) -> bool {
    within(IDEOGRAPHIC, cp)
}

pub(super) fn is_mirrored(cp: u32) -> bool {
    within(MIRRORED, cp)
}

pub(super) fn is_emoji(cp: u32) -> bool {
    within(EMOJI, cp)
}

pub(super) fn is_emoji_presentation(cp: u32) -> bool {
    within(EMOJI_PRESENTATION, cp)
}

pub(super) fn is_emoji_modifier_base(cp: u32) -> bool {
    within(EMOJI_MODIFIER_BASE, cp)
}

pub(super) fn is_emoji_component(cp: u32) -> bool {
    within(EMOJI_COMPONENT, cp)
}

pub(super) fn is_extended_pictographic(cp: u32) -> bool {
    within(EXTENDED_PICTOGRAPHIC, cp)
}

/// Letters, letter numbers and Unicode's `Other_ID_Start`.
pub(super) fn is_unicode_identifier_start(cp: u32) -> bool {
    category(cp) & (LETTER | LETTER_NUMBER) != 0
        || matches!(cp, 0x1885 | 0x1886 | 0x2118 | 0x212E | 0x309B | 0x309C)
}

/// The start characters, digits, marks, connectors, ignorable ones and Unicode's `Other_ID_Continue`.
pub(super) fn is_unicode_identifier_part(cp: u32) -> bool {
    is_unicode_identifier_start(cp)
        || category(cp) & (CONNECTOR | DECIMAL_DIGIT | SPACING_MARK | NON_SPACING_MARK) != 0
        || is_identifier_ignorable(cp)
        || matches!(
            cp,
            0xB7 | 0x387 | 0x1369..=0x1371 | 0x19DA | 0x30FB | 0xFF65
        )
}

/// The number of the `first code point << 9 | number` run that holds `cp`.
fn run_number(runs: &[u32], cp: u32) -> u32 {
    runs[runs.partition_point(|run| run >> 9 <= cp) - 1] & 0x1FF
}

/// `Character.UnicodeScript.of`, as the number [`script_number`] gives.
pub(super) fn script(cp: u32) -> u32 {
    run_number(SCRIPT_RUNS, cp)
}

/// `Character.UnicodeBlock.of`, as the number [`block_number`] gives.
pub(super) fn block(cp: u32) -> u32 {
    run_number(BLOCK_RUNS, cp)
}

/// `Character.UnicodeScript.forName`.
pub(super) fn script_number(name: &str) -> Option<u32> {
    let name = name.to_uppercase();
    let index = SCRIPTS.binary_search_by_key(&name.as_str(), |(known, _)| known);
    index.ok().map(|index| SCRIPTS[index].1)
}

/// `Character.UnicodeBlock.forName`: spelled with spaces, without, or as its constant.
pub(super) fn block_number(name: &str) -> Option<u32> {
    const NO_CONSTANT: [&str; 3] = [
        "GREEK AND COPTIC",
        "CYRILLIC SUPPLEMENT",
        "COMBINING DIACRITICAL MARKS FOR SYMBOLS",
    ];
    let name = name.to_uppercase();
    let spells = |block: &str| {
        name == block
            || name.bytes().eq(block.bytes().filter(|b| *b != b' '))
            || (!NO_CONSTANT.contains(&block)
                && name.bytes().eq(block.bytes().map(|b| match b {
                    b' ' | b'-' => b'_',
                    other => other,
                })))
    };
    let found = BLOCKS.iter().find(|(block, _)| spells(block));
    found.map(|(_, number)| *number)
}
