use sunrise_glsl_front::diag::{DiagCode, Diagnostic, DialectLeniency, Severity};
use sunrise_glsl_front::env::{Environment, StageSource};
use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::pp::DialectPolicy;
use sunrise_glsl_front::result::{CompileError, CompiledProgram};
use sunrise_glsl_front::stage::StageKind;

use crate::common::{
    MINIMAL_CORE_VERT, MapIncludes, assert_diagnostic, compile_single, compile_stages, compile_vf,
    loose_env,
};

const FRAGMENT_FILE: &str = "policy.fsh";

fn strict_env() -> Environment {
    Environment {
        dialect: DialectPolicy::strict(),
        ..loose_env()
    }
}

fn compile_fragment(source: &str, env: &Environment) -> Result<CompiledProgram, CompileError> {
    compile_single(
        StageKind::Fragment,
        FRAGMENT_FILE,
        source,
        env,
        &Limits::default(),
    )
}

#[track_caller]
fn assert_warning(
    diagnostics: &[Diagnostic],
    rule: DialectLeniency,
    stage: StageKind,
    file: &str,
    line: u32,
) {
    let code = DiagCode::DialectLeniency(rule);
    assert_diagnostic(diagnostics, Severity::Warning, code, stage, file, line, "");
    assert_eq!(
        diagnostics
            .iter()
            .filter(|d| d.code == code && d.stage == Some(stage))
            .count(),
        1,
        "{diagnostics:#?}"
    );
}

#[test]
fn preprocessing_and_lexing_report_one_octal_warning_per_stage() {
    let includes = MapIncludes::new(&[(
        "lib/policy.glsl",
        "#if 09 > 0\nconst int value = 09 + 08;\n#endif\n",
    )]);
    let stages = [
        StageSource {
            stage: StageKind::Vertex,
            file: "policy.vsh",
            dir: "",
            source: "#version 460 core\n#include \"lib/policy.glsl\"\n\
                void main() { gl_Position = vec4(float(value)); }\n",
        },
        StageSource {
            stage: StageKind::Fragment,
            file: FRAGMENT_FILE,
            dir: "",
            source: "#version 460 core\n#include \"lib/policy.glsl\"\n\
                layout(location = 0) out vec4 c;\nvoid main() { c = vec4(float(value)); }\n",
        },
    ];
    let mut env = loose_env();
    env.dialect.allow_legacy_octal = true;
    let limits = Limits::default();
    let compiled = compile_stages(&stages, &env, &limits, &includes).unwrap();
    let err = compile_stages(&stages, &strict_env(), &limits, &includes)
        .expect_err("strict preprocessing rejects the octal digits");
    for stage in [StageKind::Vertex, StageKind::Fragment] {
        assert_warning(
            &compiled.diagnostics,
            DialectLeniency::LegacyOctal,
            stage,
            "lib/policy.glsl",
            1,
        );
        assert_diagnostic(
            &err.diagnostics,
            Severity::Error,
            DiagCode::PreprocessorSyntax,
            stage,
            "lib/policy.glsl",
            1,
            "digit 8 or 9",
        );
    }
}

#[test]
fn public_compile_reports_loose_declaration_and_float_condition_policy() {
    for (source, rule, code, message) in [
        (
            "#version 460 core\nvoid main() { precise precise float x; }\n",
            DialectLeniency::LooseDeclarationSyntax,
            DiagCode::UnexpectedToken,
            "duplicate GLSL qualifier",
        ),
        (
            "#version 460 core\n#if 1.5 > 0\nvoid main() {}\n#endif\n",
            DialectLeniency::FloatInIf,
            DiagCode::PreprocessorSyntax,
            "floating-point operands",
        ),
        (
            "#version 460 core\n#extension all : enable\nvoid main() {}\n",
            DialectLeniency::LenientPreprocessor,
            DiagCode::PreprocessorSyntax,
            "only warn and disable",
        ),
    ] {
        let compiled =
            compile_fragment(source, &loose_env()).unwrap_or_else(|err| panic!("{source}: {err}"));
        assert_warning(
            &compiled.diagnostics,
            rule,
            StageKind::Fragment,
            FRAGMENT_FILE,
            2,
        );
        let err =
            compile_fragment(source, &strict_env()).expect_err("strict dialect rejected syntax");
        assert_diagnostic(
            &err.diagnostics,
            Severity::Error,
            code,
            StageKind::Fragment,
            FRAGMENT_FILE,
            2,
            message,
        );
    }
}

