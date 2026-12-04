use std::borrow::Cow;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Reserved attachment map key for the optional Depth32Float readback buffer.
pub const DEPTH_ATTACHMENT_KEY: u32 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageBindingFormat {
    R32Uint,
    R32Sint,
}

impl ImageBindingFormat {
    fn to_wgpu(self) -> wgpu::TextureFormat {
        match self {
            Self::R32Uint => wgpu::TextureFormat::R32Uint,
            Self::R32Sint => wgpu::TextureFormat::R32Sint,
        }
    }
}

#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampledTexFormat {
    Rgba32Float,
    Rgba32Uint,
    Rgba32Sint,
}

impl SampledTexFormat {
    fn to_wgpu(self) -> wgpu::TextureFormat {
        match self {
            Self::Rgba32Float => wgpu::TextureFormat::Rgba32Float,
            Self::Rgba32Uint => wgpu::TextureFormat::Rgba32Uint,
            Self::Rgba32Sint => wgpu::TextureFormat::Rgba32Sint,
        }
    }

    fn sample_type(self) -> wgpu::TextureSampleType {
        match self {
            Self::Rgba32Float => wgpu::TextureSampleType::Float { filterable: false },
            Self::Rgba32Uint => wgpu::TextureSampleType::Uint,
            Self::Rgba32Sint => wgpu::TextureSampleType::Sint,
        }
    }

    pub fn bytes_per_texel(self) -> u32 {
        16
    }
}

#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorAttachmentFormat {
    Rgba32Float,
    Rgba32Uint,
    Rgba32Sint,
}

