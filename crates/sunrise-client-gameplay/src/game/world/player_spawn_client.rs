use super::*;

impl crate::game::ClientGame<'_> {
    #[inline(always)]
    #[allow(dead_code)]
    pub(in crate::game) fn spawn_player_client(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        player: PlayerMotion,
        feet: Vec3,
        entering: bool,
    ) {
        // A saved death already dropped inventory/XP and counted the death.
        if player.health.dead_or_dying() {
            self.set_screen(lp, Screen::Dead);
            self.client.death_focus = None;
            self.client.chat_ui.died_at = Some(Instant::now());
            self.client.chat_ui.death_text = None;
            self.client.chat_ui.death_confirm = None;
            self.capture(lp, false);
        }
        self.common.previous_position = feet;
        if entering {
            // The world's first player: a server's client gets it with its
            // level (Minecraft.setLevel), which stops every sound.
            self.stop_sounds_for_new_level();
        }
        lp.common.pl.hook.discard();
        lp.common.pl.player_attachments.retire();
        self.common.resident_entities.local_player.renew();
        lp.common.pl.player = Some(Box::new(player));
        self.bind_local_player_residency(lp);
        self.client.sway = Default::default();
        self.apply_equipment(lp);
        lp.common.pl.eye = 1.62;
        self.client.previous_eye = 1.62;
        self.common.clock.reset();
        self.capture_loaded_world(lp);
    }
}

use sunrise_gameplay_common::game::held_items::HeldItemsGameExt1 as _;

use sunrise_gameplay_common::game::player_identity::PlayerIdentityGameExt1 as _;
