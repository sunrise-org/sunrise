use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use sunrise_glsl_front::diag::{DiagCode, Diagnostic, DialectLeniency};
use sunrise_glsl_front::stage::StageKind;

use crate::pack_env::{HarnessConfig, MOD_PREFIXES, RUNTIME_IRIS_VERSION, read_text_lossy};
use crate::runner::{BackendKind, FailureDetail, PackRunResult, PipelineStep};
use crate::strict_probe::{self, leniency_variants};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct CauseKey {
    step: PipelineStep,
    backend: Option<BackendKind>,
    code: String,
    template: String,
}

#[derive(Clone, Debug)]
struct CauseExample {
    pack: String,
    program: String,
    stage: Option<StageKind>,
    file: String,
    line: u32,
    column: u32,
    glsl_line: String,
    message: String,
    responsible: &'static str,
}

#[derive(Clone, Debug)]
struct CauseGroup {
    key: CauseKey,
    count: usize,
    per_pack: BTreeMap<String, usize>,
    example: CauseExample,
}

#[derive(Default)]
struct LeniencyStats<'a> {
    programs: usize,
    files: HashSet<&'a str>,
    examples: Vec<&'a Diagnostic>,
}

type PackLeniencies<'a> = HashMap<DialectLeniency, LeniencyStats<'a>>;

fn summarize_leniencies<'a>(
    programs: impl IntoIterator<Item = &'a [Diagnostic]>,
) -> PackLeniencies<'a> {
    let mut summary = PackLeniencies::new();
    for warnings in programs {
        let mut seen = HashSet::new();
        for warning in warnings {
            let DiagCode::DialectLeniency(rule) = warning.code else {
                continue;
            };
            let stats = summary.entry(rule).or_default();
            if seen.insert(rule) {
                stats.programs += 1;
            }
            if !warning.file.is_empty() {
                stats.files.insert(&warning.file);
                if warning.line > 0
                    && stats.examples.len() < 3
                    && !stats
                        .examples
                        .iter()
                        .any(|example| example.file == warning.file && example.line == warning.line)
                {
                    stats.examples.push(warning);
                }
            }
        }
    }
    summary
}

pub fn write_reports(
    report_dir: &Path,
    config: HarnessConfig,
    packs: &[PackRunResult],
    strict_probe: bool,
) -> std::io::Result<()> {
    fs::create_dir_all(report_dir)?;
    let leniencies: Vec<_> = packs
        .iter()
        .map(|pack| {
            summarize_leniencies(pack.programs.iter().map(|p| p.leniency_warnings.as_slice()))
        })
        .collect();
    for (pack, stats) in packs.iter().zip(&leniencies) {
        for rule in leniency_variants() {
            let (programs, files) = stats
                .get(rule)
                .map_or((0, 0), |s| (s.programs, s.files.len()));
            println!(
                "LENIENCY {} {} {rule:?} programs={programs} files={files}",
                config.label(),
                pack.name.escape_debug(),
            );
        }
        let md = render_pack_report(pack, config, stats);
        fs::write(report_dir.join(format!("{}.md", pack.report_stem)), md)?;
    }
    let mut summary = render_summary_report(packs, config, &leniencies);
    if strict_probe {
        strict_probe::write_report(&mut summary, packs, config);
    }
    fs::write(report_dir.join("SUMMARY.md"), summary)?;
    Ok(())
}

