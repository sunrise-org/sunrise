//! Mod hooks the render crate reaches first, answered by the game above it.
//!
//! The render crate never names the mod host. The particle engine holds a [`ModHooks`] with
//! one particle slot combining `client_particle_add` and `client_particle_options`, a plain
//! function the game installs while at least one enabled mod listens to either hook and
//! clears otherwise, so with no listener spawning costs the one `Option` check it already
//! paid. The game keeps every engine's copy current once per client tick, which follows mods
//! loading, being switched off and unloading. The installed function dispatches to the mods
//! and contains a panicking listener.
use crate::particles::ParticleOptions;

/// What the particle hook decides for a particle, with any option edits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ParticleOutcome {
    /// Drop the particle.
    Drop,
    /// Keep the particle unchanged.
    Keep,
    /// Keep the particle with edited colour, target colour and scale.
    Edit {
        color: [f32; 4],
        to_color: [f32; 3],
        scale: f32,
    },
}

/// `client_particle_add` + `client_particle_options`, called for each particle with its final position and velocity.
pub type ParticleHook =
    fn(&ParticleOptions, &mut [f64; 3], &mut [f64; 3], bool, bool) -> ParticleOutcome;

/// The installed slots, one per hook; `None` while no enabled mod listens.
#[derive(Clone, Copy, Debug, Default)]
pub struct ModHooks {
    /// [`ParticleHook`], called by `ParticleEngine` for every particle it is asked to add.
    pub particle: Option<ParticleHook>,
}
