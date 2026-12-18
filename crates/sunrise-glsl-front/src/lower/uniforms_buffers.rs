use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{AssignOp, ParamDir};
use crate::diag::{DiagCode, DiagnosticBag};
use crate::env::{ConstUniformValue, Environment, MatrixAlias, ValueTy};
use crate::hir::{
    CallTarget, Coercion, HirExprId, HirExprKind, HirFuncId, HirStmtId, HirStmtKind, TypedProgram,
    TypedStage,
};
use crate::hir_walk::{
    self, BlockMemberExpand, HirStmtChildMut, HirWalkError, ReachableRoots, SymbolCollectOpts,
    map_expr_children, map_stmt_child_items,
};
use crate::limits::Limits;
use crate::lower::hir_build::{BlockMemberRewrite, HelperFnBody, HirBuilder};
use crate::result::{
    ProgramReflection, StorageBufferReflection, UniformBlockKind, UniformBlockReflection,
    UniformFieldReflection, UsedResources,
};
use crate::sema::layout::{
    layout_struct, make_host_type, materialize_type_layout, query_type_layout,
    replace_f64_with_u32_padding, try_encode_const_std140,
};
use crate::span::{SourceMap, Span};
use crate::stage::{StageKind, StageMask};
use crate::sym::{BuiltinVar, ConstValue, ScopeId, Symbol, SymbolId, SymbolKind};
use crate::types::{
    ArraySize, LayoutRule, ScalarTy, StructDef, StructFieldTy, Type, TypeArena, TypeEqOpts, TypeId,
    VecSize,
};

struct LowerState<'a> {
    program: &'a mut TypedProgram,
    reflection: &'a mut ProgramReflection,
    used: &'a mut UsedResources,
    env: &'a Environment,
    limits: &'a Limits,
    allow_extra_resource: Option<&'a dyn Fn(&str) -> bool>,
    diags: &'a mut DiagnosticBag,
    synthetic_blocks: BTreeSet<(StageKind, SymbolId)>,
    bool_i32_blocks: BTreeSet<(StageKind, SymbolId)>,
    layout_changed_blocks: BTreeSet<(StageKind, SymbolId)>,
}

struct BlockReflReq<'a> {
    limits: &'a Limits,
    span: Span,
    source_map: &'a SourceMap,
    stage: StageKind,
}

pub(crate) fn lower_uniforms_and_buffers(
    program: &mut TypedProgram,
    reflection: &mut ProgramReflection,
    used: &mut UsedResources,
    env: &Environment,
    limits: &Limits,
    allow_extra_resource: Option<&dyn Fn(&str) -> bool>,
    diags: &mut DiagnosticBag,
) {
    let mut state = LowerState {
        program,
        reflection,
        used,
        env,
        limits,
        allow_extra_resource,
        diags,
        synthetic_blocks: BTreeSet::new(),
        bool_i32_blocks: BTreeSet::new(),
        layout_changed_blocks: BTreeSet::new(),
    };

    for stage in state.program.stages.values_mut() {
        HirBuilder::new(stage).normalize_block_members(BlockMemberRewrite::UniformAndStorage);
    }

    for stage in state.program.stages.values_mut() {
        apply_const_overrides(stage, &state.env.uniforms.const_overrides, state.diags);
        apply_matrix_aliases(
            stage,
            &state.env.uniforms.matrix_aliases,
            state.env.glsl_limits.max_texture_coords,
            state.diags,
        );
        let reachable = collect_reachable_symbols(stage, state.diags);
        apply_legacy_loose_members(stage, state.env, state.limits, &reachable, state.diags);
    }

    apply_route_groups(&mut state);
    pack_loose_uniforms(&mut state);
    lower_explicit_uniform_blocks(&mut state);
    lower_storage_blocks(&mut state);

    let stage_kinds: Vec<StageKind> = state.program.stages.keys().copied().collect();
    for stage_kind in stage_kinds {
        if let Some(stage) = state.program.stages.get_mut(&stage_kind) {
            lower_buffer_bools_in_stage(
                stage,
                stage_kind,
                state.env,
                state.limits,
                &state.bool_i32_blocks,
                &state.layout_changed_blocks,
                state.diags,
            );
        }
    }
}

