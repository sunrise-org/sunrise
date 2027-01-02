use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};

use sunrise_glsl_front::compile_program;
use sunrise_glsl_front::diag::{DiagCode, Diagnostic, DialectLeniency, Severity};
use sunrise_glsl_front::env::ProgramInput;
use sunrise_glsl_front::pp::DialectPolicy;

use crate::pack_env::{HarnessConfig, dialect_policy};
use crate::report::{format_loc, sanitize_cell, sanitize_inline_code};
use crate::runner::{PackRunResult, panic_message};

struct Switch {
    name: &'static str,
    warning: DialectLeniency,
    disable: fn(&mut DialectPolicy) -> bool,
}

macro_rules! switches {
    ($($field:ident => $warning:ident),+ $(,)?) => {
        [$(Switch {
            name: stringify!($field),
            warning: DialectLeniency::$warning,
            disable: |dialect| std::mem::take(&mut dialect.$field),
        }),+]
    };
}

const SWITCHES: [Switch; 15] = switches![
    allow_undeclared_extension_builtins => UndeclaredExtensionBuiltin,
    force_compatibility_builtins => ForcedCompatibilityBuiltin,
    allow_compute_compatibility_state => ComputeCompatibilityState,
    allow_shared_packed_as_std140 => SharedPackedAsStd140,
    allow_fixed_builtin_array_extents => FixedBuiltinArrayExtent,
    allow_non_fragment_texture_bias => NonFragmentTextureBias,
    allow_dynamic_texture_offsets => DynamicTextureOffset,
    allow_dynamic_gather_component => DynamicGatherComponent,
    allow_float_in_if => FloatInIf,
    allow_legacy_octal => LegacyOctal,
    lenient_conditionals => LenientPreprocessor,
    allow_loose_declaration_syntax => LooseDeclarationSyntax,
    allow_unlinked_unreachable_varyings => UnlinkedUnreachableVarying,
    allow_wrong_stage_builtin_in_unreachable_functions => WrongStageBuiltinInUnreachableFunction,
    allow_non_finite_const_fallback => NonFiniteConstFallback,
];

pub fn leniency_variants() -> impl Iterator<Item = &'static DialectLeniency> {
    SWITCHES.iter().map(|switch| &switch.warning)
}

#[derive(Clone, Debug)]
enum Outcome {
    Accepted,
    Rejected(Vec<Diagnostic>),
    Panicked(String),
}

#[derive(Clone, Debug)]
pub struct ProbeResults {
    single: [Outcome; SWITCHES.len()],
    full: Outcome,
}

pub fn run(input: &ProgramInput<'_>) -> ProbeResults {
    let mut env = input.env.clone();
    let mut compile = |dialect| {
        env.dialect = dialect;
        let candidate = ProgramInput {
            env: &env,
            ..*input
        };
        match catch_unwind(AssertUnwindSafe(|| compile_program(&candidate))) {
            Ok(Ok(_)) => Outcome::Accepted,
            Ok(Err(mut error)) => {
                error.diagnostics.retain(|d| d.severity == Severity::Error);
                Outcome::Rejected(error.diagnostics)
            }
            Err(payload) => Outcome::Panicked(panic_message(&payload)),
        }
    };
    let single = std::array::from_fn(|index| {
        let mut dialect = input.env.dialect.clone();
        (SWITCHES[index].disable)(&mut dialect);
        compile(dialect)
    });
    ProbeResults {
        single,
        full: compile(DialectPolicy::strict()),
    }
}

#[derive(Default)]
struct Counts {
    consistent: usize,
    warn_only: usize,
    error_only: usize,
    neither: usize,
    panicked: usize,
}

