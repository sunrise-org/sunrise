use std::fmt::Write;

use super::*;
use crate::limits::Limits;
use crate::pp::macros::WorkStats;
use crate::pp::{DialectPolicy, NoIncludes, ResolvedInclude};
use crate::stage::StageKind;

struct Measurement {
    result: Result<PreprocessedStage, CompileError>,
    stats: WorkStats,
    emitted_bytes: usize,
    comment_prefix_bytes: usize,
}

fn measure(source: &str, dialect: &DialectPolicy, includes: &dyn IncludeResolver) -> Measurement {
    let limits = Limits::default();
    assert!(source.len() <= limits.max_source_bytes);
    let input = PreprocessInput {
        stage: StageKind::Fragment,
        file: "budget.fsh",
        dir: "",
        source,
        defines: &[],
        dialect,
        limits: &limits,
    };
    let mut engine = Engine::new(&input, includes);
    engine.run();
    let stats = engine.macros.stats.clone();
    let emitted_bytes = engine.out.len();
    let comment_prefix_bytes = engine.comment_prefix_bytes.get();
    assert!(comment_prefix_bytes <= limits.max_source_bytes);
    let paid = stats.spent.get();
    let materialized = stats.body_bytes.get()
        + stats.argument_visits.get()
        + stats.argument_bytes_copied.get()
        + stats.paste_bytes.get()
        + stats.placeholders.get();
    assert!(paid <= limits.max_macro_work, "{stats:?}");
    assert!(materialized <= paid, "{stats:?}");
    assert!(emitted_bytes <= paid + limits.max_source_bytes, "{stats:?}");
    Measurement {
        result: engine.finish(),
        stats,
        emitted_bytes,
        comment_prefix_bytes,
    }
}

fn strict(source: &str) -> Measurement {
    measure(source, &DialectPolicy::default(), &NoIncludes)
}

fn assert_exhausted(measurement: &Measurement, file: &str, line: u32) {
    let error = measurement.result.as_ref().unwrap_err();
    assert!(
        error.diagnostics.iter().any(|d| {
            d.code == DiagCode::MacroWorkExceeded
                && d.severity == Severity::Error
                && d.file == file
                && d.line == line
                && d.column > 0
        }),
        "{:?}",
        error.diagnostics
    );
}

fn doubling(last: usize, function: bool, initial: &str) -> String {
    let mut source = if function {
        format!("#define M0(x) {initial}\n")
    } else {
        format!("#define M0 {initial}\n")
    };
    for i in 1..=last {
        let prev = i - 1;
        if function {
            writeln!(source, "#define M{i}(x) M{prev}(x) M{prev}(x)").unwrap();
        } else {
            writeln!(source, "#define M{i} M{prev} + M{prev}").unwrap();
        }
    }
    source
}

#[test]
fn function_doubling_reserves_before_replacement() {
    let mut source = doubling(20, true, "x");
    source.push_str("M20(value)\n");
    let measured = strict(&source);
    assert_exhausted(&measured, "budget.fsh", 22);
    assert_eq!(measured.emitted_bytes, 0);
    assert!(measured.stats.body_bytes.get() > 0);
}

#[test]
fn condition_object_doubling_stops_before_evaluation() {
    let mut source = doubling(39, false, "1");
    source.push_str("#if M39\nfloat live;\n#endif\n");
    let measured = strict(&source);
    assert_exhausted(&measured, "budget.fsh", 41);
    assert_eq!(measured.emitted_bytes, 0);
}

#[test]
fn unclosed_call_scan_is_metered_and_does_not_copy_arguments() {
    let mut source = String::from("#define F(x) x\n");
    source.push_str(&"F(".repeat(4096));
    source.push_str("\nfloat after;\n");
    let measured = strict(&source);
    assert_exhausted(&measured, "budget.fsh", 2);
    assert_eq!(measured.stats.argument_bytes_copied.get(), 0);
    assert_eq!(
        measured.stats.argument_visits.get(),
        Limits::default().max_macro_work
    );

    let small = strict("#define F(x) x\nF(F(1\n");
    assert_eq!(small.result.unwrap().text, "F(F(1\n");
    assert_eq!(small.stats.argument_visits.get(), 0);
}

#[test]
fn long_argument_copies_pay_for_spelling_bytes() {
    let mut source = format!("#define F(x){}\n", " x".repeat(128));
    writeln!(source, "F({})", "a".repeat(65536)).unwrap();
    let measured = strict(&source);
    assert_exhausted(&measured, "budget.fsh", 2);
    assert_eq!(measured.emitted_bytes, 0);
    assert!(measured.stats.argument_bytes_copied.get() > Limits::default().max_macro_work / 2);
}

