use std::collections::BTreeMap;

use sunrise_glsl_front::diag::{DiagCode, Diagnostic, Severity};
use sunrise_glsl_front::env::{
    CompatMatrixMode, Environment, LooseUniformPackConfig, ProgramInput, StageSource, ValueTy,
    VertexInputSpec,
};
use sunrise_glsl_front::limits::{InterfaceLimits, Limits};
use sunrise_glsl_front::pp::{
    IncludeError, IncludeRequest, IncludeResolver, NoIncludes, ResolvedInclude,
};
use sunrise_glsl_front::result::{CompileError, CompiledProgram};
use sunrise_glsl_front::stage::StageKind;
use sunrise_glsl_front::types::{ScalarTy, VecSize};

pub const MINIMAL_COMPAT_VERT: &str =
    "#version 440 compatibility\nvoid main() { gl_Position = gl_Vertex; }\n";

pub const MINIMAL_120_VERT: &str = "#version 120\nvoid main() { gl_Position = ftransform(); }\n";

pub const MINIMAL_CORE_VERT: &str =
    "#version 430 core\nvoid main() { gl_Position = vec4(0.0, 0.0, 0.0, 1.0); }\n";

pub const MINIMAL_CORE_FRAG: &str = "#version 450 core\nlayout(location = 0) out vec4 o_color;\nvoid main() { o_color = vec4(1.0); }\n";

pub fn radv_limits() -> Limits {
    Limits {
        interface: InterfaceLimits {
            inter_stage_variables: 31,
            vertex_attributes: 32,
            fragment_outputs: 8,
        },
        ..Limits::default()
    }
}

pub fn loose_env() -> Environment {
    let mut env = Environment::default();
    env.uniforms.pack_loose_into = Some(LooseUniformPackConfig {
        block_name: "Globals".to_owned(),
        set: 0,
        binding: 0,
        prefix_fields: Vec::new(),
        required_fields: Vec::new(),
        bool_as_i32: true,
    });
    env.samplers.dynamic_set = 0;
    env.samplers.dynamic_first_binding = 1;
    env.images.dynamic_set = 0;
    env.images.dynamic_after_samplers = true;
    env
}

pub fn compat_env() -> Environment {
    let mut env = loose_env();
    env.vertex.compat_matrices = CompatMatrixMode::FullscreenQuad;
    env.vertex.inputs.push(VertexInputSpec {
        name: "in_pos".to_owned(),
        location: 0,
        ty: ValueTy::Vec(ScalarTy::F32, VecSize::Four),
    });
    env.vertex.inputs.push(VertexInputSpec {
        name: "in_uv0".to_owned(),
        location: 1,
        ty: ValueTy::Vec(ScalarTy::F32, VecSize::Four),
    });
    env.vertex.inputs.push(VertexInputSpec {
        name: "in_uv1".to_owned(),
        location: 2,
        ty: ValueTy::Vec(ScalarTy::F32, VecSize::Four),
    });
    env.vertex.setup_statements =
        "gl_Vertex = in_pos; gl_MultiTexCoord0 = in_uv0; gl_MultiTexCoord1 = in_uv1;".to_owned();
    env.fragment.max_frag_data = 8;
    env
}

pub fn gbuffers_env() -> Environment {
    let mut env = compat_env();
    env.vertex.compat_matrices = CompatMatrixMode::Gbuffers;
    let mat4 = ValueTy::Mat(ScalarTy::F32, VecSize::Four, VecSize::Four);
    if let Some(pack) = env.uniforms.pack_loose_into.as_mut() {
        pack.required_fields
            .push(("gbufferModelView".to_owned(), mat4));
        pack.required_fields
            .push(("gbufferProjection".to_owned(), mat4));
    }
    env
}

pub fn shadow_env() -> Environment {
    let mut env = compat_env();
    env.vertex.compat_matrices = CompatMatrixMode::Shadow;
    let mat4 = ValueTy::Mat(ScalarTy::F32, VecSize::Four, VecSize::Four);
    if let Some(pack) = env.uniforms.pack_loose_into.as_mut() {
        pack.required_fields
            .push(("shadowModelView".to_owned(), mat4));
        pack.required_fields
            .push(("shadowProjection".to_owned(), mat4));
    }
    env
}

pub struct MapIncludes {
    files: BTreeMap<String, String>,
}

impl MapIncludes {
    pub fn new(entries: &[(&str, &str)]) -> Self {
        let files = entries
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        Self { files }
    }
}