fn render_pack_report(
    pack: &PackRunResult,
    config: HarnessConfig,
    leniencies: &PackLeniencies<'_>,
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Real-pack report (`{}`): `{}`\n",
        config.label(),
        pack.name
    );
    if let Some(note) = &pack.profile_note {
        let _ = writeln!(out, "- Profile: {note}");
    }
    let _ = writeln!(
        out,
        "- Programs found: **{}** (stage files: **{}**)",
        pack.programs.len(),
        pack.total_stages
    );
    let _ = writeln!(
        out,
        "- Pack options scanned (reference only): {} switches, {} value options",
        pack.option_switch_count, pack.option_value_count
    );
    if config.is_runtime_like() {
        let flags = if pack.runtime_feature_flags.is_empty() {
            "(none)".to_owned()
        } else {
            pack.runtime_feature_flags.join(", ")
        };
        let _ = writeln!(
            out,
            "- Runtime `IRIS_VERSION`: `{RUNTIME_IRIS_VERSION}`; active feature macros: {flags}"
        );
    }
    let _ = writeln!(out);

    write_step_table(&mut out, pack);
    write_stage_standalone_table(&mut out, pack);
    write_pack_leniencies(&mut out, leniencies);
    write_panics_and_hangs(&mut out, std::slice::from_ref(pack));

    let groups = collect_cause_groups(std::slice::from_ref(pack));
    let _ = writeln!(
        out,
        "## Distinct failure causes ({} groups, most frequent first)\n",
        groups.len()
    );
    if groups.is_empty() {
        let _ = writeln!(out, "_No failures._\n");
    } else {
        for (i, g) in groups.iter().enumerate() {
            write_cause_group(&mut out, i + 1, g, false);
        }
    }

    let _ = writeln!(out, "## Per-program results\n");
    let _ = writeln!(
        out,
        "| Program | Stages | Step reached | SPV | HLSL | MSL | GLSL | First error / note |"
    );
    let _ = writeln!(out, "|---|---|---|---|---|---|---|---|");
    for prog in &pack.programs {
        let stage_list: String = prog
            .stages
            .iter()
            .map(|s| stage_short(s.stage))
            .collect::<Vec<_>>()
            .join(",");
        let b_mark = |b: BackendKind| match prog.backend_results.get(&b) {
            Some(Ok(())) => "pass",
            Some(Err(_)) => "FAIL",
            None => "-",
        };
        let err_col = match (&prog.first_error, &prog.skip_reason) {
            (Some(e), _) => {
                let loc = format_loc(&e.file, e.line, e.column);
                format!("`{loc}`: {}", sanitize_cell(&truncate(&e.message, 120)))
            }
            (None, Some(reason)) => sanitize_cell(reason),
            (None, None) => String::new(),
        };
        let _ = writeln!(
            out,
            "| `{}` | {} | `{}` | {} | {} | {} | {} | {} |",
            prog.name,
            stage_list,
            prog.step_reached.label(),
            b_mark(BackendKind::Spv),
            b_mark(BackendKind::Hlsl),
            b_mark(BackendKind::Msl),
            b_mark(BackendKind::Glsl),
            err_col
        );
    }

    out
}

