use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use crate::diag::{DiagCode, DiagnosticBag};
use crate::hir::{
    CallTarget, HirExprId, HirExprKind, HirFuncId, HirStmtId, HirStmtKind, TypedStage,
};
use crate::hir_walk::{self, FunctionDfsEvent, HirVisitor, HirWalkError, VisitControl};
use crate::limits::Limits;
use crate::span::Span;
use crate::stage::StageKind;
use crate::sym::{BuiltinFn, BuiltinVar, SymbolId, SymbolKind};
use crate::types::Type;

#[derive(Clone, Debug, Default)]
pub(crate) struct ReachabilityInfo {
    pub reachable_funcs: BTreeSet<HirFuncId>,
    pub reachable_globals: BTreeSet<SymbolId>,
    pub static_uses: StaticInterfaceUses,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct StaticInterfaceUses {
    pub builtin_inputs: BTreeMap<String, Span>,
    pub builtin_outputs: BTreeMap<String, Span>,
}

#[derive(Default)]
struct ScanResult {
    callees: Vec<(HirFuncId, Span)>,
    globals: BTreeSet<SymbolId>,
    writes_storage: bool,
    walk_errors: Vec<HirWalkError>,
}

pub(crate) fn analyze_stage_reachability(
    stage: &mut TypedStage,
    _limits: &Limits,
    diags: &mut DiagnosticBag,
) -> ReachabilityInfo {
    let declared_globals: BTreeSet<SymbolId> = stage.globals.iter().copied().collect();
    let func_count = stage.functions.len();

    let mut static_uses = StaticInterfaceUses::default();
    let mut func_scans = Vec::with_capacity(func_count);
    for (_, func) in stage.functions.iter() {
        let mut visitor = ScanVisitor::new(&declared_globals, &mut static_uses);
        // WARN(spec-reading): deduplicate shared DAG expression nodes per function walk while still reporting cycles, no rule found
        if let Err(err) = hir_walk::visit_stmts(stage, &func.body, &mut visitor) {
            push_walk_error(&mut visitor.out.walk_errors, err);
        }
        func_scans.push(visitor.out);
    }

    let mut init_visitor = ScanVisitor::new(&declared_globals, &mut static_uses);
    for &(sym_id, init_expr) in &stage.global_inits {
        record_global_symbol(
            stage,
            sym_id,
            &declared_globals,
            &mut init_visitor.out.globals,
            &mut init_visitor.out.walk_errors,
        );
        if let Err(err) = hir_walk::visit_expr(stage, init_expr, &mut init_visitor) {
            push_walk_error(&mut init_visitor.out.walk_errors, err);
        }
    }
    let init_scan = init_visitor.out;

    let mut walk_errors = Vec::new();
    for scan in &func_scans {
        for err in &scan.walk_errors {
            push_walk_error(&mut walk_errors, err.clone());
        }
    }
    for err in &init_scan.walk_errors {
        push_walk_error(&mut walk_errors, err.clone());
    }

    // WARN(spec-reading): seed reachability from stage.entry and global_inits callees, GLSL 4.60 §6.1
    let reachable_funcs = hir_walk::close_reachable_func_ids(
        func_count,
        stage.entry,
        || Ok(init_scan.callees.iter().map(|&(id, _)| id)),
        |id| {
            Ok(func_scans[id.index()]
                .callees
                .iter()
                .map(|&(target, _)| target))
        },
        |error| {
            push_walk_error(&mut walk_errors, error);
            Ok(())
        },
    );
    if let Err(error) = &reachable_funcs {
        push_walk_error(&mut walk_errors, error.clone());
    }
    for err in &walk_errors {
        err.report_for_stage(stage, Some("reachability analysis"), None, diags);
    }
    let reachable_funcs = reachable_funcs.unwrap_or_default();

    detect_recursion(stage, &func_scans, &init_scan.callees, diags);

    let func_writes = propagate_writes_storage(&func_scans);

    let mut reachable_globals = init_scan.globals;
    for (fid, func) in stage.functions.iter_mut() {
        let is_reachable = reachable_funcs.contains(&fid);
        let writes = func_writes.get(fid.index()).copied().unwrap_or(false);
        func.reachable = is_reachable;
        func.writes_storage = writes;
        // WARN(spec-reading): exclude globals used only in unreachable functions from reachable_globals and expose reachable_funcs to drop unreachable-function errors, GLSL 4.60 §4.3.4
        if is_reachable && let Some(scan) = func_scans.get(fid.index()) {
            reachable_globals.extend(scan.globals.iter().copied());
        }
    }
    // Hoisted global initializers execute inside the entry prologue.
    if init_scan.writes_storage
        && let Some(entry_id) = stage.entry
        && entry_id.index() < stage.functions.len()
    {
        stage.functions.get_mut(entry_id).writes_storage = true;
    }

    ReachabilityInfo {
        reachable_funcs,
        reachable_globals,
        static_uses,
    }
}

fn record_first_use<K: Ord>(uses: &mut BTreeMap<K, Span>, key: K, span: Span) {
    uses.entry(key)
        .and_modify(|first| *first = (*first).min(span))
        .or_insert(span);
}

fn push_walk_error(errors: &mut Vec<HirWalkError>, err: HirWalkError) {
    if !errors.contains(&err) {
        errors.push(err);
    }
}

fn detect_recursion(
    stage: &TypedStage,
    func_scans: &[ScanResult],
    init_callees: &[(HirFuncId, Span)],
    diags: &mut DiagnosticBag,
) {
    let func_count = func_scans.len();
    let mut reported = BTreeSet::new();

    let mut start_order = Vec::with_capacity(func_count);
    let mut queued = BTreeSet::new();
    if let Some(entry_id) = stage.entry
        && entry_id.index() < func_count
        && queued.insert(entry_id)
    {
        start_order.push(entry_id);
    }
    for &(callee_id, _) in init_callees {
        if callee_id.index() < func_count && queued.insert(callee_id) {
            start_order.push(callee_id);
        }
    }
    // WARN(spec-reading): check static recursion across all functions including unreachable ones and global_inits callees, GLSL 4.60 §6.1.1
    for i in 0..func_count {
        let Ok(raw) = u32::try_from(i) else {
            break;
        };
        let fid = HirFuncId::from_raw(raw);
        if queued.insert(fid) {
            start_order.push(fid);
        }
    }

    let _ = hir_walk::walk_function_graph_dfs(
        func_count,
        start_order,
        |id| func_scans[id.index()].callees.as_slice(),
        |(callee, _)| callee,
        |event| {
            // WARN(spec-reading): report recursion once per target function at the back-edge call span rather than the declaration span, GLSL 4.60 §6.1.1
            if let FunctionDfsEvent::BackEdge {
                edge: (callee, call_span),
                ..
            } = event
                && reported.insert(callee)
                && callee.index() < stage.functions.len()
            {
                let name = &stage.functions.get(callee).name;
                diags.stage_error(
                    stage,
                    DiagCode::RecursionForbidden,
                    Some(call_span),
                    format!("recursive call to function `{name}` is forbidden in GLSL"),
                );
            }
            ControlFlow::Continue(())
        },
    );
}

fn propagate_writes_storage(func_scans: &[ScanResult]) -> Vec<bool> {
    let func_count = func_scans.len();
    let mut callers: Vec<Vec<HirFuncId>> = vec![Vec::new(); func_count];
    for (caller_idx, scan) in func_scans.iter().enumerate() {
        let Ok(raw) = u32::try_from(caller_idx) else {
            break;
        };
        let caller_id = HirFuncId::from_raw(raw);
        for &(callee_id, _) in &scan.callees {
            if let Some(list) = callers.get_mut(callee_id.index()) {
                list.push(caller_id);
            }
        }
    }

    let mut writes: Vec<bool> = func_scans.iter().map(|s| s.writes_storage).collect();
    let mut queue: Vec<HirFuncId> = writes
        .iter()
        .enumerate()
        .filter_map(|(i, &w)| {
            if w {
                u32::try_from(i).ok().map(HirFuncId::from_raw)
            } else {
                None
            }
        })
        .collect();

    while let Some(callee_id) = queue.pop() {
        if let Some(caller_list) = callers.get(callee_id.index()) {
            for &caller_id in caller_list {
                if let Some(slot) = writes.get_mut(caller_id.index())
                    && !*slot
                {
                    *slot = true;
                    queue.push(caller_id);
                }
            }
        }
    }
    writes
}

struct ScanVisitor<'a> {
    declared_globals: &'a BTreeSet<SymbolId>,
    static_uses: &'a mut StaticInterfaceUses,
    seen_callees: BTreeSet<HirFuncId>,
    out: ScanResult,
}

