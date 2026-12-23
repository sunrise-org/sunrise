//! The render crate's mod hook slots (`sunrise_client_render::mod_hooks`), filled while a mod listens.
use crate::game::ClientGame;
use mod_api::HookId;
use sunrise_client_render::mod_hooks::{ModHooks, ParticleHook, ParticleOutcome};
use sunrise_level::particle_options::ParticleOptions;

impl ClientGame<'_> {
    /// Fill the render crate's particle hook slot while an enabled mod listens to either particle hook.
    pub(in crate::game) fn sync_render_hooks(&mut self) {
        let window = self.common.native_window();
        let listened = |hook| window && mod_api::__private::enabled_listened(hook);
        let particle = match (
            listened(HookId::ClientParticleAdd),
            listened(HookId::ClientParticleOptions),
        ) {
            (false, false) => None,
            (true, false) => Some(particle_add_only as ParticleHook),
            (false, true) => Some(particle_options_only as ParticleHook),
            (true, true) => Some(particle_both as ParticleHook),
        };
        self.client.particles.0.set_mod_hooks(ModHooks { particle });
    }
}

/// Dispatch only `client_particle_add`: dropping on cancel, otherwise keeping the particle.
fn particle_add_only(
    options: &ParticleOptions,
    pos: &mut [f64; 3],
    velocity: &mut [f64; 3],
    override_limiter: bool,
    always_show: bool,
) -> ParticleOutcome {
    let mut cancel = false;
    crate::game::native_hooks::client_particle_add::native_client_particle_add(
        options,
        pos,
        velocity,
        override_limiter,
        always_show,
        &mut cancel,
    );
    if cancel {
        ParticleOutcome::Drop
    } else {
        ParticleOutcome::Keep
    }
}

/// Dispatch only `client_particle_options`, returning the validated edit or keeping when unchanged.
fn particle_options_only(
    options: &ParticleOptions,
    pos: &mut [f64; 3],
    velocity: &mut [f64; 3],
    _override_limiter: bool,
    _always_show: bool,
) -> ParticleOutcome {
    let edit = crate::game::native_hooks::client_particle_options::native_client_particle_options(
        options, pos, velocity,
    );
    if edit.color == options.color
        && edit.to_color == options.to_color
        && edit.scale == options.scale
    {
        ParticleOutcome::Keep
    } else {
        ParticleOutcome::Edit {
            color: edit.color,
            to_color: edit.to_color,
            scale: edit.scale,
        }
    }
}

/// Dispatch `client_particle_add` then `client_particle_options`, dropping on cancel before editing.
fn particle_both(
    options: &ParticleOptions,
    pos: &mut [f64; 3],
    velocity: &mut [f64; 3],
    override_limiter: bool,
    always_show: bool,
) -> ParticleOutcome {
    let mut cancel = false;
    crate::game::native_hooks::client_particle_add::native_client_particle_add(
        options,
        pos,
        velocity,
        override_limiter,
        always_show,
        &mut cancel,
    );
    if cancel {
        return ParticleOutcome::Drop;
    }
    particle_options_only(options, pos, velocity, override_limiter, always_show)
}
