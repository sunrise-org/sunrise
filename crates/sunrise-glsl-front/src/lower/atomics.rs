use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{AssignOp, BinaryOp, ParamDir, UnaryOp};
use crate::diag::{DiagCode, DiagnosticBag, Severity};
use crate::env::Environment;
use crate::hir::{
    CallTarget, Coercion, HirExprId, HirExprKind, HirStmtId, HirStmtKind, TypedProgram, TypedStage,
};
use crate::hir_walk::{
    HirStmtPartMut, HirVisitor, HirWalkError, ReachableRoots, VisitControl, VisitOpts,
    is_trivially_pure_expr, map_expr_children, map_stmt_parts, resolve_reachable_func_ids,
    visit_reachable_functions_with_opts,
};
use crate::limits::Limits;
use crate::lower::hir_build::HirBuilder;
use crate::sema::layout::{LayoutQueryError, query_materialized_layout};
use crate::span::{SourceMap, Span};
use crate::stage::StageKind;
use crate::sym::{SymbolId, SymbolKind};
use crate::types::{
    ArraySize, ScalarTy, StructDef, StructFieldTy, Type, TypeArena, TypeId, VecSize,
};

const MAX_INLINE_ARRAY_COPY: u32 = 64;
const MAX_EXPR_ARRAY_COPY: u32 = 256;

pub(crate) fn lower_atomics(
    program: &mut TypedProgram,
    env: &Environment,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) {
    if diags.has_errors() {
        return;
    }
    for stage in program.stages.values_mut() {
        lower_stage_atomics(stage, env, limits, diags);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PathStep {
    Field(u32),
    ArrayElem,
    VecComponent,
}

#[derive(Clone, Debug)]
enum UpgradeNode {
    Plain(TypeId),
    AtomicScalar {
        logical_ty: TypeId,
        storage_ty: TypeId,
    },
    SplitVector {
        scalar: ScalarTy,
        vec_size: VecSize,
        scalar_ty: TypeId,
        atomic_ty: TypeId,
        logical_ty: TypeId,
        storage_ty: TypeId,
    },
    Array {
        elem: Box<UpgradeNode>,
        size: ArraySize,
        logical_ty: TypeId,
        storage_ty: TypeId,
    },
    Struct {
        fields: Vec<UpgradeField>,
        logical_ty: TypeId,
        storage_ty: TypeId,
    },
}

#[derive(Clone, Debug)]
struct UpgradeField {
    storage_field_index: u32,
    node: UpgradeNode,
}

impl UpgradeNode {
    fn is_plain(&self) -> bool {
        matches!(self, Self::Plain(_))
    }

    fn logical_ty(&self) -> TypeId {
        match self {
            Self::Plain(ty)
            | Self::AtomicScalar { logical_ty: ty, .. }
            | Self::SplitVector { logical_ty: ty, .. }
            | Self::Array { logical_ty: ty, .. }
            | Self::Struct { logical_ty: ty, .. } => *ty,
        }
    }

    fn storage_ty(&self) -> TypeId {
        match self {
            Self::Plain(ty)
            | Self::AtomicScalar { storage_ty: ty, .. }
            | Self::SplitVector { storage_ty: ty, .. }
            | Self::Array { storage_ty: ty, .. }
            | Self::Struct { storage_ty: ty, .. } => *ty,
        }
    }
}

fn lower_stage_atomics(
    stage: &mut TypedStage,
    env: &Environment,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) {
    if stage
        .diagnostics
        .iter()
        .any(|d| d.severity == Severity::Error)
    {
        return;
    }
    let max_expr_depth = limits.max_parse_depth.saturating_mul(2).max(256);
    let max_type_depth = limits.max_type_depth.max(32);

    let mut targets: BTreeMap<SymbolId, BTreeSet<Vec<PathStep>>> = BTreeMap::new();
    collect_stage_atomic_targets(
        stage,
        env.buffers.split_atomic_vectors,
        max_expr_depth,
        &mut targets,
        diags,
    );

    if targets.is_empty() {
        return;
    }

    let mut upgraded_globals: BTreeMap<SymbolId, UpgradeNode> = BTreeMap::new();
    let stage_kind = stage.stage;
    let mut upgrade_ctx = UpgradeCtx {
        stage_kind,
        source_map: &stage.source_map,
        max_depth: max_type_depth,
        diags,
        type_depth_reported: false,
    };
    for (root_sym, paths) in &targets {
        let sym = stage.symbols.symbols.get(*root_sym);
        let root_ty = sym.ty;
        let root_span = sym.span;
        let is_storage = matches!(sym.kind, SymbolKind::StorageBlock { .. });
        let path_slices: Vec<&[PathStep]> = paths.iter().map(Vec::as_slice).collect();
        let node = build_upgrade_node(
            &mut stage.types,
            root_ty,
            &path_slices,
            None,
            is_storage,
            is_storage,
            root_span,
            0,
            &mut upgrade_ctx,
        );
        if !node.is_plain() {
            stage.symbols.symbols.get_mut(*root_sym).ty = node.storage_ty();
            upgraded_globals.insert(*root_sym, node);
        }
    }

    if upgraded_globals.is_empty() {
        return;
    }

    let mut upgraded_members: BTreeMap<SymbolId, UpgradeNode> = BTreeMap::new();
    let sym_count = stage.symbols.symbols.len();
    for raw in 0..sym_count {
        let sym_id = crate::arena::Idx::from_raw(raw as u32);
        let (block, field_index) = match &stage.symbols.symbols.get(sym_id).kind {
            SymbolKind::StorageBlockMember { block, field_index } => (*block, *field_index),
            _ => continue,
        };
        let Some(UpgradeNode::Struct { fields, .. }) = upgraded_globals.get(&block) else {
            continue;
        };
        let Some(uf) = fields.get(field_index as usize) else {
            continue;
        };
        let sym_mut = stage.symbols.symbols.get_mut(sym_id);
        sym_mut.kind = SymbolKind::StorageBlockMember {
            block,
            field_index: uf.storage_field_index,
        };
        sym_mut.ty = uf.node.storage_ty();
        if !uf.node.is_plain() {
            upgraded_members.insert(sym_id, uf.node.clone());
        }
    }

    let mut rewriter = AtomicRewriter {
        stage,
        upgraded_globals: &upgraded_globals,
        upgraded_members: &upgraded_members,
        temp_counter: 0,
        max_expr_depth,
        diags,
    };
    rewriter.rewrite_stage();
}

fn collect_stage_atomic_targets(
    stage: &TypedStage,
    split_atomic_vectors: bool,
    max_depth: usize,
    targets: &mut BTreeMap<SymbolId, BTreeSet<Vec<PathStep>>>,
    diags: &mut DiagnosticBag,
) {
    let mut ctx = DiscoverCtx {
        stage,
        split_atomic_vectors,
        max_depth,
        targets,
        diags,
    };
    let opts = VisitOpts {
        max_depth: Some(max_depth),
        ..VisitOpts::default()
    };
    if let Err(err) =
        visit_reachable_functions_with_opts(stage, ReachableRoots::FlaggedOnly, opts, &mut ctx)
    {
        err.report_for_stage(stage, Some("atomic target discovery"), None, ctx.diags);
    }
}

struct DiscoverCtx<'a> {
    stage: &'a TypedStage,
    split_atomic_vectors: bool,
    max_depth: usize,
    targets: &'a mut BTreeMap<SymbolId, BTreeSet<Vec<PathStep>>>,
    diags: &'a mut DiagnosticBag,
}

impl HirVisitor for DiscoverCtx<'_> {
    fn visit_expr(&mut self, stage: &TypedStage, id: HirExprId) -> VisitControl {
        let expr = stage.exprs.get(id);
        if let HirExprKind::Call {
            target: CallTarget::Builtin(builtin),
            args,
        } = &expr.kind
            && builtin.is_memory_atomic()
            && let Some(&mem_arg) = args.first()
        {
            self.record_atomic_target(mem_arg, expr.span);
        }
        VisitControl::Continue
    }
}

impl DiscoverCtx<'_> {
    fn record_atomic_target(&mut self, mem_arg: HirExprId, call_span: Span) {
        let stage = self.stage;
        let mut rev_steps = Vec::new();
        let mut cur = mem_arg;
        let mut steps = 0usize;
        let mut touches_vector = false;

        let root_sym = loop {
            if steps > self.max_depth {
                self.push_error(
                    DiagCode::TypeDepthExceeded,
                    call_span,
                    "atomic target nesting exceeds limit",
                );
                return;
            }
            steps += 1;
            let expr = stage.exprs.get(cur);
            match &expr.kind {
                HirExprKind::Symbol(sym_id) => break *sym_id,
                HirExprKind::Field { base, field_index } => {
                    rev_steps.push(PathStep::Field(*field_index));
                    cur = *base;
                }
                HirExprKind::Index { base, .. } => {
                    let base_ty = stage.exprs.get(*base).ty;
                    match stage.types.get(base_ty) {
                        Type::Array { .. } => rev_steps.push(PathStep::ArrayElem),
                        Type::Vector { scalar, .. } if scalar.is_integer() => {
                            if !touches_vector {
                                touches_vector = true;
                                rev_steps.push(PathStep::VecComponent);
                            }
                        }
                        _ => {
                            self.push_error(
                                DiagCode::UnsupportedFeature,
                                call_span,
                                "atomic target must be an integer scalar or integer vector component",
                            );
                            return;
                        }
                    }
                    cur = *base;
                }
                HirExprKind::Swizzle { base, len, .. } => {
                    // Collapse chained swizzles down to a single VecComponent step on the vector.
                    if *len == 0 {
                        self.push_error(
                            DiagCode::UnsupportedFeature,
                            call_span,
                            "invalid swizzle on atomic target",
                        );
                        return;
                    }
                    let base_ty = stage.exprs.get(*base).ty;
                    match stage.types.get(base_ty) {
                        Type::Vector { scalar, .. } if scalar.is_integer() => {
                            if !touches_vector {
                                touches_vector = true;
                                rev_steps.push(PathStep::VecComponent);
                            }
                        }
                        _ => {
                            self.push_error(
                                DiagCode::UnsupportedFeature,
                                call_span,
                                "atomic swizzle target must be an integer vector",
                            );
                            return;
                        }
                    }
                    cur = *base;
                }
                _ => {
                    self.push_error(
                        DiagCode::UnsupportedFeature,
                        call_span,
                        "atomic target must reference storage buffer or shared memory",
                    );
                    return;
                }
            }
        };

        let sym = stage.symbols.symbols.get(root_sym);
        // WARN(spec-reading): only 32-bit int/uint scalars or vector components in SSBO/shared memory may be atomic targets, GLSL 4.60 §8.11
        let canonical_root = match &sym.kind {
            SymbolKind::StorageBlock { .. } | SymbolKind::WorkgroupShared => root_sym,
            SymbolKind::StorageBlockMember { block, field_index } => {
                rev_steps.push(PathStep::Field(*field_index));
                *block
            }
            _ => {
                self.push_error(
                    DiagCode::UnsupportedFeature,
                    call_span,
                    "atomic target must live in a storage buffer or shared variable",
                );
                return;
            }
        };

        if touches_vector && !self.split_atomic_vectors {
            self.push_error(
                DiagCode::UnsupportedFeature,
                call_span,
                "atomic operation on integer vector component requires atomic vector splitting",
            );
            return;
        }

        let leaf_ty = stage.exprs.get(mem_arg).ty;
        match stage.types.get(leaf_ty) {
            Type::Scalar(s) | Type::Atomic(s) if s.is_integer() => {}
            _ => {
                self.push_error(
                    DiagCode::UnsupportedFeature,
                    call_span,
                    "atomic target leaf must be a 32-bit signed or unsigned integer",
                );
                return;
            }
        }

        rev_steps.reverse();
        self.targets
            .entry(canonical_root)
            .or_default()
            .insert(rev_steps);
    }

    fn push_error(&mut self, code: DiagCode, span: Span, msg: &str) {
        self.diags.stage_error(self.stage, code, Some(span), msg);
    }
}

struct UpgradeCtx<'a> {
    stage_kind: StageKind,
    source_map: &'a SourceMap,
    max_depth: usize,
    diags: &'a mut DiagnosticBag,
    type_depth_reported: bool,
}