fn render_summary_report(
    packs: &[PackRunResult],
    config: HarnessConfig,
    leniencies: &[PackLeniencies<'_>],
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Real-packs front-end summary (`{}`)\n",
        config.label()
    );

    if config.is_runtime_like() {
        let _ = writeln!(
            out,
            "- `IRIS_VERSION`: `{RUNTIME_IRIS_VERSION}` (strictly above every threshold across all 4 packs; highest is `11103` in Complementary `final.glsl`)."
        );
        let _ = writeln!(
            out,
            "- Mod prefixes placed in **not applicable**: `{}`.",
            MOD_PREFIXES.join("`, `")
        );
        let _ = writeln!(
            out,
            "- Engine-provided inputs/uniforms: `mc_chunkFade` (vertex input when `IRIS_FEATURE_FADE_VARIABLE` is active), `PerDrawUniforms` (`allow_undeclared`: `entityId`, `blockEntityId`, `currentRenderedItemId`, `entityColor`, `renderStage`), `DialectPolicy::force_compatibility_builtins = true`.\n"
        );
    }

    let _ = writeln!(out, "## Pack disposition summary\n");
    let _ = writeln!(
        out,
        "| Pack | Programs found | Disabled by pack | Not applicable | Needs tessellation | Compiled | Pass every step |"
    );
    let _ = writeln!(out, "|---|---:|---:|---:|---:|---:|---:|");
    let mut disp_totals = [0usize; 6];
    for pack in packs {
        let c = count_steps(pack);
        let found = pack.programs.len();
        let compiled = found.saturating_sub(c.disabled + c.not_applicable + c.needs_tessellation);
        let row = [
            found,
            c.disabled,
            c.not_applicable,
            c.needs_tessellation,
            compiled,
            c.passed_all,
        ];
        for (t, v) in disp_totals.iter_mut().zip(row) {
            *t += v;
        }
        let _ = writeln!(
            out,
            "| `{}` | {} | {} | {} | {} | {} | {} |",
            pack.name, row[0], row[1], row[2], row[3], row[4], row[5]
        );
    }
    let _ = writeln!(
        out,
        "| **Total** | **{}** | **{}** | **{}** | **{}** | **{}** | **{}** |\n",
        disp_totals[0],
        disp_totals[1],
        disp_totals[2],
        disp_totals[3],
        disp_totals[4],
        disp_totals[5]
    );

    if config == HarnessConfig::Profiles {
        let _ = writeln!(out, "## Profile definitions\n");
        for pack in packs {
            if let Some(note) = &pack.profile_note {
                let _ = writeln!(out, "- `{}`: {note}", pack.name);
            }
        }
        let _ = writeln!(out);
    }

    let _ = writeln!(out, "## Per-pack step breakdown (compiled programs)\n");
    let _ = writeln!(
        out,
        "| Pack | Compiled | Fail PP | Fail Lex/Parse | Fail Type-Check | Fail Lower | Fail Emit | Fail Naga Val | Fail Backends | Passed All | Panics | Hangs |"
    );
    let _ = writeln!(
        out,
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|"
    );

    let mut totals = [0usize; 11];
    for pack in packs {
        let c = count_steps(pack);
        let compiled = pack
            .programs
            .len()
            .saturating_sub(c.disabled + c.not_applicable + c.needs_tessellation);
        let row = [
            compiled,
            c.pp,
            c.lex_parse,
            c.type_check,
            c.lower,
            c.emit,
            c.naga_val,
            c.backends,
            c.passed_all,
            c.panics,
            c.hangs,
        ];
        for (t, v) in totals.iter_mut().zip(row) {
            *t += v;
        }
        let _ = writeln!(
            out,
            "| `{}` | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            pack.name,
            row[0],
            row[1],
            row[2],
            row[3],
            row[4],
            row[5],
            row[6],
            row[7],
            row[8],
            row[9],
            row[10]
        );
    }
    let _ = writeln!(
        out,
        "| **Total** | **{}** | **{}** | **{}** | **{}** | **{}** | **{}** | **{}** | **{}** | **{}** | **{}** | **{}** |\n",
        totals[0],
        totals[1],
        totals[2],
        totals[3],
        totals[4],
        totals[5],
        totals[6],
        totals[7],
        totals[8],
        totals[9],
        totals[10]
    );

    let _ = writeln!(
        out,
        "## Backend writer pass counts (among programs reaching emit/validation)\n"
    );
    let _ = writeln!(
        out,
        "| Pack | Reached Backends | SPV pass | HLSL pass | MSL pass | GLSL pass | All 4 pass |"
    );
    let _ = writeln!(out, "|---|---:|---:|---:|---:|---:|---:|");
    for pack in packs {
        let reached = pack
            .programs
            .iter()
            .filter(|p| !p.backend_results.is_empty())
            .count();
        let b_pass = |b: BackendKind| {
            pack.programs
                .iter()
                .filter(|p| matches!(p.backend_results.get(&b), Some(Ok(()))))
                .count()
        };
        let all4 = pack.programs.iter().filter(|p| p.passed_all()).count();
        let _ = writeln!(
            out,
            "| `{}` | {} | {} | {} | {} | {} | {} |",
            pack.name,
            reached,
            b_pass(BackendKind::Spv),
            b_pass(BackendKind::Hlsl),
            b_pass(BackendKind::Msl),
            b_pass(BackendKind::Glsl),
            all4
        );
    }
    let _ = writeln!(out);

    write_leniency_matrix(&mut out, packs, leniencies);
    write_panics_and_hangs(&mut out, packs);

    let groups = collect_cause_groups(packs);
    let _ = writeln!(
        out,
        "## Distinct failure causes across all packs ({} groups, most frequent first)\n",
        groups.len()
    );
    if groups.is_empty() {
        let _ = writeln!(out, "_No failures._\n");
    } else {
        for (i, g) in groups.iter().enumerate() {
            write_cause_group(&mut out, i + 1, g, true);
        }
    }

    out
}

