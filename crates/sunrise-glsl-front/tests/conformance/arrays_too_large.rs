use sunrise_glsl_front::diag::{DiagCode, Diagnostic, Severity};
use sunrise_glsl_front::env::Environment;
use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::stage::StageKind;

use crate::common::{compat_env, compile_single, compile_vf, radv_limits, validate_all_stages};

fn compile_stage_body(
    stage: StageKind,
    limits: &Limits,
    body: &str,
) -> Result<sunrise_glsl_front::result::CompiledProgram, Vec<Diagnostic>> {
    let main_body = match stage {
        StageKind::Vertex => "gl_Position = vec4(0.0, 0.0, 0.0, 1.0);",
        _ => "",
    };
    let source = format!("#version 450\n{body}\nvoid main() {{ {main_body} }}\n");
    compile_single(
        stage,
        "stage.glsl",
        &source,
        &Environment::default(),
        limits,
    )
    .map_err(|e| e.diagnostics)
}

#[track_caller]
fn too_large_at(body: &str, line: u32) {
    let Err(diags) = compile_stage_body(StageKind::Fragment, &Limits::default(), body) else {
        panic!("expected TypeTooLarge for:\n{body}");
    };
    assert!(
        diags.iter().any(|d| d.severity == Severity::Error
            && d.code == DiagCode::TypeTooLarge
            && d.line == line),
        "expected TypeTooLarge at line {line} for:\n{body}\ngot: {diags:?}"
    );
}

#[test]
fn an_array_too_large_is_refused_however_its_size_is_written() {
    let diags = compile_stage_body(
        StageKind::Fragment,
        &Limits::default(),
        "float a[99999999999];",
    )
    .expect_err("99999999999 exceeds 32-bit integer literal");
    assert!(
        diags.iter().any(|d| d.severity == Severity::Error
            && matches!(
                d.code,
                DiagCode::IntLiteralOverflow | DiagCode::TypeTooLarge
            )
            && d.line == 2),
        "{diags:?}"
    );
    too_large_at("float a[0x7fffffff];", 2);
    too_large_at("float a[017777777777];", 2);
    too_large_at("float a[0x7fffffffu];", 2);
    too_large_at("const int N = 0x7fffffff;\nfloat a[N];", 3);
    too_large_at("#define N 0x7fffffff\nfloat a[N];", 3);
    too_large_at("float a[0x8000][0x8000];", 2);
    too_large_at("float[0x7fffffff] a;", 2);
    too_large_at("float a, b[0x7fffffff];", 2);
    too_large_at("void f() {\n    float a[0x7fffffff];\n}", 3);
    too_large_at("float f(float a[0x7fffffff]) { return 1.0; }", 2);
}

#[track_caller]
fn too_large_in_lines(body: &str, lines: &[u32]) {
    let Err(diags) = compile_stage_body(StageKind::Fragment, &Limits::default(), body) else {
        panic!("expected TypeTooLarge for:\n{body}");
    };
    assert!(
        diags.iter().any(|d| d.severity == Severity::Error
            && d.code == DiagCode::TypeTooLarge
            && lines.contains(&d.line)),
        "expected TypeTooLarge at one of {lines:?} for:\n{body}\ngot: {diags:?}"
    );
}

#[test]
fn a_struct_or_block_too_large_is_refused() {
    too_large_at("struct S {\n    float a[0x7fffffff];\n};", 3);
    too_large_at(
        "struct S {\n    float a[0x1fffffff];\n    float b[0x1fffffff];\n};",
        4,
    );
    too_large_at("struct S {\n    vec4 v;\n    float a[0x1ffffffa];\n};", 4);
    too_large_at("struct S {\n    float a[0x10000000];\n};\nS s[4];", 5);
    too_large_in_lines(
        "layout(std140, binding = 0) uniform B {\n    float a[0x10000000];\n};",
        &[2, 3],
    );
    too_large_in_lines(
        "layout(std430, binding = 0) buffer B {\n    float a[0x10000000];\n    float b[0x10000000];\n};",
        &[2, 4],
    );
    too_large_at(
        "layout(std140, binding = 0) uniform B {\n    vec4 v[0x100000];\n} b[0x1000];",
        2,
    );
}

