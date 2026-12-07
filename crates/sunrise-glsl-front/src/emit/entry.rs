use std::collections::BTreeSet;
use std::error::Error as _;
use std::ops::ControlFlow;

use crate::diag::{DiagCode, DiagNote, Diagnostic, DiagnosticBag, Severity};
use crate::emit::expr::FuncEmitter;
use crate::emit::stmt::emit_function_body_with_diags;
use crate::emit::types::{ModuleContext, naga_type_layout};
use crate::hir::{
    DepthLayout, EntryBinding, EntryIoSlot, HirExprId, HirExprKind, HirFuncId, HirFunction,
    StageEntryInterface, TypedStage,
};
use crate::hir_walk::{
    FunctionDfsEvent, HirVisitor, VisitControl, collect_callees_with_opts, visit_expr, visit_stmts,
    walk_function_graph_dfs,
};
use crate::limits::Limits;
use crate::result::StageModule;
use crate::sema::layout::align_up_u32;
use crate::span::Span;
use crate::stage::StageKind;
use crate::sym::{BuiltinVar, SymbolKind};
use crate::types::{ArraySize, Interpolation, Sampling, ScalarTy, Type};

const MAX_OPAQUE_TYPE_DEPTH: usize = 256;

pub(crate) fn emit_stage_module(
    stage: &TypedStage,
    entry: &StageEntryInterface,
    capabilities: naga::valid::Capabilities,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> Option<StageModule> {
    let mut stage_has_prior_error = false;
    for diag in &stage.diagnostics {
        if diag.severity == Severity::Error {
            stage_has_prior_error = true;
        }
        if !diags.as_slice().contains(diag) {
            diags.push(diag.clone());
        }
    }
    if stage_has_prior_error {
        return None;
    }

    let Some(naga_stage) = map_shader_stage(stage.stage) else {
        diags.stage_error(
            stage,
            DiagCode::UnsupportedStage,
            None,
            format!(
                "stage {:?} cannot be emitted directly to Naga IR",
                stage.stage
            ),
        );
        return None;
    };

    let Some(entry_fn_id) = stage.entry else {
        diags.stage_error(
            stage,
            DiagCode::MissingEntryPoint,
            None,
            format!("missing entry point for stage {:?}", stage.stage),
        );
        return None;
    };

    if entry_fn_id.index() >= stage.functions.len() {
        diags.stage_error(
            stage,
            DiagCode::InternalError,
            None,
            "entry function handle out of bounds",
        );
        return None;
    }

    let entry_fn = stage.functions.get(entry_fn_id);
    if !entry_fn.params.is_empty()
        || entry_fn.ret_ty.index() >= stage.types.len()
        || !matches!(stage.types.get(entry_fn.ret_ty), Type::Void)
    {
        diags.stage_error(
            stage,
            DiagCode::InternalError,
            Some(entry_fn.span),
            "entry function must take no parameters and return void",
        );
        return None;
    }

    // GLSL stage entry points are always named "main" when StageEntryInterface leaves it empty.
    let entry_name = if entry.entry_name.is_empty() {
        "main".to_owned()
    } else {
        entry.entry_name.clone()
    };

    let early_depth_test =
        compute_early_depth_test(naga_stage, stage, entry, entry_fn.span, diags)?;
    let workgroup_size = compute_workgroup_size(naga_stage, stage, entry, entry_fn.span, diags)?;

    let mut mod_ctx = ModuleContext::new();
    let mut stage_had_error = false;
    mod_ctx.emit_globals(stage, entry);
    drain_emit_diagnostics(
        std::mem::take(&mut mod_ctx.diagnostics),
        diags,
        &mut stage_had_error,
    );
    verify_entry_slot_globals(&mod_ctx, stage, entry, diags)?;

    let func_order = topo_sort_functions(stage, entry_fn_id, diags)?;
    verify_no_unlowered_subgroup_masks(stage, &func_order, diags)?;

    for fid in func_order {
        let hir_fn = stage.functions.get(fid);
        validate_hir_function_signature(stage, hir_fn, diags)?;
        let mut func_diags = DiagnosticBag::new(usize::MAX);
        let mut naga_fn =
            emit_function_body_with_diags(&mut mod_ctx, stage, hir_fn, limits, &mut func_diags);
        drain_emit_diagnostics(func_diags.into_vec(), diags, &mut stage_had_error);
        drain_emit_diagnostics(
            std::mem::take(&mut mod_ctx.diagnostics),
            diags,
            &mut stage_had_error,
        );
        // Disambiguate helper `main` from the entry point wrapper of the same name.
        if fid == entry_fn_id && naga_fn.name.as_deref() == Some(entry_name.as_str()) {
            naga_fn.name = Some(format!("{entry_name}_body"));
        }
        let handle = mod_ctx
            .module
            .functions
            .append(naga_fn, ModuleContext::naga_span(hir_fn.span));
        mod_ctx.func_map.insert(fid, handle);
    }

    let Some(&main_fn_handle) = mod_ctx.func_map.get(&entry_fn_id) else {
        diags.stage_error(
            stage,
            DiagCode::InternalError,
            Some(entry_fn.span),
            "entry function was not emitted",
        );
        return None;
    };

    let entry_span = ModuleContext::naga_span(entry_fn.span);
    let ep_func = build_entry_function(
        &mut mod_ctx,
        stage,
        entry,
        naga_stage,
        &entry_name,
        main_fn_handle,
        entry_span,
        capabilities,
        limits,
        diags,
        &mut stage_had_error,
    )?;

    drain_emit_diagnostics(
        std::mem::take(&mut mod_ctx.diagnostics),
        diags,
        &mut stage_had_error,
    );

    if stage_had_error {
        return None;
    }

    mod_ctx.module.entry_points.push(naga::EntryPoint {
        name: entry_name.clone(),
        stage: naga_stage,
        early_depth_test,
        workgroup_size,
        workgroup_size_overrides: None,
        function: ep_func,
        mesh_info: None,
        task_payload: None,
        incoming_ray_payload: None,
    });

    // WARN(spec-reading): validates emitted Naga module with ValidationFlags::all() against only the caller-supplied capabilities bitmask, no rule found
    let mut validator =
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), capabilities);
    match validator.validate(&mod_ctx.module) {
        Ok(info) => Some(StageModule {
            stage: stage.stage,
            module: mod_ctx.module,
            info,
            entry_point: entry_name,
        }),
        Err(err) => {
            diags.push(map_validation_error(
                &err,
                &mod_ctx.module,
                stage,
                entry_fn.span,
            ));
            None
        }
    }
}

fn drain_emit_diagnostics(
    emitted: Vec<Diagnostic>,
    diags: &mut DiagnosticBag,
    stage_had_error: &mut bool,
) {
    for diag in emitted {
        if diag.severity == Severity::Error {
            *stage_had_error = true;
        }
        diags.push(diag);
    }
}

fn validate_hir_function_signature(
    stage: &TypedStage,
    hir_fn: &HirFunction,
    diags: &mut DiagnosticBag,
) -> Option<()> {
    if hir_fn.ret_ty.index() >= stage.types.len() {
        diags.stage_error(
            stage,
            DiagCode::InternalError,
            Some(hir_fn.span),
            format!(
                "function '{}' has out-of-bounds return type handle",
                hir_fn.name
            ),
        );
        return None;
    }
    if stage.types.is_opaque(hir_fn.ret_ty, MAX_OPAQUE_TYPE_DEPTH) {
        diags.stage_error(
            stage,
            DiagCode::InternalError,
            Some(hir_fn.span),
            format!(
                "function '{}' has non-constructible return type",
                hir_fn.name
            ),
        );
        return None;
    }
    for (idx, &param_sym_id) in hir_fn.params.iter().enumerate() {
        if param_sym_id.index() >= stage.symbols.symbols.len() {
            diags.stage_error(
                stage,
                DiagCode::InternalError,
                Some(hir_fn.span),
                format!(
                    "function '{}' parameter {idx} references out-of-bounds symbol",
                    hir_fn.name
                ),
            );
            return None;
        }
        let sym = stage.symbols.symbols.get(param_sym_id);
        if sym.ty.index() >= stage.types.len() {
            diags.stage_error(
                stage,
                DiagCode::InternalError,
                Some(sym.span),
                format!(
                    "function '{}' parameter '{}' has out-of-bounds type handle",
                    hir_fn.name, sym.name
                ),
            );
            return None;
        }
        if u32::try_from(idx).is_err() {
            diags.stage_error(
                stage,
                DiagCode::InternalError,
                Some(sym.span),
                format!(
                    "function '{}' parameter count exceeds u32::MAX",
                    hir_fn.name
                ),
            );
            return None;
        }
    }
    Some(())
}

fn map_shader_stage(stage: StageKind) -> Option<naga::ShaderStage> {
    match stage {
        StageKind::Vertex => Some(naga::ShaderStage::Vertex),
        StageKind::Fragment => Some(naga::ShaderStage::Fragment),
        StageKind::Compute => Some(naga::ShaderStage::Compute),
        StageKind::Geometry | StageKind::TessControl | StageKind::TessEvaluation => None,
    }
}

fn compute_early_depth_test(
    naga_stage: naga::ShaderStage,
    stage: &TypedStage,
    entry: &StageEntryInterface,
    entry_span: Span,
    diags: &mut DiagnosticBag,
) -> Option<Option<naga::EarlyDepthTest>> {
    let depth_layout = entry.depth_layout.or(stage.depth_layout);
    if naga_stage != naga::ShaderStage::Fragment {
        if entry.early_depth_test || stage.early_fragment_tests || depth_layout.is_some() {
            diags.stage_error(
                stage,
                DiagCode::InvalidLayoutQualifier,
                Some(entry_span),
                "early_fragment_tests and depth layout qualifiers are only valid in fragment stages",
            );
            return None;
        }
        // Naga forbids early_depth_test on non-fragment stages.
        return Some(None);
    }
    // WARN(spec-reading): prioritizes early_fragment_tests (Naga Force) over conservative depth layout (Naga Allow) and maps depth_any to None, GLSL 4.60 §4.4.1.3
    if entry.early_depth_test || stage.early_fragment_tests {
        return Some(Some(naga::EarlyDepthTest::Force));
    }
    Some(match depth_layout {
        Some(DepthLayout::Greater) => Some(naga::EarlyDepthTest::Allow {
            conservative: naga::ConservativeDepth::GreaterEqual,
        }),
        Some(DepthLayout::Less) => Some(naga::EarlyDepthTest::Allow {
            conservative: naga::ConservativeDepth::LessEqual,
        }),
        Some(DepthLayout::Unchanged) => Some(naga::EarlyDepthTest::Allow {
            conservative: naga::ConservativeDepth::Unchanged,
        }),
        // GLSL 4.60 §4.4.1.3: `depth_any` has identical semantics to no conservative depth qualifier.
        Some(DepthLayout::Any) | None => None,
    })
}

fn compute_workgroup_size(
    naga_stage: naga::ShaderStage,
    stage: &TypedStage,
    entry: &StageEntryInterface,
    entry_span: Span,
    diags: &mut DiagnosticBag,
) -> Option<[u32; 3]> {
    if naga_stage != naga::ShaderStage::Compute {
        // Naga requires `[0, 0, 0]` on every non-compute entry point.
        return Some([0, 0, 0]);
    }
    // WARN(spec-reading): compute stage requires non-zero workgroup dimensions from entry or compute_layout instead of defaulting omitted axes to 1, GLSL 4.60 §4.4.1.4
    let ws = if entry.workgroup_size != [0, 0, 0] {
        entry.workgroup_size
    } else if let Some(layout) = stage.compute_layout {
        layout.local_size
    } else {
        diags.stage_error(
            stage,
            DiagCode::InvalidLayoutQualifier,
            Some(entry_span),
            "compute stage is missing local_size workgroup dimensions",
        );
        return None;
    };
    if ws.contains(&0) {
        diags.stage_error(
            stage,
            DiagCode::InvalidLayoutQualifier,
            Some(entry_span),
            format!("compute stage workgroup size {ws:?} must have all non-zero dimensions"),
        );
        return None;
    }
    Some(ws)
}

fn verify_entry_slot_globals(
    mod_ctx: &ModuleContext,
    stage: &TypedStage,
    entry: &StageEntryInterface,
    diags: &mut DiagnosticBag,
) -> Option<()> {
    for slot in entry.inputs.iter().chain(entry.outputs.iter()) {
        if slot.symbol.index() >= stage.symbols.symbols.len()
            || slot.ty.index() >= stage.types.len()
        {
            diags.stage_error(
                stage,
                DiagCode::InternalError,
                None,
                format!(
                    "entry slot '{}' references invalid symbol or type",
                    slot.name
                ),
            );
            return None;
        }
        let sym = stage.symbols.symbols.get(slot.symbol);
        if sym.ty.index() >= stage.types.len() {
            diags.stage_error(
                stage,
                DiagCode::InternalError,
                Some(sym.span),
                format!("entry slot '{}' symbol has invalid type", slot.name),
            );
            return None;
        }
        if !mod_ctx.global_map.contains_key(&slot.symbol) {
            diags.stage_error(
                stage,
                DiagCode::InternalError,
                Some(sym.span),
                format!(
                    "entry I/O slot '{}' (symbol '{}') has no emitted backing global",
                    slot.name, sym.name
                ),
            );
            return None;
        }
    }
    Some(())
}

