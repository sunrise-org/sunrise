use std::collections::BTreeSet;

use crate::ast::{BinaryOp, ParamDir};
use crate::diag::{DiagCode, Diagnostic, DiagnosticBag, Severity};
use crate::hir::{HirExprId, HirExprKind, HirFuncId, HirStmtId, HirStmtKind, TypedStage};
use crate::hir_walk::{self, HirVisitor, HirWalkError, VisitControl, VisitOpts};
use crate::limits::Limits;
use crate::lower::hir_build::HirBuilder;
use crate::sema::const_eval::try_eval_hir_const_with_limits;
use crate::span::Span;
use crate::sym::SymbolId;
use crate::types::{ScalarTy, TypeId};

pub(crate) const DEFAULT_MAX_HANDLE_TREE_DEPTH: usize = 32;
pub(crate) const DEFAULT_MAX_DISPATCH_BRANCHES: usize = 64;
pub(crate) const DEFAULT_MAX_DIRECT_TERNARY_DEPTH: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HandleDispatchLimits {
    pub max_tree_depth: usize,
    pub max_branches: usize,
    pub max_direct_ternary_depth: usize,
    pub max_eval_steps: usize,
}

impl HandleDispatchLimits {
    pub(crate) fn from_limits(limits: &Limits) -> Self {
        // WARN(spec-reading): caps handle dispatch nesting at min(max_parse_depth, 32) and branches at min(max_monomorphizations, 64), GLSL 4.60 no rule found
        Self {
            max_tree_depth: limits.max_parse_depth.min(DEFAULT_MAX_HANDLE_TREE_DEPTH),
            max_branches: limits
                .max_monomorphizations
                .min(DEFAULT_MAX_DISPATCH_BRANCHES),
            max_direct_ternary_depth: limits.max_parse_depth.min(DEFAULT_MAX_DIRECT_TERNARY_DEPTH),
            max_eval_steps: limits.max_eval_steps,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HandleLeafRef {
    Symbol {
        sym: SymbolId,
        expr: HirExprId,
        span: Span,
    },
    Indexed {
        base: HirExprId,
        index: HirExprId,
        const_index: Option<i64>,
        expr: HirExprId,
        span: Span,
    },
    Field {
        base: HirExprId,
        field_index: u32,
        expr: HirExprId,
        span: Span,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HandleLeafResolution<L> {
    Leaf(L),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HandleTree<L> {
    Leaf(L),
    Cond {
        cond: HirExprId,
        then_branch: Box<HandleTree<L>>,
        else_branch: Box<HandleTree<L>>,
        span: Span,
    },
    Seq {
        prefix: Vec<HirExprId>,
        inner: Box<HandleTree<L>>,
        span: Span,
    },
}

impl<L> HandleTree<L> {
    pub(crate) fn as_single_leaf(&self) -> Option<&L> {
        match self {
            Self::Leaf(leaf) => Some(leaf),
            Self::Cond { .. } | Self::Seq { .. } => None,
        }
    }

    pub(crate) fn has_seq_prefix(&self) -> bool {
        match self {
            Self::Leaf(_) => false,
            Self::Cond {
                then_branch,
                else_branch,
                ..
            } => then_branch.has_seq_prefix() || else_branch.has_seq_prefix(),
            Self::Seq { prefix, inner, .. } => !prefix.is_empty() || inner.has_seq_prefix(),
        }
    }

    pub(crate) fn cond_depth(&self) -> usize {
        match self {
            Self::Leaf(_) => 0,
            Self::Cond {
                then_branch,
                else_branch,
                ..
            } => 1 + then_branch.cond_depth().max(else_branch.cond_depth()),
            Self::Seq { inner, .. } => inner.cond_depth(),
        }
    }

    pub(crate) fn leaf_count(&self) -> usize {
        match self {
            Self::Leaf(_) => 1,
            Self::Cond {
                then_branch,
                else_branch,
                ..
            } => then_branch
                .leaf_count()
                .saturating_add(else_branch.leaf_count()),
            Self::Seq { inner, .. } => inner.leaf_count(),
        }
    }

    pub(crate) fn collect_leaves<'a>(&'a self, out: &mut Vec<&'a L>) {
        match self {
            Self::Leaf(leaf) => out.push(leaf),
            Self::Cond {
                then_branch,
                else_branch,
                ..
            } => {
                then_branch.collect_leaves(out);
                else_branch.collect_leaves(out);
            }
            Self::Seq { inner, .. } => inner.collect_leaves(out),
        }
    }

    pub(crate) fn collect_conds(&self, out: &mut Vec<HirExprId>) {
        match self {
            Self::Leaf(_) => {}
            Self::Cond {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                out.push(*cond);
                then_branch.collect_conds(out);
                else_branch.collect_conds(out);
            }
            Self::Seq { inner, .. } => inner.collect_conds(out),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HandleResolveError {
    BranchLimitExceeded {
        span: Span,
        expr: HirExprId,
        max_branches: usize,
    },
    EmptySequence {
        span: Span,
        expr: HirExprId,
    },
    Walk(HirWalkError),
    UnsupportedExpr {
        span: Span,
        expr: HirExprId,
    },
    LeafRejected {
        span: Span,
        expr: HirExprId,
        message: String,
    },
}

impl HandleResolveError {
    pub(crate) fn span(&self) -> Option<Span> {
        match self {
            Self::BranchLimitExceeded { span, .. }
            | Self::EmptySequence { span, .. }
            | Self::UnsupportedExpr { span, .. }
            | Self::LeafRejected { span, .. } => Some(*span),
            Self::Walk(err) => err.to_diagnostic(None).1,
        }
    }

    pub(crate) fn diag_code(&self) -> DiagCode {
        match self {
            Self::Walk(err) => err.to_diagnostic(None).0,
            Self::BranchLimitExceeded { .. }
            | Self::EmptySequence { .. }
            | Self::UnsupportedExpr { .. }
            | Self::LeafRejected { .. } => DiagCode::UnsupportedFeature,
        }
    }

    pub(crate) fn default_message(&self, kind_label: &str) -> String {
        match self {
            Self::BranchLimitExceeded { max_branches, .. } => format!(
                "conditional {kind_label} expression exceeds maximum {max_branches} dispatch branches"
            ),
            Self::EmptySequence { .. } => {
                format!("empty sequence expression for {kind_label} handle")
            }
            Self::Walk(err) => err.to_string(),
            Self::UnsupportedExpr { .. } => {
                format!("{kind_label} expression cannot be lowered to static handles")
            }
            Self::LeafRejected { message, .. } => message.clone(),
        }
    }
    pub(crate) fn report_for_stage(
        &self,
        stage: &TypedStage,
        kind_label: &str,
        context: &str,
        fallback_span: Option<Span>,
        diags: &mut DiagnosticBag,
    ) {
        if let Self::Walk(err) = self {
            err.report_for_stage(stage, Some(context), fallback_span, diags);
        } else {
            diags.stage_error(
                stage,
                self.diag_code(),
                self.span().or(fallback_span),
                format!("{context}: {}", self.default_message(kind_label)),
            );
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HandleDispatchError {
    EmptyLeaves {
        span: Span,
    },
    BranchLimitExceeded {
        span: Span,
        max_branches: usize,
    },
    SelectorProductLimitExceeded {
        span: Span,
        max_branches: usize,
        axis_index: usize,
    },
}

impl HandleDispatchError {
    pub(crate) fn span(&self) -> Span {
        match *self {
            Self::EmptyLeaves { span }
            | Self::BranchLimitExceeded { span, .. }
            | Self::SelectorProductLimitExceeded { span, .. } => span,
        }
    }

    pub(crate) fn diag_code(&self) -> DiagCode {
        match self {
            Self::BranchLimitExceeded { .. } | Self::SelectorProductLimitExceeded { .. } => {
                DiagCode::UnsupportedFeature
            }
            Self::EmptyLeaves { .. } => DiagCode::InternalError,
        }
    }

    pub(crate) fn default_message(&self, op_desc: &str) -> String {
        match self {
            Self::EmptyLeaves { .. } => {
                format!("dispatch for {op_desc} resolved to zero handle leaves")
            }
            Self::BranchLimitExceeded { max_branches, .. }
            | Self::SelectorProductLimitExceeded { max_branches, .. } => {
                format!("conditional {op_desc} exceeds maximum {max_branches} dispatch branches")
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum DispatchBuildError<E> {
    Dispatch(HandleDispatchError),
    Leaf(E),
}

#[derive(Clone, Debug)]
pub(crate) struct FlattenedHandle<L> {
    pub selector: HirExprId,
    pub leaves: Vec<L>,
}

#[derive(Clone, Copy)]
pub(crate) struct SelectorAxis<'a, L> {
    pub sel_param: SymbolId,
    pub leaves: &'a [L],
}

pub(crate) fn resolve_handle_tree<L>(
    stage: &TypedStage,
    expr_id: HirExprId,
    limits: HandleDispatchLimits,
    resolve_leaf: &mut impl FnMut(HandleLeafRef) -> Result<HandleLeafResolution<L>, String>,
) -> Result<HandleTree<L>, HandleResolveError> {
    if limits.max_tree_depth == 0 {
        if expr_id.index() >= stage.exprs.len() {
            return Err(HandleResolveError::Walk(HirWalkError::OutOfBoundsExpr {
                id: expr_id,
            }));
        }
        return Err(HandleResolveError::Walk(HirWalkError::DepthExceeded {
            span: stage.exprs.get(expr_id).span,
        }));
    }
    let mut resolver = HandleResolver {
        resolve_leaf,
        eval_limits: Limits {
            max_eval_steps: limits.max_eval_steps,
            ..Limits::default()
        },
        max_branches: limits.max_branches,
        leaf_count: 0,
        skip_operands: 0,
        trees: Vec::new(),
        error: None,
    };
    let opts = VisitOpts {
        dedup: false,
        visit_exprs: true,
        max_depth: Some(limits.max_tree_depth - 1),
    };
    hir_walk::visit_expr_with_opts(stage, expr_id, opts, &mut resolver)
        .map_err(HandleResolveError::Walk)?;
    if let Some(err) = resolver.error {
        return Err(err);
    }
    Ok(resolver
        .trees
        .pop()
        .expect("handle traversal produces one tree"))
}

struct HandleResolver<L, F> {
    resolve_leaf: F,
    eval_limits: Limits,
    max_branches: usize,
    leaf_count: usize,
    skip_operands: usize,
    trees: Vec<HandleTree<L>>,
    error: Option<HandleResolveError>,
}

impl<L, F> HirVisitor for HandleResolver<L, F>
where
    F: FnMut(HandleLeafRef) -> Result<HandleLeafResolution<L>, String>,
{
    fn visit_expr(&mut self, stage: &TypedStage, id: HirExprId) -> VisitControl {
        if self.skip_operands > 0 {
            self.skip_operands -= 1;
            return VisitControl::SkipChildren;
        }
        let expr = stage.exprs.get(id);
        let span = expr.span;
        // WARN(spec-reading): traverses only handle result operands and retains conditions and comma prefixes in order, GLSL 4.60 §5.9
        let leaf = match &expr.kind {
            HirExprKind::Ternary { .. } => {
                self.skip_operands = 1;
                return VisitControl::Continue;
            }
            HirExprKind::Sequence(items) => {
                if items.is_empty() {
                    self.error = Some(HandleResolveError::EmptySequence { span, expr: id });
                    return VisitControl::Stop;
                }
                self.skip_operands = items.len() - 1;
                return VisitControl::Continue;
            }
            HirExprKind::Symbol(sym) => HandleLeafRef::Symbol {
                sym: *sym,
                expr: id,
                span,
            },
            HirExprKind::Index { base, index } => {
                if let Some(id) = [*base, *index]
                    .into_iter()
                    .find(|id| id.index() >= stage.exprs.len())
                {
                    self.error = Some(HandleResolveError::Walk(HirWalkError::OutOfBoundsExpr {
                        id,
                    }));
                    return VisitControl::Stop;
                }
                HandleLeafRef::Indexed {
                    base: *base,
                    index: *index,
                    const_index: try_eval_hir_const_with_limits(stage, *index, &self.eval_limits)
                        .and_then(|value| value.as_i64()),
                    expr: id,
                    span,
                }
            }
            HirExprKind::Field { base, field_index } => HandleLeafRef::Field {
                base: *base,
                field_index: *field_index,
                expr: id,
                span,
            },
            HirExprKind::Const(_)
            | HirExprKind::ZeroValue
            | HirExprKind::Coerce { .. }
            | HirExprKind::Unary { .. }
            | HirExprKind::Binary { .. }
            | HirExprKind::Assign { .. }
            | HirExprKind::Call { .. }
            | HirExprKind::Swizzle { .. }
            | HirExprKind::RuntimeArrayLength { .. }
            | HirExprKind::Compose { .. }
            | HirExprKind::SampleImage { .. }
            | HirExprKind::LoadImage { .. }
            | HirExprKind::ImageAtomic { .. }
            | HirExprKind::ImageQuery { .. } => {
                self.error = Some(HandleResolveError::UnsupportedExpr { span, expr: id });
                return VisitControl::Stop;
            }
        };
        match finish_leaf_resolution(
            (self.resolve_leaf)(leaf),
            span,
            id,
            self.max_branches,
            &mut self.leaf_count,
        ) {
            Ok(tree) => {
                self.trees.push(tree);
                VisitControl::SkipChildren
            }
            Err(err) => {
                self.error = Some(err);
                VisitControl::Stop
            }
        }
    }

    fn leave_expr(&mut self, stage: &TypedStage, id: HirExprId) -> VisitControl {
        let expr = stage.exprs.get(id);
        let span = expr.span;
        let tree = match &expr.kind {
            HirExprKind::Ternary { cond, .. } => {
                let else_branch = Box::new(self.trees.pop().expect("else handle visited"));
                let then_branch = Box::new(self.trees.pop().expect("then handle visited"));
                HandleTree::Cond {
                    cond: *cond,
                    then_branch,
                    else_branch,
                    span,
                }
            }
            HirExprKind::Sequence(items) if items.len() > 1 => HandleTree::Seq {
                prefix: items[..items.len() - 1].to_vec(),
                inner: Box::new(self.trees.pop().expect("sequence handle visited")),
                span,
            },
            HirExprKind::Sequence(_) => return VisitControl::Continue,
            HirExprKind::Symbol(_)
            | HirExprKind::Index { .. }
            | HirExprKind::Field { .. }
            | HirExprKind::Const(_)
            | HirExprKind::ZeroValue
            | HirExprKind::Coerce { .. }
            | HirExprKind::Unary { .. }
            | HirExprKind::Binary { .. }
            | HirExprKind::Assign { .. }
            | HirExprKind::Call { .. }
            | HirExprKind::Swizzle { .. }
            | HirExprKind::RuntimeArrayLength { .. }
            | HirExprKind::Compose { .. }
            | HirExprKind::SampleImage { .. }
            | HirExprKind::LoadImage { .. }
            | HirExprKind::ImageAtomic { .. }
            | HirExprKind::ImageQuery { .. } => {
                unreachable!("only sequences and ternaries are traversed")
            }
        };
        self.trees.push(tree);
        VisitControl::Continue
    }
}

fn finish_leaf_resolution<L>(
    res: Result<HandleLeafResolution<L>, String>,
    span: Span,
    expr: HirExprId,
    max_branches: usize,
    leaf_count: &mut usize,
) -> Result<HandleTree<L>, HandleResolveError> {
    match res {
        Ok(HandleLeafResolution::Leaf(leaf)) => {
            *leaf_count = leaf_count.saturating_add(1);
            if *leaf_count > max_branches {
                return Err(HandleResolveError::BranchLimitExceeded {
                    span,
                    expr,
                    max_branches,
                });
            }
            Ok(HandleTree::Leaf(leaf))
        }
        Err(message) => Err(HandleResolveError::LeafRejected {
            span,
            expr,
            message,
        }),
    }
}

/// Resolves a handle expression down to leaf `HirExprId`s for emitters operating on `&TypedStage`.
pub(crate) fn resolve_expr_handle_tree(
    stage: &TypedStage,
    expr_id: HirExprId,
    limits: HandleDispatchLimits,
) -> Result<HandleTree<HirExprId>, HandleResolveError> {
    resolve_handle_tree(stage, expr_id, limits, &mut |leaf| match leaf {
        HandleLeafRef::Symbol { expr, .. }
        | HandleLeafRef::Indexed { expr, .. }
        | HandleLeafRef::Field { expr, .. } => Ok(HandleLeafResolution::Leaf(expr)),
    })
}

/// Collects leaf handle symbols through nested ternaries, comma sequences, indexing, and field access.
pub(crate) fn collect_handle_leaf_symbols(
    stage: &TypedStage,
    expr_id: HirExprId,
    limits: HandleDispatchLimits,
) -> Result<Vec<SymbolId>, HandleResolveError> {
    let tree = resolve_expr_handle_tree(stage, expr_id, limits)?;
    let mut leaves = Vec::new();
    tree.collect_leaves(&mut leaves);
    leaves
        .into_iter()
        .map(|&id| {
            hir_walk::expr_root_symbol(stage, id)
                .map_err(HandleResolveError::Walk)?
                .ok_or_else(|| HandleResolveError::UnsupportedExpr {
                    span: stage.exprs.get(id).span,
                    expr: id,
                })
        })
        .collect()
}

pub(crate) fn flatten_handle_tree<L: Clone>(
    stage: &mut TypedStage,
    tree: &HandleTree<L>,
    limits: HandleDispatchLimits,
    span: Span,
) -> Result<FlattenedHandle<L>, HandleDispatchError> {
    flatten_handle_tree_with_insert(stage, tree, limits, span, &mut |leaves, leaf| {
        let idx = leaves.len();
        leaves.push(leaf.clone());
        idx
    })
}

pub(crate) fn flatten_handle_tree_dedup<L: Clone + PartialEq>(
    stage: &mut TypedStage,
    tree: &HandleTree<L>,
    limits: HandleDispatchLimits,
    span: Span,
) -> Result<FlattenedHandle<L>, HandleDispatchError> {
    flatten_handle_tree_with_insert(stage, tree, limits, span, &mut |leaves, leaf| match leaves
        .iter()
        .position(|existing| existing == leaf)
    {
        Some(pos) => pos,
        None => {
            let pos = leaves.len();
            leaves.push(leaf.clone());
            pos
        }
    })
}

fn flatten_handle_tree_with_insert<L: Clone>(
    stage: &mut TypedStage,
    tree: &HandleTree<L>,
    limits: HandleDispatchLimits,
    span: Span,
    insert_leaf: &mut impl FnMut(&mut Vec<L>, &L) -> usize,
) -> Result<FlattenedHandle<L>, HandleDispatchError> {
    let raw_leaves = tree.leaf_count();
    if raw_leaves == 0 {
        return Err(HandleDispatchError::EmptyLeaves { span });
    }
    if raw_leaves > limits.max_branches {
        return Err(HandleDispatchError::BranchLimitExceeded {
            span,
            max_branches: limits.max_branches,
        });
    }
    let mut leaves = Vec::with_capacity(raw_leaves);
    let selector = flatten_node(stage, tree, &mut leaves, insert_leaf);
    if leaves.is_empty() {
        return Err(HandleDispatchError::EmptyLeaves { span });
    }
    if leaves.len() > limits.max_branches {
        return Err(HandleDispatchError::BranchLimitExceeded {
            span,
            max_branches: limits.max_branches,
        });
    }
    Ok(FlattenedHandle { selector, leaves })
}

fn flatten_node<L: Clone>(
    stage: &mut TypedStage,
    tree: &HandleTree<L>,
    leaves: &mut Vec<L>,
    insert_leaf: &mut impl FnMut(&mut Vec<L>, &L) -> usize,
) -> HirExprId {
    match tree {
        HandleTree::Leaf(leaf) => {
            let idx = insert_leaf(leaves, leaf);
            HirBuilder::new(stage).const_i32(idx as i32, Span::SYNTHETIC)
        }
        HandleTree::Cond {
            cond,
            then_branch,
            else_branch,
            span,
        } => {
            let t_idx = flatten_node(stage, then_branch, leaves, insert_leaf);
            let e_idx = flatten_node(stage, else_branch, leaves, insert_leaf);
            let i32_ty = stage.types.scalar(ScalarTy::I32);
            HirBuilder::new(stage).expr(
                HirExprKind::Ternary {
                    cond: *cond,
                    then_expr: t_idx,
                    else_expr: e_idx,
                },
                i32_ty,
                *span,
            )
        }
        HandleTree::Seq {
            prefix,
            inner,
            span,
        } => {
            let inner_idx = flatten_node(stage, inner, leaves, insert_leaf);
            if prefix.is_empty() {
                return inner_idx;
            }
            let mut items = prefix.clone();
            items.push(inner_idx);
            let i32_ty = stage.types.scalar(ScalarTy::I32);
            HirBuilder::new(stage).expr(HirExprKind::Sequence(items), i32_ty, *span)
        }
    }
}

pub(crate) fn build_selector_if_chain(
    stage: &mut TypedStage,
    sel_param: SymbolId,
    mut branch_bodies: Vec<Vec<HirStmtId>>,
    span: Span,
) -> Result<Vec<HirStmtId>, HandleDispatchError> {
    let Some(mut else_body) = branch_bodies.pop() else {
        return Err(HandleDispatchError::EmptyLeaves { span });
    };
    let bool_ty = stage.types.scalar(ScalarTy::Bool);
    let mut b = HirBuilder::new(stage);
    // WARN(spec-reading): omits final equality check in selector if-else chain so the last leaf acts as the fallback arm, GLSL 4.60 no rule found
    for (idx, then_body) in branch_bodies.into_iter().enumerate().rev() {
        let sel_ref = b.sym(sel_param, span);
        let idx_lit = b.const_i32(idx as i32, span);
        let cond = b.bin(BinaryOp::Eq, sel_ref, idx_lit, bool_ty, span);
        let if_stmt = b.stmt(
            HirStmtKind::If {
                cond,
                then_body,
                else_body,
            },
            span,
        );
        else_body = vec![if_stmt];
    }
    Ok(else_body)
}

pub(crate) fn build_stmt_dispatch_body<L, E>(
    stage: &mut TypedStage,
    sel_param: SymbolId,
    leaves: &[L],
    span: Span,
    build_leaf: &mut impl FnMut(&mut TypedStage, usize, &L) -> Result<Vec<HirStmtId>, E>,
) -> Result<Vec<HirStmtId>, DispatchBuildError<E>> {
    if leaves.is_empty() {
        return Err(DispatchBuildError::Dispatch(
            HandleDispatchError::EmptyLeaves { span },
        ));
    }
    let mut branch_bodies = Vec::with_capacity(leaves.len());
    for (idx, leaf) in leaves.iter().enumerate() {
        let stmts = build_leaf(stage, idx, leaf).map_err(DispatchBuildError::Leaf)?;
        branch_bodies.push(stmts);
    }
    build_selector_if_chain(stage, sel_param, branch_bodies, span)
        .map_err(DispatchBuildError::Dispatch)
}

pub(crate) fn build_value_dispatch_body<L, E>(
    stage: &mut TypedStage,
    sel_param: SymbolId,
    leaves: &[L],
    span: Span,
    build_value: &mut impl FnMut(&mut TypedStage, usize, &L) -> Result<HirExprId, E>,
) -> Result<Vec<HirStmtId>, DispatchBuildError<E>> {
    build_stmt_dispatch_body(stage, sel_param, leaves, span, &mut |stage, idx, leaf| {
        let value = build_value(stage, idx, leaf)?;
        let ret_stmt = HirBuilder::new(stage).return_stmt(Some(value), span);
        Ok(vec![ret_stmt])
    })
}

pub(crate) fn build_multi_selector_dispatch_body<L, E>(
    stage: &mut TypedStage,
    axes: &[SelectorAxis<'_, L>],
    max_branches: usize,
    span: Span,
    build_leaf: &mut impl FnMut(&mut TypedStage, &[usize]) -> Result<Vec<HirStmtId>, E>,
) -> Result<Vec<HirStmtId>, DispatchBuildError<E>> {
    build_multi_selector_dispatch_body_in(
        stage,
        |stage| stage,
        axes,
        max_branches,
        false,
        span,
        build_leaf,
    )
}

pub(crate) fn build_multi_selector_dispatch_body_in<C, L, E>(
    context: &mut C,
    stage_of: for<'a> fn(&'a mut C) -> &'a mut TypedStage,
    axes: &[SelectorAxis<'_, L>],
    max_branches: usize,
    last_leaf_first: bool,
    span: Span,
    build_leaf: &mut impl FnMut(&mut C, &[usize]) -> Result<Vec<HirStmtId>, E>,
) -> Result<Vec<HirStmtId>, DispatchBuildError<E>> {
    let mut total_combos = 1usize;
    for (axis_index, axis) in axes.iter().enumerate() {
        if axis.leaves.is_empty() {
            return Err(DispatchBuildError::Dispatch(
                HandleDispatchError::EmptyLeaves { span },
            ));
        }
        total_combos = checked_selector_product(total_combos, axis.leaves.len(), max_branches)
            .ok_or(DispatchBuildError::Dispatch(
                HandleDispatchError::SelectorProductLimitExceeded {
                    span,
                    max_branches,
                    axis_index,
                },
            ))?;
    }
    let mut chosen = vec![0usize; axes.len()];
    let mut dispatch = MultiSelector {
        stage_of,
        axes,
        last_leaf_first,
        span,
        build_leaf,
    };
    dispatch.build(context, 0, &mut chosen)
}

fn checked_selector_product(product: usize, leaves: usize, max_branches: usize) -> Option<usize> {
    product
        .checked_mul(leaves)
        .filter(|&total| total <= max_branches)
}

struct MultiSelector<'a, 'b, C, L, F> {
    stage_of: for<'c> fn(&'c mut C) -> &'c mut TypedStage,
    axes: &'a [SelectorAxis<'b, L>],
    last_leaf_first: bool,
    span: Span,
    build_leaf: F,
}

impl<C, L, F, E> MultiSelector<'_, '_, C, L, F>
where
    F: FnMut(&mut C, &[usize]) -> Result<Vec<HirStmtId>, E>,
{
    fn build(
        &mut self,
        context: &mut C,
        mut depth: usize,
        chosen: &mut [usize],
    ) -> Result<Vec<HirStmtId>, DispatchBuildError<E>> {
        while self
            .axes
            .get(depth)
            .is_some_and(|axis| axis.leaves.len() == 1)
        {
            depth += 1;
        }
        let Some(axis) = self.axes.get(depth) else {
            return (self.build_leaf)(context, chosen).map_err(DispatchBuildError::Leaf);
        };
        let count = axis.leaves.len();
        let mut branch_bodies = Vec::with_capacity(count);
        for i in 0..count {
            chosen[depth] = if self.last_leaf_first {
                count - 1 - i
            } else {
                i
            };
            branch_bodies.push(self.build(context, depth + 1, chosen)?);
        }
        if self.last_leaf_first {
            branch_bodies.reverse();
        }
        build_selector_if_chain(
            (self.stage_of)(context),
            axis.sel_param,
            branch_bodies,
            self.span,
        )
        .map_err(DispatchBuildError::Dispatch)
    }
}

pub(crate) fn peel_handle_sequences<L>(
    mut tree: &HandleTree<L>,
    mut emit_prefix: impl FnMut(HirExprId),
) -> &HandleTree<L> {
    while let HandleTree::Seq { prefix, inner, .. } = tree {
        for &expr in prefix {
            emit_prefix(expr);
        }
        tree = inner;
    }
    tree
}

pub(crate) trait HandleBranchEmitter<L, const N: usize> {
    type Block: Default;
    type Condition;

    fn emit_prefix(&mut self, expr: HirExprId, block: &mut Self::Block);
    fn emit_condition(&mut self, expr: HirExprId, block: &mut Self::Block) -> Self::Condition;
    fn same_pure_condition(&self, first: HirExprId, second: HirExprId) -> bool;
    fn emit_if(
        &mut self,
        condition: Self::Condition,
        accept: Self::Block,
        reject: Self::Block,
        span: Span,
        block: &mut Self::Block,
    );
    fn emit_leaf(&mut self, leaves: [&L; N], block: &mut Self::Block);
}

pub(crate) fn emit_handle_branches<L, B, const N: usize>(
    trees: [&HandleTree<L>; N],
    limits: HandleDispatchLimits,
    span: Span,
    emitter: &mut B,
    block: &mut B::Block,
) -> Result<(), HandleDispatchError>
where
    B: HandleBranchEmitter<L, N>,
{
    let mut remaining = limits.max_branches;
    emit_handle_branches_inner(
        trees,
        span,
        emitter,
        block,
        &mut remaining,
        limits.max_branches,
    )
}

fn emit_handle_branches_inner<L, B, const N: usize>(
    trees: [&HandleTree<L>; N],
    span: Span,
    emitter: &mut B,
    block: &mut B::Block,
    remaining: &mut usize,
    max_branches: usize,
) -> Result<(), HandleDispatchError>
where
    B: HandleBranchEmitter<L, N>,
{
    if *remaining == 0 {
        return Err(HandleDispatchError::BranchLimitExceeded { span, max_branches });
    }
    let trees =
        trees.map(|tree| peel_handle_sequences(tree, |expr| emitter.emit_prefix(expr, block)));
    let mut first = None;
    for (axis, tree) in trees.iter().enumerate() {
        match tree {
            HandleTree::Cond { cond, .. } => {
                first.get_or_insert((axis, *cond));
            }
            HandleTree::Leaf(_) => {}
            HandleTree::Seq { .. } => unreachable!("sequence prefixes were consumed"),
        }
    }
    if let Some((first_axis, cond)) = first {
        let mut accept_trees = trees;
        let mut reject_trees = trees;
        for (axis, tree) in trees.into_iter().enumerate().skip(first_axis) {
            if let HandleTree::Cond {
                cond: other,
                then_branch,
                else_branch,
                ..
            } = tree
                && (axis == first_axis || emitter.same_pure_condition(cond, *other))
            {
                accept_trees[axis] = then_branch;
                reject_trees[axis] = else_branch;
            }
        }
        let condition = emitter.emit_condition(cond, block);
        let mut accept = B::Block::default();
        emit_handle_branches_inner(
            accept_trees,
            span,
            emitter,
            &mut accept,
            remaining,
            max_branches,
        )?;
        let mut reject = B::Block::default();
        emit_handle_branches_inner(
            reject_trees,
            span,
            emitter,
            &mut reject,
            remaining,
            max_branches,
        )?;
        emitter.emit_if(condition, accept, reject, span, block);
    } else {
        let leaves = trees.map(|tree| match tree {
            HandleTree::Leaf(leaf) => leaf,
            HandleTree::Cond { .. } | HandleTree::Seq { .. } => {
                unreachable!("only leaf nodes remain")
            }
        });
        *remaining -= 1;
        emitter.emit_leaf(leaves, block);
    }
    Ok(())
}

pub(crate) enum DispatchNamePolicy<'a> {
    RejectCollision,
    SkipCollisions {
        reserved_names: Option<&'a mut BTreeSet<String>>,
    },
}

fn alloc_dispatch_name(
    stage: &TypedStage,
    prefix: &str,
    counter: &mut usize,
    mut name_policy: DispatchNamePolicy<'_>,
    span: Span,
) -> Result<String, Diagnostic> {
    loop {
        let id = *counter;
        let next = id.checked_add(1);
        if let Some(next) = next {
            *counter = next;
        }
        let candidate = format!("{prefix}_{id}");
        let DispatchNamePolicy::SkipCollisions { reserved_names } = &mut name_policy else {
            return Ok(candidate);
        };
        let taken_in_stage = stage.functions.iter().any(|(_, f)| f.name == candidate);
        let already_reserved = reserved_names
            .as_deref_mut()
            .is_some_and(|used| !used.insert(candidate.clone()));
        if !taken_in_stage && !already_reserved {
            return Ok(candidate);
        }
        if next.is_none() {
            return Err(Diagnostic::new(
                Severity::Error,
                DiagCode::InternalError,
                Some(stage.stage),
                Some(&stage.source_map),
                Some(span),
                format!("dispatch helper name counter exhausted at `{candidate}`"),
            ));
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn register_dispatch_helper(
    stage: &mut TypedStage,
    prefix: &str,
    counter: &mut usize,
    name_policy: DispatchNamePolicy<'_>,
    params: Vec<(SymbolId, ParamDir)>,
    ret_ty: TypeId,
    body: Vec<HirStmtId>,
    writes_storage: bool,
    span: Span,
) -> Result<HirFuncId, Diagnostic> {
    let name = alloc_dispatch_name(stage, prefix, counter, name_policy, span)?;
    HirBuilder::new(stage).register_fn(name, params, ret_ty, body, writes_storage, span)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::AssignOp;
    use crate::stage::StageKind;
    use crate::sym::{ConstValue, SymbolKind};
    use crate::test_util::{add_expr_at, add_fn, add_global, add_symbol, empty_stage};
    use crate::types::{ArraySize, ImageDim, ImageFormat, SampledKind, StorageAccess, Type};

    fn make_img_ty(stage: &mut TypedStage) -> TypeId {
        stage.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Rgba8,
            access: StorageAccess::READ_WRITE,
        })
    }

    #[test]
    fn resolves_and_flattens_nested_ternary_and_sequence_with_dedup_and_keep_all() {
        let mut stage = empty_stage(StageKind::Compute);
        let bool_ty = stage.types.scalar(ScalarTy::Bool);
        let i32_ty = stage.types.scalar(ScalarTy::I32);
        let img_ty = make_img_ty(&mut stage);
        let img_a = add_global(&mut stage, "imgA", img_ty, SymbolKind::StorageImage);
        let img_b = add_global(&mut stage, "imgB", img_ty, SymbolKind::StorageImage);
        let c1 = add_symbol(&mut stage, "c1", bool_ty, SymbolKind::Local);
        let c2 = add_symbol(&mut stage, "c2", bool_ty, SymbolKind::Local);
        let side = add_symbol(&mut stage, "side", i32_ty, SymbolKind::Local);

        let mut b = HirBuilder::new(&mut stage);
        let e_c1 = b.sym(c1, Span::new(1, 2));
        let e_c2 = b.sym(c2, Span::new(2, 3));
        let e_a1 = b.sym(img_a, Span::new(3, 4));
        let e_a2 = b.sym(img_a, Span::new(4, 5));
        let e_b = b.sym(img_b, Span::new(5, 6));
        let e_side = b.sym(side, Span::new(6, 7));
        let e_one = b.const_i32(1, Span::new(7, 8));
        let e_assign = b.expr(
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: e_side,
                rhs: e_one,
            },
            i32_ty,
            Span::new(6, 8),
        );
        let e_inner = b.expr(
            HirExprKind::Ternary {
                cond: e_c2,
                then_expr: e_a2,
                else_expr: e_b,
            },
            img_ty,
            Span::new(2, 6),
        );
        let e_seq = b.expr(
            HirExprKind::Sequence(vec![e_assign, e_inner]),
            img_ty,
            Span::new(6, 9),
        );
        let e_root = b.expr(
            HirExprKind::Ternary {
                cond: e_c1,
                then_expr: e_a1,
                else_expr: e_seq,
            },
            img_ty,
            Span::new(1, 10),
        );

        let limits = HandleDispatchLimits::from_limits(&Limits::default());
        let tree = resolve_handle_tree(&stage, e_root, limits, &mut |leaf| match leaf {
            HandleLeafRef::Symbol { sym, .. } => Ok(HandleLeafResolution::Leaf(sym)),
            HandleLeafRef::Indexed { .. } | HandleLeafRef::Field { .. } => {
                Err("unexpected non-symbol".to_owned())
            }
        })
        .expect("tree should resolve");

        assert!(tree.as_single_leaf().is_none());
        assert!(tree.has_seq_prefix());
        assert_eq!(tree.cond_depth(), 2);
        assert_eq!(tree.leaf_count(), 3);
        let mut conds = Vec::new();
        tree.collect_conds(&mut conds);
        assert_eq!(conds, vec![e_c1, e_c2]);

        let keep_all = flatten_handle_tree(&mut stage, &tree, limits, Span::new(1, 10))
            .expect("flatten keep-all");
        assert_eq!(keep_all.leaves, vec![img_a, img_a, img_b]);

        let dedup = flatten_handle_tree_dedup(&mut stage, &tree, limits, Span::new(1, 10))
            .expect("flatten dedup");
        assert_eq!(dedup.leaves, vec![img_a, img_b]);

        // Verify short-circuiting and sequence structure of the deduplicated selector expression:
        // c1 ? 0 : (side = 1, c2 ? 0 : 1)
        let HirExprKind::Ternary {
            cond,
            then_expr,
            else_expr,
        } = stage.exprs.get(dedup.selector).kind
        else {
            panic!("expected outer ternary selector");
        };
        assert_eq!(cond, e_c1);
        assert_eq!(
            stage.exprs.get(then_expr).kind,
            HirExprKind::Const(ConstValue::I32(0))
        );
        let HirExprKind::Sequence(ref seq_items) = stage.exprs.get(else_expr).kind else {
            panic!("expected sequence inside else branch");
        };
        assert_eq!(seq_items.len(), 2);
        assert_eq!(seq_items[0], e_assign);
        let HirExprKind::Ternary {
            cond: inner_cond,
            then_expr: inner_then,
            else_expr: inner_else,
        } = stage.exprs.get(seq_items[1]).kind
        else {
            panic!("expected inner ternary inside sequence");
        };
        assert_eq!(inner_cond, e_c2);
        assert_eq!(
            stage.exprs.get(inner_then).kind,
            HirExprKind::Const(ConstValue::I32(0))
        );
        assert_eq!(
            stage.exprs.get(inner_else).kind,
            HirExprKind::Const(ConstValue::I32(1))
        );
    }

    #[test]
    fn resolves_constant_handle_indices_and_rejects_out_of_bounds_indices() {
        let mut stage = empty_stage(StageKind::Compute);
        let img_ty = make_img_ty(&mut stage);
        let arr_ty = stage.types.intern(Type::Array {
            elem: img_ty,
            size: ArraySize::Constant(2),
            stride: None,
        });

        let h0 = add_global(&mut stage, "arr_0", img_ty, SymbolKind::StorageImage);
        let h1 = add_global(&mut stage, "arr_1", img_ty, SymbolKind::StorageImage);
        let arr_sym = add_global(&mut stage, "arr", arr_ty, SymbolKind::StorageImage);

        let mut b = HirBuilder::new(&mut stage);
        let e_arr_c = b.sym(arr_sym, Span::new(1, 2));
        let e_const_1 = b.const_i32(1, Span::new(2, 3));
        let e_const_idx = b.index(e_arr_c, e_const_1, img_ty, Span::new(1, 3));

        let e_max = b.const_u32(u32::MAX, Span::new(3, 4));
        let e_out_of_bounds = b.index(e_arr_c, e_max, img_ty, Span::new(1, 4));

        let limits = HandleDispatchLimits::from_limits(&Limits::default());
        let elems = [h0, h1];
        let mut resolver = |leaf: HandleLeafRef| match leaf {
            HandleLeafRef::Symbol { sym, .. } => Ok(HandleLeafResolution::Leaf(sym)),
            HandleLeafRef::Indexed { const_index, .. } => match const_index {
                Some(k) if (0..elems.len() as i64).contains(&k) => {
                    Ok(HandleLeafResolution::Leaf(elems[k as usize]))
                }
                Some(_) => Err("constant handle index out of bounds".to_owned()),
                None => Err("expected constant handle index".to_owned()),
            },
            HandleLeafRef::Field { .. } => Err("unexpected field".to_owned()),
        };

        let const_tree =
            resolve_handle_tree(&stage, e_const_idx, limits, &mut resolver).expect("const index");
        assert_eq!(const_tree.as_single_leaf(), Some(&h1));

        assert!(matches!(
            resolve_handle_tree(&stage, e_out_of_bounds, limits, &mut resolver),
            Err(HandleResolveError::LeafRejected { message, .. })
                if message == "constant handle index out of bounds"
        ));
    }

    #[test]
    fn enforces_crate_limits_depth_and_branch_caps_and_avoids_name_clashes() {
        let mut stage = empty_stage(StageKind::Compute);
        let void_ty = stage.types.intern(Type::Void);
        let img_ty = make_img_ty(&mut stage);
        let img_a = add_global(&mut stage, "imgA", img_ty, SymbolKind::StorageImage);
        let img_b = add_global(&mut stage, "imgB", img_ty, SymbolKind::StorageImage);

        fn make_tree(
            stage: &mut TypedStage,
            depth: usize,
            img_ty: TypeId,
            a: SymbolId,
            b: SymbolId,
        ) -> HirExprId {
            if depth == 0 {
                return HirBuilder::new(stage).sym(a, Span::new(1, 2));
            }
            let cond = HirBuilder::new(stage).const_bool(true, Span::new(1, 2));
            let l = make_tree(stage, depth - 1, img_ty, a, b);
            let r = make_tree(stage, depth - 1, img_ty, b, a);
            HirBuilder::new(stage).expr(
                HirExprKind::Ternary {
                    cond,
                    then_expr: l,
                    else_expr: r,
                },
                img_ty,
                Span::new(1, 2),
            )
        }

        // Depth 3 => 8 leaves: exceeds max_monomorphizations = 4.
        let root_8 = make_tree(&mut stage, 3, img_ty, img_a, img_b);
        let tight = Limits {
            max_monomorphizations: 4,
            ..Limits::default()
        };
        let err = resolve_handle_tree(
            &stage,
            root_8,
            HandleDispatchLimits::from_limits(&tight),
            &mut |leaf| match leaf {
                HandleLeafRef::Symbol { sym, .. } => Ok(HandleLeafResolution::Leaf(sym)),
                HandleLeafRef::Indexed { .. } | HandleLeafRef::Field { .. } => {
                    Err("unsupported".to_owned())
                }
            },
        )
        .expect_err("8 leaves must exceed tight cap of 4");
        assert!(matches!(
            err,
            HandleResolveError::BranchLimitExceeded {
                max_branches: 4,
                ..
            }
        ));

        // Pre-populate __dispatch_0 in stage.functions to verify collision avoidance without used_names.
        let empty = HirBuilder::new(&mut stage).stmt(HirStmtKind::Empty, Span::SYNTHETIC);
        add_fn(
            &mut stage,
            "__dispatch_0",
            Vec::new(),
            void_ty,
            vec![empty],
            true,
        );
        let mut counter = 0usize;
        let name = alloc_dispatch_name(
            &stage,
            "__dispatch",
            &mut counter,
            DispatchNamePolicy::SkipCollisions {
                reserved_names: None,
            },
            Span::SYNTHETIC,
        )
        .expect("allocate unoccupied dispatch name");
        assert_eq!(name, "__dispatch_1");
    }

    #[test]
    fn collect_leaf_symbols_and_resolve_expr_handle_tree_report_errors_without_silent_fallback() {
        let mut stage = empty_stage(StageKind::Compute);
        let bool_ty = stage.types.scalar(ScalarTy::Bool);
        let img_ty = make_img_ty(&mut stage);
        let img_a = add_global(&mut stage, "imgA", img_ty, SymbolKind::StorageImage);

        // Empty sequence must error instead of silently falling through.
        let empty_seq = add_expr_at(
            &mut stage,
            HirExprKind::Sequence(Vec::new()),
            img_ty,
            Span::new(5, 6),
        );
        let limits = HandleDispatchLimits::from_limits(&Limits::default());
        assert!(matches!(
            resolve_expr_handle_tree(&stage, empty_seq, limits),
            Err(HandleResolveError::EmptySequence {
                span,
                ..
            }) if span == Span::new(5, 6)
        ));

        // Exceeding depth in collect_handle_leaf_symbols must error instead of silently truncating.
        let mut cur = HirBuilder::new(&mut stage).sym(img_a, Span::new(1, 2));
        let cond = HirBuilder::new(&mut stage).const_bool(true, Span::new(1, 2));
        for _ in 0..4 {
            cur = HirBuilder::new(&mut stage).expr(
                HirExprKind::Ternary {
                    cond,
                    then_expr: cur,
                    else_expr: cur,
                },
                img_ty,
                Span::new(1, 2),
            );
        }
        let _ = bool_ty;
        let shallow = HandleDispatchLimits {
            max_tree_depth: 3,
            ..limits
        };
        assert!(matches!(
            collect_handle_leaf_symbols(&stage, cur, shallow),
            Err(HandleResolveError::Walk(HirWalkError::DepthExceeded { .. }))
        ));
    }

    #[test]
    fn multi_selector_dispatch_enforces_cartesian_branch_cap_and_builds_nested_ifs() {
        let mut stage = empty_stage(StageKind::Compute);
        let i32_ty = stage.types.scalar(ScalarTy::I32);
        let s0 = HirBuilder::new(&mut stage).param("__sel_0", i32_ty, Span::SYNTHETIC);
        let s1 = HirBuilder::new(&mut stage).param("__sel_1", i32_ty, Span::SYNTHETIC);
        let l0 = [0u32, 1];
        let l1 = [10u32, 20, 30];
        let axes = [
            SelectorAxis {
                sel_param: s0,
                leaves: &l0,
            },
            SelectorAxis {
                sel_param: s1,
                leaves: &l1,
            },
        ];

        let mut seen = Vec::new();
        let span = Span::new(9, 10);
        let cap_err =
            build_multi_selector_dispatch_body(&mut stage, &axes, 4, span, &mut |_, chosen| {
                seen.push((l0[chosen[0]], l1[chosen[1]]));
                Ok::<_, ()>(Vec::new())
            })
            .expect_err("6 combos must exceed cap 4");
        let DispatchBuildError::Dispatch(cap_err) = cap_err else {
            panic!("expected a dispatch error");
        };
        assert_eq!(
            cap_err,
            HandleDispatchError::SelectorProductLimitExceeded {
                span,
                max_branches: 4,
                axis_index: 1,
            },
        );
        assert!(seen.is_empty());
        let stmts = build_multi_selector_dispatch_body(
            &mut stage,
            &axes,
            6,
            Span::new(9, 10),
            &mut |st, chosen| {
                seen.push((l0[chosen[0]], l1[chosen[1]]));
                let val = HirBuilder::new(st)
                    .const_i32((l0[chosen[0]] + l1[chosen[1]]) as i32, Span::SYNTHETIC);
                Ok::<_, ()>(vec![
                    HirBuilder::new(st).return_stmt(Some(val), Span::SYNTHETIC),
                ])
            },
        )
        .expect("6 combos within cap");
        assert_eq!(
            seen,
            vec![(0, 10), (0, 20), (0, 30), (1, 10), (1, 20), (1, 30)]
        );
        assert_eq!(stmts.len(), 1);
        assert!(matches!(
            stage.stmts.get(stmts[0]).kind,
            HirStmtKind::If { .. }
        ));
    }

    #[test]
    fn selector_product_rejects_integer_overflow_at_the_largest_cap() {
        assert_eq!(
            checked_selector_product(usize::MAX, 1, usize::MAX),
            Some(usize::MAX)
        );
        assert_eq!(
            checked_selector_product(usize::MAX / 2 + 1, 2, usize::MAX),
            None
        );
    }

    #[test]
    fn emitter_pairs_equal_conditions_and_keeps_prefixes_in_the_selected_arm() {
        #[derive(Debug, PartialEq, Eq)]
        enum Step {
            Eval(HirExprId),
            If(Vec<Step>, Vec<Step>),
            Leaf([u32; 2]),
        }

        struct Trace;
        impl HandleBranchEmitter<u32, 2> for Trace {
            type Block = Vec<Step>;
            type Condition = ();

            fn emit_prefix(&mut self, expr: HirExprId, block: &mut Self::Block) {
                block.push(Step::Eval(expr));
            }

            fn emit_condition(&mut self, expr: HirExprId, block: &mut Self::Block) {
                block.push(Step::Eval(expr));
            }

            fn same_pure_condition(&self, first: HirExprId, second: HirExprId) -> bool {
                first == second
            }

            fn emit_if(
                &mut self,
                (): Self::Condition,
                accept: Self::Block,
                reject: Self::Block,
                _: Span,
                block: &mut Self::Block,
            ) {
                block.push(Step::If(accept, reject));
            }

            fn emit_leaf(&mut self, leaves: [&u32; 2], block: &mut Self::Block) {
                block.push(Step::Leaf(leaves.map(|value| *value)));
            }
        }

        let mut stage = empty_stage(StageKind::Compute);
        let span = Span::new(1, 2);
        let mut b = HirBuilder::new(&mut stage);
        let cond = b.const_bool(true, span);
        let prefix = b.const_i32(7, span);
        let texture = HandleTree::Cond {
            cond,
            then_branch: Box::new(HandleTree::Seq {
                prefix: vec![prefix],
                inner: Box::new(HandleTree::Leaf(0)),
                span,
            }),
            else_branch: Box::new(HandleTree::Leaf(1)),
            span,
        };
        let sampler = HandleTree::Cond {
            cond,
            then_branch: Box::new(HandleTree::Leaf(2)),
            else_branch: Box::new(HandleTree::Leaf(3)),
            span,
        };
        let limits = HandleDispatchLimits {
            max_branches: 2,
            ..HandleDispatchLimits::from_limits(&Limits::default())
        };
        let mut trace = Vec::new();
        emit_handle_branches([&texture, &sampler], limits, span, &mut Trace, &mut trace)
            .expect("only two correlated leaf pairs");
        assert_eq!(
            trace,
            vec![
                Step::Eval(cond),
                Step::If(
                    vec![Step::Eval(prefix), Step::Leaf([0, 2])],
                    vec![Step::Leaf([1, 3])],
                ),
            ],
        );

        let limited = HandleDispatchLimits {
            max_branches: 1,
            ..limits
        };
        assert_eq!(
            emit_handle_branches(
                [&texture, &sampler],
                limited,
                span,
                &mut Trace,
                &mut Vec::new()
            ),
            Err(HandleDispatchError::BranchLimitExceeded {
                span,
                max_branches: 1
            }),
        );
    }

    #[test]
    fn resolves_param_and_field_handles_and_builds_value_dispatch_helper() {
        let mut stage = empty_stage(StageKind::Compute);
        let i32_ty = stage.types.scalar(ScalarTy::I32);
        let bool_ty = stage.types.scalar(ScalarTy::Bool);
        let img_ty = make_img_ty(&mut stage);
        let p_img = add_symbol(
            &mut stage,
            "p_img",
            img_ty,
            SymbolKind::Param { dir: ParamDir::In },
        );
        let g_struct = add_global(&mut stage, "holder", img_ty, SymbolKind::StorageImage);
        let g_field = add_global(&mut stage, "holder_img", img_ty, SymbolKind::StorageImage);
        let cond_sym = add_symbol(&mut stage, "cond", bool_ty, SymbolKind::Local);

        let mut b = HirBuilder::new(&mut stage);
        let e_cond = b.sym(cond_sym, Span::new(1, 2));
        let e_param = b.sym(p_img, Span::new(2, 3));
        let e_holder = b.sym(g_struct, Span::new(3, 4));
        let e_field = b.field(e_holder, 0, img_ty, Span::new(3, 5));
        let e_tern = b.expr(
            HirExprKind::Ternary {
                cond: e_cond,
                then_expr: e_param,
                else_expr: e_field,
            },
            img_ty,
            Span::new(1, 5),
        );

        let limits = HandleDispatchLimits::from_limits(&Limits::default());
        let tree = resolve_handle_tree(&stage, e_tern, limits, &mut |leaf| match leaf {
            HandleLeafRef::Symbol { sym, .. } => Ok(HandleLeafResolution::Leaf(sym)),
            HandleLeafRef::Field { field_index: 0, .. } => Ok(HandleLeafResolution::Leaf(g_field)),
            HandleLeafRef::Field { .. } | HandleLeafRef::Indexed { .. } => {
                Err("unsupported".to_owned())
            }
        })
        .expect("param + field ternary should resolve");
        let flat = flatten_handle_tree_dedup(&mut stage, &tree, limits, Span::new(1, 5))
            .expect("flatten param + field");
        assert_eq!(flat.leaves, vec![p_img, g_field]);

        let p_sel = HirBuilder::new(&mut stage).param("__sel", i32_ty, Span::new(1, 5));
        let body = build_value_dispatch_body(
            &mut stage,
            p_sel,
            &flat.leaves,
            Span::new(1, 5),
            &mut |st, idx, _| {
                Ok::<_, ()>(HirBuilder::new(st).const_i32(idx as i32, Span::new(1, 5)))
            },
        )
        .expect("build value dispatch body");
        let mut counter = 0usize;
        let fid = register_dispatch_helper(
            &mut stage,
            "__val_dispatch",
            &mut counter,
            DispatchNamePolicy::SkipCollisions {
                reserved_names: None,
            },
            vec![(p_sel, ParamDir::In)],
            i32_ty,
            body,
            false,
            Span::new(1, 5),
        )
        .expect("register dispatch helper");
        assert_eq!(stage.functions.get(fid).name, "__val_dispatch_0");
    }

    #[test]
    fn dispatch_registration_rejects_or_skips_collisions_according_to_policy() {
        let mut stage = empty_stage(StageKind::Compute);
        let void_ty = stage.types.intern(Type::Void);
        let span = Span::new(5, 9);
        add_fn(
            &mut stage,
            "__dispatch_0",
            Vec::new(),
            void_ty,
            Vec::new(),
            true,
        );

        let mut sampler_counter = 0;
        let err = register_dispatch_helper(
            &mut stage,
            "__dispatch",
            &mut sampler_counter,
            DispatchNamePolicy::RejectCollision,
            Vec::new(),
            void_ty,
            Vec::new(),
            false,
            span,
        )
        .expect_err("sampler dispatch rejects its first candidate");
        assert_eq!(sampler_counter, 1);
        assert_eq!(err.code, DiagCode::InternalError);
        assert_eq!(err.span, Some(span));
        assert_eq!(
            err.message,
            "helper function `__dispatch_0` clashes with an existing function"
        );

        let mut image_counter = 0;
        let mut used = BTreeSet::from(["__dispatch_1".to_owned()]);
        let id = register_dispatch_helper(
            &mut stage,
            "__dispatch",
            &mut image_counter,
            DispatchNamePolicy::SkipCollisions {
                reserved_names: Some(&mut used),
            },
            Vec::new(),
            void_ty,
            Vec::new(),
            true,
            span,
        )
        .expect("image dispatch skips both stage and reserved names");
        let helper = stage.functions.get(id);
        assert_eq!(helper.name, "__dispatch_2");
        assert!(helper.reachable && helper.writes_storage);
        assert_eq!(image_counter, 3);
        assert_eq!(
            used,
            BTreeSet::from(["__dispatch_0", "__dispatch_1", "__dispatch_2"].map(str::to_owned))
        );
    }

    #[test]
    fn dispatch_registration_diagnoses_occupied_final_counter() {
        let mut stage = empty_stage(StageKind::Compute);
        let void_ty = stage.types.intern(Type::Void);
        let span = Span::new(5, 9);
        let mut counter = usize::MAX;
        let mut used = BTreeSet::from([format!("__dispatch_{counter}")]);
        let err = register_dispatch_helper(
            &mut stage,
            "__dispatch",
            &mut counter,
            DispatchNamePolicy::SkipCollisions {
                reserved_names: Some(&mut used),
            },
            Vec::new(),
            void_ty,
            Vec::new(),
            false,
            span,
        )
        .expect_err("image dispatch cannot advance beyond an occupied final candidate");
        assert_eq!(counter, usize::MAX);
        assert_eq!(err.code, DiagCode::InternalError);
        assert_eq!(err.span, Some(span));
        assert!(stage.functions.is_empty());
    }
}
