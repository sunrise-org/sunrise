use std::collections::BTreeMap;

use crate::arena::Arena;
use crate::ast::{MemoryQual, ParamDir, TranslationUnit};
use crate::diag::DiagnosticBag;
use crate::env::{Environment, ProgramInput, StageSource};
use crate::hir::{
    HirExpr, HirExprId, HirExprKind, HirFuncId, HirFunction, HirStmt, HirStmtId, HirStmtKind,
    StageEntryInterface, TypedStage,
};
use crate::lex::lexer::lex_stage;
use crate::limits::Limits;
use crate::parse::parse_preprocessed;
use crate::pp::engine::preprocess;
use crate::pp::{NoIncludes, PreprocessInput, PreprocessedStage};
use crate::result::{CompileError, CompiledProgram};
use crate::sema::check::check_stage;
use crate::sema::program::{LinkedProgram, check_and_link_program};
use crate::span::{OriginSegment, SourceMap, Span};
use crate::stage::{Profile, StageKind, VersionDirective};
use crate::sym::{FunctionSig, ParamSig, Symbol, SymbolArena, SymbolId, SymbolKind};
use crate::types::{StructFieldTy, Type, TypeArena, TypeId};

#[path = "../tests/support/backends.rs"]
mod backends;

pub(crate) use backends::{
    BackendCheckOpts, BackendKind, BackendOutputs, SPIRV_MAGIC, try_validate_all_backends,
    validate_all_backends, validate_module, write_one_backend,
};

pub(crate) fn empty_stage(stage: StageKind) -> TypedStage {
    TypedStage {
        stage,
        version: VersionDirective::default(),
        extensions: Vec::new(),
        source_map: SourceMap::default(),
        comments: Vec::new(),
        types: TypeArena::new(),
        symbols: SymbolArena::default(),
        exprs: Arena::new(),
        stmts: Arena::new(),
        functions: Arena::new(),
        entry: None,
        globals: Vec::new(),
        global_inits: Vec::new(),
        builtin_block_redeclarations: Vec::new(),
        geometry_layout: None,
        tess_control_layout: None,
        tess_eval_layout: None,
        compute_layout: None,
        early_fragment_tests: false,
        depth_layout: None,
        diagnostics: Vec::new(),
    }
}

pub(crate) fn empty_stage_with_version(
    stage: StageKind,
    number: u32,
    profile: Profile,
) -> TypedStage {
    let mut s = empty_stage(stage);
    s.version = VersionDirective {
        number,
        profile,
        span: Span::SYNTHETIC,
    };
    s
}

pub(crate) fn make_source_map(file: &str, segments: &[(u32, u32, u32, u32)]) -> SourceMap {
    let mut sm = SourceMap::default();
    let fid = sm.intern_file(file);
    for &(out_start, out_end, line, column) in segments {
        sm.segments.push(OriginSegment {
            out_start,
            out_end,
            file: fid,
            line,
            column,
            from_macro: false,
        });
    }
    sm
}

pub(crate) fn empty_entry_interface(stage: StageKind) -> StageEntryInterface {
    StageEntryInterface {
        entry_name: "main".to_owned(),
        inputs: Vec::new(),
        outputs: Vec::new(),
        workgroup_size: if stage == StageKind::Compute {
            [1, 1, 1]
        } else {
            [0, 0, 0]
        },
        early_depth_test: false,
        depth_layout: None,
    }
}

pub(crate) fn add_symbol_at(
    stage: &mut TypedStage,
    name: &str,
    ty: TypeId,
    kind: SymbolKind,
    span: Span,
) -> SymbolId {
    stage
        .symbols
        .symbols
        .alloc(Symbol::new(name, ty, kind, span))
}

pub(crate) fn add_symbol(
    stage: &mut TypedStage,
    name: &str,
    ty: TypeId,
    kind: SymbolKind,
) -> SymbolId {
    add_symbol_at(stage, name, ty, kind, Span::SYNTHETIC)
}

pub(crate) fn add_global_with(
    stage: &mut TypedStage,
    name: &str,
    ty: TypeId,
    kind: SymbolKind,
    binding: Option<(u32, u32)>,
    memory: MemoryQual,
    span: Span,
) -> SymbolId {
    assert!(
        !matches!(kind, SymbolKind::Local | SymbolKind::Param { .. }),
        "add_global_with called with non-global symbol kind: {kind:?}"
    );
    let id = add_symbol_at(stage, name, ty, kind, span);
    let sym = stage.symbols.symbols.get_mut(id);
    if let Some((set, bind)) = binding {
        sym.binding.set = Some(set);
        sym.binding.binding = Some(bind);
    }
    sym.memory = memory;
    stage.globals.push(id);
    id
}

