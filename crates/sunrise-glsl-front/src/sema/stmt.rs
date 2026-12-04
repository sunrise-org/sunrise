use std::collections::BTreeSet;

use crate::ast::{AssignOp, BinaryOp, Condition, ForInit, ParamDir, StmtId, StmtKind, UnaryOp};
use crate::diag::DiagCode;
use crate::hir::{
    BarrierMask, CallTarget, HirExprId, HirExprKind, HirFunction, HirStmtId, HirStmtKind,
    ImageQueryKind, SampleLod, SwitchArm, SwitchCaseValue,
};
use crate::lower::hir_build::split_hir_image_coord_in;
use crate::sema::check::StageChecker;
use crate::sema::expr::{TypeCheckError, is_scalar_bool};
use crate::span::Span;
use crate::stage::StageKind;
use crate::sym::{BuiltinFn, ConstValue, FunctionSig, Symbol, SymbolId, SymbolKind};
use crate::types::{ArraySize, ImageDim, ScalarTy, Type, TypeArena, TypeId};

impl StageChecker<'_, '_> {
    pub(super) fn check_stmt_list(&mut self, stmts: &[StmtId]) -> Vec<HirStmtId> {
        let mut out = Vec::with_capacity(stmts.len());
        for &stmt_id in stmts {
            if let StmtKind::Decl(decl_id) = self.unit.stmts.get(stmt_id).kind {
                out.extend(self.check_local_decl(decl_id));
            } else {
                out.push(self.check_stmt(stmt_id));
            }
        }
        out
    }

    pub(super) fn check_stmt_into_body(&mut self, stmt_id: StmtId) -> Vec<HirStmtId> {
        let stmt = self.unit.stmts.get(stmt_id).clone();
        match stmt.kind {
            StmtKind::Empty => Vec::new(),
            StmtKind::Block(inner) => self.check_stmt_list(&inner),
            StmtKind::Decl(decl_id) => self.check_local_decl(decl_id),
            _ => vec![self.check_stmt(stmt_id)],
        }
    }

    pub(super) fn check_stmt(&mut self, stmt_id: StmtId) -> HirStmtId {
        let stmt = self.unit.stmts.get(stmt_id).clone();
        let max_depth = self.limits.max_parse_depth.saturating_mul(2);
        if self.depth >= max_depth {
            self.emit_error(
                DiagCode::ParseDepthExceeded,
                stmt.span,
                "statement nesting exceeds maximum depth",
            );
            return self.alloc_stmt(HirStmtKind::Empty, stmt.span);
        }
        self.depth += 1;
        let result = self.check_stmt_inner(stmt.kind, stmt.span);
        self.depth -= 1;
        result
    }

