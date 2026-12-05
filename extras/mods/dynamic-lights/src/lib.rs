//! Sunrise Dynamic Lights — built-in typed-API client mod (`sunrise_dynamic_lights`).
//!
//! Emits frame-local [`mod_api::DynamicLight`] sources through the typed `visuals` hook for:
//! - the local player's held items (main/off hand) and burning state (when not spectating),
//! - nearby tracked mobs, remote players, and armor stands holding glowing items or burning,
//! - nearby dropped glowing or burning item entities.
//!
//! Off by default (`default_enabled = false`) and toggled in the launcher's Sunrise Extras menu
//! without rebuilding on both static and dylib game binaries.

use mod_api::{
    ClientHost, DynamicLight, EntityRef, Hand, Hooks, HostBlockStates, Identifier, ItemKey,
    VisualsEvent,
};
use std::collections::HashMap;
use std::ops::ControlFlow;
use std::sync::Mutex;

/// Built-in mod identifier (matches `id` in `sunrise-mod.toml`).
pub const MOD_ID: &str = "sunrise_dynamic_lights";

/// Embedded `sunrise-mod.toml` — single source of truth for `sunrise_game::BuiltInMod`.
pub const MANIFEST_TOML: &str = include_str!("../sunrise-mod.toml");

/// Light level emitted by an entity on fire (matching fire / lit campfire).
const BURNING_LEVEL: u8 = 15;

/// Selection reach around the camera, in blocks, matching the renderer's `dynamic_light` reach.
const REACH: f64 = 96.0;

/// Vertical light offset above the local player's feet, in blocks.
const PLAYER_Y_OFFSET: f64 = 1.2;

/// Vertical light offset above a dropped item's feet, in blocks.
const DROPPED_Y_OFFSET: f64 = 0.25;

/// Fraction of a living entity's bounding-box height where its dynamic light sits.
const LIVING_HEIGHT_FRACTION: f64 = 0.6;

/// Fallback bounding-box height if a living entity has no readable box.
const DEFAULT_LIVING_HEIGHT: f64 = 1.8;

#[derive(Default)]
struct LuminanceCache {
    lava_bucket_checked: bool,
    lava_bucket: Option<ItemKey>,
    levels: HashMap<ItemKey, u8>,
}

impl LuminanceCache {
    fn level_of(&mut self, host: &dyn ClientHost, item: ItemKey) -> u8 {
        if let Some(&level) = self.levels.get(&item) {
            return level;
        }
        if !self.lava_bucket_checked {
            self.lava_bucket = Identifier::parse("minecraft:lava_bucket")
                .ok()
                .and_then(|id| host.item_key(&id));
            self.lava_bucket_checked = true;
        }
        let level = if self.lava_bucket == Some(item) {
            15
        } else {
            host.item_block(item)
                .and_then(|block| host.block_state_default(block))
                .and_then(|state| host.block_states().light_emission(state))
                .unwrap_or(0)
        };
        self.levels.insert(item, level);
        level
    }
}

/// Built-in dynamic lights mod instance.
#[derive(Default)]
pub struct DynamicLightsMod {
    cache: Mutex<LuminanceCache>,
}

/// Entry point registered by `sunrise-official`'s `BUILTINS` discovery.
pub fn mod_hooks() -> Box<dyn Hooks> {
    Box::new(DynamicLightsMod::default())
}

fn lerp_pos(previous: Option<[f64; 3]>, current: [f64; 3], alpha: f64) -> [f64; 3] {
    match previous {
        Some(prev) => [
            prev[0] + (current[0] - prev[0]) * alpha,
            prev[1] + (current[1] - prev[1]) * alpha,
            prev[2] + (current[2] - prev[2]) * alpha,
        ],
        None => current,
    }
}

fn brighter_level(main_hand: u8, off_hand: u8, on_fire: bool) -> u8 {
    let held = main_hand.max(off_hand);
    if on_fire {
        held.max(BURNING_LEVEL)
    } else {
        held
    }
}

fn entity_light_pos(
    host: &dyn ClientHost,
    entity: EntityRef,
    alpha: f64,
    y_offset: f64,
) -> Option<[f64; 3]> {
    let current = entity.position(host)?;
    let pos = lerp_pos(entity.previous_position(host), current, alpha);
    Some([pos[0], pos[1] + y_offset, pos[2]])
}

#[mod_api::__subscriptions]
impl Hooks for DynamicLightsMod {
    fn visuals(&self, host: &dyn ClientHost, event: &mut VisualsEvent<'_>) {
        let Some(camera) = host.camera() else {
            return;
        };
        let Some(local_player) = host.local_player() else {
            return;
        };
        let local_entity = local_player.entity();
        let Some(level) = local_entity.level(host) else {
            return;
        };
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());

