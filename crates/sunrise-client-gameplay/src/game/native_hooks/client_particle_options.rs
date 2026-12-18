use sunrise_level::particle_options::ParticleOptions;

/// After `client_particle_add` lets a particle through and before it is created: the
/// client's mods may recolour or resize it by writing `color`, `to_color` and `scale`
/// on a scratch copy of its options. Only those three fields are copied back, each
/// only when the listeners left it finite, so the particle kind and its other
/// parameters stay the game's and a non-finite write keeps the game's value. The
/// particle engine calls it through its `particle_options` slot, which
/// `ClientGame::sync_render_hooks` fills only while an enabled mod listens.
pub fn native_client_particle_options(
    options: &mut ParticleOptions,
    pos: &[f64; 3],
    velocity: &[f64; 3],
) {
    let mut scratch = options.clone();
    crate::game::native_hooks::fire::fire_client_particle_options(&mut scratch, pos, velocity);
    if scratch.color.iter().all(|c| c.is_finite()) {
        options.color = scratch.color;
    }
    if scratch.to_color.iter().all(|c| c.is_finite()) {
        options.to_color = scratch.to_color;
    }
    if scratch.scale.is_finite() {
        options.scale = scratch.scale;
    }
}
