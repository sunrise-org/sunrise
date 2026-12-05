//! Fire sources are resolved when a World receives its dimension facts or new tags.
use super::*;

impl crate::game::ServerGame<'_> {
    pub fn refresh_infiniburn(&mut self, lp: &mut crate::game::server_side::ServerTurn) {
        let golem_heads = self.resolve_golem_heads();
        lp.common.lv.world.golem_heads = Some(golem_heads.clone());
        lp.common.lv.world.infiniburn =
            Some(self.resolve_level_infiniburn(self.dimension_type(lp)));
        let home: Vec<_> = self
            .server
            .levels
            .0
            .iter_home()
            .map(|(d, _)| d)
            .map(|dim| {
                (
                    dim,
                    self.resolve_level_infiniburn(self.common.dimension_type_of(dim)),
                )
            })
            .collect();
        for (dim, set) in home {
            let world = &mut self.server.levels.0.home_mut(dim).unwrap().common.world;
            world.infiniburn = Some(set);
            world.golem_heads = Some(golem_heads.clone());
        }
    }

    /// Whether the turn is the registry's own and its level can start a new lifetime as `dim`.
    pub(in crate::game) fn check_world_adoption(
        &self,
        lp: &crate::game::server_side::ServerTurn,
        dim: Dim,
    ) -> Result<()> {
        if !self.server.levels.0.holds_turn(lp) {
            return Err("the turn adopting a world is not the level registry's".into());
        }
        self.server.levels.0.check_adoption(lp.common.lv.dim(), dim)
    }

    /// Adopts a replacement world under a fresh identity and updates turn-slot ownership before returning the old world to drop; a refused clock or hub row leaves the live level and its row untouched.
    pub(in crate::game::server_side) fn adopt_world(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        dim: Dim,
        world: sunrise_level::world::World,
    ) -> Result<sunrise_level::world::World> {
        self.check_world_adoption(lp, dim)?;
        debug_assert!(self.common.transactions.is_empty());
        let clock = self.try_clock_of_dim(dim)?;
        let prepared = match self.server.lan.as_mut() {
            Some(host) => Some(Self::hub_prepare_level(
                &mut host.hub,
                &self.common,
                dim,
                clock,
            )?),
            None => None,
        };
        let old_dim = lp.common.lv.dim();
        let old_instance = lp.common.lv.instance_id();
        let old = sunrise_gameplay_common::game::CommonLevel::replace_lifetime(
            &mut lp.common.lv,
            dim,
            clock,
            world,
            &self.common.transactions,
        );
        self.server
            .levels
            .0
            .adopt_turn(dim, lp.common.lv.instance_id());
        if let (Some(host), Some(prepared)) = (self.server.lan.as_mut(), prepared) {
            let hub = &mut host.hub;
            let old_row = hub.level_of(old_dim.id()).filter(|&row| {
                hub.level(row)
                    .and_then(|level| level.instance())
                    .is_some_and(|instance| instance.get() == old_instance)
            });
            if let Some(row) = old_row {
                hub.retire_row(row);
            }
            let instance = Self::hub_level_instance(dim, lp.common.lv.instance_id())
                .expect("a replaced lifetime mints a level instance");
            lp.lv
                .set_hub_level(Some(hub.commit_prepared_row(prepared, instance)));
        }
        Ok(old)
    }

    #[cfg(any(test, feature = "test-support"))]
    /// Settles abandoned transactions, then gives the level in place `world` as a new storage lifetime and returns the old world.
    pub fn replace_world_for_test(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        world: sunrise_level::world::World,
    ) -> sunrise_level::world::World {
        self.abort_abandoned_transactions(lp, 0);
        let dim = lp.common.lv.dim();
        let clock = self
            .try_clock_of_dim(dim)
            .expect("test fixture dimension must declare a known clock");
        let old = sunrise_gameplay_common::game::CommonLevel::replace_lifetime(
            &mut lp.common.lv,
            dim,
            clock,
            world,
            &self.common.transactions,
        );
        self.server
            .levels
            .0
            .adopt_turn(dim, lp.common.lv.instance_id());
        if let Some(host) = self.server.lan.as_mut() {
            let id =
                Self::hub_register_fixture_level(&mut host.hub, &self.common.ui.clocks, dim, clock);
            lp.lv.set_hub_level(Some(id));
        }
        old
    }

    #[cfg(any(test, feature = "test-support"))]
    /// Re-tags a test fixture's active level as `dim` through the same slot-ownership checks as `adopt_world`.
    pub fn adopt_level_dim(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        dim: Dim,
    ) -> Result<()> {
        self.check_world_adoption(lp, dim)?;
        let clock = self.try_clock_of_dim(dim)?;
        sunrise_gameplay_common::game::CommonLevel::replace_lifetime_for_test(
            &mut lp.common.lv,
            dim,
            clock,
        );
        self.server
            .levels
            .0
            .adopt_turn(dim, lp.common.lv.instance_id());
        if let Some(host) = self.server.lan.as_mut() {
            let id =
                Self::hub_register_fixture_level(&mut host.hub, &self.common.ui.clocks, dim, clock);
            lp.lv.set_hub_level(Some(id));
        }
        Ok(())
    }
}
