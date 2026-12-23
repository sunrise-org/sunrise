use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::fmt;
use std::ops::ControlFlow;

use crate::arena::Arena;
use crate::ast::{ParamDir, UnaryOp};
use crate::diag::{DiagCode, DiagnosticBag};
use crate::hir::{
    CallTarget, HirExpr, HirExprId, HirExprKind, HirFuncId, HirStmt, HirStmtId, HirStmtKind,
    ImageAtomicOp, ImageAtomicOperands, ImageCoordCapture, ImageQueryKind, SampleLod, SwitchArm,
    TypedStage,
};
use crate::span::Span;
use crate::sym::{BuiltinFn, ConstValue, Symbol, SymbolId, SymbolKind};
use crate::types::TypeId;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HirWalkError {
    DepthExceeded { span: Span },
    Cycle { span: Span },
    OutOfBoundsExpr { id: HirExprId },
    OutOfBoundsStmt { id: HirStmtId },
    OutOfBoundsFunc { id: HirFuncId },
    OutOfBoundsSymbol { id: SymbolId },
    HookFailed,
}

impl fmt::Display for HirWalkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DepthExceeded { .. } => write!(f, "HIR traversal nesting depth exceeded"),
            Self::Cycle { .. } => write!(f, "cycle detected in HIR graph"),
            Self::OutOfBoundsExpr { id } => {
                write!(f, "expression handle {} is out of bounds", id.raw())
            }
            Self::OutOfBoundsStmt { id } => {
                write!(f, "statement handle {} is out of bounds", id.raw())
            }
            Self::OutOfBoundsFunc { id } => {
                write!(f, "function handle {} is out of bounds", id.raw())
            }
            Self::OutOfBoundsSymbol { id } => {
                write!(f, "symbol handle {} is out of bounds", id.raw())
            }
            Self::HookFailed => write!(f, "HIR clone hook failed"),
        }
    }
}

impl HirWalkError {
    pub(crate) fn to_diagnostic(&self, pass: Option<&str>) -> (DiagCode, Option<Span>, String) {
        // WARN(spec-reading): maps DepthExceeded to ParseDepthExceeded, all other walk errors to InternalError, and normalizes synthetic spans to None, GLSL 4.60 no rule found
        let (code, span) = match self {
            Self::DepthExceeded { span } => (
                DiagCode::ParseDepthExceeded,
                (!span.is_synthetic()).then_some(*span),
            ),
            Self::Cycle { span } => (
                DiagCode::InternalError,
                (!span.is_synthetic()).then_some(*span),
            ),
            Self::OutOfBoundsExpr { .. }
            | Self::OutOfBoundsStmt { .. }
            | Self::OutOfBoundsFunc { .. }
            | Self::OutOfBoundsSymbol { .. }
            | Self::HookFailed => (DiagCode::InternalError, None),
        };
        let message = match (self, pass) {
            (Self::DepthExceeded { .. }, Some(pass)) => {
                format!("nesting depth exceeded during {pass}")
            }
            (_, Some(pass)) => format!("{pass}: {self}"),
            (_, None) => self.to_string(),
        };
        (code, span, message)
    }

