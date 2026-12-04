use sunrise_core::geometry::Vec3;
use sunrise_protocol::packets::play::Clientbound;
use sunrise_sim::mobs::Mob;
use sunrise_sim::motion::PlayerMotion;

/// The game events the stung player's client was sent, as `(event, parameter)`.
pub(crate) fn stings(
    _game: &sunrise_gameplay::game::ServerGame<'_>,
    lp: &sunrise_gameplay::game::server_side::ServerTurn,
) -> Vec<(u8, f32)> {
    lp.pl
        .out
        .packets
        .iter()
        .filter_map(|packet| match packet {
            Clientbound::GameEvent(e) => Some((e.event, e.param)),
            _ => None,
        })
        .collect()
}

/// A game whose window player touches one puffed (state 2) pufferfish. The
/// server acts for a guest: `playerTouch` runs there, and the event it sends
/// reaches that player's own client.
pub(crate) fn with_fish(
    silent: bool,
    test: impl FnOnce(&mut sunrise_gameplay::game::ServerGame<'_>),
) {
    sunrise_gameplay::game::native_entity_refs::tests::with_game(|game| {
        game.with_turn(|game, lp| {
            lp.common.pl.creative = false;
            // The acting body is the guest's, not a second local player with the same ID.
            let mut body = PlayerMotion::new(game.motion, Vec3::new(8.5, 66.0, 8.5));
            body.entity_id = 1;
            lp.common.pl.player = Some(Box::new(body));
            game.server.players.forged_actor().entity = Some(1);
            game.server.players.forged_actor().uuid = Some(1);
            game.server.players.forged_actor().conn = Some(7);
            game.server.players.forged_actor().name = Some("PufferfishTest".into());
            sunrise_gameplay::game::native_entity_refs::tests::bind_acting_guest(game, lp);
            let kind = game
                .res
                .mob_types()
                .get("minecraft:pufferfish")
                .unwrap()
                .clone();
            let mut fish = Mob::new(9001, kind, Vec3::new(8.5, 66.0, 8.5), 0.0);
            fish.extra.size = 2;
            fish.silent = silent;
            lp.common.lv.entities.mobs.push(fish);
        });
        test(game);
    });
}