impl ColorAttachmentFormat {
    fn to_wgpu(self) -> wgpu::TextureFormat {
        match self {
            Self::Rgba32Float => wgpu::TextureFormat::Rgba32Float,
            Self::Rgba32Uint => wgpu::TextureFormat::Rgba32Uint,
            Self::Rgba32Sint => wgpu::TextureFormat::Rgba32Sint,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ColorAttachmentSpec {
    pub format: ColorAttachmentFormat,
    pub clear: [f64; 4],
}

#[derive(Clone, Debug)]
pub struct DepthAttachmentSpec {
    pub clear: f32,
    pub compare: wgpu::CompareFunction,
    pub write_enabled: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct DrawCall {
    pub vertices: u32,
    pub instances: u32,
    pub first_vertex: u32,
    pub first_instance: u32,
}

#[derive(Clone, Debug)]
pub struct RenderSpec {
    pub width: u32,
    pub height: u32,
    pub bindings: Vec<BindingSpec>,
    pub color_attachments: Vec<ColorAttachmentSpec>,
    pub depth_attachment: Option<DepthAttachmentSpec>,
    pub draws: Vec<DrawCall>,
}

#[derive(Clone, Debug)]
pub enum BindingKind {
    UniformRead(Vec<u8>),
    StorageRead(Vec<u8>),
    StorageReadWrite {
        initial: Vec<u8>,
    },
    StorageTexture2D {
        format: ImageBindingFormat,
        width: u32,
        height: u32,
        initial_words: Vec<u32>,
    },
    SampledTexture2D {
        format: SampledTexFormat,
        width: u32,
        height: u32,
        mip_levels: Vec<Vec<u8>>,
    },
    SampledTexture2DArray {
        format: SampledTexFormat,
        width: u32,
        height: u32,
        layers: u32,
        mip_levels: Vec<Vec<u8>>,
    },
    SampledTexture3D {
        format: SampledTexFormat,
        width: u32,
        height: u32,
        depth: u32,
        mip_levels: Vec<Vec<u8>>,
    },
    SamplerNearest {
        address_mode: wgpu::AddressMode,
    },
}

#[derive(Clone, Debug)]
pub struct BindingSpec {
    pub binding: u32,
    pub kind: BindingKind,
}

pub struct RunResult {
    pub buffers: BTreeMap<u32, Vec<u8>>,
    pub exec_time: Duration,
}

pub struct GpuContext {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pub adapter_info: wgpu::AdapterInfo,
    adapter: wgpu::Adapter,
}

fn is_lavapipe(info: &wgpu::AdapterInfo) -> bool {
    let name = info.name.to_ascii_lowercase();
    let driver = info.driver.to_ascii_lowercase();
    info.backend == wgpu::Backend::Vulkan
        && info.device_type == wgpu::DeviceType::Cpu
        && (name.contains("llvmpipe")
            || driver.contains("llvmpipe")
            || name.contains("lavapipe")
            || driver.contains("lavapipe"))
}

fn create_spirv_module(
    device: &wgpu::Device,
    label: &str,
    words: &[u32],
    local_size: [u32; 3],
) -> wgpu::ShaderModule {
    // Only unsafe in this target: both SPIR-V streams are validated by spirv-val before passthrough.
    let entry_points = [wgpu::PassthroughShaderEntryPoint {
        name: Cow::Borrowed("main"),
        workgroup_size: (local_size[0], local_size[1], local_size[2]),
    }];
    unsafe {
        device.create_shader_module_passthrough(wgpu::ShaderModuleDescriptorPassthrough {
            label: Some(label),
            entry_points: Cow::Borrowed(&entry_points),
            spirv: Some(Cow::Borrowed(words)),
            ..Default::default()
        })
    }
}

pub fn median_duration(samples: &mut [Duration]) -> Duration {
    assert!(!samples.is_empty());
    samples.sort_unstable();
    let mid = samples.len() / 2;
    if samples.len().is_multiple_of(2) {
        (samples[mid - 1] + samples[mid]) / 2
    } else {
        samples[mid]
    }
}

enum OwnedResource {
    Buffer {
        buf: wgpu::Buffer,
        readback: Option<(wgpu::Buffer, usize)>,
        reset_bytes: Option<Vec<u8>>,
    },
    StorageTex {
        tex: wgpu::Texture,
        view: wgpu::TextureView,
        width: u32,
        height: u32,
        reset_bytes: Vec<u8>,
    },
    SampledTex {
        _tex: wgpu::Texture,
        view: wgpu::TextureView,
    },
    Sampler {
        sampler: wgpu::Sampler,
    },
}

fn check_limit<T: PartialOrd + std::fmt::Display>(
    name: &str,
    requested: T,
    limit: T,
) -> Result<(), String> {
    if requested > limit {
        Err(format!(
            "{name} requires {requested}, adapter limit is {limit}"
        ))
    } else {
        Ok(())
    }
}

impl GpuContext {
    pub fn new() -> Self {
        let requested = match std::env::var("SUNRISE_GLSL_EXEC_ADAPTER") {
            Ok(name) => name,
            Err(std::env::VarError::NotPresent) => "lavapipe".to_owned(),
            Err(err) => panic!("invalid SUNRISE_GLSL_EXEC_ADAPTER: {err}"),
        };
        assert!(
            matches!(requested.as_str(), "lavapipe" | "nvidia" | "radv"),
            "invalid SUNRISE_GLSL_EXEC_ADAPTER {requested:?}; expected lavapipe, nvidia, or radv"
        );
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::VULKAN;
        let instance = wgpu::Instance::new(desc);
        let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
        let adapter = adapters
            .iter()
            .find(|adapter| {
                let info = adapter.get_info();
                match requested.as_str() {
                    "lavapipe" => is_lavapipe(&info),
                    "nvidia" => info.vendor == 0x10de,
                    "radv" => info.vendor == 0x1002 && info.driver.eq_ignore_ascii_case("radv"),
                    _ => unreachable!(),
                }
            })
            .unwrap_or_else(|| {
                let found: Vec<_> = adapters.iter().map(wgpu::Adapter::get_info).collect();
                panic!("requested Vulkan adapter {requested:?} not found; discovered adapters: {found:?}");
            })
            .clone();

        let adapter_info = adapter.get_info();
        let required_features = adapter.features()
            & (wgpu::Features::PASSTHROUGH_SHADERS
                | wgpu::Features::TEXTURE_ATOMIC
                | wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES
                | wgpu::Features::SHADER_F64);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("glsl-exec"),
            required_features,
            required_limits: adapter.limits(),
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        }))
        .unwrap_or_else(|err| panic!("failed to request device for {requested}: {err}"));

        Self {
            device,
            queue,
            adapter_info,
            adapter,
        }
    }

    pub fn check_compute(
        &self,
        bindings: &[BindingSpec],
        workgroups: [u32; 3],
        local_size: [u32; 3],
        texture_atomic: bool,
        f64: bool,
    ) -> Result<(), String> {
        let mut required = wgpu::Features::PASSTHROUGH_SHADERS;
        if texture_atomic {
            required |= wgpu::Features::TEXTURE_ATOMIC
                | wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES;
        }
        if f64 {
            required |= wgpu::Features::SHADER_F64;
        }
        self.check_features(required)?;
        let limits = self.device.limits();
        for ((size, max_size), axis) in local_size
            .into_iter()
            .zip([
                limits.max_compute_workgroup_size_x,
                limits.max_compute_workgroup_size_y,
                limits.max_compute_workgroup_size_z,
            ])
            .zip(["x", "y", "z"])
        {
            check_limit(&format!("local size {axis}"), size, max_size)?;
        }
        check_limit(
            "invocations per workgroup",
            local_size.into_iter().product::<u32>(),
            limits.max_compute_invocations_per_workgroup,
        )?;
        check_limit(
            "workgroups per dimension",
            workgroups.into_iter().max().unwrap(),
            limits.max_compute_workgroups_per_dimension,
        )?;
        self.check_bindings(bindings)
    }

    pub fn check_render(&self, spec: &RenderSpec) -> Result<(), String> {
        self.check_features(wgpu::Features::PASSTHROUGH_SHADERS)?;
        self.check_bindings(&spec.bindings)?;
        let limits = self.device.limits();
        check_limit(
            "color attachments",
            spec.color_attachments.len() as u32,
            limits.max_color_attachments,
        )?;
        check_limit(
            "color attachment bytes per sample",
            spec.color_attachments.len() as u32 * 16,
            limits.max_color_attachment_bytes_per_sample,
        )?;
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;
        for attachment in &spec.color_attachments {
            self.check_texture(
                attachment.format.to_wgpu(),
                usage,
                spec.width,
                spec.height,
                1,
            )?;
        }
        if spec.depth_attachment.is_some() {
            self.check_texture(
                wgpu::TextureFormat::Depth32Float,
                usage,
                spec.width,
                spec.height,
                1,
            )?;
        }
        Ok(())
    }

    fn check_features(&self, required: wgpu::Features) -> Result<(), String> {
        let missing = required - self.device.features();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(format!("missing adapter features: {missing:?}"))
        }
    }

