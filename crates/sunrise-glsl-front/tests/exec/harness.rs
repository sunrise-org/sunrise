use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

use sunrise_glsl_front::compile_program;
use sunrise_glsl_front::env::{BufferPolicy, Environment, ProgramInput, StageSource};
use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::pp::NoIncludes;
use sunrise_glsl_front::stage::StageKind;

use crate::backends::{
    BackendCheckOpts, BackendKind, BackendOutput, validate_module, write_one_backend,
};
use crate::gpu::{
    BindingKind, BindingSpec, DEPTH_ATTACHMENT_KEY, GpuContext, RenderSpec, RunResult,
};
use crate::tools::{ExternalTools, SpirvMetrics, analyze_spirv};

const MIN_TIMING_RUNS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Category {
    Operators,
    ConstructorsSwizzles,
    Builtins,
    ConstFold,
    FunctionsOrder,
    ControlFlow,
    AggregatesLayout,
    Atomics,
    Render,
}

impl Category {
    pub const ALL: [Self; 9] = [
        Self::Operators,
        Self::ConstructorsSwizzles,
        Self::Builtins,
        Self::ConstFold,
        Self::FunctionsOrder,
        Self::ControlFlow,
        Self::AggregatesLayout,
        Self::Atomics,
        Self::Render,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Operators => "operators",
            Self::ConstructorsSwizzles => "constructors_swizzles",
            Self::Builtins => "builtins",
            Self::ConstFold => "const_fold",
            Self::FunctionsOrder => "functions_order",
            Self::ControlFlow => "control_flow",
            Self::AggregatesLayout => "aggregates_layout",
            Self::Atomics => "atomics",
            Self::Render => "render",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotKind {
    Bits,
    Float,
    FloatAllowedUlp {
        max_ulp: u32,
        rule: &'static str,
    },
    /// Checked against the GLSL 4.60 spec-mandated or Sunrise-convention constant
    /// (still fails if our output != `expected`).
    SpecExpected {
        expected: u32,
        rule: &'static str,
    },
}

#[derive(Clone, Debug)]
pub struct SlotDesc {
    pub label: String,
    pub kind: SlotKind,
}

impl SlotDesc {
    pub fn bits(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            kind: SlotKind::Bits,
        }
    }

    pub fn float(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            kind: SlotKind::Float,
        }
    }

    #[allow(dead_code)]
    pub fn float_ulp(label: impl Into<String>, max_ulp: u32, rule: &'static str) -> Self {
        Self {
            label: label.into(),
            kind: SlotKind::FloatAllowedUlp { max_ulp, rule },
        }
    }

    pub fn spec_expected(label: impl Into<String>, expected: u32, rule: &'static str) -> Self {
        Self {
            label: label.into(),
            kind: SlotKind::SpecExpected { expected, rule },
        }
    }
}

#[derive(Clone, Debug)]
pub struct ConstRuntimePair {
    pub binding: u32,
    pub const_slot: usize,
    pub runtime_slot: usize,
    pub label: String,
    pub kind: SlotKind,
}

#[derive(Clone, Debug)]
pub struct ExecProgram {
    pub name: String,
    pub category: Category,
    pub source: String,
    pub bindings: Vec<BindingSpec>,
    pub workgroups: [u32; 3],
    pub local_size: [u32; 3],
    pub capabilities: naga::valid::Capabilities,
    pub output_slots: BTreeMap<u32, Vec<SlotDesc>>,
    pub const_runtime_pairs: Vec<ConstRuntimePair>,
    pub requires_texture_atomic: bool,
    pub lower_buffer_bools: bool,
    pub requires_f64: bool,
}

