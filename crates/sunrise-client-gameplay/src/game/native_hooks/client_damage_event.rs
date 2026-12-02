use super::*;

impl crate::game::ClientGame<'_> {
    /// `LivingEntity.handleDamageEvent` applied the server's damage event to `entity`, a hit of
    /// `damage_type` by entities of the `cause` and `direct` kinds. Client-side.
    pub(in crate::game) fn native_client_damage_event(
        &self,
        entity: EntityRef,
        damage_type: &str,
        cause: Option<&str>,
        direct: Option<&str>,
    ) {
        self.fire_client_damage_event(entity, damage_type, cause, direct);
    }
}
