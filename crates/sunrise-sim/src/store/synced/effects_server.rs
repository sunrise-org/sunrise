use super::super::classes_generated::{EffectId, SlotSpec};
use super::super::key::Occupant;

/// Side marker for the dispatcher that runs `on_set` effects inside a server `Edit`.
pub enum Server {}

/// Runs one generated `EffectId` on side `S` through the edit that wrote the slot.
pub trait SyncedEffects<S, O: Occupant> {
    fn run_effect(&mut self, at: O, effect: EffectId);
}

/// The server bodies of every `onSyncedDataUpdated` override the generator places in an `on_set` list.
pub trait ServerEffectBodies<O: Occupant> {
    fn refresh_dimensions(&mut self, at: O);
    fn display_update_culling(&mut self, at: O);
    fn display_latch_start_tick(&mut self, at: O);
    fn display_latch_interpolation_duration(&mut self, at: O);
    fn display_latch_render_state(&mut self, at: O);
    fn armadillo_reset_state_ticks(&mut self, at: O);
    fn camel_sync_dash_cooldown(&mut self, at: O);
    fn nautilus_sync_dash_cooldown(&mut self, at: O);
    fn frog_pose_animations(&mut self, at: O);
    fn sniffer_sync_state_and_dimensions(&mut self, at: O);
    fn armor_stand_sync_client_flags(&mut self, at: O);
    fn hanging_set_direction(&mut self, at: O);
    fn item_frame_on_item_changed(&mut self, at: O);
    fn hanging_recalculate_bounding_box(&mut self, at: O);
    fn guardian_reset_attack_target(&mut self, at: O);
    fn phantom_update_size_info(&mut self, at: O);
    fn shulker_rebuild_bounding_box(&mut self, at: O);
    fn cube_mob_sync_size(&mut self, at: O);
    fn sulfur_cube_sync_fuse(&mut self, at: O);
    fn warden_pose_animations(&mut self, at: O);
    fn fishing_hook_sync_hooked_entity(&mut self, at: O);
    fn fishing_hook_sync_biting(&mut self, at: O);
    fn arrow_sync_in_ground_shake(&mut self, at: O);
    fn command_cart_sync_last_output(&mut self, at: O);
    fn command_cart_sync_command(&mut self, at: O);
}

impl<O: Occupant, H: ServerEffectBodies<O>> SyncedEffects<Server, O> for H {
    fn run_effect(&mut self, at: O, effect: EffectId) {
        match effect {
            EffectId::RefreshDimensions => self.refresh_dimensions(at),
            EffectId::DisplayUpdateCulling => self.display_update_culling(at),
            EffectId::DisplayLatchStartTick => self.display_latch_start_tick(at),
            EffectId::DisplayLatchInterpolationDuration => {
                self.display_latch_interpolation_duration(at)
            }
            EffectId::DisplayLatchRenderState => self.display_latch_render_state(at),
            EffectId::ArmadilloResetStateTicks => self.armadillo_reset_state_ticks(at),
            EffectId::CamelSyncDashCooldown => self.camel_sync_dash_cooldown(at),
            EffectId::NautilusSyncDashCooldown => self.nautilus_sync_dash_cooldown(at),
            EffectId::FrogPoseAnimations => self.frog_pose_animations(at),
            EffectId::SnifferSyncStateAndDimensions => self.sniffer_sync_state_and_dimensions(at),
            EffectId::ArmorStandSyncClientFlags => self.armor_stand_sync_client_flags(at),
            EffectId::HangingSetDirection => self.hanging_set_direction(at),
            EffectId::ItemFrameOnItemChanged => self.item_frame_on_item_changed(at),
            EffectId::HangingRecalculateBoundingBox => self.hanging_recalculate_bounding_box(at),
            EffectId::GuardianResetAttackTarget => self.guardian_reset_attack_target(at),
            EffectId::PhantomUpdateSizeInfo => self.phantom_update_size_info(at),
            EffectId::ShulkerRebuildBoundingBox => self.shulker_rebuild_bounding_box(at),
            EffectId::CubeMobSyncSize => self.cube_mob_sync_size(at),
            EffectId::SulfurCubeSyncFuse => self.sulfur_cube_sync_fuse(at),
            EffectId::WardenPoseAnimations => self.warden_pose_animations(at),
            EffectId::FishingHookSyncHookedEntity => self.fishing_hook_sync_hooked_entity(at),
            EffectId::FishingHookSyncBiting => self.fishing_hook_sync_biting(at),
            EffectId::ArrowSyncInGroundShake => self.arrow_sync_in_ground_shake(at),
            EffectId::CommandCartSyncLastOutput => self.command_cart_sync_last_output(at),
            EffectId::CommandCartSyncCommand => self.command_cart_sync_command(at),
            EffectId::LivingSetPosToBed
            | EffectId::LivingSyncUseItem
            | EffectId::LocalPlayerSyncUseItem
            | EffectId::LocalPlayerElytraSound
            | EffectId::MannequinUpdateSkin
            | EffectId::DisplaySetPosRotInterpLength
            | EffectId::SteeringOnSynced
            | EffectId::EnderDragonSyncPhase
            | EffectId::EndermanPlayStareSound
            | EffectId::BreezePoseAnimations => {
                unreachable!("client-only synced effect {effect:?} in a server on_set list")
            }
        }
    }
}

/// Vanilla `SynchedEntityData.set` step 4: runs the slot's `on_set` effects in generated order.
pub fn run_on_set<O: Occupant, H: SyncedEffects<Server, O> + ?Sized>(
    host: &mut H,
    at: O,
    slot: &SlotSpec,
) {
    for &effect in slot.on_set {
        host.run_effect(at, effect);
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::classes_generated::{CLASSES, EffectId};

    const CLIENT_ONLY: [EffectId; 10] = [
        EffectId::LivingSetPosToBed,
        EffectId::LivingSyncUseItem,
        EffectId::LocalPlayerSyncUseItem,
        EffectId::LocalPlayerElytraSound,
        EffectId::MannequinUpdateSkin,
        EffectId::DisplaySetPosRotInterpLength,
        EffectId::SteeringOnSynced,
        EffectId::EnderDragonSyncPhase,
        EffectId::EndermanPlayStareSound,
        EffectId::BreezePoseAnimations,
    ];

    #[test]
    fn no_generated_on_set_list_names_a_client_only_effect() {
        for class in &CLASSES {
            for slot in class.slots {
                for effect in slot.on_set {
                    assert!(
                        !CLIENT_ONLY.contains(effect),
                        "{}[{}] on_set names client-only {effect:?}",
                        class.java,
                        slot.index
                    );
                }
            }
        }
    }
}