#[test]
fn an_interface_past_the_devices_limit_is_refused() {
    let radv = radv_limits();
    let wgpu = Limits::default();

    let refused_at = |stage: StageKind, limits: &Limits, body: &str, line: u32| {
        let Err(diags) = compile_stage_body(stage, limits, body) else {
            panic!("expected interface error for:\n{body}");
        };
        assert!(
            diags.iter().any(|d| d.severity == Severity::Error
                && d.code == DiagCode::InterfaceLimitExceeded
                && d.line == line),
            "expected InterfaceLimitExceeded at line {line} for:\n{body}\ngot: {diags:?}"
        );
    };
    let compiles = |stage: StageKind, limits: &Limits, body: &str| {
        let compiled = compile_stage_body(stage, limits, body)
            .unwrap_or_else(|e| panic!("expected success for:\n{body}\ngot: {e:?}"));
        validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    };

    compiles(
        StageKind::Fragment,
        &radv,
        "layout(location = 0) in vec4 v[31];",
    );
    compiles(
        StageKind::Fragment,
        &radv,
        "layout(location = 0) in vec4 v[20];",
    );
    refused_at(
        StageKind::Fragment,
        &radv,
        "layout(location = 0) in vec4 v[32];",
        2,
    );
    refused_at(
        StageKind::Fragment,
        &radv,
        "layout(location = 0) in float v[4][8];",
        2,
    );
    refused_at(
        StageKind::Fragment,
        &radv,
        "const int N = 0x1fffffff;\nlayout(location = 0) in float v[N];",
        3,
    );
    refused_at(
        StageKind::Fragment,
        &radv,
        "layout(location = 0) in vec4 a[16];\nlayout(location = 16) in vec4 b[16];",
        3,
    );

    compiles(
        StageKind::Fragment,
        &radv,
        "layout(location = 0) in vec4 i[31];\nlayout(location = 0) out vec4 o[8];",
    );
    refused_at(
        StageKind::Fragment,
        &radv,
        "layout(location = 0) out vec4 c[9];",
        2,
    );
    refused_at(
        StageKind::Fragment,
        &radv,
        "layout(location = 0) out vec4 c[0x7ffffff];",
        2,
    );

    compiles(
        StageKind::Vertex,
        &radv,
        "layout(location = 0) in vec4 a[32];\nlayout(location = 0) out vec4 o[31];",
    );
    refused_at(
        StageKind::Vertex,
        &radv,
        "layout(location = 0) in vec4 a[33];",
        2,
    );
    refused_at(
        StageKind::Vertex,
        &radv,
        "layout(location = 0) out vec4 o[32];",
        2,
    );
    refused_at(
        StageKind::Fragment,
        &wgpu,
        "layout(location = 0) in vec4 v[20];",
        2,
    );
}

#[test]
fn an_array_after_one_too_large_does_not_panic() {
    too_large_at(
        "float fz_sized[0x7fffffff];\nuniform FzBlock { mat4 fz_m; vec4 fz_v[4]; float fz_f, fz_g; };",
        2,
    );
}

#[test]
fn types_at_the_limit_still_compile() {
    for body in [
        "float a[0x1fffffff];",
        "struct S {\n    float a[0x1fffffff];\n};",
        "layout(std140, binding = 0) uniform B {\n    float a[0x7ffffff];\n};",
    ] {
        let compiled = compile_stage_body(StageKind::Fragment, &Limits::default(), body)
            .unwrap_or_else(|e| panic!("expected success for:\n{body}\ngot: {e:?}"));
        validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    }
}