fn write_pack_leniencies(out: &mut String, leniencies: &PackLeniencies<'_>) {
    let _ = writeln!(out, "## Dialect leniencies\n");
    let _ = writeln!(
        out,
        "| Leniency | Programs | Source files | First three locations |"
    );
    let _ = writeln!(out, "|---|---:|---:|---|");
    for rule in leniency_variants() {
        if let Some(stats) = leniencies.get(rule) {
            let examples = stats
                .examples
                .iter()
                .map(|warning| {
                    let loc = format_loc(&warning.file, warning.line, 0);
                    format!(
                        "`{}`: {}",
                        sanitize_cell(&sanitize_inline_code(&loc)),
                        sanitize_cell(&warning.message)
                    )
                })
                .collect::<Vec<_>>()
                .join("<br>");
            let _ = writeln!(
                out,
                "| `{rule:?}` | {} | {} | {examples} |",
                stats.programs,
                stats.files.len()
            );
        } else {
            let _ = writeln!(out, "| `{rule:?}` | 0 | 0 | |");
        }
    }
    let _ = writeln!(out);
}

fn write_leniency_matrix(
    out: &mut String,
    packs: &[PackRunResult],
    leniencies: &[PackLeniencies<'_>],
) {
    let _ = writeln!(out, "## Dialect leniencies by pack\n");
    let _ = writeln!(
        out,
        "Counts include compiler warnings from both passed and failed programs. Skipped programs contribute no diagnostics.\n"
    );
    let _ = write!(out, "| Leniency |");
    for pack in packs {
        let _ = write!(
            out,
            " `{}` |",
            sanitize_cell(&sanitize_inline_code(&pack.name))
        );
    }
    let _ = writeln!(out, "\n|---|{}", "---:|".repeat(packs.len()));
    for rule in leniency_variants() {
        let _ = write!(out, "| `{rule:?}` |");
        for stats in leniencies {
            let count = stats.get(rule).map_or(0, |s| s.programs);
            let _ = write!(out, " {count} |");
        }
        let _ = writeln!(out);
    }
    let _ = writeln!(out, "\nLeniencies with no observed warning in this run\n");
    for (pack, stats) in packs.iter().zip(leniencies) {
        let unused = leniency_variants()
            .filter(|&rule| !stats.contains_key(rule))
            .map(|rule| format!("`{rule:?}`"))
            .collect::<Vec<_>>()
            .join(", ");
        let unused = if unused.is_empty() { "none" } else { &unused };
        let _ = writeln!(out, "- `{}` — {unused}", sanitize_inline_code(&pack.name));
    }
    let _ = writeln!(out);
}

#[derive(Default)]
struct StepCounts {
    disabled: usize,
    not_applicable: usize,
    needs_tessellation: usize,
    pp: usize,
    lex_parse: usize,
    type_check: usize,
    lower: usize,
    emit: usize,
    naga_val: usize,
    backends: usize,
    passed_all: usize,
    panics: usize,
    hangs: usize,
}

fn count_steps(pack: &PackRunResult) -> StepCounts {
    let mut c = StepCounts::default();
    for p in &pack.programs {
        match p.step_reached {
            PipelineStep::DisabledByPack => c.disabled += 1,
            PipelineStep::NotApplicable => c.not_applicable += 1,
            PipelineStep::NeedsTessellation => c.needs_tessellation += 1,
            PipelineStep::Preprocess => c.pp += 1,
            PipelineStep::LexParse => c.lex_parse += 1,
            PipelineStep::TypeCheck => c.type_check += 1,
            PipelineStep::Lower => c.lower += 1,
            PipelineStep::Emit => c.emit += 1,
            PipelineStep::NagaValidate => c.naga_val += 1,
            PipelineStep::Backends => c.backends += 1,
            PipelineStep::PassedAll => c.passed_all += 1,
            PipelineStep::Panic => c.panics += 1,
            PipelineStep::Hang => c.hangs += 1,
        }
    }
    c
}

fn write_step_table(out: &mut String, pack: &PackRunResult) {
    let c = count_steps(pack);
    let compiled = pack
        .programs
        .len()
        .saturating_sub(c.disabled + c.not_applicable + c.needs_tessellation);
    let reached_lex_parse = compiled.saturating_sub(c.pp + c.panics + c.hangs);
    let reached_type_check = reached_lex_parse.saturating_sub(c.lex_parse);
    let reached_lower = reached_type_check.saturating_sub(c.type_check);
    let reached_emit = reached_lower.saturating_sub(c.lower);
    let reached_naga = reached_emit.saturating_sub(c.emit);
    let reached_backends = pack
        .programs
        .iter()
        .filter(|p| !p.backend_results.is_empty())
        .count();

    let _ = writeln!(out, "## Program counts by pipeline step\n");
    let _ = writeln!(out, "| Step | Stopped / skipped here | Passed this step |");
    let _ = writeln!(out, "|---|---:|---:|");
    let _ = writeln!(out, "| disabled by pack | {} | - |", c.disabled);
    let _ = writeln!(out, "| not applicable (mod) | {} | - |", c.not_applicable);
    let _ = writeln!(out, "| needs tessellation | {} | - |", c.needs_tessellation);
    let _ = writeln!(out, "| preprocess | {} | {} |", c.pp, reached_lex_parse);
    let _ = writeln!(
        out,
        "| lex/parse | {} | {} |",
        c.lex_parse, reached_type_check
    );
    let _ = writeln!(out, "| type-check | {} | {} |", c.type_check, reached_lower);
    let _ = writeln!(out, "| lower | {} | {} |", c.lower, reached_emit);
    let _ = writeln!(out, "| emit | {} | {} |", c.emit, reached_naga);
    let _ = writeln!(
        out,
        "| naga validation | {} | {} |",
        c.naga_val, reached_backends
    );
    for b in BackendKind::ALL {
        let pass = pack
            .programs
            .iter()
            .filter(|p| matches!(p.backend_results.get(&b), Some(Ok(()))))
            .count();
        let fail = pack
            .programs
            .iter()
            .filter(|p| matches!(p.backend_results.get(&b), Some(Err(_))))
            .count();
        let _ = writeln!(out, "| backend: {} | {} | {} |", b.label(), fail, pass);
    }
    let _ = writeln!(out, "| **passed all steps** | - | **{}** |", c.passed_all);
    let _ = writeln!(out, "| panic | {} | - |", c.panics);
    let _ = writeln!(out, "| hang (timeout) | {} | - |\n", c.hangs);
}

fn write_stage_standalone_table(out: &mut String, pack: &PackRunResult) {
    let mut skipped = 0usize;
    let mut pp_fail = 0usize;
    let mut parse_fail = 0usize;
    let mut parse_pass = 0usize;
    let mut panic_cnt = 0usize;
    for prog in &pack.programs {
        for st in &prog.stages {
            match st.step_reached {
                PipelineStep::DisabledByPack
                | PipelineStep::NotApplicable
                | PipelineStep::NeedsTessellation => skipped += 1,
                PipelineStep::Preprocess => pp_fail += 1,
                PipelineStep::LexParse => parse_fail += 1,
                PipelineStep::Panic => panic_cnt += 1,
                _ => parse_pass += 1,
            }
        }
    }
    let _ = writeln!(
        out,
        "## Per-stage standalone (`preprocess_stage` -> `parse_stage_with_dialect`)\n"
    );
    let _ = writeln!(out, "| Outcome | Stages |");
    let _ = writeln!(out, "|---|---:|");
    let _ = writeln!(
        out,
        "| Skipped (disabled / not applicable / tess) | {skipped} |"
    );
    let _ = writeln!(out, "| Failed `preprocess_stage` | {pp_fail} |");
    let _ = writeln!(out, "| Failed `parse_stage_with_dialect` | {parse_fail} |");
    let _ = writeln!(out, "| Passed `parse_stage_with_dialect` | {parse_pass} |");
    let _ = writeln!(out, "| Panicked | {panic_cnt} |\n");
}

fn write_panics_and_hangs(out: &mut String, packs: &[PackRunResult]) {
    let mut entries = Vec::new();
    for pack in packs {
        for prog in &pack.programs {
            if matches!(prog.step_reached, PipelineStep::Panic | PipelineStep::Hang)
                && let Some(err) = &prog.first_error
            {
                entries.push((
                    pack.name.as_str(),
                    prog.name.as_str(),
                    prog.step_reached.label(),
                    err.responsible,
                    err.message.as_str(),
                ));
            }
            for st in &prog.stages {
                if st.step_reached == PipelineStep::Panic
                    && let Some(err) = &st.first_error
                {
                    entries.push((
                        pack.name.as_str(),
                        st.rel_path.as_str(),
                        "stage-panic",
                        err.responsible,
                        err.message.as_str(),
                    ));
                }
            }
        }
    }
    let _ = writeln!(out, "## Panics and Hangs\n");
    if entries.is_empty() {
        let _ = writeln!(out, "_None._\n");
    } else {
        let _ = writeln!(out, "| Pack | Program/Stage | Kind | Where | Message |");
        let _ = writeln!(out, "|---|---|---|---|---|");
        for (pack, prog, kind, resp, msg) in entries {
            let _ = writeln!(
                out,
                "| `{pack}` | `{prog}` | **{kind}** | `{resp}` | {} |",
                sanitize_cell(&truncate(msg, 180))
            );
        }
        let _ = writeln!(out);
    }
}

fn collect_cause_groups(packs: &[PackRunResult]) -> Vec<CauseGroup> {
    let mut map: BTreeMap<CauseKey, CauseGroup> = BTreeMap::new();
    let mut file_cache: BTreeMap<std::path::PathBuf, Vec<String>> = BTreeMap::new();

    for pack in packs {
        for prog in &pack.programs {
            if let Some(err) = &prog.first_error {
                record_cause(&mut map, &mut file_cache, pack, &prog.name, err);
            }
            // Record additional failing backends separately when multiple backends fail on one program.
            for b in BackendKind::ALL {
                if let Some(Err(err)) = prog.backend_results.get(&b) {
                    let already_primary = prog
                        .first_error
                        .as_ref()
                        .is_some_and(|e| e.backend == Some(b));
                    if !already_primary {
                        record_cause(&mut map, &mut file_cache, pack, &prog.name, err);
                    }
                }
            }
        }
    }

    let mut groups: Vec<CauseGroup> = map.into_values().collect();
    groups.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.key.cmp(&b.key)));
    groups
}

