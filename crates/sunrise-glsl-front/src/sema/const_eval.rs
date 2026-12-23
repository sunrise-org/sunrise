use crate::arena::Arena;
use crate::ast::{BinaryOp, UnaryOp};
use crate::diag::{DiagCode, DiagnosticBag};
use crate::hir::{
    CallTarget, Coercion, ComputeLayout, HirExpr, HirExprId, HirExprKind, TypedStage,
};
use crate::limits::Limits;
use crate::span::{SourceMap, Span};
use crate::stage::StageKind;
use crate::sym::{BuiltinFn, BuiltinVar, ConstValue, Symbol, SymbolArena, SymbolId, SymbolKind};
use crate::types::{ArraySize, ScalarTy, Type, TypeArena, TypeId, VecSize};

pub(crate) struct ConstEvalCtx<'a> {
    pub types: &'a TypeArena,
    pub symbols: &'a SymbolArena,
    pub exprs: &'a Arena<HirExpr>,
    pub limits: &'a Limits,
    pub allow_non_finite_fallback: bool,
    pub source_map: Option<&'a SourceMap>,
    pub stage: StageKind,
    pub compute_layout: Option<ComputeLayout>,
}

// WARN(spec-reading): unsigned source arithmetic wraps modulo 2^32 even in required u32 expressions, GLSL 4.60 §4.1.3 & §5.9
pub(crate) fn eval_hir_const(
    expr: HirExprId,
    ctx: &ConstEvalCtx<'_>,
    diags: &mut DiagnosticBag,
) -> Option<ConstValue> {
    eval_hir_const_mode(expr, ctx, diags, false)
}

fn eval_hir_const_mode(
    expr: HirExprId,
    ctx: &ConstEvalCtx<'_>,
    diags: &mut DiagnosticBag,
    checked_int: bool,
) -> Option<ConstValue> {
    let mut eval = Evaluator {
        ctx,
        steps: 0,
        checked_int,
    };
    match eval.eval_expr(expr, 0) {
        Ok(val) => Some(val),
        Err(EvalError::NotConst) => None,
        // WARN(spec-reading): non-finite float and integer div-by-zero constant expressions error unless non-finite fallback defers them to runtime, GLSL 4.60 §4.3.3 & §5.9
        Err(EvalError::NonFinite(span)) => {
            if !ctx.allow_non_finite_fallback {
                diags.error(
                    DiagCode::NonFiniteConstExpr,
                    Some(ctx.stage),
                    ctx.source_map,
                    Some(span),
                    "constant expression evaluates to a non-finite floating-point value",
                );
            }
            None
        }
        Err(EvalError::DivByZero(span)) => {
            if !ctx.allow_non_finite_fallback {
                diags.error(
                    DiagCode::DivisionByZero,
                    Some(ctx.stage),
                    ctx.source_map,
                    Some(span),
                    "integer division or remainder by zero in constant expression",
                );
            }
            None
        }
        Err(EvalError::IntOverflow(span)) => {
            diags.error(
                DiagCode::IntLiteralOverflow,
                Some(ctx.stage),
                ctx.source_map,
                Some(span),
                "integer overflow in constant expression",
            );
            None
        }
        Err(EvalError::LimitExceeded(span)) => {
            diags.error(
                DiagCode::ConstEvalLimitExceeded,
                Some(ctx.stage),
                ctx.source_map,
                Some(span),
                "constant expression evaluation exceeded step or depth limit",
            );
            None
        }
        Err(EvalError::InternalError(span, msg)) => {
            diags.error(
                DiagCode::InternalError,
                Some(ctx.stage),
                ctx.source_map,
                Some(span),
                msg,
            );
            None
        }
    }
}

pub(crate) fn eval_hir_const_u32(
    expr: HirExprId,
    ctx: &ConstEvalCtx<'_>,
    diags: &mut DiagnosticBag,
) -> Option<u32> {
    eval_hir_const_mode(expr, ctx, diags, true)?.as_u32()
}

/// Best-effort side-effect-free HIR constant evaluation using caller limits (emits no diagnostics).
pub(crate) fn try_eval_hir_const_with_limits(
    stage: &TypedStage,
    expr: HirExprId,
    limits: &Limits,
) -> Option<ConstValue> {
    let ctx = ConstEvalCtx {
        types: &stage.types,
        symbols: &stage.symbols,
        exprs: &stage.exprs,
        limits,
        allow_non_finite_fallback: true,
        source_map: Some(&stage.source_map),
        stage: stage.stage,
        compute_layout: stage.compute_layout,
    };
    let mut eval = Evaluator {
        ctx: &ctx,
        steps: 0,
        checked_int: false,
    };
    // WARN(spec-reading): speculative post-sema folding returns None on div-by-zero, non-finite float, or limit exceeded so callers emit runtime IR, GLSL 4.60 §4.3.3
    eval.eval_expr(expr, 0).ok()
}

pub(crate) fn try_eval_hir_const_i32_with_limits(
    stage: &TypedStage,
    expr: HirExprId,
    limits: &Limits,
) -> Option<i32> {
    const_value_to_i32(&try_eval_hir_const_with_limits(stage, expr, limits)?)
}

pub(crate) fn flatten_const_scalars(val: &ConstValue, out: &mut Vec<ConstValue>) {
    let mut stack = vec![val];
    while let Some(cur) = stack.pop() {
        match cur {
            ConstValue::Composite { elements, .. } => {
                for elem in elements.iter().rev() {
                    stack.push(elem);
                }
            }
            scalar => out.push(scalar.clone()),
        }
    }
}

fn const_value_to_i32(val: &ConstValue) -> Option<i32> {
    match *val {
        ConstValue::I32(v) => Some(v),
        ConstValue::U32(v) => i32::try_from(v).ok(),
        _ => None,
    }
}

enum EvalError {
    NotConst,
    NonFinite(Span),
    DivByZero(Span),
    IntOverflow(Span),
    LimitExceeded(Span),
    InternalError(Span, &'static str),
}

struct Evaluator<'c, 'a> {
    ctx: &'c ConstEvalCtx<'a>,
    steps: usize,
    checked_int: bool,
}

impl<'c, 'a> Evaluator<'c, 'a> {
    fn step(&mut self, span: Span) -> Result<(), EvalError> {
        self.steps = self.steps.saturating_add(1);
        if self.steps > self.ctx.limits.max_eval_steps {
            return Err(EvalError::LimitExceeded(span));
        }
        Ok(())
    }

    fn eval_args(
        &mut self,
        args: &[HirExprId],
        depth: usize,
    ) -> Result<Vec<ConstValue>, EvalError> {
        let mut vals = Vec::with_capacity(args.len());
        for &arg in args {
            vals.push(self.eval_expr(arg, depth + 1)?);
        }
        Ok(vals)
    }

    fn eval_expr(&mut self, id: HirExprId, depth: usize) -> Result<ConstValue, EvalError> {
        let Some(expr) = get_expr(self.ctx.exprs, id) else {
            return Err(EvalError::NotConst);
        };
        let span = expr.span;
        let ty = expr.ty;
        if depth > self.ctx.limits.max_parse_depth {
            return Err(EvalError::LimitExceeded(span));
        }
        self.step(span)?;

        match &expr.kind {
            // WARN(spec-reading): signed integer literals retain their 32-bit pattern as operands, GLSL 4.60 §4.1.3
            HirExprKind::Const(val) => {
                validate_const_finite(val, span)?;
                Ok(val.clone())
            }
            HirExprKind::ZeroValue => self.zero_value(ty, span, 0),
            HirExprKind::Symbol(sym_id) => self.eval_symbol(*sym_id, span),
            // WARN(spec-reading): implicit coercions are evaluated onto the constant value rather than stripped, GLSL 4.60 §4.1.10
            HirExprKind::Coerce { expr: inner, kind } => {
                let val = self.eval_expr(*inner, depth + 1)?;
                self.eval_coerce(val, *kind, ty, span)
            }
            HirExprKind::Unary { op, operand } => {
                if matches!(
                    op,
                    UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec
                ) {
                    return Err(EvalError::NotConst);
                }
                if self.checked_int
                    && *op == UnaryOp::Neg
                    && let Some(inner) = get_expr(self.ctx.exprs, *operand)
                    && matches!(inner.kind, HirExprKind::Const(ConstValue::I32(i32::MIN)))
                {
                    self.step(inner.span)?;
                    return Ok(ConstValue::I32(i32::MIN));
                }
                let val = self.eval_expr(*operand, depth + 1)?;
                eval_unary(*op, val, span, self.checked_int)
            }
            HirExprKind::Binary { op, lhs, rhs } => {
                self.eval_binary(*op, *lhs, *rhs, ty, span, depth)
            }
            HirExprKind::Assign { .. } => Err(EvalError::NotConst),
            HirExprKind::Ternary {
                cond,
                then_expr,
                else_expr,
            } => {
                let cond_val = self.eval_expr(*cond, depth + 1)?;
                match cond_val {
                    ConstValue::Bool(true) => self.eval_expr(*then_expr, depth + 1),
                    ConstValue::Bool(false) => self.eval_expr(*else_expr, depth + 1),
                    _ => Err(EvalError::NotConst),
                }
            }
            HirExprKind::Call { target, args } => match target {
                CallTarget::User(_) => Err(EvalError::NotConst),
                CallTarget::TypeCtor(target_ty) => {
                    let vals = self.eval_args(args, depth)?;
                    self.eval_compose_or_ctor(*target_ty, vals, span)
                }
                CallTarget::Builtin(bfn) => self.eval_builtin(*bfn, args, ty, span, depth),
            },
            HirExprKind::Index { base, index } => {
                let base_val = self.eval_expr(*base, depth + 1)?;
                let idx_val = self.eval_expr(*index, depth + 1)?;
                let idx = match idx_val {
                    ConstValue::I32(i) => usize::try_from(i).map_err(|_| EvalError::NotConst)?,
                    ConstValue::U32(u) => usize::try_from(u).map_err(|_| EvalError::NotConst)?,
                    _ => return Err(EvalError::NotConst),
                };
                match base_val {
                    ConstValue::Composite {
                        ty: comp_ty,
                        elements,
                    } => {
                        if let Some((scalar, cols, rows)) =
                            get_ty(self.ctx.types, comp_ty).and_then(Type::matrix_dims)
                        {
                            let c = cols.count() as usize;
                            let r = rows.count() as usize;
                            if idx >= c {
                                return Err(EvalError::NotConst);
                            }
                            if elements.len() == c {
                                return elements.get(idx).cloned().ok_or(EvalError::NotConst);
                            }
                            if elements.len() == c * r {
                                let col_ty = find_vec_type(self.ctx.types, scalar, rows)
                                    .ok_or(EvalError::NotConst)?;
                                let start = idx * r;
                                let col_elems = elements
                                    .get(start..start + r)
                                    .ok_or(EvalError::NotConst)?
                                    .to_vec();
                                return Ok(ConstValue::Composite {
                                    ty: col_ty,
                                    elements: col_elems,
                                });
                            }
                            return Err(EvalError::NotConst);
                        }
                        elements.get(idx).cloned().ok_or(EvalError::NotConst)
                    }
                    _ => Err(EvalError::NotConst),
                }
            }
            HirExprKind::Field { base, field_index } => {
                let base_val = self.eval_expr(*base, depth + 1)?;
                match base_val {
                    ConstValue::Composite { elements, .. } => elements
                        .get(*field_index as usize)
                        .cloned()
                        .ok_or(EvalError::NotConst),
                    _ => Err(EvalError::NotConst),
                }
            }
            HirExprKind::Swizzle { base, indices, len } => {
                let len = *len as usize;
                if len == 0 || len > 4 {
                    return Err(EvalError::NotConst);
                }
                let base_val = self.eval_expr(*base, depth + 1)?;
                match base_val {
                    ConstValue::Composite { elements, .. } => {
                        if len == 1 {
                            elements
                                .get(indices[0] as usize)
                                .cloned()
                                .ok_or(EvalError::NotConst)
                        } else {
                            let mut out = Vec::with_capacity(len);
                            for &idx in indices.iter().take(len) {
                                let elem = elements
                                    .get(idx as usize)
                                    .cloned()
                                    .ok_or(EvalError::NotConst)?;
                                out.push(elem);
                            }
                            Ok(ConstValue::Composite { ty, elements: out })
                        }
                    }
                    scalar => {
                        for &idx in indices.iter().take(len) {
                            if idx != 0 {
                                return Err(EvalError::NotConst);
                            }
                        }
                        if len == 1 {
                            Ok(scalar)
                        } else {
                            Ok(ConstValue::Composite {
                                ty,
                                elements: vec![scalar; len],
                            })
                        }
                    }
                }
            }
            // GLSL 4.60 §4.3.3: `.length()` of a sized array/vector/matrix is constant even on non-const objects.
            HirExprKind::RuntimeArrayLength { array } => {
                let arr_expr = get_expr(self.ctx.exprs, *array).ok_or(EvalError::NotConst)?;
                match get_ty(self.ctx.types, arr_expr.ty).ok_or(EvalError::NotConst)? {
                    Type::Array {
                        size: ArraySize::Constant(n),
                        ..
                    } => i32::try_from(*n)
                        .map(ConstValue::I32)
                        .map_err(|_| EvalError::NotConst),
                    Type::Vector { size, .. } => Ok(ConstValue::I32(size.count() as i32)),
                    Type::Matrix { cols, .. } => Ok(ConstValue::I32(cols.count() as i32)),
                    _ => Err(EvalError::NotConst),
                }
            }
            HirExprKind::Compose {
                ty: comp_ty,
                components,
            } => {
                let vals = self.eval_args(components, depth)?;
                self.eval_compose_or_ctor(*comp_ty, vals, span)
            }
            HirExprKind::Sequence(seq) => {
                let mut last = None;
                for item in seq {
                    last = Some(self.eval_expr(*item, depth + 1)?);
                }
                last.ok_or(EvalError::NotConst)
            }
            HirExprKind::SampleImage { .. }
            | HirExprKind::LoadImage { .. }
            | HirExprKind::ImageQuery { .. }
            | HirExprKind::ImageAtomic { .. } => Err(EvalError::NotConst),
        }
    }

    fn zero_value(
        &mut self,
        ty: TypeId,
        span: Span,
        type_depth: usize,
    ) -> Result<ConstValue, EvalError> {
        if type_depth > self.ctx.limits.max_type_depth {
            return Err(EvalError::LimitExceeded(span));
        }
        self.step(span)?;
        match get_ty(self.ctx.types, ty).ok_or(EvalError::NotConst)? {
            Type::Scalar(s) => Ok(zero_scalar(*s)),
            Type::Vector { scalar, size } => Ok(ConstValue::Composite {
                ty,
                elements: vec![zero_scalar(*scalar); size.count() as usize],
            }),
            Type::Matrix { scalar, cols, rows } => {
                let col_ty =
                    find_vec_type(self.ctx.types, *scalar, *rows).ok_or(EvalError::NotConst)?;
                let col = ConstValue::Composite {
                    ty: col_ty,
                    elements: vec![zero_scalar(*scalar); rows.count() as usize],
                };
                Ok(ConstValue::Composite {
                    ty,
                    elements: vec![col; cols.count() as usize],
                })
            }
            Type::Array {
                elem,
                size: ArraySize::Constant(n),
                ..
            } => {
                let count = *n as usize;
                if count > self.ctx.limits.max_eval_steps.saturating_sub(self.steps) {
                    return Err(EvalError::LimitExceeded(span));
                }
                let mut elements = Vec::with_capacity(count);
                for _ in 0..count {
                    elements.push(self.zero_value(*elem, span, type_depth + 1)?);
                }
                Ok(ConstValue::Composite { ty, elements })
            }
            Type::Struct(def) => {
                let mut elements = Vec::with_capacity(def.fields.len());
                for field in &def.fields {
                    elements.push(self.zero_value(field.ty, span, type_depth + 1)?);
                }
                Ok(ConstValue::Composite { ty, elements })
            }
            _ => Err(EvalError::NotConst),
        }
    }

    fn eval_symbol(&self, sym_id: SymbolId, span: Span) -> Result<ConstValue, EvalError> {
        let sym = get_sym(self.ctx.symbols, sym_id).ok_or(EvalError::NotConst)?;
        match &sym.kind {
            SymbolKind::Const(val) => {
                validate_const_finite(val, span)?;
                Ok(val.clone())
            }
            SymbolKind::Builtin(bvar) => {
                if let Some(val) = &sym.const_init {
                    validate_const_finite(val, span)?;
                    return Ok(val.clone());
                }
                match bvar {
                    // WARN(spec-reading): gl_WorkGroupSize folds to uvec3(local_size) only after layout(local_size_*) in is declared and is non-const before it, GLSL 4.60 §7.1
                    BuiltinVar::WorkGroupSize => {
                        let layout = self.ctx.compute_layout.ok_or(EvalError::NotConst)?;
                        Ok(ConstValue::Composite {
                            ty: sym.ty,
                            elements: vec![
                                ConstValue::U32(layout.local_size[0]),
                                ConstValue::U32(layout.local_size[1]),
                                ConstValue::U32(layout.local_size[2]),
                            ],
                        })
                    }
                    BuiltinVar::Limit(_) => Err(EvalError::InternalError(
                        span,
                        "built-in limit constant symbol missing const_init from sema::builtins",
                    )),
                    _ => Err(EvalError::NotConst),
                }
            }
            _ => Err(EvalError::NotConst),
        }
    }

    fn eval_coerce(
        &self,
        val: ConstValue,
        kind: Coercion,
        dst_ty: TypeId,
        span: Span,
    ) -> Result<ConstValue, EvalError> {
        match kind {
            Coercion::ScalarSplat(size) => {
                if matches!(val, ConstValue::Composite { .. }) {
                    return Err(EvalError::NotConst);
                }
                Ok(ConstValue::Composite {
                    ty: dst_ty,
                    elements: vec![val; size.count() as usize],
                })
            }
            Coercion::WidenToVec4 => {
                let mut elems = match val {
                    ConstValue::Composite { elements, .. } => elements,
                    scalar => vec![scalar],
                };
                if elems.is_empty() || elems.len() > 4 {
                    return Err(EvalError::NotConst);
                }
                let scalar_ty = scalar_ty_of_value(&elems[0]).ok_or(EvalError::NotConst)?;
                while elems.len() < 3 {
                    elems.push(zero_scalar(scalar_ty));
                }
                if elems.len() == 3 {
                    elems.push(one_scalar(scalar_ty));
                }
                Ok(ConstValue::Composite {
                    ty: dst_ty,
                    elements: elems,
                })
            }
            _ => coerce_value(self.ctx.types, val, kind, dst_ty, span),
        }
    }

    fn eval_binary(
        &mut self,
        op: BinaryOp,
        lhs_id: HirExprId,
        rhs_id: HirExprId,
        dst_ty: TypeId,
        span: Span,
        depth: usize,
    ) -> Result<ConstValue, EvalError> {
        match op {
            BinaryOp::LogAnd => {
                let lhs = self.eval_expr(lhs_id, depth + 1)?;
                return match lhs {
                    ConstValue::Bool(false) => Ok(ConstValue::Bool(false)),
                    ConstValue::Bool(true) => match self.eval_expr(rhs_id, depth + 1)? {
                        ConstValue::Bool(b) => Ok(ConstValue::Bool(b)),
                        _ => Err(EvalError::NotConst),
                    },
                    _ => Err(EvalError::NotConst),
                };
            }
            BinaryOp::LogOr => {
                let lhs = self.eval_expr(lhs_id, depth + 1)?;
                return match lhs {
                    ConstValue::Bool(true) => Ok(ConstValue::Bool(true)),
                    ConstValue::Bool(false) => match self.eval_expr(rhs_id, depth + 1)? {
                        ConstValue::Bool(b) => Ok(ConstValue::Bool(b)),
                        _ => Err(EvalError::NotConst),
                    },
                    _ => Err(EvalError::NotConst),
                };
            }
            BinaryOp::LogXor => {
                let lhs = self.eval_expr(lhs_id, depth + 1)?;
                let rhs = self.eval_expr(rhs_id, depth + 1)?;
                return match (lhs, rhs) {
                    (ConstValue::Bool(a), ConstValue::Bool(b)) => Ok(ConstValue::Bool(a ^ b)),
                    _ => Err(EvalError::NotConst),
                };
            }
            _ => {}
        }

        let lhs = self.eval_expr(lhs_id, depth + 1)?;
        let rhs = self.eval_expr(rhs_id, depth + 1)?;

        match op {
            BinaryOp::Eq => Ok(ConstValue::Bool(const_eq(&lhs, &rhs))),
            BinaryOp::Ne => Ok(ConstValue::Bool(!const_eq(&lhs, &rhs))),
            BinaryOp::Lt | BinaryOp::Gt | BinaryOp::Le | BinaryOp::Ge => {
                compare_scalars(op, &lhs, &rhs).map(ConstValue::Bool)
            }
            BinaryOp::Shl | BinaryOp::Shr => {
                eval_shift(op, lhs, rhs, dst_ty, span, self.checked_int)
            }
            BinaryOp::Mul => self.eval_mul(lhs, rhs, dst_ty, span),
            BinaryOp::Add
            | BinaryOp::Sub
            | BinaryOp::Div
            | BinaryOp::Mod
            | BinaryOp::BitAnd
            | BinaryOp::BitXor
            | BinaryOp::BitOr => self.eval_componentwise_binop(op, lhs, rhs, dst_ty, span),
            BinaryOp::LogAnd | BinaryOp::LogOr | BinaryOp::LogXor => Err(EvalError::NotConst),
        }
    }

