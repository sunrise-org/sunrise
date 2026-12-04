use sunrise_glsl_front::diag::{DiagCode, Severity};
use sunrise_glsl_front::env::StageSource;
use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::pp::NoIncludes;
use sunrise_glsl_front::result::{CompiledProgram, UniformBlockKind};
use sunrise_glsl_front::stage::StageKind;

use crate::common::{
    MINIMAL_CORE_VERT, compile_single, compile_stages, compile_vf, loose_env, validate_all_stages,
};

fn compile_decls(declarations: &str) -> CompiledProgram {
    let frag = format!(
        "#version 430 core\n{declarations}\nlayout(location = 0) out vec4 color; void main() {{ color = vec4(1.0); }}\n"
    );
    let compiled = compile_vf(MINIMAL_CORE_VERT, &frag, &loose_env(), &Limits::default())
        .unwrap_or_else(|e| panic!("compile failed for:\n{frag}\n{e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    compiled
}

fn words(compiled: &CompiledProgram, name: &str, n: usize) -> Vec<u32> {
    let block = compiled
        .reflection
        .uniform_blocks
        .iter()
        .find(|b| b.kind == UniformBlockKind::PackedLoose)
        .expect("packed loose uniform block");
    let field = block
        .fields
        .iter()
        .find(|f| f.name == name)
        .unwrap_or_else(|| panic!("missing uniform field `{name}` in {:?}", block.fields));
    let offset = field.offset as usize;
    block.initial_values[offset..offset + n * 4]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b))
        .collect()
}

#[test]
fn authored_scalar_and_vector_values_use_compiler_arithmetic_and_exact_integer_bits() {
    let p = compile_decls(
        "const float scale = 0.125; uniform float gain = scale * 3.0, bias = -0.5; \
         uniform bool enabled = true; uniform uint mask = 4294967295u; \
         uniform ivec4 shifts = ivec4(-7, 2, -3, 9); \
         uniform vec3 tint = vec3(0.25, 0.5, 0.75); uniform float absent;",
    );
    assert_eq!(words(&p, "gain", 1), [0.375f32.to_bits()]);
    assert_eq!(words(&p, "bias", 1), [(-0.5f32).to_bits()]);
    assert_eq!(words(&p, "enabled", 1), [1]);
    assert_eq!(words(&p, "mask", 1), [u32::MAX]);
    assert_eq!(
        words(&p, "shifts", 4),
        [(-7i32) as u32, 2, (-3i32) as u32, 9]
    );
    assert_eq!(
        words(&p, "tint", 3),
        [0.25f32.to_bits(), 0.5f32.to_bits(), 0.75f32.to_bits()]
    );
    assert_eq!(words(&p, "absent", 1), [0]);
}

#[test]
fn matrix_columns_and_arrays_keep_uniform_padding_and_neighbor_values() {
    let p = compile_decls(
        "uniform mat3 basis = mat3(1.0,2.0,3.0,4.0,5.0,6.0,7.0,8.0,9.0); \
         uniform mat4 textureMatrix = mat4(1.0); \
         uniform float stops[3] = float[](0.125, 0.375, 0.875); \
         uniform vec4 after = vec4(0.625);",
    );
    let f = |x: f32| x.to_bits();
    assert_eq!(
        words(&p, "basis", 12),
        [
            f(1.),
            f(2.),
            f(3.),
            0,
            f(4.),
            f(5.),
            f(6.),
            0,
            f(7.),
            f(8.),
            f(9.),
            0
        ]
    );
    assert_eq!(
        words(&p, "textureMatrix", 16),
        [
            f(1.),
            0,
            0,
            0,
            0,
            f(1.),
            0,
            0,
            0,
            0,
            f(1.),
            0,
            0,
            0,
            0,
            f(1.)
        ]
    );
    assert_eq!(
        words(&p, "stops", 12),
        [f(0.125), 0, 0, 0, f(0.375), 0, 0, 0, f(0.875), 0, 0, 0]
    );
    assert_eq!(words(&p, "after", 4), [f(0.625); 4]);
}