fn record_cause(
    map: &mut BTreeMap<CauseKey, CauseGroup>,
    file_cache: &mut BTreeMap<std::path::PathBuf, Vec<String>>,
    pack: &PackRunResult,
    program_name: &str,
    err: &FailureDetail,
) {
    let code_str = err
        .code
        .map_or_else(|| "None".to_owned(), |c: DiagCode| format!("{c:?}"));
    // Keep undeclared identifier/function names verbatim so distinct missing symbols stay separate.
    let template = if err.code == Some(DiagCode::UndeclaredIdentifier) {
        err.message.split_whitespace().collect::<Vec<_>>().join(" ")
    } else {
        normalize_message(&err.message)
    };
    let key = CauseKey {
        step: err.step,
        backend: err.backend,
        code: code_str,
        template,
    };

    let entry = map.entry(key.clone()).or_insert_with(|| {
        let glsl_line = lookup_glsl_line(file_cache, &pack.shaders_root, &err.file, err.line);
        CauseGroup {
            key,
            count: 0,
            per_pack: BTreeMap::new(),
            example: CauseExample {
                pack: pack.name.clone(),
                program: program_name.to_owned(),
                stage: err.stage,
                file: err.file.clone(),
                line: err.line,
                column: err.column,
                glsl_line,
                message: err.message.clone(),
                responsible: err.responsible,
            },
        }
    });
    entry.count += 1;
    *entry.per_pack.entry(pack.name.clone()).or_insert(0) += 1;
}

