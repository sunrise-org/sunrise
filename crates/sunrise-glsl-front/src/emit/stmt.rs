use std::collections::BTreeSet;

use crate::ast::{BinaryOp, ParamDir};
use crate::diag::{DiagCode, Diagnostic, DiagnosticBag, Severity};
use crate::emit::expr::FuncEmitter;
use crate::emit::types::{ModuleContext, emit_scalar, emit_vec_size, is_constructible_type};
use crate::hir::{
    BarrierMask, CallTarget, HirExprId, HirExprKind, HirFuncId, HirFunction, HirStmtId,
    HirStmtKind, ImageAtomicOp, ImageAtomicOperands, SwitchCaseValue, TypedStage,
};
use crate::limits::Limits;
use crate::lower::hir_build::{
    SubgroupLaneMask, SubgroupLaneMaskBuilder, build_subgroup_lane_mask,
};
use crate::span::Span;
use crate::sym::{BuiltinFn, BuiltinVar, SymbolId, SymbolKind};
use crate::types::{ImageDim, ImageFormat, SampledKind, ScalarTy, Type, TypeId, VecSize};

const MAX_TYPE_DEPTH: usize = 64;

fn emit_stmts_into(emitter: &mut FuncEmitter<'_>, stmts: &[HirStmtId], block: &mut naga::Block) {
    for &stmt_id in stmts {
        if block_exits(block) {
            break;
        }
        emit_stmt(emitter, stmt_id, block);
    }
    emitter.flush_emit(block);
}

fn emit_block(emitter: &mut FuncEmitter<'_>, stmts: &[HirStmtId]) -> naga::Block {
    let mut block = naga::Block::new();
    emit_stmts_into(emitter, stmts, &mut block);
    block
}

fn emit_discarded_expr(emitter: &mut FuncEmitter<'_>, expr_id: HirExprId, block: &mut naga::Block) {
    let expr = emitter.stage.exprs.get(expr_id).clone();
    match expr.kind {
        HirExprKind::ImageAtomic {
            op,
            operands,
            value,
        } => {
            let _ = emit_image_atomic(
                emitter, op, operands, value, expr.ty, expr.span, false, block,
            );
        }
        HirExprKind::Call {
            target: ref target @ (CallTarget::User(_) | CallTarget::Builtin(_)),
            ref args,
        } => {
            let _ = emit_call_inner(emitter, target, args, expr.ty, expr.span, false, block);
        }
        _ => {
            let _ = emitter.emit_rvalue(expr_id, block);
        }
    }
}

fn emit_stmt(emitter: &mut FuncEmitter<'_>, stmt_id: HirStmtId, block: &mut naga::Block) {
    if block_exits(block) {
        return;
    }
    let stmt = emitter.stage.stmts.get(stmt_id).clone();
    let naga_span = ModuleContext::naga_span(stmt.span);

    match stmt.kind {
        HirStmtKind::Empty => {}
        HirStmtKind::LocalDecl { symbol, init } => {
            emit_local_decl(emitter, symbol, init, stmt.span, block);
        }
        HirStmtKind::Expr(expr_id) => {
            emit_discarded_expr(emitter, expr_id, block);
            emitter.flush_emit(block);
        }
        HirStmtKind::Block(stmts) => {
            emitter.flush_emit(block);
            let inner = emit_block(emitter, &stmts);
            if !inner.is_empty() {
                block.push(naga::Statement::Block(inner), naga_span);
            }
        }
        HirStmtKind::If {
            cond,
            then_body,
            else_body,
        } => {
            let condition = emitter.emit_rvalue(cond, block);
            emitter.flush_emit(block);
            let accept = emit_block(emitter, &then_body);
            let reject = emit_block(emitter, &else_body);
            block.push(
                naga::Statement::If {
                    condition,
                    accept,
                    reject,
                },
                naga_span,
            );
        }
        HirStmtKind::Switch { selector, arms } => {
            emit_switch_stmt(emitter, selector, &arms, stmt.span, block);
        }
        HirStmtKind::Loop {
            init,
            cond,
            post_test,
            body,
            continuing,
        } => {
            emit_loop_stmt(
                emitter,
                &init,
                cond,
                post_test,
                &body,
                &continuing,
                stmt.span,
                block,
            );
        }
        HirStmtKind::Break => {
            emitter.flush_emit(block);
            block.push(naga::Statement::Break, naga_span);
        }
        HirStmtKind::Continue => {
            emitter.flush_emit(block);
            block.push(naga::Statement::Continue, naga_span);
        }
        HirStmtKind::Return(opt_expr) => {
            emit_return_stmt(emitter, opt_expr, stmt.span, block);
        }
        HirStmtKind::Discard => {
            emitter.flush_emit(block);
            // WARN(spec-reading): emits discard as Naga Statement::Kill and prunes subsequent statements in the same block as unreachable, GLSL 4.60 §6.4
            block.push(naga::Statement::Kill, naga_span);
        }
        HirStmtKind::Barrier(mask) => {
            emit_barrier_stmt(emitter, mask, stmt.span, block);
        }
        HirStmtKind::ImageStore {
            image,
            coord,
            array_index,
            value,
        } => {
            emit_image_store_op(emitter, image, coord, array_index, value, stmt.span, block);
        }
        HirStmtKind::EmitVertex { stream } => {
            push_emit_error(
                emitter,
                stmt.span,
                format!(
                    "unlowered geometry statement EmitVertex(stream={stream}) reached Naga emit"
                ),
            );
        }
        HirStmtKind::EndPrimitive { stream } => {
            push_emit_error(
                emitter,
                stmt.span,
                format!(
                    "unlowered geometry statement EndPrimitive(stream={stream}) reached Naga emit"
                ),
            );
        }
    }
}

pub(crate) fn emit_call_expr(
    emitter: &mut FuncEmitter<'_>,
    target: &CallTarget,
    args: &[HirExprId],
    ret_ty: TypeId,
    span: Span,
    block: &mut naga::Block,
) -> naga::Handle<naga::Expression> {
    if let Some(handle) = emit_call_inner(emitter, target, args, ret_ty, span, true, block) {
        return handle;
    }
    if !matches!(emitter.stage.types.get(ret_ty), Type::Void) {
        push_emit_error(
            emitter,
            span,
            format!("call expression {target:?} with non-void return type produced no value"),
        );
        return emit_error_placeholder(emitter, ret_ty, span, block);
    }
    dummy_expr(emitter, span, block)
}

