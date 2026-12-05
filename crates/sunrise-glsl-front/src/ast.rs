use crate::arena::{Arena, Idx};
use crate::lex::Keyword;
use crate::span::Span;
use crate::stage::{ExtensionDirective, StageKind, VersionDirective};

pub type TypeSpecId = Idx<TypeSpec>;
pub type ExprId = Idx<Expr>;
pub type StmtId = Idx<Stmt>;
pub type DeclId = Idx<Decl>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StorageQual {
    Const,
    In,
    Out,
    InOut,
    Uniform,
    Buffer,
    Shared,
    Attribute,
    Varying,
    PatchIn,
    PatchOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InterpQual {
    Smooth,
    Flat,
    NoPerspective,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AuxQual {
    Centroid,
    Sample,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PrecisionQual {
    Highp,
    Mediump,
    Lowp,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MemoryQual {
    pub coherent: bool,
    pub volatile: bool,
    pub restrict: bool,
    pub readonly: bool,
    pub writeonly: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ParamDir {
    #[default]
    In,
    Out,
    InOut,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutItem {
    pub name: String,
    pub value: Option<ExprId>,
    pub span: Span,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TypeQualifiers {
    pub storage: Option<StorageQual>,
    pub interp: Option<InterpQual>,
    pub aux: Option<AuxQual>,
    pub precision: Option<PrecisionQual>,
    pub memory: MemoryQual,
    pub invariant: bool,
    pub precise: bool,
    pub layout: Vec<LayoutItem>,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArrayDim {
    pub size: Option<ExprId>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeSpec {
    pub kind: TypeSpecKind,
    pub dims: Vec<ArrayDim>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypeSpecKind {
    Builtin(Keyword),
    Named(String),
    Struct(StructSpec),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructSpec {
    pub name: Option<String>,
    pub fields: Vec<StructField>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructField {
    pub qualifiers: TypeQualifiers,
    pub ty: TypeSpecId,
    pub declarators: Vec<FieldDeclarator>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldDeclarator {
    pub name: String,
    pub dims: Vec<ArrayDim>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Initializer {
    Expr(ExprId),
    List(Vec<Initializer>, Span),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VarDeclarator {
    pub name: String,
    pub dims: Vec<ArrayDim>,
    pub init: Option<Initializer>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParamDecl {
    pub qualifiers: TypeQualifiers,
    pub dir: ParamDir,
    pub ty: TypeSpecId,
    pub name: Option<String>,
    pub dims: Vec<ArrayDim>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterfaceBlockDecl {
    pub qualifiers: TypeQualifiers,
    pub block_name: String,
    pub members: Vec<StructField>,
    pub instance_name: Option<String>,
    pub instance_dims: Vec<ArrayDim>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decl {
    pub kind: DeclKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeclKind {
    Empty,
    PrecisionDefault {
        precision: PrecisionQual,
        ty: TypeSpecId,
    },
    QualifierOnly {
        qualifiers: TypeQualifiers,
        names: Vec<String>,
    },
    Var {
        qualifiers: TypeQualifiers,
        ty: TypeSpecId,
        declarators: Vec<VarDeclarator>,
    },
    InterfaceBlock(InterfaceBlockDecl),
    FunctionProto {
        ret_qualifiers: TypeQualifiers,
        ret_ty: TypeSpecId,
        name: String,
        params: Vec<ParamDecl>,
    },
    FunctionDef {
        ret_qualifiers: TypeQualifiers,
        ret_ty: TypeSpecId,
        name: String,
        params: Vec<ParamDecl>,
        body: Vec<StmtId>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForInit {
    Empty,
    Decl(DeclId),
    Expr(ExprId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    Expr(ExprId),
    Decl(DeclId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StmtKind {
    Empty,
    Decl(DeclId),
    Expr(ExprId),
    Block(Vec<StmtId>),
    If {
        cond: ExprId,
        then_branch: StmtId,
        else_branch: Option<StmtId>,
    },
    Switch {
        selector: ExprId,
        body: Vec<StmtId>,
    },
    Case(ExprId),
    Default,
    While {
        cond: Condition,
        body: StmtId,
    },
    DoWhile {
        body: StmtId,
        cond: ExprId,
    },
    For {
        init: ForInit,
        cond: Option<Condition>,
        step: Option<ExprId>,
        body: StmtId,
    },
    Break,
    Continue,
    Return(Option<ExprId>),
    Discard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnaryOp {
    Plus,
    Neg,
    Not,
    BitNot,
    PreInc,
    PreDec,
    PostInc,
    PostDec,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Shl,
    Shr,
    Lt,
    Gt,
    Le,
    Ge,
    Eq,
    Ne,
    BitAnd,
    BitXor,
    BitOr,
    LogAnd,
    LogXor,
    LogOr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AssignOp {
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    ModAssign,
    ShlAssign,
    ShrAssign,
    BitAndAssign,
    BitXorAssign,
    BitOrAssign,
}

impl AssignOp {
    pub const fn to_binary_op(self) -> Option<BinaryOp> {
        match self {
            Self::Assign => None,
            Self::AddAssign => Some(BinaryOp::Add),
            Self::SubAssign => Some(BinaryOp::Sub),
            Self::MulAssign => Some(BinaryOp::Mul),
            Self::DivAssign => Some(BinaryOp::Div),
            Self::ModAssign => Some(BinaryOp::Mod),
            Self::ShlAssign => Some(BinaryOp::Shl),
            Self::ShrAssign => Some(BinaryOp::Shr),
            Self::BitAndAssign => Some(BinaryOp::BitAnd),
            Self::BitXorAssign => Some(BinaryOp::BitXor),
            Self::BitOrAssign => Some(BinaryOp::BitOr),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExprKind {
    BoolLit(bool),
    IntLit(i32),
    UintLit(u32),
    FloatLit(f32),
    DoubleLit(f64),
    Ident(String),
    Unary {
        op: UnaryOp,
        operand: ExprId,
    },
    Binary {
        op: BinaryOp,
        lhs: ExprId,
        rhs: ExprId,
    },
    Assign {
        op: AssignOp,
        lhs: ExprId,
        rhs: ExprId,
    },
    Ternary {
        cond: ExprId,
        then_expr: ExprId,
        else_expr: ExprId,
    },
    Call {
        callee: String,
        args: Vec<ExprId>,
    },
    TypeCtor {
        ty: TypeSpecId,
        args: Vec<ExprId>,
    },
    MethodCall {
        receiver: ExprId,
        method: String,
        args: Vec<ExprId>,
    },
    Index {
        base: ExprId,
        index: ExprId,
    },
    Field {
        base: ExprId,
        field: String,
    },
    Sequence(Vec<ExprId>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct TranslationUnit {
    pub stage: StageKind,
    pub version: VersionDirective,
    pub extensions: Vec<ExtensionDirective>,
    pub decls: Vec<DeclId>,
    pub exprs: Arena<Expr>,
    pub stmts: Arena<Stmt>,
    pub decl_arena: Arena<Decl>,
    pub type_specs: Arena<TypeSpec>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assign_op_to_binary_op_maps_all_variants() {
        assert_eq!(AssignOp::Assign.to_binary_op(), None);
        assert_eq!(AssignOp::AddAssign.to_binary_op(), Some(BinaryOp::Add));
        assert_eq!(AssignOp::SubAssign.to_binary_op(), Some(BinaryOp::Sub));
        assert_eq!(AssignOp::MulAssign.to_binary_op(), Some(BinaryOp::Mul));
        assert_eq!(AssignOp::DivAssign.to_binary_op(), Some(BinaryOp::Div));
        assert_eq!(AssignOp::ModAssign.to_binary_op(), Some(BinaryOp::Mod));
        assert_eq!(AssignOp::ShlAssign.to_binary_op(), Some(BinaryOp::Shl));
        assert_eq!(AssignOp::ShrAssign.to_binary_op(), Some(BinaryOp::Shr));
        assert_eq!(
            AssignOp::BitAndAssign.to_binary_op(),
            Some(BinaryOp::BitAnd)
        );
        assert_eq!(
            AssignOp::BitXorAssign.to_binary_op(),
            Some(BinaryOp::BitXor)
        );
        assert_eq!(AssignOp::BitOrAssign.to_binary_op(), Some(BinaryOp::BitOr));
    }
}
