use sunrise_glsl_front::env::Environment;
use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::stage::StageKind;

use crate::common::{
    MINIMAL_COMPAT_VERT, compat_env, compile_single, compile_vf, find_local_var,
    validate_all_stages,
};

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

fn assert_count(decls: &str, tail_expr: &str, expected: u32) {
    let frag = format!(
        "#version 440 compatibility\n{decls}\nvoid main() {{ float probe[count]; probe[0] = 0.0; gl_FragColor = {tail_expr} + vec4(probe[0]); }}\n"
    );
    let compiled = compile_vf(
        MINIMAL_COMPAT_VERT,
        &frag,
        &compat_env(),
        &Limits::default(),
    )
    .unwrap_or_else(|e| panic!("compile failed for:\n{frag}\n{e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    let module = &compiled.stages[&StageKind::Fragment].module;
    let probe = find_local_var(module, "probe").expect("probe local array");
    assert!(
        matches!(
            module.types[probe.ty].inner,
            naga::TypeInner::Array {
                size: naga::ArraySize::Constant(n),
                ..
            } if n.get() == expected
        ),
        "expected count={expected}, got {:?}",
        module.types[probe.ty].inner
    );
}

#[test]
fn unsized_global_brace_initializer_has_constant_length() {
    assert_count(
        "const int values[] = {2, 5, 8}; const int count = values.length();",
        "vec4(float(count), float(values[2]), 0.0, 1.0)",
        3,
    );
}

#[test]
fn sized_brace_initializer_control() {
    assert_count(
        "const int values[3] = {2, 5, 8}; const int count = values.length();",
        "vec4(float(count), float(values[2]), 0.0, 1.0)",
        3,
    );
}

#[test]
fn unsized_constructor_initializer_control() {
    assert_count(
        "const int values[] = int[](2, 5, 8); const int count = values.length();",
        "vec4(float(count), float(values[2]), 0.0, 1.0)",
        3,
    );
}

#[test]
fn trailing_comma_does_not_add_an_element() {
    assert_count(
        "const int values[] = {2, 5, 8,}; const int count = values.length();",
        "vec4(float(count))",
        3,
    );
}

#[test]
fn nested_aggregate_elements_are_counted_once() {
    assert_count(
        "const ivec2 values[] = {{2, 5}, {8, 13}}; const int count = values.length();",
        "vec4(float(count), vec2(values[1]), 1.0)",
        2,
    );
}

#[test]
fn inner_constructors_do_not_supply_the_outer_length() {
    assert_count(
        "const ivec3 values[] = {ivec3(2, 5, 8), ivec3(13), ivec3(21, 34, 55), ivec3(89)}; const int count = values.length();",
        "vec4(float(count))",
        4,
    );
}

#[test]
fn arrays_of_arrays_keep_the_outer_element_count() {
    assert_count(
        "const int values[][2] = {{1, 2}, {3, 4}, {5, 6}}; const int count = values.length();",
        "vec4(float(count))",
        3,
    );
}

#[test]
fn local_brace_arrays_have_a_fixed_length() {
    let compiled = compile_frag(
        "void main() { const int values[] = {2, 5, 8}; float probe[values.length()]; probe[0] = float(values[0]); gl_FragColor = vec4(probe[0]); }",
    )
    .unwrap_or_else(|e| panic!("compile failed: {e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    let module = &compiled.stages[&StageKind::Fragment].module;
    let probe = find_local_var(module, "probe").expect("probe local array");
    assert!(matches!(
        module.types[probe.ty].inner,
        naga::TypeInner::Array {
            size: naga::ArraySize::Constant(n),
            ..
        } if n.get() == 3
    ));
}

#[test]
fn invalid_aggregate_initializers_still_fail() {
    for source in [
        "const int values[2] = {1, 2, 3}; void main() { gl_FragColor = vec4(float(values.length())); }",
        "const int values[] = {}; void main() { gl_FragColor = vec4(float(values.length())); }",
        "const int values[]; const int count = values.length(); void main() { gl_FragColor = vec4(float(count)); }",
    ] {
        assert!(
            compile_frag(source).is_err(),
            "accepted invalid source: {source}"
        );
    }
}

#[test]
fn runtime_storage_array_remains_dynamically_sized() {
    let source = "#version 440 compatibility\n\
        layout(local_size_x = 1) in;\n\
        layout(std430, binding = 0) buffer Data { int values[]; };\n\
        void main() { if (values.length() > 0) values[0] = values.length(); }\n";
    let compiled = compile_single(
        StageKind::Compute,
        "runtime.csh",
        source,
        &Environment::default(),
        &Limits::default(),
    )
    .unwrap_or_else(|e| panic!("compile failed: {e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    let module = &compiled.stages[&StageKind::Compute].module;
    assert!(module.types.iter().any(|(_, ty)| matches!(
        ty.inner,
        naga::TypeInner::Array {
            size: naga::ArraySize::Dynamic,
            ..
        }
    )));
}