    fn eval_mul(
        &self,
        lhs: ConstValue,
        rhs: ConstValue,
        dst_ty: TypeId,
        span: Span,
    ) -> Result<ConstValue, EvalError> {
        let lhs_mat = as_matrix_f64(self.ctx.types, &lhs);
        let rhs_mat = as_matrix_f64(self.ctx.types, &rhs);
        match (lhs_mat, rhs_mat) {
            (Some((ls, lc, lr, ldata)), Some((_, rc, rr, rdata))) => {
                if lc != rr {
                    return Err(EvalError::NotConst);
                }
                let mut out = vec![vec![0.0_f64; lr]; rc];
                for col in 0..rc {
                    for row in 0..lr {
                        let mut sum = 0.0_f64;
                        for k in 0..lc {
                            sum += ldata[k][row] * rdata[col][k];
                        }
                        out[col][row] = sum;
                    }
                }
                build_matrix_from_f64(self.ctx.types, dst_ty, ls, &out, span)
            }
            (Some((ls, lc, lr, ldata)), None) if matches!(rhs, ConstValue::Composite { .. }) => {
                let rvec = as_float_vec_f64(&rhs).ok_or(EvalError::NotConst)?;
                if rvec.len() != lc {
                    return Err(EvalError::NotConst);
                }
                let mut elems = Vec::with_capacity(lr);
                for row in 0..lr {
                    let mut sum = 0.0_f64;
                    for k in 0..lc {
                        sum += ldata[k][row] * rvec[k];
                    }
                    elems.push(float_from_f64(ls, sum, span)?);
                }
                Ok(ConstValue::Composite {
                    ty: dst_ty,
                    elements: elems,
                })
            }
            (None, Some((rs, rc, rr, rdata))) if matches!(lhs, ConstValue::Composite { .. }) => {
                let lvec = as_float_vec_f64(&lhs).ok_or(EvalError::NotConst)?;
                if lvec.len() != rr {
                    return Err(EvalError::NotConst);
                }
                let mut elems = Vec::with_capacity(rc);
                for col in 0..rc {
                    let mut sum = 0.0_f64;
                    for k in 0..rr {
                        sum += lvec[k] * rdata[col][k];
                    }
                    elems.push(float_from_f64(rs, sum, span)?);
                }
                Ok(ConstValue::Composite {
                    ty: dst_ty,
                    elements: elems,
                })
            }
            _ => self.eval_componentwise_binop(BinaryOp::Mul, lhs, rhs, dst_ty, span),
        }
    }

    fn eval_componentwise_binop(
        &self,
        op: BinaryOp,
        lhs: ConstValue,
        rhs: ConstValue,
        dst_ty: TypeId,
        span: Span,
    ) -> Result<ConstValue, EvalError> {
        if let Some((scalar, cols, rows)) =
            get_ty(self.ctx.types, dst_ty).and_then(Type::matrix_dims)
        {
            let c = cols.count() as usize;
            let r = rows.count() as usize;
            let l_opt = as_matrix_f64(self.ctx.types, &lhs);
            let r_opt = as_matrix_f64(self.ctx.types, &rhs);
            let mut out = vec![vec![0.0_f64; r]; c];
            match (l_opt, r_opt) {
                (Some((_, lc, lr, ldata)), Some((_, rc, rr, rdata)))
                    if lc == c && lr == r && rc == c && rr == r =>
                {
                    for col in 0..c {
                        for row in 0..r {
                            out[col][row] =
                                eval_float_binop_f64(op, ldata[col][row], rdata[col][row], span)?;
                        }
                    }
                }
                (Some((_, lc, lr, ldata)), None) if lc == c && lr == r => {
                    let s = scalar_to_f64(&rhs).ok_or(EvalError::NotConst)?;
                    for col in 0..c {
                        for row in 0..r {
                            out[col][row] = eval_float_binop_f64(op, ldata[col][row], s, span)?;
                        }
                    }
                }
                (None, Some((_, rc, rr, rdata))) if rc == c && rr == r => {
                    let s = scalar_to_f64(&lhs).ok_or(EvalError::NotConst)?;
                    for col in 0..c {
                        for row in 0..r {
                            out[col][row] = eval_float_binop_f64(op, s, rdata[col][row], span)?;
                        }
                    }
                }
                _ => return Err(EvalError::NotConst),
            }
            return build_matrix_from_f64(self.ctx.types, dst_ty, scalar, &out, span);
        }

        map_binary_val(lhs, rhs, dst_ty, |a, b| {
            eval_scalar_binop(op, a, b, span, self.checked_int)
        })
    }

    fn eval_compose_or_ctor(
        &self,
        target_ty: TypeId,
        args: Vec<ConstValue>,
        span: Span,
    ) -> Result<ConstValue, EvalError> {
        let checked_int = self.checked_int;
        match get_ty(self.ctx.types, target_ty).ok_or(EvalError::NotConst)? {
            Type::Scalar(dst_scalar) => {
                if args.len() != 1 {
                    return Err(EvalError::NotConst);
                }
                let first = extract_first_scalar(&args[0]).ok_or(EvalError::NotConst)?;
                convert_scalar(first, *dst_scalar, span, checked_int)
            }
            Type::Vector { scalar, size } => {
                let n = size.count() as usize;
                if args.len() == 1 && !matches!(args[0], ConstValue::Composite { .. }) {
                    let s = convert_scalar(&args[0], *scalar, span, checked_int)?;
                    return Ok(ConstValue::Composite {
                        ty: target_ty,
                        elements: vec![s; n],
                    });
                }
                let mut flat = Vec::new();
                for arg in &args {
                    flatten_const_scalars(arg, &mut flat);
                }
                if flat.len() < n {
                    return Err(EvalError::NotConst);
                }
                let mut elements = Vec::with_capacity(n);
                for item in flat.iter().take(n) {
                    elements.push(convert_scalar(item, *scalar, span, checked_int)?);
                }
                Ok(ConstValue::Composite {
                    ty: target_ty,
                    elements,
                })
            }
            Type::Matrix { scalar, cols, rows } => {
                let c = cols.count() as usize;
                let r = rows.count() as usize;
                let col_ty =
                    find_vec_type(self.ctx.types, *scalar, *rows).ok_or(EvalError::NotConst)?;

                if args.len() == c
                    && args.iter().all(|a| {
                        matches!(a, ConstValue::Composite { elements, .. }
                            if elements.len() == r
                                && elements.iter().all(|e| !matches!(e, ConstValue::Composite { .. })))
                    })
                {
                    let mut columns = Vec::with_capacity(c);
                    for arg in args {
                        let ConstValue::Composite { elements, .. } = arg else {
                            return Err(EvalError::NotConst);
                        };
                        let mut col_elems = Vec::with_capacity(r);
                        for e in elements {
                            col_elems.push(convert_scalar(&e, *scalar, span, checked_int)?);
                        }
                        columns.push(ConstValue::Composite {
                            ty: col_ty,
                            elements: col_elems,
                        });
                    }
                    return Ok(ConstValue::Composite {
                        ty: target_ty,
                        elements: columns,
                    });
                }

                if args.len() == 1 && !matches!(args[0], ConstValue::Composite { .. }) {
                    let diag = convert_scalar(&args[0], *scalar, span, checked_int)?;
                    let zero = zero_scalar(*scalar);
                    let mut columns = Vec::with_capacity(c);
                    for col in 0..c {
                        let mut col_elems = Vec::with_capacity(r);
                        for row in 0..r {
                            col_elems.push(if col == row {
                                diag.clone()
                            } else {
                                zero.clone()
                            });
                        }
                        columns.push(ConstValue::Composite {
                            ty: col_ty,
                            elements: col_elems,
                        });
                    }
                    return Ok(ConstValue::Composite {
                        ty: target_ty,
                        elements: columns,
                    });
                }

                if args.len() == 1
                    && let Some((_, sc, sr, sdata)) = as_matrix_f64(self.ctx.types, &args[0])
                {
                    let mut out = vec![vec![0.0_f64; r]; c];
                    for col in 0..c {
                        for row in 0..r {
                            out[col][row] = if col < sc && row < sr {
                                sdata[col][row]
                            } else if col == row {
                                1.0
                            } else {
                                0.0
                            };
                        }
                    }
                    return build_matrix_from_f64(self.ctx.types, target_ty, *scalar, &out, span);
                }

                let mut flat = Vec::new();
                for arg in &args {
                    flatten_const_scalars(arg, &mut flat);
                }
                if flat.len() < c * r {
                    return Err(EvalError::NotConst);
                }
                let mut columns = Vec::with_capacity(c);
                for col in 0..c {
                    let mut col_elems = Vec::with_capacity(r);
                    for row in 0..r {
                        col_elems.push(convert_scalar(
                            &flat[col * r + row],
                            *scalar,
                            span,
                            checked_int,
                        )?);
                    }
                    columns.push(ConstValue::Composite {
                        ty: col_ty,
                        elements: col_elems,
                    });
                }
                Ok(ConstValue::Composite {
                    ty: target_ty,
                    elements: columns,
                })
            }
            Type::Array {
                size: ArraySize::Constant(n),
                ..
            } => {
                if args.len() != *n as usize {
                    return Err(EvalError::NotConst);
                }
                Ok(ConstValue::Composite {
                    ty: target_ty,
                    elements: args,
                })
            }
            Type::Struct(def) => {
                if args.len() != def.fields.len() {
                    return Err(EvalError::NotConst);
                }
                Ok(ConstValue::Composite {
                    ty: target_ty,
                    elements: args,
                })
            }
            _ => Err(EvalError::NotConst),
        }
    }

    fn eval_builtin(
        &mut self,
        bfn: BuiltinFn,
        args: &[HirExprId],
        ret_ty: TypeId,
        span: Span,
        depth: usize,
    ) -> Result<ConstValue, EvalError> {
        // WARN(spec-reading): only pure side-effect-free math/pack/geometric/matrix/relational/bitfield builtins fold as constants (no out-param, texture, image, atomic, derivative, noise, barrier, or subgroup builtins), GLSL 4.60 §4.3.3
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
            | BuiltinFn::InverseSqrt => {
                let vals = self.eval_args(args, depth)?;
                eval_builtin_trig_exp(bfn, vals, ret_ty, span)
            }

            BuiltinFn::Abs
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
            | BuiltinFn::Ldexp => {
                let vals = self.eval_args(args, depth)?;
                eval_builtin_common(bfn, vals, ret_ty, span, self.checked_int)
            }

            BuiltinFn::PackUnorm2x16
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
            | BuiltinFn::UnpackDouble2x32 => {
                let vals = self.eval_args(args, depth)?;
                eval_builtin_pack(bfn, vals, ret_ty, span)
            }

            BuiltinFn::Length
            | BuiltinFn::Distance
            | BuiltinFn::Dot
            | BuiltinFn::Cross
            | BuiltinFn::Normalize
            | BuiltinFn::FaceForward
            | BuiltinFn::Reflect
            | BuiltinFn::Refract => {
                let vals = self.eval_args(args, depth)?;
                eval_builtin_geometric(bfn, vals, ret_ty, span)
            }

            BuiltinFn::MatrixCompMult
            | BuiltinFn::OuterProduct
            | BuiltinFn::Transpose
            | BuiltinFn::Determinant
            | BuiltinFn::Inverse => {
                let vals = self.eval_args(args, depth)?;
                eval_builtin_matrix(self.ctx.types, bfn, vals, ret_ty, span)
            }

            BuiltinFn::LessThan
            | BuiltinFn::LessThanEqual
            | BuiltinFn::GreaterThan
            | BuiltinFn::GreaterThanEqual
            | BuiltinFn::Equal
            | BuiltinFn::NotEqual
            | BuiltinFn::Any
            | BuiltinFn::All
            | BuiltinFn::Not => {
                let vals = self.eval_args(args, depth)?;
                eval_builtin_relational(bfn, vals, ret_ty)
            }

            BuiltinFn::BitfieldExtract
            | BuiltinFn::BitfieldInsert
            | BuiltinFn::BitfieldReverse
            | BuiltinFn::BitCount
            | BuiltinFn::FindLSB
            | BuiltinFn::FindMSB => {
                let vals = self.eval_args(args, depth)?;
                eval_builtin_integer(bfn, vals, ret_ty)
            }

            // GLSL 4.60 §4.3.3: out-parameter, texture, image, atomic, derivative, noise, barrier, and subgroup builtins are not constant.
            BuiltinFn::Modf
            | BuiltinFn::Frexp
            | BuiltinFn::Ftransform
            | BuiltinFn::UaddCarry
            | BuiltinFn::UsubBorrow
            | BuiltinFn::UmulExtended
            | BuiltinFn::ImulExtended
            | BuiltinFn::TextureSize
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
            | BuiltinFn::AtomicAdd
            | BuiltinFn::AtomicMin
            | BuiltinFn::AtomicMax
            | BuiltinFn::AtomicAnd
            | BuiltinFn::AtomicOr
            | BuiltinFn::AtomicXor
            | BuiltinFn::AtomicExchange
            | BuiltinFn::AtomicCompSwap
            | BuiltinFn::ImageSize
            | BuiltinFn::ImageSamples
            | BuiltinFn::ImageLoad
            | BuiltinFn::ImageStore
            | BuiltinFn::ImageAtomicAdd
            | BuiltinFn::ImageAtomicMin
            | BuiltinFn::ImageAtomicMax
            | BuiltinFn::ImageAtomicAnd
            | BuiltinFn::ImageAtomicOr
            | BuiltinFn::ImageAtomicXor
            | BuiltinFn::ImageAtomicExchange
            | BuiltinFn::ImageAtomicCompSwap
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
            | BuiltinFn::Noise1
            | BuiltinFn::Noise2
            | BuiltinFn::Noise3
            | BuiltinFn::Noise4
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
            | BuiltinFn::SubgroupQuadSwapDiagonal => Err(EvalError::NotConst),
        }
    }
}

fn get_expr(exprs: &Arena<HirExpr>, id: HirExprId) -> Option<&HirExpr> {
    (id.index() < exprs.len()).then(|| exprs.get(id))
}

fn get_sym(symbols: &SymbolArena, id: SymbolId) -> Option<&Symbol> {
    (id.index() < symbols.symbols.len()).then(|| symbols.symbols.get(id))
}

fn get_ty(types: &TypeArena, id: TypeId) -> Option<&Type> {
    (id.index() < types.len()).then(|| types.get(id))
}

fn find_vec_type(types: &TypeArena, scalar: ScalarTy, size: VecSize) -> Option<TypeId> {
    let target = Type::Vector { scalar, size };
    types.iter().find(|(_, t)| **t == target).map(|(id, _)| id)
}

fn check_f32(v: f32, span: Span) -> Result<f32, EvalError> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(EvalError::NonFinite(span))
    }
}

fn check_f64(v: f64, span: Span) -> Result<f64, EvalError> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(EvalError::NonFinite(span))
    }
}

fn validate_const_finite(val: &ConstValue, span: Span) -> Result<(), EvalError> {
    match val {
        ConstValue::F32(v) => {
            check_f32(*v, span)?;
            Ok(())
        }
        ConstValue::F64(v) => {
            check_f64(*v, span)?;
            Ok(())
        }
        ConstValue::Composite { elements, .. } => {
            for elem in elements {
                validate_const_finite(elem, span)?;
            }
            Ok(())
        }
        ConstValue::Bool(_) | ConstValue::I32(_) | ConstValue::U32(_) => Ok(()),
    }
}

fn zero_scalar(s: ScalarTy) -> ConstValue {
    match s {
        ScalarTy::Bool => ConstValue::Bool(false),
        ScalarTy::I32 => ConstValue::I32(0),
        ScalarTy::U32 => ConstValue::U32(0),
        ScalarTy::F32 => ConstValue::F32(0.0),
        ScalarTy::F64 => ConstValue::F64(0.0),
    }
}

fn one_scalar(s: ScalarTy) -> ConstValue {
    match s {
        ScalarTy::Bool => ConstValue::Bool(true),
        ScalarTy::I32 => ConstValue::I32(1),
        ScalarTy::U32 => ConstValue::U32(1),
        ScalarTy::F32 => ConstValue::F32(1.0),
        ScalarTy::F64 => ConstValue::F64(1.0),
    }
}

fn scalar_ty_of_value(val: &ConstValue) -> Option<ScalarTy> {
    match val {
        ConstValue::Bool(_) => Some(ScalarTy::Bool),
        ConstValue::I32(_) => Some(ScalarTy::I32),
        ConstValue::U32(_) => Some(ScalarTy::U32),
        ConstValue::F32(_) => Some(ScalarTy::F32),
        ConstValue::F64(_) => Some(ScalarTy::F64),
        ConstValue::Composite { .. } => None,
    }
}

fn extract_first_scalar(val: &ConstValue) -> Option<&ConstValue> {
    match val {
        ConstValue::Composite { elements, .. } => elements.first().and_then(extract_first_scalar),
        scalar => Some(scalar),
    }
}

fn convert_scalar(
    val: &ConstValue,
    dst: ScalarTy,
    span: Span,
    checked_int: bool,
) -> Result<ConstValue, EvalError> {
    match dst {
        ScalarTy::Bool => match val {
            &ConstValue::Bool(b) => Ok(ConstValue::Bool(b)),
            &ConstValue::I32(v) => Ok(ConstValue::Bool(v != 0)),
            &ConstValue::U32(v) => Ok(ConstValue::Bool(v != 0)),
            &ConstValue::F32(v) => Ok(ConstValue::Bool(v != 0.0)),
            &ConstValue::F64(v) => Ok(ConstValue::Bool(v != 0.0)),
            ConstValue::Composite { .. } => Err(EvalError::NotConst),
        },
        ScalarTy::I32 => match val {
            &ConstValue::Bool(b) => Ok(ConstValue::I32(i32::from(b))),
            &ConstValue::I32(v) => Ok(ConstValue::I32(v)),
            // WARN(spec-reading): integer constructors preserve source bits before checking the final extent, GLSL 4.60 §5.4.1
            ConstValue::U32(_) => coerce_scalar(val, Coercion::UintToInt, span),
            // WARN(spec-reading): out-of-range f32-to-int conversions clamp to Naga's representable f32 bounds ([-2^31, 2^31-128] / [0, 2^32-256]) to match runtime SPIR-V/HLSL/MSL clamping, GLSL 4.60 §5.4.1
            &ConstValue::F32(v) => {
                if checked_int {
                    let t = f64::from(v).trunc();
                    if !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&t) {
                        return Err(EvalError::IntOverflow(span));
                    }
                }
                Ok(ConstValue::I32(
                    v.clamp(-2_147_483_648.0_f32, 2_147_483_520.0_f32) as i32,
                ))
            }
            &ConstValue::F64(v) => {
                if checked_int {
                    let t = v.trunc();
                    if !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&t) {
                        return Err(EvalError::IntOverflow(span));
                    }
                }
                Ok(ConstValue::I32(v as i32))
            }
            ConstValue::Composite { .. } => Err(EvalError::NotConst),
        },
        ScalarTy::U32 => match val {
            &ConstValue::Bool(b) => Ok(ConstValue::U32(u32::from(b))),
            ConstValue::I32(_) => coerce_scalar(val, Coercion::IntToUintCast, span),
            &ConstValue::U32(v) => Ok(ConstValue::U32(v)),
            &ConstValue::F32(v) => {
                if checked_int {
                    let t = f64::from(v).trunc();
                    if !(0.0..=f64::from(u32::MAX)).contains(&t) {
                        return Err(EvalError::IntOverflow(span));
                    }
                }
                Ok(ConstValue::U32(v.clamp(0.0_f32, 4_294_967_040.0_f32) as u32))
            }
            &ConstValue::F64(v) => {
                if checked_int {
                    let t = v.trunc();
                    if !(0.0..=f64::from(u32::MAX)).contains(&t) {
                        return Err(EvalError::IntOverflow(span));
                    }
                }
                Ok(ConstValue::U32(v as u32))
            }
            ConstValue::Composite { .. } => Err(EvalError::NotConst),
        },
        ScalarTy::F32 => match val {
            &ConstValue::Bool(b) => Ok(ConstValue::F32(if b { 1.0 } else { 0.0 })),
            &ConstValue::I32(v) => Ok(ConstValue::F32(v as f32)),
            &ConstValue::U32(v) => Ok(ConstValue::F32(v as f32)),
            &ConstValue::F32(v) => Ok(ConstValue::F32(check_f32(v, span)?)),
            &ConstValue::F64(v) => Ok(ConstValue::F32(check_f32(v as f32, span)?)),
            ConstValue::Composite { .. } => Err(EvalError::NotConst),
        },
        ScalarTy::F64 => match val {
            &ConstValue::Bool(b) => Ok(ConstValue::F64(if b { 1.0 } else { 0.0 })),
            &ConstValue::I32(v) => Ok(ConstValue::F64(f64::from(v))),
            &ConstValue::U32(v) => Ok(ConstValue::F64(f64::from(v))),
            &ConstValue::F32(v) => Ok(ConstValue::F64(check_f64(f64::from(v), span)?)),
            &ConstValue::F64(v) => Ok(ConstValue::F64(check_f64(v, span)?)),
            ConstValue::Composite { .. } => Err(EvalError::NotConst),
        },
    }
}

