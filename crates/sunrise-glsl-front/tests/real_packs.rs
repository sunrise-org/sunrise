#[allow(dead_code)]
#[path = "support/backends.rs"]
mod backends;
#[path = "real_packs/pack_env.rs"]
mod pack_env;
#[path = "real_packs/report.rs"]
mod report;
#[path = "real_packs/runner.rs"]
mod runner;
#[path = "real_packs/strict_probe.rs"]
mod strict_probe;

use std::path::PathBuf;
use std::time::Instant;

use pack_env::{HarnessConfig, ProgramFilter};

const DEFAULT_BARE_REPORT_DIR: &str = "../../target/glsl-front-real-packs";
const DEFAULT_RUNTIME_REPORT_DIR: &str = "../../target/glsl-front-real-packs/runtime";
const DEFAULT_PROFILES_REPORT_DIR: &str = "../../target/glsl-front-real-packs/profiles";

#[test]
#[ignore = "runs external shader packs from SUNRISE_TEST_SHADER_PACKS"]
fn real_shader_packs() {
    let packs_root = PathBuf::from(
        std::env::var("SUNRISE_TEST_SHADER_PACKS")
            .expect("set SUNRISE_TEST_SHADER_PACKS to a folder containing extracted shader packs"),
    );
    let config = HarnessConfig::from_env();
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let report_dir = std::env::var("SUNRISE_REAL_PACKS_OUT")
        .or_else(|_| std::env::var("SUNRISE_REAL_PACKS_REPORT_DIR"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| match config {
            HarnessConfig::Bare => manifest_dir.join(DEFAULT_BARE_REPORT_DIR),
            HarnessConfig::Runtime => manifest_dir.join(DEFAULT_RUNTIME_REPORT_DIR),
            HarnessConfig::Profiles => manifest_dir.join(DEFAULT_PROFILES_REPORT_DIR),
        });
    let filter = ProgramFilter::from_env();
    let dump_cfg = runner::DumpConfig::from_env(&report_dir);
    let strict_probe = std::env::var("SUNRISE_REAL_PACKS_STRICT_PROBE").as_deref() == Ok("1");

    let mut packs = pack_env::discover_packs(&packs_root, config);
    if let Some(ref flt) = filter {
        packs.retain_mut(|p| flt.filter_pack(p));
    }
    assert!(
        !packs.is_empty(),
        "no matching shader packs found under {}",
        packs_root.display()
    );

    let total_start = Instant::now();
    let mut all_results = Vec::with_capacity(packs.len());

    for pack in &packs {
        let pack_start = Instant::now();
        let pack_result = runner::run_pack(pack, config, dump_cfg.as_ref(), strict_probe);
        let elapsed = pack_start.elapsed();
        let disabled = pack_result
            .programs
            .iter()
            .filter(|p| p.is_disabled())
            .count();
        let not_app = pack_result
            .programs
            .iter()
            .filter(|p| p.is_not_applicable())
            .count();
        let tess = pack_result
            .programs
            .iter()
            .filter(|p| p.needs_tessellation())
            .count();
        let compiled = pack_result
            .programs
            .len()
            .saturating_sub(disabled + not_app + tess);
        let passed = pack_result
            .programs
            .iter()
            .filter(|p| p.passed_all())
            .count();
        let panics = pack_result
            .programs
            .iter()
            .filter(|p| p.has_panic())
            .count();
        let hangs = pack_result.programs.iter().filter(|p| p.has_hang()).count();
        println!(
            "[{}:{}] found={} disabled={} not_app={} tess={} compiled={} passed_all={} panics={} hangs={} ({:.2}s)",
            config.label(),
            pack.name,
            pack_result.programs.len(),
            disabled,
            not_app,
            tess,
            compiled,
            passed,
            panics,
            hangs,
            elapsed.as_secs_f64()
        );
        all_results.push(pack_result);
    }

    report::write_reports(&report_dir, config, &all_results, strict_probe)
        .expect("failed to write real-packs markdown reports");
    if config == HarnessConfig::Runtime && filter.is_none() {
        verify_sample_vertex_wiring(&all_results);
    }
    println!(
        "Wrote {} reports to {} in {:.2}s",
        config.label(),
        report_dir.display(),
        total_start.elapsed().as_secs_f64()
    );
}

fn verify_sample_vertex_wiring(results: &[runner::PackRunResult]) {
    let samples: &[(&str, &str, &str, &[&str])] = &[
        (
            "terrain",
            "ComplementaryReimagined_r5.9.3",
            "world0/gbuffers_terrain",
            &[
                "Location(0):in_pos",
                "Location(1):in_color",
                "Location(2):in_uv0",
                "Location(3):in_uv1",
                "Location(4):in_uv2",
                "Location(5):in_normal",
                "Location(6):mc_Entity",
                "Location(7):mc_midTexCoord",
                "Location(8):at_tangent",
                "Location(9):at_midBlock",
                "Location(10):at_velocity",
                "Location(11):in_chunk_fade",
            ],
        ),
        (
            "entity",
            "BSL_v10.1.8",
            "world0/gbuffers_entities",
            &[
                "Location(0):in_pos",
                "Location(1):in_color",
                "Location(2):in_uv0",
                "Location(3):in_uv1",
                "Location(4):in_uv2",
                "Location(5):in_normal",
                "Location(6):mc_Entity",
                "Location(7):mc_midTexCoord",
                "Location(8):at_tangent",
                "Location(9):at_midBlock",
                "Location(10):at_velocity",
            ],
        ),
        (
            "full-screen",
            "BSL_v10.1.8",
            "world0/composite",
            &["BuiltIn(VertexIndex):gl_VertexIndex"],
        ),
        (
            "line",
            "ComplementaryReimagined_r5.9.3",
            "world0/gbuffers_line",
            &[
                "Location(0):in_pos",
                "Location(1):in_color",
                "Location(5):in_normal",
            ],
        ),
    ];

    for &(kind, pack_name, prog_name, expected) in samples {
        let pack = results
            .iter()
            .find(|p| p.name == pack_name)
            .unwrap_or_else(|| panic!("sample pack `{pack_name}` not found"));
        let prog = pack
            .programs
            .iter()
            .find(|p| p.name == prog_name)
            .unwrap_or_else(|| panic!("sample program `{pack_name}/{prog_name}` not found"));
        assert!(
            prog.passed_all(),
            "sample {kind} program `{pack_name}/{prog_name}` failed: {:?}",
            prog.first_error
        );
        println!(
            "[wiring:{kind}] {pack_name} {prog_name} -> {:?}",
            prog.vertex_entry_args
        );
        for req in expected {
            assert!(
                prog.vertex_entry_args.iter().any(|a| a == req),
                "sample {kind} program `{pack_name}/{prog_name}` missing entry-point arg `{req}`; got {:?}",
                prog.vertex_entry_args
            );
        }
    }
}
