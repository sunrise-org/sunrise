//! Rows recorded from Java 25, the Unicode data it answers with, and the limits.
use super::*;

/// Reads `{U+1F600}` as the character it names; every other character stands for itself.
fn unescape(field: &str) -> String {
    let mut parts = field.split("{U+");
    let mut text = parts.next().unwrap().to_owned();
    for part in parts {
        let (hex, rest) = part.split_once('}').unwrap();
        text.push(char::from_u32(u32::from_str_radix(hex, 16).unwrap()).unwrap());
        text.push_str(rest);
    }
    text
}

fn looking_at(pattern: &str, input: &str) -> Result<Option<usize>, MatchError> {
    Pattern::new(pattern).unwrap().looking_at(input, 0)
}

/// Each row: pattern, text before the region, region, and `error`, `-` or the spans of all groups in the region.
#[test]
fn patterns_match_as_recorded_from_java() {
    for row in include_str!("java25_vectors.tsv").lines() {
        let [pattern, before, input, expected] = row.split('\t').collect::<Vec<_>>()[..] else {
            panic!("{row}");
        };
        let (pattern, before) = (unescape(pattern), unescape(before));
        let text: Vec<u16> = format!("{before}{}", unescape(input))
            .encode_utf16()
            .collect();
        let from = before.encode_utf16().count();
        let relative = |at: i32| if at < 0 { at } else { at - from as i32 };
        let found = match parser::parse(&pattern) {
            Err(_) => "error".to_owned(),
            Ok(program) => match matcher::spans(&program, &text, from).unwrap() {
                None => "-".to_owned(),
                Some(spans) => spans
                    .iter()
                    .map(|&(start, end)| format!("{},{}", relative(start), relative(end)))
                    .collect::<Vec<_>>()
                    .join(" "),
            },
        };
        assert_eq!(found, expected, "{row}");
    }
}

/// `h = h * 31 + f(c)` over U+0000..=U+1FFFF, computed by Java 25 for the same functions.
#[test]
fn character_data_is_java_25s() {
    let hash = |f: fn(u32) -> u32| {
        (0..=0x1_FFFF).fold(0u32, |hash, cp| hash.wrapping_mul(31).wrapping_add(f(cp)))
    };
    assert_eq!(
        hash(|cp| unicode::category(cp).trailing_zeros()),
        3_400_262_274
    );
    assert_eq!(hash(unicode::to_upper), 3_300_665_298);
    assert_eq!(hash(unicode::to_lower), 2_617_190_601);
    let cases = |cp| {
        u32::from(unicode::is_alphabetic(cp))
            + 2 * u32::from(unicode::is_lower_case(cp))
            + 4 * u32::from(unicode::is_upper_case(cp))
    };
    assert_eq!(hash(cases), 2_335_900_683);
    // Scripts and blocks count as Java's loop meets them; the recorded rows tie their names to them.
    assert_eq!(hash(unicode::script), 1_125_092_525);
    assert_eq!(hash(unicode::block), 4_192_681_216);
    let properties = |cp| {
        [
            unicode::is_ideographic,
            unicode::is_mirrored,
            unicode::is_emoji,
            unicode::is_emoji_presentation,
            |cp| matches!(cp, 0x1F3FB..=0x1F3FF),
            unicode::is_emoji_modifier_base,
            unicode::is_emoji_component,
            unicode::is_extended_pictographic,
            unicode::is_unicode_identifier_start,
            unicode::is_unicode_identifier_part,
        ]
        .iter()
        .enumerate()
        .map(|(bit, property)| u32::from(property(cp)) << bit)
        .sum()
    };
    assert_eq!(hash(properties), 1_056_637_371);
}

#[test]
fn unsupported_constructs_are_valid_until_used() {
    for pattern in [r"\X", r"a\b{g}", "(?c)[a]", r"a|\X"] {
        assert!(
            matches!(looking_at(pattern, "a"), Err(MatchError::Unsupported(_))),
            "{pattern}"
        );
    }
    for name in [
        "InB asicLatin",
        "InGREEK_AND_COPTIC",
        "IsLatinn",
        "sc=",
        "x=Latin",
    ] {
        assert!(Pattern::new(&format!("\\p{{{name}}}")).is_err(), "{name}");
    }
}

#[test]
fn matches_end_in_bytes_and_start_at_the_cursor() {
    let pattern = Pattern::new("[a-zé😀]+").unwrap();
    assert_eq!(pattern.looking_at("x 😀éa 1", 2), Ok(Some(9)));
    assert_eq!(pattern.looking_at("x 😀éa", 2), Ok(Some(9)));
    assert_eq!(pattern.looking_at("x 😀éa", 1), Ok(None));
    assert_eq!(
        Pattern::new(r"^b(?<!ab)").unwrap().looking_at("ab", 1),
        Ok(Some(2))
    );
    assert_eq!(looking_at("", ""), Ok(Some(0)));
}

#[test]
fn hostile_patterns_end_in_an_error() {
    let nested = |open: &str, close: &str| open.repeat(16_000) + "a" + &close.repeat(16_000);
    for pattern in [
        nested("(", ")"),
        nested("[^", "]"),
        nested("(?=", ")"),
        "a|".repeat(16_000),
    ] {
        assert_eq!(looking_at(&pattern, "a"), Err(MatchError::TooLarge));
    }
    assert!(Pattern::new(&"(".repeat(32_767)).is_err());
    assert!(Pattern::new(&"[".repeat(32_767)).is_err());

    let input = "a".repeat(256);
    for pattern in [r"(a*)*\1b", "(?=a){2147483647}", "a*a*a*a*a*b"] {
        assert_eq!(
            looking_at(pattern, &input),
            Err(MatchError::StepLimit),
            "{pattern}"
        );
    }
    for pattern in [
        "a{2147483647}",
        "(?:a{2147483647}){2147483647}",
        "(?:a|b)*c",
    ] {
        assert_eq!(looking_at(pattern, &input), Ok(None), "{pattern}");
    }
    assert!(Pattern::new("a{2147483648}").is_err());
}

#[test]
fn compiled_patterns_are_bounded() {
    let first = Pattern::new("cached0").unwrap();
    for i in 0..3 * MAX_COMPILED {
        assert!(looking_at(&format!("cached{i}"), "cached").is_ok());
    }
    assert!(RECENT.lock().unwrap().len() <= MAX_COMPILED);
    assert_eq!(first.looking_at("cached0", 0), Ok(Some(7)));
}

#[test]
fn a_failing_pattern_is_logged_once_and_a_tree_of_them_briefly() {
    let alone = Pattern::new(r"\X").unwrap();
    assert_eq!(alone.report(), Some(Report::Pattern));
    assert_eq!(alone.clone().report(), None);

    let reports = Reports::default();
    let tree: Vec<Pattern> = (0..MAX_REPORTS + 100)
        .map(|_| Pattern::new(r"\X").unwrap().reporting_to(&reports))
        .collect();
    let logged: Vec<Report> = tree.iter().filter_map(Pattern::report).collect();
    let (whole, left_out) = logged.split_at(MAX_REPORTS as usize);
    assert!(whole.iter().all(|report| *report == Report::Pattern));
    assert_eq!(left_out, [1, 2, 4, 8, 16, 32, 64].map(Report::LeftOut));
    assert_eq!(tree.iter().find_map(Pattern::report), None);
}
