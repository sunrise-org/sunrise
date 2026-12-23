    #[test]
    #[ignore = "daily"]
    fn prepared_oit_run_ranges_after_rejected_run_draw_their_own_pipeline() {
        use super::super::oit::{CloudSamples, Stage};
        let _guard = crate::gfx::test_gpu::lock();
        let Some((device, queue)) = crate::gfx::test_gpu::oit_device() else {
            return;
        };
        let oit_alpha = |alpha: &str| {
            format!(
                "#version 330\n#include <minecraft:oit.glsl>\n#ifndef OIT_ALPHA_ONLY\nout vec4 fragColor;\n#endif\nvoid main() {{\n#ifdef OIT_ALPHA_ONLY\n    executeAlphaOnlyPhase(gl_FragCoord.z, {alpha});\n#else\n#ifdef OIT_ACCUMULATE\n    fragColor = sampleColorForAccumulation(vec4(1.0, 0.0, 0.0, {alpha}));\n#else\n    fragColor = vec4(1.0, 0.0, 0.0, {alpha});\n#endif\n#endif\n}}\n"
            )
        };
        let shaders = [
            "#version 330\nout vec4 fragColor;\nvoid main() { fragColor = vec4(1.0); }\n"
                .to_owned(),
            oit_alpha("0.5"),
            oit_alpha("0.25"),
        ];
        let registered: [RenderPipeline; 3] = std::array::from_fn(|slot| {
            let p = RenderPipeline::new(
                Identifier::parse(&format!("test:oit_p{slot}")).unwrap(),
                Identifier::parse(&format!("test:core/oit{slot}")).unwrap(),
                if slot == 0 {
                    PipelineBlend::Opaque
                } else {
                    PipelineBlend::Translucent
                },
                WorldDepth::ThroughWalls,
            );
            if slot == 0 { p } else { p.order_independent() }
        });
        let set = Pipelines::build(&registered, 6671, |file| {
            if let Some(rest) = file.strip_prefix("assets/test/shaders/core/oit") {
                if rest.ends_with(".vsh") {
                    return Ok(Some(VSH.to_owned()));
                }
                if let Some(num) = rest.strip_suffix(".fsh") {
                    let slot: usize = num.parse().unwrap();
                    return Ok(Some(shaders[slot].clone()));
                }
            }
            Ok(stub_asset(file))
        })
        .unwrap();

        let oit_vertices = [
            quad([0.0, 0.0, 32.0, 64.0], 2.0, [255; 4]),
            quad([0.0, 0.0, 32.0, 64.0], 2.0, [255; 4]),
            quad([32.0, 0.0, 64.0, 64.0], 2.0, [255; 4]),
        ]
        .concat();
        let oit_runs: [PipelineRun; 3] = std::array::from_fn(|slot| PipelineRun {
            slot: slot as u32,
            stage: Stage::DepthBounds as u32,
            quads: 1,
            modifier_stack: 0,
        });

        let mut primitives =
            WorldPrimitives::new(&device, (wgpu::TextureFormat::Rgba8Unorm, false));
        primitives.pipelines.build(&device, &set, None).unwrap();
        let aux = device
            .create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width: SIZE,
                    height: SIZE,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba16Float,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        assert!(primitives.prepare(
            &device,
            &mut |buffer, bytes| queue.write_buffer(buffer, 0, bytes),
            &world_primitives::Batch {
                pipelines: Batch {
                    set: Some(&set),
                    oit_vertices: &oit_vertices,
                    oit_runs: &oit_runs,
                    ..Default::default()
                },
                ..Default::default()
            },
            view_proj(),
            [SIZE, SIZE],
            &aux,
            None,
        ));
        primitives.prepare_oit_mod_pipelines(
            &device,
            Some(CloudSamples {
                generation: 1,
                views: [&aux; 3],
            }),
        );
        assert_eq!(primitives.pipelines.oit_runs.len(), 2);

        let alphas = |range| {
            draw_prepared_run_samples::<16>(
                &device,
                &queue,
                &primitives,
                wgpu::TextureFormat::Rgba32Float,
                wgpu::Color::TRANSPARENT,
                Some(Stage::DepthBounds),
                range,
            )
            .map(|px| f32::from_le_bytes(px[12..16].try_into().unwrap()))
        };
        assert_eq!(
            alphas(0..1),
            [0.0, 0.0],
            "rejected non-OIT submitted run 0 must draw nothing"
        );
        assert_eq!(
            alphas(1..2),
            [0.5, 0.0],
            "submitted OIT run 1 must draw slot 1 after non-OIT run 0 was rejected"
        );
        assert_eq!(
            alphas(2..3),
            [0.0, 0.25],
            "submitted OIT run 2 must draw slot 2 instead of clamping past self.oit_runs.len()"
        );
    }

    #[test]
    fn item_pipeline_reads_entity_vertices_and_named_samplers_in_world_and_hand() {
        use crate::gfx::Vertex;
        use wgpu::util::DeviceExt;
        let _guard = crate::gfx::test_gpu::lock();
        let Some((device, queue)) = device() else {
            return;
        };
        let id = |name| Identifier::parse(name).unwrap();
        let sampler = Sampler::new(SamplerFilter::Nearest, SamplerAddress::Repeat);
        let pipe = RenderPipeline::new(
            id("test:item"),
            id("test:core/item"),
            PipelineBlend::Opaque,
            WorldDepth::Tested,
        )
        .sampler("Sampler2", sampler)
        .sampler("Sampler0", sampler)
        .sampler("Sampler1", sampler);
        let set = Pipelines::build(&[pipe], 1, |file| match file {
            "assets/test/shaders/core/item.vsh" => Ok(Some(VSH.to_owned())),
            "assets/test/shaders/core/item.fsh" => Ok(Some(
                "#version 330
in vec2 texCoord0;
in vec4 vertexColor;
uniform sampler2D Sampler1;
uniform sampler2D Sampler2;
uniform sampler2D Sampler0;
out vec4 fragColor;
void main() {
    fragColor = vec4(texture(Sampler0, texCoord0).r, texture(Sampler1, texCoord0).g,
        texture(Sampler2, texCoord0).b, vertexColor.a);
}"
                .into(),
            )),
            other => Ok(stub_asset(other)),
        })
        .unwrap();
        let setup = mod_api::RenderSetup::new(id("test:draw"), id("test:item"))
            .with_texture(
                "Sampler0",
                mod_api::RenderTypeTextureSource::AtlasSprite(id("test:stone")),
                SamplerFilter::Nearest,
                SamplerAddress::ClampToEdge,
            )
            .use_lightmap(true)
            .use_overlay(true);
        let texture = |view_id, rgba: [u8; 4]| {
            let (_, view) = crate::gfx::mod_uniforms::create_rgba_texture(
                &device,
                &queue,
                "test",
                [1, 1],
                &rgba,
            );
            ResolvedSet1Entry::Texture {
                view_id,
                view,
                mips: None,
            }
        };
        let bindings = ResolvedDrawBindings {
            entries: vec![
                texture(2, [0, 0, 255, 255]),
                texture(1, [186, 0, 0, 255]),
                texture(3, [0, 255, 0, 255]),
            ],
            sampler_layout: SamplerLayout::default(),
            push_constants: None,
        };
        let plan = set.built()[0]
            .as_ref()
            .unwrap()
            .item_bindings(&setup, false, false, false)
            .unwrap();
        use wgpu::TextureFormat::{Rgba8Unorm, Rgba16Float};
        for (world, linear, format, expected) in [
            (Rgba8Unorm, false, Rgba8Unorm, [186., 255., 255., 255.]),
            (Rgba16Float, true, Rgba16Float, [0.5, 1., 1., 1.]),
            (Rgba16Float, true, Rgba8Unorm, [186., 255., 255., 255.]),
            (Rgba16Float, false, Rgba8Unorm, [186., 255., 255., 255.]),
        ] {
            let mut primitives = WorldPrimitives::new(&device, (world, linear));
            primitives.pipelines.build(&device, &set, None).unwrap();
            primitives
                .pipelines
                .resolve_item(&device, format, 4, 0, &plan, Some(&bindings))
                .unwrap();
            let mut writes = Vec::new();
            let previous = primitives.pipelines.last_vanilla_blocks;
            primitives.pipelines.upload_items(
                &mut |b, data| {
                    assert_ne!(b, &primitives.pipelines.vanilla);
                    writes.push(b.clone());
                    queue.write_buffer(b, 0, data)
                },
                || fallback_vanilla_blocks(view_proj(), [SIZE, SIZE], 0.),
                view_proj(),
            );
            assert_eq!(writes.len(), 2);
            assert_ne!(writes[0], writes[1]);
            assert_eq!(previous, primitives.pipelines.last_vanilla_blocks);
            let vertices = [
                quad([0., 0., 32., 64.], 2., [255; 4]),
                quad([32., 0., 64., 64.], 2., [255; 4]),
            ]
            .concat()
            .into_iter()
            .map(|v| Vertex {
                pos: v.pos,
                uv: v.uv,
                color: v.color,
                ..bytemuck::Zeroable::zeroed()
            })
            .collect::<Vec<_>>();
            let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytemuck::cast_slice(&vertices),
                usage: wgpu::BufferUsages::VERTEX,
            });
            let indices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytemuck::cast_slice(&[0u32, 1, 2, 2, 3, 0]),
                usage: wgpu::BufferUsages::INDEX,
            });
            let pixel = render_with(
                (&device, &queue),
                &mut primitives,
                format,
                Batch::default(),
                false,
                |p, pass, _| {
                    pass.set_vertex_buffer(0, buffer.slice(..));
                    pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint32);
                    if world == format {
                        p.pipelines.bind_item(pass, 4, false, false);
                        pass.draw_indexed(0..6, 0, 0..1);
                    }
                    p.pipelines.bind_item(pass, 4, true, true);
                    pass.draw_indexed(0..6, 4, 0..1);
                },
            );
            if world == format {
                assert_near(pixel(16, 32), expected, 0.005, "world");
            }
            assert_near(pixel(48, 32), expected, 0.005, "overlay hand");
        }
    }