pub(crate) fn emit_function_body_with_diags(
    mod_ctx: &mut ModuleContext,
    stage: &TypedStage,
    hir_fn: &HirFunction,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> naga::Function {
    let mut emitter = FuncEmitter::new(mod_ctx, stage, Some(hir_fn.name.clone()), limits);
    if !matches!(stage.types.get(hir_fn.ret_ty), Type::Void) {
        let ret_ty = emitter.mod_ctx.emit_type(hir_fn.ret_ty, &stage.types);
        emitter.func.result = Some(naga::FunctionResult {
            ty: ret_ty,
            binding: None,
        });
    }

    let mut body = naga::Block::new();
    for (idx, &param_sym_id) in hir_fn.params.iter().enumerate() {
        let sym = stage.symbols.symbols.get(param_sym_id);
        let dir = match sym.kind {
            SymbolKind::Param { dir } => dir,
            ref other => {
                push_emit_error(
                    &mut emitter,
                    sym.span,
                    format!(
                        "function parameter '{}' has non-parameter symbol kind {other:?}",
                        sym.name
                    ),
                );
                ParamDir::In
            }
        };
        if matches!(stage.types.get(sym.ty), Type::Void) {
            push_emit_error(
                &mut emitter,
                sym.span,
                format!("function parameter '{}' cannot have void type", sym.name),
            );
            continue;
        }
        let base_naga_ty = emitter.mod_ctx.emit_type(sym.ty, &stage.types);
        let sym_span = ModuleContext::naga_span(sym.span);
        // WARN(spec-reading): treats structs and arrays containing opaque handles or atomics recursively as opaque for in-parameters, GLSL 4.60 §4.1.7
        let opaque = stage.types.is_opaque(sym.ty, MAX_TYPE_DEPTH);

        match (dir, opaque) {
            (ParamDir::Out | ParamDir::InOut, _) => {
                let ptr_ty = emitter.mod_ctx.module.types.insert(
                    naga::Type {
                        name: None,
                        inner: naga::TypeInner::Pointer {
                            base: base_naga_ty,
                            space: naga::AddressSpace::Function,
                        },
                    },
                    sym_span,
                );
                emitter.func.arguments.push(naga::FunctionArgument {
                    name: Some(sym.name.clone()),
                    ty: ptr_ty,
                    binding: None,
                });
                let arg_expr = append_raw_expr(
                    &mut emitter,
                    naga::Expression::FunctionArgument(idx as u32),
                    sym.span,
                    &mut body,
                );
                emitter.arg_handles.insert(param_sym_id, arg_expr);
            }
            (ParamDir::In, true) => {
                emitter.func.arguments.push(naga::FunctionArgument {
                    name: Some(sym.name.clone()),
                    ty: base_naga_ty,
                    binding: None,
                });
                let arg_expr = append_raw_expr(
                    &mut emitter,
                    naga::Expression::FunctionArgument(idx as u32),
                    sym.span,
                    &mut body,
                );
                emitter.arg_handles.insert(param_sym_id, arg_expr);
            }
            (ParamDir::In, false) => {
                // GLSL `in` parameters are mutable copies inside the callee body.
                emitter.func.arguments.push(naga::FunctionArgument {
                    name: Some(sym.name.clone()),
                    ty: base_naga_ty,
                    binding: None,
                });
                let arg_expr = append_raw_expr(
                    &mut emitter,
                    naga::Expression::FunctionArgument(idx as u32),
                    sym.span,
                    &mut body,
                );
                let local = emitter.func.local_variables.append(
                    naga::LocalVariable {
                        name: Some(sym.name.clone()),
                        ty: base_naga_ty,
                        init: None,
                    },
                    sym_span,
                );
                emitter.locals.insert(param_sym_id, local);
                let ptr = append_raw_expr(
                    &mut emitter,
                    naga::Expression::LocalVariable(local),
                    sym.span,
                    &mut body,
                );
                body.push(
                    naga::Statement::Store {
                        pointer: ptr,
                        value: arg_expr,
                    },
                    sym_span,
                );
            }
        }
    }

    emit_stmts_into(&mut emitter, &hir_fn.body, &mut body);

    // WARN(spec-reading): appends Return(ZeroValue(ret_ty)) when a non-void function can fall off the end, GLSL 4.60 §6.4
    if !block_returns_or_kills(&body) {
        let fn_span = ModuleContext::naga_span(hir_fn.span);
        if let Some(ret_ty_h) = emitter.func.result.as_ref().map(|r| r.ty) {
            let zero = append_raw_expr(
                &mut emitter,
                naga::Expression::ZeroValue(ret_ty_h),
                hir_fn.span,
                &mut body,
            );
            body.push(naga::Statement::Return { value: Some(zero) }, fn_span);
        } else {
            body.push(naga::Statement::Return { value: None }, fn_span);
        }
    }

    emitter.func.body = body;
    diags.extend(emitter.diagnostics);
    emitter.func
}

fn push_emit_error(emitter: &mut FuncEmitter<'_>, span: Span, message: impl Into<String>) {
    emitter.diagnostics.push(Diagnostic::new(
        Severity::Error,
        DiagCode::InternalError,
        Some(emitter.stage.stage),
        Some(&emitter.stage.source_map),
        Some(span),
        message,
    ));
}

fn push_unsupported_error(emitter: &mut FuncEmitter<'_>, span: Span, message: impl Into<String>) {
    emitter.diagnostics.push(Diagnostic::new(
        Severity::Error,
        DiagCode::UnsupportedFeature,
        Some(emitter.stage.stage),
        Some(&emitter.stage.source_map),
        Some(span),
        message,
    ));
}

fn append_raw_expr(
    emitter: &mut FuncEmitter<'_>,
    expr: naga::Expression,
    span: Span,
    block: &mut naga::Block,
) -> naga::Handle<naga::Expression> {
    // Flush pending emits so pre-emitted/result expressions never land inside Statement::Emit.
    emitter.flush_emit(block);
    emitter
        .func
        .expressions
        .append(expr, ModuleContext::naga_span(span))
}

fn dummy_expr(
    emitter: &mut FuncEmitter<'_>,
    span: Span,
    block: &mut naga::Block,
) -> naga::Handle<naga::Expression> {
    append_raw_expr(
        emitter,
        naga::Expression::Literal(naga::Literal::Bool(false)),
        span,
        block,
    )
}

fn emit_error_placeholder(
    emitter: &mut FuncEmitter<'_>,
    ty: TypeId,
    span: Span,
    block: &mut naga::Block,
) -> naga::Handle<naga::Expression> {
    if !is_constructible_type(ty, &emitter.stage.types, 0) {
        return dummy_expr(emitter, span, block);
    }
    let naga_ty = emitter.mod_ctx.emit_type(ty, &emitter.stage.types);
    append_raw_expr(emitter, naga::Expression::ZeroValue(naga_ty), span, block)
}

fn stmt_exits(stmt: &naga::Statement) -> bool {
    match stmt {
        naga::Statement::Return { .. }
        | naga::Statement::Break
        | naga::Statement::Continue
        | naga::Statement::Kill => true,
        naga::Statement::Block(b) => block_exits(b),
        naga::Statement::If { accept, reject, .. } => block_exits(accept) && block_exits(reject),
        _ => false,
    }
}

fn block_exits(block: &naga::Block) -> bool {
    block.last().is_some_and(stmt_exits)
}

fn stmt_returns_or_kills(stmt: &naga::Statement) -> bool {
    match stmt {
        naga::Statement::Return { .. } | naga::Statement::Kill => true,
        naga::Statement::Block(b) => block_returns_or_kills(b),
        naga::Statement::If { accept, reject, .. } => {
            block_returns_or_kills(accept) && block_returns_or_kills(reject)
        }
        _ => false,
    }
}

fn block_returns_or_kills(block: &naga::Block) -> bool {
    block.last().is_some_and(stmt_returns_or_kills)
}

fn emit_local_decl(
    emitter: &mut FuncEmitter<'_>,
    symbol: SymbolId,
    init: Option<HirExprId>,
    span: Span,
    block: &mut naga::Block,
) {
    let sym = emitter.stage.symbols.symbols.get(symbol).clone();
    if matches!(sym.kind, SymbolKind::Const(_)) {
        // Compile-time constants are inlined via const_map and have no runtime local slot.
        return;
    }
    // WARN(spec-reading): refuses opaque types (including structs/arrays containing them) and void as local variables, GLSL 4.60 §4.1.7
    if matches!(emitter.stage.types.get(sym.ty), Type::Void)
        || emitter.stage.types.is_opaque(sym.ty, MAX_TYPE_DEPTH)
    {
        push_emit_error(
            emitter,
            span,
            format!(
                "opaque type cannot be declared as local variable '{}'",
                sym.name
            ),
        );
        return;
    }
    let lv = if let Some(&existing) = emitter.locals.get(&symbol) {
        existing
    } else {
        let naga_ty = emitter.mod_ctx.emit_type(sym.ty, &emitter.stage.types);
        let lv = emitter.func.local_variables.append(
            naga::LocalVariable {
                name: Some(sym.name.clone()),
                ty: naga_ty,
                init: None,
            },
            ModuleContext::naga_span(sym.span),
        );
        emitter.locals.insert(symbol, lv);
        lv
    };

    if let Some(init_id) = init {
        let val = emitter.emit_rvalue(init_id, block);
        emitter.flush_emit(block);
        let ptr = append_raw_expr(emitter, naga::Expression::LocalVariable(lv), span, block);
        block.push(
            naga::Statement::Store {
                pointer: ptr,
                value: val,
            },
            ModuleContext::naga_span(span),
        );
    }
}

fn emit_switch_stmt(
    emitter: &mut FuncEmitter<'_>,
    selector: HirExprId,
    arms: &[crate::hir::SwitchArm],
    span: Span,
    block: &mut naga::Block,
) {
    let sel_ty = emitter.stage.exprs.get(selector).ty;
    let is_uint = matches!(emitter.stage.types.get(sel_ty), Type::Scalar(ScalarTy::U32));
    let sel_expr = emitter.emit_rvalue(selector, block);
    emitter.flush_emit(block);

    let mut seen_i32 = BTreeSet::new();
    let mut seen_u32 = BTreeSet::new();
    let mut has_default = false;
    let mut cases = Vec::with_capacity(arms.len().saturating_add(1));

    for arm in arms {
        let raw_bits = match arm.value {
            SwitchCaseValue::Default => None,
            SwitchCaseValue::I32(v) => Some(v as u32),
            SwitchCaseValue::U32(u) => Some(u),
        };
        let value = match raw_bits {
            None => {
                if has_default {
                    push_emit_error(emitter, arm.span, "duplicate switch default label");
                    continue;
                }
                has_default = true;
                naga::SwitchValue::Default
            }
            Some(u) if is_uint => {
                if !seen_u32.insert(u) {
                    push_emit_error(
                        emitter,
                        arm.span,
                        format!("duplicate switch case label {u}u"),
                    );
                    continue;
                }
                naga::SwitchValue::U32(u)
            }
            Some(raw) => {
                let v = raw as i32;
                if !seen_i32.insert(v) {
                    push_emit_error(
                        emitter,
                        arm.span,
                        format!("duplicate switch case label {v}"),
                    );
                    continue;
                }
                naga::SwitchValue::I32(v)
            }
        };

        let case_body = emit_block(emitter, &arm.body);
        // WARN(spec-reading): clears switch case fall_through when case body already terminates and synthesizes empty Default arm with fall_through=false on last case, GLSL 4.60 §6.2
        let fall_through = arm.fall_through && !block_exits(&case_body);
        cases.push(naga::SwitchCase {
            value,
            body: case_body,
            fall_through,
        });
    }

    if !has_default {
        cases.push(naga::SwitchCase {
            value: naga::SwitchValue::Default,
            body: naga::Block::new(),
            fall_through: false,
        });
    }
    if let Some(last) = cases.last_mut() {
        last.fall_through = false;
    }

    block.push(
        naga::Statement::Switch {
            selector: sel_expr,
            cases,
        },
        ModuleContext::naga_span(span),
    );
}

#[allow(clippy::too_many_arguments)]
fn emit_loop_stmt(
    emitter: &mut FuncEmitter<'_>,
    init: &[HirStmtId],
    cond: Option<HirExprId>,
    post_test: bool,
    body: &[HirStmtId],
    continuing: &[HirStmtId],
    span: Span,
    block: &mut naga::Block,
) {
    emitter.flush_emit(block);
    let naga_span = ModuleContext::naga_span(span);

    let mut outer_block = if init.is_empty() {
        None
    } else {
        let init_block = emit_block(emitter, init);
        if block_exits(&init_block) {
            block.push(naga::Statement::Block(init_block), naga_span);
            return;
        }
        Some(init_block)
    };

    let mut loop_body = naga::Block::new();
    let mut loop_continuing = naga::Block::new();
    let mut break_if = None;

    // WARN(spec-reading): lowers pre-test loops via leading if(!cond){break;} and post-test do-while loops via Naga continuing break_if(!cond), GLSL 4.60 §6.3
    if !post_test {
        if let Some(cond_id) = cond {
            let cond_span = emitter.stage.exprs.get(cond_id).span;
            let cond_expr = emitter.emit_rvalue(cond_id, &mut loop_body);
            let neg_cond = emitter.append_expr(
                naga::Expression::Unary {
                    op: naga::UnaryOperator::LogicalNot,
                    expr: cond_expr,
                },
                cond_span,
            );
            emitter.flush_emit(&mut loop_body);
            let mut break_block = naga::Block::new();
            break_block.push(naga::Statement::Break, ModuleContext::naga_span(cond_span));
            loop_body.push(
                naga::Statement::If {
                    condition: neg_cond,
                    accept: break_block,
                    reject: naga::Block::new(),
                },
                ModuleContext::naga_span(cond_span),
            );
        }
        emit_stmts_into(emitter, body, &mut loop_body);
        emit_stmts_into(emitter, continuing, &mut loop_continuing);
    } else {
        emit_stmts_into(emitter, body, &mut loop_body);
        emit_stmts_into(emitter, continuing, &mut loop_continuing);
        if let Some(cond_id) = cond {
            let cond_span = emitter.stage.exprs.get(cond_id).span;
            let cond_expr = emitter.emit_rvalue(cond_id, &mut loop_continuing);
            let neg_cond = emitter.append_expr(
                naga::Expression::Unary {
                    op: naga::UnaryOperator::LogicalNot,
                    expr: cond_expr,
                },
                cond_span,
            );
            emitter.flush_emit(&mut loop_continuing);
            break_if = Some(neg_cond);
        }
    }

    let loop_stmt = naga::Statement::Loop {
        body: loop_body,
        continuing: loop_continuing,
        break_if,
    };

    if let Some(mut init_block) = outer_block.take() {
        init_block.push(loop_stmt, naga_span);
        block.push(naga::Statement::Block(init_block), naga_span);
    } else {
        block.push(loop_stmt, naga_span);
    }
}

fn emit_return_stmt(
    emitter: &mut FuncEmitter<'_>,
    opt_expr: Option<HirExprId>,
    span: Span,
    block: &mut naga::Block,
) {
    let naga_span = ModuleContext::naga_span(span);
    if let Some(expr_id) = opt_expr {
        let expr_ty = emitter.stage.exprs.get(expr_id).ty;
        if matches!(emitter.stage.types.get(expr_ty), Type::Void) {
            emit_discarded_expr(emitter, expr_id, block);
            emitter.flush_emit(block);
            block.push(naga::Statement::Return { value: None }, naga_span);
        } else {
            let val = emitter.emit_rvalue(expr_id, block);
            emitter.flush_emit(block);
            block.push(naga::Statement::Return { value: Some(val) }, naga_span);
        }
    } else {
        emitter.flush_emit(block);
        if let Some(ret_ty) = emitter.func.result.as_ref().map(|r| r.ty) {
            push_emit_error(emitter, span, "bare return statement in non-void function");
            let zero = append_raw_expr(emitter, naga::Expression::ZeroValue(ret_ty), span, block);
            block.push(naga::Statement::Return { value: Some(zero) }, naga_span);
        } else {
            block.push(naga::Statement::Return { value: None }, naga_span);
        }
    }
}

fn emit_barrier_stmt(
    emitter: &mut FuncEmitter<'_>,
    mask: BarrierMask,
    span: Span,
    block: &mut naga::Block,
) {
    // WARN(spec-reading): maps execution_workgroup/execution_subgroup to ControlBarrier and memory-only masks to MemoryBarrier with exact STORAGE/WORK_GROUP/TEXTURE/SUB_GROUP bits, GLSL 4.60 §8.16, §8.17
    let mut flags = naga::Barrier::empty();
    if mask.memory_storage {
        flags |= naga::Barrier::STORAGE;
    }
    if mask.memory_workgroup {
        flags |= naga::Barrier::WORK_GROUP;
    }
    if mask.memory_texture {
        flags |= naga::Barrier::TEXTURE;
    }
    if mask.execution_subgroup {
        flags |= naga::Barrier::SUB_GROUP;
    }
    emitter.flush_emit(block);
    let naga_span = ModuleContext::naga_span(span);
    if mask.execution_workgroup || mask.execution_subgroup {
        block.push(naga::Statement::ControlBarrier(flags), naga_span);
    } else {
        block.push(naga::Statement::MemoryBarrier(flags), naga_span);
    }
}

fn emit_call_inner(
    emitter: &mut FuncEmitter<'_>,
    target: &CallTarget,
    args: &[HirExprId],
    ret_ty: TypeId,
    span: Span,
    want_result: bool,
    block: &mut naga::Block,
) -> Option<naga::Handle<naga::Expression>> {
    match target {
        CallTarget::User(func_id) => emit_user_call(emitter, *func_id, args, ret_ty, span, block),
        CallTarget::TypeCtor(_) => {
            push_emit_error(
                emitter,
                span,
                "type constructor call reached emit_call_inner instead of emit_rvalue",
            );
            want_result.then(|| emit_error_placeholder(emitter, ret_ty, span, block))
        }
        CallTarget::Builtin(builtin) => {
            emit_builtin_call(emitter, *builtin, args, ret_ty, span, want_result, block)
        }
    }
}

fn emit_user_call(
    emitter: &mut FuncEmitter<'_>,
    func_id: HirFuncId,
    args: &[HirExprId],
    ret_ty: TypeId,
    span: Span,
    block: &mut naga::Block,
) -> Option<naga::Handle<naga::Expression>> {
    let callee_name = emitter.stage.functions.get(func_id).name.clone();
    let Some(naga_fn) = emitter.mod_ctx.func_map.get(&func_id).copied() else {
        push_emit_error(
            emitter,
            span,
            format!("callee function '{callee_name}' was not emitted before call site"),
        );
        return if matches!(emitter.stage.types.get(ret_ty), Type::Void) {
            None
        } else {
            Some(emit_error_placeholder(emitter, ret_ty, span, block))
        };
    };

    let param_ids = emitter.stage.functions.get(func_id).params.clone();
    if args.len() != param_ids.len() {
        push_emit_error(
            emitter,
            span,
            format!(
                "call to '{callee_name}' passed {} argument(s), expected {}",
                args.len(),
                param_ids.len()
            ),
        );
        return if matches!(emitter.stage.types.get(ret_ty), Type::Void) {
            None
        } else {
            Some(emit_error_placeholder(emitter, ret_ty, span, block))
        };
    }
    let mut call_args = Vec::with_capacity(param_ids.len());
    let naga_span = ModuleContext::naga_span(span);

    for (param_sym_id, &arg_id) in param_ids.iter().zip(args.iter()) {
        let param_sym = emitter.stage.symbols.symbols.get(*param_sym_id).clone();
        let dir = match param_sym.kind {
            SymbolKind::Param { dir } => dir,
            ref other => {
                push_emit_error(
                    emitter,
                    span,
                    format!(
                        "callee '{callee_name}' parameter '{}' has non-parameter symbol kind {other:?}",
                        param_sym.name
                    ),
                );
                ParamDir::In
            }
        };

        match dir {
            ParamDir::In => {
                let val = emitter.emit_rvalue(arg_id, block);
                call_args.push(val);
            }
            ParamDir::Out | ParamDir::InOut => {
                let expected_ty = emitter.stage.types.get(param_sym.ty).clone();
                let ptr = if let Some(ptr) =
                    resolve_out_arg_ptr(emitter, arg_id, &expected_ty, span, block)
                {
                    ptr
                } else {
                    let param_naga_ty = emitter
                        .mod_ctx
                        .emit_type(param_sym.ty, &emitter.stage.types);
                    let temp_lv = emitter.alloc_temp_local(param_naga_ty, None, span);
                    append_raw_expr(
                        emitter,
                        naga::Expression::LocalVariable(temp_lv),
                        span,
                        block,
                    )
                };
                call_args.push(ptr);
            }
        }
    }

    emitter.flush_emit(block);
    let has_result = emitter.mod_ctx.module.functions[naga_fn].result.is_some();
    if has_result {
        let res = append_raw_expr(emitter, naga::Expression::CallResult(naga_fn), span, block);
        block.push(
            naga::Statement::Call {
                function: naga_fn,
                arguments: call_args,
                result: Some(res),
            },
            naga_span,
        );
        Some(res)
    } else {
        block.push(
            naga::Statement::Call {
                function: naga_fn,
                arguments: call_args,
                result: None,
            },
            naga_span,
        );
        None
    }
}

// WARN(spec-reading): passes lowered out/inout local or parameter symbols directly by Function pointer without emitter-side copy-in/copy-out temps, relying on sema copy-in/copy-out lowering, GLSL 4.60 §6.1.1
fn resolve_out_arg_ptr(
    emitter: &mut FuncEmitter<'_>,
    arg_id: HirExprId,
    expected_ty: &Type,
    span: Span,
    block: &mut naga::Block,
) -> Option<naga::Handle<naga::Expression>> {
    let arg_expr = emitter.stage.exprs.get(arg_id);
    let arg_span = if arg_expr.span != Span::SYNTHETIC {
        arg_expr.span
    } else {
        span
    };
    let HirExprKind::Symbol(sym_id) = arg_expr.kind else {
        push_emit_error(
            emitter,
            arg_span,
            "unlowered out argument reached the emitter",
        );
        return None;
    };
    let sym = emitter.stage.symbols.symbols.get(sym_id);
    let is_local_or_param = matches!(sym.kind, SymbolKind::Local | SymbolKind::Param { .. });
    if !is_local_or_param || arg_expr.ty != sym.ty || emitter.stage.types.get(sym.ty) != expected_ty
    {
        push_emit_error(
            emitter,
            arg_span,
            "unlowered out argument reached the emitter",
        );
        return None;
    }
    if let Some(&lv) = emitter.locals.get(&sym_id) {
        return Some(append_raw_expr(
            emitter,
            naga::Expression::LocalVariable(lv),
            arg_span,
            block,
        ));
    }
    if matches!(
        sym.kind,
        SymbolKind::Param {
            dir: ParamDir::Out | ParamDir::InOut
        }
    ) && let Some(&arg_ptr) = emitter.arg_handles.get(&sym_id)
    {
        return Some(arg_ptr);
    }
    push_emit_error(
        emitter,
        arg_span,
        "unlowered out argument reached the emitter",
    );
    None
}

pub(super) fn store_out_arg(
    emitter: &mut FuncEmitter<'_>,
    arg_id: HirExprId,
    expected_ty: &Type,
    value: naga::Handle<naga::Expression>,
    span: Span,
    block: &mut naga::Block,
) {
    if let Some(pointer) = resolve_out_arg_ptr(emitter, arg_id, expected_ty, span, block) {
        emitter.flush_emit(block);
        block.push(
            naga::Statement::Store { pointer, value },
            ModuleContext::naga_span(span),
        );
    }
}

fn emit_builtin_call(
    emitter: &mut FuncEmitter<'_>,
    builtin: BuiltinFn,
    args: &[HirExprId],
    ret_ty: TypeId,
    span: Span,
    want_result: bool,
    block: &mut naga::Block,
) -> Option<naga::Handle<naga::Expression>> {
    use BuiltinFn as B;

    if BarrierMask::from_builtin(builtin).is_some() {
        push_emit_error(
            emitter,
            span,
            format!("unlowered call '{builtin:?}' reached the emitter"),
        );
        return None;
    }
    if builtin.is_memory_atomic() {
        return Some(emit_atomic_call(
            emitter, builtin, args, ret_ty, span, block,
        ));
    }
    if builtin.is_image_atomic() {
        push_emit_error(
            emitter,
            span,
            format!("unlowered call '{builtin:?}' reached the emitter"),
        );
        return want_result.then(|| emit_error_placeholder(emitter, ret_ty, span, block));
    }
    if builtin.is_subgroup() && !builtin.is_subgroup_barrier() {
        return Some(emit_subgroup_call(
            emitter, builtin, args, ret_ty, span, block,
        ));
    }

    match builtin {
        B::ImageStore => {
            push_emit_error(
                emitter,
                span,
                "unlowered call 'ImageStore' reached the emitter",
            );
            None
        }

        // Builtins with `out` parameters (Modf is emitted in emit::expr).
        B::Frexp => Some(emit_frexp_call(emitter, args, ret_ty, span, block)),
        B::UaddCarry => Some(emit_uadd_carry(emitter, args, ret_ty, span, block)),
        B::UsubBorrow => Some(emit_usub_borrow(emitter, args, ret_ty, span, block)),
        B::UmulExtended => {
            emit_mul_extended(emitter, args, false, span, block);
            None
        }
        B::ImulExtended => {
            emit_mul_extended(emitter, args, true, span, block);
            None
        }

        // Geometry builtins must be lowered before Stage 5.
        B::EmitVertex | B::EndPrimitive | B::EmitStreamVertex | B::EndStreamPrimitive => {
            push_emit_error(
                emitter,
                span,
                format!("unlowered geometry builtin '{builtin:?}' reached Naga emit"),
            );
            None
        }

        _ => {
            if let Some(handle) = emitter.try_emit_pure_builtin(builtin, args, ret_ty, span, block)
            {
                return Some(handle);
            }
            match builtin {
                B::InterpolateAtCentroid | B::InterpolateAtSample | B::InterpolateAtOffset => {
                    push_unsupported_error(
                        emitter,
                        span,
                        format!("interpolation builtin '{builtin:?}' is not supported by Naga"),
                    );
                }
                B::PackDouble2x32 | B::UnpackDouble2x32 => {
                    push_unsupported_error(
                        emitter,
                        span,
                        format!(
                            "double bit-packing builtin '{builtin:?}' is not supported by Naga"
                        ),
                    );
                }
                other => {
                    push_emit_error(
                        emitter,
                        span,
                        format!(
                            "unhandled or unlowered builtin call '{other:?}' reached Naga emit"
                        ),
                    );
                }
            }
            Some(emit_error_placeholder(emitter, ret_ty, span, block))
        }
    }
}

fn emit_atomic_call(
    emitter: &mut FuncEmitter<'_>,
    builtin: BuiltinFn,
    args: &[HirExprId],
    ret_ty: TypeId,
    span: Span,
    block: &mut naga::Block,
) -> naga::Handle<naga::Expression> {
    let Some(&ptr_arg) = args.first() else {
        push_emit_error(
            emitter,
            span,
            format!("{builtin:?} missing target pointer argument"),
        );
        return emit_error_placeholder(emitter, ret_ty, span, block);
    };
    let Some(pointer) = emitter.emit_lvalue_ptr(ptr_arg, block) else {
        push_emit_error(
            emitter,
            span,
            format!("{builtin:?} target is not an addressable lvalue"),
        );
        return emit_error_placeholder(emitter, ret_ty, span, block);
    };
    let naga_span = ModuleContext::naga_span(span);

    if builtin == BuiltinFn::AtomicCompSwap {
        let (Some(&cmp_id), Some(&data_id)) = (args.get(1), args.get(2)) else {
            push_emit_error(
                emitter,
                span,
                format!("AtomicCompSwap requires 3 arguments, got {}", args.len()),
            );
            return emit_error_placeholder(emitter, ret_ty, span, block);
        };
        let compare = emitter.emit_rvalue(cmp_id, block);
        let value = emitter.emit_rvalue(data_id, block);
        let scalar = match emitter.stage.types.get(ret_ty).scalar() {
            Some(s @ (ScalarTy::I32 | ScalarTy::U32)) => emit_scalar(s),
            other => {
                push_emit_error(
                    emitter,
                    span,
                    format!("AtomicCompSwap requires i32/u32 result type, got {other:?}"),
                );
                return emit_error_placeholder(emitter, ret_ty, span, block);
            }
        };
        let res_struct_ty = emitter.mod_ctx.module.generate_predeclared_type(
            naga::PredeclaredType::AtomicCompareExchangeWeakResult(scalar),
        );
        emitter.flush_emit(block);
        let result_expr = append_raw_expr(
            emitter,
            naga::Expression::AtomicResult {
                ty: res_struct_ty,
                comparison: true,
            },
            span,
            block,
        );
        block.push(
            naga::Statement::Atomic {
                pointer,
                fun: naga::AtomicFunction::Exchange {
                    compare: Some(compare),
                },
                value,
                result: Some(result_expr),
            },
            naga_span,
        );
        return emitter.append_expr(
            naga::Expression::AccessIndex {
                base: result_expr,
                index: 0,
            },
            span,
        );
    }

    let Some(&val_id) = args.get(1) else {
        push_emit_error(
            emitter,
            span,
            format!("{builtin:?} requires 2 arguments, got {}", args.len()),
        );
        return emit_error_placeholder(emitter, ret_ty, span, block);
    };
    let value = emitter.emit_rvalue(val_id, block);
    let fun = match builtin {
        BuiltinFn::AtomicAdd => naga::AtomicFunction::Add,
        BuiltinFn::AtomicMin => naga::AtomicFunction::Min,
        BuiltinFn::AtomicMax => naga::AtomicFunction::Max,
        BuiltinFn::AtomicAnd => naga::AtomicFunction::And,
        BuiltinFn::AtomicOr => naga::AtomicFunction::InclusiveOr,
        BuiltinFn::AtomicXor => naga::AtomicFunction::ExclusiveOr,
        BuiltinFn::AtomicExchange => naga::AtomicFunction::Exchange { compare: None },
        other => {
            push_emit_error(
                emitter,
                span,
                format!("unsupported atomic builtin '{other:?}'"),
            );
            return emit_error_placeholder(emitter, ret_ty, span, block);
        }
    };
    let res_ty = emitter.mod_ctx.emit_type(ret_ty, &emitter.stage.types);
    emitter.flush_emit(block);
    let result_expr = append_raw_expr(
        emitter,
        naga::Expression::AtomicResult {
            ty: res_ty,
            comparison: false,
        },
        span,
        block,
    );
    block.push(
        naga::Statement::Atomic {
            pointer,
            fun,
            value,
            result: Some(result_expr),
        },
        naga_span,
    );
    result_expr
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_image_atomic(
    emitter: &mut FuncEmitter<'_>,
    op: ImageAtomicOp,
    operands: ImageAtomicOperands,
    value: HirExprId,
    ret_ty: TypeId,
    span: Span,
    want_result: bool,
    block: &mut naga::Block,
) -> Option<naga::Handle<naga::Expression>> {
    let fun = match op {
        ImageAtomicOp::Add => naga::AtomicFunction::Add,
        ImageAtomicOp::Min => naga::AtomicFunction::Min,
        ImageAtomicOp::Max => naga::AtomicFunction::Max,
        ImageAtomicOp::And => naga::AtomicFunction::And,
        ImageAtomicOp::Or => naga::AtomicFunction::InclusiveOr,
        ImageAtomicOp::Xor => naga::AtomicFunction::ExclusiveOr,
        ImageAtomicOp::Exchange => naga::AtomicFunction::Exchange { compare: None },
        // WARN(spec-reading): refuses imageAtomicCompSwap as UnsupportedFeature because Naga Statement::ImageAtomic has no compare-exchange form, GLSL 4.60 §8.12
        ImageAtomicOp::CompSwap { .. } => {
            push_unsupported_error(
                emitter,
                span,
                "compare-and-swap image atomic 'imageAtomicCompSwap' cannot be expressed by Naga Statement::ImageAtomic",
            );
            return want_result.then(|| emit_error_placeholder(emitter, ret_ty, span, block));
        }
    };

    let img_ty = emitter.stage.exprs.get(operands.image).ty;
    let (kind, format) = match *emitter.stage.types.get(img_ty) {
        Type::Image {
            multisampled,
            dim,
            kind,
            format,
            ..
        } => {
            if multisampled || operands.sample.is_some() {
                push_unsupported_error(
                    emitter,
                    span,
                    "multisampled storage image atomics are not supported by Naga Statement::ImageAtomic",
                );
                return want_result.then(|| emit_error_placeholder(emitter, ret_ty, span, block));
            }
            if dim == ImageDim::Cube {
                push_unsupported_error(
                    emitter,
                    span,
                    "cube storage image atomics are not supported by Naga Statement::ImageAtomic",
                );
                return want_result.then(|| emit_error_placeholder(emitter, ret_ty, span, block));
            }
            (kind, format)
        }
        ref other => {
            push_emit_error(
                emitter,
                span,
                format!("image atomic {op:?} expects storage image operand, got {other:?}"),
            );
            return want_result.then(|| emit_error_placeholder(emitter, ret_ty, span, block));
        }
    };

    // WARN(spec-reading): restricts image atomics to r32i/r32ui and requires exact iimage->int / uimage->uint scalar match without casting, GLSL 4.60 §8.12
    if kind == SampledKind::Float || format == ImageFormat::R32f {
        push_unsupported_error(
            emitter,
            span,
            format!(
                "floating-point image atomic {op:?} is not supported by Naga Statement::ImageAtomic"
            ),
        );
        return want_result.then(|| emit_error_placeholder(emitter, ret_ty, span, block));
    }

    let expected_scalar = match format {
        ImageFormat::R32i => ScalarTy::I32,
        ImageFormat::R32ui => ScalarTy::U32,
        other => {
            push_unsupported_error(
                emitter,
                span,
                format!(
                    "image atomic {op:?} requires r32i or r32ui for Naga Statement::ImageAtomic, got '{other:?}'"
                ),
            );
            return want_result.then(|| emit_error_placeholder(emitter, ret_ty, span, block));
        }
    };
    if kind.scalar() != expected_scalar {
        push_emit_error(
            emitter,
            span,
            format!(
                "image atomic {op:?} storage image kind {kind:?} does not match format '{format:?}'"
            ),
        );
        return want_result.then(|| emit_error_placeholder(emitter, ret_ty, span, block));
    }
    if emitter.stage.types.get(ret_ty) != &Type::Scalar(expected_scalar) {
        push_emit_error(
            emitter,
            span,
            format!(
                "image atomic {op:?} return type {:?} does not match image texel scalar {expected_scalar:?}",
                emitter.stage.types.get(ret_ty)
            ),
        );
        return want_result.then(|| emit_error_placeholder(emitter, ret_ty, span, block));
    }
    let data_ty = emitter.stage.exprs.get(value).ty;
    if emitter.stage.types.get(data_ty) != &Type::Scalar(expected_scalar) {
        push_emit_error(
            emitter,
            span,
            format!(
                "image atomic {op:?} value operand type {:?} does not match image texel scalar {expected_scalar:?}",
                emitter.stage.types.get(data_ty)
            ),
        );
        return want_result.then(|| emit_error_placeholder(emitter, ret_ty, span, block));
    }

    let image = emitter.emit_rvalue(operands.image, block);
    let (coordinate, array_index) =
        emitter.with_image_coord_capture(operands.coord_capture, block, |emitter, block| {
            let position = emitter.emit_rvalue(operands.position, block);
            let layer = operands
                .array_index
                .map(|index| emitter.emit_rvalue(index, block));
            (position, layer)
        });
    let value = emitter.emit_rvalue(value, block);

    // WARN(spec-reading): attaches AtomicResult when value is used and unconditionally for imageAtomicExchange (discarded non-exchange keeps result: None), GLSL 4.60 §8.12
    let need_result = want_result || op == ImageAtomicOp::Exchange;
    let res_ty = need_result.then(|| emitter.mod_ctx.insert_scalar_type(expected_scalar));

    emitter.flush_emit(block);
    let result = res_ty.map(|ty| {
        append_raw_expr(
            emitter,
            naga::Expression::AtomicResult {
                ty,
                comparison: false,
            },
            span,
            block,
        )
    });
    block.push(
        naga::Statement::ImageAtomic {
            image,
            coordinate,
            array_index,
            fun,
            value,
            result,
        },
        ModuleContext::naga_span(span),
    );
    if want_result { result } else { None }
}

fn emit_image_store_op(
    emitter: &mut FuncEmitter<'_>,
    image: HirExprId,
    coord: HirExprId,
    array_index: Option<HirExprId>,
    value: HirExprId,
    span: Span,
    block: &mut naga::Block,
) {
    let image_ty = emitter.stage.exprs.get(image).ty;
    let (dim, arrayed) = match *emitter.stage.types.get(image_ty) {
        Type::Image {
            multisampled: true, ..
        } => {
            push_unsupported_error(
                emitter,
                span,
                "multisampled storage image operation 'imageStore' is not supported by Naga",
            );
            return;
        }
        Type::Image { dim, arrayed, .. } | Type::Texture { dim, arrayed, .. } => (dim, arrayed),
        _ => {
            push_emit_error(
                emitter,
                span,
                "image operation target does not have an image or texture type",
            );
            return;
        }
    };
    if (arrayed || dim == ImageDim::Cube) && array_index.is_none() {
        push_emit_error(
            emitter,
            span,
            "imageStore requires a separate array layer or cube face in lowered HIR",
        );
        return;
    }
    let coordinate = emitter.emit_rvalue(coord, block);
    let array_index = array_index.map(|index| emitter.emit_rvalue(index, block));
    let value_h = emitter.emit_rvalue(value, block);
    emitter.flush_emit(block);
    let image_h = emitter.emit_rvalue(image, block);
    emitter.flush_emit(block);
    block.push(
        naga::Statement::ImageStore {
            image: image_h,
            coordinate,
            array_index,
            value: value_h,
        },
        ModuleContext::naga_span(span),
    );
}

fn emit_subgroup_call(
    emitter: &mut FuncEmitter<'_>,
    builtin: BuiltinFn,
    args: &[HirExprId],
    ret_ty: TypeId,
    span: Span,
    block: &mut naga::Block,
) -> naga::Handle<naga::Expression> {
    use BuiltinFn as B;
    let naga_span = ModuleContext::naga_span(span);

    match builtin {
        // WARN(spec-reading): lowers subgroupElect() via exclusive prefix sum of 1u == 0u to elect the lowest active lane, no rule found
        B::SubgroupElect => {
            let one = append_raw_expr(
                emitter,
                naga::Expression::Literal(naga::Literal::U32(1)),
                span,
                block,
            );
            let zero = append_raw_expr(
                emitter,
                naga::Expression::Literal(naga::Literal::U32(0)),
                span,
                block,
            );
            let u32_ty = emitter.mod_ctx.insert_scalar_type(ScalarTy::U32);
            let res = append_raw_expr(
                emitter,
                naga::Expression::SubgroupOperationResult { ty: u32_ty },
                span,
                block,
            );
            block.push(
                naga::Statement::SubgroupCollectiveOperation {
                    op: naga::SubgroupOperation::Add,
                    collective_op: naga::CollectiveOperation::ExclusiveScan,
                    argument: one,
                    result: res,
                },
                naga_span,
            );
            emitter.append_expr(
                naga::Expression::Binary {
                    op: naga::BinaryOperator::Equal,
                    left: res,
                    right: zero,
                },
                span,
            )
        }
        B::SubgroupBallot => {
            let Some(&pred_id) = args.first() else {
                push_emit_error(emitter, span, "SubgroupBallot requires 1 argument, got 0");
                return emit_error_placeholder(emitter, ret_ty, span, block);
            };
            let pred = emitter.emit_rvalue(pred_id, block);
            emitter.flush_emit(block);
            let result =
                append_raw_expr(emitter, naga::Expression::SubgroupBallotResult, span, block);
            block.push(
                naga::Statement::SubgroupBallot {
                    result,
                    predicate: Some(pred),
                },
                naga_span,
            );
            result
        }
        B::SubgroupAll | B::SubgroupAny => {
            let Some(&arg_id) = args.first() else {
                push_emit_error(
                    emitter,
                    span,
                    format!("{builtin:?} requires 1 argument, got 0"),
                );
                return emit_error_placeholder(emitter, ret_ty, span, block);
            };
            let argument = emitter.emit_rvalue(arg_id, block);
            let bool_ty = emitter.mod_ctx.insert_scalar_type(ScalarTy::Bool);
            emitter.flush_emit(block);
            let result = append_raw_expr(
                emitter,
                naga::Expression::SubgroupOperationResult { ty: bool_ty },
                span,
                block,
            );
            let op = if builtin == B::SubgroupAll {
                naga::SubgroupOperation::All
            } else {
                naga::SubgroupOperation::Any
            };
            block.push(
                naga::Statement::SubgroupCollectiveOperation {
                    op,
                    collective_op: naga::CollectiveOperation::Reduce,
                    argument,
                    result,
                },
                naga_span,
            );
            result
        }
        // WARN(spec-reading): lowers subgroupAllEqual(v) via subgroupAll(all(v == subgroupBroadcastFirst(v))), no rule found
        B::SubgroupAllEqual => {
            let Some(&arg_id) = args.first() else {
                push_emit_error(emitter, span, "SubgroupAllEqual requires 1 argument, got 0");
                return emit_error_placeholder(emitter, ret_ty, span, block);
            };
            let arg_ty = emitter.stage.exprs.get(arg_id).ty;
            let val = emitter.emit_rvalue(arg_id, block);
            let first = emit_subgroup_gather_value(
                emitter,
                naga::GatherMode::BroadcastFirst,
                val,
                arg_ty,
                span,
                block,
            );
            let mut eq = emitter.append_expr(
                naga::Expression::Binary {
                    op: naga::BinaryOperator::Equal,
                    left: val,
                    right: first,
                },
                span,
            );
            if matches!(emitter.stage.types.get(arg_ty), Type::Vector { .. }) {
                eq = emitter.append_expr(
                    naga::Expression::Relational {
                        fun: naga::RelationalFunction::All,
                        argument: eq,
                    },
                    span,
                );
            }
            let bool_ty = emitter.mod_ctx.insert_scalar_type(ScalarTy::Bool);
            emitter.flush_emit(block);
            let result = append_raw_expr(
                emitter,
                naga::Expression::SubgroupOperationResult { ty: bool_ty },
                span,
                block,
            );
            block.push(
                naga::Statement::SubgroupCollectiveOperation {
                    op: naga::SubgroupOperation::All,
                    collective_op: naga::CollectiveOperation::Reduce,
                    argument: eq,
                    result,
                },
                naga_span,
            );
            result
        }
        B::SubgroupBroadcast
        | B::SubgroupBroadcastFirst
        | B::SubgroupShuffle
        | B::SubgroupShuffleXor
        | B::SubgroupShuffleUp
        | B::SubgroupShuffleDown
        | B::SubgroupQuadBroadcast
        | B::SubgroupQuadSwapHorizontal
        | B::SubgroupQuadSwapVertical
        | B::SubgroupQuadSwapDiagonal => {
            let Some(&val_id) = args.first() else {
                push_emit_error(
                    emitter,
                    span,
                    format!("{builtin:?} requires a value argument, got 0"),
                );
                return emit_error_placeholder(emitter, ret_ty, span, block);
            };
            let val_ty = emitter.stage.exprs.get(val_id).ty;
            let val = emitter.emit_rvalue(val_id, block);
            let mode = match builtin {
                B::SubgroupBroadcastFirst => naga::GatherMode::BroadcastFirst,
                B::SubgroupQuadSwapHorizontal => naga::GatherMode::QuadSwap(naga::Direction::X),
                B::SubgroupQuadSwapVertical => naga::GatherMode::QuadSwap(naga::Direction::Y),
                B::SubgroupQuadSwapDiagonal => {
                    naga::GatherMode::QuadSwap(naga::Direction::Diagonal)
                }
                _ => {
                    let Some(&idx_id) = args.get(1) else {
                        push_emit_error(
                            emitter,
                            span,
                            format!("{builtin:?} requires 2 arguments, got {}", args.len()),
                        );
                        return emit_error_placeholder(emitter, ret_ty, span, block);
                    };
                    let idx = emitter.emit_as_u32_arg(idx_id, span, block);
                    match builtin {
                        B::SubgroupBroadcast => naga::GatherMode::Broadcast(idx),
                        B::SubgroupShuffle => naga::GatherMode::Shuffle(idx),
                        B::SubgroupShuffleXor => naga::GatherMode::ShuffleXor(idx),
                        B::SubgroupShuffleUp => naga::GatherMode::ShuffleUp(idx),
                        B::SubgroupShuffleDown => naga::GatherMode::ShuffleDown(idx),
                        B::SubgroupQuadBroadcast => naga::GatherMode::QuadBroadcast(idx),
                        other => {
                            push_emit_error(
                                emitter,
                                span,
                                format!("unsupported subgroup gather builtin '{other:?}'"),
                            );
                            return emit_error_placeholder(emitter, ret_ty, span, block);
                        }
                    }
                }
            };
            emit_subgroup_gather_value(emitter, mode, val, val_ty, span, block)
        }
        B::SubgroupBallotBitExtract => {
            let (Some(&ballot_id), Some(&idx_id)) = (args.first(), args.get(1)) else {
                push_emit_error(
                    emitter,
                    span,
                    format!(
                        "SubgroupBallotBitExtract requires 2 arguments, got {}",
                        args.len()
                    ),
                );
                return emit_error_placeholder(emitter, ret_ty, span, block);
            };
            let ballot = emitter.emit_rvalue(ballot_id, block);
            let idx = emitter.emit_as_u32_arg(idx_id, span, block);
            emit_ballot_bit_extract(emitter, ballot, idx, span, block)
        }
        B::SubgroupInverseBallot => {
            let Some(&ballot_id) = args.first() else {
                push_emit_error(
                    emitter,
                    span,
                    "SubgroupInverseBallot requires 1 argument, got 0",
                );
                return emit_error_placeholder(emitter, ret_ty, span, block);
            };
            let ballot = emitter.emit_rvalue(ballot_id, block);
            if let Some(lane_id) =
                load_builtin_global(emitter, BuiltinVar::SubgroupInvocationId, span, block)
            {
                emit_ballot_bit_extract(emitter, ballot, lane_id, span, block)
            } else {
                push_emit_error(
                    emitter,
                    span,
                    "SubgroupInverseBallot requires gl_SubgroupInvocationID global",
                );
                emit_error_placeholder(emitter, ret_ty, span, block)
            }
        }
        B::SubgroupBallotBitCount => {
            let Some(&ballot_id) = args.first() else {
                push_emit_error(
                    emitter,
                    span,
                    "SubgroupBallotBitCount requires 1 argument, got 0",
                );
                return emit_error_placeholder(emitter, ret_ty, span, block);
            };
            let ballot = emitter.emit_rvalue(ballot_id, block);
            emit_ballot_bit_count(emitter, ballot, span)
        }
        // WARN(spec-reading): computes ballot prefix counts via gl_SubgroupLeMask/LtMask or synthesized 128-bit lane mask from gl_SubgroupInvocationID, no rule found
        B::SubgroupBallotInclusiveBitCount | B::SubgroupBallotExclusiveBitCount => {
            let Some(&ballot_id) = args.first() else {
                push_emit_error(
                    emitter,
                    span,
                    format!("{builtin:?} requires 1 argument, got 0"),
                );
                return emit_error_placeholder(emitter, ret_ty, span, block);
            };
            let ballot = emitter.emit_rvalue(ballot_id, block);
            let inclusive = builtin == B::SubgroupBallotInclusiveBitCount;
            let mask_builtin = if inclusive {
                BuiltinVar::SubgroupLeMask
            } else {
                BuiltinVar::SubgroupLtMask
            };
            let mask = if let Some(mask) = load_builtin_global(emitter, mask_builtin, span, block) {
                mask
            } else if let Some(lane_id) =
                load_builtin_global(emitter, BuiltinVar::SubgroupInvocationId, span, block)
            {
                let relation = if inclusive {
                    SubgroupLaneMask::Le
                } else {
                    SubgroupLaneMask::Lt
                };
                build_subgroup_lane_mask(
                    &mut NagaLaneMaskBuilder {
                        emitter,
                        block,
                        span,
                    },
                    lane_id,
                    relation,
                )
            } else {
                push_emit_error(
                    emitter,
                    span,
                    format!(
                        "{builtin:?} requires {mask_builtin:?} or gl_SubgroupInvocationID global"
                    ),
                );
                return emit_error_placeholder(emitter, ret_ty, span, block);
            };
            let masked = emitter.append_expr(
                naga::Expression::Binary {
                    op: naga::BinaryOperator::And,
                    left: ballot,
                    right: mask,
                },
                span,
            );
            emit_ballot_bit_count(emitter, masked, span)
        }
        B::SubgroupBallotFindLSB => {
            let Some(&ballot_id) = args.first() else {
                push_emit_error(
                    emitter,
                    span,
                    "SubgroupBallotFindLSB requires 1 argument, got 0",
                );
                return emit_error_placeholder(emitter, ret_ty, span, block);
            };
            let ballot = emitter.emit_rvalue(ballot_id, block);
            emit_ballot_find_bit(emitter, ballot, true, span, block)
        }
        B::SubgroupBallotFindMSB => {
            let Some(&ballot_id) = args.first() else {
                push_emit_error(
                    emitter,
                    span,
                    "SubgroupBallotFindMSB requires 1 argument, got 0",
                );
                return emit_error_placeholder(emitter, ret_ty, span, block);
            };
            let ballot = emitter.emit_rvalue(ballot_id, block);
            emit_ballot_find_bit(emitter, ballot, false, span, block)
        }
        _ => {
            let Some(&arg_id) = args.first() else {
                push_emit_error(
                    emitter,
                    span,
                    format!("{builtin:?} requires 1 argument, got 0"),
                );
                return emit_error_placeholder(emitter, ret_ty, span, block);
            };
            let (op, collective_op) = match builtin {
                B::SubgroupAdd => (
                    naga::SubgroupOperation::Add,
                    naga::CollectiveOperation::Reduce,
                ),
                B::SubgroupMul => (
                    naga::SubgroupOperation::Mul,
                    naga::CollectiveOperation::Reduce,
                ),
                B::SubgroupMin => (
                    naga::SubgroupOperation::Min,
                    naga::CollectiveOperation::Reduce,
                ),
                B::SubgroupMax => (
                    naga::SubgroupOperation::Max,
                    naga::CollectiveOperation::Reduce,
                ),
                B::SubgroupAnd => (
                    naga::SubgroupOperation::And,
                    naga::CollectiveOperation::Reduce,
                ),
                B::SubgroupOr => (
                    naga::SubgroupOperation::Or,
                    naga::CollectiveOperation::Reduce,
                ),
                B::SubgroupXor => (
                    naga::SubgroupOperation::Xor,
                    naga::CollectiveOperation::Reduce,
                ),
                B::SubgroupInclusiveAdd => (
                    naga::SubgroupOperation::Add,
                    naga::CollectiveOperation::InclusiveScan,
                ),
                B::SubgroupInclusiveMul => (
                    naga::SubgroupOperation::Mul,
                    naga::CollectiveOperation::InclusiveScan,
                ),
                B::SubgroupInclusiveMin => (
                    naga::SubgroupOperation::Min,
                    naga::CollectiveOperation::InclusiveScan,
                ),
                B::SubgroupInclusiveMax => (
                    naga::SubgroupOperation::Max,
                    naga::CollectiveOperation::InclusiveScan,
                ),
                B::SubgroupInclusiveAnd => (
                    naga::SubgroupOperation::And,
                    naga::CollectiveOperation::InclusiveScan,
                ),
                B::SubgroupInclusiveOr => (
                    naga::SubgroupOperation::Or,
                    naga::CollectiveOperation::InclusiveScan,
                ),
                B::SubgroupInclusiveXor => (
                    naga::SubgroupOperation::Xor,
                    naga::CollectiveOperation::InclusiveScan,
                ),
                B::SubgroupExclusiveAdd => (
                    naga::SubgroupOperation::Add,
                    naga::CollectiveOperation::ExclusiveScan,
                ),
                B::SubgroupExclusiveMul => (
                    naga::SubgroupOperation::Mul,
                    naga::CollectiveOperation::ExclusiveScan,
                ),
                B::SubgroupExclusiveMin => (
                    naga::SubgroupOperation::Min,
                    naga::CollectiveOperation::ExclusiveScan,
                ),
                B::SubgroupExclusiveMax => (
                    naga::SubgroupOperation::Max,
                    naga::CollectiveOperation::ExclusiveScan,
                ),
                B::SubgroupExclusiveAnd => (
                    naga::SubgroupOperation::And,
                    naga::CollectiveOperation::ExclusiveScan,
                ),
                B::SubgroupExclusiveOr => (
                    naga::SubgroupOperation::Or,
                    naga::CollectiveOperation::ExclusiveScan,
                ),
                B::SubgroupExclusiveXor => (
                    naga::SubgroupOperation::Xor,
                    naga::CollectiveOperation::ExclusiveScan,
                ),
                other => {
                    push_emit_error(
                        emitter,
                        span,
                        format!("unsupported subgroup builtin '{other:?}'"),
                    );
                    return emit_error_placeholder(emitter, ret_ty, span, block);
                }
            };
            let arg_ty = emitter.stage.exprs.get(arg_id).ty;
            let raw_arg = emitter.emit_rvalue(arg_id, block);
            emit_subgroup_op_with_bool_promotion(
                emitter,
                raw_arg,
                arg_ty,
                span,
                block,
                |argument, result| naga::Statement::SubgroupCollectiveOperation {
                    op,
                    collective_op,
                    argument,
                    result,
                },
            )
        }
    }
}

fn emit_subgroup_gather_value(
    emitter: &mut FuncEmitter<'_>,
    mode: naga::GatherMode,
    val: naga::Handle<naga::Expression>,
    val_ty: TypeId,
    span: Span,
    block: &mut naga::Block,
) -> naga::Handle<naga::Expression> {
    emit_subgroup_op_with_bool_promotion(emitter, val, val_ty, span, block, |argument, result| {
        naga::Statement::SubgroupGather {
            mode,
            argument,
            result,
        }
    })
}

fn emit_subgroup_op_with_bool_promotion(
    emitter: &mut FuncEmitter<'_>,
    raw_val: naga::Handle<naga::Expression>,
    val_ty: TypeId,
    span: Span,
    block: &mut naga::Block,
    make_stmt: impl FnOnce(
        naga::Handle<naga::Expression>,
        naga::Handle<naga::Expression>,
    ) -> naga::Statement,
) -> naga::Handle<naga::Expression> {
    // WARN(spec-reading): promotes bool/bvec subgroup collective and gather operands to u32/uvec and demotes result back via != 0, no rule found
    let is_bool = emitter.stage.types.get(val_ty).scalar() == Some(ScalarTy::Bool);
    let vec_sz = emitter.stage.types.get(val_ty).vec_size();
    let (argument, res_ty) = if is_bool {
        let promoted = emitter.convert_scalar_or_vec(
            raw_val,
            ScalarTy::Bool,
            ScalarTy::U32,
            vec_sz.map(emit_vec_size),
            span,
        );
        let ty = emitter
            .mod_ctx
            .insert_scalar_or_vec_type(ScalarTy::U32, vec_sz);
        (promoted, ty)
    } else {
        let ty = emitter.mod_ctx.emit_type(val_ty, &emitter.stage.types);
        (raw_val, ty)
    };
    emitter.flush_emit(block);
    let result = append_raw_expr(
        emitter,
        naga::Expression::SubgroupOperationResult { ty: res_ty },
        span,
        block,
    );
    block.push(make_stmt(argument, result), ModuleContext::naga_span(span));
    if is_bool {
        emitter.convert_scalar_or_vec(
            result,
            ScalarTy::U32,
            ScalarTy::Bool,
            vec_sz.map(emit_vec_size),
            span,
        )
    } else {
        result
    }
}

fn split_ballot_bit_index(
    emitter: &mut FuncEmitter<'_>,
    idx: naga::Handle<naga::Expression>,
    span: Span,
    block: &mut naga::Block,
) -> (
    naga::Handle<naga::Expression>,
    naga::Handle<naga::Expression>,
) {
    let five = append_raw_expr(
        emitter,
        naga::Expression::Literal(naga::Literal::U32(5)),
        span,
        block,
    );
    let mask31 = append_raw_expr(
        emitter,
        naga::Expression::Literal(naga::Literal::U32(31)),
        span,
        block,
    );
    let word_idx = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::ShiftRight,
            left: idx,
            right: five,
        },
        span,
    );
    let bit_idx = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::And,
            left: idx,
            right: mask31,
        },
        span,
    );
    (word_idx, bit_idx)
}

