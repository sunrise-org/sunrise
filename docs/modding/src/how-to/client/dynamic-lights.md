# Dynamic lights and world-frame visuals

The client `visuals` hook runs once per visible world frame after camera extraction and collects
frame-local visual sources:

- `event.block_lights: &mut Vec<DynamicLight>` — world-space dynamic block lights (`DynamicLight::new(at, level)`, levels `1..=15`) that raise vertex block light **before** lightmap sampling (`max(block_light, level - distance)`) without touching chunk lighting, meshes, or saves.
- `event.lights: &mut Vec<ColoredLight>` — camera-local additive RGB lights applied **after** lightmap sampling.
- `event.rims: &mut Vec<BlockRim>` — depth-tested block outline edges.

## Interpolation and camera access

Inside `visuals`, `host.camera()` holds the current frame's extracted camera (`position`, `partial_tick`, matrices).
`event.partial_tick` carries the world interpolation fraction for moving entities (`DeltaTracker.getGameTimeDeltaPartialTick(false)`), which stays frozen when the world tick rate is frozen while `camera.partial_tick` continues advancing for the camera and local player.

## Selection and lifetime

Across all `visuals` listeners, Sunrise selects the nearest 16 valid `DynamicLight` entries within
96 blocks of the camera (stable on equal distance; non-finite positions and level `0` are ignored,
and levels above `15` clamp to `15`). The selected lights feed terrain, visibility-buffer, and entity
lighting as well as the shader-pack `sunriseDynamicLightCount` and `sunriseDynamicLight0..15`
uniforms.

Requests are frame-local: disabling a mod, leaving a world, or stopping submission clears the lights
on the next frame with no retained state.

## Reading tracked entities on the client

Client `visuals` listeners can inspect nearby tracked entities through `level.visit_entities_in` and
read their synchronized items:

- Dropped items: `host.item_entity(entity)` and `ItemEntityRef::with_stack(host, ...)` (`ItemEntity.getItem`).
- Tracked living entities (local player, mobs, remote players, and armor stands): `host.living(entity)` and `LivingRef::with_equipment` / `with_hand_item` (`LivingEntity.getItemBySlot` / `getItemInHand`).
- Block light emission for a held or dropped item: `host.item_block(item)` → `host.block_state_default(block)` → `host.block_states().light_emission(state)`.
