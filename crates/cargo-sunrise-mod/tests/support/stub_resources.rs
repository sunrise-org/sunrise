//! The smallest resources a game run that never opens a world accepts.
use std::{fs, path::Path};
use sunrise_core::prepared_profile::{MANIFEST, Profile, SCHEMA, STAMP};

/// Writes a current full-profile marker and an empty registry names table into the new folder `dir`.
pub fn write(dir: &Path) {
    fs::create_dir(dir).unwrap();
    for (name, json) in [
        (
            MANIFEST,
            format!(
                r#"{{"schema":{SCHEMA},"minecraft":"{}"}}"#,
                sunrise_core::VANILLA_VERSION
            ),
        ),
        (
            STAMP,
            format!(r#"{{"output_version":{}}}"#, Profile::Full.output_version()),
        ),
        ("registries.json", "{}".into()),
    ] {
        fs::write(dir.join(name), json).unwrap();
    }
}
