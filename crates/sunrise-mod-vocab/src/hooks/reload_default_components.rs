//! The `reload_default_components` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// Override items' default components from data packs and item tags. Runs on the server's
    /// owning thread each time a world's data loads: at world open and on every `/reload`, once
    /// the packs are selected and the item tags are bound. `defaults` reads the packs' files, the
    /// tags and each item's current defaults, and takes the overrides.
    /// Every run starts from the startup defaults, with [`modify_default_components`]'s edits in
    /// them, never from the previous run's: an override a run does not declare again is gone.
    /// Overrides apply together when the load succeeds; a refused `/reload` keeps the previous ones.
    /// Stacks that already exist keep their count, even over a lowered maximum. Sunrise clients
    /// receive the overrides when they join and after a reload, and drop them on leaving.
    /// A callback that panics contributes none of its overrides.
    ///
    /// [`modify_default_components`]: Hooks::modify_default_components
    #[notes = r#"## Data-driven default components

`modify_default_components` answers once, at startup, before any world exists.
`reload_default_components` answers for one world, from its data packs and item tags, and answers
again on `/reload`:

```rust,ignore
use mod_api::ItemIdLookup as _;

fn reload_default_components(
    &self,
    context: &dyn DataLoadContext,
    event: &mut ReloadDefaultComponentsEvent<'_>,
) {
    let size = Identifier::parse("minecraft:max_stack_size").unwrap();
    // Tag first, so a file about one item wins over the tag.
    let logs = Identifier::parse("minecraft:logs").unwrap();
    for item in event.defaults.items_in_tag(&logs).unwrap_or_default().to_vec() {
        if let Err(error) = event.defaults.set(item, &size, 32.into()) {
            eprintln!("{error}");
        }
    }
    // data/<namespace>/stack_sizes/<path>.json names the item <namespace>:<path>.
    let files = event.defaults.files(&FileToIdConverter::json("stack_sizes").unwrap());
    for id in files.list() {
        let value = files.read(id).and_then(|bytes| serde_json::from_slice(bytes).ok());
        if let (Some(item), Some(value)) = (context.item_key_of(id), value)
            && let Err(error) = event.defaults.set(item, &size, value)
        {
            eprintln!("{id}: {error}");
        }
    }
}
```

Later mods run over earlier mods' overrides and see them in `component`. `set` and `remove`
check each edit and refuse a bad one alone, leaving the other edits in place."#]
    #[hook(
        target = "sunrise_gameplay_common::game::native_hooks::reload_default_components::native_reload_default_components",
        receiver = "associated",
        context = "data_load",
        dispatch = "flat",
        side = "server",
        contract = "listen",
        staged_surface = "defaults",
        neoforge = "none (NeoForge's ModifyDefaultComponentsEvent runs once at startup)"
    )]
    fn reload_default_components(defaults: &mut dyn DefaultComponentOverrides);
}
