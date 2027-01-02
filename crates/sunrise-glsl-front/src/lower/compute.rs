use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{BinaryOp, MemoryQual};
use crate::diag::{DiagCode, Diagnostic, DiagnosticBag, Severity};
use crate::env::Environment;
use crate::hir::{
    BarrierMask, CallTarget, ComputeLayout, HirExprId, HirExprKind, HirFuncId, HirStmtId,
    HirStmtKind, TypedProgram, TypedStage,
};
use crate::hir_walk::{self, HirStmtChild, HirVisitor, HirWalkError, VisitControl, VisitOpts};
use crate::limits::Limits;
use crate::lower::hir_build::HirBuilder;
use crate::result::{
    ComputeReflection, ConstDirectiveEntry, ImageReflection, ProgramReflection, UsedResources,
};
use crate::span::Span;
use crate::stage::{StageKind, StageMask};
use crate::sym::{BindingSpec, BuiltinFn, BuiltinVar, ConstValue, Symbol, SymbolId, SymbolKind};
use crate::types::{ScalarTy, StorageAccess, Type, TypeId, VecSize};

const MAX_WALK_DEPTH: usize = 512;

pub(crate) fn lower_compute(
    program: &mut TypedProgram,
    reflection: &mut ProgramReflection,
    used: &mut UsedResources,
    const_directives: &[ConstDirectiveEntry],
    env: &Environment,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) {
    let Some(stage) = program.stages.get_mut(&StageKind::Compute) else {
        return;
    };
    if stage
        .diagnostics
        .iter()
        .any(|d| d.severity == Severity::Error)
    {
        return;
    }

    let local_size = resolve_local_size(stage, diags);
    lower_work_group_size(stage, local_size);

    let requested_work_groups = env
        .compute
        .work_groups_const
        .as_deref()
        .and_then(|name| extract_work_groups(stage, const_directives, name, diags));
    // Omitted directive defaults to [1.0, 1.0]; invalid values already pushed an error.
    let work_groups_render = env
        .compute
        .work_groups_render_const
        .as_deref()
        .and_then(|name| extract_work_groups_render(stage, const_directives, name, diags))
        .unwrap_or([1.0, 1.0]);

    if env.compute.insert_atomic_barriers {
        insert_shared_atomic_barriers(stage, diags);
    }

    let snapshot_images = if env.compute.snapshot_non_coherent_rw_images {
        snapshot_rw_images(stage, reflection, used, env, diags)
    } else {
        Vec::new()
    };

    let mut dispatch_work_groups = requested_work_groups;
    let mut folded = false;
    if env.compute.fold_oversized_workgroups
        && let Some(groups) = requested_work_groups
        && groups.iter().any(|&n| n > limits.max_workgroups_per_dim)
    {
        if groups[0] == 0 || groups[1] == 0 || groups[2] == 0 {
            dispatch_work_groups = Some([0, 0, 0]);
        } else {
            match factor_work_groups(groups, limits.max_workgroups_per_dim) {
                Some((dispatch, xy)) => {
                    dispatch_work_groups = Some(dispatch);
                    folded = true;
                    apply_work_group_fold(stage, groups, dispatch, xy, local_size, diags);
                }
                None => {
                    let located = env
                        .compute
                        .work_groups_const
                        .as_deref()
                        .and_then(|name| find_const_directive(stage, const_directives, name));
                    let msg = format!(
                        "workGroups {groups:?} cannot be dispatched within {} per dimension",
                        limits.max_workgroups_per_dim
                    );
                    push_optional_const_diag(
                        stage,
                        located.as_ref(),
                        DiagCode::WorkgroupLimitExceeded,
                        msg,
                        diags,
                    );
                }
            }
        }
    }

    reflection.compute = Some(ComputeReflection {
        local_size,
        requested_work_groups,
        dispatch_work_groups,
        folded,
        work_groups_render,
        snapshot_images,
    });
}

fn resolve_local_size(stage: &mut TypedStage, diags: &mut DiagnosticBag) -> [u32; 3] {
    let raw = stage.compute_layout.map_or([1, 1, 1], |c| c.local_size);
    let mut fixed = raw;
    let mut had_zero = false;
    for axis in &mut fixed {
        if *axis == 0 {
            had_zero = true;
            *axis = 1;
        }
    }
    if had_zero {
        diags.stage_error(
            stage,
            DiagCode::InvalidLayoutQualifier,
            None,
            "compute local_size must be at least 1 in every dimension",
        );
    }
    stage.compute_layout = Some(ComputeLayout { local_size: fixed });
    fixed
}

fn uvec3_const(uvec3_ty: TypeId, values: [u32; 3]) -> ConstValue {
    ConstValue::Composite {
        ty: uvec3_ty,
        elements: vec![
            ConstValue::U32(values[0]),
            ConstValue::U32(values[1]),
            ConstValue::U32(values[2]),
        ],
    }
}

fn lower_work_group_size(stage: &mut TypedStage, local_size: [u32; 3]) {
    let wg_syms: BTreeSet<SymbolId> = stage
        .symbols
        .symbols
        .iter()
        .filter_map(|(id, sym)| {
            matches!(sym.kind, SymbolKind::Builtin(BuiltinVar::WorkGroupSize)).then_some(id)
        })
        .collect();
    if wg_syms.is_empty() {
        return;
    }

    let uvec3_ty = stage.types.vec(ScalarTy::U32, VecSize::Three);
    let wg_const = uvec3_const(uvec3_ty, local_size);

    // WARN(spec-reading): replaces gl_WorkGroupSize with const uvec3(local_size) and drops the builtin global, GLSL 4.60 §7.1.3
    for (_, expr) in stage.exprs.iter_mut() {
        if matches!(expr.kind, HirExprKind::Symbol(sym) if wg_syms.contains(&sym)) {
            expr.kind = HirExprKind::Const(wg_const.clone());
            expr.ty = uvec3_ty;
        }
    }
    for &sym_id in &wg_syms {
        let sym = stage.symbols.symbols.get_mut(sym_id);
        sym.kind = SymbolKind::Const(wg_const.clone());
        sym.ty = uvec3_ty;
        sym.const_init = Some(wg_const.clone());
    }
    stage.globals.retain(|id| !wg_syms.contains(id));
}

struct LocatedConst {
    value: ConstValue,
    span: Option<Span>,
    location: Option<(String, u32, u32)>,
}

fn const_symbol_value(stage: &TypedStage, sym_id: SymbolId) -> Option<ConstValue> {
    let sym = stage.symbols.symbols.get(sym_id);
    if let SymbolKind::Const(val) = &sym.kind {
        return Some(val.clone());
    }
    sym.const_init.clone()
}

fn find_global_const_symbol(stage: &TypedStage, name: &str) -> Option<(SymbolId, ConstValue)> {
    for (_, scope) in stage.symbols.scopes.iter() {
        if scope.parent.is_none()
            && let Some(&sym_id) = scope.values.get(name)
            && let Some(val) = const_symbol_value(stage, sym_id)
        {
            return Some((sym_id, val));
        }
    }
    for &sym_id in &stage.globals {
        if stage.symbols.symbols.get(sym_id).name == name
            && let Some(val) = const_symbol_value(stage, sym_id)
        {
            return Some((sym_id, val));
        }
    }
    None
}

fn find_const_directive(
    stage: &TypedStage,
    const_directives: &[ConstDirectiveEntry],
    name: &str,
) -> Option<LocatedConst> {
    if let Some(entry) = const_directives
        .iter()
        .rev()
        .find(|e| e.stage == StageKind::Compute && e.name == name)
    {
        let span = find_global_const_symbol(stage, name)
            .map(|(sym_id, _)| stage.symbols.symbols.get(sym_id).span)
            .filter(|sp| !sp.is_synthetic());
        return Some(LocatedConst {
            value: entry.value.clone(),
            span,
            location: Some((entry.file.clone(), entry.line, entry.column)),
        });
    }
    let (sym_id, value) = find_global_const_symbol(stage, name)?;
    let span = stage.symbols.symbols.get(sym_id).span;
    Some(LocatedConst {
        value,
        span: (!span.is_synthetic()).then_some(span),
        location: None,
    })
}

fn push_optional_const_diag(
    stage: &TypedStage,
    located: Option<&LocatedConst>,
    code: DiagCode,
    message: String,
    diags: &mut DiagnosticBag,
) {
    if let Some(loc) = located {
        if let Some(span) = loc.span {
            diags.stage_error(stage, code, Some(span), message);
            return;
        }
        if let Some((file, line, column)) = &loc.location {
            diags.push(Diagnostic {
                severity: Severity::Error,
                code,
                stage: Some(StageKind::Compute),
                file: file.clone(),
                line: *line,
                column: *column,
                span: None,
                message,
                notes: Vec::new(),
            });
            return;
        }
    }
    diags.stage_error(stage, code, None, message);
}

// WARN(spec-reading): extracts workGroups as non-negative 3-int vector (1-arg splat allowed, last directive wins), no rule found
fn extract_work_groups(
    stage: &TypedStage,
    const_directives: &[ConstDirectiveEntry],
    name: &str,
    diags: &mut DiagnosticBag,
) -> Option<[u32; 3]> {
    let located = find_const_directive(stage, const_directives, name)?;
    let elems: Option<[&ConstValue; 3]> = match &located.value {
        ConstValue::Composite { ty, elements } => match elements.as_slice() {
            [a, b, c] => Some([a, b, c]),
            [only]
                if ty.index() < stage.types.len()
                    && matches!(
                        stage.types.get(*ty),
                        Type::Vector {
                            size: VecSize::Three,
                            ..
                        }
                    ) =>
            {
                Some([only, only, only])
            }
            _ => None,
        },
        _ => None,
    };
    let Some(elems) = elems else {
        push_optional_const_diag(
            stage,
            Some(&located),
            DiagCode::InvalidLayoutQualifier,
            format!("`{name}` must be a 3-component integer vector"),
            diags,
        );
        return None;
    };
    let (Some(x), Some(y), Some(z)) = (elems[0].as_u32(), elems[1].as_u32(), elems[2].as_u32())
    else {
        push_optional_const_diag(
            stage,
            Some(&located),
            DiagCode::InvalidLayoutQualifier,
            format!("`{name}` must contain non-negative integer components"),
            diags,
        );
        return None;
    };
    Some([x, y, z])
}

