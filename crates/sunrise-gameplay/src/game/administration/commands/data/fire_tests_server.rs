use super::Target;

pub fn target_exists(
    _game: &crate::game::ServerGame<'_>,
    lp: &crate::game::server_side::ServerTurn,
    target: Target,
) -> bool {
    match target {
        Target::Other(id) => lp.lv.others.0.iter().any(|o| o.id == id),
        Target::Fangs(id) => lp.common.lv.entities.fangs.list.iter().any(|f| f.id == id),
        Target::Spawner(id) => lp
            .common
            .lv
            .entities
            .ominous_spawners
            .iter()
            .any(|s| s.id == id),
        Target::Cloud(id) => lp
            .common
            .lv
            .entities
            .breath_clouds
            .iter()
            .any(|c| c.id == id),
        Target::Projectile(id) => lp
            .common
            .lv
            .entities
            .projectiles
            .iter()
            .any(|p| p.core.id == id),
        _ => false,
    }
}

pub fn tick_fire_entities(
    game: &mut crate::game::ServerGame<'_>,
    lp: &mut crate::game::server_side::ServerTurn,
) {
    game.server.ticked_entities_through = u32::MAX;
    game.tick_summoned_eyes(lp);
    game.tick_fangs(lp);
    game.tick_ominous_item_spawners(lp);
    game.tick_potion_clouds(lp);
    game.tick_projectiles_now(lp).unwrap();
}
