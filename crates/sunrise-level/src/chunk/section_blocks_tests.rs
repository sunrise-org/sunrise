use super::*;
use crate::{
    block_edit::Run,
    chunk::{Chunk, Section, block_strategy},
    chunk_cursor::ChunkCursor,
    world::World,
};
use std::sync::Arc;
use sunrise_world::registry::BlockStateId;

const AIR: BlockStateId = BlockStateId(0);
const STONE: BlockStateId = BlockStateId(1);
/// Their 26.3 ids, so a test that loads the real registry beside these sets the same list.
const VOID_AIR: BlockStateId = BlockStateId(18_649);
const CAVE_AIR: BlockStateId = BlockStateId(18_650);

fn world() -> World {
    crate::assets::set_air_states(vec![AIR.0, VOID_AIR.0, CAVE_AIR.0]);
    let mut world = World::new(AIR, 0);
    world.chunks.insert((0, 0), Arc::new(Chunk::empty(0, 0)));
    world
}

/// Every reader of one cell, which must agree.
fn read(world: &World, x: i32, y: i32, z: i32) -> BlockStateId {
    let state = world.block(x, y, z);
    assert_eq!(world.block_with_chunk(x, y, z, world.chunk_at(0, 0)), state);
    let cursor = ChunkCursor::new(world, 0, 0);
    assert_eq!(cursor.block(x, y, z), state, "first cursor read");
    assert_eq!(cursor.block(x, y, z), state, "remembered section");
    assert_eq!(world.cardinal_blocks(x, y - 1, z)[1], state);
    let at = [x, y, z];
    assert!(world.may_hold(at, at, |s| s == state));
    state
}

#[test]
fn air_variants_read_as_plain_air_once_the_section_holds_only_air() {
    let mut world = world();
    world.set(4, 200, 4, STONE).unwrap();
    world.set(5, 200, 4, CAVE_AIR).unwrap();
    world.set(6, 200, 4, VOID_AIR).unwrap();
    assert_eq!(read(&world, 5, 200, 4), CAVE_AIR);
    assert_eq!(read(&world, 6, 200, 4), VOID_AIR);

    world.set(4, 200, 4, AIR).unwrap();
    for x in 4..=6 {
        assert_eq!(read(&world, x, 200, 4), AIR);
    }
    let (lo, hi) = ([0, 192, 0], [15, 207, 15]);
    assert!(!world.may_hold(lo, hi, |s| s == CAVE_AIR || s == VOID_AIR));
    assert_eq!(world.stored_block(5, 200, 4), CAVE_AIR);

    // The cells still store their air, so any block in the section shows it again.
    world.set(9, 205, 9, STONE).unwrap();
    assert_eq!(read(&world, 4, 200, 4), AIR);
    assert_eq!(read(&world, 5, 200, 4), CAVE_AIR);
    assert_eq!(read(&world, 6, 200, 4), VOID_AIR);
}

#[test]
fn air_written_to_a_section_of_only_air_is_not_stored() {
    let mut world = world();
    let revision = world.revision;
    assert!(world.ignores_write(5, 200, 4, CAVE_AIR));
    world.set(5, 200, 4, CAVE_AIR).unwrap();
    assert_eq!(world.revision, revision, "nothing changed");
    world.set(4, 200, 4, STONE).unwrap();
    assert_eq!(read(&world, 5, 200, 4), AIR);
    assert!(!world.ignores_write(5, 200, 4, CAVE_AIR));

    // Air over the last block is stored: the section is not of only air until it is written.
    world.set(4, 200, 4, CAVE_AIR).unwrap();
    assert_eq!(read(&world, 4, 200, 4), AIR);
    assert_eq!(world.stored_block(4, 200, 4), CAVE_AIR);
}