#[test]
fn a_compute_stage_with_a_buffer_too_large_is_refused() {
    let source = "#version 430\nlayout(local_size_x = 1) in;\n\
        layout(std430, binding = 0) buffer B {\n    float big[2000000000];\n    uvec2 v;\n} b;\n\
        void main() { atomicAdd(b.v.x, 1u); }\n";
    let err = compile_single(
        StageKind::Compute,
        "composite_a.csh",
        source,
        &Environment::default(),
        &Limits::default(),
    )
    .expect_err("buffer exceeding MAX_TYPE_SIZE must fail");
    assert!(
        err.diagnostics.iter().any(|d| d.severity == Severity::Error
            && d.code == DiagCode::TypeTooLarge
            && d.line == 4),
        "{:?}",
        err.diagnostics
    );
}

fn compile_varying_pair(
    limits: &Limits,
    declaration: &str,
    read: &str,
) -> Result<sunrise_glsl_front::result::CompiledProgram, sunrise_glsl_front::result::CompileError> {
    let vsh =
        format!("#version 120\n{declaration}\nvoid main() {{\ngl_Position = ftransform();\n}}\n");
    let fsh = format!(
        "#version 120\n{declaration}\nvoid main() {{\ngl_FragData[0] = vec4({read});\n}}\n"
    );
    compile_vf(&vsh, &fsh, &compat_env(), limits)
}

#[test]
fn a_varying_past_the_devices_limit_is_refused() {
    let radv = radv_limits();
    for (declaration, read) in [
        ("varying float big[99999999999];", "big[0]"),
        (
            "varying float big[99999999999][99999999999][99999999999];",
            "big[0][0][0]",
        ),
        ("varying float big[32];", "big[0]"),
        ("varying float big[4][8];", "big[0][0]"),
        (
            "varying float a0[16];\nvarying float a1[16];",
            "a0[0] + a1[0]",
        ),
        (
            "varying float a0[16];\nvarying float a1[99999999999];",
            "a0[0] + a1[0]",
        ),
        ("struct S { float a[128]; };\nvarying S big;", "big.a[0]"),
        (
            "struct S { float a[99999999999]; };\nvarying S big;",
            "big.a[0]",
        ),
        (
            "struct S { vec4 a[16]; };\nvarying S s0;\nvarying S s1;",
            "s0.a[0].x + s1.a[0].x",
        ),
        ("varying float big[0x4000 * 0x4000];", "big[0]"),
    ] {
        let Err(err) = compile_varying_pair(&radv, declaration, read) else {
            panic!("expected error for:\n{declaration}");
        };
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.severity == Severity::Error),
            "{declaration}: {:?}",
            err.diagnostics
        );
    }

    for (declaration, read) in [
        ("varying float edge[31];", "edge[30]"),
        ("struct S { vec4 a[31]; };\nvarying S edge;", "edge.a[30].x"),
        ("varying vec4 mid[20];", "mid[19].x"),
        ("struct S { vec4 a[24]; };\nvarying S mid;", "mid.a[23].x"),
    ] {
        let compiled = compile_varying_pair(&radv, declaration, read)
            .unwrap_or_else(|e| panic!("expected success for:\n{declaration}\ngot: {e}"));
        validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    }

    let err = compile_varying_pair(&Limits::default(), "varying vec4 mid[20];", "mid[19].x")
        .expect_err("20 varyings must fail under WGPU_DEFAULT limit 16");
    assert!(
        err.diagnostics
            .iter()
            .any(|d| d.code == DiagCode::InterfaceLimitExceeded),
        "{:?}",
        err.diagnostics
    );
}

#[test]
fn a_struct_varying_of_a_vector_size_glsl_lacks_is_refused() {
    let radv = radv_limits();
    for member in ["vec5 a;", "mat2x5 a;", "mat5 a;"] {
        let Err(err) = compile_varying_pair(
            &radv,
            &format!("struct S {{ {member} }};\nvarying S s;"),
            "1.0",
        ) else {
            panic!("expected error for unknown type `{member}`");
        };
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.severity == Severity::Error),
            "{member}: {:?}",
            err.diagnostics
        );
    }
}