fn write_cause_group(out: &mut String, rank: usize, g: &CauseGroup, show_pack_breakdown: bool) {
    let step_label = match g.key.backend {
        Some(b) => format!("{}:{}", g.key.step.label(), b.label()),
        None => g.key.step.label().to_owned(),
    };
    let _ = writeln!(
        out,
        "### {rank}. [{count}x] `{step_label}` / `{code}` — `{template}`",
        count = g.count,
        code = g.key.code,
        template = truncate(&g.key.template, 140),
    );
    let ex = &g.example;
    let stage_str = ex.stage.map_or("unknown", stage_short);
    let _ = writeln!(
        out,
        "- **Responsible:** `{}` (step `{}`, stage `{}`)",
        ex.responsible, step_label, stage_str
    );
    if show_pack_breakdown {
        let parts: Vec<String> = g
            .per_pack
            .iter()
            .map(|(p, c)| format!("`{p}`: {c}"))
            .collect();
        let _ = writeln!(out, "- **By pack:** {}", parts.join(", "));
    }
    let loc = format_loc(&ex.file, ex.line, ex.column);
    let _ = writeln!(
        out,
        "- **Example:** pack `{}`, program `{}`, at `{}`",
        ex.pack, ex.program, loc
    );
    if !ex.glsl_line.is_empty() {
        let _ = writeln!(out, "- **GLSL:** `{}`", sanitize_inline_code(&ex.glsl_line));
    }
    let _ = writeln!(
        out,
        "- **Message:** `{}`\n",
        sanitize_inline_code(&ex.message)
    );
}