struct NagaLaneMaskBuilder<'a, 'stage> {
    emitter: &'a mut FuncEmitter<'stage>,
    block: &'a mut naga::Block,
    span: Span,
}

impl SubgroupLaneMaskBuilder for NagaLaneMaskBuilder<'_, '_> {
    type MaskValue = naga::Handle<naga::Expression>;

    fn word(&mut self, value: u32) -> Self::MaskValue {
        append_raw_expr(
            self.emitter,
            naga::Expression::Literal(naga::Literal::U32(value)),
            self.span,
            self.block,
        )
    }

    fn word_binary(
        &mut self,
        op: BinaryOp,
        lhs: Self::MaskValue,
        rhs: Self::MaskValue,
    ) -> Self::MaskValue {
        let op = match op {
            BinaryOp::Shr => naga::BinaryOperator::ShiftRight,
            BinaryOp::Shl => naga::BinaryOperator::ShiftLeft,
            BinaryOp::Sub => naga::BinaryOperator::Subtract,
            BinaryOp::BitAnd => naga::BinaryOperator::And,
            BinaryOp::BitOr => naga::BinaryOperator::InclusiveOr,
            BinaryOp::BitXor => naga::BinaryOperator::ExclusiveOr,
            BinaryOp::Eq => naga::BinaryOperator::Equal,
            BinaryOp::Lt => naga::BinaryOperator::Less,
            _ => unreachable!("unexpected subgroup lane mask operator {op:?}"),
        };
        self.emitter.append_expr(
            naga::Expression::Binary {
                op,
                left: lhs,
                right: rhs,
            },
            self.span,
        )
    }

    fn compare_words(
        &mut self,
        op: BinaryOp,
        lhs: Self::MaskValue,
        rhs: Self::MaskValue,
    ) -> Self::MaskValue {
        self.word_binary(op, lhs, rhs)
    }

