//! Content over game files prepared for a server, which hold nothing only a client draws.
use super::*;
use sunrise_core::prepared_profile::MANIFEST;

const BLOCK: &str = r#"{"template":"minecraft:test"}"#;

#[test]
fn a_block_without_a_blockstate_needs_none_in_a_servers_files() {
    let (base, mods) = block_base("server-files-block", &[BLOCK]);
    fs::write(base.join(MANIFEST), r#"{"profile":"server"}"#).unwrap();
    let scratch = base.parent().unwrap();
    let out = scratch.join("out");
    build_fixture(&base, Path::new(""), &mods, &out).unwrap();
    let facts = read_json(&out.join("facts.json")).unwrap();
    assert_eq!(
        facts
            .get("defaults")
            .and_then(|ids| ids.get("testmod:test"))
            .and_then(J::as_u32),
        Some(2),
        "the block's states follow the template's two"
    );
    assert!(!out.join("assets").exists());
    fs::remove_dir_all(scratch).unwrap();
}

#[test]
fn a_missing_file_is_named() {
    let (base, mods) = block_base("named-missing-file", &[BLOCK]);
    let scratch = base.parent().unwrap();
    let refused = |name: &str| {
        let error = build_fixture(&base, Path::new(""), &mods, &scratch.join("out")).unwrap_err();
        // The path's separators are the system's.
        let text = error.to_string().replace('\\', "/");
        assert!(text.contains(name), "{name}: {text}");
    };
    // A client's files must hold the template's blockstate.
    refused("assets/minecraft/blockstates/test.json: ");
    fs::remove_file(base.join("gameplay-facts.json")).unwrap();
    refused("base/gameplay-facts.json: ");
    fs::remove_file(base.join("facts.json")).unwrap();
    refused("base/facts.json: ");
    fs::remove_dir_all(scratch).unwrap();
}
