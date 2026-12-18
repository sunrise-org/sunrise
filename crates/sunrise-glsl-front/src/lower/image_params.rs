use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write;

use crate::ast::{MemoryQual, ParamDir};
use crate::diag::{DiagCode, DiagnosticBag};
use crate::env::Environment;
use crate::hir::{
    CallTarget, HirExprId, HirExprKind, HirFuncId, HirFunction, HirStmtId, HirStmtKind,
    ImageAtomicOp, ImageAtomicOperands, ImageCoordCapture, ImageQueryKind, TypedProgram,
    TypedStage,
};
use crate::hir_walk::{
    self, HirStmtChild, HirVisitor, HirWalkError, ReachableRoots, VisitControl, VisitOpts,
};
use crate::limits::Limits;
use crate::lower::handle_dispatch::{
    DispatchBuildError, DispatchNamePolicy, HandleDispatchError, HandleDispatchLimits,
    HandleLeafRef, HandleLeafResolution, HandleResolveError, HandleTree, SelectorAxis,
    build_multi_selector_dispatch_body, build_stmt_dispatch_body, build_value_dispatch_body,
    flatten_handle_tree_dedup, register_dispatch_helper, resolve_handle_tree,
};
use crate::lower::hir_build::HirBuilder;
use crate::result::{ImageReflection, ProgramReflection, UsedResources};
use crate::span::Span;
use crate::stage::{StageKind, StageMask};
use crate::sym::{BuiltinFn, FunctionSig, ParamSig, SymbolId, SymbolKind};
use crate::types::{ImageDim, ImageFormat, SampledKind, ScalarTy, StorageAccess, Type, TypeId};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ImageUsage {
    load: bool,
    store: bool,
    atomic: bool,
}

impl ImageUsage {
    fn merge(&mut self, other: Self) {
        self.load |= other.load;
        self.store |= other.store;
        self.atomic |= other.atomic;
    }
}

#[derive(Clone, Copy)]
struct ImageTypeInfo {
    dim: ImageDim,
    arrayed: bool,
    multisampled: bool,
    kind: SampledKind,
    format: ImageFormat,
    access: StorageAccess,
}

struct ProgramImageInfo {
    dim: ImageDim,
    arrayed: bool,
    multisampled: bool,
    kind: SampledKind,
    declared_format: ImageFormat,
    explicit_binding: (Option<u32>, Option<u32>),
    decl_stage: StageKind,
    decl_span: Span,
    declared_memory: MemoryQual,
    declared_access: StorageAccess,
    stages: StageMask,
    usage: ImageUsage,
    stage_syms: Vec<(StageKind, SymbolId)>,
}

struct MonoCtx<'a> {
    env: &'a Environment,
    limits: &'a Limits,
    dispatch_limits: HandleDispatchLimits,
    storage_globals: BTreeSet<SymbolId>,
    template_params: BTreeMap<HirFuncId, Vec<usize>>,
    used_names: BTreeSet<String>,
    visited_funcs: BTreeSet<HirFuncId>,
    worklist: VecDeque<HirFuncId>,
    specializations: BTreeMap<(HirFuncId, Vec<SymbolId>), HirFuncId>,
    referenced_globals: BTreeSet<SymbolId>,
    total_clones: &'a mut usize,
    limit_reported: &'a mut bool,
    dispatch_counter: usize,
    max_depth: usize,
}

struct BuiltinLowerCtx<'a> {
    storage_globals: &'a BTreeSet<SymbolId>,
    used_names: &'a mut BTreeSet<String>,
    dispatch_counter: &'a mut usize,
    visited_exprs: BTreeSet<HirExprId>,
    dispatch_limits: HandleDispatchLimits,
    max_depth: usize,
}

pub(crate) fn lower_image_params(
    program: &mut TypedProgram,
    reflection: &mut ProgramReflection,
    used: &mut UsedResources,
    env: &Environment,
    limits: &Limits,
    allow_extra_resource: Option<&dyn Fn(&str) -> bool>,
    diags: &mut DiagnosticBag,
) {
    if !program_has_storage_images_or_params(program) {
        return;
    }

    let mut total_clones = 0usize;
    let mut limit_reported = false;
    let mut per_stage_usage: BTreeMap<StageKind, BTreeMap<SymbolId, ImageUsage>> = BTreeMap::new();

    for (&stage_kind, stage) in &mut program.stages {
        let stage_usage = lower_stage_images(
            stage,
            env,
            limits,
            &mut total_clones,
            &mut limit_reported,
            diags,
        );
        if stage_kind == StageKind::Vertex && stage_usage.values().any(|u| u.store || u.atomic) {
            used.vertex_writes_storage = true;
        }
        per_stage_usage.insert(stage_kind, stage_usage);
    }

    let mut program_images: BTreeMap<String, ProgramImageInfo> = BTreeMap::new();

    for (&stage_kind, stage) in &program.stages {
        let stage_usage = per_stage_usage.get(&stage_kind);
        for &sym_id in &stage.globals {
            let sym = stage.symbols.symbols.get(sym_id);
            if sym.kind != SymbolKind::StorageImage {
                continue;
            }
            let Some(img_ty) = image_type_info(stage, sym.ty) else {
                continue;
            };
            let resolved_format = resolve_declared_format(&sym.name, img_ty.format, env);
            let usage = stage_usage
                .and_then(|m| m.get(&sym_id))
                .copied()
                .unwrap_or_default();

            match program_images.get_mut(&sym.name) {
                None => {
                    program_images.insert(
                        sym.name.clone(),
                        ProgramImageInfo {
                            dim: img_ty.dim,
                            arrayed: img_ty.arrayed,
                            multisampled: img_ty.multisampled,
                            kind: img_ty.kind,
                            declared_format: resolved_format,
                            explicit_binding: (sym.binding.set, sym.binding.binding),
                            decl_stage: stage_kind,
                            decl_span: sym.span,
                            declared_memory: sym.memory,
                            declared_access: img_ty.access,
                            stages: StageMask::from_stage(stage_kind),
                            usage,
                            stage_syms: vec![(stage_kind, sym_id)],
                        },
                    );
                }
                Some(existing) => {
                    if existing.dim != img_ty.dim
                        || existing.arrayed != img_ty.arrayed
                        || existing.multisampled != img_ty.multisampled
                        || existing.kind != img_ty.kind
                    {
                        diags.stage_error(
                            stage,
                            DiagCode::CrossStageTypeMismatch,
                            Some(sym.span),
                            format!(
                                "storage image `{}` declared with incompatible image type across stages",
                                sym.name
                            ),
                        );
                    }
                    if existing.declared_format == ImageFormat::Unspecified
                        && resolved_format != ImageFormat::Unspecified
                    {
                        existing.declared_format = resolved_format;
                    } else if existing.declared_format != ImageFormat::Unspecified
                        && resolved_format != ImageFormat::Unspecified
                        && existing.declared_format != resolved_format
                    {
                        diags.stage_error(
                            stage,
                            DiagCode::ImageFormatMismatch,
                            Some(sym.span),
                            format!(
                                "storage image `{}` format `{}` conflicts with `{}` in another stage",
                                sym.name,
                                resolved_format.glsl_name(),
                                existing.declared_format.glsl_name()
                            ),
                        );
                    }
                    if existing.explicit_binding.0.is_none() {
                        existing.explicit_binding.0 = sym.binding.set;
                    }
                    if existing.explicit_binding.1.is_none() {
                        existing.explicit_binding.1 = sym.binding.binding;
                    }
                    existing.stages.insert(stage_kind);
                    existing.usage.merge(usage);
                    existing.stage_syms.push((stage_kind, sym_id));
                }
            }
        }
    }

    let fixed_map: BTreeMap<&str, (u32, u32)> = env
        .images
        .fixed_images
        .iter()
        .map(|nb| (nb.name.as_str(), (nb.set, nb.binding)))
        .collect();

    let mut occupied: BTreeSet<(u32, u32)> = used.bindings.keys().copied().collect();
    for fb in &env.images.fixed_images {
        occupied.insert((fb.set, fb.binding));
    }
    for existing in &reflection.images {
        occupied.insert((existing.set, existing.binding));
    }

    let mut next_dynamic_binding = initial_dynamic_image_binding(reflection, env);

    for (name, info) in &program_images {
        // WARN(spec-reading): reject multisampled storage images (image2DMS/image2DMSArray) as unsupported on WebGPU/Naga, GLSL 4.60 §4.1.7
        if info.multisampled {
            let source_map = program.stages.get(&info.decl_stage).map(|s| &s.source_map);
            diags.error(
                DiagCode::UnsupportedFeature,
                Some(info.decl_stage),
                source_map,
                Some(info.decl_span),
                format!("multisampled storage image `{name}` is not supported"),
            );
        }

        if info.declared_format == ImageFormat::Unspecified {
            let source_map = program.stages.get(&info.decl_stage).map(|s| &s.source_map);
            diags.error(
                DiagCode::ImageFormatMissing,
                Some(info.decl_stage),
                source_map,
                Some(info.decl_span),
                format!("storage image `{name}` requires a format qualifier"),
            );
        }

        let bound_format = env
            .images
            .rebind_formats
            .get(&info.declared_format)
            .copied()
            .unwrap_or(info.declared_format);

        let final_access =
            compute_final_access(info.usage, info.declared_memory, info.declared_access);

        let binding_pair = if let Some(&pair) = fixed_map.get(name.as_str()) {
            Some(pair)
        } else {
            let unknown_rejected = env.images.reject_unknown_images
                && !allow_extra_resource.is_some_and(|allow| allow(name.as_str()));
            if unknown_rejected {
                let source_map = program.stages.get(&info.decl_stage).map(|s| &s.source_map);
                diags.error(
                    DiagCode::UndeclaredResource,
                    Some(info.decl_stage),
                    source_map,
                    Some(info.decl_span),
                    format!("unknown storage image resource `{name}`"),
                );
                None
            } else if !env.images.dynamic_after_samplers
                && let Some(explicit_b) = info.explicit_binding.1
            {
                let set = info.explicit_binding.0.unwrap_or(env.images.dynamic_set);
                occupied.insert((set, explicit_b));
                Some((set, explicit_b))
            } else {
                let set = env.images.dynamic_set;
                while occupied.contains(&(set, next_dynamic_binding)) {
                    match next_dynamic_binding.checked_add(1) {
                        Some(next) => next_dynamic_binding = next,
                        None => break,
                    }
                }
                let b = next_dynamic_binding;
                occupied.insert((set, b));
                next_dynamic_binding = next_dynamic_binding.saturating_add(1);
                Some((set, b))
            }
        };

        let Some((set, binding)) = binding_pair else {
            continue;
        };

        for &(stage_kind, sym_id) in &info.stage_syms {
            if let Some(stage) = program.stages.get_mut(&stage_kind) {
                let new_ty = stage.types.intern(Type::Image {
                    dim: info.dim,
                    arrayed: info.arrayed,
                    multisampled: info.multisampled,
                    kind: info.kind,
                    format: bound_format,
                    access: final_access,
                });
                {
                    let sym = stage.symbols.symbols.get_mut(sym_id);
                    sym.ty = new_ty;
                    sym.binding.set = Some(set);
                    sym.binding.binding = Some(binding);
                }
                update_symbol_expr_types(stage, sym_id, new_ty);
            }
        }

        used.sets.insert(set);
        let stage_mask = used.bindings.entry((set, binding)).or_default();
        *stage_mask = stage_mask.union(info.stages);
        used.images.insert(name.clone());

        reflection.images.push(ImageReflection {
            name: name.clone(),
            dim: info.dim,
            arrayed: info.arrayed,
            multisampled: info.multisampled,
            kind: info.kind,
            declared_format: info.declared_format,
            bound_format,
            access: final_access,
            set,
            binding,
            snapshot_of: None,
            stages: info.stages,
        });
    }
}

fn program_has_storage_images_or_params(program: &TypedProgram) -> bool {
    for stage in program.stages.values() {
        for &sym_id in &stage.globals {
            if stage.symbols.symbols.get(sym_id).kind == SymbolKind::StorageImage {
                return true;
            }
        }
        for (_, func) in stage.functions.iter() {
            if func
                .params
                .iter()
                .any(|&p| image_type_info(stage, stage.symbols.symbols.get(p).ty).is_some())
            {
                return true;
            }
        }
    }
    false
}

fn image_type_info(stage: &TypedStage, ty_id: TypeId) -> Option<ImageTypeInfo> {
    match stage.types.get(ty_id) {
        &Type::Image {
            dim,
            arrayed,
            multisampled,
            kind,
            format,
            access,
        } => Some(ImageTypeInfo {
            dim,
            arrayed,
            multisampled,
            kind,
            format,
            access,
        }),
        _ => None,
    }
}

fn resolve_declared_format(name: &str, format: ImageFormat, env: &Environment) -> ImageFormat {
    if format != ImageFormat::Unspecified {
        format
    } else {
        env.images
            .default_formats
            .get(name)
            .copied()
            .unwrap_or(ImageFormat::Unspecified)
    }
}

fn compute_final_access(
    usage: ImageUsage,
    declared_memory: MemoryQual,
    declared_access: StorageAccess,
) -> StorageAccess {
    if usage.atomic {
        StorageAccess::ATOMIC
    } else if usage.load && usage.store {
        StorageAccess::READ_WRITE
    } else if usage.load {
        StorageAccess::READ_ONLY
    } else if usage.store {
        StorageAccess::WRITE_ONLY
    } else if declared_memory.readonly && !declared_memory.writeonly {
        StorageAccess::READ_ONLY
    } else if declared_memory.writeonly && !declared_memory.readonly {
        StorageAccess::WRITE_ONLY
    } else if declared_access.load || declared_access.store {
        StorageAccess {
            load: declared_access.load,
            store: declared_access.store,
            atomic: false,
        }
    } else {
        StorageAccess::READ_ONLY
    }
}

fn initial_dynamic_image_binding(reflection: &ProgramReflection, env: &Environment) -> u32 {
    if !env.images.dynamic_after_samplers {
        return 0;
    }
    let set = env.images.dynamic_set;
    let sampler_count = reflection.samplers.iter().filter(|s| s.set == set).count();
    let after_count = env.samplers.dynamic_first_binding.saturating_add(
        u32::try_from(sampler_count)
            .unwrap_or(u32::MAX)
            .saturating_mul(2),
    );
    let after_max = reflection
        .samplers
        .iter()
        .filter(|s| s.set == set)
        .map(|s| s.texture_binding.max(s.sampler_binding).saturating_add(1))
        .max()
        .unwrap_or(env.samplers.dynamic_first_binding);
    after_count.max(after_max)
}

fn update_symbol_expr_types(stage: &mut TypedStage, target_sym: SymbolId, new_ty: TypeId) {
    for (_, expr) in stage.exprs.iter_mut() {
        if matches!(expr.kind, HirExprKind::Symbol(sym_id) if sym_id == target_sym) {
            expr.ty = new_ty;
        }
    }
}

fn resolve_storage_image_tree(
    stage: &TypedStage,
    expr_id: HirExprId,
    storage_globals: &BTreeSet<SymbolId>,
    dispatch_limits: HandleDispatchLimits,
) -> Result<HandleTree<SymbolId>, HandleResolveError> {
    // WARN(spec-reading): lower ternary and comma-sequence storage-image handles via selector dispatch, GLSL 4.60 §4.1.7
    resolve_handle_tree(stage, expr_id, dispatch_limits, &mut |leaf| match leaf {
        HandleLeafRef::Symbol { sym, .. } => {
            if storage_globals.contains(&sym) {
                Ok(HandleLeafResolution::Leaf(sym))
            } else {
                Err(
                    "storage image expression must resolve to a bound storage image global"
                        .to_owned(),
                )
            }
        }
        HandleLeafRef::Indexed { .. } | HandleLeafRef::Field { .. } => Err(
            "storage image expression cannot be lowered to bound storage image globals".to_owned(),
        ),
    })
}