    fn check_texture(
        &self,
        format: wgpu::TextureFormat,
        usage: wgpu::TextureUsages,
        width: u32,
        height: u32,
        layers: u32,
    ) -> Result<(), String> {
        let limits = self.device.limits();
        check_limit(
            "2D texture dimension",
            width.max(height),
            limits.max_texture_dimension_2d,
        )?;
        check_limit(
            "texture array layers",
            layers,
            limits.max_texture_array_layers,
        )?;
        self.check_texture_usage(format, usage)
    }

    fn check_texture_usage(
        &self,
        format: wgpu::TextureFormat,
        usage: wgpu::TextureUsages,
    ) -> Result<(), String> {
        let available = self.adapter.get_texture_format_features(format);
        let missing = usage - available.allowed_usages;
        if missing.is_empty() {
            Ok(())
        } else {
            Err(format!("{format:?} lacks texture usages {missing:?}"))
        }
    }

    fn check_bindings(&self, bindings: &[BindingSpec]) -> Result<(), String> {
        use wgpu::TextureUsages as Usage;

        let limits = self.device.limits();
        let mut uniforms = 0;
        let mut storage = 0;
        let mut sampled = 0;
        let mut images = 0;
        let mut samplers = 0;
        for binding in bindings {
            if binding.binding >= limits.max_bindings_per_bind_group {
                return Err(format!(
                    "binding index {} must be below adapter limit {}",
                    binding.binding, limits.max_bindings_per_bind_group
                ));
            }
            match &binding.kind {
                BindingKind::UniformRead(data) => {
                    uniforms += 1;
                    check_limit(
                        "uniform buffer size",
                        padded_size(data.len()),
                        limits.max_uniform_buffer_binding_size,
                    )?;
                    check_limit(
                        "buffer size",
                        padded_size(data.len()),
                        limits.max_buffer_size,
                    )?;
                }
                BindingKind::StorageRead(data)
                | BindingKind::StorageReadWrite { initial: data } => {
                    storage += 1;
                    check_limit(
                        "storage buffer size",
                        padded_size(data.len()),
                        limits.max_storage_buffer_binding_size,
                    )?;
                    check_limit(
                        "buffer size",
                        padded_size(data.len()),
                        limits.max_buffer_size,
                    )?;
                }
                BindingKind::StorageTexture2D {
                    format,
                    width,
                    height,
                    ..
                } => {
                    images += 1;
                    self.check_texture(
                        format.to_wgpu(),
                        Usage::STORAGE_BINDING | Usage::COPY_DST | Usage::COPY_SRC,
                        *width,
                        *height,
                        1,
                    )?;
                    let available = self.adapter.get_texture_format_features(format.to_wgpu());
                    if !available
                        .flags
                        .contains(wgpu::TextureFormatFeatureFlags::STORAGE_ATOMIC)
                    {
                        return Err(format!("{format:?} lacks storage image atomics"));
                    }
                }
                BindingKind::SampledTexture2D {
                    format,
                    width,
                    height,
                    ..
                } => {
                    sampled += 1;
                    self.check_texture(
                        format.to_wgpu(),
                        Usage::TEXTURE_BINDING | Usage::COPY_DST,
                        *width,
                        *height,
                        1,
                    )?;
                }
                BindingKind::SampledTexture2DArray {
                    format,
                    width,
                    height,
                    layers,
                    ..
                } => {
                    sampled += 1;
                    self.check_texture(
                        format.to_wgpu(),
                        Usage::TEXTURE_BINDING | Usage::COPY_DST,
                        *width,
                        *height,
                        *layers,
                    )?;
                }
                BindingKind::SampledTexture3D {
                    format,
                    width,
                    height,
                    depth,
                    ..
                } => {
                    sampled += 1;
                    check_limit(
                        "3D texture dimension",
                        (*width).max(*height).max(*depth),
                        limits.max_texture_dimension_3d,
                    )?;
                    self.check_texture_usage(
                        format.to_wgpu(),
                        Usage::TEXTURE_BINDING | Usage::COPY_DST,
                    )?;
                }
                BindingKind::SamplerNearest { .. } => samplers += 1,
            }
        }
        check_limit(
            "uniform buffers per stage",
            uniforms,
            limits.max_uniform_buffers_per_shader_stage,
        )?;
        check_limit(
            "storage buffers per stage",
            storage,
            limits.max_storage_buffers_per_shader_stage,
        )?;
        check_limit(
            "sampled textures per stage",
            sampled,
            limits.max_sampled_textures_per_shader_stage,
        )?;
        check_limit(
            "storage textures per stage",
            images,
            limits.max_storage_textures_per_shader_stage,
        )?;
        check_limit(
            "samplers per stage",
            samplers,
            limits.max_samplers_per_shader_stage,
        )
    }