    fn select_word(
        &mut self,
        condition: Self::MaskValue,
        accept: Self::MaskValue,
        reject: Self::MaskValue,
    ) -> Self::MaskValue {
        self.emitter.append_expr(
            naga::Expression::Select {
                condition,
                accept,
                reject,
            },
            self.span,
        )
    }

    fn compose_mask(&mut self, words: [Self::MaskValue; 4]) -> Self::MaskValue {
        let ty = self
            .emitter
            .mod_ctx
            .insert_vec_type(ScalarTy::U32, VecSize::Four);
        self.emitter.append_expr(
            naga::Expression::Compose {
                ty,
                components: words.to_vec(),
            },
            self.span,
        )
    }
}

fn emit_ballot_bit_extract(
    emitter: &mut FuncEmitter<'_>,
    ballot: naga::Handle<naga::Expression>,
    idx: naga::Handle<naga::Expression>,
    span: Span,
    block: &mut naga::Block,
) -> naga::Handle<naga::Expression> {
    let (word_idx, bit_idx) = split_ballot_bit_index(emitter, idx, span, block);
    let one = append_raw_expr(
        emitter,
        naga::Expression::Literal(naga::Literal::U32(1)),
        span,
        block,
    );
    let zero = append_raw_expr(
        emitter,
        naga::Expression::Literal(naga::Literal::U32(0)),
        span,
        block,
    );
    let word = emitter.append_expr(
        naga::Expression::Access {
            base: ballot,
            index: word_idx,
        },
        span,
    );
    let shifted = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::ShiftRight,
            left: word,
            right: bit_idx,
        },
        span,
    );
    let bit = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::And,
            left: shifted,
            right: one,
        },
        span,
    );
    emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::NotEqual,
            left: bit,
            right: zero,
        },
        span,
    )
}

fn emit_ballot_bit_count(
    emitter: &mut FuncEmitter<'_>,
    ballot: naga::Handle<naga::Expression>,
    span: Span,
) -> naga::Handle<naga::Expression> {
    let counts = emitter.append_expr(
        naga::Expression::Math {
            fun: naga::MathFunction::CountOneBits,
            arg: ballot,
            arg1: None,
            arg2: None,
            arg3: None,
        },
        span,
    );
    let c0 = emitter.append_expr(
        naga::Expression::AccessIndex {
            base: counts,
            index: 0,
        },
        span,
    );
    let c1 = emitter.append_expr(
        naga::Expression::AccessIndex {
            base: counts,
            index: 1,
        },
        span,
    );
    let c2 = emitter.append_expr(
        naga::Expression::AccessIndex {
            base: counts,
            index: 2,
        },
        span,
    );
    let c3 = emitter.append_expr(
        naga::Expression::AccessIndex {
            base: counts,
            index: 3,
        },
        span,
    );
    let s01 = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Add,
            left: c0,
            right: c1,
        },
        span,
    );
    let s23 = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Add,
            left: c2,
            right: c3,
        },
        span,
    );
    emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Add,
            left: s01,
            right: s23,
        },
        span,
    )
}

fn emit_ballot_find_bit(
    emitter: &mut FuncEmitter<'_>,
    ballot: naga::Handle<naga::Expression>,
    lsb: bool,
    span: Span,
    block: &mut naga::Block,
) -> naga::Handle<naga::Expression> {
    let zero = append_raw_expr(
        emitter,
        naga::Expression::Literal(naga::Literal::U32(0)),
        span,
        block,
    );
    let c32 = append_raw_expr(
        emitter,
        naga::Expression::Literal(naga::Literal::U32(32)),
        span,
        block,
    );
    let c64 = append_raw_expr(
        emitter,
        naga::Expression::Literal(naga::Literal::U32(64)),
        span,
        block,
    );
    let c96 = append_raw_expr(
        emitter,
        naga::Expression::Literal(naga::Literal::U32(96)),
        span,
        block,
    );
    let fun = if lsb {
        naga::MathFunction::FirstTrailingBit
    } else {
        naga::MathFunction::FirstLeadingBit
    };
    let w0 = emitter.append_expr(
        naga::Expression::AccessIndex {
            base: ballot,
            index: 0,
        },
        span,
    );
    let w1 = emitter.append_expr(
        naga::Expression::AccessIndex {
            base: ballot,
            index: 1,
        },
        span,
    );
    let w2 = emitter.append_expr(
        naga::Expression::AccessIndex {
            base: ballot,
            index: 2,
        },
        span,
    );
    let w3 = emitter.append_expr(
        naga::Expression::AccessIndex {
            base: ballot,
            index: 3,
        },
        span,
    );

    let f0 = emitter.append_expr(
        naga::Expression::Math {
            fun,
            arg: w0,
            arg1: None,
            arg2: None,
            arg3: None,
        },
        span,
    );
    let f1_raw = emitter.append_expr(
        naga::Expression::Math {
            fun,
            arg: w1,
            arg1: None,
            arg2: None,
            arg3: None,
        },
        span,
    );
    let f1 = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Add,
            left: f1_raw,
            right: c32,
        },
        span,
    );
    let f2_raw = emitter.append_expr(
        naga::Expression::Math {
            fun,
            arg: w2,
            arg1: None,
            arg2: None,
            arg3: None,
        },
        span,
    );
    let f2 = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Add,
            left: f2_raw,
            right: c64,
        },
        span,
    );
    let f3_raw = emitter.append_expr(
        naga::Expression::Math {
            fun,
            arg: w3,
            arg1: None,
            arg2: None,
            arg3: None,
        },
        span,
    );
    let f3 = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Add,
            left: f3_raw,
            right: c96,
        },
        span,
    );

    if lsb {
        let nz2 = emitter.append_expr(
            naga::Expression::Binary {
                op: naga::BinaryOperator::NotEqual,
                left: w2,
                right: zero,
            },
            span,
        );
        let r2 = emitter.append_expr(
            naga::Expression::Select {
                condition: nz2,
                accept: f2,
                reject: f3,
            },
            span,
        );
        let nz1 = emitter.append_expr(
            naga::Expression::Binary {
                op: naga::BinaryOperator::NotEqual,
                left: w1,
                right: zero,
            },
            span,
        );
        let r1 = emitter.append_expr(
            naga::Expression::Select {
                condition: nz1,
                accept: f1,
                reject: r2,
            },
            span,
        );
        let nz0 = emitter.append_expr(
            naga::Expression::Binary {
                op: naga::BinaryOperator::NotEqual,
                left: w0,
                right: zero,
            },
            span,
        );
        emitter.append_expr(
            naga::Expression::Select {
                condition: nz0,
                accept: f0,
                reject: r1,
            },
            span,
        )
    } else {
        let nz1 = emitter.append_expr(
            naga::Expression::Binary {
                op: naga::BinaryOperator::NotEqual,
                left: w1,
                right: zero,
            },
            span,
        );
        let r1 = emitter.append_expr(
            naga::Expression::Select {
                condition: nz1,
                accept: f1,
                reject: f0,
            },
            span,
        );
        let nz2 = emitter.append_expr(
            naga::Expression::Binary {
                op: naga::BinaryOperator::NotEqual,
                left: w2,
                right: zero,
            },
            span,
        );
        let r2 = emitter.append_expr(
            naga::Expression::Select {
                condition: nz2,
                accept: f2,
                reject: r1,
            },
            span,
        );
        let nz3 = emitter.append_expr(
            naga::Expression::Binary {
                op: naga::BinaryOperator::NotEqual,
                left: w3,
                right: zero,
            },
            span,
        );
        emitter.append_expr(
            naga::Expression::Select {
                condition: nz3,
                accept: f3,
                reject: r2,
            },
            span,
        )
    }
}

fn load_builtin_global(
    emitter: &mut FuncEmitter<'_>,
    builtin: BuiltinVar,
    span: Span,
    block: &mut naga::Block,
) -> Option<naga::Handle<naga::Expression>> {
    let sym_id = emitter.stage.globals.iter().copied().find(|&id| {
        matches!(
            emitter.stage.symbols.symbols.get(id).kind,
            SymbolKind::Builtin(b) if b == builtin
        )
    })?;
    let gv = *emitter.mod_ctx.global_map.get(&sym_id)?;
    let ptr = append_raw_expr(emitter, naga::Expression::GlobalVariable(gv), span, block);
    Some(emitter.append_expr(naga::Expression::Load { pointer: ptr }, span))
}

fn emit_frexp_call(
    emitter: &mut FuncEmitter<'_>,
    args: &[HirExprId],
    ret_ty: TypeId,
    span: Span,
    block: &mut naga::Block,
) -> naga::Handle<naga::Expression> {
    let (Some(&x_id), Some(&exp_id)) = (args.first(), args.get(1)) else {
        push_emit_error(
            emitter,
            span,
            format!("frexp requires 2 arguments, got {}", args.len()),
        );
        return emit_error_placeholder(emitter, ret_ty, span, block);
    };
    let x_ty = emitter.stage.exprs.get(x_id).ty;
    let x = emitter.emit_rvalue(x_id, block);
    let size = emitter.stage.types.get(x_ty).vec_size().map(emit_vec_size);
    let scalar = match emitter.stage.types.get(x_ty).scalar() {
        Some(s @ (ScalarTy::F32 | ScalarTy::F64)) => emit_scalar(s),
        _ => {
            push_emit_error(emitter, span, "frexp requires float or double operand");
            return emit_error_placeholder(emitter, ret_ty, span, block);
        }
    };
    let _ = emitter
        .mod_ctx
        .module
        .generate_predeclared_type(naga::PredeclaredType::FrexpResult { size, scalar });
    let res = emitter.append_expr(
        naga::Expression::Math {
            fun: naga::MathFunction::Frexp,
            arg: x,
            arg1: None,
            arg2: None,
            arg3: None,
        },
        span,
    );
    let fract = emitter.append_expr(
        naga::Expression::AccessIndex {
            base: res,
            index: 0,
        },
        span,
    );
    let exp = emitter.append_expr(
        naga::Expression::AccessIndex {
            base: res,
            index: 1,
        },
        span,
    );
    let expected_exp_ty = match emitter.stage.types.get(x_ty) {
        Type::Vector { size, .. } => Type::Vector {
            scalar: ScalarTy::I32,
            size: *size,
        },
        _ => Type::Scalar(ScalarTy::I32),
    };
    store_out_arg(emitter, exp_id, &expected_exp_ty, exp, span, block);
    fract
}

fn emit_uadd_carry(
    emitter: &mut FuncEmitter<'_>,
    args: &[HirExprId],
    ret_ty: TypeId,
    span: Span,
    block: &mut naga::Block,
) -> naga::Handle<naga::Expression> {
    let (Some(&x_id), Some(&y_id), Some(&carry_id)) = (args.first(), args.get(1), args.get(2))
    else {
        push_emit_error(
            emitter,
            span,
            format!("uaddCarry requires 3 arguments, got {}", args.len()),
        );
        return emit_error_placeholder(emitter, ret_ty, span, block);
    };
    let vec_sz = emitter
        .stage
        .types
        .get(ret_ty)
        .vec_size()
        .map(emit_vec_size);
    let x = emitter.emit_rvalue(x_id, block);
    let y = emitter.emit_rvalue(y_id, block);
    let sum = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Add,
            left: x,
            right: y,
        },
        span,
    );
    let overflow = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Less,
            left: sum,
            right: x,
        },
        span,
    );
    let carry =
        emitter.convert_scalar_or_vec(overflow, ScalarTy::Bool, ScalarTy::U32, vec_sz, span);
    let expected_ty = emitter.stage.types.get(ret_ty).clone();
    store_out_arg(emitter, carry_id, &expected_ty, carry, span, block);
    sum
}

fn emit_usub_borrow(
    emitter: &mut FuncEmitter<'_>,
    args: &[HirExprId],
    ret_ty: TypeId,
    span: Span,
    block: &mut naga::Block,
) -> naga::Handle<naga::Expression> {
    let (Some(&x_id), Some(&y_id), Some(&borrow_id)) = (args.first(), args.get(1), args.get(2))
    else {
        push_emit_error(
            emitter,
            span,
            format!("usubBorrow requires 3 arguments, got {}", args.len()),
        );
        return emit_error_placeholder(emitter, ret_ty, span, block);
    };
    let vec_sz = emitter
        .stage
        .types
        .get(ret_ty)
        .vec_size()
        .map(emit_vec_size);
    let x = emitter.emit_rvalue(x_id, block);
    let y = emitter.emit_rvalue(y_id, block);
    let diff = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Subtract,
            left: x,
            right: y,
        },
        span,
    );
    let underflow = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Less,
            left: x,
            right: y,
        },
        span,
    );
    let borrow =
        emitter.convert_scalar_or_vec(underflow, ScalarTy::Bool, ScalarTy::U32, vec_sz, span);
    let expected_ty = emitter.stage.types.get(ret_ty).clone();
    store_out_arg(emitter, borrow_id, &expected_ty, borrow, span, block);
    diff
}