fn topo_sort_functions(
    stage: &TypedStage,
    entry_fn_id: HirFuncId,
    diags: &mut DiagnosticBag,
) -> Option<Vec<HirFuncId>> {
    let mut callees: Vec<Vec<HirFuncId>> = Vec::with_capacity(stage.functions.len());
    for (_, hir_fn) in stage.functions.iter() {
        let set = match collect_callees_with_opts(stage, &hir_fn.body, &[]) {
            Ok(set) => set,
            Err(err) => {
                err.report_for_stage(stage, None, Some(hir_fn.span), diags);
                return None;
            }
        };
        callees.push(set.into_iter().collect());
    }

    let mut init_roots = BTreeSet::new();
    for &(sym_id, init_expr) in &stage.global_inits {
        let context_span = (sym_id.index() < stage.symbols.symbols.len())
            .then(|| stage.symbols.symbols.get(sym_id).span);
        match collect_callees_with_opts(stage, &[], &[init_expr]) {
            Ok(found) => init_roots.extend(found),
            Err(err) => {
                err.report_for_stage(stage, None, context_span, diags);
                return None;
            }
        }
    }

    // WARN(spec-reading): emits only functions reachable from global_inits, entry_fn_id, and reachable flags in callee-before-caller order and rejects cycles, GLSL 4.60 §6.1.1
    let mut roots: Vec<HirFuncId> = Vec::new();
    roots.extend(init_roots);
    roots.push(entry_fn_id);
    for (fid, hir_fn) in stage.functions.iter() {
        if hir_fn.reachable {
            roots.push(fid);
        }
    }

    let mut order = Vec::new();
    let walk = walk_function_graph_dfs(
        stage.functions.len(),
        roots,
        |fid| callees[fid.index()].as_slice(),
        |callee| callee,
        |event| {
            match event {
                FunctionDfsEvent::InvalidRoot { root } => {
                    diags.stage_error(
                        stage,
                        DiagCode::InternalError,
                        None,
                        format!("root function handle {} is out of bounds", root.raw()),
                    );
                }
                FunctionDfsEvent::InvalidEdge { caller, edge } => {
                    let caller = stage.functions.get(caller);
                    diags.stage_error(
                        stage,
                        DiagCode::InternalError,
                        Some(caller.span),
                        format!(
                            "function '{}' calls out-of-bounds function handle {}",
                            caller.name,
                            edge.raw()
                        ),
                    );
                }
                FunctionDfsEvent::BackEdge { edge, .. } => {
                    let callee = stage.functions.get(edge);
                    diags.stage_error(
                        stage,
                        DiagCode::RecursionForbidden,
                        Some(callee.span),
                        format!(
                            "recursive call involving function '{}' is not allowed",
                            callee.name
                        ),
                    );
                }
                FunctionDfsEvent::Finished { function } => {
                    order.push(function);
                    return ControlFlow::Continue(());
                }
            }
            ControlFlow::Break(())
        },
    );
    walk.is_continue().then_some(order)
}

fn build_entry_function(
    mod_ctx: &mut ModuleContext,
    stage: &TypedStage,
    entry: &StageEntryInterface,
    naga_stage: naga::ShaderStage,
    entry_name: &str,
    main_fn_handle: naga::Handle<naga::Function>,
    entry_span: naga::Span,
    capabilities: naga::valid::Capabilities,
    limits: &Limits,
    diags: &mut DiagnosticBag,
    stage_had_error: &mut bool,
) -> Option<naga::Function> {
    let mut emitter = FuncEmitter::new(mod_ctx, stage, Some(entry_name.to_owned()), limits);
    let result = build_entry_function_inner(
        &mut emitter,
        stage,
        entry,
        naga_stage,
        main_fn_handle,
        entry_span,
        capabilities,
        diags,
    );
    drain_emit_diagnostics(
        std::mem::take(&mut emitter.diagnostics),
        diags,
        stage_had_error,
    );
    drain_emit_diagnostics(
        std::mem::take(&mut emitter.mod_ctx.diagnostics),
        diags,
        stage_had_error,
    );
    let body = match result {
        Some(body) => body,
        None => {
            *stage_had_error = true;
            return None;
        }
    };
    let mut ep_func = emitter.func;
    ep_func.body = body;
    Some(ep_func)
}

fn build_entry_function_inner(
    emitter: &mut FuncEmitter<'_>,
    stage: &TypedStage,
    entry: &StageEntryInterface,
    naga_stage: naga::ShaderStage,
    main_fn_handle: naga::Handle<naga::Function>,
    entry_span: naga::Span,
    capabilities: naga::valid::Capabilities,
    diags: &mut DiagnosticBag,
) -> Option<naga::Block> {
    let mut body = naga::Block::new();

    // WARN(spec-reading): lowers each stage input to an individual Naga entry-point argument stored into its Private global before global_inits and main, GLSL 4.60 §4.3.4
    for slot in &entry.inputs {
        let sym = stage.symbols.symbols.get(slot.symbol);
        let slot_naga_span = ModuleContext::naga_span(sym.span);
        let (naga_binding, arg_ty) = resolve_entry_slot(
            slot,
            naga_stage,
            false,
            false,
            sym.invariant,
            sym.span,
            capabilities,
            emitter.mod_ctx,
            stage,
            diags,
        )?;
        let Ok(arg_idx) = u32::try_from(emitter.func.arguments.len()) else {
            diags.stage_error(
                stage,
                DiagCode::InterfaceLimitExceeded,
                Some(sym.span),
                "entry point argument count exceeds u32::MAX",
            );
            return None;
        };
        emitter.func.arguments.push(naga::FunctionArgument {
            name: Some(slot.name.clone()),
            ty: arg_ty,
            binding: Some(naga_binding),
        });

        let Some(&global_handle) = emitter.mod_ctx.global_map.get(&slot.symbol) else {
            diags.stage_error(
                stage,
                DiagCode::InternalError,
                Some(sym.span),
                format!("missing backing global for input '{}'", slot.name),
            );
            return None;
        };

        let arg_expr = emitter
            .func
            .expressions
            .append(naga::Expression::FunctionArgument(arg_idx), slot_naga_span);
        let global_ptr = emitter.func.expressions.append(
            naga::Expression::GlobalVariable(global_handle),
            slot_naga_span,
        );
        let global_ty = emitter.mod_ctx.module.global_variables[global_handle].ty;

        store_entry_input(
            emitter,
            &mut body,
            &slot.name,
            sym.span,
            arg_expr,
            arg_ty,
            global_ptr,
            global_ty,
            slot_naga_span,
            diags,
        )?;
    }

    for &(sym_id, init_expr_id) in &stage.global_inits {
        if sym_id.index() >= stage.symbols.symbols.len() {
            diags.stage_error(
                stage,
                DiagCode::InternalError,
                None,
                format!(
                    "global initializer references out-of-bounds symbol {}",
                    sym_id.raw()
                ),
            );
            return None;
        }
        let sym = stage.symbols.symbols.get(sym_id);
        let Some(&global_handle) = emitter.mod_ctx.global_map.get(&sym_id) else {
            diags.stage_error(
                stage,
                DiagCode::InternalError,
                Some(sym.span),
                format!(
                    "global initializer for '{}' has no emitted backing global",
                    sym.name
                ),
            );
            return None;
        };
        if init_expr_id.index() >= stage.exprs.len() {
            diags.stage_error(
                stage,
                DiagCode::InternalError,
                Some(sym.span),
                format!(
                    "global initializer for '{}' has out-of-bounds expression handle {}",
                    sym.name,
                    init_expr_id.raw()
                ),
            );
            return None;
        }
        let init_span = ModuleContext::naga_span(stage.exprs.get(init_expr_id).span);
        let val = emitter.emit_rvalue(init_expr_id, &mut body);
        emitter.flush_emit(&mut body);
        let ptr = emitter
            .func
            .expressions
            .append(naga::Expression::GlobalVariable(global_handle), init_span);
        body.push(
            naga::Statement::Store {
                pointer: ptr,
                value: val,
            },
            init_span,
        );
    }

    emitter.flush_emit(&mut body);
    body.push(
        naga::Statement::Call {
            function: main_fn_handle,
            arguments: Vec::new(),
            result: None,
        },
        entry_span,
    );

    // WARN(spec-reading): packs all stage outputs in slot order into one anonymous Naga return struct with naturally aligned offsets and trailing padding, no rule found
    if entry.outputs.is_empty() {
        emitter.func.result = None;
        body.push(naga::Statement::Return { value: None }, entry_span);
    } else {
        let has_dual_source = entry.outputs.iter().any(|slot| {
            matches!(
                slot.binding,
                EntryBinding::Location {
                    second_blend_source: true,
                    ..
                }
            )
        });

        let mut members = Vec::with_capacity(entry.outputs.len());
        let mut components = Vec::with_capacity(entry.outputs.len());
        let mut struct_span: u32 = 0;
        let mut max_align: u32 = 1;

        for slot in &entry.outputs {
            let sym = stage.symbols.symbols.get(slot.symbol);
            let slot_naga_span = ModuleContext::naga_span(sym.span);
            let (naga_binding, member_ty) = resolve_entry_slot(
                slot,
                naga_stage,
                true,
                has_dual_source,
                sym.invariant,
                sym.span,
                capabilities,
                emitter.mod_ctx,
                stage,
                diags,
            )?;

            let Some(&global_handle) = emitter.mod_ctx.global_map.get(&slot.symbol) else {
                diags.stage_error(
                    stage,
                    DiagCode::InternalError,
                    Some(sym.span),
                    format!("missing backing global for output '{}'", slot.name),
                );
                return None;
            };

            if !is_layoutable_entry_output_type(&emitter.mod_ctx.module.types, member_ty) {
                diags.stage_error(
                    stage,
                    DiagCode::InternalError,
                    Some(sym.span),
                    format!(
                        "entry output '{}' has non-layoutable Naga type {:?}",
                        slot.name, emitter.mod_ctx.module.types[member_ty].inner
                    ),
                );
                return None;
            }
            let member_size = emitter.mod_ctx.module.types[member_ty]
                .inner
                .try_size(emitter.mod_ctx.module.to_ctx());
            let (_, member_align) = naga_type_layout(&emitter.mod_ctx.module, member_ty);
            let offset = align_up_u32(struct_span, member_align);
            let next_span = offset.and_then(|off| member_size.and_then(|sz| off.checked_add(sz)));
            let (Some(offset), Some(next_span)) = (offset, next_span) else {
                diags.stage_error(
                    stage,
                    DiagCode::TypeTooLarge,
                    Some(sym.span),
                    "entry output struct size overflow",
                );
                return None;
            };
            struct_span = next_span;
            max_align = max_align.max(member_align);

            members.push(naga::StructMember {
                name: Some(slot.name.clone()),
                ty: member_ty,
                binding: Some(naga_binding),
                offset,
            });

            let global_ptr = emitter.func.expressions.append(
                naga::Expression::GlobalVariable(global_handle),
                slot_naga_span,
            );
            let global_ty = emitter.mod_ctx.module.global_variables[global_handle].ty;

            let loaded = load_entry_output(
                emitter,
                &mut body,
                &slot.name,
                sym.span,
                global_ptr,
                global_ty,
                member_ty,
                slot_naga_span,
                diags,
            )?;
            components.push(loaded);
        }

        let Some(final_span) = align_up_u32(struct_span, max_align) else {
            diags.stage_error(
                stage,
                DiagCode::TypeTooLarge,
                None,
                "entry output struct span overflow",
            );
            return None;
        };

        let out_struct_ty = emitter.mod_ctx.module.types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Struct {
                    members,
                    span: final_span,
                },
            },
            entry_span,
        );

        let emit_start = emitter.func.expressions.len();
        let compose = emitter.func.expressions.append(
            naga::Expression::Compose {
                ty: out_struct_ty,
                components,
            },
            entry_span,
        );
        body.push(
            naga::Statement::Emit(emitter.func.expressions.range_from(emit_start)),
            entry_span,
        );

        emitter.func.result = Some(naga::FunctionResult {
            ty: out_struct_ty,
            binding: None,
        });
        body.push(
            naga::Statement::Return {
                value: Some(compose),
            },
            entry_span,
        );
    }

    Some(body)
}

fn resolve_entry_slot(
    slot: &EntryIoSlot,
    naga_stage: naga::ShaderStage,
    is_output: bool,
    has_dual_source: bool,
    invariant: bool,
    span: Span,
    capabilities: naga::valid::Capabilities,
    mod_ctx: &mut ModuleContext,
    stage: &TypedStage,
    diags: &mut DiagnosticBag,
) -> Option<(naga::Binding, naga::Handle<naga::Type>)> {
    match slot.binding {
        EntryBinding::BuiltIn(bv) => {
            let Some(naga_bi) = map_builtin(bv, invariant) else {
                let message = if bv.is_subgroup_mask() {
                    format!(
                        "built-in variable '{}' ({bv:?}) has no Naga built-in mapping and must be lowered via gl_SubgroupInvocationID",
                        slot.name
                    )
                } else {
                    format!(
                        "built-in variable '{}' ({bv:?}) has no direct Naga entry binding",
                        slot.name
                    )
                };
                diags.stage_error(stage, DiagCode::UnsupportedFeature, Some(span), message);
                return None;
            };
            if let Some(message) =
                unsupported_builtin_slot(naga_bi, slot, stage, is_output, capabilities)
            {
                diags.stage_error(stage, DiagCode::UnsupportedFeature, Some(span), message);
                return None;
            }
            let emitted_ty = mod_ctx.emit_type(slot.ty, &stage.types);
            // WARN(spec-reading): converts GLSL int and length-1 int/uint array index/sample-mask built-ins to u32 on the Naga entry interface via numeric As casts, GLSL 4.60 §7.1
            let needs_u32_interface = matches!(
                naga_bi,
                naga::BuiltIn::VertexIndex
                    | naga::BuiltIn::InstanceIndex
                    | naga::BuiltIn::BaseVertex
                    | naga::BuiltIn::BaseInstance
                    | naga::BuiltIn::DrawIndex
                    | naga::BuiltIn::PrimitiveIndex
                    | naga::BuiltIn::SampleIndex
                    | naga::BuiltIn::SampleMask
            );
            let interface_ty = if needs_u32_interface
                && is_signed_or_single_int_array(emitted_ty, &mod_ctx.module.types)
            {
                mod_ctx.insert_scalar_type(ScalarTy::U32)
            } else {
                emitted_ty
            };
            Some((naga::Binding::BuiltIn(naga_bi), interface_ty))
        }
        EntryBinding::Location {
            location,
            interp,
            sampling,
            second_blend_source,
        } => {
            let emitted_ty = mod_ctx.emit_type(slot.ty, &stage.types);
            let ty_inner = &mod_ctx.module.types[emitted_ty].inner;
            let binding = convert_location_binding(
                location,
                interp,
                sampling,
                second_blend_source,
                has_dual_source,
                naga_stage,
                is_output,
                ty_inner,
            );
            Some((binding, emitted_ty))
        }
    }
}

