//! The Minecraft version a jar was made for, read from what it ships.
use crate::{Archive, read_text, v1_21};
use serde::Serialize;
use serde_json::Value;
use std::fmt;

/// A Minecraft release, `26.3` as `26.3.0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Version(pub u32, pub u32, pub u32);

impl Version {
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self(major, minor, patch)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.0, self.1)?;
        match self.2 {
            0 => Ok(()),
            n => write!(f, ".{n}"),
        }
    }
}

/// The first version number in a loader's range text (`[1.21.1,1.22)`, `>=1.20.1`, `~1.20.x`): the
/// version the mod was made for.
fn first_version(range: &str) -> Option<Version> {
    let mut rest = range;
    while let Some(start) = rest.find(|c: char| c.is_ascii_digit()) {
        let run = &rest[start..];
        let end = run
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(run.len());
        let parts: Vec<u32> = run[..end]
            .split('.')
            .map_while(|p| p.parse().ok())
            .collect();
        if parts.len() >= 2 {
            return Some(Version(
                parts[0],
                parts[1],
                parts.get(2).copied().unwrap_or(0),
            ));
        }
        rest = &run[end..];
    }
    None
}

/// `versionRange` of the `minecraft` dependency in a `mods.toml` or `neoforge.mods.toml`.
fn toml_minecraft_range(text: &str) -> Option<String> {
    let (mut id, mut range) = (String::new(), String::new());
    let mut found = None;
    let mut check = |id: &str, range: &str| {
        if id == "minecraft" && !range.is_empty() {
            found.get_or_insert_with(|| range.to_owned());
        }
    };
    let value = |line: &str| {
        let (_, v) = line.split_once('=')?;
        let v = v.split('#').next()?.trim();
        Some(v.trim_matches(|c| c == '"' || c == '\'').to_owned())
    };
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            check(&id, &range);
            id.clear();
            range.clear();
        } else if line.starts_with("modId") {
            id = value(line).unwrap_or_default();
        } else if line.starts_with("versionRange") {
            range = value(line).unwrap_or_default();
        }
    }
    check(&id, &range);
    found
}

/// What each pack format (resource and data formats share no number but 15 and 18, which agree)
/// was made for, from 1.20.1.
const PACK_FORMATS: [(u32, Version); 20] = [
    (15, Version::new(1, 20, 1)),
    (18, Version::new(1, 20, 2)),
    (22, Version::new(1, 20, 3)),
    (26, Version::new(1, 20, 3)),
    (32, Version::new(1, 20, 5)),
    (34, Version::new(1, 21, 0)),
    (41, Version::new(1, 20, 5)),
    (42, Version::new(1, 21, 2)),
    (46, Version::new(1, 21, 4)),
    (48, Version::new(1, 21, 0)),
    (55, Version::new(1, 21, 5)),
    (57, Version::new(1, 21, 2)),
    (61, Version::new(1, 21, 4)),
    (63, Version::new(1, 21, 6)),
    (64, Version::new(1, 21, 7)),
    (69, Version::new(1, 21, 9)),
    (71, Version::new(1, 21, 5)),
    (80, Version::new(1, 21, 6)),
    (81, Version::new(1, 21, 7)),
    (88, Version::new(1, 21, 9)),
];

fn from_pack_format(format: u64) -> Option<Version> {
    match u32::try_from(format).ok()? {
        // Before 1.20: a resource and a data format of one number can name two versions; the older is
        // taken, as every converter only changes what is in the old shape.
        ..=9 => Some(Version::new(1, 18, 2)),
        10..=11 => Some(Version::new(1, 19, 0)),
        12 => Some(Version::new(1, 19, 3)),
        13..=14 => Some(Version::new(1, 19, 4)),
        n => PACK_FORMATS.iter().find(|(f, _)| *f == n).map(|(_, v)| *v),
    }
}

/// The version `jar` was made for: its loader metadata's `minecraft` dependency, else its
/// `pack.mcmeta`'s pack format, else 1.20 if its data folders have the names before 1.21.
/// `None` when it says nothing.
pub(crate) fn detect(zip: &mut Archive, names: &[String]) -> Option<Version> {
    for file in ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"] {
        let range = read_text(zip, file).and_then(|t| toml_minecraft_range(&t));
        if let Some(v) = range.as_deref().and_then(first_version) {
            return Some(v);
        }
    }
    let fabric: Option<Value> =
        read_text(zip, "fabric.mod.json").and_then(|t| serde_json::from_str(&t).ok());
    let depends = fabric.as_ref().map(|f| &f["depends"]["minecraft"]);
    let text = match depends {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(a)) => Some(
            a.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" "),
        ),
        _ => None,
    };
    if let Some(v) = text.as_deref().and_then(first_version) {
        return Some(v);
    }
    let meta: Option<Value> =
        read_text(zip, "pack.mcmeta").and_then(|t| serde_json::from_str(&t).ok());
    if let Some(v) = meta
        .as_ref()
        .and_then(|m| m["pack"]["pack_format"].as_u64())
        .and_then(from_pack_format)
    {
        return Some(v);
    }
    v1_21::old_layout(names).then_some(Version::new(1, 20, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_come_out_of_loader_ranges() {
        assert_eq!(first_version("[1.21.1,1.22)"), Some(Version(1, 21, 1)));
        assert_eq!(first_version(">=1.20.1 <1.21"), Some(Version(1, 20, 1)));
        assert_eq!(first_version("~1.20.x"), Some(Version(1, 20, 0)));
        assert_eq!(first_version("[26.3,)"), Some(Version(26, 3, 0)));
        assert_eq!(first_version("*"), None);
        assert!(Version(1, 21, 1) < Version(26, 3, 0));
    }

    #[test]
    fn the_minecraft_dependency_is_the_one_read() {
        let text = "modLoader=\"javafml\"\n[[mods]]\nmodId=\"ex\"\nversion=\"1\"\n\
            [[dependencies.ex]]\nmodId=\"neoforge\"\nversionRange=\"[21.1.0,)\"\n\
            [[dependencies.ex]]\nmodId = 'minecraft'\nversionRange = \"[1.21,1.21.2)\" # mc\n";
        assert_eq!(toml_minecraft_range(text).as_deref(), Some("[1.21,1.21.2)"));
        assert_eq!(toml_minecraft_range("[[mods]]\nmodId=\"ex\"\n"), None);
    }

    #[test]
    fn pack_formats_name_their_version() {
        assert_eq!(from_pack_format(34), Some(Version(1, 21, 0)));
        assert_eq!(from_pack_format(48), Some(Version(1, 21, 0)));
        assert_eq!(from_pack_format(8), Some(Version(1, 18, 2)));
        assert_eq!(from_pack_format(10), Some(Version(1, 19, 0)));
        assert_eq!(from_pack_format(12), Some(Version(1, 19, 3)));
        assert_eq!(from_pack_format(13), Some(Version(1, 19, 4)));
        assert_eq!(from_pack_format(500), None);
    }
}
