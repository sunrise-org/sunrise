use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use sunrise_glsl_front::diag::{DiagCode, Diagnostic, DialectLeniency, Severity};
use sunrise_glsl_front::env::{ProgramInput, StageSource};
use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::pp::PreprocessInput;
use sunrise_glsl_front::result::{CompiledProgram, StageModule};
use sunrise_glsl_front::stage::StageKind;
use sunrise_glsl_front::{compile_program, parse_stage_with_dialect, preprocess_stage};

use crate::pack_env::{
    DiscoveredPack, HarnessConfig, PackIncludes, ProgramEntry, build_program_env, dialect_policy,
    mod_prefix_for_stem, stage_defines,
};
use crate::strict_probe::{self, ProbeResults};

#[derive(Clone, Debug)]
pub struct DumpConfig {
    pack_sub: String,
    prog_sub: String,
    out_root: PathBuf,
}

impl DumpConfig {
    pub fn from_env(report_dir: &Path) -> Option<Self> {
        let raw = std::env::var("SUNRISE_REAL_PACKS_DUMP").ok()?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        #[cfg(not(feature = "debug-dump"))]
        {
            let _ = report_dir;
            panic!("SUNRISE_REAL_PACKS_DUMP requires building with --features debug-dump");
        }
        #[cfg(feature = "debug-dump")]
        {
            let (pack_sub, prog_sub) = match trimmed.split_once('/') {
                Some((p, prog)) => (p.to_ascii_lowercase(), prog.to_ascii_lowercase()),
                None => (String::new(), trimmed.to_ascii_lowercase()),
            };
            Some(Self {
                pack_sub,
                prog_sub,
                out_root: report_dir.join("dump"),
            })
        }
    }

    fn dump_dir_for(&self, pack_name: &str, prog_name: &str) -> Option<PathBuf> {
        let pack_ok =
            self.pack_sub.is_empty() || pack_name.to_ascii_lowercase().contains(&self.pack_sub);
        let prog_ok =
            self.prog_sub.is_empty() || prog_name.to_ascii_lowercase().contains(&self.prog_sub);
        (pack_ok && prog_ok).then(|| self.out_root.join(pack_name).join(prog_name))
    }
}

#[cfg(feature = "debug-dump")]
struct DirDumpSink {
    dir: PathBuf,
    files_written: usize,
    bytes_written: usize,
}

#[cfg(feature = "debug-dump")]
impl DirDumpSink {
    fn new(dir: PathBuf) -> Self {
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|err| panic!("failed to create dump dir {}: {err}", dir.display()));
        Self {
            dir,
            files_written: 0,
            bytes_written: 0,
        }
    }
}

#[cfg(feature = "debug-dump")]
impl sunrise_glsl_front::debug_dump::DumpSink for DirDumpSink {
    fn write_artifact(
        &mut self,
        meta: &sunrise_glsl_front::debug_dump::DumpArtifactMeta,
        content: &str,
    ) {
        let path = self.dir.join(&meta.file_name);
        std::fs::write(&path, content).unwrap_or_else(|err| {
            panic!("failed to write dump artifact {}: {err}", path.display())
        });
        self.files_written += 1;
        self.bytes_written += content.len();
    }
}

const PROGRAM_TIMEOUT: Duration = Duration::from_secs(20);
const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;
const WORKER_COUNT: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PipelineStep {
    DisabledByPack,
    NotApplicable,
    NeedsTessellation,
    Preprocess,
    LexParse,
    TypeCheck,
    Lower,
    Emit,
    NagaValidate,
    Backends,
    PassedAll,
    Panic,
    Hang,
}

