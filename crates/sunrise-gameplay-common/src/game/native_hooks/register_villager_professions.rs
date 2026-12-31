use super::*;

/// Asks the mods `enabled` accepts: before the game starts its mods, dispatch also reaches one the
/// player switched off.
pub fn native_register_villager_professions(
    context: &mod_api::RegistrationContext,
    professions: &mut mod_api::ProfessionDeclarations,
    enabled: impl Fn(&str) -> bool,
) {
    crate::game::native_hooks::fire::fire_register_villager_professions(context, |listen| {
        if mod_api::content::crash::current_native_mod().is_some_and(&enabled) {
            professions.register_listener(listen);
        }
    });
}
