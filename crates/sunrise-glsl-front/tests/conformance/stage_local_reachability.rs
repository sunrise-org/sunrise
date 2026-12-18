use sunrise_glsl_front::env::StageSource;
use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::stage::StageKind;

use crate::common::{
    MINIMAL_120_VERT, MapIncludes, compat_env, compile_stages, compile_vf, gbuffers_env,
    shadow_env, validate_all_stages,
};

fn compile_frag(
    source: &str,
) -> Result<sunrise_glsl_front::result::CompiledProgram, sunrise_glsl_front::result::CompileError> {
    compile_vf(MINIMAL_120_VERT, source, &compat_env(), &Limits::default())
}

#[test]
fn unused_vertex_helper_in_a_shared_fragment_header_compiles() {
    let compiled = compile_frag(
        "#version 120\nvec2 texel1() { return gl_MultiTexCoord1.xy; }\nvoid main() { gl_FragColor = vec4(0.5); }\n",
    )
    .unwrap_or_else(|e| panic!("unused vertex helper rejected: {e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
}

#[test]
fn a_shared_helper_is_live_only_in_the_vertex_stage() {
    let includes = MapIncludes::new(&[(
        "lib/shared.glsl",
        "#define LIGHTMAP texel1\nvec2 texel1() { return gl_MultiTexCoord1.xy; }\n",
    )]);
    let vert = "#version 120\n#include \"/lib/shared.glsl\"\nvoid main() { gl_Position = ftransform(); gl_Position.xy += LIGHTMAP(); }\n";
    let frag =
        "#version 120\n#include \"/lib/shared.glsl\"\nvoid main() { gl_FragColor = vec4(0.5); }\n";
    let stages = [
        StageSource {
            stage: StageKind::Vertex,
            file: "composite.vsh",
            dir: "",
            source: vert,
        },
        StageSource {
            stage: StageKind::Fragment,
            file: "composite.fsh",
            dir: "",
            source: frag,
        },
    ];
    for env in [compat_env(), gbuffers_env(), shadow_env()] {
        let compiled = compile_stages(&stages, &env, &Limits::default(), &includes)
            .unwrap_or_else(|e| panic!("compile failed: {e}"));
        validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    }
}

#[test]
fn required_overloads_prototypes_and_global_initializers_survive() {
    let live = "#version 120\n\
        float initial() { return 0.25; }\n\
        float factor = initial();\n\
        float scale(float value);\n\
        vec2 scale(vec2 value);\n\
        float scale(float value) { return value * factor; }\n\
        vec2 scale(vec2 value) { return value * factor; }\n\
        void main() { gl_FragColor = vec4(scale(1.0), scale(vec2(2.0)), 1.0); }\n";
    let c1 = compile_frag(live).unwrap_or_else(|e| panic!("live compile failed: {e}"));
    validate_all_stages(&c1, naga::valid::Capabilities::empty());
    let c2 = compile_frag(&format!(
        "{live}\nvec2 unused() {{ return gl_MultiTexCoord1.xy; }}\n"
    ))
    .unwrap_or_else(|e| panic!("live + unused compile failed: {e}"));
    validate_all_stages(&c2, naga::valid::Capabilities::empty());
}

#[test]
fn only_unreachable_call_chains_are_removed() {
    let helpers = "#version 120\nvec2 texel1() { return gl_MultiTexCoord1.xy; }\nvec4 relay() { return vec4(texel1(), 0.0, 1.0); }\n";
    let ok = compile_frag(&format!(
        "{helpers}void main() {{ gl_FragColor = vec4(0.5); }}\n"
    ))
    .unwrap_or_else(|e| panic!("unreachable helper chain rejected: {e}"));
    validate_all_stages(&ok, naga::valid::Capabilities::empty());

    let err = compile_frag(&format!(
        "{helpers}void main() {{ gl_FragColor = relay(); }}\n"
    ))
    .expect_err("reachable vertex input must remain an error");
    assert!(
        err.diagnostics
            .iter()
            .any(|d| d.message.contains("gl_MultiTexCoord1")),
        "{:?}",
        err.diagnostics
    );
}

#[test]
fn retained_global_initializers_are_reachability_roots() {
    let err = compile_frag(
        "#version 120\nvec2 texel1() { return gl_MultiTexCoord1.xy; }\nvec2 saved = texel1();\nvoid main() { gl_FragColor = vec4(0.5); }\n",
    )
    .expect_err("an initializer must not lose its required function");
    assert!(
        err.diagnostics
            .iter()
            .any(|d| d.message.contains("gl_MultiTexCoord1")),
        "{:?}",
        err.diagnostics
    );
}

#[test]
fn errors_after_removed_helpers_keep_the_include_file_and_line() {
    let includes = MapIncludes::new(&[(
        "lib/fault.glsl",
        "vec2 unused() {\n    return gl_MultiTexCoord1.xy;\n}\nvec4 used() {\n    return vec4(missing_colour);\n}\n",
    )]);
    let stages = [
        StageSource {
            stage: StageKind::Vertex,
            file: "composite.vsh",
            dir: "",
            source: MINIMAL_120_VERT,
        },
        StageSource {
            stage: StageKind::Fragment,
            file: "composite.fsh",
            dir: "",
            source: "#version 120\n#include \"/lib/fault.glsl\"\nvoid main() { gl_FragColor = used(); }\n",
        },
    ];
    let err = compile_stages(&stages, &compat_env(), &Limits::default(), &includes)
        .expect_err("the live error must remain");
    assert!(
        err.diagnostics.iter().any(|d| d.file == "lib/fault.glsl"
            && d.line == 5
            && d.message.contains("missing_colour")),
        "{:?}",
        err.diagnostics
    );
}