#[derive(Clone, Debug)]
pub struct RenderExecProgram {
    pub name: String,
    pub category: Category,
    pub vert_source: String,
    pub frag_source: String,
    pub env: Environment,
    pub glslang_defines: Vec<String>,
    pub render: RenderSpec,
    pub output_slots: BTreeMap<u32, Vec<SlotDesc>>,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub enum FindingKind {
    AdapterBlocked {
        reason: String,
    },
    OurCompileFailed {
        our_err: String,
    },
    GlslangCompileFailed {
        glslang_err: String,
    },
    BothCompileFailed {
        our_err: String,
        glslang_err: String,
    },
    OurSpirvValFailed {
        err: String,
    },
    GlslangSpirvValFailed {
        err: String,
    },
    RuntimeError {
        side: &'static str,
        err: String,
    },
    BitMismatch {
        binding: u32,
        slot: usize,
        label: String,
        kind: SlotKind,
        ours: u32,
        glslang: u32,
        total_mismatches_in_program: usize,
    },
    ConstVsRuntimeMismatch {
        label: String,
        ours_const: u32,
        ours_runtime: u32,
        glslang_const: u32,
        glslang_runtime: u32,
    },
}

#[derive(Clone, Debug)]
pub struct Finding {
    pub program: String,
    pub category: Category,
    pub kind: FindingKind,
}

#[derive(Clone, Debug)]
pub struct ProgramMetrics {
    pub name: String,
    pub category: Category,
    pub ours_raw: SpirvMetrics,
    pub ours_no_safety: SpirvMetrics,
    pub ref_raw: SpirvMetrics,
    pub ours_opt: Option<SpirvMetrics>,
    pub ref_opt: Option<SpirvMetrics>,
    pub ours_gpu: Duration,
    pub ref_gpu: Duration,
    pub has_ref_metrics: bool,
    pub comparisons: usize,
    pub bit_identical: usize,
    pub both_nan: usize,
    pub allowed_ulp: usize,
}

#[derive(Clone, Debug, Default)]
pub struct CategoryStats {
    pub programs: usize,
    pub programs_executed: usize,
    pub comparisons: usize,
    pub bit_identical: usize,
    pub both_nan: usize,
    pub allowed_ulp: usize,
    pub mismatches: usize,
    pub ours_raw: SpirvMetrics,
    pub ours_no_safety: SpirvMetrics,
    pub ref_raw: SpirvMetrics,
    pub ours_opt: SpirvMetrics,
    pub ref_opt: SpirvMetrics,
    pub has_opt: bool,
    pub has_ref_timing: bool,
    pub ours_gpu: Duration,
    pub ref_gpu: Duration,
}

pub struct CorpusSummary {
    pub adapter_name: String,
    pub adapter_driver: String,
    pub has_spirv_opt: bool,
    pub timing_runs: usize,
    pub by_category: BTreeMap<Category, CategoryStats>,
    pub program_metrics: Vec<ProgramMetrics>,
    pub findings: Vec<Finding>,
}

/// Generation-time self-check: panics if any generated program declares fewer output slots
/// than its shader writes (literal subscripts or `k++` loops) or mismatches its buffer/attachment size.
pub fn validate_corpus(compute: &[ExecProgram], render: &[RenderExecProgram]) {
    for prog in compute {
        validate_compute_program(prog);
    }
    for prog in render {
        validate_render_program(prog);
    }
}

fn validate_compute_program(prog: &ExecProgram) {
    // 1. Verify every output_slots binding matches a StorageReadWrite buffer of exact word count.
    for (&binding, slots) in &prog.output_slots {
        let spec = prog
            .bindings
            .iter()
            .find(|b| b.binding == binding)
            .unwrap_or_else(|| {
                panic!(
                    "corpus self-check failed for `{}`: output_slots binding {binding} missing from bindings",
                    prog.name
                )
            });
        match &spec.kind {
            BindingKind::StorageReadWrite { initial } => {
                assert_eq!(
                    initial.len(),
                    slots.len() * 4,
                    "corpus self-check failed for `{}`: binding {binding} buffer has {} bytes ({} words) but output_slots declares {} slots",
                    prog.name,
                    initial.len(),
                    initial.len() / 4,
                    slots.len()
                );
            }
            other => panic!(
                "corpus self-check failed for `{}`: output_slots binding {binding} is not StorageReadWrite ({other:?})",
                prog.name
            ),
        }
    }

    // 2. Verify const_runtime_pairs indices are in range.
    for pair in &prog.const_runtime_pairs {
        let len = prog
            .output_slots
            .get(&pair.binding)
            .map(Vec::len)
            .unwrap_or(0);
        assert!(
            pair.const_slot < len && pair.runtime_slot < len,
            "corpus self-check failed for `{}`: const_runtime_pair `{}` indices ({}, {}) out of bounds for len {len}",
            prog.name,
            pair.label,
            pair.const_slot,
            pair.runtime_slot
        );
    }

    // 3. Parse fixed-size scalar output buffer array declarations (`uint`/`int`/`float`/`double`)
    //    in source and check both literal subscript writes `<name>[C] =` and `k++` counter writes
    //    `<name>[k++] =` (including constant-bound `for (int v = 0; v < M; v++)` loops) against `N`.
    let arrays = parse_fixed_scalar_arrays(&prog.source);
    for (arr_name, decl_len) in arrays {
        check_literal_writes(&prog.name, &prog.source, &arr_name, decl_len);
        check_k_counter_writes(&prog.name, &prog.source, &arr_name, decl_len);
    }
}

fn validate_render_program(prog: &RenderExecProgram) {
    let px = (prog.render.width * prog.render.height) as usize;
    for (&att, slots) in &prog.output_slots {
        if att == DEPTH_ATTACHMENT_KEY {
            assert!(
                prog.render.depth_attachment.is_some(),
                "corpus self-check failed for `{}`: depth output_slots without depth_attachment",
                prog.name
            );
            assert_eq!(
                slots.len(),
                px,
                "corpus self-check failed for `{}`: depth slots {} != {} pixels",
                prog.name,
                slots.len(),
                px
            );
        } else {
            assert!(
                (att as usize) < prog.render.color_attachments.len(),
                "corpus self-check failed for `{}`: color attachment {att} out of range ({})",
                prog.name,
                prog.render.color_attachments.len()
            );
            assert_eq!(
                slots.len(),
                px * 4,
                "corpus self-check failed for `{}`: color attachment {att} slots {} != {} words",
                prog.name,
                slots.len(),
                px * 4
            );
        }
    }
}

fn parse_fixed_scalar_arrays(source: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    for line in source.lines() {
        for kw in ["uint ", "int ", "float ", "double "] {
            let mut rest = line;
            while let Some(pos) = rest.find(kw) {
                let before_ok = pos == 0
                    || !rest.as_bytes()[pos - 1].is_ascii_alphanumeric()
                        && rest.as_bytes()[pos - 1] != b'_';
                rest = &rest[pos + kw.len()..];
                if !before_ok {
                    continue;
                }
                let Some((decl, _)) = rest.split_once(';') else {
                    continue;
                };
                let Some((name, after_lb)) = decl.split_once('[') else {
                    continue;
                };
                let Some(len_str) = after_lb.strip_suffix(']') else {
                    continue;
                };
                let name = name.trim();
                if !name.is_empty()
                    && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    && let Ok(len) = len_str.trim().parse::<usize>()
                {
                    out.push((name.to_owned(), len));
                }
            }
        }
    }
    out
}

fn check_literal_writes(prog_name: &str, source: &str, arr_name: &str, decl_len: usize) {
    let needle = format!("{arr_name}[");
    for (line_no, line) in source.lines().enumerate() {
        let mut rest = line;
        while let Some(pos) = rest.find(&needle) {
            let before_ok = pos == 0
                || !rest.as_bytes()[pos - 1].is_ascii_alphanumeric()
                    && rest.as_bytes()[pos - 1] != b'_';
            rest = &rest[pos + needle.len()..];
            if !before_ok {
                continue;
            }
            let Some((idx_str, after_rb)) = rest.split_once(']') else {
                continue;
            };
            let after_trim = after_rb.trim_start();
            let is_write = (after_trim.starts_with('=') && !after_trim.starts_with("=="))
                || after_trim.starts_with("+=");
            if is_write && let Ok(idx) = idx_str.trim().parse::<usize>() {
                assert!(
                    idx < decl_len,
                    "corpus self-check failed for `{prog_name}` line {}: writes `{arr_name}[{idx}]` but declared `{arr_name}[{decl_len}]`",
                    line_no + 1
                );
            }
        }
    }
}

fn check_k_counter_writes(prog_name: &str, source: &str, arr_name: &str, decl_len: usize) {
    let needle = format!("{arr_name}[k++]");
    if !source.contains(&needle) {
        return;
    }
    // Sum static `arr[k++]` writes inside `main()`, multiplying by enclosing constant-bound
    // `for (int v = 0; v < M; v++)` loops (both single-line and braced multi-line loops).
    let mut in_main = false;
    let mut brace_depth: i32 = 0;
    let mut block_mults: Vec<(i32, usize)> = Vec::new();
    let mut total_k_writes: usize = 0;
    let mut k_reset_seen = false;

    for line in source.lines() {
        let trimmed = line.trim();
        if !in_main {
            if trimmed.starts_with("void main()") {
                in_main = true;
            }
            continue;
        }
        if (trimmed.contains("k = 0u;") || trimmed.contains("uint k = 0u;")) && total_k_writes > 0 {
            k_reset_seen = true;
        }
        let line_for_mult = extract_for_multipliers(trimmed);
        let opens = trimmed.bytes().filter(|&b| b == b'{').count() as i32;
        let closes = trimmed.bytes().filter(|&b| b == b'}').count() as i32;

        let active_block_mult: usize = block_mults.iter().map(|&(_, m)| m).product();
        let occ = trimmed.matches(&needle).count();
        if occ > 0 && !k_reset_seen {
            total_k_writes += occ * active_block_mult * line_for_mult;
        }

        if opens > 0 && line_for_mult > 1 && occ == 0 {
            block_mults.push((brace_depth + opens, line_for_mult));
        }
        brace_depth += opens - closes;
        block_mults.retain(|&(d, _)| brace_depth >= d);
        if brace_depth < 0 {
            break;
        }
    }

    assert!(
        total_k_writes <= decl_len,
        "corpus self-check failed for `{prog_name}`: `{arr_name}[k++]` writes {total_k_writes} elements but `{arr_name}` is declared with length {decl_len}"
    );
}

fn extract_for_multipliers(line: &str) -> usize {
    let mut mult = 1usize;
    let mut rest = line;
    while let Some(pos) = rest.find("for (") {
        rest = &rest[pos + 5..];
        let Some(end) = rest.find(')') else {
            break;
        };
        let hdr = &rest[..end];
        let parts: Vec<&str> = hdr.split(';').collect();
        if parts.len() == 3 {
            let init = parts[0].trim();
            let cond = parts[1].trim();
            let step = parts[2].trim();
            if init.ends_with("= 0")
                && step.ends_with("++")
                && let Some((_, bound_s)) = cond.split_once('<')
                && let Ok(bound) = bound_s.trim().parse::<usize>()
            {
                mult = mult.saturating_mul(bound);
            }
        }
        rest = &rest[end + 1..];
    }
    mult
}

fn write_stage_spv(
    module: &naga::Module,
    opts: BackendCheckOpts,
) -> Result<(Vec<u32>, Vec<u32>), String> {
    let info = validate_module(module, opts)?;
    let spv = match write_one_backend(BackendKind::Spv, module, &info, opts)? {
        BackendOutput::Spv(words) => words,
        BackendOutput::Text(_) => unreachable!(),
    };
    // Measure-only variant with naga writer safety checks off to attribute overhead vs lowering.
    let no_safety_opts = naga::back::spv::Options {
        lang_version: opts.spv_version,
        flags: naga::back::spv::WriterFlags::LABEL_VARYINGS
            | naga::back::spv::WriterFlags::FORCE_POINT_SIZE,
        capabilities: None,
        bounds_check_policies: naga::proc::BoundsCheckPolicies::default(),
        zero_initialize_workgroup_memory: naga::back::spv::ZeroInitializeWorkgroupMemoryMode::None,
        force_loop_bounding: false,
        ray_query_initialization_tracking: false,
        use_storage_input_output_16: false,
        fake_missing_bindings: true,
        binding_map: BTreeMap::default(),
        debug_info: None,
        task_dispatch_limits: None,
        mesh_shader_primitive_indices_clamp: false,
        trace_ray_argument_validation: false,
        emit_int_div_checks: false,
    };
    let ep = &module.entry_points[0];
    let spv_pipe = naga::back::spv::PipelineOptions {
        shader_stage: ep.stage,
        entry_point: ep.name.clone(),
    };
    let spv_no_safety = naga::back::spv::write_vec(module, &info, &no_safety_opts, Some(&spv_pipe))
        .unwrap_or_else(|_| spv.clone());
    Ok((spv, spv_no_safety))
}

fn compile_ours_compute(prog: &ExecProgram) -> Result<(Vec<u32>, Vec<u32>), String> {
    let env = Environment {
        capabilities: prog.capabilities,
        buffers: BufferPolicy {
            lower_buffer_bools: prog.lower_buffer_bools,
            ..BufferPolicy::default()
        },
        ..Default::default()
    };
    let limits = Limits::default();
    let stages = [StageSource {
        stage: StageKind::Compute,
        file: &prog.name,
        dir: "",
        source: &prog.source,
    }];
    let input = ProgramInput {
        stages: &stages,
        env: &env,
        includes: &NoIncludes,
        limits: &limits,
        allow_extra_resource: None,
    };
    let compiled = compile_program(&input).map_err(|e| format!("{e}"))?;
    let stage = compiled
        .stages
        .get(&StageKind::Compute)
        .ok_or_else(|| "compiled program missing compute stage".to_owned())?;
    let opts = BackendCheckOpts::with_capabilities(prog.capabilities);
    write_stage_spv(&stage.module, opts)
}

type RenderSpvPair = ((Vec<u32>, Vec<u32>), (Vec<u32>, Vec<u32>));

fn compile_ours_render(prog: &RenderExecProgram) -> Result<RenderSpvPair, String> {
    let limits = Limits::default();
    let vs_file = format!("{}.vert", prog.name);
    let fs_file = format!("{}.frag", prog.name);
    let stages = [
        StageSource {
            stage: StageKind::Vertex,
            file: &vs_file,
            dir: "",
            source: &prog.vert_source,
        },
        StageSource {
            stage: StageKind::Fragment,
            file: &fs_file,
            dir: "",
            source: &prog.frag_source,
        },
    ];
    let input = ProgramInput {
        stages: &stages,
        env: &prog.env,
        includes: &NoIncludes,
        limits: &limits,
        allow_extra_resource: None,
    };
    let compiled = compile_program(&input).map_err(|e| format!("{e}"))?;
    let opts = BackendCheckOpts::with_capabilities(prog.env.capabilities);
    let vs = compiled
        .stages
        .get(&StageKind::Vertex)
        .ok_or_else(|| "compiled program missing vertex stage".to_owned())?;
    let fs = compiled
        .stages
        .get(&StageKind::Fragment)
        .ok_or_else(|| "compiled program missing fragment stage".to_owned())?;
    let vs_spv = write_stage_spv(&vs.module, opts)?;
    let fs_spv = write_stage_spv(&fs.module, opts)?;
    Ok((vs_spv, fs_spv))
}

fn catch_compile<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_owned()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "non-string panic payload".to_owned()
            };
            Err(format!("panic during compile/write: {msg}"))
        }
    }
}