// WARN(spec-reading): extracts workGroupsRender as non-negative finite vec2/vec3 (validates z then drops it, omitted defaults [1,1]), no rule found
fn extract_work_groups_render(
    stage: &TypedStage,
    const_directives: &[ConstDirectiveEntry],
    name: &str,
    diags: &mut DiagnosticBag,
) -> Option<[f32; 2]> {
    let located = find_const_directive(stage, const_directives, name)?;
    let parts: Option<(&ConstValue, &ConstValue, Option<&ConstValue>)> = match &located.value {
        ConstValue::Composite { ty, elements } => match elements.as_slice() {
            [a, b] => Some((a, b, None)),
            [a, b, c] => Some((a, b, Some(c))),
            [only]
                if ty.index() < stage.types.len()
                    && matches!(
                        stage.types.get(*ty),
                        Type::Vector {
                            size: VecSize::Two | VecSize::Three,
                            ..
                        }
                    ) =>
            {
                Some((only, only, None))
            }
            _ => None,
        },
        _ => None,
    };
    let Some((a, b, c)) = parts else {
        push_optional_const_diag(
            stage,
            Some(&located),
            DiagCode::InvalidLayoutQualifier,
            format!("`{name}` must be a 2- or 3-component vector"),
            diags,
        );
        return None;
    };
    let valid_f32 = |v: &ConstValue| v.as_f32().filter(|f| f.is_finite() && *f >= 0.0);
    match (valid_f32(a), valid_f32(b), c.map(valid_f32)) {
        (Some(x), Some(y), None | Some(Some(_))) => Some([x, y]),
        _ => {
            push_optional_const_diag(
                stage,
                Some(&located),
                DiagCode::InvalidLayoutQualifier,
                format!("`{name}` must contain non-negative finite components"),
                diags,
            );
            None
        }
    }
}

fn largest_divisor_le(n: u32, limit: u32) -> u32 {
    // Callers only invoke this for positive totals and positive dimension limits.
    if n == 0 || limit == 0 {
        return 1;
    }
    if n <= limit {
        return n;
    }
    let mut best = 1u32;
    let mut i = 1u32;
    while i <= n / i {
        if n.is_multiple_of(i) {
            if i <= limit && i > best {
                best = i;
            }
            let other = n / i;
            if other <= limit && other > best {
                best = other;
            }
        }
        if i == u32::MAX {
            break;
        }
        i += 1;
    }
    best
}

fn factor_work_groups(groups: [u32; 3], max_dim: u32) -> Option<([u32; 3], u32)> {
    if max_dim == 0 {
        return None;
    }
    let xy = groups[0].checked_mul(groups[1])?;
    let total = xy.checked_mul(groups[2])?;
    let a = largest_divisor_le(total, max_dim);
    let rem = total / a;
    let b = largest_divisor_le(rem, max_dim);
    let c = rem / b;
    if c > max_dim {
        return None;
    }
    Some(([a, b, c], xy))
}

fn unique_symbol_name(stage: &TypedStage, base: &str) -> String {
    let exists = |candidate: &str| {
        stage
            .symbols
            .symbols
            .iter()
            .any(|(_, s)| s.name == candidate)
    };
    if !exists(base) {
        return base.to_owned();
    }
    for n in 0u32.. {
        let candidate = format!("{base}_{n}");
        if !exists(&candidate) {
            return candidate;
        }
    }
    // Arena holds at most u32::MAX symbols, so at least one candidate above is unused.
    base.to_owned()
}

fn build_linear_group_expr(
    b: &mut HirBuilder<'_>,
    real_wg_id_sym: SymbolId,
    dispatch: [u32; 3],
    u32_ty: TypeId,
) -> HirExprId {
    let span = Span::SYNTHETIC;
    let wg_x_base = b.sym(real_wg_id_sym, span);
    let wg_x = b.swizzle_scalar(wg_x_base, 0, u32_ty, span);
    let wg_y_base = b.sym(real_wg_id_sym, span);
    let wg_y = b.swizzle_scalar(wg_y_base, 1, u32_ty, span);
    let wg_z_base = b.sym(real_wg_id_sym, span);
    let wg_z = b.swizzle_scalar(wg_z_base, 2, u32_ty, span);
    let b_lit = b.const_u32(dispatch[1], span);
    let b_mul_z = b.bin(BinaryOp::Mul, b_lit, wg_z, u32_ty, span);
    let y_add_bz = b.bin(BinaryOp::Add, wg_y, b_mul_z, u32_ty, span);
    let a_lit = b.const_u32(dispatch[0], span);
    let a_mul_yz = b.bin(BinaryOp::Mul, a_lit, y_add_bz, u32_ty, span);
    b.bin(BinaryOp::Add, wg_x, a_mul_yz, u32_ty, span)
}

fn build_unfold_vec_from_group<'s>(
    b: &mut HirBuilder<'s>,
    mut make_group: impl FnMut(&mut HirBuilder<'s>) -> HirExprId,
    groups: [u32; 3],
    xy: u32,
    u32_ty: TypeId,
    uvec3_ty: TypeId,
) -> HirExprId {
    let span = Span::SYNTHETIC;
    let g0 = make_group(b);
    let x_lit0 = b.const_u32(groups[0], span);
    let unfold_x = b.bin(BinaryOp::Mod, g0, x_lit0, u32_ty, span);

    let g1 = make_group(b);
    let x_lit1 = b.const_u32(groups[0], span);
    let div_x = b.bin(BinaryOp::Div, g1, x_lit1, u32_ty, span);
    let y_lit = b.const_u32(groups[1], span);
    let unfold_y = b.bin(BinaryOp::Mod, div_x, y_lit, u32_ty, span);

    let g2 = make_group(b);
    let xy_lit = b.const_u32(xy, span);
    let unfold_z = b.bin(BinaryOp::Div, g2, xy_lit, u32_ty, span);

    b.compose(uvec3_ty, vec![unfold_x, unfold_y, unfold_z], span)
}

// WARN(spec-reading): folds workGroups > max_dim via X-major bijection and rebuilds gl_GlobalInvocationID = wg * local_size + local_id, GLSL 4.60 §7.1.3
fn apply_work_group_fold(
    stage: &mut TypedStage,
    groups: [u32; 3],
    dispatch: [u32; 3],
    xy: u32,
    local_size: [u32; 3],
    diags: &mut DiagnosticBag,
) {
    let u32_ty = stage.types.scalar(ScalarTy::U32);
    let uvec3_ty = stage.types.vec(ScalarTy::U32, VecSize::Three);

    let mut wg_id_syms = BTreeSet::new();
    let mut global_inv_syms = BTreeSet::new();
    let mut num_wg_syms = BTreeSet::new();
    for (id, sym) in stage.symbols.symbols.iter() {
        match &sym.kind {
            SymbolKind::Builtin(BuiltinVar::WorkGroupId) => {
                wg_id_syms.insert(id);
            }
            SymbolKind::Builtin(BuiltinVar::GlobalInvocationId) => {
                global_inv_syms.insert(id);
            }
            SymbolKind::Builtin(BuiltinVar::NumWorkGroups) => {
                num_wg_syms.insert(id);
            }
            _ => {}
        }
    }

    let folded_wg_name = unique_symbol_name(stage, "sr_work_group_id");
    let folded_wg_sym =
        HirBuilder::new(stage).private_global(folded_wg_name, uvec3_ty, Span::SYNTHETIC);

    let wg_size_val = uvec3_const(uvec3_ty, local_size);
    let num_wg_val = uvec3_const(uvec3_ty, groups);
    let orig_expr_count = stage.exprs.len() as u32;
    let mut local_inv_sym: Option<SymbolId> = None;

    // Rewrite existing references before allocating the entry prologue that reads the real WorkGroupId.
    for raw in 0..orig_expr_count {
        let expr_id = HirExprId::from_raw(raw);
        let (sym_id, span) = match &stage.exprs.get(expr_id).kind {
            HirExprKind::Symbol(s) => (*s, stage.exprs.get(expr_id).span),
            _ => continue,
        };
        if wg_id_syms.contains(&sym_id) {
            let expr = stage.exprs.get_mut(expr_id);
            expr.kind = HirExprKind::Symbol(folded_wg_sym);
            expr.ty = uvec3_ty;
        } else if global_inv_syms.contains(&sym_id) {
            let mut b = HirBuilder::new(stage);
            let local_sym = *local_inv_sym.get_or_insert_with(|| {
                b.find_or_alloc_builtin(
                    BuiltinVar::LocalInvocationId,
                    "gl_LocalInvocationID",
                    uvec3_ty,
                    Span::SYNTHETIC,
                )
            });
            let wg_ref = b.sym(folded_wg_sym, span);
            let wg_size_expr = b.expr(HirExprKind::Const(wg_size_val.clone()), uvec3_ty, span);
            let mul_expr = b.bin(BinaryOp::Mul, wg_ref, wg_size_expr, uvec3_ty, span);
            let local_ref = b.sym(local_sym, span);
            let expr = b.stage.exprs.get_mut(expr_id);
            expr.kind = HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: mul_expr,
                rhs: local_ref,
            };
            expr.ty = uvec3_ty;
        } else if num_wg_syms.contains(&sym_id) {
            let expr = stage.exprs.get_mut(expr_id);
            expr.kind = HirExprKind::Const(num_wg_val.clone());
            expr.ty = uvec3_ty;
        }
    }

    let real_wg_id_sym = HirBuilder::new(stage).find_or_alloc_builtin(
        BuiltinVar::WorkGroupId,
        "gl_WorkGroupID",
        uvec3_ty,
        Span::SYNTHETIC,
    );
    stage
        .globals
        .retain(|id| !global_inv_syms.contains(id) && !num_wg_syms.contains(id));

    let mut global_inits_need_wg = false;
    for &(_, init_expr) in &stage.global_inits {
        match expr_references_symbol(stage, init_expr, folded_wg_sym) {
            Ok(true) => {
                global_inits_need_wg = true;
                break;
            }
            Ok(false) => {}
            Err(err) => {
                err.report_for_stage(stage, Some("compute lowering"), None, diags);
                return;
            }
        }
    }
    if global_inits_need_wg {
        let mut b = HirBuilder::new(stage);
        let inline_unfold = build_unfold_vec_from_group(
            &mut b,
            |b| build_linear_group_expr(b, real_wg_id_sym, dispatch, u32_ty),
            groups,
            xy,
            u32_ty,
            uvec3_ty,
        );
        stage.global_inits.insert(0, (folded_wg_sym, inline_unfold));
    }

    let Some(entry_id) = stage.entry else {
        return;
    };

    let group_name = unique_symbol_name(stage, "sr_group");
    let (decl_group_stmt, assign_wg_stmt) = {
        let mut b = HirBuilder::new(stage);
        let linear_expr = build_linear_group_expr(&mut b, real_wg_id_sym, dispatch, u32_ty);
        let group_sym = b.local(group_name, u32_ty, Span::SYNTHETIC);
        let decl_group_stmt = b.local_decl(group_sym, Some(linear_expr), Span::SYNTHETIC);
        let unfold_vec = build_unfold_vec_from_group(
            &mut b,
            |b| b.sym(group_sym, Span::SYNTHETIC),
            groups,
            xy,
            u32_ty,
            uvec3_ty,
        );
        let lhs_wg = b.sym(folded_wg_sym, Span::SYNTHETIC);
        let assign_wg_stmt = b.assign_stmt(lhs_wg, unfold_vec, Span::SYNTHETIC);
        (decl_group_stmt, assign_wg_stmt)
    };

    stage
        .functions
        .get_mut(entry_id)
        .body
        .splice(0..0, [decl_group_stmt, assign_wg_stmt]);
}