#[test]
fn long_pastes_pay_for_append_and_relex() {
    let mut source = format!("#define F(x){}\n", " x##x".repeat(48));
    writeln!(source, "F({})", "a".repeat(32768)).unwrap();
    let measured = strict(&source);
    assert_exhausted(&measured, "budget.fsh", 2);
    assert_eq!(measured.emitted_bytes, 0);
    assert!(measured.stats.paste_bytes.get() > 0);
}

#[test]
fn empty_paste_operands_reserve_placeholder_slots() {
    let source = format!("#define P(x){}\nP()\n", " x##x".repeat(8192));
    let measured = strict(&source);
    assert_eq!(measured.result.unwrap().text.lines().count(), 1);
    assert_eq!(measured.stats.placeholders.get(), 16384);
    assert!(measured.stats.spent.get() < Limits::default().max_macro_work / 32);
}

#[test]
fn multiline_probe_consumes_each_argument_token_once() {
    let prefix = "#define O 3\n#define F(x) x\n";
    let argument = " + 2".repeat(512);
    let source = format!(
        "{prefix}O F(1{}\n)\nfloat after;\n",
        format!("\n{argument}").repeat(48)
    );
    let flat = source
        .replace(&format!("\n{argument}"), &format!(" {argument}"))
        .replace("\n)", " )");
    let multiline = strict(&source);
    let single = strict(&flat);
    let compact = |text: String| text.split_whitespace().collect::<String>();
    assert_eq!(
        compact(multiline.result.unwrap().text),
        compact(single.result.unwrap().text)
    );
    assert_eq!(
        multiline.stats.body_bytes.get(),
        single.stats.body_bytes.get()
    );
    assert!(multiline.stats.argument_visits.get() <= single.stats.argument_visits.get() + 48);
    assert!(multiline.stats.spent.get() < Limits::default().max_macro_work / 4);
}

#[test]
fn huge_unused_definition_validates_without_expansion_tokens() {
    let body = "!".repeat(1024 * 1024);
    let source = format!("#define P {body}\nfloat live;\n");
    let measured = strict(&source);
    assert_eq!(measured.result.unwrap().text, "float live;\n");
    assert_eq!(measured.stats.definition_bytes.get(), body.len());
    assert_eq!(measured.stats.body_bytes.get(), 0);
    assert_eq!(measured.stats.spent.get(), 0);
}

#[test]
fn large_redefinition_comparisons_are_metered_including_line() {
    for name in ["P", "__LINE__"] {
        let mut source = format!("#define {name} a{}b\n", " ".repeat(512 * 1024));
        source.push_str(&format!("#define {name} a c\n").repeat(10));
        let measured = strict(&source);
        assert_exhausted(&measured, "budget.fsh", 9);
        assert_eq!(measured.stats.body_bytes.get(), 0);
    }
}

#[test]
fn nested_argument_preexpansion_copies_have_a_byte_budget() {
    let source = format!(
        "#define I(x) x\n{}{}{}\n",
        "I(".repeat(96),
        "p".repeat(128 * 1024),
        ")".repeat(96)
    );
    let measured = strict(&source);
    assert_exhausted(&measured, "budget.fsh", 2);
    assert_eq!(measured.emitted_bytes, 0);
}

#[test]
fn predefined_line_and_file_digits_use_the_shared_budget() {
    let source = format!(
        "#line 4000000000 4294967295\n{}\n",
        "__LINE__ __FILE__ ".repeat(8192)
    );
    let measured = strict(&source);
    let text = measured.result.unwrap().text;
    assert_eq!(text, format!("{}\n", "4000000000 4294967295 ".repeat(8192)));
    assert_eq!(measured.stats.spent.get(), 8192 * 20);
}

struct RepeatInclude;

impl IncludeResolver for RepeatInclude {
    fn resolve(&self, req: IncludeRequest<'_>) -> Result<Option<ResolvedInclude>, IncludeError> {
        req.check_source_size("BIG\n".len() * 4)?;
        req.check_metadata_size("repeat.glsl".len())?;
        Ok(Some(ResolvedInclude {
            file: "repeat.glsl".into(),
            dir: "".into(),
            source: "BIG\n".repeat(4),
        }))
    }
}

