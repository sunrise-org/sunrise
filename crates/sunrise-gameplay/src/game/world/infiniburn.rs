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

    /// An opened world's level starts a new lifetime as `dim`, then resolves its fire sources against the installed tags.
    pub(in crate::game::server_side) fn enter_opened_dim(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        dim: Dim,
    ) -> Result<()> {
        self.adopt_level_dim(lp, dim)?;
        self.refresh_infiniburn(lp);
        Ok(())
    }

    /// The level in hand starts a new lifetime as `dim`, and its slot takes that label.
    pub fn adopt_level_dim(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        dim: Dim,
    ) -> Result<()> {
        self.server.levels.0.check_adoption(dim)?;
        lp.common.lv.begin_lifetime(dim);
        self.server
            .levels
            .0
            .adopt_held(dim, lp.common.lv.instance_id());
        Ok(())
    }
}
