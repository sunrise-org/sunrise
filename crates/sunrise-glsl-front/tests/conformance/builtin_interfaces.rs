use sunrise_glsl_front::diag::{DiagCode, DialectLeniency, Severity};
use sunrise_glsl_front::env::{Environment, GlslLimits};
use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::pp::DialectPolicy;
use sunrise_glsl_front::stage::StageKind;

use crate::common::{
    array_dimensions, assert_diagnostic, compat_env, compile_single, compile_vf,
    global_array_dimensions,
};

const FILE: &str = "builtins.glsl";

fn output_members(module: &naga::Module) -> &[naga::StructMember] {
    let result = module.entry_points[0].function.result.as_ref().unwrap();
    let naga::TypeInner::Struct { members, .. } = &module.types[result.ty].inner else {
        panic!("expected a stage output struct");
    };
    members
}

#[test]
fn vertex_clip_distance_preserves_inferred_and_redeclared_extents() {
    let env = Environment {
        capabilities: naga::valid::Capabilities::CLIP_DISTANCES,
        dialect: DialectPolicy::strict(),
        ..Environment::default()
    };
    let limits = Limits::default();
    for declaration in [
        "",
        "out gl_PerVertex { vec4 gl_Position; float gl_ClipDistance[3]; };",
    ] {
        let source = format!(
            "#version 460 core\n{declaration}\n\
             void main() {{ gl_Position = vec4(1); gl_ClipDistance[2] = 0.5; }}\n"
        );
        let compiled = compile_single(StageKind::Vertex, FILE, &source, &env, &limits).unwrap();
        let module = &compiled.stages[&StageKind::Vertex].module;
        let clip = output_members(module)
            .iter()
            .find(|member| {
                member.binding == Some(naga::Binding::BuiltIn(naga::BuiltIn::ClipDistances))
            })
            .expect("missing clip distance output");
        assert_eq!(array_dimensions(module, clip.ty), [3]);
    }

    let source = "#version 460 core\nout gl_PerVertex { vec3 gl_Position; };\n\
        void main() {}\n";
    let err = compile_single(StageKind::Vertex, FILE, source, &env, &limits)
        .expect_err("the authored member type must match the built-in block");
    assert_diagnostic(
        &err.diagnostics,
        Severity::Error,
        DiagCode::TypeMismatch,
        StageKind::Vertex,
        FILE,
        2,
        "does not match the built-in block member",
    );
}

#[test]
fn dynamic_index_of_an_unsized_builtin_needs_an_explicit_extent_in_strict_mode() {
    let env = Environment {
        capabilities: naga::valid::Capabilities::CLIP_DISTANCES,
        ..Environment::default()
    };
    let limits = Limits::default();
    let source = "#version 460 core\nvoid main() {\n    gl_Position = vec4(1);\n    gl_ClipDistance[gl_VertexID & 1] = 0.5;\n}\n";
    let compiled = compile_single(StageKind::Vertex, FILE, source, &env, &limits).unwrap();
    assert_diagnostic(
        &compiled.diagnostics,
        Severity::Warning,
        DiagCode::DialectLeniency(DialectLeniency::FixedBuiltinArrayExtent),
        StageKind::Vertex,
        FILE,
        4,
        "gl_ClipDistance",
    );
    let strict = Environment {
        dialect: DialectPolicy::strict(),
        ..env
    };
    let err = compile_single(StageKind::Vertex, FILE, source, &strict, &limits)
        .expect_err("dynamic indexing needs a sized declaration");
    assert_diagnostic(
        &err.diagnostics,
        Severity::Error,
        DiagCode::InvalidArraySize,
        StageKind::Vertex,
        FILE,
        4,
        "must be explicitly sized",
    );
}

#[test]
fn sample_mask_preserves_one_word_and_diagnoses_live_two_word_masks() {
    let limits = Limits::default();
    let env = Environment::default();
    let source =
        "#version 460 core\nvoid main() {\n    gl_SampleMask[0] = gl_SampleMaskIn[0];\n}\n";
    let compiled = compile_single(StageKind::Fragment, FILE, source, &env, &limits).unwrap();
    let module = &compiled.stages[&StageKind::Fragment].module;
    let entry = &module.entry_points[0].function;
    let mask_binding = Some(naga::Binding::BuiltIn(naga::BuiltIn::SampleMask));
    assert!(
        entry
            .arguments
            .iter()
            .any(|argument| argument.binding == mask_binding)
    );
    let members = output_members(module);
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].binding, mask_binding);
    assert_eq!(global_array_dimensions(module, "gl_SampleMaskIn"), [1]);
    assert_eq!(global_array_dimensions(module, "gl_SampleMask"), [1]);

    let env = Environment {
        glsl_limits: GlslLimits {
            max_samples: 64,
            ..GlslLimits::default()
        },
        ..env
    };
    let inferred = "#version 460 core\nvoid main() { gl_SampleMask[0] = 1; }\n";
    let compiled = compile_single(StageKind::Fragment, FILE, inferred, &env, &limits).unwrap();
    assert_eq!(
        global_array_dimensions(
            &compiled.stages[&StageKind::Fragment].module,
            "gl_SampleMask"
        ),
        [1]
    );

    for (source, name) in [
        (
            "#version 460 core\nvoid main() { gl_SampleMask[1] = 1; }\n",
            "gl_SampleMask",
        ),
        (
            "#version 460 core\nvoid main() { gl_SampleMask[0] = gl_SampleMaskIn[0]; }\n",
            "gl_SampleMaskIn",
        ),
    ] {
        let err = compile_single(StageKind::Fragment, FILE, source, &env, &limits)
            .expect_err("target mask storage holds one word");
        assert_diagnostic(
            &err.diagnostics,
            Severity::Error,
            DiagCode::UnsupportedFeature,
            StageKind::Fragment,
            FILE,
            2,
            &format!("{name} requires a 2-word sample mask"),
        );
    }
}