#[test]
fn include_reentry_spends_the_remaining_stage_budget() {
    let source = format!(
        "#define BIG {}\n#include <repeat>\n#include <repeat>\n",
        "a".repeat(700000)
    );
    let measured = measure(&source, &DialectPolicy::default(), &RepeatInclude);
    assert_exhausted(&measured, "repeat.glsl", 2);
    assert_eq!(measured.emitted_bytes, 5 * 700001);
}

#[test]
fn generated_defined_preserves_operand_and_charges_replacement() {
    let source = format!(
        "#define HAS defined\n#define P {}\n#if HAS(P)\nfloat live;\n#endif\n",
        "!".repeat(512 * 1024)
    );
    let measured = strict(&source);
    assert_eq!(measured.result.unwrap().text, "float live;\n");
    assert_eq!(measured.stats.body_bytes.get(), "defined".len());
    assert!(measured.stats.spent.get() < Limits::default().max_macro_work / 1024);

    let mut many = doubling(39, false, "defined(P)");
    many.push_str("#if M39\nfloat live;\n#endif\n");
    assert_exhausted(&strict(&many), "budget.fsh", 41);
}

#[test]
fn lenient_recovery_keeps_fatal_budget_error_after_diagnostic_cap() {
    let mut source = "#error earlier\n".repeat(80);
    source.push_str(&doubling(39, false, "1"));
    source.push_str("#if M39\n#endif\n");
    let dialect = DialectPolicy {
        lenient_conditionals: true,
        ..DialectPolicy::default()
    };
    let measured = measure(&source, &dialect, &NoIncludes);
    assert_exhausted(&measured, "budget.fsh", 121);
    assert_eq!(
        measured.result.unwrap_err().diagnostics.len(),
        Limits::default().max_diagnostics
    );
}

#[test]
fn pasted_macro_name_is_rescanned_with_remaining_budget() {
    let mut source = doubling(25, false, "1");
    source.push_str("#define CAT(a,b) a##b\nCAT(M,25)\n");
    let measured = strict(&source);
    assert_exhausted(&measured, "budget.fsh", 28);
    assert!(measured.stats.paste_bytes.get() > 0);

    let small = strict("#define CAT(a,b) a##b\n#define AB 7\nCAT(A,B)\n");
    assert_eq!(small.result.unwrap().text, "7\n");
    assert!(small.stats.spent.get() <= 64);
}

#[test]
fn hash_before_parameter_uses_existing_token_substitution() {
    let measured = strict("#define HASH(x) #x\nHASH(a)\n");
    assert_eq!(measured.result.unwrap().text, "#a\n");
    assert_eq!(measured.stats.argument_bytes_copied.get(), 1);
    assert!(measured.stats.spent.get() <= 64);
}

#[test]
fn multiline_comments_do_not_recheck_an_authored_prefix() {
    let prefix = format!("{}float live;", " ".repeat(256 * 1024));
    let source = format!("{prefix}{}\n", "/* line\n*/".repeat(256));
    let measured = strict(&source);
    assert_eq!(
        measured.result.unwrap().text,
        format!("{prefix}{}\n", " ".repeat(256))
    );
    assert_eq!(measured.comment_prefix_bytes, prefix.len());
}

#[test]
fn injected_defines_are_bounded_before_copying() {
    let limits = Limits::default();
    let input = PreprocessInput {
        stage: StageKind::Fragment,
        file: "budget.fsh",
        dir: "",
        source: "",
        defines: &[crate::pp::MacroDefine::value(
            "BIG",
            "a".repeat(limits.max_macro_work),
        )],
        dialect: &DialectPolicy::default(),
        limits: &limits,
    };
    let mut engine = Engine::new(&input, &NoIncludes);
    engine.run();
    assert!(!engine.macros.is_defined("BIG"));
    assert_eq!(engine.macros.stats.spent.get(), 0);
    let error = engine.finish().unwrap_err();
    assert_eq!(error.diagnostics[0].code, DiagCode::MacroWorkExceeded);
    assert_eq!(
        (error.diagnostics[0].line, error.diagnostics[0].column),
        (1, 1)
    );
}

#[test]
fn resolver_metadata_is_bounded_before_interning() {
    struct LongPath;

    impl IncludeResolver for LongPath {
        fn resolve(&self, _: IncludeRequest<'_>) -> Result<Option<ResolvedInclude>, IncludeError> {
            Ok(Some(ResolvedInclude {
                file: "p".repeat(Limits::default().max_macro_work + 1),
                dir: String::new(),
                source: String::new(),
            }))
        }
    }

    let measured = measure("#include <p>\n", &DialectPolicy::default(), &LongPath);
    let error = measured.result.unwrap_err();
    assert_eq!(error.diagnostics[0].code, DiagCode::SourceTooLarge);
    assert_eq!(
        (error.diagnostics[0].line, error.diagnostics[0].column),
        (1, 1)
    );
    assert_eq!(measured.stats.spent.get(), 0);
}