impl PipelineStep {
    pub fn label(self) -> &'static str {
        match self {
            Self::DisabledByPack => "disabled-by-pack",
            Self::NotApplicable => "not-applicable",
            Self::NeedsTessellation => "needs-tessellation",
            Self::Preprocess => "preprocess",
            Self::LexParse => "lex/parse",
            Self::TypeCheck => "type-check",
            Self::Lower => "lower",
            Self::Emit => "emit",
            Self::NagaValidate => "naga-validate",
            Self::Backends => "backends",
            Self::PassedAll => "passed-all",
            Self::Panic => "panic",
            Self::Hang => "hang",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BackendKind {
    Spv,
    Hlsl,
    Msl,
    Glsl,
}

impl BackendKind {
    pub const ALL: [Self; 4] = [Self::Spv, Self::Hlsl, Self::Msl, Self::Glsl];

    pub fn label(self) -> &'static str {
        match self {
            Self::Spv => "spv",
            Self::Hlsl => "hlsl",
            Self::Msl => "msl",
            Self::Glsl => "glsl",
        }
    }
}

#[derive(Clone, Debug)]
pub struct FailureDetail {
    pub step: PipelineStep,
    pub backend: Option<BackendKind>,
    pub stage: Option<StageKind>,
    pub code: Option<DiagCode>,
    pub file: String,
    pub line: u32,
    pub column: u32,
    pub message: String,
    pub responsible: &'static str,
}

#[derive(Clone, Debug)]
pub struct StageCheckResult {
    pub stage: StageKind,
    pub rel_path: String,
    pub step_reached: PipelineStep,
    pub first_error: Option<FailureDetail>,
}

#[derive(Clone, Debug)]
pub struct ProgramRunResult {
    pub name: String,
    pub stages: Vec<StageCheckResult>,
    pub step_reached: PipelineStep,
    pub skip_reason: Option<String>,
    pub first_error: Option<FailureDetail>,
    pub backend_results: BTreeMap<BackendKind, Result<(), FailureDetail>>,
    pub vertex_entry_args: Vec<String>,
    pub leniency_warnings: Vec<Diagnostic>,
    pub strict_probe: Option<ProbeResults>,
}

impl ProgramRunResult {
    pub fn passed_all(&self) -> bool {
        self.step_reached == PipelineStep::PassedAll
    }

    pub fn is_disabled(&self) -> bool {
        self.step_reached == PipelineStep::DisabledByPack
    }

    pub fn is_not_applicable(&self) -> bool {
        self.step_reached == PipelineStep::NotApplicable
    }

    pub fn needs_tessellation(&self) -> bool {
        self.step_reached == PipelineStep::NeedsTessellation
    }

    pub fn has_panic(&self) -> bool {
        self.step_reached == PipelineStep::Panic
            || self
                .stages
                .iter()
                .any(|s| s.step_reached == PipelineStep::Panic)
    }

    pub fn has_hang(&self) -> bool {
        self.step_reached == PipelineStep::Hang
            || self
                .stages
                .iter()
                .any(|s| s.step_reached == PipelineStep::Hang)
    }
}

#[derive(Clone, Debug)]
pub struct PackRunResult {
    pub name: String,
    pub report_stem: String,
    pub profile_note: Option<String>,
    pub shaders_root: std::path::PathBuf,
    pub total_stages: usize,
    pub option_value_count: usize,
    pub option_switch_count: usize,
    pub runtime_feature_flags: Vec<String>,
    pub programs: Vec<ProgramRunResult>,
}

pub fn run_pack(
    pack: &DiscoveredPack,
    config: HarnessConfig,
    dump_cfg: Option<&DumpConfig>,
    strict_probe: bool,
) -> PackRunResult {
    let total_stages = pack.programs.iter().map(|p| p.stages.len()).sum();
    let count = pack.programs.len();
    let next_idx = std::sync::atomic::AtomicUsize::new(0);
    let results_mutex =
        std::sync::Mutex::new(Vec::<(usize, ProgramRunResult)>::with_capacity(count));

    thread::scope(|scope| {
        let workers = WORKER_COUNT.min(count.max(1));
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let idx = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if idx >= count {
                        break;
                    }
                    let prog = &pack.programs[idx];
                    let dump_dir =
                        dump_cfg.and_then(|cfg| cfg.dump_dir_for(&pack.name, &prog.name));
                    let res = if config.is_runtime_like() {
                        if let Some(prefix) = mod_prefix_for_stem(&prog.stem) {
                            skipped_result(
                                prog,
                                PipelineStep::NotApplicable,
                                format!("mod-specific prefix `{prefix}`"),
                            )
                        } else if pack.is_program_disabled(prog) {
                            skipped_result(
                                prog,
                                PipelineStep::DisabledByPack,
                                "disabled by shaders.properties".to_owned(),
                            )
                        } else if prog.has_tessellation() {
                            skipped_result(
                                prog,
                                PipelineStep::NeedsTessellation,
                                "contains tessellation stages (.tcs/.tes)".to_owned(),
                            )
                        } else {
                            run_program_isolated(pack, prog, config, dump_dir, strict_probe)
                        }
                    } else {
                        run_program_isolated(pack, prog, config, dump_dir, strict_probe)
                    };
                    results_mutex.lock().unwrap().push((idx, res));
                }
            });
        }
    });

    let mut indexed = results_mutex.into_inner().unwrap();
    indexed.sort_by_key(|(idx, _)| *idx);
    let programs = indexed.into_iter().map(|(_, r)| r).collect();

    PackRunResult {
        name: pack.name.clone(),
        report_stem: pack.report_stem.clone(),
        profile_note: pack.profile_note.clone(),
        shaders_root: pack.shaders_root.clone(),
        total_stages,
        option_value_count: pack.option_value_count,
        option_switch_count: pack.option_switch_count,
        runtime_feature_flags: pack.runtime_feature_flags.clone(),
        programs,
    }
}

