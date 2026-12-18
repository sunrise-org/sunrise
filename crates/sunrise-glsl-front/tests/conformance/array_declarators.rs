use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::stage::StageKind;

use crate::common::{
    MINIMAL_COMPAT_VERT, compat_env, compile_vf, find_local_var, validate_all_stages,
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

fn assert_count(body: &str, expected: u32) {
    // Size a local array by `count` so the evaluated constant value is pinned in IR regardless of constant folding.
    let frag = format!(
        "#version 440 compatibility\n{body}\nvoid main() {{ float probe[count]; probe[0] = float(count); gl_FragColor = vec4(probe[0]); }}\n"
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
fn each_sized_array_starts_from_the_common_scalar_type() {
    assert_count(
        "const int first[2] = {1, 2}, second[3] = {3, 4, 5}; const int count = first.length() + second.length();",
        5,
    );
}

#[test]
fn constructor_inferred_sizes_are_independent() {
    assert_count(
        "const int first[] = int[](1, 2), second[] = int[](3, 4, 5); const int count = first.length() + second.length();",
        5,
    );
}

#[test]
fn scalar_after_an_array_keeps_its_scalar_type() {
    assert_count(
        "const int first[2] = {1, 2}, tail = 4; const int count = first.length() + tail;",
        6,
    );
}

#[test]
fn a_middle_array_does_not_change_either_scalar() {
    assert_count(
        "const int head = 1, values[2] = {3, 4}, tail = 5; const int count = head + values.length() + tail;",
        8,
    );
}

#[test]
fn an_array_on_the_common_type_is_retained_for_each_declarator() {
    assert_count(
        "const int[2] first = {1, 2}, second[3] = {{3, 4}, {5, 6}, {7, 8}}; const int count = first.length() + second.length();",
        5,
    );
}

#[test]
fn local_array_declarators_keep_independent_sizes() {
    let compiled = compile_frag(
        "void main() { int first[2], second[3]; first[1] = 7; second[2] = 9; gl_FragColor = vec4(float(first[1] + second[2])); }",
    )
    .unwrap_or_else(|e| panic!("compile failed: {e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    let module = &compiled.stages[&StageKind::Fragment].module;
    for (name, expected) in [("first", 2u32), ("second", 3u32)] {
        let var = find_local_var(module, name).unwrap_or_else(|| panic!("missing local `{name}`"));
        assert!(
            matches!(
                module.types[var.ty].inner,
                naga::TypeInner::Array {
                    size: naga::ArraySize::Constant(n),
                    ..
                } if n.get() == expected
            ),
            "`{name}` expected size {expected}, got {:?}",
            module.types[var.ty].inner
        );
    }
}

#[test]
fn separate_declarations_remain_a_positive_control() {
    assert_count(
        "const int first[2] = {1, 2}; const int second[3] = {3, 4, 5}; const int count = first.length() + second.length();",
        5,
    );
}

#[test]
fn invalid_later_initializers_remain_errors() {
    for source in [
        "const int first[2] = {1, 2}, second[3] = {3, 4}; void main() { gl_FragColor = vec4(float(second.length())); }",
        "const int first[2] = {1, 2}, second[3] = {vec2(3.0), 4, 5}; void main() { gl_FragColor = vec4(float(second.length())); }",
    ] {
        assert!(
            compile_frag(source).is_err(),
            "accepted invalid source: {source}"
        );
    }
}