fn coerce_scalar(val: &ConstValue, kind: Coercion, span: Span) -> Result<ConstValue, EvalError> {
    match kind {
        Coercion::IntToUint | Coercion::IntToUintCast => match *val {
            ConstValue::I32(v) => Ok(ConstValue::U32(v as u32)),
            ConstValue::U32(v) => Ok(ConstValue::U32(v)),
            _ => Err(EvalError::NotConst),
        },
        Coercion::UintToInt => match *val {
            ConstValue::U32(v) => Ok(ConstValue::I32(v as i32)),
            ConstValue::I32(v) => Ok(ConstValue::I32(v)),
            _ => Err(EvalError::NotConst),
        },
        Coercion::IntToFloat => match val {
            &ConstValue::I32(v) => Ok(ConstValue::F32(v as f32)),
            _ => Err(EvalError::NotConst),
        },
        Coercion::UintToFloat => match val {
            &ConstValue::U32(v) => Ok(ConstValue::F32(v as f32)),
            _ => Err(EvalError::NotConst),
        },
        Coercion::FloatToDouble => match val {
            &ConstValue::F32(v) => Ok(ConstValue::F64(check_f64(f64::from(v), span)?)),
            _ => Err(EvalError::NotConst),
        },
        Coercion::IntToDouble => match val {
            &ConstValue::I32(v) => Ok(ConstValue::F64(f64::from(v))),
            _ => Err(EvalError::NotConst),
        },
        Coercion::UintToDouble => match val {
            &ConstValue::U32(v) => Ok(ConstValue::F64(f64::from(v))),
            _ => Err(EvalError::NotConst),
        },
        Coercion::BoolToU32 => match val {
            &ConstValue::Bool(b) => Ok(ConstValue::U32(u32::from(b))),
            _ => Err(EvalError::NotConst),
        },
        Coercion::U32ToBool => match val {
            &ConstValue::U32(v) => Ok(ConstValue::Bool(v != 0)),
            _ => Err(EvalError::NotConst),
        },
        Coercion::BoolToI32 => match val {
            &ConstValue::Bool(b) => Ok(ConstValue::I32(i32::from(b))),
            _ => Err(EvalError::NotConst),
        },
        Coercion::I32ToBool => match val {
            &ConstValue::I32(v) => Ok(ConstValue::Bool(v != 0)),
            _ => Err(EvalError::NotConst),
        },
        Coercion::ScalarSplat(_) | Coercion::WidenToVec4 => Err(EvalError::NotConst),
    }
}

fn coerce_value(
    types: &TypeArena,
    val: ConstValue,
    kind: Coercion,
    dst_ty: TypeId,
    span: Span,
) -> Result<ConstValue, EvalError> {
    match val {
        ConstValue::Composite { elements, .. } => {
            if let Some((scalar, _, rows)) = get_ty(types, dst_ty).and_then(Type::matrix_dims) {
                let col_ty = find_vec_type(types, scalar, rows).ok_or(EvalError::NotConst)?;
                let mut out_cols = Vec::with_capacity(elements.len());
                for col in elements {
                    out_cols.push(coerce_value(types, col, kind, col_ty, span)?);
                }
                return Ok(ConstValue::Composite {
                    ty: dst_ty,
                    elements: out_cols,
                });
            }
            let mut out = Vec::with_capacity(elements.len());
            for elem in elements {
                out.push(coerce_scalar(&elem, kind, span)?);
            }
            Ok(ConstValue::Composite {
                ty: dst_ty,
                elements: out,
            })
        }
        scalar => coerce_scalar(&scalar, kind, span),
    }
}

fn eval_unary(
    op: UnaryOp,
    val: ConstValue,
    span: Span,
    checked_int: bool,
) -> Result<ConstValue, EvalError> {
    match op {
        UnaryOp::Plus => Ok(val),
        UnaryOp::Neg | UnaryOp::Not | UnaryOp::BitNot => {
            map_unary_recursive(val, |s| eval_scalar_unary(op, s, span, checked_int))
        }
        UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec => {
            Err(EvalError::NotConst)
        }
    }
}

fn map_unary_recursive(
    val: ConstValue,
    f: impl Fn(&ConstValue) -> Result<ConstValue, EvalError> + Copy,
) -> Result<ConstValue, EvalError> {
    match val {
        ConstValue::Composite { ty, elements } => {
            let mut out = Vec::with_capacity(elements.len());
            for elem in elements {
                out.push(map_unary_recursive(elem, f)?);
            }
            Ok(ConstValue::Composite { ty, elements: out })
        }
        scalar => f(&scalar),
    }
}

fn eval_scalar_unary(
    op: UnaryOp,
    val: &ConstValue,
    span: Span,
    checked_int: bool,
) -> Result<ConstValue, EvalError> {
    match (op, val) {
        (UnaryOp::Neg, &ConstValue::I32(v)) => {
            if checked_int {
                v.checked_neg()
                    .map(ConstValue::I32)
                    .ok_or(EvalError::IntOverflow(span))
            } else {
                Ok(ConstValue::I32(v.wrapping_neg()))
            }
        }
        // WARN(spec-reading): unary negation of a uint constant wraps modulo 2^32 as uint (so -1u is u32::MAX, not i32 -1), GLSL 4.60 §5.9
        (UnaryOp::Neg, &ConstValue::U32(v)) => Ok(ConstValue::U32(v.wrapping_neg())),
        (UnaryOp::Neg, &ConstValue::F32(v)) => Ok(ConstValue::F32(check_f32(-v, span)?)),
        (UnaryOp::Neg, &ConstValue::F64(v)) => Ok(ConstValue::F64(check_f64(-v, span)?)),
        (UnaryOp::Not, &ConstValue::Bool(b)) => Ok(ConstValue::Bool(!b)),
        (UnaryOp::BitNot, &ConstValue::I32(v)) => Ok(ConstValue::I32(!v)),
        (UnaryOp::BitNot, &ConstValue::U32(v)) => Ok(ConstValue::U32(!v)),
        _ => Err(EvalError::NotConst),
    }
}

fn const_eq(a: &ConstValue, b: &ConstValue) -> bool {
    match (a, b) {
        (ConstValue::Bool(x), ConstValue::Bool(y)) => x == y,
        (ConstValue::I32(x), ConstValue::I32(y)) => x == y,
        (ConstValue::U32(x), ConstValue::U32(y)) => x == y,
        (ConstValue::F32(x), ConstValue::F32(y)) => x == y,
        (ConstValue::F64(x), ConstValue::F64(y)) => x == y,
        (
            ConstValue::Composite { elements: ea, .. },
            ConstValue::Composite { elements: eb, .. },
        ) => ea.len() == eb.len() && ea.iter().zip(eb.iter()).all(|(x, y)| const_eq(x, y)),
        _ => false,
    }
}

fn compare_scalars(op: BinaryOp, lhs: &ConstValue, rhs: &ConstValue) -> Result<bool, EvalError> {
    match (lhs, rhs) {
        (ConstValue::I32(a), ConstValue::I32(b)) => compare(op, a, b),
        (ConstValue::U32(a), ConstValue::U32(b)) => compare(op, a, b),
        (ConstValue::F32(a), ConstValue::F32(b)) => compare(op, a, b),
        (ConstValue::F64(a), ConstValue::F64(b)) => compare(op, a, b),
        _ => Err(EvalError::NotConst),
    }
}

fn compare<T: PartialOrd>(op: BinaryOp, a: &T, b: &T) -> Result<bool, EvalError> {
    match op {
        BinaryOp::Lt => Ok(a < b),
        BinaryOp::Gt => Ok(a > b),
        BinaryOp::Le => Ok(a <= b),
        BinaryOp::Ge => Ok(a >= b),
        _ => Err(EvalError::NotConst),
    }
}

fn eval_shift(
    op: BinaryOp,
    lhs: ConstValue,
    rhs: ConstValue,
    dst_ty: TypeId,
    span: Span,
    checked_int: bool,
) -> Result<ConstValue, EvalError> {
    map_binary_val(lhs, rhs, dst_ty, |a, b| {
        let shift = match *b {
            ConstValue::I32(s) => u32::try_from(s).map_err(|_| EvalError::NotConst)?,
            ConstValue::U32(s) => s,
            _ => return Err(EvalError::NotConst),
        };
        match (op, a) {
            (BinaryOp::Shl, &ConstValue::I32(v)) => {
                let res = v.checked_shl(shift).ok_or(EvalError::NotConst)?;
                if checked_int && (v < 0 || res < 0 || (res >> shift) != v) {
                    return Err(EvalError::IntOverflow(span));
                }
                Ok(ConstValue::I32(res))
            }
            // WARN(spec-reading): unsigned left shift drops high bits before validating the final extent, GLSL 4.60 §5.9
            (BinaryOp::Shl, &ConstValue::U32(v)) => v
                .checked_shl(shift)
                .map(ConstValue::U32)
                .ok_or(EvalError::NotConst),
            (BinaryOp::Shr, &ConstValue::I32(v)) => v
                .checked_shr(shift)
                .map(ConstValue::I32)
                .ok_or(EvalError::NotConst),
            (BinaryOp::Shr, &ConstValue::U32(v)) => v
                .checked_shr(shift)
                .map(ConstValue::U32)
                .ok_or(EvalError::NotConst),
            _ => Err(EvalError::NotConst),
        }
    })
}

fn eval_scalar_binop(
    op: BinaryOp,
    lhs: &ConstValue,
    rhs: &ConstValue,
    span: Span,
    checked_int: bool,
) -> Result<ConstValue, EvalError> {
    match (lhs, rhs) {
        (&ConstValue::I32(a), &ConstValue::I32(b)) => match op {
            BinaryOp::Add => {
                if checked_int {
                    a.checked_add(b)
                        .map(ConstValue::I32)
                        .ok_or(EvalError::IntOverflow(span))
                } else {
                    Ok(ConstValue::I32(a.wrapping_add(b)))
                }
            }
            BinaryOp::Sub => {
                if checked_int {
                    a.checked_sub(b)
                        .map(ConstValue::I32)
                        .ok_or(EvalError::IntOverflow(span))
                } else {
                    Ok(ConstValue::I32(a.wrapping_sub(b)))
                }
            }
            BinaryOp::Mul => {
                if checked_int {
                    a.checked_mul(b)
                        .map(ConstValue::I32)
                        .ok_or(EvalError::IntOverflow(span))
                } else {
                    Ok(ConstValue::I32(a.wrapping_mul(b)))
                }
            }
            BinaryOp::Div => {
                if b == 0 {
                    Err(EvalError::DivByZero(span))
                } else if checked_int {
                    a.checked_div(b)
                        .map(ConstValue::I32)
                        .ok_or(EvalError::IntOverflow(span))
                } else {
                    Ok(ConstValue::I32(a.wrapping_div(b)))
                }
            }
            BinaryOp::Mod => {
                if b == 0 {
                    Err(EvalError::DivByZero(span))
                } else if checked_int {
                    a.checked_rem(b)
                        .map(ConstValue::I32)
                        .ok_or(EvalError::IntOverflow(span))
                } else {
                    Ok(ConstValue::I32(a.wrapping_rem(b)))
                }
            }
            BinaryOp::BitAnd => Ok(ConstValue::I32(a & b)),
            BinaryOp::BitXor => Ok(ConstValue::I32(a ^ b)),
            BinaryOp::BitOr => Ok(ConstValue::I32(a | b)),
            _ => Err(EvalError::NotConst),
        },
        (&ConstValue::U32(a), &ConstValue::U32(b)) => match op {
            BinaryOp::Add => Ok(ConstValue::U32(a.wrapping_add(b))),
            BinaryOp::Sub => Ok(ConstValue::U32(a.wrapping_sub(b))),
            BinaryOp::Mul => Ok(ConstValue::U32(a.wrapping_mul(b))),
            BinaryOp::Div => a
                .checked_div(b)
                .map(ConstValue::U32)
                .ok_or(EvalError::DivByZero(span)),
            BinaryOp::Mod => {
                if b == 0 {
                    Err(EvalError::DivByZero(span))
                } else {
                    Ok(ConstValue::U32(a % b))
                }
            }
            BinaryOp::BitAnd => Ok(ConstValue::U32(a & b)),
            BinaryOp::BitXor => Ok(ConstValue::U32(a ^ b)),
            BinaryOp::BitOr => Ok(ConstValue::U32(a | b)),
            _ => Err(EvalError::NotConst),
        },
        (&ConstValue::F32(a), &ConstValue::F32(b)) => {
            let res = match op {
                BinaryOp::Add => a + b,
                BinaryOp::Sub => a - b,
                BinaryOp::Mul => a * b,
                BinaryOp::Div => a / b,
                BinaryOp::Mod => a - b * (a / b).floor(),
                _ => return Err(EvalError::NotConst),
            };
            Ok(ConstValue::F32(check_f32(res, span)?))
        }
        (&ConstValue::F64(a), &ConstValue::F64(b)) => {
            let res = eval_float_binop_f64(op, a, b, span)?;
            Ok(ConstValue::F64(res))
        }
        _ => Err(EvalError::NotConst),
    }
}

fn eval_float_binop_f64(op: BinaryOp, a: f64, b: f64, span: Span) -> Result<f64, EvalError> {
    let res = match op {
        BinaryOp::Add => a + b,
        BinaryOp::Sub => a - b,
        BinaryOp::Mul => a * b,
        BinaryOp::Div => a / b,
        BinaryOp::Mod => a - b * (a / b).floor(),
        _ => return Err(EvalError::NotConst),
    };
    check_f64(res, span)
}

fn map_unary_val(
    val: ConstValue,
    dst_ty: TypeId,
    f: impl Fn(&ConstValue) -> Result<ConstValue, EvalError>,
) -> Result<ConstValue, EvalError> {
    match val {
        ConstValue::Composite { elements, .. } => {
            let mut out = Vec::with_capacity(elements.len());
            for elem in &elements {
                out.push(f(elem)?);
            }
            Ok(ConstValue::Composite {
                ty: dst_ty,
                elements: out,
            })
        }
        scalar => f(&scalar),
    }
}

fn map_binary_val(
    lhs: ConstValue,
    rhs: ConstValue,
    dst_ty: TypeId,
    f: impl Fn(&ConstValue, &ConstValue) -> Result<ConstValue, EvalError>,
) -> Result<ConstValue, EvalError> {
    match (lhs, rhs) {
        (
            ConstValue::Composite { elements: la, .. },
            ConstValue::Composite { elements: rb, .. },
        ) => {
            if la.len() != rb.len() {
                return Err(EvalError::NotConst);
            }
            let mut out = Vec::with_capacity(la.len());
            for (a, b) in la.iter().zip(rb.iter()) {
                out.push(f(a, b)?);
            }
            Ok(ConstValue::Composite {
                ty: dst_ty,
                elements: out,
            })
        }
        (ConstValue::Composite { elements: la, .. }, rb) => {
            let mut out = Vec::with_capacity(la.len());
            for a in &la {
                out.push(f(a, &rb)?);
            }
            Ok(ConstValue::Composite {
                ty: dst_ty,
                elements: out,
            })
        }
        (la, ConstValue::Composite { elements: rb, .. }) => {
            let mut out = Vec::with_capacity(rb.len());
            for b in &rb {
                out.push(f(&la, b)?);
            }
            Ok(ConstValue::Composite {
                ty: dst_ty,
                elements: out,
            })
        }
        (la, rb) => f(&la, &rb),
    }
}

fn map_ternary_val(
    a: ConstValue,
    b: ConstValue,
    c: ConstValue,
    dst_ty: TypeId,
    f: impl Fn(&ConstValue, &ConstValue, &ConstValue) -> Result<ConstValue, EvalError>,
) -> Result<ConstValue, EvalError> {
    let vec_len = [&a, &b, &c].iter().find_map(|v| match v {
        ConstValue::Composite { elements, .. } => Some(elements.len()),
        _ => None,
    });
    let Some(n) = vec_len else {
        return f(&a, &b, &c);
    };
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let ai = broadcast_elem(&a, i, n)?;
        let bi = broadcast_elem(&b, i, n)?;
        let ci = broadcast_elem(&c, i, n)?;
        out.push(f(ai, bi, ci)?);
    }
    Ok(ConstValue::Composite {
        ty: dst_ty,
        elements: out,
    })
}

fn broadcast_elem(
    val: &ConstValue,
    idx: usize,
    expected_len: usize,
) -> Result<&ConstValue, EvalError> {
    match val {
        ConstValue::Composite { elements, .. } => {
            if elements.len() != expected_len {
                return Err(EvalError::NotConst);
            }
            elements.get(idx).ok_or(EvalError::NotConst)
        }
        scalar => Ok(scalar),
    }
}

fn scalar_to_f64(val: &ConstValue) -> Option<f64> {
    match *val {
        ConstValue::F32(v) => Some(f64::from(v)),
        ConstValue::F64(v) => Some(v),
        _ => None,
    }
}

fn float_from_f64(scalar: ScalarTy, v: f64, span: Span) -> Result<ConstValue, EvalError> {
    match scalar {
        ScalarTy::F32 => Ok(ConstValue::F32(check_f32(v as f32, span)?)),
        ScalarTy::F64 => Ok(ConstValue::F64(check_f64(v, span)?)),
        _ => Err(EvalError::NotConst),
    }
}

fn as_float_vec_f64(val: &ConstValue) -> Option<Vec<f64>> {
    match val {
        ConstValue::Composite { elements, .. } => elements.iter().map(scalar_to_f64).collect(),
        ConstValue::F32(v) => Some(vec![f64::from(*v)]),
        ConstValue::F64(v) => Some(vec![*v]),
        _ => None,
    }
}

fn as_matrix_f64(
    types: &TypeArena,
    val: &ConstValue,
) -> Option<(ScalarTy, usize, usize, Vec<Vec<f64>>)> {
    let ConstValue::Composite { ty, elements } = val else {
        return None;
    };
    let (scalar, cols, rows) = get_ty(types, *ty)?.matrix_dims()?;
    let c = cols.count() as usize;
    let r = rows.count() as usize;
    if elements.len() == c {
        let mut out = Vec::with_capacity(c);
        for col in elements {
            let ConstValue::Composite {
                elements: col_elems,
                ..
            } = col
            else {
                return None;
            };
            if col_elems.len() != r {
                return None;
            }
            let vals: Option<Vec<f64>> = col_elems.iter().map(scalar_to_f64).collect();
            out.push(vals?);
        }
        Some((scalar, c, r, out))
    } else if elements.len() == c * r {
        let mut out = Vec::with_capacity(c);
        for col in 0..c {
            let mut col_vals = Vec::with_capacity(r);
            for row in 0..r {
                col_vals.push(scalar_to_f64(&elements[col * r + row])?);
            }
            out.push(col_vals);
        }
        Some((scalar, c, r, out))
    } else {
        None
    }
}

fn build_matrix_from_f64(
    types: &TypeArena,
    mat_ty: TypeId,
    scalar: ScalarTy,
    cols_data: &[Vec<f64>],
    span: Span,
) -> Result<ConstValue, EvalError> {
    let rows_len = cols_data.first().map_or(0, Vec::len);
    let rows_size = VecSize::from_count(rows_len as u32).ok_or(EvalError::NotConst)?;
    let col_ty = find_vec_type(types, scalar, rows_size).ok_or(EvalError::NotConst)?;
    let mut columns = Vec::with_capacity(cols_data.len());
    for col in cols_data {
        let mut elems = Vec::with_capacity(col.len());
        for &v in col {
            elems.push(float_from_f64(scalar, v, span)?);
        }
        columns.push(ConstValue::Composite {
            ty: col_ty,
            elements: elems,
        });
    }
    Ok(ConstValue::Composite {
        ty: mat_ty,
        elements: columns,
    })
}

fn eval_float_unary_fn(
    val: ConstValue,
    dst_ty: TypeId,
    span: Span,
    f32_op: impl Fn(f32) -> f32,
    f64_op: impl Fn(f64) -> f64,
) -> Result<ConstValue, EvalError> {
    map_unary_val(val, dst_ty, |v| match *v {
        ConstValue::F32(x) => Ok(ConstValue::F32(check_f32(f32_op(x), span)?)),
        ConstValue::F64(x) => Ok(ConstValue::F64(check_f64(f64_op(x), span)?)),
        _ => Err(EvalError::NotConst),
    })
}

