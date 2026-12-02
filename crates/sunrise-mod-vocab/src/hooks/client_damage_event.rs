//! The `client_damage_event` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// This client applied the server's damage event to `entity` (vanilla's
    /// `LivingEntity.handleDamageEvent`, from `ClientPacketListener.handleDamageEvent` and its
    /// `ClientboundDamageEventPacket`): the local player, or a mob, another player or the dragon
    /// this client tracks, was hurt. Told after the client restarted the hurt flash, so
    /// `living_hurt_time` reads 10.
    ///
    /// `damage_type` is the damage type's registry id (`minecraft:arrow`), resolved in the
    /// registries the server sent. `cause` and `direct` are the kinds of the packet's causing and
    /// direct entities (`DamageSource.getEntity` and `getDirectEntity`: the skeleton and its
    /// arrow), None when the packet names none or this client doesn't track it.
    ///
    /// Told only when this client tracks a living `entity` and knows the damage type, as vanilla
    /// acts only then (`if (entity != null)`; an unknown type fails its registry lookup). Only on
    /// a client of a server, a LAN guest and single player included; a server's own hits are
    /// `living_incoming_damage` and `living_damage_post`. Client-side; with no listener an event
    /// costs one flag check.
    #[notes = r##"## Hits a client sees

`client_damage_event(entity, damage_type, cause, direct)` runs on a client when the server tells
it a tracked living entity was hurt (`ClientboundDamageEventPacket`), after the client restarted
the hurt flash. A client-only mod can show what hurt the player or a nearby mob, by damage type and
by the kinds of the causing and direct entities, on any server; the server-side damage hooks never
run on a client of an unmodded server."##]
    #[hook(
        receiver = "read",
        dispatch = "flat",
        side = "client",
        contract = "listen",
        neoforge = "none (vanilla LivingEntity.handleDamageEvent; NeoForge's damage events are server-side)"
    )]
    fn client_damage_event(
        entity: EntityRef,
        damage_type: &str,
        cause: Option<&str>,
        direct: Option<&str>,
    );
}
