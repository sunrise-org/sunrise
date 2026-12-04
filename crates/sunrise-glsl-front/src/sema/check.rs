use std::collections::{BTreeMap, BTreeSet};

use crate::arena::Arena;
use crate::ast::{
    ArrayDim, AuxQual, DeclId, DeclKind, ExprId, InterfaceBlockDecl, InterpQual, LayoutItem,
    ParamDecl, ParamDir, StmtId, StorageQual, StructField, TranslationUnit, TypeQualifiers,
    TypeSpecId, TypeSpecKind, VarDeclarator,
};
use crate::diag::{DiagCode, DiagNote, Diagnostic, DiagnosticBag, DialectLeniency, Severity};
use crate::env::Environment;
use crate::hir::{
    BuiltinBlockRedeclaration, CallTarget, ComputeLayout, DepthLayout, GeomInputPrim,
    GeomOutputPrim, GeometryLayout, HirExpr, HirExprId, HirExprKind, HirFuncId, HirFunction,
    HirStmt, HirStmtId, HirStmtKind, TessControlLayout, TessEvalLayout, TessOrder, TessPrim,
    TessSpacing, TypedStage,
};
use crate::limits::Limits;
use crate::pp::PreprocessedStage;
use crate::sema::builtins::{
    BuiltinAvailability, BuiltinBlock, BuiltinContext, BuiltinRestriction, BuiltinVarInfo,
    builtin_block_type, lookup_builtin_var,
};
use crate::sema::const_eval::{ConstEvalCtx, eval_hir_const, eval_hir_const_u32};
use crate::sema::expr::{OperandConv, TypeCheckError};
use crate::sema::layout::layout_struct;
use crate::sema::reachability::analyze_stage_reachability;
use crate::sema::types::{apply_array_dims, collect_type_dim_exprs, resolve_type_spec};
use crate::span::Span;
use crate::stage::StageKind;
use crate::sym::{
    BindingSpec, BuiltinFn, BuiltinVar, ConstValue, FuncSigId, FunctionSig, ParamSig, Scope,
    ScopeId, Symbol, SymbolArena, SymbolId, SymbolKind,
};
use crate::types::{
    ArraySize, ImageFormat, Interpolation, LayoutRule, Sampling, ScalarTy, StorageAccess,
    StructDef, StructFieldTy, Type, TypeArena, TypeId,
};

#[derive(Clone, Debug, Default)]
pub(super) struct ParsedLayout {
    pub(super) binding: BindingSpec,
    pub(super) rule: Option<LayoutRule>,
    pub(super) row_major: Option<bool>,
    pub(super) image_format: Option<ImageFormat>,
    pub(super) push_constant: bool,
    pub(super) depth_layout: Option<DepthLayout>,
}

#[derive(Clone, Debug)]
pub(super) struct OutCallArg {
    pub(super) index: usize,
    pub(super) dir: ParamDir,
    pub(super) param_ty: TypeId,
    pub(super) arg_ty: TypeId,
    pub(super) copy_in: OperandConv,
    pub(super) copy_out: OperandConv,
    pub(super) needs_temp: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct BuiltinMember {
    block: Option<BuiltinBlock>,
    name: String,
}

#[derive(Default)]
struct BuiltinMemberUse {
    first: Option<Span>,
    inferred_extent: u32,
    limit_use: Option<Span>,
}

pub(super) struct StageChecker<'a, 'host> {
    pub(super) unit: &'a TranslationUnit,
    preprocessed: Option<&'a PreprocessedStage>,
    pub(super) stage: &'a mut TypedStage,
    pub(super) host: Option<HostSnippetContext<'host>>,
    pub(super) env: &'a Environment,
    pub(super) limits: &'a Limits,
    pub(super) diags: &'a mut DiagnosticBag,
    pub(super) global_scope: ScopeId,
    pub(super) current_scope: ScopeId,
    pub(super) anon_struct_counter: u32,
    pub(super) hoist_temp_counter: u32,
    pub(super) out_call_args: BTreeMap<HirExprId, Vec<OutCallArg>>,
    builtin_var_symbols: BTreeMap<&'static str, SymbolId>,
    builtin_members: BTreeMap<BuiltinMember, BuiltinMemberUse>,
    builtin_redeclarations: BTreeSet<BuiltinMember>,
    builtin_instance_uses: BTreeMap<BuiltinBlock, Span>,
    omitted_builtin_members: BTreeSet<BuiltinMember>,
    pending_builtin_instance_sizes: BTreeMap<BuiltinBlock, (u32, Span)>,
    pending_builtin_indices: Vec<(HirExprId, i64, Span)>,
    fragment_output_writes: BTreeMap<SymbolId, Span>,
    pub(super) builtin_var_writable: BTreeMap<SymbolId, bool>,
    pub(super) const_params: BTreeSet<SymbolId>,
    pub(super) readonly_locals: BTreeSet<SymbolId>,
    pub(super) degraded_consts: BTreeSet<SymbolId>,
    pub(super) current_func: Option<HirFuncId>,
    pub(super) deferred_func_diags: BTreeMap<HirFuncId, Vec<Diagnostic>>,
    pub(super) sig_to_func: BTreeMap<FuncSigId, HirFuncId>,
    pub(super) global_layout_rule_uniform: LayoutRule,
    source_layout_uniform: LayoutRule,
    source_layout_buffer: LayoutRule,
    pub(super) global_layout_rule_buffer: LayoutRule,
    pub(super) global_row_major_uniform: bool,
    pub(super) global_row_major_buffer: bool,
    pub(super) geom_in_prim: Option<GeomInputPrim>,
    pub(super) geom_out_prim: Option<GeomOutputPrim>,
    pub(super) geom_max_vertices: Option<u32>,
    pub(super) geom_invocations: Option<u32>,
    pub(super) geom_layout_span: Option<Span>,
    pub(super) tess_eval_prim: Option<TessPrim>,
    pub(super) tess_eval_spacing: Option<TessSpacing>,
    pub(super) tess_eval_order: Option<TessOrder>,
    pub(super) tess_eval_point_mode: bool,
    pub(super) tess_eval_layout_span: Option<Span>,
    pub(super) current_ret_ty: Option<TypeId>,
    pub(super) loop_depth: u32,
    pub(super) switch_depth: u32,
    pub(super) depth: usize,
    pub(super) ty_void: TypeId,
    pub(super) ty_bool: TypeId,
    pub(super) ty_i32: TypeId,
    pub(super) ty_u32: TypeId,
    pub(super) ty_f32: TypeId,
    pub(super) ty_f64: TypeId,
}

pub(crate) fn check_stage(
    unit: &TranslationUnit,
    preprocessed: &PreprocessedStage,
    env: &Environment,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> TypedStage {
    let mut stage = empty_shader_stage(unit, preprocessed);
    let mut checker = StageChecker::new(&mut stage, unit, Some(preprocessed), env, limits, diags);
    checker.check_unit();
    checker.finish();
    stage
}

fn empty_shader_stage(unit: &TranslationUnit, preprocessed: &PreprocessedStage) -> TypedStage {
    TypedStage {
        stage: unit.stage,
        version: unit.version,
        extensions: unit.extensions.clone(),
        source_map: preprocessed.source_map.clone(),
        comments: preprocessed.comments.clone(),
        types: TypeArena::new(),
        symbols: SymbolArena::default(),
        exprs: Arena::new(),
        stmts: Arena::new(),
        functions: Arena::new(),
        entry: None,
        globals: Vec::new(),
        global_inits: Vec::new(),
        geometry_layout: None,
        tess_control_layout: None,
        tess_eval_layout: None,
        compute_layout: None,
        early_fragment_tests: false,
        depth_layout: None,
        diagnostics: Vec::new(),
        builtin_block_redeclarations: Vec::new(),
    }
}

pub(crate) struct HostSnippetContext<'a> {
    pub(crate) lookup_global:
        fn(&mut TypedStage, &str, Span) -> Result<Option<HirExprId>, TypeCheckError>,
    pub(crate) eval_array_dim:
        fn(&TypedStage, HirExprId, &Limits, &mut DiagnosticBag) -> Option<u32>,
    pub(crate) check_builtin: &'a mut dyn FnMut(
        &TypedStage,
        BuiltinFn,
        &str,
        Option<&[HirExprId]>,
    ) -> Result<(), TypeCheckError>,
}

pub(crate) struct HostSnippetExpr {
    pub(crate) statements: Vec<HirStmtId>,
    pub(crate) value: HirExprId,
}

pub(crate) fn check_host_snippet_stmts(
    stage: &mut TypedStage,
    unit: &TranslationUnit,
    roots: &[StmtId],
    env: &Environment,
    limits: &Limits,
    host: HostSnippetContext<'_>,
    diags: &mut DiagnosticBag,
) -> Option<Vec<HirStmtId>> {
    with_host_session(stage, unit, env, limits, host, diags, |checker| {
        Some(checker.check_stmt_list(roots))
    })
}

pub(crate) fn check_host_snippet_expr(
    stage: &mut TypedStage,
    unit: &TranslationUnit,
    root: ExprId,
    expected_ty: TypeId,
    env: &Environment,
    limits: &Limits,
    host: HostSnippetContext<'_>,
    diags: &mut DiagnosticBag,
) -> Option<HostSnippetExpr> {
    with_host_session(stage, unit, env, limits, host, diags, |checker| {
        let value = checker.check_expr(root);
        if checker.diags.has_errors() {
            return None;
        }
        let value = checker.coerce_to(value, expected_ty, unit.exprs.get(root).span);
        let mut statements = Vec::new();
        let value = checker.hoist_value_expr(value, &mut statements, 0);
        Some(HostSnippetExpr { statements, value })
    })
}

fn with_host_session<T>(
    stage: &mut TypedStage,
    unit: &TranslationUnit,
    env: &Environment,
    limits: &Limits,
    host: HostSnippetContext<'_>,
    diags: &mut DiagnosticBag,
    check: impl FnOnce(&mut StageChecker<'_, '_>) -> Option<T>,
) -> Option<T> {
    let global_count = stage.globals.len();
    let function_count = stage.functions.len();
    let mut checker = StageChecker::new_host(stage, unit, env, limits, host, diags);
    let result = check(&mut checker);
    if !checker.diags.has_errors() && result.is_some() {
        return result;
    }
    checker.stage.globals.truncate(global_count);
    // Retain scratch IDs while detaching any published roots of a failed hook.
    let sigs = &mut checker.stage.symbols.func_sigs;
    for (_, func) in checker.stage.functions.iter_mut().skip(function_count) {
        func.body.clear();
        func.reachable = false;
        sigs.get_mut(func.sig).has_body = false;
    }
    None
}

impl<'a, 'host> StageChecker<'a, 'host> {
    fn new_host(
        stage: &'a mut TypedStage,
        unit: &'a TranslationUnit,
        env: &'a Environment,
        limits: &'a Limits,
        host: HostSnippetContext<'host>,
        diags: &'a mut DiagnosticBag,
    ) -> Self {
        let mut checker = Self::new(stage, unit, None, env, limits, diags);
        checker.host = Some(host);
        checker.sig_to_func = checker
            .stage
            .functions
            .iter()
            .filter(|(_, func)| checker.stage.symbols.func_sigs.get(func.sig).has_body)
            .map(|(id, func)| (func.sig, id))
            .collect();
        checker.push_scope();
        checker.current_ret_ty = Some(checker.ty_void);
        checker
    }

    fn new(
        stage: &'a mut TypedStage,
        unit: &'a TranslationUnit,
        preprocessed: Option<&'a PreprocessedStage>,
        env: &'a Environment,
        limits: &'a Limits,
        diags: &'a mut DiagnosticBag,
    ) -> Self {
        let ty_void = stage.types.intern(Type::Void);
        let ty_bool = stage.types.scalar(ScalarTy::Bool);
        let ty_i32 = stage.types.scalar(ScalarTy::I32);
        let ty_u32 = stage.types.scalar(ScalarTy::U32);
        let ty_f32 = stage.types.scalar(ScalarTy::F32);
        let ty_f64 = stage.types.scalar(ScalarTy::F64);
        let global_scope = if stage.symbols.scopes.is_empty() {
            stage.symbols.scopes.alloc(Scope::default())
        } else {
            ScopeId::from_raw(0)
        };

        Self {
            unit,
            preprocessed,
            stage,
            host: None,
            env,
            limits,
            diags,
            global_scope,
            current_scope: global_scope,
            anon_struct_counter: 0,
            hoist_temp_counter: 0,
            out_call_args: BTreeMap::new(),
            builtin_var_symbols: BTreeMap::new(),
            builtin_members: BTreeMap::new(),
            builtin_redeclarations: BTreeSet::new(),
            builtin_instance_uses: BTreeMap::new(),
            omitted_builtin_members: BTreeSet::new(),
            pending_builtin_instance_sizes: BTreeMap::new(),
            pending_builtin_indices: Vec::new(),
            fragment_output_writes: BTreeMap::new(),
            builtin_var_writable: BTreeMap::new(),
            const_params: BTreeSet::new(),
            readonly_locals: BTreeSet::new(),
            degraded_consts: BTreeSet::new(),
            current_func: None,
            deferred_func_diags: BTreeMap::new(),
            sig_to_func: BTreeMap::new(),
            global_layout_rule_uniform: LayoutRule::Std140,
            global_layout_rule_buffer: LayoutRule::Std430,
            source_layout_uniform: LayoutRule::Shared,
            source_layout_buffer: LayoutRule::Shared,
            global_row_major_uniform: false,
            global_row_major_buffer: false,
            geom_in_prim: None,
            geom_out_prim: None,
            geom_max_vertices: None,
            geom_invocations: None,
            geom_layout_span: None,
            tess_eval_prim: None,
            tess_eval_spacing: None,
            tess_eval_order: None,
            tess_eval_point_mode: false,
            tess_eval_layout_span: None,
            current_ret_ty: None,
            loop_depth: 0,
            switch_depth: 0,
            depth: 0,
            ty_void,
            ty_bool,
            ty_i32,
            ty_u32,
            ty_f32,
            ty_f64,
        }
    }

