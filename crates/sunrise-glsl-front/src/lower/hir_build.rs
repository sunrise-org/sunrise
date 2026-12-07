use std::collections::BTreeMap;

use crate::arena::Arena;
use crate::ast::{AssignOp, BinaryOp, ParamDir, UnaryOp};
use crate::diag::{DiagCode, Diagnostic, Severity};
use crate::hir::{
    CallTarget, Coercion, HirExpr, HirExprId, HirExprKind, HirFuncId, HirFunction, HirStmt,
    HirStmtId, HirStmtKind, ImageAtomicOp, ImageAtomicOperands, ImageCoordCapture, TypedStage,
};
use crate::span::Span;
use crate::sym::{
    BuiltinFn, BuiltinVar, ConstValue, FunctionSig, ParamSig, Symbol, SymbolId, SymbolKind,
};
use crate::types::{ImageDim, ScalarTy, Type, TypeArena, TypeId, VecSize};

#[derive(Clone, Debug)]
pub(crate) struct HelperFnBody {
    pub params: Vec<(SymbolId, ParamDir)>,
    pub ret_ty: TypeId,
    pub body: Vec<HirStmtId>,
    pub writes_storage: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlockMemberRewrite {
    UniformAndStorage,
    Interface,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubgroupLaneMask {
    Eq,
    Lt,
    Le,
    Ge,
    Gt,
}

pub(crate) trait SubgroupLaneMaskBuilder {
    type MaskValue: Copy;
    fn word(&mut self, value: u32) -> Self::MaskValue;
    fn word_binary(
        &mut self,
        op: BinaryOp,
        lhs: Self::MaskValue,
        rhs: Self::MaskValue,
    ) -> Self::MaskValue;
    fn compare_words(
        &mut self,
        op: BinaryOp,
        lhs: Self::MaskValue,
        rhs: Self::MaskValue,
    ) -> Self::MaskValue;
    fn select_word(
        &mut self,
        condition: Self::MaskValue,
        accept: Self::MaskValue,
        reject: Self::MaskValue,
    ) -> Self::MaskValue;
    fn compose_mask(&mut self, words: [Self::MaskValue; 4]) -> Self::MaskValue;
}

pub(crate) fn build_subgroup_lane_mask<B: SubgroupLaneMaskBuilder>(
    builder: &mut B,
    lane: B::MaskValue,
    mask: SubgroupLaneMask,
) -> B::MaskValue {
    let five = builder.word(5);
    let word = builder.word_binary(BinaryOp::Shr, lane, five);
    let mask31 = builder.word(31);
    let shift = builder.word_binary(BinaryOp::BitAnd, lane, mask31);
    let one = builder.word(1);
    let one_hot = builder.word_binary(BinaryOp::Shl, one, shift);
    let zero = builder.word(0);
    let all_bits = builder.word(u32::MAX);
    let partial = if mask == SubgroupLaneMask::Eq {
        one_hot
    } else {
        let below = builder.word_binary(BinaryOp::Sub, one_hot, one);
        if matches!(mask, SubgroupLaneMask::Le | SubgroupLaneMask::Gt) {
            builder.word_binary(BinaryOp::BitOr, below, one_hot)
        } else {
            below
        }
    };
    let words = std::array::from_fn(|k| {
        let k = builder.word(k as u32);
        let same_word = builder.compare_words(BinaryOp::Eq, k, word);
        let same_or_later = builder.select_word(same_word, partial, zero);
        if mask == SubgroupLaneMask::Eq {
            return same_or_later;
        }
        let earlier_word = builder.compare_words(BinaryOp::Lt, k, word);
        let prefix = builder.select_word(earlier_word, all_bits, same_or_later);
        if matches!(mask, SubgroupLaneMask::Ge | SubgroupLaneMask::Gt) {
            builder.word_binary(BinaryOp::BitXor, prefix, all_bits)
        } else {
            prefix
        }
    });
    builder.compose_mask(words)
}

struct HirLaneMaskBuilder<'a, 'stage> {
    builder: &'a mut HirBuilder<'stage>,
    word_ty: TypeId,
    bool_ty: TypeId,
    mask_ty: TypeId,
    span: Span,
}

impl SubgroupLaneMaskBuilder for HirLaneMaskBuilder<'_, '_> {
    type MaskValue = HirExprId;

    fn word(&mut self, value: u32) -> HirExprId {
        self.builder.const_u32(value, self.span)
    }

    fn word_binary(&mut self, op: BinaryOp, lhs: HirExprId, rhs: HirExprId) -> HirExprId {
        self.builder.bin(op, lhs, rhs, self.word_ty, self.span)
    }

    fn compare_words(&mut self, op: BinaryOp, lhs: HirExprId, rhs: HirExprId) -> HirExprId {
        self.builder.bin(op, lhs, rhs, self.bool_ty, self.span)
    }

    fn select_word(
        &mut self,
        condition: HirExprId,
        accept: HirExprId,
        reject: HirExprId,
    ) -> HirExprId {
        self.builder.expr(
            HirExprKind::Ternary {
                cond: condition,
                then_expr: accept,
                else_expr: reject,
            },
            self.word_ty,
            self.span,
        )
    }

    fn compose_mask(&mut self, words: [HirExprId; 4]) -> HirExprId {
        self.builder
            .compose(self.mask_ty, words.to_vec(), self.span)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ImageCoordSplitError {
    pub code: DiagCode,
    pub message: String,
}

impl ImageCoordSplitError {
    pub(crate) fn into_diagnostic(self, stage: &TypedStage, span: Span) -> Diagnostic {
        Diagnostic::new(
            Severity::Error,
            self.code,
            Some(stage.stage),
            Some(&stage.source_map),
            Some(span),
            self.message,
        )
    }
}

pub(crate) struct HirBuilder<'a> {
    pub stage: &'a mut TypedStage,
}

impl<'a> HirBuilder<'a> {
    pub(crate) fn new(stage: &'a mut TypedStage) -> Self {
        Self { stage }
    }

    fn internal_error(&self, span: Span, msg: impl Into<String>) -> Diagnostic {
        Diagnostic::new(
            Severity::Error,
            DiagCode::InternalError,
            Some(self.stage.stage),
            Some(&self.stage.source_map),
            Some(span),
            msg,
        )
    }

    pub(crate) fn expr(&mut self, kind: HirExprKind, ty: TypeId, span: Span) -> HirExprId {
        self.stage.exprs.alloc(HirExpr { kind, ty, span })
    }

    pub(crate) fn stmt(&mut self, kind: HirStmtKind, span: Span) -> HirStmtId {
        self.stage.stmts.alloc(HirStmt { kind, span })
    }

    pub(crate) fn scalar_or_vec_ty(&mut self, s: ScalarTy, components: u32) -> Option<TypeId> {
        // WARN(spec-reading): rejects vector widths outside 1..=4 instead of defaulting to scalar, GLSL 4.60 §4.1.5
        match components {
            1 => Some(self.stage.types.scalar(s)),
            2 => Some(self.stage.types.vec(s, VecSize::Two)),
            3 => Some(self.stage.types.vec(s, VecSize::Three)),
            4 => Some(self.stage.types.vec(s, VecSize::Four)),
            _ => None,
        }
    }

    pub(crate) fn local(&mut self, name: impl Into<String>, ty: TypeId, span: Span) -> SymbolId {
        self.stage
            .symbols
            .symbols
            .alloc(Symbol::new(name, ty, SymbolKind::Local, span))
    }

    pub(crate) fn temp_local(
        &mut self,
        prefix: &str,
        counter: &mut u32,
        ty: TypeId,
        span: Span,
    ) -> SymbolId {
        let id = *counter;
        // WARN(spec-reading): synthetic temporary counter saturates at u32::MAX instead of wrapping, GLSL 4.60 no rule found
        *counter = counter.saturating_add(1);
        self.local(format!("{prefix}{id}"), ty, span)
    }

    pub(crate) fn param(&mut self, name: impl Into<String>, ty: TypeId, span: Span) -> SymbolId {
        self.param_with_dir(name, ty, ParamDir::In, span)
    }

    pub(crate) fn param_with_dir(
        &mut self,
        name: impl Into<String>,
        ty: TypeId,
        dir: ParamDir,
        span: Span,
    ) -> SymbolId {
        self.stage
            .symbols
            .symbols
            .alloc(Symbol::new(name, ty, SymbolKind::Param { dir }, span))
    }

    pub(crate) fn global(&mut self, sym: Symbol) -> SymbolId {
        let id = self.stage.symbols.symbols.alloc(sym);
        self.stage.globals.push(id);
        id
    }

    pub(crate) fn symbol(
        &mut self,
        name: impl Into<String>,
        ty: TypeId,
        kind: SymbolKind,
        span: Span,
    ) -> SymbolId {
        let is_global = !matches!(kind, SymbolKind::Local | SymbolKind::Param { .. });
        let id = self
            .stage
            .symbols
            .symbols
            .alloc(Symbol::new(name, ty, kind, span));
        if is_global {
            self.stage.globals.push(id);
        }
        id
    }

    pub(crate) fn private_global(
        &mut self,
        name: impl Into<String>,
        ty: TypeId,
        span: Span,
    ) -> SymbolId {
        self.global(Symbol::new(name, ty, SymbolKind::GlobalPrivate, span))
    }

    pub(crate) fn ensure_global(&mut self, sym: SymbolId) {
        if !self.stage.globals.contains(&sym) {
            self.stage.globals.push(sym);
        }
    }

    pub(crate) fn find_builtin(&self, builtin: BuiltinVar) -> Option<SymbolId> {
        self.stage
            .symbols
            .symbols
            .iter()
            .find_map(|(id, s)| (s.kind == SymbolKind::Builtin(builtin)).then_some(id))
    }

    pub(crate) fn find_or_alloc_builtin(
        &mut self,
        builtin: BuiltinVar,
        name: &str,
        ty: TypeId,
        span: Span,
    ) -> SymbolId {
        // WARN(spec-reading): searches all stage symbols for BuiltinVar and ensures stage.globals membership on hit and creation, GLSL 4.60 §7.1
        if let Some(id) = self.find_builtin(builtin) {
            self.ensure_global(id);
            return id;
        }
        self.global(Symbol::new(name, ty, SymbolKind::Builtin(builtin), span))
    }

    pub(crate) fn const_u32(&mut self, v: u32, span: Span) -> HirExprId {
        let ty = self.stage.types.scalar(ScalarTy::U32);
        self.expr(HirExprKind::Const(ConstValue::U32(v)), ty, span)
    }

    pub(crate) fn const_i32(&mut self, v: i32, span: Span) -> HirExprId {
        let ty = self.stage.types.scalar(ScalarTy::I32);
        self.expr(HirExprKind::Const(ConstValue::I32(v)), ty, span)
    }

    pub(crate) fn const_f32(&mut self, v: f32, span: Span) -> HirExprId {
        let ty = self.stage.types.scalar(ScalarTy::F32);
        self.expr(HirExprKind::Const(ConstValue::F32(v)), ty, span)
    }

    pub(crate) fn const_bool(&mut self, v: bool, span: Span) -> HirExprId {
        let ty = self.stage.types.scalar(ScalarTy::Bool);
        self.expr(HirExprKind::Const(ConstValue::Bool(v)), ty, span)
    }

    fn const_scalar_or_vec(
        &mut self,
        scalar: ScalarTy,
        mut elements: Vec<ConstValue>,
        span: Span,
    ) -> Result<HirExprId, Diagnostic> {
        // WARN(spec-reading): returns InternalError on constant vector widths outside 1..=4, GLSL 4.60 §4.1.5
        let Some(ty) = self.scalar_or_vec_ty(scalar, elements.len() as u32) else {
            return Err(self.internal_error(
                span,
                format!(
                    "invalid {scalar:?} vector constant width {}",
                    elements.len()
                ),
            ));
        };
        let val = if elements.len() == 1 {
            elements.remove(0)
        } else {
            ConstValue::Composite { ty, elements }
        };
        Ok(self.expr(HirExprKind::Const(val), ty, span))
    }

    pub(crate) fn const_vec_f32(
        &mut self,
        vals: &[f32],
        span: Span,
    ) -> Result<HirExprId, Diagnostic> {
        let elements = vals.iter().map(|&v| ConstValue::F32(v)).collect();
        self.const_scalar_or_vec(ScalarTy::F32, elements, span)
    }

    pub(crate) fn const_vec_i32(
        &mut self,
        vals: &[i32],
        span: Span,
    ) -> Result<HirExprId, Diagnostic> {
        let elements = vals.iter().map(|&v| ConstValue::I32(v)).collect();
        self.const_scalar_or_vec(ScalarTy::I32, elements, span)
    }

    pub(crate) fn const_vec_u32(
        &mut self,
        vals: &[u32],
        span: Span,
    ) -> Result<HirExprId, Diagnostic> {
        let elements = vals.iter().map(|&v| ConstValue::U32(v)).collect();
        self.const_scalar_or_vec(ScalarTy::U32, elements, span)
    }

    pub(crate) fn zero_value(&mut self, ty: TypeId, span: Span) -> HirExprId {
        self.expr(HirExprKind::ZeroValue, ty, span)
    }

    pub(crate) fn sym(&mut self, sym: SymbolId, span: Span) -> HirExprId {
        let ty = self.stage.symbols.symbols.get(sym).ty;
        self.expr(HirExprKind::Symbol(sym), ty, span)
    }

    pub(crate) fn unary(
        &mut self,
        op: UnaryOp,
        operand: HirExprId,
        ty: TypeId,
        span: Span,
    ) -> HirExprId {
        self.expr(HirExprKind::Unary { op, operand }, ty, span)
    }

    pub(crate) fn bin(
        &mut self,
        op: BinaryOp,
        lhs: HirExprId,
        rhs: HirExprId,
        ty: TypeId,
        span: Span,
    ) -> HirExprId {
        self.expr(HirExprKind::Binary { op, lhs, rhs }, ty, span)
    }

    pub(crate) fn coerce(
        &mut self,
        expr: HirExprId,
        kind: Coercion,
        ty: TypeId,
        span: Span,
    ) -> HirExprId {
        self.expr(HirExprKind::Coerce { expr, kind }, ty, span)
    }

    pub(crate) fn field(
        &mut self,
        base: HirExprId,
        field_index: u32,
        ty: TypeId,
        span: Span,
    ) -> HirExprId {
        self.expr(HirExprKind::Field { base, field_index }, ty, span)
    }

    pub(crate) fn index(
        &mut self,
        base: HirExprId,
        index: HirExprId,
        ty: TypeId,
        span: Span,
    ) -> HirExprId {
        self.expr(HirExprKind::Index { base, index }, ty, span)
    }

    pub(crate) fn swizzle(
        &mut self,
        base: HirExprId,
        indices: &[u8],
        span: Span,
    ) -> Result<HirExprId, Diagnostic> {
        // WARN(spec-reading): rejects non-scalar/vector bases, swizzle lengths outside 1..=4, and out-of-range lanes with InternalError, GLSL 4.60 §5.5
        if indices.is_empty() || indices.len() > 4 {
            return Err(
                self.internal_error(span, format!("invalid swizzle length {}", indices.len()))
            );
        }
        let base_ty = self.stage.exprs.get(base).ty;
        let (scalar, max_lanes) = match *self.stage.types.get(base_ty) {
            Type::Scalar(s) => (s, 1u8),
            Type::Vector { scalar, size } => (scalar, size.count() as u8),
            Type::Void
            | Type::Matrix { .. }
            | Type::Array { .. }
            | Type::Struct(_)
            | Type::CombinedSampler { .. }
            | Type::Texture { .. }
            | Type::SamplerObject { .. }
            | Type::Image { .. }
            | Type::Atomic(_) => {
                return Err(self.internal_error(
                    span,
                    "swizzle base expression must have scalar or vector type",
                ));
            }
        };
        if let Some(&bad) = indices.iter().find(|&&lane| lane >= max_lanes) {
            return Err(self.internal_error(
                span,
                format!("swizzle lane {bad} out of range for {max_lanes}-component value"),
            ));
        }
        let mut arr = [0u8; 4];
        arr[..indices.len()].copy_from_slice(indices);
        let ty = self
            .scalar_or_vec_ty(scalar, indices.len() as u32)
            .ok_or_else(|| self.internal_error(span, "invalid swizzle result width"))?;
        Ok(self.expr(
            HirExprKind::Swizzle {
                base,
                indices: arr,
                len: indices.len() as u8,
            },
            ty,
            span,
        ))
    }

    pub(crate) fn swizzle_scalar(
        &mut self,
        base: HirExprId,
        comp: u8,
        scalar_ty: TypeId,
        span: Span,
    ) -> HirExprId {
        self.expr(
            HirExprKind::Swizzle {
                base,
                indices: [comp, 0, 0, 0],
                len: 1,
            },
            scalar_ty,
            span,
        )
    }

    pub(crate) fn compose(
        &mut self,
        ty: TypeId,
        components: Vec<HirExprId>,
        span: Span,
    ) -> HirExprId {
        self.expr(HirExprKind::Compose { ty, components }, ty, span)
    }

    pub(crate) fn call(
        &mut self,
        target: CallTarget,
        args: Vec<HirExprId>,
        ty: TypeId,
        span: Span,
    ) -> HirExprId {
        self.expr(HirExprKind::Call { target, args }, ty, span)
    }

    pub(crate) fn builtin_call(
        &mut self,
        builtin: BuiltinFn,
        args: Vec<HirExprId>,
        ty: TypeId,
        span: Span,
    ) -> HirExprId {
        self.call(CallTarget::Builtin(builtin), args, ty, span)
    }

    pub(crate) fn type_ctor(
        &mut self,
        target_ty: TypeId,
        args: Vec<HirExprId>,
        span: Span,
    ) -> HirExprId {
        self.call(CallTarget::TypeCtor(target_ty), args, target_ty, span)
    }

    pub(crate) fn local_decl(
        &mut self,
        symbol: SymbolId,
        init: Option<HirExprId>,
        span: Span,
    ) -> HirStmtId {
        self.stmt(HirStmtKind::LocalDecl { symbol, init }, span)
    }

    pub(crate) fn decl_local(
        &mut self,
        body: &mut Vec<HirStmtId>,
        name: impl Into<String>,
        ty: TypeId,
        init: HirExprId,
        span: Span,
    ) -> SymbolId {
        let sym = self.local(name, ty, span);
        let decl = self.local_decl(sym, Some(init), span);
        body.push(decl);
        sym
    }

    pub(crate) fn assign_stmt(&mut self, lhs: HirExprId, rhs: HirExprId, span: Span) -> HirStmtId {
        self.assign_op_stmt(AssignOp::Assign, lhs, rhs, span)
    }

    pub(crate) fn assign_op_stmt(
        &mut self,
        op: AssignOp,
        lhs: HirExprId,
        rhs: HirExprId,
        span: Span,
    ) -> HirStmtId {
        let ty = self.stage.exprs.get(lhs).ty;
        let expr = self.expr(HirExprKind::Assign { op, lhs, rhs }, ty, span);
        self.stmt(HirStmtKind::Expr(expr), span)
    }

    pub(crate) fn return_stmt(&mut self, value: Option<HirExprId>, span: Span) -> HirStmtId {
        self.stmt(HirStmtKind::Return(value), span)
    }

    pub(crate) fn for_u32_range(
        &mut self,
        idx_name: impl Into<String>,
        count: u32,
        span: Span,
        body: impl FnOnce(&mut HirBuilder<'_>, SymbolId) -> Vec<HirStmtId>,
    ) -> HirStmtId {
        let u32_ty = self.stage.types.scalar(ScalarTy::U32);
        let idx_sym = self.local(idx_name, u32_ty, span);
        let body_stmts = body(self, idx_sym);
        self.for_u32_range_with_idx(idx_sym, count, body_stmts, span)
    }

    pub(crate) fn for_u32_range_with_idx(
        &mut self,
        idx_sym: SymbolId,
        count: u32,
        body: Vec<HirStmtId>,
        span: Span,
    ) -> HirStmtId {
        let bool_ty = self.stage.types.scalar(ScalarTy::Bool);
        let zero = self.const_u32(0, span);
        let init_decl = self.local_decl(idx_sym, Some(zero), span);
        let cond_lhs = self.sym(idx_sym, span);
        let limit = self.const_u32(count, span);
        let cond = self.bin(BinaryOp::Lt, cond_lhs, limit, bool_ty, span);
        let inc_lhs = self.sym(idx_sym, span);
        let one = self.const_u32(1, span);
        let cont = self.assign_op_stmt(AssignOp::AddAssign, inc_lhs, one, span);
        // WARN(spec-reading): declares loop counter inside HirStmtKind::Loop::init rather than enclosing block, GLSL 4.60 §6.3
        self.stmt(
            HirStmtKind::Loop {
                init: vec![init_decl],
                cond: Some(cond),
                post_test: false,
                body,
                continuing: vec![cont],
            },
            span,
        )
    }

    fn check_fn_name_available(&self, name: &str, span: Span) -> Result<(), Diagnostic> {
        // WARN(spec-reading): rejects synthetic helper name clash against any existing stage function with InternalError instead of reusing or renaming, GLSL 4.60 §6.1
        if self.stage.functions.iter().any(|(_, f)| f.name == name) {
            return Err(self.internal_error(
                span,
                format!("helper function `{name}` clashes with an existing function"),
            ));
        }
        Ok(())
    }

    pub(crate) fn register_fn(
        &mut self,
        name: impl Into<String>,
        params: Vec<(SymbolId, ParamDir)>,
        ret_ty: TypeId,
        body: Vec<HirStmtId>,
        writes_storage: bool,
        span: Span,
    ) -> Result<HirFuncId, Diagnostic> {
        let name = name.into();
        self.check_fn_name_available(&name, span)?;

        let mut param_ids = Vec::with_capacity(params.len());
        let mut param_sigs = Vec::with_capacity(params.len());
        for (sym_id, dir) in params {
            let sym = self.stage.symbols.symbols.get(sym_id);
            // WARN(spec-reading): rejects parameter symbols whose SymbolKind::Param direction disagrees with ParamSig dir, GLSL 4.60 no rule found
            match sym.kind {
                SymbolKind::Param { dir: sym_dir } if sym_dir == dir => {}
                _ => {
                    return Err(self.internal_error(
                        span,
                        format!(
                            "helper function `{name}` parameter `{}` does not match ParamDir::{dir:?}",
                            sym.name
                        ),
                    ));
                }
            }
            param_ids.push(sym_id);
            param_sigs.push(ParamSig {
                name: (!sym.name.is_empty()).then(|| sym.name.clone()),
                ty: sym.ty,
                dir,
                memory: sym.memory,
                symbol: Some(sym_id),
            });
        }

        let sig = self.stage.symbols.func_sigs.alloc(FunctionSig {
            name: name.clone(),
            ret_ty,
            params: param_sigs,
            has_body: true,
            span,
        });
        Ok(self.stage.functions.alloc(HirFunction {
            name,
            sig,
            params: param_ids,
            ret_ty,
            body,
            span,
            reachable: true,
            writes_storage,
        }))
    }

    pub(crate) fn lookup_helper<K: Ord>(
        &self,
        cache: &BTreeMap<K, HirFuncId>,
        key: &K,
        name: &str,
        span: Span,
    ) -> Result<Option<HirFuncId>, Diagnostic> {
        // WARN(spec-reading): helper cache lookup is idempotent by key when name matches and errors on key-to-name mismatch, GLSL 4.60 no rule found
        if let Some(&fid) = cache.get(key) {
            let existing = &self.stage.functions.get(fid).name;
            if existing == name {
                return Ok(Some(fid));
            }
            return Err(self.internal_error(
                span,
                format!("helper key already registered as `{existing}`, cannot register `{name}`"),
            ));
        }
        self.check_fn_name_available(name, span)?;
        Ok(None)
    }

    pub(crate) fn insert_helper_fn<K: Ord>(
        &mut self,
        cache: &mut BTreeMap<K, HirFuncId>,
        key: K,
        name: impl Into<String>,
        spec: HelperFnBody,
        span: Span,
    ) -> Result<HirFuncId, Diagnostic> {
        let name = name.into();
        if let Some(fid) = self.lookup_helper(cache, &key, &name, span)? {
            return Ok(fid);
        }
        let fid = self.register_fn(
            name,
            spec.params,
            spec.ret_ty,
            spec.body,
            spec.writes_storage,
            span,
        )?;
        cache.insert(key, fid);
        Ok(fid)
    }

    pub(crate) fn register_helper_fn<K: Ord>(
        &mut self,
        cache: &mut BTreeMap<K, HirFuncId>,
        key: K,
        name: impl Into<String>,
        span: Span,
        build: impl FnOnce(&mut HirBuilder<'_>) -> HelperFnBody,
    ) -> Result<HirFuncId, Diagnostic> {
        self.try_register_helper_fn(cache, key, name, span, |b: &mut HirBuilder<'_>| {
            Ok(build(b))
        })
    }

    pub(crate) fn try_register_helper_fn<K: Ord>(
        &mut self,
        cache: &mut BTreeMap<K, HirFuncId>,
        key: K,
        name: impl Into<String>,
        span: Span,
        build: impl FnOnce(&mut HirBuilder<'_>) -> Result<HelperFnBody, Diagnostic>,
    ) -> Result<HirFuncId, Diagnostic> {
        let name = name.into();
        if let Some(fid) = self.lookup_helper(cache, &key, &name, span)? {
            return Ok(fid);
        }
        let spec = build(self)?;
        self.insert_helper_fn(cache, key, name, spec, span)
    }

    pub(crate) fn rewrite_member_symbols_to_fields(
        &mut self,
        map: &BTreeMap<SymbolId, (SymbolId, u32)>,
    ) {
        self.rewrite_member_symbols_inner(map, false);
    }

    pub(crate) fn normalize_block_members(&mut self, filter: BlockMemberRewrite) {
        let mut member_map: BTreeMap<SymbolId, (SymbolId, u32)> = BTreeMap::new();
        for (sym_id, sym) in self.stage.symbols.symbols.iter() {
            match (filter, &sym.kind) {
                (
                    BlockMemberRewrite::UniformAndStorage,
                    SymbolKind::UniformBlockMember { block, field_index }
                    | SymbolKind::StorageBlockMember { block, field_index },
                )
                | (
                    BlockMemberRewrite::Interface,
                    SymbolKind::InterfaceBlockMember { block, field_index },
                ) => {
                    member_map.insert(sym_id, (*block, *field_index));
                }
                (
                    BlockMemberRewrite::UniformAndStorage | BlockMemberRewrite::Interface,
                    SymbolKind::Local
                    | SymbolKind::Param { .. }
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
                    | SymbolKind::InterfaceBlockMember { .. }
                    | SymbolKind::Const(_)
                    | SymbolKind::Builtin(_),
                ) => {}
            }
        }
        if member_map.is_empty() {
            return;
        }
        // WARN(spec-reading): UniformAndStorage drops member symbols from stage.globals while Interface ensures referenced parent blocks are in stage.globals, GLSL 4.60 no rule found
        match filter {
            BlockMemberRewrite::UniformAndStorage => {
                self.stage.globals.retain(|id| !member_map.contains_key(id));
                self.rewrite_member_symbols_inner(&member_map, false);
            }
            BlockMemberRewrite::Interface => {
                self.rewrite_member_symbols_inner(&member_map, true);
            }
        }
    }

    fn rewrite_member_symbols_inner(
        &mut self,
        map: &BTreeMap<SymbolId, (SymbolId, u32)>,
        ensure_parent_globals: bool,
    ) {
        if map.is_empty() {
            return;
        }
        // Snapshot arena length so newly allocated base symbol expressions are not revisited.
        let expr_count = self.stage.exprs.len();
        for raw in 0..expr_count {
            let expr_id = HirExprId::from_raw(raw as u32);
            let HirExprKind::Symbol(sym_id) = self.stage.exprs.get(expr_id).kind else {
                continue;
            };
            if let Some(&(block, field_index)) = map.get(&sym_id) {
                let span = self.stage.exprs.get(expr_id).span;
                let base = self.sym(block, span);
                self.stage.exprs.get_mut(expr_id).kind = HirExprKind::Field { base, field_index };
                if ensure_parent_globals {
                    self.ensure_global(block);
                }
            }
        }
    }

    pub(crate) fn subgroup_lane_mask(
        &mut self,
        lane: HirExprId,
        mask: SubgroupLaneMask,
        span: Span,
    ) -> HirExprId {
        let word_ty = self.stage.types.scalar(ScalarTy::U32);
        let bool_ty = self.stage.types.scalar(ScalarTy::Bool);
        let mask_ty = self.stage.types.vec(ScalarTy::U32, VecSize::Four);
        let mut adapter = HirLaneMaskBuilder {
            builder: self,
            word_ty,
            bool_ty,
            mask_ty,
            span,
        };
        build_subgroup_lane_mask(&mut adapter, lane, mask)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SplitShape {
    NoSplit(u32),
    Split1D,
    Split2D,
}

pub(crate) fn split_hir_image_coord(
    stage: &mut TypedStage,
    img_ty: TypeId,
    coord: HirExprId,
    span: Span,
) -> Result<(HirExprId, Option<HirExprId>), Diagnostic> {
    split_hir_image_coord_in(&mut stage.types, &mut stage.exprs, img_ty, coord, span)
        .map_err(|err| err.into_diagnostic(stage, span))
}

fn require_int_vec(
    types: &TypeArena,
    ty: TypeId,
    expected: VecSize,
    msg: &'static str,
) -> Result<ScalarTy, ImageCoordSplitError> {
    match *types.get(ty) {
        Type::Vector { scalar, size } if size == expected && scalar.is_integer() => Ok(scalar),
        Type::Void
        | Type::Scalar(_)
        | Type::Vector { .. }
        | Type::Matrix { .. }
        | Type::Array { .. }
        | Type::Struct(_)
        | Type::CombinedSampler { .. }
        | Type::Texture { .. }
        | Type::SamplerObject { .. }
        | Type::Image { .. }
        | Type::Atomic(_) => Err(ImageCoordSplitError {
            code: DiagCode::InternalError,
            message: msg.to_owned(),
        }),
    }
}

pub(crate) fn split_hir_image_coord_in(
    types: &mut TypeArena,
    exprs: &mut Arena<HirExpr>,
    img_ty: TypeId,
    coord: HirExprId,
    span: Span,
) -> Result<(HirExprId, Option<HirExprId>), ImageCoordSplitError> {
    let projection = image_coord_projection(types, img_ty, exprs.get(coord).ty)?;
    Ok(project_image_coord(types, exprs, coord, projection, span))
}

enum CoordProjection {
    Unsplit,
    Split1D(ScalarTy),
    Split2D(ScalarTy),
}

fn image_coord_projection(
    types: &TypeArena,
    img_ty: TypeId,
    coord_ty: TypeId,
) -> Result<CoordProjection, ImageCoordSplitError> {
    let shape = match *types.get(img_ty) {
        Type::Image { dim, arrayed, .. } => match (dim, arrayed) {
            // WARN(spec-reading): non-arrayed D1/D2/D3/Rect/Buffer storage images (including 2DMS where sample is a separate arg) do not split coord, GLSL 4.60 §8.12
            (
                ImageDim::D1 | ImageDim::D2 | ImageDim::D3 | ImageDim::Rect | ImageDim::Buffer,
                false,
            ) => SplitShape::NoSplit(dim.size_components()),
            (ImageDim::D1, true) => SplitShape::Split1D,
            // WARN(spec-reading): gimageCube (non-arrayed), gimageCubeArray, gimage2DArray, and gimage2DMSArray all split ivec3 into (xy, z), GLSL 4.60 §8.12
            (ImageDim::D2, true) | (ImageDim::Cube, false | true) => SplitShape::Split2D,
            // WARN(spec-reading): arrayed 3D, Rect, and Buffer storage images do not exist in GLSL and return UnsupportedFeature, GLSL 4.60 §8.12
            (ImageDim::D3 | ImageDim::Rect | ImageDim::Buffer, true) => {
                return Err(ImageCoordSplitError {
                    code: DiagCode::UnsupportedFeature,
                    message: format!(
                        "arrayed storage image of dimension `{dim:?}` is not supported"
                    ),
                });
            }
        },
        Type::Texture { dim, arrayed, .. } | Type::CombinedSampler { dim, arrayed, .. } => {
            match (dim, arrayed) {
                (
                    ImageDim::D1 | ImageDim::D2 | ImageDim::D3 | ImageDim::Rect | ImageDim::Buffer,
                    false,
                ) => SplitShape::NoSplit(dim.size_components()),
                (ImageDim::D1, true) => SplitShape::Split1D,
                (ImageDim::D2, true) => SplitShape::Split2D,
                // WARN(spec-reading): Cube and CubeArray textures have no integer texelFetch overload and return UnsupportedFeature, GLSL 4.60 §8.9.2
                (ImageDim::Cube, false | true) => {
                    return Err(ImageCoordSplitError {
                        code: DiagCode::UnsupportedFeature,
                        message: "integer texel coordinate split is not valid for cube textures"
                            .to_owned(),
                    });
                }
                // WARN(spec-reading): arrayed 3D, Rect, and Buffer textures do not exist in GLSL and return UnsupportedFeature, GLSL 4.60 §8.9
                (ImageDim::D3 | ImageDim::Rect | ImageDim::Buffer, true) => {
                    return Err(ImageCoordSplitError {
                        code: DiagCode::UnsupportedFeature,
                        message: format!("arrayed texture of dimension `{dim:?}` is not supported"),
                    });
                }
            }
        }
        // WARN(spec-reading): non-image/non-texture types return InternalError instead of silently leaving coord unsplit, GLSL 4.60 no rule found
        Type::Void
        | Type::Scalar(_)
        | Type::Vector { .. }
        | Type::Matrix { .. }
        | Type::Array { .. }
        | Type::Struct(_)
        | Type::SamplerObject { .. }
        | Type::Atomic(_) => {
            return Err(ImageCoordSplitError {
                code: DiagCode::InternalError,
                message: "image coordinate split requires an image or texture type".to_owned(),
            });
        }
    };

    // WARN(spec-reading): validates integer (i32/u32) coord width, preserves coord scalar type, and unpacks Compose only on exact scalar match, GLSL 4.60 §8.12
    match shape {
        SplitShape::NoSplit(expected_comps) => {
            let valid = match *types.get(coord_ty) {
                Type::Scalar(s) => expected_comps == 1 && s.is_integer(),
                Type::Vector { scalar, size } => {
                    size.count() == expected_comps && scalar.is_integer()
                }
                Type::Void
                | Type::Matrix { .. }
                | Type::Array { .. }
                | Type::Struct(_)
                | Type::CombinedSampler { .. }
                | Type::Texture { .. }
                | Type::SamplerObject { .. }
                | Type::Image { .. }
                | Type::Atomic(_) => false,
            };
            if !valid {
                return Err(ImageCoordSplitError {
                    code: DiagCode::InternalError,
                    message: format!(
                        "expected {expected_comps}-component integer image coordinate"
                    ),
                });
            }
            Ok(CoordProjection::Unsplit)
        }
        SplitShape::Split1D => require_int_vec(
            types,
            coord_ty,
            VecSize::Two,
            "expected 2-component integer coordinate for arrayed 1D image",
        )
        .map(CoordProjection::Split1D),
        SplitShape::Split2D => require_int_vec(
            types,
            coord_ty,
            VecSize::Three,
            "expected 3-component integer coordinate for 2D-array or cube image",
        )
        .map(CoordProjection::Split2D),
    }
}

fn project_image_coord(
    types: &mut TypeArena,
    exprs: &mut Arena<HirExpr>,
    coord: HirExprId,
    projection: CoordProjection,
    span: Span,
) -> (HirExprId, Option<HirExprId>) {
    match projection {
        CoordProjection::Unsplit => (coord, None),
        CoordProjection::Split1D(coord_scalar) => {
            let compose_parts = if let HirExprKind::Compose { components, .. } =
                &exprs.get(coord).kind
                && let [c0, c1] = components.as_slice()
                && *types.get(exprs.get(*c0).ty) == Type::Scalar(coord_scalar)
                && *types.get(exprs.get(*c1).ty) == Type::Scalar(coord_scalar)
            {
                Some((*c0, *c1))
            } else {
                None
            };
            if let Some((c0, c1)) = compose_parts {
                return (c0, Some(c1));
            }
            let scalar_ty = types.scalar(coord_scalar);
            let c = exprs.alloc(HirExpr {
                kind: HirExprKind::Swizzle {
                    base: coord,
                    indices: [0, 0, 0, 0],
                    len: 1,
                },
                ty: scalar_ty,
                span,
            });
            let layer = exprs.alloc(HirExpr {
                kind: HirExprKind::Swizzle {
                    base: coord,
                    indices: [1, 0, 0, 0],
                    len: 1,
                },
                ty: scalar_ty,
                span,
            });
            (c, Some(layer))
        }
        CoordProjection::Split2D(coord_scalar) => {
            let scalar_ty = types.scalar(coord_scalar);
            let vec2_ty = types.vec(coord_scalar, VecSize::Two);
            let compose_parts = if let HirExprKind::Compose { components, .. } =
                &exprs.get(coord).kind
                && let [x, y, z] = components.as_slice()
                && *types.get(exprs.get(*x).ty) == Type::Scalar(coord_scalar)
                && *types.get(exprs.get(*y).ty) == Type::Scalar(coord_scalar)
                && *types.get(exprs.get(*z).ty) == Type::Scalar(coord_scalar)
            {
                Some((*x, *y, *z))
            } else {
                None
            };
            if let Some((x, y, z)) = compose_parts {
                let c = exprs.alloc(HirExpr {
                    kind: HirExprKind::Compose {
                        ty: vec2_ty,
                        components: vec![x, y],
                    },
                    ty: vec2_ty,
                    span,
                });
                return (c, Some(z));
            }
            let c = exprs.alloc(HirExpr {
                kind: HirExprKind::Swizzle {
                    base: coord,
                    indices: [0, 1, 0, 0],
                    len: 2,
                },
                ty: vec2_ty,
                span,
            });
            let layer = exprs.alloc(HirExpr {
                kind: HirExprKind::Swizzle {
                    base: coord,
                    indices: [2, 0, 0, 0],
                    len: 1,
                },
                ty: scalar_ty,
                span,
            });
            (c, Some(layer))
        }
    }
}

pub(crate) fn prepare_image_atomic(
    stage: &mut TypedStage,
    builtin: BuiltinFn,
    args: &[HirExprId],
    span: Span,
) -> Result<HirExprKind, Diagnostic> {
    let mut b = HirBuilder::new(stage);
    let Some(&image) = args.first() else {
        return Err(b.internal_error(
            span,
            format!("built-in `{builtin:?}` requires an image argument"),
        ));
    };
    let img_ty = b.stage.exprs.get(image).ty;
    let Type::Image { multisampled, .. } = *b.stage.types.get(img_ty) else {
        return Err(b.internal_error(
            span,
            format!("built-in `{builtin:?}` requires a storage image"),
        ));
    };
    let has_compare = builtin == BuiltinFn::ImageAtomicCompSwap;
    let expected = 3 + usize::from(multisampled) + usize::from(has_compare);
    if args.len() != expected {
        return Err(b.internal_error(
            span,
            format!("built-in `{builtin:?}` requires {expected} arguments"),
        ));
    }
    let op = match builtin {
        BuiltinFn::ImageAtomicAdd => ImageAtomicOp::Add,
        BuiltinFn::ImageAtomicMin => ImageAtomicOp::Min,
        BuiltinFn::ImageAtomicMax => ImageAtomicOp::Max,
        BuiltinFn::ImageAtomicAnd => ImageAtomicOp::And,
        BuiltinFn::ImageAtomicOr => ImageAtomicOp::Or,
        BuiltinFn::ImageAtomicXor => ImageAtomicOp::Xor,
        BuiltinFn::ImageAtomicExchange => ImageAtomicOp::Exchange,
        BuiltinFn::ImageAtomicCompSwap => ImageAtomicOp::CompSwap {
            compare: args[expected - 2],
        },
        _ => {
            return Err(b.internal_error(
                span,
                format!("built-in `{builtin:?}` is not an image atomic"),
            ));
        }
    };

    let value = args[expected - 1];
    let sample = multisampled.then_some(args[2]);
    let raw_coord = args[1];
    let coord_ty = b.stage.exprs.get(raw_coord).ty;
    let projection = image_coord_projection(&b.stage.types, img_ty, coord_ty)
        .map_err(|err| err.into_diagnostic(b.stage, span))?;
    let (coord, coord_capture) = if matches!(projection, CoordProjection::Unsplit) {
        (raw_coord, None)
    } else {
        let symbol = b.local("__image_atomic_coord", coord_ty, Span::SYNTHETIC);
        (
            b.sym(symbol, span),
            Some(ImageCoordCapture {
                symbol,
                value: raw_coord,
            }),
        )
    };
    let (position, array_index) = project_image_coord(
        &mut b.stage.types,
        &mut b.stage.exprs,
        coord,
        projection,
        span,
    );
    Ok(HirExprKind::ImageAtomic {
        op,
        operands: ImageAtomicOperands {
            image,
            position,
            array_index,
            sample,
            coord_capture,
        },
        value,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::DiagnosticBag;
    use crate::emit::entry::emit_stage_module;
    use crate::hir::{EntryBinding, EntryIoSlot, StageEntryInterface};
    use crate::stage::StageKind;
    use crate::test_util::{
        BackendCheckOpts, SPIRV_MAGIC, add_symbol, empty_stage, validate_all_backends,
    };
    use crate::types::{
        ArraySize, ImageFormat, SampledKind, StorageAccess, StructDef, StructFieldTy,
    };

    struct ScalarLaneMaskBuilder;

    impl SubgroupLaneMaskBuilder for ScalarLaneMaskBuilder {
        type MaskValue = u128;

        fn word(&mut self, value: u32) -> u128 {
            u128::from(value)
        }

        fn word_binary(&mut self, op: BinaryOp, lhs: u128, rhs: u128) -> u128 {
            let lhs = u32::try_from(lhs).unwrap();
            let rhs = u32::try_from(rhs).unwrap();
            let value = match op {
                BinaryOp::Shr => lhs.checked_shr(rhs).unwrap(),
                BinaryOp::Shl => lhs.checked_shl(rhs).unwrap(),
                BinaryOp::Sub => lhs - rhs,
                BinaryOp::BitAnd => lhs & rhs,
                BinaryOp::BitOr => lhs | rhs,
                BinaryOp::BitXor => lhs ^ rhs,
                _ => panic!("unexpected word operation {op:?}"),
            };
            u128::from(value)
        }

        fn compare_words(&mut self, op: BinaryOp, lhs: u128, rhs: u128) -> u128 {
            u128::from(match op {
                BinaryOp::Eq => lhs == rhs,
                BinaryOp::Lt => lhs < rhs,
                _ => panic!("unexpected word comparison {op:?}"),
            })
        }

        fn select_word(&mut self, condition: u128, accept: u128, reject: u128) -> u128 {
            if condition != 0 { accept } else { reject }
        }

        fn compose_mask(&mut self, words: [u128; 4]) -> u128 {
            let [low, mid_low, mid_high, high] = words;
            low | (mid_low << 32) | (mid_high << 64) | (high << 96)
        }
    }

    #[test]
    fn subgroup_lane_masks_match_every_bit_at_word_boundaries() {
        for lane in [0, 31, 32, 63, 64, 95, 96, 127] {
            for relation in [
                SubgroupLaneMask::Eq,
                SubgroupLaneMask::Lt,
                SubgroupLaneMask::Le,
                SubgroupLaneMask::Ge,
                SubgroupLaneMask::Gt,
            ] {
                let mask = build_subgroup_lane_mask(&mut ScalarLaneMaskBuilder, lane, relation);
                for bit in 0..128 {
                    let expected = match relation {
                        SubgroupLaneMask::Eq => bit == lane,
                        SubgroupLaneMask::Lt => bit < lane,
                        SubgroupLaneMask::Le => bit <= lane,
                        SubgroupLaneMask::Ge => bit >= lane,
                        SubgroupLaneMask::Gt => bit > lane,
                    };
                    assert_eq!(
                        mask & (1 << bit) != 0,
                        expected,
                        "{relation:?} at lane {lane}, bit {bit}",
                    );
                }
            }
        }
    }

    #[test]
    fn builder_primitive_expr_stmt_and_symbol_methods() {
        let mut stage = empty_stage(StageKind::Vertex);
        let sp = Span::new(1, 5);
        let mut b = HirBuilder::new(&mut stage);

        let f32_ty = b.stage.types.scalar(ScalarTy::F32);
        let i32_ty = b.stage.types.scalar(ScalarTy::I32);
        let u32_ty = b.stage.types.scalar(ScalarTy::U32);
        let vec2_ty = b.stage.types.vec(ScalarTy::F32, VecSize::Two);
        let vec4_ty = b.stage.types.vec(ScalarTy::F32, VecSize::Four);
        let arr_ty = b.stage.types.intern(Type::Array {
            elem: f32_ty,
            size: ArraySize::Constant(4),
            stride: None,
        });
        let struct_ty = b.stage.types.intern(Type::Struct(StructDef {
            name: Some("S".to_owned()),
            fields: vec![StructFieldTy::plain("a", f32_ty)],
            layout: None,
            size: 4,
            align: 4,
            is_interface_block: false,
        }));

        assert_eq!(b.scalar_or_vec_ty(ScalarTy::F32, 1), Some(f32_ty));
        assert_eq!(b.scalar_or_vec_ty(ScalarTy::F32, 2), Some(vec2_ty));
        assert_eq!(b.scalar_or_vec_ty(ScalarTy::F32, 4), Some(vec4_ty));
        assert_eq!(b.scalar_or_vec_ty(ScalarTy::F32, 0), None);
        assert_eq!(b.scalar_or_vec_ty(ScalarTy::F32, 5), None);

        let loc = b.local("loc", f32_ty, sp);
        let mut ctr = 0u32;
        let t0 = b.temp_local("_tmp_", &mut ctr, i32_ty, sp);
        let t1 = b.temp_local("_tmp_", &mut ctr, i32_ty, sp);
        assert_eq!(b.stage.symbols.symbols.get(t0).name, "_tmp_0");
        assert_eq!(b.stage.symbols.symbols.get(t1).name, "_tmp_1");
        assert_eq!(ctr, 2);
        let mut sat_ctr = u32::MAX;
        let t_max = b.temp_local("_tmp_", &mut sat_ctr, i32_ty, sp);
        assert_eq!(
            b.stage.symbols.symbols.get(t_max).name,
            format!("_tmp_{}", u32::MAX)
        );
        assert_eq!(sat_ctr, u32::MAX);

        let p_in = b.param("pin", vec2_ty, sp);
        let p_out = b.param_with_dir("pout", f32_ty, ParamDir::Out, sp);
        let g_priv = b.private_global("g_priv", arr_ty, sp);
        let g_st = b.symbol("g_st", struct_ty, SymbolKind::GlobalPrivate, sp);
        let l_via_sym = b.symbol("l_sym", f32_ty, SymbolKind::Local, sp);
        assert!(!b.stage.globals.contains(&loc));
        assert!(!b.stage.globals.contains(&p_in));
        assert!(!b.stage.globals.contains(&p_out));
        assert!(!b.stage.globals.contains(&l_via_sym));
        assert!(b.stage.globals.contains(&g_priv));
        assert!(b.stage.globals.contains(&g_st));
        assert_eq!(
            b.stage.symbols.symbols.get(p_in).kind,
            SymbolKind::Param { dir: ParamDir::In }
        );
        assert_eq!(
            b.stage.symbols.symbols.get(p_out).kind,
            SymbolKind::Param { dir: ParamDir::Out }
        );

        let globals_len = b.stage.globals.len();
        b.ensure_global(g_priv);
        assert_eq!(b.stage.globals.len(), globals_len);

        let cu = b.const_u32(7, sp);
        let ci = b.const_i32(-3, sp);
        let cf = b.const_f32(1.5, sp);
        let cb = b.const_bool(true, sp);
        assert_eq!(
            b.stage.exprs.get(cu).kind,
            HirExprKind::Const(ConstValue::U32(7))
        );
        assert_eq!(
            b.stage.exprs.get(ci).kind,
            HirExprKind::Const(ConstValue::I32(-3))
        );
        assert_eq!(
            b.stage.exprs.get(cf).kind,
            HirExprKind::Const(ConstValue::F32(1.5))
        );
        assert_eq!(
            b.stage.exprs.get(cb).kind,
            HirExprKind::Const(ConstValue::Bool(true))
        );

        let cv_f = b.const_vec_f32(&[1.0, 2.0], sp).unwrap();
        let cv_i = b.const_vec_i32(&[4], sp).unwrap();
        let cv_u = b.const_vec_u32(&[1, 2, 3], sp).unwrap();
        assert_eq!(b.stage.exprs.get(cv_f).ty, vec2_ty);
        assert_eq!(b.stage.exprs.get(cv_i).ty, i32_ty);
        assert_eq!(
            b.stage.exprs.get(cv_u).ty,
            b.stage.types.vec(ScalarTy::U32, VecSize::Three)
        );
        assert!(b.const_vec_f32(&[], sp).is_err());
        assert!(b.const_vec_i32(&[0; 5], sp).is_err());
        assert!(b.const_vec_u32(&[], sp).is_err());

        let z = b.zero_value(vec4_ty, sp);
        let s_pin = b.sym(p_in, sp);
        let s_gpriv = b.sym(g_priv, sp);
        let s_gst = b.sym(g_st, sp);
        let neg = b.unary(UnaryOp::Neg, cf, f32_ty, sp);
        let sum = b.bin(BinaryOp::Add, cf, neg, f32_ty, sp);
        let coerced = b.coerce(ci, Coercion::IntToFloat, f32_ty, sp);
        let fld = b.field(s_gst, 0, f32_ty, sp);
        let idx = b.index(s_gpriv, cu, f32_ty, sp);
        let sw_xy = b.swizzle(s_pin, &[1, 0], sp).unwrap();
        let sw_x = b.swizzle_scalar(s_pin, 0, f32_ty, sp);
        let comp = b.compose(vec2_ty, vec![sum, coerced], sp);
        let bc = b.builtin_call(BuiltinFn::Sin, vec![fld], f32_ty, sp);
        let tc = b.type_ctor(vec2_ty, vec![idx, bc], sp);
        assert_eq!(b.stage.exprs.get(z).kind, HirExprKind::ZeroValue);
        assert_eq!(b.stage.exprs.get(sw_xy).ty, vec2_ty);
        assert_eq!(b.stage.exprs.get(sw_x).ty, f32_ty);
        assert!(matches!(
            b.stage.exprs.get(comp).kind,
            HirExprKind::Compose { .. }
        ));
        assert!(matches!(
            b.stage.exprs.get(tc).kind,
            HirExprKind::Call {
                target: CallTarget::TypeCtor(_),
                ..
            }
        ));

        assert!(b.swizzle(s_pin, &[], sp).is_err());
        assert!(b.swizzle(s_pin, &[0, 0, 0, 0, 0], sp).is_err());
        assert!(b.swizzle(s_pin, &[2], sp).is_err());
        assert!(b.swizzle(s_gst, &[0], sp).is_err());

        let mut body = Vec::new();
        let d_sym = b.decl_local(&mut body, "d", f32_ty, sum, sp);
        let d_ref = b.sym(d_sym, sp);
        let asgn = b.assign_stmt(d_ref, cf, sp);
        let add_asgn = b.assign_op_stmt(AssignOp::AddAssign, d_ref, cf, sp);
        let ret = b.return_stmt(Some(d_ref), sp);
        body.extend([asgn, add_asgn, ret]);
        assert_eq!(body.len(), 4);
        assert_eq!(b.stage.symbols.symbols.get(d_sym).ty, f32_ty);
        assert_eq!(b.stage.types.get(u32_ty), &Type::Scalar(ScalarTy::U32));
    }

    #[test]
    fn find_or_alloc_builtin_reuses_unlisted_symbol_and_adds_to_globals() {
        let mut stage = empty_stage(StageKind::Vertex);
        let vec4_ty = stage.types.vec(ScalarTy::F32, VecSize::Four);
        let pre_existing = add_symbol(
            &mut stage,
            "gl_Position",
            vec4_ty,
            SymbolKind::Builtin(BuiltinVar::Position),
        );
        assert!(!stage.globals.contains(&pre_existing));

        let mut b = HirBuilder::new(&mut stage);
        assert_eq!(b.find_builtin(BuiltinVar::Position), Some(pre_existing));
        let found = b.find_or_alloc_builtin(
            BuiltinVar::Position,
            "gl_Position",
            vec4_ty,
            Span::SYNTHETIC,
        );
        assert_eq!(found, pre_existing);
        assert!(b.stage.globals.contains(&pre_existing));
        assert_eq!(b.stage.symbols.symbols.len(), 1);

        let u32_ty = b.stage.types.scalar(ScalarTy::U32);
        let created = b.find_or_alloc_builtin(
            BuiltinVar::VertexIndex,
            "gl_VertexIndex",
            u32_ty,
            Span::SYNTHETIC,
        );
        assert_eq!(b.find_builtin(BuiltinVar::VertexIndex), Some(created));
        assert!(b.stage.globals.contains(&created));
        assert_eq!(b.stage.symbols.symbols.len(), 2);
    }

    #[test]
    fn register_helper_fn_is_idempotent_and_rejects_name_clashes() {
        let mut stage = empty_stage(StageKind::Fragment);
        let sp = Span::SYNTHETIC;
        let mut b = HirBuilder::new(&mut stage);
        let f32_ty = b.stage.types.scalar(ScalarTy::F32);
        let void_ty = b.stage.types.intern(Type::Void);

        // Pre-existing user function to test clash detection.
        let user_fid = b
            .register_fn("user_taken", Vec::new(), void_ty, Vec::new(), false, sp)
            .unwrap();
        assert_eq!(b.stage.functions.len(), 1);

        let mut cache: BTreeMap<u32, HirFuncId> = BTreeMap::new();
        let mut build_calls = 0usize;

        let f1 = b
            .register_helper_fn(&mut cache, 1, "__helper_a", sp, |b| {
                build_calls += 1;
                let p = b.param("x", f32_ty, sp);
                let p_ref = b.sym(p, sp);
                let ret = b.return_stmt(Some(p_ref), sp);
                HelperFnBody {
                    params: vec![(p, ParamDir::In)],
                    ret_ty: f32_ty,
                    body: vec![ret],
                    writes_storage: false,
                }
            })
            .unwrap();

        // Calling twice with the same key returns the exact same function without rebuilding.
        let f1_again = b
            .register_helper_fn(&mut cache, 1, "__helper_a", sp, |_| {
                build_calls += 1;
                unreachable!("must not rebuild cached helper")
            })
            .unwrap();
        assert_eq!(f1, f1_again);
        assert_eq!(build_calls, 1);
        assert_eq!(b.stage.functions.len(), 2);

        // Same key with a different name is a clash error.
        let err_rename = b
            .register_helper_fn(&mut cache, 1, "__helper_renamed", sp, |_| {
                unreachable!("must fail before build")
            })
            .unwrap_err();
        assert_eq!(err_rename.code, DiagCode::InternalError);

        // Different key trying to reuse an existing helper name is a clash error.
        let err_helper_clash = b
            .register_helper_fn(&mut cache, 2, "__helper_a", sp, |_| {
                unreachable!("must fail before build")
            })
            .unwrap_err();
        assert_eq!(err_helper_clash.code, DiagCode::InternalError);
        assert!(!cache.contains_key(&2));

        // New key clashing with an existing user function is a clash error (never reuses or renames).
        let err_user_clash = b
            .register_helper_fn(&mut cache, 3, "user_taken", sp, |_| {
                unreachable!("must fail before build")
            })
            .unwrap_err();
        assert_eq!(err_user_clash.code, DiagCode::InternalError);
        assert_eq!(b.stage.functions.len(), 2);
        assert_ne!(f1, user_fid);

        // Recursive-style lookup_helper + insert_helper_fn works and enforces the same rules.
        assert_eq!(b.lookup_helper(&cache, &4, "__helper_b", sp).unwrap(), None);
        let p_out = b.param_with_dir("y", f32_ty, ParamDir::Out, sp);
        let f4 = b
            .insert_helper_fn(
                &mut cache,
                4,
                "__helper_b",
                HelperFnBody {
                    params: vec![(p_out, ParamDir::Out)],
                    ret_ty: void_ty,
                    body: Vec::new(),
                    writes_storage: true,
                },
                sp,
            )
            .unwrap();
        assert_eq!(
            b.lookup_helper(&cache, &4, "__helper_b", sp).unwrap(),
            Some(f4)
        );
        assert!(b.stage.functions.get(f4).writes_storage);

        // Mismatched ParamDir on symbol is rejected.
        let bad_p = b.param("bad", f32_ty, sp);
        let err_dir = b
            .register_fn(
                "__bad_dir",
                vec![(bad_p, ParamDir::Out)],
                void_ty,
                Vec::new(),
                false,
                sp,
            )
            .unwrap_err();
        assert_eq!(err_dir.code, DiagCode::InternalError);

        // Fallible try_register_helper_fn caches on Ok and leaves cache/stage untouched on Err.
        let f5 = b
            .try_register_helper_fn(&mut cache, 5, "__helper_try_ok", sp, |b| {
                let p = b.param("z", f32_ty, sp);
                let p_ref = b.sym(p, sp);
                let ret = b.return_stmt(Some(p_ref), sp);
                Ok(HelperFnBody {
                    params: vec![(p, ParamDir::In)],
                    ret_ty: f32_ty,
                    body: vec![ret],
                    writes_storage: false,
                })
            })
            .unwrap();
        let f5_again = b
            .try_register_helper_fn(&mut cache, 5, "__helper_try_ok", sp, |_| {
                unreachable!("must not rebuild cached fallible helper")
            })
            .unwrap();
        assert_eq!(f5, f5_again);

        let funcs_before_err = b.stage.functions.len();
        let err_from_build = b
            .try_register_helper_fn(&mut cache, 6, "__helper_try_err", sp, |b| {
                Err(Diagnostic::new(
                    Severity::Error,
                    DiagCode::UnsupportedFeature,
                    Some(b.stage.stage),
                    Some(&b.stage.source_map),
                    Some(sp),
                    "builder failed",
                ))
            })
            .unwrap_err();
        assert_eq!(err_from_build.code, DiagCode::UnsupportedFeature);
        assert!(!cache.contains_key(&6));
        assert_eq!(b.stage.functions.len(), funcs_before_err);
    }

    fn run_for_u32_range_naga_case(count: u32) -> String {
        let mut stage = empty_stage(StageKind::Vertex);
        let sp = Span::new(0, 16);
        let mut b = HirBuilder::new(&mut stage);

        let void_ty = b.stage.types.intern(Type::Void);
        let f32_ty = b.stage.types.scalar(ScalarTy::F32);
        let vec4_ty = b.stage.types.vec(ScalarTy::F32, VecSize::Four);
        let arr_len = count.max(1);
        let arr_ty = b.stage.types.intern(Type::Array {
            elem: f32_ty,
            size: ArraySize::Constant(arr_len),
            stride: None,
        });

        let pos_sym = b.find_or_alloc_builtin(BuiltinVar::Position, "gl_Position", vec4_ty, sp);
        let src_sym = b.local("src", arr_ty, sp);
        let dst_sym = b.local("dst", arr_ty, sp);
        let z_arr = b.zero_value(arr_ty, sp);
        let src_decl = b.local_decl(src_sym, Some(z_arr), sp);
        let z_arr2 = b.zero_value(arr_ty, sp);
        let dst_decl = b.local_decl(dst_sym, Some(z_arr2), sp);

        let loop_stmt = b.for_u32_range("i", count, sp, |b, idx_sym| {
            let src_ref = b.sym(src_sym, sp);
            let src_i = b.sym(idx_sym, sp);
            let src_elem = b.index(src_ref, src_i, f32_ty, sp);
            let dst_ref = b.sym(dst_sym, sp);
            let dst_i = b.sym(idx_sym, sp);
            let dst_elem = b.index(dst_ref, dst_i, f32_ty, sp);
            vec![b.assign_stmt(dst_elem, src_elem, sp)]
        });

        // Verify HIR loop shape matches `for (uint i = 0u; i < count; i += 1u)`.
        match &b.stage.stmts.get(loop_stmt).kind {
            HirStmtKind::Loop {
                init,
                cond,
                post_test,
                body,
                continuing,
            } => {
                assert_eq!(init.len(), 1);
                assert!(!post_test);
                assert_eq!(body.len(), 1);
                assert_eq!(continuing.len(), 1);
                let cond_id = cond.expect("counted loop must have cond");
                assert!(matches!(
                    b.stage.exprs.get(cond_id).kind,
                    HirExprKind::Binary {
                        op: BinaryOp::Lt,
                        ..
                    }
                ));
            }
            other => panic!("expected Loop stmt, got {other:?}"),
        }

        let dst_ref = b.sym(dst_sym, sp);
        let zero_u = b.const_u32(0, sp);
        let elem0 = b.index(dst_ref, zero_u, f32_ty, sp);
        let zero_f = b.const_f32(0.0, sp);
        let one_f = b.const_f32(1.0, sp);
        let pos_val = b.compose(vec4_ty, vec![elem0, zero_f, zero_f, one_f], sp);
        let pos_ref = b.sym(pos_sym, sp);
        let set_pos = b.assign_stmt(pos_ref, pos_val, sp);

        let main_id = b
            .register_fn(
                "main",
                Vec::new(),
                void_ty,
                vec![src_decl, dst_decl, loop_stmt, set_pos],
                false,
                sp,
            )
            .unwrap();
        b.stage.entry = Some(main_id);

        let iface = StageEntryInterface {
            entry_name: "main".to_owned(),
            inputs: Vec::new(),
            outputs: vec![EntryIoSlot {
                symbol: pos_sym,
                name: "gl_Position".to_owned(),
                ty: vec4_ty,
                binding: EntryBinding::BuiltIn(BuiltinVar::Position),
            }],
            workgroup_size: [1, 1, 1],
            early_depth_test: false,
            depth_layout: None,
        };
        let mut diags = DiagnosticBag::new(32);
        let stage_mod = emit_stage_module(
            &stage,
            &iface,
            naga::valid::Capabilities::empty(),
            &crate::limits::Limits::default(),
            &mut diags,
        )
        .unwrap_or_else(|| panic!("emit failed: {:?}", diags.as_slice()));
        assert!(
            !diags.has_errors(),
            "emit diagnostics: {:?}",
            diags.as_slice()
        );
        let out = validate_all_backends(&stage_mod.module, BackendCheckOpts::default());
        assert_eq!(out.spv[0], SPIRV_MAGIC);
        out.wgsl.expect("default BackendCheckOpts must emit WGSL")
    }

    #[test]
    fn for_u32_range_zero_one_and_many_iterations_validate_in_naga() {
        for count in [0u32, 1, 4, 32] {
            let wgsl = run_for_u32_range_naga_case(count);
            assert!(
                wgsl.contains("loop {"),
                "expected loop in WGSL for count={count}:\n{wgsl}"
            );
        }
    }

    #[test]
    fn rewrite_member_symbols_to_fields_and_normalize_block_members() {
        let mut stage = empty_stage(StageKind::Fragment);
        let sp = Span::new(2, 10);
        let mut b = HirBuilder::new(&mut stage);
        let f32_ty = b.stage.types.scalar(ScalarTy::F32);
        let blk_ty = b.stage.types.intern(Type::Struct(StructDef {
            name: Some("Blk".to_owned()),
            fields: vec![
                StructFieldTy::plain("x", f32_ty),
                StructFieldTy::plain("y", f32_ty),
            ],
            layout: None,
            size: 8,
            align: 4,
            is_interface_block: true,
        }));

        let ubo_blk = b.symbol(
            "Ubo",
            blk_ty,
            SymbolKind::UniformBlock {
                block_name: "Ubo".to_owned(),
            },
            sp,
        );
        let ubo_mem = b.symbol(
            "x",
            f32_ty,
            SymbolKind::UniformBlockMember {
                block: ubo_blk,
                field_index: 0,
            },
            sp,
        );
        let iface_blk =
            b.stage
                .symbols
                .symbols
                .alloc(Symbol::new("InBlk", blk_ty, SymbolKind::StageInput, sp));
        assert!(!b.stage.globals.contains(&iface_blk));
        let iface_mem = b.symbol(
            "y",
            f32_ty,
            SymbolKind::InterfaceBlockMember {
                block: iface_blk,
                field_index: 1,
            },
            sp,
        );
        let custom_blk = b.private_global("Custom", blk_ty, sp);
        let custom_sym = b.local("custom_alias", f32_ty, sp);

        let e_ubo = b.sym(ubo_mem, sp);
        let e_iface = b.sym(iface_mem, sp);
        let e_custom = b.sym(custom_sym, sp);

        b.normalize_block_members(BlockMemberRewrite::UniformAndStorage);
        assert!(!b.stage.globals.contains(&ubo_mem));
        assert!(b.stage.globals.contains(&ubo_blk));
        match b.stage.exprs.get(e_ubo).kind {
            HirExprKind::Field { base, field_index } => {
                assert_eq!(field_index, 0);
                assert_eq!(b.stage.exprs.get(base).kind, HirExprKind::Symbol(ubo_blk));
                assert_eq!(b.stage.exprs.get(base).ty, blk_ty);
                assert_eq!(b.stage.exprs.get(base).span, sp);
            }
            ref other => panic!("expected Field for ubo member, got {other:?}"),
        }
        // Interface member untouched by UniformAndStorage pass.
        assert_eq!(
            b.stage.exprs.get(e_iface).kind,
            HirExprKind::Symbol(iface_mem)
        );

        b.normalize_block_members(BlockMemberRewrite::Interface);
        assert!(b.stage.globals.contains(&iface_blk));
        match b.stage.exprs.get(e_iface).kind {
            HirExprKind::Field { base, field_index } => {
                assert_eq!(field_index, 1);
                assert_eq!(b.stage.exprs.get(base).kind, HirExprKind::Symbol(iface_blk));
            }
            ref other => panic!("expected Field for iface member, got {other:?}"),
        }

        // Explicit map rewrite (geometry_fold style).
        let map = BTreeMap::from([(custom_sym, (custom_blk, 1u32))]);
        b.rewrite_member_symbols_to_fields(&map);
        match b.stage.exprs.get(e_custom).kind {
            HirExprKind::Field { base, field_index } => {
                assert_eq!(field_index, 1);
                assert_eq!(
                    b.stage.exprs.get(base).kind,
                    HirExprKind::Symbol(custom_blk)
                );
            }
            ref other => panic!("expected Field for custom member, got {other:?}"),
        }
    }

    #[test]
    fn split_hir_image_coord_covers_cube_arrays_multisampled_compose_and_errors() {
        let mut stage = empty_stage(StageKind::Compute);
        let sp = Span::new(4, 12);
        let mut b = HirBuilder::new(&mut stage);

        let i32_ty = b.stage.types.scalar(ScalarTy::I32);
        let u32_ty = b.stage.types.scalar(ScalarTy::U32);
        let f32_ty = b.stage.types.scalar(ScalarTy::F32);
        let ivec2_ty = b.stage.types.vec(ScalarTy::I32, VecSize::Two);
        let ivec3_ty = b.stage.types.vec(ScalarTy::I32, VecSize::Three);
        let uvec3_ty = b.stage.types.vec(ScalarTy::U32, VecSize::Three);

        let mk_img = |b: &mut HirBuilder<'_>, dim, arrayed, multisampled| {
            b.stage.types.intern(Type::Image {
                dim,
                arrayed,
                multisampled,
                kind: SampledKind::Float,
                format: ImageFormat::Rgba8,
                access: StorageAccess::READ_WRITE,
            })
        };
        let mk_tex = |b: &mut HirBuilder<'_>, dim, arrayed, multisampled| {
            b.stage.types.intern(Type::Texture {
                dim,
                arrayed,
                multisampled,
                depth: false,
                kind: SampledKind::Float,
            })
        };

        let p1 = b.local("p1", i32_ty, sp);
        let p2 = b.local("p2", ivec2_ty, sp);
        let p3 = b.local("p3", ivec3_ty, sp);
        let pu3 = b.local("pu3", uvec3_ty, sp);
        let e1 = b.sym(p1, sp);
        let e2 = b.sym(p2, sp);
        let e3 = b.sym(p3, sp);
        let eu3 = b.sym(pu3, sp);

        // Non-arrayed D1, D2, D3, Rect, Buffer, and 2DMS do not split.
        for (dim, multi, coord_e) in [
            (ImageDim::D1, false, e1),
            (ImageDim::Buffer, false, e1),
            (ImageDim::D2, false, e2),
            (ImageDim::Rect, false, e2),
            (ImageDim::D2, true, e2),
            (ImageDim::D3, false, e3),
        ] {
            let img_ty = mk_img(&mut b, dim, false, multi);
            let (c, arr) = split_hir_image_coord(b.stage, img_ty, coord_e, sp).unwrap();
            assert_eq!(c, coord_e);
            assert_eq!(arr, None);
        }

        // GLSL 4.60 §8.12: non-arrayed imageCube MUST split ivec3 -> (ivec2.xy, Some(z)).
        let img_cube = mk_img(&mut b, ImageDim::Cube, false, false);
        let (c_cube, arr_cube) = split_hir_image_coord(b.stage, img_cube, e3, sp).unwrap();
        assert_eq!(b.stage.exprs.get(c_cube).ty, ivec2_ty);
        let arr_cube = arr_cube.expect("imageCube must yield face index");
        assert_eq!(b.stage.exprs.get(arr_cube).ty, i32_ty);
        assert_eq!(
            b.stage.exprs.get(c_cube).kind,
            HirExprKind::Swizzle {
                base: e3,
                indices: [0, 1, 0, 0],
                len: 2,
            }
        );
        assert_eq!(
            b.stage.exprs.get(arr_cube).kind,
            HirExprKind::Swizzle {
                base: e3,
                indices: [2, 0, 0, 0],
                len: 1,
            }
        );

        // Arrayed imageCubeArray, image2DArray, image2DMSArray all split ivec3 -> (ivec2.xy, Some(z)).
        for (dim, multi) in [
            (ImageDim::Cube, false),
            (ImageDim::D2, false),
            (ImageDim::D2, true),
        ] {
            let img_ty = mk_img(&mut b, dim, true, multi);
            let (c, arr) = split_hir_image_coord(b.stage, img_ty, e3, sp).unwrap();
            assert_eq!(b.stage.exprs.get(c).ty, ivec2_ty);
            assert_eq!(b.stage.exprs.get(arr.unwrap()).ty, i32_ty);
        }

        // Preserves unsigned integer scalar type (uvec3 -> uvec2 + u32).
        let img_2d_arr = mk_img(&mut b, ImageDim::D2, true, false);
        let (cu, arru) = split_hir_image_coord(b.stage, img_2d_arr, eu3, sp).unwrap();
        assert_eq!(
            b.stage.exprs.get(cu).ty,
            b.stage.types.vec(ScalarTy::U32, VecSize::Two)
        );
        assert_eq!(b.stage.exprs.get(arru.unwrap()).ty, u32_ty);

        // Compose unpacking for 1DArray and 2DArray / Cube avoids redundant swizzles.
        let c0 = b.const_i32(10, sp);
        let c1 = b.const_i32(20, sp);
        let c2 = b.const_i32(3, sp);
        let comp2 = b.compose(ivec2_ty, vec![c0, c1], sp);
        let img_1d_arr = mk_img(&mut b, ImageDim::D1, true, false);
        let (u_c, u_arr) = split_hir_image_coord(b.stage, img_1d_arr, comp2, sp).unwrap();
        assert_eq!(u_c, c0);
        assert_eq!(u_arr, Some(c1));

        let comp3 = b.compose(ivec3_ty, vec![c0, c1, c2], sp);
        let (u2_c, u2_arr) = split_hir_image_coord(b.stage, img_cube, comp3, sp).unwrap();
        assert_eq!(u2_arr, Some(c2));
        assert_eq!(
            b.stage.exprs.get(u2_c).kind,
            HirExprKind::Compose {
                ty: ivec2_ty,
                components: vec![c0, c1],
            }
        );

        // Non-Compose 1DArray uses Swizzle.
        let (s1_c, s1_arr) = split_hir_image_coord(b.stage, img_1d_arr, e2, sp).unwrap();
        assert_eq!(b.stage.exprs.get(s1_c).ty, i32_ty);
        assert_eq!(b.stage.exprs.get(s1_arr.unwrap()).ty, i32_ty);

        // GLSL 4.60 §8.9.2: Texture D2Array splits, Texture Cube is rejected (no texelFetch on Cube).
        let tex_2d_arr = mk_tex(&mut b, ImageDim::D2, true, false);
        let (tc, tarr) = split_hir_image_coord(b.stage, tex_2d_arr, e3, sp).unwrap();
        assert_eq!(b.stage.exprs.get(tc).ty, ivec2_ty);
        assert!(tarr.is_some());

        let tex_cube = mk_tex(&mut b, ImageDim::Cube, false, false);
        let err_tex_cube = split_hir_image_coord(b.stage, tex_cube, e3, sp).unwrap_err();
        assert_eq!(err_tex_cube.code, DiagCode::UnsupportedFeature);

        // Arrayed D3, Rect, Buffer are rejected as UnsupportedFeature (no silent fallback).
        for dim in [ImageDim::D3, ImageDim::Rect, ImageDim::Buffer] {
            let bad_img = mk_img(&mut b, dim, true, false);
            let err = split_hir_image_coord(b.stage, bad_img, e3, sp).unwrap_err();
            assert_eq!(err.code, DiagCode::UnsupportedFeature);
        }

        // Non-image type and mistyped coordinates return InternalError.
        let err_ty = split_hir_image_coord(b.stage, f32_ty, e2, sp).unwrap_err();
        assert_eq!(err_ty.code, DiagCode::InternalError);
        let cf = b.const_f32(1.0, sp);
        let img_1d = mk_img(&mut b, ImageDim::D1, false, false);
        let err_coord = split_hir_image_coord(b.stage, img_1d, cf, sp).unwrap_err();
        assert_eq!(err_coord.code, DiagCode::InternalError);
        let err_width = split_hir_image_coord(b.stage, img_2d_arr, e2, sp).unwrap_err();
        assert_eq!(err_width.code, DiagCode::InternalError);
    }

    #[test]
    fn prepare_image_atomic_captures_composed_coordinate_and_keeps_sample_compare_data() {
        let mut stage = empty_stage(StageKind::Compute);
        let mut b = HirBuilder::new(&mut stage);
        let span = Span::new(4, 21);
        let image_ty = b.stage.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: true,
            multisampled: true,
            kind: SampledKind::Uint,
            format: ImageFormat::R32ui,
            access: StorageAccess::ATOMIC,
        });
        let image_sym = b.param("image", image_ty, span);
        let image = b.sym(image_sym, span);
        let ivec3_ty = b.stage.types.vec(ScalarTy::I32, VecSize::Three);
        let x = b.const_i32(1, span);
        let y = b.const_i32(2, span);
        let layer = b.const_i32(3, span);
        let coord = b.compose(ivec3_ty, vec![x, y, layer], span);
        let sample = b.const_i32(4, span);
        let expected_compare = b.const_u32(5, span);
        let data = b.const_u32(6, span);
        let error = prepare_image_atomic(
            b.stage,
            BuiltinFn::ImageAtomicAdd,
            &[image, coord, data],
            span,
        )
        .unwrap_err();
        assert_eq!(error.code, DiagCode::InternalError);
        assert_eq!(error.span, Some(span));
        let HirExprKind::ImageAtomic {
            op,
            operands,
            value,
        } = prepare_image_atomic(
            b.stage,
            BuiltinFn::ImageAtomicCompSwap,
            &[image, coord, sample, expected_compare, data],
            span,
        )
        .unwrap()
        else {
            panic!("expected a prepared image atomic");
        };
        assert_eq!(
            op,
            ImageAtomicOp::CompSwap {
                compare: expected_compare
            }
        );
        assert_eq!(operands.image, image);
        assert_eq!(operands.sample, Some(sample));
        assert_eq!(value, data);
        let capture = operands.coord_capture.unwrap();
        assert_eq!(capture.value, coord);
        let capture_symbol = b.stage.symbols.symbols.get(capture.symbol);
        assert_eq!(capture_symbol.kind, SymbolKind::Local);
        assert_eq!(capture_symbol.ty, ivec3_ty);
        for (expr, indices, len) in [
            (operands.position, [0, 1, 0, 0], 2),
            (operands.array_index.unwrap(), [2, 0, 0, 0], 1),
        ] {
            let HirExprKind::Swizzle { base, .. } = b.stage.exprs.get(expr).kind else {
                panic!("expected projection of the captured coordinate");
            };
            assert_eq!(
                b.stage.exprs.get(base).kind,
                HirExprKind::Symbol(capture.symbol)
            );
            assert_eq!(
                b.stage.exprs.get(expr).kind,
                HirExprKind::Swizzle { base, indices, len }
            );
        }
    }
}
