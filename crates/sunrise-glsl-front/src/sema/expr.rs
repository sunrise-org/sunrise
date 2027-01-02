use crate::arena::Arena;
use crate::ast::{
    AssignOp, BinaryOp, ExprId, ExprKind, Initializer, ParamDir, TypeSpecId, UnaryOp,
};
use crate::diag::{DiagCode, DiagnosticBag, DialectLeniency};
use crate::hir::{
    CallTarget, Coercion, HirExpr, HirExprId, HirExprKind, HirFunction, HirStmt, HirStmtKind,
    ImageQueryKind, TypedStage,
};
use crate::hir_walk::expr_has_side_effects_in;
use crate::limits::Limits;
use crate::lower::hir_build::split_hir_image_coord_in;
use crate::lower::stage_wrapper::type_needs_matrix_storage_lowering;
use crate::sema::builtins::{
    BuiltinContext, BuiltinOverload, BuiltinRestriction, BuiltinVarInfo, lookup_builtin_overloads,
    lookup_builtin_var,
};
use crate::sema::check::{OutCallArg, StageChecker};
use crate::sema::layout::compute_type_layout;
use crate::sema::overload::{
    OverloadCandidate, ResolvedOverload, implicit_conversion, resolve_overload,
};
use crate::span::Span;
use crate::stage::{StageKind, VersionDirective};
use crate::sym::{
    BuiltinFn, ConstValue, FunctionSig, ParamSig, Symbol, SymbolArena, SymbolId, SymbolKind,
};
use crate::types::{ArraySize, LayoutRule, ScalarTy, Type, TypeArena, TypeEqOpts, TypeId, VecSize};

const OTHER_STAGE_PROBES: [StageKind; 6] = [
    StageKind::Vertex,
    StageKind::TessControl,
    StageKind::TessEvaluation,
    StageKind::Geometry,
    StageKind::Fragment,
    StageKind::Compute,
];

impl StageChecker<'_, '_> {
    pub(super) fn check_expr(&mut self, expr_id: ExprId) -> HirExprId {
        let expr = self.unit.exprs.get(expr_id).clone();
        let max_depth = self.limits.max_parse_depth.saturating_mul(2);
        if self.depth >= max_depth {
            self.emit_error(
                DiagCode::ParseDepthExceeded,
                expr.span,
                "expression nesting exceeds maximum depth",
            );
            return self.error_expr(expr.span);
        }
        self.depth += 1;
        let result = self.check_expr_inner(expr.kind, expr.span);
        self.depth -= 1;
        result
    }

    fn check_expr_inner(&mut self, kind: ExprKind, span: Span) -> HirExprId {
        match kind {
            ExprKind::BoolLit(v) => {
                self.alloc_expr(HirExprKind::Const(ConstValue::Bool(v)), self.ty_bool, span)
            }
            ExprKind::IntLit(v) => {
                self.alloc_expr(HirExprKind::Const(ConstValue::I32(v)), self.ty_i32, span)
            }
            ExprKind::UintLit(v) => {
                self.alloc_expr(HirExprKind::Const(ConstValue::U32(v)), self.ty_u32, span)
            }
            ExprKind::FloatLit(v) => {
                if !v.is_finite() {
                    self.emit_error(
                        DiagCode::NonFiniteConstExpr,
                        span,
                        "floating-point literal is not finite",
                    );
                    return self.alloc_expr(
                        HirExprKind::Const(ConstValue::F32(0.0)),
                        self.ty_f32,
                        span,
                    );
                }
                self.alloc_expr(HirExprKind::Const(ConstValue::F32(v)), self.ty_f32, span)
            }
            ExprKind::DoubleLit(v) => {
                if !v.is_finite() {
                    self.emit_error(
                        DiagCode::NonFiniteConstExpr,
                        span,
                        "double-precision literal is not finite",
                    );
                    return self.alloc_expr(
                        HirExprKind::Const(ConstValue::F64(0.0)),
                        self.ty_f64,
                        span,
                    );
                }
                self.alloc_expr(HirExprKind::Const(ConstValue::F64(v)), self.ty_f64, span)
            }
            ExprKind::Ident(name) => self.check_ident(&name, span),
            ExprKind::Unary { op, operand } => self.check_unary(op, operand, span),
            ExprKind::Binary { op, lhs, rhs } => self.check_binary(op, lhs, rhs, span),
            ExprKind::Assign { op, lhs, rhs } => self.check_assign(op, lhs, rhs, span),
            ExprKind::Ternary {
                cond,
                then_expr,
                else_expr,
            } => self.check_ternary(cond, then_expr, else_expr, span),
            ExprKind::Call { callee, args } => self.check_call(&callee, &args, span),
            ExprKind::TypeCtor { ty, args } => self.check_type_ctor_spec(ty, &args, span),
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => self.check_method_call(receiver, &method, &args, span),
            ExprKind::Index { base, index } => self.check_index(base, index, span),
            ExprKind::Field { base, field } => self.check_field(base, &field, span),
            ExprKind::Sequence(items) => self.check_sequence(&items, span),
        }
    }

    fn check_ident(&mut self, name: &str, span: Span) -> HirExprId {
        if let Some(sym_id) = self.lookup_value(name) {
            let ty = self.stage.symbols.symbols.get(sym_id).ty;
            return self.alloc_expr(HirExprKind::Symbol(sym_id), ty, span);
        }

        if let Some(lookup) = self.host.as_ref().map(|host| host.lookup_global) {
            match lookup(self.stage, name, span) {
                Ok(Some(expr)) => return expr,
                Ok(None) => self.emit_error(
                    DiagCode::UndeclaredIdentifier,
                    span,
                    format!("undeclared identifier `{name}`"),
                ),
                Err(error) => self.emit_error(error.code, span, error.message),
            }
            return self.error_expr(span);
        }

        let ctx = self.builtin_context(span);
        if let Some(info) = lookup_builtin_var(name, &ctx, &mut self.stage.types) {
            if !self.check_builtin_availability(name, span, &info.availability) {
                return self.alloc_expr(HirExprKind::ZeroValue, info.ty, span);
            }
            if let Some(const_val) = info.const_value {
                return self.alloc_expr(HirExprKind::Const(const_val), info.ty, span);
            }
            let catalog_ty = info.ty;
            let sym_id = self.intern_builtin_var(info);
            self.record_builtin_symbol_use(sym_id, span);
            let ty = self.builtin_symbol_type(sym_id, catalog_ty);
            return self.alloc_expr(HirExprKind::Symbol(sym_id), ty, span);
        }

        // Synthesize undeclared routed uniforms (e.g. draw-group uniforms allowed without declaration).
        let routed_val_ty = self.env.uniforms.route_groups.iter().find_map(|group| {
            if group.allow_undeclared.iter().any(|u| u == name) {
                group
                    .members
                    .iter()
                    .find(|(m, _)| m == name)
                    .map(|(_, val_ty)| *val_ty)
            } else {
                None
            }
        });
        if let Some(val_ty) = routed_val_ty {
            let ty = self.stage.types.intern_value_ty(val_ty);
            let sym_id = self.stage.symbols.symbols.alloc(Symbol::new(
                name,
                ty,
                SymbolKind::UniformLoose,
                Span::SYNTHETIC,
            ));
            self.stage
                .symbols
                .scopes
                .get_mut(self.global_scope)
                .values
                .insert(name.to_owned(), sym_id);
            self.stage.globals.push(sym_id);
            return self.alloc_expr(HirExprKind::Symbol(sym_id), ty, span);
        }

        let implicit_val_ty = if self.stage.stage == StageKind::Vertex {
            self.env
                .vertex
                .implicit_inputs
                .iter()
                .find(|imp| imp.name == name)
                .map(|imp| imp.ty)
        } else {
            None
        };
        if let Some(val_ty) = implicit_val_ty {
            let ty = self.stage.types.intern_value_ty(val_ty);
            let sym_id = self.stage.symbols.symbols.alloc(Symbol::new(
                name,
                ty,
                SymbolKind::StageInput,
                Span::SYNTHETIC,
            ));
            self.stage
                .symbols
                .scopes
                .get_mut(self.global_scope)
                .values
                .insert(name.to_owned(), sym_id);
            self.stage.globals.push(sym_id);
            return self.alloc_expr(HirExprKind::Symbol(sym_id), ty, span);
        }

        if self.current_func.is_some()
            && let Some(other_info) = self.lookup_other_stage_builtin_var(name, span)
        {
            let stage = self.stage.stage;
            self.report_unavailable_stage_builtin(
                span,
                format!("built-in variable `{name}` is not available in {stage:?} stage"),
            );
            return self.alloc_expr(HirExprKind::ZeroValue, other_info.ty, span);
        }

        self.emit_error(
            DiagCode::UndeclaredIdentifier,
            span,
            format!("undeclared identifier `{name}`"),
        );
        self.error_expr(span)
    }

    fn lookup_other_stage_builtin_var(&mut self, name: &str, span: Span) -> Option<BuiltinVarInfo> {
        let ctx = self.builtin_context(span);
        for stage in OTHER_STAGE_PROBES {
            if stage == ctx.stage {
                continue;
            }
            let probe = BuiltinContext {
                stage,
                gl_in_extent: None,
                gl_out_extent: None,
                ..ctx
            };
            if let Some(info) = lookup_builtin_var(name, &probe, &mut self.stage.types)
                && !info.availability.iter().any(compatibility_denied)
            {
                return Some(info);
            }
            if !ctx.version.is_compatibility() && !ctx.force_compatibility_builtins {
                let legacy = BuiltinContext {
                    version: VersionDirective::default(),
                    ..probe
                };
                if let Some(info) = lookup_builtin_var(name, &legacy, &mut self.stage.types) {
                    return Some(info);
                }
            }
        }
        None
    }

    fn lookup_other_stage_builtin_overloads(
        &mut self,
        name: &str,
        span: Span,
    ) -> Vec<BuiltinOverload> {
        let ctx = self.builtin_context(span);
        for stage in OTHER_STAGE_PROBES {
            if stage == ctx.stage {
                continue;
            }
            let probe = BuiltinContext {
                stage,
                gl_in_extent: None,
                gl_out_extent: None,
                ..ctx
            };
            let mut overloads = lookup_builtin_overloads(name, &probe, &mut self.stage.types);
            overloads.retain(|overload| !overload.availability.iter().any(compatibility_denied));
            if !overloads.is_empty() {
                return overloads;
            }
            if !ctx.version.is_compatibility() && !ctx.force_compatibility_builtins {
                let legacy = BuiltinContext {
                    version: VersionDirective::default(),
                    ..probe
                };
                let overloads = lookup_builtin_overloads(name, &legacy, &mut self.stage.types);
                if !overloads.is_empty() {
                    return overloads;
                }
            }
        }
        Vec::new()
    }

    fn check_unary(&mut self, op: UnaryOp, operand_ast: ExprId, span: Span) -> HirExprId {
        let operand = self.check_expr(operand_ast);
        let ty = self.stage.exprs.get(operand).ty;
        let decision = check_unary_op_types(&self.stage.types, op, ty);
        if decision
            .as_ref()
            .map_or_else(|_| unary_requires_lvalue(op), |d| d.requires_lvalue)
        {
            self.check_lvalue(operand, span);
        }
        let res_ty = match decision {
            Ok(dec) => dec.result_ty,
            Err(err) => {
                self.emit_error(err.code, span, err.message);
                if op == UnaryOp::Not { self.ty_bool } else { ty }
            }
        };
        self.alloc_expr(HirExprKind::Unary { op, operand }, res_ty, span)
    }

    fn check_binary(
        &mut self,
        op: BinaryOp,
        lhs_ast: ExprId,
        rhs_ast: ExprId,
        span: Span,
    ) -> HirExprId {
        let lhs = self.check_expr(lhs_ast);
        let rhs = self.check_expr(rhs_ast);
        if !self.require_builtin_array_extent(lhs) || !self.require_builtin_array_extent(rhs) {
            return self.error_expr(span);
        }
        let (res_ty, l_hir, r_hir) = self.resolve_binary_operands(op, lhs, rhs, span);
        self.alloc_expr(
            HirExprKind::Binary {
                op,
                lhs: l_hir,
                rhs: r_hir,
            },
            res_ty,
            span,
        )
    }

    fn resolve_binary_operands(
        &mut self,
        op: BinaryOp,
        lhs: HirExprId,
        rhs: HirExprId,
        span: Span,
    ) -> (TypeId, HirExprId, HirExprId) {
        let lt = self.stage.exprs.get(lhs).ty;
        let rt = self.stage.exprs.get(rhs).ty;
        let max_depth = self.limits.max_type_depth;
        match check_binary_op_types(&mut self.stage.types, op, lt, rt, max_depth) {
            Ok(dec) => {
                let l_hir = self.apply_operand_conv(lhs, dec.lhs_conv, span);
                let r_hir = self.apply_operand_conv(rhs, dec.rhs_conv, span);
                (dec.result_ty, l_hir, r_hir)
            }
            Err(err) => {
                self.emit_error(err.code, span, err.message);
                let fallback_ty = match op {
                    BinaryOp::LogAnd
                    | BinaryOp::LogOr
                    | BinaryOp::LogXor
                    | BinaryOp::Eq
                    | BinaryOp::Ne
                    | BinaryOp::Lt
                    | BinaryOp::Gt
                    | BinaryOp::Le
                    | BinaryOp::Ge => self.ty_bool,
                    BinaryOp::Add
                    | BinaryOp::Sub
                    | BinaryOp::Mul
                    | BinaryOp::Div
                    | BinaryOp::Mod
                    | BinaryOp::Shl
                    | BinaryOp::Shr
                    | BinaryOp::BitAnd
                    | BinaryOp::BitXor
                    | BinaryOp::BitOr => lt,
                };
                (fallback_ty, lhs, rhs)
            }
        }
    }

    fn check_assign(
        &mut self,
        op: AssignOp,
        lhs_ast: ExprId,
        rhs_ast: ExprId,
        span: Span,
    ) -> HirExprId {
        let lhs = self.check_expr(lhs_ast);
        let rhs = self.check_expr(rhs_ast);
        self.check_lvalue(lhs, span);
        if !self.require_builtin_array_extent(lhs) || !self.require_builtin_array_extent(rhs) {
            return self.error_expr(span);
        }
        let lhs_ty = self.stage.exprs.get(lhs).ty;
        let rhs_ty = self.stage.exprs.get(rhs).ty;
        let max_depth = self.limits.max_type_depth;
        let (result_ty, rhs_out) =
            match check_assign_op_types(&mut self.stage.types, op, lhs_ty, rhs_ty, max_depth) {
                Ok(dec) => (
                    dec.result_ty,
                    self.apply_operand_conv(rhs, dec.rhs_conv, span),
                ),
                Err(err) => {
                    self.emit_error(err.code, span, err.message);
                    (lhs_ty, rhs)
                }
            };
        self.alloc_expr(
            HirExprKind::Assign {
                op,
                lhs,
                rhs: rhs_out,
            },
            result_ty,
            span,
        )
    }

    fn check_ternary(
        &mut self,
        cond_ast: ExprId,
        then_ast: ExprId,
        else_ast: ExprId,
        span: Span,
    ) -> HirExprId {
        let cond = self.check_expr(cond_ast);
        let expr = self.stage.exprs.get(cond);
        if let Err(err) = check_ternary_condition_type(&self.stage.types, expr.ty) {
            self.emit_error(err.code, expr.span, err.message);
        }
        let then_hir = self.check_expr(then_ast);
        let else_hir = self.check_expr(else_ast);
        if !self.require_builtin_array_extent(then_hir)
            || !self.require_builtin_array_extent(else_hir)
        {
            return self.error_expr(span);
        }
        let t1 = self.stage.exprs.get(then_hir).ty;
        let t2 = self.stage.exprs.get(else_hir).ty;
        let max_depth = self.limits.max_type_depth;

        let (res_ty, t_out, e_out) =
            match check_ternary_branch_types(&self.stage.types, t1, t2, max_depth) {
                Ok(dec) => {
                    let t_coerced = self.apply_operand_conv(then_hir, dec.then_conv, span);
                    let e_coerced = self.apply_operand_conv(else_hir, dec.else_conv, span);
                    (dec.result_ty, t_coerced, e_coerced)
                }
                Err(err) => {
                    self.emit_error(err.code, span, err.message);
                    (t1, then_hir, else_hir)
                }
            };

        self.alloc_expr(
            HirExprKind::Ternary {
                cond,
                then_expr: t_out,
                else_expr: e_out,
            },
            res_ty,
            span,
        )
    }

    fn check_sequence(&mut self, items: &[ExprId], span: Span) -> HirExprId {
        let hir_items: Vec<_> = items.iter().map(|&item| self.check_expr(item)).collect();
        if let [item] = hir_items.as_slice() {
            return *item;
        }
        let result_ty = sequence_result_ty(&self.stage.exprs, &hir_items).unwrap_or(self.ty_void);
        self.alloc_expr(HirExprKind::Sequence(hir_items), result_ty, span)
    }

    fn check_index(&mut self, base_ast: ExprId, index_ast: ExprId, span: Span) -> HirExprId {
        let base = self.check_expr(base_ast);
        let index = self.check_expr(index_ast);
        let expr = self.stage.exprs.get(index);
        let index_span = expr.span;
        let base_ty = self.stage.exprs.get(base).ty;
        let mut valid_bounds = true;
        if let Err(err) = check_subscript_index_type(&self.stage.types, expr.ty) {
            self.emit_error(err.code, index_span, err.message);
        } else if self.host.is_none() {
            // WARN(spec-reading): only a source-constant subscript is checked for range, GLSL 4.60 §§4.1.9, 5.5–6 and 5.11.
            let value = self
                .eval_source_const(index)
                .and_then(|value| value.as_i64());
            let size = match *self.stage.types.get(base_ty) {
                Type::Array {
                    size: ArraySize::Constant(n),
                    ..
                } => Some(n),
                Type::Vector { size, .. } | Type::Matrix { cols: size, .. } => Some(size.count()),
                Type::Array {
                    size: ArraySize::Runtime,
                    ..
                } => {
                    if self.builtin_block_instance(base).is_some() {
                        if let Some(value) = value {
                            self.defer_builtin_index_bound(base, value, index_span);
                        }
                        None
                    } else {
                        self.check_builtin_array_index(base, value, index_span)
                    }
                }
                _ => None,
            };
            if let (Some(index), Some(length)) = (value, size) {
                valid_bounds = self.check_const_index_bound(index, length, index_span);
            }
        }

        let elem_ty = match check_index_base_type(&mut self.stage.types, base_ty) {
            Ok(ty) => ty,
            Err(err) => {
                self.emit_error(err.code, span, err.message);
                self.ty_f32
            }
        };
        if valid_bounds {
            self.alloc_expr(HirExprKind::Index { base, index }, elem_ty, span)
        } else {
            self.alloc_expr(HirExprKind::ZeroValue, elem_ty, span)
        }
    }

