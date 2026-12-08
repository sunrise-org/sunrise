//! The looping sound instances of mobs: a bee's buzz
//! (`ClientPacketListener.postAddEntitySoundInstance`) and a guardian's
//! attack hum (entity event 21), and the riding sound of a happy ghast or nautilus. The
//! sound engine ticks them with what `start_mob_sounds` and
//! `start_riding_sound` read off the mobs.
use crate::game::ClientGame;
use sunrise_client::sound_engine::{MobSound, RiddenSound, SoundInstance};
use sunrise_level::random_source;
use sunrise_sim::mobs::{Species, bee, guardian, sniffer};

impl ClientGame<'_> {
    /// `LocalPlayer.startRiding` on a happy ghast or an `AbstractNautilus`:
    /// its riding sound (a minecart's are `start_cart_sounds`'). Then what the
    /// instance reads about the mob the player rides.
    pub(in crate::game::client_side) fn start_riding_sound(
        &mut self,
        lp: &mut crate::game::ClientTurn,
    ) -> Option<RiddenSound> {
        let ridden = lp
            .common
            .pl
            .riding
            .and_then(|id| self.client.replicas.key_by_wire_i32(id as i32))
            .and_then(|key| {
                let base = self
                    .client
                    .replica_store
                    .base(key)
                    .filter(|b| !b.is_removed())?;
                let m = lp.common.lv.bodies.mobs.get(key)?;
                let sound = RiddenSound {
                    id: base.id.get(),
                    // Vec3.length.
                    speed: base.velocity.length(),
                    silent: base.synced().silent(),
                    // Entity.isUnderWater: wasEyeInWater && isInWater.
                    underwater: m.was_eye_in_water && m.fluids.in_water,
                };
                Some((m.species(), sound))
            });
        let started = ridden
            .filter(|r| {
                matches!(
                    r.0,
                    Species::HappyGhast | Species::Nautilus | Species::ZombieNautilus
                )
            })
            .map(|r| r.1);
        if let Some(sound) = started
            && self.client.riding_sound != Some(sound.id)
            && !sound.silent
        {
            let nautilus = matches!(
                ridden.map(|r| r.0),
                Some(Species::Nautilus | Species::ZombieNautilus)
            );
            let instance = if nautilus {
                SoundInstance::riding_nautilus(&sound, random_source::create())
            } else {
                SoundInstance::riding_happy_ghast(&sound, random_source::create())
            };
            self.play_audio_instance(lp, instance, false);
        }
        self.client.riding_sound = started.map(|g| g.id);
        ridden.map(|r| r.1)
    }
    /// Start the buzz of each bee that has none (or whose anger changed, which
    /// swaps the flying loop for the aggressive one and back), forget the mobs
    /// that are gone, and read what the instances follow.
    pub(in crate::game::client_side) fn start_mob_sounds(
        &mut self,
        lp: &mut crate::game::ClientTurn,
    ) -> Vec<MobSound> {
        let game_time = self.level_data.game_time;
        let mut mobs = Vec::new();
        let mut bee_indices = Vec::new();

        for (key, m) in lp.common.lv.bodies.mobs.iter() {
            let Some(base) = self.client.replica_store.base(key) else {
                continue;
            };
            if base.is_removed() {
                continue;
            }
            let species = m.species();
            if !matches!(
                species,
                Species::Bee | Species::Guardian | Species::ElderGuardian | Species::Sniffer
            ) {
                continue;
            }
            let is_bee = species == Species::Bee;
            let position = base.position();
            let sound = MobSound {
                id: base.id.get(),
                position: [position.x, position.y, position.z],
                // Vec3.horizontalDistance.
                speed: sunrise_core::geometry::length(base.velocity.x, base.velocity.z),
                baby: m.is_baby(),
                // NeutralMob.isAngry: the anger end time is ahead.
                angry: is_bee
                    && bee::get(m).is_some_and(|b| b.anger_end > 0 && b.anger_end - game_time > 0),
                silent: base.synced().silent(),
                attack_scale: guardian::attack_scale(m),
                guardian_has_target: matches!(species, Species::Guardian | Species::ElderGuardian)
                    && m.ai.target.is_some(),
                // SnifferSoundInstance.tick.
                sniffer_digging: species == Species::Sniffer
                    && m.ai.target.is_none()
                    && sniffer::can_play_digging_sound(m),
            };
            if is_bee {
                bee_indices.push(mobs.len());
            }
            mobs.push(sound);
        }
        self.client
            .bee_sounds
            .retain(|id, _| mobs.iter().any(|m| m.id == *id));
        for &idx in &bee_indices {
            let sound = &mobs[idx];
            if self.client.bee_sounds.get(&sound.id) != Some(&sound.angry) {
                self.client.bee_sounds.insert(sound.id, sound.angry);
                let instance = SoundInstance::bee(sound, sound.angry, random_source::create());
                self.play_audio_instance(lp, instance, false);
            }
        }
        mobs
    }

    /// `ClientPacketListener.handleEntityEvent` 21 starts a fresh instance
    /// for every guardian attack event, even while an earlier one plays.
    pub(in crate::game::client_side) fn start_guardian_sound(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        id: u32,
    ) {
        let Some(key) = self.client.replicas.key_by_wire_i32(id as i32) else {
            return;
        };
        let Some(m) = lp.common.lv.bodies.mobs.get(key) else {
            return;
        };
        let Some(base) = self.client.replica_store.base(key) else {
            return;
        };
        if base.is_removed() || !matches!(m.species(), Species::Guardian | Species::ElderGuardian) {
            return;
        }
        let position = base.position();
        let sound = MobSound {
            id,
            position: [position.x, position.y, position.z],
            speed: 0.0,
            baby: false,
            angry: false,
            silent: base.synced().silent(),
            attack_scale: guardian::attack_scale(m),
            guardian_has_target: m.ai.target.is_some(),
            sniffer_digging: false,
        };
        let instance = SoundInstance::guardian_attack(&sound, random_source::create());
        self.play_audio_instance(lp, instance, false);
    }

    /// `ClientPacketListener.handleEntityEvent` 63: a sniffer's digging
    /// sound loop starts (`SnifferSoundInstance`).
    pub(in crate::game::client_side) fn start_sniffer_digging_sound(
        &mut self,
        lp: &mut crate::game::ClientTurn,
        id: u32,
    ) {
        let Some(key) = self.client.replicas.key_by_wire_i32(id as i32) else {
            return;
        };
        let Some(m) = lp.common.lv.bodies.mobs.get(key) else {
            return;
        };
        let Some(base) = self.client.replica_store.base(key) else {
            return;
        };
        if m.species() != Species::Sniffer || base.synced().silent() {
            return;
        }
        let instance = SoundInstance::sniffer(id, random_source::create());
        self.play_audio_instance(lp, instance, false);
    }
}
