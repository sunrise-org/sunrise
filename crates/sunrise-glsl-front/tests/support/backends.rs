pub const SPIRV_MAGIC: u32 = 0x0723_0203;

// Current-driver defaults matching third_party/wgpu-hal: Vulkan 1.3+, DX12 DXC SM 6.6, macOS 14+ Metal 3.1, Desktop GL 4.5.
pub const DEFAULT_SPV_VERSION: (u8, u8) = (1, 6);
pub const DEFAULT_HLSL_SHADER_MODEL: naga::back::hlsl::ShaderModel =
    naga::back::hlsl::ShaderModel::V6_6;
pub const DEFAULT_MSL_VERSION: (u8, u8) = (3, 1);
pub const DEFAULT_GLSL_VERSION: naga::back::glsl::Version = naga::back::glsl::Version::Desktop(450);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BackendKind {
    Spv,
    Hlsl,
    Msl,
    Glsl,
    Wgsl,
}

impl BackendKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Spv => "spv",
            Self::Hlsl => "hlsl",
            Self::Msl => "msl",
            Self::Glsl => "glsl",
            Self::Wgsl => "wgsl",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BackendCheckOpts {
    pub capabilities: naga::valid::Capabilities,
    pub spv_version: (u8, u8),
    pub hlsl_shader_model: naga::back::hlsl::ShaderModel,
    pub msl_version: (u8, u8),
    pub glsl_version: naga::back::glsl::Version,
    // Needed only for emit/expr.rs::math_relational_derivative_and_bitfield_builtins and runtime-only integration suites.
    pub skip_wgsl: bool,
}

impl Default for BackendCheckOpts {
    fn default() -> Self {
        Self::with_capabilities(naga::valid::Capabilities::empty())
    }
}

impl BackendCheckOpts {
    pub const fn with_capabilities(capabilities: naga::valid::Capabilities) -> Self {
        Self {
            capabilities,
            spv_version: DEFAULT_SPV_VERSION,
            hlsl_shader_model: DEFAULT_HLSL_SHADER_MODEL,
            msl_version: DEFAULT_MSL_VERSION,
            glsl_version: DEFAULT_GLSL_VERSION,
            skip_wgsl: false,
        }
    }

    pub const fn runtime_only(capabilities: naga::valid::Capabilities) -> Self {
        Self {
            skip_wgsl: true,
            ..Self::with_capabilities(capabilities)
        }
    }
}

#[derive(Clone, Debug)]
pub enum BackendOutput {
    Spv(Vec<u32>),
    Text(String),
}

#[derive(Clone, Debug)]
pub struct BackendOutputs {
    pub spv: Vec<u32>,
    pub hlsl: String,
    pub msl: String,
    pub glsl: String,
    pub wgsl: Option<String>,
}

pub fn validate_module(
    module: &naga::Module,
    opts: BackendCheckOpts,
) -> Result<naga::valid::ModuleInfo, String> {
    let mut validator =
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), opts.capabilities);
    let info = validator
        .validate(module)
        .map_err(|err| format!("naga validation failed: {err:?}"))?;
    if module.entry_points.is_empty() {
        return Err("naga module has no entry points".to_owned());
    }
    Ok(info)
}