fn skipped_result(prog: &ProgramEntry, step: PipelineStep, reason: String) -> ProgramRunResult {
    let stages = prog
        .stages
        .iter()
        .map(|s| StageCheckResult {
            stage: s.stage,
            rel_path: s.rel_path.clone(),
            step_reached: step,
            first_error: None,
        })
        .collect();
    ProgramRunResult {
        name: prog.name.clone(),
        stages,
        step_reached: step,
        skip_reason: Some(reason),
        first_error: None,
        backend_results: BTreeMap::new(),
        vertex_entry_args: Vec::new(),
        leniency_warnings: Vec::new(),
        strict_probe: None,
    }
}

fn run_program_isolated(
    pack: &DiscoveredPack,
    prog: &ProgramEntry,
    config: HarnessConfig,
    dump_dir: Option<PathBuf>,
    strict_probe: bool,
) -> ProgramRunResult {
    let pack_name = pack.name.clone();
    let shaders_root = pack.shaders_root.clone();
    let image_formats = pack.image_formats.clone();
    let feature_flags = pack.runtime_feature_flags.clone();
    let option_overrides = pack.option_overrides.clone();
    let prog_cloned = prog.clone();
    let (tx, rx) = mpsc::channel();

    let spawn = thread::Builder::new()
        .name(format!("front-{}", prog.name))
        .stack_size(WORKER_STACK_BYTES)
        .spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                run_program_inner(
                    &pack_name,
                    &shaders_root,
                    config,
                    &feature_flags,
                    &image_formats,
                    &option_overrides,
                    &prog_cloned,
                    dump_dir.as_deref(),
                    strict_probe,
                )
            }));
            let res = match outcome {
                Ok(r) => r,
                Err(payload) => panic_result(&prog_cloned, panic_message(&payload)),
            };
            let _ = tx.send(res);
        });

    if let Err(err) = spawn {
        return panic_result(prog, format!("failed to spawn worker thread: {err}"));
    }

    match rx.recv_timeout(PROGRAM_TIMEOUT) {
        Ok(res) => res,
        Err(mpsc::RecvTimeoutError::Timeout) => hang_result(prog),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic_result(prog, "worker thread terminated unexpectedly".to_owned())
        }
    }
}

