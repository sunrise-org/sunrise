use sunrise_glsl_front::diag::DiagCode;
use sunrise_glsl_front::limits::Limits;

use crate::common::{MINIMAL_COMPAT_VERT, compat_env, compile_vf, validate_all_stages};

const SAMPLER: &str = "uniform sampler2D colortex0;\nuniform float k;\n";

fn compile_frag(
    body: &str,
) -> Result<sunrise_glsl_front::result::CompiledProgram, sunrise_glsl_front::result::CompileError> {
    let frag = format!("#version 440 compatibility\n{body}\n");
    compile_vf(
        MINIMAL_COMPAT_VERT,
        &frag,
        &compat_env(),
        &Limits::default(),
    )
}

fn assert_compiles(body: &str) {
    let compiled =
        compile_frag(body).unwrap_or_else(|e| panic!("compile failed for:\n{body}\n{e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
}

#[test]
fn a_const_local_is_a_texel_offset() {
    assert_compiles(&format!(
        "{SAMPLER}vec4 f(vec2 p) {{ const ivec2 offset = ivec2(0, -2); return textureLodOffset(colortex0, p, 0.0, offset); }}\n\
         void main() {{ gl_FragColor = f(gl_FragCoord.xy); }}\n"
    ));
}

#[test]
fn a_const_local_in_a_loop_is_a_texel_offset() {
    assert_compiles(&format!(
        "{SAMPLER}void main() {{\n    vec4 s = vec4(0.0);\n    for (int i = 0; i < 3; i++) {{\n        \
         const ivec2 step = ivec2(1, 0) * 2;\n        \
         s += textureOffset(colortex0, gl_FragCoord.xy, step) + texelFetchOffset(colortex0, ivec2(gl_FragCoord.xy), 0, step);\n    }}\n    \
         gl_FragColor = s;\n}}\n"
    ));
}

#[test]
fn a_const_local_of_other_constants_is_a_texel_offset() {
    assert_compiles(&format!(
        "{SAMPLER}const int far = 2;\n\
         void main() {{\n    const int step = far;\n    const int twice = step;\n    \
         const ivec2 offset = ivec2(twice, -step) * 2;\n    \
         gl_FragColor = textureOffset(colortex0, gl_FragCoord.xy, offset) * float(twice);\n}}\n"
    ));
}

#[test]
fn const_locals_that_are_not_offsets_still_compile() {
    assert_compiles(&format!(
        "{SAMPLER}void main() {{\n    const float w[3] = float[3](0.25, 0.5, 0.25);\n    const float scale = k * 2.0;\n    \
         float s = 0.0;\n    for (int i = 0; i < 3; i++) s += w[i];\n    gl_FragColor = vec4(s * scale);\n}}\n"
    ));
    let err = compile_frag(&format!(
        "{SAMPLER}void main() {{ const float scale = k * 2.0; scale = 1.0; gl_FragColor = vec4(scale); }}\n"
    ))
    .expect_err("mutating a runtime-initialized const local must fail");
    assert!(
        err.diagnostics
            .iter()
            .any(|d| d.code == DiagCode::NotAnLValue),
        "{:?}",
        err.diagnostics
    );
}
