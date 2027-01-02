use sunrise_glsl_front::diag::{DiagCode, Severity};
use sunrise_glsl_front::env::Environment;
use sunrise_glsl_front::limits::{InterfaceLimits, Limits};
use sunrise_glsl_front::stage::StageKind;

use crate::common::{compile_single, validate_all_stages};

const STRUCT: &str = "struct S {\n    vec4 a;\n    vec4 b;\n};";

fn high_location_limits() -> Limits {
    Limits {
        interface: InterfaceLimits {
            inter_stage_variables: u32::MAX,
            vertex_attributes: u32::MAX,
            fragment_outputs: u32::MAX,
        },
        ..Limits::default()
    }
}

fn compile_stage(
    stage: StageKind,
    body: &str,
    env: &Environment,
    limits: &Limits,
) -> Result<sunrise_glsl_front::result::CompiledProgram, sunrise_glsl_front::result::CompileError> {
    let main_body = match stage {
        StageKind::Vertex => "gl_Position = vec4(0.0, 0.0, 0.0, 1.0);",
        _ => "",
    };
    let source = format!("#version 450\n{body}\nvoid main() {{ {main_body} }}\n");
    compile_single(stage, "layout.glsl", &source, env, limits)
}

fn compile_frag_out(
    outputs: &str,
    body: &str,
    env: &Environment,
    limits: &Limits,
) -> Result<sunrise_glsl_front::result::CompiledProgram, sunrise_glsl_front::result::CompileError> {
    let source = format!("#version 430\n{outputs}\nvoid main() {{ {body} }}\n");
    compile_single(StageKind::Fragment, "deferred.fsh", &source, env, limits)
}

#[test]
fn an_interface_variable_whose_locations_pass_u32_is_refused() {
    let env = Environment::default();
    let limits = high_location_limits();
    for (stage, body, line) in [
        (
            StageKind::Fragment,
            "layout(location = 4294967295u) out vec4 c[2];".to_owned(),
            2u32,
        ),
        (
            StageKind::Fragment,
            "layout(location = 4294967294u) out vec4 c[3];".to_owned(),
            2,
        ),
        (
            StageKind::Fragment,
            "layout(location = 4294967295u) in vec4 v[2];".to_owned(),
            2,
        ),
        (
            StageKind::Vertex,
            format!("{STRUCT}\nlayout(location = 4294967295u) out S s;"),
            6,
        ),
        (
            StageKind::Vertex,
            format!("{STRUCT}\nlayout(location = 4294967294u) out S s[2];"),
            6,
        ),
    ] {
        let Err(err) = compile_stage(stage, &body, &env, &limits) else {
            panic!("expected location overflow for:\n{body}");
        };
        assert!(
            err.diagnostics.iter().any(|d| d.severity == Severity::Error
                && d.code == DiagCode::LocationOverflow
                && d.line == line),
            "{body}\n{:?}",
            err.diagnostics
        );
    }

    for (stage, body) in [
        (
            StageKind::Fragment,
            "layout(location = 4294967295u) out vec4 c[1];".to_owned(),
        ),
        (
            StageKind::Fragment,
            "layout(location = 4294967294u) out vec4 c[2];".to_owned(),
        ),
        (
            StageKind::Vertex,
            format!("{STRUCT}\nlayout(location = 4294967294u) out S s;"),
        ),
    ] {
        let compiled = compile_stage(stage, &body, &env, &limits)
            .unwrap_or_else(|e| panic!("expected success for:\n{body}\n{e}"));
        validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    }
}

#[test]
fn a_fragment_output_at_a_component_past_four_is_refused() {
    let env = Environment::default();
    let limits = Limits::default();
    for component in [
        "18446744073709551615",
        "4294967295",
        "4294967296",
        "4294967295u",
        "0xffffffff",
        "4",
        "08",
    ] {
        let Err(err) = compile_frag_out(
            &format!("layout(location = 0, component = {component}) out float x;"),
            "x = 1.0;",
            &env,
            &limits,
        ) else {
            panic!("component `{component}` must fail");
        };
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.severity == Severity::Error && d.line == 2),
            "component={component}: {:?}",
            err.diagnostics
        );
    }
}

#[test]
fn a_fragment_output_at_a_location_past_u32_is_refused() {
    let env = Environment::default();
    let limits = Limits::default();
    for location in [
        "4294967296",
        "18446744073709551615",
        "99999999999999999999",
        "0x100000000",
    ] {
        let Err(err) = compile_frag_out(
            &format!("layout(location = {location}) out vec4 c;"),
            "c = vec4(1.0);",
            &env,
            &limits,
        ) else {
            panic!("location `{location}` must fail");
        };
        assert!(
            err.diagnostics.iter().any(|d| d.severity == Severity::Error
                && matches!(
                    d.code,
                    DiagCode::IntLiteralOverflow | DiagCode::LocationOverflow
                )
                && d.line == 2),
            "location={location}: {:?}",
            err.diagnostics
        );
    }
}