    pub(crate) fn report_for_stage(
        &self,
        stage: &TypedStage,
        pass: Option<&str>,
        fallback_span: Option<Span>,
        diags: &mut DiagnosticBag,
    ) {
        // WARN(spec-reading): deduplicates repeated ParseDepthExceeded diagnostics per stage via DiagnosticBag, GLSL 4.60 no rule found
        if matches!(self, Self::DepthExceeded { .. })
            && diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::ParseDepthExceeded && d.stage == Some(stage.stage))
        {
            return;
        }
        let (code, span, message) = self.to_diagnostic(pass);
        let effective_span = span.or_else(|| fallback_span.filter(|s| !s.is_synthetic()));
        diags.stage_error(stage, code, effective_span, message);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VisitControl {
    Continue,
    SkipChildren,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VisitOpts {
    pub dedup: bool,
    pub visit_exprs: bool,
    pub max_depth: Option<usize>,
}

impl Default for VisitOpts {
    fn default() -> Self {
        // WARN(spec-reading): deduplicates shared HIR DAG nodes by default without imposing a depth cap, GLSL 4.60 no rule found
        Self {
            dedup: true,
            visit_exprs: true,
            max_depth: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReachableRoots {
    FlaggedOnly,
    FlaggedOrEntry,
    LiveFromEntryOrFallback,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlockMemberExpand {
    None,
    UniformAndStorage,
    Interface,
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SymbolCollectOpts {
    pub roots: ReachableRoots,
    pub expand_block_members: BlockMemberExpand,
    pub include_global_inits: bool,
}

impl Default for SymbolCollectOpts {
    fn default() -> Self {
        // WARN(spec-reading): defaults symbol collection to live entry reachability, global inits, and all block-member expansion, GLSL 4.60 no rule found
        Self {
            roots: ReachableRoots::LiveFromEntryOrFallback,
            expand_block_members: BlockMemberExpand::All,
            include_global_inits: true,
        }
    }
}

macro_rules! walk_image_address_children {
    ($visit:expr, $image:expr, $capture:expr, $position:expr, $layer:expr, $sample:expr) => {
        $visit($image)?;
        if let Some(ImageCoordCapture { value, .. }) = $capture {
            $visit(value)?;
        }
        $visit($position)?;
        if let Some(e) = $layer {
            $visit(e)?;
        }
        if let Some(e) = $sample {
            $visit(e)?;
        }
    };
}

macro_rules! walk_expr_children_impl {
    ($kind:expr, $iter:ident, $visit:expr) => {
        match $kind {
            HirExprKind::Const(_) | HirExprKind::ZeroValue | HirExprKind::Symbol(_) => {}
            HirExprKind::Coerce { expr, kind: _ } => {
                $visit(expr)?;
            }
            HirExprKind::Unary { op: _, operand } => {
                $visit(operand)?;
            }
            HirExprKind::Binary { op: _, lhs, rhs } => {
                $visit(lhs)?;
                $visit(rhs)?;
            }
            HirExprKind::Assign { op: _, lhs, rhs } => {
                $visit(lhs)?;
                $visit(rhs)?;
            }
            HirExprKind::Ternary {
                cond,
                then_expr,
                else_expr,
            } => {
                $visit(cond)?;
                $visit(then_expr)?;
                $visit(else_expr)?;
            }
            HirExprKind::Call { target: _, args } => {
                for arg in args.$iter() {
                    $visit(arg)?;
                }
            }
            HirExprKind::Index { base, index } => {
                $visit(base)?;
                $visit(index)?;
            }
            HirExprKind::Field {
                base,
                field_index: _,
            } => {
                $visit(base)?;
            }
            HirExprKind::Swizzle {
                base,
                indices: _,
                len: _,
            } => {
                $visit(base)?;
            }
            HirExprKind::RuntimeArrayLength { array } => {
                $visit(array)?;
            }
            HirExprKind::Compose { ty: _, components } => {
                for comp in components.$iter() {
                    $visit(comp)?;
                }
            }
            HirExprKind::Sequence(items) => {
                for item in items.$iter() {
                    $visit(item)?;
                }
            }
            HirExprKind::SampleImage {
                texture,
                sampler,
                coord,
                array_index,
                offset,
                lod,
                depth_ref,
                gather_component: _,
                clamp_to_edge: _,
            } => {
                $visit(texture)?;
                $visit(sampler)?;
                $visit(coord)?;
                if let Some(e) = array_index {
                    $visit(e)?;
                }
                if let Some(e) = offset {
                    $visit(e)?;
                }
                // WARN(spec-reading): visits SampleImage lod operands before depth_ref in struct-field order, GLSL 4.60 no rule found
                match lod {
                    SampleLod::Auto | SampleLod::Zero => {}
                    SampleLod::Exact(e) | SampleLod::Bias(e) => {
                        $visit(e)?;
                    }
                    SampleLod::Gradient { ddx, ddy } => {
                        $visit(ddx)?;
                        $visit(ddy)?;
                    }
                }
                if let Some(e) = depth_ref {
                    $visit(e)?;
                }
            }
            HirExprKind::LoadImage {
                image,
                coord,
                array_index,
                sample,
                level,
                coord_capture,
            } => {
                walk_image_address_children!($visit, image, coord_capture, coord, array_index, sample);
                if let Some(e) = level {
                    $visit(e)?;
                }
            }
            HirExprKind::ImageAtomic {
                op,
                operands: ImageAtomicOperands {
                    image,
                    position,
                    array_index,
                    sample,
                    coord_capture,
                },
                value,
            } => {
                walk_image_address_children!($visit, image, coord_capture, position, array_index, sample);
                match op {
                    ImageAtomicOp::CompSwap { compare } => {
                        $visit(compare)?;
                    }
                    ImageAtomicOp::Add
                    | ImageAtomicOp::Min
                    | ImageAtomicOp::Max
                    | ImageAtomicOp::And
                    | ImageAtomicOp::Or
                    | ImageAtomicOp::Xor
                    | ImageAtomicOp::Exchange => {}
                }
                $visit(value)?;
            }
            HirExprKind::ImageQuery { image, query } => {
                $visit(image)?;
                match query {
                    ImageQueryKind::Size { level } => {
                        if let Some(e) = level {
                            $visit(e)?;
                        }
                    }
                    ImageQueryKind::NumLevels
                    | ImageQueryKind::NumLayers
                    | ImageQueryKind::NumSamples => {}
                }
            }
        }
    };
}

macro_rules! walk_stmt_children_impl {
    ($kind:expr, $iter:ident, $ctx:expr, $on_expr:expr, $on_stmt_list:expr) => {
        match $kind {
            HirStmtKind::Empty
            | HirStmtKind::Break
            | HirStmtKind::Continue
            | HirStmtKind::Discard
            | HirStmtKind::Barrier(_)
            | HirStmtKind::EmitVertex { stream: _ }
            | HirStmtKind::EndPrimitive { stream: _ } => {}
            HirStmtKind::LocalDecl { symbol: _, init } => {
                if let Some(e) = init {
                    ($on_expr)($ctx, e)?;
                }
            }
            HirStmtKind::Expr(e) => {
                ($on_expr)($ctx, e)?;
            }
            HirStmtKind::Block(stmts) => {
                ($on_stmt_list)($ctx, stmts)?;
            }
            HirStmtKind::If {
                cond,
                then_body,
                else_body,
            } => {
                ($on_expr)($ctx, cond)?;
                ($on_stmt_list)($ctx, then_body)?;
                ($on_stmt_list)($ctx, else_body)?;
            }
            HirStmtKind::Switch { selector, arms } => {
                ($on_expr)($ctx, selector)?;
                for SwitchArm {
                    value: _,
                    body,
                    fall_through: _,
                    span: _,
                } in arms.$iter()
                {
                    ($on_stmt_list)($ctx, body)?;
                }
            }
            HirStmtKind::Loop {
                init,
                cond,
                post_test: _,
                body,
                continuing,
            } => {
                // WARN(spec-reading): visits Loop children as init, cond, body, continuing even when post_test is true, GLSL 4.60 §6.3
                ($on_stmt_list)($ctx, init)?;
                if let Some(c) = cond {
                    ($on_expr)($ctx, c)?;
                }
                ($on_stmt_list)($ctx, body)?;
                ($on_stmt_list)($ctx, continuing)?;
            }
            HirStmtKind::Return(val) => {
                if let Some(e) = val {
                    ($on_expr)($ctx, e)?;
                }
            }
            HirStmtKind::ImageStore {
                image,
                coord,
                array_index,
                value,
            } => {
                ($on_expr)($ctx, image)?;
                ($on_expr)($ctx, coord)?;
                if let Some(a) = array_index {
                    ($on_expr)($ctx, a)?;
                }
                ($on_expr)($ctx, value)?;
            }
        }
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HirStmtChild {
    Expr(HirExprId),
    Stmt(HirStmtId),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HirStmtChildMut<'a> {
    Expr(&'a mut HirExprId),
    Stmt(&'a mut HirStmtId),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HirStmtPartMut<'a> {
    Expr(&'a mut HirExprId),
    StmtList(&'a mut Vec<HirStmtId>),
}

pub(crate) fn for_each_expr_child(kind: &HirExprKind, f: &mut impl FnMut(HirExprId)) {
    let mut visit = |id: &HirExprId| -> Result<(), Infallible> {
        f(*id);
        Ok(())
    };
    let res: Result<(), Infallible> = (|| {
        walk_expr_children_impl!(kind, iter, visit);
        Ok(())
    })();
    match res {
        Ok(()) => {}
        Err(never) => match never {},
    }
}

pub(crate) fn for_each_stmt_child_item<F: FnMut(HirStmtChild)>(kind: &HirStmtKind, f: &mut F) {
    let res: Result<(), Infallible> = (|| {
        walk_stmt_children_impl!(
            kind,
            iter,
            f,
            |cb: &mut F, id: &HirExprId| -> Result<(), Infallible> {
                cb(HirStmtChild::Expr(*id));
                Ok(())
            },
            |cb: &mut F, list: &Vec<HirStmtId>| -> Result<(), Infallible> {
                for &id in list {
                    cb(HirStmtChild::Stmt(id));
                }
                Ok(())
            }
        );
        Ok(())
    })();
    match res {
        Ok(()) => {}
        Err(never) => match never {},
    }
}

pub(crate) fn try_map_expr_children<E>(
    kind: &mut HirExprKind,
    f: &mut impl FnMut(HirExprId) -> Result<HirExprId, E>,
) -> Result<(), E> {
    let mut visit = |id: &mut HirExprId| -> Result<(), E> {
        *id = f(*id)?;
        Ok(())
    };
    walk_expr_children_impl!(kind, iter_mut, visit);
    Ok(())
}

pub(crate) fn map_expr_children(
    kind: &mut HirExprKind,
    f: &mut impl FnMut(HirExprId) -> HirExprId,
) {
    let res = try_map_expr_children::<Infallible>(kind, &mut |id| Ok(f(id)));
    match res {
        Ok(()) => {}
        Err(never) => match never {},
    }
}

pub(crate) fn try_map_stmt_parts<E>(
    kind: &mut HirStmtKind,
    f: &mut impl FnMut(HirStmtPartMut<'_>) -> Result<(), E>,
) -> Result<(), E> {
    fn inner<E, F: FnMut(HirStmtPartMut<'_>) -> Result<(), E>>(
        kind: &mut HirStmtKind,
        f: &mut F,
    ) -> Result<(), E> {
        walk_stmt_children_impl!(
            kind,
            iter_mut,
            f,
            |cb: &mut F, id: &mut HirExprId| -> Result<(), E> { cb(HirStmtPartMut::Expr(id)) },
            |cb: &mut F, list: &mut Vec<HirStmtId>| -> Result<(), E> {
                cb(HirStmtPartMut::StmtList(list))
            }
        );
        Ok(())
    }
    inner(kind, f)
}

pub(crate) fn map_stmt_parts(kind: &mut HirStmtKind, f: &mut impl FnMut(HirStmtPartMut<'_>)) {
    let res = try_map_stmt_parts::<Infallible>(kind, &mut |part: HirStmtPartMut<'_>| {
        f(part);
        Ok(())
    });
    match res {
        Ok(()) => {}
        Err(never) => match never {},
    }
}

pub(crate) fn try_map_stmt_child_items<E>(
    kind: &mut HirStmtKind,
    f: &mut impl FnMut(HirStmtChildMut<'_>) -> Result<(), E>,
) -> Result<(), E> {
    try_map_stmt_parts(kind, &mut |part: HirStmtPartMut<'_>| match part {
        HirStmtPartMut::Expr(id) => f(HirStmtChildMut::Expr(id)),
        HirStmtPartMut::StmtList(list) => {
            for id in list.iter_mut() {
                f(HirStmtChildMut::Stmt(id))?;
            }
            Ok(())
        }
    })
}

pub(crate) fn map_stmt_child_items(
    kind: &mut HirStmtKind,
    f: &mut impl FnMut(HirStmtChildMut<'_>),
) {
    let res = try_map_stmt_child_items::<Infallible>(kind, &mut |child: HirStmtChildMut<'_>| {
        f(child);
        Ok(())
    });
    match res {
        Ok(()) => {}
        Err(never) => match never {},
    }
}

pub(crate) fn map_stmt_children(
    kind: &mut HirStmtKind,
    on_expr: &mut impl FnMut(HirExprId) -> HirExprId,
    on_stmt: &mut impl FnMut(HirStmtId) -> HirStmtId,
) {
    map_stmt_child_items(kind, &mut |child: HirStmtChildMut<'_>| match child {
        HirStmtChildMut::Expr(id) => *id = on_expr(*id),
        HirStmtChildMut::Stmt(id) => *id = on_stmt(*id),
    });
}

pub(crate) trait HirVisitor {
    fn visit_stmt(&mut self, _stage: &TypedStage, _id: HirStmtId) -> VisitControl {
        VisitControl::Continue
    }

    fn leave_stmt(&mut self, _stage: &TypedStage, _id: HirStmtId) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_expr(&mut self, _stage: &TypedStage, _id: HirExprId) -> VisitControl {
        VisitControl::Continue
    }

    fn leave_expr(&mut self, _stage: &TypedStage, _id: HirExprId) -> VisitControl {
        VisitControl::Continue
    }
}

#[derive(Clone, Copy)]
enum VisitWork {
    EnterStmt(HirStmtId, usize),
    LeaveStmt(HirStmtId),
    EnterExpr(HirExprId, usize),
    LeaveExpr(HirExprId),
}

fn check_node_enter<Id: Ord + Copy>(
    id: Id,
    span: Span,
    depth: usize,
    max_depth: Option<usize>,
    dedup: bool,
    active: &BTreeSet<Id>,
    visited: &mut BTreeSet<Id>,
) -> Result<bool, HirWalkError> {
    // WARN(spec-reading): enforces explicit depth cap without silent truncation and checks active-stack cycles before dedup skip, GLSL 4.60 no rule found
    if max_depth.is_some_and(|max| depth > max) {
        return Err(HirWalkError::DepthExceeded { span });
    }
    if active.contains(&id) {
        return Err(HirWalkError::Cycle { span });
    }
    if dedup && !visited.insert(id) {
        return Ok(false);
    }
    Ok(true)
}

fn run_visitor(
    stage: &TypedStage,
    stmts: &[HirStmtId],
    exprs: &[HirExprId],
    opts: VisitOpts,
    visitor: &mut impl HirVisitor,
) -> Result<(), HirWalkError> {
    let mut stack = Vec::with_capacity(stmts.len() + exprs.len());
    if opts.visit_exprs {
        for &e in exprs.iter().rev() {
            stack.push(VisitWork::EnterExpr(e, 0));
        }
    }
    for &s in stmts.iter().rev() {
        stack.push(VisitWork::EnterStmt(s, 0));
    }

    let mut visited_stmts = BTreeSet::new();
    let mut visited_exprs = BTreeSet::new();
    let mut active_stmts = BTreeSet::new();
    let mut active_exprs = BTreeSet::new();
    let mut child_buf = Vec::new();

    while let Some(item) = stack.pop() {
        match item {
            VisitWork::EnterStmt(id, depth) => {
                if id.index() >= stage.stmts.len() {
                    return Err(HirWalkError::OutOfBoundsStmt { id });
                }
                let stmt = stage.stmts.get(id);
                if !check_node_enter(
                    id,
                    stmt.span,
                    depth,
                    opts.max_depth,
                    opts.dedup,
                    &active_stmts,
                    &mut visited_stmts,
                )? {
                    continue;
                }
                match visitor.visit_stmt(stage, id) {
                    VisitControl::Stop => return Ok(()),
                    VisitControl::SkipChildren => {}
                    VisitControl::Continue => {
                        active_stmts.insert(id);
                        stack.push(VisitWork::LeaveStmt(id));
                        child_buf.clear();
                        let next_depth = depth + 1;
                        for_each_stmt_child_item(&stmt.kind, &mut |child| match child {
                            HirStmtChild::Expr(e) => {
                                if opts.visit_exprs {
                                    child_buf.push(VisitWork::EnterExpr(e, next_depth));
                                }
                            }
                            HirStmtChild::Stmt(s) => {
                                child_buf.push(VisitWork::EnterStmt(s, next_depth));
                            }
                        });
                        stack.extend(child_buf.drain(..).rev());
                    }
                }
            }
            VisitWork::LeaveStmt(id) => {
                active_stmts.remove(&id);
                if visitor.leave_stmt(stage, id) == VisitControl::Stop {
                    return Ok(());
                }
            }
            VisitWork::EnterExpr(id, depth) => {
                if id.index() >= stage.exprs.len() {
                    return Err(HirWalkError::OutOfBoundsExpr { id });
                }
                let expr = stage.exprs.get(id);
                if !check_node_enter(
                    id,
                    expr.span,
                    depth,
                    opts.max_depth,
                    opts.dedup,
                    &active_exprs,
                    &mut visited_exprs,
                )? {
                    continue;
                }
                match visitor.visit_expr(stage, id) {
                    VisitControl::Stop => return Ok(()),
                    VisitControl::SkipChildren => {}
                    VisitControl::Continue => {
                        active_exprs.insert(id);
                        stack.push(VisitWork::LeaveExpr(id));
                        child_buf.clear();
                        let next_depth = depth + 1;
                        for_each_expr_child(&expr.kind, &mut |e| {
                            child_buf.push(VisitWork::EnterExpr(e, next_depth));
                        });
                        stack.extend(child_buf.drain(..).rev());
                    }
                }
            }
            VisitWork::LeaveExpr(id) => {
                active_exprs.remove(&id);
                if visitor.leave_expr(stage, id) == VisitControl::Stop {
                    return Ok(());
                }
            }
        }
    }

    Ok(())
}

pub(crate) fn visit_stmts(
    stage: &TypedStage,
    roots: &[HirStmtId],
    visitor: &mut impl HirVisitor,
) -> Result<(), HirWalkError> {
    visit_stmts_with_opts(stage, roots, VisitOpts::default(), visitor)
}

pub(crate) fn visit_stmts_with_opts(
    stage: &TypedStage,
    roots: &[HirStmtId],
    opts: VisitOpts,
    visitor: &mut impl HirVisitor,
) -> Result<(), HirWalkError> {
    run_visitor(stage, roots, &[], opts, visitor)
}

pub(crate) fn visit_expr(
    stage: &TypedStage,
    root: HirExprId,
    visitor: &mut impl HirVisitor,
) -> Result<(), HirWalkError> {
    visit_expr_with_opts(stage, root, VisitOpts::default(), visitor)
}

pub(crate) fn visit_expr_with_opts(
    stage: &TypedStage,
    root: HirExprId,
    opts: VisitOpts,
    visitor: &mut impl HirVisitor,
) -> Result<(), HirWalkError> {
    run_visitor(stage, &[], &[root], opts, visitor)
}

pub(crate) fn resolve_reachable_func_ids(
    stage: &TypedStage,
    roots: ReachableRoots,
    include_global_inits: bool,
) -> Result<BTreeSet<HirFuncId>, HirWalkError> {
    // WARN(spec-reading): resolves reachable function roots by ReachableRoots mode and falls back to flagged or all functions when entry is absent, GLSL 4.60 §6.1
    match roots {
        ReachableRoots::FlaggedOnly => Ok(stage
            .functions
            .iter()
            .filter_map(|(fid, f)| f.reachable.then_some(fid))
            .collect()),
        ReachableRoots::FlaggedOrEntry => Ok(stage
            .functions
            .iter()
            .filter_map(|(fid, f)| (f.reachable || stage.entry == Some(fid)).then_some(fid))
            .collect()),
        ReachableRoots::LiveFromEntryOrFallback => {
            if let Some(entry_id) = stage.entry {
                collect_reachable_functions_with_opts(stage, entry_id, include_global_inits)
            } else {
                let any_marked = stage.functions.iter().any(|(_, f)| f.reachable);
                Ok(stage
                    .functions
                    .iter()
                    .filter_map(|(fid, f)| (!any_marked || f.reachable).then_some(fid))
                    .collect())
            }
        }
    }
}

pub(crate) fn visit_reachable_functions_with_opts(
    stage: &TypedStage,
    roots: ReachableRoots,
    opts: VisitOpts,
    visitor: &mut impl HirVisitor,
) -> Result<(), HirWalkError> {
    let func_ids = resolve_reachable_func_ids(stage, roots, true)?;
    visit_functions_with_opts(stage, func_ids, true, opts, visitor)
}

fn visit_functions_with_opts(
    stage: &TypedStage,
    func_ids: impl IntoIterator<Item = HirFuncId>,
    include_global_inits: bool,
    opts: VisitOpts,
    visitor: &mut impl HirVisitor,
) -> Result<(), HirWalkError> {
    let mut stmts = Vec::new();
    for fid in func_ids {
        if fid.index() >= stage.functions.len() {
            return Err(HirWalkError::OutOfBoundsFunc { id: fid });
        }
        stmts.extend(stage.functions.get(fid).body.iter().copied());
    }
    let exprs: Vec<HirExprId> = if include_global_inits {
        stage.global_inits.iter().map(|&(_, e)| e).collect()
    } else {
        Vec::new()
    };
    run_visitor(stage, &stmts, &exprs, opts, visitor)
}

pub(crate) fn collect_callees_with_opts(
    stage: &TypedStage,
    stmts: &[HirStmtId],
    exprs: &[HirExprId],
) -> Result<BTreeSet<HirFuncId>, HirWalkError> {
    #[derive(Default)]
    struct CalleeCollector(BTreeSet<HirFuncId>);

    impl HirVisitor for CalleeCollector {
        fn visit_expr(&mut self, stage: &TypedStage, id: HirExprId) -> VisitControl {
            let expr = stage.exprs.get(id);
            if let HirExprKind::Call { target, .. } = &expr.kind {
                // WARN(spec-reading): collects direct function IDs from user calls, GLSL 4.60 no rule found
                match target {
                    CallTarget::User(callee) => {
                        self.0.insert(*callee);
                    }
                    // WARN(spec-reading): excludes built-ins and constructors from direct user callee collection, GLSL 4.60 no rule found
                    CallTarget::Builtin(_) | CallTarget::TypeCtor(_) => {}
                }
            }
            VisitControl::Continue
        }
    }

    let mut collector = CalleeCollector::default();
    run_visitor(stage, stmts, exprs, VisitOpts::default(), &mut collector)?;
    Ok(collector.0)
}

pub(crate) fn collect_reachable_functions_with_opts(
    stage: &TypedStage,
    entry: HirFuncId,
    include_global_inits: bool,
) -> Result<BTreeSet<HirFuncId>, HirWalkError> {
    close_reachable_func_ids(
        stage.functions.len(),
        Some(entry),
        || {
            // WARN(spec-reading): includes global_inits in call-graph reachability from entry when requested, GLSL 4.60 §6.1
            if include_global_inits && !stage.global_inits.is_empty() {
                let init_exprs: Vec<HirExprId> =
                    stage.global_inits.iter().map(|&(_, e)| e).collect();
                collect_callees_with_opts(stage, &[], &init_exprs)
            } else {
                Ok(BTreeSet::new())
            }
        },
        |id| collect_callees_with_opts(stage, &stage.functions.get(id).body, &[]),
        Err,
    )
}

pub(crate) fn close_reachable_func_ids<R, E>(
    function_count: usize,
    entry: Option<HirFuncId>,
    roots: impl FnOnce() -> Result<R, HirWalkError>,
    mut outgoing: impl FnMut(HirFuncId) -> Result<E, HirWalkError>,
    mut invalid: impl FnMut(HirWalkError) -> Result<(), HirWalkError>,
) -> Result<BTreeSet<HirFuncId>, HirWalkError>
where
    R: IntoIterator<Item = HirFuncId>,
    E: IntoIterator<Item = HirFuncId>,
{
    let mut visited = BTreeSet::new();
    let mut invalid_ids = BTreeSet::new();
    let mut worklist = Vec::new();
    let mut enqueue = |id: HirFuncId, worklist: &mut Vec<HirFuncId>| -> Result<(), HirWalkError> {
        if id.index() < function_count {
            if visited.insert(id) {
                worklist.push(id);
            }
        } else if invalid_ids.insert(id) {
            invalid(HirWalkError::OutOfBoundsFunc { id })?;
        }
        Ok(())
    };

    if let Some(id) = entry {
        enqueue(id, &mut worklist)?;
    }
    for id in roots()? {
        enqueue(id, &mut worklist)?;
    }
    while let Some(fid) = worklist.pop() {
        for id in outgoing(fid)? {
            enqueue(id, &mut worklist)?;
        }
    }

    Ok(visited)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FunctionDfsEvent<E> {
    InvalidRoot { root: HirFuncId },
    InvalidEdge { caller: HirFuncId, edge: E },
    BackEdge { caller: HirFuncId, edge: E },
    Finished { function: HirFuncId },
}

pub(crate) fn walk_function_graph_dfs<'a, E: Copy + 'a>(
    function_count: usize,
    roots: impl IntoIterator<Item = HirFuncId>,
    mut edges_for: impl FnMut(HirFuncId) -> &'a [E],
    callee_of: impl Fn(E) -> HirFuncId,
    mut on_event: impl FnMut(FunctionDfsEvent<E>) -> ControlFlow<()>,
) -> ControlFlow<()> {
    #[derive(Clone, Copy)]
    enum State {
        White,
        Gray,
        Black,
    }

    let mut states = vec![State::White; function_count];
    let mut stack = Vec::new();
    for root in roots {
        let Some(state) = states.get_mut(root.index()) else {
            on_event(FunctionDfsEvent::InvalidRoot { root })?;
            continue;
        };
        if !matches!(state, State::White) {
            continue;
        }
        *state = State::Gray;
        stack.push((root, edges_for(root).iter()));

        while let Some((caller, edges)) = stack.last_mut() {
            let caller = *caller;
            let Some(&edge) = edges.next() else {
                stack.pop();
                states[caller.index()] = State::Black;
                on_event(FunctionDfsEvent::Finished { function: caller })?;
                continue;
            };
            let callee = callee_of(edge);
            match states.get_mut(callee.index()) {
                None => on_event(FunctionDfsEvent::InvalidEdge { caller, edge })?,
                Some(State::Gray) => on_event(FunctionDfsEvent::BackEdge { caller, edge })?,
                Some(State::Black) => {}
                Some(state @ State::White) => {
                    *state = State::Gray;
                    stack.push((callee, edges_for(callee).iter()));
                }
            }
        }
    }
    ControlFlow::Continue(())
}

fn expanded_block_parent(
    stage: &TypedStage,
    sym_id: SymbolId,
    expand: BlockMemberExpand,
) -> Result<Option<SymbolId>, HirWalkError> {
    if expand == BlockMemberExpand::None {
        return Ok(None);
    }
    if sym_id.index() >= stage.symbols.symbols.len() {
        return Err(HirWalkError::OutOfBoundsSymbol { id: sym_id });
    }
    // WARN(spec-reading): expands uniform, storage, and interface block members to their parent block symbol per BlockMemberExpand mode, GLSL 4.60 §4.3.9
    let parent = match &stage.symbols.symbols.get(sym_id).kind {
        SymbolKind::UniformBlockMember { block, .. }
        | SymbolKind::StorageBlockMember { block, .. } => matches!(
            expand,
            BlockMemberExpand::UniformAndStorage | BlockMemberExpand::All
        )
        .then_some(*block),
        SymbolKind::InterfaceBlockMember { block, .. } => matches!(
            expand,
            BlockMemberExpand::Interface | BlockMemberExpand::All
        )
        .then_some(*block),
        SymbolKind::Local
        | SymbolKind::Param { .. }
        | SymbolKind::GlobalPrivate
        | SymbolKind::UniformLoose
        | SymbolKind::UniformBlock { .. }
        | SymbolKind::StorageBlock { .. }
        | SymbolKind::CombinedSampler
        | SymbolKind::TextureHandle
        | SymbolKind::SamplerHandle
        | SymbolKind::StorageImage
        | SymbolKind::WorkgroupShared
        | SymbolKind::StageInput
        | SymbolKind::StageOutput
        | SymbolKind::Const(_)
        | SymbolKind::Builtin(_) => None,
    };
    Ok(parent)
}

pub(crate) fn collect_symbols_in_funcs(
    stage: &TypedStage,
    funcs: &[HirFuncId],
    include_global_inits: bool,
    expand: BlockMemberExpand,
) -> Result<BTreeSet<SymbolId>, HirWalkError> {
    struct SymCollector {
        expand: BlockMemberExpand,
        out: BTreeSet<SymbolId>,
        err: Option<HirWalkError>,
    }

    impl HirVisitor for SymCollector {
        fn visit_expr(&mut self, stage: &TypedStage, id: HirExprId) -> VisitControl {
            if let HirExprKind::Symbol(sym_id) = stage.exprs.get(id).kind {
                self.out.insert(sym_id);
                match expanded_block_parent(stage, sym_id, self.expand) {
                    Ok(parent) => self.out.extend(parent),
                    Err(err) => {
                        self.err = Some(err);
                        return VisitControl::Stop;
                    }
                }
            }
            VisitControl::Continue
        }
    }

    let mut collector = SymCollector {
        expand,
        out: BTreeSet::new(),
        err: None,
    };
    visit_functions_with_opts(
        stage,
        funcs.iter().copied(),
        include_global_inits,
        VisitOpts::default(),
        &mut collector,
    )?;
    if let Some(err) = collector.err {
        return Err(err);
    }
    Ok(collector.out)
}

pub(crate) fn collect_reachable_symbols(
    stage: &TypedStage,
    opts: SymbolCollectOpts,
) -> Result<BTreeSet<SymbolId>, HirWalkError> {
    let funcs: Vec<HirFuncId> =
        resolve_reachable_func_ids(stage, opts.roots, opts.include_global_inits)?
            .into_iter()
            .collect();
    collect_symbols_in_funcs(
        stage,
        &funcs,
        opts.include_global_inits,
        opts.expand_block_members,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SymbolUseScope {
    Arena,
    Static,
    Reachable,
}

pub(crate) fn find_authored_symbol_use_span(
    stage: &TypedStage,
    symbol: SymbolId,
    scope: SymbolUseScope,
) -> Result<Option<Span>, HirWalkError> {
    fn authored_symbol(expr: &HirExpr) -> Option<SymbolId> {
        if let HirExprKind::Symbol(symbol) = expr.kind
            && !expr.span.is_synthetic()
        {
            Some(symbol)
        } else {
            None
        }
    }

    struct SymbolUseVisitor {
        symbol: SymbolId,
        earliest: Option<Span>,
        err: Option<HirWalkError>,
    }

    impl HirVisitor for SymbolUseVisitor {
        fn visit_expr(&mut self, stage: &TypedStage, id: HirExprId) -> VisitControl {
            let expr = stage.exprs.get(id);
            if let Some(used) = authored_symbol(expr) {
                match expanded_block_parent(stage, used, BlockMemberExpand::All) {
                    Ok(parent)
                        if (used == self.symbol || parent == Some(self.symbol))
                            && self.earliest.is_none_or(|span| expr.span < span) =>
                    {
                        self.earliest = Some(expr.span);
                    }
                    Ok(_) => {}
                    Err(err) => {
                        self.err = Some(err);
                        return VisitControl::Stop;
                    }
                }
            }
            VisitControl::Continue
        }
    }

    let opts = VisitOpts {
        max_depth: Some(512),
        ..VisitOpts::default()
    };
    let mut visitor = SymbolUseVisitor {
        symbol,
        earliest: None,
        err: None,
    };
    match scope {
        SymbolUseScope::Arena => {
            return Ok(stage.exprs.iter().find_map(|(_, expr)| {
                (authored_symbol(expr) == Some(symbol)).then_some(expr.span)
            }));
        }
        SymbolUseScope::Static => visit_functions_with_opts(
            stage,
            stage.functions.iter().map(|(fid, _)| fid),
            true,
            opts,
            &mut visitor,
        )?,
        SymbolUseScope::Reachable => visit_reachable_functions_with_opts(
            stage,
            ReachableRoots::LiveFromEntryOrFallback,
            opts,
            &mut visitor,
        )?,
    }
    match visitor.err {
        Some(err) => Err(err),
        None => Ok(visitor.earliest),
    }
}

fn builtin_is_effect_free(bfn: BuiltinFn) -> bool {
    // WARN(spec-reading): classifies texture/image reads, quad derivatives, interpolation, and subgroup ops as not effect-free even though BuiltinFn::is_pure returns true, GLSL 4.60 §8.9, §8.12 & §8.13.1
    match bfn {
        BuiltinFn::Radians
        | BuiltinFn::Degrees
        | BuiltinFn::Sin
        | BuiltinFn::Cos
        | BuiltinFn::Tan
        | BuiltinFn::Asin
        | BuiltinFn::Acos
        | BuiltinFn::Atan
        | BuiltinFn::Sinh
        | BuiltinFn::Cosh
        | BuiltinFn::Tanh
        | BuiltinFn::Asinh
        | BuiltinFn::Acosh
        | BuiltinFn::Atanh
        | BuiltinFn::Pow
        | BuiltinFn::Exp
        | BuiltinFn::Log
        | BuiltinFn::Exp2
        | BuiltinFn::Log2
        | BuiltinFn::Sqrt
        | BuiltinFn::InverseSqrt
        | BuiltinFn::Abs
        | BuiltinFn::Sign
        | BuiltinFn::Floor
        | BuiltinFn::Trunc
        | BuiltinFn::Round
        | BuiltinFn::RoundEven
        | BuiltinFn::Ceil
        | BuiltinFn::Fract
        | BuiltinFn::Mod
        | BuiltinFn::Min
        | BuiltinFn::Max
        | BuiltinFn::Min3
        | BuiltinFn::Max3
        | BuiltinFn::Mid3
        | BuiltinFn::Clamp
        | BuiltinFn::Mix
        | BuiltinFn::Step
        | BuiltinFn::SmoothStep
        | BuiltinFn::IsNan
        | BuiltinFn::IsInf
        | BuiltinFn::FloatBitsToInt
        | BuiltinFn::FloatBitsToUint
        | BuiltinFn::IntBitsToFloat
        | BuiltinFn::UintBitsToFloat
        | BuiltinFn::Fma
        | BuiltinFn::Ldexp
        | BuiltinFn::PackUnorm2x16
        | BuiltinFn::PackSnorm2x16
        | BuiltinFn::PackUnorm4x8
        | BuiltinFn::PackSnorm4x8
        | BuiltinFn::UnpackUnorm2x16
        | BuiltinFn::UnpackSnorm2x16
        | BuiltinFn::UnpackUnorm4x8
        | BuiltinFn::UnpackSnorm4x8
        | BuiltinFn::PackHalf2x16
        | BuiltinFn::UnpackHalf2x16
        | BuiltinFn::PackDouble2x32
        | BuiltinFn::UnpackDouble2x32
        | BuiltinFn::Length
        | BuiltinFn::Distance
        | BuiltinFn::Dot
        | BuiltinFn::Cross
        | BuiltinFn::Normalize
        | BuiltinFn::Ftransform
        | BuiltinFn::FaceForward
        | BuiltinFn::Reflect
        | BuiltinFn::Refract
        | BuiltinFn::MatrixCompMult
        | BuiltinFn::OuterProduct
        | BuiltinFn::Transpose
        | BuiltinFn::Determinant
        | BuiltinFn::Inverse
        | BuiltinFn::LessThan
        | BuiltinFn::LessThanEqual
        | BuiltinFn::GreaterThan
        | BuiltinFn::GreaterThanEqual
        | BuiltinFn::Equal
        | BuiltinFn::NotEqual
        | BuiltinFn::Any
        | BuiltinFn::All
        | BuiltinFn::Not
        | BuiltinFn::BitfieldExtract
        | BuiltinFn::BitfieldInsert
        | BuiltinFn::BitfieldReverse
        | BuiltinFn::BitCount
        | BuiltinFn::FindLSB
        | BuiltinFn::FindMSB
        | BuiltinFn::Noise1
        | BuiltinFn::Noise2
        | BuiltinFn::Noise3
        | BuiltinFn::Noise4 => true,
        BuiltinFn::TextureSize
        | BuiltinFn::TextureQueryLod
        | BuiltinFn::TextureQueryLevels
        | BuiltinFn::TextureSamples
        | BuiltinFn::Texture
        | BuiltinFn::TextureProj
        | BuiltinFn::TextureLod
        | BuiltinFn::TextureOffset
        | BuiltinFn::TexelFetch
        | BuiltinFn::TexelFetchOffset
        | BuiltinFn::TextureProjOffset
        | BuiltinFn::TextureLodOffset
        | BuiltinFn::TextureProjLod
        | BuiltinFn::TextureProjLodOffset
        | BuiltinFn::TextureGrad
        | BuiltinFn::TextureGradOffset
        | BuiltinFn::TextureProjGrad
        | BuiltinFn::TextureProjGradOffset
        | BuiltinFn::TextureGather
        | BuiltinFn::TextureGatherOffset
        | BuiltinFn::TextureGatherOffsets
        | BuiltinFn::Texture1D
        | BuiltinFn::Texture1DProj
        | BuiltinFn::Texture1DLod
        | BuiltinFn::Texture1DProjLod
        | BuiltinFn::Texture2D
        | BuiltinFn::Texture2DProj
        | BuiltinFn::Texture2DLod
        | BuiltinFn::Texture2DProjLod
        | BuiltinFn::Texture2DGrad
        | BuiltinFn::Texture2DProjGrad
        | BuiltinFn::Texture3D
        | BuiltinFn::Texture3DProj
        | BuiltinFn::Texture3DLod
        | BuiltinFn::Texture3DProjLod
        | BuiltinFn::TextureCube
        | BuiltinFn::TextureCubeLod
        | BuiltinFn::Shadow1D
        | BuiltinFn::Shadow2D
        | BuiltinFn::Shadow1DProj
        | BuiltinFn::Shadow2DProj
        | BuiltinFn::Shadow1DLod
        | BuiltinFn::Shadow2DLod
        | BuiltinFn::Shadow1DProjLod
        | BuiltinFn::Shadow2DProjLod
        | BuiltinFn::TextureSize1D
        | BuiltinFn::TextureSize2D
        | BuiltinFn::TextureSize3D
        | BuiltinFn::TextureSizeCube
        | BuiltinFn::TextureSize2DArray
        | BuiltinFn::ImageSize
        | BuiltinFn::ImageSamples
        | BuiltinFn::ImageLoad
        | BuiltinFn::DFdx
        | BuiltinFn::DFdy
        | BuiltinFn::DFdxFine
        | BuiltinFn::DFdyFine
        | BuiltinFn::DFdxCoarse
        | BuiltinFn::DFdyCoarse
        | BuiltinFn::Fwidth
        | BuiltinFn::FwidthFine
        | BuiltinFn::FwidthCoarse
        | BuiltinFn::InterpolateAtCentroid
        | BuiltinFn::InterpolateAtSample
        | BuiltinFn::InterpolateAtOffset
        | BuiltinFn::Modf
        | BuiltinFn::Frexp
        | BuiltinFn::UaddCarry
        | BuiltinFn::UsubBorrow
        | BuiltinFn::UmulExtended
        | BuiltinFn::ImulExtended
        | BuiltinFn::AtomicAdd
        | BuiltinFn::AtomicMin
        | BuiltinFn::AtomicMax
        | BuiltinFn::AtomicAnd
        | BuiltinFn::AtomicOr
        | BuiltinFn::AtomicXor
        | BuiltinFn::AtomicExchange
        | BuiltinFn::AtomicCompSwap
        | BuiltinFn::ImageStore
        | BuiltinFn::ImageAtomicAdd
        | BuiltinFn::ImageAtomicMin
        | BuiltinFn::ImageAtomicMax
        | BuiltinFn::ImageAtomicAnd
        | BuiltinFn::ImageAtomicOr
        | BuiltinFn::ImageAtomicXor
        | BuiltinFn::ImageAtomicExchange
        | BuiltinFn::ImageAtomicCompSwap
        | BuiltinFn::EmitVertex
        | BuiltinFn::EndPrimitive
        | BuiltinFn::EmitStreamVertex
        | BuiltinFn::EndStreamPrimitive
        | BuiltinFn::Barrier
        | BuiltinFn::MemoryBarrier
        | BuiltinFn::MemoryBarrierAtomicCounter
        | BuiltinFn::MemoryBarrierBuffer
        | BuiltinFn::MemoryBarrierShared
        | BuiltinFn::MemoryBarrierImage
        | BuiltinFn::GroupMemoryBarrier
        | BuiltinFn::SubgroupBarrier
        | BuiltinFn::SubgroupMemoryBarrier
        | BuiltinFn::SubgroupMemoryBarrierBuffer
        | BuiltinFn::SubgroupMemoryBarrierShared
        | BuiltinFn::SubgroupMemoryBarrierImage
        | BuiltinFn::SubgroupElect
        | BuiltinFn::SubgroupAll
        | BuiltinFn::SubgroupAny
        | BuiltinFn::SubgroupAllEqual
        | BuiltinFn::SubgroupBroadcast
        | BuiltinFn::SubgroupBroadcastFirst
        | BuiltinFn::SubgroupBallot
        | BuiltinFn::SubgroupInverseBallot
        | BuiltinFn::SubgroupBallotBitExtract
        | BuiltinFn::SubgroupBallotBitCount
        | BuiltinFn::SubgroupBallotInclusiveBitCount
        | BuiltinFn::SubgroupBallotExclusiveBitCount
        | BuiltinFn::SubgroupBallotFindLSB
        | BuiltinFn::SubgroupBallotFindMSB
        | BuiltinFn::SubgroupShuffle
        | BuiltinFn::SubgroupShuffleXor
        | BuiltinFn::SubgroupShuffleUp
        | BuiltinFn::SubgroupShuffleDown
        | BuiltinFn::SubgroupAdd
        | BuiltinFn::SubgroupMul
        | BuiltinFn::SubgroupMin
        | BuiltinFn::SubgroupMax
        | BuiltinFn::SubgroupAnd
        | BuiltinFn::SubgroupOr
        | BuiltinFn::SubgroupXor
        | BuiltinFn::SubgroupInclusiveAdd
        | BuiltinFn::SubgroupInclusiveMul
        | BuiltinFn::SubgroupInclusiveMin
        | BuiltinFn::SubgroupInclusiveMax
        | BuiltinFn::SubgroupInclusiveAnd
        | BuiltinFn::SubgroupInclusiveOr
        | BuiltinFn::SubgroupInclusiveXor
        | BuiltinFn::SubgroupExclusiveAdd
        | BuiltinFn::SubgroupExclusiveMul
        | BuiltinFn::SubgroupExclusiveMin
        | BuiltinFn::SubgroupExclusiveMax
        | BuiltinFn::SubgroupExclusiveAnd
        | BuiltinFn::SubgroupExclusiveOr
        | BuiltinFn::SubgroupExclusiveXor
        | BuiltinFn::SubgroupQuadBroadcast
        | BuiltinFn::SubgroupQuadSwapHorizontal
        | BuiltinFn::SubgroupQuadSwapVertical
        | BuiltinFn::SubgroupQuadSwapDiagonal => false,
    }
}

fn symbol_read_has_side_effects(
    symbols: &Arena<Symbol>,
    sym_id: SymbolId,
) -> Result<bool, HirWalkError> {
    if sym_id.index() >= symbols.len() {
        return Err(HirWalkError::OutOfBoundsSymbol { id: sym_id });
    }
    let sym = symbols.get(sym_id);
    // WARN(spec-reading): treats volatile symbols and storage-buffer, workgroup-shared, and storage-image reads as side-effecting, GLSL 4.60 §4.10
    if sym.memory.volatile {
        return Ok(true);
    }
    match &sym.kind {
        SymbolKind::StorageBlock { .. }
        | SymbolKind::StorageBlockMember { .. }
        | SymbolKind::WorkgroupShared
        | SymbolKind::StorageImage => Ok(true),
        SymbolKind::UniformBlockMember { block, .. }
        | SymbolKind::InterfaceBlockMember { block, .. } => {
            if block.index() >= symbols.len() {
                return Err(HirWalkError::OutOfBoundsSymbol { id: *block });
            }
            Ok(symbols.get(*block).memory.volatile)
        }
        SymbolKind::Local
        | SymbolKind::Param { .. }
        | SymbolKind::GlobalPrivate
        | SymbolKind::UniformLoose
        | SymbolKind::UniformBlock { .. }
        | SymbolKind::CombinedSampler
        | SymbolKind::TextureHandle
        | SymbolKind::SamplerHandle
        | SymbolKind::StageInput
        | SymbolKind::StageOutput
        | SymbolKind::Const(_)
        | SymbolKind::Builtin(_) => Ok(false),
    }
}

pub(crate) fn expr_has_side_effects_in(
    exprs: &Arena<HirExpr>,
    symbols: &Arena<Symbol>,
    expr_id: HirExprId,
    max_depth: Option<usize>,
) -> Result<bool, HirWalkError> {
    enum Frame {
        Enter(HirExprId, usize),
        Leave(HirExprId),
    }

    let mut stack = vec![Frame::Enter(expr_id, 0)];
    let mut active = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let mut child_buf = Vec::new();

    while let Some(frame) = stack.pop() {
        match frame {
            Frame::Enter(id, depth) => {
                if id.index() >= exprs.len() {
                    return Err(HirWalkError::OutOfBoundsExpr { id });
                }
                let expr = exprs.get(id);
                if !check_node_enter(id, expr.span, depth, max_depth, true, &active, &mut visited)?
                {
                    continue;
                }
                // WARN(spec-reading): treats Assign, inc/dec Unary, User calls, non-effect-free builtins, SampleImage, LoadImage, ImageAtomic, ImageQuery, and mutable/volatile Symbol reads as side-effecting while checking Sequence/Ternary/TypeCtor children iteratively with dedup, GLSL 4.60 §5.7, §5.9 & §8.12
                let has_effect = match &expr.kind {
                    HirExprKind::Const(_) | HirExprKind::ZeroValue => false,
                    HirExprKind::Symbol(sym_id) => symbol_read_has_side_effects(symbols, *sym_id)?,
                    HirExprKind::Assign { .. } => true,
                    HirExprKind::Unary { op, .. } => match op {
                        UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec => {
                            true
                        }
                        UnaryOp::Plus | UnaryOp::Neg | UnaryOp::Not | UnaryOp::BitNot => false,
                    },
                    HirExprKind::Call { target, .. } => match target {
                        CallTarget::User(_) => true,
                        CallTarget::TypeCtor(_) => false,
                        CallTarget::Builtin(bfn) => !builtin_is_effect_free(*bfn),
                    },
                    HirExprKind::SampleImage { .. }
                    | HirExprKind::LoadImage { .. }
                    | HirExprKind::ImageAtomic { .. }
                    | HirExprKind::ImageQuery { .. } => true,
                    HirExprKind::Coerce { .. }
                    | HirExprKind::Binary { .. }
                    | HirExprKind::Ternary { .. }
                    | HirExprKind::Index { .. }
                    | HirExprKind::Field { .. }
                    | HirExprKind::Swizzle { .. }
                    | HirExprKind::RuntimeArrayLength { .. }
                    | HirExprKind::Compose { .. }
                    | HirExprKind::Sequence(_) => false,
                };
                if has_effect {
                    return Ok(true);
                }
                active.insert(id);
                stack.push(Frame::Leave(id));
                child_buf.clear();
                let next_depth = depth + 1;
                for_each_expr_child(&expr.kind, &mut |child| {
                    child_buf.push(Frame::Enter(child, next_depth));
                });
                stack.extend(child_buf.drain(..).rev());
            }
            Frame::Leave(id) => {
                active.remove(&id);
            }
        }
    }

    Ok(false)
}

pub(crate) fn expr_has_side_effects(
    stage: &TypedStage,
    expr_id: HirExprId,
    max_depth: Option<usize>,
) -> Result<bool, HirWalkError> {
    expr_has_side_effects_in(&stage.exprs, &stage.symbols.symbols, expr_id, max_depth)
}

pub(crate) fn is_trivially_pure_expr_in(
    exprs: &Arena<HirExpr>,
    symbols: &Arena<Symbol>,
    mut expr_id: HirExprId,
    max_depth: Option<usize>,
) -> Result<bool, HirWalkError> {
    let mut seen = BTreeSet::new();
    let mut depth = 0usize;
    loop {
        if expr_id.index() >= exprs.len() {
            return Err(HirWalkError::OutOfBoundsExpr { id: expr_id });
        }
        let expr = exprs.get(expr_id);
        if max_depth.is_some_and(|max| depth > max) {
            return Err(HirWalkError::DepthExceeded { span: expr.span });
        }
        if !seen.insert(expr_id) {
            return Err(HirWalkError::Cycle { span: expr.span });
        }
        // WARN(spec-reading): accepts only Const, ZeroValue, and non-volatile Local, In-Param, Const, or Builtin symbols through Coerce chains as trivially pure, GLSL 4.60 §4.10
        match &expr.kind {
            HirExprKind::Const(_) | HirExprKind::ZeroValue => return Ok(true),
            HirExprKind::Symbol(sym_id) => {
                if sym_id.index() >= symbols.len() {
                    return Err(HirWalkError::OutOfBoundsSymbol { id: *sym_id });
                }
                let sym = symbols.get(*sym_id);
                if sym.memory.volatile {
                    return Ok(false);
                }
                return Ok(match &sym.kind {
                    SymbolKind::Local
                    | SymbolKind::Param { dir: ParamDir::In }
                    | SymbolKind::Const(_)
                    | SymbolKind::Builtin(_) => true,
                    SymbolKind::Param {
                        dir: ParamDir::Out | ParamDir::InOut,
                    }
                    | SymbolKind::GlobalPrivate
                    | SymbolKind::UniformLoose
                    | SymbolKind::UniformBlock { .. }
                    | SymbolKind::UniformBlockMember { .. }
                    | SymbolKind::StorageBlock { .. }
                    | SymbolKind::StorageBlockMember { .. }
                    | SymbolKind::CombinedSampler
                    | SymbolKind::TextureHandle
                    | SymbolKind::SamplerHandle
                    | SymbolKind::StorageImage
                    | SymbolKind::WorkgroupShared
                    | SymbolKind::StageInput
                    | SymbolKind::StageOutput
                    | SymbolKind::InterfaceBlockMember { .. } => false,
                });
            }
            HirExprKind::Coerce { expr: inner, .. } => {
                expr_id = *inner;
                depth += 1;
            }
            HirExprKind::Unary { .. }
            | HirExprKind::Binary { .. }
            | HirExprKind::Assign { .. }
            | HirExprKind::Ternary { .. }
            | HirExprKind::Call { .. }
            | HirExprKind::Index { .. }
            | HirExprKind::Field { .. }
            | HirExprKind::Swizzle { .. }
            | HirExprKind::RuntimeArrayLength { .. }
            | HirExprKind::Compose { .. }
            | HirExprKind::Sequence(_)
            | HirExprKind::SampleImage { .. }
            | HirExprKind::LoadImage { .. }
            | HirExprKind::ImageAtomic { .. }
            | HirExprKind::ImageQuery { .. } => return Ok(false),
        }
    }
}

pub(crate) fn is_trivially_pure_expr(
    stage: &TypedStage,
    expr_id: HirExprId,
    max_depth: Option<usize>,
) -> Result<bool, HirWalkError> {
    is_trivially_pure_expr_in(&stage.exprs, &stage.symbols.symbols, expr_id, max_depth)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RootSymbolAccess {
    pub symbol: SymbolId,
    pub first_index: Option<HirExprId>,
}

pub(crate) fn param_is_out(stage: &TypedStage, callee_id: HirFuncId, idx: usize) -> bool {
    if callee_id.index() >= stage.functions.len() {
        return false;
    }
    let func = stage.functions.get(callee_id);
    if func.sig.index() < stage.symbols.func_sigs.len()
        && let Some(param_sig) = stage.symbols.func_sigs.get(func.sig).params.get(idx)
    {
        return matches!(param_sig.dir, ParamDir::Out | ParamDir::InOut);
    }
    if let Some(&param_sym_id) = func.params.get(idx)
        && param_sym_id.index() < stage.symbols.symbols.len()
        && let SymbolKind::Param { dir } = &stage.symbols.symbols.get(param_sym_id).kind
    {
        return matches!(*dir, ParamDir::Out | ParamDir::InOut);
    }
    false
}

pub(crate) fn for_each_builtin_write_target(
    builtin: BuiltinFn,
    args: &[HirExprId],
    f: &mut impl FnMut(HirExprId),
) {
    if builtin.is_memory_atomic()
        && let Some(&arg) = args.first()
    {
        f(arg);
    }
    for &pos in builtin.out_param_positions() {
        if let Some(&arg) = args.get(pos) {
            f(arg);
        }
    }
}

pub(crate) fn for_each_expr_write_target(
    stage: &TypedStage,
    kind: &HirExprKind,
    f: &mut impl FnMut(HirExprId),
) {
    match kind {
        HirExprKind::Assign { op: _, lhs, rhs: _ } => f(*lhs),
        HirExprKind::Unary { op, operand } => match op {
            UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec => {
                f(*operand);
            }
            UnaryOp::Plus | UnaryOp::Neg | UnaryOp::Not | UnaryOp::BitNot => {}
        },
        HirExprKind::Call { target, args } => match target {
            CallTarget::User(callee_id) => {
                for (i, &arg) in args.iter().enumerate() {
                    if param_is_out(stage, *callee_id, i) {
                        f(arg);
                    }
                }
            }
            CallTarget::Builtin(builtin) => {
                for_each_builtin_write_target(*builtin, args, f);
            }
            CallTarget::TypeCtor(_) => {}
        },
        HirExprKind::Const(_)
        | HirExprKind::ZeroValue
        | HirExprKind::Symbol(_)
        | HirExprKind::Coerce { .. }
        | HirExprKind::Binary { .. }
        | HirExprKind::Ternary { .. }
        | HirExprKind::Index { .. }
        | HirExprKind::Field { .. }
        | HirExprKind::Swizzle { .. }
        | HirExprKind::RuntimeArrayLength { .. }
        | HirExprKind::Compose { .. }
        | HirExprKind::Sequence(_)
        | HirExprKind::SampleImage { .. }
        | HirExprKind::LoadImage { .. }
        | HirExprKind::ImageAtomic { .. }
        | HirExprKind::ImageQuery { .. } => {}
    }
}

pub(crate) fn expr_root_access(
    stage: &TypedStage,
    mut expr: HirExprId,
) -> Result<Option<RootSymbolAccess>, HirWalkError> {
    let mut seen = BTreeSet::new();
    let mut last_index = None;
    loop {
        if expr.index() >= stage.exprs.len() {
            return Err(HirWalkError::OutOfBoundsExpr { id: expr });
        }
        if !seen.insert(expr) {
            return Err(HirWalkError::Cycle {
                span: stage.exprs.get(expr).span,
            });
        }
        match &stage.exprs.get(expr).kind {
            HirExprKind::Symbol(sym) => {
                return Ok(Some(RootSymbolAccess {
                    symbol: *sym,
                    first_index: last_index,
                }));
            }
            // WARN(spec-reading): unwraps Index, Field, Swizzle, and Coerce chains to their root SymbolId and errors on cycles or out-of-bounds handles, GLSL 4.60 §5.8 & §6.1.1
            HirExprKind::Index { base, index } => {
                last_index = Some(*index);
                expr = *base;
            }
            HirExprKind::Field { base, .. } | HirExprKind::Swizzle { base, .. } => {
                last_index = None;
                expr = *base;
            }
            HirExprKind::Coerce { expr: base, .. } => {
                expr = *base;
            }
            HirExprKind::Const(_)
            | HirExprKind::ZeroValue
            | HirExprKind::Unary { .. }
            | HirExprKind::Binary { .. }
            | HirExprKind::Assign { .. }
            | HirExprKind::Ternary { .. }
            | HirExprKind::Call { .. }
            | HirExprKind::RuntimeArrayLength { .. }
            | HirExprKind::Compose { .. }
            | HirExprKind::Sequence(_)
            | HirExprKind::SampleImage { .. }
            | HirExprKind::LoadImage { .. }
            | HirExprKind::ImageAtomic { .. }
            | HirExprKind::ImageQuery { .. } => return Ok(None),
        }
    }
}

pub(crate) fn expr_root_symbol(
    stage: &TypedStage,
    expr: HirExprId,
) -> Result<Option<SymbolId>, HirWalkError> {
    Ok(expr_root_access(stage, expr)?.map(|access| access.symbol))
}

pub(crate) fn expr_targets_storage_block(
    stage: &TypedStage,
    expr: HirExprId,
) -> Result<bool, HirWalkError> {
    let Some(id) = expr_root_symbol(stage, expr)? else {
        return Ok(false);
    };
    if id.index() >= stage.symbols.symbols.len() {
        return Err(HirWalkError::OutOfBoundsSymbol { id });
    }
    Ok(matches!(
        stage.symbols.symbols.get(id).kind,
        SymbolKind::StorageBlock { .. } | SymbolKind::StorageBlockMember { .. }
    ))
}

pub(crate) fn rewrite_symbols_in_stmts_and_exprs(
    stage: &mut TypedStage,
    stmts: &[HirStmtId],
    exprs: &[HirExprId],
    f: &mut impl FnMut(&mut TypedStage, HirExprId, SymbolId) -> Option<HirExprKind>,
) -> Result<(), HirWalkError> {
    // WARN(spec-reading): deduplicates shared HIR DAG expression nodes during in-place symbol rewriting, GLSL 4.60 no rule found
    walk_exprs_postorder_mut(stage, stmts, exprs, true, &mut |stage, id| {
        if let HirExprKind::Symbol(sym) = stage.exprs.get(id).kind
            && let Some(new_kind) = f(stage, id, sym)
        {
            stage.exprs.get_mut(id).kind = new_kind;
        }
        Ok(())
    })
}

pub(crate) fn walk_exprs_postorder_mut(
    stage: &mut TypedStage,
    stmts: &[HirStmtId],
    exprs: &[HirExprId],
    dedup: bool,
    on_expr: &mut impl FnMut(&mut TypedStage, HirExprId) -> Result<(), HirWalkError>,
) -> Result<(), HirWalkError> {
    walk_exprs_postorder_mut_with_depth(stage, stmts, exprs, dedup, None, on_expr)
}

pub(crate) fn walk_exprs_postorder_mut_with_depth(
    stage: &mut TypedStage,
    stmts: &[HirStmtId],
    exprs: &[HirExprId],
    dedup: bool,
    max_depth: Option<usize>,
    on_expr: &mut impl FnMut(&mut TypedStage, HirExprId) -> Result<(), HirWalkError>,
) -> Result<(), HirWalkError> {
    let mut stack = Vec::with_capacity(stmts.len() + exprs.len());
    for &e in exprs.iter().rev() {
        stack.push(VisitWork::EnterExpr(e, 0));
    }
    for &s in stmts.iter().rev() {
        stack.push(VisitWork::EnterStmt(s, 0));
    }

    let mut visited_stmts = BTreeSet::new();
    let mut visited_exprs = BTreeSet::new();
    let mut active_stmts = BTreeSet::new();
    let mut active_exprs = BTreeSet::new();
    let mut child_buf = Vec::new();

    while let Some(item) = stack.pop() {
        match item {
            VisitWork::EnterStmt(id, depth) => {
                if id.index() >= stage.stmts.len() {
                    return Err(HirWalkError::OutOfBoundsStmt { id });
                }
                let span = stage.stmts.get(id).span;
                if !check_node_enter(
                    id,
                    span,
                    depth,
                    max_depth,
                    dedup,
                    &active_stmts,
                    &mut visited_stmts,
                )? {
                    continue;
                }
                active_stmts.insert(id);
                stack.push(VisitWork::LeaveStmt(id));
                child_buf.clear();
                let next_depth = depth + 1;
                for_each_stmt_child_item(&stage.stmts.get(id).kind, &mut |child| match child {
                    HirStmtChild::Expr(e) => child_buf.push(VisitWork::EnterExpr(e, next_depth)),
                    HirStmtChild::Stmt(s) => child_buf.push(VisitWork::EnterStmt(s, next_depth)),
                });
                stack.extend(child_buf.drain(..).rev());
            }
            VisitWork::LeaveStmt(id) => {
                active_stmts.remove(&id);
            }
            VisitWork::EnterExpr(id, depth) => {
                if id.index() >= stage.exprs.len() {
                    return Err(HirWalkError::OutOfBoundsExpr { id });
                }
                let span = stage.exprs.get(id).span;
                if !check_node_enter(
                    id,
                    span,
                    depth,
                    max_depth,
                    dedup,
                    &active_exprs,
                    &mut visited_exprs,
                )? {
                    continue;
                }
                active_exprs.insert(id);
                stack.push(VisitWork::LeaveExpr(id));
                child_buf.clear();
                let next_depth = depth + 1;
                for_each_expr_child(&stage.exprs.get(id).kind, &mut |e| {
                    child_buf.push(VisitWork::EnterExpr(e, next_depth));
                });
                stack.extend(child_buf.drain(..).rev());
            }
            VisitWork::LeaveExpr(id) => {
                active_exprs.remove(&id);
                on_expr(stage, id)?;
            }
        }
    }

    Ok(())
}

pub(crate) trait HirCloneHooks {
    fn map_type(
        &mut self,
        _src: &TypedStage,
        _dst: &mut TypedStage,
        ty: TypeId,
    ) -> Result<TypeId, HirWalkError> {
        Ok(ty)
    }

    fn map_span(&mut self, span: Span) -> Span {
        span
    }

    fn map_symbol(
        &mut self,
        _src: &TypedStage,
        _dst: &mut TypedStage,
        sym: SymbolId,
    ) -> Result<SymbolId, HirWalkError> {
        Ok(sym)
    }

    fn refresh_symbol_type(&self) -> bool {
        true
    }

    fn map_func(
        &mut self,
        _src: &TypedStage,
        _dst: &mut TypedStage,
        func: HirFuncId,
        _span: Span,
    ) -> Result<HirFuncId, HirWalkError> {
        Ok(func)
    }

    fn clone_local(
        &mut self,
        src: &TypedStage,
        dst: &mut TypedStage,
        sym: SymbolId,
    ) -> Result<SymbolId, HirWalkError>;

    fn override_expr(
        &mut self,
        _src: &TypedStage,
        _dst: &mut TypedStage,
        _id: HirExprId,
    ) -> Result<Option<HirExprId>, HirWalkError> {
        Ok(None)
    }

    fn override_stmt(
        &mut self,
        _src: &TypedStage,
        _dst: &mut TypedStage,
        _id: HirStmtId,
    ) -> Result<Option<HirStmtId>, HirWalkError> {
        Ok(None)
    }

    fn post_clone_expr(
        &mut self,
        _src: &TypedStage,
        _dst: &mut TypedStage,
        _orig_id: HirExprId,
        _cloned: &mut HirExpr,
    ) -> Result<(), HirWalkError> {
        Ok(())
    }

    fn post_clone_stmt(
        &mut self,
        _src: &TypedStage,
        _dst: &mut TypedStage,
        _orig_id: HirStmtId,
        _cloned: &mut HirStmt,
    ) -> Result<(), HirWalkError> {
        Ok(())
    }
}

trait CloneOps {
    fn src_expr_len(&self) -> usize;
    fn src_stmt_len(&self) -> usize;
    fn src_expr_clone(&self, id: HirExprId) -> HirExpr;
    fn src_stmt_clone(&self, id: HirStmtId) -> HirStmt;
    fn dst_symbol_ty(&self, sym: SymbolId) -> Result<TypeId, HirWalkError>;
    fn alloc_expr(&mut self, expr: HirExpr) -> HirExprId;
    fn alloc_stmt(&mut self, stmt: HirStmt) -> HirStmtId;
    fn map_type(&mut self, ty: TypeId) -> Result<TypeId, HirWalkError>;
    fn map_span(&mut self, span: Span) -> Span;
    fn map_symbol(&mut self, sym: SymbolId) -> Result<(SymbolId, bool), HirWalkError>;
    fn map_func(&mut self, func: HirFuncId, span: Span) -> Result<HirFuncId, HirWalkError>;
    fn clone_local(&mut self, sym: SymbolId) -> Result<SymbolId, HirWalkError>;
    fn override_expr(&mut self, id: HirExprId) -> Result<Option<HirExprId>, HirWalkError>;
    fn override_stmt(&mut self, id: HirStmtId) -> Result<Option<HirStmtId>, HirWalkError>;
    fn post_clone_expr(
        &mut self,
        orig_id: HirExprId,
        cloned: &mut HirExpr,
    ) -> Result<(), HirWalkError>;
    fn post_clone_stmt(
        &mut self,
        orig_id: HirStmtId,
        cloned: &mut HirStmt,
    ) -> Result<(), HirWalkError>;
}

fn symbol_ty(stage: &TypedStage, sym: SymbolId) -> Result<TypeId, HirWalkError> {
    if sym.index() >= stage.symbols.symbols.len() {
        return Err(HirWalkError::OutOfBoundsSymbol { id: sym });
    }
    Ok(stage.symbols.symbols.get(sym).ty)
}

struct CrossStageOps<'a, H> {
    src: &'a TypedStage,
    dst: &'a mut TypedStage,
    hooks: &'a mut H,
}

impl<H: HirCloneHooks> CloneOps for CrossStageOps<'_, H> {
    fn src_expr_len(&self) -> usize {
        self.src.exprs.len()
    }

    fn src_stmt_len(&self) -> usize {
        self.src.stmts.len()
    }

    fn src_expr_clone(&self, id: HirExprId) -> HirExpr {
        self.src.exprs.get(id).clone()
    }

    fn src_stmt_clone(&self, id: HirStmtId) -> HirStmt {
        self.src.stmts.get(id).clone()
    }

    fn dst_symbol_ty(&self, sym: SymbolId) -> Result<TypeId, HirWalkError> {
        symbol_ty(self.dst, sym)
    }

    fn alloc_expr(&mut self, expr: HirExpr) -> HirExprId {
        self.dst.exprs.alloc(expr)
    }

    fn alloc_stmt(&mut self, stmt: HirStmt) -> HirStmtId {
        self.dst.stmts.alloc(stmt)
    }

    fn map_type(&mut self, ty: TypeId) -> Result<TypeId, HirWalkError> {
        self.hooks.map_type(self.src, self.dst, ty)
    }

    fn map_span(&mut self, span: Span) -> Span {
        self.hooks.map_span(span)
    }

    fn map_symbol(&mut self, sym: SymbolId) -> Result<(SymbolId, bool), HirWalkError> {
        let mapped = self.hooks.map_symbol(self.src, self.dst, sym)?;
        Ok((mapped, self.hooks.refresh_symbol_type()))
    }

    fn map_func(&mut self, func: HirFuncId, span: Span) -> Result<HirFuncId, HirWalkError> {
        self.hooks.map_func(self.src, self.dst, func, span)
    }

    fn clone_local(&mut self, sym: SymbolId) -> Result<SymbolId, HirWalkError> {
        self.hooks.clone_local(self.src, self.dst, sym)
    }

    fn override_expr(&mut self, id: HirExprId) -> Result<Option<HirExprId>, HirWalkError> {
        self.hooks.override_expr(self.src, self.dst, id)
    }

    fn override_stmt(&mut self, id: HirStmtId) -> Result<Option<HirStmtId>, HirWalkError> {
        self.hooks.override_stmt(self.src, self.dst, id)
    }

    fn post_clone_expr(
        &mut self,
        orig_id: HirExprId,
        cloned: &mut HirExpr,
    ) -> Result<(), HirWalkError> {
        self.hooks
            .post_clone_expr(self.src, self.dst, orig_id, cloned)
    }

    fn post_clone_stmt(
        &mut self,
        orig_id: HirStmtId,
        cloned: &mut HirStmt,
    ) -> Result<(), HirWalkError> {
        self.hooks
            .post_clone_stmt(self.src, self.dst, orig_id, cloned)
    }
}

enum InStageSymMap<'a> {
    Read(&'a BTreeMap<SymbolId, SymbolId>),
    Write(&'a mut BTreeMap<SymbolId, SymbolId>),
}

impl InStageSymMap<'_> {
    fn get(&self, sym: &SymbolId) -> Option<SymbolId> {
        match self {
            Self::Read(m) => m.get(sym).copied(),
            Self::Write(m) => m.get(sym).copied(),
        }
    }
}

struct InStageOps<'a> {
    stage: &'a mut TypedStage,
    sym_map: InStageSymMap<'a>,
}

impl CloneOps for InStageOps<'_> {
    fn src_expr_len(&self) -> usize {
        self.stage.exprs.len()
    }

    fn src_stmt_len(&self) -> usize {
        self.stage.stmts.len()
    }

    fn src_expr_clone(&self, id: HirExprId) -> HirExpr {
        self.stage.exprs.get(id).clone()
    }

    fn src_stmt_clone(&self, id: HirStmtId) -> HirStmt {
        self.stage.stmts.get(id).clone()
    }

    fn dst_symbol_ty(&self, sym: SymbolId) -> Result<TypeId, HirWalkError> {
        symbol_ty(self.stage, sym)
    }

    fn alloc_expr(&mut self, expr: HirExpr) -> HirExprId {
        self.stage.exprs.alloc(expr)
    }

    fn alloc_stmt(&mut self, stmt: HirStmt) -> HirStmtId {
        self.stage.stmts.alloc(stmt)
    }

    fn map_type(&mut self, ty: TypeId) -> Result<TypeId, HirWalkError> {
        Ok(ty)
    }

    fn map_span(&mut self, span: Span) -> Span {
        span
    }

    fn map_symbol(&mut self, sym: SymbolId) -> Result<(SymbolId, bool), HirWalkError> {
        if let Some(mapped) = self.sym_map.get(&sym) {
            Ok((mapped, true))
        } else {
            Ok((sym, false))
        }
    }

    fn map_func(&mut self, func: HirFuncId, _span: Span) -> Result<HirFuncId, HirWalkError> {
        Ok(func)
    }

    fn clone_local(&mut self, sym: SymbolId) -> Result<SymbolId, HirWalkError> {
        if sym.index() >= self.stage.symbols.symbols.len() {
            return Err(HirWalkError::OutOfBoundsSymbol { id: sym });
        }
        let cloned = self.stage.symbols.symbols.get(sym).clone();
        let new_sym = self.stage.symbols.symbols.alloc(cloned);
        if let InStageSymMap::Write(map) = &mut self.sym_map {
            map.insert(sym, new_sym);
        }
        Ok(new_sym)
    }

    fn override_expr(&mut self, _id: HirExprId) -> Result<Option<HirExprId>, HirWalkError> {
        Ok(None)
    }

    fn override_stmt(&mut self, _id: HirStmtId) -> Result<Option<HirStmtId>, HirWalkError> {
        Ok(None)
    }

    fn post_clone_expr(
        &mut self,
        _orig_id: HirExprId,
        _cloned: &mut HirExpr,
    ) -> Result<(), HirWalkError> {
        Ok(())
    }

    fn post_clone_stmt(
        &mut self,
        _orig_id: HirStmtId,
        _cloned: &mut HirStmt,
    ) -> Result<(), HirWalkError> {
        Ok(())
    }
}

fn map_const_types(
    val: &mut ConstValue,
    ops: &mut impl CloneOps,
    max_depth: usize,
    span: Span,
) -> Result<(), HirWalkError> {
    let mut stack: Vec<(&mut ConstValue, usize)> = vec![(val, 0)];
    while let Some((cur, depth)) = stack.pop() {
        if depth > max_depth {
            return Err(HirWalkError::DepthExceeded { span });
        }
        match cur {
            ConstValue::Bool(_)
            | ConstValue::I32(_)
            | ConstValue::U32(_)
            | ConstValue::F32(_)
            | ConstValue::F64(_) => {}
            ConstValue::Composite { ty, elements } => {
                *ty = ops.map_type(*ty)?;
                for elem in elements.iter_mut().rev() {
                    stack.push((elem, depth + 1));
                }
            }
        }
    }
    Ok(())
}

enum CloneFrame {
    EnterExpr(HirExprId, usize),
    FinishExpr {
        orig_id: HirExprId,
        expr: HirExpr,
        child_count: usize,
    },
    EnterStmt(HirStmtId, usize),
    FinishStmt {
        orig_id: HirStmtId,
        stmt: HirStmt,
        expr_count: usize,
        stmt_count: usize,
    },
}

fn check_clone_enter<Id: Ord + Copy>(
    id: Id,
    span: Span,
    depth: usize,
    max_depth: usize,
    active: &mut BTreeSet<Id>,
) -> Result<(), HirWalkError> {
    // WARN(spec-reading): clones shared DAG nodes independently without dedup while returning DepthExceeded or Cycle on limit or cycle, GLSL 4.60 no rule found
    if depth > max_depth {
        return Err(HirWalkError::DepthExceeded { span });
    }
    if !active.insert(id) {
        return Err(HirWalkError::Cycle { span });
    }
    Ok(())
}

fn run_clone(
    ops: &mut impl CloneOps,
    initial: Vec<CloneFrame>,
    max_depth: usize,
) -> Result<(Vec<HirExprId>, Vec<HirStmtId>), HirWalkError> {
    let mut stack = initial;
    let mut expr_results: Vec<HirExprId> = Vec::new();
    let mut stmt_results: Vec<HirStmtId> = Vec::new();
    let mut active_exprs = BTreeSet::new();
    let mut active_stmts = BTreeSet::new();
    let mut child_buf = Vec::new();

    while let Some(frame) = stack.pop() {
        match frame {
            CloneFrame::EnterExpr(orig_id, depth) => {
                if orig_id.index() >= ops.src_expr_len() {
                    return Err(HirWalkError::OutOfBoundsExpr { id: orig_id });
                }
                let expr = ops.src_expr_clone(orig_id);
                check_clone_enter(orig_id, expr.span, depth, max_depth, &mut active_exprs)?;
                if let Some(overridden) = ops.override_expr(orig_id)? {
                    active_exprs.remove(&orig_id);
                    expr_results.push(overridden);
                    continue;
                }
                child_buf.clear();
                let next_depth = depth + 1;
                for_each_expr_child(&expr.kind, &mut |child| {
                    child_buf.push(CloneFrame::EnterExpr(child, next_depth));
                });
                let child_count = child_buf.len();
                stack.push(CloneFrame::FinishExpr {
                    orig_id,
                    expr,
                    child_count,
                });
                stack.extend(child_buf.drain(..).rev());
            }
            CloneFrame::FinishExpr {
                orig_id,
                mut expr,
                child_count,
            } => {
                active_exprs.remove(&orig_id);
                let split_at = expr_results.len() - child_count;
                let mut children = expr_results.drain(split_at..);
                map_expr_children(&mut expr.kind, &mut |_| {
                    children
                        .next()
                        .expect("child count matches map_expr_children")
                });
                drop(children);

                let src_span = expr.span;
                expr.span = ops.map_span(src_span);
                expr.ty = ops.map_type(expr.ty)?;

                if let HirExprKind::Const(ref mut val) = expr.kind {
                    map_const_types(val, ops, max_depth, src_span)?;
                } else if let HirExprKind::Symbol(ref mut sym) = expr.kind {
                    let (mapped, refresh_ty) = ops.map_symbol(*sym)?;
                    *sym = mapped;
                    // WARN(spec-reading): refreshes cloned Symbol expression type from destination symbol table when enabled by hooks or InStageOps, GLSL 4.60 no rule found
                    if refresh_ty {
                        expr.ty = ops.dst_symbol_ty(mapped)?;
                    }
                } else if let HirExprKind::Call { ref mut target, .. } = expr.kind {
                    match target {
                        CallTarget::User(fid) => {
                            *fid = ops.map_func(*fid, src_span)?;
                        }
                        CallTarget::TypeCtor(tid) => {
                            *tid = ops.map_type(*tid)?;
                        }
                        CallTarget::Builtin(_) => {}
                    }
                } else if let HirExprKind::Compose {
                    ty: ref mut comp_ty,
                    ..
                } = expr.kind
                {
                    *comp_ty = ops.map_type(*comp_ty)?;
                } else if let HirExprKind::LoadImage {
                    coord_capture: Some(capture),
                    ..
                }
                | HirExprKind::ImageAtomic {
                    operands:
                        ImageAtomicOperands {
                            coord_capture: Some(capture),
                            ..
                        },
                    ..
                } = &mut expr.kind
                {
                    capture.symbol = ops.map_symbol(capture.symbol)?.0;
                }

                ops.post_clone_expr(orig_id, &mut expr)?;
                let new_id = ops.alloc_expr(expr);
                expr_results.push(new_id);
            }
            CloneFrame::EnterStmt(orig_id, depth) => {
                if orig_id.index() >= ops.src_stmt_len() {
                    return Err(HirWalkError::OutOfBoundsStmt { id: orig_id });
                }
                let stmt = ops.src_stmt_clone(orig_id);
                check_clone_enter(orig_id, stmt.span, depth, max_depth, &mut active_stmts)?;
                if let Some(overridden) = ops.override_stmt(orig_id)? {
                    active_stmts.remove(&orig_id);
                    stmt_results.push(overridden);
                    continue;
                }
                child_buf.clear();
                let next_depth = depth + 1;
                let mut expr_count = 0usize;
                let mut stmt_count = 0usize;
                for_each_stmt_child_item(&stmt.kind, &mut |child| match child {
                    HirStmtChild::Expr(e) => {
                        expr_count += 1;
                        child_buf.push(CloneFrame::EnterExpr(e, next_depth));
                    }
                    HirStmtChild::Stmt(s) => {
                        stmt_count += 1;
                        child_buf.push(CloneFrame::EnterStmt(s, next_depth));
                    }
                });
                stack.push(CloneFrame::FinishStmt {
                    orig_id,
                    stmt,
                    expr_count,
                    stmt_count,
                });
                stack.extend(child_buf.drain(..).rev());
            }
            CloneFrame::FinishStmt {
                orig_id,
                mut stmt,
                expr_count,
                stmt_count,
            } => {
                active_stmts.remove(&orig_id);
                let expr_split = expr_results.len() - expr_count;
                let stmt_split = stmt_results.len() - stmt_count;
                let mut child_exprs = expr_results.drain(expr_split..);
                let mut child_stmts = stmt_results.drain(stmt_split..);
                map_stmt_children(
                    &mut stmt.kind,
                    &mut |_| {
                        child_exprs
                            .next()
                            .expect("expr count matches map_stmt_children")
                    },
                    &mut |_| {
                        child_stmts
                            .next()
                            .expect("stmt count matches map_stmt_children")
                    },
                );
                drop(child_exprs);
                drop(child_stmts);

                stmt.span = ops.map_span(stmt.span);
                // WARN(spec-reading): clones LocalDecl initializer before calling clone_local so the initializer sees outer bindings rather than the new local, GLSL 4.60 §4.2
                if let HirStmtKind::LocalDecl { ref mut symbol, .. } = stmt.kind {
                    *symbol = ops.clone_local(*symbol)?;
                } else if let HirStmtKind::Switch { ref mut arms, .. } = stmt.kind {
                    for arm in arms {
                        arm.span = ops.map_span(arm.span);
                    }
                }

                ops.post_clone_stmt(orig_id, &mut stmt)?;
                let new_id = ops.alloc_stmt(stmt);
                stmt_results.push(new_id);
            }
        }
    }

    Ok((expr_results, stmt_results))
}

pub(crate) fn clone_expr_into(
    src: &TypedStage,
    dst: &mut TypedStage,
    id: HirExprId,
    hooks: &mut impl HirCloneHooks,
    max_depth: usize,
) -> Result<HirExprId, HirWalkError> {
    let mut ops = CrossStageOps { src, dst, hooks };
    let (exprs, _) = run_clone(&mut ops, vec![CloneFrame::EnterExpr(id, 0)], max_depth)?;
    Ok(exprs[0])
}

pub(crate) fn clone_stmts_into(
    src: &TypedStage,
    dst: &mut TypedStage,
    ids: &[HirStmtId],
    hooks: &mut impl HirCloneHooks,
    max_depth: usize,
) -> Result<Vec<HirStmtId>, HirWalkError> {
    let mut ops = CrossStageOps { src, dst, hooks };
    let initial = ids
        .iter()
        .rev()
        .map(|&id| CloneFrame::EnterStmt(id, 0))
        .collect();
    let (_, stmts) = run_clone(&mut ops, initial, max_depth)?;
    Ok(stmts)
}

pub(crate) fn clone_expr_in_stage(
    stage: &mut TypedStage,
    id: HirExprId,
    sym_map: &BTreeMap<SymbolId, SymbolId>,
    max_depth: usize,
) -> Result<HirExprId, HirWalkError> {
    let mut ops = InStageOps {
        stage,
        sym_map: InStageSymMap::Read(sym_map),
    };
    let (exprs, _) = run_clone(&mut ops, vec![CloneFrame::EnterExpr(id, 0)], max_depth)?;
    Ok(exprs[0])
}

pub(crate) fn clone_stmts_in_stage(
    stage: &mut TypedStage,
    ids: &[HirStmtId],
    sym_map: &mut BTreeMap<SymbolId, SymbolId>,
    max_depth: usize,
) -> Result<Vec<HirStmtId>, HirWalkError> {
    let mut ops = InStageOps {
        stage,
        sym_map: InStageSymMap::Write(sym_map),
    };
    let initial = ids
        .iter()
        .rev()
        .map(|&id| CloneFrame::EnterStmt(id, 0))
        .collect();
    let (_, stmts) = run_clone(&mut ops, initial, max_depth)?;
    Ok(stmts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{AssignOp, BinaryOp};
    use crate::hir::{BarrierMask, Coercion, SwitchCaseValue};
    use crate::stage::StageKind;
    use crate::sym::BuiltinVar;
    use crate::test_util::{
        add_expr, add_expr_at, add_fn, add_main, add_stmt, add_symbol, empty_stage,
    };
    use crate::types::{ArraySize, ScalarTy, Type, VecSize};

    fn expr_variant_tag(kind: &HirExprKind) -> usize {
        match kind {
            HirExprKind::Const(_) => 0,
            HirExprKind::ZeroValue => 1,
            HirExprKind::Symbol(_) => 2,
            HirExprKind::Coerce { .. } => 3,
            HirExprKind::Unary { .. } => 4,
            HirExprKind::Binary { .. } => 5,
            HirExprKind::Assign { .. } => 6,
            HirExprKind::Ternary { .. } => 7,
            HirExprKind::Call { .. } => 8,
            HirExprKind::Index { .. } => 9,
            HirExprKind::Field { .. } => 10,
            HirExprKind::Swizzle { .. } => 11,
            HirExprKind::RuntimeArrayLength { .. } => 12,
            HirExprKind::Compose { .. } => 13,
            HirExprKind::Sequence(_) => 14,
            HirExprKind::SampleImage { .. } => 15,
            HirExprKind::LoadImage { .. } => 16,
            HirExprKind::ImageQuery { .. } => 17,
            HirExprKind::ImageAtomic { .. } => 18,
        }
    }

    fn stmt_variant_tag(kind: &HirStmtKind) -> usize {
        match kind {
            HirStmtKind::Empty => 0,
            HirStmtKind::LocalDecl { .. } => 1,
            HirStmtKind::Expr(_) => 2,
            HirStmtKind::Block(_) => 3,
            HirStmtKind::If { .. } => 4,
            HirStmtKind::Switch { .. } => 5,
            HirStmtKind::Loop { .. } => 6,
            HirStmtKind::Break => 7,
            HirStmtKind::Continue => 8,
            HirStmtKind::Return(_) => 9,
            HirStmtKind::Discard => 10,
            HirStmtKind::Barrier(_) => 11,
            HirStmtKind::ImageStore { .. } => 12,
            HirStmtKind::EmitVertex { .. } => 13,
            HirStmtKind::EndPrimitive { .. } => 14,
        }
    }

    fn build_all_variant_stage() -> (TypedStage, Vec<(HirExprId, Vec<HirExprId>)>, Vec<HirStmtId>) {
        let mut st = empty_stage(StageKind::Fragment);
        let i32_ty = st.types.scalar(ScalarTy::I32);
        let f32_ty = st.types.scalar(ScalarTy::F32);
        let vec2_ty = st.types.vec(ScalarTy::F32, VecSize::Two);
        let sym = add_symbol(&mut st, "v", i32_ty, SymbolKind::Local);
        let dummy_fn = add_fn(&mut st, "callee", Vec::new(), i32_ty, Vec::new(), true);

        let mut expr_cases: Vec<(HirExprId, Vec<HirExprId>)> = Vec::new();
        let mut push_e = |st: &mut TypedStage, kind: HirExprKind, expected: Vec<HirExprId>| {
            let id = st.exprs.alloc(HirExpr {
                kind,
                ty: i32_ty,
                span: Span::new(10, 12),
            });
            expr_cases.push((id, expected));
            id
        };

        push_e(
            &mut st,
            HirExprKind::Const(ConstValue::Composite {
                ty: vec2_ty,
                elements: vec![ConstValue::F32(1.0), ConstValue::F32(2.0)],
            }),
            vec![],
        );
        push_e(&mut st, HirExprKind::ZeroValue, vec![]);
        push_e(&mut st, HirExprKind::Symbol(sym), vec![]);
        let c0 = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(1)), i32_ty);
        push_e(
            &mut st,
            HirExprKind::Coerce {
                expr: c0,
                kind: Coercion::IntToFloat,
            },
            vec![c0],
        );
        let c1 = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(2)), i32_ty);
        push_e(
            &mut st,
            HirExprKind::Unary {
                op: UnaryOp::Neg,
                operand: c1,
            },
            vec![c1],
        );
        let [c2, c3] = [3, 4]
            .map(|value| add_expr(&mut st, HirExprKind::Const(ConstValue::I32(value)), i32_ty));
        push_e(
            &mut st,
            HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: c2,
                rhs: c3,
            },
            vec![c2, c3],
        );
        let [c4, c5] = [5, 6]
            .map(|value| add_expr(&mut st, HirExprKind::Const(ConstValue::I32(value)), i32_ty));
        push_e(
            &mut st,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: c4,
                rhs: c5,
            },
            vec![c4, c5],
        );
        let [c6, c7, c8] = [7, 8, 9]
            .map(|value| add_expr(&mut st, HirExprKind::Const(ConstValue::I32(value)), i32_ty));
        push_e(
            &mut st,
            HirExprKind::Ternary {
                cond: c6,
                then_expr: c7,
                else_expr: c8,
            },
            vec![c6, c7, c8],
        );
        let [c9, c10] = [10, 11]
            .map(|value| add_expr(&mut st, HirExprKind::Const(ConstValue::I32(value)), i32_ty));
        push_e(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::User(dummy_fn),
                args: vec![c9, c10],
            },
            vec![c9, c10],
        );
        let c_ctor = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(12)), f32_ty);
        push_e(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::TypeCtor(vec2_ty),
                args: vec![c_ctor],
            },
            vec![c_ctor],
        );
        let [c11, c12] = [13, 14]
            .map(|value| add_expr(&mut st, HirExprKind::Const(ConstValue::I32(value)), i32_ty));
        push_e(
            &mut st,
            HirExprKind::Index {
                base: c11,
                index: c12,
            },
            vec![c11, c12],
        );
        let c13 = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(15)), i32_ty);
        push_e(
            &mut st,
            HirExprKind::Field {
                base: c13,
                field_index: 1,
            },
            vec![c13],
        );
        let c14 = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(16)), i32_ty);
        push_e(
            &mut st,
            HirExprKind::Swizzle {
                base: c14,
                indices: [0, 1, 0, 0],
                len: 2,
            },
            vec![c14],
        );
        let c15 = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(17)), i32_ty);
        push_e(
            &mut st,
            HirExprKind::RuntimeArrayLength { array: c15 },
            vec![c15],
        );
        let [c16, c17] = [18, 19]
            .map(|value| add_expr(&mut st, HirExprKind::Const(ConstValue::I32(value)), i32_ty));
        push_e(
            &mut st,
            HirExprKind::Compose {
                ty: vec2_ty,
                components: vec![c16, c17],
            },
            vec![c16, c17],
        );
        let [c18, c19] = [20, 21]
            .map(|value| add_expr(&mut st, HirExprKind::Const(ConstValue::I32(value)), i32_ty));
        push_e(
            &mut st,
            HirExprKind::Sequence(vec![c18, c19]),
            vec![c18, c19],
        );