fn report_image_resolve_error(
    stage: &TypedStage,
    err: HandleResolveError,
    context: &str,
    diags: &mut DiagnosticBag,
) {
    err.report_for_stage(stage, "storage image", context, None, diags);
}

fn report_image_dispatch_error(
    stage: &TypedStage,
    err: HandleDispatchError,
    op_desc: &str,
    diags: &mut DiagnosticBag,
) {
    diags.stage_error(
        stage,
        err.diag_code(),
        Some(err.span()),
        err.default_message(op_desc),
    );
}

fn lower_stage_images(
    stage: &mut TypedStage,
    env: &Environment,
    limits: &Limits,
    total_clones: &mut usize,
    limit_reported: &mut bool,
    diags: &mut DiagnosticBag,
) -> BTreeMap<SymbolId, ImageUsage> {
    let storage_globals: BTreeSet<SymbolId> = stage
        .globals
        .iter()
        .copied()
        .filter(|&sym_id| {
            let sym = stage.symbols.symbols.get(sym_id);
            sym.kind == SymbolKind::StorageImage && image_type_info(stage, sym.ty).is_some()
        })
        .collect();

    let mut template_params: BTreeMap<HirFuncId, Vec<usize>> = BTreeMap::new();
    let mut used_names: BTreeSet<String> = BTreeSet::new();
    for (fid, func) in stage.functions.iter() {
        used_names.insert(func.name.clone());
        let img_positions: Vec<usize> = func
            .params
            .iter()
            .enumerate()
            .filter_map(|(idx, &p)| {
                image_type_info(stage, stage.symbols.symbols.get(p).ty).map(|_| idx)
            })
            .collect();
        if !img_positions.is_empty() {
            template_params.insert(fid, img_positions);
        }
    }

    let max_depth = limits.max_parse_depth.saturating_mul(4).max(512);
    let dispatch_limits = HandleDispatchLimits::from_limits(limits);
    let mut ctx = MonoCtx {
        env,
        limits,
        dispatch_limits,
        storage_globals,
        template_params,
        used_names,
        visited_funcs: BTreeSet::new(),
        worklist: VecDeque::new(),
        specializations: BTreeMap::new(),
        referenced_globals: BTreeSet::new(),
        total_clones,
        limit_reported,
        dispatch_counter: 0,
        max_depth,
    };

    let flagged_functions = |stage: &TypedStage, diags: &mut DiagnosticBag| {
        hir_walk::resolve_reachable_func_ids(stage, ReachableRoots::FlaggedOnly, false)
            .unwrap_or_else(|err| {
                err.report_for_stage(stage, Some("storage-image lowering"), None, diags);
                BTreeSet::new()
            })
    };
    if let Some(entry_id) = stage.entry {
        ctx.visited_funcs.insert(entry_id);
        ctx.worklist.push_back(entry_id);
    } else {
        for fid in flagged_functions(stage, diags) {
            if !ctx.template_params.contains_key(&fid) && ctx.visited_funcs.insert(fid) {
                ctx.worklist.push_back(fid);
            }
        }
    }

    let mut processed_inits: BTreeSet<usize> = BTreeSet::new();
    loop {
        while let Some(func_id) = ctx.worklist.pop_front() {
            let body = stage.functions.get(func_id).body.clone();
            rewrite_calls_in_body(stage, &body, &[], &mut ctx, diags);
        }

        let mut newly_processed = false;
        let init_count = stage.global_inits.len();
        for idx in 0..init_count {
            if processed_inits.contains(&idx) {
                continue;
            }
            let Some(&(g_sym, init_expr)) = stage.global_inits.get(idx) else {
                continue;
            };
            if ctx.referenced_globals.contains(&g_sym) {
                processed_inits.insert(idx);
                newly_processed = true;
                rewrite_calls_in_body(stage, &[], &[init_expr], &mut ctx, diags);
            }
        }
        if !newly_processed && ctx.worklist.is_empty() {
            break;
        }
    }

    let visited_funcs = ctx.visited_funcs;
    let template_funcs: BTreeSet<HirFuncId> = ctx.template_params.keys().copied().collect();
    let referenced_globals = ctx.referenced_globals;
    let storage_globals = ctx.storage_globals;
    let mut used_names = ctx.used_names;
    let mut dispatch_counter = ctx.dispatch_counter;

    if stage.entry.is_some() {
        for (fid, func) in stage.functions.iter_mut() {
            func.reachable = visited_funcs.contains(&fid) && !template_funcs.contains(&fid);
        }
    } else {
        for (fid, func) in stage.functions.iter_mut() {
            if template_funcs.contains(&fid) {
                func.reachable = false;
            } else if visited_funcs.contains(&fid) {
                func.reachable = true;
            }
        }
    }

    // Drop unreachable storage image globals so no unbound or formatless dead image reaches emit.
    stage.globals.retain(|&sym_id| {
        if stage.symbols.symbols.get(sym_id).kind == SymbolKind::StorageImage {
            referenced_globals.contains(&sym_id)
        } else {
            true
        }
    });

    let initial_reachable_funcs = flagged_functions(stage, diags);

    let mut bctx = BuiltinLowerCtx {
        storage_globals: &storage_globals,
        used_names: &mut used_names,
        dispatch_counter: &mut dispatch_counter,
        visited_exprs: BTreeSet::new(),
        dispatch_limits,
        max_depth,
    };

    for &fid in &initial_reachable_funcs {
        let body = stage.functions.get(fid).body.clone();
        for stmt_id in body {
            lower_image_builtins_stmt(stage, stmt_id, &mut bctx, diags, 0);
        }
    }
    for &idx in &processed_inits {
        if let Some(&(_, init_expr)) = stage.global_inits.get(idx) {
            lower_image_builtins_expr(stage, init_expr, &mut bctx, diags, 0, false);
        }
    }

    // Re-scan reachable functions so dispatch helpers synthesized during builtin lowering are included.
    let reachable_funcs = flagged_functions(stage, diags);

    let mut usage_map: BTreeMap<SymbolId, ImageUsage> = BTreeMap::new();
    let mut call_edges: BTreeMap<HirFuncId, BTreeSet<HirFuncId>> = BTreeMap::new();
    let visit_opts = VisitOpts {
        dedup: true,
        visit_exprs: true,
        max_depth: Some(max_depth),
    };

    for &fid in &reachable_funcs {
        let body = stage.functions.get(fid).body.clone();
        let mut writes = false;
        let mut callees = BTreeSet::new();
        let walk_res = {
            let mut visitor = UsageVisitor {
                usage: &mut usage_map,
                writes: &mut writes,
                callees: &mut callees,
                diags,
            };
            hir_walk::visit_stmts_with_opts(stage, &body, visit_opts, &mut visitor)
        };
        if let Err(err) = walk_res {
            err.report_for_stage(stage, Some("storage-image lowering"), None, diags);
        }
        if writes {
            stage.functions.get_mut(fid).writes_storage = true;
        }
        if !callees.is_empty() {
            call_edges.insert(fid, callees);
        }
    }

    for &idx in &processed_inits {
        if let Some(&(_, init_expr)) = stage.global_inits.get(idx) {
            let mut writes = false;
            let mut callees = BTreeSet::new();
            let walk_res = {
                let mut visitor = UsageVisitor {
                    usage: &mut usage_map,
                    writes: &mut writes,
                    callees: &mut callees,
                    diags,
                };
                hir_walk::visit_expr_with_opts(stage, init_expr, visit_opts, &mut visitor)
            };
            if let Err(err) = walk_res {
                err.report_for_stage(stage, Some("storage-image lowering"), None, diags);
            }
            if writes && let Some(entry_id) = stage.entry {
                stage.functions.get_mut(entry_id).writes_storage = true;
            }
        }
    }

    loop {
        let mut changed = false;
        for (&caller, callees) in &call_edges {
            if stage.functions.get(caller).writes_storage {
                continue;
            }
            if callees
                .iter()
                .any(|&callee| stage.functions.get(callee).writes_storage)
            {
                stage.functions.get_mut(caller).writes_storage = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    usage_map
}

fn rewrite_calls_in_body(
    stage: &mut TypedStage,
    stmts: &[HirStmtId],
    exprs: &[HirExprId],
    ctx: &mut MonoCtx<'_>,
    diags: &mut DiagnosticBag,
) {
    let max_depth = ctx.max_depth;
    if let Err(err) = hir_walk::walk_exprs_postorder_mut_with_depth(
        stage,
        stmts,
        exprs,
        true,
        Some(max_depth),
        &mut |stage, expr_id| {
            rewrite_expr_call_node(stage, expr_id, ctx, diags);
            Ok(())
        },
    ) {
        err.report_for_stage(stage, Some("storage-image lowering"), None, diags);
    }
}

fn rewrite_expr_call_node(
    stage: &mut TypedStage,
    expr_id: HirExprId,
    ctx: &mut MonoCtx<'_>,
    diags: &mut DiagnosticBag,
) {
    let expr = stage.exprs.get(expr_id);
    let span = expr.span;
    match &expr.kind {
        HirExprKind::Symbol(sym_id) => {
            ctx.referenced_globals.insert(*sym_id);
        }
        HirExprKind::Call {
            target: CallTarget::User(callee_id),
            args,
        } => {
            let callee_id = *callee_id;
            let args = args.clone();
            let Some(img_positions) = ctx.template_params.get(&callee_id).cloned() else {
                if ctx.visited_funcs.insert(callee_id) {
                    ctx.worklist.push_back(callee_id);
                }
                return;
            };

            let Some(resolved_trees) = resolve_call_image_arg_trees(
                stage,
                callee_id,
                &img_positions,
                &args,
                span,
                ctx,
                diags,
            ) else {
                return;
            };

            if resolved_trees.iter().all(|t| t.as_single_leaf().is_some()) {
                let bound_globals: Vec<SymbolId> = resolved_trees
                    .iter()
                    .filter_map(|t| t.as_single_leaf().copied())
                    .collect();
                let Some(spec_id) = get_or_specialize_function(
                    stage,
                    callee_id,
                    &img_positions,
                    &bound_globals,
                    span,
                    ctx,
                    diags,
                ) else {
                    return;
                };
                let kept_args: Vec<HirExprId> = args
                    .iter()
                    .enumerate()
                    .filter(|(idx, _)| !img_positions.contains(idx))
                    .map(|(_, &arg)| arg)
                    .collect();
                stage.exprs.get_mut(expr_id).kind = HirExprKind::Call {
                    target: CallTarget::User(spec_id),
                    args: kept_args,
                };
            } else {
                lower_user_call_image_dispatch(
                    stage,
                    expr_id,
                    callee_id,
                    &img_positions,
                    &args,
                    &resolved_trees,
                    span,
                    ctx,
                    diags,
                );
            }
        }
        HirExprKind::Call {
            target: CallTarget::Builtin(_) | CallTarget::TypeCtor(_),
            ..
        }
        | HirExprKind::Const(_)
        | HirExprKind::ZeroValue
        | HirExprKind::Coerce { .. }
        | HirExprKind::Unary { .. }
        | HirExprKind::Binary { .. }
        | HirExprKind::Assign { .. }
        | HirExprKind::Ternary { .. }
        | HirExprKind::Index { .. }
        | HirExprKind::Field { .. }
        | HirExprKind::Swizzle { .. }
        | HirExprKind::RuntimeArrayLength { .. }
        | HirExprKind::Compose { .. }
        | HirExprKind::Sequence(_)
        | HirExprKind::SampleImage { .. }
        | HirExprKind::ImageAtomic { .. }
        | HirExprKind::LoadImage { .. }
        | HirExprKind::ImageQuery { .. } => {}
    }
}

fn resolve_call_image_arg_trees(
    stage: &TypedStage,
    callee_id: HirFuncId,
    img_positions: &[usize],
    args: &[HirExprId],
    call_span: Span,
    ctx: &mut MonoCtx<'_>,
    diags: &mut DiagnosticBag,
) -> Option<Vec<HandleTree<SymbolId>>> {
    let callee = stage.functions.get(callee_id);
    let mut trees = Vec::with_capacity(img_positions.len());

    for &pos in img_positions {
        let Some(&arg_expr_id) = args.get(pos) else {
            diags.stage_error(
                stage,
                DiagCode::UnsupportedFeature,
                Some(call_span),
                format!("missing image argument {pos} in call to `{}`", callee.name),
            );
            return None;
        };

        let arg_span = stage.exprs.get(arg_expr_id).span;
        let tree = match resolve_storage_image_tree(
            stage,
            arg_expr_id,
            &ctx.storage_globals,
            ctx.dispatch_limits,
        ) {
            Ok(t) => t,
            Err(err) => {
                let context = format!("in call to `{}`", callee.name);
                report_image_resolve_error(stage, err, &context, diags);
                return None;
            }
        };

        let mut leaves = Vec::new();
        tree.collect_leaves(&mut leaves);
        for &global_sym in leaves {
            ctx.referenced_globals.insert(global_sym);
            if let Some(&param_sym_id) = callee.params.get(pos) {
                let param_sym = stage.symbols.symbols.get(param_sym_id);
                let global = stage.symbols.symbols.get(global_sym);
                if let (Some(p_info), Some(g_info)) = (
                    image_type_info(stage, param_sym.ty),
                    image_type_info(stage, global.ty),
                ) {
                    if p_info.dim != g_info.dim
                        || p_info.arrayed != g_info.arrayed
                        || p_info.multisampled != g_info.multisampled
                        || p_info.kind != g_info.kind
                    {
                        diags.stage_error(
                            stage,
                            DiagCode::TypeMismatch,
                            Some(arg_span),
                            format!(
                                "incompatible storage image type passed to `{}`",
                                callee.name
                            ),
                        );
                        return None;
                    }
                    let g_decl = resolve_declared_format(&global.name, g_info.format, ctx.env);
                    let g_bound = ctx
                        .env
                        .images
                        .rebind_formats
                        .get(&g_decl)
                        .copied()
                        .unwrap_or(g_decl);
                    if p_info.format != ImageFormat::Unspecified
                        && g_decl != ImageFormat::Unspecified
                        && p_info.format != g_decl
                        && p_info.format != g_bound
                    {
                        diags.stage_error(
                            stage,
                            DiagCode::ImageFormatMismatch,
                            Some(arg_span),
                            format!(
                                "storage image `{}` format `{}` does not match parameter format `{}` of `{}`",
                                global.name,
                                g_decl.glsl_name(),
                                p_info.format.glsl_name(),
                                callee.name
                            ),
                        );
                    }
                }
            }
        }

        trees.push(tree);
    }

    Some(trees)
}

fn get_or_specialize_function(
    stage: &mut TypedStage,
    callee_id: HirFuncId,
    img_positions: &[usize],
    bound_globals: &[SymbolId],
    call_span: Span,
    ctx: &mut MonoCtx<'_>,
    diags: &mut DiagnosticBag,
) -> Option<HirFuncId> {
    let key = (callee_id, bound_globals.to_vec());
    if let Some(&existing) = ctx.specializations.get(&key) {
        return Some(existing);
    }
    // WARN(spec-reading): cap total image-parameter specializations across a program at limits.max_monomorphizations, GLSL 4.60 no rule found
    if *ctx.total_clones >= ctx.limits.max_monomorphizations {
        if !*ctx.limit_reported {
            *ctx.limit_reported = true;
            diags.stage_error(
                stage,
                DiagCode::MonomorphizationLimitExceeded,
                Some(call_span),
                format!(
                    "image parameter specialization limit ({}) exceeded",
                    ctx.limits.max_monomorphizations
                ),
            );
        }
        return None;
    }
    *ctx.total_clones += 1;
    let bindings: Vec<(usize, SymbolId)> = img_positions
        .iter()
        .copied()
        .zip(bound_globals.iter().copied())
        .collect();
    let new_id = specialize_function(stage, callee_id, &bindings, ctx, diags);
    ctx.specializations.insert(key, new_id);
    if ctx.visited_funcs.insert(new_id) {
        ctx.worklist.push_back(new_id);
    }
    Some(new_id)
}

enum UserImgArgPlan {
    Fixed(SymbolId),
    CondAxis(usize),
}

fn lower_user_call_image_dispatch(
    stage: &mut TypedStage,
    expr_id: HirExprId,
    callee_id: HirFuncId,
    img_positions: &[usize],
    args: &[HirExprId],
    resolved_trees: &[HandleTree<SymbolId>],
    call_span: Span,
    ctx: &mut MonoCtx<'_>,
    diags: &mut DiagnosticBag,
) {
    let i32_ty = stage.types.scalar(ScalarTy::I32);
    let callee_ret_ty = stage.functions.get(callee_id).ret_ty;
    let callee_params = stage.functions.get(callee_id).params.clone();
    let callee_name = stage.functions.get(callee_id).name.clone();
    let is_void = matches!(stage.types.get(callee_ret_ty), Type::Void);
    let op_desc = format!("storage image call to `{callee_name}`");

    let img_pos_to_tree: BTreeMap<usize, &HandleTree<SymbolId>> = img_positions
        .iter()
        .copied()
        .zip(resolved_trees.iter())
        .collect();

    let mut helper_params: Vec<(SymbolId, ParamDir)> = Vec::new();
    let mut call_args: Vec<HirExprId> = Vec::new();
    let mut forwarded_non_img: Vec<SymbolId> = Vec::new();
    let mut img_plans: Vec<UserImgArgPlan> = Vec::with_capacity(img_positions.len());
    let mut axis_storage: Vec<(SymbolId, Vec<SymbolId>, Span)> = Vec::new();

    for (idx, &arg_expr) in args.iter().enumerate() {
        if let Some(tree) = img_pos_to_tree.get(&idx) {
            if let Some(&leaf) = tree.as_single_leaf() {
                img_plans.push(UserImgArgPlan::Fixed(leaf));
            } else {
                let flat =
                    match flatten_handle_tree_dedup(stage, tree, ctx.dispatch_limits, call_span) {
                        Ok(flat) => flat,
                        Err(err) => {
                            report_image_dispatch_error(stage, err, &op_desc, diags);
                            return;
                        }
                    };
                let sel_param = HirBuilder::new(stage).param_with_dir(
                    format!("__sel_{idx}"),
                    i32_ty,
                    ParamDir::In,
                    call_span,
                );
                helper_params.push((sel_param, ParamDir::In));
                call_args.push(flat.selector);
                let axis_idx = axis_storage.len();
                axis_storage.push((sel_param, flat.leaves, stage.exprs.get(arg_expr).span));
                img_plans.push(UserImgArgPlan::CondAxis(axis_idx));
            }
        } else {
            let (ty, dir) = match callee_params.get(idx) {
                Some(&psym) => {
                    let sym = stage.symbols.symbols.get(psym);
                    let dir = match sym.kind {
                        SymbolKind::Param { dir } => dir,
                        _ => ParamDir::In,
                    };
                    (sym.ty, dir)
                }
                None => (stage.exprs.get(arg_expr).ty, ParamDir::In),
            };
            let psym =
                HirBuilder::new(stage).param_with_dir(format!("__arg_{idx}"), ty, dir, call_span);
            helper_params.push((psym, dir));
            call_args.push(arg_expr);
            forwarded_non_img.push(psym);
        }
    }

    let axes: Vec<SelectorAxis<'_, SymbolId>> = axis_storage
        .iter()
        .map(|(sel_param, leaves, _)| SelectorAxis {
            sel_param: *sel_param,
            leaves,
        })
        .collect();

    let body = match build_multi_selector_dispatch_body(
        stage,
        &axes,
        ctx.dispatch_limits.max_branches,
        call_span,
        &mut |stage, chosen_axes| {
            let bound_globals: Vec<SymbolId> = img_plans
                .iter()
                .map(|plan| match *plan {
                    UserImgArgPlan::Fixed(sym) => sym,
                    UserImgArgPlan::CondAxis(axis_idx) => {
                        axis_storage[axis_idx].1[chosen_axes[axis_idx]]
                    }
                })
                .collect();
            let Some(spec_id) = get_or_specialize_function(
                stage,
                callee_id,
                img_positions,
                &bound_globals,
                call_span,
                ctx,
                diags,
            ) else {
                return Err(());
            };
            let mut b = HirBuilder::new(stage);
            let inner_args: Vec<HirExprId> = forwarded_non_img
                .iter()
                .map(|&psym| b.sym(psym, call_span))
                .collect();
            let call_expr = b.call(
                CallTarget::User(spec_id),
                inner_args,
                callee_ret_ty,
                call_span,
            );
            let stmt = if is_void {
                b.stmt(HirStmtKind::Expr(call_expr), call_span)
            } else {
                b.return_stmt(Some(call_expr), call_span)
            };
            Ok(vec![stmt])
        },
    ) {
        Ok(body) => body,
        Err(DispatchBuildError::Dispatch(mut err)) => {
            if let HandleDispatchError::SelectorProductLimitExceeded {
                span, axis_index, ..
            } = &mut err
            {
                *span = axis_storage[*axis_index].2;
            }
            report_image_dispatch_error(stage, err, &op_desc, diags);
            return;
        }
        Err(DispatchBuildError::Leaf(())) => return,
    };

    let helper_id = match register_dispatch_helper(
        stage,
        "__img_call_dispatch",
        &mut ctx.dispatch_counter,
        DispatchNamePolicy::SkipCollisions {
            reserved_names: Some(&mut ctx.used_names),
        },
        helper_params,
        callee_ret_ty,
        body,
        false,
        call_span,
    ) {
        Ok(id) => id,
        Err(diag) => {
            diags.push(diag);
            return;
        }
    };
    ctx.visited_funcs.insert(helper_id);

    let slot = stage.exprs.get_mut(expr_id);
    slot.kind = HirExprKind::Call {
        target: CallTarget::User(helper_id),
        args: call_args,
    };
    slot.ty = callee_ret_ty;
}

fn specialize_function(
    stage: &mut TypedStage,
    orig_func_id: HirFuncId,
    bindings: &[(usize, SymbolId)],
    ctx: &mut MonoCtx<'_>,
    diags: &mut DiagnosticBag,
) -> HirFuncId {
    let orig_func = stage.functions.get(orig_func_id).clone();
    let orig_sig = stage.symbols.func_sigs.get(orig_func.sig).clone();
    let spec_name = make_specialized_name(&orig_func.name, bindings, stage, &mut ctx.used_names);

    let binding_map: BTreeMap<usize, SymbolId> = bindings.iter().copied().collect();
    let mut sym_map: BTreeMap<SymbolId, SymbolId> = BTreeMap::new();
    let mut new_params: Vec<SymbolId> = Vec::new();
    let mut new_sig_params: Vec<ParamSig> = Vec::new();

    for (idx, &param_sym_id) in orig_func.params.iter().enumerate() {
        if let Some(&global_sym) = binding_map.get(&idx) {
            // WARN(spec-reading): formatless image parameter inherits concrete global format via monomorphization, GLSL 4.60 §4.4.6.2
            sym_map.insert(param_sym_id, global_sym);
            ctx.referenced_globals.insert(global_sym);
        } else {
            let param_sym = stage.symbols.symbols.get(param_sym_id).clone();
            let dir = match param_sym.kind {
                SymbolKind::Param { dir } => dir,
                _ => ParamDir::In,
            };
            let new_param_sym = stage.symbols.symbols.alloc(param_sym.clone());
            sym_map.insert(param_sym_id, new_param_sym);
            new_params.push(new_param_sym);

            let sig_param = match orig_sig.params.get(idx) {
                Some(p) => ParamSig {
                    name: p.name.clone(),
                    ty: p.ty,
                    dir: p.dir,
                    memory: p.memory,
                    symbol: Some(new_param_sym),
                },
                None => ParamSig {
                    name: Some(param_sym.name),
                    ty: param_sym.ty,
                    dir,
                    memory: param_sym.memory,
                    symbol: Some(new_param_sym),
                },
            };
            new_sig_params.push(sig_param);
        }
    }

    let new_sig_id = stage.symbols.func_sigs.alloc(FunctionSig {
        name: spec_name.clone(),
        ret_ty: orig_func.ret_ty,
        params: new_sig_params,
        has_body: orig_sig.has_body,
        span: orig_func.span,
    });

    let new_body =
        match hir_walk::clone_stmts_in_stage(stage, &orig_func.body, &mut sym_map, ctx.max_depth) {
            Ok(stmts) => stmts,
            Err(err) => {
                err.report_for_stage(stage, Some("storage-image lowering"), None, diags);
                Vec::new()
            }
        };

    stage.functions.alloc(HirFunction {
        name: spec_name,
        sig: new_sig_id,
        params: new_params,
        ret_ty: orig_func.ret_ty,
        body: new_body,
        span: orig_func.span,
        reachable: true,
        writes_storage: orig_func.writes_storage,
    })
}

fn make_specialized_name(
    base_name: &str,
    bindings: &[(usize, SymbolId)],
    stage: &TypedStage,
    used_names: &mut BTreeSet<String>,
) -> String {
    let mut candidate = String::from(base_name);
    for &(param_idx, global_sym) in bindings {
        let g_name = &stage.symbols.symbols.get(global_sym).name;
        let _ = write!(candidate, "__img{param_idx}_{g_name}");
    }
    if used_names.insert(candidate.clone()) {
        return candidate;
    }
    let mut suffix = 1u32;
    loop {
        let disambiguated = format!("{candidate}__{suffix}");
        if used_names.insert(disambiguated.clone()) {
            return disambiguated;
        }
        suffix = suffix.saturating_add(1);
    }
}

fn check_leaves_not_multisampled(
    stage: &TypedStage,
    leaves: &[SymbolId],
    span: Span,
    op_name: &str,
    diags: &mut DiagnosticBag,
) -> bool {
    for &sym in leaves {
        let ty = stage.symbols.symbols.get(sym).ty;
        if image_type_info(stage, ty).is_some_and(|info| info.multisampled) {
            diags.stage_error(
                stage,
                DiagCode::UnsupportedFeature,
                Some(span),
                format!("multisampled storage image `{op_name}` is not supported"),
            );
            return false;
        }
    }
    true
}

fn prepare_dispatch_leaves(
    stage: &mut TypedStage,
    tree: &HandleTree<SymbolId>,
    dispatch_limits: HandleDispatchLimits,
    span: Span,
    op_desc: &str,
    op_name: &str,
    diags: &mut DiagnosticBag,
) -> Option<(HirExprId, Vec<SymbolId>)> {
    let flat = match flatten_handle_tree_dedup(stage, tree, dispatch_limits, span) {
        Ok(flat) => flat,
        Err(err) => {
            report_image_dispatch_error(stage, err, op_desc, diags);
            return None;
        }
    };
    if !check_leaves_not_multisampled(stage, &flat.leaves, span, op_name, diags) {
        return None;
    }
    Some((flat.selector, flat.leaves))
}

struct ImageDispatchArgs {
    selector: SymbolId,
    params: Vec<(SymbolId, ParamDir)>,
    args: Vec<HirExprId>,
    span: Span,
}

impl ImageDispatchArgs {
    fn new(stage: &mut TypedStage, selector: HirExprId, span: Span) -> Self {
        let i32_ty = stage.types.scalar(ScalarTy::I32);
        let selector_param = HirBuilder::new(stage).param("__sel", i32_ty, span);
        Self {
            selector: selector_param,
            params: vec![(selector_param, ParamDir::In)],
            args: vec![selector],
            span,
        }
    }

    fn forward(&mut self, stage: &mut TypedStage, name: &str, arg: HirExprId) -> HirExprId {
        let ty = stage.exprs.get(arg).ty;
        let mut b = HirBuilder::new(stage);
        let param = b.param(name, ty, self.span);
        self.params.push((param, ParamDir::In));
        self.args.push(arg);
        b.sym(param, self.span)
    }

    fn forward_address(
        &mut self,
        stage: &mut TypedStage,
        position: HirExprId,
        array_index: Option<HirExprId>,
        coord_capture: Option<ImageCoordCapture>,
    ) -> (HirExprId, Option<HirExprId>, Option<ImageCoordCapture>) {
        if let Some(capture) = coord_capture {
            let value = self.forward(stage, "__coord", capture.value);
            (
                position,
                array_index,
                Some(ImageCoordCapture { value, ..capture }),
            )
        } else {
            let position = self.forward(stage, "__coord", position);
            let array_index = array_index.map(|index| self.forward(stage, "__arr", index));
            (position, array_index, None)
        }
    }
}

fn build_image_store_dispatch_call(
    stage: &mut TypedStage,
    tree: &HandleTree<SymbolId>,
    coord: HirExprId,
    array_index: Option<HirExprId>,
    value: HirExprId,
    span: Span,
    bctx: &mut BuiltinLowerCtx<'_>,
    diags: &mut DiagnosticBag,
) -> Option<HirExprId> {
    let (sel_expr, leaves) = prepare_dispatch_leaves(
        stage,
        tree,
        bctx.dispatch_limits,
        span,
        "`imageStore`",
        "imageStore",
        diags,
    )?;

    let void_ty = stage.types.intern(Type::Void);
    let mut dispatch = ImageDispatchArgs::new(stage, sel_expr, span);
    // WARN(spec-reading): preserve pre-split array/cube-face index (including non-arrayed imageCube ivec3 -> ivec2 + face), GLSL 4.60 §8.12
    let (coord, array_index, _) = dispatch.forward_address(stage, coord, array_index, None);
    let value = dispatch.forward(stage, "__val", value);

    let body = match build_stmt_dispatch_body(
        stage,
        dispatch.selector,
        &leaves,
        span,
        &mut |stage, _, &leaf| {
            let mut b = HirBuilder::new(stage);
            let leaf_expr = b.sym(leaf, span);
            let store_stmt = b.stmt(
                HirStmtKind::ImageStore {
                    image: leaf_expr,
                    coord,
                    array_index,
                    value,
                },
                span,
            );
            Ok::<_, ()>(vec![store_stmt])
        },
    ) {
        Ok(body) => body,
        Err(DispatchBuildError::Dispatch(err)) => {
            report_image_dispatch_error(stage, err, "`imageStore`", diags);
            return None;
        }
        Err(DispatchBuildError::Leaf(())) => return None,
    };

    let helper_id = match register_dispatch_helper(
        stage,
        "__img_store_dispatch",
        bctx.dispatch_counter,
        DispatchNamePolicy::SkipCollisions {
            reserved_names: Some(bctx.used_names),
        },
        dispatch.params,
        void_ty,
        body,
        true,
        span,
    ) {
        Ok(id) => id,
        Err(diag) => {
            diags.push(diag);
            return None;
        }
    };
    Some(HirBuilder::new(stage).call(CallTarget::User(helper_id), dispatch.args, void_ty, span))
}

fn build_image_load_dispatch_kind(
    stage: &mut TypedStage,
    tree: &HandleTree<SymbolId>,
    coord: HirExprId,
    array_index: Option<HirExprId>,
    coord_capture: Option<ImageCoordCapture>,
    level: Option<HirExprId>,
    ret_ty: TypeId,
    span: Span,
    bctx: &mut BuiltinLowerCtx<'_>,
    diags: &mut DiagnosticBag,
) -> Option<HirExprKind> {
    let (sel_expr, leaves) = prepare_dispatch_leaves(
        stage,
        tree,
        bctx.dispatch_limits,
        span,
        "`imageLoad`",
        "imageLoad",
        diags,
    )?;

    let mut dispatch = ImageDispatchArgs::new(stage, sel_expr, span);
    let (coord, array_index, coord_capture) =
        dispatch.forward_address(stage, coord, array_index, coord_capture);
    let level = level.map(|arg| dispatch.forward(stage, "__lvl", arg));

    let body = match build_value_dispatch_body(
        stage,
        dispatch.selector,
        &leaves,
        span,
        &mut |stage, _, &leaf| {
            let mut b = HirBuilder::new(stage);
            let leaf_expr = b.sym(leaf, span);
            Ok::<_, ()>(b.expr(
                HirExprKind::LoadImage {
                    image: leaf_expr,
                    coord,
                    array_index,
                    sample: None,
                    level,
                    coord_capture,
                },
                ret_ty,
                span,
            ))
        },
    ) {
        Ok(body) => body,
        Err(DispatchBuildError::Dispatch(err)) => {
            report_image_dispatch_error(stage, err, "`imageLoad`", diags);
            return None;
        }
        Err(DispatchBuildError::Leaf(())) => return None,
    };

    let helper_id = match register_dispatch_helper(
        stage,
        "__img_load_dispatch",
        bctx.dispatch_counter,
        DispatchNamePolicy::SkipCollisions {
            reserved_names: Some(bctx.used_names),
        },
        dispatch.params,
        ret_ty,
        body,
        false,
        span,
    ) {
        Ok(id) => id,
        Err(diag) => {
            diags.push(diag);
            return None;
        }
    };
    Some(HirExprKind::Call {
        target: CallTarget::User(helper_id),
        args: dispatch.args,
    })
}

fn build_image_query_dispatch_kind(
    stage: &mut TypedStage,
    tree: &HandleTree<SymbolId>,
    query: ImageQueryKind,
    ret_ty: TypeId,
    span: Span,
    bctx: &mut BuiltinLowerCtx<'_>,
    diags: &mut DiagnosticBag,
) -> Option<HirExprKind> {
    let (sel_expr, leaves) = prepare_dispatch_leaves(
        stage,
        tree,
        bctx.dispatch_limits,
        span,
        "storage image query",
        "image query",
        diags,
    )?;

    let mut dispatch = ImageDispatchArgs::new(stage, sel_expr, span);
    let query = match query {
        ImageQueryKind::Size { level: Some(level) } => ImageQueryKind::Size {
            level: Some(dispatch.forward(stage, "__lvl", level)),
        },
        other => other,
    };

    let body = match build_value_dispatch_body(
        stage,
        dispatch.selector,
        &leaves,
        span,
        &mut |stage, _, &leaf| {
            let mut b = HirBuilder::new(stage);
            let leaf_expr = b.sym(leaf, span);
            Ok::<_, ()>(b.expr(
                HirExprKind::ImageQuery {
                    image: leaf_expr,
                    query,
                },
                ret_ty,
                span,
            ))
        },
    ) {
        Ok(body) => body,
        Err(DispatchBuildError::Dispatch(err)) => {
            report_image_dispatch_error(stage, err, "storage image query", diags);
            return None;
        }
        Err(DispatchBuildError::Leaf(())) => return None,
    };

    let helper_id = match register_dispatch_helper(
        stage,
        "__img_query_dispatch",
        bctx.dispatch_counter,
        DispatchNamePolicy::SkipCollisions {
            reserved_names: Some(bctx.used_names),
        },
        dispatch.params,
        ret_ty,
        body,
        false,
        span,
    ) {
        Ok(id) => id,
        Err(diag) => {
            diags.push(diag);
            return None;
        }
    };
    Some(HirExprKind::Call {
        target: CallTarget::User(helper_id),
        args: dispatch.args,
    })
}

fn lower_image_atomic_call(
    stage: &mut TypedStage,
    expr_id: HirExprId,
    op: ImageAtomicOp,
    operands: ImageAtomicOperands,
    value: HirExprId,
    ret_ty: TypeId,
    span: Span,
    discard_result: bool,
    bctx: &mut BuiltinLowerCtx<'_>,
    diags: &mut DiagnosticBag,
) {
    if operands.sample.is_some() {
        diags.stage_error(
            stage,
            DiagCode::UnsupportedFeature,
            Some(span),
            "multisampled storage image `imageAtomic` is not supported",
        );
        return;
    }

    let tree = match resolve_storage_image_tree(
        stage,
        operands.image,
        bctx.storage_globals,
        bctx.dispatch_limits,
    ) {
        Ok(t) => t,
        Err(err) => {
            report_image_resolve_error(stage, err, "in `imageAtomic`", diags);
            return;
        }
    };

    if let Some(&leaf) = tree.as_single_leaf() {
        if !check_leaves_not_multisampled(stage, &[leaf], span, "imageAtomic", diags) {
            return;
        }
        let img_span = stage.exprs.get(operands.image).span;
        let image = HirBuilder::new(stage).sym(leaf, img_span);
        stage.exprs.get_mut(expr_id).kind = HirExprKind::ImageAtomic {
            op,
            operands: ImageAtomicOperands { image, ..operands },
            value,
        };
        return;
    }

    let op_desc = "`imageAtomic`";
    let Some((sel_expr, leaves)) = prepare_dispatch_leaves(
        stage,
        &tree,
        bctx.dispatch_limits,
        span,
        op_desc,
        "imageAtomic",
        diags,
    ) else {
        return;
    };

    let helper_ret_ty = if discard_result {
        stage.types.intern(Type::Void)
    } else {
        ret_ty
    };

    let mut dispatch = ImageDispatchArgs::new(stage, sel_expr, span);
    let (position, array_index, coord_capture) = dispatch.forward_address(
        stage,
        operands.position,
        operands.array_index,
        operands.coord_capture,
    );
    let sample = operands
        .sample
        .map(|arg| dispatch.forward(stage, "__sample", arg));
    let op = match op {
        ImageAtomicOp::CompSwap { compare } => ImageAtomicOp::CompSwap {
            compare: dispatch.forward(stage, "__compare", compare),
        },
        ImageAtomicOp::Add
        | ImageAtomicOp::Min
        | ImageAtomicOp::Max
        | ImageAtomicOp::And
        | ImageAtomicOp::Or
        | ImageAtomicOp::Xor
        | ImageAtomicOp::Exchange => op,
    };
    let value = dispatch.forward(stage, "__val", value);

    let body = match build_stmt_dispatch_body(
        stage,
        dispatch.selector,
        &leaves,
        span,
        &mut |stage, _, &leaf| {
            let mut b = HirBuilder::new(stage);
            let image = b.sym(leaf, span);
            let atomic_expr = b.expr(
                HirExprKind::ImageAtomic {
                    op,
                    operands: ImageAtomicOperands {
                        image,
                        position,
                        array_index,
                        sample,
                        coord_capture,
                    },
                    value,
                },
                ret_ty,
                span,
            );
            let stmt = if discard_result {
                b.stmt(HirStmtKind::Expr(atomic_expr), span)
            } else {
                b.return_stmt(Some(atomic_expr), span)
            };
            Ok::<_, ()>(vec![stmt])
        },
    ) {
        Ok(body) => body,
        Err(DispatchBuildError::Dispatch(err)) => {
            report_image_dispatch_error(stage, err, op_desc, diags);
            return;
        }
        Err(DispatchBuildError::Leaf(())) => return,
    };

    let helper_id = match register_dispatch_helper(
        stage,
        "__img_atomic_dispatch",
        bctx.dispatch_counter,
        DispatchNamePolicy::SkipCollisions {
            reserved_names: Some(bctx.used_names),
        },
        dispatch.params,
        helper_ret_ty,
        body,
        true,
        span,
    ) {
        Ok(id) => id,
        Err(diag) => {
            diags.push(diag);
            return;
        }
    };
    let slot = stage.exprs.get_mut(expr_id);
    slot.kind = HirExprKind::Call {
        target: CallTarget::User(helper_id),
        args: dispatch.args,
    };
    slot.ty = helper_ret_ty;
}

fn lower_image_builtins_stmt(
    stage: &mut TypedStage,
    stmt_id: HirStmtId,
    bctx: &mut BuiltinLowerCtx<'_>,
    diags: &mut DiagnosticBag,
    depth: usize,
) {
    let stmt = stage.stmts.get(stmt_id).clone();
    if depth > bctx.max_depth {
        HirWalkError::DepthExceeded { span: stmt.span }.report_for_stage(
            stage,
            Some("storage-image lowering"),
            None,
            diags,
        );
        return;
    }
    match stmt.kind {
        HirStmtKind::Expr(expr_id) => {
            lower_image_builtins_expr(stage, expr_id, bctx, diags, depth + 1, true);
        }
        HirStmtKind::ImageStore {
            image,
            coord,
            array_index,
            value,
        } => {
            lower_image_builtins_expr(stage, image, bctx, diags, depth + 1, false);
            lower_image_builtins_expr(stage, coord, bctx, diags, depth + 1, false);
            if let Some(ai) = array_index {
                lower_image_builtins_expr(stage, ai, bctx, diags, depth + 1, false);
            }
            lower_image_builtins_expr(stage, value, bctx, diags, depth + 1, false);

            let tree = match resolve_storage_image_tree(
                stage,
                image,
                bctx.storage_globals,
                bctx.dispatch_limits,
            ) {
                Ok(t) => t,
                Err(err) => {
                    report_image_resolve_error(stage, err, "in `imageStore`", diags);
                    return;
                }
            };
            if let Some(&leaf) = tree.as_single_leaf() {
                if !check_leaves_not_multisampled(stage, &[leaf], stmt.span, "imageStore", diags) {
                    return;
                }
                let img_span = stage.exprs.get(image).span;
                let leaf_expr = HirBuilder::new(stage).sym(leaf, img_span);
                stage.stmts.get_mut(stmt_id).kind = HirStmtKind::ImageStore {
                    image: leaf_expr,
                    coord,
                    array_index,
                    value,
                };
            } else if let Some(call_expr) = build_image_store_dispatch_call(
                stage,
                &tree,
                coord,
                array_index,
                value,
                stmt.span,
                bctx,
                diags,
            ) {
                stage.stmts.get_mut(stmt_id).kind = HirStmtKind::Expr(call_expr);
            }
        }
        ref kind @ (HirStmtKind::Empty
        | HirStmtKind::LocalDecl { .. }
        | HirStmtKind::Block(_)
        | HirStmtKind::If { .. }
        | HirStmtKind::Switch { .. }
        | HirStmtKind::Loop { .. }
        | HirStmtKind::Break
        | HirStmtKind::Continue
        | HirStmtKind::Return(_)
        | HirStmtKind::Discard
        | HirStmtKind::Barrier(_)
        | HirStmtKind::EmitVertex { .. }
        | HirStmtKind::EndPrimitive { .. }) => {
            let mut children = Vec::new();
            hir_walk::for_each_stmt_child_item(kind, &mut |child| children.push(child));
            for child in children {
                match child {
                    HirStmtChild::Expr(e) => {
                        lower_image_builtins_expr(stage, e, bctx, diags, depth + 1, false);
                    }
                    HirStmtChild::Stmt(s) => {
                        lower_image_builtins_stmt(stage, s, bctx, diags, depth + 1);
                    }
                }
            }
        }
    }
}

fn lower_image_builtins_expr(
    stage: &mut TypedStage,
    expr_id: HirExprId,
    bctx: &mut BuiltinLowerCtx<'_>,
    diags: &mut DiagnosticBag,
    depth: usize,
    discard_result: bool,
) {
    let expr = stage.exprs.get(expr_id).clone();
    if depth > bctx.max_depth {
        HirWalkError::DepthExceeded { span: expr.span }.report_for_stage(
            stage,
            Some("storage-image lowering"),
            None,
            diags,
        );
        return;
    }
    if !bctx.visited_exprs.insert(expr_id) {
        return;
    }
    let mut children = Vec::new();
    hir_walk::for_each_expr_child(&expr.kind, &mut |child| children.push(child));
    for child in children {
        lower_image_builtins_expr(stage, child, bctx, diags, depth + 1, false);
    }
    match expr.kind {
        HirExprKind::ImageAtomic {
            op,
            operands,
            value,
        } => lower_image_atomic_call(
            stage,
            expr_id,
            op,
            operands,
            value,
            expr.ty,
            expr.span,
            discard_result,
            bctx,
            diags,
        ),
        HirExprKind::Call {
            target: CallTarget::Builtin(builtin),
            ..
        } => {
            // WARN(spec-reading): treat unlowered imageStore/imageLoad/imageSize/imageSamples/imageAtomic* as InternalError, GLSL 4.60 no rule found
            if builtin == BuiltinFn::ImageStore {
                diags.stage_error(
                    stage,
                    DiagCode::InternalError,
                    Some(expr.span),
                    "unlowered imageStore reached image parameter lowering",
                );
            } else if matches!(
                builtin,
                BuiltinFn::ImageLoad | BuiltinFn::ImageSize | BuiltinFn::ImageSamples
            ) || builtin.is_image_atomic()
            {
                diags.stage_error(
                    stage,
                    DiagCode::InternalError,
                    Some(expr.span),
                    format!("unlowered `{builtin:?}` call reached image parameter lowering"),
                );
            }
        }
        HirExprKind::LoadImage {
            image,
            coord,
            array_index,
            sample,
            level,
            coord_capture,
        } => {
            if image_type_info(stage, stage.exprs.get(image).ty).is_none() {
                return;
            }
            if sample.is_some() {
                diags.stage_error(
                    stage,
                    DiagCode::UnsupportedFeature,
                    Some(expr.span),
                    "multisampled storage image `imageLoad` is not supported",
                );
                return;
            }
            let tree = match resolve_storage_image_tree(
                stage,
                image,
                bctx.storage_globals,
                bctx.dispatch_limits,
            ) {
                Ok(t) => t,
                Err(err) => {
                    report_image_resolve_error(stage, err, "in `imageLoad`", diags);
                    return;
                }
            };
            if let Some(&leaf) = tree.as_single_leaf() {
                if !check_leaves_not_multisampled(stage, &[leaf], expr.span, "imageLoad", diags) {
                    return;
                }
                let img_span = stage.exprs.get(image).span;
                let leaf_expr = HirBuilder::new(stage).sym(leaf, img_span);
                stage.exprs.get_mut(expr_id).kind = HirExprKind::LoadImage {
                    image: leaf_expr,
                    coord,
                    array_index,
                    sample: None,
                    level,
                    coord_capture,
                };
            } else if let Some(new_kind) = build_image_load_dispatch_kind(
                stage,
                &tree,
                coord,
                array_index,
                coord_capture,
                level,
                expr.ty,
                expr.span,
                bctx,
                diags,
            ) {
                stage.exprs.get_mut(expr_id).kind = new_kind;
            }
        }
        HirExprKind::ImageQuery { image, query } => {
            if image_type_info(stage, stage.exprs.get(image).ty).is_none() {
                return;
            }
            let tree = match resolve_storage_image_tree(
                stage,
                image,
                bctx.storage_globals,
                bctx.dispatch_limits,
            ) {
                Ok(t) => t,
                Err(err) => {
                    report_image_resolve_error(stage, err, "in storage image query", diags);
                    return;
                }
            };
            if let Some(&leaf) = tree.as_single_leaf() {
                if !check_leaves_not_multisampled(stage, &[leaf], expr.span, "image query", diags) {
                    return;
                }
                let img_span = stage.exprs.get(image).span;
                let leaf_expr = HirBuilder::new(stage).sym(leaf, img_span);
                stage.exprs.get_mut(expr_id).kind = HirExprKind::ImageQuery {
                    image: leaf_expr,
                    query,
                };
            } else if let Some(new_kind) = build_image_query_dispatch_kind(
                stage, &tree, query, expr.ty, expr.span, bctx, diags,
            ) {
                stage.exprs.get_mut(expr_id).kind = new_kind;
            }
        }
        HirExprKind::Call {
            target: CallTarget::User(_) | CallTarget::TypeCtor(_),
            ..
        }
        | HirExprKind::Const(_)
        | HirExprKind::ZeroValue
        | HirExprKind::Symbol(_)
        | HirExprKind::Coerce { .. }
        | HirExprKind::Unary { .. }
        | HirExprKind::Binary { .. }
        | HirExprKind::Assign { .. }
        | HirExprKind::Ternary { .. }
        | HirExprKind::Index { .. }
        | HirExprKind::Field { .. }
        | HirExprKind::Swizzle { .. }
        | HirExprKind::RuntimeArrayLength { .. }
        | HirExprKind::Compose { .. }
        | HirExprKind::Sequence(_)
        | HirExprKind::SampleImage { .. } => {}
    }
}

fn resolve_storage_image_sym(stage: &TypedStage, expr_id: HirExprId) -> Option<SymbolId> {
    match &stage.exprs.get(expr_id).kind {
        HirExprKind::Symbol(sym_id) => {
            if stage.symbols.symbols.get(*sym_id).kind == SymbolKind::StorageImage {
                Some(*sym_id)
            } else {
                None
            }
        }
        _ => None,
    }
}

struct UsageVisitor<'a> {
    usage: &'a mut BTreeMap<SymbolId, ImageUsage>,
    writes: &'a mut bool,
    callees: &'a mut BTreeSet<HirFuncId>,
    diags: &'a mut DiagnosticBag,
}

impl HirVisitor for UsageVisitor<'_> {
    fn visit_stmt(&mut self, stage: &TypedStage, id: HirStmtId) -> VisitControl {
        let stmt = stage.stmts.get(id);
        if let HirStmtKind::ImageStore { image, .. } = &stmt.kind {
            if let Some(sym_id) = resolve_storage_image_sym(stage, *image) {
                self.usage.entry(sym_id).or_default().store = true;
                *self.writes = true;
            } else if !self.diags.has_errors() {
                self.diags.stage_error(
                    stage,
                    DiagCode::UnsupportedFeature,
                    Some(stmt.span),
                    "`imageStore` target did not resolve to a bound storage image global",
                );
            }
        }
        VisitControl::Continue
    }

    fn visit_expr(&mut self, stage: &TypedStage, id: HirExprId) -> VisitControl {
        let expr = stage.exprs.get(id);
        match &expr.kind {
            HirExprKind::Call {
                target: CallTarget::User(callee_id),
                ..
            } => {
                self.callees.insert(*callee_id);
            }
            HirExprKind::ImageAtomic { operands, .. } => {
                if let Some(sym_id) = resolve_storage_image_sym(stage, operands.image) {
                    self.usage.entry(sym_id).or_default().atomic = true;
                    *self.writes = true;
                } else if !self.diags.has_errors() {
                    self.diags.stage_error(
                        stage,
                        DiagCode::UnsupportedFeature,
                        Some(expr.span),
                        "`imageAtomic` target did not resolve to a bound storage image global",
                    );
                }
            }
            HirExprKind::LoadImage { image, .. } => {
                if image_type_info(stage, stage.exprs.get(*image).ty).is_some() {
                    if let Some(sym_id) = resolve_storage_image_sym(stage, *image) {
                        self.usage.entry(sym_id).or_default().load = true;
                    } else if !self.diags.has_errors() {
                        self.diags.stage_error(
                            stage,
                            DiagCode::UnsupportedFeature,
                            Some(expr.span),
                            "`imageLoad` target did not resolve to a bound storage image global",
                        );
                    }
                }
            }
            HirExprKind::Call {
                target: CallTarget::Builtin(_) | CallTarget::TypeCtor(_),
                ..
            }
            | HirExprKind::Const(_)
            | HirExprKind::ZeroValue
            | HirExprKind::Symbol(_)
            | HirExprKind::Coerce { .. }
            | HirExprKind::Unary { .. }
            | HirExprKind::Binary { .. }
            | HirExprKind::Assign { .. }
            | HirExprKind::Ternary { .. }
            | HirExprKind::Index { .. }
            | HirExprKind::Field { .. }
            | HirExprKind::Swizzle { .. }
            | HirExprKind::RuntimeArrayLength { .. }
            | HirExprKind::Compose { .. }
            | HirExprKind::Sequence(_)
            | HirExprKind::SampleImage { .. }
            | HirExprKind::ImageQuery { .. } => {}
        }
        VisitControl::Continue
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::{DialectLeniency, Severity};
    use crate::env::{LooseUniformPackConfig, NamedBinding};
    use crate::lower::builtins::lower_builtins;
    use crate::lower::hir_build::prepare_image_atomic;
    use crate::result::SamplerReflection;
    use crate::sym::ConstValue;
    use crate::test_util::{
        add_expr_at, add_fn, add_global, add_global_with, add_main, add_stmt_at, add_symbol,
        compile_stage, empty_stage, link_stages_src, stage_src, try_compile_stage,
    };
    use crate::types::VecSize;

    fn add_storage_image(
        stage: &mut TypedStage,
        name: &str,
        dim: ImageDim,
        arrayed: bool,
        kind: SampledKind,
        format: ImageFormat,
        memory: MemoryQual,
    ) -> (SymbolId, TypeId) {
        let ty = stage.types.intern(Type::Image {
            dim,
            arrayed,
            multisampled: false,
            kind,
            format,
            access: StorageAccess::READ_WRITE,
        });
        let sym = add_global_with(
            stage,
            name,
            ty,
            SymbolKind::StorageImage,
            None,
            memory,
            Span::SYNTHETIC,
        );
        (sym, ty)
    }

    fn run_pass(
        stages: Vec<TypedStage>,
        env: &Environment,
        limits: &Limits,
        allow: Option<&dyn Fn(&str) -> bool>,
    ) -> (
        TypedProgram,
        ProgramReflection,
        UsedResources,
        DiagnosticBag,
    ) {
        let mut program = TypedProgram {
            stages: BTreeMap::new(),
            diagnostics: Vec::new(),
        };
        for s in stages {
            program.stages.insert(s.stage, s);
        }
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        lower_image_params(
            &mut program,
            &mut reflection,
            &mut used,
            env,
            limits,
            allow,
            &mut diags,
        );
        (program, reflection, used, diags)
    }

    fn compute_env_for_tests() -> Environment {
        let mut env = Environment::default();
        env.uniforms.pack_loose_into = Some(LooseUniformPackConfig {
            block_name: "TestUniforms".to_owned(),
            set: 0,
            binding: 0,
            prefix_fields: Vec::new(),
            required_fields: Vec::new(),
            bool_as_i32: true,
        });
        env.samplers.dynamic_first_binding = 1;
        env.images.dynamic_after_samplers = true;
        env.images.dynamic_set = 0;
        env.capabilities = naga::valid::Capabilities::all();
        env
    }

    fn lower_compute_hir_for_tests(
        source: &str,
        env: &Environment,
    ) -> (TypedStage, ProgramReflection, DiagnosticBag) {
        let limits = Limits::default();
        let stages = [stage_src(StageKind::Compute, "test.comp", source)];
        let (mut linked, mut diags) = link_stages_src(&stages, env, &limits);
        assert!(!diags.has_errors(), "link failed: {:?}", diags.as_slice());
        lower_builtins(&mut linked.program, env, &mut diags);
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        lower_image_params(
            &mut linked.program,
            &mut reflection,
            &mut used,
            env,
            &limits,
            None,
            &mut diags,
        );
        let cs = linked
            .program
            .stages
            .remove(&StageKind::Compute)
            .expect("compute stage missing");
        (cs, reflection, diags)
    }

    fn flatten_block_stmts(stage: &TypedStage, stmts: &[HirStmtId], out: &mut Vec<HirStmtId>) {
        for &sid in stmts {
            match &stage.stmts.get(sid).kind {
                HirStmtKind::Block(inner) => flatten_block_stmts(stage, inner, out),
                _ => out.push(sid),
            }
        }
    }

    #[test]
    fn preserves_preprocessor_warnings_when_lowering_compute_hir() {
        let mut env = compute_env_for_tests();
        env.dialect.lenient_conditionals = true;
        let src = r#"#version 450
#undef UNUSED trailing
layout(local_size_x = 1) in;
layout(rgba8) uniform writeonly image2D dst;
void main() {
    imageStore(dst, ivec2(0), vec4(1.0));
}
"#;
        let (_, reflection, diags) = lower_compute_hir_for_tests(src, &env);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_eq!(reflection.images.len(), 1);
        assert!(
            diags.as_slice().iter().any(|d| {
                d.severity == Severity::Warning
                    && d.code == DiagCode::DialectLeniency(DialectLeniency::LenientPreprocessor)
                    && d.stage == Some(StageKind::Compute)
                    && d.file == "test.comp"
                    && d.line == 2
                    && d.column == 1
                    && d.message == "recovering from GLSL preprocessor error: trailing tokens in `#undef UNUSED trailing` ignored"
            }),
            "missing located preprocessor warning: {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn specializes_formatless_image_param_and_reuses_same_global() {
        let mut stage = empty_stage(StageKind::Compute);
        let void_ty = stage.types.intern(Type::Void);
        let ivec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let formatless_img_ty = stage.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Unspecified,
            access: StorageAccess::READ_WRITE,
        });

        let (img_a, img_a_ty) = add_storage_image(
            &mut stage,
            "img_a",
            ImageDim::D2,
            false,
            SampledKind::Float,
            ImageFormat::Rgba16f,
            MemoryQual::default(),
        );
        let (img_b, img_b_ty) = add_storage_image(
            &mut stage,
            "img_b",
            ImageDim::D2,
            false,
            SampledKind::Float,
            ImageFormat::Rgba8,
            MemoryQual::default(),
        );

        let p_img = add_symbol(
            &mut stage,
            "dst",
            formatless_img_ty,
            SymbolKind::Param { dir: ParamDir::In },
        );
        let p_pos = add_symbol(
            &mut stage,
            "pos",
            ivec2_ty,
            SymbolKind::Param { dir: ParamDir::In },
        );
        let p_val = add_symbol(
            &mut stage,
            "val",
            vec4_ty,
            SymbolKind::Param { dir: ParamDir::In },
        );
        let e_p_img = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(p_img),
            formatless_img_ty,
            Span::new(1, 2),
        );
        let e_p_pos = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(p_pos),
            ivec2_ty,
            Span::new(2, 3),
        );
        let e_p_val = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(p_val),
            vec4_ty,
            Span::new(3, 4),
        );
        let store_stmt = add_stmt_at(
            &mut stage,
            HirStmtKind::ImageStore {
                image: e_p_img,
                coord: e_p_pos,
                array_index: None,
                value: e_p_val,
            },
            Span::new(1, 5),
        );
        let helper_id = add_fn(
            &mut stage,
            "write_px",
            vec![
                (p_img, ParamDir::In),
                (p_pos, ParamDir::In),
                (p_val, ParamDir::In),
            ],
            void_ty,
            vec![store_stmt],
            true,
        );

        let mk_call = |s: &mut TypedStage, img_sym: SymbolId, img_ty: TypeId| {
            let e_img = add_expr_at(s, HirExprKind::Symbol(img_sym), img_ty, Span::new(10, 11));
            let e_pos = add_expr_at(s, HirExprKind::ZeroValue, ivec2_ty, Span::new(11, 12));
            let e_val = add_expr_at(s, HirExprKind::ZeroValue, vec4_ty, Span::new(12, 13));
            let call = add_expr_at(
                s,
                HirExprKind::Call {
                    target: CallTarget::User(helper_id),
                    args: vec![e_img, e_pos, e_val],
                },
                void_ty,
                Span::new(10, 14),
            );
            add_stmt_at(s, HirStmtKind::Expr(call), Span::new(10, 14))
        };
        let c1 = mk_call(&mut stage, img_a, img_a_ty);
        let c2 = mk_call(&mut stage, img_a, img_a_ty);
        let c3 = mk_call(&mut stage, img_b, img_b_ty);
        let main_id = add_main(&mut stage, vec![c1, c2, c3], true);

        let (program, reflection, used, diags) = run_pass(
            vec![stage],
            &Environment::default(),
            &Limits::default(),
            None,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let cs = program.stages.get(&StageKind::Compute).unwrap();
        assert!(!cs.functions.get(helper_id).reachable);
        let reachable_helpers: Vec<_> = cs
            .functions
            .iter()
            .filter(|(fid, f)| *fid != main_id && f.reachable)
            .collect();
        assert_eq!(reachable_helpers.len(), 2);
        for (_, f) in &reachable_helpers {
            assert_eq!(f.params.len(), 2);
            assert!(f.writes_storage);
            assert!(matches!(
                &cs.stmts.get(f.body[0]).kind,
                HirStmtKind::ImageStore { .. }
            ));
        }

        let main_body = &cs.functions.get(main_id).body;
        let targets: Vec<HirFuncId> = main_body
            .iter()
            .map(|&sid| match &cs.stmts.get(sid).kind {
                HirStmtKind::Expr(eid) => match &cs.exprs.get(*eid).kind {
                    HirExprKind::Call {
                        target: CallTarget::User(fid),
                        args,
                    } => {
                        assert_eq!(args.len(), 2);
                        *fid
                    }
                    other => panic!("unexpected call expr: {other:?}"),
                },
                other => panic!("unexpected stmt: {other:?}"),
            })
            .collect();
        assert_eq!(targets[0], targets[1]);
        assert_ne!(targets[0], targets[2]);

        assert_eq!(reflection.images.len(), 2);
        assert_eq!(reflection.images[0].name, "img_a");
        assert_eq!(reflection.images[0].bound_format, ImageFormat::Rgba16f);
        assert_eq!(reflection.images[0].access, StorageAccess::WRITE_ONLY);
        assert_eq!(reflection.images[1].name, "img_b");
        assert_eq!(reflection.images[1].bound_format, ImageFormat::Rgba8);
        assert_eq!(reflection.images[1].access, StorageAccess::WRITE_ONLY);
        assert!(used.images.contains("img_a"));
        assert!(used.images.contains("img_b"));
    }

    #[test]
    fn specializes_nested_image_forwarding_chain() {
        let mut stage = empty_stage(StageKind::Compute);
        let void_ty = stage.types.intern(Type::Void);
        let ivec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let formatless_ty = stage.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Unspecified,
            access: StorageAccess::READ_WRITE,
        });

        let (img_sym, img_ty) = add_storage_image(
            &mut stage,
            "img_rw",
            ImageDim::D2,
            false,
            SampledKind::Float,
            ImageFormat::Rgba16f,
            MemoryQual::default(),
        );

        let p_leaf = add_symbol(
            &mut stage,
            "leaf_img",
            formatless_ty,
            SymbolKind::Param { dir: ParamDir::In },
        );
        let e_leaf_img = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(p_leaf),
            formatless_ty,
            Span::new(1, 2),
        );
        let e_pos = add_expr_at(
            &mut stage,
            HirExprKind::ZeroValue,
            ivec2_ty,
            Span::new(2, 3),
        );
        let load_expr = add_expr_at(
            &mut stage,
            HirExprKind::LoadImage {
                image: e_leaf_img,
                coord: e_pos,
                array_index: None,
                sample: None,
                level: None,
                coord_capture: None,
            },
            vec4_ty,
            Span::new(1, 4),
        );
        let ret_stmt = add_stmt_at(
            &mut stage,
            HirStmtKind::Return(Some(load_expr)),
            Span::new(1, 4),
        );
        let inner_id = add_fn(
            &mut stage,
            "inner",
            vec![(p_leaf, ParamDir::In)],
            vec4_ty,
            vec![ret_stmt],
            true,
        );

        let p_outer = add_symbol(
            &mut stage,
            "outer_img",
            formatless_ty,
            SymbolKind::Param { dir: ParamDir::In },
        );
        let e_outer_img1 = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(p_outer),
            formatless_ty,
            Span::new(5, 6),
        );
        let call_inner = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(inner_id),
                args: vec![e_outer_img1],
            },
            vec4_ty,
            Span::new(5, 7),
        );
        let e_outer_img2 = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(p_outer),
            formatless_ty,
            Span::new(8, 9),
        );
        let e_pos2 = add_expr_at(
            &mut stage,
            HirExprKind::ZeroValue,
            ivec2_ty,
            Span::new(9, 10),
        );
        let store_stmt = add_stmt_at(
            &mut stage,
            HirStmtKind::ImageStore {
                image: e_outer_img2,
                coord: e_pos2,
                array_index: None,
                value: call_inner,
            },
            Span::new(8, 11),
        );
        let outer_id = add_fn(
            &mut stage,
            "outer",
            vec![(p_outer, ParamDir::In)],
            void_ty,
            vec![store_stmt],
            true,
        );

        let e_main_img = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(img_sym),
            img_ty,
            Span::new(12, 13),
        );
        let call_outer = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(outer_id),
                args: vec![e_main_img],
            },
            void_ty,
            Span::new(12, 14),
        );
        let main_stmt = add_stmt_at(&mut stage, HirStmtKind::Expr(call_outer), Span::new(12, 14));
        let main_id = add_main(&mut stage, vec![main_stmt], true);

        let (program, reflection, _, diags) = run_pass(
            vec![stage],
            &Environment::default(),
            &Limits::default(),
            None,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let cs = program.stages.get(&StageKind::Compute).unwrap();
        assert!(!cs.functions.get(inner_id).reachable);
        assert!(!cs.functions.get(outer_id).reachable);
        assert!(cs.functions.get(main_id).writes_storage);
        for (_, f) in cs.functions.iter().filter(|(_, f)| f.reachable) {
            assert!(f.params.is_empty());
        }
        assert_eq!(reflection.images.len(), 1);
        assert_eq!(reflection.images[0].access, StorageAccess::READ_WRITE);
    }

    #[test]
    fn enforces_max_monomorphizations_cap() {
        let mut stage = empty_stage(StageKind::Compute);
        let void_ty = stage.types.intern(Type::Void);
        let formatless_ty = stage.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Unspecified,
            access: StorageAccess::READ_ONLY,
        });

        let p = add_symbol(
            &mut stage,
            "img",
            formatless_ty,
            SymbolKind::Param { dir: ParamDir::In },
        );
        let empty = add_stmt_at(&mut stage, HirStmtKind::Empty, Span::new(0, 1));
        let helper_id = add_fn(
            &mut stage,
            "touch",
            vec![(p, ParamDir::In)],
            void_ty,
            vec![empty],
            true,
        );

        let mut main_stmts = Vec::new();
        for i in 0..3 {
            let (sym, ty) = add_storage_image(
                &mut stage,
                &format!("img_{i}"),
                ImageDim::D2,
                false,
                SampledKind::Float,
                ImageFormat::Rgba8,
                MemoryQual::default(),
            );
            let e_sym = add_expr_at(
                &mut stage,
                HirExprKind::Symbol(sym),
                ty,
                Span::new(i + 1, i + 2),
            );
            let call = add_expr_at(
                &mut stage,
                HirExprKind::Call {
                    target: CallTarget::User(helper_id),
                    args: vec![e_sym],
                },
                void_ty,
                Span::new(i + 1, i + 3),
            );
            main_stmts.push(add_stmt_at(
                &mut stage,
                HirStmtKind::Expr(call),
                Span::new(i + 1, i + 3),
            ));
        }
        add_main(&mut stage, main_stmts, true);

        let limits = Limits {
            max_monomorphizations: 2,
            ..Limits::default()
        };
        let (_, _, _, diags) = run_pass(vec![stage], &Environment::default(), &limits, None);
        assert!(diags.has_errors());
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::MonomorphizationLimitExceeded)
        );
    }

    #[test]
    fn resolves_default_format_rebinds_and_reports_missing_format() {
        let mut stage = empty_stage(StageKind::Compute);
        let ivec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });

        let (img_defaulted, ty_def) = add_storage_image(
            &mut stage,
            "color_a",
            ImageDim::D2,
            false,
            SampledKind::Float,
            ImageFormat::Unspecified,
            MemoryQual::default(),
        );
        let (img_missing, ty_miss) = add_storage_image(
            &mut stage,
            "color_b",
            ImageDim::D2,
            false,
            SampledKind::Float,
            ImageFormat::Unspecified,
            MemoryQual::default(),
        );
        let (_img_dead, _) = add_storage_image(
            &mut stage,
            "dead_unformatted",
            ImageDim::D2,
            false,
            SampledKind::Float,
            ImageFormat::Unspecified,
            MemoryQual::default(),
        );

        let e_a = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(img_defaulted),
            ty_def,
            Span::new(1, 2),
        );
        let e_b = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(img_missing),
            ty_miss,
            Span::new(3, 4),
        );
        let pos = add_expr_at(
            &mut stage,
            HirExprKind::ZeroValue,
            ivec2_ty,
            Span::new(1, 2),
        );
        let load_a = add_expr_at(
            &mut stage,
            HirExprKind::LoadImage {
                image: e_a,
                coord: pos,
                array_index: None,
                sample: None,
                level: None,
                coord_capture: None,
            },
            vec4_ty,
            Span::new(1, 2),
        );
        let load_b = add_expr_at(
            &mut stage,
            HirExprKind::LoadImage {
                image: e_b,
                coord: pos,
                array_index: None,
                sample: None,
                level: None,
                coord_capture: None,
            },
            vec4_ty,
            Span::new(3, 4),
        );
        let s1 = add_stmt_at(&mut stage, HirStmtKind::Expr(load_a), Span::new(1, 2));
        let s2 = add_stmt_at(&mut stage, HirStmtKind::Expr(load_b), Span::new(3, 4));
        add_main(&mut stage, vec![s1, s2], true);

        let mut env = Environment::default();
        env.images
            .default_formats
            .insert("color_a".to_owned(), ImageFormat::Rgba16);
        env.images
            .rebind_formats
            .insert(ImageFormat::Rgba16, ImageFormat::Rgba16f);

        let (program, reflection, _, diags) = run_pass(vec![stage], &env, &Limits::default(), None);

        let missing_errors: Vec<_> = diags
            .as_slice()
            .iter()
            .filter(|d| d.code == DiagCode::ImageFormatMissing)
            .collect();
        assert_eq!(missing_errors.len(), 1);
        assert!(missing_errors[0].message.contains("color_b"));

        let cs = program.stages.get(&StageKind::Compute).unwrap();
        assert_eq!(cs.globals.len(), 2);
        let resolved_ty = cs.types.get(cs.symbols.symbols.get(img_defaulted).ty);
        assert!(matches!(
            resolved_ty,
            Type::Image {
                format: ImageFormat::Rgba16f,
                access: StorageAccess::READ_ONLY,
                ..
            }
        ));

        let refl_a = reflection
            .images
            .iter()
            .find(|i| i.name == "color_a")
            .unwrap();
        assert_eq!(refl_a.declared_format, ImageFormat::Rgba16);
        assert_eq!(refl_a.bound_format, ImageFormat::Rgba16f);
    }

    #[test]
    fn infers_atomic_access_and_vertex_writes_storage() {
        let mut stage = empty_stage(StageKind::Vertex);
        let void_ty = stage.types.intern(Type::Void);
        let ivec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });
        let u32_ty = stage.types.intern(Type::Scalar(ScalarTy::U32));
        let uimg_param_ty = stage.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Uint,
            format: ImageFormat::Unspecified,
            access: StorageAccess::READ_WRITE,
        });

        let (counter_sym, counter_ty) = add_storage_image(
            &mut stage,
            "counter_img",
            ImageDim::D2,
            false,
            SampledKind::Uint,
            ImageFormat::R32ui,
            MemoryQual::default(),
        );

        let p_img = add_symbol(
            &mut stage,
            "c",
            uimg_param_ty,
            SymbolKind::Param { dir: ParamDir::In },
        );
        let e_p = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(p_img),
            uimg_param_ty,
            Span::new(1, 2),
        );
        let e_pos = add_expr_at(
            &mut stage,
            HirExprKind::ZeroValue,
            ivec2_ty,
            Span::new(2, 3),
        );
        let e_one = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::U32(1)),
            u32_ty,
            Span::new(3, 4),
        );
        let span = Span::new(1, 5);
        let atomic_kind = prepare_image_atomic(
            &mut stage,
            BuiltinFn::ImageAtomicAdd,
            &[e_p, e_pos, e_one],
            span,
        )
        .unwrap();
        let atomic_call = add_expr_at(&mut stage, atomic_kind, u32_ty, span);
        let bump_stmt = add_stmt_at(&mut stage, HirStmtKind::Expr(atomic_call), Span::new(1, 5));
        let bump_id = add_fn(
            &mut stage,
            "bump",
            vec![(p_img, ParamDir::In)],
            void_ty,
            vec![bump_stmt],
            true,
        );

        let e_counter = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(counter_sym),
            counter_ty,
            Span::new(6, 7),
        );
        let call_bump = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(bump_id),
                args: vec![e_counter],
            },
            void_ty,
            Span::new(6, 8),
        );
        let main_stmt = add_stmt_at(&mut stage, HirStmtKind::Expr(call_bump), Span::new(6, 8));
        let main_id = add_main(&mut stage, vec![main_stmt], true);

        let (program, reflection, used, diags) = run_pass(
            vec![stage],
            &Environment::default(),
            &Limits::default(),
            None,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert!(used.vertex_writes_storage);
        assert_eq!(reflection.images.len(), 1);
        assert_eq!(reflection.images[0].access, StorageAccess::ATOMIC);

        let vs = program.stages.get(&StageKind::Vertex).unwrap();
        assert!(vs.functions.get(main_id).writes_storage);
        assert!(matches!(
            vs.types.get(vs.symbols.symbols.get(counter_sym).ty),
            Type::Image {
                access: StorageAccess::ATOMIC,
                ..
            }
        ));
    }

    #[test]
    fn assigns_dynamic_bindings_after_samplers_and_enforces_unknown_policy() {
        let mut stage = empty_stage(StageKind::Compute);
        let ivec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });

        let (img_b, ty_b) = add_storage_image(
            &mut stage,
            "img_b",
            ImageDim::D2,
            false,
            SampledKind::Float,
            ImageFormat::Rgba8,
            MemoryQual::default(),
        );
        let (img_a, ty_a) = add_storage_image(
            &mut stage,
            "img_a",
            ImageDim::D2,
            false,
            SampledKind::Float,
            ImageFormat::Rgba8,
            MemoryQual::default(),
        );
        let (img_fixed, ty_fixed) = add_storage_image(
            &mut stage,
            "img_fixed",
            ImageDim::D2,
            false,
            SampledKind::Float,
            ImageFormat::Rgba8,
            MemoryQual::default(),
        );

        let pos = add_expr_at(
            &mut stage,
            HirExprKind::ZeroValue,
            ivec2_ty,
            Span::new(1, 2),
        );
        let mut stmts = Vec::new();
        for (sym, ty) in [(img_b, ty_b), (img_a, ty_a), (img_fixed, ty_fixed)] {
            let e_sym = add_expr_at(&mut stage, HirExprKind::Symbol(sym), ty, Span::new(1, 2));
            let load = add_expr_at(
                &mut stage,
                HirExprKind::LoadImage {
                    image: e_sym,
                    coord: pos,
                    array_index: None,
                    sample: None,
                    level: None,
                    coord_capture: None,
                },
                vec4_ty,
                Span::new(1, 2),
            );
            stmts.push(add_stmt_at(
                &mut stage,
                HirStmtKind::Expr(load),
                Span::new(1, 2),
            ));
        }
        add_main(&mut stage, stmts, true);

        let mut env = Environment::default();
        env.samplers.dynamic_first_binding = 1;
        env.images.dynamic_after_samplers = true;
        env.images.dynamic_set = 0;
        env.images.fixed_images.push(NamedBinding {
            name: "img_fixed".to_owned(),
            set: 3,
            binding: 2,
        });
        env.images.reject_unknown_images = true;

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Compute, stage)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        reflection.samplers.push(SamplerReflection {
            name: "s0".to_owned(),
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            shadow: false,
            kind: SampledKind::Float,
            set: 0,
            texture_binding: 1,
            sampler_binding: 2,
            shared_sampler_binding: None,
            stages: StageMask::from_stage(StageKind::Compute),
        });
        let mut used = UsedResources::default();
        let mut diags = DiagnosticBag::new(64);
        let allow = |name: &str| name == "img_a";
        lower_image_params(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &Limits::default(),
            Some(&allow as &dyn Fn(&str) -> bool),
            &mut diags,
        );

        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UndeclaredResource && d.message.contains("img_b"))
        );
        assert_eq!(reflection.images.len(), 2);
        let refl_a = reflection
            .images
            .iter()
            .find(|i| i.name == "img_a")
            .unwrap();
        assert_eq!((refl_a.set, refl_a.binding), (0, 3));
        let refl_fixed = reflection
            .images
            .iter()
            .find(|i| i.name == "img_fixed")
            .unwrap();
        assert_eq!((refl_fixed.set, refl_fixed.binding), (3, 2));
    }

    #[test]
    fn lowers_arrayed_image_load_store_and_size_queries() {
        let src = r#"#version 450
layout(local_size_x = 1) in;
layout(rgba16f) uniform image2DArray img_arr;

void main() {
    ivec3 sz = imageSize(img_arr);
    vec4 v = imageLoad(img_arr, sz - ivec3(1));
    imageStore(img_arr, ivec3(0, 0, 0), v);
    int done = (imageStore(img_arr, ivec3(1, 2, 0), v), 1);
    if (done == 0) {
        imageStore(img_arr, ivec3(0, 0, 0), vec4(0.0));
    }
}
"#;
        let (cs, hir_reflection, diags) =
            lower_compute_hir_for_tests(src, &compute_env_for_tests());
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert!(
            cs.functions
                .iter()
                .all(|(_, f)| !f.name.starts_with("__img_store_dispatch")),
            "hoisted imageStore must not synthesize an __img_store_dispatch helper"
        );
        let main_id = cs.entry.expect("missing main entry");
        let mut flat = Vec::new();
        flatten_block_stmts(&cs, &cs.functions.get(main_id).body, &mut flat);
        let done_idx = flat
            .iter()
            .position(|&sid| match cs.stmts.get(sid).kind {
                HirStmtKind::LocalDecl { symbol, .. } => {
                    cs.symbols.symbols.get(symbol).name == "done"
                }
                _ => false,
            })
            .expect("expected LocalDecl for `done` in main body");
        assert!(
            done_idx > 0
                && matches!(
                    cs.stmts.get(flat[done_idx - 1]).kind,
                    HirStmtKind::ImageStore {
                        array_index: Some(_),
                        ..
                    }
                ),
            "expected hoisted HirStmtKind::ImageStore directly before `done` decl"
        );
        assert_eq!(hir_reflection.images.len(), 1);

        let compiled = compile_stage(
            StageKind::Compute,
            "test.comp",
            src,
            &compute_env_for_tests(),
            &Limits::default(),
        );
        assert_eq!(compiled.reflection.images.len(), 1);
        assert_eq!(compiled.reflection.images[0].name, "img_arr");
        assert_eq!(compiled.reflection.images[0].dim, ImageDim::D2);
        assert!(compiled.reflection.images[0].arrayed);
        assert_eq!(
            compiled.reflection.images[0].access,
            StorageAccess::READ_WRITE
        );

        let module = &compiled.stages[&StageKind::Compute].module;
        let fn_names: Vec<&str> = module
            .functions
            .iter()
            .filter_map(|(_, f)| f.name.as_deref())
            .collect();
        assert!(
            fn_names
                .iter()
                .all(|n| !n.starts_with("__img_store_dispatch")),
            "did not expect __img_store_dispatch helper in {fn_names:?}"
        );
    }

    #[test]
    fn detects_cross_stage_format_and_type_mismatch() {
        let mk_stage = |kind: StageKind, dim: ImageDim, fmt: ImageFormat| {
            let mut s = empty_stage(kind);
            let ivec2_ty = s.types.intern(Type::Vector {
                scalar: ScalarTy::I32,
                size: VecSize::Two,
            });
            let vec4_ty = s.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four,
            });
            let (sym, ty) = add_storage_image(
                &mut s,
                "shared_img",
                dim,
                false,
                SampledKind::Float,
                fmt,
                MemoryQual::default(),
            );
            let e_sym = add_expr_at(&mut s, HirExprKind::Symbol(sym), ty, Span::new(1, 2));
            let pos = add_expr_at(&mut s, HirExprKind::ZeroValue, ivec2_ty, Span::new(1, 2));
            let load = add_expr_at(
                &mut s,
                HirExprKind::LoadImage {
                    image: e_sym,
                    coord: pos,
                    array_index: None,
                    sample: None,
                    level: None,
                    coord_capture: None,
                },
                vec4_ty,
                Span::new(1, 2),
            );
            let stmt = add_stmt_at(&mut s, HirStmtKind::Expr(load), Span::new(1, 2));
            add_main(&mut s, vec![stmt], true);
            s
        };

        let vs = mk_stage(StageKind::Vertex, ImageDim::D2, ImageFormat::Rgba8);
        let fs = mk_stage(StageKind::Fragment, ImageDim::D3, ImageFormat::Rgba16f);
        let (_, _, _, diags) = run_pass(
            vec![vs, fs],
            &Environment::default(),
            &Limits::default(),
            None,
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::CrossStageTypeMismatch)
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::ImageFormatMismatch)
        );
    }

    #[test]
    fn lowers_conditional_image_store_load_size_atomic_end_to_end() {
        let src = r#"#version 450
layout(local_size_x = 1) in;
layout(rgba8) uniform image2D imgA;
layout(rgba8) uniform image2D imgB;
layout(r32ui) uniform uimage2DArray atomA;
layout(r32ui) uniform uimage2DArray atomB;
uniform bool pick;

void main() {
    ivec2 sz = imageSize(pick ? imgA : imgB);
    vec4 v = imageLoad(pick ? imgA : imgB, ivec2(0));
    imageStore(pick ? imgA : imgB, sz - ivec2(1), v + vec4(1.0));
    imageAtomicAdd(pick ? atomA : atomB, ivec3(0, 0, 1), 1u);
}
"#;
        let compiled = compile_stage(
            StageKind::Compute,
            "test.comp",
            src,
            &compute_env_for_tests(),
            &Limits::default(),
        );
        let module = &compiled.stages[&StageKind::Compute].module;

        for name in ["imgA", "imgB"] {
            let refl = compiled
                .reflection
                .images
                .iter()
                .find(|i| i.name == name)
                .unwrap_or_else(|| panic!("missing reflection for {name}"));
            assert_eq!(refl.access, StorageAccess::READ_WRITE);
        }
        for name in ["atomA", "atomB"] {
            let refl = compiled
                .reflection
                .images
                .iter()
                .find(|i| i.name == name)
                .unwrap_or_else(|| panic!("missing reflection for {name}"));
            assert_eq!(refl.access, StorageAccess::ATOMIC);
        }

        let fn_names: Vec<&str> = module
            .functions
            .iter()
            .filter_map(|(_, f)| f.name.as_deref())
            .collect();
        assert!(
            fn_names
                .iter()
                .any(|n| n.starts_with("__img_store_dispatch")),
            "expected store dispatch helper in {fn_names:?}"
        );
        assert!(
            fn_names
                .iter()
                .any(|n| n.starts_with("__img_load_dispatch")),
            "expected load dispatch helper in {fn_names:?}"
        );
        assert!(
            fn_names
                .iter()
                .any(|n| n.starts_with("__img_query_dispatch")),
            "expected query dispatch helper in {fn_names:?}"
        );
        let atomic_dispatch = module
            .functions
            .iter()
            .map(|(_, f)| f)
            .find(|f| {
                f.name
                    .as_deref()
                    .is_some_and(|name| name.starts_with("__img_atomic_dispatch"))
            })
            .unwrap_or_else(|| panic!("expected atomic dispatch helper in {fn_names:?}"));
        assert!(atomic_dispatch.result.is_none());
        assert_eq!(atomic_dispatch.arguments.len(), 3);

        let mut store_targets = BTreeSet::new();
        let mut atomic_targets = BTreeSet::new();
        for (_, f) in module.functions.iter() {
            collect_naga_image_ops(module, f, &f.body, &mut store_targets, &mut atomic_targets);
        }
        assert!(store_targets.contains("imgA") && store_targets.contains("imgB"));
        assert!(atomic_targets.contains("atomA") && atomic_targets.contains("atomB"));
    }

    fn collect_naga_image_ops(
        module: &naga::Module,
        func: &naga::Function,
        block: &naga::Block,
        stores: &mut BTreeSet<String>,
        atomics: &mut BTreeSet<String>,
    ) {
        for stmt in block.iter() {
            match stmt {
                naga::Statement::ImageStore { image, .. } => {
                    if let naga::Expression::GlobalVariable(gv) = func.expressions[*image]
                        && let Some(name) = &module.global_variables[gv].name
                    {
                        stores.insert(name.clone());
                    }
                }
                naga::Statement::ImageAtomic { image, .. } => {
                    if let naga::Expression::GlobalVariable(gv) = func.expressions[*image]
                        && let Some(name) = &module.global_variables[gv].name
                    {
                        atomics.insert(name.clone());
                    }
                }
                naga::Statement::If { accept, reject, .. } => {
                    collect_naga_image_ops(module, func, accept, stores, atomics);
                    collect_naga_image_ops(module, func, reject, stores, atomics);
                }
                naga::Statement::Block(inner) => {
                    collect_naga_image_ops(module, func, inner, stores, atomics);
                }
                _ => {}
            }
        }
    }

    #[test]
    fn lowers_conditional_image_passed_to_user_function_end_to_end() {
        let src = r#"#version 450
layout(local_size_x = 1) in;
layout(rgba8) uniform image2D imgA;
layout(rgba8) uniform image2D imgB;
uniform bool pick;
uniform bool pickInner;

void inner_write(layout(rgba8) image2D target, ivec2 p, inout vec4 acc) {
    acc += imageLoad(pickInner ? target : imgB, p);
    imageStore(target, p, acc);
}

void outer_write(layout(rgba8) image2D target, ivec2 p, inout vec4 acc) {
    inner_write(target, p, acc);
}

void main() {
    vec4 v = vec4(1.0);
    outer_write(pick ? imgA : imgB, ivec2(0), v);
    imageStore(imgA, ivec2(1), v);
}
"#;
        let compiled = compile_stage(
            StageKind::Compute,
            "test.comp",
            src,
            &compute_env_for_tests(),
            &Limits::default(),
        );
        let module = &compiled.stages[&StageKind::Compute].module;

        for name in ["imgA", "imgB"] {
            let refl = compiled
                .reflection
                .images
                .iter()
                .find(|i| i.name == name)
                .unwrap_or_else(|| panic!("missing reflection for {name}"));
            assert_eq!(refl.access, StorageAccess::READ_WRITE);
        }

        let fn_names: Vec<&str> = module
            .functions
            .iter()
            .filter_map(|(_, f)| f.name.as_deref())
            .collect();
        assert!(
            fn_names
                .iter()
                .any(|n| n.starts_with("__img_call_dispatch")),
            "expected user-call dispatch helper in {fn_names:?}"
        );

        let mut store_targets = BTreeSet::new();
        let mut atomic_targets = BTreeSet::new();
        for (_, f) in module.functions.iter() {
            collect_naga_image_ops(module, f, &f.body, &mut store_targets, &mut atomic_targets);
        }
        assert!(store_targets.contains("imgA") && store_targets.contains("imgB"));
    }

    #[test]
    fn reports_selector_product_overflow_at_second_conditional_image_argument() {
        let src = r#"#version 450
layout(local_size_x = 1) in;
layout(rgba8) uniform image2D imgA;
layout(rgba8) uniform image2D imgB;
uniform bool pick;
void write_images(layout(rgba8) image2D first, ivec2 p, layout(rgba8) image2D second) {
    imageStore(first, p, vec4(1.0));
    imageStore(second, p, vec4(0.0));
}
void main() {
    write_images(
        pick ? imgA : imgB,
        ivec2(0),
        pick ? imgB : imgA);
}
"#;
        let env = compute_env_for_tests();
        let limits = Limits {
            max_monomorphizations: 3,
            ..Limits::default()
        };
        let sources = [stage_src(StageKind::Compute, "test.comp", src)];
        let (mut linked, diags) = link_stages_src(&sources, &env, &limits);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        let stage = linked.program.stages.remove(&StageKind::Compute).unwrap();

        let (program, _, _, diags) = run_pass(vec![stage], &env, &limits, None);
        let stage = &program.stages[&StageKind::Compute];
        let diag = diags
            .as_slice()
            .iter()
            .find(|d| {
                d.code == DiagCode::UnsupportedFeature
                    && d.message == "conditional storage image call to `write_images` exceeds maximum 3 dispatch branches"
            })
            .unwrap_or_else(|| panic!("missing product limit diagnostic: {:?}", diags.as_slice()));
        assert_eq!(diag.file, "test.comp");
        assert_eq!((diag.line, diag.column), (14, 9));
        assert!(!stage.functions.iter().any(|(_, f)| {
            f.name.starts_with("__img_call_dispatch") || f.name.starts_with("write_images__img")
        }));
    }

    #[test]
    fn lowers_conditional_image_passed_to_formatless_user_function_hir() {
        let mut stage = empty_stage(StageKind::Compute);
        let void_ty = stage.types.intern(Type::Void);
        let bool_ty = stage.types.intern(Type::Scalar(ScalarTy::Bool));
        let ivec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let (img_a, img_a_ty) = add_storage_image(
            &mut stage,
            "imgA",
            ImageDim::D2,
            false,
            SampledKind::Float,
            ImageFormat::Rgba8,
            MemoryQual::default(),
        );
        let (img_b, img_b_ty) = add_storage_image(
            &mut stage,
            "imgB",
            ImageDim::D2,
            false,
            SampledKind::Float,
            ImageFormat::Rgba8,
            MemoryQual::default(),
        );
        let pick_sym = add_symbol(&mut stage, "pick", bool_ty, SymbolKind::Local);

        let param_img_ty = stage.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Unspecified,
            access: StorageAccess::READ_WRITE,
        });
        let param_img = add_symbol(
            &mut stage,
            "target",
            param_img_ty,
            SymbolKind::Param { dir: ParamDir::In },
        );
        let param_acc = add_symbol(
            &mut stage,
            "acc",
            vec4_ty,
            SymbolKind::Param {
                dir: ParamDir::InOut,
            },
        );
        let e_param_img = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(param_img),
            param_img_ty,
            Span::new(1, 2),
        );
        let e_pos = add_expr_at(
            &mut stage,
            HirExprKind::ZeroValue,
            ivec2_ty,
            Span::new(1, 2),
        );
        let e_param_acc = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(param_acc),
            vec4_ty,
            Span::new(1, 2),
        );
        let store_stmt = add_stmt_at(
            &mut stage,
            HirStmtKind::ImageStore {
                image: e_param_img,
                coord: e_pos,
                array_index: None,
                value: e_param_acc,
            },
            Span::new(1, 2),
        );
        let helper_id = add_fn(
            &mut stage,
            "write_target",
            vec![(param_img, ParamDir::In), (param_acc, ParamDir::InOut)],
            void_ty,
            vec![store_stmt],
            true,
        );

        let decl_pick = add_stmt_at(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: pick_sym,
                init: None,
            },
            Span::new(2, 3),
        );
        let local_v = add_symbol(&mut stage, "v", vec4_ty, SymbolKind::Local);
        let decl_v = add_stmt_at(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: local_v,
                init: None,
            },
            Span::new(3, 4),
        );
        let e_pick = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(pick_sym),
            bool_ty,
            Span::new(5, 6),
        );
        let e_img_a = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(img_a),
            img_a_ty,
            Span::new(7, 8),
        );
        let e_img_b = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(img_b),
            img_b_ty,
            Span::new(9, 10),
        );
        let e_tern = add_expr_at(
            &mut stage,
            HirExprKind::Ternary {
                cond: e_pick,
                then_expr: e_img_a,
                else_expr: e_img_b,
            },
            img_a_ty,
            Span::new(5, 10),
        );
        let e_v = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(local_v),
            vec4_ty,
            Span::new(11, 12),
        );
        let e_call = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(helper_id),
                args: vec![e_tern, e_v],
            },
            void_ty,
            Span::new(5, 13),
        );
        let call_stmt = add_stmt_at(&mut stage, HirStmtKind::Expr(e_call), Span::new(5, 13));
        add_main(&mut stage, vec![decl_pick, decl_v, call_stmt], true);

        let (program, reflection, _, diags) = run_pass(
            vec![stage],
            &Environment::default(),
            &Limits::default(),
            None,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let cs = program.stages.get(&StageKind::Compute).unwrap();
        assert!(!cs.functions.get(helper_id).reachable);
        let dispatch_fn = cs
            .functions
            .iter()
            .find(|(_, f)| f.name.starts_with("__img_call_dispatch"))
            .map(|(_, f)| f)
            .expect("expected user-call dispatch helper");
        assert!(dispatch_fn.reachable);
        let sig = cs.symbols.func_sigs.get(dispatch_fn.sig);
        assert_eq!(sig.params.len(), 2);
        assert_eq!(sig.params[1].dir, ParamDir::InOut);
        assert_eq!(reflection.images.len(), 2);
        assert!(
            reflection
                .images
                .iter()
                .all(|i| i.access == StorageAccess::WRITE_ONLY)
        );
    }

    #[test]
    fn lowers_sequence_wrapped_conditional_image_end_to_end() {
        let src = r#"#version 450
layout(local_size_x = 1) in;
layout(rgba8) uniform image2D imgA;
layout(rgba8) uniform image2D imgB;
uniform bool pick;

void main() {
    int side = 0;
    vec4 v = imageLoad((side = 1, pick ? imgA : imgB), ivec2(0));
    imageStore((side = side + 1, pick ? imgA : imgB), ivec2(side, 0), v);
}
"#;
        let compiled = compile_stage(
            StageKind::Compute,
            "test.comp",
            src,
            &compute_env_for_tests(),
            &Limits::default(),
        );
        for name in ["imgA", "imgB"] {
            let refl = compiled
                .reflection
                .images
                .iter()
                .find(|i| i.name == name)
                .unwrap_or_else(|| panic!("missing reflection for {name}"));
            assert_eq!(refl.access, StorageAccess::READ_WRITE);
        }
    }

    #[test]
    fn rejects_multisampled_storage_image_and_four_arg_image_store() {
        let mut stage = empty_stage(StageKind::Compute);
        let ivec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let ms_ty = stage.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: true,
            kind: SampledKind::Float,
            format: ImageFormat::Rgba8,
            access: StorageAccess::WRITE_ONLY,
        });
        let ms_sym = add_global(&mut stage, "img_ms", ms_ty, SymbolKind::StorageImage);

        let e_img = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(ms_sym),
            ms_ty,
            Span::new(10, 16),
        );
        let e_pos = add_expr_at(
            &mut stage,
            HirExprKind::ZeroValue,
            ivec2_ty,
            Span::new(18, 26),
        );
        let e_val = add_expr_at(
            &mut stage,
            HirExprKind::ZeroValue,
            vec4_ty,
            Span::new(31, 40),
        );
        let stmt = add_stmt_at(
            &mut stage,
            HirStmtKind::ImageStore {
                image: e_img,
                coord: e_pos,
                array_index: None,
                value: e_val,
            },
            Span::new(5, 41),
        );
        add_main(&mut stage, vec![stmt], true);

        let (_, _, _, diags) = run_pass(
            vec![stage],
            &Environment::default(),
            &Limits::default(),
            None,
        );
        assert!(diags.has_errors());
        assert!(diags.as_slice().iter().any(|d| {
            d.code == DiagCode::UnsupportedFeature
                && d.message.contains("multisampled")
                && d.span == Some(Span::new(5, 41))
        }));

        let glsl_ms_load = r#"#version 450