pub fn write_one_backend(
    backend: BackendKind,
    module: &naga::Module,
    info: &naga::valid::ModuleInfo,
    opts: BackendCheckOpts,
) -> Result<BackendOutput, String> {
    if module.entry_points.is_empty() {
        return Err(format!(
            "{} backend failed: module has no entry points",
            backend.label()
        ));
    }

    match backend {
        BackendKind::Spv => {
            let spv_opts = naga::back::spv::Options {
                lang_version: opts.spv_version,
                flags: naga::back::spv::WriterFlags::LABEL_VARYINGS
                    | naga::back::spv::WriterFlags::FORCE_POINT_SIZE,
                capabilities: None,
                bounds_check_policies: naga::proc::BoundsCheckPolicies {
                    index: naga::proc::BoundsCheckPolicy::Restrict,
                    buffer: naga::proc::BoundsCheckPolicy::Restrict,
                    image_load: naga::proc::BoundsCheckPolicy::Restrict,
                    binding_array: naga::proc::BoundsCheckPolicy::Unchecked,
                },
                zero_initialize_workgroup_memory:
                    naga::back::spv::ZeroInitializeWorkgroupMemoryMode::Polyfill,
                force_loop_bounding: true,
                ray_query_initialization_tracking: true,
                use_storage_input_output_16: false,
                // Tests have no Vulkan pipeline layout binding_map.
                fake_missing_bindings: true,
                binding_map: std::collections::BTreeMap::default(),
                debug_info: None,
                task_dispatch_limits: None,
                mesh_shader_primitive_indices_clamp: true,
                trace_ray_argument_validation: true,
                emit_int_div_checks: true,
            };
            let mut last = Vec::new();
            for ep in &module.entry_points {
                let spv_pipe = naga::back::spv::PipelineOptions {
                    shader_stage: ep.stage,
                    entry_point: ep.name.clone(),
                };
                let spv = naga::back::spv::write_vec(module, info, &spv_opts, Some(&spv_pipe))
                    .map_err(|err| {
                        format!(
                            "SPIR-V backend failed for `{}` ({:?}): {err:?}",
                            ep.name, ep.stage
                        )
                    })?;
                if spv.len() <= 5 || spv[0] != SPIRV_MAGIC {
                    return Err(format!(
                        "SPIR-V backend produced invalid header for `{}` ({:?}): len={}, magic={:#x}",
                        ep.name,
                        ep.stage,
                        spv.len(),
                        spv.first().copied().unwrap_or(0)
                    ));
                }
                last = spv;
            }
            Ok(BackendOutput::Spv(last))
        }
        BackendKind::Hlsl => {
            let hlsl_opts = naga::back::hlsl::Options {
                shader_model: opts.hlsl_shader_model,
                // Tests have no DX12 root signature / descriptor heap binding_map.
                fake_missing_bindings: true,
                zero_initialize_workgroup_memory: true,
                restrict_indexing: true,
                force_loop_bounding: true,
                task_dispatch_limits: None,
                mesh_shader_primitive_indices_clamp: true,
                ray_query_initialization_tracking: true,
                ..Default::default()
            };
            let mut last = String::new();
            for ep in &module.entry_points {
                let hlsl_pipe = naga::back::hlsl::PipelineOptions {
                    entry_point: Some((ep.stage, ep.name.clone())),
                };
                let mut hlsl_out = String::new();
                let refl = naga::back::hlsl::Writer::new(&mut hlsl_out, &hlsl_opts, &hlsl_pipe)
                    .write(module, info, None)
                    .map_err(|err| {
                        format!(
                            "HLSL backend failed for `{}` ({:?}): {err:?}",
                            ep.name, ep.stage
                        )
                    })?;
                if refl.entry_point_names.is_empty() {
                    return Err(format!(
                        "HLSL backend produced no entry point reflection for `{}` ({:?})",
                        ep.name, ep.stage
                    ));
                }
                for ep_res in &refl.entry_point_names {
                    if let Err(err) = ep_res {
                        return Err(format!(
                            "HLSL backend entry point failed for `{}` ({:?}): {err:?}",
                            ep.name, ep.stage
                        ));
                    }
                }
                if hlsl_out.is_empty() {
                    return Err(format!(
                        "HLSL backend produced empty output for `{}` ({:?})",
                        ep.name, ep.stage
                    ));
                }
                last = hlsl_out;
            }
            Ok(BackendOutput::Text(last))
        }
        BackendKind::Msl => {
            let msl_opts = naga::back::msl::Options {
                lang_version: opts.msl_version,
                inline_samplers: Default::default(),
                spirv_cross_compatibility: false,
                // Tests have no Metal pipeline layout per_entry_point_map.
                fake_missing_bindings: true,
                per_entry_point_map: Default::default(),
                bounds_check_policies: naga::proc::BoundsCheckPolicies {
                    index: naga::proc::BoundsCheckPolicy::Restrict,
                    buffer: naga::proc::BoundsCheckPolicy::Restrict,
                    image_load: naga::proc::BoundsCheckPolicy::Restrict,
                    binding_array: naga::proc::BoundsCheckPolicy::Unchecked,
                },
                zero_initialize_workgroup_memory: true,
                force_loop_bounding: true,
                task_dispatch_limits: None,
                mesh_shader_primitive_indices_clamp: true,
                emit_int_div_checks: true,
                ray_query_initialization_tracking: true,
            };
            let mut last = String::new();
            for ep in &module.entry_points {
                let msl_pipe = naga::back::msl::PipelineOptions {
                    entry_point: Some((ep.stage, ep.name.clone())),
                    allow_and_force_point_size: false,
                    // Tests have no render-pipeline vertex buffer mappings.
                    vertex_pulling_transform: false,
                    vertex_buffer_mappings: Vec::new(),
                    binding_array_length_map: Default::default(),
                };
                let (msl_out, trans_info) = naga::back::msl::write_string(
                    module, info, &msl_opts, &msl_pipe,
                )
                .map_err(|err| {
                    format!(
                        "MSL backend failed for `{}` ({:?}): {err:?}",
                        ep.name, ep.stage
                    )
                })?;
                if trans_info.entry_point_names.is_empty() {
                    return Err(format!(
                        "MSL backend produced no entry point translation for `{}` ({:?})",
                        ep.name, ep.stage
                    ));
                }
                for ep_res in &trans_info.entry_point_names {
                    if let Err(err) = ep_res {
                        return Err(format!(
                            "MSL backend entry point failed for `{}` ({:?}): {err:?}",
                            ep.name, ep.stage
                        ));
                    }
                }
                if msl_out.is_empty() {
                    return Err(format!(
                        "MSL backend produced empty output for `{}` ({:?})",
                        ep.name, ep.stage
                    ));
                }
                last = msl_out;
            }
            Ok(BackendOutput::Text(last))
        }
        BackendKind::Glsl => {
            let mut writer_flags = naga::back::glsl::WriterFlags::ADJUST_COORDINATE_SPACE
                | naga::back::glsl::WriterFlags::FORCE_POINT_SIZE;
            if matches!(opts.glsl_version, naga::back::glsl::Version::Desktop(v) if v >= 430) {
                writer_flags |= naga::back::glsl::WriterFlags::TEXTURE_SHADOW_LOD
                    | naga::back::glsl::WriterFlags::DRAW_PARAMETERS;
            }
            let glsl_opts = naga::back::glsl::Options {
                version: opts.glsl_version,
                writer_flags,
                binding_map: Default::default(),
                zero_initialize_workgroup_memory: true,
            };
            let image_check = match opts.glsl_version {
                naga::back::glsl::Version::Desktop(v) if v >= 430 => {
                    naga::proc::BoundsCheckPolicy::ReadZeroSkipWrite
                }
                _ => naga::proc::BoundsCheckPolicy::Unchecked,
            };
            let bounds_check_policies = naga::proc::BoundsCheckPolicies {
                index: naga::proc::BoundsCheckPolicy::Unchecked,
                buffer: naga::proc::BoundsCheckPolicy::Unchecked,
                image_load: image_check,
                binding_array: naga::proc::BoundsCheckPolicy::Unchecked,
            };
            let mut last = String::new();
            for ep in &module.entry_points {
                let glsl_pipe = naga::back::glsl::PipelineOptions {
                    shader_stage: ep.stage,
                    entry_point: ep.name.clone(),
                    multiview: None,
                };
                let mut glsl_out = String::new();
                let mut writer = naga::back::glsl::Writer::new(
                    &mut glsl_out,
                    module,
                    info,
                    &glsl_opts,
                    &glsl_pipe,
                    bounds_check_policies,
                )
                .map_err(|err| {
                    format!(
                        "GLSL backend init failed for `{}` ({:?}): {err:?}",
                        ep.name, ep.stage
                    )
                })?;
                writer.write().map_err(|err| {
                    format!(
                        "GLSL backend failed for `{}` ({:?}): {err:?}",
                        ep.name, ep.stage
                    )
                })?;
                if glsl_out.is_empty() {
                    return Err(format!(
                        "GLSL backend produced empty output for `{}` ({:?})",
                        ep.name, ep.stage
                    ));
                }
                last = glsl_out;
            }
            Ok(BackendOutput::Text(last))
        }
        BackendKind::Wgsl => {
            let wgsl_out = naga::back::wgsl::write_string(
                module,
                info,
                naga::back::wgsl::WriterFlags::empty(),
            )
            .map_err(|err| format!("WGSL backend failed: {err:?}"))?;
            if wgsl_out.is_empty() {
                return Err("WGSL backend produced empty output".to_owned());
            }
            Ok(BackendOutput::Text(wgsl_out))
        }
    }
}