    fn build_bind_group(
        &self,
        label: &str,
        bindings: &[BindingSpec],
        visibility: wgpu::ShaderStages,
    ) -> (
        wgpu::BindGroupLayout,
        wgpu::BindGroup,
        Vec<(u32, OwnedResource)>,
    ) {
        let mut layout_entries = Vec::with_capacity(bindings.len());
        for spec in bindings {
            let ty = match &spec.kind {
                BindingKind::UniformRead(_) => wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                BindingKind::StorageRead(_) => wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                BindingKind::StorageReadWrite { .. } => wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: false },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                BindingKind::StorageTexture2D { format, .. } => wgpu::BindingType::StorageTexture {
                    access: wgpu::StorageTextureAccess::Atomic,
                    format: format.to_wgpu(),
                    view_dimension: wgpu::TextureViewDimension::D2,
                },
                BindingKind::SampledTexture2D { format, .. } => wgpu::BindingType::Texture {
                    sample_type: format.sample_type(),
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                BindingKind::SampledTexture2DArray { format, .. } => wgpu::BindingType::Texture {
                    sample_type: format.sample_type(),
                    view_dimension: wgpu::TextureViewDimension::D2Array,
                    multisampled: false,
                },
                BindingKind::SampledTexture3D { format, .. } => wgpu::BindingType::Texture {
                    sample_type: format.sample_type(),
                    view_dimension: wgpu::TextureViewDimension::D3,
                    multisampled: false,
                },
                BindingKind::SamplerNearest { .. } => {
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::NonFiltering)
                }
            };
            layout_entries.push(wgpu::BindGroupLayoutEntry {
                binding: spec.binding,
                visibility,
                ty,
                count: None,
            });
        }

