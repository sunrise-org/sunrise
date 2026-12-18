use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::stage::StageKind;

use crate::common::{compat_env, compile_vf, validate_all_stages};

fn vertex_hlsl(declaration: &str, sample: &str) -> String {
    let vertex =
        format!("#version 450\n{declaration}\nvoid main() {{ gl_Position = {sample}; }}\n");
    let fragment = "#version 450 compatibility\nvoid main() { gl_FragData[0] = vec4(1.0); }\n";
    let compiled = compile_vf(&vertex, fragment, &compat_env(), &Limits::default())
        .unwrap_or_else(|e| panic!("compile failed: {e}"));
    let mut outputs = validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    outputs.remove(&StageKind::Vertex).unwrap().hlsl
}

#[test]
fn level_zero_samples_use_methods_hlsl_has() {
    let ordinary = vertex_hlsl("uniform sampler2D image;", "texture(image, vec2(0.5))");
    let ordinary_call = ordinary
        .lines()
        .find(|line| line.contains(".Sample"))
        .unwrap_or_else(|| panic!("missing .Sample call in HLSL:\n{ordinary}"));
    assert!(ordinary_call.contains(".SampleLevel("), "{ordinary_call}");
    assert!(ordinary_call.contains(", 0.0)"), "{ordinary_call}");
    assert!(
        !ordinary_call.contains("SampleLevelZero"),
        "{ordinary_call}"
    );

    let comparison = vertex_hlsl(
        "uniform sampler2DShadow image;",
        "vec4(texture(image, vec3(0.5)))",
    );
    let comparison_call = comparison
        .lines()
        .find(|line| line.contains(".Sample"))
        .unwrap_or_else(|| panic!("missing .Sample call in HLSL:\n{comparison}"));
    assert!(
        comparison_call.contains(".SampleCmpLevelZero("),
        "{comparison_call}"
    );
}