#[test]
fn extension_diagnostics_follow_the_active_directive_at_the_call() {
    let source = |directives: &str| {
        format!(
            "#version 120\n{directives}\nuniform sampler2D tex;\n\
         void main() {{ gl_FragColor = vec4(vec2(textureSize2D(tex, 0)), 0.0, 1.0); }}\n"
        )
    };
    let strict = strict_env();
    for directives in [
        "",
        "#extension GL_EXT_gpu_shader4 : enable\n#extension all : disable",
    ] {
        let src = source(directives);
        let compiled = compile_fragment(&src, &loose_env()).unwrap();
        let line = if directives.is_empty() { 4 } else { 5 };
        assert_warning(
            &compiled.diagnostics,
            DialectLeniency::UndeclaredExtensionBuiltin,
            StageKind::Fragment,
            FRAGMENT_FILE,
            line,
        );
        let err = compile_fragment(&src, &strict).expect_err("strict mode requires the extension");
        assert_diagnostic(
            &err.diagnostics,
            Severity::Error,
            DiagCode::UnsupportedExtension,
            StageKind::Fragment,
            FRAGMENT_FILE,
            line,
            "GL_EXT_gpu_shader4",
        );
    }

    for behavior in ["enable", "require", "warn"] {
        let compiled = compile_fragment(
            &source(&format!("#extension GL_EXT_gpu_shader4 : {behavior}")),
            &strict,
        )
        .unwrap();
        assert!(
            !compiled
                .diagnostics
                .iter()
                .any(|d| matches!(d.code, DiagCode::DialectLeniency(_)))
        );
        if behavior == "warn" {
            assert_diagnostic(
                &compiled.diagnostics,
                Severity::Warning,
                DiagCode::UnsupportedExtension,
                StageKind::Fragment,
                FRAGMENT_FILE,
                4,
                "textureSize2D",
            );
        }
    }
}

#[test]
fn compatibility_policy_distinguishes_profile_forcing_and_compute() {
    let source = "#version 460 core\nvoid main() { gl_FragColor = vec4(1); }\n";
    let mut forced = loose_env();
    forced.dialect.force_compatibility_builtins = true;
    let compiled = compile_fragment(source, &forced).unwrap();
    assert_warning(
        &compiled.diagnostics,
        DialectLeniency::ForcedCompatibilityBuiltin,
        StageKind::Fragment,
        FRAGMENT_FILE,
        2,
    );
    let err =
        compile_fragment(source, &strict_env()).expect_err("core excludes compatibility output");
    assert_diagnostic(
        &err.diagnostics,
        Severity::Error,
        DiagCode::UnsupportedFeature,
        StageKind::Fragment,
        FRAGMENT_FILE,
        2,
        "requires the compatibility profile",
    );
    let ordinary = compile_fragment(
        &source.replace("460 core", "460 compatibility"),
        &strict_env(),
    )
    .unwrap();
    assert!(
        !ordinary
            .diagnostics
            .iter()
            .any(|d| matches!(d.code, DiagCode::DialectLeniency(_)))
    );

    let compute = "#version 460 compatibility\nlayout(local_size_x = 1) in;\n\
        mat4 unused() { return gl_ModelViewMatrix; }\nvoid main() {}\n";
    let compile = |env: &Environment| {
        compile_single(
            StageKind::Compute,
            "policy.csh",
            compute,
            env,
            &Limits::default(),
        )
    };
    let compiled = compile(&loose_env()).unwrap();
    assert_warning(
        &compiled.diagnostics,
        DialectLeniency::ComputeCompatibilityState,
        StageKind::Compute,
        "policy.csh",
        3,
    );
    let err = compile(&strict_env()).expect_err("compute excludes compatibility matrices");
    assert_diagnostic(
        &err.diagnostics,
        Severity::Error,
        DiagCode::UnsupportedFeature,
        StageKind::Compute,
        "policy.csh",
        3,
        "unavailable in compute shaders",
    );
}