enum CompareOutcome {
    BitIdentical,
    BothNan,
    AllowedUlp,
    Mismatch,
}

fn compare_u32(ours: u32, glslang: u32, kind: SlotKind) -> CompareOutcome {
    if let SlotKind::SpecExpected { expected, .. } = kind {
        return if ours == expected {
            if ours == glslang {
                CompareOutcome::BitIdentical
            } else {
                CompareOutcome::AllowedUlp
            }
        } else {
            CompareOutcome::Mismatch
        };
    }
    if ours == glslang {
        return CompareOutcome::BitIdentical;
    }
    match kind {
        SlotKind::Bits => CompareOutcome::Mismatch,
        SlotKind::Float => {
            if f32::from_bits(ours).is_nan() && f32::from_bits(glslang).is_nan() {
                CompareOutcome::BothNan
            } else {
                CompareOutcome::Mismatch
            }
        }
        SlotKind::FloatAllowedUlp { max_ulp, .. } => {
            let a = f32::from_bits(ours);
            let b = f32::from_bits(glslang);
            if a.is_nan() && b.is_nan() {
                return CompareOutcome::BothNan;
            }
            if ulp_distance(ours, glslang) <= max_ulp {
                CompareOutcome::AllowedUlp
            } else {
                CompareOutcome::Mismatch
            }
        }
        SlotKind::SpecExpected { .. } => unreachable!("handled above"),
    }
}

fn ulp_distance(a: u32, b: u32) -> u32 {
    let ordered = |bits: u32| -> i64 {
        if bits & 0x8000_0000 != 0 {
            -((bits & 0x7fff_ffff) as i64)
        } else {
            bits as i64
        }
    };
    (ordered(a) - ordered(b))
        .unsigned_abs()
        .min(u32::MAX as u64) as u32
}

fn bytes_as_u32s(bytes: &[u8]) -> Vec<u32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&c| u32::from_le_bytes(c))
        .collect()
}