        let [t0, s0, co0, ai0, of0, ddx0, ddy0, dr0] = [22, 23, 24, 25, 26, 27, 28, 29]
            .map(|value| add_expr(&mut st, HirExprKind::Const(ConstValue::I32(value)), i32_ty));
        push_e(
            &mut st,
            HirExprKind::SampleImage {
                texture: t0,
                sampler: s0,
                coord: co0,
                array_index: Some(ai0),
                offset: Some(of0),
                lod: SampleLod::Gradient {
                    ddx: ddx0,
                    ddy: ddy0,
                },
                depth_ref: Some(dr0),
                gather_component: Some(1),
                clamp_to_edge: true,
            },
            vec![t0, s0, co0, ai0, of0, ddx0, ddy0, dr0],
        );
        let [t1, s1, co1, ex1] = [30, 31, 32, 33]
            .map(|value| add_expr(&mut st, HirExprKind::Const(ConstValue::I32(value)), i32_ty));
        push_e(
            &mut st,
            HirExprKind::SampleImage {
                texture: t1,
                sampler: s1,
                coord: co1,
                array_index: None,
                offset: None,
                lod: SampleLod::Exact(ex1),
                depth_ref: None,
                gather_component: None,
                clamp_to_edge: false,
            },
            vec![t1, s1, co1, ex1],
        );
        let [t2, s2, co2, bi2] = [34, 35, 36, 37]
            .map(|value| add_expr(&mut st, HirExprKind::Const(ConstValue::I32(value)), i32_ty));
        push_e(
            &mut st,
            HirExprKind::SampleImage {
                texture: t2,
                sampler: s2,
                coord: co2,
                array_index: None,
                offset: None,
                lod: SampleLod::Bias(bi2),
                depth_ref: None,
                gather_component: None,
                clamp_to_edge: false,
            },
            vec![t2, s2, co2, bi2],
        );

