use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::diag::Diagnostic;
use crate::hir::{GeomInputPrim, GeomOutputPrim};
use crate::span::Origin;
use crate::stage::{StageKind, StageMask};
use crate::sym::ConstValue;
use crate::types::{
    ImageDim, ImageFormat, Interpolation, SampledKind, Sampling, StorageAccess, TypeArena, TypeId,
};

#[derive(Clone, Debug)]
pub struct StageModule {
    pub stage: StageKind,
    pub module: naga::Module,
    pub info: naga::valid::ModuleInfo,
    pub entry_point: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UniformFieldReflection {
    pub name: String,
    pub declared_ty: TypeId,
    pub stored_ty: TypeId,
    pub offset: u32,
    pub size: u32,
    pub is_bool_promoted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UniformBlockKind {
    Fixed,
    PackedLoose,
    RouteGroup,
    PushConstant,
    Dynamic,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UniformBlockReflection {
    pub name: String,
    pub kind: UniformBlockKind,
    pub set: u32,
    pub binding: u32,
    pub byte_size: u32,
    pub fields: Vec<UniformFieldReflection>,
    pub initial_values: Vec<u8>,
    pub stages: StageMask,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SamplerReflection {
    pub name: String,
    pub dim: ImageDim,
    pub arrayed: bool,
    pub multisampled: bool,
    pub shadow: bool,
    pub kind: SampledKind,
    pub set: u32,
    pub texture_binding: u32,
    pub sampler_binding: u32,
    pub shared_sampler_binding: Option<u32>,
    pub stages: StageMask,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TexelBufferReflection {
    pub name: String,
    pub kind: SampledKind,
    pub set: u32,
    pub binding: u32,
    pub stages: StageMask,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageReflection {
    pub name: String,
    pub dim: ImageDim,
    pub arrayed: bool,
    pub multisampled: bool,
    pub kind: SampledKind,
    pub declared_format: ImageFormat,
    pub bound_format: ImageFormat,
    pub access: StorageAccess,
    pub set: u32,
    pub binding: u32,
    pub snapshot_of: Option<String>,
    pub stages: StageMask,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageBufferReflection {
    pub name: String,
    pub set: u32,
    pub binding: u32,
    pub readonly: bool,
    pub stages: StageMask,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VertexInputReflection {
    pub location: u32,
    pub name: String,
    pub ty: TypeId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VaryingReflection {
    pub name: String,
    pub part_name: String,
    pub location: u32,
    pub ty: TypeId,
    pub interp: Interpolation,
    pub sampling: Option<Sampling>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputReflection {
    pub location: u32,
    pub name: String,
    pub declared_ty: TypeId,
    pub emitted_ty: TypeId,
    pub written: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ComputeReflection {
    pub local_size: [u32; 3],
    pub requested_work_groups: Option<[u32; 3]>,
    pub dispatch_work_groups: Option<[u32; 3]>,
    pub folded: bool,
    pub work_groups_render: [f32; 2],
    pub snapshot_images: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GeometryFoldReflection {
    pub input_prim: GeomInputPrim,
    pub output_prim: GeomOutputPrim,
    pub max_vertices: u32,
    pub max_triangles: u32,
    pub vertex_pull_set: u32,
    pub vertex_pull_binding: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsedResources {
    pub sets: BTreeSet<u32>,
    pub bindings: BTreeMap<(u32, u32), StageMask>,
    pub uniform_blocks: BTreeSet<String>,
    pub samplers: BTreeSet<String>,
    pub images: BTreeSet<String>,
    pub storage_buffers: BTreeSet<String>,
    pub vertex_writes_storage: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConstDirectiveEntry {
    pub stage: StageKind,
    pub name: String,
    pub value: ConstValue,
    pub file: String,
    pub line: u32,
    pub column: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentDirectiveEntry {
    pub stage: StageKind,
    pub text: String,
    pub file: String,
    pub origin: Origin,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProgramReflection {
    pub uniform_blocks: Vec<UniformBlockReflection>,
    pub samplers: Vec<SamplerReflection>,
    pub texel_buffers: Vec<TexelBufferReflection>,
    pub images: Vec<ImageReflection>,
    pub storage_buffers: Vec<StorageBufferReflection>,
    pub vertex_inputs: Vec<VertexInputReflection>,
    pub varyings: Vec<VaryingReflection>,
    pub outputs: Vec<OutputReflection>,
    pub compute: Option<ComputeReflection>,
    pub geometry_fold: Option<GeometryFoldReflection>,
    pub types: TypeArena,
}

#[derive(Clone, Debug)]
pub struct CompiledProgram {
    pub stages: BTreeMap<StageKind, StageModule>,
    pub reflection: ProgramReflection,
    pub used: UsedResources,
    pub const_directives: Vec<ConstDirectiveEntry>,
    pub comment_directives: Vec<CommentDirectiveEntry>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompileError {
    pub diagnostics: Vec<Diagnostic>,
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, d) in self.diagnostics.iter().enumerate() {
            if i > 0 {
                writeln!(f)?;
            }
            write!(f, "{d}")?;
        }
        Ok(())
    }
}

impl std::error::Error for CompileError {}