impl<'a> ScanVisitor<'a> {
    fn new(
        declared_globals: &'a BTreeSet<SymbolId>,
        static_uses: &'a mut StaticInterfaceUses,
    ) -> Self {
        Self {
            declared_globals,
            static_uses,
            seen_callees: BTreeSet::new(),
            out: ScanResult::default(),
        }
    }

    fn record_callee_call(&mut self, callee_id: HirFuncId, span: Span) {
        if self.seen_callees.insert(callee_id) {
            self.out.callees.push((callee_id, span));
        }
    }

    fn record_builtin_symbol(&mut self, stage: &TypedStage, id: SymbolId, span: Span) {
        if span.is_synthetic() || id.index() >= stage.symbols.symbols.len() {
            return;
        }
        let sym = stage.symbols.symbols.get(id);
        let uses = match sym.kind {
            SymbolKind::Builtin(
                BuiltinVar::Color
                | BuiltinVar::SecondaryColor
                | BuiltinVar::ClipDistance
                | BuiltinVar::CullDistance
                | BuiltinVar::TexCoord
                | BuiltinVar::FogFragCoord,
            ) if stage.stage == StageKind::Fragment => &mut self.static_uses.builtin_inputs,
            SymbolKind::Builtin(
                BuiltinVar::Position
                | BuiltinVar::PointSize
                | BuiltinVar::ClipVertex
                | BuiltinVar::ClipDistance
                | BuiltinVar::CullDistance
                | BuiltinVar::FrontColor
                | BuiltinVar::BackColor
                | BuiltinVar::FrontSecondaryColor
                | BuiltinVar::BackSecondaryColor
                | BuiltinVar::TexCoord
                | BuiltinVar::FogFragCoord,
            ) => &mut self.static_uses.builtin_outputs,
            _ => return,
        };
        record_first_use(uses, sym.name.clone(), span);
    }