#[test]
fn frag_data_source_extent_is_independent_of_target_output_count() {
    let mut env = Environment {
        glsl_limits: GlslLimits {
            max_draw_buffers: 3,
            ..GlslLimits::default()
        },
        ..Environment::default()
    };
    let limits = Limits::default();
    let source = "#version 460 compatibility\nvoid main() { gl_FragData[2] = vec4(1); }\n";
    let compiled = compile_single(StageKind::Fragment, FILE, source, &env, &limits).unwrap();
    assert_eq!(compiled.reflection.outputs.len(), 1);
    assert_eq!(compiled.reflection.outputs[0].location, 2);
    assert_eq!(
        global_array_dimensions(&compiled.stages[&StageKind::Fragment].module, "gl_FragData"),
        [3]
    );

    let source_past_end = source.replace("[2]", "[3]");
    let err = compile_single(StageKind::Fragment, FILE, &source_past_end, &env, &limits)
        .expect_err("source has three slots");
    assert_diagnostic(
        &err.diagnostics,
        Severity::Error,
        DiagCode::InvalidArraySize,
        StageKind::Fragment,
        FILE,
        2,
        "constant index 3 is outside [0, 3)",
    );

    env.fragment.max_frag_data = 2;
    let err = compile_single(StageKind::Fragment, FILE, source, &env, &limits)
        .expect_err("target cannot export source slot two");
    assert_diagnostic(
        &err.diagnostics,
        Severity::Error,
        DiagCode::InterfaceLimitExceeded,
        StageKind::Fragment,
        FILE,
        2,
        "gl_FragData",
    );
}

#[test]
fn caller_texture_matrix_extent_survives_wrapper_initialization() {
    let env = Environment {
        glsl_limits: GlslLimits {
            max_texture_coords: 3,
            ..GlslLimits::default()
        },
        ..compat_env()
    };
    let limits = Limits::default();
    let source = "#version 460 compatibility\n\
        void main() { gl_Position = gl_TextureMatrix[2] * gl_Vertex; }\n";
    let compiled = compile_single(StageKind::Vertex, FILE, source, &env, &limits).unwrap();
    assert_eq!(
        global_array_dimensions(
            &compiled.stages[&StageKind::Vertex].module,
            "gl_TextureMatrix"
        ),
        [3]
    );
    let err = compile_single(
        StageKind::Vertex,
        FILE,
        &source.replace("[2]", "[3]"),
        &env,
        &limits,
    )
    .expect_err("source exposes exactly three matrices");
    assert_diagnostic(
        &err.diagnostics,
        Severity::Error,
        DiagCode::InvalidArraySize,
        StageKind::Vertex,
        FILE,
        2,
        "constant index 3 is outside [0, 3)",
    );
}

const FACE_COLOR_VERTEX_MAIN: &str = "void main() {\n\
    gl_Position = vec4(1); gl_FrontColor = vec4(1, 0, 0, 1);\n\
    gl_BackColor = vec4(0, 1, 0, 1);\n}\n";

const FACE_COLOR_FRAGMENT: &str = "#version 460 compatibility\nin gl_PerFragment { vec4 gl_Color; };\n\
    layout(location = 0) out vec4 c;\nvoid main() { c = gl_Color; }\n";

#[test]
fn per_fragment_color_redeclaration_uses_front_facing_with_both_producers() {
    let vertex = format!(
        "#version 460 compatibility\n\
         out gl_PerVertex {{ vec4 gl_Position; vec4 gl_FrontColor; vec4 gl_BackColor; }};\n\
         {FACE_COLOR_VERTEX_MAIN}"
    );
    let env = Environment {
        dialect: DialectPolicy::strict(),
        ..Environment::default()
    };
    let compiled = compile_vf(&vertex, FACE_COLOR_FRAGMENT, &env, &Limits::default()).unwrap();
    let args = &compiled.stages[&StageKind::Fragment].module.entry_points[0]
        .function
        .arguments;
    assert!(
        args.iter()
            .any(|arg| arg.binding == Some(naga::Binding::BuiltIn(naga::BuiltIn::FrontFacing)))
    );
    assert_eq!(
        args.iter()
            .filter(|arg| matches!(arg.binding, Some(naga::Binding::Location { .. })))
            .count(),
        2
    );
}

