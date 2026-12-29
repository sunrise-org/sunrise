//! A pack's `core/clouds` and `core/blit_clouds` as the atlas loads it (`load_clouds`).
use super::*;
use sunrise_assets::resource_source::Resource;

const VSH: &str = "assets/minecraft/shaders/core/clouds.vsh";
const FSH: &str = "assets/minecraft/shaders/core/clouds.fsh";

/// `clouds.vsh` in shape: `CloudInfo` and the `CloudFaces` texel buffer.
const CLOUDS_VSH: &str = "#version 330\n\
    layout(std140) uniform CloudInfo {\n    vec4 CloudColor;\n    vec3 CloudOffset;\n    vec3 CellSize;\n};\n\
    uniform isamplerBuffer CloudFaces;\nlayout(location = 1) out vec4 vertexColor;\n\
    void main() {\n    int x = texelFetch(CloudFaces, gl_VertexIndex / 4 * 3).r;\n\
        gl_Position = vec4(vec3(x) * CellSize + CloudOffset, 1.0);\n    vertexColor = CloudColor;\n}\n";
const CLOUDS_FSH: &str = "#version 330\nlayout(location = 1) in vec4 vertexColor;\n\
    layout(location = 0) out vec4 fragColor;\nvoid main() {\n    fragColor = vertexColor;\n}\n";

fn source(files: &[(&str, &str)]) -> ResourceSource {
    ResourceSource::indexed(
        files
            .iter()
            .map(|(p, t)| ((*p).to_owned(), Resource::bytes(t.as_bytes().to_vec())))
            .collect(),
    )
}

/// The game's two stages, and a pack's fragment stage over them: the pack's clouds load with
/// `CloudInfo` and `CloudFaces` given; with only the game's stages there is no pack shader; a
/// pack stage reading another block fails the load, named by the first pipeline it can't make.
#[test]
fn a_pack_replacing_a_clouds_stage_is_loaded_with_the_faces_and_cloud_info() {
    let defaults = source(&[(VSH, CLOUDS_VSH), (FSH, CLOUDS_FSH)]);
    let pink = CLOUDS_FSH.replace(
        "vertexColor;\n}",
        "vertexColor * vec4(1.0, 0.6, 0.8, 1.0);\n}",
    );
    let root = source(&[(VSH, CLOUDS_VSH), (FSH, &pink)]);
    let programs = loaded(&root, &defaults);
    assert_eq!(faces(&programs).other, ["CloudInfo", "CloudFaces"]);
    assert!(programs.blit.is_none(), "the game's own blit");
    assert!(
        matches!(load_clouds(&defaults, &defaults), Ok(None)),
        "the game's own"
    );
    let other = pink.replace(
        "void main()",
        "layout(std140) uniform Other {\n    vec4 Tint;\n};\nvoid main()",
    );
    let other = other.replace("vec4(1.0, 0.6, 0.8, 1.0)", "Tint");
    let root = source(&[(VSH, CLOUDS_VSH), (FSH, &other)]);
    let refused = load_clouds(&root, &defaults).unwrap_err();
    assert_eq!(refused.pipeline, "minecraft:pipeline/clouds");
    assert!(refused.why.contains("Other"), "{refused}");
}

/// The packs' clouds at `root`, which must load.
fn loaded(root: &ResourceSource, defaults: &ResourceSource) -> Arc<crate::clouds::pack::Programs> {
    load_clouds(root, defaults)
        .expect("the required programs")
        .expect("the pack's clouds")
}

/// The `core/clouds` among `programs`.
fn faces(programs: &crate::clouds::pack::Programs) -> &Translated {
    programs.clouds.as_ref().expect("the pack's core/clouds")
}

/// The pack's fragment stage with `declarations` before its `main` and `body` in it.
fn fragment(declarations: &str, body: &str) -> String {
    format!(
        "#version 330\nlayout(location = 1) in vec4 vertexColor;\n{declarations}\n\
         void main() {{\n{body}\n}}\n"
    )
}

/// The packs' clouds as the atlas loads them, the game's stages under a pack's `fsh`.
fn clouds(fsh: &str) -> Result<Option<Arc<crate::clouds::pack::Programs>>, RequiredShaderRefused> {
    let defaults = source(&[(VSH, CLOUDS_VSH), (FSH, CLOUDS_FSH)]);
    let root = source(&[(VSH, CLOUDS_VSH), (FSH, fsh)]);
    load_clouds(&root, &defaults)
}

