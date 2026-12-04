use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{AssignOp, BinaryOp, ParamDir, UnaryOp};
use crate::diag::{DiagCode, DiagnosticBag};
use crate::env::{
    AlphaTestSpec, CompareOp, CompatMatrixMode, Environment, OutputPostProcess, ValueTy,
};
use crate::hir::{
    CallTarget, Coercion, EntryBinding, EntryIoSlot, HirExprId, HirExprKind, HirFuncId, HirStmtId,
    HirStmtKind, StageEntryInterface, TypedProgram, TypedStage,
};
use crate::hir_walk::{
    HirStmtChild, HirStmtChildMut, HirVisitor, HirWalkError, ReachableRoots, SymbolUseScope,
    VisitControl, VisitOpts, close_reachable_func_ids, collect_callees_with_opts, expr_root_access,
    expr_root_symbol, find_authored_symbol_use_span, for_each_expr_child,
    for_each_expr_write_target, for_each_stmt_child_item, map_stmt_child_items,
    visit_reachable_functions_with_opts, visit_stmts_with_opts,
};
use crate::limits::Limits;
use crate::lower::builtins::{BuiltinLowerCache, check_late_builtin_call};
use crate::lower::hir_build::{BlockMemberRewrite, HirBuilder, SubgroupLaneMask};
use crate::parse::{parse_expr_snippet, parse_stmts_snippet};
use crate::result::{
    OutputReflection, ProgramReflection, UsedResources, VaryingReflection, VertexInputReflection,
};
use crate::sema::check::{
    HostSnippetContext, HostSnippetExpr, check_host_snippet_expr, check_host_snippet_stmts,
};
use crate::sema::const_eval::{ConstEvalCtx, eval_hir_const_u32, try_eval_hir_const_with_limits};
use crate::sema::expr::TypeCheckError;
use crate::sema::reachability::analyze_stage_reachability;
use crate::span::Span;
use crate::stage::StageKind;
use crate::sym::{BuiltinFn, BuiltinVar, ConstValue, SymbolId, SymbolKind};
use crate::types::{
    ArraySize, Interpolation, LayoutRule, Sampling, ScalarTy, Type, TypeArena, TypeEqOpts, TypeId,
    VecSize,
};

const MAX_WALK_DEPTH: usize = 512;

#[inline]
fn loc_within_limit(loc: u32, limit: u32) -> bool {
    // u32::MAX denotes an unbounded 32-bit location space, where location u32::MAX itself fits.
    limit == u32::MAX || loc < limit
}

pub(crate) fn lower_stage_wrappers(
    program: &mut TypedProgram,
    reflection: &mut ProgramReflection,
    _used: &mut UsedResources,
    builtin_caches: &mut BTreeMap<StageKind, BuiltinLowerCache>,
    env: &Environment,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> BTreeMap<StageKind, StageEntryInterface> {
    for stage in program.stages.values_mut() {
        HirBuilder::new(stage).normalize_block_members(BlockMemberRewrite::Interface);
        lower_row_major_blocks(stage, diags);
    }

    let mut entries = BTreeMap::new();

    if program.stages.contains_key(&StageKind::Vertex)
        || program.stages.contains_key(&StageKind::Fragment)
    {
        let varying_plan = plan_and_wire_varyings(program, reflection, env, limits, diags);
        if let Some(vs) = program.stages.get_mut(&StageKind::Vertex) {
            let cache = builtin_caches.entry(StageKind::Vertex).or_default();
            let iface =
                lower_vertex_stage(vs, &varying_plan, reflection, cache, env, limits, diags);
            entries.insert(StageKind::Vertex, iface);
        }
        if let Some(fs) = program.stages.get_mut(&StageKind::Fragment) {
            let cache = builtin_caches.entry(StageKind::Fragment).or_default();
            let iface =
                lower_fragment_stage(fs, &varying_plan, reflection, cache, env, limits, diags);
            entries.insert(StageKind::Fragment, iface);
        }
    }

    if let Some(cs) = program.stages.get_mut(&StageKind::Compute) {
        let iface = lower_compute_stage(cs, diags);
        entries.insert(StageKind::Compute, iface);
    }

    entries
}

#[allow(clippy::too_many_arguments)]
fn import_type_or_error(
    src: &TypeArena,
    dst: &mut TypeArena,
    ty: TypeId,
    cache: &mut BTreeMap<TypeId, TypeId>,
    max_depth: usize,
    stage: &TypedStage,
    span: Option<Span>,
    diags: &mut DiagnosticBag,
) -> TypeId {
    match dst.import_from(src, ty, cache, max_depth) {
        Ok(mapped) => mapped,
        Err(()) => {
            diags.stage_error(
                stage,
                DiagCode::TypeDepthExceeded,
                span,
                "type nesting depth exceeded while copying reflection type",
            );
            dst.intern(Type::Void)
        }
    }
}

struct StageUsage {
    symbols: BTreeSet<SymbolId>,
    needs_subgroup_invocation_id: bool,
}

fn hoist_global_inits(stage: &mut TypedStage, out_stmts: &mut Vec<HirStmtId>) {
    let span = Span::SYNTHETIC;
    let global_inits = std::mem::take(&mut stage.global_inits);
    for (sym_id, init_expr) in global_inits {
        let mut b = HirBuilder::new(stage);
        let lhs = b.sym(sym_id, span);
        out_stmts.push(b.assign_stmt(lhs, init_expr, span));
    }
}

fn wire_direct_builtins(
    stage: &mut TypedStage,
    used: &BTreeSet<SymbolId>,
    builtins: &[(BuiltinVar, &str)],
    slots: &mut Vec<EntryIoSlot>,
) {
    for &(bv, bname) in builtins {
        if let Some(sym_id) = HirBuilder::new(stage).find_builtin(bv)
            && used.contains(&sym_id)
        {
            let ty = stage.symbols.symbols.get(sym_id).ty;
            HirBuilder::new(stage).ensure_global(sym_id);
            slots.push(EntryIoSlot {
                symbol: sym_id,
                name: bname.to_owned(),
                ty,
                binding: EntryBinding::BuiltIn(bv),
            });
        }
    }
}

fn collect_stage_usage(stage: &TypedStage, diags: &mut DiagnosticBag) -> StageUsage {
    struct StageUsageVisitor {
        symbols: BTreeSet<SymbolId>,
        needs_subgroup_invocation_id: bool,
    }

    impl HirVisitor for StageUsageVisitor {
        fn visit_expr(&mut self, stage: &TypedStage, id: HirExprId) -> VisitControl {
            match &stage.exprs.get(id).kind {
                HirExprKind::Symbol(sym) => {
                    self.symbols.insert(*sym);
                }
                HirExprKind::Call {
                    target:
                        CallTarget::Builtin(
                            BuiltinFn::SubgroupInverseBallot
                            | BuiltinFn::SubgroupBallotInclusiveBitCount
                            | BuiltinFn::SubgroupBallotExclusiveBitCount,
                        ),
                    ..
                } => {
                    self.needs_subgroup_invocation_id = true;
                }
                _ => {}
            }
            VisitControl::Continue
        }
    }

    let mut visitor = StageUsageVisitor {
        symbols: BTreeSet::new(),
        needs_subgroup_invocation_id: false,
    };
    if let Err(err) = visit_reachable_functions_with_opts(
        stage,
        ReachableRoots::FlaggedOrEntry,
        VisitOpts {
            dedup: true,
            visit_exprs: true,
            max_depth: Some(MAX_WALK_DEPTH),
        },
        &mut visitor,
    ) {
        err.report_for_stage(stage, Some("stage interface usage scan"), None, diags);
    }
    StageUsage {
        symbols: visitor.symbols,
        needs_subgroup_invocation_id: visitor.needs_subgroup_invocation_id,
    }
}

fn is_std140_like(layout: Option<LayoutRule>) -> bool {
    matches!(
        layout,
        Some(LayoutRule::Std140 | LayoutRule::Shared | LayoutRule::Packed)
    )
}

fn needs_two_lane_widening(
    scalar: ScalarTy,
    vec_len: VecSize,
    matrix_stride: Option<u32>,
    in_std140: bool,
) -> bool {
    scalar == ScalarTy::F32
        && vec_len == VecSize::Two
        && (matrix_stride == Some(16) || (matrix_stride.is_none() && in_std140))
}

pub(crate) fn type_needs_matrix_storage_lowering(
    ty: TypeId,
    inherited_rm: bool,
    matrix_stride: Option<u32>,
    in_std140: bool,
    types: &TypeArena,
    depth: usize,
) -> bool {
    if depth >= MAX_WALK_DEPTH {
        return false;
    }
    match types.get(ty) {
        Type::Matrix { scalar, rows, .. } => {
            inherited_rm || needs_two_lane_widening(*scalar, *rows, matrix_stride, in_std140)
        }
        Type::Array { elem, .. } => type_needs_matrix_storage_lowering(
            *elem,
            inherited_rm,
            matrix_stride,
            in_std140,
            types,
            depth + 1,
        ),
        Type::Struct(def) => {
            let struct_std140 = is_std140_like(def.layout) || (def.layout.is_none() && in_std140);
            def.fields.iter().any(|f| {
                // WARN(spec-reading): materialized block structs use exact per-field row_major flags rather than inheriting enclosing block qualifiers, GLSL 4.60 §4.4.5
                let child_rm = if def.layout.is_some() {
                    f.row_major
                } else {
                    f.row_major || inherited_rm
                };
                type_needs_matrix_storage_lowering(
                    f.ty,
                    child_rm,
                    f.matrix_stride,
                    struct_std140,
                    types,
                    depth + 1,
                )
            })
        }
        _ => false,
    }
}

fn transform_block_matrix_type(
    ty: TypeId,
    inherited_rm: bool,
    matrix_stride: Option<u32>,
    in_std140: bool,
    types: &mut TypeArena,
    depth: usize,
) -> TypeId {
    if depth >= MAX_WALK_DEPTH {
        return ty;
    }
    match types.get(ty).clone() {
        Type::Matrix { scalar, cols, rows } => {
            // WARN(spec-reading): std140/shared/packed 2-row col-major and 2-column row-major f32 matrices with 16-byte stride widen to 4-component stored columns to match Naga layout across all backends, GLSL 4.60 §7.6.2.2
            if inherited_rm {
                let stored_rows = if needs_two_lane_widening(scalar, cols, matrix_stride, in_std140)
                {
                    VecSize::Four
                } else {
                    cols
                };
                types.intern(Type::Matrix {
                    scalar,
                    cols: rows,
                    rows: stored_rows,
                })
            } else if needs_two_lane_widening(scalar, rows, matrix_stride, in_std140) {
                types.intern(Type::Matrix {
                    scalar,
                    cols,
                    rows: VecSize::Four,
                })
            } else {
                ty
            }
        }
        Type::Array { elem, size, stride } => {
            let new_elem = transform_block_matrix_type(
                elem,
                inherited_rm,
                matrix_stride,
                in_std140,
                types,
                depth + 1,
            );
            types.intern(Type::Array {
                elem: new_elem,
                size,
                stride,
            })
        }
        Type::Struct(mut def) => {
            let materialized = def.layout.is_some();
            let struct_std140 = is_std140_like(def.layout) || (def.layout.is_none() && in_std140);
            for field in &mut def.fields {
                let f_rm = if materialized {
                    field.row_major
                } else {
                    field.row_major || inherited_rm
                };
                field.ty = transform_block_matrix_type(
                    field.ty,
                    f_rm,
                    field.matrix_stride,
                    struct_std140,
                    types,
                    depth + 1,
                );
                field.row_major = false;
            }
            types.intern(Type::Struct(def))
        }
        _ => ty,
    }
}

enum PlaceStep {
    Field(u32, Span),
    Index(HirExprId, Span),
    Swizzle([u8; 4], u8),
}

#[derive(Clone)]
enum PureStep {
    Field(u32, TypeId, Span),
    IndexConst(u32, TypeId, Span),
    IndexLocal(SymbolId, TypeId, TypeId, Span),
}

#[derive(Clone)]
struct PurePlace {
    root_sym: SymbolId,
    root_ty: TypeId,
    root_span: Span,
    steps: Vec<PureStep>,
}

impl PurePlace {
    fn symbol(sym: SymbolId, ty: TypeId, span: Span) -> Self {
        Self {
            root_sym: sym,
            root_ty: ty,
            root_span: span,
            steps: Vec::new(),
        }
    }

    fn with_field(&self, field_index: u32, field_ty: TypeId, span: Span) -> Self {
        let mut next = self.clone();
        next.steps
            .push(PureStep::Field(field_index, field_ty, span));
        next
    }

    fn with_const_index(&self, index: u32, elem_ty: TypeId, span: Span) -> Self {
        let mut next = self.clone();
        next.steps.push(PureStep::IndexConst(index, elem_ty, span));
        next
    }
}

enum RmTail {
    Whole {
        orig_ty: TypeId,
        stored_ty: TypeId,
        in_rm: bool,
        in_std140: bool,
        matrix_stride: Option<u32>,
    },
    Col {
        orig_mat_ty: TypeId,
        stored_mat_ty: TypeId,
        is_row_major: bool,
        col_expr: HirExprId,
    },
    ColElem {
        orig_mat_ty: TypeId,
        stored_mat_ty: TypeId,
        is_row_major: bool,
        col_expr: HirExprId,
        row_expr: HirExprId,
    },
    ColSwizzle {
        orig_mat_ty: TypeId,
        stored_mat_ty: TypeId,
        is_row_major: bool,
        col_expr: HirExprId,
        indices: [u8; 4],
        len: u8,
    },
}

struct RmPlace {
    raw_prefix: HirExprId,
    tail: RmTail,
    span: Span,
}

enum PlaceAnalysis {
    NotRmBlock,
    NonRowMajorInRmBlock,
    RowMajor(RmPlace),
    Unsupported(Span, String),
}

struct RowMajorRewriter<'a> {
    stage: &'a mut TypedStage,
    diags: &'a mut DiagnosticBag,
    rm_blocks: BTreeMap<SymbolId, (TypeId, TypeId)>,
    depth_error_reported: bool,
    load_helpers: BTreeMap<(TypeId, TypeId, bool, bool, Option<u32>), HirFuncId>,
    get_col_helpers: BTreeMap<(TypeId, TypeId, bool), HirFuncId>,
    get_elem_helpers: BTreeMap<(TypeId, TypeId, bool), HirFuncId>,
    pending_locals: Vec<SymbolId>,
    temp_counter: u32,
    call_wrapper_counter: u32,
}

impl<'a> RowMajorRewriter<'a> {
    fn emit_error(&mut self, code: DiagCode, span: Span, msg: impl Into<String>) {
        self.diags.stage_error(self.stage, code, Some(span), msg);
    }

    fn emit_depth_exceeded(&mut self, span: Span) {
        if !self.depth_error_reported {
            self.depth_error_reported = true;
            self.emit_error(
                DiagCode::ParseDepthExceeded,
                span,
                "nesting depth exceeded during row_major matrix lowering",
            );
        }
    }

    fn register_helper(
        &mut self,
        name: String,
        params: Vec<(String, TypeId, ParamDir, SymbolId)>,
        ret_ty: TypeId,
        body: Vec<HirStmtId>,
    ) -> HirFuncId {
        let param_pairs: Vec<(SymbolId, ParamDir)> = params
            .into_iter()
            .map(|(_, _, dir, sym)| (sym, dir))
            .collect();
        match HirBuilder::new(self.stage).register_fn(
            name,
            param_pairs,
            ret_ty,
            body,
            false,
            Span::SYNTHETIC,
        ) {
            Ok(fid) => fid,
            Err(diag) => {
                self.diags.push(diag);
                HirFuncId::from_raw(0)
            }
        }
    }

    fn alloc_param(&mut self, name: &str, ty: TypeId, dir: ParamDir) -> SymbolId {
        HirBuilder::new(self.stage).param_with_dir(name, ty, dir, Span::SYNTHETIC)
    }

    fn ensure_u32_index(&mut self, idx: HirExprId, span: Span) -> HirExprId {
        let u32_ty = self.stage.types.scalar(ScalarTy::U32);
        let idx_ty = self.stage.exprs.get(idx).ty;
        match *self.stage.types.get(idx_ty) {
            Type::Scalar(ScalarTy::U32) => idx,
            Type::Scalar(ScalarTy::I32) => {
                HirBuilder::new(self.stage).coerce(idx, Coercion::IntToUintCast, u32_ty, span)
            }
            _ => idx,
        }
    }

    fn rewrite_stmts(&mut self, stmts: &[HirStmtId], depth: usize) {
        if depth >= MAX_WALK_DEPTH {
            let span = stmts
                .first()
                .map_or(Span::SYNTHETIC, |&sid| self.stage.stmts.get(sid).span);
            self.emit_depth_exceeded(span);
            return;
        }
        for &sid in stmts {
            self.rewrite_stmt(sid, depth + 1);
        }
    }

    fn rewrite_stmt(&mut self, stmt_id: HirStmtId, depth: usize) {
        if depth >= MAX_WALK_DEPTH {
            let span = self.stage.stmts.get(stmt_id).span;
            self.emit_depth_exceeded(span);
            return;
        }
        let mut kind = self.stage.stmts.get(stmt_id).kind.clone();
        map_stmt_child_items(&mut kind, &mut |child| match child {
            HirStmtChildMut::Expr(e) => self.rewrite_expr(*e, depth + 1),
            HirStmtChildMut::Stmt(s) => self.rewrite_stmt(*s, depth + 1),
        });
    }

    fn analyze_place(&mut self, expr_id: HirExprId, depth: usize) -> PlaceAnalysis {
        let mut steps: Vec<PlaceStep> = Vec::new();
        let mut cur = expr_id;
        let mut walk = 0usize;
        let root_blk = loop {
            if walk >= MAX_WALK_DEPTH {
                let span = self.stage.exprs.get(cur).span;
                self.emit_depth_exceeded(span);
                return PlaceAnalysis::NotRmBlock;
            }
            walk += 1;
            let e = self.stage.exprs.get(cur).clone();
            match e.kind {
                HirExprKind::Symbol(sym) => {
                    if self.rm_blocks.contains_key(&sym) {
                        break sym;
                    }
                    return PlaceAnalysis::NotRmBlock;
                }
                HirExprKind::Field { base, field_index } => {
                    steps.push(PlaceStep::Field(field_index, e.span));
                    cur = base;
                }
                HirExprKind::Index { base, index } => {
                    steps.push(PlaceStep::Index(index, e.span));
                    cur = base;
                }
                HirExprKind::Swizzle { base, indices, len } => {
                    steps.push(PlaceStep::Swizzle(indices, len));
                    cur = base;
                }
                _ => return PlaceAnalysis::NotRmBlock,
            }
        };

        steps.reverse();
        let (mut cur_orig, mut cur_stored) = self.rm_blocks[&root_blk];
        let mut in_rm = false;
        let mut in_std140 = false;
        let mut matrix_stride: Option<u32> = None;
        let root_span = self.stage.exprs.get(cur).span;
        let mut raw_prefix =
            HirBuilder::new(self.stage).expr(HirExprKind::Symbol(root_blk), cur_stored, root_span);

        let mut i = 0usize;
        while i < steps.len() {
            match &steps[i] {
                PlaceStep::Field(fidx, sp) => {
                    let (next_orig, next_in_rm, next_std140, next_stride) =
                        match self.stage.types.get(cur_orig) {
                            Type::Struct(def) => match def.fields.get(*fidx as usize) {
                                Some(f) => {
                                    let f_rm = if def.layout.is_some() {
                                        f.row_major
                                    } else {
                                        f.row_major || in_rm
                                    };
                                    let struct_std140 = is_std140_like(def.layout)
                                        || (def.layout.is_none() && in_std140);
                                    (f.ty, f_rm, struct_std140, f.matrix_stride)
                                }
                                None => {
                                    return PlaceAnalysis::Unsupported(
                                        *sp,
                                        "out-of-bounds field access in block with lowered matrices"
                                            .to_owned(),
                                    );
                                }
                            },
                            _ => {
                                return PlaceAnalysis::Unsupported(
                                    *sp,
                                    "field access on non-struct in block with lowered matrices"
                                        .to_owned(),
                                );
                            }
                        };
                    let next_stored = match self.stage.types.get(cur_stored) {
                        Type::Struct(def) => match def.fields.get(*fidx as usize) {
                            Some(f) => f.ty,
                            None => next_orig,
                        },
                        _ => next_orig,
                    };
                    in_rm = next_in_rm;
                    in_std140 = next_std140;
                    matrix_stride = next_stride;
                    cur_orig = next_orig;
                    cur_stored = next_stored;
                    raw_prefix = HirBuilder::new(self.stage).expr(
                        HirExprKind::Field {
                            base: raw_prefix,
                            field_index: *fidx,
                        },
                        cur_stored,
                        *sp,
                    );
                    i += 1;
                }
                PlaceStep::Index(idx_expr, sp) => {
                    let idx_expr = *idx_expr;
                    let sp = *sp;
                    match self.stage.types.get(cur_orig).clone() {
                        Type::Array {
                            elem: orig_elem, ..
                        } => {
                            self.rewrite_expr(idx_expr, depth + 1);
                            let stored_elem = match self.stage.types.get(cur_stored) {
                                Type::Array { elem, .. } => *elem,
                                _ => orig_elem,
                            };
                            cur_orig = orig_elem;
                            cur_stored = stored_elem;
                            raw_prefix = HirBuilder::new(self.stage).expr(
                                HirExprKind::Index {
                                    base: raw_prefix,
                                    index: idx_expr,
                                },
                                cur_stored,
                                sp,
                            );
                            i += 1;
                        }
                        Type::Matrix { scalar, rows, .. }
                            if in_rm
                                || needs_two_lane_widening(
                                    scalar,
                                    rows,
                                    matrix_stride,
                                    in_std140,
                                ) =>
                        {
                            self.rewrite_expr(idx_expr, depth + 1);
                            let col_expr = self.ensure_u32_index(idx_expr, sp);
                            let orig_mat_ty = cur_orig;
                            let stored_mat_ty = cur_stored;
                            let is_row_major = in_rm;
                            i += 1;
                            if i == steps.len() {
                                return PlaceAnalysis::RowMajor(RmPlace {
                                    raw_prefix,
                                    tail: RmTail::Col {
                                        orig_mat_ty,
                                        stored_mat_ty,
                                        is_row_major,
                                        col_expr,
                                    },
                                    span: self.stage.exprs.get(expr_id).span,
                                });
                            }
                            // Peel column element / swizzle chain.
                            match &steps[i] {
                                PlaceStep::Index(row_e, rsp) if i + 1 == steps.len() => {
                                    let row_e = *row_e;
                                    let rsp = *rsp;
                                    self.rewrite_expr(row_e, depth + 1);
                                    let row_expr = self.ensure_u32_index(row_e, rsp);
                                    return PlaceAnalysis::RowMajor(RmPlace {
                                        raw_prefix,
                                        tail: RmTail::ColElem {
                                            orig_mat_ty,
                                            stored_mat_ty,
                                            is_row_major,
                                            col_expr,
                                            row_expr,
                                        },
                                        span: self.stage.exprs.get(expr_id).span,
                                    });
                                }
                                PlaceStep::Swizzle(first_idx, first_len) => {
                                    let mut cur_idx = *first_idx;
                                    let mut cur_len = *first_len;
                                    let mut j = i + 1;
                                    while j < steps.len() {
                                        match &steps[j] {
                                            PlaceStep::Swizzle(next_idx, next_len) => {
                                                let mut composed = [0u8; 4];
                                                for k in 0..(*next_len as usize).min(4) {
                                                    let src = next_idx[k] as usize;
                                                    if src < cur_len as usize {
                                                        composed[k] = cur_idx[src];
                                                    }
                                                }
                                                cur_idx = composed;
                                                cur_len = *next_len;
                                                j += 1;
                                            }
                                            PlaceStep::Index(k_expr, ksp)
                                                if j + 1 == steps.len() =>
                                            {
                                                // Constant index into swizzled column -> scalar element.
                                                let k_expr = *k_expr;
                                                let ksp = *ksp;
                                                self.rewrite_expr(k_expr, depth + 1);
                                                if let HirExprKind::Const(cv) =
                                                    self.stage.exprs.get(k_expr).kind.clone()
                                                    && let Some(cidx) = cv.as_u32()
                                                    && (cidx as usize) < cur_len as usize
                                                {
                                                    let u32_ty = self
                                                        .stage
                                                        .types
                                                        .intern(Type::Scalar(ScalarTy::U32));
                                                    let row_expr = HirBuilder::new(self.stage)
                                                        .expr(
                                                            HirExprKind::Const(ConstValue::U32(
                                                                u32::from(cur_idx[cidx as usize]),
                                                            )),
                                                            u32_ty,
                                                            ksp,
                                                        );
                                                    return PlaceAnalysis::RowMajor(RmPlace {
                                                        raw_prefix,
                                                        tail: RmTail::ColElem {
                                                            orig_mat_ty,
                                                            stored_mat_ty,
                                                            is_row_major,
                                                            col_expr,
                                                            row_expr,
                                                        },
                                                        span: self.stage.exprs.get(expr_id).span,
                                                    });
                                                }
                                                return PlaceAnalysis::Unsupported(
                                                    ksp,
                                                    "dynamic index into swizzled column of a lowered block matrix is not supported".to_owned(),
                                                );
                                            }
                                            _ => {
                                                return PlaceAnalysis::Unsupported(
                                                    self.stage.exprs.get(expr_id).span,
                                                    "unsupported access path inside lowered block matrix".to_owned(),
                                                );
                                            }
                                        }
                                    }
                                    if cur_len == 1 {
                                        let u32_ty =
                                            self.stage.types.intern(Type::Scalar(ScalarTy::U32));
                                        let row_expr = HirBuilder::new(self.stage).expr(
                                            HirExprKind::Const(ConstValue::U32(u32::from(
                                                cur_idx[0],
                                            ))),
                                            u32_ty,
                                            sp,
                                        );
                                        return PlaceAnalysis::RowMajor(RmPlace {
                                            raw_prefix,
                                            tail: RmTail::ColElem {
                                                orig_mat_ty,
                                                stored_mat_ty,
                                                is_row_major,
                                                col_expr,
                                                row_expr,
                                            },
                                            span: self.stage.exprs.get(expr_id).span,
                                        });
                                    }
                                    return PlaceAnalysis::RowMajor(RmPlace {
                                        raw_prefix,
                                        tail: RmTail::ColSwizzle {
                                            orig_mat_ty,
                                            stored_mat_ty,
                                            is_row_major,
                                            col_expr,
                                            indices: cur_idx,
                                            len: cur_len,
                                        },
                                        span: self.stage.exprs.get(expr_id).span,
                                    });
                                }
                                _ => {
                                    return PlaceAnalysis::Unsupported(
                                        self.stage.exprs.get(expr_id).span,
                                        "unsupported access path inside lowered block matrix"
                                            .to_owned(),
                                    );
                                }
                            }
                        }
                        _ => {
                            // Indexing into a non-lowered matrix or vector inside a block that also has lowered matrix siblings.
                            return PlaceAnalysis::NonRowMajorInRmBlock;
                        }
                    }
                }
                PlaceStep::Swizzle(_, _) => {
                    return PlaceAnalysis::NonRowMajorInRmBlock;
                }
            }
        }

        if type_needs_matrix_storage_lowering(
            cur_orig,
            in_rm,
            matrix_stride,
            in_std140,
            &self.stage.types,
            0,
        ) {
            PlaceAnalysis::RowMajor(RmPlace {
                raw_prefix,
                tail: RmTail::Whole {
                    orig_ty: cur_orig,
                    stored_ty: cur_stored,
                    in_rm,
                    in_std140,
                    matrix_stride,
                },
                span: self.stage.exprs.get(expr_id).span,
            })
        } else {
            PlaceAnalysis::NonRowMajorInRmBlock
        }
    }

    fn update_non_rm_block_root_types(&mut self, expr_id: HirExprId, depth: usize) {
        if depth >= MAX_WALK_DEPTH {
            return;
        }
        let kind = self.stage.exprs.get(expr_id).kind.clone();
        match kind {
            HirExprKind::Symbol(sym) => {
                if let Some(&(_, stored_ty)) = self.rm_blocks.get(&sym) {
                    self.stage.exprs.get_mut(expr_id).ty = stored_ty;
                }
            }
            HirExprKind::Field { base, field_index } => {
                self.update_non_rm_block_root_types(base, depth + 1);
                let bty = self.stage.exprs.get(base).ty;
                if let Type::Struct(def) = self.stage.types.get(bty)
                    && let Some(f) = def.fields.get(field_index as usize)
                {
                    let fty = f.ty;
                    self.stage.exprs.get_mut(expr_id).ty = fty;
                }
            }
            HirExprKind::Index { base, index } => {
                self.update_non_rm_block_root_types(base, depth + 1);
                self.rewrite_expr(index, depth + 1);
                let bty = self.stage.exprs.get(base).ty;
                if let Type::Array { elem, .. } = *self.stage.types.get(bty) {
                    self.stage.exprs.get_mut(expr_id).ty = elem;
                }
            }
            HirExprKind::Swizzle { base, .. } => {
                self.update_non_rm_block_root_types(base, depth + 1);
            }
            _ => {}
        }
    }

    /// Build the HIR place expression for logical element `(col_expr, row_expr)` inside stored
    /// matrix `m_sym`: `m[row][col]` when `is_row_major`, `m[col][row]` when column-major.
    fn build_stored_mat_elem_place(
        &mut self,
        m_sym: SymbolId,
        stored_mat_ty: TypeId,
        col_expr: HirExprId,
        row_expr: HirExprId,
        is_row_major: bool,
        span: Span,
    ) -> HirExprId {
        let Type::Matrix {
            scalar,
            rows: stored_rows,
            ..
        } = *self.stage.types.get(stored_mat_ty)
        else {
            return HirBuilder::new(self.stage).expr(
                HirExprKind::Symbol(m_sym),
                stored_mat_ty,
                span,
            );
        };
        let s_ty = self.stage.types.intern(Type::Scalar(scalar));
        let stored_vec_ty = self.stage.types.intern(Type::Vector {
            scalar,
            size: stored_rows,
        });
        let (outer_idx, inner_idx) = if is_row_major {
            (row_expr, col_expr)
        } else {
            (col_expr, row_expr)
        };
        let mut b = HirBuilder::new(self.stage);
        let m_ref = b.expr(HirExprKind::Symbol(m_sym), stored_mat_ty, span);
        let vec_ref = b.expr(
            HirExprKind::Index {
                base: m_ref,
                index: outer_idx,
            },
            stored_vec_ty,
            span,
        );
        b.expr(
            HirExprKind::Index {
                base: vec_ref,
                index: inner_idx,
            },
            s_ty,
            span,
        )
    }

    fn convert_stored_to_logical(
        &mut self,
        raw_expr: HirExprId,
        orig_ty: TypeId,
        stored_ty: TypeId,
        in_rm: bool,
        in_std140: bool,
        matrix_stride: Option<u32>,
        span: Span,
    ) -> HirExprId {
        if orig_ty == stored_ty
            && !type_needs_matrix_storage_lowering(
                orig_ty,
                in_rm,
                matrix_stride,
                in_std140,
                &self.stage.types,
                0,
            )
        {
            return raw_expr;
        }
        match (
            self.stage.types.get(orig_ty).clone(),
            self.stage.types.get(stored_ty).clone(),
        ) {
            (
                Type::Matrix {
                    cols: orig_cols, ..
                },
                Type::Matrix {
                    rows: stored_rows, ..
                },
            ) if in_rm && orig_cols == stored_rows => HirBuilder::new(self.stage).expr(
                HirExprKind::Call {
                    target: CallTarget::Builtin(BuiltinFn::Transpose),
                    args: vec![raw_expr],
                },
                orig_ty,
                span,
            ),
            (Type::Matrix { .. }, _) | (Type::Array { .. }, _) | (Type::Struct(_), _) => {
                let helper = self.get_or_build_load_helper(
                    orig_ty,
                    stored_ty,
                    in_rm,
                    in_std140,
                    matrix_stride,
                );
                HirBuilder::new(self.stage).expr(
                    HirExprKind::Call {
                        target: CallTarget::User(helper),
                        args: vec![raw_expr],
                    },
                    orig_ty,
                    span,
                )
            }
            _ => raw_expr,
        }
    }

    fn get_or_build_load_helper(
        &mut self,
        orig_ty: TypeId,
        stored_ty: TypeId,
        in_rm: bool,
        in_std140: bool,
        matrix_stride: Option<u32>,
    ) -> HirFuncId {
        let key = (orig_ty, stored_ty, in_rm, in_std140, matrix_stride);
        if let Some(&fid) = self.load_helpers.get(&key) {
            return fid;
        }
        let span = Span::SYNTHETIC;
        let u32_ty = self.stage.types.intern(Type::Scalar(ScalarTy::U32));
        let raw_sym = self.alloc_param("raw", stored_ty, ParamDir::In);
        let composed = match (
            self.stage.types.get(orig_ty).clone(),
            self.stage.types.get(stored_ty).clone(),
        ) {
            (
                Type::Matrix { scalar, cols, rows },
                Type::Matrix {
                    rows: stored_rows, ..
                },
            ) => {
                let s_ty = self.stage.types.intern(Type::Scalar(scalar));
                let stored_vec_ty = self.stage.types.intern(Type::Vector {
                    scalar,
                    size: stored_rows,
                });
                let col_vec_ty = self.stage.types.intern(Type::Vector { scalar, size: rows });
                let mut col_exprs = Vec::with_capacity(cols.count() as usize);
                if !in_rm {
                    // Widened column-major matrix (e.g. matCx2 stored as matCx4): slice active lanes.
                    let mut indices = [0u8; 4];
                    for r in 0..rows.count() as usize {
                        indices[r] = r as u8;
                    }
                    for c in 0..cols.count() {
                        let base = HirBuilder::new(self.stage).expr(
                            HirExprKind::Symbol(raw_sym),
                            stored_ty,
                            span,
                        );
                        let c_idx = HirBuilder::new(self.stage).expr(
                            HirExprKind::Const(ConstValue::U32(c)),
                            u32_ty,
                            span,
                        );
                        let col_v = HirBuilder::new(self.stage).expr(
                            HirExprKind::Index { base, index: c_idx },
                            stored_vec_ty,
                            span,
                        );
                        col_exprs.push(HirBuilder::new(self.stage).expr(
                            HirExprKind::Swizzle {
                                base: col_v,
                                indices,
                                len: rows.count() as u8,
                            },
                            col_vec_ty,
                            span,
                        ));
                    }
                } else {
                    for c in 0..cols.count() {
                        let mut elems = Vec::with_capacity(rows.count() as usize);
                        for r in 0..rows.count() {
                            let base = HirBuilder::new(self.stage).expr(
                                HirExprKind::Symbol(raw_sym),
                                stored_ty,
                                span,
                            );
                            let r_idx = HirBuilder::new(self.stage).expr(
                                HirExprKind::Const(ConstValue::U32(r)),
                                u32_ty,
                                span,
                            );
                            let row_v = HirBuilder::new(self.stage).expr(
                                HirExprKind::Index { base, index: r_idx },
                                stored_vec_ty,
                                span,
                            );
                            elems.push(HirBuilder::new(self.stage).expr(
                                HirExprKind::Swizzle {
                                    base: row_v,
                                    indices: [c as u8, 0, 0, 0],
                                    len: 1,
                                },
                                s_ty,
                                span,
                            ));
                        }
                        col_exprs.push(HirBuilder::new(self.stage).expr(
                            HirExprKind::Compose {
                                ty: col_vec_ty,
                                components: elems,
                            },
                            col_vec_ty,
                            span,
                        ));
                    }
                }
                HirBuilder::new(self.stage).expr(
                    HirExprKind::Compose {
                        ty: orig_ty,
                        components: col_exprs,
                    },
                    orig_ty,
                    span,
                )
            }
            (
                Type::Array {
                    elem: orig_elem,
                    size: ArraySize::Constant(n),
                    ..
                },
                Type::Array {
                    elem: stored_elem, ..
                },
            ) => {
                let mut comps = Vec::with_capacity(n as usize);
                for idx in 0..n {
                    let base = HirBuilder::new(self.stage).expr(
                        HirExprKind::Symbol(raw_sym),
                        stored_ty,
                        span,
                    );
                    let idx_e = HirBuilder::new(self.stage).expr(
                        HirExprKind::Const(ConstValue::U32(idx)),
                        u32_ty,
                        span,
                    );
                    let elem_raw = HirBuilder::new(self.stage).expr(
                        HirExprKind::Index { base, index: idx_e },
                        stored_elem,
                        span,
                    );
                    comps.push(self.convert_stored_to_logical(
                        elem_raw,
                        orig_elem,
                        stored_elem,
                        in_rm,
                        in_std140,
                        matrix_stride,
                        span,
                    ));
                }
                HirBuilder::new(self.stage).expr(
                    HirExprKind::Compose {
                        ty: orig_ty,
                        components: comps,
                    },
                    orig_ty,
                    span,
                )
            }
            (Type::Struct(orig_def), Type::Struct(stored_def)) => {
                let materialized = orig_def.layout.is_some();
                let struct_std140 =
                    is_std140_like(orig_def.layout) || (orig_def.layout.is_none() && in_std140);
                let mut comps = Vec::with_capacity(orig_def.fields.len());
                for (fidx, (of, sf)) in orig_def
                    .fields
                    .iter()
                    .zip(stored_def.fields.iter())
                    .enumerate()
                {
                    let base = HirBuilder::new(self.stage).expr(
                        HirExprKind::Symbol(raw_sym),
                        stored_ty,
                        span,
                    );
                    let f_raw = HirBuilder::new(self.stage).expr(
                        HirExprKind::Field {
                            base,
                            field_index: fidx as u32,
                        },
                        sf.ty,
                        span,
                    );
                    let f_rm = if materialized {
                        of.row_major
                    } else {
                        of.row_major || in_rm
                    };
                    comps.push(self.convert_stored_to_logical(
                        f_raw,
                        of.ty,
                        sf.ty,
                        f_rm,
                        struct_std140,
                        of.matrix_stride,
                        span,
                    ));
                }
                HirBuilder::new(self.stage).expr(
                    HirExprKind::Compose {
                        ty: orig_ty,
                        components: comps,
                    },
                    orig_ty,
                    span,
                )
            }
            _ => HirBuilder::new(self.stage).expr(HirExprKind::Symbol(raw_sym), orig_ty, span),
        };
        let ret_stmt = HirBuilder::new(self.stage).stmt(HirStmtKind::Return(Some(composed)), span);
        let name = format!(
            "__bm_load_{}_{}_{}_{}_{}",
            orig_ty.raw(),
            stored_ty.raw(),
            u8::from(in_rm),
            u8::from(in_std140),
            matrix_stride.unwrap_or(0)
        );
        let fid = self.register_helper(
            name,
            vec![("raw".to_owned(), stored_ty, ParamDir::In, raw_sym)],
            orig_ty,
            vec![ret_stmt],
        );
        self.load_helpers.insert(key, fid);
        fid
    }

    fn alloc_temp_local(&mut self, prefix: &str, ty: TypeId) -> SymbolId {
        self.temp_counter += 1;
        let name = format!("__bm_{prefix}_{}", self.temp_counter);
        let sym = HirBuilder::new(self.stage).local(name, ty, Span::SYNTHETIC);
        self.pending_locals.push(sym);
        sym
    }

    fn capture_expr_to_local(
        &mut self,
        prefix: &str,
        expr: HirExprId,
        seq: &mut Vec<HirExprId>,
        span: Span,
    ) -> SymbolId {
        let ty = self.stage.exprs.get(expr).ty;
        let sym = self.alloc_temp_local(prefix, ty);
        let lhs = HirBuilder::new(self.stage).expr(HirExprKind::Symbol(sym), ty, span);
        let assign = HirBuilder::new(self.stage).expr(
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs,
                rhs: expr,
            },
            ty,
            span,
        );
        seq.push(assign);
        sym
    }

    fn capture_place(
        &mut self,
        raw_prefix: HirExprId,
        seq: &mut Vec<HirExprId>,
        span: Span,
    ) -> PurePlace {
        enum RawStep {
            Field(u32, TypeId, Span),
            Index(HirExprId, TypeId, Span),
        }
        let mut raw_steps = Vec::new();
        let mut cur = raw_prefix;
        let (root_sym, root_ty, root_span) = loop {
            let e = self.stage.exprs.get(cur).clone();
            match e.kind {
                HirExprKind::Symbol(sym) => break (sym, e.ty, e.span),
                HirExprKind::Field { base, field_index } => {
                    raw_steps.push(RawStep::Field(field_index, e.ty, e.span));
                    cur = base;
                }
                HirExprKind::Index { base, index } => {
                    raw_steps.push(RawStep::Index(index, e.ty, e.span));
                    cur = base;
                }
                _ => {
                    let fallback = self.alloc_temp_local("place", e.ty);
                    break (fallback, e.ty, e.span);
                }
            }
        };
        raw_steps.reverse();
        let mut steps = Vec::with_capacity(raw_steps.len());
        for step in raw_steps {
            match step {
                RawStep::Field(fidx, ty, sp) => steps.push(PureStep::Field(fidx, ty, sp)),
                RawStep::Index(idx_expr, elem_ty, sp) => {
                    let idx_ty = self.stage.exprs.get(idx_expr).ty;
                    if let HirExprKind::Const(cv) = self.stage.exprs.get(idx_expr).kind.clone()
                        && let Some(c) = cv.as_u32()
                    {
                        steps.push(PureStep::IndexConst(c, elem_ty, sp));
                    } else {
                        let sym = self.capture_expr_to_local("idx", idx_expr, seq, span);
                        steps.push(PureStep::IndexLocal(sym, idx_ty, elem_ty, sp));
                    }
                }
            }
        }
        PurePlace {
            root_sym,
            root_ty,
            root_span,
            steps,
        }
    }

    fn build_pure_place(&mut self, tpl: &PurePlace) -> HirExprId {
        let u32_ty = self.stage.types.intern(Type::Scalar(ScalarTy::U32));
        let mut cur = HirBuilder::new(self.stage).expr(
            HirExprKind::Symbol(tpl.root_sym),
            tpl.root_ty,
            tpl.root_span,
        );
        for step in &tpl.steps {
            cur = match *step {
                PureStep::Field(field_index, ty, sp) => HirBuilder::new(self.stage).expr(
                    HirExprKind::Field {
                        base: cur,
                        field_index,
                    },
                    ty,
                    sp,
                ),
                PureStep::IndexConst(c, elem_ty, sp) => {
                    let idx = HirBuilder::new(self.stage).expr(
                        HirExprKind::Const(ConstValue::U32(c)),
                        u32_ty,
                        sp,
                    );
                    HirBuilder::new(self.stage).expr(
                        HirExprKind::Index {
                            base: cur,
                            index: idx,
                        },
                        elem_ty,
                        sp,
                    )
                }
                PureStep::IndexLocal(sym, idx_ty, elem_ty, sp) => {
                    let idx =
                        HirBuilder::new(self.stage).expr(HirExprKind::Symbol(sym), idx_ty, sp);
                    HirBuilder::new(self.stage).expr(
                        HirExprKind::Index {
                            base: cur,
                            index: idx,
                        },
                        elem_ty,
                        sp,
                    )
                }
            };
        }
        cur
    }

    fn build_pure_mat_elem(
        &mut self,
        tpl: &PurePlace,
        stored_mat_ty: TypeId,
        col_expr: HirExprId,
        row_expr: HirExprId,
        is_row_major: bool,
        span: Span,
    ) -> HirExprId {
        let Type::Matrix {
            scalar,
            rows: stored_rows,
            ..
        } = *self.stage.types.get(stored_mat_ty)
        else {
            return self.build_pure_place(tpl);
        };
        let s_ty = self.stage.types.intern(Type::Scalar(scalar));
        let stored_vec_ty = self.stage.types.intern(Type::Vector {
            scalar,
            size: stored_rows,
        });
        let (outer_idx, inner_idx) = if is_row_major {
            (row_expr, col_expr)
        } else {
            (col_expr, row_expr)
        };
        let base = self.build_pure_place(tpl);
        let mut b = HirBuilder::new(self.stage);
        let vec_ref = b.expr(
            HirExprKind::Index {
                base,
                index: outer_idx,
            },
            stored_vec_ty,
            span,
        );
        b.expr(
            HirExprKind::Index {
                base: vec_ref,
                index: inner_idx,
            },
            s_ty,
            span,
        )
    }

    // WARN(spec-reading): whole-value writes to widened std140 matrices and aggregates containing them emit direct active-lane element stores into block storage so SSBO padding bytes are untouched and no unlowered out/inout arguments reach emit, GLSL 4.60 §7.6.2.2
    #[allow(clippy::too_many_arguments)]
    fn emit_direct_assign_whole(
        &mut self,
        dst_tpl: &PurePlace,
        src_tpl: &PurePlace,
        orig_ty: TypeId,
        stored_ty: TypeId,
        in_rm: bool,
        in_std140: bool,
        matrix_stride: Option<u32>,
        seq: &mut Vec<HirExprId>,
        span: Span,
    ) {
        let u32_ty = self.stage.types.intern(Type::Scalar(ScalarTy::U32));
        match (
            self.stage.types.get(orig_ty).clone(),
            self.stage.types.get(stored_ty).clone(),
        ) {
            (
                Type::Matrix { scalar, cols, rows },
                Type::Matrix {
                    rows: stored_rows, ..
                },
            ) => {
                if in_rm && cols == stored_rows {
                    let src_e = self.build_pure_place(src_tpl);
                    let tr = HirBuilder::new(self.stage).expr(
                        HirExprKind::Call {
                            target: CallTarget::Builtin(BuiltinFn::Transpose),
                            args: vec![src_e],
                        },
                        stored_ty,
                        span,
                    );
                    let dst_e = self.build_pure_place(dst_tpl);
                    seq.push(HirBuilder::new(self.stage).expr(
                        HirExprKind::Assign {
                            op: AssignOp::Assign,
                            lhs: dst_e,
                            rhs: tr,
                        },
                        stored_ty,
                        span,
                    ));
                } else {
                    let s_ty = self.stage.types.intern(Type::Scalar(scalar));
                    let col_vec_ty = self.stage.types.intern(Type::Vector { scalar, size: rows });
                    for c in 0..cols.count() {
                        for r in 0..rows.count() {
                            let c_const = HirBuilder::new(self.stage).expr(
                                HirExprKind::Const(ConstValue::U32(c)),
                                u32_ty,
                                span,
                            );
                            let r_const = HirBuilder::new(self.stage).expr(
                                HirExprKind::Const(ConstValue::U32(r)),
                                u32_ty,
                                span,
                            );
                            let dst_elem = self.build_pure_mat_elem(
                                dst_tpl, stored_ty, c_const, r_const, in_rm, span,
                            );
                            let src_mat = self.build_pure_place(src_tpl);
                            let c_src = HirBuilder::new(self.stage).expr(
                                HirExprKind::Const(ConstValue::U32(c)),
                                u32_ty,
                                span,
                            );
                            let src_col = HirBuilder::new(self.stage).expr(
                                HirExprKind::Index {
                                    base: src_mat,
                                    index: c_src,
                                },
                                col_vec_ty,
                                span,
                            );
                            let src_elem = HirBuilder::new(self.stage).expr(
                                HirExprKind::Swizzle {
                                    base: src_col,
                                    indices: [r as u8, 0, 0, 0],
                                    len: 1,
                                },
                                s_ty,
                                span,
                            );
                            seq.push(HirBuilder::new(self.stage).expr(
                                HirExprKind::Assign {
                                    op: AssignOp::Assign,
                                    lhs: dst_elem,
                                    rhs: src_elem,
                                },
                                s_ty,
                                span,
                            ));
                        }
                    }
                }
            }
            (
                Type::Array {
                    elem: orig_elem,
                    size: ArraySize::Constant(n),
                    ..
                },
                Type::Array {
                    elem: stored_elem, ..
                },
            ) => {
                let elem_lowered = type_needs_matrix_storage_lowering(
                    orig_elem,
                    in_rm,
                    matrix_stride,
                    in_std140,
                    &self.stage.types,
                    0,
                );
                for idx in 0..n {
                    let dst_e = dst_tpl.with_const_index(idx, stored_elem, span);
                    let src_e = src_tpl.with_const_index(idx, orig_elem, span);
                    if elem_lowered {
                        self.emit_direct_assign_whole(
                            &dst_e,
                            &src_e,
                            orig_elem,
                            stored_elem,
                            in_rm,
                            in_std140,
                            matrix_stride,
                            seq,
                            span,
                        );
                    } else {
                        let lhs = self.build_pure_place(&dst_e);
                        let rhs = self.build_pure_place(&src_e);
                        seq.push(HirBuilder::new(self.stage).expr(
                            HirExprKind::Assign {
                                op: AssignOp::Assign,
                                lhs,
                                rhs,
                            },
                            stored_elem,
                            span,
                        ));
                    }
                }
            }
            (Type::Struct(orig_def), Type::Struct(stored_def)) => {
                let materialized = orig_def.layout.is_some();
                let struct_std140 =
                    is_std140_like(orig_def.layout) || (orig_def.layout.is_none() && in_std140);
                for (fidx, (of, sf)) in orig_def
                    .fields
                    .iter()
                    .zip(stored_def.fields.iter())
                    .enumerate()
                {
                    let f_rm = if materialized {
                        of.row_major
                    } else {
                        of.row_major || in_rm
                    };
                    let dst_f = dst_tpl.with_field(fidx as u32, sf.ty, span);
                    let src_f = src_tpl.with_field(fidx as u32, of.ty, span);
                    if type_needs_matrix_storage_lowering(
                        of.ty,
                        f_rm,
                        of.matrix_stride,
                        struct_std140,
                        &self.stage.types,
                        0,
                    ) {
                        self.emit_direct_assign_whole(
                            &dst_f,
                            &src_f,
                            of.ty,
                            sf.ty,
                            f_rm,
                            struct_std140,
                            of.matrix_stride,
                            seq,
                            span,
                        );
                    } else {
                        let lhs = self.build_pure_place(&dst_f);
                        let rhs = self.build_pure_place(&src_f);
                        seq.push(HirBuilder::new(self.stage).expr(
                            HirExprKind::Assign {
                                op: AssignOp::Assign,
                                lhs,
                                rhs,
                            },
                            sf.ty,
                            span,
                        ));
                    }
                }
            }
            _ => {
                let lhs = self.build_pure_place(dst_tpl);
                let rhs = self.build_pure_place(src_tpl);
                seq.push(HirBuilder::new(self.stage).expr(
                    HirExprKind::Assign {
                        op: AssignOp::Assign,
                        lhs,
                        rhs,
                    },
                    stored_ty,
                    span,
                ));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_direct_set_col(
        &mut self,
        tpl: &PurePlace,
        orig_mat_ty: TypeId,
        stored_mat_ty: TypeId,
        is_row_major: bool,
        col_sym: SymbolId,
        op: AssignOp,
        rhs_sym: SymbolId,
        rhs_ty: TypeId,
        seq: &mut Vec<HirExprId>,
        span: Span,
    ) -> SymbolId {
        let Type::Matrix { scalar, rows, .. } = *self.stage.types.get(orig_mat_ty) else {
            return rhs_sym;
        };
        let u32_ty = self.stage.types.intern(Type::Scalar(ScalarTy::U32));
        let s_ty = self.stage.types.intern(Type::Scalar(scalar));
        let col_vec_ty = self.stage.types.intern(Type::Vector { scalar, size: rows });
        let nv_sym = if op == AssignOp::Assign {
            rhs_sym
        } else {
            let get_fn = self.get_or_build_get_col_helper(orig_mat_ty, stored_mat_ty, is_row_major);
            let m_r = self.build_pure_place(tpl);
            let c_r = HirBuilder::new(self.stage).expr(HirExprKind::Symbol(col_sym), u32_ty, span);
            let cur = HirBuilder::new(self.stage).expr(
                HirExprKind::Call {
                    target: CallTarget::User(get_fn),
                    args: vec![m_r, c_r],
                },
                col_vec_ty,
                span,
            );
            let rhs_r =
                HirBuilder::new(self.stage).expr(HirExprKind::Symbol(rhs_sym), rhs_ty, span);
            let rhs_adj = if matches!(self.stage.types.get(rhs_ty), Type::Scalar(_)) {
                HirBuilder::new(self.stage).expr(
                    HirExprKind::Coerce {
                        expr: rhs_r,
                        kind: Coercion::ScalarSplat(rows),
                    },
                    col_vec_ty,
                    span,
                )
            } else {
                rhs_r
            };
            let nv_expr = HirBuilder::new(self.stage).expr(
                HirExprKind::Binary {
                    op: op.to_binary_op().unwrap_or(BinaryOp::Add),
                    lhs: cur,
                    rhs: rhs_adj,
                },
                col_vec_ty,
                span,
            );
            self.capture_expr_to_local("col_nv", nv_expr, seq, span)
        };
        for r in 0..rows.count() {
            let c_r = HirBuilder::new(self.stage).expr(HirExprKind::Symbol(col_sym), u32_ty, span);
            let r_idx = HirBuilder::new(self.stage).expr(
                HirExprKind::Const(ConstValue::U32(r)),
                u32_ty,
                span,
            );
            let elem_lhs =
                self.build_pure_mat_elem(tpl, stored_mat_ty, c_r, r_idx, is_row_major, span);
            let nv_r =
                HirBuilder::new(self.stage).expr(HirExprKind::Symbol(nv_sym), col_vec_ty, span);
            let comp = HirBuilder::new(self.stage).expr(
                HirExprKind::Swizzle {
                    base: nv_r,
                    indices: [r as u8, 0, 0, 0],
                    len: 1,
                },
                s_ty,
                span,
            );
            seq.push(HirBuilder::new(self.stage).expr(
                HirExprKind::Assign {
                    op: AssignOp::Assign,
                    lhs: elem_lhs,
                    rhs: comp,
                },
                s_ty,
                span,
            ));
        }
        nv_sym
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_direct_set_swiz(
        &mut self,
        tpl: &PurePlace,
        orig_mat_ty: TypeId,
        stored_mat_ty: TypeId,
        is_row_major: bool,
        col_sym: SymbolId,
        indices: [u8; 4],
        len: u8,
        op: AssignOp,
        rhs_sym: SymbolId,
        rhs_ty: TypeId,
        seq: &mut Vec<HirExprId>,
        span: Span,
    ) -> SymbolId {
        let Type::Matrix { scalar, .. } = *self.stage.types.get(orig_mat_ty) else {
            return rhs_sym;
        };
        let Some(swiz_sz) = VecSize::from_count(u32::from(len)) else {
            return rhs_sym;
        };
        let u32_ty = self.stage.types.intern(Type::Scalar(ScalarTy::U32));
        let s_ty = self.stage.types.intern(Type::Scalar(scalar));
        let swiz_vec_ty = self.stage.types.intern(Type::Vector {
            scalar,
            size: swiz_sz,
        });
        let nv_sym = if op == AssignOp::Assign {
            rhs_sym
        } else {
            let mut cur_comps = Vec::with_capacity(len as usize);
            for k in 0..len as usize {
                let c_r =
                    HirBuilder::new(self.stage).expr(HirExprKind::Symbol(col_sym), u32_ty, span);
                let r_idx = HirBuilder::new(self.stage).expr(
                    HirExprKind::Const(ConstValue::U32(u32::from(indices[k]))),
                    u32_ty,
                    span,
                );
                cur_comps.push(self.build_pure_mat_elem(
                    tpl,
                    stored_mat_ty,
                    c_r,
                    r_idx,
                    is_row_major,
                    span,
                ));
            }
            let cur = HirBuilder::new(self.stage).expr(
                HirExprKind::Compose {
                    ty: swiz_vec_ty,
                    components: cur_comps,
                },
                swiz_vec_ty,
                span,
            );
            let rhs_r =
                HirBuilder::new(self.stage).expr(HirExprKind::Symbol(rhs_sym), rhs_ty, span);
            let rhs_adj = if matches!(self.stage.types.get(rhs_ty), Type::Scalar(_)) {
                HirBuilder::new(self.stage).expr(
                    HirExprKind::Coerce {
                        expr: rhs_r,
                        kind: Coercion::ScalarSplat(swiz_sz),
                    },
                    swiz_vec_ty,
                    span,
                )
            } else {
                rhs_r
            };
            let nv_expr = HirBuilder::new(self.stage).expr(
                HirExprKind::Binary {
                    op: op.to_binary_op().unwrap_or(BinaryOp::Add),
                    lhs: cur,
                    rhs: rhs_adj,
                },
                swiz_vec_ty,
                span,
            );
            self.capture_expr_to_local("swiz_nv", nv_expr, seq, span)
        };
        for k in 0..len as usize {
            let c_r = HirBuilder::new(self.stage).expr(HirExprKind::Symbol(col_sym), u32_ty, span);
            let r_idx = HirBuilder::new(self.stage).expr(
                HirExprKind::Const(ConstValue::U32(u32::from(indices[k]))),
                u32_ty,
                span,
            );
            let elem_lhs =
                self.build_pure_mat_elem(tpl, stored_mat_ty, c_r, r_idx, is_row_major, span);
            let nv_r =
                HirBuilder::new(self.stage).expr(HirExprKind::Symbol(nv_sym), swiz_vec_ty, span);
            let comp = HirBuilder::new(self.stage).expr(
                HirExprKind::Swizzle {
                    base: nv_r,
                    indices: [k as u8, 0, 0, 0],
                    len: 1,
                },
                s_ty,
                span,
            );
            seq.push(HirBuilder::new(self.stage).expr(
                HirExprKind::Assign {
                    op: AssignOp::Assign,
                    lhs: elem_lhs,
                    rhs: comp,
                },
                s_ty,
                span,
            ));
        }
        nv_sym
    }

    fn get_or_build_get_col_helper(
        &mut self,
        orig_mat_ty: TypeId,
        stored_mat_ty: TypeId,
        is_row_major: bool,
    ) -> HirFuncId {
        let key = (orig_mat_ty, stored_mat_ty, is_row_major);
        if let Some(&fid) = self.get_col_helpers.get(&key) {
            return fid;
        }
        let span = Span::SYNTHETIC;
        let Type::Matrix { scalar, rows, .. } = *self.stage.types.get(orig_mat_ty) else {
            return HirFuncId::from_raw(0);
        };
        let u32_ty = self.stage.types.intern(Type::Scalar(ScalarTy::U32));
        let col_vec_ty = self.stage.types.intern(Type::Vector { scalar, size: rows });
        let m_sym = self.alloc_param("m", stored_mat_ty, ParamDir::In);
        let c_sym = self.alloc_param("col", u32_ty, ParamDir::In);
        let mut comps = Vec::with_capacity(rows.count() as usize);
        for r in 0..rows.count() {
            let c_ref = HirBuilder::new(self.stage).expr(HirExprKind::Symbol(c_sym), u32_ty, span);
            let r_idx = HirBuilder::new(self.stage).expr(
                HirExprKind::Const(ConstValue::U32(r)),
                u32_ty,
                span,
            );
            comps.push(self.build_stored_mat_elem_place(
                m_sym,
                stored_mat_ty,
                c_ref,
                r_idx,
                is_row_major,
                span,
            ));
        }
        let res = HirBuilder::new(self.stage).expr(
            HirExprKind::Compose {
                ty: col_vec_ty,
                components: comps,
            },
            col_vec_ty,
            span,
        );
        let ret_st = HirBuilder::new(self.stage).stmt(HirStmtKind::Return(Some(res)), span);
        let name = format!(
            "__bm_get_col_{}_{}_{}",
            orig_mat_ty.raw(),
            stored_mat_ty.raw(),
            u8::from(is_row_major)
        );
        let fid = self.register_helper(
            name,
            vec![
                ("m".to_owned(), stored_mat_ty, ParamDir::In, m_sym),
                ("col".to_owned(), u32_ty, ParamDir::In, c_sym),
            ],
            col_vec_ty,
            vec![ret_st],
        );
        self.get_col_helpers.insert(key, fid);
        fid
    }

    fn get_or_build_get_elem_helper(
        &mut self,
        orig_mat_ty: TypeId,
        stored_mat_ty: TypeId,
        is_row_major: bool,
    ) -> HirFuncId {
        let key = (orig_mat_ty, stored_mat_ty, is_row_major);
        if let Some(&fid) = self.get_elem_helpers.get(&key) {
            return fid;
        }
        let span = Span::SYNTHETIC;
        let Type::Matrix { scalar, .. } = *self.stage.types.get(orig_mat_ty) else {
            return HirFuncId::from_raw(0);
        };
        let u32_ty = self.stage.types.intern(Type::Scalar(ScalarTy::U32));
        let s_ty = self.stage.types.intern(Type::Scalar(scalar));
        let m_sym = self.alloc_param("m", stored_mat_ty, ParamDir::In);
        let c_sym = self.alloc_param("col", u32_ty, ParamDir::In);
        let r_sym = self.alloc_param("row", u32_ty, ParamDir::In);
        let c_r = HirBuilder::new(self.stage).expr(HirExprKind::Symbol(c_sym), u32_ty, span);
        let r_r = HirBuilder::new(self.stage).expr(HirExprKind::Symbol(r_sym), u32_ty, span);
        let elem =
            self.build_stored_mat_elem_place(m_sym, stored_mat_ty, c_r, r_r, is_row_major, span);
        let ret_st = HirBuilder::new(self.stage).stmt(HirStmtKind::Return(Some(elem)), span);
        let name = format!(
            "__bm_get_elem_{}_{}_{}",
            orig_mat_ty.raw(),
            stored_mat_ty.raw(),
            u8::from(is_row_major)
        );
        let fid = self.register_helper(
            name,
            vec![
                ("m".to_owned(), stored_mat_ty, ParamDir::In, m_sym),
                ("col".to_owned(), u32_ty, ParamDir::In, c_sym),
                ("row".to_owned(), u32_ty, ParamDir::In, r_sym),
            ],
            s_ty,
            vec![ret_st],
        );
        self.get_elem_helpers.insert(key, fid);
        fid
    }

    fn lower_read_place(&mut self, expr_id: HirExprId, place: RmPlace) {
        let span = place.span;
        match place.tail {
            RmTail::Whole {
                orig_ty,
                stored_ty,
                in_rm,
                in_std140,
                matrix_stride,
            } => {
                let converted = self.convert_stored_to_logical(
                    place.raw_prefix,
                    orig_ty,
                    stored_ty,
                    in_rm,
                    in_std140,
                    matrix_stride,
                    span,
                );
                let kind = self.stage.exprs.get(converted).kind.clone();
                self.stage.exprs.get_mut(expr_id).kind = kind;
                self.stage.exprs.get_mut(expr_id).ty = orig_ty;
            }
            RmTail::Col {
                orig_mat_ty,
                stored_mat_ty,
                is_row_major,
                col_expr,
            } => {
                let helper =
                    self.get_or_build_get_col_helper(orig_mat_ty, stored_mat_ty, is_row_major);
                self.stage.exprs.get_mut(expr_id).kind = HirExprKind::Call {
                    target: CallTarget::User(helper),
                    args: vec![place.raw_prefix, col_expr],
                };
            }
            RmTail::ColElem {
                orig_mat_ty,
                stored_mat_ty,
                is_row_major,
                col_expr,
                row_expr,
            } => {
                let helper =
                    self.get_or_build_get_elem_helper(orig_mat_ty, stored_mat_ty, is_row_major);
                self.stage.exprs.get_mut(expr_id).kind = HirExprKind::Call {
                    target: CallTarget::User(helper),
                    args: vec![place.raw_prefix, col_expr, row_expr],
                };
            }
            RmTail::ColSwizzle {
                orig_mat_ty,
                stored_mat_ty,
                is_row_major,
                col_expr,
                indices,
                len,
            } => {
                let Type::Matrix { scalar, rows, .. } = *self.stage.types.get(orig_mat_ty) else {
                    return;
                };
                let col_vec_ty = self.stage.types.intern(Type::Vector { scalar, size: rows });
                let helper =
                    self.get_or_build_get_col_helper(orig_mat_ty, stored_mat_ty, is_row_major);
                let col_val = HirBuilder::new(self.stage).expr(
                    HirExprKind::Call {
                        target: CallTarget::User(helper),
                        args: vec![place.raw_prefix, col_expr],
                    },
                    col_vec_ty,
                    span,
                );
                self.stage.exprs.get_mut(expr_id).kind = HirExprKind::Swizzle {
                    base: col_val,
                    indices,
                    len,
                };
            }
        }
    }

    // WARN(spec-reading): out and inout arguments referencing lowered block matrix storage are lowered inline via local temporaries and active-lane copy-in/copy-out, GLSL 4.60 §6.1.1
    fn lower_user_call_with_rm_out(
        &mut self,
        expr_id: HirExprId,
        callee_fid: HirFuncId,
        args: &[HirExprId],
        ret_ty: TypeId,
        span: Span,
        depth: usize,
    ) -> bool {
        let param_info: Vec<(ParamDir, TypeId)> = self
            .stage
            .functions
            .get(callee_fid)
            .params
            .iter()
            .map(|&pid| {
                let psym = self.stage.symbols.symbols.get(pid);
                let dir = match psym.kind {
                    SymbolKind::Param { dir } => dir,
                    _ => ParamDir::In,
                };
                (dir, psym.ty)
            })
            .collect();

        let mut analyzed_outs: Vec<Option<RmPlace>> = Vec::with_capacity(args.len());
        let mut any_rm_out = false;
        for (i, &arg_id) in args.iter().enumerate() {
            let dir = param_info.get(i).map_or(ParamDir::In, |(d, _)| *d);
            if matches!(dir, ParamDir::Out | ParamDir::InOut) {
                match self.analyze_place(arg_id, depth + 1) {
                    PlaceAnalysis::RowMajor(place) => {
                        any_rm_out = true;
                        analyzed_outs.push(Some(place));
                    }
                    PlaceAnalysis::Unsupported(sp, msg) => {
                        self.emit_error(DiagCode::UnsupportedFeature, sp, msg);
                        return true;
                    }
                    PlaceAnalysis::NonRowMajorInRmBlock => {
                        self.update_non_rm_block_root_types(arg_id, depth + 1);
                        analyzed_outs.push(None);
                    }
                    PlaceAnalysis::NotRmBlock => {
                        self.rewrite_expr(arg_id, depth + 1);
                        analyzed_outs.push(None);
                    }
                }
            } else {
                self.rewrite_expr(arg_id, depth + 1);
                analyzed_outs.push(None);
            }
        }

        if !any_rm_out {
            return true;
        }

        enum WriteBack {
            Whole {
                tpl: PurePlace,
                tmp_sym: SymbolId,
                orig_ty: TypeId,
                stored_ty: TypeId,
                in_rm: bool,
                in_std140: bool,
                matrix_stride: Option<u32>,
            },
            Col {
                tpl: PurePlace,
                col_sym: SymbolId,
                tmp_sym: SymbolId,
                orig_mat_ty: TypeId,
                stored_mat_ty: TypeId,
                is_row_major: bool,
                param_ty: TypeId,
            },
            ColElem {
                tpl: PurePlace,
                col_sym: SymbolId,
                row_sym: SymbolId,
                tmp_sym: SymbolId,
                stored_mat_ty: TypeId,
                is_row_major: bool,
                param_ty: TypeId,
            },
            ColSwizzle {
                tpl: PurePlace,
                col_sym: SymbolId,
                tmp_sym: SymbolId,
                orig_mat_ty: TypeId,
                stored_mat_ty: TypeId,
                is_row_major: bool,
                indices: [u8; 4],
                len: u8,
                param_ty: TypeId,
            },
        }

        let u32_ty = self.stage.types.intern(Type::Scalar(ScalarTy::U32));
        let mut seq: Vec<HirExprId> = Vec::new();
        let mut inner_args: Vec<HirExprId> = Vec::with_capacity(args.len());
        let mut writebacks: Vec<WriteBack> = Vec::new();

        for (i, (&arg_id, rm_opt)) in args.iter().zip(analyzed_outs).enumerate() {
            let (dir, param_ty) = param_info
                .get(i)
                .copied()
                .unwrap_or((ParamDir::In, self.stage.exprs.get(arg_id).ty));
            if let Some(place) = rm_opt {
                let is_inout = dir == ParamDir::InOut;
                let tpl = self.capture_place(place.raw_prefix, &mut seq, span);
                match place.tail {
                    RmTail::Whole {
                        orig_ty,
                        stored_ty,
                        in_rm,
                        in_std140,
                        matrix_stride,
                    } => {
                        let tmp_sym = self.alloc_temp_local("out_whole", orig_ty);
                        if is_inout {
                            let raw_e = self.build_pure_place(&tpl);
                            let init_e = self.convert_stored_to_logical(
                                raw_e,
                                orig_ty,
                                stored_ty,
                                in_rm,
                                in_std140,
                                matrix_stride,
                                span,
                            );
                            let tmp_lhs = HirBuilder::new(self.stage).expr(
                                HirExprKind::Symbol(tmp_sym),
                                orig_ty,
                                span,
                            );
                            seq.push(HirBuilder::new(self.stage).expr(
                                HirExprKind::Assign {
                                    op: AssignOp::Assign,
                                    lhs: tmp_lhs,
                                    rhs: init_e,
                                },
                                orig_ty,
                                span,
                            ));
                        }
                        inner_args.push(HirBuilder::new(self.stage).expr(
                            HirExprKind::Symbol(tmp_sym),
                            orig_ty,
                            span,
                        ));
                        writebacks.push(WriteBack::Whole {
                            tpl,
                            tmp_sym,
                            orig_ty,
                            stored_ty,
                            in_rm,
                            in_std140,
                            matrix_stride,
                        });
                    }
                    RmTail::Col {
                        orig_mat_ty,
                        stored_mat_ty,
                        is_row_major,
                        col_expr,
                    } => {
                        let col_sym = self.capture_expr_to_local("col", col_expr, &mut seq, span);
                        let tmp_sym = self.alloc_temp_local("out_col", param_ty);
                        if is_inout {
                            let get_fn = self.get_or_build_get_col_helper(
                                orig_mat_ty,
                                stored_mat_ty,
                                is_row_major,
                            );
                            let mr = self.build_pure_place(&tpl);
                            let cr = HirBuilder::new(self.stage).expr(
                                HirExprKind::Symbol(col_sym),
                                u32_ty,
                                span,
                            );
                            let init_e = HirBuilder::new(self.stage).expr(
                                HirExprKind::Call {
                                    target: CallTarget::User(get_fn),
                                    args: vec![mr, cr],
                                },
                                param_ty,
                                span,
                            );
                            let tmp_lhs = HirBuilder::new(self.stage).expr(
                                HirExprKind::Symbol(tmp_sym),
                                param_ty,
                                span,
                            );
                            seq.push(HirBuilder::new(self.stage).expr(
                                HirExprKind::Assign {
                                    op: AssignOp::Assign,
                                    lhs: tmp_lhs,
                                    rhs: init_e,
                                },
                                param_ty,
                                span,
                            ));
                        }
                        inner_args.push(HirBuilder::new(self.stage).expr(
                            HirExprKind::Symbol(tmp_sym),
                            param_ty,
                            span,
                        ));
                        writebacks.push(WriteBack::Col {
                            tpl,
                            col_sym,
                            tmp_sym,
                            orig_mat_ty,
                            stored_mat_ty,
                            is_row_major,
                            param_ty,
                        });
                    }
                    RmTail::ColElem {
                        orig_mat_ty,
                        stored_mat_ty,
                        is_row_major,
                        col_expr,
                        row_expr,
                    } => {
                        let col_sym = self.capture_expr_to_local("col", col_expr, &mut seq, span);
                        let row_sym = self.capture_expr_to_local("row", row_expr, &mut seq, span);
                        let tmp_sym = self.alloc_temp_local("out_elem", param_ty);
                        if is_inout {
                            let get_fn = self.get_or_build_get_elem_helper(
                                orig_mat_ty,
                                stored_mat_ty,
                                is_row_major,
                            );
                            let mr = self.build_pure_place(&tpl);
                            let cr = HirBuilder::new(self.stage).expr(
                                HirExprKind::Symbol(col_sym),
                                u32_ty,
                                span,
                            );
                            let rr = HirBuilder::new(self.stage).expr(
                                HirExprKind::Symbol(row_sym),
                                u32_ty,
                                span,
                            );
                            let init_e = HirBuilder::new(self.stage).expr(
                                HirExprKind::Call {
                                    target: CallTarget::User(get_fn),
                                    args: vec![mr, cr, rr],
                                },
                                param_ty,
                                span,
                            );
                            let tmp_lhs = HirBuilder::new(self.stage).expr(
                                HirExprKind::Symbol(tmp_sym),
                                param_ty,
                                span,
                            );
                            seq.push(HirBuilder::new(self.stage).expr(
                                HirExprKind::Assign {
                                    op: AssignOp::Assign,
                                    lhs: tmp_lhs,
                                    rhs: init_e,
                                },
                                param_ty,
                                span,
                            ));
                        }
                        inner_args.push(HirBuilder::new(self.stage).expr(
                            HirExprKind::Symbol(tmp_sym),
                            param_ty,
                            span,
                        ));
                        writebacks.push(WriteBack::ColElem {
                            tpl,
                            col_sym,
                            row_sym,
                            tmp_sym,
                            stored_mat_ty,
                            is_row_major,
                            param_ty,
                        });
                    }
                    RmTail::ColSwizzle {
                        orig_mat_ty,
                        stored_mat_ty,
                        is_row_major,
                        col_expr,
                        indices,
                        len,
                    } => {
                        let col_sym = self.capture_expr_to_local("col", col_expr, &mut seq, span);
                        let tmp_sym = self.alloc_temp_local("out_swiz", param_ty);
                        if is_inout {
                            let Type::Matrix { scalar, rows, .. } =
                                *self.stage.types.get(orig_mat_ty)
                            else {
                                return true;
                            };
                            let col_vec_ty =
                                self.stage.types.intern(Type::Vector { scalar, size: rows });
                            let get_fn = self.get_or_build_get_col_helper(
                                orig_mat_ty,
                                stored_mat_ty,
                                is_row_major,
                            );
                            let mr = self.build_pure_place(&tpl);
                            let cr = HirBuilder::new(self.stage).expr(
                                HirExprKind::Symbol(col_sym),
                                u32_ty,
                                span,
                            );
                            let col_v = HirBuilder::new(self.stage).expr(
                                HirExprKind::Call {
                                    target: CallTarget::User(get_fn),
                                    args: vec![mr, cr],
                                },
                                col_vec_ty,
                                span,
                            );
                            let init_e = HirBuilder::new(self.stage).expr(
                                HirExprKind::Swizzle {
                                    base: col_v,
                                    indices,
                                    len,
                                },
                                param_ty,
                                span,
                            );
                            let tmp_lhs = HirBuilder::new(self.stage).expr(
                                HirExprKind::Symbol(tmp_sym),
                                param_ty,
                                span,
                            );
                            seq.push(HirBuilder::new(self.stage).expr(
                                HirExprKind::Assign {
                                    op: AssignOp::Assign,
                                    lhs: tmp_lhs,
                                    rhs: init_e,
                                },
                                param_ty,
                                span,
                            ));
                        }
                        inner_args.push(HirBuilder::new(self.stage).expr(
                            HirExprKind::Symbol(tmp_sym),
                            param_ty,
                            span,
                        ));
                        writebacks.push(WriteBack::ColSwizzle {
                            tpl,
                            col_sym,
                            tmp_sym,
                            orig_mat_ty,
                            stored_mat_ty,
                            is_row_major,
                            indices,
                            len,
                            param_ty,
                        });
                    }
                }
            } else if dir == ParamDir::In {
                let arg_sym = self.capture_expr_to_local("arg", arg_id, &mut seq, span);
                inner_args.push(HirBuilder::new(self.stage).expr(
                    HirExprKind::Symbol(arg_sym),
                    param_ty,
                    span,
                ));
            } else {
                inner_args.push(arg_id);
            }
        }

        let is_void = matches!(self.stage.types.get(ret_ty), Type::Void);
        let res_sym_opt = if is_void {
            // Wrap void call in a u32-returning helper whose out/inout params receive plain locals
            // so `HirExprKind::Sequence` contains no void-typed expressions.
            let mut w_params = Vec::with_capacity(inner_args.len());
            let mut w_inner_args = Vec::with_capacity(inner_args.len());
            for (i, &(dir, param_ty)) in param_info.iter().enumerate() {
                let p = self.alloc_param(&format!("p{i}"), param_ty, dir);
                w_params.push((format!("p{i}"), param_ty, dir, p));
                w_inner_args.push(HirBuilder::new(self.stage).expr(
                    HirExprKind::Symbol(p),
                    param_ty,
                    span,
                ));
            }
            let inner_call = HirBuilder::new(self.stage).expr(
                HirExprKind::Call {
                    target: CallTarget::User(callee_fid),
                    args: w_inner_args,
                },
                ret_ty,
                span,
            );
            let call_st = HirBuilder::new(self.stage).stmt(HirStmtKind::Expr(inner_call), span);
            let zero_u = HirBuilder::new(self.stage).expr(
                HirExprKind::Const(ConstValue::U32(0)),
                u32_ty,
                span,
            );
            let ret_st = HirBuilder::new(self.stage).stmt(HirStmtKind::Return(Some(zero_u)), span);
            self.call_wrapper_counter += 1;
            let name = format!("__bm_void_call_{}", self.call_wrapper_counter);
            let wrap_id = self.register_helper(name, w_params, u32_ty, vec![call_st, ret_st]);
            let wrap_call = HirBuilder::new(self.stage).expr(
                HirExprKind::Call {
                    target: CallTarget::User(wrap_id),
                    args: inner_args,
                },
                u32_ty,
                span,
            );
            seq.push(wrap_call);
            None
        } else {
            let inner_call = HirBuilder::new(self.stage).expr(
                HirExprKind::Call {
                    target: CallTarget::User(callee_fid),
                    args: inner_args,
                },
                ret_ty,
                span,
            );
            Some(self.capture_expr_to_local("call_res", inner_call, &mut seq, span))
        };

        for wb in writebacks {
            match wb {
                WriteBack::Whole {
                    tpl,
                    tmp_sym,
                    orig_ty,
                    stored_ty,
                    in_rm,
                    in_std140,
                    matrix_stride,
                } => {
                    let src_tpl = PurePlace::symbol(tmp_sym, orig_ty, span);
                    self.emit_direct_assign_whole(
                        &tpl,
                        &src_tpl,
                        orig_ty,
                        stored_ty,
                        in_rm,
                        in_std140,
                        matrix_stride,
                        &mut seq,
                        span,
                    );
                }
                WriteBack::Col {
                    tpl,
                    col_sym,
                    tmp_sym,
                    orig_mat_ty,
                    stored_mat_ty,
                    is_row_major,
                    param_ty,
                } => {
                    self.emit_direct_set_col(
                        &tpl,
                        orig_mat_ty,
                        stored_mat_ty,
                        is_row_major,
                        col_sym,
                        AssignOp::Assign,
                        tmp_sym,
                        param_ty,
                        &mut seq,
                        span,
                    );
                }
                WriteBack::ColElem {
                    tpl,
                    col_sym,
                    row_sym,
                    tmp_sym,
                    stored_mat_ty,
                    is_row_major,
                    param_ty,
                } => {
                    let cr = HirBuilder::new(self.stage).expr(
                        HirExprKind::Symbol(col_sym),
                        u32_ty,
                        span,
                    );
                    let rr = HirBuilder::new(self.stage).expr(
                        HirExprKind::Symbol(row_sym),
                        u32_ty,
                        span,
                    );
                    let lhs =
                        self.build_pure_mat_elem(&tpl, stored_mat_ty, cr, rr, is_row_major, span);
                    let rhs = HirBuilder::new(self.stage).expr(
                        HirExprKind::Symbol(tmp_sym),
                        param_ty,
                        span,
                    );
                    seq.push(HirBuilder::new(self.stage).expr(
                        HirExprKind::Assign {
                            op: AssignOp::Assign,
                            lhs,
                            rhs,
                        },
                        param_ty,
                        span,
                    ));
                }
                WriteBack::ColSwizzle {
                    tpl,
                    col_sym,
                    tmp_sym,
                    orig_mat_ty,
                    stored_mat_ty,
                    is_row_major,
                    indices,
                    len,
                    param_ty,
                } => {
                    self.emit_direct_set_swiz(
                        &tpl,
                        orig_mat_ty,
                        stored_mat_ty,
                        is_row_major,
                        col_sym,
                        indices,
                        len,
                        AssignOp::Assign,
                        tmp_sym,
                        param_ty,
                        &mut seq,
                        span,
                    );
                }
            }
        }

        if let Some(res_sym) = res_sym_opt {
            seq.push(HirBuilder::new(self.stage).expr(HirExprKind::Symbol(res_sym), ret_ty, span));
        } else {
            self.stage.exprs.get_mut(expr_id).ty = u32_ty;
        }
        self.stage.exprs.get_mut(expr_id).kind = HirExprKind::Sequence(seq);
        true
    }

    fn rewrite_expr(&mut self, expr_id: HirExprId, depth: usize) {
        if depth >= MAX_WALK_DEPTH {
            let span = self.stage.exprs.get(expr_id).span;
            self.emit_depth_exceeded(span);
            return;
        }
        let expr = self.stage.exprs.get(expr_id).clone();
        match expr.kind {
            HirExprKind::Const(_) | HirExprKind::ZeroValue => {}
            HirExprKind::Symbol(_)
            | HirExprKind::Field { .. }
            | HirExprKind::Index { .. }
            | HirExprKind::Swizzle { .. } => match self.analyze_place(expr_id, depth) {
                PlaceAnalysis::RowMajor(place) => {
                    self.lower_read_place(expr_id, place);
                }
                PlaceAnalysis::Unsupported(sp, msg) => {
                    self.emit_error(DiagCode::UnsupportedFeature, sp, msg);
                }
                PlaceAnalysis::NonRowMajorInRmBlock => {
                    self.update_non_rm_block_root_types(expr_id, depth);
                }
                PlaceAnalysis::NotRmBlock => match expr.kind {
                    HirExprKind::Field { base, .. } | HirExprKind::Swizzle { base, .. } => {
                        self.rewrite_expr(base, depth + 1);
                    }
                    HirExprKind::Index { base, index } => {
                        self.rewrite_expr(base, depth + 1);
                        self.rewrite_expr(index, depth + 1);
                    }
                    _ => {}
                },
            },
            HirExprKind::Assign { op, lhs, rhs } => {
                self.rewrite_expr(rhs, depth + 1);
                let rhs_ty = self.stage.exprs.get(rhs).ty;
                let span = expr.span;
                let u32_ty = self.stage.types.intern(Type::Scalar(ScalarTy::U32));
                match self.analyze_place(lhs, depth + 1) {
                    PlaceAnalysis::RowMajor(place) => {
                        let mut seq = Vec::new();
                        let tpl = self.capture_place(place.raw_prefix, &mut seq, span);
                        match place.tail {
                            RmTail::Whole {
                                orig_ty,
                                stored_ty,
                                in_rm,
                                in_std140,
                                matrix_stride,
                            } => {
                                if op == AssignOp::Assign {
                                    let src_sym =
                                        self.capture_expr_to_local("src", rhs, &mut seq, span);
                                    let src_tpl = PurePlace::symbol(src_sym, orig_ty, span);
                                    self.emit_direct_assign_whole(
                                        &tpl,
                                        &src_tpl,
                                        orig_ty,
                                        stored_ty,
                                        in_rm,
                                        in_std140,
                                        matrix_stride,
                                        &mut seq,
                                        span,
                                    );
                                    seq.push(HirBuilder::new(self.stage).expr(
                                        HirExprKind::Symbol(src_sym),
                                        orig_ty,
                                        span,
                                    ));
                                    self.stage.exprs.get_mut(expr_id).kind =
                                        HirExprKind::Sequence(seq);
                                } else if matches!(
                                    self.stage.types.get(orig_ty),
                                    Type::Matrix { .. }
                                ) {
                                    let rhs_sym =
                                        self.capture_expr_to_local("rhs", rhs, &mut seq, span);
                                    let raw_e = self.build_pure_place(&tpl);
                                    let cur_mat = self.convert_stored_to_logical(
                                        raw_e,
                                        orig_ty,
                                        stored_ty,
                                        in_rm,
                                        in_std140,
                                        matrix_stride,
                                        span,
                                    );
                                    let tmp_sym =
                                        self.capture_expr_to_local("mat", cur_mat, &mut seq, span);
                                    let tmp_lhs = HirBuilder::new(self.stage).expr(
                                        HirExprKind::Symbol(tmp_sym),
                                        orig_ty,
                                        span,
                                    );
                                    let rhs_r = HirBuilder::new(self.stage).expr(
                                        HirExprKind::Symbol(rhs_sym),
                                        rhs_ty,
                                        span,
                                    );
                                    seq.push(HirBuilder::new(self.stage).expr(
                                        HirExprKind::Assign {
                                            op,
                                            lhs: tmp_lhs,
                                            rhs: rhs_r,
                                        },
                                        orig_ty,
                                        span,
                                    ));
                                    let src_tpl = PurePlace::symbol(tmp_sym, orig_ty, span);
                                    self.emit_direct_assign_whole(
                                        &tpl,
                                        &src_tpl,
                                        orig_ty,
                                        stored_ty,
                                        in_rm,
                                        in_std140,
                                        matrix_stride,
                                        &mut seq,
                                        span,
                                    );
                                    seq.push(HirBuilder::new(self.stage).expr(
                                        HirExprKind::Symbol(tmp_sym),
                                        orig_ty,
                                        span,
                                    ));
                                    self.stage.exprs.get_mut(expr_id).kind =
                                        HirExprKind::Sequence(seq);
                                } else {
                                    self.emit_error(
                                        DiagCode::UnsupportedFeature,
                                        expr.span,
                                        "compound assignment on lowered block aggregate is not supported",
                                    );
                                }
                            }
                            RmTail::Col {
                                orig_mat_ty,
                                stored_mat_ty,
                                is_row_major,
                                col_expr,
                            } => {
                                let col_sym =
                                    self.capture_expr_to_local("col", col_expr, &mut seq, span);
                                let rhs_sym =
                                    self.capture_expr_to_local("rhs", rhs, &mut seq, span);
                                let nv_sym = self.emit_direct_set_col(
                                    &tpl,
                                    orig_mat_ty,
                                    stored_mat_ty,
                                    is_row_major,
                                    col_sym,
                                    op,
                                    rhs_sym,
                                    rhs_ty,
                                    &mut seq,
                                    span,
                                );
                                let nv_ty = self.stage.symbols.symbols.get(nv_sym).ty;
                                seq.push(HirBuilder::new(self.stage).expr(
                                    HirExprKind::Symbol(nv_sym),
                                    nv_ty,
                                    span,
                                ));
                                self.stage.exprs.get_mut(expr_id).kind = HirExprKind::Sequence(seq);
                            }
                            RmTail::ColElem {
                                stored_mat_ty,
                                is_row_major,
                                col_expr,
                                row_expr,
                                ..
                            } => {
                                let col_sym =
                                    self.capture_expr_to_local("col", col_expr, &mut seq, span);
                                let row_sym =
                                    self.capture_expr_to_local("row", row_expr, &mut seq, span);
                                let rhs_sym =
                                    self.capture_expr_to_local("rhs", rhs, &mut seq, span);
                                let cr = HirBuilder::new(self.stage).expr(
                                    HirExprKind::Symbol(col_sym),
                                    u32_ty,
                                    span,
                                );
                                let rr = HirBuilder::new(self.stage).expr(
                                    HirExprKind::Symbol(row_sym),
                                    u32_ty,
                                    span,
                                );
                                let elem_lhs = self.build_pure_mat_elem(
                                    &tpl,
                                    stored_mat_ty,
                                    cr,
                                    rr,
                                    is_row_major,
                                    span,
                                );
                                let rhs_r = HirBuilder::new(self.stage).expr(
                                    HirExprKind::Symbol(rhs_sym),
                                    rhs_ty,
                                    span,
                                );
                                seq.push(HirBuilder::new(self.stage).expr(
                                    HirExprKind::Assign {
                                        op,
                                        lhs: elem_lhs,
                                        rhs: rhs_r,
                                    },
                                    expr.ty,
                                    span,
                                ));
                                self.stage.exprs.get_mut(expr_id).kind = HirExprKind::Sequence(seq);
                            }
                            RmTail::ColSwizzle {
                                orig_mat_ty,
                                stored_mat_ty,
                                is_row_major,
                                col_expr,
                                indices,
                                len,
                            } => {
                                let col_sym =
                                    self.capture_expr_to_local("col", col_expr, &mut seq, span);
                                let rhs_sym =
                                    self.capture_expr_to_local("rhs", rhs, &mut seq, span);
                                let nv_sym = self.emit_direct_set_swiz(
                                    &tpl,
                                    orig_mat_ty,
                                    stored_mat_ty,
                                    is_row_major,
                                    col_sym,
                                    indices,
                                    len,
                                    op,
                                    rhs_sym,
                                    rhs_ty,
                                    &mut seq,
                                    span,
                                );
                                let nv_ty = self.stage.symbols.symbols.get(nv_sym).ty;
                                seq.push(HirBuilder::new(self.stage).expr(
                                    HirExprKind::Symbol(nv_sym),
                                    nv_ty,
                                    span,
                                ));
                                self.stage.exprs.get_mut(expr_id).kind = HirExprKind::Sequence(seq);
                            }
                        }
                    }
                    PlaceAnalysis::Unsupported(sp, msg) => {
                        self.emit_error(DiagCode::UnsupportedFeature, sp, msg);
                    }
                    PlaceAnalysis::NonRowMajorInRmBlock => {
                        self.update_non_rm_block_root_types(lhs, depth + 1);
                    }
                    PlaceAnalysis::NotRmBlock => {
                        self.rewrite_expr(lhs, depth + 1);
                    }
                }
            }
            HirExprKind::Unary { op, operand }
                if matches!(
                    op,
                    UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec
                ) =>
            {
                let span = expr.span;
                let u32_ty = self.stage.types.intern(Type::Scalar(ScalarTy::U32));
                match self.analyze_place(operand, depth + 1) {
                    PlaceAnalysis::RowMajor(place) => {
                        let mut seq = Vec::new();
                        let tpl = self.capture_place(place.raw_prefix, &mut seq, span);
                        match place.tail {
                            RmTail::Col {
                                orig_mat_ty,
                                stored_mat_ty,
                                is_row_major,
                                col_expr,
                            } => {
                                let Type::Matrix { scalar, rows, .. } =
                                    *self.stage.types.get(orig_mat_ty)
                                else {
                                    return;
                                };
                                let s_ty = self.stage.types.intern(Type::Scalar(scalar));
                                let col_vec_ty =
                                    self.stage.types.intern(Type::Vector { scalar, size: rows });
                                let col_sym =
                                    self.capture_expr_to_local("col", col_expr, &mut seq, span);
                                let get_fn = self.get_or_build_get_col_helper(
                                    orig_mat_ty,
                                    stored_mat_ty,
                                    is_row_major,
                                );
                                let mr = self.build_pure_place(&tpl);
                                let cr = HirBuilder::new(self.stage).expr(
                                    HirExprKind::Symbol(col_sym),
                                    u32_ty,
                                    span,
                                );
                                let old_init = HirBuilder::new(self.stage).expr(
                                    HirExprKind::Call {
                                        target: CallTarget::User(get_fn),
                                        args: vec![mr, cr],
                                    },
                                    col_vec_ty,
                                    span,
                                );
                                let old_sym =
                                    self.capture_expr_to_local("old", old_init, &mut seq, span);
                                let one_cv = if scalar == ScalarTy::F64 {
                                    ConstValue::F64(1.0)
                                } else {
                                    ConstValue::F32(1.0)
                                };
                                let one_s = HirBuilder::new(self.stage).expr(
                                    HirExprKind::Const(one_cv),
                                    s_ty,
                                    span,
                                );
                                let one_v = HirBuilder::new(self.stage).expr(
                                    HirExprKind::Coerce {
                                        expr: one_s,
                                        kind: Coercion::ScalarSplat(rows),
                                    },
                                    col_vec_ty,
                                    span,
                                );
                                let old_r = HirBuilder::new(self.stage).expr(
                                    HirExprKind::Symbol(old_sym),
                                    col_vec_ty,
                                    span,
                                );
                                let bin_op = if matches!(op, UnaryOp::PreInc | UnaryOp::PostInc) {
                                    BinaryOp::Add
                                } else {
                                    BinaryOp::Sub
                                };
                                let nv_expr = HirBuilder::new(self.stage).expr(
                                    HirExprKind::Binary {
                                        op: bin_op,
                                        lhs: old_r,
                                        rhs: one_v,
                                    },
                                    col_vec_ty,
                                    span,
                                );
                                let nv_sym =
                                    self.capture_expr_to_local("nv", nv_expr, &mut seq, span);
                                self.emit_direct_set_col(
                                    &tpl,
                                    orig_mat_ty,
                                    stored_mat_ty,
                                    is_row_major,
                                    col_sym,
                                    AssignOp::Assign,
                                    nv_sym,
                                    col_vec_ty,
                                    &mut seq,
                                    span,
                                );
                                let ret_sym = if matches!(op, UnaryOp::PostInc | UnaryOp::PostDec) {
                                    old_sym
                                } else {
                                    nv_sym
                                };
                                seq.push(HirBuilder::new(self.stage).expr(
                                    HirExprKind::Symbol(ret_sym),
                                    col_vec_ty,
                                    span,
                                ));
                                self.stage.exprs.get_mut(expr_id).kind = HirExprKind::Sequence(seq);
                            }
                            RmTail::ColElem {
                                stored_mat_ty,
                                is_row_major,
                                col_expr,
                                row_expr,
                                ..
                            } => {
                                let col_sym =
                                    self.capture_expr_to_local("col", col_expr, &mut seq, span);
                                let row_sym =
                                    self.capture_expr_to_local("row", row_expr, &mut seq, span);
                                let cr = HirBuilder::new(self.stage).expr(
                                    HirExprKind::Symbol(col_sym),
                                    u32_ty,
                                    span,
                                );
                                let rr = HirBuilder::new(self.stage).expr(
                                    HirExprKind::Symbol(row_sym),
                                    u32_ty,
                                    span,
                                );
                                let elem = self.build_pure_mat_elem(
                                    &tpl,
                                    stored_mat_ty,
                                    cr,
                                    rr,
                                    is_row_major,
                                    span,
                                );
                                seq.push(HirBuilder::new(self.stage).expr(
                                    HirExprKind::Unary { op, operand: elem },
                                    expr.ty,
                                    span,
                                ));
                                self.stage.exprs.get_mut(expr_id).kind = HirExprKind::Sequence(seq);
                            }
                            RmTail::ColSwizzle {
                                orig_mat_ty,
                                stored_mat_ty,
                                is_row_major,
                                col_expr,
                                indices,
                                len,
                            } => {
                                let Type::Matrix { scalar, .. } =
                                    *self.stage.types.get(orig_mat_ty)
                                else {
                                    return;
                                };
                                let Some(swiz_sz) = VecSize::from_count(u32::from(len)) else {
                                    return;
                                };
                                let s_ty = self.stage.types.intern(Type::Scalar(scalar));
                                let swiz_vec_ty = self.stage.types.intern(Type::Vector {
                                    scalar,
                                    size: swiz_sz,
                                });
                                let col_sym =
                                    self.capture_expr_to_local("col", col_expr, &mut seq, span);
                                let mut cur_comps = Vec::with_capacity(len as usize);
                                for k in 0..len as usize {
                                    let cr = HirBuilder::new(self.stage).expr(
                                        HirExprKind::Symbol(col_sym),
                                        u32_ty,
                                        span,
                                    );
                                    let r_idx = HirBuilder::new(self.stage).expr(
                                        HirExprKind::Const(ConstValue::U32(u32::from(indices[k]))),
                                        u32_ty,
                                        span,
                                    );
                                    cur_comps.push(self.build_pure_mat_elem(
                                        &tpl,
                                        stored_mat_ty,
                                        cr,
                                        r_idx,
                                        is_row_major,
                                        span,
                                    ));
                                }
                                let old_init = HirBuilder::new(self.stage).expr(
                                    HirExprKind::Compose {
                                        ty: swiz_vec_ty,
                                        components: cur_comps,
                                    },
                                    swiz_vec_ty,
                                    span,
                                );
                                let old_sym =
                                    self.capture_expr_to_local("old", old_init, &mut seq, span);
                                let one_cv = if scalar == ScalarTy::F64 {
                                    ConstValue::F64(1.0)
                                } else {
                                    ConstValue::F32(1.0)
                                };
                                let one_s = HirBuilder::new(self.stage).expr(
                                    HirExprKind::Const(one_cv),
                                    s_ty,
                                    span,
                                );
                                let one_v = HirBuilder::new(self.stage).expr(
                                    HirExprKind::Coerce {
                                        expr: one_s,
                                        kind: Coercion::ScalarSplat(swiz_sz),
                                    },
                                    swiz_vec_ty,
                                    span,
                                );
                                let old_r = HirBuilder::new(self.stage).expr(
                                    HirExprKind::Symbol(old_sym),
                                    swiz_vec_ty,
                                    span,
                                );
                                let bin_op = if matches!(op, UnaryOp::PreInc | UnaryOp::PostInc) {
                                    BinaryOp::Add
                                } else {
                                    BinaryOp::Sub
                                };
                                let nv_expr = HirBuilder::new(self.stage).expr(
                                    HirExprKind::Binary {
                                        op: bin_op,
                                        lhs: old_r,
                                        rhs: one_v,
                                    },
                                    swiz_vec_ty,
                                    span,
                                );
                                let nv_sym =
                                    self.capture_expr_to_local("nv", nv_expr, &mut seq, span);
                                self.emit_direct_set_swiz(
                                    &tpl,
                                    orig_mat_ty,
                                    stored_mat_ty,
                                    is_row_major,
                                    col_sym,
                                    indices,
                                    len,
                                    AssignOp::Assign,
                                    nv_sym,
                                    swiz_vec_ty,
                                    &mut seq,
                                    span,
                                );
                                let ret_sym = if matches!(op, UnaryOp::PostInc | UnaryOp::PostDec) {
                                    old_sym
                                } else {
                                    nv_sym
                                };
                                seq.push(HirBuilder::new(self.stage).expr(
                                    HirExprKind::Symbol(ret_sym),
                                    swiz_vec_ty,
                                    span,
                                ));
                                self.stage.exprs.get_mut(expr_id).kind = HirExprKind::Sequence(seq);
                            }
                            RmTail::Whole { .. } => {
                                self.emit_error(
                                    DiagCode::UnsupportedFeature,
                                    expr.span,
                                    "increment/decrement on whole lowered block matrix is not supported",
                                );
                            }
                        }
                    }
                    PlaceAnalysis::Unsupported(sp, msg) => {
                        self.emit_error(DiagCode::UnsupportedFeature, sp, msg);
                    }
                    PlaceAnalysis::NonRowMajorInRmBlock => {
                        self.update_non_rm_block_root_types(operand, depth + 1);
                    }
                    PlaceAnalysis::NotRmBlock => {
                        self.rewrite_expr(operand, depth + 1);
                    }
                }
            }
            HirExprKind::Call {
                target: CallTarget::User(fid),
                args,
            } => {
                self.lower_user_call_with_rm_out(expr_id, fid, &args, expr.ty, expr.span, depth);
            }
            other => {
                for_each_expr_child(&other, &mut |child| self.rewrite_expr(child, depth + 1));
            }
        }
    }
}

fn lower_row_major_blocks(stage: &mut TypedStage, diags: &mut DiagnosticBag) {
    let mut rm_blocks: BTreeMap<SymbolId, (TypeId, TypeId)> = BTreeMap::new();
    let globals = stage.globals.clone();
    for sym_id in globals {
        let sym = stage.symbols.symbols.get(sym_id).clone();
        if !matches!(
            sym.kind,
            SymbolKind::UniformBlock { .. } | SymbolKind::StorageBlock { .. }
        ) {
            continue;
        }
        if !type_needs_matrix_storage_lowering(sym.ty, false, None, false, &stage.types, 0) {
            continue;
        }
        let orig_ty = sym.ty;
        let stored_ty =
            transform_block_matrix_type(orig_ty, false, None, false, &mut stage.types, 0);
        stage.symbols.symbols.get_mut(sym_id).ty = stored_ty;
        rm_blocks.insert(sym_id, (orig_ty, stored_ty));
    }
    if rm_blocks.is_empty() {
        return;
    }

    let reachable_funcs: Vec<HirFuncId> = stage
        .functions
        .iter()
        .filter_map(|(id, f)| (f.reachable || stage.entry == Some(id)).then_some(id))
        .collect();
    let global_init_exprs: Vec<HirExprId> = stage.global_inits.iter().map(|&(_, e)| e).collect();

    let mut rewriter = RowMajorRewriter {
        stage,
        diags,
        rm_blocks,
        depth_error_reported: false,
        load_helpers: BTreeMap::new(),
        get_col_helpers: BTreeMap::new(),
        get_elem_helpers: BTreeMap::new(),
        pending_locals: Vec::new(),
        temp_counter: 0,
        call_wrapper_counter: 0,
    };

    for fid in reachable_funcs {
        rewriter.pending_locals.clear();
        let body = rewriter.stage.functions.get(fid).body.clone();
        rewriter.rewrite_stmts(&body, 0);
        if !rewriter.pending_locals.is_empty() {
            let locals = std::mem::take(&mut rewriter.pending_locals);
            let mut decls = Vec::with_capacity(locals.len());
            for sym in locals {
                decls.push(HirBuilder::new(rewriter.stage).local_decl(sym, None, Span::SYNTHETIC));
            }
            let fn_body = &mut rewriter.stage.functions.get_mut(fid).body;
            decls.append(fn_body);
            *fn_body = decls;
        }
    }
    rewriter.pending_locals.clear();
    for expr_id in global_init_exprs {
        rewriter.rewrite_expr(expr_id, 0);
    }
    if !rewriter.pending_locals.is_empty()
        && let Some(entry_id) = rewriter.stage.entry
    {
        let locals = std::mem::take(&mut rewriter.pending_locals);
        let mut decls = Vec::with_capacity(locals.len());
        for sym in locals {
            decls.push(HirBuilder::new(rewriter.stage).local_decl(sym, None, Span::SYNTHETIC));
        }
        let fn_body = &mut rewriter.stage.functions.get_mut(entry_id).body;
        decls.append(fn_body);
        *fn_body = decls;
    }
}

#[derive(Clone, Copy, Debug)]
enum AccessStep {
    Field(u32),
    Index(u32),
}

#[derive(Clone, Debug)]
struct VaryingCopyOp {
    root_sym: SymbolId,
    root_ty: TypeId,
    path: Vec<AccessStep>,
    leaf_sym: SymbolId,
    back_color_sym: Option<SymbolId>,
    orig_leaf_ty: TypeId,
    emitted_leaf_ty: TypeId,
    bool_converted: bool,
}

#[derive(Default)]
struct VaryingPlan {
    vertex_outputs: Vec<EntryIoSlot>,
    fragment_inputs: Vec<EntryIoSlot>,
    vertex_copy_outs: Vec<VaryingCopyOp>,
    fragment_copy_ins: Vec<VaryingCopyOp>,
    vertex_cutout_sym: Option<SymbolId>,
    fragment_cutout_sym: Option<SymbolId>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum VaryingKey {
    ExplicitLoc(u32),
    BlockMember(String, String),
    Named(String),
    CompatFrontColor(BuiltinVar),
    CompatBackColor(BuiltinVar),
}

const COMPAT_COLOR_VARYINGS: [(BuiltinVar, BuiltinVar, BuiltinVar, &str, &str); 2] = [
    (
        BuiltinVar::FrontColor,
        BuiltinVar::BackColor,
        BuiltinVar::Color,
        "__compat_color",
        "__compat_back_color",
    ),
    (
        BuiltinVar::FrontSecondaryColor,
        BuiltinVar::BackSecondaryColor,
        BuiltinVar::SecondaryColor,
        "__compat_secondary_color",
        "__compat_back_secondary_color",
    ),
];

#[derive(Clone, Debug)]
struct VaryingEndpoint {
    root_sym: SymbolId,
    root_ty: TypeId,
    prefix_path: Vec<AccessStep>,
    ty: TypeId,
    display_name: String,
    block_name: Option<String>,
    explicit_loc: Option<u32>,
    interp: Option<Interpolation>,
    sampling: Option<Sampling>,
    span: Span,
    is_compat: bool,
}

struct LeafDesc {
    path: Vec<AccessStep>,
    scalar: ScalarTy,
    vec_size: Option<VecSize>,
    bool_converted: bool,
    interp: Option<Interpolation>,
    sampling: Option<Sampling>,
}

fn first_live_use(stage: &TypedStage, symbol: SymbolId, diags: &mut DiagnosticBag) -> Option<Span> {
    match find_authored_symbol_use_span(stage, symbol, SymbolUseScope::Reachable) {
        Ok(span) => span,
        Err(err) => {
            err.report_for_stage(stage, Some("stage interface source use"), None, diags);
            None
        }
    }
}

fn collect_array_accesses(
    stage: &TypedStage,
    symbol: SymbolId,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> BTreeMap<Option<i64>, Span> {
    struct AccessVisitor<'a> {
        symbol: SymbolId,
        limits: &'a Limits,
        accesses: BTreeMap<Option<i64>, Span>,
    }

    impl AccessVisitor<'_> {
        fn record(&mut self, index: Option<i64>, span: Span) {
            self.accesses
                .entry(index)
                .and_modify(|first| *first = (*first).min(span))
                .or_insert(span);
        }

        fn record_whole(&mut self, stage: &TypedStage, id: HirExprId) {
            let expr = stage.exprs.get(id);
            if expr.kind == HirExprKind::Symbol(self.symbol) {
                self.record(None, expr.span);
            }
        }
    }

    impl HirVisitor for AccessVisitor<'_> {
        fn visit_stmt(&mut self, stage: &TypedStage, id: HirStmtId) -> VisitControl {
            for_each_stmt_child_item(&stage.stmts.get(id).kind, &mut |child| {
                if let HirStmtChild::Expr(expr) = child {
                    self.record_whole(stage, expr);
                }
            });
            VisitControl::Continue
        }

        fn visit_expr(&mut self, stage: &TypedStage, id: HirExprId) -> VisitControl {
            let expr = stage.exprs.get(id);
            if let HirExprKind::Index { base, index } = expr.kind
                && stage.exprs.get(base).kind == HirExprKind::Symbol(self.symbol)
            {
                let position = stage.exprs.get(index).span;
                let value = try_eval_hir_const_with_limits(stage, index, self.limits)
                    .and_then(|value| value.as_i64());
                self.record(
                    value,
                    if position.is_synthetic() {
                        expr.span
                    } else {
                        position
                    },
                );
            } else {
                for_each_expr_child(&expr.kind, &mut |child| self.record_whole(stage, child));
            }
            VisitControl::Continue
        }
    }

    let mut visitor = AccessVisitor {
        symbol,
        limits,
        accesses: BTreeMap::new(),
    };
    for &(_, init) in &stage.global_inits {
        visitor.record_whole(stage, init);
    }
    if let Err(err) = visit_reachable_functions_with_opts(
        stage,
        ReachableRoots::FlaggedOrEntry,
        VisitOpts {
            dedup: true,
            visit_exprs: true,
            max_depth: Some(MAX_WALK_DEPTH),
        },
        &mut visitor,
    ) {
        err.report_for_stage(stage, Some("stage interface array access"), None, diags);
    }
    visitor.accesses
}

fn collect_stage_varyings(
    stage: &TypedStage,
    is_vertex: bool,
    used_syms: &BTreeSet<SymbolId>,
    texcoord_filter: Option<&BTreeSet<u32>>,
) -> Vec<(VaryingKey, VaryingEndpoint)> {
    let mut out = Vec::new();
    let target_kind = if is_vertex {
        SymbolKind::StageOutput
    } else {
        SymbolKind::StageInput
    };

    for &sym_id in &stage.globals {
        let sym = stage.symbols.symbols.get(sym_id);
        if sym.kind == target_kind {
            if let Type::Struct(def) = stage.types.get(sym.ty)
                && def.is_interface_block
            {
                let blk_name = def
                    .name
                    .clone()
                    .unwrap_or_else(|| format!("__blk_{}", sym_id.raw()));
                for (fidx, field) in def.fields.iter().enumerate() {
                    let loc = field.location.or_else(|| {
                        sym.binding
                            .location
                            .and_then(|base| base.checked_add(fidx as u32))
                    });
                    let key = match loc {
                        Some(l) => VaryingKey::ExplicitLoc(l),
                        None => VaryingKey::BlockMember(blk_name.clone(), field.name.clone()),
                    };
                    out.push((
                        key,
                        VaryingEndpoint {
                            root_sym: sym_id,
                            root_ty: sym.ty,
                            prefix_path: vec![AccessStep::Field(fidx as u32)],
                            ty: field.ty,
                            display_name: field.name.clone(),
                            block_name: Some(blk_name.clone()),
                            explicit_loc: loc,
                            interp: field.interp.or(sym.interp),
                            sampling: field.sampling.or(sym.sampling),
                            span: sym.span,
                            is_compat: false,
                        },
                    ));
                }
            } else {
                let key = match sym.binding.location {
                    Some(l) => VaryingKey::ExplicitLoc(l),
                    None => VaryingKey::Named(sym.name.clone()),
                };
                out.push((
                    key,
                    VaryingEndpoint {
                        root_sym: sym_id,
                        root_ty: sym.ty,
                        prefix_path: Vec::new(),
                        ty: sym.ty,
                        display_name: sym.name.clone(),
                        block_name: None,
                        explicit_loc: sym.binding.location,
                        interp: sym.interp,
                        sampling: sym.sampling,
                        span: sym.span,
                        is_compat: false,
                    },
                ));
            }
        }
    }

    let front_colors = COMPAT_COLOR_VARYINGS
        .into_iter()
        .map(|(front, _, fragment, name, _)| {
            let builtin = if is_vertex { front } else { fragment };
            (builtin, name, VaryingKey::CompatFrontColor(fragment))
        });
    let fog = std::iter::once((
        BuiltinVar::FogFragCoord,
        "__compat_fog_frag_coord",
        VaryingKey::Named("__compat_fog_frag_coord".to_owned()),
    ));
    let back_colors = COMPAT_COLOR_VARYINGS
        .into_iter()
        .filter(|_| is_vertex)
        .map(|(_, back, fragment, _, name)| (back, name, VaryingKey::CompatBackColor(fragment)));
    for (bv, cname, key) in front_colors.chain(fog).chain(back_colors) {
        if let Some((sym_id, sym)) = stage
            .symbols
            .symbols
            .iter()
            .find(|(id, s)| s.kind == SymbolKind::Builtin(bv) && used_syms.contains(id))
        {
            out.push((
                key,
                VaryingEndpoint {
                    root_sym: sym_id,
                    root_ty: sym.ty,
                    prefix_path: Vec::new(),
                    ty: sym.ty,
                    display_name: cname.to_owned(),
                    block_name: None,
                    explicit_loc: None,
                    interp: None,
                    sampling: None,
                    span: sym.span,
                    is_compat: true,
                },
            ));
        }
    }

    if let Some((tc_id, tc_sym)) = stage.symbols.symbols.iter().find(|(id, s)| {
        s.kind == SymbolKind::Builtin(BuiltinVar::TexCoord) && used_syms.contains(id)
    }) && let Type::Array {
        elem,
        size: ArraySize::Constant(n),
        ..
    } = *stage.types.get(tc_sym.ty)
    {
        let indices: Vec<u32> = match texcoord_filter {
            Some(set) => set.iter().copied().filter(|&k| k < n).collect(),
            None => (0..n).collect(),
        };
        for k in indices {
            let cname = format!("__compat_texcoord_{k}");
            out.push((
                VaryingKey::Named(cname.clone()),
                VaryingEndpoint {
                    root_sym: tc_id,
                    root_ty: tc_sym.ty,
                    prefix_path: vec![AccessStep::Index(k)],
                    ty: elem,
                    display_name: cname,
                    block_name: None,
                    explicit_loc: None,
                    interp: None,
                    sampling: None,
                    span: tc_sym.span,
                    is_compat: true,
                },
            ));
        }
    }

    out
}

enum FlattenErr {
    DepthExceeded,
    LimitExceeded,
    UnsupportedType,
}

fn count_varying_leaves(
    ty: TypeId,
    types: &TypeArena,
    max_depth: usize,
    budget: u32,
    depth: usize,
) -> Result<u32, FlattenErr> {
    if depth > max_depth {
        return Err(FlattenErr::DepthExceeded);
    }
    let count = match types.get(ty) {
        Type::Scalar(_) | Type::Vector { .. } => 1u32,
        Type::Matrix { cols, .. } => cols.count(),
        Type::Array {
            elem,
            size: ArraySize::Constant(n),
            ..
        } => {
            if *n == 0 {
                return Ok(0);
            }
            if *n > budget {
                return Err(FlattenErr::LimitExceeded);
            }
            let per = count_varying_leaves(*elem, types, max_depth, budget, depth + 1)?;
            let total = n.checked_mul(per).ok_or(FlattenErr::LimitExceeded)?;
            if total > budget {
                return Err(FlattenErr::LimitExceeded);
            }
            total
        }
        Type::Struct(def) => {
            let mut sum = 0u32;
            for f in &def.fields {
                let rem = budget.saturating_sub(sum);
                let per = count_varying_leaves(f.ty, types, max_depth, rem, depth + 1)?;
                sum = sum.checked_add(per).ok_or(FlattenErr::LimitExceeded)?;
                if sum > budget {
                    return Err(FlattenErr::LimitExceeded);
                }
            }
            sum
        }
        _ => return Err(FlattenErr::UnsupportedType),
    };
    if count > budget {
        Err(FlattenErr::LimitExceeded)
    } else {
        Ok(count)
    }
}

fn flatten_varying_type(
    ty: TypeId,
    types: &TypeArena,
    prefix: &[AccessStep],
    interp: Option<Interpolation>,
    sampling: Option<Sampling>,
    out: &mut Vec<LeafDesc>,
) {
    match types.get(ty).clone() {
        // WARN(spec-reading): bool and bvec varyings are flattened to flat u32/uvec slots because WGSL forbids boolean inter-stage I/O, GLSL 4.60 §4.3.4
        Type::Scalar(s) => {
            let bool_converted = s == ScalarTy::Bool;
            let emitted_s = if bool_converted { ScalarTy::U32 } else { s };
            out.push(LeafDesc {
                path: prefix.to_vec(),
                scalar: emitted_s,
                vec_size: None,
                bool_converted,
                interp,
                sampling,
            });
        }
        Type::Vector { scalar, size } => {
            let bool_converted = scalar == ScalarTy::Bool;
            let emitted_s = if bool_converted {
                ScalarTy::U32
            } else {
                scalar
            };
            out.push(LeafDesc {
                path: prefix.to_vec(),
                scalar: emitted_s,
                vec_size: Some(size),
                bool_converted,
                interp,
                sampling,
            });
        }
        Type::Matrix { scalar, cols, rows } => {
            for c in 0..cols.count() {
                let mut p = prefix.to_vec();
                p.push(AccessStep::Index(c));
                out.push(LeafDesc {
                    path: p,
                    scalar,
                    vec_size: Some(rows),
                    bool_converted: false,
                    interp,
                    sampling,
                });
            }
        }
        Type::Array {
            elem,
            size: ArraySize::Constant(n),
            ..
        } => {
            for i in 0..n {
                let mut p = prefix.to_vec();
                p.push(AccessStep::Index(i));
                flatten_varying_type(elem, types, &p, interp, sampling, out);
            }
        }
        Type::Struct(def) => {
            for (fidx, f) in def.fields.iter().enumerate() {
                let mut p = prefix.to_vec();
                p.push(AccessStep::Field(fidx as u32));
                flatten_varying_type(
                    f.ty,
                    types,
                    &p,
                    f.interp.or(interp),
                    f.sampling.or(sampling),
                    out,
                );
            }
        }
        // Callers pre-validate `ty` with `count_varying_leaves`, so other variants are unreachable.
        _ => {}
    }
}

fn resolve_leaf_interp(
    leaf: &LeafDesc,
    frag_interp: Option<Interpolation>,
    frag_sampling: Option<Sampling>,
    env: &Environment,
) -> (Interpolation, Option<Sampling>) {
    // WARN(spec-reading): interpolation qualifiers follow fragment or vertex precedence per conventions and auto-flat integer varyings, GLSL 4.60 §4.5
    let interp = if env.conventions.follow_fragment_interpolation {
        frag_interp.or(leaf.interp)
    } else {
        leaf.interp.or(frag_interp)
    };
    let sampling = if env.conventions.follow_fragment_interpolation {
        frag_sampling.or(leaf.sampling)
    } else {
        leaf.sampling.or(frag_sampling)
    };

    if leaf.bool_converted
        || (env.conventions.auto_flat_integer_varyings && leaf.scalar.is_integer())
    {
        return (Interpolation::Flat, None);
    }

    let final_interp = interp.unwrap_or(Interpolation::Perspective);
    if final_interp == Interpolation::Flat {
        (Interpolation::Flat, None)
    } else {
        (final_interp, Some(sampling.unwrap_or(Sampling::Center)))
    }
}

fn leaf_type_in(types: &mut TypeArena, scalar: ScalarTy, vec_size: Option<VecSize>) -> TypeId {
    match vec_size {
        Some(size) => types.intern(Type::Vector { scalar, size }),
        None => types.intern(Type::Scalar(scalar)),
    }
}

fn unsupported_compat_fragment_input(
    stage: &TypedStage,
    endpoint: &VaryingEndpoint,
    diags: &mut DiagnosticBag,
) {
    let name = &stage.symbols.symbols.get(endpoint.root_sym).name;
    let span = first_live_use(stage, endpoint.root_sym, diags);
    diags.stage_error(
        stage,
        DiagCode::UnsupportedFeature,
        span,
        format!("compatibility fragment input {name} requires fixed-function state unavailable on this target"),
    );
}

fn plan_and_wire_varyings(
    program: &mut TypedProgram,
    reflection: &mut ProgramReflection,
    env: &Environment,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> VaryingPlan {
    let mut plan = VaryingPlan::default();
    let has_vs = program.stages.contains_key(&StageKind::Vertex);
    let has_fs = program.stages.contains_key(&StageKind::Fragment);

    let vs_used = program
        .stages
        .get(&StageKind::Vertex)
        .map(|s| collect_stage_usage(s, diags).symbols)
        .unwrap_or_default();
    let fs_used = program
        .stages
        .get(&StageKind::Fragment)
        .map(|s| collect_stage_usage(s, diags).symbols)
        .unwrap_or_default();

    let texcoord_filter = program.stages.get(&StageKind::Fragment).and_then(|fs| {
        let tc_id = fs.symbols.symbols.iter().find_map(|(id, s)| {
            (s.kind == SymbolKind::Builtin(BuiltinVar::TexCoord) && fs_used.contains(&id))
                .then_some(id)
        })?;
        let accesses = collect_array_accesses(fs, tc_id, limits, diags);
        (!accesses.contains_key(&None)).then(|| {
            accesses
                .into_keys()
                .flatten()
                .filter_map(|index| u32::try_from(index).ok())
                .collect::<BTreeSet<_>>()
        })
    });

    let mut vs_list = program
        .stages
        .get(&StageKind::Vertex)
        .map(|vs| collect_stage_varyings(vs, true, &vs_used, texcoord_filter.as_ref()))
        .unwrap_or_default();
    vs_list.sort_by_key(|(key, _)| matches!(key, VaryingKey::CompatBackColor(_)));
    vs_list.retain(|(key, _)| has_fs || !matches!(key, VaryingKey::CompatBackColor(_)));
    let mut fs_list = program
        .stages
        .get(&StageKind::Fragment)
        .map(|fs| collect_stage_varyings(fs, false, &fs_used, texcoord_filter.as_ref()))
        .unwrap_or_default();

    for (_, _, fragment, _, back_name) in COMPAT_COLOR_VARYINGS {
        let front_key = VaryingKey::CompatFrontColor(fragment);
        let back_key = VaryingKey::CompatBackColor(fragment);
        if vs_list.iter().any(|(key, _)| *key == back_key)
            && let Some((_, front)) = fs_list.iter().find(|(key, _)| *key == front_key)
        {
            let mut back = front.clone();
            back.display_name = back_name.to_owned();
            fs_list.push((back_key, back));
        }
    }

    let mut fs_by_key: BTreeMap<VaryingKey, VaryingEndpoint> = BTreeMap::new();
    for (k, ep) in &fs_list {
        if let Some(prev) = fs_by_key.get(k) {
            if let Some(fs) = program.stages.get(&StageKind::Fragment) {
                diags.error(
                    DiagCode::LocationOverflow,
                    Some(StageKind::Fragment),
                    Some(&fs.source_map),
                    Some(ep.span),
                    format!(
                        "fragment input `{}` collides with `{}` at the same varying binding",
                        ep.display_name, prev.display_name
                    ),
                );
            }
        } else {
            fs_by_key.insert(k.clone(), ep.clone());
        }
    }
    let mut vs_by_key: BTreeMap<VaryingKey, VaryingEndpoint> = BTreeMap::new();
    for (k, ep) in &vs_list {
        if let Some(prev) = vs_by_key.get(k) {
            if let Some(vs) = program.stages.get(&StageKind::Vertex) {
                diags.error(
                    DiagCode::LocationOverflow,
                    Some(StageKind::Vertex),
                    Some(&vs.source_map),
                    Some(ep.span),
                    format!(
                        "vertex output `{}` collides with `{}` at the same varying binding",
                        ep.display_name, prev.display_name
                    ),
                );
            }
        } else {
            vs_by_key.insert(k.clone(), ep.clone());
        }
    }

    let mut ordered_keys: Vec<VaryingKey> = Vec::new();
    let mut seen_keys: BTreeSet<VaryingKey> = BTreeSet::new();
    for (k, _) in vs_list.iter().chain(fs_list.iter()) {
        if seen_keys.insert(k.clone()) {
            ordered_keys.push(k.clone());
        }
    }

    // WARN(spec-reading): explicit varying locations are placed before implicit ones and matched by location, block member, or name, GLSL 4.60 §4.4.1
    let mut explicit_keys = Vec::new();
    let mut implicit_keys = Vec::new();
    for k in ordered_keys {
        let is_explicit = matches!(k, VaryingKey::ExplicitLoc(_))
            || vs_by_key.get(&k).is_some_and(|e| e.explicit_loc.is_some())
            || fs_by_key.get(&k).is_some_and(|e| e.explicit_loc.is_some());
        if is_explicit {
            explicit_keys.push(k);
        } else {
            implicit_keys.push(k);
        }
    }

    let max_locs = limits.interface.inter_stage_variables;
    let mut used_locs: BTreeSet<u32> = BTreeSet::new();
    let mut demote_vs_roots: BTreeSet<SymbolId> = BTreeSet::new();
    let mut demote_fs_roots: BTreeSet<SymbolId> = BTreeSet::new();
    let mut back_colors = BTreeMap::new();

    for key in explicit_keys.into_iter().chain(implicit_keys) {
        let vs_ep = vs_by_key.get(&key);
        let fs_ep = fs_by_key.get(&key);

        // WARN(spec-reading): unused or fragment-unread vertex varyings are demoted to private globals while live unmatched fragment inputs error, GLSL 4.60 §4.3.4
        if has_vs && has_fs {
            match (vs_ep, fs_ep) {
                (Some(ve), None) => {
                    demote_vs_roots.insert(ve.root_sym);
                    continue;
                }
                (Some(ve), Some(fe)) if !fs_used.contains(&fe.root_sym) => {
                    demote_vs_roots.insert(ve.root_sym);
                    demote_fs_roots.insert(fe.root_sym);
                    continue;
                }
                (None, Some(fe)) if !fs_used.contains(&fe.root_sym) => {
                    demote_fs_roots.insert(fe.root_sym);
                    continue;
                }
                (None, Some(fe)) if fe.is_compat => {
                    unsupported_compat_fragment_input(
                        &program.stages[&StageKind::Fragment],
                        fe,
                        diags,
                    );
                    continue;
                }
                (None, Some(fe)) => {
                    let sm = &program.stages[&StageKind::Fragment].source_map;
                    diags.error(
                        DiagCode::VaryingTypeMismatch,
                        Some(StageKind::Fragment),
                        Some(sm),
                        Some(fe.span),
                        format!(
                            "fragment input `{}` has no matching output in the vertex stage",
                            fe.display_name
                        ),
                    );
                    continue;
                }
                _ => {}
            }
        }

        // WARN(spec-reading): paired vertex and fragment varyings require structural type compatibility under VARYING_COMPATIBLE, GLSL 4.60 §4.3.4
        if let (Some(ve), Some(fe)) = (vs_ep, fs_ep)
            && let (Some(vs), Some(fs)) = (
                program.stages.get(&StageKind::Vertex),
                program.stages.get(&StageKind::Fragment),
            )
            && !TypeArena::types_equal_with(
                &vs.types,
                ve.ty,
                &fs.types,
                fe.ty,
                TypeEqOpts::VARYING_COMPATIBLE,
                64,
            )
        {
            diags.stage_error(
                fs,
                DiagCode::VaryingTypeMismatch,
                Some(fe.span),
                format!(
                    "varying `{}` type does not match vertex stage output",
                    fe.display_name
                ),
            );
            continue;
        }

        let (src_stage_kind, rep_ep) = if let Some(ve) = vs_ep {
            (StageKind::Vertex, ve)
        } else if let Some(fe) = fs_ep {
            (StageKind::Fragment, fe)
        } else {
            continue;
        };

        let room = max_locs.saturating_sub(used_locs.len() as u32);
        let (leaves, err_opt) = {
            let rep_stage = &program.stages[&src_stage_kind];
            match count_varying_leaves(rep_ep.ty, &rep_stage.types, limits.max_type_depth, room, 0)
            {
                Ok(_) => {
                    let mut list = Vec::new();
                    flatten_varying_type(
                        rep_ep.ty,
                        &rep_stage.types,
                        &rep_ep.prefix_path,
                        rep_ep.interp,
                        rep_ep.sampling,
                        &mut list,
                    );
                    (list, None)
                }
                Err(e) => (Vec::new(), Some(e)),
            }
        };

        if let Some(err) = err_opt {
            if matches!(err, FlattenErr::LimitExceeded)
                && matches!(key, VaryingKey::CompatBackColor(_))
                && let Some(fe) = fs_ep
            {
                unsupported_compat_fragment_input(&program.stages[&StageKind::Fragment], fe, diags);
                continue;
            }
            let sm = &program.stages[&src_stage_kind].source_map;
            let (code, msg) = match err {
                FlattenErr::DepthExceeded => (
                    DiagCode::TypeDepthExceeded,
                    format!(
                        "varying `{}` exceeds maximum type depth",
                        rep_ep.display_name
                    ),
                ),
                FlattenErr::LimitExceeded => (
                    DiagCode::InterfaceLimitExceeded,
                    format!(
                        "varying `{}` exceeds maximum inter-stage locations ({max_locs})",
                        rep_ep.display_name
                    ),
                ),
                FlattenErr::UnsupportedType => (
                    DiagCode::TypeMismatch,
                    format!(
                        "varying `{}` has an unsupported inter-stage type",
                        rep_ep.display_name
                    ),
                ),
            };
            diags.error(code, Some(src_stage_kind), Some(sm), Some(rep_ep.span), msg);
            continue;
        }

        let base_explicit = vs_ep
            .and_then(|e| e.explicit_loc)
            .or_else(|| fs_ep.and_then(|e| e.explicit_loc));
        let frag_interp = fs_ep.and_then(|e| e.interp);
        let frag_sampling = fs_ep.and_then(|e| e.sampling);

        let is_direct_single = leaves.len() == 1
            && rep_ep.block_name.is_none()
            && !rep_ep.is_compat
            && !leaves[0].bool_converted
            && leaves[0].path.is_empty();

        if !is_direct_single {
            if let Some(ve) = vs_ep {
                demote_vs_roots.insert(ve.root_sym);
            }
            if let Some(fe) = fs_ep {
                demote_fs_roots.insert(fe.root_sym);
            }
        }

        for (leaf_idx, leaf) in leaves.iter().enumerate() {
            let loc = match base_explicit {
                Some(base) => match base.checked_add(leaf_idx as u32) {
                    Some(l) if loc_within_limit(l, max_locs) => l,
                    Some(_) => {
                        let sm = &program.stages[&src_stage_kind].source_map;
                        diags.error(
                            DiagCode::InterfaceLimitExceeded,
                            Some(src_stage_kind),
                            Some(sm),
                            Some(rep_ep.span),
                            format!(
                                "varying `{}` location exceeds inter-stage limit ({max_locs})",
                                rep_ep.display_name
                            ),
                        );
                        break;
                    }
                    None => {
                        let sm = &program.stages[&src_stage_kind].source_map;
                        diags.error(
                            DiagCode::LocationOverflow,
                            Some(src_stage_kind),
                            Some(sm),
                            Some(rep_ep.span),
                            format!("varying `{}` location overflowed u32", rep_ep.display_name),
                        );
                        break;
                    }
                },
                None => {
                    let mut cand = 0u32;
                    while used_locs.contains(&cand) && cand < max_locs {
                        cand += 1;
                    }
                    if !loc_within_limit(cand, max_locs) || used_locs.contains(&cand) {
                        let sm = &program.stages[&src_stage_kind].source_map;
                        diags.error(
                            DiagCode::InterfaceLimitExceeded,
                            Some(src_stage_kind),
                            Some(sm),
                            Some(rep_ep.span),
                            format!(
                                "program varyings exceed maximum inter-stage locations ({max_locs})"
                            ),
                        );
                        break;
                    }
                    cand
                }
            };
            if !used_locs.insert(loc) {
                let sm = &program.stages[&src_stage_kind].source_map;
                diags.error(
                    DiagCode::LocationOverflow,
                    Some(src_stage_kind),
                    Some(sm),
                    Some(rep_ep.span),
                    format!(
                        "varying `{}` location {loc} collides with another varying",
                        rep_ep.display_name
                    ),
                );
                break;
            }

            let (interp, sampling) = resolve_leaf_interp(leaf, frag_interp, frag_sampling, env);
            let binding = EntryBinding::Location {
                location: loc,
                interp: Some(interp),
                sampling,
                second_blend_source: false,
            };

            let part_name = if let Some(blk) = &rep_ep.block_name {
                if leaves.len() == 1 {
                    format!("{blk}_{}", rep_ep.display_name)
                } else {
                    format!("_v_{blk}_{}_{leaf_idx}", rep_ep.display_name)
                }
            } else if leaves.len() == 1 {
                rep_ep.display_name.clone()
            } else {
                format!("_v_{}_{leaf_idx}", rep_ep.display_name)
            };

            let refl_ty = leaf_type_in(&mut reflection.types, leaf.scalar, leaf.vec_size);
            reflection.varyings.push(VaryingReflection {
                name: rep_ep.display_name.clone(),
                part_name: part_name.clone(),
                location: loc,
                ty: refl_ty,
                interp,
                sampling,
            });

            if let Some(vs) = program.stages.get_mut(&StageKind::Vertex)
                && let Some(ve) = vs_ep
            {
                let emitted_ty = leaf_type_in(&mut vs.types, leaf.scalar, leaf.vec_size);
                if is_direct_single {
                    HirBuilder::new(vs).ensure_global(ve.root_sym);
                    plan.vertex_outputs.push(EntryIoSlot {
                        symbol: ve.root_sym,
                        name: part_name.clone(),
                        ty: emitted_ty,
                        binding,
                    });
                } else {
                    let orig_leaf_ty = if leaf.bool_converted {
                        leaf_type_in(&mut vs.types, ScalarTy::Bool, leaf.vec_size)
                    } else {
                        emitted_ty
                    };
                    let slot_sym = HirBuilder::new(vs).symbol(
                        part_name.clone(),
                        emitted_ty,
                        SymbolKind::StageOutput,
                        ve.span,
                    );
                    plan.vertex_outputs.push(EntryIoSlot {
                        symbol: slot_sym,
                        name: part_name.clone(),
                        ty: emitted_ty,
                        binding,
                    });
                    plan.vertex_copy_outs.push(VaryingCopyOp {
                        root_sym: ve.root_sym,
                        root_ty: ve.root_ty,
                        path: leaf.path.clone(),
                        leaf_sym: slot_sym,
                        back_color_sym: None,
                        orig_leaf_ty,
                        emitted_leaf_ty: emitted_ty,
                        bool_converted: leaf.bool_converted,
                    });
                }
            }

            if let Some(fs) = program.stages.get_mut(&StageKind::Fragment)
                && let Some(fe) = fs_ep
            {
                let emitted_ty = leaf_type_in(&mut fs.types, leaf.scalar, leaf.vec_size);
                if is_direct_single {
                    HirBuilder::new(fs).ensure_global(fe.root_sym);
                    plan.fragment_inputs.push(EntryIoSlot {
                        symbol: fe.root_sym,
                        name: part_name.clone(),
                        ty: emitted_ty,
                        binding,
                    });
                } else {
                    let orig_leaf_ty = if leaf.bool_converted {
                        leaf_type_in(&mut fs.types, ScalarTy::Bool, leaf.vec_size)
                    } else {
                        emitted_ty
                    };
                    let slot_sym = HirBuilder::new(fs).symbol(
                        part_name.clone(),
                        emitted_ty,
                        SymbolKind::StageInput,
                        fe.span,
                    );
                    plan.fragment_inputs.push(EntryIoSlot {
                        symbol: slot_sym,
                        name: part_name.clone(),
                        ty: emitted_ty,
                        binding,
                    });
                    if matches!(key, VaryingKey::CompatBackColor(_)) {
                        back_colors.insert(fe.root_sym, slot_sym);
                    } else {
                        plan.fragment_copy_ins.push(VaryingCopyOp {
                            root_sym: fe.root_sym,
                            root_ty: fe.root_ty,
                            path: leaf.path.clone(),
                            leaf_sym: slot_sym,
                            back_color_sym: None,
                            orig_leaf_ty,
                            emitted_leaf_ty: emitted_ty,
                            bool_converted: leaf.bool_converted,
                        });
                    }
                }
            }
        }
    }

    for copy in &mut plan.fragment_copy_ins {
        copy.back_color_sym = back_colors.get(&copy.root_sym).copied();
    }

    if let Some(vs) = program.stages.get_mut(&StageKind::Vertex) {
        for sym_id in demote_vs_roots {
            vs.symbols.symbols.get_mut(sym_id).kind = SymbolKind::GlobalPrivate;
            HirBuilder::new(vs).ensure_global(sym_id);
        }
    }
    if let Some(fs) = program.stages.get_mut(&StageKind::Fragment) {
        for sym_id in demote_fs_roots {
            fs.symbols.symbols.get_mut(sym_id).kind = SymbolKind::GlobalPrivate;
            HirBuilder::new(fs).ensure_global(sym_id);
        }
    }

    if let Some(dual) = &env.fragment.dual_alpha_test
        && dual.primary_test != dual.secondary_test
        && has_vs
        && has_fs
    {
        let mut cand = 0u32;
        while used_locs.contains(&cand) && cand < max_locs {
            cand += 1;
        }
        if !loc_within_limit(cand, max_locs) || used_locs.contains(&cand) {
            let sm = program
                .stages
                .get(&StageKind::Fragment)
                .map(|s| &s.source_map);
            diags.error(
                DiagCode::InterfaceLimitExceeded,
                Some(StageKind::Fragment),
                sm,
                None,
                format!(
                    "dual alpha test varying exceeds maximum inter-stage locations ({max_locs})"
                ),
            );
        } else {
            used_locs.insert(cand);
            let binding = EntryBinding::Location {
                location: cand,
                interp: Some(Interpolation::Flat),
                sampling: None,
                second_blend_source: false,
            };
            let refl_u32 = reflection.types.intern(Type::Scalar(ScalarTy::U32));
            reflection.varyings.push(VaryingReflection {
                name: "__cutout".to_owned(),
                part_name: "__cutout".to_owned(),
                location: cand,
                ty: refl_u32,
                interp: Interpolation::Flat,
                sampling: None,
            });
            if let Some(vs) = program.stages.get_mut(&StageKind::Vertex) {
                let u32_ty = vs.types.intern(Type::Scalar(ScalarTy::U32));
                let sym = HirBuilder::new(vs).symbol(
                    "__cutout".to_owned(),
                    u32_ty,
                    SymbolKind::StageOutput,
                    Span::SYNTHETIC,
                );
                plan.vertex_outputs.push(EntryIoSlot {
                    symbol: sym,
                    name: "__cutout".to_owned(),
                    ty: u32_ty,
                    binding,
                });
                plan.vertex_cutout_sym = Some(sym);
            }
            if let Some(fs) = program.stages.get_mut(&StageKind::Fragment) {
                let u32_ty = fs.types.intern(Type::Scalar(ScalarTy::U32));
                let sym = HirBuilder::new(fs).symbol(
                    "__cutout".to_owned(),
                    u32_ty,
                    SymbolKind::StageInput,
                    Span::SYNTHETIC,
                );
                plan.fragment_inputs.push(EntryIoSlot {
                    symbol: sym,
                    name: "__cutout".to_owned(),
                    ty: u32_ty,
                    binding,
                });
                plan.fragment_cutout_sym = Some(sym);
            }
        }
    }

    plan
}

fn build_access_expr(
    stage: &mut TypedStage,
    root_sym: SymbolId,
    root_ty: TypeId,
    path: &[AccessStep],
    span: Span,
) -> HirExprId {
    let u32_ty = stage.types.intern(Type::Scalar(ScalarTy::U32));
    let mut cur_expr = HirBuilder::new(stage).expr(HirExprKind::Symbol(root_sym), root_ty, span);
    let mut cur_ty = root_ty;
    // Paths are produced exclusively by `flatten_varying_type` / `collect_stage_varyings` for `root_ty`.
    for &step in path {
        match step {
            AccessStep::Field(fidx) => {
                let next_ty = match stage.types.get(cur_ty) {
                    Type::Struct(def) => def.fields.get(fidx as usize).map_or(cur_ty, |f| f.ty),
                    _ => cur_ty,
                };
                cur_expr = HirBuilder::new(stage).expr(
                    HirExprKind::Field {
                        base: cur_expr,
                        field_index: fidx,
                    },
                    next_ty,
                    span,
                );
                cur_ty = next_ty;
            }
            AccessStep::Index(i) => {
                let next_ty = match stage.types.get(cur_ty).clone() {
                    Type::Array { elem, .. } => elem,
                    Type::Matrix { scalar, rows, .. } => {
                        stage.types.intern(Type::Vector { scalar, size: rows })
                    }
                    Type::Vector { scalar, .. } => stage.types.intern(Type::Scalar(scalar)),
                    _ => cur_ty,
                };
                let idx_expr = HirBuilder::new(stage).expr(
                    HirExprKind::Const(ConstValue::U32(i)),
                    u32_ty,
                    span,
                );
                cur_expr = HirBuilder::new(stage).expr(
                    HirExprKind::Index {
                        base: cur_expr,
                        index: idx_expr,
                    },
                    next_ty,
                    span,
                );
                cur_ty = next_ty;
            }
        }
    }
    cur_expr
}

fn find_uniform_field(stage: &TypedStage, name: &str) -> Option<(SymbolId, u32, TypeId)> {
    for &gid in &stage.globals {
        let sym = stage.symbols.symbols.get(gid);
        if matches!(sym.kind, SymbolKind::UniformBlock { .. })
            && let Type::Struct(def) = stage.types.get(sym.ty)
            && let Some((idx, field)) = def.fields.iter().enumerate().find(|(_, f)| f.name == name)
        {
            return Some((gid, idx as u32, field.ty));
        }
    }
    None
}

fn find_uniform_field_by_suffix(
    stage: &TypedStage,
    suffix: &str,
) -> Option<(SymbolId, u32, TypeId)> {
    for &gid in &stage.globals {
        let sym = stage.symbols.symbols.get(gid);
        if matches!(sym.kind, SymbolKind::UniformBlock { .. })
            && let Type::Struct(def) = stage.types.get(sym.ty)
            && let Some((idx, field)) = def
                .fields
                .iter()
                .enumerate()
                .find(|(_, f)| f.name.ends_with(suffix))
        {
            return Some((gid, idx as u32, field.ty));
        }
    }
    None
}

fn make_uniform_field_read(
    stage: &mut TypedStage,
    block_sym: SymbolId,
    field_index: u32,
    field_ty: TypeId,
) -> HirExprId {
    let block_ty = stage.symbols.symbols.get(block_sym).ty;
    let base =
        HirBuilder::new(stage).expr(HirExprKind::Symbol(block_sym), block_ty, Span::SYNTHETIC);
    HirBuilder::new(stage).expr(
        HirExprKind::Field { base, field_index },
        field_ty,
        Span::SYNTHETIC,
    )
}

fn make_mat4_const(stage: &mut TypedStage, cols: [[f32; 4]; 4]) -> HirExprId {
    let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
    let vec4_ty = stage.types.intern(Type::Vector {
        scalar: ScalarTy::F32,
        size: VecSize::Four,
    });
    let mat4_ty = stage.types.intern(Type::Matrix {
        scalar: ScalarTy::F32,
        cols: VecSize::Four,
        rows: VecSize::Four,
    });
    let mut col_exprs = Vec::with_capacity(4);
    for col in cols {
        let mut comps = Vec::with_capacity(4);
        for v in col {
            comps.push(HirBuilder::new(stage).expr(
                HirExprKind::Const(ConstValue::F32(v)),
                f32_ty,
                Span::SYNTHETIC,
            ));
        }
        col_exprs.push(HirBuilder::new(stage).expr(
            HirExprKind::Compose {
                ty: vec4_ty,
                components: comps,
            },
            vec4_ty,
            Span::SYNTHETIC,
        ));
    }
    HirBuilder::new(stage).expr(
        HirExprKind::Compose {
            ty: mat4_ty,
            components: col_exprs,
        },
        mat4_ty,
        Span::SYNTHETIC,
    )
}

fn make_mat3_identity(stage: &mut TypedStage) -> HirExprId {
    let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
    let vec3_ty = stage.types.intern(Type::Vector {
        scalar: ScalarTy::F32,
        size: VecSize::Three,
    });
    let mat3_ty = stage.types.intern(Type::Matrix {
        scalar: ScalarTy::F32,
        cols: VecSize::Three,
        rows: VecSize::Three,
    });
    let cols = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let mut col_exprs = Vec::with_capacity(3);
    for col in cols {
        let comps = col
            .into_iter()
            .map(|v| {
                HirBuilder::new(stage).expr(
                    HirExprKind::Const(ConstValue::F32(v)),
                    f32_ty,
                    Span::SYNTHETIC,
                )
            })
            .collect();
        col_exprs.push(HirBuilder::new(stage).expr(
            HirExprKind::Compose {
                ty: vec3_ty,
                components: comps,
            },
            vec3_ty,
            Span::SYNTHETIC,
        ));
    }
    HirBuilder::new(stage).expr(
        HirExprKind::Compose {
            ty: mat3_ty,
            components: col_exprs,
        },
        mat3_ty,
        Span::SYNTHETIC,
    )
}

fn mat4_upper_mat3(
    stage: &mut TypedStage,
    mut make_mat4: impl FnMut(&mut TypedStage) -> HirExprId,
) -> HirExprId {
    let u32_ty = stage.types.intern(Type::Scalar(ScalarTy::U32));
    let vec4_ty = stage.types.intern(Type::Vector {
        scalar: ScalarTy::F32,
        size: VecSize::Four,
    });
    let vec3_ty = stage.types.intern(Type::Vector {
        scalar: ScalarTy::F32,
        size: VecSize::Three,
    });
    let mat3_ty = stage.types.intern(Type::Matrix {
        scalar: ScalarTy::F32,
        cols: VecSize::Three,
        rows: VecSize::Three,
    });
    let mut cols = Vec::with_capacity(3);
    for c in 0..3u32 {
        let base = make_mat4(stage);
        let idx = HirBuilder::new(stage).expr(
            HirExprKind::Const(ConstValue::U32(c)),
            u32_ty,
            Span::SYNTHETIC,
        );
        let col4 = HirBuilder::new(stage).expr(
            HirExprKind::Index { base, index: idx },
            vec4_ty,
            Span::SYNTHETIC,
        );
        let col3 = HirBuilder::new(stage).expr(
            HirExprKind::Swizzle {
                base: col4,
                indices: [0, 1, 2, 0],
                len: 3,
            },
            vec3_ty,
            Span::SYNTHETIC,
        );
        cols.push(col3);
    }
    HirBuilder::new(stage).expr(
        HirExprKind::Compose {
            ty: mat3_ty,
            components: cols,
        },
        mat3_ty,
        Span::SYNTHETIC,
    )
}

fn emit_compat_matrix_and_fog_inits(
    stage: &mut TypedStage,
    env: &Environment,
    used: &BTreeSet<SymbolId>,
    out_stmts: &mut Vec<HirStmtId>,
    diags: &mut DiagnosticBag,
) {
    let span = Span::SYNTHETIC;
    let mode = env.vertex.compat_matrices;
    let mat4_ty = stage.types.intern(Type::Matrix {
        scalar: ScalarTy::F32,
        cols: VecSize::Four,
        rows: VecSize::Four,
    });
    let mat3_ty = stage.types.intern(Type::Matrix {
        scalar: ScalarTy::F32,
        cols: VecSize::Three,
        rows: VecSize::Three,
    });

    let compat_matrix_vars = [
        (BuiltinVar::ModelViewMatrix, "gl_ModelViewMatrix"),
        (BuiltinVar::ProjectionMatrix, "gl_ProjectionMatrix"),
        (
            BuiltinVar::ModelViewProjectionMatrix,
            "gl_ModelViewProjectionMatrix",
        ),
        (BuiltinVar::TextureMatrix, "gl_TextureMatrix"),
        (BuiltinVar::NormalMatrix, "gl_NormalMatrix"),
        (
            BuiltinVar::ModelViewMatrixInverse,
            "gl_ModelViewMatrixInverse",
        ),
        (
            BuiltinVar::ProjectionMatrixInverse,
            "gl_ProjectionMatrixInverse",
        ),
        (
            BuiltinVar::ModelViewProjectionMatrixInverse,
            "gl_ModelViewProjectionMatrixInverse",
        ),
        (BuiltinVar::TextureMatrixInverse, "gl_TextureMatrixInverse"),
        (
            BuiltinVar::ModelViewMatrixTranspose,
            "gl_ModelViewMatrixTranspose",
        ),
        (
            BuiltinVar::ProjectionMatrixTranspose,
            "gl_ProjectionMatrixTranspose",
        ),
        (
            BuiltinVar::ModelViewProjectionMatrixTranspose,
            "gl_ModelViewProjectionMatrixTranspose",
        ),
        (
            BuiltinVar::TextureMatrixTranspose,
            "gl_TextureMatrixTranspose",
        ),
        (
            BuiltinVar::ModelViewMatrixInverseTranspose,
            "gl_ModelViewMatrixInverseTranspose",
        ),
        (
            BuiltinVar::ProjectionMatrixInverseTranspose,
            "gl_ProjectionMatrixInverseTranspose",
        ),
        (
            BuiltinVar::ModelViewProjectionMatrixInverseTranspose,
            "gl_ModelViewProjectionMatrixInverseTranspose",
        ),
        (
            BuiltinVar::TextureMatrixInverseTranspose,
            "gl_TextureMatrixInverseTranspose",
        ),
    ];

    let mut found: BTreeMap<BuiltinVar, (SymbolId, &'static str, Span)> = BTreeMap::new();
    for (var, name) in compat_matrix_vars {
        if let Some(sym_id) = HirBuilder::new(stage).find_builtin(var) {
            let sym_span = stage.symbols.symbols.get(sym_id).span;
            stage.symbols.symbols.get_mut(sym_id).kind = SymbolKind::GlobalPrivate;
            HirBuilder::new(stage).ensure_global(sym_id);
            if used.contains(&sym_id) {
                found.insert(var, (sym_id, name, sym_span));
            }
        }
    }

    if !found.is_empty() {
        // WARN(spec-reading): compatibility matrix built-ins require host CompatMatrixMode and backing uniforms rather than defaulting to identity, GLSL 4.60 §7.4
        if mode == CompatMatrixMode::None {
            for (_, name, sym_span) in found.values() {
                diags.error(DiagCode::UndeclaredResource, Some(stage.stage), Some(&stage.source_map), Some(*sym_span), format!(
                        "compatibility matrix built-in `{name}` requires Environment::vertex.compat_matrices to be configured"
                    ));
            }
        } else {
            let ident4 = [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ];
            let ortho_proj = [
                [2.0, 0.0, 0.0, 0.0],
                [0.0, 2.0, 0.0, 0.0],
                [0.0, 0.0, -1.0, 0.0],
                [-1.0, -1.0, 0.0, 1.0],
            ];
            let ortho_proj_inv = [
                [0.5, 0.0, 0.0, 0.0],
                [0.0, 0.5, 0.0, 0.0],
                [0.0, 0.0, -1.0, 0.0],
                [0.5, 0.5, 0.0, 1.0],
            ];
            let light_mat = [
                [1.0 / 256.0, 0.0, 0.0, 0.0],
                [0.0, 1.0 / 256.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [1.0 / 32.0, 1.0 / 32.0, 0.0, 1.0],
            ];
            let light_mat_inv = [
                [256.0, 0.0, 0.0, 0.0],
                [0.0, 256.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [-8.0, -8.0, 0.0, 1.0],
            ];
            let light_mat_transpose = [
                [1.0 / 256.0, 0.0, 0.0, 1.0 / 32.0],
                [0.0, 1.0 / 256.0, 0.0, 1.0 / 32.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ];
            let light_mat_inv_transpose = [
                [256.0, 0.0, 0.0, -8.0],
                [0.0, 256.0, 0.0, -8.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ];

            let read_mat_uniform = |stage: &mut TypedStage,
                                    diags: &mut DiagnosticBag,
                                    uname: &str,
                                    builtin_name: &str,
                                    sym_span: Span|
             -> Option<HirExprId> {
                if let Some((b, i, t)) = find_uniform_field(stage, uname) {
                    Some(make_uniform_field_read(stage, b, i, t))
                } else {
                    diags.error(DiagCode::UndeclaredResource, Some(stage.stage), Some(&stage.source_map), Some(sym_span), format!(
                                "compatibility built-in `{builtin_name}` requires uniform `{uname}` in a uniform block"
                            ));
                    None
                }
            };

            let make_mv = |stage: &mut TypedStage,
                           diags: &mut DiagnosticBag,
                           bname: &str,
                           sym_span: Span| match mode {
                CompatMatrixMode::Gbuffers => {
                    read_mat_uniform(stage, diags, "gbufferModelView", bname, sym_span)
                }
                CompatMatrixMode::Shadow => {
                    read_mat_uniform(stage, diags, "shadowModelView", bname, sym_span)
                }
                CompatMatrixMode::FullscreenQuad => Some(make_mat4_const(stage, ident4)),
                CompatMatrixMode::None => None,
            };
            let make_proj = |stage: &mut TypedStage,
                             diags: &mut DiagnosticBag,
                             bname: &str,
                             sym_span: Span| match mode {
                CompatMatrixMode::Gbuffers => {
                    read_mat_uniform(stage, diags, "gbufferProjection", bname, sym_span)
                }
                CompatMatrixMode::Shadow => {
                    read_mat_uniform(stage, diags, "shadowProjection", bname, sym_span)
                }
                CompatMatrixMode::FullscreenQuad => Some(make_mat4_const(stage, ortho_proj)),
                CompatMatrixMode::None => None,
            };
            let make_mv_inv = |stage: &mut TypedStage,
                               diags: &mut DiagnosticBag,
                               bname: &str,
                               sym_span: Span| match mode {
                CompatMatrixMode::Gbuffers => {
                    read_mat_uniform(stage, diags, "gbufferModelViewInverse", bname, sym_span)
                }
                CompatMatrixMode::Shadow => {
                    read_mat_uniform(stage, diags, "shadowModelViewInverse", bname, sym_span)
                }
                CompatMatrixMode::FullscreenQuad => Some(make_mat4_const(stage, ident4)),
                CompatMatrixMode::None => None,
            };
            let make_proj_inv = |stage: &mut TypedStage,
                                 diags: &mut DiagnosticBag,
                                 bname: &str,
                                 sym_span: Span| match mode {
                CompatMatrixMode::Gbuffers => {
                    read_mat_uniform(stage, diags, "gbufferProjectionInverse", bname, sym_span)
                }
                CompatMatrixMode::Shadow => {
                    read_mat_uniform(stage, diags, "shadowProjectionInverse", bname, sym_span)
                }
                CompatMatrixMode::FullscreenQuad => Some(make_mat4_const(stage, ortho_proj_inv)),
                CompatMatrixMode::None => None,
            };

            let mul_mat4 = |stage: &mut TypedStage, lhs: HirExprId, rhs: HirExprId| {
                HirBuilder::new(stage).bin(BinaryOp::Mul, lhs, rhs, mat4_ty, span)
            };
            let transpose_mat4 = |stage: &mut TypedStage, base: HirExprId| {
                HirBuilder::new(stage).builtin_call(BuiltinFn::Transpose, vec![base], mat4_ty, span)
            };
            let assign_mat = |stage: &mut TypedStage,
                              out: &mut Vec<HirStmtId>,
                              sym: SymbolId,
                              rhs: HirExprId,
                              ty: TypeId| {
                let mut b = HirBuilder::new(stage);
                let lhs = b.expr(HirExprKind::Symbol(sym), ty, span);
                out.push(b.assign_stmt(lhs, rhs, span));
            };

            if let Some(&(sym, bname, sym_span)) = found.get(&BuiltinVar::ModelViewMatrix)
                && let Some(rhs) = make_mv(stage, diags, bname, sym_span)
            {
                assign_mat(stage, out_stmts, sym, rhs, mat4_ty);
            }
            if let Some(&(sym, bname, sym_span)) = found.get(&BuiltinVar::ProjectionMatrix)
                && let Some(rhs) = make_proj(stage, diags, bname, sym_span)
            {
                assign_mat(stage, out_stmts, sym, rhs, mat4_ty);
            }
            if let Some(&(sym, bname, sym_span)) = found.get(&BuiltinVar::ModelViewProjectionMatrix)
            {
                let mvp_opt = match mode {
                    CompatMatrixMode::FullscreenQuad => Some(make_mat4_const(stage, ortho_proj)),
                    CompatMatrixMode::Gbuffers | CompatMatrixMode::Shadow => {
                        let p = make_proj(stage, diags, bname, sym_span);
                        let mv = make_mv(stage, diags, bname, sym_span);
                        match (p, mv) {
                            (Some(p), Some(mv)) => Some(mul_mat4(stage, p, mv)),
                            _ => None,
                        }
                    }
                    CompatMatrixMode::None => None,
                };
                if let Some(mvp) = mvp_opt {
                    assign_mat(stage, out_stmts, sym, mvp, mat4_ty);
                }
            }
            if let Some(&(sym, bname, sym_span)) = found.get(&BuiltinVar::ModelViewMatrixInverse)
                && let Some(rhs) = make_mv_inv(stage, diags, bname, sym_span)
            {
                assign_mat(stage, out_stmts, sym, rhs, mat4_ty);
            }
            if let Some(&(sym, bname, sym_span)) = found.get(&BuiltinVar::ProjectionMatrixInverse)
                && let Some(rhs) = make_proj_inv(stage, diags, bname, sym_span)
            {
                assign_mat(stage, out_stmts, sym, rhs, mat4_ty);
            }
            if let Some(&(sym, bname, sym_span)) =
                found.get(&BuiltinVar::ModelViewProjectionMatrixInverse)
            {
                let mvi = make_mv_inv(stage, diags, bname, sym_span);
                let pi = make_proj_inv(stage, diags, bname, sym_span);
                if let (Some(mvi), Some(pi)) = (mvi, pi) {
                    let mvp_inv = mul_mat4(stage, mvi, pi);
                    assign_mat(stage, out_stmts, sym, mvp_inv, mat4_ty);
                }
            }
            // WARN(spec-reading): gl_NormalMatrix is derived as the upper 3x3 of modelView (valid for orthonormal transforms) rather than inverse-transpose, GLSL 4.60 §7.4
            if let Some(&(sym, bname, sym_span)) = found.get(&BuiltinVar::NormalMatrix) {
                let nm_opt = match mode {
                    CompatMatrixMode::Gbuffers | CompatMatrixMode::Shadow => {
                        let uname = if mode == CompatMatrixMode::Gbuffers {
                            "gbufferModelView"
                        } else {
                            "shadowModelView"
                        };
                        if find_uniform_field(stage, uname).is_some() {
                            Some(mat4_upper_mat3(stage, |st| {
                                let (b, i, t) = find_uniform_field(st, uname).unwrap();
                                make_uniform_field_read(st, b, i, t)
                            }))
                        } else {
                            diags.stage_error(
                                stage,
                                DiagCode::UndeclaredResource,
                                Some(sym_span),
                                format!(
                                    "compatibility built-in `{bname}` requires uniform `{uname}` in a uniform block"
                                ),
                            );
                            None
                        }
                    }
                    CompatMatrixMode::FullscreenQuad => Some(make_mat3_identity(stage)),
                    CompatMatrixMode::None => None,
                };
                if let Some(nm) = nm_opt {
                    assign_mat(stage, out_stmts, sym, nm, mat3_ty);
                }
            }

            let transpose_sources = [
                (BuiltinVar::ModelViewMatrixTranspose, 0u8),
                (BuiltinVar::ProjectionMatrixTranspose, 1),
                (BuiltinVar::ModelViewMatrixInverseTranspose, 2),
                (BuiltinVar::ProjectionMatrixInverseTranspose, 3),
                (BuiltinVar::ModelViewProjectionMatrixTranspose, 4),
                (BuiltinVar::ModelViewProjectionMatrixInverseTranspose, 5),
            ];
            for (var, kind) in transpose_sources {
                let Some(&(sym, bname, sym_span)) = found.get(&var) else {
                    continue;
                };
                let base_opt = match kind {
                    0 => make_mv(stage, diags, bname, sym_span),
                    1 => make_proj(stage, diags, bname, sym_span),
                    2 => make_mv_inv(stage, diags, bname, sym_span),
                    3 => make_proj_inv(stage, diags, bname, sym_span),
                    4 => match (
                        make_proj(stage, diags, bname, sym_span),
                        make_mv(stage, diags, bname, sym_span),
                    ) {
                        (Some(p), Some(mv)) => Some(mul_mat4(stage, p, mv)),
                        _ => None,
                    },
                    _ => match (
                        make_mv_inv(stage, diags, bname, sym_span),
                        make_proj_inv(stage, diags, bname, sym_span),
                    ) {
                        (Some(mvi), Some(pi)) => Some(mul_mat4(stage, mvi, pi)),
                        _ => None,
                    },
                };
                if let Some(base) = base_opt {
                    let tr = transpose_mat4(stage, base);
                    assign_mat(stage, out_stmts, sym, tr, mat4_ty);
                }
            }

            // WARN(spec-reading): gl_TextureMatrix slots 1 and 2 use Minecraft lightmap affine transform in Gbuffers/Shadow modes and identity elsewhere, no rule found
            for (tex_bv, light) in [
                (BuiltinVar::TextureMatrix, light_mat),
                (BuiltinVar::TextureMatrixInverse, light_mat_inv),
                (BuiltinVar::TextureMatrixTranspose, light_mat_transpose),
                (
                    BuiltinVar::TextureMatrixInverseTranspose,
                    light_mat_inv_transpose,
                ),
            ] {
                if let Some(&(sym, name, _)) = found.get(&tex_bv) {
                    let arr_ty = stage.symbols.symbols.get(sym).ty;
                    let extent = env.glsl_limits.max_texture_coords;
                    let Type::Array {
                        size: ArraySize::Constant(count),
                        ..
                    } = *stage.types.get(arr_ty)
                    else {
                        let use_span = first_live_use(stage, sym, diags);
                        diags.stage_error(
                            stage,
                            DiagCode::InternalError,
                            use_span,
                            format!("{name} has no resolved texture matrix extent"),
                        );
                        continue;
                    };
                    if extent <= 0 || count != extent as u32 {
                        let use_span = first_live_use(stage, sym, diags);
                        diags.stage_error(
                            stage,
                            DiagCode::InvalidArraySize,
                            use_span,
                            format!(
                                "{name} has extent {count}, expected a positive gl_MaxTextureCoords extent ({extent})"
                            ),
                        );
                        continue;
                    }
                    let mut elems = Vec::with_capacity(count as usize);
                    for idx in 0..count {
                        let mat_vals = if matches!(
                            mode,
                            CompatMatrixMode::Gbuffers | CompatMatrixMode::Shadow
                        ) && (idx == 1 || idx == 2)
                        {
                            light
                        } else {
                            ident4
                        };
                        elems.push(make_mat4_const(stage, mat_vals));
                    }
                    let arr_expr = HirBuilder::new(stage).expr(
                        HirExprKind::Compose {
                            ty: arr_ty,
                            components: elems,
                        },
                        arr_ty,
                        span,
                    );
                    assign_mat(stage, out_stmts, sym, arr_expr, arr_ty);
                }
            }
        }
    }

    // WARN(spec-reading): gl_Fog is synthesized from host _fog_color and _fog (density, start, end, scale) uniform fields, GLSL 4.60 §7.4
    if let Some(fog_sym) = HirBuilder::new(stage).find_builtin(BuiltinVar::Fog) {
        let fog_span = stage.symbols.symbols.get(fog_sym).span;
        stage.symbols.symbols.get_mut(fog_sym).kind = SymbolKind::GlobalPrivate;
        HirBuilder::new(stage).ensure_global(fog_sym);
        if used.contains(&fog_sym) {
            if let Some((c_blk, c_idx, c_ty)) = find_uniform_field_by_suffix(stage, "_fog_color")
                && let Some((f_blk, f_idx, f_ty)) = find_uniform_field_by_suffix(stage, "_fog")
            {
                let fog_ty = stage.symbols.symbols.get(fog_sym).ty;
                let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
                let color_e = make_uniform_field_read(stage, c_blk, c_idx, c_ty);
                let f0 = make_uniform_field_read(stage, f_blk, f_idx, f_ty);
                let f1 = make_uniform_field_read(stage, f_blk, f_idx, f_ty);
                let f2 = make_uniform_field_read(stage, f_blk, f_idx, f_ty);
                let f3 = make_uniform_field_read(stage, f_blk, f_idx, f_ty);
                let density = HirBuilder::new(stage).expr(
                    HirExprKind::Swizzle {
                        base: f0,
                        indices: [0, 0, 0, 0],
                        len: 1,
                    },
                    f32_ty,
                    span,
                );
                let start = HirBuilder::new(stage).expr(
                    HirExprKind::Swizzle {
                        base: f1,
                        indices: [1, 0, 0, 0],
                        len: 1,
                    },
                    f32_ty,
                    span,
                );
                let end = HirBuilder::new(stage).expr(
                    HirExprKind::Swizzle {
                        base: f2,
                        indices: [2, 0, 0, 0],
                        len: 1,
                    },
                    f32_ty,
                    span,
                );
                let scale = HirBuilder::new(stage).expr(
                    HirExprKind::Swizzle {
                        base: f3,
                        indices: [3, 0, 0, 0],
                        len: 1,
                    },
                    f32_ty,
                    span,
                );
                let composed = HirBuilder::new(stage).expr(
                    HirExprKind::Compose {
                        ty: fog_ty,
                        components: vec![color_e, density, start, end, scale],
                    },
                    fog_ty,
                    span,
                );
                let lhs = HirBuilder::new(stage).expr(HirExprKind::Symbol(fog_sym), fog_ty, span);
                out_stmts.push(HirBuilder::new(stage).assign_stmt(lhs, composed, span));
            } else {
                diags.error(DiagCode::UndeclaredResource, Some(stage.stage), Some(&stage.source_map), Some(fog_span), "compatibility built-in `gl_Fog` requires `_fog_color` and `_fog` uniforms in a uniform block");
            }
        }
    }
}

fn ensure_subgroup_invocation_slot(
    stage: &mut TypedStage,
    inputs: &mut Vec<EntryIoSlot>,
) -> SymbolId {
    let binding = EntryBinding::BuiltIn(BuiltinVar::SubgroupInvocationId);
    if let Some(slot) = inputs.iter().find(|slot| slot.binding == binding) {
        return slot.symbol;
    }
    let name = "gl_SubgroupInvocationID";
    let ty = stage.types.scalar(ScalarTy::U32);
    let mut b = HirBuilder::new(stage);
    let symbol =
        b.find_or_alloc_builtin(BuiltinVar::SubgroupInvocationId, name, ty, Span::SYNTHETIC);
    b.ensure_global(symbol);
    inputs.push(EntryIoSlot {
        symbol,
        name: name.to_owned(),
        ty,
        binding,
    });
    symbol
}

fn uses_subgroup_invocation_id(stage: &TypedStage, usage: &StageUsage) -> bool {
    usage.needs_subgroup_invocation_id
        || stage.symbols.symbols.iter().any(|(id, sym)| {
            sym.kind == SymbolKind::Builtin(BuiltinVar::SubgroupInvocationId)
                && usage.symbols.contains(&id)
        })
}

fn wire_subgroup_builtins(
    stage: &mut TypedStage,
    usage: &StageUsage,
    inputs: &mut Vec<EntryIoSlot>,
    prelude_stmts: &mut Vec<HirStmtId>,
) {
    let masks = [
        (BuiltinVar::SubgroupEqMask, SubgroupLaneMask::Eq),
        (BuiltinVar::SubgroupLtMask, SubgroupLaneMask::Lt),
        (BuiltinVar::SubgroupLeMask, SubgroupLaneMask::Le),
        (BuiltinVar::SubgroupGeMask, SubgroupLaneMask::Ge),
        (BuiltinVar::SubgroupGtMask, SubgroupLaneMask::Gt),
    ];
    if uses_subgroup_invocation_id(stage, usage) {
        ensure_subgroup_invocation_slot(stage, inputs);
    }
    let span = Span::SYNTHETIC;
    for (builtin, mask) in masks {
        if let Some(symbol) = HirBuilder::new(stage).find_builtin(builtin)
            && usage.symbols.contains(&symbol)
        {
            stage.symbols.symbols.get_mut(symbol).kind = SymbolKind::GlobalPrivate;
            let lane = ensure_subgroup_invocation_slot(stage, inputs);
            let mut b = HirBuilder::new(stage);
            b.ensure_global(symbol);
            let lane = b.sym(lane, span);
            let value = b.subgroup_lane_mask(lane, mask, span);
            let lhs = b.sym(symbol, span);
            prelude_stmts.push(b.assign_stmt(lhs, value, span));
        }
    }
}

fn collect_assigned_root_syms_stmts(
    stage: &TypedStage,
    stmts: &[HirStmtId],
    out: &mut BTreeSet<SymbolId>,
) {
    struct AssignedRootVisitor<'a> {
        out: &'a mut BTreeSet<SymbolId>,
    }

    impl HirVisitor for AssignedRootVisitor<'_> {
        fn visit_expr(&mut self, stage: &TypedStage, id: HirExprId) -> VisitControl {
            if let HirExprKind::Assign { lhs, .. } = &stage.exprs.get(id).kind
                && let Ok(Some(sym)) = expr_root_symbol(stage, *lhs)
            {
                self.out.insert(sym);
            }
            VisitControl::Continue
        }
    }

    let mut visitor = AssignedRootVisitor { out };
    let _ = visit_stmts_with_opts(
        stage,
        stmts,
        VisitOpts {
            dedup: true,
            visit_exprs: true,
            max_depth: Some(MAX_WALK_DEPTH),
        },
        &mut visitor,
    );
}

#[allow(clippy::too_many_arguments)]
fn wire_vertex_index_pair(
    stage: &mut TypedStage,
    used: &BTreeSet<SymbolId>,
    (index, name, id): (BuiltinVar, &str, BuiltinVar),
    force_input: bool,
    (inputs, prelude): (&mut Vec<EntryIoSlot>, &mut Vec<HirStmtId>),
    id_override: Option<&str>,
    hooks: &mut HostHooks<'_>,
    reflection: &ProgramReflection,
    diags: &mut DiagnosticBag,
) -> Option<SymbolId> {
    let span = Span::SYNTHETIC;
    let u32_ty = stage.types.scalar(ScalarTy::U32);
    let i32_ty = stage.types.scalar(ScalarTy::I32);
    let index_sym = HirBuilder::new(stage).find_builtin(index);
    let id_sym = HirBuilder::new(stage).find_builtin(id);

    // WARN(spec-reading): keeps synthesized backend inputs unsigned and initializes signed GLSL indices from them, GLSL 4.60 §7.1.1
    let (raw, source_index) = match index_sym {
        Some(sym) if stage.symbols.symbols[sym].ty == u32_ty => (Some(sym), None),
        Some(sym) if stage.symbols.symbols[sym].ty == i32_ty => {
            let source = stage.symbols.symbols.get_mut(sym);
            source.kind = SymbolKind::GlobalPrivate;
            source.name = format!("__signed_{name}");
            HirBuilder::new(stage).ensure_global(sym);
            (None, Some(sym))
        }
        Some(sym) => {
            diags.stage_error(
                stage,
                DiagCode::InternalError,
                Some(stage.symbols.symbols[sym].span),
                format!("invalid type for vertex input `{name}`"),
            );
            return None;
        }
        None => (None, None),
    };

    if let Some(sym) = id_sym {
        stage.symbols.symbols.get_mut(sym).kind = SymbolKind::GlobalPrivate;
        HirBuilder::new(stage).ensure_global(sym);
    }
    if !force_input
        && !index_sym.is_some_and(|sym| used.contains(&sym))
        && !id_sym.is_some_and(|sym| used.contains(&sym))
    {
        return None;
    }

    let mut b = HirBuilder::new(stage);
    let raw = raw.unwrap_or_else(|| b.symbol(name, u32_ty, SymbolKind::Builtin(index), span));
    b.ensure_global(raw);
    inputs.push(EntryIoSlot {
        symbol: raw,
        name: name.to_owned(),
        ty: u32_ty,
        binding: EntryBinding::BuiltIn(index),
    });

    // WARN(spec-reading): uses the host vertex-ID override when supplied and otherwise shares the hardware index for each signed alias, GLSL 4.60 §7.1.1
    for (source, custom) in [(source_index, None), (id_sym, id_override)] {
        if let Some(sym) = source.filter(|sym| used.contains(sym)) {
            let rhs = if let Some(expr) = custom {
                parse_and_lower_expr(
                    stage,
                    expr,
                    i32_ty,
                    "vertex.vertex_id_expr",
                    hooks,
                    reflection,
                    &[],
                    diags,
                )
                .map(|rhs| {
                    prelude.extend(rhs.statements);
                    rhs.value
                })
            } else {
                let mut b = HirBuilder::new(stage);
                let value = b.sym(raw, span);
                Some(b.coerce(value, Coercion::UintToInt, i32_ty, span))
            };
            if let Some(rhs) = rhs {
                let mut b = HirBuilder::new(stage);
                let lhs = b.sym(sym, span);
                prelude.push(b.assign_stmt(lhs, rhs, span));
            }
        }
    }
    Some(raw)
}

fn wire_i32_or_direct_builtins(
    stage: &mut TypedStage,
    used: &BTreeSet<SymbolId>,
    list: &[(BuiltinVar, &str)],
    inputs: &mut Vec<EntryIoSlot>,
    prelude_stmts: &mut Vec<HirStmtId>,
) {
    let span = Span::SYNTHETIC;
    let u32_ty = stage.types.scalar(ScalarTy::U32);
    let i32_ty = stage.types.scalar(ScalarTy::I32);
    for &(bv, bname) in list {
        if let Some(sym_id) = HirBuilder::new(stage).find_builtin(bv)
            && used.contains(&sym_id)
        {
            let sym_ty = stage.symbols.symbols.get(sym_id).ty;
            if matches!(stage.types.get(sym_ty), Type::Scalar(ScalarTy::I32)) {
                stage.symbols.symbols.get_mut(sym_id).kind = SymbolKind::GlobalPrivate;
                let mut b = HirBuilder::new(stage);
                b.ensure_global(sym_id);
                let raw = b.symbol(
                    format!("__raw_{bname}"),
                    u32_ty,
                    SymbolKind::Builtin(bv),
                    span,
                );
                inputs.push(EntryIoSlot {
                    symbol: raw,
                    name: bname.to_owned(),
                    ty: u32_ty,
                    binding: EntryBinding::BuiltIn(bv),
                });
                let raw_ref = b.sym(raw, span);
                let cast = b.coerce(raw_ref, Coercion::UintToInt, i32_ty, span);
                let lhs = b.sym(sym_id, span);
                prelude_stmts.push(b.assign_stmt(lhs, cast, span));
            } else {
                HirBuilder::new(stage).ensure_global(sym_id);
                inputs.push(EntryIoSlot {
                    symbol: sym_id,
                    name: bname.to_owned(),
                    ty: sym_ty,
                    binding: EntryBinding::BuiltIn(bv),
                });
            }
        }
    }
}

fn emit_varying_copy_ins(
    stage: &mut TypedStage,
    ops: &[VaryingCopyOp],
    front_facing: Option<SymbolId>,
    prelude_stmts: &mut Vec<HirStmtId>,
) {
    let span = Span::SYNTHETIC;
    for op in ops {
        let mut rhs =
            HirBuilder::new(stage).expr(HirExprKind::Symbol(op.leaf_sym), op.emitted_leaf_ty, span);
        if op.bool_converted {
            rhs = HirBuilder::new(stage).coerce(rhs, Coercion::U32ToBool, op.orig_leaf_ty, span);
        }
        // WARN(spec-reading): when both face colors are supplied, gl_Color and gl_SecondaryColor use the rasterizer's front-facing input, GL 4.6 compatibility §7.4.1
        if let Some(back_color) = op.back_color_sym
            && let Some(front_facing) = front_facing
        {
            let mut b = HirBuilder::new(stage);
            let cond = b.sym(front_facing, span);
            let back = b.sym(back_color, span);
            rhs = b.expr(
                HirExprKind::Ternary {
                    cond,
                    then_expr: rhs,
                    else_expr: back,
                },
                op.orig_leaf_ty,
                span,
            );
        }
        let lhs = build_access_expr(stage, op.root_sym, op.root_ty, &op.path, span);
        prelude_stmts.push(HirBuilder::new(stage).assign_stmt(lhs, rhs, span));
    }
}

const DISTANCE_BUILTINS: [(BuiltinVar, &str, naga::valid::Capabilities); 2] = [
    (
        BuiltinVar::ClipDistance,
        "gl_ClipDistance",
        naga::valid::Capabilities::CLIP_DISTANCES,
    ),
    (
        BuiltinVar::CullDistance,
        "gl_CullDistance",
        naga::valid::Capabilities::CULL_DISTANCE,
    ),
];

fn wire_vertex_distances(
    stage: &mut TypedStage,
    used: &BTreeSet<SymbolId>,
    env: &Environment,
    outputs: &mut Vec<EntryIoSlot>,
    diags: &mut DiagnosticBag,
) {
    for (builtin, name, capability) in DISTANCE_BUILTINS {
        let Some(symbol) = HirBuilder::new(stage).find_builtin(builtin) else {
            continue;
        };
        if !used.contains(&symbol) {
            continue;
        }
        let ty = stage.symbols.symbols.get(symbol).ty;
        let Type::Array {
            elem,
            size: ArraySize::Constant(length),
            ..
        } = *stage.types.get(ty)
        else {
            let span = first_live_use(stage, symbol, diags);
            diags.stage_error(
                stage,
                DiagCode::InternalError,
                span,
                format!("{name} has no resolved distance array type"),
            );
            continue;
        };
        let error = if length > 8 {
            Some(format!(
                "{name} has {length} elements, but this target supports at most 8"
            ))
        } else if !env.capabilities.contains(capability) {
            Some(format!(
                "{name} requires target support for clip/cull distances"
            ))
        } else if length == 0 || *stage.types.get(elem) != Type::Scalar(ScalarTy::F32) {
            Some(format!("{name} requires a nonempty float distance array"))
        } else {
            None
        };
        if let Some(message) = error {
            let span = first_live_use(stage, symbol, diags);
            diags.stage_error(stage, DiagCode::UnsupportedFeature, span, message);
            continue;
        }
        HirBuilder::new(stage).ensure_global(symbol);
        outputs.push(EntryIoSlot {
            symbol,
            name: name.to_owned(),
            ty,
            binding: EntryBinding::BuiltIn(builtin),
        });
    }
}

fn wire_sample_mask(
    stage: &mut TypedStage,
    used: &BTreeSet<SymbolId>,
    builtin: BuiltinVar,
    slots: &mut Vec<EntryIoSlot>,
    stmts: &mut Vec<HirStmtId>,
    diags: &mut DiagnosticBag,
) {
    let Some(symbol) = HirBuilder::new(stage).find_builtin(builtin) else {
        return;
    };
    if !used.contains(&symbol) {
        return;
    }
    let input = builtin == BuiltinVar::SampleMaskIn;
    let (name, raw_name, conversion) = if input {
        (
            "gl_SampleMaskIn",
            "__raw_sample_mask_in",
            Coercion::UintToInt,
        )
    } else {
        (
            "gl_SampleMask",
            "__raw_sample_mask_out",
            Coercion::IntToUintCast,
        )
    };
    let authored_ty = stage.symbols.symbols.get(symbol).ty;
    let indexed = match *stage.types.get(authored_ty) {
        Type::Array {
            elem,
            size: ArraySize::Constant(1),
            ..
        } if *stage.types.get(elem) == Type::Scalar(ScalarTy::I32) => true,
        Type::Scalar(ScalarTy::I32) => false,
        Type::Array {
            size: ArraySize::Constant(words),
            ..
        } if words > 1 => {
            let span = first_live_use(stage, symbol, diags);
            diags.stage_error(
                stage,
                DiagCode::UnsupportedFeature,
                span,
                format!(
                    "{name} requires a {words}-word sample mask, but the target supports one word"
                ),
            );
            return;
        }
        _ => {
            let span = first_live_use(stage, symbol, diags);
            diags.stage_error(
                stage,
                DiagCode::InternalError,
                span,
                format!("{name} has no resolved sample mask type"),
            );
            return;
        }
    };

    let span = Span::SYNTHETIC;
    let u32_ty = stage.types.scalar(ScalarTy::U32);
    let i32_ty = stage.types.scalar(ScalarTy::I32);
    stage.symbols.symbols.get_mut(symbol).kind = SymbolKind::GlobalPrivate;
    let mut b = HirBuilder::new(stage);
    b.ensure_global(symbol);
    let raw = b.symbol(raw_name, u32_ty, SymbolKind::Builtin(builtin), span);
    slots.push(EntryIoSlot {
        symbol: raw,
        name: name.to_owned(),
        ty: u32_ty,
        binding: EntryBinding::BuiltIn(builtin),
    });

    let raw = b.sym(raw, span);
    let mut authored = b.sym(symbol, span);
    if indexed {
        let zero = b.const_u32(0, span);
        authored = b.index(authored, zero, i32_ty, span);
    }
    let (lhs, rhs, ty) = if input {
        (authored, raw, i32_ty)
    } else {
        (raw, authored, u32_ty)
    };
    let rhs = b.coerce(rhs, conversion, ty, span);
    stmts.push(b.assign_stmt(lhs, rhs, span));
}

fn check_unsupported_fragment_inputs(
    stage: &TypedStage,
    used: &BTreeSet<SymbolId>,
    diags: &mut DiagnosticBag,
) {
    let distances = DISTANCE_BUILTINS.map(|(builtin, name, _)| {
        (
            builtin,
            format!("fragment input {name} is unsupported on this target"),
        )
    });
    let rasterizer_inputs = [
        (BuiltinVar::Layer, "gl_Layer"),
        (BuiltinVar::ViewportIndex, "gl_ViewportIndex"),
    ]
    .map(|(builtin, name)| {
        (
            builtin,
            format!("{name} requires rasterizer layer/viewport input unavailable on this target"),
        )
    });
    let sample_inputs = [
        (BuiltinVar::HelperInvocation, "gl_HelperInvocation"),
        (BuiltinVar::SamplePosition, "gl_SamplePosition"),
    ]
    .map(|(builtin, name)| {
        (
            builtin,
            format!("built-in `{name}` is not supported by the target backend"),
        )
    });
    for (builtin, message) in distances
        .into_iter()
        .chain(rasterizer_inputs)
        .chain(sample_inputs)
    {
        if let Some(symbol) = stage.symbols.symbols.iter().find_map(|(id, sym)| {
            (sym.kind == SymbolKind::Builtin(builtin) && used.contains(&id)).then_some(id)
        }) {
            let span = first_live_use(stage, symbol, diags);
            diags.stage_error(stage, DiagCode::UnsupportedFeature, span, message);
        }
    }
}

fn lower_vertex_stage(
    stage: &mut TypedStage,
    plan: &VaryingPlan,
    reflection: &mut ProgramReflection,
    cache: &mut BuiltinLowerCache,
    env: &Environment,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> StageEntryInterface {
    let mut hooks = HostHooks::new(env, limits, cache);
    let span = Span::SYNTHETIC;
    let usage = collect_stage_usage(stage, diags);
    let used = &usage.symbols;
    let mut iface = StageEntryInterface {
        entry_name: "main".to_owned(),
        inputs: Vec::new(),
        outputs: Vec::new(),
        workgroup_size: [0, 0, 0],
        early_depth_test: false,
        depth_layout: None,
    };

    let mut prelude_stmts: Vec<HirStmtId> = Vec::new();
    let mut post_stmts: Vec<HirStmtId> = Vec::new();

    // 1. Hardware vertex inputs, implicit inputs, and attribute values.
    let max_attrs = limits.interface.vertex_attributes;
    let mut used_attr_locs: BTreeSet<u32> = BTreeSet::new();
    let mut attr_assignments: Vec<(SymbolId, TypeId, String)> = Vec::new();
    let mut flat_input_copies: Vec<VaryingCopyOp> = Vec::new();

    let fixed_inputs: BTreeMap<&str, (u32, ValueTy)> = env
        .vertex
        .inputs
        .iter()
        .map(|spec| (spec.name.as_str(), (spec.location, spec.ty)))
        .collect();
    let mut reserved_caller_locs: BTreeMap<u32, &str> = BTreeMap::new();
    let mut caller_loc_errors: BTreeSet<u32> = BTreeSet::new();
    for spec in &env.vertex.inputs {
        if !loc_within_limit(spec.location, max_attrs) {
            caller_loc_errors.insert(spec.location);
            diags.error(
                DiagCode::InterfaceLimitExceeded,
                Some(StageKind::Vertex),
                Some(&stage.source_map),
                None,
                format!(
                    "vertex input `{}` location {} exceeds limit ({max_attrs})",
                    spec.name, spec.location
                ),
            );
            continue;
        }
        if let Some(prev) = reserved_caller_locs.insert(spec.location, spec.name.as_str()) {
            diags.error(
                DiagCode::LocationOverflow,
                Some(StageKind::Vertex),
                Some(&stage.source_map),
                None,
                format!(
                    "Environment::vertex.inputs `{}` and `{prev}` both claim location {}",
                    spec.name, spec.location
                ),
            );
        }
    }
    let attr_values_map: BTreeMap<&str, &str> = env
        .vertex
        .attribute_values
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let implicit_inputs_set: BTreeSet<&str> = env
        .vertex
        .implicit_inputs
        .iter()
        .map(|imp| imp.name.as_str())
        .collect();

    let mut refl_type_cache: BTreeMap<TypeId, TypeId> = BTreeMap::new();
    let existing_globals: Vec<SymbolId> = {
        let mut explicit = Vec::new();
        let mut implicit = Vec::new();
        for &gid in &stage.globals {
            let sym = stage.symbols.symbols.get(gid);
            if sym.kind != SymbolKind::StageInput {
                continue;
            }
            if fixed_inputs.contains_key(sym.name.as_str()) || sym.binding.location.is_some() {
                explicit.push(gid);
            } else {
                implicit.push(gid);
            }
        }
        explicit.extend(implicit);
        explicit
    };
    let mut declared_input_names: BTreeSet<String> = BTreeSet::new();
    for &sym_id in &existing_globals {
        let sym = stage.symbols.symbols.get(sym_id).clone();
        declared_input_names.insert(sym.name.clone());

        if let Some(&val_expr) = attr_values_map.get(sym.name.as_str()) {
            stage.symbols.symbols.get_mut(sym_id).kind = SymbolKind::GlobalPrivate;
            HirBuilder::new(stage).ensure_global(sym_id);
            attr_assignments.push((sym_id, sym.ty, val_expr.to_owned()));
            continue;
        }

        if implicit_inputs_set.contains(sym.name.as_str()) {
            stage.symbols.symbols.get_mut(sym_id).kind = SymbolKind::GlobalPrivate;
            HirBuilder::new(stage).ensure_global(sym_id);
            continue;
        }

        // WARN(spec-reading): vertex inputs resolve location from Environment::vertex.inputs or layout(location), demote attribute_values/implicit_inputs, and error if unmapped or conflicting, GLSL 4.60 §4.4.1
        let explicit_loc = match (fixed_inputs.get(sym.name.as_str()), sym.binding.location) {
            (Some(&(caller_loc, _)), Some(glsl_loc)) if caller_loc != glsl_loc => {
                diags.error(DiagCode::LocationOverflow, Some(StageKind::Vertex), Some(&stage.source_map), Some(sym.span), format!(
                        "vertex input `{}` layout(location = {glsl_loc}) conflicts with Environment::vertex.inputs location {caller_loc}",
                        sym.name
                    ));
                continue;
            }
            (Some(&(caller_loc, _)), _) => Some(caller_loc),
            (None, Some(glsl_loc)) => Some(glsl_loc),
            (None, None) => None,
        };

        let Some(base_loc) = explicit_loc else {
            diags.error(DiagCode::UndeclaredResource, Some(StageKind::Vertex), Some(&stage.source_map), Some(sym.span), format!(
                    "vertex input attribute `{}` is not mapped by Environment::vertex (list it in inputs, attribute_values, or implicit_inputs, or specify layout(location = ...))",
                    sym.name
                ));
            continue;
        };

        let room = max_attrs.saturating_sub(used_attr_locs.len() as u32);
        let leaves =
            match count_varying_leaves(sym.ty, &stage.types, limits.max_type_depth, room, 0) {
                Ok(_) => {
                    let mut list = Vec::new();
                    flatten_varying_type(sym.ty, &stage.types, &[], None, None, &mut list);
                    list
                }
                Err(FlattenErr::DepthExceeded) => {
                    diags.error(
                        DiagCode::TypeDepthExceeded,
                        Some(StageKind::Vertex),
                        Some(&stage.source_map),
                        Some(sym.span),
                        format!("vertex input `{}` exceeds maximum type depth", sym.name),
                    );
                    continue;
                }
                Err(FlattenErr::LimitExceeded) => {
                    diags.error(
                        DiagCode::InterfaceLimitExceeded,
                        Some(StageKind::Vertex),
                        Some(&stage.source_map),
                        Some(sym.span),
                        format!(
                            "vertex input `{}` exceeds maximum vertex attributes ({max_attrs})",
                            sym.name
                        ),
                    );
                    continue;
                }
                Err(FlattenErr::UnsupportedType) => {
                    diags.error(
                        DiagCode::TypeMismatch,
                        Some(StageKind::Vertex),
                        Some(&stage.source_map),
                        Some(sym.span),
                        format!("vertex input `{}` has unsupported type", sym.name),
                    );
                    continue;
                }
            };

        let is_direct = leaves.len() == 1 && !leaves[0].bool_converted && leaves[0].path.is_empty();
        if !is_direct {
            stage.symbols.symbols.get_mut(sym_id).kind = SymbolKind::GlobalPrivate;
        }

        for (lidx, leaf) in leaves.iter().enumerate() {
            let loc = match base_loc.checked_add(lidx as u32) {
                Some(l) if loc_within_limit(l, max_attrs) => l,
                Some(_) => {
                    diags.error(
                        DiagCode::InterfaceLimitExceeded,
                        Some(StageKind::Vertex),
                        Some(&stage.source_map),
                        Some(sym.span),
                        format!(
                            "vertex input `{}` location exceeds limit ({max_attrs})",
                            sym.name
                        ),
                    );
                    break;
                }
                None => {
                    diags.error(
                        DiagCode::LocationOverflow,
                        Some(StageKind::Vertex),
                        Some(&stage.source_map),
                        Some(sym.span),
                        format!("vertex input `{}` location overflowed u32", sym.name),
                    );
                    break;
                }
            };
            // WARN(spec-reading): shader vertex input locations cannot collide with reserved Environment::vertex.inputs locations or other inputs, GLSL 4.60 §4.4.1
            if let Some(&caller_name) = reserved_caller_locs.get(&loc)
                && caller_name != sym.name.as_str()
            {
                diags.error(DiagCode::LocationOverflow, Some(StageKind::Vertex), Some(&stage.source_map), Some(sym.span), format!(
                        "vertex input `{}` location {loc} collides with Environment::vertex.inputs `{caller_name}`",
                        sym.name
                    ));
                break;
            }
            if !used_attr_locs.insert(loc) {
                diags.error(
                    DiagCode::LocationOverflow,
                    Some(StageKind::Vertex),
                    Some(&stage.source_map),
                    Some(sym.span),
                    format!(
                        "vertex input `{}` location {loc} collides with another vertex input",
                        sym.name
                    ),
                );
                break;
            }

            let emitted_ty = leaf_type_in(&mut stage.types, leaf.scalar, leaf.vec_size);
            let slot_name = if leaves.len() == 1 {
                sym.name.clone()
            } else {
                format!("_in_{}_{lidx}", sym.name)
            };
            let slot_sym = if is_direct {
                sym_id
            } else {
                let s = HirBuilder::new(stage).symbol(
                    slot_name.clone(),
                    emitted_ty,
                    SymbolKind::StageInput,
                    sym.span,
                );
                let orig_leaf_ty = if leaf.bool_converted {
                    leaf_type_in(&mut stage.types, ScalarTy::Bool, leaf.vec_size)
                } else {
                    emitted_ty
                };
                flat_input_copies.push(VaryingCopyOp {
                    root_sym: sym_id,
                    root_ty: sym.ty,
                    path: leaf.path.clone(),
                    leaf_sym: s,
                    back_color_sym: None,
                    orig_leaf_ty,
                    emitted_leaf_ty: emitted_ty,
                    bool_converted: leaf.bool_converted,
                });
                s
            };
            iface.inputs.push(EntryIoSlot {
                symbol: slot_sym,
                name: slot_name.clone(),
                ty: emitted_ty,
                binding: EntryBinding::Location {
                    location: loc,
                    interp: None,
                    sampling: None,
                    second_blend_source: false,
                },
            });
            let refl_ty = import_type_or_error(
                &stage.types,
                &mut reflection.types,
                emitted_ty,
                &mut refl_type_cache,
                limits.max_type_depth,
                stage,
                Some(sym.span),
                diags,
            );
            reflection.vertex_inputs.push(VertexInputReflection {
                location: loc,
                name: slot_name,
                ty: refl_ty,
            });
        }
    }

    // Host-provided fixed inputs not already declared by the shader (used by host snippets).
    for spec in &env.vertex.inputs {
        if declared_input_names.contains(&spec.name)
            || caller_loc_errors.contains(&spec.location)
            || !used_attr_locs.insert(spec.location)
        {
            continue;
        }
        let ty = stage.types.intern_value_ty(spec.ty);
        let sym =
            HirBuilder::new(stage).symbol(spec.name.clone(), ty, SymbolKind::StageInput, span);
        iface.inputs.push(EntryIoSlot {
            symbol: sym,
            name: spec.name.clone(),
            ty,
            binding: EntryBinding::Location {
                location: spec.location,
                interp: None,
                sampling: None,
                second_blend_source: false,
            },
        });
        let refl_ty = import_type_or_error(
            &stage.types,
            &mut reflection.types,
            ty,
            &mut refl_type_cache,
            limits.max_type_depth,
            stage,
            None,
            diags,
        );
        reflection.vertex_inputs.push(VertexInputReflection {
            location: spec.location,
            name: spec.name.clone(),
            ty: refl_ty,
        });
    }

    let u32_ty = stage.types.scalar(ScalarTy::U32);

    let vertex_index_sym = wire_vertex_index_pair(
        stage,
        used,
        (
            BuiltinVar::VertexIndex,
            "gl_VertexIndex",
            BuiltinVar::VertexId,
        ),
        env.vertex.compat_matrices == CompatMatrixMode::FullscreenQuad
            || env.vertex.setup_statements.contains("gl_VertexIndex"),
        (&mut iface.inputs, &mut prelude_stmts),
        env.vertex.vertex_id_expr.as_deref(),
        &mut hooks,
        reflection,
        diags,
    );
    wire_vertex_index_pair(
        stage,
        used,
        (
            BuiltinVar::InstanceIndex,
            "gl_InstanceIndex",
            BuiltinVar::InstanceId,
        ),
        false,
        (&mut iface.inputs, &mut prelude_stmts),
        None,
        &mut hooks,
        reflection,
        diags,
    );

    wire_i32_or_direct_builtins(
        stage,
        used,
        &[
            (BuiltinVar::BaseVertex, "gl_BaseVertex"),
            (BuiltinVar::BaseInstance, "gl_BaseInstance"),
            (BuiltinVar::DrawId, "gl_DrawID"),
            (BuiltinVar::SubgroupSize, "gl_SubgroupSize"),
        ],
        &mut iface.inputs,
        &mut prelude_stmts,
    );

    // 3. Copy flattened vertex inputs into their private globals.
    emit_varying_copy_ins(stage, &flat_input_copies, None, &mut prelude_stmts);

    // 4. Subgroup built-ins, compat matrices, fog, and compat vertex inputs.
    wire_subgroup_builtins(stage, &usage, &mut iface.inputs, &mut prelude_stmts);
    emit_compat_matrix_and_fog_inits(stage, env, used, &mut prelude_stmts, diags);

    let compat_vertex_inputs = [
        (BuiltinVar::Vertex, "gl_Vertex"),
        (BuiltinVar::Normal, "gl_Normal"),
        (BuiltinVar::Color, "gl_Color"),
        (BuiltinVar::SecondaryColor, "gl_SecondaryColor"),
        (BuiltinVar::MultiTexCoord0, "gl_MultiTexCoord0"),
        (BuiltinVar::MultiTexCoord1, "gl_MultiTexCoord1"),
        (BuiltinVar::MultiTexCoord2, "gl_MultiTexCoord2"),
        (BuiltinVar::MultiTexCoord3, "gl_MultiTexCoord3"),
        (BuiltinVar::MultiTexCoord4, "gl_MultiTexCoord4"),
        (BuiltinVar::MultiTexCoord5, "gl_MultiTexCoord5"),
        (BuiltinVar::MultiTexCoord6, "gl_MultiTexCoord6"),
        (BuiltinVar::MultiTexCoord7, "gl_MultiTexCoord7"),
        (BuiltinVar::FogCoord, "gl_FogCoord"),
    ];
    let mut compat_v_syms: BTreeMap<BuiltinVar, SymbolId> = BTreeMap::new();
    let mut compat_v_names: BTreeMap<SymbolId, (&'static str, Span)> = BTreeMap::new();
    for (bv, bname) in compat_vertex_inputs {
        if let Some(sym_id) = HirBuilder::new(stage).find_builtin(bv) {
            let sym_span = stage.symbols.symbols.get(sym_id).span;
            stage.symbols.symbols.get_mut(sym_id).kind = SymbolKind::GlobalPrivate;
            HirBuilder::new(stage).ensure_global(sym_id);
            if used.contains(&sym_id) {
                compat_v_syms.insert(bv, sym_id);
                compat_v_names.insert(sym_id, (bname, sym_span));
            }
        }
    }

    if env.vertex.compat_matrices == CompatMatrixMode::FullscreenQuad
        && let Some(vi_sym) = vertex_index_sym
    {
        emit_fullscreen_quad_inits(stage, vi_sym, &compat_v_syms, &mut prelude_stmts);
    }

    // 5. Setup snippet, implicit inputs, attribute values, dual alpha test cutout.
    if !env.vertex.setup_statements.trim().is_empty() {
        let mut stmts = parse_and_lower_stmts(
            stage,
            &env.vertex.setup_statements,
            "vertex.setup_statements",
            &mut hooks,
            reflection,
            &prelude_stmts,
            diags,
        );
        prelude_stmts.append(&mut stmts);
    }

    for imp in &env.vertex.implicit_inputs {
        if attr_values_map.contains_key(imp.name.as_str()) {
            continue;
        }
        let found_imp = stage
            .symbols
            .symbols
            .iter()
            .find_map(|(id, s)| (s.name == imp.name).then_some((id, s.ty)));
        if let Some((sym_id, sym_ty)) = found_imp
            && used.contains(&sym_id)
            && let Some(rhs) = parse_and_lower_expr(
                stage,
                &imp.init_expr,
                sym_ty,
                "vertex.implicit_inputs",
                &mut hooks,
                reflection,
                &prelude_stmts,
                diags,
            )
        {
            let lhs = HirBuilder::new(stage).expr(HirExprKind::Symbol(sym_id), sym_ty, span);
            prelude_stmts.extend(rhs.statements);
            prelude_stmts.push(HirBuilder::new(stage).assign_stmt(lhs, rhs.value, span));
        }
    }

    // WARN(spec-reading): every referenced compatibility vertex attribute must be assigned by host prelude or FullscreenQuad rather than zero-defaulted, GLSL 4.60 §7.3
    if !compat_v_names.is_empty() {
        let mut initialized = BTreeSet::new();
        collect_assigned_root_syms_stmts(stage, &prelude_stmts, &mut initialized);
        for (&sym_id, &(bname, sym_span)) in &compat_v_names {
            if !initialized.contains(&sym_id) {
                diags.error(
                    DiagCode::UndeclaredResource,
                    Some(StageKind::Vertex),
                    Some(&stage.source_map),
                    Some(sym_span),
                    format!(
                        "legacy vertex built-in `{bname}` is not supplied by Environment::vertex"
                    ),
                );
            }
        }
    }

    for (sym_id, sym_ty, expr_str) in attr_assignments {
        if let Some(rhs) = parse_and_lower_expr(
            stage,
            &expr_str,
            sym_ty,
            "vertex.attribute_values",
            &mut hooks,
            reflection,
            &prelude_stmts,
            diags,
        ) {
            let lhs = HirBuilder::new(stage).expr(HirExprKind::Symbol(sym_id), sym_ty, span);
            prelude_stmts.extend(rhs.statements);
            prelude_stmts.push(HirBuilder::new(stage).assign_stmt(lhs, rhs.value, span));
        }
    }

    if let Some(cutout_sym) = plan.vertex_cutout_sym
        && let Some(dual) = &env.fragment.dual_alpha_test
    {
        let bool_ty = stage.types.intern(Type::Scalar(ScalarTy::Bool));
        let is_primary_opt = if dual.is_primary_expr.trim().is_empty() {
            Some(HostSnippetExpr {
                statements: Vec::new(),
                value: HirBuilder::new(stage).expr(
                    HirExprKind::Const(ConstValue::Bool(true)),
                    bool_ty,
                    span,
                ),
            })
        } else {
            parse_and_lower_expr(
                stage,
                &dual.is_primary_expr,
                bool_ty,
                "fragment.dual_alpha_test.is_primary_expr",
                &mut hooks,
                reflection,
                &prelude_stmts,
                diags,
            )
        };
        if let Some(is_primary) = is_primary_opt {
            prelude_stmts.extend(is_primary.statements);
            let zero_u =
                HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::U32(0)), u32_ty, span);
            let one_u =
                HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::U32(1)), u32_ty, span);
            let sel = HirBuilder::new(stage).expr(
                HirExprKind::Ternary {
                    cond: is_primary.value,
                    then_expr: zero_u,
                    else_expr: one_u,
                },
                u32_ty,
                span,
            );
            let lhs = HirBuilder::new(stage).expr(HirExprKind::Symbol(cutout_sym), u32_ty, span);
            prelude_stmts.push(HirBuilder::new(stage).assign_stmt(lhs, sel, span));
            emit_dual_alpha_ref_init(stage, cutout_sym, dual, &mut prelude_stmts);
        }
    }

    let mut distances = Vec::new();
    wire_vertex_distances(stage, used, env, &mut distances, diags);

    // 6. Hoisted global_inits.
    hoist_global_inits(stage, &mut prelude_stmts);

    // 7. Post-user-main finish statements & clip space conventions.
    if !env.vertex.finish_statements.trim().is_empty() {
        let mut stmts = parse_and_lower_stmts(
            stage,
            &env.vertex.finish_statements,
            "vertex.finish_statements",
            &mut hooks,
            reflection,
            &prelude_stmts,
            diags,
        );
        post_stmts.append(&mut stmts);
    }

    let vec4_ty = stage.types.intern(Type::Vector {
        scalar: ScalarTy::F32,
        size: VecSize::Four,
    });
    let pos_sym = HirBuilder::new(stage).find_or_alloc_builtin(
        BuiltinVar::Position,
        "gl_Position",
        vec4_ty,
        Span::SYNTHETIC,
    );
    iface.outputs.push(EntryIoSlot {
        symbol: pos_sym,
        name: "gl_Position".to_owned(),
        ty: vec4_ty,
        binding: EntryBinding::BuiltIn(BuiltinVar::Position),
    });

    // WARN(spec-reading): clip-space output optionally negates gl_Position.y and remaps z from [-w,w] to [0,w] via (z + w) * 0.5, GLSL 4.60 §7.1
    if env.conventions.remap_clip_z_to_zero_one || env.conventions.flip_clip_y {
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let p_x = {
            let p = HirBuilder::new(stage).expr(HirExprKind::Symbol(pos_sym), vec4_ty, span);
            HirBuilder::new(stage).expr(
                HirExprKind::Swizzle {
                    base: p,
                    indices: [0, 0, 0, 0],
                    len: 1,
                },
                f32_ty,
                span,
            )
        };
        let p_y_raw = {
            let p = HirBuilder::new(stage).expr(HirExprKind::Symbol(pos_sym), vec4_ty, span);
            HirBuilder::new(stage).expr(
                HirExprKind::Swizzle {
                    base: p,
                    indices: [1, 0, 0, 0],
                    len: 1,
                },
                f32_ty,
                span,
            )
        };
        let p_y = if env.conventions.flip_clip_y {
            HirBuilder::new(stage).expr(
                HirExprKind::Unary {
                    op: UnaryOp::Neg,
                    operand: p_y_raw,
                },
                f32_ty,
                span,
            )
        } else {
            p_y_raw
        };
        let p_z_raw = {
            let p = HirBuilder::new(stage).expr(HirExprKind::Symbol(pos_sym), vec4_ty, span);
            HirBuilder::new(stage).expr(
                HirExprKind::Swizzle {
                    base: p,
                    indices: [2, 0, 0, 0],
                    len: 1,
                },
                f32_ty,
                span,
            )
        };
        let p_w1 = {
            let p = HirBuilder::new(stage).expr(HirExprKind::Symbol(pos_sym), vec4_ty, span);
            HirBuilder::new(stage).expr(
                HirExprKind::Swizzle {
                    base: p,
                    indices: [3, 0, 0, 0],
                    len: 1,
                },
                f32_ty,
                span,
            )
        };
        let p_z = if env.conventions.remap_clip_z_to_zero_one {
            let sum = HirBuilder::new(stage).expr(
                HirExprKind::Binary {
                    op: BinaryOp::Add,
                    lhs: p_z_raw,
                    rhs: p_w1,
                },
                f32_ty,
                span,
            );
            let half =
                HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::F32(0.5)), f32_ty, span);
            HirBuilder::new(stage).expr(
                HirExprKind::Binary {
                    op: BinaryOp::Mul,
                    lhs: sum,
                    rhs: half,
                },
                f32_ty,
                span,
            )
        } else {
            p_z_raw
        };
        let p_w2 = {
            let p = HirBuilder::new(stage).expr(HirExprKind::Symbol(pos_sym), vec4_ty, span);
            HirBuilder::new(stage).expr(
                HirExprKind::Swizzle {
                    base: p,
                    indices: [3, 0, 0, 0],
                    len: 1,
                },
                f32_ty,
                span,
            )
        };
        let new_pos = HirBuilder::new(stage).expr(
            HirExprKind::Compose {
                ty: vec4_ty,
                components: vec![p_x, p_y, p_z, p_w2],
            },
            vec4_ty,
            span,
        );
        let lhs = HirBuilder::new(stage).expr(HirExprKind::Symbol(pos_sym), vec4_ty, span);
        post_stmts.push(HirBuilder::new(stage).assign_stmt(lhs, new_pos, span));
    }

    // WARN(spec-reading): gl_PointSize, gl_ClipDistance, and gl_CullDistance are wired as vertex built-in outputs only when statically referenced, GLSL 4.60 §7.1
    wire_direct_builtins(
        stage,
        used,
        &[(BuiltinVar::PointSize, "gl_PointSize")],
        &mut iface.outputs,
    );
    iface.outputs.extend(distances);

    // 8. Varying outputs & copy-outs.
    for op in &plan.vertex_copy_outs {
        let mut rhs = build_access_expr(stage, op.root_sym, op.root_ty, &op.path, span);
        if op.bool_converted {
            rhs = HirBuilder::new(stage).expr(
                HirExprKind::Coerce {
                    expr: rhs,
                    kind: Coercion::BoolToU32,
                },
                op.emitted_leaf_ty,
                span,
            );
        }
        let lhs =
            HirBuilder::new(stage).expr(HirExprKind::Symbol(op.leaf_sym), op.emitted_leaf_ty, span);
        post_stmts.push(HirBuilder::new(stage).assign_stmt(lhs, rhs, span));
    }
    iface.outputs.extend(plan.vertex_outputs.iter().cloned());

    wrap_entry_function(stage, prelude_stmts, post_stmts, diags);
    hooks.refresh_usage(stage, &mut iface, diags);
    iface
}

fn emit_fullscreen_quad_inits(
    stage: &mut TypedStage,
    vi_sym: SymbolId,
    compat_v_syms: &BTreeMap<BuiltinVar, SymbolId>,
    out_stmts: &mut Vec<HirStmtId>,
) {
    if !compat_v_syms.contains_key(&BuiltinVar::Vertex)
        && !compat_v_syms.contains_key(&BuiltinVar::MultiTexCoord0)
        && !compat_v_syms.contains_key(&BuiltinVar::Color)
        && !compat_v_syms.contains_key(&BuiltinVar::Normal)
    {
        return;
    }
    let span = Span::SYNTHETIC;
    let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
    let u32_ty = stage.types.intern(Type::Scalar(ScalarTy::U32));
    let bool_ty = stage.types.intern(Type::Scalar(ScalarTy::Bool));
    let vec3_ty = stage.types.intern(Type::Vector {
        scalar: ScalarTy::F32,
        size: VecSize::Three,
    });
    let vec4_ty = stage.types.intern(Type::Vector {
        scalar: ScalarTy::F32,
        size: VecSize::Four,
    });

    // WARN(spec-reading): FullscreenQuad mode synthesizes gl_Vertex/gl_MultiTexCoord0 from a 6-vertex unit quad, white gl_Color, and +Z gl_Normal, no rule found
    let make_vi_eq = |stage: &mut TypedStage, val: u32| -> HirExprId {
        let l = HirBuilder::new(stage).expr(HirExprKind::Symbol(vi_sym), u32_ty, span);
        let r = HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::U32(val)), u32_ty, span);
        HirBuilder::new(stage).expr(
            HirExprKind::Binary {
                op: BinaryOp::Eq,
                lhs: l,
                rhs: r,
            },
            bool_ty,
            span,
        )
    };
    let make_or3 = |stage: &mut TypedStage, a: u32, b: u32, c: u32| -> HirExprId {
        let ea = make_vi_eq(stage, a);
        let eb = make_vi_eq(stage, b);
        let ec = make_vi_eq(stage, c);
        let ab = HirBuilder::new(stage).expr(
            HirExprKind::Binary {
                op: BinaryOp::LogOr,
                lhs: ea,
                rhs: eb,
            },
            bool_ty,
            span,
        );
        HirBuilder::new(stage).expr(
            HirExprKind::Binary {
                op: BinaryOp::LogOr,
                lhs: ab,
                rhs: ec,
            },
            bool_ty,
            span,
        )
    };

    if compat_v_syms.contains_key(&BuiltinVar::Vertex)
        || compat_v_syms.contains_key(&BuiltinVar::MultiTexCoord0)
    {
        let cond_x = make_or3(stage, 1, 2, 4);
        let one_x =
            HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::F32(1.0)), f32_ty, span);
        let zero_x =
            HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::F32(0.0)), f32_ty, span);
        let px = HirBuilder::new(stage).expr(
            HirExprKind::Ternary {
                cond: cond_x,
                then_expr: one_x,
                else_expr: zero_x,
            },
            f32_ty,
            span,
        );
        let cond_y = make_or3(stage, 2, 4, 5);
        let one_y =
            HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::F32(1.0)), f32_ty, span);
        let zero_y =
            HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::F32(0.0)), f32_ty, span);
        let py = HirBuilder::new(stage).expr(
            HirExprKind::Ternary {
                cond: cond_y,
                then_expr: one_y,
                else_expr: zero_y,
            },
            f32_ty,
            span,
        );
        let pz =
            HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::F32(0.0)), f32_ty, span);
        let pw =
            HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::F32(1.0)), f32_ty, span);
        let v_expr = HirBuilder::new(stage).expr(
            HirExprKind::Compose {
                ty: vec4_ty,
                components: vec![px, py, pz, pw],
            },
            vec4_ty,
            span,
        );

        if let Some(&v_sym) = compat_v_syms.get(&BuiltinVar::Vertex) {
            let lhs = HirBuilder::new(stage).expr(HirExprKind::Symbol(v_sym), vec4_ty, span);
            out_stmts.push(HirBuilder::new(stage).assign_stmt(lhs, v_expr, span));
            if let Some(&tc_sym) = compat_v_syms.get(&BuiltinVar::MultiTexCoord0) {
                let lhs_tc =
                    HirBuilder::new(stage).expr(HirExprKind::Symbol(tc_sym), vec4_ty, span);
                let rhs_tc = HirBuilder::new(stage).expr(HirExprKind::Symbol(v_sym), vec4_ty, span);
                out_stmts.push(HirBuilder::new(stage).assign_stmt(lhs_tc, rhs_tc, span));
            }
        } else if let Some(&tc_sym) = compat_v_syms.get(&BuiltinVar::MultiTexCoord0) {
            let lhs_tc = HirBuilder::new(stage).expr(HirExprKind::Symbol(tc_sym), vec4_ty, span);
            out_stmts.push(HirBuilder::new(stage).assign_stmt(lhs_tc, v_expr, span));
        }
    }

    if let Some(&c_sym) = compat_v_syms.get(&BuiltinVar::Color) {
        let one =
            HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::F32(1.0)), f32_ty, span);
        let white = HirBuilder::new(stage).expr(
            HirExprKind::Coerce {
                expr: one,
                kind: Coercion::ScalarSplat(VecSize::Four),
            },
            vec4_ty,
            span,
        );
        let lhs = HirBuilder::new(stage).expr(HirExprKind::Symbol(c_sym), vec4_ty, span);
        out_stmts.push(HirBuilder::new(stage).assign_stmt(lhs, white, span));
    }

    if let Some(&n_sym) = compat_v_syms.get(&BuiltinVar::Normal) {
        let z0 =
            HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::F32(0.0)), f32_ty, span);
        let z1 =
            HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::F32(0.0)), f32_ty, span);
        let o = HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::F32(1.0)), f32_ty, span);
        let norm = HirBuilder::new(stage).expr(
            HirExprKind::Compose {
                ty: vec3_ty,
                components: vec![z0, z1, o],
            },
            vec3_ty,
            span,
        );
        let lhs = HirBuilder::new(stage).expr(HirExprKind::Symbol(n_sym), vec3_ty, span);
        out_stmts.push(HirBuilder::new(stage).assign_stmt(lhs, norm, span));
    }
}

fn emit_dual_alpha_ref_init(
    stage: &mut TypedStage,
    cutout_sym: SymbolId,
    dual: &crate::env::DualAlphaTestSpec,
    out_stmts: &mut Vec<HirStmtId>,
) {
    let Some((ref_sym, ref_ty)) = stage.symbols.symbols.iter().find_map(|(id, s)| {
        (s.name == "alphaTestRef" && matches!(s.kind, SymbolKind::GlobalPrivate))
            .then_some((id, s.ty))
    }) else {
        return;
    };
    let span = Span::SYNTHETIC;
    let u32_ty = stage.types.intern(Type::Scalar(ScalarTy::U32));
    let bool_ty = stage.types.intern(Type::Scalar(ScalarTy::Bool));
    let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
    let c_ref = HirBuilder::new(stage).expr(HirExprKind::Symbol(cutout_sym), u32_ty, span);
    let zero_u = HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::U32(0)), u32_ty, span);
    let cond = HirBuilder::new(stage).expr(
        HirExprKind::Binary {
            op: BinaryOp::Eq,
            lhs: c_ref,
            rhs: zero_u,
        },
        bool_ty,
        span,
    );
    let primary_ref = dual.primary_test.map_or(0.0, |t| t.reference);
    let secondary_ref = dual.secondary_test.map_or(0.0, |t| t.reference);
    let p_e = HirBuilder::new(stage).expr(
        HirExprKind::Const(ConstValue::F32(primary_ref)),
        f32_ty,
        span,
    );
    let s_e = HirBuilder::new(stage).expr(
        HirExprKind::Const(ConstValue::F32(secondary_ref)),
        f32_ty,
        span,
    );
    let sel = HirBuilder::new(stage).expr(
        HirExprKind::Ternary {
            cond,
            then_expr: p_e,
            else_expr: s_e,
        },
        f32_ty,
        span,
    );
    let lhs = HirBuilder::new(stage).expr(HirExprKind::Symbol(ref_sym), ref_ty, span);
    out_stmts.push(HirBuilder::new(stage).assign_stmt(lhs, sel, span));
}

fn expand_array_slot_index(index: Option<i64>, length: u32) -> std::ops::Range<u32> {
    match index {
        Some(i) => match u32::try_from(i) {
            Ok(slot) if slot < length => slot..slot + 1,
            Ok(_) | Err(_) => 0..0,
        },
        None => 0..length,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SymbolWrites {
    All,
    Indices(BTreeSet<i64>),
}

impl SymbolWrites {
    fn record(&mut self, index: Option<i64>) {
        match index {
            None => *self = Self::All,
            Some(i) => match self {
                Self::All => {}
                Self::Indices(set) => {
                    set.insert(i);
                }
            },
        }
    }

    fn writes_slot(&self, slot: u32, length: u32) -> bool {
        match self {
            Self::All => expand_array_slot_index(None, length).contains(&slot),
            Self::Indices(indices) => indices
                .iter()
                .any(|&index| expand_array_slot_index(Some(index), length).contains(&slot)),
        }
    }
}

#[derive(Default)]
struct StageWrites {
    symbols: BTreeMap<SymbolId, SymbolWrites>,
}

impl StageWrites {
    fn record(&mut self, symbol: SymbolId, index: Option<i64>) {
        match self.symbols.get_mut(&symbol) {
            Some(entry) => entry.record(index),
            None => {
                let entry = match index {
                    None => SymbolWrites::All,
                    Some(i) => {
                        let mut set = BTreeSet::new();
                        set.insert(i);
                        SymbolWrites::Indices(set)
                    }
                };
                self.symbols.insert(symbol, entry);
            }
        }
    }

    fn writes_symbol(&self, symbol: SymbolId) -> bool {
        self.symbols.contains_key(&symbol)
    }

    fn writes_array_slot(&self, symbol: SymbolId, slot: u32, length: u32) -> bool {
        self.symbols
            .get(&symbol)
            .is_some_and(|entry| entry.writes_slot(slot, length))
    }
}

struct WriteVisitor<'a> {
    limits: &'a Limits,
    writes: &'a mut StageWrites,
    err: Option<HirWalkError>,
}

impl HirVisitor for WriteVisitor<'_> {
    fn visit_expr(&mut self, stage: &TypedStage, id: HirExprId) -> VisitControl {
        let expr = stage.exprs.get(id);
        for_each_expr_write_target(stage, &expr.kind, &mut |target| {
            if self.err.is_some() {
                return;
            }
            match expr_root_access(stage, target) {
                Ok(Some(access)) => {
                    let index = access.first_index.and_then(|idx| {
                        try_eval_hir_const_with_limits(stage, idx, self.limits)
                            .and_then(|value| value.as_i64())
                    });
                    self.writes.record(access.symbol, index);
                }
                Ok(None) => {}
                Err(err) => {
                    self.err = Some(err);
                }
            }
        });
        if self.err.is_some() {
            VisitControl::Stop
        } else {
            VisitControl::Continue
        }
    }
}

fn collect_stage_writes(
    stage: &TypedStage,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> StageWrites {
    let mut writes = StageWrites::default();
    let mut visitor = WriteVisitor {
        limits,
        writes: &mut writes,
        err: None,
    };
    let opts = VisitOpts {
        dedup: true,
        visit_exprs: true,
        max_depth: Some(MAX_WALK_DEPTH),
    };
    if let Err(err) = visit_reachable_functions_with_opts(
        stage,
        ReachableRoots::FlaggedOrEntry,
        opts,
        &mut visitor,
    ) {
        err.report_for_stage(stage, Some("stage output write scan"), None, diags);
    } else if let Some(err) = visitor.err {
        err.report_for_stage(stage, Some("stage output write scan"), None, diags);
    }
    writes
}

fn collect_stmt_writes(
    stage: &TypedStage,
    stmts: &[HirStmtId],
    limits: &Limits,
    writes: &mut StageWrites,
    diags: &mut DiagnosticBag,
) {
    if stmts.is_empty() {
        return;
    }
    let mut visitor = WriteVisitor {
        limits,
        writes,
        err: None,
    };
    let opts = VisitOpts {
        dedup: true,
        visit_exprs: true,
        max_depth: Some(MAX_WALK_DEPTH),
    };
    if let Err(err) = visit_stmts_with_opts(stage, stmts, opts, &mut visitor) {
        err.report_for_stage(stage, Some("stage output write scan"), None, diags);
        return;
    }
    if let Some(err) = visitor.err {
        err.report_for_stage(stage, Some("stage output write scan"), None, diags);
        return;
    }
    let extra_funcs = match close_reachable_func_ids(
        stage.functions.len(),
        None,
        || collect_callees_with_opts(stage, stmts, &[]),
        |id| collect_callees_with_opts(stage, &stage.functions.get(id).body, &[]),
        Err,
    ) {
        Ok(funcs) => funcs,
        Err(err) => {
            err.report_for_stage(stage, Some("stage output write scan"), None, diags);
            return;
        }
    };
    let mut extra_stmts = Vec::new();
    for fid in extra_funcs {
        extra_stmts.extend(stage.functions.get(fid).body.iter().copied());
    }
    if !extra_stmts.is_empty() {
        if let Err(err) = visit_stmts_with_opts(stage, &extra_stmts, opts, &mut visitor) {
            err.report_for_stage(stage, Some("stage output write scan"), None, diags);
        } else if let Some(err) = visitor.err {
            err.report_for_stage(stage, Some("stage output write scan"), None, diags);
        }
    }
}

fn frag_data_slots(
    stage: &TypedStage,
    symbol: SymbolId,
    env: &Environment,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> (u32, BTreeMap<u32, Span>) {
    let ty = stage.symbols.symbols.get(symbol).ty;
    let Type::Array {
        size: ArraySize::Constant(length),
        ..
    } = *stage.types.get(ty)
    else {
        let span = first_live_use(stage, symbol, diags);
        diags.stage_error(
            stage,
            DiagCode::InternalError,
            span,
            "gl_FragData has no resolved source extent",
        );
        return (0, BTreeMap::new());
    };
    let max_outputs = env
        .fragment
        .max_frag_data
        .min(limits.interface.fragment_outputs);
    let mut slots = BTreeMap::new();
    let mut valid = true;
    let accesses = collect_array_accesses(stage, symbol, limits, diags);
    for (index, span) in accesses {
        let error = match index {
            Some(index) if !(0..i64::from(length)).contains(&index) => Some((
                DiagCode::InvalidArraySize,
                format!("constant index {index} is outside [0, {length})"),
            )),
            Some(index) if index >= i64::from(max_outputs) => Some((
                DiagCode::InterfaceLimitExceeded,
                format!("gl_FragData[{index}] exceeds maximum fragment outputs ({max_outputs})"),
            )),
            None if length > max_outputs => Some((
                DiagCode::InterfaceLimitExceeded,
                format!(
                    "dynamic gl_FragData requires {length} fragment outputs, but the target supports {max_outputs}"
                ),
            )),
            Some(_) | None => {
                for slot in expand_array_slot_index(index, length) {
                    slots.entry(slot).or_insert(span);
                }
                None
            }
        };
        if let Some((code, message)) = error {
            diags.stage_error(stage, code, (!span.is_synthetic()).then_some(span), message);
            valid = false;
        }
    }
    if !valid {
        slots.clear();
    }
    (length, slots)
}

fn lower_fragment_stage(
    stage: &mut TypedStage,
    plan: &VaryingPlan,
    reflection: &mut ProgramReflection,
    cache: &mut BuiltinLowerCache,
    env: &Environment,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> StageEntryInterface {
    let mut hooks = HostHooks::new(env, limits, cache);
    let span = Span::SYNTHETIC;
    let usage = collect_stage_usage(stage, diags);
    let used = &usage.symbols;
    let mut iface = StageEntryInterface {
        entry_name: "main".to_owned(),
        inputs: plan.fragment_inputs.clone(),
        outputs: Vec::new(),
        workgroup_size: [0, 0, 0],
        early_depth_test: stage.early_fragment_tests,
        depth_layout: stage.depth_layout,
    };

    let mut prelude_stmts: Vec<HirStmtId> = Vec::new();
    let mut post_stmts: Vec<HirStmtId> = Vec::new();

    let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
    let u32_ty = stage.types.intern(Type::Scalar(ScalarTy::U32));
    let bool_ty = stage.types.intern(Type::Scalar(ScalarTy::Bool));
    let vec4_ty = stage.types.intern(Type::Vector {
        scalar: ScalarTy::F32,
        size: VecSize::Four,
    });

    // 1. Subgroup built-ins, compat matrices, and fog.
    wire_subgroup_builtins(stage, &usage, &mut iface.inputs, &mut prelude_stmts);
    emit_compat_matrix_and_fog_inits(stage, env, used, &mut prelude_stmts, diags);

    // 2. Fragment built-in inputs.
    if let Some(fc_sym) = HirBuilder::new(stage).find_builtin(BuiltinVar::FragCoord)
        && used.contains(&fc_sym)
    {
        let fc_span = stage.symbols.symbols.get(fc_sym).span;
        // WARN(spec-reading): flip_frag_coord_y converts WebGPU top-left FragCoord to OpenGL bottom-left via target_size_uniform.y - raw.y, GLSL 4.60 §7.1
        if env.conventions.flip_frag_coord_y {
            stage.symbols.symbols.get_mut(fc_sym).kind = SymbolKind::GlobalPrivate;
            HirBuilder::new(stage).ensure_global(fc_sym);
            let raw_fc = HirBuilder::new(stage).symbol(
                "__raw_frag_coord".to_owned(),
                vec4_ty,
                SymbolKind::Builtin(BuiltinVar::FragCoord),
                span,
            );
            iface.inputs.push(EntryIoSlot {
                symbol: raw_fc,
                name: "gl_FragCoord".to_owned(),
                ty: vec4_ty,
                binding: EntryBinding::BuiltIn(BuiltinVar::FragCoord),
            });

            let height_opt = match env.conventions.target_size_uniform.as_deref() {
                None => {
                    diags.error(DiagCode::UndeclaredResource, Some(StageKind::Fragment), Some(&stage.source_map), Some(fc_span), "flip_frag_coord_y requires Environment::conventions.target_size_uniform to be configured");
                    None
                }
                Some(uname) => match find_uniform_field(stage, uname) {
                    None => {
                        diags.error(DiagCode::UndeclaredResource, Some(StageKind::Fragment), Some(&stage.source_map), Some(fc_span), format!(
                                "flip_frag_coord_y requires target_size_uniform `{uname}` in a uniform block"
                            ));
                        None
                    }
                    Some((blk, fidx, fty)) => {
                        let u_read = make_uniform_field_read(stage, blk, fidx, fty);
                        match stage.types.get(fty).clone() {
                            Type::Scalar(ScalarTy::F32) => Some(u_read),
                            Type::Scalar(ScalarTy::I32) => Some(HirBuilder::new(stage).expr(
                                HirExprKind::Coerce {
                                    expr: u_read,
                                    kind: Coercion::IntToFloat,
                                },
                                f32_ty,
                                span,
                            )),
                            Type::Scalar(ScalarTy::U32) => Some(HirBuilder::new(stage).expr(
                                HirExprKind::Coerce {
                                    expr: u_read,
                                    kind: Coercion::UintToFloat,
                                },
                                f32_ty,
                                span,
                            )),
                            Type::Vector { scalar, .. }
                                if matches!(
                                    scalar,
                                    ScalarTy::F32 | ScalarTy::I32 | ScalarTy::U32
                                ) =>
                            {
                                let s_ty = stage.types.intern(Type::Scalar(scalar));
                                let y = HirBuilder::new(stage).expr(
                                    HirExprKind::Swizzle {
                                        base: u_read,
                                        indices: [1, 0, 0, 0],
                                        len: 1,
                                    },
                                    s_ty,
                                    span,
                                );
                                Some(match scalar {
                                    ScalarTy::F32 => y,
                                    ScalarTy::I32 => HirBuilder::new(stage).expr(
                                        HirExprKind::Coerce {
                                            expr: y,
                                            kind: Coercion::IntToFloat,
                                        },
                                        f32_ty,
                                        span,
                                    ),
                                    _ => HirBuilder::new(stage).expr(
                                        HirExprKind::Coerce {
                                            expr: y,
                                            kind: Coercion::UintToFloat,
                                        },
                                        f32_ty,
                                        span,
                                    ),
                                })
                            }
                            _ => {
                                diags.error(DiagCode::TypeMismatch, Some(StageKind::Fragment), Some(&stage.source_map), Some(fc_span), format!(
                                        "target_size_uniform `{uname}` must have scalar or vector numeric type"
                                    ));
                                None
                            }
                        }
                    }
                },
            };

            if let Some(height_expr) = height_opt {
                let rx = {
                    let r = HirBuilder::new(stage).expr(HirExprKind::Symbol(raw_fc), vec4_ty, span);
                    HirBuilder::new(stage).expr(
                        HirExprKind::Swizzle {
                            base: r,
                            indices: [0, 0, 0, 0],
                            len: 1,
                        },
                        f32_ty,
                        span,
                    )
                };
                let ry_raw = {
                    let r = HirBuilder::new(stage).expr(HirExprKind::Symbol(raw_fc), vec4_ty, span);
                    HirBuilder::new(stage).expr(
                        HirExprKind::Swizzle {
                            base: r,
                            indices: [1, 0, 0, 0],
                            len: 1,
                        },
                        f32_ty,
                        span,
                    )
                };
                let ry = HirBuilder::new(stage).expr(
                    HirExprKind::Binary {
                        op: BinaryOp::Sub,
                        lhs: height_expr,
                        rhs: ry_raw,
                    },
                    f32_ty,
                    span,
                );
                let rz = {
                    let r = HirBuilder::new(stage).expr(HirExprKind::Symbol(raw_fc), vec4_ty, span);
                    HirBuilder::new(stage).expr(
                        HirExprKind::Swizzle {
                            base: r,
                            indices: [2, 0, 0, 0],
                            len: 1,
                        },
                        f32_ty,
                        span,
                    )
                };
                let rw = {
                    let r = HirBuilder::new(stage).expr(HirExprKind::Symbol(raw_fc), vec4_ty, span);
                    HirBuilder::new(stage).expr(
                        HirExprKind::Swizzle {
                            base: r,
                            indices: [3, 0, 0, 0],
                            len: 1,
                        },
                        f32_ty,
                        span,
                    )
                };
                let flipped = HirBuilder::new(stage).expr(
                    HirExprKind::Compose {
                        ty: vec4_ty,
                        components: vec![rx, ry, rz, rw],
                    },
                    vec4_ty,
                    span,
                );
                let lhs = HirBuilder::new(stage).expr(HirExprKind::Symbol(fc_sym), vec4_ty, span);
                prelude_stmts.push(HirBuilder::new(stage).assign_stmt(lhs, flipped, span));
            }
        } else {
            HirBuilder::new(stage).ensure_global(fc_sym);
            iface.inputs.push(EntryIoSlot {
                symbol: fc_sym,
                name: "gl_FragCoord".to_owned(),
                ty: vec4_ty,
                binding: EntryBinding::BuiltIn(BuiltinVar::FragCoord),
            });
        }
    }

    let needs_face_color = plan
        .fragment_copy_ins
        .iter()
        .any(|op| op.back_color_sym.is_some());
    let front_facing = if needs_face_color {
        Some(HirBuilder::new(stage).find_or_alloc_builtin(
            BuiltinVar::FrontFacing,
            "gl_FrontFacing",
            bool_ty,
            span,
        ))
    } else {
        HirBuilder::new(stage)
            .find_builtin(BuiltinVar::FrontFacing)
            .filter(|symbol| used.contains(symbol))
    };
    if let Some(symbol) = front_facing {
        HirBuilder::new(stage).ensure_global(symbol);
        iface.inputs.push(EntryIoSlot {
            symbol,
            name: "gl_FrontFacing".to_owned(),
            ty: bool_ty,
            binding: EntryBinding::BuiltIn(BuiltinVar::FrontFacing),
        });
    }
    wire_direct_builtins(
        stage,
        used,
        &[
            (BuiltinVar::PointCoord, "gl_PointCoord"),
            (BuiltinVar::SubgroupSize, "gl_SubgroupSize"),
        ],
        &mut iface.inputs,
    );

    wire_i32_or_direct_builtins(
        stage,
        used,
        &[
            (BuiltinVar::SampleId, "gl_SampleID"),
            (BuiltinVar::PrimitiveId, "gl_PrimitiveID"),
        ],
        &mut iface.inputs,
        &mut prelude_stmts,
    );

    // WARN(spec-reading): gl_SampleMaskIn maps the target u32 mask to the authored int array's sole element, GLSL 4.60 §7.1
    wire_sample_mask(
        stage,
        used,
        BuiltinVar::SampleMaskIn,
        &mut iface.inputs,
        &mut prelude_stmts,
        diags,
    );
    check_unsupported_fragment_inputs(stage, used, diags);

    // 3. Dual alpha test ref & varying copy-ins.
    if let Some(cutout_sym) = plan.fragment_cutout_sym
        && let Some(dual) = &env.fragment.dual_alpha_test
    {
        emit_dual_alpha_ref_init(stage, cutout_sym, dual, &mut prelude_stmts);
    }
    emit_varying_copy_ins(
        stage,
        &plan.fragment_copy_ins,
        front_facing,
        &mut prelude_stmts,
    );

    // Scan before hoist_global_inits empties stage.global_inits.
    let mut stage_writes = collect_stage_writes(stage, limits, diags);

    let frag_data = HirBuilder::new(stage)
        .find_builtin(BuiltinVar::FragData)
        .filter(|symbol| used.contains(symbol))
        .map(|symbol| {
            let (length, slots) = frag_data_slots(stage, symbol, env, limits, diags);
            (symbol, length, slots)
        });

    let mut sample_mask_slots = Vec::new();
    let mut sample_mask_stmts = Vec::new();
    // WARN(spec-reading): gl_SampleMask exports the authored int array's sole element as a target u32 mask, GLSL 4.60 §7.1
    wire_sample_mask(
        stage,
        used,
        BuiltinVar::SampleMask,
        &mut sample_mask_slots,
        &mut sample_mask_stmts,
        diags,
    );

    // 4. Hoisted global_inits, far_depth, prelude snippet.
    hoist_global_inits(stage, &mut prelude_stmts);

    // WARN(spec-reading): far_depth initializes gl_FragDepth to 1.0 in prelude and forces FragDepth output wiring even if user main does not write it, GLSL 4.60 §7.1
    if env.fragment.far_depth {
        let depth_sym = HirBuilder::new(stage).find_or_alloc_builtin(
            BuiltinVar::FragDepth,
            "gl_FragDepth",
            f32_ty,
            Span::SYNTHETIC,
        );
        let lhs = HirBuilder::new(stage).expr(HirExprKind::Symbol(depth_sym), f32_ty, span);
        let one =
            HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::F32(1.0)), f32_ty, span);
        prelude_stmts.push(HirBuilder::new(stage).assign_stmt(lhs, one, span));
    }

    if !env.fragment.prelude_statements.trim().is_empty() {
        let mut stmts = parse_and_lower_stmts(
            stage,
            &env.fragment.prelude_statements,
            "fragment.prelude_statements",
            &mut hooks,
            reflection,
            &[],
            diags,
        );
        collect_stmt_writes(stage, &stmts, limits, &mut stage_writes, diags);
        prelude_stmts.append(&mut stmts);
    }

    // 5. Post-user-main finish snippet.
    if !env.fragment.finish_statements.trim().is_empty() {
        let mut stmts = parse_and_lower_stmts(
            stage,
            &env.fragment.finish_statements,
            "fragment.finish_statements",
            &mut hooks,
            reflection,
            &[],
            diags,
        );
        collect_stmt_writes(stage, &stmts, limits, &mut stage_writes, diags);
        post_stmts.append(&mut stmts);
    }

    struct ColorOutSlot {
        location: u32,
        second_blend: bool,
        symbol: SymbolId,
        name: String,
        declared_ty: TypeId,
        emitted_ty: TypeId,
        written: bool,
    }

    struct RawFragOut {
        symbol: SymbolId,
        name: String,
        ty: TypeId,
        component: Option<u32>,
        span: Span,
        written: bool,
    }

    // 6. Fragment outputs: explicit StageOutput, gl_FragColor, gl_FragData, gl_FragDepth, gl_SampleMask.
    let max_outs = limits.interface.fragment_outputs;
    let mut used_out_locs: BTreeSet<(u32, bool)> = BTreeSet::new();
    let mut grouped_outs: BTreeMap<(u32, bool), Vec<RawFragOut>> = BTreeMap::new();
    let mut color_slots: Vec<ColorOutSlot> = Vec::new();

    // WARN(spec-reading): explicit fragment output locations are placed before implicit ones and implicit arrays pick the lowest contiguous free range, GLSL 4.60 §4.4.2
    let globals: Vec<SymbolId> = {
        let mut explicit = Vec::new();
        let mut implicit = Vec::new();
        for &gid in &stage.globals {
            let sym = stage.symbols.symbols.get(gid);
            if sym.kind != SymbolKind::StageOutput {
                continue;
            }
            if sym.binding.location.is_some() {
                explicit.push(gid);
            } else {
                implicit.push(gid);
            }
        }
        explicit.extend(implicit);
        explicit
    };
    for &sym_id in &globals {
        let sym = stage.symbols.symbols.get(sym_id).clone();
        let second_blend = sym.binding.index == Some(1);
        match stage.types.get(sym.ty).clone() {
            Type::Array {
                elem,
                size: ArraySize::Constant(n),
                ..
            } => {
                stage.symbols.symbols.get_mut(sym_id).kind = SymbolKind::GlobalPrivate;
                let base_loc = match sym.binding.location {
                    Some(explicit_base) => {
                        if n > 0 {
                            match explicit_base.checked_add(n - 1) {
                                None => {
                                    diags.error(
                                        DiagCode::LocationOverflow,
                                        Some(StageKind::Fragment),
                                        Some(&stage.source_map),
                                        Some(sym.span),
                                        format!(
                                            "fragment output `{}` location overflowed u32",
                                            sym.name
                                        ),
                                    );
                                    continue;
                                }
                                Some(last) if !loc_within_limit(last, max_outs) => {
                                    diags.error(DiagCode::InterfaceLimitExceeded, Some(StageKind::Fragment), Some(&stage.source_map), Some(sym.span), format!(
                                            "fragment output `{}` exceeds maximum fragment outputs ({max_outs})",
                                            sym.name
                                        ));
                                    continue;
                                }
                                Some(_) => {}
                            }
                        }
                        explicit_base
                    }
                    None => {
                        let mut found = None;
                        if n == 0 {
                            found = Some(0);
                        } else if n <= max_outs {
                            let limit_start = max_outs - n;
                            for cand in 0..=limit_start {
                                if (0..n)
                                    .all(|i| !used_out_locs.contains(&(cand + i, second_blend)))
                                {
                                    found = Some(cand);
                                    break;
                                }
                            }
                        }
                        let Some(cand) = found else {
                            diags.error(DiagCode::InterfaceLimitExceeded, Some(StageKind::Fragment), Some(&stage.source_map), Some(sym.span), format!(
                                    "fragment output `{}` exceeds maximum fragment outputs ({max_outs})",
                                    sym.name
                                ));
                            continue;
                        };
                        cand
                    }
                };
                for i in 0..n {
                    let loc = base_loc + i;
                    used_out_locs.insert((loc, second_blend));
                    let elem_name = format!("__out_{}_{i}", sym.name);
                    let elem_sym = HirBuilder::new(stage).symbol(
                        elem_name.clone(),
                        elem,
                        SymbolKind::StageOutput,
                        sym.span,
                    );
                    let arr_ref =
                        HirBuilder::new(stage).expr(HirExprKind::Symbol(sym_id), sym.ty, span);
                    let idx_e = HirBuilder::new(stage).expr(
                        HirExprKind::Const(ConstValue::U32(i)),
                        u32_ty,
                        span,
                    );
                    let rhs = HirBuilder::new(stage).expr(
                        HirExprKind::Index {
                            base: arr_ref,
                            index: idx_e,
                        },
                        elem,
                        span,
                    );
                    let lhs =
                        HirBuilder::new(stage).expr(HirExprKind::Symbol(elem_sym), elem, span);
                    post_stmts.push(HirBuilder::new(stage).assign_stmt(lhs, rhs, span));
                    grouped_outs
                        .entry((loc, second_blend))
                        .or_default()
                        .push(RawFragOut {
                            symbol: elem_sym,
                            name: elem_name,
                            ty: elem,
                            component: sym.binding.component,
                            span: sym.span,
                            written: stage_writes.writes_array_slot(sym_id, i, n),
                        });
                }
            }
            _ => {
                let loc = match sym.binding.location {
                    Some(l) if loc_within_limit(l, max_outs) => l,
                    Some(_) => {
                        diags.error(
                            DiagCode::InterfaceLimitExceeded,
                            Some(StageKind::Fragment),
                            Some(&stage.source_map),
                            Some(sym.span),
                            format!(
                                "fragment output `{}` location exceeds limit ({max_outs})",
                                sym.name
                            ),
                        );
                        continue;
                    }
                    None => {
                        let mut cand = 0u32;
                        while used_out_locs.contains(&(cand, second_blend)) && cand < max_outs {
                            cand += 1;
                        }
                        if !loc_within_limit(cand, max_outs)
                            || used_out_locs.contains(&(cand, second_blend))
                        {
                            diags.error(
                                DiagCode::InterfaceLimitExceeded,
                                Some(StageKind::Fragment),
                                Some(&stage.source_map),
                                Some(sym.span),
                                format!(
                                    "fragment outputs exceed maximum fragment outputs ({max_outs})"
                                ),
                            );
                            continue;
                        }
                        cand
                    }
                };
                used_out_locs.insert((loc, second_blend));
                grouped_outs
                    .entry((loc, second_blend))
                    .or_default()
                    .push(RawFragOut {
                        symbol: sym_id,
                        name: sym.name.clone(),
                        ty: sym.ty,
                        component: sym.binding.component,
                        span: sym.span,
                        written: stage_writes.writes_symbol(sym_id),
                    });
            }
        }
    }

    // WARN(spec-reading): multiple fragment outputs at one location/index with disjoint component qualifiers are merged into one vector with zero-filled gaps, GLSL 4.60 §4.4.2
    for ((loc, second_blend), group) in grouped_outs {
        if group.len() == 1 && group[0].component.unwrap_or(0) == 0 {
            let entry = &group[0];
            color_slots.push(ColorOutSlot {
                location: loc,
                second_blend,
                symbol: entry.symbol,
                name: entry.name.clone(),
                declared_ty: entry.ty,
                emitted_ty: entry.ty,
                written: entry.written,
            });
            continue;
        }

        let mut shared_scalar: Option<ScalarTy> = None;
        let mut lanes: [Option<(usize, u8, u8)>; 4] = [None; 4];
        let mut max_end: u32 = 0;
        let mut valid = true;

        for (member_idx, entry) in group.iter().enumerate() {
            let (scalar, width) = match stage.types.get(entry.ty) {
                Type::Scalar(s) => (*s, 1u32),
                Type::Vector { scalar, size } => (*scalar, size.count()),
                _ => {
                    diags.error(DiagCode::TypeMismatch, Some(StageKind::Fragment), Some(&stage.source_map), Some(entry.span), format!(
                            "fragment output `{}` cannot share location {loc} with component packing",
                            entry.name
                        ));
                    valid = false;
                    break;
                }
            };
            if let Some(prev) = shared_scalar {
                if prev != scalar {
                    diags.error(DiagCode::TypeMismatch, Some(StageKind::Fragment), Some(&stage.source_map), Some(entry.span), format!(
                            "fragment outputs sharing location {loc} must have the same base scalar type"
                        ));
                    valid = false;
                    break;
                }
            } else {
                shared_scalar = Some(scalar);
            }
            let start = entry.component.unwrap_or(0);
            let Some(end) = start.checked_add(width) else {
                diags.error(
                    DiagCode::ComponentOverflow,
                    Some(StageKind::Fragment),
                    Some(&stage.source_map),
                    Some(entry.span),
                    format!(
                        "fragment output `{}` component qualifier overflows",
                        entry.name
                    ),
                );
                valid = false;
                break;
            };
            if end > 4 {
                diags.error(DiagCode::ComponentOverflow, Some(StageKind::Fragment), Some(&stage.source_map), Some(entry.span), format!(
                        "fragment output `{}` component {start} with width {width} exceeds 4 components",
                        entry.name
                    ));
                valid = false;
                break;
            }
            for offset in 0..width {
                let lane = (start + offset) as usize;
                if lanes[lane].is_some() {
                    diags.error(
                        DiagCode::InvalidLayoutQualifier,
                        Some(StageKind::Fragment),
                        Some(&stage.source_map),
                        Some(entry.span),
                        format!("overlapping component {lane} at fragment output location {loc}"),
                    );
                    valid = false;
                    break;
                }
                lanes[lane] = Some((member_idx, offset as u8, width as u8));
            }
            if !valid {
                break;
            }
            max_end = max_end.max(end);
        }

        if !valid {
            continue;
        }
        let Some(scalar) = shared_scalar else {
            continue;
        };
        let merged_width = max_end.clamp(2, 4);
        let merged_size = VecSize::from_count(merged_width).unwrap_or(VecSize::Four);
        let merged_ty = stage.types.intern(Type::Vector {
            scalar,
            size: merged_size,
        });
        let scalar_ty = stage.types.intern(Type::Scalar(scalar));

        for entry in &group {
            stage.symbols.symbols.get_mut(entry.symbol).kind = SymbolKind::GlobalPrivate;
        }

        let merged_name = if second_blend {
            format!("__out_loc_{loc}_idx1")
        } else {
            format!("__out_loc_{loc}")
        };
        let merged_sym = HirBuilder::new(stage).symbol(
            merged_name.clone(),
            merged_ty,
            SymbolKind::StageOutput,
            group[0].span,
        );

        let mut comps = Vec::with_capacity(merged_width as usize);
        for lane_slot in lanes.iter().take(merged_width as usize) {
            if let Some((member_idx, offset, width)) = *lane_slot {
                let m = &group[member_idx];
                if width == 1 {
                    comps.push(HirBuilder::new(stage).expr(
                        HirExprKind::Symbol(m.symbol),
                        m.ty,
                        span,
                    ));
                } else {
                    let base =
                        HirBuilder::new(stage).expr(HirExprKind::Symbol(m.symbol), m.ty, span);
                    comps.push(HirBuilder::new(stage).expr(
                        HirExprKind::Swizzle {
                            base,
                            indices: [offset, 0, 0, 0],
                            len: 1,
                        },
                        scalar_ty,
                        span,
                    ));
                }
            } else {
                let zero_cv = match scalar {
                    ScalarTy::F32 => ConstValue::F32(0.0),
                    ScalarTy::F64 => ConstValue::F64(0.0),
                    ScalarTy::I32 => ConstValue::I32(0),
                    ScalarTy::U32 => ConstValue::U32(0),
                    ScalarTy::Bool => ConstValue::Bool(false),
                };
                comps.push(HirBuilder::new(stage).expr(
                    HirExprKind::Const(zero_cv),
                    scalar_ty,
                    span,
                ));
            }
        }
        let composed = HirBuilder::new(stage).expr(
            HirExprKind::Compose {
                ty: merged_ty,
                components: comps,
            },
            merged_ty,
            span,
        );
        let lhs = HirBuilder::new(stage).expr(HirExprKind::Symbol(merged_sym), merged_ty, span);
        post_stmts.push(HirBuilder::new(stage).assign_stmt(lhs, composed, span));

        color_slots.push(ColorOutSlot {
            location: loc,
            second_blend,
            symbol: merged_sym,
            name: merged_name,
            declared_ty: merged_ty,
            emitted_ty: merged_ty,
            written: group.iter().any(|entry| entry.written),
        });
    }

    // WARN(spec-reading): gl_FragColor binds location 0 and gl_FragData[k] binds each live constant slot or the entire resolved source extent for dynamic accesses, erroring on collisions, GLSL 4.60 §7.2
    if let Some(fc_sym) = HirBuilder::new(stage).find_builtin(BuiltinVar::FragColor)
        && used.contains(&fc_sym)
    {
        let fc_span = stage.symbols.symbols.get(fc_sym).span;
        if used_out_locs.contains(&(0, false)) {
            diags.error(
                DiagCode::LocationOverflow,
                Some(StageKind::Fragment),
                Some(&stage.source_map),
                Some(fc_span),
                "cannot combine `gl_FragColor` with another fragment output at location 0",
            );
        } else {
            stage.symbols.symbols.get_mut(fc_sym).kind = SymbolKind::StageOutput;
            HirBuilder::new(stage).ensure_global(fc_sym);
            used_out_locs.insert((0, false));
            color_slots.push(ColorOutSlot {
                location: 0,
                second_blend: false,
                symbol: fc_sym,
                name: "__out0".to_owned(),
                declared_ty: vec4_ty,
                emitted_ty: vec4_ty,
                written: stage_writes.writes_symbol(fc_sym),
            });
        }
    }

    if let Some((fd_sym, fd_len, slots)) = frag_data {
        let fd_ty = stage.symbols.symbols.get(fd_sym).ty;
        stage.symbols.symbols.get_mut(fd_sym).kind = SymbolKind::GlobalPrivate;
        HirBuilder::new(stage).ensure_global(fd_sym);
        for (k, fd_span) in slots {
            if used_out_locs.contains(&(k, false)) {
                diags.error(DiagCode::LocationOverflow, Some(StageKind::Fragment), Some(&stage.source_map), Some(fd_span), format!(
                        "cannot combine `gl_FragData[{k}]` with another fragment output at location {k}"
                    ));
                continue;
            }
            used_out_locs.insert((k, false));
            let out_name = format!("__out{k}");
            let out_sym = HirBuilder::new(stage).symbol(
                out_name.clone(),
                vec4_ty,
                SymbolKind::StageOutput,
                span,
            );
            let base = HirBuilder::new(stage).expr(HirExprKind::Symbol(fd_sym), fd_ty, span);
            let idx =
                HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::U32(k)), u32_ty, span);
            let rhs =
                HirBuilder::new(stage).expr(HirExprKind::Index { base, index: idx }, vec4_ty, span);
            let lhs = HirBuilder::new(stage).expr(HirExprKind::Symbol(out_sym), vec4_ty, span);
            post_stmts.push(HirBuilder::new(stage).assign_stmt(lhs, rhs, span));
            color_slots.push(ColorOutSlot {
                location: k,
                second_blend: false,
                symbol: out_sym,
                name: out_name,
                declared_ty: vec4_ty,
                emitted_ty: vec4_ty,
                written: stage_writes.writes_array_slot(fd_sym, k, fd_len),
            });
        }
    }

    // 7. Narrow fragment output widening.
    // WARN(spec-reading): narrow fragment outputs are widened to vec4/ivec4/uvec4 with default components (0, 0, 1) to match RGBA render targets, no rule found
    if env.conventions.widen_narrow_frag_outputs {
        for slot in &mut color_slots {
            let narrow_info = match stage.types.get(slot.declared_ty).clone() {
                Type::Scalar(s) if matches!(s, ScalarTy::F32 | ScalarTy::I32 | ScalarTy::U32) => {
                    Some((s, 1u8))
                }
                Type::Vector { scalar, size }
                    if matches!(scalar, ScalarTy::F32 | ScalarTy::I32 | ScalarTy::U32)
                        && matches!(size, VecSize::Two | VecSize::Three) =>
                {
                    Some((scalar, size.count() as u8))
                }
                _ => None,
            };
            if let Some((scalar, width)) = narrow_info {
                let orig_sym = slot.symbol;
                let orig_ty = slot.declared_ty;
                stage.symbols.symbols.get_mut(orig_sym).kind = SymbolKind::GlobalPrivate;
                let wide_ty = stage.types.intern(Type::Vector {
                    scalar,
                    size: VecSize::Four,
                });
                let s_ty = stage.types.intern(Type::Scalar(scalar));
                let wide_sym = HirBuilder::new(stage).symbol(
                    format!("__out_wide_{}", slot.location),
                    wide_ty,
                    SymbolKind::StageOutput,
                    span,
                );
                let make_zero = |stage: &mut TypedStage| -> HirExprId {
                    let cv = match scalar {
                        ScalarTy::F32 => ConstValue::F32(0.0),
                        ScalarTy::I32 => ConstValue::I32(0),
                        _ => ConstValue::U32(0),
                    };
                    HirBuilder::new(stage).expr(HirExprKind::Const(cv), s_ty, span)
                };
                let make_one = |stage: &mut TypedStage| -> HirExprId {
                    let cv = match scalar {
                        ScalarTy::F32 => ConstValue::F32(1.0),
                        ScalarTy::I32 => ConstValue::I32(1),
                        _ => ConstValue::U32(1),
                    };
                    HirBuilder::new(stage).expr(HirExprKind::Const(cv), s_ty, span)
                };
                let mut comps = Vec::with_capacity(4);
                if width == 1 {
                    comps.push(HirBuilder::new(stage).expr(
                        HirExprKind::Symbol(orig_sym),
                        orig_ty,
                        span,
                    ));
                    comps.push(make_zero(stage));
                    comps.push(make_zero(stage));
                    comps.push(make_one(stage));
                } else {
                    for idx in 0..width {
                        let base = HirBuilder::new(stage).expr(
                            HirExprKind::Symbol(orig_sym),
                            orig_ty,
                            span,
                        );
                        comps.push(HirBuilder::new(stage).expr(
                            HirExprKind::Swizzle {
                                base,
                                indices: [idx, 0, 0, 0],
                                len: 1,
                            },
                            s_ty,
                            span,
                        ));
                    }
                    if width == 2 {
                        comps.push(make_zero(stage));
                    }
                    comps.push(make_one(stage));
                }
                let widened = HirBuilder::new(stage).expr(
                    HirExprKind::Compose {
                        ty: wide_ty,
                        components: comps,
                    },
                    wide_ty,
                    span,
                );
                let lhs = HirBuilder::new(stage).expr(HirExprKind::Symbol(wide_sym), wide_ty, span);
                post_stmts.push(HirBuilder::new(stage).assign_stmt(lhs, widened, span));
                slot.symbol = wide_sym;
                slot.emitted_ty = wide_ty;
            }
        }
    }

    // 8. Alpha test / dual alpha test on location 0 output.
    let active_alpha_test = match &env.fragment.dual_alpha_test {
        Some(dual) => {
            dual.primary_test.is_some_and(|t| t.op != CompareOp::Always)
                || dual
                    .secondary_test
                    .is_some_and(|t| t.op != CompareOp::Always)
        }
        None => env
            .fragment
            .alpha_test
            .is_some_and(|t| t.op != CompareOp::Always),
    };
    if active_alpha_test {
        let out0 = color_slots
            .iter()
            .find(|slot| slot.location == 0 && !slot.second_blend);
        match out0 {
            Some(out0)
                if matches!(
                    stage.types.get(out0.emitted_ty),
                    Type::Vector {
                        scalar: ScalarTy::F32,
                        size: VecSize::Four
                    }
                ) =>
            {
                let out0_sym = out0.symbol;
                let out0_ty = out0.emitted_ty;
                if let Some(dual) = &env.fragment.dual_alpha_test
                    && dual.primary_test != dual.secondary_test
                {
                    if let Some(cutout_sym) = plan.fragment_cutout_sym {
                        let mut then_body = Vec::new();
                        let mut else_body = Vec::new();
                        if let Some(t) = dual.primary_test {
                            emit_alpha_test_stmt(stage, out0_sym, out0_ty, t, &mut then_body);
                        }
                        if let Some(t) = dual.secondary_test {
                            emit_alpha_test_stmt(stage, out0_sym, out0_ty, t, &mut else_body);
                        }
                        if !then_body.is_empty() || !else_body.is_empty() {
                            let c_ref = HirBuilder::new(stage).expr(
                                HirExprKind::Symbol(cutout_sym),
                                u32_ty,
                                span,
                            );
                            let zero_u = HirBuilder::new(stage).expr(
                                HirExprKind::Const(ConstValue::U32(0)),
                                u32_ty,
                                span,
                            );
                            let cond = HirBuilder::new(stage).expr(
                                HirExprKind::Binary {
                                    op: BinaryOp::Eq,
                                    lhs: c_ref,
                                    rhs: zero_u,
                                },
                                bool_ty,
                                span,
                            );
                            post_stmts.push(HirBuilder::new(stage).stmt(
                                HirStmtKind::If {
                                    cond,
                                    then_body,
                                    else_body,
                                },
                                span,
                            ));
                        }
                    } else {
                        diags.error(DiagCode::UnsupportedFeature, Some(StageKind::Fragment), Some(&stage.source_map), None, "dual alpha test with distinct primary and secondary tests requires a paired vertex stage");
                    }
                } else {
                    let eff_test = env
                        .fragment
                        .dual_alpha_test
                        .as_ref()
                        .map_or(env.fragment.alpha_test, |d| d.primary_test);
                    if let Some(test) = eff_test {
                        emit_alpha_test_stmt(stage, out0_sym, out0_ty, test, &mut post_stmts);
                    }
                }
            }
            other => {
                let err_span = other.map(|s| stage.symbols.symbols.get(s.symbol).span);
                diags.error(
                    DiagCode::TypeMismatch,
                    Some(StageKind::Fragment),
                    Some(&stage.source_map),
                    err_span,
                    "alpha test requires a vec4 fragment output at location 0",
                );
            }
        }
    }

    // 9. Output post-processing (`QuantizeUnorm`, `QuantizeSnorm`, `DecodeLinearLight`, `BitcastToInt`).
    for slot in &mut color_slots {
        if slot.second_blend {
            continue;
        }
        if let Some(&pp) = env.fragment.output_post_process.get(&slot.location) {
            let slot_span = stage.symbols.symbols.get(slot.symbol).span;
            apply_output_post_process(
                stage,
                slot.location,
                slot_span,
                &mut slot.symbol,
                &mut slot.emitted_ty,
                pp,
                &mut post_stmts,
                diags,
            );
        }
    }

    // 10. Emit color output slots and reflection.
    let mut refl_type_cache: BTreeMap<TypeId, TypeId> = BTreeMap::new();
    for slot in color_slots {
        let (interp, sampling) = match stage.types.get(slot.emitted_ty) {
            Type::Scalar(s) | Type::Vector { scalar: s, .. } if s.is_integer() => {
                (Some(Interpolation::Flat), None)
            }
            _ => (None, None),
        };
        iface.outputs.push(EntryIoSlot {
            symbol: slot.symbol,
            name: slot.name.clone(),
            ty: slot.emitted_ty,
            binding: EntryBinding::Location {
                location: slot.location,
                interp,
                sampling,
                second_blend_source: slot.second_blend,
            },
        });
        let slot_span = Some(stage.symbols.symbols.get(slot.symbol).span);
        let refl_decl = import_type_or_error(
            &stage.types,
            &mut reflection.types,
            slot.declared_ty,
            &mut refl_type_cache,
            limits.max_type_depth,
            stage,
            slot_span,
            diags,
        );
        let refl_emit = import_type_or_error(
            &stage.types,
            &mut reflection.types,
            slot.emitted_ty,
            &mut refl_type_cache,
            limits.max_type_depth,
            stage,
            slot_span,
            diags,
        );
        reflection.outputs.push(OutputReflection {
            location: slot.location,
            name: slot.name,
            declared_ty: refl_decl,
            emitted_ty: refl_emit,
            written: slot.written,
        });
    }

    // 11. Built-in fragment outputs (`gl_FragDepth`, `gl_SampleMask`).
    if let Some(fd_sym) = HirBuilder::new(stage).find_builtin(BuiltinVar::FragDepth)
        && (used.contains(&fd_sym) || env.fragment.far_depth)
    {
        HirBuilder::new(stage).ensure_global(fd_sym);
        iface.outputs.push(EntryIoSlot {
            symbol: fd_sym,
            name: "gl_FragDepth".to_owned(),
            ty: f32_ty,
            binding: EntryBinding::BuiltIn(BuiltinVar::FragDepth),
        });
    }

    iface.outputs.extend(sample_mask_slots);
    post_stmts.extend(sample_mask_stmts);

    wrap_entry_function(stage, prelude_stmts, post_stmts, diags);
    hooks.refresh_usage(stage, &mut iface, diags);
    iface
}

fn emit_alpha_test_stmt(
    stage: &mut TypedStage,
    out0_sym: SymbolId,
    out0_ty: TypeId,
    spec: AlphaTestSpec,
    out_stmts: &mut Vec<HirStmtId>,
) {
    let span = Span::SYNTHETIC;
    match spec.op {
        CompareOp::Always => return,
        CompareOp::Never => {
            out_stmts.push(HirBuilder::new(stage).stmt(HirStmtKind::Discard, span));
            return;
        }
        _ => {}
    }
    let bin_op = match spec.op {
        CompareOp::Less => BinaryOp::Lt,
        CompareOp::Equal => BinaryOp::Eq,
        CompareOp::LessEqual => BinaryOp::Le,
        CompareOp::Greater => BinaryOp::Gt,
        CompareOp::NotEqual => BinaryOp::Ne,
        CompareOp::GreaterEqual => BinaryOp::Ge,
        CompareOp::Never | CompareOp::Always => return,
    };
    let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
    let bool_ty = stage.types.intern(Type::Scalar(ScalarTy::Bool));
    let out_ref = HirBuilder::new(stage).expr(HirExprKind::Symbol(out0_sym), out0_ty, span);
    let alpha = HirBuilder::new(stage).expr(
        HirExprKind::Swizzle {
            base: out_ref,
            indices: [3, 0, 0, 0],
            len: 1,
        },
        f32_ty,
        span,
    );
    let r = HirBuilder::new(stage).expr(
        HirExprKind::Const(ConstValue::F32(spec.reference)),
        f32_ty,
        span,
    );
    let cmp = HirBuilder::new(stage).expr(
        HirExprKind::Binary {
            op: bin_op,
            lhs: alpha,
            rhs: r,
        },
        bool_ty,
        span,
    );
    // WARN(spec-reading): alpha test discards on !(alpha op ref) so NaN alpha fails the test and discards per OpenGL compatibility rules, no rule found
    let cond = HirBuilder::new(stage).expr(
        HirExprKind::Unary {
            op: UnaryOp::Not,
            operand: cmp,
        },
        bool_ty,
        span,
    );
    let disc = HirBuilder::new(stage).stmt(HirStmtKind::Discard, span);
    out_stmts.push(HirBuilder::new(stage).stmt(
        HirStmtKind::If {
            cond,
            then_body: vec![disc],
            else_body: Vec::new(),
        },
        span,
    ));
}

#[allow(clippy::too_many_arguments)]
fn emit_quantize_output(
    stage: &mut TypedStage,
    loc: u32,
    slot_span: Span,
    sym_id: SymbolId,
    emitted_ty: TypeId,
    bits: u8,
    channels: u8,
    signed: bool,
    out_stmts: &mut Vec<HirStmtId>,
    diags: &mut DiagnosticBag,
) {
    let label = if signed {
        "QuantizeSnorm"
    } else {
        "QuantizeUnorm"
    };
    let (is_vec, width) = match *stage.types.get(emitted_ty) {
        Type::Scalar(ScalarTy::F32) => (false, 1u8),
        Type::Vector {
            scalar: ScalarTy::F32,
            size,
        } => (true, size.count() as u8),
        _ => {
            diags.stage_error(
                stage,
                DiagCode::TypeMismatch,
                Some(slot_span),
                format!(
                    "output post-process {label} at location {loc} requires an f32 scalar or vector output"
                ),
            );
            return;
        }
    };
    let min_bits = if signed { 2u8 } else { 1u8 };
    if !(min_bits..=24).contains(&bits) {
        diags.stage_error(
            stage,
            DiagCode::InvalidLayoutQualifier,
            Some(slot_span),
            format!(
                "output post-process {label} bits ({bits}) at location {loc} must be in {min_bits}..=24"
            ),
        );
        return;
    }
    let span = Span::SYNTHETIC;
    let f32_ty = stage.types.scalar(ScalarTy::F32);
    let max_val = if signed {
        ((1u32 << (bits - 1)) - 1) as f32
    } else {
        ((1u32 << bits) - 1) as f32
    };
    let mut b = HirBuilder::new(stage);
    // WARN(spec-reading): QuantizeUnorm uses floor(clamp(x,0,1)*max+0.5)/max and QuantizeSnorm uses clamp(round(clamp(x,-1,1)*max)/max,-1,1) for bits in 1..=24 or 2..=24, no rule found
    let q_scalar = |b: &mut HirBuilder<'_>, x: HirExprId| -> HirExprId {
        let lo = b.const_f32(if signed { -1.0 } else { 0.0 }, span);
        let hi = b.const_f32(1.0, span);
        let cl = b.builtin_call(BuiltinFn::Clamp, vec![x, lo, hi], f32_ty, span);
        let m1 = b.const_f32(max_val, span);
        let scaled = b.bin(BinaryOp::Mul, cl, m1, f32_ty, span);
        let rounded = if signed {
            b.builtin_call(BuiltinFn::Round, vec![scaled], f32_ty, span)
        } else {
            let half = b.const_f32(0.5, span);
            let shifted = b.bin(BinaryOp::Add, scaled, half, f32_ty, span);
            b.builtin_call(BuiltinFn::Floor, vec![shifted], f32_ty, span)
        };
        let m2 = b.const_f32(max_val, span);
        let div = b.bin(BinaryOp::Div, rounded, m2, f32_ty, span);
        if signed {
            let lo2 = b.const_f32(-1.0, span);
            let hi2 = b.const_f32(1.0, span);
            b.builtin_call(BuiltinFn::Clamp, vec![div, lo2, hi2], f32_ty, span)
        } else {
            div
        }
    };
    let rhs = if !is_vec {
        let v = b.expr(HirExprKind::Symbol(sym_id), emitted_ty, span);
        if channels > 0 { q_scalar(&mut b, v) } else { v }
    } else {
        let mut comps = Vec::with_capacity(width as usize);
        for c in 0..width {
            let base = b.expr(HirExprKind::Symbol(sym_id), emitted_ty, span);
            let comp = b.swizzle_scalar(base, c, f32_ty, span);
            if c < channels {
                comps.push(q_scalar(&mut b, comp));
            } else {
                comps.push(comp);
            }
        }
        b.compose(emitted_ty, comps, span)
    };
    let lhs = b.expr(HirExprKind::Symbol(sym_id), emitted_ty, span);
    out_stmts.push(b.assign_stmt(lhs, rhs, span));
}

#[allow(clippy::too_many_arguments)]
fn apply_output_post_process(
    stage: &mut TypedStage,
    loc: u32,
    slot_span: Span,
    sym_id: &mut SymbolId,
    emitted_ty: &mut TypeId,
    pp: OutputPostProcess,
    out_stmts: &mut Vec<HirStmtId>,
    diags: &mut DiagnosticBag,
) {
    let span = Span::SYNTHETIC;
    let f32_ty = stage.types.scalar(ScalarTy::F32);
    let vec3_ty = stage.types.vec(ScalarTy::F32, VecSize::Three);
    let vec4_ty = stage.types.vec(ScalarTy::F32, VecSize::Four);
    let bvec3_ty = stage.types.vec(ScalarTy::Bool, VecSize::Three);
    let bool_ty = stage.types.scalar(ScalarTy::Bool);

    match pp {
        OutputPostProcess::QuantizeUnorm { bits, channels } => {
            emit_quantize_output(
                stage,
                loc,
                slot_span,
                *sym_id,
                *emitted_ty,
                bits,
                channels,
                false,
                out_stmts,
                diags,
            );
        }
        OutputPostProcess::QuantizeSnorm { bits, channels } => {
            emit_quantize_output(
                stage,
                loc,
                slot_span,
                *sym_id,
                *emitted_ty,
                bits,
                channels,
                true,
                out_stmts,
                diags,
            );
        }
        // WARN(spec-reading): DecodeLinearLight clamps negative/NaN RGB to 0 before pow(2.2) and clamps alpha to [0,1] without gamma decode, no rule found
        OutputPostProcess::DecodeLinearLight => {
            if *emitted_ty != vec4_ty {
                diags.error(DiagCode::TypeMismatch, Some(StageKind::Fragment), Some(&stage.source_map), Some(slot_span), format!(
                        "output post-process DecodeLinearLight at location {loc} requires a vec4 output"
                    ));
                return;
            }
            let r1 = HirBuilder::new(stage).expr(HirExprKind::Symbol(*sym_id), vec4_ty, span);
            let rgb1 = HirBuilder::new(stage).expr(
                HirExprKind::Swizzle {
                    base: r1,
                    indices: [0, 1, 2, 0],
                    len: 3,
                },
                vec3_ty,
                span,
            );
            let r2 = HirBuilder::new(stage).expr(HirExprKind::Symbol(*sym_id), vec4_ty, span);
            let rgb2 = HirBuilder::new(stage).expr(
                HirExprKind::Swizzle {
                    base: r2,
                    indices: [0, 1, 2, 0],
                    len: 3,
                },
                vec3_ty,
                span,
            );
            let z0 =
                HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::F32(0.0)), f32_ty, span);
            let zero3_a = HirBuilder::new(stage).expr(
                HirExprKind::Coerce {
                    expr: z0,
                    kind: Coercion::ScalarSplat(VecSize::Three),
                },
                vec3_ty,
                span,
            );
            let z1 =
                HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::F32(0.0)), f32_ty, span);
            let zero3_b = HirBuilder::new(stage).expr(
                HirExprKind::Coerce {
                    expr: z1,
                    kind: Coercion::ScalarSplat(VecSize::Three),
                },
                vec3_ty,
                span,
            );
            let gt = HirBuilder::new(stage).expr(
                HirExprKind::Call {
                    target: CallTarget::Builtin(BuiltinFn::GreaterThan),
                    args: vec![rgb2, zero3_b],
                },
                bvec3_ty,
                span,
            );
            let clean_rgb = HirBuilder::new(stage).expr(
                HirExprKind::Call {
                    target: CallTarget::Builtin(BuiltinFn::Mix),
                    args: vec![zero3_a, rgb1, gt],
                },
                vec3_ty,
                span,
            );
            let g_s =
                HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::F32(2.2)), f32_ty, span);
            let gamma = HirBuilder::new(stage).expr(
                HirExprKind::Coerce {
                    expr: g_s,
                    kind: Coercion::ScalarSplat(VecSize::Three),
                },
                vec3_ty,
                span,
            );
            let lin_rgb = HirBuilder::new(stage).expr(
                HirExprKind::Call {
                    target: CallTarget::Builtin(BuiltinFn::Pow),
                    args: vec![clean_rgb, gamma],
                },
                vec3_ty,
                span,
            );

            let ra1 = HirBuilder::new(stage).expr(HirExprKind::Symbol(*sym_id), vec4_ty, span);
            let a1 = HirBuilder::new(stage).expr(
                HirExprKind::Swizzle {
                    base: ra1,
                    indices: [3, 0, 0, 0],
                    len: 1,
                },
                f32_ty,
                span,
            );
            let ra2 = HirBuilder::new(stage).expr(HirExprKind::Symbol(*sym_id), vec4_ty, span);
            let a2 = HirBuilder::new(stage).expr(
                HirExprKind::Swizzle {
                    base: ra2,
                    indices: [3, 0, 0, 0],
                    len: 1,
                },
                f32_ty,
                span,
            );
            let za =
                HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::F32(0.0)), f32_ty, span);
            let a_gt = HirBuilder::new(stage).expr(
                HirExprKind::Binary {
                    op: BinaryOp::Gt,
                    lhs: a1,
                    rhs: za,
                },
                bool_ty,
                span,
            );
            let za2 =
                HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::F32(0.0)), f32_ty, span);
            let clean_a = HirBuilder::new(stage).expr(
                HirExprKind::Ternary {
                    cond: a_gt,
                    then_expr: a2,
                    else_expr: za2,
                },
                f32_ty,
                span,
            );
            let lo =
                HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::F32(0.0)), f32_ty, span);
            let hi =
                HirBuilder::new(stage).expr(HirExprKind::Const(ConstValue::F32(1.0)), f32_ty, span);
            let clamped_a = HirBuilder::new(stage).expr(
                HirExprKind::Call {
                    target: CallTarget::Builtin(BuiltinFn::Clamp),
                    args: vec![clean_a, lo, hi],
                },
                f32_ty,
                span,
            );
            let result = HirBuilder::new(stage).expr(
                HirExprKind::Compose {
                    ty: vec4_ty,
                    components: vec![lin_rgb, clamped_a],
                },
                vec4_ty,
                span,
            );
            let lhs = HirBuilder::new(stage).expr(HirExprKind::Symbol(*sym_id), vec4_ty, span);
            out_stmts.push(HirBuilder::new(stage).assign_stmt(lhs, result, span));
        }
        // WARN(spec-reading): BitcastToInt reinterprets f32 output bits as i32/u32 via floatBitsToInt/floatBitsToUint and switches the slot emitted type, GLSL 4.60 §8.3
        OutputPostProcess::BitcastToInt { signed } => {
            let target_scalar = if signed { ScalarTy::I32 } else { ScalarTy::U32 };
            let target_ty = match stage.types.get(*emitted_ty).clone() {
                Type::Scalar(ScalarTy::F32) => stage.types.intern(Type::Scalar(target_scalar)),
                Type::Vector {
                    scalar: ScalarTy::F32,
                    size,
                } => stage.types.intern(Type::Vector {
                    scalar: target_scalar,
                    size,
                }),
                _ => {
                    diags.error(DiagCode::TypeMismatch, Some(StageKind::Fragment), Some(&stage.source_map), Some(slot_span), format!(
                            "output post-process BitcastToInt at location {loc} requires an f32 scalar or vector output"
                        ));
                    return;
                }
            };
            let old_sym = *sym_id;
            let old_ty = *emitted_ty;
            stage.symbols.symbols.get_mut(old_sym).kind = SymbolKind::GlobalPrivate;
            let bits_sym = HirBuilder::new(stage).symbol(
                format!("__out_bits_{loc}"),
                target_ty,
                SymbolKind::StageOutput,
                span,
            );
            let val_ref = HirBuilder::new(stage).expr(HirExprKind::Symbol(old_sym), old_ty, span);
            let builtin = if signed {
                BuiltinFn::FloatBitsToInt
            } else {
                BuiltinFn::FloatBitsToUint
            };
            let cast = HirBuilder::new(stage).expr(
                HirExprKind::Call {
                    target: CallTarget::Builtin(builtin),
                    args: vec![val_ref],
                },
                target_ty,
                span,
            );
            let lhs = HirBuilder::new(stage).expr(HirExprKind::Symbol(bits_sym), target_ty, span);
            out_stmts.push(HirBuilder::new(stage).assign_stmt(lhs, cast, span));
            *sym_id = bits_sym;
            *emitted_ty = target_ty;
        }
    }
}

fn lower_compute_stage(stage: &mut TypedStage, diags: &mut DiagnosticBag) -> StageEntryInterface {
    let wg_size = stage.compute_layout.map_or([1, 1, 1], |l| l.local_size);

    let usage = collect_stage_usage(stage, diags);
    let used = &usage.symbols;
    let mut inputs = Vec::new();
    let mut prelude = Vec::new();
    wire_direct_builtins(
        stage,
        used,
        &[
            (BuiltinVar::NumWorkGroups, "gl_NumWorkGroups"),
            (BuiltinVar::WorkGroupId, "gl_WorkGroupID"),
            (BuiltinVar::LocalInvocationId, "gl_LocalInvocationID"),
            (BuiltinVar::GlobalInvocationId, "gl_GlobalInvocationID"),
            (BuiltinVar::LocalInvocationIndex, "gl_LocalInvocationIndex"),
            (BuiltinVar::NumSubgroups, "gl_NumSubgroups"),
            (BuiltinVar::SubgroupId, "gl_SubgroupID"),
            (BuiltinVar::SubgroupSize, "gl_SubgroupSize"),
        ],
        &mut inputs,
    );

    wire_subgroup_builtins(stage, &usage, &mut inputs, &mut prelude);
    hoist_global_inits(stage, &mut prelude);
    if !prelude.is_empty() {
        wrap_entry_function(stage, prelude, Vec::new(), diags);
    }

    StageEntryInterface {
        entry_name: "main".to_owned(),
        inputs,
        outputs: Vec::new(),
        workgroup_size: wg_size,
        early_depth_test: false,
        depth_layout: None,
    }
}

fn wrap_entry_function(
    stage: &mut TypedStage,
    prelude_stmts: Vec<HirStmtId>,
    post_stmts: Vec<HirStmtId>,
    diags: &mut DiagnosticBag,
) {
    let Some(orig_entry) = stage.entry else {
        return;
    };
    if prelude_stmts.is_empty() && post_stmts.is_empty() {
        return;
    }
    let span = Span::SYNTHETIC;
    let void_ty = stage.types.intern(Type::Void);

    // Rename user main so early returns in user code still execute wrapper post_stmts.
    let orig_sig = stage.functions.get(orig_entry).sig;
    let writes_storage = stage.functions.get(orig_entry).writes_storage;
    stage.functions.get_mut(orig_entry).name = "__user_main".to_owned();
    stage.functions.get_mut(orig_entry).reachable = true;
    stage.symbols.func_sigs.get_mut(orig_sig).name = "__user_main".to_owned();

    let mut b = HirBuilder::new(stage);
    let call_user = b.call(CallTarget::User(orig_entry), Vec::new(), void_ty, span);
    let call_stmt = b.stmt(HirStmtKind::Expr(call_user), span);

    let mut body = Vec::with_capacity(prelude_stmts.len() + 1 + post_stmts.len());
    body.extend(prelude_stmts);
    body.push(call_stmt);
    body.extend(post_stmts);

    match b.register_fn("main", Vec::new(), void_ty, body, writes_storage, span) {
        Ok(wrapper_id) => stage.entry = Some(wrapper_id),
        Err(diag) => diags.push(diag),
    }
}

struct HostHooks<'a> {
    env: &'a Environment,
    limits: &'a Limits,
    cache: &'a mut BuiltinLowerCache,
    inserted: bool,
}

impl<'a> HostHooks<'a> {
    fn new(env: &'a Environment, limits: &'a Limits, cache: &'a mut BuiltinLowerCache) -> Self {
        Self {
            env,
            limits,
            cache,
            inserted: false,
        }
    }

    fn refresh_usage(
        &self,
        stage: &mut TypedStage,
        iface: &mut StageEntryInterface,
        diags: &mut DiagnosticBag,
    ) {
        if self.inserted {
            analyze_stage_reachability(stage, self.limits, diags);
            let usage = collect_stage_usage(stage, diags);
            if uses_subgroup_invocation_id(stage, &usage) {
                ensure_subgroup_invocation_slot(stage, &mut iface.inputs);
            }
        }
    }
}

fn host_type_names(stage: &TypedStage) -> Vec<&str> {
    stage
        .symbols
        .scopes
        .iter()
        .next()
        .map(|(_, scope)| scope.types.keys().map(String::as_str).collect())
        .unwrap_or_default()
}

fn host_snippet_context<'a>(
    check_builtin: &'a mut dyn FnMut(
        &TypedStage,
        BuiltinFn,
        &str,
        Option<&[HirExprId]>,
    ) -> Result<(), TypeCheckError>,
) -> HostSnippetContext<'a> {
    HostSnippetContext {
        lookup_global: lookup_host_global,
        eval_array_dim: eval_host_array_dim,
        check_builtin,
    }
}

fn report_host_diagnostics(
    stage: StageKind,
    hook: &str,
    parsing: bool,
    local_diags: DiagnosticBag,
    diags: &mut DiagnosticBag,
) -> bool {
    let ok = !local_diags.has_errors();
    for mut d in local_diags.into_vec() {
        d.stage = Some(stage);
        d.file = hook.to_owned();
        d.line = 0;
        d.column = 0;
        d.span = None;
        if parsing {
            d.code = DiagCode::InternalError;
            d.message = format!(
                "synthetic host snippet `{hook}` failed to parse: {}",
                d.message
            );
        } else {
            d.message = format!("host snippet `{hook}`: {}", d.message);
        }
        diags.push(d);
    }
    ok
}

fn parse_and_lower_stmts(
    stage: &mut TypedStage,
    source: &str,
    hook: &str,
    hooks: &mut HostHooks<'_>,
    reflection: &ProgramReflection,
    preceding: &[HirStmtId],
    diags: &mut DiagnosticBag,
) -> Vec<HirStmtId> {
    let limits = hooks.limits;
    let ftransform_inputs = prepared_ftransform_inputs(stage, preceding);
    let mut parse_diags = DiagnosticBag::new(limits.max_diagnostics);
    let (roots, unit) = parse_stmts_snippet(
        source,
        stage.stage,
        &host_type_names(stage),
        &hooks.env.dialect,
        limits,
        &mut parse_diags,
    );
    if !report_host_diagnostics(stage.stage, hook, true, parse_diags, diags) {
        return Vec::new();
    }

    let mut local_diags = DiagnosticBag::new(limits.max_diagnostics);
    let mut check_builtin =
        |stage: &TypedStage, builtin, name: &str, args: Option<&[HirExprId]>| {
            check_late_builtin_call(stage, reflection, builtin, name, args)
        };
    // WARN(spec-reading): host snippet calls resolve user functions and stage built-ins via shared sema overload resolution and apply implicit arg coercions, GLSL 4.60 §6.1
    let checked = check_host_snippet_stmts(
        stage,
        &unit,
        &roots,
        hooks.env,
        limits,
        host_snippet_context(&mut check_builtin),
        &mut local_diags,
    );
    if let Some(statements) = &checked
        && !local_diags.has_errors()
    {
        hooks.cache.rewrite_host_snippet(
            stage,
            statements,
            None,
            ftransform_inputs,
            limits,
            &mut local_diags,
        );
    }
    if report_host_diagnostics(stage.stage, hook, false, local_diags, diags)
        && let Some(statements) = checked
    {
        hooks.inserted |= !statements.is_empty();
        return statements;
    }
    Vec::new()
}

#[allow(clippy::too_many_arguments)]
fn parse_and_lower_expr(
    stage: &mut TypedStage,
    source: &str,
    expected_ty: TypeId,
    hook: &str,
    hooks: &mut HostHooks<'_>,
    reflection: &ProgramReflection,
    preceding: &[HirStmtId],
    diags: &mut DiagnosticBag,
) -> Option<HostSnippetExpr> {
    let limits = hooks.limits;
    let ftransform_inputs = prepared_ftransform_inputs(stage, preceding);
    let mut parse_diags = DiagnosticBag::new(limits.max_diagnostics);
    let (root, unit) = parse_expr_snippet(
        source,
        stage.stage,
        &host_type_names(stage),
        &hooks.env.dialect,
        limits,
        &mut parse_diags,
    );
    if !report_host_diagnostics(stage.stage, hook, true, parse_diags, diags) {
        return None;
    }
    let Some(root) = root else {
        diags.error(
            DiagCode::InternalError,
            Some(stage.stage),
            None,
            None,
            format!("synthetic host expression `{hook}` is empty"),
        );
        return None;
    };

    let mut local_diags = DiagnosticBag::new(limits.max_diagnostics);
    let mut check_builtin =
        |stage: &TypedStage, builtin, name: &str, args: Option<&[HirExprId]>| {
            check_late_builtin_call(stage, reflection, builtin, name, args)
        };
    // WARN(spec-reading): host snippets apply GLSL implicit conversions and use the shared constructor plan for explicit casts, GLSL 4.60 §§4.1.10 and 5.4
    let checked = check_host_snippet_expr(
        stage,
        &unit,
        root,
        expected_ty,
        hooks.env,
        limits,
        host_snippet_context(&mut check_builtin),
        &mut local_diags,
    );
    if let Some(expr) = &checked
        && !local_diags.has_errors()
    {
        hooks.cache.rewrite_host_snippet(
            stage,
            &expr.statements,
            Some(expr.value),
            ftransform_inputs,
            limits,
            &mut local_diags,
        );
    }
    if !report_host_diagnostics(stage.stage, hook, false, local_diags, diags) {
        return None;
    }
    hooks.inserted |= checked.is_some();
    checked
}

fn prepared_ftransform_inputs(
    stage: &TypedStage,
    prelude: &[HirStmtId],
) -> Option<(SymbolId, SymbolId)> {
    let mut mvp = None;
    let mut vertex = None;
    let mut pending = Vec::new();
    let mut roots = prelude.iter();
    while let Some(&stmt) = pending.pop().or_else(|| roots.next()) {
        let expr = match &stage.stmts.get(stmt).kind {
            HirStmtKind::Block(inner) => {
                pending.extend(inner.iter().rev());
                continue;
            }
            HirStmtKind::Expr(expr) => *expr,
            _ => continue,
        };
        let HirExprKind::Assign {
            lhs,
            op: AssignOp::Assign,
            ..
        } = stage.exprs.get(expr).kind
        else {
            continue;
        };
        let HirExprKind::Symbol(symbol) = stage.exprs.get(lhs).kind else {
            continue;
        };
        let sym = stage.symbols.symbols.get(symbol);
        if sym.kind != SymbolKind::GlobalPrivate || !stage.globals.contains(&symbol) {
            continue;
        }
        match (sym.name.as_str(), stage.types.get(sym.ty)) {
            (
                "gl_ModelViewProjectionMatrix",
                Type::Matrix {
                    scalar: ScalarTy::F32,
                    cols: VecSize::Four,
                    rows: VecSize::Four,
                },
            ) => mvp = Some(symbol),
            (
                "gl_Vertex",
                Type::Vector {
                    scalar: ScalarTy::F32,
                    size: VecSize::Four,
                },
            ) => {
                vertex = Some(symbol);
            }
            _ => {}
        }
    }
    mvp.zip(vertex)
}

fn find_or_create_compat_vertex_builtin(stage: &mut TypedStage, name: &str) -> Option<SymbolId> {
    let (bv, ty) = match name {
        "gl_Vertex" => (
            BuiltinVar::Vertex,
            stage.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four,
            }),
        ),
        "gl_Normal" => (
            BuiltinVar::Normal,
            stage.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Three,
            }),
        ),
        "gl_Color" => (
            BuiltinVar::Color,
            stage.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four,
            }),
        ),
        "gl_SecondaryColor" => (
            BuiltinVar::SecondaryColor,
            stage.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four,
            }),
        ),
        "gl_MultiTexCoord0" => (
            BuiltinVar::MultiTexCoord0,
            stage.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four,
            }),
        ),
        "gl_MultiTexCoord1" => (
            BuiltinVar::MultiTexCoord1,
            stage.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four,
            }),
        ),
        "gl_MultiTexCoord2" => (
            BuiltinVar::MultiTexCoord2,
            stage.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four,
            }),
        ),
        "gl_MultiTexCoord3" => (
            BuiltinVar::MultiTexCoord3,
            stage.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four,
            }),
        ),
        "gl_MultiTexCoord4" => (
            BuiltinVar::MultiTexCoord4,
            stage.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four,
            }),
        ),
        "gl_MultiTexCoord5" => (
            BuiltinVar::MultiTexCoord5,
            stage.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four,
            }),
        ),
        "gl_MultiTexCoord6" => (
            BuiltinVar::MultiTexCoord6,
            stage.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four,
            }),
        ),
        "gl_MultiTexCoord7" => (
            BuiltinVar::MultiTexCoord7,
            stage.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four,
            }),
        ),
        "gl_FogCoord" => (
            BuiltinVar::FogCoord,
            stage.types.intern(Type::Scalar(ScalarTy::F32)),
        ),
        _ => return None,
    };
    if let Some(sym_id) = HirBuilder::new(stage).find_builtin(bv) {
        stage.symbols.symbols.get_mut(sym_id).kind = SymbolKind::GlobalPrivate;
        HirBuilder::new(stage).ensure_global(sym_id);
        return Some(sym_id);
    }
    let sym_id = HirBuilder::new(stage).symbol(
        name.to_owned(),
        ty,
        SymbolKind::GlobalPrivate,
        Span::SYNTHETIC,
    );
    HirBuilder::new(stage).ensure_global(sym_id);
    Some(sym_id)
}

fn eval_host_array_dim(
    stage: &TypedStage,
    expr: HirExprId,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> Option<u32> {
    let ctx = ConstEvalCtx {
        types: &stage.types,
        symbols: &stage.symbols,
        exprs: &stage.exprs,
        limits,
        allow_non_finite_fallback: false,
        source_map: None,
        stage: stage.stage,
        compute_layout: stage.compute_layout,
    };
    eval_hir_const_u32(expr, &ctx, diags)
}

// WARN(spec-reading): host snippets resolve names against locals, post-lowering globals, UBO/SSBO members, and lazily allocated compat vertex built-ins, no rule found
fn lookup_host_global(
    stage: &mut TypedStage,
    name: &str,
    span: Span,
) -> Result<Option<HirExprId>, TypeCheckError> {
    for &gid in &stage.globals {
        if stage.symbols.symbols.get(gid).name == name {
            return Ok(Some(HirBuilder::new(stage).sym(gid, span)));
        }
    }
    if let Some((blk, idx, ty)) = find_uniform_field(stage, name) {
        return Ok(Some(make_uniform_field_read(stage, blk, idx, ty)));
    }
    for &gid in &stage.globals {
        let sym = stage.symbols.symbols.get(gid);
        if matches!(sym.kind, SymbolKind::StorageBlock { .. })
            && let Type::Struct(def) = stage.types.get(sym.ty)
            && let Some((idx, field)) = def.fields.iter().enumerate().find(|(_, f)| f.name == name)
        {
            let ty = field.ty;
            let mut b = HirBuilder::new(stage);
            let base = b.sym(gid, span);
            return Ok(Some(b.field(base, idx as u32, ty, span)));
        }
    }
    if stage.stage == StageKind::Vertex
        && let Some(symbol) = find_or_create_compat_vertex_builtin(stage, name)
    {
        return Ok(Some(HirBuilder::new(stage).sym(symbol, span)));
    }
    if stage
        .symbols
        .symbols
        .iter()
        .any(|(_, sym)| sym.name == name && sym.kind == SymbolKind::StorageImage)
    {
        return Err(TypeCheckError {
            code: DiagCode::UndeclaredResource,
            message: format!("storage image `{name}` lacks a prepared binding"),
            arg_index: None,
        });
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::{AlphaTestSpec, CompareOp, DualAlphaTestSpec};
    use crate::hir::ComputeLayout;
    use crate::test_util::{
        BackendCheckOpts, add_expr, add_main, add_stmt, compile_and_validate_stages, compile_stage,
        empty_stage, try_compile_stage, try_compile_stages,
    };
    use crate::types::{StructDef, StructFieldTy};

    fn check_test_host_expr(
        stage: &mut TypedStage,
        source: &str,
        expected_ty: TypeId,
        hook: &str,
        limits: &Limits,
        diags: &mut DiagnosticBag,
    ) -> Option<HirExprId> {
        parse_and_lower_expr(
            stage,
            source,
            expected_ty,
            hook,
            &mut HostHooks::new(
                &Environment::default(),
                limits,
                &mut BuiltinLowerCache::default(),
            ),
            &ProgramReflection::default(),
            &[],
            diags,
        )
        .map(|expr| {
            assert!(expr.statements.is_empty(), "{source}");
            expr.value
        })
    }

    fn check_test_host_stmts(
        stage: &mut TypedStage,
        source: &str,
        hook: &str,
        limits: &Limits,
        diags: &mut DiagnosticBag,
    ) -> Vec<HirStmtId> {
        parse_and_lower_stmts(
            stage,
            source,
            hook,
            &mut HostHooks::new(
                &Environment::default(),
                limits,
                &mut BuiltinLowerCache::default(),
            ),
            &ProgramReflection::default(),
            &[],
            diags,
        )
    }

    #[test]
    fn signed_vertex_index_names_share_unsigned_entry_inputs() {
        let stages = [crate::env::StageSource {
            stage: StageKind::Vertex,
            file: "signed_indices.vert",
            dir: "",
            source: r#"#version 460 core
void main() {
    int vertex = gl_VertexIndex;
    int instance = gl_InstanceIndex;
    int legacy_vertex = gl_VertexID;
    int legacy_instance = gl_InstanceID;
    gl_Position = vec4(vertex, instance, legacy_vertex, legacy_instance);
}
"#,
        }];
        for id_override in [None, Some("int(gl_VertexIndex) - 7".to_owned())] {
            let mut env = Environment::default();
            env.vertex.vertex_id_expr = id_override;
            let program = crate::compile_program(&crate::env::ProgramInput {
                stages: &stages,
                env: &env,
                includes: &crate::pp::NoIncludes,
                limits: &Limits::default(),
                allow_extra_resource: None,
            })
            .expect("signed source indices must compile");
            let module = &program.stages[&StageKind::Vertex].module;
            let args = &module.entry_points[0].function.arguments;
            for index in [naga::BuiltIn::VertexIndex, naga::BuiltIn::InstanceIndex] {
                let mut matches = args
                    .iter()
                    .filter(|arg| arg.binding == Some(naga::Binding::BuiltIn(index)));
                let raw = matches.next().expect("missing raw index input");
                assert_eq!(
                    module.types[raw.ty].inner,
                    naga::TypeInner::Scalar(naga::Scalar::U32)
                );
                assert!(matches.next().is_none(), "duplicate index input");
            }
        }
    }

    #[test]
    fn varying_matrix_flattening_and_auto_flat_integer() {
        let mut vs = empty_stage(StageKind::Vertex);
        add_main(&mut vs, Vec::new(), true);
        let mut fs = empty_stage(StageKind::Fragment);
        add_main(&mut fs, Vec::new(), true);

        let mat3_vs = vs.types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Three,
            rows: VecSize::Three,
        });
        let i32_vs = vs.types.intern(Type::Scalar(ScalarTy::I32));
        let vec4_vs = vs.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });

        let mat3_fs = fs.types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Three,
            rows: VecSize::Three,
        });
        let i32_fs = fs.types.intern(Type::Scalar(ScalarTy::I32));

        let v_mat = HirBuilder::new(&mut vs).symbol(
            "tbn".to_owned(),
            mat3_vs,
            SymbolKind::StageOutput,
            Span::SYNTHETIC,
        );
        let v_id = HirBuilder::new(&mut vs).symbol(
            "mat_id".to_owned(),
            i32_vs,
            SymbolKind::StageOutput,
            Span::SYNTHETIC,
        );
        let v_dead = HirBuilder::new(&mut vs).symbol(
            "unused_out".to_owned(),
            vec4_vs,
            SymbolKind::StageOutput,
            Span::SYNTHETIC,
        );

        let f_mat = HirBuilder::new(&mut fs).symbol(
            "tbn".to_owned(),
            mat3_fs,
            SymbolKind::StageInput,
            Span::SYNTHETIC,
        );
        let f_id = HirBuilder::new(&mut fs).symbol(
            "mat_id".to_owned(),
            i32_fs,
            SymbolKind::StageInput,
            Span::SYNTHETIC,
        );

        // Reference both fragment inputs so they stay live.
        let r1 =
            HirBuilder::new(&mut fs).expr(HirExprKind::Symbol(f_mat), mat3_fs, Span::SYNTHETIC);
        let r2 = HirBuilder::new(&mut fs).expr(HirExprKind::Symbol(f_id), i32_fs, Span::SYNTHETIC);
        let s1 = HirBuilder::new(&mut fs).stmt(HirStmtKind::Expr(r1), Span::SYNTHETIC);
        let s2 = HirBuilder::new(&mut fs).stmt(HirStmtKind::Expr(r2), Span::SYNTHETIC);
        let fs_entry = fs.entry.unwrap();
        fs.functions.get_mut(fs_entry).body = vec![s1, s2];

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Vertex, vs), (StageKind::Fragment, fs)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let mut diags = DiagnosticBag::new(64);

        let entries = lower_stage_wrappers(
            &mut program,
            &mut reflection,
            &mut used,
            &mut BTreeMap::new(),
            &Environment::default(),
            &Limits::default(),
            &mut diags,
        );

        assert!(!diags.has_errors());
        // 3 columns for mat3 + 1 for int = 4 varying slots; unused_out is demoted!
        assert_eq!(reflection.varyings.len(), 4);
        assert_eq!(
            program.stages[&StageKind::Vertex]
                .symbols
                .symbols
                .get(v_dead)
                .kind,
            SymbolKind::GlobalPrivate
        );
        assert_eq!(
            program.stages[&StageKind::Vertex]
                .symbols
                .symbols
                .get(v_mat)
                .kind,
            SymbolKind::GlobalPrivate
        );
        assert_eq!(
            program.stages[&StageKind::Vertex]
                .symbols
                .symbols
                .get(v_id)
                .kind,
            SymbolKind::StageOutput
        );
        let id_refl = reflection
            .varyings
            .iter()
            .find(|v| v.name == "mat_id")
            .unwrap();
        assert_eq!(id_refl.interp, Interpolation::Flat);
        assert_eq!(id_refl.sampling, None);
        assert!(entries.contains_key(&StageKind::Vertex));
        assert!(entries.contains_key(&StageKind::Fragment));
    }

    #[test]
    fn interface_limit_exceeded_refuses_huge_array_varying() {
        let mut vs = empty_stage(StageKind::Vertex);
        add_main(&mut vs, Vec::new(), true);
        let mut fs = empty_stage(StageKind::Fragment);
        add_main(&mut fs, Vec::new(), true);

        let vec4_vs = vs.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let arr_vs = vs.types.intern(Type::Array {
            elem: vec4_vs,
            size: ArraySize::Constant(100_000),
            stride: None,
        });
        let vec4_fs = fs.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let arr_fs = fs.types.intern(Type::Array {
            elem: vec4_fs,
            size: ArraySize::Constant(100_000),
            stride: None,
        });

        HirBuilder::new(&mut vs).symbol(
            "huge".to_owned(),
            arr_vs,
            SymbolKind::StageOutput,
            Span::SYNTHETIC,
        );
        let f_sym = HirBuilder::new(&mut fs).symbol(
            "huge".to_owned(),
            arr_fs,
            SymbolKind::StageInput,
            Span::SYNTHETIC,
        );
        let e = HirBuilder::new(&mut fs).expr(HirExprKind::Symbol(f_sym), arr_fs, Span::SYNTHETIC);
        let s = HirBuilder::new(&mut fs).stmt(HirStmtKind::Expr(e), Span::SYNTHETIC);
        let fe = fs.entry.unwrap();
        fs.functions.get_mut(fe).body.push(s);

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Vertex, vs), (StageKind::Fragment, fs)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let mut diags = DiagnosticBag::new(64);
        lower_stage_wrappers(
            &mut program,
            &mut reflection,
            &mut used,
            &mut BTreeMap::new(),
            &Environment::default(),
            &Limits::default(),
            &mut diags,
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::InterfaceLimitExceeded)
        );
    }

    #[test]
    fn narrow_output_widening_alpha_test_and_post_process() {
        let mut vs = empty_stage(StageKind::Vertex);
        add_main(&mut vs, Vec::new(), true);
        let mut fs = empty_stage(StageKind::Fragment);
        add_main(&mut fs, Vec::new(), true);
        let f32_ty = fs.types.intern(Type::Scalar(ScalarTy::F32));
        let vec3_ty = fs.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Three,
        });
        let out0 = HirBuilder::new(&mut fs).symbol(
            "color".to_owned(),
            vec3_ty,
            SymbolKind::StageOutput,
            Span::SYNTHETIC,
        );
        fs.symbols.symbols.get_mut(out0).binding.location = Some(0);
        let out1 = HirBuilder::new(&mut fs).symbol(
            "mask".to_owned(),
            f32_ty,
            SymbolKind::StageOutput,
            Span::SYNTHETIC,
        );
        fs.symbols.symbols.get_mut(out1).binding.location = Some(1);

        let mut env = Environment::default();
        env.conventions.widen_narrow_frag_outputs = true;
        env.conventions.remap_clip_z_to_zero_one = true;
        env.conventions.flip_clip_y = true;
        env.fragment.far_depth = true;
        env.fragment.alpha_test = Some(AlphaTestSpec {
            op: CompareOp::Greater,
            reference: 0.1,
        });
        env.fragment
            .output_post_process
            .insert(0, OutputPostProcess::DecodeLinearLight);
        env.fragment
            .output_post_process
            .insert(1, OutputPostProcess::BitcastToInt { signed: false });

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Vertex, vs), (StageKind::Fragment, fs)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let mut diags = DiagnosticBag::new(64);

        let entries = lower_stage_wrappers(
            &mut program,
            &mut reflection,
            &mut used,
            &mut BTreeMap::new(),
            &env,
            &Limits::default(),
            &mut diags,
        );

        assert!(!diags.has_errors());
        let fs_iface = &entries[&StageKind::Fragment];
        assert!(
            fs_iface
                .outputs
                .iter()
                .any(|o| o.binding == EntryBinding::BuiltIn(BuiltinVar::FragDepth))
        );
        assert_eq!(reflection.outputs.len(), 2);
        let refl_out0 = reflection.outputs.iter().find(|o| o.location == 0).unwrap();
        assert_eq!(
            *reflection.types.get(refl_out0.emitted_ty),
            Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four
            }
        );
        let refl_out1 = reflection.outputs.iter().find(|o| o.location == 1).unwrap();
        assert_eq!(
            *reflection.types.get(refl_out1.emitted_ty),
            Type::Vector {
                scalar: ScalarTy::U32,
                size: VecSize::Four
            }
        );
    }

    #[test]
    fn dual_alpha_test_and_compute_interface() {
        let mut vs = empty_stage(StageKind::Vertex);
        add_main(&mut vs, Vec::new(), true);
        let mut fs = empty_stage(StageKind::Fragment);
        add_main(&mut fs, Vec::new(), true);
        let vec4_ty = fs.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let out0 = HirBuilder::new(&mut fs).symbol(
            "col".to_owned(),
            vec4_ty,
            SymbolKind::StageOutput,
            Span::SYNTHETIC,
        );
        fs.symbols.symbols.get_mut(out0).binding.location = Some(0);

        let mut env = Environment::default();
        env.fragment.dual_alpha_test = Some(DualAlphaTestSpec {
            is_primary_expr: String::new(),
            primary_test: None,
            secondary_test: Some(AlphaTestSpec {
                op: CompareOp::Greater,
                reference: 0.5,
            }),
        });

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Vertex, vs), (StageKind::Fragment, fs)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let mut diags = DiagnosticBag::new(64);
        let entries = lower_stage_wrappers(
            &mut program,
            &mut reflection,
            &mut used,
            &mut BTreeMap::new(),
            &env,
            &Limits::default(),
            &mut diags,
        );
        assert!(!diags.has_errors());
        assert!(reflection.varyings.iter().any(|v| v.name == "__cutout"));
        assert!(
            entries[&StageKind::Vertex]
                .outputs
                .iter()
                .any(|o| o.name == "__cutout")
        );
        assert!(
            entries[&StageKind::Fragment]
                .inputs
                .iter()
                .any(|i| i.name == "__cutout")
        );

        let mut cs = empty_stage(StageKind::Compute);
        add_main(&mut cs, Vec::new(), true);
        cs.compute_layout = Some(ComputeLayout {
            local_size: [8, 8, 1],
        });
        let uvec3_ty = cs.types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Three,
        });
        let gid = HirBuilder::new(&mut cs).symbol(
            "gl_GlobalInvocationID".to_owned(),
            uvec3_ty,
            SymbolKind::Builtin(BuiltinVar::GlobalInvocationId),
            Span::SYNTHETIC,
        );
        let e = HirBuilder::new(&mut cs).expr(HirExprKind::Symbol(gid), uvec3_ty, Span::SYNTHETIC);
        let s = HirBuilder::new(&mut cs).stmt(HirStmtKind::Expr(e), Span::SYNTHETIC);
        let ce = cs.entry.unwrap();
        cs.functions.get_mut(ce).body.push(s);
        let mut cprog = TypedProgram {
            stages: BTreeMap::from([(StageKind::Compute, cs)]),
            diagnostics: Vec::new(),
        };
        let mut cref = ProgramReflection::default();
        let mut cused = UsedResources::default();
        let mut cdiags = DiagnosticBag::new(64);
        let centries = lower_stage_wrappers(
            &mut cprog,
            &mut cref,
            &mut cused,
            &mut BTreeMap::new(),
            &Environment::default(),
            &Limits::default(),
            &mut cdiags,
        );
        assert_eq!(centries[&StageKind::Compute].workgroup_size, [8, 8, 1]);
        assert_eq!(centries[&StageKind::Compute].inputs.len(), 1);
    }

    #[test]
    fn disjoint_component_fragment_outputs_merge_into_one_slot() {
        let mut vs = empty_stage(StageKind::Vertex);
        add_main(&mut vs, Vec::new(), true);
        let mut fs = empty_stage(StageKind::Fragment);
        add_main(&mut fs, Vec::new(), true);
        let f32_ty = fs.types.intern(Type::Scalar(ScalarTy::F32));
        let vec3_ty = fs.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Three,
        });
        let r = HirBuilder::new(&mut fs).symbol(
            "r".to_owned(),
            f32_ty,
            SymbolKind::StageOutput,
            Span::SYNTHETIC,
        );
        fs.symbols.symbols.get_mut(r).binding.location = Some(3);
        fs.symbols.symbols.get_mut(r).binding.component = Some(0);
        let gba = HirBuilder::new(&mut fs).symbol(
            "gba".to_owned(),
            vec3_ty,
            SymbolKind::StageOutput,
            Span::SYNTHETIC,
        );
        fs.symbols.symbols.get_mut(gba).binding.location = Some(3);
        fs.symbols.symbols.get_mut(gba).binding.component = Some(1);

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Vertex, vs), (StageKind::Fragment, fs)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let mut diags = DiagnosticBag::new(64);
        let entries = lower_stage_wrappers(
            &mut program,
            &mut reflection,
            &mut used,
            &mut BTreeMap::new(),
            &Environment::default(),
            &Limits::default(),
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_eq!(entries[&StageKind::Fragment].outputs.len(), 1);
        assert_eq!(reflection.outputs.len(), 1);
        assert_eq!(reflection.outputs[0].location, 3);
        assert_eq!(
            *reflection.types.get(reflection.outputs[0].emitted_ty),
            Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four
            }
        );
    }

    #[test]
    fn u32_max_locations_respect_limit_and_overflow() {
        let high_limits = Limits {
            interface: crate::limits::InterfaceLimits {
                inter_stage_variables: u32::MAX,
                vertex_attributes: u32::MAX,
                fragment_outputs: u32::MAX,
            },
            ..Limits::default()
        };

        // 1-slot fragment output at u32::MAX succeeds when limit is u32::MAX.
        {
            let mut fs = empty_stage(StageKind::Fragment);
            add_main(&mut fs, Vec::new(), true);
            let vec4_ty = fs.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four,
            });
            let arr1_ty = fs.types.intern(Type::Array {
                elem: vec4_ty,
                size: ArraySize::Constant(1),
                stride: None,
            });
            let out_sym = HirBuilder::new(&mut fs).symbol(
                "c".to_owned(),
                arr1_ty,
                SymbolKind::StageOutput,
                Span::SYNTHETIC,
            );
            fs.symbols.symbols.get_mut(out_sym).binding.location = Some(u32::MAX);
            let mut program = TypedProgram {
                stages: BTreeMap::from([(StageKind::Fragment, fs)]),
                diagnostics: Vec::new(),
            };
            let mut reflection = ProgramReflection::default();
            let mut used = UsedResources::default();
            let mut diags = DiagnosticBag::new(64);
            lower_stage_wrappers(
                &mut program,
                &mut reflection,
                &mut used,
                &mut BTreeMap::new(),
                &Environment::default(),
                &high_limits,
                &mut diags,
            );
            assert!(!diags.has_errors(), "{:?}", diags.as_slice());
            let locs: Vec<u32> = reflection.outputs.iter().map(|o| o.location).collect();
            assert_eq!(locs, [u32::MAX]);
        }

        // 2-slot fragment output at u32::MAX - 1 succeeds; at u32::MAX overflows.
        for (base, expect_overflow) in [(u32::MAX - 1, false), (u32::MAX, true)] {
            let mut fs = empty_stage(StageKind::Fragment);
            add_main(&mut fs, Vec::new(), true);
            let vec4_ty = fs.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four,
            });
            let arr2_ty = fs.types.intern(Type::Array {
                elem: vec4_ty,
                size: ArraySize::Constant(2),
                stride: None,
            });
            let out_sym = HirBuilder::new(&mut fs).symbol(
                "c".to_owned(),
                arr2_ty,
                SymbolKind::StageOutput,
                Span::SYNTHETIC,
            );
            fs.symbols.symbols.get_mut(out_sym).binding.location = Some(base);
            let mut program = TypedProgram {
                stages: BTreeMap::from([(StageKind::Fragment, fs)]),
                diagnostics: Vec::new(),
            };
            let mut reflection = ProgramReflection::default();
            let mut used = UsedResources::default();
            let mut diags = DiagnosticBag::new(64);
            lower_stage_wrappers(
                &mut program,
                &mut reflection,
                &mut used,
                &mut BTreeMap::new(),
                &Environment::default(),
                &high_limits,
                &mut diags,
            );
            if expect_overflow {
                assert!(
                    diags
                        .as_slice()
                        .iter()
                        .any(|d| d.code == DiagCode::LocationOverflow),
                    "{:?}",
                    diags.as_slice()
                );
            } else {
                assert!(!diags.has_errors(), "{:?}", diags.as_slice());
                let locs: Vec<u32> = reflection.outputs.iter().map(|o| o.location).collect();
                assert_eq!(locs, [u32::MAX - 1, u32::MAX]);
            }
        }

        // 2-slot vertex output struct at u32::MAX - 1 succeeds; at u32::MAX overflows.
        for (base, expect_overflow) in [(u32::MAX - 1, false), (u32::MAX, true)] {
            let mut vs = empty_stage(StageKind::Vertex);
            add_main(&mut vs, Vec::new(), true);
            let vec4_ty = vs.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four,
            });
            let st_ty = vs.types.intern(Type::Struct(StructDef {
                name: Some("S".to_owned()),
                fields: vec![
                    StructFieldTy {
                        name: "a".to_owned(),
                        ty: vec4_ty,
                        offset: None,
                        matrix_stride: None,
                        row_major: false,
                        interp: None,
                        sampling: None,
                        location: None,
                        component: None,
                        is_atomic: false,
                    },
                    StructFieldTy {
                        name: "b".to_owned(),
                        ty: vec4_ty,
                        offset: None,
                        matrix_stride: None,
                        row_major: false,
                        interp: None,
                        sampling: None,
                        location: None,
                        component: None,
                        is_atomic: false,
                    },
                ],
                layout: None,
                size: 32,
                align: 16,
                is_interface_block: false,
            }));
            let out_sym = HirBuilder::new(&mut vs).symbol(
                "s".to_owned(),
                st_ty,
                SymbolKind::StageOutput,
                Span::SYNTHETIC,
            );
            vs.symbols.symbols.get_mut(out_sym).binding.location = Some(base);
            let mut program = TypedProgram {
                stages: BTreeMap::from([(StageKind::Vertex, vs)]),
                diagnostics: Vec::new(),
            };
            let mut reflection = ProgramReflection::default();
            let mut used = UsedResources::default();
            let mut diags = DiagnosticBag::new(64);
            lower_stage_wrappers(
                &mut program,
                &mut reflection,
                &mut used,
                &mut BTreeMap::new(),
                &Environment::default(),
                &high_limits,
                &mut diags,
            );
            if expect_overflow {
                assert!(
                    diags
                        .as_slice()
                        .iter()
                        .any(|d| d.code == DiagCode::LocationOverflow),
                    "{:?}",
                    diags.as_slice()
                );
            } else {
                assert!(!diags.has_errors(), "{:?}", diags.as_slice());
                let locs: Vec<u32> = reflection.varyings.iter().map(|v| v.location).collect();
                assert_eq!(locs, [u32::MAX - 1, u32::MAX]);
            }
        }

        // Finite limit still rejects location == limit.
        {
            let mut fs = empty_stage(StageKind::Fragment);
            add_main(&mut fs, Vec::new(), true);
            let vec4_ty = fs.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four,
            });
            let out_sym = HirBuilder::new(&mut fs).symbol(
                "c".to_owned(),
                vec4_ty,
                SymbolKind::StageOutput,
                Span::SYNTHETIC,
            );
            fs.symbols.symbols.get_mut(out_sym).binding.location = Some(8);
            let mut program = TypedProgram {
                stages: BTreeMap::from([(StageKind::Fragment, fs)]),
                diagnostics: Vec::new(),
            };
            let mut reflection = ProgramReflection::default();
            let mut used = UsedResources::default();
            let mut diags = DiagnosticBag::new(64);
            lower_stage_wrappers(
                &mut program,
                &mut reflection,
                &mut used,
                &mut BTreeMap::new(),
                &Environment::default(),
                &Limits::default(),
                &mut diags,
            );
            assert!(
                diags
                    .as_slice()
                    .iter()
                    .any(|d| d.code == DiagCode::InterfaceLimitExceeded),
                "{:?}",
                diags.as_slice()
            );
        }
    }

    #[test]
    fn row_major_arrays_nested_structs_partial_writes_and_out_params_validate() {
        let src = "\
#version 450
struct Inner {
    mat2x3 m;
    mat4 arr[2];
};
layout(std430, row_major, binding = 0) buffer Buf {
    mat4 mats[2];
    Inner inner;
    float tag;
} buf;
void tweak_mat(inout mat4 m) {
    m[1] = vec4(1.0, 2.0, 3.0, 4.0);
}
void tweak_col(inout vec3 c) {
    c.z = 9.0;
}
void tweak_elem(inout float x) {
    x += 2.0;
}
layout(local_size_x = 1) in;
void main() {
    uint i = gl_LocalInvocationIndex;
    mat4 a = buf.mats[i];
    vec4 v = a * vec4(1.0);
    buf.mats[0] = a;
    buf.mats[0] += a;
    buf.mats[0][1] = v;
    buf.mats[0][1] += v;
    buf.mats[0][1].xz = vec2(3.0, 4.0);
    buf.mats[0][1][2] = 5.0;
    buf.mats[0][1][2] += 1.0;
    ++buf.mats[0][1][2];
    Inner copy_in = buf.inner;
    buf.inner = copy_in;
    vec3 c0 = buf.inner.m[0];
    buf.inner.m[1] = c0;
    tweak_mat(buf.mats[0]);
    tweak_col(buf.inner.m[0]);
    tweak_elem(buf.mats[0][0][0]);
    buf.tag = buf.inner.m[0][1];
}
";
        let stages = [crate::env::StageSource {
            stage: StageKind::Compute,
            file: "rm.comp",
            dir: "",
            source: src,
        }];
        let (_, wgsl) = compile_and_validate_stages(
            &stages,
            &Environment::default(),
            &Limits::default(),
            BackendCheckOpts::with_capabilities(naga::valid::Capabilities::empty()),
        );
        let code = wgsl[&StageKind::Compute]
            .wgsl
            .as_deref()
            .expect("expected WGSL output");
        assert!(code.contains("transpose"), "expected transpose in:\n{code}");
        assert!(
            code.contains("_bm_get_col_"),
            "expected column read helper in:\n{code}"
        );
        assert!(
            code.contains("_bm_get_elem_"),
            "expected element read helper in:\n{code}"
        );
        assert!(
            code.contains("buf.mats[0][0][") && code.contains("buf.mats[0][2]["),
            "expected direct transposed element stores in:\n{code}"
        );
    }

    #[test]
    fn matrix_aggregate_copy_evaluates_the_index_once_inside_its_branch() {
        let stages = [crate::env::StageSource {
            stage: StageKind::Compute,
            file: "matrix_copy.comp",
            dir: "",
            source: r#"#version 450
layout(local_size_x = 1) in;
struct Item { mat2x3 m; };
layout(std430, row_major, binding = 0) buffer Data {
    Item items[2];
    uint counter;
    uint enabled;
    float before;
    float after;
} data;

uint pick_copy_index() {
    return data.counter++;
}

void main() {
    data.before = 1.0;
    Item item = data.enabled != 0u ? data.items[pick_copy_index()] : Item(mat2x3(0.0));
    data.after = item.m[1][2];
}
"#,
        }];
        let (_, outputs) = compile_and_validate_stages(
            &stages,
            &Environment::default(),
            &Limits::default(),
            BackendCheckOpts::default(),
        );
        let wgsl = outputs[&StageKind::Compute].wgsl.as_deref().unwrap();
        let call = wgsl.rfind("pick_copy_index(").expect("expected index call");
        let before = wgsl
            .find("data.before =")
            .expect("expected preceding write");
        let after = wgsl.find("data.after =").expect("expected following write");
        let branch = wgsl[before..]
            .find("if ")
            .expect("expected conditional copy")
            + before;
        let alternative = wgsl[branch..]
            .find("} else {")
            .expect("expected alternate arm")
            + branch;
        assert_eq!(wgsl.matches("pick_copy_index(").count(), 2, "{wgsl}");
        assert!(
            before < branch && branch < call && call < alternative && alternative < after,
            "{wgsl}"
        );
    }

    #[test]
    fn std140_all_matrix_shapes_widening_mixed_order_padding_and_access_forms_validate() {
        // Covers all 9 f32 matrix shapes in std140/shared/packed/std430, both column_major and
        // row_major (including mixed overrides in one block so helper keys/names never collide),
        // standalone, fixed/runtime arrays, nested structs, reads, whole/compound/col/elem/swizzle
        // writes, inc/dec, and user function in/out/inout arguments across all 5 Naga backends.
        let src = r#"#version 450
layout(local_size_x = 1) in;

struct NestedStd140 {
    float head;
    mat2 m2;
    mat3x2 m32;
    mat4x2 m42;
    mat2x3 m23;
    mat2x4 m24;
    float tail;
};

layout(std140, column_major, binding = 0) uniform UboAll {
    float lead;
    mat2 m2;
    mat2x3 m23;
    mat2x4 m24;
    mat3x2 m32;
    mat3 m3;
    mat3x4 m34;
    mat4x2 m42;
    mat4x3 m43;
    mat4 m4;
    mat2 m2_arr[2];
    mat3x2 m32_arr[2];
    mat4x2 m42_arr[2];
    layout(row_major) mat2 rm2;
    layout(column_major) mat2 cm2;
    NestedStd140 nested;
    layout(row_major) NestedStd140 rm_nested;
    float end_tag;
} u;

layout(shared, binding = 1) uniform UboShared {
    mat2 sh_m2;
    mat3x2 sh_m32;
    mat4x2 sh_m42;
    float sh_tail;
} us;

layout(packed, binding = 2) uniform UboPacked {
    mat2 pk_m2;
    mat3x2 pk_m32;
    mat4x2 pk_m42;
    float pk_tail;
} up;

layout(std140, column_major, binding = 3) buffer SsboStd140 {
    mat2 m2;
    mat3x2 m32;
    mat4x2 m42;
    layout(row_major) mat2 rm2;
    layout(column_major) mat2 cm2;
    mat2 arr[2];
    NestedStd140 nested;
    layout(row_major) NestedStd140 rm_nested;
    float out_tag;
    mat2 dyn[];
} s;

layout(std430, column_major, binding = 4) buffer SsboStd430 {
    mat2 s430_m2;
    layout(row_major) mat2 s430_rm2;
    float out_s430;
} s430;

float consume_mats(mat2 a, mat3x2 b, mat4x2 c) {
    return a[1][0] + b[2][1] + c[3][1];
}
void write_out_mat2(out mat2 m) { m = mat2(1.0, 2.0, 3.0, 4.0); }
void bump_inout_mat3x2(inout mat3x2 m) { m[2] += vec2(5.0, 6.0); }
void bump_inout_col(inout vec2 c) { c = c.yx + vec2(1.0, 2.0); }
void bump_inout_elem(inout float x) { x *= 2.0; }
void tweak_nested(inout NestedStd140 n) { n.m2[0][1] += 3.0; n.m23[1][2] -= 1.0; }

void main() {
    uint idx = gl_LocalInvocationIndex;
    float acc = consume_mats(u.m2, u.m32, u.m42);
    acc += u.m23[1][2] + u.m24[1][3] + u.m3[2][2] + u.m34[2][3] + u.m43[3][2] + u.m4[3][3];
    acc += u.m2_arr[idx][1][0] + u.m32_arr[1][2][1] + u.m42_arr[0][3][0];
    acc += u.rm2[0][1] + u.cm2[0][1] + u.nested.m2[1][1] + u.rm_nested.m2[1][0];
    acc += u.rm_nested.m23[1][2] + u.rm_nested.m24[1][3] + u.end_tag;
    acc += us.sh_m2[1][0] + us.sh_m32[2][1] + us.sh_m42[3][1] + us.sh_tail;
    acc += up.pk_m2[1][0] + up.pk_m32[2][1] + up.pk_m42[3][1] + up.pk_tail;

    // Whole-matrix, compound, column, component, swizzle, inc/dec writes on widened std140 SSBOs.
    s.m2 = u.m2;
    s.m32 = u.m32;
    s.m42 = u.m42;
    s.rm2 = u.rm2;
    s.cm2 = u.cm2;
    s.m2 += mat2(1.0, 2.0, 3.0, 4.0);
    s.rm2 *= 2.0;
    s.m32[1] = vec2(7.0, 8.0);
    s.m32[idx] += vec2(1.0, 2.0);
    s.m32[0] *= 3.0;
    ++s.m42[idx];
    s.m42[2][1] = 9.0;
    s.m42[2][1] += 1.0;
    s.m42[2][1]++;
    s.m2[0].yx = vec2(11.0, 12.0);
    s.m2[0].yx += vec2(1.0, 1.0);
    ++s.m2[0].yx;
    s.arr = u.m2_arr;
    s.nested = u.nested;
    s.rm_nested = u.rm_nested;
    s.dyn[idx] = u.m2;

    // Passing widened matrices / columns / elements / nested structs to out/inout functions.
    write_out_mat2(s.m2);
    bump_inout_mat3x2(s.m32);
    bump_inout_col(s.m42[1]);
    bump_inout_elem(s.rm2[1][0]);
    tweak_nested(s.nested);
    tweak_nested(s.rm_nested);

    // std430 col-major mat2 stays mat2x2 (no widening); row-major mat2 transposes without widening.
    s430.s430_m2 = u.m2;
    s430.s430_rm2 = u.rm2;
    s430.out_s430 = s430.s430_m2[0][1] + s430.s430_rm2[0][1];
    s.out_tag = acc + s.rm2[0][1] + s.cm2[0][1];
}
"#;
        let stages = [crate::env::StageSource {
            stage: StageKind::Compute,
            file: "std140_all_mats.comp",
            dir: "",
            source: src,
        }];
        let (_, wgsl_map) = compile_and_validate_stages(
            &stages,
            &Environment::default(),
            &Limits::default(),
            BackendCheckOpts::with_capabilities(naga::valid::Capabilities::empty()),
        );
        let wgsl = wgsl_map[&StageKind::Compute]
            .wgsl
            .as_deref()
            .expect("expected WGSL output");
        // Widened column-major matrices in std140/shared/packed become mat2x4/mat3x4/mat4x4.
        assert!(
            wgsl.contains("mat2x4<f32>")
                && wgsl.contains("mat3x4<f32>")
                && wgsl.contains("mat4x4<f32>"),
            "expected widened mat2x4/mat3x4/mat4x4 in WGSL:\n{wgsl}"
        );
        // std430 keeps natural 8-byte mat2x2<f32>.
        assert!(
            wgsl.contains("s430_m2_: mat2x2<f32>") && wgsl.contains("s430_rm2_: mat2x2<f32>"),
            "expected std430 mat2 to stay mat2x2<f32> in WGSL:\n{wgsl}"
        );
        // Mixed row_major (`_1_`) and column_major (`_0_`) mat2 read helpers must stay distinct.
        assert!(
            wgsl.contains("_0_") && wgsl.contains("_1_"),
            "expected distinct col-major (_0_) and row-major (_1_) helpers in WGSL:\n{wgsl}"
        );
        // Widened whole-matrix writes must target only active scalar lanes [0]/[1] (never clobbering
        // padding lanes [2]/[3] of s.m2 or s.rm2).
        assert!(
            wgsl.contains("s.m2_[0][0] =")
                && wgsl.contains("s.m2_[0][1] =")
                && !wgsl.contains("s.m2_[0][2] =")
                && !wgsl.contains("s.m2_[0][3] =")
                && !wgsl.contains("s.rm2_[0][2] =")
                && !wgsl.contains("s.rm2_[0][3] ="),
            "widened std140 writes must only touch active lanes [0]/[1], never padding [2]/[3]:\n{wgsl}"
        );

        // Verify exact Naga struct offsets for UboAll (m2@16 size 32, m23@48 size 32, ...).
        let input = crate::env::ProgramInput {
            stages: &stages,
            env: &Environment::default(),
            includes: &crate::pp::NoIncludes,
            limits: &Limits::default(),
            allow_extra_resource: None,
        };
        let compiled = crate::compile_program(&input).expect("compile failed");
        let module = &compiled.stages[&StageKind::Compute].module;
        let ubo_members = module
            .types
            .iter()
            .find_map(|(_, ty)| match &ty.inner {
                naga::TypeInner::Struct { members, .. }
                    if members.iter().any(|m| m.name.as_deref() == Some("end_tag")) =>
                {
                    Some(members)
                }
                _ => None,
            })
            .expect("UboAll struct missing");
        let by_name: BTreeMap<&str, (u32, &naga::TypeInner)> = ubo_members
            .iter()
            .filter_map(|m| Some((m.name.as_deref()?, (m.offset, &module.types[m.ty].inner))))
            .collect();
        assert_eq!(by_name["lead"].0, 0);
        assert_eq!(by_name["m2"].0, 16);
        assert_eq!(
            *by_name["m2"].1,
            naga::TypeInner::Matrix {
                columns: naga::VectorSize::Bi,
                rows: naga::VectorSize::Quad,
                scalar: naga::Scalar::F32,
            }
        );
        assert_eq!(by_name["m23"].0, 48);
        assert_eq!(by_name["m32"].0, 112);
        assert_eq!(
            *by_name["m32"].1,
            naga::TypeInner::Matrix {
                columns: naga::VectorSize::Tri,
                rows: naga::VectorSize::Quad,
                scalar: naga::Scalar::F32,
            }
        );
        assert_eq!(by_name["m42"].0, 256);
        assert_eq!(
            *by_name["m42"].1,
            naga::TypeInner::Matrix {
                columns: naga::VectorSize::Quad,
                rows: naga::VectorSize::Quad,
                scalar: naga::Scalar::F32,
            }
        );
        // Verify shared & packed UBOs also widened mat2/mat3x2/mat4x2.
        for tail_name in ["sh_tail", "pk_tail"] {
            let members = module
                .types
                .iter()
                .find_map(|(_, ty)| match &ty.inner {
                    naga::TypeInner::Struct { members, .. }
                        if members.iter().any(|m| m.name.as_deref() == Some(tail_name)) =>
                    {
                        Some(members)
                    }
                    _ => None,
                })
                .expect("shared/packed struct missing");
            // mat2(32) + mat3x2(48) + mat4x2(64) = 144
            assert_eq!(members[3].offset, 144, "{tail_name} offset");
        }
    }

    #[test]
    fn compat_texture_matrix_inverse_and_transpose_slots_use_light_mat() {
        let mut env = Environment::default();
        env.vertex.compat_matrices = CompatMatrixMode::Gbuffers;
        env.vertex.inputs.push(crate::env::VertexInputSpec {
            name: "in_pos".to_owned(),
            location: 0,
            ty: ValueTy::Vec(ScalarTy::F32, VecSize::Four),
        });
        env.vertex.setup_statements = "gl_Vertex = in_pos;".to_owned();
        let src = "\
#version 330 compatibility
void main() {
    gl_Position = gl_TextureMatrixInverse[1] * gl_TextureMatrixTranspose[1] * gl_TextureMatrixInverseTranspose[2] * gl_Vertex;
}
";
        let (_, wgsl) = compile_and_validate_stages(
            &[crate::env::StageSource {
                stage: StageKind::Vertex,
                file: "texmat.vert",
                dir: "",
                source: src,
            }],
            &env,
            &Limits::default(),
            BackendCheckOpts::with_capabilities(naga::valid::Capabilities::empty()),
        );
        let code = wgsl[&StageKind::Vertex]
            .wgsl
            .as_deref()
            .expect("expected WGSL output");
        assert!(
            code.contains("256f") && code.contains("-8f"),
            "expected light_mat inverse constants in:\n{code}"
        );
    }

    #[test]
    fn vertex_distances_use_exact_extents_with_capability_and_target_checks() {
        let mut env = Environment::default();
        let limits = Limits::default();
        let source = "#version 460 core
void main() {
    gl_Position = vec4(0.0);
    gl_ClipDistance[1] = 1.0;
    gl_CullDistance[2] = 2.0;
}";
        let err = try_compile_stage(StageKind::Vertex, "dist.vert", source, &env, &limits)
            .expect_err("clip and cull distances require target support");
        for (name, line) in [("gl_ClipDistance", 4), ("gl_CullDistance", 5)] {
            assert!(
                err.diagnostics.iter().any(|d| {
                    d.code == DiagCode::UnsupportedFeature
                        && d.message.contains(name)
                        && d.file == "dist.vert"
                        && d.line == line
                        && d.span.is_some_and(|span| !span.is_synthetic())
                }),
                "{:?}",
                err.diagnostics
            );
        }

        env.capabilities =
            naga::valid::Capabilities::CLIP_DISTANCES | naga::valid::Capabilities::CULL_DISTANCE;
        let compiled = compile_stage(StageKind::Vertex, "dist.vert", source, &env, &limits);
        let module = &compiled.stages[&StageKind::Vertex].module;
        let result = module.entry_points[0].function.result.as_ref().unwrap();
        let naga::TypeInner::Struct { members, .. } = &module.types[result.ty].inner else {
            panic!("expected position and both distance outputs");
        };
        for (builtin, length) in [
            (naga::BuiltIn::ClipDistances, 2),
            (naga::BuiltIn::CullDistance, 3),
        ] {
            let member = members
                .iter()
                .find(|member| member.binding == Some(naga::Binding::BuiltIn(builtin)))
                .expect("missing distance output");
            assert!(matches!(
                module.types[member.ty].inner,
                naga::TypeInner::Array { size: naga::ArraySize::Constant(n), .. } if n.get() == length
            ));
        }

        env.glsl_limits.max_clip_distances = 9;
        env.glsl_limits.max_combined_clip_and_cull_distances = 9;
        let large = "#version 460 core
void main() { gl_Position = vec4(0.0); gl_ClipDistance[8] = 1.0; }";
        let err = try_compile_stage(StageKind::Vertex, "dist.vert", large, &env, &limits)
            .expect_err("target supports at most eight distances");
        assert!(
            err.diagnostics.iter().any(|d| {
                d.code == DiagCode::UnsupportedFeature
                    && d.message
                        == "gl_ClipDistance has 9 elements, but this target supports at most 8"
                    && d.line == 2
            }),
            "{:?}",
            err.diagnostics
        );
    }

    #[test]
    fn sample_mask_one_word_is_bound_and_live_multiword_masks_fail() {
        let mut env = Environment::default();
        let limits = Limits::default();
        let one_word = "#version 460 core
void main() { gl_SampleMask[0] = gl_SampleMaskIn[0]; }";
        let compiled = compile_stage(StageKind::Fragment, "mask.frag", one_word, &env, &limits);
        let module = &compiled.stages[&StageKind::Fragment].module;
        let entry = &module.entry_points[0].function;
        let binding = Some(naga::Binding::BuiltIn(naga::BuiltIn::SampleMask));
        assert!(entry.arguments.iter().any(|arg| arg.binding == binding));
        let result = entry.result.as_ref().unwrap();
        let naga::TypeInner::Struct { members, .. } = &module.types[result.ty].inner else {
            panic!("expected an output struct with the sample mask");
        };
        assert_eq!(members[0].binding, binding);

        env.glsl_limits.max_samples = 64;
        let two_words = "#version 460 core
void main() {
    gl_SampleMask[1] = gl_SampleMaskIn[1];
}";
        let err = try_compile_stage(StageKind::Fragment, "mask.frag", two_words, &env, &limits)
            .expect_err("both live masks have two words");
        for name in ["gl_SampleMaskIn", "gl_SampleMask"] {
            assert!(err.diagnostics.iter().any(|d| {
                d.code == DiagCode::UnsupportedFeature
                    && d.message == format!("{name} requires a 2-word sample mask, but the target supports one word")
                    && d.file == "mask.frag"
                    && d.line == 3
                    && d.span.is_some_and(|span| !span.is_synthetic())
            }), "{:?}", err.diagnostics);
        }
    }

    #[test]
    fn unsupported_fragment_inputs_report_first_live_use() {
        let env = Environment::default();
        let limits = Limits::default();
        for (name, expr, message) in [
            (
                "gl_Layer",
                "float(gl_Layer)",
                "requires rasterizer layer/viewport input",
            ),
            (
                "gl_ViewportIndex",
                "float(gl_ViewportIndex)",
                "requires rasterizer layer/viewport input",
            ),
            (
                "gl_HelperInvocation",
                "gl_HelperInvocation ? 1.0 : 0.0",
                "is not supported by the target backend",
            ),
            (
                "gl_SamplePosition",
                "gl_SamplePosition.x",
                "is not supported by the target backend",
            ),
            (
                "gl_ClipDistance",
                "gl_ClipDistance[0]",
                "is unsupported on this target",
            ),
            (
                "gl_CullDistance",
                "gl_CullDistance[0]",
                "is unsupported on this target",
            ),
        ] {
            let source = format!(
                "#version 460 core
layout(location=0) out vec4 color;
float dead() {{ return {expr}; }}
void main() {{ color = vec4({expr}); }}"
            );
            let err = try_compile_stage(StageKind::Fragment, "input.frag", &source, &env, &limits)
                .expect_err(name);
            assert!(
                err.diagnostics.iter().any(|d| {
                    d.code == DiagCode::UnsupportedFeature
                        && d.message.contains(name)
                        && d.message.contains(message)
                        && d.file == "input.frag"
                        && d.line == 4
                        && d.span.is_some_and(|span| !span.is_synthetic())
                }),
                "{name}: {:?}",
                err.diagnostics
            );
        }
    }

    #[test]
    fn authored_clip_vertex_is_rejected_before_backend_emission() {
        let source = "#version 460 compatibility
void main() {
    gl_Position = vec4(0.0);
    gl_ClipVertex = gl_Position;
}";
        let err = try_compile_stage(
            StageKind::Vertex,
            "clip.vert",
            source,
            &Environment::default(),
            &Limits::default(),
        )
        .expect_err("legacy fixed-function clipping is unavailable");
        assert!(err.diagnostics.iter().any(|d| {
            d.code == DiagCode::UnsupportedFeature
                && d.message == "gl_ClipVertex requires legacy fixed-function clipping, which the target cannot represent"
                && d.file == "clip.vert"
                && d.line == 4
        }), "{:?}", err.diagnostics);
    }

    #[test]
    fn compat_face_colors_use_shared_real_front_facing_input() {
        let vertex = "#version 460 compatibility
out gl_PerVertex {
    vec4 gl_Position;
    vec4 gl_FrontColor;
    vec4 gl_BackColor;
    vec4 gl_FrontSecondaryColor;
    vec4 gl_BackSecondaryColor;
};
void main() {
    gl_Position = vec4(0.0);
    gl_FrontColor = vec4(1.0);
    gl_BackColor = vec4(2.0);
    gl_FrontSecondaryColor = vec4(3.0);
    gl_BackSecondaryColor = vec4(4.0);
}";
        let fragment = "#version 460 compatibility
in gl_PerFragment { vec4 gl_SecondaryColor; vec4 gl_Color; };
layout(location=0) out vec4 color;
void main() { color = gl_Color + gl_SecondaryColor; }";
        let stages = [
            crate::env::StageSource {
                stage: StageKind::Vertex,
                file: "color.vert",
                dir: "",
                source: vertex,
            },
            crate::env::StageSource {
                stage: StageKind::Fragment,
                file: "color.frag",
                dir: "",
                source: fragment,
            },
        ];
        let env = Environment::default();
        let mut limits = Limits::default();
        let compiled = crate::test_util::compile_stages(&stages, &env, &limits);
        let module = &compiled.stages[&StageKind::Fragment].module;
        let entry = &module.entry_points[0].function;
        let names = entry
            .arguments
            .iter()
            .filter_map(|arg| arg.name.as_deref())
            .collect::<BTreeSet<_>>();
        for name in [
            "__compat_color",
            "__compat_back_color",
            "__compat_secondary_color",
            "__compat_back_secondary_color",
        ] {
            assert!(names.contains(name), "{names:?}");
        }
        assert_eq!(
            entry
                .arguments
                .iter()
                .filter(|arg| {
                    arg.binding == Some(naga::Binding::BuiltIn(naga::BuiltIn::FrontFacing))
                })
                .count(),
            1
        );
        let wrapper = naga_glsl_wrapper(module);
        let selected_colors = wrapper
            .expressions
            .iter()
            .filter_map(|(_, expr)| {
                let naga::Expression::Select {
                    condition,
                    accept,
                    reject,
                } = *expr
                else {
                    return None;
                };
                let read_global = |id| {
                    let naga::Expression::Load { pointer } = wrapper.expressions[id] else {
                        return None;
                    };
                    let naga::Expression::GlobalVariable(global) = wrapper.expressions[pointer]
                    else {
                        return None;
                    };
                    module.global_variables[global].name.as_deref()
                };
                Some((
                    read_global(condition)?,
                    read_global(accept)?,
                    read_global(reject)?,
                ))
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(
            selected_colors,
            BTreeSet::from([
                ("gl_FrontFacing", "__compat_color", "__compat_back_color"),
                (
                    "gl_FrontFacing",
                    "__compat_secondary_color",
                    "__compat_back_secondary_color"
                ),
            ])
        );

        let front_only = vertex
            .replace("gl_BackColor = vec4(2.0);", "")
            .replace("gl_BackSecondaryColor = vec4(4.0);", "");
        let front_stages = [
            crate::env::StageSource {
                source: &front_only,
                ..stages[0]
            },
            stages[1],
        ];
        let compiled = crate::test_util::compile_stages(&front_stages, &env, &limits);
        let module = &compiled.stages[&StageKind::Fragment].module;
        assert_eq!(module.entry_points[0].function.arguments.len(), 2);

        limits.interface.inter_stage_variables = 2;
        let err = try_compile_stages(&stages, &env, &limits)
            .expect_err("the back colors do not fit after reserving the supplied front colors");
        assert!(
            err.diagnostics.iter().any(|d| {
                d.code == DiagCode::UnsupportedFeature
                    && d.message.contains(
                        "compatibility fragment input gl_Color requires fixed-function state",
                    )
                    && d.file == "color.frag"
                    && d.line == 4
            }),
            "{:?}",
            err.diagnostics
        );
    }

    #[test]
    fn frag_data_slots_follow_source_extent_and_live_subscripts() {
        let mut env = Environment::default();
        env.glsl_limits.max_draw_buffers = 3;
        let mut limits = Limits::default();
        let static_index = "#version 460 compatibility
void dead() { gl_FragData[2] = vec4(1.0); }
void main() { gl_FragData[0 + 1] = vec4(1.0); }";
        env.fragment.max_frag_data = 2;
        let compiled = compile_stage(
            StageKind::Fragment,
            "data.frag",
            static_index,
            &env,
            &limits,
        );
        assert_eq!(
            compiled
                .reflection
                .outputs
                .iter()
                .map(|o| o.location)
                .collect::<Vec<_>>(),
            [1]
        );

        let dynamic = "#version 460 compatibility
int calls;
int next_index() { return calls++; }
void main() { gl_FragData[next_index()] = vec4(1.0); }";
        for (env_limit, interface_limit) in [(2, 3), (3, 2)] {
            env.fragment.max_frag_data = env_limit;
            limits.interface.fragment_outputs = interface_limit;
            let err = try_compile_stage(StageKind::Fragment, "data.frag", dynamic, &env, &limits)
                .expect_err("the target cannot export the full dynamic extent");
            assert!(
                err.diagnostics.iter().any(|d| {
                    d.code == DiagCode::InterfaceLimitExceeded
                        && d.message.contains("dynamic gl_FragData requires 3")
                        && d.file == "data.frag"
                        && d.line == 4
                        && d.span.is_some_and(|span| !span.is_synthetic())
                }),
                "{:?}",
                err.diagnostics
            );
        }
        let too_high = "#version 460 compatibility
void main() { gl_FragData[2] = vec4(1.0); }";
        let err = try_compile_stage(StageKind::Fragment, "data.frag", too_high, &env, &limits)
            .expect_err("the used source slot exceeds a narrower interface limit");
        assert!(
            err.diagnostics
                .iter()
                .any(|d| { d.code == DiagCode::InterfaceLimitExceeded && d.line == 2 }),
            "{:?}",
            err.diagnostics
        );

        env.fragment.max_frag_data = 8;
        limits.interface.fragment_outputs = 8;
        let compiled = compile_stage(StageKind::Fragment, "data.frag", dynamic, &env, &limits);
        assert_eq!(
            compiled
                .reflection
                .outputs
                .iter()
                .map(|o| o.location)
                .collect::<Vec<_>>(),
            [0, 1, 2]
        );
        let module = &compiled.stages[&StageKind::Fragment].module;
        assert_eq!(
            module
                .functions
                .iter()
                .flat_map(|(_, function)| function.body.iter())
                .filter(|stmt| matches!(stmt, naga::Statement::Call { function, .. }
                if module.functions[*function].name.as_deref() == Some("next_index")))
                .count(),
            1
        );
    }

    #[test]
    fn compat_texture_matrix_initializes_only_the_caller_extent() {
        let mut env = Environment::default();
        env.glsl_limits.max_texture_coords = 1;
        env.vertex.compat_matrices = CompatMatrixMode::FullscreenQuad;
        let compiled = compile_stage(
            StageKind::Vertex,
            "texmat.vert",
            "#version 460 compatibility
void main() { gl_Position = gl_TextureMatrix[0] * vec4(1.0); }",
            &env,
            &Limits::default(),
        );
        let module = &compiled.stages[&StageKind::Vertex].module;
        let (_, matrix) = module
            .global_variables
            .iter()
            .find(|(_, var)| var.name.as_deref() == Some("gl_TextureMatrix"))
            .expect("the authored texture matrix retains its private array");
        assert!(matches!(
            module.types[matrix.ty].inner,
            naga::TypeInner::Array { size: naga::ArraySize::Constant(n), .. } if n.get() == 1
        ));
    }

    #[test]
    fn subgroup_inverse_ballot_and_masks_validate_in_compute_and_fragment() {
        let cs_src = "\
#version 450
#extension GL_KHR_shader_subgroup_ballot : require
layout(local_size_x = 32) in;
layout(std430, binding = 0) buffer B { uint o[]; };
void main() {
    uvec4 b = uvec4(0xFFFFFFFFu, 0u, 0u, 0u);
    uint r = subgroupInverseBallot(b) ? 1u : 0u;
    r += subgroupBallotInclusiveBitCount(b);
    r += subgroupBallotExclusiveBitCount(b);
    uvec4 m = gl_SubgroupEqMask | gl_SubgroupLtMask | gl_SubgroupLeMask | gl_SubgroupGtMask | gl_SubgroupGeMask;
    o[gl_LocalInvocationIndex] = r + m.x;
}
";
        let cs_stages = [crate::env::StageSource {
            stage: StageKind::Compute,
            file: "sg.comp",
            dir: "",
            source: cs_src,
        }];
        let (_, cs_wgsl) = compile_and_validate_stages(
            &cs_stages,
            &Environment::default(),
            &Limits::default(),
            BackendCheckOpts::with_capabilities(naga::valid::Capabilities::SUBGROUP),
        );
        assert!(
            cs_wgsl[&StageKind::Compute]
                .wgsl
                .as_deref()
                .expect("expected WGSL output")
                .contains("subgroup_invocation_id")
        );

        let fs_src = "\
#version 450
#extension GL_KHR_shader_subgroup_ballot : require
layout(location = 0) out uvec4 o;
void main() {
    uint r = subgroupInverseBallot(uvec4(1u)) ? 1u : 0u;
    o = gl_SubgroupEqMask + uvec4(r);
}
";
        let fs_stages = [crate::env::StageSource {
            stage: StageKind::Fragment,
            file: "sg.frag",
            dir: "",
            source: fs_src,
        }];
        let (_, fs_wgsl) = compile_and_validate_stages(
            &fs_stages,
            &Environment::default(),
            &Limits::default(),
            BackendCheckOpts::with_capabilities(naga::valid::Capabilities::SUBGROUP),
        );
        assert!(
            fs_wgsl[&StageKind::Fragment]
                .wgsl
                .as_deref()
                .expect("expected WGSL output")
                .contains("subgroup_invocation_id")
        );
    }

    #[test]
    fn silent_fallbacks_in_stage_wrapper_now_emit_errors() {
        // A-31: gl_HelperInvocation and gl_SamplePosition.
        for (src, needle) in [
            (
                "#version 450\nlayout(location=0) out vec4 o;\nvoid main() { o = vec4(gl_HelperInvocation ? 1.0 : 0.0); }\n",
                "gl_HelperInvocation",
            ),
            (
                "#version 450\nlayout(location=0) out vec4 o;\nvoid main() { o = vec4(gl_SamplePosition, 0.0, 1.0); }\n",
                "gl_SamplePosition",
            ),
        ] {
            let err = try_compile_stages(
                &[crate::env::StageSource {
                    stage: StageKind::Fragment,
                    file: "f.frag",
                    dir: "",
                    source: src,
                }],
                &Environment::default(),
                &Limits::default(),
            )
            .expect_err("expected compilation error");
            assert!(
                err.diagnostics
                    .iter()
                    .any(|d| d.code == DiagCode::UnsupportedFeature && d.message.contains(needle)),
                "{needle}: {:?}",
                err.diagnostics
            );
        }

        // A-32: flip_frag_coord_y without target_size_uniform.
        {
            let mut env = Environment::default();
            env.conventions.flip_frag_coord_y = true;
            let err = try_compile_stages(
                &[crate::env::StageSource {
                    stage: StageKind::Fragment,
                    file: "f.frag",
                    dir: "",
                    source: "#version 450\nlayout(location=0) out vec4 o;\nvoid main() { o = gl_FragCoord; }\n",
                }],
                &env,
                &Limits::default(),
            ).expect_err("expected compilation error");
            assert!(
                err.diagnostics
                    .iter()
                    .any(|d| d.code == DiagCode::UndeclaredResource),
                "{:?}",
                err.diagnostics
            );
        }

        // A-33: gl_FragColor colliding with explicit location 0, and alpha test without vec4 loc 0.
        for (writes_user_output, code, message) in [
            (false, DiagCode::LocationOverflow, "at location 0"),
            (
                true,
                DiagCode::InvalidLayoutQualifier,
                "c cannot be used together with gl_FragColor",
            ),
        ] {
            let user_write = if writes_user_output {
                "c = vec4(0.0);"
            } else {
                ""
            };
            let source = format!(
                "#version 460 compatibility\nlayout(location=0) out vec4 c;\nvoid main() {{ gl_FragColor = vec4(1.0); {user_write} }}\n",
            );
            let err = try_compile_stage(
                StageKind::Fragment,
                "f.frag",
                &source,
                &Environment::default(),
                &Limits::default(),
            )
            .expect_err("expected compilation error");
            assert!(
                err.diagnostics
                    .iter()
                    .any(|d| d.code == code && d.message.contains(message)),
                "{:?}",
                err.diagnostics
            );
        }
        {
            let mut env = Environment::default();
            env.fragment.alpha_test = Some(AlphaTestSpec {
                op: CompareOp::Greater,
                reference: 0.5,
            });
            let err = try_compile_stages(
                &[crate::env::StageSource {
                    stage: StageKind::Fragment,
                    file: "f.frag",
                    dir: "",
                    source: "#version 450\nlayout(location=0) out vec3 c;\nvoid main() { c = vec3(1.0); }\n",
                }],
                &env,
                &Limits::default(),
            ).expect_err("expected compilation error");
            assert!(
                err.diagnostics
                    .iter()
                    .any(|d| d.code == DiagCode::TypeMismatch),
                "{:?}",
                err.diagnostics
            );
        }

        // A-34: unmapped vertex input in compat mode with attribute_values.
        {
            let mut env = Environment::default();
            env.vertex.compat_matrices = CompatMatrixMode::Gbuffers;
            env.vertex
                .attribute_values
                .push(("mapped".to_owned(), "vec4(1.0)".to_owned()));
            let err = try_compile_stages(
                &[crate::env::StageSource {
                    stage: StageKind::Vertex,
                    file: "v.vert",
                    dir: "",
                    source: "#version 330 compatibility\nin vec3 unmapped;\nvoid main() { gl_Position = vec4(unmapped, 1.0); }\n",
                }],
                &env,
                &Limits::default(),
            ).expect_err("expected compilation error");
            assert!(
                err.diagnostics
                    .iter()
                    .any(|d| d.code == DiagCode::UndeclaredResource
                        && d.message.contains("unmapped")),
                "{:?}",
                err.diagnostics
            );
        }

        // A-35: compat matrices with CompatMatrixMode::None or missing uniforms / gl_Fog uniforms.
        {
            let err = try_compile_stages(
                &[crate::env::StageSource {
                    stage: StageKind::Vertex,
                    file: "v.vert",
                    dir: "",
                    source: "#version 330 compatibility\nvoid main() { gl_Position = gl_ModelViewMatrix * vec4(1.0); }\n",
                }],
                &Environment::default(),
                &Limits::default(),
            ).expect_err("expected compilation error");
            assert!(
                err.diagnostics
                    .iter()
                    .any(|d| d.code == DiagCode::UndeclaredResource),
                "{:?}",
                err.diagnostics
            );
        }
        {
            let mut env = Environment::default();
            env.vertex.compat_matrices = CompatMatrixMode::Gbuffers;
            let err = try_compile_stages(
                &[crate::env::StageSource {
                    stage: StageKind::Vertex,
                    file: "v.vert",
                    dir: "",
                    source: "#version 330 compatibility\nvoid main() { gl_Position = gl_ModelViewMatrix * vec4(1.0); }\n",
                }],
                &env,
                &Limits::default(),
            ).expect_err("expected compilation error");
            assert!(
                err.diagnostics
                    .iter()
                    .any(|d| d.code == DiagCode::UndeclaredResource
                        && d.message.contains("gbufferModelView")),
                "{:?}",
                err.diagnostics
            );
        }
        {
            let err = try_compile_stages(
                &[crate::env::StageSource {
                    stage: StageKind::Fragment,
                    file: "f.frag",
                    dir: "",
                    source: "#version 330 compatibility\nlayout(location=0) out vec4 o;\nvoid main() { o = gl_Fog.color; }\n",
                }],
                &Environment::default(),
                &Limits::default(),
            ).expect_err("expected compilation error");
            assert!(
                err.diagnostics
                    .iter()
                    .any(|d| d.code == DiagCode::UndeclaredResource
                        && d.message.contains("gl_Fog")),
                "{:?}",
                err.diagnostics
            );
        }

        // A-38: unmatched fragment input varying when paired with a vertex stage.
        {
            let err = try_compile_stages(
                &[
                    crate::env::StageSource {
                        stage: StageKind::Vertex,
                        file: "v.vert",
                        dir: "",
                        source: "#version 450\nvoid main() { gl_Position = vec4(0.0); }\n",
                    },
                    crate::env::StageSource {
                        stage: StageKind::Fragment,
                        file: "f.frag",
                        dir: "",
                        source: "#version 450\nin vec4 missing;\nlayout(location=0) out vec4 o;\nvoid main() { o = missing; }\n",
                    },
                ],
                &Environment::default(),
                &Limits::default(),
            ).expect_err("expected compilation error");
            assert!(
                err.diagnostics.iter().any(|d| matches!(
                    d.code,
                    DiagCode::VaryingTypeMismatch | DiagCode::UndeclaredResource
                )),
                "{:?}",
                err.diagnostics
            );
        }

        // A-39: unsupported construct / unknown ident in host snippet.
        {
            let mut env = Environment::default();
            env.vertex.setup_statements = "float x = no_such_ident;".to_owned();
            let err = try_compile_stages(
                &[crate::env::StageSource {
                    stage: StageKind::Vertex,
                    file: "v.vert",
                    dir: "",
                    source: "#version 450\nvoid main() { gl_Position = vec4(0.0); }\n",
                }],
                &env,
                &Limits::default(),
            )
            .expect_err("expected compilation error");
            assert!(
                err.diagnostics
                    .iter()
                    .any(|d| d.code == DiagCode::UndeclaredIdentifier),
                "{:?}",
                err.diagnostics
            );
        }

        // A-40: incompatible type or out-of-range bits in output_post_process.
        {
            let mut env = Environment::default();
            env.fragment.output_post_process.insert(
                0,
                OutputPostProcess::QuantizeUnorm {
                    bits: 8,
                    channels: 4,
                },
            );
            let err = try_compile_stages(
                &[crate::env::StageSource {
                    stage: StageKind::Fragment,
                    file: "f.frag",
                    dir: "",
                    source: "#version 450\nlayout(location=0) out uvec4 o;\nvoid main() { o = uvec4(1u); }\n",
                }],
                &env,
                &Limits::default(),
            ).expect_err("expected compilation error");
            assert!(
                err.diagnostics
                    .iter()
                    .any(|d| d.code == DiagCode::TypeMismatch),
                "{:?}",
                err.diagnostics
            );
        }
        {
            let mut env = Environment::default();
            env.fragment.output_post_process.insert(
                0,
                OutputPostProcess::QuantizeUnorm {
                    bits: 32,
                    channels: 4,
                },
            );
            let err = try_compile_stages(
                &[crate::env::StageSource {
                    stage: StageKind::Fragment,
                    file: "f.frag",
                    dir: "",
                    source: "#version 450\nlayout(location=0) out vec4 o;\nvoid main() { o = vec4(1.0); }\n",
                }],
                &env,
                &Limits::default(),
            ).expect_err("expected compilation error");
            assert!(
                err.diagnostics
                    .iter()
                    .any(|d| d.code == DiagCode::InvalidLayoutQualifier),
                "{:?}",
                err.diagnostics
            );
        }
    }

    #[test]
    fn subgroup_invocation_id_bound_for_inverse_ballot_and_prefix_bit_counts() {
        for stage_kind in [StageKind::Vertex, StageKind::Fragment, StageKind::Compute] {
            for builtin in [
                BuiltinFn::SubgroupInverseBallot,
                BuiltinFn::SubgroupBallotInclusiveBitCount,
                BuiltinFn::SubgroupBallotExclusiveBitCount,
            ] {
                let mut st = empty_stage(stage_kind);
                add_main(&mut st, Vec::new(), true);
                let u32_ty = st.types.intern(Type::Scalar(ScalarTy::U32));
                let bool_ty = st.types.intern(Type::Scalar(ScalarTy::Bool));
                let uvec4_ty = st.types.intern(Type::Vector {
                    scalar: ScalarTy::U32,
                    size: VecSize::Four,
                });
                let ret_ty = if builtin == BuiltinFn::SubgroupInverseBallot {
                    bool_ty
                } else {
                    u32_ty
                };
                let arg = HirBuilder::new(&mut st).expr(
                    HirExprKind::ZeroValue,
                    uvec4_ty,
                    Span::SYNTHETIC,
                );
                let call = HirBuilder::new(&mut st).expr(
                    HirExprKind::Call {
                        target: CallTarget::Builtin(builtin),
                        args: vec![arg],
                    },
                    ret_ty,
                    Span::SYNTHETIC,
                );
                let call_stmt =
                    HirBuilder::new(&mut st).stmt(HirStmtKind::Expr(call), Span::SYNTHETIC);
                let entry_id = st.entry.unwrap();
                st.functions.get_mut(entry_id).body.push(call_stmt);

                let mut program = TypedProgram {
                    stages: BTreeMap::from([(stage_kind, st)]),
                    diagnostics: Vec::new(),
                };
                let mut reflection = ProgramReflection::default();
                let mut used = UsedResources::default();
                let mut diags = DiagnosticBag::new(64);
                let entries = lower_stage_wrappers(
                    &mut program,
                    &mut reflection,
                    &mut used,
                    &mut BTreeMap::new(),
                    &Environment::default(),
                    &Limits::default(),
                    &mut diags,
                );
                assert!(
                    !diags.has_errors(),
                    "stage={stage_kind:?} builtin={builtin:?}: {:?}",
                    diags.as_slice()
                );
                assert!(
                    entries[&stage_kind]
                        .inputs
                        .iter()
                        .any(|s| s.binding
                            == EntryBinding::BuiltIn(BuiltinVar::SubgroupInvocationId)),
                    "missing gl_SubgroupInvocationID input for {stage_kind:?} / {builtin:?}: {:?}",
                    entries[&stage_kind].inputs
                );
                let stage_after = &program.stages[&stage_kind];
                assert!(
                    stage_after
                        .symbols
                        .symbols
                        .iter()
                        .any(|(_, s)| s.kind
                            == SymbolKind::Builtin(BuiltinVar::SubgroupInvocationId)),
                    "missing gl_SubgroupInvocationID symbol in stage globals for {stage_kind:?} / {builtin:?}"
                );
            }
        }
    }

    #[test]
    fn row_major_std140_two_col_stride_and_mixed_nested_struct_validate() {
        let comp = r#"#version 450
layout(local_size_x = 1) in;

struct Mixed {
    layout(row_major) mat3 rm;
    layout(column_major) mat3 cm;
};

layout(std140, row_major, binding = 0) uniform Ubo {
    mat2 m2;
    mat2x3 m23;
    mat2x3 arr[2];
    vec4 tail;
} u;

layout(std430, binding = 1) buffer OutBuf {
    Mixed mixed;
    vec4 out_v;
} b;

void main() {
    mat2 a = u.m2;
    mat2x3 c = u.m23;
    vec3 col1 = u.arr[1][1];
    float elem = u.m23[1][2];
    mat3 r = b.mixed.rm;
    mat3 k = b.mixed.cm;
    b.mixed.rm = r;
    b.mixed.cm = k;
    b.out_v = vec4(a[1][0] + c[0][2] + elem, col1.x + r[1][2], k[1][2], u.tail.w);
}
"#;
        let (_, wgsl_map) = compile_and_validate_stages(
            &[crate::env::StageSource {
                stage: StageKind::Compute,
                file: "rm_std140.comp",
                dir: "",
                source: comp,
            }],
            &Environment::default(),
            &Limits::default(),
            BackendCheckOpts::with_capabilities(naga::valid::Capabilities::empty()),
        );
        let wgsl = wgsl_map[&StageKind::Compute]
            .wgsl
            .as_deref()
            .expect("expected WGSL output");
        // std140 2-col row-major matrices store rows with 16-byte stride (mat2x4 / mat3x4).
        assert!(
            wgsl.contains("mat2x4<f32>") && wgsl.contains("mat3x4<f32>"),
            "expected padded std140 2-col row-major storage matrices in WGSL:\n{wgsl}"
        );
        // Mixed nested struct must transpose rm while leaving column_major cm untransposed.
        assert!(
            wgsl.contains("transpose("),
            "expected transpose for row_major member in WGSL:\n{wgsl}"
        );
        // Verify exact std140 offsets for m2 (0), m23 (32), arr (80), tail (176).
        let input = crate::env::ProgramInput {
            stages: &[crate::env::StageSource {
                stage: StageKind::Compute,
                file: "rm_std140.comp",
                dir: "",
                source: comp,
            }],
            env: &Environment::default(),
            includes: &crate::pp::NoIncludes,
            limits: &Limits::default(),
            allow_extra_resource: None,
        };
        let compiled = crate::compile_program(&input).expect("compile failed");
        let module = &compiled.stages[&StageKind::Compute].module;
        let ubo_struct = module
            .types
            .iter()
            .find_map(|(_, ty)| match &ty.inner {
                naga::TypeInner::Struct { members, .. }
                    if members.iter().any(|m| m.name.as_deref() == Some("tail")) =>
                {
                    Some(members)
                }
                _ => None,
            })
            .expect("Ubo struct missing");
        let offsets: Vec<(Option<&str>, u32)> = ubo_struct
            .iter()
            .map(|m| (m.name.as_deref(), m.offset))
            .collect();
        assert_eq!(
            offsets,
            vec![
                (Some("m2"), 0),
                (Some("m23"), 32),
                (Some("arr"), 80),
                (Some("tail"), 176),
            ]
        );
    }

    #[test]
    fn vertex_setup_statements_resolve_compat_attrs_and_typecheck() {
        let mut env = Environment::default();
        env.vertex.compat_matrices = CompatMatrixMode::FullscreenQuad;
        env.vertex.inputs.push(crate::env::VertexInputSpec {
            name: "in_pos".to_owned(),
            location: 0,
            ty: crate::env::ValueTy::Vec(ScalarTy::F32, VecSize::Four),
        });
        env.vertex.inputs.push(crate::env::VertexInputSpec {
            name: "in_uv0".to_owned(),
            location: 1,
            ty: crate::env::ValueTy::Vec(ScalarTy::F32, VecSize::Four),
        });
        env.vertex.inputs.push(crate::env::VertexInputSpec {
            name: "in_normal".to_owned(),
            location: 2,
            ty: crate::env::ValueTy::Vec(ScalarTy::F32, VecSize::Three),
        });
        env.vertex.setup_statements =
            "gl_Vertex = in_pos; gl_MultiTexCoord0 = in_uv0; gl_Normal = in_normal;".to_owned();

        // Valid snippet referencing compat attributes unused by the shader resolves and validates.
        let (_, wgsl_map) = compile_and_validate_stages(
            &[crate::env::StageSource {
                stage: StageKind::Vertex,
                file: "compat_setup.vert",
                dir: "",
                source: "#version 440 compatibility\nvoid main() { gl_Position = gl_Vertex; }\n",
            }],
            &env,
            &Limits::default(),
            BackendCheckOpts::with_capabilities(naga::valid::Capabilities::empty()),
        );
        let wgsl = wgsl_map[&StageKind::Vertex]
            .wgsl
            .as_deref()
            .expect("expected WGSL output");
        assert!(
            wgsl.contains("gl_MultiTexCoord0") && wgsl.contains("gl_Normal"),
            "expected setup_statements assignments to lower cleanly:\n{wgsl}"
        );

        // Type mismatch on a compat attribute in setup_statements must fail with TypeMismatch.
        let mut bad_ty_env = env.clone();
        bad_ty_env.vertex.setup_statements = "gl_MultiTexCoord0 = in_normal;".to_owned();
        let err = try_compile_stages(
            &[crate::env::StageSource {
                stage: StageKind::Vertex,
                file: "compat_bad_ty.vert",
                dir: "",
                source: "#version 440 compatibility\nvoid main() { gl_Position = gl_Vertex; }\n",
            }],
            &bad_ty_env,
            &Limits::default(),
        )
        .expect_err("expected compilation error");
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::TypeMismatch),
            "expected TypeMismatch for vec3 assigned to vec4 gl_MultiTexCoord0: {:?}",
            err.diagnostics
        );

        // Syntax error in setup_statements must fail with an error diagnostic.
        let mut bad_parse_env = env;
        bad_parse_env.vertex.setup_statements = "gl_Vertex = ;".to_owned();
        let err = try_compile_stages(
            &[crate::env::StageSource {
                stage: StageKind::Vertex,
                file: "compat_bad_parse.vert",
                dir: "",
                source: "#version 440 compatibility\nvoid main() { gl_Position = gl_Vertex; }\n",
            }],
            &bad_parse_env,
            &Limits::default(),
        )
        .expect_err("expected compilation error");
        assert!(
            !err.diagnostics.is_empty(),
            "expected parse error diagnostic for malformed setup_statements"
        );
    }

    #[test]
    fn implicit_vertex_inputs_never_steal_caller_locations_and_collisions_error() {
        // Exact reproducer from Request W6-2b #3: empty attribute_values, undeclared vaPosition/vaNormal/gl_Color.
        {
            let mut env = Environment::default();
            env.vertex.compat_matrices = CompatMatrixMode::Gbuffers;
            let vec4 = crate::env::ValueTy::Vec(ScalarTy::F32, VecSize::Four);
            let vec3 = crate::env::ValueTy::Vec(ScalarTy::F32, VecSize::Three);
            env.vertex.inputs = vec![
                crate::env::VertexInputSpec {
                    name: "in_pos".to_owned(),
                    location: 0,
                    ty: vec4,
                },
                crate::env::VertexInputSpec {
                    name: "in_color".to_owned(),
                    location: 1,
                    ty: vec4,
                },
                crate::env::VertexInputSpec {
                    name: "in_normal".to_owned(),
                    location: 5,
                    ty: vec3,
                },
            ];
            env.vertex.implicit_inputs = vec![
                crate::env::ImplicitVertexInput {
                    name: "gl_Color".to_owned(),
                    ty: vec4,
                    init_expr: "in_color".to_owned(),
                },
                crate::env::ImplicitVertexInput {
                    name: "vaPosition".to_owned(),
                    ty: vec3,
                    init_expr: "in_pos.xyz".to_owned(),
                },
                crate::env::ImplicitVertexInput {
                    name: "vaNormal".to_owned(),
                    ty: vec3,
                    init_expr: "in_normal".to_owned(),
                },
            ];
            let vert = "\
#version 130
void main() {
    gl_Position = vec4(vaPosition + vaNormal, 1.0) + gl_Color;
}
";
            let (_, wgsl_map) = compile_and_validate_stages(
                &[crate::env::StageSource {
                    stage: StageKind::Vertex,
                    file: "vert.vsh",
                    dir: "",
                    source: vert,
                }],
                &env,
                &Limits::default(),
                BackendCheckOpts::with_capabilities(naga::valid::Capabilities::empty()),
            );
            let wgsl = wgsl_map[&StageKind::Vertex]
                .wgsl
                .as_deref()
                .expect("expected WGSL output");
            assert!(
                wgsl.contains("in_pos") && wgsl.contains("in_color") && wgsl.contains("in_normal"),
                "expected caller inputs wired in WGSL:\n{wgsl}"
            );
            let input = crate::env::ProgramInput {
                stages: &[crate::env::StageSource {
                    stage: StageKind::Vertex,
                    file: "vert.vsh",
                    dir: "",
                    source: vert,
                }],
                env: &env,
                includes: &crate::pp::NoIncludes,
                limits: &Limits::default(),
                allow_extra_resource: None,
            };
            let compiled = crate::compile_program(&input).expect("compile failed");
            let v_in: Vec<(&str, u32)> = compiled
                .reflection
                .vertex_inputs
                .iter()
                .map(|vi| (vi.name.as_str(), vi.location))
                .collect();
            assert_eq!(v_in, vec![("in_pos", 0), ("in_color", 1), ("in_normal", 5)]);
        }

        // Shader-declared attribute unknown to Environment::vertex must error naming the attribute.
        {
            let err = try_compile_stages(
                &[crate::env::StageSource {
                    stage: StageKind::Vertex,
                    file: "unknown_attr.vert",
                    dir: "",
                    source: "#version 450\nin vec3 mysteryAttr;\nvoid main() { gl_Position = vec4(mysteryAttr, 1.0); }\n",
                }],
                &Environment::default(),
                &Limits::default(),
            ).expect_err("expected compilation error");
            assert!(
                err.diagnostics.iter().any(|d| {
                    d.code == DiagCode::UndeclaredResource && d.message.contains("mysteryAttr")
                }),
                "{:?}",
                err.diagnostics
            );
        }

        // Shader explicit layout(location = 0) colliding with Environment::vertex.inputs loc 0 must error.
        {
            let mut env = Environment::default();
            env.vertex.inputs.push(crate::env::VertexInputSpec {
                name: "in_pos".to_owned(),
                location: 0,
                ty: crate::env::ValueTy::Vec(ScalarTy::F32, VecSize::Four),
            });
            let err = try_compile_stages(
                &[crate::env::StageSource {
                    stage: StageKind::Vertex,
                    file: "collide_attr.vert",
                    dir: "",
                    source: "#version 450\nlayout(location = 0) in vec4 intruder;\nvoid main() { gl_Position = intruder; }\n",
                }],
                &env,
                &Limits::default(),
            ).expect_err("expected compilation error");
            assert!(
                err.diagnostics.iter().any(|d| {
                    d.code == DiagCode::LocationOverflow
                        && d.message.contains("intruder")
                        && d.message.contains("in_pos")
                }),
                "{:?}",
                err.diagnostics
            );
        }

        // Colliding explicit varying locations (same location and multi-slot overlap) must error.
        {
            let err = try_compile_stages(
                &[
                    crate::env::StageSource {
                        stage: StageKind::Vertex,
                        file: "v_dup.vert",
                        dir: "",
                        source: "#version 450\nlayout(location = 0) out vec4 a;\nlayout(location = 0) out vec4 b;\nvoid main() { a = vec4(1.0); b = vec4(2.0); gl_Position = vec4(0.0); }\n",
                    },
                    crate::env::StageSource {
                        stage: StageKind::Fragment,
                        file: "f_dup.frag",
                        dir: "",
                        source: "#version 450\nlayout(location = 0) in vec4 a;\nlayout(location = 0) out vec4 o;\nvoid main() { o = a; }\n",
                    },
                ],
                &Environment::default(),
                &Limits::default(),
            ).expect_err("expected compilation error");
            assert!(
                err.diagnostics
                    .iter()
                    .any(|d| d.code == DiagCode::LocationOverflow),
                "{:?}",
                err.diagnostics
            );
        }
        {
            let err = try_compile_stages(
                &[
                    crate::env::StageSource {
                        stage: StageKind::Vertex,
                        file: "v_ov.vert",
                        dir: "",
                        source: "#version 450\nlayout(location = 0) out mat4 m;\nlayout(location = 2) out vec4 v;\nvoid main() { m = mat4(1.0); v = vec4(1.0); gl_Position = vec4(0.0); }\n",
                    },
                    crate::env::StageSource {
                        stage: StageKind::Fragment,
                        file: "f_ov.frag",
                        dir: "",
                        source: "#version 450\nlayout(location = 0) in mat4 m;\nlayout(location = 2) in vec4 v;\nlayout(location = 0) out vec4 o;\nvoid main() { o = m[0] + v; }\n",
                    },
                ],
                &Environment::default(),
                &Limits::default(),
            ).expect_err("expected compilation error");
            assert!(
                err.diagnostics
                    .iter()
                    .any(|d| d.code == DiagCode::LocationOverflow),
                "{:?}",
                err.diagnostics
            );
        }

        // Unqualified fragment output array must avoid already-claimed explicit location 0.
        {
            let (_, wgsl_map) = compile_and_validate_stages(
                &[crate::env::StageSource {
                    stage: StageKind::Fragment,
                    file: "f_arr.frag",
                    dir: "",
                    source: "#version 450\nlayout(location = 0) out vec4 first;\nout vec4 rest[2];\nvoid main() { first = vec4(1.0); rest[0] = vec4(2.0); rest[1] = vec4(3.0); }\n",
                }],
                &Environment::default(),
                &Limits::default(),
                BackendCheckOpts::with_capabilities(naga::valid::Capabilities::empty()),
            );
            let wgsl = wgsl_map[&StageKind::Fragment]
                .wgsl
                .as_deref()
                .expect("expected WGSL output");
            assert!(
                wgsl.contains("@location(0)")
                    && wgsl.contains("@location(1)")
                    && wgsl.contains("@location(2)"),
                "expected fragment outputs at locations 0, 1, 2:\n{wgsl}"
            );
        }
    }

    #[test]
    fn host_snippet_bitcast_builtins_and_mixed_swizzle() {
        let mut stage = empty_stage(StageKind::Fragment);
        stage.version.number = 450;
        let f32_ty = stage.types.scalar(ScalarTy::F32);
        let i32_ty = stage.types.scalar(ScalarTy::I32);
        let u32_ty = stage.types.scalar(ScalarTy::U32);
        let vec4_ty = stage.types.vec(ScalarTy::F32, VecSize::Four);
        let ivec4_ty = stage.types.vec(ScalarTy::I32, VecSize::Four);
        let uvec4_ty = stage.types.vec(ScalarTy::U32, VecSize::Four);
        let mut b = HirBuilder::new(&mut stage);
        b.symbol("f_val", f32_ty, SymbolKind::GlobalPrivate, Span::SYNTHETIC);
        b.symbol("i_val", i32_ty, SymbolKind::GlobalPrivate, Span::SYNTHETIC);
        b.symbol("u_val", u32_ty, SymbolKind::GlobalPrivate, Span::SYNTHETIC);
        b.symbol(
            "v4_val",
            vec4_ty,
            SymbolKind::GlobalPrivate,
            Span::SYNTHETIC,
        );
        b.symbol(
            "iv4_val",
            ivec4_ty,
            SymbolKind::GlobalPrivate,
            Span::SYNTHETIC,
        );
        b.symbol(
            "uv4_val",
            uvec4_ty,
            SymbolKind::GlobalPrivate,
            Span::SYNTHETIC,
        );

        let limits = Limits::default();
        for (src, expected_ty) in [
            ("floatBitsToInt(f_val)", i32_ty),
            ("floatBitsToUint(f_val)", u32_ty),
            ("intBitsToFloat(i_val)", f32_ty),
            ("uintBitsToFloat(u_val)", f32_ty),
            ("floatBitsToInt(v4_val)", ivec4_ty),
            ("floatBitsToUint(v4_val)", uvec4_ty),
            ("intBitsToFloat(iv4_val)", vec4_ty),
            ("uintBitsToFloat(uv4_val)", vec4_ty),
        ] {
            let mut diags = DiagnosticBag::new(16);
            let expr = check_test_host_expr(
                &mut stage,
                src,
                expected_ty,
                "test.bitcast",
                &limits,
                &mut diags,
            )
            .unwrap_or_else(|| panic!("expected `{src}` to lower: {:?}", diags.as_slice()));
            assert!(!diags.has_errors(), "`{src}`: {:?}", diags.as_slice());
            assert_eq!(stage.exprs.get(expr).ty, expected_ty, "`{src}`");
        }

        // Mixed component-set swizzle `.xr` must be rejected by shared parse_swizzle.
        let mut bad_diags = DiagnosticBag::new(16);
        let vec2_ty = stage.types.vec(ScalarTy::F32, VecSize::Two);
        assert!(
            check_test_host_expr(
                &mut stage,
                "v4_val.xr",
                vec2_ty,
                "test.swizzle",
                &limits,
                &mut bad_diags,
            )
            .is_none()
        );
        assert!(
            bad_diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::InvalidSwizzle),
            "{:?}",
            bad_diags.as_slice()
        );
    }

    #[test]
    fn stage_usage_reports_one_depth_error_without_a_synthetic_location() {
        let mut stage = empty_stage(StageKind::Vertex);
        let ty = stage.types.scalar(ScalarTy::I32);
        let mut expr = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(0)), ty);
        for _ in 0..=MAX_WALK_DEPTH {
            expr = add_expr(
                &mut stage,
                HirExprKind::Unary {
                    op: UnaryOp::Neg,
                    operand: expr,
                },
                ty,
            );
        }
        let stmt = add_stmt(&mut stage, HirStmtKind::Expr(expr));
        add_main(&mut stage, vec![stmt], true);

        let mut diags = DiagnosticBag::new(8);
        collect_stage_usage(&stage, &mut diags);
        collect_stage_usage(&stage, &mut diags);
        let [diag] = diags.as_slice() else {
            panic!("expected one depth diagnostic: {:?}", diags.as_slice());
        };
        assert_eq!(diag.code, DiagCode::ParseDepthExceeded);
        assert_eq!(diag.span, None);
        assert!(diag.message.contains("stage interface usage scan"));
    }

    #[test]
    fn host_snippet_checks_places_operators_conditions_and_constructor_domains() {
        let mut stage = empty_stage(StageKind::Fragment);
        stage.version.number = 450;
        let float_ty = stage.types.scalar(ScalarTy::F32);
        HirBuilder::new(&mut stage).symbol(
            "readonly_value",
            float_ty,
            SymbolKind::UniformLoose,
            Span::SYNTHETIC,
        );
        let limits = Limits::default();
        for (src, code) in [
            ("++(1 + 2);", DiagCode::NotAnLValue),
            ("1 = 2;", DiagCode::NotAnLValue),
            ("readonly_value = 2.0;", DiagCode::NotAnLValue),
            ("vec2 v; v.xx = vec2(2.0);", DiagCode::NotAnLValue),
            ("modf(1.5, 0.0);", DiagCode::NotAnLValue),
            ("mat2x3 a; a * a;", DiagCode::TypeMismatch),
            ("vec2 a; a < a;", DiagCode::TypeMismatch),
            ("bool b; b += true;", DiagCode::TypeMismatch),
            ("vec2 v; v %= 1;", DiagCode::TypeMismatch),
            ("1 ? 2 : 3;", DiagCode::TypeMismatch),
            ("if (1) { 2; }", DiagCode::TypeMismatch),
            ("if (true) int x; x;", DiagCode::UndeclaredIdentifier),
            ("vec2 v; v[1.5];", DiagCode::TypeMismatch),
            ("vec2 v; v[true];", DiagCode::TypeMismatch),
            ("vec2 v; v[ivec2(0)];", DiagCode::TypeMismatch),
            ("mat2 a; a.x;", DiagCode::InvalidSwizzle),
            ("float(1, 2);", DiagCode::TypeMismatch),
            ("vec4(vec2(1.0));", DiagCode::TypeMismatch),
            ("vec2(1.0, 2.0, 3.0);", DiagCode::TypeMismatch),
            ("mat3(mat2(1.0), 1.0);", DiagCode::TypeMismatch),
            ("sampler2D(1);", DiagCode::TypeMismatch),
            ("float[]();", DiagCode::InvalidArraySize),
        ] {
            let mut diags = DiagnosticBag::new(8);
            check_test_host_stmts(&mut stage, src, "test.invalid", &limits, &mut diags);
            assert!(
                diags
                    .as_slice()
                    .iter()
                    .any(|d| d.code == code && d.message.contains("test.invalid")),
                "{src}: {:?}",
                diags.as_slice(),
            );
        }
    }

    #[test]
    fn host_snippet_user_output_arguments_materialize_writable_places() {
        for (declarations, arguments, copies, increments) in [
            ("vec2 a; vec2 b;", "a, b", 0, 0),
            ("vec2 a;", "a, a", 2, 0),
            ("vec2 a[2]; int i = 0;", "a[i++], a[i++]", 2, 2),
            ("vec4 a;", "a.xy, a.zw", 2, 0),
        ] {
            let mut stage = empty_stage(StageKind::Fragment);
            stage.version.number = 460;
            let ty = stage.types.vec(ScalarTy::F32, VecSize::Two);
            let void = stage.types.intern(Type::Void);
            let mut b = HirBuilder::new(&mut stage);
            let a = b.param_with_dir("a", ty, ParamDir::Out, Span::SYNTHETIC);
            let b_param = b.param_with_dir("b", ty, ParamDir::Out, Span::SYNTHETIC);
            let callee = crate::test_util::add_fn(
                &mut stage,
                "write_pair",
                vec![(a, ParamDir::Out), (b_param, ParamDir::Out)],
                void,
                Vec::new(),
                true,
            );
            let mut outer = crate::sym::Scope::default();
            outer.functions.insert(
                "write_pair".to_owned(),
                vec![stage.functions.get(callee).sig],
            );
            stage.symbols.scopes.alloc(outer);
            let source = format!("{declarations} write_pair({arguments});");
            let mut diags = DiagnosticBag::new(8);
            let roots = check_test_host_stmts(
                &mut stage,
                &source,
                "test.outputs",
                &Limits::default(),
                &mut diags,
            );
            assert!(!diags.has_errors(), "{source}: {:?}", diags.as_slice());
            let nodes = host_exprs(&stage, &roots);
            let calls = nodes
                .iter()
                .enumerate()
                .filter_map(|(index, &id)| match &stage.exprs.get(id).kind {
                    HirExprKind::Call {
                        target: CallTarget::User(id),
                        args,
                    } if *id == callee => Some((index, args)),
                    _ => None,
                })
                .collect::<Vec<_>>();
            let &[(call_index, actuals)] = calls.as_slice() else {
                panic!("expected a single exact call: {source}");
            };
            let actual_symbols: Vec<_> = actuals
                .iter()
                .map(|&id| {
                    let expr = stage.exprs.get(id);
                    assert_eq!(expr.ty, ty);
                    let HirExprKind::Symbol(symbol) = expr.kind else {
                        panic!("expected plain symbol argument: {source}");
                    };
                    symbol
                })
                .collect();
            assert_eq!(actual_symbols.len(), 2);
            assert_ne!(actual_symbols[0], actual_symbols[1]);
            let copy_sources: Vec<_> = nodes[call_index + 1..]
                .iter()
                .filter_map(|&id| {
                    let HirExprKind::Assign { rhs, .. } = stage.exprs.get(id).kind else {
                        return None;
                    };
                    let HirExprKind::Symbol(symbol) = stage.exprs.get(rhs).kind else {
                        return None;
                    };
                    Some(symbol)
                })
                .collect();
            assert_eq!(copy_sources.len(), copies);
            if copies != 0 {
                assert_eq!(copy_sources, actual_symbols, "{source}");
            }
            assert_eq!(
                nodes[..call_index]
                    .iter()
                    .filter(|&&id| {
                        matches!(
                            stage.exprs.get(id).kind,
                            HirExprKind::Unary {
                                op: UnaryOp::PostInc,
                                ..
                            }
                        )
                    })
                    .count(),
                increments,
                "{source}"
            );
        }
    }

    fn host_exprs(stage: &TypedStage, roots: &[HirStmtId]) -> Vec<HirExprId> {
        #[derive(Default)]
        struct Exprs(Vec<HirExprId>);

        impl HirVisitor for Exprs {
            fn visit_expr(&mut self, _: &TypedStage, id: HirExprId) -> VisitControl {
                self.0.push(id);
                VisitControl::Continue
            }
        }

        let mut visitor = Exprs::default();
        visit_stmts_with_opts(
            stage,
            roots,
            VisitOpts {
                dedup: true,
                visit_exprs: true,
                max_depth: Some(MAX_WALK_DEPTH),
            },
            &mut visitor,
        )
        .unwrap();
        visitor.0
    }

    fn compile_fragment_hook(source: &str, hook: &str) -> crate::result::CompiledProgram {
        let mut env = Environment::default();
        env.fragment.finish_statements = hook.to_owned();
        compile_stage(
            StageKind::Fragment,
            "host.frag",
            source,
            &env,
            &Limits::default(),
        )
    }

    #[test]
    fn host_output_calls_validate_with_numeric_copy_out_and_control_flow() {
        let source = "#version 460 core
layout(location=0) out vec4 color;
float write_value(out int x) { x = 5; return 2.0; }
float snapshot(inout float x, float y) { float old = x; x = y; return old; }
void main() {
    int prepared;
    float f = write_value(prepared);
    f += snapshot(f, 2.0);
    color = vec4(f + float(prepared));
}";
        for hook in [
            "float x; color = vec4(write_value(x), x, 0.0, 1.0);",
            "float exponent; float fraction = frexp(color.x, exponent); color.xy = vec2(fraction, exponent);",
            "float a = color.x; float old = snapshot(a, a = 9.0); color.xy = vec2(old, a);",
            "vec4 v; if (color.x > 0.0 && write_value(v.x) > 1.0) color = v;",
            "vec4 v; float f = color.x > 0.0 ? write_value(v.x) : write_value(v.y); color = v + f;",
        ] {
            compile_fragment_hook(source, hook);
        }
    }

    #[test]
    fn host_vertex_value_hook_consumes_result_after_copy_back() {
        let mut env = Environment::default();
        env.vertex.vertex_id_expr = Some("write_value(copied) + int(copied)".to_owned());
        let compiled = compile_stage(
            StageKind::Vertex,
            "host.vert",
            "#version 460 core
float copied;
int write_value(out int result) { result = 8; return 2; }
void main() { int prepared; int value = write_value(prepared);
    gl_Position = vec4(float(gl_VertexID + value + prepared) + copied);
}",
            &env,
            &Limits::default(),
        );
        let module = &compiled.stages[&StageKind::Vertex].module;
        let wrapper = naga_glsl_wrapper(module);
        let mut body = Vec::new();
        collect_naga_statements(&wrapper.body, &mut body);
        let output_call = body
            .iter()
            .position(|stmt| {
                matches!(stmt, naga::Statement::Call { function, .. }
                if module.functions[*function].name.as_deref() == Some("write_value"))
            })
            .expect("one write_value call at the expression hook");
        let user_main = body
            .iter()
            .position(|stmt| {
                matches!(stmt, naga::Statement::Call { function, .. }
                if module.functions[*function].name.as_deref() == Some("__user_main"))
            })
            .expect("call to user main");
        assert!(output_call < user_main);
        let expressions = &wrapper.expressions;
        let copy = body[output_call + 1..user_main]
            .iter()
            .position(|stmt| {
                matches!(stmt, naga::Statement::Store { pointer, .. }
                if matches!(expressions[*pointer], naga::Expression::GlobalVariable(id)
                    if module.global_variables[id].name.as_deref() == Some("copied")))
            })
            .expect("copy-back to the global after write_value");
        assert!(body[output_call + 2 + copy..user_main].iter().any(|stmt| {
            matches!(stmt, naga::Statement::Store { pointer, .. }
                if matches!(expressions[*pointer], naga::Expression::GlobalVariable(id)
                    if module.global_variables[id].name.as_deref() == Some("gl_VertexID")))
        }));
    }

    fn naga_glsl_wrapper(module: &naga::Module) -> &naga::Function {
        let entry = &module.entry_points[0];
        let wrapper_name = format!("{}_body", entry.name);
        entry
            .function
            .body
            .iter()
            .find_map(|stmt| {
                let naga::Statement::Call { function, .. } = stmt else {
                    return None;
                };
                let function = &module.functions[*function];
                (function.name.as_deref() == Some(wrapper_name.as_str())).then_some(function)
            })
            .expect("Naga entry point calls the GLSL wrapper")
    }

    fn collect_naga_statements<'a>(block: &'a naga::Block, out: &mut Vec<&'a naga::Statement>) {
        for stmt in block {
            out.push(stmt);
            match stmt {
                naga::Statement::Block(inner) => collect_naga_statements(inner, out),
                naga::Statement::If { accept, reject, .. } => {
                    collect_naga_statements(accept, out);
                    collect_naga_statements(reject, out);
                }
                naga::Statement::Loop {
                    body, continuing, ..
                } => {
                    collect_naga_statements(body, out);
                    collect_naga_statements(continuing, out);
                }
                naga::Statement::Switch { cases, .. } => {
                    for case in cases {
                        collect_naga_statements(&case.body, out);
                    }
                }
                _ => {}
            }
        }
    }

    #[test]
    fn host_snippet_keeps_operator_specific_compound_rhs_types() {
        let mut stage = empty_stage(StageKind::Fragment);
        let limits = Limits::default();
        let i32_ty = stage.types.scalar(ScalarTy::I32);
        let u32_ty = stage.types.scalar(ScalarTy::U32);
        let mat2_ty = stage.types.mat(ScalarTy::F32, VecSize::Two, VecSize::Two);
        let mat3_ty = stage
            .types
            .mat(ScalarTy::F32, VecSize::Three, VecSize::Three);
        for (src, rhs_ty) in [
            ("int i; i <<= 1u;", u32_ty),
            ("uint u; u <<= 1;", i32_ty),
            ("vec2 v; v *= mat2(1.0);", mat2_ty),
            ("mat3x2 a; a *= mat3(1.0);", mat3_ty),
        ] {
            let mut diags = DiagnosticBag::new(8);
            let stmts =
                check_test_host_stmts(&mut stage, src, "test.compound", &limits, &mut diags);
            assert!(!diags.has_errors(), "{src}: {:?}", diags.as_slice());
            let rhs = stmts
                .iter()
                .find_map(|&stmt| {
                    if let HirStmtKind::Expr(expr) = stage.stmts.get(stmt).kind
                        && let HirExprKind::Assign { rhs, .. } = stage.exprs.get(expr).kind
                    {
                        Some(rhs)
                    } else {
                        None
                    }
                })
                .expect("expected assignment");
            assert_eq!(stage.exprs.get(rhs).ty, rhs_ty, "{src}");
        }
    }

    #[test]
    fn host_snippet_materializes_scalar_vector_and_matrix_constructors() {
        let mut stage = empty_stage(StageKind::Fragment);
        let limits = Limits::default();
        let f32_ty = stage.types.scalar(ScalarTy::F32);
        let u32_ty = stage.types.scalar(ScalarTy::U32);
        let mut diags = DiagnosticBag::new(16);
        for (src, expected) in [
            ("float(vec3(2.0, 3.0, 4.0))", 2.0),
            ("float(mat2(3.0))", 3.0),
            ("float(true)", 1.0),
            ("vec2(bvec2(true, false)).y", 0.0),
            ("vec2(5, ivec2(6, 7)).y", 6.0),
            ("vec2(vec4(1.0, 2.0, 3.0, 4.0)).y", 2.0),
            ("vec2(mat2(5.0)).y", 0.0),
            ("mat2(2.0)[1][1]", 2.0),
            ("mat3(mat2(2.0))[2][2]", 1.0),
            ("mat2(vec4(1.0, 2.0, 3.0, 4.0))[1][0]", 3.0),
            ("mat2(1, ivec2(2, 3), 4)[1][0]", 3.0),
            ("(2.0).x", 2.0),
            ("(2.0).xxx.z", 2.0),
            ("float[](1, 2)[1]", 2.0),
            ("(0, 2.0)", 2.0),
        ] {
            let expr = check_test_host_expr(
                &mut stage,
                src,
                f32_ty,
                "test.constructor",
                &limits,
                &mut diags,
            )
            .unwrap_or_else(|| panic!("{src}: {:?}", diags.as_slice()));
            assert_eq!(
                crate::sema::const_eval::try_eval_hir_const_with_limits(&stage, expr, &limits),
                Some(ConstValue::F32(expected)),
                "{src}",
            );
        }
        let expr = check_test_host_expr(
            &mut stage,
            "uint(1)",
            u32_ty,
            "test.cast",
            &limits,
            &mut diags,
        )
        .expect("expected an explicit signed-to-unsigned cast");
        assert!(matches!(
            stage.exprs.get(expr).kind,
            HirExprKind::Coerce {
                kind: Coercion::IntToUintCast,
                ..
            },
        ));
    }

    #[test]
    fn host_snippet_resolves_declarator_arrays_and_named_struct_constructors() {
        compile_fragment_hook(
            "#version 460 core
struct Pair { int x; };
const int SHADER_COUNT = 2;
layout(location=0) out vec4 color;
void main() { Pair p = Pair(3); color = vec4(float(p.x)); }",
            "const int LOCAL_COUNT = 1; Pair p = Pair(1); Pair values[SHADER_COUNT + LOCAL_COUNT]; values[2] = p; color.x = float(values[2].x);",
        );
        let mut stage = empty_stage(StageKind::Fragment);
        stage.version.number = 460;
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(8);
        let src = "struct Pair { float a; float b; } p = Pair(1, 2); float a[1 + 1]; a[0u] = p.b;";
        let stmts = check_test_host_stmts(&mut stage, src, "test.aggregate", &limits, &mut diags);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        let [_, array_decl, _] = stmts.as_slice() else {
            panic!("expected two declarations and an assignment");
        };
        let HirStmtKind::LocalDecl { symbol, .. } = stage.stmts.get(*array_decl).kind else {
            panic!("expected an array declaration");
        };
        assert!(matches!(
            stage.types.get(stage.symbols.symbols.get(symbol).ty),
            Type::Array {
                size: ArraySize::Constant(2),
                ..
            },
        ));
    }

    #[test]
    fn host_snippet_uses_the_exact_named_type_from_stage_scope() {
        let mut stage = empty_stage(StageKind::Fragment);
        stage.version.number = 460;
        let int = stage.types.scalar(ScalarTy::I32);
        let pair = stage.types.intern(Type::Struct(StructDef {
            name: Some("Pair".to_owned()),
            fields: vec![StructFieldTy::plain("x", int)],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));
        let mut outer = crate::sym::Scope::default();
        outer.types.insert("Pair".to_owned(), pair);
        stage.symbols.scopes.alloc(outer);
        let mut diags = DiagnosticBag::new(8);
        let roots = check_test_host_stmts(
            &mut stage,
            "Pair p = Pair(1); p.x;",
            "test.named_type",
            &Limits::default(),
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        let HirStmtKind::LocalDecl {
            symbol,
            init: Some(init),
        } = stage.stmts.get(roots[0]).kind
        else {
            panic!("expected initialized Pair");
        };
        assert_eq!(stage.symbols.symbols.get(symbol).ty, pair);
        assert_eq!(stage.exprs.get(init).ty, pair);
    }

    #[test]
    fn host_snippet_checks_methods_initializers_and_statement_context() {
        let mut stage = empty_stage(StageKind::Fragment);
        stage.version.number = 460;
        let float = stage.types.scalar(ScalarTy::F32);
        HirBuilder::new(&mut stage).private_global("runtime_value", float, Span::SYNTHETIC);
        let limits = Limits::default();
        for (source, code) in [
            ("vec3 a; a.unknown();", DiagCode::NoMatchingOverload),
            ("vec3 a; a.length(1);", DiagCode::NoMatchingOverload),
            ("float a; a.length();", DiagCode::TypeMismatch),
            ("float a = 1e40f;", DiagCode::NonFiniteConstExpr),
            ("double a = 1e400lf;", DiagCode::NonFiniteConstExpr),
            ("float a = {1.0};", DiagCode::TypeMismatch),
            ("float a[2] = {1.0};", DiagCode::TypeMismatch),
            ("vec2 a = {1.0};", DiagCode::TypeMismatch),
            ("vec2 a = {1.0, false};", DiagCode::TypeMismatch),
            ("mat2 a = {1.0, 2.0, 3.0, 4.0};", DiagCode::TypeMismatch),
            ("mat2 a = {{1.0, 2.0}};", DiagCode::TypeMismatch),
            (
                "struct Pair { int x; int y; } a = {1};",
                DiagCode::TypeMismatch,
            ),
            ("const int n;", DiagCode::NotConstExpr),
            (
                "const float x = runtime_value; x = 1.0;",
                DiagCode::NotAnLValue,
            ),
            (
                "const float x = runtime_value; modf(runtime_value, x);",
                DiagCode::NotAnLValue,
            ),
            ("uniform float x;", DiagCode::InvalidLayoutQualifier),
            (
                "layout(location=0) float x;",
                DiagCode::InvalidLayoutQualifier,
            ),
            ("flat float x;", DiagCode::InvalidLayoutQualifier),
            ("centroid float x;", DiagCode::InvalidLayoutQualifier),
            ("coherent float x;", DiagCode::InvalidLayoutQualifier),
            ("invariant float x;", DiagCode::InvalidLayoutQualifier),
            (
                "invariant struct Pair { int x; };",
                DiagCode::InvalidLayoutQualifier,
            ),
            ("const in float x = 1.0;", DiagCode::InternalError),
            ("in const float x = 1.0;", DiagCode::InternalError),
            ("int x; int x;", DiagCode::RedeclaredIdentifier),
            (
                "struct Pair { int x; }; struct Pair { int y; };",
                DiagCode::RedeclaredIdentifier,
            ),
            ("return 1;", DiagCode::TypeMismatch),
            ("break;", DiagCode::UnexpectedToken),
            ("continue;", DiagCode::UnexpectedToken),
            ("case 0:;", DiagCode::UnexpectedToken),
            ("default:;", DiagCode::UnexpectedToken),
            ("switch (true) { default: break; }", DiagCode::TypeMismatch),
            ("while (0) break;", DiagCode::TypeMismatch),
            (
                "int n; switch (0) { case n: break; }",
                DiagCode::NotConstExpr,
            ),
            (
                "switch (0) { case 0: break; case 0: break; }",
                DiagCode::RedeclaredIdentifier,
            ),
            (
                "switch (0) { default: break; default: break; }",
                DiagCode::RedeclaredIdentifier,
            ),
            (
                "switch (0) { default: continue; }",
                DiagCode::UnexpectedToken,
            ),
            (
                "for (int n = 0; n < 1; ++n) {} n;",
                DiagCode::UndeclaredIdentifier,
            ),
        ] {
            let mut diags = DiagnosticBag::new(16);
            assert!(
                check_test_host_stmts(&mut stage, source, "test.context", &limits, &mut diags)
                    .is_empty()
            );
            assert!(
                diags.as_slice().iter().any(|d| {
                    d.code == code
                        && d.file == "test.context"
                        && d.span.is_none()
                        && d.message.contains("test.context")
                }),
                "{source}: {:?}",
                diags.as_slice()
            );
        }
        let mut vertex = empty_stage(StageKind::Vertex);
        let mut diags = DiagnosticBag::new(8);
        assert!(
            check_test_host_stmts(&mut vertex, "discard;", "test.discard", &limits, &mut diags)
                .is_empty()
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedFeature)
        );
    }

    #[test]
    fn host_snippet_validates_lengths_initializers_loops_and_void_returns() {
        let source = "#version 460 core
layout(location=0) out vec4 color;
layout(std430, binding=0) readonly buffer Data { float values[]; } data;
float trace;
vec3 sized_receiver() { trace += 1.0; return vec3(trace); }
void update() { trace += 2.0; }
void main() { update(); vec3 v = sized_receiver(); color = vec4(v, data.values[0]); }";
        let compiled = compile_fragment_hook(source, "
            mat2x3 m = {{1.0, 2.0, 3.0}, {4.0, 5.0, 6.0}};
            struct Group { vec2 v; mat2x3 m; };
            Group g = {{1.0, 2.0}, {{1.0, 2.0, 3.0}, {4.0, 5.0, 6.0}}};
            const int n = 2;
            int list[] = {1, 2};
            int expression[] = int[2](2, 3);
            float scratch[n];
            const float runtime_value = color.x;
            int i = 0;
            while (i < list.length()) {
                switch (i++) { case n: break; default: continue; }
            }
            for (int i = 0; i < expression.length(); ++i) scratch[i] = g.v.x + runtime_value;
            do { int i = i + 1; color.w = float(i); } while (false);
            color.xyz = vec3(float(sized_receiver().length() + m.length()), float(data.values.length()), scratch[0]);
            if (color.w < 0.0) return update();
            if (color.w == 0.0) return;
            if (color.x < 0.0) discard;
        ");
        let module = &compiled.stages[&StageKind::Fragment].module;
        let entry = naga_glsl_wrapper(module);
        assert_eq!(
            entry
                .expressions
                .iter()
                .filter(|(_, e)| matches!(e, naga::Expression::ArrayLength(_)))
                .count(),
            1
        );
        let mut body = Vec::new();
        collect_naga_statements(&entry.body, &mut body);
        assert!(
            body.iter()
                .any(|stmt| matches!(stmt, naga::Statement::Kill))
        );
        assert!(
            body.iter()
                .any(|stmt| matches!(stmt, naga::Statement::Call { function, .. }
            if module.functions[*function].name.as_deref() == Some("update")))
        );
        assert!(
            !body
                .iter()
                .any(|stmt| matches!(stmt, naga::Statement::Call { function, .. }
            if module.functions[*function].name.as_deref() == Some("sized_receiver")))
        );
    }

    #[test]
    fn host_snippet_dimension_order_matches_source_checking() {
        let invalid = "struct { int[bad_type] a[bad_decl]; int[bad_other] b; } value;";
        let source = format!("#version 460 core\nvoid main() {{ {invalid} }}");
        let limits = Limits::default();
        let normal = try_compile_stage(
            StageKind::Fragment,
            "dims.frag",
            &source,
            &Environment::default(),
            &limits,
        )
        .expect_err("source dimensions must fail");
        let mut stage = empty_stage(StageKind::Fragment);
        stage.version.number = 460;
        let mut diags = DiagnosticBag::new(16);
        assert!(
            check_test_host_stmts(&mut stage, invalid, "test.dims", &limits, &mut diags).is_empty()
        );
        let first_missing = |diags: &[crate::diag::Diagnostic]| {
            diags
                .iter()
                .find(|d| d.code == DiagCode::UndeclaredIdentifier)
                .is_some_and(|d| d.message.contains("bad_type"))
        };
        assert!(first_missing(&normal.diagnostics), "{normal}");
        assert!(first_missing(diags.as_slice()), "{:?}", diags.as_slice());
    }

    #[test]
    fn host_snippet_compares_and_repacks_logically_equal_aggregates() {
        let mut stage = empty_stage(StageKind::Fragment);
        let f32_ty = stage.types.scalar(ScalarTy::F32);
        let bool_ty = stage.types.scalar(ScalarTy::Bool);
        let local = StructDef {
            name: Some("Pair".to_owned()),
            fields: vec![StructFieldTy::plain("a", f32_ty)],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        };
        let laid_out_ty = stage.types.intern(Type::Struct(StructDef {
            layout: Some(LayoutRule::Std140),
            size: 16,
            align: 16,
            ..local.clone()
        }));
        let local_ty = stage.types.intern(Type::Struct(local));
        let mut b = HirBuilder::new(&mut stage);
        b.symbol(
            "laid_out",
            laid_out_ty,
            SymbolKind::GlobalPrivate,
            Span::SYNTHETIC,
        );
        b.symbol(
            "logical",
            local_ty,
            SymbolKind::GlobalPrivate,
            Span::SYNTHETIC,
        );

        let mut diags = DiagnosticBag::new(8);
        let limits = Limits::default();
        for (src, ty) in [
            ("laid_out == logical", bool_ty),
            ("laid_out", local_ty),
            ("true ? laid_out : logical", local_ty),
        ] {
            let expr =
                check_test_host_expr(&mut stage, src, ty, "test.layout", &limits, &mut diags)
                    .unwrap_or_else(|| panic!("{src}: {:?}", diags.as_slice()));
            assert_eq!(stage.exprs.get(expr).ty, ty, "{src}");
        }

        let opaque = stage.types.intern(Type::CombinedSampler {
            dim: crate::types::ImageDim::D2,
            arrayed: false,
            multisampled: false,
            shadow: false,
            kind: crate::types::SampledKind::Float,
        });
        HirBuilder::new(&mut stage).symbol(
            "tex",
            opaque,
            SymbolKind::CombinedSampler,
            Span::SYNTHETIC,
        );
        assert!(
            check_test_host_expr(
                &mut stage,
                "tex == tex",
                bool_ty,
                "test.opaque",
                &limits,
                &mut diags
            )
            .is_none()
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::TypeMismatch && d.message.contains("opaque"))
        );
    }

    #[test]
    fn host_snippet_reuses_builtin_rewrites_and_preserves_trinary_effects() {
        let compiled = compile_fragment_hook(
            "#version 460 compatibility
layout(location=0) out vec4 color;
float trace;
float first() { trace = trace * 10.0 + 1.0; return trace; }
float second() { trace = trace * 10.0 + 2.0; return trace; }
float third() { trace = trace * 10.0 + 3.0; return trace; }
void main() {
    color = vec4(mid3(first(), second(), third()));
}",
            "
if (color.x > 0.0) {
    color.x = min3(first(), second(), third());
    color.y = max3(first(), second(), third());
    color.z = mid3(first(), second(), third());
}
mat2 m = mat2(color.xy, color.zw);
mat2 inv = inverse(m);
mat2 outer = outerProduct(color.xy, color.zw);
mat2 comp = matrixCompMult(inv, outer);
float scalar = dot(color.x, color.y) + normalize(color.z);
float vector = dot(color.xy, normalize(color.zw));
vec2 half_roundtrip = unpackHalf2x16(packHalf2x16(color.xy));
color += vec4(comp[0], mod(scalar, vector), noise1(color.xy) + half_roundtrip.x)
       + vec4(noise2(color.xy), noise3(color.xy).x, noise4(color.xy).y);
",
        );
        let module = &compiled.stages[&StageKind::Fragment].module;
        let entry = naga_glsl_wrapper(module);
        let branch = entry
            .body
            .iter()
            .find_map(|stmt| match stmt {
                naga::Statement::If { accept, .. } => Some(accept),
                _ => None,
            })
            .expect("trinary calls stay in the conditional arm");
        let input_calls = |body: &naga::Block| {
            let mut statements = Vec::new();
            collect_naga_statements(body, &mut statements);
            statements
                .into_iter()
                .filter_map(|stmt| {
                    let naga::Statement::Call { function, .. } = stmt else {
                        return None;
                    };
                    let name = module.functions[*function].name.as_deref()?;
                    ["first", "second", "third"].contains(&name).then_some(name)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(input_calls(branch), ["first", "second", "third"].repeat(3));
        assert_eq!(input_calls(&entry.body), input_calls(branch));
        assert_eq!(
            module
                .functions
                .iter()
                .filter(|(_, f)| f
                    .name
                    .as_deref()
                    .is_some_and(|name| name.starts_with("__mid3_")))
                .count(),
            1
        );
        for fun in [naga::MathFunction::Dot, naga::MathFunction::Normalize] {
            assert_eq!(
                entry
                    .expressions
                    .iter()
                    .filter(|(_, expr)| {
                        matches!(expr, naga::Expression::Math { fun: actual, .. } if *actual == fun)
                    })
                    .count(),
                1,
                "only the vector overload emits {fun:?}"
            );
        }
    }

    #[test]
    fn host_snippet_wires_late_subgroup_invocation_id_once() {
        let compiled = compile_fragment_hook(
            "#version 460 core
#extension GL_KHR_shader_subgroup_basic : require
#extension GL_KHR_shader_subgroup_ballot : require
layout(location=0) out vec4 color;
void main() { color = vec4(1.0); }",
            "uvec4 bits = subgroupBallot(color.x > 0.0);
             uint n = subgroupBallotInclusiveBitCount(bits) + subgroupBallotExclusiveBitCount(bits);
             color.x = subgroupInverseBallot(bits) ? float(n) : 0.0;",
        );
        let module = &compiled.stages[&StageKind::Fragment].module;
        assert_eq!(
            module.entry_points[0]
                .function
                .arguments
                .iter()
                .filter(|arg| {
                    arg.binding == Some(naga::Binding::BuiltIn(naga::BuiltIn::SubgroupInvocationId))
                })
                .count(),
            1
        );
    }

    #[test]
    fn host_snippet_ftransform_requires_initialized_compatibility_inputs() {
        let source = "#version 450 compatibility
void main() { gl_Position = gl_ModelViewProjectionMatrix * gl_Vertex; }";
        let limits = Limits::default();
        let mut env = Environment::default();
        env.vertex.compat_matrices = CompatMatrixMode::FullscreenQuad;
        env.vertex.finish_statements = "gl_Position = ftransform();".to_owned();
        compile_stage(StageKind::Vertex, "compat.vert", source, &env, &limits);

        let source = "#version 450 compatibility
void main() { gl_Position = gl_ModelViewProjectionMatrix * vec4(1.0); }";
        env.vertex.setup_statements = "gl_Vertex = vec4(0.0, 0.0, 0.0, 1.0);".to_owned();
        compile_stage(StageKind::Vertex, "compat.vert", source, &env, &limits);

        env.vertex.setup_statements.clear();
        let err = try_compile_stage(StageKind::Vertex, "compat.vert", source, &env, &limits)
            .expect_err("a hook cannot introduce uninitialized ftransform inputs");
        assert!(
            err.diagnostics.iter().any(|d| {
                d.code == DiagCode::UndeclaredResource
                    && d.file == "vertex.finish_statements"
                    && d.message.contains("ftransform")
            }),
            "{err}"
        );
    }

    #[test]
    fn host_snippet_reports_unprepared_functions_and_builtin_families() {
        let source = "#version 460 core
layout(location=0) in vec4 incoming;
layout(location=0) out vec4 color;
layout(binding=0) uniform sampler2D tex;
layout(binding=1, r32ui) uniform uimage2D img;
layout(binding=2, r32ui) uniform uimage2D dead_image;
layout(binding=3, std430) buffer Counters { uint counter; };
float never_lowered(float x) { return x; }
void main() {
    color = texture(tex, incoming.xy) + vec4(imageLoad(img, ivec2(0)));
    atomicAdd(counter, 1u);
}";
        let mut env = Environment::default();
        let limits = Limits::default();
        for (hook, code, message) in [
            (
                "color.x = float(textureSize(tex, 0).x);",
                DiagCode::UnsupportedFeature,
                "combined-sampler lowering",
            ),
            (
                "color = texture(tex, vec2(0.0));",
                DiagCode::UnsupportedFeature,
                "combined-sampler lowering",
            ),
            (
                "atomicAdd(counter, 2u);",
                DiagCode::UnsupportedFeature,
                "atomic target lowering",
            ),
            (
                "color = vec4(imageLoad(dead_image, ivec2(0)));",
                DiagCode::UndeclaredResource,
                "prepared binding",
            ),
            (
                "imageStore(img, ivec2(0), uvec4(1u));",
                DiagCode::UnsupportedFeature,
                "compatible access",
            ),
            (
                "color = vec4(imageLoad(color.x > 0.0 ? img : img, ivec2(0)));",
                DiagCode::UnsupportedFeature,
                "prepared storage-image",
            ),
            (
                "color.x = never_lowered(color.x);",
                DiagCode::UnsupportedFeature,
                "already reachable",
            ),
            (
                "color.x = float(packDouble2x32(uvec2(0u)));",
                DiagCode::UnsupportedFeature,
                "packDouble2x32",
            ),
            (
                "color.x = float(unpackDouble2x32(1.0lf).x);",
                DiagCode::UnsupportedFeature,
                "unpackDouble2x32",
            ),
            (
                "color = interpolateAtCentroid(incoming);",
                DiagCode::UnsupportedFeature,
                "interpolateAt",
            ),
        ] {
            env.fragment.finish_statements = hook.to_owned();
            let err = try_compile_stage(StageKind::Fragment, "late.frag", source, &env, &limits)
                .expect_err(hook);
            assert!(
                err.diagnostics.iter().any(|d| {
                    d.code == code
                        && d.file == "fragment.finish_statements"
                        && d.message.contains(message)
                }),
                "{hook}: {err}"
            );
        }
    }

    #[test]
    fn host_snippet_image_store_refreshes_vertex_writes_without_widening_access() {
        let mut env = Environment::default();
        let source = "#version 460 core
layout(binding=0, r32ui) writeonly uniform uimage2D img;
void main() { gl_Position = vec4(vec2(imageSize(img)), 0.0, 1.0); }";
        let limits = Limits::default();
        let base = compile_stage(StageKind::Vertex, "image.vert", source, &env, &limits);
        env.vertex.finish_statements = "imageStore(img, ivec2(0), uvec4(1u));".to_owned();
        let with_hook = compile_stage(StageKind::Vertex, "image.vert", source, &env, &limits);
        assert!(!base.used.vertex_writes_storage);
        assert!(with_hook.used.vertex_writes_storage);
        assert_eq!(with_hook.reflection.images, base.reflection.images);
        assert_eq!(
            with_hook.reflection.images[0].access,
            crate::types::StorageAccess::WRITE_ONLY
        );
    }

    #[test]
    fn host_snippet_prepared_array_image_atomic_uses_one_coordinate_per_arm() {
        let compiled = compile_fragment_hook(
            "#version 460 core
layout(binding=0, r32ui) uniform uimage2DArray img;
layout(location=0) out vec4 color;
int trace;
ivec3 next_coord() { ++trace; return ivec3(trace, 0, 1); }
uint next_value() { ++trace; return uint(trace); }
void main() { color = vec4(float(imageAtomicAdd(img, next_coord(), next_value()))); }",
            "if (color.x > 0.0 && imageAtomicAdd(img, next_coord(), next_value()) > 0u) {
                ivec3 p = ivec3(0, 0, 1);
                imageAtomicAdd(img, p, 1u);
                imageStore(img, p, imageLoad(img, p));
                color.xyz = vec3(imageSize(img));
            }",
        );
        let module = &compiled.stages[&StageKind::Fragment].module;
        let entry = naga_glsl_wrapper(module);
        let mut statements = Vec::new();
        collect_naga_statements(&entry.body, &mut statements);
        let (atomic_index, image, coord, layer, data) = statements
            .iter()
            .enumerate()
            .find_map(|(i, stmt)| match stmt {
                naga::Statement::ImageAtomic {
                    image,
                    coordinate,
                    array_index: Some(layer),
                    value,
                    result: Some(_),
                    ..
                } => Some((i, *image, *coordinate, *layer, *value)),
                _ => None,
            })
            .expect("used atomic result in the hook");
        let calls = statements
            .iter()
            .enumerate()
            .filter_map(|(i, stmt)| match stmt {
                naga::Statement::Call {
                    function,
                    result: Some(result),
                    ..
                } if matches!(
                    module.functions[*function].name.as_deref(),
                    Some("next_coord" | "next_value")
                ) =>
                {
                    Some((i, *result))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        let &[(coord_index, coord_result), (value_index, value_result)] = calls.as_slice() else {
            panic!("expected one coordinate and one value evaluation in the hook");
        };
        assert!(coord_index < value_index && value_index < atomic_index);
        assert!(matches!(
            entry.expressions[image],
            naga::Expression::GlobalVariable(_)
        ));
        assert!(
            matches!(entry.expressions[coord], naga::Expression::Swizzle { vector, .. }
            if vector == coord_result)
        );
        assert!(
            matches!(entry.expressions[layer], naga::Expression::AccessIndex { base, index: 2 }
            if base == coord_result)
        );
        assert_eq!(data, value_result);
        assert!(statements.iter().any(|stmt| {
            let naga::Statement::If { accept, reject, .. } = stmt else {
                return false;
            };
            let mut accepted = Vec::new();
            collect_naga_statements(accept, &mut accepted);
            let mut rejected = Vec::new();
            collect_naga_statements(reject, &mut rejected);
            accepted.iter().any(|stmt| matches!(stmt,
                naga::Statement::ImageAtomic { result: Some(_), coordinate, .. } if *coordinate == coord))
                && !rejected.iter().any(|stmt| matches!(stmt, naga::Statement::ImageAtomic { .. }))
        }), "only the selected short-circuit arm may execute the value atomic");
        assert!(statements.iter().any(|stmt| matches!(
            stmt,
            naga::Statement::ImageAtomic {
                result: None,
                array_index: Some(_),
                ..
            }
        )));
        assert!(
            statements
                .iter()
                .any(|stmt| matches!(stmt, naga::Statement::ImageStore { .. }))
        );
        let [image] = compiled.reflection.images.as_slice() else {
            panic!("the hook must reuse the prepared binding");
        };
        assert_eq!(image.access, crate::types::StorageAccess::ATOMIC);
    }

    #[test]
    fn host_snippet_admits_only_prepared_images_and_keeps_typed_atomic_diagnostics() {
        use crate::types::{ImageDim, ImageFormat, SampledKind, StorageAccess};

        for (dim, format, kind, multisampled, prepared, hook, expected) in [
            (
                ImageDim::D2,
                ImageFormat::R32ui,
                SampledKind::Uint,
                false,
                false,
                "imageLoad(img, ivec2(0));",
                Some("prepared storage-image"),
            ),
            (
                ImageDim::D2,
                ImageFormat::R32ui,
                SampledKind::Uint,
                true,
                true,
                "imageSamples(img);",
                Some("multisampled storage images"),
            ),
            (
                ImageDim::D2,
                ImageFormat::R32ui,
                SampledKind::Uint,
                false,
                true,
                "imageAtomicCompSwap(img, ivec2(0), 1u, 2u);",
                Some("imageAtomicCompSwap"),
            ),
            (
                ImageDim::D2,
                ImageFormat::R32f,
                SampledKind::Float,
                false,
                true,
                "imageAtomicExchange(img, ivec2(0), 1.0);",
                Some("floating-point image atomic"),
            ),
            (
                ImageDim::Cube,
                ImageFormat::R32ui,
                SampledKind::Uint,
                false,
                true,
                "imageAtomicAdd(img, ivec3(0), 1u);",
                Some("cube storage image atomics"),
            ),
            (
                ImageDim::D2,
                ImageFormat::R32ui,
                SampledKind::Uint,
                false,
                true,
                "imageAtomicAdd(img, ivec2(0), 1u);",
                None,
            ),
        ] {
            let kind_stage = StageKind::Fragment;
            let mut stage = empty_stage(kind_stage);
            stage.version.number = 460;
            let ty = stage.types.intern(Type::Image {
                dim,
                arrayed: false,
                multisampled,
                kind,
                format,
                access: StorageAccess::ATOMIC,
            });
            let image = HirBuilder::new(&mut stage).symbol(
                "img",
                ty,
                SymbolKind::StorageImage,
                Span::SYNTHETIC,
            );
            if prepared {
                let symbol = stage.symbols.symbols.get_mut(image);
                symbol.binding.set = Some(0);
                symbol.binding.binding = Some(0);
            }
            add_main(&mut stage, Vec::new(), true);
            let mut program = TypedProgram {
                stages: BTreeMap::from([(kind_stage, stage)]),
                diagnostics: Vec::new(),
            };
            let mut reflection = ProgramReflection::default();
            if prepared {
                reflection.images.push(crate::result::ImageReflection {
                    name: "img".to_owned(),
                    dim,
                    arrayed: false,
                    multisampled,
                    kind,
                    declared_format: format,
                    bound_format: format,
                    access: StorageAccess::ATOMIC,
                    set: 0,
                    binding: 0,
                    snapshot_of: None,
                    stages: crate::stage::StageMask::from_stage(kind_stage),
                });
            }
            let mut env = Environment::default();
            env.fragment.finish_statements = hook.to_owned();
            let limits = Limits::default();
            let mut diags = DiagnosticBag::new(8);
            let mut used = UsedResources::default();
            let entries = lower_stage_wrappers(
                &mut program,
                &mut reflection,
                &mut used,
                &mut BTreeMap::new(),
                &env,
                &limits,
                &mut diags,
            );

            if !prepared || multisampled {
                let message = expected.expect("admission diagnostic");
                assert!(
                    diags.as_slice().iter().any(|d| {
                        d.code == DiagCode::UnsupportedFeature
                            && d.file == "fragment.finish_statements"
                            && d.message.contains(message)
                    }),
                    "{hook}: {:?}",
                    diags.as_slice()
                );
                continue;
            }
            assert!(!diags.has_errors(), "{hook}: {:?}", diags.as_slice());
            let stage = &program.stages[&kind_stage];
            let entry = stage.functions.get(stage.entry.unwrap());
            assert!(entry.writes_storage);
            let nodes = host_exprs(stage, &entry.body);
            assert_eq!(
                nodes
                    .iter()
                    .filter(|&&id| {
                        matches!(stage.exprs.get(id).kind, HirExprKind::ImageAtomic { .. })
                    })
                    .count(),
                1
            );
            assert!(!nodes.iter().any(|&id| matches!(
                stage.exprs.get(id).kind,
                HirExprKind::Call { target: CallTarget::Builtin(builtin), .. } if builtin.is_image_atomic()
            )));
            let lowered = crate::hir::LoweredProgram {
                stages: program.stages,
                entries,
                reflection,
                used,
                const_directives: Vec::new(),
                comment_directives: Vec::new(),
                capabilities: naga::valid::Capabilities::TEXTURE_ATOMIC,
                diagnostics: Vec::new(),
            };
            let emitted = crate::emit::emit_program(lowered, &limits, &mut diags);
            if let Some(message) = expected {
                let err = emitted.expect_err(hook);
                assert!(
                    err.diagnostics.iter().any(|d| {
                        d.code == DiagCode::UnsupportedFeature
                            && d.message.contains(message)
                            && d.message.contains("Naga Statement::ImageAtomic")
                    }),
                    "{hook}: {err}"
                );
            } else {
                emitted.expect("prepared direct atomic validates in the emitter");
            }
        }
    }

    #[test]
    fn host_snippet_runtime_length_visits_indexed_block_receiver_once() {
        let mut stage = empty_stage(StageKind::Fragment);
        stage.version.number = 460;
        let float = stage.types.scalar(ScalarTy::F32);
        let array = stage.types.intern(Type::Array {
            elem: float,
            size: ArraySize::Runtime,
            stride: Some(4),
        });
        let block = stage.types.intern(Type::Struct(StructDef {
            name: Some("Data".to_owned()),
            fields: vec![StructFieldTy::plain("values", array)],
            layout: Some(LayoutRule::Std430),
            size: 0,
            align: 4,
            is_interface_block: true,
        }));
        let blocks = stage.types.intern(Type::Array {
            elem: block,
            size: ArraySize::Constant(2),
            stride: None,
        });
        HirBuilder::new(&mut stage).symbol(
            "blocks",
            blocks,
            SymbolKind::StorageBlock {
                block_name: "Data".to_owned(),
            },
            Span::SYNTHETIC,
        );
        let mut diags = DiagnosticBag::new(8);
        let roots = check_test_host_stmts(
            &mut stage,
            "int n = 0; int length = blocks[n++].values.length();",
            "test.runtime_length",
            &Limits::default(),
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        let nodes = host_exprs(&stage, &roots);
        assert_eq!(
            nodes
                .iter()
                .filter(|&&id| matches!(
                    stage.exprs.get(id).kind,
                    HirExprKind::RuntimeArrayLength { .. }
                ))
                .count(),
            1
        );
        assert_eq!(
            nodes
                .iter()
                .filter(|&&id| matches!(
                    stage.exprs.get(id).kind,
                    HirExprKind::Unary {
                        op: UnaryOp::PostInc,
                        ..
                    }
                ))
                .count(),
            1
        );
    }

    #[test]
    fn host_snippet_retains_compute_barriers() {
        let mut stage = empty_stage(StageKind::Compute);
        stage.version.number = 460;
        let mut diags = DiagnosticBag::new(8);
        let roots = check_test_host_stmts(
            &mut stage,
            "memoryBarrierBuffer(); barrier();",
            "test.barriers",
            &Limits::default(),
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_eq!(roots.len(), 2);
        for id in roots {
            assert!(matches!(stage.stmts.get(id).kind, HirStmtKind::Barrier(_)));
        }
    }

    #[test]
    fn import_type_depth_overflow_emits_diagnostic_with_span() {
        let mut stage = empty_stage(StageKind::Vertex);
        let mut deep_ty = stage.types.scalar(ScalarTy::F32);
        for _ in 0..8 {
            deep_ty = stage.types.intern(Type::Array {
                elem: deep_ty,
                size: ArraySize::Constant(2),
                stride: None,
            });
        }
        let mut dst = TypeArena::new();
        let mut cache = BTreeMap::new();
        let mut diags = DiagnosticBag::new(16);
        let span = Span::new(12, 20);
        let mapped = import_type_or_error(
            &stage.types,
            &mut dst,
            deep_ty,
            &mut cache,
            4,
            &stage,
            Some(span),
            &mut diags,
        );
        assert_eq!(*dst.get(mapped), Type::Void);
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::TypeDepthExceeded && d.span == Some(span)),
            "{:?}",
            diags.as_slice()
        );
    }
}