fn eval_float_binary_fn(
    a: ConstValue,
    b: ConstValue,
    dst_ty: TypeId,
    span: Span,
    f32_op: impl Fn(f32, f32) -> f32,
    f64_op: impl Fn(f64, f64) -> f64,
) -> Result<ConstValue, EvalError> {
    map_binary_val(a, b, dst_ty, |x, y| match (x, y) {
        (&ConstValue::F32(u), &ConstValue::F32(v)) => {
            Ok(ConstValue::F32(check_f32(f32_op(u, v), span)?))
        }
        (&ConstValue::F64(u), &ConstValue::F64(v)) => {
            Ok(ConstValue::F64(check_f64(f64_op(u, v), span)?))
        }
        _ => Err(EvalError::NotConst),
    })
}

fn eval_builtin_trig_exp(
    bfn: BuiltinFn,
    args: Vec<ConstValue>,
    ret_ty: TypeId,
    span: Span,
) -> Result<ConstValue, EvalError> {
    let mut it = args.into_iter();
    match bfn {
        BuiltinFn::Atan => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            if let Some(b) = it.next() {
                if it.next().is_some() {
                    return Err(EvalError::NotConst);
                }
                eval_float_binary_fn(a, b, ret_ty, span, f32::atan2, f64::atan2)
            } else {
                eval_float_unary_fn(a, ret_ty, span, f32::atan, f64::atan)
            }
        }
        // WARN(spec-reading): pow(x, y) delegates to IEEE libm powf/pow (domain x < 0 or x == 0 && y <= 0 is undefined in GLSL, where non-finite results error), GLSL 4.60 §8.2
        BuiltinFn::Pow => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            let b = it.next().ok_or(EvalError::NotConst)?;
            if it.next().is_some() {
                return Err(EvalError::NotConst);
            }
            eval_float_binary_fn(a, b, ret_ty, span, f32::powf, f64::powf)
        }
        _ => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            if it.next().is_some() {
                return Err(EvalError::NotConst);
            }
            match bfn {
                BuiltinFn::Radians => {
                    eval_float_unary_fn(a, ret_ty, span, f32::to_radians, f64::to_radians)
                }
                BuiltinFn::Degrees => {
                    eval_float_unary_fn(a, ret_ty, span, f32::to_degrees, f64::to_degrees)
                }
                BuiltinFn::Sin => eval_float_unary_fn(a, ret_ty, span, f32::sin, f64::sin),
                BuiltinFn::Cos => eval_float_unary_fn(a, ret_ty, span, f32::cos, f64::cos),
                BuiltinFn::Tan => eval_float_unary_fn(a, ret_ty, span, f32::tan, f64::tan),
                BuiltinFn::Asin => eval_float_unary_fn(a, ret_ty, span, f32::asin, f64::asin),
                BuiltinFn::Acos => eval_float_unary_fn(a, ret_ty, span, f32::acos, f64::acos),
                BuiltinFn::Sinh => eval_float_unary_fn(a, ret_ty, span, f32::sinh, f64::sinh),
                BuiltinFn::Cosh => eval_float_unary_fn(a, ret_ty, span, f32::cosh, f64::cosh),
                BuiltinFn::Tanh => eval_float_unary_fn(a, ret_ty, span, f32::tanh, f64::tanh),
                BuiltinFn::Asinh => eval_float_unary_fn(a, ret_ty, span, f32::asinh, f64::asinh),
                BuiltinFn::Acosh => eval_float_unary_fn(a, ret_ty, span, f32::acosh, f64::acosh),
                BuiltinFn::Atanh => eval_float_unary_fn(a, ret_ty, span, f32::atanh, f64::atanh),
                BuiltinFn::Exp => eval_float_unary_fn(a, ret_ty, span, f32::exp, f64::exp),
                BuiltinFn::Log => eval_float_unary_fn(a, ret_ty, span, f32::ln, f64::ln),
                BuiltinFn::Exp2 => eval_float_unary_fn(a, ret_ty, span, f32::exp2, f64::exp2),
                BuiltinFn::Log2 => eval_float_unary_fn(a, ret_ty, span, f32::log2, f64::log2),
                BuiltinFn::Sqrt => eval_float_unary_fn(a, ret_ty, span, f32::sqrt, f64::sqrt),
                BuiltinFn::InverseSqrt => eval_float_unary_fn(
                    a,
                    ret_ty,
                    span,
                    |x| 1.0_f32 / x.sqrt(),
                    |x| 1.0_f64 / x.sqrt(),
                ),
                _ => Err(EvalError::NotConst),
            }
        }
    }
}

// WARN(spec-reading): float min/max/clamp follow GLSL y<x / x<y operand selection (preserving first operand on ±0.0 ties and computing min(max(x,a),b) without panicking when lo>hi); NaN inputs are already rejected as non-finite, GLSL 4.60 §8.3
fn min_scalar<'a>(a: &'a ConstValue, b: &'a ConstValue) -> Result<&'a ConstValue, EvalError> {
    Ok(if compare_scalars(BinaryOp::Lt, b, a)? {
        b
    } else {
        a
    })
}

fn max_scalar<'a>(a: &'a ConstValue, b: &'a ConstValue) -> Result<&'a ConstValue, EvalError> {
    Ok(if compare_scalars(BinaryOp::Lt, a, b)? {
        b
    } else {
        a
    })
}

fn eval_builtin_common(
    bfn: BuiltinFn,
    args: Vec<ConstValue>,
    ret_ty: TypeId,
    span: Span,
    checked_int: bool,
) -> Result<ConstValue, EvalError> {
    let mut it = args.into_iter();
    match bfn {
        BuiltinFn::Abs => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            if it.next().is_some() {
                return Err(EvalError::NotConst);
            }
            map_unary_val(a, ret_ty, |v| match *v {
                ConstValue::I32(x) => {
                    if checked_int {
                        x.checked_abs()
                            .map(ConstValue::I32)
                            .ok_or(EvalError::IntOverflow(span))
                    } else {
                        Ok(ConstValue::I32(x.wrapping_abs()))
                    }
                }
                ConstValue::U32(x) => Ok(ConstValue::U32(x)),
                ConstValue::F32(x) => Ok(ConstValue::F32(check_f32(x.abs(), span)?)),
                ConstValue::F64(x) => Ok(ConstValue::F64(check_f64(x.abs(), span)?)),
                _ => Err(EvalError::NotConst),
            })
        }
        BuiltinFn::Sign => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            if it.next().is_some() {
                return Err(EvalError::NotConst);
            }
            // GLSL §8.3: sign(0.0) is 0.0, unlike Rust's f32::signum(0.0) == 1.0.
            map_unary_val(a, ret_ty, |v| match *v {
                ConstValue::I32(x) => Ok(ConstValue::I32(x.signum())),
                ConstValue::F32(x) => Ok(ConstValue::F32(if x > 0.0 {
                    1.0
                } else if x < 0.0 {
                    -1.0
                } else {
                    0.0
                })),
                ConstValue::F64(x) => Ok(ConstValue::F64(if x > 0.0 {
                    1.0
                } else if x < 0.0 {
                    -1.0
                } else {
                    0.0
                })),
                _ => Err(EvalError::NotConst),
            })
        }
        BuiltinFn::Floor => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            eval_float_unary_fn(a, ret_ty, span, f32::floor, f64::floor)
        }
        BuiltinFn::Trunc => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            eval_float_unary_fn(a, ret_ty, span, f32::trunc, f64::trunc)
        }
        // WARN(spec-reading): both round and roundEven use ties-to-even (round_ties_even) to match Naga MathFunction::Round across SPIR-V/HLSL/MSL/GLSL writers, GLSL 4.60 §8.3
        BuiltinFn::Round | BuiltinFn::RoundEven => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            eval_float_unary_fn(a, ret_ty, span, f32::round_ties_even, f64::round_ties_even)
        }
        BuiltinFn::Ceil => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            eval_float_unary_fn(a, ret_ty, span, f32::ceil, f64::ceil)
        }
        BuiltinFn::Fract => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            // GLSL §8.3: fract(x) = x - floor(x), unlike Rust's truncating fract().
            eval_float_unary_fn(a, ret_ty, span, |x| x - x.floor(), |x| x - x.floor())
        }
        BuiltinFn::Mod => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            let b = it.next().ok_or(EvalError::NotConst)?;
            eval_float_binary_fn(
                a,
                b,
                ret_ty,
                span,
                |x, y| x - y * (x / y).floor(),
                |x, y| x - y * (x / y).floor(),
            )
        }
        BuiltinFn::Min => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            let b = it.next().ok_or(EvalError::NotConst)?;
            map_binary_val(a, b, ret_ty, |x, y| min_scalar(x, y).cloned())
        }
        BuiltinFn::Max => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            let b = it.next().ok_or(EvalError::NotConst)?;
            map_binary_val(a, b, ret_ty, |x, y| max_scalar(x, y).cloned())
        }
        BuiltinFn::Min3 | BuiltinFn::Max3 | BuiltinFn::Mid3 => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            let b = it.next().ok_or(EvalError::NotConst)?;
            let c = it.next().ok_or(EvalError::NotConst)?;
            if it.next().is_some() {
                return Err(EvalError::NotConst);
            }
            map_ternary_val(a, b, c, ret_ty, |x, y, z| match bfn {
                BuiltinFn::Min3 => min_scalar(x, min_scalar(y, z)?).cloned(),
                BuiltinFn::Max3 => max_scalar(x, max_scalar(y, z)?).cloned(),
                BuiltinFn::Mid3 => {
                    max_scalar(min_scalar(x, y)?, min_scalar(max_scalar(x, y)?, z)?).cloned()
                }
                _ => Err(EvalError::InternalError(
                    span,
                    "expected a three-operand min/max builtin",
                )),
            })
        }
        BuiltinFn::Clamp => {
            let x = it.next().ok_or(EvalError::NotConst)?;
            let lo = it.next().ok_or(EvalError::NotConst)?;
            let hi = it.next().ok_or(EvalError::NotConst)?;
            map_ternary_val(x, lo, hi, ret_ty, |v, a, b| {
                min_scalar(max_scalar(v, a)?, b).cloned()
            })
        }
        BuiltinFn::Mix => {
            let x = it.next().ok_or(EvalError::NotConst)?;
            let y = it.next().ok_or(EvalError::NotConst)?;
            let a = it.next().ok_or(EvalError::NotConst)?;
            map_ternary_val(x, y, a, ret_ty, |vx, vy, va| match (vx, vy, va) {
                (_, _, &ConstValue::Bool(sel)) => Ok(if sel { vy.clone() } else { vx.clone() }),
                (&ConstValue::F32(u), &ConstValue::F32(v), &ConstValue::F32(t)) => {
                    Ok(ConstValue::F32(check_f32(u * (1.0 - t) + v * t, span)?))
                }
                (&ConstValue::F64(u), &ConstValue::F64(v), &ConstValue::F64(t)) => {
                    Ok(ConstValue::F64(check_f64(u * (1.0 - t) + v * t, span)?))
                }
                _ => Err(EvalError::NotConst),
            })
        }
        BuiltinFn::Step => {
            let edge = it.next().ok_or(EvalError::NotConst)?;
            let x = it.next().ok_or(EvalError::NotConst)?;
            eval_float_binary_fn(
                edge,
                x,
                ret_ty,
                span,
                |e, v| if v < e { 0.0 } else { 1.0 },
                |e, v| if v < e { 0.0 } else { 1.0 },
            )
        }
        // WARN(spec-reading): smoothstep clamps x<=edge0 to 0.0 and x>=edge1 to 1.0 when edge0<edge1 so large ranges do not spuriously overflow before clamping; edge0>=edge1 is undefined in GLSL, GLSL 4.60 §8.3
        BuiltinFn::SmoothStep => {
            let e0 = it.next().ok_or(EvalError::NotConst)?;
            let e1 = it.next().ok_or(EvalError::NotConst)?;
            let x = it.next().ok_or(EvalError::NotConst)?;
            map_ternary_val(e0, e1, x, ret_ty, |a, b, v| match (a, b, v) {
                (&ConstValue::F32(e0), &ConstValue::F32(e1), &ConstValue::F32(v)) => {
                    if e0 < e1 {
                        if v <= e0 {
                            return Ok(ConstValue::F32(0.0));
                        }
                        if v >= e1 {
                            return Ok(ConstValue::F32(1.0));
                        }
                    }
                    let ratio = check_f32((v - e0) / (e1 - e0), span)?;
                    let t = ratio.clamp(0.0, 1.0);
                    Ok(ConstValue::F32(check_f32(t * t * (3.0 - 2.0 * t), span)?))
                }
                (&ConstValue::F64(e0), &ConstValue::F64(e1), &ConstValue::F64(v)) => {
                    if e0 < e1 {
                        if v <= e0 {
                            return Ok(ConstValue::F64(0.0));
                        }
                        if v >= e1 {
                            return Ok(ConstValue::F64(1.0));
                        }
                    }
                    let ratio = check_f64((v - e0) / (e1 - e0), span)?;
                    let t = ratio.clamp(0.0, 1.0);
                    Ok(ConstValue::F64(check_f64(t * t * (3.0 - 2.0 * t), span)?))
                }
                _ => Err(EvalError::NotConst),
            })
        }
        BuiltinFn::IsNan => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            map_unary_val(a, ret_ty, |v| match *v {
                ConstValue::F32(x) => Ok(ConstValue::Bool(x.is_nan())),
                ConstValue::F64(x) => Ok(ConstValue::Bool(x.is_nan())),
                _ => Err(EvalError::NotConst),
            })
        }
        BuiltinFn::IsInf => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            map_unary_val(a, ret_ty, |v| match *v {
                ConstValue::F32(x) => Ok(ConstValue::Bool(x.is_infinite())),
                ConstValue::F64(x) => Ok(ConstValue::Bool(x.is_infinite())),
                _ => Err(EvalError::NotConst),
            })
        }
        BuiltinFn::FloatBitsToInt => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            map_unary_val(a, ret_ty, |v| match v {
                &ConstValue::F32(x) => Ok(ConstValue::I32(x.to_bits() as i32)),
                _ => Err(EvalError::NotConst),
            })
        }
        BuiltinFn::FloatBitsToUint => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            map_unary_val(a, ret_ty, |v| match v {
                &ConstValue::F32(x) => Ok(ConstValue::U32(x.to_bits())),
                _ => Err(EvalError::NotConst),
            })
        }
        BuiltinFn::IntBitsToFloat => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            map_unary_val(a, ret_ty, |v| match v {
                &ConstValue::I32(x) => {
                    Ok(ConstValue::F32(check_f32(f32::from_bits(x as u32), span)?))
                }
                _ => Err(EvalError::NotConst),
            })
        }
        BuiltinFn::UintBitsToFloat => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            map_unary_val(a, ret_ty, |v| match v {
                &ConstValue::U32(x) => Ok(ConstValue::F32(check_f32(f32::from_bits(x), span)?)),
                _ => Err(EvalError::NotConst),
            })
        }
        BuiltinFn::Fma => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            let b = it.next().ok_or(EvalError::NotConst)?;
            let c = it.next().ok_or(EvalError::NotConst)?;
            map_ternary_val(a, b, c, ret_ty, |x, y, z| match (x, y, z) {
                (&ConstValue::F32(u), &ConstValue::F32(v), &ConstValue::F32(w)) => {
                    Ok(ConstValue::F32(check_f32(u.mul_add(v, w), span)?))
                }
                (&ConstValue::F64(u), &ConstValue::F64(v), &ConstValue::F64(w)) => {
                    Ok(ConstValue::F64(check_f64(u.mul_add(v, w), span)?))
                }
                _ => Err(EvalError::NotConst),
            })
        }
        BuiltinFn::Ldexp => {
            let x = it.next().ok_or(EvalError::NotConst)?;
            let exp = it.next().ok_or(EvalError::NotConst)?;
            map_binary_val(x, exp, ret_ty, |vx, ve| match (vx, ve) {
                (&ConstValue::F32(v), &ConstValue::I32(e)) => {
                    if v == 0.0 {
                        return Ok(ConstValue::F32(v));
                    }
                    let res = scale_f64_pow2(f64::from(v), e) as f32;
                    Ok(ConstValue::F32(check_f32(res, span)?))
                }
                (&ConstValue::F64(v), &ConstValue::I32(e)) => {
                    if v == 0.0 {
                        return Ok(ConstValue::F64(v));
                    }
                    let res = scale_f64_pow2(v, e);
                    Ok(ConstValue::F64(check_f64(res, span)?))
                }
                _ => Err(EvalError::NotConst),
            })
        }
        _ => Err(EvalError::NotConst),
    }
}

fn scale_f64_pow2(mut v: f64, mut e: i32) -> f64 {
    if e > 2100 {
        return if v.is_sign_negative() {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    if e < -2100 {
        return 0.0_f64.copysign(v);
    }
    while e > 1023 {
        v *= 2.0_f64.powi(1023);
        e -= 1023;
    }
    while e < -1022 {
        v *= 2.0_f64.powi(-1022);
        e += 1022;
    }
    v * 2.0_f64.powi(e)
}

fn eval_builtin_pack(
    bfn: BuiltinFn,
    args: Vec<ConstValue>,
    ret_ty: TypeId,
    span: Span,
) -> Result<ConstValue, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::NotConst);
    }
    let arg = &args[0];
    match bfn {
        // WARN(spec-reading): packUnorm*/packSnorm* round half-integers with ties-to-even (round_ties_even) to match Naga runtime packing on SPIR-V/HLSL/MSL, GLSL 4.60 §8.4
        BuiltinFn::PackUnorm2x16 => {
            let v = as_f32_elems(arg, 2)?;
            let a = (v[0].clamp(0.0, 1.0) * 65535.0).round_ties_even() as u16;
            let b = (v[1].clamp(0.0, 1.0) * 65535.0).round_ties_even() as u16;
            Ok(ConstValue::U32(u32::from(a) | (u32::from(b) << 16)))
        }
        BuiltinFn::PackSnorm2x16 => {
            let v = as_f32_elems(arg, 2)?;
            let a = (v[0].clamp(-1.0, 1.0) * 32767.0).round_ties_even() as i16 as u16;
            let b = (v[1].clamp(-1.0, 1.0) * 32767.0).round_ties_even() as i16 as u16;
            Ok(ConstValue::U32(u32::from(a) | (u32::from(b) << 16)))
        }
        BuiltinFn::PackUnorm4x8 => {
            let v = as_f32_elems(arg, 4)?;
            let mut packed = 0u32;
            for (i, &c) in v.iter().enumerate() {
                let b = (c.clamp(0.0, 1.0) * 255.0).round_ties_even() as u8;
                packed |= u32::from(b) << (i * 8);
            }
            Ok(ConstValue::U32(packed))
        }
        BuiltinFn::PackSnorm4x8 => {
            let v = as_f32_elems(arg, 4)?;
            let mut packed = 0u32;
            for (i, &c) in v.iter().enumerate() {
                let b = (c.clamp(-1.0, 1.0) * 127.0).round_ties_even() as i8 as u8;
                packed |= u32::from(b) << (i * 8);
            }
            Ok(ConstValue::U32(packed))
        }
        BuiltinFn::UnpackUnorm2x16 => {
            let &ConstValue::U32(p) = arg else {
                return Err(EvalError::NotConst);
            };
            let a = (p & 0xFFFF) as f32 / 65535.0;
            let b = (p >> 16) as f32 / 65535.0;
            Ok(ConstValue::Composite {
                ty: ret_ty,
                elements: vec![ConstValue::F32(a), ConstValue::F32(b)],
            })
        }
        BuiltinFn::UnpackSnorm2x16 => {
            let &ConstValue::U32(p) = arg else {
                return Err(EvalError::NotConst);
            };
            let a = (f32::from((p & 0xFFFF) as u16 as i16) / 32767.0).clamp(-1.0, 1.0);
            let b = (f32::from((p >> 16) as u16 as i16) / 32767.0).clamp(-1.0, 1.0);
            Ok(ConstValue::Composite {
                ty: ret_ty,
                elements: vec![ConstValue::F32(a), ConstValue::F32(b)],
            })
        }
        BuiltinFn::UnpackUnorm4x8 => {
            let &ConstValue::U32(p) = arg else {
                return Err(EvalError::NotConst);
            };
            let elements = (0..4)
                .map(|i| ConstValue::F32(((p >> (i * 8)) & 0xFF) as f32 / 255.0))
                .collect();
            Ok(ConstValue::Composite {
                ty: ret_ty,
                elements,
            })
        }
        BuiltinFn::UnpackSnorm4x8 => {
            let &ConstValue::U32(p) = arg else {
                return Err(EvalError::NotConst);
            };
            let elements = (0..4)
                .map(|i| {
                    let s = ((p >> (i * 8)) & 0xFF) as u8 as i8;
                    ConstValue::F32((f32::from(s) / 127.0).clamp(-1.0, 1.0))
                })
                .collect();
            Ok(ConstValue::Composite {
                ty: ret_ty,
                elements,
            })
        }
        BuiltinFn::PackHalf2x16 => {
            let v = as_f32_elems(arg, 2)?;
            let a = f32_to_f16(v[0]);
            let b = f32_to_f16(v[1]);
            Ok(ConstValue::U32(u32::from(a) | (u32::from(b) << 16)))
        }
        BuiltinFn::UnpackHalf2x16 => {
            let &ConstValue::U32(p) = arg else {
                return Err(EvalError::NotConst);
            };
            let a = check_f32(f16_to_f32((p & 0xFFFF) as u16), span)?;
            let b = check_f32(f16_to_f32((p >> 16) as u16), span)?;
            Ok(ConstValue::Composite {
                ty: ret_ty,
                elements: vec![ConstValue::F32(a), ConstValue::F32(b)],
            })
        }
        BuiltinFn::PackDouble2x32 => {
            let ConstValue::Composite { elements, .. } = arg else {
                return Err(EvalError::NotConst);
            };
            if elements.len() != 2 {
                return Err(EvalError::NotConst);
            }
            let (&ConstValue::U32(lo), &ConstValue::U32(hi)) = (&elements[0], &elements[1]) else {
                return Err(EvalError::NotConst);
            };
            let bits = u64::from(lo) | (u64::from(hi) << 32);
            Ok(ConstValue::F64(check_f64(f64::from_bits(bits), span)?))
        }
        BuiltinFn::UnpackDouble2x32 => {
            let &ConstValue::F64(v) = arg else {
                return Err(EvalError::NotConst);
            };
            let bits = v.to_bits();
            Ok(ConstValue::Composite {
                ty: ret_ty,
                elements: vec![
                    ConstValue::U32(bits as u32),
                    ConstValue::U32((bits >> 32) as u32),
                ],
            })
        }
        _ => Err(EvalError::NotConst),
    }
}

