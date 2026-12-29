//! A pack's `core/clouds` through a game's frames: the menu bundle's atlas loads the shader,
//! the renderer the game builds takes it as a reload hands it over, and the frame draws it in
//! place of the native clouds, outside Improved Transparency in the world pass and under it in
//! the clouds' own target, which `core/blit_clouds` feeds to the stages. Each case runs in a process of its own (one event loop, its own
//! resources).
use super::native_entity_refs::tests::{fixture_root, run_fresh_cases, with_client_game};
use crate::game::native_hooks::particle_count_tests::frame_scene;
use sunrise_assets::resource_source::{Resource, ResourceSource};
use sunrise_client::gfx::ScreenshotRequest;

const NAME: &str = "game::client_side::pack_clouds_frame_tests::a_packs_clouds_draw_with_and_without_improved_transparency";
const CASE: &str = "SUNRISE_PACK_CLOUDS_FRAME_CASE";

/// Vanilla's includes `oit.glsl` pulls in, which the pack's fragment stage includes.
const OIT_INCLUDES: [&str; 7] = [
    "oit",
    "oit_common",
    "projection",
    "oit_depth_sample",
    "oit_depth_bounds",
    "oit_add_transmittance",
    "oit_sample",
];

/// A pack of vanilla's `oit.glsl` includes and `own` files.
pub(super) fn pack(own: &[(&str, &str)]) -> ResourceSource {
    let root = ResourceSource::directory(fixture_root());
    let mut files: std::collections::BTreeMap<String, Resource> = OIT_INCLUDES
        .iter()
        .map(|name| {
            let path = format!("assets/minecraft/shaders/include/{name}.glsl");
            let text = root.read_to_string(&path).unwrap();
            (path, Resource::bytes(text.into_bytes()))
        })
        .collect();
    for (path, text) in own {
        files.insert(
            (*path).to_owned(),
            Resource::bytes(text.as_bytes().to_vec()),
        );
    }
    ResourceSource::indexed(files)
}

/// Clouds that cover the whole frame, nearest of all (depth 1, reversed Z), each face's quad
/// placed by `gl_VertexIndex` alone (its vertex stage reads no face): opaque 0.2, 0.4, 0.6 (51,
/// 102, 153 in a unorm byte), with Improved Transparency or without, for the shader has no code
/// for its stages, as vanilla's has none.
const CLOUDS: [(&str, &str); 2] = [
    (
        "assets/minecraft/shaders/core/clouds.vsh",
        "#version 330\nvoid main() {\n    int corner = gl_VertexIndex % 4;\n    \
         vec2 xy = vec2(corner == 1 || corner == 2 ? 1.0 : -1.0, corner >= 2 ? 1.0 : -1.0);\n    \
         gl_Position = vec4(xy, 1.0, 1.0);\n}\n",
    ),
    (
        "assets/minecraft/shaders/core/clouds.fsh",
        "#version 330\nlayout(location = 0) out vec4 fragColor;\nvoid main() {\n    \
         fragColor = vec4(0.2, 0.4, 0.6, 1.0);\n}\n",
    ),
];