        let [li, lc, lai, lsmp, llvl, captured_coord, compare, value] =
            [38, 39, 40, 41, 42, 46, 47, 48]
                .map(|value| add_expr(&mut st, HirExprKind::Const(ConstValue::I32(value)), i32_ty));
        let coord_capture = Some(ImageCoordCapture {
            symbol: sym,
            value: captured_coord,
        });
        push_e(
            &mut st,
            HirExprKind::LoadImage {
                image: li,
                coord: lc,
                array_index: Some(lai),
                sample: Some(lsmp),
                level: Some(llvl),
                coord_capture,
            },
            vec![li, captured_coord, lc, lai, lsmp, llvl],
        );
        push_e(
            &mut st,
            HirExprKind::ImageAtomic {
                op: ImageAtomicOp::CompSwap { compare },
                operands: ImageAtomicOperands {
                    image: li,
                    position: lc,
                    array_index: Some(lai),
                    sample: Some(lsmp),
                    coord_capture,
                },
                value,
            },
            vec![li, captured_coord, lc, lai, lsmp, compare, value],
        );
        let [qi, ql] = [43, 44]
            .map(|value| add_expr(&mut st, HirExprKind::Const(ConstValue::I32(value)), i32_ty));
        push_e(
            &mut st,
            HirExprKind::ImageQuery {
                image: qi,
                query: ImageQueryKind::Size { level: Some(ql) },
            },
            vec![qi, ql],
        );
        let qi2 = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(45)), i32_ty);
        push_e(
            &mut st,
            HirExprKind::ImageQuery {
                image: qi2,
                query: ImageQueryKind::NumLevels,
            },
            vec![qi2],
        );

        let mut all_stmts = Vec::new();
        let e_local = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(50)), i32_ty);
        let e_expr = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(51)), i32_ty);
        let e_if = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(52)), i32_ty);
        let e_sw = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(53)), i32_ty);
        let e_lp = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(54)), i32_ty);
        let e_ret = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(55)), i32_ty);
        let [e_is_img, e_is_c, e_is_a, e_is_v] = [56, 57, 58, 59]
            .map(|value| add_expr(&mut st, HirExprKind::Const(ConstValue::I32(value)), i32_ty));
        let [sb, st_then, st_else, st_arm, st_init, st_body, st_cont] =
            std::array::from_fn(|_| add_stmt(&mut st, HirStmtKind::Empty));

        let stmt_kinds = vec![
            HirStmtKind::Empty,
            HirStmtKind::LocalDecl {
                symbol: sym,
                init: Some(e_local),
            },
            HirStmtKind::Expr(e_expr),
            HirStmtKind::Block(vec![sb]),
            HirStmtKind::If {
                cond: e_if,
                then_body: vec![st_then],
                else_body: vec![st_else],
            },
            HirStmtKind::Switch {
                selector: e_sw,
                arms: vec![SwitchArm {
                    value: SwitchCaseValue::I32(1),
                    body: vec![st_arm],
                    fall_through: false,
                    span: Span::new(20, 25),
                }],
            },
            HirStmtKind::Loop {
                init: vec![st_init],
                cond: Some(e_lp),
                post_test: false,
                body: vec![st_body],
                continuing: vec![st_cont],
            },
            HirStmtKind::Break,
            HirStmtKind::Continue,
            HirStmtKind::Return(Some(e_ret)),
            HirStmtKind::Discard,
            HirStmtKind::Barrier(BarrierMask::default()),
            HirStmtKind::ImageStore {
                image: e_is_img,
                coord: e_is_c,
                array_index: Some(e_is_a),
                value: e_is_v,
            },
            HirStmtKind::EmitVertex { stream: 0 },
            HirStmtKind::EndPrimitive { stream: 0 },
        ];
        for (i, kind) in stmt_kinds.into_iter().enumerate() {
            let sid = st.stmts.alloc(HirStmt {
                kind,
                span: Span::new(100 + i as u32, 101 + i as u32),
            });
            all_stmts.push(sid);
        }

        (st, expr_cases, all_stmts)
    }

    #[test]
    fn every_hir_expr_and_stmt_variant_visited_and_mapped() {
        let (mut st, expr_cases, all_stmts) = build_all_variant_stage();

        let mut seen_expr_tags = [false; 19];
        for &(eid, ref expected) in &expr_cases {
            let tag = expr_variant_tag(&st.exprs.get(eid).kind);
            seen_expr_tags[tag] = true;

            let mut got = Vec::new();
            for_each_expr_child(&st.exprs.get(eid).kind, &mut |c| got.push(c));
            assert_eq!(got, *expected, "for_each_expr_child mismatch for {eid:?}");

            let mut cloned_kind = st.exprs.get(eid).kind.clone();
            map_expr_children(&mut cloned_kind, &mut |c| {
                HirExprId::from_raw(c.raw() + 1000)
            });
            let mut remapped = Vec::new();
            for_each_expr_child(&cloned_kind, &mut |c| remapped.push(c));
            let expected_mapped: Vec<HirExprId> = expected
                .iter()
                .map(|c| HirExprId::from_raw(c.raw() + 1000))
                .collect();
            assert_eq!(remapped, expected_mapped);
        }
        assert!(
            seen_expr_tags.iter().all(|&b| b),
            "missing HirExprKind variant"
        );

        let mut seen_stmt_tags = [false; 15];
        for &sid in &all_stmts {
            let tag = stmt_variant_tag(&st.stmts.get(sid).kind);
            seen_stmt_tags[tag] = true;

            let mut remap_expr = |e: HirExprId| HirExprId::from_raw(e.raw() + 500);
            let mut remap_stmt = |s: HirStmtId| HirStmtId::from_raw(s.raw() + 500);
            let mut expected = Vec::new();
            for_each_stmt_child_item(&st.stmts.get(sid).kind, &mut |child| {
                expected.push(match child {
                    HirStmtChild::Expr(e) => HirStmtChild::Expr(remap_expr(e)),
                    HirStmtChild::Stmt(s) => HirStmtChild::Stmt(remap_stmt(s)),
                });
            });

            let mut cloned_kind = st.stmts.get(sid).kind.clone();
            map_stmt_children(&mut cloned_kind, &mut remap_expr, &mut remap_stmt);
            let mut actual = Vec::new();
            for_each_stmt_child_item(&cloned_kind, &mut |child| actual.push(child));
            assert_eq!(actual, expected);
        }
        assert!(
            seen_stmt_tags.iter().all(|&b| b),
            "missing HirStmtKind variant"
        );

        let mut visited_stmts = BTreeSet::new();
        struct AllRec<'a>(&'a mut BTreeSet<HirStmtId>);
        impl HirVisitor for AllRec<'_> {
            fn visit_stmt(&mut self, _stage: &TypedStage, id: HirStmtId) -> VisitControl {
                self.0.insert(id);
                VisitControl::Continue
            }
        }
        visit_stmts(&st, &all_stmts, &mut AllRec(&mut visited_stmts)).unwrap();
        for &sid in &all_stmts {
            assert!(visited_stmts.contains(&sid));
        }

        // Verify in-stage cloning covers all 19 expr variants and 15 stmt variants without aliasing.
        let mut sym_map = BTreeMap::new();
        for &(eid, _) in &expr_cases {
            let cloned = clone_expr_in_stage(&mut st, eid, &sym_map, 64).unwrap();
            assert_ne!(cloned, eid);
            let mut orig_children = Vec::new();
            let mut cloned_children = Vec::new();
            for_each_expr_child(&st.exprs.get(eid).kind, &mut |c| orig_children.push(c));
            for_each_expr_child(&st.exprs.get(cloned).kind, &mut |c| {
                cloned_children.push(c);
            });
            assert_eq!(orig_children.len(), cloned_children.len());
            for (o, c) in orig_children.iter().zip(&cloned_children) {
                assert_ne!(o, c, "child of {eid:?} was aliased instead of cloned");
            }
        }
        let cloned_stmts = clone_stmts_in_stage(&mut st, &all_stmts, &mut sym_map, 64).unwrap();
        assert_eq!(cloned_stmts.len(), all_stmts.len());
    }

    #[test]
    fn visitor_traversal_order_skip_and_stmt_only() {
        let mut st = empty_stage(StageKind::Vertex);
        let ty = st.types.scalar(ScalarTy::I32);
        let e1 = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(1)), ty);
        let e2 = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(2)), ty);
        let bin = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: e1,
                rhs: e2,
            },
            ty,
            span: Span::SYNTHETIC,
        });
        let s_init = st.stmts.alloc(HirStmt {
            kind: HirStmtKind::Empty,
            span: Span::SYNTHETIC,
        });
        let s_body = st.stmts.alloc(HirStmt {
            kind: HirStmtKind::Return(None),
            span: Span::SYNTHETIC,
        });
        let s_cont = st.stmts.alloc(HirStmt {
            kind: HirStmtKind::Empty,
            span: Span::SYNTHETIC,
        });
        let s_loop = st.stmts.alloc(HirStmt {
            kind: HirStmtKind::Loop {
                init: vec![s_init],
                cond: Some(bin),
                post_test: false,
                body: vec![s_body],
                continuing: vec![s_cont],
            },
            span: Span::SYNTHETIC,
        });

        #[derive(Default)]
        struct Log(Vec<String>);
        impl HirVisitor for Log {
            fn visit_stmt(&mut self, _: &TypedStage, id: HirStmtId) -> VisitControl {
                self.0.push(format!("+S{}", id.raw()));
                VisitControl::Continue
            }
            fn leave_stmt(&mut self, _: &TypedStage, id: HirStmtId) -> VisitControl {
                self.0.push(format!("-S{}", id.raw()));
                VisitControl::Continue
            }
            fn visit_expr(&mut self, _: &TypedStage, id: HirExprId) -> VisitControl {
                self.0.push(format!("+E{}", id.raw()));
                VisitControl::Continue
            }
            fn leave_expr(&mut self, _: &TypedStage, id: HirExprId) -> VisitControl {
                self.0.push(format!("-E{}", id.raw()));
                VisitControl::Continue
            }
        }

        let mut log = Log::default();
        visit_stmts(&st, &[s_loop], &mut log).unwrap();
        assert_eq!(
            log.0,
            vec![
                format!("+S{}", s_loop.raw()),
                format!("+S{}", s_init.raw()),
                format!("-S{}", s_init.raw()),
                format!("+E{}", bin.raw()),
                format!("+E{}", e1.raw()),
                format!("-E{}", e1.raw()),
                format!("+E{}", e2.raw()),
                format!("-E{}", e2.raw()),
                format!("-E{}", bin.raw()),
                format!("+S{}", s_body.raw()),
                format!("-S{}", s_body.raw()),
                format!("+S{}", s_cont.raw()),
                format!("-S{}", s_cont.raw()),
                format!("-S{}", s_loop.raw()),
            ]
        );

        // SkipChildren on `bin` skips `e1` and `e2` while continuing sibling statements.
        struct SkipBin {
            skip: HirExprId,
            seen_e: Vec<HirExprId>,
            seen_s: Vec<HirStmtId>,
        }
        impl HirVisitor for SkipBin {
            fn visit_stmt(&mut self, _: &TypedStage, id: HirStmtId) -> VisitControl {
                self.seen_s.push(id);
                VisitControl::Continue
            }
            fn visit_expr(&mut self, _: &TypedStage, id: HirExprId) -> VisitControl {
                self.seen_e.push(id);
                if id == self.skip {
                    VisitControl::SkipChildren
                } else {
                    VisitControl::Continue
                }
            }
        }
        let mut sk = SkipBin {
            skip: bin,
            seen_e: Vec::new(),
            seen_s: Vec::new(),
        };
        visit_stmts(&st, &[s_loop], &mut sk).unwrap();
        assert_eq!(sk.seen_e, vec![bin]);
        assert_eq!(sk.seen_s, vec![s_loop, s_init, s_body, s_cont]);

        // Statement-only scan skips all expressions.
        struct FindReturn(bool, usize);
        impl HirVisitor for FindReturn {
            fn visit_stmt(&mut self, stage: &TypedStage, id: HirStmtId) -> VisitControl {
                if matches!(stage.stmts.get(id).kind, HirStmtKind::Return(_)) {
                    self.0 = true;
                    return VisitControl::Stop;
                }
                VisitControl::Continue
            }
            fn visit_expr(&mut self, _: &TypedStage, _: HirExprId) -> VisitControl {
                self.1 += 1;
                VisitControl::Continue
            }
        }
        let mut fr = FindReturn(false, 0);
        visit_stmts_with_opts(
            &st,
            &[s_loop],
            VisitOpts {
                visit_exprs: false,
                ..VisitOpts::default()
            },
            &mut fr,
        )
        .unwrap();
        assert!(fr.0);
        assert_eq!(fr.1, 0);
    }

    #[test]
    fn visitor_early_exit_stops_immediately() {
        let mut st = empty_stage(StageKind::Fragment);
        let ty = st.types.scalar(ScalarTy::I32);
        let e1 = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(1)), ty);
        let e2 = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(2)), ty);
        let e3 = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(3)), ty);
        let seq = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Sequence(vec![e1, e2, e3]),
            ty,
            span: Span::SYNTHETIC,
        });

        struct StopAt {
            target: HirExprId,
            visited: Vec<HirExprId>,
        }
        impl HirVisitor for StopAt {
            fn visit_expr(&mut self, _: &TypedStage, id: HirExprId) -> VisitControl {
                self.visited.push(id);
                if id == self.target {
                    VisitControl::Stop
                } else {
                    VisitControl::Continue
                }
            }
        }
        let mut v = StopAt {
            target: e1,
            visited: Vec::new(),
        };
        visit_expr(&st, seq, &mut v).unwrap();
        assert_eq!(v.visited, vec![seq, e1]);
    }

    #[test]
    fn clone_in_stage_alpha_renames_locals_and_loop_init_before_cond() {
        let mut st = empty_stage(StageKind::Fragment);
        let i32_ty = st.types.scalar(ScalarTy::I32);
        let f32_ty = st.types.scalar(ScalarTy::F32);
        let outer = add_symbol(&mut st, "i", i32_ty, SymbolKind::Local);
        let outer_mapped = add_symbol(&mut st, "i_f", f32_ty, SymbolKind::Local);
        let loop_var = add_symbol(&mut st, "k", i32_ty, SymbolKind::Local);

        let init_expr = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(outer),
            ty: i32_ty,
            span: Span::SYNTHETIC,
        });
        let decl = st.stmts.alloc(HirStmt {
            kind: HirStmtKind::LocalDecl {
                symbol: loop_var,
                init: Some(init_expr),
            },
            span: Span::SYNTHETIC,
        });
        let cond = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(loop_var),
            ty: i32_ty,
            span: Span::SYNTHETIC,
        });
        let body_use = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(loop_var),
            ty: i32_ty,
            span: Span::SYNTHETIC,
        });
        let body_stmt = st.stmts.alloc(HirStmt {
            kind: HirStmtKind::Expr(body_use),
            span: Span::SYNTHETIC,
        });
        let lp = st.stmts.alloc(HirStmt {
            kind: HirStmtKind::Loop {
                init: vec![decl],
                cond: Some(cond),
                post_test: false,
                body: vec![body_stmt],
                continuing: Vec::new(),
            },
            span: Span::SYNTHETIC,
        });

        let mut sym_map = BTreeMap::from([(outer, outer_mapped)]);
        let cloned_lp = clone_stmts_in_stage(&mut st, &[lp], &mut sym_map, 64).unwrap()[0];
        let new_loop_var = sym_map[&loop_var];
        assert_ne!(new_loop_var, loop_var);

        let HirStmtKind::Loop {
            init, cond, body, ..
        } = st.stmts.get(cloned_lp).kind.clone()
        else {
            panic!("expected Loop");
        };
        let HirStmtKind::LocalDecl {
            symbol,
            init: Some(new_init),
        } = st.stmts.get(init[0]).kind
        else {
            panic!("expected LocalDecl");
        };
        assert_eq!(symbol, new_loop_var);
        assert_eq!(
            st.exprs.get(new_init).kind,
            HirExprKind::Symbol(outer_mapped)
        );
        assert_eq!(st.exprs.get(new_init).ty, f32_ty);

        let new_cond = cond.unwrap();
        assert_eq!(
            st.exprs.get(new_cond).kind,
            HirExprKind::Symbol(new_loop_var)
        );
        let HirStmtKind::Expr(new_body_use) = st.stmts.get(body[0]).kind else {
            panic!("expected Expr");
        };
        assert_eq!(
            st.exprs.get(new_body_use).kind,
            HirExprKind::Symbol(new_loop_var)
        );

        // LocalDecl clones its initializer before binding the new local symbol.
        let shadow_init = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(outer),
            ty: i32_ty,
            span: Span::SYNTHETIC,
        });
        let shadow_decl = st.stmts.alloc(HirStmt {
            kind: HirStmtKind::LocalDecl {
                symbol: outer,
                init: Some(shadow_init),
            },
            span: Span::SYNTHETIC,
        });
        let mut shadow_map = BTreeMap::from([(outer, outer_mapped)]);
        let cloned_shadow =
            clone_stmts_in_stage(&mut st, &[shadow_decl], &mut shadow_map, 64).unwrap()[0];
        let HirStmtKind::LocalDecl {
            symbol: shadow_sym,
            init: Some(cloned_shadow_init),
        } = st.stmts.get(cloned_shadow).kind
        else {
            panic!("expected LocalDecl");
        };
        assert_ne!(shadow_sym, outer_mapped);
        assert_eq!(shadow_map[&outer], shadow_sym);
        assert_eq!(
            st.exprs.get(cloned_shadow_init).kind,
            HirExprKind::Symbol(outer_mapped)
        );
    }

    #[test]
    fn clone_cross_stage_remaps_types_symbols_funcs_spans_and_post_hooks() {
        let mut src = empty_stage(StageKind::Geometry);
        let mut dst = empty_stage(StageKind::Vertex);
        // Offset dst arenas so indices do not accidentally match src.
        let _pad_ty = dst.types.scalar(ScalarTy::Bool);
        let _pad_sym = add_symbol(&mut dst, "pad", _pad_ty, SymbolKind::Local);
        let _pad_fn = add_fn(&mut dst, "pad_fn", Vec::new(), _pad_ty, Vec::new(), false);

        let src_i32 = src.types.scalar(ScalarTy::I32);
        let src_arr_rt = src.types.intern(Type::Array {
            elem: src_i32,
            size: ArraySize::Runtime,
            stride: None,
        });
        let src_vec2 = src.types.vec(ScalarTy::I32, VecSize::Two);
        let src_arr_sym = add_symbol(&mut src, "gl_in", src_arr_rt, SymbolKind::StageInput);
        let src_callee = add_fn(&mut src, "helper_g", Vec::new(), src_i32, Vec::new(), true);

        let dst_i32 = dst.types.scalar(ScalarTy::I32);
        let dst_arr_sized = dst.types.intern(Type::Array {
            elem: dst_i32,
            size: ArraySize::Constant(3),
            stride: None,
        });
        let dst_arr_sym = add_symbol(&mut dst, "gl_in", dst_arr_sized, SymbolKind::GlobalPrivate);
        let dst_callee = add_fn(&mut dst, "helper_v", Vec::new(), dst_i32, Vec::new(), true);

        let e_arr = src.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(src_arr_sym),
            ty: src_arr_rt,
            span: Span::new(1, 5),
        });
        let e_len = src.exprs.alloc(HirExpr {
            kind: HirExprKind::RuntimeArrayLength { array: e_arr },
            ty: src_i32,
            span: Span::new(6, 10),
        });
        let e_const = src.exprs.alloc(HirExpr {
            kind: HirExprKind::Const(ConstValue::Composite {
                ty: src_vec2,
                elements: vec![ConstValue::I32(1), ConstValue::I32(2)],
            }),
            ty: src_vec2,
            span: Span::new(11, 15),
        });
        let e_call = src.exprs.alloc(HirExpr {
            kind: HirExprKind::Call {
                target: CallTarget::User(src_callee),
                args: vec![e_len, e_const],
            },
            ty: src_i32,
            span: Span::new(16, 20),
        });
        let s_sw = src.stmts.alloc(HirStmt {
            kind: HirStmtKind::Switch {
                selector: e_call,
                arms: vec![SwitchArm {
                    value: SwitchCaseValue::Default,
                    body: Vec::new(),
                    fall_through: false,
                    span: Span::new(21, 25),
                }],
            },
            span: Span::new(20, 30),
        });

        struct TestHooks {
            type_cache: BTreeMap<TypeId, TypeId>,
            sym_map: BTreeMap<SymbolId, SymbolId>,
            func_map: BTreeMap<HirFuncId, HirFuncId>,
            span_offset: u32,
        }
        impl HirCloneHooks for TestHooks {
            fn map_type(
                &mut self,
                src: &TypedStage,
                dst: &mut TypedStage,
                ty: TypeId,
            ) -> Result<TypeId, HirWalkError> {
                dst.types
                    .import_from(&src.types, ty, &mut self.type_cache, 32)
                    .map_err(|()| HirWalkError::HookFailed)
            }
            fn map_span(&mut self, span: Span) -> Span {
                Span::new(span.start + self.span_offset, span.end + self.span_offset)
            }
            fn map_symbol(
                &mut self,
                _src: &TypedStage,
                _dst: &mut TypedStage,
                sym: SymbolId,
            ) -> Result<SymbolId, HirWalkError> {
                self.sym_map
                    .get(&sym)
                    .copied()
                    .ok_or(HirWalkError::HookFailed)
            }
            fn map_func(
                &mut self,
                _src: &TypedStage,
                _dst: &mut TypedStage,
                func: HirFuncId,
                _span: Span,
            ) -> Result<HirFuncId, HirWalkError> {
                self.func_map
                    .get(&func)
                    .copied()
                    .ok_or(HirWalkError::HookFailed)
            }
            fn clone_local(
                &mut self,
                src: &TypedStage,
                dst: &mut TypedStage,
                sym: SymbolId,
            ) -> Result<SymbolId, HirWalkError> {
                let mut cloned = src.symbols.symbols.get(sym).clone();
                cloned.ty = self.map_type(src, dst, cloned.ty)?;
                let id = dst.symbols.symbols.alloc(cloned);
                self.sym_map.insert(sym, id);
                Ok(id)
            }
            fn post_clone_expr(
                &mut self,
                _src: &TypedStage,
                dst: &mut TypedStage,
                _orig_id: HirExprId,
                cloned: &mut HirExpr,
            ) -> Result<(), HirWalkError> {
                if let HirExprKind::RuntimeArrayLength { array } = cloned.kind
                    && let Type::Array {
                        size: ArraySize::Constant(n),
                        ..
                    } = *dst.types.get(dst.exprs.get(array).ty)
                {
                    cloned.kind = HirExprKind::Const(ConstValue::I32(n as i32));
                }
                Ok(())
            }
        }

        let mut hooks = TestHooks {
            type_cache: BTreeMap::new(),
            sym_map: BTreeMap::from([(src_arr_sym, dst_arr_sym)]),
            func_map: BTreeMap::from([(src_callee, dst_callee)]),
            span_offset: 100,
        };
        let cloned_sw = clone_stmts_into(&src, &mut dst, &[s_sw], &mut hooks, 64).unwrap()[0];
        assert_eq!(dst.stmts.get(cloned_sw).span, Span::new(120, 130));
        let HirStmtKind::Switch { selector, arms } = dst.stmts.get(cloned_sw).kind.clone() else {
            panic!("expected Switch");
        };
        assert_eq!(arms[0].span, Span::new(121, 125));
        let HirExprKind::Call { target, args } = dst.exprs.get(selector).kind.clone() else {
            panic!("expected Call");
        };
        assert_eq!(target, CallTarget::User(dst_callee));
        assert_eq!(
            dst.exprs.get(args[0]).kind,
            HirExprKind::Const(ConstValue::I32(3))
        );
        let dst_vec2 = dst.types.vec(ScalarTy::I32, VecSize::Two);
        assert_eq!(
            dst.exprs.get(args[1]).kind,
            HirExprKind::Const(ConstValue::Composite {
                ty: dst_vec2,
                elements: vec![ConstValue::I32(1), ConstValue::I32(2)],
            })
        );
    }

    #[test]
    fn clone_cross_stage_remaps_image_coord_capture_and_its_projections() {
        use crate::types::{ImageDim, ImageFormat, SampledKind, StorageAccess};

        struct PreserveSymbolIdentity(BTreeMap<SymbolId, SymbolId>);

        impl HirCloneHooks for PreserveSymbolIdentity {
            fn map_symbol(
                &mut self,
                src: &TypedStage,
                dst: &mut TypedStage,
                sym: SymbolId,
            ) -> Result<SymbolId, HirWalkError> {
                Ok(*self.0.entry(sym).or_insert_with(|| {
                    dst.symbols
                        .symbols
                        .alloc(src.symbols.symbols.get(sym).clone())
                }))
            }

            fn clone_local(
                &mut self,
                _src: &TypedStage,
                _dst: &mut TypedStage,
                _sym: SymbolId,
            ) -> Result<SymbolId, HirWalkError> {
                panic!("scoped image captures are not local declarations")
            }
        }

        let mut src = empty_stage(StageKind::Geometry);
        let scalar = src.types.scalar(ScalarTy::I32);
        let coord_ty = src.types.vec(ScalarTy::I32, VecSize::Two);
        let texel_ty = src.types.vec(ScalarTy::I32, VecSize::Four);
        let image_ty = src.types.intern(Type::Image {
            dim: ImageDim::D1,
            arrayed: true,
            multisampled: false,
            kind: SampledKind::Sint,
            format: ImageFormat::R32i,
            access: StorageAccess::ATOMIC,
        });
        let image_sym = add_symbol(&mut src, "img", image_ty, SymbolKind::StorageImage);
        let capture_sym = add_symbol(&mut src, "captured", coord_ty, SymbolKind::Local);
        let image = add_expr(&mut src, HirExprKind::Symbol(image_sym), image_ty);
        let captured_value = add_expr(&mut src, HirExprKind::ZeroValue, coord_ty);
        let bound_coord = add_expr(&mut src, HirExprKind::Symbol(capture_sym), coord_ty);
        let [position, layer] = [0, 1].map(|component| {
            add_expr(
                &mut src,
                HirExprKind::Swizzle {
                    base: bound_coord,
                    indices: [component, 0, 0, 0],
                    len: 1,
                },
                scalar,
            )
        });
        let coord_capture = Some(ImageCoordCapture {
            symbol: capture_sym,
            value: captured_value,
        });
        let value = add_expr(&mut src, HirExprKind::Const(ConstValue::I32(4)), scalar);
        let atomic = add_expr(
            &mut src,
            HirExprKind::ImageAtomic {
                op: ImageAtomicOp::Add,
                operands: ImageAtomicOperands {
                    image,
                    position,
                    array_index: Some(layer),
                    sample: None,
                    coord_capture,
                },
                value,
            },
            scalar,
        );
        let load = add_expr(
            &mut src,
            HirExprKind::LoadImage {
                image,
                coord: position,
                array_index: Some(layer),
                sample: None,
                level: None,
                coord_capture,
            },
            texel_ty,
        );

        assert_eq!(expr_has_side_effects(&src, atomic, None), Ok(true));
        assert_eq!(is_trivially_pure_expr(&src, atomic, None), Ok(false));
        assert_eq!(expr_root_symbol(&src, atomic), Ok(None));

        let mut dst = empty_stage(StageKind::Vertex);
        dst.types = src.types.clone();
        add_symbol(&mut dst, "pad", scalar, SymbolKind::Local);
        let mut hooks = PreserveSymbolIdentity(BTreeMap::new());
        for id in [atomic, load] {
            let cloned = clone_expr_into(&src, &mut dst, id, &mut hooks, 64).unwrap();
            let (capture, position, layer) = match dst.exprs.get(cloned).kind {
                HirExprKind::ImageAtomic { operands, .. } => (
                    operands.coord_capture.unwrap(),
                    operands.position,
                    operands.array_index.unwrap(),
                ),
                HirExprKind::LoadImage {
                    coord_capture,
                    coord,
                    array_index,
                    ..
                } => (coord_capture.unwrap(), coord, array_index.unwrap()),
                _ => panic!("expected a captured image operation"),
            };
            assert_ne!(capture.symbol, capture_sym);
            assert_eq!(capture.symbol, hooks.0[&capture_sym]);
            assert_eq!(dst.exprs.get(capture.value).kind, HirExprKind::ZeroValue);
            assert_eq!(dst.exprs.get(capture.value).ty, coord_ty);
            let [position_base, layer_base] = [position, layer].map(|projection| {
                let HirExprKind::Swizzle { base, .. } = dst.exprs.get(projection).kind else {
                    panic!("expected a swizzle of the bound coordinate");
                };
                assert_eq!(
                    dst.exprs.get(base).kind,
                    HirExprKind::Symbol(capture.symbol)
                );
                base
            });
            assert_ne!(position_base, layer_base);
        }
    }

    #[test]
    fn authored_symbol_use_scopes_distinguish_arena_order_and_live_uses() {
        let mut st = empty_stage(StageKind::Fragment);
        let ty = st.types.scalar(ScalarTy::F32);
        let void_ty = st.types.intern(Type::Void);
        let symbol = add_symbol(&mut st, "value", ty, SymbolKind::StageInput);
        let synthetic = add_expr(&mut st, HirExprKind::Symbol(symbol), ty);
        let synthetic_stmt = add_stmt(&mut st, HirStmtKind::Expr(synthetic));
        let main = add_main(&mut st, vec![synthetic_stmt], true);
        let scopes = [
            SymbolUseScope::Arena,
            SymbolUseScope::Static,
            SymbolUseScope::Reachable,
        ];
        for scope in scopes {
            assert_eq!(find_authored_symbol_use_span(&st, symbol, scope), Ok(None));
        }

        let arena_span = Span::new(40, 45);
        let dead_span = Span::new(10, 15);
        let first_live_span = Span::new(20, 25);
        let later_live_span = Span::new(30, 35);
        add_expr_at(&mut st, HirExprKind::Symbol(symbol), ty, arena_span);
        let dead = add_expr_at(&mut st, HirExprKind::Symbol(symbol), ty, dead_span);
        let dead_stmt = add_stmt(&mut st, HirStmtKind::Expr(dead));
        add_fn(&mut st, "uncalled", vec![], void_ty, vec![dead_stmt], false);
        for span in [later_live_span, first_live_span] {
            let live = add_expr_at(&mut st, HirExprKind::Symbol(symbol), ty, span);
            let stmt = add_stmt(&mut st, HirStmtKind::Expr(live));
            st.functions.get_mut(main).body.push(stmt);
        }

        for (scope, span) in scopes
            .into_iter()
            .zip([arena_span, dead_span, first_live_span])
        {
            assert_eq!(
                find_authored_symbol_use_span(&st, symbol, scope),
                Ok(Some(span))
            );
        }
    }

    #[test]
    fn authored_symbol_use_counts_block_member_reached_from_global_initializer() {
        let mut st = empty_stage(StageKind::Fragment);
        let ty = st.types.scalar(ScalarTy::F32);
        let block = add_symbol(&mut st, "Block", ty, SymbolKind::StageInput);
        let member = add_symbol(
            &mut st,
            "member",
            ty,
            SymbolKind::InterfaceBlockMember {
                block,
                field_index: 0,
            },
        );
        let global = add_symbol(&mut st, "value", ty, SymbolKind::GlobalPrivate);
        let span = Span::new(10, 16);
        let member_expr = add_expr_at(&mut st, HirExprKind::Symbol(member), ty, span);
        let ret = add_stmt(&mut st, HirStmtKind::Return(Some(member_expr)));
        let initializer = add_fn(&mut st, "initialize", vec![], ty, vec![ret], false);
        let call = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::User(initializer),
                args: vec![],
            },
            ty,
        );
        st.global_inits.push((global, call));
        add_main(&mut st, vec![], true);

        assert_eq!(
            find_authored_symbol_use_span(&st, member, SymbolUseScope::Arena),
            Ok(Some(span))
        );
        assert_eq!(
            find_authored_symbol_use_span(&st, block, SymbolUseScope::Arena),
            Ok(None)
        );
        for scope in [SymbolUseScope::Static, SymbolUseScope::Reachable] {
            assert_eq!(
                find_authored_symbol_use_span(&st, block, scope),
                Ok(Some(span))
            );
        }

        let init_span = Span::new(2, 8);
        let direct = add_expr_at(&mut st, HirExprKind::Symbol(member), ty, init_span);
        st.global_inits[0].1 = direct;
        for scope in [SymbolUseScope::Static, SymbolUseScope::Reachable] {
            assert_eq!(
                find_authored_symbol_use_span(&st, block, scope),
                Ok(Some(init_span))
            );
        }
    }

    #[test]
    fn authored_symbol_use_walk_propagates_errors_in_selected_scope() {
        let mut st = empty_stage(StageKind::Fragment);
        let ty = st.types.scalar(ScalarTy::F32);
        let void_ty = st.types.intern(Type::Void);
        let symbol = add_symbol(&mut st, "value", ty, SymbolKind::StageInput);
        let invalid_expr = HirExprId::from_raw(0);
        let stmt = add_stmt(&mut st, HirStmtKind::Expr(invalid_expr));
        add_fn(&mut st, "uncalled", vec![], void_ty, vec![stmt], false);
        add_main(&mut st, vec![], true);

        assert_eq!(
            find_authored_symbol_use_span(&st, symbol, SymbolUseScope::Static),
            Err(HirWalkError::OutOfBoundsExpr { id: invalid_expr })
        );
        assert_eq!(
            find_authored_symbol_use_span(&st, symbol, SymbolUseScope::Reachable),
            Ok(None)
        );
    }

    #[test]
    fn collect_reachable_symbols_covers_roots_and_block_member_disagreements() {
        let mut st = empty_stage(StageKind::Fragment);
        let f32_ty = st.types.scalar(ScalarTy::F32);
        let void_ty = st.types.intern(Type::Void);

        let ubo_blk = add_symbol(
            &mut st,
            "Ubo",
            f32_ty,
            SymbolKind::UniformBlock {
                block_name: "Ubo".to_owned(),
            },
        );
        let ubo_mem = add_symbol(
            &mut st,
            "u_a",
            f32_ty,
            SymbolKind::UniformBlockMember {
                block: ubo_blk,
                field_index: 0,
            },
        );
        let iface_blk = add_symbol(&mut st, "Iface", f32_ty, SymbolKind::StageInput);
        let iface_mem = add_symbol(
            &mut st,
            "v_a",
            f32_ty,
            SymbolKind::InterfaceBlockMember {
                block: iface_blk,
                field_index: 0,
            },
        );
        let helper_sym = add_symbol(&mut st, "u_helper", f32_ty, SymbolKind::UniformLoose);

        let e_helper = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(helper_sym),
            ty: f32_ty,
            span: Span::SYNTHETIC,
        });
        let s_helper = st.stmts.alloc(HirStmt {
            kind: HirStmtKind::Expr(e_helper),
            span: Span::SYNTHETIC,
        });
        // `f_called` is NOT marked reachable, exercising `LiveFromEntryOrFallback` vs `Flagged*`.
        let f_called = add_fn(
            &mut st,
            "called",
            Vec::new(),
            void_ty,
            vec![s_helper],
            false,
        );

        let e_ubo = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(ubo_mem),
            ty: f32_ty,
            span: Span::SYNTHETIC,
        });
        let e_iface = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(iface_mem),
            ty: f32_ty,
            span: Span::SYNTHETIC,
        });
        let e_call = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Call {
                target: CallTarget::User(f_called),
                args: vec![e_ubo, e_iface],
            },
            ty: void_ty,
            span: Span::SYNTHETIC,
        });
        let s_main = st.stmts.alloc(HirStmt {
            kind: HirStmtKind::Expr(e_call),
            span: Span::SYNTHETIC,
        });
        let _f_main = add_main(&mut st, vec![s_main], false);

        let flagged_only = collect_reachable_symbols(
            &st,
            SymbolCollectOpts {
                roots: ReachableRoots::FlaggedOnly,
                expand_block_members: BlockMemberExpand::None,
                ..SymbolCollectOpts::default()
            },
        )
        .unwrap();
        assert!(flagged_only.is_empty());

        let flagged_or_entry = collect_reachable_symbols(
            &st,
            SymbolCollectOpts {
                roots: ReachableRoots::FlaggedOrEntry,
                expand_block_members: BlockMemberExpand::None,
                ..SymbolCollectOpts::default()
            },
        )
        .unwrap();
        assert_eq!(flagged_or_entry, BTreeSet::from([ubo_mem, iface_mem]));

        let live_ub_only = collect_reachable_symbols(
            &st,
            SymbolCollectOpts {
                roots: ReachableRoots::LiveFromEntryOrFallback,
                expand_block_members: BlockMemberExpand::UniformAndStorage,
                ..SymbolCollectOpts::default()
            },
        )
        .unwrap();
        assert_eq!(
            live_ub_only,
            BTreeSet::from([ubo_mem, ubo_blk, iface_mem, helper_sym])
        );

        let live_iface_only = collect_reachable_symbols(
            &st,
            SymbolCollectOpts {
                roots: ReachableRoots::LiveFromEntryOrFallback,
                expand_block_members: BlockMemberExpand::Interface,
                ..SymbolCollectOpts::default()
            },
        )
        .unwrap();
        assert_eq!(
            live_iface_only,
            BTreeSet::from([ubo_mem, iface_mem, iface_blk, helper_sym])
        );

        let live_all = collect_reachable_symbols(&st, SymbolCollectOpts::default()).unwrap();
        assert_eq!(
            live_all,
            BTreeSet::from([ubo_mem, ubo_blk, iface_mem, iface_blk, helper_sym])
        );

        // Without entry, LiveFromEntryOrFallback falls back to all functions when none are flagged, or flagged only when any is marked.
        st.entry = None;
        let no_entry_all = collect_reachable_symbols(&st, SymbolCollectOpts::default()).unwrap();
        assert_eq!(
            no_entry_all,
            BTreeSet::from([ubo_mem, ubo_blk, iface_mem, iface_blk, helper_sym])
        );
        st.functions.get_mut(f_called).reachable = true;
        let no_entry_flagged =
            collect_reachable_symbols(&st, SymbolCollectOpts::default()).unwrap();
        assert_eq!(no_entry_flagged, BTreeSet::from([helper_sym]));
    }

    #[test]
    fn expr_root_symbol_unwraps_coerce_and_rejects_non_places_and_cycles() {
        let mut st = empty_stage(StageKind::Compute);
        let ty = st.types.scalar(ScalarTy::I32);
        let sym = add_symbol(&mut st, "buf", ty, SymbolKind::GlobalPrivate);
        let idx_e = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(0)), ty);

        let e_sym = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(sym),
            ty,
            span: Span::SYNTHETIC,
        });
        let e_field = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Field {
                base: e_sym,
                field_index: 0,
            },
            ty,
            span: Span::SYNTHETIC,
        });
        let e_idx = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Index {
                base: e_field,
                index: idx_e,
            },
            ty,
            span: Span::SYNTHETIC,
        });
        let e_swiz = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Swizzle {
                base: e_idx,
                indices: [0, 0, 0, 0],
                len: 1,
            },
            ty,
            span: Span::SYNTHETIC,
        });
        let e_coerce = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Coerce {
                expr: e_swiz,
                kind: Coercion::IntToUint,
            },
            ty,
            span: Span::SYNTHETIC,
        });
        assert_eq!(expr_root_symbol(&st, e_coerce), Ok(Some(sym)));
        assert_eq!(expr_root_symbol(&st, idx_e), Ok(None));
        assert_eq!(expr_targets_storage_block(&st, e_coerce), Ok(false));
        assert_eq!(expr_targets_storage_block(&st, idx_e), Ok(false));

        let block = add_symbol(
            &mut st,
            "storage",
            ty,
            SymbolKind::StorageBlock {
                block_name: "Storage".to_owned(),
            },
        );
        let member = add_symbol(
            &mut st,
            "member",
            ty,
            SymbolKind::StorageBlockMember {
                block,
                field_index: 0,
            },
        );
        for storage in [block, member] {
            st.exprs.get_mut(e_sym).kind = HirExprKind::Symbol(storage);
            assert_eq!(expr_targets_storage_block(&st, e_coerce), Ok(true));
        }
        let missing_symbol = SymbolId::from_raw(999);
        st.exprs.get_mut(e_sym).kind = HirExprKind::Symbol(missing_symbol);
        assert_eq!(
            expr_targets_storage_block(&st, e_coerce),
            Err(HirWalkError::OutOfBoundsSymbol { id: missing_symbol })
        );

        let oob = HirExprId::from_raw(999);
        assert_eq!(
            expr_root_symbol(&st, oob),
            Err(HirWalkError::OutOfBoundsExpr { id: oob })
        );
        assert_eq!(
            expr_targets_storage_block(&st, oob),
            Err(HirWalkError::OutOfBoundsExpr { id: oob })
        );

        let cyc = st.exprs.alloc(HirExpr {
            kind: HirExprKind::ZeroValue,
            ty,
            span: Span::new(7, 8),
        });
        st.exprs.get_mut(cyc).kind = HirExprKind::Field {
            base: cyc,
            field_index: 0,
        };
        assert_eq!(
            expr_root_symbol(&st, cyc),
            Err(HirWalkError::Cycle {
                span: Span::new(7, 8),
            })
        );
    }

    #[test]
    fn deep_chain_is_iterative_and_respects_depth_dag_cycle_and_oob() {
        let mut st = empty_stage(StageKind::Fragment);
        let ty = st.types.scalar(ScalarTy::I32);
        let sym = add_symbol(&mut st, "deep_sym", ty, SymbolKind::UniformLoose);

        let mut cur = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(sym),
            ty,
            span: Span::new(1, 2),
        });
        for i in 0..2500 {
            cur = st.exprs.alloc(HirExpr {
                kind: HirExprKind::Unary {
                    op: UnaryOp::Neg,
                    operand: cur,
                },
                ty,
                span: Span::new(i + 3, i + 4),
            });
        }

        // Iterative traversal and cloning handle deep trees without stack overflow.
        let mut count = 0usize;
        struct CountExprs<'a>(&'a mut usize);
        impl HirVisitor for CountExprs<'_> {
            fn visit_expr(&mut self, _: &TypedStage, _: HirExprId) -> VisitControl {
                *self.0 += 1;
                VisitControl::Continue
            }
        }
        visit_expr(&st, cur, &mut CountExprs(&mut count)).unwrap();
        assert_eq!(count, 2501);

        let cloned = clone_expr_in_stage(&mut st, cur, &BTreeMap::new(), 3000).unwrap();
        assert_ne!(cloned, cur);

        // Explicit depth bound returns error instead of silently truncating.
        assert!(matches!(
            visit_expr_with_opts(
                &st,
                cur,
                VisitOpts {
                    max_depth: Some(64),
                    ..VisitOpts::default()
                },
                &mut CountExprs(&mut count),
            ),
            Err(HirWalkError::DepthExceeded { .. })
        ));
        assert!(matches!(
            clone_expr_in_stage(&mut st, cur, &BTreeMap::new(), 64),
            Err(HirWalkError::DepthExceeded { .. })
        ));

        // DAG deduplication: shared node visited once when `dedup == true`, twice when `false`.
        let shared = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(99)), ty);
        let dag = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: shared,
                rhs: shared,
            },
            ty,
            span: Span::SYNTHETIC,
        });
        let mut dedup_count = 0usize;
        visit_expr(&st, dag, &mut CountExprs(&mut dedup_count)).unwrap();
        assert_eq!(dedup_count, 2);

        let mut no_dedup_count = 0usize;
        visit_expr_with_opts(
            &st,
            dag,
            VisitOpts {
                dedup: false,
                ..VisitOpts::default()
            },
            &mut CountExprs(&mut no_dedup_count),
        )
        .unwrap();
        assert_eq!(no_dedup_count, 3);

        // Cyclic graph returns `Err(Cycle)` even with `dedup == true`.
        let cyc = st.exprs.alloc(HirExpr {
            kind: HirExprKind::ZeroValue,
            ty,
            span: Span::new(40, 41),
        });
        st.exprs.get_mut(cyc).kind = HirExprKind::Unary {
            op: UnaryOp::Neg,
            operand: cyc,
        };
        assert_eq!(
            visit_expr(&st, cyc, &mut CountExprs(&mut count)),
            Err(HirWalkError::Cycle {
                span: Span::new(40, 41),
            })
        );
        assert_eq!(
            clone_expr_in_stage(&mut st, cyc, &BTreeMap::new(), 64),
            Err(HirWalkError::Cycle {
                span: Span::new(40, 41),
            })
        );

        // Out-of-bounds handles return errors instead of panicking.
        let bad_expr = HirExprId::from_raw(999_999);
        assert_eq!(
            visit_expr(&st, bad_expr, &mut CountExprs(&mut count)),
            Err(HirWalkError::OutOfBoundsExpr { id: bad_expr })
        );
        let bad_stmt = HirStmtId::from_raw(999_999);
        assert_eq!(
            visit_stmts(&st, &[bad_stmt], &mut CountExprs(&mut count)),
            Err(HirWalkError::OutOfBoundsStmt { id: bad_stmt })
        );
    }

    #[test]
    fn rewrite_symbols_in_stmts_and_postorder_mut_work_on_dags() {
        let mut st = empty_stage(StageKind::Vertex);
        let ty = st.types.scalar(ScalarTy::I32);
        let s_old = add_symbol(&mut st, "old", ty, SymbolKind::GlobalPrivate);
        let s_new = add_symbol(&mut st, "new", ty, SymbolKind::GlobalPrivate);
        let s_const = add_symbol(&mut st, "k", ty, SymbolKind::GlobalPrivate);

        let e_shared = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(s_old),
            ty,
            span: Span::SYNTHETIC,
        });
        let e_const = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(s_const),
            ty,
            span: Span::SYNTHETIC,
        });
        let e_add = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: e_shared,
                rhs: e_shared,
            },
            ty,
            span: Span::SYNTHETIC,
        });
        let e_top = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Abs),
                args: vec![e_add, e_const],
            },
            ty,
            span: Span::SYNTHETIC,
        });
        let stmt = st.stmts.alloc(HirStmt {
            kind: HirStmtKind::Expr(e_top),
            span: Span::SYNTHETIC,
        });

        let mut sym_visits = 0usize;
        rewrite_symbols_in_stmts_and_exprs(&mut st, &[stmt], &[], &mut |_stage, _eid, sym| {
            sym_visits += 1;
            if sym == s_old {
                Some(HirExprKind::Symbol(s_new))
            } else if sym == s_const {
                Some(HirExprKind::Const(ConstValue::I32(42)))
            } else {
                None
            }
        })
        .unwrap();
        // Shared symbol expr is visited once thanks to DAG deduplication.
        assert_eq!(sym_visits, 2);
        assert_eq!(st.exprs.get(e_shared).kind, HirExprKind::Symbol(s_new));
        assert_eq!(
            st.exprs.get(e_const).kind,
            HirExprKind::Const(ConstValue::I32(42))
        );

        let mut post_order = Vec::new();
        walk_exprs_postorder_mut(&mut st, &[stmt], &[], true, &mut |_stage, eid| {
            post_order.push(eid);
            Ok(())
        })
        .unwrap();
        assert_eq!(post_order, vec![e_shared, e_add, e_const, e_top]);
    }

    #[test]
    fn map_stmt_child_items_rewrites_with_single_mut_state_and_short_circuits() {
        struct Rewriter {
            expr_bump: u32,
            stmt_bump: u32,
            order: Vec<String>,
        }
        impl Rewriter {
            fn expr(&mut self, id: HirExprId) -> HirExprId {
                self.order.push(format!("E{}", id.raw()));
                HirExprId::from_raw(id.raw() + self.expr_bump)
            }
            fn stmt(&mut self, id: HirStmtId) -> HirStmtId {
                self.order.push(format!("S{}", id.raw()));
                HirStmtId::from_raw(id.raw() + self.stmt_bump)
            }
        }

        let mut kind = HirStmtKind::Loop {
            init: vec![HirStmtId::from_raw(1)],
            cond: Some(HirExprId::from_raw(2)),
            post_test: true,
            body: vec![HirStmtId::from_raw(3), HirStmtId::from_raw(4)],
            continuing: vec![HirStmtId::from_raw(5)],
        };
        let mut rw = Rewriter {
            expr_bump: 100,
            stmt_bump: 200,
            order: Vec::new(),
        };
        map_stmt_child_items(&mut kind, &mut |child| match child {
            HirStmtChildMut::Expr(id) => *id = rw.expr(*id),
            HirStmtChildMut::Stmt(id) => *id = rw.stmt(*id),
        });
        assert_eq!(rw.order, vec!["S1", "E2", "S3", "S4", "S5"]);
        assert_eq!(
            kind,
            HirStmtKind::Loop {
                init: vec![HirStmtId::from_raw(201)],
                cond: Some(HirExprId::from_raw(102)),
                post_test: true,
                body: vec![HirStmtId::from_raw(203), HirStmtId::from_raw(204)],
                continuing: vec![HirStmtId::from_raw(205)],
            }
        );

        let mut sw = HirStmtKind::Switch {
            selector: HirExprId::from_raw(7),
            arms: vec![
                SwitchArm {
                    value: SwitchCaseValue::I32(0),
                    body: vec![HirStmtId::from_raw(8)],
                    fall_through: false,
                    span: Span::new(1, 2),
                },
                SwitchArm {
                    value: SwitchCaseValue::Default,
                    body: vec![HirStmtId::from_raw(9)],
                    fall_through: false,
                    span: Span::new(3, 4),
                },
            ],
        };
        let mut seen = Vec::new();
        let err = try_map_stmt_child_items(&mut sw, &mut |child| match child {
            HirStmtChildMut::Expr(id) => {
                seen.push(id.raw());
                *id = HirExprId::from_raw(70);
                Ok(())
            }
            HirStmtChildMut::Stmt(id) => {
                seen.push(id.raw());
                if id.raw() == 8 {
                    Err("stop")
                } else {
                    *id = HirStmtId::from_raw(id.raw() + 10);
                    Ok(())
                }
            }
        });
        assert_eq!(err, Err("stop"));
        assert_eq!(seen, vec![7, 8]);
    }

    #[test]
    fn map_stmt_parts_expands_one_to_many_across_all_containers() {
        let hoist = |stmts: &[HirStmtId]| -> Vec<HirStmtId> {
            let mut out = Vec::with_capacity(stmts.len() * 2);
            for &s in stmts {
                out.push(HirStmtId::from_raw(s.raw() + 1000));
                out.push(s);
            }
            out
        };
        let mut rewrite_lists = |part: HirStmtPartMut<'_>| {
            if let HirStmtPartMut::StmtList(list) = part {
                *list = hoist(list);
            }
        };

        let mut blk = HirStmtKind::Block(vec![HirStmtId::from_raw(1)]);
        map_stmt_parts(&mut blk, &mut rewrite_lists);
        assert_eq!(
            blk,
            HirStmtKind::Block(vec![HirStmtId::from_raw(1001), HirStmtId::from_raw(1)])
        );

        let mut if_stmt = HirStmtKind::If {
            cond: HirExprId::from_raw(10),
            then_body: vec![HirStmtId::from_raw(2)],
            else_body: vec![HirStmtId::from_raw(3)],
        };
        map_stmt_parts(&mut if_stmt, &mut rewrite_lists);
        assert_eq!(
            if_stmt,
            HirStmtKind::If {
                cond: HirExprId::from_raw(10),
                then_body: vec![HirStmtId::from_raw(1002), HirStmtId::from_raw(2)],
                else_body: vec![HirStmtId::from_raw(1003), HirStmtId::from_raw(3)],
            }
        );

        let mut sw = HirStmtKind::Switch {
            selector: HirExprId::from_raw(20),
            arms: vec![
                SwitchArm {
                    value: SwitchCaseValue::I32(1),
                    body: vec![HirStmtId::from_raw(4)],
                    fall_through: true,
                    span: Span::new(5, 6),
                },
                SwitchArm {
                    value: SwitchCaseValue::Default,
                    body: vec![HirStmtId::from_raw(5)],
                    fall_through: false,
                    span: Span::new(7, 8),
                },
            ],
        };
        map_stmt_parts(&mut sw, &mut rewrite_lists);
        assert_eq!(
            sw,
            HirStmtKind::Switch {
                selector: HirExprId::from_raw(20),
                arms: vec![
                    SwitchArm {
                        value: SwitchCaseValue::I32(1),
                        body: vec![HirStmtId::from_raw(1004), HirStmtId::from_raw(4)],
                        fall_through: true,
                        span: Span::new(5, 6),
                    },
                    SwitchArm {
                        value: SwitchCaseValue::Default,
                        body: vec![HirStmtId::from_raw(1005), HirStmtId::from_raw(5)],
                        fall_through: false,
                        span: Span::new(7, 8),
                    },
                ],
            }
        );

        // `map_stmt_parts` rewrites both expressions and statement lists with one `&mut` state.
        let mut lp = HirStmtKind::Loop {
            init: vec![HirStmtId::from_raw(6)],
            cond: Some(HirExprId::from_raw(30)),
            post_test: false,
            body: vec![HirStmtId::from_raw(7)],
            continuing: vec![HirStmtId::from_raw(8)],
        };
        let mut events = Vec::new();
        map_stmt_parts(&mut lp, &mut |part| match part {
            HirStmtPartMut::Expr(e) => {
                events.push(format!("E{}", e.raw()));
                *e = HirExprId::from_raw(e.raw() + 100);
            }
            HirStmtPartMut::StmtList(list) => {
                events.push(format!("L{}", list[0].raw()));
                *list = hoist(list);
            }
        });
        assert_eq!(events, vec!["L6", "E30", "L7", "L8"]);
        assert_eq!(
            lp,
            HirStmtKind::Loop {
                init: vec![HirStmtId::from_raw(1006), HirStmtId::from_raw(6)],
                cond: Some(HirExprId::from_raw(130)),
                post_test: false,
                body: vec![HirStmtId::from_raw(1007), HirStmtId::from_raw(7)],
                continuing: vec![HirStmtId::from_raw(1008), HirStmtId::from_raw(8)],
            }
        );

        let mut intact = HirStmtKind::Block(vec![HirStmtId::from_raw(9)]);
        let err: Result<(), &str> = try_map_stmt_parts(&mut intact, &mut |_| Err("boom"));
        assert_eq!(err, Err("boom"));
        assert_eq!(intact, HirStmtKind::Block(vec![HirStmtId::from_raw(9)]));
    }

    #[test]
    fn walk_exprs_postorder_mut_with_depth_enforces_limit_and_stays_iterative() {
        let mut st = empty_stage(StageKind::Fragment);
        let ty = st.types.scalar(ScalarTy::I32);
        let mut cur = add_expr_at(
            &mut st,
            HirExprKind::Const(ConstValue::I32(0)),
            ty,
            Span::new(0, 1),
        );
        for i in 1..=200 {
            cur = st.exprs.alloc(HirExpr {
                kind: HirExprKind::Unary {
                    op: UnaryOp::Neg,
                    operand: cur,
                },
                ty,
                span: Span::new(i, i + 1),
            });
        }

        let mut visited = 0usize;
        walk_exprs_postorder_mut(&mut st, &[], &[cur], true, &mut |_stage, _id| {
            visited += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(visited, 201);

        let err = walk_exprs_postorder_mut_with_depth(
            &mut st,
            &[],
            &[cur],
            true,
            Some(50),
            &mut |_stage, _id| Ok(()),
        );
        assert_eq!(
            err,
            Err(HirWalkError::DepthExceeded {
                span: Span::new(149, 150),
            })
        );

        let mut nested_stmt = st.stmts.alloc(HirStmt {
            kind: HirStmtKind::Empty,
            span: Span::new(500, 501),
        });
        for i in 1..=10 {
            nested_stmt = st.stmts.alloc(HirStmt {
                kind: HirStmtKind::Block(vec![nested_stmt]),
                span: Span::new(500 + i, 501 + i),
            });
        }
        let stmt_err = walk_exprs_postorder_mut_with_depth(
            &mut st,
            &[nested_stmt],
            &[],
            true,
            Some(5),
            &mut |_stage, _id| Ok(()),
        );
        assert_eq!(
            stmt_err,
            Err(HirWalkError::DepthExceeded {
                span: Span::new(504, 505),
            })
        );
    }

    #[test]
    fn expr_has_side_effects_covers_all_five_copy_disagreements() {
        let mut st = empty_stage(StageKind::Fragment);
        let f32_ty = st.types.scalar(ScalarTy::F32);
        let i32_ty = st.types.scalar(ScalarTy::I32);
        let bool_ty = st.types.scalar(ScalarTy::Bool);
        let vec2_ty = st.types.vec(ScalarTy::F32, VecSize::Two);

        let local_sym = add_symbol(&mut st, "x", f32_ty, SymbolKind::Local);
        let uniform_sym = add_symbol(&mut st, "u", f32_ty, SymbolKind::UniformLoose);
        let vol_local = add_symbol(&mut st, "vx", f32_ty, SymbolKind::Local);
        st.symbols.symbols.get_mut(vol_local).memory.volatile = true;

        let ubo_blk = add_symbol(
            &mut st,
            "Ubo",
            f32_ty,
            SymbolKind::UniformBlock {
                block_name: "Ubo".to_owned(),
            },
        );
        let ubo_mem = add_symbol(
            &mut st,
            "u_m",
            f32_ty,
            SymbolKind::UniformBlockMember {
                block: ubo_blk,
                field_index: 0,
            },
        );
        let vol_ubo_blk = add_symbol(
            &mut st,
            "VolUbo",
            f32_ty,
            SymbolKind::UniformBlock {
                block_name: "VolUbo".to_owned(),
            },
        );
        st.symbols.symbols.get_mut(vol_ubo_blk).memory.volatile = true;
        let vol_ubo_mem = add_symbol(
            &mut st,
            "vu_m",
            f32_ty,
            SymbolKind::UniformBlockMember {
                block: vol_ubo_blk,
                field_index: 0,
            },
        );
        let ssbo_blk = add_symbol(
            &mut st,
            "Ssbo",
            f32_ty,
            SymbolKind::StorageBlock {
                block_name: "Ssbo".to_owned(),
            },
        );
        let ssbo_mem = add_symbol(
            &mut st,
            "s_m",
            f32_ty,
            SymbolKind::StorageBlockMember {
                block: ssbo_blk,
                field_index: 0,
            },
        );
        let shared_sym = add_symbol(&mut st, "sh", i32_ty, SymbolKind::WorkgroupShared);
        let img_sym = add_symbol(&mut st, "img", i32_ty, SymbolKind::StorageImage);
        let user_fn = add_fn(&mut st, "user_f", Vec::new(), f32_ty, Vec::new(), true);

        let e_local = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(local_sym),
            ty: f32_ty,
            span: Span::new(1, 2),
        });
        let e_uniform = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(uniform_sym),
            ty: f32_ty,
            span: Span::new(2, 3),
        });
        let e_ubo_mem = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(ubo_mem),
            ty: f32_ty,
            span: Span::new(3, 4),
        });
        let e_vol_local = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(vol_local),
            ty: f32_ty,
            span: Span::new(4, 5),
        });
        let e_vol_ubo_mem = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(vol_ubo_mem),
            ty: f32_ty,
            span: Span::new(5, 6),
        });
        let e_ssbo_mem = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(ssbo_mem),
            ty: f32_ty,
            span: Span::new(6, 7),
        });
        let e_shared = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(shared_sym),
            ty: i32_ty,
            span: Span::new(7, 8),
        });
        let e_img = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(img_sym),
            ty: i32_ty,
            span: Span::new(8, 9),
        });
        let e_cond = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Const(ConstValue::Bool(true)),
            ty: bool_ty,
            span: Span::new(9, 10),
        });

        // Pure expressions: math builtin, type ctor, ternary, and sequence of pure exprs.
        let e_sin = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Sin),
                args: vec![e_local],
            },
            ty: f32_ty,
            span: Span::SYNTHETIC,
        });
        let e_ctor = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Call {
                target: CallTarget::TypeCtor(vec2_ty),
                args: vec![e_sin, e_uniform],
            },
            ty: vec2_ty,
            span: Span::SYNTHETIC,
        });
        let e_tern_pure = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Ternary {
                cond: e_cond,
                then_expr: e_local,
                else_expr: e_ubo_mem,
            },
            ty: f32_ty,
            span: Span::SYNTHETIC,
        });
        let e_seq_pure = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Sequence(vec![e_ctor, e_tern_pure]),
            ty: f32_ty,
            span: Span::SYNTHETIC,
        });
        assert_eq!(expr_has_side_effects(&st, e_seq_pure, Some(64)), Ok(false));
        assert_eq!(
            expr_has_side_effects_in(&st.exprs, &st.symbols.symbols, e_seq_pure, Some(64)),
            Ok(false)
        );
        for builtin in [BuiltinFn::Min3, BuiltinFn::Max3, BuiltinFn::Mid3] {
            let call = add_expr(
                &mut st,
                HirExprKind::Call {
                    target: CallTarget::Builtin(builtin),
                    args: vec![e_local, e_uniform, e_ubo_mem],
                },
                f32_ty,
            );
            assert_eq!(expr_has_side_effects(&st, call, Some(64)), Ok(false));
        }

        // Shared 40-level diamond DAG finishes immediately via dedup (2^40 paths without dedup).
        let mut dag = e_local;
        for _ in 0..40 {
            dag = st.exprs.alloc(HirExpr {
                kind: HirExprKind::Binary {
                    op: BinaryOp::Add,
                    lhs: dag,
                    rhs: dag,
                },
                ty: f32_ty,
                span: Span::SYNTHETIC,
            });
        }
        assert_eq!(expr_has_side_effects(&st, dag, Some(64)), Ok(false));

        // Mutable/volatile symbol reads are side-effecting.
        assert_eq!(expr_has_side_effects(&st, e_vol_local, Some(64)), Ok(true));
        assert_eq!(
            expr_has_side_effects(&st, e_vol_ubo_mem, Some(64)),
            Ok(true)
        );
        assert_eq!(expr_has_side_effects(&st, e_ssbo_mem, Some(64)), Ok(true));
        assert_eq!(expr_has_side_effects(&st, e_shared, Some(64)), Ok(true));
        assert_eq!(expr_has_side_effects(&st, e_img, Some(64)), Ok(true));

        // Built-ins marked `BuiltinFn::is_pure()` that read mutable/resource/lane state.
        for bfn in [
            BuiltinFn::Texture2D,
            BuiltinFn::ImageLoad,
            BuiltinFn::DFdx,
            BuiltinFn::SubgroupAll,
            BuiltinFn::SubgroupAdd,
            BuiltinFn::Modf,
            BuiltinFn::AtomicAdd,
            BuiltinFn::Barrier,
        ] {
            let call = st.exprs.alloc(HirExpr {
                kind: HirExprKind::Call {
                    target: CallTarget::Builtin(bfn),
                    args: vec![e_local],
                },
                ty: f32_ty,
                span: Span::SYNTHETIC,
            });
            assert_eq!(
                expr_has_side_effects(&st, call, Some(64)),
                Ok(true),
                "expected builtin {bfn:?} to be treated as side-effecting"
            );
        }

        // User calls, assignments, inc/dec, SampleImage, LoadImage, ImageQuery.
        let e_user = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Call {
                target: CallTarget::User(user_fn),
                args: Vec::new(),
            },
            ty: f32_ty,
            span: Span::SYNTHETIC,
        });
        let e_inc = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Unary {
                op: UnaryOp::PostInc,
                operand: e_local,
            },
            ty: f32_ty,
            span: Span::SYNTHETIC,
        });
        let e_seq_impure = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Sequence(vec![e_inc, e_local]),
            ty: f32_ty,
            span: Span::SYNTHETIC,
        });
        let e_assign = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: e_local,
                rhs: e_uniform,
            },
            ty: f32_ty,
            span: Span::SYNTHETIC,
        });
        let e_sample = st.exprs.alloc(HirExpr {
            kind: HirExprKind::SampleImage {
                texture: e_local,
                sampler: e_local,
                coord: e_local,
                array_index: None,
                offset: None,
                lod: SampleLod::Auto,
                depth_ref: None,
                gather_component: None,
                clamp_to_edge: false,
            },
            ty: f32_ty,
            span: Span::SYNTHETIC,
        });
        let e_load = st.exprs.alloc(HirExpr {
            kind: HirExprKind::LoadImage {
                image: e_local,
                coord: e_local,
                array_index: None,
                sample: None,
                level: None,
                coord_capture: None,
            },
            ty: f32_ty,
            span: Span::SYNTHETIC,
        });
        let e_query = st.exprs.alloc(HirExpr {
            kind: HirExprKind::ImageQuery {
                image: e_local,
                query: ImageQueryKind::NumLevels,
            },
            ty: i32_ty,
            span: Span::SYNTHETIC,
        });
        for impure in [
            e_user,
            e_inc,
            e_seq_impure,
            e_assign,
            e_sample,
            e_load,
            e_query,
        ] {
            assert_eq!(expr_has_side_effects(&st, impure, Some(64)), Ok(true));
        }

        // Depth cap, cycle, out-of-bounds expr/symbol, and deep iterative chain.
        let mut deep = e_local;
        for i in 0..2500 {
            deep = st.exprs.alloc(HirExpr {
                kind: HirExprKind::Unary {
                    op: UnaryOp::Neg,
                    operand: deep,
                },
                ty: f32_ty,
                span: Span::new(100 + i, 101 + i),
            });
        }
        assert_eq!(expr_has_side_effects(&st, deep, None), Ok(false));
        assert!(matches!(
            expr_has_side_effects(&st, deep, Some(32)),
            Err(HirWalkError::DepthExceeded { .. })
        ));

        let cyc = st.exprs.alloc(HirExpr {
            kind: HirExprKind::ZeroValue,
            ty: f32_ty,
            span: Span::new(77, 78),
        });
        st.exprs.get_mut(cyc).kind = HirExprKind::Unary {
            op: UnaryOp::Neg,
            operand: cyc,
        };
        assert_eq!(
            expr_has_side_effects(&st, cyc, Some(64)),
            Err(HirWalkError::Cycle {
                span: Span::new(77, 78),
            })
        );
        let oob_expr = HirExprId::from_raw(999_999);
        assert_eq!(
            expr_has_side_effects(&st, oob_expr, Some(64)),
            Err(HirWalkError::OutOfBoundsExpr { id: oob_expr })
        );
        let oob_sym = SymbolId::from_raw(999_999);
        let e_oob_sym = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(oob_sym),
            ty: f32_ty,
            span: Span::SYNTHETIC,
        });
        assert_eq!(
            expr_has_side_effects(&st, e_oob_sym, Some(64)),
            Err(HirWalkError::OutOfBoundsSymbol { id: oob_sym })
        );
    }

    #[test]
    fn is_trivially_pure_expr_accepts_only_cheap_non_volatile_leaves() {
        let mut st = empty_stage(StageKind::Compute);
        let i32_ty = st.types.scalar(ScalarTy::I32);
        let u32_ty = st.types.scalar(ScalarTy::U32);

        let s_local = add_symbol(&mut st, "i", i32_ty, SymbolKind::Local);
        let s_vol_local = add_symbol(&mut st, "vi", i32_ty, SymbolKind::Local);
        st.symbols.symbols.get_mut(s_vol_local).memory.volatile = true;
        let s_in = add_symbol(
            &mut st,
            "p_in",
            i32_ty,
            SymbolKind::Param { dir: ParamDir::In },
        );
        let s_out = add_symbol(
            &mut st,
            "p_out",
            i32_ty,
            SymbolKind::Param { dir: ParamDir::Out },
        );
        let s_const = add_symbol(&mut st, "C", i32_ty, SymbolKind::Const(ConstValue::I32(4)));
        let s_builtin = add_symbol(
            &mut st,
            "gl_LocalInvocationIndex",
            u32_ty,
            SymbolKind::Builtin(BuiltinVar::LocalInvocationIndex),
        );
        let s_global = add_symbol(&mut st, "g", i32_ty, SymbolKind::GlobalPrivate);
        let s_uniform = add_symbol(&mut st, "u", i32_ty, SymbolKind::UniformLoose);

        let e_const = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(1)), i32_ty);
        let e_zero = st.exprs.alloc(HirExpr {
            kind: HirExprKind::ZeroValue,
            ty: i32_ty,
            span: Span::SYNTHETIC,
        });
        let e_local = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(s_local),
            ty: i32_ty,
            span: Span::SYNTHETIC,
        });
        let e_coerce_local = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Coerce {
                expr: e_local,
                kind: Coercion::IntToUint,
            },
            ty: u32_ty,
            span: Span::SYNTHETIC,
        });
        let e_in = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(s_in),
            ty: i32_ty,
            span: Span::SYNTHETIC,
        });
        let e_sym_const = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(s_const),
            ty: i32_ty,
            span: Span::SYNTHETIC,
        });
        let e_builtin = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(s_builtin),
            ty: u32_ty,
            span: Span::SYNTHETIC,
        });
        for ok in [
            e_const,
            e_zero,
            e_local,
            e_coerce_local,
            e_in,
            e_sym_const,
            e_builtin,
        ] {
            assert_eq!(is_trivially_pure_expr(&st, ok, Some(16)), Ok(true));
        }

        let e_vol_local = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(s_vol_local),
            ty: i32_ty,
            span: Span::SYNTHETIC,
        });
        let e_out = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(s_out),
            ty: i32_ty,
            span: Span::SYNTHETIC,
        });
        let e_global = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(s_global),
            ty: i32_ty,
            span: Span::SYNTHETIC,
        });
        let e_uniform = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Symbol(s_uniform),
            ty: i32_ty,
            span: Span::SYNTHETIC,
        });
        let e_add = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: e_local,
                rhs: e_const,
            },
            ty: i32_ty,
            span: Span::SYNTHETIC,
        });
        let e_neg = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Unary {
                op: UnaryOp::Neg,
                operand: e_local,
            },
            ty: i32_ty,
            span: Span::SYNTHETIC,
        });
        for not_trivial in [e_vol_local, e_out, e_global, e_uniform, e_add, e_neg] {
            assert_eq!(
                is_trivially_pure_expr(&st, not_trivial, Some(16)),
                Ok(false)
            );
        }

        let mut deep_coerce = e_local;
        for i in 0..20 {
            deep_coerce = st.exprs.alloc(HirExpr {
                kind: HirExprKind::Coerce {
                    expr: deep_coerce,
                    kind: Coercion::IntToUint,
                },
                ty: u32_ty,
                span: Span::new(200 + i, 201 + i),
            });
        }
        assert!(matches!(
            is_trivially_pure_expr(&st, deep_coerce, Some(16)),
            Err(HirWalkError::DepthExceeded { .. })
        ));
        let cyc = st.exprs.alloc(HirExpr {
            kind: HirExprKind::ZeroValue,
            ty: i32_ty,
            span: Span::new(88, 89),
        });
        st.exprs.get_mut(cyc).kind = HirExprKind::Coerce {
            expr: cyc,
            kind: Coercion::IntToUint,
        };
        assert_eq!(
            is_trivially_pure_expr(&st, cyc, Some(16)),
            Err(HirWalkError::Cycle {
                span: Span::new(88, 89),
            })
        );
    }

    #[test]
    fn resolve_reachable_func_ids_matches_stage_reachable_funcs_contract() {
        let mut st = empty_stage(StageKind::Fragment);
        let void_ty = st.types.intern(Type::Void);

        let f_helper = add_fn(&mut st, "hz_helper", Vec::new(), void_ty, Vec::new(), false);
        let f_init = add_fn(&mut st, "from_init", Vec::new(), void_ty, Vec::new(), false);
        let f_dead = add_fn(&mut st, "dead", Vec::new(), void_ty, Vec::new(), false);

        let call_helper = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Call {
                target: CallTarget::User(f_helper),
                args: Vec::new(),
            },
            ty: void_ty,
            span: Span::SYNTHETIC,
        });
        let s_main = st.stmts.alloc(HirStmt {
            kind: HirStmtKind::Expr(call_helper),
            span: Span::SYNTHETIC,
        });
        let f_main = add_main(&mut st, vec![s_main], false);

        let g_sym = add_symbol(&mut st, "g", void_ty, SymbolKind::GlobalPrivate);
        let init_call = st.exprs.alloc(HirExpr {
            kind: HirExprKind::Call {
                target: CallTarget::User(f_init),
                args: Vec::new(),
            },
            ty: void_ty,
            span: Span::SYNTHETIC,
        });
        st.global_inits.push((g_sym, init_call));

        assert_eq!(
            collect_callees_with_opts(&st, &[s_main], &[]),
            Ok(BTreeSet::from([f_helper]))
        );
        assert_eq!(
            collect_reachable_functions_with_opts(&st, f_main, false),
            Ok(BTreeSet::from([f_main, f_helper]))
        );
        assert_eq!(
            resolve_reachable_func_ids(&st, ReachableRoots::LiveFromEntryOrFallback, true),
            Ok(BTreeSet::from([f_main, f_helper, f_init]))
        );
        assert_eq!(
            resolve_reachable_func_ids(&st, ReachableRoots::FlaggedOnly, true),
            Ok(BTreeSet::new())
        );
        assert_eq!(
            resolve_reachable_func_ids(&st, ReachableRoots::FlaggedOrEntry, true),
            Ok(BTreeSet::from([f_main]))
        );

        st.entry = None;
        assert_eq!(
            resolve_reachable_func_ids(&st, ReachableRoots::LiveFromEntryOrFallback, true),
            Ok(BTreeSet::from([f_helper, f_init, f_dead, f_main]))
        );
        st.functions.get_mut(f_dead).reachable = true;
        assert_eq!(
            resolve_reachable_func_ids(&st, ReachableRoots::LiveFromEntryOrFallback, true),
            Ok(BTreeSet::from([f_dead]))
        );
    }

    #[test]
    fn close_reachable_func_ids_deduplicates_valid_and_invalid_ids() {
        let [entry, a, b, shared, bad_root, bad_edge] = [0, 1, 2, 3, 4, 5].map(HirFuncId::from_raw);
        let edges: [&[_]; 4] = [
            &[bad_root, bad_edge, a],
            &[bad_edge, shared, b, bad_root],
            &[bad_edge, shared],
            &[a],
        ];
        for start in [Some(entry), None, Some(bad_root)] {
            let mut roots_calls = 0;
            let mut scanned = Vec::new();
            let mut errors = Vec::new();
            let reachable = close_reachable_func_ids(
                edges.len(),
                start,
                || {
                    roots_calls += 1;
                    Ok([b, a, a, bad_root])
                },
                |id| {
                    scanned.push(id);
                    Ok(edges[id.index()].iter().copied())
                },
                |error| {
                    errors.push(error);
                    Ok(())
                },
            );
            let mut expected_order = vec![a, shared, b];
            if start == Some(entry) {
                expected_order.push(entry);
            }
            assert_eq!(reachable, Ok(expected_order.iter().copied().collect()));
            assert_eq!(scanned, expected_order);
            assert_eq!(roots_calls, 1);
            assert_eq!(
                errors,
                [
                    HirWalkError::OutOfBoundsFunc { id: bad_root },
                    HirWalkError::OutOfBoundsFunc { id: bad_edge },
                ]
            );
        }
    }

    #[test]
    fn close_reachable_func_ids_preserves_first_error_precedence() {
        let [entry, bad_first, bad_second] = [0, 2, 1].map(HirFuncId::from_raw);
        let initializer_error = HirWalkError::OutOfBoundsExpr {
            id: HirExprId::from_raw(27),
        };
        let root_error = || -> Result<[HirFuncId; 0], _> { Err(initializer_error.clone()) };
        let outgoing = |id| {
            assert_eq!(id, entry);
            Ok([bad_first, bad_second])
        };
        assert_eq!(
            close_reachable_func_ids(
                1,
                Some(bad_second),
                || -> Result<[HirFuncId; 0], _> { panic!("roots called after invalid entry") },
                outgoing,
                Err,
            ),
            Err(HirWalkError::OutOfBoundsFunc { id: bad_second })
        );
        assert_eq!(
            close_reachable_func_ids(
                1,
                Some(entry),
                root_error,
                |_| -> Result<[HirFuncId; 0], _> { panic!("outgoing called after root error") },
                Err,
            ),
            Err(initializer_error)
        );
        assert_eq!(
            close_reachable_func_ids(1, Some(entry), || Ok([]), outgoing, Err),
            Err(HirWalkError::OutOfBoundsFunc { id: bad_first })
        );
        assert_eq!(
            close_reachable_func_ids(
                1,
                Some(entry),
                || Ok([]),
                |_| -> Result<[HirFuncId; 0], _> { Err(HirWalkError::HookFailed) },
                Err,
            ),
            Err(HirWalkError::HookFailed)
        );
    }

    #[test]
    fn function_graph_dfs_preserves_edge_order_and_finishes_shared_callees_once() {
        use FunctionDfsEvent::{BackEdge, Finished, InvalidEdge, InvalidRoot};

        let [root, left, right, shared, missing] = [0, 1, 2, 3, 4].map(HirFuncId::from_raw);
        let edges: [&[_]; 4] = [
            &[(left, 10), (right, 11)],
            &[(missing, 12), (shared, 13)],
            &[(shared, 14)],
            &[(root, 15)],
        ];
        let mut scanned = Vec::new();
        let mut events = Vec::new();
        let result = walk_function_graph_dfs(
            edges.len(),
            [missing, root, right],
            |id| {
                scanned.push(id);
                edges[id.index()]
            },
            |(callee, _)| callee,
            |event| {
                events.push(event);
                ControlFlow::Continue(())
            },
        );
        assert_eq!(result, ControlFlow::Continue(()));
        assert_eq!(scanned, [root, left, shared, right]);
        assert_eq!(
            events,
            [
                InvalidRoot { root: missing },
                InvalidEdge {
                    caller: left,
                    edge: (missing, 12),
                },
                BackEdge {
                    caller: shared,
                    edge: (root, 15),
                },
                Finished { function: shared },
                Finished { function: left },
                Finished { function: right },
                Finished { function: root },
            ]
        );

        scanned.clear();
        let result = walk_function_graph_dfs(
            edges.len(),
            [root, missing],
            |id| {
                scanned.push(id);
                edges[id.index()]
            },
            |(callee, _)| callee,
            |event| {
                assert_eq!(
                    event,
                    InvalidEdge {
                        caller: left,
                        edge: (missing, 12),
                    }
                );
                ControlFlow::Break(())
            },
        );
        assert_eq!(result, ControlFlow::Break(()));
        assert_eq!(scanned, [root, left]);
    }

    #[test]
    fn hir_walk_error_to_diagnostic_and_report_for_stage_dedup() {
        let frag = empty_stage(StageKind::Fragment);
        let vert = empty_stage(StageKind::Vertex);

        let real_span = Span::new(10, 20);
        let fallback = Span::new(1, 5);

        assert_eq!(
            HirWalkError::DepthExceeded { span: real_span }.to_diagnostic(None),
            (
                DiagCode::ParseDepthExceeded,
                Some(real_span),
                "HIR traversal nesting depth exceeded".to_owned(),
            )
        );
        assert_eq!(
            HirWalkError::DepthExceeded {
                span: Span::SYNTHETIC,
            }
            .to_diagnostic(Some("built-in lowering")),
            (
                DiagCode::ParseDepthExceeded,
                None,
                "nesting depth exceeded during built-in lowering".to_owned(),
            )
        );
        assert_eq!(
            HirWalkError::Cycle { span: real_span }.to_diagnostic(Some("geometry folding")),
            (
                DiagCode::InternalError,
                Some(real_span),
                "geometry folding: cycle detected in HIR graph".to_owned(),
            )
        );
        assert_eq!(
            HirWalkError::OutOfBoundsExpr {
                id: HirExprId::from_raw(7),
            }
            .to_diagnostic(None),
            (
                DiagCode::InternalError,
                None,
                "expression handle 7 is out of bounds".to_owned(),
            )
        );
        assert_eq!(
            HirWalkError::HookFailed.to_diagnostic(None),
            (
                DiagCode::InternalError,
                None,
                "HIR clone hook failed".to_owned(),
            )
        );

        let mut diags = DiagnosticBag::default();
        HirWalkError::DepthExceeded {
            span: Span::SYNTHETIC,
        }
        .report_for_stage(&frag, Some("compute lowering"), Some(fallback), &mut diags);
        // Second depth error on the same stage is deduplicated.
        HirWalkError::DepthExceeded { span: real_span }.report_for_stage(
            &frag,
            Some("compute lowering"),
            None,
            &mut diags,
        );
        // Depth error on a different stage is still recorded.
        HirWalkError::DepthExceeded { span: real_span }.report_for_stage(
            &vert,
            Some("compute lowering"),
            None,
            &mut diags,
        );
        // Non-depth internal errors are not suppressed by prior depth errors.
        HirWalkError::Cycle { span: real_span }.report_for_stage(&frag, None, None, &mut diags);

        assert_eq!(diags.as_slice().len(), 3);
        assert_eq!(diags.as_slice()[0].code, DiagCode::ParseDepthExceeded);
        assert_eq!(diags.as_slice()[0].stage, Some(StageKind::Fragment));
        assert_eq!(diags.as_slice()[0].span, Some(fallback));
        assert_eq!(diags.as_slice()[1].code, DiagCode::ParseDepthExceeded);
        assert_eq!(diags.as_slice()[1].stage, Some(StageKind::Vertex));
        assert_eq!(diags.as_slice()[1].span, Some(real_span));
        assert_eq!(diags.as_slice()[2].code, DiagCode::InternalError);
        assert_eq!(diags.as_slice()[2].stage, Some(StageKind::Fragment));
    }
}