pub fn run_corpus(
    tools: &ExternalTools,
    compute_programs: &[ExecProgram],
    render_programs: &[RenderExecProgram],
    dump_dir: Option<&Path>,
) -> CorpusSummary {
    let gpu = GpuContext::new();
    let skip_opt = std::env::var("SUNRISE_GLSL_EXEC_SKIP_OPT")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let timing_runs = std::env::var("SUNRISE_GLSL_EXEC_TIMING_RUNS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .map_or(MIN_TIMING_RUNS, |n| n.max(MIN_TIMING_RUNS));
    if let Some(dir) = dump_dir {
        let _ = std::fs::create_dir_all(dir);
    }

    let mut by_category: BTreeMap<Category, CategoryStats> = BTreeMap::new();
    for cat in Category::ALL {
        by_category.insert(cat, CategoryStats::default());
    }
    let mut program_metrics = Vec::with_capacity(compute_programs.len() + render_programs.len());
    let mut findings = Vec::new();

    for prog in compute_programs {
        run_one_compute(
            &gpu,
            tools,
            prog,
            dump_dir,
            skip_opt,
            timing_runs,
            by_category.get_mut(&prog.category).unwrap(),
            &mut program_metrics,
            &mut findings,
        );
    }

    for prog in render_programs {
        run_one_render(
            &gpu,
            tools,
            prog,
            dump_dir,
            skip_opt,
            timing_runs,
            by_category.get_mut(&prog.category).unwrap(),
            &mut program_metrics,
            &mut findings,
        );
    }

    let summary = CorpusSummary {
        adapter_name: gpu.adapter_info.name,
        adapter_driver: format!(
            "{} {}",
            gpu.adapter_info.driver, gpu.adapter_info.driver_info
        ),
        has_spirv_opt: tools.spirv_opt.is_some() && !skip_opt,
        timing_runs,
        by_category,
        program_metrics,
        findings,
    };

    if let Some(dir) = dump_dir {
        let _ = std::fs::write(dir.join("summary.txt"), summary.format_report());
        let _ = std::fs::write(dir.join("metrics.tsv"), summary.format_tsv());
    }
    summary
}

#[allow(clippy::too_many_arguments)]
fn run_one_compute(
    gpu: &GpuContext,
    tools: &ExternalTools,
    prog: &ExecProgram,
    dump_dir: Option<&Path>,
    skip_opt: bool,
    timing_runs: usize,
    stats: &mut CategoryStats,
    program_metrics: &mut Vec<ProgramMetrics>,
    findings: &mut Vec<Finding>,
) {
    stats.programs += 1;
    if let Err(reason) = gpu.check_compute(
        &prog.bindings,
        prog.workgroups,
        prog.local_size,
        prog.requires_texture_atomic,
        prog.requires_f64,
    ) {
        findings.push(Finding {
            program: prog.name.clone(),
            category: prog.category,
            kind: FindingKind::AdapterBlocked { reason },
        });
        return;
    }

    let our_spv_res = catch_compile(|| compile_ours_compute(prog));
    let ref_spv_res = tools.compile_glslang(&prog.name, &prog.source);

    let (our_spv, our_spv_no_safety, ref_spv) = match (our_spv_res, ref_spv_res) {
        (Ok((o, o_ns)), Ok(r)) => (o, o_ns, r),
        (Err(our_err), Ok(r)) => {
            findings.push(Finding {
                program: prog.name.clone(),
                category: prog.category,
                kind: FindingKind::OurCompileFailed { our_err },
            });
            dump_failure_compute(dump_dir, tools, prog, None, Some(&r));
            return;
        }
        (Ok((o, _)), Err(glslang_err)) => {
            findings.push(Finding {
                program: prog.name.clone(),
                category: prog.category,
                kind: FindingKind::GlslangCompileFailed { glslang_err },
            });
            dump_failure_compute(dump_dir, tools, prog, Some(&o), None);
            return;
        }
        (Err(our_err), Err(glslang_err)) => {
            findings.push(Finding {
                program: prog.name.clone(),
                category: prog.category,
                kind: FindingKind::BothCompileFailed {
                    our_err,
                    glslang_err,
                },
            });
            dump_failure_compute(dump_dir, tools, prog, None, None);
            return;
        }
    };

    if let Err(err) = tools.validate_spirv(&format!("{}_ours", prog.name), &our_spv) {
        findings.push(Finding {
            program: prog.name.clone(),
            category: prog.category,
            kind: FindingKind::OurSpirvValFailed { err },
        });
        dump_failure_compute(dump_dir, tools, prog, Some(&our_spv), Some(&ref_spv));
        return;
    }
    if let Err(err) = tools.validate_spirv(&format!("{}_ref", prog.name), &ref_spv) {
        findings.push(Finding {
            program: prog.name.clone(),
            category: prog.category,
            kind: FindingKind::GlslangSpirvValFailed { err },
        });
        dump_failure_compute(dump_dir, tools, prog, Some(&our_spv), Some(&ref_spv));
        return;
    }

    let ours_raw = analyze_spirv(&our_spv);
    let ours_no_safety = analyze_spirv(&our_spv_no_safety);
    let ref_raw = analyze_spirv(&ref_spv);
    let (ours_opt, ref_opt) = if skip_opt {
        (None, None)
    } else {
        (
            tools
                .optimize_spirv(&format!("{}_ours", prog.name), &our_spv)
                .ok()
                .flatten()
                .map(|w| analyze_spirv(&w)),
            tools
                .optimize_spirv(&format!("{}_ref", prog.name), &ref_spv)
                .ok()
                .flatten()
                .map(|w| analyze_spirv(&w)),
        )
    };

    let our_run = match gpu.run_compute(
        &format!("{}_ours", prog.name),
        &our_spv,
        &prog.bindings,
        prog.workgroups,
        prog.local_size,
        timing_runs,
    ) {
        Ok(r) => r,
        Err(err) => {
            findings.push(Finding {
                program: prog.name.clone(),
                category: prog.category,
                kind: FindingKind::RuntimeError { side: "ours", err },
            });
            return;
        }
    };
    let ref_run = match gpu.run_compute(
        &format!("{}_ref", prog.name),
        &ref_spv,
        &prog.bindings,
        prog.workgroups,
        prog.local_size,
        timing_runs,
    ) {
        Ok(r) => r,
        Err(err) => {
            findings.push(Finding {
                program: prog.name.clone(),
                category: prog.category,
                kind: FindingKind::RuntimeError {
                    side: "glslang",
                    err,
                },
            });
            return;
        }
    };

    dump_readback(dump_dir, &prog.name, &prog.output_slots, &our_run, &ref_run);
    stats.programs_executed += 1;
    stats.ours_raw.add_assign(ours_raw);
    stats.ours_no_safety.add_assign(ours_no_safety);
    stats.ref_raw.add_assign(ref_raw);
    if let (Some(oo), Some(ro)) = (ours_opt, ref_opt) {
        stats.ours_opt.add_assign(oo);
        stats.ref_opt.add_assign(ro);
        stats.has_opt = true;
    }
    stats.has_ref_timing = true;
    stats.ours_gpu += our_run.exec_time;
    stats.ref_gpu += ref_run.exec_time;

    let mut prog_comparisons = 0usize;
    let mut prog_bit_identical = 0usize;
    let mut prog_both_nan = 0usize;
    let mut prog_allowed_ulp = 0usize;
    let mut prog_mismatches: Vec<(u32, usize, String, SlotKind, u32, u32)> = Vec::new();

    for (&binding, our_bytes) in &our_run.buffers {
        let ref_bytes = &ref_run.buffers[&binding];
        assert_eq!(our_bytes.len(), ref_bytes.len());
        let our_words = bytes_as_u32s(our_bytes);
        let ref_words = bytes_as_u32s(ref_bytes);
        let descs = prog.output_slots.get(&binding);
        for (slot, (&ow, &rw)) in our_words.iter().zip(ref_words.iter()).enumerate() {
            let (label, kind) = descs
                .and_then(|v| v.get(slot))
                .map(|d| (d.label.as_str(), d.kind))
                .unwrap_or(("word", SlotKind::Bits));
            prog_comparisons += 1;
            match compare_u32(ow, rw, kind) {
                CompareOutcome::BitIdentical => prog_bit_identical += 1,
                CompareOutcome::BothNan => prog_both_nan += 1,
                CompareOutcome::AllowedUlp => prog_allowed_ulp += 1,
                CompareOutcome::Mismatch => {
                    prog_mismatches.push((binding, slot, label.to_owned(), kind, ow, rw));
                }
            }
        }
    }

    let mut had_const_mismatch = false;
    for pair in &prog.const_runtime_pairs {
        let our_words = bytes_as_u32s(&our_run.buffers[&pair.binding]);
        let ref_words = bytes_as_u32s(&ref_run.buffers[&pair.binding]);
        let oc = our_words[pair.const_slot];
        let or_ = our_words[pair.runtime_slot];
        let rc = ref_words[pair.const_slot];
        let rr = ref_words[pair.runtime_slot];
        let ok_or = !matches!(compare_u32(oc, or_, pair.kind), CompareOutcome::Mismatch);
        let ok_rr = !matches!(compare_u32(oc, rr, pair.kind), CompareOutcome::Mismatch);
        if !ok_or || !ok_rr {
            had_const_mismatch = true;
            findings.push(Finding {
                program: prog.name.clone(),
                category: prog.category,
                kind: FindingKind::ConstVsRuntimeMismatch {
                    label: pair.label.clone(),
                    ours_const: oc,
                    ours_runtime: or_,
                    glslang_const: rc,
                    glslang_runtime: rr,
                },
            });
        }
    }

    stats.comparisons += prog_comparisons;
    stats.bit_identical += prog_bit_identical;
    stats.both_nan += prog_both_nan;
    stats.allowed_ulp += prog_allowed_ulp;
    stats.mismatches += prog_mismatches.len();

    if !prog_mismatches.is_empty() {
        let total = prog_mismatches.len();
        for (binding, slot, label, kind, ours, glslang) in prog_mismatches.into_iter().take(12) {
            findings.push(Finding {
                program: prog.name.clone(),
                category: prog.category,
                kind: FindingKind::BitMismatch {
                    binding,
                    slot,
                    label,
                    kind,
                    ours,
                    glslang,
                    total_mismatches_in_program: total,
                },
            });
        }
        dump_failure_compute(dump_dir, tools, prog, Some(&our_spv), Some(&ref_spv));
    } else if had_const_mismatch {
        dump_failure_compute(dump_dir, tools, prog, Some(&our_spv), Some(&ref_spv));
    }

    if let Some(dir) = dump_dir {
        let metrics_dir = dir.join("spv");
        let _ = std::fs::create_dir_all(&metrics_dir);
        let _ = std::fs::write(
            metrics_dir.join(format!("{}_ours.spv", prog.name)),
            words_to_bytes(&our_spv),
        );
        let _ = std::fs::write(
            metrics_dir.join(format!("{}_ref.spv", prog.name)),
            words_to_bytes(&ref_spv),
        );
        let _ = std::fs::write(
            metrics_dir.join(format!("{}.comp", prog.name)),
            &prog.source,
        );
    }

    program_metrics.push(ProgramMetrics {
        name: prog.name.clone(),
        category: prog.category,
        ours_raw,
        ours_no_safety,
        ref_raw,
        ours_opt,
        ref_opt,
        ours_gpu: our_run.exec_time,
        ref_gpu: ref_run.exec_time,
        has_ref_metrics: true,
        comparisons: prog_comparisons,
        bit_identical: prog_bit_identical,
        both_nan: prog_both_nan,
        allowed_ulp: prog_allowed_ulp,
    });
}

#[allow(clippy::too_many_arguments)]
fn run_one_render(
    gpu: &GpuContext,
    tools: &ExternalTools,
    prog: &RenderExecProgram,
    dump_dir: Option<&Path>,
    skip_opt: bool,
    timing_runs: usize,
    stats: &mut CategoryStats,
    program_metrics: &mut Vec<ProgramMetrics>,
    findings: &mut Vec<Finding>,
) {
    stats.programs += 1;
    if let Err(reason) = gpu.check_render(&prog.render) {
        findings.push(Finding {
            program: prog.name.clone(),
            category: prog.category,
            kind: FindingKind::AdapterBlocked { reason },
        });
        return;
    }

    let our_res = catch_compile(|| compile_ours_render(prog));
    let defines: Vec<&str> = prog.glslang_defines.iter().map(String::as_str).collect();
    let ref_res: Result<(Vec<u32>, Vec<u32>), String> = (|| {
        let rv = tools.compile_glslang_stage(
            &format!("{}_vs", prog.name),
            StageKind::Vertex,
            &prog.vert_source,
            &defines,
        )?;
        let rf = tools.compile_glslang_stage(
            &format!("{}_fs", prog.name),
            StageKind::Fragment,
            &prog.frag_source,
            &defines,
        )?;
        Ok((rv, rf))
    })();

    let ((our_vs, our_vs_ns), (our_fs, our_fs_ns), (ref_vs, ref_fs)) = match (our_res, ref_res) {
        (Ok((vs, fs)), Ok(r)) => (vs, fs, r),
        (Err(our_err), Ok((rv, rf))) => {
            findings.push(Finding {
                program: prog.name.clone(),
                category: prog.category,
                kind: FindingKind::OurCompileFailed { our_err },
            });
            dump_failure_render(dump_dir, tools, prog, None, Some((&rv, &rf)));
            return;
        }
        (Ok(((ov, _), (of, _))), Err(glslang_err)) => {
            findings.push(Finding {
                program: prog.name.clone(),
                category: prog.category,
                kind: FindingKind::GlslangCompileFailed { glslang_err },
            });
            dump_failure_render(dump_dir, tools, prog, Some((&ov, &of)), None);
            return;
        }
        (Err(our_err), Err(glslang_err)) => {
            findings.push(Finding {
                program: prog.name.clone(),
                category: prog.category,
                kind: FindingKind::BothCompileFailed {
                    our_err,
                    glslang_err,
                },
            });
            dump_failure_render(dump_dir, tools, prog, None, None);
            return;
        }
    };

    for (tag, words, is_ours) in [
        ("ours_vs", &our_vs, true),
        ("ours_fs", &our_fs, true),
        ("ref_vs", &ref_vs, false),
        ("ref_fs", &ref_fs, false),
    ] {
        if let Err(err) = tools.validate_spirv(&format!("{}_{tag}", prog.name), words) {
            findings.push(Finding {
                program: prog.name.clone(),
                category: prog.category,
                kind: if is_ours {
                    FindingKind::OurSpirvValFailed { err }
                } else {
                    FindingKind::GlslangSpirvValFailed { err }
                },
            });
            dump_failure_render(
                dump_dir,
                tools,
                prog,
                Some((&our_vs, &our_fs)),
                Some((&ref_vs, &ref_fs)),
            );
            return;
        }
    }

    let mut ours_raw = analyze_spirv(&our_vs);
    ours_raw.add_assign(analyze_spirv(&our_fs));
    let mut ours_no_safety = analyze_spirv(&our_vs_ns);
    ours_no_safety.add_assign(analyze_spirv(&our_fs_ns));
    let mut ref_raw = analyze_spirv(&ref_vs);
    ref_raw.add_assign(analyze_spirv(&ref_fs));

    let (ours_opt, ref_opt) = if skip_opt {
        (None, None)
    } else {
        let opt_pair = |tag: &str, a: &[u32], b: &[u32]| -> Option<SpirvMetrics> {
            let ma = tools
                .optimize_spirv(&format!("{}_{tag}_vs", prog.name), a)
                .ok()
                .flatten()
                .map(|w| analyze_spirv(&w))?;
            let mb = tools
                .optimize_spirv(&format!("{}_{tag}_fs", prog.name), b)
                .ok()
                .flatten()
                .map(|w| analyze_spirv(&w))?;
            let mut sum = ma;
            sum.add_assign(mb);
            Some(sum)
        };
        (
            opt_pair("ours", &our_vs, &our_fs),
            opt_pair("ref", &ref_vs, &ref_fs),
        )
    };

    let our_run = match gpu.run_render(
        &format!("{}_ours", prog.name),
        &our_vs,
        &our_fs,
        &prog.render,
        timing_runs,
    ) {
        Ok(r) => r,
        Err(err) => {
            findings.push(Finding {
                program: prog.name.clone(),
                category: prog.category,
                kind: FindingKind::RuntimeError { side: "ours", err },
            });
            return;
        }
    };
    let ref_run = match gpu.run_render(
        &format!("{}_ref", prog.name),
        &ref_vs,
        &ref_fs,
        &prog.render,
        timing_runs,
    ) {
        Ok(r) => r,
        Err(err) => {
            findings.push(Finding {
                program: prog.name.clone(),
                category: prog.category,
                kind: FindingKind::RuntimeError {
                    side: "glslang",
                    err,
                },
            });
            return;
        }
    };

    dump_readback(dump_dir, &prog.name, &prog.output_slots, &our_run, &ref_run);
    stats.programs_executed += 1;
    stats.ours_raw.add_assign(ours_raw);
    stats.ours_no_safety.add_assign(ours_no_safety);
    stats.ref_raw.add_assign(ref_raw);
    if let (Some(oo), Some(ro)) = (ours_opt, ref_opt) {
        stats.ours_opt.add_assign(oo);
        stats.ref_opt.add_assign(ro);
        stats.has_opt = true;
    }
    stats.has_ref_timing = true;
    stats.ours_gpu += our_run.exec_time;
    stats.ref_gpu += ref_run.exec_time;

    let mut prog_comparisons = 0usize;
    let mut prog_bit_identical = 0usize;
    let mut prog_both_nan = 0usize;
    let mut prog_allowed_ulp = 0usize;
    let mut prog_mismatches: Vec<(u32, usize, String, SlotKind, u32, u32)> = Vec::new();

    for (&att, our_bytes) in &our_run.buffers {
        let ref_bytes = &ref_run.buffers[&att];
        assert_eq!(our_bytes.len(), ref_bytes.len());
        let our_words = bytes_as_u32s(our_bytes);
        let ref_words = bytes_as_u32s(ref_bytes);
        let descs = prog.output_slots.get(&att);
        for (slot, (&ow, &rw)) in our_words.iter().zip(ref_words.iter()).enumerate() {
            let (label, kind) = descs
                .and_then(|v| v.get(slot))
                .map(|d| (d.label.as_str(), d.kind))
                .unwrap_or(("pixel", SlotKind::Bits));
            prog_comparisons += 1;
            let outcome = match kind {
                SlotKind::SpecExpected { expected, .. } if ow != expected || rw != expected => {
                    CompareOutcome::Mismatch
                }
                _ => compare_u32(ow, rw, kind),
            };
            match outcome {
                CompareOutcome::BitIdentical => prog_bit_identical += 1,
                CompareOutcome::BothNan => prog_both_nan += 1,
                CompareOutcome::AllowedUlp => prog_allowed_ulp += 1,
                CompareOutcome::Mismatch => {
                    prog_mismatches.push((att, slot, label.to_owned(), kind, ow, rw));
                }
            }
        }
    }

    stats.comparisons += prog_comparisons;
    stats.bit_identical += prog_bit_identical;
    stats.both_nan += prog_both_nan;
    stats.allowed_ulp += prog_allowed_ulp;
    stats.mismatches += prog_mismatches.len();

    if !prog_mismatches.is_empty() {
        let total = prog_mismatches.len();
        for (binding, slot, label, kind, ours, glslang) in prog_mismatches.into_iter().take(12) {
            findings.push(Finding {
                program: prog.name.clone(),
                category: prog.category,
                kind: FindingKind::BitMismatch {
                    binding,
                    slot,
                    label,
                    kind,
                    ours,
                    glslang,
                    total_mismatches_in_program: total,
                },
            });
        }
        dump_failure_render(
            dump_dir,
            tools,
            prog,
            Some((&our_vs, &our_fs)),
            Some((&ref_vs, &ref_fs)),
        );
    }

    if let Some(dir) = dump_dir {
        let metrics_dir = dir.join("spv");
        let _ = std::fs::create_dir_all(&metrics_dir);
        let _ = std::fs::write(
            metrics_dir.join(format!("{}_ours.vert.spv", prog.name)),
            words_to_bytes(&our_vs),
        );
        let _ = std::fs::write(
            metrics_dir.join(format!("{}_ours.frag.spv", prog.name)),
            words_to_bytes(&our_fs),
        );
        let _ = std::fs::write(
            metrics_dir.join(format!("{}_ref.vert.spv", prog.name)),
            words_to_bytes(&ref_vs),
        );
        let _ = std::fs::write(
            metrics_dir.join(format!("{}_ref.frag.spv", prog.name)),
            words_to_bytes(&ref_fs),
        );
    }

    program_metrics.push(ProgramMetrics {
        name: prog.name.clone(),
        category: prog.category,
        ours_raw,
        ours_no_safety,
        ref_raw,
        ours_opt,
        ref_opt,
        ours_gpu: our_run.exec_time,
        ref_gpu: ref_run.exec_time,
        has_ref_metrics: true,
        comparisons: prog_comparisons,
        bit_identical: prog_bit_identical,
        both_nan: prog_both_nan,
        allowed_ulp: prog_allowed_ulp,
    });
}

fn dump_readback(
    dump_dir: Option<&Path>,
    name: &str,
    slots: &BTreeMap<u32, Vec<SlotDesc>>,
    ours: &RunResult,
    reference: &RunResult,
) {
    let Some(dir) = dump_dir else { return };
    let dir = dir.join("readback");
    std::fs::create_dir_all(&dir).expect("create readback dump directory");
    let mut output = String::from("binding\tslot\tlabel\tkind\tours\tref\n");
    for (&binding, bytes) in &ours.buffers {
        let ours = bytes_as_u32s(bytes);
        let reference = bytes_as_u32s(&reference.buffers[&binding]);
        for (slot, (ours, reference)) in ours.into_iter().zip(reference).enumerate() {
            let desc = slots.get(&binding).and_then(|descs| descs.get(slot));
            let (label, kind) = desc.map_or(("word", SlotKind::Bits), |desc| {
                (desc.label.as_str(), desc.kind)
            });
            let _ = writeln!(
                output,
                "{binding}\t{slot}\t{label}\t{kind:?}\t{ours:08x}\t{reference:08x}"
            );
        }
    }
    std::fs::write(dir.join(format!("{name}.tsv")), output).expect("write readback dump");
}

fn words_to_bytes(words: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(words.len() * 4);
    for &w in words {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out
}

fn dump_failure_compute(
    dump_dir: Option<&Path>,
    tools: &ExternalTools,
    prog: &ExecProgram,
    our_spv: Option<&[u32]>,
    ref_spv: Option<&[u32]>,
) {
    let Some(dir) = dump_dir else {
        return;
    };
    let fail_dir = dir.join("failures").join(&prog.name);
    let _ = std::fs::create_dir_all(&fail_dir);
    let _ = std::fs::write(fail_dir.join("shader.comp"), &prog.source);
    if let Some(w) = our_spv {
        let dis = tools.disassemble_spirv(&format!("{}_ours", prog.name), w);
        let _ = std::fs::write(fail_dir.join("ours.spvasm"), dis);
    }
    if let Some(w) = ref_spv {
        let dis = tools.disassemble_spirv(&format!("{}_ref", prog.name), w);
        let _ = std::fs::write(fail_dir.join("ref.spvasm"), dis);
    }
}

fn dump_failure_render(
    dump_dir: Option<&Path>,
    tools: &ExternalTools,
    prog: &RenderExecProgram,
    ours: Option<(&[u32], &[u32])>,
    refs: Option<(&[u32], &[u32])>,
) {
    let Some(dir) = dump_dir else {
        return;
    };
    let fail_dir = dir.join("failures").join(&prog.name);
    let _ = std::fs::create_dir_all(&fail_dir);
    let _ = std::fs::write(fail_dir.join("shader.vert"), &prog.vert_source);
    let _ = std::fs::write(fail_dir.join("shader.frag"), &prog.frag_source);
    if let Some((vs, fs)) = ours {
        let _ = std::fs::write(
            fail_dir.join("ours.vert.spvasm"),
            tools.disassemble_spirv(&format!("{}_ours_vs", prog.name), vs),
        );
        let _ = std::fs::write(
            fail_dir.join("ours.frag.spvasm"),
            tools.disassemble_spirv(&format!("{}_ours_fs", prog.name), fs),
        );
    }
    if let Some((vs, fs)) = refs {
        let _ = std::fs::write(
            fail_dir.join("ref.vert.spvasm"),
            tools.disassemble_spirv(&format!("{}_ref_vs", prog.name), vs),
        );
        let _ = std::fs::write(
            fail_dir.join("ref.frag.spvasm"),
            tools.disassemble_spirv(&format!("{}_ref_fs", prog.name), fs),
        );
    }
}

fn ratio(a: u64, b: u64) -> String {
    if b == 0 {
        if a == 0 {
            "1.00x".to_owned()
        } else {
            format!("{a}/0")
        }
    } else {
        format!("{:.2}x", a as f64 / b as f64)
    }
}

impl CorpusSummary {
    pub fn print_stdout(&self) {
        print!("{}", self.format_report());
    }

    pub fn format_tsv(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(
            s,
            "program\tcategory\tcmps\tbit_eq\tnan\tulp\tours_gpu_us\tref_gpu_us\t\
             o_words\to_funcs\to_einst\to_tinst\to_loc\to_ld\to_st\to_call\to_br\t\
             ns_words\tns_funcs\tns_einst\tns_tinst\tns_loc\tns_ld\tns_st\tns_call\tns_br\t\
             r_words\tr_funcs\tr_einst\tr_tinst\tr_loc\tr_ld\tr_st\tr_call\tr_br\t\
             oo_words\too_funcs\too_einst\too_tinst\too_loc\too_ld\too_st\too_call\too_br\t\
             ro_words\tro_funcs\tro_einst\tro_tinst\tro_loc\tro_ld\tro_st\tro_call\tro_br"
        );
        for pm in &self.program_metrics {
            let oo = pm.ours_opt.unwrap_or_default();
            let ro = pm.ref_opt.unwrap_or_default();
            let _ = writeln!(
                s,
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t\
                 {}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t\
                 {}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t\
                 {}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t\
                 {}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t\
                 {}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                pm.name,
                pm.category.label(),
                pm.comparisons,
                pm.bit_identical,
                pm.both_nan,
                pm.allowed_ulp,
                pm.ours_gpu.as_micros(),
                pm.ref_gpu.as_micros(),
                pm.ours_raw.words,
                pm.ours_raw.functions,
                pm.ours_raw.entry_insts,
                pm.ours_raw.total_insts,
                pm.ours_raw.locals,
                pm.ours_raw.loads,
                pm.ours_raw.stores,
                pm.ours_raw.calls,
                pm.ours_raw.branches,
                pm.ours_no_safety.words,
                pm.ours_no_safety.functions,
                pm.ours_no_safety.entry_insts,
                pm.ours_no_safety.total_insts,
                pm.ours_no_safety.locals,
                pm.ours_no_safety.loads,
                pm.ours_no_safety.stores,
                pm.ours_no_safety.calls,
                pm.ours_no_safety.branches,
                pm.ref_raw.words,
                pm.ref_raw.functions,
                pm.ref_raw.entry_insts,
                pm.ref_raw.total_insts,
                pm.ref_raw.locals,
                pm.ref_raw.loads,
                pm.ref_raw.stores,
                pm.ref_raw.calls,
                pm.ref_raw.branches,
                oo.words,
                oo.functions,
                oo.entry_insts,
                oo.total_insts,
                oo.locals,
                oo.loads,
                oo.stores,
                oo.calls,
                oo.branches,
                ro.words,
                ro.functions,
                ro.entry_insts,
                ro.total_insts,
                ro.locals,
                ro.loads,
                ro.stores,
                ro.calls,
                ro.branches,
            );
        }
        s
    }

    pub fn format_summary_table(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(
            s,
            "EXEC_SUMMARY {:<22} {:>8} {:>8} {:>11} {:>9} {:>7} {:>10} {:>7}",
            "category",
            "programs",
            "executed",
            "comparisons",
            "identical",
            "allowed",
            "mismatches",
            "blocked"
        );
        let mut tot_progs = 0usize;
        let mut tot_exec = 0usize;
        let mut tot_cmps = 0usize;
        let mut tot_ident = 0usize;
        let mut tot_allow = 0usize;
        let mut tot_miss = 0usize;
        let mut tot_blk = 0usize;
        for (&cat, st) in &self.by_category {
            let blocked = st.programs.saturating_sub(st.programs_executed);
            let allowed = st.allowed_ulp + st.both_nan;
            let _ = writeln!(
                s,
                "EXEC_SUMMARY {:<22} {:>8} {:>8} {:>11} {:>9} {:>7} {:>10} {:>7}",
                cat.label(),
                st.programs,
                st.programs_executed,
                st.comparisons,
                st.bit_identical,
                allowed,
                st.mismatches,
                blocked
            );
            tot_progs += st.programs;
            tot_exec += st.programs_executed;
            tot_cmps += st.comparisons;
            tot_ident += st.bit_identical;
            tot_allow += allowed;
            tot_miss += st.mismatches;
            tot_blk += blocked;
        }
        let _ = writeln!(
            s,
            "EXEC_SUMMARY {:<22} {:>8} {:>8} {:>11} {:>9} {:>7} {:>10} {:>7}",
            "TOTAL", tot_progs, tot_exec, tot_cmps, tot_ident, tot_allow, tot_miss, tot_blk
        );
        s
    }

    pub fn format_timing_table(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(
            s,
            "=== GPU Timing (median of {} runs/program, rough signal only) ===",
            self.timing_runs
        );
        let _ = writeln!(
            s,
            "EXEC_TIMING {:<22} {:>8} {:>11} {:>11} {:>8} {:>11}",
            "category", "executed", "ours_med_ms", "ref_med_ms", "ratio", "delta_ms"
        );
        let mut tot_exec = 0usize;
        let mut tot_ours = Duration::ZERO;
        let mut tot_ref = Duration::ZERO;
        for (&cat, st) in &self.by_category {
            if !st.has_ref_timing {
                continue;
            }
            let o_ms = st.ours_gpu.as_secs_f64() * 1e3;
            let r_ms = st.ref_gpu.as_secs_f64() * 1e3;
            let r = if r_ms == 0.0 { 0.0 } else { o_ms / r_ms };
            let _ = writeln!(
                s,
                "EXEC_TIMING {:<22} {:>8} {:>11.3} {:>11.3} {:>7.2}x {:>+11.3}",
                cat.label(),
                st.programs_executed,
                o_ms,
                r_ms,
                r,
                o_ms - r_ms
            );
            tot_exec += st.programs_executed;
            tot_ours += st.ours_gpu;
            tot_ref += st.ref_gpu;
        }
        let to_ms = tot_ours.as_secs_f64() * 1e3;
        let tr_ms = tot_ref.as_secs_f64() * 1e3;
        let tr = if tr_ms == 0.0 { 0.0 } else { to_ms / tr_ms };
        let _ = writeln!(
            s,
            "EXEC_TIMING {:<22} {:>8} {:>11.3} {:>11.3} {:>7.2}x {:>+11.3}",
            "TOTAL",
            tot_exec,
            to_ms,
            tr_ms,
            tr,
            to_ms - tr_ms
        );
        s
    }

    pub fn format_report(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(
            s,
            "=== GLSL Differential Execution (adapter: {} | {} | spirv-opt={} | timing_runs={}) ===",
            self.adapter_name, self.adapter_driver, self.has_spirv_opt, self.timing_runs
        );
        let _ = writeln!(
            s,
            "EXEC_ADAPTER name={:?} driver={:?}",
            self.adapter_name, self.adapter_driver
        );
        s.push_str(&self.format_summary_table());
        let _ = writeln!(s);
        s.push_str(&self.format_timing_table());

        let mut tot = CategoryStats::default();
        for st in self.by_category.values() {
            tot.programs += st.programs;
            tot.programs_executed += st.programs_executed;
            tot.comparisons += st.comparisons;
            tot.bit_identical += st.bit_identical;
            tot.both_nan += st.both_nan;
            tot.allowed_ulp += st.allowed_ulp;
            tot.mismatches += st.mismatches;
            tot.ours_raw.add_assign(st.ours_raw);
            tot.ours_no_safety.add_assign(st.ours_no_safety);
            tot.ref_raw.add_assign(st.ref_raw);
            tot.ours_opt.add_assign(st.ours_opt);
            tot.ref_opt.add_assign(st.ref_opt);
            tot.has_opt |= st.has_opt;
            tot.ours_gpu += st.ours_gpu;
            tot.ref_gpu += st.ref_gpu;
        }

        // Top 15 programs dominating the timing delta (ours_med - ref_med).
        let mut by_delta: Vec<&ProgramMetrics> = self
            .program_metrics
            .iter()
            .filter(|pm| pm.has_ref_metrics)
            .collect();
        by_delta.sort_by(|a, b| {
            let da = a.ours_gpu.as_secs_f64() - a.ref_gpu.as_secs_f64();
            let db = b.ours_gpu.as_secs_f64() - b.ref_gpu.as_secs_f64();
            db.abs()
                .partial_cmp(&da.abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let _ = writeln!(
            s,
            "\n=== Top 15 Programs by GPU Timing Delta (|ours - ref| median of {} runs) ===",
            self.timing_runs
        );
        let _ = writeln!(
            s,
            "{:<36} {:<20} {:>9} {:>9} {:>8} {:>9} {:>7} {:>7}",
            "program", "cat", "ours_ms", "ref_ms", "ratio", "delta_ms", "w_ratio", "calls"
        );
        for pm in by_delta.iter().take(15) {
            let om = pm.ours_gpu.as_secs_f64() * 1e3;
            let rm = pm.ref_gpu.as_secs_f64() * 1e3;
            let r = if rm == 0.0 { 0.0 } else { om / rm };
            let _ = writeln!(
                s,
                "{:<36} {:<20} {:>9.3} {:>9.3} {:>7.2}x {:>+9.3} {:>7} {:>3}/{:<3}",
                pm.name,
                pm.category.label(),
                om,
                rm,
                r,
                om - rm,
                ratio(pm.ours_raw.words, pm.ref_raw.words),
                pm.ours_raw.calls,
                pm.ref_raw.calls
            );
        }

        let _ = writeln!(s, "\n=== SPIR-V Raw Metrics Ratios (ours / glslang -V) ===");
        let _ = writeln!(
            s,
            "{:<22} {:>7} {:>7} {:>8} {:>8} {:>7} {:>7} {:>7} {:>7} {:>7}",
            "category",
            "words",
            "funcs",
            "e_inst",
            "t_inst",
            "locals",
            "loads",
            "stores",
            "calls",
            "branch"
        );
        for (&cat, st) in &self.by_category {
            if st.programs_executed == 0 {
                continue;
            }
            let _ = writeln!(
                s,
                "{:<22} {:>7} {:>7} {:>8} {:>8} {:>7} {:>7} {:>7} {:>7} {:>7}",
                cat.label(),
                ratio(st.ours_raw.words, st.ref_raw.words),
                ratio(st.ours_raw.functions, st.ref_raw.functions),
                ratio(st.ours_raw.entry_insts, st.ref_raw.entry_insts),
                ratio(st.ours_raw.total_insts, st.ref_raw.total_insts),
                ratio(st.ours_raw.locals, st.ref_raw.locals),
                ratio(st.ours_raw.loads, st.ref_raw.loads),
                ratio(st.ours_raw.stores, st.ref_raw.stores),
                ratio(st.ours_raw.calls, st.ref_raw.calls),
                ratio(st.ours_raw.branches, st.ref_raw.branches),
            );
        }
        let _ = writeln!(
            s,
            "{:<22} {:>7} {:>7} {:>8} {:>8} {:>7} {:>7} {:>7} {:>7} {:>7}",
            "TOTAL",
            ratio(tot.ours_raw.words, tot.ref_raw.words),
            ratio(tot.ours_raw.functions, tot.ref_raw.functions),
            ratio(tot.ours_raw.entry_insts, tot.ref_raw.entry_insts),
            ratio(tot.ours_raw.total_insts, tot.ref_raw.total_insts),
            ratio(tot.ours_raw.locals, tot.ref_raw.locals),
            ratio(tot.ours_raw.loads, tot.ref_raw.loads),
            ratio(tot.ours_raw.stores, tot.ref_raw.stores),
            ratio(tot.ours_raw.calls, tot.ref_raw.calls),
            ratio(tot.ours_raw.branches, tot.ref_raw.branches),
        );

        if tot.has_opt {
            let _ = writeln!(
                s,
                "\n=== SPIR-V No-Safety-Checks Ratios (ours_no_safety / glslang -V) ==="
            );
            let _ = writeln!(
                s,
                "{:<22} {:>7} {:>7} {:>8} {:>8} {:>7} {:>7} {:>7} {:>7} {:>7}",
                "category",
                "words",
                "funcs",
                "e_inst",
                "t_inst",
                "locals",
                "loads",
                "stores",
                "calls",
                "branch"
            );
            for (&cat, st) in &self.by_category {
                if st.programs_executed == 0 {
                    continue;
                }
                let _ = writeln!(
                    s,
                    "{:<22} {:>7} {:>7} {:>8} {:>8} {:>7} {:>7} {:>7} {:>7} {:>7}",
                    cat.label(),
                    ratio(st.ours_no_safety.words, st.ref_raw.words),
                    ratio(st.ours_no_safety.functions, st.ref_raw.functions),
                    ratio(st.ours_no_safety.entry_insts, st.ref_raw.entry_insts),
                    ratio(st.ours_no_safety.total_insts, st.ref_raw.total_insts),
                    ratio(st.ours_no_safety.locals, st.ref_raw.locals),
                    ratio(st.ours_no_safety.loads, st.ref_raw.loads),
                    ratio(st.ours_no_safety.stores, st.ref_raw.stores),
                    ratio(st.ours_no_safety.calls, st.ref_raw.calls),
                    ratio(st.ours_no_safety.branches, st.ref_raw.branches),
                );
            }
            let _ = writeln!(
                s,
                "{:<22} {:>7} {:>7} {:>8} {:>8} {:>7} {:>7} {:>7} {:>7} {:>7}",
                "TOTAL",
                ratio(tot.ours_no_safety.words, tot.ref_raw.words),
                ratio(tot.ours_no_safety.functions, tot.ref_raw.functions),
                ratio(tot.ours_no_safety.entry_insts, tot.ref_raw.entry_insts),
                ratio(tot.ours_no_safety.total_insts, tot.ref_raw.total_insts),
                ratio(tot.ours_no_safety.locals, tot.ref_raw.locals),
                ratio(tot.ours_no_safety.loads, tot.ref_raw.loads),
                ratio(tot.ours_no_safety.stores, tot.ref_raw.stores),
                ratio(tot.ours_no_safety.calls, tot.ref_raw.calls),
                ratio(tot.ours_no_safety.branches, tot.ref_raw.branches),
            );
            let _ = writeln!(
                s,
                "\n=== SPIR-V Post-spirv-opt -O Metrics Ratios (ours / glslang) ==="
            );
            let _ = writeln!(
                s,
                "{:<22} {:>7} {:>7} {:>8} {:>8} {:>7} {:>7} {:>7} {:>7} {:>7}",
                "category",
                "words",
                "funcs",
                "e_inst",
                "t_inst",
                "locals",
                "loads",
                "stores",
                "calls",
                "branch"
            );
            for (&cat, st) in &self.by_category {
                if !st.has_opt {
                    continue;
                }
                let _ = writeln!(
                    s,
                    "{:<22} {:>7} {:>7} {:>8} {:>8} {:>7} {:>7} {:>7} {:>7} {:>7}",
                    cat.label(),
                    ratio(st.ours_opt.words, st.ref_opt.words),
                    ratio(st.ours_opt.functions, st.ref_opt.functions),
                    ratio(st.ours_opt.entry_insts, st.ref_opt.entry_insts),
                    ratio(st.ours_opt.total_insts, st.ref_opt.total_insts),
                    ratio(st.ours_opt.locals, st.ref_opt.locals),
                    ratio(st.ours_opt.loads, st.ref_opt.loads),
                    ratio(st.ours_opt.stores, st.ref_opt.stores),
                    ratio(st.ours_opt.calls, st.ref_opt.calls),
                    ratio(st.ours_opt.branches, st.ref_opt.branches),
                );
            }
            let _ = writeln!(
                s,
                "{:<22} {:>7} {:>7} {:>8} {:>8} {:>7} {:>7} {:>7} {:>7} {:>7}",
                "TOTAL",
                ratio(tot.ours_opt.words, tot.ref_opt.words),
                ratio(tot.ours_opt.functions, tot.ref_opt.functions),
                ratio(tot.ours_opt.entry_insts, tot.ref_opt.entry_insts),
                ratio(tot.ours_opt.total_insts, tot.ref_opt.total_insts),
                ratio(tot.ours_opt.locals, tot.ref_opt.locals),
                ratio(tot.ours_opt.loads, tot.ref_opt.loads),
                ratio(tot.ours_opt.stores, tot.ref_opt.stores),
                ratio(tot.ours_opt.calls, tot.ref_opt.calls),
                ratio(tot.ours_opt.branches, tot.ref_opt.branches),
            );
        }

        let mut ranked: Vec<&ProgramMetrics> = self.program_metrics.iter().collect();
        ranked.sort_by(|a, b| {
            let ra = a.ours_raw.words as f64 / a.ref_raw.words.max(1) as f64;
            let rb = b.ours_raw.words as f64 / b.ref_raw.words.max(1) as f64;
            rb.partial_cmp(&ra).unwrap_or(std::cmp::Ordering::Equal)
        });
        let _ = writeln!(s, "\n=== Top 25 Worst Raw Word Ratios (ours / ref) ===");
        let _ = writeln!(
            s,
            "{:<36} {:<18} {:>6}/{:<6} ({:>6}) nosafe:{:>6} ({:>6}) opt:{:>6}/{:<6} ({:>6}) inst:{:>5}/{:<5} fn:o/r br:o/r loc:o/r call:o/r",
            "program",
            "cat",
            "o_w",
            "r_w",
            "ratio",
            "ns_w",
            "ns_r",
            "oo_w",
            "ro_w",
            "opt_r",
            "o_i",
            "r_i",
        );
        for pm in ranked.iter().take(25) {
            let (oow, row, orat) = match (pm.ours_opt, pm.ref_opt) {
                (Some(oo), Some(ro)) => (oo.words, ro.words, ratio(oo.words, ro.words)),
                _ => (0, 0, "-".to_owned()),
            };
            let _ = writeln!(
                s,
                "{:<36} {:<18} {:>6}/{:<6} ({:>6}) nosafe:{:>6} ({:>6}) opt:{:>6}/{:<6} ({:>6}) inst:{:>5}/{:<5} fn:{}/{} br:{}/{} loc:{}/{} call:{}/{}",
                pm.name,
                pm.category.label(),
                pm.ours_raw.words,
                pm.ref_raw.words,
                ratio(pm.ours_raw.words, pm.ref_raw.words),
                pm.ours_no_safety.words,
                ratio(pm.ours_no_safety.words, pm.ref_raw.words),
                oow,
                row,
                orat,
                pm.ours_raw.total_insts,
                pm.ref_raw.total_insts,
                pm.ours_raw.functions,
                pm.ref_raw.functions,
                pm.ours_raw.branches,
                pm.ref_raw.branches,
                pm.ours_raw.locals,
                pm.ref_raw.locals,
                pm.ours_raw.calls,
                pm.ref_raw.calls,
            );
        }

        if !self.findings.is_empty() {
            let _ = writeln!(s, "\n=== FINDINGS ({}) ===", self.findings.len());
            for (idx, f) in self.findings.iter().enumerate() {
                let _ = writeln!(
                    s,
                    "[{}] {} ({}): {:?}",
                    idx + 1,
                    f.program,
                    f.category.label(),
                    f.kind
                );
            }
        }
        s
    }
}
