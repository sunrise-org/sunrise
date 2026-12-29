use super::*;
use crate::MerchantOffer;

/// A villager trade offer a mod registered, as the game reads it when a
/// villager rolls that profession and level.
#[derive(Clone, Debug)]
// exhaustive: only registration builds it; the game reads it
#[derive(sunrise_mod_api_macros::Wire)]
pub struct TradeOfferDeclaration {
    /// The declaring mod's id.
    pub mod_id: String,
    /// The profession's namespaced id (`minecraft:farmer`).
    pub profession: String,
    /// The villager level, `1..=5`.
    pub level: i32,
    /// The offer, with cost, result, max uses, xp and price multiplier carried
    /// through unchanged from registration.
    pub offer: MerchantOffer,
}

/// The trade offers mods registered, in registration order.
///
/// Order is the order `Hooks::register` ran, across mods in load order. The
/// game appends matching offers after the vanilla and datapack roll for that
/// profession and level, in this same order.
pub fn trade_offer_declarations() -> &'static [TradeOfferDeclaration] {
    installed().map_or(&[], |installed| &installed.trade_offers)
}

/// Registration of villager trade offers
/// ([`Registrar::add_trade_offer`](TradeOffersRegistrar::add_trade_offer)).
pub trait TradeOffersRegistrar {
    /// Add a trade offer that villagers of `profession` at `level` roll after
    /// the vanilla and datapack offers for that profession and level.
    ///
    /// `profession` is a namespaced id such as `minecraft:farmer`. A bare path
    /// uses this mod's namespace (`farmer` of `mymod` is `mymod:farmer`),
    /// matching neighbouring registrars that name a registry id. Vanilla and
    /// other mods' professions keep their namespace (`minecraft:farmer`).
    ///
    /// `level` is the villager level, `1..=5`. `offer` is the existing
    /// [`MerchantOffer`]: `base_cost_a`, optional `cost_b`, `result`,
    /// `max_uses`, `xp`, `price_multiplier` and `reward_exp` are stored as
    /// given.
    ///
    /// Registration is only during `Hooks::register`. A later call refuses
    /// with [`DeclarationError::RegistrationClosed`](crate::DeclarationError::RegistrationClosed).
    /// Two mods adding offers to the same profession and level compose: each
    /// offer is kept, including identical repeats, because vanilla trade lists
    /// may repeat and the main use case is several mods contributing offers.
    ///
    /// Trades are server authoritative. Offers already sync to clients through
    /// the existing merchant offer sync, so a `side = "server"` or
    /// `side = "both"` package may register. A `side = "client"` package
    /// refuses: it does not run the server roll. This declaration is not a
    /// client-required registry entry and does not invent a new sync channel.
    ///
    /// A malformed profession id, a level outside `1..=5`, an empty or air
    /// `base_cost_a` or `result`, an empty `cost_b` when present, a
    /// non-positive count, `max_uses < 1`, `xp < 0`, or a `price_multiplier`
    /// that is non-finite or negative refuses with [`DeclarationError`],
    /// naming the mod and the reason. Ignoring the error still refuses
    /// installation, matching neighbouring declarations.
    ///
    /// [`DeclarationError`]: crate::DeclarationError
    fn add_trade_offer(
        &mut self,
        profession: &str,
        level: i32,
        offer: MerchantOffer,
    ) -> Result<(), crate::DeclarationError>;
}
