//! A resource pack's `core/clouds` shader (26.4's `CloudRenderer` cloud pipeline): the
//! clouds drawn by the pack's GLSL from the faces `CloudRenderer.buildMesh` encodes (`CloudFaces`,
//! an `R8_SINT` texel buffer, here a storage buffer of ints) and its `CloudInfo` block, as a pack
//! that shades or reshapes the clouds expects. Improved Transparency draws them with the same
//! program, once, into a target of their own (`Oit::clouds_pass`), which `core/blit_clouds`
//! ([`blit`]) feeds to each stage. Without a pack's the clouds draw natively (`clouds.rs`,
//! `vs_cloud`).

pub(crate) mod blit;

use sunrise_glsl::{Glue, Translated};

/// `core/clouds`: no vertex input, the face and its corner from `gl_VertexIndex`.
pub(crate) const GLUE: Glue = Glue {
    inputs: &[],
    prelude: "",
    setup: "",
    // ProjMat already has wgpu's reversed 0 to 1 depth.
    finish: "",
    vertex_id: "int(gl_VertexIndex)",
    fragment_finish: None,
    interface: sunrise_shaders::DEVICELESS_INTERFACE_LIMITS,
};

/// The pipeline's own block and texel buffer, beside the vanilla blocks.
pub(crate) const INFO_BLOCK: &str = "CloudInfo";
pub(crate) const FACES: &str = "CloudFaces";

/// Each vanilla block's offset in the one buffer (`core_shader::BLOCKS` order), then
/// `CloudInfo`'s.
const BLOCK_OFFSETS: [u64; 4] = [0, 256, 512, 768];
const INFO_OFFSET: u64 = 1024;
const INFO_SIZE: u64 = 48;
/// The uniform bytes a frame writes: the vanilla blocks (`core_lines::uniforms`), `CloudInfo`.
const UNIFORM_BYTES: usize = (INFO_OFFSET + INFO_SIZE) as usize;
/// The faces buffer's first size, in ints (a thousand faces); it grows to what a frame needs.
const FIRST_CAPACITY: u64 = 3 * 1024;

/// Why a frame's faces don't fit: more bytes than the device binds to one storage buffer. The
/// frame's clouds then draw natively.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TooManyFaces {
    pub bytes: u64,
    pub limit: u64,
}

/// What an `OitStage` adds to a pipeline: the stage's defines (`OIT_SNIPPET`'s, then the stage
/// snippet's) and the samplers its pass gives. A program reading any other is refused.
pub(crate) struct OitStageSource {
    /// The cloud blit's location (`finishDynamicPipeline`'s `pipeline/oit_<stage>_blit_clouds`).
    pub pipeline: &'static str,
    pub defines: &'static [&'static str],
    pub samplers: &'static [&'static str],
}

/// The stage samplers, in the order [`super::oit::CloudSamples::views`] gives their textures (the
/// pack text's Improved Transparency stages bind them by the same names).
pub(crate) use sunrise_mod_pipeline::OIT_STAGE_SAMPLERS as STAGE_SAMPLERS;

/// The defines of the cloud pipeline: none of their own. The backend's, which every
/// program has, the translator adds (`core_shader::DEPTH_ZERO_TO_ONE`).
pub(crate) const CLASSIC_DEFINES: [&str; 0] = [];

/// `OitStage`'s order. `OIT_NUMBER_OF_DEPTH_BINS` is `LevelRenderer.OIT_NUMBER_OF_DEPTH_BINS` (8), its
/// attachments `OIT_TRANSMITTANCE_TARGET_COUNT` (2), as `oit.rs` draws them. The backend's
/// define, which every program has, the translator adds.
pub(crate) const OIT_STAGES: [OitStageSource; 3] = [
    oit_stage("minecraft:pipeline/oit_depth_bounds_blit_clouds", 0),
    oit_stage("minecraft:pipeline/oit_transmittance_blit_clouds", 1),
    oit_stage("minecraft:pipeline/oit_accumulate_blit_clouds", 2),
];

const fn oit_stage(pipeline: &'static str, index: usize) -> OitStageSource {
    let spec = sunrise_mod_pipeline::OIT_STAGES[index];
    OitStageSource {
        pipeline,
        defines: spec.defines,
        samplers: spec.samplers,
    }
}

/// The cloud pipeline's location (the flat one's is made from the same program).
pub(crate) const CLASSIC_PIPELINE: &str = "minecraft:pipeline/clouds";

