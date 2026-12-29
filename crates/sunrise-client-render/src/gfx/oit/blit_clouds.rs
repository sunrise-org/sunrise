//! The clouds under Improved Transparency, in vanilla 26.4's order: the clouds pass (`oit.rs`)
//! draws them once with the classic pipeline into a colour and depth target of their own, and
//! `LevelRenderer.blitClouds` feeds that target to each `OitStage` (`oit_blit_clouds.wgsl`, or a
//! pack's `core/blit_clouds`, `core_clouds::blit`).

#[cfg(test)]
use super::GROUP;
use super::{Depth, Stage, extent, stage_targets};

/// The clouds' target as `blitClouds` binds it: `InSampler`'s and `InDepthSampler`'s textures.
#[derive(Clone, Copy)]
pub(crate) struct CloudsViews<'a> {
    pub color: &'a wgpu::TextureView,
    pub depth: &'a wgpu::TextureView,
}

/// `LevelRenderer.targets.clouds`, the world's size, in the format the classic pipelines draw.
pub(super) struct CloudsTarget {
    color: wgpu::TextureView,
    depth: wgpu::TextureView,
    group: wgpu::BindGroup,
}

impl CloudsTarget {
    pub(super) fn views(&self) -> CloudsViews<'_> {
        CloudsViews {
            color: &self.color,
            depth: &self.depth,
        }
    }

    /// The pass the clouds draw in, colour and depth cleared to zero (the far plane).
    pub(super) fn begin<'e>(
        &self,
        encoder: &'e mut wgpu::CommandEncoder,
        timing: Option<&mut super::super::pack_timing::PassTiming>,
    ) -> wgpu::RenderPass<'e> {
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("OIT clouds"),
            timestamp_writes: timing.and_then(|t| t.writes("OIT clouds")),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.color,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            ..Default::default()
        })
    }
}

/// Native `core/blit_clouds` pipelines, one per OIT stage.
pub(super) struct BlitClouds {
    format: wgpu::TextureFormat,
    layout: wgpu::BindGroupLayout,
    stages: [wgpu::RenderPipeline; 3],
}

impl BlitClouds {
    /// `layouts` are the stages' groups at `GROUP` (`super::stage_layouts`), `format` the
    /// classic cloud pipelines' target.
    pub(super) fn new(
        device: &wgpu::Device,
        layouts: &[wgpu::BindGroupLayout; 4],
        format: wgpu::TextureFormat,
    ) -> Self {
        let label = "Improved transparency cloud blit";
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(label),
            source: wgpu::ShaderSource::Wgsl(
                (include_str!("../../oit.wgsl").to_owned()
                    + include_str!("../../oit_blit_clouds.wgsl"))
                .into(),
            ),
        });
        let texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some(label),
            entries: &[texture(0), texture(1)],
        });
        let stages = Stage::ALL.map(|stage| {
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(&layout), None, Some(&layouts[stage as usize])],
                ..Default::default()
            });
            let fragment = match stage {
                Stage::DepthBounds => "fs_oit_blit_clouds_bounds",
                Stage::Transmittance => "fs_oit_blit_clouds_transmittance",
                Stage::Accumulate => "fs_oit_blit_clouds_accumulate",
            };
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(fragment),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_oit_blit_clouds"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: Default::default(),
                depth_stencil: Some(depth_state()),
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fragment),
                    compilation_options: Default::default(),
                    targets: &stage_targets(stage),
                }),
                multiview_mask: None,
                cache: None,
            })
        });
        Self {
            format,
            layout,
            stages,
        }
    }

    /// The clouds' target at `size`.
    pub(super) fn target(&self, device: &wgpu::Device, size: [u32; 2]) -> CloudsTarget {
        let color = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("OIT clouds color"),
                size: extent(size),
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let depth = Depth::new(device, "OIT clouds depth", size).view;
        let group = self.group(device, &color, &depth);
        CloudsTarget {
            color,
            depth,
            group,
        }
    }

    fn group(
        &self,
        device: &wgpu::Device,
        color: &wgpu::TextureView,
        depth: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        let entry = |binding, view| wgpu::BindGroupEntry {
            binding,
            resource: wgpu::BindingResource::TextureView(view),
        };
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Improved transparency cloud blit"),
            layout: &self.layout,
            entries: &[entry(0, color), entry(1, depth)],
        })
    }

    /// Feeds `target` to `stage` in the pass begun for it, its group at `GROUP` already set.
    pub(super) fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        target: &CloudsTarget,
        stage: Stage,
    ) {
        self.draw_group(pass, &target.group, stage);
    }

    fn draw_group(&self, pass: &mut wgpu::RenderPass<'_>, group: &wgpu::BindGroup, stage: Stage) {
        pass.set_pipeline(&self.stages[stage as usize]);
        pass.set_bind_group(0, group, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// `OIT_*_SNIPPET`'s depth state: the blit's own depth tested against the world's, not written.
pub(crate) fn depth_state() -> wgpu::DepthStencilState {
    wgpu::DepthStencilState {
        format: wgpu::TextureFormat::Depth32Float,
        depth_write_enabled: Some(false),
        depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
        stencil: Default::default(),
        bias: Default::default(),
    }
}

/// The native blit alone, for the pixel test that draws it beside a pack's.
#[cfg(test)]
pub(crate) struct NativeBlit {
    blit: BlitClouds,
    layouts: [wgpu::BindGroupLayout; 4],
    uniform: wgpu::Buffer,
}

#[cfg(test)]
impl NativeBlit {
    /// `projection` is `ProjMat`'s `[2][2]` and `[3][2]` (`super::projection_terms`).
    pub(crate) fn new(device: &wgpu::Device, projection: [f32; 2]) -> Self {
        use wgpu::util::DeviceExt;
        let layouts = super::stage_layouts(device);
        Self {
            blit: BlitClouds::new(device, &layouts, wgpu::TextureFormat::Rgba8Unorm),
            layouts,
            uniform: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytemuck::cast_slice(&[projection, [0.0; 2]].concat()),
                usage: wgpu::BufferUsages::UNIFORM,
            }),
        }
    }

    /// Draws `stage` from `clouds`, sampling `samples` (the bounds, then the coefficients).
    pub(crate) fn draw(
        &self,
        device: &wgpu::Device,
        pass: &mut wgpu::RenderPass<'_>,
        clouds: CloudsViews<'_>,
        samples: [&wgpu::TextureView; 3],
        stage: Stage,
    ) {
        let bound = [0, 1, 3][stage as usize];
        let group = super::stage_group(
            device,
            &self.uniform,
            &self.layouts[stage as usize],
            &samples[..bound],
        );
        pass.set_bind_group(GROUP, &group, &[]);
        let group = self.blit.group(device, clouds.color, clouds.depth);
        self.blit.draw_group(pass, &group, stage);
    }
}
