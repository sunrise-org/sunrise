use crate::game::ServerGame;
use sunrise_sim::mobs::Who;
use sunrise_sim::store::key::EntityKey;

impl ServerGame<'_> {
    /// A named name tag names the mob under the crosshair.
    pub(in crate::game::server_side) fn name_mob(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
    ) -> bool {
        // `NameTagItem`: the mob takes the tag's `custom_name` component, style and all.
        let Some((name, text)) = self
            .common
            .held(&lp.common)
            .filter(|h| &*h.item == "minecraft:name_tag")
            .and_then(|h| {
                let text = h.data()?.other("minecraft:custom_name");
                Some((
                    h.custom_name()?,
                    text.map(sunrise_sim::entity_nbt::name_text),
                ))
            })
        else {
            return false;
        };
        let lv = &mut lp.common.lv;
        let Some(base) = lv.store.base(key) else {
            return false;
        };
        let (entity_id, position) = (base.id.get(), base.position());
        let Some(m) = lv.bodies.mobs.get_mut(key) else {
            return false;
        };
        if !m.alive() {
            return false;
        }
        let entity_name = name.clone();
        m.custom_name = Some(name);
        m.custom_name_text = text;
        m.persistent = true;
        let at = [position.x, position.y, position.z];
        // itemStack.shrink(1); `Player.interactOn` puts a creative player's
        // count back, which `consume_held` skips for them.
        self.consume_held(lp);
        // `Mob.interact`: the tag consumed the use, so
        // `gameEvent(GameEvent.ENTITY_INTERACT, player)` at the mob.
        let ctx = self.who_context(lp, Some(Who::Player), None);
        self.post_game_event(lp, "minecraft:entity_interact", at, ctx);
        self.swing_arm(lp);
        if let (Some(player), Some(player_name)) = (
            self.server.players.actor_uuid(),
            self.server.players.actor_name().map(str::to_owned),
        ) {
            self.native_player_name_entity(lp, player, &player_name, entity_id, &entity_name);
        }
        true
    }
}

use sunrise_gameplay_common::game::side_ops::presentation::PresentationSideGameExt as _;

use sunrise_gameplay_common::game::item_use_stacks::ItemUseStacksGameExt1 as _;
