use std::collections::{BTreeMap, BTreeSet};

use crate::limits::Limits;
use crate::pp::{DialectPolicy, IncludeResolver, MacroDefine};
use crate::stage::StageKind;
use crate::sym::{BuiltinVar, ConstValue, GlslLimit, glsl_limit_rows};
use crate::types::{ImageFormat, ScalarTy, TypeId, VecSize};

#[derive(Clone, Copy, Debug)]
pub struct StageSource<'a> {
    pub stage: StageKind,
    pub file: &'a str,
    pub dir: &'a str,
    pub source: &'a str,
}

pub struct ProgramInput<'a> {
    pub stages: &'a [StageSource<'a>],
    pub env: &'a Environment,
    pub includes: &'a dyn IncludeResolver,
    pub limits: &'a Limits,
    pub allow_extra_resource: Option<&'a dyn Fn(&str) -> bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetConventions {
    pub remap_clip_z_to_zero_one: bool,
    pub flip_clip_y: bool,
    pub flip_frag_coord_y: bool,
    pub target_size_uniform: Option<String>,
    pub widen_narrow_frag_outputs: bool,
    pub auto_flat_integer_varyings: bool,
    pub follow_fragment_interpolation: bool,
    pub signed_builtin_indices: bool,
    pub wrap_frag_coord: bool,
}