        let bgl = self
            .device
            .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(label),
                entries: &layout_entries,
            });

        let mut resources: Vec<(u32, OwnedResource)> = Vec::with_capacity(bindings.len());
        for spec in bindings {
            match &spec.kind {
                BindingKind::UniformRead(bytes) => {
                    let size = padded_size(bytes.len());
                    let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some(label),
                        size,
                        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    });
                    if !bytes.is_empty() {
                        self.queue.write_buffer(&buf, 0, &pad_bytes(bytes, size));
                    }
                    resources.push((
                        spec.binding,
                        OwnedResource::Buffer {
                            buf,
                            readback: None,
                            reset_bytes: None,
                        },
                    ));
                }
                BindingKind::StorageRead(bytes) => {
                    let size = padded_size(bytes.len());
                    let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some(label),
                        size,
                        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    });
                    if !bytes.is_empty() {
                        self.queue.write_buffer(&buf, 0, &pad_bytes(bytes, size));
                    }
                    resources.push((
                        spec.binding,
                        OwnedResource::Buffer {
                            buf,
                            readback: None,
                            reset_bytes: None,
                        },
                    ));
                }
                BindingKind::StorageReadWrite { initial } => {
                    let size = padded_size(initial.len());
                    let padded = pad_bytes(initial, size);
                    let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some(label),
                        size,
                        usage: wgpu::BufferUsages::STORAGE
                            | wgpu::BufferUsages::COPY_DST
                            | wgpu::BufferUsages::COPY_SRC,
                        mapped_at_creation: false,
                    });
                    if !initial.is_empty() {
                        self.queue.write_buffer(&buf, 0, &padded);
                    }
                    let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some(label),
                        size,
                        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    });
                    resources.push((
                        spec.binding,
                        OwnedResource::Buffer {
                            buf,
                            readback: Some((staging, initial.len())),
                            reset_bytes: (!initial.is_empty()).then_some(padded),
                        },
                    ));
                }
                BindingKind::StorageTexture2D {
                    format,
                    width,
                    height,
                    initial_words,
                } => {
                    let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                        label: Some(label),
                        size: wgpu::Extent3d {
                            width: *width,
                            height: *height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: format.to_wgpu(),
                        usage: wgpu::TextureUsages::STORAGE_BINDING
                            | wgpu::TextureUsages::COPY_DST
                            | wgpu::TextureUsages::COPY_SRC,
                        view_formats: &[],
                    });
                    let mut raw = Vec::with_capacity(initial_words.len() * 4);
                    for &w in initial_words {
                        raw.extend_from_slice(&w.to_le_bytes());
                    }
                    self.upload_tex_2d(&tex, 0, *width, *height, 1, 4, &raw);
                    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
                    resources.push((
                        spec.binding,
                        OwnedResource::StorageTex {
                            tex,
                            view,
                            width: *width,
                            height: *height,
                            reset_bytes: raw,
                        },
                    ));
                }
                BindingKind::SampledTexture2D {
                    format,
                    width,
                    height,
                    mip_levels,
                } => {
                    let mip_count = mip_levels.len() as u32;
                    let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                        label: Some(label),
                        size: wgpu::Extent3d {
                            width: *width,
                            height: *height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: mip_count,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: format.to_wgpu(),
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    });
                    for (mip, data) in mip_levels.iter().enumerate() {
                        let mw = (*width >> mip).max(1);
                        let mh = (*height >> mip).max(1);
                        self.upload_tex_2d(
                            &tex,
                            mip as u32,
                            mw,
                            mh,
                            1,
                            format.bytes_per_texel(),
                            data,
                        );
                    }
                    let view = tex.create_view(&wgpu::TextureViewDescriptor {
                        dimension: Some(wgpu::TextureViewDimension::D2),
                        ..Default::default()
                    });
                    resources.push((spec.binding, OwnedResource::SampledTex { _tex: tex, view }));
                }
                BindingKind::SampledTexture2DArray {
                    format,
                    width,
                    height,
                    layers,
                    mip_levels,
                } => {
                    let mip_count = mip_levels.len() as u32;
                    let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                        label: Some(label),
                        size: wgpu::Extent3d {
                            width: *width,
                            height: *height,
                            depth_or_array_layers: *layers,
                        },
                        mip_level_count: mip_count,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: format.to_wgpu(),
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    });
                    for (mip, data) in mip_levels.iter().enumerate() {
                        let mw = (*width >> mip).max(1);
                        let mh = (*height >> mip).max(1);
                        self.upload_tex_2d(
                            &tex,
                            mip as u32,
                            mw,
                            mh,
                            *layers,
                            format.bytes_per_texel(),
                            data,
                        );
                    }
                    let view = tex.create_view(&wgpu::TextureViewDescriptor {
                        dimension: Some(wgpu::TextureViewDimension::D2Array),
                        ..Default::default()
                    });
                    resources.push((spec.binding, OwnedResource::SampledTex { _tex: tex, view }));
                }
                BindingKind::SampledTexture3D {
                    format,
                    width,
                    height,
                    depth,
                    mip_levels,
                } => {
                    let mip_count = mip_levels.len() as u32;
                    let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                        label: Some(label),
                        size: wgpu::Extent3d {
                            width: *width,
                            height: *height,
                            depth_or_array_layers: *depth,
                        },
                        mip_level_count: mip_count,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D3,
                        format: format.to_wgpu(),
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    });
                    for (mip, data) in mip_levels.iter().enumerate() {
                        let mw = (*width >> mip).max(1);
                        let mh = (*height >> mip).max(1);
                        let md = (*depth >> mip).max(1);
                        self.upload_tex_2d(
                            &tex,
                            mip as u32,
                            mw,
                            mh,
                            md,
                            format.bytes_per_texel(),
                            data,
                        );
                    }
                    let view = tex.create_view(&wgpu::TextureViewDescriptor {
                        dimension: Some(wgpu::TextureViewDimension::D3),
                        ..Default::default()
                    });
                    resources.push((spec.binding, OwnedResource::SampledTex { _tex: tex, view }));
                }
                BindingKind::SamplerNearest { address_mode } => {
                    let sampler = self.device.create_sampler(&wgpu::SamplerDescriptor {
                        label: Some(label),
                        address_mode_u: *address_mode,
                        address_mode_v: *address_mode,
                        address_mode_w: *address_mode,
                        mag_filter: wgpu::FilterMode::Nearest,
                        min_filter: wgpu::FilterMode::Nearest,
                        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
                        ..Default::default()
                    });
                    resources.push((spec.binding, OwnedResource::Sampler { sampler }));
                }
            }
        }

        let mut bg_entries = Vec::with_capacity(resources.len());
        for (binding, res) in &resources {
            let entry_res = match res {
                OwnedResource::Buffer { buf, .. } => buf.as_entire_binding(),
                OwnedResource::StorageTex { view, .. } | OwnedResource::SampledTex { view, .. } => {
                    wgpu::BindingResource::TextureView(view)
                }
                OwnedResource::Sampler { sampler } => wgpu::BindingResource::Sampler(sampler),
            };
            bg_entries.push(wgpu::BindGroupEntry {
                binding: *binding,
                resource: entry_res,
            });
        }
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &bgl,
            entries: &bg_entries,
        });
        (bgl, bind_group, resources)
    }

    #[allow(clippy::too_many_arguments)]
    fn upload_tex_2d(
        &self,
        tex: &wgpu::Texture,
        mip_level: u32,
        width: u32,
        height: u32,
        depth_or_layers: u32,
        bpp: u32,
        data: &[u8],
    ) {
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: tex,
                mip_level,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * bpp),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: depth_or_layers,
            },
        );
    }

    fn reset_writable_resources(&self, resources: &[(u32, OwnedResource)]) {
        for (_, res) in resources {
            match res {
                OwnedResource::Buffer {
                    buf,
                    reset_bytes: Some(bytes),
                    ..
                } => {
                    self.queue.write_buffer(buf, 0, bytes);
                }
                OwnedResource::StorageTex {
                    tex,
                    width,
                    height,
                    reset_bytes,
                    ..
                } => {
                    self.upload_tex_2d(tex, 0, *width, *height, 1, 4, reset_bytes);
                }
                _ => {}
            }
        }
    }

    fn readback_staging(&self, staging: &wgpu::Buffer) -> Result<Vec<u8>, String> {
        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .map_err(|e| format!("map poll failed: {e:?}"))?;
        rx.recv()
            .map_err(|e| format!("map channel closed: {e}"))?
            .map_err(|e| format!("buffer map failed: {e:?}"))?;
        let data = slice
            .get_mapped_range()
            .map_err(|e| format!("get_mapped_range failed: {e:?}"))?;
        let out = data.to_vec();
        drop(data);
        staging.unmap();
        Ok(out)
    }

    /// Executes a compute shader once to capture exact readback buffers (which also warms up
    /// driver compilation), then times `timing_runs` clean dispatches and returns their median.
    pub fn run_compute(
        &self,
        label: &str,
        spirv: &[u32],
        bindings: &[BindingSpec],
        workgroups: [u32; 3],
        local_size: [u32; 3],
        timing_runs: usize,
    ) -> Result<RunResult, String> {
        let (bgl, bind_group, resources) =
            self.build_bind_group(label, bindings, wgpu::ShaderStages::COMPUTE);
        let pipeline_layout = self
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(&bgl)],
                immediate_size: 0,
            });
        let module = create_spirv_module(&self.device, label, spirv, local_size);
        let pipeline = self
            .device
            .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                module: &module,
                entry_point: Some("main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            });

        // 1. Correctness + warmup pass (captures readback buffers).
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(label),
                timestamp_writes: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(workgroups[0], workgroups[1], workgroups[2]);
        }
        for (_, res) in &resources {
            if let OwnedResource::Buffer {
                buf,
                readback: Some((staging, _)),
                ..
            } = res
            {
                encoder.copy_buffer_to_buffer(buf, 0, staging, 0, buf.size());
            }
        }
        let submission = self.queue.submit(std::iter::once(encoder.finish()));
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .map_err(|e| format!("device poll failed: {e:?}"))?;

        let mut out_buffers = BTreeMap::new();
        for (binding, res) in &resources {
            if let OwnedResource::Buffer {
                readback: Some((staging, logical_len)),
                ..
            } = res
            {
                let raw = self.readback_staging(staging)?;
                out_buffers.insert(*binding, raw[..*logical_len].to_vec());
            }
        }

        // 2. Median of `timing_runs` clean dispatches on the warmed pipeline.
        let runs = timing_runs.max(1);
        let mut times = Vec::with_capacity(runs);
        for _ in 0..runs {
            self.reset_writable_resources(&resources);
            let t0 = Instant::now();
            let mut enc = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
            {
                let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some(label),
                    timestamp_writes: None,
                });
                pass.set_pipeline(&pipeline);
                pass.set_bind_group(0, &bind_group, &[]);
                pass.dispatch_workgroups(workgroups[0], workgroups[1], workgroups[2]);
            }
            let sub = self.queue.submit(std::iter::once(enc.finish()));
            self.device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(sub),
                    timeout: None,
                })
                .map_err(|e| format!("timing poll failed: {e:?}"))?;
            times.push(t0.elapsed());
        }

        Ok(RunResult {
            buffers: out_buffers,
            exec_time: median_duration(&mut times),
        })
    }

    /// Executes a vertex+fragment offscreen render pass (both color attachments and
    /// optional Depth32Float attachment read back bit-for-bit) plus `timing_runs` timed passes.
    pub fn run_render(
        &self,
        label: &str,
        vert_spirv: &[u32],
        frag_spirv: &[u32],
        spec: &RenderSpec,
        timing_runs: usize,
    ) -> Result<RunResult, String> {
        let (bgl, bind_group, _resources) =
            self.build_bind_group(label, &spec.bindings, wgpu::ShaderStages::VERTEX_FRAGMENT);
        let pipeline_layout = self
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(&bgl)],
                immediate_size: 0,
            });
        let vs_mod =
            create_spirv_module(&self.device, &format!("{label}_vs"), vert_spirv, [1, 1, 1]);
        let fs_mod =
            create_spirv_module(&self.device, &format!("{label}_fs"), frag_spirv, [1, 1, 1]);

        let color_targets: Vec<Option<wgpu::ColorTargetState>> = spec
            .color_attachments
            .iter()
            .map(|att| {
                Some(wgpu::ColorTargetState {
                    format: att.format.to_wgpu(),
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })
            })
            .collect();

        let depth_stencil = spec
            .depth_attachment
            .as_ref()
            .map(|d| wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(d.write_enabled),
                depth_compare: Some(d.compare),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            });

        let pipeline = self
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &vs_mod,
                    entry_point: Some("main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    strip_index_format: None,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: None,
                    unclipped_depth: false,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    conservative: false,
                },
                depth_stencil,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &fs_mod,
                    entry_point: Some("main"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &color_targets,
                }),
                multiview_mask: None,
                cache: None,
            });

        let mut color_textures = Vec::with_capacity(spec.color_attachments.len());
        let mut color_views = Vec::with_capacity(spec.color_attachments.len());
        let mut color_stagings = Vec::with_capacity(spec.color_attachments.len());
        let color_bpr = aligned_bytes_per_row(spec.width * 16);
        for (i, att) in spec.color_attachments.iter().enumerate() {
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(&format!("{label}_col{i}")),
                size: wgpu::Extent3d {
                    width: spec.width,
                    height: spec.height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: att.format.to_wgpu(),
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(&format!("{label}_col{i}_rb")),
                size: u64::from(color_bpr) * u64::from(spec.height),
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            color_textures.push(tex);
            color_views.push(view);
            color_stagings.push(staging);
        }

        let depth_bpr = aligned_bytes_per_row(spec.width * 4);
        let depth_resources = spec.depth_attachment.as_ref().map(|d| {
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(&format!("{label}_depth")),
                size: wgpu::Extent3d {
                    width: spec.width,
                    height: spec.height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Depth32Float,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(&format!("{label}_depth_rb")),
                size: u64::from(depth_bpr) * u64::from(spec.height),
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            (tex, view, staging, d.clear)
        });

        let encode_pass = |encoder: &mut wgpu::CommandEncoder| {
            let color_atts: Vec<Option<wgpu::RenderPassColorAttachment<'_>>> = color_views
                .iter()
                .zip(spec.color_attachments.iter())
                .map(|(view, att)| {
                    Some(wgpu::RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: att.clear[0],
                                g: att.clear[1],
                                b: att.clear[2],
                                a: att.clear[3],
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    })
                })
                .collect();
            let depth_att = depth_resources.as_ref().map(|(_, view, _, clear)| {
                wgpu::RenderPassDepthStencilAttachment {
                    view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(*clear),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }
            });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(label),
                color_attachments: &color_atts,
                depth_stencil_attachment: depth_att,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            for draw in &spec.draws {
                pass.draw(
                    draw.first_vertex..(draw.first_vertex + draw.vertices),
                    draw.first_instance..(draw.first_instance + draw.instances),
                );
            }
        };

        // 1. Correctness + warmup pass with readback.
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
        encode_pass(&mut encoder);
        for (tex, staging) in color_textures.iter().zip(color_stagings.iter()) {
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: staging,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(color_bpr),
                        rows_per_image: Some(spec.height),
                    },
                },
                wgpu::Extent3d {
                    width: spec.width,
                    height: spec.height,
                    depth_or_array_layers: 1,
                },
            );
        }
        if let Some((tex, _, staging, _)) = &depth_resources {
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::DepthOnly,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: staging,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(depth_bpr),
                        rows_per_image: Some(spec.height),
                    },
                },
                wgpu::Extent3d {
                    width: spec.width,
                    height: spec.height,
                    depth_or_array_layers: 1,
                },
            );
        }
        let submission = self.queue.submit(std::iter::once(encoder.finish()));
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .map_err(|e| format!("render poll failed: {e:?}"))?;

        let mut out_buffers = BTreeMap::new();
        for (i, staging) in color_stagings.iter().enumerate() {
            let raw = self.readback_staging(staging)?;
            out_buffers.insert(
                i as u32,
                strip_row_padding(&raw, spec.width * 16, color_bpr, spec.height),
            );
        }
        if let Some((_, _, staging, _)) = &depth_resources {
            let raw = self.readback_staging(staging)?;
            out_buffers.insert(
                DEPTH_ATTACHMENT_KEY,
                strip_row_padding(&raw, spec.width * 4, depth_bpr, spec.height),
            );
        }

        // 2. Median of `timing_runs` clean render passes on the warmed pipeline.
        let runs = timing_runs.max(1);
        let mut times = Vec::with_capacity(runs);
        for _ in 0..runs {
            let t0 = Instant::now();
            let mut enc = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
            encode_pass(&mut enc);
            let sub = self.queue.submit(std::iter::once(enc.finish()));
            self.device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(sub),
                    timeout: None,
                })
                .map_err(|e| format!("render timing poll failed: {e:?}"))?;
            times.push(t0.elapsed());
        }

        Ok(RunResult {
            buffers: out_buffers,
            exec_time: median_duration(&mut times),
        })
    }
}

fn aligned_bytes_per_row(unaligned: u32) -> u32 {
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    unaligned.div_ceil(align) * align
}

fn strip_row_padding(raw: &[u8], row_bytes: u32, padded_bpr: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((row_bytes * height) as usize);
    for y in 0..height {
        let start = (y * padded_bpr) as usize;
        out.extend_from_slice(&raw[start..start + row_bytes as usize]);
    }
    out
}

fn padded_size(len: usize) -> u64 {
    let n = len.max(16);
    ((n + 15) & !15) as u64
}

fn pad_bytes(bytes: &[u8], size: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(bytes);
    out.resize(size as usize, 0);
    out
}