fn expr_references_symbol(
    stage: &TypedStage,
    expr_id: HirExprId,
    target: SymbolId,
) -> Result<bool, HirWalkError> {
    struct RefVisitor {
        target: SymbolId,
        found: bool,
    }
    impl HirVisitor for RefVisitor {
        fn visit_expr(&mut self, stage: &TypedStage, id: HirExprId) -> VisitControl {
            if matches!(stage.exprs.get(id).kind, HirExprKind::Symbol(sym) if sym == self.target) {
                self.found = true;
                return VisitControl::Stop;
            }
            VisitControl::Continue
        }
    }
    let mut visitor = RefVisitor {
        target,
        found: false,
    };
    let opts = VisitOpts {
        max_depth: Some(MAX_WALK_DEPTH),
        ..VisitOpts::default()
    };
    hir_walk::visit_expr_with_opts(stage, expr_id, opts, &mut visitor)?;
    Ok(visitor.found)
}

// WARN(spec-reading): inserts workgroup control+memory barrier at top-level main without return (not memory-only), GLSL 4.60 §8.16
fn insert_shared_atomic_barriers(stage: &mut TypedStage, diags: &mut DiagnosticBag) {
    let Some(entry_id) = stage.entry else {
        return;
    };
    let has_shared = stage
        .symbols
        .symbols
        .iter()
        .any(|(_, s)| matches!(s.kind, SymbolKind::WorkgroupShared));
    if !has_shared {
        return;
    }

    let entry_body = stage.functions.get(entry_id).body.clone();
    // An early return means not every invocation would reach a workgroup barrier.
    match stmts_contain_return(stage, &entry_body) {
        Ok(true) => return,
        Ok(false) => {}
        Err(err) => {
            err.report_for_stage(stage, Some("compute lowering"), None, diags);
            return;
        }
    }

    let mut touches_fn = BTreeSet::new();
    let mut callees_by_fn: BTreeMap<HirFuncId, BTreeSet<HirFuncId>> = BTreeMap::new();
    for (func_id, func) in stage.functions.iter() {
        if func_id == entry_id {
            continue;
        }
        match stmts_touch_shared_atomic(stage, &func.body, &BTreeSet::new()) {
            Ok(true) => {
                touches_fn.insert(func_id);
            }
            Ok(false) => {}
            Err(err) => {
                err.report_for_stage(stage, Some("compute lowering"), None, diags);
                return;
            }
        }
        // WARN(spec-reading): follows calls to registered function IDs for shared atomic discovery, no rule found
        match hir_walk::collect_callees_with_opts(stage, &func.body, &[]) {
            Ok(callees) => {
                callees_by_fn.insert(func_id, callees);
            }
            Err(err) => {
                err.report_for_stage(stage, Some("compute lowering"), None, diags);
                return;
            }
        }
    }

    let max_iters = stage.functions.len();
    for _ in 0..max_iters {
        let mut added = false;
        for (&func_id, callees) in &callees_by_fn {
            if !touches_fn.contains(&func_id) && callees.iter().any(|c| touches_fn.contains(c)) {
                touches_fn.insert(func_id);
                added = true;
            }
        }
        if !added {
            break;
        }
    }

    let mut target_block: Option<HirStmtId> = None;
    let mut top_stmts = entry_body;
    let mut unwrap_depth = 0;
    while top_stmts.len() == 1 && unwrap_depth < MAX_WALK_DEPTH {
        let only = top_stmts[0];
        if let HirStmtKind::Block(inner) = &stage.stmts.get(only).kind {
            target_block = Some(only);
            top_stmts = inner.clone();
            unwrap_depth += 1;
        } else {
            break;
        }
    }
    if top_stmts.len() == 1 && matches!(stage.stmts.get(top_stmts[0]).kind, HirStmtKind::Block(_)) {
        HirWalkError::DepthExceeded {
            span: stage.stmts.get(top_stmts[0]).span,
        }
        .report_for_stage(stage, Some("compute lowering"), None, diags);
        return;
    }

    let mut insert_after = Vec::new();
    for (i, &stmt_id) in top_stmts.iter().enumerate() {
        let next_non_empty = top_stmts[i + 1..]
            .iter()
            .copied()
            .find(|&id| !matches!(stage.stmts.get(id).kind, HirStmtKind::Empty));
        let Some(next_id) = next_non_empty else {
            continue;
        };
        let next_is_barrier = match is_barrier_stmt(stage, next_id, 0) {
            Ok(v) => v,
            Err(err) => {
                err.report_for_stage(stage, Some("compute lowering"), None, diags);
                return;
            }
        };
        if next_is_barrier {
            continue;
        }
        match stmts_touch_shared_atomic(stage, &[stmt_id], &touches_fn) {
            Ok(true) => insert_after.push(i),
            Ok(false) => {}
            Err(err) => {
                err.report_for_stage(stage, Some("compute lowering"), None, diags);
                return;
            }
        }
    }
    if insert_after.is_empty() {
        return;
    }

    let mut new_stmts = Vec::with_capacity(top_stmts.len() + insert_after.len());
    let mut next_insert = 0;
    for (i, &stmt_id) in top_stmts.iter().enumerate() {
        new_stmts.push(stmt_id);
        if insert_after.get(next_insert) == Some(&i) {
            next_insert += 1;
            let barrier_id = HirBuilder::new(stage).stmt(
                HirStmtKind::Barrier(BarrierMask {
                    execution_workgroup: true,
                    memory_workgroup: true,
                    ..BarrierMask::default()
                }),
                Span::SYNTHETIC,
            );
            new_stmts.push(barrier_id);
        }
    }

    if let Some(block_id) = target_block {
        stage.stmts.get_mut(block_id).kind = HirStmtKind::Block(new_stmts);
    } else {
        stage.functions.get_mut(entry_id).body = new_stmts;
    }
}

fn stmts_contain_return(stage: &TypedStage, stmts: &[HirStmtId]) -> Result<bool, HirWalkError> {
    struct ReturnVisitor {
        found: bool,
    }
    impl HirVisitor for ReturnVisitor {
        fn visit_stmt(&mut self, stage: &TypedStage, id: HirStmtId) -> VisitControl {
            if matches!(stage.stmts.get(id).kind, HirStmtKind::Return(_)) {
                self.found = true;
                return VisitControl::Stop;
            }
            VisitControl::Continue
        }
    }
    let mut visitor = ReturnVisitor { found: false };
    let opts = VisitOpts {
        visit_exprs: false,
        max_depth: Some(MAX_WALK_DEPTH),
        ..VisitOpts::default()
    };
    hir_walk::visit_stmts_with_opts(stage, stmts, opts, &mut visitor)?;
    Ok(visitor.found)
}

fn is_barrier_stmt(
    stage: &TypedStage,
    stmt_id: HirStmtId,
    depth: usize,
) -> Result<bool, HirWalkError> {
    if depth >= MAX_WALK_DEPTH {
        return Err(HirWalkError::DepthExceeded {
            span: stage.stmts.get(stmt_id).span,
        });
    }
    match &stage.stmts.get(stmt_id).kind {
        HirStmtKind::Barrier(mask) => Ok(mask.execution_workgroup),
        HirStmtKind::Expr(expr_id) => Ok(matches!(
            &stage.exprs.get(*expr_id).kind,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Barrier),
                ..
            }
        )),
        HirStmtKind::Block(inner) => match inner
            .iter()
            .copied()
            .find(|&id| !matches!(stage.stmts.get(id).kind, HirStmtKind::Empty))
        {
            Some(first) => is_barrier_stmt(stage, first, depth + 1),
            None => Ok(false),
        },
        HirStmtKind::Empty
        | HirStmtKind::LocalDecl { .. }
        | HirStmtKind::If { .. }
        | HirStmtKind::Switch { .. }
        | HirStmtKind::Loop { .. }
        | HirStmtKind::Break
        | HirStmtKind::Continue
        | HirStmtKind::Return(_)
        | HirStmtKind::Discard
        | HirStmtKind::ImageStore { .. }
        | HirStmtKind::EmitVertex { .. }
        | HirStmtKind::EndPrimitive { .. } => Ok(false),
    }
}

fn stmts_touch_shared_atomic(
    stage: &TypedStage,
    stmts: &[HirStmtId],
    touches_fn: &BTreeSet<HirFuncId>,
) -> Result<bool, HirWalkError> {
    struct SharedAtomicVisitor<'a> {
        touches_fn: &'a BTreeSet<HirFuncId>,
        found: bool,
        err: Option<HirWalkError>,
    }
    impl HirVisitor for SharedAtomicVisitor<'_> {
        fn visit_expr(&mut self, stage: &TypedStage, id: HirExprId) -> VisitControl {
            let HirExprKind::Call { target, args } = &stage.exprs.get(id).kind else {
                return VisitControl::Continue;
            };
            match target {
                CallTarget::Builtin(bf) if bf.is_memory_atomic() => {
                    if let Some(&arg) = args.first() {
                        match hir_walk::expr_root_symbol(stage, arg) {
                            Ok(Some(sym))
                                if matches!(
                                    stage.symbols.symbols.get(sym).kind,
                                    SymbolKind::WorkgroupShared
                                ) =>
                            {
                                self.found = true;
                                return VisitControl::Stop;
                            }
                            Ok(_) => {}
                            Err(err) => {
                                self.err = Some(err);
                                return VisitControl::Stop;
                            }
                        }
                    }
                }
                CallTarget::User(callee) if self.touches_fn.contains(callee) => {
                    self.found = true;
                    return VisitControl::Stop;
                }
                CallTarget::Builtin(_) | CallTarget::User(_) | CallTarget::TypeCtor(_) => {}
            }
            VisitControl::Continue
        }
    }
    let mut visitor = SharedAtomicVisitor {
        touches_fn,
        found: false,
        err: None,
    };
    let opts = VisitOpts {
        max_depth: Some(MAX_WALK_DEPTH),
        ..VisitOpts::default()
    };
    hir_walk::visit_stmts_with_opts(stage, stmts, opts, &mut visitor)?;
    if let Some(err) = visitor.err {
        return Err(err);
    }
    Ok(visitor.found)
}

struct ImageEvent {
    func: HirFuncId,
    seq: usize,
    loops: Vec<usize>,
}

#[derive(Default)]
struct ImageUsage {
    loads: Vec<ImageEvent>,
    stores: Vec<ImageEvent>,
    has_atomic: bool,
    passed_to_user_fn: bool,
}

