//! A selected pack's lightmap the device refuses at startup: the start drops the packs and loads again before any game exists.
use super::loading_screen::{Handoff, Loading};
use super::native_entity_refs::tests::{fixture_root, test_window};
use super::packs::cloud_pack_fixture::{INNER, write_pack_with};
use super::resource_loader::{LoaderMsg, PendingWorldEntry};
use super::startup_menu::StartupMenu;
use crate::game::Settings;
use sunrise_gameplay_common::game::{Options, mods, resource_load::Progress, test_fixtures};

const NAME: &str = "game::client_side::loading_screen_tests::a_lightmap_the_device_refuses_loads_the_start_again_without_the_packs";
const CASE: &str = "SUNRISE_LOADING_SCREEN_CASE";

/// A pack's lightmap writing integers: it loads, and the renderer's light texture (`Rgba8Unorm`) can't take it.
const INTEGER_LIGHTMAP: &str = "#version 330\nlayout(std140) uniform LightmapInfo {\n    float SkyFactor;\n} info;\n\
    layout(location = 0) in vec2 texCoord;\nlayout(location = 0) out ivec4 fragColor;\n\
    void main() {\n    fragColor = ivec4(info.SkyFactor * 255.0);\n}\n";

#[test]
#[ignore = "daily"]
fn a_lightmap_the_device_refuses_loads_the_start_again_without_the_packs() {
    if test_fixtures::run_fresh_cases_with_env(
        NAME,
        CASE,
        &["startup"],
        1,
        &[("WGPU_BACKEND", "vulkan")],
    ) {
        return;
    }
    // The loader and the handoff run on a game thread's stack, as the game's own loader does.
    test_fixtures::run_with_game_stack(|| {
        let _gpu = sunrise_client_render::gfx::lock_test_gpu();
        let root = fixture_root();
        mod_platform::__private::test_platform::install();
        test_fixtures::prepare_game_boot(
            &root,
            mod_api::testing::engine_platform::register_game_keys,
        );
        write_pack_with(
            "refused",
            INNER,
            &[(
                "assets/minecraft/shaders/core/lightmap.fsh",
                INTEGER_LIGHTMAP,
            )],
        );
        let mut settings = Settings {
            resource_packs: vec!["file/refused".into()],
            ..Settings::default()
        };
        settings.sunrise.api = sunrise_client::graphics::GraphicsApi::Vulkan;
        // `Minecraft.<init>`: this start is not clean until the game load finishes.
        settings.file.set(
            "startedCleanly",
            sunrise_client::options_file::V::Bool(false),
        );
        let sources = mods::ModsState::default();
        let roots =
            super::packs::startup_root(&root, &settings.resource_packs, &[], &sources).unwrap();
        let context = super::resource_load_client::StartupLoadContext {
            vanilla_root: &root,
            launch_world: None,
            started: std::time::Instant::now(),
        };
        let role = sunrise_gameplay_common::game::execution_role::ExecutionRole::Client;
        let mut loaded = super::resource_load_client::load_resources_sync(
            roots,
            Vec::new(),
            context,
            &mut settings,
            role,
            &Progress::new(),
            &sources,
        )
        .unwrap();
        // The load takes the pack: only the device refuses its lightmap.
        assert_eq!(loaded.pack_error, None);
        assert_eq!(settings.resource_packs, ["file/refused"]);
        let gui = loaded.gui.take().unwrap();
        assert_eq!(
            gui.atlas.lightmap_origin,
            sunrise_client::gfx::ShaderOrigin::Pack
        );
        let (_event_loop, window) = test_window([160, 120]);
        let mut options = Options::parse(std::iter::empty()).unwrap().unwrap();
        options.resources = root.clone();
        options.offscreen = true;
        let mut menu = StartupMenu::default();
        menu.pending = Some(PendingWorldEntry::Local {
            folder: "queued".into(),
            name: None,
            seed: Some(1),
            creative: true,
            create: None,
        });
        let mut loading = Loading {
            serve_integrated: |_, _, _, _, _, _, _, _, _| {
                Err("no integrated server before a game exists".into())
            },
            run_component_harness: |_, _, _, _, _, _| {
                Err("no component harness before a game exists".into())
            },
            profile_resolver: test_fixtures::offline_profiles,
            session_verifier: std::sync::Arc::new(|_, _, _| {
                Err(sunrise_sim::lan::SessionVerifyError::Unavailable)
            }),
            window: Some(window),
            renderer: None,
            max_atlas_size: std::sync::Arc::new(std::sync::atomic::AtomicU32::new(
                sunrise_client::hud::MAX_ATLAS_SIZE,
            )),
            boot: sunrise_client::hud::HudAtlas::boot(),
            gui: Some(gui),
            settings,
            fullscreen: sunrise_client::window::FullscreenState::new(false),
            video_modes: Default::default(),
            options: Some(options),
            vanilla_root: root,
            pack_error: None,
            started: std::time::Instant::now(),
            panorama_rotation: Default::default(),
            progress: Progress::new(),
            bar: 0.0,
            receiver: std::sync::mpsc::channel::<LoaderMsg>().1,
            loaded: None,
            delivered: true,
            handle: None,
            shown: true,
            ui_at: None,
            title_drawn: true,
            menu,
            error: None,
        };
        match loading.finish(loaded) {
            Ok(Handoff::Reload) => {}
            Ok(Handoff::Game(_)) => panic!("a game started on a renderer without its lightmap"),
            Ok(Handoff::Done) => panic!("the start ended"),
            Err(error) => panic!("the start failed: {error}"),
        }
        // `clearResourcePacksOnError`: the selection is cleared and saved, and the same generation loads again without it.
        assert!(loading.settings.resource_packs.is_empty());
        let saved = std::fs::read_to_string(sunrise_gameplay_common::game::options_path()).unwrap();
        let line = |key: &str| {
            saved
                .lines()
                .find(|l| l.starts_with(key))
                .map(str::to_owned)
        };
        let packs = line("resourcePacks:");
        assert!(!saved.contains("file/refused"), "{packs:?}");
        assert_eq!(
            line("startedCleanly:").as_deref(),
            Some("startedCleanly:false")
        );
        assert!(loading.menu.reload_packs);
        assert!(
            loading.loaded.is_some(),
            "the replaced generation waits for its rest to finish"
        );
        let error = loading.pack_error.as_deref().unwrap();
        assert!(
            error.starts_with("minecraft:pipeline/lightmap: "),
            "{error}"
        );
        // Nothing was handed over: the queued world and the menu bundle wait for the next load.
        assert!(
            matches!(loading.menu.pending, Some(PendingWorldEntry::Local { ref folder, .. }) if folder == "queued")
        );
        assert!(loading.options.is_some() && loading.gui.is_some());
    });
}