pub fn try_validate_all_backends(
    module: &naga::Module,
    opts: BackendCheckOpts,
) -> Result<BackendOutputs, String> {
    let info = validate_module(module, opts)?;

    let BackendOutput::Spv(spv) = write_one_backend(BackendKind::Spv, module, &info, opts)? else {
        unreachable!()
    };
    let BackendOutput::Text(hlsl) = write_one_backend(BackendKind::Hlsl, module, &info, opts)?
    else {
        unreachable!()
    };
    let BackendOutput::Text(msl) = write_one_backend(BackendKind::Msl, module, &info, opts)? else {
        unreachable!()
    };
    let BackendOutput::Text(glsl) = write_one_backend(BackendKind::Glsl, module, &info, opts)?
    else {
        unreachable!()
    };
    let wgsl = if opts.skip_wgsl {
        None
    } else {
        let BackendOutput::Text(wgsl_out) =
            write_one_backend(BackendKind::Wgsl, module, &info, opts)?
        else {
            unreachable!()
        };
        Some(wgsl_out)
    };

    Ok(BackendOutputs {
        spv,
        hlsl,
        msl,
        glsl,
        wgsl,
    })
}

#[track_caller]
pub fn validate_all_backends(module: &naga::Module, opts: BackendCheckOpts) -> BackendOutputs {
    try_validate_all_backends(module, opts).unwrap_or_else(|err| panic!("{err}"))
}