fn unsupported_builtin_slot(
    builtin: naga::BuiltIn,
    slot: &EntryIoSlot,
    stage: &TypedStage,
    is_output: bool,
    capabilities: naga::valid::Capabilities,
) -> Option<String> {
    use naga::valid::Capabilities;

    let name = &slot.name;
    match builtin {
        naga::BuiltIn::ClipDistances | naga::BuiltIn::CullDistance => {
            if stage.stage == StageKind::Fragment && !is_output {
                return Some(format!(
                    "fragment input {name} is unsupported on this target"
                ));
            }
            if stage.stage != StageKind::Vertex || !is_output {
                return Some(format!(
                    "{name} is supported only as a vertex output on this target"
                ));
            }
            let required = if builtin == naga::BuiltIn::ClipDistances {
                Capabilities::CLIP_DISTANCES
            } else {
                Capabilities::CULL_DISTANCE
            };
            if !capabilities.contains(required) {
                return Some(format!(
                    "{name} requires target support for clip/cull distances"
                ));
            }
            match *stage.types.get(slot.ty) {
                Type::Array {
                    elem,
                    size: ArraySize::Constant(length),
                    ..
                } if length > 0 && *stage.types.get(elem) == Type::Scalar(ScalarTy::F32) => {
                    (length > 8).then(|| {
                        format!("{name} has {length} elements, but this target supports at most 8")
                    })
                }
                _ => Some(format!(
                    "{name} requires a fixed-size float array on this target"
                )),
            }
        }
        naga::BuiltIn::SampleMask => {
            let backing_ty = stage.symbols.symbols.get(slot.symbol).ty;
            [slot.ty, backing_ty].into_iter().find_map(|ty| {
                if let Type::Array { size: ArraySize::Constant(words), .. } = *stage.types.get(ty)
                    && words > 1
                {
                    Some(format!("{name} requires a {words}-word sample mask, but the target supports one word"))
                } else {
                    None
                }
            })
        }
        _ => None,
    }
}

fn is_signed_or_single_int_array(
    ty: naga::Handle<naga::Type>,
    types: &naga::UniqueArena<naga::Type>,
) -> bool {
    match types[ty].inner {
        naga::TypeInner::Scalar(naga::Scalar::I32) => true,
        naga::TypeInner::Array {
            base,
            size: naga::ArraySize::Constant(n),
            ..
        } if n.get() == 1 => matches!(
            types[base].inner,
            naga::TypeInner::Scalar(naga::Scalar::I32 | naga::Scalar::U32)
        ),
        _ => false,
    }
}

fn verify_no_unlowered_subgroup_masks(
    stage: &TypedStage,
    func_order: &[HirFuncId],
    diags: &mut DiagnosticBag,
) -> Option<()> {
    struct MaskFinder {
        found: Option<(String, BuiltinVar, Option<Span>)>,
    }

    impl HirVisitor for MaskFinder {
        fn visit_expr(&mut self, stage: &TypedStage, id: HirExprId) -> VisitControl {
            let expr = stage.exprs.get(id);
            if let HirExprKind::Symbol(sym_id) = expr.kind
                && sym_id.index() < stage.symbols.symbols.len()
            {
                let sym = stage.symbols.symbols.get(sym_id);
                if let SymbolKind::Builtin(bv) = sym.kind
                    && bv.is_subgroup_mask()
                {
                    let span = (!expr.span.is_synthetic())
                        .then_some(expr.span)
                        .or_else(|| (!sym.span.is_synthetic()).then_some(sym.span));
                    self.found = Some((sym.name.clone(), bv, span));
                    return VisitControl::Stop;
                }
            }
            VisitControl::Continue
        }
    }

    let mut finder = MaskFinder { found: None };
    for &fid in func_order {
        let hir_fn = stage.functions.get(fid);
        if let Err(err) = visit_stmts(stage, &hir_fn.body, &mut finder) {
            err.report_for_stage(stage, None, Some(hir_fn.span), diags);
            return None;
        }
        if finder.found.is_some() {
            break;
        }
    }
    if finder.found.is_none() {
        for &(sym_id, init_expr) in &stage.global_inits {
            let context_span = (sym_id.index() < stage.symbols.symbols.len())
                .then(|| stage.symbols.symbols.get(sym_id).span);
            if let Err(err) = visit_expr(stage, init_expr, &mut finder) {
                err.report_for_stage(stage, None, context_span, diags);
                return None;
            }
            if finder.found.is_some() {
                break;
            }
        }
    }

    if let Some((name, bv, span)) = finder.found {
        diags.stage_error(
            stage,
            DiagCode::UnsupportedFeature,
            span,
            format!("unlowered subgroup mask built-in '{name}' ({bv:?}) reached Naga emit"),
        );
        return None;
    }

    Some(())
}

// WARN(spec-reading): maps gl_VertexID/gl_VertexIndex and gl_InstanceID/gl_InstanceIndex to Naga VertexIndex/InstanceIndex, gl_FragCoord to Position{invariant:false}, and rejects unlowered Subgroup*Mask and compat/GS/TS built-ins, GLSL 4.60 §7.1
fn map_builtin(bv: BuiltinVar, invariant: bool) -> Option<naga::BuiltIn> {
    Some(match bv {
        BuiltinVar::VertexId | BuiltinVar::VertexIndex => naga::BuiltIn::VertexIndex,
        BuiltinVar::InstanceId | BuiltinVar::InstanceIndex => naga::BuiltIn::InstanceIndex,
        BuiltinVar::DrawId => naga::BuiltIn::DrawIndex,
        BuiltinVar::BaseVertex => naga::BuiltIn::BaseVertex,
        BuiltinVar::BaseInstance => naga::BuiltIn::BaseInstance,
        BuiltinVar::Position => naga::BuiltIn::Position { invariant },
        BuiltinVar::PointSize => naga::BuiltIn::PointSize,
        BuiltinVar::ClipDistance => naga::BuiltIn::ClipDistances,
        BuiltinVar::CullDistance => naga::BuiltIn::CullDistance,
        BuiltinVar::FragCoord => naga::BuiltIn::Position { invariant: false },
        BuiltinVar::FrontFacing => naga::BuiltIn::FrontFacing,
        BuiltinVar::PointCoord => naga::BuiltIn::PointCoord,
        BuiltinVar::PrimitiveId | BuiltinVar::PrimitiveIdIn => naga::BuiltIn::PrimitiveIndex,
        BuiltinVar::SampleId => naga::BuiltIn::SampleIndex,
        BuiltinVar::SampleMaskIn | BuiltinVar::SampleMask => naga::BuiltIn::SampleMask,
        BuiltinVar::FragDepth => naga::BuiltIn::FragDepth,
        BuiltinVar::NumWorkGroups => naga::BuiltIn::NumWorkGroups,
        BuiltinVar::WorkGroupSize => naga::BuiltIn::WorkGroupSize,
        BuiltinVar::WorkGroupId => naga::BuiltIn::WorkGroupId,
        BuiltinVar::LocalInvocationId => naga::BuiltIn::LocalInvocationId,
        BuiltinVar::GlobalInvocationId => naga::BuiltIn::GlobalInvocationId,
        BuiltinVar::LocalInvocationIndex => naga::BuiltIn::LocalInvocationIndex,
        BuiltinVar::NumSubgroups => naga::BuiltIn::NumSubgroups,
        BuiltinVar::SubgroupId => naga::BuiltIn::SubgroupId,
        BuiltinVar::SubgroupSize => naga::BuiltIn::SubgroupSize,
        BuiltinVar::SubgroupInvocationId => naga::BuiltIn::SubgroupInvocationId,
        // Naga has no built-in variants for subgroup masks; stage_wrapper lowers them from SubgroupInvocationId.
        BuiltinVar::SubgroupEqMask
        | BuiltinVar::SubgroupGeMask
        | BuiltinVar::SubgroupGtMask
        | BuiltinVar::SubgroupLeMask
        | BuiltinVar::SubgroupLtMask
        // Compatibility, geometry, tessellation, fragment-compat, and constant built-ins are lowered before emit.
        | BuiltinVar::Vertex
        | BuiltinVar::Normal
        | BuiltinVar::Color
        | BuiltinVar::SecondaryColor
        | BuiltinVar::MultiTexCoord0
        | BuiltinVar::MultiTexCoord1
        | BuiltinVar::MultiTexCoord2
        | BuiltinVar::MultiTexCoord3
        | BuiltinVar::MultiTexCoord4
        | BuiltinVar::MultiTexCoord5
        | BuiltinVar::MultiTexCoord6
        | BuiltinVar::MultiTexCoord7
        | BuiltinVar::FogCoord
        | BuiltinVar::FrontColor
        | BuiltinVar::BackColor
        | BuiltinVar::FrontSecondaryColor
        | BuiltinVar::BackSecondaryColor
        | BuiltinVar::TexCoord
        | BuiltinVar::FogFragCoord
        | BuiltinVar::ModelViewMatrix
        | BuiltinVar::ProjectionMatrix
        | BuiltinVar::ModelViewProjectionMatrix
        | BuiltinVar::TextureMatrix
        | BuiltinVar::NormalMatrix
        | BuiltinVar::ModelViewMatrixInverse
        | BuiltinVar::ProjectionMatrixInverse
        | BuiltinVar::ModelViewProjectionMatrixInverse
        | BuiltinVar::TextureMatrixInverse
        | BuiltinVar::ModelViewMatrixTranspose
        | BuiltinVar::ProjectionMatrixTranspose
        | BuiltinVar::ModelViewProjectionMatrixTranspose
        | BuiltinVar::TextureMatrixTranspose
        | BuiltinVar::ModelViewMatrixInverseTranspose
        | BuiltinVar::ProjectionMatrixInverseTranspose
        | BuiltinVar::ModelViewProjectionMatrixInverseTranspose
        | BuiltinVar::TextureMatrixInverseTranspose
        | BuiltinVar::Fog
        | BuiltinVar::State(_)
        | BuiltinVar::GlIn
        | BuiltinVar::GlOut
        | BuiltinVar::InvocationId
        | BuiltinVar::Layer
        | BuiltinVar::ViewportIndex
        | BuiltinVar::PatchVerticesIn
        | BuiltinVar::TessLevelOuter
        | BuiltinVar::TessLevelInner
        | BuiltinVar::TessCoord
        | BuiltinVar::ClipVertex
        | BuiltinVar::SamplePosition
        | BuiltinVar::FragColor
        | BuiltinVar::FragData
        | BuiltinVar::HelperInvocation
        | BuiltinVar::Limit(_) => return None,
    })
}

fn convert_location_binding(
    location: u32,
    interp: Option<Interpolation>,
    sampling: Option<Sampling>,
    second_blend_source: bool,
    has_dual_source: bool,
    stage: naga::ShaderStage,
    is_output: bool,
    ty_inner: &naga::TypeInner,
) -> naga::Binding {
    let needs_interpolation = matches!(
        (stage, is_output),
        (naga::ShaderStage::Vertex, true) | (naga::ShaderStage::Fragment, false)
    );

    // WARN(spec-reading): assigns blend_src Some(0)/Some(1) to all fragment location 0 outputs whenever any output sets second_blend_source, GLSL 4.60 §4.4.2.5
    let blend_src =
        if has_dual_source && stage == naga::ShaderStage::Fragment && is_output && location == 0 {
            Some(u32::from(second_blend_source))
        } else if second_blend_source {
            Some(1)
        } else {
            None
        };

    // WARN(spec-reading): strips interpolation on VS-in/FS-out, forces Flat+None on integer varyings, defaults float varyings to Perspective+Center, and drops sampling when Flat, GLSL 4.60 §4.5
    let (interpolation, naga_sampling) = if !needs_interpolation {
        // Vertex attributes and fragment outputs carry no interpolation qualifiers in Naga.
        (None, None)
    } else if matches!(
        ty_inner.scalar_kind(),
        Some(naga::ScalarKind::Sint | naga::ScalarKind::Uint)
    ) {
        // Naga requires Flat interpolation with no sampling modifier on integer inter-stage varyings.
        (Some(naga::Interpolation::Flat), None)
    } else {
        // GLSL 4.60 §4.5 defaults unspecified float varyings to smooth (Perspective) + center sampling.
        let naga_interp = match interp {
            Some(Interpolation::Perspective) | None => naga::Interpolation::Perspective,
            Some(Interpolation::Linear) => naga::Interpolation::Linear,
            Some(Interpolation::Flat) => naga::Interpolation::Flat,
        };
        let naga_samp = if naga_interp == naga::Interpolation::Flat {
            // Naga rejects Center/Centroid/Sample sampling modifiers combined with Flat interpolation.
            None
        } else {
            Some(match sampling {
                Some(Sampling::Center) | None => naga::Sampling::Center,
                Some(Sampling::Centroid) => naga::Sampling::Centroid,
                Some(Sampling::Sample) => naga::Sampling::Sample,
            })
        };
        (Some(naga_interp), naga_samp)
    };

    naga::Binding::Location {
        location,
        interpolation,
        sampling: naga_sampling,
        blend_src,
        per_primitive: false,
    }
}