#[test]
fn a_write_taken_back_restores_the_stored_air() {
    let mut world = world();
    world.set(4, 200, 4, STONE).unwrap();
    world.set(5, 200, 4, CAVE_AIR).unwrap();
    // Taken back in either order, whichever leaves the section holding only air on the way.
    assert!(world.set_stored(5, 200, 4, AIR));
    assert!(world.set_stored(4, 200, 4, AIR));
    assert!(world.set_stored(5, 200, 4, CAVE_AIR));
    assert!(world.set_stored(4, 200, 4, STONE));
    assert_eq!(read(&world, 5, 200, 4), CAVE_AIR);
}

#[test]
fn a_section_loaded_with_only_air_variants_reads_as_plain_air() {
    let mut world = world();
    let chunk = Arc::make_mut(world.chunks.get_mut(&(0, 0)).unwrap());
    let mixed = std::array::from_fn(|i| [AIR, CAVE_AIR, VOID_AIR][i % 3].0);
    Arc::make_mut(&mut chunk.sections[3]).blocks = Section::from_blocks(&mixed);
    Arc::make_mut(&mut chunk.sections[4]).blocks =
        PalettedContainer::new(block_strategy(), CAVE_AIR.0).into();
    for (y, section) in [(-15, 3), (5, 4)] {
        assert!(
            world.chunks[&(0, 0)].sections[section]
                .blocks
                .has_only_air()
        );
        assert_eq!(read(&world, 1, y, 4), AIR);
    }
    world.set(8, 8, 8, STONE).unwrap();
    assert_eq!(read(&world, 1, 5, 4), CAVE_AIR);
}

#[test]
fn a_bulk_edit_follows_the_same_rule() {
    let mut world = world();
    let run = |x, state: BlockStateId, only| Run {
        x,
        z: 4,
        y0: 200,
        y1: 201,
        state: state.0,
        only,
    };
    let edit = |world: &mut World, runs: &[Run]| {
        world
            .edit_runs(runs, |filter, state| state == filter as u32, |_| false)
            .changed
    };
    assert_eq!(edit(&mut world, &[run(5, CAVE_AIR, None)]), 0);
    // The runs see each other: the stone lets the cave air in, and taking it away hides it.
    let runs = [
        run(4, STONE, None),
        run(5, CAVE_AIR, None),
        run(4, AIR, None),
        run(6, VOID_AIR, None),
    ];
    assert_eq!(edit(&mut world, &runs), 6);
    assert_eq!(read(&world, 5, 200, 4), AIR);
    assert_eq!(world.stored_block(5, 200, 4), CAVE_AIR);
    assert_eq!(world.stored_block(6, 200, 4), AIR);
    // A filter for plain air takes the hidden cave air. The stone it places shows the next cell's
    // cave air again, which the filter then refuses, as `/fill` does block by block.
    assert_eq!(edit(&mut world, &[run(5, STONE, Some(AIR.0 as usize))]), 1);
    assert_eq!(read(&world, 5, 200, 4), STONE);
    assert_eq!(read(&world, 5, 201, 4), CAVE_AIR);
}

#[test]
fn the_count_follows_every_write() {
    crate::assets::set_air_states(vec![VOID_AIR.0, CAVE_AIR.0]);
    use sunrise_core::random::RandomSource;
    let mut random = sunrise_core::random::LegacyRandom::new(9);
    let mut draw = |bound| random.next_int_bound(bound).unwrap();
    let mut blocks = Section::default().blocks;
    // Few states keep a list palette; many end in the global one.
    for states in [3, 400] {
        for write in 0..6000 {
            let state = match draw(5) {
                0 => AIR.0,
                1 => CAVE_AIR.0,
                2 => VOID_AIR.0,
                _ => 1 + draw(states) as u32,
            };
            blocks.set(draw(4096) as usize, state);
            if write % 97 == 0 {
                let counted = (0..4096).filter(|&i| !is_air_state(blocks.get(i))).count();
                assert_eq!(usize::from(blocks.non_air()), counted);
                let recounted = SectionBlocks::from((*blocks).clone());
                assert_eq!(recounted.non_air(), blocks.non_air());
            }
        }
    }
}