    fn record_builtin_field(
        &mut self,
        stage: &TypedStage,
        base: HirExprId,
        index: u32,
        span: Span,
    ) {
        if span.is_synthetic() || base.index() >= stage.exprs.len() {
            return;
        }
        let ty = stage.exprs.get(base).ty;
        if ty.index() >= stage.types.len() {
            return;
        }
        let Type::Struct(block) = stage.types.get(ty) else {
            return;
        };
        if block.name.as_deref() != Some("gl_PerVertex") {
            return;
        }
        let Some(field) = block.fields.get(index as usize) else {
            return;
        };
        let uses = match hir_walk::expr_root_symbol(stage, base) {
            Ok(Some(id)) if id.index() < stage.symbols.symbols.len() => {
                match stage.symbols.symbols.get(id).kind {
                    SymbolKind::Builtin(BuiltinVar::GlIn) => &mut self.static_uses.builtin_inputs,
                    SymbolKind::Builtin(BuiltinVar::GlOut) => &mut self.static_uses.builtin_outputs,
                    _ => return,
                }
            }
            Err(err) => {
                push_walk_error(&mut self.out.walk_errors, err);
                return;
            }
            _ => return,
        };
        record_first_use(uses, field.name.clone(), span);
    }
}

impl HirVisitor for ScanVisitor<'_> {
    fn visit_stmt(&mut self, stage: &TypedStage, id: HirStmtId) -> VisitControl {
        if matches!(stage.stmts.get(id).kind, HirStmtKind::ImageStore { .. }) {
            self.out.writes_storage = true;
        }
        VisitControl::Continue
    }

    fn visit_expr(&mut self, stage: &TypedStage, id: HirExprId) -> VisitControl {
        let expr = stage.exprs.get(id);
        hir_walk::for_each_expr_write_target(stage, &expr.kind, &mut |target| {
            if expr_targets_storage(stage, target, &mut self.out.walk_errors) {
                self.out.writes_storage = true;
            }
        });
        match &expr.kind {
            HirExprKind::Symbol(sym_id) => {
                record_global_symbol(
                    stage,
                    *sym_id,
                    self.declared_globals,
                    &mut self.out.globals,
                    &mut self.out.walk_errors,
                );
                self.record_builtin_symbol(stage, *sym_id, expr.span);
            }
            HirExprKind::Field { base, field_index } => {
                self.record_builtin_field(stage, *base, *field_index, expr.span);
            }
            HirExprKind::Call { target, args: _ } => match target {
                // WARN(spec-reading): registered functions are identified by their call target ID for reachability and recursion, GLSL 4.60 no rule found
                CallTarget::User(callee_id) => {
                    self.record_callee_call(*callee_id, expr.span);
                }
                CallTarget::Builtin(builtin) => {
                    if *builtin == BuiltinFn::ImageStore || builtin.is_image_atomic() {
                        self.out.writes_storage = true;
                    }
                }
                CallTarget::TypeCtor(_) => {}
            },
            HirExprKind::ImageAtomic { .. } => self.out.writes_storage = true,
            HirExprKind::Const(_)
            | HirExprKind::ZeroValue
            | HirExprKind::Coerce { .. }
            | HirExprKind::Unary { .. }
            | HirExprKind::Assign { .. }
            | HirExprKind::Swizzle { .. }
            | HirExprKind::RuntimeArrayLength { .. }
            | HirExprKind::Binary { .. }
            | HirExprKind::Ternary { .. }
            | HirExprKind::Index { .. }
            | HirExprKind::Compose { .. }
            | HirExprKind::Sequence(_)
            | HirExprKind::SampleImage { .. }
            | HirExprKind::LoadImage { .. }
            | HirExprKind::ImageQuery { .. } => {}
        }
        VisitControl::Continue
    }
}