#[test]
fn only_the_selected_texture_overload_applies_the_bias_policy() {
    let compile = |bias: &str, env: &Environment| {
        let source = format!(
            "#version 460 core\nuniform sampler2D tex;\n\
             void main() {{ gl_Position = texture(tex, vec2(0.5){bias}); }}\n"
        );
        compile_single(
            StageKind::Vertex,
            "bias.vsh",
            &source,
            env,
            &Limits::default(),
        )
    };

    for env in [loose_env(), strict_env()] {
        let plain = compile("", &env).unwrap();
        assert!(
            !plain
                .diagnostics
                .iter()
                .any(|d| matches!(d.code, DiagCode::DialectLeniency(_)))
        );
    }
    let err = compile(", 1.0", &strict_env()).expect_err("strict source rejects vertex bias");
    assert_diagnostic(
        &err.diagnostics,
        Severity::Error,
        DiagCode::NoMatchingOverload,
        StageKind::Vertex,
        "bias.vsh",
        3,
        "texture bias is available only in fragment shaders",
    );
    let err = compile(", 1.0", &loose_env()).expect_err("target still rejects vertex bias");
    assert_warning(
        &err.diagnostics,
        DialectLeniency::NonFragmentTextureBias,
        StageKind::Vertex,
        "bias.vsh",
        3,
    );
    assert_diagnostic(
        &err.diagnostics,
        Severity::Error,
        DiagCode::UnsupportedFeature,
        StageKind::Vertex,
        "bias.vsh",
        3,
        "LOD bias is not supported outside fragment shaders",
    );
}

#[test]
fn strict_sampling_checks_source_constness_and_caller_texel_limits() {
    let compile = |call: &str, env: &Environment| {
        let source = format!(
            "#version 460 core\nuniform sampler2D tex;\n\
             layout(location = 0) out vec4 c;\n\
             void main() {{ int i = int(gl_FragCoord.x); c = {call}; }}\n"
        );
        compile_fragment(&source, env)
    };

    let mut strict = strict_env();
    for (call, rule, message) in [
        (
            "textureOffset(tex, vec2(0.5), ivec2(i, 0))",
            DialectLeniency::DynamicTextureOffset,
            "constant texel offset",
        ),
        (
            "textureGather(tex, vec2(0.5), i)",
            DialectLeniency::DynamicGatherComponent,
            "constant gather component",
        ),
    ] {
        let compiled = compile(call, &loose_env()).unwrap();
        assert_warning(
            &compiled.diagnostics,
            rule,
            StageKind::Fragment,
            FRAGMENT_FILE,
            4,
        );
        let err = compile(call, &strict).expect_err("dynamic operand rejected");
        assert_diagnostic(
            &err.diagnostics,
            Severity::Error,
            DiagCode::NotConstExpr,
            StageKind::Fragment,
            FRAGMENT_FILE,
            4,
            message,
        );
    }
    for call in [
        "textureOffset(tex, vec2(0.5), ivec2(2, -1))",
        "textureGatherOffset(tex, vec2(0.5), ivec2(i, 0), 1)",
    ] {
        let compiled = compile(call, &strict).unwrap();
        assert!(
            !compiled
                .diagnostics
                .iter()
                .any(|d| matches!(d.code, DiagCode::DialectLeniency(_)))
        );
    }
    strict.glsl_limits.max_program_texel_offset = 8;
    let err = compile("textureOffset(tex, vec2(0.5), ivec2(9, -1))", &strict)
        .expect_err("component is beyond the caller's offset limit");
    assert_diagnostic(
        &err.diagnostics,
        Severity::Error,
        DiagCode::InvalidLayoutQualifier,
        StageKind::Fragment,
        FRAGMENT_FILE,
        4,
        "texel offset is outside [-8, 8]",
    );
}

