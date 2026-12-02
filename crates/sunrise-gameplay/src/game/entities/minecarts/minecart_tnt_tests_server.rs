use super::super::*;
use super::{CartKind, Minecart};

/// A lone TNT cart at (0.5, 64, 0.5); a silent one keeps `Silent:1b` where
/// `Entity.saveWithoutId` does.
pub fn tnt_cart(
    _game: &mut crate::game::ServerGame<'_>,
    lp: &mut crate::game::server_side::ServerTurn,
    id: u32,
    silent: bool,
) {
    lp.common.lv.entities.carts.clear();
    lp.common
        .lv
        .entities
        .carts
        .push(Minecart::new(id, CartKind::Tnt, Vec3::new(0.5, 64.0, 0.5)));
    lp.common.lv.persist.raw.remove(&id);
    lp.lv.lan_queues.entity_events.clear();
    if silent {
        let (tag, _) = sunrise_core::nbt::parse_snbt("{Silent:1b}").unwrap();
        lp.common.lv.persist.raw.insert(id, tag);
    }
}