impl Default for TargetConventions {
    fn default() -> Self {
        Self {
            remap_clip_z_to_zero_one: false,
            flip_clip_y: false,
            flip_frag_coord_y: false,
            target_size_uniform: None,
            widen_narrow_frag_outputs: false,
            auto_flat_integer_varyings: true,
            follow_fragment_interpolation: true,
            signed_builtin_indices: true,
            wrap_frag_coord: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedBinding {
    pub name: String,
    pub set: u32,
    pub binding: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ValueTy {
    Scalar(ScalarTy),
    Vec(ScalarTy, VecSize),
    Mat(ScalarTy, VecSize, VecSize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrefixUniformField {
    pub name: String,
    pub ty: ValueTy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UniformRouteGroup {
    pub block_name: String,
    pub set: u32,
    pub binding: u32,
    pub members: Vec<(String, ValueTy)>,
    pub allow_undeclared: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ConstUniformValue {
    Float(f32),
    Int(i32),
    Bool(bool),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UniformPolicy {
    pub fixed_blocks: Vec<NamedBinding>,
    pub pack_loose_into: Option<LooseUniformPackConfig>,
    pub route_groups: Vec<UniformRouteGroup>,
    pub const_overrides: BTreeMap<String, ConstUniformValue>,
    pub matrix_aliases: Vec<MatrixAlias>,
    pub legacy_loose_members: BTreeSet<String>,
    /// Emulated push-constant UBO binding as `(set, binding, max_bytes)`.
    pub push_constant_binding: Option<(u32, u32, u32)>,
    pub reject_unknown_blocks: bool,
    pub dynamic_block_set: u32,
    pub dynamic_block_first_binding: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LooseUniformPackConfig {
    pub block_name: String,
    pub set: u32,
    pub binding: u32,
    pub prefix_fields: Vec<PrefixUniformField>,
    pub required_fields: Vec<(String, ValueTy)>,
    pub bool_as_i32: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatrixAlias {
    pub uniform_name: String,
    pub ty: ValueTy,
    pub target_builtin: BuiltinVar,
    pub core_profile_only: bool,
    pub vertex_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DepthFilterRule {
    pub sampler_name: String,
    pub flag_uniform: String,
    pub flag_component: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PagedMapRule {
    pub sampler_name: String,
    pub atlas_sampler: String,
    pub helper_fn: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SamplerPolicy {
    pub fixed_samplers: Vec<NamedBinding>,
    pub dynamic_set: u32,
    pub dynamic_first_binding: u32,
    pub share_key_by_name: BTreeMap<String, String>,
    pub depth_filter_rules: Vec<DepthFilterRule>,
    pub paged_maps: Vec<PagedMapRule>,
    pub fixed_texel_buffers: Vec<NamedBinding>,
    pub reject_unknown_samplers: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImagePolicy {
    pub fixed_images: Vec<NamedBinding>,
    pub dynamic_after_samplers: bool,
    pub dynamic_set: u32,
    pub default_formats: BTreeMap<String, ImageFormat>,
    pub rebind_formats: BTreeMap<ImageFormat, ImageFormat>,
    pub reject_unknown_images: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BufferPolicy {
    pub fixed_buffers: Vec<NamedBinding>,
    pub remap_set: Option<u32>,
    pub unify_access_qualifiers: bool,
    pub lower_buffer_bools: bool,
    pub split_atomic_vectors: bool,
    pub reject_unknown_buffers: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VertexInputSpec {
    pub name: String,
    pub location: u32,
    pub ty: ValueTy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImplicitVertexInput {
    pub name: String,
    pub ty: ValueTy,
    pub init_expr: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompatMatrixMode {
    #[default]
    None,
    FullscreenQuad,
    Gbuffers,
    Shadow,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VertexEnv {
    pub inputs: Vec<VertexInputSpec>,
    pub compat_matrices: CompatMatrixMode,
    pub extra_declarations: String,
    pub setup_statements: String,
    pub attribute_values: Vec<(String, String)>,
    pub implicit_inputs: Vec<ImplicitVertexInput>,
    pub finish_statements: String,
    pub vertex_id_expr: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompareOp {
    Never,
    Less,
    Equal,
    LessEqual,
    Greater,
    NotEqual,
    GreaterEqual,
    Always,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AlphaTestSpec {
    pub op: CompareOp,
    pub reference: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DualAlphaTestSpec {
    pub is_primary_expr: String,
    pub primary_test: Option<AlphaTestSpec>,
    pub secondary_test: Option<AlphaTestSpec>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputPostProcess {
    QuantizeSnorm { bits: u8, channels: u8 },
    QuantizeUnorm { bits: u8, channels: u8 },
    BitcastToInt { signed: bool },
    DecodeLinearLight,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FragmentEnv {
    pub alpha_test: Option<AlphaTestSpec>,
    pub dual_alpha_test: Option<DualAlphaTestSpec>,
    pub far_depth: bool,
    pub prelude_statements: String,
    pub finish_statements: String,
    pub output_post_process: BTreeMap<u32, OutputPostProcess>,
    pub max_frag_data: u32,
}

impl Default for FragmentEnv {
    fn default() -> Self {
        Self {
            alpha_test: None,
            dual_alpha_test: None,
            far_depth: false,
            prelude_statements: String::new(),
            finish_statements: String::new(),
            output_post_process: BTreeMap::new(),
            max_frag_data: 8,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GeometryFoldConfig {
    pub vertex_pull_set: u32,
    pub vertex_pull_binding: u32,
    pub guard_side_effects_once: bool,
    pub vertices_per_emitted_primitive: u32,
    /// the value `gl_InstanceID` has in the source draw when the caller guarantees it is constant; `None` makes reading it an error
    pub source_instance_index: Option<u32>,
}

impl Default for GeometryFoldConfig {
    fn default() -> Self {
        Self {
            vertex_pull_set: 1,
            vertex_pull_binding: 0,
            guard_side_effects_once: true,
            vertices_per_emitted_primitive: 3,
            source_instance_index: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComputeEnv {
    pub fold_oversized_workgroups: bool,
    pub insert_atomic_barriers: bool,
    pub snapshot_non_coherent_rw_images: bool,
    pub work_groups_const: Option<String>,
    pub work_groups_render_const: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TessellationConfig {
    pub max_tess_level: u32,
}

macro_rules! define_glsl_limits {
    ($($variant:ident, $name:literal, $field:ident: $kind:ident = $default:expr;)*) => {
        /// Logical GLSL implementation limits selected by the caller.
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub struct GlslLimits {
            $(pub $field: define_glsl_limits!(@type $kind),)*
            pub max_lights: i32,
        }

        impl Default for GlslLimits {
            fn default() -> Self {
                Self {
                    $($field: $default,)*
                    max_lights: 8,
                }
            }
        }

        impl GlslLimits {
            pub(crate) fn value(&self, limit: GlslLimit, ty: TypeId) -> ConstValue {
                match limit {
                    $(GlslLimit::$variant => define_glsl_limits!(@value $kind self.$field, ty),)*
                }
            }
        }
    };
    (@type int) => { i32 };
    (@type ivec3) => { [i32; 3] };
    (@value int $value:expr, $ty:expr) => { ConstValue::I32($value) };
    (@value ivec3 $value:expr, $ty:expr) => {
        ConstValue::Composite {
            ty: $ty,
            elements: $value.into_iter().map(ConstValue::I32).collect(),
        }
    };
}

glsl_limit_rows!(define_glsl_limits);

#[derive(Clone, Debug, PartialEq)]
pub struct Environment {
    pub dialect: DialectPolicy,
    pub glsl_limits: GlslLimits,
    pub defines: Vec<MacroDefine>,
    pub conventions: TargetConventions,
    pub uniforms: UniformPolicy,
    pub samplers: SamplerPolicy,
    pub images: ImagePolicy,
    pub buffers: BufferPolicy,
    pub vertex: VertexEnv,
    pub fragment: FragmentEnv,
    pub geometry: Option<GeometryFoldConfig>,
    pub compute: ComputeEnv,
    pub tessellation: Option<TessellationConfig>,
    pub extract_const_directives: Vec<String>,
    pub capabilities: naga::valid::Capabilities,
}

impl Default for Environment {
    fn default() -> Self {
        Self {
            dialect: DialectPolicy::default(),
            glsl_limits: GlslLimits::default(),
            defines: Vec::new(),
            conventions: TargetConventions::default(),
            uniforms: UniformPolicy::default(),
            samplers: SamplerPolicy::default(),
            images: ImagePolicy::default(),
            buffers: BufferPolicy::default(),
            vertex: VertexEnv::default(),
            fragment: FragmentEnv::default(),
            geometry: None,
            compute: ComputeEnv::default(),
            tessellation: None,
            extract_const_directives: Vec::new(),
            capabilities: naga::valid::Capabilities::empty(),
        }
    }
}
