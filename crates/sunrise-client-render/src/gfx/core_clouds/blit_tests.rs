//! The clouds under Improved Transparency as vanilla orders them: vanilla's own `core/clouds` into
//! the clouds' colour and depth, then `core/blit_clouds` once a stage into that stage's targets.
use super::super::CoreClouds;
use super::super::tests::{prepare_cell_above, vanillas_program};
use super::*;
use crate::gfx::oit::blit_clouds::NativeBlit;
use crate::resource_source::ResourceSource;

const SIZE: u32 = 8;
/// The pixel under the cell, and one its bottom (12 blocks wide, 10 above) doesn't reach.
const MIDDLE: [u32; 2] = [4, 4];
const CORNER: [u32; 2] = [0, 0];

/// Vanilla's own `core/blit_clouds` from the prepared resources, translated for each stage.
fn vanillas_blit(root: &ResourceSource) -> [Translated; 3] {
    let shader = |name: &str| {
        root.read_to_string(&format!("assets/minecraft/shaders/core/{name}"))
            .unwrap()
    };
    let include = |id: &str| {
        let (namespace, path) = id.split_once(':')?;
        root.read_to_string(&format!("assets/{namespace}/{path}"))
            .ok()
    };
    OIT_STAGES.each_ref().map(|stage| {
        let program = crate::core_shader::translate_core_with(
            &shader("screentriangle.vsh"),
            &shader("blit_clouds.fsh"),
            stage.defines,
            &include,
            &GLUE,
            &|name| SAMPLERS.contains(&name) || stage.samplers.contains(&name),
        )
        .unwrap_or_else(|e| panic!("{}: {e:?}", stage.pipeline));
        check(&program).expect("vanilla's own blocks");
        program
    })
}

fn texture(device: &wgpu::Device, format: wgpu::TextureFormat) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn view(texture: &wgpu::Texture) -> wgpu::TextureView {
    texture.create_view(&Default::default())
}

/// The texel of `texture` at `at`, a half or a full float a channel.
fn texel(
    (device, queue): (&wgpu::Device, &wgpu::Queue),
    texture: &wgpu::Texture,
    at: [u32; 2],
) -> Vec<f32> {
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 256 * u64::from(SIZE),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: Some(SIZE),
            },
        },
        texture.size(),
    );
    queue.submit([encoder.finish()]);
    readback.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let data = readback.slice(..).get_mapped_range().unwrap();
    let size = texture.format().block_copy_size(None).unwrap() as usize;
    let start = at[1] as usize * 256 + at[0] as usize * size;
    let bytes = &data[start..start + size];
    match texture.format() {
        wgpu::TextureFormat::Rgba16Float => (bytes.as_chunks::<2>().0.iter())
            .map(|b| half::f16::from_le_bytes(*b).to_f32())
            .collect(),
        _ => bytemuck::pod_collect_to_vec(bytes),
    }
}

/// A pass over `targets`, each cleared to its colour, and `depth` cleared to `far`.
fn pass<'e>(
    encoder: &'e mut wgpu::CommandEncoder,
    targets: &[(&wgpu::Texture, wgpu::Color)],
    depth: &wgpu::Texture,
    far: f32,
) -> wgpu::RenderPass<'e> {
    let views: Vec<_> = targets.iter().map(|(t, _)| view(t)).collect();
    let attachments: Vec<_> = (views.iter().zip(targets))
        .map(|(view, (_, clear))| {
            Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(*clear),
                    store: wgpu::StoreOp::Store,
                },
            })
        })
        .collect();
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: None,
        color_attachments: &attachments,
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: &view(depth),
            depth_ops: Some(wgpu::Operations {
                load: wgpu::LoadOp::Clear(far),
                store: wgpu::StoreOp::Store,
            }),
            stencil_ops: None,
        }),
        ..Default::default()
    })
}

/// `LevelRenderer`'s clears: the depth bounds', and zero for every other target.
const BOUNDS_CLEAR: wgpu::Color = wgpu::Color {
    r: -(f32::MAX as f64),
    g: 0.0,
    b: 0.0,
    a: 0.0,
};

fn close(got: &[f32], want: [f32; 4], what: &str) {
    for (got, want) in got.iter().zip(want) {
        assert!((got - want).abs() < 0.01, "{what}: {got} for {want}");
    }
}