fn emit_mul_extended(
    emitter: &mut FuncEmitter<'_>,
    args: &[HirExprId],
    signed: bool,
    span: Span,
    block: &mut naga::Block,
) {
    let (Some(&x_id), Some(&y_id), Some(&msb_id), Some(&lsb_id)) =
        (args.first(), args.get(1), args.get(2), args.get(3))
    else {
        let name = if signed {
            "imulExtended"
        } else {
            "umulExtended"
        };
        push_emit_error(
            emitter,
            span,
            format!("{name} requires 4 arguments, got {}", args.len()),
        );
        return;
    };
    let x_ty = emitter.stage.exprs.get(x_id).ty;
    let vec_sz = emitter.stage.types.get(x_ty).vec_size().map(emit_vec_size);
    let x_raw = emitter.emit_rvalue(x_id, block);
    let y_raw = emitter.emit_rvalue(y_id, block);

    let (xu, yu) = if signed {
        let a = emitter.append_expr(
            naga::Expression::As {
                expr: x_raw,
                kind: naga::ScalarKind::Uint,
                convert: None,
            },
            span,
        );
        let b = emitter.append_expr(
            naga::Expression::As {
                expr: y_raw,
                kind: naga::ScalarKind::Uint,
                convert: None,
            },
            span,
        );
        (a, b)
    } else {
        (x_raw, y_raw)
    };

    let mask16_s = emitter.emit_scalar_literal(ScalarTy::U32, 0xFFFF, span);
    let mask16 = emitter.splat_if_vec(mask16_s, vec_sz, span);
    let shift16_s = emitter.emit_scalar_literal(ScalarTy::U32, 16, span);
    let shift16 = emitter.splat_if_vec(shift16_s, vec_sz, span);

    let x0 = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::And,
            left: xu,
            right: mask16,
        },
        span,
    );
    let x1 = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::ShiftRight,
            left: xu,
            right: shift16,
        },
        span,
    );
    let y0 = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::And,
            left: yu,
            right: mask16,
        },
        span,
    );
    let y1 = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::ShiftRight,
            left: yu,
            right: shift16,
        },
        span,
    );

    let p00 = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Multiply,
            left: x0,
            right: y0,
        },
        span,
    );
    let p01 = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Multiply,
            left: x0,
            right: y1,
        },
        span,
    );
    let p10 = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Multiply,
            left: x1,
            right: y0,
        },
        span,
    );
    let p11 = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Multiply,
            left: x1,
            right: y1,
        },
        span,
    );

    let p00_hi = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::ShiftRight,
            left: p00,
            right: shift16,
        },
        span,
    );
    let p01_lo = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::And,
            left: p01,
            right: mask16,
        },
        span,
    );
    let p10_lo = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::And,
            left: p10,
            right: mask16,
        },
        span,
    );
    let mid0 = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Add,
            left: p00_hi,
            right: p01_lo,
        },
        span,
    );
    let mid = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Add,
            left: mid0,
            right: p10_lo,
        },
        span,
    );
    let mid_hi = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::ShiftRight,
            left: mid,
            right: shift16,
        },
        span,
    );
    let p01_hi = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::ShiftRight,
            left: p01,
            right: shift16,
        },
        span,
    );
    let p10_hi = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::ShiftRight,
            left: p10,
            right: shift16,
        },
        span,
    );
    let h0 = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Add,
            left: p11,
            right: p01_hi,
        },
        span,
    );
    let h1 = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Add,
            left: h0,
            right: p10_hi,
        },
        span,
    );
    let mut msb_u = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Add,
            left: h1,
            right: mid_hi,
        },
        span,
    );
    let lsb_u = emitter.append_expr(
        naga::Expression::Binary {
            op: naga::BinaryOperator::Multiply,
            left: xu,
            right: yu,
        },
        span,
    );

    if signed {
        let zero_i_s = emitter.emit_scalar_literal(ScalarTy::I32, 0, span);
        let zero_i = emitter.splat_if_vec(zero_i_s, vec_sz, span);
        let zero_u_s = emitter.emit_scalar_literal(ScalarTy::U32, 0, span);
        let zero_u = emitter.splat_if_vec(zero_u_s, vec_sz, span);
        let x_neg = emitter.append_expr(
            naga::Expression::Binary {
                op: naga::BinaryOperator::Less,
                left: x_raw,
                right: zero_i,
            },
            span,
        );
        let y_neg = emitter.append_expr(
            naga::Expression::Binary {
                op: naga::BinaryOperator::Less,
                left: y_raw,
                right: zero_i,
            },
            span,
        );
        let adj_x = emitter.append_expr(
            naga::Expression::Select {
                condition: x_neg,
                accept: yu,
                reject: zero_u,
            },
            span,
        );
        let adj_y = emitter.append_expr(
            naga::Expression::Select {
                condition: y_neg,
                accept: xu,
                reject: zero_u,
            },
            span,
        );
        msb_u = emitter.append_expr(
            naga::Expression::Binary {
                op: naga::BinaryOperator::Subtract,
                left: msb_u,
                right: adj_x,
            },
            span,
        );
        msb_u = emitter.append_expr(
            naga::Expression::Binary {
                op: naga::BinaryOperator::Subtract,
                left: msb_u,
                right: adj_y,
            },
            span,
        );
        let msb_i = emitter.append_expr(
            naga::Expression::As {
                expr: msb_u,
                kind: naga::ScalarKind::Sint,
                convert: None,
            },
            span,
        );
        let lsb_i = emitter.append_expr(
            naga::Expression::As {
                expr: lsb_u,
                kind: naga::ScalarKind::Sint,
                convert: None,
            },
            span,
        );
        let expected_ty = emitter.stage.types.get(x_ty).clone();
        store_out_arg(emitter, msb_id, &expected_ty, msb_i, span, block);
        store_out_arg(emitter, lsb_id, &expected_ty, lsb_i, span, block);
    } else {
        let expected_ty = emitter.stage.types.get(x_ty).clone();
        store_out_arg(emitter, msb_id, &expected_ty, msb_u, span, block);
        store_out_arg(emitter, lsb_id, &expected_ty, lsb_u, span, block);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{AssignOp, MemoryQual};
    use crate::env::Environment;
    use crate::hir::{StageEntryInterface, SwitchArm};
    use crate::lower::hir_build::{prepare_image_atomic, split_hir_image_coord};
    use crate::stage::{Profile, StageKind};
    use crate::sym::{ConstValue, FunctionSig, ParamSig};
    use crate::test_util::{
        BackendCheckOpts, SPIRV_MAGIC, add_expr, add_expr_at, add_fn_at, add_global,
        add_global_with, add_stmt, add_stmt_at, add_symbol, compile_stage,
        empty_stage_with_version, make_source_map, push_compute_entry, push_fragment_entry,
        validate_all_backends,
    };
    use crate::types::{LayoutRule, StorageAccess, StructDef, StructFieldTy};

    #[test]
    fn out_and_inout_copy_in_copy_out() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        let ty_void = stage.types.intern(Type::Void);
        let ty_f32 = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let ty_vec2 = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });

        // Callee: float helper(in float a, out float b, inout float c) { a = a + 1.0; b = a; c = c + b; return c; }
        let p_a = add_symbol(
            &mut stage,
            "a",
            ty_f32,
            SymbolKind::Param { dir: ParamDir::In },
        );
        let p_b = add_symbol(
            &mut stage,
            "b",
            ty_f32,
            SymbolKind::Param { dir: ParamDir::Out },
        );
        let p_c = add_symbol(
            &mut stage,
            "c",
            ty_f32,
            SymbolKind::Param {
                dir: ParamDir::InOut,
            },
        );
        let e_a = add_expr(&mut stage, HirExprKind::Symbol(p_a), ty_f32);
        let e_one = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(1.0)), ty_f32);
        let e_a_plus_1 = add_expr(
            &mut stage,
            HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: e_a,
                rhs: e_one,
            },
            ty_f32,
        );
        let e_assign_a = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: e_a,
                rhs: e_a_plus_1,
            },
            ty_f32,
        );
        let s1 = add_stmt(&mut stage, HirStmtKind::Expr(e_assign_a));
        let e_b = add_expr(&mut stage, HirExprKind::Symbol(p_b), ty_f32);
        let e_assign_b = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: e_b,
                rhs: e_a,
            },
            ty_f32,
        );
        let s2 = add_stmt(&mut stage, HirStmtKind::Expr(e_assign_b));
        let e_c = add_expr(&mut stage, HirExprKind::Symbol(p_c), ty_f32);
        let e_c_plus_b = add_expr(
            &mut stage,
            HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: e_c,
                rhs: e_b,
            },
            ty_f32,
        );
        let e_assign_c = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: e_c,
                rhs: e_c_plus_b,
            },
            ty_f32,
        );
        let s3 = add_stmt(&mut stage, HirStmtKind::Expr(e_assign_c));
        let s4 = add_stmt(&mut stage, HirStmtKind::Return(Some(e_c)));
        let helper_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "helper".to_string(),
            ret_ty: ty_f32,
            params: vec![
                ParamSig {
                    name: Some("a".to_string()),
                    ty: ty_f32,
                    dir: ParamDir::In,
                    memory: MemoryQual::default(),
                    symbol: Some(p_a),
                },
                ParamSig {
                    name: Some("b".to_string()),
                    ty: ty_f32,
                    dir: ParamDir::Out,
                    memory: MemoryQual::default(),
                    symbol: Some(p_b),
                },
                ParamSig {
                    name: Some("c".to_string()),
                    ty: ty_f32,
                    dir: ParamDir::InOut,
                    memory: MemoryQual::default(),
                    symbol: Some(p_c),
                },
            ],
            has_body: true,
            span: Span::SYNTHETIC,
        });
        let helper_id = stage.functions.alloc(HirFunction {
            name: "helper".to_string(),
            sig: helper_sig,
            params: vec![p_a, p_b, p_c],
            ret_ty: ty_f32,
            body: vec![s1, s2, s3, s4],
            span: Span::SYNTHETIC,
            reachable: true,
            writes_storage: false,
        });

        // Forwarder: float forwarder(in float x, out float o, inout float io) { return helper(x, o, io); }
        // Exercises direct FunctionArgument pointer forwarding with zero emitter-side temp copies.
        let p_x = add_symbol(
            &mut stage,
            "x",
            ty_f32,
            SymbolKind::Param { dir: ParamDir::In },
        );
        let p_o = add_symbol(
            &mut stage,
            "o",
            ty_f32,
            SymbolKind::Param { dir: ParamDir::Out },
        );
        let p_io = add_symbol(
            &mut stage,
            "io",
            ty_f32,
            SymbolKind::Param {
                dir: ParamDir::InOut,
            },
        );
        let e_px = add_expr(&mut stage, HirExprKind::Symbol(p_x), ty_f32);
        let e_po = add_expr(&mut stage, HirExprKind::Symbol(p_o), ty_f32);
        let e_pio = add_expr(&mut stage, HirExprKind::Symbol(p_io), ty_f32);
        let e_fwd_call = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(helper_id),
                args: vec![e_px, e_po, e_pio],
            },
            ty_f32,
        );
        let s_fwd_ret = add_stmt(&mut stage, HirStmtKind::Return(Some(e_fwd_call)));
        let fwd_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "forwarder".to_string(),
            ret_ty: ty_f32,
            params: vec![
                ParamSig {
                    name: Some("x".to_string()),
                    ty: ty_f32,
                    dir: ParamDir::In,
                    memory: MemoryQual::default(),
                    symbol: Some(p_x),
                },
                ParamSig {
                    name: Some("o".to_string()),
                    ty: ty_f32,
                    dir: ParamDir::Out,
                    memory: MemoryQual::default(),
                    symbol: Some(p_o),
                },
                ParamSig {
                    name: Some("io".to_string()),
                    ty: ty_f32,
                    dir: ParamDir::InOut,
                    memory: MemoryQual::default(),
                    symbol: Some(p_io),
                },
            ],
            has_body: true,
            span: Span::SYNTHETIC,
        });
        let fwd_id = stage.functions.alloc(HirFunction {
            name: "forwarder".to_string(),
            sig: fwd_sig,
            params: vec![p_x, p_o, p_io],
            ret_ty: ty_f32,
            body: vec![s_fwd_ret],
            span: Span::SYNTHETIC,
            reachable: true,
            writes_storage: false,
        });

        // Caller (lowered by sema):
        //   vec2 v = vec2(2.0, 3.0);
        //   float tmp_b;
        //   float tmp_c = v.y;
        //   float r = forwarder(1.0, tmp_b, tmp_c);
        //   v.x = tmp_b;
        //   v.y = tmp_c;
        let sym_v = add_symbol(&mut stage, "v", ty_vec2, SymbolKind::Local);
        let e_two = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(2.0)), ty_f32);
        let e_three = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(3.0)), ty_f32);
        let e_v_init = add_expr(
            &mut stage,
            HirExprKind::Compose {
                ty: ty_vec2,
                components: vec![e_two, e_three],
            },
            ty_vec2,
        );
        let s_decl_v = add_stmt(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: sym_v,
                init: Some(e_v_init),
            },
        );
        let e_v = add_expr(&mut stage, HirExprKind::Symbol(sym_v), ty_vec2);
        let e_vx = add_expr(
            &mut stage,
            HirExprKind::Swizzle {
                base: e_v,
                indices: [0, 0, 0, 0],
                len: 1,
            },
            ty_f32,
        );
        let e_vy = add_expr(
            &mut stage,
            HirExprKind::Swizzle {
                base: e_v,
                indices: [1, 0, 0, 0],
                len: 1,
            },
            ty_f32,
        );
        let sym_tmp_b = add_symbol(&mut stage, "tmp_b", ty_f32, SymbolKind::Local);
        let sym_tmp_c = add_symbol(&mut stage, "tmp_c", ty_f32, SymbolKind::Local);
        let s_decl_tmp_b = add_stmt(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: sym_tmp_b,
                init: None,
            },
        );
        let s_decl_tmp_c = add_stmt(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: sym_tmp_c,
                init: Some(e_vy),
            },
        );
        let e_tmp_b = add_expr(&mut stage, HirExprKind::Symbol(sym_tmp_b), ty_f32);
        let e_tmp_c = add_expr(&mut stage, HirExprKind::Symbol(sym_tmp_c), ty_f32);
        let e_call = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(fwd_id),
                args: vec![e_one, e_tmp_b, e_tmp_c],
            },
            ty_f32,
        );
        let sym_r = add_symbol(&mut stage, "r", ty_f32, SymbolKind::Local);
        let s_decl_r = add_stmt(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: sym_r,
                init: Some(e_call),
            },
        );
        let e_copy_b = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: e_vx,
                rhs: e_tmp_b,
            },
            ty_f32,
        );
        let s_copy_b = add_stmt(&mut stage, HirStmtKind::Expr(e_copy_b));
        let e_copy_c = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: e_vy,
                rhs: e_tmp_c,
            },
            ty_f32,
        );
        let s_copy_c = add_stmt(&mut stage, HirStmtKind::Expr(e_copy_c));
        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span: Span::SYNTHETIC,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![
                s_decl_v,
                s_decl_tmp_b,
                s_decl_tmp_c,
                s_decl_r,
                s_copy_b,
                s_copy_c,
            ],
            span: Span::SYNTHETIC,
            reachable: true,
            writes_storage: false,
        };

        let mut mod_ctx = ModuleContext::new();
        let mut diags = DiagnosticBag::new(32);
        let helper_naga = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            stage.functions.get(helper_id),
            &Limits::default(),
            &mut diags,
        );
        let helper_handle = mod_ctx
            .module
            .functions
            .append(helper_naga, naga::Span::UNDEFINED);
        mod_ctx.func_map.insert(helper_id, helper_handle);

        let fwd_naga = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            stage.functions.get(fwd_id),
            &Limits::default(),
            &mut diags,
        );
        assert!(
            fwd_naga.local_variables.iter().all(|(_, lv)| !lv
                .name
                .as_deref()
                .unwrap_or("")
                .starts_with("_tmp_")),
            "forwarder should pass FunctionArgument pointers directly without _tmp_ locals"
        );
        let fwd_handle = mod_ctx
            .module
            .functions
            .append(fwd_naga, naga::Span::UNDEFINED);
        mod_ctx.func_map.insert(fwd_id, fwd_handle);

        let main_naga = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );
        assert!(
            !diags.has_errors(),
            "unexpected diags: {:?}",
            diags.as_slice()
        );
        assert!(
            main_naga.local_variables.iter().all(|(_, lv)| !lv
                .name
                .as_deref()
                .unwrap_or("")
                .starts_with("_tmp_")),
            "main should pass local pointers directly without _tmp_ locals"
        );
        push_compute_entry(&mut mod_ctx.module, main_naga);

        validate_all_backends(&mod_ctx.module, BackendCheckOpts::default());
    }

    #[test]
    fn switch_normalization_adds_default_and_handles_fallthrough() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        let ty_void = stage.types.intern(Type::Void);
        let ty_i32 = stage.types.intern(Type::Scalar(ScalarTy::I32));

        let sym_x = add_symbol(&mut stage, "x", ty_i32, SymbolKind::Local);
        let e_zero = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(0)), ty_i32);
        let e_five = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(5)), ty_i32);
        let e_x = add_expr(&mut stage, HirExprKind::Symbol(sym_x), ty_i32);
        let s_decl = add_stmt(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: sym_x,
                init: Some(e_zero),
            },
        );
        let e_set_x = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: e_x,
                rhs: e_five,
            },
            ty_i32,
        );
        let s_set_x = add_stmt(&mut stage, HirStmtKind::Expr(e_set_x));
        let s_break = add_stmt(&mut stage, HirStmtKind::Break);

        let s_switch = add_stmt(
            &mut stage,
            HirStmtKind::Switch {
                selector: e_x,
                arms: vec![
                    SwitchArm {
                        value: SwitchCaseValue::I32(0),
                        body: Vec::new(),
                        fall_through: true,
                        span: Span::SYNTHETIC,
                    },
                    SwitchArm {
                        value: SwitchCaseValue::I32(1),
                        body: vec![s_set_x, s_break],
                        fall_through: true,
                        span: Span::SYNTHETIC,
                    },
                    SwitchArm {
                        value: SwitchCaseValue::I32(1),
                        body: Vec::new(),
                        fall_through: true,
                        span: Span::SYNTHETIC,
                    },
                ],
            },
        );

        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span: Span::SYNTHETIC,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s_decl, s_switch],
            span: Span::SYNTHETIC,
            reachable: true,
            writes_storage: false,
        };

        let mut mod_ctx = ModuleContext::new();
        let mut diags = DiagnosticBag::new(32);
        let main_naga = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );
        assert_eq!(diags.as_slice().len(), 1);
        assert!(
            diags.as_slice()[0]
                .message
                .contains("duplicate switch case label 1")
        );
        let has_default = main_naga.body.iter().any(|stmt| {
            matches!(
                stmt,
                naga::Statement::Switch { cases, .. }
                    if cases.iter().any(|c| c.value == naga::SwitchValue::Default)
                        && cases.last().is_some_and(|c| !c.fall_through)
            )
        });
        assert!(has_default);

        push_compute_entry(&mut mod_ctx.module, main_naga);
        validate_all_backends(&mod_ctx.module, BackendCheckOpts::default());
    }

    #[test]
    fn loops_for_while_and_post_test_do_while() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        let ty_void = stage.types.intern(Type::Void);
        let ty_i32 = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let ty_bool = stage.types.intern(Type::Scalar(ScalarTy::Bool));

        let sym_i = add_symbol(&mut stage, "i", ty_i32, SymbolKind::Local);
        let e_zero = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(0)), ty_i32);
        let e_one = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(1)), ty_i32);
        let e_four = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(4)), ty_i32);
        let e_i = add_expr(&mut stage, HirExprKind::Symbol(sym_i), ty_i32);
        let e_cond = add_expr(
            &mut stage,
            HirExprKind::Binary {
                op: BinaryOp::Lt,
                lhs: e_i,
                rhs: e_four,
            },
            ty_bool,
        );
        let e_inc = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::AddAssign,
                lhs: e_i,
                rhs: e_one,
            },
            ty_i32,
        );
        let s_init = add_stmt(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: sym_i,
                init: Some(e_zero),
            },
        );
        let s_step = add_stmt(&mut stage, HirStmtKind::Expr(e_inc));
        let s_for = add_stmt(
            &mut stage,
            HirStmtKind::Loop {
                init: vec![s_init],
                cond: Some(e_cond),
                post_test: false,
                body: Vec::new(),
                continuing: vec![s_step],
            },
        );
        let s_do = add_stmt(
            &mut stage,
            HirStmtKind::Loop {
                init: Vec::new(),
                cond: Some(e_cond),
                post_test: true,
                body: vec![s_step],
                continuing: Vec::new(),
            },
        );

        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span: Span::SYNTHETIC,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s_for, s_do],
            span: Span::SYNTHETIC,
            reachable: true,
            writes_storage: false,
        };

        let mut mod_ctx = ModuleContext::new();
        let mut diags = DiagnosticBag::new(32);
        let main_naga = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );
        assert!(
            !diags.has_errors(),
            "unexpected diags: {:?}",
            diags.as_slice()
        );
        let has_break_if = main_naga.body.iter().any(|stmt| {
            matches!(
                stmt,
                naga::Statement::Loop {
                    break_if: Some(_),
                    ..
                }
            )
        });
        assert!(has_break_if);

        push_compute_entry(&mut mod_ctx.module, main_naga);
        validate_all_backends(&mod_ctx.module, BackendCheckOpts::default());
    }

    #[test]
    fn post_terminator_pruning_and_non_void_fallthrough() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        let ty_void = stage.types.intern(Type::Void);
        let ty_f32 = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let ty_bool = stage.types.intern(Type::Scalar(ScalarTy::Bool));

        let e_true = add_expr(
            &mut stage,
            HirExprKind::Const(ConstValue::Bool(true)),
            ty_bool,
        );
        let e_one = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(1.0)), ty_f32);
        let s_ret = add_stmt(&mut stage, HirStmtKind::Return(Some(e_one)));
        let s_dead = add_stmt(&mut stage, HirStmtKind::Expr(e_one));
        let s_if = add_stmt(
            &mut stage,
            HirStmtKind::If {
                cond: e_true,
                then_body: vec![s_ret, s_dead],
                else_body: Vec::new(),
            },
        );

        let helper_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "fallthrough_fn".to_string(),
            ret_ty: ty_f32,
            params: Vec::new(),
            has_body: true,
            span: Span::SYNTHETIC,
        });
        let helper_id = stage.functions.alloc(HirFunction {
            name: "fallthrough_fn".to_string(),
            sig: helper_sig,
            params: Vec::new(),
            ret_ty: ty_f32,
            body: vec![s_if],
            span: Span::SYNTHETIC,
            reachable: true,
            writes_storage: false,
        });

        let e_call = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(helper_id),
                args: Vec::new(),
            },
            ty_f32,
        );
        let s_call = add_stmt(&mut stage, HirStmtKind::Expr(e_call));
        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span: Span::SYNTHETIC,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s_call],
            span: Span::SYNTHETIC,
            reachable: true,
            writes_storage: false,
        };

        let mut mod_ctx = ModuleContext::new();
        let mut diags = DiagnosticBag::new(32);
        let helper_naga = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            stage.functions.get(helper_id),
            &Limits::default(),
            &mut diags,
        );
        assert!(matches!(
            helper_naga.body.last(),
            Some(naga::Statement::Return { value: Some(_) })
        ));
        let helper_handle = mod_ctx
            .module
            .functions
            .append(helper_naga, naga::Span::UNDEFINED);
        mod_ctx.func_map.insert(helper_id, helper_handle);

        let main_naga = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );
        assert!(
            !diags.has_errors(),
            "unexpected diags: {:?}",
            diags.as_slice()
        );
        push_compute_entry(&mut mod_ctx.module, main_naga);

        validate_all_backends(&mod_ctx.module, BackendCheckOpts::default());
    }

    #[test]
    fn buffer_atomics_and_comp_swap() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        let ty_void = stage.types.intern(Type::Void);
        let ty_u32 = stage.types.intern(Type::Scalar(ScalarTy::U32));
        let ty_atomic_u32 = stage.types.intern(Type::Atomic(ScalarTy::U32));
        let ty_ssbo = stage.types.intern(Type::Struct(StructDef {
            name: Some("CounterBlock".to_string()),
            fields: vec![StructFieldTy {
                name: "counter".to_string(),
                ty: ty_atomic_u32,
                offset: Some(0),
                matrix_stride: None,
                row_major: false,
                interp: None,
                sampling: None,
                location: None,
                component: None,
                is_atomic: true,
            }],
            layout: Some(LayoutRule::Std430),
            size: 4,
            align: 4,
            is_interface_block: true,
        }));

        let sym_buf = add_global_with(
            &mut stage,
            "buf",
            ty_ssbo,
            SymbolKind::StorageBlock {
                block_name: "CounterBlock".to_string(),
            },
            Some((0, 0)),
            MemoryQual::default(),
            Span::SYNTHETIC,
        );

        let e_buf = add_expr(&mut stage, HirExprKind::Symbol(sym_buf), ty_ssbo);
        let e_field = add_expr(
            &mut stage,
            HirExprKind::Field {
                base: e_buf,
                field_index: 0,
            },
            ty_atomic_u32,
        );
        let e_one = add_expr(&mut stage, HirExprKind::Const(ConstValue::U32(1)), ty_u32);
        let e_two = add_expr(&mut stage, HirExprKind::Const(ConstValue::U32(2)), ty_u32);
        let e_add = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![e_field, e_one],
            },
            ty_u32,
        );
        let e_cas = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicCompSwap),
                args: vec![e_field, e_add, e_two],
            },
            ty_u32,
        );
        let sym_old = add_symbol(&mut stage, "old_val", ty_u32, SymbolKind::Local);
        let s_decl = add_stmt(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: sym_old,
                init: Some(e_cas),
            },
        );

        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span: Span::SYNTHETIC,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s_decl],
            span: Span::SYNTHETIC,
            reachable: true,
            writes_storage: true,
        };

        let mut mod_ctx = ModuleContext::new();
        mod_ctx.emit_globals(&stage, &StageEntryInterface::default());
        let mut diags = DiagnosticBag::new(32);
        let main_naga = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );
        assert!(
            !diags.has_errors(),
            "unexpected diags: {:?}",
            diags.as_slice()
        );
        push_compute_entry(&mut mod_ctx.module, main_naga);

        validate_all_backends(&mod_ctx.module, BackendCheckOpts::default());
    }

    #[test]
    fn image_store_and_image_atomic() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        let ty_void = stage.types.intern(Type::Void);
        let ty_i32 = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let ty_u32 = stage.types.intern(Type::Scalar(ScalarTy::U32));
        let ty_ivec3 = stage.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Three,
        });
        let ty_uvec4 = stage.types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Four,
        });
        let ty_img = stage.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: true,
            multisampled: false,
            kind: SampledKind::Uint,
            format: ImageFormat::R32ui,
            access: StorageAccess::ATOMIC,
        });

        let sym_img = add_global_with(
            &mut stage,
            "img",
            ty_img,
            SymbolKind::StorageImage,
            Some((0, 0)),
            MemoryQual::default(),
            Span::SYNTHETIC,
        );

        let e_img = add_expr(&mut stage, HirExprKind::Symbol(sym_img), ty_img);
        let e_zero_i = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(0)), ty_i32);
        let e_coord = add_expr(
            &mut stage,
            HirExprKind::Compose {
                ty: ty_ivec3,
                components: vec![e_zero_i, e_zero_i, e_zero_i],
            },
            ty_ivec3,
        );
        let e_one_u = add_expr(&mut stage, HirExprKind::Const(ConstValue::U32(1)), ty_u32);
        let e_texel = add_expr(
            &mut stage,
            HirExprKind::Compose {
                ty: ty_uvec4,
                components: vec![e_one_u, e_one_u, e_one_u, e_one_u],
            },
            ty_uvec4,
        );

        let (position, layer) = split_hir_image_coord(&mut stage, ty_img, e_coord, Span::SYNTHETIC)
            .expect("valid arrayed image coordinate");
        let s_store = add_stmt(
            &mut stage,
            HirStmtKind::ImageStore {
                image: e_img,
                coord: position,
                array_index: layer,
                value: e_texel,
            },
        );
        let atomic_kind = prepare_image_atomic(
            &mut stage,
            BuiltinFn::ImageAtomicAdd,
            &[e_img, e_coord, e_one_u],
            Span::SYNTHETIC,
        )
        .expect("valid image atomic operands");
        let e_img_atomic = add_expr(&mut stage, atomic_kind, ty_u32);
        let s_atomic = add_stmt(&mut stage, HirStmtKind::Expr(e_img_atomic));

        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span: Span::SYNTHETIC,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s_store, s_atomic],
            span: Span::SYNTHETIC,
            reachable: true,
            writes_storage: true,
        };

        let mut mod_ctx = ModuleContext::new();
        mod_ctx.emit_globals(&stage, &StageEntryInterface::default());
        let mut diags = DiagnosticBag::new(32);
        let main_naga = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );
        assert!(
            !diags.has_errors(),
            "unexpected diags: {:?}",
            diags.as_slice()
        );
        assert!(main_naga.body.iter().any(|stmt| matches!(
            stmt,
            naga::Statement::ImageStore {
                array_index: Some(_),
                ..
            }
        )));
        push_compute_entry(&mut mod_ctx.module, main_naga);

        validate_all_backends(
            &mod_ctx.module,
            BackendCheckOpts::with_capabilities(naga::valid::Capabilities::TEXTURE_ATOMIC),
        );
    }

    #[test]
    fn arrayed_image_store_missing_layer_is_a_located_error() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        stage.source_map = make_source_map("store.comp", &[(0, 64, 7, 2)]);
        let span = Span::new(4, 16);
        let ty_void = stage.types.intern(Type::Void);
        let ty_position = stage.types.vec(ScalarTy::I32, VecSize::Two);
        let ty_texel = stage.types.vec(ScalarTy::U32, VecSize::Four);
        let ty_img = stage.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: true,
            multisampled: false,
            kind: SampledKind::Uint,
            format: ImageFormat::R32ui,
            access: StorageAccess::WRITE_ONLY,
        });
        let symbol = add_global_with(
            &mut stage,
            "img",
            ty_img,
            SymbolKind::StorageImage,
            Some((0, 0)),
            MemoryQual::default(),
            span,
        );
        let image = add_expr(&mut stage, HirExprKind::Symbol(symbol), ty_img);
        let coord = add_expr(&mut stage, HirExprKind::ZeroValue, ty_position);
        let value = add_expr(&mut stage, HirExprKind::ZeroValue, ty_texel);
        let store = add_stmt_at(
            &mut stage,
            HirStmtKind::ImageStore {
                image,
                coord,
                array_index: None,
                value,
            },
            span,
        );
        let main_id = add_fn_at(
            &mut stage,
            "main",
            Vec::new(),
            ty_void,
            vec![store],
            true,
            span,
        );
        let mut mod_ctx = ModuleContext::new();
        mod_ctx.emit_globals(&stage, &StageEntryInterface::default());
        let mut diags = DiagnosticBag::new(16);
        let func = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            stage.functions.get(main_id),
            &Limits::default(),
            &mut diags,
        );

        assert!(
            !func
                .body
                .iter()
                .any(|stmt| matches!(stmt, naga::Statement::ImageStore { .. }))
        );
        let [diag] = diags.as_slice() else {
            panic!("expected one error, got {:?}", diags.as_slice());
        };
        assert_eq!(diag.code, DiagCode::InternalError);
        assert!(diag.message.contains("array layer"));
        assert_eq!(diag.file, "store.comp");
        assert_eq!(diag.line, 7);
        assert_eq!(diag.column, 6);
        assert_eq!(diag.span, Some(span));
    }

    #[test]
    fn subgroup_ops_and_barriers() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        let ty_void = stage.types.intern(Type::Void);
        let ty_bool = stage.types.intern(Type::Scalar(ScalarTy::Bool));
        let ty_u32 = stage.types.intern(Type::Scalar(ScalarTy::U32));
        let ty_uvec4 = stage.types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Four,
        });

        let s_barrier = add_stmt(
            &mut stage,
            HirStmtKind::Barrier(BarrierMask {
                execution_workgroup: true,
                memory_workgroup: true,
                memory_storage: false,
                memory_texture: false,
                execution_subgroup: false,
            }),
        );
        let e_true = add_expr(
            &mut stage,
            HirExprKind::Const(ConstValue::Bool(true)),
            ty_bool,
        );
        let e_one = add_expr(&mut stage, HirExprKind::Const(ConstValue::U32(1)), ty_u32);
        let e_ballot = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::SubgroupBallot),
                args: vec![e_true],
            },
            ty_uvec4,
        );
        let e_count = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::SubgroupBallotBitCount),
                args: vec![e_ballot],
            },
            ty_u32,
        );
        let e_sum = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::SubgroupAdd),
                args: vec![e_count],
            },
            ty_u32,
        );
        let e_swapped = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::SubgroupQuadSwapHorizontal),
                args: vec![e_sum],
            },
            ty_u32,
        );
        let e_elect = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::SubgroupElect),
                args: Vec::new(),
            },
            ty_bool,
        );
        let e_all_eq = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::SubgroupAllEqual),
                args: vec![e_one],
            },
            ty_bool,
        );

        let sym_out = add_symbol(&mut stage, "res", ty_u32, SymbolKind::Local);
        let sym_flag = add_symbol(&mut stage, "flag", ty_bool, SymbolKind::Local);
        let s1 = add_stmt(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: sym_out,
                init: Some(e_swapped),
            },
        );
        let s2 = add_stmt(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: sym_flag,
                init: Some(e_elect),
            },
        );
        let s3 = add_stmt(&mut stage, HirStmtKind::Expr(e_all_eq));

        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span: Span::SYNTHETIC,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s_barrier, s1, s2, s3],
            span: Span::SYNTHETIC,
            reachable: true,
            writes_storage: false,
        };

        let mut mod_ctx = ModuleContext::new();
        let mut diags = DiagnosticBag::new(32);
        let main_naga = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );
        assert!(
            !diags.has_errors(),
            "unexpected diags: {:?}",
            diags.as_slice()
        );
        push_compute_entry(&mut mod_ctx.module, main_naga);

        validate_all_backends(
            &mod_ctx.module,
            BackendCheckOpts::with_capabilities(naga::valid::Capabilities::SUBGROUP),
        );
    }

    #[test]
    fn error_on_unhandled_pure_builtin_and_unsupported_interpolation() {
        let mut stage = empty_stage_with_version(StageKind::Fragment, 450, Profile::Core);
        stage.source_map = make_source_map("test.fsh", &[(0, 64, 12, 5)]);
        let span = Span::new(4, 16);
        let ty_void = stage.types.intern(Type::Void);
        let ty_f32 = stage.types.intern(Type::Scalar(ScalarTy::F32));

        let e_val = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::F32(1.0)),
            ty_f32,
            span,
        );
        let e_unhandled = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Inverse),
                args: vec![e_val],
            },
            ty_f32,
            span,
        );
        let e_interp = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::InterpolateAtCentroid),
                args: vec![e_val],
            },
            ty_f32,
            span,
        );
        let s1 = add_stmt_at(&mut stage, HirStmtKind::Expr(e_unhandled), span);
        let s2 = add_stmt_at(&mut stage, HirStmtKind::Expr(e_interp), span);
        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s1, s2],
            span,
            reachable: true,
            writes_storage: false,
        };

        let mut mod_ctx = ModuleContext::new();
        let mut diags = DiagnosticBag::new(32);
        let _ = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );

        assert!(diags.has_errors());
        let items = diags.as_slice();
        assert_eq!(items.len(), 2);
        assert!(items[0].message.contains("Inverse"));
        assert_eq!(items[0].code, DiagCode::InternalError);
        assert_eq!(items[0].file, "test.fsh");
        assert_eq!(items[0].line, 12);
        assert_eq!(items[0].column, 9);
        assert!(items[1].message.contains("InterpolateAtCentroid"));
        assert_eq!(items[1].code, DiagCode::UnsupportedFeature);
        assert_eq!(items[1].line, 12);
        assert_eq!(items[1].column, 9);
    }

    #[test]
    fn error_on_unlowered_geometry_stmt() {
        let mut stage = empty_stage_with_version(StageKind::Geometry, 450, Profile::Core);
        stage.source_map = make_source_map("geom.gsh", &[(0, 64, 27, 1)]);
        let span = Span::new(4, 16);
        let ty_void = stage.types.intern(Type::Void);

        let s_emit = add_stmt_at(&mut stage, HirStmtKind::EmitVertex { stream: 0 }, span);
        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s_emit],
            span,
            reachable: true,
            writes_storage: false,
        };

        let mut mod_ctx = ModuleContext::new();
        let mut diags = DiagnosticBag::new(32);
        let _ = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );

        assert!(diags.has_errors());
        let items = diags.as_slice();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].code, DiagCode::InternalError);
        assert!(items[0].message.contains("EmitVertex"));
        assert_eq!(items[0].file, "geom.gsh");
        assert_eq!(items[0].line, 27);
        assert_eq!(items[0].column, 5);
    }

    #[test]
    fn error_on_invalid_atomic_target_and_image_atomic_result() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        stage.source_map = make_source_map("atomic.csh", &[(0, 64, 42, 3)]);
        let span = Span::new(4, 16);
        let ty_void = stage.types.intern(Type::Void);
        let ty_u32 = stage.types.intern(Type::Scalar(ScalarTy::U32));
        let ty_i32 = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let ty_ivec2 = stage.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });
        let ty_img = stage.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Uint,
            format: ImageFormat::R32ui,
            access: StorageAccess::ATOMIC,
        });

        let sym_img = add_global_with(
            &mut stage,
            "img",
            ty_img,
            SymbolKind::StorageImage,
            Some((0, 0)),
            MemoryQual::default(),
            Span::SYNTHETIC,
        );

        let e_one = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::U32(1)),
            ty_u32,
            span,
        );
        let e_bad_atomic = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![e_one, e_one],
            },
            ty_u32,
            span,
        );
        let e_img = add_expr_at(&mut stage, HirExprKind::Symbol(sym_img), ty_img, span);
        let e_zero_i = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::I32(0)),
            ty_i32,
            span,
        );
        let e_coord = add_expr_at(
            &mut stage,
            HirExprKind::Compose {
                ty: ty_ivec2,
                components: vec![e_zero_i, e_zero_i],
            },
            ty_ivec2,
            span,
        );
        let atomic_kind = prepare_image_atomic(
            &mut stage,
            BuiltinFn::ImageAtomicCompSwap,
            &[e_img, e_coord, e_one, e_one],
            span,
        )
        .expect("valid image atomic operands");
        let e_img_atomic = add_expr_at(&mut stage, atomic_kind, ty_u32, span);
        let sym_r1 = add_symbol(&mut stage, "r1", ty_u32, SymbolKind::Local);
        let sym_r2 = add_symbol(&mut stage, "r2", ty_u32, SymbolKind::Local);
        let s1 = add_stmt_at(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: sym_r1,
                init: Some(e_bad_atomic),
            },
            span,
        );
        let s2 = add_stmt_at(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: sym_r2,
                init: Some(e_img_atomic),
            },
            span,
        );
        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s1, s2],
            span,
            reachable: true,
            writes_storage: true,
        };

        let mut mod_ctx = ModuleContext::new();
        mod_ctx.emit_globals(&stage, &StageEntryInterface::default());
        let mut diags = DiagnosticBag::new(32);
        let _ = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );

        assert!(diags.has_errors());
        let items = diags.as_slice();
        assert_eq!(items.len(), 2);
        assert!(items[0].message.contains("AtomicAdd"));
        assert_eq!(items[0].file, "atomic.csh");
        assert_eq!(items[0].line, 42);
        assert_eq!(items[0].column, 7);
        assert!(items[1].message.contains("compare-and-swap"));
        assert!(items[1].message.contains("imageAtomicCompSwap"));
        assert_eq!(items[1].code, DiagCode::UnsupportedFeature);
        assert_eq!(items[1].line, 42);
    }

    #[test]
    fn error_on_bare_return_in_non_void_and_duplicate_switch_case() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        stage.source_map = make_source_map("flow.csh", &[(0, 64, 8, 1)]);
        let span = Span::new(4, 16);
        let ty_i32 = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let ty_f32 = stage.types.intern(Type::Scalar(ScalarTy::F32));

        let e_sel = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::I32(1)),
            ty_i32,
            span,
        );
        let s_switch = add_stmt_at(
            &mut stage,
            HirStmtKind::Switch {
                selector: e_sel,
                arms: vec![
                    SwitchArm {
                        value: SwitchCaseValue::I32(1),
                        body: Vec::new(),
                        fall_through: false,
                        span,
                    },
                    SwitchArm {
                        value: SwitchCaseValue::I32(1),
                        body: Vec::new(),
                        fall_through: false,
                        span,
                    },
                ],
            },
            span,
        );
        let s_bare_ret = add_stmt_at(&mut stage, HirStmtKind::Return(None), span);
        let fn_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "compute_val".to_string(),
            ret_ty: ty_f32,
            params: Vec::new(),
            has_body: true,
            span,
        });
        let hir_fn = HirFunction {
            name: "compute_val".to_string(),
            sig: fn_sig,
            params: Vec::new(),
            ret_ty: ty_f32,
            body: vec![s_switch, s_bare_ret],
            span,
            reachable: true,
            writes_storage: false,
        };

        let mut mod_ctx = ModuleContext::new();
        let mut diags = DiagnosticBag::new(32);
        let _ = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &hir_fn,
            &Limits::default(),
            &mut diags,
        );

        assert!(diags.has_errors());
        let items = diags.as_slice();
        assert_eq!(items.len(), 2);
        assert!(items[0].message.contains("duplicate switch case label 1"));
        assert_eq!(items[0].file, "flow.csh");
        assert_eq!(items[0].line, 8);
        assert!(items[1].message.contains("bare return"));
        assert_eq!(items[1].line, 8);
    }

    #[test]
    fn expr_diagnostic_inside_function_body_reaches_caller() {
        let mut stage = empty_stage_with_version(StageKind::Fragment, 450, Profile::Core);
        stage.source_map = make_source_map("expr_diag.fsh", &[(0, 64, 19, 2)]);
        let span = Span::new(4, 16);
        let ty_void = stage.types.intern(Type::Void);
        let ty_f32 = stage.types.intern(Type::Scalar(ScalarTy::F32));

        let e_empty_seq = add_expr_at(&mut stage, HirExprKind::Sequence(Vec::new()), ty_f32, span);
        let sym_x = add_symbol(&mut stage, "x", ty_f32, SymbolKind::Local);
        let s_decl = add_stmt_at(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: sym_x,
                init: Some(e_empty_seq),
            },
            span,
        );
        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s_decl],
            span,
            reachable: true,
            writes_storage: false,
        };

        let mut mod_ctx = ModuleContext::new();
        let mut diags = DiagnosticBag::new(32);
        let _ = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );

        assert!(diags.has_errors());
        let items = diags.as_slice();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].severity, Severity::Error);
        assert!(items[0].message.contains("empty sequence expression"));
        assert_eq!(items[0].file, "expr_diag.fsh");
        assert_eq!(items[0].line, 19);
        assert_eq!(items[0].column, 6);
        assert_eq!(items[0].span, Some(span));
    }

    #[test]
    fn subgroup_ballot_prefix_bit_count_and_inverse_lower_via_invocation_id() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        let ty_void = stage.types.intern(Type::Void);
        let ty_bool = stage.types.intern(Type::Scalar(ScalarTy::Bool));
        let ty_u32 = stage.types.intern(Type::Scalar(ScalarTy::U32));
        let ty_uvec4 = stage.types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Four,
        });

        let _sym_lane = add_global(
            &mut stage,
            "gl_SubgroupInvocationID",
            ty_u32,
            SymbolKind::Builtin(BuiltinVar::SubgroupInvocationId),
        );

        let e_true = add_expr(
            &mut stage,
            HirExprKind::Const(ConstValue::Bool(true)),
            ty_bool,
        );
        let e_ballot = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::SubgroupBallot),
                args: vec![e_true],
            },
            ty_uvec4,
        );
        let e_inc = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::SubgroupBallotInclusiveBitCount),
                args: vec![e_ballot],
            },
            ty_u32,
        );
        let e_exc = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::SubgroupBallotExclusiveBitCount),
                args: vec![e_ballot],
            },
            ty_u32,
        );
        let e_inv = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::SubgroupInverseBallot),
                args: vec![e_ballot],
            },
            ty_bool,
        );

        let sym_inc = add_symbol(&mut stage, "inc_cnt", ty_u32, SymbolKind::Local);
        let sym_exc = add_symbol(&mut stage, "exc_cnt", ty_u32, SymbolKind::Local);
        let sym_inv = add_symbol(&mut stage, "inv_flag", ty_bool, SymbolKind::Local);
        let s1 = add_stmt(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: sym_inc,
                init: Some(e_inc),
            },
        );
        let s2 = add_stmt(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: sym_exc,
                init: Some(e_exc),
            },
        );
        let s3 = add_stmt(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: sym_inv,
                init: Some(e_inv),
            },
        );

        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span: Span::SYNTHETIC,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s1, s2, s3],
            span: Span::SYNTHETIC,
            reachable: true,
            writes_storage: false,
        };

        let mut mod_ctx = ModuleContext::new();
        mod_ctx.emit_globals(&stage, &StageEntryInterface::default());
        let mut diags = DiagnosticBag::new(32);
        let main_naga = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );
        assert!(
            !diags.has_errors(),
            "unexpected diags: {:?}",
            diags.as_slice()
        );

        push_compute_entry(&mut mod_ctx.module, main_naga);
        validate_all_backends(
            &mod_ctx.module,
            BackendCheckOpts::with_capabilities(naga::valid::Capabilities::SUBGROUP),
        );
    }

    #[test]
    fn subgroup_ballot_prefix_and_inverse_error_without_invocation_id() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        stage.source_map = make_source_map("sub.csh", &[(0, 64, 14, 1)]);
        let span = Span::new(4, 16);
        let ty_void = stage.types.intern(Type::Void);
        let ty_bool = stage.types.intern(Type::Scalar(ScalarTy::Bool));
        let ty_u32 = stage.types.intern(Type::Scalar(ScalarTy::U32));
        let ty_uvec4 = stage.types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Four,
        });

        let e_zero = add_expr_at(&mut stage, HirExprKind::ZeroValue, ty_uvec4, span);
        let e_inv = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::SubgroupInverseBallot),
                args: vec![e_zero],
            },
            ty_bool,
            span,
        );
        let e_inc = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::SubgroupBallotInclusiveBitCount),
                args: vec![e_zero],
            },
            ty_u32,
            span,
        );
        let e_exc = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::SubgroupBallotExclusiveBitCount),
                args: vec![e_zero],
            },
            ty_u32,
            span,
        );
        let e_ballot_no_arg = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::SubgroupBallot),
                args: Vec::new(),
            },
            ty_uvec4,
            span,
        );
        let s1 = add_stmt_at(&mut stage, HirStmtKind::Expr(e_inv), span);
        let s2 = add_stmt_at(&mut stage, HirStmtKind::Expr(e_inc), span);
        let s3 = add_stmt_at(&mut stage, HirStmtKind::Expr(e_exc), span);
        let s4 = add_stmt_at(&mut stage, HirStmtKind::Expr(e_ballot_no_arg), span);
        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s1, s2, s3, s4],
            span,
            reachable: true,
            writes_storage: false,
        };

        let mut mod_ctx = ModuleContext::new();
        let mut diags = DiagnosticBag::new(32);
        let _ = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );

        assert!(diags.has_errors());
        let items = diags.as_slice();
        assert_eq!(items.len(), 4);
        assert!(items[0].message.contains("SubgroupInverseBallot"));
        assert!(items[1].message.contains("SubgroupBallotInclusiveBitCount"));
        assert!(items[2].message.contains("SubgroupBallotExclusiveBitCount"));
        assert!(items[3].message.contains("SubgroupBallot"));
        assert_eq!(items[0].file, "sub.csh");
        assert_eq!(items[0].line, 14);
    }

    #[test]
    fn conditional_image_store_load_and_atomic_branch_cleanly() {
        let compiled = compile_stage(
            StageKind::Compute,
            "image_dispatch.comp",
            r#"#version 450 core
layout(local_size_x = 1) in;
layout(rgba8, binding = 0) uniform image2D imgA;
layout(rgba8, binding = 1) uniform image2D imgB;
layout(r32ui, binding = 2) uniform uimage2D atomA;
layout(r32ui, binding = 3) uniform uimage2D atomB;

void main() {
    bool pick = gl_GlobalInvocationID.x == 0u;
    int side = 0;
    vec4 v = imageLoad(pick ? imgA : imgB, ivec2(0));
    imageStore(pick ? imgA : imgB, ivec2(0), v);
    imageAtomicAdd((side = 1, pick ? atomA : atomB), ivec2(side), 1u);
}
"#,
            &Environment {
                capabilities: naga::valid::Capabilities::TEXTURE_ATOMIC,
                ..Environment::default()
            },
            &Limits::default(),
        );
        let module = &compiled.stages[&StageKind::Compute].module;
        for prefix in [
            "__img_store_dispatch",
            "__img_load_dispatch",
            "__img_atomic_dispatch",
        ] {
            let (_, helper) = module
                .functions
                .iter()
                .find(|(_, f)| {
                    f.name
                        .as_deref()
                        .is_some_and(|name| name.starts_with(prefix))
                })
                .unwrap_or_else(|| panic!("missing {prefix} helper"));
            assert_eq!(
                helper
                    .body
                    .iter()
                    .filter(|s| matches!(s, naga::Statement::If { .. }))
                    .count(),
                1,
                "{prefix}"
            );
        }
        validate_all_backends(
            module,
            BackendCheckOpts::with_capabilities(naga::valid::Capabilities::TEXTURE_ATOMIC),
        );
    }

    #[test]
    fn unlowered_storage_image_handles_are_located_internal_errors() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        stage.source_map = make_source_map("image_dispatch.comp", &[(0, 64, 9, 2)]);
        let ternary_span = Span::new(4, 16);
        let nested_ternary_span = Span::new(24, 40);
        let sequence_span = Span::new(20, 41);
        let stmt_span = Span::new(1, 45);
        let ty_void = stage.types.intern(Type::Void);
        let ty_bool = stage.types.scalar(ScalarTy::Bool);
        let ty_u32 = stage.types.scalar(ScalarTy::U32);
        let ty_ivec2 = stage.types.vec(ScalarTy::I32, VecSize::Two);
        let ty_uvec4 = stage.types.vec(ScalarTy::U32, VecSize::Four);
        let ty_img = stage.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Uint,
            format: ImageFormat::R32ui,
            access: StorageAccess::ATOMIC,
        });
        let sym = add_global_with(
            &mut stage,
            "img",
            ty_img,
            SymbolKind::StorageImage,
            Some((0, 0)),
            MemoryQual::default(),
            Span::SYNTHETIC,
        );
        let leaf = add_expr(&mut stage, HirExprKind::Symbol(sym), ty_img);
        let cond = add_expr(
            &mut stage,
            HirExprKind::Const(ConstValue::Bool(true)),
            ty_bool,
        );
        let ternary = add_expr_at(
            &mut stage,
            HirExprKind::Ternary {
                cond,
                then_expr: leaf,
                else_expr: leaf,
            },
            ty_img,
            ternary_span,
        );
        let coord = add_expr(&mut stage, HirExprKind::ZeroValue, ty_ivec2);
        let data = add_expr(&mut stage, HirExprKind::ZeroValue, ty_u32);
        let texel = add_expr(&mut stage, HirExprKind::ZeroValue, ty_uvec4);
        let nested_ternary = add_expr_at(
            &mut stage,
            HirExprKind::Ternary {
                cond,
                then_expr: leaf,
                else_expr: leaf,
            },
            ty_img,
            nested_ternary_span,
        );
        let sequence = add_expr_at(
            &mut stage,
            HirExprKind::Sequence(vec![data, nested_ternary]),
            ty_img,
            sequence_span,
        );
        let store = add_stmt_at(
            &mut stage,
            HirStmtKind::ImageStore {
                image: ternary,
                coord,
                array_index: None,
                value: texel,
            },
            stmt_span,
        );
        let atomic_kind = prepare_image_atomic(
            &mut stage,
            BuiltinFn::ImageAtomicAdd,
            &[sequence, coord, data],
            stmt_span,
        )
        .expect("valid image atomic operands");
        let atomic = add_expr_at(&mut stage, atomic_kind, ty_u32, stmt_span);
        let atomic_stmt = add_stmt_at(&mut stage, HirStmtKind::Expr(atomic), stmt_span);
        let main_id = add_fn_at(
            &mut stage,
            "main",
            Vec::new(),
            ty_void,
            vec![store, atomic_stmt],
            true,
            stmt_span,
        );
        let mut mod_ctx = ModuleContext::new();
        mod_ctx.emit_globals(&stage, &StageEntryInterface::default());
        let mut diags = DiagnosticBag::new(16);
        let func = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            stage.functions.get(main_id),
            &Limits::default(),
            &mut diags,
        );
        assert!(
            func.body
                .iter()
                .all(|stmt| !matches!(stmt, naga::Statement::If { .. }))
        );
        let items = diags.as_slice();
        assert_eq!(items.len(), 2);
        for (diag, span, column) in [
            (&items[0], ternary_span, 6),
            (&items[1], nested_ternary_span, 26),
        ] {
            assert_eq!(diag.code, DiagCode::InternalError);
            assert!(diag.message.contains("handle"));
            assert_eq!(diag.file, "image_dispatch.comp");
            assert_eq!(diag.line, 9);
            assert_eq!(diag.column, column);
            assert_eq!(diag.span, Some(span));
        }
    }

    #[test]
    fn error_on_multisampled_storage_image_ops() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        stage.source_map = make_source_map("ms_img.csh", &[(0, 64, 33, 2)]);
        let span = Span::new(4, 16);
        let ty_void = stage.types.intern(Type::Void);
        let ty_i32 = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let ty_u32 = stage.types.intern(Type::Scalar(ScalarTy::U32));
        let ty_ivec2 = stage.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });
        let ty_uvec4 = stage.types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Four,
        });
        let ty_ms_img = stage.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: true,
            kind: SampledKind::Uint,
            format: ImageFormat::R32ui,
            access: StorageAccess::ATOMIC,
        });

        let sym_img = add_global_with(
            &mut stage,
            "ms_img",
            ty_ms_img,
            SymbolKind::StorageImage,
            Some((0, 0)),
            MemoryQual::default(),
            Span::SYNTHETIC,
        );

        let e_img = add_expr_at(&mut stage, HirExprKind::Symbol(sym_img), ty_ms_img, span);
        let e_zero_i = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::I32(0)),
            ty_i32,
            span,
        );
        let e_coord = add_expr_at(
            &mut stage,
            HirExprKind::Compose {
                ty: ty_ivec2,
                components: vec![e_zero_i, e_zero_i],
            },
            ty_ivec2,
            span,
        );
        let e_one_u = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::U32(1)),
            ty_u32,
            span,
        );
        let e_texel = add_expr_at(
            &mut stage,
            HirExprKind::Compose {
                ty: ty_uvec4,
                components: vec![e_one_u, e_one_u, e_one_u, e_one_u],
            },
            ty_uvec4,
            span,
        );

        let s_store_stmt = add_stmt_at(
            &mut stage,
            HirStmtKind::ImageStore {
                image: e_img,
                coord: e_coord,
                array_index: None,
                value: e_texel,
            },
            span,
        );
        let atomic_kind = prepare_image_atomic(
            &mut stage,
            BuiltinFn::ImageAtomicAdd,
            &[e_img, e_coord, e_zero_i, e_one_u],
            span,
        )
        .expect("valid image atomic operands");
        let e_atomic = add_expr_at(&mut stage, atomic_kind, ty_u32, span);
        let s_atomic = add_stmt_at(&mut stage, HirStmtKind::Expr(e_atomic), span);
        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s_store_stmt, s_atomic],
            span,
            reachable: true,
            writes_storage: true,
        };

        let mut mod_ctx = ModuleContext::new();
        let mut diags = DiagnosticBag::new(32);
        let _ = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );

        assert!(diags.has_errors());
        let items = diags.as_slice();
        assert_eq!(items.len(), 2);
        for d in items {
            assert_eq!(d.code, DiagCode::UnsupportedFeature);
            assert!(d.message.contains("multisampled storage image"));
            assert_eq!(d.file, "ms_img.csh");
            assert_eq!(d.line, 33);
            assert_eq!(d.column, 6);
        }
    }

    #[test]
    fn error_on_pack_unpack_double_and_missing_user_callee() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        stage.source_map = make_source_map("double_call.csh", &[(0, 64, 51, 1)]);
        let span = Span::new(4, 16);
        let ty_void = stage.types.intern(Type::Void);
        let ty_f64 = stage.types.intern(Type::Scalar(ScalarTy::F64));
        let ty_uvec2 = stage.types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Two,
        });

        let unemitted_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "unemitted_fn".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span,
        });
        let unemitted_id = stage.functions.alloc(HirFunction {
            name: "unemitted_fn".to_string(),
            sig: unemitted_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: Vec::new(),
            span,
            reachable: true,
            writes_storage: false,
        });

        let e_u2 = add_expr_at(&mut stage, HirExprKind::ZeroValue, ty_uvec2, span);
        let e_d = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::F64(1.0)),
            ty_f64,
            span,
        );
        let e_pack = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::PackDouble2x32),
                args: vec![e_u2],
            },
            ty_f64,
            span,
        );
        let e_unpack = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::UnpackDouble2x32),
                args: vec![e_d],
            },
            ty_uvec2,
            span,
        );
        let e_user = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(unemitted_id),
                args: Vec::new(),
            },
            ty_void,
            span,
        );
        let s1 = add_stmt_at(&mut stage, HirStmtKind::Expr(e_pack), span);
        let s2 = add_stmt_at(&mut stage, HirStmtKind::Expr(e_unpack), span);
        let s3 = add_stmt_at(&mut stage, HirStmtKind::Expr(e_user), span);
        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s1, s2, s3],
            span,
            reachable: true,
            writes_storage: false,
        };

        let mut mod_ctx = ModuleContext::new();
        let mut diags = DiagnosticBag::new(32);
        let _ = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );

        assert!(diags.has_errors());
        let items = diags.as_slice();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].code, DiagCode::UnsupportedFeature);
        assert!(items[0].message.contains("PackDouble2x32"));
        assert_eq!(items[1].code, DiagCode::UnsupportedFeature);
        assert!(items[1].message.contains("UnpackDouble2x32"));
        assert_eq!(items[2].code, DiagCode::InternalError);
        assert!(items[2].message.contains("unemitted_fn"));
        assert_eq!(items[0].file, "double_call.csh");
        assert_eq!(items[0].line, 51);
    }

    #[test]
    fn barrier_builtin_uses_shared_workgroup_only_mask() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        let ty_void = stage.types.intern(Type::Void);

        let mask = BarrierMask::from_builtin(BuiltinFn::Barrier).expect("barrier mask");
        let s_barrier = add_stmt(&mut stage, HirStmtKind::Barrier(mask));
        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span: Span::SYNTHETIC,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s_barrier],
            span: Span::SYNTHETIC,
            reachable: true,
            writes_storage: false,
        };

        let mut mod_ctx = ModuleContext::new();
        let mut diags = DiagnosticBag::new(32);
        let main_naga = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );
        assert!(!diags.has_errors());
        assert!(
            main_naga
                .body
                .iter()
                .any(|s| matches!(s, naga::Statement::ControlBarrier(flags) if *flags == naga::Barrier::WORK_GROUP))
        );

        push_compute_entry(&mut mod_ctx.module, main_naga);
        validate_all_backends(&mod_ctx.module, BackendCheckOpts::default());
    }

    #[test]
    fn memory_barrier_atomic_counter_uses_shared_storage_only_mask() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        let ty_void = stage.types.intern(Type::Void);

        let mask = BarrierMask::from_builtin(BuiltinFn::MemoryBarrierAtomicCounter)
            .expect("atomic counter barrier mask");
        let s_barrier = add_stmt(&mut stage, HirStmtKind::Barrier(mask));
        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span: Span::SYNTHETIC,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s_barrier],
            span: Span::SYNTHETIC,
            reachable: true,
            writes_storage: false,
        };

        let mut mod_ctx = ModuleContext::new();
        let mut diags = DiagnosticBag::new(32);
        let main_naga = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );
        assert!(!diags.has_errors());
        assert!(
            main_naga
                .body
                .iter()
                .any(|s| matches!(s, naga::Statement::MemoryBarrier(flags) if *flags == naga::Barrier::STORAGE))
        );

        push_compute_entry(&mut mod_ctx.module, main_naga);
        validate_all_backends(&mod_ctx.module, BackendCheckOpts::default());
    }

    #[test]
    fn error_on_unlowered_barrier_and_image_calls() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        stage.source_map = make_source_map("unlowered.csh", &[(0, 64, 22, 3)]);
        let span = Span::new(4, 16);
        let ty_void = stage.types.intern(Type::Void);
        let ty_u32 = stage.types.scalar(ScalarTy::U32);

        let e_barrier = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Barrier),
                args: Vec::new(),
            },
            ty_void,
            span,
        );
        let e_mem_barrier = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::MemoryBarrierBuffer),
                args: Vec::new(),
            },
            ty_void,
            span,
        );
        let e_store = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::ImageStore),
                args: Vec::new(),
            },
            ty_void,
            span,
        );
        let e_atomic = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::ImageAtomicAdd),
                args: Vec::new(),
            },
            ty_u32,
            span,
        );
        let result = add_symbol(&mut stage, "old_texel", ty_u32, SymbolKind::Local);
        let s1 = add_stmt_at(&mut stage, HirStmtKind::Expr(e_barrier), span);
        let s2 = add_stmt_at(&mut stage, HirStmtKind::Expr(e_mem_barrier), span);
        let s3 = add_stmt_at(&mut stage, HirStmtKind::Expr(e_store), span);
        let s4 = add_stmt_at(&mut stage, HirStmtKind::Expr(e_atomic), span);
        let s5 = add_stmt_at(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: result,
                init: Some(e_atomic),
            },
            span,
        );
        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s1, s2, s3, s4, s5],
            span,
            reachable: true,
            writes_storage: false,
        };

        let mut mod_ctx = ModuleContext::new();
        let mut diags = DiagnosticBag::new(32);
        let _ = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );

        let items = diags.as_slice();
        assert_eq!(items.len(), 5, "unexpected diags: {items:?}");
        for d in &items[3..] {
            assert!(d.message.contains("ImageAtomicAdd"));
            assert_eq!(d.span, Some(span));
        }
        for d in items {
            assert_eq!(d.code, DiagCode::InternalError);
            assert!(d.message.contains("unlowered call"));
            assert_eq!(d.file, "unlowered.csh");
            assert_eq!(d.line, 22);
            assert_eq!(d.column, 7);
        }
    }

    #[test]
    fn discard_in_fragment_emits_kill_and_prunes_trailing_stmts() {
        let mut stage = empty_stage_with_version(StageKind::Fragment, 450, Profile::Core);
        let ty_void = stage.types.intern(Type::Void);
        let ty_f32 = stage.types.scalar(ScalarTy::F32);

        let sym_x = add_symbol(&mut stage, "x", ty_f32, SymbolKind::Local);
        let e_one = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(1.0)), ty_f32);
        let s_discard = add_stmt(&mut stage, HirStmtKind::Discard);
        let s_trailing = add_stmt(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: sym_x,
                init: Some(e_one),
            },
        );
        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span: Span::SYNTHETIC,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s_discard, s_trailing],
            span: Span::SYNTHETIC,
            reachable: true,
            writes_storage: false,
        };

        let mut mod_ctx = ModuleContext::new();
        let mut diags = DiagnosticBag::new(32);
        let main_naga = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );
        assert!(
            !diags.has_errors(),
            "unexpected diags: {:?}",
            diags.as_slice()
        );
        assert_eq!(main_naga.body.len(), 1);
        assert!(matches!(main_naga.body[0], naga::Statement::Kill));
        assert!(main_naga.local_variables.is_empty());

        push_fragment_entry(&mut mod_ctx.module, main_naga);
        validate_all_backends(&mod_ctx.module, BackendCheckOpts::default());
    }

    #[test]
    fn struct_containing_sampler_is_opaque_for_locals_and_params() {
        let mut stage = empty_stage_with_version(StageKind::Fragment, 450, Profile::Core);
        stage.source_map = make_source_map("opaque.fsh", &[(0, 64, 10, 1)]);
        let span = Span::new(4, 16);
        let ty_void = stage.types.intern(Type::Void);
        let ty_sampler = stage.types.intern(Type::CombinedSampler {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            shadow: false,
            kind: SampledKind::Float,
        });
        let ty_box = stage.types.intern(Type::Struct(StructDef {
            name: Some("SamplerBox".to_string()),
            fields: vec![StructFieldTy::plain("tex", ty_sampler)],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));

        let sym_local = add_symbol(&mut stage, "box_local", ty_box, SymbolKind::Local);
        let s_local = add_stmt_at(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: sym_local,
                init: None,
            },
            span,
        );
        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s_local],
            span,
            reachable: true,
            writes_storage: false,
        };

        let mut mod_ctx = ModuleContext::new();
        let mut local_diags = DiagnosticBag::new(32);
        let local_naga = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut local_diags,
        );
        assert!(local_diags.has_errors());
        assert!(local_naga.local_variables.is_empty());
        assert!(local_diags.as_slice()[0].message.contains("box_local"));
        assert_eq!(local_diags.as_slice()[0].file, "opaque.fsh");
        assert_eq!(local_diags.as_slice()[0].line, 10);

        let sym_param = add_symbol(
            &mut stage,
            "box_param",
            ty_box,
            SymbolKind::Param { dir: ParamDir::In },
        );
        let helper_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "use_box".to_string(),
            ret_ty: ty_void,
            params: vec![ParamSig {
                name: Some("box_param".to_string()),
                ty: ty_box,
                dir: ParamDir::In,
                memory: MemoryQual::default(),
                symbol: Some(sym_param),
            }],
            has_body: true,
            span,
        });
        let helper_fn = HirFunction {
            name: "use_box".to_string(),
            sig: helper_sig,
            params: vec![sym_param],
            ret_ty: ty_void,
            body: Vec::new(),
            span,
            reachable: true,
            writes_storage: false,
        };

        let mut param_diags = DiagnosticBag::new(32);
        let helper_naga = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &helper_fn,
            &Limits::default(),
            &mut param_diags,
        );
        assert!(!param_diags.has_errors());
        assert!(helper_naga.local_variables.is_empty());
    }

    #[test]
    fn image_atomic_with_result_all_ops_formats_and_dims() {
        let builtins = [
            (BuiltinFn::ImageAtomicAdd, naga::AtomicFunction::Add),
            (BuiltinFn::ImageAtomicMin, naga::AtomicFunction::Min),
            (BuiltinFn::ImageAtomicMax, naga::AtomicFunction::Max),
            (BuiltinFn::ImageAtomicAnd, naga::AtomicFunction::And),
            (BuiltinFn::ImageAtomicOr, naga::AtomicFunction::InclusiveOr),
            (BuiltinFn::ImageAtomicXor, naga::AtomicFunction::ExclusiveOr),
            (
                BuiltinFn::ImageAtomicExchange,
                naga::AtomicFunction::Exchange { compare: None },
            ),
        ];
        let formats = [
            (SampledKind::Uint, ImageFormat::R32ui, ScalarTy::U32),
            (SampledKind::Sint, ImageFormat::R32i, ScalarTy::I32),
        ];
        let shapes = [
            (ImageDim::D2, false, VecSize::Two),
            (ImageDim::D3, false, VecSize::Three),
            (ImageDim::D2, true, VecSize::Three),
        ];

        let caps = naga::valid::Capabilities::TEXTURE_ATOMIC;
        let opts = BackendCheckOpts::runtime_only(caps);

        for (builtin, expected_fun) in builtins {
            for (kind, format, scalar) in formats {
                for (dim, arrayed, coord_size) in shapes {
                    let mut stage =
                        empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
                    let ty_void = stage.types.intern(Type::Void);
                    let ty_i32 = stage.types.scalar(ScalarTy::I32);
                    let ty_val = stage.types.scalar(scalar);
                    let ty_coord = stage.types.vec(ScalarTy::I32, coord_size);
                    let ty_img = stage.types.intern(Type::Image {
                        dim,
                        arrayed,
                        multisampled: false,
                        kind,
                        format,
                        access: StorageAccess::ATOMIC,
                    });

                    let sym_img = add_global_with(
                        &mut stage,
                        "img",
                        ty_img,
                        SymbolKind::StorageImage,
                        Some((0, 0)),
                        MemoryQual::default(),
                        Span::SYNTHETIC,
                    );
                    let sym_out = add_global_with(
                        &mut stage,
                        "out_buf",
                        ty_val,
                        SymbolKind::StorageBlock {
                            block_name: "Out".to_string(),
                        },
                        Some((0, 1)),
                        MemoryQual::default(),
                        Span::SYNTHETIC,
                    );

                    let e_img = add_expr(&mut stage, HirExprKind::Symbol(sym_img), ty_img);
                    let e_zero_i =
                        add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(0)), ty_i32);
                    let components = vec![e_zero_i; coord_size.count() as usize];
                    let e_coord = add_expr(
                        &mut stage,
                        HirExprKind::Compose {
                            ty: ty_coord,
                            components,
                        },
                        ty_coord,
                    );
                    let lit_val = match scalar {
                        ScalarTy::U32 => ConstValue::U32(3),
                        ScalarTy::I32 => ConstValue::I32(3),
                        _ => unreachable!(),
                    };
                    let e_val = add_expr(&mut stage, HirExprKind::Const(lit_val), ty_val);
                    let atomic_kind = prepare_image_atomic(
                        &mut stage,
                        builtin,
                        &[e_img, e_coord, e_val],
                        Span::SYNTHETIC,
                    )
                    .expect("valid image atomic operands");
                    let e_atomic = add_expr(&mut stage, atomic_kind, ty_val);
                    let e_out = add_expr(&mut stage, HirExprKind::Symbol(sym_out), ty_val);
                    let e_store_res = add_expr(
                        &mut stage,
                        HirExprKind::Assign {
                            op: AssignOp::Assign,
                            lhs: e_out,
                            rhs: e_atomic,
                        },
                        ty_val,
                    );
                    let s_assign = add_stmt(&mut stage, HirStmtKind::Expr(e_store_res));

                    let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
                        name: "main".to_string(),
                        ret_ty: ty_void,
                        params: Vec::new(),
                        has_body: true,
                        span: Span::SYNTHETIC,
                    });
                    let main_fn = HirFunction {
                        name: "main".to_string(),
                        sig: main_sig,
                        params: Vec::new(),
                        ret_ty: ty_void,
                        body: vec![s_assign],
                        span: Span::SYNTHETIC,
                        reachable: true,
                        writes_storage: true,
                    };

                    let mut mod_ctx = ModuleContext::new();
                    mod_ctx.emit_globals(&stage, &StageEntryInterface::default());
                    let mut diags = DiagnosticBag::new(32);
                    let main_naga = emit_function_body_with_diags(
                        &mut mod_ctx,
                        &stage,
                        &main_fn,
                        &Limits::default(),
                        &mut diags,
                    );
                    assert!(
                        !diags.has_errors(),
                        "unexpected diags for {builtin:?} {format:?} {dim:?} arrayed={arrayed}: {:?}",
                        diags.as_slice()
                    );

                    let atomic_res = main_naga
                        .body
                        .iter()
                        .find_map(|s| match *s {
                            naga::Statement::ImageAtomic { fun, result, .. } => {
                                assert_eq!(fun, expected_fun);
                                Some(result)
                            }
                            _ => None,
                        })
                        .expect("expected Statement::ImageAtomic");
                    let res_h = atomic_res.expect("used image atomic must carry result");
                    match main_naga.expressions[res_h] {
                        naga::Expression::AtomicResult {
                            ty,
                            comparison: false,
                        } => {
                            assert_eq!(
                                mod_ctx.module.types[ty].inner,
                                naga::TypeInner::Scalar(emit_scalar(scalar))
                            );
                        }
                        ref other => panic!("expected AtomicResult, got {other:?}"),
                    }

                    push_compute_entry(&mut mod_ctx.module, main_naga);
                    let outputs = validate_all_backends(&mod_ctx.module, opts);
                    assert_eq!(outputs.spv[0], SPIRV_MAGIC);
                    assert!(!outputs.hlsl.is_empty());
                    assert!(!outputs.msl.is_empty());
                    assert!(!outputs.glsl.is_empty());
                }
            }
        }
    }

    #[test]
    fn image_atomic_discarded_and_exchange_discarded() {
        let caps = naga::valid::Capabilities::TEXTURE_ATOMIC;

        for (kind, format, scalar) in [
            (SampledKind::Uint, ImageFormat::R32ui, ScalarTy::U32),
            (SampledKind::Sint, ImageFormat::R32i, ScalarTy::I32),
        ] {
            for builtin in [
                BuiltinFn::ImageAtomicAdd,
                BuiltinFn::ImageAtomicMin,
                BuiltinFn::ImageAtomicMax,
                BuiltinFn::ImageAtomicAnd,
                BuiltinFn::ImageAtomicOr,
                BuiltinFn::ImageAtomicXor,
                BuiltinFn::ImageAtomicExchange,
            ] {
                let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
                let ty_void = stage.types.intern(Type::Void);
                let ty_i32 = stage.types.scalar(ScalarTy::I32);
                let ty_val = stage.types.scalar(scalar);
                let ty_ivec2 = stage.types.vec(ScalarTy::I32, VecSize::Two);
                let ty_img = stage.types.intern(Type::Image {
                    dim: ImageDim::D2,
                    arrayed: false,
                    multisampled: false,
                    kind,
                    format,
                    access: StorageAccess::ATOMIC,
                });

                let sym_img = add_global_with(
                    &mut stage,
                    "img",
                    ty_img,
                    SymbolKind::StorageImage,
                    Some((0, 0)),
                    MemoryQual::default(),
                    Span::SYNTHETIC,
                );

                let e_img = add_expr(&mut stage, HirExprKind::Symbol(sym_img), ty_img);
                let e_zero_i = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(0)), ty_i32);
                let e_coord = add_expr(
                    &mut stage,
                    HirExprKind::Compose {
                        ty: ty_ivec2,
                        components: vec![e_zero_i, e_zero_i],
                    },
                    ty_ivec2,
                );
                let lit_val = match scalar {
                    ScalarTy::U32 => ConstValue::U32(1),
                    ScalarTy::I32 => ConstValue::I32(1),
                    _ => unreachable!(),
                };
                let e_val = add_expr(&mut stage, HirExprKind::Const(lit_val), ty_val);
                let atomic_kind = prepare_image_atomic(
                    &mut stage,
                    builtin,
                    &[e_img, e_coord, e_val],
                    Span::SYNTHETIC,
                )
                .expect("valid image atomic operands");
                let e_atomic = add_expr(&mut stage, atomic_kind, ty_val);
                let s_atomic = add_stmt(&mut stage, HirStmtKind::Expr(e_atomic));

                let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
                    name: "main".to_string(),
                    ret_ty: ty_void,
                    params: Vec::new(),
                    has_body: true,
                    span: Span::SYNTHETIC,
                });
                let main_fn = HirFunction {
                    name: "main".to_string(),
                    sig: main_sig,
                    params: Vec::new(),
                    ret_ty: ty_void,
                    body: vec![s_atomic],
                    span: Span::SYNTHETIC,
                    reachable: true,
                    writes_storage: true,
                };

                let mut mod_ctx = ModuleContext::new();
                mod_ctx.emit_globals(&stage, &StageEntryInterface::default());
                let mut diags = DiagnosticBag::new(32);
                let main_naga = emit_function_body_with_diags(
                    &mut mod_ctx,
                    &stage,
                    &main_fn,
                    &Limits::default(),
                    &mut diags,
                );
                assert!(
                    !diags.has_errors(),
                    "unexpected diags for discarded {builtin:?} {format:?}: {:?}",
                    diags.as_slice()
                );

                let result_field = main_naga
                    .body
                    .iter()
                    .find_map(|s| match *s {
                        naga::Statement::ImageAtomic { result, .. } => Some(result),
                        _ => None,
                    })
                    .expect("expected Statement::ImageAtomic");

                push_compute_entry(&mut mod_ctx.module, main_naga);

                if builtin == BuiltinFn::ImageAtomicExchange {
                    assert!(
                        result_field.is_some(),
                        "discarded imageAtomicExchange must still carry an AtomicResult"
                    );
                    let opts = BackendCheckOpts::runtime_only(caps);
                    validate_all_backends(&mod_ctx.module, opts);
                } else {
                    assert!(
                        result_field.is_none(),
                        "discarded {builtin:?} must keep result: None"
                    );
                    let opts = BackendCheckOpts::with_capabilities(caps);
                    let outputs = validate_all_backends(&mod_ctx.module, opts);
                    assert!(outputs.wgsl.is_some());
                }
            }
        }
    }

    #[test]
    fn error_on_image_atomic_comp_swap_and_scalar_mismatch() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        stage.source_map = make_source_map("img_err.csh", &[(0, 64, 19, 4)]);
        let span = Span::new(4, 16);
        let ty_void = stage.types.intern(Type::Void);
        let ty_i32 = stage.types.scalar(ScalarTy::I32);
        let ty_u32 = stage.types.scalar(ScalarTy::U32);
        let ty_f32 = stage.types.scalar(ScalarTy::F32);
        let ty_ivec2 = stage.types.vec(ScalarTy::I32, VecSize::Two);
        let ty_uimg = stage.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Uint,
            format: ImageFormat::R32ui,
            access: StorageAccess::ATOMIC,
        });
        let ty_fimg = stage.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::R32f,
            access: StorageAccess::ATOMIC,
        });

        let sym_uimg = add_global_with(
            &mut stage,
            "uimg",
            ty_uimg,
            SymbolKind::StorageImage,
            Some((0, 0)),
            MemoryQual::default(),
            Span::SYNTHETIC,
        );
        let sym_fimg = add_global_with(
            &mut stage,
            "fimg",
            ty_fimg,
            SymbolKind::StorageImage,
            Some((0, 1)),
            MemoryQual::default(),
            Span::SYNTHETIC,
        );

        let e_uimg = add_expr_at(&mut stage, HirExprKind::Symbol(sym_uimg), ty_uimg, span);
        let e_fimg = add_expr_at(&mut stage, HirExprKind::Symbol(sym_fimg), ty_fimg, span);
        let e_zero_i = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::I32(0)),
            ty_i32,
            span,
        );
        let e_coord = add_expr_at(
            &mut stage,
            HirExprKind::Compose {
                ty: ty_ivec2,
                components: vec![e_zero_i, e_zero_i],
            },
            ty_ivec2,
            span,
        );
        let e_one_u = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::U32(1)),
            ty_u32,
            span,
        );
        let e_one_f = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::F32(1.0)),
            ty_f32,
            span,
        );

        // 1. Discarded imageAtomicCompSwap -> UnsupportedFeature naming compare-and-swap.
        let atomic_kind = prepare_image_atomic(
            &mut stage,
            BuiltinFn::ImageAtomicCompSwap,
            &[e_uimg, e_coord, e_one_u, e_one_u],
            span,
        )
        .expect("valid image atomic operands");
        let e_cas_discard = add_expr_at(&mut stage, atomic_kind, ty_u32, span);
        let s1 = add_stmt_at(&mut stage, HirStmtKind::Expr(e_cas_discard), span);

        // 2. Used imageAtomicCompSwap -> UnsupportedFeature naming compare-and-swap.
        let atomic_kind = prepare_image_atomic(
            &mut stage,
            BuiltinFn::ImageAtomicCompSwap,
            &[e_uimg, e_coord, e_one_u, e_one_u],
            span,
        )
        .expect("valid image atomic operands");
        let e_cas_used = add_expr_at(&mut stage, atomic_kind, ty_u32, span);
        let sym_r1 = add_symbol(&mut stage, "r1", ty_u32, SymbolKind::Local);
        let s2 = add_stmt_at(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: sym_r1,
                init: Some(e_cas_used),
            },
            span,
        );

        // 3. Mismatched return scalar (i32 on r32ui image) -> InternalError, not a cast.
        let atomic_kind = prepare_image_atomic(
            &mut stage,
            BuiltinFn::ImageAtomicOr,
            &[e_uimg, e_coord, e_one_u],
            span,
        )
        .expect("valid image atomic operands");
        let e_bad_ret = add_expr_at(&mut stage, atomic_kind, ty_i32, span);
        let sym_r2 = add_symbol(&mut stage, "r2", ty_i32, SymbolKind::Local);
        let s3 = add_stmt_at(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: sym_r2,
                init: Some(e_bad_ret),
            },
            span,
        );

        // 4. Float imageAtomicExchange on r32f -> UnsupportedFeature.
        let atomic_kind = prepare_image_atomic(
            &mut stage,
            BuiltinFn::ImageAtomicExchange,
            &[e_fimg, e_coord, e_one_f],
            span,
        )
        .expect("valid image atomic operands");
        let e_fexch = add_expr_at(&mut stage, atomic_kind, ty_f32, span);
        let s4 = add_stmt_at(&mut stage, HirStmtKind::Expr(e_fexch), span);

        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body: vec![s1, s2, s3, s4],
            span,
            reachable: true,
            writes_storage: true,
        };

        let mut mod_ctx = ModuleContext::new();
        mod_ctx.emit_globals(&stage, &StageEntryInterface::default());
        let mut diags = DiagnosticBag::new(32);
        let _ = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );

        let items = diags.as_slice();
        assert_eq!(items.len(), 4, "unexpected diagnostics: {items:?}");
        for idx in [0, 1] {
            assert_eq!(items[idx].code, DiagCode::UnsupportedFeature);
            assert!(items[idx].message.contains("compare-and-swap"));
            assert!(items[idx].message.contains("imageAtomicCompSwap"));
            assert_eq!(items[idx].file, "img_err.csh");
            assert_eq!(items[idx].line, 19);
            assert_eq!(items[idx].column, 8);
        }
        assert_eq!(items[2].code, DiagCode::InternalError);
        assert!(items[2].message.contains("texel scalar"));
        assert_eq!(items[3].code, DiagCode::UnsupportedFeature);
        assert!(items[3].message.contains("floating-point"));
    }

    #[test]
    fn conditional_image_atomic_with_result_and_discarded_exchange() {
        let compiled = compile_stage(
            StageKind::Compute,
            "image_atomic_dispatch.comp",
            r#"#version 450 core
layout(local_size_x = 1) in;
layout(r32ui, binding = 0) uniform uimage2D imgA;
layout(r32ui, binding = 1) uniform uimage2D imgB;
layout(std430, binding = 2) buffer Out { uint value; } dst;

void main() {
    bool pick = gl_GlobalInvocationID.x == 0u;
    dst.value = imageAtomicOr(pick ? imgA : imgB, ivec2(0), 1u);
    imageAtomicExchange(pick ? imgA : imgB, ivec2(0), 1u);
}
"#,
            &Environment {
                capabilities: naga::valid::Capabilities::TEXTURE_ATOMIC,
                ..Environment::default()
            },
            &Limits::default(),
        );
        let module = &compiled.stages[&StageKind::Compute].module;
        let mut return_kinds = BTreeSet::new();
        for (_, helper) in module.functions.iter().filter(|(_, f)| {
            f.name
                .as_deref()
                .is_some_and(|name| name.starts_with("__img_atomic_dispatch"))
        }) {
            let returns_result = helper.result.is_some();
            assert!(return_kinds.insert(returns_result));
            let (accept, reject) = helper
                .body
                .iter()
                .find_map(|stmt| {
                    if let naga::Statement::If { accept, reject, .. } = stmt {
                        Some((accept, reject))
                    } else {
                        None
                    }
                })
                .expect("expected conditional image atomic dispatch");
            for branch in [accept, reject] {
                let (op, result) = branch
                    .iter()
                    .find_map(|stmt| {
                        if let naga::Statement::ImageAtomic { fun, result, .. } = stmt {
                            Some((
                                fun,
                                result.expect("image atomic must provide a result handle"),
                            ))
                        } else {
                            None
                        }
                    })
                    .expect("expected image atomic in each branch");
                if returns_result {
                    assert!(matches!(op, naga::AtomicFunction::InclusiveOr));
                    assert!(
                        matches!(branch.last(), Some(naga::Statement::Return { value: Some(value) }) if *value == result)
                    );
                } else {
                    assert!(matches!(
                        op,
                        naga::AtomicFunction::Exchange { compare: None }
                    ));
                }
            }
        }
        assert_eq!(return_kinds, BTreeSet::from([false, true]));
        validate_all_backends(
            module,
            BackendCheckOpts::runtime_only(naga::valid::Capabilities::TEXTURE_ATOMIC),
        );
    }

    #[test]
    fn unlowered_out_arguments_are_internal_errors() {
        use crate::hir::Coercion;
        use crate::span::OriginSegment;

        let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
        let file = stage.source_map.intern_file("unlowered_out.comp");
        stage.source_map.segments.push(OriginSegment {
            out_start: 0,
            out_end: 16,
            file,
            line: 3,
            column: 5,
            from_macro: false,
        });
        let loc_span = Span::new(0, 4);

        let ty_void = stage.types.intern(Type::Void);
        let ty_f32 = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let ty_i32 = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let ty_u32 = stage.types.intern(Type::Scalar(ScalarTy::U32));
        let ty_vec2 = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let ty_ivec2 = stage.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });
        let ty_uvec2 = stage.types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Two,
        });

        // Callee: void sink(out float dst) { dst = 1.0; }
        let p_dst = add_symbol(
            &mut stage,
            "dst",
            ty_f32,
            SymbolKind::Param { dir: ParamDir::Out },
        );
        let e_dst = add_expr_at(&mut stage, HirExprKind::Symbol(p_dst), ty_f32, loc_span);
        let e_one = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::F32(1.0)),
            ty_f32,
            loc_span,
        );
        let e_set_dst = add_expr_at(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: e_dst,
                rhs: e_one,
            },
            ty_f32,
            loc_span,
        );
        let s_set_dst = add_stmt_at(&mut stage, HirStmtKind::Expr(e_set_dst), loc_span);
        let sink_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "sink".to_string(),
            ret_ty: ty_void,
            params: vec![ParamSig {
                name: Some("dst".to_string()),
                ty: ty_f32,
                dir: ParamDir::Out,
                memory: MemoryQual::default(),
                symbol: Some(p_dst),
            }],
            has_body: true,
            span: loc_span,
        });
        let sink_id = stage.functions.alloc(HirFunction {
            name: "sink".to_string(),
            sig: sink_sig,
            params: vec![p_dst],
            ret_ty: ty_void,
            body: vec![s_set_dst],
            span: loc_span,
            reachable: true,
            writes_storage: false,
        });

        let sym_global = add_symbol(&mut stage, "g", ty_f32, SymbolKind::GlobalPrivate);
        let sym_v = add_symbol(&mut stage, "v", ty_vec2, SymbolKind::Local);
        let sym_iv = add_symbol(&mut stage, "iv", ty_ivec2, SymbolKind::Local);
        let sym_uv = add_symbol(&mut stage, "uv", ty_uvec2, SymbolKind::Local);
        let sym_i = add_symbol(&mut stage, "i", ty_i32, SymbolKind::Local);
        let sym_u = add_symbol(&mut stage, "u", ty_u32, SymbolKind::Local);

        let e_g = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(sym_global),
            ty_f32,
            loc_span,
        );
        let e_v = add_expr_at(&mut stage, HirExprKind::Symbol(sym_v), ty_vec2, loc_span);
        let e_vx = add_expr_at(
            &mut stage,
            HirExprKind::Swizzle {
                base: e_v,
                indices: [0, 0, 0, 0],
                len: 1,
            },
            ty_f32,
            loc_span,
        );
        let e_iv = add_expr_at(&mut stage, HirExprKind::Symbol(sym_iv), ty_ivec2, loc_span);
        let e_ivx = add_expr_at(
            &mut stage,
            HirExprKind::Swizzle {
                base: e_iv,
                indices: [0, 0, 0, 0],
                len: 1,
            },
            ty_i32,
            loc_span,
        );
        let e_uv = add_expr_at(&mut stage, HirExprKind::Symbol(sym_uv), ty_uvec2, loc_span);
        let e_uvx = add_expr_at(
            &mut stage,
            HirExprKind::Swizzle {
                base: e_uv,
                indices: [0, 0, 0, 0],
                len: 1,
            },
            ty_u32,
            loc_span,
        );
        let e_i = add_expr_at(&mut stage, HirExprKind::Symbol(sym_i), ty_i32, loc_span);
        let e_u = add_expr_at(&mut stage, HirExprKind::Symbol(sym_u), ty_u32, loc_span);
        let e_coerced_i = add_expr_at(
            &mut stage,
            HirExprKind::Coerce {
                expr: e_i,
                kind: Coercion::IntToFloat,
            },
            ty_f32,
            loc_span,
        );
        let e_zero_u = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::U32(1)),
            ty_u32,
            loc_span,
        );
        let e_zero_i = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::I32(1)),
            ty_i32,
            loc_span,
        );

        let decls = [sym_v, sym_iv, sym_uv, sym_i, sym_u]
            .into_iter()
            .map(|symbol| {
                add_stmt_at(
                    &mut stage,
                    HirStmtKind::LocalDecl { symbol, init: None },
                    loc_span,
                )
            })
            .collect::<Vec<_>>();

        let bad_calls = vec![
            // User call: swizzle, global, mismatched type, coerced local.
            (CallTarget::User(sink_id), vec![e_vx], ty_void),
            (CallTarget::User(sink_id), vec![e_g], ty_void),
            (CallTarget::User(sink_id), vec![e_i], ty_void),
            (CallTarget::User(sink_id), vec![e_coerced_i], ty_void),
            // Builtins with out params: frexp, uaddCarry, usubBorrow, umulExtended, imulExtended.
            (
                CallTarget::Builtin(BuiltinFn::Frexp),
                vec![e_one, e_ivx],
                ty_f32,
            ),
            (
                CallTarget::Builtin(BuiltinFn::UaddCarry),
                vec![e_zero_u, e_zero_u, e_uvx],
                ty_u32,
            ),
            (
                CallTarget::Builtin(BuiltinFn::UsubBorrow),
                vec![e_zero_u, e_zero_u, e_uvx],
                ty_u32,
            ),
            (
                CallTarget::Builtin(BuiltinFn::UmulExtended),
                vec![e_zero_u, e_zero_u, e_uvx, e_u],
                ty_void,
            ),
            (
                CallTarget::Builtin(BuiltinFn::ImulExtended),
                vec![e_zero_i, e_zero_i, e_i, e_ivx],
                ty_void,
            ),
        ];
        let expected_err_count = bad_calls.len();

        let mut body = decls;
        for (target, args, ty) in bad_calls {
            let call = add_expr_at(&mut stage, HirExprKind::Call { target, args }, ty, loc_span);
            body.push(add_stmt_at(&mut stage, HirStmtKind::Expr(call), loc_span));
        }

        let main_sig = stage.symbols.func_sigs.alloc(FunctionSig {
            name: "main".to_string(),
            ret_ty: ty_void,
            params: Vec::new(),
            has_body: true,
            span: loc_span,
        });
        let main_fn = HirFunction {
            name: "main".to_string(),
            sig: main_sig,
            params: Vec::new(),
            ret_ty: ty_void,
            body,
            span: loc_span,
            reachable: true,
            writes_storage: false,
        };

        let mut mod_ctx = ModuleContext::new();
        mod_ctx.emit_globals(&stage, &StageEntryInterface::default());
        let mut diags = DiagnosticBag::new(32);
        let sink_naga = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            stage.functions.get(sink_id),
            &Limits::default(),
            &mut diags,
        );
        let sink_handle = mod_ctx
            .module
            .functions
            .append(sink_naga, naga::Span::UNDEFINED);
        mod_ctx.func_map.insert(sink_id, sink_handle);
        let _ = emit_function_body_with_diags(
            &mut mod_ctx,
            &stage,
            &main_fn,
            &Limits::default(),
            &mut diags,
        );

        assert_eq!(
            diags.as_slice().len(),
            expected_err_count,
            "expected one diagnostic per unlowered out arg, got: {:?}",
            diags.as_slice()
        );
        for d in diags.as_slice() {
            assert_eq!(d.code, DiagCode::InternalError);
            assert_eq!(d.file, "unlowered_out.comp");
            assert_eq!(d.line, 3);
            assert_eq!(d.column, 5);
            assert_eq!(d.span, Some(loc_span));
            assert_eq!(d.message, "unlowered out argument reached the emitter");
        }
    }

    #[test]
    fn out_and_inout_pipeline_swizzle_index_buffer_alias_and_conversion() {
        let src = r#"#version 450
layout(local_size_x = 1) in;
layout(std430, binding = 0) buffer Out {
    vec4 buf_v;
    uint out_data[];
};

void write_out_plus_in(out int dst, int v) { dst = v * 10 + 1; }
void bump_inout(inout int x) { x = x * 2 + 3; }
void bump_inout_u(inout uint x) { x = x * 2u + 3u; }
void swap_add_vec2(inout vec2 p, int tag) { p = vec2(p.y + float(tag), p.x + 10.0); }
void forward_pair(out float a, inout float b) {
    a = b + 1.0;
    b = a + 2.0;
}
void call_forward(out float a, inout float b) { forward_pair(a, b); }
void alias_inout_out(inout int a, out int b) { b = a + 5; a = a + 1; }
void out_int_conv(out int dst) { dst = 7; }

void main() {
    int arr[4] = int[4](1, 2, 3, 4);
    int k = 0;
    write_out_plus_in(arr[k++], k);
    bump_inout(arr[k++]);

    vec4 v = vec4(1.0, 2.0, 3.0, 4.0);
    swap_add_vec2(v.wz, k);
    call_forward(v.x, v.y);

    out_data[0] = 5u;
    int kb = 0;
    bump_inout_u(out_data[kb++]);
    swap_add_vec2(buf_v.wz, kb);

    int al = 7;
    alias_inout_out(al, al);

    float conv_dst = 0.0;
    out_int_conv(conv_dst);

    ivec2 exp_v = ivec2(0);
    float fr = frexp(v.x, exp_v.y);
    uvec2 carry_v = uvec2(0u);
    uint s = uaddCarry(1u, 2u, carry_v.x);
    uint d = usubBorrow(2u, 1u, carry_v.y);
    uvec2 mul_u = uvec2(0u);
    umulExtended(s, d, mul_u.x, mul_u.y);
    ivec2 mul_i = ivec2(0);
    imulExtended(al, arr[0], mul_i.x, mul_i.y);

    out_data[1] = uint(arr[0] + arr[1] + int(fr) + exp_v.y + int(conv_dst) + mul_i.x + mul_i.y)
        + mul_u.x + mul_u.y + carry_v.x + carry_v.y;
}
"#;
        let compiled = compile_stage(
            StageKind::Compute,
            "out_pipeline.comp",
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !compiled
                .diagnostics
                .iter()
                .any(|d| d.severity == Severity::Error),
            "unexpected error diagnostics: {:?}",
            compiled.diagnostics
        );
        validate_all_backends(
            &compiled.stages[&StageKind::Compute].module,
            BackendCheckOpts::default(),
        );
    }
}