fn run_program_inner(
    pack_name: &str,
    shaders_root: &std::path::Path,
    config: HarnessConfig,
    feature_flags: &[String],
    image_formats: &BTreeMap<String, sunrise_glsl_front::types::ImageFormat>,
    option_overrides: &BTreeMap<String, String>,
    prog: &ProgramEntry,
    dump_dir: Option<&Path>,
    strict_probe: bool,
) -> ProgramRunResult {
    let includes = PackIncludes::new(shaders_root.to_path_buf(), option_overrides.clone());
    let limits = Limits::default();
    let dialect = dialect_policy(config);
    let defines = stage_defines(config, feature_flags);

    let mut stage_results = Vec::with_capacity(prog.stages.len());
    let mut first_stage_pp_err: Option<FailureDetail> = None;
    let mut first_stage_parse_err: Option<FailureDetail> = None;

    for sf in &prog.stages {
        let pp_input = PreprocessInput {
            stage: sf.stage,
            file: &sf.rel_path,
            dir: &sf.dir,
            source: &sf.source,
            defines: &defines,
            dialect: &dialect,
            limits: &limits,
        };
        let pp_out = catch_unwind(AssertUnwindSafe(|| preprocess_stage(&pp_input, &includes)));
        let preprocessed = match pp_out {
            Err(payload) => {
                let detail = FailureDetail {
                    step: PipelineStep::Panic,
                    backend: None,
                    stage: Some(sf.stage),
                    code: None,
                    file: sf.rel_path.clone(),
                    line: 0,
                    column: 0,
                    message: format!("panic in preprocess_stage: {}", panic_message(&payload)),
                    responsible: "pp::engine::preprocess (panic)",
                };
                if first_stage_pp_err.is_none() {
                    first_stage_pp_err = Some(detail.clone());
                }
                stage_results.push(StageCheckResult {
                    stage: sf.stage,
                    rel_path: sf.rel_path.clone(),
                    step_reached: PipelineStep::Panic,
                    first_error: Some(detail),
                });
                continue;
            }
            Ok(Err(err)) => {
                let detail = detail_from_diags(
                    &err.diagnostics,
                    PipelineStep::Preprocess,
                    Some(sf.stage),
                    &sf.rel_path,
                );
                if first_stage_pp_err.is_none() {
                    first_stage_pp_err = Some(detail.clone());
                }
                stage_results.push(StageCheckResult {
                    stage: sf.stage,
                    rel_path: sf.rel_path.clone(),
                    step_reached: PipelineStep::Preprocess,
                    first_error: Some(detail),
                });
                continue;
            }
            Ok(Ok(p)) => p,
        };

        let parse_out = catch_unwind(AssertUnwindSafe(|| {
            parse_stage_with_dialect(&preprocessed, &dialect, &limits)
        }));
        match parse_out {
            Err(payload) => {
                let detail = FailureDetail {
                    step: PipelineStep::Panic,
                    backend: None,
                    stage: Some(sf.stage),
                    code: None,
                    file: sf.rel_path.clone(),
                    line: 0,
                    column: 0,
                    message: format!(
                        "panic in parse_stage_with_dialect: {}",
                        panic_message(&payload)
                    ),
                    responsible: "lex/parse (panic)",
                };
                if first_stage_parse_err.is_none() {
                    first_stage_parse_err = Some(detail.clone());
                }
                stage_results.push(StageCheckResult {
                    stage: sf.stage,
                    rel_path: sf.rel_path.clone(),
                    step_reached: PipelineStep::Panic,
                    first_error: Some(detail),
                });
            }
            Ok(Err(err)) => {
                let detail = detail_from_diags(
                    &err.diagnostics,
                    PipelineStep::LexParse,
                    Some(sf.stage),
                    &sf.rel_path,
                );
                if first_stage_parse_err.is_none() {
                    first_stage_parse_err = Some(detail.clone());
                }
                stage_results.push(StageCheckResult {
                    stage: sf.stage,
                    rel_path: sf.rel_path.clone(),
                    step_reached: PipelineStep::LexParse,
                    first_error: Some(detail),
                });
            }
            Ok(Ok(_unit)) => {
                stage_results.push(StageCheckResult {
                    stage: sf.stage,
                    rel_path: sf.rel_path.clone(),
                    step_reached: PipelineStep::TypeCheck,
                    first_error: None,
                });
            }
        }
    }

    let is_compute = prog.stages.len() == 1 && prog.stages[0].stage == StageKind::Compute;
    let env = build_program_env(&prog.stem, is_compute, config, feature_flags, image_formats);
    let stage_sources: Vec<StageSource<'_>> = prog
        .stages
        .iter()
        .map(|sf| StageSource {
            stage: sf.stage,
            file: &sf.rel_path,
            dir: &sf.dir,
            source: &sf.source,
        })
        .collect();
    let input = ProgramInput {
        stages: &stage_sources,
        env: &env,
        includes: &includes,
        limits: &limits,
        allow_extra_resource: Some(&|_| true),
    };

    let compile_outcome = catch_unwind(AssertUnwindSafe(|| {
        #[cfg(feature = "debug-dump")]
        if let Some(dir) = dump_dir {
            let t0 = Instant::now();
            let _baseline = compile_program(&input);
            let no_dump = t0.elapsed();

            let mut sink = DirDumpSink::new(dir.to_path_buf());
            let t1 = Instant::now();
            let res = sunrise_glsl_front::compile_program_with_dump(&input, &mut sink);
            let with_dump = t1.elapsed();
            let added_ms = with_dump.as_secs_f64() * 1000.0 - no_dump.as_secs_f64() * 1000.0;
            println!(
                "[dump] {pack_name}/{} -> {} ({} files, {} bytes, compile={:.2}ms, with_dump={:.2}ms, added={:+.2}ms)",
                prog.name,
                dir.display(),
                sink.files_written,
                sink.bytes_written,
                no_dump.as_secs_f64() * 1000.0,
                with_dump.as_secs_f64() * 1000.0,
                added_ms
            );
            return res;
        }
        let _ = (pack_name, dump_dir, Instant::now());
        compile_program(&input)
    }));
    let compiled = match compile_outcome {
        Err(payload) => {
            let msg = format!("panic in compile_program: {}", panic_message(&payload));
            let file = prog
                .stages
                .first()
                .map_or_else(String::new, |s| s.rel_path.clone());
            return ProgramRunResult {
                name: prog.name.clone(),
                stages: stage_results,
                step_reached: PipelineStep::Panic,
                skip_reason: None,
                first_error: Some(FailureDetail {
                    step: PipelineStep::Panic,
                    backend: None,
                    stage: None,
                    code: None,
                    file,
                    line: 0,
                    column: 0,
                    message: msg,
                    responsible: "compile_program (panic)",
                }),
                backend_results: BTreeMap::new(),
                vertex_entry_args: Vec::new(),
                leniency_warnings: Vec::new(),
                strict_probe: None,
            };
        }
        Ok(Err(err)) => {
            let fallback_file = prog
                .stages
                .first()
                .map_or_else(String::new, |s| s.rel_path.clone());
            let detail = classify_compile_error(
                &err.diagnostics,
                first_stage_pp_err.is_some(),
                first_stage_parse_err.is_some(),
                &fallback_file,
            );
            let step = detail.step;
            return ProgramRunResult {
                name: prog.name.clone(),
                stages: stage_results,
                step_reached: step,
                skip_reason: None,
                first_error: Some(detail),
                backend_results: BTreeMap::new(),
                vertex_entry_args: Vec::new(),
                leniency_warnings: leniency_warnings(err.diagnostics),
                strict_probe: None,
            };
        }
        Ok(Ok(c)) => c,
    };

    let vertex_entry_args = extract_vertex_entry_args(&compiled);
    let backend_results = run_all_backends(&compiled, prog);
    let first_backend_err = BackendKind::ALL.iter().find_map(|b| {
        backend_results
            .get(b)
            .and_then(|r| r.as_ref().err().cloned())
    });

    let step_reached = if first_backend_err.is_some() {
        if backend_results
            .values()
            .any(|r| matches!(r, Err(e) if e.step == PipelineStep::Panic))
        {
            PipelineStep::Panic
        } else {
            PipelineStep::Backends
        }
    } else {
        PipelineStep::PassedAll
    };

    ProgramRunResult {
        name: prog.name.clone(),
        stages: stage_results,
        step_reached,
        skip_reason: None,
        first_error: first_backend_err,
        backend_results,
        vertex_entry_args,
        leniency_warnings: leniency_warnings(compiled.diagnostics),
        strict_probe: strict_probe.then(|| strict_probe::run(&input)),
    }
}

