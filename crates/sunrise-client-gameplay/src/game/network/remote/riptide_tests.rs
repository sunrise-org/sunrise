use std::sync::mpsc::Receiver;
use sunrise_gameplay_common::game::remote::{C, Chunk, Vec3, play};
use sunrise_protocol::buf::Reader;
use sunrise_sim::lan::Out;

pub const OWNER: u32 = 12;
pub const START: Vec3 = Vec3::new(4.5, 64.0, 4.5);

/// The arena's one chunk carries plains at the blocks `Entity.isInRain` samples at either
/// start height: the feet blocks (4, 64, 4) and (4, 65, 4) and the tops (4, 65, 4) and
/// (4, 66, 4), all in the 4x4x4 cell (1, 16, 1).
pub fn arena<'g, G: sunrise_gameplay_common::game::SideGame<'g>>(
    game: &mut G,
    lp: &mut sunrise_gameplay_common::game::Turn<G::TurnSide>,
    roof: bool,
    insert: impl FnOnce(&mut G, &mut sunrise_gameplay_common::game::Turn<G::TurnSide>, Chunk),
) {
    let plains = game.res.biomes().id("minecraft:plains");
    let mut chunk = Chunk::empty(0, 0);
    let bottom = lp.common.lv.world.bottom_y() >> 2;
    chunk.set_biome_cell(1, 16 - bottom, 1, plains);
    insert(game, lp, chunk);
    let registry = game.pack.assets.registry;
    let stone = registry.default_state("minecraft:stone").unwrap();
    for z in 4..=12 {
        lp.common.lv.world.set(4, 63, z, stone).unwrap();
    }
    if roof {
        // A low roof blocks rain; use water at the feet for this collision case.
        let water = registry.default_state("minecraft:water").unwrap();
        lp.common.lv.world.set(4, 64, 4, water).unwrap();
        lp.common.lv.world.set(4, 66, 4, stone).unwrap();
    }
    game.level_data.weather.raining = true;
    lp.common
        .lv
        .world
        .weather
        .settle_levels(&game.level_data.weather);
}

pub fn server_to_client(
    rx: &Receiver<Out>,
    client: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
) -> Vec<play::PlayerPosition> {
    let mut teleports = Vec::new();
    for body in rx.try_iter().flat_map(|out| match out {
        Out::Packet(body) => vec![body],
        Out::Packets(bodies) => bodies,
        Out::Disconnect(_) => panic!("owner disconnected"),
    }) {
        let mut wire = Reader::new(&body);
        let id = wire.varint().unwrap();
        let packet = C::decode(id, wire.rest()).unwrap();
        if let C::PlayerPosition(ref position) = packet {
            teleports.push(position.clone());
        }
        client.handle_packet(lp, packet).unwrap();
    }
    teleports
}
