use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{AssignOp, BinaryOp, MemoryQual, ParamDir, UnaryOp};
use crate::diag::{DiagCode, DiagnosticBag, Severity};
use crate::env::{Environment, GeometryFoldConfig};
use crate::hir::{
    CallTarget, Coercion, GeomInputPrim, GeomOutputPrim, GeometryLayout, HirExpr, HirExprId,
    HirExprKind, HirFuncId, HirFunction, HirStmt, HirStmtId, HirStmtKind, TypedProgram, TypedStage,
};
use crate::hir_walk::{
    self, BlockMemberExpand, HirCloneHooks, HirStmtChildMut, HirWalkError, ReachableRoots,
    SymbolUseScope,
};
use crate::limits::Limits;
use crate::lower::hir_build::HirBuilder;
use crate::result::{
    GeometryFoldReflection, ProgramReflection, StorageBufferReflection, UsedResources,
};
use crate::sema::layout::{align_up_u32, make_host_type, query_type_layout};
use crate::span::{OriginSegment, Span};
use crate::stage::{Profile, StageKind, StageMask};
use crate::sym::{
    BindingSpec, BuiltinFn, BuiltinVar, ConstValue, FunctionSig, ParamSig, Symbol, SymbolId,
    SymbolKind,
};
use crate::types::{
    ArraySize, ImageFormat, LayoutRule, ScalarTy, StructDef, StructFieldTy, Type, TypeArena,
    TypeId, VecSize,
};

const MAX_GEOMETRY_INVOCATIONS: u32 = 32;
const MAX_WALK_DEPTH: usize = 256;
const PULL_BLOCK_NAME: &str = "_gf_VertexPullBlock";

pub(crate) fn lower_geometry_fold(
    program: &mut TypedProgram,
    reflection: &mut ProgramReflection,
    used: &mut UsedResources,
    env: &Environment,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) {
    if !program.stages.contains_key(&StageKind::Geometry) {
        return;
    }

    if diags.has_errors() {
        return;
    }

    let Some(geom) = program.stages.remove(&StageKind::Geometry) else {
        return;
    };

    if geom
        .diagnostics
        .iter()
        .any(|d| d.severity == Severity::Error)
    {
        return;
    }

    let Some(cfg) = env.geometry.as_ref() else {
        diags.stage_error(
            &geom,
            DiagCode::UnsupportedStage,
            None,
            "geometry stage present but geometry folding is not configured",
        );
        return;
    };

    if !program.stages.contains_key(&StageKind::Vertex) {
        diags.stage_error(
            &geom,
            DiagCode::MissingEntryPoint,
            None,
            "geometry stage requires a vertex stage to fold into",
        );
        return;
    }

    let Some(layout) = geom.geometry_layout else {
        diags.stage_error(
            &geom,
            DiagCode::InvalidLayoutQualifier,
            None,
            "geometry stage is missing input/output layout qualifiers",
        );
        return;
    };

    let Some((tris_per_inv, invocations, max_triangles)) =
        validate_geometry_limits(layout, cfg, limits, &geom, diags)
    else {
        return;
    };

    let Some(geom_entry) = geom.entry else {
        diags.stage_error(
            &geom,
            DiagCode::MissingEntryPoint,
            None,
            "geometry stage is missing entry point `main`",
        );
        return;
    };

    let Some(vert) = program.stages.get_mut(&StageKind::Vertex) else {
        return;
    };

    if vert
        .diagnostics
        .iter()
        .any(|d| d.severity == Severity::Error)
    {
        return;
    }

    let Some(vert_entry) = vert.entry else {
        diags.stage_error(
            vert,
            DiagCode::MissingEntryPoint,
            None,
            "vertex stage is missing entry point `main`",
        );
        return;
    };

    fold_stages(
        vert,
        vert_entry,
        geom,
        geom_entry,
        layout,
        cfg,
        tris_per_inv,
        invocations,
        max_triangles,
        reflection,
        used,
        limits,
        diags,
    );
}

fn validate_geometry_limits(
    layout: GeometryLayout,
    cfg: &GeometryFoldConfig,
    limits: &Limits,
    geom: &TypedStage,
    diags: &mut DiagnosticBag,
) -> Option<(u32, u32, u32)> {
    let report = |diags: &mut DiagnosticBag, msg: String| {
        diags.stage_error(geom, DiagCode::GeometryLimitExceeded, None, msg);
    };

    if cfg.vertices_per_emitted_primitive == 0 {
        report(
            diags,
            "geometry fold vertices_per_emitted_primitive must be at least 1".to_owned(),
        );
        return None;
    }

    if layout.max_vertices == 0 || layout.max_vertices > limits.max_geometry_vertices {
        report(
            diags,
            format!(
                "geometry max_vertices {} exceeds allowed range 1..={}",
                layout.max_vertices, limits.max_geometry_vertices
            ),
        );
        return None;
    }

    if layout.invocations == 0 || layout.invocations > MAX_GEOMETRY_INVOCATIONS {
        report(
            diags,
            format!(
                "geometry invocations {} exceeds allowed range 1..={}",
                layout.invocations, MAX_GEOMETRY_INVOCATIONS
            ),
        );
        return None;
    }
    let invocations = layout.invocations;

    // WARN(spec-reading): triangle_strip yields max_vertices-2, line_strip yields 2*(max_vertices-1), and points yield 2*max_vertices triangles per invocation (capped at 32 invocations), GLSL 4.60 §4.4.1.2, §4.4.2.2
    let tris_per_inv = match layout.output_prim {
        GeomOutputPrim::TriangleStrip => {
            if layout.max_vertices < 3 {
                report(
                    diags,
                    format!(
                        "triangle_strip geometry shader requires max_vertices >= 3, got {}",
                        layout.max_vertices
                    ),
                );
                return None;
            }
            layout.max_vertices - 2
        }
        GeomOutputPrim::LineStrip => {
            if layout.max_vertices < 2 {
                report(
                    diags,
                    format!(
                        "line_strip geometry shader requires max_vertices >= 2, got {}",
                        layout.max_vertices
                    ),
                );
                return None;
            }
            match (layout.max_vertices - 1).checked_mul(2) {
                Some(n) => n,
                None => {
                    report(
                        diags,
                        "geometry line_strip triangle count overflowed".to_owned(),
                    );
                    return None;
                }
            }
        }
        GeomOutputPrim::Points => match layout.max_vertices.checked_mul(2) {
            Some(n) => n,
            None => {
                report(
                    diags,
                    "geometry points triangle count overflowed".to_owned(),
                );
                return None;
            }
        },
    };

    let Some(max_triangles) = tris_per_inv.checked_mul(invocations) else {
        report(diags, "geometry total triangle count overflowed".to_owned());
        return None;
    };

    if max_triangles == 0 {
        report(diags, "geometry shader produces zero triangles".to_owned());
        return None;
    }

    Some((tris_per_inv, invocations, max_triangles))
}

#[derive(Clone, Copy)]
struct CommonTypes {
    void: TypeId,
    bool_ty: TypeId,
    i32_ty: TypeId,
    u32_ty: TypeId,
    f32_ty: TypeId,
    vec2_ty: TypeId,
    vec4_ty: TypeId,
}

impl CommonTypes {
    fn intern(types: &mut TypeArena) -> Self {
        Self {
            void: types.intern(Type::Void),
            bool_ty: types.scalar(ScalarTy::Bool),
            i32_ty: types.scalar(ScalarTy::I32),
            u32_ty: types.scalar(ScalarTy::U32),
            f32_ty: types.scalar(ScalarTy::F32),
            vec2_ty: types.vec(ScalarTy::F32, VecSize::Two),
            vec4_ty: types.vec(ScalarTy::F32, VecSize::Four),
        }
    }
}

struct VsOutputInfo {
    orig_name: String,
    block_name: Option<String>,
    location: Option<u32>,
    component: Option<u32>,
    ty: TypeId,
    sym: SymbolId,
}

struct PullFieldInfo {
    target_sym: SymbolId,
    target_ty: TypeId,
    stored_ty: TypeId,
    needs_bool_conv: bool,
    field_index: u32,
}

struct GsInputEntry {
    old_sym: SymbolId,
    sym: SymbolId,
    name: String,
    block_name: Option<String>,
    location: Option<u32>,
    component: Option<u32>,
    elem_ty: TypeId,
    geom_span: Span,
    shifted_span: Span,
}

struct GsInputBinding {
    gs_array_sym: SymbolId,
    gs_elem_ty: TypeId,
    vs_out_field: Option<u32>,
    vs_out_ty: Option<TypeId>,
    name: String,
    span: Span,
}

struct GsOutputBinding {
    work_sym: SymbolId,
    final_sym: SymbolId,
    ty: TypeId,
    field_index: u32,
}

struct StripGlobals {
    geom_out_ty: TypeId,
    strip_count: SymbolId,
    emitted_tris: SymbolId,
    want_tri: SymbolId,
    want_corner: SymbolId,
    primary: SymbolId,
    ring0: Option<SymbolId>,
    ring1: Option<SymbolId>,
    chosen: SymbolId,
    found: SymbolId,
}

struct GlInBinding {
    sym: SymbolId,
    elem_ty: TypeId,
    field_copies: Vec<GlInFieldCopy>,
    unsupported_fields: BTreeSet<u32>,
}

struct GlInFieldCopy {
    input_index: u32,
    output_index: u32,
    input_ty: TypeId,
    output_ty: TypeId,
    array_prefix: Option<(u32, TypeId)>,
}

#[allow(clippy::too_many_arguments)]
fn fold_stages(
    vert: &mut TypedStage,
    vert_entry: HirFuncId,
    geom: TypedStage,
    geom_entry: HirFuncId,
    layout: GeometryLayout,
    cfg: &GeometryFoldConfig,
    tris_per_inv: u32,
    invocations: u32,
    max_triangles: u32,
    reflection: &mut ProgramReflection,
    used: &mut UsedResources,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) {
    let span_offset = merge_stage_metadata(vert, &geom, diags);
    let ct = CommonTypes::intern(&mut vert.types);
    let input_verts = layout.input_prim.vertex_count();

    let orig_vs_funcs: Vec<HirFuncId> = vert.functions.iter().map(|(id, _)| id).collect();

    let (pulled_fields, pull_block_sym) =
        prepare_vertex_inputs(vert, &orig_vs_funcs, cfg, limits, diags);

    let vs_outputs = demote_vertex_outputs(vert);

    let vs_builtins =
        rewrite_vertex_builtins(vert, &orig_vs_funcs, ct, cfg.source_instance_index, diags);

    vert.functions[vert_entry].name = "_gf_vs_main".to_owned();
    let vs_main_sig = vert.functions[vert_entry].sig;
    vert.symbols.func_sigs[vs_main_sig].name = "_gf_vs_main".to_owned();
    vert.functions[vert_entry].reachable = true;

    let max_type_depth = limits.max_type_depth.saturating_add(8);
    let mut type_cache: BTreeMap<TypeId, TypeId> = BTreeMap::new();
    let mut gs_sym_map: BTreeMap<SymbolId, SymbolId> = BTreeMap::new();
    let mut gs_iface_member_map: BTreeMap<SymbolId, (SymbolId, u32)> = BTreeMap::new();

    let mut gl_in_binding: Option<GlInBinding> = None;
    let mut gs_input_entries: Vec<GsInputEntry> = Vec::new();
    let mut gs_output_entries: Vec<(SymbolId, SymbolId, TypeId)> = Vec::new();
    let mut gs_pos_sym: Option<SymbolId> = None;
    let mut gs_builtin_outputs = BTreeMap::new();
    let mut gs_prim_id_in_sym: Option<SymbolId> = None;
    let mut gs_invocation_id_sym: Option<SymbolId> = None;

    let mut gs_output_work_blocks: BTreeMap<SymbolId, SymbolId> = BTreeMap::new();
    let mut gs_output_final_blocks: BTreeMap<SymbolId, SymbolId> = BTreeMap::new();

    // Collect reachable geometry functions and referenced symbols before planning transfers.
    let reachable_gs_funcs: Vec<_> = match hir_walk::resolve_reachable_func_ids(
        &geom,
        ReachableRoots::LiveFromEntryOrFallback,
        true,
    ) {
        Ok(funcs) => funcs.into_iter().collect(),
        Err(err) => {
            err.report_for_stage(&geom, Some("geometry folding"), None, diags);
            vec![geom_entry]
        }
    };
    let used_geom_syms = collect_used_geom_symbols(&geom, &reachable_gs_funcs, diags);

    let existing_vert_names: BTreeSet<String> = vert
        .globals
        .iter()
        .map(|&id| vert.symbols.symbols[id].name.clone())
        .collect();

    let mut pass1_syms: Vec<SymbolId> = Vec::new();
    let mut seen_pass1: BTreeSet<SymbolId> = BTreeSet::new();
    for &old_sym_id in &geom.globals {
        if seen_pass1.insert(old_sym_id) {
            pass1_syms.push(old_sym_id);
        }
    }
    for (old_sym_id, old_sym) in geom.symbols.symbols.iter() {
        if !seen_pass1.contains(&old_sym_id)
            && !matches!(
                old_sym.kind,
                SymbolKind::Local
                    | SymbolKind::Param { .. }
                    | SymbolKind::Const(_)
                    | SymbolKind::UniformBlockMember { .. }
                    | SymbolKind::StorageBlockMember { .. }
                    | SymbolKind::InterfaceBlockMember { .. }
            )
            && seen_pass1.insert(old_sym_id)
        {
            pass1_syms.push(old_sym_id);
        }
    }

    for old_sym_id in pass1_syms {
        let old_sym = &geom.symbols.symbols[old_sym_id];
        if matches!(
            old_sym.kind,
            SymbolKind::UniformBlockMember { .. }
                | SymbolKind::StorageBlockMember { .. }
                | SymbolKind::InterfaceBlockMember { .. }
        ) {
            continue;
        }
        let imported_ty = import_geom_type(
            &geom,
            vert,
            old_sym.ty,
            &mut type_cache,
            max_type_depth,
            old_sym.span,
            diags,
        );
        let shifted_span = shift_span(old_sym.span, span_offset);

        if matches!(old_sym.kind, SymbolKind::Builtin(BuiltinVar::GlIn))
            || matches!(old_sym.kind, SymbolKind::StageInput) && old_sym.name == "gl_in"
        {
            let Type::Array {
                elem: elem_ty,
                size: ArraySize::Constant(len),
                ..
            } = *vert.types.get(imported_ty)
            else {
                report_symbol_error(
                    &geom,
                    old_sym_id,
                    DiagCode::InternalError,
                    "geometry fold: `gl_in` must have a resolved fixed array type",
                    diags,
                );
                return;
            };
            if len != input_verts || !matches!(vert.types.get(elem_ty), Type::Struct(_)) {
                report_symbol_error(
                    &geom,
                    old_sym_id,
                    DiagCode::InternalError,
                    "geometry fold: `gl_in` does not match its input primitive",
                    diags,
                );
                return;
            }
            let sym = HirBuilder::new(vert).private_global("_gf_gl_in", imported_ty, shifted_span);
            gs_sym_map.insert(old_sym_id, sym);
            gl_in_binding = Some(GlInBinding {
                sym,
                elem_ty,
                field_copies: Vec::new(),
                unsupported_fields: BTreeSet::new(),
            });
            continue;
        }

        match &old_sym.kind {
            SymbolKind::UniformLoose => {
                if let Some(existing) = find_vert_global(vert, |s| {
                    matches!(s.kind, SymbolKind::UniformLoose) && s.name == old_sym.name
                }) {
                    gs_sym_map.insert(old_sym_id, existing);
                } else {
                    let const_init = old_sym.const_init.as_ref().map(|c| {
                        import_geom_const(
                            &geom,
                            vert,
                            c,
                            &mut type_cache,
                            max_type_depth,
                            old_sym.span,
                            diags,
                        )
                    });
                    let mut sym = Symbol::new(
                        old_sym.name.clone(),
                        imported_ty,
                        SymbolKind::UniformLoose,
                        shifted_span,
                    );
                    sym.binding = old_sym.binding;
                    sym.memory = old_sym.memory;
                    sym.is_push_constant = old_sym.is_push_constant;
                    sym.const_init = const_init;
                    let new_sym = HirBuilder::new(vert).global(sym);
                    gs_sym_map.insert(old_sym_id, new_sym);
                }
            }
            SymbolKind::UniformBlock { block_name } => {
                if let Some(existing) = find_vert_global(vert, |s| match &s.kind {
                    SymbolKind::UniformBlock { block_name: bn } => {
                        bn == block_name || same_explicit_binding(s.binding, old_sym.binding)
                    }
                    _ => false,
                }) {
                    gs_sym_map.insert(old_sym_id, existing);
                } else {
                    let mut sym = Symbol::new(
                        old_sym.name.clone(),
                        imported_ty,
                        SymbolKind::UniformBlock {
                            block_name: block_name.clone(),
                        },
                        shifted_span,
                    );
                    sym.binding = old_sym.binding;
                    sym.memory = old_sym.memory;
                    sym.is_push_constant = old_sym.is_push_constant;
                    let new_sym = HirBuilder::new(vert).global(sym);
                    gs_sym_map.insert(old_sym_id, new_sym);
                }
            }
            SymbolKind::StorageBlock { block_name } => {
                if let Some(existing) = find_vert_global(vert, |s| match &s.kind {
                    SymbolKind::StorageBlock { block_name: bn } => {
                        bn == block_name || same_explicit_binding(s.binding, old_sym.binding)
                    }
                    _ => false,
                }) {
                    if pull_block_sym == Some(existing) && block_name != PULL_BLOCK_NAME {
                        diags.stage_error(
                            &geom,
                            DiagCode::InvalidLayoutQualifier,
                            Some(old_sym.span),
                            format!(
                                "user storage buffer `{}` at ({}, {}) conflicts with geometry-fold vertex pull buffer",
                                old_sym.name, cfg.vertex_pull_set, cfg.vertex_pull_binding
                            ),
                        );
                    } else {
                        let m = &mut vert.symbols.symbols[existing].memory;
                        m.readonly &= old_sym.memory.readonly;
                        m.writeonly &= old_sym.memory.writeonly;
                        m.coherent |= old_sym.memory.coherent;
                        m.volatile |= old_sym.memory.volatile;
                    }
                    gs_sym_map.insert(old_sym_id, existing);
                } else {
                    let mut sym = Symbol::new(
                        old_sym.name.clone(),
                        imported_ty,
                        SymbolKind::StorageBlock {
                            block_name: block_name.clone(),
                        },
                        shifted_span,
                    );
                    sym.binding = old_sym.binding;
                    sym.memory = old_sym.memory;
                    let new_sym = HirBuilder::new(vert).global(sym);
                    gs_sym_map.insert(old_sym_id, new_sym);
                }
            }
            SymbolKind::CombinedSampler | SymbolKind::TextureHandle | SymbolKind::SamplerHandle => {
                let kind = old_sym.kind.clone();
                if let Some(existing) = find_vert_global(vert, |s| {
                    s.kind == kind
                        && (s.name == old_sym.name
                            || same_explicit_binding(s.binding, old_sym.binding))
                }) {
                    gs_sym_map.insert(old_sym_id, existing);
                } else {
                    let mut sym =
                        Symbol::new(old_sym.name.clone(), imported_ty, kind, shifted_span);
                    sym.binding = old_sym.binding;
                    sym.memory = old_sym.memory;
                    let new_sym = HirBuilder::new(vert).global(sym);
                    gs_sym_map.insert(old_sym_id, new_sym);
                }
            }
            SymbolKind::StorageImage => {
                if let Some(existing) = find_vert_global(vert, |s| {
                    matches!(s.kind, SymbolKind::StorageImage)
                        && (s.name == old_sym.name
                            || same_explicit_binding(s.binding, old_sym.binding))
                }) {
                    merge_storage_image_symbol(vert, existing, imported_ty, old_sym.memory);
                    gs_sym_map.insert(old_sym_id, existing);
                } else {
                    let mut sym = Symbol::new(
                        old_sym.name.clone(),
                        imported_ty,
                        SymbolKind::StorageImage,
                        shifted_span,
                    );
                    sym.binding = old_sym.binding;
                    sym.memory = old_sym.memory;
                    let new_sym = HirBuilder::new(vert).global(sym);
                    gs_sym_map.insert(old_sym_id, new_sym);
                }
            }
            SymbolKind::Const(val) => {
                let new_val = import_geom_const(
                    &geom,
                    vert,
                    val,
                    &mut type_cache,
                    max_type_depth,
                    old_sym.span,
                    diags,
                );
                let name = if existing_vert_names.contains(&old_sym.name) {
                    format!("_gf_gs_{}", old_sym.name)
                } else {
                    old_sym.name.clone()
                };
                let mut sym = Symbol::new(
                    name,
                    imported_ty,
                    SymbolKind::Const(new_val.clone()),
                    shifted_span,
                );
                sym.const_init = Some(new_val);
                let new_sym = HirBuilder::new(vert).global(sym);
                gs_sym_map.insert(old_sym_id, new_sym);
            }
            SymbolKind::GlobalPrivate | SymbolKind::WorkgroupShared => {
                let const_init = old_sym.const_init.as_ref().map(|c| {
                    import_geom_const(
                        &geom,
                        vert,
                        c,
                        &mut type_cache,
                        max_type_depth,
                        old_sym.span,
                        diags,
                    )
                });
                let name = if existing_vert_names.contains(&old_sym.name) {
                    format!("_gf_gs_{}", old_sym.name)
                } else {
                    old_sym.name.clone()
                };
                let mut sym =
                    Symbol::new(name, imported_ty, SymbolKind::GlobalPrivate, shifted_span);
                sym.precise = old_sym.precise;
                sym.const_init = const_init;
                let new_sym = HirBuilder::new(vert).global(sym);
                gs_sym_map.insert(old_sym_id, new_sym);
            }
            SymbolKind::StageInput => {
                let sized_ty = size_outer_array(imported_ty, input_verts, &mut vert.types);
                // Non-arrayed unnamed input blocks keep their struct type directly.
                let elem_ty = vert.types.get(sized_ty).elem_ty().unwrap_or(sized_ty);
                let block_name = match vert.types.get(elem_ty) {
                    Type::Struct(def) if def.is_interface_block => def.name.clone(),
                    _ => None,
                };
                let priv_name = format!("_gf_gs_in_{}", old_sym.name);
                let sym = HirBuilder::new(vert).private_global(priv_name, sized_ty, shifted_span);
                gs_sym_map.insert(old_sym_id, sym);
                gs_input_entries.push(GsInputEntry {
                    old_sym: old_sym_id,
                    sym,
                    name: old_sym.name.clone(),
                    block_name,
                    location: old_sym.binding.location,
                    component: old_sym.binding.component,
                    elem_ty,
                    geom_span: old_sym.span,
                    shifted_span,
                });
            }
            SymbolKind::StageOutput => {
                let mut final_def = Symbol::new(
                    old_sym.name.clone(),
                    imported_ty,
                    SymbolKind::StageOutput,
                    shifted_span,
                );
                final_def.binding = old_sym.binding;
                final_def.interp = old_sym.interp;
                final_def.sampling = old_sym.sampling;
                final_def.invariant = old_sym.invariant;
                final_def.precise = old_sym.precise;
                final_def.patch = old_sym.patch;
                let final_sym = HirBuilder::new(vert).global(final_def);
                let work_name = format!("_gf_gs_out_{}", old_sym.name);
                let work_sym =
                    HirBuilder::new(vert).private_global(work_name, imported_ty, shifted_span);
                gs_sym_map.insert(old_sym_id, work_sym);
                gs_output_work_blocks.insert(old_sym_id, work_sym);
                gs_output_final_blocks.insert(old_sym_id, final_sym);
                gs_output_entries.push((work_sym, final_sym, imported_ty));
            }
            SymbolKind::Builtin(bvar) => match *bvar {
                BuiltinVar::Position => {
                    let sym = *gs_pos_sym.get_or_insert_with(|| {
                        HirBuilder::new(vert).private_global(
                            "_gf_gs_position",
                            ct.vec4_ty,
                            shifted_span,
                        )
                    });
                    gs_sym_map.insert(old_sym_id, sym);
                }
                BuiltinVar::PointSize
                | BuiltinVar::ClipDistance
                | BuiltinVar::CullDistance
                | BuiltinVar::FrontColor
                | BuiltinVar::BackColor
                | BuiltinVar::FrontSecondaryColor
                | BuiltinVar::BackSecondaryColor
                    if used_geom_syms.contains(&old_sym_id) =>
                {
                    let work = gs_builtin_outputs
                        .entry(*bvar)
                        .or_insert_with(|| {
                            let output_span = match hir_walk::find_authored_symbol_use_span(
                                &geom,
                                old_sym_id,
                                SymbolUseScope::Reachable,
                            ) {
                                Ok(span) => shift_span(span.unwrap_or(old_sym.span), span_offset),
                                Err(err) => {
                                    err.report_for_stage(
                                        &geom,
                                        Some("geometry folding"),
                                        Some(old_sym.span),
                                        diags,
                                    );
                                    shifted_span
                                }
                            };
                            let (work_name, field_name) = match bvar {
                                BuiltinVar::PointSize => {
                                    ("_gf_gs_point_size".to_owned(), "_gf_point_size")
                                }
                                BuiltinVar::ClipDistance => {
                                    ("_gf_gs_clip_distance".to_owned(), "_gf_clip_dist")
                                }
                                BuiltinVar::CullDistance => {
                                    ("_gf_gs_cull_distance".to_owned(), "_gf_cull_dist")
                                }
                                _ => (format!("_gf_gs_{}", old_sym.name), old_sym.name.as_str()),
                            };
                            let mut b = HirBuilder::new(vert);
                            let work_sym = b.private_global(work_name, imported_ty, shifted_span);
                            let final_sym = b.find_or_alloc_builtin(
                                *bvar,
                                &old_sym.name,
                                imported_ty,
                                output_span,
                            );
                            b.stage.symbols.symbols.get_mut(final_sym).span = output_span;
                            (work_sym, final_sym, imported_ty, field_name)
                        })
                        .0;
                    gs_sym_map.insert(old_sym_id, work);
                }
                BuiltinVar::PrimitiveIdIn => {
                    let sym = *gs_prim_id_in_sym.get_or_insert_with(|| {
                        HirBuilder::new(vert).private_global(
                            "_gf_prim_id_in",
                            ct.i32_ty,
                            shifted_span,
                        )
                    });
                    gs_sym_map.insert(old_sym_id, sym);
                }
                BuiltinVar::InvocationId => {
                    let sym = *gs_invocation_id_sym.get_or_insert_with(|| {
                        HirBuilder::new(vert).private_global(
                            "_gf_invocation_id",
                            ct.i32_ty,
                            shifted_span,
                        )
                    });
                    gs_sym_map.insert(old_sym_id, sym);
                }
                // WARN(spec-reading): geometry outputs gl_Layer, gl_ViewportIndex, and gl_PrimitiveID are rejected as unsupported because a folded vertex stage cannot route per-primitive layer/viewport or override rasterizer primitive ID, GLSL 4.60 §7.1
                BuiltinVar::Layer | BuiltinVar::ViewportIndex | BuiltinVar::PrimitiveId => {
                    report_symbol_error(
                        &geom,
                        old_sym_id,
                        DiagCode::UnsupportedFeature,
                        format!(
                            "geometry shader output `{}` is not supported by geometry folding",
                            old_sym.name
                        ),
                        diags,
                    );
                    let priv_name = format!("_gf_gs_{}", old_sym.name);
                    let sym =
                        HirBuilder::new(vert).private_global(priv_name, imported_ty, shifted_span);
                    gs_sym_map.insert(old_sym_id, sym);
                }
                other => {
                    let sym = HirBuilder::new(vert).find_or_alloc_builtin(
                        other,
                        &old_sym.name,
                        imported_ty,
                        Span::SYNTHETIC,
                    );
                    gs_sym_map.insert(old_sym_id, sym);
                }
            },
            SymbolKind::Local | SymbolKind::Param { .. } => {}
            SymbolKind::UniformBlockMember { .. }
            | SymbolKind::StorageBlockMember { .. }
            | SymbolKind::InterfaceBlockMember { .. } => {}
        }
    }

    // Unnamed block members live in `symbols` rather than `globals`.
    for (old_sym_id, old_sym) in geom.symbols.symbols.iter() {
        if !matches!(
            old_sym.kind,
            SymbolKind::UniformBlockMember { .. }
                | SymbolKind::StorageBlockMember { .. }
                | SymbolKind::InterfaceBlockMember { .. }
        ) {
            continue;
        }
        let imported_ty = import_geom_type(
            &geom,
            vert,
            old_sym.ty,
            &mut type_cache,
            max_type_depth,
            old_sym.span,
            diags,
        );
        let shifted_span = shift_span(old_sym.span, span_offset);
        match old_sym.kind {
            SymbolKind::UniformBlockMember { block, field_index } => {
                if let Some(&new_block) = gs_sym_map.get(&block) {
                    if let Some(existing) = find_vert_symbol(vert, |s| {
                        matches!(
                            s.kind,
                            SymbolKind::UniformBlockMember {
                                block: b,
                                field_index: fi
                            } if b == new_block && fi == field_index
                        )
                    }) {
                        gs_sym_map.insert(old_sym_id, existing);
                    } else {
                        let mut sym = Symbol::new(
                            old_sym.name.clone(),
                            imported_ty,
                            SymbolKind::UniformBlockMember {
                                block: new_block,
                                field_index,
                            },
                            shifted_span,
                        );
                        sym.binding = old_sym.binding;
                        sym.memory = old_sym.memory;
                        let new_sym = vert.symbols.symbols.alloc(sym);
                        gs_sym_map.insert(old_sym_id, new_sym);
                    }
                } else {
                    diags.stage_error(
                        &geom,
                        DiagCode::InternalError,
                        Some(old_sym.span),
                        format!(
                            "geometry fold: unmapped uniform block for member `{}`",
                            old_sym.name
                        ),
                    );
                }
            }
            SymbolKind::StorageBlockMember { block, field_index } => {
                if let Some(&new_block) = gs_sym_map.get(&block) {
                    if let Some(existing) = find_vert_symbol(vert, |s| {
                        matches!(
                            s.kind,
                            SymbolKind::StorageBlockMember {
                                block: b,
                                field_index: fi
                            } if b == new_block && fi == field_index
                        )
                    }) {
                        gs_sym_map.insert(old_sym_id, existing);
                    } else {
                        let mut sym = Symbol::new(
                            old_sym.name.clone(),
                            imported_ty,
                            SymbolKind::StorageBlockMember {
                                block: new_block,
                                field_index,
                            },
                            shifted_span,
                        );
                        sym.binding = old_sym.binding;
                        sym.memory = old_sym.memory;
                        let new_sym = vert.symbols.symbols.alloc(sym);
                        gs_sym_map.insert(old_sym_id, new_sym);
                    }
                } else {
                    diags.stage_error(
                        &geom,
                        DiagCode::InternalError,
                        Some(old_sym.span),
                        format!(
                            "geometry fold: unmapped storage block for member `{}`",
                            old_sym.name
                        ),
                    );
                }
            }
            SymbolKind::InterfaceBlockMember { block, field_index } => {
                if let Some(&work_block) = gs_output_work_blocks.get(&block) {
                    gs_iface_member_map.insert(old_sym_id, (work_block, field_index));
                    if let Some(&final_block) = gs_output_final_blocks.get(&block) {
                        let mut sym = Symbol::new(
                            old_sym.name.clone(),
                            imported_ty,
                            SymbolKind::InterfaceBlockMember {
                                block: final_block,
                                field_index,
                            },
                            shifted_span,
                        );
                        sym.binding = old_sym.binding;
                        sym.interp = old_sym.interp;
                        sym.sampling = old_sym.sampling;
                        sym.invariant = old_sym.invariant;
                        sym.precise = old_sym.precise;
                        sym.patch = old_sym.patch;
                        vert.symbols.symbols.alloc(sym);
                    }
                } else if let Some(&in_block) = gs_sym_map.get(&block) {
                    gs_iface_member_map.insert(old_sym_id, (in_block, field_index));
                } else {
                    diags.stage_error(
                        &geom,
                        DiagCode::InternalError,
                        Some(old_sym.span),
                        format!(
                            "geometry fold: unmapped interface block for member `{}`",
                            old_sym.name
                        ),
                    );
                }
            }
            _ => {}
        }
    }

    let gs_pos_sym = gs_pos_sym.unwrap_or_else(|| {
        HirBuilder::new(vert).private_global("_gf_gs_position", ct.vec4_ty, Span::SYNTHETIC)
    });

    // Build `_gf_VsOut` and match GS inputs to VS outputs.
    let mut vs_out_fields: Vec<(String, TypeId, SymbolId)> = Vec::new();
    let builtin_output_indices = [
        ("gl_Position", "_gf_pos", Some(vs_builtins.position)),
        ("gl_PointSize", "_gf_point_size", vs_builtins.point_size),
        (
            "gl_ClipDistance",
            "_gf_clip_dist",
            vs_builtins.clip_distance,
        ),
        (
            "gl_CullDistance",
            "_gf_cull_dist",
            vs_builtins.cull_distance,
        ),
    ]
    .map(|(name, private_name, sym)| {
        let field = sym.map(|sym| {
            let idx = vs_out_fields.len() as u32;
            let ty = vert.symbols.symbols[sym].ty;
            vs_out_fields.push((private_name.to_owned(), ty, sym));
            idx
        });
        (name, field)
    });
    if let Some(binding) = &mut gl_in_binding {
        plan_gl_in_field_copies(
            binding,
            &builtin_output_indices,
            &vs_out_fields,
            &vert.types,
        );
    }

    let mut vs_sym_to_out_field: BTreeMap<SymbolId, u32> = BTreeMap::new();
    let mut gs_inputs: Vec<GsInputBinding> = Vec::new();
    for entry in gs_input_entries {
        // WARN(spec-reading): statically unreferenced geometry stage inputs are skipped without requiring a matching vertex output, GLSL 4.60 §4.3.4
        if !used_geom_syms.contains(&entry.old_sym) {
            continue;
        }
        let matched = match_vs_output(
            &vs_outputs,
            &entry.name,
            entry.block_name.as_deref(),
            entry.location,
            entry.component,
        );
        if let Some(vs_out) = matched {
            let field_idx = *vs_sym_to_out_field.entry(vs_out.sym).or_insert_with(|| {
                let idx = vs_out_fields.len() as u32;
                vs_out_fields.push((format!("_gf_v_{idx}"), vs_out.ty, vs_out.sym));
                idx
            });
            gs_inputs.push(GsInputBinding {
                gs_array_sym: entry.sym,
                gs_elem_ty: entry.elem_ty,
                vs_out_field: Some(field_idx),
                vs_out_ty: Some(vs_out.ty),
                name: entry.name,
                span: entry.shifted_span,
            });
        } else {
            diags.stage_error(
                &geom,
                DiagCode::UndeclaredResource,
                Some(entry.geom_span),
                format!(
                    "geometry input `{}` does not match any vertex output",
                    entry.name
                ),
            );
            gs_inputs.push(GsInputBinding {
                gs_array_sym: entry.sym,
                gs_elem_ty: entry.elem_ty,
                vs_out_field: None,
                vs_out_ty: None,
                name: entry.name,
                span: entry.shifted_span,
            });
        }
    }

    let vs_out_struct_fields: Vec<(String, TypeId)> = vs_out_fields
        .iter()
        .map(|(n, ty, _)| (n.clone(), *ty))
        .collect();
    let vs_out_ty = intern_private_struct(
        "_gf_VsOut",
        &vs_out_struct_fields,
        &mut vert.types,
        limits,
        &vert.source_map,
        diags,
    );

    // Build `_gf_GeomOut` carrying gl_Position and every geometry output.
    let mut geom_out_fields: Vec<(String, TypeId)> = Vec::new();
    geom_out_fields.push(("_gf_pos".to_owned(), ct.vec4_ty));

    let mut gs_outputs: Vec<GsOutputBinding> = Vec::new();
    for (work_sym, final_sym, ty, field_name) in gs_builtin_outputs.into_values() {
        let idx = geom_out_fields.len() as u32;
        geom_out_fields.push((field_name.to_owned(), ty));
        gs_outputs.push(GsOutputBinding {
            work_sym,
            final_sym,
            ty,
            field_index: idx,
        });
    }
    for (work_sym, final_sym, ty) in gs_output_entries {
        let idx = geom_out_fields.len() as u32;
        geom_out_fields.push((format!("_gf_o_{idx}"), ty));
        gs_outputs.push(GsOutputBinding {
            work_sym,
            final_sym,
            ty,
            field_index: idx,
        });
    }

    let geom_out_ty = intern_private_struct(
        "_gf_GeomOut",
        &geom_out_fields,
        &mut vert.types,
        limits,
        &vert.source_map,
        diags,
    );

    let strip = create_strip_globals(vert, ct, geom_out_ty, layout.output_prim);

    let emit_vertex_fn = synthesize_emit_vertex_fn(
        vert,
        ct,
        layout.output_prim,
        &strip,
        gs_pos_sym,
        &gs_outputs,
        vert_entry,
        diags,
    );
    let end_primitive_fn =
        synthesize_end_primitive_fn(vert, ct, layout.output_prim, &strip, vert_entry, diags);

    let mut gs_func_map: BTreeMap<HirFuncId, HirFuncId> = BTreeMap::new();
    for &old_fid in &reachable_gs_funcs {
        let old_fn = &geom.functions[old_fid];
        let fn_name = if old_fid == geom_entry {
            "_gf_gs_main".to_owned()
        } else {
            format!("_gf_gs_{}", old_fn.name)
        };
        let ret_ty = import_geom_type(
            &geom,
            vert,
            old_fn.ret_ty,
            &mut type_cache,
            max_type_depth,
            old_fn.span,
            diags,
        );
        let shifted_span = shift_span(old_fn.span, span_offset);
        let mut new_params = Vec::with_capacity(old_fn.params.len());
        let mut sig_params = Vec::with_capacity(old_fn.params.len());
        for &old_pid in &old_fn.params {
            let old_p = &geom.symbols.symbols[old_pid];
            let p_ty = import_geom_type(
                &geom,
                vert,
                old_p.ty,
                &mut type_cache,
                max_type_depth,
                old_p.span,
                diags,
            );
            let p_span = shift_span(old_p.span, span_offset);
            let dir = match old_p.kind {
                SymbolKind::Param { dir } => dir,
                _ => ParamDir::In,
            };
            let mut param_sym =
                Symbol::new(old_p.name.clone(), p_ty, SymbolKind::Param { dir }, p_span);
            param_sym.memory = old_p.memory;
            param_sym.precise = old_p.precise;
            let new_pid = vert.symbols.symbols.alloc(param_sym);
            gs_sym_map.insert(old_pid, new_pid);
            new_params.push(new_pid);
            sig_params.push(ParamSig {
                name: Some(old_p.name.clone()),
                ty: p_ty,
                dir,
                memory: old_p.memory,
                symbol: Some(new_pid),
            });
        }
        let sig_id = vert.symbols.func_sigs.alloc(FunctionSig {
            name: fn_name.clone(),
            ret_ty,
            params: sig_params,
            has_body: true,
            span: shifted_span,
        });
        let new_fid = vert.functions.alloc(HirFunction {
            name: fn_name,
            sig: sig_id,
            params: new_params,
            ret_ty,
            body: Vec::new(),
            span: shifted_span,
            reachable: true,
            writes_storage: old_fn.writes_storage,
        });
        gs_func_map.insert(old_fid, new_fid);
    }

    let mut geom_writes_storage = false;
    for &old_fid in &reachable_gs_funcs {
        let new_fid = gs_func_map[&old_fid];
        let old_body = &geom.functions[old_fid].body;
        if geom.functions[old_fid].writes_storage {
            geom_writes_storage = true;
        }
        let mut imp = BodyImporter {
            type_cache: &mut type_cache,
            max_type_depth,
            sym_map: &mut gs_sym_map,
            iface_member_map: &gs_iface_member_map,
            gl_in: gl_in_binding.as_ref(),
            func_map: &gs_func_map,
            emit_vertex_fn,
            end_primitive_fn,
            span_offset,
            ct,
            diags,
            found_storage_write: false,
            last_src_span: None,
        };
        let new_body =
            match hir_walk::clone_stmts_into(&geom, vert, old_body, &mut imp, MAX_WALK_DEPTH) {
                Ok(stmts) => stmts,
                Err(err) => {
                    if !matches!(err, HirWalkError::HookFailed) {
                        err.report_for_stage(&geom, Some("geometry folding"), None, imp.diags);
                    }
                    Vec::new()
                }
            };
        if imp.found_storage_write {
            geom_writes_storage = true;
            vert.functions[new_fid].writes_storage = true;
        }
        vert.functions[new_fid].body = new_body;
    }

    let mut gs_global_inits: Vec<(SymbolId, HirExprId)> = Vec::new();
    for &(old_sym, old_init) in &geom.global_inits {
        if let Some(&new_sym) = gs_sym_map.get(&old_sym) {
            let mut imp = BodyImporter {
                type_cache: &mut type_cache,
                max_type_depth,
                sym_map: &mut gs_sym_map,
                iface_member_map: &gs_iface_member_map,
                gl_in: gl_in_binding.as_ref(),
                func_map: &gs_func_map,
                emit_vertex_fn,
                end_primitive_fn,
                span_offset,
                ct,
                diags,
                found_storage_write: false,
                last_src_span: None,
            };
            let new_init =
                match hir_walk::clone_expr_into(&geom, vert, old_init, &mut imp, MAX_WALK_DEPTH) {
                    Ok(eid) => eid,
                    Err(err) => {
                        if !matches!(err, HirWalkError::HookFailed) {
                            err.report_for_stage(&geom, Some("geometry folding"), None, imp.diags);
                        }
                        let target_ty = vert.symbols.symbols[new_sym].ty;
                        HirBuilder::new(vert).zero_value(target_ty, Span::SYNTHETIC)
                    }
                };
            if imp.found_storage_write {
                geom_writes_storage = true;
            }
            gs_global_inits.push((new_sym, new_init));
        } else {
            let old_s = &geom.symbols.symbols[old_sym];
            diags.stage_error(
                &geom,
                DiagCode::InternalError,
                Some(old_s.span),
                format!(
                    "geometry fold: unmapped global initializer target `{}`",
                    old_s.name
                ),
            );
        }
    }

    let gs_main_id = gs_func_map[&geom_entry];

    let mut vs_global_inits = std::mem::take(&mut vert.global_inits);

    if cfg.guard_side_effects_once {
        let mut funcs_to_guard = orig_vs_funcs.clone();
        for &old_fid in &reachable_gs_funcs {
            funcs_to_guard.push(gs_func_map[&old_fid]);
        }
        for fid in funcs_to_guard {
            guard_function_side_effects(vert, fid, strip.primary, diags);
        }
        for (_, init_e) in &mut vs_global_inits {
            *init_e = guard_expr(vert, *init_e, strip.primary, 0, diags);
        }
        for (_, init_e) in &mut gs_global_inits {
            *init_e = guard_expr(vert, *init_e, strip.primary, 0, diags);
        }
    }

    let vs_stage_fn = synthesize_vs_stage_fn(
        vert,
        ct,
        vert_entry,
        vs_out_ty,
        &vs_out_fields,
        &vs_builtins,
        &vs_outputs,
        &vs_global_inits,
        pull_block_sym,
        &pulled_fields,
        diags,
    );

    let (final_pos_sym, vertex_index_sym, instance_index_sym) = {
        let mut b = HirBuilder::new(vert);
        (
            b.find_or_alloc_builtin(
                BuiltinVar::Position,
                "gl_Position",
                ct.vec4_ty,
                Span::SYNTHETIC,
            ),
            b.find_or_alloc_builtin(
                BuiltinVar::VertexIndex,
                "gl_VertexIndex",
                ct.u32_ty,
                Span::SYNTHETIC,
            ),
            b.find_or_alloc_builtin(
                BuiltinVar::InstanceIndex,
                "gl_InstanceIndex",
                ct.u32_ty,
                Span::SYNTHETIC,
            ),
        )
    };

    let new_main_id = synthesize_merged_main(
        vert,
        ct,
        cfg,
        layout.input_prim,
        tris_per_inv,
        invocations,
        vs_stage_fn,
        vs_out_ty,
        gs_main_id,
        &strip,
        vertex_index_sym,
        instance_index_sym,
        final_pos_sym,
        gs_pos_sym,
        gs_prim_id_in_sym,
        gs_invocation_id_sym,
        gl_in_binding.as_ref(),
        &gs_inputs,
        &gs_outputs,
        &gs_global_inits,
        geom_writes_storage || vert.functions[vert_entry].writes_storage,
        diags,
    );

    vert.entry = Some(new_main_id);
    vert.geometry_layout = None;

    update_reflection_and_used(
        reflection,
        used,
        layout,
        cfg,
        max_triangles,
        pull_block_sym.is_some(),
        geom_writes_storage,
    );
}

