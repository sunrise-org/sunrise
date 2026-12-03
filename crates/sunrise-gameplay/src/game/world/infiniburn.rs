//! Fire sources are resolved when a World receives its dimension facts or new tags.
use super::*;

impl crate::game::ServerGame<'_> {
    pub fn refresh_infiniburn(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        let golem_heads = self.resolve_golem_heads();
        lp.common.lv.world.golem_heads = Some(golem_heads.clone());
        lp.common.lv.world.infiniburn =
            Some(self.resolve_level_infiniburn(self.dimension_type(lp)));
        let parked: Vec<_> = self
            .server
            .levels
            .0
            .parked_levels()
            .map(|(d, _)| d)
            .map(|dim| {
                (
                    dim,
                    self.resolve_level_infiniburn(self.common.dimension_type_of(dim)),
                )
            })
            .collect();
        for (dim, set) in parked {
            let world = &mut self.server.levels.0.parked_mut(dim).unwrap().lv.world;
            world.infiniburn = Some(set);
            world.golem_heads = Some(golem_heads.clone());
        }
    }

    /// Adopts a replacement world under a fresh identity and updates held-slot ownership before returning the old world to drop.
    pub(in crate::game::server_side) fn adopt_world(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        dim: Dim,
        world: sunrise_level::world::World,
    ) -> Result<sunrise_level::world::World> {
        self.server
            .levels
            .0
            .check_adoption(lp.common.lv.dim(), dim)?;
        let old = lp.common.lv.replace_world(dim, world);
        self.server
            .levels
            .0
            .adopt_held(dim, lp.common.lv.instance_id());
        Ok(old)
    }

    #[cfg(any(test, feature = "test-support"))]
    /// Re-tags a test fixture's active level as `dim` through the same slot-ownership checks as `adopt_world`.
    pub fn adopt_level_dim(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        dim: Dim,
    ) -> Result<()> {
        self.server
            .levels
            .0
            .check_adoption(lp.common.lv.dim(), dim)?;
        lp.common.lv.begin_lifetime_for_test(dim);
        self.server
            .levels
            .0
            .adopt_held(dim, lp.common.lv.instance_id());
        Ok(())
    }
}
