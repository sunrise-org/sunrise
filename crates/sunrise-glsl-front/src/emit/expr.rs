use std::collections::BTreeMap;

use crate::ast::{AssignOp, BinaryOp, UnaryOp};
use crate::diag::{DiagCode, Diagnostic, Severity};
use crate::emit::stmt::{emit_call_expr, emit_image_atomic, store_out_arg};
use crate::emit::types::{ModuleContext, emit_scalar, emit_vec_size, is_constructible_type};
use crate::hir::{
    CallTarget, Coercion, HirExprId, HirExprKind, ImageCoordCapture, ImageQueryKind, SampleLod,
    TypedStage,
};
use crate::hir_walk;
use crate::limits::Limits;
use crate::sema::const_eval::{try_eval_hir_const_i32_with_limits, try_eval_hir_const_with_limits};
use crate::span::Span;
use crate::sym::{BuiltinFn, ConstValue, SymbolId, SymbolKind};
use crate::types::{ArraySize, ScalarTy, Type, TypeId, VecSize};

const MAX_SIDE_EFFECT_DEPTH: usize = 256;

pub(crate) struct FuncEmitter<'a> {
    pub mod_ctx: &'a mut ModuleContext,
    pub stage: &'a TypedStage,
    pub func: naga::Function,
    pub locals: BTreeMap<SymbolId, naga::Handle<naga::LocalVariable>>,
    pub arg_handles: BTreeMap<SymbolId, naga::Handle<naga::Expression>>,
    pub pending_emit_start: Option<naga::Handle<naga::Expression>>,
    pub temp_counter: u32,
    pub diagnostics: Vec<Diagnostic>,
    limits: &'a Limits,
    image_coord_captures: BTreeMap<SymbolId, naga::Handle<naga::Expression>>,
}

impl<'a> FuncEmitter<'a> {
    pub(crate) fn new(
        mod_ctx: &'a mut ModuleContext,
        stage: &'a TypedStage,
        name: Option<String>,
        limits: &'a Limits,
    ) -> Self {
        let func = naga::Function {
            name,
            ..Default::default()
        };
        Self {
            mod_ctx,
            stage,
            func,
            locals: BTreeMap::new(),
            arg_handles: BTreeMap::new(),
            pending_emit_start: None,
            temp_counter: 0,
            diagnostics: Vec::new(),
            limits,
            image_coord_captures: BTreeMap::new(),
        }
    }

