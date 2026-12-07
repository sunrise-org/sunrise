use crate::ast::ParamDir;
use crate::env::GlslLimits;
use crate::span::Span;
use crate::stage::{ExtensionBehavior, ExtensionDirective, Profile, StageKind, VersionDirective};
use crate::sym::{BuiltinFn, BuiltinState, BuiltinVar, ConstValue, GlslLimit};
use crate::types::{
    ArraySize, ImageDim, ImageFormat, SampledKind, ScalarTy, StorageAccess, StructDef,
    StructFieldTy, Type, TypeArena, TypeId, VecSize,
};

pub(crate) struct BuiltinContext<'a> {
    pub stage: StageKind,
    pub version: VersionDirective,
    pub extensions: &'a [ExtensionDirective],
    pub span: Span,
    pub glsl_limits: &'a GlslLimits,
    pub gl_in_extent: Option<u32>,
    pub gl_out_extent: Option<u32>,
    pub force_compatibility_builtins: bool,
    pub allow_compute_compatibility_state: bool,
    pub allow_undeclared_extension_builtins: bool,
    pub allow_non_fragment_texture_bias: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BuiltinRestriction {
    ForcedCompatibility,
    ComputeCompatibilityState,
    Extension(&'static str),
    WarnExtension(&'static str),
    NonFragmentBias,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BuiltinAvailability {
    pub restriction: BuiltinRestriction,
    pub allowed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum BuiltinBlock {
    VertexInput,
    VertexOutput,
    FragmentInput,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BuiltinVarInfo {
    pub var: BuiltinVar,
    pub name: &'static str,
    pub ty: TypeId,
    pub const_value: Option<ConstValue>,
    pub writable: bool,
    pub availability: Vec<BuiltinAvailability>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BuiltinParam {
    pub ty: TypeId,
    pub dir: ParamDir,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BuiltinOverload {
    pub builtin: BuiltinFn,
    pub params: Vec<BuiltinParam>,
    pub ret_ty: TypeId,
    pub availability: Vec<BuiltinAvailability>,
}

const ALL_SIZES: [Option<VecSize>; 4] = [
    None,
    Some(VecSize::Two),
    Some(VecSize::Three),
    Some(VecSize::Four),
];
const VEC_SIZES: [VecSize; 3] = [VecSize::Two, VecSize::Three, VecSize::Four];
const SAMPLED_KINDS: [SampledKind; 3] = [SampledKind::Float, SampledKind::Sint, SampledKind::Uint];
const FLOAT_SCALARS: [ScalarTy; 2] = [ScalarTy::F32, ScalarTy::F64];
const INT_SCALARS: [ScalarTy; 2] = [ScalarTy::I32, ScalarTy::U32];
const ARITH_SCALARS: [ScalarTy; 4] = [ScalarTy::F32, ScalarTy::F64, ScalarTy::I32, ScalarTy::U32];
const BITWISE_SCALARS: [ScalarTy; 3] = [ScalarTy::I32, ScalarTy::U32, ScalarTy::Bool];
const ALL_SCALARS: [ScalarTy; 5] = [
    ScalarTy::F32,
    ScalarTy::F64,
    ScalarTy::I32,
    ScalarTy::U32,
    ScalarTy::Bool,
];

const MIPMAPPED_SAMPLERS: [(ImageDim, bool, bool); 7] = [
    (ImageDim::D1, false, true),
    (ImageDim::D2, false, true),
    (ImageDim::D3, false, false),
    (ImageDim::Cube, false, true),
    (ImageDim::D1, true, true),
    (ImageDim::D2, true, true),
    (ImageDim::Cube, true, true),
];

fn gen_ty(types: &mut TypeArena, scalar: ScalarTy, size: Option<VecSize>) -> TypeId {
    match size {
        Some(size) => types.vec(scalar, size),
        None => types.scalar(scalar),
    }
}

fn gvec4(types: &mut TypeArena, kind: SampledKind) -> TypeId {
    types.vec(kind.scalar(), VecSize::Four)
}

fn coord_ty(types: &mut TypeArena, scalar: ScalarTy, comps: u32) -> TypeId {
    gen_ty(types, scalar, VecSize::from_count(comps))
}

fn sampler_ty(
    types: &mut TypeArena,
    dim: ImageDim,
    arrayed: bool,
    multisampled: bool,
    shadow: bool,
    kind: SampledKind,
) -> TypeId {
    types.intern(Type::CombinedSampler {
        dim,
        arrayed,
        multisampled,
        shadow,
        kind,
    })
}

fn image_ty(
    types: &mut TypeArena,
    dim: ImageDim,
    arrayed: bool,
    multisampled: bool,
    kind: SampledKind,
    access: StorageAccess,
) -> TypeId {
    // Built-in image overloads use Unspecified format as a wildcard matched by overload resolution.
    types.intern(Type::Image {
        dim,
        arrayed,
        multisampled,
        kind,
        format: ImageFormat::Unspecified,
        access,
    })
}

fn param_in(ty: TypeId) -> BuiltinParam {
    BuiltinParam {
        ty,
        dir: ParamDir::In,
    }
}

fn param_out(ty: TypeId) -> BuiltinParam {
    BuiltinParam {
        ty,
        dir: ParamDir::Out,
    }
}

fn param_inout(ty: TypeId) -> BuiltinParam {
    BuiltinParam {
        ty,
        dir: ParamDir::InOut,
    }
}

fn overload(builtin: BuiltinFn, params: Vec<BuiltinParam>, ret_ty: TypeId) -> BuiltinOverload {
    BuiltinOverload {
        builtin,
        params,
        ret_ty,
        availability: Vec::new(),
    }
}

fn overload_in(builtin: BuiltinFn, param_tys: &[TypeId], ret_ty: TypeId) -> BuiltinOverload {
    overload(
        builtin,
        param_tys.iter().copied().map(param_in).collect(),
        ret_ty,
    )
}

fn builtin_struct(
    types: &mut TypeArena,
    name: &str,
    fields: Vec<StructFieldTy>,
    is_interface_block: bool,
) -> TypeId {
    types.intern(Type::Struct(StructDef {
        name: Some(name.to_owned()),
        fields,
        layout: None,
        size: 0,
        align: 0,
        is_interface_block,
    }))
}

fn fog_parameters_ty(types: &mut TypeArena) -> TypeId {
    let f32_ty = types.scalar(ScalarTy::F32);
    let vec4_ty = types.vec(ScalarTy::F32, VecSize::Four);
    builtin_struct(
        types,
        "gl_FogParameters",
        vec![
            StructFieldTy::plain("color", vec4_ty),
            StructFieldTy::plain("density", f32_ty),
            StructFieldTy::plain("start", f32_ty),
            StructFieldTy::plain("end", f32_ty),
            StructFieldTy::plain("scale", f32_ty),
        ],
        false,
    )
}

const fn is_desktop_compat(version: VersionDirective) -> bool {
    version.is_compatibility() && !matches!(version.profile, Profile::Es)
}

impl BuiltinContext<'_> {
    fn compat_version(&self) -> VersionDirective {
        VersionDirective {
            profile: Profile::Compatibility,
            ..self.version
        }
    }

    fn forced_compatibility(&self) -> BuiltinAvailability {
        BuiltinAvailability {
            restriction: BuiltinRestriction::ForcedCompatibility,
            allowed: self.force_compatibility_builtins,
        }
    }

    fn non_fragment_bias(&self) -> Option<BuiltinAvailability> {
        (self.stage != StageKind::Fragment).then_some(BuiltinAvailability {
            restriction: BuiltinRestriction::NonFragmentBias,
            allowed: self.allow_non_fragment_texture_bias,
        })
    }
}

const PER_VERTEX_MEMBERS: &[(&str, BuiltinVar)] = &[
    ("gl_Position", BuiltinVar::Position),
    ("gl_PointSize", BuiltinVar::PointSize),
    ("gl_ClipDistance", BuiltinVar::ClipDistance),
    ("gl_CullDistance", BuiltinVar::CullDistance),
];

const COMPAT_PER_VERTEX_MEMBERS: &[(&str, BuiltinVar)] = &[
    ("gl_ClipVertex", BuiltinVar::ClipVertex),
    ("gl_FrontColor", BuiltinVar::FrontColor),
    ("gl_BackColor", BuiltinVar::BackColor),
    ("gl_FrontSecondaryColor", BuiltinVar::FrontSecondaryColor),
    ("gl_BackSecondaryColor", BuiltinVar::BackSecondaryColor),
    ("gl_TexCoord", BuiltinVar::TexCoord),
    ("gl_FogFragCoord", BuiltinVar::FogFragCoord),
];

const PER_FRAGMENT_MEMBERS: &[(&str, BuiltinVar)] = &[
    ("gl_FogFragCoord", BuiltinVar::FogFragCoord),
    ("gl_TexCoord", BuiltinVar::TexCoord),
    ("gl_Color", BuiltinVar::Color),
    ("gl_SecondaryColor", BuiltinVar::SecondaryColor),
];

pub(crate) fn builtin_block_type(
    block: BuiltinBlock,
    ctx: &BuiltinContext<'_>,
    types: &mut TypeArena,
) -> Option<TypeId> {
    let desktop_compat = is_desktop_compat(ctx.version) || ctx.force_compatibility_builtins;
    let (visible, name, members) = match block {
        BuiltinBlock::VertexInput => (
            VarVis::TessOrGeom.is_visible(ctx.stage, ctx.version),
            "gl_PerVertex",
            PER_VERTEX_MEMBERS,
        ),
        BuiltinBlock::VertexOutput => (
            VarVis::VertOut.is_visible(ctx.stage, ctx.version)
                || VarVis::TessControl.is_visible(ctx.stage, ctx.version),
            "gl_PerVertex",
            PER_VERTEX_MEMBERS,
        ),
        BuiltinBlock::FragmentInput => (
            ctx.stage == StageKind::Fragment && desktop_compat,
            "gl_PerFragment",
            PER_FRAGMENT_MEMBERS,
        ),
    };
    if !visible {
        return None;
    }
    // WARN(spec-reading): gl_PerVertex adds the legacy members only for desktop compatibility or its explicit policy exception, GLSL 4.60 §7.1.7
    let extra_members = if block != BuiltinBlock::FragmentInput && desktop_compat {
        COMPAT_PER_VERTEX_MEMBERS
    } else {
        &[]
    };
    let fields = members
        .iter()
        .chain(extra_members)
        .map(|&(name, var)| StructFieldTy::plain(name, builtin_var_type(var, ctx, types)))
        .collect();
    Some(builtin_struct(types, name, fields, true))
}

fn limit_array_size(limit: i32) -> ArraySize {
    ArraySize::Constant(limit.max(0) as u32)
}

const BUILTIN_STATES: &[BuiltinState] = &[
    BuiltinState::DepthRange,
    BuiltinState::NumSamples,
    BuiltinState::NormalScale,
    BuiltinState::ClipPlane,
    BuiltinState::Point,
    BuiltinState::FrontMaterial,
    BuiltinState::BackMaterial,
    BuiltinState::LightSource,
    BuiltinState::LightModel,
    BuiltinState::FrontLightModelProduct,
    BuiltinState::BackLightModelProduct,
    BuiltinState::FrontLightProduct,
    BuiltinState::BackLightProduct,
    BuiltinState::TextureEnvColor,
    BuiltinState::EyePlaneS,
    BuiltinState::EyePlaneT,
    BuiltinState::EyePlaneR,
    BuiltinState::EyePlaneQ,
    BuiltinState::ObjectPlaneS,
    BuiltinState::ObjectPlaneT,
    BuiltinState::ObjectPlaneR,
    BuiltinState::ObjectPlaneQ,
];

fn builtin_state_type(state: BuiltinState, limits: &GlslLimits, types: &mut TypeArena) -> TypeId {
    let float = types.scalar(ScalarTy::F32);
    let vec3 = types.vec(ScalarTy::F32, VecSize::Three);
    let vec4 = types.vec(ScalarTy::F32, VecSize::Four);
    fn state_struct(types: &mut TypeArena, name: &str, fields: &[(&str, TypeId)]) -> TypeId {
        builtin_struct(
            types,
            name,
            fields
                .iter()
                .map(|&(name, ty)| StructFieldTy::plain(name, ty))
                .collect(),
            false,
        )
    }
    // WARN(spec-reading): uniform state is typed independently of target backing, GLSL 4.60 §7.4.
    match state {
        BuiltinState::NumSamples => types.scalar(ScalarTy::I32),
        BuiltinState::NormalScale => float,
        BuiltinState::ClipPlane => types.array(vec4, limit_array_size(limits.max_clip_planes)),
        BuiltinState::TextureEnvColor => {
            types.array(vec4, limit_array_size(limits.max_texture_units))
        }
        BuiltinState::EyePlaneS
        | BuiltinState::EyePlaneT
        | BuiltinState::EyePlaneR
        | BuiltinState::EyePlaneQ
        | BuiltinState::ObjectPlaneS
        | BuiltinState::ObjectPlaneT
        | BuiltinState::ObjectPlaneR
        | BuiltinState::ObjectPlaneQ => {
            types.array(vec4, limit_array_size(limits.max_texture_coords))
        }
        BuiltinState::DepthRange => state_struct(
            types,
            "gl_DepthRangeParameters",
            &[("near", float), ("far", float), ("diff", float)],
        ),
        BuiltinState::Point => state_struct(
            types,
            "gl_PointParameters",
            &[
                ("size", float),
                ("sizeMin", float),
                ("sizeMax", float),
                ("fadeThresholdSize", float),
                ("distanceConstantAttenuation", float),
                ("distanceLinearAttenuation", float),
                ("distanceQuadraticAttenuation", float),
            ],
        ),
        BuiltinState::FrontMaterial | BuiltinState::BackMaterial => state_struct(
            types,
            "gl_MaterialParameters",
            &[
                ("emission", vec4),
                ("ambient", vec4),
                ("diffuse", vec4),
                ("specular", vec4),
                ("shininess", float),
            ],
        ),
        BuiltinState::LightSource => {
            let elem = state_struct(
                types,
                "gl_LightSourceParameters",
                &[
                    ("ambient", vec4),
                    ("diffuse", vec4),
                    ("specular", vec4),
                    ("position", vec4),
                    ("halfVector", vec4),
                    ("spotDirection", vec3),
                    ("spotExponent", float),
                    ("spotCutoff", float),
                    ("spotCosCutoff", float),
                    ("constantAttenuation", float),
                    ("linearAttenuation", float),
                    ("quadraticAttenuation", float),
                ],
            );
            types.array(elem, limit_array_size(limits.max_lights))
        }
        BuiltinState::LightModel => {
            state_struct(types, "gl_LightModelParameters", &[("ambient", vec4)])
        }
        BuiltinState::FrontLightModelProduct | BuiltinState::BackLightModelProduct => {
            state_struct(types, "gl_LightModelProducts", &[("sceneColor", vec4)])
        }
        BuiltinState::FrontLightProduct | BuiltinState::BackLightProduct => {
            let elem = state_struct(
                types,
                "gl_LightProducts",
                &[("ambient", vec4), ("diffuse", vec4), ("specular", vec4)],
            );
            types.array(elem, limit_array_size(limits.max_lights))
        }
    }
}

fn builtin_var_type(var: BuiltinVar, ctx: &BuiltinContext<'_>, types: &mut TypeArena) -> TypeId {
    if var.is_subgroup_mask() {
        return types.vec(ScalarTy::U32, VecSize::Four);
    }

    // WARN(spec-reading): declares both OpenGL and Vulkan vertex and instance indices as signed int, GLSL 4.60 §7.1.1
    match var {
        BuiltinVar::VertexId
        | BuiltinVar::InstanceId
        | BuiltinVar::VertexIndex
        | BuiltinVar::InstanceIndex
        | BuiltinVar::DrawId
        | BuiltinVar::BaseVertex
        | BuiltinVar::BaseInstance
        | BuiltinVar::PrimitiveIdIn
        | BuiltinVar::PrimitiveId
        | BuiltinVar::InvocationId
        | BuiltinVar::Layer
        | BuiltinVar::ViewportIndex
        | BuiltinVar::PatchVerticesIn
        | BuiltinVar::SampleId => types.scalar(ScalarTy::I32),

        BuiltinVar::LocalInvocationIndex
        | BuiltinVar::NumSubgroups
        | BuiltinVar::SubgroupId
        | BuiltinVar::SubgroupSize
        | BuiltinVar::SubgroupInvocationId => types.scalar(ScalarTy::U32),

        BuiltinVar::PointSize
        | BuiltinVar::FogCoord
        | BuiltinVar::FogFragCoord
        | BuiltinVar::FragDepth => types.scalar(ScalarTy::F32),

        BuiltinVar::FrontFacing | BuiltinVar::HelperInvocation => types.scalar(ScalarTy::Bool),

        BuiltinVar::PointCoord | BuiltinVar::SamplePosition => {
            types.vec(ScalarTy::F32, VecSize::Two)
        }

        BuiltinVar::Normal | BuiltinVar::TessCoord => types.vec(ScalarTy::F32, VecSize::Three),

        BuiltinVar::Position
        | BuiltinVar::ClipVertex
        | BuiltinVar::Vertex
        | BuiltinVar::Color
        | BuiltinVar::SecondaryColor
        | BuiltinVar::MultiTexCoord0
        | BuiltinVar::MultiTexCoord1
        | BuiltinVar::MultiTexCoord2
        | BuiltinVar::MultiTexCoord3
        | BuiltinVar::MultiTexCoord4
        | BuiltinVar::MultiTexCoord5
        | BuiltinVar::MultiTexCoord6
        | BuiltinVar::MultiTexCoord7
        | BuiltinVar::FrontColor
        | BuiltinVar::BackColor
        | BuiltinVar::FrontSecondaryColor
        | BuiltinVar::BackSecondaryColor
        | BuiltinVar::FragCoord
        | BuiltinVar::FragColor => types.vec(ScalarTy::F32, VecSize::Four),

        BuiltinVar::Limit(limit) => gen_ty(
            types,
            ScalarTy::I32,
            limit.is_vector().then_some(VecSize::Three),
        ),

        BuiltinVar::State(state) => builtin_state_type(state, ctx.glsl_limits, types),

        BuiltinVar::NumWorkGroups
        | BuiltinVar::WorkGroupSize
        | BuiltinVar::WorkGroupId
        | BuiltinVar::LocalInvocationId
        | BuiltinVar::GlobalInvocationId => types.vec(ScalarTy::U32, VecSize::Three),

        BuiltinVar::SubgroupEqMask
        | BuiltinVar::SubgroupGeMask
        | BuiltinVar::SubgroupGtMask
        | BuiltinVar::SubgroupLeMask
        | BuiltinVar::SubgroupLtMask => unreachable!("subgroup masks are handled above"),

        BuiltinVar::NormalMatrix => types.mat(ScalarTy::F32, VecSize::Three, VecSize::Three),

        BuiltinVar::ModelViewMatrix
        | BuiltinVar::ProjectionMatrix
        | BuiltinVar::ModelViewProjectionMatrix
        | BuiltinVar::ModelViewMatrixInverse
        | BuiltinVar::ProjectionMatrixInverse
        | BuiltinVar::ModelViewProjectionMatrixInverse
        | BuiltinVar::ModelViewMatrixTranspose
        | BuiltinVar::ProjectionMatrixTranspose
        | BuiltinVar::ModelViewProjectionMatrixTranspose
        | BuiltinVar::ModelViewMatrixInverseTranspose
        | BuiltinVar::ProjectionMatrixInverseTranspose
        | BuiltinVar::ModelViewProjectionMatrixInverseTranspose => {
            types.mat(ScalarTy::F32, VecSize::Four, VecSize::Four)
        }

        // WARN(spec-reading): texture matrix arrays reflect the caller limit; actually unsized interfaces below defer sizing to the checker, GLSL 4.60 §§7.1, 7.4.1
        BuiltinVar::TextureMatrix
        | BuiltinVar::TextureMatrixInverse
        | BuiltinVar::TextureMatrixTranspose
        | BuiltinVar::TextureMatrixInverseTranspose => {
            let m4 = types.mat(ScalarTy::F32, VecSize::Four, VecSize::Four);
            types.array(m4, limit_array_size(ctx.glsl_limits.max_texture_coords))
        }

        BuiltinVar::ClipDistance | BuiltinVar::CullDistance => {
            let f32_ty = types.scalar(ScalarTy::F32);
            types.array(f32_ty, ArraySize::Runtime)
        }

        BuiltinVar::TexCoord => {
            let vec4_ty = types.vec(ScalarTy::F32, VecSize::Four);
            types.array(vec4_ty, ArraySize::Runtime)
        }

        BuiltinVar::FragData => {
            let vec4_ty = types.vec(ScalarTy::F32, VecSize::Four);
            types.array(vec4_ty, limit_array_size(ctx.glsl_limits.max_draw_buffers))
        }

        BuiltinVar::TessLevelOuter => {
            let f32_ty = types.scalar(ScalarTy::F32);
            types.array(f32_ty, ArraySize::Constant(4))
        }

        BuiltinVar::TessLevelInner => {
            let f32_ty = types.scalar(ScalarTy::F32);
            types.array(f32_ty, ArraySize::Constant(2))
        }

        BuiltinVar::SampleMaskIn => {
            let i32_ty = types.scalar(ScalarTy::I32);
            let words = (ctx.glsl_limits.max_samples.max(0) as u32).div_ceil(32);
            types.array(i32_ty, ArraySize::Constant(words))
        }

        BuiltinVar::SampleMask => {
            let i32_ty = types.scalar(ScalarTy::I32);
            types.array(i32_ty, ArraySize::Runtime)
        }

        BuiltinVar::Fog => fog_parameters_ty(types),

        BuiltinVar::GlIn | BuiltinVar::GlOut => {
            let (block, extent) = if var == BuiltinVar::GlIn {
                (BuiltinBlock::VertexInput, ctx.gl_in_extent)
            } else {
                (BuiltinBlock::VertexOutput, ctx.gl_out_extent)
            };
            let pv = builtin_block_type(block, ctx, types).expect("visible gl_PerVertex block");
            types.array(pv, extent.map_or(ArraySize::Runtime, ArraySize::Constant))
        }
    }
}

#[derive(Clone, Copy)]
enum VarVis {
    Always,
    DesktopCompat,
    DesktopFragment,
    GraphicsDesktopCompat,
    Vertex,
    VertexDesktopCompat,
    VertexOrFragDesktopCompat,
    VertOut,
    VertOutDesktopCompat,
    GraphicsNoTcs,
    GraphicsNoTcsDesktopCompat,
    TessOrGeom,
    TessControl,
    TessEval,
    TessBoth,
    TessControlOrGeom,
    Geometry,
    GeomOrFrag,
    TessGeomOrFrag,
    Fragment,
    FragmentCompat,
    Compute,
}

#[derive(Clone, Copy)]
enum VarWrite {
    ReadOnly,
    Writable,
    NotFragment,
    GeometryOnly,
    TessControlOnly,
}

impl VarVis {
    fn is_visible(self, stage: StageKind, version: VersionDirective) -> bool {
        // WARN(spec-reading): gates compat vars by profile/version<150 only and exposes GL/Vulkan/subgroup vars across all versions, GLSL 4.60 7.1
        let is_compat = version.is_compatibility();
        let is_desktop_compat = is_desktop_compat(version);
        let is_vert_out = matches!(
            stage,
            StageKind::Vertex | StageKind::TessEvaluation | StageKind::Geometry
        );
        let is_graphics_no_tcs = is_vert_out || stage == StageKind::Fragment;
        match self {
            Self::Always => true,
            Self::DesktopCompat => is_desktop_compat,
            Self::DesktopFragment => stage == StageKind::Fragment && version.profile != Profile::Es,
            Self::GraphicsDesktopCompat => stage != StageKind::Compute && is_desktop_compat,
            Self::Vertex => stage == StageKind::Vertex,
            Self::VertexDesktopCompat => stage == StageKind::Vertex && is_desktop_compat,
            Self::VertexOrFragDesktopCompat => {
                matches!(stage, StageKind::Vertex | StageKind::Fragment) && is_desktop_compat
            }
            Self::VertOut => is_vert_out,
            Self::VertOutDesktopCompat => is_vert_out && is_desktop_compat,
            Self::GraphicsNoTcs => is_graphics_no_tcs,
            Self::GraphicsNoTcsDesktopCompat => is_graphics_no_tcs && is_desktop_compat,
            Self::TessOrGeom => matches!(
                stage,
                StageKind::TessControl | StageKind::TessEvaluation | StageKind::Geometry
            ),
            Self::TessControl => stage == StageKind::TessControl,
            Self::TessEval => stage == StageKind::TessEvaluation,
            Self::TessBoth => matches!(stage, StageKind::TessControl | StageKind::TessEvaluation),
            Self::TessControlOrGeom => {
                matches!(stage, StageKind::TessControl | StageKind::Geometry)
            }
            Self::Geometry => stage == StageKind::Geometry,
            Self::GeomOrFrag => matches!(stage, StageKind::Geometry | StageKind::Fragment),
            Self::TessGeomOrFrag => matches!(
                stage,
                StageKind::TessControl
                    | StageKind::TessEvaluation
                    | StageKind::Geometry
                    | StageKind::Fragment
            ),
            Self::Fragment => stage == StageKind::Fragment,
            Self::FragmentCompat => stage == StageKind::Fragment && is_compat,
            Self::Compute => stage == StageKind::Compute,
        }
    }
}

impl VarWrite {
    fn is_writable(self, stage: StageKind) -> bool {
        match self {
            Self::ReadOnly => false,
            Self::Writable => true,
            Self::NotFragment => stage != StageKind::Fragment,
            Self::GeometryOnly => stage == StageKind::Geometry,
            Self::TessControlOnly => stage == StageKind::TessControl,
        }
    }
}

const BUILTIN_VARS: &[(&str, BuiltinVar, VarVis, VarWrite)] = &[
    (
        "gl_VertexID",
        BuiltinVar::VertexId,
        VarVis::Vertex,
        VarWrite::ReadOnly,
    ),
    (
        "gl_VertexIndex",
        BuiltinVar::VertexIndex,
        VarVis::Vertex,
        VarWrite::ReadOnly,
    ),
    (
        "gl_InstanceID",
        BuiltinVar::InstanceId,
        VarVis::Vertex,
        VarWrite::ReadOnly,
    ),
    (
        "gl_InstanceIndex",
        BuiltinVar::InstanceIndex,
        VarVis::Vertex,
        VarWrite::ReadOnly,
    ),
    (
        "gl_DrawID",
        BuiltinVar::DrawId,
        VarVis::Vertex,
        VarWrite::ReadOnly,
    ),
    (
        "gl_BaseVertex",
        BuiltinVar::BaseVertex,
        VarVis::Vertex,
        VarWrite::ReadOnly,
    ),
    (
        "gl_BaseInstance",
        BuiltinVar::BaseInstance,
        VarVis::Vertex,
        VarWrite::ReadOnly,
    ),
    (
        "gl_Position",
        BuiltinVar::Position,
        VarVis::VertOut,
        VarWrite::Writable,
    ),
    (
        "gl_PointSize",
        BuiltinVar::PointSize,
        VarVis::VertOut,
        VarWrite::Writable,
    ),
    (
        "gl_ClipDistance",
        BuiltinVar::ClipDistance,
        VarVis::GraphicsNoTcs,
        VarWrite::NotFragment,
    ),
    (
        "gl_CullDistance",
        BuiltinVar::CullDistance,
        VarVis::GraphicsNoTcs,
        VarWrite::NotFragment,
    ),
    (
        "gl_ClipVertex",
        BuiltinVar::ClipVertex,
        VarVis::VertOutDesktopCompat,
        VarWrite::Writable,
    ),
    (
        "gl_Vertex",
        BuiltinVar::Vertex,
        VarVis::VertexDesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_Normal",
        BuiltinVar::Normal,
        VarVis::VertexDesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_Color",
        BuiltinVar::Color,
        VarVis::VertexOrFragDesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_SecondaryColor",
        BuiltinVar::SecondaryColor,
        VarVis::VertexOrFragDesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_MultiTexCoord0",
        BuiltinVar::MultiTexCoord0,
        VarVis::VertexDesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_MultiTexCoord1",
        BuiltinVar::MultiTexCoord1,
        VarVis::VertexDesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_MultiTexCoord2",
        BuiltinVar::MultiTexCoord2,
        VarVis::VertexDesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_MultiTexCoord3",
        BuiltinVar::MultiTexCoord3,
        VarVis::VertexDesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_MultiTexCoord4",
        BuiltinVar::MultiTexCoord4,
        VarVis::VertexDesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_MultiTexCoord5",
        BuiltinVar::MultiTexCoord5,
        VarVis::VertexDesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_MultiTexCoord6",
        BuiltinVar::MultiTexCoord6,
        VarVis::VertexDesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_MultiTexCoord7",
        BuiltinVar::MultiTexCoord7,
        VarVis::VertexDesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_FogCoord",
        BuiltinVar::FogCoord,
        VarVis::VertexDesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_FrontColor",
        BuiltinVar::FrontColor,
        VarVis::VertOutDesktopCompat,
        VarWrite::Writable,
    ),
    (
        "gl_BackColor",
        BuiltinVar::BackColor,
        VarVis::VertOutDesktopCompat,
        VarWrite::Writable,
    ),
    (
        "gl_FrontSecondaryColor",
        BuiltinVar::FrontSecondaryColor,
        VarVis::VertOutDesktopCompat,
        VarWrite::Writable,
    ),
    (
        "gl_BackSecondaryColor",
        BuiltinVar::BackSecondaryColor,
        VarVis::VertOutDesktopCompat,
        VarWrite::Writable,
    ),
    (
        "gl_TexCoord",
        BuiltinVar::TexCoord,
        VarVis::GraphicsNoTcsDesktopCompat,
        VarWrite::NotFragment,
    ),
    (
        "gl_FogFragCoord",
        BuiltinVar::FogFragCoord,
        VarVis::GraphicsNoTcsDesktopCompat,
        VarWrite::NotFragment,
    ),
    (
        "gl_ModelViewMatrix",
        BuiltinVar::ModelViewMatrix,
        VarVis::DesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_ProjectionMatrix",
        BuiltinVar::ProjectionMatrix,
        VarVis::DesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_ModelViewProjectionMatrix",
        BuiltinVar::ModelViewProjectionMatrix,
        VarVis::DesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_TextureMatrix",
        BuiltinVar::TextureMatrix,
        VarVis::DesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_NormalMatrix",
        BuiltinVar::NormalMatrix,
        VarVis::DesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_ModelViewMatrixInverse",
        BuiltinVar::ModelViewMatrixInverse,
        VarVis::DesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_ProjectionMatrixInverse",
        BuiltinVar::ProjectionMatrixInverse,
        VarVis::DesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_ModelViewProjectionMatrixInverse",
        BuiltinVar::ModelViewProjectionMatrixInverse,
        VarVis::DesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_TextureMatrixInverse",
        BuiltinVar::TextureMatrixInverse,
        VarVis::DesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_ModelViewMatrixTranspose",
        BuiltinVar::ModelViewMatrixTranspose,
        VarVis::DesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_ProjectionMatrixTranspose",
        BuiltinVar::ProjectionMatrixTranspose,
        VarVis::DesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_ModelViewProjectionMatrixTranspose",
        BuiltinVar::ModelViewProjectionMatrixTranspose,
        VarVis::DesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_TextureMatrixTranspose",
        BuiltinVar::TextureMatrixTranspose,
        VarVis::DesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_ModelViewMatrixInverseTranspose",
        BuiltinVar::ModelViewMatrixInverseTranspose,
        VarVis::DesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_ProjectionMatrixInverseTranspose",
        BuiltinVar::ProjectionMatrixInverseTranspose,
        VarVis::DesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_ModelViewProjectionMatrixInverseTranspose",
        BuiltinVar::ModelViewProjectionMatrixInverseTranspose,
        VarVis::DesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_TextureMatrixInverseTranspose",
        BuiltinVar::TextureMatrixInverseTranspose,
        VarVis::DesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_Fog",
        BuiltinVar::Fog,
        VarVis::DesktopCompat,
        VarWrite::ReadOnly,
    ),
    (
        "gl_in",
        BuiltinVar::GlIn,
        VarVis::TessOrGeom,
        VarWrite::ReadOnly,
    ),
    (
        "gl_out",
        BuiltinVar::GlOut,
        VarVis::TessControl,
        VarWrite::Writable,
    ),
    (
        "gl_PrimitiveIDIn",
        BuiltinVar::PrimitiveIdIn,
        VarVis::Geometry,
        VarWrite::ReadOnly,
    ),
    (
        "gl_PrimitiveID",
        BuiltinVar::PrimitiveId,
        VarVis::TessGeomOrFrag,
        VarWrite::GeometryOnly,
    ),
    (
        "gl_InvocationID",
        BuiltinVar::InvocationId,
        VarVis::TessControlOrGeom,
        VarWrite::ReadOnly,
    ),
    (
        "gl_Layer",
        BuiltinVar::Layer,
        VarVis::GeomOrFrag,
        VarWrite::GeometryOnly,
    ),
    (
        "gl_ViewportIndex",
        BuiltinVar::ViewportIndex,
        VarVis::GeomOrFrag,
        VarWrite::GeometryOnly,
    ),
    (
        "gl_PatchVerticesIn",
        BuiltinVar::PatchVerticesIn,
        VarVis::TessBoth,
        VarWrite::ReadOnly,
    ),
    (
        "gl_TessLevelOuter",
        BuiltinVar::TessLevelOuter,
        VarVis::TessBoth,
        VarWrite::TessControlOnly,
    ),
    (
        "gl_TessLevelInner",
        BuiltinVar::TessLevelInner,
        VarVis::TessBoth,
        VarWrite::TessControlOnly,
    ),
    (
        "gl_TessCoord",
        BuiltinVar::TessCoord,
        VarVis::TessEval,
        VarWrite::ReadOnly,
    ),
    (
        "gl_FragCoord",
        BuiltinVar::FragCoord,
        VarVis::Fragment,
        VarWrite::ReadOnly,
    ),
    (
        "gl_FrontFacing",
        BuiltinVar::FrontFacing,
        VarVis::Fragment,
        VarWrite::ReadOnly,
    ),
    (
        "gl_PointCoord",
        BuiltinVar::PointCoord,
        VarVis::Fragment,
        VarWrite::ReadOnly,
    ),
    (
        "gl_SampleID",
        BuiltinVar::SampleId,
        VarVis::Fragment,
        VarWrite::ReadOnly,
    ),
    (
        "gl_SamplePosition",
        BuiltinVar::SamplePosition,
        VarVis::Fragment,
        VarWrite::ReadOnly,
    ),
    (
        "gl_SampleMaskIn",
        BuiltinVar::SampleMaskIn,
        VarVis::Fragment,
        VarWrite::ReadOnly,
    ),
    (
        "gl_SampleMask",
        BuiltinVar::SampleMask,
        VarVis::Fragment,
        VarWrite::Writable,
    ),
    (
        "gl_FragDepth",
        BuiltinVar::FragDepth,
        VarVis::Fragment,
        VarWrite::Writable,
    ),
    (
        "gl_FragColor",
        BuiltinVar::FragColor,
        VarVis::FragmentCompat,
        VarWrite::Writable,
    ),
    (
        "gl_FragData",
        BuiltinVar::FragData,
        VarVis::FragmentCompat,
        VarWrite::Writable,
    ),
    (
        "gl_HelperInvocation",
        BuiltinVar::HelperInvocation,
        VarVis::Fragment,
        VarWrite::ReadOnly,
    ),
    (
        "gl_NumWorkGroups",
        BuiltinVar::NumWorkGroups,
        VarVis::Compute,
        VarWrite::ReadOnly,
    ),
    (
        "gl_WorkGroupSize",
        BuiltinVar::WorkGroupSize,
        VarVis::Compute,
        VarWrite::ReadOnly,
    ),
    (
        "gl_WorkGroupID",
        BuiltinVar::WorkGroupId,
        VarVis::Compute,
        VarWrite::ReadOnly,
    ),
    (
        "gl_LocalInvocationID",
        BuiltinVar::LocalInvocationId,
        VarVis::Compute,
        VarWrite::ReadOnly,
    ),
    (
        "gl_GlobalInvocationID",
        BuiltinVar::GlobalInvocationId,
        VarVis::Compute,
        VarWrite::ReadOnly,
    ),
    (
        "gl_LocalInvocationIndex",
        BuiltinVar::LocalInvocationIndex,
        VarVis::Compute,
        VarWrite::ReadOnly,
    ),
    (
        "gl_NumSubgroups",
        BuiltinVar::NumSubgroups,
        VarVis::Compute,
        VarWrite::ReadOnly,
    ),
    (
        "gl_SubgroupID",
        BuiltinVar::SubgroupId,
        VarVis::Compute,
        VarWrite::ReadOnly,
    ),
    (
        "gl_SubgroupSize",
        BuiltinVar::SubgroupSize,
        VarVis::Always,
        VarWrite::ReadOnly,
    ),
    (
        "gl_SubgroupInvocationID",
        BuiltinVar::SubgroupInvocationId,
        VarVis::Always,
        VarWrite::ReadOnly,
    ),
    (
        "gl_SubgroupEqMask",
        BuiltinVar::SubgroupEqMask,
        VarVis::Always,
        VarWrite::ReadOnly,
    ),
    (
        "gl_SubgroupGeMask",
        BuiltinVar::SubgroupGeMask,
        VarVis::Always,
        VarWrite::ReadOnly,
    ),
    (
        "gl_SubgroupGtMask",
        BuiltinVar::SubgroupGtMask,
        VarVis::Always,
        VarWrite::ReadOnly,
    ),
    (
        "gl_SubgroupLeMask",
        BuiltinVar::SubgroupLeMask,
        VarVis::Always,
        VarWrite::ReadOnly,
    ),
    (
        "gl_SubgroupLtMask",
        BuiltinVar::SubgroupLtMask,
        VarVis::Always,
        VarWrite::ReadOnly,
    ),
];

const SUBGROUP_BASIC: &str = "GL_KHR_shader_subgroup_basic";
const SUBGROUP_VOTE: &str = "GL_KHR_shader_subgroup_vote";
const SUBGROUP_ARITHMETIC: &str = "GL_KHR_shader_subgroup_arithmetic";
const SUBGROUP_BALLOT: &str = "GL_KHR_shader_subgroup_ballot";
const SUBGROUP_SHUFFLE: &str = "GL_KHR_shader_subgroup_shuffle";
const SUBGROUP_SHUFFLE_RELATIVE: &str = "GL_KHR_shader_subgroup_shuffle_relative";
const SUBGROUP_QUAD: &str = "GL_KHR_shader_subgroup_quad";
const TRINARY_MINMAX: &str = "GL_AMD_shader_trinary_minmax";
const GPU_SHADER4: &str = "GL_EXT_gpu_shader4";

fn extension_behavior(ctx: &BuiltinContext<'_>, name: &str) -> ExtensionBehavior {
    ctx.extensions
        .iter()
        .filter(|directive| {
            directive.span.start < ctx.span.start
                && (directive.name == name || directive.name == "all")
        })
        .max_by_key(|directive| directive.span.start)
        .map_or(ExtensionBehavior::Disable, |directive| directive.behavior)
}

fn extension_availability(
    ctx: &BuiltinContext<'_>,
    extension: &'static str,
) -> Option<BuiltinAvailability> {
    let mut behavior = extension_behavior(ctx, extension);
    // WARN(spec-reading): individual KHR subgroup feature directives imply basic; the umbrella name is not a feature directive.
    if extension == SUBGROUP_BASIC
        && matches!(
            behavior,
            ExtensionBehavior::Warn | ExtensionBehavior::Disable
        )
    {
        for feature in [
            SUBGROUP_VOTE,
            SUBGROUP_ARITHMETIC,
            SUBGROUP_BALLOT,
            SUBGROUP_SHUFFLE,
            SUBGROUP_SHUFFLE_RELATIVE,
            SUBGROUP_QUAD,
            "GL_KHR_shader_subgroup_clustered",
        ] {
            match extension_behavior(ctx, feature) {
                ExtensionBehavior::Enable | ExtensionBehavior::Require => return None,
                ExtensionBehavior::Warn => behavior = ExtensionBehavior::Warn,
                ExtensionBehavior::Disable => (),
            }
        }
    }
    match behavior {
        ExtensionBehavior::Enable | ExtensionBehavior::Require => None,
        ExtensionBehavior::Warn => Some(BuiltinAvailability {
            restriction: BuiltinRestriction::WarnExtension(extension),
            allowed: true,
        }),
        ExtensionBehavior::Disable => Some(BuiltinAvailability {
            restriction: BuiltinRestriction::Extension(extension),
            allowed: ctx.allow_undeclared_extension_builtins,
        }),
    }
}

fn annotate_overloads(
    overloads: &mut [BuiltinOverload],
    availability: Option<BuiltinAvailability>,
) {
    if let Some(availability) = availability {
        for overload in overloads {
            overload.availability.insert(0, availability);
        }
    }
}

fn limit_visibility(limit: GlslLimit) -> VarVis {
    match limit {
        GlslLimit::MaxTextureUnits
        | GlslLimit::MaxTextureCoords
        | GlslLimit::MaxClipPlanes
        | GlslLimit::MaxVaryingFloats => VarVis::DesktopCompat,
        _ => VarVis::Always,
    }
}

pub(crate) fn lookup_builtin_var(
    name: &str,
    ctx: &BuiltinContext<'_>,
    types: &mut TypeArena,
) -> Option<BuiltinVarInfo> {
    if !name.starts_with("gl_") {
        return None;
    }

    // WARN(spec-reading): §7.3 constants are typed, read-only caller data; the four §7.3.1 limits use compatibility visibility.
    let declaration = || {
        GlslLimit::ALL
            .iter()
            .copied()
            .find(|limit| limit.name() == name)
            .map(|limit| {
                (
                    limit.name(),
                    BuiltinVar::Limit(limit),
                    limit_visibility(limit),
                    VarWrite::ReadOnly,
                )
            })
            .or_else(|| {
                BUILTIN_STATES
                    .iter()
                    .copied()
                    .find(|state| state.name() == name)
                    .map(|state| {
                        let vis = match state {
                            BuiltinState::DepthRange | BuiltinState::NumSamples => {
                                VarVis::DesktopFragment
                            }
                            _ => VarVis::GraphicsDesktopCompat,
                        };
                        (
                            state.name(),
                            BuiltinVar::State(state),
                            vis,
                            VarWrite::ReadOnly,
                        )
                    })
            })
    };
    let (canonical, var, vis, write) = BUILTIN_VARS
        .iter()
        .copied()
        .find(|(canonical, ..)| *canonical == name)
        .or_else(declaration)?;
    let mut availability = Vec::new();
    if !vis.is_visible(ctx.stage, ctx.version) {
        if matches!(vis, VarVis::DesktopFragment)
            || !vis.is_visible(ctx.stage, ctx.compat_version())
        {
            return None;
        }
        availability.push(ctx.forced_compatibility());
    }
    if ctx.stage == StageKind::Compute
        && matches!(vis, VarVis::DesktopCompat)
        && !matches!(var, BuiltinVar::Limit(_))
    {
        availability.push(BuiltinAvailability {
            restriction: BuiltinRestriction::ComputeCompatibilityState,
            allowed: ctx.allow_compute_compatibility_state,
        });
    }
    let extension = match var {
        BuiltinVar::NumSubgroups
        | BuiltinVar::SubgroupId
        | BuiltinVar::SubgroupSize
        | BuiltinVar::SubgroupInvocationId => Some(SUBGROUP_BASIC),
        var if var.is_subgroup_mask() => Some(SUBGROUP_BALLOT),
        _ => None,
    };
    availability.extend(extension.and_then(|extension| extension_availability(ctx, extension)));

    let ty = builtin_var_type(var, ctx, types);
    let const_value = match var {
        BuiltinVar::Limit(limit) => Some(ctx.glsl_limits.value(limit, ty)),
        _ => None,
    };
    Some(BuiltinVarInfo {
        var,
        name: canonical,
        ty,
        const_value,
        writable: write.is_writable(ctx.stage),
        availability,
    })
}

fn push_gen_unary(
    out: &mut Vec<BuiltinOverload>,
    builtin: BuiltinFn,
    scalars: &[ScalarTy],
    types: &mut TypeArena,
) {
    for &scalar in scalars {
        for size in ALL_SIZES {
            let ty = gen_ty(types, scalar, size);
            out.push(overload_in(builtin, &[ty], ty));
        }
    }
}

fn push_gen_unary_to(
    out: &mut Vec<BuiltinOverload>,
    builtin: BuiltinFn,
    src_scalars: &[ScalarTy],
    ret_scalar: ScalarTy,
    types: &mut TypeArena,
) {
    for &scalar in src_scalars {
        for size in ALL_SIZES {
            let arg = gen_ty(types, scalar, size);
            let ret = gen_ty(types, ret_scalar, size);
            out.push(overload_in(builtin, &[arg], ret));
        }
    }
}

fn push_gen_binary(
    out: &mut Vec<BuiltinOverload>,
    builtin: BuiltinFn,
    scalars: &[ScalarTy],
    types: &mut TypeArena,
) {
    for &scalar in scalars {
        for size in ALL_SIZES {
            let ty = gen_ty(types, scalar, size);
            out.push(overload_in(builtin, &[ty, ty], ty));
        }
    }
}

fn push_gen_binary_splat(
    out: &mut Vec<BuiltinOverload>,
    builtin: BuiltinFn,
    scalars: &[ScalarTy],
    scalar_on_lhs: bool,
    types: &mut TypeArena,
) {
    for &scalar in scalars {
        let sc = types.scalar(scalar);
        out.push(overload_in(builtin, &[sc, sc], sc));
        for size in VEC_SIZES {
            let v = types.vec(scalar, size);
            out.push(overload_in(builtin, &[v, v], v));
            let splat = if scalar_on_lhs { [sc, v] } else { [v, sc] };
            out.push(overload_in(builtin, &splat, v));
        }
    }
}

fn push_gen_ternary(
    out: &mut Vec<BuiltinOverload>,
    builtin: BuiltinFn,
    scalars: &[ScalarTy],
    types: &mut TypeArena,
) {
    for &scalar in scalars {
        for size in ALL_SIZES {
            let ty = gen_ty(types, scalar, size);
            out.push(overload_in(builtin, &[ty, ty, ty], ty));
        }
    }
}

fn push_gen_ternary_splat(
    out: &mut Vec<BuiltinOverload>,
    builtin: BuiltinFn,
    scalars: &[ScalarTy],
    scalar_slots: [bool; 3],
    types: &mut TypeArena,
) {
    for &scalar in scalars {
        let sc = types.scalar(scalar);
        out.push(overload_in(builtin, &[sc, sc, sc], sc));
        for size in VEC_SIZES {
            let v = types.vec(scalar, size);
            out.push(overload_in(builtin, &[v, v, v], v));
            let splat = [
                if scalar_slots[0] { sc } else { v },
                if scalar_slots[1] { sc } else { v },
                if scalar_slots[2] { sc } else { v },
            ];
            out.push(overload_in(builtin, &splat, v));
        }
    }
}

fn push_gen_with_tail(
    out: &mut Vec<BuiltinOverload>,
    builtin: BuiltinFn,
    scalars: &[ScalarTy],
    tail: &[TypeId],
    types: &mut TypeArena,
) {
    for &scalar in scalars {
        for size in ALL_SIZES {
            let ty = gen_ty(types, scalar, size);
            let mut params = Vec::with_capacity(1 + tail.len());
            params.push(ty);
            params.extend_from_slice(tail);
            out.push(overload_in(builtin, &params, ty));
        }
    }
}

fn push_gen_to_scalar(
    out: &mut Vec<BuiltinOverload>,
    builtin: BuiltinFn,
    scalars: &[ScalarTy],
    binary: bool,
    types: &mut TypeArena,
) {
    for &scalar in scalars {
        let sc = types.scalar(scalar);
        for size in ALL_SIZES {
            let arg = gen_ty(types, scalar, size);
            let params: &[TypeId] = if binary { &[arg, arg] } else { &[arg] };
            out.push(overload_in(builtin, params, sc));
        }
    }
}

fn push_vec_relational(
    out: &mut Vec<BuiltinOverload>,
    builtin: BuiltinFn,
    scalars: &[ScalarTy],
    types: &mut TypeArena,
) {
    for &scalar in scalars {
        for size in VEC_SIZES {
            let arg = types.vec(scalar, size);
            let ret = types.vec(ScalarTy::Bool, size);
            out.push(overload_in(builtin, &[arg, arg], ret));
        }
    }
}

fn push_mul_extended(
    out: &mut Vec<BuiltinOverload>,
    builtin: BuiltinFn,
    scalar: ScalarTy,
    types: &mut TypeArena,
) {
    let void = types.void();
    for size in ALL_SIZES {
        let ty = gen_ty(types, scalar, size);
        out.push(overload(
            builtin,
            vec![param_in(ty), param_in(ty), param_out(ty), param_out(ty)],
            void,
        ));
    }
}

#[derive(Clone, Copy)]
struct SizeShape {
    dim: ImageDim,
    arrayed: bool,
    multi: bool,
    has_shadow: bool,
    has_lod: bool,
}

fn push_size_for_shape(
    out: &mut Vec<BuiltinOverload>,
    builtin: BuiltinFn,
    shape: SizeShape,
    types: &mut TypeArena,
) {
    let i32_ty = types.scalar(ScalarTy::I32);
    let ret = coord_ty(
        types,
        ScalarTy::I32,
        shape.dim.size_components() + u32::from(shape.arrayed),
    );
    for kind in SAMPLED_KINDS {
        let smp = sampler_ty(types, shape.dim, shape.arrayed, shape.multi, false, kind);
        let params: &[TypeId] = if shape.has_lod {
            &[smp, i32_ty]
        } else {
            &[smp]
        };
        out.push(overload_in(builtin, params, ret));
    }
    if shape.has_shadow {
        let smp = sampler_ty(
            types,
            shape.dim,
            shape.arrayed,
            shape.multi,
            true,
            SampledKind::Float,
        );
        let params: &[TypeId] = if shape.has_lod {
            &[smp, i32_ty]
        } else {
            &[smp]
        };
        out.push(overload_in(builtin, params, ret));
    }
}

fn push_texture_size(out: &mut Vec<BuiltinOverload>, types: &mut TypeArena) {
    const SHAPES: [(ImageDim, bool, bool, bool, bool); 11] = [
        (ImageDim::D1, false, false, true, true),
        (ImageDim::D2, false, false, true, true),
        (ImageDim::D3, false, false, false, true),
        (ImageDim::Cube, false, false, true, true),
        (ImageDim::Rect, false, false, true, false),
        (ImageDim::D1, true, false, true, true),
        (ImageDim::D2, true, false, true, true),
        (ImageDim::Cube, true, false, true, true),
        (ImageDim::Buffer, false, false, false, false),
        (ImageDim::D2, false, true, false, false),
        (ImageDim::D2, true, true, false, false),
    ];
    for (dim, arrayed, multi, has_shadow, has_lod) in SHAPES {
        push_size_for_shape(
            out,
            BuiltinFn::TextureSize,
            SizeShape {
                dim,
                arrayed,
                multi,
                has_shadow,
                has_lod,
            },
            types,
        );
    }
}

fn push_texture_query_lod(out: &mut Vec<BuiltinOverload>, types: &mut TypeArena) {
    let vec2_ty = types.vec(ScalarTy::F32, VecSize::Two);
    for (dim, arrayed, has_shadow) in MIPMAPPED_SAMPLERS {
        let p = coord_ty(types, ScalarTy::F32, dim.coord_components());
        for kind in SAMPLED_KINDS {
            let smp = sampler_ty(types, dim, arrayed, false, false, kind);
            out.push(overload_in(BuiltinFn::TextureQueryLod, &[smp, p], vec2_ty));
        }
        if has_shadow {
            let smp = sampler_ty(types, dim, arrayed, false, true, SampledKind::Float);
            out.push(overload_in(BuiltinFn::TextureQueryLod, &[smp, p], vec2_ty));
        }
    }
}

fn push_texture_query_levels(out: &mut Vec<BuiltinOverload>, types: &mut TypeArena) {
    let i32_ty = types.scalar(ScalarTy::I32);
    for (dim, arrayed, has_shadow) in MIPMAPPED_SAMPLERS {
        for kind in SAMPLED_KINDS {
            let smp = sampler_ty(types, dim, arrayed, false, false, kind);
            out.push(overload_in(BuiltinFn::TextureQueryLevels, &[smp], i32_ty));
        }
        if has_shadow {
            let smp = sampler_ty(types, dim, arrayed, false, true, SampledKind::Float);
            out.push(overload_in(BuiltinFn::TextureQueryLevels, &[smp], i32_ty));
        }
    }
}

fn push_texture_samples(out: &mut Vec<BuiltinOverload>, types: &mut TypeArena) {
    let i32_ty = types.scalar(ScalarTy::I32);
    for arrayed in [false, true] {
        for kind in SAMPLED_KINDS {
            let smp = sampler_ty(types, ImageDim::D2, arrayed, true, false, kind);
            out.push(overload_in(BuiltinFn::TextureSamples, &[smp], i32_ty));
        }
    }
}

#[derive(Clone, Copy)]
enum SampleMode {
    Normal,
    Offset,
    Lod,
    LodOffset,
    Grad,
    GradOffset,
}

impl SampleMode {
    const fn has_offset(self) -> bool {
        matches!(self, Self::Offset | Self::LodOffset | Self::GradOffset)
    }

    const fn has_lod(self) -> bool {
        matches!(self, Self::Lod | Self::LodOffset)
    }

    const fn has_grad(self) -> bool {
        matches!(self, Self::Grad | Self::GradOffset)
    }

    const fn allows_bias(self) -> bool {
        matches!(self, Self::Normal | Self::Offset)
    }
}

#[derive(Clone, Copy)]
struct SampleTarget {
    smp: TypeId,
    p: TypeId,
    extra_cmp: bool,
    dim: ImageDim,
    can_bias: bool,
    ret: TypeId,
}

fn push_biased_overload(
    out: &mut Vec<BuiltinOverload>,
    builtin: BuiltinFn,
    mut params: Vec<TypeId>,
    bias_ty: TypeId,
    ret_ty: TypeId,
    bias: Option<BuiltinAvailability>,
) {
    params.push(bias_ty);
    let mut overload = overload_in(builtin, &params, ret_ty);
    overload.availability.extend(bias);
    out.push(overload);
}

fn push_sample_variant(
    out: &mut Vec<BuiltinOverload>,
    builtin: BuiltinFn,
    mode: SampleMode,
    target: SampleTarget,
    bias: Option<BuiltinAvailability>,
    types: &mut TypeArena,
) {
    let f32_ty = types.scalar(ScalarTy::F32);
    let go_comps = target.dim.coord_components();
    let mut params = vec![target.smp, target.p];
    if target.extra_cmp {
        params.push(f32_ty);
    }
    if mode.has_lod() {
        params.push(f32_ty);
    } else if mode.has_grad() {
        let grad = coord_ty(types, ScalarTy::F32, go_comps);
        params.push(grad);
        params.push(grad);
    }
    if mode.has_offset() {
        params.push(coord_ty(types, ScalarTy::I32, go_comps));
    }
    out.push(overload_in(builtin, &params, target.ret));
    // WARN(spec-reading): retains optional non-fragment texture bias candidates with policy metadata, GLSL 4.60 8.9.2
    if mode.allows_bias() && target.can_bias {
        push_biased_overload(out, builtin, params, f32_ty, target.ret, bias);
    }
}

fn push_texture_sample(
    out: &mut Vec<BuiltinOverload>,
    builtin: BuiltinFn,
    mode: SampleMode,
    bias: Option<BuiltinAvailability>,
    types: &mut TypeArena,
) {
    let f32_ty = types.scalar(ScalarTy::F32);
    const COLOR_SHAPES: [(ImageDim, bool, bool); 8] = [
        (ImageDim::D1, false, true),
        (ImageDim::D2, false, true),
        (ImageDim::D3, false, true),
        (ImageDim::Cube, false, true),
        (ImageDim::Rect, false, false),
        (ImageDim::D1, true, true),
        (ImageDim::D2, true, true),
        (ImageDim::Cube, true, true),
    ];

    for (dim, arrayed, has_mipmaps) in COLOR_SHAPES {
        if (mode.has_offset() && dim == ImageDim::Cube) || (mode.has_lod() && !has_mipmaps) {
            continue;
        }
        let p = coord_ty(
            types,
            ScalarTy::F32,
            dim.coord_components() + u32::from(arrayed),
        );
        for kind in SAMPLED_KINDS {
            let smp = sampler_ty(types, dim, arrayed, false, false, kind);
            let ret = gvec4(types, kind);
            push_sample_variant(
                out,
                builtin,
                mode,
                SampleTarget {
                    smp,
                    p,
                    extra_cmp: false,
                    dim,
                    can_bias: has_mipmaps,
                    ret,
                },
                bias,
                types,
            );
        }
    }

    const SHADOW_SHAPES: [(ImageDim, bool, bool, bool, bool, bool, bool); 7] = [
        (ImageDim::D1, false, true, true, true, true, false),
        (ImageDim::D2, false, true, true, true, true, false),
        (ImageDim::Cube, false, true, false, false, true, false),
        (ImageDim::Rect, false, false, false, true, true, false),
        (ImageDim::D1, true, true, true, true, true, false),
        (ImageDim::D2, true, false, false, true, true, false),
        (ImageDim::Cube, true, false, false, false, false, true),
    ];

    for (dim, arrayed, can_bias, can_lod, can_offset, can_grad, extra_cmp) in SHADOW_SHAPES {
        if (mode.has_lod() && !can_lod)
            || (mode.has_offset() && !can_offset)
            || (mode.has_grad() && !can_grad)
        {
            continue;
        }
        let p_comps = if dim == ImageDim::D1 && !arrayed {
            3
        } else {
            (dim.coord_components() + u32::from(arrayed) + 1).min(4)
        };
        let smp = sampler_ty(types, dim, arrayed, false, true, SampledKind::Float);
        let p = coord_ty(types, ScalarTy::F32, p_comps);
        push_sample_variant(
            out,
            builtin,
            mode,
            SampleTarget {
                smp,
                p,
                extra_cmp,
                dim,
                can_bias,
                ret: f32_ty,
            },
            bias,
            types,
        );
    }
}

fn push_texture_proj(
    out: &mut Vec<BuiltinOverload>,
    builtin: BuiltinFn,
    mode: SampleMode,
    bias: Option<BuiltinAvailability>,
    types: &mut TypeArena,
) {
    let f32_ty = types.scalar(ScalarTy::F32);
    const COLOR_PROJ: [(ImageDim, u32, bool); 7] = [
        (ImageDim::D1, 2, true),
        (ImageDim::D1, 4, true),
        (ImageDim::D2, 3, true),
        (ImageDim::D2, 4, true),
        (ImageDim::D3, 4, true),
        (ImageDim::Rect, 3, false),
        (ImageDim::Rect, 4, false),
    ];

    for (dim, p_comps, has_mipmaps) in COLOR_PROJ {
        if mode.has_lod() && !has_mipmaps {
            continue;
        }
        let p = coord_ty(types, ScalarTy::F32, p_comps);
        for kind in SAMPLED_KINDS {
            let smp = sampler_ty(types, dim, false, false, false, kind);
            let ret = gvec4(types, kind);
            push_sample_variant(
                out,
                builtin,
                mode,
                SampleTarget {
                    smp,
                    p,
                    extra_cmp: false,
                    dim,
                    can_bias: has_mipmaps,
                    ret,
                },
                bias,
                types,
            );
        }
    }

    const SHADOW_PROJ: [(ImageDim, bool); 3] = [
        (ImageDim::D1, true),
        (ImageDim::D2, true),
        (ImageDim::Rect, false),
    ];
    let vec4_ty = types.vec(ScalarTy::F32, VecSize::Four);
    for (dim, has_mipmaps) in SHADOW_PROJ {
        if mode.has_lod() && !has_mipmaps {
            continue;
        }
        let smp = sampler_ty(types, dim, false, false, true, SampledKind::Float);
        push_sample_variant(
            out,
            builtin,
            mode,
            SampleTarget {
                smp,
                p: vec4_ty,
                extra_cmp: false,
                dim,
                can_bias: has_mipmaps,
                ret: f32_ty,
            },
            bias,
            types,
        );
    }
}

fn push_texel_fetch(
    out: &mut Vec<BuiltinOverload>,
    builtin: BuiltinFn,
    with_offset: bool,
    filter: Option<(ImageDim, bool)>,
    types: &mut TypeArena,
) {
    let i32_ty = types.scalar(ScalarTy::I32);
    const SHAPES: [(ImageDim, bool, bool, bool, bool); 9] = [
        (ImageDim::D1, false, false, true, true),
        (ImageDim::D2, false, false, true, true),
        (ImageDim::D3, false, false, true, true),
        (ImageDim::Rect, false, false, false, true),
        (ImageDim::D1, true, false, true, true),
        (ImageDim::D2, true, false, true, true),
        (ImageDim::Buffer, false, false, false, false),
        (ImageDim::D2, false, true, true, false),
        (ImageDim::D2, true, true, true, false),
    ];

    for (dim, arrayed, multi, has_third, supports_offset) in SHAPES {
        if with_offset && !supports_offset {
            continue;
        }
        if let Some((f_dim, f_arr)) = filter
            && (dim != f_dim || arrayed != f_arr || multi)
        {
            continue;
        }
        let p = coord_ty(
            types,
            ScalarTy::I32,
            dim.coord_components() + u32::from(arrayed),
        );
        let offset = coord_ty(types, ScalarTy::I32, dim.coord_components());
        for kind in SAMPLED_KINDS {
            let smp = sampler_ty(types, dim, arrayed, multi, false, kind);
            let ret = gvec4(types, kind);
            let mut params = vec![smp, p];
            if has_third {
                params.push(i32_ty);
            }
            if with_offset {
                params.push(offset);
            }
            out.push(overload_in(builtin, &params, ret));
        }
    }
}

#[derive(Clone, Copy)]
enum GatherMode {
    Plain,
    Offset,
    Offsets,
}

fn push_texture_gather(
    out: &mut Vec<BuiltinOverload>,
    builtin: BuiltinFn,
    mode: GatherMode,
    types: &mut TypeArena,
) {
    let f32_ty = types.scalar(ScalarTy::F32);
    let i32_ty = types.scalar(ScalarTy::I32);
    let ivec2_ty = types.vec(ScalarTy::I32, VecSize::Two);
    let offset_param = match mode {
        GatherMode::Plain => None,
        GatherMode::Offset => Some(ivec2_ty),
        GatherMode::Offsets => Some(types.array(ivec2_ty, ArraySize::Constant(4))),
    };
    let vec4_ty = types.vec(ScalarTy::F32, VecSize::Four);

    const SHAPES: [(ImageDim, bool, bool); 5] = [
        (ImageDim::D2, false, true),
        (ImageDim::D2, true, true),
        (ImageDim::Cube, false, false),
        (ImageDim::Cube, true, false),
        (ImageDim::Rect, false, true),
    ];

    for (dim, arrayed, supports_offset) in SHAPES {
        if offset_param.is_some() && !supports_offset {
            continue;
        }
        let p = coord_ty(
            types,
            ScalarTy::F32,
            dim.coord_components() + u32::from(arrayed),
        );

        for kind in SAMPLED_KINDS {
            let smp = sampler_ty(types, dim, arrayed, false, false, kind);
            let ret = gvec4(types, kind);
            let mut params = vec![smp, p];
            if let Some(off) = offset_param {
                params.push(off);
            }
            out.push(overload_in(builtin, &params, ret));
            let mut with_comp = params;
            with_comp.push(i32_ty);
            out.push(overload_in(builtin, &with_comp, ret));
        }

        let shadow_smp = sampler_ty(types, dim, arrayed, false, true, SampledKind::Float);
        let mut params = vec![shadow_smp, p, f32_ty];
        if let Some(off) = offset_param {
            params.push(off);
        }
        out.push(overload_in(builtin, &params, vec4_ty));
    }
}

#[derive(Clone, Copy)]
struct LegacyColorSpec {
    builtin: BuiltinFn,
    dim: ImageDim,
    p_comps: &'static [u32],
    has_bias: bool,
    has_lod: bool,
    grad_comps: Option<u32>,
}

#[derive(Clone, Copy)]
struct LegacyShadowSpec {
    builtin: BuiltinFn,
    dim: ImageDim,
    p_comps: u32,
    has_bias: bool,
    has_lod: bool,
}

fn push_legacy_color(
    out: &mut Vec<BuiltinOverload>,
    spec: LegacyColorSpec,
    bias: Option<BuiltinAvailability>,
    types: &mut TypeArena,
) {
    let f32_ty = types.scalar(ScalarTy::F32);
    for kind in SAMPLED_KINDS {
        let smp = sampler_ty(types, spec.dim, false, false, false, kind);
        let ret = gvec4(types, kind);
        for &p_comps in spec.p_comps {
            let p = coord_ty(types, ScalarTy::F32, p_comps);
            let mut params = vec![smp, p];
            if spec.has_lod {
                params.push(f32_ty);
            }
            if let Some(gc) = spec.grad_comps {
                let g = coord_ty(types, ScalarTy::F32, gc);
                params.push(g);
                params.push(g);
            }
            out.push(overload_in(spec.builtin, &params, ret));
            if spec.has_bias {
                push_biased_overload(out, spec.builtin, params, f32_ty, ret, bias);
            }
        }
    }
}

fn push_legacy_shadow(
    out: &mut Vec<BuiltinOverload>,
    spec: LegacyShadowSpec,
    bias: Option<BuiltinAvailability>,
    types: &mut TypeArena,
) {
    let f32_ty = types.scalar(ScalarTy::F32);
    let vec4_ty = types.vec(ScalarTy::F32, VecSize::Four);
    let smp = sampler_ty(types, spec.dim, false, false, true, SampledKind::Float);
    let p = coord_ty(types, ScalarTy::F32, spec.p_comps);
    let mut params = vec![smp, p];
    if spec.has_lod {
        params.push(f32_ty);
    }
    out.push(overload_in(spec.builtin, &params, vec4_ty));
    if spec.has_bias {
        push_biased_overload(out, spec.builtin, params, f32_ty, vec4_ty, bias);
    }
}

fn push_atomic(out: &mut Vec<BuiltinOverload>, builtin: BuiltinFn, types: &mut TypeArena) {
    let compare = builtin == BuiltinFn::AtomicCompSwap;
    for scalar in INT_SCALARS {
        let s = types.scalar(scalar);
        let mut params = vec![param_inout(s), param_in(s)];
        if compare {
            params.push(param_in(s));
        }
        out.push(overload(builtin, params, s));
    }
}

#[derive(Clone, Copy)]
enum ImageOp {
    Size,
    Samples,
    Load,
    Store,
    Atomic(BuiltinFn),
}

fn image_coord_ty(types: &mut TypeArena, dim: ImageDim, arrayed: bool) -> TypeId {
    coord_ty(
        types,
        ScalarTy::I32,
        (dim.coord_components() + u32::from(arrayed)).min(3),
    )
}

fn push_image_ops(out: &mut Vec<BuiltinOverload>, op: ImageOp, types: &mut TypeArena) {
    let i32_ty = types.scalar(ScalarTy::I32);
    let void = types.void();

    const IMAGE_SHAPES: [(ImageDim, bool, bool); 11] = [
        (ImageDim::D1, false, false),
        (ImageDim::D2, false, false),
        (ImageDim::D3, false, false),
        (ImageDim::Rect, false, false),
        (ImageDim::Cube, false, false),
        (ImageDim::Buffer, false, false),
        (ImageDim::D1, true, false),
        (ImageDim::D2, true, false),
        (ImageDim::Cube, true, false),
        (ImageDim::D2, false, true),
        (ImageDim::D2, true, true),
    ];

    match op {
        ImageOp::Size => {
            for (dim, arrayed, multi) in IMAGE_SHAPES {
                let ret = coord_ty(
                    types,
                    ScalarTy::I32,
                    dim.size_components() + u32::from(arrayed),
                );
                for kind in SAMPLED_KINDS {
                    let img = image_ty(types, dim, arrayed, multi, kind, StorageAccess::default());
                    out.push(overload_in(BuiltinFn::ImageSize, &[img], ret));
                }
            }
        }
        ImageOp::Samples => {
            for arrayed in [false, true] {
                for kind in SAMPLED_KINDS {
                    let img = image_ty(
                        types,
                        ImageDim::D2,
                        arrayed,
                        true,
                        kind,
                        StorageAccess::default(),
                    );
                    out.push(overload_in(BuiltinFn::ImageSamples, &[img], i32_ty));
                }
            }
        }
        ImageOp::Load => {
            for (dim, arrayed, multi) in IMAGE_SHAPES {
                let coord = image_coord_ty(types, dim, arrayed);
                for kind in SAMPLED_KINDS {
                    let img = image_ty(types, dim, arrayed, multi, kind, StorageAccess::READ_ONLY);
                    let ret = gvec4(types, kind);
                    let mut params = vec![img, coord];
                    if multi {
                        params.push(i32_ty);
                    }
                    out.push(overload_in(BuiltinFn::ImageLoad, &params, ret));
                }
            }
        }
        ImageOp::Store => {
            for (dim, arrayed, multi) in IMAGE_SHAPES {
                let coord = image_coord_ty(types, dim, arrayed);
                for kind in SAMPLED_KINDS {
                    let img = image_ty(types, dim, arrayed, multi, kind, StorageAccess::WRITE_ONLY);
                    let data = gvec4(types, kind);
                    let mut params = vec![img, coord];
                    if multi {
                        params.push(i32_ty);
                    }
                    params.push(data);
                    out.push(overload_in(BuiltinFn::ImageStore, &params, void));
                }
            }
        }
        ImageOp::Atomic(builtin) => {
            debug_assert!(builtin.is_image_atomic());
            let kinds: &[SampledKind] = if builtin == BuiltinFn::ImageAtomicExchange {
                &SAMPLED_KINDS
            } else {
                &[SampledKind::Sint, SampledKind::Uint]
            };
            let is_comp_swap = builtin == BuiltinFn::ImageAtomicCompSwap;
            for (dim, arrayed, multi) in IMAGE_SHAPES {
                let coord = image_coord_ty(types, dim, arrayed);
                for &kind in kinds {
                    let img = image_ty(types, dim, arrayed, multi, kind, StorageAccess::ATOMIC);
                    let val = types.scalar(kind.scalar());
                    let mut params = vec![img, coord];
                    if multi {
                        params.push(i32_ty);
                    }
                    params.push(val);
                    if is_comp_swap {
                        params.push(val);
                    }
                    out.push(overload_in(builtin, &params, val));
                }
            }
        }
    }
}

fn push_subgroup_ops(
    out: &mut Vec<BuiltinOverload>,
    name: &str,
    ctx: &BuiltinContext<'_>,
    types: &mut TypeArena,
) {
    let void = types.void();
    let bool_ty = types.scalar(ScalarTy::Bool);
    let u32_ty = types.scalar(ScalarTy::U32);
    let uvec4_ty = types.vec(ScalarTy::U32, VecSize::Four);

    // WARN(spec-reading): KHR_shader_subgroup assigns each operation to a specific feature directive.
    let extension = match name {
        "subgroupBarrier"
        | "subgroupMemoryBarrier"
        | "subgroupMemoryBarrierBuffer"
        | "subgroupMemoryBarrierImage" => {
            let builtin = match name {
                "subgroupBarrier" => BuiltinFn::SubgroupBarrier,
                "subgroupMemoryBarrier" => BuiltinFn::SubgroupMemoryBarrier,
                "subgroupMemoryBarrierBuffer" => BuiltinFn::SubgroupMemoryBarrierBuffer,
                _ => BuiltinFn::SubgroupMemoryBarrierImage,
            };
            out.push(overload_in(builtin, &[], void));
            SUBGROUP_BASIC
        }
        "subgroupMemoryBarrierShared" if ctx.stage == StageKind::Compute => {
            out.push(overload_in(
                BuiltinFn::SubgroupMemoryBarrierShared,
                &[],
                void,
            ));
            SUBGROUP_BASIC
        }
        "subgroupElect" => {
            out.push(overload_in(BuiltinFn::SubgroupElect, &[], bool_ty));
            SUBGROUP_BASIC
        }
        "subgroupAll" => {
            out.push(overload_in(BuiltinFn::SubgroupAll, &[bool_ty], bool_ty));
            SUBGROUP_VOTE
        }
        "subgroupAny" => {
            out.push(overload_in(BuiltinFn::SubgroupAny, &[bool_ty], bool_ty));
            SUBGROUP_VOTE
        }
        "subgroupAllEqual" => {
            for scalar in ALL_SCALARS {
                for size in ALL_SIZES {
                    let ty = gen_ty(types, scalar, size);
                    out.push(overload_in(BuiltinFn::SubgroupAllEqual, &[ty], bool_ty));
                }
            }
            SUBGROUP_VOTE
        }
        "subgroupBroadcast"
        | "subgroupShuffle"
        | "subgroupShuffleXor"
        | "subgroupShuffleUp"
        | "subgroupShuffleDown"
        | "subgroupQuadBroadcast" => {
            let (builtin, extension) = match name {
                "subgroupBroadcast" => (BuiltinFn::SubgroupBroadcast, SUBGROUP_BALLOT),
                "subgroupShuffle" => (BuiltinFn::SubgroupShuffle, SUBGROUP_SHUFFLE),
                "subgroupShuffleXor" => (BuiltinFn::SubgroupShuffleXor, SUBGROUP_SHUFFLE),
                "subgroupShuffleUp" => (BuiltinFn::SubgroupShuffleUp, SUBGROUP_SHUFFLE_RELATIVE),
                "subgroupShuffleDown" => {
                    (BuiltinFn::SubgroupShuffleDown, SUBGROUP_SHUFFLE_RELATIVE)
                }
                _ => (BuiltinFn::SubgroupQuadBroadcast, SUBGROUP_QUAD),
            };
            push_gen_with_tail(out, builtin, &ALL_SCALARS, &[u32_ty], types);
            extension
        }
        "subgroupBroadcastFirst"
        | "subgroupQuadSwapHorizontal"
        | "subgroupQuadSwapVertical"
        | "subgroupQuadSwapDiagonal" => {
            let (builtin, extension) = match name {
                "subgroupBroadcastFirst" => (BuiltinFn::SubgroupBroadcastFirst, SUBGROUP_BALLOT),
                "subgroupQuadSwapHorizontal" => {
                    (BuiltinFn::SubgroupQuadSwapHorizontal, SUBGROUP_QUAD)
                }
                "subgroupQuadSwapVertical" => (BuiltinFn::SubgroupQuadSwapVertical, SUBGROUP_QUAD),
                _ => (BuiltinFn::SubgroupQuadSwapDiagonal, SUBGROUP_QUAD),
            };
            push_gen_unary(out, builtin, &ALL_SCALARS, types);
            extension
        }
        "subgroupBallot" => {
            out.push(overload_in(BuiltinFn::SubgroupBallot, &[bool_ty], uvec4_ty));
            SUBGROUP_BALLOT
        }
        "subgroupInverseBallot" => {
            out.push(overload_in(
                BuiltinFn::SubgroupInverseBallot,
                &[uvec4_ty],
                bool_ty,
            ));
            SUBGROUP_BALLOT
        }
        "subgroupBallotBitExtract" => {
            out.push(overload_in(
                BuiltinFn::SubgroupBallotBitExtract,
                &[uvec4_ty, u32_ty],
                bool_ty,
            ));
            SUBGROUP_BALLOT
        }
        "subgroupBallotBitCount"
        | "subgroupBallotInclusiveBitCount"
        | "subgroupBallotExclusiveBitCount"
        | "subgroupBallotFindLSB"
        | "subgroupBallotFindMSB" => {
            let builtin = match name {
                "subgroupBallotBitCount" => BuiltinFn::SubgroupBallotBitCount,
                "subgroupBallotInclusiveBitCount" => BuiltinFn::SubgroupBallotInclusiveBitCount,
                "subgroupBallotExclusiveBitCount" => BuiltinFn::SubgroupBallotExclusiveBitCount,
                "subgroupBallotFindLSB" => BuiltinFn::SubgroupBallotFindLSB,
                _ => BuiltinFn::SubgroupBallotFindMSB,
            };
            out.push(overload_in(builtin, &[uvec4_ty], u32_ty));
            SUBGROUP_BALLOT
        }
        "subgroupAdd"
        | "subgroupMul"
        | "subgroupMin"
        | "subgroupMax"
        | "subgroupInclusiveAdd"
        | "subgroupInclusiveMul"
        | "subgroupInclusiveMin"
        | "subgroupInclusiveMax"
        | "subgroupExclusiveAdd"
        | "subgroupExclusiveMul"
        | "subgroupExclusiveMin"
        | "subgroupExclusiveMax" => {
            let builtin = match name {
                "subgroupAdd" => BuiltinFn::SubgroupAdd,
                "subgroupMul" => BuiltinFn::SubgroupMul,
                "subgroupMin" => BuiltinFn::SubgroupMin,
                "subgroupMax" => BuiltinFn::SubgroupMax,
                "subgroupInclusiveAdd" => BuiltinFn::SubgroupInclusiveAdd,
                "subgroupInclusiveMul" => BuiltinFn::SubgroupInclusiveMul,
                "subgroupInclusiveMin" => BuiltinFn::SubgroupInclusiveMin,
                "subgroupInclusiveMax" => BuiltinFn::SubgroupInclusiveMax,
                "subgroupExclusiveAdd" => BuiltinFn::SubgroupExclusiveAdd,
                "subgroupExclusiveMul" => BuiltinFn::SubgroupExclusiveMul,
                "subgroupExclusiveMin" => BuiltinFn::SubgroupExclusiveMin,
                _ => BuiltinFn::SubgroupExclusiveMax,
            };
            push_gen_unary(out, builtin, &ARITH_SCALARS, types);
            SUBGROUP_ARITHMETIC
        }
        "subgroupAnd"
        | "subgroupOr"
        | "subgroupXor"
        | "subgroupInclusiveAnd"
        | "subgroupInclusiveOr"
        | "subgroupInclusiveXor"
        | "subgroupExclusiveAnd"
        | "subgroupExclusiveOr"
        | "subgroupExclusiveXor" => {
            let builtin = match name {
                "subgroupAnd" => BuiltinFn::SubgroupAnd,
                "subgroupOr" => BuiltinFn::SubgroupOr,
                "subgroupXor" => BuiltinFn::SubgroupXor,
                "subgroupInclusiveAnd" => BuiltinFn::SubgroupInclusiveAnd,
                "subgroupInclusiveOr" => BuiltinFn::SubgroupInclusiveOr,
                "subgroupInclusiveXor" => BuiltinFn::SubgroupInclusiveXor,
                "subgroupExclusiveAnd" => BuiltinFn::SubgroupExclusiveAnd,
                "subgroupExclusiveOr" => BuiltinFn::SubgroupExclusiveOr,
                _ => BuiltinFn::SubgroupExclusiveXor,
            };
            push_gen_unary(out, builtin, &BITWISE_SCALARS, types);
            SUBGROUP_ARITHMETIC
        }
        _ => return,
    };
    annotate_overloads(out, extension_availability(ctx, extension));
}

pub(crate) fn lookup_builtin_overloads(
    name: &str,
    ctx: &BuiltinContext<'_>,
    types: &mut TypeArena,
) -> Vec<BuiltinOverload> {
    let mut out = Vec::new();
    let stage = ctx.stage;
    let version = ctx.version;
    let desktop_compat = is_desktop_compat(version);
    let forced_desktop = (version.profile == Profile::Es).then(|| ctx.forced_compatibility());

    if name.starts_with("subgroup") {
        push_subgroup_ops(&mut out, name, ctx, types);
        return out;
    }

    match name {
        "radians" | "degrees" | "sin" | "cos" | "tan" | "asin" | "acos" | "sinh" | "cosh"
        | "tanh" | "asinh" | "acosh" | "atanh" | "exp" | "log" | "exp2" | "log2" => {
            let builtin = match name {
                "radians" => BuiltinFn::Radians,
                "degrees" => BuiltinFn::Degrees,
                "sin" => BuiltinFn::Sin,
                "cos" => BuiltinFn::Cos,
                "tan" => BuiltinFn::Tan,
                "asin" => BuiltinFn::Asin,
                "acos" => BuiltinFn::Acos,
                "sinh" => BuiltinFn::Sinh,
                "cosh" => BuiltinFn::Cosh,
                "tanh" => BuiltinFn::Tanh,
                "asinh" => BuiltinFn::Asinh,
                "acosh" => BuiltinFn::Acosh,
                "atanh" => BuiltinFn::Atanh,
                "exp" => BuiltinFn::Exp,
                "log" => BuiltinFn::Log,
                "exp2" => BuiltinFn::Exp2,
                _ => BuiltinFn::Log2,
            };
            push_gen_unary(&mut out, builtin, &[ScalarTy::F32], types);
        }
        "atan" => {
            push_gen_unary(&mut out, BuiltinFn::Atan, &[ScalarTy::F32], types);
            push_gen_binary(&mut out, BuiltinFn::Atan, &[ScalarTy::F32], types);
        }
        "pow" => push_gen_binary(&mut out, BuiltinFn::Pow, &[ScalarTy::F32], types),
        "sqrt" | "inversesqrt" | "floor" | "trunc" | "round" | "roundEven" | "ceil" | "fract"
        | "normalize" => {
            let builtin = match name {
                "sqrt" => BuiltinFn::Sqrt,
                "inversesqrt" => BuiltinFn::InverseSqrt,
                "floor" => BuiltinFn::Floor,
                "trunc" => BuiltinFn::Trunc,
                "round" => BuiltinFn::Round,
                "roundEven" => BuiltinFn::RoundEven,
                "ceil" => BuiltinFn::Ceil,
                "fract" => BuiltinFn::Fract,
                _ => BuiltinFn::Normalize,
            };
            push_gen_unary(&mut out, builtin, &FLOAT_SCALARS, types);
        }
        "abs" | "sign" => {
            let builtin = if name == "abs" {
                BuiltinFn::Abs
            } else {
                BuiltinFn::Sign
            };
            push_gen_unary(
                &mut out,
                builtin,
                &[ScalarTy::F32, ScalarTy::I32, ScalarTy::F64],
                types,
            );
        }
        "mod" => push_gen_binary_splat(&mut out, BuiltinFn::Mod, &FLOAT_SCALARS, false, types),
        "modf" => {
            for scalar in FLOAT_SCALARS {
                for size in ALL_SIZES {
                    let ty = gen_ty(types, scalar, size);
                    out.push(overload(
                        BuiltinFn::Modf,
                        vec![param_in(ty), param_out(ty)],
                        ty,
                    ));
                }
            }
        }
        "min" | "max" => {
            let builtin = if name == "min" {
                BuiltinFn::Min
            } else {
                BuiltinFn::Max
            };
            push_gen_binary_splat(&mut out, builtin, &ARITH_SCALARS, false, types);
        }
        // WARN(spec-reading): associates trinary min/max with GL_AMD_shader_trinary_minmax; policy controls undeclared use.
        "min3" | "max3" | "mid3" => {
            let builtin = match name {
                "min3" => BuiltinFn::Min3,
                "max3" => BuiltinFn::Max3,
                "mid3" => BuiltinFn::Mid3,
                _ => unreachable!("expected a trinary minmax built-in"),
            };
            push_gen_ternary(
                &mut out,
                builtin,
                &[ScalarTy::F32, ScalarTy::I32, ScalarTy::U32],
                types,
            );
            annotate_overloads(&mut out, extension_availability(ctx, TRINARY_MINMAX));
        }
        "clamp" => push_gen_ternary_splat(
            &mut out,
            BuiltinFn::Clamp,
            &ARITH_SCALARS,
            [false, true, true],
            types,
        ),
        "mix" => {
            push_gen_ternary_splat(
                &mut out,
                BuiltinFn::Mix,
                &FLOAT_SCALARS,
                [false, false, true],
                types,
            );
            for scalar in ALL_SCALARS {
                for size in ALL_SIZES {
                    let ty = gen_ty(types, scalar, size);
                    let bty = gen_ty(types, ScalarTy::Bool, size);
                    out.push(overload_in(BuiltinFn::Mix, &[ty, ty, bty], ty));
                }
            }
        }
        "step" => push_gen_binary_splat(&mut out, BuiltinFn::Step, &FLOAT_SCALARS, true, types),
        "smoothstep" => push_gen_ternary_splat(
            &mut out,
            BuiltinFn::SmoothStep,
            &FLOAT_SCALARS,
            [true, true, false],
            types,
        ),
        "isnan" | "isinf" => {
            let builtin = if name == "isnan" {
                BuiltinFn::IsNan
            } else {
                BuiltinFn::IsInf
            };
            push_gen_unary_to(&mut out, builtin, &FLOAT_SCALARS, ScalarTy::Bool, types);
        }
        "floatBitsToInt" | "floatBitsToUint" | "intBitsToFloat" | "uintBitsToFloat" => {
            let (builtin, src, dst) = match name {
                "floatBitsToInt" => (BuiltinFn::FloatBitsToInt, ScalarTy::F32, ScalarTy::I32),
                "floatBitsToUint" => (BuiltinFn::FloatBitsToUint, ScalarTy::F32, ScalarTy::U32),
                "intBitsToFloat" => (BuiltinFn::IntBitsToFloat, ScalarTy::I32, ScalarTy::F32),
                _ => (BuiltinFn::UintBitsToFloat, ScalarTy::U32, ScalarTy::F32),
            };
            push_gen_unary_to(&mut out, builtin, &[src], dst, types);
        }
        "fma" | "faceforward" => {
            let builtin = if name == "fma" {
                BuiltinFn::Fma
            } else {
                BuiltinFn::FaceForward
            };
            push_gen_ternary(&mut out, builtin, &FLOAT_SCALARS, types);
        }
        "frexp" => {
            for scalar in FLOAT_SCALARS {
                for size in ALL_SIZES {
                    let x = gen_ty(types, scalar, size);
                    let exp = gen_ty(types, ScalarTy::I32, size);
                    out.push(overload(
                        BuiltinFn::Frexp,
                        vec![param_in(x), param_out(exp)],
                        x,
                    ));
                }
            }
        }
        "ldexp" => {
            for scalar in FLOAT_SCALARS {
                for size in ALL_SIZES {
                    let x = gen_ty(types, scalar, size);
                    let exp = gen_ty(types, ScalarTy::I32, size);
                    out.push(overload_in(BuiltinFn::Ldexp, &[x, exp], x));
                }
            }
        }

        "packUnorm2x16" | "packSnorm2x16" | "packHalf2x16" => {
            let builtin = match name {
                "packUnorm2x16" => BuiltinFn::PackUnorm2x16,
                "packSnorm2x16" => BuiltinFn::PackSnorm2x16,
                _ => BuiltinFn::PackHalf2x16,
            };
            let v2 = types.vec(ScalarTy::F32, VecSize::Two);
            let u = types.scalar(ScalarTy::U32);
            out.push(overload_in(builtin, &[v2], u));
        }
        "packUnorm4x8" | "packSnorm4x8" => {
            let builtin = if name == "packUnorm4x8" {
                BuiltinFn::PackUnorm4x8
            } else {
                BuiltinFn::PackSnorm4x8
            };
            let v4 = types.vec(ScalarTy::F32, VecSize::Four);
            let u = types.scalar(ScalarTy::U32);
            out.push(overload_in(builtin, &[v4], u));
        }
        "unpackUnorm2x16" | "unpackSnorm2x16" | "unpackHalf2x16" => {
            let builtin = match name {
                "unpackUnorm2x16" => BuiltinFn::UnpackUnorm2x16,
                "unpackSnorm2x16" => BuiltinFn::UnpackSnorm2x16,
                _ => BuiltinFn::UnpackHalf2x16,
            };
            let u = types.scalar(ScalarTy::U32);
            let v2 = types.vec(ScalarTy::F32, VecSize::Two);
            out.push(overload_in(builtin, &[u], v2));
        }
        "unpackUnorm4x8" | "unpackSnorm4x8" => {
            let builtin = if name == "unpackUnorm4x8" {
                BuiltinFn::UnpackUnorm4x8
            } else {
                BuiltinFn::UnpackSnorm4x8
            };
            let u = types.scalar(ScalarTy::U32);
            let v4 = types.vec(ScalarTy::F32, VecSize::Four);
            out.push(overload_in(builtin, &[u], v4));
        }
        "packDouble2x32" => {
            let uv2 = types.vec(ScalarTy::U32, VecSize::Two);
            let d = types.scalar(ScalarTy::F64);
            out.push(overload_in(BuiltinFn::PackDouble2x32, &[uv2], d));
        }
        "unpackDouble2x32" => {
            let d = types.scalar(ScalarTy::F64);
            let uv2 = types.vec(ScalarTy::U32, VecSize::Two);
            out.push(overload_in(BuiltinFn::UnpackDouble2x32, &[d], uv2));
        }

        "length" => push_gen_to_scalar(&mut out, BuiltinFn::Length, &FLOAT_SCALARS, false, types),
        "distance" => {
            push_gen_to_scalar(&mut out, BuiltinFn::Distance, &FLOAT_SCALARS, true, types);
        }
        "dot" => push_gen_to_scalar(&mut out, BuiltinFn::Dot, &FLOAT_SCALARS, true, types),
        "cross" => {
            for scalar in FLOAT_SCALARS {
                let v3 = types.vec(scalar, VecSize::Three);
                out.push(overload_in(BuiltinFn::Cross, &[v3, v3], v3));
            }
        }
        "ftransform" if stage == StageKind::Vertex => {
            let v4 = types.vec(ScalarTy::F32, VecSize::Four);
            out.push(overload_in(BuiltinFn::Ftransform, &[], v4));
            annotate_overloads(
                &mut out,
                (!desktop_compat).then(|| ctx.forced_compatibility()),
            );
        }
        "reflect" => push_gen_binary(&mut out, BuiltinFn::Reflect, &FLOAT_SCALARS, types),
        "refract" => {
            for scalar in FLOAT_SCALARS {
                let eta = types.scalar(scalar);
                for size in ALL_SIZES {
                    let v = gen_ty(types, scalar, size);
                    out.push(overload_in(BuiltinFn::Refract, &[v, v, eta], v));
                }
            }
        }

        "matrixCompMult" => {
            for scalar in FLOAT_SCALARS {
                for cols in VEC_SIZES {
                    for rows in VEC_SIZES {
                        let m = types.mat(scalar, cols, rows);
                        out.push(overload_in(BuiltinFn::MatrixCompMult, &[m, m], m));
                    }
                }
            }
        }
        "outerProduct" => {
            for scalar in FLOAT_SCALARS {
                for cols in VEC_SIZES {
                    for rows in VEC_SIZES {
                        let col_vec = types.vec(scalar, rows);
                        let row_vec = types.vec(scalar, cols);
                        let ret = types.mat(scalar, cols, rows);
                        out.push(overload_in(
                            BuiltinFn::OuterProduct,
                            &[col_vec, row_vec],
                            ret,
                        ));
                    }
                }
            }
        }
        "transpose" => {
            for scalar in FLOAT_SCALARS {
                for cols in VEC_SIZES {
                    for rows in VEC_SIZES {
                        let src = types.mat(scalar, cols, rows);
                        let dst = types.mat(scalar, rows, cols);
                        out.push(overload_in(BuiltinFn::Transpose, &[src], dst));
                    }
                }
            }
        }
        "determinant" => {
            for scalar in FLOAT_SCALARS {
                let sc = types.scalar(scalar);
                for dim in VEC_SIZES {
                    let m = types.mat(scalar, dim, dim);
                    out.push(overload_in(BuiltinFn::Determinant, &[m], sc));
                }
            }
        }
        "inverse" => {
            for scalar in FLOAT_SCALARS {
                for dim in VEC_SIZES {
                    let m = types.mat(scalar, dim, dim);
                    out.push(overload_in(BuiltinFn::Inverse, &[m], m));
                }
            }
        }

        "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" => {
            let builtin = match name {
                "lessThan" => BuiltinFn::LessThan,
                "lessThanEqual" => BuiltinFn::LessThanEqual,
                "greaterThan" => BuiltinFn::GreaterThan,
                _ => BuiltinFn::GreaterThanEqual,
            };
            push_vec_relational(&mut out, builtin, &ARITH_SCALARS, types);
        }
        "equal" | "notEqual" => {
            let builtin = if name == "equal" {
                BuiltinFn::Equal
            } else {
                BuiltinFn::NotEqual
            };
            push_vec_relational(&mut out, builtin, &ALL_SCALARS, types);
        }
        "any" | "all" => {
            let builtin = if name == "any" {
                BuiltinFn::Any
            } else {
                BuiltinFn::All
            };
            let bool_ty = types.scalar(ScalarTy::Bool);
            for size in VEC_SIZES {
                let bv = types.vec(ScalarTy::Bool, size);
                out.push(overload_in(builtin, &[bv], bool_ty));
            }
        }
        "not" => {
            for size in VEC_SIZES {
                let bv = types.vec(ScalarTy::Bool, size);
                out.push(overload_in(BuiltinFn::Not, &[bv], bv));
            }
        }

        "uaddCarry" | "usubBorrow" => {
            let builtin = if name == "uaddCarry" {
                BuiltinFn::UaddCarry
            } else {
                BuiltinFn::UsubBorrow
            };
            for size in ALL_SIZES {
                let u = gen_ty(types, ScalarTy::U32, size);
                out.push(overload(
                    builtin,
                    vec![param_in(u), param_in(u), param_out(u)],
                    u,
                ));
            }
        }
        "umulExtended" => {
            push_mul_extended(&mut out, BuiltinFn::UmulExtended, ScalarTy::U32, types)
        }
        "imulExtended" => {
            push_mul_extended(&mut out, BuiltinFn::ImulExtended, ScalarTy::I32, types)
        }
        "bitfieldExtract" => {
            let i32_ty = types.scalar(ScalarTy::I32);
            push_gen_with_tail(
                &mut out,
                BuiltinFn::BitfieldExtract,
                &INT_SCALARS,
                &[i32_ty, i32_ty],
                types,
            );
        }
        "bitfieldInsert" => {
            let i32_ty = types.scalar(ScalarTy::I32);
            for scalar in INT_SCALARS {
                for size in ALL_SIZES {
                    let val = gen_ty(types, scalar, size);
                    out.push(overload_in(
                        BuiltinFn::BitfieldInsert,
                        &[val, val, i32_ty, i32_ty],
                        val,
                    ));
                }
            }
        }
        "bitfieldReverse" => {
            push_gen_unary(&mut out, BuiltinFn::BitfieldReverse, &INT_SCALARS, types);
        }
        "bitCount" | "findLSB" | "findMSB" => {
            let builtin = match name {
                "bitCount" => BuiltinFn::BitCount,
                "findLSB" => BuiltinFn::FindLSB,
                _ => BuiltinFn::FindMSB,
            };
            push_gen_unary_to(&mut out, builtin, &INT_SCALARS, ScalarTy::I32, types);
        }

        "textureSize" => push_texture_size(&mut out, types),
        "textureQueryLod" if stage == StageKind::Fragment => {
            push_texture_query_lod(&mut out, types);
        }
        "textureQueryLevels" => push_texture_query_levels(&mut out, types),
        "textureSamples" => push_texture_samples(&mut out, types),
        "texture" | "textureOffset" | "textureLod" | "textureLodOffset" | "textureGrad"
        | "textureGradOffset" => {
            let (builtin, mode) = match name {
                "texture" => (BuiltinFn::Texture, SampleMode::Normal),
                "textureOffset" => (BuiltinFn::TextureOffset, SampleMode::Offset),
                "textureLod" => (BuiltinFn::TextureLod, SampleMode::Lod),
                "textureLodOffset" => (BuiltinFn::TextureLodOffset, SampleMode::LodOffset),
                "textureGrad" => (BuiltinFn::TextureGrad, SampleMode::Grad),
                _ => (BuiltinFn::TextureGradOffset, SampleMode::GradOffset),
            };
            push_texture_sample(&mut out, builtin, mode, ctx.non_fragment_bias(), types);
        }
        "textureProj"
        | "textureProjOffset"
        | "textureProjLod"
        | "textureProjLodOffset"
        | "textureProjGrad"
        | "textureProjGradOffset" => {
            let (builtin, mode) = match name {
                "textureProj" => (BuiltinFn::TextureProj, SampleMode::Normal),
                "textureProjOffset" => (BuiltinFn::TextureProjOffset, SampleMode::Offset),
                "textureProjLod" => (BuiltinFn::TextureProjLod, SampleMode::Lod),
                "textureProjLodOffset" => (BuiltinFn::TextureProjLodOffset, SampleMode::LodOffset),
                "textureProjGrad" => (BuiltinFn::TextureProjGrad, SampleMode::Grad),
                _ => (BuiltinFn::TextureProjGradOffset, SampleMode::GradOffset),
            };
            push_texture_proj(&mut out, builtin, mode, ctx.non_fragment_bias(), types);
        }
        "texelFetch" => push_texel_fetch(&mut out, BuiltinFn::TexelFetch, false, None, types),
        "texelFetchOffset" => {
            push_texel_fetch(&mut out, BuiltinFn::TexelFetchOffset, true, None, types);
        }
        "textureGather" | "textureGatherOffset" | "textureGatherOffsets" => {
            let (builtin, mode) = match name {
                "textureGather" => (BuiltinFn::TextureGather, GatherMode::Plain),
                "textureGatherOffset" => (BuiltinFn::TextureGatherOffset, GatherMode::Offset),
                _ => (BuiltinFn::TextureGatherOffsets, GatherMode::Offsets),
            };
            push_texture_gather(&mut out, builtin, mode, types);
        }

        // WARN(spec-reading): exposes legacy color texture*, *ARB, *2DRect* aliases with int/uint samplers by compat profile only, GLSL 4.60 no rule found
        "texture1D"
        | "texture1DProj"
        | "texture1DLod"
        | "texture1DLodARB"
        | "texture1DProjLod"
        | "texture1DProjLodARB"
        | "texture2D"
        | "texture2DRect"
        | "texture2DProj"
        | "texture2DRectProj"
        | "texture2DLod"
        | "texture2DLodARB"
        | "texture2DProjLod"
        | "texture2DProjLodARB"
        | "texture2DGrad"
        | "texture2DGradARB"
        | "texture2DProjGrad"
        | "texture2DProjGradARB"
        | "texture3D"
        | "texture3DProj"
        | "texture3DLod"
        | "texture3DLodARB"
        | "texture3DProjLod"
        | "texture3DProjLodARB"
        | "textureCube"
        | "textureCubeLod"
        | "textureCubeLodARB" => {
            let (builtin, dim, p_comps, has_bias, has_lod, grad_comps, desktop_only): (
                BuiltinFn,
                ImageDim,
                &'static [u32],
                bool,
                bool,
                Option<u32>,
                bool,
            ) = match name {
                "texture1D" => (
                    BuiltinFn::Texture1D,
                    ImageDim::D1,
                    &[1],
                    true,
                    false,
                    None,
                    true,
                ),
                "texture1DProj" => (
                    BuiltinFn::Texture1DProj,
                    ImageDim::D1,
                    &[2, 4],
                    true,
                    false,
                    None,
                    true,
                ),
                "texture1DLod" | "texture1DLodARB" => (
                    BuiltinFn::Texture1DLod,
                    ImageDim::D1,
                    &[1],
                    false,
                    true,
                    None,
                    true,
                ),
                "texture1DProjLod" | "texture1DProjLodARB" => (
                    BuiltinFn::Texture1DProjLod,
                    ImageDim::D1,
                    &[2, 4],
                    false,
                    true,
                    None,
                    true,
                ),
                "texture2D" => (
                    BuiltinFn::Texture2D,
                    ImageDim::D2,
                    &[2],
                    true,
                    false,
                    None,
                    false,
                ),
                "texture2DRect" => (
                    BuiltinFn::Texture2D,
                    ImageDim::Rect,
                    &[2],
                    false,
                    false,
                    None,
                    true,
                ),
                "texture2DProj" => (
                    BuiltinFn::Texture2DProj,
                    ImageDim::D2,
                    &[3, 4],
                    true,
                    false,
                    None,
                    false,
                ),
                "texture2DRectProj" => (
                    BuiltinFn::Texture2DProj,
                    ImageDim::Rect,
                    &[3, 4],
                    false,
                    false,
                    None,
                    true,
                ),
                "texture2DLod" | "texture2DLodARB" => (
                    BuiltinFn::Texture2DLod,
                    ImageDim::D2,
                    &[2],
                    false,
                    true,
                    None,
                    false,
                ),
                "texture2DProjLod" | "texture2DProjLodARB" => (
                    BuiltinFn::Texture2DProjLod,
                    ImageDim::D2,
                    &[3, 4],
                    false,
                    true,
                    None,
                    false,
                ),
                "texture2DGrad" | "texture2DGradARB" => (
                    BuiltinFn::Texture2DGrad,
                    ImageDim::D2,
                    &[2],
                    false,
                    false,
                    Some(2),
                    false,
                ),
                "texture2DProjGrad" | "texture2DProjGradARB" => (
                    BuiltinFn::Texture2DProjGrad,
                    ImageDim::D2,
                    &[3, 4],
                    false,
                    false,
                    Some(2),
                    false,
                ),
                "texture3D" => (
                    BuiltinFn::Texture3D,
                    ImageDim::D3,
                    &[3],
                    true,
                    false,
                    None,
                    true,
                ),
                "texture3DProj" => (
                    BuiltinFn::Texture3DProj,
                    ImageDim::D3,
                    &[4],
                    true,
                    false,
                    None,
                    true,
                ),
                "texture3DLod" | "texture3DLodARB" => (
                    BuiltinFn::Texture3DLod,
                    ImageDim::D3,
                    &[3],
                    false,
                    true,
                    None,
                    true,
                ),
                "texture3DProjLod" | "texture3DProjLodARB" => (
                    BuiltinFn::Texture3DProjLod,
                    ImageDim::D3,
                    &[4],
                    false,
                    true,
                    None,
                    true,
                ),
                "textureCube" => (
                    BuiltinFn::TextureCube,
                    ImageDim::Cube,
                    &[3],
                    true,
                    false,
                    None,
                    false,
                ),
                _ => (
                    BuiltinFn::TextureCubeLod,
                    ImageDim::Cube,
                    &[3],
                    false,
                    true,
                    None,
                    false,
                ),
            };
            let spec = LegacyColorSpec {
                builtin,
                dim,
                p_comps,
                has_bias,
                has_lod,
                grad_comps,
            };
            let ordinarily_visible = if desktop_only {
                desktop_compat
            } else {
                version.is_compatibility()
            };
            push_legacy_color(&mut out, spec, ctx.non_fragment_bias(), types);
            annotate_overloads(
                &mut out,
                (!ordinarily_visible).then(|| ctx.forced_compatibility()),
            );
        }
        // WARN(spec-reading): exposes legacy shadow*, *ARB, *2DRect* returning vec4 by desktop-compat profile without extension gate, GLSL 4.60 no rule found
        "shadow1D" | "shadow2D" | "shadow2DRect" | "shadow1DProj" | "shadow2DProj"
        | "shadow2DRectProj" | "shadow1DLod" | "shadow1DLodARB" | "shadow2DLod"
        | "shadow2DLodARB" | "shadow1DProjLod" | "shadow1DProjLodARB" | "shadow2DProjLod"
        | "shadow2DProjLodARB" => {
            let (builtin, dim, p_comps, has_bias, has_lod) = match name {
                "shadow1D" => (BuiltinFn::Shadow1D, ImageDim::D1, 3, true, false),
                "shadow2D" => (BuiltinFn::Shadow2D, ImageDim::D2, 3, true, false),
                "shadow2DRect" => (BuiltinFn::Shadow2D, ImageDim::Rect, 3, false, false),
                "shadow1DProj" => (BuiltinFn::Shadow1DProj, ImageDim::D1, 4, true, false),
                "shadow2DProj" => (BuiltinFn::Shadow2DProj, ImageDim::D2, 4, true, false),
                "shadow2DRectProj" => (BuiltinFn::Shadow2DProj, ImageDim::Rect, 4, false, false),
                "shadow1DLod" | "shadow1DLodARB" => {
                    (BuiltinFn::Shadow1DLod, ImageDim::D1, 3, false, true)
                }
                "shadow2DLod" | "shadow2DLodARB" => {
                    (BuiltinFn::Shadow2DLod, ImageDim::D2, 3, false, true)
                }
                "shadow1DProjLod" | "shadow1DProjLodARB" => {
                    (BuiltinFn::Shadow1DProjLod, ImageDim::D1, 4, false, true)
                }
                _ => (BuiltinFn::Shadow2DProjLod, ImageDim::D2, 4, false, true),
            };
            push_legacy_shadow(
                &mut out,
                LegacyShadowSpec {
                    builtin,
                    dim,
                    p_comps,
                    has_bias,
                    has_lod,
                },
                ctx.non_fragment_bias(),
                types,
            );
            annotate_overloads(
                &mut out,
                (!desktop_compat).then(|| ctx.forced_compatibility()),
            );
        }

        // WARN(spec-reading): associates EXT_gpu_shader4 suffixed textureSize aliases with the extension in desktop profiles.
        "textureSize1D" | "textureSize2D" | "textureSize3D" | "textureSizeCube"
        | "textureSize2DArray" => {
            let (builtin, dim, arrayed, has_shadow) = match name {
                "textureSize1D" => (BuiltinFn::TextureSize1D, ImageDim::D1, false, true),
                "textureSize2D" => (BuiltinFn::TextureSize2D, ImageDim::D2, false, true),
                "textureSize3D" => (BuiltinFn::TextureSize3D, ImageDim::D3, false, false),
                "textureSizeCube" => (BuiltinFn::TextureSizeCube, ImageDim::Cube, false, true),
                _ => (BuiltinFn::TextureSize2DArray, ImageDim::D2, true, true),
            };
            push_size_for_shape(
                &mut out,
                builtin,
                SizeShape {
                    dim,
                    arrayed,
                    multi: false,
                    has_shadow,
                    has_lod: true,
                },
                types,
            );
            annotate_overloads(&mut out, extension_availability(ctx, GPU_SHADER4));
            annotate_overloads(&mut out, forced_desktop);
        }
        // WARN(spec-reading): associates EXT_gpu_shader4 suffixed texelFetch aliases with the extension in desktop profiles.
        "texelFetch1D" | "texelFetch2D" | "texelFetch3D" | "texelFetch1DArray"
        | "texelFetch2DArray" | "texelFetchBuffer" => {
            let filter = match name {
                "texelFetch1D" => (ImageDim::D1, false),
                "texelFetch2D" => (ImageDim::D2, false),
                "texelFetch3D" => (ImageDim::D3, false),
                "texelFetch1DArray" => (ImageDim::D1, true),
                "texelFetch2DArray" => (ImageDim::D2, true),
                _ => (ImageDim::Buffer, false),
            };
            push_texel_fetch(&mut out, BuiltinFn::TexelFetch, false, Some(filter), types);
            annotate_overloads(&mut out, extension_availability(ctx, GPU_SHADER4));
            annotate_overloads(&mut out, forced_desktop);
        }

        "atomicAdd" | "atomicMin" | "atomicMax" | "atomicAnd" | "atomicOr" | "atomicXor"
        | "atomicExchange" | "atomicCompSwap" => {
            let builtin = match name {
                "atomicAdd" => BuiltinFn::AtomicAdd,
                "atomicMin" => BuiltinFn::AtomicMin,
                "atomicMax" => BuiltinFn::AtomicMax,
                "atomicAnd" => BuiltinFn::AtomicAnd,
                "atomicOr" => BuiltinFn::AtomicOr,
                "atomicXor" => BuiltinFn::AtomicXor,
                "atomicExchange" => BuiltinFn::AtomicExchange,
                _ => BuiltinFn::AtomicCompSwap,
            };
            push_atomic(&mut out, builtin, types);
        }

        "imageSize"
        | "imageSamples"
        | "imageLoad"
        | "imageStore"
        | "imageAtomicAdd"
        | "imageAtomicMin"
        | "imageAtomicMax"
        | "imageAtomicAnd"
        | "imageAtomicOr"
        | "imageAtomicXor"
        | "imageAtomicExchange"
        | "imageAtomicCompSwap" => {
            let op = match name {
                "imageSize" => ImageOp::Size,
                "imageSamples" => ImageOp::Samples,
                "imageLoad" => ImageOp::Load,
                "imageStore" => ImageOp::Store,
                "imageAtomicAdd" => ImageOp::Atomic(BuiltinFn::ImageAtomicAdd),
                "imageAtomicMin" => ImageOp::Atomic(BuiltinFn::ImageAtomicMin),
                "imageAtomicMax" => ImageOp::Atomic(BuiltinFn::ImageAtomicMax),
                "imageAtomicAnd" => ImageOp::Atomic(BuiltinFn::ImageAtomicAnd),
                "imageAtomicOr" => ImageOp::Atomic(BuiltinFn::ImageAtomicOr),
                "imageAtomicXor" => ImageOp::Atomic(BuiltinFn::ImageAtomicXor),
                "imageAtomicExchange" => ImageOp::Atomic(BuiltinFn::ImageAtomicExchange),
                _ => ImageOp::Atomic(BuiltinFn::ImageAtomicCompSwap),
            };
            push_image_ops(&mut out, op, types);
        }

        "dFdx"
        | "dFdy"
        | "dFdxFine"
        | "dFdyFine"
        | "dFdxCoarse"
        | "dFdyCoarse"
        | "fwidth"
        | "fwidthFine"
        | "fwidthCoarse"
        | "interpolateAtCentroid"
            if stage == StageKind::Fragment =>
        {
            let builtin = match name {
                "dFdx" => BuiltinFn::DFdx,
                "dFdy" => BuiltinFn::DFdy,
                "dFdxFine" => BuiltinFn::DFdxFine,
                "dFdyFine" => BuiltinFn::DFdyFine,
                "dFdxCoarse" => BuiltinFn::DFdxCoarse,
                "dFdyCoarse" => BuiltinFn::DFdyCoarse,
                "fwidth" => BuiltinFn::Fwidth,
                "fwidthFine" => BuiltinFn::FwidthFine,
                "fwidthCoarse" => BuiltinFn::FwidthCoarse,
                _ => BuiltinFn::InterpolateAtCentroid,
            };
            push_gen_unary(&mut out, builtin, &[ScalarTy::F32], types);
        }
        "interpolateAtSample" if stage == StageKind::Fragment => {
            let i32_ty = types.scalar(ScalarTy::I32);
            push_gen_with_tail(
                &mut out,
                BuiltinFn::InterpolateAtSample,
                &[ScalarTy::F32],
                &[i32_ty],
                types,
            );
        }
        "interpolateAtOffset" if stage == StageKind::Fragment => {
            let vec2_ty = types.vec(ScalarTy::F32, VecSize::Two);
            push_gen_with_tail(
                &mut out,
                BuiltinFn::InterpolateAtOffset,
                &[ScalarTy::F32],
                &[vec2_ty],
                types,
            );
        }

        // WARN(spec-reading): desktop noise remains declared after GLSL 4.40 deprecation, GLSL 4.60 §8.15.
        "noise1" | "noise2" | "noise3" | "noise4" => {
            let (builtin, ret_size) = match name {
                "noise1" => (BuiltinFn::Noise1, None),
                "noise2" => (BuiltinFn::Noise2, Some(VecSize::Two)),
                "noise3" => (BuiltinFn::Noise3, Some(VecSize::Three)),
                _ => (BuiltinFn::Noise4, Some(VecSize::Four)),
            };
            let ret = gen_ty(types, ScalarTy::F32, ret_size);
            for size in ALL_SIZES {
                let arg = gen_ty(types, ScalarTy::F32, size);
                out.push(overload_in(builtin, &[arg], ret));
            }
            annotate_overloads(&mut out, forced_desktop);
        }

        "EmitVertex" | "EndPrimitive" if stage == StageKind::Geometry => {
            let builtin = if name == "EmitVertex" {
                BuiltinFn::EmitVertex
            } else {
                BuiltinFn::EndPrimitive
            };
            let void = types.void();
            out.push(overload_in(builtin, &[], void));
        }
        "EmitStreamVertex" | "EndStreamPrimitive" if stage == StageKind::Geometry => {
            let builtin = if name == "EmitStreamVertex" {
                BuiltinFn::EmitStreamVertex
            } else {
                BuiltinFn::EndStreamPrimitive
            };
            let i32_ty = types.scalar(ScalarTy::I32);
            let void = types.void();
            out.push(overload_in(builtin, &[i32_ty], void));
        }

        "barrier" if matches!(stage, StageKind::TessControl | StageKind::Compute) => {
            let void = types.void();
            out.push(overload_in(BuiltinFn::Barrier, &[], void));
        }
        "memoryBarrier"
        | "memoryBarrierAtomicCounter"
        | "memoryBarrierBuffer"
        | "memoryBarrierImage" => {
            let builtin = match name {
                "memoryBarrier" => BuiltinFn::MemoryBarrier,
                "memoryBarrierAtomicCounter" => BuiltinFn::MemoryBarrierAtomicCounter,
                "memoryBarrierBuffer" => BuiltinFn::MemoryBarrierBuffer,
                _ => BuiltinFn::MemoryBarrierImage,
            };
            let void = types.void();
            out.push(overload_in(builtin, &[], void));
        }
        "memoryBarrierShared" | "groupMemoryBarrier" if stage == StageKind::Compute => {
            let builtin = if name == "memoryBarrierShared" {
                BuiltinFn::MemoryBarrierShared
            } else {
                BuiltinFn::GroupMemoryBarrier
            };
            let void = types.void();
            out.push(overload_in(builtin, &[], void));
        }

        _ => {}
    }

    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn builtin_fn_name(builtin: BuiltinFn) -> &'static str {
        match builtin {
            BuiltinFn::Radians => "radians",
            BuiltinFn::Degrees => "degrees",
            BuiltinFn::Sin => "sin",
            BuiltinFn::Cos => "cos",
            BuiltinFn::Tan => "tan",
            BuiltinFn::Asin => "asin",
            BuiltinFn::Acos => "acos",
            BuiltinFn::Atan => "atan",
            BuiltinFn::Sinh => "sinh",
            BuiltinFn::Cosh => "cosh",
            BuiltinFn::Tanh => "tanh",
            BuiltinFn::Asinh => "asinh",
            BuiltinFn::Acosh => "acosh",
            BuiltinFn::Atanh => "atanh",
            BuiltinFn::Pow => "pow",
            BuiltinFn::Exp => "exp",
            BuiltinFn::Log => "log",
            BuiltinFn::Exp2 => "exp2",
            BuiltinFn::Log2 => "log2",
            BuiltinFn::Sqrt => "sqrt",
            BuiltinFn::InverseSqrt => "inversesqrt",
            BuiltinFn::Abs => "abs",
            BuiltinFn::Sign => "sign",
            BuiltinFn::Floor => "floor",
            BuiltinFn::Trunc => "trunc",
            BuiltinFn::Round => "round",
            BuiltinFn::RoundEven => "roundEven",
            BuiltinFn::Ceil => "ceil",
            BuiltinFn::Fract => "fract",
            BuiltinFn::Mod => "mod",
            BuiltinFn::Modf => "modf",
            BuiltinFn::Min => "min",
            BuiltinFn::Max => "max",
            BuiltinFn::Min3 => "min3",
            BuiltinFn::Max3 => "max3",
            BuiltinFn::Mid3 => "mid3",
            BuiltinFn::Clamp => "clamp",
            BuiltinFn::Mix => "mix",
            BuiltinFn::Step => "step",
            BuiltinFn::SmoothStep => "smoothstep",
            BuiltinFn::IsNan => "isnan",
            BuiltinFn::IsInf => "isinf",
            BuiltinFn::FloatBitsToInt => "floatBitsToInt",
            BuiltinFn::FloatBitsToUint => "floatBitsToUint",
            BuiltinFn::IntBitsToFloat => "intBitsToFloat",
            BuiltinFn::UintBitsToFloat => "uintBitsToFloat",
            BuiltinFn::Fma => "fma",
            BuiltinFn::Frexp => "frexp",
            BuiltinFn::Ldexp => "ldexp",
            BuiltinFn::PackUnorm2x16 => "packUnorm2x16",
            BuiltinFn::PackSnorm2x16 => "packSnorm2x16",
            BuiltinFn::PackUnorm4x8 => "packUnorm4x8",
            BuiltinFn::PackSnorm4x8 => "packSnorm4x8",
            BuiltinFn::UnpackUnorm2x16 => "unpackUnorm2x16",
            BuiltinFn::UnpackSnorm2x16 => "unpackSnorm2x16",
            BuiltinFn::UnpackUnorm4x8 => "unpackUnorm4x8",
            BuiltinFn::UnpackSnorm4x8 => "unpackSnorm4x8",
            BuiltinFn::PackHalf2x16 => "packHalf2x16",
            BuiltinFn::UnpackHalf2x16 => "unpackHalf2x16",
            BuiltinFn::PackDouble2x32 => "packDouble2x32",
            BuiltinFn::UnpackDouble2x32 => "unpackDouble2x32",
            BuiltinFn::Length => "length",
            BuiltinFn::Distance => "distance",
            BuiltinFn::Dot => "dot",
            BuiltinFn::Cross => "cross",
            BuiltinFn::Normalize => "normalize",
            BuiltinFn::Ftransform => "ftransform",
            BuiltinFn::FaceForward => "faceforward",
            BuiltinFn::Reflect => "reflect",
            BuiltinFn::Refract => "refract",
            BuiltinFn::MatrixCompMult => "matrixCompMult",
            BuiltinFn::OuterProduct => "outerProduct",
            BuiltinFn::Transpose => "transpose",
            BuiltinFn::Determinant => "determinant",
            BuiltinFn::Inverse => "inverse",
            BuiltinFn::LessThan => "lessThan",
            BuiltinFn::LessThanEqual => "lessThanEqual",
            BuiltinFn::GreaterThan => "greaterThan",
            BuiltinFn::GreaterThanEqual => "greaterThanEqual",
            BuiltinFn::Equal => "equal",
            BuiltinFn::NotEqual => "notEqual",
            BuiltinFn::Any => "any",
            BuiltinFn::All => "all",
            BuiltinFn::Not => "not",
            BuiltinFn::UaddCarry => "uaddCarry",
            BuiltinFn::UsubBorrow => "usubBorrow",
            BuiltinFn::UmulExtended => "umulExtended",
            BuiltinFn::ImulExtended => "imulExtended",
            BuiltinFn::BitfieldExtract => "bitfieldExtract",
            BuiltinFn::BitfieldInsert => "bitfieldInsert",
            BuiltinFn::BitfieldReverse => "bitfieldReverse",
            BuiltinFn::BitCount => "bitCount",
            BuiltinFn::FindLSB => "findLSB",
            BuiltinFn::FindMSB => "findMSB",
            BuiltinFn::TextureSize => "textureSize",
            BuiltinFn::TextureQueryLod => "textureQueryLod",
            BuiltinFn::TextureQueryLevels => "textureQueryLevels",
            BuiltinFn::TextureSamples => "textureSamples",
            BuiltinFn::Texture => "texture",
            BuiltinFn::TextureProj => "textureProj",
            BuiltinFn::TextureLod => "textureLod",
            BuiltinFn::TextureOffset => "textureOffset",
            BuiltinFn::TexelFetch => "texelFetch",
            BuiltinFn::TexelFetchOffset => "texelFetchOffset",
            BuiltinFn::TextureProjOffset => "textureProjOffset",
            BuiltinFn::TextureLodOffset => "textureLodOffset",
            BuiltinFn::TextureProjLod => "textureProjLod",
            BuiltinFn::TextureProjLodOffset => "textureProjLodOffset",
            BuiltinFn::TextureGrad => "textureGrad",
            BuiltinFn::TextureGradOffset => "textureGradOffset",
            BuiltinFn::TextureProjGrad => "textureProjGrad",
            BuiltinFn::TextureProjGradOffset => "textureProjGradOffset",
            BuiltinFn::TextureGather => "textureGather",
            BuiltinFn::TextureGatherOffset => "textureGatherOffset",
            BuiltinFn::TextureGatherOffsets => "textureGatherOffsets",
            BuiltinFn::Texture1D => "texture1D",
            BuiltinFn::Texture1DProj => "texture1DProj",
            BuiltinFn::Texture1DLod => "texture1DLod",
            BuiltinFn::Texture1DProjLod => "texture1DProjLod",
            BuiltinFn::Texture2D => "texture2D",
            BuiltinFn::Texture2DProj => "texture2DProj",
            BuiltinFn::Texture2DLod => "texture2DLod",
            BuiltinFn::Texture2DProjLod => "texture2DProjLod",
            BuiltinFn::Texture2DGrad => "texture2DGrad",
            BuiltinFn::Texture2DProjGrad => "texture2DProjGrad",
            BuiltinFn::Texture3D => "texture3D",
            BuiltinFn::Texture3DProj => "texture3DProj",
            BuiltinFn::Texture3DLod => "texture3DLod",
            BuiltinFn::Texture3DProjLod => "texture3DProjLod",
            BuiltinFn::TextureCube => "textureCube",
            BuiltinFn::TextureCubeLod => "textureCubeLod",
            BuiltinFn::Shadow1D => "shadow1D",
            BuiltinFn::Shadow2D => "shadow2D",
            BuiltinFn::Shadow1DProj => "shadow1DProj",
            BuiltinFn::Shadow2DProj => "shadow2DProj",
            BuiltinFn::Shadow1DLod => "shadow1DLod",
            BuiltinFn::Shadow2DLod => "shadow2DLod",
            BuiltinFn::Shadow1DProjLod => "shadow1DProjLod",
            BuiltinFn::Shadow2DProjLod => "shadow2DProjLod",
            BuiltinFn::TextureSize1D => "textureSize1D",
            BuiltinFn::TextureSize2D => "textureSize2D",
            BuiltinFn::TextureSize3D => "textureSize3D",
            BuiltinFn::TextureSizeCube => "textureSizeCube",
            BuiltinFn::TextureSize2DArray => "textureSize2DArray",
            BuiltinFn::AtomicAdd => "atomicAdd",
            BuiltinFn::AtomicMin => "atomicMin",
            BuiltinFn::AtomicMax => "atomicMax",
            BuiltinFn::AtomicAnd => "atomicAnd",
            BuiltinFn::AtomicOr => "atomicOr",
            BuiltinFn::AtomicXor => "atomicXor",
            BuiltinFn::AtomicExchange => "atomicExchange",
            BuiltinFn::AtomicCompSwap => "atomicCompSwap",
            BuiltinFn::ImageSize => "imageSize",
            BuiltinFn::ImageSamples => "imageSamples",
            BuiltinFn::ImageLoad => "imageLoad",
            BuiltinFn::ImageStore => "imageStore",
            BuiltinFn::ImageAtomicAdd => "imageAtomicAdd",
            BuiltinFn::ImageAtomicMin => "imageAtomicMin",
            BuiltinFn::ImageAtomicMax => "imageAtomicMax",
            BuiltinFn::ImageAtomicAnd => "imageAtomicAnd",
            BuiltinFn::ImageAtomicOr => "imageAtomicOr",
            BuiltinFn::ImageAtomicXor => "imageAtomicXor",
            BuiltinFn::ImageAtomicExchange => "imageAtomicExchange",
            BuiltinFn::ImageAtomicCompSwap => "imageAtomicCompSwap",
            BuiltinFn::DFdx => "dFdx",
            BuiltinFn::DFdy => "dFdy",
            BuiltinFn::DFdxFine => "dFdxFine",
            BuiltinFn::DFdyFine => "dFdyFine",
            BuiltinFn::DFdxCoarse => "dFdxCoarse",
            BuiltinFn::DFdyCoarse => "dFdyCoarse",
            BuiltinFn::Fwidth => "fwidth",
            BuiltinFn::FwidthFine => "fwidthFine",
            BuiltinFn::FwidthCoarse => "fwidthCoarse",
            BuiltinFn::InterpolateAtCentroid => "interpolateAtCentroid",
            BuiltinFn::InterpolateAtSample => "interpolateAtSample",
            BuiltinFn::InterpolateAtOffset => "interpolateAtOffset",
            BuiltinFn::Noise1 => "noise1",
            BuiltinFn::Noise2 => "noise2",
            BuiltinFn::Noise3 => "noise3",
            BuiltinFn::Noise4 => "noise4",
            BuiltinFn::EmitVertex => "EmitVertex",
            BuiltinFn::EndPrimitive => "EndPrimitive",
            BuiltinFn::EmitStreamVertex => "EmitStreamVertex",
            BuiltinFn::EndStreamPrimitive => "EndStreamPrimitive",
            BuiltinFn::Barrier => "barrier",
            BuiltinFn::MemoryBarrier => "memoryBarrier",
            BuiltinFn::MemoryBarrierAtomicCounter => "memoryBarrierAtomicCounter",
            BuiltinFn::MemoryBarrierBuffer => "memoryBarrierBuffer",
            BuiltinFn::MemoryBarrierShared => "memoryBarrierShared",
            BuiltinFn::MemoryBarrierImage => "memoryBarrierImage",
            BuiltinFn::GroupMemoryBarrier => "groupMemoryBarrier",
            BuiltinFn::SubgroupBarrier => "subgroupBarrier",
            BuiltinFn::SubgroupMemoryBarrier => "subgroupMemoryBarrier",
            BuiltinFn::SubgroupMemoryBarrierBuffer => "subgroupMemoryBarrierBuffer",
            BuiltinFn::SubgroupMemoryBarrierShared => "subgroupMemoryBarrierShared",
            BuiltinFn::SubgroupMemoryBarrierImage => "subgroupMemoryBarrierImage",
            BuiltinFn::SubgroupElect => "subgroupElect",
            BuiltinFn::SubgroupAll => "subgroupAll",
            BuiltinFn::SubgroupAny => "subgroupAny",
            BuiltinFn::SubgroupAllEqual => "subgroupAllEqual",
            BuiltinFn::SubgroupBroadcast => "subgroupBroadcast",
            BuiltinFn::SubgroupBroadcastFirst => "subgroupBroadcastFirst",
            BuiltinFn::SubgroupBallot => "subgroupBallot",
            BuiltinFn::SubgroupInverseBallot => "subgroupInverseBallot",
            BuiltinFn::SubgroupBallotBitExtract => "subgroupBallotBitExtract",
            BuiltinFn::SubgroupBallotBitCount => "subgroupBallotBitCount",
            BuiltinFn::SubgroupBallotInclusiveBitCount => "subgroupBallotInclusiveBitCount",
            BuiltinFn::SubgroupBallotExclusiveBitCount => "subgroupBallotExclusiveBitCount",
            BuiltinFn::SubgroupBallotFindLSB => "subgroupBallotFindLSB",
            BuiltinFn::SubgroupBallotFindMSB => "subgroupBallotFindMSB",
            BuiltinFn::SubgroupShuffle => "subgroupShuffle",
            BuiltinFn::SubgroupShuffleXor => "subgroupShuffleXor",
            BuiltinFn::SubgroupShuffleUp => "subgroupShuffleUp",
            BuiltinFn::SubgroupShuffleDown => "subgroupShuffleDown",
            BuiltinFn::SubgroupAdd => "subgroupAdd",
            BuiltinFn::SubgroupMul => "subgroupMul",
            BuiltinFn::SubgroupMin => "subgroupMin",
            BuiltinFn::SubgroupMax => "subgroupMax",
            BuiltinFn::SubgroupAnd => "subgroupAnd",
            BuiltinFn::SubgroupOr => "subgroupOr",
            BuiltinFn::SubgroupXor => "subgroupXor",
            BuiltinFn::SubgroupInclusiveAdd => "subgroupInclusiveAdd",
            BuiltinFn::SubgroupInclusiveMul => "subgroupInclusiveMul",
            BuiltinFn::SubgroupInclusiveMin => "subgroupInclusiveMin",
            BuiltinFn::SubgroupInclusiveMax => "subgroupInclusiveMax",
            BuiltinFn::SubgroupInclusiveAnd => "subgroupInclusiveAnd",
            BuiltinFn::SubgroupInclusiveOr => "subgroupInclusiveOr",
            BuiltinFn::SubgroupInclusiveXor => "subgroupInclusiveXor",
            BuiltinFn::SubgroupExclusiveAdd => "subgroupExclusiveAdd",
            BuiltinFn::SubgroupExclusiveMul => "subgroupExclusiveMul",
            BuiltinFn::SubgroupExclusiveMin => "subgroupExclusiveMin",
            BuiltinFn::SubgroupExclusiveMax => "subgroupExclusiveMax",
            BuiltinFn::SubgroupExclusiveAnd => "subgroupExclusiveAnd",
            BuiltinFn::SubgroupExclusiveOr => "subgroupExclusiveOr",
            BuiltinFn::SubgroupExclusiveXor => "subgroupExclusiveXor",
            BuiltinFn::SubgroupQuadBroadcast => "subgroupQuadBroadcast",
            BuiltinFn::SubgroupQuadSwapHorizontal => "subgroupQuadSwapHorizontal",
            BuiltinFn::SubgroupQuadSwapVertical => "subgroupQuadSwapVertical",
            BuiltinFn::SubgroupQuadSwapDiagonal => "subgroupQuadSwapDiagonal",
        }
    }

    fn ver(number: u32, profile: Profile) -> VersionDirective {
        VersionDirective {
            number,
            profile,
            span: Span::SYNTHETIC,
        }
    }

    const STAGES: [StageKind; 6] = [
        StageKind::Vertex,
        StageKind::TessControl,
        StageKind::TessEvaluation,
        StageKind::Geometry,
        StageKind::Fragment,
        StageKind::Compute,
    ];

    fn test_context(stage: StageKind, version: VersionDirective) -> BuiltinContext<'static> {
        static LIMITS: std::sync::LazyLock<GlslLimits> =
            std::sync::LazyLock::new(GlslLimits::default);
        BuiltinContext {
            stage,
            version,
            extensions: &[],
            span: Span::SYNTHETIC,
            glsl_limits: &LIMITS,
            gl_in_extent: None,
            gl_out_extent: None,
            force_compatibility_builtins: false,
            allow_compute_compatibility_state: true,
            allow_undeclared_extension_builtins: true,
            allow_non_fragment_texture_bias: true,
        }
    }

    #[test]
    fn modern_core_declares_all_noise_signatures() {
        let mut types = TypeArena::new();
        let version = ver(460, Profile::Core);
        for (name, builtin, size) in [
            ("noise1", BuiltinFn::Noise1, None),
            ("noise2", BuiltinFn::Noise2, Some(VecSize::Two)),
            ("noise3", BuiltinFn::Noise3, Some(VecSize::Three)),
            ("noise4", BuiltinFn::Noise4, Some(VecSize::Four)),
        ] {
            let overloads = lookup_builtin_overloads(
                name,
                &test_context(StageKind::Fragment, version),
                &mut types,
            );
            let ret = gen_ty(&mut types, ScalarTy::F32, size);
            assert_eq!(overloads.len(), ALL_SIZES.len());
            for (overload, arg_size) in overloads.iter().zip(ALL_SIZES) {
                let arg = gen_ty(&mut types, ScalarTy::F32, arg_size);
                assert_eq!(overload.builtin, builtin);
                assert_eq!(overload.ret_ty, ret);
                assert_eq!(overload.params, [param_in(arg)]);
                assert!(overload.availability.is_empty());
            }
        }
    }

    #[test]
    fn vertex_builtin_ids_keep_glsl_signedness() {
        let mut types = TypeArena::new();
        let v450 = ver(450, Profile::Core);

        let vid = lookup_builtin_var(
            "gl_VertexID",
            &test_context(StageKind::Vertex, v450),
            &mut types,
        )
        .unwrap();
        assert_eq!(vid.var, BuiltinVar::VertexId);
        assert_eq!(types.get(vid.ty), &Type::Scalar(ScalarTy::I32));
        assert!(!vid.writable);

        let vidx = lookup_builtin_var(
            "gl_VertexIndex",
            &test_context(StageKind::Vertex, v450),
            &mut types,
        )
        .unwrap();
        assert_eq!(vidx.var, BuiltinVar::VertexIndex);
        assert_eq!(types.get(vidx.ty), &Type::Scalar(ScalarTy::I32));

        let iid = lookup_builtin_var(
            "gl_InstanceID",
            &test_context(StageKind::Vertex, v450),
            &mut types,
        )
        .unwrap();
        assert_eq!(types.get(iid.ty), &Type::Scalar(ScalarTy::I32));

        let iidx = lookup_builtin_var(
            "gl_InstanceIndex",
            &test_context(StageKind::Vertex, v450),
            &mut types,
        )
        .unwrap();
        assert_eq!(types.get(iidx.ty), &Type::Scalar(ScalarTy::I32));

        assert!(
            lookup_builtin_var(
                "gl_VertexID",
                &test_context(StageKind::Fragment, v450),
                &mut types
            )
            .is_none()
        );
    }

    #[test]
    fn per_vertex_block_members_follow_the_desktop_compatibility_profile() {
        let mut types = TypeArena::new();
        for (name, stage) in [
            ("gl_in", StageKind::TessControl),
            ("gl_in", StageKind::TessEvaluation),
            ("gl_in", StageKind::Geometry),
            ("gl_out", StageKind::TessControl),
        ] {
            for profile in [Profile::Core, Profile::Compatibility] {
                let info =
                    lookup_builtin_var(name, &test_context(stage, ver(460, profile)), &mut types)
                        .unwrap();
                let elem = types.get(info.ty).elem_ty().unwrap();
                let Type::Struct(block) = types.get(elem) else {
                    panic!("{name} must be an array of gl_PerVertex blocks");
                };
                let mut expected = vec![
                    "gl_Position",
                    "gl_PointSize",
                    "gl_ClipDistance",
                    "gl_CullDistance",
                ];
                if profile == Profile::Compatibility {
                    expected.extend([
                        "gl_ClipVertex",
                        "gl_FrontColor",
                        "gl_BackColor",
                        "gl_FrontSecondaryColor",
                        "gl_BackSecondaryColor",
                        "gl_TexCoord",
                        "gl_FogFragCoord",
                    ]);
                }
                let names: Vec<_> = block
                    .fields
                    .iter()
                    .map(|field| field.name.as_str())
                    .collect();
                assert_eq!(names, expected, "{stage:?} {profile:?} {name}");
            }
        }
    }

    #[test]
    fn compat_profile_visibility_predicates() {
        let mut types = TypeArena::new();
        let forced_denial = BuiltinAvailability {
            restriction: BuiltinRestriction::ForcedCompatibility,
            allowed: false,
        };
        for (name, stage, version, expected) in [
            (
                "gl_Vertex",
                StageKind::Vertex,
                ver(120, Profile::Compatibility),
                None,
            ),
            (
                "gl_Vertex",
                StageKind::Vertex,
                ver(330, Profile::Core),
                Some(forced_denial),
            ),
            (
                "gl_Vertex",
                StageKind::Vertex,
                ver(100, Profile::Es),
                Some(forced_denial),
            ),
            (
                "gl_FragColor",
                StageKind::Fragment,
                ver(100, Profile::Es),
                None,
            ),
            (
                "gl_FragColor",
                StageKind::Fragment,
                ver(300, Profile::Es),
                Some(forced_denial),
            ),
            (
                "gl_FragColor",
                StageKind::Fragment,
                ver(330, Profile::Core),
                Some(forced_denial),
            ),
        ] {
            let ctx = test_context(stage, version);
            let info = lookup_builtin_var(name, &ctx, &mut types).unwrap();
            assert_eq!(
                info.availability,
                expected.into_iter().collect::<Vec<_>>(),
                "{name} {version:?}"
            );
        }
        let frag_compat = test_context(StageKind::Fragment, ver(460, Profile::Compatibility));
        let fog = lookup_builtin_var("gl_Fog", &frag_compat, &mut types).unwrap();
        let Type::Struct(def) = types.get(fog.ty) else {
            panic!("expected gl_FogParameters");
        };
        let names: Vec<_> = def.fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["color", "density", "start", "end", "scale"]);

        let mut ctx = test_context(StageKind::Vertex, ver(460, Profile::Core));
        assert!(lookup_builtin_var("gl_FragColor", &ctx, &mut types).is_none());
        assert_eq!(
            lookup_builtin_overloads("ftransform", &ctx, &mut types)[0].availability,
            [forced_denial]
        );
        ctx.force_compatibility_builtins = true;
        assert_eq!(
            lookup_builtin_overloads("ftransform", &ctx, &mut types)[0].availability,
            [BuiltinAvailability {
                allowed: true,
                ..forced_denial
            }]
        );
        ctx.stage = StageKind::Fragment;
        assert!(lookup_builtin_overloads("ftransform", &ctx, &mut types).is_empty());
        ctx.force_compatibility_builtins = false;
        assert!(
            lookup_builtin_overloads("texture2D", &ctx, &mut types)
                .iter()
                .all(|o| o.availability == [forced_denial])
        );
        ctx.version = ver(100, Profile::Es);
        assert!(
            lookup_builtin_overloads("texture2D", &ctx, &mut types)
                .iter()
                .all(|o| o.availability.is_empty())
        );
    }

    #[test]
    fn stage_specific_variables_keep_their_directions() {
        let mut types = TypeArena::new();
        let v460 = ver(460, Profile::Core);

        let prim_geom = lookup_builtin_var(
            "gl_PrimitiveID",
            &test_context(StageKind::Geometry, v460),
            &mut types,
        )
        .unwrap();
        assert!(prim_geom.writable);
        let prim_frag = lookup_builtin_var(
            "gl_PrimitiveID",
            &test_context(StageKind::Fragment, v460),
            &mut types,
        )
        .unwrap();
        assert!(!prim_frag.writable);
        assert!(
            lookup_builtin_var(
                "gl_PrimitiveID",
                &test_context(StageKind::Vertex, v460),
                &mut types
            )
            .is_none()
        );

        let tess_out_tcs = lookup_builtin_var(
            "gl_TessLevelOuter",
            &test_context(StageKind::TessControl, v460),
            &mut types,
        )
        .unwrap();
        assert!(tess_out_tcs.writable);
        let tess_out_tes = lookup_builtin_var(
            "gl_TessLevelOuter",
            &test_context(StageKind::TessEvaluation, v460),
            &mut types,
        )
        .unwrap();
        assert!(!tess_out_tes.writable);
        assert!(
            lookup_builtin_var(
                "gl_out",
                &test_context(StageKind::TessControl, v460),
                &mut types
            )
            .is_some()
        );
        assert!(
            lookup_builtin_var(
                "gl_out",
                &test_context(StageKind::Geometry, v460),
                &mut types
            )
            .is_none()
        );
        assert!(
            lookup_builtin_var(
                "gl_in",
                &test_context(StageKind::Geometry, v460),
                &mut types
            )
            .is_some()
        );

        assert!(
            lookup_builtin_var(
                "gl_SubgroupID",
                &test_context(StageKind::Compute, v460),
                &mut types
            )
            .is_some()
        );
        assert!(
            lookup_builtin_var(
                "gl_SubgroupID",
                &test_context(StageKind::Fragment, v460),
                &mut types
            )
            .is_none()
        );
        assert!(
            lookup_builtin_var(
                "gl_SubgroupSize",
                &test_context(StageKind::Fragment, v460),
                &mut types
            )
            .is_some()
        );
    }

    #[test]
    fn extension_restrictions_follow_the_directive_at_the_use() {
        let mut types = TypeArena::new();
        let directives = [
            ("all", ExtensionBehavior::Disable, 50),
            (TRINARY_MINMAX, ExtensionBehavior::Warn, 20),
            (TRINARY_MINMAX, ExtensionBehavior::Enable, 30),
            (TRINARY_MINMAX, ExtensionBehavior::Disable, 40),
            ("all", ExtensionBehavior::Warn, 10),
            (TRINARY_MINMAX, ExtensionBehavior::Require, 60),
        ]
        .map(|(name, behavior, start)| ExtensionDirective {
            name: name.to_owned(),
            behavior,
            span: Span::new(start, start + 1),
        });
        let mut ctx = BuiltinContext {
            extensions: &directives,
            allow_undeclared_extension_builtins: false,
            ..test_context(StageKind::Fragment, ver(460, Profile::Core))
        };
        let denied = Some(BuiltinAvailability {
            restriction: BuiltinRestriction::Extension(TRINARY_MINMAX),
            allowed: false,
        });
        let warn = Some(BuiltinAvailability {
            restriction: BuiltinRestriction::WarnExtension(TRINARY_MINMAX),
            allowed: true,
        });
        for (start, expected) in [
            (5, denied),
            (15, warn),
            (25, warn),
            (35, None),
            (45, denied),
            (55, denied),
            (65, None),
        ] {
            ctx.span = Span::new(start, start + 1);
            let candidates = lookup_builtin_overloads("min3", &ctx, &mut types);
            assert!(!candidates.is_empty());
            assert!(
                candidates
                    .iter()
                    .all(|o| o.availability.as_slice() == expected.as_slice())
            );
        }
        ctx.span = Span::new(45, 46);
        ctx.allow_undeclared_extension_builtins = true;
        let candidates = lookup_builtin_overloads("min3", &ctx, &mut types);
        assert_eq!(
            candidates[0].availability,
            [BuiltinAvailability {
                restriction: BuiltinRestriction::Extension(TRINARY_MINMAX),
                allowed: true,
            }]
        );

        ctx.span = Span::new(65, 66);
        for name in ["textureSize2D", "texelFetch2D"] {
            let candidates = lookup_builtin_overloads(name, &ctx, &mut types);
            assert!(!candidates.is_empty());
            assert!(candidates.iter().all(|o| o.availability
                == [BuiltinAvailability {
                    restriction: BuiltinRestriction::Extension(GPU_SHADER4),
                    allowed: true,
                }]));
        }
        for name in ["textureSize", "texelFetch"] {
            assert!(
                lookup_builtin_overloads(name, &ctx, &mut types)
                    .iter()
                    .all(|o| o.availability.is_empty())
            );
        }
    }

    #[test]
    fn subgroup_directives_control_individual_features_and_imply_basic() {
        let mut types = TypeArena::new();
        let ballot = [ExtensionDirective {
            name: SUBGROUP_BALLOT.to_owned(),
            behavior: ExtensionBehavior::Require,
            span: Span::new(0, 1),
        }];
        let mut ctx = BuiltinContext {
            extensions: &ballot,
            allow_undeclared_extension_builtins: false,
            ..test_context(StageKind::Compute, ver(460, Profile::Core))
        };
        for (name, extension) in [
            ("subgroupElect", SUBGROUP_BASIC),
            ("subgroupAny", SUBGROUP_VOTE),
            ("subgroupExclusiveXor", SUBGROUP_ARITHMETIC),
            ("subgroupBroadcast", SUBGROUP_BALLOT),
            ("subgroupShuffle", SUBGROUP_SHUFFLE),
            ("subgroupShuffleDown", SUBGROUP_SHUFFLE_RELATIVE),
            ("subgroupQuadSwapVertical", SUBGROUP_QUAD),
        ] {
            let expected = (!matches!(extension, SUBGROUP_BALLOT | SUBGROUP_BASIC)).then_some(
                BuiltinAvailability {
                    restriction: BuiltinRestriction::Extension(extension),
                    allowed: false,
                },
            );
            let candidates = lookup_builtin_overloads(name, &ctx, &mut types);
            assert!(!candidates.is_empty(), "{name}");
            assert!(
                candidates
                    .iter()
                    .all(|o| o.availability.as_slice() == expected.as_slice()),
                "{name}"
            );
        }
        for name in ["gl_NumSubgroups", "gl_SubgroupSize", "gl_SubgroupEqMask"] {
            assert!(
                lookup_builtin_var(name, &ctx, &mut types)
                    .unwrap()
                    .availability
                    .is_empty()
            );
        }

        let umbrella = [ExtensionDirective {
            name: "GL_KHR_shader_subgroup".to_owned(),
            behavior: ExtensionBehavior::Enable,
            span: Span::new(0, 1),
        }];
        ctx.extensions = &umbrella;
        assert_eq!(
            lookup_builtin_var("gl_SubgroupSize", &ctx, &mut types)
                .unwrap()
                .availability,
            [BuiltinAvailability {
                restriction: BuiltinRestriction::Extension(SUBGROUP_BASIC),
                allowed: false,
            }],
        );
    }

    #[test]
    fn compatibility_compute_relaxation_only_applies_to_existing_uniforms() {
        let mut types = TypeArena::new();
        let mut ctx = test_context(StageKind::Compute, ver(460, Profile::Compatibility));
        for allowed in [false, true] {
            ctx.allow_compute_compatibility_state = allowed;
            for name in ["gl_ModelViewMatrix", "gl_Fog", "gl_TextureMatrix"] {
                assert_eq!(
                    lookup_builtin_var(name, &ctx, &mut types)
                        .unwrap()
                        .availability,
                    [BuiltinAvailability {
                        restriction: BuiltinRestriction::ComputeCompatibilityState,
                        allowed,
                    },]
                );
            }
            assert!(
                lookup_builtin_var("gl_MaxTextureCoords", &ctx, &mut types)
                    .unwrap()
                    .availability
                    .is_empty()
            );
            assert!(lookup_builtin_var("gl_NormalScale", &ctx, &mut types).is_none());
            assert!(lookup_builtin_var("gl_ClipVertex", &ctx, &mut types).is_none());
        }
    }

    #[test]
    fn bias_restriction_follows_the_winning_signature() {
        use crate::diag::DiagnosticBag;
        use crate::sema::overload::{OverloadCandidate, resolve_overload};

        let mut types = TypeArena::new();
        let smp = sampler_ty(
            &mut types,
            ImageDim::D2,
            false,
            false,
            false,
            SampledKind::Float,
        );
        let shadow = sampler_ty(
            &mut types,
            ImageDim::D2,
            false,
            false,
            true,
            SampledKind::Float,
        );
        let uv = types.vec(ScalarTy::F32, VecSize::Two);
        let uvw = types.vec(ScalarTy::F32, VecSize::Three);
        let offset = types.vec(ScalarTy::I32, VecSize::Two);
        let bias = types.scalar(ScalarTy::F32);

        for stage in [StageKind::Vertex, StageKind::Fragment] {
            for allowed in [false, true] {
                let ctx = BuiltinContext {
                    allow_non_fragment_texture_bias: allowed,
                    ..test_context(stage, ver(460, Profile::Compatibility))
                };
                for (name, plain_args, builtin) in [
                    ("texture", vec![smp, uv], BuiltinFn::Texture),
                    (
                        "textureOffset",
                        vec![smp, uv, offset],
                        BuiltinFn::TextureOffset,
                    ),
                    ("textureProj", vec![smp, uvw], BuiltinFn::TextureProj),
                    ("texture2D", vec![smp, uv], BuiltinFn::Texture2D),
                    ("shadow2D", vec![shadow, uvw], BuiltinFn::Shadow2D),
                ] {
                    let candidates: Vec<_> = lookup_builtin_overloads(name, &ctx, &mut types)
                        .into_iter()
                        .map(OverloadCandidate::Builtin)
                        .collect();
                    let mut biased_args = plain_args.clone();
                    biased_args.push(bias);
                    for args in [plain_args, biased_args] {
                        let mut diags = DiagnosticBag::new(8);
                        let resolved = resolve_overload(
                            name,
                            &args,
                            &candidates,
                            &types,
                            ctx.span,
                            None,
                            stage,
                            &mut diags,
                        )
                        .unwrap();
                        let OverloadCandidate::Builtin(selected) =
                            &candidates[resolved.candidate_index]
                        else {
                            panic!("expected a built-in signature");
                        };
                        let expected = (stage == StageKind::Vertex && args.last() == Some(&bias))
                            .then_some(BuiltinAvailability {
                                restriction: BuiltinRestriction::NonFragmentBias,
                                allowed,
                            });
                        assert_eq!(selected.builtin, builtin);
                        assert_eq!(resolved.param_tys, args);
                        assert_eq!(
                            selected.availability.as_slice(),
                            expected.as_slice(),
                            "{name}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn implementation_limits_are_typed_caller_constants_in_all_stages() {
        let limits = GlslLimits {
            max_vertex_attribs: 43,
            max_compute_work_group_size: [144, 55, 46],
            ..GlslLimits::default()
        };
        let mut types = TypeArena::new();
        for stage in STAGES {
            for profile in [Profile::Core, Profile::Compatibility, Profile::Es] {
                let ctx = BuiltinContext {
                    glsl_limits: &limits,
                    ..test_context(stage, ver(460, profile))
                };
                for &limit in GlslLimit::ALL {
                    let info = lookup_builtin_var(limit.name(), &ctx, &mut types).unwrap();
                    assert_eq!(info.name, limit.name());
                    assert_eq!(info.var, BuiltinVar::Limit(limit));
                    assert!(!info.writable);
                    let expected_ty = match limit {
                        GlslLimit::MaxComputeWorkGroupCount
                        | GlslLimit::MaxComputeWorkGroupSize => Type::Vector {
                            scalar: ScalarTy::I32,
                            size: VecSize::Three,
                        },
                        _ => Type::Scalar(ScalarTy::I32),
                    };
                    assert_eq!(types.get(info.ty), &expected_ty, "{}", info.name);
                    assert_eq!(info.const_value, Some(limits.value(limit, info.ty)));
                    let compatibility_only = matches!(
                        limit,
                        GlslLimit::MaxTextureUnits
                            | GlslLimit::MaxTextureCoords
                            | GlslLimit::MaxClipPlanes
                            | GlslLimit::MaxVaryingFloats
                    );
                    let expected = (compatibility_only && profile != Profile::Compatibility)
                        .then_some(BuiltinAvailability {
                            restriction: BuiltinRestriction::ForcedCompatibility,
                            allowed: false,
                        });
                    assert_eq!(
                        info.availability.as_slice(),
                        expected.as_slice(),
                        "{}",
                        info.name
                    );
                }
            }
        }
        let ctx = BuiltinContext {
            glsl_limits: &limits,
            ..test_context(StageKind::Vertex, ver(460, Profile::Core))
        };
        let attribs = lookup_builtin_var("gl_MaxVertexAttribs", &ctx, &mut types).unwrap();
        assert_eq!(attribs.const_value, Some(ConstValue::I32(43)));
        let workgroup_size =
            lookup_builtin_var("gl_MaxComputeWorkGroupSize", &ctx, &mut types).unwrap();
        assert_eq!(
            workgroup_size.const_value,
            Some(ConstValue::Composite {
                ty: workgroup_size.ty,
                elements: vec![
                    ConstValue::I32(144),
                    ConstValue::I32(55),
                    ConstValue::I32(46)
                ],
            })
        );
    }

    #[test]
    fn builtin_blocks_follow_stage_direction_and_share_canonical_member_types() {
        let mut types = TypeArena::new();
        for stage in STAGES {
            for version in [
                ver(110, Profile::Compatibility),
                ver(460, Profile::Core),
                ver(460, Profile::Compatibility),
            ] {
                let ctx = test_context(stage, version);
                let input = builtin_block_type(BuiltinBlock::VertexInput, &ctx, &mut types);
                assert_eq!(
                    input.is_some(),
                    matches!(
                        stage,
                        StageKind::Geometry | StageKind::TessControl | StageKind::TessEvaluation
                    )
                );
                let output = builtin_block_type(BuiltinBlock::VertexOutput, &ctx, &mut types);
                assert_eq!(
                    output.is_some(),
                    matches!(
                        stage,
                        StageKind::Vertex
                            | StageKind::Geometry
                            | StageKind::TessControl
                            | StageKind::TessEvaluation
                    )
                );
                let frag = builtin_block_type(BuiltinBlock::FragmentInput, &ctx, &mut types);
                assert_eq!(
                    frag.is_some(),
                    stage == StageKind::Fragment && version.profile == Profile::Compatibility
                );

                if let Some(frag) = frag {
                    let Type::Struct(block) = types.get(frag).clone() else {
                        panic!("expected gl_PerFragment struct");
                    };
                    assert!(block.is_interface_block);
                    assert_eq!(block.name.as_deref(), Some("gl_PerFragment"));
                    assert_eq!(
                        block
                            .fields
                            .iter()
                            .map(|f| f.name.as_str())
                            .collect::<Vec<_>>(),
                        [
                            "gl_FogFragCoord",
                            "gl_TexCoord",
                            "gl_Color",
                            "gl_SecondaryColor"
                        ]
                    );
                    for field in block.fields {
                        let info = lookup_builtin_var(&field.name, &ctx, &mut types).unwrap();
                        assert_eq!(field.ty, info.ty);
                        assert!(!info.writable);
                    }
                }
                let clip = lookup_builtin_var("gl_ClipVertex", &ctx, &mut types);
                assert_eq!(
                    clip.is_some(),
                    matches!(
                        stage,
                        StageKind::Vertex | StageKind::Geometry | StageKind::TessEvaluation
                    )
                );
                if let Some(clip) = clip {
                    assert!(clip.writable);
                    assert_eq!(
                        types.get(clip.ty),
                        &Type::Vector {
                            scalar: ScalarTy::F32,
                            size: VecSize::Four
                        }
                    );
                }
            }
        }
    }

    #[test]
    fn builtin_array_types_use_exact_outer_and_fixed_inner_extents() {
        let mut types = TypeArena::new();
        let limits = GlslLimits {
            max_texture_coords: 13,
            max_draw_buffers: 17,
            max_samples: 65,
            ..GlslLimits::default()
        };
        for (name, stage, expected, writable) in [
            ("gl_in", StageKind::Geometry, ArraySize::Constant(6), false),
            (
                "gl_in",
                StageKind::TessEvaluation,
                ArraySize::Constant(42),
                false,
            ),
            (
                "gl_out",
                StageKind::TessControl,
                ArraySize::Constant(7),
                true,
            ),
            (
                "gl_ClipDistance",
                StageKind::Vertex,
                ArraySize::Runtime,
                true,
            ),
            (
                "gl_CullDistance",
                StageKind::Fragment,
                ArraySize::Runtime,
                false,
            ),
            ("gl_TexCoord", StageKind::Vertex, ArraySize::Runtime, true),
            (
                "gl_SampleMask",
                StageKind::Fragment,
                ArraySize::Runtime,
                true,
            ),
            (
                "gl_SampleMaskIn",
                StageKind::Fragment,
                ArraySize::Constant(3),
                false,
            ),
            (
                "gl_FragData",
                StageKind::Fragment,
                ArraySize::Constant(17),
                true,
            ),
            (
                "gl_TextureMatrix",
                StageKind::TessControl,
                ArraySize::Constant(13),
                false,
            ),
            (
                "gl_TextureMatrixInverse",
                StageKind::Vertex,
                ArraySize::Constant(13),
                false,
            ),
            (
                "gl_TextureMatrixTranspose",
                StageKind::Vertex,
                ArraySize::Constant(13),
                false,
            ),
            (
                "gl_TextureMatrixInverseTranspose",
                StageKind::Vertex,
                ArraySize::Constant(13),
                false,
            ),
        ] {
            let ctx = BuiltinContext {
                glsl_limits: &limits,
                gl_in_extent: match stage {
                    StageKind::Geometry => Some(6),
                    StageKind::TessEvaluation => Some(42),
                    _ => None,
                },
                gl_out_extent: Some(7),
                ..test_context(stage, ver(460, Profile::Compatibility))
            };
            let info = lookup_builtin_var(name, &ctx, &mut types).unwrap();
            assert_eq!(info.writable, writable, "{name}");
            let &Type::Array { elem, size, .. } = types.get(info.ty) else {
                panic!("expected an array for {name}");
            };
            assert_eq!(size, expected, "{name}");
            if let Type::Struct(block) = types.get(elem) {
                for field in &block.fields {
                    if matches!(
                        field.name.as_str(),
                        "gl_ClipDistance" | "gl_CullDistance" | "gl_TexCoord"
                    ) {
                        assert!(matches!(
                            types.get(field.ty),
                            Type::Array {
                                size: ArraySize::Runtime,
                                ..
                            }
                        ));
                    }
                }
            }
        }
        let ctx = test_context(StageKind::Geometry, ver(460, Profile::Core));
        let pending = lookup_builtin_var("gl_in", &ctx, &mut types).unwrap();
        assert!(matches!(
            types.get(pending.ty),
            Type::Array {
                size: ArraySize::Runtime,
                ..
            }
        ));
    }

    #[test]
    fn uniform_state_is_readonly_with_caller_extents() {
        let mut types = TypeArena::new();
        let limits = GlslLimits {
            max_lights: 3,
            max_clip_planes: 11,
            max_texture_units: 5,
            max_texture_coords: 7,
            ..GlslLimits::default()
        };
        for stage in STAGES {
            for profile in [Profile::Core, Profile::Compatibility, Profile::Es] {
                let ctx = BuiltinContext {
                    glsl_limits: &limits,
                    ..test_context(stage, ver(460, profile))
                };
                for &state in BUILTIN_STATES {
                    let info = lookup_builtin_var(state.name(), &ctx, &mut types);
                    let fragment_only =
                        matches!(state, BuiltinState::DepthRange | BuiltinState::NumSamples);
                    assert_eq!(
                        info.is_some(),
                        if fragment_only {
                            stage == StageKind::Fragment && profile != Profile::Es
                        } else {
                            stage != StageKind::Compute
                        },
                        "{}",
                        state.name()
                    );
                    if let Some(info) = info {
                        assert_eq!(info.var, BuiltinVar::State(state));
                        assert!(!info.writable);
                        assert!(info.const_value.is_none());
                        let force_only = !fragment_only && profile != Profile::Compatibility;
                        assert_eq!(
                            info.availability.as_slice(),
                            force_only
                                .then_some(BuiltinAvailability {
                                    restriction: BuiltinRestriction::ForcedCompatibility,
                                    allowed: false,
                                })
                                .as_slice()
                        );
                    }
                }
            }
        }

        let ctx = BuiltinContext {
            glsl_limits: &limits,
            ..test_context(StageKind::Fragment, ver(460, Profile::Compatibility))
        };
        for (name, length) in [
            ("gl_ClipPlane", 11),
            ("gl_TextureEnvColor", 5),
            ("gl_EyePlaneT", 7),
            ("gl_ObjectPlaneQ", 7),
            ("gl_FrontLightProduct", 3),
            ("gl_BackLightProduct", 3),
            ("gl_LightSource", 3),
        ] {
            let info = lookup_builtin_var(name, &ctx, &mut types).unwrap();
            assert!(
                matches!(types.get(info.ty), Type::Array { size: ArraySize::Constant(size), .. } if *size == length)
            );
        }
        let light = lookup_builtin_var("gl_LightSource", &ctx, &mut types).unwrap();
        let Some(elem) = types.get(light.ty).elem_ty() else {
            panic!("expected light source array");
        };
        let Type::Struct(source) = types.get(elem) else {
            panic!("expected light source parameters");
        };
        assert_eq!(
            source
                .fields
                .iter()
                .map(|field| field.name.as_str())
                .collect::<Vec<_>>(),
            [
                "ambient",
                "diffuse",
                "specular",
                "position",
                "halfVector",
                "spotDirection",
                "spotExponent",
                "spotCutoff",
                "spotCosCutoff",
                "constantAttenuation",
                "linearAttenuation",
                "quadraticAttenuation",
            ]
        );
        assert_eq!(
            types.get(source.fields[5].ty),
            &Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Three
            }
        );
        let samples = lookup_builtin_var("gl_NumSamples", &ctx, &mut types).unwrap();
        assert_eq!(types.get(samples.ty), &Type::Scalar(ScalarTy::I32));
    }

    #[test]
    fn key_function_signatures_and_param_directions() {
        let mut types = TypeArena::new();
        let v460 = ver(460, Profile::Compatibility);

        let modf_ops =
            lookup_builtin_overloads("modf", &test_context(StageKind::Fragment, v460), &mut types);
        assert_eq!(modf_ops.len(), 8);
        assert!(modf_ops.iter().all(|o| {
            o.params.len() == 2
                && o.params[0].dir == ParamDir::In
                && o.params[1].dir == ParamDir::Out
        }));

        let atomic_ops = lookup_builtin_overloads(
            "atomicCompSwap",
            &test_context(StageKind::Compute, v460),
            &mut types,
        );
        assert_eq!(atomic_ops.len(), 2);
        assert!(atomic_ops.iter().all(|o| {
            o.params.len() == 3
                && o.params[0].dir == ParamDir::InOut
                && o.params[1].dir == ParamDir::In
                && o.params[2].dir == ParamDir::In
        }));

        let outer_ops = lookup_builtin_overloads(
            "outerProduct",
            &test_context(StageKind::Vertex, v460),
            &mut types,
        );
        let vec3_ty = types.vec(ScalarTy::F32, VecSize::Three);
        let vec2_ty = types.vec(ScalarTy::F32, VecSize::Two);
        let mat2x3_ty = types.mat(ScalarTy::F32, VecSize::Two, VecSize::Three);
        assert!(outer_ops.iter().any(|o| {
            o.params.len() == 2
                && o.params[0].ty == vec3_ty
                && o.params[1].ty == vec2_ty
                && o.ret_ty == mat2x3_ty
        }));

        let lsb_ops = lookup_builtin_overloads(
            "findLSB",
            &test_context(StageKind::Compute, v460),
            &mut types,
        );
        let uvec3_ty = types.vec(ScalarTy::U32, VecSize::Three);
        let ivec3_ty = types.vec(ScalarTy::I32, VecSize::Three);
        assert!(lsb_ops.iter().any(|o| {
            o.params.len() == 1 && o.params[0].ty == uvec3_ty && o.ret_ty == ivec3_ty
        }));

        let shadow2d_ops = lookup_builtin_overloads(
            "shadow2D",
            &test_context(StageKind::Fragment, v460),
            &mut types,
        );
        let vec4_ty = types.vec(ScalarTy::F32, VecSize::Four);
        assert!(!shadow2d_ops.is_empty());
        assert!(shadow2d_ops.iter().all(|o| o.ret_ty == vec4_ty));

        let size2d_ops = lookup_builtin_overloads(
            "textureSize2D",
            &test_context(StageKind::Fragment, v460),
            &mut types,
        );
        let ivec2_ty = types.vec(ScalarTy::I32, VecSize::Two);
        assert_eq!(size2d_ops.len(), 4);
        assert!(size2d_ops.iter().all(|o| {
            o.ret_ty == ivec2_ty
                && matches!(
                    types.get(o.params[0].ty),
                    Type::CombinedSampler {
                        dim: ImageDim::D2,
                        arrayed: false,
                        ..
                    }
                )
        }));

        let quad_ops = lookup_builtin_overloads(
            "subgroupQuadSwapHorizontal",
            &test_context(StageKind::Fragment, v460),
            &mut types,
        );
        assert_eq!(quad_ops.len(), 20);
        assert!(
            quad_ops
                .iter()
                .all(|o| o.params.len() == 1 && o.ret_ty == o.params[0].ty)
        );

        let img_exch = lookup_builtin_overloads(
            "imageAtomicExchange",
            &test_context(StageKind::Compute, v460),
            &mut types,
        );
        let f32_ty = types.scalar(ScalarTy::F32);
        assert!(img_exch.iter().any(|o| o.ret_ty == f32_ty));
        let img_add = lookup_builtin_overloads(
            "imageAtomicAdd",
            &test_context(StageKind::Compute, v460),
            &mut types,
        );
        assert!(!img_add.iter().any(|o| o.ret_ty == f32_ty));
    }

    #[test]
    fn trinary_minmax_overloads_without_an_extension_directive() {
        let mut types = TypeArena::new();
        let version = ver(460, Profile::Core);
        for (name, builtin) in [
            ("min3", BuiltinFn::Min3),
            ("max3", BuiltinFn::Max3),
            ("mid3", BuiltinFn::Mid3),
        ] {
            let overloads = lookup_builtin_overloads(
                name,
                &test_context(StageKind::Fragment, version),
                &mut types,
            );
            assert_eq!(overloads.len(), 12, "{name}");
            for scalar in [ScalarTy::F32, ScalarTy::I32, ScalarTy::U32] {
                for ty in [
                    types.scalar(scalar),
                    types.vec(scalar, VecSize::Two),
                    types.vec(scalar, VecSize::Three),
                    types.vec(scalar, VecSize::Four),
                ] {
                    assert!(
                        overloads.iter().any(|overload| {
                            overload.builtin == builtin
                                && overload.ret_ty == ty
                                && overload.params.len() == 3
                                && overload
                                    .params
                                    .iter()
                                    .all(|param| param.ty == ty && param.dir == ParamDir::In)
                        }),
                        "missing {name} overload for {:?}",
                        types.get(ty)
                    );
                }
            }
        }
    }

    #[test]
    fn stage_gated_functions_respect_stage_boundaries() {
        let mut types = TypeArena::new();
        let v460 = ver(460, Profile::Core);

        assert!(
            !lookup_builtin_overloads("dFdx", &test_context(StageKind::Fragment, v460), &mut types)
                .is_empty()
        );
        assert!(
            lookup_builtin_overloads("dFdx", &test_context(StageKind::Vertex, v460), &mut types)
                .is_empty()
        );
        assert!(
            !lookup_builtin_overloads(
                "textureQueryLod",
                &test_context(StageKind::Fragment, v460),
                &mut types
            )
            .is_empty()
        );
        assert!(
            lookup_builtin_overloads(
                "textureQueryLod",
                &test_context(StageKind::Compute, v460),
                &mut types
            )
            .is_empty()
        );
        assert!(
            !lookup_builtin_overloads(
                "EmitVertex",
                &test_context(StageKind::Geometry, v460),
                &mut types
            )
            .is_empty()
        );
        assert!(
            lookup_builtin_overloads(
                "EmitVertex",
                &test_context(StageKind::Vertex, v460),
                &mut types
            )
            .is_empty()
        );
        assert!(
            !lookup_builtin_overloads(
                "barrier",
                &test_context(StageKind::Compute, v460),
                &mut types
            )
            .is_empty()
        );
        assert!(
            !lookup_builtin_overloads(
                "barrier",
                &test_context(StageKind::TessControl, v460),
                &mut types
            )
            .is_empty()
        );
        assert!(
            lookup_builtin_overloads(
                "barrier",
                &test_context(StageKind::Fragment, v460),
                &mut types
            )
            .is_empty()
        );
        assert!(
            !lookup_builtin_overloads(
                "groupMemoryBarrier",
                &test_context(StageKind::Compute, v460),
                &mut types
            )
            .is_empty()
        );
        assert!(
            lookup_builtin_overloads(
                "groupMemoryBarrier",
                &test_context(StageKind::Fragment, v460),
                &mut types
            )
            .is_empty()
        );
    }

    #[test]
    fn builtin_overload_counts_are_pinned() {
        let mut types = TypeArena::new();
        let v460_compat = ver(460, Profile::Compatibility);

        let pinned: &[(&str, StageKind, usize)] = &[
            ("radians", StageKind::Fragment, 4),
            ("degrees", StageKind::Fragment, 4),
            ("sin", StageKind::Fragment, 4),
            ("cos", StageKind::Fragment, 4),
            ("tan", StageKind::Fragment, 4),
            ("asin", StageKind::Fragment, 4),
            ("acos", StageKind::Fragment, 4),
            ("atan", StageKind::Fragment, 8),
            ("sinh", StageKind::Fragment, 4),
            ("cosh", StageKind::Fragment, 4),
            ("tanh", StageKind::Fragment, 4),
            ("asinh", StageKind::Fragment, 4),
            ("acosh", StageKind::Fragment, 4),
            ("atanh", StageKind::Fragment, 4),
            ("pow", StageKind::Fragment, 4),
            ("exp", StageKind::Fragment, 4),
            ("log", StageKind::Fragment, 4),
            ("exp2", StageKind::Fragment, 4),
            ("log2", StageKind::Fragment, 4),
            ("sqrt", StageKind::Fragment, 8),
            ("inversesqrt", StageKind::Fragment, 8),
            ("abs", StageKind::Fragment, 12),
            ("sign", StageKind::Fragment, 12),
            ("floor", StageKind::Fragment, 8),
            ("trunc", StageKind::Fragment, 8),
            ("round", StageKind::Fragment, 8),
            ("roundEven", StageKind::Fragment, 8),
            ("ceil", StageKind::Fragment, 8),
            ("fract", StageKind::Fragment, 8),
            ("mod", StageKind::Fragment, 14),
            ("modf", StageKind::Fragment, 8),
            ("min", StageKind::Fragment, 28),
            ("max", StageKind::Fragment, 28),
            ("min3", StageKind::Fragment, 12),
            ("max3", StageKind::Fragment, 12),
            ("mid3", StageKind::Fragment, 12),
            ("clamp", StageKind::Fragment, 28),
            ("mix", StageKind::Fragment, 34),
            ("step", StageKind::Fragment, 14),
            ("smoothstep", StageKind::Fragment, 14),
            ("isnan", StageKind::Fragment, 8),
            ("isinf", StageKind::Fragment, 8),
            ("floatBitsToInt", StageKind::Fragment, 4),
            ("floatBitsToUint", StageKind::Fragment, 4),
            ("intBitsToFloat", StageKind::Fragment, 4),
            ("uintBitsToFloat", StageKind::Fragment, 4),
            ("fma", StageKind::Fragment, 8),
            ("frexp", StageKind::Fragment, 8),
            ("ldexp", StageKind::Fragment, 8),
            ("packUnorm2x16", StageKind::Fragment, 1),
            ("packSnorm2x16", StageKind::Fragment, 1),
            ("packUnorm4x8", StageKind::Fragment, 1),
            ("packSnorm4x8", StageKind::Fragment, 1),
            ("unpackUnorm2x16", StageKind::Fragment, 1),
            ("unpackSnorm2x16", StageKind::Fragment, 1),
            ("unpackUnorm4x8", StageKind::Fragment, 1),
            ("unpackSnorm4x8", StageKind::Fragment, 1),
            ("packHalf2x16", StageKind::Fragment, 1),
            ("unpackHalf2x16", StageKind::Fragment, 1),
            ("packDouble2x32", StageKind::Fragment, 1),
            ("unpackDouble2x32", StageKind::Fragment, 1),
            ("length", StageKind::Fragment, 8),
            ("distance", StageKind::Fragment, 8),
            ("dot", StageKind::Fragment, 8),
            ("cross", StageKind::Fragment, 2),
            ("normalize", StageKind::Fragment, 8),
            ("ftransform", StageKind::Vertex, 1),
            ("faceforward", StageKind::Fragment, 8),
            ("reflect", StageKind::Fragment, 8),
            ("refract", StageKind::Fragment, 8),
            ("matrixCompMult", StageKind::Fragment, 18),
            ("outerProduct", StageKind::Fragment, 18),
            ("transpose", StageKind::Fragment, 18),
            ("determinant", StageKind::Fragment, 6),
            ("inverse", StageKind::Fragment, 6),
            ("lessThan", StageKind::Fragment, 12),
            ("lessThanEqual", StageKind::Fragment, 12),
            ("greaterThan", StageKind::Fragment, 12),
            ("greaterThanEqual", StageKind::Fragment, 12),
            ("equal", StageKind::Fragment, 15),
            ("notEqual", StageKind::Fragment, 15),
            ("any", StageKind::Fragment, 3),
            ("all", StageKind::Fragment, 3),
            ("not", StageKind::Fragment, 3),
            ("uaddCarry", StageKind::Fragment, 4),
            ("usubBorrow", StageKind::Fragment, 4),
            ("umulExtended", StageKind::Fragment, 4),
            ("imulExtended", StageKind::Fragment, 4),
            ("bitfieldExtract", StageKind::Fragment, 8),
            ("bitfieldInsert", StageKind::Fragment, 8),
            ("bitfieldReverse", StageKind::Fragment, 8),
            ("bitCount", StageKind::Fragment, 8),
            ("findLSB", StageKind::Fragment, 8),
            ("findMSB", StageKind::Fragment, 8),
            ("textureSize", StageKind::Fragment, 40),
            ("textureQueryLod", StageKind::Fragment, 27),
            ("textureQueryLevels", StageKind::Fragment, 27),
            ("textureSamples", StageKind::Fragment, 6),
            ("texture", StageKind::Fragment, 56),
            ("textureProj", StageKind::Fragment, 41),
            ("textureLod", StageKind::Fragment, 24),
            ("textureOffset", StageKind::Fragment, 41),
            ("texelFetch", StageKind::Fragment, 27),
            ("texelFetchOffset", StageKind::Fragment, 18),
            ("textureProjOffset", StageKind::Fragment, 41),
            ("textureLodOffset", StageKind::Fragment, 18),
            ("textureProjLod", StageKind::Fragment, 17),
            ("textureProjLodOffset", StageKind::Fragment, 17),
            ("textureGrad", StageKind::Fragment, 30),
            ("textureGradOffset", StageKind::Fragment, 23),
            ("textureProjGrad", StageKind::Fragment, 24),
            ("textureProjGradOffset", StageKind::Fragment, 24),
            ("textureGather", StageKind::Fragment, 35),
            ("textureGatherOffset", StageKind::Fragment, 21),
            ("textureGatherOffsets", StageKind::Fragment, 21),
            ("texture1D", StageKind::Fragment, 6),
            ("texture1DProj", StageKind::Fragment, 12),
            ("texture1DLod", StageKind::Fragment, 3),
            ("texture1DLodARB", StageKind::Fragment, 3),
            ("texture1DProjLod", StageKind::Fragment, 6),
            ("texture1DProjLodARB", StageKind::Fragment, 6),
            ("texture2D", StageKind::Fragment, 6),
            ("texture2DRect", StageKind::Fragment, 3),
            ("texture2DProj", StageKind::Fragment, 12),
            ("texture2DRectProj", StageKind::Fragment, 6),
            ("texture2DLod", StageKind::Fragment, 3),
            ("texture2DLodARB", StageKind::Fragment, 3),
            ("texture2DProjLod", StageKind::Fragment, 6),
            ("texture2DProjLodARB", StageKind::Fragment, 6),
            ("texture2DGrad", StageKind::Fragment, 3),
            ("texture2DGradARB", StageKind::Fragment, 3),
            ("texture2DProjGrad", StageKind::Fragment, 6),
            ("texture2DProjGradARB", StageKind::Fragment, 6),
            ("texture3D", StageKind::Fragment, 6),
            ("texture3DProj", StageKind::Fragment, 6),
            ("texture3DLod", StageKind::Fragment, 3),
            ("texture3DLodARB", StageKind::Fragment, 3),
            ("texture3DProjLod", StageKind::Fragment, 3),
            ("texture3DProjLodARB", StageKind::Fragment, 3),
            ("textureCube", StageKind::Fragment, 6),
            ("textureCubeLod", StageKind::Fragment, 3),
            ("textureCubeLodARB", StageKind::Fragment, 3),
            ("shadow1D", StageKind::Fragment, 2),
            ("shadow2D", StageKind::Fragment, 2),
            ("shadow2DRect", StageKind::Fragment, 1),
            ("shadow1DProj", StageKind::Fragment, 2),
            ("shadow2DProj", StageKind::Fragment, 2),
            ("shadow2DRectProj", StageKind::Fragment, 1),
            ("shadow1DLod", StageKind::Fragment, 1),
            ("shadow1DLodARB", StageKind::Fragment, 1),
            ("shadow2DLod", StageKind::Fragment, 1),
            ("shadow2DLodARB", StageKind::Fragment, 1),
            ("shadow1DProjLod", StageKind::Fragment, 1),
            ("shadow1DProjLodARB", StageKind::Fragment, 1),
            ("shadow2DProjLod", StageKind::Fragment, 1),
            ("shadow2DProjLodARB", StageKind::Fragment, 1),
            ("textureSize1D", StageKind::Fragment, 4),
            ("textureSize2D", StageKind::Fragment, 4),
            ("textureSize3D", StageKind::Fragment, 3),
            ("textureSizeCube", StageKind::Fragment, 4),
            ("textureSize2DArray", StageKind::Fragment, 4),
            ("texelFetch1D", StageKind::Fragment, 3),
            ("texelFetch2D", StageKind::Fragment, 3),
            ("texelFetch3D", StageKind::Fragment, 3),
            ("texelFetch1DArray", StageKind::Fragment, 3),
            ("texelFetch2DArray", StageKind::Fragment, 3),
            ("texelFetchBuffer", StageKind::Fragment, 3),
            ("atomicAdd", StageKind::Compute, 2),
            ("atomicMin", StageKind::Compute, 2),
            ("atomicMax", StageKind::Compute, 2),
            ("atomicAnd", StageKind::Compute, 2),
            ("atomicOr", StageKind::Compute, 2),
            ("atomicXor", StageKind::Compute, 2),
            ("atomicExchange", StageKind::Compute, 2),
            ("atomicCompSwap", StageKind::Compute, 2),
            ("imageSize", StageKind::Compute, 33),
            ("imageSamples", StageKind::Compute, 6),
            ("imageLoad", StageKind::Compute, 33),
            ("imageStore", StageKind::Compute, 33),
            ("imageAtomicAdd", StageKind::Compute, 22),
            ("imageAtomicMin", StageKind::Compute, 22),
            ("imageAtomicMax", StageKind::Compute, 22),
            ("imageAtomicAnd", StageKind::Compute, 22),
            ("imageAtomicOr", StageKind::Compute, 22),
            ("imageAtomicXor", StageKind::Compute, 22),
            ("imageAtomicExchange", StageKind::Compute, 33),
            ("imageAtomicCompSwap", StageKind::Compute, 22),
            ("dFdx", StageKind::Fragment, 4),
            ("dFdy", StageKind::Fragment, 4),
            ("dFdxFine", StageKind::Fragment, 4),
            ("dFdyFine", StageKind::Fragment, 4),
            ("dFdxCoarse", StageKind::Fragment, 4),
            ("dFdyCoarse", StageKind::Fragment, 4),
            ("fwidth", StageKind::Fragment, 4),
            ("fwidthFine", StageKind::Fragment, 4),
            ("fwidthCoarse", StageKind::Fragment, 4),
            ("interpolateAtCentroid", StageKind::Fragment, 4),
            ("interpolateAtSample", StageKind::Fragment, 4),
            ("interpolateAtOffset", StageKind::Fragment, 4),
            ("noise1", StageKind::Fragment, 4),
            ("noise2", StageKind::Fragment, 4),
            ("noise3", StageKind::Fragment, 4),
            ("noise4", StageKind::Fragment, 4),
            ("EmitVertex", StageKind::Geometry, 1),
            ("EndPrimitive", StageKind::Geometry, 1),
            ("EmitStreamVertex", StageKind::Geometry, 1),
            ("EndStreamPrimitive", StageKind::Geometry, 1),
            ("barrier", StageKind::Compute, 1),
            ("memoryBarrier", StageKind::Compute, 1),
            ("memoryBarrierAtomicCounter", StageKind::Compute, 1),
            ("memoryBarrierBuffer", StageKind::Compute, 1),
            ("memoryBarrierShared", StageKind::Compute, 1),
            ("memoryBarrierImage", StageKind::Compute, 1),
            ("groupMemoryBarrier", StageKind::Compute, 1),
            ("subgroupBarrier", StageKind::Compute, 1),
            ("subgroupMemoryBarrier", StageKind::Compute, 1),
            ("subgroupMemoryBarrierBuffer", StageKind::Compute, 1),
            ("subgroupMemoryBarrierShared", StageKind::Compute, 1),
            ("subgroupMemoryBarrierImage", StageKind::Compute, 1),
            ("subgroupElect", StageKind::Compute, 1),
            ("subgroupAll", StageKind::Compute, 1),
            ("subgroupAny", StageKind::Compute, 1),
            ("subgroupAllEqual", StageKind::Compute, 20),
            ("subgroupBroadcast", StageKind::Compute, 20),
            ("subgroupBroadcastFirst", StageKind::Compute, 20),
            ("subgroupBallot", StageKind::Compute, 1),
            ("subgroupInverseBallot", StageKind::Compute, 1),
            ("subgroupBallotBitExtract", StageKind::Compute, 1),
            ("subgroupBallotBitCount", StageKind::Compute, 1),
            ("subgroupBallotInclusiveBitCount", StageKind::Compute, 1),
            ("subgroupBallotExclusiveBitCount", StageKind::Compute, 1),
            ("subgroupBallotFindLSB", StageKind::Compute, 1),
            ("subgroupBallotFindMSB", StageKind::Compute, 1),
            ("subgroupShuffle", StageKind::Compute, 20),
            ("subgroupShuffleXor", StageKind::Compute, 20),
            ("subgroupShuffleUp", StageKind::Compute, 20),
            ("subgroupShuffleDown", StageKind::Compute, 20),
            ("subgroupAdd", StageKind::Compute, 16),
            ("subgroupMul", StageKind::Compute, 16),
            ("subgroupMin", StageKind::Compute, 16),
            ("subgroupMax", StageKind::Compute, 16),
            ("subgroupAnd", StageKind::Compute, 12),
            ("subgroupOr", StageKind::Compute, 12),
            ("subgroupXor", StageKind::Compute, 12),
            ("subgroupInclusiveAdd", StageKind::Compute, 16),
            ("subgroupInclusiveMul", StageKind::Compute, 16),
            ("subgroupInclusiveMin", StageKind::Compute, 16),
            ("subgroupInclusiveMax", StageKind::Compute, 16),
            ("subgroupInclusiveAnd", StageKind::Compute, 12),
            ("subgroupInclusiveOr", StageKind::Compute, 12),
            ("subgroupInclusiveXor", StageKind::Compute, 12),
            ("subgroupExclusiveAdd", StageKind::Compute, 16),
            ("subgroupExclusiveMul", StageKind::Compute, 16),
            ("subgroupExclusiveMin", StageKind::Compute, 16),
            ("subgroupExclusiveMax", StageKind::Compute, 16),
            ("subgroupExclusiveAnd", StageKind::Compute, 12),
            ("subgroupExclusiveOr", StageKind::Compute, 12),
            ("subgroupExclusiveXor", StageKind::Compute, 12),
            ("subgroupQuadBroadcast", StageKind::Compute, 20),
            ("subgroupQuadSwapHorizontal", StageKind::Compute, 20),
            ("subgroupQuadSwapVertical", StageKind::Compute, 20),
            ("subgroupQuadSwapDiagonal", StageKind::Compute, 20),
        ];

        for &(name, stage, expected) in pinned {
            let got =
                lookup_builtin_overloads(name, &test_context(stage, v460_compat), &mut types).len();
            assert_eq!(got, expected, "overload count drift for {name}");
        }
    }

    #[test]
    fn every_builtin_fn_resolves_without_duplicate_overloads() {
        let all_fns = [
            BuiltinFn::Radians,
            BuiltinFn::Degrees,
            BuiltinFn::Sin,
            BuiltinFn::Cos,
            BuiltinFn::Tan,
            BuiltinFn::Asin,
            BuiltinFn::Acos,
            BuiltinFn::Atan,
            BuiltinFn::Sinh,
            BuiltinFn::Cosh,
            BuiltinFn::Tanh,
            BuiltinFn::Asinh,
            BuiltinFn::Acosh,
            BuiltinFn::Atanh,
            BuiltinFn::Pow,
            BuiltinFn::Exp,
            BuiltinFn::Log,
            BuiltinFn::Exp2,
            BuiltinFn::Log2,
            BuiltinFn::Sqrt,
            BuiltinFn::InverseSqrt,
            BuiltinFn::Abs,
            BuiltinFn::Sign,
            BuiltinFn::Floor,
            BuiltinFn::Trunc,
            BuiltinFn::Round,
            BuiltinFn::RoundEven,
            BuiltinFn::Ceil,
            BuiltinFn::Fract,
            BuiltinFn::Mod,
            BuiltinFn::Modf,
            BuiltinFn::Min,
            BuiltinFn::Max,
            BuiltinFn::Min3,
            BuiltinFn::Max3,
            BuiltinFn::Mid3,
            BuiltinFn::Clamp,
            BuiltinFn::Mix,
            BuiltinFn::Step,
            BuiltinFn::SmoothStep,
            BuiltinFn::IsNan,
            BuiltinFn::IsInf,
            BuiltinFn::FloatBitsToInt,
            BuiltinFn::FloatBitsToUint,
            BuiltinFn::IntBitsToFloat,
            BuiltinFn::UintBitsToFloat,
            BuiltinFn::Fma,
            BuiltinFn::Frexp,
            BuiltinFn::Ldexp,
            BuiltinFn::PackUnorm2x16,
            BuiltinFn::PackSnorm2x16,
            BuiltinFn::PackUnorm4x8,
            BuiltinFn::PackSnorm4x8,
            BuiltinFn::UnpackUnorm2x16,
            BuiltinFn::UnpackSnorm2x16,
            BuiltinFn::UnpackUnorm4x8,
            BuiltinFn::UnpackSnorm4x8,
            BuiltinFn::PackHalf2x16,
            BuiltinFn::UnpackHalf2x16,
            BuiltinFn::PackDouble2x32,
            BuiltinFn::UnpackDouble2x32,
            BuiltinFn::Length,
            BuiltinFn::Distance,
            BuiltinFn::Dot,
            BuiltinFn::Cross,
            BuiltinFn::Normalize,
            BuiltinFn::Ftransform,
            BuiltinFn::FaceForward,
            BuiltinFn::Reflect,
            BuiltinFn::Refract,
            BuiltinFn::MatrixCompMult,
            BuiltinFn::OuterProduct,
            BuiltinFn::Transpose,
            BuiltinFn::Determinant,
            BuiltinFn::Inverse,
            BuiltinFn::LessThan,
            BuiltinFn::LessThanEqual,
            BuiltinFn::GreaterThan,
            BuiltinFn::GreaterThanEqual,
            BuiltinFn::Equal,
            BuiltinFn::NotEqual,
            BuiltinFn::Any,
            BuiltinFn::All,
            BuiltinFn::Not,
            BuiltinFn::UaddCarry,
            BuiltinFn::UsubBorrow,
            BuiltinFn::UmulExtended,
            BuiltinFn::ImulExtended,
            BuiltinFn::BitfieldExtract,
            BuiltinFn::BitfieldInsert,
            BuiltinFn::BitfieldReverse,
            BuiltinFn::BitCount,
            BuiltinFn::FindLSB,
            BuiltinFn::FindMSB,
            BuiltinFn::TextureSize,
            BuiltinFn::TextureQueryLod,
            BuiltinFn::TextureQueryLevels,
            BuiltinFn::TextureSamples,
            BuiltinFn::Texture,
            BuiltinFn::TextureProj,
            BuiltinFn::TextureLod,
            BuiltinFn::TextureOffset,
            BuiltinFn::TexelFetch,
            BuiltinFn::TexelFetchOffset,
            BuiltinFn::TextureProjOffset,
            BuiltinFn::TextureLodOffset,
            BuiltinFn::TextureProjLod,
            BuiltinFn::TextureProjLodOffset,
            BuiltinFn::TextureGrad,
            BuiltinFn::TextureGradOffset,
            BuiltinFn::TextureProjGrad,
            BuiltinFn::TextureProjGradOffset,
            BuiltinFn::TextureGather,
            BuiltinFn::TextureGatherOffset,
            BuiltinFn::TextureGatherOffsets,
            BuiltinFn::Texture1D,
            BuiltinFn::Texture1DProj,
            BuiltinFn::Texture1DLod,
            BuiltinFn::Texture1DProjLod,
            BuiltinFn::Texture2D,
            BuiltinFn::Texture2DProj,
            BuiltinFn::Texture2DLod,
            BuiltinFn::Texture2DProjLod,
            BuiltinFn::Texture2DGrad,
            BuiltinFn::Texture2DProjGrad,
            BuiltinFn::Texture3D,
            BuiltinFn::Texture3DProj,
            BuiltinFn::Texture3DLod,
            BuiltinFn::Texture3DProjLod,
            BuiltinFn::TextureCube,
            BuiltinFn::TextureCubeLod,
            BuiltinFn::Shadow1D,
            BuiltinFn::Shadow2D,
            BuiltinFn::Shadow1DProj,
            BuiltinFn::Shadow2DProj,
            BuiltinFn::Shadow1DLod,
            BuiltinFn::Shadow2DLod,
            BuiltinFn::Shadow1DProjLod,
            BuiltinFn::Shadow2DProjLod,
            BuiltinFn::TextureSize1D,
            BuiltinFn::TextureSize2D,
            BuiltinFn::TextureSize3D,
            BuiltinFn::TextureSizeCube,
            BuiltinFn::TextureSize2DArray,
            BuiltinFn::AtomicAdd,
            BuiltinFn::AtomicMin,
            BuiltinFn::AtomicMax,
            BuiltinFn::AtomicAnd,
            BuiltinFn::AtomicOr,
            BuiltinFn::AtomicXor,
            BuiltinFn::AtomicExchange,
            BuiltinFn::AtomicCompSwap,
            BuiltinFn::ImageSize,
            BuiltinFn::ImageSamples,
            BuiltinFn::ImageLoad,
            BuiltinFn::ImageStore,
            BuiltinFn::ImageAtomicAdd,
            BuiltinFn::ImageAtomicMin,
            BuiltinFn::ImageAtomicMax,
            BuiltinFn::ImageAtomicAnd,
            BuiltinFn::ImageAtomicOr,
            BuiltinFn::ImageAtomicXor,
            BuiltinFn::ImageAtomicExchange,
            BuiltinFn::ImageAtomicCompSwap,
            BuiltinFn::DFdx,
            BuiltinFn::DFdy,
            BuiltinFn::DFdxFine,
            BuiltinFn::DFdyFine,
            BuiltinFn::DFdxCoarse,
            BuiltinFn::DFdyCoarse,
            BuiltinFn::Fwidth,
            BuiltinFn::FwidthFine,
            BuiltinFn::FwidthCoarse,
            BuiltinFn::InterpolateAtCentroid,
            BuiltinFn::InterpolateAtSample,
            BuiltinFn::InterpolateAtOffset,
            BuiltinFn::Noise1,
            BuiltinFn::Noise2,
            BuiltinFn::Noise3,
            BuiltinFn::Noise4,
            BuiltinFn::EmitVertex,
            BuiltinFn::EndPrimitive,
            BuiltinFn::EmitStreamVertex,
            BuiltinFn::EndStreamPrimitive,
            BuiltinFn::Barrier,
            BuiltinFn::MemoryBarrier,
            BuiltinFn::MemoryBarrierAtomicCounter,
            BuiltinFn::MemoryBarrierBuffer,
            BuiltinFn::MemoryBarrierShared,
            BuiltinFn::MemoryBarrierImage,
            BuiltinFn::GroupMemoryBarrier,
            BuiltinFn::SubgroupBarrier,
            BuiltinFn::SubgroupMemoryBarrier,
            BuiltinFn::SubgroupMemoryBarrierBuffer,
            BuiltinFn::SubgroupMemoryBarrierShared,
            BuiltinFn::SubgroupMemoryBarrierImage,
            BuiltinFn::SubgroupElect,
            BuiltinFn::SubgroupAll,
            BuiltinFn::SubgroupAny,
            BuiltinFn::SubgroupAllEqual,
            BuiltinFn::SubgroupBroadcast,
            BuiltinFn::SubgroupBroadcastFirst,
            BuiltinFn::SubgroupBallot,
            BuiltinFn::SubgroupInverseBallot,
            BuiltinFn::SubgroupBallotBitExtract,
            BuiltinFn::SubgroupBallotBitCount,
            BuiltinFn::SubgroupBallotInclusiveBitCount,
            BuiltinFn::SubgroupBallotExclusiveBitCount,
            BuiltinFn::SubgroupBallotFindLSB,
            BuiltinFn::SubgroupBallotFindMSB,
            BuiltinFn::SubgroupShuffle,
            BuiltinFn::SubgroupShuffleXor,
            BuiltinFn::SubgroupShuffleUp,
            BuiltinFn::SubgroupShuffleDown,
            BuiltinFn::SubgroupAdd,
            BuiltinFn::SubgroupMul,
            BuiltinFn::SubgroupMin,
            BuiltinFn::SubgroupMax,
            BuiltinFn::SubgroupAnd,
            BuiltinFn::SubgroupOr,
            BuiltinFn::SubgroupXor,
            BuiltinFn::SubgroupInclusiveAdd,
            BuiltinFn::SubgroupInclusiveMul,
            BuiltinFn::SubgroupInclusiveMin,
            BuiltinFn::SubgroupInclusiveMax,
            BuiltinFn::SubgroupInclusiveAnd,
            BuiltinFn::SubgroupInclusiveOr,
            BuiltinFn::SubgroupInclusiveXor,
            BuiltinFn::SubgroupExclusiveAdd,
            BuiltinFn::SubgroupExclusiveMul,
            BuiltinFn::SubgroupExclusiveMin,
            BuiltinFn::SubgroupExclusiveMax,
            BuiltinFn::SubgroupExclusiveAnd,
            BuiltinFn::SubgroupExclusiveOr,
            BuiltinFn::SubgroupExclusiveXor,
            BuiltinFn::SubgroupQuadBroadcast,
            BuiltinFn::SubgroupQuadSwapHorizontal,
            BuiltinFn::SubgroupQuadSwapVertical,
            BuiltinFn::SubgroupQuadSwapDiagonal,
        ];

        let v460_compat = ver(460, Profile::Compatibility);
        let mut types = TypeArena::new();

        for builtin in all_fns {
            let name = builtin_fn_name(builtin);
            let mut found = false;
            for stage in STAGES {
                let overloads =
                    lookup_builtin_overloads(name, &test_context(stage, v460_compat), &mut types);
                if overloads.iter().any(|o| o.builtin == builtin) {
                    found = true;
                }
                let mut seen = BTreeSet::new();
                for o in &overloads {
                    let sig: Vec<TypeId> = o.params.iter().map(|p| p.ty).collect();
                    assert!(
                        seen.insert(sig),
                        "duplicate overload signature for {name} in {stage:?}"
                    );
                }
            }
            assert!(found, "no overload registered for {builtin:?} ({name})");
        }
    }

    #[test]
    fn every_builtin_var_resolves_with_consistent_type() {
        let vars = [
            ("gl_VertexID", BuiltinVar::VertexId),
            ("gl_VertexIndex", BuiltinVar::VertexIndex),
            ("gl_InstanceID", BuiltinVar::InstanceId),
            ("gl_InstanceIndex", BuiltinVar::InstanceIndex),
            ("gl_DrawID", BuiltinVar::DrawId),
            ("gl_BaseVertex", BuiltinVar::BaseVertex),
            ("gl_BaseInstance", BuiltinVar::BaseInstance),
            ("gl_Position", BuiltinVar::Position),
            ("gl_PointSize", BuiltinVar::PointSize),
            ("gl_ClipVertex", BuiltinVar::ClipVertex),
            ("gl_ClipDistance", BuiltinVar::ClipDistance),
            ("gl_CullDistance", BuiltinVar::CullDistance),
            ("gl_Vertex", BuiltinVar::Vertex),
            ("gl_Normal", BuiltinVar::Normal),
            ("gl_Color", BuiltinVar::Color),
            ("gl_SecondaryColor", BuiltinVar::SecondaryColor),
            ("gl_MultiTexCoord0", BuiltinVar::MultiTexCoord0),
            ("gl_MultiTexCoord1", BuiltinVar::MultiTexCoord1),
            ("gl_MultiTexCoord2", BuiltinVar::MultiTexCoord2),
            ("gl_MultiTexCoord3", BuiltinVar::MultiTexCoord3),
            ("gl_MultiTexCoord4", BuiltinVar::MultiTexCoord4),
            ("gl_MultiTexCoord5", BuiltinVar::MultiTexCoord5),
            ("gl_MultiTexCoord6", BuiltinVar::MultiTexCoord6),
            ("gl_MultiTexCoord7", BuiltinVar::MultiTexCoord7),
            ("gl_FogCoord", BuiltinVar::FogCoord),
            ("gl_FrontColor", BuiltinVar::FrontColor),
            ("gl_BackColor", BuiltinVar::BackColor),
            ("gl_FrontSecondaryColor", BuiltinVar::FrontSecondaryColor),
            ("gl_BackSecondaryColor", BuiltinVar::BackSecondaryColor),
            ("gl_TexCoord", BuiltinVar::TexCoord),
            ("gl_FogFragCoord", BuiltinVar::FogFragCoord),
            ("gl_ModelViewMatrix", BuiltinVar::ModelViewMatrix),
            ("gl_ProjectionMatrix", BuiltinVar::ProjectionMatrix),
            (
                "gl_ModelViewProjectionMatrix",
                BuiltinVar::ModelViewProjectionMatrix,
            ),
            ("gl_TextureMatrix", BuiltinVar::TextureMatrix),
            ("gl_NormalMatrix", BuiltinVar::NormalMatrix),
            (
                "gl_ModelViewMatrixInverse",
                BuiltinVar::ModelViewMatrixInverse,
            ),
            (
                "gl_ProjectionMatrixInverse",
                BuiltinVar::ProjectionMatrixInverse,
            ),
            (
                "gl_ModelViewProjectionMatrixInverse",
                BuiltinVar::ModelViewProjectionMatrixInverse,
            ),
            ("gl_TextureMatrixInverse", BuiltinVar::TextureMatrixInverse),
            (
                "gl_ModelViewMatrixTranspose",
                BuiltinVar::ModelViewMatrixTranspose,
            ),
            (
                "gl_ProjectionMatrixTranspose",
                BuiltinVar::ProjectionMatrixTranspose,
            ),
            (
                "gl_ModelViewProjectionMatrixTranspose",
                BuiltinVar::ModelViewProjectionMatrixTranspose,
            ),
            (
                "gl_TextureMatrixTranspose",
                BuiltinVar::TextureMatrixTranspose,
            ),
            (
                "gl_ModelViewMatrixInverseTranspose",
                BuiltinVar::ModelViewMatrixInverseTranspose,
            ),
            (
                "gl_ProjectionMatrixInverseTranspose",
                BuiltinVar::ProjectionMatrixInverseTranspose,
            ),
            (
                "gl_ModelViewProjectionMatrixInverseTranspose",
                BuiltinVar::ModelViewProjectionMatrixInverseTranspose,
            ),
            (
                "gl_TextureMatrixInverseTranspose",
                BuiltinVar::TextureMatrixInverseTranspose,
            ),
            ("gl_Fog", BuiltinVar::Fog),
            ("gl_in", BuiltinVar::GlIn),
            ("gl_out", BuiltinVar::GlOut),
            ("gl_PrimitiveIDIn", BuiltinVar::PrimitiveIdIn),
            ("gl_PrimitiveID", BuiltinVar::PrimitiveId),
            ("gl_InvocationID", BuiltinVar::InvocationId),
            ("gl_Layer", BuiltinVar::Layer),
            ("gl_ViewportIndex", BuiltinVar::ViewportIndex),
            ("gl_PatchVerticesIn", BuiltinVar::PatchVerticesIn),
            ("gl_TessLevelOuter", BuiltinVar::TessLevelOuter),
            ("gl_TessLevelInner", BuiltinVar::TessLevelInner),
            ("gl_TessCoord", BuiltinVar::TessCoord),
            ("gl_FragCoord", BuiltinVar::FragCoord),
            ("gl_FrontFacing", BuiltinVar::FrontFacing),
            ("gl_PointCoord", BuiltinVar::PointCoord),
            ("gl_SampleID", BuiltinVar::SampleId),
            ("gl_SamplePosition", BuiltinVar::SamplePosition),
            ("gl_SampleMaskIn", BuiltinVar::SampleMaskIn),
            ("gl_SampleMask", BuiltinVar::SampleMask),
            ("gl_FragDepth", BuiltinVar::FragDepth),
            ("gl_FragColor", BuiltinVar::FragColor),
            ("gl_FragData", BuiltinVar::FragData),
            ("gl_HelperInvocation", BuiltinVar::HelperInvocation),
            ("gl_NumWorkGroups", BuiltinVar::NumWorkGroups),
            ("gl_WorkGroupSize", BuiltinVar::WorkGroupSize),
            ("gl_WorkGroupID", BuiltinVar::WorkGroupId),
            ("gl_LocalInvocationID", BuiltinVar::LocalInvocationId),
            ("gl_GlobalInvocationID", BuiltinVar::GlobalInvocationId),
            ("gl_LocalInvocationIndex", BuiltinVar::LocalInvocationIndex),
            ("gl_NumSubgroups", BuiltinVar::NumSubgroups),
            ("gl_SubgroupID", BuiltinVar::SubgroupId),
            ("gl_SubgroupSize", BuiltinVar::SubgroupSize),
            ("gl_SubgroupInvocationID", BuiltinVar::SubgroupInvocationId),
            ("gl_SubgroupEqMask", BuiltinVar::SubgroupEqMask),
            ("gl_SubgroupGeMask", BuiltinVar::SubgroupGeMask),
            ("gl_SubgroupGtMask", BuiltinVar::SubgroupGtMask),
            ("gl_SubgroupLeMask", BuiltinVar::SubgroupLeMask),
            ("gl_SubgroupLtMask", BuiltinVar::SubgroupLtMask),
        ];

        let v460_compat = ver(460, Profile::Compatibility);
        let mut types = TypeArena::new();

        for (name, expected_var) in vars {
            let mut found = false;
            for stage in STAGES {
                if let Some(info) =
                    lookup_builtin_var(name, &test_context(stage, v460_compat), &mut types)
                {
                    assert_eq!(info.var, expected_var);
                    assert_eq!(info.name, name);
                    assert_eq!(
                        info.ty,
                        builtin_var_type(
                            expected_var,
                            &test_context(stage, v460_compat),
                            &mut types
                        )
                    );
                    found = true;
                }
            }
            assert!(found, "builtin var {name} ({expected_var:?}) never visible");
        }
    }
}