/// 26.4 compiles `core/clouds` once, with none of the stages' defines: Improved Transparency reads
/// its colour and depth through `core/blit_clouds`. A shader still written for the stages keeps
/// its classic branch alone, and what a stage's branch breaks refuses nothing.
#[test]
fn a_clouds_shader_never_sees_an_improved_transparency_stage() {
    let fsh = |branch: &str| {
        fragment(
            "layout(std140) uniform Other {\n    vec4 Tint;\n};\nlayout(location = 0) out vec4 fragColor;",
            &format!("fragColor = vertexColor;\n{branch}\n    fragColor *= Tint;\n#endif"),
        )
    };
    for define in [
        "OIT",
        "OIT_DEPTH_BOUNDS",
        "OIT_TRANSMITTANCE",
        "OIT_ACCUMULATE",
    ] {
        let programs = clouds(&fsh(&format!("#ifdef {define}"))).unwrap();
        let programs = programs.expect("the pack's clouds");
        assert_eq!(faces(&programs).fragment_writes(), [0], "{define}");
    }
    let refused = clouds(&fsh("#ifndef OIT")).unwrap_err();
    assert_eq!(refused.pipeline, "minecraft:pipeline/clouds");
}

const SCREEN_VSH: &str = "assets/minecraft/shaders/core/screentriangle.vsh";
const BLIT_FSH: &str = "assets/minecraft/shaders/core/blit_clouds.fsh";
/// `screentriangle.vsh` and `blit_clouds.fsh` in shape.
const SCREEN: &str = "#version 330\nlayout(location = 0) out vec2 texCoord;\nvoid main() {\n    \
    vec2 at = vec2((gl_VertexIndex << 1) & 2, gl_VertexIndex & 2);\n    \
    gl_Position = vec4(at * 2.0 - 1.0, 0.0, 1.0);\n    texCoord = at;\n}\n";
const BLIT: &str = "#version 330\nuniform sampler2D InSampler;\nuniform sampler2D InDepthSampler;\n\
    layout(location = 0) out vec4 fragColor;\nvoid main() {\n    \
    ivec2 at = ivec2(gl_FragCoord.xy);\n    \
    gl_FragDepth = texelFetch(InDepthSampler, at, 0).r;\n    \
    fragColor = texelFetch(InSampler, at, 0);\n}\n";

/// The packs' cloud blit as the atlas loads it, the game's stages under a pack's `fsh`.
fn blit(fsh: &str) -> Result<Box<[Translated; 3]>, RequiredShaderRefused> {
    let defaults = source(&[(SCREEN_VSH, SCREEN), (BLIT_FSH, BLIT)]);
    assert!(matches!(load_clouds(&defaults, &defaults), Ok(None)));
    let root = source(&[(SCREEN_VSH, SCREEN), (BLIT_FSH, fsh)]);
    let programs = load_clouds(&root, &defaults)?.expect("the pack's blit");
    assert!(programs.clouds.is_none(), "the game's own clouds");
    let programs = Arc::into_inner(programs).expect("one owner");
    Ok(programs.blit.expect("the pack's core/blit_clouds"))
}

/// `core/blit_clouds` is translated once for each Improved Transparency stage with that stage's
/// defines (`OIT_SNIPPET`'s and the stage's): here the transmittance stage alone writes two
/// coefficient targets (`OIT_TRANSMITTANCE_TARGET_COUNT` is 2).
#[test]
fn a_cloud_blit_is_translated_for_each_improved_transparency_stage() {
    let fsh = "#version 330\n#ifdef OIT_TRANSMITTANCE\n\
        layout(location = 0) out vec4 bins[OIT_TRANSMITTANCE_TARGET_COUNT];\n\
        #else\nlayout(location = 0) out vec4 fragColor;\n#endif\nvoid main() {\n\
        #if defined(OIT_TRANSMITTANCE) && defined(OIT_ALPHA_ONLY) && defined(OIT) \
        && OIT_NUMBER_OF_DEPTH_BINS == 8 && defined(RENDERPEARL_DEPTH_IS_ZERO_TO_ONE)\n    \
        bins[0] = vec4(1.0);\n    bins[1] = vec4(1.0);\n\
        #elif defined(OIT_DEPTH_BOUNDS) && defined(OIT_ALPHA_ONLY)\n    fragColor = vec4(1.0);\n\
        #elif defined(OIT_ACCUMULATE) && !defined(OIT_ALPHA_ONLY)\n    fragColor = vec4(2.0);\n\
        #endif\n}\n";
    let programs = blit(fsh).unwrap();
    let writes: Vec<Vec<u32>> = programs.iter().map(|p| p.fragment_writes()).collect();
    assert_eq!(writes, [vec![0], vec![0, 1], vec![0]]);
}

