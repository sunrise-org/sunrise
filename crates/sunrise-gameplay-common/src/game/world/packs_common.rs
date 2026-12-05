use mod_api::__private::game::*;
use mod_api::{__private::reload::ReloadFiles, FileToIdConverter, Identifier};
use std::path::PathBuf;
use sunrise_assets::resource_source::Resource;
use sunrise_level::datapack::{DataPack, DataPacks};

/// Where overlay roots are built (beside options.txt).
pub fn cache_dir() -> PathBuf {
    std::env::current_dir()
        .unwrap_or_default()
        .join(".sunrise-cache/resourcepacks")
}

/// A client listener's files: one converter's directory of the merged asset view.
pub fn asset_reload_files(
    pack: &DataPack,
    listener: &Identifier,
    converter: &FileToIdConverter,
) -> ReloadFiles {
    let files = pack
        .list_under("assets", &[converter.directory()])
        .into_iter()
        .map(|path| {
            let resource = Resource::file(pack.source().clone(), path.clone());
            (path, pack.id.as_str(), resource)
        });
    reload_files("assets", files, listener, converter)
}

/// A server listener's files: one converter's directory of a data load's merged view, the
/// winning copy of each name after the pack filters.
pub fn data_reload_files(
    data: &DataPacks,
    listener: &Identifier,
    converter: &FileToIdConverter,
) -> ReloadFiles {
    let files = data
        .list(converter.directory(), "")
        .into_iter()
        .filter_map(|file| {
            let (pack, resource) = data.stack(&file).pop()?;
            let path = format!("data/{}/{}", file.namespace(), file.path());
            Some((path, pack, resource))
        });
    reload_files("data", files, listener, converter)
}

/// Reads the `(path, pack id, resource)` files `converter` takes: the shared
/// read-and-log loop of both sides' reloads. `top` is `"data"` or `"assets"`.
fn reload_files<'a>(
    top: &str,
    selected: impl Iterator<Item = (String, &'a str, Resource)>,
    listener: &Identifier,
    converter: &FileToIdConverter,
) -> ReloadFiles {
    let mut files = std::collections::BTreeMap::new();
    for (path, pack, resource) in selected {
        let Some(id) = path
            .strip_prefix(top)
            .and_then(|path| path.strip_prefix('/'))
            .and_then(|path| converter.file_to_id(path))
        else {
            continue;
        };
        // A file that vanishes or fails to read between listing and reading is one bad
        // entry, as vanilla's `scanDirectory` treats a parse failure: log it, skip it.
        match resource.read() {
            Ok(bytes) => {
                files.insert(id, bytes);
            }
            Err(_) => log::error!(
                "Couldn't read file '{id}' from '{}/{}' for listener {}",
                pack,
                path,
                listener
            ),
        }
    }
    ReloadFiles::new(files)
}
