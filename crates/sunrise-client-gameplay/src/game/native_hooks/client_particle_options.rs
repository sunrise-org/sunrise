use sunrise_level::particle_options::{ParticleOptions, ParticleType};

/// Apply `client_particle_options` to a scratch edit and reject invalid writes per field.
pub fn native_client_particle_options(
    options: &ParticleOptions,
    pos: &[f64; 3],
    velocity: &[f64; 3],
) -> mod_api::ParticleOptionsEdit {
    let original =
        mod_api::ParticleOptionsEdit::new(options.color, options.to_color, options.scale);
    let mut edit = original;
    crate::game::native_hooks::fire::fire_client_particle_options(
        options, &mut edit, pos, velocity,
    );
    let color_valid = edit.color.iter().all(|c| c.is_finite())
        && (!options.ty.is_item_crumb() || edit.color.iter().all(|c| (0.0..=1.0).contains(c)));
    if !color_valid {
        edit.color = original.color;
    }
    if !edit.to_color.iter().all(|c| c.is_finite()) {
        edit.to_color = original.to_color;
    }
    if !edit.scale.is_finite() {
        edit.scale = original.scale;
    }
    if matches!(
        options.ty,
        ParticleType::Dust | ParticleType::DustColorTransition
    ) {
        edit.scale = edit.scale.clamp(0.01, 4.0);
    }
    edit
}
