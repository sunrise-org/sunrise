use sunrise_sim::lan::guest::Guest;

pub enum CombatPlayer<'a> {
    InPlace,
    /// The host's or console's boxes, while a guest acts.
    Spare(&'a crate::game::server_side::players::PlayerRecord),
    Parked(&'a Guest),
}