    pub(super) fn source_map(&self) -> Option<&'a crate::span::SourceMap> {
        self.preprocessed.map(|pp| &pp.source_map)
    }

    pub(super) fn builtin_context(&self, span: Span) -> BuiltinContext<'a> {
        let hosted = self.host.is_some();
        BuiltinContext {
            stage: self.stage.stage,
            version: self.stage.version,
            extensions: &self.unit.extensions,
            span,
            glsl_limits: &self.env.glsl_limits,
            gl_in_extent: match self.stage.stage {
                StageKind::Geometry => self
                    .geom_in_prim
                    .or(self.stage.geometry_layout.map(|layout| layout.input_prim))
                    .map(GeomInputPrim::vertex_count),
                StageKind::TessControl | StageKind::TessEvaluation => {
                    u32::try_from(self.env.glsl_limits.max_patch_vertices).ok()
                }
                _ => None,
            },
            gl_out_extent: self.stage.tess_control_layout.map(|layout| layout.vertices),
            force_compatibility_builtins: self.env.dialect.force_compatibility_builtins,
            allow_compute_compatibility_state: hosted
                || self.env.dialect.allow_compute_compatibility_state,
            allow_undeclared_extension_builtins: hosted
                || self.env.dialect.allow_undeclared_extension_builtins,
            allow_non_fragment_texture_bias: hosted
                || self.env.dialect.allow_non_fragment_texture_bias,
        }
    }

    pub(super) fn warn_leniency(
        &mut self,
        rule: DialectLeniency,
        span: Span,
        message: impl Into<String>,
    ) {
        if self.host.is_none() && !span.is_synthetic() {
            self.diags
                .warn_leniency(rule, self.stage.stage, self.source_map(), span, message);
        }
    }

    pub(super) fn check_leniency(
        &mut self,
        allowed: bool,
        rule: DialectLeniency,
        code: DiagCode,
        span: Span,
        error: impl Into<String>,
        warning: impl Into<String>,
    ) -> bool {
        if self.host.is_some() {
            return true;
        }
        if allowed {
            self.warn_leniency(rule, span, warning);
        } else {
            self.emit_error(code, span, error);
        }
        allowed
    }

    pub(super) fn check_builtin_availability(
        &mut self,
        name: &str,
        span: Span,
        availability: &[BuiltinAvailability],
    ) -> bool {
        if self.host.is_some() {
            return true;
        }
        if let Some(denial) = availability.iter().find(|item| !item.allowed) {
            let (code, error) = match denial.restriction {
                BuiltinRestriction::ForcedCompatibility => (
                    DiagCode::UnsupportedFeature,
                    format!("{name} requires the compatibility profile"),
                ),
                BuiltinRestriction::ComputeCompatibilityState => (
                    DiagCode::UnsupportedFeature,
                    format!("{name} is unavailable in compute shaders"),
                ),
                BuiltinRestriction::Extension(extension)
                | BuiltinRestriction::WarnExtension(extension) => (
                    DiagCode::UnsupportedExtension,
                    format!("{name} requires an active #extension {extension} directive"),
                ),
                BuiltinRestriction::NonFragmentBias => (
                    DiagCode::NoMatchingOverload,
                    "texture bias is available only in fragment shaders".to_owned(),
                ),
            };
            self.emit_error(code, span, error);
            return false;
        }
        for item in availability {
            let (rule, warning) = match item.restriction {
                BuiltinRestriction::ForcedCompatibility => (
                    DialectLeniency::ForcedCompatibilityBuiltin,
                    format!("using compatibility built-in {name} outside its GLSL profile"),
                ),
                BuiltinRestriction::ComputeCompatibilityState => (
                    DialectLeniency::ComputeCompatibilityState,
                    format!("using compatibility uniform {name} in a compute shader"),
                ),
                BuiltinRestriction::Extension(extension) => (
                    DialectLeniency::UndeclaredExtensionBuiltin,
                    format!("using {name} without enabling {extension}"),
                ),
                BuiltinRestriction::WarnExtension(extension) => {
                    self.diags.push(Diagnostic::new(
                        Severity::Warning,
                        DiagCode::UnsupportedExtension,
                        Some(self.stage.stage),
                        self.source_map(),
                        Some(span),
                        format!("using {name} with #extension {extension} : warn"),
                    ));
                    continue;
                }
                BuiltinRestriction::NonFragmentBias => (
                    DialectLeniency::NonFragmentTextureBias,
                    "accepting a texture bias argument outside a fragment shader".to_owned(),
                ),
            };
            self.warn_leniency(rule, span, warning);
        }
        true
    }

    pub(super) fn emit_error(&mut self, code: DiagCode, span: Span, msg: impl Into<String>) {
        let source_map = self.source_map();
        self.diags
            .error(code, Some(self.stage.stage), source_map, Some(span), msg);
    }

    pub(super) fn report_unavailable_stage_builtin(
        &mut self,
        span: Span,
        message: impl Into<String>,
    ) {
        if self
            .env
            .dialect
            .allow_wrong_stage_builtin_in_unreachable_functions
        {
            self.defer_or_emit_error(DiagCode::UndeclaredIdentifier, span, message);
        } else {
            self.emit_error(DiagCode::UndeclaredIdentifier, span, message);
        }
    }

    pub(super) fn defer_or_emit_error(
        &mut self,
        code: DiagCode,
        span: Span,
        msg: impl Into<String>,
    ) {
        let diag = Diagnostic::new(
            Severity::Error,
            code,
            Some(self.stage.stage),
            self.source_map(),
            Some(span),
            msg,
        );
        if let Some(fid) = self.current_func {
            self.deferred_func_diags.entry(fid).or_default().push(diag);
        } else {
            self.diags.push(diag);
        }
    }

    pub(super) fn push_scope(&mut self) -> ScopeId {
        let prev = self.current_scope;
        let next = self.stage.symbols.scopes.alloc(Scope {
            parent: Some(prev),
            values: BTreeMap::new(),
            types: BTreeMap::new(),
            functions: BTreeMap::new(),
        });
        self.current_scope = next;
        prev
    }

    pub(super) fn pop_scope(&mut self, prev: ScopeId) {
        self.current_scope = prev;
    }

    pub(super) fn lookup_value(&self, name: &str) -> Option<SymbolId> {
        let mut cursor = Some(self.current_scope);
        while let Some(scope_id) = cursor {
            let scope = self.stage.symbols.scopes.get(scope_id);
            if let Some(&sym) = scope.values.get(name)
                && (self.host.is_none()
                    || scope_id != self.global_scope
                    || matches!(
                        self.stage.symbols.symbols.get(sym).kind,
                        SymbolKind::Const(_)
                    ))
            {
                return Some(sym);
            }
            cursor = scope.parent;
        }
        None
    }

    pub(super) fn lookup_type(&self, name: &str) -> Option<TypeId> {
        let mut cursor = Some(self.current_scope);
        while let Some(scope_id) = cursor {
            let scope = self.stage.symbols.scopes.get(scope_id);
            if let Some(&ty) = scope.types.get(name) {
                return Some(ty);
            }
            cursor = scope.parent;
        }
        None
    }

    pub(super) fn lookup_functions(&self, name: &str) -> Vec<FuncSigId> {
        self.stage
            .symbols
            .scopes
            .get(self.global_scope)
            .functions
            .get(name)
            .cloned()
            .unwrap_or_default()
    }

    pub(super) fn alloc_expr(&mut self, kind: HirExprKind, ty: TypeId, span: Span) -> HirExprId {
        self.stage.exprs.alloc(HirExpr { kind, ty, span })
    }

    pub(super) fn alloc_stmt(&mut self, kind: HirStmtKind, span: Span) -> HirStmtId {
        self.stage.stmts.alloc(HirStmt { kind, span })
    }

    pub(super) fn error_expr(&mut self, span: Span) -> HirExprId {
        self.alloc_expr(HirExprKind::ZeroValue, self.ty_f32, span)
    }

    fn with_const_eval<R>(
        &mut self,
        f: impl FnOnce(&ConstEvalCtx<'_>, &mut DiagnosticBag) -> R,
    ) -> R {
        let ctx = ConstEvalCtx {
            types: &self.stage.types,
            symbols: &self.stage.symbols,
            exprs: &self.stage.exprs,
            limits: self.limits,
            allow_non_finite_fallback: self.env.dialect.allow_non_finite_const_fallback,
            source_map: self.source_map(),
            stage: self.stage.stage,
            compute_layout: self.stage.compute_layout,
        };
        f(&ctx, self.diags)
    }

    pub(super) fn eval_const_hir(&mut self, expr: HirExprId) -> Option<ConstValue> {
        self.with_const_eval(|ctx, diags| eval_hir_const(expr, ctx, diags))
    }

    pub(super) fn eval_const_hir_speculative(&self, expr: HirExprId) -> Option<ConstValue> {
        let ctx = ConstEvalCtx {
            types: &self.stage.types,
            symbols: &self.stage.symbols,
            exprs: &self.stage.exprs,
            limits: self.limits,
            allow_non_finite_fallback: true,
            source_map: self.source_map(),
            stage: self.stage.stage,
            compute_layout: self.stage.compute_layout,
        };
        let mut scratch = DiagnosticBag::new(4);
        eval_hir_const(expr, &ctx, &mut scratch)
    }

    pub(super) fn eval_const_u32_hir(&mut self, expr: HirExprId) -> Option<u32> {
        self.with_const_eval(|ctx, diags| eval_hir_const_u32(expr, ctx, diags))
    }

    pub(super) fn error_count(&self) -> usize {
        self.diags
            .as_slice()
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count()
    }

    pub(super) fn is_syntactically_const_hir(&self, expr_id: HirExprId) -> bool {
        self.is_syntactically_const_inner(expr_id, 0)
    }

    fn is_syntactically_const_inner(&self, expr_id: HirExprId, depth: usize) -> bool {
        if depth > self.limits.max_parse_depth {
            return false;
        }
        let kind = &self.stage.exprs.get(expr_id).kind;
        match kind {
            HirExprKind::Const(_) | HirExprKind::ZeroValue => true,
            // WARN(spec-reading): gl_WorkGroupSize is a constant expression only after layout(local_size_*) in is declared, GLSL 4.60 §7.1
            HirExprKind::Symbol(sym_id) => {
                let sym = self.stage.symbols.symbols.get(*sym_id);
                matches!(sym.kind, SymbolKind::Const(_))
                    || (matches!(sym.kind, SymbolKind::Builtin(BuiltinVar::WorkGroupSize))
                        && self.stage.compute_layout.is_some())
                    || sym.const_init.is_some()
                    || self.degraded_consts.contains(sym_id)
            }
            HirExprKind::Unary {
                op:
                    crate::ast::UnaryOp::PreInc
                    | crate::ast::UnaryOp::PreDec
                    | crate::ast::UnaryOp::PostInc
                    | crate::ast::UnaryOp::PostDec,
                ..
            } => false,
            HirExprKind::Call {
                target: CallTarget::User(_),
                ..
            }
            | HirExprKind::Assign { .. }
            | HirExprKind::RuntimeArrayLength { .. }
            | HirExprKind::SampleImage { .. }
            | HirExprKind::LoadImage { .. }
            | HirExprKind::ImageAtomic { .. }
            | HirExprKind::ImageQuery { .. } => false,
            HirExprKind::Coerce { .. }
            | HirExprKind::Unary {
                op:
                    crate::ast::UnaryOp::Plus
                    | crate::ast::UnaryOp::Neg
                    | crate::ast::UnaryOp::Not
                    | crate::ast::UnaryOp::BitNot,
                ..
            }
            | HirExprKind::Binary { .. }
            | HirExprKind::Ternary { .. }
            | HirExprKind::Call {
                target: CallTarget::Builtin(_) | CallTarget::TypeCtor(_),
                ..
            }
            | HirExprKind::Index { .. }
            | HirExprKind::Field { .. }
            | HirExprKind::Swizzle { .. }
            | HirExprKind::Compose { .. }
            | HirExprKind::Sequence(_) => {
                let mut all_const = true;
                crate::hir_walk::for_each_expr_child(kind, &mut |child| {
                    if all_const && !self.is_syntactically_const_inner(child, depth + 1) {
                        all_const = false;
                    }
                });
                all_const
            }
        }
    }

    fn references_degraded_const(&self, expr_id: HirExprId, depth: usize) -> bool {
        if depth > self.limits.max_parse_depth {
            return false;
        }
        let kind = &self.stage.exprs.get(expr_id).kind;
        match kind {
            HirExprKind::Const(_)
            | HirExprKind::ZeroValue
            | HirExprKind::SampleImage { .. }
            | HirExprKind::LoadImage { .. }
            | HirExprKind::ImageQuery { .. } => false,
            HirExprKind::Symbol(sym_id) => self.degraded_consts.contains(sym_id),
            _ => {
                let mut found = false;
                crate::hir_walk::for_each_expr_child(kind, &mut |child| {
                    if !found && self.references_degraded_const(child, depth + 1) {
                        found = true;
                    }
                });
                found
            }
        }
    }

    fn eval_array_dim_for_types(&mut self, expr_id: ExprId, span: Span) -> Result<Option<u32>, ()> {
        let before = self.diags.as_slice().len();
        let hir_id = self.check_expr(expr_id);
        let ty = self.stage.exprs.get(hir_id).ty;
        if !matches!(
            self.stage.types.get(ty),
            Type::Scalar(ScalarTy::I32 | ScalarTy::U32)
        ) {
            if self.diags.as_slice().len() == before {
                self.emit_error(
                    DiagCode::InvalidArraySize,
                    span,
                    "array size must be an integer constant expression",
                );
            }
            return Err(());
        }
        let val = match self.host.as_ref() {
            Some(host) => (host.eval_array_dim)(self.stage, hir_id, self.limits, self.diags),
            None => self.eval_const_u32_hir(hir_id),
        };
        if val.is_none() && self.diags.as_slice().len() > before {
            return Err(());
        }
        Ok(val)
    }

    pub(super) fn resolve_type(
        &mut self,
        spec_id: TypeSpecId,
        extra_dims: &[ArrayDim],
        qualifiers: Option<&TypeQualifiers>,
    ) -> Option<TypeId> {
        let dim_exprs = match collect_type_dim_exprs(
            self.unit,
            spec_id,
            extra_dims,
            self.limits.max_type_depth,
        ) {
            Ok(dims) => dims,
            Err(span) => {
                self.emit_error(
                    DiagCode::TypeDepthExceeded,
                    span,
                    "type nesting exceeds maximum depth",
                );
                return None;
            }
        };
        // Pre-evaluate array dimension expressions to avoid conflicting borrows inside resolve_type_spec.
        let mut evaluated: BTreeMap<ExprId, Option<u32>> = BTreeMap::new();
        let mut had_dim_error = false;
        for (expr_id, span) in dim_exprs {
            if let std::collections::btree_map::Entry::Vacant(slot) = evaluated.entry(expr_id) {
                match self.eval_array_dim_for_types(expr_id, span) {
                    Ok(val) => {
                        slot.insert(val);
                    }
                    Err(()) => {
                        had_dim_error = true;
                        slot.insert(None);
                    }
                }
            }
        }
        if had_dim_error {
            return None;
        }

        let source_map = self.source_map();
        let ty = resolve_type_spec(
            spec_id,
            extra_dims,
            self.unit,
            &mut self.stage.types,
            &self.stage.symbols,
            self.current_scope,
            &mut |expr_id| evaluated.get(&expr_id).copied().flatten(),
            &mut self.anon_struct_counter,
            self.limits,
            source_map,
            self.stage.stage,
            self.diags,
        )?;

        self.register_struct_from_spec(spec_id, ty);
        let ty = if let Some(q) = qualifiers {
            self.apply_image_qualifiers(ty, q)
        } else {
            ty
        };
        Some(ty)
    }

    fn register_struct_from_spec(&mut self, spec_id: TypeSpecId, resolved_ty: TypeId) {
        let named = match &self.unit.type_specs.get(spec_id).kind {
            TypeSpecKind::Struct(s) => s.name.as_ref().map(|n| (n.clone(), s.span)),
            _ => None,
        };
        if let Some((name, span)) = named {
            let mut inner = resolved_ty;
            while let Some(elem) = self.stage.types.get(inner).elem_ty() {
                inner = elem;
            }
            if self
                .stage
                .symbols
                .scopes
                .get(self.current_scope)
                .types
                .contains_key(&name)
            {
                self.emit_error(
                    DiagCode::RedeclaredIdentifier,
                    span,
                    format!("struct `{name}` is already declared in this scope"),
                );
            } else {
                self.stage
                    .symbols
                    .scopes
                    .get_mut(self.current_scope)
                    .types
                    .insert(name, inner);
            }
        }
    }

    // WARN(spec-reading): validates declarator array sizes via sema::types::apply_array_dims rejecting void, zero, and inner unsized dims, GLSL 4.60 §4.1.9
    pub(super) fn apply_array_dims(
        &mut self,
        base_ty: TypeId,
        dims: &[ArrayDim],
        allow_unsized_outer: bool,
        span: Span,
    ) -> TypeId {
        if dims.is_empty() {
            return base_ty;
        }
        let mut evaluated: BTreeMap<ExprId, Option<u32>> = BTreeMap::new();
        for (i, dim) in dims.iter().enumerate() {
            let Some(expr_id) = dim.size else {
                if i == 0 && allow_unsized_outer {
                    continue;
                }
                break;
            };
            let Ok(val) = self.eval_array_dim_for_types(expr_id, dim.span) else {
                return base_ty;
            };
            evaluated.insert(expr_id, val);
        }
        let source_map = self.source_map();
        apply_array_dims(
            base_ty,
            dims,
            allow_unsized_outer,
            span,
            &mut self.stage.types,
            &mut |expr_id| evaluated.get(&expr_id).copied().flatten(),
            self.limits,
            source_map,
            self.stage.stage,
            self.diags,
        )
        .unwrap_or(base_ty)
    }

    pub(super) fn apply_image_qualifiers(
        &mut self,
        ty: TypeId,
        qualifiers: &TypeQualifiers,
    ) -> TypeId {
        let mut fmt = None;
        for item in &qualifiers.layout {
            if let Some(parsed) = ImageFormat::parse(&item.name) {
                fmt = Some(parsed);
            }
        }
        let access = match (qualifiers.memory.readonly, qualifiers.memory.writeonly) {
            (true, false) => StorageAccess::READ_ONLY,
            (false, true) => StorageAccess::WRITE_ONLY,
            _ => StorageAccess::READ_WRITE,
        };
        self.rewrite_image_ty(ty, fmt, access)
    }

    fn rewrite_image_ty(
        &mut self,
        ty: TypeId,
        fmt: Option<ImageFormat>,
        access: StorageAccess,
    ) -> TypeId {
        match self.stage.types.get(ty).clone() {
            Type::Image {
                dim,
                arrayed,
                multisampled,
                kind,
                format,
                ..
            } => self.stage.types.intern(Type::Image {
                dim,
                arrayed,
                multisampled,
                kind,
                format: fmt.unwrap_or(format),
                access,
            }),
            Type::Array { elem, size, stride } => {
                let new_elem = self.rewrite_image_ty(elem, fmt, access);
                if new_elem == elem {
                    ty
                } else {
                    self.stage.types.intern(Type::Array {
                        elem: new_elem,
                        size,
                        stride,
                    })
                }
            }
            _ => ty,
        }
    }

    fn eval_layout_u32(&mut self, item: &LayoutItem, overflow_code: DiagCode) -> Option<u32> {
        let Some(expr_id) = item.value else {
            self.emit_error(
                DiagCode::InvalidLayoutQualifier,
                item.span,
                format!("layout qualifier `{}` requires a value", item.name),
            );
            return None;
        };
        let hir_id = self.check_expr(expr_id);
        let ty = self.stage.exprs.get(hir_id).ty;
        if !matches!(
            self.stage.types.get(ty),
            Type::Scalar(ScalarTy::I32 | ScalarTy::U32)
        ) {
            self.emit_error(
                DiagCode::InvalidLayoutQualifier,
                item.span,
                format!(
                    "layout qualifier `{}` requires an integer constant",
                    item.name
                ),
            );
            return None;
        }
        let before = self.diags.as_slice().len();
        if let Some(v) = self.eval_const_u32_hir(hir_id) {
            return Some(v);
        }
        if self.diags.as_slice().len() == before {
            if self.is_syntactically_const_hir(hir_id) {
                self.emit_error(
                    overflow_code,
                    item.span,
                    format!("layout qualifier `{}` value is out of range", item.name),
                );
            } else {
                self.emit_error(
                    DiagCode::NotConstExpr,
                    item.span,
                    format!(
                        "layout qualifier `{}` must be a constant expression",
                        item.name
                    ),
                );
            }
        }
        None
    }

    pub(super) fn parse_var_layout(
        &mut self,
        qualifiers: &TypeQualifiers,
        ty: TypeId,
    ) -> ParsedLayout {
        let mut parsed = ParsedLayout::default();
        let mut loc_span = None;
        let mut comp_span = None;

        for item in &qualifiers.layout {
            match item.name.as_str() {
                "set" => {
                    parsed.binding.set =
                        self.eval_layout_u32(item, DiagCode::InvalidLayoutQualifier);
                }
                "binding" => {
                    parsed.binding.binding =
                        self.eval_layout_u32(item, DiagCode::InvalidLayoutQualifier);
                }
                "location" => {
                    loc_span = Some(item.span);
                    parsed.binding.location =
                        self.eval_layout_u32(item, DiagCode::LocationOverflow);
                }
                "component" => {
                    comp_span = Some(item.span);
                    parsed.binding.component =
                        self.eval_layout_u32(item, DiagCode::ComponentOverflow);
                }
                "index" => {
                    parsed.binding.index =
                        self.eval_layout_u32(item, DiagCode::InvalidLayoutQualifier);
                }
                "offset" => {
                    parsed.binding.offset =
                        self.eval_layout_u32(item, DiagCode::InvalidLayoutQualifier);
                }
                "std140" | "std430" | "shared" | "packed" => {
                    parsed.rule = block_layout_rule(&item.name);
                }
                "row_major" => parsed.row_major = Some(true),
                "column_major" => parsed.row_major = Some(false),
                "push_constant" => parsed.push_constant = true,
                "depth_any" | "depth_greater" | "depth_less" | "depth_unchanged" => {
                    if self.stage.stage != StageKind::Fragment {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            item.span,
                            format!(
                                "layout qualifier `{}` is only valid in fragment shaders",
                                item.name
                            ),
                        );
                    } else {
                        parsed.depth_layout = Some(match item.name.as_str() {
                            "depth_any" => DepthLayout::Any,
                            "depth_greater" => DepthLayout::Greater,
                            "depth_less" => DepthLayout::Less,
                            _ => DepthLayout::Unchanged,
                        });
                    }
                }
                "early_fragment_tests" => {
                    self.emit_error(
                        DiagCode::InvalidLayoutQualifier,
                        item.span,
                        "layout qualifier `early_fragment_tests` is only allowed on an `in` qualifier declaration",
                    );
                }
                "stream" => {
                    if self.stage.stage != StageKind::Geometry
                        || qualifiers.storage != Some(StorageQual::Out)
                    {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            item.span,
                            "layout qualifier `stream` is only allowed on geometry shader `out` declarations",
                        );
                    } else if let Some(v) =
                        self.eval_layout_u32(item, DiagCode::InvalidLayoutQualifier)
                        && v != 0
                    {
                        self.emit_error(
                            DiagCode::UnsupportedFeature,
                            item.span,
                            format!(
                                "geometry shader output stream {v} is not supported (only stream 0 is supported)"
                            ),
                        );
                    }
                }
                "origin_upper_left"
                | "pixel_center_integer"
                | "xfb_buffer"
                | "xfb_offset"
                | "xfb_stride"
                | "align"
                | "constant_id"
                | "input_attachment_index" => {
                    self.emit_error(
                        DiagCode::UnsupportedFeature,
                        item.span,
                        format!("layout qualifier `{}` is not supported", item.name),
                    );
                }
                other => {
                    if let Some(fmt) = ImageFormat::parse(other) {
                        parsed.image_format = Some(fmt);
                    } else {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            item.span,
                            format!("unrecognized layout qualifier `{other}`"),
                        );
                    }
                }
            }
        }

        if let Some(loc) = parsed.binding.location {
            let span = loc_span.unwrap_or(qualifiers.span);
            match type_location_slots(ty, &self.stage.types, 0) {
                Some(slots) => {
                    if slots > 0 && loc.checked_add(slots - 1).is_none() {
                        self.emit_error(
                            DiagCode::LocationOverflow,
                            span,
                            "location qualifier overflows 32-bit range",
                        );
                    }
                }
                None => {
                    self.emit_error(
                        DiagCode::LocationOverflow,
                        span,
                        "interface type exceeds 32-bit location slot count",
                    );
                }
            }
        }

        if let Some(comp) = parsed.binding.component {
            let span = comp_span.unwrap_or(qualifiers.span);
            let width = component_width(ty, &self.stage.types);
            if comp >= 4 || comp.checked_add(width).is_none_or(|end| end > 4) {
                self.emit_error(
                    DiagCode::ComponentOverflow,
                    span,
                    "component qualifier exceeds 4-component location width",
                );
            }
        }

        parsed
    }

    fn check_unit(&mut self) {
        let unit = self.unit;
        for &decl_id in &unit.decls {
            self.check_top_level_decl(decl_id);
        }
        if self.stage.entry.is_none() {
            self.emit_error(
                DiagCode::MissingEntryPoint,
                Span::SYNTHETIC,
                "shader stage is missing a `void main()` entry point",
            );
        }
    }

    fn check_top_level_decl(&mut self, decl_id: DeclId) {
        let decl = self.unit.decl_arena.get(decl_id).clone();
        match decl.kind {
            DeclKind::Empty => {}
            DeclKind::PrecisionDefault { ty, .. } => self.check_precision_default(ty),
            DeclKind::QualifierOnly { qualifiers, names } => {
                self.check_qualifier_only(&qualifiers, &names, decl.span);
            }
            DeclKind::Var {
                qualifiers,
                ty,
                declarators,
            } => {
                self.check_global_var_decl(&qualifiers, ty, &declarators);
            }
            DeclKind::InterfaceBlock(block) => {
                self.check_interface_block(&block);
            }
            DeclKind::FunctionProto {
                ret_ty,
                name,
                params,
                ..
            } => {
                let _ = self.register_function_sig(ret_ty, &name, &params, false, decl.span);
            }
            DeclKind::FunctionDef {
                ret_ty,
                name,
                params,
                body,
                ..
            } => {
                self.check_function_def(ret_ty, &name, &params, &body, decl.span);
            }
        }
    }

    fn check_precision_default(&mut self, spec: TypeSpecId) {
        if let Some(ty) = self.resolve_type(spec, &[], None)
            && self.stage.version.number == 460
            && self.stage.version.profile != crate::stage::Profile::Es
            // WARN(spec-reading): only int, float and opaque types establish a default precision in desktop GLSL 4.60 §4.7.4.
            && !matches!(
                self.stage.types.get(ty),
                Type::Scalar(ScalarTy::I32 | ScalarTy::F32)
                    | Type::CombinedSampler { .. }
                    | Type::Texture { .. }
                    | Type::SamplerObject { .. }
                    | Type::Image { .. }
                    | Type::Atomic(_)
            )
        {
            self.check_leniency(
                self.env.dialect.allow_loose_declaration_syntax,
                DialectLeniency::LooseDeclarationSyntax,
                DiagCode::InvalidLayoutQualifier,
                self.unit.type_specs.get(spec).span,
                "invalid type for a default precision declaration",
                "accepting non-standard declaration syntax (invalid default precision type)",
            );
        }
    }

    fn check_qualifier_only(
        &mut self,
        qualifiers: &TypeQualifiers,
        names: &[String],
        decl_span: Span,
    ) {
        if !names.is_empty() {
            // WARN(spec-reading): a name-only declaration cannot change a variable's precision after its declaration, GLSL 4.60 §4.7.3.
            if self.stage.version.number == 460
                && self.stage.version.profile != crate::stage::Profile::Es
                && qualifiers.precision.is_some()
                && !self.check_leniency(
                    self.env.dialect.allow_loose_declaration_syntax,
                    DialectLeniency::LooseDeclarationSyntax,
                    DiagCode::UnexpectedToken,
                    qualifiers.span,
                    "invalid qualifier before a name-only declaration",
                    "accepting non-standard declaration syntax (precision on a name-only declaration)",
                )
            {
                return;
            }
            for name in names {
                if let Some(sym_id) = self.lookup_value(name) {
                    let sym = self.stage.symbols.symbols.get_mut(sym_id);
                    if qualifiers.invariant {
                        sym.invariant = true;
                    }
                    if qualifiers.precise {
                        sym.precise = true;
                    }
                } else {
                    let ctx = self.builtin_context(decl_span);
                    if let Some(info) = lookup_builtin_var(name, &ctx, &mut self.stage.types) {
                        if !self.check_builtin_availability(name, decl_span, &info.availability) {
                            continue;
                        }
                        let sym_id = self.intern_builtin_var(info);
                        let sym = self.stage.symbols.symbols.get_mut(sym_id);
                        if qualifiers.invariant {
                            sym.invariant = true;
                        }
                        if qualifiers.precise {
                            sym.precise = true;
                        }
                    } else {
                        self.emit_error(
                            DiagCode::UndeclaredIdentifier,
                            decl_span,
                            format!("undeclared identifier `{name}` in qualifier declaration"),
                        );
                    }
                }
            }
            return;
        }

        let storage = qualifiers.storage;
        let mut local_size = self
            .stage
            .compute_layout
            .map(|c| c.local_size)
            .unwrap_or([1, 1, 1]);
        let mut saw_local_size = false;

        for item in &qualifiers.layout {
            match item.name.as_str() {
                "std140" | "std430" | "shared" | "packed" => {
                    let rule = block_layout_rule(&item.name).expect("matched layout rule");
                    if storage == Some(StorageQual::Buffer) {
                        self.global_layout_rule_buffer = rule;
                        self.source_layout_buffer = rule;
                    } else {
                        self.global_layout_rule_uniform = rule;
                        self.source_layout_uniform = rule;
                    }
                }
                "row_major" => match storage {
                    Some(StorageQual::Buffer) => self.global_row_major_buffer = true,
                    _ => self.global_row_major_uniform = true,
                },
                "column_major" => match storage {
                    Some(StorageQual::Buffer) => self.global_row_major_buffer = false,
                    _ => self.global_row_major_uniform = false,
                },
                "early_fragment_tests" => {
                    if self.stage.stage != StageKind::Fragment {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            item.span,
                            "layout qualifier `early_fragment_tests` is only valid in fragment shaders",
                        );
                    } else {
                        self.stage.early_fragment_tests = true;
                    }
                }
                "depth_any" | "depth_greater" | "depth_less" | "depth_unchanged" => {
                    if self.stage.stage != StageKind::Fragment {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            item.span,
                            format!(
                                "layout qualifier `{}` is only valid in fragment shaders",
                                item.name
                            ),
                        );
                    } else {
                        self.stage.depth_layout = Some(match item.name.as_str() {
                            "depth_any" => DepthLayout::Any,
                            "depth_greater" => DepthLayout::Greater,
                            "depth_less" => DepthLayout::Less,
                            _ => DepthLayout::Unchanged,
                        });
                    }
                }
                "local_size_x" => {
                    if self.stage.stage != StageKind::Compute {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            item.span,
                            "layout qualifier `local_size_x` is only valid in compute shaders",
                        );
                    } else if let Some(v) =
                        self.eval_layout_u32(item, DiagCode::WorkgroupLimitExceeded)
                    {
                        if v == 0 {
                            self.emit_error(
                                DiagCode::InvalidLayoutQualifier,
                                item.span,
                                "local_size_x must be >= 1",
                            );
                        } else {
                            local_size[0] = v;
                            saw_local_size = true;
                        }
                    }
                }
                "local_size_y" => {
                    if self.stage.stage != StageKind::Compute {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            item.span,
                            "layout qualifier `local_size_y` is only valid in compute shaders",
                        );
                    } else if let Some(v) =
                        self.eval_layout_u32(item, DiagCode::WorkgroupLimitExceeded)
                    {
                        if v == 0 {
                            self.emit_error(
                                DiagCode::InvalidLayoutQualifier,
                                item.span,
                                "local_size_y must be >= 1",
                            );
                        } else {
                            local_size[1] = v;
                            saw_local_size = true;
                        }
                    }
                }
                "local_size_z" => {
                    if self.stage.stage != StageKind::Compute {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            item.span,
                            "layout qualifier `local_size_z` is only valid in compute shaders",
                        );
                    } else if let Some(v) =
                        self.eval_layout_u32(item, DiagCode::WorkgroupLimitExceeded)
                    {
                        if v == 0 {
                            self.emit_error(
                                DiagCode::InvalidLayoutQualifier,
                                item.span,
                                "local_size_z must be >= 1",
                            );
                        } else {
                            local_size[2] = v;
                            saw_local_size = true;
                        }
                    }
                }
                "points" => match (self.stage.stage, storage) {
                    (StageKind::Geometry, Some(StorageQual::Out)) => {
                        self.geom_out_prim = Some(GeomOutputPrim::Points);
                        self.geom_layout_span.get_or_insert(item.span);
                    }
                    (StageKind::Geometry, _) => {
                        self.geom_in_prim = Some(GeomInputPrim::Points);
                        self.geom_layout_span.get_or_insert(item.span);
                    }
                    _ => {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            item.span,
                            "layout qualifier `points` is only valid in geometry shaders",
                        );
                    }
                },
                "lines" | "lines_adjacency" | "triangles_adjacency" => {
                    if self.stage.stage != StageKind::Geometry {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            item.span,
                            format!(
                                "layout qualifier `{}` is only valid in geometry shaders",
                                item.name
                            ),
                        );
                    } else {
                        self.geom_in_prim = Some(match item.name.as_str() {
                            "lines" => GeomInputPrim::Lines,
                            "lines_adjacency" => GeomInputPrim::LinesAdjacency,
                            _ => GeomInputPrim::TrianglesAdjacency,
                        });
                        self.geom_layout_span.get_or_insert(item.span);
                    }
                }
                "triangles" => match self.stage.stage {
                    StageKind::TessEvaluation => {
                        self.tess_eval_prim = Some(TessPrim::Triangles);
                        self.tess_eval_layout_span.get_or_insert(item.span);
                    }
                    StageKind::Geometry => {
                        self.geom_in_prim = Some(GeomInputPrim::Triangles);
                        self.geom_layout_span.get_or_insert(item.span);
                    }
                    _ => {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            item.span,
                            "layout qualifier `triangles` is only valid in geometry or tessellation evaluation shaders",
                        );
                    }
                },
                "line_strip" | "triangle_strip" => {
                    if self.stage.stage != StageKind::Geometry {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            item.span,
                            format!(
                                "layout qualifier `{}` is only valid in geometry shaders",
                                item.name
                            ),
                        );
                    } else {
                        self.geom_out_prim = Some(if item.name == "line_strip" {
                            GeomOutputPrim::LineStrip
                        } else {
                            GeomOutputPrim::TriangleStrip
                        });
                        self.geom_layout_span.get_or_insert(item.span);
                    }
                }
                "max_vertices" => {
                    if self.stage.stage != StageKind::Geometry {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            item.span,
                            "layout qualifier `max_vertices` is only valid in geometry shaders",
                        );
                    } else if let Some(v) =
                        self.eval_layout_u32(item, DiagCode::GeometryLimitExceeded)
                    {
                        self.geom_max_vertices = Some(v);
                        self.geom_layout_span.get_or_insert(item.span);
                    }
                }
                "invocations" => {
                    if self.stage.stage != StageKind::Geometry {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            item.span,
                            "layout qualifier `invocations` is only valid in geometry shaders",
                        );
                    } else if let Some(v) =
                        self.eval_layout_u32(item, DiagCode::GeometryLimitExceeded)
                    {
                        if v == 0 {
                            self.emit_error(
                                DiagCode::InvalidLayoutQualifier,
                                item.span,
                                "invocations must be >= 1",
                            );
                        } else {
                            self.geom_invocations = Some(v);
                            self.geom_layout_span.get_or_insert(item.span);
                        }
                    }
                }
                "vertices" => {
                    if self.stage.stage != StageKind::TessControl
                        || storage != Some(StorageQual::Out)
                    {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            item.span,
                            "layout qualifier `vertices` is only valid on tessellation control output",
                        );
                    } else if let Some(v) =
                        self.eval_layout_u32(item, DiagCode::InvalidLayoutQualifier)
                    {
                        if v == 0 {
                            self.emit_error(
                                DiagCode::InvalidLayoutQualifier,
                                item.span,
                                "tessellation vertices must be >= 1",
                            );
                        } else if i64::from(v) > i64::from(self.env.glsl_limits.max_patch_vertices)
                        {
                            self.emit_error(
                                DiagCode::InvalidLayoutQualifier,
                                item.span,
                                "tessellation vertices exceed gl_MaxPatchVertices",
                            );
                        } else {
                            self.stage.tess_control_layout =
                                Some(TessControlLayout { vertices: v });
                        }
                    }
                }
                "quads"
                | "isolines"
                | "equal_spacing"
                | "fractional_even_spacing"
                | "fractional_odd_spacing"
                | "cw"
                | "ccw"
                | "point_mode" => {
                    if self.stage.stage != StageKind::TessEvaluation {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            item.span,
                            format!(
                                "layout qualifier `{}` is only valid in tessellation evaluation shaders",
                                item.name
                            ),
                        );
                    } else {
                        self.tess_eval_layout_span.get_or_insert(item.span);
                        match item.name.as_str() {
                            "quads" => self.tess_eval_prim = Some(TessPrim::Quads),
                            "isolines" => self.tess_eval_prim = Some(TessPrim::Isolines),
                            "equal_spacing" => self.tess_eval_spacing = Some(TessSpacing::Equal),
                            "fractional_even_spacing" => {
                                self.tess_eval_spacing = Some(TessSpacing::FractionalEven);
                            }
                            "fractional_odd_spacing" => {
                                self.tess_eval_spacing = Some(TessSpacing::FractionalOdd);
                            }
                            "cw" => self.tess_eval_order = Some(TessOrder::Cw),
                            "ccw" => self.tess_eval_order = Some(TessOrder::Ccw),
                            _ => self.tess_eval_point_mode = true,
                        }
                    }
                }
                "stream" => {
                    if self.stage.stage != StageKind::Geometry || storage != Some(StorageQual::Out)
                    {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            item.span,
                            "layout qualifier `stream` is only allowed on geometry shader `out` declarations",
                        );
                    } else if let Some(v) =
                        self.eval_layout_u32(item, DiagCode::InvalidLayoutQualifier)
                        && v != 0
                    {
                        self.emit_error(
                            DiagCode::UnsupportedFeature,
                            item.span,
                            format!(
                                "geometry shader output stream {v} is not supported (only stream 0 is supported)"
                            ),
                        );
                    }
                }
                "origin_upper_left"
                | "pixel_center_integer"
                | "xfb_buffer"
                | "xfb_offset"
                | "xfb_stride"
                | "local_size_x_id"
                | "local_size_y_id"
                | "local_size_z_id" => {
                    self.emit_error(
                        DiagCode::UnsupportedFeature,
                        item.span,
                        format!("layout qualifier `{}` is not supported", item.name),
                    );
                }
                other => {
                    self.emit_error(
                        DiagCode::InvalidLayoutQualifier,
                        item.span,
                        format!("unrecognized layout qualifier `{other}`"),
                    );
                }
            }
        }

        if saw_local_size {
            self.stage.compute_layout = Some(ComputeLayout { local_size });
        }
    }

    pub(super) fn intern_builtin_var(&mut self, info: BuiltinVarInfo) -> SymbolId {
        if let Some(&sym_id) = self.builtin_var_symbols.get(info.name) {
            return sym_id;
        }
        let sym_id = self.stage.symbols.symbols.alloc(Symbol {
            const_init: info.const_value,
            ..Symbol::new(
                info.name,
                info.ty,
                SymbolKind::Builtin(info.var),
                Span::SYNTHETIC,
            )
        });
        self.builtin_var_symbols.insert(info.name, sym_id);
        self.builtin_var_writable.insert(sym_id, info.writable);
        self.stage.globals.push(sym_id);
        sym_id
    }

    fn check_global_var_decl(
        &mut self,
        qualifiers: &TypeQualifiers,
        spec_id: TypeSpecId,
        declarators: &[VarDeclarator],
    ) {
        let Some(base_ty) = self.resolve_type(spec_id, &[], Some(qualifiers)) else {
            return;
        };
        if declarators.is_empty() {
            return;
        }

        if qualifiers.storage == Some(StorageQual::InOut) {
            self.emit_error(
                DiagCode::InvalidLayoutQualifier,
                qualifiers.span,
                "`inout` storage qualifier is only allowed on function parameters",
            );
        } else if qualifiers.storage == Some(StorageQual::Buffer) {
            self.emit_error(
                DiagCode::InvalidLayoutQualifier,
                qualifiers.span,
                "`buffer` storage qualifier is only allowed on interface blocks",
            );
        }

        let is_io_unsized_stage =
            matches!(
                self.stage.stage,
                StageKind::Geometry | StageKind::TessControl | StageKind::TessEvaluation
            ) && matches!(qualifiers.storage, Some(StorageQual::In | StorageQual::Out));

        for decl in declarators {
            let allow_unsized =
                decl.init.is_some() || is_io_unsized_stage || decl.name.starts_with("gl_");
            let mut var_ty = self.apply_array_dims(base_ty, &decl.dims, allow_unsized, decl.span);

            if decl.name.starts_with("gl_") {
                let name_span =
                    Span::new(decl.span.start, decl.span.start + decl.name.len() as u32);
                let ctx = self.builtin_context(name_span);
                if let Some(info) = lookup_builtin_var(&decl.name, &ctx, &mut self.stage.types) {
                    if matches!(info.var, BuiltinVar::Limit(_)) {
                        self.emit_error(
                            DiagCode::RedeclaredIdentifier,
                            name_span,
                            format!("built-in constant {} cannot be redeclared", decl.name),
                        );
                        continue;
                    }
                    if !self.check_builtin_availability(&decl.name, name_span, &info.availability) {
                        continue;
                    }
                    let Some(checked_ty) =
                        self.validate_builtin_type(&decl.name, info.ty, var_ty, name_span)
                    else {
                        continue;
                    };
                    if decl.init.is_some() {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            decl.span,
                            format!(
                                "built-in variable `{}` cannot have an initializer",
                                decl.name
                            ),
                        );
                    }
                    let parsed_layout = self.parse_var_layout(qualifiers, var_ty);
                    if let Some(depth_l) = parsed_layout.depth_layout {
                        self.stage.depth_layout = Some(depth_l);
                    }
                    let sym_id = self.intern_builtin_var(info);
                    if let Some(member) = self.builtin_member_for_symbol(sym_id) {
                        // WARN(spec-reading): a standalone sized redeclaration must still cover any earlier constant indices, GLSL 4.60 §4.1.9.
                        if let Some(uses) = self.builtin_members.get(&member)
                            && let Type::Array {
                                size: ArraySize::Constant(n),
                                ..
                            } = *self.stage.types.get(checked_ty)
                            && (n < uses.inferred_extent
                                || (uses.limit_use.is_some()
                                    && self.builtin_array_cap(&decl.name) != Some(n)))
                        {
                            self.emit_error(
                                DiagCode::InvalidArraySize,
                                name_span,
                                format!("{} extent {n} does not cover an earlier use", decl.name),
                            );
                            continue;
                        }
                        if self.omitted_builtin_members.contains(&member)
                            || !self.builtin_redeclarations.insert(member)
                        {
                            self.emit_error(
                                DiagCode::InvalidLayoutQualifier,
                                name_span,
                                format!("invalid redeclaration of {}", decl.name),
                            );
                            continue;
                        }
                    } else {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            name_span,
                            format!(
                                "{} may only be redeclared through its built-in interface block",
                                decl.name
                            ),
                        );
                        continue;
                    }
                    let sym = self.stage.symbols.symbols.get_mut(sym_id);
                    sym.invariant |= qualifiers.invariant;
                    sym.precise |= qualifiers.precise;
                    sym.ty = checked_ty;
                    sym.span = name_span;
                    continue;
                }
            }

            let mut init_hir = None;
            if let Some(init) = &decl.init {
                let (expr_id, resolved_ty) = self.check_initializer(init, var_ty);
                var_ty = resolved_ty;
                init_hir = Some(expr_id);
            }

            let parsed_layout = self.parse_var_layout(qualifiers, var_ty);
            if let Some(depth_l) = parsed_layout.depth_layout {
                self.stage.depth_layout = Some(depth_l);
            }

            let mut const_init = None;
            let mut hoist_init = None;
            let mut degraded_const = false;
            let mut kind = self.classify_global_kind(qualifiers.storage, var_ty);

            match kind {
                SymbolKind::Const(_) => {
                    if let Some(expr_id) = init_hir {
                        let is_const_shape = self.is_syntactically_const_hir(expr_id);
                        if self.env.dialect.allow_non_finite_const_fallback
                            && is_const_shape
                            && self.references_degraded_const(expr_id, 0)
                        {
                            // Cascade runtime fallback to consts depending on a degraded non-finite const.
                            kind = SymbolKind::GlobalPrivate;
                            hoist_init = Some(expr_id);
                            degraded_const = true;
                        } else {
                            let errors_before = self.error_count();
                            if let Some(val) = self.eval_const_hir(expr_id) {
                                kind = SymbolKind::Const(val.clone());
                                const_init = Some(val);
                            } else if self.env.dialect.allow_non_finite_const_fallback
                                && is_const_shape
                                && self.error_count() == errors_before
                            {
                                // Degrade non-finite global const to runtime init when fallback policy allows.
                                kind = SymbolKind::GlobalPrivate;
                                hoist_init = Some(expr_id);
                                degraded_const = true;
                            } else if self.error_count() == errors_before {
                                self.emit_error(
                                    DiagCode::NotConstExpr,
                                    decl.span,
                                    format!(
                                        "const `{}` requires a constant initializer",
                                        decl.name
                                    ),
                                );
                                kind = SymbolKind::GlobalPrivate;
                                hoist_init = Some(expr_id);
                            }
                        }
                    } else {
                        self.emit_error(
                            DiagCode::NotConstExpr,
                            decl.span,
                            format!("const `{}` must have an initializer", decl.name),
                        );
                    }
                }
                SymbolKind::UniformLoose => {
                    if let Some(expr_id) = init_hir {
                        if let Some(val) = self.eval_const_hir_speculative(expr_id) {
                            const_init = Some(val);
                        } else {
                            self.emit_error(
                                DiagCode::UniformDefaultNonConst,
                                decl.span,
                                format!("uniform `{}` has a non-constant initializer", decl.name),
                            );
                        }
                    }
                }
                SymbolKind::GlobalPrivate => {
                    if let Some(expr_id) = init_hir {
                        if let Some(val) = self.eval_const_hir_speculative(expr_id) {
                            const_init = Some(val);
                        } else {
                            hoist_init = Some(expr_id);
                        }
                    }
                }
                _ => {
                    if init_hir.is_some() {
                        let desc = match &kind {
                            SymbolKind::StageInput => "input variable",
                            SymbolKind::StageOutput => "output variable",
                            SymbolKind::WorkgroupShared => "`shared` variable",
                            SymbolKind::CombinedSampler
                            | SymbolKind::TextureHandle
                            | SymbolKind::SamplerHandle
                            | SymbolKind::StorageImage => "opaque variable",
                            _ => "variable",
                        };
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            decl.span,
                            format!("{desc} `{}` cannot have an initializer", decl.name),
                        );
                    }
                }
            }

            if degraded_const {
                self.warn_leniency(
                    DialectLeniency::NonFiniteConstFallback,
                    decl.span,
                    "evaluating a const initializer at runtime after constant evaluation failed",
                );
            }

            let (interp, sampling) = map_interp_sampling(qualifiers.interp, qualifiers.aux);
            let patch = matches!(
                qualifiers.storage,
                Some(StorageQual::PatchIn | StorageQual::PatchOut)
            );

            if let Some(&existing_id) = self
                .stage
                .symbols
                .scopes
                .get(self.global_scope)
                .values
                .get(&decl.name)
            {
                let existing = self.stage.symbols.symbols.get(existing_id).clone();
                let same_resource_kind = matches!(
                    (&existing.kind, &kind),
                    (SymbolKind::UniformLoose, SymbolKind::UniformLoose)
                        | (SymbolKind::CombinedSampler, SymbolKind::CombinedSampler)
                        | (SymbolKind::StorageImage, SymbolKind::StorageImage)
                        | (SymbolKind::TextureHandle, SymbolKind::TextureHandle)
                        | (SymbolKind::SamplerHandle, SymbolKind::SamplerHandle)
                );
                if same_resource_kind && self.types_logically_equal(existing.ty, var_ty) {
                    if let (Some(prev), Some(next)) = (&existing.const_init, &const_init)
                        && prev != next
                    {
                        self.emit_error(
                            DiagCode::UniformDefaultMismatch,
                            decl.span,
                            format!(
                                "uniform `{}` redeclared with conflicting default value",
                                decl.name
                            ),
                        );
                    }
                    if let (Some(prev), Some(next)) =
                        (existing.binding.set, parsed_layout.binding.set)
                        && prev != next
                    {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            decl.span,
                            format!(
                                "resource `{}` redeclared with conflicting `set` ({prev} vs {next})",
                                decl.name
                            ),
                        );
                    }
                    if let (Some(prev), Some(next)) =
                        (existing.binding.binding, parsed_layout.binding.binding)
                        && prev != next
                    {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            decl.span,
                            format!(
                                "resource `{}` redeclared with conflicting `binding` ({prev} vs {next})",
                                decl.name
                            ),
                        );
                    }
                    if let (Some(prev), Some(next)) =
                        (existing.binding.location, parsed_layout.binding.location)
                        && prev != next
                    {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            decl.span,
                            format!(
                                "resource `{}` redeclared with conflicting `location` ({prev} vs {next})",
                                decl.name
                            ),
                        );
                    }
                    if let (Some(prev), Some(next)) =
                        (existing.binding.offset, parsed_layout.binding.offset)
                        && prev != next
                    {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            decl.span,
                            format!(
                                "resource `{}` redeclared with conflicting `offset` ({prev} vs {next})",
                                decl.name
                            ),
                        );
                    }
                    if existing.is_push_constant != parsed_layout.push_constant {
                        self.emit_error(
                            DiagCode::InvalidLayoutQualifier,
                            decl.span,
                            format!(
                                "resource `{}` redeclared with conflicting `push_constant` qualifier",
                                decl.name
                            ),
                        );
                    }
                    let mut merged_img_ty = existing.ty;
                    if existing.kind == SymbolKind::StorageImage {
                        let prev_img = unwrap_image_format_access(existing.ty, &self.stage.types);
                        let next_img = unwrap_image_format_access(var_ty, &self.stage.types);
                        if let (Some((prev_fmt, prev_acc)), Some((next_fmt, next_acc))) =
                            (prev_img, next_img)
                        {
                            if prev_fmt != ImageFormat::Unspecified
                                && next_fmt != ImageFormat::Unspecified
                                && prev_fmt != next_fmt
                            {
                                self.emit_error(
                                    DiagCode::ImageFormatMismatch,
                                    decl.span,
                                    format!(
                                        "storage image `{}` redeclared with conflicting format",
                                        decl.name
                                    ),
                                );
                            }
                            if (existing.memory.readonly && qualifiers.memory.writeonly)
                                || (existing.memory.writeonly && qualifiers.memory.readonly)
                            {
                                self.emit_error(
                                    DiagCode::InvalidLayoutQualifier,
                                    decl.span,
                                    format!(
                                        "storage image `{}` redeclared with conflicting access qualifiers",
                                        decl.name
                                    ),
                                );
                            }
                            let resolved_fmt = if prev_fmt == ImageFormat::Unspecified
                                && next_fmt != ImageFormat::Unspecified
                            {
                                Some(next_fmt)
                            } else {
                                None
                            };
                            let resolved_acc = if prev_acc == StorageAccess::READ_WRITE
                                && next_acc != StorageAccess::READ_WRITE
                            {
                                next_acc
                            } else {
                                prev_acc
                            };
                            if resolved_fmt.is_some() || resolved_acc != prev_acc {
                                merged_img_ty =
                                    self.rewrite_image_ty(existing.ty, resolved_fmt, resolved_acc);
                            }
                        }
                    }
                    let sym = self.stage.symbols.symbols.get_mut(existing_id);
                    if merged_img_ty != sym.ty {
                        sym.ty = merged_img_ty;
                    }
                    if qualifiers.memory.readonly {
                        sym.memory.readonly = true;
                    }
                    if qualifiers.memory.writeonly {
                        sym.memory.writeonly = true;
                    }
                    if sym.const_init.is_none() {
                        sym.const_init = const_init;
                    }
                    if sym.binding.set.is_none() {
                        sym.binding.set = parsed_layout.binding.set;
                    }
                    if sym.binding.binding.is_none() {
                        sym.binding.binding = parsed_layout.binding.binding;
                    }
                    if sym.binding.location.is_none() {
                        sym.binding.location = parsed_layout.binding.location;
                    }
                    if sym.binding.offset.is_none() {
                        sym.binding.offset = parsed_layout.binding.offset;
                    }
                    continue;
                }
                self.emit_error(
                    DiagCode::RedeclaredIdentifier,
                    decl.span,
                    format!(
                        "identifier `{}` is already declared in this scope",
                        decl.name
                    ),
                );
                continue;
            }

            let sym_id = self.stage.symbols.symbols.alloc(Symbol {
                binding: parsed_layout.binding,
                interp,
                sampling,
                memory: qualifiers.memory,
                invariant: qualifiers.invariant,
                precise: qualifiers.precise,
                patch,
                is_push_constant: parsed_layout.push_constant,
                const_init,
                ..Symbol::new(decl.name.clone(), var_ty, kind, decl.span)
            });
            self.stage
                .symbols
                .scopes
                .get_mut(self.global_scope)
                .values
                .insert(decl.name.clone(), sym_id);
            self.stage.globals.push(sym_id);
            if degraded_const {
                self.degraded_consts.insert(sym_id);
            }
            if let Some(init_expr) = hoist_init {
                self.stage.global_inits.push((sym_id, init_expr));
            }
        }
    }

    fn classify_global_kind(&self, storage: Option<StorageQual>, ty: TypeId) -> SymbolKind {
        let mut inner = ty;
        while let Some(elem) = self.stage.types.get(inner).elem_ty() {
            inner = elem;
        }
        match self.stage.types.get(inner) {
            Type::CombinedSampler { .. } => return SymbolKind::CombinedSampler,
            Type::Texture { .. } => return SymbolKind::TextureHandle,
            Type::SamplerObject { .. } => return SymbolKind::SamplerHandle,
            Type::Image { .. } => return SymbolKind::StorageImage,
            _ => {}
        }

        match storage {
            Some(StorageQual::Const) => SymbolKind::Const(ConstValue::I32(0)),
            Some(StorageQual::Uniform) => SymbolKind::UniformLoose,
            Some(StorageQual::Buffer) => SymbolKind::StorageBlock {
                block_name: String::new(),
            },
            Some(StorageQual::Shared) => SymbolKind::WorkgroupShared,
            Some(StorageQual::In | StorageQual::Attribute | StorageQual::PatchIn) => {
                SymbolKind::StageInput
            }
            Some(StorageQual::Out | StorageQual::PatchOut) => SymbolKind::StageOutput,
            Some(StorageQual::Varying) => match self.stage.stage {
                StageKind::Fragment => SymbolKind::StageInput,
                _ => SymbolKind::StageOutput,
            },
            Some(StorageQual::InOut) | None => SymbolKind::GlobalPrivate,
        }
    }

    fn check_interface_block(&mut self, block: &InterfaceBlockDecl) {
        if matches!(block.block_name.as_str(), "gl_PerVertex" | "gl_PerFragment") {
            self.check_builtin_interface_block(block);
            return;
        }

        let Some(storage) = block.qualifiers.storage else {
            self.emit_error(
                DiagCode::InvalidLayoutQualifier,
                block.span,
                format!(
                    "interface block `{}` requires a storage qualifier",
                    block.block_name
                ),
            );
            return;
        };

        let is_uniform = storage == StorageQual::Uniform;
        let is_buffer = storage == StorageQual::Buffer;
        let is_io = matches!(
            storage,
            StorageQual::In | StorageQual::Out | StorageQual::PatchIn | StorageQual::PatchOut
        );
        if !is_uniform && !is_buffer && !is_io {
            self.emit_error(
                DiagCode::InvalidLayoutQualifier,
                block.span,
                format!(
                    "invalid storage qualifier on interface block `{}`",
                    block.block_name
                ),
            );
            return;
        }

        let parsed_block_layout = self.parse_var_layout(&block.qualifiers, self.ty_void);
        let default_rule = if is_buffer {
            self.global_layout_rule_buffer
        } else {
            self.global_layout_rule_uniform
        };
        let rule = parsed_block_layout.rule.unwrap_or(default_rule);
        let source_rule = parsed_block_layout.rule.unwrap_or(if is_buffer {
            self.source_layout_buffer
        } else {
            self.source_layout_uniform
        });
        // WARN(spec-reading): an omitted GLSL block layout defaults to shared independently of its target representation, GLSL 4.60 §4.4.5.
        if (is_uniform || is_buffer)
            && let LayoutRule::Shared | LayoutRule::Packed = source_rule
        {
            let layout = if source_rule == LayoutRule::Shared {
                "shared"
            } else {
                "packed"
            };
            let effective = if rule == LayoutRule::Std430 {
                "std430"
            } else {
                "std140"
            };
            let span = block
                .qualifiers
                .layout
                .iter()
                .rfind(|item| block_layout_rule(&item.name).is_some())
                .map_or(block.span, |item| item.span);
            self.check_leniency(
                self.env.dialect.allow_shared_packed_as_std140,
                DialectLeniency::SharedPackedAsStd140,
                DiagCode::UnsupportedFeature,
                span,
                format!(
                    "GLSL {layout} block layout requires driver layout reflection on this target"
                ),
                format!("using {effective} layout for GLSL {layout} block"),
            );
        }
        let default_row_major = parsed_block_layout.row_major.unwrap_or(if is_buffer {
            self.global_row_major_buffer
        } else {
            self.global_row_major_uniform
        });

        let mut fields = Vec::new();
        let total_field_decls: usize = block.members.iter().map(|m| m.declarators.len()).sum();
        let mut seen_decls = 0usize;
        let mut seen_names = BTreeSet::new();

        for member in &block.members {
            self.collect_block_member(
                member,
                is_buffer,
                default_row_major,
                total_field_decls,
                &mut seen_decls,
                &mut seen_names,
                &mut fields,
            );
        }

        let mut struct_def = StructDef {
            name: Some(block.block_name.clone()),
            fields,
            layout: if is_uniform || is_buffer {
                Some(rule)
            } else {
                None
            },
            size: 0,
            align: 0,
            is_interface_block: true,
        };

        if is_uniform || is_buffer {
            let source_map = self.source_map();
            // Top-level members already resolved block/global defaults; false preserves column_major overrides.
            let _ = layout_struct(
                &mut struct_def,
                rule,
                false,
                &mut self.stage.types,
                self.limits,
                block.span,
                source_map,
                Some(self.stage.stage),
                self.diags,
            );
        }

        let struct_fields = struct_def.fields.clone();
        let block_struct_ty = self.stage.types.intern(Type::Struct(struct_def));
        let allow_unsized_inst = is_io
            && matches!(
                self.stage.stage,
                StageKind::Geometry | StageKind::TessControl | StageKind::TessEvaluation
            );
        let block_ty = self.apply_array_dims(
            block_struct_ty,
            &block.instance_dims,
            allow_unsized_inst,
            block.span,
        );

        let block_kind = match storage {
            StorageQual::Uniform => SymbolKind::UniformBlock {
                block_name: block.block_name.clone(),
            },
            StorageQual::Buffer => SymbolKind::StorageBlock {
                block_name: block.block_name.clone(),
            },
            StorageQual::In | StorageQual::PatchIn => SymbolKind::StageInput,
            StorageQual::Out | StorageQual::PatchOut => SymbolKind::StageOutput,
            _ => SymbolKind::GlobalPrivate,
        };
        let (block_interp, block_sampling) =
            map_interp_sampling(block.qualifiers.interp, block.qualifiers.aux);
        let patch = matches!(storage, StorageQual::PatchIn | StorageQual::PatchOut);

        let block_sym_name = block
            .instance_name
            .clone()
            .unwrap_or_else(|| block.block_name.clone());
        let block_sym = self.stage.symbols.symbols.alloc(Symbol {
            binding: parsed_block_layout.binding,
            interp: block_interp,
            sampling: block_sampling,
            memory: block.qualifiers.memory,
            invariant: block.qualifiers.invariant,
            precise: block.qualifiers.precise,
            patch,
            is_push_constant: parsed_block_layout.push_constant,
            ..Symbol::new(block_sym_name.clone(), block_ty, block_kind, block.span)
        });
        self.stage.globals.push(block_sym);

        if let Some(inst_name) = &block.instance_name {
            if self
                .stage
                .symbols
                .scopes
                .get(self.global_scope)
                .values
                .contains_key(inst_name)
            {
                self.emit_error(
                    DiagCode::RedeclaredIdentifier,
                    block.span,
                    format!("identifier `{inst_name}` is already declared in this scope"),
                );
            } else {
                self.stage
                    .symbols
                    .scopes
                    .get_mut(self.global_scope)
                    .values
                    .insert(inst_name.clone(), block_sym);
            }
        } else {
            for (idx, field) in struct_fields.iter().enumerate() {
                let field_index = idx as u32;
                let member_kind = match storage {
                    StorageQual::Uniform => SymbolKind::UniformBlockMember {
                        block: block_sym,
                        field_index,
                    },
                    StorageQual::Buffer => SymbolKind::StorageBlockMember {
                        block: block_sym,
                        field_index,
                    },
                    _ => SymbolKind::InterfaceBlockMember {
                        block: block_sym,
                        field_index,
                    },
                };
                let member_sym = self.stage.symbols.symbols.alloc(Symbol {
                    binding: BindingSpec {
                        location: field.location,
                        component: field.component,
                        offset: field.offset,
                        ..BindingSpec::default()
                    },
                    interp: field.interp.or(block_interp),
                    sampling: field.sampling.or(block_sampling),
                    memory: block.qualifiers.memory,
                    invariant: block.qualifiers.invariant,
                    precise: block.qualifiers.precise,
                    patch,
                    is_push_constant: parsed_block_layout.push_constant,
                    ..Symbol::new(field.name.clone(), field.ty, member_kind, block.span)
                });
                if self
                    .stage
                    .symbols
                    .scopes
                    .get(self.global_scope)
                    .values
                    .contains_key(&field.name)
                {
                    self.emit_error(
                        DiagCode::RedeclaredIdentifier,
                        block.span,
                        format!(
                            "interface block member `{}` conflicts with an existing declaration",
                            field.name
                        ),
                    );
                } else {
                    self.stage
                        .symbols
                        .scopes
                        .get_mut(self.global_scope)
                        .values
                        .insert(field.name.clone(), member_sym);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_block_member(
        &mut self,
        member: &StructField,
        is_buffer: bool,
        default_row_major: bool,
        total_field_decls: usize,
        seen_decls: &mut usize,
        seen_names: &mut BTreeSet<String>,
        fields: &mut Vec<StructFieldTy>,
    ) {
        let Some(base_ty) = self.resolve_type(member.ty, &[], Some(&member.qualifiers)) else {
            *seen_decls += member.declarators.len();
            return;
        };
        let (interp, sampling) =
            map_interp_sampling(member.qualifiers.interp, member.qualifiers.aux);

        for decl in &member.declarators {
            *seen_decls += 1;
            let is_last = *seen_decls == total_field_decls;
            let allow_unsized = is_buffer && is_last;
            let field_ty = self.apply_array_dims(base_ty, &decl.dims, allow_unsized, decl.span);
            let layout = self.parse_var_layout(&member.qualifiers, field_ty);

            if !seen_names.insert(decl.name.clone()) {
                self.emit_error(
                    DiagCode::RedeclaredIdentifier,
                    decl.span,
                    format!("duplicate block member `{}`", decl.name),
                );
                continue;
            }

            fields.push(StructFieldTy {
                offset: layout.binding.offset,
                row_major: layout.row_major.unwrap_or(default_row_major),
                interp,
                sampling,
                location: layout.binding.location,
                component: layout.binding.component,
                ..StructFieldTy::plain(decl.name.clone(), field_ty)
            });
        }
    }

    fn check_builtin_interface_block(&mut self, block: &InterfaceBlockDecl) {
        let per_fragment = block.block_name == "gl_PerFragment";
        let is_input = block.qualifiers.storage == Some(StorageQual::In);
        let kind = match (per_fragment, block.qualifiers.storage) {
            (true, Some(StorageQual::In)) => BuiltinBlock::FragmentInput,
            (false, Some(StorageQual::In)) => BuiltinBlock::VertexInput,
            (false, Some(StorageQual::Out)) => BuiltinBlock::VertexOutput,
            _ => {
                self.invalid_builtin_block(&block.block_name, block.span);
                return;
            }
        };
        let expected_instance = match kind {
            BuiltinBlock::VertexInput => Some("gl_in"),
            BuiltinBlock::VertexOutput if self.stage.stage == StageKind::TessControl => {
                Some("gl_out")
            }
            BuiltinBlock::VertexOutput | BuiltinBlock::FragmentInput => None,
        };
        let ctx = self.builtin_context(block.span);
        let canonical = builtin_block_type(kind, &ctx, &mut self.stage.types);
        let Some(canonical) = canonical else {
            let forced = BuiltinContext {
                force_compatibility_builtins: true,
                ..ctx
            };
            if builtin_block_type(kind, &forced, &mut self.stage.types).is_some() {
                self.check_block_compatibility(&block.block_name, block.span, false);
            } else {
                self.invalid_builtin_block(&block.block_name, block.span);
            }
            return;
        };
        let Type::Struct(mut structure) = self.stage.types.get(canonical).clone() else {
            unreachable!("built-in block catalog returns a struct");
        };
        let canonical_fields = std::mem::take(&mut structure.fields);

        // WARN(spec-reading): a built-in block redeclaration preserves stage direction and instance syntax, GLSL 4.60 §§7.1.7 and 7.5.
        if block.instance_name.as_deref() != expected_instance
            || block.instance_dims.len() != usize::from(expected_instance.is_some())
            || self
                .stage
                .builtin_block_redeclarations
                .iter()
                .any(|previous| previous.name == block.block_name && previous.is_input == is_input)
        {
            self.invalid_builtin_block(&block.block_name, block.span);
            return;
        }
        if let Some(span) = self.builtin_instance_uses.get(&kind).copied().or_else(|| {
            canonical_fields
                .iter()
                .filter_map(|field| {
                    self.builtin_members
                        .get(&BuiltinMember {
                            block: Some(kind),
                            name: field.name.clone(),
                        })
                        .and_then(|uses| uses.first)
                })
                .min()
        }) {
            self.invalid_builtin_block(&block.block_name, span);
        }

        self.check_builtin_block_qualifiers(block, &block.qualifiers, false);
        let ordinary_ctx = BuiltinContext {
            force_compatibility_builtins: false,
            ..ctx
        };
        let ordinary_type = builtin_block_type(kind, &ordinary_ctx, &mut self.stage.types);
        if ordinary_type.is_none() {
            self.check_block_compatibility(&block.block_name, block.span, true);
        }

        let mut seen = BTreeSet::new();
        let mut members = Vec::new();
        for member in &block.members {
            self.check_builtin_block_qualifiers(block, &member.qualifiers, true);
            let Some(base_ty) = self.resolve_type(member.ty, &[], Some(&member.qualifiers)) else {
                continue;
            };
            for decl in &member.declarators {
                let Some(field) = canonical_fields
                    .iter()
                    .find(|field| field.name == decl.name)
                else {
                    if !self.check_forced_block_member(kind, &decl.name, decl.span) {
                        self.invalid_builtin_block(&block.block_name, decl.span);
                    }
                    continue;
                };
                let key = BuiltinMember {
                    block: Some(kind),
                    name: decl.name.clone(),
                };
                if !seen.insert(decl.name.clone()) || self.builtin_redeclarations.contains(&key) {
                    self.invalid_builtin_block(&block.block_name, decl.span);
                    continue;
                }
                let ty = self.apply_array_dims(base_ty, &decl.dims, true, decl.span);
                let Some(ty) = self.validate_builtin_type(&decl.name, field.ty, ty, decl.span)
                else {
                    continue;
                };
                if let Some(ordinary_type) = ordinary_type
                    && let Type::Struct(ordinary) = self.stage.types.get(ordinary_type)
                    && !ordinary.fields.iter().any(|field| field.name == decl.name)
                {
                    self.check_block_compatibility(&decl.name, decl.span, true);
                }

                members.push(decl.name.clone());
                self.builtin_redeclarations.insert(key);
                let (interp, sampling) = map_interp_sampling(
                    member.qualifiers.interp.or(block.qualifiers.interp),
                    member.qualifiers.aux.or(block.qualifiers.aux),
                );
                if expected_instance.is_none() {
                    if let Some(info) = lookup_builtin_var(&decl.name, &ctx, &mut self.stage.types)
                    {
                        let id = self.intern_builtin_var(info);
                        let symbol = self.stage.symbols.symbols.get_mut(id);
                        symbol.ty = ty;
                        symbol.span = decl.span;
                        symbol.invariant |=
                            block.qualifiers.invariant || member.qualifiers.invariant;
                        symbol.interp = interp;
                        symbol.sampling = sampling;
                    } else {
                        self.invalid_builtin_block(&block.block_name, decl.span);
                    }
                } else {
                    structure.fields.push(StructFieldTy {
                        interp,
                        sampling,
                        ..StructFieldTy::plain(decl.name.clone(), ty)
                    });
                }
            }
        }
        if let Some(instance) = expected_instance {
            let Some(info) = lookup_builtin_var(instance, &ctx, &mut self.stage.types) else {
                self.invalid_builtin_block(&block.block_name, block.span);
                return;
            };
            let Type::Array { size, .. } = *self.stage.types.get(info.ty) else {
                unreachable!("built-in block instance catalog returns an array");
            };
            let explicit_outer = &block.instance_dims[0];
            if let Some(expr) = explicit_outer.size
                && let Ok(Some(declared)) = self.eval_array_dim_for_types(expr, explicit_outer.span)
                && !matches!(size, ArraySize::Constant(n) if n == declared)
            {
                if size == ArraySize::Runtime {
                    self.pending_builtin_instance_sizes
                        .insert(kind, (declared, explicit_outer.span));
                } else {
                    self.invalid_builtin_block(&block.block_name, explicit_outer.span);
                }
            }
            let elem = self.stage.types.intern(Type::Struct(structure));
            let ty = self.stage.types.array(elem, size);
            let id = self.intern_builtin_var(info);
            self.stage.symbols.symbols.get_mut(id).ty = ty;
        }
        self.stage
            .builtin_block_redeclarations
            .push(BuiltinBlockRedeclaration {
                name: block.block_name.clone(),
                is_input,
                members,
                span: block.span,
            });

        if expected_instance.is_none() {
            for field in canonical_fields {
                if !seen.contains(&field.name) {
                    self.omitted_builtin_members.insert(BuiltinMember {
                        block: Some(kind),
                        name: field.name,
                    });
                }
            }
        }
    }

    fn check_block_compatibility(&mut self, name: &str, span: Span, allowed: bool) {
        self.check_builtin_availability(
            name,
            span,
            &[BuiltinAvailability {
                restriction: BuiltinRestriction::ForcedCompatibility,
                allowed,
            }],
        );
    }

    fn check_forced_block_member(&mut self, block: BuiltinBlock, name: &str, span: Span) -> bool {
        let ctx = self.builtin_context(span);
        if ctx.force_compatibility_builtins {
            return false;
        }
        let ctx = BuiltinContext {
            force_compatibility_builtins: true,
            ..ctx
        };
        if let Some(ty) = builtin_block_type(block, &ctx, &mut self.stage.types)
            && let Type::Struct(def) = self.stage.types.get(ty)
            && def.fields.iter().any(|member| member.name == name)
        {
            self.check_block_compatibility(name, span, false);
            true
        } else {
            false
        }
    }

    fn invalid_builtin_block(&mut self, name: &str, span: Span) {
        self.emit_error(
            DiagCode::InvalidLayoutQualifier,
            span,
            format!("invalid redeclaration of {name}"),
        );
    }

    fn check_builtin_block_qualifiers(
        &mut self,
        block: &InterfaceBlockDecl,
        qualifiers: &TypeQualifiers,
        member: bool,
    ) {
        if qualifiers.memory != crate::ast::MemoryQual::default()
            || qualifiers.precision.is_some()
            || qualifiers.precise
            || (member && qualifiers.storage.is_some())
        {
            self.invalid_builtin_block(&block.block_name, qualifiers.span);
        }
        for item in &qualifiers.layout {
            if !matches!(
                item.name.as_str(),
                "xfb_offset" | "xfb_buffer" | "xfb_stride"
            ) {
                self.invalid_builtin_block(&block.block_name, item.span);
            }
        }
        // Preserve the existing target diagnostic for an unsupported transform feedback layout.
        self.parse_var_layout(qualifiers, self.ty_void);
    }

    fn validate_builtin_type(
        &mut self,
        name: &str,
        canonical: TypeId,
        declared: TypeId,
        span: Span,
    ) -> Option<TypeId> {
        if self.types_logically_equal(canonical, declared) {
            return Some(canonical);
        }
        if let (
            Type::Array {
                elem: expected,
                size: original,
                ..
            },
            Type::Array { elem, size, .. },
        ) = (
            self.stage.types.get(canonical),
            self.stage.types.get(declared),
        ) && self.types_logically_equal(*expected, *elem)
        {
            match (*original, *size) {
                (_, ArraySize::Runtime) => return Some(canonical),
                (ArraySize::Runtime, ArraySize::Constant(n)) => {
                    if self.builtin_array_cap(name).is_some_and(|cap| n > cap) {
                        self.emit_error(
                            DiagCode::InvalidArraySize,
                            span,
                            format!("{name} size {n} exceeds its implementation limit"),
                        );
                        return None;
                    }
                    return Some(declared);
                }
                (ArraySize::Constant(_), ArraySize::Constant(_)) => {}
            }
        }
        self.emit_error(
            DiagCode::TypeMismatch,
            span,
            format!("type of {name} does not match the built-in block member"),
        );
        None
    }

    fn builtin_array_cap(&self, name: &str) -> Option<u32> {
        let limits = &self.env.glsl_limits;
        let cap = match name {
            "gl_ClipDistance" => limits.max_clip_distances,
            "gl_CullDistance" => limits.max_cull_distances,
            "gl_TexCoord" => limits.max_texture_coords,
            "gl_SampleMask" => {
                let mut types = TypeArena::new();
                let ctx = self.builtin_context(Span::SYNTHETIC);
                let fixed_input = lookup_builtin_var("gl_SampleMaskIn", &ctx, &mut types)?;
                let Type::Array {
                    size: ArraySize::Constant(words),
                    ..
                } = *types.get(fixed_input.ty)
                else {
                    unreachable!("sample mask input is a fixed array");
                };
                return Some(words);
            }
            _ => return None,
        };
        Some(u32::try_from(cap).unwrap_or(0))
    }

    fn builtin_member_for_symbol(&self, symbol: SymbolId) -> Option<BuiltinMember> {
        let sym = self.stage.symbols.symbols.get(symbol);
        let SymbolKind::Builtin(builtin) = sym.kind else {
            return None;
        };
        let block = match builtin {
            BuiltinVar::GlIn | BuiltinVar::GlOut => return None,
            BuiltinVar::SampleMask => None,
            _ if self.stage.stage == StageKind::Fragment => Some(BuiltinBlock::FragmentInput),
            _ => Some(BuiltinBlock::VertexOutput),
        };
        Some(BuiltinMember {
            block,
            name: sym.name.clone(),
        })
    }

    pub(super) fn record_builtin_symbol_use(&mut self, symbol: SymbolId, span: Span) {
        if span.is_synthetic() || self.host.is_some() {
            return;
        }
        let sym = self.stage.symbols.symbols.get(symbol);
        if let SymbolKind::Builtin(builtin) = sym.kind
            && let Some(block) = builtin_instance_block(builtin)
        {
            self.builtin_instance_uses.entry(block).or_insert(span);
        } else if let Some(member) = self.builtin_member_for_symbol(symbol) {
            self.record_builtin_member_use(member, span);
        }
    }

    pub(super) fn check_unavailable_builtin_field(
        &mut self,
        base: HirExprId,
        field: &str,
        span: Span,
    ) -> bool {
        if self.host.is_some() {
            return false;
        }
        let Some(block) = self.builtin_block_element(base) else {
            return false;
        };
        let ctx = self.builtin_context(span);
        if let Some(canonical_ty) = builtin_block_type(block, &ctx, &mut self.stage.types)
            && let Type::Struct(canonical) = self.stage.types.get(canonical_ty)
            && canonical.fields.iter().any(|member| member.name == field)
        {
            self.invalid_builtin_block("gl_PerVertex", span);
            true
        } else {
            self.check_forced_block_member(block, field, span)
        }
    }

    pub(super) fn record_builtin_field_use(&mut self, base: HirExprId, field: &str, span: Span) {
        if self.host.is_some() {
            return;
        }
        let Some(block) = self.builtin_block_element(base) else {
            return;
        };
        let ctx = self.builtin_context(span);
        if ctx.force_compatibility_builtins {
            let ctx = BuiltinContext {
                force_compatibility_builtins: false,
                ..ctx
            };
            if let Some(core) = builtin_block_type(block, &ctx, &mut self.stage.types)
                && let Type::Struct(core) = self.stage.types.get(core)
                && !core.fields.iter().any(|member| member.name == field)
            {
                self.check_block_compatibility(field, span, true);
            }
        }
        self.record_builtin_member_use(
            BuiltinMember {
                block: Some(block),
                name: field.to_owned(),
            },
            span,
        );
    }

    fn record_builtin_member_use(&mut self, member: BuiltinMember, span: Span) {
        if self.omitted_builtin_members.contains(&member) {
            let name = if member.block == Some(BuiltinBlock::FragmentInput) {
                "gl_PerFragment"
            } else {
                "gl_PerVertex"
            };
            self.invalid_builtin_block(name, span);
        }
        self.builtin_members
            .entry(member)
            .or_default()
            .first
            .get_or_insert(span);
    }

    pub(super) fn builtin_symbol_type(&mut self, id: SymbolId, catalog_ty: TypeId) -> TypeId {
        let sym = self.stage.symbols.symbols.get(id);
        let ty = sym.ty;
        if matches!(
            sym.kind,
            SymbolKind::Builtin(BuiltinVar::GlIn | BuiltinVar::GlOut)
        ) && let Type::Array {
            size: ArraySize::Runtime,
            ..
        } = *self.stage.types.get(ty)
            && let Type::Array {
                size: ArraySize::Constant(length),
                ..
            } = *self.stage.types.get(catalog_ty)
        {
            let resolved = self.resize_builtin_array(ty, length);
            self.stage.symbols.symbols.get_mut(id).ty = resolved;
            resolved
        } else {
            ty
        }
    }

    pub(super) fn builtin_block_instance(&self, expr: HirExprId) -> Option<BuiltinBlock> {
        let HirExprKind::Symbol(id) = self.stage.exprs.get(expr).kind else {
            return None;
        };
        let SymbolKind::Builtin(builtin) = self.stage.symbols.symbols.get(id).kind else {
            return None;
        };
        builtin_instance_block(builtin)
    }

    fn builtin_block_element(&self, expr: HirExprId) -> Option<BuiltinBlock> {
        let HirExprKind::Index { base, .. } = self.stage.exprs.get(expr).kind else {
            return None;
        };
        self.builtin_block_instance(base)
    }

    fn pending_builtin_array(&self, expr: HirExprId) -> Option<(BuiltinMember, TypeId, u32)> {
        let expr = self.stage.exprs.get(expr);
        if !matches!(
            self.stage.types.get(expr.ty),
            Type::Array {
                size: ArraySize::Runtime,
                ..
            }
        ) {
            return None;
        }
        let member = match expr.kind {
            HirExprKind::Symbol(sym) => self.builtin_member_for_symbol(sym)?,
            HirExprKind::Field { base, field_index } => {
                let block = self.builtin_block_element(base)?;
                let Type::Struct(def) = self.stage.types.get(self.stage.exprs.get(base).ty) else {
                    return None;
                };
                let field = def.fields.get(field_index as usize)?;
                BuiltinMember {
                    block: Some(block),
                    name: field.name.clone(),
                }
            }
            _ => return None,
        };
        let cap = self.builtin_array_cap(&member.name)?;
        Some((member, expr.ty, cap))
    }

    pub(super) fn check_builtin_array_index(
        &mut self,
        base: HirExprId,
        index: Option<i64>,
        span: Span,
    ) -> Option<u32> {
        if self.host.is_some() {
            return None;
        }
        let (member, _, cap) = self.pending_builtin_array(base)?;
        if let Some(index) = index {
            if index >= 0 && index < i64::from(cap) {
                let uses = self.builtin_members.entry(member).or_default();
                uses.inferred_extent = uses.inferred_extent.max(index as u32 + 1);
            }
        } else {
            self.use_builtin_array_limit(member, span);
        }
        Some(cap)
    }

    pub(super) fn require_builtin_array_extent(&mut self, expr: HirExprId) -> bool {
        if self.host.is_some() {
            return true;
        }
        let Some((member, ty, cap)) = self.pending_builtin_array(expr) else {
            return true;
        };
        if !self.use_builtin_array_limit(member, self.stage.exprs.get(expr).span) {
            return false;
        }
        let fixed = self.resize_builtin_array(ty, cap);
        self.stage.exprs.get_mut(expr).ty = fixed;
        true
    }

    fn use_builtin_array_limit(&mut self, member: BuiltinMember, span: Span) -> bool {
        let name = &member.name;
        // WARN(spec-reading): dynamic access to an unsized built-in array requires a declaration in GLSL; the pack dialect uses its implementation cap.
        let allowed = self.check_leniency(
            self.env.dialect.allow_fixed_builtin_array_extents,
            DialectLeniency::FixedBuiltinArrayExtent,
            DiagCode::InvalidArraySize,
            span,
            format!("{name} must be explicitly sized before this use"),
            format!("using an implementation limit as the undeclared size of {name}"),
        );
        if allowed {
            self.builtin_members
                .entry(member)
                .or_default()
                .limit_use
                .get_or_insert(span);
        }
        allowed
    }

    fn resize_builtin_array(&mut self, ty: TypeId, length: u32) -> TypeId {
        let Type::Array { elem, .. } = *self.stage.types.get(ty) else {
            unreachable!("built-in array extent requires an array type");
        };
        self.stage.types.array(elem, ArraySize::Constant(length))
    }

    fn finalize_member_type(&mut self, member: &BuiltinMember, ty: TypeId, span: Span) -> TypeId {
        let Type::Array {
            size: ArraySize::Runtime,
            ..
        } = *self.stage.types.get(ty)
        else {
            return ty;
        };
        let Some(cap) = self.builtin_array_cap(&member.name) else {
            return ty;
        };
        let length = self.builtin_members.get(member).map_or(1, |uses| {
            if uses.limit_use.is_some() {
                cap
            } else {
                uses.inferred_extent.max(1)
            }
        });
        if length == 0 || length > cap {
            self.emit_error(
                DiagCode::InvalidArraySize,
                span,
                format!(
                    "{} requires a positive extent within its implementation limit",
                    member.name
                ),
            );
        }
        self.resize_builtin_array(ty, length.max(1))
    }

    fn finalize_builtin_interfaces(&mut self) {
        let mut active_distances: BTreeMap<Option<BuiltinBlock>, Vec<(u32, Span)>> =
            BTreeMap::new();
        for index in 0..self.stage.globals.len() {
            let id = self.stage.globals[index];
            let sym = self.stage.symbols.symbols.get(id);
            let SymbolKind::Builtin(builtin) = sym.kind else {
                continue;
            };
            let ty = sym.ty;
            if let Some(block) = builtin_instance_block(builtin) {
                let Type::Array { elem, size, .. } = *self.stage.types.get(ty) else {
                    continue;
                };
                let Type::Struct(mut def) = self.stage.types.get(elem).clone() else {
                    continue;
                };
                let span = self
                    .builtin_instance_uses
                    .get(&block)
                    .copied()
                    .unwrap_or_else(|| {
                        self.stage
                            .builtin_block_redeclarations
                            .iter()
                            .find(|decl| {
                                decl.name == "gl_PerVertex"
                                    && decl.is_input == (block == BuiltinBlock::VertexInput)
                            })
                            .map_or(Span::SYNTHETIC, |decl| decl.span)
                    });
                let ctx = self.builtin_context(span);
                let layout_extent = match block {
                    BuiltinBlock::VertexInput => ctx.gl_in_extent,
                    BuiltinBlock::VertexOutput => ctx.gl_out_extent,
                    BuiltinBlock::FragmentInput => None,
                };
                let length = layout_extent.unwrap_or(match size {
                    ArraySize::Constant(n) => n,
                    ArraySize::Runtime => 0,
                });
                if length == 0 {
                    self.emit_error(
                        DiagCode::InvalidLayoutQualifier,
                        span,
                        format!(
                            "{} requires its stage layout to specify a positive extent",
                            sym.name
                        ),
                    );
                }
                if let Some((declared, decl_span)) =
                    self.pending_builtin_instance_sizes.get(&block).copied()
                    && layout_extent != Some(declared)
                {
                    self.invalid_builtin_block("gl_PerVertex", decl_span);
                }
                for field in &mut def.fields {
                    let member = BuiltinMember {
                        block: Some(block),
                        name: field.name.clone(),
                    };
                    let first_use = self
                        .builtin_members
                        .get(&member)
                        .and_then(|uses| uses.first);
                    let active =
                        first_use.is_some() || self.builtin_redeclarations.contains(&member);
                    let at = first_use.unwrap_or(span);
                    field.ty = self.finalize_member_type(&member, field.ty, at);
                    if active {
                        collect_active_distance(
                            &self.stage.types,
                            &mut active_distances,
                            &member,
                            field.ty,
                            at,
                        );
                    }
                }
                let elem = self.stage.types.intern(Type::Struct(def));
                self.stage.symbols.symbols.get_mut(id).ty = self
                    .stage
                    .types
                    .array(elem, ArraySize::Constant(length.max(1)));
            } else if let Some(member) = self.builtin_member_for_symbol(id) {
                let span = self
                    .builtin_members
                    .get(&member)
                    .and_then(|uses| uses.first)
                    .unwrap_or(sym.span);
                let ty = self.finalize_member_type(&member, ty, span);
                self.stage.symbols.symbols.get_mut(id).ty = ty;
                collect_active_distance(
                    &self.stage.types,
                    &mut active_distances,
                    &member,
                    ty,
                    span,
                );
            }
        }

        let cap = i64::from(self.env.glsl_limits.max_combined_clip_and_cull_distances);
        for fields in active_distances.values() {
            if fields.iter().map(|field| i64::from(field.0)).sum::<i64>() > cap
                && let Some((_, span)) = fields.iter().max_by_key(|field| field.1)
            {
                self.emit_error(
                    DiagCode::InvalidArraySize,
                    *span,
                    "clip and cull distance extents exceed gl_MaxCombinedClipAndCullDistances",
                );
            }
        }

        self.refresh_builtin_expr_types();
        self.check_builtin_interface_conflicts();
    }

    fn refresh_builtin_expr_types(&mut self) {
        let symbols = &self.stage.symbols.symbols;
        let types = &self.stage.types;
        let mut changed = BTreeMap::new();
        for (id, node) in self.stage.exprs.iter_mut() {
            let ty = match node.kind {
                HirExprKind::Symbol(sym)
                    if matches!(symbols.get(sym).kind, SymbolKind::Builtin(_)) =>
                {
                    Some(symbols.get(sym).ty)
                }
                HirExprKind::Index { base, .. } => changed
                    .get(&base)
                    .and_then(|&base_ty| types.get(base_ty).elem_ty()),
                HirExprKind::Field { base, field_index } => {
                    changed.get(&base).and_then(|&base_ty| {
                        if let Type::Struct(def) = types.get(base_ty) {
                            def.fields.get(field_index as usize).map(|field| field.ty)
                        } else {
                            None
                        }
                    })
                }
                HirExprKind::Assign { lhs, .. } => changed.get(&lhs).copied(),
                HirExprKind::Sequence(ref items) => {
                    items.last().and_then(|last| changed.get(last)).copied()
                }
                _ => None,
            };
            if let Some(ty) = ty
                && ty != node.ty
            {
                node.ty = ty;
                changed.insert(id, ty);
            }
        }
        for (base, index, span) in std::mem::take(&mut self.pending_builtin_indices) {
            if let Type::Array {
                size: ArraySize::Constant(length),
                ..
            } = *self.stage.types.get(self.stage.exprs.get(base).ty)
            {
                self.check_const_index_bound(index, length, span);
            }
        }
    }

    pub(super) fn defer_builtin_index_bound(&mut self, base: HirExprId, index: i64, span: Span) {
        self.pending_builtin_indices.push((base, index, span));
    }

    pub(super) fn check_const_index_bound(&mut self, index: i64, length: u32, span: Span) -> bool {
        let valid = (0..i64::from(length)).contains(&index);
        if !valid {
            self.emit_error(
                DiagCode::InvalidArraySize,
                span,
                format!("constant index {index} is outside [0, {length})"),
            );
        }
        valid
    }

    pub(super) fn record_interface_write(&mut self, mut expr: HirExprId, span: Span) -> bool {
        if self.host.is_some() {
            return true;
        }
        let mut indexed_tess_output = false;
        loop {
            match self.stage.exprs.get(expr).kind {
                HirExprKind::Index { base, index } => {
                    // WARN(spec-reading): gl_out writes require the invocation identifier itself as the index, GLSL 4.60 §§4.3.6 and 7.1.2.
                    if self.builtin_block_instance(base) == Some(BuiltinBlock::VertexOutput) {
                        let HirExprKind::Symbol(symbol) = self.stage.exprs.get(index).kind else {
                            return self.invalid_tess_output_index(span);
                        };
                        if self.stage.symbols.symbols.get(symbol).kind
                            != SymbolKind::Builtin(BuiltinVar::InvocationId)
                        {
                            return self.invalid_tess_output_index(span);
                        }
                        indexed_tess_output = true;
                    }
                    expr = base;
                }
                HirExprKind::Field { base, .. } | HirExprKind::Swizzle { base, .. } => expr = base,
                HirExprKind::Symbol(id) => {
                    let sym = self.stage.symbols.symbols.get(id);
                    if sym.kind == SymbolKind::Builtin(BuiltinVar::GlOut) && !indexed_tess_output {
                        return self.invalid_tess_output_index(span);
                    }
                    let fragment_output = match sym.kind {
                        SymbolKind::Builtin(BuiltinVar::FragColor | BuiltinVar::FragData)
                        | SymbolKind::StageOutput => true,
                        SymbolKind::InterfaceBlockMember { block, .. } => {
                            self.stage.symbols.symbols.get(block).kind == SymbolKind::StageOutput
                        }
                        _ => false,
                    };
                    if self.stage.stage == StageKind::Fragment && fragment_output {
                        self.fragment_output_writes.entry(id).or_insert(span);
                    }
                    return true;
                }
                _ => return true,
            }
        }
    }

    fn invalid_tess_output_index(&mut self, span: Span) -> bool {
        self.emit_error(
            DiagCode::InvalidLayoutQualifier,
            span,
            "writes to gl_out require indexing by gl_InvocationID",
        );
        false
    }

    fn report_builtin_interface_conflict(&mut self, a: (String, Span), b: (String, Span)) {
        let ((previous, first), (name, span)) = if a.1 <= b.1 { (a, b) } else { (b, a) };
        let source_map = self.source_map();
        let note = DiagNote::from_span(
            source_map,
            Some(first),
            format!("previous use of {previous}"),
        );
        self.diags.error_with_notes(
            DiagCode::InvalidLayoutQualifier,
            Some(self.stage.stage),
            source_map,
            Some(span),
            format!("{name} cannot be used together with {previous}"),
            vec![note],
        );
    }

    fn check_builtin_interface_conflicts(&mut self) {
        let first_member = |names: &[&str]| {
            self.builtin_members
                .iter()
                .filter_map(|(member, uses)| {
                    names
                        .contains(&member.name.as_str())
                        .then_some((member.name.clone(), uses.first?))
                })
                .min_by_key(|(_, span)| *span)
        };
        // WARN(spec-reading): the clipping conflict uses authored member references while fragment color conflicts use static assignments, GLSL 4.60 §7.1.7.
        if let (Some(clip_vertex), Some(distances)) = (
            first_member(&["gl_ClipVertex"]),
            first_member(&["gl_ClipDistance", "gl_CullDistance"]),
        ) {
            self.report_builtin_interface_conflict(clip_vertex, distances);
        }

        let mut writes = [None, None, None];
        for (&id, &span) in &self.fragment_output_writes {
            let sym = self.stage.symbols.symbols.get(id);
            let kind = match sym.kind {
                SymbolKind::Builtin(BuiltinVar::FragColor) => 0,
                SymbolKind::Builtin(BuiltinVar::FragData) => 1,
                _ => 2,
            };
            if writes[kind].as_ref().is_none_or(|(_, prev)| span < *prev) {
                writes[kind] = Some((sym.name.clone(), span));
            }
        }
        for (first, second) in [(0, 1), (0, 2), (1, 2)] {
            if let (Some(a), Some(b)) = (&writes[first], &writes[second]) {
                self.report_builtin_interface_conflict(a.clone(), b.clone());
            }
        }
    }

    fn register_function_sig(
        &mut self,
        ret_ty_spec: TypeSpecId,
        name: &str,
        params: &[ParamDecl],
        is_def: bool,
        span: Span,
    ) -> Option<(FuncSigId, HirFuncId, Vec<ParamSig>, TypeId)> {
        let ret_ty = self
            .resolve_type(ret_ty_spec, &[], None)
            .unwrap_or(self.ty_void);

        let mut param_sigs = Vec::with_capacity(params.len());
        for (i, p) in params.iter().enumerate() {
            let Some(base_ty) = self.resolve_type(p.ty, &[], Some(&p.qualifiers)) else {
                param_sigs.push(ParamSig {
                    name: p.name.clone(),
                    ty: self.ty_f32,
                    dir: p.dir,
                    memory: p.qualifiers.memory,
                    symbol: None,
                });
                continue;
            };
            let p_ty = self.apply_array_dims(base_ty, &p.dims, false, p.span);
            if params.len() == 1 && i == 0 && p.name.is_none() && p_ty == self.ty_void {
                break;
            }
            if p_ty == self.ty_void {
                self.emit_error(
                    DiagCode::TypeMismatch,
                    p.span,
                    "function parameter cannot have type `void`",
                );
            }
            if p.qualifiers.storage == Some(StorageQual::Const)
                && matches!(p.dir, ParamDir::Out | ParamDir::InOut)
            {
                self.emit_error(
                    DiagCode::TypeMismatch,
                    p.span,
                    "const parameter cannot be `out` or `inout`",
                );
            }
            param_sigs.push(ParamSig {
                name: p.name.clone(),
                ty: p_ty,
                dir: p.dir,
                memory: p.qualifiers.memory,
                symbol: None,
            });
        }

        let existing = self.lookup_functions(name);
        for sig_id in existing {
            let sig = self.stage.symbols.func_sigs.get(sig_id).clone();
            if sig.params.len() == param_sigs.len()
                && sig
                    .params
                    .iter()
                    .zip(&param_sigs)
                    .all(|(a, b)| self.types_logically_equal(a.ty, b.ty))
            {
                if !self.types_logically_equal(sig.ret_ty, ret_ty)
                    || sig
                        .params
                        .iter()
                        .zip(&param_sigs)
                        .any(|(a, b)| a.dir != b.dir)
                {
                    self.emit_error(
                        DiagCode::RedeclaredIdentifier,
                        span,
                        format!("conflicting redeclaration of function `{name}`"),
                    );
                    return None;
                }
                if is_def && sig.has_body {
                    self.emit_error(
                        DiagCode::RedeclaredIdentifier,
                        span,
                        format!("function `{name}` is already defined"),
                    );
                    return None;
                }
                if is_def {
                    let sig_mut = self.stage.symbols.func_sigs.get_mut(sig_id);
                    sig_mut.has_body = true;
                    sig_mut.span = span;
                }
                let func_id = *self.sig_to_func.get(&sig_id)?;
                return Some((sig_id, func_id, param_sigs, ret_ty));
            }
        }

        let sig_id = self.stage.symbols.func_sigs.alloc(FunctionSig {
            name: name.to_owned(),
            ret_ty,
            params: param_sigs.clone(),
            has_body: is_def,
            span,
        });
        let func_id = self.stage.functions.alloc(HirFunction {
            name: name.to_owned(),
            sig: sig_id,
            params: Vec::new(),
            ret_ty,
            body: Vec::new(),
            span,
            reachable: false,
            writes_storage: false,
        });
        self.sig_to_func.insert(sig_id, func_id);
        self.stage
            .symbols
            .scopes
            .get_mut(self.global_scope)
            .functions
            .entry(name.to_owned())
            .or_default()
            .push(sig_id);
        Some((sig_id, func_id, param_sigs, ret_ty))
    }

    fn check_function_def(
        &mut self,
        ret_ty_spec: TypeSpecId,
        name: &str,
        params: &[ParamDecl],
        body: &[crate::ast::StmtId],
        span: Span,
    ) {
        let Some((sig_id, func_id, mut param_sigs, ret_ty)) =
            self.register_function_sig(ret_ty_spec, name, params, true, span)
        else {
            return;
        };

        if name == "main" {
            if ret_ty != self.ty_void || !param_sigs.is_empty() {
                self.emit_error(
                    DiagCode::TypeMismatch,
                    span,
                    "`main` must have signature `void main()`",
                );
            }
            self.stage.entry = Some(func_id);
        }

        let prev_scope = self.push_scope();
        let mut param_syms = Vec::with_capacity(param_sigs.len());

        for (i, psig) in param_sigs.iter_mut().enumerate() {
            let p_span = params.get(i).map(|p| p.span).unwrap_or(span);
            let is_const = params
                .get(i)
                .is_some_and(|p| p.qualifiers.storage == Some(StorageQual::Const));
            let p_name = psig.name.clone().unwrap_or_else(|| format!("_param_{i}"));
            let sym_id = self.stage.symbols.symbols.alloc(Symbol {
                memory: psig.memory,
                ..Symbol::new(
                    p_name.clone(),
                    psig.ty,
                    SymbolKind::Param { dir: psig.dir },
                    p_span,
                )
            });
            if is_const {
                self.const_params.insert(sym_id);
            }
            if let Some(named) = &psig.name {
                if self
                    .stage
                    .symbols
                    .scopes
                    .get(self.current_scope)
                    .values
                    .contains_key(named)
                {
                    self.emit_error(
                        DiagCode::RedeclaredIdentifier,
                        p_span,
                        format!("duplicate parameter `{named}`"),
                    );
                } else {
                    self.stage
                        .symbols
                        .scopes
                        .get_mut(self.current_scope)
                        .values
                        .insert(named.clone(), sym_id);
                }
            }
            psig.symbol = Some(sym_id);
            param_syms.push(sym_id);
        }

        self.stage.symbols.func_sigs.get_mut(sig_id).params = param_sigs;

        let prev_ret = self.current_ret_ty.replace(ret_ty);
        let prev_func = self.current_func.replace(func_id);
        let prev_loop = self.loop_depth;
        let prev_switch = self.switch_depth;
        self.loop_depth = 0;
        self.switch_depth = 0;

        let hir_body = self.check_stmt_list(body);

        self.loop_depth = prev_loop;
        self.switch_depth = prev_switch;
        self.current_func = prev_func;
        self.current_ret_ty = prev_ret;
        self.pop_scope(prev_scope);

        let func = self.stage.functions.get_mut(func_id);
        func.params = param_syms;
        func.body = hir_body;
        func.span = span;
    }

    pub(super) fn check_local_decl(&mut self, decl_id: DeclId) -> Vec<HirStmtId> {
        let decl = self.unit.decl_arena.get(decl_id).clone();
        match decl.kind {
            DeclKind::Empty => Vec::new(),
            DeclKind::PrecisionDefault { ty, .. } => {
                self.check_precision_default(ty);
                Vec::new()
            }
            DeclKind::Var {
                qualifiers,
                ty,
                declarators,
            } => {
                let mut invalid_qualifiers = false;
                if let Some(storage) = qualifiers.storage
                    && storage != StorageQual::Const
                {
                    invalid_qualifiers = true;
                    self.emit_error(
                        DiagCode::InvalidLayoutQualifier,
                        qualifiers.span,
                        format!(
                            "storage qualifier `{}` is not allowed on a local variable",
                            storage_qual_name(storage)
                        ),
                    );
                }
                if let Some(first_layout) = qualifiers.layout.first() {
                    invalid_qualifiers = true;
                    self.emit_error(
                        DiagCode::InvalidLayoutQualifier,
                        first_layout.span,
                        "layout qualifiers are not allowed on local variables",
                    );
                }
                if qualifiers.interp.is_some() || qualifiers.aux.is_some() {
                    invalid_qualifiers = true;
                    self.emit_error(
                        DiagCode::InvalidLayoutQualifier,
                        qualifiers.span,
                        "interpolation qualifiers are not allowed on local variables",
                    );
                }
                // WARN(spec-reading): local variables may not have memory or invariant qualifiers, GLSL 4.60 §§4.8.1 and 4.10
                if qualifiers.memory != crate::ast::MemoryQual::default() || qualifiers.invariant {
                    invalid_qualifiers = true;
                    self.emit_error(
                        DiagCode::InvalidLayoutQualifier,
                        qualifiers.span,
                        "memory and invariant qualifiers are not allowed on local variables",
                    );
                }
                if invalid_qualifiers {
                    return Vec::new();
                }
                let Some(base_ty) = self.resolve_type(ty, &[], Some(&qualifiers)) else {
                    return Vec::new();
                };
                if declarators.is_empty() {
                    return Vec::new();
                }
                let mut out = Vec::with_capacity(declarators.len());
                for var in &declarators {
                    let allow_unsized = var.init.is_some();
                    let mut var_ty =
                        self.apply_array_dims(base_ty, &var.dims, allow_unsized, var.span);
                    let mut init_hir = None;
                    if let Some(init) = &var.init {
                        let (expr_id, resolved_ty) = self.check_initializer(init, var_ty);
                        var_ty = resolved_ty;
                        init_hir = Some(expr_id);
                    }

                    let mut kind = SymbolKind::Local;
                    let mut const_init = None;
                    let mut is_readonly_local = false;
                    if qualifiers.storage == Some(StorageQual::Const) {
                        if let Some(expr_id) = init_hir {
                            // GLSL 4.60 §4.3.2 permits local `const` to take any runtime initializer.
                            if let Some(val) = self.eval_const_hir_speculative(expr_id) {
                                kind = SymbolKind::Const(val.clone());
                                const_init = Some(val);
                            } else {
                                kind = SymbolKind::Local;
                                is_readonly_local = true;
                            }
                        } else {
                            self.emit_error(
                                DiagCode::NotConstExpr,
                                var.span,
                                format!("const `{}` must have an initializer", var.name),
                            );
                        }
                    }

                    if self
                        .stage
                        .symbols
                        .scopes
                        .get(self.current_scope)
                        .values
                        .contains_key(&var.name)
                    {
                        self.emit_error(
                            DiagCode::RedeclaredIdentifier,
                            var.span,
                            format!(
                                "identifier `{}` is already declared in this scope",
                                var.name
                            ),
                        );
                        continue;
                    }

                    let sym_id = self.stage.symbols.symbols.alloc(Symbol {
                        precise: qualifiers.precise,
                        const_init,
                        ..Symbol::new(var.name.clone(), var_ty, kind, var.span)
                    });
                    if is_readonly_local {
                        self.readonly_locals.insert(sym_id);
                    }
                    self.stage
                        .symbols
                        .scopes
                        .get_mut(self.current_scope)
                        .values
                        .insert(var.name.clone(), sym_id);
                    let init_hir =
                        init_hir.map(|expr_id| self.hoist_value_expr(expr_id, &mut out, 0));
                    let stmt_id = self.alloc_stmt(
                        HirStmtKind::LocalDecl {
                            symbol: sym_id,
                            init: init_hir,
                        },
                        var.span,
                    );
                    out.push(stmt_id);
                }
                out
            }
            _ => {
                self.emit_error(
                    DiagCode::UnexpectedToken,
                    decl.span,
                    "declaration is not allowed inside a function body",
                );
                Vec::new()
            }
        }
    }

    pub(super) fn check_condition_decl(
        &mut self,
        decl_id: DeclId,
    ) -> Option<(SymbolId, Vec<HirStmtId>, HirExprId, Span)> {
        let mut stmts = self.check_local_decl(decl_id);
        let last = stmts.pop()?;
        let stmt = self.stage.stmts.get(last).clone();
        if let HirStmtKind::LocalDecl { symbol, init } = stmt.kind {
            let ty = self.stage.symbols.symbols.get(symbol).ty;
            if ty != self.ty_bool {
                self.emit_error(
                    DiagCode::TypeMismatch,
                    stmt.span,
                    "condition declaration must have type `bool`",
                );
            }
            let init_expr = match init {
                Some(e) => e,
                None => {
                    self.emit_error(
                        DiagCode::TypeMismatch,
                        stmt.span,
                        "condition declaration requires an initializer",
                    );
                    self.alloc_expr(
                        HirExprKind::Const(ConstValue::Bool(false)),
                        self.ty_bool,
                        stmt.span,
                    )
                }
            };
            Some((symbol, stmts, init_expr, stmt.span))
        } else {
            None
        }
    }

    fn finish(mut self) {
        let geometry_layout = if self.stage.stage == StageKind::Geometry {
            let span = self
                .geom_layout_span
                .or_else(|| self.stage.entry.map(|id| self.stage.functions.get(id).span))
                .unwrap_or(Span::SYNTHETIC);
            if self.geom_in_prim.is_none() {
                self.emit_error(
                    DiagCode::InvalidLayoutQualifier,
                    span,
                    "geometry shader is missing an input primitive layout qualifier",
                );
            }
            if self.geom_out_prim.is_none() {
                self.emit_error(
                    DiagCode::InvalidLayoutQualifier,
                    span,
                    "geometry shader is missing an output primitive layout qualifier",
                );
            }
            if self.geom_max_vertices.is_none() {
                self.emit_error(
                    DiagCode::InvalidLayoutQualifier,
                    span,
                    "geometry shader is missing a `max_vertices` layout qualifier",
                );
            }
            match (
                self.geom_in_prim,
                self.geom_out_prim,
                self.geom_max_vertices,
            ) {
                (Some(input_prim), Some(output_prim), Some(max_vertices)) => Some(GeometryLayout {
                    input_prim,
                    output_prim,
                    max_vertices,
                    invocations: self.geom_invocations.unwrap_or(1),
                }),
                _ => None,
            }
        } else {
            None
        };

        if self.stage.stage == StageKind::TessEvaluation && self.tess_eval_prim.is_none() {
            let span = self
                .tess_eval_layout_span
                .or_else(|| self.stage.entry.map(|id| self.stage.functions.get(id).span))
                .unwrap_or(Span::SYNTHETIC);
            self.emit_error(
                DiagCode::InvalidLayoutQualifier,
                span,
                "tessellation evaluation shader is missing a primitive mode layout qualifier",
            );
        }

        let tess_eval_layout = self.tess_eval_prim.map(|prim| TessEvalLayout {
            prim,
            spacing: self.tess_eval_spacing.unwrap_or(TessSpacing::Equal),
            order: self.tess_eval_order.unwrap_or(TessOrder::Ccw),
            point_mode: self.tess_eval_point_mode,
        });

        if !self.stage.global_inits.is_empty() {
            let inits = std::mem::take(&mut self.stage.global_inits);
            for (sym_id, init_expr) in inits {
                let rewritten = if self.expr_contains_stmt_builtin(init_expr) {
                    self.wrap_global_init_in_helper(init_expr)
                } else {
                    init_expr
                };
                self.stage.global_inits.push((sym_id, rewritten));
            }
        }

        self.stage.geometry_layout = geometry_layout;
        self.stage.tess_eval_layout = tess_eval_layout;
        self.finalize_builtin_interfaces();

        if !self.deferred_func_diags.is_empty() {
            let mut scratch = DiagnosticBag::new(4);
            let reach = analyze_stage_reachability(self.stage, self.limits, &mut scratch);
            let mut first_suppressed = None;
            for (fid, func_diags) in std::mem::take(&mut self.deferred_func_diags) {
                if reach.reachable_funcs.contains(&fid) {
                    self.diags.extend(func_diags);
                } else {
                    for span in func_diags
                        .into_iter()
                        .filter(|diag| diag.code == DiagCode::UndeclaredIdentifier)
                        .filter_map(|diag| diag.span)
                    {
                        first_suppressed =
                            Some(first_suppressed.map_or(span, |prev: Span| prev.min(span)));
                    }
                }
            }
            if let Some(span) = first_suppressed {
                self.warn_leniency(
                    DialectLeniency::WrongStageBuiltinInUnreachableFunction,
                    span,
                    "ignoring an unavailable-stage built-in in an unreachable function",
                );
            }
        }
    }
}

fn unwrap_image_format_access(
    mut ty: TypeId,
    types: &TypeArena,
) -> Option<(ImageFormat, StorageAccess)> {
    while let Some(elem) = types.get(ty).elem_ty() {
        ty = elem;
    }
    match types.get(ty) {
        Type::Image { format, access, .. } => Some((*format, *access)),
        _ => None,
    }
}

fn builtin_instance_block(builtin: BuiltinVar) -> Option<BuiltinBlock> {
    match builtin {
        BuiltinVar::GlIn => Some(BuiltinBlock::VertexInput),
        BuiltinVar::GlOut => Some(BuiltinBlock::VertexOutput),
        _ => None,
    }
}

fn collect_active_distance(
    types: &TypeArena,
    active: &mut BTreeMap<Option<BuiltinBlock>, Vec<(u32, Span)>>,
    member: &BuiltinMember,
    ty: TypeId,
    span: Span,
) {
    if matches!(member.name.as_str(), "gl_ClipDistance" | "gl_CullDistance")
        && let Type::Array {
            size: ArraySize::Constant(length),
            ..
        } = *types.get(ty)
    {
        active.entry(member.block).or_default().push((length, span));
    }
}

fn block_layout_rule(name: &str) -> Option<LayoutRule> {
    match name {
        "std140" => Some(LayoutRule::Std140),
        "std430" => Some(LayoutRule::Std430),
        "shared" => Some(LayoutRule::Shared),
        "packed" => Some(LayoutRule::Packed),
        _ => None,
    }
}

fn storage_qual_name(q: StorageQual) -> &'static str {
    match q {
        StorageQual::Const => "const",
        StorageQual::In => "in",
        StorageQual::Out => "out",
        StorageQual::InOut => "inout",
        StorageQual::Uniform => "uniform",
        StorageQual::Buffer => "buffer",
        StorageQual::Shared => "shared",
        StorageQual::Attribute => "attribute",
        StorageQual::Varying => "varying",
        StorageQual::PatchIn => "patch in",
        StorageQual::PatchOut => "patch out",
    }
}

fn map_interp_sampling(
    interp: Option<InterpQual>,
    aux: Option<AuxQual>,
) -> (Option<Interpolation>, Option<Sampling>) {
    let i = interp.map(|q| match q {
        InterpQual::Smooth => Interpolation::Perspective,
        InterpQual::Flat => Interpolation::Flat,
        InterpQual::NoPerspective => Interpolation::Linear,
    });
    let s = aux.map(|q| match q {
        AuxQual::Centroid => Sampling::Centroid,
        AuxQual::Sample => Sampling::Sample,
    });
    (i, s)
}

fn type_location_slots(ty: TypeId, types: &TypeArena, depth: usize) -> Option<u32> {
    if depth > 64 {
        return None;
    }
    match types.get(ty) {
        Type::Void
        | Type::CombinedSampler { .. }
        | Type::Texture { .. }
        | Type::SamplerObject { .. }
        | Type::Image { .. }
        | Type::Atomic(_) => Some(1),
        Type::Scalar(_) => Some(1),
        Type::Vector { scalar, size } => {
            if *scalar == ScalarTy::F64 && size.count() > 2 {
                Some(2)
            } else {
                Some(1)
            }
        }
        Type::Matrix { scalar, cols, rows } => {
            let col_slots = if *scalar == ScalarTy::F64 && rows.count() > 2 {
                2u32
            } else {
                1u32
            };
            cols.count().checked_mul(col_slots)
        }
        Type::Array { elem, size, .. } => {
            let elem_slots = type_location_slots(*elem, types, depth + 1)?;
            match *size {
                ArraySize::Constant(n) => n.checked_mul(elem_slots),
                ArraySize::Runtime => Some(elem_slots),
            }
        }
        Type::Struct(def) => {
            let mut total = 0u32;
            for f in &def.fields {
                let s = type_location_slots(f.ty, types, depth + 1)?;
                total = total.checked_add(s)?;
            }
            Some(total.max(1))
        }
    }
}

fn component_width(ty: TypeId, types: &TypeArena) -> u32 {
    match types.get(ty) {
        Type::Scalar(ScalarTy::F64) => 2,
        Type::Scalar(_) => 1,
        Type::Vector {
            scalar: ScalarTy::F64,
            size,
        } => size.count().saturating_mul(2).min(4),
        Type::Vector { size, .. } => size.count(),
        _ => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hir::Coercion;
    use crate::stage::Profile;
    use crate::test_util::{
        BackendCheckOpts, check_stage_src, compile_stage, compile_stages, parse_stage_src,
        stage_src, try_compile_stages, validate_compiled_program,
    };

    fn stage_symbol<'a>(stage: &'a TypedStage, name: &str) -> &'a Symbol {
        stage
            .symbols
            .symbols
            .iter()
            .find_map(|(_, sym)| (sym.name == name).then_some(sym))
            .unwrap_or_else(|| panic!("missing symbol {name}"))
    }

    fn assert_array_length(stage: &TypedStage, ty: TypeId, expected: u32) -> TypeId {
        let Type::Array { elem, size, .. } = *stage.types.get(ty) else {
            panic!("expected an array, got {:?}", stage.types.get(ty));
        };
        assert_eq!(size, ArraySize::Constant(expected));
        elem
    }

    fn strict_env() -> Environment {
        Environment {
            dialect: crate::pp::DialectPolicy::strict(),
            ..Environment::default()
        }
    }

    #[test]
    fn constant_subscript_bounds_are_checked_at_the_operand() {
        let cases = [
            ("vec2", "vec2(1)", "2", Some((2, 2))),
            ("mat2x3", "mat2x3(1)", "2", Some((2, 2))),
            ("float[3]", "float[3](1, 2, 3)", "3", Some((3, 3))),
            ("vec4", "vec4(1)", "-1", Some((-1, 4))),
            ("vec2", "vec2(1)", "4294967295u", Some((4294967295i64, 2))),
            ("vec2", "vec2(1)", "1", None),
            ("vec2", "vec2(1)", "i", None),
        ];
        for (ty, init, index, expected) in cases {
            let component = if ty == "mat2x3" { ".x" } else { "" };
            let src = format!(
                "#version 460 core\nlayout(location=0) out vec4 c;\nvoid main() {{\n  {ty} v = {init}; int i = 2;\n  c = vec4(v[{index}]{component});\n}}"
            );
            let (_, diags) = check_stage_src(
                StageKind::Fragment,
                &src,
                &Environment::default(),
                &Limits::default(),
            );
            let errors: Vec<_> = diags
                .as_slice()
                .iter()
                .filter(|d| d.severity == Severity::Error)
                .collect();
            if let Some((index, length)) = expected {
                assert_eq!(errors.len(), 1, "{src}: {errors:?}");
                let error = errors[0];
                assert_eq!(error.code, DiagCode::InvalidArraySize);
                assert_eq!((error.line, error.column), (5, 14));
                assert_eq!(
                    error.message,
                    format!("constant index {index} is outside [0, {length})")
                );
            } else {
                assert!(errors.is_empty(), "{src}: {errors:?}");
            }
        }
    }

    #[test]
    fn required_array_and_layout_values_use_final_unsigned_result() {
        let source = "#version 460 core\nfloat a[0xffffffffu + 2u];\nlayout(location = 0xffffffffu + 2u) out vec4 c;\nvoid main() { c = vec4(1); }";
        let limits = Limits::default();
        let (typed, diags) = check_stage_src(
            StageKind::Fragment,
            source,
            &Environment::default(),
            &limits,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_array_length(&typed, stage_symbol(&typed, "a").ty, 1);
        assert_eq!(stage_symbol(&typed, "c").binding.location, Some(1));
        for (bound, code) in [
            ("-1", DiagCode::InvalidArraySize),
            ("0xffffffffu + 1u", DiagCode::InvalidArraySize),
            ("0xffffffffu - 1u", DiagCode::TypeTooLarge),
        ] {
            let src = format!("#version 460 core\nfloat a[{bound}];\nvoid main() {{}}");
            let (_, diags) =
                check_stage_src(StageKind::Fragment, &src, &Environment::default(), &limits);
            assert!(
                diags
                    .as_slice()
                    .iter()
                    .any(|d| d.code == code && d.line == 2),
                "{src}: {:?}",
                diags.as_slice()
            );
        }
        let (_, diags) = check_stage_src(
            StageKind::Fragment,
            "#version 460 core\nlayout(location = -1) out vec4 c;\nvoid main() {}",
            &Environment::default(),
            &limits,
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::LocationOverflow && d.line == 2),
            "{:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn caller_limits_and_required_builtin_calls_supply_source_constants() {
        let mut env = Environment::default();
        env.glsl_limits.max_draw_buffers = 3;
        env.glsl_limits.max_compute_work_group_size = [64, 5, 1];
        let src = "#version 460 core\nfloat draw[gl_MaxDrawBuffers];\nfloat group[gl_MaxComputeWorkGroupSize.y];\nconst int N = int(length(vec2(3,4))); float a[N];\nlayout(location = gl_MaxComputeWorkGroupSize.y) out vec4 c;\nvoid main() {}";
        let limits = Limits::default();
        let (typed, diags) = check_stage_src(StageKind::Fragment, src, &env, &limits);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        for (name, size) in [("draw", 3), ("group", 5), ("a", 5)] {
            assert_array_length(&typed, stage_symbol(&typed, name).ty, size);
        }
        assert_eq!(stage_symbol(&typed, "c").binding.location, Some(5));
        assert_eq!(
            stage_symbol(&typed, "N").const_init,
            Some(ConstValue::I32(5))
        );
        let cases = [
            (
                "float a[gl_MaxVertexImageUniforms];",
                DiagCode::InvalidArraySize,
            ),
            (
                "const int gl_MaxDrawBuffers = 7;",
                DiagCode::RedeclaredIdentifier,
            ),
        ];
        for (declaration, code) in cases {
            let src = format!("#version 460 core\n{declaration}\nvoid main() {{}}");
            let (_, diags) = check_stage_src(StageKind::Fragment, &src, &env, &limits);
            assert!(
                diags
                    .as_slice()
                    .iter()
                    .any(|d| d.code == code && d.line == 2),
                "{src}: {:?}",
                diags.as_slice()
            );
        }
    }

    #[test]
    fn block_layout_policy_uses_the_authored_or_inherited_rule() {
        let cases = [
            ("", "layout(shared) uniform", Some(2)),
            ("layout(packed) buffer;\n", "buffer", Some(3)),
            ("", "uniform", Some(2)),
            ("layout(packed) uniform;\n", "layout(std140) uniform", None),
            ("", "layout(std430) buffer", None),
        ];
        for (default_rule, block, line) in cases {
            let src = format!(
                "#version 460 core\n{default_rule}{block} B {{ vec4 value; }};\nvoid main() {{}}"
            );
            for (env, denied) in [(Environment::default(), false), (strict_env(), true)] {
                let (_, diags) = check_stage_src(StageKind::Vertex, &src, &env, &Limits::default());
                let code = if denied {
                    DiagCode::UnsupportedFeature
                } else {
                    DiagCode::DialectLeniency(DialectLeniency::SharedPackedAsStd140)
                };
                let got = diags
                    .as_slice()
                    .iter()
                    .find(|d| d.code == code)
                    .map(|d| d.line);
                assert_eq!(got, line, "{src}: {:?}", diags.as_slice());
                assert_eq!(
                    diags.has_errors(),
                    denied && line.is_some(),
                    "{src}: {:?}",
                    diags.as_slice()
                );
            }
        }
    }

    #[test]
    fn texture_operand_policy_uses_the_selected_signature_and_authored_operands() {
        let cases = [
            (
                "textureOffset(s, vec2(0), ivec2(i))",
                Some(DialectLeniency::DynamicTextureOffset),
                Some(DiagCode::NotConstExpr),
            ),
            ("textureGatherOffset(s, vec2(0), ivec2(i))", None, None),
            (
                "textureGatherOffsets(s, vec2(0), offsets)",
                Some(DialectLeniency::DynamicTextureOffset),
                Some(DiagCode::NotConstExpr),
            ),
            (
                "textureGather(s, vec2(0), i)",
                Some(DialectLeniency::DynamicGatherComponent),
                Some(DiagCode::NotConstExpr),
            ),
            (
                "textureGather(s, vec2(0), 4)",
                None,
                Some(DiagCode::ComponentOverflow),
            ),
            ("textureGather(shadowTex, vec2(0), float(i))", None, None),
            ("textureOffset(s, vec2(0), ivec2(-2, 3))", None, None),
            (
                "textureOffset(s, vec2(0), ivec2(0, 4))",
                None,
                Some(DiagCode::InvalidLayoutQualifier),
            ),
        ];
        for (expr, warning, error) in cases {
            let src = format!(
                "#version 460 core\nuniform sampler2D s; uniform sampler2DShadow shadowTex;\nvoid main() {{\nint i = 1; ivec2 offsets[4];\nvec4 v = {expr};\n}}"
            );
            for (mut env, denied) in [(Environment::default(), false), (strict_env(), true)] {
                env.glsl_limits.min_program_texel_offset = -2;
                env.glsl_limits.max_program_texel_offset = 3;
                let (_, diags) =
                    check_stage_src(StageKind::Fragment, &src, &env, &Limits::default());
                let code = if denied || warning.is_none() {
                    error
                } else {
                    warning.map(DiagCode::DialectLeniency)
                };
                if let Some(code) = code {
                    assert!(
                        diags
                            .as_slice()
                            .iter()
                            .any(|d| d.code == code && d.line == 5 && d.column > 10),
                        "{src}: {:?}",
                        diags.as_slice()
                    );
                }
                assert_eq!(
                    diags.has_errors(),
                    error.is_some() && (denied || warning.is_none()),
                    "{src}: {:?}",
                    diags.as_slice()
                );
            }
        }
    }

    #[test]
    fn only_selected_builtin_restrictions_report_at_use() {
        let limits = Limits::default();
        let source = "#version 460 core\nuniform sampler2D s;\nvoid main() { vec4 v = texture(s, vec2(0)); }";
        for env in [Environment::default(), strict_env()] {
            let (_, diags) = check_stage_src(StageKind::Vertex, source, &env, &limits);
            assert!(diags.is_empty(), "{:?}", diags.as_slice());
        }
        let biased = source.replace("vec2(0))", "vec2(0), 1.0)");
        let (_, diags) =
            check_stage_src(StageKind::Vertex, &biased, &Environment::default(), &limits);
        assert!(diags.as_slice().iter().any(|d| d.code
            == DiagCode::DialectLeniency(DialectLeniency::NonFragmentTextureBias)
            && d.line == 3));
        let (_, diags) = check_stage_src(StageKind::Vertex, &biased, &strict_env(), &limits);
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::NoMatchingOverload
                    && d.message.contains("only in fragment shaders"))
        );

        for (directive, expected) in [
            (
                "",
                Some(DiagCode::DialectLeniency(
                    DialectLeniency::UndeclaredExtensionBuiltin,
                )),
            ),
            ("#extension GL_AMD_shader_trinary_minmax : enable\n", None),
            ("#extension GL_AMD_shader_trinary_minmax : require\n", None),
            (
                "#extension GL_AMD_shader_trinary_minmax : warn\n",
                Some(DiagCode::UnsupportedExtension),
            ),
            (
                "#extension GL_AMD_shader_trinary_minmax : enable\n#extension GL_AMD_shader_trinary_minmax : disable\n",
                Some(DiagCode::DialectLeniency(
                    DialectLeniency::UndeclaredExtensionBuiltin,
                )),
            ),
            (
                "#extension GL_AMD_shader_trinary_minmax : enable\n#extension all : disable\n",
                Some(DiagCode::DialectLeniency(
                    DialectLeniency::UndeclaredExtensionBuiltin,
                )),
            ),
        ] {
            let src = format!(
                "#version 460 core\n{directive}void main() {{ float v = min3(1.0, 2.0, 3.0); }}"
            );
            let (_, diags) =
                check_stage_src(StageKind::Fragment, &src, &Environment::default(), &limits);
            assert!(!diags.has_errors(), "{src}: {:?}", diags.as_slice());
            let got = diags
                .as_slice()
                .iter()
                .find(|d| d.message.contains("min3"))
                .map(|d| d.code);
            assert_eq!(got, expected, "{src}: {:?}", diags.as_slice());
        }
        let late = "#version 460 core\nvoid main() { float v = min3(1.0, 2.0, 3.0); }\n#extension GL_AMD_shader_trinary_minmax : enable";
        let (_, diags) = check_stage_src(StageKind::Fragment, late, &strict_env(), &limits);
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedExtension
                    && d.line == 2
                    && d.severity == Severity::Error),
            "{:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn wrong_stage_deferral_and_const_fallback_report_actual_use() {
        let limits = Limits::default();
        let unused = "#version 460 core\nvoid unused() { vec4 a = gl_FragCoord; }\nvoid main() {}";
        let (_, diags) =
            check_stage_src(StageKind::Vertex, unused, &Environment::default(), &limits);
        assert!(!diags.has_errors());
        assert!(diags.as_slice().iter().any(|d| d.code
            == DiagCode::DialectLeniency(DialectLeniency::WrongStageBuiltinInUnreachableFunction)
            && d.line == 2));
        for (src, env) in [
            (unused.to_owned(), strict_env()),
            (
                unused.replace("main() {}", "main() { unused(); }"),
                Environment::default(),
            ),
        ] {
            let (_, diags) = check_stage_src(StageKind::Vertex, &src, &env, &limits);
            assert!(
                diags
                    .as_slice()
                    .iter()
                    .any(|d| d.code == DiagCode::UndeclaredIdentifier && d.line == 2)
            );
        }
        for env in [Environment::default(), strict_env()] {
            let discard = "#version 460 core\nvoid unused() { discard; }\nvoid main() {}";
            let (_, diags) = check_stage_src(StageKind::Vertex, discard, &env, &limits);
            assert!(diags.is_empty(), "{:?}", diags.as_slice());
        }
        let src = "#version 460 core\nconst float x = 1.0 / 0.0;\nconst float y = x + 1.0;\nvoid main() {}";
        let (_, diags) = check_stage_src(StageKind::Vertex, src, &Environment::default(), &limits);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_eq!(
            diags
                .as_slice()
                .iter()
                .filter(|d| d.code
                    == DiagCode::DialectLeniency(DialectLeniency::NonFiniteConstFallback))
                .count(),
            1
        );
        let (_, diags) = check_stage_src(StageKind::Vertex, src, &strict_env(), &limits);
        assert!(diags.as_slice().iter().any(|d| matches!(
            d.code,
            DiagCode::NonFiniteConstExpr | DiagCode::DivisionByZero
        ) && d.line == 2));
    }

    #[test]
    fn desktop_precision_defaults_validate_top_and_local_types() {
        for (src, line) in [
            (
                "#version 460 core\nprecision highp vec4;\nvoid main() {}",
                2,
            ),
            (
                "#version 460 core\nvoid main() {\nprecision highp uint;\n}",
                3,
            ),
            ("#version 460 core\nfloat x;\nhighp x;\nvoid main() {}", 3),
        ] {
            let (_, diags) = check_stage_src(
                StageKind::Fragment,
                src,
                &Environment::default(),
                &Limits::default(),
            );
            assert!(!diags.has_errors(), "{:?}", diags.as_slice());
            assert!(diags.as_slice().iter().any(|d| d.code
                == DiagCode::DialectLeniency(DialectLeniency::LooseDeclarationSyntax)
                && d.line == line));
            let (_, diags) =
                check_stage_src(StageKind::Fragment, src, &strict_env(), &Limits::default());
            assert!(diags.as_slice().iter().any(|d| matches!(
                d.code,
                DiagCode::InvalidLayoutQualifier | DiagCode::UnexpectedToken
            ) && d.line == line));
        }
        let (_, diags) = check_stage_src(
            StageKind::Fragment,
            "#version 460 core\nprecision highp sampler2D;\nvoid main() { precision highp int; }",
            &strict_env(),
            &Limits::default(),
        );
        assert!(diags.is_empty(), "{:?}", diags.as_slice());
    }

    #[test]
    fn built_in_state_fields_and_length_are_read_only_and_caller_sized() {
        let mut env = Environment::default();
        env.glsl_limits.max_lights = 3;
        let src = "#version 460 compatibility\nvoid main() {\nfloat depth = gl_DepthRange.near;\nvec3 dir = gl_LightSource[2].spotDirection;\nfloat range = gl_LightSource[1].spotCutoff;\nfloat a[gl_LightSource.length()];\n}";
        let (typed, diags) = check_stage_src(StageKind::Fragment, src, &env, &Limits::default());
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_array_length(&typed, stage_symbol(&typed, "a").ty, 3);
        assert!(matches!(
            typed.types.get(stage_symbol(&typed, "dir").ty),
            Type::Vector {
                size: crate::types::VecSize::Three,
                scalar: ScalarTy::F32
            }
        ));
        let bad = src.replace(
            "float depth = gl_DepthRange.near",
            "gl_DepthRange.near = 1.0",
        );
        let (_, diags) = check_stage_src(StageKind::Fragment, &bad, &env, &Limits::default());
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::NotAnLValue && d.line == 3)
        );
    }

    #[test]
    fn builtin_block_outer_extents_follow_stage_layout_and_finalized_hir() {
        for (primitive, vertices) in [
            ("points", 1),
            ("lines", 2),
            ("lines_adjacency", 4),
            ("triangles", 3),
            ("triangles_adjacency", 6),
        ] {
            let src = format!(
                "#version 460 core\nvec4 oldRead() {{ return gl_in[0].gl_Position; }}\nlayout({primitive}) in;\nlayout(points, max_vertices=1) out;\nvoid main() {{ float a[gl_in.length()]; gl_Position = oldRead(); }}"
            );
            let (typed, diags) =
                check_stage_src(StageKind::Geometry, &src, &strict_env(), &Limits::default());
            assert!(!diags.has_errors(), "{src}: {:?}", diags.as_slice());
            assert_array_length(&typed, stage_symbol(&typed, "a").ty, vertices);
            let gl_in_ty = stage_symbol(&typed, "gl_in").ty;
            assert_array_length(&typed, gl_in_ty, vertices);
            assert!(typed.exprs.iter().all(|(_, expr)| {
                !matches!(expr.kind, HirExprKind::Symbol(sym) if typed.symbols.symbols.get(sym).name == "gl_in") || expr.ty == gl_in_ty
            }));
        }
        let src = "#version 460 core\nin gl_PerVertex { vec4 gl_Position; } gl_in[];\nout gl_PerVertex { vec4 gl_Position; } gl_out[];\nlayout(vertices=3) out;\nvoid main() { gl_out[gl_InvocationID].gl_Position = gl_in[0].gl_Position; }";
        let mut env = strict_env();
        env.glsl_limits.max_patch_vertices = 4;
        let (typed, diags) = check_stage_src(StageKind::TessControl, src, &env, &Limits::default());
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_eq!(typed.builtin_block_redeclarations.len(), 2);
        assert_array_length(&typed, stage_symbol(&typed, "gl_in").ty, 4);
        assert_array_length(&typed, stage_symbol(&typed, "gl_out").ty, 3);

        for (src, expected) in [
            (
                src.replace("gl_out[gl_InvocationID]", "gl_out[0]"),
                "gl_InvocationID",
            ),
            (
                src.replace("gl_in[0].gl_Position", "vec4(gl_in[0].gl_PointSize)"),
                "invalid redeclaration of gl_PerVertex",
            ),
            (
                src.replace(
                    "layout(vertices=3) out;",
                    "int n = gl_out.length(); layout(vertices=3) out;",
                ),
                "length requires its stage layout",
            ),
        ] {
            let (_, diags) =
                check_stage_src(StageKind::TessControl, &src, &env, &Limits::default());
            assert!(
                diags
                    .as_slice()
                    .iter()
                    .any(|d| d.code == DiagCode::InvalidLayoutQualifier
                        && d.message.contains(expected)
                        && d.line > 0),
                "{src}: {:?}",
                diags.as_slice()
            );
        }
    }

    #[test]
    fn built_in_arrays_infer_bounds_or_use_one_located_legacy_fallback() {
        let src = "#version 460 compatibility\nout gl_PerVertex { vec4 gl_Position; float gl_ClipDistance[]; float gl_CullDistance[2]; vec4 gl_TexCoord[]; };\nvoid main() { gl_ClipDistance[1] = 1.0; gl_TexCoord[2] = vec4(1); }";
        let env = strict_env();
        let (typed, diags) = check_stage_src(StageKind::Vertex, src, &env, &Limits::default());
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        for (name, length) in [
            ("gl_ClipDistance", 2),
            ("gl_CullDistance", 2),
            ("gl_TexCoord", 3),
        ] {
            assert_array_length(&typed, stage_symbol(&typed, name).ty, length);
        }
        let mut limited_env = env;
        limited_env.glsl_limits.max_combined_clip_and_cull_distances = 3;
        let (_, diags) = check_stage_src(StageKind::Vertex, src, &limited_env, &Limits::default());
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::InvalidArraySize
                    && d.message.contains("gl_MaxCombinedClipAndCullDistances"))
        );

        for use_expr in [
            "gl_ClipDistance[i] = 1.0;",
            "int n = gl_ClipDistance.length();",
            "consume(gl_ClipDistance);",
        ] {
            let src = format!(
                "#version 460 core\nvoid consume(float a[5]) {{}}\nvoid main() {{ int i = 1; {use_expr} }}"
            );
            let (_, diags) =
                check_stage_src(StageKind::Vertex, &src, &strict_env(), &Limits::default());
            assert!(
                diags
                    .as_slice()
                    .iter()
                    .any(|d| d.code == DiagCode::InvalidArraySize && d.line == 3),
                "{src}: {:?}",
                diags.as_slice()
            );
            let mut env = Environment::default();
            env.glsl_limits.max_clip_distances = 5;
            let (typed, diags) = check_stage_src(StageKind::Vertex, &src, &env, &Limits::default());
            assert!(!diags.has_errors(), "{src}: {:?}", diags.as_slice());
            assert!(diags.as_slice().iter().any(|d| d.code
                == DiagCode::DialectLeniency(DialectLeniency::FixedBuiltinArrayExtent)
                && d.line == 3));
            assert_array_length(&typed, stage_symbol(&typed, "gl_ClipDistance").ty, 5);
        }

        let mut env = strict_env();
        env.glsl_limits.max_samples = 65;
        let src = "#version 460 core\nvoid main() { gl_SampleMask[1] = gl_SampleMaskIn[2]; }";
        let (typed, diags) = check_stage_src(StageKind::Fragment, src, &env, &Limits::default());
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_array_length(&typed, stage_symbol(&typed, "gl_SampleMaskIn").ty, 3);
        assert_array_length(&typed, stage_symbol(&typed, "gl_SampleMask").ty, 2);
    }

    #[test]
    fn anonymous_builtin_block_members_keep_interpolation_and_sampling() {
        let source = "#version 460 compatibility\nin gl_PerFragment { flat vec4 gl_Color; centroid noperspective vec4 gl_SecondaryColor; };\nvoid main() {}";
        let (stage, diags) = check_stage_src(
            StageKind::Fragment,
            source,
            &strict_env(),
            &Limits::default(),
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        let primary = stage_symbol(&stage, "gl_Color");
        assert_eq!(primary.interp, Some(Interpolation::Flat));
        let secondary = stage_symbol(&stage, "gl_SecondaryColor");
        assert_eq!(secondary.interp, Some(Interpolation::Linear));
        assert_eq!(secondary.sampling, Some(Sampling::Centroid));
    }

    #[test]
    fn builtin_block_compatibility_is_checked_on_the_selected_declaration_or_member() {
        let limits = Limits::default();
        let fragment = "#version 460 core\nin gl_PerFragment { vec4 gl_Color; };\nvoid main() {}";
        let geometry = "#version 460 core\nlayout(points) in;\nlayout(points, max_vertices=1) out;\nvoid main() { vec4 color = gl_in[0].gl_TexCoord[0]; }";
        for (stage, source, name, line) in [
            (StageKind::Fragment, fragment, "gl_PerFragment", 2),
            (StageKind::Geometry, geometry, "gl_TexCoord", 4),
        ] {
            let (_, denied) = check_stage_src(stage, source, &strict_env(), &limits);
            assert!(
                denied
                    .as_slice()
                    .iter()
                    .any(|d| d.code == DiagCode::UnsupportedFeature
                        && d.message == format!("{name} requires the compatibility profile")
                        && d.line == line),
                "{:?}",
                denied.as_slice()
            );
            let (_, allowed) = check_stage_src(stage, source, &compat_builtins_env(), &limits);
            assert!(!allowed.has_errors(), "{:?}", allowed.as_slice());
            assert!(
                allowed.as_slice().iter().any(|d| d.code
                    == DiagCode::DialectLeniency(DialectLeniency::ForcedCompatibilityBuiltin)
                    && d.message.contains(name)
                    && d.line == line),
                "{:?}",
                allowed.as_slice()
            );
        }
    }

    #[test]
    fn builtin_block_redeclarations_reject_types_prior_uses_and_static_conflicts() {
        let cases = [
            (
                StageKind::Vertex,
                "out gl_PerVertex { vec3 gl_Position; };\nvoid main() {}",
                DiagCode::TypeMismatch,
                "built-in block member",
            ),
            (
                StageKind::Fragment,
                "in gl_PerFragment { vec4 gl_Color; };\nvoid main() { float v = gl_FogFragCoord; }",
                DiagCode::InvalidLayoutQualifier,
                "invalid redeclaration of gl_PerFragment",
            ),
            (
                StageKind::Vertex,
                "vec4 f() { return gl_Position; }\nout gl_PerVertex { vec4 gl_Position; };\nvoid main() {}",
                DiagCode::InvalidLayoutQualifier,
                "invalid redeclaration of gl_PerVertex",
            ),
            (
                StageKind::Vertex,
                "void f() { gl_ClipVertex = vec4(1); }\nvoid main() { gl_ClipDistance[0] = 1.0; }",
                DiagCode::InvalidLayoutQualifier,
                "cannot be used together",
            ),
            (
                StageKind::Fragment,
                "out vec4 c;\nvoid unused() { gl_FragData[0] = vec4(1); }\nvoid main() { c = vec4(1); }",
                DiagCode::InvalidLayoutQualifier,
                "cannot be used together",
            ),
        ];
        for (stage, source, code, message) in cases {
            let source = format!("#version 460 compatibility\n{source}");
            let (_, diags) = check_stage_src(stage, &source, &strict_env(), &Limits::default());
            assert!(
                diags
                    .as_slice()
                    .iter()
                    .any(|d| d.code == code && d.message.contains(message) && d.line > 0),
                "{source}: {:?}",
                diags.as_slice()
            );
        }
    }

    #[test]
    fn stage_constructor_materialization_matches_checker_tree() {
        use crate::sema::expr::{materialize_type_ctor, plan_type_ctor};
        use crate::test_util::empty_stage;
        use crate::types::VecSize::{Four, Three, Two};

        let env = Environment::default();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let (pp, unit) = parse_stage_src(
            StageKind::Fragment,
            "test.glsl",
            "#version 450 core\nstruct Pair { float a; double b; };\nvoid main() {}\n",
            &env,
            &limits,
            &mut diags,
        );
        let mut input_stage = empty_shader_stage(&unit, &pp);
        let mut checker = StageChecker::new(
            &mut input_stage,
            &unit,
            Some(&pp),
            &env,
            &limits,
            &mut diags,
        );
        checker.check_unit();

        let pair = checker.lookup_type("Pair").unwrap();
        let i32_ty = checker.ty_i32;
        let f32_ty = checker.ty_f32;
        let f64_ty = checker.ty_f64;
        let bool_ty = checker.ty_bool;
        let vec2 = checker.stage.types.vec(ScalarTy::F32, Two);
        let ivec2 = checker.stage.types.vec(ScalarTy::I32, Two);
        let vec3 = checker.stage.types.vec(ScalarTy::F32, Three);
        let ivec3 = checker.stage.types.vec(ScalarTy::I32, Three);
        let vec4 = checker.stage.types.vec(ScalarTy::F32, Four);
        let mat2 = checker.stage.types.mat(ScalarTy::F32, Two, Two);
        let mat3 = checker.stage.types.mat(ScalarTy::F32, Three, Three);
        let dmat3 = checker.stage.types.mat(ScalarTy::F64, Three, Three);
        let array = checker.stage.types.array(f32_ty, ArraySize::Constant(2));
        let mut arg =
            |ty, start| checker.alloc_expr(HirExprKind::ZeroValue, ty, Span::new(start, start + 1));
        let i = arg(i32_ty, 10);
        let b = arg(bool_ty, 12);
        let f = arg(f32_ty, 14);
        let v3 = arg(vec3, 16);
        let v4 = arg(vec4, 18);
        let m2 = arg(mat2, 20);
        let m3 = arg(mat3, 22);
        let v2 = arg(vec2, 24);
        let iv2 = arg(ivec2, 26);
        let mut stage = empty_stage(StageKind::Fragment);
        stage.types = checker.stage.types.clone();
        stage.exprs = checker.stage.exprs.clone();
        stage.symbols = checker.stage.symbols.clone();

        let span = Span::new(8, 28);
        for (target, args) in [
            (f32_ty, &[i][..]),
            (f32_ty, &[f]),
            (f64_ty, &[b]),
            (bool_ty, &[f]),
            (f32_ty, &[v3]),
            (i32_ty, &[m2]),
            (vec4, &[i]),
            (ivec3, &[v3]),
            (vec2, &[v4]),
            (vec4, &[i, v4]),
            (vec4, &[m2]),
            (mat2, &[i, v3]),
            (mat2, &[v2, iv2]),
            (mat3, &[f]),
            (dmat3, &[f]),
            (dmat3, &[m2]),
            (mat2, &[m3]),
            (array, &[i, f]),
            (pair, &[i, f]),
        ] {
            let expected = checker.check_type_ctor_for_type(target, args, span);
            let arg_tys: Vec<_> = args.iter().map(|&arg| stage.exprs.get(arg).ty).collect();
            let plan =
                plan_type_ctor(&mut stage.types, target, &arg_tys, limits.max_type_depth).unwrap();
            let actual = materialize_type_ctor(&mut stage, plan, args, &limits, span).unwrap();
            assert_eq!(actual, expected, "target {target:?}, args {args:?}");
            assert_eq!(stage.exprs.get(actual).ty, target);
            assert_eq!(stage.types, checker.stage.types);
            assert_eq!(stage.exprs, checker.stage.exprs);
        }
        assert!(
            !checker.diags.has_errors(),
            "{:?}",
            checker.diags.as_slice()
        );

        let args = [v3, v4];
        let recovered = checker.check_type_ctor_for_type(pair, &args, span);
        assert_eq!(
            checker.stage.exprs.get(recovered).kind,
            HirExprKind::Compose {
                ty: pair,
                components: args.to_vec()
            },
        );
        let diagnostics = checker.diags.as_slice();
        assert_eq!(diagnostics.len(), 2);
        for (diag, arg) in diagnostics.iter().zip(args) {
            assert_eq!(diag.span, Some(checker.stage.exprs.get(arg).span));
            assert_eq!(diag.code, DiagCode::TypeMismatch);
        }
        let plan =
            plan_type_ctor(&mut stage.types, pair, &[vec3, vec4], limits.max_type_depth).unwrap();
        let err = materialize_type_ctor(&mut stage, plan, &args, &limits, span).unwrap_err();
        assert_eq!(err.code, diagnostics[0].code);
        assert_eq!(err.message, diagnostics[0].message);
        assert_eq!(err.arg_index, Some(0));
    }

    #[test]
    fn stage_logical_copy_matches_checker_layout_and_purity() {
        use crate::sema::expr::{OperandConv, materialize_operand_conv, plan_implicit_conversion};
        use crate::test_util::empty_stage;

        let env = Environment::default();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let (pp, unit) = parse_stage_src(
            StageKind::Compute,
            "test.glsl",
            "#version 450 core\n\
             layout(local_size_x = 1) in;\n\
             struct Pair { float a[2]; vec3 v; };\n\
             layout(std140, binding = 0) uniform Ubo { Pair from_uniform; };\n\
             layout(std140, binding = 1) buffer Data { Pair from_storage; };\n\
             void main() {}\n",
            &env,
            &limits,
            &mut diags,
        );
        let mut input_stage = empty_shader_stage(&unit, &pp);
        let mut checker = StageChecker::new(
            &mut input_stage,
            &unit,
            Some(&pp),
            &env,
            &limits,
            &mut diags,
        );
        checker.check_unit();

        let target_ty = checker.lookup_type("Pair").unwrap();
        let uniform = checker.lookup_value("from_uniform").unwrap();
        let storage = checker.lookup_value("from_storage").unwrap();
        let laid_out_ty = checker.stage.symbols.symbols.get(uniform).ty;
        let span = Span::new(80, 85);
        let local = checker.stage.symbols.symbols.alloc(Symbol::new(
            "local",
            laid_out_ty,
            SymbolKind::Local,
            span,
        ));
        let mut volatile = Symbol::new("volatile_local", laid_out_ty, SymbolKind::Local, span);
        volatile.memory.volatile = true;
        let volatile = checker.stage.symbols.symbols.alloc(volatile);

        let mut stage = empty_stage(StageKind::Compute);
        stage.types = checker.stage.types.clone();
        stage.exprs = checker.stage.exprs.clone();
        stage.symbols = checker.stage.symbols.clone();
        for (sym, is_pure) in [
            (uniform, true),
            (local, true),
            (storage, false),
            (volatile, false),
        ] {
            let ty = checker.stage.symbols.symbols.get(sym).ty;
            let expr = checker.alloc_expr(HirExprKind::Symbol(sym), ty, span);
            assert_eq!(
                stage.exprs.alloc(checker.stage.exprs.get(expr).clone()),
                expr
            );
            assert_eq!(
                plan_implicit_conversion(&stage.types, ty, target_ty, limits.max_type_depth)
                    .unwrap(),
                OperandConv::LogicalCopy { target_ty },
            );
            let before_exprs = stage.exprs.len();
            let before_diags = checker.diags.as_slice().len();
            let expected = checker.coerce_to(expr, target_ty, span);
            let actual = materialize_operand_conv(
                &mut stage,
                expr,
                OperandConv::LogicalCopy { target_ty },
                &limits,
                span,
            );
            if is_pure {
                let copied = actual.unwrap();
                assert_eq!(copied, expected);
                let HirExprKind::Compose { ty, components } = &stage.exprs.get(copied).kind else {
                    panic!("expected aggregate composition");
                };
                assert_eq!(*ty, target_ty);
                assert!(matches!(
                    stage.exprs.get(components[0]).kind,
                    HirExprKind::Compose { .. }
                ));
                assert_eq!(checker.diags.as_slice().len(), before_diags);
            } else {
                let err = actual.unwrap_err();
                assert_eq!(expected, expr);
                assert_eq!(stage.exprs.len(), before_exprs);
                let diagnostics = &checker.diags.as_slice()[before_diags..];
                assert_eq!(diagnostics.len(), 1);
                assert_eq!(err.code, DiagCode::UnsupportedFeature);
                assert_eq!(err.code, diagnostics[0].code);
                assert_eq!(err.message, diagnostics[0].message);
                assert_eq!(err.arg_index, None);
                assert_eq!(diagnostics[0].span, Some(span));
            }
            assert_eq!(stage.exprs, checker.stage.exprs);
        }
    }

    #[test]
    fn source_check_applies_environment_defines() {
        let env = Environment {
            defines: vec![crate::pp::MacroDefine::value("TEST_SCALE", "2")],
            ..Environment::default()
        };
        let (typed, diags) = check_stage_src(
            StageKind::Fragment,
            "#version 450 core\nconst int scale = TEST_SCALE;\nvoid main() {}\n",
            &env,
            &Limits::default(),
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert!(typed.symbols.symbols.iter().any(|(_, sym)| {
            sym.name == "scale" && sym.kind == SymbolKind::Const(ConstValue::I32(2))
        }));
    }

    #[test]
    fn source_check_keeps_preprocessor_warnings() {
        let env = Environment {
            dialect: crate::pp::DialectPolicy {
                lenient_conditionals: true,
                ..Default::default()
            },
            ..Environment::default()
        };
        let (_, diags) = check_stage_src(
            StageKind::Fragment,
            "#version 450 core\n#endif\nvoid main() {}\n",
            &env,
            &Limits::default(),
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert!(diags.as_slice().iter().any(|d| {
            d.code == DiagCode::DialectLeniency(DialectLeniency::LenientPreprocessor)
                && d.severity == Severity::Warning
                && d.line == 2
        }));
    }

    #[test]
    fn unbraced_do_while_scope_ends_before_cond() {
        let bad_src = r#"
            #version 450
            void main() {
                do int x = 1; while (x < 3);
            }
        "#;
        let (_typed, diags) = check_stage_src(
            StageKind::Fragment,
            bad_src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UndeclaredIdentifier),
            "expected UndeclaredIdentifier in while cond, got {:?}",
            diags.as_slice()
        );

        let outer_src = r#"
            #version 450
            void main() {
                int x = 0;
                do int x = 1; while (x < 3);
            }
        "#;
        let (_typed, diags) = check_stage_src(
            StageKind::Fragment,
            outer_src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected errors: {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn unbraced_if_else_while_scopes_do_not_leak() {
        let src = r#"
            #version 450
            void main() {
                if (true) int a = 1; else int a = 2;
                while (false) int b = 3;
                int a = 4;
                int b = 5;
            }
        "#;
        let (_typed, diags) = check_stage_src(
            StageKind::Fragment,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected errors: {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn switch_local_const_case_labels() {
        let src = r#"
            #version 450
            void main() {
                const int A = 1;
                const int B = A + 2;
                int s = 0;
                switch (s) {
                    case A:
                    case B:
                        s = 10;
                        break;
                    default:
                        s = 20;
                        break;
                }
            }
        "#;
        let (_typed, diags) = check_stage_src(
            StageKind::Fragment,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected errors: {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn scalar_swizzles_and_matrix_from_single_vec() {
        let src = r#"
            #version 450
            void main() {
                float s = 2.0;
                float s1 = s.x;
                vec3 v = s.xxx;
                vec2 w = 1.0.xx + s1.rr + s.ss;
                mat2 m = mat2(vec4(1.0, 2.0, 3.0, 4.0));
                vec3 b = vec3(true);
                ivec2 r = ivec2(5, 7) % 3;
                vec2 outv = m * w + v.xy + b.xy + vec2(r);
            }
        "#;
        let (_typed, diags) = check_stage_src(
            StageKind::Fragment,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected errors: {:?}",
            diags.as_slice()
        );

        let bad_src = r#"
            #version 450
            void main() {
                vec2 w = 1.0.xy;
            }
        "#;
        let (_typed, diags) = check_stage_src(
            StageKind::Fragment,
            bad_src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::InvalidSwizzle),
            "expected InvalidSwizzle for 1.0.xy, got {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn array_struct_and_initializer_list_ctors_with_conversions() {
        let src = r#"
            #version 450
            struct Pair { float x; vec2 y; };
            void main() {
                float a[3] = { 1, 2, 3 };
                float b[] = float[](1, 2);
                Pair p = { 1, { 2, 3 } };
                Pair q = Pair(1, vec2(2, 3));
                float sum = a[0] + b[1] + p.x + q.y.x;
            }
        "#;
        let (_typed, diags) = check_stage_src(
            StageKind::Fragment,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected errors: {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn non_const_global_init_hoisted() {
        let src = r#"
            #version 450
            uniform float u;
            float g = sin(u);
            void main() {
                float x = g;
            }
        "#;
        let (typed, diags) = check_stage_src(
            StageKind::Fragment,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected errors: {:?}",
            diags.as_slice()
        );
        assert_eq!(typed.global_inits.len(), 1);
    }

    #[test]
    fn direct_and_indirect_recursion_rejected() {
        let direct = r#"
            #version 450
            int f(int n) { return f(n - 1); }
            void main() { int x = f(3); }
        "#;
        let (mut typed, mut diags) = check_stage_src(
            StageKind::Fragment,
            direct,
            &Environment::default(),
            &Limits::default(),
        );
        analyze_stage_reachability(&mut typed, &Limits::default(), &mut diags);
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::RecursionForbidden),
            "expected RecursionForbidden, got {:?}",
            diags.as_slice()
        );

        let indirect = r#"
            #version 450
            int b(int n);
            int a(int n) { return b(n); }
            int b(int n) { return a(n); }
            void main() { int x = a(1); }
        "#;
        let (mut typed, mut diags) = check_stage_src(
            StageKind::Fragment,
            indirect,
            &Environment::default(),
            &Limits::default(),
        );
        analyze_stage_reachability(&mut typed, &Limits::default(), &mut diags);
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::RecursionForbidden),
            "expected RecursionForbidden, got {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn location_and_component_overflow_rejected() {
        let src = r#"
            #version 450
            layout(location = 4294967295u) out mat4 m;
            layout(location = 0, component = 4) out float c;
            void main() {}
        "#;
        let (_typed, diags) = check_stage_src(
            StageKind::Vertex,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::LocationOverflow),
            "expected LocationOverflow, got {:?}",
            diags.as_slice()
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::ComponentOverflow),
            "expected ComponentOverflow, got {:?}",
            diags.as_slice()
        );

        let boundary_ok = r#"
            #version 450
            layout(location = 4294967295u) out vec4 c[1];
            void main() {}
        "#;
        let (_typed, diags) = check_stage_src(
            StageKind::Fragment,
            boundary_ok,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "location u32::MAX with 1 slot should pass sema: {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn storage_buffer_struct_array_assign_both_ways() {
        let src = r#"
            #version 450
            struct StaticLightData {
                uint Color;
                uint Offset;
                uint RangeSize;
                uint Metadata;
            };
            layout(std430, binding = 3) buffer staticLightData {
                StaticLightData StaticLightMap[];
            };
            StaticLightData makeLight(uint c) {
                StaticLightData d;
                d.Color = c;
                d.Offset = 0u;
                d.RangeSize = 1u;
                d.Metadata = 2u;
                return d;
            }
            uint readColor(StaticLightData d) {
                return d.Color;
            }
            void main() {
                StaticLightData lightInfo = StaticLightMap[0];
                uint c = readColor(StaticLightMap[0]);
                bool same = lightInfo == StaticLightMap[0];
                StaticLightData chosen = same ? lightInfo : StaticLightMap[1];
                StaticLightMap[1] = lightInfo;
                StaticLightMap[2] = makeLight(c + chosen.Color);
            }
        "#;
        let (_typed, diags) = check_stage_src(
            StageKind::Compute,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected errors: {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn std140_uniform_block_struct_and_nested_buffer_struct_copy() {
        let src = r#"
            #version 450
            struct Pair {
                float a[2];
                vec3 v;
            };
            layout(std140, binding = 0) uniform Ubo {
                Pair uPair;
            };
            struct Inner {
                uvec2 Bounds[4];
                uint Count;
            };
            struct Outer {
                uint id;
                Inner col;
            };
            layout(std430, binding = 1) buffer Ssbo {
                Outer items[];
            };
            void main() {
                Pair localPair = uPair;
                float s = localPair.a[0] + localPair.v.x;
                Outer localOuter = items[0];
                localOuter.id = uint(s);
                items[1] = localOuter;
            }
        "#;
        let (_typed, diags) = check_stage_src(
            StageKind::Compute,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected errors: {:?}",
            diags.as_slice()
        );
    }

    fn compat_builtins_env() -> Environment {
        let mut env = Environment::default();
        env.dialect.force_compatibility_builtins = true;
        env
    }

    #[test]
    fn force_compatibility_builtins_allows_gl_fog_in_compute_430() {
        let src = r#"
            #version 430
            layout(local_size_x = 1) in;
            void main() {
                vec4 c = gl_Fog.color;
                float d = gl_Fog.density + c.x;
            }
        "#;
        let (_typed, diags_off) = check_stage_src(
            StageKind::Compute,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags_off.has_errors(),
            "expected gl_Fog to be rejected without force_compatibility_builtins"
        );

        let (typed_on, diags_on) = check_stage_src(
            StageKind::Compute,
            src,
            &compat_builtins_env(),
            &Limits::default(),
        );
        assert!(
            !diags_on.has_errors(),
            "unexpected errors with force_compatibility_builtins: {:?}",
            diags_on.as_slice()
        );
        for rule in [
            DialectLeniency::ForcedCompatibilityBuiltin,
            DialectLeniency::ComputeCompatibilityState,
        ] {
            assert_eq!(
                diags_on
                    .as_slice()
                    .iter()
                    .filter(|d| d.code == DiagCode::DialectLeniency(rule))
                    .count(),
                1
            );
        }
        let mut env = compat_builtins_env();
        env.dialect.allow_compute_compatibility_state = false;
        let (_, denied) = check_stage_src(StageKind::Compute, src, &env, &Limits::default());
        assert!(
            denied
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedFeature
                    && d.message == "gl_Fog is unavailable in compute shaders")
        );
        let compat = src.replace("#version 430", "#version 430 compatibility");
        let (_, ordinary) = check_stage_src(
            StageKind::Compute,
            &compat,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(!ordinary.has_errors());
        assert!(
            ordinary.as_slice().iter().all(|d| d.code
                != DiagCode::DialectLeniency(DialectLeniency::ForcedCompatibilityBuiltin))
        );
        assert_eq!(typed_on.version.number, 430);
        assert_eq!(typed_on.version.profile, Profile::Core);
    }

    #[test]
    fn force_compatibility_builtins_allows_texture_matrix_and_multitexcoord_in_vertex_430_core() {
        let src = r#"
            #version 430 core
            void main() {
                vec4 tc = gl_TextureMatrix[0] * gl_MultiTexCoord0;
                gl_Position = tc;
            }
        "#;
        let (_typed, diags_off) = check_stage_src(
            StageKind::Vertex,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags_off.has_errors(),
            "expected gl_TextureMatrix/gl_MultiTexCoord0 to be rejected in 430 core"
        );

        let (typed_on, diags_on) = check_stage_src(
            StageKind::Vertex,
            src,
            &compat_builtins_env(),
            &Limits::default(),
        );
        assert!(
            !diags_on.has_errors(),
            "unexpected errors with force_compatibility_builtins: {:?}",
            diags_on.as_slice()
        );
        assert_eq!(typed_on.version.number, 430);
        assert_eq!(typed_on.version.profile, Profile::Core);
    }

    #[test]
    fn force_compatibility_builtins_allows_shadow2d_in_430() {
        let src = r#"
            #version 430
            uniform sampler2DShadow shadowtex0;
            layout(location = 0) out vec4 color;
            void main() {
                color = shadow2D(shadowtex0, vec3(0.5, 0.5, 0.5));
            }
        "#;
        let (_typed, diags_off) = check_stage_src(
            StageKind::Fragment,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags_off.has_errors(),
            "expected shadow2D to be rejected in 430 without force_compatibility_builtins"
        );

        let (typed_on, diags_on) = check_stage_src(
            StageKind::Fragment,
            src,
            &compat_builtins_env(),
            &Limits::default(),
        );
        assert!(
            !diags_on.has_errors(),
            "unexpected errors with force_compatibility_builtins: {:?}",
            diags_on.as_slice()
        );
        assert_eq!(typed_on.version.number, 430);
        assert_eq!(typed_on.version.profile, Profile::Core);
    }

    #[test]
    fn return_void_call_preserves_callee_and_validates_in_naga() {
        let frag = r#"#version 450 core
layout(location = 0) out vec4 color;
void writeColor() {
    color = vec4(1.0, 0.5, 0.25, 1.0);
}
void main() {
    return writeColor();
}
"#;
        let vert = "#version 450 core\nvoid main() { gl_Position = vec4(0.0); }\n";
        let compiled = compile_stages(
            &[
                stage_src(StageKind::Vertex, "t.vsh", vert),
                stage_src(StageKind::Fragment, "t.fsh", frag),
            ],
            &Environment::default(),
            &Limits::default(),
        );

        let frag_mod = &compiled.stages[&StageKind::Fragment].module;
        validate_compiled_program(&compiled, BackendCheckOpts::default());

        fn block_has_call(block: &naga::Block) -> bool {
            block.iter().any(|stmt| match stmt {
                naga::Statement::Call { .. } => true,
                naga::Statement::Block(inner) => block_has_call(inner),
                naga::Statement::If { accept, reject, .. } => {
                    block_has_call(accept) || block_has_call(reject)
                }
                _ => false,
            })
        }
        let ep = &frag_mod.entry_points[0];
        assert!(
            block_has_call(&ep.function.body),
            "expected writeColor() call to be preserved in entry point body: {:#?}",
            ep.function.body
        );

        let recursive = "#version 450\nvoid f() { return f(); }\nvoid main() { f(); }\n";
        let (mut typed, mut diags) = check_stage_src(
            StageKind::Fragment,
            recursive,
            &Environment::default(),
            &Limits::default(),
        );
        analyze_stage_reachability(&mut typed, &Limits::default(), &mut diags);
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::RecursionForbidden),
            "expected recursion detection through return void_call(), got {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn emit_stream_vertex_validates_stream_argument() {
        let valid = r#"#version 450 core
layout(triangles) in;
layout(triangle_strip, max_vertices = 3) out;
void main() {
    gl_Position = vec4(0.0);
    EmitStreamVertex(0);
    EndStreamPrimitive(0);
}
"#;
        let (_typed, diags) = check_stage_src(
            StageKind::Geometry,
            valid,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "stream 0 should succeed: {:?}",
            diags.as_slice()
        );

        let non_const = "#version 450 core\nlayout(triangles) in;\nlayout(triangle_strip, max_vertices = 3) out;\nvoid main() {\n    int s = 0;\n    EmitStreamVertex(s);\n}\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Geometry,
            non_const,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::NotConstExpr && d.line == 6),
            "expected NotConstExpr at line 6, got {:?}",
            diags.as_slice()
        );

        let negative = "#version 450 core\nlayout(triangles) in;\nlayout(triangle_strip, max_vertices = 3) out;\nvoid main() {\n    EmitStreamVertex(-1);\n}\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Geometry,
            negative,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::InvalidLayoutQualifier && d.line == 5),
            "expected InvalidLayoutQualifier at line 5, got {:?}",
            diags.as_slice()
        );

        let nonzero = "#version 450 core\nlayout(triangles) in;\nlayout(triangle_strip, max_vertices = 3) out;\nvoid main() {\n    EndStreamPrimitive(1);\n}\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Geometry,
            nonzero,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedFeature && d.line == 5),
            "expected UnsupportedFeature at line 5, got {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn multisampled_storage_image_ops_rejected_with_location() {
        let src = "#version 450 core\nlayout(rgba8, binding = 0) uniform image2DMS img;\nvoid main() {\n    imageStore(img, ivec2(0), 0, vec4(1.0));\n    vec4 v = imageLoad(img, ivec2(0), 0);\n    int n = imageSamples(img);\n}\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Compute,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        let unsupported_lines: Vec<u32> = diags
            .as_slice()
            .iter()
            .filter(|d| d.code == DiagCode::UnsupportedFeature)
            .map(|d| d.line)
            .collect();
        assert_eq!(
            unsupported_lines,
            vec![4, 5, 6],
            "expected UnsupportedFeature at lines 4, 5, 6, got {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn switch_statements_and_decls_before_first_case_rejected() {
        let stmt_before = "#version 450\nvoid main() {\n    int x = 0;\n    switch (x) {\n        x = 1;\n        case 0: break;\n    }\n}\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Fragment,
            stmt_before,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UnexpectedToken && d.line == 5),
            "expected UnexpectedToken at line 5, got {:?}",
            diags.as_slice()
        );

        let decl_before = "#version 450\nvoid main() {\n    int x = 0;\n    switch (x) {\n        int y = 2;\n        case 0: x = y; break;\n    }\n}\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Fragment,
            decl_before,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UnexpectedToken && d.line == 5),
            "expected UnexpectedToken at line 5, got {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn unsupported_layout_qualifiers_rejected_with_location() {
        let cases: &[(StageKind, &str, u32)] = &[
            (
                StageKind::Fragment,
                "#version 450\nlayout(origin_upper_left) in vec4 gl_FragCoord;\nvoid main() {}\n",
                2,
            ),
            (
                StageKind::Fragment,
                "#version 450\nlayout(pixel_center_integer) in vec4 gl_FragCoord;\nvoid main() {}\n",
                2,
            ),
            (
                StageKind::Fragment,
                "#version 450\nlayout(origin_upper_left) in;\nvoid main() {}\n",
                2,
            ),
            (
                StageKind::Fragment,
                "#version 450\nlayout(pixel_center_integer) in;\nvoid main() {}\n",
                2,
            ),
            (
                StageKind::Compute,
                "#version 450\nlayout(std140, binding = 0) uniform U { layout(align = 32) float a; };\nvoid main() {}\n",
                2,
            ),
            (
                StageKind::Fragment,
                "#version 450\nlayout(constant_id = 0) const int k = 1;\nvoid main() {}\n",
                2,
            ),
            (
                StageKind::Compute,
                "#version 450\nlayout(local_size_x_id = 0) in;\nvoid main() {}\n",
                2,
            ),
            (
                StageKind::Compute,
                "#version 450\nlayout(local_size_y_id = 1) in;\nvoid main() {}\n",
                2,
            ),
            (
                StageKind::Compute,
                "#version 450\nlayout(local_size_z_id = 2) in;\nvoid main() {}\n",
                2,
            ),
            (
                StageKind::Vertex,
                "#version 450\nlayout(xfb_buffer = 0, xfb_offset = 0) out vec4 v;\nvoid main() { v = vec4(0.0); }\n",
                2,
            ),
            (
                StageKind::Vertex,
                "#version 450\nlayout(xfb_stride = 16) out;\nvoid main() {}\n",
                2,
            ),
            (
                StageKind::Fragment,
                "#version 450\nlayout(input_attachment_index = 0, binding = 0) uniform sampler2D s;\nvoid main() {}\n",
                2,
            ),
            (
                StageKind::Geometry,
                "#version 450\nlayout(triangles) in;\nlayout(triangle_strip, max_vertices = 3, stream = 1) out;\nvoid main() {}\n",
                3,
            ),
            (
                StageKind::Geometry,
                "#version 450\nlayout(triangles) in;\nlayout(triangle_strip, max_vertices = 3) out;\nlayout(stream = 2) out vec4 v;\nvoid main() {}\n",
                4,
            ),
        ];
        for &(stage, src, expected_line) in cases {
            let (_typed, diags) =
                check_stage_src(stage, src, &Environment::default(), &Limits::default());
            assert!(
                diags
                    .as_slice()
                    .iter()
                    .any(|d| d.code == DiagCode::UnsupportedFeature && d.line == expected_line),
                "expected UnsupportedFeature at line {expected_line} for:\n{src}\ngot {:?}",
                diags.as_slice()
            );
        }

        let stream_zero_ok = "#version 450\nlayout(triangles) in;\nlayout(triangle_strip, max_vertices = 3, stream = 0) out;\nlayout(stream = 0) out vec4 v;\nvoid main() { v = vec4(0.0); }\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Geometry,
            stream_zero_ok,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "stream = 0 in geometry shader should succeed: {:?}",
            diags.as_slice()
        );

        let wrong_stage =
            "#version 450\nlayout(early_fragment_tests) in vec4 gl_FragCoord;\nvoid main() {}\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Fragment,
            wrong_stage,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::InvalidLayoutQualifier && d.line == 2),
            "expected InvalidLayoutQualifier for early_fragment_tests on var, got {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn invariant_and_precise_undeclared_name_rejected() {
        let src = "#version 450\ninvariant no_such_var;\nprecise also_missing;\nvoid main() {}\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Vertex,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        let lines: Vec<u32> = diags
            .as_slice()
            .iter()
            .filter(|d| d.code == DiagCode::UndeclaredIdentifier)
            .map(|d| d.line)
            .collect();
        assert_eq!(lines, vec![2, 3], "got {:?}", diags.as_slice());

        let valid =
            "#version 450\ninvariant gl_Position;\nvoid main() { gl_Position = vec4(0.0); }\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Vertex,
            valid,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(!diags.has_errors(), "got {:?}", diags.as_slice());
    }

    #[test]
    fn incomplete_geometry_layout_rejected() {
        let missing_prims = "#version 450\nlayout(max_vertices = 3) out;\nvoid main() {}\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Geometry,
            missing_prims,
            &Environment::default(),
            &Limits::default(),
        );
        let count = diags
            .as_slice()
            .iter()
            .filter(|d| d.code == DiagCode::InvalidLayoutQualifier && d.line == 2)
            .count();
        assert_eq!(
            count,
            2,
            "expected 2 InvalidLayoutQualifier errors (missing in/out prim), got {:?}",
            diags.as_slice()
        );

        let missing_max_verts =
            "#version 450\nlayout(triangles) in;\nlayout(triangle_strip) out;\nvoid main() {}\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Geometry,
            missing_max_verts,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::InvalidLayoutQualifier
                    && d.message.contains("max_vertices")),
            "expected missing max_vertices error, got {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn global_io_initializers_and_conflicting_resource_redeclarations_rejected() {
        let bad_inits = "#version 450\nin float a = 1.0;\nout vec4 b = vec4(1.0);\nshared int c = 0;\nvoid main() {}\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Compute,
            bad_inits,
            &Environment::default(),
            &Limits::default(),
        );
        let lines: Vec<u32> = diags
            .as_slice()
            .iter()
            .filter(|d| d.code == DiagCode::InvalidLayoutQualifier)
            .map(|d| d.line)
            .collect();
        assert_eq!(lines, vec![2, 3, 4], "got {:?}", diags.as_slice());

        let conflict_default =
            "#version 450\nuniform float u = 1.0;\nuniform float u = 2.0;\nvoid main() {}\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Fragment,
            conflict_default,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UniformDefaultMismatch && d.line == 3),
            "expected UniformDefaultMismatch at line 3, got {:?}",
            diags.as_slice()
        );

        let conflict_binding = "#version 450\nlayout(set = 0, binding = 1) uniform sampler2D tex;\nlayout(set = 0, binding = 2) uniform sampler2D tex;\nvoid main() {}\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Fragment,
            conflict_binding,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::InvalidLayoutQualifier && d.line == 3),
            "expected InvalidLayoutQualifier at line 3, got {:?}",
            diags.as_slice()
        );

        let matching_redecl = "#version 450\nlayout(set = 0, binding = 1) uniform sampler2D tex;\nuniform sampler2D tex;\nuniform float u = 1.0;\nuniform float u;\nvoid main() {}\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Fragment,
            matching_redecl,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(!diags.has_errors(), "got {:?}", diags.as_slice());
    }

    #[test]
    fn initializer_lists_require_nested_aggregate_shape() {
        for declaration in ["float value = {1.0};", "mat2 value = {1.0, 2.0, 3.0, 4.0};"] {
            let src = format!("#version 450 core\nvoid main() {{ {declaration} }}\n");
            let (_, diags) = check_stage_src(
                StageKind::Fragment,
                &src,
                &Environment::default(),
                &Limits::default(),
            );
            let [error] = diags.as_slice() else {
                panic!("{declaration}: {:?}", diags.as_slice());
            };
            assert_eq!(error.code, DiagCode::TypeMismatch, "{declaration}");
            assert_eq!(error.line, 2);
        }
    }

    #[test]
    fn local_memory_and_invariant_qualifiers_are_rejected() {
        for declaration in [
            "invariant float value;",
            "coherent float value;",
            "volatile float;",
        ] {
            let src = format!("#version 450 core\nvoid main() {{ {declaration} }}\n");
            let (stage, diags) = check_stage_src(
                StageKind::Fragment,
                &src,
                &Environment::default(),
                &Limits::default(),
            );
            let [error] = diags.as_slice() else {
                panic!("{declaration}: {:?}", diags.as_slice());
            };
            assert_eq!(
                error.code,
                DiagCode::InvalidLayoutQualifier,
                "{declaration}"
            );
            assert_eq!(error.line, 2);
            assert!(
                stage
                    .symbols
                    .symbols
                    .iter()
                    .all(|(_, sym)| sym.name != "value")
            );
        }
    }

    #[test]
    fn local_forbidden_qualifiers_and_unknown_gl_per_vertex_member_rejected() {
        let local_bad = "#version 450\nvoid main() {\n    uniform float a;\n    shared int b;\n    layout(location = 0) float c;\n    flat float d;\n}\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Fragment,
            local_bad,
            &Environment::default(),
            &Limits::default(),
        );
        let lines: Vec<u32> = diags
            .as_slice()
            .iter()
            .filter(|d| d.code == DiagCode::InvalidLayoutQualifier)
            .map(|d| d.line)
            .collect();
        assert_eq!(lines, vec![3, 4, 5, 6], "got {:?}", diags.as_slice());

        let bad_per_vertex = "#version 450\nout gl_PerVertex {\n    vec4 gl_Position;\n    vec4 gl_NotARealMember;\n};\nvoid main() { gl_Position = vec4(0.0); }\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Vertex,
            bad_per_vertex,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::InvalidLayoutQualifier && d.line == 4),
            "expected InvalidLayoutQualifier at line 4, got {:?}",
            diags.as_slice()
        );

        let ok_per_vertex = "#version 450\nout gl_PerVertex {\n    vec4 gl_Position;\n    float gl_PointSize;\n};\nvoid main() { gl_Position = vec4(0.0); gl_PointSize = 1.0; }\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Vertex,
            ok_per_vertex,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(!diags.has_errors(), "got {:?}", diags.as_slice());
    }

    #[test]
    fn std140_aggregate_copy_pure_succeeds_and_impure_errors() {
        let pure_src = r#"#version 450 core
struct Pair {
    float a[2];
    vec3 v;
};
layout(std140, binding = 0) uniform Ubo {
    Pair pairs[4];
};
layout(location = 0) out vec4 color;
void main() {
    int i = 1;
    Pair p = pairs[i + 1];
    Pair q = (i > 0) ? pairs[0] : pairs[1];
    color = vec4(p.a[0] + q.v.x, 0.0, 0.0, 1.0);
}
"#;
        let vert = "#version 450 core\nvoid main() { gl_Position = vec4(0.0); }\n";
        let compiled = compile_stages(
            &[
                stage_src(StageKind::Vertex, "t.vsh", vert),
                stage_src(StageKind::Fragment, "t.fsh", pure_src),
            ],
            &Environment::default(),
            &Limits::default(),
        );
        validate_compiled_program(&compiled, BackendCheckOpts::default());

        let impure_src = "#version 450 core\nstruct Pair { float a[2]; vec3 v; };\nlayout(std140, binding = 0) uniform Ubo { Pair pairs[4]; };\nvoid main() {\n    int i = 0;\n    Pair p = pairs[i++];\n}\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Fragment,
            impure_src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedFeature && d.line == 6),
            "expected UnsupportedFeature at line 6 for impure std140 copy, got {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn std140_aggregate_copy_accepts_effect_free_builtin_ctor_and_sequence_indices() {
        for index in ["min(i, 2)", "int(float(i))", "(i, i + 1)"] {
            let src = format!(
                "#version 450 core\n\
                 struct Pair {{ float a[2]; vec3 v; }};\n\
                 layout(std140, binding = 0) uniform Ubo {{ Pair pairs[4]; }};\n\
                 void main() {{ int i = 1; Pair p = pairs[{index}]; }}\n"
            );
            let (_, diags) = check_stage_src(
                StageKind::Fragment,
                &src,
                &Environment::default(),
                &Limits::default(),
            );
            assert!(!diags.has_errors(), "{index}: {:?}", diags.as_slice());
        }
    }

    #[test]
    fn aggregate_copy_rejects_repeated_storage_and_shared_reads() {
        for (declarations, expr) in [
            (
                "layout(std140, binding = 0) buffer Data { Pair pairs[4]; };",
                "pairs[0]",
            ),
            (
                "layout(std140, binding = 0) volatile buffer Data { Pair pairs[4]; };",
                "pairs[0]",
            ),
            (
                "layout(std140, binding = 0) uniform Ubo { Pair pairs[4]; }; shared int pick;",
                "pairs[pick]",
            ),
        ] {
            let src = format!(
                "#version 450 core\n\
                 layout(local_size_x = 1) in;\n\
                 struct Pair {{ float a[2]; vec3 v; }};\n\
                 {declarations}\n\
                 void main() {{ Pair p = {expr}; }}\n"
            );
            let (_, diags) = check_stage_src(
                StageKind::Compute,
                &src,
                &Environment::default(),
                &Limits::default(),
            );
            let entries = diags.as_slice();
            assert_eq!(
                entries
                    .iter()
                    .filter(|d| d.severity == Severity::Error)
                    .count(),
                1,
                "{declarations}: {entries:?}"
            );
            assert!(
                entries.iter().any(|d| {
                    d.code == DiagCode::UnsupportedFeature
                        && d.line == 5
                        && d.message.contains("non-pure expression")
                }),
                "{declarations}: {entries:?}"
            );
        }
    }

    #[test]
    fn row_major_block_preserves_column_major_member_and_propagates_to_nested_struct() {
        let src = r#"#version 450 core
struct Inner {
    mat2x3 m;
    float pad;
};
layout(std430, row_major, binding = 0) readonly buffer U {
    layout(column_major) mat2x3 col_m;
    mat2x3 row_m;
    Inner nested;
};
layout(row_major) uniform;
layout(std140, column_major, binding = 1) uniform V {
    mat3x4 inherited_col;
    layout(row_major) mat3x4 override_row;
};
layout(location = 0) out vec4 color;
void main() {
    vec3 a = col_m * vec2(1.0, 2.0);
    vec3 b = row_m * vec2(1.0, 2.0);
    vec3 c = nested.m * vec2(1.0, 2.0) + vec3(nested.pad);
    vec4 d = inherited_col * vec3(1.0, 2.0, 3.0) + override_row * vec3(1.0, 2.0, 3.0);
    color = vec4(a + b + c, 1.0) + d;
}
"#;
        let (typed, diags) = check_stage_src(
            StageKind::Fragment,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected errors: {:?}",
            diags.as_slice()
        );

        let find_block = |name: &str| {
            let sym_id = typed
                .globals
                .iter()
                .copied()
                .find(|&id| {
                    matches!(
                        &typed.symbols.symbols.get(id).kind,
                        SymbolKind::UniformBlock { block_name }
                            | SymbolKind::StorageBlock { block_name }
                            if block_name == name
                    )
                })
                .unwrap_or_else(|| panic!("missing block {name}"));
            match typed.types.get(typed.symbols.symbols.get(sym_id).ty) {
                Type::Struct(def) => def.clone(),
                other => panic!("expected struct for block {name}, got {other:?}"),
            }
        };

        let u_def = find_block("U");
        let col_m = &u_def.fields[0];
        let row_m = &u_def.fields[1];
        let nested = &u_def.fields[2];
        assert_eq!(col_m.name, "col_m");
        assert!(!col_m.row_major, "column_major override must stay false");
        assert_eq!(col_m.matrix_stride, Some(16));
        assert_eq!(row_m.name, "row_m");
        assert!(row_m.row_major, "plain matrix must inherit block row_major");
        assert_eq!(row_m.matrix_stride, Some(8));
        assert_eq!(nested.name, "nested");
        assert!(
            nested.row_major,
            "nested struct containing matrix must inherit block row_major"
        );
        match typed.types.get(nested.ty) {
            Type::Struct(inner) => {
                assert!(
                    inner.fields[0].row_major,
                    "nested struct matrix field must be row_major"
                );
                assert_eq!(inner.fields[0].matrix_stride, Some(8));
                assert!(
                    !inner.fields[1].row_major,
                    "matrix-free field in nested struct should not be marked row_major"
                );
            }
            other => panic!("expected nested struct type, got {other:?}"),
        }

        let v_def = find_block("V");
        assert!(
            !v_def.fields[0].row_major,
            "block column_major must override global row_major default"
        );
        assert!(
            v_def.fields[1].row_major,
            "member row_major must override block column_major"
        );

        let vert = "#version 450 core\nvoid main() { gl_Position = vec4(0.0); }\n";
        let compiled = compile_stages(
            &[
                stage_src(StageKind::Vertex, "t.vsh", vert),
                stage_src(StageKind::Fragment, "t.fsh", src),
            ],
            &Environment::default(),
            &Limits::default(),
        );
        validate_compiled_program(&compiled, BackendCheckOpts::default());
    }

    #[test]
    fn formatted_and_conditional_storage_images_match_formatless_user_param() {
        let src = r#"#version 450 core
layout(local_size_x = 1) in;
layout(rgba8, binding = 0) readonly uniform image2D imgA;
layout(rgba8, binding = 1) readonly uniform image2D imgB;
layout(std430, binding = 2) buffer Out { vec4 dst; };
layout(std140, binding = 3) uniform Params { int pick; };
vec4 readImage(readonly image2D target) {
    return imageLoad(target, ivec2(0));
}
void main() {
    dst = readImage(imgA) + readImage(pick > 0 ? imgA : imgB);
}
"#;
        let (_typed, diags) = check_stage_src(
            StageKind::Compute,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "formatted and conditional storage image args should type-check: {:?}",
            diags.as_slice()
        );

        let compiled = compile_stage(
            StageKind::Compute,
            "img.csh",
            src,
            &Environment::default(),
            &Limits::default(),
        );
        validate_compiled_program(&compiled, BackendCheckOpts::default());

        let conflicting_redecl = "#version 450 core\nlayout(local_size_x = 1) in;\nlayout(rgba8, binding = 0) uniform image2D dup;\nlayout(rgba16f, binding = 0) uniform image2D dup;\nvoid main() {}\n";
        let (_typed, diags) = check_stage_src(
            StageKind::Compute,
            conflicting_redecl,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::ImageFormatMismatch && d.line == 4),
            "expected ImageFormatMismatch at line 4, got {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn deep_recursion_below_old_silent_depth_is_rejected() {
        let src = r#"#version 450
int f() {
    double x = f() + 0 + 0 + 0 + 0 + 0 + 0 + 0 + 0u + 0.0 + double(0.0);
    return int(x);
}
void main() {
    int y = f();
}
"#;
        // Binary chain + coercions puts Call(f) at HIR depth 14, past the old 2 * 6 = 12 cutoff.
        let limits = Limits {
            max_parse_depth: 6,
            ..Limits::default()
        };
        let env = Environment::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let (pp, unit) = parse_stage_src(
            StageKind::Fragment,
            "deep_rec.fsh",
            src,
            &env,
            &limits,
            &mut diags,
        );
        let mut typed = check_stage(&unit, &pp, &env, &limits, &mut diags);
        analyze_stage_reachability(&mut typed, &limits, &mut diags);

        assert!(
            !diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::ParseDepthExceeded),
            "unexpected ParseDepthExceeded: {:?}",
            diags.as_slice()
        );
        let rec_count = diags
            .as_slice()
            .iter()
            .filter(|d| d.code == DiagCode::RecursionForbidden)
            .count();
        assert_eq!(
            rec_count,
            1,
            "expected exactly one RecursionForbidden from reachability, got {:?}",
            diags.as_slice()
        );

        let vert = "#version 450 core\nvoid main() { gl_Position = vec4(0.0); }\n";
        let frag =
            "#version 450 core\nint f(int n) { return f(n - 1); }\nvoid main() { int x = f(1); }\n";
        let err = try_compile_stages(
            &[
                stage_src(StageKind::Vertex, "t.vsh", vert),
                stage_src(StageKind::Fragment, "t.fsh", frag),
            ],
            &env,
            &Limits::default(),
        )
        .expect_err("recursive shader must fail");
        let prog_rec_count = err
            .diagnostics
            .iter()
            .filter(|d| d.code == DiagCode::RecursionForbidden)
            .count();
        assert_eq!(
            prog_rec_count, 1,
            "expected no duplicate RecursionForbidden in compile_program, got {:?}",
            err.diagnostics
        );
    }

    #[test]
    fn subgroup_barrier_uses_execution_subgroup_only_mask() {
        let src = r#"#version 450 core
layout(local_size_x = 1) in;
void main() {
    subgroupBarrier();
}
"#;
        let (typed, diags) = check_stage_src(
            StageKind::Compute,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected errors for subgroupBarrier(): {:?}",
            diags.as_slice()
        );
        let entry = typed.entry.expect("entry point missing");
        let masks: Vec<crate::hir::BarrierMask> = typed
            .functions
            .get(entry)
            .body
            .iter()
            .filter_map(|&sid| match typed.stmts.get(sid).kind {
                HirStmtKind::Barrier(mask) => Some(mask),
                _ => None,
            })
            .collect();
        assert_eq!(
            masks,
            vec![crate::hir::BarrierMask {
                execution_workgroup: false,
                memory_workgroup: false,
                memory_storage: false,
                memory_texture: false,
                execution_subgroup: true,
            }]
        );
    }

    #[test]
    fn type_dimension_walk_reports_depth_before_checking_nested_dimensions() {
        let (_, diags) = check_stage_src(
            StageKind::Fragment,
            "#version 450 core\nstruct Outer { int[missing_size] value; };\nvoid main() {}\n",
            &Environment::default(),
            &Limits {
                max_type_depth: 0,
                ..Limits::default()
            },
        );
        let [error] = diags.as_slice() else {
            panic!("{:?}", diags.as_slice());
        };
        assert_eq!(error.code, DiagCode::TypeDepthExceeded);
        assert_eq!(error.line, 2);
    }

    #[test]
    fn apply_array_dims_emits_single_diagnostic_per_error() {
        let cases = [
            (
                "#version 450 core\nvoid a[2];\nvoid main() {}\n",
                DiagCode::TypeMismatch,
                "array element type cannot be void",
            ),
            (
                "#version 450 core\nfloat a[0];\nvoid main() {}\n",
                DiagCode::InvalidArraySize,
                "array size must be greater than zero",
            ),
            (
                "#version 450 core\nfloat[0] a;\nvoid main() {}\n",
                DiagCode::InvalidArraySize,
                "array size must be greater than zero",
            ),
            (
                "#version 450 core\nfloat a[-1];\nvoid main() {}\n",
                DiagCode::InvalidArraySize,
                "array size must be a positive constant integer expression",
            ),
            (
                "#version 450 core\nvoid main() { int n = 2; float a[n]; }\n",
                DiagCode::InvalidArraySize,
                "array size must be a positive constant integer expression",
            ),
            (
                "#version 450 core\nfloat a[1.5];\nvoid main() {}\n",
                DiagCode::InvalidArraySize,
                "array size must be an integer constant expression",
            ),
            (
                "#version 450 core\nfloat[1.5] a;\nvoid main() {}\n",
                DiagCode::InvalidArraySize,
                "array size must be an integer constant expression",
            ),
            (
                "#version 450 core\nfloat a[missing];\nvoid main() {}\n",
                DiagCode::UndeclaredIdentifier,
                "undeclared identifier `missing`",
            ),
            (
                "#version 450 core\nfloat a[];\nvoid main() {}\n",
                DiagCode::InvalidArraySize,
                "array dimension size must be specified",
            ),
            (
                "#version 450 core\nfloat a[2][];\nvoid main() {}\n",
                DiagCode::InvalidArraySize,
                "only the outermost array dimension may be unsized",
            ),
            (
                "#version 450 core\nfloat[] a[2];\nvoid main() {}\n",
                DiagCode::InvalidArraySize,
                "only the outermost array dimension may be unsized",
            ),
        ];
        for (src, expected_code, expected_msg) in cases {
            let (_typed, diags) = check_stage_src(
                StageKind::Fragment,
                src,
                &Environment::default(),
                &Limits::default(),
            );
            assert_eq!(
                diags.as_slice().len(),
                1,
                "expected exactly 1 diagnostic for `{src}`, got {:?}",
                diags.as_slice()
            );
            assert_eq!(
                diags.as_slice()[0].code,
                expected_code,
                "wrong diagnostic code for `{src}`: {:?}",
                diags.as_slice()
            );
            assert!(
                diags.as_slice()[0].message.contains(expected_msg),
                "wrong diagnostic message for `{src}`: {:?}",
                diags.as_slice()
            );
        }
    }

    #[test]
    fn operator_domain_and_conversion_rules() {
        let rejected_int_ops = [
            "float x = 1.0 % 2;",
            "float x = 1 % 2.0;",
            "double x = 1.0lf % 2;",
            "double x = 1 % 2.0lf;",
            "float x = 1.0 << 1;",
            "int x = 1 << 1.0;",
            "double x = 1.0lf << 1;",
            "int x = 1 << 1.0lf;",
            "float x = 1.0 >> 1;",
            "int x = 1 >> 1.0;",
            "double x = 1.0lf >> 1;",
            "int x = 1 >> 1.0lf;",
            "float x = 1.0 & 1;",
            "int x = 1 & 1.0;",
            "double x = 1.0lf & 1;",
            "int x = 1 & 1.0lf;",
            "float x = 1.0 | 1;",
            "int x = 1 | 1.0;",
            "double x = 1.0lf | 1;",
            "int x = 1 | 1.0lf;",
            "float x = 1.0 ^ 1;",
            "int x = 1 ^ 1.0;",
            "double x = 1.0lf ^ 1;",
            "int x = 1 ^ 1.0lf;",
            "float x = ~1.0;",
            "double x = ~1.0lf;",
            "vec2 x = ~vec2(1.0);",
            "float f = 1.0; f %= 2;",
            "int i = 1; i %= 2.0;",
            "double d = 1.0lf; d %= 2;",
            "int i = 1; i %= 2.0lf;",
            "float f = 1.0; f <<= 1;",
            "int i = 1; i <<= 1.0;",
            "double d = 1.0lf; d <<= 1;",
            "int i = 1; i <<= 1.0lf;",
            "float f = 1.0; f >>= 1;",
            "int i = 1; i >>= 1.0;",
            "double d = 1.0lf; d >>= 1;",
            "int i = 1; i >>= 1.0lf;",
            "float f = 1.0; f &= 1;",
            "int i = 1; i &= 1.0;",
            "double d = 1.0lf; d &= 1;",
            "int i = 1; i &= 1.0lf;",
            "float f = 1.0; f |= 1;",
            "int i = 1; i |= 1.0;",
            "double d = 1.0lf; d |= 1;",
            "int i = 1; i |= 1.0lf;",
            "float f = 1.0; f ^= 1;",
            "int i = 1; i ^= 1.0;",
            "double d = 1.0lf; d ^= 1;",
            "int i = 1; i ^= 1.0lf;",
        ];
        for body in rejected_int_ops {
            let src = format!("#version 450 core\nvoid main() {{ {body} }}\n");
            let (_typed, diags) = check_stage_src(
                StageKind::Fragment,
                &src,
                &Environment::default(),
                &Limits::default(),
            );
            assert!(
                diags
                    .as_slice()
                    .iter()
                    .any(|d| d.code == DiagCode::TypeMismatch),
                "expected TypeMismatch for `{body}`, got {:?}",
                diags.as_slice()
            );
        }

        let rejected_logic_ops = [
            "bool b = 1 && true;",
            "bool b = true && 1;",
            "bool b = 1.0 || false;",
            "bool b = false || 1u;",
            "bool b = 1 ^^ true;",
            "bool b = true ^^ 1.0lf;",
            "bool b = !1;",
            "bool b = !1u;",
            "bool b = !1.0;",
            "bool b = !bvec2(true);",
        ];
        for body in rejected_logic_ops {
            let src = format!("#version 450 core\nvoid main() {{ {body} }}\n");
            let (_typed, diags) = check_stage_src(
                StageKind::Fragment,
                &src,
                &Environment::default(),
                &Limits::default(),
            );
            assert!(
                diags
                    .as_slice()
                    .iter()
                    .any(|d| d.code == DiagCode::TypeMismatch),
                "expected TypeMismatch for `{body}`, got {:?}",
                diags.as_slice()
            );
        }

        let rejected_bool_arith = [
            "int x = true + 1;",
            "int x = 1 + true;",
            "float x = false - 1.0;",
            "uint x = true * 2u;",
            "double x = 2.0lf / true;",
            "bool b = true < 1;",
            "bool b = 1.0 >= false;",
            "bool b = true == 1;",
            "bool b = 1u != false;",
            "bool b = true; b = +b;",
            "bool b = true; b = -b;",
            "bool b = true; ++b;",
            "mat2 m = mat2(1.0) + true;",
            "vec2 v = mat2(1.0) * bvec2(true);",
        ];
        for body in rejected_bool_arith {
            let src = format!("#version 450 core\nvoid main() {{ {body} }}\n");
            let (_typed, diags) = check_stage_src(
                StageKind::Fragment,
                &src,
                &Environment::default(),
                &Limits::default(),
            );
            assert!(
                diags
                    .as_slice()
                    .iter()
                    .any(|d| d.code == DiagCode::TypeMismatch),
                "expected TypeMismatch for `{body}`, got {:?}",
                diags.as_slice()
            );
        }

        // Mixed int/uint shifts preserve LHS type; bitwise & widens to uint via implicit conversion.
        let valid_mixed = r#"#version 450 core
void main() {
    int si = 1 << 2u;
    uint su = 1u >> 2;
    si <<= 1u;
    su >>= 1;
    uint bi = 1 & 2u;
    uint bu = 2u | 1;
    uint bx = 1 ^ 2u;
    uint bm = 5 % 2u;
    vec2 mv = mat2(1.0) * ivec2(1, 2);
    dvec2 dv = dmat2(1.0lf) * vec2(1.0, 2.0);
    dmat2 dm = mat2(1.0) + 1.0lf;
}
"#;
        let (_typed, diags) = check_stage_src(
            StageKind::Fragment,
            valid_mixed,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected errors for valid mixed shifts/bitwise/matrix ops: {:?}",
            diags.as_slice()
        );

        // GLSL 4.60 implicit conversions are currently uniform across versions (matching 81fdf097a2f).
        for src in [
            "#version 330 core\nvoid main() { int a = 1; uint b = 2u; uint c = a & b; }\n",
            "#version 330 core\nvoid main() { uint u = 1; }\n",
            "#version 110\nvoid main() { float f = 1; }\n",
        ] {
            let (_typed, diags) = check_stage_src(
                StageKind::Fragment,
                src,
                &Environment::default(),
                &Limits::default(),
            );
            assert!(
                !diags.has_errors(),
                "expected uniform GLSL 4.60 implicit conversion behavior for `{src}`: {:?}",
                diags.as_slice()
            );
        }
    }

    #[test]
    fn stmt_builtins_lowered_in_all_statement_positions() {
        let compute_src = r#"#version 450 core
layout(local_size_x = 1) in;
layout(rgba16f, binding = 0) uniform image2D img;
layout(r32ui, binding = 1) uniform uimage2D atom;
layout(std140, binding = 2) uniform Params { int pick; };

void helper(bool cond) {
    return cond ? (barrier(), imageStore(img, ivec2(0), vec4(1.0))) : memoryBarrier();
}

void main() {
    bool c = pick > 0;
    imageStore(img, ivec2(0), vec4(0.0));
    barrier();
    imageAtomicAdd(atom, ivec2(0), 1u);

    imageStore(img, ivec2(1), vec4(1.0)), memoryBarrier(), imageAtomicMax(atom, ivec2(0), 2u);

    c ? imageStore(img, ivec2(2), vec4(2.0)) : subgroupBarrier();
    c ? imageAtomicAdd(atom, ivec2(0), 3u) : imageAtomicOr(atom, ivec2(0), 4u);
    (memoryBarrier(), c) ? (barrier(), imageStore(img, ivec2(3), vec4(3.0))) : memoryBarrierShared();

    int i;
    for (
        imageStore(img, ivec2(4), vec4(4.0)), i = 0;
        i < 2;
        barrier(), imageAtomicAdd(atom, ivec2(0), 1u), i++
    ) {
        helper(c);
    }

    for (i = 0; i < 1; c ? imageStore(img, ivec2(5), vec4(5.0)) : memoryBarrierImage()) {
        i++;
    }
}
"#;
        let (typed, diags) = check_stage_src(
            StageKind::Compute,
            compute_src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected sema errors: {:?}",
            diags.as_slice()
        );

        let mut image_store_stmts = 0usize;
        let mut barrier_stmts = 0usize;
        let mut top_level_atomic_stmts = 0usize;
        for (_, stmt) in typed.stmts.iter() {
            match &stmt.kind {
                HirStmtKind::ImageStore { .. } => image_store_stmts += 1,
                HirStmtKind::Barrier(_) => barrier_stmts += 1,
                HirStmtKind::Expr(eid) => {
                    if let HirExprKind::Call {
                        target: CallTarget::Builtin(b),
                        ..
                    } = typed.exprs.get(*eid).kind
                        && b.is_image_atomic()
                    {
                        top_level_atomic_stmts += 1;
                    }
                }
                _ => {}
            }
        }
        assert_eq!(
            image_store_stmts, 7,
            "expected all 7 imageStore calls lowered to statements"
        );
        assert_eq!(
            barrier_stmts, 10,
            "expected all 10 barrier calls lowered to statements"
        );
        assert_eq!(
            top_level_atomic_stmts, 5,
            "expected all 5 discarded imageAtomic calls as top-level Expr statements"
        );

        assert_no_nested_stmt_builtins(&typed);

        let compiled = compile_stage(
            StageKind::Compute,
            "t.csh",
            compute_src,
            &Environment::default(),
            &Limits::default(),
        );
        validate_compiled_program(
            &compiled,
            BackendCheckOpts::with_capabilities(
                naga::valid::Capabilities::SUBGROUP
                    | naga::valid::Capabilities::SUBGROUP_BARRIER
                    | naga::valid::Capabilities::TEXTURE_ATOMIC,
            ),
        );

        let geom_src = r#"#version 450 core
layout(triangles) in;
layout(triangle_strip, max_vertices = 3) out;
void main() {
    for (int i = 0; i < 3; EmitVertex(), i++) {
        gl_Position = gl_in[i].gl_Position;
    }
    true ? EndPrimitive() : EndStreamPrimitive(0);
}
"#;
        let (geom_typed, geom_diags) = check_stage_src(
            StageKind::Geometry,
            geom_src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !geom_diags.has_errors(),
            "unexpected geometry sema errors: {:?}",
            geom_diags.as_slice()
        );
        let emit_cnt = geom_typed
            .stmts
            .iter()
            .filter(|(_, s)| matches!(s.kind, HirStmtKind::EmitVertex { .. }))
            .count();
        let end_cnt = geom_typed
            .stmts
            .iter()
            .filter(|(_, s)| matches!(s.kind, HirStmtKind::EndPrimitive { .. }))
            .count();
        assert_eq!(
            emit_cnt, 1,
            "EmitVertex in for-step should lower to statement"
        );
        assert_eq!(
            end_cnt, 2,
            "EndPrimitive in void ternary arms should lower to statements"
        );
    }

    fn assert_no_nested_stmt_builtins(typed: &TypedStage) {
        let mut stack_stmts: Vec<HirStmtId> = typed
            .functions
            .iter()
            .flat_map(|(_, f)| f.body.iter().copied())
            .collect();
        let mut expr_ids: Vec<(HirExprId, bool)> = Vec::new();
        while let Some(sid) = stack_stmts.pop() {
            let kind = &typed.stmts.get(sid).kind;
            if let HirStmtKind::Expr(e) = *kind {
                expr_ids.push((e, true));
                continue;
            }
            crate::hir_walk::for_each_stmt_child_item(kind, &mut |child| match child {
                crate::hir_walk::HirStmtChild::Expr(e) => expr_ids.push((e, false)),
                crate::hir_walk::HirStmtChild::Stmt(s) => stack_stmts.push(s),
            });
        }
        while let Some((eid, is_stmt_root)) = expr_ids.pop() {
            let kind = &typed.exprs.get(eid).kind;
            if let HirExprKind::Call {
                target: CallTarget::Builtin(b),
                ..
            } = kind
            {
                assert_ne!(
                    *b,
                    crate::sym::BuiltinFn::ImageStore,
                    "unlowered imageStore call remained in HIR expression"
                );
                assert!(
                    crate::hir::BarrierMask::from_builtin(*b).is_none(),
                    "unlowered barrier `{b:?}` remained in HIR expression"
                );
                assert!(
                    !matches!(
                        *b,
                        crate::sym::BuiltinFn::EmitVertex
                            | crate::sym::BuiltinFn::EndPrimitive
                            | crate::sym::BuiltinFn::EmitStreamVertex
                            | crate::sym::BuiltinFn::EndStreamPrimitive
                    ),
                    "unlowered geometry emit `{b:?}` remained in HIR expression"
                );
                if b.is_image_atomic() {
                    assert!(
                        is_stmt_root,
                        "discarded imageAtomic `{b:?}` was not lifted to top-level Expr stmt"
                    );
                }
            }
            crate::hir_walk::for_each_expr_child(kind, &mut |child| {
                expr_ids.push((child, false));
            });
        }
    }

    fn flatten_blocks(typed: &TypedStage, stmts: &[HirStmtId]) -> Vec<HirStmtId> {
        let mut out = Vec::new();
        for &sid in stmts {
            match &typed.stmts.get(sid).kind {
                HirStmtKind::Block(inner) => out.extend(flatten_blocks(typed, inner)),
                _ => out.push(sid),
            }
        }
        out
    }

    #[test]
    fn hoists_void_calls_in_initializers_and_non_void_returns() {
        let src = r#"#version 450 core
layout(local_size_x = 1) in;
layout(rgba16f, binding = 0) uniform image2D img;
layout(r32ui, binding = 1) uniform uimage2D atom;
layout(std430, binding = 2) buffer Out { int log_buf[16]; int count; };
int bump(int tag) {
    int idx = count;
    count = idx + 1;
    log_buf[idx] = tag;
    return idx;
}
int ret_with_hoist(int seed) {
    return (imageStore(img, ivec2(1, 0), vec4(float(bump(10)))), bump(11) + seed);
}
void main() {
    int a = (imageStore(img, ivec2(0, 0), vec4(float(bump(1)))), bump(2));
    int b = (imageAtomicAdd(atom, ivec2(0, 0), 1u), barrier(), bump(3));
    int c = ret_with_hoist(a + b);
    log_buf[15] = c;
}
"#;
        let (typed, diags) = check_stage_src(
            StageKind::Compute,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected sema errors: {:?}",
            diags.as_slice()
        );
        assert_no_nested_stmt_builtins(&typed);

        let main_fn = typed.functions.get(typed.entry.expect("entry missing"));
        let main_stmts = flatten_blocks(&typed, &main_fn.body);
        let store_idx = main_stmts
            .iter()
            .position(|&s| matches!(typed.stmts.get(s).kind, HirStmtKind::ImageStore { .. }))
            .expect("missing hoisted ImageStore before local decl a");
        let decl_a_idx = main_stmts
            .iter()
            .position(|&s| match typed.stmts.get(s).kind {
                HirStmtKind::LocalDecl { symbol, .. } => {
                    typed.symbols.symbols.get(symbol).name == "a"
                }
                _ => false,
            })
            .expect("missing local decl a");
        let atomic_idx = main_stmts
            .iter()
            .position(|&s| match typed.stmts.get(s).kind {
                HirStmtKind::Expr(e) => matches!(
                    typed.exprs.get(e).kind,
                    HirExprKind::Call {
                        target: CallTarget::Builtin(b),
                        ..
                    } if b.is_image_atomic()
                ),
                _ => false,
            })
            .expect("missing hoisted imageAtomicAdd before local decl b");
        let barrier_idx = main_stmts
            .iter()
            .position(|&s| matches!(typed.stmts.get(s).kind, HirStmtKind::Barrier(_)))
            .expect("missing hoisted barrier before local decl b");
        let decl_b_idx = main_stmts
            .iter()
            .position(|&s| match typed.stmts.get(s).kind {
                HirStmtKind::LocalDecl { symbol, .. } => {
                    typed.symbols.symbols.get(symbol).name == "b"
                }
                _ => false,
            })
            .expect("missing local decl b");
        assert!(store_idx < decl_a_idx);
        assert!(decl_a_idx < atomic_idx);
        assert!(atomic_idx < barrier_idx);
        assert!(barrier_idx < decl_b_idx);

        let helper = typed
            .functions
            .iter()
            .find(|(_, f)| f.name == "ret_with_hoist")
            .expect("missing ret_with_hoist")
            .1;
        let helper_stmts = flatten_blocks(&typed, &helper.body);
        let ret_store_idx = helper_stmts
            .iter()
            .position(|&s| matches!(typed.stmts.get(s).kind, HirStmtKind::ImageStore { .. }))
            .expect("missing hoisted ImageStore before return");
        let ret_idx = helper_stmts
            .iter()
            .position(|&s| matches!(typed.stmts.get(s).kind, HirStmtKind::Return(Some(_))))
            .expect("missing non-void return");
        assert!(ret_store_idx < ret_idx);

        let compiled = compile_stage(
            StageKind::Compute,
            "t.csh",
            src,
            &Environment::default(),
            &Limits::default(),
        );
        validate_compiled_program(
            &compiled,
            BackendCheckOpts::with_capabilities(naga::valid::Capabilities::TEXTURE_ATOMIC),
        );
    }

    #[test]
    fn hoists_void_calls_in_if_switch_and_all_loop_conditions() {
        let src = r#"#version 450 core
layout(local_size_x = 1) in;
layout(rgba16f, binding = 0) uniform image2D img;
layout(r32ui, binding = 1) uniform uimage2D atom;
layout(std430, binding = 2) buffer Out { int log_buf[16]; int n; };
int bump(int tag) {
    int idx = n;
    n = idx + 1;
    log_buf[idx] = tag;
    return idx;
}
void main() {
    if ((imageStore(img, ivec2(0, 0), vec4(float(bump(1)))), bump(2) > 0)) {
        log_buf[14] = 1;
    }
    switch ((barrier(), bump(3))) {
        case 0: log_buf[14] += 2; break;
        default: log_buf[14] += 4; break;
    }
    while ((imageStore(img, ivec2(1, 0), vec4(float(bump(4)))), n < 6)) {
        n++;
    }
    while (bool ok = (barrier(), n < 8)) {
        if (ok) {
            n++;
        }
    }
    for (int i = 0; (imageAtomicAdd(atom, ivec2(0, 0), 1u), i < 2); i++) {
        log_buf[15] += i;
    }
    for (int j = 0; bool go = (barrier(), j < 2); j++) {
        if (go) {
            log_buf[15] += j;
        }
    }
    do {
        n++;
    } while ((imageStore(img, ivec2(2, 0), vec4(float(bump(5)))), n < 12));
}
"#;
        let (typed, diags) = check_stage_src(
            StageKind::Compute,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected sema errors: {:?}",
            diags.as_slice()
        );
        assert_no_nested_stmt_builtins(&typed);

        let main_fn = typed.functions.get(typed.entry.expect("entry missing"));
        let main_stmts = flatten_blocks(&typed, &main_fn.body);
        let store_idx = main_stmts
            .iter()
            .position(|&s| matches!(typed.stmts.get(s).kind, HirStmtKind::ImageStore { .. }))
            .expect("missing hoisted ImageStore before if");
        let if_idx = main_stmts
            .iter()
            .position(|&s| matches!(typed.stmts.get(s).kind, HirStmtKind::If { .. }))
            .expect("missing if stmt");
        let barrier_idx = main_stmts
            .iter()
            .position(|&s| matches!(typed.stmts.get(s).kind, HirStmtKind::Barrier(_)))
            .expect("missing hoisted barrier before switch");
        let switch_idx = main_stmts
            .iter()
            .position(|&s| matches!(typed.stmts.get(s).kind, HirStmtKind::Switch { .. }))
            .expect("missing switch stmt");
        assert!(store_idx < if_idx);
        assert!(if_idx < barrier_idx);
        assert!(barrier_idx < switch_idx);

        let mut pre_test_hoisted = 0usize;
        let mut post_test_hoisted = 0usize;
        for (_, stmt) in typed.stmts.iter() {
            if let HirStmtKind::Loop {
                cond,
                continuing,
                post_test,
                ..
            } = &stmt.kind
            {
                if *post_test {
                    assert!(
                        continuing.iter().any(|&s| matches!(
                            typed.stmts.get(s).kind,
                            HirStmtKind::ImageStore { .. }
                        )),
                        "do-while condition ImageStore must be hoisted into continuing"
                    );
                    post_test_hoisted += 1;
                } else {
                    assert!(
                        cond.is_none(),
                        "pre-test loop with hoisted condition must lower condition into body"
                    );
                    pre_test_hoisted += 1;
                }
            }
        }
        assert_eq!(pre_test_hoisted, 4);
        assert_eq!(post_test_hoisted, 1);

        let compiled = compile_stage(
            StageKind::Compute,
            "t.csh",
            src,
            &Environment::default(),
            &Limits::default(),
        );
        validate_compiled_program(
            &compiled,
            BackendCheckOpts::with_capabilities(naga::valid::Capabilities::TEXTURE_ATOMIC),
        );
    }

    #[test]
    fn hoists_void_calls_in_compound_operands_preserving_left_to_right_order() {
        let src = r#"#version 450 core
layout(local_size_x = 1) in;
layout(rgba16f, binding = 0) uniform image2D img;
layout(rgba16f, binding = 1) readonly uniform image2DArray img_arr;
layout(std430, binding = 2) buffer Out { int log_buf[16]; int arr[8]; int n; vec4 px_out; };
int bump(int tag) {
    int idx = n;
    n = idx + 1;
    log_buf[idx] = tag;
    return idx;
}
int take2(int x, int y) {
    return x * 10 + y;
}
void main() {
    int sum = bump(1) + (imageStore(img, ivec2(0, 0), vec4(float(bump(2)))), bump(3));
    int res = take2(bump(4), (barrier(), bump(5)));
    arr[bump(6)] = (imageStore(img, ivec2(1, 0), vec4(float(bump(7)))), bump(8));
    int acc = 1;
    acc += (acc = 10, barrier(), 2);
    vec4 px = imageLoad(img_arr, (barrier(), ivec3(1, 2, 0)));
    log_buf[14] = sum + res + acc;
    px_out = px;
}
"#;
        let (typed, diags) = check_stage_src(
            StageKind::Compute,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected sema errors: {:?}",
            diags.as_slice()
        );
        assert_no_nested_stmt_builtins(&typed);

        let main_fn = typed.functions.get(typed.entry.expect("entry missing"));
        let main_stmts = flatten_blocks(&typed, &main_fn.body);
        let barrier_count = main_stmts
            .iter()
            .filter(|&&s| matches!(typed.stmts.get(s).kind, HirStmtKind::Barrier(_)))
            .count();
        assert_eq!(
            barrier_count, 3,
            "expected exactly 3 barriers (imageLoad coord must not duplicate hoisted barrier)"
        );

        let hoist_temp_indices: Vec<usize> = main_stmts
            .iter()
            .enumerate()
            .filter_map(|(idx, &s)| match typed.stmts.get(s).kind {
                HirStmtKind::LocalDecl { symbol, .. }
                    if typed
                        .symbols
                        .symbols
                        .get(symbol)
                        .name
                        .starts_with("__hoist_") =>
                {
                    Some(idx)
                }
                _ => None,
            })
            .collect();
        let first_store = main_stmts
            .iter()
            .position(|&s| matches!(typed.stmts.get(s).kind, HirStmtKind::ImageStore { .. }))
            .expect("missing hoisted ImageStore");
        assert!(
            hoist_temp_indices.len() >= 4,
            "expected earlier sibling operands spilled to __hoist_* temps, got {:?}",
            hoist_temp_indices
        );
        assert!(
            hoist_temp_indices[0] < first_store,
            "earlier LHS operand must spill before later RHS ImageStore"
        );

        let compiled = compile_stage(
            StageKind::Compute,
            "t.csh",
            src,
            &Environment::default(),
            &Limits::default(),
        );
        validate_compiled_program(&compiled, BackendCheckOpts::default());
    }

    #[test]
    fn hoists_void_calls_in_short_circuit_and_ternary_value_arms() {
        let src = r#"#version 450 core
layout(local_size_x = 1) in;
layout(rgba16f, binding = 0) uniform image2D img;
layout(std430, binding = 1) buffer Out { int log_buf[16]; int n; int pick; };
int bump(int tag) {
    int idx = n;
    n = idx + 1;
    log_buf[idx] = tag;
    return idx;
}
void main() {
    bool a = (bump(1) > 100) && (imageStore(img, ivec2(0, 0), vec4(1.0)), bump(2) > 0);
    bool b = (bump(3) >= 0) || (barrier(), bump(4) > 0);
    int c = (pick > 0)
        ? (imageStore(img, ivec2(1, 0), vec4(2.0)), bump(5))
        : (imageStore(img, ivec2(2, 0), vec4(3.0)), bump(6));
    log_buf[15] = (a ? 1 : 0) + (b ? 2 : 0) + c;
}
"#;
        let (typed, diags) = check_stage_src(
            StageKind::Compute,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected sema errors: {:?}",
            diags.as_slice()
        );
        assert_no_nested_stmt_builtins(&typed);

        let main_fn = typed.functions.get(typed.entry.expect("entry missing"));
        let main_stmts = flatten_blocks(&typed, &main_fn.body);
        assert!(
            main_stmts.iter().all(|&s| !matches!(
                typed.stmts.get(s).kind,
                HirStmtKind::ImageStore { .. } | HirStmtKind::Barrier(_)
            )),
            "short-circuit and ternary arm side effects must stay inside conditional branches"
        );
        let top_ifs = main_stmts
            .iter()
            .filter(|&&s| matches!(typed.stmts.get(s).kind, HirStmtKind::If { .. }))
            .count();
        assert!(
            top_ifs >= 3,
            "expected conditional guards for &&, ||, and ?:"
        );
        let store_count = typed
            .stmts
            .iter()
            .filter(|(_, s)| matches!(s.kind, HirStmtKind::ImageStore { .. }))
            .count();
        let barrier_count = typed
            .stmts
            .iter()
            .filter(|(_, s)| matches!(s.kind, HirStmtKind::Barrier(_)))
            .count();
        assert_eq!(store_count, 3);
        assert_eq!(barrier_count, 1);

        let compiled = compile_stage(
            StageKind::Compute,
            "t.csh",
            src,
            &Environment::default(),
            &Limits::default(),
        );
        validate_compiled_program(&compiled, BackendCheckOpts::default());
    }

    #[test]
    fn image_load_evaluates_split_coordinate_once_in_short_circuit_rhs() {
        let src = r#"#version 450 core
layout(local_size_x = 1) in;
layout(rgba32f, binding = 0) uniform image2DArray img;
bool enabled;
int counter;
ivec3 position() { return ivec3(counter++, 0, 0); }
void main() {
    bool loaded = enabled && imageLoad(img, position()).x > 0.0;
}
"#;
        let (stage, diags) = check_stage_src(
            StageKind::Compute,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let entry = stage.functions.get(stage.entry.unwrap());
        let position_init = |id| match stage.stmts.get(id).kind {
            HirStmtKind::LocalDecl {
                symbol,
                init: Some(init),
            } => match stage.exprs.get(init).kind {
                HirExprKind::Call {
                    target: CallTarget::User(fun),
                    ..
                } if stage.functions.get(fun).name == "position" => Some(symbol),
                _ => None,
            },
            _ => None,
        };
        assert!(
            entry
                .body
                .iter()
                .copied()
                .all(|id| position_init(id).is_none())
        );
        let branches = entry
            .body
            .iter()
            .filter_map(|&id| match &stage.stmts.get(id).kind {
                HirStmtKind::If { then_body, .. } => Some(then_body),
                _ => None,
            })
            .collect::<Vec<_>>();
        let [then_body] = branches.as_slice() else {
            panic!("expected the short-circuit RHS in one if");
        };
        let [temp] = then_body
            .iter()
            .copied()
            .filter_map(position_init)
            .collect::<Vec<_>>()[..]
        else {
            panic!("expected one evaluation of position() in the selected branch");
        };
        let [(coord, layer)] = stage
            .exprs
            .iter()
            .filter_map(|(_, expr)| match expr.kind {
                HirExprKind::LoadImage {
                    coord,
                    array_index: Some(layer),
                    coord_capture: None,
                    ..
                } => Some((coord, layer)),
                _ => None,
            })
            .collect::<Vec<_>>()[..]
        else {
            panic!("expected one projected load");
        };
        for projection in [coord, layer] {
            let HirExprKind::Swizzle { base, .. } = stage.exprs.get(projection).kind else {
                panic!("expected a projection from the coordinate temporary");
            };
            assert!(matches!(stage.exprs.get(base).kind, HirExprKind::Symbol(id) if id == temp));
        }
    }

    #[test]
    fn image_cube_non_arrayed_splits_coord_in_hir() {
        let src = r#"#version 450 core
layout(local_size_x = 1) in;
layout(rgba16f, binding = 0) uniform imageCube cubeImg;
layout(std430, binding = 1) buffer Out { vec4 dst; };
void main() {
    ivec3 coord = ivec3(1, 2, 3);
    vec4 a = imageLoad(cubeImg, ivec3(4, 5, 2));
    vec4 b = imageLoad(cubeImg, coord);
    imageStore(cubeImg, ivec3(6, 7, 1), a + b);
    dst = a + b;
}
"#;
        let (typed, diags) = check_stage_src(
            StageKind::Compute,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected sema errors for non-arrayed imageCube: {:?}",
            diags.as_slice()
        );

        let mut loads = 0usize;
        for (_, expr) in typed.exprs.iter() {
            if let HirExprKind::LoadImage {
                coord,
                array_index,
                coord_capture,
                ..
            } = expr.kind
            {
                assert_eq!(
                    *typed.types.get(typed.exprs.get(coord).ty),
                    Type::Vector {
                        scalar: ScalarTy::I32,
                        size: crate::types::VecSize::Two,
                    }
                );
                assert_eq!(coord_capture, None);
                let face = array_index.expect("imageCube imageLoad must split face index");
                assert_eq!(
                    *typed.types.get(typed.exprs.get(face).ty),
                    Type::Scalar(ScalarTy::I32)
                );
                loads += 1;
            }
        }
        assert_eq!(loads, 2);

        let mut stores = 0usize;
        for (_, stmt) in typed.stmts.iter() {
            if let HirStmtKind::ImageStore {
                coord, array_index, ..
            } = stmt.kind
            {
                assert_eq!(
                    *typed.types.get(typed.exprs.get(coord).ty),
                    Type::Vector {
                        scalar: ScalarTy::I32,
                        size: crate::types::VecSize::Two,
                    }
                );
                let face = array_index.expect("imageCube imageStore must split face index");
                assert_eq!(
                    *typed.types.get(typed.exprs.get(face).ty),
                    Type::Scalar(ScalarTy::I32)
                );
                stores += 1;
            }
        }
        assert_eq!(stores, 1);
    }

    #[test]
    fn gl_work_group_size_const_expr_after_and_before_local_size_decl() {
        let valid_src = r#"#version 450 core
layout(local_size_x = 8, local_size_y = 4) in;
shared float buf[gl_WorkGroupSize.x];
const uint n = gl_WorkGroupSize.x * 2u;
void main() {
    const uint m = gl_WorkGroupSize.y + gl_WorkGroupSize.z;
    float local_arr[gl_WorkGroupSize.x];
    local_arr[0] = float(n + m);
    buf[0] = local_arr[0];
}
"#;
        let (typed, diags) = check_stage_src(
            StageKind::Compute,
            valid_src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected errors when gl_WorkGroupSize follows local_size decl: {:?}",
            diags.as_slice()
        );
        let buf_sym = typed
            .symbols
            .symbols
            .iter()
            .find(|(_, s)| s.name == "buf")
            .expect("missing buf symbol")
            .1;
        assert!(
            matches!(
                typed.types.get(buf_sym.ty),
                Type::Array {
                    size: ArraySize::Constant(8),
                    ..
                }
            ),
            "expected buf[8], got {:?}",
            typed.types.get(buf_sym.ty)
        );
        let n_sym = typed
            .symbols
            .symbols
            .iter()
            .find(|(_, s)| s.name == "n")
            .expect("missing global const n")
            .1;
        assert_eq!(n_sym.kind, SymbolKind::Const(ConstValue::U32(16)));
        let m_sym = typed
            .symbols
            .symbols
            .iter()
            .find(|(_, s)| s.name == "m")
            .expect("missing local const m")
            .1;
        assert_eq!(m_sym.kind, SymbolKind::Const(ConstValue::U32(5)));

        let array_before_decl = r#"#version 450 core
shared float buf[gl_WorkGroupSize.x];
layout(local_size_x = 8) in;
void main() {}
"#;
        let (_typed, diags) = check_stage_src(
            StageKind::Compute,
            array_before_decl,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::InvalidArraySize),
            "expected InvalidArraySize when gl_WorkGroupSize precedes local_size decl, got {:?}",
            diags.as_slice()
        );

        let const_before_decl = r#"#version 450 core
const uint n = gl_WorkGroupSize.x * 2u;
layout(local_size_x = 8) in;
void main() {}
"#;
        let (_typed, diags) = check_stage_src(
            StageKind::Compute,
            const_before_decl,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::NotConstExpr),
            "expected NotConstExpr when gl_WorkGroupSize precedes local_size decl, got {:?}",
            diags.as_slice()
        );

        let mut fallback_env = Environment::default();
        fallback_env.dialect.allow_non_finite_const_fallback = true;
        let (_typed, fallback_diags) = check_stage_src(
            StageKind::Compute,
            const_before_decl,
            &fallback_env,
            &Limits::default(),
        );
        assert!(
            fallback_diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::NotConstExpr),
            "gl_WorkGroupSize before local_size decl must not degrade under non-finite fallback, got {:?}",
            fallback_diags.as_slice()
        );
    }

    fn assert_plain_local_or_param(typed: &TypedStage, arg_id: HirExprId, ctx: &str) {
        match typed.exprs.get(arg_id).kind {
            HirExprKind::Symbol(sym_id) => {
                let sym = typed.symbols.symbols.get(sym_id);
                assert!(
                    matches!(sym.kind, SymbolKind::Local | SymbolKind::Param { .. }),
                    "{ctx} must be a plain Local or Param, got `{}` ({:?})",
                    sym.name,
                    sym.kind
                );
            }
            ref other => panic!("{ctx} must be a plain Local or Param symbol, got {other:?}"),
        }
    }

    fn assert_all_calls_have_exact_out_types(typed: &TypedStage) {
        let mut stack_stmts: Vec<HirStmtId> = typed
            .functions
            .iter()
            .flat_map(|(_, f)| f.body.iter().copied())
            .collect();
        let mut expr_ids: Vec<HirExprId> = typed.global_inits.iter().map(|&(_, e)| e).collect();
        while let Some(sid) = stack_stmts.pop() {
            crate::hir_walk::for_each_stmt_child_item(&typed.stmts.get(sid).kind, &mut |child| {
                match child {
                    crate::hir_walk::HirStmtChild::Expr(e) => expr_ids.push(e),
                    crate::hir_walk::HirStmtChild::Stmt(s) => stack_stmts.push(s),
                }
            });
        }
        while let Some(eid) = expr_ids.pop() {
            let kind = &typed.exprs.get(eid).kind;
            if let HirExprKind::Call { target, args } = kind {
                match target {
                    CallTarget::User(fid) => {
                        let fn_name = &typed.functions.get(*fid).name;
                        let sig = typed.symbols.func_sigs.get(typed.functions.get(*fid).sig);
                        for (i, &arg_id) in args.iter().enumerate() {
                            if matches!(sig.params[i].dir, ParamDir::Out | ParamDir::InOut) {
                                assert_plain_local_or_param(
                                    typed,
                                    arg_id,
                                    &format!("out/inout arg {i} of `{fn_name}`"),
                                );
                                assert_eq!(
                                    typed.exprs.get(arg_id).ty,
                                    sig.params[i].ty,
                                    "out/inout arg {i} of `{fn_name}` must have exact param type in HIR"
                                );
                            }
                        }
                    }
                    CallTarget::Builtin(b) => match b {
                        crate::sym::BuiltinFn::Modf => {
                            assert_plain_local_or_param(typed, args[1], "modf out arg");
                            assert_eq!(
                                typed.exprs.get(args[1]).ty,
                                typed.exprs.get(args[0]).ty,
                                "modf out arg must match operand type in HIR"
                            );
                        }
                        crate::sym::BuiltinFn::Frexp => {
                            assert_plain_local_or_param(typed, args[1], "frexp out arg");
                            assert_eq!(
                                typed.types.get(typed.exprs.get(args[1]).ty).scalar(),
                                Some(ScalarTy::I32),
                                "frexp out arg must be exact int/ivec in HIR"
                            );
                        }
                        crate::sym::BuiltinFn::UaddCarry | crate::sym::BuiltinFn::UsubBorrow => {
                            assert_plain_local_or_param(typed, args[2], &format!("{b:?} out arg"));
                            assert_eq!(
                                typed.types.get(typed.exprs.get(args[2]).ty).scalar(),
                                Some(ScalarTy::U32),
                                "{b:?} out arg must be exact uint/uvec in HIR"
                            );
                        }
                        crate::sym::BuiltinFn::UmulExtended => {
                            for &idx in &[2usize, 3usize] {
                                assert_plain_local_or_param(
                                    typed,
                                    args[idx],
                                    &format!("umulExtended out arg {idx}"),
                                );
                                assert_eq!(
                                    typed.types.get(typed.exprs.get(args[idx]).ty).scalar(),
                                    Some(ScalarTy::U32),
                                    "umulExtended out arg {idx} must be exact uint/uvec in HIR"
                                );
                            }
                        }
                        crate::sym::BuiltinFn::ImulExtended => {
                            for &idx in &[2usize, 3usize] {
                                assert_plain_local_or_param(
                                    typed,
                                    args[idx],
                                    &format!("imulExtended out arg {idx}"),
                                );
                                assert_eq!(
                                    typed.types.get(typed.exprs.get(args[idx]).ty).scalar(),
                                    Some(ScalarTy::I32),
                                    "imulExtended out arg {idx} must be exact int/ivec in HIR"
                                );
                            }
                        }
                        _ => {}
                    },
                    CallTarget::TypeCtor(_) => {}
                }
            }
            crate::hir_walk::for_each_expr_child(kind, &mut |child| expr_ids.push(child));
        }
    }

    #[test]
    fn required_out_call_hoist_at_depth_limit_is_diagnosed() {
        let env = Environment::default();
        let limits = Limits {
            max_parse_depth: 8,
            ..Limits::default()
        };
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let (pp, unit) = parse_stage_src(
            StageKind::Fragment,
            "test.glsl",
            "#version 450 core\nfloat exp;\nvoid main() { frexp(1.0, exp); }\n",
            &env,
            &Limits::default(),
            &mut diags,
        );
        let mut stage = empty_shader_stage(&unit, &pp);
        let mut checker =
            StageChecker::new(&mut stage, &unit, Some(&pp), &env, &limits, &mut diags);
        checker.check_unit();
        assert!(
            !checker.diags.has_errors(),
            "{:?}",
            checker.diags.as_slice()
        );
        let (&call, _) = checker
            .out_call_args
            .first_key_value()
            .expect("frexp requires copy-back");
        let span = checker.stage.exprs.get(call).span;
        let mut value = call;
        for _ in 0..=limits.max_parse_depth * 2 {
            value = checker.alloc_expr(
                HirExprKind::Unary {
                    op: crate::ast::UnaryOp::Plus,
                    operand: value,
                },
                checker.ty_f32,
                span,
            );
        }
        let mut prelude = Vec::new();
        checker.hoist_value_expr(value, &mut prelude, 0);
        let [error] = checker.diags.as_slice() else {
            panic!("{:?}", checker.diags.as_slice());
        };
        assert_eq!(error.code, DiagCode::ParseDepthExceeded);
        assert_eq!(error.span, Some(span));
        assert!(prelude.is_empty());
    }

    #[test]
    fn out_param_implicit_conversion_user_and_builtins_validate() {
        let src = r#"#version 450 core
layout(local_size_x = 1) in;
layout(std430, set = 0, binding = 0) buffer Out {
    float buf_f;
    vec4 buf_v;
    float buf_arr[4];
    uint buf_u;
};
void out_int(out int o) { o = -42; }
void out_uint(out uint o) { o = 17u; }
void out_ivec2(out ivec2 o) { o = ivec2(7, -9); }
int ret_and_out(int x, out int o) { o = x * 3; return x + 1; }
void mix_out(out int a, out float b) { a = 1; b = 2.0; }
void main() {
    float f = 0.0;
    uint u = 0u;
    vec4 v = vec4(0.0);
    float arr[4] = float[4](0.0, 0.0, 0.0, 0.0);
    int idx = 0;

    out_int(f);
    out_int(u);
    out_uint(buf_f);
    out_ivec2(v.wz);
    out_ivec2(buf_v.yx);
    out_int(arr[idx++]);
    out_int(buf_arr[idx++]);

    int r = ret_and_out(5, f);
    float alias_f = 0.0;
    mix_out(alias_f, alias_f);

    float f_exp = 0.0;
    uint u_exp = 0u;
    vec2 v_exp = vec2(0.0);
    float fr0 = frexp(1.5, f_exp);
    float fr1 = frexp(2.5, u_exp);
    vec2 fr2 = frexp(vec2(1.5, 3.5), v_exp);

    float f_carry = 0.0;
    float f_borrow = 0.0;
    uint s = uaddCarry(0xFFFFFFFFu, 1u, f_carry);
    uint d = usubBorrow(0u, 1u, f_borrow);

    float f_msb = 0.0;
    float f_lsb = 0.0;
    umulExtended(0x10000u, 0x10000u, f_msb, f_lsb);

    uint u_msb = 0u;
    float i_lsb = 0.0;
    imulExtended(-3, 4, u_msb, i_lsb);

    float m_whole = 0.0;
    float m_frac = modf(3.25, m_whole);

    buf_f += f + float(r) + alias_f + fr0 + fr1 + fr2.x + f_exp + v_exp.y
        + f_carry + f_borrow + f_msb + f_lsb + i_lsb + m_frac + m_whole + arr[0];
    buf_u = u + u_exp + s + d + u_msb;
}
"#;
        let (typed, diags) = check_stage_src(
            StageKind::Compute,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected sema errors: {:?}",
            diags.as_slice()
        );
        assert_all_calls_have_exact_out_types(&typed);

        // Verify mix_out(alias_f, alias_f) copies out param 0 (Coerce IntToFloat) before param 1.
        let main_fn = typed.functions.get(typed.entry.expect("entry missing"));
        let flat = flatten_blocks(&typed, &main_fn.body);
        let alias_assigns: Vec<bool> = flat
            .iter()
            .filter_map(|&sid| match typed.stmts.get(sid).kind {
                HirStmtKind::Expr(eid) => match typed.exprs.get(eid).kind {
                    HirExprKind::Assign { lhs, rhs, .. } => match typed.exprs.get(lhs).kind {
                        HirExprKind::Symbol(sym)
                            if typed.symbols.symbols.get(sym).name == "alias_f" =>
                        {
                            Some(matches!(
                                typed.exprs.get(rhs).kind,
                                HirExprKind::Coerce {
                                    kind: Coercion::IntToFloat,
                                    ..
                                }
                            ))
                        }
                        _ => None,
                    },
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(
            alias_assigns,
            vec![true, false],
            "aliasing mix_out(alias_f, alias_f) must copy out left-to-right (coerced a then plain b)"
        );

        let compiled = compile_stage(
            StageKind::Compute,
            "t.csh",
            src,
            &Environment::default(),
            &Limits::default(),
        );
        validate_compiled_program(&compiled, BackendCheckOpts::default());
    }

    #[test]
    fn out_param_implicit_conversion_double_and_global_init() {
        let double_src = r#"#version 450 core
layout(local_size_x = 1) in;
layout(std430, set = 0, binding = 0) buffer Out { double dst; };
void out_int(out int o) { o = -7; }
void out_float(out float o) { o = 1.25; }
void out_mat2(out mat2 o) { o = mat2(1.0, 2.0, 3.0, 4.0); }
void main() {
    double d0 = 0.0lf;
    double d1 = 0.0lf;
    dmat2 dm = dmat2(0.0lf);
    out_int(d0);
    out_float(d1);
    out_mat2(dm);
    double d_exp = 0.0lf;
    float fr = frexp(3.5, d_exp);
    double d_borrow = 0.0lf;
    uint diff = usubBorrow(1u, 2u, d_borrow);
    dst = d0 + d1 + dm[0][1] + double(fr) + d_exp + d_borrow + double(diff);
}
"#;
        let (typed_d, diags_d) = check_stage_src(
            StageKind::Compute,
            double_src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags_d.has_errors(),
            "unexpected sema errors for f64 out conversions: {:?}",
            diags_d.as_slice()
        );
        assert_all_calls_have_exact_out_types(&typed_d);
        let env_f64 = Environment {
            capabilities: naga::valid::Capabilities::FLOAT64,
            ..Environment::default()
        };
        let compiled_d = compile_stage(
            StageKind::Compute,
            "t_f64.csh",
            double_src,
            &env_f64,
            &Limits::default(),
        );
        let f64_opts = BackendCheckOpts::runtime_only(naga::valid::Capabilities::FLOAT64);
        let f64_mod = &compiled_d.stages[&StageKind::Compute].module;
        let f64_info = crate::test_util::validate_module(f64_mod, f64_opts)
            .expect("f64 out-conversion compute module should validate");
        for backend in [
            crate::test_util::BackendKind::Spv,
            crate::test_util::BackendKind::Hlsl,
            crate::test_util::BackendKind::Glsl,
        ] {
            crate::test_util::write_one_backend(backend, f64_mod, &f64_info, f64_opts)
                .unwrap_or_else(|e| panic!("f64 backend {} failed: {e}", backend.label()));
        }

        let global_init_src = r#"#version 450 core
layout(local_size_x = 1) in;
layout(std430, set = 0, binding = 0) buffer Out { float dst; };
float g_exp = 0.0;
float g_val = frexp(1.5, g_exp);
void main() {
    dst = g_val + g_exp;
}
"#;
        let (typed_g, diags_g) = check_stage_src(
            StageKind::Compute,
            global_init_src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags_g.has_errors(),
            "unexpected sema errors for global init out conversion: {:?}",
            diags_g.as_slice()
        );
        assert_all_calls_have_exact_out_types(&typed_g);
        let compiled_g = compile_stage(
            StageKind::Compute,
            "t.csh",
            global_init_src,
            &Environment::default(),
            &Limits::default(),
        );
        validate_compiled_program(&compiled_g, BackendCheckOpts::default());
    }

    #[test]
    fn out_inout_copy_in_out_skip_rule_and_excluded_shapes() {
        // Plain local and parameter appearing once must skip creating any __hoist_* temp.
        let skip_src = r#"#version 450 core
layout(local_size_x = 1) in;
layout(std430, set = 0, binding = 0) buffer Out { int dst; uint udst; };
void write_out(out int a, inout int b) { a = b + 1; b += 2; }
void forward_param(inout int p, out int q) { write_out(q, p); }
void main() {
    int loc_a = 1;
    int loc_b = 2;
    forward_param(loc_a, loc_b);
    float m_w = 0.0;
    float m_f = modf(2.5, m_w);
    int f_e = 0;
    float f_r = frexp(3.5, f_e);
    uint c = 0u;
    uint s = uaddCarry(1u, 2u, c);
    uint b = 0u;
    uint d = usubBorrow(3u, 1u, b);
    uint msb = 0u;
    uint lsb = 0u;
    umulExtended(4u, 5u, msb, lsb);
    int imsb = 0;
    int ilsb = 0;
    imulExtended(-4, 5, imsb, ilsb);
    dst = loc_a + loc_b + int(m_w + m_f + f_r) + f_e + imsb + ilsb;
    udst = c + s + b + d + msb + lsb;
}
"#;
        let (skip_typed, skip_diags) = check_stage_src(
            StageKind::Compute,
            skip_src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !skip_diags.has_errors(),
            "unexpected errors in skip-rule shader: {:?}",
            skip_diags.as_slice()
        );
        assert_all_calls_have_exact_out_types(&skip_typed);
        let hoist_syms: Vec<&str> = skip_typed
            .symbols
            .symbols
            .iter()
            .filter_map(|(_, s)| s.name.starts_with("__hoist_").then_some(s.name.as_str()))
            .collect();
        assert!(
            hoist_syms.is_empty(),
            "plain unique locals/params must skip temporaries, got {hoist_syms:?}"
        );
        validate_compiled_program(
            &compile_stage(
                StageKind::Compute,
                "t.csh",
                skip_src,
                &Environment::default(),
                &Limits::default(),
            ),
            BackendCheckOpts::default(),
        );

        // Every excluded shape (index, struct field, swizzle, global, shared, buffer member,
        // aliased local, and non-local builtin out arg) must introduce a temporary; memory
        // atomics must stay by-reference on shared/buffer storage.
        let excl_src = r#"#version 450 core
layout(local_size_x = 1) in;
struct Pair { int a; vec4 v; };
shared int sh_val;
shared uint sh_atomic;
int g_val = 5;
float g_whole = 0.0;
layout(std430, set = 0, binding = 0) buffer Out {
    int buf_i;
    uint buf_atomic;
    vec4 buf_v;
    int buf_arr[4];
};
void mutate_and_touch_global(inout int x) {
    g_val += 100;
    x += 1;
}
void write_vec2(inout vec2 p) { p = p.yx + vec2(1.0); }
void alias_pair(inout int a, out int b) { b = a + 5; a += 1; }
void read_both(inout int a, int b) { a = a * 100 + b; }
void main() {
    int arr[4] = int[4](1, 2, 3, 4);
    int i = 1;
    Pair pr = Pair(10, vec4(1.0, 2.0, 3.0, 4.0));
    vec4 v = vec4(5.0, 6.0, 7.0, 8.0);
    int al = 7;
    int m = 4;

    mutate_and_touch_global(arr[i]);
    mutate_and_touch_global(pr.a);
    write_vec2(v.wz);
    mutate_and_touch_global(g_val);
    mutate_and_touch_global(sh_val);
    mutate_and_touch_global(buf_i);
    write_vec2(buf_v.wz);
    mutate_and_touch_global(buf_arr[i]);
    alias_pair(al, al);
    read_both(m, (m = 99));

    float f0 = modf(3.25, g_whole);
    float f1 = frexp(3.5, buf_i);
    uint u0 = uaddCarry(1u, 2u, buf_atomic);
    uint u1 = usubBorrow(2u, 1u, buf_atomic);
    umulExtended(3u, 4u, buf_atomic, sh_atomic);
    imulExtended(-3, 4, g_val, sh_val);

    uint old_sh = atomicAdd(sh_atomic, 1u);
    uint old_buf = atomicAdd(buf_atomic, 1u);

    buf_i += arr[1] + pr.a + int(v.w) + g_val + sh_val + al + m
        + int(f0 + f1 + g_whole) + int(u0 + u1 + old_sh + old_buf);
}
"#;
        let (excl_typed, excl_diags) = check_stage_src(
            StageKind::Compute,
            excl_src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !excl_diags.has_errors(),
            "unexpected errors in excluded-shapes shader: {:?}",
            excl_diags.as_slice()
        );
        assert_all_calls_have_exact_out_types(&excl_typed);
        let excl_hoist_count = excl_typed
            .symbols
            .symbols
            .iter()
            .filter(|(_, s)| s.name.starts_with("__hoist_"))
            .count();
        assert!(
            excl_hoist_count >= 16,
            "expected temporaries for every excluded shape and aliasing case, got {excl_hoist_count}"
        );
        validate_compiled_program(
            &compile_stage(
                StageKind::Compute,
                "t.csh",
                excl_src,
                &Environment::default(),
                &Limits::default(),
            ),
            BackendCheckOpts::default(),
        );
    }

    #[test]
    fn out_inout_call_arg_eval_order_w53_request2_cases() {
        let src = r#"#version 450 core
layout(local_size_x = 1, local_size_y = 1, local_size_z = 1) in;

layout(std430, binding = 0) buffer Out {
    vec4 buf_v;
    uint out_data[];
};

void write_out_plus_in(out int dst, int v) {
    dst = v * 10 + 1;
}

void bump_inout(inout int x) {
    x = x * 2 + 3;
}

void bump_inout_u(inout uint x) {
    x = x * 2u + 3u;
}

void swap_add_vec2(inout vec2 p, int tag) {
    p = vec2(p.y + float(tag), p.x + 10.0);
}

void set_out_float(out float dst, int tag) {
    dst = float(tag * 100);
}

void alias_inout_out(inout int a, out int b) {
    b = a + 5;
    a = a + 1;
}

void alias_two_inout(inout int a, inout int b) {
    a = a + 10;
    b = b + 20;
}

void read_both(inout int a, int b) {
    a = a * 100 + b;
}

void main() {
    // 1. out arg evaluated before later in arg: f(arr[k++], k)
    int arr1[4] = int[4](0, 0, 0, 0);
    int k1 = 0;
    write_out_plus_in(arr1[k1++], k1);
    out_data[0] = uint(arr1[0]);
    out_data[1] = uint(arr1[1]);
    out_data[2] = uint(k1);

    // 2. inout arg with side-effecting index evaluated once: f(arr[k++])
    int arr2[4] = int[4](10, 20, 30, 40);
    int k2 = 1;
    bump_inout(arr2[k2++]);
    out_data[3] = uint(arr2[1]);
    out_data[4] = uint(arr2[2]);
    out_data[5] = uint(k2);

    // 3. out lvalue pinned before later in arg mutates index: f(arr[k], k++)
    int arr3[4] = int[4](0, 0, 0, 0);
    int k3 = 0;
    write_out_plus_in(arr3[k3], k3++);
    out_data[6] = uint(arr3[0]);
    out_data[7] = uint(arr3[1]);
    out_data[8] = uint(k3);

    // 4a. Swizzle target on array element with side-effecting index: f(va[ks++].wz, ks)
    vec4 va[2] = vec4[2](vec4(1.0, 2.0, 3.0, 4.0), vec4(5.0, 6.0, 7.0, 8.0));
    int ks = 0;
    swap_add_vec2(va[ks++].wz, ks);
    out_data[9]  = uint(int(va[0].x));
    out_data[10] = uint(int(va[0].y));
    out_data[11] = uint(int(va[0].z));
    out_data[12] = uint(int(va[0].w));
    out_data[13] = uint(int(va[1].w));
    out_data[14] = uint(ks);

    // 4b. Dynamically indexed swizzle target: f(vs.wzy[ki++], ki)
    vec4 vs = vec4(1.0, 2.0, 3.0, 4.0);
    int ki = 0;
    set_out_float(vs.wzy[ki++], ki);
    out_data[15] = uint(int(vs.w));
    out_data[16] = uint(int(vs.z));
    out_data[17] = uint(ki);

    // 5. Buffer member targets (indexed array element + swizzled buffer vector)
    out_data[24] = 5u;
    out_data[25] = 6u;
    int kb = 24;
    bump_inout_u(out_data[kb++]);
    out_data[18] = uint(kb);

    buf_v = vec4(10.0, 20.0, 30.0, 40.0);
    int kbw = 2;
    swap_add_vec2(buf_v.wz, kbw);
    out_data[19] = uint(int(buf_v.z));
    out_data[20] = uint(int(buf_v.w));

    // 6. Aliased arguments (same variable and same array element)
    int al = 7;
    alias_inout_out(al, al);
    out_data[21] = uint(al);

    int al2[2] = int[2](3, 9);
    int ia = 0;
    alias_two_inout(al2[ia], al2[ia++]);
    out_data[22] = uint(al2[0]) * 100u + uint(al2[1]) * 10u + uint(ia);

    // 7. inout copy-in captured before later argument mutates the same variable
    int m = 4;
    read_both(m, (m = 99));
    out_data[23] = uint(m);
}
"#;
        let (typed, diags) = check_stage_src(
            StageKind::Compute,
            src,
            &Environment::default(),
            &Limits::default(),
        );
        assert!(
            !diags.has_errors(),
            "unexpected sema errors for W5-3 Request 2 cases: {:?}",
            diags.as_slice()
        );
        assert_all_calls_have_exact_out_types(&typed);

        let main_fn = typed.functions.get(typed.entry.expect("entry missing"));
        let flat = flatten_blocks(&typed, &main_fn.body);

        // Case 1: k1++ must spill to a temp BEFORE write_out_plus_in is called.
        let k1_postinc_pos = flat
            .iter()
            .position(|&sid| match typed.stmts.get(sid).kind {
                HirStmtKind::LocalDecl { init: Some(e), .. } => match typed.exprs.get(e).kind {
                    HirExprKind::Unary {
                        op: crate::ast::UnaryOp::PostInc,
                        operand,
                    } => matches!(
                        typed.exprs.get(operand).kind,
                        HirExprKind::Symbol(s) if typed.symbols.symbols.get(s).name == "k1"
                    ),
                    _ => false,
                },
                _ => false,
            })
            .expect("k1++ must spill into a temp LocalDecl");
        let first_write_out_pos = flat
            .iter()
            .position(|&sid| match typed.stmts.get(sid).kind {
                HirStmtKind::Expr(e) => match typed.exprs.get(e).kind {
                    HirExprKind::Call {
                        target: CallTarget::User(fid),
                        ..
                    } => typed.functions.get(fid).name == "write_out_plus_in",
                    _ => false,
                },
                _ => false,
            })
            .expect("missing write_out_plus_in call");
        assert!(
            k1_postinc_pos < first_write_out_pos,
            "out arg index k1++ must run before write_out_plus_in"
        );

        // Case 7: m copy-in LocalDecl must precede the read_both call (whose arg 1 mutates m = 99).
        let read_both_pos = flat
            .iter()
            .position(|&sid| match typed.stmts.get(sid).kind {
                HirStmtKind::Expr(e) => match typed.exprs.get(e).kind {
                    HirExprKind::Call {
                        target: CallTarget::User(fid),
                        ..
                    } => typed.functions.get(fid).name == "read_both",
                    _ => false,
                },
                _ => false,
            })
            .expect("missing read_both call");
        let m_copy_in_pos = flat
            .iter()
            .position(|&sid| match typed.stmts.get(sid).kind {
                HirStmtKind::LocalDecl {
                    symbol,
                    init: Some(e),
                } if typed
                    .symbols
                    .symbols
                    .get(symbol)
                    .name
                    .starts_with("__hoist_") =>
                {
                    matches!(
                        typed.exprs.get(e).kind,
                        HirExprKind::Symbol(s) if typed.symbols.symbols.get(s).name == "m"
                    )
                }
                _ => false,
            })
            .expect("m must copy-in to a temp LocalDecl before read_both");
        assert!(
            m_copy_in_pos < read_both_pos,
            "inout copy-in of m must precede read_both and its (m = 99) argument"
        );

        let compiled = compile_stage(
            StageKind::Compute,
            "t.csh",
            src,
            &Environment::default(),
            &Limits::default(),
        );
        validate_compiled_program(&compiled, BackendCheckOpts::default());
    }

    #[test]
    fn shared_expr_helpers_cover_snippet_disagreements() {
        use crate::ast::{AssignOp, BinaryOp, UnaryOp};
        use crate::sema::expr::{
            CtorPiece, ExplicitCastPlan, FieldAccessDecision, MatrixColPlan, MatrixPad,
            OperandConv, TypeCtorPlan, apply_coercion_result_ty, check_assign_op_types,
            check_binary_op_types, check_field_access, check_index_types, check_ternary_types,
            check_unary_op_types, common_numeric_scalar, infer_array_ctor_type,
            plan_explicit_scalar_cast, plan_explicit_vector_cast, plan_implicit_conversion,
            plan_type_ctor,
        };
        use crate::sema::stmt::check_condition_type;
        use crate::types::{
            ArraySize, ImageDim, ImageFormat, LayoutRule, SampledKind, ScalarTy, StorageAccess,
            StructDef, StructFieldTy, Type, TypeArena, VecSize,
        };

        let mut types = TypeArena::new();
        let ty_void = types.void();
        let ty_bool = types.scalar(ScalarTy::Bool);
        let ty_i32 = types.scalar(ScalarTy::I32);
        let ty_u32 = types.scalar(ScalarTy::U32);
        let ty_f32 = types.scalar(ScalarTy::F32);
        let ty_f64 = types.scalar(ScalarTy::F64);
        let ty_bvec2 = types.vec(ScalarTy::Bool, VecSize::Two);
        let ty_ivec2 = types.vec(ScalarTy::I32, VecSize::Two);
        let ty_uvec2 = types.vec(ScalarTy::U32, VecSize::Two);
        let ty_vec2 = types.vec(ScalarTy::F32, VecSize::Two);
        let ty_vec3 = types.vec(ScalarTy::F32, VecSize::Three);
        let ty_vec4 = types.vec(ScalarTy::F32, VecSize::Four);
        let ty_dvec2 = types.vec(ScalarTy::F64, VecSize::Two);
        let ty_mat2 = types.mat(ScalarTy::F32, VecSize::Two, VecSize::Two);
        let ty_mat3 = types.mat(ScalarTy::F32, VecSize::Three, VecSize::Three);
        let ty_mat2x3 = types.mat(ScalarTy::F32, VecSize::Two, VecSize::Three);
        let ty_mat3x2 = types.mat(ScalarTy::F32, VecSize::Three, VecSize::Two);
        let ty_sampler2d = types.intern(Type::CombinedSampler {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            shadow: false,
            kind: SampledKind::Float,
        });
        let ty_image2d = types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Rgba32f,
            access: StorageAccess::READ_WRITE,
        });
        let ty_local_s = types.intern(Type::Struct(StructDef {
            name: Some("Pair".to_owned()),
            fields: vec![
                StructFieldTy::plain("a", ty_f32),
                StructFieldTy::plain("b", ty_f32),
            ],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));
        let ty_ubo_s = types.intern(Type::Struct(StructDef {
            name: Some("Pair".to_owned()),
            fields: vec![
                StructFieldTy::plain("a", ty_f32),
                StructFieldTy::plain("b", ty_f32),
            ],
            layout: Some(LayoutRule::Std140),
            size: 16,
            align: 16,
            is_interface_block: false,
        }));
        let ty_arr2_f32 = types.intern(Type::Array {
            elem: ty_f32,
            size: ArraySize::Constant(2),
            stride: None,
        });

        // 1. apply_coercion_result_ty covers all 13 Coercion variants and rejects invalid bases.
        assert_eq!(
            apply_coercion_result_ty(&mut types, ty_i32, Coercion::IntToUint).unwrap(),
            ty_u32
        );
        assert_eq!(
            apply_coercion_result_ty(&mut types, ty_i32, Coercion::IntToUintCast).unwrap(),
            ty_u32
        );
        assert_eq!(
            apply_coercion_result_ty(&mut types, ty_i32, Coercion::IntToFloat).unwrap(),
            ty_f32
        );
        assert_eq!(
            apply_coercion_result_ty(&mut types, ty_u32, Coercion::UintToFloat).unwrap(),
            ty_f32
        );
        assert_eq!(
            apply_coercion_result_ty(&mut types, ty_f32, Coercion::FloatToDouble).unwrap(),
            ty_f64
        );
        assert_eq!(
            apply_coercion_result_ty(&mut types, ty_i32, Coercion::IntToDouble).unwrap(),
            ty_f64
        );
        assert_eq!(
            apply_coercion_result_ty(&mut types, ty_u32, Coercion::UintToDouble).unwrap(),
            ty_f64
        );
        assert_eq!(
            apply_coercion_result_ty(&mut types, ty_bool, Coercion::BoolToU32).unwrap(),
            ty_u32
        );
        assert_eq!(
            apply_coercion_result_ty(&mut types, ty_bool, Coercion::BoolToI32).unwrap(),
            ty_i32
        );
        assert_eq!(
            apply_coercion_result_ty(&mut types, ty_u32, Coercion::UintToInt).unwrap(),
            ty_i32
        );
        assert_eq!(
            apply_coercion_result_ty(&mut types, ty_u32, Coercion::U32ToBool).unwrap(),
            ty_bool
        );
        assert_eq!(
            apply_coercion_result_ty(&mut types, ty_i32, Coercion::I32ToBool).unwrap(),
            ty_bool
        );
        assert_eq!(
            apply_coercion_result_ty(&mut types, ty_f32, Coercion::ScalarSplat(VecSize::Three))
                .unwrap(),
            ty_vec3
        );
        assert_eq!(
            apply_coercion_result_ty(&mut types, ty_vec2, Coercion::WidenToVec4).unwrap(),
            ty_vec4
        );
        assert!(apply_coercion_result_ty(&mut types, ty_void, Coercion::IntToFloat).is_err());
        assert!(
            apply_coercion_result_ty(&mut types, ty_vec2, Coercion::ScalarSplat(VecSize::Two))
                .is_err()
        );

        // 2. Explicit scalar & vector casts: IntToUintCast for scalar, bool<->int/uint/float/double.
        assert_eq!(
            plan_explicit_scalar_cast(&mut types, ScalarTy::I32, ScalarTy::U32),
            ExplicitCastPlan::Coerce(Coercion::IntToUintCast)
        );
        assert_eq!(
            plan_explicit_vector_cast(&mut types, ScalarTy::I32, ScalarTy::U32, VecSize::Two),
            ExplicitCastPlan::Coerce(Coercion::IntToUint)
        );
        assert_eq!(
            plan_explicit_scalar_cast(&mut types, ScalarTy::Bool, ScalarTy::I32),
            ExplicitCastPlan::Coerce(Coercion::BoolToI32)
        );
        assert_eq!(
            plan_explicit_scalar_cast(&mut types, ScalarTy::Bool, ScalarTy::U32),
            ExplicitCastPlan::Coerce(Coercion::BoolToU32)
        );
        assert_eq!(
            plan_explicit_scalar_cast(&mut types, ScalarTy::I32, ScalarTy::Bool),
            ExplicitCastPlan::Coerce(Coercion::I32ToBool)
        );
        assert_eq!(
            plan_explicit_scalar_cast(&mut types, ScalarTy::U32, ScalarTy::Bool),
            ExplicitCastPlan::Coerce(Coercion::U32ToBool)
        );
        assert_eq!(
            plan_explicit_scalar_cast(&mut types, ScalarTy::Bool, ScalarTy::F32),
            ExplicitCastPlan::TwoStepCoerce {
                mid_ty: ty_i32,
                first: Coercion::BoolToI32,
                second: Coercion::IntToFloat,
            }
        );
        assert_eq!(
            plan_explicit_vector_cast(&mut types, ScalarTy::Bool, ScalarTy::F64, VecSize::Two),
            ExplicitCastPlan::TwoStepCoerce {
                mid_ty: ty_ivec2,
                first: Coercion::BoolToI32,
                second: Coercion::IntToDouble,
            }
        );
        assert_eq!(
            plan_explicit_scalar_cast(&mut types, ScalarTy::F32, ScalarTy::I32),
            ExplicitCastPlan::TypeCtor
        );

        // 3. Unary ++/-- requires l-value and rejects bool.
        let inc = check_unary_op_types(&types, UnaryOp::PreInc, ty_i32).unwrap();
        assert_eq!(inc.result_ty, ty_i32);
        assert!(inc.requires_lvalue);
        assert!(check_unary_op_types(&types, UnaryOp::PostDec, ty_bool).is_err());
        assert!(check_unary_op_types(&types, UnaryOp::Not, ty_i32).is_err());
        assert!(check_unary_op_types(&types, UnaryOp::BitNot, ty_f32).is_err());

        // 4 & 5. Equality == / != rejects opaque types and accepts logically equal differing-layout structs.
        assert!(
            check_binary_op_types(&mut types, BinaryOp::Eq, ty_sampler2d, ty_sampler2d, 64)
                .is_err()
        );
        assert!(
            check_binary_op_types(&mut types, BinaryOp::Ne, ty_image2d, ty_image2d, 64).is_err()
        );
        let eq_struct =
            check_binary_op_types(&mut types, BinaryOp::Eq, ty_ubo_s, ty_local_s, 64).unwrap();
        assert_eq!(eq_struct.result_ty, ty_bool);
        assert_eq!(eq_struct.lhs_conv, OperandConv::None);
        assert_eq!(eq_struct.rhs_conv, OperandConv::None);

        // 6. Non-square matrix * rejects mat2x3 * mat2x3, accepts mat2x3 * mat3x2 and mat2x3 + mat2x3.
        assert!(
            check_binary_op_types(&mut types, BinaryOp::Mul, ty_mat2x3, ty_mat2x3, 64).is_err()
        );
        let m_mul =
            check_binary_op_types(&mut types, BinaryOp::Mul, ty_mat2x3, ty_mat3x2, 64).unwrap();
        assert_eq!(m_mul.result_ty, ty_mat3);
        let m_add =
            check_binary_op_types(&mut types, BinaryOp::Add, ty_mat2x3, ty_mat2x3, 64).unwrap();
        assert_eq!(m_add.result_ty, ty_mat2x3);

        // 7. Compound assignment validates binary domain and supports mat *= scalar, vec *= mat, int <<= uint.
        assert!(
            check_assign_op_types(&mut types, AssignOp::ModAssign, ty_f32, ty_f32, 64).is_err()
        );
        assert!(
            check_assign_op_types(&mut types, AssignOp::BitAndAssign, ty_f32, ty_f32, 64).is_err()
        );
        assert!(
            check_assign_op_types(&mut types, AssignOp::ShlAssign, ty_f32, ty_f32, 64).is_err()
        );
        assert!(
            check_assign_op_types(&mut types, AssignOp::AddAssign, ty_bool, ty_bool, 64).is_err()
        );
        assert!(
            check_assign_op_types(&mut types, AssignOp::AddAssign, ty_i32, ty_f32, 64).is_err()
        );
        let mat_mul_assign =
            check_assign_op_types(&mut types, AssignOp::MulAssign, ty_mat2, ty_f32, 64).unwrap();
        assert_eq!(mat_mul_assign.result_ty, ty_mat2);
        assert_eq!(mat_mul_assign.rhs_conv, OperandConv::None);
        let vec_mul_mat =
            check_assign_op_types(&mut types, AssignOp::MulAssign, ty_vec2, ty_mat2, 64).unwrap();
        assert_eq!(vec_mul_mat.result_ty, ty_vec2);
        assert_eq!(vec_mul_mat.rhs_conv, OperandConv::None);
        let shl_mixed =
            check_assign_op_types(&mut types, AssignOp::ShlAssign, ty_i32, ty_u32, 64).unwrap();
        assert_eq!(shl_mixed.result_ty, ty_i32);
        assert_eq!(shl_mixed.rhs_conv, OperandConv::None);
        let assign_copy =
            check_assign_op_types(&mut types, AssignOp::Assign, ty_local_s, ty_ubo_s, 64).unwrap();
        assert_eq!(
            assign_copy.rhs_conv,
            OperandConv::LogicalCopy {
                target_ty: ty_local_s
            }
        );

        // 8 & 9. Ternary validates scalar bool cond and joins logically equal buffer/local structs.
        assert!(check_ternary_types(&types, ty_i32, ty_i32, ty_i32, 64).is_err());
        assert!(check_ternary_types(&types, ty_bvec2, ty_i32, ty_i32, 64).is_err());
        let tern_s = check_ternary_types(&types, ty_bool, ty_ubo_s, ty_local_s, 64).unwrap();
        assert_eq!(tern_s.result_ty, ty_local_s);
        assert_eq!(
            tern_s.then_conv,
            OperandConv::LogicalCopy {
                target_ty: ty_local_s
            }
        );
        assert_eq!(tern_s.else_conv, OperandConv::None);

        assert!(check_condition_type(&types, ty_bool).is_ok());
        assert!(check_condition_type(&types, ty_i32).is_err());
        assert!(check_condition_type(&types, ty_bvec2).is_err());

        // 10. Subscript validates scalar int/uint index.
        assert!(check_index_types(&mut types, ty_vec4, ty_f32).is_err());
        assert!(check_index_types(&mut types, ty_arr2_f32, ty_bool).is_err());
        assert_eq!(
            check_index_types(&mut types, ty_vec4, ty_u32).unwrap(),
            ty_f32
        );
        assert_eq!(
            check_index_types(&mut types, ty_mat2x3, ty_i32).unwrap(),
            ty_vec3
        );

        let unsized_array = types.intern(Type::Array {
            elem: ty_f32,
            size: ArraySize::Runtime,
            stride: None,
        });
        assert!(infer_array_ctor_type(&mut types, unsized_array, 0).is_err());
        assert_eq!(
            infer_array_ctor_type(&mut types, unsized_array, 2).unwrap(),
            Some((ty_arr2_f32, ty_f32))
        );
        assert_eq!(
            infer_array_ctor_type(&mut types, ty_arr2_f32, 2).unwrap(),
            None
        );

        // 11. Scalar swizzle produces ScalarIdentity / ScalarSplat, never VectorSwizzle.
        assert_eq!(
            check_field_access(&mut types, ty_f32, "x").unwrap(),
            FieldAccessDecision::ScalarIdentity { result_ty: ty_f32 }
        );
        assert_eq!(
            check_field_access(&mut types, ty_f32, "xxx").unwrap(),
            FieldAccessDecision::ScalarSplat {
                size: VecSize::Three,
                result_ty: ty_vec3,
            }
        );
        assert_eq!(
            check_field_access(&mut types, ty_f32, "y")
                .unwrap_err()
                .code,
            DiagCode::InvalidSwizzle
        );
        assert_eq!(
            check_field_access(&mut types, ty_mat2, "x")
                .unwrap_err()
                .code,
            DiagCode::InvalidSwizzle
        );

        // 12. plan_type_ctor: scalar from vec/mat, narrowing vec, mixed multi-arg vec,
        // underflow/overflow errors, matrix flattening/diagonal/resize, struct/array implicit conv.
        let float_from_vec4 = plan_type_ctor(&mut types, ty_f32, &[ty_vec4], 64).unwrap();
        assert_eq!(
            float_from_vec4,
            TypeCtorPlan::ScalarCtor {
                piece: CtorPiece::Arg {
                    arg_index: 0,
                    matrix_col: None,
                    scalar_comp: Some((0, ty_f32)),
                    prefix_swizzle: None,
                    cast: ExplicitCastPlan::Identity,
                    result_ty: ty_f32,
                }
            }
        );
        let int_from_mat2 = plan_type_ctor(&mut types, ty_i32, &[ty_mat2], 64).unwrap();
        assert_eq!(
            int_from_mat2,
            TypeCtorPlan::ScalarCtor {
                piece: CtorPiece::Arg {
                    arg_index: 0,
                    matrix_col: Some((0, ty_vec2)),
                    scalar_comp: Some((0, ty_f32)),
                    prefix_swizzle: None,
                    cast: ExplicitCastPlan::TypeCtor,
                    result_ty: ty_i32,
                }
            }
        );
        let narrow_vec = plan_type_ctor(&mut types, ty_vec2, &[ty_vec4], 64).unwrap();
        assert_eq!(
            narrow_vec,
            TypeCtorPlan::VectorCast {
                piece: CtorPiece::Arg {
                    arg_index: 0,
                    matrix_col: None,
                    scalar_comp: None,
                    prefix_swizzle: Some((2, ty_vec2)),
                    cast: ExplicitCastPlan::Identity,
                    result_ty: ty_vec2,
                },
                result_ty: ty_vec2,
            }
        );
        let mixed_vec4 = plan_type_ctor(&mut types, ty_vec4, &[ty_vec3, ty_i32], 64).unwrap();
        match mixed_vec4 {
            TypeCtorPlan::VectorCompose { pieces, result_ty } => {
                assert_eq!(result_ty, ty_vec4);
                assert_eq!(pieces.len(), 2);
                assert_eq!(
                    pieces[1],
                    CtorPiece::Arg {
                        arg_index: 1,
                        matrix_col: None,
                        scalar_comp: None,
                        prefix_swizzle: None,
                        cast: ExplicitCastPlan::Coerce(Coercion::IntToFloat),
                        result_ty: ty_f32,
                    }
                );
            }
            other => panic!("expected VectorCompose, got {other:?}"),
        }
        assert!(plan_type_ctor(&mut types, ty_vec4, &[ty_f32, ty_f32], 64).is_err());
        assert!(plan_type_ctor(&mut types, ty_vec2, &[ty_f32, ty_f32, ty_f32], 64).is_err());
        let vec4_from_mat2 = plan_type_ctor(&mut types, ty_vec4, &[ty_mat2], 64).unwrap();
        assert!(matches!(
            vec4_from_mat2,
            TypeCtorPlan::VectorCompose { ref pieces, result_ty }
                if pieces.len() == 2 && result_ty == ty_vec4
        ));
        let mat3_diag = plan_type_ctor(&mut types, ty_mat3, &[ty_f32], 64).unwrap();
        assert!(matches!(
            mat3_diag,
            TypeCtorPlan::MatrixDiagonal {
                cols: VecSize::Three,
                rows: VecSize::Three,
                result_ty,
                ..
            } if result_ty == ty_mat3
        ));
        let mat3_from_mat2 = plan_type_ctor(&mut types, ty_mat3, &[ty_mat2], 64).unwrap();
        match mat3_from_mat2 {
            TypeCtorPlan::MatrixCompose {
                columns, result_ty, ..
            } => {
                assert_eq!(result_ty, ty_mat3);
                assert_eq!(columns.len(), 3);
                assert!(matches!(
                    columns[2],
                    MatrixColPlan::Compose(ref elems)
                        if elems[2]
                            == CtorPiece::FloatPad {
                                scalar: ScalarTy::F32,
                                value: MatrixPad::One,
                                ty: ty_f32,
                            }
                ));
            }
            other => panic!("expected MatrixCompose, got {other:?}"),
        }
        let mat2_from_vec4 = plan_type_ctor(&mut types, ty_mat2, &[ty_vec4], 64).unwrap();
        assert!(matches!(
            mat2_from_vec4,
            TypeCtorPlan::MatrixCompose { ref columns, result_ty, .. }
                if columns.len() == 2 && result_ty == ty_mat2
        ));
        let struct_ctor = plan_type_ctor(&mut types, ty_local_s, &[ty_i32, ty_f32], 64).unwrap();
        match struct_ctor {
            TypeCtorPlan::StructCompose { field_convs, .. } => {
                assert_eq!(
                    field_convs[0],
                    Ok(OperandConv::Coerce {
                        kind: Coercion::IntToFloat,
                        target_ty: ty_f32,
                    })
                );
                assert_eq!(field_convs[1], Ok(OperandConv::None));
            }
            other => panic!("expected StructCompose, got {other:?}"),
        }
        assert!(plan_type_ctor(&mut types, ty_local_s, &[ty_f32], 64).is_err());
        assert!(plan_type_ctor(&mut types, ty_arr2_f32, &[ty_f32], 64).is_err());
        assert_eq!(
            common_numeric_scalar(&mut types, ScalarTy::I32, ScalarTy::F64),
            Some(ScalarTy::F64)
        );
        assert_eq!(
            common_numeric_scalar(&mut types, ScalarTy::Bool, ScalarTy::F32),
            None
        );
        assert_eq!(
            plan_implicit_conversion(&types, ty_uvec2, ty_dvec2, 64),
            Ok(OperandConv::Coerce {
                kind: Coercion::UintToDouble,
                target_ty: ty_dvec2,
            })
        );
    }
}