    fn check_field(&mut self, base_ast: ExprId, field: &str, span: Span) -> HirExprId {
        let base = self.check_expr(base_ast);
        let base_ty = self.stage.exprs.get(base).ty;

        match check_field_access(&mut self.stage.types, base_ty, field) {
            Ok(FieldAccessDecision::StructField {
                field_index,
                field_ty,
            }) => {
                self.record_builtin_field_use(base, field, span);
                self.alloc_expr(HirExprKind::Field { base, field_index }, field_ty, span)
            }
            Ok(FieldAccessDecision::VectorSwizzle {
                indices,
                len,
                result_ty,
            }) => self.alloc_expr(HirExprKind::Swizzle { base, indices, len }, result_ty, span),
            Ok(FieldAccessDecision::ScalarIdentity { .. }) => base,
            Ok(FieldAccessDecision::ScalarSplat { size, result_ty }) => self.alloc_expr(
                HirExprKind::Coerce {
                    expr: base,
                    kind: Coercion::ScalarSplat(size),
                },
                result_ty,
                span,
            ),
            Err(err) => {
                if !self.check_unavailable_builtin_field(base, field, span) {
                    self.emit_error(err.code, span, err.message);
                }
                self.error_expr(span)
            }
        }
    }

    fn check_method_call(
        &mut self,
        receiver_ast: ExprId,
        method: &str,
        args: &[ExprId],
        span: Span,
    ) -> HirExprId {
        let recv = self.check_expr(receiver_ast);
        if method != "length" || !args.is_empty() {
            self.emit_error(
                DiagCode::NoMatchingOverload,
                span,
                format!("unknown method `{method}`"),
            );
            return self.error_expr(span);
        }

        if !self.require_builtin_array_extent(recv) {
            return self.alloc_expr(HirExprKind::ZeroValue, self.ty_i32, span);
        }
        let recv_ty = self.stage.exprs.get(recv).ty;
        match self.stage.types.get(recv_ty).clone() {
            Type::Array {
                size: ArraySize::Constant(n),
                ..
            } => self.alloc_expr(
                HirExprKind::Const(ConstValue::I32(n as i32)),
                self.ty_i32,
                span,
            ),
            Type::Array {
                size: ArraySize::Runtime,
                ..
            } => {
                if self.builtin_block_instance(recv).is_some()
                    && let HirExprKind::Symbol(id) = self.stage.exprs.get(recv).kind
                {
                    let name = &self.stage.symbols.symbols.get(id).name;
                    self.emit_error(
                        DiagCode::InvalidLayoutQualifier,
                        span,
                        format!("{name} length requires its stage layout to be declared first"),
                    );
                    return self.alloc_expr(HirExprKind::ZeroValue, self.ty_i32, span);
                }
                self.alloc_expr(
                    HirExprKind::RuntimeArrayLength { array: recv },
                    self.ty_i32,
                    span,
                )
            }
            Type::Vector { size, .. } => self.alloc_expr(
                HirExprKind::Const(ConstValue::I32(size.count() as i32)),
                self.ty_i32,
                span,
            ),
            Type::Matrix { cols, .. } => self.alloc_expr(
                HirExprKind::Const(ConstValue::I32(cols.count() as i32)),
                self.ty_i32,
                span,
            ),
            _ => {
                self.emit_error(
                    DiagCode::TypeMismatch,
                    span,
                    "`.length()` is only valid on arrays, vectors, and matrices",
                );
                self.alloc_expr(HirExprKind::Const(ConstValue::I32(0)), self.ty_i32, span)
            }
        }
    }

    fn check_call(&mut self, callee: &str, args: &[ExprId], span: Span) -> HirExprId {
        let user_sigs = self.lookup_functions(callee);
        if user_sigs.is_empty()
            && let Some(named_ty) = self.lookup_type(callee)
        {
            let hir_args: Vec<HirExprId> = args.iter().map(|&a| self.check_expr(a)).collect();
            return self.check_type_ctor_for_type(named_ty, &hir_args, span);
        }

        let source_args = self.host.is_none().then(|| {
            args.iter()
                .map(|&arg| self.check_expr(arg))
                .collect::<Vec<_>>()
        });
        let mut candidates: Vec<OverloadCandidate> = Vec::new();
        for sig_id in &user_sigs {
            let sig = self.stage.symbols.func_sigs.get(*sig_id).clone();
            let Some(&func_id) = self.sig_to_func.get(sig_id) else {
                continue;
            };
            candidates.push(OverloadCandidate::User {
                func_id,
                sig_id: *sig_id,
                params: sig.params.iter().map(|p| (p.ty, p.dir)).collect(),
                ret_ty: sig.ret_ty,
            });
        }

        // GLSL §6.1: declaring any user function hides all built-in overloads of the same name.
        if user_sigs.is_empty() {
            let ctx = self.builtin_context(span);
            let hosted = self.host.is_some();
            candidates.extend(
                lookup_builtin_overloads(callee, &ctx, &mut self.stage.types)
                    .into_iter()
                    .filter(|builtin| {
                        !hosted || !builtin.availability.iter().any(compatibility_denied)
                    })
                    .map(OverloadCandidate::Builtin),
            );
        }

        if let Some(OverloadCandidate::Builtin(overload)) = candidates.first()
            && !self.check_host_builtin(overload.builtin, callee, None, span)
        {
            return self.error_expr(span);
        }

        let hir_args =
            source_args.unwrap_or_else(|| args.iter().map(|&arg| self.check_expr(arg)).collect());
        if !hir_args
            .iter()
            .all(|&arg| self.require_builtin_array_extent(arg))
        {
            return self.error_expr(span);
        }
        let arg_types: Vec<TypeId> = hir_args
            .iter()
            .map(|&arg| self.stage.exprs.get(arg).ty)
            .collect();

        if self.host.is_some() && self.diags.has_errors() {
            return self.error_expr(span);
        }

        if candidates.is_empty() {
            if user_sigs.is_empty() && self.current_func.is_some() {
                let other_builtins = self.lookup_other_stage_builtin_overloads(callee, span);
                if !other_builtins.is_empty() {
                    let stage = self.stage.stage;
                    self.report_unavailable_stage_builtin(
                        span,
                        format!("built-in function `{callee}` is not available in {stage:?} stage"),
                    );
                    let other_cands: Vec<OverloadCandidate> = other_builtins
                        .into_iter()
                        .map(OverloadCandidate::Builtin)
                        .collect();
                    let mut scratch = DiagnosticBag::new(4);
                    let ret_ty = resolve_overload(
                        callee,
                        &arg_types,
                        &other_cands,
                        &self.stage.types,
                        span,
                        None,
                        self.stage.stage,
                        &mut scratch,
                    )
                    .map(|r| r.ret_ty)
                    .or_else(|| match other_cands.first() {
                        Some(OverloadCandidate::Builtin(b)) => Some(b.ret_ty),
                        _ => None,
                    })
                    .unwrap_or(self.ty_f32);
                    return self.alloc_expr(HirExprKind::ZeroValue, ret_ty, span);
                }
            }
            self.emit_error(
                DiagCode::UndeclaredIdentifier,
                span,
                format!("undeclared function `{callee}`"),
            );
            return self.error_expr(span);
        }

        let Some(resolved) = self.resolve_call_overload(callee, &arg_types, &candidates, span)
        else {
            return self.error_expr(span);
        };

        if self.host.is_some()
            && let CallTarget::User(id) = resolved.target
            && !self.stage.functions.get(id).reachable
        {
            self.emit_error(
                DiagCode::UnsupportedFeature,
                span,
                "host snippet call requires a function already reachable during program lowering",
            );
            return self.error_expr(span);
        }

        let Some(out_args) = self.plan_call_outputs(&resolved, &hir_args, &arg_types) else {
            return self.error_expr(span);
        };
        let mut final_args = Vec::with_capacity(hir_args.len());
        for (i, &arg) in hir_args.iter().enumerate() {
            let arg_span = self.stage.exprs.get(arg).span;
            let formal_ty = resolved.param_tys[i];
            let arg = if resolved.param_dirs[i] != ParamDir::In {
                arg
            } else if let Some(kind) = resolved.arg_coercions[i] {
                let conv = OperandConv::Coerce {
                    kind,
                    target_ty: formal_ty,
                };
                self.apply_operand_conv(arg, conv, arg_span)
            } else if matches!(resolved.target, CallTarget::User(_)) && arg_types[i] != formal_ty {
                self.coerce_to(arg, formal_ty, arg_span)
            } else {
                arg
            };
            final_args.push(arg);
        }

        if let CallTarget::Builtin(b) = resolved.target {
            if !self.check_host_builtin(b, callee, Some(&final_args), span) {
                return self.error_expr(span);
            }
            let offset = self.texture_offset_arg_index(b, &final_args);
            if !self.check_texture_operands(callee, b, &resolved.param_tys, &hir_args, offset) {
                return self.error_expr(span);
            }
            // Non-constant offsets stay unfolded so lower::combined_samplers rewrites them as UV shifts.
            if let Some(offset_idx) = offset
                && let Some(val) = self.eval_const_hir_speculative(final_args[offset_idx])
            {
                let off_ty = self.stage.exprs.get(final_args[offset_idx]).ty;
                let off_span = self.stage.exprs.get(final_args[offset_idx]).span;
                final_args[offset_idx] = self.alloc_expr(HirExprKind::Const(val), off_ty, off_span);
            }

            if let Some(lowered) =
                self.try_lower_expr_builtin(b, &final_args, resolved.ret_ty, span)
            {
                return lowered;
            }
        }

        let call_id = self.alloc_expr(
            HirExprKind::Call {
                target: resolved.target,
                args: final_args,
            },
            resolved.ret_ty,
            span,
        );
        if out_args.iter().any(|arg| arg.needs_temp) {
            self.out_call_args.insert(call_id, out_args);
        }
        call_id
    }