struct ImageScanState<'a> {
    stage: &'a TypedStage,
    candidates: &'a BTreeSet<SymbolId>,
    usage: BTreeMap<SymbolId, ImageUsage>,
    image_barriers: BTreeMap<HirFuncId, Vec<usize>>,
    call_sites: BTreeMap<HirFuncId, Vec<(HirFuncId, Vec<usize>)>>,
    next_loop_id: usize,
    walk_error: Option<HirWalkError>,
    bad_image_handle: Option<Span>,
}

impl<'a> ImageScanState<'a> {
    fn record_walk_error(&mut self, err: HirWalkError) {
        if self.walk_error.is_none() {
            self.walk_error = Some(err);
        }
    }

    fn resolve_image_operand(&mut self, expr_id: HirExprId) -> Option<SymbolId> {
        let stage = self.stage;
        let sym = match hir_walk::expr_root_symbol(stage, expr_id) {
            Ok(sym) => sym,
            Err(err) => {
                self.record_walk_error(err);
                return None;
            }
        };
        if sym.is_none()
            && self.walk_error.is_none()
            && matches!(
                stage.types.get(stage.exprs.get(expr_id).ty),
                Type::Image { .. }
            )
            && self.bad_image_handle.is_none()
        {
            self.bad_image_handle = Some(stage.exprs.get(expr_id).span);
        }
        sym
    }

    fn scan_func(&mut self, func_id: HirFuncId, include_global_inits: bool) {
        let stage = self.stage;
        let mut seq = 0usize;
        let mut active_loops = Vec::new();
        if include_global_inits {
            for &(_, init_expr) in &stage.global_inits {
                self.scan_expr(func_id, init_expr, &mut seq, &mut active_loops, 0);
            }
        }
        let body = &stage.functions.get(func_id).body;
        self.scan_stmts(func_id, body, &mut seq, &mut active_loops, 0);
    }

    fn record_image_event(
        &mut self,
        func_id: HirFuncId,
        img_expr: HirExprId,
        seq: &mut usize,
        active_loops: &[usize],
        is_store: bool,
    ) {
        if let Some(sym) = self.resolve_image_operand(img_expr)
            && self.candidates.contains(&sym)
        {
            *seq += 1;
            let event = ImageEvent {
                func: func_id,
                seq: *seq,
                loops: active_loops.to_vec(),
            };
            let entry = self.usage.entry(sym).or_default();
            if is_store {
                entry.stores.push(event);
            } else {
                entry.loads.push(event);
            }
        }
    }

    fn scan_stmt_children(
        &mut self,
        func_id: HirFuncId,
        kind: &HirStmtKind,
        seq: &mut usize,
        active_loops: &mut Vec<usize>,
        next_depth: usize,
    ) {
        hir_walk::for_each_stmt_child_item(kind, &mut |child| match child {
            HirStmtChild::Expr(e) => {
                self.scan_expr(func_id, e, seq, active_loops, next_depth);
            }
            HirStmtChild::Stmt(s) => {
                self.scan_stmt(func_id, s, seq, active_loops, next_depth);
            }
        });
    }

    fn scan_stmts(
        &mut self,
        func_id: HirFuncId,
        stmts: &[HirStmtId],
        seq: &mut usize,
        active_loops: &mut Vec<usize>,
        depth: usize,
    ) {
        for &stmt_id in stmts {
            self.scan_stmt(func_id, stmt_id, seq, active_loops, depth);
        }
    }

    fn scan_stmt(
        &mut self,
        func_id: HirFuncId,
        stmt_id: HirStmtId,
        seq: &mut usize,
        active_loops: &mut Vec<usize>,
        depth: usize,
    ) {
        let stage = self.stage;
        if depth >= MAX_WALK_DEPTH {
            self.record_walk_error(HirWalkError::DepthExceeded {
                span: stage.stmts.get(stmt_id).span,
            });
            return;
        }
        let next = depth + 1;
        let kind = &stage.stmts.get(stmt_id).kind;
        match kind {
            HirStmtKind::Loop {
                init,
                cond,
                post_test,
                body,
                continuing,
            } => {
                self.scan_stmts(func_id, init, seq, active_loops, next);
                let loop_id = self.next_loop_id;
                self.next_loop_id += 1;
                active_loops.push(loop_id);
                if *post_test {
                    self.scan_stmts(func_id, body, seq, active_loops, next);
                    self.scan_stmts(func_id, continuing, seq, active_loops, next);
                    if let Some(e) = cond {
                        self.scan_expr(func_id, *e, seq, active_loops, next);
                    }
                } else {
                    if let Some(e) = cond {
                        self.scan_expr(func_id, *e, seq, active_loops, next);
                    }
                    self.scan_stmts(func_id, body, seq, active_loops, next);
                    self.scan_stmts(func_id, continuing, seq, active_loops, next);
                }
                active_loops.pop();
            }
            HirStmtKind::Barrier(mask) => {
                if mask.memory_texture {
                    *seq += 1;
                    self.image_barriers.entry(func_id).or_default().push(*seq);
                }
            }
            HirStmtKind::ImageStore { image, .. } => {
                // Arguments evaluate before the store commits.
                self.scan_stmt_children(func_id, kind, seq, active_loops, next);
                self.record_image_event(func_id, *image, seq, active_loops, true);
            }
            HirStmtKind::Empty
            | HirStmtKind::LocalDecl { .. }
            | HirStmtKind::Expr(_)
            | HirStmtKind::Block(_)
            | HirStmtKind::If { .. }
            | HirStmtKind::Switch { .. }
            | HirStmtKind::Break
            | HirStmtKind::Continue
            | HirStmtKind::Return(_)
            | HirStmtKind::Discard
            | HirStmtKind::EmitVertex { .. }
            | HirStmtKind::EndPrimitive { .. } => {
                self.scan_stmt_children(func_id, kind, seq, active_loops, next);
            }
        }
    }

    fn scan_expr(
        &mut self,
        func_id: HirFuncId,
        expr_id: HirExprId,
        seq: &mut usize,
        active_loops: &mut Vec<usize>,
        depth: usize,
    ) {
        let stage = self.stage;
        if depth >= MAX_WALK_DEPTH {
            self.record_walk_error(HirWalkError::DepthExceeded {
                span: stage.exprs.get(expr_id).span,
            });
            return;
        }
        let candidates = self.candidates;
        let next = depth + 1;
        let kind = &stage.exprs.get(expr_id).kind;
        match kind {
            HirExprKind::Assign { lhs, rhs, .. } => {
                self.scan_expr(func_id, *rhs, seq, active_loops, next);
                self.scan_expr(func_id, *lhs, seq, active_loops, next);
            }
            HirExprKind::Call { target, args } => match target {
                CallTarget::User(callee) => {
                    for &arg in args {
                        if let Some(sym) = self.resolve_image_operand(arg)
                            && candidates.contains(&sym)
                        {
                            self.usage.entry(sym).or_default().passed_to_user_fn = true;
                        }
                        self.scan_expr(func_id, arg, seq, active_loops, next);
                    }
                    self.call_sites
                        .entry(func_id)
                        .or_default()
                        .push((*callee, active_loops.clone()));
                }
                CallTarget::Builtin(_) | CallTarget::TypeCtor(_) => {
                    for &arg in args {
                        self.scan_expr(func_id, arg, seq, active_loops, next);
                    }
                    match target {
                        CallTarget::Builtin(BuiltinFn::ImageLoad) => {
                            if let Some(&first) = args.first() {
                                self.record_image_event(func_id, first, seq, active_loops, false);
                            }
                        }
                        CallTarget::Builtin(BuiltinFn::ImageStore) => {
                            if let Some(&first) = args.first() {
                                self.record_image_event(func_id, first, seq, active_loops, true);
                            }
                        }
                        CallTarget::Builtin(
                            BuiltinFn::MemoryBarrier | BuiltinFn::MemoryBarrierImage,
                        ) => {
                            *seq += 1;
                            self.image_barriers.entry(func_id).or_default().push(*seq);
                        }
                        CallTarget::User(_) | CallTarget::Builtin(_) | CallTarget::TypeCtor(_) => {}
                    }
                }
            },
            HirExprKind::Const(_)
            | HirExprKind::ZeroValue
            | HirExprKind::Symbol(_)
            | HirExprKind::Coerce { .. }
            | HirExprKind::Unary { .. }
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
            | HirExprKind::ImageQuery { .. } => {
                hir_walk::for_each_expr_child(kind, &mut |e| {
                    self.scan_expr(func_id, e, seq, active_loops, next);
                });
                if let HirExprKind::LoadImage { image, .. } = kind {
                    self.record_image_event(func_id, *image, seq, active_loops, false);
                } else if let HirExprKind::ImageAtomic { operands, .. } = kind
                    && let Some(sym) = self.resolve_image_operand(operands.image)
                    && candidates.contains(&sym)
                {
                    self.usage.entry(sym).or_default().has_atomic = true;
                }
            }
        }
    }
}

fn next_available_binding(
    stage: &TypedStage,
    reflection: &ProgramReflection,
    used: &UsedResources,
    set: u32,
    orig_sym: SymbolId,
) -> Option<u32> {
    let mut max_binding: Option<u32> = None;
    let mut bump = |b: u32| {
        max_binding = Some(max_binding.map_or(b, |cur| cur.max(b)));
    };
    for block in &reflection.uniform_blocks {
        if block.set == set {
            bump(block.binding);
        }
    }
    for sampler in &reflection.samplers {
        if sampler.set == set {
            bump(sampler.texture_binding);
            bump(sampler.sampler_binding);
            if let Some(shared) = sampler.shared_sampler_binding {
                bump(shared);
            }
        }
    }
    for tb in &reflection.texel_buffers {
        if tb.set == set {
            bump(tb.binding);
        }
    }
    for img in &reflection.images {
        if img.set == set {
            bump(img.binding);
        }
    }
    for buf in &reflection.storage_buffers {
        if buf.set == set {
            bump(buf.binding);
        }
    }
    for &(used_set, used_binding) in used.bindings.keys() {
        if used_set == set {
            bump(used_binding);
        }
    }
    for &global_id in &stage.globals {
        let sym = stage.symbols.symbols.get(global_id);
        let matches_set =
            sym.binding.set == Some(set) || (global_id == orig_sym && sym.binding.set.is_none());
        if matches_set && let Some(b) = sym.binding.binding {
            bump(b);
        }
    }
    match max_binding {
        Some(b) => b.checked_add(1),
        None => match stage.symbols.symbols.get(orig_sym).binding.binding {
            Some(b) => b.checked_add(1),
            None => Some(0),
        },
    }
}