fn leniency_warnings(mut diagnostics: Vec<Diagnostic>) -> Vec<Diagnostic> {
    diagnostics.retain(|diagnostic| {
        diagnostic.severity == Severity::Warning
            && matches!(diagnostic.code, DiagCode::DialectLeniency(_))
    });
    diagnostics
}

fn extract_vertex_entry_args(compiled: &CompiledProgram) -> Vec<String> {
    let Some(vs) = compiled.stages.get(&StageKind::Vertex) else {
        return Vec::new();
    };
    let Some(ep) = vs.module.entry_points.first() else {
        return Vec::new();
    };
    ep.function
        .arguments
        .iter()
        .map(|arg| {
            let name = arg.name.as_deref().unwrap_or("<unnamed>");
            let binding = match &arg.binding {
                Some(naga::Binding::Location { location, .. }) => format!("Location({location})"),
                Some(naga::Binding::BuiltIn(b)) => format!("BuiltIn({b:?})"),
                None => "None".to_owned(),
            };
            format!("{binding}:{name}")
        })
        .collect()
}

fn run_all_backends(
    compiled: &CompiledProgram,
    prog: &ProgramEntry,
) -> BTreeMap<BackendKind, Result<(), FailureDetail>> {
    let mut results = BTreeMap::new();
    for backend in BackendKind::ALL {
        let mut first_err: Option<FailureDetail> = None;
        for (&stage_kind, stage_mod) in &compiled.stages {
            let file = prog
                .stages
                .iter()
                .find(|s| s.stage == stage_kind)
                .map_or_else(|| prog.name.clone(), |s| s.rel_path.clone());
            let outcome = catch_unwind(AssertUnwindSafe(|| run_one_backend(backend, stage_mod)));
            match outcome {
                Ok(Ok(())) => {}
                Ok(Err(msg)) => {
                    first_err = Some(FailureDetail {
                        step: PipelineStep::Backends,
                        backend: Some(backend),
                        stage: Some(stage_kind),
                        code: None,
                        file,
                        line: 0,
                        column: 0,
                        message: msg,
                        responsible: backend_responsible(backend),
                    });
                    break;
                }
                Err(payload) => {
                    first_err = Some(FailureDetail {
                        step: PipelineStep::Panic,
                        backend: Some(backend),
                        stage: Some(stage_kind),
                        code: None,
                        file,
                        line: 0,
                        column: 0,
                        message: format!(
                            "panic in {} backend: {}",
                            backend.label(),
                            panic_message(&payload)
                        ),
                        responsible: backend_responsible(backend),
                    });
                    break;
                }
            }
        }
        results.insert(
            backend,
            match first_err {
                None => Ok(()),
                Some(err) => Err(err),
            },
        );
    }
    results
}