fn as_f32_elems(val: &ConstValue, expected: usize) -> Result<Vec<f32>, EvalError> {
    let ConstValue::Composite { elements, .. } = val else {
        return Err(EvalError::NotConst);
    };
    if elements.len() != expected {
        return Err(EvalError::NotConst);
    }
    let mut out = Vec::with_capacity(expected);
    for e in elements {
        let &ConstValue::F32(v) = e else {
            return Err(EvalError::NotConst);
        };
        out.push(v);
    }
    Ok(out)
}

fn f32_to_f16(x: f32) -> u16 {
    let bits = x.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x007F_FFFF;
    let unbiased = exp - 127;
    if unbiased > 15 {
        return sign | 0x7C00;
    }
    if unbiased >= -14 {
        let h_exp = (unbiased + 15) as u32;
        let round_bit = 1u32 << 12;
        let rem = mant & ((1u32 << 13) - 1);
        let mut h_mant = mant >> 13;
        if rem > round_bit || (rem == round_bit && (h_mant & 1) != 0) {
            h_mant += 1;
        }
        if h_mant >= 0x400 {
            let next_exp = h_exp + 1;
            if next_exp >= 31 {
                return sign | 0x7C00;
            }
            return sign | ((next_exp as u16) << 10);
        }
        return sign | ((h_exp as u16) << 10) | (h_mant as u16);
    }
    if unbiased >= -24 {
        let shift = (-14 - unbiased) as u32 + 13;
        let full_mant = mant | 0x0080_0000;
        let round_bit = 1u32 << (shift - 1);
        let rem = full_mant & ((1u32 << shift) - 1);
        let mut h_mant = full_mant >> shift;
        if rem > round_bit || (rem == round_bit && (h_mant & 1) != 0) {
            h_mant += 1;
        }
        return sign | (h_mant as u16);
    }
    if unbiased == -25 && mant > 0 {
        return sign | 1;
    }
    sign
}

fn f16_to_f32(h: u16) -> f32 {
    let sign = u32::from(h & 0x8000) << 16;
    let exp = (h >> 10) & 0x1F;
    let mant = u32::from(h & 0x03FF);
    if exp == 0 {
        if mant == 0 {
            return f32::from_bits(sign);
        }
        let val = (mant as f32) * (1.0_f32 / 16_777_216.0_f32);
        return if sign != 0 { -val } else { val };
    }
    if exp == 31 {
        return f32::from_bits(sign | 0x7F80_0000 | (mant << 13));
    }
    let f_exp = (u32::from(exp) + (127 - 15)) << 23;
    f32::from_bits(sign | f_exp | (mant << 13))
}

fn float_scalar_kind(val: &ConstValue) -> Option<ScalarTy> {
    match val {
        ConstValue::F32(_) => Some(ScalarTy::F32),
        ConstValue::F64(_) => Some(ScalarTy::F64),
        ConstValue::Composite { elements, .. } => elements.first().and_then(float_scalar_kind),
        _ => None,
    }
}

fn wrap_float_vec(
    scalar: ScalarTy,
    vals: &[f64],
    is_vec: bool,
    ret_ty: TypeId,
    span: Span,
) -> Result<ConstValue, EvalError> {
    if !is_vec {
        let v = *vals.first().ok_or(EvalError::NotConst)?;
        return float_from_f64(scalar, v, span);
    }
    let mut elements = Vec::with_capacity(vals.len());
    for &v in vals {
        elements.push(float_from_f64(scalar, v, span)?);
    }
    Ok(ConstValue::Composite {
        ty: ret_ty,
        elements,
    })
}

fn eval_builtin_geometric(
    bfn: BuiltinFn,
    args: Vec<ConstValue>,
    ret_ty: TypeId,
    span: Span,
) -> Result<ConstValue, EvalError> {
    let mut it = args.into_iter();
    match bfn {
        BuiltinFn::Length => {
            let x = it.next().ok_or(EvalError::NotConst)?;
            let scalar = float_scalar_kind(&x).ok_or(EvalError::NotConst)?;
            let v = as_float_vec_f64(&x).ok_or(EvalError::NotConst)?;
            let sum: f64 = v.iter().map(|c| c * c).sum();
            float_from_f64(scalar, sum.sqrt(), span)
        }
        BuiltinFn::Distance => {
            let p0 = it.next().ok_or(EvalError::NotConst)?;
            let p1 = it.next().ok_or(EvalError::NotConst)?;
            let scalar = float_scalar_kind(&p0).ok_or(EvalError::NotConst)?;
            let v0 = as_float_vec_f64(&p0).ok_or(EvalError::NotConst)?;
            let v1 = as_float_vec_f64(&p1).ok_or(EvalError::NotConst)?;
            if v0.len() != v1.len() {
                return Err(EvalError::NotConst);
            }
            let sum: f64 = v0
                .iter()
                .zip(v1.iter())
                .map(|(a, b)| (a - b) * (a - b))
                .sum();
            float_from_f64(scalar, sum.sqrt(), span)
        }
        BuiltinFn::Dot => {
            let x = it.next().ok_or(EvalError::NotConst)?;
            let y = it.next().ok_or(EvalError::NotConst)?;
            let scalar = float_scalar_kind(&x).ok_or(EvalError::NotConst)?;
            let vx = as_float_vec_f64(&x).ok_or(EvalError::NotConst)?;
            let vy = as_float_vec_f64(&y).ok_or(EvalError::NotConst)?;
            if vx.len() != vy.len() {
                return Err(EvalError::NotConst);
            }
            let sum: f64 = vx.iter().zip(vy.iter()).map(|(a, b)| a * b).sum();
            float_from_f64(scalar, sum, span)
        }
        BuiltinFn::Cross => {
            let x = it.next().ok_or(EvalError::NotConst)?;
            let y = it.next().ok_or(EvalError::NotConst)?;
            let scalar = float_scalar_kind(&x).ok_or(EvalError::NotConst)?;
            let vx = as_float_vec_f64(&x).ok_or(EvalError::NotConst)?;
            let vy = as_float_vec_f64(&y).ok_or(EvalError::NotConst)?;
            if vx.len() != 3 || vy.len() != 3 {
                return Err(EvalError::NotConst);
            }
            let out = [
                vx[1] * vy[2] - vy[1] * vx[2],
                vx[2] * vy[0] - vy[2] * vx[0],
                vx[0] * vy[1] - vy[0] * vx[1],
            ];
            wrap_float_vec(scalar, &out, true, ret_ty, span)
        }
        BuiltinFn::Normalize => {
            let x = it.next().ok_or(EvalError::NotConst)?;
            let is_vec = matches!(x, ConstValue::Composite { .. });
            let scalar = float_scalar_kind(&x).ok_or(EvalError::NotConst)?;
            let vx = as_float_vec_f64(&x).ok_or(EvalError::NotConst)?;
            let len = vx.iter().map(|c| c * c).sum::<f64>().sqrt();
            let out: Vec<f64> = vx.iter().map(|c| c / len).collect();
            wrap_float_vec(scalar, &out, is_vec, ret_ty, span)
        }
        BuiltinFn::FaceForward => {
            let n = it.next().ok_or(EvalError::NotConst)?;
            let i = it.next().ok_or(EvalError::NotConst)?;
            let nref = it.next().ok_or(EvalError::NotConst)?;
            let is_vec = matches!(n, ConstValue::Composite { .. });
            let scalar = float_scalar_kind(&n).ok_or(EvalError::NotConst)?;
            let vn = as_float_vec_f64(&n).ok_or(EvalError::NotConst)?;
            let vi = as_float_vec_f64(&i).ok_or(EvalError::NotConst)?;
            let vr = as_float_vec_f64(&nref).ok_or(EvalError::NotConst)?;
            if vn.len() != vi.len() || vn.len() != vr.len() {
                return Err(EvalError::NotConst);
            }
            let d: f64 = vr.iter().zip(vi.iter()).map(|(a, b)| a * b).sum();
            let out: Vec<f64> = if d < 0.0 {
                vn
            } else {
                vn.into_iter().map(|c| -c).collect()
            };
            wrap_float_vec(scalar, &out, is_vec, ret_ty, span)
        }
        BuiltinFn::Reflect => {
            let i = it.next().ok_or(EvalError::NotConst)?;
            let n = it.next().ok_or(EvalError::NotConst)?;
            let is_vec = matches!(i, ConstValue::Composite { .. });
            let scalar = float_scalar_kind(&i).ok_or(EvalError::NotConst)?;
            let vi = as_float_vec_f64(&i).ok_or(EvalError::NotConst)?;
            let vn = as_float_vec_f64(&n).ok_or(EvalError::NotConst)?;
            if vi.len() != vn.len() {
                return Err(EvalError::NotConst);
            }
            let d: f64 = vn.iter().zip(vi.iter()).map(|(a, b)| a * b).sum();
            let out: Vec<f64> = vi
                .iter()
                .zip(vn.iter())
                .map(|(ic, nc)| ic - 2.0 * d * nc)
                .collect();
            wrap_float_vec(scalar, &out, is_vec, ret_ty, span)
        }
        BuiltinFn::Refract => {
            let i = it.next().ok_or(EvalError::NotConst)?;
            let n = it.next().ok_or(EvalError::NotConst)?;
            let eta_val = it.next().ok_or(EvalError::NotConst)?;
            let is_vec = matches!(i, ConstValue::Composite { .. });
            let scalar = float_scalar_kind(&i).ok_or(EvalError::NotConst)?;
            let vi = as_float_vec_f64(&i).ok_or(EvalError::NotConst)?;
            let vn = as_float_vec_f64(&n).ok_or(EvalError::NotConst)?;
            let eta = scalar_to_f64(&eta_val).ok_or(EvalError::NotConst)?;
            if vi.len() != vn.len() {
                return Err(EvalError::NotConst);
            }
            let d: f64 = vn.iter().zip(vi.iter()).map(|(a, b)| a * b).sum();
            let k = 1.0 - eta * eta * (1.0 - d * d);
            let out: Vec<f64> = if k < 0.0 {
                vec![0.0; vi.len()]
            } else {
                let s = eta * d + k.sqrt();
                vi.iter()
                    .zip(vn.iter())
                    .map(|(ic, nc)| eta * ic - s * nc)
                    .collect()
            };
            wrap_float_vec(scalar, &out, is_vec, ret_ty, span)
        }
        _ => Err(EvalError::NotConst),
    }
}

fn eval_builtin_matrix(
    types: &TypeArena,
    bfn: BuiltinFn,
    args: Vec<ConstValue>,
    ret_ty: TypeId,
    span: Span,
) -> Result<ConstValue, EvalError> {
    let mut it = args.into_iter();
    match bfn {
        BuiltinFn::MatrixCompMult => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            let b = it.next().ok_or(EvalError::NotConst)?;
            let (sa, ca, ra, ma) = as_matrix_f64(types, &a).ok_or(EvalError::NotConst)?;
            let (_, cb, rb, mb) = as_matrix_f64(types, &b).ok_or(EvalError::NotConst)?;
            if ca != cb || ra != rb {
                return Err(EvalError::NotConst);
            }
            let mut out = vec![vec![0.0_f64; ra]; ca];
            for col in 0..ca {
                for row in 0..ra {
                    out[col][row] = ma[col][row] * mb[col][row];
                }
            }
            build_matrix_from_f64(types, ret_ty, sa, &out, span)
        }
        BuiltinFn::OuterProduct => {
            let c_arg = it.next().ok_or(EvalError::NotConst)?;
            let r_arg = it.next().ok_or(EvalError::NotConst)?;
            let scalar = float_scalar_kind(&c_arg).ok_or(EvalError::NotConst)?;
            let vc = as_float_vec_f64(&c_arg).ok_or(EvalError::NotConst)?;
            let vr = as_float_vec_f64(&r_arg).ok_or(EvalError::NotConst)?;
            let rows = vc.len();
            let cols = vr.len();
            let mut out = vec![vec![0.0_f64; rows]; cols];
            for col in 0..cols {
                for row in 0..rows {
                    out[col][row] = vc[row] * vr[col];
                }
            }
            build_matrix_from_f64(types, ret_ty, scalar, &out, span)
        }
        BuiltinFn::Transpose => {
            let m = it.next().ok_or(EvalError::NotConst)?;
            let (scalar, c, r, data) = as_matrix_f64(types, &m).ok_or(EvalError::NotConst)?;
            let mut out = vec![vec![0.0_f64; c]; r];
            for col in 0..c {
                for row in 0..r {
                    out[row][col] = data[col][row];
                }
            }
            build_matrix_from_f64(types, ret_ty, scalar, &out, span)
        }
        BuiltinFn::Determinant => {
            let m = it.next().ok_or(EvalError::NotConst)?;
            let (scalar, c, r, data) = as_matrix_f64(types, &m).ok_or(EvalError::NotConst)?;
            if c != r {
                return Err(EvalError::NotConst);
            }
            let det = mat_det(&data);
            float_from_f64(scalar, det, span)
        }
        BuiltinFn::Inverse => {
            let m = it.next().ok_or(EvalError::NotConst)?;
            let (scalar, c, r, data) = as_matrix_f64(types, &m).ok_or(EvalError::NotConst)?;
            if c != r {
                return Err(EvalError::NotConst);
            }
            let det = mat_det(&data);
            if det == 0.0 || !det.is_finite() {
                return Err(EvalError::NonFinite(span));
            }
            let mut inv = vec![vec![0.0_f64; c]; c];
            for col in 0..c {
                for row in 0..c {
                    inv[col][row] = mat_cofactor(&data, row, col) / det;
                }
            }
            build_matrix_from_f64(types, ret_ty, scalar, &inv, span)
        }
        _ => Err(EvalError::NotConst),
    }
}

fn mat_det(m: &[Vec<f64>]) -> f64 {
    let n = m.len();
    match n {
        1 => m[0][0],
        2 => m[0][0] * m[1][1] - m[1][0] * m[0][1],
        3 | 4 => {
            let mut sum = 0.0;
            for row in 0..n {
                sum += m[0][row] * mat_cofactor(m, 0, row);
            }
            sum
        }
        _ => 0.0,
    }
}

fn mat_cofactor(m: &[Vec<f64>], skip_col: usize, skip_row: usize) -> f64 {
    let n = m.len();
    let mut sub = Vec::with_capacity(n - 1);
    for (c, col) in m.iter().enumerate() {
        if c == skip_col {
            continue;
        }
        let mut sub_col = Vec::with_capacity(n - 1);
        for (r, &v) in col.iter().enumerate() {
            if r != skip_row {
                sub_col.push(v);
            }
        }
        sub.push(sub_col);
    }
    let minor = mat_det(&sub);
    if (skip_col + skip_row).is_multiple_of(2) {
        minor
    } else {
        -minor
    }
}

fn eval_builtin_relational(
    bfn: BuiltinFn,
    args: Vec<ConstValue>,
    ret_ty: TypeId,
) -> Result<ConstValue, EvalError> {
    let mut it = args.into_iter();
    match bfn {
        BuiltinFn::Any => {
            let ConstValue::Composite { elements, .. } = it.next().ok_or(EvalError::NotConst)?
            else {
                return Err(EvalError::NotConst);
            };
            let mut res = false;
            for e in elements {
                let ConstValue::Bool(b) = e else {
                    return Err(EvalError::NotConst);
                };
                res |= b;
            }
            Ok(ConstValue::Bool(res))
        }
        BuiltinFn::All => {
            let ConstValue::Composite { elements, .. } = it.next().ok_or(EvalError::NotConst)?
            else {
                return Err(EvalError::NotConst);
            };
            let mut res = true;
            for e in elements {
                let ConstValue::Bool(b) = e else {
                    return Err(EvalError::NotConst);
                };
                res &= b;
            }
            Ok(ConstValue::Bool(res))
        }
        BuiltinFn::Not => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            map_unary_val(a, ret_ty, |v| match v {
                &ConstValue::Bool(b) => Ok(ConstValue::Bool(!b)),
                _ => Err(EvalError::NotConst),
            })
        }
        BuiltinFn::Equal => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            let b = it.next().ok_or(EvalError::NotConst)?;
            map_binary_val(a, b, ret_ty, |x, y| Ok(ConstValue::Bool(const_eq(x, y))))
        }
        BuiltinFn::NotEqual => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            let b = it.next().ok_or(EvalError::NotConst)?;
            map_binary_val(a, b, ret_ty, |x, y| Ok(ConstValue::Bool(!const_eq(x, y))))
        }
        BuiltinFn::LessThan
        | BuiltinFn::LessThanEqual
        | BuiltinFn::GreaterThan
        | BuiltinFn::GreaterThanEqual => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            let b = it.next().ok_or(EvalError::NotConst)?;
            let op = match bfn {
                BuiltinFn::LessThan => BinaryOp::Lt,
                BuiltinFn::LessThanEqual => BinaryOp::Le,
                BuiltinFn::GreaterThan => BinaryOp::Gt,
                BuiltinFn::GreaterThanEqual => BinaryOp::Ge,
                _ => return Err(EvalError::NotConst),
            };
            map_binary_val(a, b, ret_ty, |x, y| {
                compare_scalars(op, x, y).map(ConstValue::Bool)
            })
        }
        _ => Err(EvalError::NotConst),
    }
}

