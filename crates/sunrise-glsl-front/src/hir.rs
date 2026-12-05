use std::collections::BTreeMap;

use crate::arena::{Arena, Idx};
use crate::ast::{AssignOp, BinaryOp, UnaryOp};
use crate::diag::Diagnostic;
use crate::pp::BlockComment;
use crate::result::{CommentDirectiveEntry, ConstDirectiveEntry, ProgramReflection, UsedResources};
use crate::span::{SourceMap, Span};
use crate::stage::{ExtensionDirective, StageKind, VersionDirective};
use crate::sym::{BuiltinFn, BuiltinVar, ConstValue, FuncSigId, SymbolArena, SymbolId};
use crate::types::{Interpolation, Sampling, TypeArena, TypeId, VecSize};

pub type HirExprId = Idx<HirExpr>;
pub type HirStmtId = Idx<HirStmt>;
pub type HirFuncId = Idx<HirFunction>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Coercion {
    IntToUint,
    IntToFloat,
    UintToFloat,
    FloatToDouble,
    IntToDouble,
    UintToDouble,
    ScalarSplat(VecSize),
    BoolToU32,
    U32ToBool,
    BoolToI32,
    I32ToBool,
    WidenToVec4,
    UintToInt,
    IntToUintCast,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallTarget {
    User(HirFuncId),
    Builtin(BuiltinFn),
    TypeCtor(TypeId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleLod {
    Auto,
    Zero,
    Exact(HirExprId),
    Bias(HirExprId),
    Gradient { ddx: HirExprId, ddy: HirExprId },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageCoordCapture {
    pub symbol: SymbolId,
    pub value: HirExprId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageAtomicOperands {
    pub image: HirExprId,
    pub position: HirExprId,
    pub array_index: Option<HirExprId>,
    pub sample: Option<HirExprId>,
    pub coord_capture: Option<ImageCoordCapture>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageAtomicOp {
    Add,
    Min,
    Max,
    And,
    Or,
    Xor,
    Exchange,
    CompSwap { compare: HirExprId },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BarrierMask {
    pub execution_workgroup: bool,
    pub memory_workgroup: bool,
    pub memory_storage: bool,
    pub memory_texture: bool,
    pub execution_subgroup: bool,
}

impl BarrierMask {
    pub(crate) const fn from_builtin(bf: BuiltinFn) -> Option<Self> {
        match bf {
            // WARN(spec-reading): barrier() sets execution_workgroup and memory_workgroup only without storage/texture memory barriers, GLSL 4.60 §8.16
            BuiltinFn::Barrier => Some(Self {
                execution_workgroup: true,
                memory_workgroup: true,
                memory_storage: false,
                memory_texture: false,
                execution_subgroup: false,
            }),
            // WARN(spec-reading): memoryBarrier/groupMemoryBarrier/subgroupMemoryBarrier set workgroup, storage, and texture memory barriers, GLSL 4.60 §8.17
            BuiltinFn::MemoryBarrier
            | BuiltinFn::GroupMemoryBarrier
            | BuiltinFn::SubgroupMemoryBarrier => Some(Self {
                execution_workgroup: false,
                memory_workgroup: true,
                memory_storage: true,
                memory_texture: true,
                execution_subgroup: false,
            }),
            // WARN(spec-reading): memoryBarrierAtomicCounter() sets memory_storage only without workgroup/texture barriers, GLSL 4.60 §8.17
            BuiltinFn::MemoryBarrierAtomicCounter
            | BuiltinFn::MemoryBarrierBuffer
            | BuiltinFn::SubgroupMemoryBarrierBuffer => Some(Self {
                execution_workgroup: false,
                memory_workgroup: false,
                memory_storage: true,
                memory_texture: false,
                execution_subgroup: false,
            }),
            BuiltinFn::MemoryBarrierShared | BuiltinFn::SubgroupMemoryBarrierShared => Some(Self {
                execution_workgroup: false,
                memory_workgroup: true,
                memory_storage: false,
                memory_texture: false,
                execution_subgroup: false,
            }),
            BuiltinFn::MemoryBarrierImage | BuiltinFn::SubgroupMemoryBarrierImage => Some(Self {
                execution_workgroup: false,
                memory_workgroup: false,
                memory_storage: false,
                memory_texture: true,
                execution_subgroup: false,
            }),
            // WARN(spec-reading): subgroupBarrier() sets execution_subgroup only without workgroup/storage/texture barriers, no rule found (GL_KHR_shader_subgroup_basic)
            BuiltinFn::SubgroupBarrier => Some(Self {
                execution_workgroup: false,
                memory_workgroup: false,
                memory_storage: false,
                memory_texture: false,
                execution_subgroup: true,
            }),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct HirExpr {
    pub kind: HirExprKind,
    pub ty: TypeId,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HirExprKind {
    Const(ConstValue),
    ZeroValue,
    Symbol(SymbolId),
    Coerce {
        expr: HirExprId,
        kind: Coercion,
    },
    Unary {
        op: UnaryOp,
        operand: HirExprId,
    },
    Binary {
        op: BinaryOp,
        lhs: HirExprId,
        rhs: HirExprId,
    },
    Assign {
        op: AssignOp,
        lhs: HirExprId,
        rhs: HirExprId,
    },
    Ternary {
        cond: HirExprId,
        then_expr: HirExprId,
        else_expr: HirExprId,
    },
    Call {
        target: CallTarget,
        args: Vec<HirExprId>,
    },
    Index {
        base: HirExprId,
        index: HirExprId,
    },
    Field {
        base: HirExprId,
        field_index: u32,
    },
    Swizzle {
        base: HirExprId,
        indices: [u8; 4],
        len: u8,
    },
    RuntimeArrayLength {
        array: HirExprId,
    },
    Compose {
        ty: TypeId,
        components: Vec<HirExprId>,
    },
    Sequence(Vec<HirExprId>),
    SampleImage {
        texture: HirExprId,
        sampler: HirExprId,
        coord: HirExprId,
        array_index: Option<HirExprId>,
        offset: Option<HirExprId>,
        lod: SampleLod,
        depth_ref: Option<HirExprId>,
        gather_component: Option<u8>,
        clamp_to_edge: bool,
    },
    LoadImage {
        image: HirExprId,
        coord: HirExprId,
        array_index: Option<HirExprId>,
        sample: Option<HirExprId>,
        level: Option<HirExprId>,
        coord_capture: Option<ImageCoordCapture>,
    },
    ImageAtomic {
        op: ImageAtomicOp,
        operands: ImageAtomicOperands,
        value: HirExprId,
    },
    ImageQuery {
        image: HirExprId,
        query: ImageQueryKind,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageQueryKind {
    Size { level: Option<HirExprId> },
    NumLevels,
    NumLayers,
    NumSamples,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HirStmt {
    pub kind: HirStmtKind,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SwitchCaseValue {
    I32(i32),
    U32(u32),
    Default,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SwitchArm {
    pub value: SwitchCaseValue,
    pub body: Vec<HirStmtId>,
    pub fall_through: bool,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HirStmtKind {
    Empty,
    LocalDecl {
        symbol: SymbolId,
        init: Option<HirExprId>,
    },
    Expr(HirExprId),
    Block(Vec<HirStmtId>),
    If {
        cond: HirExprId,
        then_body: Vec<HirStmtId>,
        else_body: Vec<HirStmtId>,
    },
    Switch {
        selector: HirExprId,
        arms: Vec<SwitchArm>,
    },
    Loop {
        init: Vec<HirStmtId>,
        cond: Option<HirExprId>,
        post_test: bool,
        body: Vec<HirStmtId>,
        continuing: Vec<HirStmtId>,
    },
    Break,
    Continue,
    Return(Option<HirExprId>),
    Discard,
    Barrier(BarrierMask),
    ImageStore {
        image: HirExprId,
        coord: HirExprId,
        array_index: Option<HirExprId>,
        value: HirExprId,
    },
    EmitVertex {
        stream: u32,
    },
    EndPrimitive {
        stream: u32,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct HirFunction {
    pub name: String,
    pub sig: FuncSigId,
    pub params: Vec<SymbolId>,
    pub ret_ty: TypeId,
    pub body: Vec<HirStmtId>,
    pub span: Span,
    pub reachable: bool,
    pub writes_storage: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GeomInputPrim {
    Points,
    Lines,
    LinesAdjacency,
    Triangles,
    TrianglesAdjacency,
}

impl GeomInputPrim {
    pub const fn vertex_count(self) -> u32 {
        match self {
            Self::Points => 1,
            Self::Lines => 2,
            Self::Triangles => 3,
            Self::LinesAdjacency => 4,
            Self::TrianglesAdjacency => 6,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GeomOutputPrim {
    Points,
    LineStrip,
    TriangleStrip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GeometryLayout {
    pub input_prim: GeomInputPrim,
    pub output_prim: GeomOutputPrim,
    pub max_vertices: u32,
    pub invocations: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TessControlLayout {
    pub vertices: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TessPrim {
    Triangles,
    Quads,
    Isolines,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TessSpacing {
    Equal,
    FractionalEven,
    FractionalOdd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TessOrder {
    Cw,
    Ccw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TessEvalLayout {
    pub prim: TessPrim,
    pub spacing: TessSpacing,
    pub order: TessOrder,
    pub point_mode: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ComputeLayout {
    pub local_size: [u32; 3],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DepthLayout {
    Any,
    Greater,
    Less,
    Unchanged,
}

#[derive(Clone, Debug)]
pub struct BuiltinBlockRedeclaration {
    pub name: String,
    pub is_input: bool,
    pub members: Vec<String>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct TypedStage {
    pub stage: StageKind,
    pub version: VersionDirective,
    pub extensions: Vec<ExtensionDirective>,
    pub source_map: SourceMap,
    pub comments: Vec<BlockComment>,
    pub types: TypeArena,
    pub symbols: SymbolArena,
    pub exprs: Arena<HirExpr>,
    pub stmts: Arena<HirStmt>,
    pub functions: Arena<HirFunction>,
    pub entry: Option<HirFuncId>,
    pub globals: Vec<SymbolId>,
    pub global_inits: Vec<(SymbolId, HirExprId)>,
    pub builtin_block_redeclarations: Vec<BuiltinBlockRedeclaration>,
    pub geometry_layout: Option<GeometryLayout>,
    pub tess_control_layout: Option<TessControlLayout>,
    pub tess_eval_layout: Option<TessEvalLayout>,
    pub compute_layout: Option<ComputeLayout>,
    pub early_fragment_tests: bool,
    pub depth_layout: Option<DepthLayout>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Clone, Debug)]
pub struct TypedProgram {
    pub stages: BTreeMap<StageKind, TypedStage>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EntryBinding {
    BuiltIn(BuiltinVar),
    Location {
        location: u32,
        interp: Option<Interpolation>,
        sampling: Option<Sampling>,
        second_blend_source: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryIoSlot {
    pub symbol: SymbolId,
    pub name: String,
    pub ty: TypeId,
    pub binding: EntryBinding,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StageEntryInterface {
    pub entry_name: String,
    pub inputs: Vec<EntryIoSlot>,
    pub outputs: Vec<EntryIoSlot>,
    pub workgroup_size: [u32; 3],
    pub early_depth_test: bool,
    pub depth_layout: Option<DepthLayout>,
}

#[derive(Clone, Debug)]
pub struct LoweredProgram {
    pub stages: BTreeMap<StageKind, TypedStage>,
    pub entries: BTreeMap<StageKind, StageEntryInterface>,
    pub reflection: ProgramReflection,
    pub used: UsedResources,
    pub const_directives: Vec<ConstDirectiveEntry>,
    pub comment_directives: Vec<CommentDirectiveEntry>,
    pub capabilities: naga::valid::Capabilities,
    pub diagnostics: Vec<Diagnostic>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn barrier_mask_reconciles_barrier_subgroup_and_atomic_counter() {
        assert_eq!(
            BarrierMask::from_builtin(BuiltinFn::Barrier),
            Some(BarrierMask {
                execution_workgroup: true,
                memory_workgroup: true,
                memory_storage: false,
                memory_texture: false,
                execution_subgroup: false,
            })
        );
        assert_eq!(
            BarrierMask::from_builtin(BuiltinFn::SubgroupBarrier),
            Some(BarrierMask {
                execution_workgroup: false,
                memory_workgroup: false,
                memory_storage: false,
                memory_texture: false,
                execution_subgroup: true,
            })
        );
        assert_eq!(
            BarrierMask::from_builtin(BuiltinFn::MemoryBarrierAtomicCounter),
            Some(BarrierMask {
                execution_workgroup: false,
                memory_workgroup: false,
                memory_storage: true,
                memory_texture: false,
                execution_subgroup: false,
            })
        );
    }

    #[test]
    fn barrier_mask_covers_all_barrier_builtins_and_rejects_others() {
        let barriers = [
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
        ];
        for b in barriers {
            assert!(b.is_barrier());
            assert!(BarrierMask::from_builtin(b).is_some());
        }
        for non_barrier in [
            BuiltinFn::Sin,
            BuiltinFn::AtomicAdd,
            BuiltinFn::ImageStore,
            BuiltinFn::SubgroupAdd,
            BuiltinFn::EmitVertex,
        ] {
            assert!(!non_barrier.is_barrier());
            assert_eq!(BarrierMask::from_builtin(non_barrier), None);
        }
    }
}
