//! A client mod's `chunk_rendered`, read from a real offscreen renderer's compiled sections.
use crate::game::server_side::native_entity_refs::tests::with_client_game;
use mod_api::ClientHost;
use sunrise_client::mesher::SectionMesh;
use sunrise_client_gameplay::game::native_hooks::particle_count_tests::frame_scene;
use sunrise_gameplay::game::native_entity_refs::tests::run_fresh_cases;

const NAME: &str = "cut_layout::game::client_side::chunk_rendered_tests::a_chunk_is_rendered_once_its_block_sections_compile";

/// False headless; a loaded all-air chunk needs nothing compiled; a section holding a block
/// holds the chunk back until its mesh is in; an unloaded chunk is never rendered.
#[test]
#[ignore = "daily"]
fn a_chunk_is_rendered_once_its_block_sections_compile() {
    if run_fresh_cases(NAME, "SUNRISE_CHUNK_RENDERED_CASE", &["chunk_rendered"]) {
        return;
    }
    with_client_game(|game| {
        let host: &dyn ClientHost = game;
        assert!(!host.chunk_rendered(0, 0), "no renderer");
        let _event_loop = frame_scene(game);
        let host: &dyn ClientHost = game;
        assert!(host.chunk_rendered(0, 0), "an all-air chunk");
        assert!(!host.chunk_rendered(5, 5), "a chunk not loaded");

        let stone = game
            .pack
            .assets
            .registry
            .default_state("minecraft:stone")
            .unwrap();
        let chunk = game.common.world.chunks.get_mut(&(0, 0)).unwrap();
        std::sync::Arc::make_mut(chunk).set(0, 65, 0, stone.0);
        let host: &dyn ClientHost = game;
        assert!(
            !host.chunk_rendered(0, 0),
            "the stone's section is not compiled"
        );

        let sy = game.world.shape.column().section_index(65).unwrap() as i32;
        game.client
            .renderer
            .0
            .as_mut()
            .unwrap()
            .upload((0, sy, 0), &SectionMesh::default());
        let host: &dyn ClientHost = game;
        assert!(host.chunk_rendered(0, 0), "the stone's section compiled");
    });
}