pub(crate) fn add_global_at(
    stage: &mut TypedStage,
    name: &str,
    ty: TypeId,
    kind: SymbolKind,
    span: Span,
) -> SymbolId {
    add_global_with(stage, name, ty, kind, None, MemoryQual::default(), span)
}

pub(crate) fn add_global(
    stage: &mut TypedStage,
    name: &str,
    ty: TypeId,
    kind: SymbolKind,
) -> SymbolId {
    add_global_with(
        stage,
        name,
        ty,
        kind,
        None,
        MemoryQual::default(),
        Span::SYNTHETIC,
    )
}

pub(crate) fn add_fn_at(
    stage: &mut TypedStage,
    name: &str,
    params: Vec<(SymbolId, ParamDir)>,
    ret_ty: TypeId,
    body: Vec<HirStmtId>,
    reachable: bool,
    span: Span,
) -> HirFuncId {
    let mut param_syms = Vec::with_capacity(params.len());
    let mut param_sigs = Vec::with_capacity(params.len());
    for (sym_id, dir) in params {
        let s = stage.symbols.symbols.get(sym_id);
        param_syms.push(sym_id);
        param_sigs.push(ParamSig {
            name: Some(s.name.clone()),
            ty: s.ty,
            dir,
            memory: s.memory,
            symbol: Some(sym_id),
        });
    }
    let sig = stage.symbols.func_sigs.alloc(FunctionSig {
        name: name.to_owned(),
        ret_ty,
        params: param_sigs,
        has_body: true,
        span,
    });
    stage.functions.alloc(HirFunction {
        name: name.to_owned(),
        sig,
        params: param_syms,
        ret_ty,
        body,
        span,
        reachable,
        writes_storage: false,
    })
}

pub(crate) fn add_fn(
    stage: &mut TypedStage,
    name: &str,
    params: Vec<(SymbolId, ParamDir)>,
    ret_ty: TypeId,
    body: Vec<HirStmtId>,
    reachable: bool,
) -> HirFuncId {
    add_fn_at(
        stage,
        name,
        params,
        ret_ty,
        body,
        reachable,
        Span::SYNTHETIC,
    )
}

pub(crate) fn add_main_at(
    stage: &mut TypedStage,
    body: Vec<HirStmtId>,
    reachable: bool,
    span: Span,
) -> HirFuncId {
    let void_ty = stage.types.intern(Type::Void);
    let fid = add_fn_at(stage, "main", Vec::new(), void_ty, body, reachable, span);
    stage.entry = Some(fid);
    fid
}

pub(crate) fn add_main(stage: &mut TypedStage, body: Vec<HirStmtId>, reachable: bool) -> HirFuncId {
    add_main_at(stage, body, reachable, Span::SYNTHETIC)
}

pub(crate) fn add_expr_at(
    stage: &mut TypedStage,
    kind: HirExprKind,
    ty: TypeId,
    span: Span,
) -> HirExprId {
    stage.exprs.alloc(HirExpr { kind, ty, span })
}

pub(crate) fn add_expr(stage: &mut TypedStage, kind: HirExprKind, ty: TypeId) -> HirExprId {
    add_expr_at(stage, kind, ty, Span::SYNTHETIC)
}

pub(crate) fn add_stmt_at(stage: &mut TypedStage, kind: HirStmtKind, span: Span) -> HirStmtId {
    stage.stmts.alloc(HirStmt { kind, span })
}

pub(crate) fn add_stmt(stage: &mut TypedStage, kind: HirStmtKind) -> HirStmtId {
    add_stmt_at(stage, kind, Span::SYNTHETIC)
}

pub(crate) fn make_field(name: &str, ty: TypeId, offset: Option<u32>) -> StructFieldTy {
    let mut field = StructFieldTy::plain(name, ty);
    field.offset = offset;
    field
}