/// A blit of the clouds' depth and coverage, through vanilla's `oit.glsl` as `blit_clouds.fsh`
/// does, that accumulates magenta (255, 0, 255) in place of their colour.
const BLIT: (&str, &str) = (
    "assets/minecraft/shaders/core/blit_clouds.fsh",
    "#version 330\n#include <minecraft:oit.glsl>\nuniform sampler2D InSampler;\n\
     uniform sampler2D InDepthSampler;\n#ifndef OIT_ALPHA_ONLY\n\
     layout(location = 0) out vec4 fragColor;\n#endif\nvoid main() {\n    \
     ivec2 at = ivec2(gl_FragCoord.xy);\n    float alpha = texelFetch(InSampler, at, 0).a;\n    \
     float depth = texelFetch(InDepthSampler, at, 0).r;\n    gl_FragDepth = depth;\n\
     #ifdef OIT_ALPHA_ONLY\n    executeAlphaOnlyPhase(depth, alpha);\n\
     #else\n    fragColor = sampleColorForAccumulation(vec4(1.0, 0.0, 1.0, alpha), depth);\n\
     #endif\n}\n",
);
/// The game's other shader over `core/screentriangle`, which a pack replacing that stage changes.
const LIGHTMAP: (&str, &str) = (
    "assets/minecraft/shaders/core/lightmap.fsh",
    "#version 330\nlayout(location = 0) out vec4 fragColor;\n\
     void main() {\n    fragColor = vec4(1.0);\n}\n",
);
/// `core/screentriangle` in shape, which the blit draws with.
const SCREENTRIANGLE: (&str, &str) = (
    "assets/minecraft/shaders/core/screentriangle.vsh",
    "#version 330\nvoid main() {\n    \
     vec2 at = vec2((gl_VertexIndex << 1) & 2, gl_VertexIndex & 2);\n    \
     gl_Position = vec4(at * 2.0 - 1.0, 0.0, 1.0);\n}\n",
);

/// The frame's pixels, RGBA, and its width.
fn drawn_frame(
    game: &mut crate::game::ClientGame<'_>,
    lp: &mut crate::game::ClientTurn,
) -> (Vec<u8>, usize) {
    game.client.renderer.0.as_mut().unwrap().screenshot = Some(ScreenshotRequest {
        path: "unused.png".into(),
        size: None,
        scaled: false,
        background: false,
    });
    game.render_with(lp, |renderer, frame| renderer.render(frame, None))
        .unwrap();
    let result = game
        .client
        .renderer
        .0
        .as_mut()
        .unwrap()
        .screenshot_result
        .take();
    let mut pending = result.unwrap().unwrap();
    let image = pending.image_mut();
    (std::mem::take(&mut image.rgba), image.width as usize)
}

/// The pixel at `x`, `y`.
fn pixel(frame: &(Vec<u8>, usize), x: usize, y: usize) -> [u8; 4] {
    frame.0[(y * frame.1 + x) * 4..][..4].try_into().unwrap()
}

/// Pixels left of the hotbar and the crosshair.
fn samples(frame: &(Vec<u8>, usize)) -> [[u8; 4]; 3] {
    let (pixels, width) = frame;
    let at =
        |x: usize, y: usize| -> [u8; 4] { pixels[(y * width + x) * 4..][..4].try_into().unwrap() };
    [at(20, 40), at(20, 120), at(300, 40)]
}