impl IncludeResolver for MapIncludes {
    fn resolve(&self, req: IncludeRequest<'_>) -> Result<Option<ResolvedInclude>, IncludeError> {
        let key = req.path.trim_start_matches('/');
        let candidate = if !req.path.starts_with('/') && !req.from_dir.is_empty() {
            format!("{}/{key}", req.from_dir.trim_end_matches('/'))
        } else {
            key.to_owned()
        };
        let Some((file, source)) = self
            .files
            .get_key_value(&candidate)
            .or_else(|| self.files.get_key_value(key))
        else {
            return Ok(None);
        };
        let dir = file.rsplit_once('/').map_or("", |(d, _)| d);
        req.check_source_size(source.len())?;
        req.check_metadata_size(file.len().saturating_add(dir.len()))?;
        Ok(Some(ResolvedInclude {
            file: file.clone(),
            dir: dir.to_owned(),
            source: source.clone(),
        }))
    }
}

pub fn compile_stages(
    stages: &[StageSource<'_>],
    env: &Environment,
    limits: &Limits,
    includes: &dyn IncludeResolver,
) -> Result<CompiledProgram, CompileError> {
    let input = ProgramInput {
        stages,
        env,
        includes,
        limits,
        allow_extra_resource: None,
    };
    sunrise_glsl_front::compile_program(&input)
}

pub fn compile_single(
    stage: StageKind,
    file: &str,
    source: &str,
    env: &Environment,
    limits: &Limits,
) -> Result<CompiledProgram, CompileError> {
    let stages = [StageSource {
        stage,
        file,
        dir: "",
        source,
    }];
    compile_stages(&stages, env, limits, &NoIncludes)
}

pub fn compile_vf(
    vert: &str,
    frag: &str,
    env: &Environment,
    limits: &Limits,
) -> Result<CompiledProgram, CompileError> {
    let stages = [
        StageSource {
            stage: StageKind::Vertex,
            file: "prog.vsh",
            dir: "",
            source: vert,
        },
        StageSource {
            stage: StageKind::Fragment,
            file: "prog.fsh",
            dir: "",
            source: frag,
        },
    ];
    compile_stages(&stages, env, limits, &NoIncludes)
}

pub use crate::backends::BackendOutputs;

#[track_caller]
pub fn validate_and_write_stage(
    stage: StageKind,
    module: &naga::Module,
    caps: naga::valid::Capabilities,
) -> BackendOutputs {
    let opts = crate::backends::BackendCheckOpts::runtime_only(caps);
    crate::backends::try_validate_all_backends(module, opts)
        .unwrap_or_else(|err| panic!("{stage:?} stage: {err}"))
}

#[track_caller]
pub fn validate_all_stages(
    compiled: &CompiledProgram,
    caps: naga::valid::Capabilities,
) -> BTreeMap<StageKind, BackendOutputs> {
    let mut out = BTreeMap::new();
    for (&stage, sm) in &compiled.stages {
        out.insert(stage, validate_and_write_stage(stage, &sm.module, caps));
    }
    out
}

pub fn local_array_sizes(module: &naga::Module) -> Vec<u32> {
    module
        .functions
        .iter()
        .map(|(_, f)| f)
        .chain(module.entry_points.iter().map(|ep| &ep.function))
        .flat_map(|f| f.local_variables.iter())
        .filter_map(|(_, local)| match module.types[local.ty].inner {
            naga::TypeInner::Array {
                size: naga::ArraySize::Constant(size),
                ..
            } => Some(size.get()),
            _ => None,
        })
        .collect()
}

pub fn find_local_var<'a>(module: &'a naga::Module, name: &str) -> Option<&'a naga::LocalVariable> {
    module
        .functions
        .iter()
        .map(|(_, f)| f)
        .chain(module.entry_points.iter().map(|ep| &ep.function))
        .flat_map(|f| f.local_variables.iter())
        .find_map(|(_, v)| (v.name.as_deref() == Some(name)).then_some(v))
}

pub fn array_dimensions(module: &naga::Module, mut ty: naga::Handle<naga::Type>) -> Vec<u32> {
    let mut dims = Vec::new();
    while let naga::TypeInner::Array {
        base,
        size: naga::ArraySize::Constant(size),
        ..
    } = module.types[ty].inner
    {
        dims.push(size.get());
        ty = base;
    }
    dims
}

pub fn global_array_dimensions(module: &naga::Module, name: &str) -> Vec<u32> {
    let (_, variable) = module
        .global_variables
        .iter()
        .find(|(_, variable)| variable.name.as_deref() == Some(name))
        .unwrap_or_else(|| panic!("missing global {name}"));
    array_dimensions(module, variable.ty)
}

#[track_caller]
pub fn assert_diagnostic<'a>(
    diagnostics: &'a [Diagnostic],
    severity: Severity,
    code: DiagCode,
    stage: StageKind,
    file: &str,
    line: u32,
    message: &str,
) -> &'a Diagnostic {
    diagnostics
        .iter()
        .find(|d| {
            d.severity == severity
                && d.code == code
                && d.stage == Some(stage)
                && d.file == file
                && d.line == line
                && d.column > 0
                && d.message.contains(message)
        })
        .unwrap_or_else(|| {
            panic!("expected {severity:?} {code:?} at {file}:{line} containing {message:?}, got {diagnostics:#?}")
        })
}