/// Who blits in a run: vanilla's shader as a pack's, or the native one.
enum Blit<'a> {
    Pack(&'a mut CoreBlit),
    Native(&'a NativeBlit),
}

/// One cell of alpha 0.8, 10 blocks above the camera, through vanilla's `core/clouds`: its colour
/// is 0.8 * 0.7 = 0.56 before the blend, 114 of 255 after it, its alpha 204 of 255. The blit gives
/// each stage, from vanilla's shader and from the native one alike:
/// - the depth bounds: -10, 10, the clouds' own depth, and 0, being see-through. (The clouds'
///   colour in place of these is what a `core/clouds` drawn as a stage left there.) Nothing beside
///   the cell, nor behind a nearer world;
/// - the transmittance, between bounds 6 and 14 blocks: half way, so bin 3 of 8 receives half the
///   absorbance (-ln 0.2 = 1.609), the four behind it all of it;
/// - the accumulated colour: nothing in front, so 114 of 255 (0.447) and the alpha, 0.8.
#[test]
#[ignore = "daily"]
fn vanillas_clouds_then_their_blit_fill_each_improved_transparency_target() {
    let _gpu = crate::gfx::test_gpu::lock();
    let directory = crate::prepared_test_root::prepared_root(&[
        &["assets/minecraft/shaders/core/clouds.fsh"],
        &["assets/minecraft/shaders/core/blit_clouds.fsh"],
        &["assets/minecraft/shaders/include/oit.glsl"],
    ]);
    let root = ResourceSource::directory(directory);
    let (program, blit) = (vanillas_program(&root), vanillas_blit(&root));
    let Some((device, queue)) = crate::gfx::test_gpu::oit_device() else {
        return;
    };
    let gpu = (&device, &queue);
    let (byte, half, full, depth) = (
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureFormat::Rgba16Float,
        wgpu::TextureFormat::Rgba32Float,
        wgpu::TextureFormat::Depth32Float,
    );
    let mut core = CoreClouds::new(&device, byte, &program).expect("the clouds' pipelines");
    let vanilla = prepare_cell_above(&device, &queue, &mut core, 0.8);
    let (color, clouds_depth) = (texture(&device, byte), texture(&device, depth));
    let indices = crate::gfx::Renderer::quad_indices(&device, 64);
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let targets = [(&color, wgpu::Color::TRANSPARENT)];
        let mut pass = pass(&mut encoder, &targets, &clouds_depth, 0.0);
        core.draw(&mut pass, true, &indices);
    }
    queue.submit([encoder.finish()]);
    let cloud_depth = texel(gpu, &clouds_depth, MIDDLE)[0];
    let (color, clouds_depth) = (view(&color), view(&clouds_depth));
    let clouds = CloudsViews {
        color: &color,
        depth: &clouds_depth,
    };

    let mut pack = CoreBlit::new(&device, &blit).expect("the blit's pipelines");
    let mut uploads = crate::gfx::upload::Uploads::new(&device);
    let mut encoder = device.create_command_encoder(&Default::default());
    pack.prepare(&mut uploads, &mut encoder, &vanilla);
    uploads.finish(&encoder);
    queue.submit([encoder.finish()]);
    let projection: &[f32] = &bytemuck::pod_collect_to_vec::<u8, f32>(&vanilla[256..320]);
    let native = NativeBlit::new(&device, [projection[10], projection[14]]);

    // The bounds the later stages sample: 6 to 14 blocks.
    let culled = texture(&device, full);
    queue.write_texture(
        culled.as_image_copy(),
        bytemuck::cast_slice(&[-6.0f32, 14.0, 0.0, 0.0].repeat((SIZE * SIZE) as usize)),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(SIZE * 16),
            rows_per_image: Some(SIZE),
        },
        culled.size(),
    );
    for (name, mut by) in [
        ("vanilla's", Blit::Pack(&mut pack)),
        ("native", Blit::Native(&native)),
    ] {
        let coefficients = [0, 1].map(|_| texture(&device, half));
        let unwritten = [0, 1].map(|_| texture(&device, half));
        let mut generation = 0;
        let mut stage = |stage: Stage,
                         sampled: &[wgpu::Texture; 2],
                         targets: &[(&wgpu::Texture, wgpu::Color)],
                         far: f32| {
            let [bounds, first, second] = [&culled, &sampled[0], &sampled[1]].map(view);
            let views = [&bounds, &first, &second];
            generation += 1;
            if let Blit::Pack(blit) = &mut by {
                blit.bind(&device, clouds, &CloudSamples { generation, views });
            }
            let world = texture(&device, depth);
            let mut encoder = device.create_command_encoder(&Default::default());
            {
                let mut pass = pass(&mut encoder, targets, &world, far);
                match &by {
                    Blit::Pack(blit) => blit.draw(&mut pass, stage),
                    Blit::Native(blit) => blit.draw(&device, &mut pass, clouds, views, stage),
                }
            }
            queue.submit([encoder.finish()]);
        };
        let bounds = texture(&device, full);
        let targets = [(&bounds, BOUNDS_CLEAR)];
        stage(Stage::DepthBounds, &unwritten, &targets, 0.0);
        let got = texel(gpu, &bounds, MIDDLE);
        close(&got, [-10.0, 10.0, cloud_depth, 0.0], name);
        assert_eq!(got[2], cloud_depth, "{name}: the clouds' own depth");
        let clear = [-f32::MAX, 0.0, 0.0, 0.0];
        assert_eq!(texel(gpu, &bounds, CORNER), clear, "{name}");
        stage(Stage::DepthBounds, &unwritten, &targets, 1.0);
        assert_eq!(texel(gpu, &bounds, MIDDLE), clear, "{name}: hidden");

        let zero = wgpu::Color::TRANSPARENT;
        let targets = [(&coefficients[0], zero), (&coefficients[1], zero)];
        stage(Stage::Transmittance, &unwritten, &targets, 0.0);
        let (first, second) = (&coefficients[0], &coefficients[1]);
        close(&texel(gpu, first, MIDDLE), [0.0, 0.0, 0.0, 0.805], name);
        close(&texel(gpu, second, MIDDLE), [1.609; 4], name);
        assert_eq!(texel(gpu, second, CORNER), [0.0; 4], "{name}");

        let accumulated = texture(&device, half);
        let targets = [(&accumulated, zero)];
        stage(Stage::Accumulate, &coefficients, &targets, 0.0);
        let got = texel(gpu, &accumulated, MIDDLE);
        close(&got, [0.447, 0.447, 0.447, 0.8], name);
        assert_eq!(texel(gpu, &accumulated, CORNER), [0.0; 4], "{name}");
    }
}