fn lookup_glsl_line(
    cache: &mut BTreeMap<std::path::PathBuf, Vec<String>>,
    shaders_root: &Path,
    file: &str,
    line: u32,
) -> String {
    if file.is_empty() || line == 0 {
        return String::new();
    }
    let path = shaders_root.join(file);
    let lines = cache.entry(path.clone()).or_insert_with(|| {
        if path.is_file() {
            read_text_lossy(&path).lines().map(str::to_owned).collect()
        } else {
            Vec::new()
        }
    });
    lines
        .get(line.saturating_sub(1) as usize)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

fn normalize_message(msg: &str) -> String {
    let mut out = String::with_capacity(msg.len());
    let chars: Vec<char> = msg.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '`'
            || (ch == '\''
                && out
                    .chars()
                    .last()
                    .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_'))
        {
            let quote = ch;
            i += 1;
            let start = i;
            while i < chars.len() && chars[i] != quote {
                i += 1;
            }
            let inner: String = chars[start..i].iter().collect();
            if i < chars.len() {
                i += 1;
            }
            // Keep short punctuation/keyword tokens verbatim so parser messages stay readable.
            if inner.len() <= 2 || is_glsl_keyword_or_punct(&inner) {
                out.push(quote);
                out.push_str(&inner);
                out.push(quote);
            } else {
                out.push(quote);
                out.push_str("<id>");
                out.push(quote);
            }
            continue;
        }
        if ch.is_ascii_digit() {
            let prev_is_ident = out
                .chars()
                .last()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                i += 1;
            }
            if prev_is_ident {
                for &c in &chars[start..i] {
                    out.push(c);
                }
            } else {
                out.push_str("<N>");
            }
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_glsl_keyword_or_punct(s: &str) -> bool {
    matches!(
        s,
        "void"
            | "bool"
            | "int"
            | "uint"
            | "float"
            | "double"
            | "vec2"
            | "vec3"
            | "vec4"
            | "ivec2"
            | "ivec3"
            | "ivec4"
            | "uvec2"
            | "uvec3"
            | "uvec4"
            | "bvec2"
            | "bvec3"
            | "bvec4"
            | "mat2"
            | "mat3"
            | "mat4"
            | "in"
            | "out"
            | "inout"
            | "uniform"
            | "const"
            | "layout"
            | "struct"
            | "buffer"
            | "shared"
            | "varying"
            | "attribute"
            | "main"
            | "EOF"
            | "if"
            | "else"
            | "for"
            | "while"
            | "switch"
            | "case"
            | "return"
            | "discard"
            | "set"
            | "binding"
    )
}

fn stage_short(stage: StageKind) -> &'static str {
    match stage {
        StageKind::Vertex => "vsh",
        StageKind::TessControl => "tcs",
        StageKind::TessEvaluation => "tes",
        StageKind::Geometry => "gsh",
        StageKind::Fragment => "fsh",
        StageKind::Compute => "csh",
    }
}

pub(crate) fn format_loc(file: &str, line: u32, col: u32) -> String {
    if file.is_empty() {
        "<no-file>".to_owned()
    } else if line > 0 && col > 0 {
        format!("{file}:{line}:{col}")
    } else if line > 0 {
        format!("{file}:{line}")
    } else {
        file.to_owned()
    }
}

pub(crate) fn sanitize_cell(s: &str) -> String {
    s.replace('|', "\\|").replace(['\n', '\r'], " ")
}

pub(crate) fn sanitize_inline_code(s: &str) -> String {
    s.replace('`', "'").replace(['\n', '\r'], " ")
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push_str("...");
        out
    }
}

#[test]
fn leniency_summary_counts_programs_and_files_and_caps_unique_examples() {
    let rule = DialectLeniency::FixedBuiltinArrayExtent;
    let warning = |file: &str, line| Diagnostic {
        file: file.to_owned(),
        line,
        ..Diagnostic::new(
            sunrise_glsl_front::diag::Severity::Warning,
            DiagCode::DialectLeniency(rule),
            None,
            None,
            None,
            "using an implementation limit",
        )
    };
    let first = [
        warning("a.glsl", 1),
        warning("a.glsl", 1),
        warning("b.glsl", 2),
    ];
    let second = [
        warning("a.glsl", 4),
        warning("b.glsl", 2),
        warning("c.glsl", 3),
    ];
    let summary = summarize_leniencies([first.as_slice(), second.as_slice()]);
    let stats = &summary[&rule];
    assert_eq!(stats.programs, 2);
    assert_eq!(stats.files, HashSet::from(["a.glsl", "b.glsl", "c.glsl"]));
    let locations: Vec<_> = stats
        .examples
        .iter()
        .map(|d| (d.file.as_str(), d.line))
        .collect();
    assert_eq!(locations, [("a.glsl", 1), ("b.glsl", 2), ("a.glsl", 4)]);
}
