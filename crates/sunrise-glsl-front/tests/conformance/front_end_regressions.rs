use sunrise_glsl_front::diag::{DiagCode, Severity};
use sunrise_glsl_front::env::{Environment, GlslLimits};
use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::pp::DialectPolicy;
use sunrise_glsl_front::stage::StageKind;

use crate::common::{assert_diagnostic, compile_single, global_array_dimensions};

#[test]
fn caller_limits_size_a_global_array_and_a_compute_workgroup() {
    let env = Environment {
        glsl_limits: GlslLimits {
            max_draw_buffers: 3,
            max_compute_work_group_size: [16, 5, 4],
            ..GlslLimits::default()
        },
        dialect: DialectPolicy::strict(),
        ..Environment::default()
    };
    let src = "#version 460 core\n\
        layout(local_size_x = gl_MaxComputeWorkGroupSize.y) in;\n\
        vec2 values[gl_MaxDrawBuffers + gl_MaxComputeWorkGroupSize.z];\n\
        void main() { values[6] = vec2(gl_LocalInvocationID.x); }\n";
    let compiled = compile_single(
        StageKind::Compute,
        "limits.csh",
        src,
        &env,
        &Limits::default(),
    )
    .unwrap();
    let module = &compiled.stages[&StageKind::Compute].module;
    assert_eq!(global_array_dimensions(module, "values"), [7]);
    assert_eq!(module.entry_points[0].workgroup_size, [5, 1, 1]);
    assert_eq!(
        compiled.reflection.compute.as_ref().unwrap().local_size,
        [5, 1, 1]
    );
}

#[test]
fn local_empty_declaration_and_unbraced_do_type_scope_compile() {
    for source in [
        "#version 460 core\nvoid main() { float; float(1.0); float x; }\n",
        "#version 460 core\nbool T(int x) { return x != 0; }\n\
         void main() { do struct T { int a; } v; while (T(0)); }\n",
    ] {
        let env = Environment {
            dialect: DialectPolicy::strict(),
            ..Environment::default()
        };
        compile_single(
            StageKind::Fragment,
            "syntax.fsh",
            source,
            &env,
            &Limits::default(),
        )
        .unwrap_or_else(|err| panic!("failed to compile {source}: {err}"));
    }
}

#[test]
fn unsigned_wraps_before_source_dimensions_and_locations_are_checked() {
    let env = Environment::default();
    for expression in [
        "0xffffffffu + 2u",
        "0u - 0xffffffffu",
        "uint(0xffffffff) + 2u",
        "0xffffffff + 2u",
    ] {
        let source = format!(
            "#version 460 core\nfloat a[{expression}];\n\
             layout(location = {expression}) out vec4 c;\n\
             void main() {{ a[0] = gl_FragCoord.x; c = vec4(a[0]); }}\n"
        );
        let compiled = compile_single(
            StageKind::Fragment,
            "unsigned.fsh",
            &source,
            &env,
            &Limits::default(),
        )
        .unwrap_or_else(|err| panic!("{expression}: {err}"));
        let module = &compiled.stages[&StageKind::Fragment].module;
        assert_eq!(global_array_dimensions(module, "a"), [1]);
        assert_eq!(compiled.reflection.outputs.len(), 1);
        assert_eq!(compiled.reflection.outputs[0].location, 1);
    }

    for (expression, code) in [
        ("-1", DiagCode::InvalidArraySize),
        ("0xffffffffu + 1u", DiagCode::InvalidArraySize),
        ("0xffffffffu + 0x80000000u", DiagCode::TypeTooLarge),
    ] {
        let source = format!("#version 460 core\nfloat a[{expression}];\nvoid main() {{}}\n");
        let err = compile_single(
            StageKind::Fragment,
            "unsigned.fsh",
            &source,
            &env,
            &Limits::default(),
        )
        .expect_err("the final extent is invalid");
        assert_diagnostic(
            &err.diagnostics,
            Severity::Error,
            code,
            StageKind::Fragment,
            "unsigned.fsh",
            2,
            "",
        );
    }
}

#[test]
fn a_constant_index_is_rejected_at_the_operand() {
    let source = "#version 460 core\nlayout(location = 0) out vec4 c;\n\
        void main() { vec2 v = vec2(1);\n    c = vec4(v[2]);\n}\n";
    let err = compile_single(
        StageKind::Fragment,
        "index.fsh",
        source,
        &Environment::default(),
        &Limits::default(),
    )
    .expect_err("out-of-bounds constant index");
    let diag = assert_diagnostic(
        &err.diagnostics,
        Severity::Error,
        DiagCode::InvalidArraySize,
        StageKind::Fragment,
        "index.fsh",
        4,
        "constant index 2 is outside [0, 2)",
    );
    assert_eq!(diag.column, 16);
    assert!(
        !err.diagnostics
            .iter()
            .any(|d| d.code == DiagCode::NagaValidationError)
    );
}

#[test]
fn desktop_core_noise_accepts_a_side_effecting_operand() {
    let source = "#version 460 core\nlayout(location = 0) out vec4 c;\n\
        void main() { float x = gl_FragCoord.x; float n = noise1(x++); c = vec4(n, x, 0.0, 1.0); }\n";
    compile_single(
        StageKind::Fragment,
        "noise.fsh",
        source,
        &Environment::default(),
        &Limits::default(),
    )
    .expect("noise is available in desktop core");
}
