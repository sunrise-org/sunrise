use std::collections::BTreeMap;

use crate::arena::{Arena, Idx};
use crate::ast::{MemoryQual, ParamDir};
use crate::span::Span;
use crate::types::{Interpolation, Sampling, TypeId};

pub type SymbolId = Idx<Symbol>;
pub type ScopeId = Idx<Scope>;
pub type FuncSigId = Idx<FunctionSig>;

/// Evaluated GLSL constant value; floats stored here are always finite for Naga literals.
#[derive(Clone, Debug, PartialEq)]
pub enum ConstValue {
    Bool(bool),
    I32(i32),
    U32(u32),
    F32(f32),
    F64(f64),
    Composite {
        ty: TypeId,
        elements: Vec<ConstValue>,
    },
}

impl ConstValue {
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Self::I32(v) => Some(i64::from(v)),
            Self::U32(v) => Some(i64::from(v)),
            _ => None,
        }
    }

    pub fn as_u32(&self) -> Option<u32> {
        match *self {
            Self::I32(v) => u32::try_from(v).ok(),
            Self::U32(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_f32(&self) -> Option<f32> {
        match *self {
            Self::F32(v) => Some(v),
            Self::F64(v) => Some(v as f32),
            Self::I32(v) => Some(v as f32),
            Self::U32(v) => Some(v as f32),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match *self {
            Self::Bool(v) => Some(v),
            _ => None,
        }
    }
}

macro_rules! glsl_limit_rows {
    ($define:ident) => {
        $define! {
            MaxVertexAttribs, "gl_MaxVertexAttribs", max_vertex_attribs: int = 16;
            MaxVertexUniformVectors, "gl_MaxVertexUniformVectors", max_vertex_uniform_vectors: int = 256;
            MaxVertexUniformComponents, "gl_MaxVertexUniformComponents", max_vertex_uniform_components: int = 1024;
            MaxVertexOutputComponents, "gl_MaxVertexOutputComponents", max_vertex_output_components: int = 64;
            MaxVaryingComponents, "gl_MaxVaryingComponents", max_varying_components: int = 60;
            MaxVaryingVectors, "gl_MaxVaryingVectors", max_varying_vectors: int = 15;
            MaxVertexTextureImageUnits, "gl_MaxVertexTextureImageUnits", max_vertex_texture_image_units: int = 16;
            MaxVertexImageUniforms, "gl_MaxVertexImageUniforms", max_vertex_image_uniforms: int = 0;
            MaxVertexAtomicCounters, "gl_MaxVertexAtomicCounters", max_vertex_atomic_counters: int = 0;
            MaxVertexAtomicCounterBuffers, "gl_MaxVertexAtomicCounterBuffers", max_vertex_atomic_counter_buffers: int = 0;
            MaxTessPatchComponents, "gl_MaxTessPatchComponents", max_tess_patch_components: int = 120;
            MaxPatchVertices, "gl_MaxPatchVertices", max_patch_vertices: int = 32;
            MaxTessGenLevel, "gl_MaxTessGenLevel", max_tess_gen_level: int = 64;
            MaxTessControlInputComponents, "gl_MaxTessControlInputComponents", max_tess_control_input_components: int = 128;
            MaxTessControlOutputComponents, "gl_MaxTessControlOutputComponents", max_tess_control_output_components: int = 128;
            MaxTessControlTextureImageUnits, "gl_MaxTessControlTextureImageUnits", max_tess_control_texture_image_units: int = 16;
            MaxTessControlUniformComponents, "gl_MaxTessControlUniformComponents", max_tess_control_uniform_components: int = 1024;
            MaxTessControlTotalOutputComponents, "gl_MaxTessControlTotalOutputComponents", max_tess_control_total_output_components: int = 4096;
            MaxTessControlImageUniforms, "gl_MaxTessControlImageUniforms", max_tess_control_image_uniforms: int = 0;
            MaxTessControlAtomicCounters, "gl_MaxTessControlAtomicCounters", max_tess_control_atomic_counters: int = 0;
            MaxTessControlAtomicCounterBuffers, "gl_MaxTessControlAtomicCounterBuffers", max_tess_control_atomic_counter_buffers: int = 0;
            MaxTessEvaluationInputComponents, "gl_MaxTessEvaluationInputComponents", max_tess_evaluation_input_components: int = 128;
            MaxTessEvaluationOutputComponents, "gl_MaxTessEvaluationOutputComponents", max_tess_evaluation_output_components: int = 128;
            MaxTessEvaluationTextureImageUnits, "gl_MaxTessEvaluationTextureImageUnits", max_tess_evaluation_texture_image_units: int = 16;
            MaxTessEvaluationUniformComponents, "gl_MaxTessEvaluationUniformComponents", max_tess_evaluation_uniform_components: int = 1024;
            MaxTessEvaluationImageUniforms, "gl_MaxTessEvaluationImageUniforms", max_tess_evaluation_image_uniforms: int = 0;
            MaxTessEvaluationAtomicCounters, "gl_MaxTessEvaluationAtomicCounters", max_tess_evaluation_atomic_counters: int = 0;
            MaxTessEvaluationAtomicCounterBuffers, "gl_MaxTessEvaluationAtomicCounterBuffers", max_tess_evaluation_atomic_counter_buffers: int = 0;
            MaxGeometryInputComponents, "gl_MaxGeometryInputComponents", max_geometry_input_components: int = 64;
            MaxGeometryOutputComponents, "gl_MaxGeometryOutputComponents", max_geometry_output_components: int = 128;
            MaxGeometryImageUniforms, "gl_MaxGeometryImageUniforms", max_geometry_image_uniforms: int = 0;
            MaxGeometryTextureImageUnits, "gl_MaxGeometryTextureImageUnits", max_geometry_texture_image_units: int = 16;
            MaxGeometryOutputVertices, "gl_MaxGeometryOutputVertices", max_geometry_output_vertices: int = 256;
            MaxGeometryTotalOutputComponents, "gl_MaxGeometryTotalOutputComponents", max_geometry_total_output_components: int = 1024;
            MaxGeometryUniformComponents, "gl_MaxGeometryUniformComponents", max_geometry_uniform_components: int = 1024;
            MaxGeometryVaryingComponents, "gl_MaxGeometryVaryingComponents", max_geometry_varying_components: int = 64;
            MaxGeometryAtomicCounters, "gl_MaxGeometryAtomicCounters", max_geometry_atomic_counters: int = 0;
            MaxGeometryAtomicCounterBuffers, "gl_MaxGeometryAtomicCounterBuffers", max_geometry_atomic_counter_buffers: int = 0;
            MaxFragmentImageUniforms, "gl_MaxFragmentImageUniforms", max_fragment_image_uniforms: int = 8;
            MaxFragmentInputComponents, "gl_MaxFragmentInputComponents", max_fragment_input_components: int = 128;
            MaxFragmentUniformVectors, "gl_MaxFragmentUniformVectors", max_fragment_uniform_vectors: int = 256;
            MaxFragmentUniformComponents, "gl_MaxFragmentUniformComponents", max_fragment_uniform_components: int = 1024;
            MaxFragmentAtomicCounters, "gl_MaxFragmentAtomicCounters", max_fragment_atomic_counters: int = 8;
            MaxFragmentAtomicCounterBuffers, "gl_MaxFragmentAtomicCounterBuffers", max_fragment_atomic_counter_buffers: int = 1;
            MaxDrawBuffers, "gl_MaxDrawBuffers", max_draw_buffers: int = 8;
            MaxTextureImageUnits, "gl_MaxTextureImageUnits", max_texture_image_units: int = 16;
            MinProgramTexelOffset, "gl_MinProgramTexelOffset", min_program_texel_offset: int = -8;
            MaxProgramTexelOffset, "gl_MaxProgramTexelOffset", max_program_texel_offset: int = 7;
            MaxImageUnits, "gl_MaxImageUnits", max_image_units: int = 8;
            MaxSamples, "gl_MaxSamples", max_samples: int = 4;
            MaxImageSamples, "gl_MaxImageSamples", max_image_samples: int = 0;
            MaxClipDistances, "gl_MaxClipDistances", max_clip_distances: int = 8;
            MaxCullDistances, "gl_MaxCullDistances", max_cull_distances: int = 8;
            MaxViewports, "gl_MaxViewports", max_viewports: int = 16;
            MaxComputeImageUniforms, "gl_MaxComputeImageUniforms", max_compute_image_uniforms: int = 8;
            MaxComputeWorkGroupCount, "gl_MaxComputeWorkGroupCount", max_compute_work_group_count: ivec3 = [65535, 65535, 65535];
            MaxComputeWorkGroupSize, "gl_MaxComputeWorkGroupSize", max_compute_work_group_size: ivec3 = [1024, 1024, 64];
            MaxComputeUniformComponents, "gl_MaxComputeUniformComponents", max_compute_uniform_components: int = 1024;
            MaxComputeTextureImageUnits, "gl_MaxComputeTextureImageUnits", max_compute_texture_image_units: int = 16;
            MaxComputeAtomicCounters, "gl_MaxComputeAtomicCounters", max_compute_atomic_counters: int = 8;
            MaxComputeAtomicCounterBuffers, "gl_MaxComputeAtomicCounterBuffers", max_compute_atomic_counter_buffers: int = 8;
            MaxCombinedTextureImageUnits, "gl_MaxCombinedTextureImageUnits", max_combined_texture_image_units: int = 96;
            MaxCombinedImageUniforms, "gl_MaxCombinedImageUniforms", max_combined_image_uniforms: int = 48;
            MaxCombinedImageUnitsAndFragmentOutputs, "gl_MaxCombinedImageUnitsAndFragmentOutputs", max_combined_image_units_and_fragment_outputs: int = 8;
            MaxCombinedShaderOutputResources, "gl_MaxCombinedShaderOutputResources", max_combined_shader_output_resources: int = 16;
            MaxCombinedAtomicCounters, "gl_MaxCombinedAtomicCounters", max_combined_atomic_counters: int = 8;
            MaxCombinedAtomicCounterBuffers, "gl_MaxCombinedAtomicCounterBuffers", max_combined_atomic_counter_buffers: int = 1;
            MaxCombinedClipAndCullDistances, "gl_MaxCombinedClipAndCullDistances", max_combined_clip_and_cull_distances: int = 8;
            MaxAtomicCounterBindings, "gl_MaxAtomicCounterBindings", max_atomic_counter_bindings: int = 1;
            MaxAtomicCounterBufferSize, "gl_MaxAtomicCounterBufferSize", max_atomic_counter_buffer_size: int = 32;
            MaxTransformFeedbackBuffers, "gl_MaxTransformFeedbackBuffers", max_transform_feedback_buffers: int = 4;
            MaxTransformFeedbackInterleavedComponents, "gl_MaxTransformFeedbackInterleavedComponents", max_transform_feedback_interleaved_components: int = 64;
            MaxTextureUnits, "gl_MaxTextureUnits", max_texture_units: int = 2;
            MaxTextureCoords, "gl_MaxTextureCoords", max_texture_coords: int = 8;
            MaxClipPlanes, "gl_MaxClipPlanes", max_clip_planes: int = 8;
            MaxVaryingFloats, "gl_MaxVaryingFloats", max_varying_floats: int = 60;
        }
    };
}

pub(crate) use glsl_limit_rows;

macro_rules! define_glsl_limit {
    ($($variant:ident, $name:literal, $field:ident: $kind:ident = $default:expr;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum GlslLimit {
            $($variant,)*
        }

        impl GlslLimit {
            pub(crate) const ALL: &'static [GlslLimit] = &[$(Self::$variant,)*];

            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)*
                }
            }

            pub(crate) const fn is_vector(self) -> bool {
                match self {
                    $(Self::$variant => define_glsl_limit!(@is_vector $kind),)*
                }
            }
        }
    };
    (@is_vector int) => { false };
    (@is_vector ivec3) => { true };
}

glsl_limit_rows!(define_glsl_limit);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BuiltinState {
    DepthRange,
    NumSamples,
    NormalScale,
    ClipPlane,
    Point,
    FrontMaterial,
    BackMaterial,
    LightSource,
    LightModel,
    FrontLightModelProduct,
    BackLightModelProduct,
    FrontLightProduct,
    BackLightProduct,
    TextureEnvColor,
    EyePlaneS,
    EyePlaneT,
    EyePlaneR,
    EyePlaneQ,
    ObjectPlaneS,
    ObjectPlaneT,
    ObjectPlaneR,
    ObjectPlaneQ,
}

impl BuiltinState {
    pub const fn name(self) -> &'static str {
        match self {
            Self::DepthRange => "gl_DepthRange",
            Self::NumSamples => "gl_NumSamples",
            Self::NormalScale => "gl_NormalScale",
            Self::ClipPlane => "gl_ClipPlane",
            Self::Point => "gl_Point",
            Self::FrontMaterial => "gl_FrontMaterial",
            Self::BackMaterial => "gl_BackMaterial",
            Self::LightSource => "gl_LightSource",
            Self::LightModel => "gl_LightModel",
            Self::FrontLightModelProduct => "gl_FrontLightModelProduct",
            Self::BackLightModelProduct => "gl_BackLightModelProduct",
            Self::FrontLightProduct => "gl_FrontLightProduct",
            Self::BackLightProduct => "gl_BackLightProduct",
            Self::TextureEnvColor => "gl_TextureEnvColor",
            Self::EyePlaneS => "gl_EyePlaneS",
            Self::EyePlaneT => "gl_EyePlaneT",
            Self::EyePlaneR => "gl_EyePlaneR",
            Self::EyePlaneQ => "gl_EyePlaneQ",
            Self::ObjectPlaneS => "gl_ObjectPlaneS",
            Self::ObjectPlaneT => "gl_ObjectPlaneT",
            Self::ObjectPlaneR => "gl_ObjectPlaneR",
            Self::ObjectPlaneQ => "gl_ObjectPlaneQ",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BuiltinVar {
    VertexId,
    VertexIndex,
    InstanceId,
    InstanceIndex,
    DrawId,
    BaseVertex,
    BaseInstance,
    Position,
    PointSize,
    ClipVertex,
    ClipDistance,
    CullDistance,
    Vertex,
    Normal,
    Color,
    SecondaryColor,
    MultiTexCoord0,
    MultiTexCoord1,
    MultiTexCoord2,
    MultiTexCoord3,
    MultiTexCoord4,
    MultiTexCoord5,
    MultiTexCoord6,
    MultiTexCoord7,
    FogCoord,
    FrontColor,
    BackColor,
    FrontSecondaryColor,
    BackSecondaryColor,
    TexCoord,
    FogFragCoord,
    ModelViewMatrix,
    ProjectionMatrix,
    ModelViewProjectionMatrix,
    TextureMatrix,
    NormalMatrix,
    ModelViewMatrixInverse,
    ProjectionMatrixInverse,
    ModelViewProjectionMatrixInverse,
    TextureMatrixInverse,
    ModelViewMatrixTranspose,
    ProjectionMatrixTranspose,
    ModelViewProjectionMatrixTranspose,
    TextureMatrixTranspose,
    ModelViewMatrixInverseTranspose,
    ProjectionMatrixInverseTranspose,
    ModelViewProjectionMatrixInverseTranspose,
    TextureMatrixInverseTranspose,
    Fog,
    GlIn,
    GlOut,
    PrimitiveIdIn,
    PrimitiveId,
    InvocationId,
    Layer,
    ViewportIndex,
    PatchVerticesIn,
    TessLevelOuter,
    TessLevelInner,
    TessCoord,
    FragCoord,
    FrontFacing,
    PointCoord,
    SampleId,
    SamplePosition,
    SampleMaskIn,
    SampleMask,
    FragDepth,
    FragColor,
    FragData,
    HelperInvocation,
    NumWorkGroups,
    WorkGroupSize,
    WorkGroupId,
    LocalInvocationId,
    GlobalInvocationId,
    LocalInvocationIndex,
    NumSubgroups,
    SubgroupId,
    SubgroupSize,
    SubgroupInvocationId,
    SubgroupEqMask,
    SubgroupGeMask,
    SubgroupGtMask,
    SubgroupLeMask,
    SubgroupLtMask,
    Limit(GlslLimit),
    State(BuiltinState),
}

impl BuiltinVar {
    pub const SUBGROUP_MASKS: [Self; 5] = [
        Self::SubgroupEqMask,
        Self::SubgroupGeMask,
        Self::SubgroupGtMask,
        Self::SubgroupLeMask,
        Self::SubgroupLtMask,
    ];

    // WARN(spec-reading): is_subgroup_mask matches the 5 GL_KHR_shader_subgroup_ballot mask built-ins (Eq/Ge/Gt/Le/Lt), no rule found (GL_KHR_shader_subgroup_ballot)
    #[inline]
    pub const fn is_subgroup_mask(self) -> bool {
        match self {
            Self::SubgroupEqMask
            | Self::SubgroupGeMask
            | Self::SubgroupGtMask
            | Self::SubgroupLeMask
            | Self::SubgroupLtMask => true,
            Self::VertexId
            | Self::VertexIndex
            | Self::InstanceId
            | Self::InstanceIndex
            | Self::DrawId
            | Self::BaseVertex
            | Self::BaseInstance
            | Self::Position
            | Self::PointSize
            | Self::ClipVertex
            | Self::ClipDistance
            | Self::CullDistance
            | Self::Vertex
            | Self::Normal
            | Self::Color
            | Self::SecondaryColor
            | Self::MultiTexCoord0
            | Self::MultiTexCoord1
            | Self::MultiTexCoord2
            | Self::MultiTexCoord3
            | Self::MultiTexCoord4
            | Self::MultiTexCoord5
            | Self::MultiTexCoord6
            | Self::MultiTexCoord7
            | Self::FogCoord
            | Self::FrontColor
            | Self::BackColor
            | Self::FrontSecondaryColor
            | Self::BackSecondaryColor
            | Self::TexCoord
            | Self::FogFragCoord
            | Self::ModelViewMatrix
            | Self::ProjectionMatrix
            | Self::ModelViewProjectionMatrix
            | Self::TextureMatrix
            | Self::NormalMatrix
            | Self::ModelViewMatrixInverse
            | Self::ProjectionMatrixInverse
            | Self::ModelViewProjectionMatrixInverse
            | Self::TextureMatrixInverse
            | Self::ModelViewMatrixTranspose
            | Self::ProjectionMatrixTranspose
            | Self::ModelViewProjectionMatrixTranspose
            | Self::TextureMatrixTranspose
            | Self::ModelViewMatrixInverseTranspose
            | Self::ProjectionMatrixInverseTranspose
            | Self::ModelViewProjectionMatrixInverseTranspose
            | Self::TextureMatrixInverseTranspose
            | Self::Fog
            | Self::GlIn
            | Self::GlOut
            | Self::PrimitiveIdIn
            | Self::PrimitiveId
            | Self::InvocationId
            | Self::Layer
            | Self::ViewportIndex
            | Self::PatchVerticesIn
            | Self::TessLevelOuter
            | Self::TessLevelInner
            | Self::TessCoord
            | Self::FragCoord
            | Self::FrontFacing
            | Self::PointCoord
            | Self::SampleId
            | Self::SamplePosition
            | Self::SampleMaskIn
            | Self::SampleMask
            | Self::FragDepth
            | Self::FragColor
            | Self::FragData
            | Self::HelperInvocation
            | Self::NumWorkGroups
            | Self::WorkGroupSize
            | Self::WorkGroupId
            | Self::LocalInvocationId
            | Self::GlobalInvocationId
            | Self::LocalInvocationIndex
            | Self::NumSubgroups
            | Self::SubgroupId
            | Self::SubgroupSize
            | Self::SubgroupInvocationId
            | Self::Limit(_)
            | Self::State(_) => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BuiltinFn {
    Radians,
    Degrees,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Sinh,
    Cosh,
    Tanh,
    Asinh,
    Acosh,
    Atanh,
    Pow,
    Exp,
    Log,
    Exp2,
    Log2,
    Sqrt,
    InverseSqrt,
    Abs,
    Sign,
    Floor,
    Trunc,
    Round,
    RoundEven,
    Ceil,
    Fract,
    Mod,
    Modf,
    Min,
    Max,
    Min3,
    Max3,
    Mid3,
    Clamp,
    Mix,
    Step,
    SmoothStep,
    IsNan,
    IsInf,
    FloatBitsToInt,
    FloatBitsToUint,
    IntBitsToFloat,
    UintBitsToFloat,
    Fma,
    Frexp,
    Ldexp,
    PackUnorm2x16,
    PackSnorm2x16,
    PackUnorm4x8,
    PackSnorm4x8,
    UnpackUnorm2x16,
    UnpackSnorm2x16,
    UnpackUnorm4x8,
    UnpackSnorm4x8,
    PackHalf2x16,
    UnpackHalf2x16,
    PackDouble2x32,
    UnpackDouble2x32,
    Length,
    Distance,
    Dot,
    Cross,
    Normalize,
    Ftransform,
    FaceForward,
    Reflect,
    Refract,
    MatrixCompMult,
    OuterProduct,
    Transpose,
    Determinant,
    Inverse,
    LessThan,
    LessThanEqual,
    GreaterThan,
    GreaterThanEqual,
    Equal,
    NotEqual,
    Any,
    All,
    Not,
    UaddCarry,
    UsubBorrow,
    UmulExtended,
    ImulExtended,
    BitfieldExtract,
    BitfieldInsert,
    BitfieldReverse,
    BitCount,
    FindLSB,
    FindMSB,
    TextureSize,
    TextureQueryLod,
    TextureQueryLevels,
    TextureSamples,
    Texture,
    TextureProj,
    TextureLod,
    TextureOffset,
    TexelFetch,
    TexelFetchOffset,
    TextureProjOffset,
    TextureLodOffset,
    TextureProjLod,
    TextureProjLodOffset,
    TextureGrad,
    TextureGradOffset,
    TextureProjGrad,
    TextureProjGradOffset,
    TextureGather,
    TextureGatherOffset,
    TextureGatherOffsets,
    Texture1D,
    Texture1DProj,
    Texture1DLod,
    Texture1DProjLod,
    Texture2D,
    Texture2DProj,
    Texture2DLod,
    Texture2DProjLod,
    Texture2DGrad,
    Texture2DProjGrad,
    Texture3D,
    Texture3DProj,
    Texture3DLod,
    Texture3DProjLod,
    TextureCube,
    TextureCubeLod,
    Shadow1D,
    Shadow2D,
    Shadow1DProj,
    Shadow2DProj,
    Shadow1DLod,
    Shadow2DLod,
    Shadow1DProjLod,
    Shadow2DProjLod,
    TextureSize1D,
    TextureSize2D,
    TextureSize3D,
    TextureSizeCube,
    TextureSize2DArray,
    AtomicAdd,
    AtomicMin,
    AtomicMax,
    AtomicAnd,
    AtomicOr,
    AtomicXor,
    AtomicExchange,
    AtomicCompSwap,
    ImageSize,
    ImageSamples,
    ImageLoad,
    ImageStore,
    ImageAtomicAdd,
    ImageAtomicMin,
    ImageAtomicMax,
    ImageAtomicAnd,
    ImageAtomicOr,
    ImageAtomicXor,
    ImageAtomicExchange,
    ImageAtomicCompSwap,
    DFdx,
    DFdy,
    DFdxFine,
    DFdyFine,
    DFdxCoarse,
    DFdyCoarse,
    Fwidth,
    FwidthFine,
    FwidthCoarse,
    InterpolateAtCentroid,
    InterpolateAtSample,
    InterpolateAtOffset,
    Noise1,
    Noise2,
    Noise3,
    Noise4,
    EmitVertex,
    EndPrimitive,
    EmitStreamVertex,
    EndStreamPrimitive,
    Barrier,
    MemoryBarrier,
    MemoryBarrierAtomicCounter,
    MemoryBarrierBuffer,
    MemoryBarrierShared,
    MemoryBarrierImage,
    GroupMemoryBarrier,
    SubgroupBarrier,
    SubgroupMemoryBarrier,
    SubgroupMemoryBarrierBuffer,
    SubgroupMemoryBarrierShared,
    SubgroupMemoryBarrierImage,
    SubgroupElect,
    SubgroupAll,
    SubgroupAny,
    SubgroupAllEqual,
    SubgroupBroadcast,
    SubgroupBroadcastFirst,
    SubgroupBallot,
    SubgroupInverseBallot,
    SubgroupBallotBitExtract,
    SubgroupBallotBitCount,
    SubgroupBallotInclusiveBitCount,
    SubgroupBallotExclusiveBitCount,
    SubgroupBallotFindLSB,
    SubgroupBallotFindMSB,
    SubgroupShuffle,
    SubgroupShuffleXor,
    SubgroupShuffleUp,
    SubgroupShuffleDown,
    SubgroupAdd,
    SubgroupMul,
    SubgroupMin,
    SubgroupMax,
    SubgroupAnd,
    SubgroupOr,
    SubgroupXor,
    SubgroupInclusiveAdd,
    SubgroupInclusiveMul,
    SubgroupInclusiveMin,
    SubgroupInclusiveMax,
    SubgroupInclusiveAnd,
    SubgroupInclusiveOr,
    SubgroupInclusiveXor,
    SubgroupExclusiveAdd,
    SubgroupExclusiveMul,
    SubgroupExclusiveMin,
    SubgroupExclusiveMax,
    SubgroupExclusiveAnd,
    SubgroupExclusiveOr,
    SubgroupExclusiveXor,
    SubgroupQuadBroadcast,
    SubgroupQuadSwapHorizontal,
    SubgroupQuadSwapVertical,
    SubgroupQuadSwapDiagonal,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BindingSpec {
    pub set: Option<u32>,
    pub binding: Option<u32>,
    pub location: Option<u32>,
    pub component: Option<u32>,
    pub index: Option<u32>,
    pub offset: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SymbolKind {
    Local,
    Param { dir: ParamDir },
    GlobalPrivate,
    UniformLoose,
    UniformBlock { block_name: String },
    UniformBlockMember { block: SymbolId, field_index: u32 },
    StorageBlock { block_name: String },
    StorageBlockMember { block: SymbolId, field_index: u32 },
    CombinedSampler,
    TextureHandle,
    SamplerHandle,
    StorageImage,
    WorkgroupShared,
    StageInput,
    StageOutput,
    InterfaceBlockMember { block: SymbolId, field_index: u32 },
    Const(ConstValue),
    Builtin(BuiltinVar),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Symbol {
    pub name: String,
    pub ty: TypeId,
    pub kind: SymbolKind,
    pub span: Span,
    pub binding: BindingSpec,
    pub interp: Option<Interpolation>,
    pub sampling: Option<Sampling>,
    pub memory: MemoryQual,
    pub invariant: bool,
    pub precise: bool,
    pub patch: bool,
    pub is_push_constant: bool,
    pub const_init: Option<ConstValue>,
}

impl Symbol {
    pub(crate) fn new(name: impl Into<String>, ty: TypeId, kind: SymbolKind, span: Span) -> Self {
        Self {
            name: name.into(),
            ty,
            kind,
            span,
            binding: BindingSpec::default(),
            interp: None,
            sampling: None,
            memory: MemoryQual::default(),
            invariant: false,
            precise: false,
            patch: false,
            is_push_constant: false,
            const_init: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum BuiltinClass {
    Pure,
    OutParam,
    MemoryAtomic,
    ImageStore,
    ImageAtomic,
    GeometryEmit,
    WorkgroupBarrier,
    SubgroupBarrier,
    SubgroupOp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum BuiltinDetail {
    Pure,
    Texture,
    OutParam1,
    OutParam2,
    OutParam23,
    MemoryAtomic,
    ImageStore,
    ImageAtomic,
    GeometryEmit,
    WorkgroupBarrier,
    SubgroupBarrier,
    SubgroupOp,
}

impl BuiltinFn {
    const fn detail(self) -> BuiltinDetail {
        match self {
            Self::Radians
            | Self::Degrees
            | Self::Sin
            | Self::Cos
            | Self::Tan
            | Self::Asin
            | Self::Acos
            | Self::Atan
            | Self::Sinh
            | Self::Cosh
            | Self::Tanh
            | Self::Asinh
            | Self::Acosh
            | Self::Atanh
            | Self::Pow
            | Self::Exp
            | Self::Log
            | Self::Exp2
            | Self::Log2
            | Self::Sqrt
            | Self::InverseSqrt
            | Self::Abs
            | Self::Sign
            | Self::Floor
            | Self::Trunc
            | Self::Round
            | Self::RoundEven
            | Self::Ceil
            | Self::Fract
            | Self::Mod
            | Self::Min
            | Self::Max
            | Self::Min3
            | Self::Max3
            | Self::Mid3
            | Self::Clamp
            | Self::Mix
            | Self::Step
            | Self::SmoothStep
            | Self::IsNan
            | Self::IsInf
            | Self::FloatBitsToInt
            | Self::FloatBitsToUint
            | Self::IntBitsToFloat
            | Self::UintBitsToFloat
            | Self::Fma
            | Self::Ldexp
            | Self::PackUnorm2x16
            | Self::PackSnorm2x16
            | Self::PackUnorm4x8
            | Self::PackSnorm4x8
            | Self::UnpackUnorm2x16
            | Self::UnpackSnorm2x16
            | Self::UnpackUnorm4x8
            | Self::UnpackSnorm4x8
            | Self::PackHalf2x16
            | Self::UnpackHalf2x16
            | Self::PackDouble2x32
            | Self::UnpackDouble2x32
            | Self::Length
            | Self::Distance
            | Self::Dot
            | Self::Cross
            | Self::Normalize
            | Self::Ftransform
            | Self::FaceForward
            | Self::Reflect
            | Self::Refract
            | Self::MatrixCompMult
            | Self::OuterProduct
            | Self::Transpose
            | Self::Determinant
            | Self::Inverse
            | Self::LessThan
            | Self::LessThanEqual
            | Self::GreaterThan
            | Self::GreaterThanEqual
            | Self::Equal
            | Self::NotEqual
            | Self::Any
            | Self::All
            | Self::Not
            | Self::BitfieldExtract
            | Self::BitfieldInsert
            | Self::BitfieldReverse
            | Self::BitCount
            | Self::FindLSB
            | Self::FindMSB
            | Self::ImageSize
            | Self::ImageSamples
            | Self::ImageLoad
            | Self::DFdx
            | Self::DFdy
            | Self::DFdxFine
            | Self::DFdyFine
            | Self::DFdxCoarse
            | Self::DFdyCoarse
            | Self::Fwidth
            | Self::FwidthFine
            | Self::FwidthCoarse
            | Self::InterpolateAtCentroid
            | Self::InterpolateAtSample
            | Self::InterpolateAtOffset
            | Self::Noise1
            | Self::Noise2
            | Self::Noise3
            | Self::Noise4 => BuiltinDetail::Pure,
            Self::TextureSize
            | Self::TextureQueryLod
            | Self::TextureQueryLevels
            | Self::TextureSamples
            | Self::Texture
            | Self::TextureProj
            | Self::TextureLod
            | Self::TextureOffset
            | Self::TexelFetch
            | Self::TexelFetchOffset
            | Self::TextureProjOffset
            | Self::TextureLodOffset
            | Self::TextureProjLod
            | Self::TextureProjLodOffset
            | Self::TextureGrad
            | Self::TextureGradOffset
            | Self::TextureProjGrad
            | Self::TextureProjGradOffset
            | Self::TextureGather
            | Self::TextureGatherOffset
            | Self::TextureGatherOffsets
            | Self::Texture1D
            | Self::Texture1DProj
            | Self::Texture1DLod
            | Self::Texture1DProjLod
            | Self::Texture2D
            | Self::Texture2DProj
            | Self::Texture2DLod
            | Self::Texture2DProjLod
            | Self::Texture2DGrad
            | Self::Texture2DProjGrad
            | Self::Texture3D
            | Self::Texture3DProj
            | Self::Texture3DLod
            | Self::Texture3DProjLod
            | Self::TextureCube
            | Self::TextureCubeLod
            | Self::Shadow1D
            | Self::Shadow2D
            | Self::Shadow1DProj
            | Self::Shadow2DProj
            | Self::Shadow1DLod
            | Self::Shadow2DLod
            | Self::Shadow1DProjLod
            | Self::Shadow2DProjLod
            | Self::TextureSize1D
            | Self::TextureSize2D
            | Self::TextureSize3D
            | Self::TextureSizeCube
            | Self::TextureSize2DArray => BuiltinDetail::Texture,
            Self::Modf | Self::Frexp => BuiltinDetail::OutParam1,
            Self::UaddCarry | Self::UsubBorrow => BuiltinDetail::OutParam2,
            Self::UmulExtended | Self::ImulExtended => BuiltinDetail::OutParam23,
            Self::AtomicAdd
            | Self::AtomicMin
            | Self::AtomicMax
            | Self::AtomicAnd
            | Self::AtomicOr
            | Self::AtomicXor
            | Self::AtomicExchange
            | Self::AtomicCompSwap => BuiltinDetail::MemoryAtomic,
            Self::ImageStore => BuiltinDetail::ImageStore,
            Self::ImageAtomicAdd
            | Self::ImageAtomicMin
            | Self::ImageAtomicMax
            | Self::ImageAtomicAnd
            | Self::ImageAtomicOr
            | Self::ImageAtomicXor
            | Self::ImageAtomicExchange
            | Self::ImageAtomicCompSwap => BuiltinDetail::ImageAtomic,
            Self::EmitVertex
            | Self::EndPrimitive
            | Self::EmitStreamVertex
            | Self::EndStreamPrimitive => BuiltinDetail::GeometryEmit,
            Self::Barrier
            | Self::MemoryBarrier
            | Self::MemoryBarrierAtomicCounter
            | Self::MemoryBarrierBuffer
            | Self::MemoryBarrierShared
            | Self::MemoryBarrierImage
            | Self::GroupMemoryBarrier => BuiltinDetail::WorkgroupBarrier,
            Self::SubgroupBarrier
            | Self::SubgroupMemoryBarrier
            | Self::SubgroupMemoryBarrierBuffer
            | Self::SubgroupMemoryBarrierShared
            | Self::SubgroupMemoryBarrierImage => BuiltinDetail::SubgroupBarrier,
            Self::SubgroupElect
            | Self::SubgroupAll
            | Self::SubgroupAny
            | Self::SubgroupAllEqual
            | Self::SubgroupBroadcast
            | Self::SubgroupBroadcastFirst
            | Self::SubgroupBallot
            | Self::SubgroupInverseBallot
            | Self::SubgroupBallotBitExtract
            | Self::SubgroupBallotBitCount
            | Self::SubgroupBallotInclusiveBitCount
            | Self::SubgroupBallotExclusiveBitCount
            | Self::SubgroupBallotFindLSB
            | Self::SubgroupBallotFindMSB
            | Self::SubgroupShuffle
            | Self::SubgroupShuffleXor
            | Self::SubgroupShuffleUp
            | Self::SubgroupShuffleDown
            | Self::SubgroupAdd
            | Self::SubgroupMul
            | Self::SubgroupMin
            | Self::SubgroupMax
            | Self::SubgroupAnd
            | Self::SubgroupOr
            | Self::SubgroupXor
            | Self::SubgroupInclusiveAdd
            | Self::SubgroupInclusiveMul
            | Self::SubgroupInclusiveMin
            | Self::SubgroupInclusiveMax
            | Self::SubgroupInclusiveAnd
            | Self::SubgroupInclusiveOr
            | Self::SubgroupInclusiveXor
            | Self::SubgroupExclusiveAdd
            | Self::SubgroupExclusiveMul
            | Self::SubgroupExclusiveMin
            | Self::SubgroupExclusiveMax
            | Self::SubgroupExclusiveAnd
            | Self::SubgroupExclusiveOr
            | Self::SubgroupExclusiveXor
            | Self::SubgroupQuadBroadcast
            | Self::SubgroupQuadSwapHorizontal
            | Self::SubgroupQuadSwapVertical
            | Self::SubgroupQuadSwapDiagonal => BuiltinDetail::SubgroupOp,
        }
    }

    pub(crate) const fn class(self) -> BuiltinClass {
        match self.detail() {
            BuiltinDetail::Pure | BuiltinDetail::Texture => BuiltinClass::Pure,
            BuiltinDetail::OutParam1 | BuiltinDetail::OutParam2 | BuiltinDetail::OutParam23 => {
                BuiltinClass::OutParam
            }
            BuiltinDetail::MemoryAtomic => BuiltinClass::MemoryAtomic,
            BuiltinDetail::ImageStore => BuiltinClass::ImageStore,
            BuiltinDetail::ImageAtomic => BuiltinClass::ImageAtomic,
            BuiltinDetail::GeometryEmit => BuiltinClass::GeometryEmit,
            BuiltinDetail::WorkgroupBarrier => BuiltinClass::WorkgroupBarrier,
            BuiltinDetail::SubgroupBarrier => BuiltinClass::SubgroupBarrier,
            BuiltinDetail::SubgroupOp => BuiltinClass::SubgroupOp,
        }
    }

    // WARN(spec-reading): is_texture_builtin matches the 21 GLSL 4.60 §8.9 texture functions plus 29 legacy compatibility texture/shadow/textureSize* functions and excludes storage image built-ins, GLSL 4.60 §8.9
    #[inline]
    pub const fn is_texture_builtin(self) -> bool {
        match self.detail() {
            BuiltinDetail::Texture => true,
            BuiltinDetail::Pure
            | BuiltinDetail::OutParam1
            | BuiltinDetail::OutParam2
            | BuiltinDetail::OutParam23
            | BuiltinDetail::MemoryAtomic
            | BuiltinDetail::ImageStore
            | BuiltinDetail::ImageAtomic
            | BuiltinDetail::GeometryEmit
            | BuiltinDetail::WorkgroupBarrier
            | BuiltinDetail::SubgroupBarrier
            | BuiltinDetail::SubgroupOp => false,
        }
    }

    // WARN(spec-reading): out_param_positions returns 0-based out-parameter indices for modf/frexp ([1]), uaddCarry/usubBorrow ([2]), and umulExtended/imulExtended ([2, 3]), GLSL 4.60 §8.3 & §8.8
    #[inline]
    pub const fn out_param_positions(self) -> &'static [usize] {
        match self.detail() {
            BuiltinDetail::OutParam1 => &[1],
            BuiltinDetail::OutParam2 => &[2],
            BuiltinDetail::OutParam23 => &[2, 3],
            BuiltinDetail::Pure
            | BuiltinDetail::Texture
            | BuiltinDetail::MemoryAtomic
            | BuiltinDetail::ImageStore
            | BuiltinDetail::ImageAtomic
            | BuiltinDetail::GeometryEmit
            | BuiltinDetail::WorkgroupBarrier
            | BuiltinDetail::SubgroupBarrier
            | BuiltinDetail::SubgroupOp => &[],
        }
    }

    // WARN(spec-reading): param_dir marks memory atomic arg 0 as InOut and the 6 out-param built-ins' output slots as Out, with all other built-in parameters In, GLSL 4.60 §8.3, §8.8 & §8.11
    #[inline]
    pub const fn param_dir(self, arg_idx: usize) -> ParamDir {
        match self.detail() {
            BuiltinDetail::OutParam1 if arg_idx == 1 => ParamDir::Out,
            BuiltinDetail::OutParam2 if arg_idx == 2 => ParamDir::Out,
            BuiltinDetail::OutParam23 if arg_idx == 2 || arg_idx == 3 => ParamDir::Out,
            BuiltinDetail::MemoryAtomic if arg_idx == 0 => ParamDir::InOut,
            BuiltinDetail::Pure
            | BuiltinDetail::Texture
            | BuiltinDetail::OutParam1
            | BuiltinDetail::OutParam2
            | BuiltinDetail::OutParam23
            | BuiltinDetail::MemoryAtomic
            | BuiltinDetail::ImageStore
            | BuiltinDetail::ImageAtomic
            | BuiltinDetail::GeometryEmit
            | BuiltinDetail::WorkgroupBarrier
            | BuiltinDetail::SubgroupBarrier
            | BuiltinDetail::SubgroupOp => ParamDir::In,
        }
    }

    // WARN(spec-reading): is_pure treats math, texture/image loads, derivatives, and non-barrier subgroup ops as pure while excluding out-param writers, atomics, stores, emits, and barriers, GLSL 4.60 §8
    #[inline]
    pub const fn is_pure(self) -> bool {
        matches!(self.class(), BuiltinClass::Pure | BuiltinClass::SubgroupOp)
    }

    #[inline]
    pub const fn is_memory_atomic(self) -> bool {
        matches!(self.class(), BuiltinClass::MemoryAtomic)
    }

    #[inline]
    pub const fn is_image_atomic(self) -> bool {
        matches!(self.class(), BuiltinClass::ImageAtomic)
    }

    // WARN(spec-reading): is_subgroup includes both subgroup operations and the 5 subgroup barrier builtins, no rule found (GL_KHR_shader_subgroup_basic)
    #[inline]
    pub const fn is_subgroup(self) -> bool {
        matches!(
            self.class(),
            BuiltinClass::SubgroupBarrier | BuiltinClass::SubgroupOp
        )
    }

    #[inline]
    pub const fn is_subgroup_barrier(self) -> bool {
        matches!(self.class(), BuiltinClass::SubgroupBarrier)
    }

    // WARN(spec-reading): is_barrier classifies the 7 core barrier builtins plus 5 GL_KHR_shader_subgroup_basic barriers as barriers, GLSL 4.60 §8.16 & §8.17
    #[inline]
    pub const fn is_barrier(self) -> bool {
        matches!(
            self.class(),
            BuiltinClass::WorkgroupBarrier | BuiltinClass::SubgroupBarrier
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParamSig {
    pub name: Option<String>,
    pub ty: TypeId,
    pub dir: ParamDir,
    pub memory: MemoryQual,
    pub symbol: Option<SymbolId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunctionSig {
    pub name: String,
    pub ret_ty: TypeId,
    pub params: Vec<ParamSig>,
    pub has_body: bool,
    pub span: Span,
}

#[derive(Clone, Debug, Default)]
pub struct Scope {
    pub parent: Option<ScopeId>,
    pub values: BTreeMap<String, SymbolId>,
    pub types: BTreeMap<String, TypeId>,
    pub functions: BTreeMap<String, Vec<FuncSigId>>,
}

#[derive(Clone, Debug, Default)]
pub struct SymbolArena {
    pub symbols: Arena<Symbol>,
    pub func_sigs: Arena<FunctionSig>,
    pub scopes: Arena<Scope>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arena::Idx;

    #[test]
    fn symbol_new_initializes_defaults() {
        let ty = Idx::from_raw(3);
        let sym = Symbol::new("x", ty, SymbolKind::Local, Span::new(1, 2));
        assert_eq!(sym.name, "x");
        assert_eq!(sym.ty, ty);
        assert_eq!(sym.kind, SymbolKind::Local);
        assert_eq!(sym.span, Span::new(1, 2));
        assert_eq!(sym.binding, BindingSpec::default());
        assert_eq!(sym.interp, None);
        assert_eq!(sym.sampling, None);
        assert_eq!(sym.memory, MemoryQual::default());
        assert!(!sym.invariant && !sym.precise && !sym.patch && !sym.is_push_constant);
        assert_eq!(sym.const_init, None);
    }

    #[test]
    fn builtin_fn_predicates_classify_categories() {
        assert!(BuiltinFn::Sin.is_pure());
        assert!(BuiltinFn::Texture.is_pure());
        assert!(BuiltinFn::ImageLoad.is_pure());
        assert!(!BuiltinFn::Sin.is_barrier());
        assert!(!BuiltinFn::Sin.is_subgroup());

        assert!(!BuiltinFn::Modf.is_pure());
        assert!(!BuiltinFn::Frexp.is_pure());
        assert!(!BuiltinFn::ImulExtended.is_pure());

        assert!(BuiltinFn::AtomicAdd.is_memory_atomic());
        assert!(!BuiltinFn::AtomicAdd.is_image_atomic());
        assert!(!BuiltinFn::AtomicAdd.is_pure());

        assert!(BuiltinFn::ImageAtomicCompSwap.is_image_atomic());
        assert!(!BuiltinFn::ImageAtomicCompSwap.is_memory_atomic());
        assert!(!BuiltinFn::ImageAtomicCompSwap.is_pure());
        assert!(!BuiltinFn::ImageStore.is_pure());
        assert!(!BuiltinFn::ImageStore.is_image_atomic());

        assert!(BuiltinFn::Barrier.is_barrier());
        assert!(!BuiltinFn::Barrier.is_subgroup_barrier());
        assert!(!BuiltinFn::Barrier.is_subgroup());
        assert!(!BuiltinFn::Barrier.is_pure());

        assert!(BuiltinFn::SubgroupBarrier.is_barrier());
        assert!(BuiltinFn::SubgroupBarrier.is_subgroup_barrier());
        assert!(BuiltinFn::SubgroupBarrier.is_subgroup());
        assert!(!BuiltinFn::SubgroupBarrier.is_pure());

        assert!(BuiltinFn::SubgroupAdd.is_subgroup());
        assert!(!BuiltinFn::SubgroupAdd.is_subgroup_barrier());
        assert!(!BuiltinFn::SubgroupAdd.is_barrier());
        assert!(BuiltinFn::SubgroupAdd.is_pure());

        assert!(!BuiltinFn::EmitVertex.is_pure());
        assert_eq!(format!("{:?}", BuiltinFn::Sin.class()), "Pure");
        assert_eq!(
            format!("{:?}", BuiltinFn::SubgroupBarrier.class()),
            "SubgroupBarrier"
        );
    }

    #[test]
    fn three_argument_min_max_and_median_are_pure_input_only_math() {
        for builtin in [BuiltinFn::Min3, BuiltinFn::Max3, BuiltinFn::Mid3] {
            assert_eq!(builtin.class(), BuiltinClass::Pure);
            assert!(builtin.is_pure());
            assert!(!builtin.is_texture_builtin());
            assert!(builtin.out_param_positions().is_empty());
            for arg in 0..3 {
                assert_eq!(builtin.param_dir(arg), ParamDir::In);
            }
        }
    }

    #[test]
    fn builtin_var_is_subgroup_mask_matches_five_ballot_masks() {
        for bv in BuiltinVar::SUBGROUP_MASKS {
            assert!(bv.is_subgroup_mask(), "{bv:?} should be a subgroup mask");
        }
        for bv in [
            BuiltinVar::NumSubgroups,
            BuiltinVar::SubgroupId,
            BuiltinVar::SubgroupSize,
            BuiltinVar::SubgroupInvocationId,
            BuiltinVar::Position,
            BuiltinVar::FragCoord,
            BuiltinVar::ClipVertex,
            BuiltinVar::Limit(GlslLimit::MaxClipDistances),
            BuiltinVar::State(BuiltinState::ClipPlane),
        ] {
            assert!(
                !bv.is_subgroup_mask(),
                "{bv:?} should not be a subgroup mask"
            );
        }
    }

    #[test]
    fn builtin_fn_out_params_and_param_dir_match_spec() {
        assert_eq!(BuiltinFn::Modf.out_param_positions(), &[1]);
        assert_eq!(BuiltinFn::Frexp.out_param_positions(), &[1]);
        assert_eq!(BuiltinFn::UaddCarry.out_param_positions(), &[2]);
        assert_eq!(BuiltinFn::UsubBorrow.out_param_positions(), &[2]);
        assert_eq!(BuiltinFn::UmulExtended.out_param_positions(), &[2, 3]);
        assert_eq!(BuiltinFn::ImulExtended.out_param_positions(), &[2, 3]);
        assert_eq!(BuiltinFn::Sin.out_param_positions(), &[]);
        assert_eq!(BuiltinFn::AtomicAdd.out_param_positions(), &[]);

        assert_eq!(BuiltinFn::Modf.param_dir(0), ParamDir::In);
        assert_eq!(BuiltinFn::Modf.param_dir(1), ParamDir::Out);
        assert_eq!(BuiltinFn::Frexp.param_dir(1), ParamDir::Out);
        assert_eq!(BuiltinFn::UaddCarry.param_dir(1), ParamDir::In);
        assert_eq!(BuiltinFn::UaddCarry.param_dir(2), ParamDir::Out);
        assert_eq!(BuiltinFn::UsubBorrow.param_dir(2), ParamDir::Out);
        assert_eq!(BuiltinFn::UmulExtended.param_dir(1), ParamDir::In);
        assert_eq!(BuiltinFn::UmulExtended.param_dir(2), ParamDir::Out);
        assert_eq!(BuiltinFn::UmulExtended.param_dir(3), ParamDir::Out);
        assert_eq!(BuiltinFn::ImulExtended.param_dir(2), ParamDir::Out);
        assert_eq!(BuiltinFn::ImulExtended.param_dir(3), ParamDir::Out);
        assert_eq!(BuiltinFn::AtomicAdd.param_dir(0), ParamDir::InOut);
        assert_eq!(BuiltinFn::AtomicAdd.param_dir(1), ParamDir::In);
        assert_eq!(BuiltinFn::AtomicCompSwap.param_dir(0), ParamDir::InOut);
        assert_eq!(BuiltinFn::AtomicCompSwap.param_dir(2), ParamDir::In);
        assert_eq!(BuiltinFn::Sin.param_dir(0), ParamDir::In);
    }

    #[test]
    fn builtin_fn_is_texture_builtin_matches_fifty_texture_ops() {
        let texture_fns = [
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
        ];
        assert_eq!(texture_fns.len(), 50);
        for bf in texture_fns {
            assert!(
                bf.is_texture_builtin(),
                "{bf:?} should be a texture builtin"
            );
            assert!(bf.is_pure());
        }
        for non_tex in [
            BuiltinFn::Sin,
            BuiltinFn::ImageSize,
            BuiltinFn::ImageSamples,
            BuiltinFn::ImageLoad,
            BuiltinFn::ImageStore,
            BuiltinFn::ImageAtomicAdd,
            BuiltinFn::Barrier,
            BuiltinFn::SubgroupAdd,
        ] {
            assert!(
                !non_tex.is_texture_builtin(),
                "{non_tex:?} should not be a texture builtin"
            );
        }
    }
}