/// With Improved Transparency off and on, one session:
/// - a pack without `core/clouds` loads no pack clouds, and the native clouds change a known
///   cloud pixel from the same scene with clouds off;
/// - once a reload hands the renderer the pack's clouds, they cover the frame in the program's
///   colour on either path, fancy and fast; with the clouds off nothing of them is drawn (the
///   frame is the clouds-off one, to the byte);
/// - a pack's `core/blit_clouds` over them changes the frame under Improved Transparency alone;
/// - once a reload removes them, the native clouds draw again: the frame is the one drawn before
///   the pack, to the byte.
#[test]
#[ignore = "daily"]
fn a_packs_clouds_draw_with_and_without_improved_transparency() {
    if run_fresh_cases(NAME, CASE, &["classic", "improved_transparency"]) {
        return;
    }
    let improved = std::env::var(CASE).unwrap() == "improved_transparency";
    with_client_game(|game| {
        game.with_here(|game, lp| {
        game.client.gui =
            crate::game::UiResources::load(&pack(&[]), std::path::Path::new("")).unwrap();
        assert!(
            game.client.gui.atlas.clouds_shader.is_none(),
            "no core/clouds"
        );
        let _event_loop = frame_scene(game, lp);
        let renderer = game.client.renderer.0.as_mut().unwrap();
        renderer.improved_transparency = improved;
        if improved
            && !renderer
                .device
                .features()
                .contains(wgpu::Features::FLOAT32_BLENDABLE)
        {
            // `oit::supported`: Improved Transparency needs blendable float targets.
            sunrise_client_render::gfx::test_gpu::skip_or_fail(
                "this adapter lacks Improved Transparency (FLOAT32_BLENDABLE)",
            );
            return;
        }
        game.client.screen = super::Screen::Playing;
        game.client.screen_fx.vignette_brightness = 0.0;
        // Straight up at the layer, with the field of view a tick would have settled
        // (`Camera.tick` eases the modifier from 0; this scene runs no tick).
        lp.common.pl.pitch = -90.0;
        game.client.view.fov_modifier = 1.0;
        game.client.view.old_fov_modifier = 1.0;
        game.client.settings.clouds = "true".into();
        let before = drawn_frame(game, lp);
        game.client.settings.clouds = "false".into();
        let off = drawn_frame(game, lp);
        // This pixel is under the north-west cell's bottom face. Compare it with the same
        // scene with clouds off: the fogged blend's byte from another adapter is not a reference.
        assert_ne!(
            pixel(&before, 30, 85),
            pixel(&off, 30, 85),
            "the native clouds cover this pixel"
        );

        let loaded = crate::game::UiResources::load(&pack(&CLOUDS), std::path::Path::new(""))
            .unwrap()
            .atlas
            .clouds_shader;
        let programs = loaded.as_deref().expect("the pack's clouds");
        game.client
            .renderer
            .0
            .as_mut()
            .unwrap()
            .set_clouds_shader(Some(programs))
            .unwrap();
        // Every pack shader the device would refuse in these pipelines is refused when the
        // packs load or made to fit, so the refused programs are built by hand: they sample
        // binding 4 (`Sampler0`'s), which no clouds pipeline binds.
        let parse = |wgsl: &str| wgpu::naga::front::wgsl::parse_str(wgsl).unwrap();
        let program = || {
            sunrise_client_render::core_shader::validated(
                parse("@vertex fn main() -> @builtin(position) vec4<f32> { return vec4(1.0); }"),
                parse(
                    "@group(0) @binding(4) var t: texture_2d<f32>;\n@group(0) @binding(5) var s: sampler;\n\
                     @fragment fn main() -> @location(0) vec4<f32> { return textureSample(t, s, vec2(0.5)); }",
                ),
                Vec::new(),
            )
        };
        let refused = sunrise_client::clouds::pack::Programs {
            clouds: Some(program()),
            blit: Some(Box::new([program(), program(), program()])),
        };
        let error = game
            .client
            .renderer
            .0
            .as_mut()
            .unwrap()
            .set_clouds_shader(Some(&refused))
            .unwrap_err();
        assert_eq!(
            error.split_once(": ").map(|(name, _)| name),
            Some("minecraft:pipeline/clouds")
        );
        // Refusing its replacement keeps the previously installed program for both paths.
        let expected = [51, 102, 153, 255];
        // `renderClouds`: true is fancy.
        for style in ["true", "fast"] {
            game.client.settings.clouds = style.into();
            assert_eq!(samples(&drawn_frame(game, lp)), [expected; 3], "{style}");
        }
        game.client.settings.clouds = "false".into();
        assert!(drawn_frame(game, lp).0 == off.0, "no clouds drawn while off");

        let [vertex, fragment] = CLOUDS;
        let blitting = pack(&[vertex, fragment, BLIT, SCREENTRIANGLE, LIGHTMAP]);
        let loaded = crate::game::UiResources::load(&blitting, std::path::Path::new(""))
            .unwrap()
            .atlas
            .clouds_shader;
        let renderer = game.client.renderer.0.as_mut().unwrap();
        renderer.set_clouds_shader(loaded.as_deref()).unwrap();
        game.client.settings.clouds = "true".into();
        let blitted = if improved { [255, 0, 255, 255] } else { expected };
        assert_eq!(samples(&drawn_frame(game, lp)), [blitted; 3], "the pack's blit");

        game.client
            .renderer
            .0
            .as_mut()
            .unwrap()
            .set_clouds_shader(None)
            .unwrap();
        game.client.settings.clouds = "true".into();
        assert!(
            drawn_frame(game, lp).0 == before.0,
            "the native clouds again, to the byte"
        );
    })
    });
}