/// Every stage is given the clouds' colour and depth, and only the stage samplers its pass binds:
/// the depth bounds to the transmittance and accumulate stages, the bins to the accumulate stage.
/// A stage reading another, or a block outside the blit's layout, fails the load at its pipeline.
#[test]
fn each_cloud_blit_stage_is_given_its_passs_samplers() {
    let read = |declared: &str, condition: &str, term: &str| {
        BLIT.replace("void main()", &format!("{declared}\nvoid main()"))
            .replace(
                "}\n",
                &format!("\n#if {condition}\n    fragColor += {term};\n#endif\n}}\n"),
            )
    };
    let sampled = |stage: &str, sampler: &str| {
        read(
            &format!("uniform sampler2D {sampler};"),
            &format!("defined({stage})"),
            &format!("texelFetch({sampler}, at, 0)"),
        )
    };
    for (stage, sampler, index) in [
        ("OIT_TRANSMITTANCE", "DepthBoundsSampler", 1),
        ("OIT_ACCUMULATE", "DepthBoundsSampler", 2),
        ("OIT_ACCUMULATE", "Bins0", 2),
        ("OIT_ACCUMULATE", "Bins1", 2),
    ] {
        let programs = blit(&sampled(stage, sampler)).expect("the sampler is its stage's");
        for name in ["InSampler", "InDepthSampler", sampler] {
            let program = &programs[index];
            let at = program.other.iter().position(|n| n == name).unwrap();
            assert_eq!(
                program.stages_reading(program.other_binding(at)),
                wgpu::ShaderStages::FRAGMENT,
                "{stage} {name}"
            );
        }
    }
    let block = "layout(std140) uniform Fog {\n    vec4 FogColor;\n};";
    for (fsh, stage, named) in [
        (
            sampled("OIT_DEPTH_BOUNDS", "DepthBoundsSampler"),
            "depth_bounds",
            "DepthBoundsSampler",
        ),
        (
            sampled("OIT_TRANSMITTANCE", "Bins0"),
            "transmittance",
            "Bins0",
        ),
        (sampled("OIT_ACCUMULATE", "Bins2"), "accumulate", "Bins2"),
        (
            read(block, "defined(OIT_ACCUMULATE)", "FogColor"),
            "accumulate",
            "Fog",
        ),
    ] {
        let refused = blit(&fsh).unwrap_err();
        let pipeline = format!("minecraft:pipeline/oit_{stage}_blit_clouds");
        assert_eq!(refused.pipeline, pipeline, "{named}");
        assert!(refused.why.contains(named), "{refused}");
    }
}

/// Vanilla's own shaders from the prepared resources under a pack replacing one include: `fog.glsl`
/// changes `core/clouds` alone, `oit_common.glsl` the blit alone, `projection.glsl` both, and each
/// loads as vanilla compiles it.
#[test]
#[ignore = "daily"]
fn a_pack_over_vanillas_cloud_shaders_changes_those_that_use_its_include() {
    let directory = crate::prepared_test_root::prepared_root(&[
        &["assets/minecraft/shaders/core/clouds.fsh"],
        &["assets/minecraft/shaders/core/blit_clouds.fsh"],
    ]);
    let vanilla = ResourceSource::directory(directory);
    for (include, changes) in [
        ("fog", (true, false)),
        ("oit_common", (false, true)),
        ("projection", (true, true)),
    ] {
        let path = format!("assets/minecraft/shaders/include/{include}.glsl");
        let text = vanilla.read_to_string(&path).unwrap() + "\nconst float PACK = 1.0;\n";
        let root = ResourceSource::overlay_with_layers(
            vanilla.clone(),
            [(path, Resource::bytes(text.into_bytes()))].into(),
            Default::default(),
            Default::default(),
            None,
        );
        let programs = loaded(&root, &vanilla);
        let changed = (programs.clouds.is_some(), programs.blit.is_some());
        assert_eq!(changed, changes, "{include}");
    }
}