layout(local_size_x = 1) in;
layout(rgba8) uniform readonly image2DMS img;
layout(rgba8) uniform writeonly image2D dst;
void main() {
    vec4 v = imageLoad(img, ivec2(0), 0);
    imageStore(dst, ivec2(0), v);
}
"#;
        let err = try_compile_stage(
            StageKind::Compute,
            "test.comp",
            glsl_ms_load,
            &compute_env_for_tests(),
            &Limits::default(),
        )
        .expect_err("image2DMS load must fail");
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedFeature
                    && d.message.contains("multisampled")),
            "unexpected diagnostics: {:?}",
            err.diagnostics
        );

        let glsl_ms_store = r#"#version 450
layout(local_size_x = 1) in;
layout(rgba8) uniform writeonly image2DMS img;
void main() {
    imageStore(img, ivec2(0), 0, vec4(1.0));
}
"#;
        let err = try_compile_stage(
            StageKind::Compute,
            "test.comp",
            glsl_ms_store,
            &compute_env_for_tests(),
            &Limits::default(),
        )
        .expect_err("image2DMS store must fail");
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedFeature
                    && d.message.contains("multisampled")),
            "unexpected diagnostics: {:?}",
            err.diagnostics
        );

        let glsl_ms_atomic = r#"#version 450
