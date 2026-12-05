use super::commands_common::Target;
use mod_api::LivingRef;

impl crate::game::ClientGame<'_> {
    /// Narrow a client entity handle to `LivingRef` for entities whose synced
    /// equipment the client holds (local player, tracked mobs/remote players,
    /// and tracked armor stands). Local-player-only reads still gate on
    /// `client_living_read_target`, which resolves only `Target::Player`.
    pub(in crate::game) fn client_living_narrow(
        &self,
        entity: mod_api::EntityRef,
    ) -> Option<LivingRef> {
        match self.native_client_entity_target(entity)? {
            Target::Player | Target::Mob(_) | Target::Stand(_) => Some(LivingRef::new(entity)),
            _ => None,
        }
    }

    pub(in crate::game) fn client_living_read_target(&self, living: LivingRef) -> Option<Target> {
        match self.native_client_entity_target(living.entity())? {
            Target::Player => Some(Target::Player),
            _ => None,
        }
    }

    pub(in crate::game) fn client_living_target_alive(&self, _id: u32) -> bool {
        false
    }

    pub(in crate::game) fn client_living_absorption(&self, living: LivingRef) -> Option<f32> {
        let Target::Player = self.client_living_read_target(living)? else {
            return None;
        };
        Some(self.common.player.as_ref()?.health.absorption())
    }

    pub(in crate::game) fn client_living_attribute_value(
        &self,
        living: LivingRef,
        id: &str,
    ) -> Option<f64> {
        let Target::Player = self.client_living_read_target(living)? else {
            return None;
        };
        let player = self.common.player.as_ref()?;
        let key = player.attributes.key(id)?;
        player
            .attributes
            .value(Some(key), sunrise_world::attribute_map::ValueKind::Computed)
            .ok()
    }

    pub(in crate::game) fn client_living_equipment_stack(
        &self,
        living: LivingRef,
        slot: mod_api::EquipmentSlot,
    ) -> Option<sunrise_sim::mobs::finalize::EquipmentRead<'_>> {
        use mod_api::EquipmentSlot;
        match self.native_client_entity_target(living.entity())? {
            Target::Player => {
                let stack = match slot {
                    EquipmentSlot::MainHand => {
                        self.common.inventory.get(self.common.selected)?.as_ref()
                    }
                    EquipmentSlot::OffHand => self.common.offhand.as_ref(),
                    EquipmentSlot::Head => self.common.armor[0].as_ref(),
                    EquipmentSlot::Chest => self.common.armor[1].as_ref(),
                    EquipmentSlot::Legs => self.common.armor[2].as_ref(),
                    EquipmentSlot::Feet => self.common.armor[3].as_ref(),
                    EquipmentSlot::Body | EquipmentSlot::Saddle => {
                        self.common.equipment.get(slot as usize)
                    }
                }?;
                Some(sunrise_sim::mobs::finalize::EquipmentRead::resident(stack))
            }
            Target::Mob(id) => {
                let mob = self
                    .common
                    .entities
                    .mobs
                    .iter()
                    .find(|m| m.core.id == id && !m.removed)?;
                sunrise_gameplay_common::game::native_living_body::body_equipment(
                    sunrise_sim::health::LivingBody::Mob(mob),
                    slot,
                )
            }
            Target::Stand(id) => {
                let stand = self
                    .common
                    .entities
                    .armor_stands
                    .iter()
                    .find(|a| a.core.id == id)?;
                let stack = stand.equipment.get(slot as usize)?;
                Some(sunrise_sim::mobs::finalize::EquipmentRead::resident(stack))
            }
            _ => None,
        }
    }

    pub(in crate::game) fn client_living_use_ticks(
        &self,
        living: LivingRef,
    ) -> Option<Option<u32>> {
        let Target::Player = self.client_living_read_target(living)? else {
            return None;
        };
        Some(self.common.using.map(|(_, ticks)| ticks))
    }

    pub(in crate::game) fn client_living_used_item_hand(
        &self,
        living: LivingRef,
    ) -> Option<mod_api::Hand> {
        let Target::Player = self.client_living_read_target(living)? else {
            return None;
        };
        self.common.used_hand()
    }

    pub(in crate::game) fn client_item_combat_actor(
        &self,
        actor: LivingRef,
    ) -> Option<(bool, bool, f64, bool)> {
        let Target::Player = self.client_living_read_target(actor)? else {
            return None;
        };
        let p = self.common.player.as_ref()?;
        Some((true, self.common.creative, p.fall_distance, p.fall_flying))
    }
}
