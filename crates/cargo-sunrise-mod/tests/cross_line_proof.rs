//! One mod, a native part and some content (`tools/fixtures/cross-line-proof`), is built against this
//! run's SDK for the game line this tree implements, and the game loads and runs both halves:
//!
//! - the native part: `register` finds the content's block and attaches the part that ticks it;
//! - the content: once the game has resolved its registries, the item and the recipe are in it.
//!
//! Then the same installation is started again with its build record naming another game build, as
//! the installation of a mod built on another line would, and the game must refuse it by mod name
//! before any of its code runs. Nothing here names the line: the fixture takes the game line and the
//! SDK commit of the starter project this run's SDK pins, so the same test proves each line it is
//! run on (26.3 now, 26.4 once `VERSION_ID` is).
//!
//! `crates/sunrise-mod-package/tests/cross_line_proof.rs` reads the same fixture without an SDK.
#[path = "support/own_sdk.rs"]
mod own_sdk;

use own_sdk::{OwnSdkScratch, copy_dir, passed, record, server_profile, write_file};
use std::{
    fs,
    path::{Path, PathBuf},
};
use sunrise_mod_package::Package;

const ATTACHED: &str = "cross_line_proof part attached to cross_line_proof:ticker";
const LOADED: &str = "cross_line_proof content item=true recipe=true";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/fixtures/cross-line-proof")
}

#[test]
#[ignore = "daily"]
fn a_mod_built_for_the_running_line_runs_and_the_same_install_of_another_build_is_refused() {
    let resources = server_profile();
    let scratch = OwnSdkScratch::new();
    let root = scratch.root();

    // A starter project pins this run's SDK. The fixture takes its game line and commit, so it is
    // built for the line the SDK is, whichever line that is.
    scratch.tool(root, &["new", "pin_probe", "--template", "native"]);
    let pinned = Package::read(&root.join("pin_probe"))
        .unwrap()
        .manifest
        .native
        .expect("a native starter project");
    let project = root.join("cross_line_proof");
    copy_dir(&fixture(), &project);
    let manifest = project.join("sunrise-mod.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    assert!(
        text.contains("game = \"GAME\"") && text.contains("sunrise = \"HEAD\""),
        "the fixture's [native] has lost its placeholders:\n{text}"
    );
    fs::write(
        &manifest,
        text.replace("game = \"GAME\"", &format!("game = \"{}\"", pinned.game))
            .replace(
                "sunrise = \"HEAD\"",
                &format!("sunrise = \"{}\"", pinned.sunrise),
            ),
    )
    .unwrap();

    // The package the tool writes is for this line and carries the content, not the source.
    scratch.tool(&project, &["build"]);
    let package = project.join("target/sunrise-mod/cross_line_proof.smod");
    let built = Package::read(&package).unwrap();
    assert_eq!(built.manifest.native.as_ref().unwrap().game, pinned.game);
    for file in [
        "data/cross_line_proof/sunrise/block/ticker.json",
        "data/cross_line_proof/sunrise/item/token.json",
        "data/cross_line_proof/recipe/token.json",
    ] {
        assert!(
            Package::entry(&package, file, 4096).unwrap().is_some(),
            "{file} is not in the package"
        );
    }
    assert_eq!(
        Package::entry(&package, "native/src/lib.rs", 4096).unwrap(),
        None,
        "the package carries the mod's source"
    );

    // On the line it was built for, the game loads both halves.
    let (app, _) = scratch.stage_dedicated_app("line", &project, &[], &["--initSettings"]);
    let rows = record(&app)["libraries"].as_array().unwrap().len();
    assert_eq!(rows, 1, "one library row, the fixture's");
    let game_dir = root.join("game");
    write_file(&game_dir.join("eula.txt"), "eula=true\n");
    let args = ["--nogui", "--port", "0"];
    let stdout = passed(scratch.start_dedicated(&app, &game_dir, &resources, &args));
    for marker in [ATTACHED, LOADED] {
        assert!(
            stdout.lines().any(|line| line == marker),
            "expected `{marker}` in the game's output:\n{stdout}"
        );
    }

    // The same installation with its build record naming another game build: the library of a mod
    // built on another line. It is refused by mod name, with what to do, before its code runs.
    let foreign = root.join("builds/another-build");
    copy_dir(&app, &foreign);
    let mut rewritten = record(&foreign);
    let mut other_build = String::new();
    for row in rewritten["libraries"].as_array_mut().unwrap() {
        let identity = row["identity"].as_str().unwrap().to_owned();
        let (build, rest) = identity.split_once(' ').expect("a build identity");
        other_build = if build.starts_with('b') { "c" } else { "b" }.repeat(build.len());
        row["identity"] = format!("{other_build} {rest}").into();
    }
    assert!(!other_build.is_empty());
    fs::write(foreign.join("native-mods.json"), rewritten.to_string()).unwrap();
    let refused = scratch.start_dedicated(&foreign, &game_dir, &resources, &args);
    let stdout = String::from_utf8_lossy(&refused.stdout);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused.status.success(),
        "the game started a library built for another game build:\n{stdout}\n{stderr}"
    );
    for words in [
        "refusing native startup",
        "mod cross_line_proof",
        "incompatible build identity",
        other_build.as_str(),
        "built for another game build",
        "cargo sunrise-mod pin",
    ] {
        assert!(stderr.contains(words), "no `{words}` in:\n{stderr}");
    }
    assert!(
        !stdout.contains(ATTACHED) && !stdout.contains(LOADED),
        "the refused mod's code ran:\n{stdout}"
    );
}