    fn resolve_call_overload(
        &mut self,
        name: &str,
        arg_types: &[TypeId],
        candidates: &[OverloadCandidate],
        span: Span,
    ) -> Option<ResolvedOverload> {
        let source_map = self.source_map();
        let stage = self.stage.stage;
        let types = &self.stage.types;
        let resolve = |subset: &[OverloadCandidate], diags: &mut DiagnosticBag| {
            resolve_overload(
                name, arg_types, subset, types, span, source_map, stage, diags,
            )
        };
        let denied = |candidate: &OverloadCandidate| matches!(candidate, OverloadCandidate::Builtin(b) if b.availability.iter().any(|item| !item.allowed));
        let allowed;
        let subset = if self.host.is_none() && candidates.iter().any(denied) {
            allowed = candidates
                .iter()
                .filter(|c| !denied(c))
                .cloned()
                .collect::<Vec<_>>();
            &allowed
        } else {
            candidates
        };

        let mut scratch = DiagnosticBag::new(4);
        if let Some(resolved) = resolve(subset, &mut scratch) {
            if let OverloadCandidate::Builtin(overload) = &subset[resolved.candidate_index]
                && !self.check_builtin_availability(name, span, &overload.availability)
            {
                return None;
            }
            return Some(resolved);
        }

        if subset.len() != candidates.len()
            && scratch
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::NoMatchingOverload)
        {
            for candidate in candidates.iter().filter(|c| denied(c)) {
                let mut probe = DiagnosticBag::new(4);
                if resolve(std::slice::from_ref(candidate), &mut probe).is_some()
                    && let OverloadCandidate::Builtin(overload) = candidate
                {
                    self.check_builtin_availability(name, span, &overload.availability);
                    return None;
                }
            }
        }
        self.diags.extend(scratch.into_vec());
        None
    }

    fn check_texture_operands(
        &mut self,
        name: &str,
        builtin: BuiltinFn,
        param_tys: &[TypeId],
        args: &[HirExprId],
        offset: Option<usize>,
    ) -> bool {
        if self.host.is_some() {
            return true;
        }
        let mut valid = true;
        // WARN(spec-reading): singular gather offsets can vary, unlike gather offset arrays and ordinary texel offsets, GLSL 4.60 §§8.9.2–3.
        if let Some(offset) = offset
            && builtin != BuiltinFn::TextureGatherOffset
        {
            let operand = args[offset];
            let span = self.stage.exprs.get(operand).span;
            match self.eval_source_const(operand) {
                None => {
                    valid &= self.check_leniency(
                        self.env.dialect.allow_dynamic_texture_offsets,
                        DialectLeniency::DynamicTextureOffset,
                        DiagCode::NotConstExpr,
                        span,
                        format!("{name} requires a constant texel offset"),
                        format!("using a non-constant texel offset with {name}"),
                    );
                }
                Some(value) if builtin != BuiltinFn::TextureGatherOffsets => {
                    let min = self.env.glsl_limits.min_program_texel_offset;
                    let max = self.env.glsl_limits.max_program_texel_offset;
                    let within = |value: &ConstValue| {
                        value
                            .as_i64()
                            .is_some_and(|v| (i64::from(min)..=i64::from(max)).contains(&v))
                    };
                    let within = match &value {
                        ConstValue::Composite { elements, .. } => elements.iter().all(within),
                        scalar => within(scalar),
                    };
                    if !within {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            span,
                            format!("texel offset is outside [{min}, {max}]"),
                        );
                        valid = false;
                    }
                }
                Some(_) => {}
            }
        }

        let component = match builtin {
            BuiltinFn::TextureGather
            | BuiltinFn::TextureGatherOffset
            | BuiltinFn::TextureGatherOffsets => Some(offset.map_or(2, |i| i + 1)),
            _ => None,
        };
        if let Some(component) = component
            && param_tys.get(component) == Some(&self.ty_i32)
        {
            let operand = args[component];
            let span = self.stage.exprs.get(operand).span;
            match self
                .eval_source_const(operand)
                .and_then(|value| value.as_i64())
            {
                Some(value) if !(0..=3).contains(&value) => {
                    self.emit_error(
                        DiagCode::ComponentOverflow,
                        span,
                        format!("{name} component {value} is out of range (must be 0..=3)"),
                    );
                    valid = false;
                }
                Some(_) => {}
                None => {
                    valid &= self.check_leniency(
                        self.env.dialect.allow_dynamic_gather_component,
                        DialectLeniency::DynamicGatherComponent,
                        DiagCode::NotConstExpr,
                        span,
                        format!("{name} requires a constant gather component"),
                        format!("using a non-constant gather component with {name}"),
                    );
                }
            }
        }
        valid
    }

    fn eval_source_const(&self, expr: HirExprId) -> Option<ConstValue> {
        if self.is_syntactically_const_hir(expr) {
            self.eval_const_hir_speculative(expr)
        } else {
            None
        }
    }

    fn check_host_builtin(
        &mut self,
        builtin: BuiltinFn,
        name: &str,
        args: Option<&[HirExprId]>,
        span: Span,
    ) -> bool {
        let Some(host) = self.host.as_mut() else {
            return true;
        };
        match (host.check_builtin)(self.stage, builtin, name, args) {
            Ok(()) => true,
            Err(error) => {
                let error_span = error
                    .arg_index
                    .and_then(|i| args.and_then(|args| args.get(i)))
                    .map_or(span, |&arg| self.stage.exprs.get(arg).span);
                self.emit_error(error.code, error_span, error.message);
                false
            }
        }
    }

    fn plan_call_outputs(
        &mut self,
        resolved: &ResolvedOverload,
        args: &[HirExprId],
        arg_types: &[TypeId],
    ) -> Option<Vec<OutCallArg>> {
        let mut outputs = Vec::new();
        let memory_atomic =
            matches!(resolved.target, CallTarget::Builtin(b) if b.is_memory_atomic());
        for (index, &arg) in args.iter().enumerate() {
            let dir = resolved.param_dirs[index];
            if dir == ParamDir::In {
                continue;
            }
            let span = self.stage.exprs.get(arg).span;
            if !self.check_lvalue(arg, span) || memory_atomic {
                continue;
            }

            let arg_ty = arg_types[index];
            let param_ty = resolved.param_tys[index];
            let needs_temp = arg_ty != param_ty
                || !matches!(
                    self.stage.exprs.get(arg).kind,
                    HirExprKind::Symbol(sym)
                        if matches!(
                            self.stage.symbols.symbols.get(sym).kind,
                            SymbolKind::Local | SymbolKind::Param { .. }
                        ) && args.iter().enumerate().all(|(other_index, &other)| {
                            other_index == index || !self.expr_references_symbol(other, sym, 0)
                        })
                );
            if needs_temp && !self.is_spillable_ty(param_ty) {
                let ty = self.stage.types.get(param_ty);
                self.emit_error(
                    DiagCode::UnsupportedFeature,
                    span,
                    format!(
                        "output argument {} of type {ty:?} requires an unsupported temporary",
                        index + 1
                    ),
                );
                return None;
            }

            let conversion = |from, to| {
                plan_implicit_conversion(&self.stage.types, from, to, self.limits.max_type_depth)
            };
            let copy_in = if dir == ParamDir::InOut {
                conversion(arg_ty, param_ty)
            } else {
                Ok(OperandConv::None)
            };
            let copy_out = if let Some(kind) = resolved.arg_coercions[index] {
                Ok(OperandConv::Coerce {
                    kind,
                    target_ty: arg_ty,
                })
            } else {
                conversion(param_ty, arg_ty)
            };
            let (copy_in, copy_out) = match copy_in.and_then(|copy_in| Ok((copy_in, copy_out?))) {
                Ok(conversions) => conversions,
                Err(error) => {
                    self.emit_error(error.code, span, error.message);
                    return None;
                }
            };
            outputs.push(OutCallArg {
                index,
                dir,
                param_ty,
                arg_ty,
                copy_in,
                copy_out,
                needs_temp,
            });
        }
        Some(outputs)
    }

    fn try_lower_expr_builtin(
        &mut self,
        b: BuiltinFn,
        args: &[HirExprId],
        ret_ty: TypeId,
        span: Span,
    ) -> Option<HirExprId> {
        match b {
            BuiltinFn::ImageLoad if args.len() >= 2 => {
                let image = args[0];
                let img_ty = self.stage.exprs.get(image).ty;
                if args.len() > 2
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
                        "`imageLoad` on multisampled storage images is not supported",
                    );
                    return Some(self.alloc_expr(HirExprKind::ZeroValue, ret_ty, span));
                }
                if self.split_coord_needs_spill(img_ty, args[1])
                    || args.iter().any(|&arg| self.expr_contains_stmt_builtin(arg))
                {
                    return None;
                }
                Some(self.build_image_load(image, args[1], None, ret_ty, span))
            }
            BuiltinFn::ImageSize if !args.is_empty() => Some(self.alloc_expr(
                HirExprKind::ImageQuery {
                    image: args[0],
                    query: ImageQueryKind::Size { level: None },
                },
                ret_ty,
                span,
            )),
            BuiltinFn::ImageSamples if !args.is_empty() => {
                let img_ty = self.stage.exprs.get(args[0]).ty;
                if matches!(
                    self.stage.types.get(img_ty),
                    Type::Image {
                        multisampled: true,
                        ..
                    }
                ) {
                    self.emit_error(
                        DiagCode::UnsupportedFeature,
                        span,
                        "`imageSamples` on multisampled storage images is not supported",
                    );
                    return Some(self.alloc_expr(HirExprKind::ZeroValue, ret_ty, span));
                }
                Some(self.alloc_expr(
                    HirExprKind::ImageQuery {
                        image: args[0],
                        query: ImageQueryKind::NumSamples,
                    },
                    ret_ty,
                    span,
                ))
            }
            _ => None,
        }
    }

    pub(super) fn build_image_load(
        &mut self,
        image: HirExprId,
        source_coord: HirExprId,
        deferred_init: Option<HirExprId>,
        ret_ty: TypeId,
        span: Span,
    ) -> HirExprId {
        let img_ty = self.stage.exprs.get(image).ty;
        // WARN(spec-reading): splits non-arrayed imageCube ivec3 into 2D face coord + face index via split_hir_image_coord_in, GLSL 4.60 §8.12
        let (mut coord, array_index) = match split_hir_image_coord_in(
            &mut self.stage.types,
            &mut self.stage.exprs,
            img_ty,
            source_coord,
            span,
        ) {
            Ok(split) => split,
            Err(error) => {
                self.emit_error(error.code, span, error.message);
                (source_coord, None)
            }
        };
        // A dispatched image selector runs before P, and the layer reads P after position.
        if let Some(init) = deferred_init {
            let ty = self.stage.exprs.get(coord).ty;
            coord = self.alloc_expr(HirExprKind::Sequence(vec![init, coord]), ty, span);
        }
        self.alloc_expr(
            HirExprKind::LoadImage {
                image,
                coord,
                array_index,
                sample: None,
                level: None,
                coord_capture: None,
            },
            ret_ty,
            span,
        )
    }

    fn check_type_ctor_spec(
        &mut self,
        spec_id: TypeSpecId,
        args: &[ExprId],
        span: Span,
    ) -> HirExprId {
        let hir_args: Vec<HirExprId> = args.iter().map(|&a| self.check_expr(a)).collect();
        let Some(mut target_ty) = self.resolve_type(spec_id, &[], None) else {
            return self.error_expr(span);
        };

        let inferred = match infer_array_ctor_type(&mut self.stage.types, target_ty, hir_args.len())
        {
            Ok(inferred) => inferred,
            Err(err) => {
                self.emit_error(err.code, span, err.message);
                return self.error_expr(span);
            }
        };
        if let Some((sized_ty, elem)) = inferred {
            target_ty = sized_ty;
            if !self.stage.types.is_opaque(elem, self.limits.max_type_depth) {
                let _ = compute_type_layout(
                    target_ty,
                    LayoutRule::Std430,
                    false,
                    &self.stage.types,
                    self.limits,
                    span,
                    self.source_map(),
                    Some(self.stage.stage),
                    self.diags,
                );
            }
        }

        self.check_type_ctor_for_type(target_ty, &hir_args, span)
    }

    pub(super) fn check_type_ctor_for_type(
        &mut self,
        target_ty: TypeId,
        hir_args: &[HirExprId],
        span: Span,
    ) -> HirExprId {
        if !hir_args
            .iter()
            .all(|&arg| self.require_builtin_array_extent(arg))
        {
            return self.error_expr(span);
        }
        let arg_tys: Vec<TypeId> = hir_args
            .iter()
            .map(|&h| self.stage.exprs.get(h).ty)
            .collect();
        let max_depth = self.limits.max_type_depth;
        let plan = match plan_type_ctor(&mut self.stage.types, target_ty, &arg_tys, max_depth) {
            Ok(plan) => plan,
            Err(err) => {
                let err_span = err
                    .arg_index
                    .and_then(|i| hir_args.get(i))
                    .map(|&h| self.stage.exprs.get(h).span)
                    .unwrap_or(span);
                self.emit_error(err.code, err_span, err.message);
                return if matches!(
                    self.stage.types.get(target_ty),
                    Type::Scalar(_)
                        | Type::Vector { .. }
                        | Type::Matrix { .. }
                        | Type::Struct(_)
                        | Type::Array {
                            size: ArraySize::Constant(_),
                            ..
                        }
                ) {
                    self.alloc_expr(HirExprKind::ZeroValue, target_ty, span)
                } else {
                    self.error_expr(span)
                };
            }
        };

        self.with_expr_materializer(|hir| hir.type_ctor(plan, hir_args, span))
    }

    pub(super) fn check_initializer(
        &mut self,
        init: &Initializer,
        expected_ty: TypeId,
    ) -> (HirExprId, TypeId) {
        match init {
            Initializer::Expr(expr_id) => {
                let span = self.unit.exprs.get(*expr_id).span;
                let hir = self.check_expr(*expr_id);
                if !self.require_builtin_array_extent(hir) {
                    return (self.error_expr(span), expected_ty);
                }
                let actual_ty = self.stage.exprs.get(hir).ty;
                if let &Type::Array {
                    elem: exp_elem,
                    size: ArraySize::Runtime,
                    ..
                } = self.stage.types.get(expected_ty)
                {
                    if let &Type::Array {
                        elem: act_elem,
                        size: ArraySize::Constant(_),
                        ..
                    } = self.stage.types.get(actual_ty)
                        && self.types_logically_equal(act_elem, exp_elem)
                    {
                        return (hir, actual_ty);
                    }
                    self.emit_error(
                        DiagCode::TypeMismatch,
                        span,
                        "unsized array initializer must be a sized array of matching element type",
                    );
                    return (hir, expected_ty);
                }
                let coerced = self.coerce_to(hir, expected_ty, span);
                (coerced, expected_ty)
            }
            // WARN(spec-reading): brace initializers require aggregate elements nested according to the target type, GLSL 4.60 §4.1.11
            Initializer::List(items, list_span) => {
                let sp = *list_span;
                match self.stage.types.get(expected_ty).clone() {
                    Type::Array { elem, size, stride } => {
                        let target_ty = match size {
                            ArraySize::Runtime => {
                                if items.is_empty() {
                                    self.emit_error(
                                        DiagCode::InvalidArraySize,
                                        sp,
                                        "unsized array initializer list cannot be empty",
                                    );
                                    return (
                                        self.alloc_expr(HirExprKind::ZeroValue, expected_ty, sp),
                                        expected_ty,
                                    );
                                }
                                let ty = self.stage.types.intern(Type::Array {
                                    elem,
                                    size: ArraySize::Constant(items.len() as u32),
                                    stride,
                                });
                                if !self.stage.types.is_opaque(elem, self.limits.max_type_depth) {
                                    let _ = compute_type_layout(
                                        ty,
                                        LayoutRule::Std430,
                                        false,
                                        &self.stage.types,
                                        self.limits,
                                        sp,
                                        self.source_map(),
                                        Some(self.stage.stage),
                                        self.diags,
                                    );
                                }
                                ty
                            }
                            ArraySize::Constant(n) => {
                                if items.len() != n as usize {
                                    self.emit_error(
                                        DiagCode::TypeMismatch,
                                        sp,
                                        format!(
                                            "array initializer list expects {n} elements, got {}",
                                            items.len()
                                        ),
                                    );
                                    return (
                                        self.alloc_expr(HirExprKind::ZeroValue, expected_ty, sp),
                                        expected_ty,
                                    );
                                }
                                expected_ty
                            }
                        };
                        let mut components = Vec::with_capacity(items.len());
                        for item in items {
                            let (h, _) = self.check_initializer(item, elem);
                            components.push(h);
                        }
                        let expr = self.alloc_expr(
                            HirExprKind::Compose {
                                ty: target_ty,
                                components,
                            },
                            target_ty,
                            sp,
                        );
                        (expr, target_ty)
                    }
                    Type::Struct(def) => {
                        if items.len() != def.fields.len() {
                            self.emit_error(
                                DiagCode::TypeMismatch,
                                sp,
                                format!(
                                    "struct initializer list expects {} fields, got {}",
                                    def.fields.len(),
                                    items.len()
                                ),
                            );
                            return (
                                self.alloc_expr(HirExprKind::ZeroValue, expected_ty, sp),
                                expected_ty,
                            );
                        }
                        let mut components = Vec::with_capacity(def.fields.len());
                        for (item, field) in items.iter().zip(&def.fields) {
                            let (h, _) = self.check_initializer(item, field.ty);
                            components.push(h);
                        }
                        let expr = self.alloc_expr(
                            HirExprKind::Compose {
                                ty: expected_ty,
                                components,
                            },
                            expected_ty,
                            sp,
                        );
                        (expr, expected_ty)
                    }
                    Type::Matrix { scalar, cols, rows } => {
                        let col_ty = self.stage.types.vec(scalar, rows);
                        if items.len() == cols.count() as usize {
                            let mut components = Vec::with_capacity(items.len());
                            for item in items {
                                let (h, _) = self.check_initializer(item, col_ty);
                                components.push(h);
                            }
                            let expr = self.alloc_expr(
                                HirExprKind::Compose {
                                    ty: expected_ty,
                                    components,
                                },
                                expected_ty,
                                sp,
                            );
                            return (expr, expected_ty);
                        }
                        self.emit_error(
                            DiagCode::TypeMismatch,
                            sp,
                            "matrix initializer list element count does not match matrix shape",
                        );
                        (
                            self.alloc_expr(HirExprKind::ZeroValue, expected_ty, sp),
                            expected_ty,
                        )
                    }
                    Type::Vector { scalar, size } => {
                        if items.len() != size.count() as usize {
                            self.emit_error(
                                DiagCode::TypeMismatch,
                                sp,
                                format!(
                                    "vector initializer list expects {} elements, got {}",
                                    size.count(),
                                    items.len()
                                ),
                            );
                            return (
                                self.alloc_expr(HirExprKind::ZeroValue, expected_ty, sp),
                                expected_ty,
                            );
                        }
                        let s_ty = self.scalar_type_id(scalar);
                        let mut components = Vec::with_capacity(items.len());
                        for item in items {
                            let (h, _) = self.check_initializer(item, s_ty);
                            components.push(h);
                        }
                        let expr = self.alloc_expr(
                            HirExprKind::Compose {
                                ty: expected_ty,
                                components,
                            },
                            expected_ty,
                            sp,
                        );
                        (expr, expected_ty)
                    }
                    _ => {
                        self.emit_error(
                            DiagCode::TypeMismatch,
                            sp,
                            "initializer list is not valid for this type",
                        );
                        (
                            self.alloc_expr(HirExprKind::ZeroValue, expected_ty, sp),
                            expected_ty,
                        )
                    }
                }
            }
        }
    }

    pub(super) fn types_logically_equal(&self, a: TypeId, b: TypeId) -> bool {
        types_logically_equal(&self.stage.types, a, b, self.limits.max_type_depth)
    }

    pub(super) fn coerce_to(
        &mut self,
        expr_id: HirExprId,
        target_ty: TypeId,
        span: Span,
    ) -> HirExprId {
        let from_ty = self.stage.exprs.get(expr_id).ty;
        let max_depth = self.limits.max_type_depth;
        match plan_implicit_conversion(&self.stage.types, from_ty, target_ty, max_depth) {
            Ok(conv) => self.apply_operand_conv(expr_id, conv, span),
            Err(err) => {
                self.emit_error(err.code, span, err.message);
                expr_id
            }
        }
    }

    pub(super) fn apply_operand_conv(
        &mut self,
        expr: HirExprId,
        conv: OperandConv,
        span: Span,
    ) -> HirExprId {
        if self.host.is_none() {
            return self.with_expr_materializer(|hir| hir.apply_operand_conv(expr, conv, span));
        }
        match materialize_operand_conv(self.stage, expr, conv, self.limits, span) {
            Ok(result) => result,
            Err(error) => {
                self.emit_error(error.code, span, error.message);
                expr
            }
        }
    }

    fn with_expr_materializer(
        &mut self,
        build: impl FnOnce(&mut ExprMaterializer<'_>) -> Result<HirExprId, TypeCheckError>,
    ) -> HirExprId {
        let source_map = self.source_map();
        let diags = &mut *self.diags;
        let stage = self.stage.stage;
        let mut report = |span, err: TypeCheckError| {
            diags.error(err.code, Some(stage), source_map, Some(span), err.message);
        };
        let result = build(&mut ExprMaterializer {
            types: &mut self.stage.types,
            symbols: &mut self.stage.symbols,
            exprs: &mut self.stage.exprs,
            stmts: &mut self.stage.stmts,
            functions: &mut self.stage.functions,
            limits: self.limits,
            ty_i32: Some(self.ty_i32),
            report_recovery: Some(&mut report),
        });
        result.expect("materializing with checker recovery keeps an expression")
    }

    pub(super) fn check_lvalue(&mut self, expr_id: HirExprId, span: Span) -> bool {
        let writable = |id, kind: &SymbolKind| match kind {
            SymbolKind::Local => !self.readonly_locals.contains(&id),
            SymbolKind::GlobalPrivate => !self.degraded_consts.contains(&id),
            SymbolKind::Param { dir } => *dir != ParamDir::In || !self.const_params.contains(&id),
            SymbolKind::Builtin(_) if self.host.is_some() => {
                let name = &self.stage.symbols.symbols.get(id).name;
                let ctx = self.builtin_context(span);
                lookup_builtin_var(name, &ctx, &mut TypeArena::new()).is_some_and(|info| {
                    info.writable && !info.availability.iter().any(compatibility_denied)
                })
            }
            SymbolKind::Builtin(_) => self.builtin_var_writable.get(&id).copied().unwrap_or(false),
            SymbolKind::UniformLoose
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
            | SymbolKind::InterfaceBlockMember { .. }
            | SymbolKind::Const(_) => {
                unreachable!("only policy-dependent symbol kinds query writability")
            }
        };
        match check_modifiable_lvalue(
            &self.stage.exprs,
            &self.stage.symbols,
            expr_id,
            self.limits.max_parse_depth,
            &writable,
        ) {
            Ok(()) => self.record_interface_write(expr_id, span),
            Err(msg) => {
                self.emit_error(DiagCode::NotAnLValue, span, msg);
                false
            }
        }
    }

    fn expr_references_symbol(&self, expr_id: HirExprId, target: SymbolId, depth: usize) -> bool {
        if depth > self.limits.max_parse_depth.saturating_mul(2) {
            return true;
        }
        let kind = &self.stage.exprs.get(expr_id).kind;
        if let HirExprKind::Symbol(sym_id) = *kind {
            return sym_id == target;
        }
        let mut found = false;
        crate::hir_walk::for_each_expr_child(kind, &mut |child| {
            if !found && self.expr_references_symbol(child, target, depth + 1) {
                found = true;
            }
        });
        found
    }

    fn scalar_type_id(&self, s: ScalarTy) -> TypeId {
        match s {
            ScalarTy::Bool => self.ty_bool,
            ScalarTy::I32 => self.ty_i32,
            ScalarTy::U32 => self.ty_u32,
            ScalarTy::F32 => self.ty_f32,
            ScalarTy::F64 => self.ty_f64,
        }
    }

    fn texture_offset_arg_index(&self, b: BuiltinFn, args: &[HirExprId]) -> Option<usize> {
        let arg_count = args.len();
        match b {
            BuiltinFn::TextureOffset | BuiltinFn::TextureProjOffset => {
                (arg_count >= 3).then_some(2)
            }
            BuiltinFn::TexelFetchOffset => {
                // texelFetchOffset(sampler, P, lod, offset) -> index 3; for 2DRect (sampler, P, offset) -> index 2
                if arg_count >= 4 {
                    Some(3)
                } else if arg_count == 3 {
                    Some(2)
                } else {
                    None
                }
            }
            BuiltinFn::TextureLodOffset | BuiltinFn::TextureProjLodOffset => {
                (arg_count >= 4).then_some(3)
            }
            BuiltinFn::TextureGradOffset | BuiltinFn::TextureProjGradOffset => {
                (arg_count >= 5).then_some(4)
            }
            BuiltinFn::TextureGatherOffset | BuiltinFn::TextureGatherOffsets => {
                if arg_count >= 4 && self.stage.exprs.get(args[2]).ty == self.ty_f32 {
                    Some(3)
                } else if arg_count >= 3 {
                    Some(2)
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

fn compatibility_denied(availability: &crate::sema::builtins::BuiltinAvailability) -> bool {
    availability.restriction == BuiltinRestriction::ForcedCompatibility && !availability.allowed
}

pub(crate) fn parse_swizzle(field: &str, max_components: u32) -> Option<([u8; 4], u8)> {
    let bytes = field.as_bytes();
    if bytes.is_empty() || bytes.len() > 4 {
        return None;
    }
    let mut set: Option<u8> = None;
    let mut indices = [0u8; 4];
    for (i, &b) in bytes.iter().enumerate() {
        let (s, idx) = match b {
            b'x' => (0u8, 0u8),
            b'y' => (0, 1),
            b'z' => (0, 2),
            b'w' => (0, 3),
            b'r' => (1, 0),
            b'g' => (1, 1),
            b'b' => (1, 2),
            b'a' => (1, 3),
            b's' => (2, 0),
            b't' => (2, 1),
            b'p' => (2, 2),
            b'q' => (2, 3),
            _ => return None,
        };
        if u32::from(idx) >= max_components {
            return None;
        }
        if let Some(prev) = set {
            if prev != s {
                return None;
            }
        } else {
            set = Some(s);
        }
        indices[i] = idx;
    }
    Some((indices, bytes.len() as u8))
}

// WARN(spec-reading): a comma expression takes the type of its rightmost operand, GLSL 4.60 §5.9
pub(crate) fn sequence_result_ty(exprs: &Arena<HirExpr>, items: &[HirExprId]) -> Option<TypeId> {
    items.last().map(|&item| exprs.get(item).ty)
}

// WARN(spec-reading): writable places follow symbol access and disallow duplicate l-value swizzle components, GLSL 4.60 §§5.5 and 5.8
pub(crate) fn check_modifiable_lvalue(
    exprs: &Arena<HirExpr>,
    symbols: &SymbolArena,
    expr: HirExprId,
    max_depth: usize,
    is_writable: &impl Fn(SymbolId, &SymbolKind) -> bool,
) -> Result<(), &'static str> {
    fn visit(
        exprs: &Arena<HirExpr>,
        symbols: &SymbolArena,
        expr_id: HirExprId,
        depth: usize,
        max_depth: usize,
        is_writable: &impl Fn(SymbolId, &SymbolKind) -> bool,
    ) -> Result<(), &'static str> {
        if depth > max_depth {
            return Err("expression is not a modifiable l-value");
        }
        match &exprs.get(expr_id).kind {
            HirExprKind::Symbol(sym_id) => {
                let sym = symbols.symbols.get(*sym_id);
                match &sym.kind {
                    SymbolKind::Local => {
                        if !is_writable(*sym_id, &sym.kind) {
                            Err("cannot assign to a `const` variable")
                        } else {
                            Ok(())
                        }
                    }
                    SymbolKind::GlobalPrivate => {
                        if !is_writable(*sym_id, &sym.kind) {
                            Err("cannot assign to a `const` variable")
                        } else {
                            Ok(())
                        }
                    }
                    SymbolKind::WorkgroupShared | SymbolKind::StageOutput => Ok(()),
                    SymbolKind::Param { .. } => {
                        if !is_writable(*sym_id, &sym.kind) {
                            Err("cannot assign to a `const` parameter")
                        } else {
                            Ok(())
                        }
                    }
                    SymbolKind::StorageBlock { .. } => {
                        if sym.memory.readonly {
                            Err("cannot write to a `readonly` storage buffer")
                        } else {
                            Ok(())
                        }
                    }
                    SymbolKind::StorageBlockMember { block, .. } => {
                        let blk = symbols.symbols.get(*block);
                        if sym.memory.readonly || blk.memory.readonly {
                            Err("cannot write to a `readonly` storage buffer")
                        } else {
                            Ok(())
                        }
                    }
                    SymbolKind::InterfaceBlockMember { block, .. } => {
                        let blk = symbols.symbols.get(*block);
                        if matches!(blk.kind, SymbolKind::StageOutput) {
                            Ok(())
                        } else {
                            Err("cannot write to an input interface block")
                        }
                    }
                    SymbolKind::Builtin(_) => {
                        if is_writable(*sym_id, &sym.kind) {
                            Ok(())
                        } else {
                            Err("cannot assign to a read-only built-in variable")
                        }
                    }
                    SymbolKind::Const(_) => Err("cannot assign to a `const` variable"),
                    SymbolKind::UniformLoose
                    | SymbolKind::UniformBlock { .. }
                    | SymbolKind::UniformBlockMember { .. } => {
                        Err("cannot assign to a `uniform` variable")
                    }
                    SymbolKind::StageInput => Err("cannot assign to a stage input variable"),
                    SymbolKind::CombinedSampler
                    | SymbolKind::TextureHandle
                    | SymbolKind::SamplerHandle
                    | SymbolKind::StorageImage => Err("cannot assign to an opaque variable"),
                }
            }
            HirExprKind::Index { base, .. } | HirExprKind::Field { base, .. } => {
                visit(exprs, symbols, *base, depth + 1, max_depth, is_writable)
            }
            HirExprKind::Swizzle { base, indices, len } => {
                visit(exprs, symbols, *base, depth + 1, max_depth, is_writable)?;
                let n = usize::from(*len);
                for i in 0..n {
                    for j in (i + 1)..n {
                        if indices[i] == indices[j] {
                            return Err("l-value swizzle cannot contain duplicate components");
                        }
                    }
                }
                Ok(())
            }
            HirExprKind::Const(_)
            | HirExprKind::ZeroValue
            | HirExprKind::Unary { .. }
            | HirExprKind::Binary { .. }
            | HirExprKind::Assign { .. }
            | HirExprKind::Ternary { .. }
            | HirExprKind::Sequence(_)
            | HirExprKind::Call { .. }
            | HirExprKind::Compose { .. }
            | HirExprKind::Coerce { .. }
            | HirExprKind::SampleImage { .. }
            | HirExprKind::LoadImage { .. }
            | HirExprKind::ImageAtomic { .. }
            | HirExprKind::ImageQuery { .. }
            | HirExprKind::RuntimeArrayLength { .. } => {
                Err("expression is not a modifiable l-value")
            }
        }
    }

    visit(exprs, symbols, expr, 0, max_depth, is_writable)
}

#[cfg(test)]
pub(crate) fn materialize_type_ctor(
    stage: &mut TypedStage,
    plan: TypeCtorPlan,
    args: &[HirExprId],
    limits: &Limits,
    span: Span,
) -> Result<HirExprId, TypeCheckError> {
    ExprMaterializer::for_stage(stage, limits).type_ctor(plan, args, span)
}

pub(crate) fn materialize_operand_conv(
    stage: &mut TypedStage,
    expr: HirExprId,
    conv: OperandConv,
    limits: &Limits,
    span: Span,
) -> Result<HirExprId, TypeCheckError> {
    ExprMaterializer::for_stage(stage, limits).apply_operand_conv(expr, conv, span)
}

struct ExprMaterializer<'a> {
    types: &'a mut TypeArena,
    symbols: &'a mut SymbolArena,
    exprs: &'a mut Arena<HirExpr>,
    stmts: &'a mut Arena<HirStmt>,
    functions: &'a mut Arena<HirFunction>,
    limits: &'a Limits,
    ty_i32: Option<TypeId>,
    report_recovery: Option<&'a mut dyn FnMut(Span, TypeCheckError)>,
}

impl<'a> ExprMaterializer<'a> {
    fn for_stage(stage: &'a mut TypedStage, limits: &'a Limits) -> Self {
        Self {
            types: &mut stage.types,
            symbols: &mut stage.symbols,
            exprs: &mut stage.exprs,
            stmts: &mut stage.stmts,
            functions: &mut stage.functions,
            limits,
            ty_i32: None,
            report_recovery: None,
        }
    }

    fn recover(
        &mut self,
        expr: HirExprId,
        span: Span,
        error: TypeCheckError,
    ) -> Result<HirExprId, TypeCheckError> {
        if let Some(report) = &mut self.report_recovery {
            report(span, error);
            Ok(expr)
        } else {
            Err(error)
        }
    }

    fn alloc_expr(&mut self, kind: HirExprKind, ty: TypeId, span: Span) -> HirExprId {
        self.exprs.alloc(HirExpr { kind, ty, span })
    }

    fn compose(&mut self, ty: TypeId, components: Vec<HirExprId>, span: Span) -> HirExprId {
        self.alloc_expr(HirExprKind::Compose { ty, components }, ty, span)
    }

    fn index_type(&mut self) -> TypeId {
        let types = &mut self.types;
        *self
            .ty_i32
            .get_or_insert_with(|| types.scalar(ScalarTy::I32))
    }

    fn float_const(&mut self, scalar: ScalarTy, ty: TypeId, value: f64, span: Span) -> HirExprId {
        let value = match scalar {
            ScalarTy::F64 => ConstValue::F64(value),
            ScalarTy::F32 => ConstValue::F32(value as f32),
            ScalarTy::Bool | ScalarTy::I32 | ScalarTy::U32 => {
                unreachable!("matrix padding plan must use a float type")
            }
        };
        self.alloc_expr(HirExprKind::Const(value), ty, span)
    }

    fn type_ctor(
        &mut self,
        plan: TypeCtorPlan,
        hir_args: &[HirExprId],
        span: Span,
    ) -> Result<HirExprId, TypeCheckError> {
        let result = match plan {
            TypeCtorPlan::ScalarCtor { piece } | TypeCtorPlan::VectorCast { piece, .. } => {
                self.build_ctor_piece(piece, hir_args, span, false)
            }
            TypeCtorPlan::VectorSplat {
                scalar_piece,
                splat,
                result_ty,
            } => {
                let cast = self.build_ctor_piece(scalar_piece, hir_args, span, false);
                self.alloc_expr(
                    HirExprKind::Coerce {
                        expr: cast,
                        kind: Coercion::ScalarSplat(splat),
                    },
                    result_ty,
                    span,
                )
            }
            TypeCtorPlan::VectorCompose { pieces, result_ty } => {
                let components: Vec<HirExprId> = pieces
                    .into_iter()
                    .map(|p| self.build_ctor_piece(p, hir_args, span, true))
                    .collect();
                self.compose(result_ty, components, span)
            }
            TypeCtorPlan::MatrixDiagonal {
                diag_piece,
                cols,
                rows,
                col_ty,
                pad_scalar,
                pad_ty,
                result_ty,
            } => {
                let diag = self.build_ctor_piece(diag_piece, hir_args, span, false);
                let c_cnt = cols.count();
                let r_cnt = rows.count();
                let mut col_exprs = Vec::with_capacity(c_cnt as usize);
                for c in 0..c_cnt {
                    let mut elems = Vec::with_capacity(r_cnt as usize);
                    for r in 0..r_cnt {
                        if r == c {
                            elems.push(diag);
                        } else {
                            elems.push(self.float_const(pad_scalar, pad_ty, 0.0, span));
                        }
                    }
                    col_exprs.push(self.compose(col_ty, elems, span));
                }
                self.compose(result_ty, col_exprs, span)
            }
            TypeCtorPlan::MatrixCompose {
                col_ty,
                columns,
                result_ty,
            } => {
                let use_arg_span = !(hir_args.len() == 1
                    && matches!(
                        self.types.get(self.exprs.get(hir_args[0]).ty),
                        Type::Matrix { .. }
                    ));
                let mut col_exprs = Vec::with_capacity(columns.len());
                for col in columns {
                    match col {
                        MatrixColPlan::Single(piece) => {
                            col_exprs.push(self.build_ctor_piece(
                                piece,
                                hir_args,
                                span,
                                use_arg_span,
                            ));
                        }
                        MatrixColPlan::Compose(pieces) => {
                            let elems: Vec<HirExprId> = pieces
                                .into_iter()
                                .map(|p| self.build_ctor_piece(p, hir_args, span, use_arg_span))
                                .collect();
                            col_exprs.push(self.compose(col_ty, elems, span));
                        }
                    }
                }
                self.compose(result_ty, col_exprs, span)
            }
            TypeCtorPlan::StructCompose {
                field_convs: convs,
                result_ty,
            }
            | TypeCtorPlan::ArrayCompose {
                elem_convs: convs,
                result_ty,
            } => {
                let mut components = Vec::with_capacity(convs.len());
                for (index, (&arg, conv_res)) in hir_args.iter().zip(convs).enumerate() {
                    let arg_span = self.exprs.get(arg).span;
                    let component = match conv_res {
                        Ok(conv) => self.apply_operand_conv(arg, conv, arg_span),
                        Err(err) => self.recover(arg, arg_span, err),
                    };
                    components.push(component.map_err(|mut err| {
                        err.arg_index = Some(index);
                        err
                    })?);
                }
                self.compose(result_ty, components, span)
            }
        };
        Ok(result)
    }

    fn build_ctor_piece(
        &mut self,
        piece: CtorPiece,
        hir_args: &[HirExprId],
        span: Span,
        use_arg_span: bool,
    ) -> HirExprId {
        match piece {
            CtorPiece::Arg {
                arg_index,
                matrix_col,
                scalar_comp,
                prefix_swizzle,
                cast,
                result_ty,
            } => {
                let mut expr = hir_args[arg_index];
                let sp = if use_arg_span {
                    self.exprs.get(expr).span
                } else {
                    span
                };
                if let Some((col, col_ty)) = matrix_col {
                    let ty_i32 = self.index_type();
                    let c_idx = self.alloc_expr(
                        HirExprKind::Const(ConstValue::I32(col as i32)),
                        ty_i32,
                        sp,
                    );
                    expr = self.alloc_expr(
                        HirExprKind::Index {
                            base: expr,
                            index: c_idx,
                        },
                        col_ty,
                        sp,
                    );
                }
                if let Some((comp, s_ty)) = scalar_comp {
                    expr = self.alloc_expr(
                        HirExprKind::Swizzle {
                            base: expr,
                            indices: [comp, 0, 0, 0],
                            len: 1,
                        },
                        s_ty,
                        sp,
                    );
                } else if let Some((len, sub_ty)) = prefix_swizzle {
                    expr = self.alloc_expr(
                        HirExprKind::Swizzle {
                            base: expr,
                            indices: [0, 1, 2, 3],
                            len,
                        },
                        sub_ty,
                        sp,
                    );
                }
                self.apply_explicit_cast_plan(expr, cast, result_ty, sp)
            }
            CtorPiece::FloatPad { scalar, value, ty } => {
                let v = match value {
                    MatrixPad::Zero => 0.0,
                    MatrixPad::One => 1.0,
                };
                self.float_const(scalar, ty, v, span)
            }
        }
    }

    fn apply_operand_conv(
        &mut self,
        expr: HirExprId,
        conv: OperandConv,
        span: Span,
    ) -> Result<HirExprId, TypeCheckError> {
        let converted = match conv {
            OperandConv::None => expr,
            OperandConv::Coerce { kind, target_ty } => {
                wrap_coercion(self.exprs, expr, kind, target_ty, span)
            }
            OperandConv::CoerceThenSplat {
                scalar_coercion,
                scalar_ty,
                splat,
                target_ty,
            } => {
                let scalar = match scalar_coercion {
                    Some(c) => wrap_coercion(self.exprs, expr, c, scalar_ty, span),
                    None => expr,
                };
                wrap_coercion(
                    self.exprs,
                    scalar,
                    Coercion::ScalarSplat(splat),
                    target_ty,
                    span,
                )
            }
            OperandConv::LogicalCopy { target_ty } => {
                return self.logical_copy(expr, target_ty, span);
            }
        };
        Ok(converted)
    }

    fn logical_copy(
        &mut self,
        expr: HirExprId,
        target_ty: TypeId,
        span: Span,
    ) -> Result<HirExprId, TypeCheckError> {
        let from_ty = self.exprs.get(expr).ty;
        if from_ty == target_ty {
            return Ok(expr);
        }
        let has_side_effects = expr_has_side_effects_in(
            self.exprs,
            &self.symbols.symbols,
            expr,
            Some(self.limits.max_parse_depth),
        )
        .unwrap_or(true);
        if has_side_effects {
            if type_needs_matrix_storage_lowering(from_ty, false, None, false, self.types, 0) {
                return self.capture_matrix_copy(expr, from_ty, target_ty, span);
            }
            return self.recover(
                expr,
                span,
                TypeCheckError {
                    code: DiagCode::UnsupportedFeature,
                    message: "cannot copy between differently laid-out aggregate types using a non-pure expression".into(),
                    arg_index: None,
                },
            );
        }
        self.rebuild_logical_copy(expr, from_ty, target_ty, span, 0)
    }

    fn capture_matrix_copy(
        &mut self,
        expr: HirExprId,
        from_ty: TypeId,
        target_ty: TypeId,
        span: Span,
    ) -> Result<HirExprId, TypeCheckError> {
        let param = self.symbols.symbols.alloc(Symbol::new(
            "source",
            from_ty,
            SymbolKind::Param { dir: ParamDir::In },
            span,
        ));
        let captured = self.alloc_expr(HirExprKind::Symbol(param), from_ty, span);
        let repacked = self.rebuild_logical_copy(captured, from_ty, target_ty, span, 0)?;
        let ret = self.stmts.alloc(HirStmt {
            kind: HirStmtKind::Return(Some(repacked)),
            span,
        });
        let name = format!("__matrix_copy_{}", self.functions.len());
        let sig = self.symbols.func_sigs.alloc(FunctionSig {
            name: name.clone(),
            ret_ty: target_ty,
            params: vec![ParamSig {
                name: Some("source".into()),
                ty: from_ty,
                dir: ParamDir::In,
                memory: Default::default(),
                symbol: Some(param),
            }],
            has_body: true,
            span,
        });
        let helper = self.functions.alloc(HirFunction {
            name,
            sig,
            params: vec![param],
            ret_ty: target_ty,
            body: vec![ret],
            span,
            reachable: true,
            writes_storage: false,
        });
        // WARN(spec-reading): passing the source by value evaluates it once at the original expression site, GLSL 4.60 §§5.9 and 6.1.1
        Ok(self.alloc_expr(
            HirExprKind::Call {
                target: CallTarget::User(helper),
                args: vec![expr],
            },
            target_ty,
            span,
        ))
    }

    fn rebuild_logical_copy(
        &mut self,
        expr_id: HirExprId,
        from_ty: TypeId,
        target_ty: TypeId,
        span: Span,
        depth: usize,
    ) -> Result<HirExprId, TypeCheckError> {
        if from_ty == target_ty {
            return Ok(expr_id);
        }
        if depth >= self.limits.max_type_depth {
            return self.recover(
                expr_id,
                span,
                TypeCheckError {
                    code: DiagCode::TypeDepthExceeded,
                    message: "aggregate copy exceeds maximum type nesting depth".into(),
                    arg_index: None,
                },
            );
        }
        let result = match (
            self.types.get(from_ty).clone(),
            self.types.get(target_ty).clone(),
        ) {
            (Type::Struct(from_def), Type::Struct(to_def))
                if from_def.fields.len() == to_def.fields.len() =>
            {
                let mut components = Vec::with_capacity(to_def.fields.len());
                for (i, (ff, tf)) in from_def.fields.iter().zip(&to_def.fields).enumerate() {
                    let field_expr = self.alloc_expr(
                        HirExprKind::Field {
                            base: expr_id,
                            field_index: i as u32,
                        },
                        ff.ty,
                        span,
                    );
                    let converted =
                        self.rebuild_logical_copy(field_expr, ff.ty, tf.ty, span, depth + 1)?;
                    components.push(converted);
                }
                self.compose(target_ty, components, span)
            }
            (
                Type::Array {
                    elem: from_elem,
                    size: ArraySize::Constant(n),
                    ..
                },
                Type::Array {
                    elem: to_elem,
                    size: ArraySize::Constant(m),
                    ..
                },
            ) if n == m => {
                let mut components = Vec::with_capacity(n as usize);
                let ty_i32 = self.index_type();
                for i in 0..n {
                    let idx_expr = self.alloc_expr(
                        HirExprKind::Const(ConstValue::I32(i as i32)),
                        ty_i32,
                        span,
                    );
                    let elem_expr = self.alloc_expr(
                        HirExprKind::Index {
                            base: expr_id,
                            index: idx_expr,
                        },
                        from_elem,
                        span,
                    );
                    let converted =
                        self.rebuild_logical_copy(elem_expr, from_elem, to_elem, span, depth + 1)?;
                    components.push(converted);
                }
                self.compose(target_ty, components, span)
            }
            (
                Type::Array {
                    size: ArraySize::Runtime,
                    ..
                },
                Type::Array {
                    size: ArraySize::Runtime,
                    ..
                },
            )
            | (Type::Image { .. }, Type::Image { .. }) => expr_id,
            _ => {
                return self.recover(
                    expr_id,
                    span,
                    TypeCheckError::type_mismatch("expression type does not match expected type"),
                );
            }
        };
        Ok(result)
    }

    fn apply_explicit_cast_plan(
        &mut self,
        expr: HirExprId,
        plan: ExplicitCastPlan,
        dst_ty: TypeId,
        span: Span,
    ) -> HirExprId {
        match plan {
            ExplicitCastPlan::Identity => expr,
            ExplicitCastPlan::Coerce(c) => wrap_coercion(self.exprs, expr, c, dst_ty, span),
            ExplicitCastPlan::TwoStepCoerce {
                mid_ty,
                first,
                second,
            } => {
                let mid = wrap_coercion(self.exprs, expr, first, mid_ty, span);
                wrap_coercion(self.exprs, mid, second, dst_ty, span)
            }
            ExplicitCastPlan::TypeCtor => self.alloc_expr(
                HirExprKind::Call {
                    target: CallTarget::TypeCtor(dst_ty),
                    args: vec![expr],
                },
                dst_ty,
                span,
            ),
        }
    }
}

fn wrap_coercion(
    exprs: &mut Arena<HirExpr>,
    expr_id: HirExprId,
    kind: Coercion,
    target_ty: TypeId,
    span: Span,
) -> HirExprId {
    exprs.alloc(HirExpr {
        kind: HirExprKind::Coerce {
            expr: expr_id,
            kind,
        },
        ty: target_ty,
        span,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TypeCheckError {
    pub(crate) code: DiagCode,
    pub(crate) message: String,
    pub(crate) arg_index: Option<usize>,
}

impl TypeCheckError {
    pub(super) fn type_mismatch(message: impl Into<String>) -> Self {
        Self {
            code: DiagCode::TypeMismatch,
            message: message.into(),
            arg_index: None,
        }
    }

    fn type_mismatch_arg(arg_index: usize, message: impl Into<String>) -> Self {
        Self {
            code: DiagCode::TypeMismatch,
            message: message.into(),
            arg_index: Some(arg_index),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OperandConv {
    None,
    Coerce {
        kind: Coercion,
        target_ty: TypeId,
    },
    CoerceThenSplat {
        scalar_coercion: Option<Coercion>,
        scalar_ty: TypeId,
        splat: VecSize,
        target_ty: TypeId,
    },
    LogicalCopy {
        target_ty: TypeId,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExplicitCastPlan {
    Identity,
    Coerce(Coercion),
    TwoStepCoerce {
        mid_ty: TypeId,
        first: Coercion,
        second: Coercion,
    },
    TypeCtor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UnaryOpDecision {
    pub(crate) result_ty: TypeId,
    pub(crate) requires_lvalue: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BinaryOpDecision {
    pub(crate) result_ty: TypeId,
    pub(crate) lhs_conv: OperandConv,
    pub(crate) rhs_conv: OperandConv,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AssignOpDecision {
    pub(crate) result_ty: TypeId,
    pub(crate) rhs_conv: OperandConv,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TernaryDecision {
    pub(crate) result_ty: TypeId,
    pub(crate) then_conv: OperandConv,
    pub(crate) else_conv: OperandConv,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FieldAccessDecision {
    StructField {
        field_index: u32,
        field_ty: TypeId,
    },
    VectorSwizzle {
        indices: [u8; 4],
        len: u8,
        result_ty: TypeId,
    },
    ScalarIdentity {
        result_ty: TypeId,
    },
    ScalarSplat {
        size: VecSize,
        result_ty: TypeId,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MatrixPad {
    Zero,
    One,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CtorPiece {
    Arg {
        arg_index: usize,
        matrix_col: Option<(u32, TypeId)>,
        scalar_comp: Option<(u8, TypeId)>,
        prefix_swizzle: Option<(u8, TypeId)>,
        cast: ExplicitCastPlan,
        result_ty: TypeId,
    },
    FloatPad {
        scalar: ScalarTy,
        value: MatrixPad,
        ty: TypeId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MatrixColPlan {
    Single(CtorPiece),
    Compose(Vec<CtorPiece>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TypeCtorPlan {
    ScalarCtor {
        piece: CtorPiece,
    },
    VectorSplat {
        scalar_piece: CtorPiece,
        splat: VecSize,
        result_ty: TypeId,
    },
    VectorCast {
        piece: CtorPiece,
        result_ty: TypeId,
    },
    VectorCompose {
        pieces: Vec<CtorPiece>,
        result_ty: TypeId,
    },
    MatrixDiagonal {
        diag_piece: CtorPiece,
        cols: VecSize,
        rows: VecSize,
        col_ty: TypeId,
        pad_scalar: ScalarTy,
        pad_ty: TypeId,
        result_ty: TypeId,
    },
    MatrixCompose {
        col_ty: TypeId,
        columns: Vec<MatrixColPlan>,
        result_ty: TypeId,
    },
    StructCompose {
        field_convs: Vec<Result<OperandConv, TypeCheckError>>,
        result_ty: TypeId,
    },
    ArrayCompose {
        elem_convs: Vec<Result<OperandConv, TypeCheckError>>,
        result_ty: TypeId,
    },
}

#[derive(Clone, Copy)]
enum ValueShape {
    Scalar(ScalarTy),
    Vector {
        scalar: ScalarTy,
        size: VecSize,
    },
    Matrix {
        scalar: ScalarTy,
        cols: VecSize,
        rows: VecSize,
    },
    Other,
}

fn value_shape(ty: &Type) -> ValueShape {
    match *ty {
        Type::Scalar(s) => ValueShape::Scalar(s),
        Type::Vector { scalar, size } => ValueShape::Vector { scalar, size },
        Type::Matrix { scalar, cols, rows } => ValueShape::Matrix { scalar, cols, rows },
        Type::Void
        | Type::Array { .. }
        | Type::Struct(_)
        | Type::CombinedSampler { .. }
        | Type::Texture { .. }
        | Type::SamplerObject { .. }
        | Type::Image { .. }
        | Type::Atomic(_) => ValueShape::Other,
    }
}

pub(super) fn is_scalar_bool(types: &TypeArena, ty: TypeId) -> bool {
    match types.get(ty) {
        Type::Scalar(s) => match s {
            ScalarTy::Bool => true,
            ScalarTy::I32 | ScalarTy::U32 | ScalarTy::F32 | ScalarTy::F64 => false,
        },
        Type::Void
        | Type::Vector { .. }
        | Type::Matrix { .. }
        | Type::Array { .. }
        | Type::Struct(_)
        | Type::CombinedSampler { .. }
        | Type::Texture { .. }
        | Type::SamplerObject { .. }
        | Type::Image { .. }
        | Type::Atomic(_) => false,
    }
}

fn is_valid_index_type(types: &TypeArena, ty: TypeId) -> bool {
    match types.get(ty) {
        Type::Scalar(s) => match s {
            ScalarTy::I32 | ScalarTy::U32 => true,
            ScalarTy::Bool | ScalarTy::F32 | ScalarTy::F64 => false,
        },
        Type::Void
        | Type::Vector { .. }
        | Type::Matrix { .. }
        | Type::Array { .. }
        | Type::Struct(_)
        | Type::CombinedSampler { .. }
        | Type::Texture { .. }
        | Type::SamplerObject { .. }
        | Type::Image { .. }
        | Type::Atomic(_) => false,
    }
}

fn vec_size_for_swizzle_len(len: u8) -> VecSize {
    match len {
        2 => VecSize::Two,
        3 => VecSize::Three,
        4 => VecSize::Four,
        other => unreachable!("multi-component swizzle length must be 2..=4, got {other}"),
    }
}

pub(crate) fn types_logically_equal(
    types: &TypeArena,
    a: TypeId,
    b: TypeId,
    max_type_depth: usize,
) -> bool {
    TypeArena::types_equal_with(
        types,
        a,
        types,
        b,
        TypeEqOpts::EXACT_SAME_STAGE,
        max_type_depth.max(64),
    )
}

pub(crate) fn has_explicit_layout(types: &TypeArena, ty: TypeId) -> bool {
    match types.get(ty) {
        Type::Struct(def) => def.layout.is_some(),
        Type::Array { stride, elem, .. } => stride.is_some() || has_explicit_layout(types, *elem),
        Type::Void
        | Type::Scalar(_)
        | Type::Vector { .. }
        | Type::Matrix { .. }
        | Type::CombinedSampler { .. }
        | Type::Texture { .. }
        | Type::SamplerObject { .. }
        | Type::Image { .. }
        | Type::Atomic(_) => false,
    }
}

pub(crate) fn plan_implicit_conversion(
    types: &TypeArena,
    from_ty: TypeId,
    target_ty: TypeId,
    max_type_depth: usize,
) -> Result<OperandConv, TypeCheckError> {
    if from_ty == target_ty {
        return Ok(OperandConv::None);
    }
    if types_logically_equal(types, from_ty, target_ty, max_type_depth) {
        if layouts_may_differ(from_ty, target_ty, types, 0) {
            return Ok(OperandConv::LogicalCopy { target_ty });
        }
        return Ok(OperandConv::None);
    }
    // WARN(spec-reading): applies GLSL 4.60 implicit conversion table regardless of #version (e.g. int->uint pre-4.00, int->float pre-1.20), GLSL 4.60 §4.1.10
    if let Some(kind) = implicit_conversion(from_ty, target_ty, types) {
        return Ok(OperandConv::Coerce { kind, target_ty });
    }
    Err(TypeCheckError::type_mismatch(
        "expression type does not match expected type",
    ))
}

#[cfg(test)]
pub(crate) fn apply_coercion_result_ty(
    types: &mut TypeArena,
    from_ty: TypeId,
    c: Coercion,
) -> Result<TypeId, TypeCheckError> {
    let target_scalar = match c {
        Coercion::IntToUint | Coercion::IntToUintCast | Coercion::BoolToU32 => ScalarTy::U32,
        Coercion::IntToFloat | Coercion::UintToFloat => ScalarTy::F32,
        Coercion::FloatToDouble | Coercion::IntToDouble | Coercion::UintToDouble => ScalarTy::F64,
        Coercion::BoolToI32 | Coercion::UintToInt => ScalarTy::I32,
        Coercion::U32ToBool | Coercion::I32ToBool => ScalarTy::Bool,
        Coercion::ScalarSplat(size) => {
            return match types.get(from_ty).clone() {
                Type::Scalar(s) => Ok(types.vec(s, size)),
                Type::Void
                | Type::Vector { .. }
                | Type::Matrix { .. }
                | Type::Array { .. }
                | Type::Struct(_)
                | Type::CombinedSampler { .. }
                | Type::Texture { .. }
                | Type::SamplerObject { .. }
                | Type::Image { .. }
                | Type::Atomic(_) => Err(TypeCheckError::type_mismatch(
                    "scalar splat coercion requires a scalar operand",
                )),
            };
        }
        Coercion::WidenToVec4 => {
            return match types.get(from_ty).clone() {
                Type::Scalar(s) | Type::Vector { scalar: s, .. } => Ok(types.vec(s, VecSize::Four)),
                Type::Void
                | Type::Matrix { .. }
                | Type::Array { .. }
                | Type::Struct(_)
                | Type::CombinedSampler { .. }
                | Type::Texture { .. }
                | Type::SamplerObject { .. }
                | Type::Image { .. }
                | Type::Atomic(_) => Err(TypeCheckError::type_mismatch(
                    "vec4 widening coercion requires a scalar or vector operand",
                )),
            };
        }
    };
    match types.get(from_ty).clone() {
        Type::Scalar(_) => Ok(types.scalar(target_scalar)),
        Type::Vector { size, .. } => Ok(types.vec(target_scalar, size)),
        Type::Matrix { cols, rows, .. } => Ok(types.mat(target_scalar, cols, rows)),
        Type::Void
        | Type::Array { .. }
        | Type::Struct(_)
        | Type::CombinedSampler { .. }
        | Type::Texture { .. }
        | Type::SamplerObject { .. }
        | Type::Image { .. }
        | Type::Atomic(_) => Err(TypeCheckError::type_mismatch(
            "scalar coercion requires a scalar, vector, or matrix operand",
        )),
    }
}

// WARN(spec-reading): derives common binary scalar type from overload::implicit_conversion ladder (int < uint < float < double), GLSL 4.60 §4.1.10
pub(crate) fn common_numeric_scalar(
    types: &mut TypeArena,
    a: ScalarTy,
    b: ScalarTy,
) -> Option<ScalarTy> {
    if a == ScalarTy::Bool || b == ScalarTy::Bool {
        return None;
    }
    if a == b {
        return Some(a);
    }
    let a_ty = types.scalar(a);
    let b_ty = types.scalar(b);
    if implicit_conversion(a_ty, b_ty, types).is_some() {
        Some(b)
    } else if implicit_conversion(b_ty, a_ty, types).is_some() {
        Some(a)
    } else {
        None
    }
}

fn plan_non_implicit_explicit_cast(
    src: ScalarTy,
    dst: ScalarTy,
    i32_mid_ty: TypeId,
) -> ExplicitCastPlan {
    match (src, dst) {
        (ScalarTy::U32, ScalarTy::I32) => ExplicitCastPlan::Coerce(Coercion::UintToInt),
        (ScalarTy::Bool, ScalarTy::U32) => ExplicitCastPlan::Coerce(Coercion::BoolToU32),
        (ScalarTy::U32, ScalarTy::Bool) => ExplicitCastPlan::Coerce(Coercion::U32ToBool),
        (ScalarTy::Bool, ScalarTy::I32) => ExplicitCastPlan::Coerce(Coercion::BoolToI32),
        (ScalarTy::I32, ScalarTy::Bool) => ExplicitCastPlan::Coerce(Coercion::I32ToBool),
        (ScalarTy::Bool, ScalarTy::F32) => ExplicitCastPlan::TwoStepCoerce {
            mid_ty: i32_mid_ty,
            first: Coercion::BoolToI32,
            second: Coercion::IntToFloat,
        },
        (ScalarTy::Bool, ScalarTy::F64) => ExplicitCastPlan::TwoStepCoerce {
            mid_ty: i32_mid_ty,
            first: Coercion::BoolToI32,
            second: Coercion::IntToDouble,
        },
        (ScalarTy::F32 | ScalarTy::F64, ScalarTy::Bool | ScalarTy::I32 | ScalarTy::U32)
        | (ScalarTy::F64, ScalarTy::F32) => ExplicitCastPlan::TypeCtor,
        // Handled by identity / implicit_conversion before calling this helper.
        (ScalarTy::Bool, ScalarTy::Bool)
        | (ScalarTy::I32, ScalarTy::I32 | ScalarTy::U32 | ScalarTy::F32 | ScalarTy::F64)
        | (ScalarTy::U32, ScalarTy::U32 | ScalarTy::F32 | ScalarTy::F64)
        | (ScalarTy::F32, ScalarTy::F32 | ScalarTy::F64)
        | (ScalarTy::F64, ScalarTy::F64) => ExplicitCastPlan::TypeCtor,
    }
}

pub(crate) fn plan_explicit_scalar_cast(
    types: &mut TypeArena,
    src: ScalarTy,
    dst: ScalarTy,
) -> ExplicitCastPlan {
    if src == dst {
        return ExplicitCastPlan::Identity;
    }
    if (src, dst) == (ScalarTy::I32, ScalarTy::U32) {
        return ExplicitCastPlan::Coerce(Coercion::IntToUintCast);
    }
    let src_ty = types.scalar(src);
    let dst_ty = types.scalar(dst);
    if let Some(c) = implicit_conversion(src_ty, dst_ty, types) {
        return ExplicitCastPlan::Coerce(c);
    }
    let i32_ty = types.scalar(ScalarTy::I32);
    plan_non_implicit_explicit_cast(src, dst, i32_ty)
}

pub(crate) fn plan_explicit_vector_cast(
    types: &mut TypeArena,
    src: ScalarTy,
    dst: ScalarTy,
    size: VecSize,
) -> ExplicitCastPlan {
    if src == dst {
        return ExplicitCastPlan::Identity;
    }
    let src_ty = types.vec(src, size);
    let dst_ty = types.vec(dst, size);
    if let Some(c) = implicit_conversion(src_ty, dst_ty, types) {
        return ExplicitCastPlan::Coerce(c);
    }
    let i32_vec_ty = types.vec(ScalarTy::I32, size);
    plan_non_implicit_explicit_cast(src, dst, i32_vec_ty)
}

fn unary_requires_lvalue(op: UnaryOp) -> bool {
    match op {
        UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec => true,
        UnaryOp::Plus | UnaryOp::Neg | UnaryOp::Not | UnaryOp::BitNot => false,
    }
}

pub(crate) fn check_unary_op_types(
    types: &TypeArena,
    op: UnaryOp,
    operand_ty: TypeId,
) -> Result<UnaryOpDecision, TypeCheckError> {
    let shape = value_shape(types.get(operand_ty));
    let requires_lvalue = unary_requires_lvalue(op);
    match op {
        UnaryOp::Plus | UnaryOp::Neg => match shape {
            ValueShape::Scalar(s)
            | ValueShape::Vector { scalar: s, .. }
            | ValueShape::Matrix { scalar: s, .. }
                if s != ScalarTy::Bool =>
            {
                Ok(UnaryOpDecision {
                    result_ty: operand_ty,
                    requires_lvalue,
                })
            }
            ValueShape::Scalar(_)
            | ValueShape::Vector { .. }
            | ValueShape::Matrix { .. }
            | ValueShape::Other => Err(TypeCheckError::type_mismatch(
                "unary arithmetic operator requires numeric scalar, vector, or matrix",
            )),
        },
        UnaryOp::Not => match shape {
            ValueShape::Scalar(ScalarTy::Bool) => Ok(UnaryOpDecision {
                result_ty: operand_ty,
                requires_lvalue,
            }),
            ValueShape::Scalar(ScalarTy::I32 | ScalarTy::U32 | ScalarTy::F32 | ScalarTy::F64)
            | ValueShape::Vector { .. }
            | ValueShape::Matrix { .. }
            | ValueShape::Other => Err(TypeCheckError::type_mismatch(
                "logical `!` requires a scalar `bool` operand",
            )),
        },
        UnaryOp::BitNot => match shape {
            ValueShape::Scalar(s) | ValueShape::Vector { scalar: s, .. } if s.is_integer() => {
                Ok(UnaryOpDecision {
                    result_ty: operand_ty,
                    requires_lvalue,
                })
            }
            ValueShape::Scalar(_)
            | ValueShape::Vector { .. }
            | ValueShape::Matrix { .. }
            | ValueShape::Other => Err(TypeCheckError::type_mismatch(
                "bitwise `~` requires integer scalar or vector",
            )),
        },
        UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec => match shape {
            ValueShape::Scalar(s)
            | ValueShape::Vector { scalar: s, .. }
            | ValueShape::Matrix { scalar: s, .. }
                if s != ScalarTy::Bool =>
            {
                Ok(UnaryOpDecision {
                    result_ty: operand_ty,
                    requires_lvalue,
                })
            }
            ValueShape::Scalar(_)
            | ValueShape::Vector { .. }
            | ValueShape::Matrix { .. }
            | ValueShape::Other => Err(TypeCheckError::type_mismatch(
                "increment/decrement requires numeric scalar, vector, or matrix",
            )),
        },
    }
}

fn direct_implicit_conv(types: &TypeArena, from_ty: TypeId, target_ty: TypeId) -> OperandConv {
    if from_ty == target_ty {
        return OperandConv::None;
    }
    match implicit_conversion(from_ty, target_ty, types) {
        Some(kind) => OperandConv::Coerce { kind, target_ty },
        None => OperandConv::None,
    }
}

pub(crate) fn check_binary_op_types(
    types: &mut TypeArena,
    op: BinaryOp,
    lhs_ty: TypeId,
    rhs_ty: TypeId,
    max_type_depth: usize,
) -> Result<BinaryOpDecision, TypeCheckError> {
    let l_shape = value_shape(types.get(lhs_ty));
    let r_shape = value_shape(types.get(rhs_ty));

    match op {
        // WARN(spec-reading): restricts &&, ||, ^^ to scalar bool operands without implicit conversion, GLSL 4.60 §5.9
        BinaryOp::LogAnd | BinaryOp::LogOr | BinaryOp::LogXor => match (l_shape, r_shape) {
            (ValueShape::Scalar(ScalarTy::Bool), ValueShape::Scalar(ScalarTy::Bool)) => {
                let ty_bool = types.scalar(ScalarTy::Bool);
                Ok(BinaryOpDecision {
                    result_ty: ty_bool,
                    lhs_conv: OperandConv::None,
                    rhs_conv: OperandConv::None,
                })
            }
            (
                ValueShape::Scalar(_)
                | ValueShape::Vector { .. }
                | ValueShape::Matrix { .. }
                | ValueShape::Other,
                ValueShape::Scalar(_)
                | ValueShape::Vector { .. }
                | ValueShape::Matrix { .. }
                | ValueShape::Other,
            ) => Err(TypeCheckError::type_mismatch(
                "logical operator requires scalar `bool` operands",
            )),
        },
        BinaryOp::Eq | BinaryOp::Ne => {
            if types.is_opaque(lhs_ty, max_type_depth) || types.is_opaque(rhs_ty, max_type_depth) {
                return Err(TypeCheckError::type_mismatch(
                    "equality comparison is not allowed on opaque types",
                ));
            }
            let ty_bool = types.scalar(ScalarTy::Bool);
            if types_logically_equal(types, lhs_ty, rhs_ty, max_type_depth) {
                return Ok(BinaryOpDecision {
                    result_ty: ty_bool,
                    lhs_conv: OperandConv::None,
                    rhs_conv: OperandConv::None,
                });
            }
            if let Some(kind) = implicit_conversion(lhs_ty, rhs_ty, types) {
                return Ok(BinaryOpDecision {
                    result_ty: ty_bool,
                    lhs_conv: OperandConv::Coerce {
                        kind,
                        target_ty: rhs_ty,
                    },
                    rhs_conv: OperandConv::None,
                });
            }
            if let Some(kind) = implicit_conversion(rhs_ty, lhs_ty, types) {
                return Ok(BinaryOpDecision {
                    result_ty: ty_bool,
                    lhs_conv: OperandConv::None,
                    rhs_conv: OperandConv::Coerce {
                        kind,
                        target_ty: lhs_ty,
                    },
                });
            }
            Err(TypeCheckError::type_mismatch(
                "incompatible operand types for equality comparison",
            ))
        }
        BinaryOp::Lt | BinaryOp::Gt | BinaryOp::Le | BinaryOp::Ge => match (l_shape, r_shape) {
            (ValueShape::Scalar(ls), ValueShape::Scalar(rs))
                if ls != ScalarTy::Bool && rs != ScalarTy::Bool =>
            {
                let Some(common) = common_numeric_scalar(types, ls, rs) else {
                    return Err(TypeCheckError::type_mismatch(
                        "incompatible scalar types for relational operator",
                    ));
                };
                let common_ty = types.scalar(common);
                let ty_bool = types.scalar(ScalarTy::Bool);
                let lhs_conv = direct_implicit_conv(types, lhs_ty, common_ty);
                let rhs_conv = direct_implicit_conv(types, rhs_ty, common_ty);
                Ok(BinaryOpDecision {
                    result_ty: ty_bool,
                    lhs_conv,
                    rhs_conv,
                })
            }
            (
                ValueShape::Scalar(_)
                | ValueShape::Vector { .. }
                | ValueShape::Matrix { .. }
                | ValueShape::Other,
                ValueShape::Scalar(_)
                | ValueShape::Vector { .. }
                | ValueShape::Matrix { .. }
                | ValueShape::Other,
            ) => Err(TypeCheckError::type_mismatch(
                "relational operator requires numeric scalar operands",
            )),
        },
        // WARN(spec-reading): allows mixed int/uint shifts without converting RHS and keeps LHS result type, GLSL 4.60 §5.9
        BinaryOp::Shl | BinaryOp::Shr => match (l_shape, r_shape) {
            (ValueShape::Scalar(ls), ValueShape::Scalar(rs))
                if ls.is_integer() && rs.is_integer() =>
            {
                Ok(BinaryOpDecision {
                    result_ty: lhs_ty,
                    lhs_conv: OperandConv::None,
                    rhs_conv: OperandConv::None,
                })
            }
            (
                ValueShape::Vector {
                    scalar: ls,
                    size: ln,
                },
                ValueShape::Vector {
                    scalar: rs,
                    size: rn,
                },
            ) if ls.is_integer() && rs.is_integer() && ln == rn => Ok(BinaryOpDecision {
                result_ty: lhs_ty,
                lhs_conv: OperandConv::None,
                rhs_conv: OperandConv::None,
            }),
            (
                ValueShape::Vector {
                    scalar: ls,
                    size: ln,
                },
                ValueShape::Scalar(rs),
            ) if ls.is_integer() && rs.is_integer() => {
                let r_vec_ty = types.vec(rs, ln);
                Ok(BinaryOpDecision {
                    result_ty: lhs_ty,
                    lhs_conv: OperandConv::None,
                    rhs_conv: OperandConv::Coerce {
                        kind: Coercion::ScalarSplat(ln),
                        target_ty: r_vec_ty,
                    },
                })
            }
            (
                ValueShape::Scalar(_)
                | ValueShape::Vector { .. }
                | ValueShape::Matrix { .. }
                | ValueShape::Other,
                ValueShape::Scalar(_)
                | ValueShape::Vector { .. }
                | ValueShape::Matrix { .. }
                | ValueShape::Other,
            ) => Err(TypeCheckError::type_mismatch(
                "shift operator requires integer scalar/vector operands",
            )),
        },
        // WARN(spec-reading): restricts %, &, |, ^ to integer operands and widens mixed int/uint via common_numeric_scalar, GLSL 4.60 §5.9
        BinaryOp::BitAnd | BinaryOp::BitXor | BinaryOp::BitOr | BinaryOp::Mod => {
            match (l_shape, r_shape) {
                (ValueShape::Scalar(ls), ValueShape::Scalar(rs))
                    if ls.is_integer() && rs.is_integer() =>
                {
                    let Some(common) = common_numeric_scalar(types, ls, rs) else {
                        return Err(TypeCheckError::type_mismatch(
                            "integer binary operator requires matching integer scalar/vector operands",
                        ));
                    };
                    let cty = types.scalar(common);
                    let lhs_conv = direct_implicit_conv(types, lhs_ty, cty);
                    let rhs_conv = direct_implicit_conv(types, rhs_ty, cty);
                    Ok(BinaryOpDecision {
                        result_ty: cty,
                        lhs_conv,
                        rhs_conv,
                    })
                }
                (
                    ValueShape::Vector {
                        scalar: ls,
                        size: ln,
                    },
                    ValueShape::Vector {
                        scalar: rs,
                        size: rn,
                    },
                ) if ls.is_integer() && rs.is_integer() && ln == rn => {
                    let Some(common) = common_numeric_scalar(types, ls, rs) else {
                        return Err(TypeCheckError::type_mismatch(
                            "integer binary operator requires matching integer scalar/vector operands",
                        ));
                    };
                    let vty = types.vec(common, ln);
                    let lhs_conv = direct_implicit_conv(types, lhs_ty, vty);
                    let rhs_conv = direct_implicit_conv(types, rhs_ty, vty);
                    Ok(BinaryOpDecision {
                        result_ty: vty,
                        lhs_conv,
                        rhs_conv,
                    })
                }
                (
                    ValueShape::Vector {
                        scalar: ls,
                        size: ln,
                    },
                    ValueShape::Scalar(rs),
                ) if ls.is_integer() && rs.is_integer() => {
                    let Some(common) = common_numeric_scalar(types, ls, rs) else {
                        return Err(TypeCheckError::type_mismatch(
                            "integer binary operator requires matching integer scalar/vector operands",
                        ));
                    };
                    let s_ty = types.scalar(common);
                    let v_ty = types.vec(common, ln);
                    let lhs_conv = direct_implicit_conv(types, lhs_ty, v_ty);
                    let scalar_coercion = if rhs_ty == s_ty {
                        None
                    } else {
                        implicit_conversion(rhs_ty, s_ty, types)
                    };
                    Ok(BinaryOpDecision {
                        result_ty: v_ty,
                        lhs_conv,
                        rhs_conv: OperandConv::CoerceThenSplat {
                            scalar_coercion,
                            scalar_ty: s_ty,
                            splat: ln,
                            target_ty: v_ty,
                        },
                    })
                }
                (
                    ValueShape::Scalar(ls),
                    ValueShape::Vector {
                        scalar: rs,
                        size: rn,
                    },
                ) if ls.is_integer() && rs.is_integer() => {
                    let Some(common) = common_numeric_scalar(types, ls, rs) else {
                        return Err(TypeCheckError::type_mismatch(
                            "integer binary operator requires matching integer scalar/vector operands",
                        ));
                    };
                    let s_ty = types.scalar(common);
                    let v_ty = types.vec(common, rn);
                    let scalar_coercion = if lhs_ty == s_ty {
                        None
                    } else {
                        implicit_conversion(lhs_ty, s_ty, types)
                    };
                    let rhs_conv = direct_implicit_conv(types, rhs_ty, v_ty);
                    Ok(BinaryOpDecision {
                        result_ty: v_ty,
                        lhs_conv: OperandConv::CoerceThenSplat {
                            scalar_coercion,
                            scalar_ty: s_ty,
                            splat: rn,
                            target_ty: v_ty,
                        },
                        rhs_conv,
                    })
                }
                (
                    ValueShape::Scalar(_)
                    | ValueShape::Vector { .. }
                    | ValueShape::Matrix { .. }
                    | ValueShape::Other,
                    ValueShape::Scalar(_)
                    | ValueShape::Vector { .. }
                    | ValueShape::Matrix { .. }
                    | ValueShape::Other,
                ) => Err(TypeCheckError::type_mismatch(
                    "integer binary operator requires matching integer scalar/vector operands",
                )),
            }
        }
        // WARN(spec-reading): rejects bool in arithmetic and widens mixed scalar/vector/matrix operands via common_numeric_scalar, GLSL 4.60 §5.9
        BinaryOp::Add | BinaryOp::Sub | BinaryOp::Div | BinaryOp::Mul => {
            let is_mul = op == BinaryOp::Mul;
            match (l_shape, r_shape) {
                (ValueShape::Scalar(ls), ValueShape::Scalar(rs))
                    if ls != ScalarTy::Bool && rs != ScalarTy::Bool =>
                {
                    let Some(common) = common_numeric_scalar(types, ls, rs) else {
                        return Err(TypeCheckError::type_mismatch(
                            "incompatible operand types for arithmetic binary operator",
                        ));
                    };
                    let cty = types.scalar(common);
                    let lhs_conv = direct_implicit_conv(types, lhs_ty, cty);
                    let rhs_conv = direct_implicit_conv(types, rhs_ty, cty);
                    Ok(BinaryOpDecision {
                        result_ty: cty,
                        lhs_conv,
                        rhs_conv,
                    })
                }
                (
                    ValueShape::Vector {
                        scalar: ls,
                        size: ln,
                    },
                    ValueShape::Vector {
                        scalar: rs,
                        size: rn,
                    },
                ) if ls != ScalarTy::Bool && rs != ScalarTy::Bool && ln == rn => {
                    let Some(common) = common_numeric_scalar(types, ls, rs) else {
                        return Err(TypeCheckError::type_mismatch(
                            "incompatible operand types for arithmetic binary operator",
                        ));
                    };
                    let vty = types.vec(common, ln);
                    let lhs_conv = direct_implicit_conv(types, lhs_ty, vty);
                    let rhs_conv = direct_implicit_conv(types, rhs_ty, vty);
                    Ok(BinaryOpDecision {
                        result_ty: vty,
                        lhs_conv,
                        rhs_conv,
                    })
                }
                (
                    ValueShape::Vector {
                        scalar: ls,
                        size: ln,
                    },
                    ValueShape::Scalar(rs),
                ) if ls != ScalarTy::Bool && rs != ScalarTy::Bool => {
                    let Some(common) = common_numeric_scalar(types, ls, rs) else {
                        return Err(TypeCheckError::type_mismatch(
                            "incompatible operand types for arithmetic binary operator",
                        ));
                    };
                    let sty = types.scalar(common);
                    let vty = types.vec(common, ln);
                    let lhs_conv = direct_implicit_conv(types, lhs_ty, vty);
                    let scalar_coercion = if rhs_ty == sty {
                        None
                    } else {
                        implicit_conversion(rhs_ty, sty, types)
                    };
                    Ok(BinaryOpDecision {
                        result_ty: vty,
                        lhs_conv,
                        rhs_conv: OperandConv::CoerceThenSplat {
                            scalar_coercion,
                            scalar_ty: sty,
                            splat: ln,
                            target_ty: vty,
                        },
                    })
                }
                (
                    ValueShape::Scalar(ls),
                    ValueShape::Vector {
                        scalar: rs,
                        size: rn,
                    },
                ) if ls != ScalarTy::Bool && rs != ScalarTy::Bool => {
                    let Some(common) = common_numeric_scalar(types, ls, rs) else {
                        return Err(TypeCheckError::type_mismatch(
                            "incompatible operand types for arithmetic binary operator",
                        ));
                    };
                    let sty = types.scalar(common);
                    let vty = types.vec(common, rn);
                    let scalar_coercion = if lhs_ty == sty {
                        None
                    } else {
                        implicit_conversion(lhs_ty, sty, types)
                    };
                    let rhs_conv = direct_implicit_conv(types, rhs_ty, vty);
                    Ok(BinaryOpDecision {
                        result_ty: vty,
                        lhs_conv: OperandConv::CoerceThenSplat {
                            scalar_coercion,
                            scalar_ty: sty,
                            splat: rn,
                            target_ty: vty,
                        },
                        rhs_conv,
                    })
                }
                (
                    ValueShape::Matrix {
                        scalar: ls,
                        cols: lc,
                        rows: lr,
                    },
                    ValueShape::Scalar(rs),
                ) if ls.is_float() && rs != ScalarTy::Bool => {
                    let Some(common) = common_numeric_scalar(types, ls, rs) else {
                        return Err(TypeCheckError::type_mismatch(
                            "incompatible operand types for arithmetic binary operator",
                        ));
                    };
                    let sty = types.scalar(common);
                    let mty = types.mat(common, lc, lr);
                    let lhs_conv = direct_implicit_conv(types, lhs_ty, mty);
                    let rhs_conv = direct_implicit_conv(types, rhs_ty, sty);
                    Ok(BinaryOpDecision {
                        result_ty: mty,
                        lhs_conv,
                        rhs_conv,
                    })
                }
                (
                    ValueShape::Scalar(ls),
                    ValueShape::Matrix {
                        scalar: rs,
                        cols: rc,
                        rows: rr,
                    },
                ) if ls != ScalarTy::Bool && rs.is_float() => {
                    let Some(common) = common_numeric_scalar(types, ls, rs) else {
                        return Err(TypeCheckError::type_mismatch(
                            "incompatible operand types for arithmetic binary operator",
                        ));
                    };
                    let sty = types.scalar(common);
                    let mty = types.mat(common, rc, rr);
                    let lhs_conv = direct_implicit_conv(types, lhs_ty, sty);
                    let rhs_conv = direct_implicit_conv(types, rhs_ty, mty);
                    Ok(BinaryOpDecision {
                        result_ty: mty,
                        lhs_conv,
                        rhs_conv,
                    })
                }
                (
                    ValueShape::Matrix {
                        scalar: ls,
                        cols: lc,
                        rows: lr,
                    },
                    ValueShape::Matrix {
                        scalar: rs,
                        cols: rc,
                        rows: rr,
                    },
                ) if ls.is_float() && rs.is_float() => {
                    let Some(common) = common_numeric_scalar(types, ls, rs) else {
                        return Err(TypeCheckError::type_mismatch(
                            "incompatible operand types for arithmetic binary operator",
                        ));
                    };
                    if is_mul {
                        if lc != rr {
                            return Err(TypeCheckError::type_mismatch(
                                "matrix multiplication dimensions do not match",
                            ));
                        }
                        let lmty = types.mat(common, lc, lr);
                        let rmty = types.mat(common, rc, rr);
                        let out_ty = types.mat(common, rc, lr);
                        let lhs_conv = direct_implicit_conv(types, lhs_ty, lmty);
                        let rhs_conv = direct_implicit_conv(types, rhs_ty, rmty);
                        Ok(BinaryOpDecision {
                            result_ty: out_ty,
                            lhs_conv,
                            rhs_conv,
                        })
                    } else if lc == rc && lr == rr {
                        let mty = types.mat(common, lc, lr);
                        let lhs_conv = direct_implicit_conv(types, lhs_ty, mty);
                        let rhs_conv = direct_implicit_conv(types, rhs_ty, mty);
                        Ok(BinaryOpDecision {
                            result_ty: mty,
                            lhs_conv,
                            rhs_conv,
                        })
                    } else {
                        Err(TypeCheckError::type_mismatch(
                            "matrix operand dimensions do not match",
                        ))
                    }
                }
                (
                    ValueShape::Matrix {
                        scalar: ls,
                        cols: lc,
                        rows: lr,
                    },
                    ValueShape::Vector {
                        scalar: rs,
                        size: rn,
                    },
                ) if is_mul && ls.is_float() && rs != ScalarTy::Bool && lc == rn => {
                    let Some(common) = common_numeric_scalar(types, ls, rs) else {
                        return Err(TypeCheckError::type_mismatch(
                            "incompatible operand types for arithmetic binary operator",
                        ));
                    };
                    let mty = types.mat(common, lc, lr);
                    let in_vty = types.vec(common, rn);
                    let out_vty = types.vec(common, lr);
                    let lhs_conv = direct_implicit_conv(types, lhs_ty, mty);
                    let rhs_conv = direct_implicit_conv(types, rhs_ty, in_vty);
                    Ok(BinaryOpDecision {
                        result_ty: out_vty,
                        lhs_conv,
                        rhs_conv,
                    })
                }
                (
                    ValueShape::Vector {
                        scalar: ls,
                        size: ln,
                    },
                    ValueShape::Matrix {
                        scalar: rs,
                        cols: rc,
                        rows: rr,
                    },
                ) if is_mul && ls != ScalarTy::Bool && rs.is_float() && ln == rr => {
                    let Some(common) = common_numeric_scalar(types, ls, rs) else {
                        return Err(TypeCheckError::type_mismatch(
                            "incompatible operand types for arithmetic binary operator",
                        ));
                    };
                    let in_vty = types.vec(common, ln);
                    let mty = types.mat(common, rc, rr);
                    let out_vty = types.vec(common, rc);
                    let lhs_conv = direct_implicit_conv(types, lhs_ty, in_vty);
                    let rhs_conv = direct_implicit_conv(types, rhs_ty, mty);
                    Ok(BinaryOpDecision {
                        result_ty: out_vty,
                        lhs_conv,
                        rhs_conv,
                    })
                }
                (
                    ValueShape::Scalar(_)
                    | ValueShape::Vector { .. }
                    | ValueShape::Matrix { .. }
                    | ValueShape::Other,
                    ValueShape::Scalar(_)
                    | ValueShape::Vector { .. }
                    | ValueShape::Matrix { .. }
                    | ValueShape::Other,
                ) => Err(TypeCheckError::type_mismatch(
                    "incompatible operand types for arithmetic binary operator",
                )),
            }
        }
    }
}

pub(crate) fn check_assign_op_types(
    types: &mut TypeArena,
    op: AssignOp,
    lhs_ty: TypeId,
    rhs_ty: TypeId,
    max_type_depth: usize,
) -> Result<AssignOpDecision, TypeCheckError> {
    let Some(bin_op) = op.to_binary_op() else {
        let rhs_conv = plan_implicit_conversion(types, rhs_ty, lhs_ty, max_type_depth)?;
        return Ok(AssignOpDecision {
            result_ty: lhs_ty,
            rhs_conv,
        });
    };
    let bin = check_binary_op_types(types, bin_op, lhs_ty, rhs_ty, max_type_depth)?;
    if bin.result_ty != lhs_ty || bin.lhs_conv != OperandConv::None {
        return Err(TypeCheckError::type_mismatch(
            "compound assignment result type does not match left-hand side",
        ));
    }
    Ok(AssignOpDecision {
        result_ty: lhs_ty,
        rhs_conv: bin.rhs_conv,
    })
}

pub(crate) fn check_ternary_branch_types(
    types: &TypeArena,
    then_ty: TypeId,
    else_ty: TypeId,
    max_type_depth: usize,
) -> Result<TernaryDecision, TypeCheckError> {
    if then_ty == else_ty {
        return Ok(TernaryDecision {
            result_ty: then_ty,
            then_conv: OperandConv::None,
            else_conv: OperandConv::None,
        });
    }
    if types_logically_equal(types, then_ty, else_ty, max_type_depth) {
        // Prefer the non-laid-out type when joining a buffer struct/array with a local one.
        let target = if has_explicit_layout(types, then_ty) && !has_explicit_layout(types, else_ty)
        {
            else_ty
        } else {
            then_ty
        };
        let then_conv = plan_implicit_conversion(types, then_ty, target, max_type_depth)?;
        let else_conv = plan_implicit_conversion(types, else_ty, target, max_type_depth)?;
        return Ok(TernaryDecision {
            result_ty: target,
            then_conv,
            else_conv,
        });
    }
    if let Some(kind) = implicit_conversion(then_ty, else_ty, types) {
        return Ok(TernaryDecision {
            result_ty: else_ty,
            then_conv: OperandConv::Coerce {
                kind,
                target_ty: else_ty,
            },
            else_conv: OperandConv::None,
        });
    }
    if let Some(kind) = implicit_conversion(else_ty, then_ty, types) {
        return Ok(TernaryDecision {
            result_ty: then_ty,
            then_conv: OperandConv::None,
            else_conv: OperandConv::Coerce {
                kind,
                target_ty: then_ty,
            },
        });
    }
    Err(TypeCheckError::type_mismatch(
        "ternary branches have incompatible types",
    ))
}

// WARN(spec-reading): a conditional expression requires a scalar bool condition, GLSL 4.60 §5.9
pub(crate) fn check_ternary_condition_type(
    types: &TypeArena,
    cond_ty: TypeId,
) -> Result<(), TypeCheckError> {
    if !is_scalar_bool(types, cond_ty) {
        return Err(TypeCheckError::type_mismatch(
            "ternary condition must have type `bool`",
        ));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn check_ternary_types(
    types: &TypeArena,
    cond_ty: TypeId,
    then_ty: TypeId,
    else_ty: TypeId,
    max_type_depth: usize,
) -> Result<TernaryDecision, TypeCheckError> {
    check_ternary_condition_type(types, cond_ty)?;
    check_ternary_branch_types(types, then_ty, else_ty, max_type_depth)
}

pub(crate) fn check_index_base_type(
    types: &mut TypeArena,
    base_ty: TypeId,
) -> Result<TypeId, TypeCheckError> {
    match types.get(base_ty).clone() {
        Type::Array { elem, .. } => Ok(elem),
        Type::Vector { scalar, .. } => Ok(types.scalar(scalar)),
        Type::Matrix { scalar, rows, .. } => Ok(types.vec(scalar, rows)),
        Type::Void
        | Type::Scalar(_)
        | Type::Struct(_)
        | Type::CombinedSampler { .. }
        | Type::Texture { .. }
        | Type::SamplerObject { .. }
        | Type::Image { .. }
        | Type::Atomic(_) => Err(TypeCheckError::type_mismatch(
            "subscript operator requires an array, vector, or matrix",
        )),
    }
}

#[cfg(test)]
pub(crate) fn check_index_types(
    types: &mut TypeArena,
    base_ty: TypeId,
    index_ty: TypeId,
) -> Result<TypeId, TypeCheckError> {
    check_subscript_index_type(types, index_ty)?;
    check_index_base_type(types, base_ty)
}

// WARN(spec-reading): subscript indices must be scalar int or uint, GLSL 4.60 §§5.5–5.7
pub(crate) fn check_subscript_index_type(
    types: &TypeArena,
    index_ty: TypeId,
) -> Result<(), TypeCheckError> {
    if !is_valid_index_type(types, index_ty) {
        return Err(TypeCheckError::type_mismatch(
            "subscript index must be a scalar `int` or `uint`",
        ));
    }
    Ok(())
}

pub(crate) fn check_field_access(
    types: &mut TypeArena,
    base_ty: TypeId,
    field: &str,
) -> Result<FieldAccessDecision, TypeCheckError> {
    match types.get(base_ty).clone() {
        Type::Struct(def) => {
            if let Some((idx, f)) = def.fields.iter().enumerate().find(|(_, f)| f.name == field) {
                return Ok(FieldAccessDecision::StructField {
                    field_index: idx as u32,
                    field_ty: f.ty,
                });
            }
            Err(TypeCheckError {
                code: DiagCode::UndeclaredIdentifier,
                message: format!("struct has no field named `{field}`"),
                arg_index: None,
            })
        }
        Type::Vector { scalar, size } => {
            if let Some((indices, len)) = parse_swizzle(field, size.count()) {
                let result_ty = if len == 1 {
                    types.scalar(scalar)
                } else {
                    let vs = vec_size_for_swizzle_len(len);
                    types.vec(scalar, vs)
                };
                return Ok(FieldAccessDecision::VectorSwizzle {
                    indices,
                    len,
                    result_ty,
                });
            }
            Err(TypeCheckError {
                code: DiagCode::InvalidSwizzle,
                message: format!("invalid vector swizzle `.{field}`"),
                arg_index: None,
            })
        }
        // WARN(spec-reading): allows single-component and splat swizzles on scalars (e.g. s.x, s.xxx), GLSL 4.60 §5.5
        Type::Scalar(scalar) => {
            if let Some((_, len)) = parse_swizzle(field, 1) {
                if len == 1 {
                    return Ok(FieldAccessDecision::ScalarIdentity { result_ty: base_ty });
                }
                let size = vec_size_for_swizzle_len(len);
                let result_ty = types.vec(scalar, size);
                return Ok(FieldAccessDecision::ScalarSplat { size, result_ty });
            }
            Err(TypeCheckError {
                code: DiagCode::InvalidSwizzle,
                message: format!("invalid scalar swizzle `.{field}`"),
                arg_index: None,
            })
        }
        Type::Void
        | Type::Matrix { .. }
        | Type::Array { .. }
        | Type::CombinedSampler { .. }
        | Type::Texture { .. }
        | Type::SamplerObject { .. }
        | Type::Image { .. }
        | Type::Atomic(_) => Err(TypeCheckError {
            code: DiagCode::InvalidSwizzle,
            message: format!("field selection `.{field}` is not valid on this type"),
            arg_index: None,
        }),
    }
}

// WARN(spec-reading): an unsized array constructor takes its length from its arguments, GLSL 4.60 §5.4.4
pub(crate) fn infer_array_ctor_type(
    types: &mut TypeArena,
    target_ty: TypeId,
    arg_count: usize,
) -> Result<Option<(TypeId, TypeId)>, TypeCheckError> {
    let &Type::Array {
        elem,
        size: ArraySize::Runtime,
        stride,
    } = types.get(target_ty)
    else {
        return Ok(None);
    };
    if arg_count == 0 {
        return Err(TypeCheckError {
            code: DiagCode::InvalidArraySize,
            message: "unsized array constructor must have at least one element".into(),
            arg_index: None,
        });
    }
    let sized_ty = types.intern(Type::Array {
        elem,
        size: ArraySize::Constant(arg_count as u32),
        stride,
    });
    Ok(Some((sized_ty, elem)))
}

pub(crate) fn plan_type_ctor(
    types: &mut TypeArena,
    target_ty: TypeId,
    arg_tys: &[TypeId],
    max_type_depth: usize,
) -> Result<TypeCtorPlan, TypeCheckError> {
    match types.get(target_ty).clone() {
        Type::Scalar(dst_scalar) => plan_scalar_ctor(types, target_ty, dst_scalar, arg_tys),
        Type::Vector {
            scalar: dst_scalar,
            size: dst_size,
        } => plan_vector_ctor(types, target_ty, dst_scalar, dst_size, arg_tys),
        Type::Matrix {
            scalar: dst_scalar,
            cols,
            rows,
        } => plan_matrix_ctor(types, target_ty, dst_scalar, cols, rows, arg_tys),
        Type::Struct(def) => {
            if arg_tys.len() != def.fields.len() {
                return Err(TypeCheckError::type_mismatch(format!(
                    "struct constructor expects {} arguments, got {}",
                    def.fields.len(),
                    arg_tys.len()
                )));
            }
            let field_convs = arg_tys
                .iter()
                .zip(&def.fields)
                .map(|(&arg_ty, field)| {
                    plan_implicit_conversion(types, arg_ty, field.ty, max_type_depth)
                })
                .collect();
            Ok(TypeCtorPlan::StructCompose {
                field_convs,
                result_ty: target_ty,
            })
        }
        Type::Array { elem, size, .. } => match size {
            ArraySize::Constant(n) => {
                if arg_tys.len() != n as usize {
                    return Err(TypeCheckError::type_mismatch(format!(
                        "array constructor expects {n} elements, got {}",
                        arg_tys.len()
                    )));
                }
                let elem_convs = arg_tys
                    .iter()
                    .map(|&arg_ty| plan_implicit_conversion(types, arg_ty, elem, max_type_depth))
                    .collect();
                Ok(TypeCtorPlan::ArrayCompose {
                    elem_convs,
                    result_ty: target_ty,
                })
            }
            ArraySize::Runtime => Err(TypeCheckError::type_mismatch(
                "cannot construct a value of this type",
            )),
        },
        Type::Void
        | Type::CombinedSampler { .. }
        | Type::Texture { .. }
        | Type::SamplerObject { .. }
        | Type::Image { .. }
        | Type::Atomic(_) => Err(TypeCheckError::type_mismatch(
            "cannot construct a value of this type",
        )),
    }
}

fn plan_scalar_ctor(
    types: &mut TypeArena,
    dst_ty: TypeId,
    dst_scalar: ScalarTy,
    arg_tys: &[TypeId],
) -> Result<TypeCtorPlan, TypeCheckError> {
    if arg_tys.len() != 1 {
        return Err(TypeCheckError::type_mismatch(format!(
            "scalar constructor expects 1 argument, got {}",
            arg_tys.len()
        )));
    }
    let piece = match value_shape(types.get(arg_tys[0])) {
        ValueShape::Scalar(src_s) => CtorPiece::Arg {
            arg_index: 0,
            matrix_col: None,
            scalar_comp: None,
            prefix_swizzle: None,
            cast: plan_explicit_scalar_cast(types, src_s, dst_scalar),
            result_ty: dst_ty,
        },
        ValueShape::Vector { scalar: src_s, .. } => {
            let s_ty = types.scalar(src_s);
            CtorPiece::Arg {
                arg_index: 0,
                matrix_col: None,
                scalar_comp: Some((0, s_ty)),
                prefix_swizzle: None,
                cast: plan_explicit_scalar_cast(types, src_s, dst_scalar),
                result_ty: dst_ty,
            }
        }
        ValueShape::Matrix {
            scalar: src_s,
            rows,
            ..
        } => {
            let col_ty = types.vec(src_s, rows);
            let s_ty = types.scalar(src_s);
            CtorPiece::Arg {
                arg_index: 0,
                matrix_col: Some((0, col_ty)),
                scalar_comp: Some((0, s_ty)),
                prefix_swizzle: None,
                cast: plan_explicit_scalar_cast(types, src_s, dst_scalar),
                result_ty: dst_ty,
            }
        }
        ValueShape::Other => {
            return Err(TypeCheckError::type_mismatch(
                "scalar constructor argument must be scalar, vector, or matrix",
            ));
        }
    };
    Ok(TypeCtorPlan::ScalarCtor { piece })
}

fn plan_vector_ctor(
    types: &mut TypeArena,
    target_ty: TypeId,
    dst_scalar: ScalarTy,
    dst_size: VecSize,
    arg_tys: &[TypeId],
) -> Result<TypeCtorPlan, TypeCheckError> {
    if arg_tys.is_empty() {
        return Err(TypeCheckError::type_mismatch(
            "vector constructor requires at least one argument",
        ));
    }
    let dst_n = dst_size.count();

    if arg_tys.len() == 1 {
        match value_shape(types.get(arg_tys[0])) {
            ValueShape::Scalar(src_s) => {
                let dst_scalar_ty = types.scalar(dst_scalar);
                let cast = plan_explicit_scalar_cast(types, src_s, dst_scalar);
                return Ok(TypeCtorPlan::VectorSplat {
                    scalar_piece: CtorPiece::Arg {
                        arg_index: 0,
                        matrix_col: None,
                        scalar_comp: None,
                        prefix_swizzle: None,
                        cast,
                        result_ty: dst_scalar_ty,
                    },
                    splat: dst_size,
                    result_ty: target_ty,
                });
            }
            ValueShape::Vector {
                scalar: src_s,
                size: src_size,
            } => {
                let src_n = src_size.count();
                if src_n < dst_n {
                    return Err(TypeCheckError::type_mismatch(
                        "vector constructor does not have enough components",
                    ));
                }
                let prefix_swizzle = if src_n > dst_n {
                    Some((dst_n as u8, types.vec(src_s, dst_size)))
                } else {
                    None
                };
                let cast = plan_explicit_vector_cast(types, src_s, dst_scalar, dst_size);
                return Ok(TypeCtorPlan::VectorCast {
                    piece: CtorPiece::Arg {
                        arg_index: 0,
                        matrix_col: None,
                        scalar_comp: None,
                        prefix_swizzle,
                        cast,
                        result_ty: target_ty,
                    },
                    result_ty: target_ty,
                });
            }
            ValueShape::Matrix { .. } | ValueShape::Other => {}
        }
    }

    let mut pieces = Vec::new();
    let mut collected = 0u32;
    let dst_scalar_ty = types.scalar(dst_scalar);

    for (arg_idx, &arg_ty) in arg_tys.iter().enumerate() {
        if collected >= dst_n {
            return Err(TypeCheckError::type_mismatch(
                "too many arguments in vector constructor",
            ));
        }
        let remaining = dst_n - collected;
        match value_shape(types.get(arg_ty)) {
            ValueShape::Scalar(src_s) => {
                let cast = plan_explicit_scalar_cast(types, src_s, dst_scalar);
                pieces.push(CtorPiece::Arg {
                    arg_index: arg_idx,
                    matrix_col: None,
                    scalar_comp: None,
                    prefix_swizzle: None,
                    cast,
                    result_ty: dst_scalar_ty,
                });
                collected += 1;
            }
            ValueShape::Vector {
                scalar: src_s,
                size: src_size,
            } => {
                let src_n = src_size.count();
                let take = src_n.min(remaining);
                if src_n > remaining && arg_idx + 1 != arg_tys.len() {
                    return Err(TypeCheckError::type_mismatch(
                        "too many arguments in vector constructor",
                    ));
                }
                let piece = if take == 1 {
                    let s_ty = types.scalar(src_s);
                    let cast = plan_explicit_scalar_cast(types, src_s, dst_scalar);
                    CtorPiece::Arg {
                        arg_index: arg_idx,
                        matrix_col: None,
                        scalar_comp: Some((0, s_ty)),
                        prefix_swizzle: None,
                        cast,
                        result_ty: dst_scalar_ty,
                    }
                } else if take < src_n {
                    let vs = vec_size_for_swizzle_len(take as u8);
                    let sub_ty = types.vec(src_s, vs);
                    let res_ty = types.vec(dst_scalar, vs);
                    let cast = plan_explicit_vector_cast(types, src_s, dst_scalar, vs);
                    CtorPiece::Arg {
                        arg_index: arg_idx,
                        matrix_col: None,
                        scalar_comp: None,
                        prefix_swizzle: Some((take as u8, sub_ty)),
                        cast,
                        result_ty: res_ty,
                    }
                } else {
                    let res_ty = types.vec(dst_scalar, src_size);
                    let cast = plan_explicit_vector_cast(types, src_s, dst_scalar, src_size);
                    CtorPiece::Arg {
                        arg_index: arg_idx,
                        matrix_col: None,
                        scalar_comp: None,
                        prefix_swizzle: None,
                        cast,
                        result_ty: res_ty,
                    }
                };
                pieces.push(piece);
                collected += take;
            }
            ValueShape::Matrix {
                scalar: src_s,
                cols,
                rows,
            } => {
                let col_ty = types.vec(src_s, rows);
                for c in 0..cols.count() {
                    if collected >= dst_n {
                        break;
                    }
                    let rem = dst_n - collected;
                    let take = rows.count().min(rem);
                    let piece = if take == 1 {
                        let s_ty = types.scalar(src_s);
                        let cast = plan_explicit_scalar_cast(types, src_s, dst_scalar);
                        CtorPiece::Arg {
                            arg_index: arg_idx,
                            matrix_col: Some((c, col_ty)),
                            scalar_comp: Some((0, s_ty)),
                            prefix_swizzle: None,
                            cast,
                            result_ty: dst_scalar_ty,
                        }
                    } else if take < rows.count() {
                        let vs = vec_size_for_swizzle_len(take as u8);
                        let sub_ty = types.vec(src_s, vs);
                        let res_ty = types.vec(dst_scalar, vs);
                        let cast = plan_explicit_vector_cast(types, src_s, dst_scalar, vs);
                        CtorPiece::Arg {
                            arg_index: arg_idx,
                            matrix_col: Some((c, col_ty)),
                            scalar_comp: None,
                            prefix_swizzle: Some((take as u8, sub_ty)),
                            cast,
                            result_ty: res_ty,
                        }
                    } else {
                        let res_ty = types.vec(dst_scalar, rows);
                        let cast = plan_explicit_vector_cast(types, src_s, dst_scalar, rows);
                        CtorPiece::Arg {
                            arg_index: arg_idx,
                            matrix_col: Some((c, col_ty)),
                            scalar_comp: None,
                            prefix_swizzle: None,
                            cast,
                            result_ty: res_ty,
                        }
                    };
                    pieces.push(piece);
                    collected += take;
                }
            }
            ValueShape::Other => {
                return Err(TypeCheckError::type_mismatch_arg(
                    arg_idx,
                    "invalid argument type in vector constructor",
                ));
            }
        }
    }

    if collected < dst_n {
        return Err(TypeCheckError::type_mismatch(format!(
            "vector constructor needs {dst_n} components, got {collected}"
        )));
    }

    Ok(TypeCtorPlan::VectorCompose {
        pieces,
        result_ty: target_ty,
    })
}

fn plan_matrix_ctor(
    types: &mut TypeArena,
    target_ty: TypeId,
    dst_scalar: ScalarTy,
    cols: VecSize,
    rows: VecSize,
    arg_tys: &[TypeId],
) -> Result<TypeCtorPlan, TypeCheckError> {
    if arg_tys.is_empty() {
        return Err(TypeCheckError::type_mismatch(
            "matrix constructor requires at least one argument",
        ));
    }

    let c_cnt = cols.count();
    let r_cnt = rows.count();
    let col_ty = types.vec(dst_scalar, rows);
    let pad_scalar = match dst_scalar {
        ScalarTy::F64 => ScalarTy::F64,
        ScalarTy::F32 | ScalarTy::I32 | ScalarTy::U32 | ScalarTy::Bool => ScalarTy::F32,
    };
    let pad_ty = types.scalar(pad_scalar);
    let dst_scalar_ty = types.scalar(dst_scalar);

    if arg_tys.len() == 1 {
        match value_shape(types.get(arg_tys[0])) {
            ValueShape::Scalar(src_s) => {
                let cast = plan_explicit_scalar_cast(types, src_s, dst_scalar);
                return Ok(TypeCtorPlan::MatrixDiagonal {
                    diag_piece: CtorPiece::Arg {
                        arg_index: 0,
                        matrix_col: None,
                        scalar_comp: None,
                        prefix_swizzle: None,
                        cast,
                        result_ty: dst_scalar_ty,
                    },
                    cols,
                    rows,
                    col_ty,
                    pad_scalar,
                    pad_ty,
                    result_ty: target_ty,
                });
            }
            ValueShape::Matrix {
                scalar: src_s,
                cols: src_c,
                rows: src_r,
            } => {
                let src_col_ty = types.vec(src_s, src_r);
                let mut columns = Vec::with_capacity(c_cnt as usize);
                for c in 0..c_cnt {
                    if c < src_c.count() {
                        let sr = src_r.count();
                        if sr == r_cnt {
                            let cast = plan_explicit_vector_cast(types, src_s, dst_scalar, rows);
                            columns.push(MatrixColPlan::Single(CtorPiece::Arg {
                                arg_index: 0,
                                matrix_col: Some((c, src_col_ty)),
                                scalar_comp: None,
                                prefix_swizzle: None,
                                cast,
                                result_ty: col_ty,
                            }));
                        } else if sr > r_cnt {
                            let sub_ty = types.vec(src_s, rows);
                            let cast = plan_explicit_vector_cast(types, src_s, dst_scalar, rows);
                            columns.push(MatrixColPlan::Single(CtorPiece::Arg {
                                arg_index: 0,
                                matrix_col: Some((c, src_col_ty)),
                                scalar_comp: None,
                                prefix_swizzle: Some((r_cnt as u8, sub_ty)),
                                cast,
                                result_ty: col_ty,
                            }));
                        } else {
                            let casted_ty = types.vec(dst_scalar, src_r);
                            let cast = plan_explicit_vector_cast(types, src_s, dst_scalar, src_r);
                            let mut parts = vec![CtorPiece::Arg {
                                arg_index: 0,
                                matrix_col: Some((c, src_col_ty)),
                                scalar_comp: None,
                                prefix_swizzle: None,
                                cast,
                                result_ty: casted_ty,
                            }];
                            for r in sr..r_cnt {
                                parts.push(CtorPiece::FloatPad {
                                    scalar: pad_scalar,
                                    value: if r == c {
                                        MatrixPad::One
                                    } else {
                                        MatrixPad::Zero
                                    },
                                    ty: pad_ty,
                                });
                            }
                            columns.push(MatrixColPlan::Compose(parts));
                        }
                    } else {
                        let mut elems = Vec::with_capacity(r_cnt as usize);
                        for r in 0..r_cnt {
                            elems.push(CtorPiece::FloatPad {
                                scalar: pad_scalar,
                                value: if r == c {
                                    MatrixPad::One
                                } else {
                                    MatrixPad::Zero
                                },
                                ty: pad_ty,
                            });
                        }
                        columns.push(MatrixColPlan::Compose(elems));
                    }
                }
                return Ok(TypeCtorPlan::MatrixCompose {
                    col_ty,
                    columns,
                    result_ty: target_ty,
                });
            }
            ValueShape::Vector { .. } | ValueShape::Other => {}
        }
    }

    // Fast path: C vector arguments of exact column length R.
    if arg_tys.len() == c_cnt as usize
        && arg_tys.iter().all(|&ty| {
            matches!(
                value_shape(types.get(ty)),
                ValueShape::Vector { size, .. } if size == rows
            )
        })
    {
        let mut columns = Vec::with_capacity(c_cnt as usize);
        for (arg_idx, &arg_ty) in arg_tys.iter().enumerate() {
            let src_s = match value_shape(types.get(arg_ty)) {
                ValueShape::Vector { scalar, .. } => scalar,
                ValueShape::Scalar(_) | ValueShape::Matrix { .. } | ValueShape::Other => {
                    unreachable!("fast-path matrix ctor checked all args are vectors")
                }
            };
            let cast = plan_explicit_vector_cast(types, src_s, dst_scalar, rows);
            columns.push(MatrixColPlan::Single(CtorPiece::Arg {
                arg_index: arg_idx,
                matrix_col: None,
                scalar_comp: None,
                prefix_swizzle: None,
                cast,
                result_ty: col_ty,
            }));
        }
        return Ok(TypeCtorPlan::MatrixCompose {
            col_ty,
            columns,
            result_ty: target_ty,
        });
    }

    // General column-by-column construction from scalar/vector arguments (including mat2(vec4)).
    let needed = c_cnt * r_cnt;
    let mut flat_pieces: Vec<CtorPiece> = Vec::with_capacity(needed as usize);
    for (arg_idx, &arg_ty) in arg_tys.iter().enumerate() {
        if flat_pieces.len() as u32 >= needed {
            return Err(TypeCheckError::type_mismatch(
                "too many arguments in matrix constructor",
            ));
        }
        match value_shape(types.get(arg_ty)) {
            ValueShape::Scalar(src_s) => {
                let cast = plan_explicit_scalar_cast(types, src_s, dst_scalar);
                flat_pieces.push(CtorPiece::Arg {
                    arg_index: arg_idx,
                    matrix_col: None,
                    scalar_comp: None,
                    prefix_swizzle: None,
                    cast,
                    result_ty: dst_scalar_ty,
                });
            }
            ValueShape::Vector {
                scalar: src_s,
                size: src_size,
            } => {
                let rem = needed - flat_pieces.len() as u32;
                let src_n = src_size.count();
                if src_n > rem && arg_idx + 1 != arg_tys.len() {
                    return Err(TypeCheckError::type_mismatch(
                        "too many arguments in matrix constructor",
                    ));
                }
                let take = src_n.min(rem);
                let s_ty = types.scalar(src_s);
                let cast = plan_explicit_scalar_cast(types, src_s, dst_scalar);
                for comp in 0..take {
                    flat_pieces.push(CtorPiece::Arg {
                        arg_index: arg_idx,
                        matrix_col: None,
                        scalar_comp: Some((comp as u8, s_ty)),
                        prefix_swizzle: None,
                        cast,
                        result_ty: dst_scalar_ty,
                    });
                }
            }
            ValueShape::Matrix { .. } => {
                return Err(TypeCheckError::type_mismatch_arg(
                    arg_idx,
                    "matrix cannot be combined with other arguments in matrix constructor",
                ));
            }
            ValueShape::Other => {
                return Err(TypeCheckError::type_mismatch_arg(
                    arg_idx,
                    "invalid argument type in matrix constructor",
                ));
            }
        }
    }

    if (flat_pieces.len() as u32) < needed {
        return Err(TypeCheckError::type_mismatch(format!(
            "matrix constructor needs {needed} components, got {}",
            flat_pieces.len()
        )));
    }

    let mut columns = Vec::with_capacity(c_cnt as usize);
    for c in 0..c_cnt as usize {
        let start = c * (r_cnt as usize);
        let end = start + (r_cnt as usize);
        columns.push(MatrixColPlan::Compose(flat_pieces[start..end].to_vec()));
    }
    Ok(TypeCtorPlan::MatrixCompose {
        col_ty,
        columns,
        result_ty: target_ty,
    })
}

fn layouts_may_differ(a: TypeId, b: TypeId, types: &TypeArena, depth: usize) -> bool {
    if a == b || depth >= 64 {
        return false;
    }
    match (types.get(a), types.get(b)) {
        (
            Type::Array {
                elem: ea,
                stride: sa,
                ..
            },
            Type::Array {
                elem: eb,
                stride: sb,
                ..
            },
        ) => {
            if sa != sb {
                let nat_a = natural_elem_stride(*ea, types, depth + 1);
                let nat_b = natural_elem_stride(*eb, types, depth + 1);
                if sa.or(nat_a) != sb.or(nat_b) {
                    return true;
                }
            }
            layouts_may_differ(*ea, *eb, types, depth + 1)
        }
        (Type::Struct(sa), Type::Struct(sb)) => {
            let a_non_std430 = matches!(
                sa.layout,
                Some(LayoutRule::Std140 | LayoutRule::Shared | LayoutRule::Packed)
            );
            let b_non_std430 = matches!(
                sb.layout,
                Some(LayoutRule::Std140 | LayoutRule::Shared | LayoutRule::Packed)
            );
            if a_non_std430 != b_non_std430 {
                return true;
            }
            sa.fields.iter().zip(sb.fields.iter()).any(|(fa, fb)| {
                fa.row_major != fb.row_major || layouts_may_differ(fa.ty, fb.ty, types, depth + 1)
            })
        }
        _ => false,
    }
}

fn natural_elem_stride(ty: TypeId, types: &TypeArena, depth: usize) -> Option<u32> {
    if depth >= 64 {
        return None;
    }
    match types.get(ty) {
        Type::Scalar(s) | Type::Atomic(s) => Some(s.byte_size()),
        Type::Vector { scalar, size } => {
            let n = scalar.byte_size();
            let align = match size {
                VecSize::Two => 2 * n,
                VecSize::Three | VecSize::Four => 4 * n,
            };
            let raw = n * size.count();
            Some((raw + align - 1) & !(align - 1))
        }
        Type::Struct(def) if def.size > 0 && def.align > 0 => {
            Some((def.size + def.align - 1) & !(def.align - 1))
        }
        _ => None,
    }
}