#[test]
fn per_fragment_color_redeclaration_requires_a_matching_vertex_redeclaration() {
    let vertex = format!("#version 460 compatibility\n{FACE_COLOR_VERTEX_MAIN}");
    let env = Environment {
        dialect: DialectPolicy::strict(),
        ..Environment::default()
    };
    let err = compile_vf(&vertex, FACE_COLOR_FRAGMENT, &env, &Limits::default())
        .expect_err("a fragment redeclaration requires a matching vertex redeclaration");
    assert_diagnostic(
        &err.diagnostics,
        Severity::Error,
        DiagCode::CrossStageTypeMismatch,
        StageKind::Fragment,
        "prog.fsh",
        2,
        "gl_PerFragment has no matching output gl_PerVertex redeclaration",
    );
}

#[test]
fn target_diagnostics_point_to_live_authored_fixed_function_uses() {
    let env = Environment::default();
    let limits = Limits::default();
    let clip = "#version 460 core\nvoid main() {\n\
        gl_Position = vec4(1);\n    gl_ClipDistance[0] = 0.5;\n}\n";
    let err = compile_single(StageKind::Vertex, FILE, clip, &env, &limits)
        .expect_err("target must opt into clip distances");
    assert_diagnostic(
        &err.diagnostics,
        Severity::Error,
        DiagCode::UnsupportedFeature,
        StageKind::Vertex,
        FILE,
        4,
        "gl_ClipDistance requires target support for clip/cull distances",
    );
    let large_clip_env = Environment {
        capabilities: naga::valid::Capabilities::CLIP_DISTANCES,
        glsl_limits: GlslLimits {
            max_clip_distances: 9,
            max_combined_clip_and_cull_distances: 9,
            ..GlslLimits::default()
        },
        ..Environment::default()
    };
    let err = compile_single(
        StageKind::Vertex,
        FILE,
        &clip.replace("[0]", "[8]"),
        &large_clip_env,
        &limits,
    )
    .expect_err("source allows nine clip distances but the target allows eight");
    assert_diagnostic(
        &err.diagnostics,
        Severity::Error,
        DiagCode::UnsupportedFeature,
        StageKind::Vertex,
        FILE,
        4,
        "gl_ClipDistance has 9 elements, but this target supports at most 8",
    );

    let vertex = "#version 460 compatibility\nvoid main() {\n\
        gl_Position = vec4(1);\n    gl_ClipVertex = vec4(1);\n}\n";
    let err = compile_single(StageKind::Vertex, FILE, vertex, &env, &limits)
        .expect_err("target does not implement fixed-function clipping");
    assert_diagnostic(
        &err.diagnostics,
        Severity::Error,
        DiagCode::UnsupportedFeature,
        StageKind::Vertex,
        FILE,
        4,
        "gl_ClipVertex requires legacy fixed-function clipping",
    );

    for (expression, message) in [
        (
            "gl_DepthRange.near",
            "gl_DepthRange requires OpenGL fixed-function state",
        ),
        (
            "float(gl_NumSamples)",
            "gl_NumSamples requires OpenGL fixed-function state",
        ),
        (
            "gl_ClipDistance[0]",
            "fragment input gl_ClipDistance is unsupported",
        ),
        (
            "gl_CullDistance[0]",
            "fragment input gl_CullDistance is unsupported",
        ),
        ("gl_SamplePosition.x", "gl_SamplePosition"),
        ("(gl_HelperInvocation ? 1.0 : 0.0)", "gl_HelperInvocation"),
        (
            "float(gl_Layer)",
            "gl_Layer requires rasterizer layer/viewport input",
        ),
        (
            "float(gl_ViewportIndex)",
            "gl_ViewportIndex requires rasterizer layer/viewport input",
        ),
    ] {
        let source = format!(
            "#version 460 core\nlayout(location = 0) out vec4 c;\n\
             void main() {{\n    c = vec4({expression});\n}}\n"
        );
        let err = compile_single(StageKind::Fragment, FILE, &source, &env, &limits)
            .expect_err("target input or state is unavailable");
        assert_diagnostic(
            &err.diagnostics,
            Severity::Error,
            DiagCode::UnsupportedFeature,
            StageKind::Fragment,
            FILE,
            4,
            message,
        );
    }
}

#[test]
fn fixed_function_state_used_only_in_dead_code_or_a_const_length_needs_no_binding() {
    let env = Environment {
        glsl_limits: GlslLimits {
            max_lights: 3,
            ..GlslLimits::default()
        },
        ..Environment::default()
    };
    let source = "#version 460 compatibility\n\
        float unused() { return gl_DepthRange.near; }\n\
        float a[gl_LightSource.length()];\n\
        layout(location = 0) out vec4 c;\n\
        void main() { a[2] = gl_FragCoord.x; c = vec4(a[2]); }\n";
    let compiled =
        compile_single(StageKind::Fragment, FILE, source, &env, &Limits::default()).unwrap();
    assert!(compiled.used.bindings.is_empty());
    let module = &compiled.stages[&StageKind::Fragment].module;
    assert_eq!(global_array_dimensions(module, "a"), [3]);
}
