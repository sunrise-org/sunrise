//! The `component_types` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// Register namespaced NBT component types before content loads. Call
    /// [`ComponentTypesEvent::register`] with each [`crate::ComponentType`] (or explicit
    /// `namespace:path` via `.into()`, such as `"mymod:charge".into()`). For a typed
    /// registration that ties an id to a codec, use [`crate::ComponentKey::registration`] and
    /// register the returned [`crate::ComponentType`]. Call
    /// [`crate::ComponentType::per_stack_instance_identity`] on a component type whose value is
    /// a per-stack instance identifier (ignored for stack merging, stripped from the new stack on
    /// partial split and slot clone, still synced to clients),
    /// [`crate::ComponentType::shared_value`] on one whose value copies of a stack share and a mod
    /// changes in place, [`crate::ComponentType::encoding_key`] on one whose Java value does not
    /// compare all of itself, and [`crate::ComponentType::cached_encoding`] on one that Java saves
    /// through its encoder cache.
    ///
    /// [`crate::ComponentType::sync`] chooses the sync audience:
    /// [`crate::ComponentSync::Clients`], the default, syncs the value to clients that
    /// negotiated custom component types; [`crate::ComponentSync::ServerOnly`] stays in the
    /// known-component registry so persistence, parse, declared defaults, ingredients and
    /// loot lookups accept the id, but gets no wire id and is never sent to a client.
    /// Client-bound text redacts ServerOnly entries at packet encoding. Both audiences persist
    /// the encoded tag in the stack component patch, saved with the stack.
    ///
    /// Invalid and duplicate IDs, including IDs already used by built-in components, are
    /// refused before the component registry freezes.
    #[hook(
        target = "sunrise_gameplay_common::game::native_hooks::base::native_component_types",
        receiver = "associated",
        dispatch = "flat",
        side = "both",
        contract = "collect",
        out = "types",
        answered_by = "mod",
        registration_append = "register",
        context = "registration",
        neoforge = "RegisterEvent",
        version = 5
    )]
    fn component_types(types: &mut Vec<Answered<ComponentType>>);
}
