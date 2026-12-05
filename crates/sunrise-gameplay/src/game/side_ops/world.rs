#[allow(unused_variables)]
impl SideOps for crate::game::server_side::ServerState {
    type Game<'g> = crate::game::ServerGame<'g>;

    fn side_parked_block_ticks<'a>(game: &'a Self::Game<'_>, dimension: &str) -> Option<&'a Ticks> {
        game.server
            .levels
            .0
            .home_of(dimension)
            .map(|l| &l.common.block_ticks)
    }
    fn side_parked_border(&self, dim: Dim) -> Option<&sunrise_level::worldborder::WorldBorder> {
        self.levels.0.home(dim).map(|l| &l.common.border)
    }
    fn side_parked_lid_openers(
        &self,
        dimension: &str,
    ) -> Option<&std::collections::HashMap<(i32, i32, i32), i32>> {
        self.levels
            .0
            .home_of(dimension)
            .map(|l| &l.server.lid_openers)
    }
    fn side_level_world_result<'a>(
        lp: &'a crate::game::server_side::ServerTurn,
        game: &'a Self::Game<'_>,
        level: mod_api::LevelRef,
    ) -> std::result::Result<&'a World, mod_api::LevelReadError> {
        game.handle_parts(lp, level)
            .map(|parts| &parts.common.world)
    }
    fn side_parked_chunk_state(&self, dimension: &str) -> Option<&ChunkState> {
        self.levels
            .0
            .home_of(dimension)
            .map(|l| &l.server.streaming)
            .map(ChunkStreamer::state)
    }
    fn side_parked_block_shapes(
        &self,
        dimension: mod_api::DimensionKey,
    ) -> Option<(&World, &FxHashMap<[i32; 3], Shulker>)> {
        let (dim, parked) = self
            .levels
            .0
            .iter_home()
            .find(|(dim, _)| dim.key() == dimension)?;
        Some((
            &parked.common.world,
            &self.levels.0.home(dim).map(|l| &l.server.anims)?.shulkers,
        ))
    }
    fn side_parked_mob(
        &self,
        dimension: mod_api::DimensionKey,
        join: JoinSeq,
    ) -> Option<(Dim, &Mob)> {
        let (dim, parked) = self
            .levels
            .0
            .iter_home()
            .find(|(dim, _)| dim.key() == dimension)?;
        let mob = parked
            .common
            .entities
            .mobs
            .get(parked.common.entities.mobs.locate(join)?)?;
        Some((dim, mob))
    }
    fn side_parked_target_visible(&self, dim: Dim, target: &Target) -> Option<bool> {
        self.levels.0.home_target_visible(dim, target)
    }
    fn side_resident_target_id(
        lp: &crate::game::server_side::ServerTurn,
        game: &Self::Game<'_>,
        target: Target,
    ) -> Option<u32> {
        game.resident_target_id(lp, target)
    }
    fn side_server_resident_entity(
        lp: &crate::game::server_side::ServerTurn,
        game: &Self::Game<'_>,
        id: u32,
    ) -> EntityLookup<Target> {
        game.server_resident_entity(lp, id)
    }
    fn side_remote_sea_level(&self) -> Option<i32> {
        None
    }
    fn side_remote_environment(&self) -> Option<&Environment> {
        None
    }
    fn side_remote_dimension_context(&self) -> Option<(&str, Option<&DimensionFacts>)> {
        None
    }
    fn side_client_has_integrated(&self) -> bool {
        false
    }

    fn side_with_level_access<R>(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
        placement_preview: bool,
        f: impl FnOnce(&Behaviours, &mut GameLevel<'_>, &mut Ticks) -> R,
    ) -> R {
        game.server_with_level_access(lp, placement_preview, f)
    }
    fn side_after_with_level(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
    ) {
        game.server_after_with_level(lp)
    }
    fn side_set_block_live(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
        pos: [i32; 3],
        state: BlockStateId,
        flags: i32,
        create_entity: bool,
    ) -> bool {
        game.server_set_block_live(lp, pos, state, flags, create_entity)
    }
    fn side_update_chunk_tickets(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
    ) {
        game.server_update_chunk_tickets(lp)
    }
    fn side_section_mesh_pending_in(
        lp: &crate::game::server_side::ServerTurn,
        game: &Self::Game<'_>,
        section: (i32, i32, i32),
    ) -> bool {
        game.server_section_mesh_pending_in(section)
    }
    fn side_landing_change_cancelled(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
        player: Option<u128>,
        position: BlockPos,
        from: BlockStateId,
        to: BlockStateId,
    ) -> bool {
        game.server_landing_change_cancelled(lp, player, position, from, to)
    }
    fn side_tick(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
    ) -> Result<()> {
        game.server_tick(lp)
    }
    fn side_drop_stack_from_eyes(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
        stack: ItemStack,
        thrown_from_hand: bool,
    ) -> Option<u32> {
        game.server_drop_stack_from_eyes(lp, stack, thrown_from_hand)
    }
    fn side_give_experience_points(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
        points: i32,
    ) {
        game.server_give_experience_points(lp, points)
    }
    fn side_journal_entity(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
        id: u32,
    ) {
        game.server_journal_entity(lp, id)
    }
    fn side_active_level_ref(
        lp: &crate::game::server_side::ServerTurn,
        game: &Self::Game<'_>,
        epoch: mod_api::WorldEpoch,
    ) -> Option<mod_api::LevelRef> {
        game.server_active_level_ref(lp, epoch)
    }
    fn side_recipes<'__side_g>(game: &'__side_g Self::Game<'_>) -> &'__side_g Recipes {
        game.server_recipes()
    }
    fn side_reset_entity_residency(
        lp: &mut crate::game::server_side::ServerTurn,
        game: &mut Self::Game<'_>,
    ) {
        game.server_reset_entity_residency(lp)
    }
    fn side_game_side_meta<'a>(
        common: &sunrise_gameplay_common::game::CommonTurn,
        _pl: &'a Box<crate::game::server_side::ServerPlayer>,
        game: &'a Self::Game<'_>,
    ) -> sunrise_gameplay_common::game::native_surface::SideMeta<'a> {
        game.server_game_side_meta(common)
    }
}
use sunrise_core::position::BlockPos;
use sunrise_game_data::Result;
use sunrise_gameplay_common::game::Dim;
use sunrise_gameplay_common::game::GameLevel;
use sunrise_gameplay_common::game::commands_common::Target;
use sunrise_gameplay_common::game::side_ops::world::SideOps;
use sunrise_items::items::ItemStack;
use sunrise_level::chunk_streamer::ChunkState;
use sunrise_level::chunk_streamer::ChunkStreamer;
use sunrise_level::environment::Environment;
use sunrise_level::fast_hash::FxHashMap;
use sunrise_level::shulker_box::Shulker;
use sunrise_level::world::World;
use sunrise_sim::crafting::Recipes;
use sunrise_sim::join_seq::JoinSeq;
use sunrise_sim::join_seq::residency::table::EntityLookup;
use sunrise_sim::mobs::Mob;
use sunrise_world::dimension_type::DimensionFacts;
use sunrise_world::level::Behaviours;
use sunrise_world::level::Ticks;
use sunrise_world::registry::BlockStateId;