#[test]
fn shared_stage_defaults_merge_by_value_and_conflicts_report_original_location() {
    let vertex = "#version 430 core\nuniform float gain = 0.25;\nvoid main() { gl_Position = vec4(gain); }\n";
    let env = loose_env();
    let limits = Limits::default();

    let frag_same = "#version 430 core\nuniform float gain = 1.0 / 4.0;\nlayout(location = 0) out vec4 color; void main() { color = vec4(gain); }\n";
    let p = compile_vf(vertex, frag_same, &env, &limits)
        .unwrap_or_else(|e| panic!("matching defaults failed: {e}"));
    validate_all_stages(&p, naga::valid::Capabilities::empty());
    assert_eq!(words(&p, "gain", 1), [0.25f32.to_bits()]);

    let frag_uninit = "#version 430 core\nuniform float gain;\nlayout(location = 0) out vec4 color; void main() { color = vec4(gain); }\n";
    let p = compile_vf(vertex, frag_uninit, &env, &limits)
        .unwrap_or_else(|e| panic!("single-sided default failed: {e}"));
    validate_all_stages(&p, naga::valid::Capabilities::empty());
    assert_eq!(words(&p, "gain", 1), [0.25f32.to_bits()]);

    let frag_conflict = "#version 430 core\nuniform float gain = 0.75;\nlayout(location = 0) out vec4 color; void main() { color = vec4(gain); }\n";
    let stages = [
        StageSource {
            stage: StageKind::Vertex,
            file: "original.vsh",
            dir: "",
            source: vertex,
        },
        StageSource {
            stage: StageKind::Fragment,
            file: "original.fsh",
            dir: "",
            source: frag_conflict,
        },
    ];
    let err = compile_stages(&stages, &env, &limits, &NoIncludes)
        .expect_err("conflicting defaults across stages must fail");
    assert!(
        err.diagnostics.iter().any(|d| d.severity == Severity::Error
            && d.code == DiagCode::UniformDefaultMismatch
            && d.file == "original.fsh"
            && d.line == 2),
        "{:?}",
        err.diagnostics
    );
}

#[test]
fn compute_programs_receive_initial_contents_and_nonconstant_uniform_initializers_fail() {
    let env = loose_env();
    let limits = Limits::default();
    let p = compile_single(
        StageKind::Compute,
        "init.csh",
        "#version 430 core\nlayout(local_size_x = 1) in;\nuniform vec4 seed = vec4(0.125, 0.25, 0.5, 1.0);\nvoid main() {}\n",
        &env,
        &limits,
    )
    .unwrap_or_else(|e| panic!("compute uniform default failed: {e}"));
    validate_all_stages(&p, naga::valid::Capabilities::empty());
    assert_eq!(
        words(&p, "seed", 4),
        [
            0.125f32.to_bits(),
            0.25f32.to_bits(),
            0.5f32.to_bits(),
            1.0f32.to_bits()
        ]
    );

    let err = compile_vf(
        MINIMAL_CORE_VERT,
        "#version 430 core\nuniform float runtime;\nuniform float value = runtime;\nlayout(location = 0) out vec4 c; void main() { c = vec4(value); }\n",
        &env,
        &limits,
    )
    .expect_err("non-constant uniform initializer must fail");
    assert!(
        err.diagnostics.iter().any(|d| d.severity == Severity::Error
            && matches!(
                d.code,
                DiagCode::UniformDefaultNonConst | DiagCode::NotConstExpr
            )),
        "{:?}",
        err.diagnostics
    );
}

#[test]
fn double_uniform_defaults_are_encoded_or_handled_without_corrupting_neighbors() {
    let env = loose_env();
    let limits = Limits::default();
    let frag = "#version 430 core\nuniform double unknown = double(2.0);\nuniform float kept = 0.625;\nlayout(location = 0) out vec4 color; void main() { color = vec4(kept); }\n";
    let p = compile_vf(MINIMAL_CORE_VERT, frag, &env, &limits)
        .unwrap_or_else(|e| panic!("double uniform default failed: {e}"));
    validate_all_stages(&p, env.capabilities);
    assert_eq!(words(&p, "kept", 1), [0.625f32.to_bits()]);
    assert_eq!(words(&p, "unknown", 2), [0, 0]);
    assert!(
        p.diagnostics
            .iter()
            .any(|d| d.message.contains("unknown") && d.message.contains("using zero")),
        "{:?}",
        p.diagnostics
    );
    let frag_mod = &p.stages[&StageKind::Fragment].module;
    assert!(
        !frag_mod.types.iter().any(|(_, t)| matches!(
            t.inner,
            naga::TypeInner::Scalar(naga::Scalar::F64)
                | naga::TypeInner::Vector {
                    scalar: naga::Scalar::F64,
                    ..
                }
        )),
        "unused double uniform must not leave f64 types in emitted Naga IR"
    );
}
