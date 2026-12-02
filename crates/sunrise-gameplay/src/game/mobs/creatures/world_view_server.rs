use super::*;
use mod_api::{BlockEntityRef, Compound};
use sunrise_gameplay_common::game::creatures::world_view::*;
use sunrise_gameplay_common::game::side_ops::{
    modapi_modding::ModapiModdingSideGameExt as _, world::WorldSideGameExt as _,
};
use sunrise_items::items::Items;
use sunrise_level::world::World;
use sunrise_sim::motion::SideLevel;
use sunrise_world::registry::BlockRegistry;

/// The game's own side, for a tick that only reads it: each query builds the borrowed tables.
impl SideLevel for crate::game::server_side::ServerAt<'_, '_> {
    fn is_raining_at(&self, world: &World, pos: BlockPos) -> bool {
        sunrise_gameplay_common::game_side!(self.lp.common; self.g, self.g.side_game_side_meta(&*self.lp))
            .is_raining_at(world, pos)
    }

    fn enabled_features(&self) -> &std::sync::Arc<[String]> {
        sunrise_gameplay_common::game_side!(self.lp.common; self.g, self.g.side_game_side_meta(&*self.lp)).features
    }

    fn tag_items(&self) -> Option<&Items> {
        sunrise_gameplay_common::game_side!(self.lp.common; self.g, self.g.side_game_side_meta(&*self.lp)).tag_items
    }

    fn player_equipment(&self) -> sunrise_sim::health::PlayerEquipment<'_> {
        sunrise_gameplay_common::acting_equipment!(self.lp.common.pl)
    }

    fn living_target_alive(&self, id: u32) -> bool {
        self.g.side_living_target_alive(&*self.lp, id)
    }

    fn hit_reads(&self) -> Option<sunrise_sim::health::HitReads<'_>> {
        crate::game::entity_server::hit_reads_of!(self.lp; self.g)
    }

    fn damage_types(&self) -> &sunrise_world::damage_source::Catalog {
        &self.g.common.health_resources.damage
    }

    fn block_entity(&self, world: &World, pos: BlockPos) -> Option<BlockEntityRef> {
        sunrise_gameplay_common::game_side!(self.lp.common; self.g, self.g.side_game_side_meta(&*self.lp))
            .block_entity(world, pos)
    }

    fn block_entity_data(
        &self,
        world: &World,
        registry: &BlockRegistry,
        entity: BlockEntityRef,
    ) -> Option<Compound> {
        sunrise_gameplay_common::game_side!(self.lp.common; self.g, self.g.side_game_side_meta(&*self.lp))
            .block_entity_data(world, registry, entity)
    }

    fn world_epoch(&self) -> Option<mod_api::WorldEpoch> {
        self.g.common.native_lifecycle.epoch()
    }

    fn block_states(&self) -> Option<mod_api::BlockStates<'_>> {
        Some(mod_api::BlockStates::of(self))
    }
}

impl crate::game::ServerGame<'_> {
    pub fn mob_world_base<'s>(&'s self, lp: &'s mut crate::game::server_side::ServerTurn, others: &'s [Seen]) -> MobWorld<'s> {
        lp.common.lv.world.enable_path_type_cache();
        self.mob_world_base_with(lp, 
            others,
            MobWorldSideParams {
                side: &mut crate::game::server_side::ServerAt { g: &mut *self, lp: &mut *lp },
                variant_tables: Some(self.world_variants()),
                trading_players: Some(&mut crate::game::server_side::ServerAt { g: &mut *self, lp: &mut *lp }),
                player: self.player_view(lp),
                player_identity: self.player_identity(lp),
                leash_boats: &self.server.leash_boats,
                teams: std::sync::Arc::new(self.mob_teams(lp)),
                lid_openers: &lp.lv.lid_openers,
                mod_effects: Some(&mut crate::game::server_side::ServerAt { g: &mut *self, lp: &mut *lp }),
                mob_hooks: (self.native_authoritative()
                    && ([
                        mod_api::HookId::EndermanAnger,
                        mod_api::HookId::GazeDisguise,
                        mod_api::HookId::EntityMobGriefing,
                        mod_api::HookId::LivingVisibility,
                        mod_api::HookId::LivingChangeTarget,
                    ]
                    .into_iter()
                    .any(mod_api::__private::listened)
                        || [
                            mod_api::HookId::CanEntityDestroy,
                            mod_api::HookId::BlockPathType,
                            mod_api::HookId::AdjacentBlockPathType,
                        ]
                        .into_iter()
                        .any(mod_api::__private::has_scoped_hook)))
                .then_some(&mut crate::game::server_side::ServerAt { g: &mut *self, lp: &mut *lp } as &dyn sunrise_sim::mobs::MobHooks),
                goal_host: (self.native_authoritative()
                    && ([
                        mod_api::HookId::RegisterGoals,
                        mod_api::HookId::RegisterBehaviors,
                    ]
                    .into_iter()
                    .any(mod_api::__private::has_scoped_hook)
                        || mod_api::__private::listened(mod_api::HookId::LivingChangeTarget)))
                .then_some(&mut crate::game::server_side::ServerAt { g: &mut *self, lp: &mut *lp } as &dyn sunrise_sim::mobs::part_goals::GoalHost),
                asks_animal_tame: mod_api::__private::listened(mod_api::HookId::AnimalTame),
                asks_living_destroy_block: mod_api::__private::listened(
                    mod_api::HookId::LivingDestroyBlock,
                ),
                asks_baby_spawn: mod_api::__private::listened(mod_api::HookId::BabyEntitySpawn),
                // Server owns entity UUIDs so warden away suspects resolve here.
                who_lookup: Some(&mut crate::game::server_side::ServerAt { g: &mut *self, lp: &mut *lp }),
                // First player in the level: a server has no player of its own.
                difficulty: self.common.local_difficulty(&lp.common, 
                    self.level_players_iter(lp)
                        .next()
                        .map_or([0.0; 3], |p| [p.position.x, p.position.y, p.position.z]),
                ),
            },
        )
    }
}