fn to_shared_backend(backend: BackendKind) -> crate::backends::BackendKind {
    match backend {
        BackendKind::Spv => crate::backends::BackendKind::Spv,
        BackendKind::Hlsl => crate::backends::BackendKind::Hlsl,
        BackendKind::Msl => crate::backends::BackendKind::Msl,
        BackendKind::Glsl => crate::backends::BackendKind::Glsl,
    }
}

fn run_one_backend(backend: BackendKind, stage_mod: &StageModule) -> Result<(), String> {
    let opts = crate::backends::BackendCheckOpts::runtime_only(naga::valid::Capabilities::empty());
    crate::backends::write_one_backend(
        to_shared_backend(backend),
        &stage_mod.module,
        &stage_mod.info,
        opts,
    )
    .map(|_| ())
}

fn backend_responsible(backend: BackendKind) -> &'static str {
    match backend {
        BackendKind::Spv => "naga::back::spv::write_vec",
        BackendKind::Hlsl => "naga::back::hlsl::Writer::write",
        BackendKind::Msl => "naga::back::msl::write_string",
        BackendKind::Glsl => "naga::back::glsl::Writer::write",
    }
}

fn first_error_diag(diags: &[Diagnostic]) -> Option<&Diagnostic> {
    diags
        .iter()
        .find(|d| d.severity == Severity::Error)
        .or_else(|| diags.first())
}

fn detail_from_diags(
    diags: &[Diagnostic],
    default_step: PipelineStep,
    default_stage: Option<StageKind>,
    fallback_file: &str,
) -> FailureDetail {
    match first_error_diag(diags) {
        Some(d) => {
            let (step, responsible) = infer_step_and_responsible(d, default_step);
            FailureDetail {
                step,
                backend: None,
                stage: d.stage.or(default_stage),
                code: Some(d.code),
                file: if d.file.is_empty() {
                    fallback_file.to_owned()
                } else {
                    d.file.clone()
                },
                line: d.line,
                column: d.column,
                message: d.message.clone(),
                responsible,
            }
        }
        None => FailureDetail {
            step: default_step,
            backend: None,
            stage: default_stage,
            code: None,
            file: fallback_file.to_owned(),
            line: 0,
            column: 0,
            message: "compile failed with no diagnostics".to_owned(),
            responsible: "unknown",
        },
    }
}

fn classify_compile_error(
    diags: &[Diagnostic],
    had_pp_err: bool,
    had_parse_err: bool,
    fallback_file: &str,
) -> FailureDetail {
    let default_step = if had_pp_err {
        PipelineStep::Preprocess
    } else if had_parse_err {
        PipelineStep::LexParse
    } else {
        PipelineStep::TypeCheck
    };
    detail_from_diags(diags, default_step, None, fallback_file)
}

