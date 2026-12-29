//! The post effects a command can complete (`ShaderManager.getAvailablePostEffects`).
use sunrise_assets::resource_source::ResourceSource;
use sunrise_client::post_chain::Config;

/// The id of every `assets/<namespace>/post_effect/<path>.json` that loads, in name order.
pub(super) fn available(source: &ResourceSource) -> Vec<String> {
    let mut ids = Vec::new();
    for file in source.list_under("assets", &["post_effect"]) {
        let Some((namespace, path)) = file
            .strip_prefix("assets/")
            .and_then(|rest| rest.strip_suffix(".json"))
            .and_then(|rest| rest.split_once("/post_effect/"))
        else {
            continue;
        };
        match source
            .read_to_string(&file)
            .map_err(|e| e.to_string())
            .and_then(|text| Config::parse(&text))
        {
            Ok(_) => ids.push(format!("{namespace}:{path}")),
            Err(error) => log::error!("Failed to parse post chain at {file}: {error}"),
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;
    use sunrise_assets::resource_source::Resource;

    #[test]
    fn effects_come_from_every_namespace_and_broken_ones_are_left_out() {
        let file =
            |name: &str, text: &str| (name.to_owned(), Resource::bytes(text.as_bytes().to_vec()));
        let source = ResourceSource::indexed(
            [
                file(
                    "assets/minecraft/post_effect/invert.json",
                    r#"{"passes": []}"#,
                ),
                file(
                    "assets/example/post_effect/deep/blur.json",
                    r#"{"passes": []}"#,
                ),
                file("assets/example/post_effect/broken.json", "{"),
                file("assets/example/post_effect/notes.txt", "x"),
                file("assets/example/shaders/post_effect/other.json", "{}"),
            ]
            .into_iter()
            .collect(),
        );
        assert_eq!(
            available(&source),
            ["example:deep/blur", "minecraft:invert"]
        );
    }
}