fn merge_stage_metadata(
    vert: &mut TypedStage,
    geom: &TypedStage,
    diags: &mut DiagnosticBag,
) -> u32 {
    if geom.version.number > vert.version.number {
        let compat = vert.version.is_compatibility() || geom.version.is_compatibility();
        vert.version.number = geom.version.number;
        vert.version.profile = if compat && geom.version.number >= 150 {
            Profile::Compatibility
        } else {
            geom.version.profile
        };
    }

    for ext in &geom.extensions {
        if !vert.extensions.iter().any(|e| e.name == ext.name) {
            vert.extensions.push(ext.clone());
        }
    }

    let span_offset = vert.source_map.segments.last().map_or(0, |seg| seg.out_end);

    let mut file_map = Vec::with_capacity(geom.source_map.files.len());
    for file in &geom.source_map.files {
        file_map.push(vert.source_map.intern_file(file.clone()));
    }
    for seg in &geom.source_map.segments {
        let Some(&mapped_file) = file_map.get(seg.file.0 as usize) else {
            diags.stage_error(
                geom,
                DiagCode::InternalError,
                None,
                format!(
                    "geometry fold: source-map segment references out-of-range file id {}",
                    seg.file.0
                ),
            );
            continue;
        };
        vert.source_map.segments.push(OriginSegment {
            out_start: seg.out_start.saturating_add(span_offset),
            out_end: seg.out_end.saturating_add(span_offset),
            file: mapped_file,
            line: seg.line,
            column: seg.column,
            from_macro: seg.from_macro,
        });
    }

    vert.comments.extend(geom.comments.iter().cloned());
    vert.diagnostics.extend(geom.diagnostics.iter().cloned());
    span_offset
}

fn shift_span(span: Span, offset: u32) -> Span {
    if span.is_synthetic() {
        Span::SYNTHETIC
    } else {
        Span::new(
            span.start.saturating_add(offset),
            span.end.saturating_add(offset),
        )
    }
}

fn import_geom_type(
    geom: &TypedStage,
    vert: &mut TypedStage,
    ty: TypeId,
    cache: &mut BTreeMap<TypeId, TypeId>,
    max_depth: usize,
    span: Span,
    diags: &mut DiagnosticBag,
) -> TypeId {
    match vert.types.import_from(&geom.types, ty, cache, max_depth) {
        Ok(mapped) => mapped,
        Err(()) => {
            diags.stage_error(
                geom,
                DiagCode::TypeDepthExceeded,
                Some(span),
                "type depth exceeded during geometry folding",
            );
            vert.types.intern(Type::Void)
        }
    }
}

fn import_const_value(
    val: &ConstValue,
    src: &TypeArena,
    dst: &mut TypeArena,
    cache: &mut BTreeMap<TypeId, TypeId>,
    depth: usize,
    max_depth: usize,
) -> Result<ConstValue, ()> {
    if depth > max_depth {
        return Err(());
    }
    match val {
        ConstValue::Bool(b) => Ok(ConstValue::Bool(*b)),
        ConstValue::I32(v) => Ok(ConstValue::I32(*v)),
        ConstValue::U32(v) => Ok(ConstValue::U32(*v)),
        ConstValue::F32(v) => Ok(ConstValue::F32(*v)),
        ConstValue::F64(v) => Ok(ConstValue::F64(*v)),
        ConstValue::Composite { ty, elements } => {
            let new_ty = dst.import_from(src, *ty, cache, max_depth)?;
            let mut new_elems = Vec::with_capacity(elements.len());
            for e in elements {
                new_elems.push(import_const_value(
                    e,
                    src,
                    dst,
                    cache,
                    depth + 1,
                    max_depth,
                )?);
            }
            Ok(ConstValue::Composite {
                ty: new_ty,
                elements: new_elems,
            })
        }
    }
}

fn import_geom_const(
    geom: &TypedStage,
    vert: &mut TypedStage,
    val: &ConstValue,
    cache: &mut BTreeMap<TypeId, TypeId>,
    max_depth: usize,
    span: Span,
    diags: &mut DiagnosticBag,
) -> ConstValue {
    match import_const_value(val, &geom.types, &mut vert.types, cache, 0, max_depth) {
        Ok(mapped) => mapped,
        Err(()) => {
            diags.stage_error(
                geom,
                DiagCode::TypeDepthExceeded,
                Some(span),
                "type depth exceeded during geometry folding",
            );
            ConstValue::I32(0)
        }
    }
}

fn size_outer_array(ty: TypeId, len: u32, types: &mut TypeArena) -> TypeId {
    match types.get(ty).clone() {
        Type::Array {
            elem,
            size: ArraySize::Runtime,
            stride,
        } => types.intern(Type::Array {
            elem,
            size: ArraySize::Constant(len),
            stride,
        }),
        _ => ty,
    }
}

fn intern_private_struct(
    name: &str,
    fields: &[(String, TypeId)],
    types: &mut TypeArena,
    limits: &Limits,
    source_map: &crate::span::SourceMap,
    diags: &mut DiagnosticBag,
) -> TypeId {
    let mut offset = 0u32;
    let mut max_align = 1u32;
    let mut struct_fields = Vec::with_capacity(fields.len());
    let max_depth = limits.max_type_depth.saturating_add(8);
    // WARN(spec-reading): private transfer structs (_gf_VsOut, _gf_GeomOut) compute member offsets and alignment using std430 rules, GLSL 4.60 §7.6.2.2
    for (fname, fty) in fields {
        let Some(layout) = query_type_layout(*fty, LayoutRule::Std430, false, types, max_depth)
            .filter(|l| u64::from(l.size) <= limits.max_type_size)
        else {
            diags.error(
                DiagCode::TypeTooLarge,
                Some(StageKind::Vertex),
                Some(source_map),
                None,
                format!(
                    "geometry fold struct `{name}` field `{fname}` has unsupported or oversized layout"
                ),
            );
            continue;
        };
        max_align = max_align.max(layout.align);
        let Some(aligned) = align_up_u32(offset, layout.align) else {
            diags.error(
                DiagCode::TypeTooLarge,
                Some(StageKind::Vertex),
                Some(source_map),
                None,
                format!("geometry fold struct `{name}` field `{fname}` offset overflowed"),
            );
            continue;
        };
        offset = aligned;
        let mut field = StructFieldTy::plain(fname.clone(), *fty);
        field.offset = Some(offset);
        struct_fields.push(field);
        let Some(next) = offset.checked_add(layout.size) else {
            diags.error(
                DiagCode::TypeTooLarge,
                Some(StageKind::Vertex),
                Some(source_map),
                None,
                format!("geometry fold struct `{name}` size overflowed"),
            );
            continue;
        };
        offset = next;
    }
    let total_size = match align_up_u32(offset, max_align) {
        Some(sz) => sz,
        None => {
            diags.error(
                DiagCode::TypeTooLarge,
                Some(StageKind::Vertex),
                Some(source_map),
                None,
                format!("geometry fold struct `{name}` total size overflowed"),
            );
            offset
        }
    };
    types.intern(Type::Struct(StructDef {
        name: Some(name.to_owned()),
        fields: struct_fields,
        layout: None,
        size: total_size,
        align: max_align,
        is_interface_block: false,
    }))
}

fn is_compat_vertex_input_builtin(bvar: BuiltinVar) -> Option<u32> {
    match bvar {
        BuiltinVar::Vertex => Some(0),
        BuiltinVar::Normal => Some(1),
        BuiltinVar::Color => Some(2),
        BuiltinVar::SecondaryColor => Some(3),
        BuiltinVar::MultiTexCoord0 => Some(4),
        BuiltinVar::MultiTexCoord1 => Some(5),
        BuiltinVar::MultiTexCoord2 => Some(6),
        BuiltinVar::MultiTexCoord3 => Some(7),
        BuiltinVar::MultiTexCoord4 => Some(8),
        BuiltinVar::MultiTexCoord5 => Some(9),
        BuiltinVar::MultiTexCoord6 => Some(10),
        BuiltinVar::MultiTexCoord7 => Some(11),
        BuiltinVar::FogCoord => Some(12),
        _ => None,
    }
}

