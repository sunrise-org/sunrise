use super::*;

pub(in crate::game) fn tick(
    lp: &mut crate::game::server_side::ServerTurn,
    game: &mut crate::game::ServerGame<'_>,
    id: u32,
    i: usize,
    index: &mut CartIndex,
) -> (bool, Option<(Vec3, Vec3)>) {
    let loot = lp.common.lv.entities.carts.update(i, |c| c.loot.take());
    let mut cart = lp.common.lv.entities.carts[i].clone();
    let from = cart.core.position;
    cart.loot = loot;
    let alive = game.tick_cart(lp, &mut cart, [0.0; 2], i, index);
    game.hopper_cart_tick(lp, &mut cart, alive);
    let Some(i) = cart_at(&lp.common.lv.entities.carts, id, i) else {
        return (false, None);
    };
    if !alive {
        return (false, None);
    }
    let due = std::mem::take(&mut cart.command_due);
    let to = cart.core.position;
    index.moved(i, cart.bounds());
    let stored = game.store_cart_back(&mut lp.common, i, cart);
    (due, stored.then_some((from, to)))
}

pub(in crate::game) fn tick_riding(
    lp: &mut crate::game::server_side::ServerTurn,
    game: &mut crate::game::ServerGame<'_>,
    id: u32,
    i: usize,
    intent: [f64; 2],
) -> Option<(usize, bool, Option<(Vec3, Vec3)>, Option<(Vec3, Vec3)>)> {
    let mut cart = lp.common.lv.entities.carts[i].clone();
    let from = cart.core.position;
    let alive = game.tick_cart(lp, &mut cart, intent, i, &mut CartIndex::default());
    // `MinecartHopper.tick`'s `tryConsumeItems` runs in the rider's turn too.
    game.hopper_cart_tick(lp, &mut cart, alive);
    let mut player_step = None;
    if alive
        && lp.common.pl.riding == Some(cart.core.id)
        && let Some(player) = lp.common.pl.player.as_mut()
    {
        let player_from = player.position;
        game.common.previous_position = player.position;
        player.position = player_cart_seat(cart.core.position);
        player.velocity = Vec3::ZERO;
        player.fall_distance = 0.0;
        player_step = Some((player_from, player.position));
    }
    let Some(i) = lp
        .common
        .lv
        .entities
        .carts
        .iter()
        .position(|x| x.core.id == cart.core.id)
    else {
        if alive
            && lp.common.pl.riding == Some(id)
            && !lp.common.lv.persist.removed_vehicles.contains_key(&id)
        {
            lp.common.pl.riding = None;
        }
        return None;
    };
    if !alive {
        return Some((i, false, None, player_step));
    }
    let to = cart.core.position;
    let stored = game.store_cart_back(&mut lp.common, i, cart);
    Some((i, true, stored.then_some((from, to)), player_step))
}

pub(in crate::game) fn tell(
    lp: &mut crate::game::server_side::ServerTurn,
    game: &mut crate::game::ServerGame<'_>,
    id: u32,
    step: Option<(Vec3, Vec3)>,
) {
    if let Some((from, to)) = step {
        game.entity_section_step(lp, id, [from.x, from.y, from.z], [to.x, to.y, to.z]);
    }
}

pub(in crate::game) fn tell_player(
    lp: &mut crate::game::server_side::ServerTurn,
    game: &mut crate::game::ServerGame<'_>,
    step: Option<(Vec3, Vec3)>,
) {
    if let Some((from, to)) = step
        && let Ok(id) = u32::try_from(game.own_entity_id(lp))
    {
        game.entity_section_step(lp, id, [from.x, from.y, from.z], [to.x, to.y, to.z]);
    }
}

use sunrise_gameplay_common::game::entity_sections::EntitySectionsGameExt1 as _;

use sunrise_gameplay_common::game::player_identity::PlayerIdentityGameExt1 as _;