impl UpgradeCtx<'_> {
    fn push_error(&mut self, code: DiagCode, span: Span, msg: &str) {
        self.diags.error(
            code,
            Some(self.stage_kind),
            Some(self.source_map),
            Some(span),
            msg,
        );
    }

    fn push_depth_error(&mut self, span: Span) {
        if self.type_depth_reported {
            return;
        }
        self.type_depth_reported = true;
        self.push_error(
            DiagCode::TypeDepthExceeded,
            span,
            "type nesting depth exceeded during atomic lowering",
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn build_upgrade_node(
    types: &mut TypeArena,
    ty: TypeId,
    paths: &[&[PathStep]],
    parent_array_stride: Option<u32>,
    is_storage: bool,
    is_block_root: bool,
    root_span: Span,
    depth: usize,
    ctx: &mut UpgradeCtx<'_>,
) -> UpgradeNode {
    if paths.is_empty() {
        return UpgradeNode::Plain(ty);
    }
    if depth > ctx.max_depth {
        ctx.push_depth_error(root_span);
        return UpgradeNode::Plain(ty);
    }

    let cloned = types.get(ty).clone();
    match cloned {
        Type::Scalar(scalar) if scalar.is_integer() => {
            if paths.iter().any(|p| p.is_empty()) {
                let storage_ty = types.intern(Type::Atomic(scalar));
                UpgradeNode::AtomicScalar {
                    logical_ty: ty,
                    storage_ty,
                }
            } else {
                UpgradeNode::Plain(ty)
            }
        }
        Type::Atomic(scalar) => {
            let logical_ty = types.scalar(scalar);
            UpgradeNode::AtomicScalar {
                logical_ty,
                storage_ty: ty,
            }
        }
        Type::Vector { scalar, size } if scalar.is_integer() => {
            if paths.iter().any(|p| matches!(p, [PathStep::VecComponent])) {
                // WARN(spec-reading): split atomic ivec/uvec to array<atomic<T>,N> padded to parent array stride/4, GLSL 4.60 §7.6.2.2
                let min_bytes = size.count().saturating_mul(4);
                let storage_len = match parent_array_stride {
                    Some(st) if st >= min_bytes && st % 4 == 0 => st / 4,
                    Some(_) => {
                        ctx.push_error(
                            DiagCode::InternalError,
                            root_span,
                            "incompatible array stride for split atomic vector",
                        );
                        return UpgradeNode::Plain(ty);
                    }
                    None => size.count(),
                };
                let scalar_ty = types.scalar(scalar);
                let atomic_ty = types.intern(Type::Atomic(scalar));
                let storage_ty = types.intern(Type::Array {
                    elem: atomic_ty,
                    size: ArraySize::Constant(storage_len),
                    stride: Some(4),
                });
                UpgradeNode::SplitVector {
                    scalar,
                    vec_size: size,
                    scalar_ty,
                    atomic_ty,
                    logical_ty: ty,
                    storage_ty,
                }
            } else {
                UpgradeNode::Plain(ty)
            }
        }
        Type::Array { elem, size, stride } => {
            let sub_paths: Vec<&[PathStep]> = paths
                .iter()
                .filter_map(|p| match p.split_first() {
                    Some((PathStep::ArrayElem, rest)) => Some(rest),
                    _ => None,
                })
                .collect();
            let elem_node = build_upgrade_node(
                types,
                elem,
                &sub_paths,
                stride,
                is_storage,
                false,
                root_span,
                depth + 1,
                ctx,
            );
            if elem_node.is_plain() {
                return UpgradeNode::Plain(ty);
            }
            let storage_ty = types.intern(Type::Array {
                elem: elem_node.storage_ty(),
                size,
                stride,
            });
            UpgradeNode::Array {
                elem: Box::new(elem_node),
                size,
                logical_ty: ty,
                storage_ty,
            }
        }
        Type::Struct(def) => {
            let mut field_nodes = Vec::with_capacity(def.fields.len());
            for (idx, field) in def.fields.iter().enumerate() {
                let target_idx = idx as u32;
                let sub_paths: Vec<&[PathStep]> = paths
                    .iter()
                    .filter_map(|p| match p.split_first() {
                        Some((PathStep::Field(fi), rest)) if *fi == target_idx => Some(rest),
                        _ => None,
                    })
                    .collect();
                let node = build_upgrade_node(
                    types,
                    field.ty,
                    &sub_paths,
                    None,
                    is_storage,
                    false,
                    root_span,
                    depth + 1,
                    ctx,
                );
                field_nodes.push(node);
            }

            if field_nodes.iter().all(UpgradeNode::is_plain) {
                return UpgradeNode::Plain(ty);
            }

            let mut new_fields: Vec<StructFieldTy> = Vec::with_capacity(def.fields.len());
            let mut upgrade_fields: Vec<UpgradeField> = Vec::with_capacity(def.fields.len());
            let mut prev_end: Option<u32> = Some(0);
            let mut max_align: u32 = 1;
            let mut pad_counter: u32 = 0;
            let mut ends_with_runtime_array = false;

            for (orig_field, field_node) in def.fields.into_iter().zip(field_nodes) {
                let new_ty = field_node.storage_ty();
                let (new_size, new_align) = match query_materialized_layout(
                    new_ty,
                    orig_field.matrix_stride,
                    orig_field.row_major,
                    types,
                    ctx.max_depth,
                ) {
                    Ok(layout) => (layout.size, layout.align),
                    Err(LayoutQueryError::DepthExceeded) => {
                        ctx.push_depth_error(root_span);
                        (None, 1)
                    }
                    Err(LayoutQueryError::NotLayoutable) => {
                        ctx.push_error(
                            DiagCode::InternalError,
                            root_span,
                            "non-layoutable field type in atomic-upgraded struct",
                        );
                        (None, 1)
                    }
                };
                let effective_align = new_align.max(1);
                max_align = max_align.max(effective_align);

                // WARN(spec-reading): insert 4-byte-multiple _atomic_pad fields when split vectors shrink struct member alignment, GLSL 4.60 §7.6.2.2
                if is_storage
                    && let (Some(target_off), Some(pe)) = (orig_field.offset, prev_end)
                    && let Some(natural_off) = pe.checked_next_multiple_of(effective_align)
                    && natural_off < target_off
                    && let Some(gap) = target_off.checked_sub(pe)
                    && gap > 0
                {
                    push_pad_field(
                        types,
                        &mut new_fields,
                        &mut pad_counter,
                        &mut max_align,
                        pe,
                        gap,
                        root_span,
                        "cannot align split atomic member in storage struct: non-4-byte padding gap",
                        ctx,
                    );
                }

                let storage_field_index = new_fields.len() as u32;
                let is_atomic = !field_node.is_plain();
                let field_offset = orig_field.offset;
                new_fields.push(StructFieldTy {
                    ty: new_ty,
                    is_atomic,
                    ..orig_field
                });
                upgrade_fields.push(UpgradeField {
                    storage_field_index,
                    node: field_node,
                });

                ends_with_runtime_array = new_size.is_none();
                prev_end = field_offset
                    .zip(new_size)
                    .and_then(|(off, sz)| off.checked_add(sz));
            }

            if is_storage
                && !ends_with_runtime_array
                && def.size > 0
                && let Some(pe) = prev_end
                && let Some(natural_size) = pe.checked_next_multiple_of(max_align)
                && natural_size < def.size
                && let Some(gap) = def.size.checked_sub(pe)
                && gap > 0
            {
                push_pad_field(
                    types,
                    &mut new_fields,
                    &mut pad_counter,
                    &mut max_align,
                    pe,
                    gap,
                    root_span,
                    "cannot pad split atomic storage struct: non-4-byte trailing gap",
                    ctx,
                );
            }

            let new_name = if is_block_root || def.is_interface_block {
                def.name
            } else {
                def.name.map(|n| format!("{n}_atomic"))
            };
            let new_def = StructDef {
                name: new_name,
                fields: new_fields,
                layout: def.layout,
                size: def.size,
                align: if is_storage { max_align } else { def.align },
                is_interface_block: def.is_interface_block,
            };
            let storage_ty = types.intern(Type::Struct(new_def));
            UpgradeNode::Struct {
                fields: upgrade_fields,
                logical_ty: ty,
                storage_ty,
            }
        }
        _ => UpgradeNode::Plain(ty),
    }
}

#[allow(clippy::too_many_arguments)]
fn push_pad_field(
    types: &mut TypeArena,
    new_fields: &mut Vec<StructFieldTy>,
    pad_counter: &mut u32,
    max_align: &mut u32,
    offset: u32,
    gap: u32,
    root_span: Span,
    err_msg: &str,
    ctx: &mut UpgradeCtx<'_>,
) {
    if gap.is_multiple_of(4) {
        let pad_ty = make_pad_type(types, gap);
        new_fields.push(make_pad_field(*pad_counter, pad_ty, offset));
        *pad_counter += 1;
        *max_align = (*max_align).max(4);
    } else {
        ctx.push_error(DiagCode::InternalError, root_span, err_msg);
    }
}

fn make_pad_type(types: &mut TypeArena, bytes: u32) -> TypeId {
    let u32_ty = types.scalar(ScalarTy::U32);
    let count = bytes / 4;
    if count <= 1 {
        u32_ty
    } else {
        types.intern(Type::Array {
            elem: u32_ty,
            size: ArraySize::Constant(count),
            stride: Some(4),
        })
    }
}

fn make_pad_field(index: u32, ty: TypeId, offset: u32) -> StructFieldTy {
    StructFieldTy {
        offset: Some(offset),
        ..StructFieldTy::plain(format!("_atomic_pad_{index}"), ty)
    }
}

#[derive(Clone, Copy, Debug)]
enum VecIndex {
    Const(u8),
    Dynamic(HirExprId),
    MappedSwizzle {
        index: HirExprId,
        indices: [u8; 4],
        len: u8,
    },
}

enum ClassifyOutcome {
    NotUpgraded,
    Place(ClassifiedPlace),
    DepthExceeded(Span),
    Error(Span, DiagCode, &'static str),
}

#[derive(Clone, Debug)]
enum PlaceStep {
    Field {
        storage_field_index: u32,
        storage_ty: TypeId,
        span: Span,
    },
    ArrayIndex {
        index: HirExprId,
        storage_ty: TypeId,
        span: Span,
    },
    VecElem {
        index: VecIndex,
        scalar: ScalarTy,
        span: Span,
    },
    VecSwizzle {
        indices: [u8; 4],
        len: u8,
        scalar: ScalarTy,
        span: Span,
    },
}

#[derive(Clone, Copy, Debug)]
struct TailSwizzle {
    indices: [u8; 4],
    len: u8,
    scalar: ScalarTy,
    scalar_ty: TypeId,
    atomic_ty: TypeId,
    span: Span,
}

#[derive(Clone, Debug)]
struct ClassifiedPlace {
    root_sym: SymbolId,
    root_span: Span,
    root_storage_ty: TypeId,
    steps: Vec<PlaceStep>,
    leaf_node: UpgradeNode,
    /// Trailing multi-component swizzle on a SplitVector, if any.
    tail_swizzle: Option<TailSwizzle>,
}

enum WriteSink<'a> {
    Stmts(&'a mut Vec<HirStmtId>),
    Exprs(&'a mut Vec<HirExprId>),
}

impl WriteSink<'_> {
    fn inline_array_limit(&self) -> u32 {
        match self {
            Self::Stmts(_) => MAX_INLINE_ARRAY_COPY,
            Self::Exprs(_) => MAX_EXPR_ARRAY_COPY,
        }
    }

    fn push_assign(&mut self, stage: &mut TypedStage, assign: HirExprId, span: Span) {
        match self {
            Self::Stmts(out) => {
                out.push(HirBuilder::new(stage).stmt(HirStmtKind::Expr(assign), span));
            }
            Self::Exprs(seq) => seq.push(assign),
        }
    }
}

struct AtomicRewriter<'a> {
    stage: &'a mut TypedStage,
    upgraded_globals: &'a BTreeMap<SymbolId, UpgradeNode>,
    upgraded_members: &'a BTreeMap<SymbolId, UpgradeNode>,
    temp_counter: u32,
    max_expr_depth: usize,
    diags: &'a mut DiagnosticBag,
}

impl AtomicRewriter<'_> {
    fn push_error(&mut self, code: DiagCode, span: Span, msg: &str) {
        self.diags.stage_error(self.stage, code, Some(span), msg);
    }

    fn push_depth_error(&mut self, span: Span, pass: &str) {
        HirWalkError::DepthExceeded { span }.report_for_stage(
            self.stage,
            Some(pass),
            None,
            self.diags,
        );
    }

    fn vec_size_checked(&mut self, len: u8, span: Span) -> VecSize {
        if let Some(vs) = VecSize::from_count(u32::from(len)) {
            vs
        } else {
            self.push_error(
                DiagCode::InternalError,
                span,
                "invalid multi-component swizzle length during atomic lowering",
            );
            VecSize::Two
        }
    }

    fn storage_elem_ty(node: &UpgradeNode) -> TypeId {
        match node {
            UpgradeNode::Plain(t) | UpgradeNode::AtomicScalar { logical_ty: t, .. } => *t,
            other => other.storage_ty(),
        }
    }

    fn rewrite_stage(&mut self) {
        let func_ids =
            match resolve_reachable_func_ids(self.stage, ReachableRoots::FlaggedOnly, true) {
                Ok(ids) => ids,
                Err(err) => {
                    err.report_for_stage(self.stage, Some("atomic lowering"), None, self.diags);
                    return;
                }
            };
        for func_id in func_ids {
            let body = self.stage.functions.get(func_id).body.clone();
            let new_body = self.rewrite_stmt_list(&body, 0);
            self.stage.functions.get_mut(func_id).body = new_body;
        }

        let global_inits = self.stage.global_inits.clone();
        if !global_inits.is_empty() {
            let mut hoisted = Vec::new();
            let mut new_inits = Vec::with_capacity(global_inits.len());
            for (sym, expr_id) in global_inits {
                let new_expr = self.rewrite_rvalue(expr_id, &mut hoisted, 0);
                new_inits.push((sym, new_expr));
            }
            self.stage.global_inits = new_inits;
            if !hoisted.is_empty() {
                if let Some(entry_id) = self.stage.entry {
                    let existing = self.stage.functions.get(entry_id).body.clone();
                    hoisted.extend(existing);
                    self.stage.functions.get_mut(entry_id).body = hoisted;
                } else {
                    let span = self.stage.stmts.get(hoisted[0]).span;
                    self.push_error(
                        DiagCode::InternalError,
                        span,
                        "atomic lowering in global initializer requires an entry point",
                    );
                }
            }
        }
    }

    fn temp_local(&mut self, ty: TypeId, span: Span) -> SymbolId {
        // WARN(spec-reading): synthetic _atomic_tmp_N locals use saturating u32 counter and rely on SymbolId identity, no rule found
        HirBuilder::new(self.stage).temp_local("_atomic_tmp_", &mut self.temp_counter, ty, span)
    }

    fn int_one_expr(&mut self, scalar: ScalarTy, span: Span) -> HirExprId {
        let mut b = HirBuilder::new(self.stage);
        match scalar {
            ScalarTy::U32 => b.const_u32(1, span),
            _ => b.const_i32(1, span),
        }
    }

    fn classify_place_checked(&mut self, expr_id: HirExprId) -> Option<ClassifiedPlace> {
        match self.classify_place(expr_id, 0) {
            ClassifyOutcome::NotUpgraded => None,
            ClassifyOutcome::Place(place) => Some(place),
            ClassifyOutcome::DepthExceeded(span) => {
                self.push_depth_error(span, "atomic lowering");
                None
            }
            ClassifyOutcome::Error(span, code, msg) => {
                self.push_error(code, span, msg);
                None
            }
        }
    }

    fn classify_place(&self, expr_id: HirExprId, depth: usize) -> ClassifyOutcome {
        let expr = self.stage.exprs.get(expr_id);
        if depth > self.max_expr_depth {
            return ClassifyOutcome::DepthExceeded(expr.span);
        }
        match &expr.kind {
            HirExprKind::Symbol(sym_id) => {
                if let Some(node) = self
                    .upgraded_globals
                    .get(sym_id)
                    .or_else(|| self.upgraded_members.get(sym_id))
                {
                    return ClassifyOutcome::Place(ClassifiedPlace {
                        root_sym: *sym_id,
                        root_span: expr.span,
                        root_storage_ty: node.storage_ty(),
                        steps: Vec::new(),
                        leaf_node: node.clone(),
                        tail_swizzle: None,
                    });
                }
                ClassifyOutcome::NotUpgraded
            }
            HirExprKind::Field { base, field_index } => {
                let mut place = match self.classify_place(*base, depth + 1) {
                    ClassifyOutcome::Place(p) => p,
                    other => return other,
                };
                if place.tail_swizzle.is_some() {
                    return ClassifyOutcome::Error(
                        expr.span,
                        DiagCode::InternalError,
                        "unexpected field access on swizzle of atomic-upgraded vector",
                    );
                }
                match &place.leaf_node {
                    UpgradeNode::Struct { fields, .. } => {
                        let Some(uf) = fields.get(*field_index as usize) else {
                            return ClassifyOutcome::Error(
                                expr.span,
                                DiagCode::InternalError,
                                "out-of-range field index on atomic-upgraded struct",
                            );
                        };
                        let next_node = uf.node.clone();
                        let storage_ty = next_node.storage_ty();
                        place.steps.push(PlaceStep::Field {
                            storage_field_index: uf.storage_field_index,
                            storage_ty,
                            span: expr.span,
                        });
                        place.leaf_node = next_node;
                        ClassifyOutcome::Place(place)
                    }
                    UpgradeNode::Plain(_) => {
                        place.steps.push(PlaceStep::Field {
                            storage_field_index: *field_index,
                            storage_ty: expr.ty,
                            span: expr.span,
                        });
                        place.leaf_node = UpgradeNode::Plain(expr.ty);
                        ClassifyOutcome::Place(place)
                    }
                    _ => ClassifyOutcome::Error(
                        expr.span,
                        DiagCode::InternalError,
                        "unexpected field access on non-struct atomic-upgraded place",
                    ),
                }
            }
            HirExprKind::Index { base, index } => {
                let mut place = match self.classify_place(*base, depth + 1) {
                    ClassifyOutcome::Place(p) => p,
                    other => return other,
                };
                if let Some(sw) = place.tail_swizzle {
                    if let HirExprKind::Const(cv) = &self.stage.exprs.get(*index).kind {
                        if let Some(k) = cv.as_u32()
                            && (k as u8) < sw.len
                        {
                            let comp = sw.indices[k as usize];
                            place.tail_swizzle = None;
                            place.steps.push(PlaceStep::VecElem {
                                index: VecIndex::Const(comp),
                                scalar: sw.scalar,
                                span: expr.span,
                            });
                            place.leaf_node = UpgradeNode::AtomicScalar {
                                logical_ty: sw.scalar_ty,
                                storage_ty: sw.atomic_ty,
                            };
                            return ClassifyOutcome::Place(place);
                        }
                        return ClassifyOutcome::Error(
                            expr.span,
                            DiagCode::InvalidSwizzle,
                            "constant index out of range for swizzle on atomic-upgraded vector",
                        );
                    }
                    place.tail_swizzle = None;
                    place.steps.push(PlaceStep::VecElem {
                        index: VecIndex::MappedSwizzle {
                            index: *index,
                            indices: sw.indices,
                            len: sw.len,
                        },
                        scalar: sw.scalar,
                        span: expr.span,
                    });
                    place.leaf_node = UpgradeNode::AtomicScalar {
                        logical_ty: sw.scalar_ty,
                        storage_ty: sw.atomic_ty,
                    };
                    return ClassifyOutcome::Place(place);
                }
                match &place.leaf_node {
                    UpgradeNode::Array { elem, .. } => {
                        let next_node = (**elem).clone();
                        let storage_ty = next_node.storage_ty();
                        place.steps.push(PlaceStep::ArrayIndex {
                            index: *index,
                            storage_ty,
                            span: expr.span,
                        });
                        place.leaf_node = next_node;
                        ClassifyOutcome::Place(place)
                    }
                    UpgradeNode::SplitVector {
                        scalar,
                        scalar_ty,
                        atomic_ty,
                        ..
                    } => {
                        let scalar = *scalar;
                        let scalar_ty = *scalar_ty;
                        let atomic_ty = *atomic_ty;
                        place.steps.push(PlaceStep::VecElem {
                            index: VecIndex::Dynamic(*index),
                            scalar,
                            span: expr.span,
                        });
                        place.leaf_node = UpgradeNode::AtomicScalar {
                            logical_ty: scalar_ty,
                            storage_ty: atomic_ty,
                        };
                        ClassifyOutcome::Place(place)
                    }
                    UpgradeNode::Plain(_) => {
                        place.steps.push(PlaceStep::ArrayIndex {
                            index: *index,
                            storage_ty: expr.ty,
                            span: expr.span,
                        });
                        place.leaf_node = UpgradeNode::Plain(expr.ty);
                        ClassifyOutcome::Place(place)
                    }
                    _ => ClassifyOutcome::Error(
                        expr.span,
                        DiagCode::InternalError,
                        "unexpected index on non-indexable atomic-upgraded place",
                    ),
                }
            }
            HirExprKind::Swizzle { base, indices, len } => {
                let mut place = match self.classify_place(*base, depth + 1) {
                    ClassifyOutcome::Place(p) => p,
                    other => return other,
                };
                if let Some(prev) = place.tail_swizzle {
                    let mut composed = [0u8; 4];
                    let n = (*len as usize).min(4);
                    for i in 0..n {
                        let c = indices[i];
                        if c >= prev.len {
                            return ClassifyOutcome::Error(
                                expr.span,
                                DiagCode::InvalidSwizzle,
                                "swizzle component out of range on atomic-upgraded vector",
                            );
                        }
                        composed[i] = prev.indices[c as usize];
                    }
                    if *len == 1 {
                        place.tail_swizzle = None;
                        place.steps.push(PlaceStep::VecElem {
                            index: VecIndex::Const(composed[0]),
                            scalar: prev.scalar,
                            span: expr.span,
                        });
                        place.leaf_node = UpgradeNode::AtomicScalar {
                            logical_ty: prev.scalar_ty,
                            storage_ty: prev.atomic_ty,
                        };
                    } else {
                        place.tail_swizzle = Some(TailSwizzle {
                            indices: composed,
                            len: *len,
                            scalar: prev.scalar,
                            scalar_ty: prev.scalar_ty,
                            atomic_ty: prev.atomic_ty,
                            span: expr.span,
                        });
                    }
                    return ClassifyOutcome::Place(place);
                }
                match &place.leaf_node {
                    UpgradeNode::SplitVector {
                        scalar,
                        scalar_ty,
                        atomic_ty,
                        ..
                    } => {
                        let scalar = *scalar;
                        let scalar_ty = *scalar_ty;
                        let atomic_ty = *atomic_ty;
                        if *len == 1 {
                            place.steps.push(PlaceStep::VecElem {
                                index: VecIndex::Const(indices[0]),
                                scalar,
                                span: expr.span,
                            });
                            place.leaf_node = UpgradeNode::AtomicScalar {
                                logical_ty: scalar_ty,
                                storage_ty: atomic_ty,
                            };
                        } else {
                            place.tail_swizzle = Some(TailSwizzle {
                                indices: *indices,
                                len: *len,
                                scalar,
                                scalar_ty,
                                atomic_ty,
                                span: expr.span,
                            });
                        }
                        ClassifyOutcome::Place(place)
                    }
                    UpgradeNode::Plain(_) => {
                        let scalar = match self.stage.types.get(expr.ty) {
                            Type::Scalar(s) | Type::Vector { scalar: s, .. } => *s,
                            _ => {
                                return ClassifyOutcome::Error(
                                    expr.span,
                                    DiagCode::InternalError,
                                    "unexpected non-vector swizzle type during atomic lowering",
                                );
                            }
                        };
                        place.steps.push(PlaceStep::VecSwizzle {
                            indices: *indices,
                            len: *len,
                            scalar,
                            span: expr.span,
                        });
                        place.leaf_node = UpgradeNode::Plain(expr.ty);
                        ClassifyOutcome::Place(place)
                    }
                    _ => ClassifyOutcome::Error(
                        expr.span,
                        DiagCode::InternalError,
                        "unexpected swizzle on non-vector atomic-upgraded place",
                    ),
                }
            }
            _ => ClassifyOutcome::NotUpgraded,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_mapped_swizzle_index(
        &mut self,
        orig_idx: HirExprId,
        indices: [u8; 4],
        len: u8,
        capture_indices: bool,
        hoisted_locals: &mut Vec<HirStmtId>,
        seq_prefix: &mut Vec<HirExprId>,
        span: Span,
        depth: usize,
    ) -> HirExprId {
        let count = len as usize;
        if !(2..=4).contains(&count) {
            self.push_error(
                DiagCode::InternalError,
                span,
                "invalid swizzle length for dynamic index on atomic-upgraded vector",
            );
            return HirBuilder::new(self.stage).const_u32(0, span);
        }

        let start = indices[0];
        let contiguous = (0..count).all(|k| indices[k] == start.saturating_add(k as u8));
        // Non-contiguous swizzles compare the index multiple times, so capture non-trivial exprs once.
        let idx = self.rewrite_index_expr(
            orig_idx,
            capture_indices || !contiguous,
            hoisted_locals,
            seq_prefix,
            depth,
        );
        let idx_ty = self.stage.exprs.get(idx).ty;
        let idx_scalar = match self.stage.types.get(idx_ty) {
            Type::Scalar(s @ (ScalarTy::I32 | ScalarTy::U32)) => *s,
            _ => {
                self.push_error(
                    DiagCode::TypeMismatch,
                    span,
                    "dynamic index into swizzle of atomic-upgraded vector must be an integer",
                );
                return HirBuilder::new(self.stage).const_u32(0, span);
            }
        };

        let mut b = HirBuilder::new(self.stage);
        if contiguous {
            if start == 0 {
                return idx;
            }
            let offset_expr = match idx_scalar {
                ScalarTy::I32 => b.const_i32(i32::from(start), span),
                _ => b.const_u32(u32::from(start), span),
            };
            return b.bin(BinaryOp::Add, idx, offset_expr, idx_ty, span);
        }

        let u32_ty = b.stage.types.scalar(ScalarTy::U32);
        let bool_ty = b.stage.types.scalar(ScalarTy::Bool);
        // WARN(spec-reading): out-of-range dynamic index into non-contiguous split-vector swizzle falls through to last swizzle lane, GLSL 4.60 §5.5
        let mut acc = b.const_u32(u32::from(indices[count - 1]), span);
        for k in (0..count - 1).rev() {
            let k_expr = match idx_scalar {
                ScalarTy::I32 => b.const_i32(k as i32, span),
                _ => b.const_u32(k as u32, span),
            };
            let cmp = b.bin(BinaryOp::Eq, idx, k_expr, bool_ty, span);
            let then_val = b.const_u32(u32::from(indices[k]), span);
            acc = b.expr(
                HirExprKind::Ternary {
                    cond: cmp,
                    then_expr: then_val,
                    else_expr: acc,
                },
                u32_ty,
                span,
            );
        }
        acc
    }

    // Rebuilds pointer steps before any tail_swizzle, optionally caching non-trivial dynamic indices.
    fn rebuild_place_ptr(
        &mut self,
        place: &ClassifiedPlace,
        capture_indices: bool,
        hoisted_locals: &mut Vec<HirStmtId>,
        seq_prefix: &mut Vec<HirExprId>,
        depth: usize,
    ) -> HirExprId {
        let root_ty = if place.steps.is_empty() {
            Self::storage_elem_ty(&place.leaf_node)
        } else {
            place.root_storage_ty
        };
        let mut cur = HirBuilder::new(self.stage).expr(
            HirExprKind::Symbol(place.root_sym),
            root_ty,
            place.root_span,
        );
        let last_idx = place.steps.len().saturating_sub(1);

        for (step_idx, step) in place.steps.iter().enumerate() {
            let is_last = step_idx == last_idx;
            let step_ty = |storage_ty: TypeId| {
                if is_last {
                    match &place.leaf_node {
                        UpgradeNode::AtomicScalar { logical_ty, .. }
                        | UpgradeNode::Plain(logical_ty) => *logical_ty,
                        _ => storage_ty,
                    }
                } else {
                    storage_ty
                }
            };
            match step {
                PlaceStep::Field {
                    storage_field_index,
                    storage_ty,
                    span,
                } => {
                    let ty = step_ty(*storage_ty);
                    cur = HirBuilder::new(self.stage).field(cur, *storage_field_index, ty, *span);
                }
                PlaceStep::ArrayIndex {
                    index,
                    storage_ty,
                    span,
                } => {
                    let idx_expr = self.rewrite_index_expr(
                        *index,
                        capture_indices,
                        hoisted_locals,
                        seq_prefix,
                        depth,
                    );
                    let ty = step_ty(*storage_ty);
                    cur = HirBuilder::new(self.stage).index(cur, idx_expr, ty, *span);
                }
                PlaceStep::VecElem {
                    index,
                    scalar,
                    span,
                } => {
                    let idx_expr = match *index {
                        VecIndex::Const(c) => {
                            HirBuilder::new(self.stage).const_u32(u32::from(c), *span)
                        }
                        VecIndex::Dynamic(orig_idx) => self.rewrite_index_expr(
                            orig_idx,
                            capture_indices,
                            hoisted_locals,
                            seq_prefix,
                            depth,
                        ),
                        VecIndex::MappedSwizzle {
                            index: orig_idx,
                            indices,
                            len,
                        } => self.build_mapped_swizzle_index(
                            orig_idx,
                            indices,
                            len,
                            capture_indices,
                            hoisted_locals,
                            seq_prefix,
                            *span,
                            depth,
                        ),
                    };
                    let scalar_ty = self.stage.types.scalar(*scalar);
                    cur = HirBuilder::new(self.stage).index(cur, idx_expr, scalar_ty, *span);
                }
                PlaceStep::VecSwizzle {
                    indices,
                    len,
                    scalar,
                    span,
                } => {
                    let ty = if *len == 1 {
                        self.stage.types.scalar(*scalar)
                    } else {
                        let vs = self.vec_size_checked(*len, *span);
                        self.stage.types.vec(*scalar, vs)
                    };
                    cur = HirBuilder::new(self.stage).expr(
                        HirExprKind::Swizzle {
                            base: cur,
                            indices: *indices,
                            len: *len,
                        },
                        ty,
                        *span,
                    );
                }
            }
        }
        cur
    }

    fn rewrite_index_expr(
        &mut self,
        index: HirExprId,
        capture: bool,
        hoisted_locals: &mut Vec<HirStmtId>,
        seq_prefix: &mut Vec<HirExprId>,
        depth: usize,
    ) -> HirExprId {
        let rewritten = self.rewrite_rvalue(index, hoisted_locals, depth + 1);
        if !capture || is_trivially_pure_expr(self.stage, rewritten, Some(16)).unwrap_or(false) {
            return rewritten;
        }
        let idx_ty = self.stage.exprs.get(rewritten).ty;
        let span = self.stage.exprs.get(rewritten).span;
        let tmp = self.temp_local(idx_ty, span);
        let mut b = HirBuilder::new(self.stage);
        hoisted_locals.push(b.local_decl(tmp, None, span));
        let tmp_lhs = b.sym(tmp, span);
        let assign = b.expr(
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: tmp_lhs,
                rhs: rewritten,
            },
            idx_ty,
            span,
        );
        seq_prefix.push(assign);
        b.sym(tmp, span)
    }

    fn needs_expansion_for_place(place: &ClassifiedPlace) -> bool {
        place.tail_swizzle.is_some()
            || matches!(
                place.leaf_node,
                UpgradeNode::SplitVector { .. }
                    | UpgradeNode::Array { .. }
                    | UpgradeNode::Struct { .. }
            )
    }

    fn place_value_ty(&mut self, place: &ClassifiedPlace) -> TypeId {
        if let Some(sw) = place.tail_swizzle {
            let vs = self.vec_size_checked(sw.len, sw.span);
            self.stage.types.vec(sw.scalar, vs)
        } else {
            place.leaf_node.logical_ty()
        }
    }

    fn emit_read_place(
        &mut self,
        base_ptr: HirExprId,
        place: &ClassifiedPlace,
        span: Span,
        depth: usize,
    ) -> HirExprId {
        if let Some(sw) = place.tail_swizzle {
            let vs = self.vec_size_checked(sw.len, sw.span);
            let vec_ty = self.stage.types.vec(sw.scalar, vs);
            let mut b = HirBuilder::new(self.stage);
            let mut comps = Vec::with_capacity(sw.len as usize);
            for i in 0..(sw.len as usize).min(4) {
                let idx = b.const_u32(u32::from(sw.indices[i]), sw.span);
                comps.push(b.index(base_ptr, idx, sw.scalar_ty, sw.span));
            }
            return b.compose(vec_ty, comps, sw.span);
        }
        self.emit_read_node(base_ptr, &place.leaf_node, span, depth)
    }

    fn emit_read_node(
        &mut self,
        base_ptr: HirExprId,
        node: &UpgradeNode,
        span: Span,
        depth: usize,
    ) -> HirExprId {
        if depth > self.max_expr_depth {
            self.push_depth_error(span, "atomic read lowering");
            return base_ptr;
        }
        match node {
            UpgradeNode::Plain(_) | UpgradeNode::AtomicScalar { .. } => base_ptr,
            UpgradeNode::SplitVector {
                scalar,
                vec_size,
                logical_ty,
                ..
            } => {
                let mut b = HirBuilder::new(self.stage);
                let scalar_ty = b.stage.types.scalar(*scalar);
                let count = vec_size.count();
                let mut comps = Vec::with_capacity(count as usize);
                for c in 0..count {
                    let idx = b.const_u32(c, span);
                    comps.push(b.index(base_ptr, idx, scalar_ty, span));
                }
                b.compose(*logical_ty, comps, span)
            }
            UpgradeNode::Struct {
                fields, logical_ty, ..
            } => {
                let mut comps = Vec::with_capacity(fields.len());
                for uf in fields {
                    let field_ty = Self::storage_elem_ty(&uf.node);
                    let field_ptr = HirBuilder::new(self.stage).field(
                        base_ptr,
                        uf.storage_field_index,
                        field_ty,
                        span,
                    );
                    comps.push(self.emit_read_node(field_ptr, &uf.node, span, depth + 1));
                }
                HirBuilder::new(self.stage).compose(*logical_ty, comps, span)
            }
            UpgradeNode::Array {
                elem,
                size,
                logical_ty,
                ..
            } => match *size {
                ArraySize::Constant(n) if n <= MAX_EXPR_ARRAY_COPY => {
                    let elem_ptr_ty = Self::storage_elem_ty(elem);
                    let mut comps = Vec::with_capacity(n as usize);
                    for k in 0..n {
                        let elem_ptr = {
                            let mut b = HirBuilder::new(self.stage);
                            let idx = b.const_u32(k, span);
                            b.index(base_ptr, idx, elem_ptr_ty, span)
                        };
                        comps.push(self.emit_read_node(elem_ptr, elem, span, depth + 1));
                    }
                    HirBuilder::new(self.stage).compose(*logical_ty, comps, span)
                }
                ArraySize::Constant(_) => {
                    self.push_error(
                        DiagCode::UnsupportedFeature,
                        span,
                        "whole-array atomic read in expression exceeds inline expansion limit",
                    );
                    HirBuilder::new(self.stage).zero_value(*logical_ty, span)
                }
                ArraySize::Runtime => {
                    self.push_error(
                        DiagCode::UnsupportedFeature,
                        span,
                        "cannot load a whole runtime-sized array containing atomics",
                    );
                    HirBuilder::new(self.stage).zero_value(*logical_ty, span)
                }
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_read_large_array_into_local(
        &mut self,
        dst_sym: SymbolId,
        src_ptr: HirExprId,
        elem: &UpgradeNode,
        count: u32,
        logical_ty: TypeId,
        span: Span,
        out: &mut Vec<HirStmtId>,
        depth: usize,
    ) {
        let u32_ty = self.stage.types.scalar(ScalarTy::U32);
        let loop_idx = self.temp_local(u32_ty, span);
        let src_elem_ty = Self::storage_elem_ty(elem);
        let src_elem_ptr = {
            let mut b = HirBuilder::new(self.stage);
            let src_idx = b.sym(loop_idx, span);
            b.index(src_ptr, src_idx, src_elem_ty, span)
        };
        let read_val = self.emit_read_node(src_elem_ptr, elem, span, depth + 1);

        let mut b = HirBuilder::new(self.stage);
        let dst_base = b.expr(HirExprKind::Symbol(dst_sym), logical_ty, span);
        let dst_idx = b.sym(loop_idx, span);
        let dst_elem = b.index(dst_base, dst_idx, elem.logical_ty(), span);
        let body_stmt = b.assign_stmt(dst_elem, read_val, span);
        let loop_stmt = b.for_u32_range_with_idx(loop_idx, count, vec![body_stmt], span);
        out.push(loop_stmt);
    }

    fn emit_write_place(
        &mut self,
        base_ptr: HirExprId,
        place: &ClassifiedPlace,
        val_sym: SymbolId,
        span: Span,
        sink: &mut WriteSink<'_>,
        depth: usize,
    ) {
        if let Some(sw) = place.tail_swizzle {
            let vs = self.vec_size_checked(sw.len, sw.span);
            let vec_ty = self.stage.types.vec(sw.scalar, vs);
            for k in 0..(sw.len as usize).min(4) {
                let assign = {
                    let mut b = HirBuilder::new(self.stage);
                    let dst_idx = b.const_u32(u32::from(sw.indices[k]), sw.span);
                    let dst = b.index(base_ptr, dst_idx, sw.scalar_ty, sw.span);
                    let src_vec = b.expr(HirExprKind::Symbol(val_sym), vec_ty, sw.span);
                    let src_comp = b.swizzle_scalar(src_vec, k as u8, sw.scalar_ty, sw.span);
                    b.expr(
                        HirExprKind::Assign {
                            op: AssignOp::Assign,
                            lhs: dst,
                            rhs: src_comp,
                        },
                        sw.scalar_ty,
                        sw.span,
                    )
                };
                sink.push_assign(self.stage, assign, sw.span);
            }
            return;
        }
        let val_ty = place.leaf_node.logical_ty();
        let val_expr = HirBuilder::new(self.stage).expr(HirExprKind::Symbol(val_sym), val_ty, span);
        self.emit_write_node(base_ptr, &place.leaf_node, val_expr, span, sink, depth);
    }

    fn emit_write_node(
        &mut self,
        base_ptr: HirExprId,
        node: &UpgradeNode,
        val_expr: HirExprId,
        span: Span,
        sink: &mut WriteSink<'_>,
        depth: usize,
    ) {
        if depth > self.max_expr_depth {
            self.push_depth_error(span, "atomic write lowering");
            return;
        }
        match node {
            UpgradeNode::Plain(ty) | UpgradeNode::AtomicScalar { logical_ty: ty, .. } => {
                let assign = HirBuilder::new(self.stage).expr(
                    HirExprKind::Assign {
                        op: AssignOp::Assign,
                        lhs: base_ptr,
                        rhs: val_expr,
                    },
                    *ty,
                    span,
                );
                sink.push_assign(self.stage, assign, span);
            }
            UpgradeNode::SplitVector {
                scalar, vec_size, ..
            } => {
                let scalar_ty = self.stage.types.scalar(*scalar);
                for c in 0..vec_size.count() {
                    let assign = {
                        let mut b = HirBuilder::new(self.stage);
                        let dst_idx = b.const_u32(c, span);
                        let dst = b.index(base_ptr, dst_idx, scalar_ty, span);
                        let src_comp = b.swizzle_scalar(val_expr, c as u8, scalar_ty, span);
                        b.expr(
                            HirExprKind::Assign {
                                op: AssignOp::Assign,
                                lhs: dst,
                                rhs: src_comp,
                            },
                            scalar_ty,
                            span,
                        )
                    };
                    sink.push_assign(self.stage, assign, span);
                }
            }
            UpgradeNode::Struct { fields, .. } => {
                for (logical_idx, uf) in fields.iter().enumerate() {
                    let dst_field_ty = Self::storage_elem_ty(&uf.node);
                    let (dst_field, src_field) = {
                        let mut b = HirBuilder::new(self.stage);
                        let dst_field =
                            b.field(base_ptr, uf.storage_field_index, dst_field_ty, span);
                        let src_field =
                            b.field(val_expr, logical_idx as u32, uf.node.logical_ty(), span);
                        (dst_field, src_field)
                    };
                    self.emit_write_node(dst_field, &uf.node, src_field, span, sink, depth + 1);
                }
            }
            // WARN(spec-reading): unroll atomic array writes up to 64 (stmts) or 256 (exprs), loop above 64 in stmts, reject runtime arrays, GLSL 4.60 §4.1.9
            UpgradeNode::Array { elem, size, .. } => match *size {
                ArraySize::Constant(n) if n <= sink.inline_array_limit() => {
                    let dst_elem_ty = Self::storage_elem_ty(elem);
                    for k in 0..n {
                        let (dst_elem, src_elem) = {
                            let mut b = HirBuilder::new(self.stage);
                            let dst_idx = b.const_u32(k, span);
                            let dst_elem = b.index(base_ptr, dst_idx, dst_elem_ty, span);
                            let src_idx = b.const_u32(k, span);
                            let src_elem = b.index(val_expr, src_idx, elem.logical_ty(), span);
                            (dst_elem, src_elem)
                        };
                        self.emit_write_node(dst_elem, elem, src_elem, span, sink, depth + 1);
                    }
                }
                ArraySize::Constant(n) => match sink {
                    WriteSink::Stmts(out) => {
                        let u32_ty = self.stage.types.scalar(ScalarTy::U32);
                        let loop_idx = self.temp_local(u32_ty, span);
                        let dst_elem_ty = Self::storage_elem_ty(elem);
                        let (dst_elem, src_elem) = {
                            let mut b = HirBuilder::new(self.stage);
                            let dst_idx = b.sym(loop_idx, span);
                            let dst_elem = b.index(base_ptr, dst_idx, dst_elem_ty, span);
                            let src_idx = b.sym(loop_idx, span);
                            let src_elem = b.index(val_expr, src_idx, elem.logical_ty(), span);
                            (dst_elem, src_elem)
                        };
                        let mut body = Vec::new();
                        self.emit_write_node(
                            dst_elem,
                            elem,
                            src_elem,
                            span,
                            &mut WriteSink::Stmts(&mut body),
                            depth + 1,
                        );
                        let loop_stmt = HirBuilder::new(self.stage)
                            .for_u32_range_with_idx(loop_idx, n, body, span);
                        out.push(loop_stmt);
                    }
                    WriteSink::Exprs(_) => {
                        self.push_error(
                            DiagCode::UnsupportedFeature,
                            span,
                            "whole-array atomic write in expression exceeds inline expansion limit",
                        );
                    }
                },
                ArraySize::Runtime => {
                    self.push_error(
                        DiagCode::UnsupportedFeature,
                        span,
                        "cannot assign to a whole runtime-sized array containing atomics",
                    );
                }
            },
        }
    }

    fn compute_assigned_value(
        &mut self,
        op: AssignOp,
        base_ptr: HirExprId,
        place: &ClassifiedPlace,
        rhs: HirExprId,
        span: Span,
        depth: usize,
    ) -> HirExprId {
        let Some(bin_op) = op.to_binary_op() else {
            return rhs;
        };
        let lhs_read = self.emit_read_place(base_ptr, place, span, depth);
        let lhs_ty = self.stage.exprs.get(lhs_read).ty;
        let rhs_ty = self.stage.exprs.get(rhs).ty;
        let splat = match (self.stage.types.get(lhs_ty), self.stage.types.get(rhs_ty)) {
            (Type::Vector { size, .. }, Type::Scalar(rhs_scalar)) => Some((*rhs_scalar, *size)),
            _ => None,
        };
        let mut b = HirBuilder::new(self.stage);
        let coerced_rhs = if let Some((rhs_scalar, size)) = splat {
            let target_rhs_ty = b.stage.types.vec(rhs_scalar, size);
            b.coerce(rhs, Coercion::ScalarSplat(size), target_rhs_ty, span)
        } else {
            rhs
        };
        b.bin(bin_op, lhs_read, coerced_rhs, lhs_ty, span)
    }

    fn rewrite_stmt_list(&mut self, stmts: &[HirStmtId], depth: usize) -> Vec<HirStmtId> {
        if depth > self.max_expr_depth {
            let span = stmts
                .first()
                .map_or(Span::SYNTHETIC, |&id| self.stage.stmts.get(id).span);
            self.push_depth_error(span, "atomic lowering");
            return stmts.to_vec();
        }
        let mut out = Vec::with_capacity(stmts.len());
        for &stmt_id in stmts {
            self.rewrite_stmt(stmt_id, &mut out, depth + 1);
        }
        out
    }

    fn rewrite_stmt(&mut self, stmt_id: HirStmtId, out: &mut Vec<HirStmtId>, depth: usize) {
        let stmt = self.stage.stmts.get(stmt_id).clone();
        if depth > self.max_expr_depth {
            self.push_depth_error(stmt.span, "atomic lowering");
            out.push(stmt_id);
            return;
        }
        match &stmt.kind {
            HirStmtKind::LocalDecl {
                symbol,
                init: Some(init_id),
            } => {
                let (symbol, init_id) = (*symbol, *init_id);
                if let Some(place) = self.classify_place_checked(init_id)
                    && place.tail_swizzle.is_none()
                    && let UpgradeNode::Array {
                        elem,
                        size: ArraySize::Constant(n),
                        logical_ty,
                        ..
                    } = &place.leaf_node
                    && *n > MAX_INLINE_ARRAY_COPY
                {
                    let mut hoisted = Vec::new();
                    let mut prefix = Vec::new();
                    let ptr =
                        self.rebuild_place_ptr(&place, true, &mut hoisted, &mut prefix, depth);
                    out.extend(hoisted);
                    {
                        let mut b = HirBuilder::new(self.stage);
                        for p in prefix {
                            out.push(b.stmt(HirStmtKind::Expr(p), stmt.span));
                        }
                        out.push(b.local_decl(symbol, None, stmt.span));
                    }
                    self.emit_read_large_array_into_local(
                        symbol,
                        ptr,
                        elem,
                        *n,
                        *logical_ty,
                        stmt.span,
                        out,
                        depth,
                    );
                    return;
                }
            }
            HirStmtKind::Expr(expr_id) => {
                let expr = self.stage.exprs.get(*expr_id).clone();
                if let HirExprKind::Assign { op, lhs, rhs } = expr.kind
                    && let Some(place) = self.classify_place_checked(lhs)
                    && Self::needs_expansion_for_place(&place)
                {
                    let mut hoisted = Vec::new();
                    let mut prefix = Vec::new();
                    let ptr =
                        self.rebuild_place_ptr(&place, true, &mut hoisted, &mut prefix, depth);
                    let new_rhs = self.rewrite_rvalue(rhs, &mut hoisted, depth + 1);
                    let assigned_val =
                        self.compute_assigned_value(op, ptr, &place, new_rhs, expr.span, depth);
                    let val_ty = self.place_value_ty(&place);
                    let tmp_val = self.temp_local(val_ty, expr.span);
                    out.extend(hoisted);
                    {
                        let mut b = HirBuilder::new(self.stage);
                        for p in prefix {
                            out.push(b.stmt(HirStmtKind::Expr(p), expr.span));
                        }
                        out.push(b.local_decl(tmp_val, Some(assigned_val), expr.span));
                    }
                    self.emit_write_place(
                        ptr,
                        &place,
                        tmp_val,
                        expr.span,
                        &mut WriteSink::Stmts(out),
                        depth,
                    );
                    return;
                }
            }
            HirStmtKind::Empty
            | HirStmtKind::Break
            | HirStmtKind::Continue
            | HirStmtKind::Discard
            | HirStmtKind::Barrier(_)
            | HirStmtKind::EmitVertex { .. }
            | HirStmtKind::EndPrimitive { .. }
            | HirStmtKind::LocalDecl { init: None, .. }
            | HirStmtKind::Block(_)
            | HirStmtKind::If { .. }
            | HirStmtKind::Switch { .. }
            | HirStmtKind::Loop { .. }
            | HirStmtKind::Return(_)
            | HirStmtKind::ImageStore { .. } => {}
        }

        let mut hoisted = Vec::new();
        let mut changed = false;
        let mut kind = stmt.kind;
        map_stmt_parts(&mut kind, &mut |part| match part {
            HirStmtPartMut::Expr(e) => {
                let new_e = self.rewrite_rvalue(*e, &mut hoisted, depth + 1);
                changed |= new_e != *e;
                *e = new_e;
            }
            HirStmtPartMut::StmtList(list) => {
                let new_list = self.rewrite_stmt_list(list, depth + 1);
                changed |= new_list != *list;
                *list = new_list;
            }
        });
        out.extend(hoisted);
        if !changed {
            out.push(stmt_id);
        } else {
            out.push(HirBuilder::new(self.stage).stmt(kind, stmt.span));
        }
    }

    fn rewrite_rvalue(
        &mut self,
        expr_id: HirExprId,
        hoisted_locals: &mut Vec<HirStmtId>,
        depth: usize,
    ) -> HirExprId {
        let expr = self.stage.exprs.get(expr_id).clone();
        if depth > self.max_expr_depth {
            self.push_depth_error(expr.span, "atomic lowering");
            return expr_id;
        }

        if matches!(
            expr.kind,
            HirExprKind::Symbol(_)
                | HirExprKind::Field { .. }
                | HirExprKind::Index { .. }
                | HirExprKind::Swizzle { .. }
        ) && let Some(place) = self.classify_place_checked(expr_id)
        {
            let needs_expand = Self::needs_expansion_for_place(&place);
            let mut prefix = Vec::new();
            let ptr =
                self.rebuild_place_ptr(&place, needs_expand, hoisted_locals, &mut prefix, depth);
            let read_expr = if needs_expand {
                self.emit_read_place(ptr, &place, expr.span, depth)
            } else {
                ptr
            };
            if prefix.is_empty() {
                return read_expr;
            }
            let ty = self.stage.exprs.get(read_expr).ty;
            prefix.push(read_expr);
            return HirBuilder::new(self.stage).expr(HirExprKind::Sequence(prefix), ty, expr.span);
        }

        let mut kind = match expr.kind {
            HirExprKind::Call { target, args } => {
                return self.rewrite_call_expr(
                    expr_id,
                    target,
                    args,
                    expr.ty,
                    expr.span,
                    hoisted_locals,
                    depth,
                );
            }
            other => other,
        };

        match &kind {
            HirExprKind::Const(_) | HirExprKind::ZeroValue | HirExprKind::Symbol(_) => {
                return expr_id;
            }
            HirExprKind::Unary { op, operand }
                if matches!(
                    op,
                    UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec
                ) =>
            {
                let (op, operand) = (*op, *operand);
                if let Some(place) = self.classify_place_checked(operand) {
                    return self.rewrite_inc_dec(op, &place, expr.span, hoisted_locals, depth);
                }
            }
            HirExprKind::Assign { op, lhs, rhs } => {
                let (op, lhs, rhs) = (*op, *lhs, *rhs);
                if let Some(place) = self.classify_place_checked(lhs) {
                    return self.rewrite_assign_expr(
                        op,
                        &place,
                        rhs,
                        expr.ty,
                        expr.span,
                        hoisted_locals,
                        depth,
                    );
                }
            }
            HirExprKind::RuntimeArrayLength { array } => {
                let array = *array;
                if let Some(place) = self.classify_place_checked(array) {
                    let mut prefix = Vec::new();
                    let new_arr =
                        self.rebuild_place_ptr(&place, false, hoisted_locals, &mut prefix, depth);
                    let mut b = HirBuilder::new(self.stage);
                    let len_expr = b.expr(
                        HirExprKind::RuntimeArrayLength { array: new_arr },
                        expr.ty,
                        expr.span,
                    );
                    if prefix.is_empty() {
                        return len_expr;
                    }
                    prefix.push(len_expr);
                    return b.expr(HirExprKind::Sequence(prefix), expr.ty, expr.span);
                }
            }
            HirExprKind::Call { .. }
            | HirExprKind::Coerce { .. }
            | HirExprKind::Unary { .. }
            | HirExprKind::Binary { .. }
            | HirExprKind::Ternary { .. }
            | HirExprKind::Index { .. }
            | HirExprKind::Field { .. }
            | HirExprKind::Swizzle { .. }
            | HirExprKind::Compose { .. }
            | HirExprKind::Sequence(_)
            | HirExprKind::SampleImage { .. }
            | HirExprKind::LoadImage { .. }
            | HirExprKind::ImageAtomic { .. }
            | HirExprKind::ImageQuery { .. } => {}
        }

        let mut changed = false;
        map_expr_children(&mut kind, &mut |child| {
            let new_child = self.rewrite_rvalue(child, hoisted_locals, depth + 1);
            changed |= new_child != child;
            new_child
        });
        if !changed {
            expr_id
        } else {
            HirBuilder::new(self.stage).expr(kind, expr.ty, expr.span)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rewrite_assign_expr(
        &mut self,
        op: AssignOp,
        place: &ClassifiedPlace,
        rhs: HirExprId,
        expr_ty: TypeId,
        span: Span,
        hoisted_locals: &mut Vec<HirStmtId>,
        depth: usize,
    ) -> HirExprId {
        if !Self::needs_expansion_for_place(place) {
            let mut prefix = Vec::new();
            let capture = op != AssignOp::Assign;
            let ptr = self.rebuild_place_ptr(place, capture, hoisted_locals, &mut prefix, depth);
            let new_rhs = self.rewrite_rvalue(rhs, hoisted_locals, depth + 1);
            let mut b = HirBuilder::new(self.stage);
            let assign = b.expr(
                HirExprKind::Assign {
                    op,
                    lhs: ptr,
                    rhs: new_rhs,
                },
                expr_ty,
                span,
            );
            if prefix.is_empty() {
                return assign;
            }
            prefix.push(assign);
            return b.expr(HirExprKind::Sequence(prefix), expr_ty, span);
        }

        let mut seq = Vec::new();
        let ptr = self.rebuild_place_ptr(place, true, hoisted_locals, &mut seq, depth);
        let new_rhs = self.rewrite_rvalue(rhs, hoisted_locals, depth + 1);
        let assigned_val = self.compute_assigned_value(op, ptr, place, new_rhs, span, depth);
        let val_ty = self.place_value_ty(place);
        let tmp_val = self.temp_local(val_ty, span);
        {
            let mut b = HirBuilder::new(self.stage);
            hoisted_locals.push(b.local_decl(tmp_val, None, span));
            let tmp_lhs = b.sym(tmp_val, span);
            seq.push(b.expr(
                HirExprKind::Assign {
                    op: AssignOp::Assign,
                    lhs: tmp_lhs,
                    rhs: assigned_val,
                },
                val_ty,
                span,
            ));
        }
        self.emit_write_place(
            ptr,
            place,
            tmp_val,
            span,
            &mut WriteSink::Exprs(&mut seq),
            depth,
        );
        let mut b = HirBuilder::new(self.stage);
        let result_ref = b.sym(tmp_val, span);
        seq.push(result_ref);
        b.expr(HirExprKind::Sequence(seq), val_ty, span)
    }

    fn rewrite_inc_dec(
        &mut self,
        op: UnaryOp,
        place: &ClassifiedPlace,
        span: Span,
        hoisted_locals: &mut Vec<HirStmtId>,
        depth: usize,
    ) -> HirExprId {
        if !Self::needs_expansion_for_place(place) {
            let mut prefix = Vec::new();
            let ptr = self.rebuild_place_ptr(place, true, hoisted_locals, &mut prefix, depth);
            let ty = self.place_value_ty(place);
            let mut b = HirBuilder::new(self.stage);
            let unary = b.unary(op, ptr, ty, span);
            if prefix.is_empty() {
                return unary;
            }
            prefix.push(unary);
            return b.expr(HirExprKind::Sequence(prefix), ty, span);
        }

        let val_ty = self.place_value_ty(place);
        let (scalar, vec_size) = match self.stage.types.get(val_ty) {
            Type::Vector { scalar, size } => (*scalar, *size),
            _ => {
                self.push_error(
                    DiagCode::InternalError,
                    span,
                    "increment/decrement on non-vector atomic aggregate is not supported",
                );
                let mut prefix = Vec::new();
                let ptr = self.rebuild_place_ptr(place, false, hoisted_locals, &mut prefix, depth);
                return HirBuilder::new(self.stage).unary(op, ptr, val_ty, span);
            }
        };

        let mut seq = Vec::new();
        let ptr = self.rebuild_place_ptr(place, true, hoisted_locals, &mut seq, depth);
        let old_val = self.emit_read_place(ptr, place, span, depth);

        let tmp_old = self.temp_local(val_ty, span);
        let tmp_new = self.temp_local(val_ty, span);
        let one_scalar = self.int_one_expr(scalar, span);
        {
            let mut b = HirBuilder::new(self.stage);
            hoisted_locals.push(b.local_decl(tmp_old, None, span));
            hoisted_locals.push(b.local_decl(tmp_new, None, span));
            let old_lhs = b.sym(tmp_old, span);
            seq.push(b.expr(
                HirExprKind::Assign {
                    op: AssignOp::Assign,
                    lhs: old_lhs,
                    rhs: old_val,
                },
                val_ty,
                span,
            ));
            let one_vec = b.coerce(one_scalar, Coercion::ScalarSplat(vec_size), val_ty, span);
            let bin_op = match op {
                UnaryOp::PreInc | UnaryOp::PostInc => BinaryOp::Add,
                _ => BinaryOp::Sub,
            };
            let old_ref = b.sym(tmp_old, span);
            let stepped = b.bin(bin_op, old_ref, one_vec, val_ty, span);
            let new_lhs = b.sym(tmp_new, span);
            seq.push(b.expr(
                HirExprKind::Assign {
                    op: AssignOp::Assign,
                    lhs: new_lhs,
                    rhs: stepped,
                },
                val_ty,
                span,
            ));
        }
        self.emit_write_place(
            ptr,
            place,
            tmp_new,
            span,
            &mut WriteSink::Exprs(&mut seq),
            depth,
        );

        let ret_sym = match op {
            UnaryOp::PreInc | UnaryOp::PreDec => tmp_new,
            _ => tmp_old,
        };
        let mut b = HirBuilder::new(self.stage);
        let ret_ref = b.sym(ret_sym, span);
        seq.push(ret_ref);
        b.expr(HirExprKind::Sequence(seq), val_ty, span)
    }

    #[allow(clippy::too_many_arguments)]
    fn rewrite_call_expr(
        &mut self,
        orig_id: HirExprId,
        target: CallTarget,
        args: Vec<HirExprId>,
        ret_ty: TypeId,
        span: Span,
        hoisted_locals: &mut Vec<HirStmtId>,
        depth: usize,
    ) -> HirExprId {
        // WARN(spec-reading): memory atomic calls emit bare atomic ops with no implicit barrier inserted, GLSL 4.60 §8.11
        if let CallTarget::Builtin(builtin) = &target
            && builtin.is_memory_atomic()
            && !args.is_empty()
        {
            let mut prefix = Vec::new();
            let mut new_args = Vec::with_capacity(args.len());
            if let Some(place) = self.classify_place_checked(args[0]) {
                let ptr = self.rebuild_place_ptr(&place, false, hoisted_locals, &mut prefix, depth);
                new_args.push(ptr);
            } else {
                if !self.diags.has_errors() {
                    self.push_error(
                        DiagCode::InternalError,
                        span,
                        "atomic target could not be rewritten to an addressable atomic pointer",
                    );
                }
                new_args.push(self.rewrite_rvalue(args[0], hoisted_locals, depth + 1));
            }
            for &arg in &args[1..] {
                new_args.push(self.rewrite_rvalue(arg, hoisted_locals, depth + 1));
            }
            let mut b = HirBuilder::new(self.stage);
            let call = b.call(target, new_args, ret_ty, span);
            if prefix.is_empty() {
                return call;
            }
            prefix.push(call);
            return b.expr(HirExprKind::Sequence(prefix), ret_ty, span);
        }

        let param_dirs: Vec<ParamDir> = match &target {
            CallTarget::User(func_id) => {
                let sig_id = self.stage.functions.get(*func_id).sig;
                self.stage
                    .symbols
                    .func_sigs
                    .get(sig_id)
                    .params
                    .iter()
                    .map(|p| p.dir)
                    .collect()
            }
            CallTarget::Builtin(builtin) => (0..args.len()).map(|i| builtin.param_dir(i)).collect(),
            CallTarget::TypeCtor(_) => vec![ParamDir::In; args.len()],
        };

        let mut pre_seq = Vec::new();
        let mut post_writes: Vec<(HirExprId, ClassifiedPlace, SymbolId)> = Vec::new();
        let mut new_args = Vec::with_capacity(args.len());
        let mut changed = false;

        for (idx, &arg) in args.iter().enumerate() {
            let dir = param_dirs.get(idx).copied().unwrap_or(ParamDir::In);
            if matches!(dir, ParamDir::Out | ParamDir::InOut)
                && let Some(place) = self.classify_place_checked(arg)
            {
                changed = true;
                if Self::needs_expansion_for_place(&place) {
                    let ptr =
                        self.rebuild_place_ptr(&place, true, hoisted_locals, &mut pre_seq, depth);
                    let val_ty = self.place_value_ty(&place);
                    let tmp = self.temp_local(val_ty, span);
                    hoisted_locals.push(HirBuilder::new(self.stage).local_decl(tmp, None, span));
                    if dir == ParamDir::InOut {
                        let read_val = self.emit_read_place(ptr, &place, span, depth);
                        let mut b = HirBuilder::new(self.stage);
                        let tmp_lhs = b.sym(tmp, span);
                        pre_seq.push(b.expr(
                            HirExprKind::Assign {
                                op: AssignOp::Assign,
                                lhs: tmp_lhs,
                                rhs: read_val,
                            },
                            val_ty,
                            span,
                        ));
                    }
                    new_args.push(HirBuilder::new(self.stage).sym(tmp, span));
                    post_writes.push((ptr, place, tmp));
                } else {
                    let ptr =
                        self.rebuild_place_ptr(&place, false, hoisted_locals, &mut pre_seq, depth);
                    new_args.push(ptr);
                }
                continue;
            }
            let new_arg = self.rewrite_rvalue(arg, hoisted_locals, depth + 1);
            changed |= new_arg != arg;
            new_args.push(new_arg);
        }

        if !changed && pre_seq.is_empty() && post_writes.is_empty() {
            return orig_id;
        }

        let call_expr = HirBuilder::new(self.stage).call(target, new_args, ret_ty, span);

        if pre_seq.is_empty() && post_writes.is_empty() {
            return call_expr;
        }

        let is_void = matches!(self.stage.types.get(ret_ty), Type::Void);
        if post_writes.is_empty() {
            pre_seq.push(call_expr);
            return HirBuilder::new(self.stage).expr(HirExprKind::Sequence(pre_seq), ret_ty, span);
        }

        if is_void {
            pre_seq.push(call_expr);
            for (ptr, place, tmp) in post_writes {
                self.emit_write_place(
                    ptr,
                    &place,
                    tmp,
                    span,
                    &mut WriteSink::Exprs(&mut pre_seq),
                    depth,
                );
            }
            HirBuilder::new(self.stage).expr(HirExprKind::Sequence(pre_seq), ret_ty, span)
        } else {
            let ret_tmp = self.temp_local(ret_ty, span);
            {
                let mut b = HirBuilder::new(self.stage);
                hoisted_locals.push(b.local_decl(ret_tmp, None, span));
                let ret_lhs = b.sym(ret_tmp, span);
                pre_seq.push(b.expr(
                    HirExprKind::Assign {
                        op: AssignOp::Assign,
                        lhs: ret_lhs,
                        rhs: call_expr,
                    },
                    ret_ty,
                    span,
                ));
            }
            for (ptr, place, tmp) in post_writes {
                self.emit_write_place(
                    ptr,
                    &place,
                    tmp,
                    span,
                    &mut WriteSink::Exprs(&mut pre_seq),
                    depth,
                );
            }
            let mut b = HirBuilder::new(self.stage);
            let ret_ref = b.sym(ret_tmp, span);
            pre_seq.push(ret_ref);
            b.expr(HirExprKind::Sequence(pre_seq), ret_ty, span)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::Diagnostic;
    use crate::hir::HirFuncId;
    use crate::hir_walk::visit_stmts_with_opts;
    use crate::stage::Profile;
    use crate::sym::{BuiltinFn, ConstValue};
    use crate::test_util::{
        BackendCheckOpts, add_expr, add_expr_at, add_fn, add_global, add_main, add_stmt,
        add_stmt_at, add_symbol, add_symbol_at, compile_and_validate_stages,
        empty_stage_with_version, make_field, make_source_map, stage_src,
    };
    use crate::types::LayoutRule;

    fn run_lower(stage: TypedStage, split_vectors: bool) -> (TypedStage, DiagnosticBag) {
        let mut stages = BTreeMap::new();
        stages.insert(StageKind::Compute, stage);
        let mut program = TypedProgram {
            stages,
            diagnostics: Vec::new(),
        };
        let mut env = Environment::default();
        env.buffers.split_atomic_vectors = split_vectors;
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        lower_atomics(&mut program, &env, &limits, &mut diags);
        let out_stage = program.stages.remove(&StageKind::Compute).unwrap();
        (out_stage, diags)
    }

    fn count_calls_to_function(stage: &TypedStage, caller: HirFuncId, callee: HirFuncId) -> usize {
        struct Counter {
            callee: HirFuncId,
            count: usize,
        }
        impl HirVisitor for Counter {
            fn visit_expr(&mut self, stage: &TypedStage, id: HirExprId) -> VisitControl {
                if let HirExprKind::Call {
                    target: CallTarget::User(func_id),
                    ..
                } = &stage.exprs.get(id).kind
                    && *func_id == self.callee
                {
                    self.count += 1;
                }
                VisitControl::Continue
            }
        }
        let mut counter = Counter { callee, count: 0 };
        visit_stmts_with_opts(
            stage,
            &stage.functions.get(caller).body,
            VisitOpts {
                dedup: false,
                ..VisitOpts::default()
            },
            &mut counter,
        )
        .expect("function call count walk");
        counter.count
    }

    #[test]
    fn scalar_atomic_upgrades_only_touched_field_and_keeps_sibling_plain() {
        let mut s = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        let u32_ty = s.types.intern(Type::Scalar(ScalarTy::U32));
        let pair_ty = s.types.intern(Type::Struct(StructDef {
            name: Some("Pair".to_owned()),
            fields: vec![
                make_field("count", u32_ty, Some(0)),
                make_field("other", u32_ty, Some(4)),
            ],
            layout: None,
            size: 8,
            align: 4,
            is_interface_block: false,
        }));
        let sh = add_global(&mut s, "sh", pair_ty, SymbolKind::WorkgroupShared);
        let local_copy = add_symbol(&mut s, "local_pair", pair_ty, SymbolKind::Local);

        let sh_ref = add_expr(&mut s, HirExprKind::Symbol(sh), pair_ty);
        let count_ref = add_expr(
            &mut s,
            HirExprKind::Field {
                base: sh_ref,
                field_index: 0,
            },
            u32_ty,
        );
        let one = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(1)), u32_ty);
        let atomic_call = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![count_ref, one],
            },
            u32_ty,
        );
        let s1 = add_stmt(&mut s, HirStmtKind::Expr(atomic_call));

        let sh_ref2 = add_expr(&mut s, HirExprKind::Symbol(sh), pair_ty);
        let other_ref = add_expr(
            &mut s,
            HirExprKind::Field {
                base: sh_ref2,
                field_index: 1,
            },
            u32_ty,
        );
        let sh_ref3 = add_expr(&mut s, HirExprKind::Symbol(sh), pair_ty);
        let count_read = add_expr(
            &mut s,
            HirExprKind::Field {
                base: sh_ref3,
                field_index: 0,
            },
            u32_ty,
        );
        let sum = add_expr(
            &mut s,
            HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: other_ref,
                rhs: count_read,
            },
            u32_ty,
        );
        let s2 = add_stmt(&mut s, HirStmtKind::Expr(sum));
        let s3 = add_stmt(
            &mut s,
            HirStmtKind::LocalDecl {
                symbol: local_copy,
                init: None,
            },
        );

        add_main(&mut s, vec![s1, s2, s3], true);
        let (out, diags) = run_lower(s, true);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let sh_ty = out.symbols.symbols.get(sh).ty;
        assert_ne!(sh_ty, pair_ty);
        assert_eq!(out.symbols.symbols.get(local_copy).ty, pair_ty);
        let Type::Struct(def) = out.types.get(sh_ty) else {
            panic!("expected upgraded struct");
        };
        assert_eq!(def.fields.len(), 2);
        assert_eq!(
            out.types.get(def.fields[0].ty),
            &Type::Atomic(ScalarTy::U32)
        );
        assert!(def.fields[0].is_atomic);
        assert_eq!(
            out.types.get(def.fields[1].ty),
            &Type::Scalar(ScalarTy::U32)
        );
        assert!(!def.fields[1].is_atomic);
    }

    #[test]
    fn split_shared_ivec4_components_whole_reads_stores_and_compound_assign() {
        let mut s = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        let i32_ty = s.types.intern(Type::Scalar(ScalarTy::I32));
        let ivec4_ty = s.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Four,
        });
        let ivec2_ty = s.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });

        let sums = add_global(&mut s, "sums", ivec4_ty, SymbolKind::WorkgroupShared);
        let v_sym = add_symbol(&mut s, "v", ivec4_ty, SymbolKind::Local);
        let a_sym = add_symbol(&mut s, "a", ivec4_ty, SymbolKind::Local);
        let xy_sym = add_symbol(&mut s, "xy", ivec2_ty, SymbolKind::Local);

        let sums_e1 = add_expr(&mut s, HirExprKind::Symbol(sums), ivec4_ty);
        let sums_y = add_expr(
            &mut s,
            HirExprKind::Swizzle {
                base: sums_e1,
                indices: [1, 0, 0, 0],
                len: 1,
            },
            i32_ty,
        );
        let one = add_expr(&mut s, HirExprKind::Const(ConstValue::I32(1)), i32_ty);
        let call_add = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![sums_y, one],
            },
            i32_ty,
        );
        let st_add = add_stmt(&mut s, HirStmtKind::Expr(call_add));

        // ivec4 a = sums;
        let sums_e2 = add_expr(&mut s, HirExprKind::Symbol(sums), ivec4_ty);
        let st_read = add_stmt(
            &mut s,
            HirStmtKind::LocalDecl {
                symbol: a_sym,
                init: Some(sums_e2),
            },
        );

        // sums += v;
        let sums_e3 = add_expr(&mut s, HirExprKind::Symbol(sums), ivec4_ty);
        let v_e = add_expr(&mut s, HirExprKind::Symbol(v_sym), ivec4_ty);
        let add_assign = add_expr(
            &mut s,
            HirExprKind::Assign {
                op: AssignOp::AddAssign,
                lhs: sums_e3,
                rhs: v_e,
            },
            ivec4_ty,
        );
        let st_add_assign = add_stmt(&mut s, HirStmtKind::Expr(add_assign));

        // sums <<= 1;
        let sums_e4 = add_expr(&mut s, HirExprKind::Symbol(sums), ivec4_ty);
        let shl_assign = add_expr(
            &mut s,
            HirExprKind::Assign {
                op: AssignOp::ShlAssign,
                lhs: sums_e4,
                rhs: one,
            },
            ivec4_ty,
        );
        let st_shl = add_stmt(&mut s, HirStmtKind::Expr(shl_assign));

        // ivec2 xy = sums.xy;
        let sums_e5 = add_expr(&mut s, HirExprKind::Symbol(sums), ivec4_ty);
        let sums_xy = add_expr(
            &mut s,
            HirExprKind::Swizzle {
                base: sums_e5,
                indices: [0, 1, 0, 0],
                len: 2,
            },
            ivec2_ty,
        );
        let st_swizzle = add_stmt(
            &mut s,
            HirStmtKind::LocalDecl {
                symbol: xy_sym,
                init: Some(sums_xy),
            },
        );

        let fid = add_main(
            &mut s,
            vec![st_add, st_read, st_add_assign, st_shl, st_swizzle],
            true,
        );
        let (out, diags) = run_lower(s, true);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let sums_ty = out.symbols.symbols.get(sums).ty;
        let Type::Array { elem, size, stride } = out.types.get(sums_ty) else {
            panic!("expected split array");
        };
        assert_eq!(out.types.get(*elem), &Type::Atomic(ScalarTy::I32));
        assert_eq!(*size, ArraySize::Constant(4));
        assert_eq!(*stride, Some(4));

        let body = &out.functions.get(fid).body;
        // First stmt: atomicAdd(sums[1], 1)
        let HirStmtKind::Expr(c0) = &out.stmts.get(body[0]).kind else {
            panic!("expected atomic call stmt");
        };
        let HirExprKind::Call { args, .. } = &out.exprs.get(*c0).kind else {
            panic!("expected call");
        };
        let HirExprKind::Index { index, .. } = &out.exprs.get(args[0]).kind else {
            panic!("expected index on split vector");
        };
        assert_eq!(
            out.exprs.get(*index).kind,
            HirExprKind::Const(ConstValue::U32(1))
        );

        // Second stmt: LocalDecl a = Compose(ivec4, [sums[0..4]])
        let HirStmtKind::LocalDecl {
            init: Some(init_a), ..
        } = &out.stmts.get(body[1]).kind
        else {
            panic!("expected local decl for a");
        };
        let HirExprKind::Compose { ty, components } = &out.exprs.get(*init_a).kind else {
            panic!("expected compose for whole-vector read");
        };
        assert_eq!(*ty, ivec4_ty);
        assert_eq!(components.len(), 4);

        // Last stmt: LocalDecl xy = Compose(ivec2, [sums[0], sums[1]])
        let last = *body.last().unwrap();
        let HirStmtKind::LocalDecl {
            init: Some(init_xy),
            ..
        } = &out.stmts.get(last).kind
        else {
            panic!("expected local decl for xy");
        };
        let HirExprKind::Compose { ty, components } = &out.exprs.get(*init_xy).kind else {
            panic!("expected compose for swizzle read");
        };
        assert_eq!(*ty, ivec2_ty);
        assert_eq!(components.len(), 2);
    }

    #[test]
    fn std430_buffer_vector_split_preserves_exact_offsets_and_padding() {
        let mut s = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        let u32_ty = s.types.intern(Type::Scalar(ScalarTy::U32));
        let i32_ty = s.types.intern(Type::Scalar(ScalarTy::I32));
        let ivec4_ty = s.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Four,
        });
        let buf_ty = s.types.intern(Type::Struct(StructDef {
            name: Some("Buf".to_owned()),
            fields: vec![
                make_field("a", u32_ty, Some(0)),
                make_field("v", ivec4_ty, Some(16)),
                make_field("b", u32_ty, Some(32)),
            ],
            layout: Some(LayoutRule::Std430),
            size: 48,
            align: 16,
            is_interface_block: true,
        }));
        let block_sym = add_global(
            &mut s,
            "buf",
            buf_ty,
            SymbolKind::StorageBlock {
                block_name: "Buf".to_owned(),
            },
        );
        let b_member = add_global(
            &mut s,
            "b",
            u32_ty,
            SymbolKind::StorageBlockMember {
                block: block_sym,
                field_index: 2,
            },
        );

        // atomicAdd(buf.v.w, 1);
        let buf_e = add_expr(&mut s, HirExprKind::Symbol(block_sym), buf_ty);
        let v_e = add_expr(
            &mut s,
            HirExprKind::Field {
                base: buf_e,
                field_index: 1,
            },
            ivec4_ty,
        );
        let vw_e = add_expr(
            &mut s,
            HirExprKind::Swizzle {
                base: v_e,
                indices: [3, 0, 0, 0],
                len: 1,
            },
            i32_ty,
        );
        let one = add_expr(&mut s, HirExprKind::Const(ConstValue::I32(1)), i32_ty);
        let call = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![vw_e, one],
            },
            i32_ty,
        );
        let s1 = add_stmt(&mut s, HirStmtKind::Expr(call));

        // buf.b = 7u;
        let buf_e2 = add_expr(&mut s, HirExprKind::Symbol(block_sym), buf_ty);
        let b_e = add_expr(
            &mut s,
            HirExprKind::Field {
                base: buf_e2,
                field_index: 2,
            },
            u32_ty,
        );
        let seven = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(7)), u32_ty);
        let assign_b = add_expr(
            &mut s,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: b_e,
                rhs: seven,
            },
            u32_ty,
        );
        let s2 = add_stmt(&mut s, HirStmtKind::Expr(assign_b));

        let fid = add_main(&mut s, vec![s1, s2], true);
        let (out, diags) = run_lower(s, true);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let upgraded_ty = out.symbols.symbols.get(block_sym).ty;
        let Type::Struct(def) = out.types.get(upgraded_ty) else {
            panic!("expected struct");
        };
        assert_eq!(def.size, 48);
        assert_eq!(def.fields[0].name, "a");
        assert_eq!(def.fields[0].offset, Some(0));
        assert_eq!(def.fields[1].name, "_atomic_pad_0");
        assert_eq!(def.fields[1].offset, Some(4));
        assert_eq!(def.fields[2].name, "v");
        assert_eq!(def.fields[2].offset, Some(16));
        assert!(def.fields[2].is_atomic);
        assert_eq!(def.fields[3].name, "b");
        assert_eq!(def.fields[3].offset, Some(32));
        assert_eq!(def.fields[4].name, "_atomic_pad_1");
        assert_eq!(def.fields[4].offset, Some(36));

        // StorageBlockMember `b` had its field_index remapped from 2 to 3.
        assert_eq!(
            out.symbols.symbols.get(b_member).kind,
            SymbolKind::StorageBlockMember {
                block: block_sym,
                field_index: 3,
            }
        );

        // `buf.b = 7u` also remapped field_index from 2 to 3.
        let body = &out.functions.get(fid).body;
        let HirStmtKind::Expr(assign_id) = &out.stmts.get(body[1]).kind else {
            panic!("expected assign stmt");
        };
        let HirExprKind::Assign { lhs, .. } = &out.exprs.get(*assign_id).kind else {
            panic!("expected assign expr");
        };
        let HirExprKind::Field { field_index, .. } = &out.exprs.get(*lhs).kind else {
            panic!("expected field expr");
        };
        assert_eq!(*field_index, 3);
    }

    #[test]
    fn std430_vec3_array_and_runtime_array_keep_stride_16_and_read_3_components() {
        let mut s = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        let u32_ty = s.types.intern(Type::Scalar(ScalarTy::U32));
        let i32_ty = s.types.intern(Type::Scalar(ScalarTy::I32));
        let uvec3_ty = s.types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Three,
        });
        let items_arr_ty = s.types.intern(Type::Array {
            elem: uvec3_ty,
            size: ArraySize::Constant(4),
            stride: Some(16),
        });
        let dyn_arr_ty = s.types.intern(Type::Array {
            elem: uvec3_ty,
            size: ArraySize::Runtime,
            stride: Some(16),
        });
        let buf_ty = s.types.intern(Type::Struct(StructDef {
            name: Some("Buf".to_owned()),
            fields: vec![
                make_field("head", u32_ty, Some(0)),
                make_field("items", items_arr_ty, Some(16)),
                make_field("dyn_arr", dyn_arr_ty, Some(80)),
            ],
            layout: Some(LayoutRule::Std430),
            size: 80,
            align: 16,
            is_interface_block: true,
        }));
        let buf = add_global(
            &mut s,
            "buf",
            buf_ty,
            SymbolKind::StorageBlock {
                block_name: "Buf".to_owned(),
            },
        );
        let cur_sym = add_symbol(&mut s, "cur", uvec3_ty, SymbolKind::Local);
        let len_sym = add_symbol(&mut s, "len", i32_ty, SymbolKind::Local);

        let zero = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(0)), u32_ty);
        let one = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(1)), u32_ty);

        // atomicMax(buf.items[0].z, 1u)
        let b1 = add_expr(&mut s, HirExprKind::Symbol(buf), buf_ty);
        let f_items1 = add_expr(
            &mut s,
            HirExprKind::Field {
                base: b1,
                field_index: 1,
            },
            items_arr_ty,
        );
        let items0 = add_expr(
            &mut s,
            HirExprKind::Index {
                base: f_items1,
                index: zero,
            },
            uvec3_ty,
        );
        let items0_z = add_expr(
            &mut s,
            HirExprKind::Swizzle {
                base: items0,
                indices: [2, 0, 0, 0],
                len: 1,
            },
            u32_ty,
        );
        let call1 = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicMax),
                args: vec![items0_z, one],
            },
            u32_ty,
        );
        let st1 = add_stmt(&mut s, HirStmtKind::Expr(call1));

        // uvec3 cur = buf.items[0];
        let b2 = add_expr(&mut s, HirExprKind::Symbol(buf), buf_ty);
        let f_items2 = add_expr(
            &mut s,
            HirExprKind::Field {
                base: b2,
                field_index: 1,
            },
            items_arr_ty,
        );
        let items0_read = add_expr(
            &mut s,
            HirExprKind::Index {
                base: f_items2,
                index: zero,
            },
            uvec3_ty,
        );
        let st2 = add_stmt(
            &mut s,
            HirStmtKind::LocalDecl {
                symbol: cur_sym,
                init: Some(items0_read),
            },
        );

        // atomicAdd(buf.dyn_arr[0].x, 1u)
        let b3 = add_expr(&mut s, HirExprKind::Symbol(buf), buf_ty);
        let f_dyn1 = add_expr(
            &mut s,
            HirExprKind::Field {
                base: b3,
                field_index: 2,
            },
            dyn_arr_ty,
        );
        let dyn0 = add_expr(
            &mut s,
            HirExprKind::Index {
                base: f_dyn1,
                index: zero,
            },
            uvec3_ty,
        );
        let dyn0_x = add_expr(
            &mut s,
            HirExprKind::Swizzle {
                base: dyn0,
                indices: [0, 0, 0, 0],
                len: 1,
            },
            u32_ty,
        );
        let call2 = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![dyn0_x, one],
            },
            u32_ty,
        );
        let st3 = add_stmt(&mut s, HirStmtKind::Expr(call2));

        // int len = buf.dyn_arr.length();
        let b4 = add_expr(&mut s, HirExprKind::Symbol(buf), buf_ty);
        let f_dyn2 = add_expr(
            &mut s,
            HirExprKind::Field {
                base: b4,
                field_index: 2,
            },
            dyn_arr_ty,
        );
        let rt_len = add_expr(
            &mut s,
            HirExprKind::RuntimeArrayLength { array: f_dyn2 },
            i32_ty,
        );
        let st4 = add_stmt(
            &mut s,
            HirStmtKind::LocalDecl {
                symbol: len_sym,
                init: Some(rt_len),
            },
        );

        let fid = add_main(&mut s, vec![st1, st2, st3, st4], true);
        let (out, diags) = run_lower(s, true);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let Type::Struct(def) = out.types.get(out.symbols.symbols.get(buf).ty) else {
            panic!("expected struct");
        };
        // No trailing pad after runtime array; dyn_arr must stay last.
        assert_eq!(def.fields.last().unwrap().name, "dyn_arr");
        let Type::Array {
            elem: items_elem,
            size: ArraySize::Constant(4),
            stride: Some(16),
        } = out.types.get(def.fields[2].ty)
        else {
            panic!("expected items array");
        };
        let atomic_u32 = out
            .types
            .iter()
            .find(|(_, t)| **t == Type::Atomic(ScalarTy::U32))
            .unwrap()
            .0;
        assert_eq!(
            out.types.get(*items_elem),
            &Type::Array {
                elem: atomic_u32,
                size: ArraySize::Constant(4),
                stride: Some(4),
            }
        );

        // cur = buf.items[0] composes 3 components, not 4.
        let body = &out.functions.get(fid).body;
        let HirStmtKind::LocalDecl {
            init: Some(init_cur),
            ..
        } = &out.stmts.get(body[1]).kind
        else {
            panic!("expected local decl cur");
        };
        let HirExprKind::Compose { ty, components } = &out.exprs.get(*init_cur).kind else {
            panic!("expected compose");
        };
        assert_eq!(*ty, uvec3_ty);
        assert_eq!(components.len(), 3);

        // RuntimeArrayLength remapped to field_index 3.
        let HirStmtKind::LocalDecl {
            init: Some(init_len),
            ..
        } = &out.stmts.get(body[3]).kind
        else {
            panic!("expected local decl len");
        };
        let HirExprKind::RuntimeArrayLength { array } = &out.exprs.get(*init_len).kind else {
            panic!("expected RuntimeArrayLength");
        };
        let HirExprKind::Field { field_index, .. } = &out.exprs.get(*array).kind else {
            panic!("expected field");
        };
        assert_eq!(*field_index, 3);
    }

    #[test]
    fn whole_struct_and_shared_array_copies_expand_to_non_atomic_types() {
        let mut s = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        let u32_ty = s.types.intern(Type::Scalar(ScalarTy::U32));
        let i32_ty = s.types.intern(Type::Scalar(ScalarTy::I32));
        let cell_ty = s.types.intern(Type::Struct(StructDef {
            name: Some("Cell".to_owned()),
            fields: vec![
                make_field("count", u32_ty, Some(0)),
                make_field("sum", i32_ty, Some(4)),
            ],
            layout: Some(LayoutRule::Std430),
            size: 8,
            align: 4,
            is_interface_block: false,
        }));
        let cells_ty = s.types.intern(Type::Array {
            elem: cell_ty,
            size: ArraySize::Constant(4),
            stride: Some(8),
        });
        let buf_ty = s.types.intern(Type::Struct(StructDef {
            name: Some("Buf".to_owned()),
            fields: vec![make_field("cells", cells_ty, Some(0))],
            layout: Some(LayoutRule::Std430),
            size: 32,
            align: 4,
            is_interface_block: true,
        }));
        let shared_arr_ty = s.types.intern(Type::Array {
            elem: u32_ty,
            size: ArraySize::Constant(4),
            stride: Some(4),
        });

        let buf = add_global(
            &mut s,
            "buf",
            buf_ty,
            SymbolKind::StorageBlock {
                block_name: "Buf".to_owned(),
            },
        );
        let shared_counts = add_global(
            &mut s,
            "shared_counts",
            shared_arr_ty,
            SymbolKind::WorkgroupShared,
        );
        let c_sym = add_symbol(&mut s, "c", cell_ty, SymbolKind::Local);
        let copy_sym = add_symbol(&mut s, "copy", shared_arr_ty, SymbolKind::Local);

        let zero = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(0)), u32_ty);
        let one = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(1)), u32_ty);

        // atomicAdd(buf.cells[0].count, 1u);
        let b1 = add_expr(&mut s, HirExprKind::Symbol(buf), buf_ty);
        let f1 = add_expr(
            &mut s,
            HirExprKind::Field {
                base: b1,
                field_index: 0,
            },
            cells_ty,
        );
        let idx1 = add_expr(
            &mut s,
            HirExprKind::Index {
                base: f1,
                index: zero,
            },
            cell_ty,
        );
        let cnt1 = add_expr(
            &mut s,
            HirExprKind::Field {
                base: idx1,
                field_index: 0,
            },
            u32_ty,
        );
        let call1 = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![cnt1, one],
            },
            u32_ty,
        );
        let st1 = add_stmt(&mut s, HirStmtKind::Expr(call1));

        // Cell c = buf.cells[0];
        let b2 = add_expr(&mut s, HirExprKind::Symbol(buf), buf_ty);
        let f2 = add_expr(
            &mut s,
            HirExprKind::Field {
                base: b2,
                field_index: 0,
            },
            cells_ty,
        );
        let idx2 = add_expr(
            &mut s,
            HirExprKind::Index {
                base: f2,
                index: zero,
            },
            cell_ty,
        );
        let st2 = add_stmt(
            &mut s,
            HirStmtKind::LocalDecl {
                symbol: c_sym,
                init: Some(idx2),
            },
        );

        // buf.cells[0] = c;
        let b3 = add_expr(&mut s, HirExprKind::Symbol(buf), buf_ty);
        let f3 = add_expr(
            &mut s,
            HirExprKind::Field {
                base: b3,
                field_index: 0,
            },
            cells_ty,
        );
        let idx3 = add_expr(
            &mut s,
            HirExprKind::Index {
                base: f3,
                index: zero,
            },
            cell_ty,
        );
        let c_e = add_expr(&mut s, HirExprKind::Symbol(c_sym), cell_ty);
        let assign_cell = add_expr(
            &mut s,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: idx3,
                rhs: c_e,
            },
            cell_ty,
        );
        let st3 = add_stmt(&mut s, HirStmtKind::Expr(assign_cell));

        // atomicAdd(shared_counts[1], 1u); uint copy[4] = shared_counts;
        let sh1 = add_expr(&mut s, HirExprKind::Symbol(shared_counts), shared_arr_ty);
        let sh_idx1 = add_expr(
            &mut s,
            HirExprKind::Index {
                base: sh1,
                index: one,
            },
            u32_ty,
        );
        let call2 = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![sh_idx1, one],
            },
            u32_ty,
        );
        let st4 = add_stmt(&mut s, HirStmtKind::Expr(call2));
        let sh2 = add_expr(&mut s, HirExprKind::Symbol(shared_counts), shared_arr_ty);
        let st5 = add_stmt(
            &mut s,
            HirStmtKind::LocalDecl {
                symbol: copy_sym,
                init: Some(sh2),
            },
        );

        let fid = add_main(&mut s, vec![st1, st2, st3, st4, st5], true);
        let (out, diags) = run_lower(s, true);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        // Local `c` and `copy` keep logical non-atomic types.
        assert_eq!(out.symbols.symbols.get(c_sym).ty, cell_ty);
        assert_eq!(out.symbols.symbols.get(copy_sym).ty, shared_arr_ty);

        let body = &out.functions.get(fid).body;
        // Cell c = buf.cells[0] expanded to Compose(cell_ty, [count, sum]).
        let HirStmtKind::LocalDecl {
            init: Some(init_c), ..
        } = &out.stmts.get(body[1]).kind
        else {
            panic!("expected local decl c");
        };
        let HirExprKind::Compose { ty, components } = &out.exprs.get(*init_c).kind else {
            panic!("expected compose for struct read");
        };
        assert_eq!(*ty, cell_ty);
        assert_eq!(components.len(), 2);

        // uint copy[4] = shared_counts expanded to Compose(shared_arr_ty, [0..4]).
        let last = *body.last().unwrap();
        let HirStmtKind::LocalDecl {
            init: Some(init_copy),
            ..
        } = &out.stmts.get(last).kind
        else {
            panic!("expected local decl copy");
        };
        let HirExprKind::Compose { ty, components } = &out.exprs.get(*init_copy).kind else {
            panic!("expected compose for array read");
        };
        assert_eq!(*ty, shared_arr_ty);
        assert_eq!(components.len(), 4);
    }

    #[test]
    fn split_disabled_reports_error_on_vector_but_still_upgrades_scalar() {
        let mut s = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        let u32_ty = s.types.intern(Type::Scalar(ScalarTy::U32));
        let uvec2_ty = s.types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Two,
        });
        let sc = add_symbol(&mut s, "sc", u32_ty, SymbolKind::WorkgroupShared);
        let vc = add_symbol(&mut s, "vc", uvec2_ty, SymbolKind::WorkgroupShared);

        let one = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(1)), u32_ty);
        let sc_e = add_expr(&mut s, HirExprKind::Symbol(sc), u32_ty);
        let c1 = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![sc_e, one],
            },
            u32_ty,
        );
        let vc_e = add_expr(&mut s, HirExprKind::Symbol(vc), uvec2_ty);
        let vc_x = add_expr(
            &mut s,
            HirExprKind::Swizzle {
                base: vc_e,
                indices: [0, 0, 0, 0],
                len: 1,
            },
            u32_ty,
        );
        let c2 = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![vc_x, one],
            },
            u32_ty,
        );
        let st1 = add_stmt(&mut s, HirStmtKind::Expr(c1));
        let st2 = add_stmt(&mut s, HirStmtKind::Expr(c2));
        add_main(&mut s, vec![st1, st2], true);

        let (out, diags) = run_lower(s, false);
        assert!(diags.has_errors());
        assert_eq!(diags.as_slice()[0].code, DiagCode::UnsupportedFeature);
        assert_eq!(
            out.types.get(out.symbols.symbols.get(sc).ty),
            &Type::Atomic(ScalarTy::U32)
        );
        assert_eq!(out.symbols.symbols.get(vc).ty, uvec2_ty);
    }

    #[test]
    fn dead_function_atomics_do_not_upgrade_globals() {
        let mut s = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        let u32_ty = s.types.intern(Type::Scalar(ScalarTy::U32));
        let sc = add_symbol(&mut s, "sc", u32_ty, SymbolKind::WorkgroupShared);
        let sc_e = add_expr(&mut s, HirExprKind::Symbol(sc), u32_ty);
        let one = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(1)), u32_ty);
        let call = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![sc_e, one],
            },
            u32_ty,
        );
        let st = add_stmt(&mut s, HirStmtKind::Expr(call));
        add_main(&mut s, vec![st], false);

        let (out, diags) = run_lower(s, true);
        assert!(!diags.has_errors());
        assert_eq!(out.symbols.symbols.get(sc).ty, u32_ty);
    }

    #[test]
    fn dynamic_index_with_call_is_captured_once_on_whole_vector_write() {
        let mut s = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        let u32_ty = s.types.intern(Type::Scalar(ScalarTy::U32));
        let uvec2_ty = s.types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Two,
        });
        let arr_ty = s.types.intern(Type::Array {
            elem: uvec2_ty,
            size: ArraySize::Constant(4),
            stride: Some(8),
        });
        let lights = add_symbol(&mut s, "lights", arr_ty, SymbolKind::WorkgroupShared);
        let v_sym = add_symbol(&mut s, "v", uvec2_ty, SymbolKind::Local);

        let zero = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(0)), u32_ty);
        let one = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(1)), u32_ty);
        let l1 = add_expr(&mut s, HirExprKind::Symbol(lights), arr_ty);
        let l1_0 = add_expr(
            &mut s,
            HirExprKind::Index {
                base: l1,
                index: zero,
            },
            uvec2_ty,
        );
        let l1_0x = add_expr(
            &mut s,
            HirExprKind::Swizzle {
                base: l1_0,
                indices: [0, 0, 0, 0],
                len: 1,
            },
            u32_ty,
        );
        let c_atom = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![l1_0x, one],
            },
            u32_ty,
        );
        let st1 = add_stmt(&mut s, HirStmtKind::Expr(c_atom));

        let return_idx = add_stmt(&mut s, HirStmtKind::Return(Some(one)));
        let get_idx_fn = add_fn(
            &mut s,
            "get_idx",
            Vec::new(),
            u32_ty,
            vec![return_idx],
            true,
        );
        let get_idx = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::User(get_idx_fn),
                args: Vec::new(),
            },
            u32_ty,
        );
        let l2 = add_expr(&mut s, HirExprKind::Symbol(lights), arr_ty);
        let l2_k = add_expr(
            &mut s,
            HirExprKind::Index {
                base: l2,
                index: get_idx,
            },
            uvec2_ty,
        );
        let v_e = add_expr(&mut s, HirExprKind::Symbol(v_sym), uvec2_ty);
        let assign = add_expr(
            &mut s,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: l2_k,
                rhs: v_e,
            },
            uvec2_ty,
        );
        let st2 = add_stmt(&mut s, HirStmtKind::Expr(assign));

        let fid = add_main(&mut s, vec![st1, st2], true);
        let (out, diags) = run_lower(s, true);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        assert_eq!(count_calls_to_function(&out, fid, get_idx_fn), 1);
    }

    #[test]
    fn volatile_index_is_captured_before_reuse() {
        let mut s = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        let u32_ty = s.types.scalar(ScalarTy::U32);
        let index_sym = add_symbol(&mut s, "index", u32_ty, SymbolKind::Local);
        let index = add_expr(&mut s, HirExprKind::Symbol(index_sym), u32_ty);
        let upgraded = BTreeMap::new();
        let mut diags = DiagnosticBag::default();
        let mut rewriter = AtomicRewriter {
            stage: &mut s,
            upgraded_globals: &upgraded,
            upgraded_members: &upgraded,
            temp_counter: 0,
            max_expr_depth: 256,
            diags: &mut diags,
        };
        let mut hoisted = Vec::new();
        let mut prefix = Vec::new();

        let plain = rewriter.rewrite_index_expr(index, true, &mut hoisted, &mut prefix, 0);
        assert_eq!(plain, index);
        assert!(hoisted.is_empty());
        assert!(prefix.is_empty());

        rewriter
            .stage
            .symbols
            .symbols
            .get_mut(index_sym)
            .memory
            .volatile = true;
        let captured = rewriter.rewrite_index_expr(index, true, &mut hoisted, &mut prefix, 0);
        assert_eq!(hoisted.len(), 1);
        assert_eq!(prefix.len(), 1);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let HirExprKind::Symbol(temp) = s.exprs.get(captured).kind else {
            panic!("expected an index temporary");
        };
        assert_ne!(temp, index_sym);
        assert!(matches!(
            s.stmts.get(hoisted[0]).kind,
            HirStmtKind::LocalDecl { symbol, init: None } if symbol == temp
        ));
        let HirExprKind::Assign {
            op: AssignOp::Assign,
            lhs,
            rhs,
        } = s.exprs.get(prefix[0]).kind
        else {
            panic!("expected a single capture assignment");
        };
        assert_eq!(rhs, index);
        assert!(matches!(s.exprs.get(lhs).kind, HirExprKind::Symbol(sym) if sym == temp));
    }

    #[test]
    fn inout_param_with_split_vector_spills_through_temp_local() {
        let mut s = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        let void_ty = s.types.intern(Type::Void);
        let i32_ty = s.types.intern(Type::Scalar(ScalarTy::I32));
        let ivec2_ty = s.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });

        let sums = add_symbol(&mut s, "sums", ivec2_ty, SymbolKind::WorkgroupShared);
        let param_sym = add_symbol(
            &mut s,
            "p",
            ivec2_ty,
            SymbolKind::Param {
                dir: ParamDir::InOut,
            },
        );
        let bump_fid = add_fn(
            &mut s,
            "bump",
            vec![(param_sym, ParamDir::InOut)],
            void_ty,
            Vec::new(),
            true,
        );

        let sums_e1 = add_expr(&mut s, HirExprKind::Symbol(sums), ivec2_ty);
        let sums_x = add_expr(
            &mut s,
            HirExprKind::Swizzle {
                base: sums_e1,
                indices: [0, 0, 0, 0],
                len: 1,
            },
            i32_ty,
        );
        let one = add_expr(&mut s, HirExprKind::Const(ConstValue::I32(1)), i32_ty);
        let c_atom = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![sums_x, one],
            },
            i32_ty,
        );
        let st1 = add_stmt(&mut s, HirStmtKind::Expr(c_atom));

        let sums_e2 = add_expr(&mut s, HirExprKind::Symbol(sums), ivec2_ty);
        let c_bump = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::User(bump_fid),
                args: vec![sums_e2],
            },
            void_ty,
        );
        let st2 = add_stmt(&mut s, HirStmtKind::Expr(c_bump));

        let main_fid = add_main(&mut s, vec![st1, st2], true);
        let (out, diags) = run_lower(s, true);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let body = &out.functions.get(main_fid).body;
        // Temp local hoisted before Sequence(copy-in, bump(tmp), copy-out[0], copy-out[1]).
        assert!(body.len() >= 3);
        let HirStmtKind::Expr(seq_id) = &out.stmts.get(*body.last().unwrap()).kind else {
            panic!("expected sequence expr stmt");
        };
        let HirExprKind::Sequence(items) = &out.exprs.get(*seq_id).kind else {
            panic!("expected sequence for inout spill");
        };
        assert_eq!(items.len(), 4);
        assert!(matches!(
            out.exprs.get(items[1]).kind,
            HirExprKind::Call {
                target: CallTarget::User(f),
                ..
            } if f == bump_fid
        ));
    }

    #[test]
    fn dynamic_index_on_split_vector_swizzle_assign_and_atomic_validate_in_naga() {
        let src = r#"#version 450
layout(local_size_x = 1) in;
layout(std430, binding = 0) buffer B { uvec4 v; uint out_val; } b;
void main() {
    uint i = gl_LocalInvocationIndex;
    uint a = atomicAdd(b.v.xy[i], 1u);
    uint c = atomicAdd(b.v.wzy[i], 2u);
    b.v.xy[i] = 5u;
    b.v.zw[i] = 6u;
    b.v.wzy[i] = 7u;
    b.v.wzy[i] += 2u;
    b.v.xy[i]++;
    b.out_val = a + c + b.v.wzy[i];
}
"#;
        let mut env = Environment::default();
        env.buffers.split_atomic_vectors = true;
        compile_and_validate_stages(
            &[stage_src(StageKind::Compute, "atomic_swizzle_idx.csh", src)],
            &env,
            &Limits::default(),
            BackendCheckOpts::default(),
        );
    }

    #[test]
    fn non_contiguous_swizzle_dynamic_index_with_call_captures_once() {
        let mut s = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        let u32_ty = s.types.intern(Type::Scalar(ScalarTy::U32));
        let uvec4_ty = s.types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Four,
        });
        let sums = add_symbol(&mut s, "sums", uvec4_ty, SymbolKind::WorkgroupShared);
        let one = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(1)), u32_ty);
        let five = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(5)), u32_ty);

        let s_e1 = add_expr(&mut s, HirExprKind::Symbol(sums), uvec4_ty);
        let s_x = add_expr(
            &mut s,
            HirExprKind::Swizzle {
                base: s_e1,
                indices: [0, 0, 0, 0],
                len: 1,
            },
            u32_ty,
        );
        let c_atom = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![s_x, one],
            },
            u32_ty,
        );
        let st1 = add_stmt(&mut s, HirStmtKind::Expr(c_atom));

        // sums.wzy[get_idx()] = 5u;
        let s_e2 = add_expr(&mut s, HirExprKind::Symbol(sums), uvec4_ty);
        let uvec3_ty = s.types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Three,
        });
        let s_wzy = add_expr(
            &mut s,
            HirExprKind::Swizzle {
                base: s_e2,
                indices: [3, 2, 1, 0],
                len: 3,
            },
            uvec3_ty,
        );
        let return_idx = add_stmt(&mut s, HirStmtKind::Return(Some(one)));
        let get_idx_fn = add_fn(
            &mut s,
            "get_idx",
            Vec::new(),
            u32_ty,
            vec![return_idx],
            true,
        );
        let get_idx = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::User(get_idx_fn),
                args: Vec::new(),
            },
            u32_ty,
        );
        let s_wzy_i = add_expr(
            &mut s,
            HirExprKind::Index {
                base: s_wzy,
                index: get_idx,
            },
            u32_ty,
        );
        let assign = add_expr(
            &mut s,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: s_wzy_i,
                rhs: five,
            },
            u32_ty,
        );
        let st2 = add_stmt(&mut s, HirStmtKind::Expr(assign));

        let fid = add_main(&mut s, vec![st1, st2], true);
        let (out, diags) = run_lower(s, true);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        assert_eq!(count_calls_to_function(&out, fid, get_idx_fn), 1);
    }

    #[test]
    fn discovery_and_rewrite_share_a_depth_diagnostic() {
        let mut s = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        s.source_map = make_source_map("deep_blocks.csh", &[(0, 64, 7, 1)]);
        let u32_ty = s.types.intern(Type::Scalar(ScalarTy::U32));
        let sc = add_symbol(&mut s, "sc", u32_ty, SymbolKind::WorkgroupShared);
        let sc_e = add_expr_at(&mut s, HirExprKind::Symbol(sc), u32_ty, Span::new(10, 12));
        let one = add_expr_at(
            &mut s,
            HirExprKind::Const(ConstValue::U32(1)),
            u32_ty,
            Span::new(14, 15),
        );
        let call = add_expr_at(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![sc_e, one],
            },
            u32_ty,
            Span::new(0, 16),
        );
        let atomic_stmt = add_stmt_at(&mut s, HirStmtKind::Expr(call), Span::new(0, 16));
        let mut cur = atomic_stmt;
        for _ in 0..270 {
            cur = add_stmt_at(&mut s, HirStmtKind::Block(vec![cur]), Span::new(0, 16));
        }
        add_main(&mut s, vec![atomic_stmt, cur], true);

        let (out, diags) = run_lower(s, true);
        assert_eq!(
            out.types.get(out.symbols.symbols.get(sc).ty),
            &Type::Atomic(ScalarTy::U32)
        );
        assert!(diags.has_errors());
        let [diag] = diags.as_slice() else {
            panic!("expected one depth diagnostic, got {:?}", diags.as_slice());
        };
        assert_eq!(diag.code, DiagCode::ParseDepthExceeded);
        assert_eq!(
            diag.message,
            "nesting depth exceeded during atomic target discovery"
        );
        assert_eq!(diag.file, "deep_blocks.csh");
        assert_eq!(diag.line, 7);
        assert_eq!(diag.column, 1);
        assert_eq!(diag.span, Some(Span::new(0, 16)));
    }

    #[test]
    fn type_depth_overflow_during_upgrade_emits_diagnostic() {
        let mut s = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        s.source_map = make_source_map("deep_type.csh", &[(0, 64, 12, 1)]);
        let u32_ty = s.types.intern(Type::Scalar(ScalarTy::U32));
        let mut arr_ty = u32_ty;
        for _ in 0..36 {
            arr_ty = s.types.intern(Type::Array {
                elem: arr_ty,
                size: ArraySize::Constant(1),
                stride: Some(4),
            });
        }
        let sc = add_symbol_at(
            &mut s,
            "deep",
            arr_ty,
            SymbolKind::WorkgroupShared,
            Span::new(4, 8),
        );
        let zero = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(0)), u32_ty);
        let one = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(1)), u32_ty);
        let mut cur = add_expr(&mut s, HirExprKind::Symbol(sc), arr_ty);
        let mut cur_ty = arr_ty;
        for _ in 0..36 {
            let Type::Array { elem, .. } = s.types.get(cur_ty) else {
                panic!("expected array");
            };
            cur_ty = *elem;
            cur = add_expr(
                &mut s,
                HirExprKind::Index {
                    base: cur,
                    index: zero,
                },
                cur_ty,
            );
        }
        let call = add_expr_at(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![cur, one],
            },
            u32_ty,
            Span::new(5, 25),
        );
        let st = add_stmt_at(&mut s, HirStmtKind::Expr(call), Span::new(5, 25));
        add_main(&mut s, vec![st], true);

        let (_out, diags) = run_lower(s, true);
        assert!(diags.has_errors());
        let diag = diags
            .as_slice()
            .iter()
            .find(|d| d.code == DiagCode::TypeDepthExceeded)
            .unwrap_or_else(|| panic!("expected TypeDepthExceeded, got {:?}", diags.as_slice()));
        assert_eq!(diag.file, "deep_type.csh");
        assert_eq!(diag.line, 12);
        assert_eq!(diag.column, 5);
        assert_eq!(diag.span, Some(Span::new(4, 8)));
    }

    #[test]
    fn out_of_range_const_index_on_split_vector_swizzle_emits_error_with_location() {
        let mut s = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        s.source_map = make_source_map("bad_swizzle_idx.csh", &[(0, 64, 9, 1)]);
        let u32_ty = s.types.intern(Type::Scalar(ScalarTy::U32));
        let uvec4_ty = s.types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Four,
        });
        let uvec2_ty = s.types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Two,
        });
        let sums = add_symbol(&mut s, "sums", uvec4_ty, SymbolKind::WorkgroupShared);
        let one = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(1)), u32_ty);
        let five = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(5)), u32_ty);
        let s_e1 = add_expr(&mut s, HirExprKind::Symbol(sums), uvec4_ty);
        let s_x = add_expr(
            &mut s,
            HirExprKind::Swizzle {
                base: s_e1,
                indices: [0, 0, 0, 0],
                len: 1,
            },
            u32_ty,
        );
        let c_atom = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![s_x, one],
            },
            u32_ty,
        );
        let st1 = add_stmt(&mut s, HirStmtKind::Expr(c_atom));

        // sums.xy[5u] = 1u;
        let s_e2 = add_expr(&mut s, HirExprKind::Symbol(sums), uvec4_ty);
        let s_xy = add_expr_at(
            &mut s,
            HirExprKind::Swizzle {
                base: s_e2,
                indices: [0, 1, 0, 0],
                len: 2,
            },
            uvec2_ty,
            Span::new(2, 9),
        );
        let s_xy_5 = add_expr_at(
            &mut s,
            HirExprKind::Index {
                base: s_xy,
                index: five,
            },
            u32_ty,
            Span::new(2, 13),
        );
        let assign = add_expr_at(
            &mut s,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: s_xy_5,
                rhs: one,
            },
            u32_ty,
            Span::new(2, 18),
        );
        let st2 = add_stmt_at(&mut s, HirStmtKind::Expr(assign), Span::new(2, 18));

        add_main(&mut s, vec![st1, st2], true);
        let (_out, diags) = run_lower(s, true);
        assert!(diags.has_errors());
        let diag = diags
            .as_slice()
            .iter()
            .find(|d| d.code == DiagCode::InvalidSwizzle)
            .unwrap_or_else(|| panic!("expected InvalidSwizzle, got {:?}", diags.as_slice()));
        assert_eq!(diag.file, "bad_swizzle_idx.csh");
        assert_eq!(diag.line, 9);
        assert_eq!(diag.column, 3);
        assert_eq!(diag.span, Some(Span::new(2, 13)));
    }

    #[test]
    fn prior_stage_error_skips_atomic_lowering() {
        let mut s = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        let u32_ty = s.types.intern(Type::Scalar(ScalarTy::U32));
        let sc = add_symbol(&mut s, "sc", u32_ty, SymbolKind::WorkgroupShared);
        let sc_e = add_expr(&mut s, HirExprKind::Symbol(sc), u32_ty);
        let one = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(1)), u32_ty);
        let call = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![sc_e, one],
            },
            u32_ty,
        );
        let st = add_stmt(&mut s, HirStmtKind::Expr(call));
        add_main(&mut s, vec![st], true);
        s.diagnostics.push(Diagnostic::new(
            Severity::Error,
            DiagCode::TypeMismatch,
            Some(StageKind::Compute),
            None,
            None,
            "prior sema error",
        ));

        let (out, diags) = run_lower(s, true);
        assert!(!diags.has_errors());
        assert_eq!(out.symbols.symbols.get(sc).ty, u32_ty);
    }

    #[test]
    fn runtime_array_atomic_write_in_expr_emits_runtime_array_error() {
        let mut s = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        s.source_map = make_source_map("runtime_write_expr.csh", &[(0, 64, 11, 1)]);
        let u32_ty = s.types.scalar(ScalarTy::U32);
        let dyn_arr_ty = s.types.intern(Type::Array {
            elem: u32_ty,
            size: ArraySize::Runtime,
            stride: Some(4),
        });
        let block_ty = s.types.intern(Type::Struct(StructDef {
            name: Some("B".to_owned()),
            fields: vec![make_field("dyn_arr", dyn_arr_ty, Some(0))],
            layout: Some(LayoutRule::Std430),
            size: 4,
            align: 4,
            is_interface_block: true,
        }));
        let block_sym = add_global(
            &mut s,
            "b",
            block_ty,
            SymbolKind::StorageBlock {
                block_name: "B".to_owned(),
            },
        );
        let zero = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(0)), u32_ty);
        let one = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(1)), u32_ty);
        let b_ref1 = add_expr(&mut s, HirExprKind::Symbol(block_sym), block_ty);
        let arr_ref1 = add_expr(
            &mut s,
            HirExprKind::Field {
                base: b_ref1,
                field_index: 0,
            },
            dyn_arr_ty,
        );
        let elem0 = add_expr(
            &mut s,
            HirExprKind::Index {
                base: arr_ref1,
                index: zero,
            },
            u32_ty,
        );
        let atom_call = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![elem0, one],
            },
            u32_ty,
        );
        let st1 = add_stmt(&mut s, HirStmtKind::Expr(atom_call));

        // Expression-context whole runtime-array write via Sequence((b.dyn_arr = zero), 0u).
        let b_ref2 = add_expr_at(
            &mut s,
            HirExprKind::Symbol(block_sym),
            block_ty,
            Span::new(4, 5),
        );
        let arr_lhs = add_expr_at(
            &mut s,
            HirExprKind::Field {
                base: b_ref2,
                field_index: 0,
            },
            dyn_arr_ty,
            Span::new(4, 13),
        );
        let arr_rhs = add_expr_at(
            &mut s,
            HirExprKind::ZeroValue,
            dyn_arr_ty,
            Span::new(16, 25),
        );
        let assign_expr = add_expr_at(
            &mut s,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: arr_lhs,
                rhs: arr_rhs,
            },
            dyn_arr_ty,
            Span::new(4, 25),
        );
        let seq = add_expr_at(
            &mut s,
            HirExprKind::Sequence(vec![assign_expr, zero]),
            u32_ty,
            Span::new(4, 25),
        );
        let st2 = add_stmt_at(&mut s, HirStmtKind::Expr(seq), Span::new(4, 25));

        add_main(&mut s, vec![st1, st2], true);
        let (_out, diags) = run_lower(s, true);
        assert_eq!(diags.as_slice().len(), 1, "{:?}", diags.as_slice());
        let diag = &diags.as_slice()[0];
        assert_eq!(diag.code, DiagCode::UnsupportedFeature);
        assert_eq!(
            diag.message,
            "cannot assign to a whole runtime-sized array containing atomics"
        );
        assert_eq!(diag.file, "runtime_write_expr.csh");
        assert_eq!(diag.line, 11);
        assert_eq!(diag.column, 5);
        assert_eq!(diag.span, Some(Span::new(4, 25)));
    }

    #[test]
    fn discovery_handles_shared_expr_dag_without_exponential_blowup() {
        let mut s = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        let u32_ty = s.types.scalar(ScalarTy::U32);
        let sc = add_symbol(&mut s, "sc", u32_ty, SymbolKind::WorkgroupShared);
        let sc_e = add_expr(&mut s, HirExprKind::Symbol(sc), u32_ty);
        let one = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(1)), u32_ty);
        let mut cur = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![sc_e, one],
            },
            u32_ty,
        );
        for _ in 0..32 {
            cur = add_expr(
                &mut s,
                HirExprKind::Binary {
                    op: BinaryOp::Add,
                    lhs: cur,
                    rhs: cur,
                },
                u32_ty,
            );
        }
        let st = add_stmt(&mut s, HirStmtKind::Expr(cur));
        add_main(&mut s, vec![st], true);

        let mut targets = BTreeMap::new();
        let mut diags = DiagnosticBag::default();
        collect_stage_atomic_targets(&s, true, 256, &mut targets, &mut diags);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert!(targets.contains_key(&sc));
    }

    #[test]
    fn discovery_reports_hir_cycle_with_location() {
        let mut s = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        s.source_map = make_source_map("cycle.csh", &[(0, 32, 3, 1)]);
        let u32_ty = s.types.scalar(ScalarTy::U32);
        let placeholder = add_expr_at(
            &mut s,
            HirExprKind::Const(ConstValue::U32(0)),
            u32_ty,
            Span::new(2, 6),
        );
        s.exprs.get_mut(placeholder).kind = HirExprKind::Unary {
            op: UnaryOp::BitNot,
            operand: placeholder,
        };
        let st = add_stmt_at(&mut s, HirStmtKind::Expr(placeholder), Span::new(2, 6));
        add_main(&mut s, vec![st], true);

        let mut targets = BTreeMap::new();
        let mut diags = DiagnosticBag::default();
        collect_stage_atomic_targets(&s, true, 256, &mut targets, &mut diags);
        assert!(diags.has_errors());
        let diag = diags
            .as_slice()
            .iter()
            .find(|d| d.code == DiagCode::InternalError && d.message.contains("cycle"))
            .unwrap_or_else(|| panic!("expected cycle InternalError, got {:?}", diags.as_slice()));
        assert_eq!(
            diag.message,
            "atomic target discovery: cycle detected in HIR graph"
        );
        assert_eq!(diag.file, "cycle.csh");
        assert_eq!(diag.line, 3);
        assert_eq!(diag.column, 3);
        assert_eq!(diag.span, Some(Span::new(2, 6)));

        s.exprs.get_mut(placeholder).span = Span::SYNTHETIC;
        let mut diags = DiagnosticBag::default();
        collect_stage_atomic_targets(&s, true, 256, &mut targets, &mut diags);
        let [diag] = diags.as_slice() else {
            panic!("expected one cycle diagnostic, got {:?}", diags.as_slice());
        };
        assert_eq!(diag.code, DiagCode::InternalError);
        assert_eq!(diag.file, "cycle.csh");
        assert_eq!(diag.line, 0);
        assert_eq!(diag.column, 0);
        assert_eq!(diag.span, None);
    }

    #[test]
    fn row_major_matrix_array_field_beside_atomic_uses_propagated_matrix_layout() {
        let mut s = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        let u32_ty = s.types.scalar(ScalarTy::U32);
        let uvec4_ty = s.types.vec(ScalarTy::U32, VecSize::Four);
        let mat2x3_ty = s.types.mat(ScalarTy::F32, VecSize::Two, VecSize::Three);
        let mats_ty = s.types.intern(Type::Array {
            elem: mat2x3_ty,
            size: ArraySize::Constant(2),
            stride: None,
        });
        let mut mats_field = make_field("mats", mats_ty, Some(8));
        mats_field.row_major = true;
        mats_field.matrix_stride = Some(8);
        let buf_ty = s.types.intern(Type::Struct(StructDef {
            name: Some("Buf".to_owned()),
            fields: vec![
                make_field("head", u32_ty, Some(0)),
                mats_field,
                make_field("v", uvec4_ty, Some(64)),
            ],
            layout: Some(LayoutRule::Std430),
            size: 80,
            align: 16,
            is_interface_block: true,
        }));
        let block_sym = add_global(
            &mut s,
            "buf",
            buf_ty,
            SymbolKind::StorageBlock {
                block_name: "Buf".to_owned(),
            },
        );

        let b_ref = add_expr(&mut s, HirExprKind::Symbol(block_sym), buf_ty);
        let v_ref = add_expr(
            &mut s,
            HirExprKind::Field {
                base: b_ref,
                field_index: 2,
            },
            uvec4_ty,
        );
        let v_x = add_expr(
            &mut s,
            HirExprKind::Swizzle {
                base: v_ref,
                indices: [0, 0, 0, 0],
                len: 1,
            },
            u32_ty,
        );
        let one = add_expr(&mut s, HirExprKind::Const(ConstValue::U32(1)), u32_ty);
        let atom = add_expr(
            &mut s,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![v_x, one],
            },
            u32_ty,
        );
        let st = add_stmt(&mut s, HirStmtKind::Expr(atom));
        add_main(&mut s, vec![st], true);

        let (out, diags) = run_lower(s, true);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let upgraded_ty = out.symbols.symbols.get(block_sym).ty;
        let Type::Struct(def) = out.types.get(upgraded_ty) else {
            panic!("expected upgraded struct");
        };
        // Row-major mat2x3[2] with matrix_stride=8 is 48B (8..56, align 8); split uvec4 at 64 needs an 8B pad at 56.
        assert_eq!(def.fields.len(), 4);
        assert_eq!(def.fields[0].name, "head");
        assert_eq!(def.fields[0].offset, Some(0));
        assert_eq!(def.fields[1].name, "mats");
        assert_eq!(def.fields[1].offset, Some(8));
        assert_eq!(def.fields[2].name, "_atomic_pad_0");
        assert_eq!(def.fields[2].offset, Some(56));
        assert_eq!(def.fields[3].name, "v");
        assert_eq!(def.fields[3].offset, Some(64));
        assert!(def.fields[3].is_atomic);
    }
}
