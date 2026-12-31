//! Serialization of a mod entity's own fields.

pub trait Hooks {
    /// Write the entity's own state into `tag` (`Entity.addAdditionalSaveData`, which
    /// `Entity.saveWithoutId` calls after the fields the game writes itself). Asked for mod entity
    /// types only: content types thrown like a snowball or shot like an arrow, and types a mod
    /// declares with `declare_general_entity`. A part attached to a vanilla type or to a mod mob
    /// type is not asked.
    ///
    /// `tag` holds the top-level fields that belong to the mod: a copy of the extra fields the
    /// game kept when the entity was last loaded, empty for a fresh spawn. Whatever the listeners
    /// leave there is written beside the game's own fields, so remove a field that no longer
    /// applies. Parts of one type run in dispatch order on the same `tag`. Edits affect only the
    /// output, never the live entity. A field the game writes itself (`Pos`, `Item`, `Owner`,
    /// `Tags`, `Passengers`, any `sunrise:` key...) is not in `tag`, and one a listener adds under
    /// such a name is dropped. If the result cannot be stored (nested deeper than a save allows, or
    /// a string over 65535 modified UTF-8 bytes), the fields kept from the last load are written.
    ///
    /// Asked on the logical server for every save of the entity: with its chunk, inside a vehicle
    /// that is saved, for `/data get entity`, for structures and clones, and when it changes
    /// dimension, where the arriving copy is loaded from what this wrote. The read-only host cannot
    /// write or trigger another save.
    #[hook(
        target = "sunrise_gameplay::game::native_hooks::entity_save_additional::ServerGame<'_>::native_entity_save_additional",
        receiver = "read",
        dispatch = "api_carrier",
        side = "server",
        host = "read",
        contract = "listen",
        scope = "entity",
        key = "entity",
        neoforge = "none (vanilla Entity.addAdditionalSaveData; NeoForge adds no event for this moment)"
    )]
    fn entity_save_additional(entity: EntityRef, tag: &mut Compound);
}