layout(local_size_x = 1) in;
layout(r32ui) uniform uimage2DMS img;
void main() {
    imageAtomicAdd(img, ivec2(0), 0, 1u);
}
"#;
        let err = try_compile_stage(
            StageKind::Compute,
            "test.comp",
            glsl_ms_atomic,
            &compute_env_for_tests(),
            &Limits::default(),
        )
        .expect_err("image2DMS atomic must fail");
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedFeature
                    && d.line == 5
                    && d.message.contains("multisampled")),
            "unexpected diagnostics: {:?}",
            err.diagnostics
        );
    }

    #[test]
    fn reports_depth_exceeded_instead_of_silent_fallback() {
        let mut stage = empty_stage(StageKind::Compute);
        let ivec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let (img_sym, img_ty) = add_storage_image(
            &mut stage,
            "img_deep",
            ImageDim::D2,
            false,
            SampledKind::Float,
            ImageFormat::Rgba8,
            MemoryQual::default(),
        );
        let e_img = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(img_sym),
            img_ty,
            Span::new(1, 2),
        );
        let e_pos = add_expr_at(
            &mut stage,
            HirExprKind::ZeroValue,
            ivec2_ty,
            Span::new(1, 2),
        );
        let e_val = add_expr_at(&mut stage, HirExprKind::ZeroValue, vec4_ty, Span::new(1, 2));
        let mut cur = add_stmt_at(
            &mut stage,
            HirStmtKind::ImageStore {
                image: e_img,
                coord: e_pos,
                array_index: None,
                value: e_val,
            },
            Span::new(10, 20),
        );
        for _ in 0..520 {
            cur = add_stmt_at(&mut stage, HirStmtKind::Block(vec![cur]), Span::new(1, 2));
        }
        add_main(&mut stage, vec![cur], true);

        let (_, _, _, diags) = run_pass(
            vec![stage],
            &Environment::default(),
            &Limits::default(),
            None,
        );
        assert!(diags.has_errors());
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::ParseDepthExceeded),
            "expected ParseDepthExceeded, got {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn lowers_image_cube_param_load_store() {
        let src = r#"#version 450
