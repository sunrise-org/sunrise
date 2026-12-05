//! The `visuals` hook: declarations the mod API generator reads (see `hooks/mod.rs`).

pub trait Hooks {
    /// The world frame's local, world-space rim, colored-light, and dynamic
    /// block-light sources.
    ///
    /// `partial_tick` is the world interpolation fraction for moving entities
    /// (`DeltaTracker.getGameTimeDeltaPartialTick(false)`), distinct from
    /// `host.camera().partial_tick` when the world is frozen. `host.camera()`
    /// holds this frame's extracted camera.
    ///
    /// Push requests; Sunrise validates and selects them before rendering.
    /// `block_lights` raise vertex block light before lightmap sampling (up to
    /// 16 nearest within 96 blocks of the camera across all listeners, stable on
    /// equal distance, levels clamped to `1..=15`, non-finite positions and `0`
    /// ignored) and feed the shader-pack `sunriseDynamicLight*` uniforms.
    /// `lights` (`ColoredLight`) add RGB after lightmap sampling.
    /// Called only while a world is visible.
    #[hook(
        target = "sunrise_client_gameplay::game::native_hooks::base::ClientGame<'_>::native_visuals",
        receiver = "read",
        dispatch = "flat",
        side = "client",
        contract = "listen",
        neoforge = "none (Sunrise-only; NeoForge has no counterpart)",
        version = 2
    )]
    fn visuals(
        partial_tick: f32,
        rims: &mut Vec<BlockRim>,
        lights: &mut Vec<ColoredLight>,
        block_lights: &mut Vec<DynamicLight>,
    );
}
