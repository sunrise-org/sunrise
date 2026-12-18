//! Recolouring or resizing a particle `client_particle_add` let through.

pub trait Hooks {
    /// A particle `client_particle_add` let through is about to be created: write
    /// `options.color`, `options.to_color` or `options.scale` to recolour or resize it
    /// where its provider reads those fields (dust, dust colour transitions, spells,
    /// entity effects, tinted leaves, item crumbs and the other option families that
    /// carry a colour or a scale). Only those three fields are taken; the particle kind
    /// and its other parameters stay the game's, so a mod that wants a different
    /// particle still cancels in `client_particle_add` and adds its own. `pos` and
    /// `velocity` are the final values `client_particle_add` left, read-only here. A
    /// particle `client_particle_add` cancelled is not asked about. A field left
    /// non-finite keeps the game's value for that field; the other fields are still
    /// taken. Later listeners see earlier listeners' writes. A panicking listener is
    /// contained and the particle goes on as that listener found it. The listener has
    /// no host: it runs inside the particle engine, so a mod keeps what it needs in its
    /// own state, updated from `client_tick`. With no enabled listener the cost is one
    /// check per particle. Client-side. Diverges from upstream: new hook.
    #[hook(
        receiver = "associated",
        dispatch = "flat",
        side = "client",
        contract = "listen"
    )]
    fn client_particle_options(options: &mut ParticleOptions, pos: &[f64; 3], velocity: &[f64; 3]);
}