layout(local_size_x = 1) in;
layout(rgba8) uniform imageCube cubeA;
layout(rgba8) uniform imageCube cubeB;
uniform bool pick;

void copy_cube(layout(rgba8) imageCube target, ivec3 p) {
    vec4 v = imageLoad(target, p);
    imageStore(target, p, v);
}

void main() {
    copy_cube(cubeA, ivec3(0, 0, 0));
    imageStore(pick ? cubeA : cubeB, ivec3(1, 2, 3), vec4(1.0));
}
"#;
        let (cs, reflection, diags) = lower_compute_hir_for_tests(src, &compute_env_for_tests());
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        assert_eq!(reflection.images.len(), 2);
        let refl_a = reflection
            .images
            .iter()
            .find(|i| i.name == "cubeA")
            .expect("missing cubeA reflection");
        assert_eq!(refl_a.dim, ImageDim::Cube);
        assert!(!refl_a.arrayed);
        assert_eq!(refl_a.access, StorageAccess::READ_WRITE);
        let refl_b = reflection
            .images
            .iter()
            .find(|i| i.name == "cubeB")
            .expect("missing cubeB reflection");
        assert_eq!(refl_b.dim, ImageDim::Cube);
        assert!(!refl_b.arrayed);
        assert_eq!(refl_b.access, StorageAccess::WRITE_ONLY);

        let orig_copy = cs
            .functions
            .iter()
            .find(|(_, f)| f.name == "copy_cube")
            .map(|(_, f)| f)
            .expect("expected original copy_cube");
        assert!(!orig_copy.reachable);

        let dispatch_fn = cs
            .functions
            .iter()
            .find(|(_, f)| f.name.starts_with("__img_store_dispatch"))
            .map(|(_, f)| f)
            .expect("expected __img_store_dispatch helper for conditional cube imageStore");
        let mut stack = dispatch_fn.body.clone();
        let mut split_store_count = 0usize;
        while let Some(sid) = stack.pop() {
            match &cs.stmts.get(sid).kind {
                HirStmtKind::ImageStore {
                    coord,
                    array_index: Some(face_idx),
                    ..
                } => {
                    assert_eq!(
                        *cs.types.get(cs.exprs.get(*coord).ty),
                        Type::Vector {
                            scalar: ScalarTy::I32,
                            size: VecSize::Two,
                        }
                    );
                    assert_eq!(
                        *cs.types.get(cs.exprs.get(*face_idx).ty),
                        Type::Scalar(ScalarTy::I32)
                    );
                    split_store_count += 1;
                }
                HirStmtKind::Block(inner) => stack.extend(inner.iter().copied()),
                HirStmtKind::If {
                    then_body,
                    else_body,
                    ..
                } => {
                    stack.extend(then_body.iter().copied());
                    stack.extend(else_body.iter().copied());
                }
                _ => {}
            }
        }
        assert_eq!(
            split_store_count, 2,
            "expected split ImageStore with face index in both dispatch branches"
        );
    }

    #[test]
    fn specializes_function_with_shadowed_locals_and_refreshes_image_type() {
        let mut stage = empty_stage(StageKind::Compute);
        let void_ty = stage.types.intern(Type::Void);
        let ivec2_ty = stage.types.vec(ScalarTy::I32, VecSize::Two);
        let vec4_ty = stage.types.vec(ScalarTy::F32, VecSize::Four);
        let formatless_ty = stage.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Unspecified,
            access: StorageAccess::READ_WRITE,
        });

        let (img_a, img_a_ty) = add_storage_image(
            &mut stage,
            "img_a",
            ImageDim::D2,
            false,
            SampledKind::Float,
            ImageFormat::Rgba16f,
            MemoryQual::default(),
        );
        let (img_b, img_b_ty) = add_storage_image(
            &mut stage,
            "img_b",
            ImageDim::D2,
            false,
            SampledKind::Float,
            ImageFormat::Rgba8,
            MemoryQual::default(),
        );

        let p_img = add_symbol(
            &mut stage,
            "target",
            formatless_ty,
            SymbolKind::Param { dir: ParamDir::In },
        );
        let outer_local = add_symbol(&mut stage, "acc", vec4_ty, SymbolKind::Local);
        let inner_local = add_symbol(&mut stage, "acc", vec4_ty, SymbolKind::Local);

        let e_img_load = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(p_img),
            formatless_ty,
            Span::new(1, 2),
        );
        let e_pos = add_expr_at(
            &mut stage,
            HirExprKind::ZeroValue,
            ivec2_ty,
            Span::new(2, 3),
        );
        let load_expr = add_expr_at(
            &mut stage,
            HirExprKind::LoadImage {
                image: e_img_load,
                coord: e_pos,
                array_index: None,
                sample: None,
                level: None,
                coord_capture: None,
            },
            vec4_ty,
            Span::new(1, 4),
        );
        let outer_decl = add_stmt_at(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: outer_local,
                init: Some(load_expr),
            },
            Span::new(1, 4),
        );

        let e_outer_ref = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(outer_local),
            vec4_ty,
            Span::new(5, 6),
        );
        let inner_decl = add_stmt_at(
            &mut stage,
            HirStmtKind::LocalDecl {
                symbol: inner_local,
                init: Some(e_outer_ref),
            },
            Span::new(5, 6),
        );
        let e_img_store = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(p_img),
            formatless_ty,
            Span::new(7, 8),
        );
        let e_inner_ref = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(inner_local),
            vec4_ty,
            Span::new(8, 9),
        );
        let store_stmt = add_stmt_at(
            &mut stage,
            HirStmtKind::ImageStore {
                image: e_img_store,
                coord: e_pos,
                array_index: None,
                value: e_inner_ref,
            },
            Span::new(7, 9),
        );
        let inner_block = add_stmt_at(
            &mut stage,
            HirStmtKind::Block(vec![inner_decl, store_stmt]),
            Span::new(5, 9),
        );
        let helper_id = add_fn(
            &mut stage,
            "shadow_copy",
            vec![(p_img, ParamDir::In)],
            void_ty,
            vec![outer_decl, inner_block],
            true,
        );

        let e_a = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(img_a),
            img_a_ty,
            Span::new(10, 11),
        );
        let call_a = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(helper_id),
                args: vec![e_a],
            },
            void_ty,
            Span::new(10, 12),
        );
        let e_b = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(img_b),
            img_b_ty,
            Span::new(13, 14),
        );
        let call_b = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(helper_id),
                args: vec![e_b],
            },
            void_ty,
            Span::new(13, 15),
        );
        let s_a = add_stmt_at(&mut stage, HirStmtKind::Expr(call_a), Span::new(10, 12));
        let s_b = add_stmt_at(&mut stage, HirStmtKind::Expr(call_b), Span::new(13, 15));
        let main_id = add_main(&mut stage, vec![s_a, s_b], true);

        let (program, _, _, diags) = run_pass(
            vec![stage],
            &Environment::default(),
            &Limits::default(),
            None,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let cs = program.stages.get(&StageKind::Compute).unwrap();
        let clones: Vec<_> = cs
            .functions
            .iter()
            .filter(|(fid, f)| *fid != main_id && f.reachable)
            .collect();
        assert_eq!(clones.len(), 2);

        let mut seen_locals = BTreeSet::new();
        for (_, func) in clones {
            let HirStmtKind::LocalDecl {
                symbol: cloned_outer,
                init: Some(cloned_load),
            } = cs.stmts.get(func.body[0]).kind
            else {
                panic!("expected outer LocalDecl");
            };
            assert_ne!(cloned_outer, outer_local);
            assert!(seen_locals.insert(cloned_outer));

            let HirExprKind::LoadImage {
                image: load_img_expr,
                ..
            } = cs.exprs.get(cloned_load).kind
            else {
                panic!("expected LoadImage");
            };
            let HirExprKind::Symbol(bound_sym) = cs.exprs.get(load_img_expr).kind else {
                panic!("expected bound image symbol");
            };
            assert_eq!(
                cs.exprs.get(load_img_expr).ty,
                cs.symbols.symbols.get(bound_sym).ty
            );
            assert_ne!(cs.exprs.get(load_img_expr).ty, formatless_ty);

            let HirStmtKind::Block(ref inner_stmts) = cs.stmts.get(func.body[1]).kind else {
                panic!("expected inner Block");
            };
            let HirStmtKind::LocalDecl {
                symbol: cloned_inner,
                init: Some(inner_init),
            } = cs.stmts.get(inner_stmts[0]).kind
            else {
                panic!("expected inner shadowed LocalDecl");
            };
            assert_ne!(cloned_inner, inner_local);
            assert_ne!(cloned_inner, cloned_outer);
            assert!(seen_locals.insert(cloned_inner));
            assert_eq!(
                cs.exprs.get(inner_init).kind,
                HirExprKind::Symbol(cloned_outer)
            );

            let HirStmtKind::ImageStore { value, .. } = cs.stmts.get(inner_stmts[1]).kind else {
                panic!("expected ImageStore");
            };
            assert_eq!(cs.exprs.get(value).kind, HirExprKind::Symbol(cloned_inner));
        }
    }

    #[test]
    fn rejects_unlowered_image_builtin_calls_as_internal_error() {
        let mut stage = empty_stage(StageKind::Compute);
        let void_ty = stage.types.intern(Type::Void);
        let ivec2_ty = stage.types.vec(ScalarTy::I32, VecSize::Two);
        let vec4_ty = stage.types.vec(ScalarTy::F32, VecSize::Four);
        let (img, img_ty) = add_storage_image(
            &mut stage,
            "img_unlowered",
            ImageDim::D2,
            false,
            SampledKind::Float,
            ImageFormat::Rgba8,
            MemoryQual::default(),
        );
        let e_img = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(img),
            img_ty,
            Span::new(1, 2),
        );
        let e_pos = add_expr_at(
            &mut stage,
            HirExprKind::ZeroValue,
            ivec2_ty,
            Span::new(2, 3),
        );
        let e_val = add_expr_at(&mut stage, HirExprKind::ZeroValue, vec4_ty, Span::new(3, 4));
        let e_load = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::ImageLoad),
                args: vec![e_img, e_pos],
            },
            vec4_ty,
            Span::new(1, 4),
        );
        let e_store = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::ImageStore),
                args: vec![e_img, e_pos, e_val],
            },
            void_ty,
            Span::new(10, 20),
        );
        let s_load = add_stmt_at(&mut stage, HirStmtKind::Expr(e_load), Span::new(1, 4));
        let s_store = add_stmt_at(&mut stage, HirStmtKind::Expr(e_store), Span::new(10, 20));
        add_main(&mut stage, vec![s_load, s_store], true);

        let (_, _, _, diags) = run_pass(
            vec![stage],
            &Environment::default(),
            &Limits::default(),
            None,
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::InternalError && d.span == Some(Span::new(1, 4))),
            "expected InternalError for unlowered ImageLoad call, got {:?}",
            diags.as_slice()
        );
        assert!(
            diags.as_slice().iter().any(|d| {
                d.code == DiagCode::InternalError
                    && d.span == Some(Span::new(10, 20))
                    && d.message == "unlowered imageStore reached image parameter lowering"
            }),
            "expected InternalError for unlowered ImageStore call, got {:?}",
            diags.as_slice()
        );
    }
}
