use super::*;
use sunrise_sim::lan::guest::Guest;

/// The player that was in place before this guest's turn, in its own boxes. Its stats stay
/// with it so a synchronous death can credit it before the put-back.
pub(in crate::game) struct DisplacedPlayer {
    pub(in crate::game) boxes: PlayerBoxes,
    pub(in crate::game) input_sneak: bool,
    /// The borrower temporarily holds the outer player's equipment, effects,
    /// advancement progress and recipe book in its hub row.
    pub(in crate::game) record_conn: u32,
    pub(in crate::game) dimension: Dim,
}

pub enum CombatPlayer<'a> {
    InPlace,
    Displaced(usize, &'a PlayerMotion),
    Parked(&'a Guest),
}