fn store_entry_input(
    emitter: &mut FuncEmitter<'_>,
    body: &mut naga::Block,
    slot_name: &str,
    src_span: Span,
    arg_expr: naga::Handle<naga::Expression>,
    arg_ty: naga::Handle<naga::Type>,
    global_ptr: naga::Handle<naga::Expression>,
    global_ty: naga::Handle<naga::Type>,
    span: naga::Span,
    diags: &mut DiagnosticBag,
) -> Option<()> {
    let arg_inner = emitter.mod_ctx.module.types[arg_ty].inner.clone();
    let global_inner = emitter.mod_ctx.module.types[global_ty].inner.clone();

    if arg_inner == global_inner {
        body.push(
            naga::Statement::Store {
                pointer: global_ptr,
                value: arg_expr,
            },
            span,
        );
        return Some(());
    }

    match (arg_inner, global_inner) {
        (
            naga::TypeInner::Scalar(naga::Scalar::U32),
            naga::TypeInner::Scalar(target @ naga::Scalar::I32),
        )
        | (
            naga::TypeInner::Scalar(naga::Scalar::I32),
            naga::TypeInner::Scalar(target @ naga::Scalar::U32),
        ) => {
            let emit_start = emitter.func.expressions.len();
            let cast = emitter.func.expressions.append(
                naga::Expression::As {
                    expr: arg_expr,
                    kind: target.kind,
                    convert: Some(target.width),
                },
                span,
            );
            body.push(
                naga::Statement::Emit(emitter.func.expressions.range_from(emit_start)),
                span,
            );
            body.push(
                naga::Statement::Store {
                    pointer: global_ptr,
                    value: cast,
                },
                span,
            );
            Some(())
        }
        (
            naga::TypeInner::Scalar(naga::Scalar::U32),
            naga::TypeInner::Scalar(naga::Scalar::BOOL),
        ) => {
            let zero = emitter
                .func
                .expressions
                .append(naga::Expression::Literal(naga::Literal::U32(0)), span);
            let emit_start = emitter.func.expressions.len();
            let cmp = emitter.func.expressions.append(
                naga::Expression::Binary {
                    op: naga::BinaryOperator::NotEqual,
                    left: arg_expr,
                    right: zero,
                },
                span,
            );
            body.push(
                naga::Statement::Emit(emitter.func.expressions.range_from(emit_start)),
                span,
            );
            body.push(
                naga::Statement::Store {
                    pointer: global_ptr,
                    value: cmp,
                },
                span,
            );
            Some(())
        }
        (
            naga::TypeInner::Scalar(naga::Scalar::U32),
            naga::TypeInner::Array {
                base,
                size: naga::ArraySize::Constant(n),
                ..
            },
        ) if n.get() == 1
            && matches!(
                emitter.mod_ctx.module.types[base].inner,
                naga::TypeInner::Scalar(naga::Scalar::I32 | naga::Scalar::U32)
            ) =>
        {
            let base_is_i32 = emitter.mod_ctx.module.types[base].inner
                == naga::TypeInner::Scalar(naga::Scalar::I32);
            let emit_start = emitter.func.expressions.len();
            let elem_ptr = emitter.func.expressions.append(
                naga::Expression::AccessIndex {
                    base: global_ptr,
                    index: 0,
                },
                span,
            );
            let val = if base_is_i32 {
                emitter.func.expressions.append(
                    naga::Expression::As {
                        expr: arg_expr,
                        kind: naga::ScalarKind::Sint,
                        convert: Some(4),
                    },
                    span,
                )
            } else {
                arg_expr
            };
            body.push(
                naga::Statement::Emit(emitter.func.expressions.range_from(emit_start)),
                span,
            );
            body.push(
                naga::Statement::Store {
                    pointer: elem_ptr,
                    value: val,
                },
                span,
            );
            Some(())
        }
        (arg_inner, global_inner) => {
            diags.stage_error(
                emitter.stage,
                DiagCode::InternalError,
                Some(src_span),
                format!(
                    "entry input '{slot_name}' interface type {arg_inner:?} is incompatible with backing global type {global_inner:?}"
                ),
            );
            None
        }
    }
}

fn load_entry_output(
    emitter: &mut FuncEmitter<'_>,
    body: &mut naga::Block,
    slot_name: &str,
    src_span: Span,
    global_ptr: naga::Handle<naga::Expression>,
    global_ty: naga::Handle<naga::Type>,
    member_ty: naga::Handle<naga::Type>,
    span: naga::Span,
    diags: &mut DiagnosticBag,
) -> Option<naga::Handle<naga::Expression>> {
    let global_inner = emitter.mod_ctx.module.types[global_ty].inner.clone();
    let member_inner = emitter.mod_ctx.module.types[member_ty].inner.clone();

    if global_inner == member_inner {
        let emit_start = emitter.func.expressions.len();
        let loaded = emitter.func.expressions.append(
            naga::Expression::Load {
                pointer: global_ptr,
            },
            span,
        );
        body.push(
            naga::Statement::Emit(emitter.func.expressions.range_from(emit_start)),
            span,
        );
        return Some(loaded);
    }

    match (global_inner, member_inner) {
        (
            naga::TypeInner::Scalar(naga::Scalar::I32),
            naga::TypeInner::Scalar(naga::Scalar::U32),
        ) => {
            let emit_start = emitter.func.expressions.len();
            let loaded = emitter.func.expressions.append(
                naga::Expression::Load {
                    pointer: global_ptr,
                },
                span,
            );
            let cast = emitter.func.expressions.append(
                naga::Expression::As {
                    expr: loaded,
                    kind: naga::ScalarKind::Uint,
                    convert: Some(4),
                },
                span,
            );
            body.push(
                naga::Statement::Emit(emitter.func.expressions.range_from(emit_start)),
                span,
            );
            Some(cast)
        }
        (
            naga::TypeInner::Scalar(naga::Scalar::BOOL),
            naga::TypeInner::Scalar(naga::Scalar::U32),
        ) => {
            let one = emitter
                .func
                .expressions
                .append(naga::Expression::Literal(naga::Literal::U32(1)), span);
            let zero = emitter
                .func
                .expressions
                .append(naga::Expression::Literal(naga::Literal::U32(0)), span);
            let emit_start = emitter.func.expressions.len();
            let loaded = emitter.func.expressions.append(
                naga::Expression::Load {
                    pointer: global_ptr,
                },
                span,
            );
            let sel = emitter.func.expressions.append(
                naga::Expression::Select {
                    condition: loaded,
                    accept: one,
                    reject: zero,
                },
                span,
            );
            body.push(
                naga::Statement::Emit(emitter.func.expressions.range_from(emit_start)),
                span,
            );
            Some(sel)
        }
        (
            naga::TypeInner::Array {
                base,
                size: naga::ArraySize::Constant(n),
                ..
            },
            naga::TypeInner::Scalar(naga::Scalar::U32),
        ) if n.get() == 1
            && matches!(
                emitter.mod_ctx.module.types[base].inner,
                naga::TypeInner::Scalar(naga::Scalar::I32 | naga::Scalar::U32)
            ) =>
        {
            let base_is_i32 = emitter.mod_ctx.module.types[base].inner
                == naga::TypeInner::Scalar(naga::Scalar::I32);
            let emit_start = emitter.func.expressions.len();
            let elem_ptr = emitter.func.expressions.append(
                naga::Expression::AccessIndex {
                    base: global_ptr,
                    index: 0,
                },
                span,
            );
            let loaded = emitter
                .func
                .expressions
                .append(naga::Expression::Load { pointer: elem_ptr }, span);
            let result = if base_is_i32 {
                emitter.func.expressions.append(
                    naga::Expression::As {
                        expr: loaded,
                        kind: naga::ScalarKind::Uint,
                        convert: Some(4),
                    },
                    span,
                )
            } else {
                loaded
            };
            body.push(
                naga::Statement::Emit(emitter.func.expressions.range_from(emit_start)),
                span,
            );
            Some(result)
        }
        (global_inner, member_inner) => {
            diags.stage_error(
                emitter.stage,
                DiagCode::InternalError,
                Some(src_span),
                format!(
                    "entry output '{slot_name}' backing global type {global_inner:?} is incompatible with interface type {member_inner:?}"
                ),
            );
            None
        }
    }
}

// WARN(spec-reading): refuses pointers, opaque handles, cooperative matrices, empty structs, zero-width scalars, and nesting depth > 32 in entry output structs, GLSL 4.60 §4.3.6
fn is_layoutable_entry_output_type(
    types: &naga::UniqueArena<naga::Type>,
    ty: naga::Handle<naga::Type>,
) -> bool {
    let mut stack = vec![(ty, 0u32)];
    while let Some((cur, depth)) = stack.pop() {
        if depth > 32 {
            return false;
        }
        match types[cur].inner {
            naga::TypeInner::Scalar(s) | naga::TypeInner::Atomic(s) => {
                if s.width == 0 {
                    return false;
                }
            }
            naga::TypeInner::Vector { scalar, .. } | naga::TypeInner::Matrix { scalar, .. } => {
                if scalar.width == 0 {
                    return false;
                }
            }
            naga::TypeInner::Array { base, .. } => stack.push((base, depth + 1)),
            naga::TypeInner::Struct { ref members, .. } => {
                if members.is_empty() {
                    return false;
                }
                for m in members {
                    stack.push((m.ty, depth + 1));
                }
            }
            naga::TypeInner::CooperativeMatrix { .. }
            | naga::TypeInner::Pointer { .. }
            | naga::TypeInner::ValuePointer { .. }
            | naga::TypeInner::Image { .. }
            | naga::TypeInner::Sampler { .. }
            | naga::TypeInner::AccelerationStructure { .. }
            | naga::TypeInner::RayQuery { .. }
            | naga::TypeInner::BindingArray { .. } => return false,
        }
    }
    true
}

fn from_naga_span(span: naga::Span) -> Option<Span> {
    let range = span.to_range()?;
    let start = u32::try_from(range.start).ok()?;
    let end = u32::try_from(range.end).ok()?;
    let sp = Span::new(start, end);
    if sp.is_synthetic() { None } else { Some(sp) }
}

fn fallback_validation_span(
    err: &naga::valid::ValidationError,
    module: &naga::Module,
    entry_span: Span,
) -> Option<Span> {
    use naga::valid::ValidationError as Ve;
    match err {
        Ve::Layouter(e) => from_naga_span(module.types.get_span(e.ty)),
        Ve::Type { handle, .. } => from_naga_span(module.types.get_span(*handle)),
        Ve::ConstExpression { handle, .. } | Ve::ArraySizeError { handle } => {
            from_naga_span(module.global_expressions.get_span(*handle))
        }
        Ve::Constant { handle, .. } => from_naga_span(module.constants.get_span(*handle)),
        Ve::Override { handle, .. } => from_naga_span(module.overrides.get_span(*handle)),
        Ve::GlobalVariable { handle, .. } => {
            from_naga_span(module.global_variables.get_span(*handle))
        }
        Ve::Function { handle, .. } => from_naga_span(module.functions.get_span(*handle)),
        Ve::EntryPoint { .. } => (!entry_span.is_synthetic()).then_some(entry_span),
        Ve::InvalidHandle(_) | Ve::Corrupted => None,
    }
}

fn map_validation_error(
    err: &naga::WithSpan<naga::valid::ValidationError>,
    module: &naga::Module,
    stage: &TypedStage,
    entry_span: Span,
) -> Diagnostic {
    let mut message = err.as_inner().to_string();
    let mut source: Option<&dyn std::error::Error> = err.as_inner().source();
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }

    let primary_span = err
        .spans()
        .filter_map(|(sp, _)| from_naga_span(*sp))
        .find(|&sp| stage.source_map.resolve_span(sp).is_some())
        .or_else(|| err.spans().find_map(|(sp, _)| from_naga_span(*sp)))
        .or_else(|| fallback_validation_span(err.as_inner(), module, entry_span));

    let mut diag = Diagnostic::new(
        Severity::Error,
        DiagCode::NagaValidationError,
        Some(stage.stage),
        Some(&stage.source_map),
        primary_span,
        message,
    );

    for (naga_span, desc) in err.spans() {
        if desc.is_empty() {
            continue;
        }
        diag = diag.with_note(DiagNote::from_span(
            Some(&stage.source_map),
            from_naga_span(*naga_span),
            desc.clone(),
        ));
    }

    diag
}

#[cfg(test)]
mod tests {
    use super::{emit_stage_module, map_builtin};
    use crate::ast::{AssignOp, BinaryOp};
    use crate::diag::{DiagCode, DiagnosticBag};
    use crate::hir::{
        CallTarget, ComputeLayout, DepthLayout, EntryBinding, EntryIoSlot, HirExprKind,
        HirStmtKind, StageEntryInterface,
    };
    use crate::limits::Limits;
    use crate::span::Span;
    use crate::stage::StageKind;
    use crate::sym::{BuiltinState, BuiltinVar, ConstValue, GlslLimit, SymbolKind};
    use crate::test_util::{
        BackendCheckOpts, add_expr, add_expr_at, add_fn, add_fn_at, add_global, add_global_at,
        add_main, add_main_at, add_stmt, add_stmt_at, add_symbol_at, empty_entry_interface,
        empty_stage, make_source_map, validate_all_backends,
    };
    use crate::types::{ArraySize, Interpolation, Sampling, ScalarTy, Type, VecSize};