    fn push_emit_error(&mut self, span: Span, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic::new(
            Severity::Error,
            DiagCode::InternalError,
            Some(self.stage.stage),
            Some(&self.stage.source_map),
            Some(span),
            message,
        ));
    }

    fn push_unsupported_error(&mut self, span: Span, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic::new(
            Severity::Error,
            DiagCode::UnsupportedFeature,
            Some(self.stage.stage),
            Some(&self.stage.source_map),
            Some(span),
            message,
        ));
    }

    pub(crate) fn append_expr(
        &mut self,
        expr: naga::Expression,
        span: Span,
    ) -> naga::Handle<naga::Expression> {
        let emittable = is_emittable_expr(&expr);
        let handle = self
            .func
            .expressions
            .append(expr, ModuleContext::naga_span(span));
        if emittable && self.pending_emit_start.is_none() {
            self.pending_emit_start = Some(handle);
        }
        handle
    }

    pub(crate) fn flush_emit(&mut self, block: &mut naga::Block) {
        let Some(start) = self.pending_emit_start.take() else {
            return;
        };
        // Split around pre-emit and statement-result expressions so Emit ranges never cover them.
        let full = self.func.expressions.range_from(start.index());
        let mut run_first: Option<naga::Handle<naga::Expression>> = None;
        let mut run_last: Option<naga::Handle<naga::Expression>> = None;
        let mut run_span = naga::Span::default();

        for handle in full {
            let expr = &self.func.expressions[handle];
            if is_emittable_expr(expr) {
                if run_first.is_none() {
                    run_first = Some(handle);
                }
                run_last = Some(handle);
                run_span.subsume(self.func.expressions.get_span(handle));
            } else if let (Some(first), Some(last)) = (run_first.take(), run_last.take()) {
                block.push(
                    naga::Statement::Emit(naga::Range::new_from_bounds(first, last)),
                    run_span,
                );
                run_span = naga::Span::default();
            }
        }
        if let (Some(first), Some(last)) = (run_first, run_last) {
            block.push(
                naga::Statement::Emit(naga::Range::new_from_bounds(first, last)),
                run_span,
            );
        }
    }

    pub(crate) fn emit_rvalue(
        &mut self,
        expr_id: HirExprId,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        let hir_expr = stage.exprs.get(expr_id);
        let expr_ty = hir_expr.ty;
        let span = hir_expr.span;

        match &hir_expr.kind {
            HirExprKind::Const(val) => self.emit_const_val(val, expr_ty, span),
            HirExprKind::ZeroValue => self.emit_zero_of(expr_ty, span),
            HirExprKind::Symbol(sym_id) => self.emit_symbol_rvalue(*sym_id, expr_ty, span),
            HirExprKind::Coerce { expr, kind } => {
                let from_ty = stage.exprs.get(*expr).ty;
                let inner = self.emit_rvalue(*expr, block);
                self.emit_coercion(inner, from_ty, expr_ty, *kind, span)
            }
            HirExprKind::Unary { op, operand } => {
                self.emit_unary(*op, *operand, expr_ty, span, block)
            }
            HirExprKind::Binary { op, lhs, rhs } => {
                self.emit_binary(*op, *lhs, *rhs, expr_ty, span, block)
            }
            HirExprKind::Assign { op, lhs, rhs } => {
                self.emit_assign(*op, *lhs, *rhs, expr_ty, span, block)
            }
            HirExprKind::Ternary {
                cond,
                then_expr,
                else_expr,
            } => self.emit_ternary(*cond, *then_expr, *else_expr, expr_ty, span, block),
            HirExprKind::Call { target, args } => match target {
                CallTarget::TypeCtor(ctor_ty) => self.emit_compose(*ctor_ty, args, span, block),
                CallTarget::Builtin(bfn) => {
                    if args.iter().any(|&a| {
                        matches!(
                            stage.types.get(stage.exprs.get(a).ty),
                            Type::CombinedSampler { .. }
                        )
                    }) {
                        self.push_emit_error(
                            span,
                            format!("unlowered texture builtin call '{bfn:?}' reached Naga emit"),
                        );
                        self.emit_error_placeholder(expr_ty, span)
                    } else if let Some(handle) =
                        self.try_emit_pure_builtin(*bfn, args, expr_ty, span, block)
                    {
                        handle
                    } else {
                        emit_call_expr(self, target, args, expr_ty, span, block)
                    }
                }
                CallTarget::User(_) => emit_call_expr(self, target, args, expr_ty, span, block),
            },
            HirExprKind::Index { base, index } => {
                self.emit_index_rvalue(*base, *index, span, block)
            }
            HirExprKind::Field { base, field_index } => {
                self.emit_field_rvalue(*base, *field_index, span, block)
            }
            HirExprKind::Swizzle { base, indices, len } => {
                self.emit_swizzle_rvalue(*base, *indices, *len, span, block)
            }
            HirExprKind::RuntimeArrayLength { array } => {
                self.emit_runtime_array_length(*array, expr_ty, span, block)
            }
            HirExprKind::Compose { ty, components } => {
                self.emit_compose(*ty, components, span, block)
            }
            HirExprKind::Sequence(exprs) => {
                let mut last = None;
                for &sub in exprs {
                    last = Some(self.emit_rvalue(sub, block));
                }
                match last {
                    Some(h) => h,
                    None => {
                        self.push_emit_error(span, "empty sequence expression cannot be emitted");
                        self.emit_error_placeholder(expr_ty, span)
                    }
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
                gather_component,
                clamp_to_edge,
            } => self.emit_sample_image(
                *texture,
                *sampler,
                *coord,
                *array_index,
                *offset,
                *lod,
                *depth_ref,
                *gather_component,
                *clamp_to_edge,
                expr_ty,
                span,
                block,
            ),
            HirExprKind::LoadImage {
                image,
                coord,
                array_index,
                sample,
                level,
                coord_capture,
            } => self.emit_load_image(
                *image,
                *coord,
                *array_index,
                *sample,
                *level,
                *coord_capture,
                expr_ty,
                span,
                block,
            ),
            HirExprKind::ImageAtomic {
                op,
                operands,
                value,
            } => emit_image_atomic(self, *op, *operands, *value, expr_ty, span, true, block)
                .expect(
                    "image atomic rvalue emission must return a result or an error placeholder",
                ),
            HirExprKind::ImageQuery { image, query } => {
                self.emit_image_query(*image, *query, expr_ty, span, block)
            }
        }
    }

    pub(crate) fn emit_lvalue_ptr(
        &mut self,
        expr_id: HirExprId,
        block: &mut naga::Block,
    ) -> Option<naga::Handle<naga::Expression>> {
        let stage = self.stage;
        let hir_expr = stage.exprs.get(expr_id);
        let span = hir_expr.span;

        match &hir_expr.kind {
            HirExprKind::Symbol(sym_id) => self.emit_symbol_ptr(*sym_id, span),
            HirExprKind::Field { base, field_index } => {
                let base_ptr = self.emit_lvalue_ptr(*base, block)?;
                Some(self.append_expr(
                    naga::Expression::AccessIndex {
                        base: base_ptr,
                        index: *field_index,
                    },
                    span,
                ))
            }
            HirExprKind::Index { base, index } => {
                let base_ty = stage.exprs.get(*base).ty;
                if let Some(base_ptr) = self.emit_lvalue_ptr(*base, block) {
                    if let Some(c) = self.try_const_index(*index, base_ty) {
                        return Some(self.append_expr(
                            naga::Expression::AccessIndex {
                                base: base_ptr,
                                index: c,
                            },
                            span,
                        ));
                    }
                    let idx_val = self.emit_rvalue(*index, block);
                    return Some(self.append_expr(
                        naga::Expression::Access {
                            base: base_ptr,
                            index: idx_val,
                        },
                        span,
                    ));
                }
                // Resolve indexed multi-component swizzles (e.g. `v.wzy[i]`) to the underlying element.
                let (root_base, swiz_indices, swiz_len) = self.peel_swizzle_chain(*base)?;
                if swiz_len == 0 || swiz_len > 4 {
                    return None;
                }
                let root_ty = stage.exprs.get(root_base).ty;
                if !matches!(stage.types.get(root_ty), Type::Vector { .. }) {
                    return None;
                }
                let root_ptr = self.emit_lvalue_ptr(root_base, block)?;
                if let Some(c) = self.try_const_index(*index, base_ty)
                    && (c as usize) < usize::from(swiz_len)
                {
                    return Some(self.append_expr(
                        naga::Expression::AccessIndex {
                            base: root_ptr,
                            index: u32::from(swiz_indices[c as usize]),
                        },
                        span,
                    ));
                }
                if swiz_len == 1 {
                    if self.expr_has_side_effects(*index) {
                        let _ = self.emit_rvalue(*index, block);
                    }
                    return Some(self.append_expr(
                        naga::Expression::AccessIndex {
                            base: root_ptr,
                            index: u32::from(swiz_indices[0]),
                        },
                        span,
                    ));
                }
                let idx_ty = stage.exprs.get(*index).ty;
                let idx_scalar = stage.types.get(idx_ty).scalar().unwrap_or(ScalarTy::I32);
                let idx_val = self.emit_rvalue(*index, block);
                let count = usize::from(swiz_len);
                let mut mapped = self.append_expr(
                    naga::Expression::Literal(naga::Literal::U32(u32::from(
                        swiz_indices[count - 1],
                    ))),
                    span,
                );
                for k in (0..count - 1).rev() {
                    let k_lit = self.emit_scalar_literal(idx_scalar, k as u32, span);
                    let is_k = self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Equal,
                            left: idx_val,
                            right: k_lit,
                        },
                        span,
                    );
                    let target = self.append_expr(
                        naga::Expression::Literal(naga::Literal::U32(u32::from(swiz_indices[k]))),
                        span,
                    );
                    mapped = self.append_expr(
                        naga::Expression::Select {
                            condition: is_k,
                            accept: target,
                            reject: mapped,
                        },
                        span,
                    );
                }
                Some(self.append_expr(
                    naga::Expression::Access {
                        base: root_ptr,
                        index: mapped,
                    },
                    span,
                ))
            }
            HirExprKind::Swizzle { len, .. } => {
                if *len != 1 {
                    return None;
                }
                let (root_base, swiz_indices, _) = self.peel_swizzle_chain(expr_id)?;
                let root_ty = stage.exprs.get(root_base).ty;
                let root_ptr = self.emit_lvalue_ptr(root_base, block)?;
                match stage.types.get(root_ty) {
                    Type::Scalar(_) => Some(root_ptr),
                    Type::Vector { .. } => Some(self.append_expr(
                        naga::Expression::AccessIndex {
                            base: root_ptr,
                            index: u32::from(swiz_indices[0]),
                        },
                        span,
                    )),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn resolve_lvalue_target(
        &mut self,
        lhs: HirExprId,
        block: &mut naga::Block,
    ) -> Option<LvalueTarget> {
        if let Some(ptr) = self.emit_lvalue_ptr(lhs, block) {
            return Some(LvalueTarget::Ptr(ptr));
        }
        if let Some((root_base, indices, len)) = self.peel_swizzle_chain(lhs)
            && let Some(base_ptr) = self.emit_lvalue_ptr(root_base, block)
        {
            let root_ty = self.stage.exprs.get(root_base).ty;
            return Some(LvalueTarget::Swizzle {
                base_ptr,
                root_ty,
                indices,
                len,
            });
        }
        None
    }

    fn store_lvalue_target(
        &mut self,
        target: LvalueTarget,
        value: naga::Handle<naga::Expression>,
        span: Span,
        block: &mut naga::Block,
    ) {
        match target {
            LvalueTarget::Ptr(ptr) => {
                self.flush_emit(block);
                block.push(
                    naga::Statement::Store {
                        pointer: ptr,
                        value,
                    },
                    ModuleContext::naga_span(span),
                );
            }
            LvalueTarget::Swizzle {
                base_ptr,
                indices,
                len,
                ..
            } => {
                self.store_swizzle_components(base_ptr, value, indices, len, span, block);
            }
        }
    }

    #[cfg(test)]
    fn emit_assign_value(
        &mut self,
        lhs: HirExprId,
        value: naga::Handle<naga::Expression>,
        span: Span,
        block: &mut naga::Block,
    ) {
        match self.resolve_lvalue_target(lhs, block) {
            Some(target) => self.store_lvalue_target(target, value, span, block),
            None => self.push_emit_error(span, "assignment target is not a writable lvalue"),
        }
    }

    pub(crate) fn alloc_temp_local(
        &mut self,
        ty: naga::Handle<naga::Type>,
        init: Option<naga::Handle<naga::Expression>>,
        span: Span,
    ) -> naga::Handle<naga::LocalVariable> {
        let id = self.temp_counter;
        self.temp_counter = self.temp_counter.wrapping_add(1);
        let local = naga::LocalVariable {
            name: Some(format!("_tmp_{id}")),
            ty,
            init,
        };
        self.func
            .local_variables
            .append(local, ModuleContext::naga_span(span))
    }

    pub(crate) fn emit_coercion(
        &mut self,
        expr: naga::Handle<naga::Expression>,
        from_ty: TypeId,
        to_ty: TypeId,
        kind: Coercion,
        span: Span,
    ) -> naga::Handle<naga::Expression> {
        if from_ty == to_ty {
            return expr;
        }
        let stage = self.stage;
        match kind {
            Coercion::IntToUint | Coercion::IntToUintCast => self.append_expr(
                naga::Expression::As {
                    expr,
                    kind: naga::ScalarKind::Uint,
                    convert: Some(4),
                },
                span,
            ),
            Coercion::UintToInt => self.append_expr(
                naga::Expression::As {
                    expr,
                    kind: naga::ScalarKind::Sint,
                    convert: Some(4),
                },
                span,
            ),
            Coercion::IntToFloat | Coercion::UintToFloat => self.append_expr(
                naga::Expression::As {
                    expr,
                    kind: naga::ScalarKind::Float,
                    convert: Some(4),
                },
                span,
            ),
            Coercion::FloatToDouble | Coercion::IntToDouble | Coercion::UintToDouble => self
                .append_expr(
                    naga::Expression::As {
                        expr,
                        kind: naga::ScalarKind::Float,
                        convert: Some(8),
                    },
                    span,
                ),
            Coercion::ScalarSplat(vec_size) => match stage.types.get(from_ty) {
                Type::Scalar(_) => self.append_expr(
                    naga::Expression::Splat {
                        size: emit_vec_size(vec_size),
                        value: expr,
                    },
                    span,
                ),
                other => {
                    self.push_emit_error(
                        span,
                        format!(
                            "scalar splat coercion applied to non-scalar type ({})",
                            describe_hir_type(other)
                        ),
                    );
                    expr
                }
            },
            Coercion::BoolToU32
            | Coercion::U32ToBool
            | Coercion::BoolToI32
            | Coercion::I32ToBool => self.emit_bool_int_coercion(expr, from_ty, to_ty, kind, span),
            Coercion::WidenToVec4 => self.emit_widen_to_vec4(expr, from_ty, to_ty, span),
        }
    }

    fn emit_bool_int_coercion(
        &mut self,
        expr: naga::Handle<naga::Expression>,
        from_ty: TypeId,
        to_ty: TypeId,
        kind: Coercion,
        span: Span,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        match (stage.types.get(from_ty), stage.types.get(to_ty)) {
            (Type::Struct(from_s), Type::Struct(to_s))
                if from_s.fields.len() == to_s.fields.len() =>
            {
                let mut components = Vec::with_capacity(from_s.fields.len());
                for (i, (ff, tf)) in from_s.fields.iter().zip(to_s.fields.iter()).enumerate() {
                    let field_val = self.append_expr(
                        naga::Expression::AccessIndex {
                            base: expr,
                            index: i as u32,
                        },
                        span,
                    );
                    let converted = if ff.ty != tf.ty {
                        self.emit_bool_int_coercion(field_val, ff.ty, tf.ty, kind, span)
                    } else {
                        field_val
                    };
                    components.push(converted);
                }
                let naga_ty = self.mod_ctx.emit_type(to_ty, &stage.types);
                self.append_expr(
                    naga::Expression::Compose {
                        ty: naga_ty,
                        components,
                    },
                    span,
                )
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
                let mut components = Vec::with_capacity(*n as usize);
                for i in 0..*n {
                    let elem_val = self.append_expr(
                        naga::Expression::AccessIndex {
                            base: expr,
                            index: i,
                        },
                        span,
                    );
                    let converted = if from_elem != to_elem {
                        self.emit_bool_int_coercion(elem_val, *from_elem, *to_elem, kind, span)
                    } else {
                        elem_val
                    };
                    components.push(converted);
                }
                let naga_ty = self.mod_ctx.emit_type(to_ty, &stage.types);
                self.append_expr(
                    naga::Expression::Compose {
                        ty: naga_ty,
                        components,
                    },
                    span,
                )
            }
            _ => {
                let vec_size = match stage.types.get(from_ty) {
                    Type::Vector { size, .. } => Some(emit_vec_size(*size)),
                    _ => None,
                };
                match kind {
                    Coercion::BoolToU32 => self.convert_scalar_or_vec(
                        expr,
                        ScalarTy::Bool,
                        ScalarTy::U32,
                        vec_size,
                        span,
                    ),
                    Coercion::BoolToI32 => self.convert_scalar_or_vec(
                        expr,
                        ScalarTy::Bool,
                        ScalarTy::I32,
                        vec_size,
                        span,
                    ),
                    Coercion::U32ToBool => self.convert_scalar_or_vec(
                        expr,
                        ScalarTy::U32,
                        ScalarTy::Bool,
                        vec_size,
                        span,
                    ),
                    Coercion::I32ToBool => self.convert_scalar_or_vec(
                        expr,
                        ScalarTy::I32,
                        ScalarTy::Bool,
                        vec_size,
                        span,
                    ),
                    _ => expr,
                }
            }
        }
    }

    fn emit_widen_to_vec4(
        &mut self,
        expr: naga::Handle<naga::Expression>,
        from_ty: TypeId,
        to_ty: TypeId,
        span: Span,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        let scalar = stage
            .types
            .get(from_ty)
            .scalar()
            .or_else(|| stage.types.get(to_ty).scalar())
            .unwrap_or(ScalarTy::F32);
        let to_naga_ty = self.mod_ctx.emit_type(to_ty, &stage.types);
        match stage.types.get(from_ty) {
            Type::Scalar(_) => {
                let zero = self.emit_scalar_literal(scalar, 0, span);
                let one = self.emit_scalar_literal(scalar, 1, span);
                self.append_expr(
                    naga::Expression::Compose {
                        ty: to_naga_ty,
                        components: vec![expr, zero, zero, one],
                    },
                    span,
                )
            }
            Type::Vector {
                size: VecSize::Two, ..
            } => {
                let zero = self.emit_scalar_literal(scalar, 0, span);
                let one = self.emit_scalar_literal(scalar, 1, span);
                self.append_expr(
                    naga::Expression::Compose {
                        ty: to_naga_ty,
                        components: vec![expr, zero, one],
                    },
                    span,
                )
            }
            Type::Vector {
                size: VecSize::Three,
                ..
            } => {
                let one = self.emit_scalar_literal(scalar, 1, span);
                self.append_expr(
                    naga::Expression::Compose {
                        ty: to_naga_ty,
                        components: vec![expr, one],
                    },
                    span,
                )
            }
            other => {
                self.push_emit_error(
                    span,
                    format!(
                        "widen-to-vec4 coercion applied to unsupported type ({})",
                        describe_hir_type(other)
                    ),
                );
                expr
            }
        }
    }

    fn emit_const_val(
        &mut self,
        val: &ConstValue,
        ty: TypeId,
        span: Span,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        match *val {
            ConstValue::Bool(b) => {
                self.append_expr(naga::Expression::Literal(naga::Literal::Bool(b)), span)
            }
            ConstValue::I32(v) => {
                self.append_expr(naga::Expression::Literal(naga::Literal::I32(v)), span)
            }
            ConstValue::U32(v) => {
                self.append_expr(naga::Expression::Literal(naga::Literal::U32(v)), span)
            }
            ConstValue::F32(v) => {
                if v.is_finite() {
                    self.append_expr(naga::Expression::Literal(naga::Literal::F32(v)), span)
                } else {
                    // Naga rejects non-finite float literals; synthesize via runtime division.
                    let num = if v.is_nan() {
                        0.0_f32
                    } else if v.is_sign_positive() {
                        1.0_f32
                    } else {
                        -1.0_f32
                    };
                    let lhs =
                        self.append_expr(naga::Expression::Literal(naga::Literal::F32(num)), span);
                    let rhs = self
                        .append_expr(naga::Expression::Literal(naga::Literal::F32(0.0_f32)), span);
                    self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Divide,
                            left: lhs,
                            right: rhs,
                        },
                        span,
                    )
                }
            }
            ConstValue::F64(v) => {
                if v.is_finite() {
                    self.append_expr(naga::Expression::Literal(naga::Literal::F64(v)), span)
                } else {
                    let num = if v.is_nan() {
                        0.0_f64
                    } else if v.is_sign_positive() {
                        1.0_f64
                    } else {
                        -1.0_f64
                    };
                    let lhs =
                        self.append_expr(naga::Expression::Literal(naga::Literal::F64(num)), span);
                    let rhs = self
                        .append_expr(naga::Expression::Literal(naga::Literal::F64(0.0_f64)), span);
                    self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Divide,
                            left: lhs,
                            right: rhs,
                        },
                        span,
                    )
                }
            }
            ConstValue::Composite {
                ty: comp_ty,
                elements: _,
            } => {
                let target_ty = if matches!(stage.types.get(comp_ty), Type::Void) {
                    ty
                } else {
                    comp_ty
                };
                let c = self
                    .mod_ctx
                    .emit_const_global(None, val, target_ty, &stage.types);
                self.append_expr(naga::Expression::Constant(c), span)
            }
        }
    }

    fn emit_symbol_ptr(
        &mut self,
        sym_id: SymbolId,
        span: Span,
    ) -> Option<naga::Handle<naga::Expression>> {
        if let Some(&lv) = self.locals.get(&sym_id) {
            return Some(self.append_expr(naga::Expression::LocalVariable(lv), span));
        }
        if let Some(&arg_h) = self.arg_handles.get(&sym_id) {
            if self.is_pointer_arg_expr(arg_h) {
                return Some(arg_h);
            }
            return None;
        }
        if let Some(&gv) = self.mod_ctx.global_map.get(&sym_id) {
            if self.mod_ctx.module.global_variables[gv].space == naga::AddressSpace::Handle {
                return None;
            }
            return Some(self.append_expr(naga::Expression::GlobalVariable(gv), span));
        }
        let stage = self.stage;
        match &stage.symbols.symbols.get(sym_id).kind {
            SymbolKind::UniformBlockMember { block, field_index }
            | SymbolKind::StorageBlockMember { block, field_index }
            | SymbolKind::InterfaceBlockMember { block, field_index } => {
                let block_ptr = self.emit_symbol_ptr(*block, span)?;
                Some(self.append_expr(
                    naga::Expression::AccessIndex {
                        base: block_ptr,
                        index: *field_index,
                    },
                    span,
                ))
            }
            _ => None,
        }
    }

    fn emit_symbol_rvalue(
        &mut self,
        sym_id: SymbolId,
        expr_ty: TypeId,
        span: Span,
    ) -> naga::Handle<naga::Expression> {
        if let Some(&value) = self.image_coord_captures.get(&sym_id) {
            return value;
        }
        if let Some(ptr) = self.emit_symbol_ptr(sym_id, span) {
            return self.append_expr(naga::Expression::Load { pointer: ptr }, span);
        }
        if let Some(&arg_h) = self.arg_handles.get(&sym_id) {
            return arg_h;
        }
        if let Some(&const_h) = self.mod_ctx.const_map.get(&sym_id) {
            return self.append_expr(naga::Expression::Constant(const_h), span);
        }
        if let Some(&gv) = self.mod_ctx.global_map.get(&sym_id) {
            return self.append_expr(naga::Expression::GlobalVariable(gv), span);
        }
        let stage = self.stage;
        let sym = stage.symbols.symbols.get(sym_id);
        if let SymbolKind::Const(val) = &sym.kind {
            return self.emit_const_val(val, expr_ty, span);
        }
        let sym_name = sym.name.clone();
        let is_combined = matches!(sym.kind, SymbolKind::CombinedSampler)
            || matches!(stage.types.get(expr_ty), Type::CombinedSampler { .. });
        let msg = if is_combined {
            format!("unlowered combined sampler symbol '{sym_name}' reached Naga emit")
        } else {
            format!(
                "unresolved symbol '{sym_name}' has no emitted local, argument, constant, or global"
            )
        };
        self.push_emit_error(span, msg);
        self.emit_error_placeholder(expr_ty, span)
    }

    fn is_pointer_arg_expr(&self, handle: naga::Handle<naga::Expression>) -> bool {
        let naga::Expression::FunctionArgument(idx) = self.func.expressions[handle] else {
            return false;
        };
        let Some(arg) = self.func.arguments.get(idx as usize) else {
            return false;
        };
        matches!(
            self.mod_ctx.module.types[arg.ty].inner,
            naga::TypeInner::Pointer { .. } | naga::TypeInner::ValuePointer { .. }
        )
    }

    fn emit_unary(
        &mut self,
        op: UnaryOp,
        operand: HirExprId,
        expr_ty: TypeId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        let op_ty = stage.exprs.get(operand).ty;
        match op {
            UnaryOp::Plus => self.emit_rvalue(operand, block),
            UnaryOp::Neg => {
                let val = self.emit_rvalue(operand, block);
                // WARN(spec-reading): lowers unary negation on uint/uvec/matrix to 0 - val because Naga Negate rejects them, GLSL 4.60 §5.9
                let needs_zero_sub = matches!(
                    stage.types.get(op_ty),
                    Type::Scalar(ScalarTy::U32)
                        | Type::Vector {
                            scalar: ScalarTy::U32,
                            ..
                        }
                        | Type::Matrix { .. }
                );
                if needs_zero_sub {
                    let zero = self.emit_zero_of(op_ty, span);
                    self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Subtract,
                            left: zero,
                            right: val,
                        },
                        span,
                    )
                } else {
                    self.append_expr(
                        naga::Expression::Unary {
                            op: naga::UnaryOperator::Negate,
                            expr: val,
                        },
                        span,
                    )
                }
            }
            UnaryOp::Not => {
                let val = self.emit_rvalue(operand, block);
                self.append_expr(
                    naga::Expression::Unary {
                        op: naga::UnaryOperator::LogicalNot,
                        expr: val,
                    },
                    span,
                )
            }
            UnaryOp::BitNot => {
                let val = self.emit_rvalue(operand, block);
                self.append_expr(
                    naga::Expression::Unary {
                        op: naga::UnaryOperator::BitwiseNot,
                        expr: val,
                    },
                    span,
                )
            }
            UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec => {
                let bin_op = if matches!(op, UnaryOp::PreInc | UnaryOp::PostInc) {
                    naga::BinaryOperator::Add
                } else {
                    naga::BinaryOperator::Subtract
                };
                let is_pre = matches!(op, UnaryOp::PreInc | UnaryOp::PreDec);
                let one = self.emit_one_of(expr_ty, span);

                if let Some(ptr) = self.emit_lvalue_ptr(operand, block) {
                    let old_val = self.append_expr(naga::Expression::Load { pointer: ptr }, span);
                    let new_val = self.append_expr(
                        naga::Expression::Binary {
                            op: bin_op,
                            left: old_val,
                            right: one,
                        },
                        span,
                    );
                    self.flush_emit(block);
                    block.push(
                        naga::Statement::Store {
                            pointer: ptr,
                            value: new_val,
                        },
                        ModuleContext::naga_span(span),
                    );
                    return if is_pre { new_val } else { old_val };
                }

                if let Some((root_base, indices, len)) = self.peel_swizzle_chain(operand)
                    && let Some(base_ptr) = self.emit_lvalue_ptr(root_base, block)
                {
                    let base_val =
                        self.append_expr(naga::Expression::Load { pointer: base_ptr }, span);
                    let old_val = self.extract_swizzle_from_val(
                        base_val,
                        stage.exprs.get(root_base).ty,
                        indices,
                        len,
                        span,
                    );
                    let new_val = self.append_expr(
                        naga::Expression::Binary {
                            op: bin_op,
                            left: old_val,
                            right: one,
                        },
                        span,
                    );
                    self.store_swizzle_components(base_ptr, new_val, indices, len, span, block);
                    return if is_pre { new_val } else { old_val };
                }

                self.push_emit_error(span, "increment/decrement operand is not a writable lvalue");
                let old_val = self.emit_rvalue(operand, block);
                let new_val = self.append_expr(
                    naga::Expression::Binary {
                        op: bin_op,
                        left: old_val,
                        right: one,
                    },
                    span,
                );
                if is_pre { new_val } else { old_val }
            }
        }
    }

    fn emit_binary(
        &mut self,
        op: BinaryOp,
        lhs: HirExprId,
        rhs: HirExprId,
        expr_ty: TypeId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        if matches!(op, BinaryOp::LogAnd | BinaryOp::LogOr) && self.expr_has_side_effects(rhs) {
            return self.emit_short_circuit(op, lhs, rhs, span, block);
        }
        let lhs_ty = stage.exprs.get(lhs).ty;
        let rhs_ty = stage.exprs.get(rhs).ty;
        let lhs_val = self.emit_rvalue(lhs, block);
        let rhs_val = self.emit_rvalue(rhs, block);
        self.emit_binary_values(op, lhs_val, lhs_ty, rhs_val, rhs_ty, expr_ty, span)
    }

    fn emit_short_circuit(
        &mut self,
        op: BinaryOp,
        lhs: HirExprId,
        rhs: HirExprId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let bool_ty = self.mod_ctx.insert_scalar_type(ScalarTy::Bool);
        let res_local = self.alloc_temp_local(bool_ty, None, span);
        let res_ptr = self.append_expr(naga::Expression::LocalVariable(res_local), span);

        let lhs_val = self.emit_rvalue(lhs, block);
        self.flush_emit(block);
        let naga_span = ModuleContext::naga_span(span);
        block.push(
            naga::Statement::Store {
                pointer: res_ptr,
                value: lhs_val,
            },
            naga_span,
        );

        let mut rhs_block = naga::Block::new();
        let rhs_val = self.emit_rvalue(rhs, &mut rhs_block);
        self.flush_emit(&mut rhs_block);
        rhs_block.push(
            naga::Statement::Store {
                pointer: res_ptr,
                value: rhs_val,
            },
            naga_span,
        );

        let (accept, reject) = if op == BinaryOp::LogAnd {
            (rhs_block, naga::Block::new())
        } else {
            (naga::Block::new(), rhs_block)
        };
        block.push(
            naga::Statement::If {
                condition: lhs_val,
                accept,
                reject,
            },
            naga_span,
        );
        self.append_expr(naga::Expression::Load { pointer: res_ptr }, span)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_binary_values(
        &mut self,
        op: BinaryOp,
        mut lhs_val: naga::Handle<naga::Expression>,
        lhs_ty: TypeId,
        mut rhs_val: naga::Handle<naga::Expression>,
        rhs_ty: TypeId,
        expr_ty: TypeId,
        span: Span,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        let l_t = stage.types.get(lhs_ty);
        let r_t = stage.types.get(rhs_ty);

        if matches!(op, BinaryOp::Eq | BinaryOp::Ne) {
            return self.emit_equality(op == BinaryOp::Eq, lhs_val, lhs_ty, rhs_val, expr_ty, span);
        }

        if op == BinaryOp::LogXor {
            // WARN(spec-reading): lowers logical XOR (^^) on bools to BinaryOperator::NotEqual because Naga ExclusiveOr rejects Bool, GLSL 4.60 §5.9
            return self.append_expr(
                naga::Expression::Binary {
                    op: naga::BinaryOperator::NotEqual,
                    left: lhs_val,
                    right: rhs_val,
                },
                span,
            );
        }

        // WARN(spec-reading): splats scalar shift count to vector width and casts signed i32 shift count to u32, GLSL 4.60 §5.9
        if matches!(op, BinaryOp::Shl | BinaryOp::Shr) {
            if let (Type::Vector { size, .. }, Type::Scalar(_)) = (l_t, r_t) {
                rhs_val = self.append_expr(
                    naga::Expression::Splat {
                        size: emit_vec_size(*size),
                        value: rhs_val,
                    },
                    span,
                );
            }
            if r_t.scalar() == Some(ScalarTy::I32) {
                rhs_val = self.append_expr(
                    naga::Expression::As {
                        expr: rhs_val,
                        kind: naga::ScalarKind::Uint,
                        convert: Some(4),
                    },
                    span,
                );
            }
            let naga_op = if op == BinaryOp::Shl {
                naga::BinaryOperator::ShiftLeft
            } else {
                naga::BinaryOperator::ShiftRight
            };
            return self.append_expr(
                naga::Expression::Binary {
                    op: naga_op,
                    left: lhs_val,
                    right: rhs_val,
                },
                span,
            );
        }

        // GLSL allows component-wise matrix +/-/div with scalars and matrix/matrix div.
        if matches!(l_t, Type::Matrix { .. }) || matches!(r_t, Type::Matrix { .. }) {
            match op {
                BinaryOp::Mul => {
                    return self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Multiply,
                            left: lhs_val,
                            right: rhs_val,
                        },
                        span,
                    );
                }
                BinaryOp::Add | BinaryOp::Sub => {
                    let naga_op = if op == BinaryOp::Add {
                        naga::BinaryOperator::Add
                    } else {
                        naga::BinaryOperator::Subtract
                    };
                    if let (Type::Matrix { cols, rows, .. }, Type::Scalar(_)) = (l_t, r_t) {
                        rhs_val = self.splat_scalar_to_matrix(rhs_val, lhs_ty, *cols, *rows, span);
                    } else if let (Type::Scalar(_), Type::Matrix { cols, rows, .. }) = (l_t, r_t) {
                        lhs_val = self.splat_scalar_to_matrix(lhs_val, rhs_ty, *cols, *rows, span);
                    }
                    return self.append_expr(
                        naga::Expression::Binary {
                            op: naga_op,
                            left: lhs_val,
                            right: rhs_val,
                        },
                        span,
                    );
                }
                BinaryOp::Div => {
                    return self.emit_matrix_component_div(
                        lhs_val, lhs_ty, rhs_val, rhs_ty, expr_ty, span,
                    );
                }
                _ => {}
            }
        }

        if op != BinaryOp::Mul {
            match (l_t, r_t) {
                (Type::Vector { size, .. }, Type::Scalar(_)) => {
                    rhs_val = self.append_expr(
                        naga::Expression::Splat {
                            size: emit_vec_size(*size),
                            value: rhs_val,
                        },
                        span,
                    );
                }
                (Type::Scalar(_), Type::Vector { size, .. }) => {
                    lhs_val = self.append_expr(
                        naga::Expression::Splat {
                            size: emit_vec_size(*size),
                            value: lhs_val,
                        },
                        span,
                    );
                }
                _ => {}
            }
        }

        let naga_op = match op {
            BinaryOp::Add => naga::BinaryOperator::Add,
            BinaryOp::Sub => naga::BinaryOperator::Subtract,
            BinaryOp::Mul => naga::BinaryOperator::Multiply,
            BinaryOp::Div => naga::BinaryOperator::Divide,
            BinaryOp::Mod => naga::BinaryOperator::Modulo,
            BinaryOp::Lt => naga::BinaryOperator::Less,
            BinaryOp::Gt => naga::BinaryOperator::Greater,
            BinaryOp::Le => naga::BinaryOperator::LessEqual,
            BinaryOp::Ge => naga::BinaryOperator::GreaterEqual,
            BinaryOp::BitAnd => naga::BinaryOperator::And,
            BinaryOp::BitXor => naga::BinaryOperator::ExclusiveOr,
            BinaryOp::BitOr => naga::BinaryOperator::InclusiveOr,
            BinaryOp::LogAnd => naga::BinaryOperator::LogicalAnd,
            BinaryOp::LogOr => naga::BinaryOperator::LogicalOr,
            BinaryOp::Eq => naga::BinaryOperator::Equal,
            BinaryOp::Ne | BinaryOp::LogXor => naga::BinaryOperator::NotEqual,
            BinaryOp::Shl => naga::BinaryOperator::ShiftLeft,
            BinaryOp::Shr => naga::BinaryOperator::ShiftRight,
        };
        self.append_expr(
            naga::Expression::Binary {
                op: naga_op,
                left: lhs_val,
                right: rhs_val,
            },
            span,
        )
    }

    fn emit_equality(
        &mut self,
        is_eq: bool,
        lhs_val: naga::Handle<naga::Expression>,
        op_ty: TypeId,
        rhs_val: naga::Handle<naga::Expression>,
        res_ty: TypeId,
        span: Span,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        let cmp_op = if is_eq {
            naga::BinaryOperator::Equal
        } else {
            naga::BinaryOperator::NotEqual
        };
        let combine_op = if is_eq {
            naga::BinaryOperator::LogicalAnd
        } else {
            naga::BinaryOperator::LogicalOr
        };

        // WARN(spec-reading): lowers aggregate ==/!= to component-wise comparisons reduced by All/Any and LogicalAnd/LogicalOr, GLSL 4.60 §5.9
        match stage.types.get(op_ty) {
            Type::Scalar(_) => self.append_expr(
                naga::Expression::Binary {
                    op: cmp_op,
                    left: lhs_val,
                    right: rhs_val,
                },
                span,
            ),
            Type::Vector { .. } => {
                let vec_cmp = self.append_expr(
                    naga::Expression::Binary {
                        op: cmp_op,
                        left: lhs_val,
                        right: rhs_val,
                    },
                    span,
                );
                if matches!(stage.types.get(res_ty), Type::Vector { .. }) {
                    vec_cmp
                } else {
                    let fun = if is_eq {
                        naga::RelationalFunction::All
                    } else {
                        naga::RelationalFunction::Any
                    };
                    self.append_expr(
                        naga::Expression::Relational {
                            fun,
                            argument: vec_cmp,
                        },
                        span,
                    )
                }
            }
            Type::Matrix { cols, .. } => {
                let mut acc: Option<naga::Handle<naga::Expression>> = None;
                for c in 0..cols.count() {
                    let lc = self.append_expr(
                        naga::Expression::AccessIndex {
                            base: lhs_val,
                            index: c,
                        },
                        span,
                    );
                    let rc = self.append_expr(
                        naga::Expression::AccessIndex {
                            base: rhs_val,
                            index: c,
                        },
                        span,
                    );
                    let vec_cmp = self.append_expr(
                        naga::Expression::Binary {
                            op: cmp_op,
                            left: lc,
                            right: rc,
                        },
                        span,
                    );
                    let fun = if is_eq {
                        naga::RelationalFunction::All
                    } else {
                        naga::RelationalFunction::Any
                    };
                    let col_bool = self.append_expr(
                        naga::Expression::Relational {
                            fun,
                            argument: vec_cmp,
                        },
                        span,
                    );
                    acc = Some(match acc {
                        None => col_bool,
                        Some(prev) => self.append_expr(
                            naga::Expression::Binary {
                                op: combine_op,
                                left: prev,
                                right: col_bool,
                            },
                            span,
                        ),
                    });
                }
                acc.unwrap_or_else(|| {
                    self.append_expr(naga::Expression::Literal(naga::Literal::Bool(is_eq)), span)
                })
            }
            Type::Array {
                elem,
                size: ArraySize::Constant(n),
                ..
            } => {
                let mut acc: Option<naga::Handle<naga::Expression>> = None;
                for i in 0..*n {
                    let le = self.append_expr(
                        naga::Expression::AccessIndex {
                            base: lhs_val,
                            index: i,
                        },
                        span,
                    );
                    let re = self.append_expr(
                        naga::Expression::AccessIndex {
                            base: rhs_val,
                            index: i,
                        },
                        span,
                    );
                    let elem_bool = self.emit_equality(is_eq, le, *elem, re, res_ty, span);
                    acc = Some(match acc {
                        None => elem_bool,
                        Some(prev) => self.append_expr(
                            naga::Expression::Binary {
                                op: combine_op,
                                left: prev,
                                right: elem_bool,
                            },
                            span,
                        ),
                    });
                }
                acc.unwrap_or_else(|| {
                    self.push_emit_error(span, "equality comparison on empty array");
                    self.append_expr(naga::Expression::Literal(naga::Literal::Bool(is_eq)), span)
                })
            }
            Type::Struct(def) => {
                let mut acc: Option<naga::Handle<naga::Expression>> = None;
                for (i, field) in def.fields.iter().enumerate() {
                    let lf = self.append_expr(
                        naga::Expression::AccessIndex {
                            base: lhs_val,
                            index: i as u32,
                        },
                        span,
                    );
                    let rf = self.append_expr(
                        naga::Expression::AccessIndex {
                            base: rhs_val,
                            index: i as u32,
                        },
                        span,
                    );
                    let field_bool = self.emit_equality(is_eq, lf, field.ty, rf, res_ty, span);
                    acc = Some(match acc {
                        None => field_bool,
                        Some(prev) => self.append_expr(
                            naga::Expression::Binary {
                                op: combine_op,
                                left: prev,
                                right: field_bool,
                            },
                            span,
                        ),
                    });
                }
                acc.unwrap_or_else(|| {
                    self.push_emit_error(span, "equality comparison on empty struct");
                    self.append_expr(naga::Expression::Literal(naga::Literal::Bool(is_eq)), span)
                })
            }
            other => {
                self.push_emit_error(
                    span,
                    format!(
                        "equality comparison on unsupported type ({})",
                        describe_hir_type(other)
                    ),
                );
                self.append_expr(naga::Expression::Literal(naga::Literal::Bool(is_eq)), span)
            }
        }
    }

    fn emit_matrix_component_div(
        &mut self,
        lhs_val: naga::Handle<naga::Expression>,
        lhs_ty: TypeId,
        rhs_val: naga::Handle<naga::Expression>,
        rhs_ty: TypeId,
        expr_ty: TypeId,
        span: Span,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        let (cols, rows) = match stage.types.get(expr_ty) {
            Type::Matrix { cols, rows, .. } => (*cols, *rows),
            other => {
                self.push_emit_error(
                    span,
                    format!(
                        "matrix component division result is not a matrix ({})",
                        describe_hir_type(other)
                    ),
                );
                return lhs_val;
            }
        };
        let l_is_mat = matches!(stage.types.get(lhs_ty), Type::Matrix { .. });
        let r_is_mat = matches!(stage.types.get(rhs_ty), Type::Matrix { .. });
        let l_splat = if !l_is_mat {
            Some(self.append_expr(
                naga::Expression::Splat {
                    size: emit_vec_size(rows),
                    value: lhs_val,
                },
                span,
            ))
        } else {
            None
        };
        let r_splat = if !r_is_mat {
            Some(self.append_expr(
                naga::Expression::Splat {
                    size: emit_vec_size(rows),
                    value: rhs_val,
                },
                span,
            ))
        } else {
            None
        };
        let mut col_vals = Vec::with_capacity(cols.count() as usize);
        for c in 0..cols.count() {
            let lc = match l_splat {
                Some(v) => v,
                None => self.append_expr(
                    naga::Expression::AccessIndex {
                        base: lhs_val,
                        index: c,
                    },
                    span,
                ),
            };
            let rc = match r_splat {
                Some(v) => v,
                None => self.append_expr(
                    naga::Expression::AccessIndex {
                        base: rhs_val,
                        index: c,
                    },
                    span,
                ),
            };
            col_vals.push(self.append_expr(
                naga::Expression::Binary {
                    op: naga::BinaryOperator::Divide,
                    left: lc,
                    right: rc,
                },
                span,
            ));
        }
        let mat_naga_ty = self.mod_ctx.emit_type(expr_ty, &stage.types);
        self.append_expr(
            naga::Expression::Compose {
                ty: mat_naga_ty,
                components: col_vals,
            },
            span,
        )
    }

    fn emit_assign(
        &mut self,
        op: AssignOp,
        lhs: HirExprId,
        rhs: HirExprId,
        expr_ty: TypeId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        // WARN(spec-reading): evaluates LHS lvalue target (and pre-RHS value for compound assign) before RHS, GLSL 4.60 §5.8
        let target = self.resolve_lvalue_target(lhs, block);
        let Some(bin_op) = op.to_binary_op() else {
            if target.is_some() {
                self.flush_emit(block);
            }
            let rhs_val = self.emit_rvalue(rhs, block);
            match target {
                Some(t) => self.store_lvalue_target(t, rhs_val, span, block),
                None => self.push_emit_error(span, "assignment target is not a writable lvalue"),
            }
            return rhs_val;
        };

        let lhs_ty = stage.exprs.get(lhs).ty;
        let rhs_ty = stage.exprs.get(rhs).ty;

        match target {
            Some(LvalueTarget::Ptr(ptr)) => {
                let lhs_val = self.append_expr(naga::Expression::Load { pointer: ptr }, span);
                self.flush_emit(block);
                let rhs_val = self.emit_rvalue(rhs, block);
                let result = self
                    .emit_binary_values(bin_op, lhs_val, lhs_ty, rhs_val, rhs_ty, expr_ty, span);
                self.flush_emit(block);
                block.push(
                    naga::Statement::Store {
                        pointer: ptr,
                        value: result,
                    },
                    ModuleContext::naga_span(span),
                );
                result
            }
            Some(LvalueTarget::Swizzle {
                base_ptr,
                root_ty,
                indices,
                len,
            }) => {
                let base_val = self.append_expr(naga::Expression::Load { pointer: base_ptr }, span);
                let lhs_val = self.extract_swizzle_from_val(base_val, root_ty, indices, len, span);
                self.flush_emit(block);
                let rhs_val = self.emit_rvalue(rhs, block);
                let result = self
                    .emit_binary_values(bin_op, lhs_val, lhs_ty, rhs_val, rhs_ty, expr_ty, span);
                self.store_swizzle_components(base_ptr, result, indices, len, span, block);
                result
            }
            None => {
                self.push_emit_error(span, "compound assignment target is not a writable lvalue");
                let lhs_val = self.emit_rvalue(lhs, block);
                let rhs_val = self.emit_rvalue(rhs, block);
                self.emit_binary_values(bin_op, lhs_val, lhs_ty, rhs_val, rhs_ty, expr_ty, span)
            }
        }
    }

    fn emit_ternary(
        &mut self,
        cond: HirExprId,
        then_expr: HirExprId,
        else_expr: HirExprId,
        expr_ty: TypeId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        let is_select_ty = matches!(
            stage.types.get(expr_ty),
            Type::Scalar(_) | Type::Vector { .. }
        );
        if is_select_ty
            && !self.expr_has_side_effects(then_expr)
            && !self.expr_has_side_effects(else_expr)
        {
            let cond_val = self.emit_rvalue(cond, block);
            let accept = self.emit_rvalue(then_expr, block);
            let reject = self.emit_rvalue(else_expr, block);
            return self.append_expr(
                naga::Expression::Select {
                    condition: cond_val,
                    accept,
                    reject,
                },
                span,
            );
        }

        let naga_span = ModuleContext::naga_span(span);

        if matches!(stage.types.get(expr_ty), Type::Void) {
            let cond_val = self.emit_rvalue(cond, block);
            self.flush_emit(block);
            let mut accept = naga::Block::new();
            let _ = self.emit_rvalue(then_expr, &mut accept);
            self.flush_emit(&mut accept);
            let mut reject = naga::Block::new();
            let _ = self.emit_rvalue(else_expr, &mut reject);
            self.flush_emit(&mut reject);
            block.push(
                naga::Statement::If {
                    condition: cond_val,
                    accept,
                    reject,
                },
                naga_span,
            );
            // GLSL 4.60 §5.7: void ternary produces no value; dummy handle is unused.
            return self.append_expr(naga::Expression::Literal(naga::Literal::Bool(false)), span);
        }

        // Non-constructible types cannot be stored in a Naga LocalVariable.
        if !is_constructible_type(expr_ty, &stage.types, 0) {
            let ty_desc = describe_hir_type(stage.types.get(expr_ty));
            let msg = if matches!(stage.types.get(expr_ty), Type::CombinedSampler { .. }) {
                "unlowered combined-sampler ternary expression reached Naga emit".to_owned()
            } else if is_handle_hir_type(stage.types.get(expr_ty)) {
                format!("conditional {ty_desc} handle must be lowered before Naga emit")
            } else {
                format!(
                    "ternary expression on non-constructible type ({ty_desc}) cannot be emitted"
                )
            };
            self.push_emit_error(span, msg);
            return self.emit_error_placeholder(expr_ty, span);
        }

        let cond_val = self.emit_rvalue(cond, block);
        let res_ty = self.mod_ctx.emit_type(expr_ty, &stage.types);
        let res_local = self.alloc_temp_local(res_ty, None, span);
        let res_ptr = self.append_expr(naga::Expression::LocalVariable(res_local), span);
        self.flush_emit(block);

        let mut accept = naga::Block::new();
        let then_val = self.emit_rvalue(then_expr, &mut accept);
        self.flush_emit(&mut accept);
        accept.push(
            naga::Statement::Store {
                pointer: res_ptr,
                value: then_val,
            },
            naga_span,
        );

        let mut reject = naga::Block::new();
        let else_val = self.emit_rvalue(else_expr, &mut reject);
        self.flush_emit(&mut reject);
        reject.push(
            naga::Statement::Store {
                pointer: res_ptr,
                value: else_val,
            },
            naga_span,
        );

        block.push(
            naga::Statement::If {
                condition: cond_val,
                accept,
                reject,
            },
            naga_span,
        );
        self.append_expr(naga::Expression::Load { pointer: res_ptr }, span)
    }

    fn emit_index_rvalue(
        &mut self,
        base: HirExprId,
        index: HirExprId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        let base_ty = stage.exprs.get(base).ty;

        if let Some(base_ptr) = self.emit_lvalue_ptr(base, block) {
            let elem_ptr = if let Some(c) = self.try_const_index(index, base_ty) {
                self.append_expr(
                    naga::Expression::AccessIndex {
                        base: base_ptr,
                        index: c,
                    },
                    span,
                )
            } else {
                let idx_val = self.emit_rvalue(index, block);
                self.append_expr(
                    naga::Expression::Access {
                        base: base_ptr,
                        index: idx_val,
                    },
                    span,
                )
            };
            return self.append_expr(naga::Expression::Load { pointer: elem_ptr }, span);
        }

        // Non-pointer arrays of non-constructible non-handle elements cannot be spilled or indexed.
        if let Type::Array { elem, .. } = stage.types.get(base_ty)
            && !is_constructible_type(base_ty, &stage.types, 0)
            && !is_handle_hir_type(stage.types.get(*elem))
        {
            let elem_ty = *elem;
            let msg = if matches!(stage.types.get(elem_ty), Type::CombinedSampler { .. }) {
                "unlowered combined-sampler array index reached Naga emit".to_owned()
            } else {
                format!(
                    "cannot index non-pointer non-constructible array (element type: {})",
                    describe_hir_type(stage.types.get(elem_ty))
                )
            };
            self.push_emit_error(span, msg);
            if self.expr_has_side_effects(index) {
                let _ = self.emit_rvalue(index, block);
            }
            return self.emit_error_placeholder(elem_ty, span);
        }

        if let Some(c) = self.try_const_index(index, base_ty) {
            let base_val = self.emit_rvalue(base, block);
            return self.append_expr(
                naga::Expression::AccessIndex {
                    base: base_val,
                    index: c,
                },
                span,
            );
        }

        // Naga forbids dynamic Access on non-pointer Matrix (and backends prefer spill for Array).
        if matches!(
            stage.types.get(base_ty),
            Type::Matrix { .. } | Type::Array { .. }
        ) && is_constructible_type(base_ty, &stage.types, 0)
        {
            let base_val = self.emit_rvalue(base, block);
            let base_naga_ty = self.mod_ctx.emit_type(base_ty, &stage.types);
            let temp = self.alloc_temp_local(base_naga_ty, None, span);
            let temp_ptr = self.append_expr(naga::Expression::LocalVariable(temp), span);
            self.flush_emit(block);
            block.push(
                naga::Statement::Store {
                    pointer: temp_ptr,
                    value: base_val,
                },
                ModuleContext::naga_span(span),
            );
            let idx_val = self.emit_rvalue(index, block);
            let elem_ptr = self.append_expr(
                naga::Expression::Access {
                    base: temp_ptr,
                    index: idx_val,
                },
                span,
            );
            return self.append_expr(naga::Expression::Load { pointer: elem_ptr }, span);
        }

        let base_val = self.emit_rvalue(base, block);
        let idx_val = self.emit_rvalue(index, block);
        self.append_expr(
            naga::Expression::Access {
                base: base_val,
                index: idx_val,
            },
            span,
        )
    }

    fn emit_field_rvalue(
        &mut self,
        base: HirExprId,
        field_index: u32,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        if let Some(base_ptr) = self.emit_lvalue_ptr(base, block) {
            let field_ptr = self.append_expr(
                naga::Expression::AccessIndex {
                    base: base_ptr,
                    index: field_index,
                },
                span,
            );
            return self.append_expr(naga::Expression::Load { pointer: field_ptr }, span);
        }
        let base_val = self.emit_rvalue(base, block);
        self.append_expr(
            naga::Expression::AccessIndex {
                base: base_val,
                index: field_index,
            },
            span,
        )
    }

    fn emit_swizzle_rvalue(
        &mut self,
        base: HirExprId,
        indices: [u8; 4],
        len: u8,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        let base_ty = stage.exprs.get(base).ty;

        if len == 1
            && let Some(base_ptr) = self.emit_lvalue_ptr(base, block)
        {
            let comp_ptr = match stage.types.get(base_ty) {
                Type::Scalar(_) => base_ptr,
                _ => self.append_expr(
                    naga::Expression::AccessIndex {
                        base: base_ptr,
                        index: u32::from(indices[0]),
                    },
                    span,
                ),
            };
            return self.append_expr(naga::Expression::Load { pointer: comp_ptr }, span);
        }

        let base_val = self.emit_rvalue(base, block);
        self.extract_swizzle_from_val(base_val, base_ty, indices, len, span)
    }

    fn extract_swizzle_from_val(
        &mut self,
        base_val: naga::Handle<naga::Expression>,
        base_ty: TypeId,
        indices: [u8; 4],
        len: u8,
        span: Span,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        match stage.types.get(base_ty) {
            Type::Scalar(_) => match len {
                1 => base_val,
                2..=4 => self.append_expr(
                    naga::Expression::Splat {
                        size: len_to_vector_size(len),
                        value: base_val,
                    },
                    span,
                ),
                _ => {
                    self.push_emit_error(span, format!("invalid scalar swizzle length {len}"));
                    base_val
                }
            },
            _ => match len {
                1 => self.append_expr(
                    naga::Expression::AccessIndex {
                        base: base_val,
                        index: u32::from(indices[0]),
                    },
                    span,
                ),
                2..=4 => {
                    let pattern = [
                        swizzle_component(indices[0]),
                        swizzle_component(indices[1]),
                        swizzle_component(indices[2]),
                        swizzle_component(indices[3]),
                    ];
                    self.append_expr(
                        naga::Expression::Swizzle {
                            size: len_to_vector_size(len),
                            vector: base_val,
                            pattern,
                        },
                        span,
                    )
                }
                _ => {
                    self.push_emit_error(span, format!("invalid vector swizzle length {len}"));
                    base_val
                }
            },
        }
    }

    fn emit_runtime_array_length(
        &mut self,
        array: HirExprId,
        expr_ty: TypeId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        let Some(ptr) = self.emit_lvalue_ptr(array, block) else {
            self.push_emit_error(
                span,
                "runtime array .length() operand is not a storage buffer pointer",
            );
            return self.emit_error_placeholder(expr_ty, span);
        };
        let u32_len = self.append_expr(naga::Expression::ArrayLength(ptr), span);
        if matches!(stage.types.get(expr_ty), Type::Scalar(ScalarTy::I32)) {
            self.append_expr(
                naga::Expression::As {
                    expr: u32_len,
                    kind: naga::ScalarKind::Sint,
                    convert: Some(4),
                },
                span,
            )
        } else {
            u32_len
        }
    }

    pub(crate) fn emit_compose(
        &mut self,
        ty: TypeId,
        components: &[HirExprId],
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        if components.is_empty() {
            self.push_emit_error(span, "empty constructor expression cannot be emitted");
            return self.emit_error_placeholder(ty, span);
        }

        match stage.types.get(ty).clone() {
            // WARN(spec-reading): scalar constructor extracts [0] from vectors and [0][0] from matrices before converting, GLSL 4.60 §5.4.1
            Type::Scalar(dst_scalar) => {
                let first_id = components[0];
                let first_ty = stage.exprs.get(first_id).ty;
                let mut val = self.emit_rvalue(first_id, block);
                let src_scalar = match stage.types.get(first_ty) {
                    Type::Scalar(s) => *s,
                    Type::Vector { scalar, .. } => {
                        val = self.append_expr(
                            naga::Expression::AccessIndex {
                                base: val,
                                index: 0,
                            },
                            span,
                        );
                        *scalar
                    }
                    Type::Matrix { scalar, .. } => {
                        let col0 = self.append_expr(
                            naga::Expression::AccessIndex {
                                base: val,
                                index: 0,
                            },
                            span,
                        );
                        val = self.append_expr(
                            naga::Expression::AccessIndex {
                                base: col0,
                                index: 0,
                            },
                            span,
                        );
                        *scalar
                    }
                    other => {
                        self.push_emit_error(
                            span,
                            format!(
                                "scalar constructor applied to unsupported operand type ({})",
                                describe_hir_type(other)
                            ),
                        );
                        dst_scalar
                    }
                };
                self.convert_scalar_or_vec(val, src_scalar, dst_scalar, None, span)
            }
            // WARN(spec-reading): vector constructor splats a scalar, truncates longer vectors via Swizzle, and flattens/slices multi-arg column-major components, GLSL 4.60 §5.4.2
            Type::Vector {
                scalar: dst_scalar,
                size: dst_size,
            } => {
                if components.len() == 1 {
                    let c0_id = components[0];
                    let c0_ty = stage.exprs.get(c0_id).ty;
                    match stage.types.get(c0_ty) {
                        Type::Scalar(src_scalar) => {
                            let c0_val = self.emit_rvalue(c0_id, block);
                            let conv = self.convert_scalar_or_vec(
                                c0_val,
                                *src_scalar,
                                dst_scalar,
                                None,
                                span,
                            );
                            return self.append_expr(
                                naga::Expression::Splat {
                                    size: emit_vec_size(dst_size),
                                    value: conv,
                                },
                                span,
                            );
                        }
                        Type::Vector {
                            scalar: src_scalar,
                            size: src_size,
                        } => {
                            let c0_val = self.emit_rvalue(c0_id, block);
                            let resized = if *src_size == dst_size {
                                c0_val
                            } else if src_size.count() > dst_size.count() {
                                self.append_expr(
                                    naga::Expression::Swizzle {
                                        size: emit_vec_size(dst_size),
                                        vector: c0_val,
                                        pattern: [
                                            naga::SwizzleComponent::X,
                                            naga::SwizzleComponent::Y,
                                            naga::SwizzleComponent::Z,
                                            naga::SwizzleComponent::W,
                                        ],
                                    },
                                    span,
                                )
                            } else {
                                self.push_emit_error(
                                    span,
                                    "vector constructor has fewer components than destination vector",
                                );
                                c0_val
                            };
                            return self.convert_scalar_or_vec(
                                resized,
                                *src_scalar,
                                dst_scalar,
                                Some(emit_vec_size(dst_size)),
                                span,
                            );
                        }
                        _ => {}
                    }
                }

                let mut remaining = dst_size.count();
                let mut emitted = Vec::with_capacity(components.len());
                for &comp_id in components {
                    if remaining == 0 {
                        break;
                    }
                    let comp_ty = stage.exprs.get(comp_id).ty;
                    let comp_val = self.emit_rvalue(comp_id, block);
                    match stage.types.get(comp_ty) {
                        Type::Scalar(src_scalar) => {
                            let conv = self.convert_scalar_or_vec(
                                comp_val,
                                *src_scalar,
                                dst_scalar,
                                None,
                                span,
                            );
                            emitted.push(conv);
                            remaining -= 1;
                        }
                        Type::Vector {
                            scalar: src_scalar,
                            size: src_size,
                        } => {
                            let take = src_size.count().min(remaining);
                            let sliced = if take == src_size.count() {
                                comp_val
                            } else if take == 1 {
                                self.append_expr(
                                    naga::Expression::AccessIndex {
                                        base: comp_val,
                                        index: 0,
                                    },
                                    span,
                                )
                            } else {
                                self.append_expr(
                                    naga::Expression::Swizzle {
                                        size: len_to_vector_size(take as u8),
                                        vector: comp_val,
                                        pattern: [
                                            naga::SwizzleComponent::X,
                                            naga::SwizzleComponent::Y,
                                            naga::SwizzleComponent::Z,
                                            naga::SwizzleComponent::W,
                                        ],
                                    },
                                    span,
                                )
                            };
                            let vec_sz = if take == 1 {
                                None
                            } else {
                                Some(len_to_vector_size(take as u8))
                            };
                            let conv = self.convert_scalar_or_vec(
                                sliced,
                                *src_scalar,
                                dst_scalar,
                                vec_sz,
                                span,
                            );
                            emitted.push(conv);
                            remaining -= take;
                        }
                        Type::Matrix {
                            scalar: src_scalar,
                            cols,
                            rows,
                        } => {
                            'mat: for c in 0..cols.count() {
                                let col = self.append_expr(
                                    naga::Expression::AccessIndex {
                                        base: comp_val,
                                        index: c,
                                    },
                                    span,
                                );
                                for r in 0..rows.count() {
                                    if remaining == 0 {
                                        break 'mat;
                                    }
                                    let elem = self.append_expr(
                                        naga::Expression::AccessIndex {
                                            base: col,
                                            index: r,
                                        },
                                        span,
                                    );
                                    let conv = self.convert_scalar_or_vec(
                                        elem,
                                        *src_scalar,
                                        dst_scalar,
                                        None,
                                        span,
                                    );
                                    emitted.push(conv);
                                    remaining -= 1;
                                }
                            }
                        }
                        other => {
                            self.push_emit_error(
                                span,
                                format!(
                                    "vector constructor received unsupported component type ({})",
                                    describe_hir_type(other)
                                ),
                            );
                            emitted.push(comp_val);
                            remaining = remaining.saturating_sub(1);
                        }
                    }
                }
                if remaining > 0 {
                    self.push_emit_error(
                        span,
                        "vector constructor supplied fewer components than destination vector",
                    );
                }
                let naga_ty = self.mod_ctx.emit_type(ty, &stage.types);
                self.append_expr(
                    naga::Expression::Compose {
                        ty: naga_ty,
                        components: emitted,
                    },
                    span,
                )
            }
            Type::Matrix {
                scalar: dst_scalar,
                cols: dst_cols,
                rows: dst_rows,
            } => self
                .emit_matrix_compose(ty, dst_scalar, dst_cols, dst_rows, components, span, block),
            Type::Array { .. } | Type::Struct(_) => {
                let mut emitted = Vec::with_capacity(components.len());
                for &comp_id in components {
                    emitted.push(self.emit_rvalue(comp_id, block));
                }
                let naga_ty = self.mod_ctx.emit_type(ty, &stage.types);
                self.append_expr(
                    naga::Expression::Compose {
                        ty: naga_ty,
                        components: emitted,
                    },
                    span,
                )
            }
            other => {
                self.push_emit_error(
                    span,
                    format!(
                        "constructor applied to non-constructible type ({})",
                        describe_hir_type(&other)
                    ),
                );
                self.emit_rvalue(components[0], block)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_matrix_compose(
        &mut self,
        mat_ty: TypeId,
        dst_scalar: ScalarTy,
        dst_cols: VecSize,
        dst_rows: VecSize,
        components: &[HirExprId],
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        let mat_naga_ty = self.mod_ctx.emit_type(mat_ty, &stage.types);
        let col_vec_ty = self.mod_ctx.insert_vec_type(dst_scalar, dst_rows);

        // Fast path: already supplied as exact column vectors.
        if components.len() == dst_cols.count() as usize
            && components.iter().all(|&id| {
                matches!(
                    stage.types.get(stage.exprs.get(id).ty),
                    Type::Vector { scalar, size } if *scalar == dst_scalar && *size == dst_rows
                )
            })
        {
            let mut col_vals = Vec::with_capacity(components.len());
            for &id in components {
                col_vals.push(self.emit_rvalue(id, block));
            }
            return self.append_expr(
                naga::Expression::Compose {
                    ty: mat_naga_ty,
                    components: col_vals,
                },
                span,
            );
        }

        if components.len() == 1 {
            let arg_id = components[0];
            let arg_ty = stage.exprs.get(arg_id).ty;
            match stage.types.get(arg_ty) {
                // WARN(spec-reading): single-scalar matrix constructor places scalar on main diagonal (c == r) and 0 elsewhere, GLSL 4.60 §5.4.2
                Type::Scalar(src_scalar) => {
                    let arg_val = self.emit_rvalue(arg_id, block);
                    let diag =
                        self.convert_scalar_or_vec(arg_val, *src_scalar, dst_scalar, None, span);
                    let zero = self.emit_scalar_literal(dst_scalar, 0, span);
                    let mut col_vals = Vec::with_capacity(dst_cols.count() as usize);
                    for c in 0..dst_cols.count() {
                        let mut elems = Vec::with_capacity(dst_rows.count() as usize);
                        for r in 0..dst_rows.count() {
                            elems.push(if c == r { diag } else { zero });
                        }
                        col_vals.push(self.append_expr(
                            naga::Expression::Compose {
                                ty: col_vec_ty,
                                components: elems,
                            },
                            span,
                        ));
                    }
                    return self.append_expr(
                        naga::Expression::Compose {
                            ty: mat_naga_ty,
                            components: col_vals,
                        },
                        span,
                    );
                }
                // WARN(spec-reading): matrix-from-matrix constructor copies overlapping entries and fills remaining entries from the identity matrix, GLSL 4.60 §5.4.2
                Type::Matrix {
                    scalar: src_scalar,
                    cols: src_cols,
                    rows: src_rows,
                } => {
                    let arg_val = self.emit_rvalue(arg_id, block);
                    let zero = self.emit_scalar_literal(dst_scalar, 0, span);
                    let one = self.emit_scalar_literal(dst_scalar, 1, span);
                    let mut col_vals = Vec::with_capacity(dst_cols.count() as usize);
                    for c in 0..dst_cols.count() {
                        let src_col = if c < src_cols.count() {
                            Some(self.append_expr(
                                naga::Expression::AccessIndex {
                                    base: arg_val,
                                    index: c,
                                },
                                span,
                            ))
                        } else {
                            None
                        };
                        let mut elems = Vec::with_capacity(dst_rows.count() as usize);
                        for r in 0..dst_rows.count() {
                            let elem = if let (Some(sc), true) = (src_col, r < src_rows.count()) {
                                let raw = self.append_expr(
                                    naga::Expression::AccessIndex { base: sc, index: r },
                                    span,
                                );
                                self.convert_scalar_or_vec(raw, *src_scalar, dst_scalar, None, span)
                            } else if c == r {
                                one
                            } else {
                                zero
                            };
                            elems.push(elem);
                        }
                        col_vals.push(self.append_expr(
                            naga::Expression::Compose {
                                ty: col_vec_ty,
                                components: elems,
                            },
                            span,
                        ));
                    }
                    return self.append_expr(
                        naga::Expression::Compose {
                            ty: mat_naga_ty,
                            components: col_vals,
                        },
                        span,
                    );
                }
                _ => {}
            }
        }

        // General column-by-column flattening (handles mat2(vec4), flat scalars, mixed vecs).
        let total = (dst_cols.count() * dst_rows.count()) as usize;
        let mut flat = Vec::with_capacity(total);
        for &comp_id in components {
            if flat.len() >= total {
                break;
            }
            let comp_ty = stage.exprs.get(comp_id).ty;
            let comp_val = self.emit_rvalue(comp_id, block);
            match stage.types.get(comp_ty) {
                Type::Scalar(src_scalar) => {
                    flat.push(self.convert_scalar_or_vec(
                        comp_val,
                        *src_scalar,
                        dst_scalar,
                        None,
                        span,
                    ));
                }
                Type::Vector {
                    scalar: src_scalar,
                    size,
                } => {
                    for i in 0..size.count() {
                        if flat.len() >= total {
                            break;
                        }
                        let raw = self.append_expr(
                            naga::Expression::AccessIndex {
                                base: comp_val,
                                index: i,
                            },
                            span,
                        );
                        flat.push(self.convert_scalar_or_vec(
                            raw,
                            *src_scalar,
                            dst_scalar,
                            None,
                            span,
                        ));
                    }
                }
                other => {
                    self.push_emit_error(
                        span,
                        format!(
                            "matrix constructor received unsupported component type ({})",
                            describe_hir_type(other)
                        ),
                    );
                    flat.push(comp_val);
                }
            }
        }
        if flat.len() < total {
            self.push_emit_error(
                span,
                "matrix constructor supplied fewer components than matrix dimensions",
            );
            let zero = self.emit_scalar_literal(dst_scalar, 0, span);
            while flat.len() < total {
                flat.push(zero);
            }
        }
        let mut col_vals = Vec::with_capacity(dst_cols.count() as usize);
        let row_cnt = dst_rows.count() as usize;
        for c in 0..dst_cols.count() as usize {
            let start = c * row_cnt;
            let elems = flat[start..start + row_cnt].to_vec();
            col_vals.push(self.append_expr(
                naga::Expression::Compose {
                    ty: col_vec_ty,
                    components: elems,
                },
                span,
            ));
        }
        self.append_expr(
            naga::Expression::Compose {
                ty: mat_naga_ty,
                components: col_vals,
            },
            span,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_sample_image(
        &mut self,
        texture: HirExprId,
        sampler: HirExprId,
        coord: HirExprId,
        array_index: Option<HirExprId>,
        offset: Option<HirExprId>,
        lod: SampleLod,
        depth_ref: Option<HirExprId>,
        gather_component: Option<u8>,
        clamp_to_edge: bool,
        expr_ty: TypeId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        let image_h = self.emit_rvalue(texture, block);
        let sampler_h = self.emit_rvalue(sampler, block);
        let coord_h = self.emit_rvalue(coord, block);
        let array_index_h = array_index.map(|idx_id| {
            let idx_ty = stage.exprs.get(idx_id).ty;
            let raw = self.emit_rvalue(idx_id, block);
            if matches!(
                stage.types.get(idx_ty),
                Type::Scalar(ScalarTy::F32 | ScalarTy::F64)
            ) {
                let rounded = self.append_expr(
                    naga::Expression::Math {
                        fun: naga::MathFunction::Round,
                        arg: raw,
                        arg1: None,
                        arg2: None,
                        arg3: None,
                    },
                    span,
                );
                self.append_expr(
                    naga::Expression::As {
                        expr: rounded,
                        kind: naga::ScalarKind::Sint,
                        convert: Some(4),
                    },
                    span,
                )
            } else {
                raw
            }
        });
        let offset_h = offset.map(|off_id| self.emit_const_offset(off_id, span, block));
        let level = match lod {
            SampleLod::Auto => naga::SampleLevel::Auto,
            SampleLod::Zero => naga::SampleLevel::Zero,
            SampleLod::Exact(e) => naga::SampleLevel::Exact(self.emit_rvalue(e, block)),
            SampleLod::Bias(e) => naga::SampleLevel::Bias(self.emit_rvalue(e, block)),
            SampleLod::Gradient { ddx, ddy } => naga::SampleLevel::Gradient {
                x: self.emit_rvalue(ddx, block),
                y: self.emit_rvalue(ddy, block),
            },
        };
        let depth_ref_h = depth_ref.map(|d| self.emit_rvalue(d, block));
        let gather = gather_component.map(swizzle_component);
        let sampled = self.append_expr(
            naga::Expression::ImageSample {
                image: image_h,
                sampler: sampler_h,
                gather,
                coordinate: coord_h,
                array_index: array_index_h,
                offset: offset_h,
                level,
                depth_ref: depth_ref_h,
                clamp_to_edge,
            },
            span,
        );

        if gather.is_none() {
            return self.widen_depth_tex_if_vec4(sampled, texture, expr_ty, span);
        }
        sampled
    }

    fn widen_depth_tex_if_vec4(
        &mut self,
        val: naga::Handle<naga::Expression>,
        tex_expr: HirExprId,
        expr_ty: TypeId,
        span: Span,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        // WARN(spec-reading): widens scalar depth-texture sample/load results to (r, 0, 0, 1) when GLSL result type is vec4, GLSL 4.60 §8.9
        let is_depth_tex = matches!(
            stage.types.get(stage.exprs.get(tex_expr).ty),
            Type::Texture { depth: true, .. }
        );
        if is_depth_tex
            && matches!(
                stage.types.get(expr_ty),
                Type::Vector {
                    size: VecSize::Four,
                    ..
                }
            )
        {
            let zero = self.append_expr(naga::Expression::Literal(naga::Literal::F32(0.0)), span);
            let one = self.append_expr(naga::Expression::Literal(naga::Literal::F32(1.0)), span);
            let vec4_ty = self.mod_ctx.emit_type(expr_ty, &stage.types);
            return self.append_expr(
                naga::Expression::Compose {
                    ty: vec4_ty,
                    components: vec![val, zero, zero, one],
                },
                span,
            );
        }
        val
    }

    pub(super) fn with_image_coord_capture<T>(
        &mut self,
        capture: Option<ImageCoordCapture>,
        block: &mut naga::Block,
        emit_parts: impl FnOnce(&mut Self, &mut naga::Block) -> T,
    ) -> T {
        let Some(ImageCoordCapture { symbol, value }) = capture else {
            return emit_parts(self, block);
        };
        let handle = self.emit_rvalue(value, block);
        let old = self.image_coord_captures.insert(symbol, handle);
        let result = emit_parts(self, block);
        if let Some(old) = old {
            self.image_coord_captures.insert(symbol, old);
        } else {
            self.image_coord_captures.remove(&symbol);
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_load_image(
        &mut self,
        image: HirExprId,
        coord: HirExprId,
        array_index: Option<HirExprId>,
        sample: Option<HirExprId>,
        level: Option<HirExprId>,
        coord_capture: Option<ImageCoordCapture>,
        expr_ty: TypeId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let image_h = self.emit_rvalue(image, block);
        let (coordinate, array_index) =
            self.with_image_coord_capture(coord_capture, block, |emitter, block| {
                let coordinate = emitter.emit_rvalue(coord, block);
                let array_index = array_index.map(|e| emitter.emit_rvalue(e, block));
                (coordinate, array_index)
            });
        let sample = sample.map(|e| self.emit_rvalue(e, block));
        let level = level.map(|e| self.emit_rvalue(e, block));
        let loaded = self.append_expr(
            naga::Expression::ImageLoad {
                image: image_h,
                coordinate,
                array_index,
                sample,
                level,
            },
            span,
        );
        self.widen_depth_tex_if_vec4(loaded, image, expr_ty, span)
    }

    fn emit_image_query(
        &mut self,
        image: HirExprId,
        query: ImageQueryKind,
        expr_ty: TypeId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let image_h = self.emit_rvalue(image, block);
        let naga_query = match query {
            ImageQueryKind::Size { level } => naga::ImageQuery::Size {
                level: level.map(|e| self.emit_rvalue(e, block)),
            },
            ImageQueryKind::NumLevels => naga::ImageQuery::NumLevels,
            ImageQueryKind::NumLayers => naga::ImageQuery::NumLayers,
            ImageQueryKind::NumSamples => naga::ImageQuery::NumSamples,
        };

        let stage = self.stage;
        let img_ty = stage.types.get(stage.exprs.get(image).ty);

        let raw_u32 = match naga_query {
            naga::ImageQuery::Size { level } => {
                let size_expr = self.append_expr(
                    naga::Expression::ImageQuery {
                        image: image_h,
                        query: naga::ImageQuery::Size { level },
                    },
                    span,
                );
                // WARN(spec-reading): appends ImageQuery::NumLayers for arrayed textureSize/imageSize and casts Naga u32 result to i32, GLSL 4.60 §8.9.1
                let (dim_opt, arrayed) = match img_ty {
                    Type::Texture { dim, arrayed, .. } | Type::Image { dim, arrayed, .. } => {
                        (Some(*dim), *arrayed)
                    }
                    other => {
                        self.push_emit_error(
                            span,
                            format!(
                                "image query applied to non-image handle type ({})",
                                describe_hir_type(other)
                            ),
                        );
                        (None, false)
                    }
                };
                let base_dims = dim_opt.map(|d| d.size_components()).unwrap_or(0);
                let ret_dims = match stage.types.get(expr_ty) {
                    Type::Scalar(_) => 1,
                    Type::Vector { size, .. } => size.count(),
                    _ => base_dims,
                };
                if arrayed && ret_dims == base_dims + 1 {
                    let layers = self.append_expr(
                        naga::Expression::ImageQuery {
                            image: image_h,
                            query: naga::ImageQuery::NumLayers,
                        },
                        span,
                    );
                    let uvec_ty = self.mod_ctx.insert_vec_type(
                        ScalarTy::U32,
                        VecSize::from_count(ret_dims).unwrap_or(VecSize::Four),
                    );
                    self.append_expr(
                        naga::Expression::Compose {
                            ty: uvec_ty,
                            components: vec![size_expr, layers],
                        },
                        span,
                    )
                } else {
                    size_expr
                }
            }
            other => self.append_expr(
                naga::Expression::ImageQuery {
                    image: image_h,
                    query: other,
                },
                span,
            ),
        };

        if stage.types.get(expr_ty).scalar() == Some(ScalarTy::I32) {
            self.append_expr(
                naga::Expression::As {
                    expr: raw_u32,
                    kind: naga::ScalarKind::Sint,
                    convert: Some(4),
                },
                span,
            )
        } else {
            raw_u32
        }
    }

    pub(crate) fn try_emit_pure_builtin(
        &mut self,
        bf: BuiltinFn,
        args: &[HirExprId],
        ret_ty: TypeId,
        span: Span,
        block: &mut naga::Block,
    ) -> Option<naga::Handle<naga::Expression>> {
        let stage = self.stage;
        use naga::MathFunction as Mf;

        match bf {
            BuiltinFn::Radians => Some(self.emit_math1(Mf::Radians, args, ret_ty, span, block)),
            BuiltinFn::Degrees => Some(self.emit_math1(Mf::Degrees, args, ret_ty, span, block)),
            BuiltinFn::Sin => Some(self.emit_math1(Mf::Sin, args, ret_ty, span, block)),
            BuiltinFn::Cos => Some(self.emit_math1(Mf::Cos, args, ret_ty, span, block)),
            BuiltinFn::Tan => Some(self.emit_math1(Mf::Tan, args, ret_ty, span, block)),
            BuiltinFn::Asin => Some(self.emit_math1(Mf::Asin, args, ret_ty, span, block)),
            BuiltinFn::Acos => Some(self.emit_math1(Mf::Acos, args, ret_ty, span, block)),
            BuiltinFn::Sinh => Some(self.emit_math1(Mf::Sinh, args, ret_ty, span, block)),
            BuiltinFn::Cosh => Some(self.emit_math1(Mf::Cosh, args, ret_ty, span, block)),
            BuiltinFn::Tanh => Some(self.emit_math1(Mf::Tanh, args, ret_ty, span, block)),
            BuiltinFn::Asinh => Some(self.emit_math1(Mf::Asinh, args, ret_ty, span, block)),
            BuiltinFn::Acosh => Some(self.emit_math1(Mf::Acosh, args, ret_ty, span, block)),
            BuiltinFn::Atanh => Some(self.emit_math1(Mf::Atanh, args, ret_ty, span, block)),
            BuiltinFn::Exp => Some(self.emit_math1(Mf::Exp, args, ret_ty, span, block)),
            BuiltinFn::Exp2 => Some(self.emit_math1(Mf::Exp2, args, ret_ty, span, block)),
            BuiltinFn::Log => Some(self.emit_math1(Mf::Log, args, ret_ty, span, block)),
            BuiltinFn::Log2 => Some(self.emit_math1(Mf::Log2, args, ret_ty, span, block)),
            BuiltinFn::Sqrt => Some(self.emit_math1(Mf::Sqrt, args, ret_ty, span, block)),
            BuiltinFn::InverseSqrt => {
                Some(self.emit_math1(Mf::InverseSqrt, args, ret_ty, span, block))
            }
            BuiltinFn::Abs => Some(self.emit_math1(Mf::Abs, args, ret_ty, span, block)),
            BuiltinFn::Sign => Some(self.emit_math1(Mf::Sign, args, ret_ty, span, block)),
            BuiltinFn::Floor => Some(self.emit_math1(Mf::Floor, args, ret_ty, span, block)),
            BuiltinFn::Trunc => Some(self.emit_math1(Mf::Trunc, args, ret_ty, span, block)),
            // WARN(spec-reading): maps both round and roundEven to Naga MathFunction::Round (ties to even), GLSL 4.60 §8.3
            BuiltinFn::Round | BuiltinFn::RoundEven => {
                Some(self.emit_math1(Mf::Round, args, ret_ty, span, block))
            }
            BuiltinFn::Ceil => Some(self.emit_math1(Mf::Ceil, args, ret_ty, span, block)),
            BuiltinFn::Fract => Some(self.emit_math1(Mf::Fract, args, ret_ty, span, block)),
            BuiltinFn::Length => Some(self.emit_math1(Mf::Length, args, ret_ty, span, block)),
            BuiltinFn::Transpose => Some(self.emit_math1(Mf::Transpose, args, ret_ty, span, block)),
            BuiltinFn::Determinant => {
                Some(self.emit_math1(Mf::Determinant, args, ret_ty, span, block))
            }
            BuiltinFn::BitfieldReverse => {
                Some(self.emit_math1(Mf::ReverseBits, args, ret_ty, span, block))
            }
            BuiltinFn::PackUnorm2x16 => {
                Some(self.emit_math1(Mf::Pack2x16unorm, args, ret_ty, span, block))
            }
            BuiltinFn::PackSnorm2x16 => {
                Some(self.emit_math1(Mf::Pack2x16snorm, args, ret_ty, span, block))
            }
            BuiltinFn::PackUnorm4x8 => {
                Some(self.emit_math1(Mf::Pack4x8unorm, args, ret_ty, span, block))
            }
            BuiltinFn::PackSnorm4x8 => {
                Some(self.emit_math1(Mf::Pack4x8snorm, args, ret_ty, span, block))
            }
            BuiltinFn::PackHalf2x16 => {
                Some(self.emit_math1(Mf::Pack2x16float, args, ret_ty, span, block))
            }
            BuiltinFn::UnpackUnorm2x16 => {
                Some(self.emit_math1(Mf::Unpack2x16unorm, args, ret_ty, span, block))
            }
            BuiltinFn::UnpackSnorm2x16 => {
                Some(self.emit_math1(Mf::Unpack2x16snorm, args, ret_ty, span, block))
            }
            BuiltinFn::UnpackUnorm4x8 => {
                Some(self.emit_math1(Mf::Unpack4x8unorm, args, ret_ty, span, block))
            }
            BuiltinFn::UnpackSnorm4x8 => {
                Some(self.emit_math1(Mf::Unpack4x8snorm, args, ret_ty, span, block))
            }
            BuiltinFn::UnpackHalf2x16 => {
                Some(self.emit_math1(Mf::Unpack2x16float, args, ret_ty, span, block))
            }
            // WARN(spec-reading): lowers 2-arg atan(y, x) to MathFunction::Atan2 and 1-arg atan(y_over_x) to MathFunction::Atan, GLSL 4.60 §8.1
            BuiltinFn::Atan => {
                let Some([a0_id]) = self.require_builtin_args::<1>(bf, args, span) else {
                    return Some(self.emit_error_placeholder(ret_ty, span));
                };
                let a0 = self.emit_rvalue(a0_id, block);
                if let Some(&a1_id) = args.get(1) {
                    let a1 = self.emit_rvalue(a1_id, block);
                    Some(self.append_expr(
                        naga::Expression::Math {
                            fun: Mf::Atan2,
                            arg: a0,
                            arg1: Some(a1),
                            arg2: None,
                            arg3: None,
                        },
                        span,
                    ))
                } else {
                    Some(self.append_expr(
                        naga::Expression::Math {
                            fun: Mf::Atan,
                            arg: a0,
                            arg1: None,
                            arg2: None,
                            arg3: None,
                        },
                        span,
                    ))
                }
            }
            BuiltinFn::Pow => Some(self.emit_math2(bf, Mf::Pow, args, ret_ty, span, block)),
            BuiltinFn::Distance => {
                Some(self.emit_math2(bf, Mf::Distance, args, ret_ty, span, block))
            }
            BuiltinFn::Cross => Some(self.emit_math2(bf, Mf::Cross, args, ret_ty, span, block)),
            BuiltinFn::Ldexp => Some(self.emit_math2(bf, Mf::Ldexp, args, ret_ty, span, block)),
            BuiltinFn::Min | BuiltinFn::Max => {
                let fun = if bf == BuiltinFn::Min {
                    Mf::Min
                } else {
                    Mf::Max
                };
                let Some([a0_id, a1_id]) = self.require_builtin_args::<2>(bf, args, span) else {
                    return Some(self.emit_error_placeholder(ret_ty, span));
                };
                let a0_ty = stage.exprs.get(a0_id).ty;
                let a1_ty = stage.exprs.get(a1_id).ty;
                let a0 = self.emit_rvalue(a0_id, block);
                let a1 = self.emit_rvalue(a1_id, block);
                let a0 = self.maybe_splat_to(a0, a0_ty, ret_ty, span);
                let a1 = self.maybe_splat_to(a1, a1_ty, ret_ty, span);
                Some(self.append_expr(
                    naga::Expression::Math {
                        fun,
                        arg: a0,
                        arg1: Some(a1),
                        arg2: None,
                        arg3: None,
                    },
                    span,
                ))
            }
            BuiltinFn::Clamp => {
                let Some([a0_id, a1_id, a2_id]) = self.require_builtin_args::<3>(bf, args, span)
                else {
                    return Some(self.emit_error_placeholder(ret_ty, span));
                };
                let a0_ty = stage.exprs.get(a0_id).ty;
                let a1_ty = stage.exprs.get(a1_id).ty;
                let a2_ty = stage.exprs.get(a2_id).ty;
                let a0 = self.emit_rvalue(a0_id, block);
                let a1 = self.emit_rvalue(a1_id, block);
                let a2 = self.emit_rvalue(a2_id, block);
                let a0 = self.maybe_splat_to(a0, a0_ty, ret_ty, span);
                let a1 = self.maybe_splat_to(a1, a1_ty, ret_ty, span);
                let a2 = self.maybe_splat_to(a2, a2_ty, ret_ty, span);
                Some(self.append_expr(
                    naga::Expression::Math {
                        fun: Mf::Clamp,
                        arg: a0,
                        arg1: Some(a1),
                        arg2: Some(a2),
                        arg3: None,
                    },
                    span,
                ))
            }
            BuiltinFn::Step => {
                let Some([a0_id, a1_id]) = self.require_builtin_args::<2>(bf, args, span) else {
                    return Some(self.emit_error_placeholder(ret_ty, span));
                };
                let a0_ty = stage.exprs.get(a0_id).ty;
                let a0 = self.emit_rvalue(a0_id, block);
                let a1 = self.emit_rvalue(a1_id, block);
                let a0 = self.maybe_splat_to(a0, a0_ty, ret_ty, span);
                Some(self.append_expr(
                    naga::Expression::Math {
                        fun: Mf::Step,
                        arg: a0,
                        arg1: Some(a1),
                        arg2: None,
                        arg3: None,
                    },
                    span,
                ))
            }
            BuiltinFn::SmoothStep => {
                let Some([a0_id, a1_id, a2_id]) = self.require_builtin_args::<3>(bf, args, span)
                else {
                    return Some(self.emit_error_placeholder(ret_ty, span));
                };
                let a0_ty = stage.exprs.get(a0_id).ty;
                let a1_ty = stage.exprs.get(a1_id).ty;
                let a0 = self.emit_rvalue(a0_id, block);
                let a1 = self.emit_rvalue(a1_id, block);
                let a2 = self.emit_rvalue(a2_id, block);
                let a0 = self.maybe_splat_to(a0, a0_ty, ret_ty, span);
                let a1 = self.maybe_splat_to(a1, a1_ty, ret_ty, span);
                Some(self.append_expr(
                    naga::Expression::Math {
                        fun: Mf::SmoothStep,
                        arg: a0,
                        arg1: Some(a1),
                        arg2: Some(a2),
                        arg3: None,
                    },
                    span,
                ))
            }
            BuiltinFn::Mix => {
                let Some([a0_id, a1_id, a2_id]) = self.require_builtin_args::<3>(bf, args, span)
                else {
                    return Some(self.emit_error_placeholder(ret_ty, span));
                };
                let a2_ty = stage.exprs.get(a2_id).ty;
                let a0 = self.emit_rvalue(a0_id, block);
                let a1 = self.emit_rvalue(a1_id, block);
                let a2 = self.emit_rvalue(a2_id, block);
                if stage.types.get(a2_ty).scalar() == Some(ScalarTy::Bool) {
                    // WARN(spec-reading): lowers bool-selector mix(x, y, a) to Select { condition: a, accept: y, reject: x }, GLSL 4.60 §8.3
                    Some(self.append_expr(
                        naga::Expression::Select {
                            condition: a2,
                            accept: a1,
                            reject: a0,
                        },
                        span,
                    ))
                } else {
                    Some(self.append_expr(
                        naga::Expression::Math {
                            fun: Mf::Mix,
                            arg: a0,
                            arg1: Some(a1),
                            arg2: Some(a2),
                            arg3: None,
                        },
                        span,
                    ))
                }
            }
            BuiltinFn::Fma => {
                let Some([a0_id, a1_id, a2_id]) = self.require_builtin_args::<3>(bf, args, span)
                else {
                    return Some(self.emit_error_placeholder(ret_ty, span));
                };
                let a0 = self.emit_rvalue(a0_id, block);
                let a1 = self.emit_rvalue(a1_id, block);
                let a2 = self.emit_rvalue(a2_id, block);
                Some(self.append_expr(
                    naga::Expression::Math {
                        fun: Mf::Fma,
                        arg: a0,
                        arg1: Some(a1),
                        arg2: Some(a2),
                        arg3: None,
                    },
                    span,
                ))
            }
            // WARN(spec-reading): lowers mod(x, y) to x - y * floor(x / y) with scalar y splatted to ret_ty, GLSL 4.60 §8.3
            BuiltinFn::Mod => {
                let Some([a0_id, a1_id]) = self.require_builtin_args::<2>(bf, args, span) else {
                    return Some(self.emit_error_placeholder(ret_ty, span));
                };
                let a1_ty = stage.exprs.get(a1_id).ty;
                let x = self.emit_rvalue(a0_id, block);
                let y = self.emit_rvalue(a1_id, block);
                let y = self.maybe_splat_to(y, a1_ty, ret_ty, span);
                let q = self.append_expr(
                    naga::Expression::Binary {
                        op: naga::BinaryOperator::Divide,
                        left: x,
                        right: y,
                    },
                    span,
                );
                let fq = self.append_expr(
                    naga::Expression::Math {
                        fun: Mf::Floor,
                        arg: q,
                        arg1: None,
                        arg2: None,
                        arg3: None,
                    },
                    span,
                );
                let prod = self.append_expr(
                    naga::Expression::Binary {
                        op: naga::BinaryOperator::Multiply,
                        left: y,
                        right: fq,
                    },
                    span,
                );
                Some(self.append_expr(
                    naga::Expression::Binary {
                        op: naga::BinaryOperator::Subtract,
                        left: x,
                        right: prod,
                    },
                    span,
                ))
            }
            BuiltinFn::Dot => {
                let Some([a0_id, a1_id]) = self.require_builtin_args::<2>(bf, args, span) else {
                    return Some(self.emit_error_placeholder(ret_ty, span));
                };
                let a0_ty = stage.exprs.get(a0_id).ty;
                let a0 = self.emit_rvalue(a0_id, block);
                let a1 = self.emit_rvalue(a1_id, block);
                // WARN(spec-reading): lowers scalar dot(x, y) to BinaryOperator::Multiply because Naga Dot requires vectors, GLSL 4.60 §8.5
                if matches!(stage.types.get(a0_ty), Type::Scalar(_)) {
                    Some(self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Multiply,
                            left: a0,
                            right: a1,
                        },
                        span,
                    ))
                } else {
                    Some(self.append_expr(
                        naga::Expression::Math {
                            fun: Mf::Dot,
                            arg: a0,
                            arg1: Some(a1),
                            arg2: None,
                            arg3: None,
                        },
                        span,
                    ))
                }
            }
            BuiltinFn::Normalize => {
                let Some([a0_id]) = self.require_builtin_args::<1>(bf, args, span) else {
                    return Some(self.emit_error_placeholder(ret_ty, span));
                };
                let a0_ty = stage.exprs.get(a0_id).ty;
                let a0 = self.emit_rvalue(a0_id, block);
                // WARN(spec-reading): lowers scalar normalize(x) to MathFunction::Sign because Naga Normalize rejects scalars, GLSL 4.60 §8.5
                let fun = if matches!(stage.types.get(a0_ty), Type::Scalar(_)) {
                    Mf::Sign
                } else {
                    Mf::Normalize
                };
                Some(self.append_expr(
                    naga::Expression::Math {
                        fun,
                        arg: a0,
                        arg1: None,
                        arg2: None,
                        arg3: None,
                    },
                    span,
                ))
            }
            BuiltinFn::FaceForward => {
                let Some([a0_id, a1_id, a2_id]) = self.require_builtin_args::<3>(bf, args, span)
                else {
                    return Some(self.emit_error_placeholder(ret_ty, span));
                };
                let a0_ty = stage.exprs.get(a0_id).ty;
                let n = self.emit_rvalue(a0_id, block);
                let i = self.emit_rvalue(a1_id, block);
                let nref = self.emit_rvalue(a2_id, block);
                // WARN(spec-reading): lowers scalar faceforward(N, I, Nref) to Select(Nref * I < 0, N, -N), GLSL 4.60 §8.5
                if let Type::Scalar(s) = stage.types.get(a0_ty) {
                    let prod = self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Multiply,
                            left: nref,
                            right: i,
                        },
                        span,
                    );
                    let zero = self.emit_scalar_literal(*s, 0, span);
                    let cond = self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Less,
                            left: prod,
                            right: zero,
                        },
                        span,
                    );
                    let neg_n = self.append_expr(
                        naga::Expression::Unary {
                            op: naga::UnaryOperator::Negate,
                            expr: n,
                        },
                        span,
                    );
                    Some(self.append_expr(
                        naga::Expression::Select {
                            condition: cond,
                            accept: n,
                            reject: neg_n,
                        },
                        span,
                    ))
                } else {
                    Some(self.append_expr(
                        naga::Expression::Math {
                            fun: Mf::FaceForward,
                            arg: n,
                            arg1: Some(i),
                            arg2: Some(nref),
                            arg3: None,
                        },
                        span,
                    ))
                }
            }
            BuiltinFn::Reflect => {
                let Some([a0_id, a1_id]) = self.require_builtin_args::<2>(bf, args, span) else {
                    return Some(self.emit_error_placeholder(ret_ty, span));
                };
                let a0_ty = stage.exprs.get(a0_id).ty;
                let i = self.emit_rvalue(a0_id, block);
                let n = self.emit_rvalue(a1_id, block);
                // WARN(spec-reading): lowers scalar reflect(I, N) to I - 2 * N * I * N, GLSL 4.60 §8.5
                if let Type::Scalar(s) = stage.types.get(a0_ty) {
                    let two = self.emit_scalar_literal(*s, 2, span);
                    let ni = self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Multiply,
                            left: n,
                            right: i,
                        },
                        span,
                    );
                    let two_ni = self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Multiply,
                            left: two,
                            right: ni,
                        },
                        span,
                    );
                    let term = self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Multiply,
                            left: two_ni,
                            right: n,
                        },
                        span,
                    );
                    Some(self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Subtract,
                            left: i,
                            right: term,
                        },
                        span,
                    ))
                } else {
                    Some(self.append_expr(
                        naga::Expression::Math {
                            fun: Mf::Reflect,
                            arg: i,
                            arg1: Some(n),
                            arg2: None,
                            arg3: None,
                        },
                        span,
                    ))
                }
            }
            BuiltinFn::Refract => {
                let Some([a0_id, a1_id, a2_id]) = self.require_builtin_args::<3>(bf, args, span)
                else {
                    return Some(self.emit_error_placeholder(ret_ty, span));
                };
                let a0_ty = stage.exprs.get(a0_id).ty;
                let i = self.emit_rvalue(a0_id, block);
                let n = self.emit_rvalue(a1_id, block);
                let eta = self.emit_rvalue(a2_id, block);
                // WARN(spec-reading): lowers scalar refract(I, N, eta) with k clamped via Max(k, 0.0) before Sqrt to prevent NaN on TIR, GLSL 4.60 §8.5
                if let Type::Scalar(s) = stage.types.get(a0_ty) {
                    let zero = self.emit_scalar_literal(*s, 0, span);
                    let one = self.emit_scalar_literal(*s, 1, span);
                    let ni = self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Multiply,
                            left: n,
                            right: i,
                        },
                        span,
                    );
                    let ni2 = self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Multiply,
                            left: ni,
                            right: ni,
                        },
                        span,
                    );
                    let one_minus_ni2 = self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Subtract,
                            left: one,
                            right: ni2,
                        },
                        span,
                    );
                    let eta2 = self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Multiply,
                            left: eta,
                            right: eta,
                        },
                        span,
                    );
                    let eta2_term = self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Multiply,
                            left: eta2,
                            right: one_minus_ni2,
                        },
                        span,
                    );
                    let k = self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Subtract,
                            left: one,
                            right: eta2_term,
                        },
                        span,
                    );
                    let cond = self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Less,
                            left: k,
                            right: zero,
                        },
                        span,
                    );
                    let k_clamped = self.append_expr(
                        naga::Expression::Math {
                            fun: Mf::Max,
                            arg: k,
                            arg1: Some(zero),
                            arg2: None,
                            arg3: None,
                        },
                        span,
                    );
                    let sqrt_k = self.append_expr(
                        naga::Expression::Math {
                            fun: Mf::Sqrt,
                            arg: k_clamped,
                            arg1: None,
                            arg2: None,
                            arg3: None,
                        },
                        span,
                    );
                    let eta_ni = self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Multiply,
                            left: eta,
                            right: ni,
                        },
                        span,
                    );
                    let scale = self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Add,
                            left: eta_ni,
                            right: sqrt_k,
                        },
                        span,
                    );
                    let scale_n = self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Multiply,
                            left: scale,
                            right: n,
                        },
                        span,
                    );
                    let eta_i = self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Multiply,
                            left: eta,
                            right: i,
                        },
                        span,
                    );
                    let refracted = self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Subtract,
                            left: eta_i,
                            right: scale_n,
                        },
                        span,
                    );
                    Some(self.append_expr(
                        naga::Expression::Select {
                            condition: cond,
                            accept: zero,
                            reject: refracted,
                        },
                        span,
                    ))
                } else {
                    Some(self.append_expr(
                        naga::Expression::Math {
                            fun: Mf::Refract,
                            arg: i,
                            arg1: Some(n),
                            arg2: Some(eta),
                            arg3: None,
                        },
                        span,
                    ))
                }
            }
            BuiltinFn::BitCount => {
                Some(self.emit_bit_query_builtin(bf, Mf::CountOneBits, args, ret_ty, span, block))
            }
            BuiltinFn::FindLSB => Some(self.emit_bit_query_builtin(
                bf,
                Mf::FirstTrailingBit,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::FindMSB => Some(self.emit_bit_query_builtin(
                bf,
                Mf::FirstLeadingBit,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::BitfieldExtract => {
                let Some([a0_id, a1_id, a2_id]) = self.require_builtin_args::<3>(bf, args, span)
                else {
                    return Some(self.emit_error_placeholder(ret_ty, span));
                };
                let a0 = self.emit_rvalue(a0_id, block);
                let offset = self.emit_as_u32_arg(a1_id, span, block);
                let count = self.emit_as_u32_arg(a2_id, span, block);
                Some(self.append_expr(
                    naga::Expression::Math {
                        fun: Mf::ExtractBits,
                        arg: a0,
                        arg1: Some(offset),
                        arg2: Some(count),
                        arg3: None,
                    },
                    span,
                ))
            }
            BuiltinFn::BitfieldInsert => {
                let Some([a0_id, a1_id, a2_id, a3_id]) =
                    self.require_builtin_args::<4>(bf, args, span)
                else {
                    return Some(self.emit_error_placeholder(ret_ty, span));
                };
                let a0 = self.emit_rvalue(a0_id, block);
                let a1 = self.emit_rvalue(a1_id, block);
                let offset = self.emit_as_u32_arg(a2_id, span, block);
                let count = self.emit_as_u32_arg(a3_id, span, block);
                Some(self.append_expr(
                    naga::Expression::Math {
                        fun: Mf::InsertBits,
                        arg: a0,
                        arg1: Some(a1),
                        arg2: Some(offset),
                        arg3: Some(count),
                    },
                    span,
                ))
            }
            BuiltinFn::FloatBitsToInt => Some(self.emit_bitcast_builtin(
                bf,
                naga::ScalarKind::Sint,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::FloatBitsToUint => Some(self.emit_bitcast_builtin(
                bf,
                naga::ScalarKind::Uint,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::IntBitsToFloat | BuiltinFn::UintBitsToFloat => Some(
                self.emit_bitcast_builtin(bf, naga::ScalarKind::Float, args, ret_ty, span, block),
            ),
            // WARN(spec-reading): lowers matrixCompMult to per-column AccessIndex + BinaryOperator::Multiply + Compose, GLSL 4.60 §8.6
            BuiltinFn::MatrixCompMult => {
                let Some([a0_id, a1_id]) = self.require_builtin_args::<2>(bf, args, span) else {
                    return Some(self.emit_error_placeholder(ret_ty, span));
                };
                let a0 = self.emit_rvalue(a0_id, block);
                let a1 = self.emit_rvalue(a1_id, block);
                let cols = match stage.types.get(ret_ty) {
                    Type::Matrix { cols, .. } => cols.count(),
                    _ => {
                        self.push_emit_error(span, "matrixCompMult requires matrix return type");
                        return Some(self.emit_error_placeholder(ret_ty, span));
                    }
                };
                let mut col_vals = Vec::with_capacity(cols as usize);
                for c in 0..cols {
                    let c0 = self
                        .append_expr(naga::Expression::AccessIndex { base: a0, index: c }, span);
                    let c1 = self
                        .append_expr(naga::Expression::AccessIndex { base: a1, index: c }, span);
                    col_vals.push(self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Multiply,
                            left: c0,
                            right: c1,
                        },
                        span,
                    ));
                }
                let mat_ty = self.mod_ctx.emit_type(ret_ty, &stage.types);
                Some(self.append_expr(
                    naga::Expression::Compose {
                        ty: mat_ty,
                        components: col_vals,
                    },
                    span,
                ))
            }
            BuiltinFn::OuterProduct => {
                // WARN(spec-reading): lowers outerProduct(c, r) to per-column c * r[j] + Compose instead of Naga MathFunction::Outer, GLSL 4.60 §8.6
                let Some([a0_id, a1_id]) = self.require_builtin_args::<2>(bf, args, span) else {
                    return Some(self.emit_error_placeholder(ret_ty, span));
                };
                let c_val = self.emit_rvalue(a0_id, block);
                let r_val = self.emit_rvalue(a1_id, block);
                let cols = match stage.types.get(ret_ty) {
                    Type::Matrix { cols, .. } => cols.count(),
                    _ => {
                        self.push_emit_error(span, "outerProduct requires matrix return type");
                        return Some(self.emit_error_placeholder(ret_ty, span));
                    }
                };
                let mut col_vals = Vec::with_capacity(cols as usize);
                for j in 0..cols {
                    let rj = self.append_expr(
                        naga::Expression::AccessIndex {
                            base: r_val,
                            index: j,
                        },
                        span,
                    );
                    col_vals.push(self.append_expr(
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Multiply,
                            left: c_val,
                            right: rj,
                        },
                        span,
                    ));
                }
                let mat_ty = self.mod_ctx.emit_type(ret_ty, &stage.types);
                Some(self.append_expr(
                    naga::Expression::Compose {
                        ty: mat_ty,
                        components: col_vals,
                    },
                    span,
                ))
            }
            BuiltinFn::LessThan => Some(self.emit_binary_builtin(
                bf,
                naga::BinaryOperator::Less,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::LessThanEqual => Some(self.emit_binary_builtin(
                bf,
                naga::BinaryOperator::LessEqual,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::GreaterThan => Some(self.emit_binary_builtin(
                bf,
                naga::BinaryOperator::Greater,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::GreaterThanEqual => Some(self.emit_binary_builtin(
                bf,
                naga::BinaryOperator::GreaterEqual,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::Equal => Some(self.emit_binary_builtin(
                bf,
                naga::BinaryOperator::Equal,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::NotEqual => Some(self.emit_binary_builtin(
                bf,
                naga::BinaryOperator::NotEqual,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::Any => Some(self.emit_relational_builtin(
                bf,
                naga::RelationalFunction::Any,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::All => Some(self.emit_relational_builtin(
                bf,
                naga::RelationalFunction::All,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::IsNan => Some(self.emit_relational_builtin(
                bf,
                naga::RelationalFunction::IsNan,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::IsInf => Some(self.emit_relational_builtin(
                bf,
                naga::RelationalFunction::IsInf,
                args,
                ret_ty,
                span,
                block,
            )),
            // WARN(spec-reading): lowers vector not(bvec) to UnaryOperator::LogicalNot, GLSL 4.60 §8.7
            BuiltinFn::Not => {
                let Some([a0_id]) = self.require_builtin_args::<1>(bf, args, span) else {
                    return Some(self.emit_error_placeholder(ret_ty, span));
                };
                let a0 = self.emit_rvalue(a0_id, block);
                Some(self.append_expr(
                    naga::Expression::Unary {
                        op: naga::UnaryOperator::LogicalNot,
                        expr: a0,
                    },
                    span,
                ))
            }
            BuiltinFn::DFdx => Some(self.emit_derivative_builtin(
                bf,
                naga::DerivativeAxis::X,
                naga::DerivativeControl::None,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::DFdy => Some(self.emit_derivative_builtin(
                bf,
                naga::DerivativeAxis::Y,
                naga::DerivativeControl::None,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::Fwidth => Some(self.emit_derivative_builtin(
                bf,
                naga::DerivativeAxis::Width,
                naga::DerivativeControl::None,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::DFdxFine => Some(self.emit_derivative_builtin(
                bf,
                naga::DerivativeAxis::X,
                naga::DerivativeControl::Fine,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::DFdyFine => Some(self.emit_derivative_builtin(
                bf,
                naga::DerivativeAxis::Y,
                naga::DerivativeControl::Fine,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::FwidthFine => Some(self.emit_derivative_builtin(
                bf,
                naga::DerivativeAxis::Width,
                naga::DerivativeControl::Fine,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::DFdxCoarse => Some(self.emit_derivative_builtin(
                bf,
                naga::DerivativeAxis::X,
                naga::DerivativeControl::Coarse,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::DFdyCoarse => Some(self.emit_derivative_builtin(
                bf,
                naga::DerivativeAxis::Y,
                naga::DerivativeControl::Coarse,
                args,
                ret_ty,
                span,
                block,
            )),
            BuiltinFn::FwidthCoarse => Some(self.emit_derivative_builtin(
                bf,
                naga::DerivativeAxis::Width,
                naga::DerivativeControl::Coarse,
                args,
                ret_ty,
                span,
                block,
            )),
            // WARN(spec-reading): deprecated noise1..noise4 return zero after evaluating only side-effecting arguments, GLSL 4.60 §8.13
            BuiltinFn::Noise1 | BuiltinFn::Noise2 | BuiltinFn::Noise3 | BuiltinFn::Noise4 => {
                for &a in args {
                    if self.expr_has_side_effects(a) {
                        let _ = self.emit_rvalue(a, block);
                    }
                }
                Some(self.emit_zero_of(ret_ty, span))
            }
            BuiltinFn::Modf => Some(self.emit_modf(args, ret_ty, span, block)),
            // WARN(spec-reading): rejects interpolateAt* built-ins with UnsupportedFeature and an error placeholder, GLSL 4.60 §8.13.2
            BuiltinFn::InterpolateAtCentroid
            | BuiltinFn::InterpolateAtSample
            | BuiltinFn::InterpolateAtOffset => {
                self.push_unsupported_error(
                    span,
                    format!("interpolation builtin '{bf:?}' is not supported by Naga"),
                );
                Some(self.emit_error_placeholder(ret_ty, span))
            }
            // WARN(spec-reading): rejects packDouble2x32/unpackDouble2x32 with UnsupportedFeature and an error placeholder, GLSL 4.60 §8.4
            BuiltinFn::PackDouble2x32 | BuiltinFn::UnpackDouble2x32 => {
                self.push_unsupported_error(
                    span,
                    format!("double bit-packing builtin '{bf:?}' is not supported by Naga"),
                );
                Some(self.emit_error_placeholder(ret_ty, span))
            }
            BuiltinFn::Inverse
            | BuiltinFn::Ftransform
            | BuiltinFn::Min3
            | BuiltinFn::Max3
            | BuiltinFn::Mid3 => {
                self.push_emit_error(
                    span,
                    format!("builtin '{bf:?}' must be lowered before Naga emit"),
                );
                Some(self.emit_error_placeholder(ret_ty, span))
            }
            bf if bf.is_texture_builtin() => {
                self.push_emit_error(
                    span,
                    format!("unlowered texture builtin call '{bf:?}' reached Naga emit"),
                );
                Some(self.emit_error_placeholder(ret_ty, span))
            }
            // Statement-level builtins handled by emit::stmt::emit_call_expr.
            BuiltinFn::ImageSize
            | BuiltinFn::ImageSamples
            | BuiltinFn::ImageLoad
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
            | BuiltinFn::SubgroupQuadSwapDiagonal => None,
            unhandled => {
                self.push_emit_error(
                    span,
                    format!("unhandled builtin '{unhandled:?}' reached Naga emit"),
                );
                Some(self.emit_error_placeholder(ret_ty, span))
            }
        }
    }

    pub(crate) fn maybe_splat_to(
        &mut self,
        val: naga::Handle<naga::Expression>,
        val_ty: TypeId,
        target_ty: TypeId,
        span: Span,
    ) -> naga::Handle<naga::Expression> {
        let val_is_scalar = matches!(self.stage.types.get(val_ty), Type::Scalar(_));
        let target_vec_size = match self.stage.types.get(target_ty) {
            Type::Vector { size, .. } => Some(*size),
            _ => None,
        };
        // WARN(spec-reading): splats any scalar operand to match a vector ret_ty in min/max/clamp/step/smoothstep/mod, GLSL 4.60 §8.3
        if val_is_scalar && let Some(size) = target_vec_size {
            self.append_expr(
                naga::Expression::Splat {
                    size: emit_vec_size(size),
                    value: val,
                },
                span,
            )
        } else {
            val
        }
    }

    fn require_builtin_args<const N: usize>(
        &mut self,
        bf: BuiltinFn,
        args: &[HirExprId],
        span: Span,
    ) -> Option<[HirExprId; N]> {
        // WARN(spec-reading): wrong argument count on a pure built-in reports InternalError and returns a placeholder instead of None, no rule found
        if args.len() < N {
            self.push_emit_error(
                span,
                format!(
                    "builtin '{bf:?}' requires at least {N} argument(s), got {}",
                    args.len()
                ),
            );
            return None;
        }
        Some(std::array::from_fn(|i| args[i]))
    }

    fn emit_math1(
        &mut self,
        fun: naga::MathFunction,
        args: &[HirExprId],
        ret_ty: TypeId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let Some(&a0_id) = args.first() else {
            self.push_emit_error(
                span,
                format!("math builtin '{fun:?}' requires 1 argument, got 0"),
            );
            return self.emit_error_placeholder(ret_ty, span);
        };
        let a0 = self.emit_rvalue(a0_id, block);
        self.append_expr(
            naga::Expression::Math {
                fun,
                arg: a0,
                arg1: None,
                arg2: None,
                arg3: None,
            },
            span,
        )
    }

    fn emit_math2(
        &mut self,
        bf: BuiltinFn,
        fun: naga::MathFunction,
        args: &[HirExprId],
        ret_ty: TypeId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let Some([a0_id, a1_id]) = self.require_builtin_args::<2>(bf, args, span) else {
            return self.emit_error_placeholder(ret_ty, span);
        };
        let a0 = self.emit_rvalue(a0_id, block);
        let a1 = self.emit_rvalue(a1_id, block);
        self.append_expr(
            naga::Expression::Math {
                fun,
                arg: a0,
                arg1: Some(a1),
                arg2: None,
                arg3: None,
            },
            span,
        )
    }

    fn emit_bit_query_builtin(
        &mut self,
        bf: BuiltinFn,
        fun: naga::MathFunction,
        args: &[HirExprId],
        ret_ty: TypeId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let Some([a0_id]) = self.require_builtin_args::<1>(bf, args, span) else {
            return self.emit_error_placeholder(ret_ty, span);
        };
        let a0_ty = self.stage.exprs.get(a0_id).ty;
        let a0 = self.emit_rvalue(a0_id, block);
        let res = self.append_expr(
            naga::Expression::Math {
                fun,
                arg: a0,
                arg1: None,
                arg2: None,
                arg3: None,
            },
            span,
        );
        // WARN(spec-reading): casts unsigned Naga bitCount/findLSB/findMSB result to signed i32/ivec when ret_ty is signed, GLSL 4.60 §8.8
        if self.stage.types.get(a0_ty).scalar() == Some(ScalarTy::U32)
            && self.stage.types.get(ret_ty).scalar() == Some(ScalarTy::I32)
        {
            self.append_expr(
                naga::Expression::As {
                    expr: res,
                    kind: naga::ScalarKind::Sint,
                    convert: Some(4),
                },
                span,
            )
        } else {
            res
        }
    }

    fn emit_bitcast_builtin(
        &mut self,
        bf: BuiltinFn,
        kind: naga::ScalarKind,
        args: &[HirExprId],
        ret_ty: TypeId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let Some([a0_id]) = self.require_builtin_args::<1>(bf, args, span) else {
            return self.emit_error_placeholder(ret_ty, span);
        };
        let a0 = self.emit_rvalue(a0_id, block);
        self.append_expr(
            naga::Expression::As {
                expr: a0,
                kind,
                convert: None,
            },
            span,
        )
    }

    fn emit_binary_builtin(
        &mut self,
        bf: BuiltinFn,
        op: naga::BinaryOperator,
        args: &[HirExprId],
        ret_ty: TypeId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let Some([a0_id, a1_id]) = self.require_builtin_args::<2>(bf, args, span) else {
            return self.emit_error_placeholder(ret_ty, span);
        };
        let a0 = self.emit_rvalue(a0_id, block);
        let a1 = self.emit_rvalue(a1_id, block);
        // WARN(spec-reading): lowers lessThan/lessThanEqual/greaterThan/greaterThanEqual/equal/notEqual to Naga component-wise BinaryOperator, GLSL 4.60 §8.7
        self.append_expr(
            naga::Expression::Binary {
                op,
                left: a0,
                right: a1,
            },
            span,
        )
    }

    fn emit_relational_builtin(
        &mut self,
        bf: BuiltinFn,
        fun: naga::RelationalFunction,
        args: &[HirExprId],
        ret_ty: TypeId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let Some([a0_id]) = self.require_builtin_args::<1>(bf, args, span) else {
            return self.emit_error_placeholder(ret_ty, span);
        };
        let a0 = self.emit_rvalue(a0_id, block);
        self.append_expr(naga::Expression::Relational { fun, argument: a0 }, span)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_derivative_builtin(
        &mut self,
        bf: BuiltinFn,
        axis: naga::DerivativeAxis,
        ctrl: naga::DerivativeControl,
        args: &[HirExprId],
        ret_ty: TypeId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let Some([a0_id]) = self.require_builtin_args::<1>(bf, args, span) else {
            return self.emit_error_placeholder(ret_ty, span);
        };
        let a0 = self.emit_rvalue(a0_id, block);
        self.append_expr(
            naga::Expression::Derivative {
                axis,
                ctrl,
                expr: a0,
            },
            span,
        )
    }

    fn emit_modf(
        &mut self,
        args: &[HirExprId],
        ret_ty: TypeId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let Some([x_id, out_id]) = self.require_builtin_args::<2>(BuiltinFn::Modf, args, span)
        else {
            return self.emit_error_placeholder(ret_ty, span);
        };
        let x_ty = self.stage.exprs.get(x_id).ty;
        let x = self.emit_rvalue(x_id, block);
        let (size, scalar) = match self.stage.types.get(x_ty) {
            Type::Scalar(s) if s.is_float() => (None, emit_scalar(*s)),
            Type::Vector { scalar, size } if scalar.is_float() => {
                (Some(emit_vec_size(*size)), emit_scalar(*scalar))
            }
            _ => {
                self.push_emit_error(span, "modf requires float or double operand");
                return self.emit_error_placeholder(ret_ty, span);
            }
        };
        // WARN(spec-reading): lowers modf(x, out i) via PredeclaredType::ModfResult, storing AccessIndex(1) to out and returning AccessIndex(0), GLSL 4.60 §8.3
        let _ = self
            .mod_ctx
            .module
            .generate_predeclared_type(naga::PredeclaredType::ModfResult { size, scalar });
        let res = self.append_expr(
            naga::Expression::Math {
                fun: naga::MathFunction::Modf,
                arg: x,
                arg1: None,
                arg2: None,
                arg3: None,
            },
            span,
        );
        let fract = self.append_expr(
            naga::Expression::AccessIndex {
                base: res,
                index: 0,
            },
            span,
        );
        let whole = self.append_expr(
            naga::Expression::AccessIndex {
                base: res,
                index: 1,
            },
            span,
        );
        let stage = self.stage;
        store_out_arg(self, out_id, stage.types.get(ret_ty), whole, span, block);
        fract
    }

    pub(crate) fn emit_as_u32_arg(
        &mut self,
        arg_id: HirExprId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        let arg_ty = self.stage.exprs.get(arg_id).ty;
        let val = self.emit_rvalue(arg_id, block);
        // WARN(spec-reading): converts non-u32 offset/bits arguments of bitfieldExtract/bitfieldInsert to u32 via Expression::As, GLSL 4.60 §8.8
        if self.stage.types.get(arg_ty).scalar() == Some(ScalarTy::U32) {
            val
        } else {
            self.append_expr(
                naga::Expression::As {
                    expr: val,
                    kind: naga::ScalarKind::Uint,
                    convert: Some(4),
                },
                span,
            )
        }
    }

    fn emit_const_offset(
        &mut self,
        expr_id: HirExprId,
        span: Span,
        block: &mut naga::Block,
    ) -> naga::Handle<naga::Expression> {
        // WARN(spec-reading): folds constant sample offsets via try_eval_hir_const_with_limits to Naga Expression::Constant for SPIR-V ConstOffset, GLSL 4.60 §4.3.3
        if let Some(cv) = try_eval_hir_const_with_limits(self.stage, expr_id, self.limits) {
            let ty = self.stage.exprs.get(expr_id).ty;
            return self.emit_const_val(&cv, ty, span);
        }
        self.emit_rvalue(expr_id, block)
    }

    fn try_const_index(&self, index: HirExprId, base_ty: TypeId) -> Option<u32> {
        // WARN(spec-reading): folds constant indices via try_eval_hir_const_i32_with_limits and emits static AccessIndex only when non-negative and in-bounds, GLSL 4.60 §5.7
        let raw = try_eval_hir_const_i32_with_limits(self.stage, index, self.limits)?;
        let c = u32::try_from(raw).ok()?;
        let bound = match self.stage.types.get(base_ty) {
            Type::Vector { size, .. } => Some(size.count()),
            Type::Matrix { cols, .. } => Some(cols.count()),
            Type::Array {
                size: ArraySize::Constant(n),
                ..
            } => Some(*n),
            _ => None,
        };
        if bound.is_some_and(|limit| c >= limit) {
            return None;
        }
        Some(c)
    }

    fn peel_swizzle_chain(&self, mut expr_id: HirExprId) -> Option<(HirExprId, [u8; 4], u8)> {
        let mut cur_indices = [0_u8, 1, 2, 3];
        let mut cur_len = 0_u8;
        let mut saw_swizzle = false;

        // Bound by arena size so arbitrarily deep swizzle chains peel without a fixed depth drop.
        let limit = self.stage.exprs.len().max(1);
        for _ in 0..limit {
            let HirExprKind::Swizzle { base, indices, len } = self.stage.exprs.get(expr_id).kind
            else {
                break;
            };
            if !saw_swizzle {
                cur_indices = indices;
                cur_len = len;
                saw_swizzle = true;
            } else {
                let mut composed = [0_u8; 4];
                let count = usize::from(cur_len.min(4));
                for (dst, &idx) in composed[..count].iter_mut().zip(&cur_indices[..count]) {
                    *dst = indices[usize::from(idx.min(3))];
                }
                cur_indices = composed;
            }
            expr_id = base;
        }
        if saw_swizzle {
            Some((expr_id, cur_indices, cur_len))
        } else {
            None
        }
    }

    fn store_swizzle_components(
        &mut self,
        base_ptr: naga::Handle<naga::Expression>,
        value: naga::Handle<naga::Expression>,
        indices: [u8; 4],
        len: u8,
        span: Span,
        block: &mut naga::Block,
    ) {
        if len == 0 || len > 4 {
            self.push_emit_error(span, format!("invalid swizzle assignment length {len}"));
            return;
        }
        let count = usize::from(len);
        if count == 1 {
            let comp_ptr = self.append_expr(
                naga::Expression::AccessIndex {
                    base: base_ptr,
                    index: u32::from(indices[0]),
                },
                span,
            );
            self.flush_emit(block);
            block.push(
                naga::Statement::Store {
                    pointer: comp_ptr,
                    value,
                },
                ModuleContext::naga_span(span),
            );
            return;
        }

        // Extract and emit all RHS components before any Store so self-swizzles like v.xy = v.yx stay safe.
        let mut comp_vals = [value; 4];
        for (k, slot) in comp_vals.iter_mut().enumerate().take(count) {
            *slot = self.append_expr(
                naga::Expression::AccessIndex {
                    base: value,
                    index: k as u32,
                },
                span,
            );
        }
        let mut comp_ptrs = [base_ptr; 4];
        for (k, slot) in comp_ptrs.iter_mut().enumerate().take(count) {
            *slot = self.append_expr(
                naga::Expression::AccessIndex {
                    base: base_ptr,
                    index: u32::from(indices[k]),
                },
                span,
            );
        }
        self.flush_emit(block);
        let naga_span = ModuleContext::naga_span(span);
        for (&pointer, &val) in comp_ptrs[..count].iter().zip(&comp_vals[..count]) {
            block.push(
                naga::Statement::Store {
                    pointer,
                    value: val,
                },
                naga_span,
            );
        }
    }

    fn expr_has_side_effects(&self, expr_id: HirExprId) -> bool {
        // WARN(spec-reading): walks deduplicated HIR with a depth cap and treats walk errors as side-effecting, GLSL 4.60 §5.1
        hir_walk::expr_has_side_effects(self.stage, expr_id, Some(MAX_SIDE_EFFECT_DEPTH))
            .unwrap_or(true)
    }

    pub(crate) fn convert_scalar_or_vec(
        &mut self,
        val: naga::Handle<naga::Expression>,
        from: ScalarTy,
        to: ScalarTy,
        vec_size: Option<naga::VectorSize>,
        span: Span,
    ) -> naga::Handle<naga::Expression> {
        if from == to {
            return val;
        }
        // WARN(spec-reading): lowers T->bool as val != 0 and bool->T as Select(val, 1, 0) instead of Expression::As, GLSL 4.60 §5.4.1
        if to == ScalarTy::Bool {
            let zero_s = self.emit_scalar_literal(from, 0, span);
            let zero = self.splat_if_vec(zero_s, vec_size, span);
            return self.append_expr(
                naga::Expression::Binary {
                    op: naga::BinaryOperator::NotEqual,
                    left: val,
                    right: zero,
                },
                span,
            );
        }
        if from == ScalarTy::Bool {
            let one_s = self.emit_scalar_literal(to, 1, span);
            let one = self.splat_if_vec(one_s, vec_size, span);
            let zero_s = self.emit_scalar_literal(to, 0, span);
            let zero = self.splat_if_vec(zero_s, vec_size, span);
            return self.append_expr(
                naga::Expression::Select {
                    condition: val,
                    accept: one,
                    reject: zero,
                },
                span,
            );
        }
        let dst = emit_scalar(to);
        self.append_expr(
            naga::Expression::As {
                expr: val,
                kind: dst.kind,
                convert: Some(dst.width),
            },
            span,
        )
    }

    pub(crate) fn splat_if_vec(
        &mut self,
        scalar: naga::Handle<naga::Expression>,
        vec_size: Option<naga::VectorSize>,
        span: Span,
    ) -> naga::Handle<naga::Expression> {
        match vec_size {
            Some(size) => self.append_expr(
                naga::Expression::Splat {
                    size,
                    value: scalar,
                },
                span,
            ),
            None => scalar,
        }
    }

    fn splat_scalar_to_matrix(
        &mut self,
        scalar: naga::Handle<naga::Expression>,
        mat_ty: TypeId,
        cols: VecSize,
        rows: VecSize,
        span: Span,
    ) -> naga::Handle<naga::Expression> {
        let col = self.append_expr(
            naga::Expression::Splat {
                size: emit_vec_size(rows),
                value: scalar,
            },
            span,
        );
        let naga_ty = self.mod_ctx.emit_type(mat_ty, &self.stage.types);
        self.append_expr(
            naga::Expression::Compose {
                ty: naga_ty,
                components: vec![col; cols.count() as usize],
            },
            span,
        )
    }

    pub(crate) fn emit_zero_of(
        &mut self,
        ty: TypeId,
        span: Span,
    ) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        if !is_constructible_type(ty, &stage.types, 0) {
            self.push_emit_error(
                span,
                format!(
                    "cannot emit zero value of non-constructible type ({})",
                    describe_hir_type(stage.types.get(ty))
                ),
            );
            return self.append_expr(naga::Expression::Literal(naga::Literal::Bool(false)), span);
        }
        let naga_ty = self.mod_ctx.emit_type(ty, &stage.types);
        self.append_expr(naga::Expression::ZeroValue(naga_ty), span)
    }

    fn emit_error_placeholder(&mut self, ty: TypeId, span: Span) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        if !is_constructible_type(ty, &stage.types, 0) {
            return self.append_expr(naga::Expression::Literal(naga::Literal::Bool(false)), span);
        }
        let naga_ty = self.mod_ctx.emit_type(ty, &stage.types);
        self.append_expr(naga::Expression::ZeroValue(naga_ty), span)
    }

    fn emit_one_of(&mut self, ty: TypeId, span: Span) -> naga::Handle<naga::Expression> {
        let stage = self.stage;
        match stage.types.get(ty).clone() {
            Type::Scalar(s) => self.emit_scalar_literal(s, 1, span),
            Type::Vector { scalar, size } => {
                let one = self.emit_scalar_literal(scalar, 1, span);
                self.append_expr(
                    naga::Expression::Splat {
                        size: emit_vec_size(size),
                        value: one,
                    },
                    span,
                )
            }
            Type::Matrix { scalar, cols, rows } => {
                let one = self.emit_scalar_literal(scalar, 1, span);
                self.splat_scalar_to_matrix(one, ty, cols, rows, span)
            }
            other => {
                self.push_emit_error(
                    span,
                    format!(
                        "cannot emit unit value for non-arithmetic type ({})",
                        describe_hir_type(&other)
                    ),
                );
                self.emit_error_placeholder(ty, span)
            }
        }
    }

    pub(crate) fn emit_scalar_literal(
        &mut self,
        scalar: ScalarTy,
        val: u32,
        span: Span,
    ) -> naga::Handle<naga::Expression> {
        let lit = match scalar {
            ScalarTy::Bool => naga::Literal::Bool(val != 0),
            ScalarTy::I32 => naga::Literal::I32(val as i32),
            ScalarTy::U32 => naga::Literal::U32(val),
            ScalarTy::F32 => naga::Literal::F32(val as f32),
            ScalarTy::F64 => naga::Literal::F64(f64::from(val)),
        };
        self.append_expr(naga::Expression::Literal(lit), span)
    }
}

fn is_emittable_expr(expr: &naga::Expression) -> bool {
    if expr.needs_pre_emit() {
        return false;
    }
    !matches!(
        expr,
        naga::Expression::CallResult(_)
            | naga::Expression::AtomicResult { .. }
            | naga::Expression::WorkGroupUniformLoadResult { .. }
            | naga::Expression::RayQueryProceedResult
            | naga::Expression::SubgroupBallotResult
            | naga::Expression::SubgroupOperationResult { .. }
    )
}

fn len_to_vector_size(len: u8) -> naga::VectorSize {
    emit_vec_size(VecSize::from_count(u32::from(len)).unwrap_or(VecSize::Four))
}

fn swizzle_component(idx: u8) -> naga::SwizzleComponent {
    match idx {
        0 => naga::SwizzleComponent::X,
        1 => naga::SwizzleComponent::Y,
        2 => naga::SwizzleComponent::Z,
        _ => naga::SwizzleComponent::W,
    }
}

enum LvalueTarget {
    Ptr(naga::Handle<naga::Expression>),
    Swizzle {
        base_ptr: naga::Handle<naga::Expression>,
        root_ty: TypeId,
        indices: [u8; 4],
        len: u8,
    },
}

fn describe_hir_type(ty: &Type) -> &'static str {
    match ty {
        Type::Void => "void",
        Type::Scalar(_) => "scalar",
        Type::Vector { .. } => "vector",
        Type::Matrix { .. } => "matrix",
        Type::Array {
            size: ArraySize::Runtime,
            ..
        } => "runtime-sized array",
        Type::Array { .. } => "array",
        Type::Struct(_) => "struct",
        Type::CombinedSampler { .. } => "combined sampler",
        Type::Texture { .. } => "texture",
        Type::SamplerObject { .. } => "sampler",
        Type::Image { .. } => "image",
        Type::Atomic(_) => "atomic",
    }
}

fn is_handle_hir_type(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Texture { .. } | Type::SamplerObject { .. } | Type::Image { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage::StageKind;
    use crate::sym::BuiltinClass;
    use crate::test_util::{
        BackendCheckOpts, add_expr, add_expr_at, add_symbol, empty_stage, make_field,
        make_source_map, push_compute_entry, push_entry_point, push_fragment_entry,
        validate_all_backends,
    };
    use crate::types::{ImageDim, LayoutRule, SampledKind, StructDef};

    fn finish_fragment_entry(
        mut mod_ctx: ModuleContext,
        mut func: naga::Function,
        mut body: naga::Block,
        ret_ty: naga::Handle<naga::Type>,
        ret_val: naga::Handle<naga::Expression>,
    ) -> naga::Module {
        func.result = Some(naga::FunctionResult {
            ty: ret_ty,
            binding: Some(naga::Binding::Location {
                location: 0,
                interpolation: None,
                sampling: None,
                blend_src: None,
                per_primitive: false,
            }),
        });
        body.push(
            naga::Statement::Return {
                value: Some(ret_val),
            },
            naga::Span::UNDEFINED,
        );
        func.body = body;
        push_fragment_entry(&mut mod_ctx.module, func);
        mod_ctx.module
    }

    fn assert_emit_ranges_only_cover_emittable(func: &naga::Function, block: &naga::Block) {
        for stmt in block.iter() {
            match stmt {
                naga::Statement::Emit(range) => {
                    for h in range.clone() {
                        assert!(
                            is_emittable_expr(&func.expressions[h]),
                            "Emit range covered non-emittable expression: {:?}",
                            func.expressions[h]
                        );
                    }
                }
                naga::Statement::Block(b) => assert_emit_ranges_only_cover_emittable(func, b),
                naga::Statement::If { accept, reject, .. } => {
                    assert_emit_ranges_only_cover_emittable(func, accept);
                    assert_emit_ranges_only_cover_emittable(func, reject);
                }
                naga::Statement::Loop {
                    body, continuing, ..
                } => {
                    assert_emit_ranges_only_cover_emittable(func, body);
                    assert_emit_ranges_only_cover_emittable(func, continuing);
                }
                _ => {}
            }
        }
    }

    #[test]
    fn emit_ranges_never_cover_pre_emit_or_result_exprs() {
        let mut stage = empty_stage(StageKind::Fragment);
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let x_sym = add_symbol(&mut stage, "x", f32_ty, SymbolKind::Local);

        let c1 = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(2.0)), f32_ty);
        let x_ref = add_expr(&mut stage, HirExprKind::Symbol(x_sym), f32_ty);
        let add = add_expr(
            &mut stage,
            HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: x_ref,
                rhs: c1,
            },
            f32_ty,
        );
        let zero = add_expr(&mut stage, HirExprKind::ZeroValue, f32_ty);
        let sum = add_expr(
            &mut stage,
            HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: add,
                rhs: zero,
            },
            f32_ty,
        );
        let out_vec = add_expr(
            &mut stage,
            HirExprKind::Coerce {
                expr: sum,
                kind: Coercion::ScalarSplat(VecSize::Four),
            },
            vec4_ty,
        );

        let mut mod_ctx = ModuleContext::new();
        let naga_f32 = mod_ctx.emit_type(f32_ty, &stage.types);
        let naga_vec4 = mod_ctx.emit_type(vec4_ty, &stage.types);
        let limits = Limits::default();
        let mut emitter = FuncEmitter::new(&mut mod_ctx, &stage, Some("main".to_owned()), &limits);
        let lv = emitter.alloc_temp_local(naga_f32, None, Span::SYNTHETIC);
        emitter.locals.insert(x_sym, lv);

        let mut body = naga::Block::new();
        let init_val = emitter.append_expr(
            naga::Expression::Literal(naga::Literal::F32(1.0)),
            Span::SYNTHETIC,
        );
        emitter.emit_assign_value(x_ref, init_val, Span::SYNTHETIC, &mut body);
        let ret_val = emitter.emit_rvalue(out_vec, &mut body);
        emitter.flush_emit(&mut body);

        assert_emit_ranges_only_cover_emittable(&emitter.func, &body);
        let func = emitter.func;
        let module = finish_fragment_entry(mod_ctx, func, body, naga_vec4, ret_val);
        validate_all_backends(&module, BackendCheckOpts::default());
    }

    #[test]
    fn coercions_scalar_vector_bool_and_widen() {
        let mut stage = empty_stage(StageKind::Fragment);
        let i32_ty = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let u32_ty = stage.types.intern(Type::Scalar(ScalarTy::U32));
        let bool_ty = stage.types.intern(Type::Scalar(ScalarTy::Bool));
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let vec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });

        let ci = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(3)), i32_ty);
        let to_u = add_expr(
            &mut stage,
            HirExprKind::Coerce {
                expr: ci,
                kind: Coercion::IntToUint,
            },
            u32_ty,
        );
        let to_b = add_expr(
            &mut stage,
            HirExprKind::Coerce {
                expr: to_u,
                kind: Coercion::U32ToBool,
            },
            bool_ty,
        );
        let back_i = add_expr(
            &mut stage,
            HirExprKind::Coerce {
                expr: to_b,
                kind: Coercion::BoolToI32,
            },
            i32_ty,
        );
        let to_f = add_expr(
            &mut stage,
            HirExprKind::Coerce {
                expr: back_i,
                kind: Coercion::IntToFloat,
            },
            f32_ty,
        );
        let splat2 = add_expr(
            &mut stage,
            HirExprKind::Coerce {
                expr: to_f,
                kind: Coercion::ScalarSplat(VecSize::Two),
            },
            vec2_ty,
        );
        let widened = add_expr(
            &mut stage,
            HirExprKind::Coerce {
                expr: splat2,
                kind: Coercion::WidenToVec4,
            },
            vec4_ty,
        );

        let mut mod_ctx = ModuleContext::new();
        let naga_vec4 = mod_ctx.emit_type(vec4_ty, &stage.types);
        let limits = Limits::default();
        let mut emitter = FuncEmitter::new(&mut mod_ctx, &stage, Some("main".to_owned()), &limits);
        let mut body = naga::Block::new();
        let ret_val = emitter.emit_rvalue(widened, &mut body);
        emitter.flush_emit(&mut body);

        assert_emit_ranges_only_cover_emittable(&emitter.func, &body);
        let func = emitter.func;
        let module = finish_fragment_entry(mod_ctx, func, body, naga_vec4, ret_val);
        validate_all_backends(&module, BackendCheckOpts::default());
    }

    #[test]
    fn dynamic_matrix_index_spills_rvalue_to_temp_local() {
        let mut stage = empty_stage(StageKind::Fragment);
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let i32_ty = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let mat4_ty = stage.types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Four,
            rows: VecSize::Four,
        });
        let idx_sym = add_symbol(&mut stage, "idx", i32_ty, SymbolKind::Local);

        let one = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(1.0)), f32_ty);
        let mat_ctor = add_expr(
            &mut stage,
            HirExprKind::Compose {
                ty: mat4_ty,
                components: vec![one],
            },
            mat4_ty,
        );
        let idx_ref = add_expr(&mut stage, HirExprKind::Symbol(idx_sym), i32_ty);
        let col = add_expr(
            &mut stage,
            HirExprKind::Index {
                base: mat_ctor,
                index: idx_ref,
            },
            vec4_ty,
        );

        let mut mod_ctx = ModuleContext::new();
        let naga_i32 = mod_ctx.emit_type(i32_ty, &stage.types);
        let naga_vec4 = mod_ctx.emit_type(vec4_ty, &stage.types);
        let limits = Limits::default();
        let mut emitter = FuncEmitter::new(&mut mod_ctx, &stage, Some("main".to_owned()), &limits);
        let idx_lv = emitter.alloc_temp_local(naga_i32, None, Span::SYNTHETIC);
        emitter.locals.insert(idx_sym, idx_lv);

        let mut body = naga::Block::new();
        let idx_init = emitter.append_expr(
            naga::Expression::Literal(naga::Literal::I32(2)),
            Span::SYNTHETIC,
        );
        emitter.emit_assign_value(idx_ref, idx_init, Span::SYNTHETIC, &mut body);
        let ret_val = emitter.emit_rvalue(col, &mut body);
        emitter.flush_emit(&mut body);

        assert!(
            emitter.func.local_variables.len() >= 2,
            "expected rvalue matrix to spill to a temp local"
        );
        assert_emit_ranges_only_cover_emittable(&emitter.func, &body);
        let func = emitter.func;
        let module = finish_fragment_entry(mod_ctx, func, body, naga_vec4, ret_val);
        validate_all_backends(&module, BackendCheckOpts::default());
    }

    #[test]
    fn sample_load_and_query_image() {
        let mut stage = empty_stage(StageKind::Fragment);
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let i32_ty = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let vec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let ivec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });
        let ivec3_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Three,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let tex_ty = stage.types.intern(Type::Texture {
            dim: ImageDim::D2,
            arrayed: true,
            multisampled: false,
            depth: false,
            kind: SampledKind::Float,
        });
        let smp_ty = stage
            .types
            .intern(Type::SamplerObject { comparison: false });
        let tex_sym = add_symbol(&mut stage, "tex", tex_ty, SymbolKind::TextureHandle);
        let smp_sym = add_symbol(&mut stage, "smp", smp_ty, SymbolKind::SamplerHandle);

        let tex_ref = add_expr(&mut stage, HirExprKind::Symbol(tex_sym), tex_ty);
        let smp_ref = add_expr(&mut stage, HirExprKind::Symbol(smp_sym), smp_ty);
        let uv_c = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(0.5)), f32_ty);
        let uv = add_expr(
            &mut stage,
            HirExprKind::Compose {
                ty: vec2_ty,
                components: vec![uv_c],
            },
            vec2_ty,
        );
        let layer = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(0)), i32_ty);
        let off_x = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(1)), i32_ty);
        let off_y = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(-1)), i32_ty);
        let offset = add_expr(
            &mut stage,
            HirExprKind::Compose {
                ty: ivec2_ty,
                components: vec![off_x, off_y],
            },
            ivec2_ty,
        );
        let sampled = add_expr(
            &mut stage,
            HirExprKind::SampleImage {
                texture: tex_ref,
                sampler: smp_ref,
                coord: uv,
                array_index: Some(layer),
                offset: Some(offset),
                lod: SampleLod::Zero,
                depth_ref: None,
                gather_component: None,
                clamp_to_edge: false,
            },
            vec4_ty,
        );
        let texel_coord = add_expr(
            &mut stage,
            HirExprKind::Compose {
                ty: ivec2_ty,
                components: vec![layer, layer],
            },
            ivec2_ty,
        );
        let loaded = add_expr(
            &mut stage,
            HirExprKind::LoadImage {
                image: tex_ref,
                coord: texel_coord,
                array_index: Some(layer),
                sample: None,
                level: Some(layer),
                coord_capture: None,
            },
            vec4_ty,
        );
        let sz_query = add_expr(
            &mut stage,
            HirExprKind::ImageQuery {
                image: tex_ref,
                query: ImageQueryKind::Size { level: Some(layer) },
            },
            ivec3_ty,
        );
        let sz_x = add_expr(
            &mut stage,
            HirExprKind::Swizzle {
                base: sz_query,
                indices: [0, 0, 0, 0],
                len: 1,
            },
            i32_ty,
        );
        let sz_f = add_expr(
            &mut stage,
            HirExprKind::Coerce {
                expr: sz_x,
                kind: Coercion::IntToFloat,
            },
            f32_ty,
        );
        let sum = add_expr(
            &mut stage,
            HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: sampled,
                rhs: loaded,
            },
            vec4_ty,
        );
        let scaled = add_expr(
            &mut stage,
            HirExprKind::Binary {
                op: BinaryOp::Mul,
                lhs: sum,
                rhs: sz_f,
            },
            vec4_ty,
        );

        let mut mod_ctx = ModuleContext::new();
        let naga_tex_ty = mod_ctx.emit_type(tex_ty, &stage.types);
        let naga_smp_ty = mod_ctx.emit_type(smp_ty, &stage.types);
        let naga_vec4 = mod_ctx.emit_type(vec4_ty, &stage.types);
        let tex_gv = mod_ctx.module.global_variables.append(
            naga::GlobalVariable {
                name: Some("tex".to_owned()),
                space: naga::AddressSpace::Handle,
                binding: Some(naga::ResourceBinding {
                    group: 0,
                    binding: 0,
                }),
                ty: naga_tex_ty,
                init: None,
                memory_decorations: naga::MemoryDecorations::empty(),
            },
            naga::Span::UNDEFINED,
        );
        let smp_gv = mod_ctx.module.global_variables.append(
            naga::GlobalVariable {
                name: Some("smp".to_owned()),
                space: naga::AddressSpace::Handle,
                binding: Some(naga::ResourceBinding {
                    group: 0,
                    binding: 1,
                }),
                ty: naga_smp_ty,
                init: None,
                memory_decorations: naga::MemoryDecorations::empty(),
            },
            naga::Span::UNDEFINED,
        );
        mod_ctx.global_map.insert(tex_sym, tex_gv);
        mod_ctx.global_map.insert(smp_sym, smp_gv);

        let limits = Limits::default();
        let mut emitter = FuncEmitter::new(&mut mod_ctx, &stage, Some("main".to_owned()), &limits);
        let mut body = naga::Block::new();
        let ret_val = emitter.emit_rvalue(scaled, &mut body);
        emitter.flush_emit(&mut body);

        assert_emit_ranges_only_cover_emittable(&emitter.func, &body);
        let func = emitter.func;
        let module = finish_fragment_entry(mod_ctx, func, body, naga_vec4, ret_val);
        validate_all_backends(&module, BackendCheckOpts::default());
    }

    #[test]
    fn math_relational_derivative_and_bitfield_builtins() {
        let mut stage = empty_stage(StageKind::Fragment);
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let i32_ty = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let u32_ty = stage.types.intern(Type::Scalar(ScalarTy::U32));
        let bool_ty = stage.types.intern(Type::Scalar(ScalarTy::Bool));
        let vec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let bvec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::Bool,
            size: VecSize::Two,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let mat2_ty = stage.types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Two,
            rows: VecSize::Two,
        });

        let f_half = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(0.5)), f32_ty);
        let f_one = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(1.0)), f32_ty);
        let f_zero = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(0.0)), f32_ty);
        let v2 = add_expr(
            &mut stage,
            HirExprKind::Compose {
                ty: vec2_ty,
                components: vec![f_half, f_one],
            },
            vec2_ty,
        );
        let clamped = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Clamp),
                args: vec![v2, f_zero, f_one],
            },
            vec2_ty,
        );
        let sin_v = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Sin),
                args: vec![clamped],
            },
            vec2_ty,
        );
        let deriv = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::DFdx),
                args: vec![sin_v],
            },
            vec2_ty,
        );
        let cmp = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::LessThan),
                args: vec![deriv, v2],
            },
            bvec2_ty,
        );
        let any_cmp = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Any),
                args: vec![cmp],
            },
            bool_ty,
        );
        let u_val = add_expr(
            &mut stage,
            HirExprKind::Const(ConstValue::U32(0xF0)),
            u32_ty,
        );
        let i_off = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(2)), i32_ty);
        let i_cnt = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(4)), i32_ty);
        let ext = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::BitfieldExtract),
                args: vec![u_val, i_off, i_cnt],
            },
            u32_ty,
        );
        let bits = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::BitCount),
                args: vec![ext],
            },
            i32_ty,
        );
        let bits_f = add_expr(
            &mut stage,
            HirExprKind::Coerce {
                expr: bits,
                kind: Coercion::IntToFloat,
            },
            f32_ty,
        );
        let outer = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::OuterProduct),
                args: vec![v2, deriv],
            },
            mat2_ty,
        );
        let i_zero = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(0)), i32_ty);
        let col0 = add_expr(
            &mut stage,
            HirExprKind::Index {
                base: outer,
                index: i_zero,
            },
            vec2_ty,
        );
        let sel_f = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Mix),
                args: vec![f_zero, bits_f, any_cmp],
            },
            f32_ty,
        );
        let out_vec = add_expr(
            &mut stage,
            HirExprKind::Compose {
                ty: vec4_ty,
                components: vec![col0, sel_f, f_one],
            },
            vec4_ty,
        );

        let mut mod_ctx = ModuleContext::new();
        let naga_vec4 = mod_ctx.emit_type(vec4_ty, &stage.types);
        let limits = Limits::default();
        let mut emitter = FuncEmitter::new(&mut mod_ctx, &stage, Some("main".to_owned()), &limits);
        let mut body = naga::Block::new();
        let ret_val = emitter.emit_rvalue(out_vec, &mut body);
        emitter.flush_emit(&mut body);

        assert_emit_ranges_only_cover_emittable(&emitter.func, &body);
        let func = emitter.func;
        let module = finish_fragment_entry(mod_ctx, func, body, naga_vec4, ret_val);
        validate_all_backends(&module, BackendCheckOpts::default());
    }

    #[test]
    fn runtime_array_length_on_ssbo() {
        let mut stage = empty_stage(StageKind::Fragment);
        let i32_ty = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let dyn_arr_ty = stage.types.intern(Type::Array {
            elem: f32_ty,
            size: ArraySize::Runtime,
            stride: Some(4),
        });
        let ssbo_ty = stage.types.intern(Type::Struct(StructDef {
            name: Some("Buf".to_owned()),
            fields: vec![make_field("data", dyn_arr_ty, Some(0))],
            layout: Some(LayoutRule::Std430),
            size: 4,
            align: 4,
            is_interface_block: true,
        }));
        let ssbo_sym = add_symbol(
            &mut stage,
            "buf",
            ssbo_ty,
            SymbolKind::StorageBlock {
                block_name: "Buf".to_owned(),
            },
        );
        let ssbo_ref = add_expr(&mut stage, HirExprKind::Symbol(ssbo_sym), ssbo_ty);
        let arr_field = add_expr(
            &mut stage,
            HirExprKind::Field {
                base: ssbo_ref,
                field_index: 0,
            },
            dyn_arr_ty,
        );
        let arr_len = add_expr(
            &mut stage,
            HirExprKind::RuntimeArrayLength { array: arr_field },
            i32_ty,
        );
        let len_f = add_expr(
            &mut stage,
            HirExprKind::Coerce {
                expr: arr_len,
                kind: Coercion::IntToFloat,
            },
            f32_ty,
        );
        let out_vec = add_expr(
            &mut stage,
            HirExprKind::Coerce {
                expr: len_f,
                kind: Coercion::ScalarSplat(VecSize::Four),
            },
            vec4_ty,
        );

        let mut mod_ctx = ModuleContext::new();
        let naga_ssbo_ty = mod_ctx.emit_type(ssbo_ty, &stage.types);
        let naga_vec4 = mod_ctx.emit_type(vec4_ty, &stage.types);
        let ssbo_gv = mod_ctx.module.global_variables.append(
            naga::GlobalVariable {
                name: Some("buf".to_owned()),
                space: naga::AddressSpace::Storage {
                    access: naga::StorageAccess::LOAD,
                },
                binding: Some(naga::ResourceBinding {
                    group: 0,
                    binding: 0,
                }),
                ty: naga_ssbo_ty,
                init: None,
                memory_decorations: naga::MemoryDecorations::empty(),
            },
            naga::Span::UNDEFINED,
        );
        mod_ctx.global_map.insert(ssbo_sym, ssbo_gv);

        let limits = Limits::default();
        let mut emitter = FuncEmitter::new(&mut mod_ctx, &stage, Some("main".to_owned()), &limits);
        let mut body = naga::Block::new();
        let ret_val = emitter.emit_rvalue(out_vec, &mut body);
        emitter.flush_emit(&mut body);

        assert_emit_ranges_only_cover_emittable(&emitter.func, &body);
        let func = emitter.func;
        let module = finish_fragment_entry(mod_ctx, func, body, naga_vec4, ret_val);
        validate_all_backends(&module, BackendCheckOpts::default());
    }

    #[test]
    fn swizzle_assign_inc_dec_short_circuit_and_vec_equality() {
        let mut stage = empty_stage(StageKind::Fragment);
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let bool_ty = stage.types.intern(Type::Scalar(ScalarTy::Bool));
        let vec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let v_sym = add_symbol(&mut stage, "v", vec4_ty, SymbolKind::Local);

        let v_ref = add_expr(&mut stage, HirExprKind::Symbol(v_sym), vec4_ty);
        let v_xy = add_expr(
            &mut stage,
            HirExprKind::Swizzle {
                base: v_ref,
                indices: [0, 1, 0, 0],
                len: 2,
            },
            vec2_ty,
        );
        let v_yx = add_expr(
            &mut stage,
            HirExprKind::Swizzle {
                base: v_ref,
                indices: [1, 0, 0, 0],
                len: 2,
            },
            vec2_ty,
        );
        let swap = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: v_xy,
                rhs: v_yx,
            },
            vec2_ty,
        );
        let v_z = add_expr(
            &mut stage,
            HirExprKind::Swizzle {
                base: v_ref,
                indices: [2, 0, 0, 0],
                len: 1,
            },
            f32_ty,
        );
        let inc_z = add_expr(
            &mut stage,
            HirExprKind::Unary {
                op: UnaryOp::PostInc,
                operand: v_z,
            },
            f32_ty,
        );
        let vec_eq = add_expr(
            &mut stage,
            HirExprKind::Binary {
                op: BinaryOp::Eq,
                lhs: v_xy,
                rhs: v_yx,
            },
            bool_ty,
        );
        let f_zero = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(0.0)), f32_ty);
        let rhs_side = add_expr(
            &mut stage,
            HirExprKind::Binary {
                op: BinaryOp::Gt,
                lhs: inc_z,
                rhs: f_zero,
            },
            bool_ty,
        );
        let sc_and = add_expr(
            &mut stage,
            HirExprKind::Binary {
                op: BinaryOp::LogAnd,
                lhs: vec_eq,
                rhs: rhs_side,
            },
            bool_ty,
        );
        let zero_v = add_expr(&mut stage, HirExprKind::ZeroValue, vec4_ty);
        let chosen = add_expr(
            &mut stage,
            HirExprKind::Ternary {
                cond: sc_and,
                then_expr: v_ref,
                else_expr: zero_v,
            },
            vec4_ty,
        );

        let mut mod_ctx = ModuleContext::new();
        let naga_vec4 = mod_ctx.emit_type(vec4_ty, &stage.types);
        let limits = Limits::default();
        let mut emitter = FuncEmitter::new(&mut mod_ctx, &stage, Some("main".to_owned()), &limits);
        let v_lv = emitter.alloc_temp_local(naga_vec4, None, Span::SYNTHETIC);
        emitter.locals.insert(v_sym, v_lv);

        let mut body = naga::Block::new();
        let init_v = emitter.append_expr(naga::Expression::ZeroValue(naga_vec4), Span::SYNTHETIC);
        emitter.emit_assign_value(v_ref, init_v, Span::SYNTHETIC, &mut body);
        let _ = emitter.emit_rvalue(swap, &mut body);
        let ret_val = emitter.emit_rvalue(chosen, &mut body);
        emitter.flush_emit(&mut body);

        assert_emit_ranges_only_cover_emittable(&emitter.func, &body);
        let func = emitter.func;
        let module = finish_fragment_entry(mod_ctx, func, body, naga_vec4, ret_val);
        validate_all_backends(&module, BackendCheckOpts::default());
    }

    #[test]
    fn lowered_ternary_image_operations_avoid_handle_locals() {
        let mut stage = empty_stage(StageKind::Compute);
        let bool_ty = stage.types.intern(Type::Scalar(ScalarTy::Bool));
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let i32_ty = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let vec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let ivec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let tex_ty = stage.types.intern(Type::Texture {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            depth: false,
            kind: SampledKind::Float,
        });
        let smp_ty = stage
            .types
            .intern(Type::SamplerObject { comparison: false });
        let out_ssbo_ty = stage.types.intern(Type::Struct(StructDef {
            name: Some("OutBuf".to_owned()),
            fields: vec![make_field("color", vec4_ty, Some(0))],
            layout: Some(LayoutRule::Std430),
            size: 16,
            align: 16,
            is_interface_block: true,
        }));

        let cond_sym = add_symbol(&mut stage, "alt_frame", bool_ty, SymbolKind::Local);
        let tex_a = add_symbol(&mut stage, "tex_a", tex_ty, SymbolKind::TextureHandle);
        let tex_b = add_symbol(&mut stage, "tex_b", tex_ty, SymbolKind::TextureHandle);
        let smp_a = add_symbol(&mut stage, "smp_a", smp_ty, SymbolKind::SamplerHandle);
        let smp_b = add_symbol(&mut stage, "smp_b", smp_ty, SymbolKind::SamplerHandle);
        let out_sym = add_symbol(
            &mut stage,
            "out_buf",
            out_ssbo_ty,
            SymbolKind::StorageBlock {
                block_name: "OutBuf".to_owned(),
            },
        );

        let cond_ref = add_expr(&mut stage, HirExprKind::Symbol(cond_sym), bool_ty);
        let tex_a_ref = add_expr(&mut stage, HirExprKind::Symbol(tex_a), tex_ty);
        let tex_b_ref = add_expr(&mut stage, HirExprKind::Symbol(tex_b), tex_ty);
        let smp_a_ref = add_expr(&mut stage, HirExprKind::Symbol(smp_a), smp_ty);
        let smp_b_ref = add_expr(&mut stage, HirExprKind::Symbol(smp_b), smp_ty);
        let select = |stage: &mut TypedStage, [then_expr, else_expr]: [HirExprId; 2], ty| {
            add_expr(
                stage,
                HirExprKind::Ternary {
                    cond: cond_ref,
                    then_expr,
                    else_expr,
                },
                ty,
            )
        };
        let half = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(0.5)), f32_ty);
        let uv = add_expr(
            &mut stage,
            HirExprKind::Compose {
                ty: vec2_ty,
                components: vec![half],
            },
            vec2_ty,
        );
        let lod0 = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(0.0)), f32_ty);
        let samples = [(tex_a_ref, smp_a_ref), (tex_b_ref, smp_b_ref)].map(|(texture, sampler)| {
            add_expr(
                &mut stage,
                HirExprKind::SampleImage {
                    texture,
                    sampler,
                    coord: uv,
                    array_index: None,
                    offset: None,
                    lod: SampleLod::Exact(lod0),
                    depth_ref: None,
                    gather_component: None,
                    clamp_to_edge: false,
                },
                vec4_ty,
            )
        });
        let sampled = select(&mut stage, samples, vec4_ty);
        let i0 = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(0)), i32_ty);
        let icoord = add_expr(
            &mut stage,
            HirExprKind::Compose {
                ty: ivec2_ty,
                components: vec![i0, i0],
            },
            ivec2_ty,
        );
        let loads = [tex_a_ref, tex_b_ref].map(|image| {
            add_expr(
                &mut stage,
                HirExprKind::LoadImage {
                    image,
                    coord: icoord,
                    array_index: None,
                    sample: None,
                    level: Some(i0),
                    coord_capture: None,
                },
                vec4_ty,
            )
        });
        let loaded = select(&mut stage, loads, vec4_ty);
        let sizes = [tex_a_ref, tex_b_ref].map(|image| {
            add_expr(
                &mut stage,
                HirExprKind::ImageQuery {
                    image,
                    query: ImageQueryKind::Size { level: Some(i0) },
                },
                ivec2_ty,
            )
        });
        let sz = select(&mut stage, sizes, ivec2_ty);
        let sz_x = add_expr(
            &mut stage,
            HirExprKind::Swizzle {
                base: sz,
                indices: [0, 0, 0, 0],
                len: 1,
            },
            i32_ty,
        );
        let sz_f = add_expr(
            &mut stage,
            HirExprKind::Coerce {
                expr: sz_x,
                kind: Coercion::IntToFloat,
            },
            f32_ty,
        );
        let sum = add_expr(
            &mut stage,
            HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: sampled,
                rhs: loaded,
            },
            vec4_ty,
        );
        let final_color = add_expr(
            &mut stage,
            HirExprKind::Binary {
                op: BinaryOp::Mul,
                lhs: sum,
                rhs: sz_f,
            },
            vec4_ty,
        );
        let out_ref = add_expr(&mut stage, HirExprKind::Symbol(out_sym), out_ssbo_ty);
        let out_field = add_expr(
            &mut stage,
            HirExprKind::Field {
                base: out_ref,
                field_index: 0,
            },
            vec4_ty,
        );

        let mut mod_ctx = ModuleContext::new();
        let naga_bool = mod_ctx.emit_type(bool_ty, &stage.types);
        let naga_tex = mod_ctx.emit_type(tex_ty, &stage.types);
        let naga_smp = mod_ctx.emit_type(smp_ty, &stage.types);
        let naga_ssbo = mod_ctx.emit_type(out_ssbo_ty, &stage.types);
        for (sym, name, ty, binding) in [
            (tex_a, "tex_a", naga_tex, 0),
            (tex_b, "tex_b", naga_tex, 1),
            (smp_a, "smp_a", naga_smp, 2),
            (smp_b, "smp_b", naga_smp, 3),
        ] {
            let gv = mod_ctx.module.global_variables.append(
                naga::GlobalVariable {
                    name: Some(name.to_owned()),
                    space: naga::AddressSpace::Handle,
                    binding: Some(naga::ResourceBinding { group: 0, binding }),
                    ty,
                    init: None,
                    memory_decorations: naga::MemoryDecorations::empty(),
                },
                naga::Span::UNDEFINED,
            );
            mod_ctx.global_map.insert(sym, gv);
        }
        let out_gv = mod_ctx.module.global_variables.append(
            naga::GlobalVariable {
                name: Some("out_buf".to_owned()),
                space: naga::AddressSpace::Storage {
                    access: naga::StorageAccess::LOAD | naga::StorageAccess::STORE,
                },
                binding: Some(naga::ResourceBinding {
                    group: 0,
                    binding: 4,
                }),
                ty: naga_ssbo,
                init: None,
                memory_decorations: naga::MemoryDecorations::empty(),
            },
            naga::Span::UNDEFINED,
        );
        mod_ctx.global_map.insert(out_sym, out_gv);

        let limits = Limits::default();
        let mut emitter = FuncEmitter::new(&mut mod_ctx, &stage, Some("main".to_owned()), &limits);
        let cond_lv = emitter.alloc_temp_local(naga_bool, None, Span::SYNTHETIC);
        emitter.locals.insert(cond_sym, cond_lv);
        let mut body = naga::Block::new();
        let cond_init = emitter.append_expr(
            naga::Expression::Literal(naga::Literal::Bool(true)),
            Span::SYNTHETIC,
        );
        emitter.emit_assign_value(cond_ref, cond_init, Span::SYNTHETIC, &mut body);
        let color_val = emitter.emit_rvalue(final_color, &mut body);
        emitter.emit_assign_value(out_field, color_val, Span::SYNTHETIC, &mut body);
        emitter.flush_emit(&mut body);

        assert!(
            emitter.diagnostics.is_empty(),
            "lowered ternary image operations must not report diagnostics: {:?}",
            emitter.diagnostics
        );
        assert_eq!(
            body.iter()
                .filter(|stmt| matches!(stmt, naga::Statement::If { .. }))
                .count(),
            3,
            "sample, load, and query must each stay inside their selected branch"
        );
        assert_emit_ranges_only_cover_emittable(&emitter.func, &body);
        for (_, lv) in emitter.func.local_variables.iter() {
            assert!(
                !matches!(
                    emitter.mod_ctx.module.types[lv.ty].inner,
                    naga::TypeInner::Image { .. }
                        | naga::TypeInner::Sampler { .. }
                        | naga::TypeInner::BindingArray { .. }
                        | naga::TypeInner::Atomic(_)
                ),
                "unexpected non-constructible local variable: {:?}",
                lv
            );
        }
        let mut func = emitter.func;
        func.body = body;
        push_entry_point(
            &mut mod_ctx.module,
            "main",
            naga::ShaderStage::Compute,
            [8, 8, 1],
            func,
        );
        validate_all_backends(&mod_ctx.module, BackendCheckOpts::default());
    }

    #[test]
    fn unlowered_and_non_constructible_constructs_report_diagnostics() {
        let mut stage = empty_stage(StageKind::Compute);
        stage.source_map = make_source_map(
            "program/composite11.csh",
            &[
                (0, 16, 194, 5),
                (16, 32, 195, 5),
                (32, 48, 196, 5),
                (48, 64, 197, 5),
                (64, 80, 198, 5),
                (80, 96, 199, 5),
            ],
        );
        let span_at = |idx: u32| Span::new(idx * 16, idx * 16 + 8);

        let bool_ty = stage.types.intern(Type::Scalar(ScalarTy::Bool));
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let i32_ty = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let vec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let cs_ty = stage.types.intern(Type::CombinedSampler {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            shadow: false,
            kind: SampledKind::Float,
        });
        let tex_ty = stage.types.intern(Type::Texture {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            depth: false,
            kind: SampledKind::Float,
        });
        let cs_arr_ty = stage.types.intern(Type::Array {
            elem: cs_ty,
            size: ArraySize::Constant(2),
            stride: None,
        });
        let rt_arr_ty = stage.types.intern(Type::Array {
            elem: i32_ty,
            size: ArraySize::Runtime,
            stride: Some(4),
        });

        let cs_a = add_symbol(
            &mut stage,
            "texDiffuseRT",
            cs_ty,
            SymbolKind::CombinedSampler,
        );
        let cs_b = add_symbol(
            &mut stage,
            "texDiffuseRT_alt",
            cs_ty,
            SymbolKind::CombinedSampler,
        );
        let tex_a = add_symbol(&mut stage, "tex_a", tex_ty, SymbolKind::TextureHandle);
        let tex_b = add_symbol(&mut stage, "tex_b", tex_ty, SymbolKind::TextureHandle);
        let cs_arr = add_symbol(
            &mut stage,
            "tex_arr",
            cs_arr_ty,
            SymbolKind::CombinedSampler,
        );
        let rt_arr = add_symbol(&mut stage, "rt_arr", rt_arr_ty, SymbolKind::Local);
        let idx_sym = add_symbol(&mut stage, "dyn_idx", i32_ty, SymbolKind::Local);

        let cond = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::Bool(true)),
            bool_ty,
            span_at(0),
        );
        let cs_a_ref = add_expr_at(&mut stage, HirExprKind::Symbol(cs_a), cs_ty, span_at(0));
        let cs_b_ref = add_expr_at(&mut stage, HirExprKind::Symbol(cs_b), cs_ty, span_at(0));
        let cs_tern = add_expr_at(
            &mut stage,
            HirExprKind::Ternary {
                cond,
                then_expr: cs_a_ref,
                else_expr: cs_b_ref,
            },
            cs_ty,
            span_at(1),
        );
        let uv_zero = add_expr_at(&mut stage, HirExprKind::ZeroValue, vec2_ty, span_at(0));
        let lod0 = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::F32(0.0)),
            f32_ty,
            span_at(0),
        );
        let unlowered_tex_call = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::TextureLod),
                args: vec![cs_tern, uv_zero, lod0],
            },
            vec4_ty,
            span_at(0),
        );
        let cs_zero = add_expr_at(&mut stage, HirExprKind::ZeroValue, cs_ty, span_at(2));
        let dyn_idx = add_expr_at(&mut stage, HirExprKind::Symbol(idx_sym), i32_ty, span_at(3));
        let cs_arr_ref = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(cs_arr),
            cs_arr_ty,
            span_at(3),
        );
        let cs_arr_idx = add_expr_at(
            &mut stage,
            HirExprKind::Index {
                base: cs_arr_ref,
                index: dyn_idx,
            },
            cs_ty,
            span_at(3),
        );
        let rt_arr_ref = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(rt_arr),
            rt_arr_ty,
            span_at(4),
        );
        let rt_arr_idx = add_expr_at(
            &mut stage,
            HirExprKind::Index {
                base: rt_arr_ref,
                index: dyn_idx,
            },
            i32_ty,
            span_at(4),
        );
        let tex_a_ref = add_expr_at(&mut stage, HirExprKind::Symbol(tex_a), tex_ty, span_at(5));
        let tex_b_ref = add_expr_at(&mut stage, HirExprKind::Symbol(tex_b), tex_ty, span_at(5));
        let bare_tex_tern = add_expr_at(
            &mut stage,
            HirExprKind::Ternary {
                cond,
                then_expr: tex_a_ref,
                else_expr: tex_b_ref,
            },
            tex_ty,
            span_at(5),
        );

        let mut mod_ctx = ModuleContext::new();
        let naga_i32 = mod_ctx.emit_type(i32_ty, &stage.types);
        let naga_tex = mod_ctx.emit_type(tex_ty, &stage.types);
        for (sym, name, binding) in [(tex_a, "tex_a", 0), (tex_b, "tex_b", 1)] {
            let gv = mod_ctx.module.global_variables.append(
                naga::GlobalVariable {
                    name: Some(name.to_owned()),
                    space: naga::AddressSpace::Handle,
                    binding: Some(naga::ResourceBinding { group: 0, binding }),
                    ty: naga_tex,
                    init: None,
                    memory_decorations: naga::MemoryDecorations::empty(),
                },
                naga::Span::UNDEFINED,
            );
            mod_ctx.global_map.insert(sym, gv);
        }

        let limits = Limits::default();
        let mut emitter = FuncEmitter::new(&mut mod_ctx, &stage, Some("main".to_owned()), &limits);
        let idx_lv = emitter.alloc_temp_local(naga_i32, None, Span::SYNTHETIC);
        emitter.locals.insert(idx_sym, idx_lv);
        let mut body = naga::Block::new();

        let _ = emitter.emit_rvalue(unlowered_tex_call, &mut body);
        let _ = emitter.emit_rvalue(cs_tern, &mut body);
        let _ = emitter.emit_rvalue(cs_zero, &mut body);
        let _ = emitter.emit_rvalue(cs_arr_idx, &mut body);
        let _ = emitter.emit_rvalue(rt_arr_idx, &mut body);
        let _ = emitter.emit_rvalue(bare_tex_tern, &mut body);
        emitter.flush_emit(&mut body);

        let expected: &[(u32, &str)] = &[
            (194, "TextureLod"),
            (195, "combined-sampler ternary"),
            (196, "zero value of non-constructible type"),
            (197, "combined-sampler array index"),
            (198, "non-pointer non-constructible array"),
            (199, "conditional texture handle must be lowered"),
        ];
        assert_eq!(
            emitter.diagnostics.len(),
            expected.len(),
            "diagnostics: {:?}",
            emitter.diagnostics
        );
        for (diag, &(exp_line, exp_substr)) in emitter.diagnostics.iter().zip(expected.iter()) {
            assert_eq!(diag.severity, Severity::Error);
            assert_eq!(diag.code, DiagCode::InternalError);
            assert_eq!(diag.file, "program/composite11.csh");
            assert_eq!(diag.line, exp_line);
            assert_eq!(diag.column, 5);
            assert!(
                diag.message.contains(exp_substr),
                "expected diagnostic message {:?} to contain {:?}",
                diag.message,
                exp_substr
            );
        }
    }

    #[test]
    fn indexed_swizzle_and_deep_swizzle_chain_lvalues() {
        let mut stage = empty_stage(StageKind::Fragment);
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let i32_ty = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let vec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let vec3_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Three,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let mat4_ty = stage.types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Four,
            rows: VecSize::Four,
        });

        let v_sym = add_symbol(&mut stage, "v", vec4_ty, SymbolKind::Local);
        let m_sym = add_symbol(&mut stage, "m", mat4_ty, SymbolKind::Local);
        let i_sym = add_symbol(&mut stage, "i", i32_ty, SymbolKind::Local);

        let v_ref = add_expr(&mut stage, HirExprKind::Symbol(v_sym), vec4_ty);
        let m_ref = add_expr(&mut stage, HirExprKind::Symbol(m_sym), mat4_ty);
        let i_ref = add_expr(&mut stage, HirExprKind::Symbol(i_sym), i32_ty);
        let c0 = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(0)), i32_ty);
        let c1 = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(1)), i32_ty);
        let f1 = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(1.0)), f32_ty);
        let f2 = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(2.0)), f32_ty);
        let f3 = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(3.0)), f32_ty);
        let f4 = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(4.0)), f32_ty);
        let f5 = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(5.0)), f32_ty);
        let f6 = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(6.0)), f32_ty);
        let f7 = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(7.0)), f32_ty);
        let f8 = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(8.0)), f32_ty);

        let v_xyz = add_expr(
            &mut stage,
            HirExprKind::Swizzle {
                base: v_ref,
                indices: [0, 1, 2, 0],
                len: 3,
            },
            vec3_ty,
        );
        let v_xyz_0 = add_expr(
            &mut stage,
            HirExprKind::Index {
                base: v_xyz,
                index: c0,
            },
            f32_ty,
        );
        let assign_const = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: v_xyz_0,
                rhs: f1,
            },
            f32_ty,
        );

        let v_wzy = add_expr(
            &mut stage,
            HirExprKind::Swizzle {
                base: v_ref,
                indices: [3, 2, 1, 0],
                len: 3,
            },
            vec3_ty,
        );
        let v_wzy_0 = add_expr(
            &mut stage,
            HirExprKind::Index {
                base: v_wzy,
                index: c0,
            },
            f32_ty,
        );
        let compound_const = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::AddAssign,
                lhs: v_wzy_0,
                rhs: f2,
            },
            f32_ty,
        );
        let v_wzy_1 = add_expr(
            &mut stage,
            HirExprKind::Index {
                base: v_wzy,
                index: c1,
            },
            f32_ty,
        );
        let pre_inc_const = add_expr(
            &mut stage,
            HirExprKind::Unary {
                op: UnaryOp::PreInc,
                operand: v_wzy_1,
            },
            f32_ty,
        );

        let v_wzy_i = add_expr(
            &mut stage,
            HirExprKind::Index {
                base: v_wzy,
                index: i_ref,
            },
            f32_ty,
        );
        let assign_dyn = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: v_wzy_i,
                rhs: f3,
            },
            f32_ty,
        );
        let compound_dyn = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::AddAssign,
                lhs: v_wzy_i,
                rhs: f4,
            },
            f32_ty,
        );
        let post_inc_dyn = add_expr(
            &mut stage,
            HirExprKind::Unary {
                op: UnaryOp::PostInc,
                operand: v_wzy_i,
            },
            f32_ty,
        );

        let v_wzy_yx = add_expr(
            &mut stage,
            HirExprKind::Swizzle {
                base: v_wzy,
                indices: [1, 0, 0, 0],
                len: 2,
            },
            vec2_ty,
        );
        let v_wzy_yx_i = add_expr(
            &mut stage,
            HirExprKind::Index {
                base: v_wzy_yx,
                index: i_ref,
            },
            f32_ty,
        );
        let assign_chained_dyn = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: v_wzy_yx_i,
                rhs: f5,
            },
            f32_ty,
        );

        let v_wzy_i_x = add_expr(
            &mut stage,
            HirExprKind::Swizzle {
                base: v_wzy_i,
                indices: [0, 0, 0, 0],
                len: 1,
            },
            f32_ty,
        );
        let assign_scalar_swiz = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: v_wzy_i_x,
                rhs: f6,
            },
            f32_ty,
        );

        let v_wzy_x = add_expr(
            &mut stage,
            HirExprKind::Swizzle {
                base: v_wzy,
                indices: [0, 0, 0, 0],
                len: 1,
            },
            f32_ty,
        );
        let assign_single_swiz_chain = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: v_wzy_x,
                rhs: f7,
            },
            f32_ty,
        );

        let m_col_i = add_expr(
            &mut stage,
            HirExprKind::Index {
                base: m_ref,
                index: i_ref,
            },
            vec4_ty,
        );
        let m_col_i_wzy = add_expr(
            &mut stage,
            HirExprKind::Swizzle {
                base: m_col_i,
                indices: [3, 2, 1, 0],
                len: 3,
            },
            vec3_ty,
        );
        let m_col_i_wzy_i = add_expr(
            &mut stage,
            HirExprKind::Index {
                base: m_col_i_wzy,
                index: i_ref,
            },
            f32_ty,
        );
        let assign_mat_swiz_idx = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: m_col_i_wzy_i,
                rhs: f8,
            },
            f32_ty,
        );

        // 40-deep chained swizzle (>32) must peel cleanly without dropping the store.
        let mut deep_swiz = v_ref;
        for step in 0..40 {
            let indices = if step % 2 == 0 {
                [3, 2, 1, 0]
            } else {
                [0, 1, 2, 3]
            };
            deep_swiz = add_expr(
                &mut stage,
                HirExprKind::Swizzle {
                    base: deep_swiz,
                    indices,
                    len: 4,
                },
                vec4_ty,
            );
        }
        let m_col_0 = add_expr(
            &mut stage,
            HirExprKind::Index {
                base: m_ref,
                index: c0,
            },
            vec4_ty,
        );
        let assign_deep_swiz = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: deep_swiz,
                rhs: m_col_0,
            },
            vec4_ty,
        );

        let mut mod_ctx = ModuleContext::new();
        let naga_vec4 = mod_ctx.emit_type(vec4_ty, &stage.types);
        let naga_mat4 = mod_ctx.emit_type(mat4_ty, &stage.types);
        let naga_i32 = mod_ctx.emit_type(i32_ty, &stage.types);
        let limits = Limits::default();
        let mut emitter = FuncEmitter::new(&mut mod_ctx, &stage, Some("main".to_owned()), &limits);
        let v_lv = emitter.alloc_temp_local(naga_vec4, None, Span::SYNTHETIC);
        let m_lv = emitter.alloc_temp_local(naga_mat4, None, Span::SYNTHETIC);
        let i_lv = emitter.alloc_temp_local(naga_i32, None, Span::SYNTHETIC);
        emitter.locals.insert(v_sym, v_lv);
        emitter.locals.insert(m_sym, m_lv);
        emitter.locals.insert(i_sym, i_lv);

        let mut body = naga::Block::new();
        let zero_v4 = emitter.append_expr(naga::Expression::ZeroValue(naga_vec4), Span::SYNTHETIC);
        let zero_m4 = emitter.append_expr(naga::Expression::ZeroValue(naga_mat4), Span::SYNTHETIC);
        let one_i = emitter.append_expr(
            naga::Expression::Literal(naga::Literal::I32(1)),
            Span::SYNTHETIC,
        );
        emitter.emit_assign_value(v_ref, zero_v4, Span::SYNTHETIC, &mut body);
        emitter.emit_assign_value(m_ref, zero_m4, Span::SYNTHETIC, &mut body);
        emitter.emit_assign_value(i_ref, one_i, Span::SYNTHETIC, &mut body);

        // Verify direct lvalue pointer resolution maps `v.wzy[0]` -> 3, `v.wzy[1]` -> 2, `v.wzy.x` -> 3.
        let p_wzy_0 = emitter
            .emit_lvalue_ptr(v_wzy_0, &mut body)
            .expect("v.wzy[0] must resolve to a pointer");
        assert!(matches!(
            emitter.func.expressions[p_wzy_0],
            naga::Expression::AccessIndex { index: 3, .. }
        ));
        let p_wzy_1 = emitter
            .emit_lvalue_ptr(v_wzy_1, &mut body)
            .expect("v.wzy[1] must resolve to a pointer");
        assert!(matches!(
            emitter.func.expressions[p_wzy_1],
            naga::Expression::AccessIndex { index: 2, .. }
        ));
        let p_wzy_x = emitter
            .emit_lvalue_ptr(v_wzy_x, &mut body)
            .expect("v.wzy.x must resolve to a pointer");
        assert!(matches!(
            emitter.func.expressions[p_wzy_x],
            naga::Expression::AccessIndex { index: 3, .. }
        ));

        for expr in [
            assign_const,
            compound_const,
            pre_inc_const,
            assign_dyn,
            compound_dyn,
            post_inc_dyn,
            assign_chained_dyn,
            assign_scalar_swiz,
            assign_single_swiz_chain,
            assign_mat_swiz_idx,
            assign_deep_swiz,
        ] {
            let _ = emitter.emit_rvalue(expr, &mut body);
        }
        let ret_val = emitter.emit_rvalue(v_ref, &mut body);
        emitter.flush_emit(&mut body);

        assert!(
            emitter.diagnostics.is_empty(),
            "valid indexed/chained swizzle lvalues must not report diagnostics: {:?}",
            emitter.diagnostics
        );
        assert_emit_ranges_only_cover_emittable(&emitter.func, &body);
        let func = emitter.func;
        let module = finish_fragment_entry(mod_ctx, func, body, naga_vec4, ret_val);
        validate_all_backends(&module, BackendCheckOpts::default());
    }

    #[test]
    fn sequence_wrapped_handles_emit_and_opaque_ternaries_report_errors() {
        let mut stage = empty_stage(StageKind::Compute);
        stage.source_map = make_source_map("seq_handle.csh", &[(0, 32, 42, 9)]);
        let handle_span = Span::new(0, 8);

        let bool_ty = stage.types.intern(Type::Scalar(ScalarTy::Bool));
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let i32_ty = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let vec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let ivec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let tex_ty = stage.types.intern(Type::Texture {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            depth: false,
            kind: SampledKind::Float,
        });
        let smp_ty = stage
            .types
            .intern(Type::SamplerObject { comparison: false });

        let cond_sym = add_symbol(&mut stage, "c", bool_ty, SymbolKind::Local);
        let counter_sym = add_symbol(&mut stage, "counter", i32_ty, SymbolKind::Local);
        let tex_a = add_symbol(&mut stage, "tex_a", tex_ty, SymbolKind::TextureHandle);
        let tex_b = add_symbol(&mut stage, "tex_b", tex_ty, SymbolKind::TextureHandle);
        let smp_a = add_symbol(&mut stage, "smp_a", smp_ty, SymbolKind::SamplerHandle);
        let smp_b = add_symbol(&mut stage, "smp_b", smp_ty, SymbolKind::SamplerHandle);

        let cond_ref = add_expr(&mut stage, HirExprKind::Symbol(cond_sym), bool_ty);
        let counter_ref = add_expr(&mut stage, HirExprKind::Symbol(counter_sym), i32_ty);
        let inc_counter = add_expr(
            &mut stage,
            HirExprKind::Unary {
                op: UnaryOp::PreInc,
                operand: counter_ref,
            },
            i32_ty,
        );
        let tex_a_ref = add_expr(&mut stage, HirExprKind::Symbol(tex_a), tex_ty);
        let tex_b_ref = add_expr(&mut stage, HirExprKind::Symbol(tex_b), tex_ty);
        let smp_a_ref = add_expr(&mut stage, HirExprKind::Symbol(smp_a), smp_ty);
        let smp_b_ref = add_expr(&mut stage, HirExprKind::Symbol(smp_b), smp_ty);
        let seq_tex = add_expr(
            &mut stage,
            HirExprKind::Sequence(vec![inc_counter, tex_a_ref]),
            tex_ty,
        );
        let seq_smp = add_expr(
            &mut stage,
            HirExprKind::Sequence(vec![inc_counter, smp_a_ref]),
            smp_ty,
        );

        let i0 = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(0)), i32_ty);
        let f0 = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(0.0)), f32_ty);
        let uv = add_expr(
            &mut stage,
            HirExprKind::Compose {
                ty: vec2_ty,
                components: vec![f0],
            },
            vec2_ty,
        );
        let icoord = add_expr(
            &mut stage,
            HirExprKind::Compose {
                ty: ivec2_ty,
                components: vec![i0, i0],
            },
            ivec2_ty,
        );
        let sampled = add_expr(
            &mut stage,
            HirExprKind::SampleImage {
                texture: seq_tex,
                sampler: seq_smp,
                coord: uv,
                array_index: None,
                offset: None,
                lod: SampleLod::Exact(f0),
                depth_ref: None,
                gather_component: None,
                clamp_to_edge: false,
            },
            vec4_ty,
        );
        let loaded = add_expr(
            &mut stage,
            HirExprKind::LoadImage {
                image: seq_tex,
                coord: icoord,
                array_index: None,
                sample: None,
                level: Some(i0),
                coord_capture: None,
            },
            vec4_ty,
        );
        let queried = add_expr(
            &mut stage,
            HirExprKind::ImageQuery {
                image: seq_tex,
                query: ImageQueryKind::Size { level: Some(i0) },
            },
            ivec2_ty,
        );

        let mut mod_ctx = ModuleContext::new();
        let naga_i32 = mod_ctx.emit_type(i32_ty, &stage.types);
        let naga_tex = mod_ctx.emit_type(tex_ty, &stage.types);
        let naga_smp = mod_ctx.emit_type(smp_ty, &stage.types);
        for (sym, name, ty, binding) in [
            (tex_a, "tex_a", naga_tex, 0),
            (tex_b, "tex_b", naga_tex, 1),
            (smp_a, "smp_a", naga_smp, 2),
            (smp_b, "smp_b", naga_smp, 3),
        ] {
            let gv = mod_ctx.module.global_variables.append(
                naga::GlobalVariable {
                    name: Some(name.to_owned()),
                    space: naga::AddressSpace::Handle,
                    binding: Some(naga::ResourceBinding { group: 0, binding }),
                    ty,
                    init: None,
                    memory_decorations: naga::MemoryDecorations::empty(),
                },
                naga::Span::UNDEFINED,
            );
            mod_ctx.global_map.insert(sym, gv);
        }

        let limits = Limits::default();
        let mut emitter = FuncEmitter::new(&mut mod_ctx, &stage, Some("main".to_owned()), &limits);
        let counter_lv = emitter.alloc_temp_local(naga_i32, None, Span::SYNTHETIC);
        emitter.locals.insert(counter_sym, counter_lv);
        let mut body = naga::Block::new();
        let zero_i = emitter.append_expr(
            naga::Expression::Literal(naga::Literal::I32(0)),
            Span::SYNTHETIC,
        );
        emitter.emit_assign_value(counter_ref, zero_i, Span::SYNTHETIC, &mut body);
        let _ = emitter.emit_rvalue(sampled, &mut body);
        let _ = emitter.emit_rvalue(loaded, &mut body);
        let _ = emitter.emit_rvalue(queried, &mut body);
        emitter.flush_emit(&mut body);

        assert!(
            emitter.diagnostics.is_empty(),
            "sequence-wrapped image handles must emit without diagnostics: {:?}",
            emitter.diagnostics
        );
        assert_eq!(
            body.iter()
                .filter(|s| matches!(s, naga::Statement::Store { .. }))
                .count(),
            5,
            "counter initialization and four sequence prefixes must each emit one store"
        );
        assert_emit_ranges_only_cover_emittable(&emitter.func, &body);
        let mut func = emitter.func;
        func.body = body;
        push_compute_entry(&mut mod_ctx.module, func);
        validate_all_backends(&mod_ctx.module, BackendCheckOpts::default());

        let ternary = |stage: &mut TypedStage, then_expr, else_expr, ty| {
            add_expr_at(
                stage,
                HirExprKind::Ternary {
                    cond: cond_ref,
                    then_expr,
                    else_expr,
                },
                ty,
                handle_span,
            )
        };
        let tex_tern = ternary(&mut stage, tex_a_ref, tex_b_ref, tex_ty);
        let smp_tern = ternary(&mut stage, smp_a_ref, smp_b_ref, smp_ty);
        let seq_tern = add_expr(
            &mut stage,
            HirExprKind::Sequence(vec![inc_counter, tex_tern]),
            tex_ty,
        );
        let bad_samples =
            [(seq_tern, smp_a_ref), (tex_a_ref, smp_tern)].map(|(texture, sampler)| {
                add_expr(
                    &mut stage,
                    HirExprKind::SampleImage {
                        texture,
                        sampler,
                        coord: uv,
                        array_index: None,
                        offset: None,
                        lod: SampleLod::Exact(f0),
                        depth_ref: None,
                        gather_component: None,
                        clamp_to_edge: false,
                    },
                    vec4_ty,
                )
            });
        let bad_load = add_expr(
            &mut stage,
            HirExprKind::LoadImage {
                image: tex_tern,
                coord: icoord,
                array_index: None,
                sample: None,
                level: Some(i0),
                coord_capture: None,
            },
            vec4_ty,
        );
        let bad_query = add_expr(
            &mut stage,
            HirExprKind::ImageQuery {
                image: tex_tern,
                query: ImageQueryKind::Size { level: Some(i0) },
            },
            ivec2_ty,
        );

        let limits = Limits::default();
        let mut emitter =
            FuncEmitter::new(&mut mod_ctx, &stage, Some("unlowered".to_owned()), &limits);
        let counter_lv = emitter.alloc_temp_local(naga_i32, None, Span::SYNTHETIC);
        emitter.locals.insert(counter_sym, counter_lv);
        let mut body = naga::Block::new();
        for (expr, handle_kind) in [
            (bad_samples[0], "texture"),
            (bad_samples[1], "sampler"),
            (bad_load, "texture"),
            (bad_query, "texture"),
        ] {
            let before = emitter.diagnostics.len();
            let _ = emitter.emit_rvalue(expr, &mut body);
            assert_eq!(emitter.diagnostics.len(), before + 1);
            let diag = &emitter.diagnostics[before];
            assert_eq!(diag.severity, Severity::Error);
            assert_eq!(diag.code, DiagCode::InternalError);
            assert_eq!(diag.file, "seq_handle.csh");
            assert_eq!(diag.line, 42);
            assert_eq!(diag.column, 9);
            assert!(
                diag.message
                    .contains(&format!("conditional {handle_kind} handle"))
            );
        }
        assert!(
            !body
                .iter()
                .any(|stmt| matches!(stmt, naga::Statement::If { .. }))
        );
    }

    #[test]
    fn pure_builtin_table_covers_every_is_pure_variant() {
        let mut stage = empty_stage(StageKind::Fragment);
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let u32_ty = stage.types.intern(Type::Scalar(ScalarTy::U32));
        let vec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let vec3_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Three,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let bvec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::Bool,
            size: VecSize::Two,
        });
        let mat2_ty = stage.types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Two,
            rows: VecSize::Two,
        });
        let f_lit = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(0.5)), f32_ty);
        let u_lit = add_expr(&mut stage, HirExprKind::Const(ConstValue::U32(3)), u32_ty);
        let v2_lit = add_expr(&mut stage, HirExprKind::ZeroValue, vec2_ty);
        let v3_lit = add_expr(&mut stage, HirExprKind::ZeroValue, vec3_ty);
        let v4_lit = add_expr(&mut stage, HirExprKind::ZeroValue, vec4_ty);
        let bv2_lit = add_expr(&mut stage, HirExprKind::ZeroValue, bvec2_ty);
        let m2_lit = add_expr(&mut stage, HirExprKind::ZeroValue, mat2_ty);

        let out_sym = add_symbol(&mut stage, "modf_whole", f32_ty, SymbolKind::Local);
        let out_ref = add_expr(&mut stage, HirExprKind::Symbol(out_sym), f32_ty);

        let all_pure_handled: Vec<(BuiltinFn, Vec<HirExprId>, TypeId)> = vec![
            (BuiltinFn::Radians, vec![f_lit], f32_ty),
            (BuiltinFn::Degrees, vec![f_lit], f32_ty),
            (BuiltinFn::Sin, vec![f_lit], f32_ty),
            (BuiltinFn::Cos, vec![f_lit], f32_ty),
            (BuiltinFn::Tan, vec![f_lit], f32_ty),
            (BuiltinFn::Asin, vec![f_lit], f32_ty),
            (BuiltinFn::Acos, vec![f_lit], f32_ty),
            (BuiltinFn::Atan, vec![f_lit], f32_ty),
            (BuiltinFn::Sinh, vec![f_lit], f32_ty),
            (BuiltinFn::Cosh, vec![f_lit], f32_ty),
            (BuiltinFn::Tanh, vec![f_lit], f32_ty),
            (BuiltinFn::Asinh, vec![f_lit], f32_ty),
            (BuiltinFn::Acosh, vec![f_lit], f32_ty),
            (BuiltinFn::Atanh, vec![f_lit], f32_ty),
            (BuiltinFn::Pow, vec![f_lit, f_lit], f32_ty),
            (BuiltinFn::Exp, vec![f_lit], f32_ty),
            (BuiltinFn::Log, vec![f_lit], f32_ty),
            (BuiltinFn::Exp2, vec![f_lit], f32_ty),
            (BuiltinFn::Log2, vec![f_lit], f32_ty),
            (BuiltinFn::Sqrt, vec![f_lit], f32_ty),
            (BuiltinFn::InverseSqrt, vec![f_lit], f32_ty),
            (BuiltinFn::Abs, vec![f_lit], f32_ty),
            (BuiltinFn::Sign, vec![f_lit], f32_ty),
            (BuiltinFn::Floor, vec![f_lit], f32_ty),
            (BuiltinFn::Trunc, vec![f_lit], f32_ty),
            (BuiltinFn::Round, vec![f_lit], f32_ty),
            (BuiltinFn::RoundEven, vec![f_lit], f32_ty),
            (BuiltinFn::Ceil, vec![f_lit], f32_ty),
            (BuiltinFn::Fract, vec![f_lit], f32_ty),
            (BuiltinFn::Mod, vec![f_lit, f_lit], f32_ty),
            (BuiltinFn::Min, vec![f_lit, f_lit], f32_ty),
            (BuiltinFn::Max, vec![f_lit, f_lit], f32_ty),
            (BuiltinFn::Clamp, vec![f_lit, f_lit, f_lit], f32_ty),
            (BuiltinFn::Mix, vec![f_lit, f_lit, f_lit], f32_ty),
            (BuiltinFn::Step, vec![f_lit, f_lit], f32_ty),
            (BuiltinFn::SmoothStep, vec![f_lit, f_lit, f_lit], f32_ty),
            (BuiltinFn::IsNan, vec![f_lit], bvec2_ty),
            (BuiltinFn::IsInf, vec![f_lit], bvec2_ty),
            (BuiltinFn::FloatBitsToInt, vec![f_lit], u32_ty),
            (BuiltinFn::FloatBitsToUint, vec![f_lit], u32_ty),
            (BuiltinFn::IntBitsToFloat, vec![u_lit], f32_ty),
            (BuiltinFn::UintBitsToFloat, vec![u_lit], f32_ty),
            (BuiltinFn::Fma, vec![f_lit, f_lit, f_lit], f32_ty),
            (BuiltinFn::Ldexp, vec![f_lit, u_lit], f32_ty),
            (BuiltinFn::PackUnorm2x16, vec![v2_lit], u32_ty),
            (BuiltinFn::PackSnorm2x16, vec![v2_lit], u32_ty),
            (BuiltinFn::PackUnorm4x8, vec![v4_lit], u32_ty),
            (BuiltinFn::PackSnorm4x8, vec![v4_lit], u32_ty),
            (BuiltinFn::PackHalf2x16, vec![v2_lit], u32_ty),
            (BuiltinFn::UnpackUnorm2x16, vec![u_lit], vec2_ty),
            (BuiltinFn::UnpackSnorm2x16, vec![u_lit], vec2_ty),
            (BuiltinFn::UnpackUnorm4x8, vec![u_lit], vec4_ty),
            (BuiltinFn::UnpackSnorm4x8, vec![u_lit], vec4_ty),
            (BuiltinFn::UnpackHalf2x16, vec![u_lit], vec2_ty),
            (BuiltinFn::PackDouble2x32, vec![v2_lit], f32_ty),
            (BuiltinFn::UnpackDouble2x32, vec![f_lit], vec2_ty),
            (BuiltinFn::Length, vec![v3_lit], f32_ty),
            (BuiltinFn::Distance, vec![v3_lit, v3_lit], f32_ty),
            (BuiltinFn::Dot, vec![v3_lit, v3_lit], f32_ty),
            (BuiltinFn::Cross, vec![v3_lit, v3_lit], vec3_ty),
            (BuiltinFn::Normalize, vec![v3_lit], vec3_ty),
            (BuiltinFn::Ftransform, vec![], vec4_ty),
            (
                BuiltinFn::FaceForward,
                vec![v3_lit, v3_lit, v3_lit],
                vec3_ty,
            ),
            (BuiltinFn::Reflect, vec![v3_lit, v3_lit], vec3_ty),
            (BuiltinFn::Refract, vec![v3_lit, v3_lit, f_lit], vec3_ty),
            (BuiltinFn::MatrixCompMult, vec![m2_lit, m2_lit], mat2_ty),
            (BuiltinFn::OuterProduct, vec![v2_lit, v2_lit], mat2_ty),
            (BuiltinFn::Transpose, vec![m2_lit], mat2_ty),
            (BuiltinFn::Determinant, vec![m2_lit], f32_ty),
            (BuiltinFn::Inverse, vec![m2_lit], mat2_ty),
            (BuiltinFn::LessThan, vec![v2_lit, v2_lit], bvec2_ty),
            (BuiltinFn::LessThanEqual, vec![v2_lit, v2_lit], bvec2_ty),
            (BuiltinFn::GreaterThan, vec![v2_lit, v2_lit], bvec2_ty),
            (BuiltinFn::GreaterThanEqual, vec![v2_lit, v2_lit], bvec2_ty),
            (BuiltinFn::Equal, vec![v2_lit, v2_lit], bvec2_ty),
            (BuiltinFn::NotEqual, vec![v2_lit, v2_lit], bvec2_ty),
            (BuiltinFn::Any, vec![bv2_lit], f32_ty),
            (BuiltinFn::All, vec![bv2_lit], f32_ty),
            (BuiltinFn::Not, vec![bv2_lit], bvec2_ty),
            (
                BuiltinFn::BitfieldExtract,
                vec![u_lit, u_lit, u_lit],
                u32_ty,
            ),
            (
                BuiltinFn::BitfieldInsert,
                vec![u_lit, u_lit, u_lit, u_lit],
                u32_ty,
            ),
            (BuiltinFn::BitfieldReverse, vec![u_lit], u32_ty),
            (BuiltinFn::BitCount, vec![u_lit], u32_ty),
            (BuiltinFn::FindLSB, vec![u_lit], u32_ty),
            (BuiltinFn::FindMSB, vec![u_lit], u32_ty),
            (BuiltinFn::DFdx, vec![f_lit], f32_ty),
            (BuiltinFn::DFdy, vec![f_lit], f32_ty),
            (BuiltinFn::DFdxFine, vec![f_lit], f32_ty),
            (BuiltinFn::DFdyFine, vec![f_lit], f32_ty),
            (BuiltinFn::DFdxCoarse, vec![f_lit], f32_ty),
            (BuiltinFn::DFdyCoarse, vec![f_lit], f32_ty),
            (BuiltinFn::Fwidth, vec![f_lit], f32_ty),
            (BuiltinFn::FwidthFine, vec![f_lit], f32_ty),
            (BuiltinFn::FwidthCoarse, vec![f_lit], f32_ty),
            (BuiltinFn::InterpolateAtCentroid, vec![f_lit], f32_ty),
            (BuiltinFn::InterpolateAtSample, vec![f_lit, u_lit], f32_ty),
            (BuiltinFn::InterpolateAtOffset, vec![f_lit, v2_lit], f32_ty),
            (BuiltinFn::Noise1, vec![f_lit], f32_ty),
            (BuiltinFn::Noise2, vec![f_lit], vec2_ty),
            (BuiltinFn::Noise3, vec![f_lit], vec3_ty),
            (BuiltinFn::Noise4, vec![f_lit], vec4_ty),
            (BuiltinFn::Texture, vec![v2_lit], vec4_ty),
            (BuiltinFn::Modf, vec![f_lit, out_ref], f32_ty),
        ];

        let mut mod_ctx = ModuleContext::new();
        let naga_f32 = mod_ctx.emit_type(f32_ty, &stage.types);
        let limits = Limits::default();
        let mut emitter =
            FuncEmitter::new(&mut mod_ctx, &stage, Some("pure_cover".to_owned()), &limits);
        let out_lv = emitter.alloc_temp_local(naga_f32, None, Span::SYNTHETIC);
        emitter.locals.insert(out_sym, out_lv);
        let mut block = naga::Block::new();

        for (bf, args, ret_ty) in &all_pure_handled {
            assert!(
                bf.is_pure() || *bf == BuiltinFn::Modf,
                "{bf:?} must be pure or Modf"
            );
            let res =
                emitter.try_emit_pure_builtin(*bf, args, *ret_ty, Span::SYNTHETIC, &mut block);
            assert!(
                res.is_some(),
                "pure builtin {bf:?} must be handled by try_emit_pure_builtin"
            );
        }

        // Subgroup ops and image-handle builtins delegate to emit::stmt even though is_pure() is true.
        for bf in [
            BuiltinFn::SubgroupElect,
            BuiltinFn::SubgroupAdd,
            BuiltinFn::ImageLoad,
            BuiltinFn::ImageSize,
            BuiltinFn::ImageSamples,
        ] {
            assert!(bf.is_pure());
            assert!(matches!(
                bf.class(),
                BuiltinClass::SubgroupOp | BuiltinClass::Pure
            ));
            let res = emitter.try_emit_pure_builtin(bf, &[], f32_ty, Span::SYNTHETIC, &mut block);
            assert!(res.is_none(), "{bf:?} should delegate to emit::stmt");
        }
    }

    #[test]
    fn pure_builtin_divergence_resolutions() {
        let mut stage = empty_stage(StageKind::Fragment);
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let i32_ty = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let u32_ty = stage.types.intern(Type::Scalar(ScalarTy::U32));
        let bool_ty = stage.types.intern(Type::Scalar(ScalarTy::Bool));
        let vec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let mat2_ty = stage.types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Two,
            rows: VecSize::Two,
        });

        let whole_sym = add_symbol(&mut stage, "whole", f32_ty, SymbolKind::Local);
        let counter_sym = add_symbol(&mut stage, "counter", i32_ty, SymbolKind::Local);

        let f_a = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(1.5)), f32_ty);
        let f_b = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(0.5)), f32_ty);
        let f_c = add_expr(
            &mut stage,
            HirExprKind::Const(ConstValue::F32(0.75)),
            f32_ty,
        );
        let i_off = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(2)), i32_ty);
        let i_cnt = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(4)), i32_ty);
        let u_val = add_expr(
            &mut stage,
            HirExprKind::Const(ConstValue::U32(0xFF)),
            u32_ty,
        );
        let b_true = add_expr(
            &mut stage,
            HirExprKind::Const(ConstValue::Bool(true)),
            bool_ty,
        );
        let v2_lit = add_expr(&mut stage, HirExprKind::ZeroValue, vec2_ty);
        let v4_lit = add_expr(&mut stage, HirExprKind::ZeroValue, vec4_ty);
        let whole_ref = add_expr(&mut stage, HirExprKind::Symbol(whole_sym), f32_ty);
        let counter_ref = add_expr(&mut stage, HirExprKind::Symbol(counter_sym), i32_ty);
        let pure_arg = add_expr(
            &mut stage,
            HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: f_a,
                rhs: f_b,
            },
            f32_ty,
        );
        let impure_arg = add_expr(
            &mut stage,
            HirExprKind::Unary {
                op: UnaryOp::PreInc,
                operand: counter_ref,
            },
            i32_ty,
        );

        let mut mod_ctx = ModuleContext::new();
        let naga_f32 = mod_ctx.emit_type(f32_ty, &stage.types);
        let naga_i32 = mod_ctx.emit_type(i32_ty, &stage.types);
        let limits = Limits::default();
        let mut emitter =
            FuncEmitter::new(&mut mod_ctx, &stage, Some("diverge".to_owned()), &limits);
        let whole_lv = emitter.alloc_temp_local(naga_f32, None, Span::SYNTHETIC);
        let counter_lv = emitter.alloc_temp_local(naga_i32, None, Span::SYNTHETIC);
        emitter.locals.insert(whole_sym, whole_lv);
        emitter.locals.insert(counter_sym, counter_lv);
        let mut block = naga::Block::new();

        // 1. Scalar normalize -> MathFunction::Sign (Naga rejects Normalize on scalars).
        let norm_h = emitter
            .try_emit_pure_builtin(
                BuiltinFn::Normalize,
                &[f_a],
                f32_ty,
                Span::SYNTHETIC,
                &mut block,
            )
            .expect("normalize handled");
        assert!(matches!(
            emitter.func.expressions[norm_h],
            naga::Expression::Math {
                fun: naga::MathFunction::Sign,
                ..
            }
        ));

        // 2. Scalar refract clamps k with Max(k, 0.0) before Sqrt to avoid NaN on TIR.
        let expr_before_refract = emitter.func.expressions.len();
        let refract_h = emitter
            .try_emit_pure_builtin(
                BuiltinFn::Refract,
                &[f_a, f_b, f_c],
                f32_ty,
                Span::SYNTHETIC,
                &mut block,
            )
            .expect("refract handled");
        assert!(matches!(
            emitter.func.expressions[refract_h],
            naga::Expression::Select { .. }
        ));
        let has_max_clamp = emitter
            .func
            .expressions
            .iter()
            .skip(expr_before_refract)
            .any(|(_, e)| {
                matches!(
                    e,
                    naga::Expression::Math {
                        fun: naga::MathFunction::Max,
                        ..
                    }
                )
            });
        assert!(
            has_max_clamp,
            "scalar refract must clamp k with Max(k, 0.0)"
        );

        // 3. maybe_splat_to splats scalar arguments in min/max/clamp/step/smoothstep/mod.
        for (bf, args) in [
            (BuiltinFn::Min, vec![v2_lit, f_a]),
            (BuiltinFn::Max, vec![v2_lit, f_a]),
            (BuiltinFn::Clamp, vec![v2_lit, f_b, f_a]),
            (BuiltinFn::Step, vec![f_b, v2_lit]),
            (BuiltinFn::SmoothStep, vec![f_b, f_a, v2_lit]),
            (BuiltinFn::Mod, vec![v2_lit, f_a]),
        ] {
            let start = emitter.func.expressions.len();
            let h = emitter
                .try_emit_pure_builtin(bf, &args, vec2_ty, Span::SYNTHETIC, &mut block)
                .expect("splat builtin handled");
            let saw_splat = emitter.func.expressions.iter().skip(start).any(|(_, e)| {
                matches!(
                    e,
                    naga::Expression::Splat {
                        size: naga::VectorSize::Bi,
                        ..
                    }
                )
            });
            assert!(
                saw_splat,
                "{bf:?} must splat scalar operand to vec2 (handle {h:?})"
            );
        }

        // 4. Modf registers ModfResult, emits MathFunction::Modf, stores whole, returns fract.
        let stmts_before_modf = block.len();
        let modf_h = emitter
            .try_emit_pure_builtin(
                BuiltinFn::Modf,
                &[f_a, whole_ref],
                f32_ty,
                Span::SYNTHETIC,
                &mut block,
            )
            .expect("modf handled");
        assert!(matches!(
            emitter.func.expressions[modf_h],
            naga::Expression::AccessIndex { index: 0, .. }
        ));
        assert!(
            block
                .iter()
                .skip(stmts_before_modf)
                .any(|s| matches!(s, naga::Statement::Store { .. })),
            "modf must store whole part to out parameter"
        );

        // 5. Noise1 skips pure args while still evaluating side-effecting args.
        let expr_before_noise_pure = emitter.func.expressions.len();
        let noise_h = emitter
            .try_emit_pure_builtin(
                BuiltinFn::Noise1,
                &[pure_arg],
                f32_ty,
                Span::SYNTHETIC,
                &mut block,
            )
            .expect("noise1 handled");
        assert!(matches!(
            emitter.func.expressions[noise_h],
            naga::Expression::ZeroValue(_)
        ));
        assert!(
            !emitter
                .func
                .expressions
                .iter()
                .skip(expr_before_noise_pure)
                .any(|(_, e)| matches!(e, naga::Expression::Binary { .. })),
            "noise1 must not emit dead pure argument expressions"
        );
        let stmts_before_noise_impure = block.len();
        let _ = emitter.try_emit_pure_builtin(
            BuiltinFn::Noise1,
            &[impure_arg],
            f32_ty,
            Span::SYNTHETIC,
            &mut block,
        );
        assert!(
            block
                .iter()
                .skip(stmts_before_noise_impure)
                .any(|s| matches!(s, naga::Statement::Store { .. })),
            "noise1 must still evaluate side-effecting arguments"
        );

        // 6. BitfieldExtract casts signed i32 offset/count to u32.
        let bf_start = emitter.func.expressions.len();
        let bfe_h = emitter
            .try_emit_pure_builtin(
                BuiltinFn::BitfieldExtract,
                &[u_val, i_off, i_cnt],
                u32_ty,
                Span::SYNTHETIC,
                &mut block,
            )
            .expect("bitfieldExtract handled");
        assert!(matches!(
            emitter.func.expressions[bfe_h],
            naga::Expression::Math {
                fun: naga::MathFunction::ExtractBits,
                ..
            }
        ));
        let u32_casts = emitter
            .func
            .expressions
            .iter()
            .skip(bf_start)
            .filter(|(_, e)| {
                matches!(
                    e,
                    naga::Expression::As {
                        kind: naga::ScalarKind::Uint,
                        convert: Some(4),
                        ..
                    }
                )
            })
            .count();
        assert_eq!(
            u32_casts, 2,
            "bitfieldExtract must cast i32 offset and count to u32"
        );

        // 7. emit_compose handles bool-to-int (Select), vec2(vec4) (Swizzle), and mat2(scalar).
        let int_from_bool = emitter.emit_compose(i32_ty, &[b_true], Span::SYNTHETIC, &mut block);
        assert!(matches!(
            emitter.func.expressions[int_from_bool],
            naga::Expression::Select { .. }
        ));
        let vec2_from_vec4 = emitter.emit_compose(vec2_ty, &[v4_lit], Span::SYNTHETIC, &mut block);
        assert!(matches!(
            emitter.func.expressions[vec2_from_vec4],
            naga::Expression::Swizzle {
                size: naga::VectorSize::Bi,
                ..
            }
        ));
        let mat2_diag = emitter.emit_compose(mat2_ty, &[f_a], Span::SYNTHETIC, &mut block);
        assert!(matches!(
            emitter.func.expressions[mat2_diag],
            naga::Expression::Compose { .. }
        ));

        assert!(
            emitter.diagnostics.is_empty(),
            "valid divergence checks must emit no diagnostics: {:?}",
            emitter.diagnostics
        );

        // 8. Unsupported builtins emit UnsupportedFeature with location; unlowered/bad-arity emit InternalError.
        let mut loc_stage = empty_stage(StageKind::Fragment);
        loc_stage.source_map = make_source_map("unsup.fsh", &[(0, 32, 17, 5)]);
        let loc_span = Span::new(0, 8);
        let loc_f32_ty = loc_stage.types.intern(Type::Scalar(ScalarTy::F32));
        let loc_f_a = add_expr(
            &mut loc_stage,
            HirExprKind::Const(ConstValue::F32(1.5)),
            loc_f32_ty,
        );
        let mut loc_mod_ctx = ModuleContext::new();
        let loc_limits = Limits::default();
        let mut loc_emitter = FuncEmitter::new(
            &mut loc_mod_ctx,
            &loc_stage,
            Some("unsup".to_owned()),
            &loc_limits,
        );
        let mut loc_block = naga::Block::new();
        for bf in [
            BuiltinFn::InterpolateAtCentroid,
            BuiltinFn::InterpolateAtSample,
            BuiltinFn::InterpolateAtOffset,
            BuiltinFn::PackDouble2x32,
            BuiltinFn::UnpackDouble2x32,
        ] {
            let before = loc_emitter.diagnostics.len();
            let res = loc_emitter.try_emit_pure_builtin(
                bf,
                &[loc_f_a],
                loc_f32_ty,
                loc_span,
                &mut loc_block,
            );
            assert!(res.is_some());
            assert_eq!(loc_emitter.diagnostics.len(), before + 1);
            let diag = &loc_emitter.diagnostics[before];
            assert_eq!(
                diag.code,
                DiagCode::UnsupportedFeature,
                "{bf:?} must report UnsupportedFeature"
            );
            assert_eq!(diag.file, "unsup.fsh");
            assert_eq!(diag.line, 17);
            assert_eq!(diag.column, 5);
        }

        let before = loc_emitter.diagnostics.len();
        let _ = loc_emitter.try_emit_pure_builtin(
            BuiltinFn::Modf,
            &[loc_f_a, loc_f_a],
            loc_f32_ty,
            loc_span,
            &mut loc_block,
        );
        assert_eq!(loc_emitter.diagnostics.len(), before + 1);
        let diag = &loc_emitter.diagnostics[before];
        assert_eq!(diag.code, DiagCode::InternalError);
        assert_eq!(diag.file, "unsup.fsh");
        assert_eq!(diag.line, 17);
        assert_eq!(diag.column, 5);
        assert!(diag.message.contains("unlowered out argument"));
        assert!(
            !loc_block
                .iter()
                .any(|stmt| matches!(stmt, naga::Statement::Store { .. }))
        );

        for bf in [BuiltinFn::Min3, BuiltinFn::Max3, BuiltinFn::Mid3] {
            let before = loc_emitter.diagnostics.len();
            let res = loc_emitter.try_emit_pure_builtin(
                bf,
                &[loc_f_a; 3],
                loc_f32_ty,
                loc_span,
                &mut loc_block,
            );
            assert!(res.is_some());
            assert_eq!(loc_emitter.diagnostics.len(), before + 1);
            let diag = &loc_emitter.diagnostics[before];
            assert_eq!(diag.code, DiagCode::InternalError);
            assert_eq!(diag.file, "unsup.fsh");
            assert_eq!(diag.line, 17);
            assert_eq!(diag.column, 5);
            assert!(diag.message.contains("must be lowered before Naga emit"));
        }

        for (bf, args, ret) in [
            (BuiltinFn::Inverse, vec![f_a], mat2_ty),
            (BuiltinFn::Ftransform, vec![], vec4_ty),
            (BuiltinFn::Atan, vec![], f32_ty),
            (BuiltinFn::Min, vec![f_a], f32_ty),
            (BuiltinFn::MatrixCompMult, vec![f_a, f_b], f32_ty),
            (BuiltinFn::OuterProduct, vec![f_a, f_b], f32_ty),
        ] {
            let before = emitter.diagnostics.len();
            let res = emitter.try_emit_pure_builtin(bf, &args, ret, Span::SYNTHETIC, &mut block);
            assert!(
                res.is_some(),
                "{bf:?} must return placeholder instead of silent None"
            );
            assert_eq!(emitter.diagnostics.len(), before + 1);
            assert_eq!(
                emitter.diagnostics[before].code,
                DiagCode::InternalError,
                "{bf:?} must report InternalError"
            );
        }
    }

    #[test]
    fn const_eval_folds_binary_constant_offset_and_index() {
        let mut stage = empty_stage(StageKind::Fragment);
        let i32_ty = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let ivec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });

        let c1 = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(1)), i32_ty);
        let c1_plus_1 = add_expr(
            &mut stage,
            HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: c1,
                rhs: c1,
            },
            i32_ty,
        );
        let neg_one = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(-1)), i32_ty);
        let offset_vec = add_expr(
            &mut stage,
            HirExprKind::Compose {
                ty: ivec2_ty,
                components: vec![c1_plus_1, neg_one],
            },
            ivec2_ty,
        );
        let base_vec = add_expr(&mut stage, HirExprKind::ZeroValue, vec4_ty);
        let indexed = add_expr(
            &mut stage,
            HirExprKind::Index {
                base: base_vec,
                index: c1_plus_1,
            },
            f32_ty,
        );

        let cases = [
            ("ample limits", Limits::default(), true),
            (
                "tight evaluation fuel",
                Limits {
                    max_eval_steps: 1,
                    ..Limits::default()
                },
                false,
            ),
            (
                "tight parse depth",
                Limits {
                    max_parse_depth: 0,
                    ..Limits::default()
                },
                false,
            ),
        ];
        for (case, limits, should_fold) in cases {
            let mut mod_ctx = ModuleContext::new();
            let mut emitter =
                FuncEmitter::new(&mut mod_ctx, &stage, Some("const_fold".to_owned()), &limits);
            let mut block = naga::Block::new();
            let idx_h = emitter.emit_rvalue(indexed, &mut block);
            let off_h = emitter.emit_const_offset(offset_vec, Span::SYNTHETIC, &mut block);
            let expressions = &emitter.func.expressions;
            if should_fold {
                assert!(matches!(
                    expressions[idx_h],
                    naga::Expression::AccessIndex { index: 2, .. }
                ));
                assert!(matches!(expressions[off_h], naga::Expression::Constant(_)));
            } else {
                let naga::Expression::Access { index, .. } = expressions[idx_h] else {
                    panic!(
                        "expected dynamic access with {case}, got {:?}",
                        expressions[idx_h]
                    );
                };
                let naga::Expression::Compose { components, .. } = &expressions[off_h] else {
                    panic!(
                        "expected runtime offset with {case}, got {:?}",
                        expressions[off_h]
                    );
                };
                for handle in [index, components[0]] {
                    assert!(matches!(
                        expressions[handle],
                        naga::Expression::Binary {
                            op: naga::BinaryOperator::Add,
                            ..
                        }
                    ));
                }
            }
            assert!(emitter.diagnostics.is_empty(), "{case}");
        }
    }

    #[test]
    fn side_effect_walk_detects_impure_and_depth_limit() {
        let mut stage = empty_stage(StageKind::Fragment);
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let i32_ty = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let x_sym = add_symbol(&mut stage, "x", f32_ty, SymbolKind::Local);
        let x_ref = add_expr(&mut stage, HirExprKind::Symbol(x_sym), f32_ty);
        let f1 = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(1.0)), f32_ty);

        let pure_call = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Sin),
                args: vec![x_ref],
            },
            f32_ty,
        );
        let pure_nested = add_expr(
            &mut stage,
            HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: pure_call,
                rhs: f1,
            },
            f32_ty,
        );
        let modf_call = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Modf),
                args: vec![f1, x_ref],
            },
            f32_ty,
        );
        let atomic_call = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::AtomicAdd),
                args: vec![x_ref, f1],
            },
            i32_ty,
        );
        let assign_expr = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: x_ref,
                rhs: f1,
            },
            f32_ty,
        );

        let bool_ty = stage.types.intern(Type::Scalar(ScalarTy::Bool));
        let cond = add_expr(
            &mut stage,
            HirExprKind::Const(ConstValue::Bool(true)),
            bool_ty,
        );
        let derivative_call = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::DFdx),
                args: vec![f1],
            },
            f32_ty,
        );
        let ternary = add_expr(
            &mut stage,
            HirExprKind::Ternary {
                cond,
                then_expr: derivative_call,
                else_expr: f1,
            },
            f32_ty,
        );

        let mut deep = f1;
        for _ in 0..=MAX_SIDE_EFFECT_DEPTH {
            deep = add_expr(
                &mut stage,
                HirExprKind::Unary {
                    op: UnaryOp::Neg,
                    operand: deep,
                },
                f32_ty,
            );
        }

        let mut mod_ctx = ModuleContext::new();
        let limits = Limits::default();
        let mut emitter =
            FuncEmitter::new(&mut mod_ctx, &stage, Some("effects".to_owned()), &limits);

        assert!(!emitter.expr_has_side_effects(pure_nested));
        assert!(emitter.expr_has_side_effects(modf_call));
        assert!(emitter.expr_has_side_effects(atomic_call));
        assert!(emitter.expr_has_side_effects(assign_expr));
        assert!(
            emitter.expr_has_side_effects(deep),
            "exceeding MAX_SIDE_EFFECT_DEPTH must conservatively report side effects"
        );

        let mut block = naga::Block::new();
        let _ = emitter.emit_rvalue(ternary, &mut block);
        assert!(emitter.diagnostics.is_empty());
        let (accept, reject) = block
            .iter()
            .find_map(|stmt| {
                if let naga::Statement::If { accept, reject, .. } = stmt {
                    Some((accept, reject))
                } else {
                    None
                }
            })
            .expect("quad-dependent derivative must stay inside its ternary arm");
        let has_derivative = |arm: &naga::Block| {
            arm.iter().any(|stmt| {
                if let naga::Statement::Emit(range) = stmt {
                    range.clone().any(|h| {
                        matches!(
                            emitter.func.expressions[h],
                            naga::Expression::Derivative { .. }
                        )
                    })
                } else {
                    false
                }
            })
        };
        assert!(has_derivative(accept));
        assert!(!has_derivative(reject));
    }

    #[test]
    fn assign_and_operand_evaluation_order_lhs_before_rhs() {
        let mut stage = empty_stage(StageKind::Compute);
        let u32_ty = stage.types.intern(Type::Scalar(ScalarTy::U32));
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let vec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let u32_arr_ty = stage.types.intern(Type::Array {
            elem: u32_ty,
            size: ArraySize::Constant(4),
            stride: Some(4),
        });
        let vec4_arr_ty = stage.types.intern(Type::Array {
            elem: vec4_ty,
            size: ArraySize::Constant(4),
            stride: Some(16),
        });
        let item_ty = stage.types.intern(Type::Struct(StructDef {
            name: Some("Item".to_owned()),
            fields: vec![make_field("val", u32_ty, Some(0))],
            layout: Some(LayoutRule::Std430),
            size: 4,
            align: 4,
            is_interface_block: false,
        }));
        let item_arr_ty = stage.types.intern(Type::Array {
            elem: item_ty,
            size: ArraySize::Constant(4),
            stride: Some(4),
        });
        let ssbo_ty = stage.types.intern(Type::Struct(StructDef {
            name: Some("Out".to_owned()),
            fields: vec![make_field("out_bits", u32_arr_ty, Some(0))],
            layout: Some(LayoutRule::Std430),
            size: 16,
            align: 4,
            is_interface_block: true,
        }));

        let ssbo_sym = add_symbol(
            &mut stage,
            "Out",
            ssbo_ty,
            SymbolKind::StorageBlock {
                block_name: "Out".to_owned(),
            },
        );
        let out_bits_sym = add_symbol(
            &mut stage,
            "out_bits",
            u32_arr_ty,
            SymbolKind::StorageBlockMember {
                block: ssbo_sym,
                field_index: 0,
            },
        );
        let k_sym = add_symbol(&mut stage, "k", u32_ty, SymbolKind::Local);
        let vecs_sym = add_symbol(&mut stage, "vecs", vec4_arr_ty, SymbolKind::Local);
        let items_sym = add_symbol(&mut stage, "items", item_arr_ty, SymbolKind::Local);
        let out_param_sym = add_symbol(
            &mut stage,
            "out_arr",
            u32_arr_ty,
            SymbolKind::Param {
                dir: crate::ast::ParamDir::Out,
            },
        );

        let k_ref = add_expr(&mut stage, HirExprKind::Symbol(k_sym), u32_ty);
        let k_postinc = add_expr(
            &mut stage,
            HirExprKind::Unary {
                op: UnaryOp::PostInc,
                operand: k_ref,
            },
            u32_ty,
        );
        let k_f32 = add_expr(
            &mut stage,
            HirExprKind::Coerce {
                expr: k_ref,
                kind: Coercion::UintToFloat,
            },
            f32_ty,
        );
        let k_vec2 = add_expr(
            &mut stage,
            HirExprKind::Compose {
                ty: vec2_ty,
                components: vec![k_f32],
            },
            vec2_ty,
        );
        let out_bits_ref = add_expr(&mut stage, HirExprKind::Symbol(out_bits_sym), u32_arr_ty);
        let vecs_ref = add_expr(&mut stage, HirExprKind::Symbol(vecs_sym), vec4_arr_ty);
        let items_ref = add_expr(&mut stage, HirExprKind::Symbol(items_sym), item_arr_ty);
        let out_param_ref = add_expr(&mut stage, HirExprKind::Symbol(out_param_sym), u32_arr_ty);

        // 1. Plain assign to SSBO buffer member index: out_bits[k++] = k
        let ssbo_lhs = add_expr(
            &mut stage,
            HirExprKind::Index {
                base: out_bits_ref,
                index: k_postinc,
            },
            u32_ty,
        );
        let ssbo_plain = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: ssbo_lhs,
                rhs: k_ref,
            },
            u32_ty,
        );

        // 2. Plain assign to struct field on indexed element: items[k++].val = k
        let item_elem = add_expr(
            &mut stage,
            HirExprKind::Index {
                base: items_ref,
                index: k_postinc,
            },
            item_ty,
        );
        let item_field = add_expr(
            &mut stage,
            HirExprKind::Field {
                base: item_elem,
                field_index: 0,
            },
            u32_ty,
        );
        let field_plain = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: item_field,
                rhs: k_ref,
            },
            u32_ty,
        );

        // 3. Plain assign to multi-component swizzle on indexed element: vecs[k++].xy = vec2(float(k))
        let vec_elem = add_expr(
            &mut stage,
            HirExprKind::Index {
                base: vecs_ref,
                index: k_postinc,
            },
            vec4_ty,
        );
        let vec_swiz_xy = add_expr(
            &mut stage,
            HirExprKind::Swizzle {
                base: vec_elem,
                indices: [0, 1, 0, 0],
                len: 2,
            },
            vec2_ty,
        );
        let swiz_plain = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: vec_swiz_xy,
                rhs: k_vec2,
            },
            vec2_ty,
        );

        // 4. Plain assign to indexed multi-component swizzle: vecs[k++].wzy[k++] = float(k)
        let vec3_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Three,
        });
        let vec_swiz_wzy = add_expr(
            &mut stage,
            HirExprKind::Swizzle {
                base: vec_elem,
                indices: [3, 2, 1, 0],
                len: 3,
            },
            vec3_ty,
        );
        let idx_swiz_lhs = add_expr(
            &mut stage,
            HirExprKind::Index {
                base: vec_swiz_wzy,
                index: k_postinc,
            },
            f32_ty,
        );
        let idx_swiz_plain = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: idx_swiz_lhs,
                rhs: k_f32,
            },
            f32_ty,
        );

        // 5. Plain assign through pointer out-parameter: out_arr[k++] = k
        let param_lhs = add_expr(
            &mut stage,
            HirExprKind::Index {
                base: out_param_ref,
                index: k_postinc,
            },
            u32_ty,
        );
        let param_plain = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: param_lhs,
                rhs: k_ref,
            },
            u32_ty,
        );

        // 6. Compound assign to swizzle with side-effecting RHS: vecs[k++].xy += vec2(float(k))
        let swiz_compound = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::AddAssign,
                lhs: vec_swiz_xy,
                rhs: k_vec2,
            },
            vec2_ty,
        );

        // 7. Compound assign where RHS mutates LHS variable: k += (k = 5u, 1u)
        let c5 = add_expr(&mut stage, HirExprKind::Const(ConstValue::U32(5)), u32_ty);
        let c1 = add_expr(&mut stage, HirExprKind::Const(ConstValue::U32(1)), u32_ty);
        let k_set_5 = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: k_ref,
                rhs: c5,
            },
            u32_ty,
        );
        let rhs_seq = add_expr(&mut stage, HirExprKind::Sequence(vec![k_set_5, c1]), u32_ty);
        let compound_rhs_mut = add_expr(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::AddAssign,
                lhs: k_ref,
                rhs: rhs_seq,
            },
            u32_ty,
        );

        // 8. Binary op & constructor left-to-right: (k++) + k and vec2(float(k++), float(k))
        let bin_ltr = add_expr(
            &mut stage,
            HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: k_postinc,
                rhs: k_ref,
            },
            u32_ty,
        );
        let k_postinc_f32 = add_expr(
            &mut stage,
            HirExprKind::Coerce {
                expr: k_postinc,
                kind: Coercion::UintToFloat,
            },
            f32_ty,
        );
        let ctor_ltr = add_expr(
            &mut stage,
            HirExprKind::Compose {
                ty: vec2_ty,
                components: vec![k_postinc_f32, k_f32],
            },
            vec2_ty,
        );

        let mut mod_ctx = ModuleContext::new();
        let naga_u32 = mod_ctx.emit_type(u32_ty, &stage.types);
        let naga_u32_arr = mod_ctx.emit_type(u32_arr_ty, &stage.types);
        let naga_vec4_arr = mod_ctx.emit_type(vec4_arr_ty, &stage.types);
        let naga_item_arr = mod_ctx.emit_type(item_arr_ty, &stage.types);
        let naga_ssbo = mod_ctx.emit_type(ssbo_ty, &stage.types);
        let ssbo_gv = mod_ctx.module.global_variables.append(
            naga::GlobalVariable {
                name: Some("Out".to_owned()),
                space: naga::AddressSpace::Storage {
                    access: naga::StorageAccess::LOAD | naga::StorageAccess::STORE,
                },
                binding: Some(naga::ResourceBinding {
                    group: 0,
                    binding: 0,
                }),
                ty: naga_ssbo,
                init: None,
                memory_decorations: naga::MemoryDecorations::empty(),
            },
            naga::Span::UNDEFINED,
        );
        mod_ctx.global_map.insert(ssbo_sym, ssbo_gv);

        let ptr_u32_arr = mod_ctx.module.types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Pointer {
                    base: naga_u32_arr,
                    space: naga::AddressSpace::Function,
                },
            },
            naga::Span::UNDEFINED,
        );

        let limits = Limits::default();
        let mut emitter = FuncEmitter::new(
            &mut mod_ctx,
            &stage,
            Some("order_helper".to_owned()),
            &limits,
        );
        emitter.func.arguments.push(naga::FunctionArgument {
            name: Some("out_arr".to_owned()),
            ty: ptr_u32_arr,
            binding: None,
        });
        let arg_h = emitter.append_expr(naga::Expression::FunctionArgument(0), Span::SYNTHETIC);
        emitter.arg_handles.insert(out_param_sym, arg_h);

        let k_lv = emitter.alloc_temp_local(naga_u32, None, Span::SYNTHETIC);
        let vecs_lv = emitter.alloc_temp_local(naga_vec4_arr, None, Span::SYNTHETIC);
        let items_lv = emitter.alloc_temp_local(naga_item_arr, None, Span::SYNTHETIC);
        emitter.locals.insert(k_sym, k_lv);
        emitter.locals.insert(vecs_sym, vecs_lv);
        emitter.locals.insert(items_sym, items_lv);

        let is_store_to_local = |stmt: &naga::Statement,
                                 exprs: &naga::Arena<naga::Expression>,
                                 lv: naga::Handle<naga::LocalVariable>|
         -> bool {
            matches!(
                stmt,
                naga::Statement::Store { pointer, .. }
                    if matches!(exprs[*pointer], naga::Expression::LocalVariable(h) if h == lv)
            )
        };
        let emit_contains_expr = |stmt: &naga::Statement, h: naga::Handle<naga::Expression>| matches!(stmt, naga::Statement::Emit(range) if range.clone().any(|x| x == h));

        // Helper: verify that the Store(k, ...) from LHS k++ happens strictly BEFORE the Emit of rhs_val.
        let mut assert_k_store_before_rhs =
            |expr_id: HirExprId, min_k_stores: usize, label: &str| {
                let mut b = naga::Block::new();
                let rhs_h = emitter.emit_rvalue(expr_id, &mut b);
                emitter.flush_emit(&mut b);
                let k_stores: Vec<usize> = b
                    .iter()
                    .enumerate()
                    .filter_map(|(i, s)| {
                        is_store_to_local(s, &emitter.func.expressions, k_lv).then_some(i)
                    })
                    .collect();
                assert!(
                    k_stores.len() >= min_k_stores,
                    "{label}: expected at least {min_k_stores} Store(k), got {}",
                    k_stores.len()
                );
                let rhs_emit_pos = b
                    .iter()
                    .enumerate()
                    .find_map(|(i, s)| emit_contains_expr(s, rhs_h).then_some(i))
                    .unwrap_or_else(|| {
                        panic!("{label}: RHS expression {rhs_h:?} was never emitted")
                    });
                let last_k_store = *k_stores.last().expect("non-empty k_stores");
                assert!(
                    last_k_store < rhs_emit_pos,
                    "{label}: LHS Store(k) at stmt {last_k_store} must precede RHS Emit at stmt {rhs_emit_pos}"
                );
            };

        assert_k_store_before_rhs(ssbo_plain, 1, "out_bits[k++] = k");
        assert_k_store_before_rhs(field_plain, 1, "items[k++].val = k");
        assert_k_store_before_rhs(swiz_plain, 1, "vecs[k++].xy = vec2(float(k))");
        assert_k_store_before_rhs(idx_swiz_plain, 2, "vecs[k++].wzy[k++] = float(k)");
        assert_k_store_before_rhs(param_plain, 1, "out_arr[k++] = k");
        assert_k_store_before_rhs(swiz_compound, 1, "vecs[k++].xy += vec2(float(k))");
        assert_k_store_before_rhs(bin_ltr, 1, "(k++) + k");
        assert_k_store_before_rhs(ctor_ltr, 1, "vec2(float(k++), float(k))");

        // Verify `k += (k = 5u, 1u)` emits the pre-RHS Load(k) strictly BEFORE Store(k, 5u).
        let mut b_mut = naga::Block::new();
        let res_mut = emitter.emit_rvalue(compound_rhs_mut, &mut b_mut);
        emitter.flush_emit(&mut b_mut);
        let naga::Expression::Binary { left: lhs_load, .. } = emitter.func.expressions[res_mut]
        else {
            panic!("expected Binary Add for compound assign");
        };
        let lhs_emit_pos = b_mut
            .iter()
            .enumerate()
            .find_map(|(i, s)| emit_contains_expr(s, lhs_load).then_some(i))
            .expect("pre-RHS Load(k) must be emitted");
        let first_k_store = b_mut
            .iter()
            .enumerate()
            .find_map(|(i, s)| is_store_to_local(s, &emitter.func.expressions, k_lv).then_some(i))
            .expect("RHS Store(k, 5u) must be emitted");
        assert!(
            lhs_emit_pos < first_k_store,
            "compound assign pre-RHS Load(k) at stmt {lhs_emit_pos} must precede RHS Store(k, 5u) at stmt {first_k_store}"
        );

        assert!(
            emitter.diagnostics.is_empty(),
            "unexpected diagnostics: {:?}",
            emitter.diagnostics
        );
    }
}
