#[allow(dead_code)]
#[path = "support/backends.rs"]
mod backends;
#[path = "exec/gen_aggregates_layout.rs"]
mod gen_aggregates_layout;
#[path = "exec/gen_atomics.rs"]
mod gen_atomics;
#[path = "exec/gen_buffer_call_indices.rs"]
mod gen_buffer_call_indices;
#[path = "exec/gen_builtins.rs"]
mod gen_builtins;
#[path = "exec/gen_const_fold.rs"]
mod gen_const_fold;
#[path = "exec/gen_control_flow.rs"]
mod gen_control_flow;
#[path = "exec/gen_ctors.rs"]
mod gen_ctors;
#[path = "exec/gen_funcs_order.rs"]
mod gen_funcs_order;
#[path = "exec/gen_ops.rs"]
mod gen_ops;
#[path = "exec/gen_render.rs"]
mod gen_render;
#[path = "exec/gpu.rs"]
mod gpu;
#[path = "exec/harness.rs"]
mod harness;
#[path = "exec/tools.rs"]
mod tools;

use std::path::PathBuf;

use harness::{ExecProgram, RenderExecProgram, run_corpus, validate_corpus};
use tools::ExternalTools;

fn build_corpus() -> (Vec<ExecProgram>, Vec<RenderExecProgram>) {
    let mut compute = Vec::new();
    compute.extend(gen_ops::generate());
    compute.extend(gen_ctors::generate());
    compute.extend(gen_builtins::generate());
    compute.extend(gen_const_fold::generate());
    compute.extend(gen_funcs_order::generate());
    compute.extend(gen_buffer_call_indices::generate());
    compute.extend(gen_control_flow::generate());
    compute.extend(gen_aggregates_layout::generate());
    compute.extend(gen_atomics::generate());
    let render = gen_render::generate();
    validate_corpus(&compute, &render);
    (compute, render)
}

#[test]
fn corpus_self_check() {
    let (compute, _) = build_corpus();
    let mut nested = compute
        .into_iter()
        .find(|prog| prog.name == "layout_std140_ubo_nested_struct_mat2")
        .expect("missing nested matrix case");

    // Recreate the historical overflow with the shader, slot metadata and backing buffer all declaring 26 words.
    assert!(nested.source.contains("uint out_bits[27];"));
    nested.source = nested
        .source
        .replace("uint out_bits[27];", "uint out_bits[26];");
    nested.output_slots.get_mut(&1).unwrap().truncate(26);
    let output = nested.bindings.iter_mut().find(|b| b.binding == 1).unwrap();
    let gpu::BindingKind::StorageReadWrite { initial } = &mut output.kind else {
        panic!("expected a writable output buffer");
    };
    initial.truncate(26 * 4);

    let panic = std::panic::catch_unwind(|| validate_corpus(&[nested], &[]))
        .expect_err("corpus self-check missed the 27th write");
    assert!(
        panic
            .downcast_ref::<String>()
            .is_some_and(|message| message.contains("writes 27 elements")),
        "self-check failed for a reason other than the 27th write"
    );
}

#[test]
#[ignore = "runs differential GLSL execution against SUNRISE_GLSLANG on the selected Vulkan adapter"]
fn differential_execution() {
    let glslang = PathBuf::from(
        std::env::var("SUNRISE_GLSLANG")
            .expect("set SUNRISE_GLSLANG to the path of glslangValidator"),
    );
    let tools = ExternalTools::discover(glslang);
    let filter = std::env::var("SUNRISE_GLSL_EXEC_FILTER").ok();
    let dump_dir = std::env::var("SUNRISE_GLSL_EXEC_DUMP")
        .ok()
        .map(PathBuf::from);
    let allow_findings = std::env::var("SUNRISE_GLSL_EXEC_ALLOW_FINDINGS")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    let (mut compute, mut render) = build_corpus();
    if let Some(ref f) = filter {
        let needle = f.to_ascii_lowercase();
        compute.retain(|p| {
            p.name.to_ascii_lowercase().contains(&needle)
                || p.category.label().to_ascii_lowercase().contains(&needle)
        });
        render.retain(|p| {
            p.name.to_ascii_lowercase().contains(&needle)
                || p.category.label().to_ascii_lowercase().contains(&needle)
        });
    }
    assert!(
        !compute.is_empty() || !render.is_empty(),
        "no execution programs matched filter {filter:?}"
    );

    let summary = run_corpus(&tools, &compute, &render, dump_dir.as_deref());
    summary.print_stdout();

    if !allow_findings && !summary.findings.is_empty() {
        panic!(
            "differential execution recorded {} finding(s) across {} program(s); inspect output above",
            summary.findings.len(),
            compute.len() + render.len()
        );
    }
}