fn record_global_symbol(
    stage: &TypedStage,
    sym_id: SymbolId,
    declared_globals: &BTreeSet<SymbolId>,
    globals: &mut BTreeSet<SymbolId>,
    walk_errors: &mut Vec<HirWalkError>,
) {
    if sym_id.index() >= stage.symbols.symbols.len() {
        push_walk_error(walk_errors, HirWalkError::OutOfBoundsSymbol { id: sym_id });
        return;
    }
    match &stage.symbols.symbols.get(sym_id).kind {
        SymbolKind::Local | SymbolKind::Param { .. } => {}
        SymbolKind::Const(_) => {
            if declared_globals.contains(&sym_id) {
                globals.insert(sym_id);
            }
        }
        SymbolKind::UniformBlockMember { block, .. }
        | SymbolKind::StorageBlockMember { block, .. }
        | SymbolKind::InterfaceBlockMember { block, .. } => {
            globals.insert(sym_id);
            globals.insert(*block);
        }
        SymbolKind::GlobalPrivate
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
        | SymbolKind::Builtin(_) => {
            globals.insert(sym_id);
        }
    }
}

fn expr_targets_storage(
    stage: &TypedStage,
    expr_id: HirExprId,
    walk_errors: &mut Vec<HirWalkError>,
) -> bool {
    match hir_walk::expr_targets_storage_block(stage, expr_id) {
        Ok(targets_storage) => targets_storage,
        Err(err) => {
            push_walk_error(walk_errors, err);
            false
        }
    }
}

#[cfg(test)]
fn builtin_writes_storage(
    stage: &TypedStage,
    builtin: BuiltinFn,
    args: &[HirExprId],
    walk_errors: &mut Vec<HirWalkError>,
) -> bool {
    if builtin == BuiltinFn::ImageStore || builtin.is_image_atomic() {
        return true;
    }
    let mut writes = false;
    hir_walk::for_each_builtin_write_target(builtin, args, &mut |arg| {
        if expr_targets_storage(stage, arg, walk_errors) {
            writes = true;
        }
    });
    writes
}

#[cfg(test)]
mod tests {
    use super::{analyze_stage_reachability, builtin_writes_storage};
    use crate::ast::{AssignOp, ParamDir, UnaryOp};
    use crate::diag::{DiagCode, DiagnosticBag};
    use crate::hir::{
        CallTarget, HirExprId, HirExprKind, HirFuncId, HirStmtKind, ImageAtomicOp,
        ImageAtomicOperands,
    };
    use crate::hir_walk::HirWalkError;
    use crate::limits::Limits;
    use crate::span::Span;
    use crate::stage::StageKind;
    use crate::sym::{BuiltinFn, ConstValue, SymbolKind};
    use crate::test_util::{
        add_expr, add_expr_at, add_fn, add_global, add_main, add_stmt, add_stmt_at, add_symbol,
        empty_stage,
    };
    use crate::types::{ImageDim, ImageFormat, SampledKind, ScalarTy, StorageAccess, Type};

