//! A resource pack's `core/blit_clouds` (26.4's `blit_clouds` pipeline, with
//! `core/screentriangle`): the clouds' colour and depth target fed to each Improved Transparency
//! stage by the pack's GLSL, compiled once a stage with that stage's defines. Without one the
//! native blit does it (`gfx/oit/blit_clouds.rs`).

use super::{OIT_STAGES, STAGE_SAMPLERS};
use crate::gfx::expression_blocks;
use crate::gfx::oit::{self, CloudSamples, Stage, blit_clouds::CloudsViews};
use sunrise_glsl::Translated;

/// `core/screentriangle`'s glue: its flip keeps `texCoord` on the pixel `gl_FragCoord` names.
pub(crate) use crate::gfx::core_lightmap::GLUE;

/// The clouds' colour and depth, which every stage's pass gives.
pub(crate) const SAMPLERS: [&str; 2] = ["InSampler", "InDepthSampler"];

/// Vanilla's blocks the pipeline gives (`Globals`, `Projection`), by their binding.
const BLOCKS: usize = 2;

/// Why a translated program can't make its pipeline, as `super::check`: it reads one of the
/// blocks the blit's layout doesn't have.
pub(crate) fn check(program: &Translated) -> Result<(), sunrise_glsl::Error> {
    super::check(program)?;
    for (name, binding) in &crate::core_shader::BLOCKS[BLOCKS..] {
        if !program.stages_reading(*binding).is_empty() {
            return Err(program
                .declared_at(*binding)
                .error(format!("{name} is not a block of this pipeline")));
        }
    }
    Ok(())
}

/// Whether the device takes every stage's program; one past its limits is said in the log.
pub(super) fn fits(device: &wgpu::Device, programs: &[Translated; 3]) -> bool {
    Stage::ALL.into_iter().all(|stage| {
        let targets: Vec<wgpu::TextureFormat> = (oit::stage_targets(stage).iter().flatten())
            .map(|target| target.format)
            .collect();
        let i = stage as usize;
        let pipeline = OIT_STAGES[i].pipeline;
        crate::core_shader::within_device_limits(device, &programs[i], pipeline, &targets)
    })
}

/// One stage's pipeline and where its group binds what.
struct BlitStage {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    /// The vanilla blocks it reads (`expression_blocks::vanilla_blocks`).
    blocks: Vec<(u32, u64, u64, wgpu::ShaderStages)>,
    /// The samplers it reads: the texture's binding (the sampler object's the next) and its
    /// place among [`SAMPLERS`], then [`STAGE_SAMPLERS`].
    samplers: Vec<(u32, usize)>,
}

/// The stages' pipelines, their uniform buffer and their groups.
pub(crate) struct CoreBlit {
    stages: [BlitStage; 3],
    uniform: wgpu::Buffer,
    /// `getClampToEdge(FilterMode.NEAREST)`.
    sampler: wgpu::Sampler,
    /// The groups, for the targets of the generation they were made for.
    groups: Option<(u64, [wgpu::BindGroup; 3])>,
}

impl BlitStage {
    fn new(device: &wgpu::Device, program: &Translated, stage: Stage) -> Self {
        let label = "Resource pack cloud blit";
        let given = OIT_STAGES[stage as usize].samplers;
        let blocks = expression_blocks::vanilla_blocks(program);
        let reading =
            |binding| program.stages_reading(binding) | program.stages_reading(binding + 1);
        let samplers: Vec<(u32, usize)> = (SAMPLERS.iter().chain(&STAGE_SAMPLERS).enumerate())
            .filter(|(_, name)| SAMPLERS.contains(name) || given.contains(name))
            .filter_map(|(i, name)| {
                let at = program.other.iter().position(|n| n == name)?;
                Some((program.other_binding(at), i))
            })
            .filter(|&(binding, _)| !reading(binding).is_empty())
            .collect();
        let mut entries: Vec<wgpu::BindGroupLayoutEntry> = (blocks.iter())
            .map(|&(binding, _, size, stages)| {
                expression_blocks::block_entry(binding, size, stages)
            })
            .collect();
        for &(binding, _) in &samplers {
            entries.extend(oit::sample_layout(binding, reading(binding)));
        }
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some(label),
            entries: &entries,
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(label),
            bind_group_layouts: &[Some(&layout)],
            ..Default::default()
        });
        let module = |module: &naga::Module| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Naga(std::borrow::Cow::Owned(module.clone())),
            })
        };
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module(&program.vertex),
                entry_point: Some("main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: Some(oit::blit_clouds::depth_state()),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module(&program.fragment),
                entry_point: Some("main"),
                compilation_options: Default::default(),
                targets: &oit::stage_targets(stage),
            }),
            multiview_mask: None,
            cache: None,
        });
        Self {
            pipeline,
            layout,
            blocks,
            samplers,
        }
    }
}

impl CoreBlit {
    /// `programs`' pipelines; a backend refusal fails the load, named by its pipeline.
    pub(crate) fn new(device: &wgpu::Device, programs: &[Translated; 3]) -> Result<Self, String> {
        let stage = |stage: Stage| {
            let i = stage as usize;
            crate::core_shader::scoped(device, OIT_STAGES[i].pipeline, || {
                BlitStage::new(device, &programs[i], stage)
            })
        };
        Ok(Self {
            stages: [
                stage(Stage::DepthBounds)?,
                stage(Stage::Transmittance)?,
                stage(Stage::Accumulate)?,
            ],
            uniform: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Resource pack cloud blit"),
                size: 1024,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("Resource pack cloud blit"),
                ..Default::default()
            }),
            groups: None,
        })
    }

    /// The frame's vanilla blocks (`core_lines::uniforms`), uploaded.
    pub(crate) fn prepare(
        &self,
        uploads: &mut crate::gfx::upload::Uploads,
        encoder: &mut wgpu::CommandEncoder,
        vanilla: &[u8; 1024],
    ) {
        uploads.buffer(encoder, &self.uniform, 0, vanilla);
    }

    /// The stages' groups for the clouds' target and `samples`', made again only when those
    /// targets were.
    pub(crate) fn bind(
        &mut self,
        device: &wgpu::Device,
        clouds: CloudsViews<'_>,
        samples: &CloudSamples<'_>,
    ) {
        if (self.groups.as_ref()).is_some_and(|(made, _)| *made == samples.generation) {
            return;
        }
        let [bounds, first, second] = samples.views;
        let views = [clouds.color, clouds.depth, bounds, first, second];
        let groups = self.stages.each_ref().map(|stage| {
            let mut entries: Vec<wgpu::BindGroupEntry> = (stage.blocks.iter())
                .map(|&(binding, offset, size, _)| wgpu::BindGroupEntry {
                    binding,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &self.uniform,
                        offset,
                        size: wgpu::BufferSize::new(size),
                    }),
                })
                .collect();
            entries.extend(oit::sample_entries(&stage.samplers, &views, &self.sampler));
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Resource pack cloud blit"),
                layout: &stage.layout,
                entries: &entries,
            })
        });
        self.groups = Some((samples.generation, groups));
    }

    /// Feeds the clouds to `stage` in the pass begun for it ([`CoreBlit::bind`] first).
    pub(crate) fn draw(&self, pass: &mut wgpu::RenderPass<'_>, stage: Stage) {
        let (_, groups) = (self.groups.as_ref()).expect("the cloud blit's groups are bound");
        pass.set_pipeline(&self.stages[stage as usize].pipeline);
        pass.set_bind_group(0, &groups[stage as usize], &[]);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
#[path = "blit_tests.rs"]
mod tests;