fn prepare_vertex_inputs(
    vert: &mut TypedStage,
    orig_vs_funcs: &[HirFuncId],
    cfg: &GeometryFoldConfig,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> (Vec<PullFieldInfo>, Option<SymbolId>) {
    let conflict_pull_sym = vert.globals.iter().copied().find(|&sid| {
        let s = &vert.symbols.symbols[sid];
        matches!(s.kind, SymbolKind::StorageBlock { .. })
            && s.binding.set == Some(cfg.vertex_pull_set)
            && s.binding.binding == Some(cfg.vertex_pull_binding)
    });

    let mut stage_inputs: Vec<(Option<u32>, Option<u32>, String, SymbolId, TypeId)> = Vec::new();
    let mut compat_inputs: Vec<(u32, String, SymbolId, TypeId)> = Vec::new();

    for &sid in &vert.globals {
        let s = &vert.symbols.symbols[sid];
        match s.kind {
            SymbolKind::StageInput => {
                stage_inputs.push((
                    s.binding.location,
                    s.binding.component,
                    s.name.clone(),
                    sid,
                    s.ty,
                ));
            }
            SymbolKind::Builtin(bvar) => {
                if let Some(order) = is_compat_vertex_input_builtin(bvar) {
                    compat_inputs.push((order, s.name.clone(), sid, s.ty));
                }
            }
            _ => {}
        }
    }

    if let Some(conflict_sid) = conflict_pull_sym {
        if !stage_inputs.is_empty() || !compat_inputs.is_empty() {
            let conflict = &vert.symbols.symbols[conflict_sid];
            diags.stage_error(
                vert,
                DiagCode::InvalidLayoutQualifier,
                Some(conflict.span),
                format!(
                    "user storage buffer `{}` at ({}, {}) conflicts with geometry-fold vertex pull buffer",
                    conflict.name, cfg.vertex_pull_set, cfg.vertex_pull_binding
                ),
            );
        }
        return (Vec::new(), None);
    }

    // Demote every vertex StageInput to GlobalPrivate so the folded entry point takes no attributes.
    for &(_, _, _, sid, _) in &stage_inputs {
        let s = &mut vert.symbols.symbols[sid];
        s.kind = SymbolKind::GlobalPrivate;
        s.binding = BindingSpec::default();
        s.interp = None;
        s.sampling = None;
    }

    let mut compat_rewrites: BTreeMap<SymbolId, SymbolId> = BTreeMap::new();
    let mut ordered_targets: Vec<(String, SymbolId, TypeId)> = Vec::new();

    // WARN(spec-reading): vertex pull struct orders declared inputs by (explicit location, component, name) then compatibility builtins, promotes bool/bvec via std430 make_host_type, and uses std430 runtime-array stride, GLSL 4.60 §4.3.4, §7.6.2.2
    stage_inputs.sort_by(|a, b| {
        let key_a = (
            a.0.is_none(),
            a.0.unwrap_or(u32::MAX),
            a.1.unwrap_or(0),
            &a.2,
        );
        let key_b = (
            b.0.is_none(),
            b.0.unwrap_or(u32::MAX),
            b.1.unwrap_or(0),
            &b.2,
        );
        key_a.cmp(&key_b)
    });
    for (_, _, name, sid, ty) in stage_inputs {
        ordered_targets.push((name, sid, ty));
    }

    compat_inputs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for (_, name, old_sid, ty) in compat_inputs {
        let priv_name = format!("_gf_vs_{name}");
        let priv_sym = HirBuilder::new(vert).private_global(priv_name, ty, Span::SYNTHETIC);
        compat_rewrites.insert(old_sid, priv_sym);
        ordered_targets.push((name, priv_sym, ty));
    }
    if !compat_rewrites.is_empty() {
        let no_consts = BTreeMap::new();
        rewrite_symbols_in_vs(vert, orig_vs_funcs, &compat_rewrites, &no_consts, diags);
        vert.globals.retain(|id| !compat_rewrites.contains_key(id));
    }

    if ordered_targets.is_empty() {
        return (Vec::new(), None);
    }

    let mut struct_fields: Vec<StructFieldTy> = Vec::with_capacity(ordered_targets.len());
    let mut pulled_fields: Vec<PullFieldInfo> = Vec::with_capacity(ordered_targets.len());
    let mut offset = 0u32;
    let mut max_align = 1u32;
    let max_depth = limits.max_type_depth.saturating_add(8);

    for (idx, (name, target_sym, target_ty)) in ordered_targets.into_iter().enumerate() {
        let (stored_ty, needs_bool_conv) =
            make_host_type(target_ty, ScalarTy::U32, &mut vert.types, 0, max_depth);
        let Some(layout) =
            query_type_layout(stored_ty, LayoutRule::Std430, false, &vert.types, max_depth)
                .filter(|l| u64::from(l.size) <= limits.max_type_size)
        else {
            diags.stage_error(
                vert,
                DiagCode::TypeTooLarge,
                None,
                format!("vertex pull buffer field `{name}` exceeds maximum type size"),
            );
            return (Vec::new(), None);
        };
        max_align = max_align.max(layout.align);
        let Some(aligned) = align_up_u32(offset, layout.align) else {
            diags.stage_error(
                vert,
                DiagCode::TypeTooLarge,
                None,
                "vertex pull buffer layout overflowed u32",
            );
            return (Vec::new(), None);
        };
        let Some(next_off) = aligned.checked_add(layout.size) else {
            diags.stage_error(
                vert,
                DiagCode::TypeTooLarge,
                None,
                "vertex pull buffer layout overflowed u32",
            );
            return (Vec::new(), None);
        };
        let mut field = StructFieldTy::plain(format!("_gf_in_{idx}_{name}"), stored_ty);
        field.offset = Some(aligned);
        struct_fields.push(field);
        pulled_fields.push(PullFieldInfo {
            target_sym,
            target_ty,
            stored_ty,
            needs_bool_conv,
            field_index: idx as u32,
        });
        offset = next_off;
    }

    let Some(vertex_stride) = align_up_u32(offset, max_align) else {
        diags.stage_error(
            vert,
            DiagCode::TypeTooLarge,
            None,
            "vertex pull buffer stride overflowed u32",
        );
        return (Vec::new(), None);
    };
    if u64::from(vertex_stride) > limits.max_type_size {
        diags.stage_error(
            vert,
            DiagCode::TypeTooLarge,
            None,
            "vertex pull buffer stride exceeds max_type_size",
        );
        return (Vec::new(), None);
    }

    let pull_vertex_ty = vert.types.intern(Type::Struct(StructDef {
        name: Some("_gf_PullVertex".to_owned()),
        fields: struct_fields,
        layout: Some(LayoutRule::Std430),
        size: vertex_stride,
        align: max_align,
        is_interface_block: false,
    }));

    let runtime_array_ty = vert.types.intern(Type::Array {
        elem: pull_vertex_ty,
        size: ArraySize::Runtime,
        stride: Some(vertex_stride),
    });

    let mut vertices_field = StructFieldTy::plain("vertices", runtime_array_ty);
    vertices_field.offset = Some(0);
    let pull_block_ty = vert.types.intern(Type::Struct(StructDef {
        name: Some(PULL_BLOCK_NAME.to_owned()),
        fields: vec![vertices_field],
        layout: Some(LayoutRule::Std430),
        size: vertex_stride,
        align: max_align,
        is_interface_block: true,
    }));

    let mut pull_sym = Symbol::new(
        "_gf_vertex_pull",
        pull_block_ty,
        SymbolKind::StorageBlock {
            block_name: PULL_BLOCK_NAME.to_owned(),
        },
        Span::SYNTHETIC,
    );
    pull_sym.binding = BindingSpec {
        set: Some(cfg.vertex_pull_set),
        binding: Some(cfg.vertex_pull_binding),
        ..BindingSpec::default()
    };
    pull_sym.memory = MemoryQual {
        readonly: true,
        ..MemoryQual::default()
    };
    let pull_block_sym = HirBuilder::new(vert).global(pull_sym);

    (pulled_fields, Some(pull_block_sym))
}

fn demote_vertex_outputs(vert: &mut TypedStage) -> Vec<VsOutputInfo> {
    let mut outputs = Vec::new();
    let mut demoted_blocks: BTreeSet<SymbolId> = BTreeSet::new();

    for &sid in &vert.globals {
        let s = &vert.symbols.symbols[sid];
        if matches!(s.kind, SymbolKind::StageOutput) {
            let block_name = match vert.types.get(s.ty) {
                Type::Struct(def) if def.is_interface_block => def.name.clone(),
                _ => None,
            };
            if block_name.is_some() {
                demoted_blocks.insert(sid);
            }
            outputs.push(VsOutputInfo {
                orig_name: s.name.clone(),
                block_name,
                location: s.binding.location,
                component: s.binding.component,
                ty: s.ty,
                sym: sid,
            });
        }
    }

    for out in &outputs {
        let s = &mut vert.symbols.symbols[out.sym];
        s.name = format!("_gf_vs_out_{}", out.orig_name);
        s.kind = SymbolKind::GlobalPrivate;
        s.binding = BindingSpec::default();
        s.interp = None;
        s.sampling = None;
    }

    let mut member_rewrites: BTreeMap<SymbolId, (SymbolId, u32)> = BTreeMap::new();
    for (sid, sym) in vert.symbols.symbols.iter() {
        if let SymbolKind::InterfaceBlockMember { block, field_index } = sym.kind
            && demoted_blocks.contains(&block)
        {
            member_rewrites.insert(sid, (block, field_index));
        }
    }
    if !member_rewrites.is_empty() {
        HirBuilder::new(vert).rewrite_member_symbols_to_fields(&member_rewrites);
        vert.globals.retain(|id| !member_rewrites.contains_key(id));
    }

    outputs
}

struct VsBuiltins {
    position: SymbolId,
    point_size: Option<SymbolId>,
    clip_distance: Option<SymbolId>,
    cull_distance: Option<SymbolId>,
    vertex_id: Option<SymbolId>,
}

fn report_symbol_error(
    stage: &TypedStage,
    sym: SymbolId,
    code: DiagCode,
    message: impl Into<String>,
    diags: &mut DiagnosticBag,
) {
    let fallback = Some(stage.symbols.symbols[sym].span);
    match hir_walk::find_authored_symbol_use_span(stage, sym, SymbolUseScope::Arena) {
        Ok(span) => diags.stage_error(stage, code, span.or(fallback), message),
        Err(err) => err.report_for_stage(stage, Some("geometry folding"), fallback, diags),
    }
}

fn rewrite_vertex_builtins(
    vert: &mut TypedStage,
    orig_vs_funcs: &[HirFuncId],
    ct: CommonTypes,
    source_instance_index: Option<u32>,
    diags: &mut DiagnosticBag,
) -> VsBuiltins {
    let vs_position =
        HirBuilder::new(vert).private_global("_gf_vs_position", ct.vec4_ty, Span::SYNTHETIC);
    let mut point_size = None;
    let mut clip_distance = None;
    let mut cull_distance = None;
    let mut vertex_id = None;

    let mut sym_rewrites: BTreeMap<SymbolId, SymbolId> = BTreeMap::new();
    let mut const_rewrites: BTreeMap<SymbolId, ConstValue> = BTreeMap::new();
    let mut retired_builtins = BTreeSet::new();

    let globals_snapshot = vert.globals.clone();
    for sid in globals_snapshot {
        let (kind, ty, name) = {
            let s = &vert.symbols.symbols[sid];
            (s.kind.clone(), s.ty, s.name.clone())
        };
        let SymbolKind::Builtin(bvar) = kind else {
            continue;
        };
        match bvar {
            BuiltinVar::Position => {
                sym_rewrites.insert(sid, vs_position);
            }
            BuiltinVar::PointSize => {
                let ps = *point_size.get_or_insert_with(|| {
                    HirBuilder::new(vert).private_global("_gf_vs_point_size", ty, Span::SYNTHETIC)
                });
                sym_rewrites.insert(sid, ps);
                retired_builtins.insert(sid);
            }
            BuiltinVar::ClipDistance => {
                let cd = *clip_distance.get_or_insert_with(|| {
                    HirBuilder::new(vert).private_global(
                        "_gf_vs_clip_distance",
                        ty,
                        Span::SYNTHETIC,
                    )
                });
                sym_rewrites.insert(sid, cd);
                retired_builtins.insert(sid);
            }
            BuiltinVar::CullDistance => {
                let cd = *cull_distance.get_or_insert_with(|| {
                    HirBuilder::new(vert).private_global(
                        "_gf_vs_cull_distance",
                        ty,
                        Span::SYNTHETIC,
                    )
                });
                sym_rewrites.insert(sid, cd);
                retired_builtins.insert(sid);
            }
            BuiltinVar::VertexIndex | BuiltinVar::InstanceIndex if ty == ct.u32_ty => {}
            // WARN(spec-reading): both signed GLSL vertex names share the reconstructed source vertex, GLSL 4.60 §7.1.1
            BuiltinVar::VertexIndex | BuiltinVar::VertexId => {
                let vi = *vertex_id.get_or_insert_with(|| {
                    HirBuilder::new(vert).private_global(
                        "_gf_vs_vertex_id",
                        ct.i32_ty,
                        Span::SYNTHETIC,
                    )
                });
                sym_rewrites.insert(sid, vi);
                retired_builtins.insert(sid);
            }
            // WARN(spec-reading): vertex gl_InstanceID and gl_InstanceIndex are rejected unless GeometryFoldConfig::source_instance_index supplies a constant value because folding repurposes hardware gl_InstanceIndex, GLSL 4.60 §7.1
            BuiltinVar::InstanceIndex | BuiltinVar::InstanceId => {
                retired_builtins.insert(sid);
                let Some(v) = source_instance_index else {
                    report_symbol_error(
                        vert,
                        sid,
                        DiagCode::UnsupportedFeature,
                        format!("`{name}` is not supported with geometry folding"),
                        diags,
                    );
                    continue;
                };
                let signed = if bvar == BuiltinVar::InstanceIndex {
                    Ok(v.cast_signed())
                } else {
                    i32::try_from(v)
                };
                match signed {
                    Ok(iv) => {
                        const_rewrites.insert(sid, ConstValue::I32(iv));
                    }
                    Err(_) => {
                        report_symbol_error(
                            vert,
                            sid,
                            DiagCode::IntLiteralOverflow,
                            format!(
                                "geometry fold `source_instance_index` ({v}) overflows signed `gl_InstanceID`"
                            ),
                            diags,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    if !sym_rewrites.is_empty() || !const_rewrites.is_empty() {
        rewrite_symbols_in_vs(vert, orig_vs_funcs, &sym_rewrites, &const_rewrites, diags);
    }
    for &sid in &retired_builtins {
        let sym = vert.symbols.symbols.get_mut(sid);
        sym.kind = SymbolKind::GlobalPrivate;
        sym.name = format!("_gf_source_{}", sym.name);
    }
    vert.globals.retain(|id| !retired_builtins.contains(id));

    VsBuiltins {
        position: vs_position,
        point_size,
        clip_distance,
        cull_distance,
        vertex_id,
    }
}

fn rewrite_symbols_in_vs(
    vert: &mut TypedStage,
    funcs: &[HirFuncId],
    map: &BTreeMap<SymbolId, SymbolId>,
    const_map: &BTreeMap<SymbolId, ConstValue>,
    diags: &mut DiagnosticBag,
) {
    let mut stmts = Vec::new();
    for &fid in funcs {
        stmts.extend(vert.functions[fid].body.iter().copied());
    }
    let exprs: Vec<HirExprId> = vert.global_inits.iter().map(|&(_, e)| e).collect();
    if let Err(err) =
        hir_walk::rewrite_symbols_in_stmts_and_exprs(vert, &stmts, &exprs, &mut |_, _, sym| {
            if let Some(&replacement) = map.get(&sym) {
                Some(HirExprKind::Symbol(replacement))
            } else {
                const_map
                    .get(&sym)
                    .map(|val| HirExprKind::Const(val.clone()))
            }
        })
    {
        err.report_for_stage(vert, Some("geometry folding"), None, diags);
    }
}

fn find_vert_global(stage: &TypedStage, pred: impl Fn(&Symbol) -> bool) -> Option<SymbolId> {
    stage
        .globals
        .iter()
        .copied()
        .find(|&id| pred(&stage.symbols.symbols[id]))
}

fn find_vert_symbol(stage: &TypedStage, pred: impl Fn(&Symbol) -> bool) -> Option<SymbolId> {
    stage
        .symbols
        .symbols
        .iter()
        .find(|(_, sym)| pred(sym))
        .map(|(id, _)| id)
}

fn same_explicit_binding(a: BindingSpec, b: BindingSpec) -> bool {
    matches!((a.set, a.binding, b.set, b.binding), (Some(sa), Some(ba), Some(sb), Some(bb)) if sa == sb && ba == bb)
}

fn merge_storage_image_symbol(
    vert: &mut TypedStage,
    existing: SymbolId,
    geom_ty: TypeId,
    geom_mem: MemoryQual,
) {
    let m = &mut vert.symbols.symbols[existing].memory;
    m.readonly &= geom_mem.readonly;
    m.writeonly &= geom_mem.writeonly;
    m.coherent |= geom_mem.coherent;
    m.volatile |= geom_mem.volatile;

    let existing_ty = vert.symbols.symbols[existing].ty;
    if let (
        Type::Image {
            dim,
            arrayed,
            multisampled,
            kind,
            format: fmt_a,
            access: acc_a,
        },
        Type::Image {
            format: fmt_b,
            access: acc_b,
            ..
        },
    ) = (
        vert.types.get(existing_ty).clone(),
        vert.types.get(geom_ty).clone(),
    ) {
        let format = if fmt_a == ImageFormat::Unspecified {
            fmt_b
        } else {
            fmt_a
        };
        let mut access = acc_a;
        access.load |= acc_b.load;
        access.store |= acc_b.store;
        access.atomic |= acc_b.atomic;
        let merged = vert.types.intern(Type::Image {
            dim,
            arrayed,
            multisampled,
            kind,
            format,
            access,
        });
        vert.symbols.symbols[existing].ty = merged;
    }
}

fn plan_gl_in_field_copies(
    binding: &mut GlInBinding,
    output_indices: &[(&str, Option<u32>)],
    vs_out_fields: &[(String, TypeId, SymbolId)],
    types: &TypeArena,
) {
    let Type::Struct(def) = types.get(binding.elem_ty) else {
        unreachable!("validated gl_in element must be a struct");
    };
    for (index, field) in def.fields.iter().enumerate() {
        let input_index = index as u32;
        let Some((_, output_index)) = output_indices
            .iter()
            .find(|(name, _)| *name == field.name.as_str())
        else {
            binding.unsupported_fields.insert(input_index);
            continue;
        };
        let Some(output_index) = *output_index else {
            continue;
        };
        let input_ty = field.ty;
        let output_ty = vs_out_fields[output_index as usize].1;
        let array_prefix = match (types.get(input_ty), types.get(output_ty)) {
            (
                Type::Array {
                    elem: input_elem,
                    size: ArraySize::Constant(input_len),
                    ..
                },
                Type::Array {
                    elem: output_elem,
                    size: ArraySize::Constant(output_len),
                    ..
                },
            ) if input_elem == output_elem => {
                // WARN(spec-reading): preserve separately inferred extents and copy their shared indices, GLSL 4.60 §4.2 and §7.1.4
                (input_ty != output_ty).then_some(((*input_len).min(*output_len), *input_elem))
            }
            (Type::Scalar(_) | Type::Vector { .. }, _) if input_ty == output_ty => None,
            _ => {
                binding.unsupported_fields.insert(input_index);
                continue;
            }
        };
        binding.field_copies.push(GlInFieldCopy {
            input_index,
            output_index,
            input_ty,
            output_ty,
            array_prefix,
        });
    }
    binding.field_copies.sort_by_key(|field| field.output_index);
}

fn match_vs_output<'a>(
    vs_outputs: &'a [VsOutputInfo],
    gs_name: &str,
    gs_block_name: Option<&str>,
    gs_loc: Option<u32>,
    gs_comp: Option<u32>,
) -> Option<&'a VsOutputInfo> {
    // WARN(spec-reading): geometry inputs match vertex outputs by explicit (location, component) first, then interface block name, then variable name, GLSL 4.60 §4.3.9, §4.4.1
    if let Some(loc) = gs_loc
        && let Some(found) = vs_outputs
            .iter()
            .find(|v| v.location == Some(loc) && v.component == gs_comp)
    {
        return Some(found);
    }
    if let Some(bname) = gs_block_name
        && let Some(found) = vs_outputs
            .iter()
            .find(|v| v.block_name.as_deref() == Some(bname))
    {
        return Some(found);
    }
    vs_outputs.iter().find(|v| v.orig_name == gs_name)
}

fn create_strip_globals(
    vert: &mut TypedStage,
    ct: CommonTypes,
    geom_out_ty: TypeId,
    output_prim: GeomOutputPrim,
) -> StripGlobals {
    let mut b = HirBuilder::new(vert);
    let ring0 = match output_prim {
        GeomOutputPrim::TriangleStrip | GeomOutputPrim::LineStrip => {
            Some(b.private_global("_gf_ring0", geom_out_ty, Span::SYNTHETIC))
        }
        GeomOutputPrim::Points => None,
    };
    let ring1 = match output_prim {
        GeomOutputPrim::TriangleStrip => {
            Some(b.private_global("_gf_ring1", geom_out_ty, Span::SYNTHETIC))
        }
        GeomOutputPrim::LineStrip | GeomOutputPrim::Points => None,
    };
    StripGlobals {
        geom_out_ty,
        strip_count: b.private_global("_gf_strip_count", ct.u32_ty, Span::SYNTHETIC),
        emitted_tris: b.private_global("_gf_emitted_tris", ct.u32_ty, Span::SYNTHETIC),
        want_tri: b.private_global("_gf_want_tri", ct.u32_ty, Span::SYNTHETIC),
        want_corner: b.private_global("_gf_want_corner", ct.u32_ty, Span::SYNTHETIC),
        primary: b.private_global("_gf_primary", ct.bool_ty, Span::SYNTHETIC),
        ring0,
        ring1,
        chosen: b.private_global("_gf_chosen", geom_out_ty, Span::SYNTHETIC),
        found: b.private_global("_gf_found", ct.bool_ty, Span::SYNTHETIC),
    }
}

fn mk_offset_pos_stmt(
    b: &mut HirBuilder<'_>,
    ct: CommonTypes,
    chosen_sym: SymbolId,
    dx: HirExprId,
    dy: HirExprId,
    add: bool,
) -> HirStmtId {
    let s = Span::SYNTHETIC;
    let op = if add { BinaryOp::Add } else { BinaryOp::Sub };
    let chosen_a = b.sym(chosen_sym, s);
    let pos_a = b.field(chosen_a, 0, ct.vec4_ty, s);
    let px = b.swizzle_scalar(pos_a, 0, ct.f32_ty, s);
    let nx = b.bin(op, px, dx, ct.f32_ty, s);

    let chosen_b = b.sym(chosen_sym, s);
    let pos_b = b.field(chosen_b, 0, ct.vec4_ty, s);
    let py = b.swizzle_scalar(pos_b, 1, ct.f32_ty, s);
    let ny = b.bin(op, py, dy, ct.f32_ty, s);

    let chosen_c = b.sym(chosen_sym, s);
    let pos_c = b.field(chosen_c, 0, ct.vec4_ty, s);
    let pz = b.swizzle_scalar(pos_c, 2, ct.f32_ty, s);

    let chosen_d = b.sym(chosen_sym, s);
    let pos_d = b.field(chosen_d, 0, ct.vec4_ty, s);
    let pw = b.swizzle_scalar(pos_d, 3, ct.f32_ty, s);

    let composed = b.compose(ct.vec4_ty, vec![nx, ny, pz, pw], s);
    let chosen_lhs = b.sym(chosen_sym, s);
    let pos_lhs = b.field(chosen_lhs, 0, ct.vec4_ty, s);
    b.assign_stmt(pos_lhs, composed, s)
}

#[allow(clippy::too_many_arguments)]
fn synthesize_emit_vertex_fn(
    vert: &mut TypedStage,
    ct: CommonTypes,
    output_prim: GeomOutputPrim,
    strip: &StripGlobals,
    gs_pos_sym: SymbolId,
    gs_outputs: &[GsOutputBinding],
    fallback_fn: HirFuncId,
    diags: &mut DiagnosticBag,
) -> HirFuncId {
    let s = Span::SYNTHETIC;
    let mut b = HirBuilder::new(vert);
    let mut body: Vec<HirStmtId> = Vec::new();

    let mut components = Vec::with_capacity(1 + gs_outputs.len());
    components.push(b.sym(gs_pos_sym, s));
    for out in gs_outputs {
        components.push(b.sym(out.work_sym, s));
    }
    let cur_init = b.compose(strip.geom_out_ty, components, s);
    let cur_sym = b.decl_local(&mut body, "_gf_cur", strip.geom_out_ty, cur_init, s);

    // WARN(spec-reading): EmitVertex captures current outputs into a ring buffer, swaps corners 1 and 2 on odd triangle_strip faces, and expands line_strip/points into fixed 0.002-NDC half-width quads, GLSL 4.60 §8.15
    match output_prim {
        GeomOutputPrim::TriangleStrip => {
            if let (Some(ring0), Some(ring1)) = (strip.ring0, strip.ring1) {
                let k_sym = b.local("_gf_k", ct.u32_ty, s);
                let want_c = b.sym(strip.want_corner, s);
                let init_k = b.local_decl(k_sym, Some(want_c), s);

                // Odd strip triangles swap corners 1 and 2 to match OpenGL strip winding.
                let sc_expr = b.sym(strip.strip_count, s);
                let one_u = b.const_u32(1, s);
                let parity = b.bin(BinaryOp::BitAnd, sc_expr, one_u, ct.u32_ty, s);
                let zero_u = b.const_u32(0, s);
                let is_odd = b.bin(BinaryOp::Ne, parity, zero_u, ct.bool_ty, s);

                let kl = b.sym(k_sym, s);
                let u1 = b.const_u32(1, s);
                let k_eq_1 = b.bin(BinaryOp::Eq, kl, u1, ct.bool_ty, s);
                let kl = b.sym(k_sym, s);
                let u2 = b.const_u32(2, s);
                let set_k_2 = b.assign_stmt(kl, u2, s);
                let kl = b.sym(k_sym, s);
                let u2 = b.const_u32(2, s);
                let k_eq_2 = b.bin(BinaryOp::Eq, kl, u2, ct.bool_ty, s);
                let kl = b.sym(k_sym, s);
                let u1 = b.const_u32(1, s);
                let set_k_1 = b.assign_stmt(kl, u1, s);
                let else_k2 = b.stmt(
                    HirStmtKind::If {
                        cond: k_eq_2,
                        then_body: vec![set_k_1],
                        else_body: Vec::new(),
                    },
                    s,
                );
                let swap_k = b.stmt(
                    HirStmtKind::If {
                        cond: k_eq_1,
                        then_body: vec![set_k_2],
                        else_body: vec![else_k2],
                    },
                    s,
                );
                let odd_if = b.stmt(
                    HirStmtKind::If {
                        cond: is_odd,
                        then_body: vec![swap_k],
                        else_body: Vec::new(),
                    },
                    s,
                );

                let lhs = b.sym(strip.chosen, s);
                let rhs = b.sym(ring0, s);
                let choose_0 = b.assign_stmt(lhs, rhs, s);
                let lhs = b.sym(strip.chosen, s);
                let rhs = b.sym(ring1, s);
                let choose_1 = b.assign_stmt(lhs, rhs, s);
                let lhs = b.sym(strip.chosen, s);
                let rhs = b.sym(cur_sym, s);
                let choose_2 = b.assign_stmt(lhs, rhs, s);

                let kl = b.sym(k_sym, s);
                let u1 = b.const_u32(1, s);
                let k_is_1 = b.bin(BinaryOp::Eq, kl, u1, ct.bool_ty, s);
                let choose_1_or_2 = b.stmt(
                    HirStmtKind::If {
                        cond: k_is_1,
                        then_body: vec![choose_1],
                        else_body: vec![choose_2],
                    },
                    s,
                );
                let kl = b.sym(k_sym, s);
                let u0 = b.const_u32(0, s);
                let k_is_0 = b.bin(BinaryOp::Eq, kl, u0, ct.bool_ty, s);
                let choose_corner = b.stmt(
                    HirStmtKind::If {
                        cond: k_is_0,
                        then_body: vec![choose_0],
                        else_body: vec![choose_1_or_2],
                    },
                    s,
                );

                let lhs = b.sym(strip.found, s);
                let rhs = b.const_bool(true, s);
                let set_found = b.assign_stmt(lhs, rhs, s);

                let l = b.sym(strip.emitted_tris, s);
                let r = b.sym(strip.want_tri, s);
                let tri_match = b.bin(BinaryOp::Eq, l, r, ct.bool_ty, s);
                let match_if = b.stmt(
                    HirStmtKind::If {
                        cond: tri_match,
                        then_body: vec![init_k, odd_if, choose_corner, set_found],
                        else_body: Vec::new(),
                    },
                    s,
                );

                let lhs = b.sym(strip.emitted_tris, s);
                let one = b.const_u32(1, s);
                let inc_tris = b.assign_op_stmt(AssignOp::AddAssign, lhs, one, s);

                let sc = b.sym(strip.strip_count, s);
                let two = b.const_u32(2, s);
                let sc_ge_2 = b.bin(BinaryOp::Ge, sc, two, ct.bool_ty, s);
                body.push(b.stmt(
                    HirStmtKind::If {
                        cond: sc_ge_2,
                        then_body: vec![match_if, inc_tris],
                        else_body: Vec::new(),
                    },
                    s,
                ));

                let lhs = b.sym(ring0, s);
                let rhs = b.sym(ring1, s);
                body.push(b.assign_stmt(lhs, rhs, s));
                let lhs = b.sym(ring1, s);
                let rhs = b.sym(cur_sym, s);
                body.push(b.assign_stmt(lhs, rhs, s));
                let lhs = b.sym(strip.strip_count, s);
                let one = b.const_u32(1, s);
                body.push(b.assign_op_stmt(AssignOp::AddAssign, lhs, one, s));
            }
        }
        GeomOutputPrim::LineStrip => {
            if let Some(ring0) = strip.ring0 {
                let mut seg_body: Vec<HirStmtId> = Vec::new();
                // Expand segment (ring0 -> cur) into a 2-triangle clip-space quad.
                let half_w = 0.002f32;
                let eps = 1e-6f32;

                let ndc_of = |b: &mut HirBuilder<'_>, v_sym: SymbolId| -> HirExprId {
                    let v1 = b.sym(v_sym, s);
                    let p1 = b.field(v1, 0, ct.vec4_ty, s);
                    let xy = b.expr(
                        HirExprKind::Swizzle {
                            base: p1,
                            indices: [0, 1, 0, 0],
                            len: 2,
                        },
                        ct.vec2_ty,
                        s,
                    );
                    let v2 = b.sym(v_sym, s);
                    let p2 = b.field(v2, 0, ct.vec4_ty, s);
                    let w = b.swizzle_scalar(p2, 3, ct.f32_ty, s);
                    let abs_w = b.builtin_call(BuiltinFn::Abs, vec![w], ct.f32_ty, s);
                    let eps_e = b.const_f32(eps, s);
                    let safe_w = b.builtin_call(BuiltinFn::Max, vec![abs_w, eps_e], ct.f32_ty, s);
                    let safe_w2 =
                        b.coerce(safe_w, Coercion::ScalarSplat(VecSize::Two), ct.vec2_ty, s);
                    b.bin(BinaryOp::Div, xy, safe_w2, ct.vec2_ty, s)
                };

                let ndc_a = ndc_of(&mut b, ring0);
                let ndc_b = ndc_of(&mut b, cur_sym);
                let delta_expr = b.bin(BinaryOp::Sub, ndc_b, ndc_a, ct.vec2_ty, s);
                let delta_sym = b.decl_local(&mut seg_body, "_gf_delta", ct.vec2_ty, delta_expr, s);

                let d_e = b.sym(delta_sym, s);
                let len_expr = b.builtin_call(BuiltinFn::Length, vec![d_e], ct.f32_ty, s);
                let len_sym = b.decl_local(&mut seg_body, "_gf_len", ct.f32_ty, len_expr, s);

                let d_for_y = b.sym(delta_sym, s);
                let dy = b.swizzle_scalar(d_for_y, 1, ct.f32_ty, s);
                let neg_dy = b.unary(UnaryOp::Neg, dy, ct.f32_ty, s);
                let d_for_x = b.sym(delta_sym, s);
                let dx = b.swizzle_scalar(d_for_x, 0, ct.f32_ty, s);
                let raw_perp = b.compose(ct.vec2_ty, vec![neg_dy, dx], s);
                let len_for_div = b.sym(len_sym, s);
                let eps_e = b.const_f32(eps, s);
                let safe_len =
                    b.builtin_call(BuiltinFn::Max, vec![len_for_div, eps_e], ct.f32_ty, s);
                let safe_len2 =
                    b.coerce(safe_len, Coercion::ScalarSplat(VecSize::Two), ct.vec2_ty, s);
                let norm_perp = b.bin(BinaryOp::Div, raw_perp, safe_len2, ct.vec2_ty, s);
                let z0 = b.const_f32(0.0, s);
                let o1 = b.const_f32(1.0, s);
                let fallback_perp = b.compose(ct.vec2_ty, vec![z0, o1], s);
                let l = b.sym(len_sym, s);
                let e = b.const_f32(eps, s);
                let len_gt = b.bin(BinaryOp::Gt, l, e, ct.bool_ty, s);
                let perp_init = b.expr(
                    HirExprKind::Ternary {
                        cond: len_gt,
                        then_expr: norm_perp,
                        else_expr: fallback_perp,
                    },
                    ct.vec2_ty,
                    s,
                );
                let perp_sym = b.decl_local(&mut seg_body, "_gf_perp", ct.vec2_ty, perp_init, s);

                let make_off = |b: &mut HirBuilder<'_>,
                                v_sym: SymbolId,
                                name: &str|
                 -> (SymbolId, HirStmtId) {
                    let v = b.sym(v_sym, s);
                    let p = b.field(v, 0, ct.vec4_ty, s);
                    let w = b.swizzle_scalar(p, 3, ct.f32_ty, s);
                    let hw = b.const_f32(half_w, s);
                    let scale = b.bin(BinaryOp::Mul, hw, w, ct.f32_ty, s);
                    let scale2 =
                        b.coerce(scale, Coercion::ScalarSplat(VecSize::Two), ct.vec2_ty, s);
                    let pe = b.sym(perp_sym, s);
                    let off_e = b.bin(BinaryOp::Mul, pe, scale2, ct.vec2_ty, s);
                    let off_sym = b.local(name, ct.vec2_ty, s);
                    let decl = b.local_decl(off_sym, Some(off_e), s);
                    (off_sym, decl)
                };

                let (off_a, decl_off_a) = make_off(&mut b, ring0, "_gf_off_a");
                let (off_b, decl_off_b) = make_off(&mut b, cur_sym, "_gf_off_b");
                seg_body.push(decl_off_a);
                seg_body.push(decl_off_b);

                let emit_quad_corner = |b: &mut HirBuilder<'_>,
                                        src_v: SymbolId,
                                        off_v: SymbolId,
                                        add: bool|
                 -> Vec<HirStmtId> {
                    let lhs = b.sym(strip.chosen, s);
                    let rhs = b.sym(src_v, s);
                    let copy = b.assign_stmt(lhs, rhs, s);
                    let ox_base = b.sym(off_v, s);
                    let ox = b.swizzle_scalar(ox_base, 0, ct.f32_ty, s);
                    let oy_base = b.sym(off_v, s);
                    let oy = b.swizzle_scalar(oy_base, 1, ct.f32_ty, s);
                    let shift = mk_offset_pos_stmt(b, ct, strip.chosen, ox, oy, add);
                    vec![copy, shift]
                };

                // Triangle 0: (a - off_a, b - off_b, b + off_b); Triangle 1: (a - off_a, b + off_b, a + off_a)
                let t0 = [
                    emit_quad_corner(&mut b, ring0, off_a, false),
                    emit_quad_corner(&mut b, cur_sym, off_b, false),
                    emit_quad_corner(&mut b, cur_sym, off_b, true),
                ];
                let t1 = [
                    emit_quad_corner(&mut b, ring0, off_a, false),
                    emit_quad_corner(&mut b, cur_sym, off_b, true),
                    emit_quad_corner(&mut b, ring0, off_a, true),
                ];
                emit_quad_triangles(&mut b, ct, strip, t0, t1, &mut seg_body);

                let sc = b.sym(strip.strip_count, s);
                let one = b.const_u32(1, s);
                let sc_ge_1 = b.bin(BinaryOp::Ge, sc, one, ct.bool_ty, s);
                body.push(b.stmt(
                    HirStmtKind::If {
                        cond: sc_ge_1,
                        then_body: seg_body,
                        else_body: Vec::new(),
                    },
                    s,
                ));

                let l = b.sym(ring0, s);
                let r = b.sym(cur_sym, s);
                body.push(b.assign_stmt(l, r, s));
                let l = b.sym(strip.strip_count, s);
                let r = b.const_u32(1, s);
                body.push(b.assign_op_stmt(AssignOp::AddAssign, l, r, s));
            }
        }
        GeomOutputPrim::Points => {
            let c = b.sym(cur_sym, s);
            let cur_p = b.field(c, 0, ct.vec4_ty, s);
            let w_val = b.swizzle_scalar(cur_p, 3, ct.f32_ty, s);
            let hw = b.const_f32(0.002, s);
            let d_init = b.bin(BinaryOp::Mul, hw, w_val, ct.f32_ty, s);
            let d_sym = b.decl_local(&mut body, "_gf_pt_d", ct.f32_ty, d_init, s);

            let pt_corner = |b: &mut HirBuilder<'_>, sx: f32, sy: f32| -> Vec<HirStmtId> {
                let lhs = b.sym(strip.chosen, s);
                let rhs = b.sym(cur_sym, s);
                let copy = b.assign_stmt(lhs, rhs, s);
                let d1 = b.sym(d_sym, s);
                let sx_e = b.const_f32(sx, s);
                let dx = b.bin(BinaryOp::Mul, d1, sx_e, ct.f32_ty, s);
                let d2 = b.sym(d_sym, s);
                let sy_e = b.const_f32(sy, s);
                let dy = b.bin(BinaryOp::Mul, d2, sy_e, ct.f32_ty, s);
                let shift = mk_offset_pos_stmt(b, ct, strip.chosen, dx, dy, true);
                vec![copy, shift]
            };

            let t0 = [
                pt_corner(&mut b, -1.0, -1.0),
                pt_corner(&mut b, 1.0, -1.0),
                pt_corner(&mut b, 1.0, 1.0),
            ];
            let t1 = [
                pt_corner(&mut b, -1.0, -1.0),
                pt_corner(&mut b, 1.0, 1.0),
                pt_corner(&mut b, -1.0, 1.0),
            ];
            emit_quad_triangles(&mut b, ct, strip, t0, t1, &mut body);
        }
    }

    match b.register_fn("_gf_emit_vertex", Vec::new(), ct.void, body, false, s) {
        Ok(fid) => fid,
        Err(diag) => {
            diags.push(diag);
            fallback_fn
        }
    }
}

fn emit_quad_triangles(
    b: &mut HirBuilder<'_>,
    ct: CommonTypes,
    strip: &StripGlobals,
    t0: [Vec<HirStmtId>; 3],
    t1: [Vec<HirStmtId>; 3],
    out: &mut Vec<HirStmtId>,
) {
    let s = Span::SYNTHETIC;
    let [t0_c0, t0_c1, t0_c2] = t0;
    let t0_sel = build_corner_dispatch(b, ct, strip.want_corner, t0_c0, t0_c1, t0_c2);
    let l = b.sym(strip.found, s);
    let r = b.const_bool(true, s);
    let t0_found = b.assign_stmt(l, r, s);
    let l = b.sym(strip.emitted_tris, s);
    let r = b.sym(strip.want_tri, s);
    let t0_cond = b.bin(BinaryOp::Eq, l, r, ct.bool_ty, s);
    out.push(b.stmt(
        HirStmtKind::If {
            cond: t0_cond,
            then_body: vec![t0_sel, t0_found],
            else_body: Vec::new(),
        },
        s,
    ));

    let [t1_c0, t1_c1, t1_c2] = t1;
    let t1_sel = build_corner_dispatch(b, ct, strip.want_corner, t1_c0, t1_c1, t1_c2);
    let l = b.sym(strip.found, s);
    let r = b.const_bool(true, s);
    let t1_found = b.assign_stmt(l, r, s);
    let e = b.sym(strip.emitted_tris, s);
    let u1 = b.const_u32(1, s);
    let next = b.bin(BinaryOp::Add, e, u1, ct.u32_ty, s);
    let w = b.sym(strip.want_tri, s);
    let t1_cond = b.bin(BinaryOp::Eq, next, w, ct.bool_ty, s);
    out.push(b.stmt(
        HirStmtKind::If {
            cond: t1_cond,
            then_body: vec![t1_sel, t1_found],
            else_body: Vec::new(),
        },
        s,
    ));

    let l = b.sym(strip.emitted_tris, s);
    let r = b.const_u32(2, s);
    out.push(b.assign_op_stmt(AssignOp::AddAssign, l, r, s));
}

fn build_corner_dispatch(
    b: &mut HirBuilder<'_>,
    ct: CommonTypes,
    want_corner: SymbolId,
    c0: Vec<HirStmtId>,
    c1: Vec<HirStmtId>,
    c2: Vec<HirStmtId>,
) -> HirStmtId {
    let s = Span::SYNTHETIC;
    let l = b.sym(want_corner, s);
    let r = b.const_u32(1, s);
    let is_1 = b.bin(BinaryOp::Eq, l, r, ct.bool_ty, s);
    let branch_1_2 = b.stmt(
        HirStmtKind::If {
            cond: is_1,
            then_body: c1,
            else_body: c2,
        },
        s,
    );
    let l = b.sym(want_corner, s);
    let r = b.const_u32(0, s);
    let is_0 = b.bin(BinaryOp::Eq, l, r, ct.bool_ty, s);
    b.stmt(
        HirStmtKind::If {
            cond: is_0,
            then_body: c0,
            else_body: vec![branch_1_2],
        },
        s,
    )
}

fn synthesize_end_primitive_fn(
    vert: &mut TypedStage,
    ct: CommonTypes,
    output_prim: GeomOutputPrim,
    strip: &StripGlobals,
    fallback_fn: HirFuncId,
    diags: &mut DiagnosticBag,
) -> HirFuncId {
    let s = Span::SYNTHETIC;
    let mut b = HirBuilder::new(vert);
    // WARN(spec-reading): EndPrimitive resets the strip vertex counter to 0 for strips and is a no-op for points, GLSL 4.60 §8.15
    let body = match output_prim {
        GeomOutputPrim::TriangleStrip | GeomOutputPrim::LineStrip => {
            let lhs = b.sym(strip.strip_count, s);
            let rhs = b.const_u32(0, s);
            vec![b.assign_stmt(lhs, rhs, s)]
        }
        GeomOutputPrim::Points => Vec::new(),
    };
    match b.register_fn("_gf_end_primitive", Vec::new(), ct.void, body, false, s) {
        Ok(fid) => fid,
        Err(diag) => {
            diags.push(diag);
            fallback_fn
        }
    }
}

fn collect_used_geom_symbols(
    stage: &TypedStage,
    reachable_funcs: &[HirFuncId],
    diags: &mut DiagnosticBag,
) -> BTreeSet<SymbolId> {
    match hir_walk::collect_symbols_in_funcs(
        stage,
        reachable_funcs,
        true,
        BlockMemberExpand::Interface,
    ) {
        Ok(used) => used,
        Err(err) => {
            err.report_for_stage(stage, Some("geometry folding"), None, diags);
            BTreeSet::new()
        }
    }
}

struct BodyImporter<'a> {
    type_cache: &'a mut BTreeMap<TypeId, TypeId>,
    max_type_depth: usize,
    sym_map: &'a mut BTreeMap<SymbolId, SymbolId>,
    iface_member_map: &'a BTreeMap<SymbolId, (SymbolId, u32)>,
    gl_in: Option<&'a GlInBinding>,
    func_map: &'a BTreeMap<HirFuncId, HirFuncId>,
    emit_vertex_fn: HirFuncId,
    end_primitive_fn: HirFuncId,
    span_offset: u32,
    ct: CommonTypes,
    diags: &'a mut DiagnosticBag,
    found_storage_write: bool,
    last_src_span: Option<Span>,
}

impl BodyImporter<'_> {
    fn make_void_call_stmt(&self, dst: &mut TypedStage, func: HirFuncId, span: Span) -> HirStmtId {
        let mut b = HirBuilder::new(dst);
        let call = b.call(CallTarget::User(func), Vec::new(), self.ct.void, span);
        b.stmt(HirStmtKind::Expr(call), span)
    }

    fn emit_or_end_stream_stmt(
        &mut self,
        src: &TypedStage,
        dst: &mut TypedStage,
        target_fn: HirFuncId,
        stream_zero: bool,
        src_span: Span,
        span: Span,
    ) -> HirStmtId {
        if stream_zero {
            self.make_void_call_stmt(dst, target_fn, span)
        } else {
            self.diags.stage_error(
                src,
                DiagCode::UnsupportedFeature,
                Some(src_span),
                "geometry shader vertex streams other than 0 are not supported",
            );
            HirBuilder::new(dst).stmt(HirStmtKind::Empty, span)
        }
    }
}

impl HirCloneHooks for BodyImporter<'_> {
    fn map_type(
        &mut self,
        src: &TypedStage,
        dst: &mut TypedStage,
        ty: TypeId,
    ) -> Result<TypeId, HirWalkError> {
        dst.types
            .import_from(&src.types, ty, self.type_cache, self.max_type_depth)
            .map_err(|()| {
                self.diags.stage_error(
                    src,
                    DiagCode::TypeDepthExceeded,
                    self.last_src_span,
                    "type depth exceeded during geometry folding",
                );
                HirWalkError::HookFailed
            })
    }

    fn map_span(&mut self, span: Span) -> Span {
        self.last_src_span = Some(span);
        shift_span(span, self.span_offset)
    }

    fn map_symbol(
        &mut self,
        src: &TypedStage,
        dst: &mut TypedStage,
        sym: SymbolId,
    ) -> Result<SymbolId, HirWalkError> {
        if let Some(&mapped) = self.sym_map.get(&sym) {
            return Ok(mapped);
        }
        self.clone_local(src, dst, sym)
    }

    fn map_func(
        &mut self,
        src: &TypedStage,
        _dst: &mut TypedStage,
        func: HirFuncId,
        span: Span,
    ) -> Result<HirFuncId, HirWalkError> {
        if let Some(&mapped) = self.func_map.get(&func) {
            Ok(mapped)
        } else {
            self.diags.stage_error(
                src,
                DiagCode::InternalError,
                Some(span),
                format!(
                    "geometry fold: unmapped geometry function `{}`",
                    src.functions[func].name
                ),
            );
            Err(HirWalkError::HookFailed)
        }
    }

    fn clone_local(
        &mut self,
        src: &TypedStage,
        dst: &mut TypedStage,
        sym: SymbolId,
    ) -> Result<SymbolId, HirWalkError> {
        // WARN(spec-reading): clone_stmts_into clones LocalDecl.init before clone_local binds the new inner local in sym_map so `T x = x;` reads the outer binding, GLSL 4.60 §4.2
        let s = &src.symbols.symbols[sym];
        let ty = import_geom_type(
            src,
            dst,
            s.ty,
            self.type_cache,
            self.max_type_depth,
            s.span,
            self.diags,
        );
        let const_init = s.const_init.as_ref().map(|c| {
            import_geom_const(
                src,
                dst,
                c,
                self.type_cache,
                self.max_type_depth,
                s.span,
                self.diags,
            )
        });
        let kind = match &s.kind {
            SymbolKind::Local => SymbolKind::Local,
            SymbolKind::Param { dir } => SymbolKind::Param { dir: *dir },
            SymbolKind::Const(c) => SymbolKind::Const(import_geom_const(
                src,
                dst,
                c,
                self.type_cache,
                self.max_type_depth,
                s.span,
                self.diags,
            )),
            _ => {
                // Non-local symbols must be remapped before body import; never clone stale IDs.
                self.diags.stage_error(
                    src,
                    DiagCode::InternalError,
                    Some(s.span),
                    format!("geometry fold: unmapped non-local symbol `{}`", s.name),
                );
                SymbolKind::Local
            }
        };
        let mut new_s = Symbol::new(
            s.name.clone(),
            ty,
            kind,
            shift_span(s.span, self.span_offset),
        );
        new_s.memory = s.memory;
        new_s.precise = s.precise;
        new_s.const_init = const_init;
        let new_sym = dst.symbols.symbols.alloc(new_s);
        self.sym_map.insert(sym, new_sym);
        Ok(new_sym)
    }

    fn override_expr(
        &mut self,
        src: &TypedStage,
        dst: &mut TypedStage,
        id: HirExprId,
    ) -> Result<Option<HirExprId>, HirWalkError> {
        let src_expr = &src.exprs[id];
        if matches!(
            &src_expr.kind,
            HirExprKind::Call {
                target: CallTarget::Builtin(
                    BuiltinFn::EmitVertex
                        | BuiltinFn::EndPrimitive
                        | BuiltinFn::EmitStreamVertex
                        | BuiltinFn::EndStreamPrimitive
                ),
                ..
            }
        ) {
            self.diags.stage_error(
                src,
                DiagCode::InternalError,
                Some(src_expr.span),
                "geometry fold: unlowered EmitVertex/EndPrimitive builtin call reached lowering",
            );
            return Err(HirWalkError::HookFailed);
        }
        if let HirExprKind::Symbol(old_sym) = src_expr.kind
            && let Some(&(block_sym, field_index)) = self.iface_member_map.get(&old_sym)
        {
            let span = shift_span(src_expr.span, self.span_offset);
            let ty = import_geom_type(
                src,
                dst,
                src_expr.ty,
                self.type_cache,
                self.max_type_depth,
                src_expr.span,
                self.diags,
            );
            let mut b = HirBuilder::new(dst);
            let base = b.sym(block_sym, span);
            return Ok(Some(b.field(base, field_index, ty, span)));
        }
        Ok(None)
    }

    fn override_stmt(
        &mut self,
        src: &TypedStage,
        dst: &mut TypedStage,
        id: HirStmtId,
    ) -> Result<Option<HirStmtId>, HirWalkError> {
        let src_span = src.stmts[id].span;
        let span = shift_span(src_span, self.span_offset);
        // WARN(spec-reading): EmitVertex/EndPrimitive lower to calls to synthesized strip helpers on stream 0 and reject any non-zero stream as unsupported, GLSL 4.60 §8.15
        match &src.stmts[id].kind {
            HirStmtKind::EmitVertex { stream } => Ok(Some(self.emit_or_end_stream_stmt(
                src,
                dst,
                self.emit_vertex_fn,
                *stream == 0,
                src_span,
                span,
            ))),
            HirStmtKind::EndPrimitive { stream } => Ok(Some(self.emit_or_end_stream_stmt(
                src,
                dst,
                self.end_primitive_fn,
                *stream == 0,
                src_span,
                span,
            ))),
            _ => Ok(None),
        }
    }

    fn post_clone_expr(
        &mut self,
        src: &TypedStage,
        dst: &mut TypedStage,
        orig_id: HirExprId,
        cloned: &mut HirExpr,
    ) -> Result<(), HirWalkError> {
        match &cloned.kind {
            HirExprKind::Unary {
                op: UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec,
                operand,
            } => {
                if is_storage_target(*operand, dst, self.diags) {
                    self.found_storage_write = true;
                }
            }
            HirExprKind::Assign { lhs, .. } => {
                if is_storage_target(*lhs, dst, self.diags) {
                    self.found_storage_write = true;
                }
            }
            HirExprKind::ImageAtomic { .. } => {
                self.found_storage_write = true;
            }
            HirExprKind::Call {
                target: CallTarget::Builtin(b),
                ..
            } if is_side_effect_builtin(*b) => {
                self.found_storage_write = true;
            }
            HirExprKind::Index { base, .. } => {
                if let Some(elem_ty) = dst.types.get(dst.exprs[*base].ty).elem_ty() {
                    cloned.ty = elem_ty;
                }
            }
            HirExprKind::Field { base, field_index } => {
                if let Some(binding) = self.gl_in
                    && binding.unsupported_fields.contains(field_index)
                    && let HirExprKind::Index { base: array, .. } = dst.exprs[*base].kind
                    && matches!(dst.exprs[array].kind, HirExprKind::Symbol(sym) if sym == binding.sym)
                    && let Type::Struct(def) = dst.types.get(binding.elem_ty)
                {
                    let field = &def.fields[*field_index as usize].name;
                    self.diags.stage_error(
                        src,
                        DiagCode::UnsupportedFeature,
                        Some(src.exprs[orig_id].span),
                        format!("geometry shader input `gl_in[].{field}` is not supported by geometry folding"),
                    );
                    return Err(HirWalkError::HookFailed);
                }
            }
            HirExprKind::RuntimeArrayLength { array } => {
                // An imported length of a fixed-size geometry input is constant.
                let arr_id = *array;
                if let Type::Array {
                    size: ArraySize::Constant(n),
                    ..
                } = *dst.types.get(dst.exprs[arr_id].ty)
                {
                    let folded = match dst.types.get(cloned.ty) {
                        Type::Scalar(ScalarTy::U32) => HirExprKind::Const(ConstValue::U32(n)),
                        _ => HirExprKind::Const(ConstValue::I32(n as i32)),
                    };
                    cloned.kind = folded;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn post_clone_stmt(
        &mut self,
        _src: &TypedStage,
        _dst: &mut TypedStage,
        _orig_id: HirStmtId,
        cloned: &mut HirStmt,
    ) -> Result<(), HirWalkError> {
        if matches!(cloned.kind, HirStmtKind::ImageStore { .. }) {
            self.found_storage_write = true;
        }
        Ok(())
    }
}

fn is_side_effect_builtin(b: BuiltinFn) -> bool {
    b == BuiltinFn::ImageStore || b.is_memory_atomic()
}

fn is_storage_target(eid: HirExprId, stage: &TypedStage, diags: &mut DiagnosticBag) -> bool {
    // WARN(spec-reading): storage write detection unwraps Index, Field, Swizzle, and Coerce nodes to find a root StorageBlock or StorageBlockMember symbol, GLSL 4.60 §4.3.7
    match hir_walk::expr_targets_storage_block(stage, eid) {
        Ok(is_storage) => is_storage,
        Err(err) => {
            err.report_for_stage(stage, Some("geometry folding"), None, diags);
            false
        }
    }
}

fn clone_expr_or_zero(
    stage: &mut TypedStage,
    eid: HirExprId,
    diags: &mut DiagnosticBag,
) -> HirExprId {
    let empty = BTreeMap::new();
    match hir_walk::clone_expr_in_stage(stage, eid, &empty, MAX_WALK_DEPTH) {
        Ok(cloned) => cloned,
        Err(err) => {
            err.report_for_stage(stage, Some("geometry folding"), None, diags);
            let (ty, span) = if eid.index() < stage.exprs.len() {
                (stage.exprs[eid].ty, stage.exprs[eid].span)
            } else {
                (stage.types.intern(Type::Void), Span::SYNTHETIC)
            };
            HirBuilder::new(stage).zero_value(ty, span)
        }
    }
}

fn guard_function_side_effects(
    stage: &mut TypedStage,
    fid: HirFuncId,
    primary_sym: SymbolId,
    diags: &mut DiagnosticBag,
) {
    let body = stage.functions[fid].body.clone();
    let new_body = body
        .iter()
        .map(|&s| guard_stmt(stage, s, primary_sym, 0, diags))
        .collect();
    stage.functions[fid].body = new_body;
}

fn wrap_in_primary_if(
    stage: &mut TypedStage,
    inner: HirStmtId,
    primary_sym: SymbolId,
) -> HirStmtId {
    let span = stage.stmts[inner].span;
    let mut b = HirBuilder::new(stage);
    let cond = b.sym(primary_sym, Span::SYNTHETIC);
    b.stmt(
        HirStmtKind::If {
            cond,
            then_body: vec![inner],
            else_body: Vec::new(),
        },
        span,
    )
}

fn guard_stmt(
    stage: &mut TypedStage,
    sid: HirStmtId,
    primary_sym: SymbolId,
    depth: usize,
    diags: &mut DiagnosticBag,
) -> HirStmtId {
    if depth > MAX_WALK_DEPTH {
        diags.stage_error(
            stage,
            DiagCode::ParseDepthExceeded,
            Some(stage.stmts[sid].span),
            "nesting depth exceeded while guarding geometry-fold side effects",
        );
        return sid;
    }
    let mut kind = stage.stmts[sid].kind.clone();
    match &kind {
        HirStmtKind::ImageStore { .. } => {
            hir_walk::map_stmt_child_items(&mut kind, &mut |child| match child {
                HirStmtChildMut::Expr(e) => {
                    *e = guard_expr(stage, *e, primary_sym, depth + 1, diags);
                }
                HirStmtChildMut::Stmt(s) => {
                    *s = guard_stmt(stage, *s, primary_sym, depth + 1, diags);
                }
            });
            stage.stmts[sid].kind = kind;
            wrap_in_primary_if(stage, sid, primary_sym)
        }
        HirStmtKind::Expr(eid) => {
            let eid = *eid;
            let mut top_kind = stage.exprs[eid].kind.clone();
            let guard_top = match &top_kind {
                HirExprKind::Assign { lhs, .. } => is_storage_target(*lhs, stage, diags),
                HirExprKind::Unary { op, operand } => {
                    matches!(
                        op,
                        UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec
                    ) && is_storage_target(*operand, stage, diags)
                }
                HirExprKind::Call {
                    target: CallTarget::Builtin(b),
                    ..
                } => is_side_effect_builtin(*b),
                HirExprKind::ImageAtomic { .. } => true,
                HirExprKind::Const(_)
                | HirExprKind::ZeroValue
                | HirExprKind::Symbol(_)
                | HirExprKind::Coerce { .. }
                | HirExprKind::Binary { .. }
                | HirExprKind::Ternary { .. }
                | HirExprKind::Call { .. }
                | HirExprKind::Index { .. }
                | HirExprKind::Field { .. }
                | HirExprKind::Swizzle { .. }
                | HirExprKind::RuntimeArrayLength { .. }
                | HirExprKind::Compose { .. }
                | HirExprKind::Sequence(_)
                | HirExprKind::SampleImage { .. }
                | HirExprKind::LoadImage { .. }
                | HirExprKind::ImageQuery { .. } => false,
            };
            if guard_top {
                hir_walk::map_expr_children(&mut top_kind, &mut |e| {
                    guard_expr(stage, e, primary_sym, depth + 1, diags)
                });
                stage.exprs[eid].kind = top_kind;
                wrap_in_primary_if(stage, sid, primary_sym)
            } else {
                let new_e = guard_expr(stage, eid, primary_sym, depth + 1, diags);
                stage.stmts[sid].kind = HirStmtKind::Expr(new_e);
                sid
            }
        }
        HirStmtKind::Empty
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
        | HirStmtKind::EndPrimitive { .. } => {
            hir_walk::map_stmt_child_items(&mut kind, &mut |child| match child {
                HirStmtChildMut::Expr(e) => {
                    *e = guard_expr(stage, *e, primary_sym, depth + 1, diags);
                }
                HirStmtChildMut::Stmt(s) => {
                    *s = guard_stmt(stage, *s, primary_sym, depth + 1, diags);
                }
            });
            stage.stmts[sid].kind = kind;
            sid
        }
    }
}

fn one_expr_for_type(
    stage: &mut TypedStage,
    ty: TypeId,
    span: Span,
    diags: &mut DiagnosticBag,
) -> HirExprId {
    let scalar_one = |stage: &mut TypedStage, s: ScalarTy| -> Option<HirExprId> {
        let val = match s {
            ScalarTy::I32 => ConstValue::I32(1),
            ScalarTy::U32 => ConstValue::U32(1),
            ScalarTy::F32 => ConstValue::F32(1.0),
            ScalarTy::F64 => ConstValue::F64(1.0),
            ScalarTy::Bool => return None,
        };
        let s_ty = stage.types.scalar(s);
        Some(HirBuilder::new(stage).expr(HirExprKind::Const(val), s_ty, span))
    };
    match stage.types.get(ty).clone() {
        Type::Scalar(s) => {
            if let Some(e) = scalar_one(stage, s) {
                return e;
            }
        }
        Type::Vector { scalar, size } => {
            if let Some(s_expr) = scalar_one(stage, scalar) {
                return HirBuilder::new(stage).coerce(
                    s_expr,
                    Coercion::ScalarSplat(size),
                    ty,
                    span,
                );
            }
        }
        Type::Matrix { scalar, cols, rows } => {
            let col_ty = stage.types.vec(scalar, rows);
            let mut col_exprs = Vec::with_capacity(cols.count() as usize);
            let mut ok = true;
            for _ in 0..cols.count() {
                if let Some(s_expr) = scalar_one(stage, scalar) {
                    col_exprs.push(HirBuilder::new(stage).coerce(
                        s_expr,
                        Coercion::ScalarSplat(rows),
                        col_ty,
                        span,
                    ));
                } else {
                    ok = false;
                    break;
                }
            }
            if ok {
                return HirBuilder::new(stage).compose(ty, col_exprs, span);
            }
        }
        _ => {}
    }
    diags.stage_error(
        stage,
        DiagCode::InternalError,
        Some(span),
        "geometry fold: unsupported type for pre-increment/pre-decrement storage guard",
    );
    HirBuilder::new(stage).zero_value(ty, span)
}

fn guard_expr(
    stage: &mut TypedStage,
    eid: HirExprId,
    primary_sym: SymbolId,
    depth: usize,
    diags: &mut DiagnosticBag,
) -> HirExprId {
    if depth > MAX_WALK_DEPTH {
        diags.stage_error(
            stage,
            DiagCode::ParseDepthExceeded,
            Some(stage.exprs[eid].span),
            "nesting depth exceeded while guarding geometry-fold side effects",
        );
        return eid;
    }
    let orig_ty = stage.exprs[eid].ty;
    let span = stage.exprs[eid].span;
    let mut kind = stage.exprs[eid].kind.clone();
    hir_walk::map_expr_children(&mut kind, &mut |e| {
        guard_expr(stage, e, primary_sym, depth + 1, diags)
    });
    stage.exprs[eid].kind = kind.clone();
    // WARN(spec-reading): value-used storage mutations become _gf_primary ? op : fallback, with pre-inc/dec and compound assignments computing post-write values on non-primary lanes and atomics reading the target, GLSL 4.60 §5.8, §5.9, §8.11
    let fallback = match kind {
        HirExprKind::Unary { op, operand }
            if matches!(
                op,
                UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec
            ) && is_storage_target(operand, stage, diags) =>
        {
            let base_val = clone_expr_or_zero(stage, operand, diags);
            match op {
                UnaryOp::PreInc => {
                    let one = one_expr_for_type(stage, orig_ty, span, diags);
                    HirBuilder::new(stage).bin(BinaryOp::Add, base_val, one, orig_ty, span)
                }
                UnaryOp::PreDec => {
                    let one = one_expr_for_type(stage, orig_ty, span, diags);
                    HirBuilder::new(stage).bin(BinaryOp::Sub, base_val, one, orig_ty, span)
                }
                _ => base_val,
            }
        }
        HirExprKind::Assign { op, lhs, rhs } if is_storage_target(lhs, stage, diags) => {
            if let Some(bin_op) = op.to_binary_op() {
                let l_val = clone_expr_or_zero(stage, lhs, diags);
                let r_val = clone_expr_or_zero(stage, rhs, diags);
                HirBuilder::new(stage).bin(bin_op, l_val, r_val, orig_ty, span)
            } else {
                clone_expr_or_zero(stage, rhs, diags)
            }
        }
        HirExprKind::Call {
            target: CallTarget::Builtin(b),
            args,
        } if b.is_memory_atomic() && !args.is_empty() => clone_expr_or_zero(stage, args[0], diags),
        HirExprKind::ImageAtomic { .. } => {
            build_image_atomic_fallback(stage, eid, orig_ty, span, diags)
        }
        HirExprKind::Const(_)
        | HirExprKind::ZeroValue
        | HirExprKind::Symbol(_)
        | HirExprKind::Coerce { .. }
        | HirExprKind::Unary { .. }
        | HirExprKind::Binary { .. }
        | HirExprKind::Assign { .. }
        | HirExprKind::Ternary { .. }
        | HirExprKind::Call { .. }
        | HirExprKind::Index { .. }
        | HirExprKind::Field { .. }
        | HirExprKind::Swizzle { .. }
        | HirExprKind::RuntimeArrayLength { .. }
        | HirExprKind::Compose { .. }
        | HirExprKind::Sequence(_)
        | HirExprKind::SampleImage { .. }
        | HirExprKind::LoadImage { .. }
        | HirExprKind::ImageQuery { .. } => return eid,
    };
    let mut b = HirBuilder::new(stage);
    let cond = b.sym(primary_sym, Span::SYNTHETIC);
    b.expr(
        HirExprKind::Ternary {
            cond,
            then_expr: eid,
            else_expr: fallback,
        },
        orig_ty,
        span,
    )
}

fn build_image_atomic_fallback(
    stage: &mut TypedStage,
    atomic: HirExprId,
    ret_ty: TypeId,
    span: Span,
    diags: &mut DiagnosticBag,
) -> HirExprId {
    let cloned =
        match hir_walk::clone_expr_in_stage(stage, atomic, &BTreeMap::new(), MAX_WALK_DEPTH) {
            Ok(cloned) => cloned,
            Err(err) => {
                err.report_for_stage(stage, Some("geometry folding"), Some(span), diags);
                return HirBuilder::new(stage).zero_value(ret_ty, span);
            }
        };
    let HirExprKind::ImageAtomic { operands, .. } = stage.exprs[cloned].kind else {
        diags.stage_error(
            stage,
            DiagCode::InternalError,
            Some(span),
            "geometry fold: expected a prepared image atomic",
        );
        return HirBuilder::new(stage).zero_value(ret_ty, span);
    };

    let ret_scalar = match stage.types.get(ret_ty) {
        Type::Scalar(s) => *s,
        _ => {
            diags.stage_error(
                stage,
                DiagCode::InternalError,
                Some(span),
                "geometry fold: image atomic return type is not scalar",
            );
            return HirBuilder::new(stage).zero_value(ret_ty, span);
        }
    };
    let load_vec4_ty = stage.types.vec(ret_scalar, VecSize::Four);
    let mut b = HirBuilder::new(stage);
    // WARN(spec-reading): non-primary lanes replace imageAtomic* with imageLoad(...).x at the prepared address so image storage is mutated only once per primitive, GLSL 4.60 §8.12
    let load_expr = b.expr(
        HirExprKind::LoadImage {
            image: operands.image,
            coord: operands.position,
            array_index: operands.array_index,
            sample: operands.sample,
            level: None,
            coord_capture: operands.coord_capture,
        },
        load_vec4_ty,
        span,
    );
    b.swizzle_scalar(load_expr, 0, ret_ty, span)
}

#[allow(clippy::too_many_arguments)]
fn synthesize_vs_stage_fn(
    vert: &mut TypedStage,
    ct: CommonTypes,
    vs_main_fn: HirFuncId,
    vs_out_ty: TypeId,
    vs_out_fields: &[(String, TypeId, SymbolId)],
    vs_builtins: &VsBuiltins,
    vs_outputs: &[VsOutputInfo],
    vs_global_inits: &[(SymbolId, HirExprId)],
    pull_block_sym: Option<SymbolId>,
    pulled_fields: &[PullFieldInfo],
    diags: &mut DiagnosticBag,
) -> HirFuncId {
    let s = Span::SYNTHETIC;
    let param_sym = HirBuilder::new(vert).param("in_vertex_idx", ct.u32_ty, s);
    let mut body: Vec<HirStmtId> = Vec::new();

    if let Some(vi_i) = vs_builtins.vertex_id {
        let mut b = HirBuilder::new(vert);
        let lhs = b.sym(vi_i, s);
        let idx_e = b.sym(param_sym, s);
        let cast = b.coerce(idx_e, Coercion::UintToInt, ct.i32_ty, s);
        body.push(b.assign_stmt(lhs, cast, s));
    }

    if let Some(block_sym) = pull_block_sym {
        let block_ty = vert.symbols.symbols[block_sym].ty;
        let arr_ty = match vert.types.get(block_ty) {
            Type::Struct(def) => def.fields.first().map(|f| f.ty),
            _ => None,
        };
        let vertex_ty = arr_ty.and_then(|a| vert.types.get(a).elem_ty());
        if let (Some(arr_ty), Some(vertex_ty)) = (arr_ty, vertex_ty) {
            for pf in pulled_fields {
                let mut val = {
                    let mut b = HirBuilder::new(vert);
                    let blk = b.sym(block_sym, s);
                    let arr = b.field(blk, 0, arr_ty, s);
                    let idx = b.sym(param_sym, s);
                    let elem = b.index(arr, idx, vertex_ty, s);
                    b.field(elem, pf.field_index, pf.stored_ty, s)
                };
                if pf.needs_bool_conv {
                    val = convert_storage_u32_to_bool(vert, val, pf.target_ty, diags);
                }
                let mut b = HirBuilder::new(vert);
                let lhs = b.sym(pf.target_sym, s);
                body.push(b.assign_stmt(lhs, val, s));
            }
        } else {
            diags.stage_error(
                vert,
                DiagCode::InternalError,
                None,
                "geometry fold: synthesized vertex pull block has invalid layout",
            );
        }
    }

    // Reset VS outputs before invoking `_gf_vs_main` for this vertex.
    let writes_storage = vert.functions[vs_main_fn].writes_storage;
    let mut b = HirBuilder::new(vert);
    {
        let lhs = b.sym(vs_builtins.position, s);
        let zero = b.zero_value(ct.vec4_ty, s);
        body.push(b.assign_stmt(lhs, zero, s));
    }
    if let Some(ps) = vs_builtins.point_size {
        let lhs = b.sym(ps, s);
        let one = b.const_f32(1.0, s);
        body.push(b.assign_stmt(lhs, one, s));
    }
    if let Some(cd) = vs_builtins.clip_distance {
        let ty = b.stage.symbols.symbols[cd].ty;
        let lhs = b.sym(cd, s);
        let zero = b.zero_value(ty, s);
        body.push(b.assign_stmt(lhs, zero, s));
    }
    if let Some(cd) = vs_builtins.cull_distance {
        let ty = b.stage.symbols.symbols[cd].ty;
        let lhs = b.sym(cd, s);
        let zero = b.zero_value(ty, s);
        body.push(b.assign_stmt(lhs, zero, s));
    }
    for out in vs_outputs {
        let lhs = b.sym(out.sym, s);
        let zero = b.zero_value(out.ty, s);
        body.push(b.assign_stmt(lhs, zero, s));
    }

    for &(sym, init_expr) in vs_global_inits {
        let lhs = b.sym(sym, s);
        body.push(b.assign_stmt(lhs, init_expr, s));
    }

    let call_vs = b.call(CallTarget::User(vs_main_fn), Vec::new(), ct.void, s);
    body.push(b.stmt(HirStmtKind::Expr(call_vs), s));

    let components: Vec<HirExprId> = vs_out_fields
        .iter()
        .map(|(_, _, sym)| b.sym(*sym, s))
        .collect();
    let ret_val = b.compose(vs_out_ty, components, s);
    body.push(b.return_stmt(Some(ret_val), s));

    match b.register_fn(
        "_gf_vs_stage",
        vec![(param_sym, ParamDir::In)],
        vs_out_ty,
        body,
        writes_storage,
        s,
    ) {
        Ok(fid) => fid,
        Err(diag) => {
            diags.push(diag);
            vs_main_fn
        }
    }
}

fn convert_storage_u32_to_bool(
    stage: &mut TypedStage,
    val: HirExprId,
    target_ty: TypeId,
    diags: &mut DiagnosticBag,
) -> HirExprId {
    let s = Span::SYNTHETIC;
    match stage.types.get(target_ty).clone() {
        Type::Scalar(ScalarTy::Bool)
        | Type::Vector {
            scalar: ScalarTy::Bool,
            ..
        } => HirBuilder::new(stage).coerce(val, Coercion::U32ToBool, target_ty, s),
        Type::Array {
            elem,
            size: ArraySize::Constant(n),
            ..
        } => {
            let Some(stored_elem) = stage.types.get(stage.exprs[val].ty).elem_ty() else {
                diags.stage_error(
                    stage,
                    DiagCode::InternalError,
                    Some(stage.exprs[val].span),
                    "geometry fold: expected array type for storage bool conversion",
                );
                return HirBuilder::new(stage).zero_value(target_ty, s);
            };
            let mut comps = Vec::with_capacity(n as usize);
            for i in 0..n {
                let base = if i == 0 {
                    val
                } else {
                    clone_expr_or_zero(stage, val, diags)
                };
                let elem_val = {
                    let mut b = HirBuilder::new(stage);
                    let idx = b.const_u32(i, s);
                    b.index(base, idx, stored_elem, s)
                };
                comps.push(convert_storage_u32_to_bool(stage, elem_val, elem, diags));
            }
            HirBuilder::new(stage).compose(target_ty, comps, s)
        }
        _ => val,
    }
}

#[allow(clippy::too_many_arguments)]
fn synthesize_merged_main(
    vert: &mut TypedStage,
    ct: CommonTypes,
    cfg: &GeometryFoldConfig,
    input_prim: GeomInputPrim,
    tris_per_inv: u32,
    invocations: u32,
    vs_stage_fn: HirFuncId,
    vs_out_ty: TypeId,
    gs_main_fn: HirFuncId,
    strip: &StripGlobals,
    vertex_index_sym: SymbolId,
    instance_index_sym: SymbolId,
    final_pos_sym: SymbolId,
    gs_pos_sym: SymbolId,
    gs_prim_id_in_sym: Option<SymbolId>,
    gs_invocation_id_sym: Option<SymbolId>,
    gl_in: Option<&GlInBinding>,
    gs_inputs: &[GsInputBinding],
    gs_outputs: &[GsOutputBinding],
    gs_global_inits: &[(SymbolId, HirExprId)],
    writes_storage: bool,
    diags: &mut DiagnosticBag,
) -> HirFuncId {
    let s = Span::SYNTHETIC;
    let mut body: Vec<HirStmtId> = Vec::new();
    let v_out = cfg.vertices_per_emitted_primitive;
    let prim_verts = input_prim.vertex_count();

    // WARN(spec-reading): primitive id is gl_VertexIndex / v_out, corner is gl_VertexIndex % v_out, and gl_InstanceIndex splits into gl_InvocationID = idx / tris_per_inv and want_tri = idx % tris_per_inv, GLSL 4.60 §7.1
    let prim_id_sym = {
        let mut b = HirBuilder::new(vert);
        let vi = b.sym(vertex_index_sym, s);
        let vo = b.const_u32(v_out, s);
        let prim_id_init = b.bin(BinaryOp::Div, vi, vo, ct.u32_ty, s);
        let prim_id_sym = b.decl_local(&mut body, "_gf_prim_id", ct.u32_ty, prim_id_init, s);

        let vi = b.sym(vertex_index_sym, s);
        let vo = b.const_u32(v_out, s);
        let want_corner_val = b.bin(BinaryOp::Mod, vi, vo, ct.u32_ty, s);
        let lhs_wc = b.sym(strip.want_corner, s);
        body.push(b.assign_stmt(lhs_wc, want_corner_val, s));

        if invocations <= 1 {
            let lhs_wt = b.sym(strip.want_tri, s);
            let rhs_wt = b.sym(instance_index_sym, s);
            body.push(b.assign_stmt(lhs_wt, rhs_wt, s));

            if let Some(inv_sym) = gs_invocation_id_sym {
                let lhs = b.sym(inv_sym, s);
                let zero = b.const_i32(0, s);
                body.push(b.assign_stmt(lhs, zero, s));
            }
        } else {
            let lhs_wt = b.sym(strip.want_tri, s);
            let ii = b.sym(instance_index_sym, s);
            let tpi = b.const_u32(tris_per_inv, s);
            let inst_mod = b.bin(BinaryOp::Mod, ii, tpi, ct.u32_ty, s);
            body.push(b.assign_stmt(lhs_wt, inst_mod, s));

            if let Some(inv_sym) = gs_invocation_id_sym {
                let ii = b.sym(instance_index_sym, s);
                let tpi = b.const_u32(tris_per_inv, s);
                let inst_div = b.bin(BinaryOp::Div, ii, tpi, ct.u32_ty, s);
                let cast = b.coerce(inst_div, Coercion::UintToInt, ct.i32_ty, s);
                let lhs = b.sym(inv_sym, s);
                body.push(b.assign_stmt(lhs, cast, s));
            }
        }

        // WARN(spec-reading): side-effect guarding elects only (_gf_want_tri == 0 && _gf_want_corner == 0) per primitive invocation as primary so storage writes and atomics execute once, no rule found
        {
            let wt = b.sym(strip.want_tri, s);
            let z0 = b.const_u32(0, s);
            let tri0 = b.bin(BinaryOp::Eq, wt, z0, ct.bool_ty, s);
            let wc = b.sym(strip.want_corner, s);
            let z1 = b.const_u32(0, s);
            let corner0 = b.bin(BinaryOp::Eq, wc, z1, ct.bool_ty, s);
            let is_prim = b.bin(BinaryOp::LogAnd, tri0, corner0, ct.bool_ty, s);
            let lhs = b.sym(strip.primary, s);
            body.push(b.assign_stmt(lhs, is_prim, s));
        }

        if let Some(pid_sym) = gs_prim_id_in_sym {
            let pid_u = b.sym(prim_id_sym, s);
            let cast = b.coerce(pid_u, Coercion::UintToInt, ct.i32_ty, s);
            let lhs = b.sym(pid_sym, s);
            body.push(b.assign_stmt(lhs, cast, s));
        }

        // Reset strip assembly state.
        let lhs = b.sym(strip.strip_count, s);
        let rhs = b.const_u32(0, s);
        body.push(b.assign_stmt(lhs, rhs, s));
        let lhs = b.sym(strip.emitted_tris, s);
        let rhs = b.const_u32(0, s);
        body.push(b.assign_stmt(lhs, rhs, s));
        let lhs = b.sym(strip.found, s);
        let rhs = b.const_bool(false, s);
        body.push(b.assign_stmt(lhs, rhs, s));
        let lhs = b.sym(strip.chosen, s);
        let rhs = b.zero_value(strip.geom_out_ty, s);
        body.push(b.assign_stmt(lhs, rhs, s));

        prim_id_sym
    };

    // Pull and execute `_gf_vs_stage` for each vertex `0..prim_verts` of the input primitive.
    let pull_loop = HirBuilder::new(vert).for_u32_range("_gf_i", prim_verts, s, |b, loop_i| {
        let mut loop_body: Vec<HirStmtId> = Vec::new();
        let pid = b.sym(prim_id_sym, s);
        let p_const = b.const_u32(prim_verts, s);
        let base_v = b.bin(BinaryOp::Mul, pid, p_const, ct.u32_ty, s);
        let iv = b.sym(loop_i, s);
        let v_idx_expr = b.bin(BinaryOp::Add, base_v, iv, ct.u32_ty, s);
        let vs_call = b.call(
            CallTarget::User(vs_stage_fn),
            vec![v_idx_expr],
            vs_out_ty,
            s,
        );
        let vs_local = b.decl_local(&mut loop_body, "_gf_v", vs_out_ty, vs_call, s);

        if let Some(binding) = gl_in {
            for field in &binding.field_copies {
                let base = b.sym(binding.sym, s);
                let idx = b.sym(loop_i, s);
                let elem = b.index(base, idx, binding.elem_ty, s);
                let lhs = b.field(elem, field.input_index, field.input_ty, s);
                let v_ref = b.sym(vs_local, s);
                let rhs = b.field(v_ref, field.output_index, field.output_ty, s);
                let stmt = if let Some((len, elem_ty)) = field.array_prefix {
                    b.for_u32_range("_gf_distance_i", len, s, |b, i| {
                        let idx = b.sym(i, s);
                        let lhs = b.index(lhs, idx, elem_ty, s);
                        let rhs = b.index(rhs, idx, elem_ty, s);
                        vec![b.assign_stmt(lhs, rhs, s)]
                    })
                } else {
                    b.assign_stmt(lhs, rhs, s)
                };
                loop_body.push(stmt);
            }
        }

        for g_in in gs_inputs {
            let base = b.sym(g_in.gs_array_sym, s);
            let lhs = if matches!(
                b.stage
                    .types
                    .get(b.stage.symbols.symbols[g_in.gs_array_sym].ty),
                Type::Array { .. }
            ) {
                let idx = b.sym(loop_i, s);
                b.index(base, idx, g_in.gs_elem_ty, s)
            } else {
                base
            };
            match (g_in.vs_out_field, g_in.vs_out_ty) {
                (Some(fi), Some(vs_ty)) if vs_ty == g_in.gs_elem_ty => {
                    let v_ref = b.sym(vs_local, s);
                    let rhs = b.field(v_ref, fi, vs_ty, s);
                    loop_body.push(b.assign_stmt(lhs, rhs, s));
                }
                (Some(fi), Some(vs_ty)) => {
                    // Interface block structs with different internal names copy field-by-field.
                    let rhs = copy_struct_by_fields(
                        b.stage,
                        vs_local,
                        fi,
                        vs_ty,
                        g_in.gs_elem_ty,
                        &g_in.name,
                        g_in.span,
                        diags,
                    );
                    loop_body.push(b.assign_stmt(lhs, rhs, s));
                }
                _ => {
                    // Unmatched geometry input was already diagnosed in `fold_stages`.
                    let zero = b.zero_value(g_in.gs_elem_ty, s);
                    loop_body.push(b.assign_stmt(lhs, zero, s));
                }
            }
        }

        loop_body
    });
    body.push(pull_loop);

    // Zero-init working GS outputs and run GS global initializers before calling `_gf_gs_main`.
    let mut b = HirBuilder::new(vert);
    {
        let lhs = b.sym(gs_pos_sym, s);
        let zero = b.zero_value(ct.vec4_ty, s);
        body.push(b.assign_stmt(lhs, zero, s));
    }
    for out in gs_outputs {
        let lhs = b.sym(out.work_sym, s);
        let zero = b.zero_value(out.ty, s);
        body.push(b.assign_stmt(lhs, zero, s));
    }
    for &(sym, init_expr) in gs_global_inits {
        let lhs = b.sym(sym, s);
        body.push(b.assign_stmt(lhs, init_expr, s));
    }

    let call_gs = b.call(CallTarget::User(gs_main_fn), Vec::new(), ct.void, s);
    body.push(b.stmt(HirStmtKind::Expr(call_gs), s));

    // WARN(spec-reading): unemitted folded triangle slots write clip-space (0, 0, 2, 1) so both [0, 1] and [-1, 1] depth clip ranges cull them, no rule found
    {
        let found_e = b.sym(strip.found, s);
        let not_found = b.unary(UnaryOp::Not, found_e, ct.bool_ty, s);
        let c0 = b.const_f32(0.0, s);
        let c1 = b.const_f32(0.0, s);
        let c2 = b.const_f32(2.0, s);
        let c3 = b.const_f32(1.0, s);
        let clipped_pos = b.compose(ct.vec4_ty, vec![c0, c1, c2, c3], s);
        let chosen_ref = b.sym(strip.chosen, s);
        let chosen_pos = b.field(chosen_ref, 0, ct.vec4_ty, s);
        let set_clipped = b.assign_stmt(chosen_pos, clipped_pos, s);
        body.push(b.stmt(
            HirStmtKind::If {
                cond: not_found,
                then_body: vec![set_clipped],
                else_body: Vec::new(),
            },
            s,
        ));
    }

    // Write chosen geometry outputs to the vertex stage's final outputs (clip Z/Y runs in stage_wrapper).
    {
        let lhs = b.sym(final_pos_sym, s);
        let chosen_ref = b.sym(strip.chosen, s);
        let rhs = b.field(chosen_ref, 0, ct.vec4_ty, s);
        body.push(b.assign_stmt(lhs, rhs, s));
    }
    for out in gs_outputs {
        let symbol = &b.stage.symbols.symbols[out.final_sym];
        // The wrapper locates target errors through the generated reference to the output.
        let output_span = if matches!(symbol.kind, SymbolKind::Builtin(_)) {
            symbol.span
        } else {
            s
        };
        let lhs = b.sym(out.final_sym, output_span);
        let chosen_ref = b.sym(strip.chosen, s);
        let rhs = b.field(chosen_ref, out.field_index, out.ty, s);
        body.push(b.assign_stmt(lhs, rhs, s));
    }

    match b.register_fn("main", Vec::new(), ct.void, body, writes_storage, s) {
        Ok(fid) => fid,
        Err(diag) => {
            diags.push(diag);
            vs_stage_fn
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn copy_struct_by_fields(
    stage: &mut TypedStage,
    vs_local: SymbolId,
    vs_out_field: u32,
    vs_ty: TypeId,
    gs_ty: TypeId,
    gs_input_name: &str,
    gs_input_span: Span,
    diags: &mut DiagnosticBag,
) -> HirExprId {
    let s = Span::SYNTHETIC;
    let (vs_def, gs_def) = match (
        stage.types.get(vs_ty).clone(),
        stage.types.get(gs_ty).clone(),
    ) {
        (Type::Struct(vd), Type::Struct(gd)) => (vd, gd),
        _ => {
            diags.error(
                DiagCode::VaryingTypeMismatch,
                Some(StageKind::Geometry),
                Some(&stage.source_map),
                Some(gs_input_span),
                format!("geometry input `{gs_input_name}` type does not match vertex output"),
            );
            return HirBuilder::new(stage).zero_value(gs_ty, s);
        }
    };

    let mut comps = Vec::with_capacity(gs_def.fields.len());
    for (g_idx, gf) in gs_def.fields.iter().enumerate() {
        let matched = vs_def
            .fields
            .iter()
            .enumerate()
            .find(|(_, vf)| vf.name == gf.name && vf.ty == gf.ty)
            .or_else(|| {
                vs_def
                    .fields
                    .get(g_idx)
                    .filter(|vf| vf.ty == gf.ty)
                    .map(|vf| (g_idx, vf))
            });
        if let Some((v_idx, vf)) = matched {
            let mut b = HirBuilder::new(stage);
            let v_ref = b.sym(vs_local, s);
            let blk = b.field(v_ref, vs_out_field, vs_ty, s);
            comps.push(b.field(blk, v_idx as u32, vf.ty, s));
        } else {
            diags.error(
                DiagCode::VaryingTypeMismatch,
                Some(StageKind::Geometry),
                Some(&stage.source_map),
                Some(gs_input_span),
                format!(
                    "geometry input `{gs_input_name}` field `{}` does not match vertex output block",
                    gf.name
                ),
            );
            comps.push(HirBuilder::new(stage).zero_value(gf.ty, s));
        }
    }
    HirBuilder::new(stage).compose(gs_ty, comps, s)
}

fn fold_stage_mask(mask: &mut StageMask) {
    if mask.contains(StageKind::Geometry) {
        mask.0 = (mask.0 & !StageKind::Geometry.bit()) | StageKind::Vertex.bit();
    }
}

fn update_reflection_and_used(
    reflection: &mut ProgramReflection,
    used: &mut UsedResources,
    layout: GeometryLayout,
    cfg: &GeometryFoldConfig,
    max_triangles: u32,
    synthesized_pull_buffer: bool,
    geom_writes_storage: bool,
) {
    for ub in &mut reflection.uniform_blocks {
        fold_stage_mask(&mut ub.stages);
    }
    for s in &mut reflection.samplers {
        fold_stage_mask(&mut s.stages);
    }
    for tb in &mut reflection.texel_buffers {
        fold_stage_mask(&mut tb.stages);
    }
    for img in &mut reflection.images {
        fold_stage_mask(&mut img.stages);
    }
    for sb in &mut reflection.storage_buffers {
        fold_stage_mask(&mut sb.stages);
    }
    for mask in used.bindings.values_mut() {
        fold_stage_mask(mask);
    }

    if synthesized_pull_buffer {
        let already_recorded = reflection
            .storage_buffers
            .iter()
            .any(|sb| sb.set == cfg.vertex_pull_set && sb.binding == cfg.vertex_pull_binding);
        if !already_recorded {
            reflection.storage_buffers.push(StorageBufferReflection {
                name: PULL_BLOCK_NAME.to_owned(),
                set: cfg.vertex_pull_set,
                binding: cfg.vertex_pull_binding,
                readonly: true,
                stages: StageMask::from_stage(StageKind::Vertex),
            });
        }
        used.sets.insert(cfg.vertex_pull_set);
        used.bindings
            .entry((cfg.vertex_pull_set, cfg.vertex_pull_binding))
            .or_default()
            .insert(StageKind::Vertex);
        used.storage_buffers.insert(PULL_BLOCK_NAME.to_owned());
    }

    used.vertex_writes_storage |= geom_writes_storage;

    reflection.geometry_fold = Some(GeometryFoldReflection {
        input_prim: layout.input_prim,
        output_prim: layout.output_prim,
        max_vertices: layout.max_vertices,
        max_triangles,
        vertex_pull_set: cfg.vertex_pull_set,
        vertex_pull_binding: cfg.vertex_pull_binding,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::Diagnostic;
    use crate::env::StageSource;
    use crate::hir::ImageAtomicOp;
    use crate::lower::hir_build::prepare_image_atomic;
    use crate::result::{CompiledProgram, UniformBlockReflection};
    use crate::span::SourceMap;
    use crate::test_util::{
        self, BackendCheckOpts, compile_and_validate_stages, stage_src, try_compile_stages,
    };
    use crate::types::{ImageDim, SampledKind, StorageAccess};

    fn make_gl_in_type(types: &mut TypeArena, size: ArraySize) -> TypeId {
        let vec4 = types.vec(ScalarTy::F32, VecSize::Four);
        let per_vert = types.intern(Type::Struct(StructDef {
            name: Some("gl_PerVertex".to_owned()),
            fields: vec![test_util::make_field("gl_Position", vec4, Some(0))],
            layout: None,
            size: 16,
            align: 16,
            is_interface_block: true,
        }));
        types.intern(Type::Array {
            elem: per_vert,
            size,
            stride: None,
        })
    }

    fn make_basic_vs_gs(
        output_prim: GeomOutputPrim,
        max_vertices: u32,
        invocations: u32,
    ) -> TypedProgram {
        let mut vert = test_util::empty_stage_with_version(StageKind::Vertex, 430, Profile::Core);
        let vec3 = vert.types.vec(ScalarTy::F32, VecSize::Three);
        let vec4 = vert.types.vec(ScalarTy::F32, VecSize::Four);
        let f32_ty = vert.types.scalar(ScalarTy::F32);
        let i32_ty = vert.types.scalar(ScalarTy::I32);

        let a_pos = test_util::add_global(&mut vert, "aPos", vec3, SymbolKind::StageInput);
        vert.symbols.symbols[a_pos].binding.location = Some(0);
        let v_color = test_util::add_global(&mut vert, "vColor", vec4, SymbolKind::StageOutput);
        let vs_pos = test_util::add_global(
            &mut vert,
            "gl_Position",
            vec4,
            SymbolKind::Builtin(BuiltinVar::Position),
        );
        let vs_vid = test_util::add_global(
            &mut vert,
            "gl_VertexID",
            i32_ty,
            SymbolKind::Builtin(BuiltinVar::VertexId),
        );
        let init_global =
            test_util::add_global(&mut vert, "vScale", f32_ty, SymbolKind::GlobalPrivate);
        let init_val = HirBuilder::new(&mut vert).const_f32(1.0, Span::SYNTHETIC);
        vert.global_inits.push((init_global, init_val));

        let (st_pos, st_col) = {
            let s = Span::SYNTHETIC;
            let mut b = HirBuilder::new(&mut vert);
            let pos_e = b.sym(a_pos, s);
            let px = b.swizzle_scalar(pos_e, 0, f32_ty, s);
            let one = b.const_f32(1.0, s);
            let one2 = b.const_f32(1.0, s);
            let one3 = b.const_f32(1.0, s);
            let vec4_pos = b.compose(vec4, vec![px, one, one2, one3], s);
            let lhs_pos = b.sym(vs_pos, s);
            let st_pos = b.assign_stmt(lhs_pos, vec4_pos, s);

            let vid_e = b.sym(vs_vid, s);
            let sum_f = b.coerce(vid_e, Coercion::IntToFloat, f32_ty, s);
            let scale_e = b.sym(init_global, s);
            let scaled = b.bin(BinaryOp::Mul, sum_f, scale_e, f32_ty, s);
            let col_vec = b.coerce(scaled, Coercion::ScalarSplat(VecSize::Four), vec4, s);
            let lhs_col = b.sym(v_color, s);
            let st_col = b.assign_stmt(lhs_col, col_vec, s);
            (st_pos, st_col)
        };
        test_util::add_main(&mut vert, vec![st_pos, st_col], true);

        let mut geom = test_util::empty_stage_with_version(StageKind::Geometry, 430, Profile::Core);
        geom.geometry_layout = Some(GeometryLayout {
            input_prim: GeomInputPrim::Triangles,
            output_prim,
            max_vertices,
            invocations,
        });
        let g_vec4 = geom.types.vec(ScalarTy::F32, VecSize::Four);
        let g_i32 = geom.types.scalar(ScalarTy::I32);
        let gl_in_ty = make_gl_in_type(&mut geom.types, ArraySize::Constant(3));
        let v_col_in_ty = geom.types.intern(Type::Array {
            elem: g_vec4,
            size: ArraySize::Runtime,
            stride: None,
        });

        let gl_in = test_util::add_global(
            &mut geom,
            "gl_in",
            gl_in_ty,
            SymbolKind::Builtin(BuiltinVar::GlIn),
        );
        let v_col_in =
            test_util::add_global(&mut geom, "vColor", v_col_in_ty, SymbolKind::StageInput);
        let g_col_out = test_util::add_global(&mut geom, "gColor", g_vec4, SymbolKind::StageOutput);
        let gs_pos = test_util::add_global(
            &mut geom,
            "gl_Position",
            g_vec4,
            SymbolKind::Builtin(BuiltinVar::Position),
        );

        let per_v_ty = geom.types.get(gl_in_ty).elem_ty().unwrap();
        let mut gs_body = Vec::new();
        {
            let s = Span::SYNTHETIC;
            let mut b = HirBuilder::new(&mut geom);
            let gl_in_e = b.sym(gl_in, s);
            let len_expr = b.expr(HirExprKind::RuntimeArrayLength { array: gl_in_e }, g_i32, s);
            let _ = b.decl_local(&mut gs_body, "n", g_i32, len_expr, s);

            for i in 0..max_vertices.min(4) {
                let idx_val = (i % 3) as i32;
                let gl_in_base = b.sym(gl_in, s);
                let idx_e = b.const_i32(idx_val, s);
                let elem = b.index(gl_in_base, idx_e, per_v_ty, s);
                let in_p = b.field(elem, 0, g_vec4, s);
                let lhs_p = b.sym(gs_pos, s);
                gs_body.push(b.assign_stmt(lhs_p, in_p, s));

                let vc_base = b.sym(v_col_in, s);
                let idx_e2 = b.const_i32(idx_val, s);
                let in_c = b.index(vc_base, idx_e2, g_vec4, s);
                let lhs_c = b.sym(g_col_out, s);
                gs_body.push(b.assign_stmt(lhs_c, in_c, s));

                gs_body.push(b.stmt(HirStmtKind::EmitVertex { stream: 0 }, s));
            }
            gs_body.push(b.stmt(HirStmtKind::EndPrimitive { stream: 0 }, s));
        }

        test_util::add_main(&mut geom, gs_body, true);

        let mut stages = BTreeMap::new();
        stages.insert(StageKind::Vertex, vert);
        stages.insert(StageKind::Geometry, geom);
        TypedProgram {
            stages,
            diagnostics: Vec::new(),
        }
    }

    #[test]
    fn no_geometry_stage_is_noop() {
        let mut stages = BTreeMap::new();
        stages.insert(
            StageKind::Vertex,
            test_util::empty_stage_with_version(StageKind::Vertex, 430, Profile::Core),
        );
        let mut program = TypedProgram {
            stages,
            diagnostics: Vec::new(),
        };
        let mut refl = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = Environment::default();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_geometry_fold(
            &mut program,
            &mut refl,
            &mut used,
            &env,
            &limits,
            &mut diags,
        );

        assert!(!diags.has_errors());
        assert!(refl.geometry_fold.is_none());
        assert!(program.stages.contains_key(&StageKind::Vertex));
    }

    #[test]
    fn geometry_without_config_reports_unsupported_stage() {
        let mut program = make_basic_vs_gs(GeomOutputPrim::TriangleStrip, 3, 1);
        let mut refl = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = Environment::default();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_geometry_fold(
            &mut program,
            &mut refl,
            &mut used,
            &env,
            &limits,
            &mut diags,
        );

        assert!(diags.has_errors());
        assert_eq!(diags.as_slice()[0].code, DiagCode::UnsupportedStage);
        assert!(!program.stages.contains_key(&StageKind::Geometry));
    }

    #[test]
    fn geometry_limit_validation_rejects_invalid_configs() {
        let cases = [
            (GeomOutputPrim::TriangleStrip, 0, 1, 3),
            (GeomOutputPrim::TriangleStrip, 2, 1, 3),
            (GeomOutputPrim::TriangleStrip, 300, 1, 3),
            (GeomOutputPrim::LineStrip, 1, 1, 3),
            (GeomOutputPrim::TriangleStrip, 3, 1, 0),
        ];
        for (prim, max_v, inv, v_out) in cases {
            let mut program = make_basic_vs_gs(prim, max_v, inv);
            let mut refl = ProgramReflection::default();
            let mut used = UsedResources::default();
            let env = Environment {
                geometry: Some(GeometryFoldConfig {
                    vertices_per_emitted_primitive: v_out,
                    ..GeometryFoldConfig::default()
                }),
                ..Environment::default()
            };
            let limits = Limits::default();
            let mut diags = DiagnosticBag::new(64);

            lower_geometry_fold(
                &mut program,
                &mut refl,
                &mut used,
                &env,
                &limits,
                &mut diags,
            );

            assert!(
                diags.has_errors(),
                "expected error for {prim:?} max_v={max_v}"
            );
            assert_eq!(diags.as_slice()[0].code, DiagCode::GeometryLimitExceeded);
            assert!(refl.geometry_fold.is_none());
        }
    }

    #[test]
    fn fold_triangle_strip_shadow_program() {
        let mut program = make_basic_vs_gs(GeomOutputPrim::TriangleStrip, 4, 1);
        let mut refl = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = Environment {
            geometry: Some(GeometryFoldConfig::default()),
            ..Environment::default()
        };
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_geometry_fold(
            &mut program,
            &mut refl,
            &mut used,
            &env,
            &limits,
            &mut diags,
        );

        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert!(!program.stages.contains_key(&StageKind::Geometry));
        let vert = program.stages.get(&StageKind::Vertex).unwrap();
        let gl_in = find_vert_global(vert, |sym| sym.name == "_gf_gl_in").unwrap();
        assert!(matches!(
            vert.types.get(vert.symbols.symbols[gl_in].ty),
            Type::Array {
                size: ArraySize::Constant(3),
                ..
            }
        ));
        assert_eq!(
            refl.geometry_fold,
            Some(GeometryFoldReflection {
                input_prim: GeomInputPrim::Triangles,
                output_prim: GeomOutputPrim::TriangleStrip,
                max_vertices: 4,
                max_triangles: 2,
                vertex_pull_set: 1,
                vertex_pull_binding: 0,
            })
        );

        assert!(refl.storage_buffers.iter().any(|sb| {
            sb.name == PULL_BLOCK_NAME && sb.set == 1 && sb.binding == 0 && sb.readonly
        }));
        assert!(used.bindings.contains_key(&(1, 0)));

        // No StageInput remains on the folded vertex stage; only gColor remains StageOutput.
        assert!(
            !vert
                .globals
                .iter()
                .any(|&g| matches!(vert.symbols.symbols[g].kind, SymbolKind::StageInput))
        );
        let stage_outs: Vec<&str> = vert
            .globals
            .iter()
            .filter(|&&g| matches!(vert.symbols.symbols[g].kind, SymbolKind::StageOutput))
            .map(|&g| vert.symbols.symbols[g].name.as_str())
            .collect();
        assert_eq!(stage_outs, vec!["gColor"]);

        // Zero EmitVertex / EndPrimitive / RuntimeArrayLength remain.
        for (_, stmt) in vert.stmts.iter() {
            assert!(!matches!(
                stmt.kind,
                HirStmtKind::EmitVertex { .. } | HirStmtKind::EndPrimitive { .. }
            ));
        }
        for (_, expr) in vert.exprs.iter() {
            assert!(!matches!(expr.kind, HirExprKind::RuntimeArrayLength { .. }));
        }

        // Verify key synthesized functions exist and entry is `main`.
        let fn_names: BTreeSet<&str> = vert
            .functions
            .iter()
            .map(|(_, f)| f.name.as_str())
            .collect();
        assert!(fn_names.contains("_gf_vs_main"));
        assert!(fn_names.contains("_gf_vs_stage"));
        assert!(fn_names.contains("_gf_gs_main"));
        assert!(fn_names.contains("_gf_emit_vertex"));
        assert!(fn_names.contains("_gf_end_primitive"));
        assert!(fn_names.contains("main"));
        let entry = vert.entry.unwrap();
        assert_eq!(vert.functions[entry].name, "main");
        assert!(vert.global_inits.is_empty());
    }

    #[test]
    fn fold_rejects_unresolved_or_mismatched_gl_in_extent() {
        let env = geometry_test_env();
        let limits = Limits::default();
        for (size, message) in [
            (ArraySize::Runtime, "resolved fixed array type"),
            (ArraySize::Constant(1), "input primitive"),
        ] {
            let mut program = make_basic_vs_gs(GeomOutputPrim::TriangleStrip, 3, 1);
            let geom = program.stages.get_mut(&StageKind::Geometry).unwrap();
            let gl_in = find_vert_global(geom, |sym| sym.name == "gl_in").unwrap();
            let ty = make_gl_in_type(&mut geom.types, size);
            geom.symbols.symbols.get_mut(gl_in).ty = ty;
            let mut diags = DiagnosticBag::new(64);
            lower_geometry_fold(
                &mut program,
                &mut ProgramReflection::default(),
                &mut UsedResources::default(),
                &env,
                &limits,
                &mut diags,
            );
            assert!(diags.as_slice().iter().any(|d| {
                d.stage == Some(StageKind::Geometry)
                    && d.code == DiagCode::InternalError
                    && d.message.contains(message)
            }));
        }
    }

    #[test]
    fn fold_gbuffers_and_composite_with_custom_pull_binding() {
        for (set, binding) in [(3u32, 1u32), (2u32, 4u32)] {
            let mut program = make_basic_vs_gs(GeomOutputPrim::TriangleStrip, 3, 1);
            let mut refl = ProgramReflection::default();
            let mut used = UsedResources::default();
            let env = Environment {
                geometry: Some(GeometryFoldConfig {
                    vertex_pull_set: set,
                    vertex_pull_binding: binding,
                    guard_side_effects_once: true,
                    vertices_per_emitted_primitive: 3,
                    ..GeometryFoldConfig::default()
                }),
                ..Environment::default()
            };
            let limits = Limits::default();
            let mut diags = DiagnosticBag::new(64);

            lower_geometry_fold(
                &mut program,
                &mut refl,
                &mut used,
                &env,
                &limits,
                &mut diags,
            );

            assert!(!diags.has_errors());
            let gf = refl.geometry_fold.unwrap();
            assert_eq!(gf.vertex_pull_set, set);
            assert_eq!(gf.vertex_pull_binding, binding);
            assert_eq!(gf.max_triangles, 1);
            assert!(used.bindings.contains_key(&(set, binding)));
        }
    }

    #[test]
    fn matching_in_out_interface_blocks_and_array_outputs() {
        let mut vert = test_util::empty_stage_with_version(StageKind::Vertex, 430, Profile::Core);
        let vec4 = vert.types.vec(ScalarTy::F32, VecSize::Four);
        let f32_ty = vert.types.scalar(ScalarTy::F32);
        let mut id_field = test_util::make_field("id", f32_ty, Some(16));
        id_field.interp = Some(crate::types::Interpolation::Flat);
        let vs_block_ty = vert.types.intern(Type::Struct(StructDef {
            name: Some("VertexData".to_owned()),
            fields: vec![test_util::make_field("color", vec4, Some(0)), id_field],
            layout: None,
            size: 32,
            align: 16,
            is_interface_block: true,
        }));
        let v_out = test_util::add_global(&mut vert, "vOut", vs_block_ty, SymbolKind::StageOutput);
        let vs_pos = test_util::add_global(
            &mut vert,
            "gl_Position",
            vec4,
            SymbolKind::Builtin(BuiltinVar::Position),
        );
        let (st1, st2) = {
            let s = Span::SYNTHETIC;
            let mut b = HirBuilder::new(&mut vert);
            let z_blk = b.zero_value(vs_block_ty, s);
            let lhs_vo = b.sym(v_out, s);
            let st1 = b.assign_stmt(lhs_vo, z_blk, s);
            let z_pos = b.zero_value(vec4, s);
            let lhs_p = b.sym(vs_pos, s);
            let st2 = b.assign_stmt(lhs_p, z_pos, s);
            (st1, st2)
        };
        test_util::add_main(&mut vert, vec![st1, st2], true);

        let mut geom = test_util::empty_stage_with_version(StageKind::Geometry, 430, Profile::Core);
        geom.geometry_layout = Some(GeometryLayout {
            input_prim: GeomInputPrim::Triangles,
            output_prim: GeomOutputPrim::TriangleStrip,
            max_vertices: 3,
            invocations: 1,
        });
        let g_vec4 = geom.types.vec(ScalarTy::F32, VecSize::Four);
        let g_f32 = geom.types.scalar(ScalarTy::F32);
        let mut g_id_field = test_util::make_field("id", g_f32, Some(16));
        g_id_field.interp = Some(crate::types::Interpolation::Flat);
        let g_block_ty = geom.types.intern(Type::Struct(StructDef {
            name: Some("VertexData".to_owned()),
            fields: vec![test_util::make_field("color", g_vec4, Some(0)), g_id_field],
            layout: None,
            size: 32,
            align: 16,
            is_interface_block: true,
        }));
        let g_in_arr_ty = geom.types.intern(Type::Array {
            elem: g_block_ty,
            size: ArraySize::Runtime,
            stride: None,
        });
        let g_weights_ty = geom.types.intern(Type::Array {
            elem: g_f32,
            size: ArraySize::Constant(3),
            stride: None,
        });

        let v_in = test_util::add_global(&mut geom, "vIn", g_in_arr_ty, SymbolKind::StageInput);
        let g_out = test_util::add_global(&mut geom, "gOut", g_block_ty, SymbolKind::StageOutput);
        let g_weights =
            test_util::add_global(&mut geom, "weights", g_weights_ty, SymbolKind::StageOutput);
        let gs_pos = test_util::add_global(
            &mut geom,
            "gl_Position",
            g_vec4,
            SymbolKind::Builtin(BuiltinVar::Position),
        );

        let mut gs_body = Vec::new();
        {
            let s = Span::SYNTHETIC;
            let mut b = HirBuilder::new(&mut geom);
            for i in 0..3 {
                let base = b.sym(v_in, s);
                let idx = b.const_i32(i, s);
                let rhs = b.index(base, idx, g_block_ty, s);
                let lhs = b.sym(g_out, s);
                gs_body.push(b.assign_stmt(lhs, rhs, s));

                let z_w = b.zero_value(g_weights_ty, s);
                let lhs_w = b.sym(g_weights, s);
                gs_body.push(b.assign_stmt(lhs_w, z_w, s));

                let z_p = b.zero_value(g_vec4, s);
                let lhs_p = b.sym(gs_pos, s);
                gs_body.push(b.assign_stmt(lhs_p, z_p, s));

                gs_body.push(b.stmt(HirStmtKind::EmitVertex { stream: 0 }, s));
            }
            gs_body.push(b.stmt(HirStmtKind::EndPrimitive { stream: 0 }, s));
        }
        test_util::add_main(&mut geom, gs_body, true);

        let mut stages = BTreeMap::new();
        stages.insert(StageKind::Vertex, vert);
        stages.insert(StageKind::Geometry, geom);
        let mut program = TypedProgram {
            stages,
            diagnostics: Vec::new(),
        };
        let mut refl = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = Environment {
            geometry: Some(GeometryFoldConfig::default()),
            ..Environment::default()
        };
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_geometry_fold(
            &mut program,
            &mut refl,
            &mut used,
            &env,
            &limits,
            &mut diags,
        );

        assert!(!diags.has_errors());
        let vert = program.stages.get(&StageKind::Vertex).unwrap();
        let outs: BTreeMap<&str, TypeId> = vert
            .globals
            .iter()
            .filter(|&&g| matches!(vert.symbols.symbols[g].kind, SymbolKind::StageOutput))
            .map(|&g| {
                (
                    vert.symbols.symbols[g].name.as_str(),
                    vert.symbols.symbols[g].ty,
                )
            })
            .collect();
        assert_eq!(outs.len(), 2);
        assert!(matches!(
            vert.types.get(outs["gOut"]),
            Type::Struct(def) if def.name.as_deref() == Some("VertexData") && def.is_interface_block
        ));
        assert!(matches!(
            vert.types.get(outs["weights"]),
            Type::Array {
                size: ArraySize::Constant(3),
                ..
            }
        ));
    }

    #[test]
    fn side_effect_guarding_preserves_if_else_and_atomics() {
        let mut program = make_basic_vs_gs(GeomOutputPrim::TriangleStrip, 3, 1);
        let geom = program.stages.get_mut(&StageKind::Geometry).unwrap();
        let u32_ty = geom.types.scalar(ScalarTy::U32);
        let ivec2_ty = geom.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });
        let ivec3_ty = geom.types.vec(ScalarTy::I32, VecSize::Three);
        let uvec4_ty = geom.types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Four,
        });
        let img_ty = geom.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Uint,
            format: ImageFormat::R32ui,
            access: StorageAccess::ATOMIC,
        });
        let array_img_ty = geom.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: true,
            multisampled: false,
            kind: SampledKind::Uint,
            format: ImageFormat::R32ui,
            access: StorageAccess::ATOMIC,
        });
        let mut ctr_field_ty = test_util::make_field("counter", u32_ty, Some(0));
        ctr_field_ty.is_atomic = true;
        let ssbo_ty = geom.types.intern(Type::Struct(StructDef {
            name: Some("Counters".to_owned()),
            fields: vec![ctr_field_ty, test_util::make_field("val", u32_ty, Some(4))],
            layout: Some(LayoutRule::Std430),
            size: 8,
            align: 4,
            is_interface_block: true,
        }));

        let img_a = test_util::add_global(geom, "imgA", img_ty, SymbolKind::StorageImage);
        let img_b = test_util::add_global(geom, "imgB", img_ty, SymbolKind::StorageImage);
        let img_array =
            test_util::add_global(geom, "imgArray", array_img_ty, SymbolKind::StorageImage);
        let call_count =
            test_util::add_global(geom, "call_count", u32_ty, SymbolKind::GlobalPrivate);
        let ssbo = test_util::add_global(
            geom,
            "counters",
            ssbo_ty,
            SymbolKind::StorageBlock {
                block_name: "Counters".to_owned(),
            },
        );

        let s = Span::SYNTHETIC;
        let make_effectful_fn = |stage: &mut TypedStage, name: &str, ret_ty: TypeId| {
            let mut b = HirBuilder::new(stage);
            let counter = b.sym(call_count, s);
            let inc = b.unary(UnaryOp::PostInc, counter, u32_ty, s);
            let inc_stmt = b.stmt(HirStmtKind::Expr(inc), s);
            let result = b.zero_value(ret_ty, s);
            let ret_stmt = b.stmt(HirStmtKind::Return(Some(result)), s);
            test_util::add_fn(
                stage,
                name,
                Vec::new(),
                ret_ty,
                vec![inc_stmt, ret_stmt],
                true,
            )
        };
        let coord_fn = make_effectful_fn(geom, "atomic_coord", ivec3_ty);
        let data_fn = make_effectful_fn(geom, "atomic_data", u32_ty);
        let mk_store = |g: &mut TypedStage, img: SymbolId| -> HirStmtId {
            let mut b = HirBuilder::new(g);
            let im = b.sym(img, s);
            let p = b.zero_value(ivec2_ty, s);
            let v = b.zero_value(uvec4_ty, s);
            b.stmt(
                HirStmtKind::ImageStore {
                    image: im,
                    coord: p,
                    array_index: None,
                    value: v,
                },
                s,
            )
        };
        let store_a = mk_store(geom, img_a);
        let store_b = mk_store(geom, img_b);
        let (plain_args, array_args) = {
            let mut b = HirBuilder::new(geom);
            (
                [
                    b.sym(img_a, s),
                    b.zero_value(ivec2_ty, s),
                    b.const_u32(1, s),
                ],
                [
                    b.sym(img_array, s),
                    b.call(CallTarget::User(coord_fn), Vec::new(), ivec3_ty, s),
                    b.call(CallTarget::User(data_fn), Vec::new(), u32_ty, s),
                ],
            )
        };
        let plain_atomic =
            prepare_image_atomic(geom, BuiltinFn::ImageAtomicOr, &plain_args, s).unwrap();
        let array_atomic =
            prepare_image_atomic(geom, BuiltinFn::ImageAtomicAdd, &array_args, s).unwrap();
        let (if_else_stmt, decl_old, decl_prev, ssbo_write) = {
            let mut b = HirBuilder::new(geom);
            let cond_c = b.const_bool(true, s);
            let if_else_stmt = b.stmt(
                HirStmtKind::If {
                    cond: cond_c,
                    then_body: vec![store_a],
                    else_body: vec![store_b],
                },
                s,
            );

            let ssbo_e = b.sym(ssbo, s);
            let ctr_field = b.field(ssbo_e, 0, u32_ty, s);
            let one_u = b.const_u32(1, s);
            let atomic_call =
                b.builtin_call(BuiltinFn::AtomicAdd, vec![ctr_field, one_u], u32_ty, s);
            let old_sym = b.local("old", u32_ty, s);
            let decl_old = b.local_decl(old_sym, Some(atomic_call), s);

            let img_atomic = b.expr(plain_atomic.clone(), u32_ty, s);
            let prev_sym = b.local("prev", u32_ty, s);
            let decl_prev = b.local_decl(prev_sym, Some(img_atomic), s);

            let ssbo_e2 = b.sym(ssbo, s);
            let val_field = b.field(ssbo_e2, 1, u32_ty, s);
            let val_42 = b.const_u32(42, s);
            let ssbo_write = b.assign_stmt(val_field, val_42, s);
            (if_else_stmt, decl_old, decl_prev, ssbo_write)
        };
        let (decl_array_prev, discard_atomic) = {
            let mut b = HirBuilder::new(geom);
            let sym = b.local("array_prev", u32_ty, s);
            let array_value = b.expr(array_atomic, u32_ty, s);
            let decl = b.local_decl(sym, Some(array_value), s);
            let plain_discard = b.expr(plain_atomic, u32_ty, s);
            let discard = b.stmt(HirStmtKind::Expr(plain_discard), s);
            (decl, discard)
        };

        let gs_entry = geom.entry.unwrap();
        let mut prefix = vec![
            if_else_stmt,
            decl_old,
            decl_prev,
            ssbo_write,
            decl_array_prev,
            discard_atomic,
        ];
        prefix.extend(geom.functions[gs_entry].body.clone());
        geom.functions[gs_entry].body = prefix;

        let mut refl = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = Environment {
            geometry: Some(GeometryFoldConfig {
                guard_side_effects_once: true,
                ..GeometryFoldConfig::default()
            }),
            ..Environment::default()
        };
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_geometry_fold(
            &mut program,
            &mut refl,
            &mut used,
            &env,
            &limits,
            &mut diags,
        );

        assert!(!diags.has_errors());
        assert!(used.vertex_writes_storage);

        let vert = program.stages.get(&StageKind::Vertex).unwrap();
        let gs_main = vert
            .functions
            .iter()
            .find(|(_, f)| f.name == "_gf_gs_main")
            .unwrap()
            .1;
        // First stmt is outer `if (c)` whose then and else branches are each wrapped in `if (_gf_primary)`.
        let HirStmtKind::If {
            then_body,
            else_body,
            ..
        } = &vert.stmts[gs_main.body[0]].kind
        else {
            panic!("expected outer if/else preserved");
        };
        assert_eq!(then_body.len(), 1);
        assert_eq!(else_body.len(), 1);
        assert!(matches!(
            vert.stmts[then_body[0]].kind,
            HirStmtKind::If { .. }
        ));
        assert!(matches!(
            vert.stmts[else_body[0]].kind,
            HirStmtKind::If { .. }
        ));

        // Second stmt: `old = _gf_primary ? atomicAdd(...) : counters.counter`.
        let HirStmtKind::LocalDecl {
            init: Some(old_init),
            ..
        } = &vert.stmts[gs_main.body[1]].kind
        else {
            panic!("expected LocalDecl for old");
        };
        assert!(matches!(
            vert.exprs[*old_init].kind,
            HirExprKind::Ternary { .. }
        ));

        // Third stmt: `prev = _gf_primary ? imageAtomicOr(...) : imageLoad(...).x`.
        let HirStmtKind::LocalDecl {
            init: Some(prev_init),
            ..
        } = &vert.stmts[gs_main.body[2]].kind
        else {
            panic!("expected LocalDecl for prev");
        };
        let HirExprKind::Ternary { else_expr, .. } = &vert.exprs[*prev_init].kind else {
            panic!("expected Ternary for imageAtomicOr");
        };
        assert!(matches!(
            vert.exprs[*else_expr].kind,
            HirExprKind::Swizzle { len: 1, .. }
        ));

        // Fourth stmt: `if (_gf_primary) { counters.val = 42u; }`.
        assert!(matches!(
            vert.stmts[gs_main.body[3]].kind,
            HirStmtKind::If { .. }
        ));

        let HirStmtKind::LocalDecl {
            init: Some(init), ..
        } = vert.stmts[gs_main.body[4]].kind
        else {
            panic!("expected array atomic initializer");
        };
        let HirExprKind::Ternary {
            cond,
            then_expr,
            else_expr,
        } = vert.exprs[init].kind
        else {
            panic!("expected a primary guard for the array atomic");
        };
        let HirExprKind::Symbol(primary) = vert.exprs[cond].kind else {
            panic!("expected primary symbol");
        };
        assert_eq!(vert.symbols.symbols[primary].name, "_gf_primary");
        let HirExprKind::ImageAtomic {
            op: ImageAtomicOp::Add,
            operands,
            ..
        } = vert.exprs[then_expr].kind
        else {
            panic!("expected the array atomic on the primary branch");
        };
        let HirExprKind::Swizzle {
            base: load,
            len: 1,
            indices: [0, ..],
        } = vert.exprs[else_expr].kind
        else {
            panic!("expected the old texel scalar on the non-primary branch");
        };
        let HirExprKind::LoadImage {
            image,
            coord,
            array_index: Some(layer),
            sample: None,
            level: None,
            coord_capture: Some(load_capture),
        } = vert.exprs[load].kind
        else {
            panic!("expected a captured array image load on the non-primary branch");
        };
        let atomic_capture = operands.coord_capture.unwrap();
        for (position, array_index, capture) in [
            (
                operands.position,
                operands.array_index.unwrap(),
                atomic_capture,
            ),
            (coord, layer, load_capture),
        ] {
            assert!(matches!(
                vert.symbols.symbols[capture.symbol].kind,
                SymbolKind::Local
            ));
            for (expr, len, indices) in
                [(position, 2, [0, 1, 0, 0]), (array_index, 1, [2, 0, 0, 0])]
            {
                let HirExprKind::Swizzle {
                    base,
                    len: actual_len,
                    indices: actual_indices,
                } = vert.exprs[expr].kind
                else {
                    panic!("expected a projection of the captured coordinate");
                };
                assert_eq!(actual_len, len);
                assert_eq!(actual_indices, indices);
                assert_eq!(vert.exprs[base].kind, HirExprKind::Symbol(capture.symbol));
            }
        }
        assert_eq!(vert.exprs[operands.image].kind, vert.exprs[image].kind);
        assert_ne!(atomic_capture.value, load_capture.value);

        #[derive(Default)]
        struct Calls(Vec<HirFuncId>);

        impl hir_walk::HirVisitor for Calls {
            fn visit_expr(&mut self, stage: &TypedStage, id: HirExprId) -> hir_walk::VisitControl {
                if let HirExprKind::Call {
                    target: CallTarget::User(callee),
                    ..
                } = stage.exprs[id].kind
                {
                    self.0.push(callee);
                }
                hir_walk::VisitControl::Continue
            }
        }

        for (branch, expected) in [
            (
                then_expr,
                &["_gf_gs_atomic_coord", "_gf_gs_atomic_data"][..],
            ),
            (else_expr, &["_gf_gs_atomic_coord"][..]),
        ] {
            let mut calls = Calls::default();
            hir_walk::visit_expr_with_opts(
                vert,
                branch,
                hir_walk::VisitOpts {
                    dedup: false,
                    ..hir_walk::VisitOpts::default()
                },
                &mut calls,
            )
            .unwrap();
            let names: Vec<_> = calls
                .0
                .iter()
                .map(|&id| vert.functions[id].name.as_str())
                .collect();
            assert_eq!(names.as_slice(), expected);
        }

        let HirStmtKind::If {
            cond,
            ref then_body,
            ref else_body,
        } = vert.stmts[gs_main.body[5]].kind
        else {
            panic!("expected discarded image atomic to be guarded");
        };
        assert_eq!(vert.exprs[cond].kind, HirExprKind::Symbol(primary));
        assert!(else_body.is_empty());
        let [stmt] = then_body.as_slice() else {
            panic!("expected only the guarded atomic statement");
        };
        let HirStmtKind::Expr(atomic) = vert.stmts[*stmt].kind else {
            panic!("expected an expression statement for the discarded atomic");
        };
        assert!(matches!(
            vert.exprs[atomic].kind,
            HirExprKind::ImageAtomic {
                op: ImageAtomicOp::Or,
                ..
            }
        ));
    }

    #[test]
    fn line_strip_and_points_output_and_invocations() {
        let mut line_prog = make_basic_vs_gs(GeomOutputPrim::LineStrip, 4, 1);
        let mut refl = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = Environment {
            geometry: Some(GeometryFoldConfig::default()),
            ..Environment::default()
        };
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);
        lower_geometry_fold(
            &mut line_prog,
            &mut refl,
            &mut used,
            &env,
            &limits,
            &mut diags,
        );
        assert!(!diags.has_errors());
        assert_eq!(refl.geometry_fold.unwrap().max_triangles, 6);

        let mut pt_prog = make_basic_vs_gs(GeomOutputPrim::Points, 3, 2);
        let mut refl2 = ProgramReflection::default();
        let mut used2 = UsedResources::default();
        let mut diags2 = DiagnosticBag::new(64);
        lower_geometry_fold(
            &mut pt_prog,
            &mut refl2,
            &mut used2,
            &env,
            &limits,
            &mut diags2,
        );
        assert!(!diags2.has_errors());
        assert_eq!(refl2.geometry_fold.unwrap().max_triangles, 12);
    }

    #[test]
    fn emit_vertex_inside_helper_and_shared_resources_deduplicate() {
        let mut program = make_basic_vs_gs(GeomOutputPrim::TriangleStrip, 3, 1);
        {
            let vert = program.stages.get_mut(&StageKind::Vertex).unwrap();
            let f32_ty = vert.types.scalar(ScalarTy::F32);
            let ubo_ty = vert.types.intern(Type::Struct(StructDef {
                name: Some("Frame".to_owned()),
                fields: vec![test_util::make_field("time", f32_ty, Some(0))],
                layout: Some(LayoutRule::Std140),
                size: 16,
                align: 16,
                is_interface_block: true,
            }));
            let ubo_id = test_util::add_global(
                vert,
                "frame",
                ubo_ty,
                SymbolKind::UniformBlock {
                    block_name: "Frame".to_owned(),
                },
            );
            vert.symbols.symbols[ubo_id].binding.set = Some(0);
            vert.symbols.symbols[ubo_id].binding.binding = Some(0);
        }
        {
            let geom = program.stages.get_mut(&StageKind::Geometry).unwrap();
            let f32_ty = geom.types.scalar(ScalarTy::F32);
            let ubo_ty = geom.types.intern(Type::Struct(StructDef {
                name: Some("Frame".to_owned()),
                fields: vec![test_util::make_field("time", f32_ty, Some(0))],
                layout: Some(LayoutRule::Std140),
                size: 16,
                align: 16,
                is_interface_block: true,
            }));
            let ubo_id = test_util::add_global(
                geom,
                "frame_gs",
                ubo_ty,
                SymbolKind::UniformBlock {
                    block_name: "Frame".to_owned(),
                },
            );
            geom.symbols.symbols[ubo_id].binding.set = Some(0);
            geom.symbols.symbols[ubo_id].binding.binding = Some(0);

            let emit_st =
                HirBuilder::new(geom).stmt(HirStmtKind::EmitVertex { stream: 0 }, Span::SYNTHETIC);
            let void_ty = geom.types.intern(Type::Void);
            let helper =
                test_util::add_fn(geom, "emit_one", Vec::new(), void_ty, vec![emit_st], true);
            let call_stmt = {
                let mut b = HirBuilder::new(geom);
                let call_helper = b.call(
                    CallTarget::User(helper),
                    Vec::new(),
                    void_ty,
                    Span::SYNTHETIC,
                );
                b.stmt(HirStmtKind::Expr(call_helper), Span::SYNTHETIC)
            };
            let gs_entry = geom.entry.unwrap();
            geom.functions[gs_entry].body.insert(0, call_stmt);
        }

        let mut refl = ProgramReflection::default();
        refl.uniform_blocks.push(UniformBlockReflection {
            name: "Frame".to_owned(),
            kind: crate::result::UniformBlockKind::Fixed,
            set: 0,
            binding: 0,
            byte_size: 16,
            fields: Vec::new(),
            initial_values: vec![0; 16],
            stages: StageMask::from_stage(StageKind::Geometry),
        });
        let mut used = UsedResources::default();
        used.bindings
            .insert((0, 0), StageMask::from_stage(StageKind::Geometry));
        let env = Environment {
            geometry: Some(GeometryFoldConfig::default()),
            ..Environment::default()
        };
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_geometry_fold(
            &mut program,
            &mut refl,
            &mut used,
            &env,
            &limits,
            &mut diags,
        );

        assert!(!diags.has_errors());
        let vert = program.stages.get(&StageKind::Vertex).unwrap();
        let frame_ubos = vert
            .globals
            .iter()
            .filter(|&&g| {
                matches!(
                    &vert.symbols.symbols[g].kind,
                    SymbolKind::UniformBlock { block_name } if block_name == "Frame"
                )
            })
            .count();
        assert_eq!(frame_ubos, 1);
        assert!(
            vert.functions
                .iter()
                .any(|(_, f)| f.name == "_gf_gs_emit_one")
        );
        assert!(refl.uniform_blocks[0].stages.contains(StageKind::Vertex));
        assert!(!refl.uniform_blocks[0].stages.contains(StageKind::Geometry));
        assert!(used.bindings[&(0, 0)].contains(StageKind::Vertex));
        assert!(!used.bindings[&(0, 0)].contains(StageKind::Geometry));
    }

    fn geometry_stages<'a>(vsh: &'a str, gsh: &'a str, fsh: &'a str) -> [StageSource<'a>; 3] {
        [
            stage_src(StageKind::Vertex, "test.vsh", vsh),
            stage_src(StageKind::Geometry, "test.gsh", gsh),
            stage_src(StageKind::Fragment, "test.fsh", fsh),
        ]
    }

    fn geometry_test_env() -> Environment {
        Environment {
            geometry: Some(GeometryFoldConfig {
                guard_side_effects_once: true,
                ..GeometryFoldConfig::default()
            }),
            ..Environment::default()
        }
    }

    #[track_caller]
    fn assert_geometry_folded(compiled: &CompiledProgram) {
        assert!(
            !compiled.stages.contains_key(&StageKind::Geometry),
            "geometry stage should be folded into vertex"
        );
    }

    #[test]
    fn unnamed_storage_block_read_write_atomic_and_helper() {
        let vsh = r#"
#version 450 core
layout(location = 0) in vec3 inPos;
void main() {
    gl_Position = vec4(inPos, 1.0);
}
"#;
        let gsh = r#"
#version 450 core
layout(triangles) in;
layout(triangle_strip, max_vertices = 3) out;

layout(std430, set = 0, binding = 0) buffer ShadowData {
    uint counter;
    uint scratch;
    uint items[];
};

layout(location = 0) out uint vTag;

uint readItem(uint idx) {
    return items[idx];
}

uint bumpAndRecord(uint idx) {
    uint slot = atomicAdd(counter, 1u);
    scratch = slot;
    items[slot] = readItem(idx) + 1u;
    atomicMax(items[0], slot);
    return slot;
}

void main() {
    uint tag = bumpAndRecord(0u);
    for (int i = 0; i < 3; i++) {
        gl_Position = gl_in[i].gl_Position;
        vTag = tag + readItem(uint(i));
        EmitVertex();
    }
    EndPrimitive();
}
"#;
        let fsh = r#"
#version 450 core
layout(location = 0) flat in uint vTag;
layout(location = 0) out vec4 fragColor;
void main() {
    fragColor = vec4(float(vTag), 0.0, 0.0, 1.0);
}
"#;
        let (compiled, _) = compile_and_validate_stages(
            &geometry_stages(vsh, gsh, fsh),
            &geometry_test_env(),
            &Limits::default(),
            BackendCheckOpts::default(),
        );
        assert_geometry_folded(&compiled);
        assert!(compiled.used.vertex_writes_storage);
        assert!(
            compiled
                .reflection
                .storage_buffers
                .iter()
                .any(|b| b.name == "ShadowData" && b.stages.contains(StageKind::Vertex))
        );
    }

    #[test]
    fn unnamed_uniform_block_members_shared_and_gs_only() {
        let vsh = r#"
#version 450 core
layout(location = 0) in vec3 inPos;
layout(std140, set = 0, binding = 0) uniform SharedParams {
    vec4 baseOffset;
    float baseScale;
};
void main() {
    gl_Position = vec4(inPos * baseScale, 1.0) + baseOffset;
}
"#;
        let gsh = r#"
#version 450 core
layout(triangles) in;
layout(triangle_strip, max_vertices = 3) out;

layout(std140, set = 0, binding = 0) uniform SharedParams {
    vec4 baseOffset;
    float baseScale;
};

layout(std140, set = 0, binding = 1) uniform GsOnlyParams {
    vec4 tint;
    float gain;
};

layout(location = 0) out vec4 vColor;

vec4 computeTint() {
    return tint * (gain + baseScale);
}

void main() {
    vec4 c = computeTint();
    for (int i = 0; i < 3; i++) {
        gl_Position = gl_in[i].gl_Position + baseOffset;
        vColor = c;
        EmitVertex();
    }
    EndPrimitive();
}
"#;
        let fsh = r#"
#version 450 core
layout(location = 0) in vec4 vColor;
layout(location = 0) out vec4 fragColor;
void main() {
    fragColor = vColor;
}
"#;
        let (compiled, _) = compile_and_validate_stages(
            &geometry_stages(vsh, gsh, fsh),
            &geometry_test_env(),
            &Limits::default(),
            BackendCheckOpts::default(),
        );
        assert_geometry_folded(&compiled);
        let shared_count = compiled
            .reflection
            .uniform_blocks
            .iter()
            .filter(|b| b.name == "SharedParams")
            .count();
        assert_eq!(shared_count, 1);
        assert!(
            compiled
                .reflection
                .uniform_blocks
                .iter()
                .any(|b| b.name == "GsOnlyParams" && b.stages.contains(StageKind::Vertex))
        );
    }

    #[test]
    fn unnamed_interface_block_in_and_out_members() {
        let vsh = r#"
#version 450 core
layout(location = 0) in vec3 inPos;
layout(location = 1) in vec2 inUv;

out VsData {
    vec3 color;
    vec2 uv;
};

void main() {
    color = inPos * 0.5 + vec3(0.5);
    uv = inUv;
    gl_Position = vec4(inPos, 1.0);
}
"#;
        let gsh = r#"
#version 450 core
layout(triangles) in;
layout(triangle_strip, max_vertices = 3) out;

in VsData {
    vec3 color;
    vec2 uv;
} vsIn[];

out GsData {
    vec3 outColor;
    vec2 outUv;
};

void emitCorner(int idx) {
    gl_Position = gl_in[idx].gl_Position;
    outColor = vsIn[idx].color;
    outUv = vsIn[idx].uv;
    EmitVertex();
}

void main() {
    for (int i = 0; i < 3; i++) {
        emitCorner(i);
    }
    EndPrimitive();
}
"#;
        let fsh = r#"
#version 450 core
in GsData {
    vec3 outColor;
    vec2 outUv;
};
layout(location = 0) out vec4 fragColor;
void main() {
    fragColor = vec4(outColor + vec3(outUv, 0.0), 1.0);
}
"#;
        let (compiled, _) = compile_and_validate_stages(
            &geometry_stages(vsh, gsh, fsh),
            &geometry_test_env(),
            &Limits::default(),
            BackendCheckOpts::default(),
        );
        assert_geometry_folded(&compiled);
    }

    #[test]
    fn unnamed_gs_in_interface_block_member_rewritten_in_fold() {
        let mut program = make_basic_vs_gs(GeomOutputPrim::TriangleStrip, 3, 1);
        let vert = program.stages.get_mut(&StageKind::Vertex).unwrap();
        let f32_ty = vert.types.scalar(ScalarTy::F32);
        let vs_blk_ty = vert.types.intern(Type::Struct(StructDef {
            name: Some("Blk".to_owned()),
            fields: vec![test_util::make_field("val", f32_ty, None)],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: true,
        }));
        let vs_blk = test_util::add_global(vert, "Blk", vs_blk_ty, SymbolKind::StageOutput);
        let vs_mem = test_util::add_symbol(
            vert,
            "val",
            f32_ty,
            SymbolKind::InterfaceBlockMember {
                block: vs_blk,
                field_index: 0,
            },
        );
        let vs_assign = {
            let mut b = HirBuilder::new(vert);
            let vs_lhs = b.sym(vs_mem, Span::SYNTHETIC);
            let vs_rhs = b.const_f32(2.5, Span::SYNTHETIC);
            b.assign_stmt(vs_lhs, vs_rhs, Span::SYNTHETIC)
        };
        let vs_entry = vert.entry.unwrap();
        vert.functions[vs_entry].body.insert(0, vs_assign);

        let geom = program.stages.get_mut(&StageKind::Geometry).unwrap();
        let gf32_ty = geom.types.scalar(ScalarTy::F32);
        let gs_blk_ty = geom.types.intern(Type::Struct(StructDef {
            name: Some("Blk".to_owned()),
            fields: vec![test_util::make_field("val", gf32_ty, None)],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: true,
        }));
        let gs_blk = test_util::add_global(geom, "Blk", gs_blk_ty, SymbolKind::StageInput);
        let gs_mem = test_util::add_symbol(
            geom,
            "val",
            gf32_ty,
            SymbolKind::InterfaceBlockMember {
                block: gs_blk,
                field_index: 0,
            },
        );
        let decl = {
            let mut b = HirBuilder::new(geom);
            let tmp = b.local("x", gf32_ty, Span::SYNTHETIC);
            let gs_mem_expr = b.sym(gs_mem, Span::SYNTHETIC);
            b.local_decl(tmp, Some(gs_mem_expr), Span::SYNTHETIC)
        };
        let gs_entry = geom.entry.unwrap();
        geom.functions[gs_entry].body.insert(0, decl);

        let mut refl = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = Environment {
            geometry: Some(GeometryFoldConfig::default()),
            ..Environment::default()
        };
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);
        lower_geometry_fold(
            &mut program,
            &mut refl,
            &mut used,
            &env,
            &limits,
            &mut diags,
        );
        assert!(
            !diags.has_errors(),
            "unexpected diags: {:?}",
            diags.as_slice()
        );

        let vert = program.stages.get(&StageKind::Vertex).unwrap();
        let gs_main = vert
            .functions
            .iter()
            .find(|(_, f)| f.name == "_gf_gs_main")
            .unwrap()
            .1;
        let HirStmtKind::LocalDecl {
            init: Some(init_e), ..
        } = &vert.stmts[gs_main.body[0]].kind
        else {
            panic!("expected LocalDecl from GS unnamed in block member");
        };
        assert!(matches!(
            vert.exprs[*init_e].kind,
            HirExprKind::Field { field_index: 0, .. }
        ));
    }

    #[test]
    fn unmapped_non_local_symbol_emits_internal_error() {
        let mut program = make_basic_vs_gs(GeomOutputPrim::TriangleStrip, 3, 1);
        let geom = program.stages.get_mut(&StageKind::Geometry).unwrap();
        let u32_ty = geom.types.scalar(ScalarTy::U32);
        // Point a StorageBlockMember at a function-local symbol that Pass 1 will not map.
        let orphan_local = HirBuilder::new(geom).local("not_a_block", u32_ty, Span::SYNTHETIC);
        let bad_member = test_util::add_symbol(
            geom,
            "dangling_member",
            u32_ty,
            SymbolKind::StorageBlockMember {
                block: orphan_local,
                field_index: 0,
            },
        );
        let decl = {
            let mut b = HirBuilder::new(geom);
            let tmp = b.local("v", u32_ty, Span::SYNTHETIC);
            let ref_expr = b.sym(bad_member, Span::SYNTHETIC);
            b.local_decl(tmp, Some(ref_expr), Span::SYNTHETIC)
        };
        let gs_entry = geom.entry.unwrap();
        geom.functions[gs_entry].body.insert(0, decl);

        let mut refl = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = Environment {
            geometry: Some(GeometryFoldConfig::default()),
            ..Environment::default()
        };
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);
        lower_geometry_fold(
            &mut program,
            &mut refl,
            &mut used,
            &env,
            &limits,
            &mut diags,
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::InternalError),
            "expected InternalError diagnostic, got: {:?}",
            diags.as_slice()
        );
        let vert = program.stages.get(&StageKind::Vertex).unwrap();
        assert!(
            !vert.symbols.symbols.iter().any(|(_, s)| {
                s.name == "dangling_member"
                    && matches!(s.kind, SymbolKind::StorageBlockMember { .. })
            }),
            "stale StorageBlockMember must never be cloned into vertex stage"
        );
    }

    #[test]
    fn gs_unsupported_output_builtins_rejected() {
        let vsh = "#version 450 core\nvoid main() { gl_Position = vec4(0.0); }\n";
        let fsh =
            "#version 450 core\nlayout(location = 0) out vec4 o;\nvoid main() { o = vec4(1.0); }\n";
        for stmt in [
            "gl_Layer = 1;",
            "gl_ViewportIndex = 1;",
            "gl_PrimitiveID = 1;",
        ] {
            let gsh = format!(
                "#version 450 core\nlayout(triangles) in;\nlayout(triangle_strip, max_vertices = 3) out;\nvoid main() {{\n    {stmt}\n    for (int i = 0; i < 3; i++) {{ gl_Position = gl_in[i].gl_Position; EmitVertex(); }}\n    EndPrimitive();\n}}\n"
            );
            let diags = try_compile_stages(
                &geometry_stages(vsh, &gsh, fsh),
                &geometry_test_env(),
                &Limits::default(),
            )
            .expect_err("geometry shader program should fail to compile")
            .diagnostics;
            let d = diags
                .iter()
                .find(|d| d.code == DiagCode::UnsupportedFeature)
                .unwrap_or_else(|| {
                    panic!("expected UnsupportedFeature for `{stmt}`, got: {diags:?}")
                });
            assert_eq!(d.stage, Some(StageKind::Geometry));
            assert_eq!(d.line, 5);
        }
    }

    #[test]
    fn gs_per_vertex_subset_keeps_the_resolved_point_size_member() {
        let vsh = "#version 460 core\n\
            out gl_PerVertex { float gl_PointSize; };\n\
            void main() { gl_PointSize = 2.0; }\n";
        let gsh = "#version 460 core\n\
            layout(points) in;\n\
            layout(points, max_vertices = 1) out;\n\
            in gl_PerVertex { float gl_PointSize; } gl_in[];\n\
            void main() {\n\
                gl_Position = vec4(gl_in[0].gl_PointSize * float(gl_in.length()));\n\
                EmitVertex();\n\
            }\n";
        let fsh =
            "#version 460 core\nlayout(location = 0) out vec4 o;\nvoid main() { o = vec4(1.0); }\n";
        let (compiled, _) = compile_and_validate_stages(
            &geometry_stages(vsh, gsh, fsh),
            &geometry_test_env(),
            &Limits::default(),
            BackendCheckOpts::default(),
        );
        assert_geometry_folded(&compiled);
    }

    #[test]
    fn gs_clip_distances_with_separate_inferred_extents_fold() {
        let vsh = "#version 460 core\n\
            void main() {\n\
                gl_ClipDistance[1] = 2.0;\n\
                gl_ClipDistance[3] = 4.0;\n\
                gl_Position = vec4(1.0);\n\
            }\n";
        let gsh = "#version 460 core\n\
            layout(points) in;\n\
            layout(points, max_vertices = 1) out;\n\
            void main() {\n\
                gl_Position = gl_in[0].gl_Position * gl_in[0].gl_ClipDistance[1];\n\
                gl_ClipDistance[0] = 1.0;\n\
                EmitVertex();\n\
            }\n";
        let fsh =
            "#version 460 core\nlayout(location = 0) out vec4 o;\nvoid main() { o = vec4(1.0); }\n";
        let env = geometry_test_env();
        let limits = Limits::default();
        let (mut linked, mut diags) =
            test_util::link_stages_src(&geometry_stages(vsh, gsh, fsh), &env, &limits);
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        lower_geometry_fold(
            &mut linked.program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        let vert = &linked.program.stages[&StageKind::Vertex];
        for (name, len) in [
            ("_gf_vs_clip_distance", 4),
            ("_gf_gs_clip_distance", 1),
            ("gl_ClipDistance", 1),
        ] {
            let sym = find_vert_global(vert, |sym| sym.name == name).unwrap();
            assert!(matches!(
                vert.types.get(vert.symbols.symbols[sym].ty),
                Type::Array {
                    size: ArraySize::Constant(actual),
                    ..
                } if *actual == len
            ));
        }
        let gl_in = find_vert_global(vert, |sym| sym.name == "_gf_gl_in").unwrap();
        let elem = vert
            .types
            .get(vert.symbols.symbols[gl_in].ty)
            .elem_ty()
            .unwrap();
        let Type::Struct(def) = vert.types.get(elem) else {
            panic!("expected gl_in element struct");
        };
        let clip = def
            .fields
            .iter()
            .find(|field| field.name == "gl_ClipDistance")
            .unwrap();
        assert!(matches!(
            vert.types.get(clip.ty),
            Type::Array {
                size: ArraySize::Constant(2),
                ..
            }
        ));
        assert!(find_vert_symbol(vert, |sym| sym.name == "_gf_distance_i").is_some());
    }

    #[test]
    fn gs_back_color_is_captured_at_each_emission() {
        let vsh = "#version 460 compatibility\nvoid main() { gl_Position = vec4(1.0); }\n";
        let gsh = "#version 460 compatibility\n\
            layout(lines) in;\n\
            layout(line_strip, max_vertices = 2) out;\n\
            void main() {\n\
                gl_Position = gl_in[0].gl_Position;\n\
                gl_BackColor = vec4(0.25);\n\
                EmitVertex();\n\
                gl_Position = gl_in[1].gl_Position;\n\
                gl_BackColor = vec4(0.75);\n\
                EmitVertex();\n\
            }\n";
        let fsh = "#version 460 compatibility\n\
            layout(location = 0) out vec4 o;\n\
            void main() { o = gl_Color; }\n";
        let env = geometry_test_env();
        let limits = Limits::default();
        let (mut linked, mut diags) =
            test_util::link_stages_src(&geometry_stages(vsh, gsh, fsh), &env, &limits);
        lower_geometry_fold(
            &mut linked.program,
            &mut ProgramReflection::default(),
            &mut UsedResources::default(),
            &env,
            &limits,
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        let vert = &linked.program.stages[&StageKind::Vertex];
        let work = find_vert_global(vert, |sym| sym.name == "_gf_gs_gl_BackColor").unwrap();
        let final_color = find_vert_global(vert, |sym| {
            sym.kind == SymbolKind::Builtin(BuiltinVar::BackColor)
        })
        .unwrap();
        let (emit_id, emit) = vert
            .functions
            .iter()
            .find(|(_, f)| f.name == "_gf_emit_vertex")
            .unwrap();
        let (_, gs_main) = vert
            .functions
            .iter()
            .find(|(_, f)| f.name == "_gf_gs_main")
            .unwrap();
        let writes_and_emits: Vec<_> = gs_main
            .body
            .iter()
            .filter_map(|&stmt| {
                let HirStmtKind::Expr(expr) = vert.stmts[stmt].kind else {
                    return None;
                };
                match vert.exprs[expr].kind {
                    HirExprKind::Assign { lhs, rhs, .. }
                        if vert.exprs[lhs].kind == HirExprKind::Symbol(work) =>
                    {
                        Some(Some(rhs))
                    }
                    HirExprKind::Call {
                        target: CallTarget::User(id),
                        ..
                    } if id == emit_id => Some(None),
                    _ => None,
                }
            })
            .collect();
        assert!(
            matches!(writes_and_emits.as_slice(), [Some(a), None, Some(b), None] if a != b),
            "{writes_and_emits:?}"
        );
        let HirStmtKind::LocalDecl {
            init: Some(init), ..
        } = vert.stmts[emit.body[0]].kind
        else {
            panic!("expected the emitted vertex snapshot");
        };
        let HirExprKind::Compose { components, .. } = &vert.exprs[init].kind else {
            panic!("expected snapshot component values");
        };
        let field = components
            .iter()
            .position(|&expr| vert.exprs[expr].kind == HirExprKind::Symbol(work))
            .unwrap() as u32;
        let chosen = find_vert_global(vert, |sym| sym.name == "_gf_chosen").unwrap();
        assert!(vert.functions[vert.entry.unwrap()].body.iter().any(|&stmt| {
            let HirStmtKind::Expr(expr) = vert.stmts[stmt].kind else {
                return false;
            };
            matches!(vert.exprs[expr].kind, HirExprKind::Assign { lhs, rhs, .. }
                if vert.exprs[lhs].kind == HirExprKind::Symbol(final_color)
                    && matches!(vert.exprs[rhs].kind, HirExprKind::Field { base, field_index }
                        if field_index == field && vert.exprs[base].kind == HirExprKind::Symbol(chosen)))
        }));
    }

    #[test]
    fn gs_clip_distance_target_error_uses_authored_location() {
        let vsh = "#version 460 core\nvoid main() { gl_Position = vec4(1.0); }\n";
        let gsh = "#version 460 core\n\
            layout(points) in;\n\
            layout(points, max_vertices = 1) out;\n\
            void main() {\n\
                gl_Position = gl_in[0].gl_Position;\n\
                gl_ClipDistance[0] = 1.0;\n\
                EmitVertex();\n\
            }\n";
        let fsh =
            "#version 460 core\nlayout(location = 0) out vec4 o;\nvoid main() { o = vec4(1.0); }\n";
        let error = try_compile_stages(
            &geometry_stages(vsh, gsh, fsh),
            &geometry_test_env(),
            &Limits::default(),
        )
        .expect_err("geometry clip-distance output requires target support");
        let diagnostic = error
            .diagnostics
            .iter()
            .find(|d| {
                d.code == DiagCode::UnsupportedFeature
                    && d.message
                        == "gl_ClipDistance requires target support for clip/cull distances"
            })
            .unwrap_or_else(|| panic!("expected capability diagnostic, got {error:?}"));
        assert_eq!(diagnostic.file, "test.gsh");
        assert_eq!(diagnostic.line, 6);
        assert!(diagnostic.column > 0);
    }

    #[test]
    fn gs_unsupported_input_member_is_diagnosed_at_its_live_use() {
        let vsh = "#version 460 compatibility\n\
            void main() { gl_Position = vec4(0.0); gl_TexCoord[0] = vec4(1.0); }\n";
        let fsh = "#version 460 compatibility\n\
            layout(location = 0) out vec4 o;\n\
            void main() { o = vec4(1.0); }\n";
        let gsh = "#version 460 compatibility\n\
            layout(points) in;\n\
            layout(points, max_vertices = 1) out;\n\
            vec4 texcoord() { return gl_in[0].gl_TexCoord[0]; }\n\
            void main() { gl_Position = POSITION; EmitVertex(); }\n";
        let dead_gsh = gsh.replace("POSITION", "gl_in[0].gl_Position");
        let (compiled, _) = compile_and_validate_stages(
            &geometry_stages(vsh, &dead_gsh, fsh),
            &geometry_test_env(),
            &Limits::default(),
            BackendCheckOpts::default(),
        );
        assert_geometry_folded(&compiled);

        let live_gsh = gsh.replace("POSITION", "texcoord()");
        let error = try_compile_stages(
            &geometry_stages(vsh, &live_gsh, fsh),
            &geometry_test_env(),
            &Limits::default(),
        )
        .expect_err("live gl_TexCoord input must be rejected");
        let diagnostic = error
            .diagnostics
            .iter()
            .find(|d| {
                d.code == DiagCode::UnsupportedFeature && d.message.contains("gl_in[].gl_TexCoord")
            })
            .unwrap_or_else(|| panic!("expected gl_TexCoord error, got {error:?}"));
        assert_eq!(diagnostic.stage, Some(StageKind::Geometry));
        assert_eq!(diagnostic.line, 4);
    }

    #[test]
    fn gs_nonzero_stream_rejected_and_stream_zero_allowed() {
        let vsh = "#version 450 core\nvoid main() { gl_Position = vec4(0.0); }\n";
        let fsh =
            "#version 450 core\nlayout(location = 0) out vec4 o;\nvoid main() { o = vec4(1.0); }\n";
        let gsh_ok = "#version 450 core\nlayout(points) in;\nlayout(points, max_vertices = 1) out;\nvoid main() {\n    gl_Position = gl_in[0].gl_Position;\n    EmitStreamVertex(0);\n    EndStreamPrimitive(0);\n}\n";
        let (compiled, _) = compile_and_validate_stages(
            &geometry_stages(vsh, gsh_ok, fsh),
            &geometry_test_env(),
            &Limits::default(),
            BackendCheckOpts::default(),
        );
        assert_geometry_folded(&compiled);

        let gsh_bad = "#version 450 core\nlayout(points) in;\nlayout(points, max_vertices = 1) out;\nvoid main() {\n    gl_Position = gl_in[0].gl_Position;\n    EmitStreamVertex(1);\n    EndStreamPrimitive(1);\n}\n";
        let diags = try_compile_stages(
            &geometry_stages(vsh, gsh_bad, fsh),
            &geometry_test_env(),
            &Limits::default(),
        )
        .expect_err("geometry shader program should fail to compile")
        .diagnostics;
        let d = diags
            .iter()
            .find(|d| d.code == DiagCode::UnsupportedFeature)
            .unwrap_or_else(|| panic!("expected UnsupportedFeature for stream 1, got: {diags:?}"));
        assert_eq!(d.stage, Some(StageKind::Geometry));
        assert_eq!(d.line, 6);
    }

    #[test]
    fn unmatched_and_mismatched_gs_inputs_rejected() {
        let mut program = make_basic_vs_gs(GeomOutputPrim::TriangleStrip, 3, 1);
        let geom = program.stages.get_mut(&StageKind::Geometry).unwrap();
        let vec4_ty = geom.types.vec(ScalarTy::F32, VecSize::Four);
        let arr_ty = geom.types.intern(Type::Array {
            elem: vec4_ty,
            size: ArraySize::Runtime,
            stride: None,
        });
        let missing = test_util::add_global(geom, "missingIn", arr_ty, SymbolKind::StageInput);
        let decl = {
            let s = Span::SYNTHETIC;
            let mut b = HirBuilder::new(geom);
            let idx0 = b.const_i32(0, s);
            let missing_ref = b.sym(missing, s);
            let missing_elem = b.index(missing_ref, idx0, vec4_ty, s);
            let tmp = b.local("used_missing", vec4_ty, s);
            b.local_decl(tmp, Some(missing_elem), s)
        };
        let gs_entry = geom.entry.unwrap();
        geom.functions[gs_entry].body.insert(0, decl);

        let mut refl = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = Environment {
            geometry: Some(GeometryFoldConfig::default()),
            ..Environment::default()
        };
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);
        lower_geometry_fold(
            &mut program,
            &mut refl,
            &mut used,
            &env,
            &limits,
            &mut diags,
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UndeclaredResource && d.message.contains("missingIn")),
            "expected UndeclaredResource for missingIn, got: {:?}",
            diags.as_slice()
        );

        // An unreferenced unmatched GS input (e.g. stale `in vec3 midBlock[3];`) is skipped cleanly.
        let mut program_unused = make_basic_vs_gs(GeomOutputPrim::TriangleStrip, 3, 1);
        {
            let geom_u = program_unused.stages.get_mut(&StageKind::Geometry).unwrap();
            let vec4_u = geom_u.types.vec(ScalarTy::F32, VecSize::Four);
            let arr_u = geom_u.types.intern(Type::Array {
                elem: vec4_u,
                size: ArraySize::Runtime,
                stride: None,
            });
            test_util::add_global(geom_u, "unusedIn", arr_u, SymbolKind::StageInput);
        }
        let mut refl_u = ProgramReflection::default();
        let mut used_u = UsedResources::default();
        let mut diags_u = DiagnosticBag::new(64);
        lower_geometry_fold(
            &mut program_unused,
            &mut refl_u,
            &mut used_u,
            &env,
            &limits,
            &mut diags_u,
        );
        assert!(
            !diags_u.has_errors(),
            "unused unmatched GS input should not error: {:?}",
            diags_u.as_slice()
        );

        let mut program2 = make_basic_vs_gs(GeomOutputPrim::TriangleStrip, 3, 1);
        let geom2 = program2.stages.get_mut(&StageKind::Geometry).unwrap();
        let i32_ty = geom2.types.intern(Type::Scalar(ScalarTy::I32));
        let bad_arr = geom2.types.intern(Type::Array {
            elem: i32_ty,
            size: ArraySize::Runtime,
            stride: None,
        });
        // `vColor` in VS is `vec4`, mismatch it to `int[]` in GS.
        for &gid in &geom2.globals {
            if geom2.symbols.symbols[gid].name == "vColor" {
                geom2.symbols.symbols[gid].ty = bad_arr;
            }
        }
        let mut refl2 = ProgramReflection::default();
        let mut used2 = UsedResources::default();
        let mut diags2 = DiagnosticBag::new(64);
        lower_geometry_fold(
            &mut program2,
            &mut refl2,
            &mut used2,
            &env,
            &limits,
            &mut diags2,
        );
        assert!(
            diags2
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::VaryingTypeMismatch),
            "expected VaryingTypeMismatch for mismatched vColor, got: {:?}",
            diags2.as_slice()
        );
    }

    #[test]
    fn vs_instance_id_and_index_respect_source_instance_index() {
        let gsh = "#version 450 core\nlayout(triangles) in;\nlayout(triangle_strip, max_vertices = 3) out;\nvoid main() {\n    for (int i = 0; i < 3; i++) { gl_Position = gl_in[i].gl_Position; EmitVertex(); }\n    EndPrimitive();\n}\n";
        let fsh =
            "#version 450 core\nlayout(location = 0) out vec4 o;\nvoid main() { o = vec4(1.0); }\n";

        let vsh_id = "#version 450 core\nvoid main() {\n    int id = gl_InstanceID; gl_Position = vec4(float(id));\n}\n";
        let vsh_index = "#version 450 core\nvoid main() {\n    int index = gl_InstanceIndex; gl_Position = vec4(float(index));\n}\n";
        for (vsh, builtin) in [(vsh_id, "gl_InstanceID"), (vsh_index, "gl_InstanceIndex")] {
            let diags = try_compile_stages(
                &geometry_stages(vsh, gsh, fsh),
                &geometry_test_env(),
                &Limits::default(),
            )
            .expect_err("geometry shader program should fail to compile")
            .diagnostics;
            let d = diags
                .iter()
                .find(|d| d.code == DiagCode::UnsupportedFeature)
                .unwrap_or_else(|| {
                    panic!("expected UnsupportedFeature for `{vsh}`, got: {diags:?}")
                });
            assert_eq!(d.stage, Some(StageKind::Vertex));
            assert_eq!(d.line, 3);
            assert!(d.message.contains(builtin), "{d:?}");
        }

        let vsh_both = r#"#version 450 core
void main() {
    int id = gl_InstanceID;
    int index = gl_InstanceIndex;
    int signed_vertex = (gl_VertexIndex - 9) / 2 + gl_VertexID;
    uint unsigned_vertex = uint(gl_VertexIndex) / uint(gl_InstanceIndex);
    gl_Position = vec4(float(id), float(index), float(signed_vertex), float(unsigned_vertex));
}
"#;
        let compile_with_instance = |vsh: &str, instance: u32| {
            try_compile_stages(
                &geometry_stages(vsh, gsh, fsh),
                &Environment {
                    geometry: Some(GeometryFoldConfig {
                        source_instance_index: Some(instance),
                        ..GeometryFoldConfig::default()
                    }),
                    ..Environment::default()
                },
                &Limits::default(),
            )
        };
        for (vsh, instance, expected) in [(vsh_both, 7, 7), (vsh_index, u32::MAX, -1)] {
            let compiled = compile_with_instance(vsh, instance)
                .unwrap_or_else(|err| panic!("source_instance_index {instance}: {err}"));
            test_util::validate_compiled_program(&compiled, BackendCheckOpts::default());
            let vs = &compiled.stages[&StageKind::Vertex];
            let (handle, vs_main) = vs
                .module
                .functions
                .iter()
                .find(|(_, f)| f.name.as_deref() == Some("_gf_vs_main"))
                .expect("_gf_vs_main in vertex module");
            assert!(
                vs_main.expressions.iter().any(|(_, e)| {
                    matches!(e, naga::Expression::Literal(naga::Literal::I32(v)) if *v == expected)
                }),
                "expected signed instance value {expected}"
            );
            if instance == 7 {
                for scalar in [naga::Scalar::I32, naga::Scalar::U32] {
                    assert!(vs_main.expressions.iter().any(|(_, e)| {
                        matches!(
                            *e, naga::Expression::Binary { op: naga::BinaryOperator::Divide, left, .. }
                                if vs.info[handle][left].ty.inner_with(&vs.module.types)
                                    == &naga::TypeInner::Scalar(scalar)
                        )
                    }), "expected {scalar:?} vertex index division");
                }
            }
        }

        let err = compile_with_instance(vsh_id, u32::MAX)
            .expect_err("out-of-range gl_InstanceID must fail under geometry folding");
        let overflow = err
            .diagnostics
            .iter()
            .find(|d| d.code == DiagCode::IntLiteralOverflow)
            .unwrap_or_else(|| panic!("expected IntLiteralOverflow, got {err}"));
        assert_eq!(overflow.stage, Some(StageKind::Vertex));
        assert_eq!(overflow.line, 3);
        assert!(overflow.message.contains("gl_InstanceID"), "{overflow:?}");
    }

    #[test]
    fn gs_global_init_helper_is_imported_and_called_correctly() {
        let vsh = r#"
#version 450 core
float vs_helper() { return 99.0; }
void main() {
    gl_Position = vec4(vs_helper(), 0.0, 0.0, 1.0);
}
"#;
        let gsh = r#"
#version 450 core
layout(triangles) in;
layout(triangle_strip, max_vertices = 3) out;

float gs_leaf() { return 0.25; }
float gs_init_helper() { return gs_leaf() + 0.75; }
float gVal = gs_init_helper();

layout(location = 0) out float vOut;
void main() {
    for (int i = 0; i < 3; i++) {
        gl_Position = gl_in[i].gl_Position;
        vOut = gVal;
        EmitVertex();
    }
    EndPrimitive();
}
"#;
        let fsh = r#"
#version 450 core
layout(location = 0) in float vOut;
layout(location = 0) out vec4 o;
void main() {
    o = vec4(vOut, 0.0, 0.0, 1.0);
}
"#;
        let (compiled, _) = compile_and_validate_stages(
            &geometry_stages(vsh, gsh, fsh),
            &geometry_test_env(),
            &Limits::default(),
            BackendCheckOpts::default(),
        );
        assert_geometry_folded(&compiled);
        let vs_mod = &compiled.stages[&StageKind::Vertex].module;
        let fn_names: BTreeSet<&str> = vs_mod
            .functions
            .iter()
            .filter_map(|(_, f)| f.name.as_deref())
            .collect();
        assert!(
            fn_names.contains("_gf_gs_gs_init_helper"),
            "expected _gf_gs_gs_init_helper in emitted vertex module: {fn_names:?}"
        );
        assert!(
            fn_names.contains("_gf_gs_gs_leaf"),
            "expected transitive callee _gf_gs_gs_leaf in emitted vertex module: {fn_names:?}"
        );
    }

    #[test]
    fn unmapped_func_id_in_body_importer_emits_internal_error() {
        let mut program = make_basic_vs_gs(GeomOutputPrim::TriangleStrip, 3, 1);
        let mut geom = program.stages.remove(&StageKind::Geometry).unwrap();
        let vert = program.stages.get_mut(&StageKind::Vertex).unwrap();
        let ct = CommonTypes::intern(&mut vert.types);
        let mut type_cache = BTreeMap::new();
        let mut sym_map = BTreeMap::new();
        let iface_member_map = BTreeMap::new();
        // Empty func_map forces CallTarget::User(geom_entry) to miss.
        let func_map = BTreeMap::new();
        let dummy_fn = vert.entry.unwrap();
        let geom_entry = geom.entry.unwrap();
        let void_ty = geom.types.intern(Type::Void);
        let bad_call = test_util::add_expr(
            &mut geom,
            HirExprKind::Call {
                target: CallTarget::User(geom_entry),
                args: Vec::new(),
            },
            void_ty,
        );
        let mut diags = DiagnosticBag::new(16);
        let mut imp = BodyImporter {
            type_cache: &mut type_cache,
            max_type_depth: 32,
            sym_map: &mut sym_map,
            iface_member_map: &iface_member_map,
            gl_in: None,
            func_map: &func_map,
            emit_vertex_fn: dummy_fn,
            end_primitive_fn: dummy_fn,
            span_offset: 0,
            ct,
            diags: &mut diags,
            found_storage_write: false,
            last_src_span: None,
        };
        let res = hir_walk::clone_expr_into(&geom, vert, bad_call, &mut imp, MAX_WALK_DEPTH);
        assert_eq!(res, Err(HirWalkError::HookFailed));
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::InternalError),
            "expected InternalError for unmapped HirFuncId, got: {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn pull_buffer_binding_conflict_rejected_in_vs_and_gs() {
        let fsh =
            "#version 450 core\nlayout(location = 0) out vec4 o;\nvoid main() { o = vec4(1.0); }\n";
        let gsh_plain = "#version 450 core\nlayout(triangles) in;\nlayout(triangle_strip, max_vertices = 3) out;\nvoid main() {\n    for (int i = 0; i < 3; i++) { gl_Position = gl_in[i].gl_Position; EmitVertex(); }\n    EndPrimitive();\n}\n";
        let vsh_conflict = "#version 450 core\nlayout(location = 0) in vec3 p;\nlayout(std430, set = 1, binding = 0) buffer Conflict { float x; };\nvoid main() { gl_Position = vec4(p + vec3(x), 1.0); }\n";
        let diags = try_compile_stages(
            &geometry_stages(vsh_conflict, gsh_plain, fsh),
            &geometry_test_env(),
            &Limits::default(),
        )
        .expect_err("geometry shader program should fail to compile")
        .diagnostics;
        let d = diags
            .iter()
            .find(|d| d.code == DiagCode::InvalidLayoutQualifier)
            .unwrap_or_else(|| {
                panic!("expected InvalidLayoutQualifier for VS pull conflict, got: {diags:?}")
            });
        assert_eq!(d.stage, Some(StageKind::Vertex));
        assert_eq!(d.line, 3);

        let vsh_plain = "#version 450 core\nlayout(location = 0) in vec3 p;\nvoid main() { gl_Position = vec4(p, 1.0); }\n";
        let gsh_conflict = "#version 450 core\nlayout(triangles) in;\nlayout(triangle_strip, max_vertices = 3) out;\nlayout(std430, set = 1, binding = 0) buffer GsConflict { float x; };\nvoid main() {\n    for (int i = 0; i < 3; i++) { gl_Position = gl_in[i].gl_Position + vec4(x); EmitVertex(); }\n    EndPrimitive();\n}\n";
        let diags_gs = try_compile_stages(
            &geometry_stages(vsh_plain, gsh_conflict, fsh),
            &geometry_test_env(),
            &Limits::default(),
        )
        .expect_err("geometry shader program should fail to compile")
        .diagnostics;
        let d_gs = diags_gs
            .iter()
            .find(|d| d.code == DiagCode::InvalidLayoutQualifier)
            .unwrap_or_else(|| {
                panic!("expected InvalidLayoutQualifier for GS pull conflict, got: {diags_gs:?}")
            });
        assert_eq!(d_gs.stage, Some(StageKind::Geometry));
        assert_eq!(d_gs.line, 4);
    }

    #[test]
    fn deep_nesting_emits_parse_depth_exceeded() {
        let mut program = make_basic_vs_gs(GeomOutputPrim::TriangleStrip, 3, 1);
        let geom = program.stages.get_mut(&StageKind::Geometry).unwrap();
        let mut inner = test_util::add_stmt(geom, HirStmtKind::Empty);
        for _ in 0..=(MAX_WALK_DEPTH + 4) {
            inner = test_util::add_stmt(geom, HirStmtKind::Block(vec![inner]));
        }
        let void_ty = geom.types.intern(Type::Void);
        let helper = test_util::add_fn(geom, "nested", Vec::new(), void_ty, vec![inner], true);
        let call = test_util::add_expr(
            geom,
            HirExprKind::Call {
                target: CallTarget::User(helper),
                args: Vec::new(),
            },
            void_ty,
        );
        let call_stmt = test_util::add_stmt(geom, HirStmtKind::Expr(call));
        let gs_entry = geom.entry.unwrap();
        let entry_body = &mut geom.functions[gs_entry].body;
        entry_body.insert(0, inner);
        entry_body.insert(0, call_stmt);

        let mut refl = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = Environment {
            geometry: Some(GeometryFoldConfig::default()),
            ..Environment::default()
        };
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);
        lower_geometry_fold(
            &mut program,
            &mut refl,
            &mut used,
            &env,
            &limits,
            &mut diags,
        );
        let depth_errors: Vec<_> = diags
            .as_slice()
            .iter()
            .filter(|d| d.code == DiagCode::ParseDepthExceeded)
            .collect();
        assert_eq!(depth_errors.len(), 1, "{:?}", diags.as_slice());
        assert_eq!(depth_errors[0].stage, Some(StageKind::Geometry));
        assert_eq!(depth_errors[0].span, None);
    }

    #[test]
    fn guarded_value_used_preinc_and_compound_assign_compute_post_value() {
        let vsh = "#version 450 core\nlayout(location = 0) in vec3 p;\nvoid main() { gl_Position = vec4(p, 1.0); }\n";
        let gsh = r#"
#version 450 core
layout(triangles) in;
layout(triangle_strip, max_vertices = 3) out;

layout(std430, set = 0, binding = 0) buffer CounterBuf {
    int x;
    int y;
};

layout(location = 0) flat out int vSum;

void main() {
    int a = ++x;
    int b = (y += 3);
    int c = --x;
    for (int i = 0; i < 3; i++) {
        gl_Position = gl_in[i].gl_Position;
        vSum = a + b + c;
        EmitVertex();
    }
    EndPrimitive();
}
"#;
        let fsh = "#version 450 core\nlayout(location = 0) flat in int vSum;\nlayout(location = 0) out vec4 o;\nvoid main() { o = vec4(float(vSum), 0.0, 0.0, 1.0); }\n";
        let (compiled, _) = compile_and_validate_stages(
            &geometry_stages(vsh, gsh, fsh),
            &geometry_test_env(),
            &Limits::default(),
            BackendCheckOpts::default(),
        );
        assert_geometry_folded(&compiled);
        assert!(compiled.used.vertex_writes_storage);

        // Also assert directly on HIR that the non-primary fallback uses Binary Add/Sub.
        let mut program = make_basic_vs_gs(GeomOutputPrim::TriangleStrip, 3, 1);
        let geom = program.stages.get_mut(&StageKind::Geometry).unwrap();
        let i32_ty = geom.types.scalar(ScalarTy::I32);
        let ssbo_ty = geom.types.intern(Type::Struct(StructDef {
            name: Some("Buf".to_owned()),
            fields: vec![test_util::make_field("x", i32_ty, Some(0))],
            layout: Some(LayoutRule::Std430),
            size: 4,
            align: 4,
            is_interface_block: true,
        }));
        let ssbo = test_util::add_global(
            geom,
            "buf",
            ssbo_ty,
            SymbolKind::StorageBlock {
                block_name: "Buf".to_owned(),
            },
        );
        geom.symbols.symbols[ssbo].binding.set = Some(0);
        geom.symbols.symbols[ssbo].binding.binding = Some(0);

        let (decl_a, decl_b) = {
            let s = Span::SYNTHETIC;
            let mut b = HirBuilder::new(geom);
            let s1 = b.sym(ssbo, s);
            let f1 = b.field(s1, 0, i32_ty, s);
            let preinc = b.unary(UnaryOp::PreInc, f1, i32_ty, s);
            let a_sym = b.local("a", i32_ty, s);
            let decl_a = b.local_decl(a_sym, Some(preinc), s);

            let s2 = b.sym(ssbo, s);
            let f2 = b.field(s2, 0, i32_ty, s);
            let three = b.const_i32(3, s);
            let add_assign = b.expr(
                HirExprKind::Assign {
                    op: AssignOp::AddAssign,
                    lhs: f2,
                    rhs: three,
                },
                i32_ty,
                s,
            );
            let b_sym = b.local("b", i32_ty, s);
            let decl_b = b.local_decl(b_sym, Some(add_assign), s);
            (decl_a, decl_b)
        };

        let gs_entry = geom.entry.unwrap();
        geom.functions[gs_entry].body.insert(0, decl_b);
        geom.functions[gs_entry].body.insert(0, decl_a);

        let mut refl = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = Environment {
            geometry: Some(GeometryFoldConfig {
                guard_side_effects_once: true,
                ..GeometryFoldConfig::default()
            }),
            ..Environment::default()
        };
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);
        lower_geometry_fold(
            &mut program,
            &mut refl,
            &mut used,
            &env,
            &limits,
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let vert = program.stages.get(&StageKind::Vertex).unwrap();
        let gs_main = vert
            .functions
            .iter()
            .find(|(_, f)| f.name == "_gf_gs_main")
            .unwrap()
            .1;
        for idx in [0usize, 1usize] {
            let HirStmtKind::LocalDecl {
                init: Some(init_e), ..
            } = &vert.stmts[gs_main.body[idx]].kind
            else {
                panic!("expected LocalDecl at {idx}");
            };
            let HirExprKind::Ternary { else_expr, .. } = &vert.exprs[*init_e].kind else {
                panic!("expected Ternary at {idx}");
            };
            assert!(
                matches!(
                    vert.exprs[*else_expr].kind,
                    HirExprKind::Binary {
                        op: BinaryOp::Add,
                        ..
                    }
                ),
                "expected Binary::Add fallback on non-primary thread at {idx}, got: {:?}",
                vert.exprs[*else_expr].kind
            );
        }
    }

    #[test]
    fn zero_invocations_and_preexisting_stage_error_rejected() {
        let mut program = make_basic_vs_gs(GeomOutputPrim::TriangleStrip, 3, 0);
        let mut refl = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = Environment {
            geometry: Some(GeometryFoldConfig::default()),
            ..Environment::default()
        };
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);
        lower_geometry_fold(
            &mut program,
            &mut refl,
            &mut used,
            &env,
            &limits,
            &mut diags,
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::GeometryLimitExceeded),
            "expected GeometryLimitExceeded for invocations == 0"
        );

        let mut program2 = make_basic_vs_gs(GeomOutputPrim::TriangleStrip, 3, 1);
        program2
            .stages
            .get_mut(&StageKind::Geometry)
            .unwrap()
            .diagnostics
            .push(Diagnostic::new(
                Severity::Error,
                DiagCode::TypeMismatch,
                Some(StageKind::Geometry),
                None,
                None,
                "prior error",
            ));
        let mut refl2 = ProgramReflection::default();
        let mut used2 = UsedResources::default();
        let mut diags2 = DiagnosticBag::new(64);
        lower_geometry_fold(
            &mut program2,
            &mut refl2,
            &mut used2,
            &env,
            &limits,
            &mut diags2,
        );
        assert!(refl2.geometry_fold.is_none());
    }

    #[test]
    fn row_major_matrix_layout_in_geometry_fold() {
        // Direct check on `intern_private_struct` -> `query_type_layout`: a `row_major` mat2x3
        // under std430 has 3 rows of vec2 (align 8, size 24), so `{ row_major mat2x3; float; }`
        // has align 8 and size 32 (not column-major align 16, size 48).
        let mut types = TypeArena::new();
        let f32_ty = types.scalar(ScalarTy::F32);
        let mat2x3_ty = types.mat(ScalarTy::F32, VecSize::Two, VecSize::Three);
        let mut m_field = StructFieldTy::plain("m", mat2x3_ty);
        m_field.row_major = true;
        let tail_field = StructFieldTy::plain("tail", f32_ty);
        let inner_ty = types.intern(Type::Struct(StructDef {
            name: Some("RowMajorInner".to_owned()),
            fields: vec![m_field, tail_field],
            layout: Some(LayoutRule::Std430),
            size: 0,
            align: 0,
            is_interface_block: false,
        }));
        let limits = Limits::default();
        let source_map = SourceMap::default();
        let mut diags = DiagnosticBag::new(16);
        let outer_ty = intern_private_struct(
            "_gf_RowMajorOuter",
            &[("inner".to_owned(), inner_ty), ("after".to_owned(), f32_ty)],
            &mut types,
            &limits,
            &source_map,
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        let Type::Struct(def) = types.get(outer_ty) else {
            panic!("expected struct type");
        };
        assert_eq!(def.align, 8);
        assert_eq!(def.fields[1].offset, Some(32));

        // End-to-end check: a geometry shader reading a `row_major` matrix in a std430 block.
        let vsh = r#"
#version 450 core
layout(location = 0) in vec3 inPos;
void main() {
    gl_Position = vec4(inPos, 1.0);
}
"#;
        let gsh = r#"
#version 450 core
layout(triangles) in;
layout(triangle_strip, max_vertices = 3) out;

layout(std430, row_major, set = 0, binding = 0) readonly buffer RowMajorData {
    mat2x3 xform;
    float bias;
};

layout(location = 0) out vec3 vOut;

void main() {
    vec3 col = xform[0] + vec3(bias);
    for (int i = 0; i < 3; i++) {
        gl_Position = gl_in[i].gl_Position;
        vOut = col;
        EmitVertex();
    }
    EndPrimitive();
}
"#;
        let fsh = r#"
#version 450 core
layout(location = 0) in vec3 vOut;
layout(location = 0) out vec4 o;
void main() {
    o = vec4(vOut, 1.0);
}
"#;
        let (compiled, _) = compile_and_validate_stages(
            &geometry_stages(vsh, gsh, fsh),
            &geometry_test_env(),
            &Limits::default(),
            BackendCheckOpts::default(),
        );
        assert_geometry_folded(&compiled);
    }

    #[test]
    fn storage_target_wrapped_in_coerce_is_recognized_and_guarded() {
        let mut program = make_basic_vs_gs(GeomOutputPrim::TriangleStrip, 3, 1);
        let geom = program.stages.get_mut(&StageKind::Geometry).unwrap();
        let u32_ty = geom.types.scalar(ScalarTy::U32);
        let i32_ty = geom.types.scalar(ScalarTy::I32);
        let mut x_field = StructFieldTy::plain("x", u32_ty);
        x_field.offset = Some(0);
        let ssbo_ty = geom.types.intern(Type::Struct(StructDef {
            name: Some("CoercedBuf".to_owned()),
            fields: vec![x_field],
            layout: Some(LayoutRule::Std430),
            size: 4,
            align: 4,
            is_interface_block: true,
        }));
        let ssbo = test_util::add_global(
            geom,
            "coerced_buf",
            ssbo_ty,
            SymbolKind::StorageBlock {
                block_name: "CoercedBuf".to_owned(),
            },
        );
        geom.symbols.symbols[ssbo].binding.set = Some(0);
        geom.symbols.symbols[ssbo].binding.binding = Some(0);

        let coerced_lhs = {
            let mut b = HirBuilder::new(geom);
            let base = b.sym(ssbo, Span::SYNTHETIC);
            let field = b.field(base, 0, u32_ty, Span::SYNTHETIC);
            b.coerce(field, Coercion::UintToInt, i32_ty, Span::SYNTHETIC)
        };
        let mut check_diags = DiagnosticBag::new(16);
        assert!(
            is_storage_target(coerced_lhs, geom, &mut check_diags),
            "expected Coerce-wrapped storage field to be recognized as a storage target"
        );
        assert!(!check_diags.has_errors());

        let write_stmt = {
            let mut b = HirBuilder::new(geom);
            let rhs = b.const_i32(7, Span::SYNTHETIC);
            b.assign_stmt(coerced_lhs, rhs, Span::SYNTHETIC)
        };
        let gs_entry = geom.entry.unwrap();
        geom.functions[gs_entry].body.insert(0, write_stmt);

        let mut refl = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = Environment {
            geometry: Some(GeometryFoldConfig {
                guard_side_effects_once: true,
                ..GeometryFoldConfig::default()
            }),
            ..Environment::default()
        };
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);
        lower_geometry_fold(
            &mut program,
            &mut refl,
            &mut used,
            &env,
            &limits,
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert!(used.vertex_writes_storage);

        let vert = program.stages.get(&StageKind::Vertex).unwrap();
        let gs_main = vert
            .functions
            .iter()
            .find(|(_, f)| f.name == "_gf_gs_main")
            .unwrap()
            .1;
        assert!(
            matches!(vert.stmts[gs_main.body[0]].kind, HirStmtKind::If { .. }),
            "expected Coerce-wrapped storage write to be guarded by `if (_gf_primary)`"
        );
    }

    #[test]
    fn existing_builtin_absent_from_globals_is_reused_not_duplicated() {
        let mut program = make_basic_vs_gs(GeomOutputPrim::TriangleStrip, 3, 1);
        let existing_vi = {
            let vert = program.stages.get_mut(&StageKind::Vertex).unwrap();
            let u32_ty = vert.types.scalar(ScalarTy::U32);
            // Allocate `gl_VertexIndex` in `symbols` without pushing it into `vert.globals`.
            vert.symbols.symbols.alloc(Symbol::new(
                "gl_VertexIndex",
                u32_ty,
                SymbolKind::Builtin(BuiltinVar::VertexIndex),
                Span::SYNTHETIC,
            ))
        };
        assert!(
            !program.stages[&StageKind::Vertex]
                .globals
                .contains(&existing_vi)
        );

        let mut refl = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = Environment {
            geometry: Some(GeometryFoldConfig::default()),
            ..Environment::default()
        };
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);
        lower_geometry_fold(
            &mut program,
            &mut refl,
            &mut used,
            &env,
            &limits,
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let vert = program.stages.get(&StageKind::Vertex).unwrap();
        let vi_syms: Vec<SymbolId> = vert
            .symbols
            .symbols
            .iter()
            .filter_map(|(id, s)| {
                (s.kind == SymbolKind::Builtin(BuiltinVar::VertexIndex)).then_some(id)
            })
            .collect();
        assert_eq!(vi_syms, vec![existing_vi]);
        assert!(vert.globals.contains(&existing_vi));
    }

    #[test]
    fn shadowing_local_in_geometry_shader_preserves_outer_binding() {
        // Direct check on `BodyImporter` + `hir_walk::clone_stmts_into`: `LocalDecl.init` is
        // cloned before `clone_local`, so an initializer referencing a shadowed symbol reads
        // the outer mapping while subsequent uses read the new inner local.
        let mut vert = test_util::empty_stage_with_version(StageKind::Vertex, 430, Profile::Core);
        let mut geom = test_util::empty_stage_with_version(StageKind::Geometry, 430, Profile::Core);
        let ct = CommonTypes::intern(&mut vert.types);
        let v_i32 = vert.types.scalar(ScalarTy::I32);
        let g_i32 = geom.types.scalar(ScalarTy::I32);
        let dummy_fn = test_util::add_fn(&mut vert, "dummy", Vec::new(), ct.void, Vec::new(), true);

        let outer_mapped = HirBuilder::new(&mut vert).local("x", v_i32, Span::SYNTHETIC);
        let (old_x, decl_stmt, use_stmt) = {
            let s = Span::SYNTHETIC;
            let mut b = HirBuilder::new(&mut geom);
            let old_x = b.local("x", g_i32, s);
            let init_ref = b.sym(old_x, s);
            let decl_stmt = b.local_decl(old_x, Some(init_ref), s);
            let use_ref = b.sym(old_x, s);
            let use_stmt = b.stmt(HirStmtKind::Expr(use_ref), s);
            (old_x, decl_stmt, use_stmt)
        };

        let mut type_cache = BTreeMap::new();
        let mut sym_map = BTreeMap::new();
        sym_map.insert(old_x, outer_mapped);
        let iface_member_map = BTreeMap::new();
        let func_map = BTreeMap::new();
        let mut diags = DiagnosticBag::new(16);
        let mut imp = BodyImporter {
            type_cache: &mut type_cache,
            max_type_depth: 32,
            sym_map: &mut sym_map,
            iface_member_map: &iface_member_map,
            gl_in: None,
            func_map: &func_map,
            emit_vertex_fn: dummy_fn,
            end_primitive_fn: dummy_fn,
            span_offset: 0,
            ct,
            diags: &mut diags,
            found_storage_write: false,
            last_src_span: None,
        };
        let cloned = hir_walk::clone_stmts_into(
            &geom,
            &mut vert,
            &[decl_stmt, use_stmt],
            &mut imp,
            MAX_WALK_DEPTH,
        )
        .expect("clone_stmts_into should succeed");
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        let HirStmtKind::LocalDecl {
            symbol: inner_x,
            init: Some(cloned_init),
        } = vert.stmts[cloned[0]].kind
        else {
            panic!("expected LocalDecl");
        };
        assert_ne!(inner_x, outer_mapped);
        assert_eq!(
            vert.exprs[cloned_init].kind,
            HirExprKind::Symbol(outer_mapped)
        );
        let HirStmtKind::Expr(cloned_use) = vert.stmts[cloned[1]].kind else {
            panic!("expected Expr stmt");
        };
        assert_eq!(vert.exprs[cloned_use].kind, HirExprKind::Symbol(inner_x));

        // End-to-end check: nested block shadowing local in a geometry shader validates cleanly.
        let vsh = r#"
#version 450 core
layout(location = 0) in vec3 inPos;
void main() {
    gl_Position = vec4(inPos, 1.0);
}
"#;
        let gsh = r#"
#version 450 core
layout(triangles) in;
layout(triangle_strip, max_vertices = 3) out;
layout(location = 0) out float vVal;
void main() {
    float x = 1.0;
    float acc = x;
    {
        float x = x + 2.0;
        acc += x;
    }
    for (int i = 0; i < 3; i++) {
        gl_Position = gl_in[i].gl_Position;
        vVal = acc + x;
        EmitVertex();
    }
    EndPrimitive();
}
"#;
        let fsh = r#"
#version 450 core
layout(location = 0) in float vVal;
layout(location = 0) out vec4 o;
void main() {
    o = vec4(vVal, 0.0, 0.0, 1.0);
}
"#;
        let (compiled, _) = compile_and_validate_stages(
            &geometry_stages(vsh, gsh, fsh),
            &geometry_test_env(),
            &Limits::default(),
            BackendCheckOpts::default(),
        );
        assert_geometry_folded(&compiled);
    }

    #[test]
    fn unlowered_emit_vertex_builtin_call_emits_internal_error() {
        let mut vert = test_util::empty_stage_with_version(StageKind::Vertex, 430, Profile::Core);
        let mut geom = test_util::empty_stage_with_version(StageKind::Geometry, 430, Profile::Core);
        geom.source_map = test_util::make_source_map("emit.gsh", &[(0, 32, 4, 5)]);
        let ct = CommonTypes::intern(&mut vert.types);
        let dummy_fn = test_util::add_fn(&mut vert, "dummy", Vec::new(), ct.void, Vec::new(), true);
        let g_void = geom.types.intern(Type::Void);
        let call_span = Span::new(4, 16);
        let stmt = {
            let mut b = HirBuilder::new(&mut geom);
            let call = b.builtin_call(BuiltinFn::EmitVertex, Vec::new(), g_void, call_span);
            b.stmt(HirStmtKind::Expr(call), call_span)
        };
        let mut type_cache = BTreeMap::new();
        let mut sym_map = BTreeMap::new();
        let iface_member_map = BTreeMap::new();
        let func_map = BTreeMap::new();
        let mut diags = DiagnosticBag::new(16);
        let mut imp = BodyImporter {
            type_cache: &mut type_cache,
            max_type_depth: 32,
            sym_map: &mut sym_map,
            iface_member_map: &iface_member_map,
            gl_in: None,
            func_map: &func_map,
            emit_vertex_fn: dummy_fn,
            end_primitive_fn: dummy_fn,
            span_offset: 0,
            ct,
            diags: &mut diags,
            found_storage_write: false,
            last_src_span: None,
        };
        let res = hir_walk::clone_stmts_into(&geom, &mut vert, &[stmt], &mut imp, MAX_WALK_DEPTH);
        assert_eq!(res, Err(HirWalkError::HookFailed));
        let d = diags
            .as_slice()
            .iter()
            .find(|d| d.code == DiagCode::InternalError)
            .unwrap_or_else(|| panic!("expected InternalError, got: {:?}", diags.as_slice()));
        assert_eq!(d.stage, Some(StageKind::Geometry));
        assert_eq!(d.line, 4);
    }
}