    fn check_stmt_inner(&mut self, kind: StmtKind, span: Span) -> HirStmtId {
        match kind {
            StmtKind::Empty => self.alloc_stmt(HirStmtKind::Empty, span),
            StmtKind::Decl(decl_id) => {
                let mut decls = self.check_local_decl(decl_id);
                match decls.len() {
                    0 => self.alloc_stmt(HirStmtKind::Empty, span),
                    1 => decls.remove(0),
                    _ => self.alloc_stmt(HirStmtKind::Block(decls), span),
                }
            }
            StmtKind::Expr(expr_id) => {
                let hir_expr = self.check_expr(expr_id);
                self.lower_expr_stmt(hir_expr, span)
            }
            StmtKind::Block(stmts) => {
                let prev = self.push_scope();
                let hir_stmts = self.check_stmt_list(&stmts);
                self.pop_scope(prev);
                self.alloc_stmt(HirStmtKind::Block(hir_stmts), span)
            }
            StmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let cond_hir = self.check_bool_expr(cond);
                let mut pre = Vec::new();
                let cond_hir = self.hoist_value_expr(cond_hir, &mut pre, 0);

                // Both branches always get their own lexical scope, even when unbraced (GLSL §4.2.2).
                let prev_then = self.push_scope();
                let then_body = self.check_stmt_into_body(then_branch);
                self.pop_scope(prev_then);

                let else_body = if let Some(eb) = else_branch {
                    let prev_else = self.push_scope();
                    let body = self.check_stmt_into_body(eb);
                    self.pop_scope(prev_else);
                    body
                } else {
                    Vec::new()
                };

                let if_stmt = self.alloc_stmt(
                    HirStmtKind::If {
                        cond: cond_hir,
                        then_body,
                        else_body,
                    },
                    span,
                );
                if !pre.is_empty() {
                    pre.push(if_stmt);
                    self.alloc_stmt(HirStmtKind::Block(pre), span)
                } else {
                    if_stmt
                }
            }
            StmtKind::Switch { selector, body } => self.check_switch(selector, &body, span),
            StmtKind::Case(_) | StmtKind::Default => {
                self.emit_error(
                    DiagCode::UnexpectedToken,
                    span,
                    "`case`/`default` label is only allowed directly inside a `switch` statement",
                );
                self.alloc_stmt(HirStmtKind::Empty, span)
            }
            StmtKind::While { cond, body } => self.check_while(cond, body, span),
            StmtKind::DoWhile { body, cond } => self.check_do_while(body, cond, span),
            StmtKind::For {
                init,
                cond,
                step,
                body,
            } => self.check_for(init, cond, step, body, span),
            StmtKind::Break => {
                if self.loop_depth == 0 && self.switch_depth == 0 {
                    self.emit_error(
                        DiagCode::UnexpectedToken,
                        span,
                        "`break` statement outside loop or switch",
                    );
                }
                self.alloc_stmt(HirStmtKind::Break, span)
            }
            StmtKind::Continue => {
                if self.loop_depth == 0 {
                    self.emit_error(
                        DiagCode::UnexpectedToken,
                        span,
                        "`continue` statement outside loop",
                    );
                }
                self.alloc_stmt(HirStmtKind::Continue, span)
            }
            StmtKind::Return(opt_expr) => {
                let expected = self.current_ret_ty.unwrap_or(self.ty_void);
                let val = match (expected == self.ty_void, opt_expr) {
                    (true, None) => None,
                    (true, Some(e)) => {
                        let hir = self.check_expr(e);
                        let ty = self.stage.exprs.get(hir).ty;
                        if ty == self.ty_void {
                            let mut stmts = Vec::new();
                            self.lower_expr_into_stmts(hir, span, &mut stmts, 0);
                            stmts.push(self.alloc_stmt(HirStmtKind::Return(None), span));
                            return self.alloc_stmt(HirStmtKind::Block(stmts), span);
                        }
                        self.emit_error(
                            DiagCode::TypeMismatch,
                            span,
                            "void function cannot return a value",
                        );
                        None
                    }
                    (false, None) => {
                        self.emit_error(
                            DiagCode::TypeMismatch,
                            span,
                            "non-void function must return a value",
                        );
                        None
                    }
                    (false, Some(e)) => {
                        let hir = self.check_expr(e);
                        if !self.require_builtin_array_extent(hir) {
                            return self.alloc_stmt(HirStmtKind::Return(Some(hir)), span);
                        }
                        let coerced = self.coerce_to(hir, expected, span);
                        let mut pre = Vec::new();
                        let hoisted = self.hoist_value_expr(coerced, &mut pre, 0);
                        if !pre.is_empty() {
                            pre.push(self.alloc_stmt(HirStmtKind::Return(Some(hoisted)), span));
                            return self.alloc_stmt(HirStmtKind::Block(pre), span);
                        }
                        Some(hoisted)
                    }
                };
                self.alloc_stmt(HirStmtKind::Return(val), span)
            }
            StmtKind::Discard => {
                if self.stage.stage != StageKind::Fragment {
                    self.defer_or_emit_error(
                        DiagCode::UnsupportedFeature,
                        span,
                        "`discard` is only valid in fragment shaders",
                    );
                    return self.alloc_stmt(HirStmtKind::Empty, span);
                }
                self.alloc_stmt(HirStmtKind::Discard, span)
            }
        }
    }

    fn check_bool_expr(&mut self, expr_id: crate::ast::ExprId) -> HirExprId {
        let hir = self.check_expr(expr_id);
        let expr = self.stage.exprs.get(hir);
        if let Err(err) = check_condition_type(&self.stage.types, expr.ty) {
            self.emit_error(err.code, expr.span, err.message);
        }
        hir
    }

    fn check_while(&mut self, cond: Condition, body: StmtId, span: Span) -> HirStmtId {
        let prev_loop_scope = self.push_scope();
        let mut init_stmts = Vec::new();
        let mut pre_body = Vec::new();
        let loop_cond = match cond {
            Condition::Expr(e) => {
                let cond_hir = self.check_bool_expr(e);
                if self.expr_contains_stmt_builtin(cond_hir) {
                    let cspan = self.stage.exprs.get(cond_hir).span;
                    let hoisted = self.hoist_value_expr(cond_hir, &mut pre_body, 0);
                    let not_cond = self.alloc_expr(
                        HirExprKind::Unary {
                            op: UnaryOp::Not,
                            operand: hoisted,
                        },
                        self.ty_bool,
                        cspan,
                    );
                    let brk = self.alloc_stmt(HirStmtKind::Break, cspan);
                    pre_body.push(self.alloc_stmt(
                        HirStmtKind::If {
                            cond: not_cond,
                            then_body: vec![brk],
                            else_body: Vec::new(),
                        },
                        cspan,
                    ));
                    None
                } else {
                    Some(cond_hir)
                }
            }
            Condition::Decl(d) => {
                if let Some((sym, pre_stmts, init_expr, dspan)) = self.check_condition_decl(d) {
                    init_stmts.push(self.alloc_stmt(
                        HirStmtKind::LocalDecl {
                            symbol: sym,
                            init: None,
                        },
                        dspan,
                    ));
                    pre_body.extend(pre_stmts);
                    let sym_ref = self.alloc_expr(HirExprKind::Symbol(sym), self.ty_bool, dspan);
                    let assign = self.alloc_expr(
                        HirExprKind::Assign {
                            op: AssignOp::Assign,
                            lhs: sym_ref,
                            rhs: init_expr,
                        },
                        self.ty_bool,
                        dspan,
                    );
                    pre_body.push(self.alloc_stmt(HirStmtKind::Expr(assign), dspan));
                    let sym_check = self.alloc_expr(HirExprKind::Symbol(sym), self.ty_bool, dspan);
                    let not_sym = self.alloc_expr(
                        HirExprKind::Unary {
                            op: UnaryOp::Not,
                            operand: sym_check,
                        },
                        self.ty_bool,
                        dspan,
                    );
                    let brk = self.alloc_stmt(HirStmtKind::Break, dspan);
                    pre_body.push(self.alloc_stmt(
                        HirStmtKind::If {
                            cond: not_sym,
                            then_body: vec![brk],
                            else_body: Vec::new(),
                        },
                        dspan,
                    ));
                }
                None
            }
        };

        self.loop_depth += 1;
        let prev_body_scope = self.push_scope();
        let mut hir_body = pre_body;
        hir_body.extend(self.check_stmt_into_body(body));
        self.pop_scope(prev_body_scope);
        self.loop_depth -= 1;
        self.pop_scope(prev_loop_scope);

        self.alloc_stmt(
            HirStmtKind::Loop {
                init: init_stmts,
                cond: loop_cond,
                post_test: false,
                body: hir_body,
                continuing: Vec::new(),
            },
            span,
        )
    }

    fn check_do_while(&mut self, body: StmtId, cond: crate::ast::ExprId, span: Span) -> HirStmtId {
        // GLSL 4.60 §4.2.2: the `do` body always gets a nested scope ending before `cond`.
        let prev_body_scope = self.push_scope();
        self.loop_depth += 1;
        let hir_body = self.check_stmt_into_body(body);
        self.loop_depth -= 1;
        self.pop_scope(prev_body_scope);

        let cond_hir = self.check_bool_expr(cond);
        let mut continuing = Vec::new();
        let cond_hir = self.hoist_value_expr(cond_hir, &mut continuing, 0);

        self.alloc_stmt(
            HirStmtKind::Loop {
                init: Vec::new(),
                cond: Some(cond_hir),
                post_test: true,
                body: hir_body,
                continuing,
            },
            span,
        )
    }

    fn check_for(
        &mut self,
        init: ForInit,
        cond: Option<Condition>,
        step: Option<crate::ast::ExprId>,
        body: StmtId,
        span: Span,
    ) -> HirStmtId {
        let prev_for_scope = self.push_scope();
        let mut init_stmts = match init {
            ForInit::Empty => Vec::new(),
            ForInit::Decl(d) => self.check_local_decl(d),
            ForInit::Expr(e) => {
                let hir = self.check_expr(e);
                let sp = self.stage.exprs.get(hir).span;
                let mut stmts = Vec::new();
                self.lower_expr_into_stmts(hir, sp, &mut stmts, 0);
                stmts
            }
        };

        let mut pre_body = Vec::new();
        let loop_cond = match cond {
            None => None,
            Some(Condition::Expr(e)) => {
                let cond_hir = self.check_bool_expr(e);
                if self.expr_contains_stmt_builtin(cond_hir) {
                    let cspan = self.stage.exprs.get(cond_hir).span;
                    let hoisted = self.hoist_value_expr(cond_hir, &mut pre_body, 0);
                    let not_cond = self.alloc_expr(
                        HirExprKind::Unary {
                            op: UnaryOp::Not,
                            operand: hoisted,
                        },
                        self.ty_bool,
                        cspan,
                    );
                    let brk = self.alloc_stmt(HirStmtKind::Break, cspan);
                    pre_body.push(self.alloc_stmt(
                        HirStmtKind::If {
                            cond: not_cond,
                            then_body: vec![brk],
                            else_body: Vec::new(),
                        },
                        cspan,
                    ));
                    None
                } else {
                    Some(cond_hir)
                }
            }
            Some(Condition::Decl(d)) => {
                if let Some((sym, pre_stmts, init_expr, dspan)) = self.check_condition_decl(d) {
                    init_stmts.push(self.alloc_stmt(
                        HirStmtKind::LocalDecl {
                            symbol: sym,
                            init: None,
                        },
                        dspan,
                    ));
                    pre_body.extend(pre_stmts);
                    let sym_ref = self.alloc_expr(HirExprKind::Symbol(sym), self.ty_bool, dspan);
                    let assign = self.alloc_expr(
                        HirExprKind::Assign {
                            op: AssignOp::Assign,
                            lhs: sym_ref,
                            rhs: init_expr,
                        },
                        self.ty_bool,
                        dspan,
                    );
                    pre_body.push(self.alloc_stmt(HirStmtKind::Expr(assign), dspan));
                    let sym_check = self.alloc_expr(HirExprKind::Symbol(sym), self.ty_bool, dspan);
                    let not_sym = self.alloc_expr(
                        HirExprKind::Unary {
                            op: UnaryOp::Not,
                            operand: sym_check,
                        },
                        self.ty_bool,
                        dspan,
                    );
                    let brk = self.alloc_stmt(HirStmtKind::Break, dspan);
                    pre_body.push(self.alloc_stmt(
                        HirStmtKind::If {
                            cond: not_sym,
                            then_body: vec![brk],
                            else_body: Vec::new(),
                        },
                        dspan,
                    ));
                }
                None
            }
        };

        let continuing = match step {
            None => Vec::new(),
            Some(e) => {
                let hir = self.check_expr(e);
                let sp = self.stage.exprs.get(hir).span;
                let mut stmts = Vec::new();
                self.lower_expr_into_stmts(hir, sp, &mut stmts, 0);
                stmts
            }
        };

        self.loop_depth += 1;
        let prev_body_scope = self.push_scope();
        let mut hir_body = pre_body;
        hir_body.extend(self.check_stmt_into_body(body));
        self.pop_scope(prev_body_scope);
        self.loop_depth -= 1;
        self.pop_scope(prev_for_scope);

        self.alloc_stmt(
            HirStmtKind::Loop {
                init: init_stmts,
                cond: loop_cond,
                post_test: false,
                body: hir_body,
                continuing,
            },
            span,
        )
    }

    fn check_switch(
        &mut self,
        selector_expr: crate::ast::ExprId,
        body: &[StmtId],
        span: Span,
    ) -> HirStmtId {
        let selector = self.check_expr(selector_expr);
        let sel_ty = self.stage.exprs.get(selector).ty;
        let is_u32 = match self.stage.types.get(sel_ty) {
            Type::Scalar(ScalarTy::I32) => false,
            Type::Scalar(ScalarTy::U32) => true,
            _ => {
                let sp = self.stage.exprs.get(selector).span;
                self.emit_error(
                    DiagCode::TypeMismatch,
                    sp,
                    "switch selector must be a scalar `int` or `uint`",
                );
                false
            }
        };
        let mut pre = Vec::new();
        let selector = self.hoist_value_expr(selector, &mut pre, 0);

        let prev_scope = self.push_scope();
        self.switch_depth += 1;

        let mut arms: Vec<SwitchArm> = Vec::new();
        let mut seen_cases: BTreeSet<(u8, u32)> = BTreeSet::new();
        let mut has_default = false;

        for &stmt_id in body {
            let stmt = self.unit.stmts.get(stmt_id).clone();
            match stmt.kind {
                StmtKind::Case(case_expr_id) => {
                    let case_hir = self.check_expr(case_expr_id);
                    let case_ty = self.stage.exprs.get(case_hir).ty;
                    let case_val =
                        self.eval_switch_case_value(case_hir, case_ty, is_u32, stmt.span);
                    if let Some(cv) = case_val {
                        if !seen_cases.insert(switch_case_key(cv)) {
                            self.emit_error(
                                DiagCode::RedeclaredIdentifier,
                                stmt.span,
                                "duplicate `case` label in `switch` statement",
                            );
                        } else {
                            arms.push(SwitchArm {
                                value: cv,
                                body: Vec::new(),
                                fall_through: false,
                                span: stmt.span,
                            });
                        }
                    }
                }
                StmtKind::Default => {
                    if has_default {
                        self.emit_error(
                            DiagCode::RedeclaredIdentifier,
                            stmt.span,
                            "duplicate `default` label in `switch` statement",
                        );
                    } else {
                        has_default = true;
                        arms.push(SwitchArm {
                            value: SwitchCaseValue::Default,
                            body: Vec::new(),
                            fall_through: false,
                            span: stmt.span,
                        });
                    }
                }
                StmtKind::Decl(decl_id) => {
                    let decls = self.check_local_decl(decl_id);
                    if let Some(arm) = arms.last_mut() {
                        arm.body.extend(decls);
                    } else {
                        self.emit_error(
                            DiagCode::UnexpectedToken,
                            stmt.span,
                            "declarations are not allowed in a `switch` body before the first `case` or `default` label",
                        );
                    }
                }
                _ => {
                    let checked = self.check_stmt(stmt_id);
                    if let Some(arm) = arms.last_mut() {
                        arm.body.push(checked);
                    } else {
                        self.emit_error(
                            DiagCode::UnexpectedToken,
                            stmt.span,
                            "statements are not allowed in a `switch` body before the first `case` or `default` label",
                        );
                    }
                }
            }
        }

        self.switch_depth -= 1;
        self.pop_scope(prev_scope);

        let arm_count = arms.len();
        for i in 0..arm_count {
            let is_last = i + 1 == arm_count;
            let terminates = self.block_terminates(&arms[i].body);
            arms[i].fall_through = !is_last && !terminates;
        }

        let sw_stmt = self.alloc_stmt(HirStmtKind::Switch { selector, arms }, span);
        if !pre.is_empty() {
            pre.push(sw_stmt);
            self.alloc_stmt(HirStmtKind::Block(pre), span)
        } else {
            sw_stmt
        }
    }

    fn eval_switch_case_value(
        &mut self,
        case_hir: HirExprId,
        case_ty: crate::types::TypeId,
        selector_is_u32: bool,
        span: Span,
    ) -> Option<SwitchCaseValue> {
        match self.stage.types.get(case_ty) {
            Type::Scalar(ScalarTy::I32 | ScalarTy::U32) => {}
            _ => {
                self.emit_error(
                    DiagCode::TypeMismatch,
                    span,
                    "`case` label must be a scalar integer constant expression",
                );
                return None;
            }
        }

        let before = self.diags.as_slice().len();
        let Some(val) = self.eval_const_hir(case_hir) else {
            if self.diags.as_slice().len() == before {
                self.emit_error(
                    DiagCode::NotConstExpr,
                    span,
                    "`case` label must be a constant expression",
                );
            }
            return None;
        };

        match (selector_is_u32, val) {
            (false, ConstValue::I32(v)) => Some(SwitchCaseValue::I32(v)),
            (true, ConstValue::U32(v)) => Some(SwitchCaseValue::U32(v)),
            (true, ConstValue::I32(v)) => Some(SwitchCaseValue::U32(v as u32)),
            (false, ConstValue::U32(_)) => {
                self.emit_error(
                    DiagCode::TypeMismatch,
                    span,
                    "`uint` case label cannot match `int` switch selector",
                );
                None
            }
            _ => {
                self.emit_error(
                    DiagCode::TypeMismatch,
                    span,
                    "`case` label must evaluate to an integer constant",
                );
                None
            }
        }
    }

    fn block_terminates(&self, stmts: &[HirStmtId]) -> bool {
        let Some(&last) = stmts.last() else {
            return false;
        };
        match &self.stage.stmts.get(last).kind {
            HirStmtKind::Break
            | HirStmtKind::Continue
            | HirStmtKind::Return(_)
            | HirStmtKind::Discard => true,
            HirStmtKind::Block(inner) => self.block_terminates(inner),
            HirStmtKind::If {
                then_body,
                else_body,
                ..
            } => {
                !else_body.is_empty()
                    && self.block_terminates(then_body)
                    && self.block_terminates(else_body)
            }
            _ => false,
        }
    }

    fn is_stmt_only_builtin(b: BuiltinFn) -> bool {
        BarrierMask::from_builtin(b).is_some()
            || matches!(
                b,
                BuiltinFn::ImageStore
                    | BuiltinFn::EmitVertex
                    | BuiltinFn::EndPrimitive
                    | BuiltinFn::EmitStreamVertex
                    | BuiltinFn::EndStreamPrimitive
            )
    }

    pub(super) fn expr_contains_stmt_builtin(&self, expr_id: HirExprId) -> bool {
        let mut pending = vec![(expr_id, false)];
        let mut visited = BTreeSet::new();
        while let Some((id, discarded)) = pending.pop() {
            if !visited.insert((id, discarded)) {
                continue;
            }
            if self.out_call_args.contains_key(&id) {
                return true;
            }
            let kind = &self.stage.exprs.get(id).kind;
            match kind {
                HirExprKind::Call {
                    target: CallTarget::Builtin(b),
                    args,
                } => {
                    if Self::is_stmt_only_builtin(*b)
                        || (discarded && b.is_image_atomic())
                        || (*b == BuiltinFn::ImageLoad
                            && matches!(args.as_slice(), [image, coord]
                                if self.split_coord_needs_spill(self.stage.exprs.get(*image).ty, *coord)))
                    {
                        return true;
                    }
                    pending.extend(args.iter().map(|&arg| (arg, false)));
                }
                HirExprKind::Sequence(items) => {
                    if let Some((&last, prefix)) = items.split_last() {
                        pending.push((last, discarded));
                        pending.extend(prefix.iter().map(|&item| (item, true)));
                    }
                }
                HirExprKind::Ternary {
                    cond,
                    then_expr,
                    else_expr,
                } => {
                    pending.extend([
                        (*cond, false),
                        (*then_expr, discarded),
                        (*else_expr, discarded),
                    ]);
                }
                HirExprKind::ImageAtomic { .. }
                | HirExprKind::LoadImage {
                    coord_capture: Some(_),
                    ..
                } => {}
                _ => crate::hir_walk::for_each_expr_child(kind, &mut |child| {
                    pending.push((child, false));
                }),
            }
        }
        false
    }

    fn alloc_hoist_temp(&mut self, ty: TypeId, span: Span) -> SymbolId {
        let id = self.hoist_temp_counter;
        self.hoist_temp_counter = self.hoist_temp_counter.saturating_add(1);
        self.stage.symbols.symbols.alloc(Symbol::new(
            format!("__hoist_{id}"),
            ty,
            SymbolKind::Local,
            span,
        ))
    }

    pub(super) fn is_spillable_ty(&self, ty: TypeId) -> bool {
        if ty == self.ty_void || self.stage.types.is_opaque(ty, self.limits.max_type_depth) {
            return false;
        }
        match self.stage.types.get(ty) {
            Type::Array {
                size: ArraySize::Runtime,
                ..
            } => false,
            Type::Struct(def) if def.is_interface_block => false,
            _ => true,
        }
    }

    fn spill_expr_to_temp(&mut self, expr_id: HirExprId, out: &mut Vec<HirStmtId>) -> HirExprId {
        let expr = self.stage.exprs.get(expr_id);
        if matches!(expr.kind, HirExprKind::Const(_) | HirExprKind::ZeroValue) {
            return expr_id;
        }
        let ty = expr.ty;
        let span = expr.span;
        if !self.is_spillable_ty(ty) {
            return expr_id;
        }
        let tmp = self.alloc_hoist_temp(ty, span);
        out.push(self.alloc_stmt(
            HirStmtKind::LocalDecl {
                symbol: tmp,
                init: Some(expr_id),
            },
            span,
        ));
        self.alloc_expr(HirExprKind::Symbol(tmp), ty, span)
    }

    pub(super) fn split_coord_needs_spill(&self, img_ty: TypeId, coord: HirExprId) -> bool {
        if !matches!(
            self.stage.types.get(img_ty),
            Type::Image {
                arrayed: true,
                dim: ImageDim::D1 | ImageDim::D2,
                ..
            } | Type::Image {
                dim: ImageDim::Cube,
                ..
            }
        ) {
            return false;
        }
        let expr = self.stage.exprs.get(coord);
        match &expr.kind {
            HirExprKind::Const(_) | HirExprKind::ZeroValue | HirExprKind::Symbol(_) => false,
            HirExprKind::Compose { components, .. } => {
                let Type::Vector { scalar, size } = *self.stage.types.get(expr.ty) else {
                    return true;
                };
                components.len() != size.count() as usize
                    || components.iter().any(|&part| {
                        *self.stage.types.get(self.stage.exprs.get(part).ty) != Type::Scalar(scalar)
                    })
            }
            _ => true,
        }
    }

    fn spill_split_coord_if_needed(
        &mut self,
        img_ty: TypeId,
        coord: HirExprId,
        out: &mut Vec<HirStmtId>,
    ) -> HirExprId {
        if self.split_coord_needs_spill(img_ty, coord) {
            self.spill_expr_to_temp(coord, out)
        } else {
            coord
        }
    }

    fn call_lvalue_mask(&self, target: &CallTarget, arg_count: usize) -> Vec<bool> {
        let mut mask = vec![false; arg_count];
        match target {
            CallTarget::User(fid) => {
                let sig_id = self.stage.functions.get(*fid).sig;
                for (i, p) in self
                    .stage
                    .symbols
                    .func_sigs
                    .get(sig_id)
                    .params
                    .iter()
                    .enumerate()
                {
                    if i < mask.len() && matches!(p.dir, ParamDir::Out | ParamDir::InOut) {
                        mask[i] = true;
                    }
                }
            }
            CallTarget::Builtin(b) => {
                for (i, place) in mask.iter_mut().enumerate() {
                    *place = b.param_dir(i) != ParamDir::In;
                }
            }
            CallTarget::TypeCtor(_) => {}
        }
        mask
    }

    fn hoist_lvalue_expr(
        &mut self,
        expr_id: HirExprId,
        spill_indices: bool,
        out: &mut Vec<HirStmtId>,
        depth: usize,
    ) -> HirExprId {
        if !spill_indices && !self.expr_contains_stmt_builtin(expr_id) {
            return expr_id;
        }
        if depth > self.limits.max_parse_depth.saturating_mul(2) {
            return self.hoist_depth_error(expr_id);
        }
        let expr = self.stage.exprs.get(expr_id).clone();
        match expr.kind {
            HirExprKind::Field { base, field_index } => {
                let base = self.hoist_lvalue_expr(base, spill_indices, out, depth + 1);
                self.alloc_expr(HirExprKind::Field { base, field_index }, expr.ty, expr.span)
            }
            HirExprKind::Swizzle { base, indices, len } => {
                let base = self.hoist_lvalue_expr(base, spill_indices, out, depth + 1);
                self.alloc_expr(
                    HirExprKind::Swizzle { base, indices, len },
                    expr.ty,
                    expr.span,
                )
            }
            HirExprKind::Index { base, index } => {
                let index_needs_hoist = self.expr_contains_stmt_builtin(index);
                let base = self.hoist_lvalue_expr(
                    base,
                    spill_indices || index_needs_hoist,
                    out,
                    depth + 1,
                );
                let mut index = self.hoist_value_expr(index, out, depth + 1);
                if spill_indices {
                    index = self.spill_expr_to_temp(index, out);
                }
                self.alloc_expr(HirExprKind::Index { base, index }, expr.ty, expr.span)
            }
            _ => expr_id,
        }
    }

    fn clone_lvalue_expr(&mut self, expr_id: HirExprId, depth: usize) -> HirExprId {
        if depth > self.limits.max_parse_depth.saturating_mul(2) {
            return self.hoist_depth_error(expr_id);
        }
        let expr = self.stage.exprs.get(expr_id).clone();
        match expr.kind {
            HirExprKind::Symbol(s) => self.alloc_expr(HirExprKind::Symbol(s), expr.ty, expr.span),
            HirExprKind::Const(c) => self.alloc_expr(HirExprKind::Const(c), expr.ty, expr.span),
            HirExprKind::Field { base, field_index } => {
                let base = self.clone_lvalue_expr(base, depth + 1);
                self.alloc_expr(HirExprKind::Field { base, field_index }, expr.ty, expr.span)
            }
            HirExprKind::Swizzle { base, indices, len } => {
                let base = self.clone_lvalue_expr(base, depth + 1);
                self.alloc_expr(
                    HirExprKind::Swizzle { base, indices, len },
                    expr.ty,
                    expr.span,
                )
            }
            HirExprKind::Index { base, index } => {
                let base = self.clone_lvalue_expr(base, depth + 1);
                let index = self.clone_lvalue_expr(index, depth + 1);
                self.alloc_expr(HirExprKind::Index { base, index }, expr.ty, expr.span)
            }
            _ => expr_id,
        }
    }

    fn hoist_expr_list(
        &mut self,
        items: &mut [HirExprId],
        lvalue_mask: Option<&[bool]>,
        out: &mut Vec<HirStmtId>,
        depth: usize,
    ) {
        let Some(last_hoist) = items
            .iter()
            .rposition(|&e| self.expr_contains_stmt_builtin(e))
        else {
            return;
        };
        for i in 0..=last_hoist {
            let is_lvalue = lvalue_mask.and_then(|m| m.get(i).copied()).unwrap_or(false);
            let later_needs_hoist = i < last_hoist;
            if is_lvalue {
                items[i] = self.hoist_lvalue_expr(items[i], later_needs_hoist, out, depth + 1);
            } else {
                items[i] = self.hoist_value_expr(items[i], out, depth + 1);
                if later_needs_hoist {
                    items[i] = self.spill_expr_to_temp(items[i], out);
                }
            }
        }
    }

    fn hoist_depth_error(&mut self, expr_id: HirExprId) -> HirExprId {
        let span = self.stage.exprs.get(expr_id).span;
        self.emit_error(
            DiagCode::ParseDepthExceeded,
            span,
            "expression lowering exceeds maximum depth",
        );
        expr_id
    }

    // WARN(spec-reading): hoists value-position void/discarded-atomic comma operands left-to-right with short-circuit preservation, GLSL 4.60 §5.9
    pub(super) fn hoist_value_expr(
        &mut self,
        expr_id: HirExprId,
        out: &mut Vec<HirStmtId>,
        depth: usize,
    ) -> HirExprId {
        if !self.expr_contains_stmt_builtin(expr_id) {
            return expr_id;
        }
        if depth > self.limits.max_parse_depth.saturating_mul(2) {
            return self.hoist_depth_error(expr_id);
        }
        let expr = self.stage.exprs.get(expr_id).clone();
        match expr.kind {
            HirExprKind::Sequence(items) => {
                let Some((&last, prefix)) = items.split_last() else {
                    return expr_id;
                };
                for &item in prefix {
                    let item_span = self.stage.exprs.get(item).span;
                    self.lower_expr_into_stmts(item, item_span, out, depth + 1);
                }
                self.hoist_value_expr(last, out, depth + 1)
            }
            HirExprKind::Ternary {
                cond,
                then_expr,
                else_expr,
            } => {
                let cond = self.hoist_value_expr(cond, out, depth + 1);
                let arms_need_hoist = self.expr_contains_stmt_builtin(then_expr)
                    || self.expr_contains_stmt_builtin(else_expr);
                if !arms_need_hoist {
                    return self.alloc_expr(
                        HirExprKind::Ternary {
                            cond,
                            then_expr,
                            else_expr,
                        },
                        expr.ty,
                        expr.span,
                    );
                }
                if expr.ty == self.ty_void || !self.is_spillable_ty(expr.ty) {
                    let then_span = self.stage.exprs.get(then_expr).span;
                    let else_span = self.stage.exprs.get(else_expr).span;
                    let mut then_body = Vec::new();
                    self.lower_expr_into_stmts(then_expr, then_span, &mut then_body, depth + 1);
                    let mut else_body = Vec::new();
                    self.lower_expr_into_stmts(else_expr, else_span, &mut else_body, depth + 1);
                    out.push(self.alloc_stmt(
                        HirStmtKind::If {
                            cond,
                            then_body,
                            else_body,
                        },
                        expr.span,
                    ));
                    return self.alloc_expr(HirExprKind::ZeroValue, expr.ty, expr.span);
                }
                let tmp = self.alloc_hoist_temp(expr.ty, expr.span);
                out.push(self.alloc_stmt(
                    HirStmtKind::LocalDecl {
                        symbol: tmp,
                        init: None,
                    },
                    expr.span,
                ));

                let mut then_body = Vec::new();
                let then_val = self.hoist_value_expr(then_expr, &mut then_body, depth + 1);
                let then_lhs = self.alloc_expr(HirExprKind::Symbol(tmp), expr.ty, expr.span);
                let then_assign = self.alloc_expr(
                    HirExprKind::Assign {
                        op: AssignOp::Assign,
                        lhs: then_lhs,
                        rhs: then_val,
                    },
                    expr.ty,
                    expr.span,
                );
                then_body.push(self.alloc_stmt(HirStmtKind::Expr(then_assign), expr.span));

                let mut else_body = Vec::new();
                let else_val = self.hoist_value_expr(else_expr, &mut else_body, depth + 1);
                let else_lhs = self.alloc_expr(HirExprKind::Symbol(tmp), expr.ty, expr.span);
                let else_assign = self.alloc_expr(
                    HirExprKind::Assign {
                        op: AssignOp::Assign,
                        lhs: else_lhs,
                        rhs: else_val,
                    },
                    expr.ty,
                    expr.span,
                );
                else_body.push(self.alloc_stmt(HirStmtKind::Expr(else_assign), expr.span));

                out.push(self.alloc_stmt(
                    HirStmtKind::If {
                        cond,
                        then_body,
                        else_body,
                    },
                    expr.span,
                ));
                self.alloc_expr(HirExprKind::Symbol(tmp), expr.ty, expr.span)
            }
            HirExprKind::Binary {
                op: op @ (BinaryOp::LogAnd | BinaryOp::LogOr),
                lhs,
                rhs,
            } => {
                let lhs = self.hoist_value_expr(lhs, out, depth + 1);
                if !self.expr_contains_stmt_builtin(rhs) {
                    return self.alloc_expr(
                        HirExprKind::Binary { op, lhs, rhs },
                        expr.ty,
                        expr.span,
                    );
                }
                let tmp = self.alloc_hoist_temp(self.ty_bool, expr.span);
                out.push(self.alloc_stmt(
                    HirStmtKind::LocalDecl {
                        symbol: tmp,
                        init: Some(lhs),
                    },
                    expr.span,
                ));
                let mut rhs_body = Vec::new();
                let rhs_val = self.hoist_value_expr(rhs, &mut rhs_body, depth + 1);
                let tmp_lhs = self.alloc_expr(HirExprKind::Symbol(tmp), self.ty_bool, expr.span);
                let assign = self.alloc_expr(
                    HirExprKind::Assign {
                        op: AssignOp::Assign,
                        lhs: tmp_lhs,
                        rhs: rhs_val,
                    },
                    self.ty_bool,
                    expr.span,
                );
                rhs_body.push(self.alloc_stmt(HirStmtKind::Expr(assign), expr.span));

                let cond = self.alloc_expr(HirExprKind::Symbol(tmp), self.ty_bool, expr.span);
                let (then_body, else_body) = if op == BinaryOp::LogAnd {
                    (rhs_body, Vec::new())
                } else {
                    (Vec::new(), rhs_body)
                };
                out.push(self.alloc_stmt(
                    HirStmtKind::If {
                        cond,
                        then_body,
                        else_body,
                    },
                    expr.span,
                ));
                self.alloc_expr(HirExprKind::Symbol(tmp), self.ty_bool, expr.span)
            }
            HirExprKind::Binary { op, lhs, rhs } => {
                let mut pair = [lhs, rhs];
                self.hoist_expr_list(&mut pair, None, out, depth + 1);
                self.alloc_expr(
                    HirExprKind::Binary {
                        op,
                        lhs: pair[0],
                        rhs: pair[1],
                    },
                    expr.ty,
                    expr.span,
                )
            }
            HirExprKind::Assign { op, lhs, rhs } => {
                let rhs_needs_hoist = self.expr_contains_stmt_builtin(rhs);
                let lhs = self.hoist_lvalue_expr(lhs, rhs_needs_hoist, out, depth + 1);
                if rhs_needs_hoist && let Some(bin_op) = op.to_binary_op() {
                    let lhs_ty = self.stage.exprs.get(lhs).ty;
                    if self.is_spillable_ty(lhs_ty) {
                        let lhs_read = self.clone_lvalue_expr(lhs, 0);
                        let old_tmp = self.alloc_hoist_temp(lhs_ty, expr.span);
                        out.push(self.alloc_stmt(
                            HirStmtKind::LocalDecl {
                                symbol: old_tmp,
                                init: Some(lhs_read),
                            },
                            expr.span,
                        ));
                        let rhs = self.hoist_value_expr(rhs, out, depth + 1);
                        let old_ref =
                            self.alloc_expr(HirExprKind::Symbol(old_tmp), lhs_ty, expr.span);
                        let combined = self.alloc_expr(
                            HirExprKind::Binary {
                                op: bin_op,
                                lhs: old_ref,
                                rhs,
                            },
                            expr.ty,
                            expr.span,
                        );
                        return self.alloc_expr(
                            HirExprKind::Assign {
                                op: AssignOp::Assign,
                                lhs,
                                rhs: combined,
                            },
                            expr.ty,
                            expr.span,
                        );
                    }
                }
                let rhs = self.hoist_value_expr(rhs, out, depth + 1);
                self.alloc_expr(HirExprKind::Assign { op, lhs, rhs }, expr.ty, expr.span)
            }
            HirExprKind::Unary { op, operand } => {
                let operand = if matches!(
                    op,
                    UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec
                ) {
                    self.hoist_lvalue_expr(operand, false, out, depth + 1)
                } else {
                    self.hoist_value_expr(operand, out, depth + 1)
                };
                self.alloc_expr(HirExprKind::Unary { op, operand }, expr.ty, expr.span)
            }
            HirExprKind::Coerce { expr: inner, kind } => {
                let inner = self.hoist_value_expr(inner, out, depth + 1);
                self.alloc_expr(
                    HirExprKind::Coerce { expr: inner, kind },
                    expr.ty,
                    expr.span,
                )
            }
            HirExprKind::Field { base, field_index } => {
                let base = self.hoist_value_expr(base, out, depth + 1);
                self.alloc_expr(HirExprKind::Field { base, field_index }, expr.ty, expr.span)
            }
            HirExprKind::Swizzle { base, indices, len } => {
                let base = self.hoist_value_expr(base, out, depth + 1);
                self.alloc_expr(
                    HirExprKind::Swizzle { base, indices, len },
                    expr.ty,
                    expr.span,
                )
            }
            HirExprKind::RuntimeArrayLength { array } => {
                let array = self.hoist_value_expr(array, out, depth + 1);
                self.alloc_expr(
                    HirExprKind::RuntimeArrayLength { array },
                    expr.ty,
                    expr.span,
                )
            }
            HirExprKind::Index { base, index } => {
                let mut pair = [base, index];
                self.hoist_expr_list(&mut pair, None, out, depth + 1);
                self.alloc_expr(
                    HirExprKind::Index {
                        base: pair[0],
                        index: pair[1],
                    },
                    expr.ty,
                    expr.span,
                )
            }
            HirExprKind::Compose { ty, mut components } => {
                self.hoist_expr_list(&mut components, None, out, depth + 1);
                self.alloc_expr(HirExprKind::Compose { ty, components }, expr.ty, expr.span)
            }
            HirExprKind::Call { target, mut args } => {
                if self.out_call_args.contains_key(&expr_id) {
                    return self.lower_call_with_out_args(expr_id, true, out, depth);
                }
                let lvalue_mask = self.call_lvalue_mask(&target, args.len());
                self.hoist_expr_list(&mut args, Some(&lvalue_mask), out, depth + 1);
                if target == CallTarget::Builtin(BuiltinFn::ImageLoad) && args.len() == 2 {
                    let image = args[0];
                    let img_ty = self.stage.exprs.get(image).ty;
                    let source_coord = args[1];
                    let (coord_arg, deferred_init) = if self
                        .split_coord_needs_spill(img_ty, source_coord)
                        && !matches!(self.stage.exprs.get(image).kind, HirExprKind::Symbol(_))
                    {
                        let coord = self.stage.exprs.get(source_coord);
                        let (ty, span) = (coord.ty, coord.span);
                        let temp = self.alloc_hoist_temp(ty, span);
                        out.push(self.alloc_stmt(
                            HirStmtKind::LocalDecl {
                                symbol: temp,
                                init: None,
                            },
                            span,
                        ));
                        let lhs = self.alloc_expr(HirExprKind::Symbol(temp), ty, span);
                        let value = self.alloc_expr(HirExprKind::Symbol(temp), ty, span);
                        let init = self.alloc_expr(
                            HirExprKind::Assign {
                                op: AssignOp::Assign,
                                lhs,
                                rhs: source_coord,
                            },
                            ty,
                            span,
                        );
                        (value, Some(init))
                    } else {
                        (
                            self.spill_split_coord_if_needed(img_ty, source_coord, out),
                            None,
                        )
                    };
                    return self.build_image_load(
                        image,
                        coord_arg,
                        deferred_init,
                        expr.ty,
                        expr.span,
                    );
                }
                self.alloc_expr(HirExprKind::Call { target, args }, expr.ty, expr.span)
            }
            HirExprKind::LoadImage {
                image,
                coord,
                array_index,
                sample,
                level,
                coord_capture,
            } => {
                if coord_capture.is_some() {
                    return expr_id;
                }
                let mut items = vec![image, coord];
                if let Some(a) = array_index {
                    items.push(a);
                }
                if let Some(s) = sample {
                    items.push(s);
                }
                if let Some(l) = level {
                    items.push(l);
                }
                self.hoist_expr_list(&mut items, None, out, depth + 1);
                let mut it = items.into_iter();
                let image = it.next().unwrap_or(image);
                let coord = it.next().unwrap_or(coord);
                let array_index = array_index.map(|a| it.next().unwrap_or(a));
                let sample = sample.map(|s| it.next().unwrap_or(s));
                let level = level.map(|l| it.next().unwrap_or(l));
                self.alloc_expr(
                    HirExprKind::LoadImage {
                        image,
                        coord,
                        array_index,
                        sample,
                        level,
                        coord_capture: None,
                    },
                    expr.ty,
                    expr.span,
                )
            }
            HirExprKind::SampleImage {
                texture,
                sampler,
                coord,
                array_index,
                offset,
                lod,
                depth_ref,
                gather_component,
                clamp_to_edge,
            } => {
                let mut items = vec![texture, sampler, coord];
                if let Some(a) = array_index {
                    items.push(a);
                }
                if let Some(o) = offset {
                    items.push(o);
                }
                match lod {
                    SampleLod::Auto | SampleLod::Zero => {}
                    SampleLod::Exact(e) | SampleLod::Bias(e) => items.push(e),
                    SampleLod::Gradient { ddx, ddy } => {
                        items.push(ddx);
                        items.push(ddy);
                    }
                }
                if let Some(d) = depth_ref {
                    items.push(d);
                }
                self.hoist_expr_list(&mut items, None, out, depth + 1);
                let mut it = items.into_iter();
                let texture = it.next().unwrap_or(texture);
                let sampler = it.next().unwrap_or(sampler);
                let coord = it.next().unwrap_or(coord);
                let array_index = array_index.map(|a| it.next().unwrap_or(a));
                let offset = offset.map(|o| it.next().unwrap_or(o));
                let lod = match lod {
                    SampleLod::Auto => SampleLod::Auto,
                    SampleLod::Zero => SampleLod::Zero,
                    SampleLod::Exact(e) => SampleLod::Exact(it.next().unwrap_or(e)),
                    SampleLod::Bias(e) => SampleLod::Bias(it.next().unwrap_or(e)),
                    SampleLod::Gradient { ddx, ddy } => SampleLod::Gradient {
                        ddx: it.next().unwrap_or(ddx),
                        ddy: it.next().unwrap_or(ddy),
                    },
                };
                let depth_ref = depth_ref.map(|d| it.next().unwrap_or(d));
                self.alloc_expr(
                    HirExprKind::SampleImage {
                        texture,
                        sampler,
                        coord,
                        array_index,
                        offset,
                        lod,
                        depth_ref,
                        gather_component,
                        clamp_to_edge,
                    },
                    expr.ty,
                    expr.span,
                )
            }
            HirExprKind::ImageQuery { image, query } => {
                let mut items = vec![image];
                if let ImageQueryKind::Size { level: Some(l) } = query {
                    items.push(l);
                }
                self.hoist_expr_list(&mut items, None, out, depth + 1);
                let image = items[0];
                let query = match query {
                    ImageQueryKind::Size { level: Some(_) } => ImageQueryKind::Size {
                        level: items.get(1).copied(),
                    },
                    other => other,
                };
                self.alloc_expr(HirExprKind::ImageQuery { image, query }, expr.ty, expr.span)
            }
            HirExprKind::ImageAtomic { .. }
            | HirExprKind::Const(_)
            | HirExprKind::ZeroValue
            | HirExprKind::Symbol(_) => expr_id,
        }
    }

    fn lower_expr_stmt(&mut self, hir_expr: HirExprId, span: Span) -> HirStmtId {
        let mut stmts = Vec::new();
        self.lower_expr_into_stmts(hir_expr, span, &mut stmts, 0);
        match stmts.len() {
            0 => self.alloc_stmt(HirStmtKind::Empty, span),
            1 => stmts.remove(0),
            _ => self.alloc_stmt(HirStmtKind::Block(stmts), span),
        }
    }

    // WARN(spec-reading): lowers statement-position sequences/ternaries and delegates statement built-ins left-to-right, GLSL 4.60 §5.9
    fn lower_expr_into_stmts(
        &mut self,
        hir_expr: HirExprId,
        span: Span,
        out: &mut Vec<HirStmtId>,
        depth: usize,
    ) {
        if depth > self.limits.max_parse_depth.saturating_mul(2) {
            self.hoist_depth_error(hir_expr);
            out.push(self.alloc_stmt(HirStmtKind::Empty, span));
            return;
        }
        match self.stage.exprs.get(hir_expr).kind.clone() {
            HirExprKind::Sequence(items) => {
                for item in items {
                    let item_span = self.stage.exprs.get(item).span;
                    self.lower_expr_into_stmts(item, item_span, out, depth + 1);
                }
            }
            HirExprKind::Ternary {
                cond,
                then_expr,
                else_expr,
            } => {
                let cond_expr = self.hoist_value_expr(cond, out, depth + 1);
                let then_span = self.stage.exprs.get(then_expr).span;
                let else_span = self.stage.exprs.get(else_expr).span;
                let mut then_body = Vec::new();
                self.lower_expr_into_stmts(then_expr, then_span, &mut then_body, depth + 1);
                let mut else_body = Vec::new();
                self.lower_expr_into_stmts(else_expr, else_span, &mut else_body, depth + 1);
                out.push(self.alloc_stmt(
                    HirStmtKind::If {
                        cond: cond_expr,
                        then_body,
                        else_body,
                    },
                    span,
                ));
            }
            _ => {
                if self.out_call_args.contains_key(&hir_expr) {
                    let _ = self.lower_call_with_out_args(hir_expr, false, out, depth);
                } else if let Some(special) =
                    self.try_lower_stmt_builtin(hir_expr, span, out, depth)
                {
                    out.push(special);
                } else {
                    let hoisted = self.hoist_value_expr(hir_expr, out, depth + 1);
                    out.push(self.alloc_stmt(HirStmtKind::Expr(hoisted), span));
                }
            }
        }
    }

    fn lower_call_with_out_args(
        &mut self,
        call_id: HirExprId,
        want_value: bool,
        out: &mut Vec<HirStmtId>,
        depth: usize,
    ) -> HirExprId {
        let Some(out_args) = self.out_call_args.get(&call_id).cloned() else {
            return call_id;
        };
        let expr = self.stage.exprs.get(call_id).clone();
        let HirExprKind::Call { target, mut args } = expr.kind else {
            return call_id;
        };

        let last_side_emit = (0..args.len()).rposition(|i| {
            out_args.iter().any(|c| c.index == i && c.needs_temp)
                || self.expr_contains_stmt_builtin(args[i])
        });
        let mut post_copy_outs = Vec::with_capacity(out_args.len());

        for i in 0..args.len() {
            if let Some(arg_spec) = out_args.iter().find(|c| c.index == i) {
                if !arg_spec.needs_temp {
                    continue;
                }
                let arg_span = self.stage.exprs.get(args[i]).span;
                // GLSL 4.60 §6.1.1: evaluate l-value indices once before the call.
                let lvalue_arg = self.hoist_lvalue_expr(args[i], true, out, depth + 1);
                let tmp = self.alloc_hoist_temp(arg_spec.param_ty, arg_span);
                let init = if arg_spec.dir == ParamDir::InOut {
                    let read_lhs = self.clone_lvalue_expr(lvalue_arg, 0);
                    Some(self.apply_operand_conv(read_lhs, arg_spec.copy_in, arg_span))
                } else {
                    None
                };
                out.push(self.alloc_stmt(HirStmtKind::LocalDecl { symbol: tmp, init }, arg_span));
                args[i] = self.alloc_expr(HirExprKind::Symbol(tmp), arg_spec.param_ty, arg_span);
                post_copy_outs.push((lvalue_arg, tmp, arg_spec, arg_span));
            } else {
                let mut val = self.hoist_value_expr(args[i], out, depth + 1);
                if last_side_emit.is_some_and(|last| i < last) {
                    val = self.spill_expr_to_temp(val, out);
                }
                args[i] = val;
            }
        }

        let save_result = want_value && expr.ty != self.ty_void;
        if save_result && !self.is_spillable_ty(expr.ty) {
            self.emit_error(
                DiagCode::UnsupportedFeature,
                expr.span,
                "cannot save the result of a call that requires output copy-back",
            );
            return self.error_expr(expr.span);
        }
        let exact_call = self.alloc_expr(HirExprKind::Call { target, args }, expr.ty, expr.span);
        let result_expr = if save_result {
            let res_tmp = self.alloc_hoist_temp(expr.ty, expr.span);
            out.push(self.alloc_stmt(
                HirStmtKind::LocalDecl {
                    symbol: res_tmp,
                    init: Some(exact_call),
                },
                expr.span,
            ));
            self.alloc_expr(HirExprKind::Symbol(res_tmp), expr.ty, expr.span)
        } else {
            out.push(self.alloc_stmt(HirStmtKind::Expr(exact_call), expr.span));
            self.alloc_expr(HirExprKind::ZeroValue, expr.ty, expr.span)
        };

        // WARN(spec-reading): copies out/inout arguments back in left-to-right parameter order when aliasing, GLSL 4.60 §6.1.1
        for (lvalue_arg, tmp, arg_spec, arg_span) in post_copy_outs {
            let tmp_ref = self.alloc_expr(HirExprKind::Symbol(tmp), arg_spec.param_ty, arg_span);
            let rhs = self.apply_operand_conv(tmp_ref, arg_spec.copy_out, arg_span);
            let assign = self.alloc_expr(
                HirExprKind::Assign {
                    op: AssignOp::Assign,
                    lhs: lvalue_arg,
                    rhs,
                },
                arg_spec.arg_ty,
                arg_span,
            );
            out.push(self.alloc_stmt(HirStmtKind::Expr(assign), arg_span));
        }

        result_expr
    }

    pub(super) fn wrap_global_init_in_helper(&mut self, init_expr: HirExprId) -> HirExprId {
        let expr = self.stage.exprs.get(init_expr);
        let ret_ty = expr.ty;
        let span = expr.span;
        let id = self.hoist_temp_counter;
        self.hoist_temp_counter = self.hoist_temp_counter.saturating_add(1);
        let name = format!("__hoist_ginit_{id}");

        let mut body = Vec::new();
        let val = self.hoist_value_expr(init_expr, &mut body, 0);
        body.push(self.alloc_stmt(HirStmtKind::Return(Some(val)), span));

        let sig_id = self.stage.symbols.func_sigs.alloc(FunctionSig {
            name: name.clone(),
            params: Vec::new(),
            ret_ty,
            span,
            has_body: true,
        });
        let fid = self.stage.functions.alloc(HirFunction {
            name,
            sig: sig_id,
            params: Vec::new(),
            ret_ty,
            body,
            span,
            reachable: false,
            writes_storage: false,
        });
        self.sig_to_func.insert(sig_id, fid);
        self.alloc_expr(
            HirExprKind::Call {
                target: CallTarget::User(fid),
                args: Vec::new(),
            },
            ret_ty,
            span,
        )
    }

    fn eval_geom_stream_arg(
        &mut self,
        args: &[HirExprId],
        builtin_name: &str,
        span: Span,
    ) -> Option<u32> {
        let Some(&arg) = args.first() else {
            self.emit_error(
                DiagCode::TypeMismatch,
                span,
                format!("`{builtin_name}` requires a constant integer stream argument"),
            );
            return None;
        };
        let arg_span = self.stage.exprs.get(arg).span;
        let arg_ty = self.stage.exprs.get(arg).ty;
        if !matches!(
            self.stage.types.get(arg_ty),
            Type::Scalar(ScalarTy::I32 | ScalarTy::U32)
        ) {
            self.emit_error(
                DiagCode::TypeMismatch,
                arg_span,
                format!("`{builtin_name}` stream argument must be a scalar integer constant"),
            );
            return None;
        }
        let errors_before = self.error_count();
        let Some(stream) = self.eval_const_u32_hir(arg) else {
            if self.error_count() == errors_before {
                if self.is_syntactically_const_hir(arg) {
                    self.emit_error(
                        DiagCode::InvalidLayoutQualifier,
                        arg_span,
                        format!("`{builtin_name}` stream argument must be a non-negative integer constant"),
                    );
                } else {
                    self.emit_error(
                        DiagCode::NotConstExpr,
                        arg_span,
                        format!(
                            "`{builtin_name}` stream argument must be a constant integer expression"
                        ),
                    );
                }
            }
            return None;
        };
        if stream != 0 {
            self.emit_error(
                DiagCode::UnsupportedFeature,
                arg_span,
                format!(
                    "`{builtin_name}` stream {stream} is not supported (only stream 0 is supported)"
                ),
            );
            return None;
        }
        Some(stream)
    }

    fn try_lower_stmt_builtin(
        &mut self,
        expr_id: HirExprId,
        span: Span,
        out: &mut Vec<HirStmtId>,
        depth: usize,
    ) -> Option<HirStmtId> {
        let (builtin, mut args) = match &self.stage.exprs.get(expr_id).kind {
            HirExprKind::Call {
                target: CallTarget::Builtin(b),
                args,
            } => (*b, args.clone()),
            _ => return None,
        };

        // WARN(spec-reading): lowers barrier built-ins via BarrierMask::from_builtin (subgroupBarrier is execution-only, no memory flags), GLSL 4.60 no rule found
        if let Some(mask) = BarrierMask::from_builtin(builtin) {
            return Some(self.alloc_stmt(HirStmtKind::Barrier(mask), span));
        }

        let kind = match builtin {
            BuiltinFn::EmitVertex => HirStmtKind::EmitVertex { stream: 0 },
            BuiltinFn::EndPrimitive => HirStmtKind::EndPrimitive { stream: 0 },
            BuiltinFn::EmitStreamVertex => {
                let Some(stream) = self.eval_geom_stream_arg(&args, "EmitStreamVertex", span)
                else {
                    return Some(self.alloc_stmt(HirStmtKind::Empty, span));
                };
                HirStmtKind::EmitVertex { stream }
            }
            BuiltinFn::EndStreamPrimitive => {
                let Some(stream) = self.eval_geom_stream_arg(&args, "EndStreamPrimitive", span)
                else {
                    return Some(self.alloc_stmt(HirStmtKind::Empty, span));
                };
                HirStmtKind::EndPrimitive { stream }
            }
            BuiltinFn::ImageStore if args.len() >= 3 => {
                let img_ty = self.stage.exprs.get(args[0]).ty;
                if args.len() != 3
                    || matches!(
                        self.stage.types.get(img_ty),
                        Type::Image {
                            multisampled: true,
                            ..
                        }
                    )
                {
                    self.emit_error(
                        DiagCode::UnsupportedFeature,
                        span,
                        "`imageStore` on multisampled storage images is not supported",
                    );
                    return Some(self.alloc_stmt(HirStmtKind::Empty, span));
                }
                self.hoist_expr_list(&mut args, None, out, depth + 1);
                let image = args[0];
                let coord_arg = self.spill_split_coord_if_needed(img_ty, args[1], out);
                // WARN(spec-reading): splits non-arrayed imageCube ivec3 into 2D face coord + face index via split_hir_image_coord_in, GLSL 4.60 §8.12
                let (coord, array_index) = match split_hir_image_coord_in(
                    &mut self.stage.types,
                    &mut self.stage.exprs,
                    img_ty,
                    coord_arg,
                    span,
                ) {
                    Ok(split) => split,
                    Err(err) => {
                        self.emit_error(err.code, span, err.message);
                        (coord_arg, None)
                    }
                };
                HirStmtKind::ImageStore {
                    image,
                    coord,
                    array_index,
                    value: args[2],
                }
            }
            _ => return None,
        };

        Some(self.alloc_stmt(kind, span))
    }
}

// WARN(spec-reading): statement conditions require scalar bool, GLSL 4.60 §§6.2–6.3
pub(crate) fn check_condition_type(types: &TypeArena, ty: TypeId) -> Result<(), TypeCheckError> {
    if !is_scalar_bool(types, ty) {
        return Err(TypeCheckError::type_mismatch(
            "condition expression must have type `bool`",
        ));
    }
    Ok(())
}

fn switch_case_key(v: SwitchCaseValue) -> (u8, u32) {
    match v {
        SwitchCaseValue::I32(i) => (0, i as u32),
        SwitchCaseValue::U32(u) => (1, u),
        SwitchCaseValue::Default => (2, 0),
    }
}