pub(crate) fn push_entry_point(
    module: &mut naga::Module,
    name: &str,
    stage: naga::ShaderStage,
    workgroup_size: [u32; 3],
    function: naga::Function,
) {
    module.entry_points.push(naga::EntryPoint {
        name: name.to_owned(),
        stage,
        early_depth_test: None,
        workgroup_size,
        workgroup_size_overrides: None,
        function,
        mesh_info: None,
        task_payload: None,
        incoming_ray_payload: None,
    });
}

pub(crate) fn push_compute_entry(module: &mut naga::Module, func: naga::Function) {
    push_entry_point(module, "main", naga::ShaderStage::Compute, [1, 1, 1], func);
}

pub(crate) fn push_empty_compute_entry(module: &mut naga::Module) {
    push_compute_entry(
        module,
        naga::Function {
            name: Some("main".to_owned()),
            ..naga::Function::default()
        },
    );
}

pub(crate) fn push_fragment_entry(module: &mut naga::Module, func: naga::Function) {
    push_entry_point(module, "main", naga::ShaderStage::Fragment, [0, 0, 0], func);
}

pub(crate) fn stage_src<'a>(stage: StageKind, file: &'a str, source: &'a str) -> StageSource<'a> {
    StageSource {
        stage,
        file,
        dir: "",
        source,
    }
}