        // Local player: interpolated with camera.partial_tick so first-person movement stays smooth
        // even when the world tick rate is frozen.
        if !local_player.is_spectator(host).unwrap_or(false)
            && let Some(living) = host.living(local_entity)
        {
            let main = living
                .with_hand_item(host, Hand::Main, |stack| cache.level_of(host, stack.item()))
                .unwrap_or(0);
            let off = living
                .with_hand_item(host, Hand::Off, |stack| cache.level_of(host, stack.item()))
                .unwrap_or(0);
            let light = brighter_level(main, off, local_entity.is_on_fire(host).unwrap_or(false));
            if light > 0
                && let Some(at) = entity_light_pos(
                    host,
                    local_entity,
                    f64::from(camera.partial_tick),
                    PLAYER_Y_OFFSET,
                )
            {
                event.block_lights.push(DynamicLight::new(at, light));
            }
        }

        // Nearby tracked entities: interpolated with event.partial_tick (world interpolation fraction).
        let world_alpha = f64::from(event.partial_tick);
        let cam = camera.position;
        let min = [cam[0] - REACH, cam[1] - REACH, cam[2] - REACH];
        let max = [cam[0] + REACH, cam[1] + REACH, cam[2] + REACH];
        let _ = level.visit_entities_in(host, min, max, &mut |entity| {
            if entity == local_entity {
                return ControlFlow::Continue(());
            }
            if let Some(item_entity) = host.item_entity(entity) {
                let stack_level = item_entity
                    .with_stack(host, |stack| cache.level_of(host, stack.item()))
                    .unwrap_or(0);
                let light =
                    brighter_level(stack_level, 0, entity.is_on_fire(host).unwrap_or(false));
                if light > 0
                    && let Some(at) = entity_light_pos(host, entity, world_alpha, DROPPED_Y_OFFSET)
                {
                    event.block_lights.push(DynamicLight::new(at, light));
                }
            } else if let Some(living) = host.living(entity) {
                let main = living
                    .with_hand_item(host, Hand::Main, |stack| cache.level_of(host, stack.item()))
                    .unwrap_or(0);
                let off = living
                    .with_hand_item(host, Hand::Off, |stack| cache.level_of(host, stack.item()))
                    .unwrap_or(0);
                let light = brighter_level(main, off, entity.is_on_fire(host).unwrap_or(false));
                if light > 0 {
                    let height = entity
                        .bounding_box(host)
                        .map_or(DEFAULT_LIVING_HEIGHT, |[lo, hi]| hi[1] - lo[1]);
                    if let Some(at) =
                        entity_light_pos(host, entity, world_alpha, height * LIVING_HEIGHT_FRACTION)
                    {
                        event.block_lights.push(DynamicLight::new(at, light));
                    }
                }
            }
            ControlFlow::Continue(())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lerp_pos_interpolates_and_handles_frozen_and_missing_previous() {
        assert_eq!(
            lerp_pos(Some([0.0, 64.0, 0.0]), [2.0, 66.0, 4.0], 0.0),
            [0.0, 64.0, 0.0]
        );
        assert_eq!(
            lerp_pos(Some([0.0, 64.0, 0.0]), [2.0, 66.0, 4.0], 0.5),
            [1.0, 65.0, 2.0]
        );
        assert_eq!(
            lerp_pos(Some([0.0, 64.0, 0.0]), [2.0, 66.0, 4.0], 1.0),
            [2.0, 66.0, 4.0]
        );
        assert_eq!(lerp_pos(None, [2.0, 66.0, 4.0], 0.25), [2.0, 66.0, 4.0]);
    }

    #[test]
    fn brighter_level_picks_brightest_hand_or_burning() {
        assert_eq!(brighter_level(0, 0, false), 0);
        assert_eq!(brighter_level(14, 7, false), 14);
        assert_eq!(brighter_level(7, 15, false), 15);
        assert_eq!(brighter_level(14, 0, true), 15);
        assert_eq!(brighter_level(0, 0, true), 15);
    }

    #[test]
    fn manifest_is_client_builtin_and_off_by_default() {
        assert!(MANIFEST_TOML.contains("id = \"sunrise_dynamic_lights\""));
        assert!(MANIFEST_TOML.contains("side = \"client\""));
        assert!(MANIFEST_TOML.contains("builtin = true"));
        assert!(MANIFEST_TOML.contains("default_enabled = false"));
        assert!(!MANIFEST_TOML.contains("library = true"));
    }
}
