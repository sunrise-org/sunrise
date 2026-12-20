//! The cross-line proof fixture (`tools/fixtures/cross-line-proof`) is one mod made once per game line.
//! This reads it as the package the game reads, with no SDK and no build:
//!
//! - made for the line the game implements (`sunrise_core::version::VERSION_ID`, whatever it is on this
//!   branch), its native manifest and its content load: the block its native part ticks, the item and
//!   the recipe;
//! - made for another line, it is the same mod with that line in `[native] game`, and a manifest that
//!   declares one line at the top level and another in `[native]` is refused, naming both.
//!
//! A package's top-level `game` field is the game's package line check (`feat/smod-content-game-line-check`).
//! A tree without it refuses the field as unknown, which is a refusal too, so the last test holds on either
//! side of that change and says which side it ran on; it does not call anything the change adds. The
//! daily's `cross_line_proof` in `cargo-sunrise-mod` builds the fixture against the run's SDK and proves
//! the native build line.
use std::{
    fs,
    path::{Path, PathBuf},
};
use sunrise_core::version::VERSION_ID;
use sunrise_mod_package::{Content, Manifest, Package};

/// A 40-hex SDK commit: any, for a package that is read and not built.
const PIN: &str = "0123456789abcdef0123456789abcdef01234567";

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/fixtures/cross-line-proof")
}

/// Every file under `dir`, relative, sorted.
fn files(dir: &Path) -> Vec<PathBuf> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.push(path.strip_prefix(root).unwrap().to_owned());
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// A line that is not `VERSION_ID`: the next minor of a `major.minor[.patch]` line.
fn other_line() -> String {
    let mut parts = VERSION_ID.split('.');
    let major = parts.next().expect("a major version");
    let minor: u32 = parts
        .next()
        .and_then(|minor| minor.parse().ok())
        .expect("a numeric minor version");
    format!("{major}.{}", minor + 1)
}

/// A copy of the fixture made for `line`, as the daily's proof makes it for the SDK it builds with:
/// the manifest's `GAME` and `HEAD` filled in, every other file as it is.
fn made_for(line: &str, into: &Path) -> PathBuf {
    let dir = into.join(format!("made-for-{line}"));
    for file in files(&fixture()) {
        let to = dir.join(&file);
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(fixture().join(&file), to).unwrap();
    }
    let manifest = dir.join("sunrise-mod.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    assert!(
        text.contains("game = \"GAME\"") && text.contains("sunrise = \"HEAD\""),
        "the fixture's [native] has lost its placeholders:\n{text}"
    );
    let text = text
        .replace("game = \"GAME\"", &format!("game = \"{line}\""))
        .replace("sunrise = \"HEAD\"", &format!("sunrise = \"{PIN}\""));
    fs::write(manifest, text).unwrap();
    dir
}

#[test]
fn other_line_is_another_line() {
    let other = other_line();
    assert_ne!(other, VERSION_ID);
    assert!(sunrise_mod_package::manifest::game(&other));
}

#[test]
fn the_fixture_names_no_game_line_of_its_own() {
    // One tree builds the fixture for every line: a line written into it would be the line it is
    // proven on, and the proof would pass on that line alone.
    for file in files(&fixture()) {
        let text = fs::read_to_string(fixture().join(&file)).unwrap();
        assert!(
            !text.contains(VERSION_ID),
            "{} names the game line {VERSION_ID}: the tests fill the line in, the fixture does not know it",
            file.display()
        );
    }
}

#[test]
fn the_fixture_loads_on_the_line_the_game_implements() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = made_for(VERSION_ID, scratch.path());
    let package = Package::read(&dir).unwrap_or_else(|e| panic!("{e}"));
    let manifest = &package.manifest;
    assert_eq!(manifest.id, "cross_line_proof");
    let native = manifest
        .native
        .as_ref()
        .expect("the fixture is a native mod");
    assert_eq!(native.game, VERSION_ID);
    assert_eq!(native.sunrise, PIN);

    let content = Content::read(&dir, manifest).unwrap_or_else(|e| panic!("{e}"));
    // The native part ticks this block: it is the content's, so the game has it when `register` asks.
    assert!(
        content
            .blocks
            .iter()
            .any(|block| block.id == "cross_line_proof:ticker"),
        "{:?}",
        content.blocks.iter().map(|b| &b.id).collect::<Vec<_>>()
    );
    assert!(
        content
            .items
            .iter()
            .any(|item| item.id == "cross_line_proof:token"),
        "{:?}",
        content.items.iter().map(|i| &i.id).collect::<Vec<_>>()
    );
    assert!(
        content
            .files
            .iter()
            .any(|file| file == "data/cross_line_proof/recipe/token.json"),
        "{:?}",
        content.files
    );
}

#[test]
fn the_same_fixture_is_the_other_lines_mod_when_made_for_it() {
    let scratch = tempfile::tempdir().unwrap();
    let other = other_line();
    let dir = made_for(&other, scratch.path());
    let package = Package::read(&dir).unwrap_or_else(|e| panic!("{e}"));
    let native = package.manifest.native.as_ref().unwrap();
    assert_eq!(native.game, other);
    assert_ne!(native.game, VERSION_ID);
    // Its content is the same content: only the line changes between the two builds.
    let for_this = made_for(VERSION_ID, scratch.path());
    let content = Content::read(&dir, &package.manifest).unwrap_or_else(|e| panic!("{e}"));
    let here = Package::read(&for_this).unwrap();
    let here = Content::read(&for_this, &here.manifest).unwrap();
    assert_eq!(content.files, here.files);
}

#[test]
fn a_manifest_of_two_lines_is_refused_by_name_either_side_of_the_top_level_line_check() {
    let scratch = tempfile::tempdir().unwrap();
    let dir = made_for(VERSION_ID, scratch.path());
    let other = other_line();
    // `game` at the top level, as `cargo sunrise-mod build` writes a built package once the game
    // checks lines, naming a line other than the `[native]` table's.
    let text = fs::read_to_string(dir.join("sunrise-mod.toml"))
        .unwrap()
        .replace(
            "api = \"0.2\"",
            &format!("api = \"0.2\"\ngame = \"{other}\""),
        );
    let error = Manifest::parse(&text).expect_err("two lines in one manifest");
    if error.contains("unknown field `game`") {
        // This tree has no top-level `game`: the field is refused as unknown. The assertions below
        // run when it lands, with `check_game` and `Package::read_for_line` to hold them.
        eprintln!(
            "cross_line_proof: no top-level game field in this tree; refused as unknown: {error}"
        );
        return;
    }
    assert!(
        error.contains("game")
            && error.contains(&other)
            && error.contains(&format!("{VERSION_ID:?}")),
        "{error}"
    );
}
