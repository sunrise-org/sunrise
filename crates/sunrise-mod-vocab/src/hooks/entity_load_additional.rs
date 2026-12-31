//! Loading a mod entity's own saved fields on the server.

pub trait Hooks {
    /// The game loaded saved data into this mod entity (`Entity.readAdditionalSaveData`, which
    /// `Entity.load` calls after the fields the game reads itself). Told for the same mod entity
    /// types as `entity_save_additional`.
    ///
    /// `tag` holds the top-level fields that belong to the mod, without the ones the game reads
    /// itself; it is empty when the data has none. `entity` is live: `host` reads its position,
    /// kind and attachments as loaded. The notice cannot change the tag or write to the world.
    ///
    /// Told on the logical server when the entity comes back with its chunk or inside a saved
    /// vehicle, for `/summon` and a mob spawner, for each `/data merge entity` and every other
    /// load of data into a live entity, for structures and clones, and for the copy that arrives
    /// in another dimension, which has a new `EntityRef`. It comes after `entity_constructing`
    /// and before the entity joins the level or is seated on its vehicle. An entity that is
    /// thrown, shot or spawned without saved data is not told.
    #[hook(
        target = "sunrise_gameplay::game::native_hooks::entity_load_additional::ServerGame<'_>::native_entity_load_additional",
        receiver = "read",
        dispatch = "api_carrier",
        side = "server",
        host = "read",
        contract = "listen",
        scope = "entity",
        key = "entity",
        neoforge = "none (vanilla Entity.readAdditionalSaveData; NeoForge adds no event for this moment)"
    )]
    fn entity_load_additional(entity: EntityRef, tag: &Compound);
}