pub fn write_report(out: &mut String, packs: &[PackRunResult], config: HarnessConfig) {
    let _ = writeln!(out, "## Strict-policy probes\n");
    let _ = writeln!(
        out,
        "Each compile accepted by the baseline is retried with one switch off and with `DialectPolicy::strict()`. The probes compare compiler acceptance. Backend writers only run for the baseline. Skipped and baseline-rejected programs are excluded.\n"
    );
    let _ = writeln!(out, "| Switch | Leniency warning | Baseline switch |");
    let _ = writeln!(out, "|---|---|---|");
    for switch in &SWITCHES {
        let enabled = (switch.disable)(&mut dialect_policy(config));
        let _ = writeln!(
            out,
            "| `{}` | `{:?}` | {} |",
            switch.name,
            switch.warning,
            if enabled { "on" } else { "off" }
        );
    }
    for pack in packs {
        let _ = writeln!(out, "\n### `{}`\n", sanitize_inline_code(&pack.name));
        let _ = writeln!(
            out,
            "| Switch | Consistent (warned and rejected) | Warn only | Error only | Neither | Panicked |"
        );
        let _ = writeln!(out, "|---|---:|---:|---:|---:|---:|");
        let mut details = String::new();
        for (index, switch) in SWITCHES.iter().enumerate() {
            let mut counts = Counts::default();
            for program in &pack.programs {
                let Some(probe) = &program.strict_probe else {
                    continue;
                };
                let warnings: Vec<_> = program
                    .leniency_warnings
                    .iter()
                    .filter(|d| d.code == DiagCode::DialectLeniency(switch.warning))
                    .collect();
                match (&probe.single[index], warnings.is_empty()) {
                    (Outcome::Accepted, true) => counts.neither += 1,
                    (Outcome::Rejected(_), false) => counts.consistent += 1,
                    (Outcome::Accepted, false) => {
                        counts.warn_only += 1;
                        write_detail(
                            &mut details,
                            &program.name,
                            switch.name,
                            "warn_only",
                            warnings,
                        );
                    }
                    (Outcome::Rejected(errors), true) => {
                        counts.error_only += 1;
                        write_detail(
                            &mut details,
                            &program.name,
                            switch.name,
                            "error_only",
                            errors,
                        );
                    }
                    (Outcome::Panicked(message), _) => {
                        counts.panicked += 1;
                        write_panic(&mut details, &program.name, switch.name, message);
                    }
                }
            }
            let Counts {
                consistent,
                warn_only,
                error_only,
                neither,
                panicked,
            } = counts;
            println!(
                "STRICT_PROBE {} {} consistent={consistent} warn_only={warn_only} error_only={error_only} neither={neither}",
                pack.name.escape_debug(),
                switch.name
            );
            let _ = writeln!(
                out,
                "| `{}` | {consistent} | {warn_only} | {error_only} | {neither} | {panicked} |",
                switch.name
            );
        }
        write_full_strict(out, &mut details, pack);
        if !details.is_empty() {
            let _ = writeln!(out, "\n| Program | Probe | Outcome | Diagnostic |");
            let _ = writeln!(out, "|---|---|---|---|");
            out.push_str(&details);
        }
    }
}

fn write_full_strict(out: &mut String, details: &mut String, pack: &PackRunResult) {
    let mut codes = BTreeMap::new();
    let mut accepted = 0;
    let mut rejected = 0;
    let mut unwarned = 0;
    let mut panicked = 0;
    for program in &pack.programs {
        let Some(probe) = &program.strict_probe else {
            continue;
        };
        match &probe.full {
            Outcome::Accepted => accepted += 1,
            Outcome::Rejected(errors) => {
                rejected += 1;
                for code in errors
                    .iter()
                    .map(|d| format!("{:?}", d.code))
                    .collect::<BTreeSet<_>>()
                {
                    *codes.entry(code).or_insert(0) += 1;
                }
                if program.leniency_warnings.is_empty() {
                    unwarned += 1;
                    write_detail(details, &program.name, "full strict", "error_only", errors);
                }
            }
            Outcome::Panicked(message) => {
                panicked += 1;
                write_panic(details, &program.name, "full strict", message);
            }
        }
    }
    let _ = writeln!(
        out,
        "\nFull strict accepted **{accepted}**, rejected **{rejected}**, and panicked on **{panicked}** programs. Rejected programs without a baseline leniency warning: **{unwarned}**.\n"
    );
    if !codes.is_empty() {
        let _ = writeln!(
            out,
            "| Full-strict error code | Rejected programs |\n|---|---:|"
        );
        for (code, programs) in codes {
            let _ = writeln!(out, "| `{code}` | {programs} |");
        }
    }
}

fn write_detail<'a>(
    out: &mut String,
    program: &str,
    probe: &str,
    outcome: &str,
    diagnostics: impl IntoIterator<Item = &'a Diagnostic>,
) {
    let mut any = false;
    for d in diagnostics {
        any = true;
        let loc = sanitize_cell(&sanitize_inline_code(&format_loc(&d.file, d.line, 0)));
        let detail = format!("`{:?}` at `{loc}`: {}", d.code, sanitize_cell(&d.message));
        write_detail_row(out, program, probe, outcome, &detail);
    }
    if !any {
        write_detail_row(out, program, probe, outcome, "No diagnostic returned");
    }
}

fn write_panic(out: &mut String, program: &str, probe: &str, message: &str) {
    write_detail_row(out, program, probe, "panic", &sanitize_cell(message));
}

fn write_detail_row(out: &mut String, program: &str, probe: &str, outcome: &str, detail: &str) {
    let program = sanitize_cell(&sanitize_inline_code(program));
    let _ = writeln!(out, "| `{program}` | `{probe}` | {outcome} | {detail} |");
}

#[test]
fn switches_disable_all_leniencies_in_the_runtime_policy() {
    let mut runtime = dialect_policy(HarnessConfig::Runtime);
    assert!(runtime.force_compatibility_builtins && runtime.lenient_conditionals);
    for switch in &SWITCHES {
        assert_eq!(
            (switch.disable)(&mut runtime),
            switch.warning != DialectLeniency::LegacyOctal
        );
    }
    let mut strict = DialectPolicy::strict();
    for switch in &SWITCHES {
        assert!(!(switch.disable)(&mut strict), "{}", switch.name);
    }
    strict.preserve_block_comments = true;
    assert_eq!(runtime, strict);
}