fn eval_builtin_integer(
    bfn: BuiltinFn,
    args: Vec<ConstValue>,
    ret_ty: TypeId,
) -> Result<ConstValue, EvalError> {
    let mut it = args.into_iter();
    match bfn {
        BuiltinFn::BitfieldExtract => {
            let val = it.next().ok_or(EvalError::NotConst)?;
            let ConstValue::I32(offset) = it.next().ok_or(EvalError::NotConst)? else {
                return Err(EvalError::NotConst);
            };
            let ConstValue::I32(bits) = it.next().ok_or(EvalError::NotConst)? else {
                return Err(EvalError::NotConst);
            };
            if bits == 0 {
                return map_unary_val(val, ret_ty, |v| match v {
                    ConstValue::I32(_) => Ok(ConstValue::I32(0)),
                    ConstValue::U32(_) => Ok(ConstValue::U32(0)),
                    _ => Err(EvalError::NotConst),
                });
            }
            if offset < 0 || bits < 0 || offset.saturating_add(bits) > 32 {
                return Err(EvalError::NotConst);
            }
            let off = offset as u32;
            let b = bits as u32;
            map_unary_val(val, ret_ty, |v| match *v {
                ConstValue::U32(x) => {
                    if b == 32 {
                        Ok(ConstValue::U32(x))
                    } else {
                        Ok(ConstValue::U32((x >> off) & ((1u32 << b) - 1)))
                    }
                }
                ConstValue::I32(x) => {
                    if b == 32 {
                        Ok(ConstValue::I32(x))
                    } else {
                        let left = 32 - off - b;
                        let right = 32 - b;
                        Ok(ConstValue::I32((x.wrapping_shl(left)) >> right))
                    }
                }
                _ => Err(EvalError::NotConst),
            })
        }
        BuiltinFn::BitfieldInsert => {
            let base = it.next().ok_or(EvalError::NotConst)?;
            let insert = it.next().ok_or(EvalError::NotConst)?;
            let ConstValue::I32(offset) = it.next().ok_or(EvalError::NotConst)? else {
                return Err(EvalError::NotConst);
            };
            let ConstValue::I32(bits) = it.next().ok_or(EvalError::NotConst)? else {
                return Err(EvalError::NotConst);
            };
            if bits == 0 {
                return Ok(base);
            }
            if offset < 0 || bits < 0 || offset.saturating_add(bits) > 32 {
                return Err(EvalError::NotConst);
            }
            let off = offset as u32;
            let b = bits as u32;
            map_binary_val(base, insert, ret_ty, |vb, vi| match (vb, vi) {
                (&ConstValue::U32(x), &ConstValue::U32(y)) => {
                    if b == 32 {
                        Ok(ConstValue::U32(y))
                    } else {
                        let mask = ((1u32 << b) - 1) << off;
                        Ok(ConstValue::U32((x & !mask) | ((y << off) & mask)))
                    }
                }
                (&ConstValue::I32(x), &ConstValue::I32(y)) => {
                    if b == 32 {
                        Ok(ConstValue::I32(y))
                    } else {
                        let mask = ((1u32 << b) - 1) << off;
                        let res = ((x as u32) & !mask) | (((y as u32) << off) & mask);
                        Ok(ConstValue::I32(res as i32))
                    }
                }
                _ => Err(EvalError::NotConst),
            })
        }
        BuiltinFn::BitfieldReverse => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            map_unary_val(a, ret_ty, |v| match *v {
                ConstValue::I32(x) => Ok(ConstValue::I32(x.reverse_bits())),
                ConstValue::U32(x) => Ok(ConstValue::U32(x.reverse_bits())),
                _ => Err(EvalError::NotConst),
            })
        }
        BuiltinFn::BitCount => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            map_unary_val(a, ret_ty, |v| match *v {
                ConstValue::I32(x) => Ok(ConstValue::I32(x.count_ones() as i32)),
                ConstValue::U32(x) => Ok(ConstValue::I32(x.count_ones() as i32)),
                _ => Err(EvalError::NotConst),
            })
        }
        BuiltinFn::FindLSB => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            map_unary_val(a, ret_ty, |v| match *v {
                ConstValue::I32(x) => Ok(ConstValue::I32(if x == 0 {
                    -1
                } else {
                    x.trailing_zeros() as i32
                })),
                ConstValue::U32(x) => Ok(ConstValue::I32(if x == 0 {
                    -1
                } else {
                    x.trailing_zeros() as i32
                })),
                _ => Err(EvalError::NotConst),
            })
        }
        BuiltinFn::FindMSB => {
            let a = it.next().ok_or(EvalError::NotConst)?;
            map_unary_val(a, ret_ty, |v| match *v {
                ConstValue::U32(x) => Ok(ConstValue::I32(if x == 0 {
                    -1
                } else {
                    31 - x.leading_zeros() as i32
                })),
                // GLSL §8.8: negative signed values report the most significant zero bit.
                ConstValue::I32(x) => Ok(ConstValue::I32(if x == 0 || x == -1 {
                    -1
                } else if x > 0 {
                    31 - x.leading_zeros() as i32
                } else {
                    31 - (!x).leading_zeros() as i32
                })),
                _ => Err(EvalError::NotConst),
            })
        }
        _ => Err(EvalError::NotConst),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sym::GlslLimit;
    use crate::test_util::empty_stage;
    use crate::types::{StructDef, StructFieldTy};

    struct Harness {
        types: TypeArena,
        symbols: SymbolArena,
        exprs: Arena<HirExpr>,
        limits: Limits,
        compute_layout: Option<ComputeLayout>,
        ty_bool: TypeId,
        ty_i32: TypeId,
        ty_u32: TypeId,
        ty_f32: TypeId,
        ty_f64: TypeId,
        ty_vec2: TypeId,
        ty_vec3: TypeId,
        ty_vec4: TypeId,
        ty_ivec2: TypeId,
        ty_ivec3: TypeId,
        ty_uvec2: TypeId,
        ty_bvec3: TypeId,
        ty_mat2: TypeId,
        ty_mat3: TypeId,
    }

    impl Harness {
        fn new() -> Self {
            let mut types = TypeArena::new();
            let ty_bool = types.scalar(ScalarTy::Bool);
            let ty_i32 = types.scalar(ScalarTy::I32);
            let ty_u32 = types.scalar(ScalarTy::U32);
            let ty_f32 = types.scalar(ScalarTy::F32);
            let ty_f64 = types.scalar(ScalarTy::F64);
            let ty_vec2 = types.vec(ScalarTy::F32, VecSize::Two);
            let ty_vec3 = types.vec(ScalarTy::F32, VecSize::Three);
            let ty_vec4 = types.vec(ScalarTy::F32, VecSize::Four);
            let ty_ivec2 = types.vec(ScalarTy::I32, VecSize::Two);
            let ty_ivec3 = types.vec(ScalarTy::I32, VecSize::Three);
            let ty_uvec2 = types.vec(ScalarTy::U32, VecSize::Two);
            let ty_bvec3 = types.vec(ScalarTy::Bool, VecSize::Three);
            let ty_mat2 = types.mat(ScalarTy::F32, VecSize::Two, VecSize::Two);
            let ty_mat3 = types.mat(ScalarTy::F32, VecSize::Three, VecSize::Three);
            Self {
                types,
                symbols: SymbolArena::default(),
                exprs: Arena::new(),
                limits: Limits::default(),
                compute_layout: None,
                ty_bool,
                ty_i32,
                ty_u32,
                ty_f32,
                ty_f64,
                ty_vec2,
                ty_vec3,
                ty_vec4,
                ty_ivec2,
                ty_ivec3,
                ty_uvec2,
                ty_bvec3,
                ty_mat2,
                ty_mat3,
            }
        }

        fn expr(&mut self, kind: HirExprKind, ty: TypeId) -> HirExprId {
            self.exprs.alloc(HirExpr {
                kind,
                ty,
                span: Span::new(0, 1),
            })
        }

        fn sym(&mut self, name: &str, ty: TypeId, kind: SymbolKind) -> SymbolId {
            self.symbols
                .symbols
                .alloc(Symbol::new(name, ty, kind, Span::new(0, 1)))
        }

        fn ctx(&self, allow_fallback: bool) -> ConstEvalCtx<'_> {
            ConstEvalCtx {
                types: &self.types,
                symbols: &self.symbols,
                exprs: &self.exprs,
                limits: &self.limits,
                allow_non_finite_fallback: allow_fallback,
                source_map: None,
                stage: StageKind::Fragment,
                compute_layout: self.compute_layout,
            }
        }

        fn eval(&self, id: HirExprId, allow_fallback: bool) -> (Option<ConstValue>, DiagnosticBag) {
            let ctx = self.ctx(allow_fallback);
            let mut diags = DiagnosticBag::new(self.limits.max_diagnostics);
            let res = eval_hir_const(id, &ctx, &mut diags);
            (res, diags)
        }

        fn eval_i32(&self, id: HirExprId, allow_fallback: bool) -> (Option<i32>, DiagnosticBag) {
            let (val, diags) = self.eval(id, allow_fallback);
            (val.as_ref().and_then(const_value_to_i32), diags)
        }

        fn eval_u32(&self, id: HirExprId, allow_fallback: bool) -> (Option<u32>, DiagnosticBag) {
            let ctx = self.ctx(allow_fallback);
            let mut diags = DiagnosticBag::new(self.limits.max_diagnostics);
            let res = eval_hir_const_u32(id, &ctx, &mut diags);
            (res, diags)
        }

        fn stage(&self) -> TypedStage {
            let mut s = empty_stage(StageKind::Fragment);
            s.types = self.types.clone();
            s.symbols = self.symbols.clone();
            s.exprs = self.exprs.clone();
            s.compute_layout = self.compute_layout;
            s
        }
    }

    #[test]
    fn wrapping_left_shift_and_signed_right_shift() {
        let mut h = Harness::new();
        let one = h.expr(HirExprKind::Const(ConstValue::I32(1)), h.ty_i32);
        let s31 = h.expr(HirExprKind::Const(ConstValue::I32(31)), h.ty_i32);
        let shl31 = h.expr(
            HirExprKind::Binary {
                op: BinaryOp::Shl,
                lhs: one,
                rhs: s31,
            },
            h.ty_i32,
        );
        let (val, diags) = h.eval_i32(shl31, false);
        assert_eq!(val, Some(i32::MIN));
        assert!(diags.is_empty());

        let hi = h.expr(HirExprKind::Const(ConstValue::U32(0x8000_0000)), h.ty_u32);
        let u1 = h.expr(HirExprKind::Const(ConstValue::I32(1)), h.ty_i32);
        let shl_wrap = h.expr(
            HirExprKind::Binary {
                op: BinaryOp::Shl,
                lhs: hi,
                rhs: u1,
            },
            h.ty_u32,
        );
        let (val, diags) = h.eval(shl_wrap, false);
        assert_eq!(val, Some(ConstValue::U32(0)));
        assert!(diags.is_empty());

        let neg8 = h.expr(HirExprKind::Const(ConstValue::I32(-8)), h.ty_i32);
        let u1_rhs = h.expr(HirExprKind::Const(ConstValue::U32(1)), h.ty_u32);
        let shr = h.expr(
            HirExprKind::Binary {
                op: BinaryOp::Shr,
                lhs: neg8,
                rhs: u1_rhs,
            },
            h.ty_i32,
        );
        assert_eq!(h.eval_i32(shr, false).0, Some(-4));

        let s32 = h.expr(HirExprKind::Const(ConstValue::I32(32)), h.ty_i32);
        let bad_shift = h.expr(
            HirExprKind::Binary {
                op: BinaryOp::Shl,
                lhs: one,
                rhs: s32,
            },
            h.ty_i32,
        );
        assert_eq!(h.eval_i32(bad_shift, false).0, None);
    }

    #[test]
    fn non_finite_float_strict_vs_fallback() {
        let mut h = Harness::new();
        let neg1 = h.expr(HirExprKind::Const(ConstValue::F32(-1.0)), h.ty_f32);
        let zero = h.expr(HirExprKind::Const(ConstValue::F32(0.0)), h.ty_f32);
        let div0 = h.expr(
            HirExprKind::Binary {
                op: BinaryOp::Div,
                lhs: neg1,
                rhs: zero,
            },
            h.ty_f32,
        );
        let (val_fb, diags_fb) = h.eval(div0, true);
        assert_eq!(val_fb, None);
        assert!(diags_fb.is_empty());

        let (val_strict, diags_strict) = h.eval(div0, false);
        assert_eq!(val_strict, None);
        assert_eq!(diags_strict.as_slice().len(), 1);
        assert_eq!(
            diags_strict.as_slice()[0].code,
            DiagCode::NonFiniteConstExpr
        );

        let sqrt_neg = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Sqrt),
                args: vec![neg1],
            },
            h.ty_f32,
        );
        let (v1, d1) = h.eval(sqrt_neg, true);
        assert_eq!(v1, None);
        assert!(d1.is_empty());

        let (v2, d2) = h.eval(sqrt_neg, false);
        assert_eq!(v2, None);
        assert_eq!(d2.as_slice()[0].code, DiagCode::NonFiniteConstExpr);
    }

    #[test]
    fn integer_div_by_zero_and_min_div_neg_one() {
        let mut h = Harness::new();
        let one = h.expr(HirExprKind::Const(ConstValue::I32(1)), h.ty_i32);
        let zero = h.expr(HirExprKind::Const(ConstValue::I32(0)), h.ty_i32);
        let div0 = h.expr(
            HirExprKind::Binary {
                op: BinaryOp::Div,
                lhs: one,
                rhs: zero,
            },
            h.ty_i32,
        );
        let (v_strict, d_strict) = h.eval_i32(div0, false);
        assert_eq!(v_strict, None);
        assert_eq!(d_strict.as_slice()[0].code, DiagCode::DivisionByZero);

        let (v_fb, d_fb) = h.eval_i32(div0, true);
        assert_eq!(v_fb, None);
        assert!(d_fb.is_empty());

        let min = h.expr(HirExprKind::Const(ConstValue::I32(i32::MIN)), h.ty_i32);
        let neg1 = h.expr(HirExprKind::Const(ConstValue::I32(-1)), h.ty_i32);
        let min_div = h.expr(
            HirExprKind::Binary {
                op: BinaryOp::Div,
                lhs: min,
                rhs: neg1,
            },
            h.ty_i32,
        );
        assert_eq!(h.eval_i32(min_div, false).0, Some(i32::MIN));
    }

    #[test]
    fn short_circuit_skips_untaken_div_by_zero() {
        let mut h = Harness::new();
        let t = h.expr(HirExprKind::Const(ConstValue::Bool(true)), h.ty_bool);
        let f = h.expr(HirExprKind::Const(ConstValue::Bool(false)), h.ty_bool);
        let two = h.expr(HirExprKind::Const(ConstValue::F32(2.0)), h.ty_f32);
        let zero = h.expr(HirExprKind::Const(ConstValue::F32(0.0)), h.ty_f32);
        let bad = h.expr(
            HirExprKind::Binary {
                op: BinaryOp::Div,
                lhs: two,
                rhs: zero,
            },
            h.ty_f32,
        );
        let tern = h.expr(
            HirExprKind::Ternary {
                cond: t,
                then_expr: two,
                else_expr: bad,
            },
            h.ty_f32,
        );
        let (val, diags) = h.eval(tern, false);
        assert_eq!(val, Some(ConstValue::F32(2.0)));
        assert!(diags.is_empty());

        let izero = h.expr(HirExprKind::Const(ConstValue::I32(0)), h.ty_i32);
        let ibad = h.expr(
            HirExprKind::Binary {
                op: BinaryOp::Div,
                lhs: izero,
                rhs: izero,
            },
            h.ty_i32,
        );
        let icmp = h.expr(
            HirExprKind::Binary {
                op: BinaryOp::Eq,
                lhs: ibad,
                rhs: izero,
            },
            h.ty_bool,
        );
        let and_sc = h.expr(
            HirExprKind::Binary {
                op: BinaryOp::LogAnd,
                lhs: f,
                rhs: icmp,
            },
            h.ty_bool,
        );
        let (val, diags) = h.eval(and_sc, false);
        assert_eq!(val, Some(ConstValue::Bool(false)));
        assert!(diags.is_empty());
    }

    #[test]
    fn sized_array_length_on_non_const_buffer_member_is_const() {
        let mut h = Harness::new();
        let arr64 = h.types.intern(Type::Array {
            elem: h.ty_u32,
            size: ArraySize::Constant(64),
            stride: Some(4),
        });
        let dyn_arr = h.types.intern(Type::Array {
            elem: h.ty_u32,
            size: ArraySize::Runtime,
            stride: Some(4),
        });
        let buf_sym = h.sym(
            "pl_data",
            arr64,
            SymbolKind::StorageBlockMember {
                block: SymbolId::from_raw(99),
                field_index: 1,
            },
        );
        let dyn_sym = h.sym(
            "dyn_data",
            dyn_arr,
            SymbolKind::StorageBlockMember {
                block: SymbolId::from_raw(99),
                field_index: 2,
            },
        );
        let buf_ref = h.expr(HirExprKind::Symbol(buf_sym), arr64);
        let len_expr = h.expr(HirExprKind::RuntimeArrayLength { array: buf_ref }, h.ty_i32);
        assert_eq!(h.eval_i32(len_expr, false).0, Some(64));

        let dyn_ref = h.expr(HirExprKind::Symbol(dyn_sym), dyn_arr);
        let dyn_len = h.expr(HirExprKind::RuntimeArrayLength { array: dyn_ref }, h.ty_i32);
        let (v, d) = h.eval_i32(dyn_len, false);
        assert_eq!(v, None);
        assert!(d.is_empty());
    }

    #[test]
    fn const_symbols_and_builtins_and_non_const_locals() {
        let mut h = Harness::new();
        let local_const = h.sym("n", h.ty_i32, SymbolKind::Const(ConstValue::I32(5)));
        let non_const = h.sym("k", h.ty_f32, SymbolKind::UniformLoose);
        let max_wg = h.sym(
            "gl_MaxComputeWorkGroupSize",
            h.ty_ivec3,
            SymbolKind::Builtin(BuiltinVar::Limit(GlslLimit::MaxComputeWorkGroupSize)),
        );
        h.symbols.symbols.get_mut(max_wg).const_init = Some(ConstValue::Composite {
            ty: h.ty_ivec3,
            elements: vec![
                ConstValue::I32(256),
                ConstValue::I32(128),
                ConstValue::I32(32),
            ],
        });
        let uninit_max = h.sym(
            "gl_MaxDrawBuffers",
            h.ty_i32,
            SymbolKind::Builtin(BuiltinVar::Limit(GlslLimit::MaxDrawBuffers)),
        );

        let n_ref = h.expr(HirExprKind::Symbol(local_const), h.ty_i32);
        assert_eq!(h.eval_i32(n_ref, false).0, Some(5));

        let k_ref = h.expr(HirExprKind::Symbol(non_const), h.ty_f32);
        let (kv, kd) = h.eval(k_ref, false);
        assert_eq!(kv, None);
        assert!(kd.is_empty());

        let wg_ref = h.expr(HirExprKind::Symbol(max_wg), h.ty_ivec3);
        let wg_x = h.expr(
            HirExprKind::Swizzle {
                base: wg_ref,
                indices: [0, 0, 0, 0],
                len: 1,
            },
            h.ty_i32,
        );
        assert_eq!(h.eval_i32(wg_x, false).0, Some(256));

        // Synthetic built-in limit constant without const_init surfaces InternalError instead of silently duplicating catalog values.
        let uninit_ref = h.expr(HirExprKind::Symbol(uninit_max), h.ty_i32);
        let (uv, ud) = h.eval(uninit_ref, false);
        assert_eq!(uv, None);
        assert_eq!(ud.as_slice().len(), 1);
        assert_eq!(ud.as_slice()[0].code, DiagCode::InternalError);
        assert_eq!(ud.as_slice()[0].span, Some(Span::new(0, 1)));
    }

    #[test]
    fn swizzles_struct_fields_and_array_index() {
        let mut h = Harness::new();
        let s_ty = h.types.intern(Type::Struct(StructDef {
            name: Some("S".to_owned()),
            fields: vec![
                StructFieldTy::plain("a", h.ty_f32),
                StructFieldTy::plain("b", h.ty_i32),
            ],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));
        let f1 = h.expr(HirExprKind::Const(ConstValue::F32(1.5)), h.ty_f32);
        let i7 = h.expr(HirExprKind::Const(ConstValue::I32(7)), h.ty_i32);
        let s_val = h.expr(
            HirExprKind::Compose {
                ty: s_ty,
                components: vec![f1, i7],
            },
            s_ty,
        );
        let field_b = h.expr(
            HirExprKind::Field {
                base: s_val,
                field_index: 1,
            },
            h.ty_i32,
        );
        assert_eq!(h.eval_i32(field_b, false).0, Some(7));

        let scalar_swiz = h.expr(
            HirExprKind::Swizzle {
                base: f1,
                indices: [0, 0, 0, 0],
                len: 3,
            },
            h.ty_vec3,
        );
        assert_eq!(
            h.eval(scalar_swiz, false).0,
            Some(ConstValue::Composite {
                ty: h.ty_vec3,
                elements: vec![
                    ConstValue::F32(1.5),
                    ConstValue::F32(1.5),
                    ConstValue::F32(1.5),
                ],
            })
        );
    }

    #[test]
    fn matrix_ctor_mul_transpose_det_and_inverse() {
        let mut h = Harness::new();
        let c0 = h.expr(HirExprKind::Const(ConstValue::F32(4.0)), h.ty_f32);
        let c1 = h.expr(HirExprKind::Const(ConstValue::F32(2.0)), h.ty_f32);
        let c2 = h.expr(HirExprKind::Const(ConstValue::F32(7.0)), h.ty_f32);
        let c3 = h.expr(HirExprKind::Const(ConstValue::F32(6.0)), h.ty_f32);
        let v4 = h.expr(
            HirExprKind::Compose {
                ty: h.ty_vec4,
                components: vec![c0, c1, c2, c3],
            },
            h.ty_vec4,
        );
        let m = h.expr(
            HirExprKind::Call {
                target: CallTarget::TypeCtor(h.ty_mat2),
                args: vec![v4],
            },
            h.ty_mat2,
        );
        let det = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Determinant),
                args: vec![m],
            },
            h.ty_f32,
        );
        assert_eq!(h.eval(det, false).0, Some(ConstValue::F32(10.0)));

        let inv = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Inverse),
                args: vec![m],
            },
            h.ty_mat2,
        );
        let prod = h.expr(
            HirExprKind::Binary {
                op: BinaryOp::Mul,
                lhs: m,
                rhs: inv,
            },
            h.ty_mat2,
        );
        let (res, diags) = h.eval(prod, false);
        assert!(diags.is_empty());
        let Some((_, 2, 2, data)) = res.as_ref().and_then(|v| as_matrix_f64(&h.types, v)) else {
            panic!("expected 2x2 matrix");
        };
        assert!((data[0][0] - 1.0).abs() < 1e-5);
        assert!(data[0][1].abs() < 1e-5);
        assert!(data[1][0].abs() < 1e-5);
        assert!((data[1][1] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn common_math_pack_and_bitfield_builtins() {
        let mut h = Harness::new();
        let zero = h.expr(HirExprKind::Const(ConstValue::F32(0.0)), h.ty_f32);
        let sign0 = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Sign),
                args: vec![zero],
            },
            h.ty_f32,
        );
        assert_eq!(h.eval(sign0, false).0, Some(ConstValue::F32(0.0)));

        let neg_quarter = h.expr(HirExprKind::Const(ConstValue::F32(-0.25)), h.ty_f32);
        let fr = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Fract),
                args: vec![neg_quarter],
            },
            h.ty_f32,
        );
        assert_eq!(h.eval(fr, false).0, Some(ConstValue::F32(0.75)));

        let neg1 = h.expr(HirExprKind::Const(ConstValue::F32(-1.0)), h.ty_f32);
        let three = h.expr(HirExprKind::Const(ConstValue::F32(3.0)), h.ty_f32);
        let m = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Mod),
                args: vec![neg1, three],
            },
            h.ty_f32,
        );
        assert_eq!(h.eval(m, false).0, Some(ConstValue::F32(2.0)));

        let neg2 = h.expr(HirExprKind::Const(ConstValue::I32(-2)), h.ty_i32);
        let msb_neg2 = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::FindMSB),
                args: vec![neg2],
            },
            h.ty_i32,
        );
        assert_eq!(h.eval_i32(msb_neg2, false).0, Some(0));

        let im1 = h.expr(HirExprKind::Const(ConstValue::I32(-1)), h.ty_i32);
        let msb_neg1 = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::FindMSB),
                args: vec![im1],
            },
            h.ty_i32,
        );
        assert_eq!(h.eval_i32(msb_neg1, false).0, Some(-1));

        let p0 = h.expr(HirExprKind::Const(ConstValue::F32(1.0)), h.ty_f32);
        let p1 = h.expr(HirExprKind::Const(ConstValue::F32(-2.0)), h.ty_f32);
        let v2 = h.expr(
            HirExprKind::Compose {
                ty: h.ty_vec2,
                components: vec![p0, p1],
            },
            h.ty_vec2,
        );
        let packed = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::PackHalf2x16),
                args: vec![v2],
            },
            h.ty_u32,
        );
        let unpacked = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::UnpackHalf2x16),
                args: vec![packed],
            },
            h.ty_vec2,
        );
        assert_eq!(
            h.eval(unpacked, false).0,
            Some(ConstValue::Composite {
                ty: h.ty_vec2,
                elements: vec![ConstValue::F32(1.0), ConstValue::F32(-2.0)],
            })
        );
    }

    #[test]
    fn step_cap_and_depth_cap_emit_limit_exceeded() {
        let mut h = Harness::new();
        h.limits.max_eval_steps = 4;
        let one = h.expr(HirExprKind::Const(ConstValue::I32(1)), h.ty_i32);
        let mut acc = one;
        for _ in 0..10 {
            acc = h.expr(
                HirExprKind::Binary {
                    op: BinaryOp::Add,
                    lhs: acc,
                    rhs: one,
                },
                h.ty_i32,
            );
        }
        let (val, diags) = h.eval_i32(acc, true);
        assert_eq!(val, None);
        assert_eq!(diags.as_slice().len(), 1);
        assert_eq!(diags.as_slice()[0].code, DiagCode::ConstEvalLimitExceeded);
    }

    #[test]
    fn i32_and_u32_range_conversions() {
        let mut h = Harness::new();
        let neg1 = h.expr(HirExprKind::Const(ConstValue::I32(-1)), h.ty_i32);
        let umax = h.expr(HirExprKind::Const(ConstValue::U32(u32::MAX)), h.ty_u32);
        let imax_u = h.expr(
            HirExprKind::Const(ConstValue::U32(i32::MAX as u32)),
            h.ty_u32,
        );
        assert_eq!(h.eval_i32(neg1, false).0, Some(-1));
        assert_eq!(h.eval_u32(neg1, false).0, None);
        assert_eq!(h.eval_u32(umax, false).0, Some(u32::MAX));
        assert_eq!(h.eval_i32(umax, false).0, None);
        assert_eq!(h.eval_i32(imax_u, false).0, Some(i32::MAX));
        assert_eq!(h.eval_u32(imax_u, false).0, Some(i32::MAX as u32));
    }

    #[test]
    fn coercions_relational_doubles_mat3_and_user_calls() {
        let mut h = Harness::new();
        let i2 = h.expr(HirExprKind::Const(ConstValue::I32(2)), h.ty_i32);
        let splat = h.expr(
            HirExprKind::Coerce {
                expr: i2,
                kind: Coercion::ScalarSplat(VecSize::Two),
            },
            h.ty_ivec2,
        );
        let to_f = h.expr(
            HirExprKind::Coerce {
                expr: splat,
                kind: Coercion::IntToFloat,
            },
            h.ty_vec2,
        );
        let widened = h.expr(
            HirExprKind::Coerce {
                expr: to_f,
                kind: Coercion::WidenToVec4,
            },
            h.ty_vec4,
        );
        assert_eq!(
            h.eval(widened, false).0,
            Some(ConstValue::Composite {
                ty: h.ty_vec4,
                elements: vec![
                    ConstValue::F32(2.0),
                    ConstValue::F32(2.0),
                    ConstValue::F32(0.0),
                    ConstValue::F32(1.0),
                ],
            })
        );

        let a0 = h.expr(HirExprKind::Const(ConstValue::I32(1)), h.ty_i32);
        let a1 = h.expr(HirExprKind::Const(ConstValue::I32(5)), h.ty_i32);
        let a2 = h.expr(HirExprKind::Const(ConstValue::I32(3)), h.ty_i32);
        let va = h.expr(
            HirExprKind::Compose {
                ty: h.ty_ivec3,
                components: vec![a0, a1, a2],
            },
            h.ty_ivec3,
        );
        let b0 = h.expr(HirExprKind::Const(ConstValue::I32(2)), h.ty_i32);
        let b1 = h.expr(HirExprKind::Const(ConstValue::I32(5)), h.ty_i32);
        let b2 = h.expr(HirExprKind::Const(ConstValue::I32(1)), h.ty_i32);
        let vb = h.expr(
            HirExprKind::Compose {
                ty: h.ty_ivec3,
                components: vec![b0, b1, b2],
            },
            h.ty_ivec3,
        );
        let ge = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::GreaterThanEqual),
                args: vec![va, vb],
            },
            h.ty_bvec3,
        );
        assert_eq!(
            h.eval(ge, false).0,
            Some(ConstValue::Composite {
                ty: h.ty_bvec3,
                elements: vec![
                    ConstValue::Bool(false),
                    ConstValue::Bool(true),
                    ConstValue::Bool(true),
                ],
            })
        );
        let any_ge = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Any),
                args: vec![ge],
            },
            h.ty_bool,
        );
        assert_eq!(h.eval(any_ge, false).0, Some(ConstValue::Bool(true)));

        let dval = h.expr(HirExprKind::Const(ConstValue::F64(3.25)), h.ty_f64);
        let unpacked = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::UnpackDouble2x32),
                args: vec![dval],
            },
            h.ty_uvec2,
        );
        let repacked = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::PackDouble2x32),
                args: vec![unpacked],
            },
            h.ty_f64,
        );
        assert_eq!(h.eval(repacked, false).0, Some(ConstValue::F64(3.25)));

        let f2 = h.expr(HirExprKind::Const(ConstValue::F32(2.0)), h.ty_f32);
        let m2_diag = h.expr(
            HirExprKind::Call {
                target: CallTarget::TypeCtor(h.ty_mat2),
                args: vec![f2],
            },
            h.ty_mat2,
        );
        let m3_from_m2 = h.expr(
            HirExprKind::Call {
                target: CallTarget::TypeCtor(h.ty_mat3),
                args: vec![m2_diag],
            },
            h.ty_mat3,
        );
        let det3 = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Determinant),
                args: vec![m3_from_m2],
            },
            h.ty_f32,
        );
        assert_eq!(h.eval(det3, false).0, Some(ConstValue::F32(4.0)));

        let user_call = h.expr(
            HirExprKind::Call {
                target: CallTarget::User(crate::hir::HirFuncId::from_raw(0)),
                args: vec![],
            },
            h.ty_i32,
        );
        let (uv, ud) = h.eval_i32(user_call, false);
        assert_eq!(uv, None);
        assert!(ud.is_empty());
    }

    #[test]
    fn unsigned_wrap_agrees_between_general_and_required_u32_evaluation() {
        let mut h = Harness::new();
        let two = h.expr(HirExprKind::Const(ConstValue::U32(2)), h.ty_u32);
        let max = h.expr(HirExprKind::Const(ConstValue::U32(u32::MAX)), h.ty_u32);
        let add = h.expr(
            HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: max,
                rhs: two,
            },
            h.ty_u32,
        );
        let (general, general_diags) = h.eval(add, false);
        assert_eq!(general, Some(ConstValue::U32(1)));
        assert!(general_diags.is_empty());
        let (required, required_diags) = h.eval_u32(add, false);
        assert_eq!(required, Some(1));
        assert!(required_diags.is_empty());
    }

    #[test]
    fn mandatory_builtin_constant_expressions() {
        use BuiltinFn::*;
        use std::f32::consts::{E, FRAC_PI_2};

        let mut h = Harness::new();
        let cases: [(BuiltinFn, &[f32], f32); 23] = [
            (Radians, &[90.0], FRAC_PI_2),
            (Degrees, &[FRAC_PI_2], 90.0),
            (Sin, &[FRAC_PI_2], 1.0),
            (Cos, &[0.0], 1.0),
            (Asin, &[1.0], FRAC_PI_2),
            (Acos, &[0.0], FRAC_PI_2),
            (Pow, &[2.0, 3.0], 8.0),
            (Exp, &[1.0], E),
            (Log, &[E], 1.0),
            (Exp2, &[3.0], 8.0),
            (Log2, &[8.0], 3.0),
            (Sqrt, &[9.0], 3.0),
            (InverseSqrt, &[4.0], 0.5),
            (Abs, &[-2.0], 2.0),
            (Sign, &[-2.0], -1.0),
            (Floor, &[-1.25], -2.0),
            (Trunc, &[-1.25], -1.0),
            (Round, &[1.75], 2.0),
            (Ceil, &[-1.25], -1.0),
            (Mod, &[-1.0, 3.0], 2.0),
            (Min, &[2.0, 3.0], 2.0),
            (Max, &[2.0, 3.0], 3.0),
            (Clamp, &[3.0, 0.0, 2.0], 2.0),
        ];
        for (builtin, inputs, expected) in cases {
            let args = inputs
                .iter()
                .map(|&v| h.expr(HirExprKind::Const(ConstValue::F32(v)), h.ty_f32))
                .collect();
            let expr = h.expr(
                HirExprKind::Call {
                    target: CallTarget::Builtin(builtin),
                    args,
                },
                h.ty_f32,
            );
            let (value, diags) = h.eval(expr, false);
            assert!(diags.is_empty(), "{builtin:?}: {:?}", diags.as_slice());
            assert!(
                matches!(value, Some(ConstValue::F32(v)) if (v - expected).abs() < 1e-5),
                "{builtin:?}: expected {expected}, got {value:?}"
            );
        }

        let three = h.expr(HirExprKind::Const(ConstValue::F32(3.0)), h.ty_f32);
        let four = h.expr(HirExprKind::Const(ConstValue::F32(4.0)), h.ty_f32);
        let vec = h.expr(
            HirExprKind::Compose {
                ty: h.ty_vec2,
                components: vec![three, four],
            },
            h.ty_vec2,
        );
        let cases = [
            (Length, vec![vec], h.ty_f32, ConstValue::F32(5.0)),
            (Dot, vec![vec, vec], h.ty_f32, ConstValue::F32(25.0)),
            (
                Normalize,
                vec![vec],
                h.ty_vec2,
                ConstValue::Composite {
                    ty: h.ty_vec2,
                    elements: vec![ConstValue::F32(0.6), ConstValue::F32(0.8)],
                },
            ),
        ];
        for (builtin, args, ty, expected) in cases {
            let expr = h.expr(
                HirExprKind::Call {
                    target: CallTarget::Builtin(builtin),
                    args,
                },
                ty,
            );
            let (value, diags) = h.eval(expr, false);
            assert!(diags.is_empty(), "{builtin:?}: {:?}", diags.as_slice());
            assert_eq!(value, Some(expected), "{builtin:?}");
        }
    }

    #[test]
    fn required_u32_evaluation_preserves_unsigned_operators() {
        let mut h = Harness::new();
        let zero = h.expr(HirExprKind::Const(ConstValue::U32(0)), h.ty_u32);
        let one = h.expr(HirExprKind::Const(ConstValue::U32(1)), h.ty_u32);
        let max = h.expr(HirExprKind::Const(ConstValue::U32(u32::MAX)), h.ty_u32);
        let high = h.expr(HirExprKind::Const(ConstValue::U32(0x8000_0001)), h.ty_u32);
        let cases = [
            (BinaryOp::Add, max, one, 0),
            (BinaryOp::Sub, zero, max, 1),
            (BinaryOp::Sub, zero, one, u32::MAX),
            (BinaryOp::Mul, max, max, 1),
            (BinaryOp::Shl, high, one, 2),
        ];
        for (op, lhs, rhs, expected) in cases {
            let expr = h.expr(HirExprKind::Binary { op, lhs, rhs }, h.ty_u32);
            let (value, diags) = h.eval_u32(expr, false);
            assert_eq!(value, Some(expected), "{op:?}");
            assert!(diags.is_empty(), "{op:?}: {:?}", diags.as_slice());
        }

        let neg = h.expr(
            HirExprKind::Unary {
                op: UnaryOp::Neg,
                operand: max,
            },
            h.ty_u32,
        );
        let (value, diags) = h.eval_u32(neg, false);
        assert_eq!(value, Some(1));
        assert!(diags.is_empty());

        let negative_shift = h.expr(HirExprKind::Const(ConstValue::I32(-1)), h.ty_i32);
        let wide_shift = h.expr(HirExprKind::Const(ConstValue::U32(32)), h.ty_u32);
        for rhs in [negative_shift, wide_shift] {
            let expr = h.expr(
                HirExprKind::Binary {
                    op: BinaryOp::Shl,
                    lhs: one,
                    rhs,
                },
                h.ty_u32,
            );
            assert_eq!(h.eval_u32(expr, false).0, None);
        }
    }

    #[test]
    fn required_u32_evaluation_checks_sign_after_integer_conversions() {
        let mut h = Harness::new();
        let negative = h.expr(HirExprKind::Const(ConstValue::I32(-1)), h.ty_i32);
        let max = h.expr(HirExprKind::Const(ConstValue::U32(u32::MAX)), h.ty_u32);
        let two_i = h.expr(HirExprKind::Const(ConstValue::I32(2)), h.ty_i32);
        let two_u = h.expr(HirExprKind::Const(ConstValue::U32(2)), h.ty_u32);
        let to_uint = h.expr(
            HirExprKind::Call {
                target: CallTarget::TypeCtor(h.ty_u32),
                args: vec![negative],
            },
            h.ty_u32,
        );
        let implicit_uint = h.expr(
            HirExprKind::Coerce {
                expr: negative,
                kind: Coercion::IntToUint,
            },
            h.ty_u32,
        );
        let to_int = h.expr(
            HirExprKind::Call {
                target: CallTarget::TypeCtor(h.ty_i32),
                args: vec![max],
            },
            h.ty_i32,
        );
        for expr in [negative, to_int] {
            let (value, diags) = h.eval_u32(expr, false);
            assert_eq!(value, None);
            assert!(diags.is_empty());
        }
        for (lhs, rhs, ty) in [
            (negative, two_i, h.ty_i32),
            (to_int, two_i, h.ty_i32),
            (to_uint, two_u, h.ty_u32),
            (implicit_uint, two_u, h.ty_u32),
        ] {
            let expr = h.expr(
                HirExprKind::Binary {
                    op: BinaryOp::Add,
                    lhs,
                    rhs,
                },
                ty,
            );
            let (value, diags) = h.eval_u32(expr, false);
            assert_eq!(value, Some(1), "{:?}", h.exprs.get(lhs).kind);
            assert!(diags.is_empty(), "{:?}", diags.as_slice());
        }
    }

    #[test]
    fn required_u32_evaluation_rejects_signed_overflow() {
        let mut h = Harness::new();
        let one = h.expr(HirExprKind::Const(ConstValue::I32(1)), h.ty_i32);
        let max = h.expr(HirExprKind::Const(ConstValue::I32(i32::MAX)), h.ty_i32);
        let scale = h.expr(HirExprKind::Const(ConstValue::I32(65536)), h.ty_i32);
        let shift = h.expr(HirExprKind::Const(ConstValue::I32(31)), h.ty_i32);
        for (op, lhs, rhs) in [
            (BinaryOp::Add, max, one),
            (BinaryOp::Mul, scale, scale),
            (BinaryOp::Shl, one, shift),
        ] {
            let expr = h.expr(HirExprKind::Binary { op, lhs, rhs }, h.ty_i32);
            let (value, diags) = h.eval_u32(expr, false);
            assert_eq!(value, None, "{op:?}");
            assert_eq!(diags.as_slice().len(), 1, "{op:?}");
            assert_eq!(diags.as_slice()[0].code, DiagCode::IntLiteralOverflow);
        }
    }

    #[test]
    fn try_eval_hir_const_and_i32_match_partial_evaluators_and_glsl_wrapping() {
        let mut h = Harness::new();
        let limits = Limits::default();

        let one = h.expr(HirExprKind::Const(ConstValue::I32(1)), h.ty_i32);
        let three = h.expr(HirExprKind::Const(ConstValue::I32(3)), h.ty_i32);
        let neg_three = h.expr(
            HirExprKind::Unary {
                op: UnaryOp::Neg,
                operand: three,
            },
            h.ty_i32,
        );
        let plus_one = h.expr(
            HirExprKind::Unary {
                op: UnaryOp::Plus,
                operand: one,
            },
            h.ty_i32,
        );
        let one_plus_one = h.expr(
            HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: one,
                rhs: one,
            },
            h.ty_i32,
        );
        let offset_vec = h.expr(
            HirExprKind::Compose {
                ty: h.ty_ivec2,
                components: vec![one_plus_one, neg_three],
            },
            h.ty_ivec2,
        );
        let const_sym = h.sym("OFF", h.ty_i32, SymbolKind::Const(ConstValue::I32(7)));
        let sym_ref = h.expr(HirExprKind::Symbol(const_sym), h.ty_i32);
        let non_const_sym = h.sym("u_x", h.ty_i32, SymbolKind::UniformLoose);
        let non_const_ref = h.expr(HirExprKind::Symbol(non_const_sym), h.ty_i32);

        // GLSL §4.1.3/§5.9 wrapping: -i32::MIN wraps to i32::MIN (disagreed with combined_samplers checked_neg).
        let min_i = h.expr(HirExprKind::Const(ConstValue::I32(i32::MIN)), h.ty_i32);
        let neg_min_i = h.expr(
            HirExprKind::Unary {
                op: UnaryOp::Neg,
                operand: min_i,
            },
            h.ty_i32,
        );

        // GLSL unsigned negation: -1u is u32::MAX (not i32(-1), fixing combined_samplers untyped neg).
        let one_u = h.expr(HirExprKind::Const(ConstValue::U32(1)), h.ty_u32);
        let neg_one_u = h.expr(
            HirExprKind::Unary {
                op: UnaryOp::Neg,
                operand: one_u,
            },
            h.ty_u32,
        );

        let coerced_i = h.expr(
            HirExprKind::Coerce {
                expr: one_u,
                kind: Coercion::UintToInt,
            },
            h.ty_i32,
        );
        let zero_i = h.expr(HirExprKind::Const(ConstValue::I32(0)), h.ty_i32);
        let coerced_f = h.expr(
            HirExprKind::Coerce {
                expr: zero_i,
                kind: Coercion::IntToFloat,
            },
            h.ty_f32,
        );

        let div_zero_i = h.expr(
            HirExprKind::Binary {
                op: BinaryOp::Div,
                lhs: one,
                rhs: zero_i,
            },
            h.ty_i32,
        );
        let f_one = h.expr(HirExprKind::Const(ConstValue::F32(1.0)), h.ty_f32);
        let f_zero = h.expr(HirExprKind::Const(ConstValue::F32(0.0)), h.ty_f32);
        let div_zero_f = h.expr(
            HirExprKind::Binary {
                op: BinaryOp::Div,
                lhs: f_one,
                rhs: f_zero,
            },
            h.ty_f32,
        );

        let stage = h.stage();
        assert_eq!(
            try_eval_hir_const_i32_with_limits(&stage, plus_one, &limits),
            Some(1)
        );
        assert_eq!(
            try_eval_hir_const_i32_with_limits(&stage, neg_three, &limits),
            Some(-3)
        );
        assert_eq!(
            try_eval_hir_const_i32_with_limits(&stage, sym_ref, &limits),
            Some(7)
        );
        assert_eq!(
            try_eval_hir_const_i32_with_limits(&stage, coerced_i, &limits),
            Some(1)
        );
        assert_eq!(
            try_eval_hir_const_i32_with_limits(&stage, non_const_ref, &limits),
            None
        );
        assert_eq!(
            try_eval_hir_const_with_limits(&stage, offset_vec, &limits),
            Some(ConstValue::Composite {
                ty: h.ty_ivec2,
                elements: vec![ConstValue::I32(2), ConstValue::I32(-3)],
            })
        );
        assert_eq!(
            try_eval_hir_const_i32_with_limits(&stage, neg_min_i, &limits),
            Some(i32::MIN)
        );
        assert_eq!(
            try_eval_hir_const_with_limits(&stage, neg_one_u, &limits),
            Some(ConstValue::U32(u32::MAX))
        );
        assert_eq!(
            try_eval_hir_const_i32_with_limits(&stage, neg_one_u, &limits),
            None
        );
        assert_eq!(
            try_eval_hir_const_with_limits(&stage, coerced_f, &limits),
            Some(ConstValue::F32(0.0))
        );
        assert_eq!(
            try_eval_hir_const_i32_with_limits(&stage, coerced_f, &limits),
            None
        );
        assert_eq!(
            try_eval_hir_const_with_limits(&stage, div_zero_i, &limits),
            None
        );
        assert_eq!(
            try_eval_hir_const_with_limits(&stage, div_zero_f, &limits),
            None
        );
        let tight = Limits {
            max_eval_steps: 1,
            ..limits
        };
        assert_eq!(
            try_eval_hir_const_with_limits(&stage, offset_vec, &tight),
            None
        );
    }

    #[test]
    fn non_const_builtin_skips_argument_evaluation() {
        let mut h = Harness::new();
        let f_one = h.expr(HirExprKind::Const(ConstValue::F32(1.0)), h.ty_f32);
        let f_zero = h.expr(HirExprKind::Const(ConstValue::F32(0.0)), h.ty_f32);
        let bad_div = h.expr(
            HirExprKind::Binary {
                op: BinaryOp::Div,
                lhs: f_one,
                rhs: f_zero,
            },
            h.ty_f32,
        );
        let tex_call = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Texture),
                args: vec![bad_div],
            },
            h.ty_vec4,
        );
        let (val, diags) = h.eval(tex_call, false);
        assert_eq!(val, None);
        assert!(diags.is_empty());
    }

    #[test]
    fn flatten_const_scalars_preserves_order_and_handles_deep_nesting() {
        let h = Harness::new();
        let inner_a = ConstValue::Composite {
            ty: h.ty_vec2,
            elements: vec![ConstValue::F32(1.0), ConstValue::F32(2.0)],
        };
        let inner_b = ConstValue::Composite {
            ty: h.ty_vec2,
            elements: vec![ConstValue::F32(3.0), ConstValue::F32(4.0)],
        };
        let mat = ConstValue::Composite {
            ty: h.ty_mat2,
            elements: vec![inner_a, inner_b],
        };
        let mut flat = Vec::new();
        flatten_const_scalars(&mat, &mut flat);
        assert_eq!(
            flat,
            vec![
                ConstValue::F32(1.0),
                ConstValue::F32(2.0),
                ConstValue::F32(3.0),
                ConstValue::F32(4.0),
            ]
        );

        let mut deep = ConstValue::I32(42);
        for _ in 0..300 {
            deep = ConstValue::Composite {
                ty: h.ty_ivec2,
                elements: vec![deep],
            };
        }
        let mut deep_flat = Vec::new();
        flatten_const_scalars(&deep, &mut deep_flat);
        assert_eq!(deep_flat, vec![ConstValue::I32(42)]);
    }

    #[test]
    fn try_eval_with_limits_enforces_caller_depth_limit() {
        let mut h = Harness::new();
        let one = h.expr(HirExprKind::Const(ConstValue::I32(1)), h.ty_i32);
        let mut nested = one;
        for _ in 0..6 {
            nested = h.expr(
                HirExprKind::Unary {
                    op: UnaryOp::Plus,
                    operand: nested,
                },
                h.ty_i32,
            );
        }
        let stage = h.stage();
        let tight = Limits {
            max_parse_depth: 3,
            ..Limits::default()
        };
        assert_eq!(try_eval_hir_const_with_limits(&stage, nested, &tight), None);
        assert_eq!(
            try_eval_hir_const_i32_with_limits(&stage, nested, &tight),
            None
        );
        assert_eq!(
            try_eval_hir_const_i32_with_limits(&stage, nested, &Limits::default()),
            Some(1)
        );
    }

    #[test]
    fn work_group_size_folds_only_when_compute_layout_is_declared() {
        let mut h = Harness::new();
        let ty_uvec3 = h.types.vec(ScalarTy::U32, VecSize::Three);
        let wg_sym = h.sym(
            "gl_WorkGroupSize",
            ty_uvec3,
            SymbolKind::Builtin(BuiltinVar::WorkGroupSize),
        );
        let wg_ref = h.expr(HirExprKind::Symbol(wg_sym), ty_uvec3);
        let wg_x = h.expr(
            HirExprKind::Swizzle {
                base: wg_ref,
                indices: [0, 0, 0, 0],
                len: 1,
            },
            h.ty_u32,
        );
        let wg_y = h.expr(
            HirExprKind::Swizzle {
                base: wg_ref,
                indices: [1, 0, 0, 0],
                len: 1,
            },
            h.ty_u32,
        );
        let two_u = h.expr(HirExprKind::Const(ConstValue::U32(2)), h.ty_u32);
        let wg_x_times_2 = h.expr(
            HirExprKind::Binary {
                op: BinaryOp::Mul,
                lhs: wg_x,
                rhs: two_u,
            },
            h.ty_u32,
        );

        // Before `layout(local_size_*) in;`, compute_layout is None -> non-const for both array sizes and const inits.
        let (arr_before, d_arr_before) = h.eval_u32(wg_x, false);
        assert_eq!(arr_before, None);
        assert!(d_arr_before.is_empty());
        let (const_before, d_const_before) = h.eval(wg_x_times_2, false);
        assert_eq!(const_before, None);
        assert!(d_const_before.is_empty());

        let limits = Limits::default();
        let mut stage = h.stage();
        stage.stage = StageKind::Compute;
        assert_eq!(try_eval_hir_const_with_limits(&stage, wg_x, &limits), None);
        assert_eq!(
            try_eval_hir_const_with_limits(&stage, wg_x_times_2, &limits),
            None
        );

        // After `layout(local_size_x = 16, local_size_y = 8) in;`, both fold cleanly.
        let layout = ComputeLayout {
            local_size: [16, 8, 1],
        };
        h.compute_layout = Some(layout);
        let (arr_after, d_arr_after) = h.eval_u32(wg_x, false);
        assert_eq!(arr_after, Some(16));
        assert!(d_arr_after.is_empty());
        assert_eq!(h.eval_u32(wg_y, false).0, Some(8));
        let (const_after, d_const_after) = h.eval(wg_x_times_2, false);
        assert_eq!(const_after, Some(ConstValue::U32(32)));
        assert!(d_const_after.is_empty());

        stage.compute_layout = Some(layout);
        assert_eq!(
            try_eval_hir_const_with_limits(&stage, wg_x, &limits),
            Some(ConstValue::U32(16))
        );
        assert_eq!(
            try_eval_hir_const_with_limits(&stage, wg_x_times_2, &limits),
            Some(ConstValue::U32(32))
        );
    }

    #[test]
    fn trinary_minmax_folds_float_vectors_with_lowering_operand_order() {
        let mut h = Harness::new();
        let ty = h.ty_vec4;
        let args = [
            [-0.0, -1.0, 2.0, 1.0],
            [0.0, -0.0, 7.0, -0.0],
            [0.0, 0.0, 3.0, 0.0],
        ]
        .map(|lanes| {
            h.expr(
                HirExprKind::Const(ConstValue::Composite {
                    ty,
                    elements: lanes.into_iter().map(ConstValue::F32).collect(),
                }),
                ty,
            )
        });
        for (builtin, expected) in [
            (BuiltinFn::Min3, [-0.0, -1.0, 2.0, -0.0]),
            (BuiltinFn::Max3, [-0.0, -0.0, 7.0, 1.0]),
            (BuiltinFn::Mid3, [-0.0, -0.0, 3.0, -0.0]),
        ] {
            let call = h.expr(
                HirExprKind::Call {
                    target: CallTarget::Builtin(builtin),
                    args: args.to_vec(),
                },
                ty,
            );
            let (value, diags) = h.eval(call, false);
            assert!(diags.is_empty());
            let Some(ConstValue::Composite {
                ty: actual_ty,
                elements,
            }) = value
            else {
                panic!("expected vec4 for {builtin:?}");
            };
            assert_eq!(actual_ty, ty);
            assert_eq!(elements.len(), expected.len());
            for (lane, expected) in elements.into_iter().zip(expected) {
                let ConstValue::F32(actual) = lane else {
                    panic!("expected f32 lane for {builtin:?}");
                };
                assert_eq!(actual.to_bits(), f32::to_bits(expected), "{builtin:?}");
            }
        }
    }

    #[test]
    fn trinary_minmax_folds_signed_scalars_and_unsigned_vectors() {
        let mut h = Harness::new();
        let signed_ty = h.ty_i32;
        let unsigned_ty = h.ty_uvec2;
        let signed_args =
            [2, -1, 7].map(|x| h.expr(HirExprKind::Const(ConstValue::I32(x)), signed_ty));
        let unsigned_args = [[2, u32::MAX], [u32::MAX, 6], [1, 9]].map(|lanes| {
            h.expr(
                HirExprKind::Const(ConstValue::Composite {
                    ty: unsigned_ty,
                    elements: lanes.into_iter().map(ConstValue::U32).collect(),
                }),
                unsigned_ty,
            )
        });
        for (builtin, signed, unsigned) in [
            (BuiltinFn::Min3, -1, [1, 6]),
            (BuiltinFn::Max3, 7, [u32::MAX, u32::MAX]),
            (BuiltinFn::Mid3, 2, [2, 9]),
        ] {
            let signed_call = h.expr(
                HirExprKind::Call {
                    target: CallTarget::Builtin(builtin),
                    args: signed_args.to_vec(),
                },
                signed_ty,
            );
            let unsigned_call = h.expr(
                HirExprKind::Call {
                    target: CallTarget::Builtin(builtin),
                    args: unsigned_args.to_vec(),
                },
                unsigned_ty,
            );
            assert_eq!(h.eval(signed_call, false).0, Some(ConstValue::I32(signed)));
            assert_eq!(
                h.eval(unsigned_call, false).0,
                Some(ConstValue::Composite {
                    ty: unsigned_ty,
                    elements: unsigned.into_iter().map(ConstValue::U32).collect(),
                })
            );
        }
    }

    #[test]
    fn trinary_minmax_uses_existing_non_finite_policy() {
        let mut h = Harness::new();
        let ty = h.ty_f32;
        let zero = h.expr(HirExprKind::Const(ConstValue::F32(0.0)), ty);
        let nan = h.expr(HirExprKind::Const(ConstValue::F32(f32::NAN)), ty);
        for builtin in [BuiltinFn::Min3, BuiltinFn::Max3, BuiltinFn::Mid3] {
            let call = h.expr(
                HirExprKind::Call {
                    target: CallTarget::Builtin(builtin),
                    args: vec![zero, nan, zero],
                },
                ty,
            );
            let (value, diags) = h.eval(call, false);
            assert_eq!(value, None);
            assert_eq!(diags.as_slice().len(), 1);
            assert_eq!(diags.as_slice()[0].code, DiagCode::NonFiniteConstExpr);
            let (value, diags) = h.eval(call, true);
            assert_eq!(value, None);
            assert!(diags.is_empty());
        }
    }

    #[test]
    fn round_pack_minmax_smoothstep_and_float_to_int_match_naga_runtime() {
        let mut h = Harness::new();

        // round() ties-to-even (matching Naga MathFunction::Round across spv/hlsl/msl/glsl).
        for (input, expected_bits) in [
            (-2.5_f32, (-2.0_f32).to_bits()),
            (2.5_f32, (2.0_f32).to_bits()),
            (1.5_f32, (2.0_f32).to_bits()),
            (0.5_f32, 0.0_f32.to_bits()),
            (-0.5_f32, (-0.0_f32).to_bits()),
        ] {
            let arg = h.expr(HirExprKind::Const(ConstValue::F32(input)), h.ty_f32);
            let call = h.expr(
                HirExprKind::Call {
                    target: CallTarget::Builtin(BuiltinFn::Round),
                    args: vec![arg],
                },
                h.ty_f32,
            );
            let Some(ConstValue::F32(got)) = h.eval(call, false).0 else {
                panic!("expected f32 for round({input})");
            };
            assert_eq!(got.to_bits(), expected_bits, "round({input})");
        }
        let d_arg = h.expr(HirExprKind::Const(ConstValue::F64(-2.5)), h.ty_f64);
        let d_round = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Round),
                args: vec![d_arg],
            },
            h.ty_f64,
        );
        assert_eq!(h.eval(d_round, false).0, Some(ConstValue::F64(-2.0)));

        // packUnorm*/packSnorm* half-integer ties round to even.
        let pu4_args: Vec<_> = [0.5_f32, 1.5, 2.5, 3.5]
            .into_iter()
            .map(|x| h.expr(HirExprKind::Const(ConstValue::F32(x / 255.0)), h.ty_f32))
            .collect();
        let pu4_vec = h.expr(
            HirExprKind::Compose {
                ty: h.ty_vec4,
                components: pu4_args,
            },
            h.ty_vec4,
        );
        let pu4 = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::PackUnorm4x8),
                args: vec![pu4_vec],
            },
            h.ty_u32,
        );
        assert_eq!(h.eval(pu4, false).0, Some(ConstValue::U32(0x0402_0200)));

        let ps4_args: Vec<_> = [-0.5_f32, -1.5, -2.5, 2.5]
            .into_iter()
            .map(|x| h.expr(HirExprKind::Const(ConstValue::F32(x / 127.0)), h.ty_f32))
            .collect();
        let ps4_vec = h.expr(
            HirExprKind::Compose {
                ty: h.ty_vec4,
                components: ps4_args,
            },
            h.ty_vec4,
        );
        let ps4 = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::PackSnorm4x8),
                args: vec![ps4_vec],
            },
            h.ty_u32,
        );
        assert_eq!(h.eval(ps4, false).0, Some(ConstValue::U32(0x02fe_fe00)));

        let pu2_a = h.expr(HirExprKind::Const(ConstValue::F32(0.5 / 65535.0)), h.ty_f32);
        let pu2_b = h.expr(HirExprKind::Const(ConstValue::F32(2.5 / 65535.0)), h.ty_f32);
        let pu2_vec = h.expr(
            HirExprKind::Compose {
                ty: h.ty_vec2,
                components: vec![pu2_a, pu2_b],
            },
            h.ty_vec2,
        );
        let pu2 = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::PackUnorm2x16),
                args: vec![pu2_vec],
            },
            h.ty_u32,
        );
        assert_eq!(h.eval(pu2, false).0, Some(ConstValue::U32(0x0002_0000)));

        let ps2_a = h.expr(
            HirExprKind::Const(ConstValue::F32(-0.5 / 32767.0)),
            h.ty_f32,
        );
        let ps2_b = h.expr(
            HirExprKind::Const(ConstValue::F32(-2.5 / 32767.0)),
            h.ty_f32,
        );
        let ps2_vec = h.expr(
            HirExprKind::Compose {
                ty: h.ty_vec2,
                components: vec![ps2_a, ps2_b],
            },
            h.ty_vec2,
        );
        let ps2 = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::PackSnorm2x16),
                args: vec![ps2_vec],
            },
            h.ty_u32,
        );
        assert_eq!(h.eval(ps2, false).0, Some(ConstValue::U32(0xfffe_0000)));

        // min/max preserve first operand on ±0.0 ties (GLSL §8.3), sign(-0.0) == +0.0, fract(-1e-10) == 1.0.
        let pz = h.expr(HirExprKind::Const(ConstValue::F32(0.0)), h.ty_f32);
        let nz = h.expr(HirExprKind::Const(ConstValue::F32(-0.0)), h.ty_f32);
        let min_np = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Min),
                args: vec![nz, pz],
            },
            h.ty_f32,
        );
        let max_np = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Max),
                args: vec![nz, pz],
            },
            h.ty_f32,
        );
        let sign_nz = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Sign),
                args: vec![nz],
            },
            h.ty_f32,
        );
        let tiny_neg = h.expr(HirExprKind::Const(ConstValue::F32(-1e-10)), h.ty_f32);
        let fract_tiny = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Fract),
                args: vec![tiny_neg],
            },
            h.ty_f32,
        );
        let Some(ConstValue::F32(mn)) = h.eval(min_np, false).0 else {
            panic!("min");
        };
        let Some(ConstValue::F32(mx)) = h.eval(max_np, false).0 else {
            panic!("max");
        };
        let Some(ConstValue::F32(sg)) = h.eval(sign_nz, false).0 else {
            panic!("sign");
        };
        assert_eq!(mn.to_bits(), (-0.0_f32).to_bits());
        assert_eq!(mx.to_bits(), (-0.0_f32).to_bits());
        assert_eq!(sg.to_bits(), 0.0_f32.to_bits());
        assert_eq!(h.eval(fract_tiny, false).0, Some(ConstValue::F32(1.0)));

        // smoothstep clamps outside [edge0, edge1] without overflowing intermediate ratio; edge0 == edge1 errors.
        let e1_tiny = h.expr(HirExprKind::Const(ConstValue::F32(1e-38)), h.ty_f32);
        let x_huge = h.expr(HirExprKind::Const(ConstValue::F32(1e38)), h.ty_f32);
        let ss_big = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::SmoothStep),
                args: vec![pz, e1_tiny, x_huge],
            },
            h.ty_f32,
        );
        assert_eq!(h.eval(ss_big, false).0, Some(ConstValue::F32(1.0)));

        let one_f = h.expr(HirExprKind::Const(ConstValue::F32(1.0)), h.ty_f32);
        let ss_eq = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::SmoothStep),
                args: vec![one_f, one_f, one_f],
            },
            h.ty_f32,
        );
        let (v_eq, d_eq) = h.eval(ss_eq, false);
        assert_eq!(v_eq, None);
        assert_eq!(d_eq.as_slice()[0].code, DiagCode::NonFiniteConstExpr);

        // Out-of-range f32 -> i32/u32 matches Naga's representable f32 clamp bounds.
        let big_f = h.expr(HirExprKind::Const(ConstValue::F32(1e20)), h.ty_f32);
        let neg_big_f = h.expr(HirExprKind::Const(ConstValue::F32(-1e20)), h.ty_f32);
        let i_big = h.expr(
            HirExprKind::Call {
                target: CallTarget::TypeCtor(h.ty_i32),
                args: vec![big_f],
            },
            h.ty_i32,
        );
        let i_neg = h.expr(
            HirExprKind::Call {
                target: CallTarget::TypeCtor(h.ty_i32),
                args: vec![neg_big_f],
            },
            h.ty_i32,
        );
        let u_big = h.expr(
            HirExprKind::Call {
                target: CallTarget::TypeCtor(h.ty_u32),
                args: vec![big_f],
            },
            h.ty_u32,
        );
        let u_neg = h.expr(
            HirExprKind::Call {
                target: CallTarget::TypeCtor(h.ty_u32),
                args: vec![neg_big_f],
            },
            h.ty_u32,
        );
        assert_eq!(h.eval(i_big, false).0, Some(ConstValue::I32(2_147_483_520)));
        assert_eq!(h.eval(i_neg, false).0, Some(ConstValue::I32(i32::MIN)));
        assert_eq!(h.eval(u_big, false).0, Some(ConstValue::U32(4_294_967_040)));
        assert_eq!(h.eval(u_neg, false).0, Some(ConstValue::U32(0)));

        // ldexp preserves -0.0 and subnormal shifts; inversesqrt(0.0) rejects NonFinite.
        let ten_i = h.expr(HirExprKind::Const(ConstValue::I32(10)), h.ty_i32);
        let m127_i = h.expr(HirExprKind::Const(ConstValue::I32(-127)), h.ty_i32);
        let ld_nz = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Ldexp),
                args: vec![nz, ten_i],
            },
            h.ty_f32,
        );
        let ld_sub = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Ldexp),
                args: vec![one_f, m127_i],
            },
            h.ty_f32,
        );
        let inv_zero = h.expr(
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::InverseSqrt),
                args: vec![pz],
            },
            h.ty_f32,
        );
        let Some(ConstValue::F32(ldz)) = h.eval(ld_nz, false).0 else {
            panic!("ldexp(-0)");
        };
        assert_eq!(ldz.to_bits(), (-0.0_f32).to_bits());
        assert_eq!(
            h.eval(ld_sub, false).0,
            Some(ConstValue::F32(f32::from_bits(0x0040_0000)))
        );
        let (v_isq, d_isq) = h.eval(inv_zero, false);
        assert_eq!(v_isq, None);
        assert_eq!(d_isq.as_slice()[0].code, DiagCode::NonFiniteConstExpr);
    }
}
