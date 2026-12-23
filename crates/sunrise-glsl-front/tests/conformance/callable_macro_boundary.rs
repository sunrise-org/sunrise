use sunrise_glsl_front::env::StageSource;
use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::pp::macros::Macros;
use sunrise_glsl_front::pp::{DialectPolicy, NoIncludes, PreprocessInput};
use sunrise_glsl_front::stage::StageKind;

use crate::common::{
    MINIMAL_COMPAT_VERT, MapIncludes, compat_env, compile_stages, validate_all_stages,
};

fn macros() -> Macros {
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

fn locate_substr(pp: &sunrise_glsl_front::pp::PreprocessedStage, needle: &str) -> (String, u32) {
    let pos = pp
        .text
        .find(needle)
        .unwrap_or_else(|| panic!("missing `{needle}` in:\n{}", pp.text));
    let origin = pp
        .source_map
        .resolve(pos as u32)
        .unwrap_or_else(|| panic!("no origin for `{needle}` at byte {pos}"));
    (pp.source_map.file_name(origin.file).to_owned(), origin.line)
}

#[test]
fn an_object_alias_can_take_arguments_from_the_source() {
    assert_eq!(macros().expand("ROUTE(9)"), "((9) + 3)");
}

#[test]
fn produced_names_and_nested_arguments_are_rescanned_with_the_source() {
    let macros = macros();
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
fn recursive_tokens_stay_hidden_without_disabling_independent_source_calls() {
    let mut macros = macros();
    macros.define("NAME", "FUNC");
    macros.define_function("FUNC", vec!["x".into()], "NAME");
    macros.define_function("SELF", vec!["x".into()], "x SELF");
    macros.define("LEFT", "RIGHT");
    macros.define("RIGHT", "LEFT");
    for (source, expected) in [
        ("NAME(1)(2)", "FUNC(2)"),
        ("PASS(NAME)(1)(2)", "FUNC(2)"),
        ("CAT(FU, NC)(1)(2)", "FUNC(2)"),
        ("SELF(SELF)(3)", "SELF SELF(3)"),
        ("PASS(SELF(2))(3)", "2 SELF(3)"),
        ("LEFT(8)", "LEFT(8)"),
        ("PASS(PASS)(6)", "PASS(6)"),
        ("ROUTE(1) ROUTE(2)", "((1) + 3) ((2) + 3)"),
    ] {
        assert_eq!(macros.expand(source), expected, "{source}");
    }
}

#[test]
fn empty_paste_operands_preserve_an_arguments_recursive_hiding() {
    let mut macros = macros();
    macros.define_function("SPIN", vec![], "SPIN");
    macros.define_function("KEEP_LEFT", vec!["x".into()], "CAT(x, )");
    macros.define_function("KEEP_RIGHT", vec!["x".into()], "CAT(, x)");
    for source in ["KEEP_LEFT(SPIN())()", "KEEP_RIGHT(SPIN())()"] {
        assert_eq!(macros.expand(source), "SPIN()", "{source}");
    }
}

#[test]
fn only_a_following_source_parenthesis_forms_a_call() {
    let mut macros = macros();
    macros.define("OPEN", "(");
    for (source, expected) in [
        ("OFFSET ROUTE suffix(5)", "OFFSET OFFSET suffix(5)"),
        ("ROUTE + (7)", "OFFSET + (7)"),
        ("ROUTE(1", "OFFSET(1"),
        ("OFFSET OPEN 7)", "OFFSET ( 7)"),
        ("ROUTE_suffix(7)", "ROUTE_suffix(7)"),
    ] {
        assert_eq!(macros.expand(source), expected, "{source}");
    }
}

const DEFINITIONS: &str = "#define OFFSET(x) ((x) + 3)\n\
#define ROUTE \\\nOFFSET\n\
#define SELECT() ROUTE\n\
#define PASS(x) x\n";

const FRAGMENT: &str = "#version 450 compatibility\n\
#include \"/lib/dispatch.glsl\"\n\
void main() {\n\
    float value = SELECT()(\n\
        PASS(ROUTE)(2.0)\n\
    );\n\
    gl_FragColor = vec4(value / 8.0, 0.0, 0.0, 1.0);\n\
}\n";

#[test]
fn expanded_calls_continue_across_lines_and_keep_original_file_origins() {
    let includes = MapIncludes::new(&[("lib/dispatch.glsl", DEFINITIONS)]);
    let dialect = DialectPolicy::default();
    let limits = Limits::default();
    let pp = sunrise_glsl_front::preprocess_stage(
        &PreprocessInput {
            stage: StageKind::Fragment,
            file: "final.fsh",
            dir: "",
            source: FRAGMENT,
            defines: &[],
            dialect: &dialect,
            limits: &limits,
        },
        &includes,
    )
    .unwrap_or_else(|e| panic!("preprocess failed: {e}"));
    assert!(pp.diagnostics.is_empty(), "{:?}", pp.diagnostics);
    let value_line = pp
        .text
        .lines()
        .find(|l| l.contains("float value"))
        .expect("expanded float value line");
    assert_eq!(compact(value_line), "floatvalue=((((2.0)+3))+3);");
    assert_eq!(locate_substr(&pp, "float value"), ("final.fsh".into(), 4));
    assert_eq!(locate_substr(&pp, "gl_FragColor"), ("final.fsh".into(), 7));

    let stages = [
        StageSource {
            stage: StageKind::Vertex,
            file: "final.vsh",
            dir: "",
            source: MINIMAL_COMPAT_VERT,
        },
        StageSource {
            stage: StageKind::Fragment,
            file: "final.fsh",
            dir: "",
            source: FRAGMENT,
        },
    ];
    let compiled = compile_stages(&stages, &compat_env(), &limits, &includes)
        .unwrap_or_else(|e| panic!("compile failed: {e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
}

#[test]
fn continuation_detection_does_not_consume_preprocessor_directives() {
    let source = "#define ROUTE OFFSET\n#define OFFSET(x) x\nROUTE(\n#define VALUE 9\nVALUE\n)";
    let dialect = DialectPolicy::default();
    let limits = Limits::default();
    let pp = sunrise_glsl_front::preprocess_stage(
        &PreprocessInput {
            stage: StageKind::Fragment,
            file: "final.fsh",
            dir: "",
            source,
            defines: &[],
            dialect: &dialect,
            limits: &limits,
        },
        &NoIncludes,
    )
    .unwrap_or_else(|e| panic!("preprocess failed: {e}"));
    assert!(pp.diagnostics.is_empty(), "{:?}", pp.diagnostics);
    assert_eq!(pp.text.lines().collect::<Vec<_>>(), ["OFFSET(", "9", ")"]);
    assert_eq!(locate_substr(&pp, "OFFSET("), ("final.fsh".into(), 3));
    assert_eq!(locate_substr(&pp, "9"), ("final.fsh".into(), 5));
}

#[test]
fn an_expanded_callable_can_take_an_opening_parenthesis_from_the_next_line() {
    let source = "#define ROUTE OFFSET\n#define OFFSET(x) x\nROUTE\n\n(9)\nfloat after;";
    let dialect = DialectPolicy::default();
    let limits = Limits::default();
    let pp = sunrise_glsl_front::preprocess_stage(
        &PreprocessInput {
            stage: StageKind::Fragment,
            file: "final.fsh",
            dir: "",
            source,
            defines: &[],
            dialect: &dialect,
            limits: &limits,
        },
        &NoIncludes,
    )
    .unwrap_or_else(|e| panic!("preprocess failed: {e}"));
    assert!(pp.diagnostics.is_empty(), "{:?}", pp.diagnostics);
    assert_eq!(pp.text.lines().collect::<Vec<_>>(), ["9", "float after;"]);
    assert_eq!(locate_substr(&pp, "9"), ("final.fsh".into(), 3));
    assert_eq!(locate_substr(&pp, "float after;"), ("final.fsh".into(), 6));
}