    #[test]
    fn vertex_entry_callee_before_caller_and_all_backends() {
        let mut stage = empty_stage(StageKind::Vertex);
        stage.source_map = make_source_map("order.vsh", &[(0, 100, 1, 1)]);
        let i32_ty = stage.types.scalar(ScalarTy::I32);
        let f32_ty = stage.types.scalar(ScalarTy::F32);
        let vec2_ty = stage.types.vec(ScalarTy::F32, VecSize::Two);
        let vec3_ty = stage.types.vec(ScalarTy::F32, VecSize::Three);
        let vec4_ty = stage.types.vec(ScalarTy::F32, VecSize::Four);

        let vid_sym = add_global_at(
            &mut stage,
            "gl_VertexID",
            i32_ty,
            SymbolKind::Builtin(BuiltinVar::VertexId),
            Span::new(0, 10),
        );
        let attr_sym = add_global_at(
            &mut stage,
            "a_pos",
            vec3_ty,
            SymbolKind::StageInput,
            Span::new(11, 16),
        );
        let pos_sym = add_global_at(
            &mut stage,
            "gl_Position",
            vec4_ty,
            SymbolKind::Builtin(BuiltinVar::Position),
            Span::new(17, 28),
        );
        let uv_sym = add_global_at(
            &mut stage,
            "v_uv",
            vec2_ty,
            SymbolKind::StageOutput,
            Span::new(29, 33),
        );
        let id_out_sym = add_global_at(
            &mut stage,
            "v_id",
            i32_ty,
            SymbolKind::StageOutput,
            Span::new(34, 38),
        );

        // Register main first so the call graph must order its unflagged callees before it.
        let main_id = add_main_at(&mut stage, Vec::new(), true, Span::new(40, 60));
        let mid_id = add_fn_at(
            &mut stage,
            "middle",
            Vec::new(),
            vec4_ty,
            Vec::new(),
            false,
            Span::new(61, 75),
        );
        let leaf_id = add_fn_at(
            &mut stage,
            "leaf",
            Vec::new(),
            vec4_ty,
            Vec::new(),
            false,
            Span::new(76, 90),
        );

        let zero = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::F32(0.0)),
            f32_ty,
            Span::new(76, 80),
        );
        let one = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::F32(1.0)),
            f32_ty,
            Span::new(81, 85),
        );
        let leaf_vec = add_expr_at(
            &mut stage,
            HirExprKind::Compose {
                ty: vec4_ty,
                components: vec![zero, zero, zero, one],
            },
            vec4_ty,
            Span::new(76, 88),
        );
        let leaf_ret = add_stmt_at(
            &mut stage,
            HirStmtKind::Return(Some(leaf_vec)),
            Span::new(76, 88),
        );
        stage.functions.get_mut(leaf_id).body = vec![leaf_ret];

        let call_leaf = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(leaf_id),
                args: Vec::new(),
            },
            vec4_ty,
            Span::new(62, 70),
        );
        let mid_ret = add_stmt_at(
            &mut stage,
            HirStmtKind::Return(Some(call_leaf)),
            Span::new(62, 72),
        );
        stage.functions.get_mut(mid_id).body = vec![mid_ret];

        let call_mid = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(mid_id),
                args: Vec::new(),
            },
            vec4_ty,
            Span::new(42, 50),
        );
        let pos_lhs = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(pos_sym),
            vec4_ty,
            Span::new(42, 50),
        );
        let set_pos = add_expr_at(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: pos_lhs,
                rhs: call_mid,
            },
            vec4_ty,
            Span::new(42, 50),
        );
        let st_pos = add_stmt_at(&mut stage, HirStmtKind::Expr(set_pos), Span::new(42, 50));

        let uv_val = add_expr_at(
            &mut stage,
            HirExprKind::Compose {
                ty: vec2_ty,
                components: vec![one, zero],
            },
            vec2_ty,
            Span::new(51, 55),
        );
        let uv_lhs = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(uv_sym),
            vec2_ty,
            Span::new(51, 55),
        );
        let set_uv = add_expr_at(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: uv_lhs,
                rhs: uv_val,
            },
            vec2_ty,
            Span::new(51, 55),
        );
        let st_uv = add_stmt_at(&mut stage, HirStmtKind::Expr(set_uv), Span::new(51, 55));

        let vid_rhs = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(vid_sym),
            i32_ty,
            Span::new(56, 59),
        );
        let id_lhs = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(id_out_sym),
            i32_ty,
            Span::new(56, 59),
        );
        let set_id = add_expr_at(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: id_lhs,
                rhs: vid_rhs,
            },
            i32_ty,
            Span::new(56, 59),
        );
        let st_id = add_stmt_at(&mut stage, HirStmtKind::Expr(set_id), Span::new(56, 59));
        stage.functions.get_mut(main_id).body = vec![st_pos, st_uv, st_id];

        let iface = StageEntryInterface {
            entry_name: "main".to_owned(),
            inputs: vec![
                EntryIoSlot {
                    symbol: vid_sym,
                    name: "gl_VertexID".to_owned(),
                    ty: i32_ty,
                    binding: EntryBinding::BuiltIn(BuiltinVar::VertexId),
                },
                EntryIoSlot {
                    symbol: attr_sym,
                    name: "a_pos".to_owned(),
                    ty: vec3_ty,
                    binding: EntryBinding::Location {
                        location: 0,
                        interp: None,
                        sampling: None,
                        second_blend_source: false,
                    },
                },
            ],
            outputs: vec![
                EntryIoSlot {
                    symbol: pos_sym,
                    name: "gl_Position".to_owned(),
                    ty: vec4_ty,
                    binding: EntryBinding::BuiltIn(BuiltinVar::Position),
                },
                EntryIoSlot {
                    symbol: uv_sym,
                    name: "v_uv".to_owned(),
                    ty: vec2_ty,
                    binding: EntryBinding::Location {
                        location: 0,
                        interp: Some(Interpolation::Perspective),
                        sampling: Some(Sampling::Center),
                        second_blend_source: false,
                    },
                },
                EntryIoSlot {
                    symbol: id_out_sym,
                    name: "v_id".to_owned(),
                    ty: i32_ty,
                    binding: EntryBinding::Location {
                        location: 1,
                        interp: None,
                        sampling: None,
                        second_blend_source: false,
                    },
                },
            ],
            workgroup_size: [0, 0, 0],
            early_depth_test: false,
            depth_layout: None,
        };

        let mut diags = DiagnosticBag::new(32);
        let stage_mod = emit_stage_module(
            &stage,
            &iface,
            naga::valid::Capabilities::default(),
            &Limits::default(),
            &mut diags,
        )
        .expect("vertex stage should emit and validate");
        assert!(!diags.has_errors());

        let fn_names: Vec<&str> = stage_mod
            .module
            .functions
            .iter()
            .filter_map(|(_, f)| f.name.as_deref())
            .collect();
        assert_eq!(fn_names, vec!["leaf", "middle", "main_body"]);

        let ep = &stage_mod.module.entry_points[0];
        assert_eq!(ep.stage, naga::ShaderStage::Vertex);
        assert_eq!(ep.workgroup_size, [0, 0, 0]);
        assert_eq!(ep.early_depth_test, None);
        assert_eq!(ep.function.arguments.len(), 2);
        assert_eq!(
            stage_mod.module.types[ep.function.arguments[0].ty].inner,
            naga::TypeInner::Scalar(naga::Scalar::U32)
        );
        validate_all_backends(&stage_mod.module, BackendCheckOpts::default());
    }

    #[test]
    fn fragment_early_depth_test_force_and_conservative() {
        let mut stage = empty_stage(StageKind::Fragment);
        let f32_ty = stage.types.scalar(ScalarTy::F32);
        let vec4_ty = stage.types.vec(ScalarTy::F32, VecSize::Four);

        let out_sym = add_global_at(
            &mut stage,
            "out_color",
            vec4_ty,
            SymbolKind::StageOutput,
            Span::new(0, 9),
        );

        let one = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::F32(1.0)),
            f32_ty,
            Span::new(12, 15),
        );
        let color = add_expr_at(
            &mut stage,
            HirExprKind::Compose {
                ty: vec4_ty,
                components: vec![one, one, one, one],
            },
            vec4_ty,
            Span::new(12, 20),
        );
        let out_lhs = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(out_sym),
            vec4_ty,
            Span::new(12, 20),
        );
        let assign = add_expr_at(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: out_lhs,
                rhs: color,
            },
            vec4_ty,
            Span::new(12, 20),
        );
        let st = add_stmt_at(&mut stage, HirStmtKind::Expr(assign), Span::new(12, 20));

        add_main_at(&mut stage, vec![st], true, Span::new(10, 30));

        let force_iface = StageEntryInterface {
            entry_name: "main".to_owned(),
            inputs: Vec::new(),
            outputs: vec![EntryIoSlot {
                symbol: out_sym,
                name: "out_color".to_owned(),
                ty: vec4_ty,
                binding: EntryBinding::Location {
                    location: 0,
                    interp: None,
                    sampling: None,
                    second_blend_source: false,
                },
            }],
            workgroup_size: [0, 0, 0],
            early_depth_test: true,
            depth_layout: None,
        };

        let caps =
            naga::valid::Capabilities::default() | naga::valid::Capabilities::EARLY_DEPTH_TEST;
        let mut diags = DiagnosticBag::new(32);
        let force_mod =
            emit_stage_module(&stage, &force_iface, caps, &Limits::default(), &mut diags)
                .expect("force early_depth_test should validate");
        assert_eq!(
            force_mod.module.entry_points[0].early_depth_test,
            Some(naga::EarlyDepthTest::Force)
        );
        validate_all_backends(&force_mod.module, BackendCheckOpts::with_capabilities(caps));

        let cons_iface = StageEntryInterface {
            early_depth_test: false,
            depth_layout: Some(DepthLayout::Greater),
            ..force_iface.clone()
        };
        let cons_mod = emit_stage_module(&stage, &cons_iface, caps, &Limits::default(), &mut diags)
            .expect("conservative early_depth_test should validate");
        assert_eq!(
            cons_mod.module.entry_points[0].early_depth_test,
            Some(naga::EarlyDepthTest::Allow {
                conservative: naga::ConservativeDepth::GreaterEqual,
            })
        );
        validate_all_backends(&cons_mod.module, BackendCheckOpts::with_capabilities(caps));

        let mut no_cap_diags = DiagnosticBag::new(32);
        let rejected = emit_stage_module(
            &stage,
            &force_iface,
            naga::valid::Capabilities::default(),
            &Limits::default(),
            &mut no_cap_diags,
        );
        assert!(rejected.is_none());
        assert_eq!(
            no_cap_diags.as_slice()[0].code,
            DiagCode::NagaValidationError
        );
    }

    #[test]
    fn compute_entry_workgroup_size_and_all_backends() {
        let mut stage = empty_stage(StageKind::Compute);
        let uvec3_ty = stage.types.vec(ScalarTy::U32, VecSize::Three);
        let gid_sym = add_global_at(
            &mut stage,
            "gl_GlobalInvocationID",
            uvec3_ty,
            SymbolKind::Builtin(BuiltinVar::GlobalInvocationId),
            Span::new(0, 21),
        );
        stage.compute_layout = Some(ComputeLayout {
            local_size: [8, 8, 1],
        });
        add_main_at(&mut stage, Vec::new(), true, Span::new(22, 40));

        let iface = StageEntryInterface {
            entry_name: "main".to_owned(),
            inputs: vec![EntryIoSlot {
                symbol: gid_sym,
                name: "gl_GlobalInvocationID".to_owned(),
                ty: uvec3_ty,
                binding: EntryBinding::BuiltIn(BuiltinVar::GlobalInvocationId),
            }],
            outputs: Vec::new(),
            workgroup_size: [8, 8, 1],
            early_depth_test: false,
            depth_layout: None,
        };

        let mut diags = DiagnosticBag::new(32);
        let stage_mod = emit_stage_module(
            &stage,
            &iface,
            naga::valid::Capabilities::default(),
            &Limits::default(),
            &mut diags,
        )
        .expect("compute stage should emit and validate");
        assert!(!diags.has_errors());
        assert_eq!(stage_mod.module.entry_points[0].workgroup_size, [8, 8, 1]);
        assert!(stage_mod.module.entry_points[0].function.result.is_none());
        validate_all_backends(&stage_mod.module, BackendCheckOpts::default());
    }

    #[test]
    fn caller_limits_control_index_folding_in_function_and_global_initializer() {
        let mut stage = empty_stage(StageKind::Compute);
        let iface = empty_entry_interface(StageKind::Compute);
        add_main(&mut stage, Vec::new(), true);

        let i32_ty = stage.types.scalar(ScalarTy::I32);
        let vec4_ty = stage.types.vec(ScalarTy::I32, VecSize::Four);
        let initialized = add_global(&mut stage, "initialized", i32_ty, SymbolKind::GlobalPrivate);
        let one = add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(1)), i32_ty);
        let index = add_expr(
            &mut stage,
            HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: one,
                rhs: one,
            },
            i32_ty,
        );
        let base = add_expr(&mut stage, HirExprKind::ZeroValue, vec4_ty);
        let indexed = add_expr(&mut stage, HirExprKind::Index { base, index }, i32_ty);
        stage.global_inits.push((initialized, indexed));
        let ret = add_stmt(&mut stage, HirStmtKind::Return(Some(indexed)));
        add_fn(&mut stage, "flagged", Vec::new(), i32_ty, vec![ret], true);

        let ample = Limits::default();
        let tight = Limits {
            max_eval_steps: 1,
            ..ample.clone()
        };
        for (limits, folds) in [(&ample, true), (&tight, false)] {
            let mut diags = DiagnosticBag::new(32);
            let stage_mod = emit_stage_module(
                &stage,
                &iface,
                naga::valid::Capabilities::default(),
                limits,
                &mut diags,
            )
            .unwrap_or_else(|| panic!("index emission failed: {:?}", diags.as_slice()));
            let (_, flagged) = stage_mod
                .module
                .functions
                .iter()
                .find(|(_, function)| function.name.as_deref() == Some("flagged"))
                .expect("reachable flagged function must be emitted");
            for function in [flagged, &stage_mod.module.entry_points[0].function] {
                assert_eq!(
                    function
                        .expressions
                        .iter()
                        .filter_map(|(_, expr)| match expr {
                            naga::Expression::AccessIndex { index: 2, .. } => Some(true),
                            naga::Expression::Access { .. } => Some(false),
                            _ => None,
                        })
                        .collect::<Vec<_>>(),
                    [folds],
                    "{:?} with max_eval_steps = {}",
                    function.name,
                    limits.max_eval_steps,
                );
            }
        }
    }

    #[test]
    fn validation_error_maps_span_to_source_location() {
        let sm = make_source_map("broken.vsh", &[(20, 35, 4, 3)]);
        let mut stage = empty_stage(StageKind::Vertex);
        stage.source_map = sm;
        add_main_at(&mut stage, Vec::new(), true, Span::new(20, 30));
        let iface = empty_entry_interface(StageKind::Vertex);

        let mut diags = DiagnosticBag::new(32);
        let result = emit_stage_module(
            &stage,
            &iface,
            naga::valid::Capabilities::default(),
            &Limits::default(),
            &mut diags,
        );
        assert!(result.is_none());
        assert_eq!(diags.as_slice().len(), 1);
        let d = &diags.as_slice()[0];
        assert_eq!(d.code, DiagCode::NagaValidationError);
        assert_eq!(d.stage, Some(StageKind::Vertex));
        assert_eq!(d.file, "broken.vsh");
        assert_eq!(d.line, 4);
        assert_eq!(d.column, 3);
        assert!(d.message.contains("position"));
    }

    #[test]
    fn validation_note_with_unmapped_span_keeps_stage_filename() {
        let mut stage = empty_stage(StageKind::Vertex);
        stage.source_map = make_source_map("broken.vsh", &[(20, 35, 4, 3)]);
        let error = naga::WithSpan::new(naga::valid::ValidationError::Corrupted)
            .with_span(naga::Span::new(40, 45), "unmapped validation context");
        let diag = super::map_validation_error(
            &error,
            &naga::Module::default(),
            &stage,
            Span::new(20, 30),
        );

        assert_eq!(diag.notes.len(), 1);
        let note = &diag.notes[0];
        assert_eq!(note.file.as_deref(), Some("broken.vsh"));
        assert_eq!(note.line, None);
        assert_eq!(note.column, None);
        assert_eq!(note.message, "unmapped validation context");
    }

    #[test]
    fn recursion_cycle_rejected_without_panic() {
        let mut stage = empty_stage(StageKind::Compute);
        let void_ty = stage.types.intern(Type::Void);
        let fn_a = add_fn_at(
            &mut stage,
            "a",
            Vec::new(),
            void_ty,
            Vec::new(),
            true,
            Span::new(0, 5),
        );
        let fn_b = add_fn_at(
            &mut stage,
            "b",
            Vec::new(),
            void_ty,
            Vec::new(),
            true,
            Span::new(6, 11),
        );

        let call_b = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(fn_b),
                args: Vec::new(),
            },
            void_ty,
            Span::new(1, 4),
        );
        let call_a = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(fn_a),
                args: Vec::new(),
            },
            void_ty,
            Span::new(7, 10),
        );
        let st_a = add_stmt_at(&mut stage, HirStmtKind::Expr(call_b), Span::new(1, 4));
        let st_b = add_stmt_at(&mut stage, HirStmtKind::Expr(call_a), Span::new(7, 10));
        stage.functions.get_mut(fn_a).body = vec![st_a];
        stage.functions.get_mut(fn_b).body = vec![st_b];
        stage.entry = Some(fn_a);
        stage.compute_layout = Some(ComputeLayout {
            local_size: [1, 1, 1],
        });

        let iface = StageEntryInterface {
            entry_name: "main".to_owned(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            workgroup_size: [1, 1, 1],
            early_depth_test: false,
            depth_layout: None,
        };

        let mut diags = DiagnosticBag::new(32);
        let result = emit_stage_module(
            &stage,
            &iface,
            naga::valid::Capabilities::default(),
            &Limits::default(),
            &mut diags,
        );
        assert!(result.is_none());
        assert_eq!(diags.as_slice()[0].code, DiagCode::RecursionForbidden);
    }

    #[test]
    fn unsupported_stage_rejected_cleanly() {
        let stage = empty_stage(StageKind::Geometry);
        let iface = StageEntryInterface::default();
        let mut diags = DiagnosticBag::new(32);
        let result = emit_stage_module(
            &stage,
            &iface,
            naga::valid::Capabilities::default(),
            &Limits::default(),
            &mut diags,
        );
        assert!(result.is_none());
        assert_eq!(diags.as_slice()[0].code, DiagCode::UnsupportedStage);
    }

    #[test]
    fn emit_error_in_main_expression_fails_with_location() {
        let sm = make_source_map("bad_expr.fsh", &[(0, 10, 1, 1), (10, 40, 3, 3)]);
        let mut stage = empty_stage(StageKind::Fragment);
        stage.source_map = sm;
        let main_id = add_main_at(&mut stage, Vec::new(), true, Span::new(0, 10));
        let iface = empty_entry_interface(StageKind::Fragment);
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let bad_call = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(crate::sym::BuiltinFn::TextureLod),
                args: Vec::new(),
            },
            vec4_ty,
            Span::new(12, 22),
        );
        let st = add_stmt_at(&mut stage, HirStmtKind::Expr(bad_call), Span::new(12, 22));
        stage.functions.get_mut(main_id).body = vec![st];

        let mut diags = DiagnosticBag::new(32);
        let result = emit_stage_module(
            &stage,
            &iface,
            naga::valid::Capabilities::default(),
            &Limits::default(),
            &mut diags,
        );
        assert!(result.is_none());
        let d = diags
            .as_slice()
            .iter()
            .find(|d| d.message.contains("TextureLod"))
            .expect("expected TextureLod emit error");
        assert_eq!(d.code, DiagCode::InternalError);
        assert_eq!(d.file, "bad_expr.fsh");
        assert_eq!(d.line, 3);
        assert_eq!(d.column, 5);
    }

    #[test]
    fn emit_error_in_global_init_fails_with_location() {
        let sm = make_source_map("bad_init.vsh", &[(0, 20, 1, 1), (20, 50, 2, 3)]);
        let mut stage = empty_stage(StageKind::Fragment);
        stage.source_map = sm;
        add_main_at(&mut stage, Vec::new(), true, Span::new(0, 10));
        let iface = empty_entry_interface(StageKind::Fragment);
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let g_sym = add_global_at(
            &mut stage,
            "g_val",
            vec4_ty,
            SymbolKind::GlobalPrivate,
            Span::new(20, 24),
        );
        let bad_init = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(crate::sym::BuiltinFn::TextureLod),
                args: Vec::new(),
            },
            vec4_ty,
            Span::new(24, 34),
        );
        stage.global_inits.push((g_sym, bad_init));

        let mut diags = DiagnosticBag::new(32);
        let result = emit_stage_module(
            &stage,
            &iface,
            naga::valid::Capabilities::default(),
            &Limits::default(),
            &mut diags,
        );
        assert!(result.is_none());
        let d = diags
            .as_slice()
            .iter()
            .find(|d| d.message.contains("TextureLod"))
            .expect("expected TextureLod emit error from global init");
        assert_eq!(d.code, DiagCode::InternalError);
        assert_eq!(d.file, "bad_init.vsh");
        assert_eq!(d.line, 2);
        assert_eq!(d.column, 7);
    }

    #[test]
    fn missing_entry_slot_backing_global_fails() {
        let sm = make_source_map("missing_global.vsh", &[(0, 30, 5, 1)]);
        let mut stage = empty_stage(StageKind::Vertex);
        stage.source_map = sm;
        add_main_at(&mut stage, Vec::new(), true, Span::new(0, 4));
        let mut iface = empty_entry_interface(StageKind::Vertex);
        let void_ty = stage.types.intern(Type::Void);
        let sym = add_symbol_at(
            &mut stage,
            "bad_in",
            void_ty,
            SymbolKind::StageInput,
            Span::new(5, 11),
        );
        iface.inputs.push(EntryIoSlot {
            symbol: sym,
            name: "bad_in".to_owned(),
            ty: void_ty,
            binding: EntryBinding::Location {
                location: 0,
                interp: None,
                sampling: None,
                second_blend_source: false,
            },
        });

        let mut diags = DiagnosticBag::new(32);
        let result = emit_stage_module(
            &stage,
            &iface,
            naga::valid::Capabilities::default(),
            &Limits::default(),
            &mut diags,
        );
        assert!(result.is_none());
        let d = diags
            .as_slice()
            .iter()
            .find(|d| d.message.contains("no emitted backing global"))
            .expect("expected missing backing global error");
        assert_eq!(d.code, DiagCode::InternalError);
        assert_eq!(d.file, "missing_global.vsh");
        assert_eq!(d.line, 5);
        assert_eq!(d.column, 6);
    }

    #[test]
    fn module_context_emit_error_fails_with_location() {
        let sm = make_source_map("mod_err.fsh", &[(0, 30, 3, 1)]);
        let mut stage = empty_stage(StageKind::Fragment);
        stage.source_map = sm;
        add_main_at(&mut stage, Vec::new(), true, Span::new(0, 4));
        let iface = empty_entry_interface(StageKind::Fragment);
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        add_global_at(
            &mut stage,
            "u_loose",
            f32_ty,
            SymbolKind::UniformLoose,
            Span::new(6, 13),
        );

        let mut diags = DiagnosticBag::new(32);
        let result = emit_stage_module(
            &stage,
            &iface,
            naga::valid::Capabilities::default(),
            &Limits::default(),
            &mut diags,
        );
        assert!(result.is_none());
        let d = diags
            .as_slice()
            .iter()
            .find(|d| d.message.contains("unlowered loose uniform"))
            .expect("expected drained ModuleContext emit error");
        assert_eq!(d.code, DiagCode::InternalError);
        assert_eq!(d.file, "mod_err.fsh");
        assert_eq!(d.line, 3);
        assert_eq!(d.column, 7);
    }

    #[test]
    fn compute_missing_workgroup_size_fails() {
        let sm = make_source_map("no_wg.csh", &[(0, 20, 4, 1)]);
        let mut stage = empty_stage(StageKind::Compute);
        stage.source_map = sm;
        add_main_at(&mut stage, Vec::new(), true, Span::new(2, 10));
        let mut iface = empty_entry_interface(StageKind::Compute);
        iface.workgroup_size = [0, 0, 0];

        let mut diags = DiagnosticBag::new(32);
        let result = emit_stage_module(
            &stage,
            &iface,
            naga::valid::Capabilities::default(),
            &Limits::default(),
            &mut diags,
        );
        assert!(result.is_none());
        let d = &diags.as_slice()[0];
        assert_eq!(d.code, DiagCode::InvalidLayoutQualifier);
        assert!(d.message.contains("local_size"));
        assert_eq!(d.file, "no_wg.csh");
        assert_eq!(d.line, 4);
        assert_eq!(d.column, 3);
    }

    #[test]
    fn early_depth_test_on_non_fragment_stage_fails() {
        let sm = make_source_map("vert_depth.vsh", &[(0, 20, 2, 1)]);
        let mut stage = empty_stage(StageKind::Vertex);
        stage.source_map = sm;
        add_main_at(&mut stage, Vec::new(), true, Span::new(4, 12));
        let mut iface = empty_entry_interface(StageKind::Vertex);
        iface.early_depth_test = true;

        let mut diags = DiagnosticBag::new(32);
        let result = emit_stage_module(
            &stage,
            &iface,
            naga::valid::Capabilities::default(),
            &Limits::default(),
            &mut diags,
        );
        assert!(result.is_none());
        let d = &diags.as_slice()[0];
        assert_eq!(d.code, DiagCode::InvalidLayoutQualifier);
        assert_eq!(d.file, "vert_depth.vsh");
        assert_eq!(d.line, 2);
        assert_eq!(d.column, 5);

        iface.early_depth_test = false;
        iface.depth_layout = Some(DepthLayout::Greater);
        let mut diags2 = DiagnosticBag::new(32);
        let result2 = emit_stage_module(
            &stage,
            &iface,
            naga::valid::Capabilities::default(),
            &Limits::default(),
            &mut diags2,
        );
        assert!(result2.is_none());
        assert_eq!(diags2.as_slice()[0].code, DiagCode::InvalidLayoutQualifier);
    }

    #[test]
    fn oob_handles_in_callees_fail_instead_of_skipping() {
        let sm = make_source_map("oob.fsh", &[(0, 30, 6, 1)]);
        let mut stage = empty_stage(StageKind::Fragment);
        stage.source_map = sm.clone();
        let main_id = add_main_at(&mut stage, Vec::new(), true, Span::new(3, 10));
        let iface = empty_entry_interface(StageKind::Fragment);
        let void_ty = stage.types.intern(Type::Void);
        let mut body = Vec::new();
        for raw in [100, 99] {
            let call = add_expr_at(
                &mut stage,
                HirExprKind::Call {
                    target: CallTarget::User(crate::arena::Idx::from_raw(raw)),
                    args: Vec::new(),
                },
                void_ty,
                Span::new(3, 10),
            );
            body.push(add_stmt_at(
                &mut stage,
                HirStmtKind::Expr(call),
                Span::new(3, 10),
            ));
        }
        stage.functions.get_mut(main_id).body = body;

        let mut diags = DiagnosticBag::new(32);
        let result = emit_stage_module(
            &stage,
            &iface,
            naga::valid::Capabilities::default(),
            &Limits::default(),
            &mut diags,
        );
        assert!(result.is_none());
        let d = &diags.as_slice()[0];
        assert_eq!(d.code, DiagCode::InternalError);
        assert!(d.message.contains("out-of-bounds function handle 99"));
        assert_eq!(d.file, "oob.fsh");
        assert_eq!(d.line, 6);
        assert_eq!(d.column, 4);

        let mut stage_stmt = empty_stage(StageKind::Fragment);
        stage_stmt.source_map = sm;
        let main_stmt = add_main_at(&mut stage_stmt, Vec::new(), true, Span::new(5, 10));
        let iface_stmt = empty_entry_interface(StageKind::Fragment);
        stage_stmt.functions.get_mut(main_stmt).body = vec![crate::arena::Idx::from_raw(99)];
        let mut diags_stmt = DiagnosticBag::new(32);
        let res_stmt = emit_stage_module(
            &stage_stmt,
            &iface_stmt,
            naga::valid::Capabilities::default(),
            &Limits::default(),
            &mut diags_stmt,
        );
        assert!(res_stmt.is_none());
        let ds = &diags_stmt.as_slice()[0];
        assert_eq!(ds.code, DiagCode::InternalError);
        assert!(ds.message.contains("statement handle"));
        assert_eq!(ds.line, 6);
        assert_eq!(ds.column, 6);
    }

    #[test]
    fn walker_error_omits_synthetic_context_span() {
        let mut stage = empty_stage(StageKind::Fragment);
        stage.source_map = make_source_map("synthetic.fsh", &[(0, 30, 6, 1)]);
        add_main_at(
            &mut stage,
            vec![crate::arena::Idx::from_raw(99)],
            true,
            Span::SYNTHETIC,
        );
        let iface = empty_entry_interface(StageKind::Fragment);
        let mut diags = DiagnosticBag::new(32);
        assert!(
            emit_stage_module(
                &stage,
                &iface,
                naga::valid::Capabilities::default(),
                &Limits::default(),
                &mut diags,
            )
            .is_none()
        );
        let diag = &diags.as_slice()[0];
        assert_eq!(diag.code, DiagCode::InternalError);
        assert!(diag.message.contains("statement handle"));
        assert_eq!(diag.span, None);
        assert_eq!(diag.file, "synthetic.fsh");
    }

    #[test]
    fn global_init_missing_backing_global_and_oob_expr_fail() {
        let sm = make_source_map("init_err.fsh", &[(0, 40, 7, 1)]);
        let mut stage = empty_stage(StageKind::Fragment);
        stage.source_map = sm.clone();
        add_main_at(&mut stage, Vec::new(), true, Span::new(0, 4));
        let iface = empty_entry_interface(StageKind::Fragment);
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let unemitted_sym = add_symbol_at(
            &mut stage,
            "ghost",
            f32_ty,
            SymbolKind::GlobalPrivate,
            Span::new(6, 11),
        );
        let zero = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::F32(1.0)),
            f32_ty,
            Span::new(12, 15),
        );
        stage.global_inits.push((unemitted_sym, zero));

        let mut diags = DiagnosticBag::new(32);
        assert!(
            emit_stage_module(
                &stage,
                &iface,
                naga::valid::Capabilities::default(),
                &Limits::default(),
                &mut diags
            )
            .is_none()
        );
        let d = &diags.as_slice()[0];
        assert_eq!(d.code, DiagCode::InternalError);
        assert!(d.message.contains("no emitted backing global"));
        assert_eq!(d.file, "init_err.fsh");
        assert_eq!(d.line, 7);
        assert_eq!(d.column, 7);

        let mut stage2 = empty_stage(StageKind::Fragment);
        stage2.source_map = sm;
        add_main_at(&mut stage2, Vec::new(), true, Span::new(0, 4));
        let iface2 = empty_entry_interface(StageKind::Fragment);
        let f32_ty2 = stage2.types.intern(Type::Scalar(ScalarTy::F32));
        let emitted_sym = add_global_at(
            &mut stage2,
            "real_g",
            f32_ty2,
            SymbolKind::GlobalPrivate,
            Span::new(8, 14),
        );
        stage2
            .global_inits
            .push((emitted_sym, crate::arena::Idx::from_raw(99)));
        let mut diags2 = DiagnosticBag::new(32);
        assert!(
            emit_stage_module(
                &stage2,
                &iface2,
                naga::valid::Capabilities::default(),
                &Limits::default(),
                &mut diags2
            )
            .is_none()
        );
        let d2 = &diags2.as_slice()[0];
        assert_eq!(d2.code, DiagCode::InternalError);
        assert!(d2.message.contains("expression handle"));
        assert_eq!(d2.line, 7);
        assert_eq!(d2.column, 9);
    }

    #[test]
    fn incompatible_entry_input_and_output_types_fail() {
        let sm = make_source_map("io_mismatch.vsh", &[(0, 40, 8, 1)]);
        let mut stage = empty_stage(StageKind::Vertex);
        stage.source_map = sm.clone();
        add_main_at(&mut stage, Vec::new(), true, Span::new(0, 4));
        let mut iface = empty_entry_interface(StageKind::Vertex);
        let i32_ty = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let in_sym = add_global_at(
            &mut stage,
            "gl_VertexID",
            f32_ty,
            SymbolKind::Builtin(BuiltinVar::VertexId),
            Span::new(4, 15),
        );
        iface.inputs.push(EntryIoSlot {
            symbol: in_sym,
            name: "gl_VertexID".to_owned(),
            ty: i32_ty,
            binding: EntryBinding::BuiltIn(BuiltinVar::VertexId),
        });

        let mut diags = DiagnosticBag::new(32);
        assert!(
            emit_stage_module(
                &stage,
                &iface,
                naga::valid::Capabilities::default(),
                &Limits::default(),
                &mut diags
            )
            .is_none()
        );
        let d = &diags.as_slice()[0];
        assert_eq!(d.code, DiagCode::InternalError);
        assert!(d.message.contains("incompatible with backing global type"));
        assert_eq!(d.file, "io_mismatch.vsh");
        assert_eq!(d.line, 8);
        assert_eq!(d.column, 5);

        let mut fstage = empty_stage(StageKind::Fragment);
        fstage.source_map = sm;
        add_main_at(&mut fstage, Vec::new(), true, Span::new(0, 4));
        let mut fiface = empty_entry_interface(StageKind::Fragment);
        let fi32_ty = fstage.types.intern(Type::Scalar(ScalarTy::I32));
        let ff32_ty = fstage.types.intern(Type::Scalar(ScalarTy::F32));
        let out_sym = add_global_at(
            &mut fstage,
            "gl_SampleMask",
            ff32_ty,
            SymbolKind::Builtin(BuiltinVar::SampleMask),
            Span::new(6, 19),
        );
        fiface.outputs.push(EntryIoSlot {
            symbol: out_sym,
            name: "gl_SampleMask".to_owned(),
            ty: fi32_ty,
            binding: EntryBinding::BuiltIn(BuiltinVar::SampleMask),
        });

        let mut fdiags = DiagnosticBag::new(32);
        assert!(
            emit_stage_module(
                &fstage,
                &fiface,
                naga::valid::Capabilities::default(),
                &Limits::default(),
                &mut fdiags
            )
            .is_none()
        );
        let fd = &fdiags.as_slice()[0];
        assert_eq!(fd.code, DiagCode::InternalError);
        assert!(fd.message.contains("incompatible with interface type"));
        assert_eq!(fd.file, "io_mismatch.vsh");
        assert_eq!(fd.line, 8);
        assert_eq!(fd.column, 7);
    }

    #[test]
    fn limits_clip_vertex_and_fixed_function_state_have_no_entry_binding() {
        for builtin in [
            BuiltinVar::Limit(GlslLimit::MaxClipDistances),
            BuiltinVar::ClipVertex,
            BuiltinVar::State(BuiltinState::DepthRange),
        ] {
            assert_eq!(map_builtin(builtin, false), None);
        }
    }

    #[test]
    fn unsupported_distance_entry_slots_fail_with_location() {
        use naga::valid::Capabilities;

        for (name, builtin, required, other) in [
            (
                "gl_ClipDistance",
                BuiltinVar::ClipDistance,
                Capabilities::CLIP_DISTANCES,
                Capabilities::CULL_DISTANCE,
            ),
            (
                "gl_CullDistance",
                BuiltinVar::CullDistance,
                Capabilities::CULL_DISTANCE,
                Capabilities::CLIP_DISTANCES,
            ),
        ] {
            let cases = [
                (
                    StageKind::Fragment,
                    false,
                    Some(1),
                    required,
                    format!("fragment input {name} is unsupported on this target"),
                ),
                (
                    StageKind::Vertex,
                    false,
                    Some(1),
                    required,
                    format!("{name} is supported only as a vertex output on this target"),
                ),
                (
                    StageKind::Vertex,
                    true,
                    Some(1),
                    other,
                    format!("{name} requires target support for clip/cull distances"),
                ),
                (
                    StageKind::Vertex,
                    true,
                    Some(9),
                    required,
                    format!("{name} has 9 elements, but this target supports at most 8"),
                ),
                (
                    StageKind::Vertex,
                    true,
                    None,
                    required,
                    format!("{name} requires a fixed-size float array on this target"),
                ),
            ];
            for (kind, is_output, length, caps, expected) in cases {
                let mut stage = empty_stage(kind);
                stage.source_map = make_source_map("distances.glsl", &[(0, 64, 6, 1)]);
                add_main_at(&mut stage, Vec::new(), true, Span::new(0, 4));
                let elem = stage.types.scalar(ScalarTy::F32);
                let ty = match length {
                    Some(length) => stage.types.array(elem, ArraySize::Constant(length)),
                    None => elem,
                };
                let symbol = add_global_at(
                    &mut stage,
                    name,
                    ty,
                    SymbolKind::Builtin(builtin),
                    Span::new(6, 20),
                );
                let slot = EntryIoSlot {
                    symbol,
                    name: name.to_owned(),
                    ty,
                    binding: EntryBinding::BuiltIn(builtin),
                };
                let mut iface = empty_entry_interface(kind);
                if is_output {
                    iface.outputs.push(slot);
                } else {
                    iface.inputs.push(slot);
                }

                let mut diags = DiagnosticBag::new(32);
                assert!(
                    emit_stage_module(&stage, &iface, caps, &Limits::default(), &mut diags)
                        .is_none()
                );
                let diagnostic = &diags.as_slice()[0];
                assert_eq!(diagnostic.code, DiagCode::UnsupportedFeature);
                assert_eq!(diagnostic.message, expected);
                assert_eq!(diagnostic.file, "distances.glsl");
                assert_eq!((diagnostic.line, diagnostic.column), (6, 7));
            }
        }
    }

    #[test]
    fn sample_mask_entry_slots_support_exactly_one_word() {
        for (name, builtin, is_output) in [
            ("gl_SampleMaskIn", BuiltinVar::SampleMaskIn, false),
            ("gl_SampleMask", BuiltinVar::SampleMask, true),
        ] {
            for (words, scalar_slot) in [(1, false), (2, false), (2, true)] {
                let mut stage = empty_stage(StageKind::Fragment);
                stage.source_map = make_source_map("mask.fsh", &[(0, 64, 5, 1)]);
                add_main_at(&mut stage, Vec::new(), true, Span::new(0, 4));
                let elem = stage.types.scalar(ScalarTy::I32);
                let backing_ty = stage.types.array(elem, ArraySize::Constant(words));
                let symbol = add_global_at(
                    &mut stage,
                    name,
                    backing_ty,
                    SymbolKind::Builtin(builtin),
                    Span::new(6, 20),
                );
                let slot = EntryIoSlot {
                    symbol,
                    name: name.to_owned(),
                    ty: if scalar_slot { elem } else { backing_ty },
                    binding: EntryBinding::BuiltIn(builtin),
                };
                let mut iface = empty_entry_interface(StageKind::Fragment);
                if is_output {
                    iface.outputs.push(slot);
                } else {
                    iface.inputs.push(slot);
                }

                let mut diags = DiagnosticBag::new(32);
                let module = emit_stage_module(
                    &stage,
                    &iface,
                    naga::valid::Capabilities::default(),
                    &Limits::default(),
                    &mut diags,
                );
                if words == 1 {
                    assert!(module.is_some(), "{:?}", diags.as_slice());
                } else {
                    assert!(module.is_none());
                    let diagnostic = &diags.as_slice()[0];
                    assert_eq!(diagnostic.code, DiagCode::UnsupportedFeature);
                    assert_eq!(
                        diagnostic.message,
                        format!(
                            "{name} requires a 2-word sample mask, but the target supports one word"
                        )
                    );
                    assert_eq!(diagnostic.file, "mask.fsh");
                    assert_eq!((diagnostic.line, diagnostic.column), (5, 7));
                }
            }
        }
    }

    #[test]
    fn non_layoutable_entry_output_fails_with_location() {
        let sm = make_source_map("non_layoutable_out.fsh", &[(0, 40, 4, 1)]);
        let mut stage = empty_stage(StageKind::Fragment);
        stage.source_map = sm;
        add_main_at(&mut stage, Vec::new(), true, Span::new(0, 4));
        let mut iface = empty_entry_interface(StageKind::Fragment);
        let u32_ty = stage.types.intern(Type::Scalar(ScalarTy::U32));
        let sampler_ty = stage
            .types
            .intern(Type::SamplerObject { comparison: false });
        let out_sym = add_global_at(
            &mut stage,
            "bad_out",
            u32_ty,
            SymbolKind::StageOutput,
            Span::new(6, 13),
        );
        iface.outputs.push(EntryIoSlot {
            symbol: out_sym,
            name: "bad_out".to_owned(),
            ty: sampler_ty,
            binding: EntryBinding::Location {
                location: 0,
                interp: None,
                sampling: None,
                second_blend_source: false,
            },
        });

        let mut diags = DiagnosticBag::new(32);
        assert!(
            emit_stage_module(
                &stage,
                &iface,
                naga::valid::Capabilities::default(),
                &Limits::default(),
                &mut diags,
            )
            .is_none()
        );
        let d = diags
            .as_slice()
            .iter()
            .find(|d| d.message.contains("non-layoutable"))
            .expect("expected non-layoutable output error");
        assert_eq!(d.code, DiagCode::InternalError);
        assert_eq!(d.file, "non_layoutable_out.fsh");
        assert_eq!(d.line, 4);
        assert_eq!(d.column, 7);

        // Empty struct with non-zero span must also be rejected (naga_type_layout returns `(span, 1)`).
        let sm_empty = make_source_map("empty_struct_out.fsh", &[(0, 40, 5, 1)]);
        let mut stage_empty = empty_stage(StageKind::Fragment);
        stage_empty.source_map = sm_empty;
        add_main_at(&mut stage_empty, Vec::new(), true, Span::new(0, 4));
        let mut iface_empty = empty_entry_interface(StageKind::Fragment);
        let u32_ty_empty = stage_empty.types.intern(Type::Scalar(ScalarTy::U32));
        let empty_struct_ty = stage_empty
            .types
            .intern(Type::Struct(crate::types::StructDef {
                name: Some("Empty".to_owned()),
                fields: Vec::new(),
                layout: None,
                size: 4,
                align: 1,
                is_interface_block: false,
            }));
        let empty_out_sym = add_global_at(
            &mut stage_empty,
            "empty_out",
            u32_ty_empty,
            SymbolKind::StageOutput,
            Span::new(8, 17),
        );
        iface_empty.outputs.push(EntryIoSlot {
            symbol: empty_out_sym,
            name: "empty_out".to_owned(),
            ty: empty_struct_ty,
            binding: EntryBinding::Location {
                location: 0,
                interp: None,
                sampling: None,
                second_blend_source: false,
            },
        });
        let mut empty_diags = DiagnosticBag::new(32);
        assert!(
            emit_stage_module(
                &stage_empty,
                &iface_empty,
                naga::valid::Capabilities::default(),
                &Limits::default(),
                &mut empty_diags,
            )
            .is_none()
        );
        let de = empty_diags
            .as_slice()
            .iter()
            .find(|d| d.message.contains("empty struct"))
            .expect("expected empty struct error");
        assert_eq!(de.code, DiagCode::InternalError);
        assert_eq!(de.file, "empty_struct_out.fsh");

        // Predicate rejects pointers, handles, empty structs, and depth > 32.
        let mut types = naga::UniqueArena::new();
        let f32_ty = types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Scalar(naga::Scalar::F32),
            },
            naga::Span::UNDEFINED,
        );
        let ptr_ty = types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Pointer {
                    base: f32_ty,
                    space: naga::AddressSpace::Function,
                },
            },
            naga::Span::UNDEFINED,
        );
        let vptr_ty = types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::ValuePointer {
                    size: None,
                    scalar: naga::Scalar::F32,
                    space: naga::AddressSpace::Function,
                },
            },
            naga::Span::UNDEFINED,
        );
        let samp_ty = types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Sampler { comparison: false },
            },
            naga::Span::UNDEFINED,
        );
        let empty_ty = types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Struct {
                    members: Vec::new(),
                    span: 4,
                },
            },
            naga::Span::UNDEFINED,
        );
        let mut deep_ty = f32_ty;
        for _ in 0..33 {
            deep_ty = types.insert(
                naga::Type {
                    name: None,
                    inner: naga::TypeInner::Array {
                        base: deep_ty,
                        size: naga::ArraySize::Constant(std::num::NonZeroU32::MIN),
                        stride: 4,
                    },
                },
                naga::Span::UNDEFINED,
            );
        }
        assert!(super::is_layoutable_entry_output_type(&types, f32_ty));
        assert!(!super::is_layoutable_entry_output_type(&types, ptr_ty));
        assert!(!super::is_layoutable_entry_output_type(&types, vptr_ty));
        assert!(!super::is_layoutable_entry_output_type(&types, samp_ty));
        assert!(!super::is_layoutable_entry_output_type(&types, empty_ty));
        assert!(!super::is_layoutable_entry_output_type(&types, deep_ty));
    }

    #[test]
    fn non_param_symbol_in_helper_params_fails_with_location() {
        let sm = make_source_map("bad_param.fsh", &[(0, 40, 9, 1)]);
        let mut stage = empty_stage(StageKind::Fragment);
        stage.source_map = sm;
        let main_id = add_main_at(&mut stage, Vec::new(), true, Span::new(0, 4));
        let iface = empty_entry_interface(StageKind::Fragment);
        let void_ty = stage.types.intern(Type::Void);
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let local_sym = add_symbol_at(
            &mut stage,
            "not_a_param",
            f32_ty,
            SymbolKind::Local,
            Span::new(10, 21),
        );
        let helper_id = add_fn_at(
            &mut stage,
            "helper",
            vec![(local_sym, crate::ast::ParamDir::In)],
            void_ty,
            Vec::new(),
            true,
            Span::new(5, 25),
        );
        let arg = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::F32(0.0)),
            f32_ty,
            Span::new(26, 29),
        );
        let call = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(helper_id),
                args: vec![arg],
            },
            void_ty,
            Span::new(25, 30),
        );
        let st = add_stmt_at(&mut stage, HirStmtKind::Expr(call), Span::new(25, 30));
        stage.functions.get_mut(main_id).body = vec![st];

        let mut diags = DiagnosticBag::new(32);
        assert!(
            emit_stage_module(
                &stage,
                &iface,
                naga::valid::Capabilities::default(),
                &Limits::default(),
                &mut diags
            )
            .is_none()
        );
        let d = diags
            .as_slice()
            .iter()
            .find(|d| d.message.contains("non-parameter symbol kind"))
            .expect("expected non-parameter symbol kind error");
        assert_eq!(d.code, DiagCode::InternalError);
        assert_eq!(d.file, "bad_param.fsh");
        assert_eq!(d.line, 9);
        assert_eq!(d.column, 11);
    }

    #[test]
    fn stage_with_preexisting_error_is_refused_by_emit_stage_module() {
        let sm = make_source_map("prior_err.fsh", &[(0, 30, 2, 1)]);
        let mut stage = empty_stage(StageKind::Fragment);
        stage.source_map = sm;
        add_main_at(&mut stage, Vec::new(), true, Span::new(0, 4));
        let iface = empty_entry_interface(StageKind::Fragment);
        stage.diagnostics.push(crate::diag::Diagnostic::new(
            crate::diag::Severity::Error,
            DiagCode::TypeMismatch,
            Some(StageKind::Fragment),
            Some(&stage.source_map),
            Some(Span::new(5, 10)),
            "prior semantic error",
        ));

        let mut diags = DiagnosticBag::new(32);
        let result = emit_stage_module(
            &stage,
            &iface,
            naga::valid::Capabilities::default(),
            &Limits::default(),
            &mut diags,
        );
        assert!(result.is_none());
        assert_eq!(diags.as_slice().len(), 1);
        let d = &diags.as_slice()[0];
        assert_eq!(d.code, DiagCode::TypeMismatch);
        assert_eq!(d.file, "prior_err.fsh");
        assert_eq!(d.line, 2);
        assert_eq!(d.column, 6);
    }

    #[test]
    fn compute_partial_zero_workgroup_size_fails() {
        let sm = make_source_map("zero_wg.csh", &[(0, 20, 3, 1)]);
        let mut stage = empty_stage(StageKind::Compute);
        stage.source_map = sm;
        add_main_at(&mut stage, Vec::new(), true, Span::new(2, 8));
        stage.compute_layout = Some(ComputeLayout {
            local_size: [1, 1, 1],
        });
        let mut iface = empty_entry_interface(StageKind::Compute);
        iface.workgroup_size = [8, 0, 1];

        let mut diags = DiagnosticBag::new(32);
        let result = emit_stage_module(
            &stage,
            &iface,
            naga::valid::Capabilities::default(),
            &Limits::default(),
            &mut diags,
        );
        assert!(result.is_none());
        let d = &diags.as_slice()[0];
        assert_eq!(d.code, DiagCode::InvalidLayoutQualifier);
        assert!(d.message.contains("non-zero"));
        assert_eq!(d.file, "zero_wg.csh");
        assert_eq!(d.line, 3);
        assert_eq!(d.column, 3);
    }

    #[test]
    fn subgroup_mask_entry_builtins_and_unlowered_reads_fail_with_location() {
        let cases = [
            ("gl_SubgroupEqMask", BuiltinVar::SubgroupEqMask),
            ("gl_SubgroupGeMask", BuiltinVar::SubgroupGeMask),
            ("gl_SubgroupGtMask", BuiltinVar::SubgroupGtMask),
            ("gl_SubgroupLeMask", BuiltinVar::SubgroupLeMask),
            ("gl_SubgroupLtMask", BuiltinVar::SubgroupLtMask),
        ];

        for (name, bv) in cases {
            let sm = make_source_map("subgroup_mask.csh", &[(0, 40, 4, 1)]);
            let mut stage = empty_stage(StageKind::Compute);
            stage.source_map = sm;
            add_main_at(&mut stage, Vec::new(), true, Span::new(0, 4));
            let mut iface = empty_entry_interface(StageKind::Compute);
            let uvec4_ty = stage.types.intern(Type::Vector {
                scalar: ScalarTy::U32,
                size: VecSize::Four,
            });
            let sym = add_global_at(
                &mut stage,
                name,
                uvec4_ty,
                SymbolKind::Builtin(bv),
                Span::new(6, 20),
            );
            iface.inputs.push(EntryIoSlot {
                symbol: sym,
                name: name.to_owned(),
                ty: uvec4_ty,
                binding: EntryBinding::BuiltIn(bv),
            });

            let mut diags = DiagnosticBag::new(32);
            assert!(
                emit_stage_module(
                    &stage,
                    &iface,
                    naga::valid::Capabilities::SUBGROUP,
                    &Limits::default(),
                    &mut diags,
                )
                .is_none(),
                "{name} must not emit silently"
            );
            let d = &diags.as_slice()[0];
            assert_eq!(d.code, DiagCode::UnsupportedFeature);
            assert!(d.message.contains(name));
            assert_eq!(d.file, "subgroup_mask.csh");
            assert_eq!(d.line, 4);
            assert_eq!(d.column, 7);
        }

        // Also reject an unlowered Subgroup*Mask read even if not listed in entry.inputs.
        let sm = make_source_map("subgroup_read.csh", &[(0, 40, 5, 1)]);
        let mut stage = empty_stage(StageKind::Compute);
        stage.source_map = sm;
        let main_id = add_main_at(&mut stage, Vec::new(), true, Span::new(0, 4));
        let iface = empty_entry_interface(StageKind::Compute);
        let uvec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Four,
        });
        let mask_sym = add_global_at(
            &mut stage,
            "gl_SubgroupEqMask",
            uvec4_ty,
            SymbolKind::Builtin(BuiltinVar::SubgroupEqMask),
            Span::new(4, 21),
        );
        let read_expr = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(mask_sym),
            uvec4_ty,
            Span::new(10, 27),
        );
        let st = add_stmt_at(&mut stage, HirStmtKind::Expr(read_expr), Span::new(10, 27));
        stage.functions.get_mut(main_id).body = vec![st];

        let mut diags = DiagnosticBag::new(32);
        assert!(
            emit_stage_module(
                &stage,
                &iface,
                naga::valid::Capabilities::SUBGROUP,
                &Limits::default(),
                &mut diags,
            )
            .is_none()
        );
        let d = &diags.as_slice()[0];
        assert_eq!(d.code, DiagCode::UnsupportedFeature);
        assert!(d.message.contains("gl_SubgroupEqMask"));
        assert_eq!(d.file, "subgroup_read.csh");
        assert_eq!(d.line, 5);
        assert_eq!(d.column, 11);
    }

    #[test]
    fn entry_slot_emit_type_error_in_build_entry_function_fails() {
        // Backing global is constructible `u32` so only build_entry_function's emit_type(Void) errors.
        let sm = make_source_map("slot_type_err.fsh", &[(0, 40, 3, 1)]);
        let mut stage = empty_stage(StageKind::Fragment);
        stage.source_map = sm;
        add_main_at(&mut stage, Vec::new(), true, Span::new(0, 4));
        let mut iface = empty_entry_interface(StageKind::Fragment);
        let u32_ty = stage.types.intern(Type::Scalar(ScalarTy::U32));
        let void_ty = stage.types.intern(Type::Void);
        let in_sym = add_global_at(
            &mut stage,
            "bad_slot",
            u32_ty,
            SymbolKind::StageInput,
            Span::new(6, 14),
        );
        iface.inputs.push(EntryIoSlot {
            symbol: in_sym,
            name: "bad_slot".to_owned(),
            ty: void_ty,
            binding: EntryBinding::Location {
                location: 0,
                interp: Some(Interpolation::Flat),
                sampling: None,
                second_blend_source: false,
            },
        });

        let mut diags = DiagnosticBag::new(32);
        let result = emit_stage_module(
            &stage,
            &iface,
            naga::valid::Capabilities::default(),
            &Limits::default(),
            &mut diags,
        );
        assert!(result.is_none());
        let d = diags
            .as_slice()
            .iter()
            .find(|d| d.message.contains("void"))
            .expect("expected drained ModuleContext emit_type error from build_entry_function");
        assert_eq!(d.code, DiagCode::InternalError);
        assert_eq!(d.file, "slot_type_err.fsh");
    }

    #[test]
    fn struct_containing_sampler_return_type_fails_and_void_return_succeeds() {
        let sm = make_source_map("opaque_ret.fsh", &[(0, 60, 5, 1)]);
        let mut stage = empty_stage(StageKind::Fragment);
        stage.source_map = sm.clone();
        let main_id = add_main_at(&mut stage, Vec::new(), true, Span::new(0, 4));
        let iface = empty_entry_interface(StageKind::Fragment);
        let sampler_ty = stage.types.intern(Type::CombinedSampler {
            dim: crate::types::ImageDim::D2,
            arrayed: false,
            multisampled: false,
            shadow: false,
            kind: crate::types::SampledKind::Float,
        });
        let box_ty = stage.types.intern(Type::Struct(crate::types::StructDef {
            name: Some("SamplerBox".to_owned()),
            fields: vec![crate::types::StructFieldTy::plain("tex", sampler_ty)],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));
        let bad_fn = add_fn_at(
            &mut stage,
            "make_box",
            Vec::new(),
            box_ty,
            Vec::new(),
            true,
            Span::new(10, 20),
        );
        let call_bad = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::User(bad_fn),
                args: Vec::new(),
            },
            box_ty,
            Span::new(22, 32),
        );
        let st_bad = add_stmt_at(&mut stage, HirStmtKind::Expr(call_bad), Span::new(22, 32));
        stage.functions.get_mut(main_id).body = vec![st_bad];

        let mut diags = DiagnosticBag::new(32);
        assert!(
            emit_stage_module(
                &stage,
                &iface,
                naga::valid::Capabilities::default(),
                &Limits::default(),
                &mut diags,
            )
            .is_none()
        );
        let d = &diags.as_slice()[0];
        assert_eq!(d.code, DiagCode::InternalError);
        assert!(d.message.contains("non-constructible return type"));
        assert_eq!(d.file, "opaque_ret.fsh");
        assert_eq!(d.line, 5);
        assert_eq!(d.column, 11);

        // A helper returning `void` must NOT be treated as opaque.
        let mut ok_stage = empty_stage(StageKind::Fragment);
        ok_stage.source_map = sm;
        let ok_main = add_main_at(&mut ok_stage, Vec::new(), true, Span::new(0, 4));
        let ok_iface = empty_entry_interface(StageKind::Fragment);
        let void_ty = ok_stage.types.intern(Type::Void);
        let ok_fn = add_fn_at(
            &mut ok_stage,
            "noop_void",
            Vec::new(),
            void_ty,
            Vec::new(),
            true,
            Span::new(10, 20),
        );
        let call_ok = add_expr_at(
            &mut ok_stage,
            HirExprKind::Call {
                target: CallTarget::User(ok_fn),
                args: Vec::new(),
            },
            void_ty,
            Span::new(22, 33),
        );
        let st_ok = add_stmt_at(&mut ok_stage, HirStmtKind::Expr(call_ok), Span::new(22, 33));
        ok_stage.functions.get_mut(ok_main).body = vec![st_ok];

        let mut ok_diags = DiagnosticBag::new(32);
        let stage_mod = emit_stage_module(
            &ok_stage,
            &ok_iface,
            naga::valid::Capabilities::default(),
            &Limits::default(),
            &mut ok_diags,
        )
        .expect("void helper function must emit and validate");
        assert!(ok_diags.is_empty());
        validate_all_backends(&stage_mod.module, BackendCheckOpts::default());
    }

    #[test]
    fn cyclic_hir_expr_in_callee_walk_fails_with_location() {
        let sm = make_source_map("cycle_expr.fsh", &[(0, 40, 7, 1)]);
        let mut stage = empty_stage(StageKind::Fragment);
        stage.source_map = sm;
        let main_id = add_main_at(&mut stage, Vec::new(), true, Span::new(0, 4));
        let iface = empty_entry_interface(StageKind::Fragment);
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let placeholder = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::F32(0.0)),
            f32_ty,
            Span::new(8, 12),
        );
        stage.exprs.get_mut(placeholder).kind = HirExprKind::Unary {
            op: crate::ast::UnaryOp::Neg,
            operand: placeholder,
        };
        let st = add_stmt_at(&mut stage, HirStmtKind::Expr(placeholder), Span::new(8, 12));
        stage.functions.get_mut(main_id).body = vec![st];

        let mut diags = DiagnosticBag::new(32);
        assert!(
            emit_stage_module(
                &stage,
                &iface,
                naga::valid::Capabilities::default(),
                &Limits::default(),
                &mut diags,
            )
            .is_none()
        );
        let d = &diags.as_slice()[0];
        assert_eq!(d.code, DiagCode::InternalError);
        assert!(d.message.contains("cycle"));
        assert_eq!(d.file, "cycle_expr.fsh");
        assert_eq!(d.line, 7);
        assert_eq!(d.column, 9);
    }
}