fn infer_step_and_responsible(
    d: &Diagnostic,
    fallback: PipelineStep,
) -> (PipelineStep, &'static str) {
    let msg = d.message.as_str();
    match d.code {
        DiagCode::IncludeIoError
        | DiagCode::IncludeNotFound
        | DiagCode::IncludeCycle
        | DiagCode::IncludeDepthExceeded
        | DiagCode::SourceTooLarge
        | DiagCode::ExpandedTooLarge
        | DiagCode::PreprocessorSyntax
        | DiagCode::MacroWorkExceeded
        | DiagCode::MacroDepthExceeded
        | DiagCode::ConditionDepthExceeded
        | DiagCode::ErrorDirective
        | DiagCode::InvalidVersion => (PipelineStep::Preprocess, "pp::engine::preprocess"),

        DiagCode::InvalidToken | DiagCode::IntLiteralOverflow | DiagCode::TokenLimitExceeded => {
            (PipelineStep::LexParse, "lex::lexer::lex_stage")
        }

        DiagCode::UnexpectedToken | DiagCode::ParseDepthExceeded | DiagCode::NodeLimitExceeded => {
            if fallback == PipelineStep::LexParse
                || msg.contains("expected ")
                || msg.contains("unexpected")
            {
                (PipelineStep::LexParse, "parse::parse_preprocessed")
            } else {
                (PipelineStep::TypeCheck, "sema::check::check_stage")
            }
        }

        DiagCode::NagaValidationError => (
            PipelineStep::NagaValidate,
            "emit::entry::emit_stage_module (naga validate)",
        ),

        DiagCode::UndeclaredIdentifier => {
            if msg.contains("host snippet") {
                (
                    PipelineStep::Lower,
                    "lower::stage_wrapper::lower_vertex_stage",
                )
            } else {
                (PipelineStep::TypeCheck, "sema::check / sema::expr")
            }
        }

        DiagCode::RedeclaredIdentifier
        | DiagCode::NoMatchingOverload
        | DiagCode::AmbiguousOverload
        | DiagCode::NotConstExpr
        | DiagCode::NonFiniteConstExpr
        | DiagCode::ConstEvalLimitExceeded
        | DiagCode::DivisionByZero
        | DiagCode::InvalidArraySize
        | DiagCode::InvalidSwizzle
        | DiagCode::NotAnLValue
        | DiagCode::ComponentOverflow => (PipelineStep::TypeCheck, "sema::check / sema::expr"),

        DiagCode::UndeclaredResource
        | DiagCode::SamplerLimitExceeded
        | DiagCode::ImageFormatMissing
        | DiagCode::MonomorphizationLimitExceeded
        | DiagCode::BufferBoolUnsupported
        | DiagCode::UniformDefaultMismatch
        | DiagCode::PushConstantSizeExceeded => (PipelineStep::Lower, "lower::lower_program"),

        DiagCode::InterfaceLimitExceeded => {
            if msg.contains("emit") {
                (PipelineStep::Emit, "emit::entry::emit_stage_module")
            } else {
                (
                    PipelineStep::Lower,
                    "lower::stage_wrapper::lower_stage_wrappers",
                )
            }
        }

        DiagCode::UnsupportedStage => {
            if msg.contains("WebGPU lowering") || msg.contains("GeometryFoldConfig") {
                (PipelineStep::Lower, "lower::lower_program")
            } else if msg.contains("emitted directly") {
                (PipelineStep::Emit, "emit::entry::emit_stage_module")
            } else {
                (
                    PipelineStep::TypeCheck,
                    "sema::program::check_and_link_program",
                )
            }
        }

        DiagCode::MissingEntryPoint => {
            if msg.contains("entry interface") || msg.contains("missing entry point for stage") {
                (PipelineStep::Emit, "emit::emit_program")
            } else if msg.contains("geometry") {
                (
                    PipelineStep::Lower,
                    "lower::geometry_fold::lower_geometry_fold",
                )
            } else {
                (
                    PipelineStep::TypeCheck,
                    "sema::program::check_and_link_program",
                )
            }
        }

        DiagCode::InternalError => {
            if msg.contains("entry") {
                (PipelineStep::Emit, "emit::entry::emit_stage_module")
            } else if msg.contains("layout") {
                (PipelineStep::TypeCheck, "sema::layout")
            } else {
                (PipelineStep::Lower, "lower::stage_wrapper")
            }
        }

        DiagCode::UnsupportedFeature => {
            if msg.contains("Naga Statement::ImageAtomic") {
                (PipelineStep::Emit, "emit::stmt")
            } else if msg.contains("sampler") || msg.contains("texel") {
                (PipelineStep::Lower, "lower::combined_samplers")
            } else if msg.contains("image") {
                (PipelineStep::Lower, "lower::image_params")
            } else if msg.contains("atomic") {
                (PipelineStep::Lower, "lower::atomics")
            } else if msg.contains("uniform") || msg.contains("buffer") || msg.contains("block") {
                (PipelineStep::Lower, "lower::uniforms_buffers")
            } else if msg.contains("emit") {
                (PipelineStep::Emit, "emit::entry::emit_stage_module")
            } else {
                (PipelineStep::TypeCheck, "sema::stmt / sema::check")
            }
        }

        DiagCode::UnsupportedExtension => (PipelineStep::Preprocess, "pp::engine::preprocess"),

        DiagCode::CrossStageTypeMismatch | DiagCode::VaryingTypeMismatch => {
            if msg.contains("sampler") || msg.contains("texel") {
                (PipelineStep::Lower, "lower::combined_samplers")
            } else if msg.contains("storage image") {
                (PipelineStep::Lower, "lower::image_params")
            } else if msg.contains("uniform") || msg.contains("buffer") {
                (PipelineStep::Lower, "lower::uniforms_buffers")
            } else if msg.contains("varying") && msg.contains("location") {
                (PipelineStep::Lower, "lower::stage_wrapper")
            } else {
                (PipelineStep::TypeCheck, "sema::program::link_typed_stages")
            }
        }

        DiagCode::ImageFormatMismatch => {
            if msg.contains("conflicts with") {
                (PipelineStep::Lower, "lower::image_params")
            } else {
                (PipelineStep::TypeCheck, "sema::program::link_typed_stages")
            }
        }

        DiagCode::WorkgroupLimitExceeded => {
            if msg.contains("workGroups") || msg.contains("dispatch") {
                (PipelineStep::Lower, "lower::compute")
            } else {
                (PipelineStep::TypeCheck, "sema::check::check_stage")
            }
        }

        DiagCode::GeometryLimitExceeded => {
            if msg.contains("fold") || msg.contains("emitted") {
                (PipelineStep::Lower, "lower::geometry_fold")
            } else {
                (PipelineStep::TypeCheck, "sema::check::check_stage")
            }
        }

        DiagCode::InvalidLayoutQualifier => {
            if msg.contains("buffer block")
                || msg.contains("names a descriptor")
                || msg.contains("needs a binding")
                || msg.contains("uniform block")
            {
                (
                    PipelineStep::Lower,
                    "lower::uniforms_buffers::lower_storage_blocks",
                )
            } else if fallback == PipelineStep::LexParse {
                (PipelineStep::LexParse, "parse::types")
            } else {
                (PipelineStep::TypeCheck, "sema::check")
            }
        }

        DiagCode::LocationOverflow
        | DiagCode::TypeMismatch
        | DiagCode::TypeDepthExceeded
        | DiagCode::TypeTooLarge
        | DiagCode::UniformDefaultNonConst
        | DiagCode::RecursionForbidden => (PipelineStep::TypeCheck, "sema::check"),

        DiagCode::DialectLeniency(rule) => match rule {
            DialectLeniency::FloatInIf | DialectLeniency::LenientPreprocessor => {
                (PipelineStep::Preprocess, "pp::engine::preprocess")
            }
            DialectLeniency::LegacyOctal if d.span.is_none() => {
                (PipelineStep::Preprocess, "pp::engine::preprocess")
            }
            DialectLeniency::LegacyOctal => (PipelineStep::LexParse, "lex::lexer::lex_stage"),
            DialectLeniency::LooseDeclarationSyntax => {
                (fallback, "parse::parse_preprocessed / sema::check")
            }
            DialectLeniency::UnlinkedUnreachableVarying => (
                PipelineStep::TypeCheck,
                "sema::program::link_graphics_varyings",
            ),
            DialectLeniency::UndeclaredExtensionBuiltin
            | DialectLeniency::ForcedCompatibilityBuiltin
            | DialectLeniency::ComputeCompatibilityState
            | DialectLeniency::SharedPackedAsStd140
            | DialectLeniency::FixedBuiltinArrayExtent
            | DialectLeniency::NonFragmentTextureBias
            | DialectLeniency::DynamicTextureOffset
            | DialectLeniency::DynamicGatherComponent
            | DialectLeniency::WrongStageBuiltinInUnreachableFunction
            | DialectLeniency::NonFiniteConstFallback => {
                (PipelineStep::TypeCheck, "sema::check / sema::expr")
            }
        },
    }
}