/// Why a translated program can't make its pipeline here, as vanilla's builder refuses a
/// descriptor missing from the pipeline's layout: it reads one of vanilla's samplers (`Sampler0`
/// to `Sampler2`), which no clouds pass binds. Checked when the packs load, so the load fails as
/// vanilla's compile failure fails its reload; the error names the declaration it is about. (A
/// colour output the device doesn't take, which vanilla doesn't check, draws natively instead:
/// `clouds_for_frame`.)
pub(crate) fn check(program: &Translated) -> Result<(), sunrise_glsl::Error> {
    for (name, binding) in crate::core_shader::SAMPLERS {
        if !(program.stages_reading(binding) | program.stages_reading(binding + 1)).is_empty() {
            return Err(program
                .declared_at(binding)
                .error(format!("{name} is not a sampler of this pipeline")));
        }
    }
    Ok(())
}

/// One program's pipelines (fancy clouds with back faces culled, flat ones without) and where
/// its group binds what.
struct Draw {
    fancy: wgpu::RenderPipeline,
    flat: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    /// Where the shader reads `CloudFaces`; none when it doesn't (its vertex stage may place
    /// the quads from `gl_VertexIndex` alone).
    faces_binding: Option<u32>,
    info_binding: Option<u32>,
    /// Vanilla's blocks' sizes as the program binds them
    /// (`expression_blocks::vanilla_block_size`), then `CloudInfo`'s.
    block_sizes: [u64; 4],
    info_size: u64,
}

/// The packs' cloud pipelines and their buffers.
pub(crate) struct CoreClouds {
    draw: Draw,
    group: wgpu::BindGroup,
    uniform: wgpu::Buffer,
    faces: wgpu::Buffer,
    /// Ints the faces buffer holds.
    capacity: u64,
    /// The faces uploaded last, in quads, and what they were built for: while it holds, they
    /// are not built again (`CloudRenderer.prepare`).
    quads: u32,
    key: Option<crate::clouds::pack::FacesKey>,
}

impl Draw {
    /// `program`'s pipelines into a target of `format`: translucent, the default depth test and
    /// writes, back faces culled for the fancy clouds only.
    fn new(device: &wgpu::Device, program: &Translated, format: wgpu::TextureFormat) -> Self {
        let binding = |name: &str| {
            program
                .other
                .iter()
                .position(|n| n == name)
                .map(|i| program.other_binding(i))
        };
        let faces_binding = binding(FACES);
        let info_binding = binding(INFO_BLOCK);
        let module = |label, module: &naga::Module| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Naga(std::borrow::Cow::Owned(module.clone())),
            })
        };
        let vertex = module("Resource pack clouds (vertex)", &program.vertex);
        let fragment = module("Resource pack clouds (fragment)", &program.fragment);
        let entry = |binding: u32, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty,
            count: None,
        };
        let block_sizes: [u64; 4] =
            std::array::from_fn(|i| super::expression_blocks::vanilla_block_size(program, i));
        let block = |binding: u32, size: u64| {
            entry(
                binding,
                wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(size),
                },
            )
        };
        let mut entries: Vec<wgpu::BindGroupLayoutEntry> =
            (0..4).map(|b| block(b, block_sizes[b as usize])).collect();
        let info_size = info_binding.map_or(INFO_SIZE, |b| {
            super::expression_blocks::block_size(program, b, INFO_SIZE)
        });
        entries.extend(info_binding.map(|b| block(b, info_size)));
        entries.extend(faces_binding.map(|binding| {
            entry(
                binding,
                wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
            )
        }));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Resource pack clouds"),
            entries: &entries,
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Resource pack clouds"),
            bind_group_layouts: &[Some(&layout)],
            ..Default::default()
        });
        let pipeline = |label, cull_mode| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &vertex,
                    entry_point: Some("main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState {
                    cull_mode,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Depth32Float,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &fragment,
                    entry_point: Some("main"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        Self {
            fancy: pipeline("Resource pack clouds", Some(wgpu::Face::Back)),
            flat: pipeline("Resource pack flat clouds", None),
            layout,
            faces_binding,
            info_binding,
            block_sizes,
            info_size,
        }
    }

    /// The group: the vanilla blocks and `CloudInfo` from `uniform`, and the faces when the
    /// shader reads them.
    fn bind(
        &self,
        device: &wgpu::Device,
        uniform: &wgpu::Buffer,
        faces: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        let range = |binding: u32, offset: u64, size: u64| wgpu::BindGroupEntry {
            binding,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: uniform,
                offset,
                size: wgpu::BufferSize::new(size),
            }),
        };
        let mut entries: Vec<wgpu::BindGroupEntry> = (0..4)
            .map(|i| range(i as u32, BLOCK_OFFSETS[i], self.block_sizes[i]))
            .collect();
        entries.extend(
            self.info_binding
                .map(|b| range(b, INFO_OFFSET, self.info_size)),
        );
        entries.extend(self.faces_binding.map(|binding| wgpu::BindGroupEntry {
            binding,
            resource: faces.as_entire_binding(),
        }));
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Resource pack clouds"),
            layout: &self.layout,
            entries: &entries,
        })
    }
}