const ROOT_INCLUDE: &str = "\n#include <outer>\n";
const OUTER_INCLUDE: &str = "#include <inner>\n";
const INNER_INCLUDE: &str = "float live;\n";

#[derive(Default)]
struct CheckedIncludes {
    allowances: std::cell::RefCell<Vec<usize>>,
    copied_bytes: std::cell::Cell<usize>,
}

impl IncludeResolver for CheckedIncludes {
    fn resolve(&self, req: IncludeRequest<'_>) -> Result<Option<ResolvedInclude>, IncludeError> {
        self.allowances
            .borrow_mut()
            .push(req.remaining_source_bytes);
        let source = match req.path {
            "outer" => OUTER_INCLUDE,
            "inner" => INNER_INCLUDE,
            _ => return Ok(None),
        };
        req.check_source_size(source.len())?;
        req.check_metadata_size(req.path.len())?;
        self.copied_bytes
            .set(self.copied_bytes.get() + source.len());
        Ok(Some(ResolvedInclude {
            file: req.path.to_owned(),
            dir: String::new(),
            source: source.to_owned(),
        }))
    }
}

fn preprocess_include(
    includes: &dyn IncludeResolver,
    allowance: usize,
) -> Result<PreprocessedStage, CompileError> {
    preprocess(
        &PreprocessInput {
            stage: StageKind::Fragment,
            file: "budget.fsh",
            dir: "",
            source: ROOT_INCLUDE,
            defines: &[],
            dialect: &DialectPolicy::default(),
            limits: &Limits {
                max_source_bytes: ROOT_INCLUDE.len() + allowance,
                ..Limits::default()
            },
        },
        includes,
    )
}

#[test]
fn include_resolver_rejects_before_copying() {
    let includes = CheckedIncludes::default();
    let error = preprocess_include(&includes, OUTER_INCLUDE.len() - 1).unwrap_err();
    let diag = &error.diagnostics[0];
    assert_eq!(diag.code, DiagCode::SourceTooLarge);
    assert_eq!(
        (diag.file.as_str(), diag.line, diag.column),
        ("budget.fsh", 2, 1)
    );
    assert_eq!(includes.copied_bytes.get(), 0);
}

#[test]
fn nested_includes_share_one_allowance_and_can_fit_exactly() {
    let allowance = OUTER_INCLUDE.len() + INNER_INCLUDE.len();
    let includes = CheckedIncludes::default();
    let result = preprocess_include(&includes, allowance).unwrap();
    assert_eq!(result.text, INNER_INCLUDE);
    assert_eq!(
        *includes.allowances.borrow(),
        [allowance, INNER_INCLUDE.len()]
    );
    assert_eq!(includes.copied_bytes.get(), allowance);

    let includes = CheckedIncludes::default();
    let error = preprocess_include(&includes, allowance - 1).unwrap_err();
    let diag = &error.diagnostics[0];
    assert_eq!(diag.code, DiagCode::SourceTooLarge);
    assert_eq!(
        (diag.file.as_str(), diag.line, diag.column),
        ("outer", 1, 1)
    );
    assert_eq!(
        *includes.allowances.borrow(),
        [allowance - 1, INNER_INCLUDE.len() - 1]
    );
    assert_eq!(includes.copied_bytes.get(), OUTER_INCLUDE.len());
}

#[test]
fn engine_rejects_oversized_object_from_noncompliant_resolver() {
    struct UncheckedInclude;

    impl IncludeResolver for UncheckedInclude {
        fn resolve(&self, _: IncludeRequest<'_>) -> Result<Option<ResolvedInclude>, IncludeError> {
            Ok(Some(ResolvedInclude {
                file: "outer".to_owned(),
                dir: String::new(),
                source: INNER_INCLUDE.to_owned(),
            }))
        }
    }

    let error = preprocess_include(&UncheckedInclude, INNER_INCLUDE.len() - 1).unwrap_err();
    let diag = &error.diagnostics[0];
    assert_eq!(diag.code, DiagCode::SourceTooLarge);
    assert_eq!(
        (diag.file.as_str(), diag.line, diag.column),
        ("budget.fsh", 2, 1)
    );
}
