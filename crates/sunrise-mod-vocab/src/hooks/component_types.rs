//! The `component_types` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// Register namespaced NBT component types before content loads. Call
    /// [`ComponentTypesEvent::register`] with each [`crate::ComponentType`] (or explicit
    /// `namespace:path` via `.into()`, such as `"mymod:charge".into()`). For a typed
    /// registration that ties an id to a codec, use [`crate::ComponentKey::registration`] and
    /// register the returned [`crate::ComponentType`].
    ///
    /// [`crate::ComponentType::sync`] chooses the sync audience:
    /// [`crate::ComponentSync::Clients`], the default, syncs the value to clients that
    /// negotiated custom component types; [`crate::ComponentSync::ServerOnly`] persists the
    /// value but never sends it to a client. Both audiences persist the encoded tag in the
    /// stack component patch, saved with the stack. Ordinary components take part in stack
    /// equality and merging type for type, and the
    /// [`crate::ComponentType::per_stack_instance_identity`] opt-out is unchanged.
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