#[test]
fn shared_packed_and_implicit_layout_follow_the_policy() {
    let compile = |declaration: &str, env: &Environment| {
        let source = format!(
            "#version 460 core\n{declaration}\n\
             layout(location = 0) out vec4 c;\nvoid main() {{ c = x; }}\n"
        );
        compile_fragment(&source, env)
    };
    for (declaration, line) in [
        ("layout(shared, binding = 0) uniform B { vec4 x; };", 2),
        (
            "layout(packed) uniform;\nlayout(binding = 0) uniform B { vec4 x; };",
            3,
        ),
        ("layout(binding = 0) uniform B { vec4 x; };", 2),
    ] {
        let compiled = compile(declaration, &loose_env()).unwrap();
        assert_warning(
            &compiled.diagnostics,
            DialectLeniency::SharedPackedAsStd140,
            StageKind::Fragment,
            FRAGMENT_FILE,
            line,
        );
        let err = compile(declaration, &strict_env()).expect_err("driver-defined source layout");
        assert_diagnostic(
            &err.diagnostics,
            Severity::Error,
            DiagCode::UnsupportedFeature,
            StageKind::Fragment,
            FRAGMENT_FILE,
            line,
            "block layout requires driver layout reflection",
        );
    }
    let explicit = compile(
        "layout(std140, binding = 0) uniform B { vec4 x; };",
        &strict_env(),
    )
    .unwrap();
    assert!(
        !explicit
            .diagnostics
            .iter()
            .any(|d| matches!(d.code, DiagCode::DialectLeniency(_)))
    );
}

#[test]
fn unreachable_wrong_stage_builtins_and_unlinked_inputs_are_located() {
    let limits = Limits::default();
    let source = "#version 460 core\nin vec4 missing;\n\
        vec4 unused_varying() { return missing; }\n\
        layout(location = 0) out vec4 c;\nvoid main() { c = vec4(1); }\n";
    let compiled = compile_vf(MINIMAL_CORE_VERT, source, &loose_env(), &limits).unwrap();
    assert_warning(
        &compiled.diagnostics,
        DialectLeniency::UnlinkedUnreachableVarying,
        StageKind::Fragment,
        "prog.fsh",
        3,
    );
    let err = compile_vf(MINIMAL_CORE_VERT, source, &strict_env(), &limits)
        .expect_err("strict linkage includes statically used inputs");
    assert_diagnostic(
        &err.diagnostics,
        Severity::Error,
        DiagCode::VaryingTypeMismatch,
        StageKind::Fragment,
        "prog.fsh",
        3,
        "statically used input missing",
    );
    let unread = source.replace("return missing;", "return vec4(0);");
    compile_vf(MINIMAL_CORE_VERT, &unread, &strict_env(), &limits).unwrap();

    let source = "#version 460 core\nint unused() { return gl_VertexID; }\nvoid main() {}\n";
    let compiled = compile_fragment(source, &loose_env()).unwrap();
    assert_warning(
        &compiled.diagnostics,
        DialectLeniency::WrongStageBuiltinInUnreachableFunction,
        StageKind::Fragment,
        FRAGMENT_FILE,
        2,
    );
    let err = compile_fragment(source, &strict_env())
        .expect_err("strict checking includes uncalled functions");
    assert_diagnostic(
        &err.diagnostics,
        Severity::Error,
        DiagCode::UndeclaredIdentifier,
        StageKind::Fragment,
        FRAGMENT_FILE,
        2,
        "gl_VertexID",
    );
}

#[test]
fn nonfinite_const_fallback_reports_the_degraded_declaration() {
    let source = "#version 460 core\nconst float audit = -1.0 / 0.0;\n\
        layout(location = 0) out vec4 c;\nvoid main() { c = vec4(audit); }\n";
    let compiled = compile_fragment(source, &loose_env()).unwrap();
    assert_warning(
        &compiled.diagnostics,
        DialectLeniency::NonFiniteConstFallback,
        StageKind::Fragment,
        FRAGMENT_FILE,
        2,
    );
    let err = compile_fragment(source, &strict_env())
        .expect_err("strict const evaluation rejects non-finite values");
    assert_diagnostic(
        &err.diagnostics,
        Severity::Error,
        DiagCode::NonFiniteConstExpr,
        StageKind::Fragment,
        FRAGMENT_FILE,
        2,
        "non-finite",
    );
}
