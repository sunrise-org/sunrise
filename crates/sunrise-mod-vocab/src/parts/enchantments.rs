//! Enchantment definitions declared during registration.
use super::*;

/// An enchantment definition a mod registered, as the game reads it when it
/// freezes the data-loaded enchantment registry. `definition.id` is already
/// qualified.
#[derive(Clone, Debug, PartialEq, sunrise_mod_api_macros::Wire)]
pub struct RegisteredEnchantmentDefinition {
    /// The declaring mod's id.
    pub mod_id: String,
    /// The definition, with `id` already qualified as `namespace:path`.
    pub definition: crate::EnchantmentDefinition,
}

/// Enchantment definitions declared during registration, in declaration order.
// hidden: engine registry installation; mods declare definitions through Registrar.
#[doc(hidden)]
pub fn enchantment_declarations() -> &'static [RegisteredEnchantmentDefinition] {
    installed().map_or(&[], |parts| &parts.enchantments)
}

/// Enchantment definitions declared during registration.
pub trait EnchantmentsRegistrar {
    /// Register `definition` in [`Hooks::register`](crate::Hooks::register),
    /// before world load.
    ///
    /// A bare `id` path uses the registering mod's namespace; an explicit
    /// `namespace:path` is kept. The `minecraft` namespace is refused.
    /// A duplicate key from any mod is refused; the first registration wins.
    /// Invalid fields are refused. Refusals are [`DeclarationError`](crate::DeclarationError)
    /// values carrying the id, and are also recorded so installation fails even
    /// if the returned error is ignored. Definitions are immutable after
    /// registration.
    ///
    /// Only `side = "both"` packages may register (a client-required
    /// declaration, like custom stats), because clients must know the
    /// definition. The definition joins the data-loaded enchantment registry
    /// at world load, so the enchanting table, anvil, loot, tooltips and
    /// enchantment reads see it like a datapack entry. A datapack entry with
    /// the same key refuses the load rather than overriding.
    fn register_enchantment_definition(
        &mut self,
        definition: crate::EnchantmentDefinition,
    ) -> Result<(), crate::DeclarationError>;
}
