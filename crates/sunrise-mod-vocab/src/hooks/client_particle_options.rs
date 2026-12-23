//! Recolouring or resizing a particle `client_particle_add` let through.

pub trait Hooks {
    /// A particle `client_particle_add` let through is about to be created, with `options`
    /// read-only and `edit` for the listener's writes to `edit.color`, `edit.to_color` and
    /// `edit.scale`; the particle kind and its other parameters stay the game's.
    /// Each field is taken independently when finite: an invalid colour keeps the game's
    /// colour without discarding a scale write.
    /// An item crumb's colour must stay finite and in `0..=1` or that field keeps the game's.
    /// Scale is clamped to `0.01..=4` only for dust and dust colour transitions; other types
    /// sharing the scale field (sculk roll, shriek delay, spell power) are unclamped.
    /// Typed and mod particle providers do not read these fields, so edits do not reach them.
    /// A particle `client_particle_add` cancelled is not asked about.
    /// `pos` and `velocity` are the final values `client_particle_add` left, read-only here.
    /// Later listeners see earlier listeners' writes.
    /// A panicking listener is contained and the particle goes on as that listener found it.
    /// The listener has no host: it runs inside the particle engine, so a mod keeps what it
    /// needs in its own state, updated from `client_tick`.
    /// With no enabled listener the cost is zero.
    /// Client-side. Diverges from upstream: new hook.
    #[hook(
        receiver = "associated",
        dispatch = "flat",
        side = "client",
        contract = "listen"
    )]
    fn client_particle_options(
        options: &ParticleOptions,
        edit: &mut ParticleOptionsEdit,
        pos: &[f64; 3],
        velocity: &[f64; 3],
    );
}