    #[test]
    fn marks_call_graph_and_global_init_reachability() {
        let mut stage = empty_stage(StageKind::Fragment);
        let void_ty = stage.types.intern(Type::Void);
        let f32_ty = stage.types.scalar(ScalarTy::F32);

        let used_u = add_global(&mut stage, "u_used", f32_ty, SymbolKind::UniformLoose);
        let init_u = add_global(&mut stage, "u_init", f32_ty, SymbolKind::UniformLoose);
        let dead_u = add_global(&mut stage, "u_dead", f32_ty, SymbolKind::UniformLoose);
        let saved_g = add_global(&mut stage, "saved", f32_ty, SymbolKind::GlobalPrivate);

        let e_used = add_expr(&mut stage, HirExprKind::Symbol(used_u), f32_ty);
        let s_ret_used = add_stmt(&mut stage, HirStmtKind::Return(Some(e_used)));
        let live_fn = add_fn(&mut stage, "live", vec![], f32_ty, vec![s_ret_used], false);

        let e_init_u = add_expr(&mut stage, HirExprKind::Symbol(init_u), f32_ty);
        let s_ret_init = add_stmt(&mut stage, HirStmtKind::Return(Some(e_init_u)));
        let init_fn = add_fn(
            &mut stage,
            "init_helper",
            vec![],
            f32_ty,
            vec![s_ret_init],
            false,
        );

        let e_dead_u = add_expr(&mut stage, HirExprKind::Symbol(dead_u), f32_ty);
        let s_ret_dead = add_stmt(&mut stage, HirStmtKind::Return(Some(e_dead_u)));
        let dead_fn = add_fn(&mut stage, "dead", vec![], f32_ty, vec![s_ret_dead], false);

        let e_call_dead = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(dead_fn),
                args: vec![],
            },
            f32_ty,
        );
        let s_dead_chain = add_stmt(&mut stage, HirStmtKind::Expr(e_call_dead));
        let dead_outer = add_fn(
            &mut stage,
            "dead_outer",
            vec![],
            void_ty,
            vec![s_dead_chain],
            false,
        );

        let e_call_live = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(live_fn),
                args: vec![],
            },
            f32_ty,
        );
        let s_main = add_stmt(&mut stage, HirStmtKind::Expr(e_call_live));
        let main_fn = add_main(&mut stage, vec![s_main], false);

        let e_call_init = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(init_fn),
                args: vec![],
            },
            f32_ty,
        );
        stage.global_inits.push((saved_g, e_call_init));

        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let info = analyze_stage_reachability(&mut stage, &limits, &mut diags);

        assert!(!diags.has_errors());
        assert!(stage.functions.get(main_fn).reachable);
        assert!(stage.functions.get(live_fn).reachable);
        assert!(stage.functions.get(init_fn).reachable);
        assert!(!stage.functions.get(dead_fn).reachable);
        assert!(!stage.functions.get(dead_outer).reachable);
        assert!(info.reachable_globals.contains(&used_u));
        assert!(info.reachable_globals.contains(&init_u));
        assert!(info.reachable_globals.contains(&saved_g));
        assert!(!info.reachable_globals.contains(&dead_u));
        assert!(!stage.functions.get(main_fn).writes_storage);

        stage.entry = None;
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let info = analyze_stage_reachability(&mut stage, &limits, &mut diags);
        assert!(!diags.has_errors());
        assert_eq!(
            info.reachable_funcs.into_iter().collect::<Vec<_>>(),
            [init_fn]
        );
        assert!(info.reachable_globals.contains(&init_u));
        assert!(!info.reachable_globals.contains(&used_u));
    }

    #[test]
    fn detects_direct_and_mutual_recursion_without_false_positive_on_dag() {
        let mut stage = empty_stage(StageKind::Vertex);
        let void_ty = stage.types.intern(Type::Void);

        // Diamond DAG: main -> left -> leaf, main -> right -> leaf.
        let leaf = add_fn(&mut stage, "leaf", vec![], void_ty, vec![], false);
        let call_leaf = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(leaf),
                args: vec![],
            },
            void_ty,
        );
        let s_leaf_a = add_stmt(&mut stage, HirStmtKind::Expr(call_leaf));
        let s_leaf_b = add_stmt(&mut stage, HirStmtKind::Expr(call_leaf));
        let left = add_fn(&mut stage, "left", vec![], void_ty, vec![s_leaf_a], false);
        let right = add_fn(&mut stage, "right", vec![], void_ty, vec![s_leaf_b], false);
        let call_left = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(left),
                args: vec![],
            },
            void_ty,
        );
        let call_right = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(right),
                args: vec![],
            },
            void_ty,
        );
        let s_left = add_stmt(&mut stage, HirStmtKind::Expr(call_left));
        let s_right = add_stmt(&mut stage, HirStmtKind::Expr(call_right));
        add_main(&mut stage, vec![s_left, s_right], false);

        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        analyze_stage_reachability(&mut stage, &limits, &mut diags);
        assert!(!diags.has_errors());

        // Add mutual recursion cycle: cyc_a -> cyc_b -> cyc_a.
        let cyc_a = add_fn(&mut stage, "cyc_a", vec![], void_ty, vec![], false);
        let call_a = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(cyc_a),
                args: vec![],
            },
            void_ty,
        );
        let s_call_a = add_stmt(&mut stage, HirStmtKind::Expr(call_a));
        let cyc_b = add_fn(&mut stage, "cyc_b", vec![], void_ty, vec![s_call_a], false);
        let call_b = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(cyc_b),
                args: vec![],
            },
            void_ty,
        );
        let s_call_b = add_stmt(&mut stage, HirStmtKind::Expr(call_b));
        stage.functions.get_mut(cyc_a).body.push(s_call_b);

        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        analyze_stage_reachability(&mut stage, &limits, &mut diags);
        assert!(diags.has_errors());
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::RecursionForbidden)
        );
    }

    #[test]
    fn tracks_writes_storage_through_direct_indirect_inout_atomic_and_image() {
        let limits = Limits::default();

        // Case 1: Read-only storage access and unreachable writer leave writes_storage false.
        let mut stage = empty_stage(StageKind::Vertex);
        let void_ty = stage.types.intern(Type::Void);
        let u32_ty = stage.types.scalar(ScalarTy::U32);
        let block = add_global(
            &mut stage,
            "Counts",
            u32_ty,
            SymbolKind::StorageBlock {
                block_name: "Counts".into(),
            },
        );
        let member = add_global(
            &mut stage,
            "n",
            u32_ty,
            SymbolKind::StorageBlockMember {
                block,
                field_index: 0,
            },
        );
        let sym_n = add_expr(&mut stage, HirExprKind::Symbol(member), u32_ty);
        let one = add_expr(&mut stage, HirExprKind::Const(ConstValue::U32(1)), u32_ty);
        let assign_n = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: sym_n,
                rhs: one,
            },
            u32_ty,
        );
        let s_write = add_stmt(&mut stage, HirStmtKind::Expr(assign_n));
        let dead_writer = add_fn(
            &mut stage,
            "dead_writer",
            vec![],
            void_ty,
            vec![s_write],
            false,
        );
        let s_read = add_stmt(&mut stage, HirStmtKind::Expr(sym_n));
        let main_fn = add_main(&mut stage, vec![s_read], false);

        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let _ = analyze_stage_reachability(&mut stage, &limits, &mut diags);
        assert!(!stage.functions.get(main_fn).writes_storage);
        assert!(stage.functions.get(dead_writer).writes_storage);
        assert!(!stage.functions.get(dead_writer).reachable);

        // Case 2: Passing storage member to inout parameter marks caller as writing storage.
        let param_sym = add_symbol(
            &mut stage,
            "c",
            u32_ty,
            SymbolKind::Param {
                dir: ParamDir::InOut,
            },
        );
        let bump = add_fn(
            &mut stage,
            "bump",
            vec![(param_sym, ParamDir::InOut)],
            void_ty,
            vec![],
            false,
        );
        let call_bump = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(bump),
                args: vec![sym_n],
            },
            void_ty,
        );
        let s_call_bump = add_stmt(&mut stage, HirStmtKind::Expr(call_bump));
        stage.functions.get_mut(main_fn).body.push(s_call_bump);

        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let _ = analyze_stage_reachability(&mut stage, &limits, &mut diags);
        assert!(stage.functions.get(main_fn).writes_storage);

        // Case 3: Post-increment on storage member writes storage.
        let mut stage_inc = empty_stage(StageKind::Vertex);
        let u32_ty = stage_inc.types.scalar(ScalarTy::U32);
        let blk = add_global(
            &mut stage_inc,
            "Buf",
            u32_ty,
            SymbolKind::StorageBlock {
                block_name: "Buf".into(),
            },
        );
        let e_blk = add_expr(&mut stage_inc, HirExprKind::Symbol(blk), u32_ty);
        let e_inc = add_expr(
            &mut stage_inc,
            HirExprKind::Unary {
                op: UnaryOp::PostInc,
                operand: e_blk,
            },
            u32_ty,
        );
        let s_inc = add_stmt(&mut stage_inc, HirStmtKind::Expr(e_inc));
        let m_inc = add_main(&mut stage_inc, vec![s_inc], false);
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let _ = analyze_stage_reachability(&mut stage_inc, &limits, &mut diags);
        assert!(stage_inc.functions.get(m_inc).writes_storage);

        let mut stage_img = empty_stage(StageKind::Vertex);
        let image_ty = stage_img.types.intern(Type::Image {
            dim: ImageDim::Buffer,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Uint,
            format: ImageFormat::R32ui,
            access: StorageAccess::READ_WRITE,
        });
        let image_symbol = add_global(&mut stage_img, "img", image_ty, SymbolKind::StorageImage);
        let image = add_expr(&mut stage_img, HirExprKind::Symbol(image_symbol), image_ty);
        let i32_ty = stage_img.types.scalar(ScalarTy::I32);
        let position = add_expr(
            &mut stage_img,
            HirExprKind::Const(ConstValue::I32(0)),
            i32_ty,
        );
        let u32_ty = stage_img.types.scalar(ScalarTy::U32);
        let value = add_expr(
            &mut stage_img,
            HirExprKind::Const(ConstValue::U32(1)),
            u32_ty,
        );
        let e_atomic = add_expr(
            &mut stage_img,
            HirExprKind::ImageAtomic {
                op: ImageAtomicOp::Add,
                operands: ImageAtomicOperands {
                    image,
                    position,
                    array_index: None,
                    sample: None,
                    coord_capture: None,
                },
                value,
            },
            u32_ty,
        );
        let s_atomic = add_stmt(&mut stage_img, HirStmtKind::Expr(e_atomic));
        let m_img = add_main(&mut stage_img, vec![s_atomic], false);
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let info = analyze_stage_reachability(&mut stage_img, &limits, &mut diags);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert!(stage_img.functions.get(m_img).writes_storage);
        assert!(info.reachable_globals.contains(&image_symbol));
    }

    #[test]
    fn examines_each_present_builtin_out_parameter() {
        let mut stage = empty_stage(StageKind::Vertex);
        let u32_ty = stage.types.scalar(ScalarTy::U32);
        let buffer = add_global(
            &mut stage,
            "Counts",
            u32_ty,
            SymbolKind::StorageBlock {
                block_name: "Counts".into(),
            },
        );
        let storage = add_expr(&mut stage, HirExprKind::Symbol(buffer), u32_ty);
        let input = add_expr(&mut stage, HirExprKind::ZeroValue, u32_ty);
        let invalid = HirExprId::from_raw(999);
        let mut errors = Vec::new();

        assert!(builtin_writes_storage(
            &stage,
            BuiltinFn::UmulExtended,
            &[input, input, storage],
            &mut errors,
        ));
        assert!(errors.is_empty());

        assert!(builtin_writes_storage(
            &stage,
            BuiltinFn::UmulExtended,
            &[input, input, storage, invalid],
            &mut errors,
        ));
        assert_eq!(errors, [HirWalkError::OutOfBoundsExpr { id: invalid }]);
    }

    #[test]
    fn traces_registered_calls_and_reports_invalid_arena_refs() {
        let limits = Limits::default();
        let mut stage = empty_stage(StageKind::Vertex);
        let void_ty = stage.types.intern(Type::Void);
        let u32_ty = stage.types.scalar(ScalarTy::U32);
        let e_atomic = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::ImageAtomicAdd),
                args: vec![],
            },
            u32_ty,
        );
        let s_atomic = add_stmt(&mut stage, HirStmtKind::Expr(e_atomic));
        let helper = add_fn(
            &mut stage,
            "synth_helper",
            vec![],
            void_ty,
            vec![s_atomic],
            false,
        );
        let e_call = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(helper),
                args: vec![],
            },
            void_ty,
        );
        let s_call = add_stmt(&mut stage, HirStmtKind::Expr(e_call));
        let main_fn = add_main(&mut stage, vec![s_call], false);

        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let _ = analyze_stage_reachability(&mut stage, &limits, &mut diags);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert!(stage.functions.get(helper).reachable);
        assert!(stage.functions.get(main_fn).writes_storage);

        let mut bad_stage = empty_stage(StageKind::Fragment);
        let bad_stmt = add_stmt(&mut bad_stage, HirStmtKind::Expr(HirExprId::from_raw(999)));
        add_main(&mut bad_stage, vec![bad_stmt], false);
        let mut bad_diags = DiagnosticBag::new(limits.max_diagnostics);
        let _ = analyze_stage_reachability(&mut bad_stage, &limits, &mut bad_diags);
        assert!(
            bad_diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::InternalError
                    && d.message
                        == "reachability analysis: expression handle 999 is out of bounds")
        );
    }

    #[test]
    fn continues_reachability_after_distinct_invalid_function_ids() {
        let limits = Limits::default();
        let mut stage = empty_stage(StageKind::Fragment);
        let f32_ty = stage.types.scalar(ScalarTy::F32);
        let init_global = add_global(&mut stage, "g", f32_ty, SymbolKind::GlobalPrivate);
        let root = add_fn(&mut stage, "init", vec![], f32_ty, vec![], false);
        let sibling = add_fn(&mut stage, "sibling", vec![], f32_ty, vec![], false);
        let leaf = add_fn(&mut stage, "leaf", vec![], f32_ty, vec![], false);
        let bad_entry = HirFuncId::from_raw(100);
        let bad_first = HirFuncId::from_raw(101);
        let bad_second = HirFuncId::from_raw(102);
        stage.entry = Some(bad_entry);

        let [init, first, valid, second, entry, nested] =
            [root, bad_first, sibling, bad_second, bad_entry, leaf].map(|callee| {
                add_expr(
                    &mut stage,
                    HirExprKind::Call {
                        target: CallTarget::User(callee),
                        args: vec![],
                    },
                    f32_ty,
                )
            });
        stage.global_inits.push((init_global, init));
        let [first, valid, second, entry, nested] = [first, valid, second, entry, nested]
            .map(|call| add_stmt(&mut stage, HirStmtKind::Expr(call)));
        stage.functions.get_mut(root).body = vec![first, valid, second];
        stage.functions.get_mut(sibling).body = vec![entry, second, first, nested];

        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let info = analyze_stage_reachability(&mut stage, &limits, &mut diags);
        assert_eq!(
            info.reachable_funcs.into_iter().collect::<Vec<_>>(),
            [root, sibling, leaf]
        );
        assert!(stage.functions.get(root).reachable);
        assert!(stage.functions.get(sibling).reachable);
        assert!(stage.functions.get(leaf).reachable);
        assert_eq!(diags.as_slice().len(), 3);
        for (diag, id) in diags
            .as_slice()
            .iter()
            .zip([bad_entry, bad_first, bad_second])
        {
            assert_eq!(diag.code, DiagCode::InternalError);
            assert_eq!(
                diag.message,
                format!(
                    "reachability analysis: function handle {} is out of bounds",
                    id.raw()
                ),
            );
        }
    }

    #[test]
    fn detects_recursion_through_global_inits() {
        let limits = Limits::default();

        let mut init_stage = empty_stage(StageKind::Fragment);
        let f32_ty = init_stage.types.scalar(ScalarTy::F32);
        let g = add_global(&mut init_stage, "g", f32_ty, SymbolKind::GlobalPrivate);

        let rec_a = add_fn(&mut init_stage, "init_rec_a", vec![], f32_ty, vec![], false);
        let call_a = add_expr_at(
            &mut init_stage,
            HirExprKind::Call {
                target: CallTarget::User(rec_a),
                args: vec![],
            },
            f32_ty,
            Span::new(10, 20),
        );
        let ret_a = add_stmt_at(
            &mut init_stage,
            HirStmtKind::Return(Some(call_a)),
            Span::new(10, 20),
        );
        let rec_b = add_fn(
            &mut init_stage,
            "init_rec_b",
            vec![],
            f32_ty,
            vec![ret_a],
            false,
        );
        let call_b = add_expr_at(
            &mut init_stage,
            HirExprKind::Call {
                target: CallTarget::User(rec_b),
                args: vec![],
            },
            f32_ty,
            Span::new(21, 31),
        );
        let ret_b = add_stmt_at(
            &mut init_stage,
            HirStmtKind::Return(Some(call_b)),
            Span::new(21, 31),
        );
        init_stage.functions.get_mut(rec_a).body.push(ret_b);

        add_main(&mut init_stage, vec![], false);

        let init_call = add_expr_at(
            &mut init_stage,
            HirExprKind::Call {
                target: CallTarget::User(rec_a),
                args: vec![],
            },
            f32_ty,
            Span::new(1, 9),
        );
        init_stage.global_inits.push((g, init_call));

        let mut init_diags = DiagnosticBag::new(limits.max_diagnostics);
        let _ = analyze_stage_reachability(&mut init_stage, &limits, &mut init_diags);
        assert!(init_stage.functions.get(rec_a).reachable);
        assert!(init_stage.functions.get(rec_b).reachable);
        let [diag] = init_diags.as_slice() else {
            panic!(
                "expected one recursion diagnostic, got {:?}",
                init_diags.as_slice()
            );
        };
        assert_eq!(diag.code, DiagCode::RecursionForbidden);
        assert_eq!(diag.span, Some(Span::new(10, 20)));
    }

    #[test]
    fn reports_cyclic_hir_expr_as_internal_error() {
        let limits = Limits::default();
        let mut stage = empty_stage(StageKind::Fragment);
        let u32_ty = stage.types.scalar(ScalarTy::U32);

        let zero = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::U32(0)),
            u32_ty,
            Span::new(1, 2),
        );
        let cyc_lhs = add_expr_at(&mut stage, HirExprKind::ZeroValue, u32_ty, Span::new(3, 4));
        stage.exprs.get_mut(cyc_lhs).kind = HirExprKind::Index {
            base: cyc_lhs,
            index: zero,
        };
        let assign = add_expr_at(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: cyc_lhs,
                rhs: zero,
            },
            u32_ty,
            Span::new(3, 8),
        );
        let s_assign = add_stmt_at(&mut stage, HirStmtKind::Expr(assign), Span::new(3, 8));
        add_main(&mut stage, vec![s_assign], false);

        for span in [Span::new(3, 4), Span::SYNTHETIC] {
            stage.exprs.get_mut(cyc_lhs).span = span;
            let mut diags = DiagnosticBag::new(limits.max_diagnostics);
            let _ = analyze_stage_reachability(&mut stage, &limits, &mut diags);
            let [diag] = diags.as_slice() else {
                panic!("expected one cycle diagnostic, got {:?}", diags.as_slice());
            };
            assert_eq!(diag.code, DiagCode::InternalError);
            assert_eq!(
                diag.message,
                "reachability analysis: cycle detected in HIR graph"
            );
            assert_eq!(diag.span, (!span.is_synthetic()).then_some(span));
        }
    }
}