impl CoreClouds {
    /// `program`'s pipelines drawing into the world's `format`. Any backend refusal fails the
    /// load. A shader that doesn't read `CloudFaces` is drawn too, as many quads as the faces.
    pub(super) fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        program: &Translated,
    ) -> Result<Self, String> {
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Resource pack clouds"),
            size: INFO_OFFSET + 256,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let faces = faces_buffer(device, FIRST_CAPACITY);
        // Checked when the packs loaded (`check`): what still fails here is the device's own
        // refusal, which reaches the pack reload through build_renderer.
        let (draw, group) = crate::core_shader::scoped(device, CLASSIC_PIPELINE, || {
            let draw = Draw::new(device, program, format);
            let group = draw.bind(device, &uniform, &faces);
            (draw, group)
        })?;
        Ok(Self {
            draw,
            group,
            uniform,
            faces,
            capacity: FIRST_CAPACITY,
            quads: 0,
            key: None,
        })
    }

    /// The frame's blocks (`vanilla`, as `core_lines::uniforms` makes them, then `CloudInfo`)
    /// and the clouds' faces (`clouds::pack`), uploaded: the faces built and uploaded only when
    /// `CloudRenderer.prepare` would build them again. The quads to draw; or why the faces
    /// don't fit the device, which leaves the frame's clouds to the native mesh.
    pub(super) fn prepare(
        &mut self,
        device: &wgpu::Device,
        uploads: &mut super::upload::Uploads,
        encoder: &mut wgpu::CommandEncoder,
        vanilla: &[u8; INFO_OFFSET as usize],
        input: &crate::clouds::Input<'_>,
    ) -> Result<u32, TooManyFaces> {
        let key = crate::clouds::pack::faces_key(input);
        if self.key.as_ref() != Some(&key) {
            let faces = crate::clouds::pack::faces(input);
            let ints = faces.len() as u64;
            // When the shader doesn't read them, the faces stay on the CPU, counted.
            let reads_faces = self.draw.faces_binding.is_some();
            if reads_faces && ints > self.capacity {
                // The faces' own bytes against what the device binds; the buffer grows to the
                // next power of two within that.
                let limit = device.limits().max_storage_buffer_binding_size;
                if ints * 4 > limit {
                    // The faces kept are still the last key's: the next frame tries again.
                    return Err(TooManyFaces {
                        bytes: ints * 4,
                        limit,
                    });
                }
                let capacity = ints.next_power_of_two().min(limit / 4);
                self.capacity = capacity;
                self.faces = faces_buffer(device, capacity);
                self.group = self.draw.bind(device, &self.uniform, &self.faces);
            }
            if reads_faces && !faces.is_empty() {
                uploads.buffer(encoder, &self.faces, 0, bytemuck::cast_slice(&faces));
            }
            self.quads = (faces.len() / 3) as u32;
            self.key = Some(key);
        }
        let mut data = [0u8; UNIFORM_BYTES];
        data[..INFO_OFFSET as usize].copy_from_slice(vanilla);
        data[INFO_OFFSET as usize..].copy_from_slice(&crate::clouds::pack::info(input));
        uploads.buffer(encoder, &self.uniform, 0, &data);
        Ok(self.quads)
    }

    /// The faces prepared, from `indices` (the renderer's quad indices, which hold them), with
    /// or without back-face culling for `fancy` clouds and fast ones, into the world pass or
    /// the clouds' own (`Oit::clouds_pass`). The caller sets its own pipeline and group 0 again
    /// after.
    pub(super) fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        fancy: bool,
        indices: &wgpu::Buffer,
    ) {
        if self.quads == 0 {
            return;
        }
        let draw = &self.draw;
        pass.set_pipeline(if fancy { &draw.fancy } else { &draw.flat });
        pass.set_bind_group(0, &self.group, &[]);
        pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..self.quads * 6, 0, 0..1);
    }
}

