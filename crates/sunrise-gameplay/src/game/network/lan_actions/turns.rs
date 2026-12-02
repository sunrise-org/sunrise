use super::*;
use sunrise_sim::lan::guest::Guest;

pub enum CombatPlayer<'a> {
    InPlace,
    /// The host's or console's boxes, while a guest acts.
    Spare(&'a PlayerBoxes),
    Parked(&'a Guest),
}