pub(crate) fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

fn panic_result(prog: &ProgramEntry, message: String) -> ProgramRunResult {
    let file = prog
        .stages
        .first()
        .map_or_else(String::new, |s| s.rel_path.clone());
    ProgramRunResult {
        name: prog.name.clone(),
        stages: Vec::new(),
        step_reached: PipelineStep::Panic,
        skip_reason: None,
        first_error: Some(FailureDetail {
            step: PipelineStep::Panic,
            backend: None,
            stage: None,
            code: None,
            file,
            line: 0,
            column: 0,
            message,
            responsible: "panic",
        }),
        backend_results: BTreeMap::new(),
        vertex_entry_args: Vec::new(),
        leniency_warnings: Vec::new(),
        strict_probe: None,
    }
}

fn hang_result(prog: &ProgramEntry) -> ProgramRunResult {
    let file = prog
        .stages
        .first()
        .map_or_else(String::new, |s| s.rel_path.clone());
    ProgramRunResult {
        name: prog.name.clone(),
        stages: Vec::new(),
        step_reached: PipelineStep::Hang,
        skip_reason: None,
        first_error: Some(FailureDetail {
            step: PipelineStep::Hang,
            backend: None,
            stage: None,
            code: None,
            file,
            line: 0,
            column: 0,
            message: format!("exceeded {}s timeout", PROGRAM_TIMEOUT.as_secs()),
            responsible: "hang / infinite loop",
        }),
        backend_results: BTreeMap::new(),
        vertex_entry_args: Vec::new(),
        leniency_warnings: Vec::new(),
        strict_probe: None,
    }
}