fn faces_buffer(device: &wgpu::Device, ints: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Resource pack cloud faces"),
        size: ints * 4,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// Whether a pack's clouds draw this frame in place of the native mesh, Improved Transparency or
/// not: a pack has the shader, the clouds are on, and nothing else draws them its own way (a
/// shader pack, a native mod's clouds, the title screen), nor needs the native mesh (HDR's
/// cloud marks follow it).
#[derive(Clone, Copy, Debug)]
pub(crate) struct CloudsFrame {
    pub pack_shader: bool,
    pub clouds: bool,
    pub shader_pack: bool,
    pub title: bool,
    pub cloud_marks: bool,
}

impl CloudsFrame {
    pub(crate) fn pack_draws(self) -> bool {
        self.pack_shader && self.clouds && !self.shader_pack && !self.title && !self.cloud_marks
    }
}

/// Whether the native mesh is prepared this frame (`draw_frame`): the clouds are the game's own,
/// and no pack's faces were prepared in its place.
pub(crate) fn native_mesh(pack_quads: Option<u32>) -> bool {
    pack_quads.is_none()
}

/// What draws a frame's clouds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CloudsDrawn {
    /// A pack's `core/clouds`.
    Pack,
    /// The native mesh, emitted on the GPU.
    NativeGpu,
    /// The native mesh, built on the CPU.
    NativeMesh,
}

/// What draws the frame's clouds, once, in the classic world pass or under Improved Transparency
/// in their own: a pack's faces, else the native mesh; none when neither has any, or where a
/// shader pack draws them its own way.
pub(crate) fn clouds_drawn(
    pack_quads: Option<u32>,
    gpu_active: bool,
    mesh_quads: u32,
    shader_pack_draws: bool,
) -> Option<CloudsDrawn> {
    if shader_pack_draws {
        None
    } else if pack_quads.is_some_and(|quads| quads > 0) {
        Some(CloudsDrawn::Pack)
    } else if gpu_active {
        Some(CloudsDrawn::NativeGpu)
    } else {
        (mesh_quads > 0).then_some(CloudsDrawn::NativeMesh)
    }
}

/// The clouds on the renderer: a pack's `core/clouds`, or the native mesh, and a pack's
/// `core/blit_clouds`, or the native one.
impl super::Renderer {
    /// The resource packs' cloud shaders (`HudAtlas::clouds_shader`), or the native ones. As
    /// `set_lines_shader`: a pack's GLSL writes vanilla's gamma, so a frame of linear light keeps
    /// the native clouds.
    pub fn set_clouds_shader(
        &mut self,
        programs: Option<&crate::clouds::pack::Programs>,
    ) -> Result<(), String> {
        (self.core_clouds, self.core_clouds_blit) = programs
            .map(|p| clouds_for_frame(&self.device, self.output.frame, p))
            .transpose()?
            .unwrap_or_default();
        Ok(())
    }

    /// The frame's clouds into `pass`, `fancy` or fast. Sets its own pipeline and groups.
    pub(super) fn draw_clouds(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        drawn: CloudsDrawn,
        fancy: bool,
    ) {
        match drawn {
            CloudsDrawn::Pack => {
                let core = self.core_clouds.as_ref().expect("the pack's clouds");
                core.draw(pass, fancy, &self.indices);
            }
            CloudsDrawn::NativeGpu => {
                let gpu = self.gpu_clouds.as_ref().expect("the GPU's clouds");
                gpu.draw_classic(pass, &self.entity_group);
            }
            CloudsDrawn::NativeMesh => {
                pass.set_pipeline(&self.cloud_pipeline);
                pass.set_bind_group(0, &self.entity_group, &[]);
                pass.set_bind_group(1, &self.cloud_group, &[]);
                pass.set_index_buffer(self.indices.slice(..), wgpu::IndexFormat::Uint32);
                pass.set_vertex_buffer(0, self.cloud_buffer.slice(..));
                for range in &self.cloud_ranges {
                    pass.draw_indexed(range.clone(), 0, 0..1);
                }
            }
        }
    }
}

/// Link every required pipeline before deciding whether this frame draws the pack's clouds. Of a
/// program past the device's limits (`sunrise_glsl::PastDeviceLimit`) the native one draws.
fn clouds_for_frame(
    device: &wgpu::Device,
    frame: super::FrameConfiguration,
    programs: &crate::clouds::pack::Programs,
) -> Result<(Option<CoreClouds>, Option<blit::CoreBlit>), String> {
    let fits = |program: &Translated| {
        let targets = [frame.format];
        crate::core_shader::within_device_limits(device, program, CLASSIC_PIPELINE, &targets)
    };
    let clouds = (programs.clouds.as_ref())
        .filter(|program| fits(program))
        .map(|program| CoreClouds::new(device, frame.format, program))
        .transpose()?;
    let blit = (programs.blit.as_deref())
        .filter(|stages| super::oit::supported(device) && blit::fits(device, stages))
        .map(|stages| blit::CoreBlit::new(device, stages))
        .transpose()?;
    if frame.linear_light {
        return Ok((None, None));
    }
    Ok((clouds, blit))
}

#[cfg(test)]
#[path = "core_clouds_tests.rs"]
mod tests;