fn type_matches_value_ty(ty: TypeId, expected: ValueTy, types: &TypeArena) -> bool {
    match (types.get(ty), expected) {
        (Type::Scalar(a), ValueTy::Scalar(b)) => *a == b,
        (
            Type::Vector {
                scalar: sa,
                size: na,
            },
            ValueTy::Vec(sb, nb),
        ) => *sa == sb && *na == nb,
        (
            Type::Matrix {
                scalar: sa,
                cols: ca,
                rows: ra,
            },
            ValueTy::Mat(sb, cb, rb),
        ) => *sa == sb && *ca == cb && *ra == rb,
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn lower_block_f64_if_unsupported(
    stage: &mut TypedStage,
    kind_label: &str,
    block_name: &str,
    sym_ty: TypeId,
    sym_span: Span,
    is_used: bool,
    float64_enabled: bool,
    type_depth_cap: usize,
    diags: &mut DiagnosticBag,
) -> TypeId {
    if !float64_enabled
        && stage
            .types
            .contains_scalar(sym_ty, ScalarTy::F64, type_depth_cap)
    {
        if is_used {
            diags.stage_error(
                stage,
                DiagCode::UnsupportedFeature,
                Some(sym_span),
                format!(
                    "{kind_label} `{block_name}` uses 64-bit `double`, which requires FLOAT64 capability"
                ),
            );
        }
        replace_f64_with_u32_padding(sym_ty, &mut stage.types, 0, type_depth_cap).0
    } else {
        sym_ty
    }
}

fn zero_scalar_const(scalar: ScalarTy) -> ConstValue {
    match scalar {
        ScalarTy::Bool => ConstValue::Bool(false),
        ScalarTy::I32 => ConstValue::I32(0),
        ScalarTy::U32 => ConstValue::U32(0),
        ScalarTy::F32 => ConstValue::F32(0.0),
        ScalarTy::F64 => ConstValue::F64(0.0),
    }
}

fn adapt_const_value(
    val: &ConstValue,
    target_ty: TypeId,
    types: &mut TypeArena,
    depth: usize,
    max_depth: usize,
) -> Option<ConstValue> {
    if depth > max_depth {
        return None;
    }
    match types.get(target_ty).clone() {
        Type::Scalar(scalar) => adapt_scalar_const(val, scalar),
        Type::Vector { scalar, size } => {
            let n = size.count() as usize;
            match val {
                ConstValue::Composite { elements, .. } if elements.len() == n => {
                    let mut out = Vec::with_capacity(n);
                    for e in elements {
                        out.push(adapt_scalar_const(e, scalar)?);
                    }
                    Some(ConstValue::Composite {
                        ty: target_ty,
                        elements: out,
                    })
                }
                scalar_val => {
                    let s = adapt_scalar_const(scalar_val, scalar)?;
                    Some(ConstValue::Composite {
                        ty: target_ty,
                        elements: vec![s; n],
                    })
                }
            }
        }
        Type::Matrix { scalar, cols, rows } => {
            let c = cols.count() as usize;
            let r = rows.count() as usize;
            let col_ty = types.intern(Type::Vector { scalar, size: rows });
            match val {
                ConstValue::Composite { elements, .. } if elements.len() == c => {
                    let mut out = Vec::with_capacity(c);
                    for e in elements {
                        out.push(adapt_const_value(e, col_ty, types, depth + 1, max_depth)?);
                    }
                    Some(ConstValue::Composite {
                        ty: target_ty,
                        elements: out,
                    })
                }
                ConstValue::Composite { elements, .. } if elements.len() == c * r => {
                    let mut out = Vec::with_capacity(c);
                    for col_idx in 0..c {
                        let mut col_out = Vec::with_capacity(r);
                        for row_idx in 0..r {
                            col_out.push(adapt_scalar_const(
                                &elements[col_idx * r + row_idx],
                                scalar,
                            )?);
                        }
                        out.push(ConstValue::Composite {
                            ty: col_ty,
                            elements: col_out,
                        });
                    }
                    Some(ConstValue::Composite {
                        ty: target_ty,
                        elements: out,
                    })
                }
                scalar_val => {
                    let diag = adapt_scalar_const(scalar_val, scalar)?;
                    let zero = zero_scalar_const(scalar);
                    let mut out = Vec::with_capacity(c);
                    for col_idx in 0..c {
                        let mut col_out = Vec::with_capacity(r);
                        for row_idx in 0..r {
                            col_out.push(if col_idx == row_idx {
                                diag.clone()
                            } else {
                                zero.clone()
                            });
                        }
                        out.push(ConstValue::Composite {
                            ty: col_ty,
                            elements: col_out,
                        });
                    }
                    Some(ConstValue::Composite {
                        ty: target_ty,
                        elements: out,
                    })
                }
            }
        }
        Type::Array {
            elem,
            size: ArraySize::Constant(n),
            ..
        } => {
            let ConstValue::Composite { elements, .. } = val else {
                return None;
            };
            if elements.len() != n as usize {
                return None;
            }
            let mut out = Vec::with_capacity(elements.len());
            for e in elements {
                out.push(adapt_const_value(e, elem, types, depth + 1, max_depth)?);
            }
            Some(ConstValue::Composite {
                ty: target_ty,
                elements: out,
            })
        }
        Type::Struct(def) => {
            let ConstValue::Composite { elements, .. } = val else {
                return None;
            };
            if elements.len() != def.fields.len() {
                return None;
            }
            let mut out = Vec::with_capacity(elements.len());
            for (e, f) in elements.iter().zip(&def.fields) {
                out.push(adapt_const_value(e, f.ty, types, depth + 1, max_depth)?);
            }
            Some(ConstValue::Composite {
                ty: target_ty,
                elements: out,
            })
        }
        _ => None,
    }
}

fn adapt_scalar_const(val: &ConstValue, scalar: ScalarTy) -> Option<ConstValue> {
    match scalar {
        ScalarTy::Bool => match val {
            ConstValue::Bool(b) => Some(ConstValue::Bool(*b)),
            ConstValue::I32(v) => Some(ConstValue::Bool(*v != 0)),
            ConstValue::U32(v) => Some(ConstValue::Bool(*v != 0)),
            _ => None,
        },
        ScalarTy::I32 => match val {
            ConstValue::I32(v) => Some(ConstValue::I32(*v)),
            ConstValue::U32(v) => Some(ConstValue::I32(*v as i32)),
            ConstValue::Bool(b) => Some(ConstValue::I32(i32::from(*b))),
            _ => None,
        },
        ScalarTy::U32 => match val {
            ConstValue::U32(v) => Some(ConstValue::U32(*v)),
            ConstValue::I32(v) => Some(ConstValue::U32(*v as u32)),
            ConstValue::Bool(b) => Some(ConstValue::U32(u32::from(*b))),
            _ => None,
        },
        ScalarTy::F32 => match val {
            ConstValue::F32(v) if v.is_finite() => Some(ConstValue::F32(*v)),
            ConstValue::I32(v) => Some(ConstValue::F32(*v as f32)),
            ConstValue::U32(v) => Some(ConstValue::F32(*v as f32)),
            ConstValue::Bool(b) => Some(ConstValue::F32(if *b { 1.0 } else { 0.0 })),
            _ => None,
        },
        ScalarTy::F64 => match val {
            ConstValue::F64(v) if v.is_finite() => Some(ConstValue::F64(*v)),
            ConstValue::F32(v) if v.is_finite() => Some(ConstValue::F64(f64::from(*v))),
            ConstValue::I32(v) => Some(ConstValue::F64(f64::from(*v))),
            ConstValue::U32(v) => Some(ConstValue::F64(f64::from(*v))),
            _ => None,
        },
    }
}

fn collect_reachable_symbols(stage: &TypedStage, diags: &mut DiagnosticBag) -> BTreeSet<SymbolId> {
    match hir_walk::collect_reachable_symbols(
        stage,
        SymbolCollectOpts {
            roots: ReachableRoots::LiveFromEntryOrFallback,
            expand_block_members: BlockMemberExpand::UniformAndStorage,
            include_global_inits: true,
        },
    ) {
        Ok(syms) => syms,
        Err(err) => {
            err.report_for_stage(stage, None, None, diags);
            BTreeSet::new()
        }
    }
}

fn collect_stage_loose_uniforms(stage: &TypedStage) -> Vec<SymbolId> {
    let mut seen = BTreeSet::new();
    let mut result = Vec::new();
    for &sym_id in &stage.globals {
        if matches!(stage.symbols.symbols[sym_id].kind, SymbolKind::UniformLoose)
            && seen.insert(sym_id)
        {
            result.push(sym_id);
        }
    }
    for (sym_id, sym) in stage.symbols.symbols.iter() {
        if matches!(sym.kind, SymbolKind::UniformLoose) && seen.insert(sym_id) {
            result.push(sym_id);
        }
    }
    result
}

fn apply_const_overrides(
    stage: &mut TypedStage,
    overrides: &BTreeMap<String, ConstUniformValue>,
    diags: &mut DiagnosticBag,
) {
    if overrides.is_empty() {
        return;
    }
    let loose_syms = collect_stage_loose_uniforms(stage);
    let mut replaced: BTreeMap<SymbolId, ConstValue> = BTreeMap::new();
    for sym_id in loose_syms {
        let sym = &stage.symbols.symbols[sym_id];
        let Some(override_val) = overrides.get(&sym.name) else {
            continue;
        };
        let const_val = match override_val {
            ConstUniformValue::Float(v) => {
                if *stage.types.get(sym.ty) != Type::Scalar(ScalarTy::F32) {
                    continue;
                }
                if !v.is_finite() {
                    diags.stage_error(
                        stage,
                        DiagCode::NonFiniteConstExpr,
                        Some(sym.span),
                        format!(
                            "constant override for uniform `{}` must be finite, got {v}",
                            sym.name
                        ),
                    );
                    continue;
                }
                ConstValue::F32(*v)
            }
            ConstUniformValue::Int(v) => {
                if *stage.types.get(sym.ty) != Type::Scalar(ScalarTy::I32) {
                    continue;
                }
                ConstValue::I32(*v)
            }
            ConstUniformValue::Bool(v) => {
                if *stage.types.get(sym.ty) != Type::Scalar(ScalarTy::Bool) {
                    continue;
                }
                ConstValue::Bool(*v)
            }
        };
        replaced.insert(sym_id, const_val);
    }
    if replaced.is_empty() {
        return;
    }
    for (&sym_id, val) in &replaced {
        let sym = &mut stage.symbols.symbols[sym_id];
        sym.kind = SymbolKind::Const(val.clone());
        sym.const_init = Some(val.clone());
    }
    stage.globals.retain(|id| !replaced.contains_key(id));
    stage
        .global_inits
        .retain(|(id, _)| !replaced.contains_key(id));
    let expr_count = stage.exprs.len();
    for raw in 0..expr_count {
        let eid = HirExprId::from_raw(raw as u32);
        if let HirExprKind::Symbol(sym_id) = stage.exprs[eid].kind
            && let Some(val) = replaced.get(&sym_id)
        {
            stage.exprs[eid].kind = HirExprKind::Const(val.clone());
        }
    }
}

fn apply_matrix_aliases(
    stage: &mut TypedStage,
    aliases: &[MatrixAlias],
    max_texture_coords: i32,
    diags: &mut DiagnosticBag,
) {
    if aliases.is_empty() {
        return;
    }
    let loose_syms = collect_stage_loose_uniforms(stage);
    let mut removed_globals = BTreeSet::new();
    let mut index_zero_rewrites: BTreeMap<SymbolId, SymbolId> = BTreeMap::new();

    for sym_id in loose_syms {
        let (sym_name, sym_ty, sym_span) = {
            let sym = &stage.symbols.symbols[sym_id];
            (sym.name.clone(), sym.ty, sym.span)
        };
        let matched = aliases.iter().find(|alias| {
            alias.uniform_name == sym_name
                && (!alias.core_profile_only || !stage.version.is_compatibility())
                && (!alias.vertex_only || stage.stage == StageKind::Vertex)
                && type_matches_value_ty(sym_ty, alias.ty, &stage.types)
        });
        let Some(alias) = matched else {
            continue;
        };
        // WARN(spec-reading): textureMatrix aliases slot zero of the gl_MaxTextureCoords-sized compatibility array, GLSL 4.60 §§7.3.1, 7.4.1
        if alias.target_builtin == BuiltinVar::TextureMatrix
            && matches!(stage.types.get(sym_ty), Type::Matrix { .. })
        {
            let mut b = HirBuilder::new(stage);
            let builtin_sym = if let Some(id) = b.find_builtin(BuiltinVar::TextureMatrix) {
                b.ensure_global(id);
                id
            } else {
                if max_texture_coords <= 0 {
                    diags.stage_error(
                        b.stage,
                        DiagCode::InvalidArraySize,
                        Some(sym_span),
                        "gl_MaxTextureCoords must be positive to size gl_TextureMatrix",
                    );
                    continue;
                }
                let arr_ty = b.stage.types.intern(Type::Array {
                    elem: sym_ty,
                    size: ArraySize::Constant(max_texture_coords as u32),
                    stride: None,
                });
                b.symbol(
                    "gl_TextureMatrix",
                    arr_ty,
                    SymbolKind::Builtin(BuiltinVar::TextureMatrix),
                    Span::SYNTHETIC,
                )
            };
            index_zero_rewrites.insert(sym_id, builtin_sym);
        } else {
            let sym = &mut stage.symbols.symbols[sym_id];
            sym.kind = SymbolKind::Builtin(alias.target_builtin);
            sym.const_init = None;
        }
        removed_globals.insert(sym_id);
    }

    if removed_globals.is_empty() {
        return;
    }
    stage.globals.retain(|id| !removed_globals.contains(id));
    stage
        .global_inits
        .retain(|(id, _)| !removed_globals.contains(id));

    if !index_zero_rewrites.is_empty() {
        let mut b = HirBuilder::new(stage);
        let expr_count = b.stage.exprs.len();
        for raw in 0..expr_count {
            let eid = HirExprId::from_raw(raw as u32);
            if let HirExprKind::Symbol(sym_id) = b.stage.exprs[eid].kind
                && let Some(&builtin_sym) = index_zero_rewrites.get(&sym_id)
            {
                let span = b.stage.exprs[eid].span;
                let base = b.sym(builtin_sym, span);
                let index = b.const_i32(0, span);
                b.stage.exprs[eid].kind = HirExprKind::Index { base, index };
            }
        }
    }
}

fn apply_legacy_loose_members(
    stage: &mut TypedStage,
    env: &Environment,
    limits: &Limits,
    reachable: &BTreeSet<SymbolId>,
    diags: &mut DiagnosticBag,
) {
    if env.uniforms.legacy_loose_members.is_empty() {
        return;
    }
    let fixed_names: BTreeSet<&str> = env
        .uniforms
        .fixed_blocks
        .iter()
        .map(|nb| nb.name.as_str())
        .collect();

    let mut fixed_block_fields: BTreeMap<String, (SymbolId, u32, TypeId)> = BTreeMap::new();
    let mut other_block_fields: BTreeMap<String, (SymbolId, u32, TypeId)> = BTreeMap::new();
    for &gid in &stage.globals {
        let sym = &stage.symbols.symbols[gid];
        let SymbolKind::UniformBlock { block_name } = &sym.kind else {
            continue;
        };
        let Type::Struct(def) = stage.types.get(sym.ty) else {
            continue;
        };
        let target_map = if fixed_names.contains(block_name.as_str()) {
            &mut fixed_block_fields
        } else {
            &mut other_block_fields
        };
        for (idx, field) in def.fields.iter().enumerate() {
            target_map
                .entry(field.name.clone())
                .or_insert((gid, idx as u32, field.ty));
        }
    }

    let loose_syms = collect_stage_loose_uniforms(stage);
    let mut dropped = BTreeSet::new();
    let mut rewrites: BTreeMap<SymbolId, (SymbolId, u32)> = BTreeMap::new();
    let type_depth_cap = limits.max_type_depth.saturating_add(4);

    for sym_id in loose_syms {
        let (name, sym_ty, span) = {
            let sym = &stage.symbols.symbols[sym_id];
            (sym.name.clone(), sym.ty, sym.span)
        };
        if !env.uniforms.legacy_loose_members.contains(&name) {
            continue;
        }
        if let Some(&(block, field_index, field_ty)) = fixed_block_fields
            .get(&name)
            .or_else(|| other_block_fields.get(&name))
        {
            if !TypeArena::types_equal_with(
                &stage.types,
                sym_ty,
                &stage.types,
                field_ty,
                TypeEqOpts::STRUCTURAL,
                type_depth_cap,
            ) {
                diags.stage_error(
                    stage,
                    DiagCode::TypeMismatch,
                    Some(span),
                    format!(
                        "legacy loose uniform `{name}` type does not match its uniform block member"
                    ),
                );
                dropped.insert(sym_id);
                continue;
            }
            rewrites.insert(sym_id, (block, field_index));
            dropped.insert(sym_id);
        } else if !reachable.contains(&sym_id) {
            dropped.insert(sym_id);
        } else if env.uniforms.pack_loose_into.is_none() {
            diags.stage_error(
                stage,
                DiagCode::UndeclaredResource,
                Some(span),
                format!("uniform `{name}` outside a block"),
            );
            dropped.insert(sym_id);
        }
    }

    if dropped.is_empty() {
        return;
    }
    stage.globals.retain(|id| !dropped.contains(id));
    stage.global_inits.retain(|(id, _)| !dropped.contains(id));

    for (&sym_id, &(block, field_index)) in &rewrites {
        stage.symbols.symbols[sym_id].kind = SymbolKind::UniformBlockMember { block, field_index };
    }
    HirBuilder::new(stage).rewrite_member_symbols_to_fields(&rewrites);
}

struct SyntheticUboSpec<'a> {
    block_name: &'a str,
    set: u32,
    binding: u32,
    bool_as_i32: bool,
    mark_used: bool,
}

#[allow(clippy::too_many_arguments)]
fn install_synthetic_std140_block(
    stage: &mut TypedStage,
    sk: StageKind,
    spec: SyntheticUboSpec<'_>,
    fields: Vec<StructFieldTy>,
    rewrites: &BTreeMap<SymbolId, u32>,
    limits: &Limits,
    diags: &mut DiagnosticBag,
    synthetic_blocks: &mut BTreeSet<(StageKind, SymbolId)>,
    bool_i32_blocks: &mut BTreeSet<(StageKind, SymbolId)>,
    used: &mut UsedResources,
) {
    // WARN(spec-reading): routed and packed loose uniforms are synthesized into a std140 UBO and rewritten to field accesses, no rule found
    let mut stage_def = StructDef {
        name: Some(spec.block_name.to_owned()),
        fields,
        layout: Some(LayoutRule::Std140),
        size: 0,
        align: 16,
        is_interface_block: true,
    };
    // layout_struct always pushes Severity::Error on Err(()); stage_def is post-error recovery only.
    let _ = layout_struct(
        &mut stage_def,
        LayoutRule::Std140,
        false,
        &mut stage.types,
        limits,
        Span::SYNTHETIC,
        Some(&stage.source_map),
        Some(sk),
        diags,
    );
    let block_ty = stage.types.intern(Type::Struct(stage_def));
    let mut sym = Symbol::new(
        spec.block_name,
        block_ty,
        SymbolKind::UniformBlock {
            block_name: spec.block_name.to_owned(),
        },
        Span::SYNTHETIC,
    );
    sym.binding.set = Some(spec.set);
    sym.binding.binding = Some(spec.binding);
    let block_sym = HirBuilder::new(stage).global(sym);
    synthetic_blocks.insert((sk, block_sym));
    if spec.bool_as_i32 {
        bool_i32_blocks.insert((sk, block_sym));
    }

    let mut member_map: BTreeMap<SymbolId, (SymbolId, u32)> = BTreeMap::new();
    for (&sym_id, &field_index) in rewrites {
        stage.symbols.symbols[sym_id].kind = SymbolKind::UniformBlockMember {
            block: block_sym,
            field_index,
        };
        stage.symbols.symbols[sym_id].const_init = None;
        member_map.insert(sym_id, (block_sym, field_index));
    }
    stage.globals.retain(|id| !rewrites.contains_key(id));
    stage
        .global_inits
        .retain(|(id, _)| !rewrites.contains_key(id));

    HirBuilder::new(stage).rewrite_member_symbols_to_fields(&member_map);
    register_missing_block_member_symbols(stage, block_sym, block_ty);

    if spec.mark_used {
        used.sets.insert(spec.set);
        used.bindings
            .entry((spec.set, spec.binding))
            .or_default()
            .insert(sk);
        used.uniform_blocks.insert(spec.block_name.to_owned());
    }
}

fn apply_route_groups(state: &mut LowerState<'_>) {
    let stage_kinds: Vec<StageKind> = state.program.stages.keys().copied().collect();
    let type_depth_cap = state.limits.max_type_depth.saturating_add(4);

    for group in &state.env.uniforms.route_groups {
        let mut stage_matches: BTreeMap<StageKind, BTreeMap<SymbolId, u32>> = BTreeMap::new();
        let mut any_stage_matched = false;

        for &sk in &stage_kinds {
            let Some(stage) = state.program.stages.get(&sk) else {
                continue;
            };
            let loose_syms = collect_stage_loose_uniforms(stage);
            let mut matches = BTreeMap::new();
            for sym_id in loose_syms {
                let sym = &stage.symbols.symbols[sym_id];
                if let Some((idx, (_, expected_ty))) = group
                    .members
                    .iter()
                    .enumerate()
                    .find(|(_, (mname, _))| *mname == sym.name)
                    && type_matches_value_ty(sym.ty, *expected_ty, &stage.types)
                {
                    matches.insert(sym_id, idx as u32);
                }
            }
            if !matches.is_empty() {
                any_stage_matched = true;
                stage_matches.insert(sk, matches);
            }
        }

        if !any_stage_matched {
            continue;
        }

        let mut refl_fields = Vec::with_capacity(group.members.len());
        let mut refl_struct_fields = Vec::with_capacity(group.members.len());
        let mut refl_declared_tys = Vec::with_capacity(group.members.len());
        let mut refl_promoted = Vec::with_capacity(group.members.len());

        for (name, val_ty) in &group.members {
            let declared_ty = state.reflection.types.intern_value_ty(*val_ty);
            let (raw_stored_ty, promoted) = make_host_type(
                declared_ty,
                ScalarTy::U32,
                &mut state.reflection.types,
                0,
                type_depth_cap,
            );
            refl_declared_tys.push(declared_ty);
            refl_promoted.push(promoted);
            refl_struct_fields.push(StructFieldTy::plain(name.clone(), raw_stored_ty));
        }

        let mut refl_def = StructDef {
            name: Some(group.block_name.clone()),
            fields: refl_struct_fields,
            layout: Some(LayoutRule::Std140),
            size: 0,
            align: 16,
            is_interface_block: true,
        };
        // WARN(spec-reading): program-wide route-group reflection layout errors report stage=None and source_map=None with Span::SYNTHETIC, no rule found
        let _ = layout_struct(
            &mut refl_def,
            LayoutRule::Std140,
            false,
            &mut state.reflection.types,
            state.limits,
            Span::SYNTHETIC,
            None,
            None,
            state.diags,
        );

        for (i, field) in refl_def.fields.iter().enumerate() {
            let field_size = query_type_layout(
                field.ty,
                LayoutRule::Std140,
                false,
                &state.reflection.types,
                state.limits.max_type_depth,
            )
            .map_or(0, |l| l.size);
            refl_fields.push(UniformFieldReflection {
                name: field.name.clone(),
                declared_ty: refl_declared_tys[i],
                stored_ty: field.ty,
                offset: field.offset.unwrap_or(0),
                size: field_size,
                is_bool_promoted: refl_promoted[i],
            });
        }

        let mut used_stages = StageMask::EMPTY;

        for &sk in &stage_kinds {
            let Some(matches) = stage_matches.get(&sk) else {
                continue;
            };
            let Some(stage) = state.program.stages.get_mut(&sk) else {
                continue;
            };
            let reachable = collect_reachable_symbols(stage, state.diags);
            let is_stage_used = matches.keys().any(|sid| reachable.contains(sid));

            let stage_struct_fields = group
                .members
                .iter()
                .map(|(name, val_ty)| {
                    let ty = stage.types.intern_value_ty(*val_ty);
                    StructFieldTy::plain(name.clone(), ty)
                })
                .collect();

            install_synthetic_std140_block(
                stage,
                sk,
                SyntheticUboSpec {
                    block_name: &group.block_name,
                    set: group.set,
                    binding: group.binding,
                    bool_as_i32: false,
                    mark_used: is_stage_used,
                },
                stage_struct_fields,
                matches,
                state.limits,
                state.diags,
                &mut state.synthetic_blocks,
                &mut state.bool_i32_blocks,
                state.used,
            );

            if is_stage_used {
                used_stages.insert(sk);
            }
        }

        let byte_size = refl_def.size;
        state
            .reflection
            .uniform_blocks
            .push(UniformBlockReflection {
                name: group.block_name.clone(),
                kind: UniformBlockKind::RouteGroup,
                set: group.set,
                binding: group.binding,
                byte_size,
                fields: refl_fields,
                initial_values: vec![0u8; byte_size as usize],
                stages: used_stages,
            });
    }
}

struct LooseUniformRecord {
    declared_ty: TypeId,
    stage_syms: Vec<(StageKind, SymbolId)>,
    defaults: Vec<(StageKind, SymbolId, ConstValue, Span)>,
}

fn pack_loose_uniforms(state: &mut LowerState<'_>) {
    let stage_kinds: Vec<StageKind> = state.program.stages.keys().copied().collect();

    let Some(cfg) = &state.env.uniforms.pack_loose_into else {
        for &sk in &stage_kinds {
            let Some(stage) = state.program.stages.get_mut(&sk) else {
                continue;
            };
            let loose_syms = collect_stage_loose_uniforms(stage);
            let mut drop_set = BTreeSet::new();
            for sym_id in loose_syms {
                let sym = &stage.symbols.symbols[sym_id];
                state.diags.stage_error(
                    stage,
                    DiagCode::UndeclaredResource,
                    Some(sym.span),
                    format!(
                        "loose uniform `{}` is not allowed without a uniform block",
                        sym.name
                    ),
                );
                drop_set.insert(sym_id);
            }
            if !drop_set.is_empty() {
                stage.globals.retain(|id| !drop_set.contains(id));
                stage.global_inits.retain(|(id, _)| !drop_set.contains(id));
            }
        }
        return;
    };

    let mut records: BTreeMap<String, LooseUniformRecord> = BTreeMap::new();
    let mut fixed_order_names: Vec<(String, TypeId)> = Vec::new();
    let mut fixed_name_set: BTreeSet<String> = BTreeSet::new();

    for pf in &cfg.prefix_fields {
        if fixed_name_set.insert(pf.name.clone()) {
            let ty = state.reflection.types.intern_value_ty(pf.ty);
            fixed_order_names.push((pf.name.clone(), ty));
        }
    }
    for (name, val_ty) in &cfg.required_fields {
        if fixed_name_set.insert(name.clone()) {
            let ty = state.reflection.types.intern_value_ty(*val_ty);
            fixed_order_names.push((name.clone(), ty));
        }
    }

    for (name, ty) in &fixed_order_names {
        records.insert(
            name.clone(),
            LooseUniformRecord {
                declared_ty: *ty,
                stage_syms: Vec::new(),
                defaults: Vec::new(),
            },
        );
    }

    let type_depth_cap = state.limits.max_type_depth.saturating_add(4);
    let mut stage_reachable: BTreeMap<StageKind, BTreeSet<SymbolId>> = BTreeMap::new();
    for &sk in &stage_kinds {
        let Some(stage) = state.program.stages.get_mut(&sk) else {
            continue;
        };
        stage_reachable.insert(sk, collect_reachable_symbols(stage, state.diags));
        let loose_syms = collect_stage_loose_uniforms(stage);
        let loose_set: BTreeSet<SymbolId> = loose_syms.iter().copied().collect();

        // Uniforms cannot have runtime initializers in main; report and strip any hoisted ones.
        let mut non_const_inits = BTreeSet::new();
        stage.global_inits.retain(|(sid, _)| {
            if loose_set.contains(sid) {
                non_const_inits.insert(*sid);
                false
            } else {
                true
            }
        });

        let mut import_cache = BTreeMap::new();
        for sym_id in loose_syms {
            let (name, ty, span, const_init) = {
                let sym = &stage.symbols.symbols[sym_id];
                (sym.name.clone(), sym.ty, sym.span, sym.const_init.clone())
            };
            if non_const_inits.contains(&sym_id) && const_init.is_none() {
                state.diags.stage_error(
                    stage,
                    DiagCode::UniformDefaultNonConst,
                    Some(span),
                    format!("uniform `{name}` has a non-constant initializer"),
                );
            }
            if let Some(rec) = records.get_mut(&name) {
                if !TypeArena::types_equal_with(
                    &state.reflection.types,
                    rec.declared_ty,
                    &stage.types,
                    ty,
                    TypeEqOpts::STRUCTURAL,
                    type_depth_cap,
                ) {
                    state.diags.stage_error(
                        stage,
                        DiagCode::CrossStageTypeMismatch,
                        Some(span),
                        format!("uniform `{name}` has conflicting types across stages"),
                    );
                    continue;
                }
                rec.stage_syms.push((sk, sym_id));
                if let Some(val) = const_init {
                    rec.defaults.push((sk, sym_id, val, span));
                }
            } else {
                let Ok(refl_ty) = state.reflection.types.import_from(
                    &stage.types,
                    ty,
                    &mut import_cache,
                    type_depth_cap,
                ) else {
                    state.diags.stage_error(
                        stage,
                        DiagCode::TypeDepthExceeded,
                        Some(span),
                        format!("uniform `{name}` type nesting exceeds maximum depth"),
                    );
                    continue;
                };
                let mut defaults = Vec::new();
                if let Some(val) = const_init {
                    defaults.push((sk, sym_id, val, span));
                }
                records.insert(
                    name,
                    LooseUniformRecord {
                        declared_ty: refl_ty,
                        stage_syms: vec![(sk, sym_id)],
                        defaults,
                    },
                );
            }
        }
    }

    let mut ordered_names: Vec<String> = Vec::with_capacity(records.len());
    for (name, _) in &fixed_order_names {
        ordered_names.push(name.clone());
    }
    for name in records.keys() {
        if !fixed_name_set.contains(name) {
            ordered_names.push(name.clone());
        }
    }

    if ordered_names.is_empty() {
        return;
    }

    let bool_scalar = if cfg.bool_as_i32 {
        ScalarTy::I32
    } else {
        ScalarTy::U32
    };
    let float64_enabled = state
        .env
        .capabilities
        .contains(naga::valid::Capabilities::FLOAT64);

    let mut refl_struct_fields = Vec::with_capacity(ordered_names.len());
    let mut refl_declared_tys = Vec::with_capacity(ordered_names.len());
    let mut refl_promoted = Vec::with_capacity(ordered_names.len());
    let mut refl_f64_replaced = Vec::with_capacity(ordered_names.len());
    let mut used_in_any_stage = Vec::with_capacity(ordered_names.len());

    for name in &ordered_names {
        let rec = &records[name];
        let declared_ty = rec.declared_ty;
        let (mut raw_stored_ty, promoted) = make_host_type(
            declared_ty,
            bool_scalar,
            &mut state.reflection.types,
            0,
            type_depth_cap,
        );
        let is_used_any_stage = rec
            .stage_syms
            .iter()
            .any(|(sk, sym_id)| stage_reachable.get(sk).is_some_and(|r| r.contains(sym_id)));
        let mut f64_replaced = false;
        if !float64_enabled
            && state
                .reflection
                .types
                .contains_scalar(raw_stored_ty, ScalarTy::F64, type_depth_cap)
        {
            if is_used_any_stage {
                for &(sk, sym_id) in &rec.stage_syms {
                    if stage_reachable
                        .get(&sk)
                        .is_some_and(|r| r.contains(&sym_id))
                        && let Some(stage) = state.program.stages.get(&sk)
                    {
                        let span = stage.symbols.symbols[sym_id].span;
                        state.diags.stage_error(
                            stage,
                            DiagCode::UnsupportedFeature,
                            Some(span),
                            format!(
                                "uniform `{name}` uses 64-bit `double`, which requires FLOAT64 capability"
                            ),
                        );
                    }
                }
            }
            let (padded_ty, changed) = replace_f64_with_u32_padding(
                raw_stored_ty,
                &mut state.reflection.types,
                0,
                type_depth_cap,
            );
            raw_stored_ty = padded_ty;
            f64_replaced = changed;
        }
        refl_declared_tys.push(declared_ty);
        refl_promoted.push(promoted);
        refl_f64_replaced.push(f64_replaced);
        used_in_any_stage.push(is_used_any_stage);
        refl_struct_fields.push(StructFieldTy::plain(name.clone(), raw_stored_ty));
    }

    // WARN(spec-reading): packed loose uniforms use std140 layout ordered as prefix_fields, required_fields, then sorted shader uniforms, no rule found
    let mut refl_def = StructDef {
        name: Some(cfg.block_name.clone()),
        fields: refl_struct_fields,
        layout: Some(LayoutRule::Std140),
        size: 0,
        align: 16,
        is_interface_block: true,
    };
    // WARN(spec-reading): program-wide packed-uniform reflection layout errors report stage=None and source_map=None with Span::SYNTHETIC, no rule found
    let _ = layout_struct(
        &mut refl_def,
        LayoutRule::Std140,
        false,
        &mut state.reflection.types,
        state.limits,
        Span::SYNTHETIC,
        None,
        None,
        state.diags,
    );

    let byte_size = refl_def.size;
    let mut initial_values = vec![0u8; byte_size as usize];
    let mut refl_fields = Vec::with_capacity(ordered_names.len());

    for (idx, name) in ordered_names.iter().enumerate() {
        let offset = refl_def.fields[idx].offset.unwrap_or(0);
        let stored_ty = refl_def.fields[idx].ty;
        let field_size = query_type_layout(
            stored_ty,
            LayoutRule::Std140,
            false,
            &state.reflection.types,
            state.limits.max_type_depth,
        )
        .map_or(0, |l| l.size);

        let rec = &records[name];
        let mut first_bytes: Option<Vec<u8>> = None;
        for (sk, _, val, span) in &rec.defaults {
            let stage_opt = state.program.stages.get(sk);
            let source_map = stage_opt.map(|s| &s.source_map);
            if refl_f64_replaced[idx] {
                if !used_in_any_stage[idx]
                    && let Some(stage) = stage_opt
                {
                    state.diags.stage_warning(
                        stage,
                        DiagCode::UniformDefaultNonConst,
                        Some(*span),
                        format!(
                            "uniform `{name}` is unused and uses 64-bit `double` without FLOAT64; using zero"
                        ),
                    );
                }
                continue;
            }
            let Some(adapted) = adapt_const_value(
                val,
                stored_ty,
                &mut state.reflection.types,
                0,
                type_depth_cap,
            ) else {
                state.diags.error(
                    DiagCode::UniformDefaultNonConst,
                    Some(*sk),
                    source_map,
                    Some(*span),
                    format!("uniform `{name}` has an unsupported constant initializer"),
                );
                continue;
            };
            let mut scratch = vec![0u8; field_size as usize];
            if let Err(err) =
                try_encode_const_std140(&adapted, stored_ty, &state.reflection.types, &mut scratch)
            {
                state.diags.error(
                    DiagCode::InternalError,
                    Some(*sk),
                    source_map,
                    Some(*span),
                    format!("failed to encode initial value for uniform `{name}`: {err}"),
                );
                continue;
            }
            if let Some(prev) = &first_bytes {
                if *prev != scratch {
                    state.diags.error(
                        DiagCode::UniformDefaultMismatch,
                        Some(*sk),
                        source_map,
                        Some(*span),
                        format!("uniform `{name}` has conflicting initial values across stages"),
                    );
                }
            } else {
                let start = offset as usize;
                let end = start.saturating_add(scratch.len());
                if end <= initial_values.len() {
                    initial_values[start..end].copy_from_slice(&scratch);
                }
                first_bytes = Some(scratch);
            }
        }

        refl_fields.push(UniformFieldReflection {
            name: name.clone(),
            declared_ty: refl_declared_tys[idx],
            stored_ty,
            offset,
            size: field_size,
            is_bool_promoted: refl_promoted[idx],
        });
    }

    let always_emit = !cfg.prefix_fields.is_empty() || !cfg.required_fields.is_empty();
    let mut block_stages = StageMask::EMPTY;

    for &sk in &stage_kinds {
        let mut stage_rewrites: BTreeMap<SymbolId, u32> = BTreeMap::new();
        for (idx, name) in ordered_names.iter().enumerate() {
            for &(sym_sk, sym_id) in &records[name].stage_syms {
                if sym_sk == sk {
                    stage_rewrites.insert(sym_id, idx as u32);
                }
            }
        }
        if !always_emit && stage_rewrites.is_empty() {
            continue;
        }

        let Some(stage) = state.program.stages.get_mut(&sk) else {
            continue;
        };

        // Build logical block type first so Phase 4 lowers bool fields uniformly while keeping unsupported f64 fields as u32 padding.
        let mut stage_fields = Vec::with_capacity(ordered_names.len());
        let mut import_cache = BTreeMap::new();
        for (idx, name) in ordered_names.iter().enumerate() {
            let src_ty = if refl_f64_replaced[idx] {
                refl_def.fields[idx].ty
            } else {
                refl_declared_tys[idx]
            };
            let Ok(declared_ty) = stage.types.import_from(
                &state.reflection.types,
                src_ty,
                &mut import_cache,
                type_depth_cap,
            ) else {
                state.diags.stage_error(
                    stage,
                    DiagCode::TypeDepthExceeded,
                    None,
                    format!("uniform `{name}` type nesting exceeds maximum depth"),
                );
                continue;
            };
            // materialize_type_layout pushes Severity::Error on None; declared_ty is post-error recovery only.
            let laid_out_ty = materialize_type_layout(
                declared_ty,
                LayoutRule::Std140,
                false,
                &mut stage.types,
                state.limits,
                state.diags,
                Span::SYNTHETIC,
                sk,
                &stage.source_map,
            )
            .map_or(declared_ty, |(ty, _)| ty);
            stage_fields.push(StructFieldTy::plain(name.clone(), laid_out_ty));
        }

        install_synthetic_std140_block(
            stage,
            sk,
            SyntheticUboSpec {
                block_name: &cfg.block_name,
                set: cfg.set,
                binding: cfg.binding,
                bool_as_i32: cfg.bool_as_i32,
                mark_used: true,
            },
            stage_fields,
            &stage_rewrites,
            state.limits,
            state.diags,
            &mut state.synthetic_blocks,
            &mut state.bool_i32_blocks,
            state.used,
        );

        block_stages.insert(sk);
    }

    state
        .reflection
        .uniform_blocks
        .push(UniformBlockReflection {
            name: cfg.block_name.clone(),
            kind: UniformBlockKind::PackedLoose,
            set: cfg.set,
            binding: cfg.binding,
            byte_size,
            fields: refl_fields,
            initial_values,
            stages: block_stages,
        });
}

fn register_missing_block_member_symbols(
    stage: &mut TypedStage,
    block_sym: SymbolId,
    block_ty: TypeId,
) {
    let Type::Struct(def) = stage.types.get(block_ty).clone() else {
        return;
    };
    let existing_members: BTreeSet<u32> = stage
        .symbols
        .symbols
        .iter()
        .filter_map(|(_, s)| match s.kind {
            SymbolKind::UniformBlockMember { block, field_index } if block == block_sym => {
                Some(field_index)
            }
            _ => None,
        })
        .collect();

    for (idx, field) in def.fields.iter().enumerate() {
        let field_index = idx as u32;
        if existing_members.contains(&field_index) {
            continue;
        }
        let member_sym = stage.symbols.symbols.alloc(Symbol::new(
            field.name.clone(),
            field.ty,
            SymbolKind::UniformBlockMember {
                block: block_sym,
                field_index,
            },
            Span::SYNTHETIC,
        ));
        if !stage.symbols.scopes.is_empty() {
            let root = ScopeId::from_raw(0);
            stage.symbols.scopes[root]
                .values
                .entry(field.name.clone())
                .or_insert(member_sym);
        }
    }
}

fn collect_reserved_bindings(
    env: &Environment,
    used: &UsedResources,
    reflection: &ProgramReflection,
) -> BTreeSet<(u32, u32)> {
    let mut reserved = BTreeSet::new();
    for &key in used.bindings.keys() {
        reserved.insert(key);
    }
    for nb in &env.uniforms.fixed_blocks {
        reserved.insert((nb.set, nb.binding));
    }
    if let Some(cfg) = &env.uniforms.pack_loose_into {
        reserved.insert((cfg.set, cfg.binding));
    }
    for rg in &env.uniforms.route_groups {
        reserved.insert((rg.set, rg.binding));
    }
    if let Some((set, binding, _)) = env.uniforms.push_constant_binding {
        reserved.insert((set, binding));
    }
    for nb in &env.samplers.fixed_samplers {
        reserved.insert((nb.set, nb.binding));
        reserved.insert((nb.set, nb.binding.saturating_add(1)));
    }
    for nb in &env.samplers.fixed_texel_buffers {
        reserved.insert((nb.set, nb.binding));
    }
    for nb in &env.images.fixed_images {
        reserved.insert((nb.set, nb.binding));
    }
    for nb in &env.buffers.fixed_buffers {
        reserved.insert((nb.set, nb.binding));
    }
    if let Some(gf) = &env.geometry {
        reserved.insert((gf.vertex_pull_set, gf.vertex_pull_binding));
    }
    for ub in &reflection.uniform_blocks {
        reserved.insert((ub.set, ub.binding));
    }
    for sb in &reflection.storage_buffers {
        reserved.insert((sb.set, sb.binding));
    }
    reserved
}

fn lower_explicit_uniform_blocks(state: &mut LowerState<'_>) {
    let stage_kinds: Vec<StageKind> = state.program.stages.keys().copied().collect();
    let fixed_map: BTreeMap<&str, (u32, u32)> = state
        .env
        .uniforms
        .fixed_blocks
        .iter()
        .map(|nb| (nb.name.as_str(), (nb.set, nb.binding)))
        .collect();

    let mut reserved = collect_reserved_bindings(state.env, state.used, state.reflection);
    let dyn_set = state.env.uniforms.dynamic_block_set;

    let mut dynamic_names: BTreeSet<String> = BTreeSet::new();
    for &sk in &stage_kinds {
        let Some(stage) = state.program.stages.get(&sk) else {
            continue;
        };
        for &gid in &stage.globals {
            if state.synthetic_blocks.contains(&(sk, gid)) {
                continue;
            }
            let sym = &stage.symbols.symbols[gid];
            let SymbolKind::UniformBlock { block_name } = &sym.kind else {
                continue;
            };
            if sym.is_push_constant || fixed_map.contains_key(block_name.as_str()) {
                continue;
            }
            if let Some(b) = sym.binding.binding {
                let s = sym.binding.set.unwrap_or(dyn_set);
                reserved.insert((s, b));
            } else {
                dynamic_names.insert(block_name.clone());
            }
        }
    }

    let mut dynamic_bindings: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    let mut next_binding = state.env.uniforms.dynamic_block_first_binding;
    for name in dynamic_names {
        while reserved.contains(&(dyn_set, next_binding)) {
            next_binding = next_binding.saturating_add(1);
        }
        dynamic_bindings.insert(name, (dyn_set, next_binding));
        reserved.insert((dyn_set, next_binding));
        next_binding = next_binding.saturating_add(1);
    }

    let mut refl_by_key: BTreeMap<(u32, u32, String), UniformBlockReflection> = BTreeMap::new();

    for &sk in &stage_kinds {
        let Some(stage) = state.program.stages.get_mut(&sk) else {
            continue;
        };
        let reachable = collect_reachable_symbols(stage, state.diags);
        let globals_snapshot = stage.globals.clone();

        for gid in globals_snapshot {
            if state.synthetic_blocks.contains(&(sk, gid)) {
                continue;
            }
            let (block_name, sym_ty, sym_span, sym_binding, is_push_constant) = {
                let sym = &stage.symbols.symbols[gid];
                let SymbolKind::UniformBlock { block_name } = &sym.kind else {
                    continue;
                };
                (
                    block_name.clone(),
                    sym.ty,
                    sym.span,
                    sym.binding,
                    sym.is_push_constant,
                )
            };

            let (kind, set, binding, push_max) = if is_push_constant {
                match state.env.uniforms.push_constant_binding {
                    Some((s, b, max_bytes)) => {
                        (UniformBlockKind::PushConstant, s, b, Some(max_bytes))
                    }
                    None => {
                        state.diags.stage_error(
                            stage,
                            DiagCode::UnsupportedFeature,
                            Some(sym_span),
                            format!("push constant block `{block_name}` is not supported"),
                        );
                        continue;
                    }
                }
            } else if let Some(&(s, b)) = fixed_map.get(block_name.as_str()) {
                (UniformBlockKind::Fixed, s, b, None)
            } else {
                if state.env.uniforms.reject_unknown_blocks
                    && !state.allow_extra_resource.is_some_and(|f| f(&block_name))
                {
                    state.diags.stage_error(
                        stage,
                        DiagCode::UndeclaredResource,
                        Some(sym_span),
                        format!("unknown uniform block `{block_name}`"),
                    );
                    continue;
                }
                let (s, b) = if let Some(b) = sym_binding.binding {
                    (sym_binding.set.unwrap_or(dyn_set), b)
                } else if let Some(&(s, b)) = dynamic_bindings.get(&block_name) {
                    (s, b)
                } else {
                    state.diags.stage_error(
                        stage,
                        DiagCode::InternalError,
                        Some(sym_span),
                        format!(
                            "missing dynamic binding assignment for uniform block `{block_name}`"
                        ),
                    );
                    continue;
                };
                (UniformBlockKind::Dynamic, s, b, None)
            };

            let is_used = reachable.contains(&gid);
            let float64_enabled = state
                .env
                .capabilities
                .contains(naga::valid::Capabilities::FLOAT64);
            let type_depth_cap = state.limits.max_type_depth.saturating_add(4);
            let effective_ty = lower_block_f64_if_unsupported(
                stage,
                "uniform block",
                &block_name,
                sym_ty,
                sym_span,
                is_used,
                float64_enabled,
                type_depth_cap,
                state.diags,
            );

            // WARN(spec-reading): top-level members already resolved the block default, so pass false to preserve explicit column_major, GLSL 4.60 §4.4.5
            let laid_out_ty = materialize_type_layout(
                effective_ty,
                LayoutRule::Std140,
                false,
                &mut stage.types,
                state.limits,
                state.diags,
                sym_span,
                sk,
                &stage.source_map,
            )
            .map_or(effective_ty, |(ty, _)| ty);
            if laid_out_ty != sym_ty {
                state.layout_changed_blocks.insert((sk, gid));
            }

            {
                let sym = &mut stage.symbols.symbols[gid];
                sym.ty = laid_out_ty;
                sym.binding.set = Some(set);
                sym.binding.binding = Some(binding);
                if is_push_constant {
                    sym.is_push_constant = false;
                }
            }

            let req = BlockReflReq {
                limits: state.limits,
                span: sym_span,
                source_map: &stage.source_map,
                stage: sk,
            };
            let struct_ty_id = unwrap_block_struct_ty(laid_out_ty, &stage.types);
            let (byte_size, fields) = build_uniform_block_reflection_fields(
                struct_ty_id,
                &stage.types,
                &mut state.reflection.types,
                &req,
                state.diags,
            );

            if let Some(max_bytes) = push_max
                && byte_size > max_bytes
            {
                state.diags.stage_error(
                    stage,
                    DiagCode::PushConstantSizeExceeded,
                    Some(sym_span),
                    format!(
                        "push constant block `{block_name}` is {byte_size} bytes, exceeding maximum of {max_bytes} bytes"
                    ),
                );
            }

            if is_used {
                state.used.sets.insert(set);
                state
                    .used
                    .bindings
                    .entry((set, binding))
                    .or_default()
                    .insert(sk);
                state.used.uniform_blocks.insert(block_name.clone());
            }

            let key = (set, binding, block_name.clone());
            refl_by_key
                .entry(key)
                .and_modify(|existing| {
                    if is_used {
                        existing.stages.insert(sk);
                    }
                    if byte_size > existing.byte_size {
                        existing.byte_size = byte_size;
                        existing.fields = fields.clone();
                        existing.initial_values.resize(byte_size as usize, 0);
                    }
                })
                .or_insert_with(|| {
                    let mut stages = StageMask::EMPTY;
                    if is_used {
                        stages.insert(sk);
                    }
                    UniformBlockReflection {
                        name: block_name,
                        kind,
                        set,
                        binding,
                        byte_size,
                        fields,
                        initial_values: vec![0u8; byte_size as usize],
                        stages,
                    }
                });
        }
    }

    for (_, entry) in refl_by_key {
        state.reflection.uniform_blocks.push(entry);
    }
}

fn unwrap_block_struct_ty(ty: TypeId, types: &TypeArena) -> TypeId {
    match types.get(ty) {
        Type::Array { elem, .. } => *elem,
        _ => ty,
    }
}

fn build_uniform_block_reflection_fields(
    struct_ty: TypeId,
    stage_types: &TypeArena,
    refl_types: &mut TypeArena,
    req: &BlockReflReq<'_>,
    diags: &mut DiagnosticBag,
) -> (u32, Vec<UniformFieldReflection>) {
    let Type::Struct(def) = stage_types.get(struct_ty) else {
        diags.error(
            DiagCode::InternalError,
            Some(req.stage),
            Some(req.source_map),
            Some(req.span),
            "uniform block type is not a struct during reflection",
        );
        return (0, Vec::new());
    };
    let mut refl_struct_fields = Vec::with_capacity(def.fields.len());
    let mut declared_tys = Vec::with_capacity(def.fields.len());
    let mut stored_tys = Vec::with_capacity(def.fields.len());
    let mut field_sizes = Vec::with_capacity(def.fields.len());
    let mut promoted_flags = Vec::with_capacity(def.fields.len());
    let type_depth_cap = req.limits.max_type_depth.saturating_add(4);
    let mut import_cache = BTreeMap::new();

    for field in &def.fields {
        let Ok(declared_ty) =
            refl_types.import_from(stage_types, field.ty, &mut import_cache, type_depth_cap)
        else {
            diags.error(
                DiagCode::TypeDepthExceeded,
                Some(req.stage),
                Some(req.source_map),
                Some(req.span),
                format!(
                    "uniform block field `{}` type nesting exceeds maximum depth",
                    field.name
                ),
            );
            continue;
        };
        let (raw_stored, promoted) =
            make_host_type(declared_ty, ScalarTy::U32, refl_types, 0, type_depth_cap);
        // materialize_type_layout pushes Severity::Error on None; fallback is post-error recovery only.
        let (stored_ty, field_size) = materialize_type_layout(
            raw_stored,
            LayoutRule::Std140,
            field.row_major,
            refl_types,
            req.limits,
            diags,
            req.span,
            req.stage,
            req.source_map,
        )
        .map_or((raw_stored, 0), |(ty, l)| (ty, l.size));
        declared_tys.push(declared_ty);
        stored_tys.push(stored_ty);
        field_sizes.push(field_size);
        promoted_flags.push(promoted);
        refl_struct_fields.push(StructFieldTy {
            ty: stored_ty,
            ..field.clone()
        });
    }

    let mut refl_def = StructDef {
        name: def.name.clone(),
        fields: refl_struct_fields,
        layout: Some(def.layout.unwrap_or(LayoutRule::Std140)),
        size: def.size,
        align: def.align,
        is_interface_block: true,
    };
    // layout_struct pushes Severity::Error on Err(()); offsets default only on post-error recovery.
    let _ = layout_struct(
        &mut refl_def,
        LayoutRule::Std140,
        false,
        refl_types,
        req.limits,
        req.span,
        Some(req.source_map),
        Some(req.stage),
        diags,
    );

    let mut out = Vec::with_capacity(refl_def.fields.len());
    for (i, field) in refl_def.fields.iter().enumerate() {
        out.push(UniformFieldReflection {
            name: field.name.clone(),
            declared_ty: declared_tys[i],
            stored_ty: stored_tys[i],
            offset: field.offset.unwrap_or(0),
            size: field_sizes[i],
            is_bool_promoted: promoted_flags[i],
        });
    }
    (refl_def.size, out)
}

fn lower_storage_blocks(state: &mut LowerState<'_>) {
    let stage_kinds: Vec<StageKind> = state.program.stages.keys().copied().collect();
    let fixed_map: BTreeMap<&str, (u32, u32)> = state
        .env
        .buffers
        .fixed_buffers
        .iter()
        .map(|nb| (nb.name.as_str(), (nb.set, nb.binding)))
        .collect();

    // Preserve earlier compiler-synthesised storage blocks (Span::SYNTHETIC, explicit set/binding, already reflected) and prevent collisions.
    let preplaced_storage: BTreeSet<(String, u32, u32)> = state
        .reflection
        .storage_buffers
        .iter()
        .map(|sb| (sb.name.clone(), sb.set, sb.binding))
        .collect();
    let preplaced_bindings: BTreeSet<(u32, u32)> = state
        .reflection
        .storage_buffers
        .iter()
        .map(|sb| (sb.set, sb.binding))
        .collect();

    let mut refl_by_key: BTreeMap<(u32, u32), StorageBufferReflection> = BTreeMap::new();
    let mut binding_readonly: BTreeMap<(u32, u32), bool> = BTreeMap::new();
    let mut stage_storage_syms: Vec<(StageKind, SymbolId, u32, u32)> = Vec::new();
    let float64_enabled = state
        .env
        .capabilities
        .contains(naga::valid::Capabilities::FLOAT64);

    for &sk in &stage_kinds {
        let Some(stage) = state.program.stages.get_mut(&sk) else {
            continue;
        };
        let reachable = collect_reachable_symbols(stage, state.diags);
        let globals_snapshot = stage.globals.clone();

        for gid in globals_snapshot {
            let (block_name, sym_ty, sym_span, sym_binding, sym_mem) = {
                let sym = &stage.symbols.symbols[gid];
                let SymbolKind::StorageBlock { block_name } = &sym.kind else {
                    continue;
                };
                (
                    block_name.clone(),
                    sym.ty,
                    sym.span,
                    sym.binding,
                    sym.memory,
                )
            };

            if sym_span.is_synthetic()
                && let (Some(s), Some(b)) = (sym_binding.set, sym_binding.binding)
                && preplaced_storage.contains(&(block_name.clone(), s, b))
            {
                continue;
            }

            let (set, binding) = if let Some(&(s, b)) = fixed_map.get(block_name.as_str()) {
                (s, b)
            } else {
                if state.env.buffers.reject_unknown_buffers
                    && !state.allow_extra_resource.is_some_and(|f| f(&block_name))
                {
                    state.diags.stage_error(
                        stage,
                        DiagCode::UndeclaredResource,
                        Some(sym_span),
                        format!("unknown storage buffer `{block_name}`"),
                    );
                    continue;
                }
                if let Some(target_set) = state.env.buffers.remap_set {
                    if sym_binding.set.is_some() {
                        state.diags.stage_error(
                            stage,
                            DiagCode::InvalidLayoutQualifier,
                            Some(sym_span),
                            format!(
                                "buffer block `{block_name}` names a descriptor `set` in its layout"
                            ),
                        );
                    }
                    let Some(b) = sym_binding.binding else {
                        state.diags.stage_error(
                            stage,
                            DiagCode::InvalidLayoutQualifier,
                            Some(sym_span),
                            format!("buffer block `{block_name}` needs a binding"),
                        );
                        continue;
                    };
                    (target_set, b)
                } else {
                    let Some(b) = sym_binding.binding else {
                        state.diags.stage_error(
                            stage,
                            DiagCode::InvalidLayoutQualifier,
                            Some(sym_span),
                            format!("buffer block `{block_name}` needs a binding"),
                        );
                        continue;
                    };
                    (sym_binding.set.unwrap_or(0), b)
                }
            };

            if preplaced_bindings.contains(&(set, binding)) {
                state.diags.stage_error(
                    stage,
                    DiagCode::InvalidLayoutQualifier,
                    Some(sym_span),
                    format!(
                        "buffer block `{block_name}` collides with compiler-reserved binding (set {set}, binding {binding})"
                    ),
                );
                continue;
            }

            let is_used = reachable.contains(&gid);
            let type_depth_cap = state.limits.max_type_depth.saturating_add(4);
            let effective_ty = lower_block_f64_if_unsupported(
                stage,
                "storage buffer",
                &block_name,
                sym_ty,
                sym_span,
                is_used,
                float64_enabled,
                type_depth_cap,
                state.diags,
            );

            if !state.env.buffers.lower_buffer_bools
                && stage
                    .types
                    .contains_scalar(effective_ty, ScalarTy::Bool, type_depth_cap)
            {
                state.diags.stage_error(
                    stage,
                    DiagCode::BufferBoolUnsupported,
                    Some(sym_span),
                    format!(
                        "storage buffer `{block_name}` contains a `bool` member, which is not supported"
                    ),
                );
            }

            let rule = match stage
                .types
                .get(unwrap_block_struct_ty(effective_ty, &stage.types))
            {
                Type::Struct(def) => def.layout.unwrap_or(LayoutRule::Std430),
                _ => {
                    state.diags.stage_error(
                        stage,
                        DiagCode::InternalError,
                        Some(sym_span),
                        format!("storage buffer `{block_name}` type is not a struct"),
                    );
                    continue;
                }
            };
            // WARN(spec-reading): block layout size and stride overflow emit DiagCode::TypeTooLarge error instead of saturating, GLSL 4.60 §7.6.2.2
            let laid_out_ty = materialize_type_layout(
                effective_ty,
                rule,
                false,
                &mut stage.types,
                state.limits,
                state.diags,
                sym_span,
                sk,
                &stage.source_map,
            )
            .map_or(effective_ty, |(ty, _)| ty);
            if laid_out_ty != sym_ty {
                state.layout_changed_blocks.insert((sk, gid));
            }

            let readonly = if state.env.buffers.unify_access_qualifiers {
                false
            } else {
                sym_mem.readonly
            };

            {
                let sym = &mut stage.symbols.symbols[gid];
                sym.ty = laid_out_ty;
                sym.binding.set = Some(set);
                sym.binding.binding = Some(binding);
                if state.env.buffers.unify_access_qualifiers {
                    sym.memory.readonly = false;
                    sym.memory.writeonly = false;
                }
            }

            stage_storage_syms.push((sk, gid, set, binding));

            if is_used {
                state.used.sets.insert(set);
                state
                    .used
                    .bindings
                    .entry((set, binding))
                    .or_default()
                    .insert(sk);
                state.used.storage_buffers.insert(block_name.clone());
            }

            binding_readonly
                .entry((set, binding))
                .and_modify(|ro| *ro = *ro && readonly)
                .or_insert(readonly);

            refl_by_key
                .entry((set, binding))
                .and_modify(|existing| {
                    if is_used {
                        existing.stages.insert(sk);
                    }
                    existing.readonly = existing.readonly && readonly;
                })
                .or_insert_with(|| {
                    let mut stages = StageMask::EMPTY;
                    if is_used {
                        stages.insert(sk);
                    }
                    StorageBufferReflection {
                        name: block_name,
                        set,
                        binding,
                        readonly,
                        stages,
                    }
                });
        }
    }

    // Keep cross-stage readonly qualifiers consistent on shared storage bindings.
    for (sk, gid, set, binding) in stage_storage_syms {
        if let Some(&unified_ro) = binding_readonly.get(&(set, binding))
            && !unified_ro
            && let Some(stage) = state.program.stages.get_mut(&sk)
        {
            stage.symbols.symbols[gid].memory.readonly = false;
        }
    }

    for (_, entry) in refl_by_key {
        state.reflection.storage_buffers.push(entry);
    }
}

fn lower_buffer_bools_in_stage(
    stage: &mut TypedStage,
    stage_kind: StageKind,
    env: &Environment,
    limits: &Limits,
    bool_i32_blocks: &BTreeSet<(StageKind, SymbolId)>,
    layout_changed_blocks: &BTreeSet<(StageKind, SymbolId)>,
    diags: &mut DiagnosticBag,
) {
    let mut lowered_blocks: BTreeMap<SymbolId, ScalarTy> = BTreeMap::new();
    let globals_snapshot = stage.globals.clone();

    for gid in globals_snapshot {
        let (is_uniform, is_storage, sym_ty, sym_span) = {
            let sym = &stage.symbols.symbols[gid];
            (
                matches!(sym.kind, SymbolKind::UniformBlock { .. }),
                matches!(sym.kind, SymbolKind::StorageBlock { .. }),
                sym.ty,
                sym.span,
            )
        };
        let layout_changed = layout_changed_blocks.contains(&(stage_kind, gid));
        let can_lower_bools = is_uniform || (is_storage && env.buffers.lower_buffer_bools);
        let type_depth_cap = limits.max_type_depth.saturating_add(4);
        let has_bools = can_lower_bools
            && stage
                .types
                .contains_scalar(sym_ty, ScalarTy::Bool, type_depth_cap);
        if !has_bools && !layout_changed {
            continue;
        }

        let bool_scalar = if is_uniform && bool_i32_blocks.contains(&(stage_kind, gid)) {
            ScalarTy::I32
        } else {
            ScalarTy::U32
        };

        let final_ty = if has_bools {
            let rule = match stage
                .types
                .get(unwrap_block_struct_ty(sym_ty, &stage.types))
            {
                Type::Struct(def) => def.layout.unwrap_or(if is_uniform {
                    LayoutRule::Std140
                } else {
                    LayoutRule::Std430
                }),
                _ if is_uniform => LayoutRule::Std140,
                _ => LayoutRule::Std430,
            };
            let (raw_host_ty, _) =
                make_host_type(sym_ty, bool_scalar, &mut stage.types, 0, type_depth_cap);
            // materialize_type_layout pushes Severity::Error on None; raw_host_ty is post-error recovery only.
            let host_ty = materialize_type_layout(
                raw_host_ty,
                rule,
                false,
                &mut stage.types,
                limits,
                diags,
                sym_span,
                stage_kind,
                &stage.source_map,
            )
            .map_or(raw_host_ty, |(ty, _)| ty);
            stage.symbols.symbols[gid].ty = host_ty;
            host_ty
        } else {
            sym_ty
        };

        lowered_blocks.insert(gid, bool_scalar);

        let inner_struct = unwrap_block_struct_ty(final_ty, &stage.types);
        if let Type::Struct(def) = stage.types.get(inner_struct).clone() {
            for (_, sym) in stage.symbols.symbols.iter_mut() {
                match sym.kind {
                    SymbolKind::UniformBlockMember { block, field_index }
                    | SymbolKind::StorageBlockMember { block, field_index }
                        if block == gid =>
                    {
                        if let Some(f) = def.fields.get(field_index as usize) {
                            sym.ty = f.ty;
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    if lowered_blocks.is_empty() {
        return;
    }

    let mut rewriter = BoolRewriter {
        stage,
        lowered_blocks,
        conv_helpers: BTreeMap::new(),
        temp_locals: Vec::new(),
        temp_counter: 0,
        limits,
        diags,
    };

    let mut init_temps = Vec::new();
    let init_count = rewriter.stage.global_inits.len();
    for i in 0..init_count {
        let init_expr = rewriter.stage.global_inits[i].1;
        let new_expr = rewriter.rewrite_rvalue(init_expr, 0);
        rewriter.stage.global_inits[i].1 = new_expr;
    }
    init_temps.append(&mut rewriter.temp_locals);

    let orig_func_count = rewriter.stage.functions.len();
    for raw in 0..orig_func_count {
        let fid = HirFuncId::from_raw(raw as u32);
        let body = rewriter.stage.functions[fid].body.clone();
        let mut new_body = Vec::with_capacity(body.len());
        for stmt_id in body {
            let rewritten = rewriter.rewrite_stmt(stmt_id, 0);
            new_body.push(rewritten);
        }
        let mut temps = std::mem::take(&mut rewriter.temp_locals);
        if rewriter.stage.entry == Some(fid) && !init_temps.is_empty() {
            let mut combined = std::mem::take(&mut init_temps);
            combined.append(&mut temps);
            temps = combined;
        }
        if !temps.is_empty() {
            let mut prefixed = Vec::with_capacity(temps.len() + new_body.len());
            {
                let mut b = HirBuilder::new(rewriter.stage);
                for tmp in temps {
                    prefixed.push(b.local_decl(tmp, None, Span::SYNTHETIC));
                }
            }
            prefixed.extend(new_body);
            new_body = prefixed;
        }
        rewriter.stage.functions[fid].body = new_body;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum HostConvDir {
    FromHost,
    ToHost,
}

struct BoolRewriter<'a> {
    stage: &'a mut TypedStage,
    lowered_blocks: BTreeMap<SymbolId, ScalarTy>,
    conv_helpers: BTreeMap<(HostConvDir, TypeId, TypeId, ScalarTy), HirFuncId>,
    temp_locals: Vec<SymbolId>,
    temp_counter: u32,
    limits: &'a Limits,
    diags: &'a mut DiagnosticBag,
}

impl BoolRewriter<'_> {
    fn max_depth(&self) -> usize {
        self.limits.max_parse_depth.saturating_mul(4).max(64)
    }

    fn emit_depth_error(&mut self, span: Span) {
        HirWalkError::DepthExceeded { span }.report_for_stage(
            self.stage,
            Some("uniform/buffer lowering"),
            None,
            self.diags,
        );
    }

    fn emit_internal_error(&mut self, span: Span, msg: impl Into<String>) {
        self.diags
            .stage_error(self.stage, DiagCode::InternalError, Some(span), msg);
    }

    fn alloc_temp_local(&mut self, ty: TypeId, span: Span) -> SymbolId {
        let sym =
            HirBuilder::new(self.stage).temp_local("__sgl_tmp_", &mut self.temp_counter, ty, span);
        self.temp_locals.push(sym);
        sym
    }

    fn rewrite_stmt(&mut self, stmt_id: HirStmtId, depth: usize) -> HirStmtId {
        if depth > self.max_depth() {
            let span = self.stage.stmts[stmt_id].span;
            self.emit_depth_error(span);
            return stmt_id;
        }
        let mut kind = self.stage.stmts[stmt_id].kind.clone();
        match kind {
            HirStmtKind::Expr(expr_id) => {
                let expr = self.stage.exprs[expr_id].clone();
                match expr.kind {
                    HirExprKind::Assign { op, lhs, rhs } => {
                        let new_expr = self.rewrite_assign(expr_id, op, lhs, rhs, false, depth + 1);
                        self.stage.stmts[stmt_id].kind = HirStmtKind::Expr(new_expr);
                    }
                    HirExprKind::Call { target, args } => {
                        if let Some(stmts) =
                            self.rewrite_call_as_stmts(expr_id, target, args, depth + 1)
                        {
                            self.stage.stmts[stmt_id].kind = HirStmtKind::Block(stmts);
                        }
                    }
                    _ => {
                        let new_expr = self.rewrite_rvalue(expr_id, depth + 1);
                        self.stage.stmts[stmt_id].kind = HirStmtKind::Expr(new_expr);
                    }
                }
                stmt_id
            }
            _ => {
                map_stmt_child_items(&mut kind, &mut |child| match child {
                    HirStmtChildMut::Expr(id) => *id = self.rewrite_rvalue(*id, depth + 1),
                    HirStmtChildMut::Stmt(id) => *id = self.rewrite_stmt(*id, depth + 1),
                });
                self.stage.stmts[stmt_id].kind = kind;
                stmt_id
            }
        }
    }

    fn try_rewrite_chain(
        &mut self,
        expr_id: HirExprId,
        depth: usize,
    ) -> Option<(HirExprId, TypeId, TypeId, ScalarTy)> {
        if depth > self.max_depth() {
            let span = self.stage.exprs[expr_id].span;
            self.emit_depth_error(span);
            return None;
        }
        let expr = self.stage.exprs[expr_id].clone();
        match expr.kind {
            HirExprKind::Symbol(sym_id) => {
                let &bool_scalar = self.lowered_blocks.get(&sym_id)?;
                let host_ty = self.stage.symbols.symbols[sym_id].ty;
                let logical_ty = expr.ty;
                self.stage.exprs[expr_id].ty = host_ty;
                Some((expr_id, host_ty, logical_ty, bool_scalar))
            }
            HirExprKind::Field { base, field_index } => {
                let (new_base, base_host_ty, _, bool_scalar) =
                    self.try_rewrite_chain(base, depth + 1)?;
                let Some(field_host_ty) = (match self.stage.types.get(base_host_ty) {
                    Type::Struct(def) => def.fields.get(field_index as usize).map(|f| f.ty),
                    _ => None,
                }) else {
                    self.emit_internal_error(
                        expr.span,
                        "invalid field projection on lowered buffer block",
                    );
                    return None;
                };
                let logical_ty = expr.ty;
                self.stage.exprs[expr_id].kind = HirExprKind::Field {
                    base: new_base,
                    field_index,
                };
                self.stage.exprs[expr_id].ty = field_host_ty;
                Some((expr_id, field_host_ty, logical_ty, bool_scalar))
            }
            HirExprKind::Index { base, index } => {
                let (new_base, base_host_ty, _, bool_scalar) =
                    self.try_rewrite_chain(base, depth + 1)?;
                let new_index = self.rewrite_rvalue(index, depth + 1);
                let base_ty_val = self.stage.types.get(base_host_ty).clone();
                let Some(elem_host_ty) = (match base_ty_val {
                    Type::Array { elem, .. } => Some(elem),
                    Type::Vector { scalar, .. } => Some(self.stage.types.scalar(scalar)),
                    Type::Matrix { scalar, rows, .. } => Some(self.stage.types.vec(scalar, rows)),
                    _ => None,
                }) else {
                    self.emit_internal_error(
                        expr.span,
                        "invalid index projection on lowered buffer block",
                    );
                    return None;
                };
                let logical_ty = expr.ty;
                self.stage.exprs[expr_id].kind = HirExprKind::Index {
                    base: new_base,
                    index: new_index,
                };
                self.stage.exprs[expr_id].ty = elem_host_ty;
                Some((expr_id, elem_host_ty, logical_ty, bool_scalar))
            }
            HirExprKind::Swizzle { base, indices, len } => {
                let (new_base, base_host_ty, _, bool_scalar) =
                    self.try_rewrite_chain(base, depth + 1)?;
                let base_ty_val = self.stage.types.get(base_host_ty).clone();
                let Some(swiz_host_ty) = (match base_ty_val {
                    Type::Vector { scalar, .. } | Type::Scalar(scalar) => {
                        if len == 1 {
                            Some(self.stage.types.scalar(scalar))
                        } else {
                            VecSize::from_count(u32::from(len))
                                .map(|size| self.stage.types.vec(scalar, size))
                        }
                    }
                    _ => None,
                }) else {
                    self.emit_internal_error(
                        expr.span,
                        "invalid swizzle projection on lowered buffer block",
                    );
                    return None;
                };
                let logical_ty = expr.ty;
                self.stage.exprs[expr_id].kind = HirExprKind::Swizzle {
                    base: new_base,
                    indices,
                    len,
                };
                self.stage.exprs[expr_id].ty = swiz_host_ty;
                Some((expr_id, swiz_host_ty, logical_ty, bool_scalar))
            }
            _ => None,
        }
    }

    fn rewrite_lvalue_subexprs(&mut self, expr_id: HirExprId, depth: usize) {
        if depth > self.max_depth() {
            let span = self.stage.exprs[expr_id].span;
            self.emit_depth_error(span);
            return;
        }
        let expr = self.stage.exprs[expr_id].clone();
        match expr.kind {
            HirExprKind::Field { base, .. } | HirExprKind::Swizzle { base, .. } => {
                self.rewrite_lvalue_subexprs(base, depth + 1);
            }
            HirExprKind::Index { base, index } => {
                self.rewrite_lvalue_subexprs(base, depth + 1);
                let new_index = self.rewrite_rvalue(index, depth + 1);
                self.stage.exprs[expr_id].kind = HirExprKind::Index {
                    base,
                    index: new_index,
                };
            }
            _ => {}
        }
    }

    fn rewrite_rvalue(&mut self, expr_id: HirExprId, depth: usize) -> HirExprId {
        if depth > self.max_depth() {
            let span = self.stage.exprs[expr_id].span;
            self.emit_depth_error(span);
            return expr_id;
        }
        if let Some((chain_expr, host_ty, logical_ty, bool_scalar)) =
            self.try_rewrite_chain(expr_id, depth)
        {
            if host_ty == logical_ty {
                return chain_expr;
            }
            let span = self.stage.exprs[chain_expr].span;
            return self.emit_host_conv(
                chain_expr,
                host_ty,
                logical_ty,
                bool_scalar,
                HostConvDir::FromHost,
                span,
            );
        }

        let mut kind = self.stage.exprs[expr_id].kind.clone();
        match kind {
            HirExprKind::Const(_) | HirExprKind::ZeroValue | HirExprKind::Symbol(_) => expr_id,
            HirExprKind::Assign { op, lhs, rhs } => {
                self.rewrite_assign(expr_id, op, lhs, rhs, true, depth + 1)
            }
            HirExprKind::Call { target, args } => {
                self.rewrite_call_as_expr(expr_id, target, args, depth + 1)
            }
            HirExprKind::RuntimeArrayLength { array } => {
                let new_arr =
                    if let Some((chain_arr, _, _, _)) = self.try_rewrite_chain(array, depth + 1) {
                        chain_arr
                    } else {
                        self.rewrite_rvalue(array, depth + 1)
                    };
                self.stage.exprs[expr_id].kind = HirExprKind::RuntimeArrayLength { array: new_arr };
                expr_id
            }
            _ => {
                map_expr_children(&mut kind, &mut |e| self.rewrite_rvalue(e, depth + 1));
                self.stage.exprs[expr_id].kind = kind;
                expr_id
            }
        }
    }

    fn rewrite_assign(
        &mut self,
        expr_id: HirExprId,
        op: AssignOp,
        lhs: HirExprId,
        rhs: HirExprId,
        need_value: bool,
        depth: usize,
    ) -> HirExprId {
        let span = self.stage.exprs[expr_id].span;
        if let Some((new_lhs, lhs_host_ty, lhs_log_ty, bool_scalar)) =
            self.try_rewrite_chain(lhs, depth)
        {
            let new_rhs_log = self.rewrite_rvalue(rhs, depth);
            if lhs_host_ty == lhs_log_ty {
                self.stage.exprs[expr_id].kind = HirExprKind::Assign {
                    op,
                    lhs: new_lhs,
                    rhs: new_rhs_log,
                };
                self.stage.exprs[expr_id].ty = lhs_host_ty;
                return expr_id;
            }
            if op != AssignOp::Assign {
                self.diags.stage_error(
                    self.stage,
                    DiagCode::BufferBoolUnsupported,
                    Some(span),
                    "compound assignment on a buffer `bool` member is not supported",
                );
                return expr_id;
            }
            let new_rhs_host = self.emit_host_conv(
                new_rhs_log,
                lhs_log_ty,
                lhs_host_ty,
                bool_scalar,
                HostConvDir::ToHost,
                span,
            );
            self.stage.exprs[expr_id].kind = HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: new_lhs,
                rhs: new_rhs_host,
            };
            self.stage.exprs[expr_id].ty = lhs_host_ty;
            if need_value {
                self.emit_host_conv(
                    expr_id,
                    lhs_host_ty,
                    lhs_log_ty,
                    bool_scalar,
                    HostConvDir::FromHost,
                    span,
                )
            } else {
                expr_id
            }
        } else {
            self.rewrite_lvalue_subexprs(lhs, depth);
            let new_rhs = self.rewrite_rvalue(rhs, depth);
            self.stage.exprs[expr_id].kind = HirExprKind::Assign {
                op,
                lhs,
                rhs: new_rhs,
            };
            expr_id
        }
    }

    fn param_dirs_for_call(&self, target: &CallTarget) -> Vec<ParamDir> {
        match target {
            CallTarget::User(fid) => {
                let sig_id = self.stage.functions[*fid].sig;
                self.stage.symbols.func_sigs[sig_id]
                    .params
                    .iter()
                    .map(|p| p.dir)
                    .collect()
            }
            CallTarget::Builtin(_) | CallTarget::TypeCtor(_) => Vec::new(),
        }
    }

    fn capture_chain_indices(
        &mut self,
        expr_id: HirExprId,
        pre_exprs: &mut Vec<HirExprId>,
        depth: usize,
    ) {
        if depth > self.max_depth() {
            let span = self.stage.exprs[expr_id].span;
            self.emit_depth_error(span);
            return;
        }
        let expr = self.stage.exprs[expr_id].clone();
        let HirExprKind::Index { base, index } = expr.kind else {
            if let HirExprKind::Field { base, .. } | HirExprKind::Swizzle { base, .. } = expr.kind {
                self.capture_chain_indices(base, pre_exprs, depth + 1);
            }
            return;
        };
        self.capture_chain_indices(base, pre_exprs, depth + 1);
        // WARN(spec-reading): snapshot nontrivial indices before copy-in/copy-out, including mutable global and volatile symbol reads, GLSL 4.60 §6.1.1 & §4.10
        match hir_walk::is_trivially_pure_expr(self.stage, index, Some(self.max_depth())) {
            Ok(trivial) => {
                // A coercion can hide a mutable symbol, so keep its pre-call snapshot.
                if trivial && !matches!(self.stage.exprs[index].kind, HirExprKind::Coerce { .. }) {
                    return;
                }
            }
            Err(err) => {
                err.report_for_stage(
                    self.stage,
                    Some("uniform/buffer lowering"),
                    Some(expr.span),
                    self.diags,
                );
                return;
            }
        }
        let idx_ty = self.stage.exprs[index].ty;
        let idx_span = self.stage.exprs[index].span;
        let tmp = self.alloc_temp_local(idx_ty, idx_span);
        let mut b = HirBuilder::new(self.stage);
        let tmp_lhs = b.sym(tmp, idx_span);
        let assign = b.expr(
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: tmp_lhs,
                rhs: index,
            },
            idx_ty,
            idx_span,
        );
        pre_exprs.push(assign);
        let tmp_ref = b.sym(tmp, idx_span);
        b.stage.exprs[expr_id].kind = HirExprKind::Index {
            base,
            index: tmp_ref,
        };
    }

    fn prepare_call_rewrite(
        &mut self,
        target: &CallTarget,
        mut args: Vec<HirExprId>,
        span: Span,
        depth: usize,
    ) -> (Vec<HirExprId>, Vec<HirExprId>, Vec<HirExprId>) {
        let dirs = self.param_dirs_for_call(target);
        let mut pre_exprs = Vec::new();
        let mut post_exprs = Vec::new();

        for (idx, arg_slot) in args.iter_mut().enumerate() {
            let dir = dirs.get(idx).copied().unwrap_or(ParamDir::In);
            if matches!(dir, ParamDir::Out | ParamDir::InOut) {
                if let Some((new_arg, arg_host_ty, arg_log_ty, bool_scalar)) =
                    self.try_rewrite_chain(*arg_slot, depth)
                {
                    if arg_host_ty != arg_log_ty {
                        // GLSL 4.60 §6.1.1: evaluate lvalue indices once before the call.
                        self.capture_chain_indices(new_arg, &mut pre_exprs, 0);
                        let tmp = self.alloc_temp_local(arg_log_ty, span);
                        if dir == ParamDir::InOut {
                            let max_depth = self.max_depth();
                            let read_chain = match hir_walk::clone_expr_in_stage(
                                self.stage,
                                new_arg,
                                &BTreeMap::new(),
                                max_depth,
                            ) {
                                Ok(cloned) => cloned,
                                Err(err) => {
                                    err.report_for_stage(
                                        self.stage,
                                        Some("uniform/buffer lowering"),
                                        Some(span),
                                        self.diags,
                                    );
                                    new_arg
                                }
                            };
                            let converted = self.emit_host_conv(
                                read_chain,
                                arg_host_ty,
                                arg_log_ty,
                                bool_scalar,
                                HostConvDir::FromHost,
                                span,
                            );
                            let mut b = HirBuilder::new(self.stage);
                            let tmp_lhs = b.sym(tmp, span);
                            let copy_in = b.expr(
                                HirExprKind::Assign {
                                    op: AssignOp::Assign,
                                    lhs: tmp_lhs,
                                    rhs: converted,
                                },
                                arg_log_ty,
                                span,
                            );
                            pre_exprs.push(copy_in);
                        }
                        let tmp_val = {
                            let mut b = HirBuilder::new(self.stage);
                            *arg_slot = b.sym(tmp, span);
                            b.sym(tmp, span)
                        };
                        let to_host = self.emit_host_conv(
                            tmp_val,
                            arg_log_ty,
                            arg_host_ty,
                            bool_scalar,
                            HostConvDir::ToHost,
                            span,
                        );
                        let copy_out = HirBuilder::new(self.stage).expr(
                            HirExprKind::Assign {
                                op: AssignOp::Assign,
                                lhs: new_arg,
                                rhs: to_host,
                            },
                            arg_host_ty,
                            span,
                        );
                        post_exprs.push(copy_out);
                    } else {
                        *arg_slot = new_arg;
                    }
                } else {
                    self.rewrite_lvalue_subexprs(*arg_slot, depth);
                }
            } else {
                *arg_slot = self.rewrite_rvalue(*arg_slot, depth);
            }
        }

        (args, pre_exprs, post_exprs)
    }

    fn rewrite_call_as_stmts(
        &mut self,
        expr_id: HirExprId,
        target: CallTarget,
        args: Vec<HirExprId>,
        depth: usize,
    ) -> Option<Vec<HirStmtId>> {
        let span = self.stage.exprs[expr_id].span;
        let (new_args, pre_exprs, post_exprs) =
            self.prepare_call_rewrite(&target, args, span, depth);
        self.stage.exprs[expr_id].kind = HirExprKind::Call {
            target,
            args: new_args,
        };
        if pre_exprs.is_empty() && post_exprs.is_empty() {
            return None;
        }
        let mut stmts = Vec::with_capacity(pre_exprs.len() + 1 + post_exprs.len());
        let mut b = HirBuilder::new(self.stage);
        for e in pre_exprs {
            stmts.push(b.stmt(HirStmtKind::Expr(e), span));
        }
        stmts.push(b.stmt(HirStmtKind::Expr(expr_id), span));
        for e in post_exprs {
            stmts.push(b.stmt(HirStmtKind::Expr(e), span));
        }
        Some(stmts)
    }

    fn rewrite_call_as_expr(
        &mut self,
        expr_id: HirExprId,
        target: CallTarget,
        args: Vec<HirExprId>,
        depth: usize,
    ) -> HirExprId {
        let ret_ty = self.stage.exprs[expr_id].ty;
        let span = self.stage.exprs[expr_id].span;
        let (new_args, pre_exprs, post_exprs) =
            self.prepare_call_rewrite(&target, args, span, depth);
        self.stage.exprs[expr_id].kind = HirExprKind::Call {
            target,
            args: new_args,
        };
        if pre_exprs.is_empty() && post_exprs.is_empty() {
            return expr_id;
        }
        let is_void = matches!(self.stage.types.get(ret_ty), Type::Void);
        let mut seq = pre_exprs;
        if is_void {
            seq.push(expr_id);
            seq.extend(post_exprs);
        } else {
            let ret_tmp = self.alloc_temp_local(ret_ty, span);
            let mut b = HirBuilder::new(self.stage);
            let ret_lhs = b.sym(ret_tmp, span);
            let save = b.expr(
                HirExprKind::Assign {
                    op: AssignOp::Assign,
                    lhs: ret_lhs,
                    rhs: expr_id,
                },
                ret_ty,
                span,
            );
            seq.push(save);
            seq.extend(post_exprs);
            seq.push(b.sym(ret_tmp, span));
        }
        HirBuilder::new(self.stage).expr(HirExprKind::Sequence(seq), ret_ty, span)
    }

    fn emit_host_conv(
        &mut self,
        expr: HirExprId,
        src_ty: TypeId,
        dst_ty: TypeId,
        bool_scalar: ScalarTy,
        dir: HostConvDir,
        span: Span,
    ) -> HirExprId {
        if src_ty == dst_ty {
            return expr;
        }
        let src_val = self.stage.types.get(src_ty).clone();
        let dst_val = self.stage.types.get(dst_ty).clone();
        let coercion = match (dir, &src_val, &dst_val) {
            (HostConvDir::FromHost, Type::Scalar(ScalarTy::U32), Type::Scalar(ScalarTy::Bool)) => {
                Some(Coercion::U32ToBool)
            }
            (
                HostConvDir::FromHost,
                Type::Vector {
                    scalar: ScalarTy::U32,
                    size: sa,
                },
                Type::Vector {
                    scalar: ScalarTy::Bool,
                    size: sb,
                },
            ) if sa == sb => Some(Coercion::U32ToBool),
            (HostConvDir::FromHost, Type::Scalar(ScalarTy::I32), Type::Scalar(ScalarTy::Bool)) => {
                Some(Coercion::I32ToBool)
            }
            (
                HostConvDir::FromHost,
                Type::Vector {
                    scalar: ScalarTy::I32,
                    size: sa,
                },
                Type::Vector {
                    scalar: ScalarTy::Bool,
                    size: sb,
                },
            ) if sa == sb => Some(Coercion::I32ToBool),
            (HostConvDir::ToHost, Type::Scalar(ScalarTy::Bool), Type::Scalar(ScalarTy::U32)) => {
                Some(Coercion::BoolToU32)
            }
            (
                HostConvDir::ToHost,
                Type::Vector {
                    scalar: ScalarTy::Bool,
                    size: sa,
                },
                Type::Vector {
                    scalar: ScalarTy::U32,
                    size: sb,
                },
            ) if sa == sb => Some(Coercion::BoolToU32),
            (HostConvDir::ToHost, Type::Scalar(ScalarTy::Bool), Type::Scalar(ScalarTy::I32)) => {
                Some(Coercion::BoolToI32)
            }
            (
                HostConvDir::ToHost,
                Type::Vector {
                    scalar: ScalarTy::Bool,
                    size: sa,
                },
                Type::Vector {
                    scalar: ScalarTy::I32,
                    size: sb,
                },
            ) if sa == sb => Some(Coercion::BoolToI32),
            _ => None,
        };
        if let Some(kind) = coercion {
            return HirBuilder::new(self.stage).coerce(expr, kind, dst_ty, span);
        }

        match (&src_val, &dst_val) {
            (Type::Struct(_), Type::Struct(_))
            | (
                Type::Array {
                    size: ArraySize::Constant(_),
                    ..
                },
                Type::Array {
                    size: ArraySize::Constant(_),
                    ..
                },
            ) => {
                let Some(fid) =
                    self.get_or_create_conv_helper(src_ty, dst_ty, bool_scalar, dir, span)
                else {
                    return expr;
                };
                HirBuilder::new(self.stage).call(CallTarget::User(fid), vec![expr], dst_ty, span)
            }
            _ => {
                let msg = match dir {
                    HostConvDir::FromHost => {
                        "unsupported host-to-logical type conversion in buffer lowering"
                    }
                    HostConvDir::ToHost => {
                        "unsupported logical-to-host type conversion in buffer lowering"
                    }
                };
                self.emit_internal_error(span, msg);
                expr
            }
        }
    }

    fn get_or_create_conv_helper(
        &mut self,
        src_ty: TypeId,
        dst_ty: TypeId,
        bool_scalar: ScalarTy,
        dir: HostConvDir,
        span: Span,
    ) -> Option<HirFuncId> {
        let key = (dir, src_ty, dst_ty, bool_scalar);
        let name = match dir {
            HostConvDir::ToHost => format!("__sgl_conv_to_{}_{}", src_ty.raw(), dst_ty.raw()),
            HostConvDir::FromHost => format!("__sgl_conv_from_{}_{}", src_ty.raw(), dst_ty.raw()),
        };
        match HirBuilder::new(self.stage).lookup_helper(&self.conv_helpers, &key, &name, span) {
            Ok(Some(fid)) => return Some(fid),
            Ok(None) => {}
            Err(diag) => {
                self.diags.push(diag);
                return None;
            }
        }

        let src_sym = HirBuilder::new(self.stage).param("src", src_ty, Span::SYNTHETIC);

        let body = match (
            self.stage.types.get(src_ty).clone(),
            self.stage.types.get(dst_ty).clone(),
        ) {
            (Type::Struct(src_def), Type::Struct(dst_def))
                if src_def.fields.len() == dst_def.fields.len() =>
            {
                let mut components = Vec::with_capacity(dst_def.fields.len());
                for (i, (sf, df)) in src_def.fields.iter().zip(&dst_def.fields).enumerate() {
                    let field_expr = {
                        let mut b = HirBuilder::new(self.stage);
                        let base = b.sym(src_sym, Span::SYNTHETIC);
                        b.field(base, i as u32, sf.ty, Span::SYNTHETIC)
                    };
                    components.push(self.emit_host_conv(
                        field_expr,
                        sf.ty,
                        df.ty,
                        bool_scalar,
                        dir,
                        Span::SYNTHETIC,
                    ));
                }
                let mut b = HirBuilder::new(self.stage);
                let compose = b.compose(dst_ty, components, Span::SYNTHETIC);
                vec![b.return_stmt(Some(compose), Span::SYNTHETIC)]
            }
            (
                Type::Array {
                    elem: src_elem,
                    size: ArraySize::Constant(n),
                    ..
                },
                Type::Array {
                    elem: dst_elem,
                    size: ArraySize::Constant(dst_n),
                    ..
                },
            ) if n == dst_n => {
                if n <= 16 {
                    let mut components = Vec::with_capacity(n as usize);
                    for i in 0..n {
                        let elem_expr = {
                            let mut b = HirBuilder::new(self.stage);
                            let base = b.sym(src_sym, Span::SYNTHETIC);
                            let idx_expr = b.const_u32(i, Span::SYNTHETIC);
                            b.index(base, idx_expr, src_elem, Span::SYNTHETIC)
                        };
                        components.push(self.emit_host_conv(
                            elem_expr,
                            src_elem,
                            dst_elem,
                            bool_scalar,
                            dir,
                            Span::SYNTHETIC,
                        ));
                    }
                    let mut b = HirBuilder::new(self.stage);
                    let compose = b.compose(dst_ty, components, Span::SYNTHETIC);
                    vec![b.return_stmt(Some(compose), Span::SYNTHETIC)]
                } else {
                    let (dst_sym, idx_sym, dst_decl, src_elem_expr) = {
                        let mut b = HirBuilder::new(self.stage);
                        let u32_ty = b.stage.types.scalar(ScalarTy::U32);
                        let dst_sym = b.local("dst", dst_ty, Span::SYNTHETIC);
                        let idx_sym = b.local("i", u32_ty, Span::SYNTHETIC);
                        let zero_dst = b.zero_value(dst_ty, Span::SYNTHETIC);
                        let dst_decl = b.local_decl(dst_sym, Some(zero_dst), Span::SYNTHETIC);
                        let src_base = b.sym(src_sym, Span::SYNTHETIC);
                        let src_idx = b.sym(idx_sym, Span::SYNTHETIC);
                        let src_elem_expr = b.index(src_base, src_idx, src_elem, Span::SYNTHETIC);
                        (dst_sym, idx_sym, dst_decl, src_elem_expr)
                    };
                    let converted = self.emit_host_conv(
                        src_elem_expr,
                        src_elem,
                        dst_elem,
                        bool_scalar,
                        dir,
                        Span::SYNTHETIC,
                    );
                    let mut b = HirBuilder::new(self.stage);
                    let dst_base = b.sym(dst_sym, Span::SYNTHETIC);
                    let dst_idx = b.sym(idx_sym, Span::SYNTHETIC);
                    let dst_elem_expr = b.index(dst_base, dst_idx, dst_elem, Span::SYNTHETIC);
                    let store_stmt = b.assign_stmt(dst_elem_expr, converted, Span::SYNTHETIC);
                    let loop_stmt =
                        b.for_u32_range_with_idx(idx_sym, n, vec![store_stmt], Span::SYNTHETIC);
                    let ret_val = b.sym(dst_sym, Span::SYNTHETIC);
                    let ret_stmt = b.return_stmt(Some(ret_val), Span::SYNTHETIC);
                    vec![dst_decl, loop_stmt, ret_stmt]
                }
            }
            _ => {
                self.emit_internal_error(span, "unexpected type pair in buffer conversion helper");
                let mut b = HirBuilder::new(self.stage);
                let z = b.zero_value(dst_ty, Span::SYNTHETIC);
                vec![b.return_stmt(Some(z), Span::SYNTHETIC)]
            }
        };

        match HirBuilder::new(self.stage).insert_helper_fn(
            &mut self.conv_helpers,
            key,
            name,
            HelperFnBody {
                params: vec![(src_sym, ParamDir::In)],
                ret_ty: dst_ty,
                body,
                writes_storage: false,
            },
            span,
        ) {
            Ok(fid) => Some(fid),
            Err(diag) => {
                self.diags.push(diag);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::Severity;
    use crate::env::{LooseUniformPackConfig, NamedBinding, PrefixUniformField, UniformRouteGroup};
    use crate::stage::Profile;
    use crate::test_util::{
        add_expr, add_expr_at, add_fn, add_global, add_main, add_stmt, add_stmt_at, add_symbol,
        check_stage_src, empty_stage_with_version, make_field,
    };

    fn add_loose(
        stage: &mut TypedStage,
        name: &str,
        ty: TypeId,
        const_init: Option<ConstValue>,
    ) -> SymbolId {
        let sym = add_global(stage, name, ty, SymbolKind::UniformLoose);
        stage.symbols.symbols[sym].const_init = const_init;
        sym
    }

    fn pack_env() -> Environment {
        let mut env = Environment::default();
        env.uniforms.pack_loose_into = Some(LooseUniformPackConfig {
            block_name: "HzUniforms".to_owned(),
            set: 0,
            binding: 0,
            prefix_fields: vec![
                PrefixUniformField {
                    name: "hz_target".to_owned(),
                    ty: ValueTy::Vec(ScalarTy::F32, VecSize::Four),
                },
                PrefixUniformField {
                    name: "hz_fog_color".to_owned(),
                    ty: ValueTy::Vec(ScalarTy::F32, VecSize::Four),
                },
            ],
            required_fields: vec![(
                "gbufferModelView".to_owned(),
                ValueTy::Mat(ScalarTy::F32, VecSize::Four, VecSize::Four),
            )],
            bool_as_i32: true,
        });
        env.uniforms.route_groups.push(UniformRouteGroup {
            block_name: "HzDraw".to_owned(),
            set: 2,
            binding: 0,
            members: vec![
                ("renderStage".to_owned(), ValueTy::Scalar(ScalarTy::I32)),
                ("entityId".to_owned(), ValueTy::Scalar(ScalarTy::I32)),
                (
                    "entityColor".to_owned(),
                    ValueTy::Vec(ScalarTy::F32, VecSize::Four),
                ),
            ],
            allow_undeclared: vec!["entityId".to_owned()],
        });
        env.uniforms
            .const_overrides
            .insert("alphaTestRef".to_owned(), ConstUniformValue::Float(0.1));
        env.uniforms.matrix_aliases.push(MatrixAlias {
            uniform_name: "modelViewMatrix".to_owned(),
            ty: ValueTy::Mat(ScalarTy::F32, VecSize::Four, VecSize::Four),
            target_builtin: BuiltinVar::ModelViewMatrix,
            core_profile_only: false,
            vertex_only: false,
        });
        env.uniforms.matrix_aliases.push(MatrixAlias {
            uniform_name: "normalMatrix".to_owned(),
            ty: ValueTy::Mat(ScalarTy::F32, VecSize::Three, VecSize::Three),
            target_builtin: BuiltinVar::NormalMatrix,
            core_profile_only: true,
            vertex_only: false,
        });
        env.uniforms.matrix_aliases.push(MatrixAlias {
            uniform_name: "textureMatrix".to_owned(),
            ty: ValueTy::Mat(ScalarTy::F32, VecSize::Four, VecSize::Four),
            target_builtin: BuiltinVar::TextureMatrix,
            core_profile_only: false,
            vertex_only: true,
        });
        env.buffers.remap_set = Some(4);
        env.buffers.unify_access_qualifiers = true;
        env.buffers.lower_buffer_bools = true;
        env
    }

    #[test]
    fn pack_loose_uniforms_and_std140_defaults_and_bool_i32() {
        let mut frag = empty_stage_with_version(StageKind::Fragment, 430, Profile::Core);
        let f32_ty = frag.types.intern(Type::Scalar(ScalarTy::F32));
        let bool_ty = frag.types.intern(Type::Scalar(ScalarTy::Bool));
        let arr_ty = frag.types.intern(Type::Array {
            elem: f32_ty,
            size: ArraySize::Constant(3),
            stride: None,
        });
        let gain = add_loose(&mut frag, "gain", f32_ty, Some(ConstValue::F32(0.375)));
        let enabled = add_loose(&mut frag, "enabled", bool_ty, Some(ConstValue::Bool(true)));
        let _stops = add_loose(
            &mut frag,
            "stops",
            arr_ty,
            Some(ConstValue::Composite {
                ty: arr_ty,
                elements: vec![
                    ConstValue::F32(0.125),
                    ConstValue::F32(0.375),
                    ConstValue::F32(0.875),
                ],
            }),
        );

        let read_enabled = add_expr(&mut frag, HirExprKind::Symbol(enabled), bool_ty);
        let read_gain = add_expr(&mut frag, HirExprKind::Symbol(gain), f32_ty);
        let s1 = add_stmt(&mut frag, HirStmtKind::Expr(read_enabled));
        let s2 = add_stmt(&mut frag, HirStmtKind::Expr(read_gain));
        add_main(&mut frag, vec![s1, s2], true);

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Fragment, frag)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = pack_env();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_uniforms_and_buffers(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            None,
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let block = reflection
            .uniform_blocks
            .iter()
            .find(|b| b.kind == UniformBlockKind::PackedLoose)
            .expect("packed loose block");
        assert_eq!((block.set, block.binding), (0, 0));
        let names: Vec<&str> = block.fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "hz_target",
                "hz_fog_color",
                "gbufferModelView",
                "enabled",
                "gain",
                "stops",
            ]
        );

        let enabled_f = block.fields.iter().find(|f| f.name == "enabled").unwrap();
        assert!(enabled_f.is_bool_promoted);
        assert_eq!(
            *reflection.types.get(enabled_f.declared_ty),
            Type::Scalar(ScalarTy::Bool)
        );
        assert_eq!(
            *reflection.types.get(enabled_f.stored_ty),
            Type::Scalar(ScalarTy::I32)
        );
        let en_word = u32::from_le_bytes(
            block.initial_values[enabled_f.offset as usize..enabled_f.offset as usize + 4]
                .try_into()
                .unwrap(),
        );
        assert_eq!(en_word, 1);

        let gain_f = block.fields.iter().find(|f| f.name == "gain").unwrap();
        let gain_word = u32::from_le_bytes(
            block.initial_values[gain_f.offset as usize..gain_f.offset as usize + 4]
                .try_into()
                .unwrap(),
        );
        assert_eq!(gain_word, 0.375f32.to_bits());

        let stops_f = block.fields.iter().find(|f| f.name == "stops").unwrap();
        let off = stops_f.offset as usize;
        assert_eq!(
            u32::from_le_bytes(block.initial_values[off..off + 4].try_into().unwrap()),
            0.125f32.to_bits()
        );
        assert_eq!(
            u32::from_le_bytes(block.initial_values[off + 16..off + 20].try_into().unwrap()),
            0.375f32.to_bits()
        );
        assert_eq!(
            u32::from_le_bytes(block.initial_values[off + 32..off + 36].try_into().unwrap()),
            0.875f32.to_bits()
        );

        let stage = &program.stages[&StageKind::Fragment];
        let entry = stage.entry.unwrap();
        let HirStmtKind::Expr(first_expr) = stage.stmts[stage.functions[entry].body[0]].kind else {
            panic!("expected expr stmt");
        };
        assert!(matches!(
            stage.exprs[first_expr].kind,
            HirExprKind::Coerce {
                kind: Coercion::I32ToBool,
                ..
            }
        ));
    }

    #[test]
    fn route_groups_const_overrides_and_matrix_aliases() {
        let mut vert = empty_stage_with_version(StageKind::Vertex, 460, Profile::Core);
        let mut frag = empty_stage_with_version(StageKind::Fragment, 460, Profile::Core);

        let f32_v = vert.types.intern(Type::Scalar(ScalarTy::F32));
        let i32_v = vert.types.intern(Type::Scalar(ScalarTy::I32));
        let mat4_v = vert.types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Four,
            rows: VecSize::Four,
        });
        let mat3_v = vert.types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Three,
            rows: VecSize::Three,
        });

        let alpha_v = add_loose(&mut vert, "alphaTestRef", f32_v, None);
        let mvm_v = add_loose(&mut vert, "modelViewMatrix", mat4_v, None);
        let nm_v = add_loose(&mut vert, "normalMatrix", mat3_v, None);
        let tm_v = add_loose(&mut vert, "textureMatrix", mat4_v, None);
        let rs_v = add_loose(&mut vert, "renderStage", i32_v, None);

        let e_alpha = add_expr(&mut vert, HirExprKind::Symbol(alpha_v), f32_v);
        let e_tm = add_expr(&mut vert, HirExprKind::Symbol(tm_v), mat4_v);
        let e_rs = add_expr(&mut vert, HirExprKind::Symbol(rs_v), i32_v);
        let stmts = [e_alpha, e_tm, e_rs]
            .into_iter()
            .map(|e| add_stmt(&mut vert, HirStmtKind::Expr(e)))
            .collect();
        add_main(&mut vert, stmts, true);

        let mat4_f = frag.types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Four,
            rows: VecSize::Four,
        });
        let _tm_f = add_loose(&mut frag, "textureMatrix", mat4_f, None);
        add_main(&mut frag, Vec::new(), true);

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Vertex, vert), (StageKind::Fragment, frag)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = pack_env();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_uniforms_and_buffers(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            None,
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let packed = reflection
            .uniform_blocks
            .iter()
            .find(|b| b.kind == UniformBlockKind::PackedLoose)
            .unwrap();
        assert!(!packed.fields.iter().any(|f| f.name == "alphaTestRef"));
        assert!(!packed.fields.iter().any(|f| f.name == "modelViewMatrix"));
        assert!(!packed.fields.iter().any(|f| f.name == "normalMatrix"));
        assert!(!packed.fields.iter().any(|f| f.name == "renderStage"));
        assert!(packed.fields.iter().any(|f| f.name == "textureMatrix"));

        let draw = reflection
            .uniform_blocks
            .iter()
            .find(|b| b.kind == UniformBlockKind::RouteGroup)
            .unwrap();
        assert_eq!((draw.set, draw.binding), (2, 0));
        assert!(
            used.bindings
                .get(&(2, 0))
                .is_some_and(|m| m.contains(StageKind::Vertex))
        );

        let v = &program.stages[&StageKind::Vertex];
        assert!(matches!(
            v.symbols.symbols[mvm_v].kind,
            SymbolKind::Builtin(BuiltinVar::ModelViewMatrix)
        ));
        assert!(matches!(
            v.symbols.symbols[nm_v].kind,
            SymbolKind::Builtin(BuiltinVar::NormalMatrix)
        ));
        assert!(matches!(
            v.exprs[e_alpha].kind,
            HirExprKind::Const(ConstValue::F32(_))
        ));
        assert!(matches!(v.exprs[e_tm].kind, HirExprKind::Index { .. }));
    }

    #[test]
    fn cross_stage_default_mismatch_and_type_mismatch_diagnostics() {
        let mut vert = empty_stage_with_version(StageKind::Vertex, 430, Profile::Core);
        let mut frag = empty_stage_with_version(StageKind::Fragment, 430, Profile::Core);

        let f32_v = vert.types.intern(Type::Scalar(ScalarTy::F32));
        let f32_f = frag.types.intern(Type::Scalar(ScalarTy::F32));
        let i32_f = frag.types.intern(Type::Scalar(ScalarTy::I32));

        add_loose(&mut vert, "gain", f32_v, Some(ConstValue::F32(0.25)));
        add_loose(&mut frag, "gain", f32_f, Some(ConstValue::F32(0.75)));
        add_loose(&mut vert, "bad", f32_v, None);
        add_loose(&mut frag, "bad", i32_f, None);
        add_main(&mut vert, Vec::new(), true);
        add_main(&mut frag, Vec::new(), true);

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Vertex, vert), (StageKind::Fragment, frag)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = pack_env();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_uniforms_and_buffers(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            None,
            &mut diags,
        );
        assert!(diags.as_slice().iter().any(|d| {
            d.code == DiagCode::UniformDefaultMismatch && d.severity == Severity::Error
        }));
        assert!(diags.as_slice().iter().any(|d| {
            d.code == DiagCode::CrossStageTypeMismatch && d.severity == Severity::Error
        }));
    }

    #[test]
    fn push_constant_emulation_and_size_limit_and_unknown_blocks() {
        let mut frag = empty_stage_with_version(StageKind::Fragment, 450, Profile::Core);
        let vec4_ty = frag.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let pc_ty = frag.types.intern(Type::Struct(StructDef {
            name: Some("PushData".to_owned()),
            fields: vec![
                make_field("a", vec4_ty, None),
                make_field("b", vec4_ty, None),
            ],
            layout: Some(LayoutRule::Std140),
            size: 0,
            align: 16,
            is_interface_block: true,
        }));
        let pc_sym = add_global(
            &mut frag,
            "pc",
            pc_ty,
            SymbolKind::UniformBlock {
                block_name: "PushData".to_owned(),
            },
        );
        frag.symbols.symbols[pc_sym].is_push_constant = true;

        let _unk_sym = add_global(
            &mut frag,
            "u",
            pc_ty,
            SymbolKind::UniformBlock {
                block_name: "UnknownBlock".to_owned(),
            },
        );
        add_main(&mut frag, Vec::new(), true);

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Fragment, frag)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let mut env = Environment::default();
        env.uniforms.push_constant_binding = Some((1, 0, 16));
        env.uniforms.reject_unknown_blocks = true;
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_uniforms_and_buffers(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            Some(&|_| false),
            &mut diags,
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::PushConstantSizeExceeded)
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UndeclaredResource)
        );
        let stage = &program.stages[&StageKind::Fragment];
        assert!(!stage.symbols.symbols[pc_sym].is_push_constant);
        assert_eq!(stage.symbols.symbols[pc_sym].binding.set, Some(1));
        assert_eq!(stage.symbols.symbols[pc_sym].binding.binding, Some(0));
    }

    #[test]
    fn legacy_loose_members_map_to_fixed_block_and_other_loose_rejected() {
        let mut frag = empty_stage_with_version(StageKind::Fragment, 450, Profile::Core);
        let f32_ty = frag.types.intern(Type::Scalar(ScalarTy::F32));
        let fog_ty = frag.types.intern(Type::Struct(StructDef {
            name: Some("Fog".to_owned()),
            fields: vec![make_field("FogStart", f32_ty, None)],
            layout: Some(LayoutRule::Std140),
            size: 0,
            align: 16,
            is_interface_block: true,
        }));
        let _fog_sym = add_global(
            &mut frag,
            "Fog",
            fog_ty,
            SymbolKind::UniformBlock {
                block_name: "Fog".to_owned(),
            },
        );

        let loose_fog = add_loose(&mut frag, "FogStart", f32_ty, None);
        let _bad_loose = add_loose(&mut frag, "ExtraLoose", f32_ty, None);

        let read_fog = add_expr(&mut frag, HirExprKind::Symbol(loose_fog), f32_ty);
        let s1 = add_stmt(&mut frag, HirStmtKind::Expr(read_fog));
        add_main(&mut frag, vec![s1], true);

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Fragment, frag)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let mut env = Environment::default();
        env.uniforms.fixed_blocks.push(NamedBinding {
            name: "Fog".to_owned(),
            set: 0,
            binding: 2,
        });
        env.uniforms
            .legacy_loose_members
            .insert("FogStart".to_owned());
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_uniforms_and_buffers(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            None,
            &mut diags,
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UndeclaredResource)
        );
        assert!(
            used.bindings
                .get(&(0, 2))
                .is_some_and(|m| m.contains(StageKind::Fragment))
        );
        let stage = &program.stages[&StageKind::Fragment];
        assert!(matches!(
            stage.exprs[read_fog].kind,
            HirExprKind::Field { field_index: 0, .. }
        ));
    }

    #[test]
    fn storage_buffer_bool_lowering_reads_writes_structs_and_out_params() {
        let mut comp = empty_stage_with_version(StageKind::Compute, 430, Profile::Core);
        let bool_ty = comp.types.intern(Type::Scalar(ScalarTy::Bool));
        let bvec2_ty = comp.types.intern(Type::Vector {
            scalar: ScalarTy::Bool,
            size: VecSize::Two,
        });
        let void_ty = comp.types.intern(Type::Void);

        let item_ty = comp.types.intern(Type::Struct(StructDef {
            name: Some("Item".to_owned()),
            fields: vec![make_field("active", bool_ty, None)],
            layout: None,
            size: 0,
            align: 4,
            is_interface_block: false,
        }));

        let block_ty = comp.types.intern(Type::Struct(StructDef {
            name: Some("State".to_owned()),
            fields: vec![
                make_field("flag", bool_ty, None),
                make_field("mask", bvec2_ty, None),
                make_field("item", item_ty, None),
            ],
            layout: Some(LayoutRule::Std430),
            size: 0,
            align: 8,
            is_interface_block: true,
        }));

        let buf_sym = add_global(
            &mut comp,
            "state",
            block_ty,
            SymbolKind::StorageBlock {
                block_name: "State".to_owned(),
            },
        );
        comp.symbols.symbols[buf_sym].binding.binding = Some(2);
        comp.symbols.symbols[buf_sym].memory.readonly = true;

        let p_sym = add_symbol(
            &mut comp,
            "f",
            bool_ty,
            SymbolKind::Param {
                dir: ParamDir::InOut,
            },
        );
        let flip_fn = add_fn(
            &mut comp,
            "flip",
            vec![(p_sym, ParamDir::InOut)],
            void_ty,
            Vec::new(),
            true,
        );

        let b1 = add_expr(&mut comp, HirExprKind::Symbol(buf_sym), block_ty);
        let f1 = add_expr(
            &mut comp,
            HirExprKind::Field {
                base: b1,
                field_index: 0,
            },
            bool_ty,
        );
        let lit_true = add_expr(
            &mut comp,
            HirExprKind::Const(ConstValue::Bool(true)),
            bool_ty,
        );
        let assign_flag = add_expr(
            &mut comp,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: f1,
                rhs: lit_true,
            },
            bool_ty,
        );
        let s_assign = add_stmt(&mut comp, HirStmtKind::Expr(assign_flag));

        let local_item = add_symbol(&mut comp, "local_item", item_ty, SymbolKind::Local);
        let b2 = add_expr(&mut comp, HirExprKind::Symbol(buf_sym), block_ty);
        let f_item = add_expr(
            &mut comp,
            HirExprKind::Field {
                base: b2,
                field_index: 2,
            },
            item_ty,
        );
        let s_copy = add_stmt(
            &mut comp,
            HirStmtKind::LocalDecl {
                symbol: local_item,
                init: Some(f_item),
            },
        );

        let b3 = add_expr(&mut comp, HirExprKind::Symbol(buf_sym), block_ty);
        let f3 = add_expr(
            &mut comp,
            HirExprKind::Field {
                base: b3,
                field_index: 0,
            },
            bool_ty,
        );
        let call_flip = add_expr(
            &mut comp,
            HirExprKind::Call {
                target: CallTarget::User(flip_fn),
                args: vec![f3],
            },
            void_ty,
        );
        let s_call = add_stmt(&mut comp, HirStmtKind::Expr(call_flip));

        let main_id = add_main(&mut comp, vec![s_assign, s_copy, s_call], true);

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Compute, comp)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = pack_env();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_uniforms_and_buffers(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            None,
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let stage = &program.stages[&StageKind::Compute];
        assert_eq!(stage.symbols.symbols[buf_sym].binding.set, Some(4));
        assert_eq!(stage.symbols.symbols[buf_sym].binding.binding, Some(2));
        assert!(!stage.symbols.symbols[buf_sym].memory.readonly);
        assert!(!stage.types.contains_scalar(
            stage.symbols.symbols[buf_sym].ty,
            ScalarTy::Bool,
            limits.max_type_depth
        ));
        assert!(stage.types.contains_scalar(
            stage.symbols.symbols[local_item].ty,
            ScalarTy::Bool,
            limits.max_type_depth
        ));
        let HirStmtKind::LocalDecl {
            init: Some(init_expr),
            ..
        } = stage.stmts[s_copy].kind
        else {
            panic!("expected local decl");
        };
        assert!(matches!(
            stage.exprs[init_expr].kind,
            HirExprKind::Call {
                target: CallTarget::User(_),
                ..
            }
        ));
        assert!(matches!(
            &stage.stmts[s_call].kind,
            HirStmtKind::Block(b) if b.len() == 3
        ));
        assert!(stage.functions[main_id].body.len() >= 4);
        assert_eq!(reflection.storage_buffers.len(), 1);
        assert_eq!(reflection.storage_buffers[0].set, 4);
        assert_eq!(reflection.storage_buffers[0].binding, 2);
        assert!(!reflection.storage_buffers[0].readonly);
    }

    #[test]
    fn buffer_bool_unsupported_when_disabled_and_fixed_buffers() {
        let mut comp = empty_stage_with_version(StageKind::Compute, 430, Profile::Core);
        let bool_ty = comp.types.intern(Type::Scalar(ScalarTy::Bool));
        let block_ty = comp.types.intern(Type::Struct(StructDef {
            name: Some("Flags".to_owned()),
            fields: vec![make_field("flag", bool_ty, None)],
            layout: Some(LayoutRule::Std430),
            size: 0,
            align: 4,
            is_interface_block: true,
        }));
        let buf_sym = add_global(
            &mut comp,
            "flags",
            block_ty,
            SymbolKind::StorageBlock {
                block_name: "Flags".to_owned(),
            },
        );
        comp.symbols.symbols[buf_sym].memory.readonly = true;
        add_main(&mut comp, Vec::new(), true);

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Compute, comp)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let mut env = Environment::default();
        env.buffers.fixed_buffers.push(NamedBinding {
            name: "Flags".to_owned(),
            set: 1,
            binding: 3,
        });
        env.buffers.lower_buffer_bools = false;
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_uniforms_and_buffers(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            None,
            &mut diags,
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::BufferBoolUnsupported)
        );
        assert_eq!(reflection.storage_buffers.len(), 1);
        assert_eq!(
            (
                reflection.storage_buffers[0].set,
                reflection.storage_buffers[0].binding
            ),
            (1, 3)
        );
        assert!(reflection.storage_buffers[0].readonly);
    }

    #[test]
    fn storage_buffer_remap_set_rejects_explicit_set_and_missing_binding() {
        let mut comp = empty_stage_with_version(StageKind::Compute, 430, Profile::Core);
        let u32_ty = comp.types.intern(Type::Scalar(ScalarTy::U32));
        let block_ty = comp.types.intern(Type::Struct(StructDef {
            name: Some("Buf".to_owned()),
            fields: vec![make_field("x", u32_ty, None)],
            layout: Some(LayoutRule::Std430),
            size: 0,
            align: 4,
            is_interface_block: true,
        }));
        let with_set = add_global(
            &mut comp,
            "a",
            block_ty,
            SymbolKind::StorageBlock {
                block_name: "WithSet".to_owned(),
            },
        );
        comp.symbols.symbols[with_set].binding.set = Some(1);
        comp.symbols.symbols[with_set].binding.binding = Some(0);
        let _no_binding = add_global(
            &mut comp,
            "b",
            block_ty,
            SymbolKind::StorageBlock {
                block_name: "NoBinding".to_owned(),
            },
        );
        add_main(&mut comp, Vec::new(), true);

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Compute, comp)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let mut env = Environment::default();
        env.buffers.remap_set = Some(4);
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_uniforms_and_buffers(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            None,
            &mut diags,
        );
        let invalid_count = diags
            .as_slice()
            .iter()
            .filter(|d| d.code == DiagCode::InvalidLayoutQualifier)
            .count();
        assert_eq!(invalid_count, 2);
    }

    #[test]
    fn double_uniform_without_float64_unused_pads_and_used_errors() {
        let mut frag = empty_stage_with_version(StageKind::Fragment, 430, Profile::Core);
        let f64_ty = frag.types.intern(Type::Scalar(ScalarTy::F64));
        let f32_ty = frag.types.intern(Type::Scalar(ScalarTy::F32));
        let _unused_d = add_loose(&mut frag, "unknown", f64_ty, Some(ConstValue::F64(2.0)));
        let kept = add_loose(&mut frag, "kept", f32_ty, Some(ConstValue::F32(0.625)));
        let read_kept = add_expr(&mut frag, HirExprKind::Symbol(kept), f32_ty);
        let stmt = add_stmt(&mut frag, HirStmtKind::Expr(read_kept));
        add_main(&mut frag, vec![stmt], true);

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Fragment, frag)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = pack_env();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_uniforms_and_buffers(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            None,
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert!(diags.as_slice().iter().any(|d| {
            d.severity == Severity::Warning
                && d.code == DiagCode::UniformDefaultNonConst
                && d.message.contains("unknown")
        }));
        let stage = &program.stages[&StageKind::Fragment];
        for &gid in &stage.globals {
            assert!(!stage.types.contains_scalar(
                stage.symbols.symbols[gid].ty,
                ScalarTy::F64,
                limits.max_type_depth
            ));
        }

        // Now verify a used `double` uniform without FLOAT64 emits an error.
        let mut frag2 = empty_stage_with_version(StageKind::Fragment, 430, Profile::Core);
        let f64_ty2 = frag2.types.intern(Type::Scalar(ScalarTy::F64));
        let used_d = add_loose(&mut frag2, "used_d", f64_ty2, Some(ConstValue::F64(2.0)));
        let read_d = add_expr(&mut frag2, HirExprKind::Symbol(used_d), f64_ty2);
        let s_d = add_stmt(&mut frag2, HirStmtKind::Expr(read_d));
        add_main(&mut frag2, vec![s_d], true);
        let mut program2 = TypedProgram {
            stages: BTreeMap::from([(StageKind::Fragment, frag2)]),
            diagnostics: Vec::new(),
        };
        let mut reflection2 = ProgramReflection::default();
        let mut used2 = UsedResources::default();
        let mut diags2 = DiagnosticBag::new(64);
        lower_uniforms_and_buffers(
            &mut program2,
            &mut reflection2,
            &mut used2,
            &env,
            &limits,
            None,
            &mut diags2,
        );
        assert!(
            diags2.as_slice().iter().any(|d| {
                d.severity == Severity::Error && d.code == DiagCode::UnsupportedFeature
            })
        );
    }

    #[test]
    fn geometry_fold_pull_buffer_preserved_under_remap_set_and_unify_access() {
        use crate::env::GeometryFoldConfig;
        use crate::hir::{GeomInputPrim, GeomOutputPrim, GeometryLayout};
        use crate::lower::geometry_fold::lower_geometry_fold;

        let mut vert = empty_stage_with_version(StageKind::Vertex, 430, Profile::Core);
        let vec4_v = vert.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let pos_in = add_global(&mut vert, "in_pos", vec4_v, SymbolKind::StageInput);
        vert.symbols.symbols[pos_in].span = Span::new(10, 16);
        vert.symbols.symbols[pos_in].binding.location = Some(0);
        let gl_pos_v = add_symbol(
            &mut vert,
            "gl_Position",
            vec4_v,
            SymbolKind::Builtin(BuiltinVar::Position),
        );
        let lhs = add_expr(&mut vert, HirExprKind::Symbol(gl_pos_v), vec4_v);
        let rhs = add_expr(&mut vert, HirExprKind::Symbol(pos_in), vec4_v);
        let assign = add_expr(
            &mut vert,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs,
                rhs,
            },
            vec4_v,
        );
        let s_assign = add_stmt(&mut vert, HirStmtKind::Expr(assign));
        add_main(&mut vert, vec![s_assign], true);

        // Also add a user-authored SSBO at binding = 0 (no set), to verify remapping to set 2.
        let u32_v = vert.types.intern(Type::Scalar(ScalarTy::U32));
        let pack_ssbo_ty = vert.types.intern(Type::Struct(StructDef {
            name: Some("PackCounters".to_owned()),
            fields: vec![make_field("count", u32_v, Some(0))],
            layout: Some(LayoutRule::Std430),
            size: 4,
            align: 4,
            is_interface_block: true,
        }));
        let pack_ssbo = add_global(
            &mut vert,
            "counters",
            pack_ssbo_ty,
            SymbolKind::StorageBlock {
                block_name: "PackCounters".to_owned(),
            },
        );
        vert.symbols.symbols[pack_ssbo].span = Span::new(20, 40);
        vert.symbols.symbols[pack_ssbo].binding.binding = Some(0);
        vert.symbols.symbols[pack_ssbo].memory.readonly = true;

        // Add a dynamic uniform block on set 1 to ensure it skips reserved (1, 0).
        let dyn_ubo_ty = vert.types.intern(Type::Struct(StructDef {
            name: Some("DynBlock".to_owned()),
            fields: vec![make_field("v", vec4_v, Some(0))],
            layout: Some(LayoutRule::Std140),
            size: 16,
            align: 16,
            is_interface_block: true,
        }));
        let dyn_ubo = add_global(
            &mut vert,
            "dyn_b",
            dyn_ubo_ty,
            SymbolKind::UniformBlock {
                block_name: "DynBlock".to_owned(),
            },
        );
        vert.symbols.symbols[dyn_ubo].span = Span::new(41, 60);

        let mut geom = empty_stage_with_version(StageKind::Geometry, 430, Profile::Core);
        geom.geometry_layout = Some(GeometryLayout {
            input_prim: GeomInputPrim::Triangles,
            output_prim: GeomOutputPrim::TriangleStrip,
            max_vertices: 3,
            invocations: 1,
        });
        let emit = add_stmt(&mut geom, HirStmtKind::EmitVertex { stream: 0 });
        let end_p = add_stmt(&mut geom, HirStmtKind::EndPrimitive { stream: 0 });
        add_main(&mut geom, vec![emit, emit, emit, end_p], true);

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Vertex, vert), (StageKind::Geometry, geom)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let mut env = Environment {
            geometry: Some(GeometryFoldConfig {
                vertex_pull_set: 1,
                vertex_pull_binding: 0,
                guard_side_effects_once: true,
                vertices_per_emitted_primitive: 3,
                ..Default::default()
            }),
            ..Default::default()
        };
        env.uniforms.dynamic_block_set = 1;
        env.uniforms.dynamic_block_first_binding = 0;
        env.buffers.remap_set = Some(2);
        env.buffers.unify_access_qualifiers = true;
        env.buffers.reject_unknown_buffers = false;
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_geometry_fold(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            &mut diags,
        );
        lower_uniforms_and_buffers(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            None,
            &mut diags,
        );

        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        // Pull buffer stays at (1, 0), readonly = true, and appears once in reflection.
        let pull_refls: Vec<_> = reflection
            .storage_buffers
            .iter()
            .filter(|sb| sb.set == 1 && sb.binding == 0)
            .collect();
        assert_eq!(pull_refls.len(), 1, "{:?}", reflection.storage_buffers);
        assert!(pull_refls[0].readonly);

        let vs = &program.stages[&StageKind::Vertex];
        let pull_sym = vs
            .globals
            .iter()
            .copied()
            .find(|&gid| {
                let s = &vs.symbols.symbols[gid];
                matches!(s.kind, SymbolKind::StorageBlock { .. })
                    && s.binding.set == Some(1)
                    && s.binding.binding == Some(0)
            })
            .expect("vertex pull buffer symbol");
        assert!(vs.symbols.symbols[pull_sym].memory.readonly);

        // User SSBO remapped cleanly to (2, 0) with readonly unified to false.
        assert_eq!(vs.symbols.symbols[pack_ssbo].binding.set, Some(2));
        assert_eq!(vs.symbols.symbols[pack_ssbo].binding.binding, Some(0));
        assert!(!vs.symbols.symbols[pack_ssbo].memory.readonly);

        // Dynamic UBO on set 1 skipped reserved (1, 0) and landed at (1, 1).
        assert_eq!(vs.symbols.symbols[dyn_ubo].binding.set, Some(1));
        assert_eq!(vs.symbols.symbols[dyn_ubo].binding.binding, Some(1));
    }

    #[test]
    fn non_finite_const_override_emits_error_at_symbol_span() {
        let mut frag = empty_stage_with_version(StageKind::Fragment, 430, Profile::Core);
        let f32_ty = frag.types.intern(Type::Scalar(ScalarTy::F32));
        let u_nan = add_loose(&mut frag, "u_nan", f32_ty, None);
        frag.symbols.symbols[u_nan].span = Span::new(12, 17);
        let u_inf = add_loose(&mut frag, "u_inf", f32_ty, None);
        frag.symbols.symbols[u_inf].span = Span::new(25, 30);
        let e1 = add_expr_at(
            &mut frag,
            HirExprKind::Symbol(u_nan),
            f32_ty,
            Span::new(40, 45),
        );
        let s1 = add_stmt_at(&mut frag, HirStmtKind::Expr(e1), Span::new(40, 45));
        add_main(&mut frag, vec![s1], true);

        let mut env = pack_env();
        env.uniforms
            .const_overrides
            .insert("u_nan".to_owned(), ConstUniformValue::Float(f32::NAN));
        env.uniforms
            .const_overrides
            .insert("u_inf".to_owned(), ConstUniformValue::Float(f32::INFINITY));

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Fragment, frag)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_uniforms_and_buffers(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            None,
            &mut diags,
        );

        let non_finite: Vec<_> = diags
            .as_slice()
            .iter()
            .filter(|d| d.severity == Severity::Error && d.code == DiagCode::NonFiniteConstExpr)
            .collect();
        assert_eq!(non_finite.len(), 2, "{:?}", diags.as_slice());
        assert!(non_finite.iter().any(|d| d.message.contains("u_nan")));
        assert!(non_finite.iter().any(|d| d.message.contains("u_inf")));
        // Symbol expression must not have been silently replaced with Const(0.0).
        let stage = &program.stages[&StageKind::Fragment];
        assert!(
            !matches!(stage.exprs[e1].kind, HirExprKind::Const(_)),
            "non-finite override must not fold to a constant"
        );
    }

    #[test]
    fn non_const_and_unadaptable_loose_uniform_defaults_emit_errors() {
        let mut frag = empty_stage_with_version(StageKind::Fragment, 430, Profile::Core);
        let f32_ty = frag.types.intern(Type::Scalar(ScalarTy::F32));
        let vec3_ty = frag.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Three,
        });

        let runtime_u = add_loose(&mut frag, "runtime_u", f32_ty, None);
        let hoisted_expr = add_expr(&mut frag, HirExprKind::ZeroValue, f32_ty);
        frag.global_inits.push((runtime_u, hoisted_expr));

        let _nan_default = add_loose(&mut frag, "nan_u", f32_ty, Some(ConstValue::F32(f32::NAN)));
        let _bad_vec = add_loose(
            &mut frag,
            "bad_vec",
            vec3_ty,
            Some(ConstValue::Composite {
                ty: vec3_ty,
                elements: vec![ConstValue::F32(1.0), ConstValue::F32(2.0)],
            }),
        );
        add_main(&mut frag, Vec::new(), true);

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Fragment, frag)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = pack_env();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_uniforms_and_buffers(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            None,
            &mut diags,
        );

        let errors: Vec<_> = diags
            .as_slice()
            .iter()
            .filter(|d| d.severity == Severity::Error && d.code == DiagCode::UniformDefaultNonConst)
            .collect();
        assert_eq!(errors.len(), 3, "{:?}", diags.as_slice());
        assert!(errors.iter().any(|d| d.message.contains("runtime_u")));
        assert!(errors.iter().any(|d| d.message.contains("nan_u")));
        assert!(errors.iter().any(|d| d.message.contains("bad_vec")));
    }

    #[test]
    fn double_uniform_reachability_across_stages_and_helper_calls() {
        // Case A: Vertex leaves `d` unused; Fragment reads `d` via a helper called from main (despite stale `reachable = false`).
        let mut vert = empty_stage_with_version(StageKind::Vertex, 430, Profile::Core);
        let f64_v = vert.types.intern(Type::Scalar(ScalarTy::F64));
        let _d_vert = add_loose(&mut vert, "shared_d", f64_v, Some(ConstValue::F64(2.0)));
        add_main(&mut vert, Vec::new(), true);

        let mut frag = empty_stage_with_version(StageKind::Fragment, 430, Profile::Core);
        let f64_f = frag.types.intern(Type::Scalar(ScalarTy::F64));
        let d_frag = add_loose(&mut frag, "shared_d", f64_f, Some(ConstValue::F64(2.0)));
        let read_expr = add_expr(&mut frag, HirExprKind::Symbol(d_frag), f64_f);
        let ret_stmt = add_stmt(&mut frag, HirStmtKind::Return(Some(read_expr)));
        let helper_fid = add_fn(
            &mut frag,
            "read_d",
            Vec::new(),
            f64_f,
            vec![ret_stmt],
            false,
        );
        let call_expr = add_expr(
            &mut frag,
            HirExprKind::Call {
                target: CallTarget::User(helper_fid),
                args: Vec::new(),
            },
            f64_f,
        );
        let call_stmt = add_stmt(&mut frag, HirStmtKind::Expr(call_expr));
        add_main(&mut frag, vec![call_stmt], true);

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Vertex, vert), (StageKind::Fragment, frag)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = pack_env();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_uniforms_and_buffers(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            None,
            &mut diags,
        );
        assert!(
            diags.as_slice().iter().any(|d| {
                d.severity == Severity::Error
                    && d.code == DiagCode::UnsupportedFeature
                    && d.message.contains("shared_d")
            }),
            "{:?}",
            diags.as_slice()
        );
        assert!(
            !diags
                .as_slice()
                .iter()
                .any(|d| d.severity == Severity::Warning),
            "used double uniform must not emit a using-zero warning: {:?}",
            diags.as_slice()
        );

        // Case B: `double` uniform used only in a dead Vertex function (int init `2`) and unused in Fragment -> warning + zero padding.
        let mut vert2 = empty_stage_with_version(StageKind::Vertex, 430, Profile::Core);
        let f64_v2 = vert2.types.intern(Type::Scalar(ScalarTy::F64));
        let f32_v2 = vert2.types.intern(Type::Scalar(ScalarTy::F32));
        let d_dead = add_loose(&mut vert2, "dead_d", f64_v2, Some(ConstValue::I32(2)));
        let _kept = add_loose(&mut vert2, "kept", f32_v2, Some(ConstValue::F32(0.625)));
        let dead_read = add_expr(&mut vert2, HirExprKind::Symbol(d_dead), f64_v2);
        let dead_ret = add_stmt(&mut vert2, HirStmtKind::Return(Some(dead_read)));
        add_fn(
            &mut vert2,
            "dead_fn",
            Vec::new(),
            f64_v2,
            vec![dead_ret],
            true,
        );
        add_main(&mut vert2, Vec::new(), true);

        let mut program2 = TypedProgram {
            stages: BTreeMap::from([(StageKind::Vertex, vert2)]),
            diagnostics: Vec::new(),
        };
        let mut reflection2 = ProgramReflection::default();
        let mut used2 = UsedResources::default();
        let mut diags2 = DiagnosticBag::new(64);
        lower_uniforms_and_buffers(
            &mut program2,
            &mut reflection2,
            &mut used2,
            &env,
            &limits,
            None,
            &mut diags2,
        );
        assert!(!diags2.has_errors(), "{:?}", diags2.as_slice());
        assert!(diags2.as_slice().iter().any(|d| {
            d.severity == Severity::Warning
                && d.code == DiagCode::UniformDefaultNonConst
                && d.message.contains("dead_d")
                && d.message.contains("using zero")
        }));
        let block = reflection2
            .uniform_blocks
            .iter()
            .find(|b| b.kind == UniformBlockKind::PackedLoose)
            .expect("packed block");
        let dead_field = block.fields.iter().find(|f| f.name == "dead_d").unwrap();
        let off = dead_field.offset as usize;
        assert_eq!(&block.initial_values[off..off + 8], &[0u8; 8]);
    }

    #[test]
    fn buffer_call_indices_capture_mutable_and_volatile_reads() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 430, Profile::Core);
        let bool_ty = stage.types.intern(Type::Scalar(ScalarTy::Bool));
        let int_ty = stage.types.intern(Type::Scalar(ScalarTy::I32));
        let uint_ty = stage.types.intern(Type::Scalar(ScalarTy::U32));
        let array_ty = stage.types.intern(Type::Array {
            elem: bool_ty,
            size: ArraySize::Constant(4),
            stride: None,
        });
        let array = add_symbol(&mut stage, "flags", array_ty, SymbolKind::Local);
        let base = add_expr(&mut stage, HirExprKind::Symbol(array), array_ty);
        let global = add_global(&mut stage, "idx", int_ty, SymbolKind::GlobalPrivate);
        let global_read = add_expr(&mut stage, HirExprKind::Symbol(global), int_ty);
        let volatile = add_symbol(&mut stage, "vol_idx", int_ty, SymbolKind::Local);
        stage.symbols.symbols[volatile].memory.volatile = true;
        let volatile_read = add_expr(&mut stage, HirExprKind::Symbol(volatile), int_ty);
        let zero = add_expr(&mut stage, HirExprKind::ZeroValue, int_ty);
        let local = add_symbol(&mut stage, "local_idx", int_ty, SymbolKind::Local);
        let local_read = add_expr(&mut stage, HirExprKind::Symbol(local), int_ty);
        let coerced_local = add_expr(
            &mut stage,
            HirExprKind::Coerce {
                expr: local_read,
                kind: Coercion::IntToUint,
            },
            uint_ty,
        );

        let limits = Limits::default();
        let mut diags = DiagnosticBag::default();
        let mut rewriter = BoolRewriter {
            stage: &mut stage,
            lowered_blocks: BTreeMap::new(),
            conv_helpers: BTreeMap::new(),
            temp_locals: Vec::new(),
            temp_counter: 0,
            limits: &limits,
            diags: &mut diags,
        };
        for (index, capture) in [
            (global_read, true),
            (volatile_read, true),
            (coerced_local, true),
            (zero, false),
        ] {
            let indexed = add_expr(rewriter.stage, HirExprKind::Index { base, index }, bool_ty);
            let mut pre_exprs = Vec::new();
            rewriter.capture_chain_indices(indexed, &mut pre_exprs, 0);
            let HirExprKind::Index {
                index: rewritten, ..
            } = rewriter.stage.exprs[indexed].kind
            else {
                panic!("expected an indexed place");
            };
            if capture {
                let [assignment] = pre_exprs.as_slice() else {
                    panic!("expected one index capture");
                };
                let HirExprKind::Assign {
                    op: AssignOp::Assign,
                    lhs,
                    rhs,
                } = rewriter.stage.exprs[*assignment].kind
                else {
                    panic!("expected an assignment to the captured index");
                };
                assert_eq!(rhs, index);
                let tmp = *rewriter.temp_locals.last().expect("index temporary");
                assert!(
                    matches!(rewriter.stage.exprs[lhs].kind, HirExprKind::Symbol(id) if id == tmp)
                );
                assert!(
                    matches!(rewriter.stage.exprs[rewritten].kind, HirExprKind::Symbol(id) if id == tmp)
                );
            } else {
                assert!(pre_exprs.is_empty());
                assert_eq!(rewritten, index);
            }
        }
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
    }

    #[test]
    fn bool_rewriter_depth_overflow_emits_error() {
        let mut frag = empty_stage_with_version(StageKind::Fragment, 430, Profile::Core);
        let bool_ty = frag.types.intern(Type::Scalar(ScalarTy::Bool));
        let flag = add_loose(&mut frag, "flag", bool_ty, None);
        let read_flag = add_expr_at(
            &mut frag,
            HirExprKind::Symbol(flag),
            bool_ty,
            Span::new(5, 9),
        );
        let mut stmt = add_stmt_at(&mut frag, HirStmtKind::Expr(read_flag), Span::new(5, 9));
        for _ in 0..70 {
            stmt = add_stmt_at(&mut frag, HirStmtKind::Block(vec![stmt]), Span::new(5, 9));
        }
        add_main(&mut frag, vec![stmt, stmt], true);

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Fragment, frag)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = pack_env();
        let limits = Limits {
            max_parse_depth: 1,
            ..Default::default()
        };
        let mut diags = DiagnosticBag::new(64);

        lower_uniforms_and_buffers(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            None,
            &mut diags,
        );
        let depth_errors: Vec<_> = diags
            .as_slice()
            .iter()
            .filter(|d| d.severity == Severity::Error && d.code == DiagCode::ParseDepthExceeded)
            .collect();
        assert_eq!(depth_errors.len(), 1, "{:?}", diags.as_slice());
        assert_eq!(depth_errors[0].stage, Some(StageKind::Fragment));
        assert_eq!(depth_errors[0].span, Some(Span::new(5, 9)));
    }

    #[test]
    fn legacy_loose_member_type_mismatch_emits_error() {
        let mut frag = empty_stage_with_version(StageKind::Fragment, 430, Profile::Core);
        let f32_ty = frag.types.intern(Type::Scalar(ScalarTy::F32));
        let vec4_ty = frag.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let block_ty = frag.types.intern(Type::Struct(StructDef {
            name: Some("Camera".to_owned()),
            fields: vec![make_field("fogStart", f32_ty, Some(0))],
            layout: Some(LayoutRule::Std140),
            size: 16,
            align: 16,
            is_interface_block: true,
        }));
        let block_sym = add_global(
            &mut frag,
            "cam",
            block_ty,
            SymbolKind::UniformBlock {
                block_name: "Camera".to_owned(),
            },
        );
        frag.symbols.symbols[block_sym].span = Span::new(1, 5);
        frag.symbols.symbols[block_sym].binding.set = Some(0);
        frag.symbols.symbols[block_sym].binding.binding = Some(0);
        let loose = add_loose(&mut frag, "fogStart", vec4_ty, None);
        let e = add_expr_at(
            &mut frag,
            HirExprKind::Symbol(loose),
            vec4_ty,
            Span::new(10, 18),
        );
        let s = add_stmt_at(&mut frag, HirStmtKind::Expr(e), Span::new(10, 18));
        add_main(&mut frag, vec![s], true);

        let mut env = Environment::default();
        env.uniforms.fixed_blocks.push(NamedBinding {
            name: "Camera".to_owned(),
            set: 0,
            binding: 0,
        });
        env.uniforms
            .legacy_loose_members
            .insert("fogStart".to_owned());

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Fragment, frag)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_uniforms_and_buffers(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            None,
            &mut diags,
        );
        assert!(
            diags.as_slice().iter().any(|d| {
                d.severity == Severity::Error
                    && d.code == DiagCode::TypeMismatch
                    && d.message.contains("fogStart")
            }),
            "{:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn matrix_alias_uses_caller_extent_or_reuses_existing_texture_matrix() {
        let mut env = pack_env();
        env.glsl_limits.max_texture_coords = 6;
        let limits = Limits::default();
        let span = Span::new(1, 14);
        for existing_extent in [None, Some(3)] {
            let mut vert = empty_stage_with_version(StageKind::Vertex, 430, Profile::Core);
            let mat4_ty = vert.types.mat(ScalarTy::F32, VecSize::Four, VecSize::Four);
            let existing_builtin = existing_extent.map(|extent| {
                let ty = vert.types.intern(Type::Array {
                    elem: mat4_ty,
                    size: ArraySize::Constant(extent),
                    stride: None,
                });
                add_symbol(
                    &mut vert,
                    "gl_TextureMatrix",
                    ty,
                    SymbolKind::Builtin(BuiltinVar::TextureMatrix),
                )
            });
            let tex_mat = add_loose(&mut vert, "textureMatrix", mat4_ty, None);
            let read_tex = add_expr_at(&mut vert, HirExprKind::Symbol(tex_mat), mat4_ty, span);
            let stmt = add_stmt_at(&mut vert, HirStmtKind::Expr(read_tex), span);
            add_main(&mut vert, vec![stmt], true);

            let mut program = TypedProgram {
                stages: BTreeMap::from([(StageKind::Vertex, vert)]),
                diagnostics: Vec::new(),
            };
            let mut reflection = ProgramReflection::default();
            let mut used = UsedResources::default();
            let mut diags = DiagnosticBag::new(64);
            lower_uniforms_and_buffers(
                &mut program,
                &mut reflection,
                &mut used,
                &env,
                &limits,
                None,
                &mut diags,
            );
            assert!(!diags.has_errors(), "{:?}", diags.as_slice());

            let vs = &program.stages[&StageKind::Vertex];
            let HirExprKind::Index { base, index } = vs.exprs[read_tex].kind else {
                panic!("expected a texture matrix slot access");
            };
            let HirExprKind::Symbol(builtin) = vs.exprs[base].kind else {
                panic!("expected a builtin texture matrix array");
            };
            assert!(vs.globals.contains(&builtin));
            assert!(!vs.globals.contains(&tex_mat));
            assert!(matches!(
                vs.exprs[index].kind,
                HirExprKind::Const(ConstValue::I32(0))
            ));
            if let Some(existing) = existing_builtin {
                assert_eq!(builtin, existing);
            }
            let sym = &vs.symbols.symbols[builtin];
            assert_eq!(sym.kind, SymbolKind::Builtin(BuiltinVar::TextureMatrix));
            assert_eq!(sym.name, "gl_TextureMatrix");
            assert_eq!(vs.exprs[base].ty, sym.ty);
            assert_eq!(vs.exprs[read_tex].ty, mat4_ty);
            assert_eq!(
                vs.types.get(sym.ty),
                &Type::Array {
                    elem: mat4_ty,
                    size: ArraySize::Constant(existing_extent.unwrap_or(6)),
                    stride: None,
                }
            );
        }
    }

    #[test]
    fn matrix_alias_rejects_nonpositive_texture_matrix_extent_at_declaration() {
        let env = pack_env();
        let span = Span::new(1, 14);
        for extent in [0, -1] {
            let mut vert = empty_stage_with_version(StageKind::Vertex, 430, Profile::Core);
            let mat4_ty = vert.types.mat(ScalarTy::F32, VecSize::Four, VecSize::Four);
            let tex_mat = add_loose(&mut vert, "textureMatrix", mat4_ty, None);
            vert.symbols.symbols[tex_mat].span = span;
            let mut diags = DiagnosticBag::new(64);
            apply_matrix_aliases(&mut vert, &env.uniforms.matrix_aliases, extent, &mut diags);

            let [diag] = diags.as_slice() else {
                panic!("expected one extent diagnostic");
            };
            assert_eq!(diag.severity, Severity::Error);
            assert_eq!(diag.code, DiagCode::InvalidArraySize);
            assert_eq!(diag.stage, Some(StageKind::Vertex));
            assert_eq!(diag.span, Some(span));
            assert!(vert.globals.contains(&tex_mat));
        }
    }

    #[test]
    fn uniform_block_materialization_and_reflection_preserve_mixed_matrix_major_order() {
        let src = "#version 460 core\n\
            layout(std140, row_major, binding=0) uniform B {\n\
                layout(column_major) mat2x3 c;\n\
                mat2x3 r;\n\
            };\n\
            layout(location=0) out vec4 o;\n\
            void main(){ o=vec4(c[0]+r[0],1); }";
        let env = Environment::default();
        let limits = Limits::default();
        let (frag, mut diags) = check_stage_src(StageKind::Fragment, src, &env, &limits);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Fragment, frag)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        lower_uniforms_and_buffers(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            None,
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let frag = &program.stages[&StageKind::Fragment];
        let block = frag
            .globals
            .iter()
            .map(|&id| &frag.symbols.symbols[id])
            .find(|sym| matches!(&sym.kind, SymbolKind::UniformBlock { block_name } if block_name == "B"))
            .expect("missing uniform block B");
        let Type::Struct(def) = frag.types.get(block.ty) else {
            panic!("expected a materialized uniform block");
        };
        assert_eq!(def.size, 80);
        let [col, row] = def.fields.as_slice() else {
            panic!("expected two fields");
        };
        assert_eq!(col.name, "c");
        assert!(!col.row_major);
        assert_eq!(col.offset, Some(0));
        assert_eq!(col.matrix_stride, Some(16));
        assert_eq!(row.name, "r");
        assert!(row.row_major);
        assert_eq!(row.offset, Some(32));
        assert_eq!(row.matrix_stride, Some(16));

        let [block] = reflection.uniform_blocks.as_slice() else {
            panic!("expected one reflected uniform block");
        };
        assert_eq!(block.name, "B");
        assert_eq!(block.byte_size, 80);
        let [col, row] = block.fields.as_slice() else {
            panic!("expected two reflected fields");
        };
        assert_eq!((col.name.as_str(), col.offset, col.size), ("c", 0, 32));
        assert_eq!((row.name.as_str(), row.offset, row.size), ("r", 32, 48));
        let mat2x3 = Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Two,
            rows: VecSize::Three,
        };
        for field in [col, row] {
            assert_eq!(reflection.types.get(field.declared_ty), &mat2x3);
            assert_eq!(reflection.types.get(field.stored_ty), &mat2x3);
        }
    }

    #[test]
    fn nested_struct_array_and_row_major_layout_materialization() {
        let mut frag = empty_stage_with_version(StageKind::Fragment, 430, Profile::Core);
        let f32_ty = frag.types.scalar(ScalarTy::F32);
        let mat2x3_ty = frag.types.mat(ScalarTy::F32, VecSize::Two, VecSize::Three);
        let inner_arr_ty = frag.types.intern(Type::Array {
            elem: f32_ty,
            size: ArraySize::Constant(2),
            stride: None,
        });
        let outer_arr_ty = frag.types.intern(Type::Array {
            elem: inner_arr_ty,
            size: ArraySize::Constant(3),
            stride: None,
        });
        let nested_struct_ty = frag.types.intern(Type::Struct(StructDef {
            name: Some("Inner".to_owned()),
            fields: vec![
                StructFieldTy::plain("m", mat2x3_ty),
                StructFieldTy::plain("s", f32_ty),
            ],
            layout: None,
            size: 0,
            align: 1,
            is_interface_block: false,
        }));
        let mut rm_field = StructFieldTy::plain("rm_inner", nested_struct_ty);
        rm_field.row_major = true;
        let cm_field = StructFieldTy::plain("cm_inner", nested_struct_ty);
        let arr_field = StructFieldTy::plain("grid", outer_arr_ty);
        let block_ty = frag.types.intern(Type::Struct(StructDef {
            name: Some("LayoutTest".to_owned()),
            fields: vec![rm_field, cm_field, arr_field],
            layout: Some(LayoutRule::Std140),
            size: 0,
            align: 16,
            is_interface_block: true,
        }));
        let block_sym = add_global(
            &mut frag,
            "u_layout",
            block_ty,
            SymbolKind::UniformBlock {
                block_name: "LayoutTest".to_owned(),
            },
        );
        frag.symbols.symbols[block_sym].span = Span::new(1, 10);
        frag.symbols.symbols[block_sym].binding.set = Some(0);
        frag.symbols.symbols[block_sym].binding.binding = Some(2);
        add_main(&mut frag, Vec::new(), true);

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Fragment, frag)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = Environment::default();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        lower_uniforms_and_buffers(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            None,
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let fs = &program.stages[&StageKind::Fragment];
        let Type::Struct(block_def) = fs.types.get(fs.symbols.symbols[block_sym].ty) else {
            panic!("expected materialized struct block");
        };
        // rm_inner: row_major mat2x3 has 3 rows * 16B = 48B, plus f32 at offset 48 -> size 64B (std140 rounded to 16).
        let Type::Struct(rm_def) = fs.types.get(block_def.fields[0].ty) else {
            panic!("expected rm_inner struct");
        };
        assert!(rm_def.fields[0].row_major);
        assert_eq!(rm_def.fields[0].offset, Some(0));
        assert_eq!(rm_def.fields[0].matrix_stride, Some(16));
        assert_eq!(rm_def.fields[1].offset, Some(48));
        assert_eq!(rm_def.size, 64);

        // cm_inner: col_major mat2x3 has 2 cols * 16B = 32B, plus f32 at offset 32 -> size 48B.
        assert_eq!(block_def.fields[1].offset, Some(64));
        let Type::Struct(cm_def) = fs.types.get(block_def.fields[1].ty) else {
            panic!("expected cm_inner struct");
        };
        assert!(!cm_def.fields[0].row_major);
        assert_eq!(cm_def.fields[0].offset, Some(0));
        assert_eq!(cm_def.fields[0].matrix_stride, Some(16));
        assert_eq!(cm_def.fields[1].offset, Some(32));
        assert_eq!(cm_def.size, 48);

        // grid: float[3][2] in std140 -> inner stride 16 (size 32), outer stride 32 (size 96) at offset 112.
        assert_eq!(block_def.fields[2].offset, Some(112));
        let Type::Array {
            elem: inner_id,
            stride: outer_stride,
            ..
        } = *fs.types.get(block_def.fields[2].ty)
        else {
            panic!("expected outer array");
        };
        assert_eq!(outer_stride, Some(32));
        let Type::Array {
            stride: inner_stride,
            ..
        } = *fs.types.get(inner_id)
        else {
            panic!("expected inner array");
        };
        assert_eq!(inner_stride, Some(16));
        assert_eq!(block_def.size, 208);
    }

    #[test]
    fn program_wide_reflection_layout_overflow_reports_stage_none() {
        // Program-wide packed-uniform and route-group reflection overflow must report stage: None.
        let mut frag = empty_stage_with_version(StageKind::Fragment, 430, Profile::Core);
        let i32_ty = frag.types.scalar(ScalarTy::I32);
        let _rs = add_loose(&mut frag, "renderStage", i32_ty, None);
        add_main(&mut frag, Vec::new(), true);

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Fragment, frag)]),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let env = pack_env();
        let limits = Limits {
            max_type_size: 16,
            ..Default::default()
        };
        let mut diags = DiagnosticBag::new(64);

        lower_uniforms_and_buffers(
            &mut program,
            &mut reflection,
            &mut used,
            &env,
            &limits,
            None,
            &mut diags,
        );
        let prog_overflow: Vec<_> = diags
            .as_slice()
            .iter()
            .filter(|d| {
                d.severity == Severity::Error
                    && d.code == DiagCode::TypeTooLarge
                    && d.stage.is_none()
            })
            .collect();
        assert!(
            prog_overflow.len() >= 2,
            "expected stage=None TypeTooLarge from both route-group and packed-uniform reflection: {:?}",
            diags.as_slice()
        );

        // Storage block array overflowing u32 byte size must report TypeTooLarge instead of saturating.
        let mut comp = empty_stage_with_version(StageKind::Compute, 430, Profile::Core);
        let u32_ty = comp.types.scalar(ScalarTy::U32);
        let huge_arr_ty = comp.types.intern(Type::Array {
            elem: u32_ty,
            size: ArraySize::Constant(u32::MAX / 2),
            stride: None,
        });
        let block_ty = comp.types.intern(Type::Struct(StructDef {
            name: Some("HugeBuf".to_owned()),
            fields: vec![make_field("data", huge_arr_ty, None)],
            layout: Some(LayoutRule::Std430),
            size: 0,
            align: 4,
            is_interface_block: true,
        }));
        let buf_sym = add_global(
            &mut comp,
            "huge",
            block_ty,
            SymbolKind::StorageBlock {
                block_name: "HugeBuf".to_owned(),
            },
        );
        comp.symbols.symbols[buf_sym].binding.binding = Some(0);
        add_main(&mut comp, Vec::new(), true);

        let mut comp_program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Compute, comp)]),
            diagnostics: Vec::new(),
        };
        let mut comp_refl = ProgramReflection::default();
        let mut comp_used = UsedResources::default();
        let comp_env = Environment::default();
        let comp_limits = Limits::default();
        let mut comp_diags = DiagnosticBag::new(64);
        lower_uniforms_and_buffers(
            &mut comp_program,
            &mut comp_refl,
            &mut comp_used,
            &comp_env,
            &comp_limits,
            None,
            &mut comp_diags,
        );
        assert!(
            comp_diags.as_slice().iter().any(|d| {
                d.severity == Severity::Error
                    && d.code == DiagCode::TypeTooLarge
                    && d.stage == Some(StageKind::Compute)
            }),
            "expected Compute TypeTooLarge on overflowing storage array: {:?}",
            comp_diags.as_slice()
        );
    }
}