#[test]
fn invalid_or_missing_layout_values_are_refused_per_glsl_spec() {
    // Old translator ignored unread layout values; GLSL 4.60 §4.4 requires non-negative integral constant expressions.
    let env = Environment::default();
    let limits = Limits::default();
    for layout in [
        "location",
        "location = -1",
        "location = UNDEFINED",
        "location = 0, component = -1",
        "location = 0, component = UNDEFINED",
    ] {
        let Err(err) = compile_frag_out(
            &format!("layout({layout}) out vec4 c;"),
            "c = vec4(1.0);",
            &env,
            &limits,
        ) else {
            panic!("invalid layout `{layout}` must fail per GLSL 4.60 §4.4");
        };
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.severity == Severity::Error && d.line == 2),
            "layout={layout}: {:?}",
            err.diagnostics
        );
    }
}

#[test]
fn a_fragment_output_past_an_int_location_is_refused() {
    let env = Environment::default();
    let limits = high_location_limits();
    for (outputs, body) in [
        (
            "layout(location = 4294967295) out vec4 c[2];",
            "c[0] = vec4(1.0); c[1] = vec4(1.0);",
        ),
        (
            "layout(location = 4294967295u) out vec4 c[2];",
            "c[0] = vec4(1.0); c[1] = vec4(1.0);",
        ),
        (
            "layout(location = 2147483648) out vec4 c;",
            "c = vec4(1.0);",
        ),
    ] {
        let Err(err) = compile_frag_out(outputs, body, &env, &limits) else {
            panic!("expected error for `{outputs}`");
        };
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.severity == Severity::Error && d.line == 2),
            "{outputs}: {:?}",
            err.diagnostics
        );
    }
    let compiled = compile_frag_out(
        "layout(location = 2147483647) out vec4 c;",
        "c = vec4(1.0);",
        &env,
        &limits,
    )
    .unwrap_or_else(|e| panic!("i32::MAX location failed: {e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    let locs: Vec<u32> = compiled
        .reflection
        .outputs
        .iter()
        .map(|o| o.location)
        .collect();
    assert_eq!(locs, [2147483647]);
}

#[test]
fn a_fragment_output_location_in_any_integer_form_is_its_value() {
    let env = Environment::default();
    let limits = Limits::default();
    for location in ["2", "2u", "0x2", "02", "1 + 1", "(4 - 2)", "max(1, 2)"] {
        let compiled = compile_frag_out(
            &format!("layout(location = {location}) out vec4 c;"),
            "c = vec4(1.0);",
            &env,
            &limits,
        )
        .unwrap_or_else(|e| panic!("location `{location}` failed: {e}"));
        validate_all_stages(&compiled, naga::valid::Capabilities::empty());
        let locs: Vec<u32> = compiled
            .reflection
            .outputs
            .iter()
            .map(|o| o.location)
            .collect();
        assert_eq!(locs, [2], "location={location}");
    }

    for component in ["1u", "0x1", "01", "2 - 1"] {
        let compiled = compile_frag_out(
            &format!(
                "layout(location = 3, component = 0) out float r;\n\
                 layout(location = 3, component = {component}) out vec3 gba;"
            ),
            "r = 1.0; gba = vec3(0.5);",
            &env,
            &limits,
        )
        .unwrap_or_else(|e| panic!("component `{component}` failed: {e}"));
        validate_all_stages(&compiled, naga::valid::Capabilities::empty());
        assert!(
            compiled.reflection.outputs.iter().all(|o| o.location == 3),
            "component={component}: {:?}",
            compiled.reflection.outputs
        );
        let frag_mod = &compiled.stages[&StageKind::Fragment].module;
        let result = frag_mod.entry_points[0]
            .function
            .result
            .as_ref()
            .expect("fragment entry point result");
        let loc3_count = match &frag_mod.types[result.ty].inner {
            naga::TypeInner::Struct { members, .. } => members
                .iter()
                .filter(|m| matches!(m.binding, Some(naga::Binding::Location { location: 3, .. })))
                .count(),
            _ => usize::from(matches!(
                result.binding,
                Some(naga::Binding::Location { location: 3, .. })
            )),
        };
        assert_eq!(
            loc3_count, 1,
            "component={component}: disjoint component outputs must merge into one location-3 binding"
        );
    }

    // Standard GLSL 4.60 §4.1.3 rejects non-octal digits after a leading 0; DialectPolicy::allow_legacy_octal accepts them.
    let high_limits = high_location_limits();
    for (location, value) in [("08", 8u32), ("09", 9), ("018u", 18)] {
        assert!(
            compile_frag_out(
                &format!("layout(location = {location}) out vec4 c;"),
                "c = vec4(1.0);",
                &env,
                &high_limits,
            )
            .is_err(),
            "standard GLSL must reject invalid octal `{location}`"
        );

        let mut legacy_env = Environment::default();
        legacy_env.dialect.allow_legacy_octal = true;
        let compiled = compile_frag_out(
            &format!("layout(location = {location}) out vec4 c;"),
            "c = vec4(1.0);",
            &legacy_env,
            &high_limits,
        )
        .unwrap_or_else(|e| panic!("legacy octal `{location}` failed: {e}"));
        validate_all_stages(&compiled, naga::valid::Capabilities::empty());
        let locs: Vec<u32> = compiled
            .reflection
            .outputs
            .iter()
            .map(|o| o.location)
            .collect();
        assert_eq!(locs, [value], "legacy octal location={location}");
    }
}