#[track_caller]
pub(crate) fn parse_stage_src(
    stage: StageKind,
    file: &str,
    src: &str,
    env: &Environment,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> (PreprocessedStage, TranslationUnit) {
    let pp = preprocess(
        &PreprocessInput {
            stage,
            file,
            dir: "",
            source: src,
            defines: &env.defines,
            dialect: &env.dialect,
            limits,
        },
        &NoIncludes,
    )
    .unwrap_or_else(|err| panic!("preprocess failed for {file}: {err}"));
    diags.extend(pp.diagnostics.iter().cloned());
    let tokens = lex_stage(&pp, &env.dialect, limits, diags);
    let unit = parse_preprocessed(&pp, &tokens, &env.dialect, limits, diags);
    (pp, unit)
}

#[track_caller]
pub(crate) fn check_stage_src(
    stage: StageKind,
    src: &str,
    env: &Environment,
    limits: &Limits,
) -> (TypedStage, DiagnosticBag) {
    let mut diags = DiagnosticBag::new(limits.max_diagnostics);
    let (pp, unit) = parse_stage_src(stage, "test.glsl", src, env, limits, &mut diags);
    let typed = check_stage(&unit, &pp, env, limits, &mut diags);
    (typed, diags)
}

#[track_caller]
pub(crate) fn link_stages_src(
    stages: &[StageSource<'_>],
    env: &Environment,
    limits: &Limits,
) -> (LinkedProgram, DiagnosticBag) {
    let mut diags = DiagnosticBag::new(limits.max_diagnostics);
    let mut parsed = Vec::with_capacity(stages.len());
    for s in stages {
        parsed.push(parse_stage_src(
            s.stage, s.file, s.source, env, limits, &mut diags,
        ));
    }
    let linked = check_and_link_program(&parsed, env, limits, &mut diags);
    (linked, diags)
}

pub(crate) fn try_compile_stages(
    stages: &[StageSource<'_>],
    env: &Environment,
    limits: &Limits,
) -> Result<CompiledProgram, CompileError> {
    crate::compile_program(&ProgramInput {
        stages,
        env,
        includes: &NoIncludes,
        limits,
        allow_extra_resource: None,
    })
}

#[track_caller]
pub(crate) fn compile_stages(
    stages: &[StageSource<'_>],
    env: &Environment,
    limits: &Limits,
) -> CompiledProgram {
    try_compile_stages(stages, env, limits)
        .unwrap_or_else(|err| panic!("compile_program failed: {err}"))
}

pub(crate) fn try_compile_stage(
    stage: StageKind,
    file: &str,
    source: &str,
    env: &Environment,
    limits: &Limits,
) -> Result<CompiledProgram, CompileError> {
    let stages = [stage_src(stage, file, source)];
    try_compile_stages(&stages, env, limits)
}

#[track_caller]
pub(crate) fn compile_stage(
    stage: StageKind,
    file: &str,
    source: &str,
    env: &Environment,
    limits: &Limits,
) -> CompiledProgram {
    try_compile_stage(stage, file, source, env, limits)
        .unwrap_or_else(|err| panic!("compile_program failed for {file}: {err}"))
}

#[track_caller]
pub(crate) fn compile_and_validate_stages(
    stages: &[StageSource<'_>],
    env: &Environment,
    limits: &Limits,
    opts: BackendCheckOpts,
) -> (CompiledProgram, BTreeMap<StageKind, BackendOutputs>) {
    let compiled = compile_stages(stages, env, limits);
    let outputs = validate_compiled_program(&compiled, opts);
    (compiled, outputs)
}

#[track_caller]
pub(crate) fn validate_compiled_program(
    compiled: &CompiledProgram,
    opts: BackendCheckOpts,
) -> BTreeMap<StageKind, BackendOutputs> {
    let mut out = BTreeMap::new();
    for (&stage, stage_mod) in &compiled.stages {
        let stage_out = try_validate_all_backends(&stage_mod.module, opts)
            .unwrap_or_else(|err| panic!("{stage:?} stage: {err}"));
        out.insert(stage, stage_out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::AssignOp;
    use crate::diag::{DiagCode, DialectLeniency, Severity};
    use crate::emit::emit_program;
    use crate::emit::entry::emit_stage_module;
    use crate::hir::{CallTarget, ComputeLayout, TypedProgram};
    use crate::lower::lower_program;
    use crate::pp::MacroDefine;
    use crate::sym::{BuiltinVar, ConstValue};
    use crate::types::{LayoutRule, ScalarTy, StructDef, VecSize};

    fn lower_and_emit_stages(stages: Vec<(StageKind, TypedStage)>) -> CompiledProgram {
        let linked = LinkedProgram {
            program: TypedProgram {
                stages: stages.into_iter().collect(),
                diagnostics: Vec::new(),
            },
            const_directives: Vec::new(),
            comment_directives: Vec::new(),
        };
        let env = Environment::default();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let lowered = lower_program(linked, &env, &limits, None, &mut diags);
        assert!(
            !diags.has_errors(),
            "lower_program failed: {:?}",
            diags.as_slice()
        );
        let compiled = emit_program(lowered, &limits, &mut diags)
            .unwrap_or_else(|err| panic!("emit_program failed: {err}"));
        assert!(
            !diags.has_errors(),
            "emit_program diagnostics: {:?}",
            diags.as_slice()
        );
        compiled
    }

    #[test]
    fn stage_helpers_lower_emit_and_pass_all_five_backends() {
        let mut vs = empty_stage_with_version(StageKind::Vertex, 450, Profile::Core);
        vs.source_map = make_source_map("test.vsh", &[(0, 64, 1, 1)]);

        let f32_ty = vs.types.scalar(ScalarTy::F32);
        let vec4_ty = vs.types.vec(ScalarTy::F32, VecSize::Four);
        let ubo_ty = vs.types.intern(Type::Struct(StructDef {
            name: Some("Params".to_owned()),
            fields: vec![
                make_field("offset", vec4_ty, Some(0)),
                make_field("scale", f32_ty, Some(16)),
            ],
            layout: Some(LayoutRule::Std140),
            size: 32,
            align: 16,
            is_interface_block: true,
        }));

        let ubo_sym = add_global_with(
            &mut vs,
            "u_params",
            ubo_ty,
            SymbolKind::UniformBlock {
                block_name: "Params".to_owned(),
            },
            Some((0, 0)),
            MemoryQual::default(),
            Span::SYNTHETIC,
        );
        let pos_sym = add_global(
            &mut vs,
            "gl_Position",
            vec4_ty,
            SymbolKind::Builtin(BuiltinVar::Position),
        );

        let p_sym = add_symbol(
            &mut vs,
            "p",
            vec4_ty,
            SymbolKind::Param { dir: ParamDir::In },
        );
        let tmp_sym = add_symbol(&mut vs, "tmp", vec4_ty, SymbolKind::Local);
        let p_ref = add_expr(&mut vs, HirExprKind::Symbol(p_sym), vec4_ty);
        let tmp_decl = add_stmt(
            &mut vs,
            HirStmtKind::LocalDecl {
                symbol: tmp_sym,
                init: Some(p_ref),
            },
        );
        let tmp_ref = add_expr(&mut vs, HirExprKind::Symbol(tmp_sym), vec4_ty);
        let ret_stmt = add_stmt(&mut vs, HirStmtKind::Return(Some(tmp_ref)));
        let helper_id = add_fn(
            &mut vs,
            "identity",
            vec![(p_sym, ParamDir::In)],
            vec4_ty,
            vec![tmp_decl, ret_stmt],
            true,
        );

        let ubo_ref = add_expr(&mut vs, HirExprKind::Symbol(ubo_sym), ubo_ty);
        let offset_field = add_expr(
            &mut vs,
            HirExprKind::Field {
                base: ubo_ref,
                field_index: 0,
            },
            vec4_ty,
        );
        let call_helper = add_expr(
            &mut vs,
            HirExprKind::Call {
                target: CallTarget::User(helper_id),
                args: vec![offset_field],
            },
            vec4_ty,
        );
        let pos_ref = add_expr(&mut vs, HirExprKind::Symbol(pos_sym), vec4_ty);
        let assign_pos = add_expr(
            &mut vs,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: pos_ref,
                rhs: call_helper,
            },
            vec4_ty,
        );
        let set_pos_stmt = add_stmt(&mut vs, HirStmtKind::Expr(assign_pos));
        add_main(&mut vs, vec![set_pos_stmt], true);

        let mut fs = empty_stage(StageKind::Fragment);
        let fs_vec4 = fs.types.vec(ScalarTy::F32, VecSize::Four);
        let fs_f32 = fs.types.scalar(ScalarTy::F32);
        let out_sym = add_global(&mut fs, "o_color", fs_vec4, SymbolKind::StageOutput);
        fs.symbols.symbols.get_mut(out_sym).binding.location = Some(0);
        let one = add_expr(&mut fs, HirExprKind::Const(ConstValue::F32(1.0)), fs_f32);
        let white = add_expr(
            &mut fs,
            HirExprKind::Compose {
                ty: fs_vec4,
                components: vec![one, one, one, one],
            },
            fs_vec4,
        );
        let out_ref = add_expr(&mut fs, HirExprKind::Symbol(out_sym), fs_vec4);
        let assign_out = add_expr(
            &mut fs,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: out_ref,
                rhs: white,
            },
            fs_vec4,
        );
        let set_out_stmt = add_stmt(&mut fs, HirStmtKind::Expr(assign_out));
        add_main(&mut fs, vec![set_out_stmt], true);

        let compiled =
            lower_and_emit_stages(vec![(StageKind::Vertex, vs), (StageKind::Fragment, fs)]);
        let outputs = validate_compiled_program(&compiled, BackendCheckOpts::default());
        assert_eq!(outputs.len(), 2);
        for out in outputs.values() {
            assert_eq!(out.spv[0], SPIRV_MAGIC);
            assert!(out.spv.len() > 5);
            assert!(!out.hlsl.is_empty());
            assert!(!out.msl.is_empty());
            assert!(!out.glsl.is_empty());
            assert!(out.wgsl.as_deref().is_some_and(|w| !w.is_empty()));
        }
    }

    #[test]
    fn span_and_global_with_builders_stamp_metadata_and_locations() {
        let mut stage = empty_stage(StageKind::Fragment);
        stage.source_map = make_source_map("loc.fsh", &[(0, 20, 1, 1), (20, 60, 7, 3)]);
        let f32_ty = stage.types.scalar(ScalarTy::F32);
        let void_ty = stage.types.intern(Type::Void);

        let mem = MemoryQual {
            readonly: true,
            coherent: true,
            ..MemoryQual::default()
        };
        let g = add_global_with(
            &mut stage,
            "u_buf",
            f32_ty,
            SymbolKind::UniformLoose,
            Some((2, 5)),
            mem,
            Span::new(2, 7),
        );
        let g_sym = stage.symbols.symbols.get(g);
        assert_eq!(g_sym.span, Span::new(2, 7));
        assert_eq!(g_sym.binding.set, Some(2));
        assert_eq!(g_sym.binding.binding, Some(5));
        assert_eq!(g_sym.memory, mem);
        assert_eq!(stage.globals, vec![g]);

        let g2 = add_global_at(
            &mut stage,
            "u_plain",
            f32_ty,
            SymbolKind::UniformLoose,
            Span::new(8, 15),
        );
        assert_eq!(stage.symbols.symbols.get(g2).span, Span::new(8, 15));
        assert_eq!(stage.symbols.symbols.get(g2).binding.set, None);

        let loc_sym = add_symbol_at(
            &mut stage,
            "x",
            f32_ty,
            SymbolKind::Local,
            Span::new(16, 17),
        );
        assert_eq!(stage.symbols.symbols.get(loc_sym).span, Span::new(16, 17));
        assert!(!stage.globals.contains(&loc_sym));

        let call_missing = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(crate::arena::Idx::from_raw(99)),
                args: Vec::new(),
            },
            void_ty,
            Span::new(24, 38),
        );
        let call_stmt = add_stmt_at(
            &mut stage,
            HirStmtKind::Expr(call_missing),
            Span::new(24, 39),
        );
        let main_id = add_main_at(&mut stage, vec![call_stmt], true, Span::new(20, 40));

        assert_eq!(stage.exprs.get(call_missing).span, Span::new(24, 38));
        assert_eq!(stage.stmts.get(call_stmt).span, Span::new(24, 39));
        assert_eq!(stage.functions.get(main_id).span, Span::new(20, 40));
        let main_sig = stage.functions.get(main_id).sig;
        assert_eq!(
            stage.symbols.func_sigs.get(main_sig).span,
            Span::new(20, 40)
        );

        let iface = empty_entry_interface(StageKind::Fragment);
        assert_eq!(iface.workgroup_size, [0, 0, 0]);
        assert_eq!(
            empty_entry_interface(StageKind::Compute).workgroup_size,
            [1, 1, 1]
        );

        let mut diags = DiagnosticBag::new(16);
        assert!(
            emit_stage_module(
                &stage,
                &iface,
                naga::valid::Capabilities::empty(),
                &Limits::default(),
                &mut diags,
            )
            .is_none()
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.file == "loc.fsh" && d.line == 7 && d.column > 0),
            "expected error mapped to loc.fsh:7, got {:?}",
            diags.as_slice()
        );
    }

    #[test]
    #[should_panic(expected = "non-global symbol kind")]
    fn add_global_with_rejects_local_symbol() {
        let mut stage = empty_stage(StageKind::Compute);
        let f32_ty = stage.types.scalar(ScalarTy::F32);
        add_global_with(
            &mut stage,
            "bad",
            f32_ty,
            SymbolKind::Local,
            None,
            MemoryQual::default(),
            Span::SYNTHETIC,
        );
    }

    #[test]
    fn naga_entry_point_helpers_validate_compute_and_fragment() {
        let mut cs_mod = naga::Module::default();
        push_empty_compute_entry(&mut cs_mod);
        let cs_out = validate_all_backends(&cs_mod, BackendCheckOpts::default());
        assert!(
            cs_out
                .wgsl
                .as_deref()
                .is_some_and(|w| w.contains("@compute"))
        );

        let mut fs_mod = naga::Module::default();
        push_fragment_entry(
            &mut fs_mod,
            naga::Function {
                name: Some("main".to_owned()),
                ..naga::Function::default()
            },
        );
        let fs_out = validate_all_backends(&fs_mod, BackendCheckOpts::default());
        assert!(
            fs_out
                .wgsl
                .as_deref()
                .is_some_and(|w| w.contains("@fragment"))
        );
    }

    #[test]
    fn source_pipeline_helpers_parse_check_link_and_compile() {
        let mut env = Environment::default();
        env.defines.push(MacroDefine::value("TEST_SCALE", "2.0"));
        let limits = Limits::default();

        let src = "\
#version 450 core
layout(location = 0) out vec4 o_color;
void main() {
    o_color = vec4(TEST_SCALE);
}
";
        let mut parse_diags = DiagnosticBag::new(limits.max_diagnostics);
        let (pp, unit) = parse_stage_src(
            StageKind::Fragment,
            "defined.fsh",
            src,
            &env,
            &limits,
            &mut parse_diags,
        );
        assert!(!parse_diags.has_errors(), "{:?}", parse_diags.as_slice());
        assert!(pp.text.contains("2.0"));
        assert_eq!(unit.version.number, 450);

        // Regression test: check_stage_src must honor env.defines (sema/check.rs::check_src_with_env dropped them).
        let (typed, check_diags) = check_stage_src(StageKind::Fragment, src, &env, &limits);
        assert!(!check_diags.has_errors(), "{:?}", check_diags.as_slice());
        assert!(typed.entry.is_some());

        let vert = "\
#version 450 core
void main() {
    gl_Position = vec4(0.0, 0.0, 0.0, 1.0);
}
";
        let vf = [
            stage_src(StageKind::Vertex, "p.vsh", vert),
            stage_src(StageKind::Fragment, "p.fsh", src),
        ];
        let (linked, link_diags) = link_stages_src(&vf, &env, &limits);
        assert!(!link_diags.has_errors(), "{:?}", link_diags.as_slice());
        assert_eq!(linked.program.stages.len(), 2);

        let (compiled, outputs) =
            compile_and_validate_stages(&vf, &env, &limits, BackendCheckOpts::default());
        assert_eq!(compiled.stages.len(), 2);
        assert_eq!(outputs.len(), 2);

        let cs_src = "\
#version 450 core
layout(local_size_x = 4) in;
void main() {}
";
        let cs = compile_stage(StageKind::Compute, "c.csh", cs_src, &env, &limits);
        assert!(cs.stages.contains_key(&StageKind::Compute));

        let err = try_compile_stage(
            StageKind::Fragment,
            "bad.fsh",
            "#version 450 core\nvoid main() { float x = ; }\n",
            &env,
            &limits,
        )
        .expect_err("broken source must fail");
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::UnexpectedToken)
        );
    }

    #[test]
    fn parse_stage_src_honors_declaration_syntax_policy() {
        let source = "#version 460 core\nflat flat in int index;\n";
        let limits = Limits::default();
        let mut env = Environment::default();
        let mut lenient = DiagnosticBag::new(limits.max_diagnostics);
        parse_stage_src(
            StageKind::Fragment,
            "test.fsh",
            source,
            &env,
            &limits,
            &mut lenient,
        );
        assert!(!lenient.has_errors(), "{:?}", lenient.as_slice());
        assert!(lenient.as_slice().iter().any(|diag| {
            diag.severity == Severity::Warning
                && diag.code == DiagCode::DialectLeniency(DialectLeniency::LooseDeclarationSyntax)
        }));

        env.dialect.allow_loose_declaration_syntax = false;
        let mut strict = DiagnosticBag::new(limits.max_diagnostics);
        parse_stage_src(
            StageKind::Fragment,
            "test.fsh",
            source,
            &env,
            &limits,
            &mut strict,
        );
        assert!(strict.as_slice().iter().any(|diag| {
            diag.severity == Severity::Error && diag.code == DiagCode::UnexpectedToken
        }));
    }

    #[test]
    fn compute_stage_from_empty_stage_lowers_emits_and_validates() {
        let mut cs = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        cs.compute_layout = Some(ComputeLayout {
            local_size: [4, 1, 1],
        });
        add_main(&mut cs, Vec::new(), true);

        let compiled = lower_and_emit_stages(vec![(StageKind::Compute, cs)]);
        let out = validate_all_backends(
            &compiled.stages[&StageKind::Compute].module,
            BackendCheckOpts::default(),
        );
        assert_eq!(out.spv[0], SPIRV_MAGIC);
        assert!(out.wgsl.as_deref().is_some_and(|w| w.contains("@compute")));
    }

    #[test]
    fn invalid_module_fails_validation_with_clear_message() {
        let mut module = naga::Module::default();
        // Vertex entry point without a BuiltIn::Position output is invalid in Naga.
        push_entry_point(
            &mut module,
            "main",
            naga::ShaderStage::Vertex,
            [0, 0, 0],
            naga::Function {
                name: Some("main".to_owned()),
                ..naga::Function::default()
            },
        );

        let err = try_validate_all_backends(&module, BackendCheckOpts::default())
            .expect_err("invalid vertex module must fail validation");
        assert!(
            err.contains("naga validation failed"),
            "unexpected validation error message: {err}"
        );
    }

    #[test]
    #[should_panic(expected = "naga validation failed")]
    fn validate_all_backends_panics_on_invalid_module() {
        let mut module = naga::Module::default();
        push_entry_point(
            &mut module,
            "main",
            naga::ShaderStage::Vertex,
            [0, 0, 0],
            naga::Function::default(),
        );
        validate_all_backends(&module, BackendCheckOpts::default());
    }

    #[test]
    fn module_without_entry_points_fails_clearly() {
        let module = naga::Module::default();
        let err = try_validate_all_backends(&module, BackendCheckOpts::default())
            .expect_err("module with no entry points must fail");
        assert!(
            err.contains("no entry points"),
            "unexpected error message: {err}"
        );
    }

    #[test]
    fn skip_wgsl_allows_non_wgsl_isnan_while_default_rejects_it() {
        let mut module = naga::Module::default();
        let f32_ty = module.types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Scalar(naga::Scalar::F32),
            },
            naga::Span::UNDEFINED,
        );
        let bool_ty = module.types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Scalar(naga::Scalar::BOOL),
            },
            naga::Span::UNDEFINED,
        );
        let mut func = naga::Function {
            name: Some("main".to_owned()),
            ..naga::Function::default()
        };
        let dst = func.local_variables.append(
            naga::LocalVariable {
                name: Some("flag".to_owned()),
                ty: bool_ty,
                init: None,
            },
            naga::Span::UNDEFINED,
        );
        let dst_ptr = func
            .expressions
            .append(naga::Expression::LocalVariable(dst), naga::Span::UNDEFINED);
        let z = func
            .expressions
            .append(naga::Expression::ZeroValue(f32_ty), naga::Span::UNDEFINED);
        let is_nan = func.expressions.append(
            naga::Expression::Relational {
                fun: naga::RelationalFunction::IsNan,
                argument: z,
            },
            naga::Span::UNDEFINED,
        );
        func.body.push(
            naga::Statement::Emit(naga::Range::new_from_bounds(is_nan, is_nan)),
            naga::Span::UNDEFINED,
        );
        func.body.push(
            naga::Statement::Store {
                pointer: dst_ptr,
                value: is_nan,
            },
            naga::Span::UNDEFINED,
        );
        push_compute_entry(&mut module, func);

        let err = try_validate_all_backends(&module, BackendCheckOpts::default())
            .expect_err("default options must fail WGSL on RelationalFunction::IsNan");
        assert!(
            err.contains("WGSL backend failed"),
            "error should name WGSL backend, got: {err}"
        );

        let out = validate_all_backends(
            &module,
            BackendCheckOpts {
                skip_wgsl: true,
                ..BackendCheckOpts::default()
            },
        );
        assert_eq!(out.spv[0], SPIRV_MAGIC);
        assert!(out.wgsl.is_none());
    }

    #[test]
    fn checks_every_entry_point_not_only_first() {
        let mut module = naga::Module::default();
        for name in ["ep_a", "ep_b"] {
            push_entry_point(
                &mut module,
                name,
                naga::ShaderStage::Compute,
                [1, 1, 1],
                naga::Function {
                    name: Some(name.to_owned()),
                    ..naga::Function::default()
                },
            );
        }

        let out = validate_all_backends(&module, BackendCheckOpts::default());
        assert!(out.hlsl.contains("ep_b"));
        assert!(out.msl.contains("ep_b"));
        assert!(
            out.wgsl
                .as_deref()
                .is_some_and(|w| w.contains("ep_a") && w.contains("ep_b"))
        );
    }

    #[test]
    fn subgroup_capabilities_pass_all_five_backends() {
        let mut module = naga::Module::default();
        let uvec4_ty = module.types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Vector {
                    size: naga::VectorSize::Quad,
                    scalar: naga::Scalar::U32,
                },
            },
            naga::Span::UNDEFINED,
        );
        let mut func = naga::Function {
            name: Some("main".to_owned()),
            ..naga::Function::default()
        };
        let local = func.local_variables.append(
            naga::LocalVariable {
                name: Some("b".to_owned()),
                ty: uvec4_ty,
                init: None,
            },
            naga::Span::UNDEFINED,
        );
        let local_ptr = func.expressions.append(
            naga::Expression::LocalVariable(local),
            naga::Span::UNDEFINED,
        );
        let ballot_res = func.expressions.append(
            naga::Expression::SubgroupBallotResult,
            naga::Span::UNDEFINED,
        );
        func.body.push(
            naga::Statement::SubgroupBallot {
                result: ballot_res,
                predicate: None,
            },
            naga::Span::UNDEFINED,
        );
        func.body.push(
            naga::Statement::Store {
                pointer: local_ptr,
                value: ballot_res,
            },
            naga::Span::UNDEFINED,
        );
        push_compute_entry(&mut module, func);

        let out = validate_all_backends(
            &module,
            BackendCheckOpts::with_capabilities(naga::valid::Capabilities::SUBGROUP),
        );
        assert_eq!(out.spv[0], SPIRV_MAGIC);
        assert!(
            out.wgsl
                .as_deref()
                .is_some_and(|w| w.contains("subgroupBallot"))
        );
    }
}
