use crate::game::ClientGame;
use sunrise_sim::mobs::zombie_villager;

impl ClientGame<'_> {
    /// `ZombieVillager.handleEntityEvent(16)`: only the client plays the cure sound.
    pub(in crate::game::client_side) fn zombie_villager_cure_sound(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        id: u32,
    ) {
        if let Some(m) = lp
            .common
            .lv
            .entities
            .mobs
            .iter_mut()
            .find(|m| m.core.id == id)
            && let Some(sunrise_sim::mobs::MobEvent::Sound(name, at, volume, pitch)) =
                zombie_villager::cure_sound(m)
        {
            self.play_audio_unshared(lp, &format!("minecraft:{name}"), Some(at), volume, pitch);
        }
    }
}