/// Reading `Sampler0`, which no clouds pass binds, fails the load, as vanilla's builder refuses a
/// descriptor missing from the pipeline's layout. Writing the colour target with integers, which
/// vanilla's builder doesn't check, loads: the device doesn't take it, so the native clouds draw
/// (`core_clouds::clouds_for_frame`), with the note naming the target.
#[test]
fn a_clouds_program_reading_a_sampler_no_pass_binds_fails_the_load() {
    let sampler = fragment(
        "uniform sampler2D Sampler0;\nlayout(location = 0) out vec4 fragColor;",
        "fragColor = vertexColor * texture(Sampler0, vec2(0.5));",
    );
    let refused = clouds(&sampler).unwrap_err();
    assert_eq!(refused.pipeline, "minecraft:pipeline/clouds");
    assert!(refused.why.contains("Sampler0"), "{refused}");
    let integers = fragment(
        "layout(location = 0) out ivec4 fragColor;",
        "fragColor = ivec4(vertexColor * 255.0);",
    );
    let programs = clouds(&integers).unwrap().expect("the pack's clouds");
    let target = wgpu::TextureFormat::Rgba8Unorm;
    assert_eq!(
        faces(&programs).past_device_limit(&wgpu::Limits::default(), &[target]),
        Some(sunrise_glsl::PastDeviceLimit::ColourOutput {
            location: 0,
            kind: Some(naga::ScalarKind::Sint),
            components: 4,
            target
        })
    );
}

/// A pack replacing only an include the clouds' stages use changes them: the stages are
/// compared with their includes resolved (here the include turns on a second output). The same
/// include as the game's changes nothing.
#[test]
fn a_pack_replacing_only_an_include_of_the_clouds_changes_them() {
    const INCLUDE: &str = "assets/minecraft/shaders/include/extra.glsl";
    let fsh = fragment(
        "#moj_import <minecraft:extra.glsl>\nlayout(location = 0) out vec4 fragColor;\n\
         #if EXTRA\nlayout(location = 1) out vec4 extraColor;\n#endif",
        "fragColor = vertexColor;\n#if EXTRA\n    extraColor = vertexColor;\n#endif",
    );
    let game = [
        (VSH, CLOUDS_VSH),
        (FSH, &fsh),
        (INCLUDE, "#define EXTRA 0\n"),
    ];
    let defaults = source(&game);
    assert!(matches!(load_clouds(&defaults, &defaults), Ok(None)));
    let root = source(&[
        (VSH, CLOUDS_VSH),
        (FSH, &fsh),
        (INCLUDE, "#define EXTRA 1\n"),
    ]);
    let programs = loaded(&root, &defaults);
    assert_eq!(faces(&programs).fragment_writes(), [0, 1]);
}

/// An include the stage's defines drop is never read, as vanilla's shaderc preprocesses: one the
/// packs haven't refuses only the programs whose defines keep it.
#[test]
fn a_missing_include_refuses_only_the_programs_that_keep_it() {
    let behind = |branch: &str| {
        fragment(
            &format!(
                "{branch}\n#moj_import <minecraft:nowhere.glsl>\n#endif\n\
                 layout(location = 0) out vec4 fragColor;"
            ),
            "fragColor = vertexColor;",
        )
    };
    assert!(clouds(&behind("#ifdef NEVER_DEFINED")).unwrap().is_some());
    let refused = clouds(&behind("#ifndef NEVER_DEFINED")).unwrap_err();
    assert_eq!(refused.pipeline, "minecraft:pipeline/clouds");
    assert!(
        refused
            .why
            .contains("minecraft:shaders/include/nowhere.glsl"),
        "{refused}"
    );
}

