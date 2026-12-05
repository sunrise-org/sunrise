use super::*;

impl LevelView<'_> {
    /// `IBlockExtension.canSustainPlant` for the soil `query.ground` at
    /// `query.ground_pos` and the plant `query.plant` on its `query.facing` side,
    /// asked before the plant's own rule: `Some(true)` lets the plant stand there,
    /// `Some(false)` refuses it, and left `None` the plant's own rule answers.
    /// Answer only for your own soil. The level is read-only. Asked on both sides:
    /// a client asks it from its placement prediction and its own shape updates.
    #[inline(always)]
    pub(in crate::game) fn native_can_sustain_plant(
        &self,
        dimension: LevelDimension,
        query: sunrise_world::level::SoilQuery,
        sustains: &mut Option<bool>,
        inert: &mut bool,
    ) {
        let sunrise_world::level::SoilQuery {
            plant: state,
            ground,
            ground_pos,
            facing,
        } = query;
        // The dispatch's own listener check, before the guard: with no soil Part the
        // survival rules that ask this pay one load.
        if !mod_api::__private::has_part_hook(mod_api::HookId::CanSustainPlant) {
            return;
        }
        let [x, y, z] = facing.normal();
        let pos = BlockPos::new(
            ground_pos.x.saturating_add(x),
            ground_pos.y.saturating_add(y),
            ground_pos.z.saturating_add(z),
        );
        let Some(_active) = super::survival_query_guard::enter_part(
            self.world,
            pos,
            state,
            super::survival_query_guard::PartHook::CanSustainPlant,
        ) else {
            return;
        };
        self.fire_can_sustain_plant(
            dimension, state, ground, ground_pos, facing, sustains, inert,
        );
    }
}