fn snapshot_rw_images(
    stage: &mut TypedStage,
    reflection: &mut ProgramReflection,
    used: &mut UsedResources,
    env: &Environment,
    diags: &mut DiagnosticBag,
) -> Vec<String> {
    let Some(entry_id) = stage.entry else {
        return Vec::new();
    };

    let mut candidate_by_name: BTreeMap<String, SymbolId> = BTreeMap::new();
    let mut candidates = BTreeSet::new();
    for (id, sym) in stage.symbols.symbols.iter() {
        if matches!(sym.kind, SymbolKind::StorageImage)
            && !sym.memory.coherent
            && !sym.memory.volatile
            && matches!(stage.types.get(sym.ty), Type::Image { .. })
        {
            candidates.insert(id);
            candidate_by_name.insert(sym.name.clone(), id);
        }
    }
    if candidates.is_empty() {
        return Vec::new();
    }

    let reachable = match hir_walk::collect_reachable_functions_with_opts(stage, entry_id, true) {
        Ok(r) => r,
        Err(err) => {
            err.report_for_stage(stage, Some("compute lowering"), None, diags);
            return Vec::new();
        }
    };
    let mut scan = ImageScanState {
        stage,
        candidates: &candidates,
        usage: BTreeMap::new(),
        image_barriers: BTreeMap::new(),
        call_sites: BTreeMap::new(),
        next_loop_id: 0,
        walk_error: None,
        bad_image_handle: None,
    };
    for &func_id in &reachable {
        scan.scan_func(func_id, func_id == entry_id);
    }

    let scan_walk_error = scan.walk_error.take();
    let scan_bad_handle = scan.bad_image_handle;
    if scan_walk_error.is_some() || scan_bad_handle.is_some() {
        drop(scan);
        if let Some(err) = scan_walk_error {
            err.report_for_stage(stage, Some("compute lowering"), None, diags);
            return Vec::new();
        }
        if let Some(span) = scan_bad_handle {
            diags.stage_error(
                stage,
                DiagCode::UnsupportedFeature,
                (!span.is_synthetic()).then_some(span),
                "non-direct storage image handle expression is not supported in compute ordering analysis",
            );
        }
        return Vec::new();
    }

    let mut call_counts: BTreeMap<HirFuncId, usize> = BTreeMap::new();
    let mut repeated_funcs = BTreeSet::new();
    for sites in scan.call_sites.values() {
        for (callee, loops) in sites {
            *call_counts.entry(*callee).or_insert(0) += 1;
            if !loops.is_empty() {
                repeated_funcs.insert(*callee);
            }
        }
    }
    for (&callee, &count) in &call_counts {
        if count > 1 {
            repeated_funcs.insert(callee);
        }
    }
    for _ in 0..reachable.len() {
        let mut added = false;
        for (&caller, sites) in &scan.call_sites {
            if repeated_funcs.contains(&caller) {
                for &(callee, _) in sites {
                    if repeated_funcs.insert(callee) {
                        added = true;
                    }
                }
            }
        }
        if !added {
            break;
        }
    }

    // WARN(spec-reading): snapshots non-coherent/non-volatile RW images only when all loads strictly precede stores without barriers/loops/atomics, GLSL 4.60 §4.10
    let mut selected: Vec<(String, SymbolId)> = Vec::new();
    for (name, sym_id) in candidate_by_name {
        let Some(info) = scan.usage.get(&sym_id) else {
            continue;
        };
        if info.passed_to_user_fn
            || info.has_atomic
            || info.loads.is_empty()
            || info.stores.is_empty()
        {
            continue;
        }
        let func_id = info.loads[0].func;
        let same_func = info
            .loads
            .iter()
            .chain(&info.stores)
            .all(|ev| ev.func == func_id);
        if !same_func || repeated_funcs.contains(&func_id) {
            continue;
        }
        let shares_loop = info.loads.iter().any(|l| {
            info.stores
                .iter()
                .any(|s| l.loops.iter().any(|id| s.loops.contains(id)))
        });
        if shares_loop {
            continue;
        }
        let Some(min_load) = info.loads.iter().map(|e| e.seq).min() else {
            continue;
        };
        let Some(max_load) = info.loads.iter().map(|e| e.seq).max() else {
            continue;
        };
        let Some(min_store) = info.stores.iter().map(|e| e.seq).min() else {
            continue;
        };
        let Some(max_store) = info.stores.iter().map(|e| e.seq).max() else {
            continue;
        };
        if max_load >= min_store {
            continue;
        }
        let has_intervening_barrier = scan
            .image_barriers
            .get(&func_id)
            .is_some_and(|bs| bs.iter().any(|&b| b > min_load && b < max_store));
        if has_intervening_barrier {
            continue;
        }
        selected.push((name, sym_id));
    }

    drop(scan);
    if selected.is_empty() {
        return Vec::new();
    }

    let mut redirect_map: BTreeMap<SymbolId, SymbolId> = BTreeMap::new();
    let mut snapshot_names: Vec<String> = Vec::with_capacity(selected.len());

    for (orig_name, orig_sym) in selected {
        let orig_ty = stage.symbols.symbols.get(orig_sym).ty;
        // Candidates were filtered to Type::Image above.
        let &Type::Image {
            dim,
            arrayed,
            multisampled,
            kind,
            format: sym_format,
            ..
        } = stage.types.get(orig_ty)
        else {
            continue;
        };

        let existing_idx = reflection.images.iter().position(|i| i.name == orig_name);
        let (declared_format, bound_format, snap_set) = match existing_idx {
            Some(idx) => {
                let r = &reflection.images[idx];
                (r.declared_format, r.bound_format, r.set)
            }
            None => (
                sym_format,
                sym_format,
                stage
                    .symbols
                    .symbols
                    .get(orig_sym)
                    .binding
                    .set
                    .unwrap_or(env.images.dynamic_set),
            ),
        };

        let Some(snap_binding) =
            next_available_binding(stage, reflection, used, snap_set, orig_sym)
        else {
            let orig_span = stage.symbols.symbols.get(orig_sym).span;
            diags.stage_error(
                stage,
                DiagCode::InvalidLayoutQualifier,
                (!orig_span.is_synthetic()).then_some(orig_span),
                format!("binding number overflow when allocating snapshot image for `{orig_name}`"),
            );
            continue;
        };
        let snap_ty = stage.types.intern(Type::Image {
            dim,
            arrayed,
            multisampled,
            kind,
            format: bound_format,
            access: StorageAccess::READ_ONLY,
        });
        let write_only_ty = stage.types.intern(Type::Image {
            dim,
            arrayed,
            multisampled,
            kind,
            format: bound_format,
            access: StorageAccess::WRITE_ONLY,
        });

        let orig = stage.symbols.symbols.get_mut(orig_sym);
        orig.ty = write_only_ty;
        orig.memory.readonly = false;
        orig.memory.writeonly = true;
        if let Some(idx) = existing_idx {
            reflection.images[idx].access = StorageAccess::WRITE_ONLY;
        }

        let snap_name = unique_symbol_name(stage, &format!("sr_before_{orig_name}"));
        let mut snap_symbol = Symbol::new(
            snap_name.clone(),
            snap_ty,
            SymbolKind::StorageImage,
            Span::SYNTHETIC,
        );
        snap_symbol.binding = BindingSpec {
            set: Some(snap_set),
            binding: Some(snap_binding),
            ..BindingSpec::default()
        };
        snap_symbol.memory = MemoryQual {
            readonly: true,
            ..MemoryQual::default()
        };
        let snap_sym = HirBuilder::new(stage).global(snap_symbol);

        reflection.images.push(ImageReflection {
            name: snap_name.clone(),
            dim,
            arrayed,
            multisampled,
            kind,
            declared_format,
            bound_format,
            access: StorageAccess::READ_ONLY,
            set: snap_set,
            binding: snap_binding,
            snapshot_of: Some(orig_name.clone()),
            stages: StageMask::from_stage(StageKind::Compute),
        });
        used.sets.insert(snap_set);
        used.bindings
            .entry((snap_set, snap_binding))
            .or_default()
            .insert(StageKind::Compute);
        used.images.insert(snap_name);

        redirect_map.insert(orig_sym, snap_sym);
        snapshot_names.push(orig_name);
    }

    let orig_expr_count = stage.exprs.len() as u32;
    let mut redirect_err: Option<HirWalkError> = None;
    for raw in 0..orig_expr_count {
        let expr_id = HirExprId::from_raw(raw);
        enum LoadTarget {
            LoadImage(HirExprId),
            CallArg0(HirExprId),
        }
        let target = match &stage.exprs.get(expr_id).kind {
            HirExprKind::LoadImage { image, .. } => Some(LoadTarget::LoadImage(*image)),
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::ImageLoad),
                args,
            } => args.first().copied().map(LoadTarget::CallArg0),
            _ => None,
        };
        let Some(target) = target else {
            continue;
        };
        let old_img_expr = match target {
            LoadTarget::LoadImage(e) | LoadTarget::CallArg0(e) => e,
        };
        let orig_sym = match hir_walk::expr_root_symbol(stage, old_img_expr) {
            Ok(Some(sym)) => sym,
            Ok(None) => continue,
            Err(err) => {
                if redirect_err.is_none() {
                    redirect_err = Some(err);
                }
                continue;
            }
        };
        let Some(&snap_sym) = redirect_map.get(&orig_sym) else {
            continue;
        };
        let span = stage.exprs.get(old_img_expr).span;
        let new_img_expr = HirBuilder::new(stage).sym(snap_sym, span);
        // `target` matched LoadImage or Call(ImageLoad) immediately above.
        match &mut stage.exprs.get_mut(expr_id).kind {
            HirExprKind::LoadImage { image, .. } => *image = new_img_expr,
            HirExprKind::Call { args, .. } => {
                if let Some(first) = args.first_mut() {
                    *first = new_img_expr;
                }
            }
            _ => {}
        }
    }
    if let Some(err) = redirect_err {
        err.report_for_stage(stage, Some("compute lowering"), None, diags);
    }

    snapshot_names
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lower::hir_build::prepare_image_atomic;
    use crate::test_util::{
        add_fn, add_global, add_main, add_stmt_at, empty_stage, make_source_map,
    };
    use crate::types::{ImageDim, ImageFormat, SampledKind};

    fn compute_stage(local_size: Option<[u32; 3]>) -> TypedStage {
        let mut stage = empty_stage(StageKind::Compute);
        stage.compute_layout = local_size.map(|ls| ComputeLayout { local_size: ls });
        stage
    }

    fn rw_image_2d_ty(stage: &mut TypedStage) -> TypeId {
        stage.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Rgba16f,
            access: StorageAccess::READ_WRITE,
        })
    }

    fn load_image_stmt(
        stage: &mut TypedStage,
        img: SymbolId,
        coord: HirExprId,
        vec4_ty: TypeId,
        span: Span,
    ) -> (HirExprId, HirStmtId) {
        let mut b = HirBuilder::new(stage);
        let img_ref = b.sym(img, span);
        let load = b.expr(
            HirExprKind::LoadImage {
                image: img_ref,
                coord,
                array_index: None,
                sample: None,
                level: None,
                coord_capture: None,
            },
            vec4_ty,
            span,
        );
        let stmt = b.stmt(HirStmtKind::Expr(load), span);
        (load, stmt)
    }

    fn store_image_stmt(
        stage: &mut TypedStage,
        img: SymbolId,
        coord: HirExprId,
        value: HirExprId,
        span: Span,
    ) -> HirStmtId {
        let mut b = HirBuilder::new(stage);
        let img_ref = b.sym(img, span);
        b.stmt(
            HirStmtKind::ImageStore {
                image: img_ref,
                coord,
                array_index: None,
                value,
            },
            span,
        )
    }

    fn run_pass(
        stage: TypedStage,
        const_directives: &[ConstDirectiveEntry],
        env: &Environment,
        limits: &Limits,
    ) -> (TypedStage, ProgramReflection, UsedResources, DiagnosticBag) {
        let mut stages = BTreeMap::new();
        stages.insert(StageKind::Compute, stage);
        let mut program = TypedProgram {
            stages,
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        lower_compute(
            &mut program,
            &mut reflection,
            &mut used,
            const_directives,
            env,
            limits,
            &mut diags,
        );
        let out_stage = program.stages.remove(&StageKind::Compute).unwrap();
        (out_stage, reflection, used, diags)
    }

    #[test]
    fn lowers_work_group_size_builtin_to_const_uvec3() {
        let mut stage = compute_stage(Some([8, 4, 1]));
        let uvec3_ty = stage.types.vec(ScalarTy::U32, VecSize::Three);
        let wg_size_sym = add_global(
            &mut stage,
            "gl_WorkGroupSize",
            uvec3_ty,
            SymbolKind::Builtin(BuiltinVar::WorkGroupSize),
        );
        let (read_expr, stmt) = {
            let mut b = HirBuilder::new(&mut stage);
            let read_expr = b.sym(wg_size_sym, Span::SYNTHETIC);
            let stmt = b.stmt(HirStmtKind::Expr(read_expr), Span::SYNTHETIC);
            (read_expr, stmt)
        };
        add_main(&mut stage, vec![stmt], true);

        let (out, refl, _, diags) =
            run_pass(stage, &[], &Environment::default(), &Limits::default());
        assert!(!diags.has_errors());
        assert_eq!(refl.compute.as_ref().unwrap().local_size, [8, 4, 1]);
        assert_eq!(
            out.compute_layout,
            Some(ComputeLayout {
                local_size: [8, 4, 1]
            })
        );
        assert_eq!(
            out.exprs.get(read_expr).kind,
            HirExprKind::Const(ConstValue::Composite {
                ty: uvec3_ty,
                elements: vec![ConstValue::U32(8), ConstValue::U32(4), ConstValue::U32(1)],
            })
        );
        assert!(
            out.symbols
                .symbols
                .iter()
                .all(|(_, s)| !matches!(s.kind, SymbolKind::Builtin(BuiltinVar::WorkGroupSize)))
        );
    }

    #[test]
    fn zero_local_size_reports_error_and_clamps() {
        let stage = compute_stage(Some([0, 4, 0]));
        let (out, refl, _, diags) =
            run_pass(stage, &[], &Environment::default(), &Limits::default());
        assert!(diags.has_errors());
        assert_eq!(diags.as_slice()[0].code, DiagCode::InvalidLayoutQualifier);
        assert_eq!(refl.compute.as_ref().unwrap().local_size, [1, 4, 1]);
        assert_eq!(
            out.compute_layout,
            Some(ComputeLayout {
                local_size: [1, 4, 1]
            })
        );
    }

    #[test]
    fn folds_oversized_workgroups_and_rewrites_builtins() {
        let mut stage = compute_stage(Some([16, 1, 1]));
        let uvec3_ty = stage.types.vec(ScalarTy::U32, VecSize::Three);
        let ivec3_ty = stage.types.vec(ScalarTy::I32, VecSize::Three);
        let wg_id = add_global(
            &mut stage,
            "gl_WorkGroupID",
            uvec3_ty,
            SymbolKind::Builtin(BuiltinVar::WorkGroupId),
        );
        let global_inv = add_global(
            &mut stage,
            "gl_GlobalInvocationID",
            uvec3_ty,
            SymbolKind::Builtin(BuiltinVar::GlobalInvocationId),
        );
        let num_wg = add_global(
            &mut stage,
            "gl_NumWorkGroups",
            uvec3_ty,
            SymbolKind::Builtin(BuiltinVar::NumWorkGroups),
        );
        let (e_wg, e_gid, e_num, s1, s2, s3) = {
            let mut b = HirBuilder::new(&mut stage);
            let e_wg = b.sym(wg_id, Span::SYNTHETIC);
            let e_gid = b.sym(global_inv, Span::SYNTHETIC);
            let e_num = b.sym(num_wg, Span::SYNTHETIC);
            let s1 = b.stmt(HirStmtKind::Expr(e_wg), Span::SYNTHETIC);
            let s2 = b.stmt(HirStmtKind::Expr(e_gid), Span::SYNTHETIC);
            let s3 = b.stmt(HirStmtKind::Expr(e_num), Span::SYNTHETIC);
            (e_wg, e_gid, e_num, s1, s2, s3)
        };
        let entry = add_main(&mut stage, vec![s1, s2, s3], true);

        let directives = vec![ConstDirectiveEntry {
            stage: StageKind::Compute,
            name: "workGroups".to_owned(),
            value: ConstValue::Composite {
                ty: ivec3_ty,
                elements: vec![
                    ConstValue::I32(131_072),
                    ConstValue::I32(1),
                    ConstValue::I32(1),
                ],
            },
            file: "deferred.csh".to_owned(),
            line: 3,
            column: 1,
        }];
        let mut env = Environment::default();
        env.compute.fold_oversized_workgroups = true;
        env.compute.work_groups_const = Some("workGroups".to_owned());

        let (out, refl, _, diags) = run_pass(stage, &directives, &env, &Limits::default());
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        let comp = refl.compute.as_ref().unwrap();
        assert_eq!(comp.requested_work_groups, Some([131_072, 1, 1]));
        assert_eq!(comp.dispatch_work_groups, Some([32_768, 4, 1]));
        assert!(comp.folded);

        let HirExprKind::Symbol(folded_sym) = &out.exprs.get(e_wg).kind else {
            panic!("expected WorkGroupId to rewrite to folded private symbol");
        };
        assert_eq!(
            out.symbols.symbols.get(*folded_sym).kind,
            SymbolKind::GlobalPrivate
        );
        assert!(matches!(
            out.exprs.get(e_gid).kind,
            HirExprKind::Binary {
                op: BinaryOp::Add,
                ..
            }
        ));
        assert_eq!(
            out.exprs.get(e_num).kind,
            HirExprKind::Const(ConstValue::Composite {
                ty: uvec3_ty,
                elements: vec![
                    ConstValue::U32(131_072),
                    ConstValue::U32(1),
                    ConstValue::U32(1),
                ],
            })
        );
        let body = &out.functions.get(entry).body;
        assert_eq!(body.len(), 5);
        assert!(matches!(
            out.stmts.get(body[0]).kind,
            HirStmtKind::LocalDecl { .. }
        ));
        assert!(matches!(out.stmts.get(body[1]).kind, HirStmtKind::Expr(_)));
    }

    #[test]
    fn unfactorable_and_overflowing_workgroups_emit_limit_error() {
        for groups in [[65_537, 1, 1], [100_000, 100_000, 1]] {
            let mut stage = compute_stage(Some([1, 1, 1]));
            let ivec3_ty = stage.types.vec(ScalarTy::I32, VecSize::Three);
            add_main(&mut stage, Vec::new(), true);
            let directives = vec![ConstDirectiveEntry {
                stage: StageKind::Compute,
                name: "workGroups".to_owned(),
                value: ConstValue::Composite {
                    ty: ivec3_ty,
                    elements: groups.into_iter().map(ConstValue::I32).collect(),
                },
                file: "a.csh".to_owned(),
                line: 2,
                column: 1,
            }];
            let mut env = Environment::default();
            env.compute.fold_oversized_workgroups = true;
            env.compute.work_groups_const = Some("workGroups".to_owned());
            let (_, refl, _, diags) = run_pass(stage, &directives, &env, &Limits::default());
            assert!(diags.has_errors());
            assert_eq!(diags.as_slice()[0].code, DiagCode::WorkgroupLimitExceeded);
            assert!(!refl.compute.as_ref().unwrap().folded);
        }
    }

    #[test]
    fn work_groups_render_extracts_vec2_vec3_and_rejects_invalid() {
        let mut env = Environment::default();
        env.compute.work_groups_render_const = Some("workGroupsRender".to_owned());

        let mut stage = compute_stage(Some([8, 8, 1]));
        let vec3_ty = stage.types.vec(ScalarTy::F32, VecSize::Three);
        let directives = vec![ConstDirectiveEntry {
            stage: StageKind::Compute,
            name: "workGroupsRender".to_owned(),
            value: ConstValue::Composite {
                ty: vec3_ty,
                elements: vec![
                    ConstValue::F32(0.5),
                    ConstValue::F32(0.25),
                    ConstValue::F32(1.0),
                ],
            },
            file: "c.csh".to_owned(),
            line: 1,
            column: 1,
        }];
        let (_, refl, _, diags) = run_pass(stage, &directives, &env, &Limits::default());
        assert!(!diags.has_errors());
        assert_eq!(
            refl.compute.as_ref().unwrap().work_groups_render,
            [0.5, 0.25]
        );

        let stage_bad = compute_stage(Some([8, 8, 1]));
        let bad_directives = vec![ConstDirectiveEntry {
            stage: StageKind::Compute,
            name: "workGroupsRender".to_owned(),
            value: ConstValue::F32(0.5),
            file: "c.csh".to_owned(),
            line: 1,
            column: 1,
        }];
        let (_, _, _, diags) = run_pass(stage_bad, &bad_directives, &env, &Limits::default());
        assert!(diags.has_errors());
        assert_eq!(diags.as_slice()[0].code, DiagCode::InvalidLayoutQualifier);
    }

    #[test]
    fn inserts_barrier_after_shared_atomic_without_duplicating_or_breaking_early_return() {
        let mut stage = compute_stage(Some([8, 1, 1]));
        let i32_ty = stage.types.scalar(ScalarTy::I32);
        let void_ty = stage.types.intern(Type::Void);
        let shared_total = add_global(&mut stage, "total", i32_ty, SymbolKind::WorkgroupShared);

        let helper_stmt = {
            let mut b = HirBuilder::new(&mut stage);
            let target = b.sym(shared_total, Span::SYNTHETIC);
            let one = b.const_i32(1, Span::SYNTHETIC);
            let call = b.builtin_call(
                BuiltinFn::AtomicAdd,
                vec![target, one],
                i32_ty,
                Span::SYNTHETIC,
            );
            b.stmt(HirStmtKind::Expr(call), Span::SYNTHETIC)
        };
        let helper_fn = add_fn(
            &mut stage,
            "add_one",
            Vec::new(),
            void_ty,
            vec![helper_stmt],
            true,
        );

        let (if_stmt, read_stmt, call_stmt, existing_barrier, read_after) = {
            let mut b = HirBuilder::new(&mut stage);
            let cond = b.const_bool(true, Span::SYNTHETIC);
            let then_target = b.sym(shared_total, Span::SYNTHETIC);
            let then_one = b.const_i32(1, Span::SYNTHETIC);
            let then_atomic = b.builtin_call(
                BuiltinFn::AtomicMax,
                vec![then_target, then_one],
                i32_ty,
                Span::SYNTHETIC,
            );
            let then_stmt = b.stmt(HirStmtKind::Expr(then_atomic), Span::SYNTHETIC);
            let if_stmt = b.stmt(
                HirStmtKind::If {
                    cond,
                    then_body: vec![then_stmt],
                    else_body: Vec::new(),
                },
                Span::SYNTHETIC,
            );
            let read_expr = b.sym(shared_total, Span::SYNTHETIC);
            let read_stmt = b.stmt(HirStmtKind::Expr(read_expr), Span::SYNTHETIC);
            let call_helper = b.call(
                CallTarget::User(helper_fn),
                Vec::new(),
                void_ty,
                Span::SYNTHETIC,
            );
            let call_stmt = b.stmt(HirStmtKind::Expr(call_helper), Span::SYNTHETIC);
            let existing_barrier = b.stmt(
                HirStmtKind::Barrier(BarrierMask {
                    execution_workgroup: true,
                    memory_workgroup: true,
                    ..BarrierMask::default()
                }),
                Span::SYNTHETIC,
            );
            let read_after = b.stmt(HirStmtKind::Expr(read_expr), Span::SYNTHETIC);
            (if_stmt, read_stmt, call_stmt, existing_barrier, read_after)
        };
        let entry = add_main(
            &mut stage,
            vec![if_stmt, read_stmt, call_stmt, existing_barrier, read_after],
            true,
        );

        let mut env = Environment::default();
        env.compute.insert_atomic_barriers = true;

        let mut early_return_stage = stage.clone();
        let ret_stmt = HirBuilder::new(&mut early_return_stage).return_stmt(None, Span::SYNTHETIC);
        early_return_stage
            .functions
            .get_mut(entry)
            .body
            .insert(0, ret_stmt);

        let (out, _, _, _) = run_pass(stage, &[], &env, &Limits::default());
        let body = &out.functions.get(entry).body;
        assert_eq!(body.len(), 6);
        assert_eq!(body[0], if_stmt);
        assert!(matches!(
            out.stmts.get(body[1]).kind,
            HirStmtKind::Barrier(BarrierMask {
                execution_workgroup: true,
                memory_workgroup: true,
                ..
            })
        ));
        assert_eq!(body[2], read_stmt);
        assert_eq!(body[3], call_stmt);
        assert_eq!(body[4], existing_barrier);
        assert_eq!(body[5], read_after);

        let (out_ret, _, _, _) = run_pass(early_return_stage, &[], &env, &Limits::default());
        assert_eq!(out_ret.functions.get(entry).body.len(), 6);
    }

    #[test]
    fn snapshots_non_coherent_load_before_store_images_only() {
        let mut stage = compute_stage(Some([8, 8, 1]));
        let img_ty = rw_image_2d_ty(&mut stage);
        let ivec2_ty = stage.types.vec(ScalarTy::I32, VecSize::Two);
        let vec4_ty = stage.types.vec(ScalarTy::F32, VecSize::Four);

        let lights = add_global(&mut stage, "lights", img_ty, SymbolKind::StorageImage);
        stage.symbols.symbols.get_mut(lights).binding = BindingSpec {
            set: Some(0),
            binding: Some(3),
            ..BindingSpec::default()
        };
        let gi = add_global(&mut stage, "gi", img_ty, SymbolKind::StorageImage);
        stage.symbols.symbols.get_mut(gi).binding = BindingSpec {
            set: Some(0),
            binding: Some(4),
            ..BindingSpec::default()
        };
        let coh = add_global(&mut stage, "coh", img_ty, SymbolKind::StorageImage);
        stage.symbols.symbols.get_mut(coh).memory.coherent = true;
        stage.symbols.symbols.get_mut(coh).binding = BindingSpec {
            set: Some(0),
            binding: Some(5),
            ..BindingSpec::default()
        };

        let coord = HirBuilder::new(&mut stage).zero_value(ivec2_ty, Span::SYNTHETIC);
        let val = HirBuilder::new(&mut stage).zero_value(vec4_ty, Span::SYNTHETIC);

        let (lights_load, s_lights_load) =
            load_image_stmt(&mut stage, lights, coord, vec4_ty, Span::SYNTHETIC);
        let s_lights_store = store_image_stmt(&mut stage, lights, coord, val, Span::SYNTHETIC);
        let (_, s_gi_load1) = load_image_stmt(&mut stage, gi, coord, vec4_ty, Span::SYNTHETIC);
        let s_gi_store = store_image_stmt(&mut stage, gi, coord, val, Span::SYNTHETIC);
        let (_, s_gi_load2) = load_image_stmt(&mut stage, gi, coord, vec4_ty, Span::SYNTHETIC);
        let (_, s_coh_load) = load_image_stmt(&mut stage, coh, coord, vec4_ty, Span::SYNTHETIC);
        let s_coh_store = store_image_stmt(&mut stage, coh, coord, val, Span::SYNTHETIC);

        add_main(
            &mut stage,
            vec![
                s_lights_load,
                s_lights_store,
                s_gi_load1,
                s_gi_store,
                s_gi_load2,
                s_coh_load,
                s_coh_store,
            ],
            true,
        );

        let mut env = Environment::default();
        env.compute.snapshot_non_coherent_rw_images = true;

        let (out, refl, used, diags) = run_pass(stage, &[], &env, &Limits::default());
        assert!(!diags.has_errors());
        assert_eq!(
            refl.compute.as_ref().unwrap().snapshot_images,
            vec!["lights"]
        );
        assert_eq!(refl.images.len(), 1);
        let snap = &refl.images[0];
        assert_eq!(snap.snapshot_of.as_deref(), Some("lights"));
        assert_eq!(snap.access, StorageAccess::READ_ONLY);
        assert_eq!(snap.set, 0);
        assert_eq!(snap.binding, 6);
        assert!(used.bindings.contains_key(&(0, 6)));

        let HirExprKind::LoadImage {
            image: redirected, ..
        } = &out.exprs.get(lights_load).kind
        else {
            panic!("expected LoadImage");
        };
        let HirExprKind::Symbol(snap_sym) = &out.exprs.get(*redirected).kind else {
            panic!("expected snapshot symbol");
        };
        assert_ne!(*snap_sym, lights);
        assert_eq!(out.symbols.symbols.get(*snap_sym).name, snap.name);

        let HirStmtKind::ImageStore { image: stored, .. } = &out.stmts.get(s_lights_store).kind
        else {
            panic!("expected ImageStore");
        };
        assert_eq!(out.exprs.get(*stored).kind, HirExprKind::Symbol(lights));
        assert!(matches!(
            out.types.get(out.symbols.symbols.get(lights).ty),
            Type::Image {
                access: StorageAccess::WRITE_ONLY,
                ..
            }
        ));
    }

    #[test]
    fn repeated_loop_or_intervening_image_barrier_prevents_snapshot() {
        let mut stage = compute_stage(Some([8, 8, 1]));
        let img_ty = rw_image_2d_ty(&mut stage);
        let ivec2_ty = stage.types.vec(ScalarTy::I32, VecSize::Two);
        let vec4_ty = stage.types.vec(ScalarTy::F32, VecSize::Four);
        let coord = HirBuilder::new(&mut stage).zero_value(ivec2_ty, Span::SYNTHETIC);
        let val = HirBuilder::new(&mut stage).zero_value(vec4_ty, Span::SYNTHETIC);

        let looped = add_global(&mut stage, "looped", img_ty, SymbolKind::StorageImage);
        let (_, s_l_load) = load_image_stmt(&mut stage, looped, coord, vec4_ty, Span::SYNTHETIC);
        let s_l_store = store_image_stmt(&mut stage, looped, coord, val, Span::SYNTHETIC);
        let loop_stmt = HirBuilder::new(&mut stage).stmt(
            HirStmtKind::Loop {
                init: Vec::new(),
                cond: None,
                post_test: false,
                body: vec![s_l_load, s_l_store],
                continuing: Vec::new(),
            },
            Span::SYNTHETIC,
        );

        let barriered = add_global(&mut stage, "barriered", img_ty, SymbolKind::StorageImage);
        let (_, s_b_load) = load_image_stmt(&mut stage, barriered, coord, vec4_ty, Span::SYNTHETIC);
        let s_img_barrier = HirBuilder::new(&mut stage).stmt(
            HirStmtKind::Barrier(BarrierMask {
                memory_texture: true,
                ..BarrierMask::default()
            }),
            Span::SYNTHETIC,
        );
        let s_b_store = store_image_stmt(&mut stage, barriered, coord, val, Span::SYNTHETIC);

        add_main(
            &mut stage,
            vec![loop_stmt, s_b_load, s_img_barrier, s_b_store],
            true,
        );

        let mut env = Environment::default();
        env.compute.snapshot_non_coherent_rw_images = true;
        let (_, refl, _, diags) = run_pass(stage, &[], &env, &Limits::default());
        assert!(!diags.has_errors());
        assert!(refl.compute.as_ref().unwrap().snapshot_images.is_empty());
    }

    #[test]
    fn helper_called_once_snapshots_but_called_twice_or_atomic_does_not() {
        let mut stage = compute_stage(Some([8, 8, 1]));
        let img_ty = rw_image_2d_ty(&mut stage);
        let ivec2_ty = stage.types.vec(ScalarTy::I32, VecSize::Two);
        let vec4_ty = stage.types.vec(ScalarTy::F32, VecSize::Four);
        let u32_ty = stage.types.scalar(ScalarTy::U32);
        let void_ty = stage.types.intern(Type::Void);
        let coord = HirBuilder::new(&mut stage).zero_value(ivec2_ty, Span::SYNTHETIC);
        let val = HirBuilder::new(&mut stage).zero_value(vec4_ty, Span::SYNTHETIC);

        let once_img = add_global(&mut stage, "once_img", img_ty, SymbolKind::StorageImage);
        let (_, s_l1) = load_image_stmt(&mut stage, once_img, coord, vec4_ty, Span::SYNTHETIC);
        let s_s1 = store_image_stmt(&mut stage, once_img, coord, val, Span::SYNTHETIC);
        let helper_once = add_fn(
            &mut stage,
            "step_once",
            Vec::new(),
            void_ty,
            vec![s_l1, s_s1],
            true,
        );

        let twice_img = add_global(&mut stage, "twice_img", img_ty, SymbolKind::StorageImage);
        let (_, s_l2) = load_image_stmt(&mut stage, twice_img, coord, vec4_ty, Span::SYNTHETIC);
        let s_s2 = store_image_stmt(&mut stage, twice_img, coord, val, Span::SYNTHETIC);
        let helper_twice = add_fn(
            &mut stage,
            "step_twice",
            Vec::new(),
            void_ty,
            vec![s_l2, s_s2],
            true,
        );

        let atomic_img_ty = stage.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Uint,
            format: ImageFormat::R32ui,
            access: StorageAccess::READ_WRITE,
        });
        let uvec4_ty = stage.types.vec(ScalarTy::U32, VecSize::Four);
        let atomic_img = add_global(
            &mut stage,
            "atomic_img",
            atomic_img_ty,
            SymbolKind::StorageImage,
        );
        let (_, s_l3) = load_image_stmt(&mut stage, atomic_img, coord, uvec4_ty, Span::SYNTHETIC);
        let store_value = HirBuilder::new(&mut stage).zero_value(uvec4_ty, Span::SYNTHETIC);
        let s_s3 = store_image_stmt(&mut stage, atomic_img, coord, store_value, Span::SYNTHETIC);

        let (s_a3, s_c_once, s_c_twice_1, s_c_twice_2) = {
            let mut b = HirBuilder::new(&mut stage);
            let image = b.sym(atomic_img, Span::SYNTHETIC);
            let one_u = b.const_u32(1, Span::SYNTHETIC);
            let atomic = prepare_image_atomic(
                b.stage,
                BuiltinFn::ImageAtomicAdd,
                &[image, coord, one_u],
                Span::SYNTHETIC,
            )
            .unwrap();
            let atomic_expr = b.expr(atomic, u32_ty, Span::SYNTHETIC);
            let s_a3 = b.stmt(HirStmtKind::Expr(atomic_expr), Span::SYNTHETIC);
            let c_once = b.call(
                CallTarget::User(helper_once),
                Vec::new(),
                void_ty,
                Span::SYNTHETIC,
            );
            let s_c_once = b.stmt(HirStmtKind::Expr(c_once), Span::SYNTHETIC);
            let c_twice_1 = b.call(
                CallTarget::User(helper_twice),
                Vec::new(),
                void_ty,
                Span::SYNTHETIC,
            );
            let s_c_twice_1 = b.stmt(HirStmtKind::Expr(c_twice_1), Span::SYNTHETIC);
            let c_twice_2 = b.call(
                CallTarget::User(helper_twice),
                Vec::new(),
                void_ty,
                Span::SYNTHETIC,
            );
            let s_c_twice_2 = b.stmt(HirStmtKind::Expr(c_twice_2), Span::SYNTHETIC);
            (s_a3, s_c_once, s_c_twice_1, s_c_twice_2)
        };

        add_main(
            &mut stage,
            vec![s_c_once, s_c_twice_1, s_c_twice_2, s_l3, s_s3, s_a3],
            true,
        );

        let mut env = Environment::default();
        env.compute.snapshot_non_coherent_rw_images = true;
        let (_, refl, _, diags) = run_pass(stage, &[], &env, &Limits::default());
        assert!(!diags.has_errors());
        assert_eq!(
            refl.compute.as_ref().unwrap().snapshot_images,
            vec!["once_img"]
        );
    }

    #[test]
    fn factor_work_groups_preserves_total_and_bijection() {
        let ([a, b, c], xy) = factor_work_groups([100_000, 2, 3], 65_535).unwrap();
        assert_eq!([a, b, c], [60_000, 10, 1]);
        assert_eq!(xy, 200_000);
        assert_eq!(a * b * c, 600_000);
        for (gx, gy, gz) in [(0, 0, 0), (59_999, 0, 0), (40_000, 1, 0), (59_999, 9, 0)] {
            let group = gx + a * (gy + b * gz);
            let ux = group % 100_000;
            let uy = (group / 100_000) % 2;
            let uz = group / xy;
            assert_eq!(ux + 100_000 * (uy + 2 * uz), group);
        }
    }

    #[test]
    fn depth_overflow_in_atomic_barriers_and_image_scan_reports_one_error() {
        let mut stage = compute_stage(Some([8, 8, 1]));
        stage.source_map = make_source_map("deep.csh", &[(0, 100, 7, 4)]);
        let span = Span::new(0, 1);
        let i32_ty = stage.types.scalar(ScalarTy::I32);
        let _shared = add_global(&mut stage, "total", i32_ty, SymbolKind::WorkgroupShared);
        let img_ty = rw_image_2d_ty(&mut stage);
        let _img = add_global(&mut stage, "lights", img_ty, SymbolKind::StorageImage);
        let mut deep = add_stmt_at(&mut stage, HirStmtKind::Empty, span);
        for _ in 0..=MAX_WALK_DEPTH {
            deep = add_stmt_at(&mut stage, HirStmtKind::Block(vec![deep]), span);
        }
        add_main(&mut stage, vec![deep], true);

        for (insert_barriers, snapshot_images) in [(true, false), (false, true), (true, true)] {
            let mut env = Environment::default();
            env.compute.insert_atomic_barriers = insert_barriers;
            env.compute.snapshot_non_coherent_rw_images = snapshot_images;
            let (_, refl, _, diags) = run_pass(stage.clone(), &[], &env, &Limits::default());
            assert!(diags.has_errors());
            assert_eq!(diags.as_slice().len(), 1);
            let d = &diags.as_slice()[0];
            assert_eq!(d.code, DiagCode::ParseDepthExceeded);
            assert_eq!(d.file, "deep.csh");
            assert_eq!(d.line, 7);
            assert_eq!(d.column, 4);
            assert_eq!(d.message, "nesting depth exceeded during compute lowering");
            assert!(refl.compute.as_ref().unwrap().snapshot_images.is_empty());
        }
    }

    #[test]
    fn non_direct_storage_image_handle_emits_error_during_snapshot_scan() {
        let mut stage = compute_stage(Some([8, 8, 1]));
        stage.source_map = make_source_map("deep.csh", &[(0, 100, 7, 4)]);
        let span = Span::new(0, 1);
        let img_ty = rw_image_2d_ty(&mut stage);
        let ivec2_ty = stage.types.vec(ScalarTy::I32, VecSize::Two);
        let vec4_ty = stage.types.vec(ScalarTy::F32, VecSize::Four);

        let a = add_global(&mut stage, "a", img_ty, SymbolKind::StorageImage);
        let b_sym = add_global(&mut stage, "b", img_ty, SymbolKind::StorageImage);
        let s_load = {
            let mut b = HirBuilder::new(&mut stage);
            let cond = b.const_bool(true, span);
            let ref_a = b.sym(a, span);
            let ref_b = b.sym(b_sym, span);
            let ternary = b.expr(
                HirExprKind::Ternary {
                    cond,
                    then_expr: ref_a,
                    else_expr: ref_b,
                },
                img_ty,
                span,
            );
            let coord = b.zero_value(ivec2_ty, span);
            let load = b.expr(
                HirExprKind::LoadImage {
                    image: ternary,
                    coord,
                    array_index: None,
                    sample: None,
                    level: None,
                    coord_capture: None,
                },
                vec4_ty,
                span,
            );
            b.stmt(HirStmtKind::Expr(load), span)
        };
        add_main(&mut stage, vec![s_load], true);

        let mut env = Environment::default();
        env.compute.snapshot_non_coherent_rw_images = true;
        let (_, refl, _, diags) = run_pass(stage, &[], &env, &Limits::default());
        assert!(diags.has_errors());
        let d = &diags.as_slice()[0];
        assert_eq!(d.code, DiagCode::UnsupportedFeature);
        assert_eq!(d.file, "deep.csh");
        assert_eq!(d.line, 7);
        assert!(refl.compute.as_ref().unwrap().snapshot_images.is_empty());
    }

    #[test]
    fn snapshot_binding_overflow_emits_error_instead_of_colliding() {
        let mut stage = compute_stage(Some([8, 8, 1]));
        stage.source_map = make_source_map("deep.csh", &[(0, 100, 7, 4)]);
        let span = Span::new(0, 1);
        let img_ty = rw_image_2d_ty(&mut stage);
        let ivec2_ty = stage.types.vec(ScalarTy::I32, VecSize::Two);
        let vec4_ty = stage.types.vec(ScalarTy::F32, VecSize::Four);
        let lights = add_global(&mut stage, "lights", img_ty, SymbolKind::StorageImage);
        let sym = stage.symbols.symbols.get_mut(lights);
        sym.span = span;
        sym.binding = BindingSpec {
            set: Some(0),
            binding: Some(u32::MAX),
            ..BindingSpec::default()
        };

        let coord = HirBuilder::new(&mut stage).zero_value(ivec2_ty, span);
        let val = HirBuilder::new(&mut stage).zero_value(vec4_ty, span);
        let (_, s_load) = load_image_stmt(&mut stage, lights, coord, vec4_ty, span);
        let s_store = store_image_stmt(&mut stage, lights, coord, val, span);
        add_main(&mut stage, vec![s_load, s_store], true);

        let mut env = Environment::default();
        env.compute.snapshot_non_coherent_rw_images = true;
        let (_, refl, _, diags) = run_pass(stage, &[], &env, &Limits::default());
        assert!(diags.has_errors());
        let d = &diags.as_slice()[0];
        assert_eq!(d.code, DiagCode::InvalidLayoutQualifier);
        assert_eq!(d.file, "deep.csh");
        assert_eq!(d.line, 7);
        assert!(refl.images.is_empty());
        assert!(refl.compute.as_ref().unwrap().snapshot_images.is_empty());
    }

    #[test]
    fn skips_lowering_when_stage_already_has_errors() {
        let mut stage = compute_stage(Some([0, 0, 0]));
        stage.diagnostics.push(Diagnostic::new(
            Severity::Error,
            DiagCode::TypeMismatch,
            Some(StageKind::Compute),
            None,
            None,
            "prior type error",
        ));
        let (out, refl, _, diags) =
            run_pass(stage, &[], &Environment::default(), &Limits::default());
        assert!(diags.is_empty());
        assert!(refl.compute.is_none());
        assert_eq!(
            out.compute_layout,
            Some(ComputeLayout {
                local_size: [0, 0, 0]
            })
        );
    }
}
