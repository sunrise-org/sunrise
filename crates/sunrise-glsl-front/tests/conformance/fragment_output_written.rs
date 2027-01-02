use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::result::OutputReflection;

use crate::common::{
    MINIMAL_120_VERT, MINIMAL_CORE_VERT, compat_env, compile_vf, loose_env, validate_all_stages,
};

fn output_written_map(outputs: &[OutputReflection]) -> Vec<(u32, bool)> {
    let mut pairs: Vec<(u32, bool)> = outputs.iter().map(|o| (o.location, o.written)).collect();
    pairs.sort_by_key(|&(loc, _)| loc);
    pairs
}

fn compile_core_frag(source: &str) -> Vec<OutputReflection> {
    let compiled = compile_vf(MINIMAL_CORE_VERT, source, &loose_env(), &Limits::default())
        .unwrap_or_else(|err| panic!("compile failed:\n{source}\n{err}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    compiled.reflection.outputs
}

fn compile_compat_frag(vert: &str, source: &str) -> Vec<OutputReflection> {
    let compiled = compile_vf(vert, source, &compat_env(), &Limits::default())
        .unwrap_or_else(|err| panic!("compile failed:\n{source}\n{err}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    compiled.reflection.outputs
}

#[test]
fn assigned_and_unassigned_user_outputs() {
    let outputs = compile_core_frag(
        "#version 450 core\n\
         layout(location = 0) out vec4 o_written;\n\
         layout(location = 1) out vec4 o_unassigned;\n\
         void main() {\n\
             o_written = vec4(1.0);\n\
         }\n",
    );
    assert_eq!(output_written_map(&outputs), vec![(0, true), (1, false)]);
}

#[test]
fn write_only_in_unreachable_function_does_not_count() {
    let outputs = compile_core_frag(
        "#version 450 core\n\
         layout(location = 0) out vec4 o_live;\n\
         layout(location = 1) out vec4 o_dead;\n\
         layout(location = 2) out vec4 o_dead_chain;\n\
         void write_live() { o_live = vec4(1.0); }\n\
         void write_dead() { o_dead = vec4(1.0); }\n\
         void write_dead_leaf() { o_dead_chain = vec4(1.0); }\n\
         void write_dead_outer() { write_dead_leaf(); }\n\
         void main() {\n\
             write_live();\n\
         }\n",
    );
    assert_eq!(
        output_written_map(&outputs),
        vec![(0, true), (1, false), (2, false)]
    );
}

#[test]
fn writes_through_swizzle_compound_inc_dec_and_index() {
    let outputs = compile_core_frag(
        "#version 450 core\n\
         layout(location = 0) out vec4 o_swizzle;\n\
         layout(location = 1) out vec4 o_compound;\n\
         layout(location = 2) out float o_inc;\n\
         layout(location = 3) out float o_dec;\n\
         layout(location = 4) out vec4 o_vec_index;\n\
         layout(location = 5) out vec4 o_untouched;\n\
         void main() {\n\
             o_swizzle.rgb = vec3(0.5);\n\
             o_compound += vec4(0.25);\n\
             o_inc++;\n\
             --o_dec;\n\
             o_vec_index[2] = 1.0;\n\
         }\n",
    );
    assert_eq!(
        output_written_map(&outputs),
        vec![
            (0, true),
            (1, true),
            (2, true),
            (3, true),
            (4, true),
            (5, false),
        ]
    );
}

#[test]
fn writes_through_out_inout_and_builtin_out_parameters() {
    let outputs = compile_core_frag(
        "#version 450 core\n\
         layout(location = 0) out vec4 o_out_param;\n\
         layout(location = 1) out vec4 o_inout_param;\n\
         layout(location = 2) out vec4 o_builtin_out;\n\
         layout(location = 3) out vec4 o_in_param_only;\n\
         void set_out(out vec4 dst) { dst = vec4(1.0); }\n\
         void bump_inout(inout vec4 dst) { dst += vec4(0.5); }\n\
         void mutate_copy(vec4 v) { v = vec4(1.0); }\n\
         void main() {\n\
             set_out(o_out_param);\n\
             bump_inout(o_inout_param);\n\
             vec4 frac = modf(vec4(1.5), o_builtin_out);\n\
             mutate_copy(o_in_param_only);\n\
             o_inout_param += frac;\n\
         }\n",
    );
    assert_eq!(
        output_written_map(&outputs),
        vec![(0, true), (1, true), (2, true), (3, false)]
    );
}

#[test]
fn user_output_array_tracks_constant_and_dynamic_elements() {
    let const_outputs = compile_core_frag(
        "#version 450 core\n\
         layout(location = 0) out vec4 o_arr[3];\n\
         void main() {\n\
             o_arr[1].rg = vec2(1.0);\n\
         }\n",
    );
    assert_eq!(
        output_written_map(&const_outputs),
        vec![(0, false), (1, true), (2, false)]
    );

    let dyn_outputs = compile_core_frag(
        "#version 450 core\n\
         uniform int idx;\n\
         layout(location = 0) out vec4 o_arr[3];\n\
         void main() {\n\
             o_arr[idx] = vec4(1.0);\n\
         }\n",
    );
    assert_eq!(
        output_written_map(&dyn_outputs),
        vec![(0, true), (1, true), (2, true)]
    );
}

#[test]
fn frag_data_constant_slot_only_and_read_vs_write() {
    let single = compile_compat_frag(
        MINIMAL_120_VERT,
        "#version 120\nvoid main() { gl_FragData[1] = vec4(1.0); }\n",
    );
    assert_eq!(output_written_map(&single), vec![(1, true)]);

    let swizzle = compile_compat_frag(
        MINIMAL_120_VERT,
        "#version 120\nvoid main() { gl_FragData[1].rgb = vec3(1.0); }\n",
    );
    assert_eq!(output_written_map(&swizzle), vec![(1, true)]);

    let read_and_write = compile_compat_frag(
        MINIMAL_120_VERT,
        "#version 120\nvoid main() { vec4 v = gl_FragData[0]; gl_FragData[1] = v; }\n",
    );
    assert_eq!(
        output_written_map(&read_and_write),
        vec![(0, false), (1, true)]
    );
}

#[test]
fn frag_data_runtime_index_marks_all_declared_slots() {
    let dyn_write = compile_compat_frag(
        MINIMAL_120_VERT,
        "#version 120\nuniform int idx;\nvoid main() { gl_FragData[idx] = vec4(1.0); }\n",
    );
    assert_eq!(
        output_written_map(&dyn_write),
        (0..8).map(|loc| (loc, true)).collect::<Vec<_>>()
    );

    let mut narrow_env = compat_env();
    narrow_env.glsl_limits.max_draw_buffers = 4;
    let narrow_compiled = compile_vf(
        MINIMAL_120_VERT,
        "#version 120\nuniform int idx;\nvoid main() { gl_FragData[idx] = vec4(1.0); }\n",
        &narrow_env,
        &Limits::default(),
    )
    .unwrap_or_else(|err| panic!("compile failed: {err}"));
    validate_all_stages(&narrow_compiled, naga::valid::Capabilities::empty());
    assert_eq!(
        output_written_map(&narrow_compiled.reflection.outputs),
        (0..4).map(|loc| (loc, true)).collect::<Vec<_>>()
    );

    let dyn_read_const_write = compile_compat_frag(
        MINIMAL_120_VERT,
        "#version 120\n\
         uniform int idx;\n\
         void main() { vec4 v = gl_FragData[idx]; gl_FragData[1] = v; }\n",
    );
    assert_eq!(
        output_written_map(&dyn_read_const_write),
        (0..8).map(|loc| (loc, loc == 1)).collect::<Vec<_>>()
    );
}

#[test]
fn frag_color_written_and_read_only() {
    let written = compile_compat_frag(
        MINIMAL_120_VERT,
        "#version 120\nvoid main() { gl_FragColor = vec4(1.0); }\n",
    );
    assert_eq!(output_written_map(&written), vec![(0, true)]);

    let read_only = compile_compat_frag(
        MINIMAL_120_VERT,
        "#version 120\nvoid main() { vec4 v = gl_FragColor; }\n",
    );
    assert_eq!(output_written_map(&read_only), vec![(0, false)]);
}

#[test]
fn conditional_write_of_one_of_two_user_outputs() {
    let outputs = compile_core_frag(
        "#version 450 core\n\
         uniform int flag;\n\
         layout(location = 0) out vec4 o_first;\n\
         layout(location = 1) out vec4 o_second;\n\
         void main() {\n\
             if (flag > 0) {\n\
                 o_first = vec4(1.0);\n\
             }\n\
         }\n",
    );
    assert_eq!(output_written_map(&outputs), vec![(0, true), (1, false)]);
}

#[test]
fn component_packed_and_shadowed_outputs() {
    let outputs = compile_core_frag(
        "#version 450 core\n\
         layout(location = 0, component = 0) out float o_a;\n\
         layout(location = 0, component = 1) out float o_b;\n\
         layout(location = 1, component = 0) out float o_c;\n\
         layout(location = 1, component = 1) out float o_d;\n\
         layout(location = 2) out vec4 o_shadowed;\n\
         void main() {\n\
             o_b = 1.0;\n\
             vec4 o_shadowed = vec4(0.5);\n\
             o_shadowed = vec4(1.0);\n\
         }\n",
    );
    assert_eq!(
        output_written_map(&outputs),
        vec![(0, true), (1, false), (2, false)]
    );
}