/// `GlslCompiler` defines `RENDERPEARL_DEPTH_IS_ZERO_TO_ONE` for every program on a backend whose
/// depth runs from 0 to 1, `CLOUDS` among them: a shader reading a block no pipeline gives where
/// it is undefined still loads.
#[test]
fn every_clouds_program_has_the_zero_to_one_depth_define() {
    let fsh = fragment(
        "layout(std140) uniform Other {\n    vec4 Tint;\n};\nlayout(location = 0) out vec4 fragColor;",
        "fragColor = vertexColor;\n#ifndef RENDERPEARL_DEPTH_IS_ZERO_TO_ONE\n    fragColor *= Tint;\n#endif",
    );
    assert!(clouds(&fsh).expect("every program").is_some());
}

#[test]
fn only_an_active_include_override_selects_or_refuses_clouds() {
    const INCLUDE: &str = "assets/minecraft/shaders/include/variant.glsl";
    for (condition, active) in [("0", false), ("!defined(OIT)", true)] {
        let fsh = format!("#if {condition}\n#include <variant.glsl>\n#endif\n{CLOUDS_FSH}");
        let defaults = source(&[(VSH, CLOUDS_VSH), (FSH, &fsh), (INCLUDE, "")]);
        let root = source(&[
            (VSH, CLOUDS_VSH),
            (FSH, &fsh),
            (INCLUDE, "uniform float Broken;"),
        ]);
        if active {
            let refused = load_clouds(&root, &defaults).unwrap_err();
            assert_eq!(refused.pipeline, "minecraft:pipeline/clouds");
            let valid = source(&[
                (VSH, CLOUDS_VSH),
                (FSH, &fsh),
                (INCLUDE, "const float tint = 1.0;"),
            ]);
            assert!(load_clouds(&valid, &defaults).unwrap().is_some());
        } else {
            assert!(load_clouds(&root, &defaults).unwrap().is_none());
            let changed = format!("{CLOUDS_VSH}\n// pack override");
            let root = source(&[
                (VSH, &changed),
                (FSH, &fsh),
                (INCLUDE, "uniform float Broken;"),
            ]);
            assert!(load_clouds(&root, &defaults).unwrap().is_some());
        }
    }
}

/// A `DynamicTransforms` larger than its slot (26.3's 160 bytes and an 8-member array, 288) in
/// the clouds' fragment stage: the native clouds draw and the pack stays, as before this change;
/// one within its slot loads.
#[test]
fn a_clouds_vanilla_block_past_its_slot_draws_natively() {
    let fsh = |extra: &str| {
        fragment(
            &format!(
                "layout(std140) uniform DynamicTransforms {{\n    mat4 ModelViewMat;\n    \
                 mat4 TextureMat;\n    vec4 ColorModulator;\n    vec3 ModelOffset;\n{extra}}};\n\
                 layout(location = 0) out vec4 fragColor;"
            ),
            "    fragColor = vertexColor * ColorModulator;",
        )
    };
    assert!(clouds(&fsh("    vec4 More;\n")).unwrap().is_some());
    assert!(clouds(&fsh("    vec4 More[8];\n")).unwrap().is_none());
}

/// What only the clouds' pipeline refuses, after the translation, names the declaration it is
/// about: a vanilla sampler read in an included file (no clouds pass binds one) at that file's
/// line.
#[test]
fn a_refusal_after_the_translation_names_the_declaration() {
    let tinted = "// tint\nuniform sampler2D Sampler1;\nvec4 tint() { return texture(Sampler1, vec2(0.5)); }\n";
    let fsh = fragment(
        "#moj_import <minecraft:tint.glsl>\nlayout(location = 0) out vec4 fragColor;",
        "    fragColor = vertexColor * tint();",
    );
    let defaults = source(&[(VSH, CLOUDS_VSH), (FSH, CLOUDS_FSH)]);
    let tint = "assets/minecraft/shaders/include/tint.glsl";
    let root = source(&[(VSH, CLOUDS_VSH), (FSH, &fsh), (tint, tinted)]);
    let refused = load_clouds(&root, &defaults).unwrap_err();
    let at = |file: &str, line, message: &str| {
        sunrise_glsl::Location {
            file: file.into(),
            line,
        }
        .error(message)
        .to_string()
    };
    assert_eq!(
        refused.why,
        at(
            "minecraft:shaders/include/tint.glsl",
            2,
            "Sampler1 is not a sampler of this pipeline"
        )
    );
}
