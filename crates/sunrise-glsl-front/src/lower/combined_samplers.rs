use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{BinaryOp, MemoryQual, ParamDir};
use crate::diag::{DiagCode, Diagnostic, DiagnosticBag, Severity};
use crate::env::{DepthFilterRule, Environment, PagedMapRule};
use crate::hir::{
    CallTarget, Coercion, HirExprId, HirExprKind, HirFuncId, HirStmtId, HirStmtKind,
    ImageQueryKind, SampleLod, TypedProgram, TypedStage,
};
use crate::hir_walk::{
    self, BlockMemberExpand, HirStmtChild, HirVisitor, HirWalkError, ReachableRoots,
    SymbolCollectOpts, VisitControl, VisitOpts,
};
use crate::limits::Limits;
use crate::lower::handle_dispatch::{
    DispatchBuildError, DispatchNamePolicy, FlattenedHandle, HandleBranchEmitter,
    HandleDispatchError, HandleDispatchLimits, HandleLeafRef, HandleLeafResolution,
    HandleResolveError, HandleTree, SelectorAxis, build_multi_selector_dispatch_body_in,
    build_selector_if_chain, collect_handle_leaf_symbols, emit_handle_branches,
    flatten_handle_tree, register_dispatch_helper, resolve_handle_tree,
};
use crate::lower::hir_build::{HelperFnBody, HirBuilder, split_hir_image_coord};
use crate::result::{ProgramReflection, SamplerReflection, TexelBufferReflection, UsedResources};
use crate::sema::const_eval::{try_eval_hir_const_i32_with_limits, try_eval_hir_const_with_limits};
use crate::span::Span;
use crate::stage::{StageKind, StageMask};
use crate::sym::{BuiltinFn, ConstValue, ParamSig, Symbol, SymbolId, SymbolKind};
use crate::types::{
    ArraySize, ImageDim, LayoutRule, SampledKind, ScalarTy, StructDef, StructFieldTy, Type,
    TypeArena, TypeId, VecSize,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct SamplerMeta {
    dim: ImageDim,
    arrayed: bool,
    multisampled: bool,
    shadow: bool,
    kind: SampledKind,
}

impl SamplerMeta {
    fn from_type(ty: &Type) -> Option<Self> {
        match *ty {
            Type::CombinedSampler {
                dim,
                arrayed,
                multisampled,
                shadow,
                kind,
            } => Some(Self {
                dim,
                arrayed,
                multisampled,
                shadow,
                kind,
            }),
            _ => None,
        }
    }

    fn is_buffer(self) -> bool {
        self.dim == ImageDim::Buffer
    }

    fn is_plain_2d_float(self) -> bool {
        self.dim == ImageDim::D2
            && !self.arrayed
            && !self.multisampled
            && !self.shadow
            && self.kind == SampledKind::Float
    }

    fn is_integer(self) -> bool {
        matches!(self.kind, SampledKind::Sint | SampledKind::Uint)
    }

    fn texture_dim(self) -> ImageDim {
        match self.dim {
            ImageDim::Rect => ImageDim::D2,
            other => other,
        }
    }
}

struct DiscoveredGlobal {
    meta: SamplerMeta,
    stages: StageMask,
    first_stage: StageKind,
    first_span: Span,
}

struct BoundSamplerPlan {
    meta: SamplerMeta,
    set: u32,
    texture_binding: u32,
    sampler_binding: u32,
    shared_sampler_binding: Option<u32>,
    share_key: Option<String>,
    stages: StageMask,
}

struct BoundTexelBufferPlan {
    kind: SampledKind,
    set: u32,
    binding: u32,
    stages: StageMask,
}

#[derive(Clone, Copy, Debug)]
enum ParamExpansion {
    Normal {
        dir: ParamDir,
        ty: TypeId,
    },
    Sampler {
        needs_sampler: bool,
        carries_depth_flag: bool,
    },
    UnsupportedBuffer,
}

#[derive(Clone)]
enum SplitGlobal {
    Texture {
        tex_sym: SymbolId,
        tex_ty: TypeId,
        smp_sym: Option<SymbolId>,
        smp_ty: Option<TypeId>,
        meta: SamplerMeta,
        depth_rule: Option<DepthFilterRule>,
        paged_rule: Option<PagedMapRule>,
    },
    TexelBuffer {
        buf_sym: SymbolId,
        kind: SampledKind,
    },
}

#[derive(Clone)]
struct SplitParam {
    tex_sym: SymbolId,
    tex_ty: TypeId,
    smp_sym: Option<SymbolId>,
    smp_ty: Option<TypeId>,
    depth_flag_sym: Option<SymbolId>,
    meta: SamplerMeta,
}

#[derive(Clone)]
enum DepthFlagSource {
    None,
    GlobalRule(DepthFilterRule),
    Param(SymbolId),
}

#[derive(Clone)]
enum ResolvedSampler {
    Texture {
        tex_sym: SymbolId,
        tex_ty: TypeId,
        smp_sym: Option<SymbolId>,
        smp_ty: Option<TypeId>,
        meta: SamplerMeta,
        depth_flag: DepthFlagSource,
        paged_rule: Option<PagedMapRule>,
    },
    TexelBuffer {
        buf_sym: SymbolId,
        kind: SampledKind,
    },
}

impl ResolvedSampler {
    fn remap_params(&self, remap: &BTreeMap<SymbolId, SymbolId>) -> Self {
        match self {
            Self::Texture {
                tex_sym,
                tex_ty,
                smp_sym,
                smp_ty,
                meta,
                depth_flag,
                paged_rule,
            } => Self::Texture {
                tex_sym: remap.get(tex_sym).copied().unwrap_or(*tex_sym),
                tex_ty: *tex_ty,
                smp_sym: smp_sym.map(|s| remap.get(&s).copied().unwrap_or(s)),
                smp_ty: *smp_ty,
                meta: *meta,
                depth_flag: match depth_flag {
                    DepthFlagSource::None => DepthFlagSource::None,
                    DepthFlagSource::GlobalRule(r) => DepthFlagSource::GlobalRule(r.clone()),
                    DepthFlagSource::Param(f) => {
                        DepthFlagSource::Param(remap.get(f).copied().unwrap_or(*f))
                    }
                },
                paged_rule: paged_rule.clone(),
            },
            Self::TexelBuffer { buf_sym, kind } => Self::TexelBuffer {
                buf_sym: remap.get(buf_sym).copied().unwrap_or(*buf_sym),
                kind: *kind,
            },
        }
    }
}

enum UserCallArgSlot {
    Normal {
        param_sym: SymbolId,
    },
    FixedSampler {
        resolved: ResolvedSampler,
        needs_sampler: bool,
        carries_depth_flag: bool,
        arg_span: Span,
    },
    CondSampler {
        sel_param: SymbolId,
        leaves: Vec<ResolvedSampler>,
        needs_sampler: bool,
        carries_depth_flag: bool,
        arg_span: Span,
    },
}

type SamplerTree = HandleTree<ResolvedSampler>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum IntTexLodMode {
    Zero,
    Auto,
    Exact,
    Bias,
    Grad,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct IntTexKey {
    dim: ImageDim,
    arrayed: bool,
    kind: SampledKind,
    lod_mode: IntTexLodMode,
    has_offset: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct GatherOffsetsKey {
    dim: ImageDim,
    arrayed: bool,
    shadow: bool,
    kind: SampledKind,
    offsets_ty: TypeId,
    const_comp: Option<u8>,
}

#[derive(Clone, Copy, Debug)]
enum FlagUniformTarget {
    Direct {
        sym: SymbolId,
        ty: TypeId,
    },
    BlockField {
        block: SymbolId,
        field_index: u32,
        field_ty: TypeId,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct QueryLodKey {
    dim: ImageDim,
    arrayed: bool,
    shadow: bool,
    kind: SampledKind,
}

#[derive(Clone, Copy, Debug)]
struct SampleCallSpec {
    is_proj: bool,
    is_legacy_shadow: bool,
    is_gather: bool,
    is_gather_offsets: bool,
    has_lod: bool,
    has_grad: bool,
    has_offset: bool,
}

// WARN(spec-reading): reachability starts from stage.entry call graph with flagged-function fallback, no rule found
const REACHABLE_SYM_OPTS: SymbolCollectOpts = SymbolCollectOpts {
    roots: ReachableRoots::LiveFromEntryOrFallback,
    expand_block_members: BlockMemberExpand::None,
    include_global_inits: true,
};

fn max_lower_depth(limits: &Limits) -> usize {
    limits.max_parse_depth.saturating_mul(2).max(16)
}

pub(crate) fn lower_combined_samplers(
    program: &mut TypedProgram,
    reflection: &mut ProgramReflection,
    used: &mut UsedResources,
    env: &Environment,
    limits: &Limits,
    allow_extra_resource: Option<&dyn Fn(&str) -> bool>,
    diags: &mut DiagnosticBag,
) {
    let mut stage_reachable: BTreeMap<StageKind, BTreeSet<SymbolId>> = BTreeMap::new();
    let mut discovered_samplers: BTreeMap<String, DiscoveredGlobal> = BTreeMap::new();
    let mut discovered_buffers: BTreeMap<String, DiscoveredGlobal> = BTreeMap::new();
    let mut failed_global_names: BTreeSet<String> = BTreeSet::new();

    for (&stage_kind, stage) in &program.stages {
        let reachable = match hir_walk::collect_reachable_symbols(stage, REACHABLE_SYM_OPTS) {
            Ok(syms) => syms,
            Err(err) => {
                err.report_for_stage(stage, None, None, diags);
                BTreeSet::new()
            }
        };
        for &sym_id in &stage.globals {
            if !reachable.contains(&sym_id) {
                continue;
            }
            let sym = stage.symbols.symbols.get(sym_id);
            if sym.kind != SymbolKind::CombinedSampler {
                continue;
            }
            let ty = stage.types.get(sym.ty);
            let Some(meta) = SamplerMeta::from_type(ty) else {
                // WARN(spec-reading): rejects arrays of combined samplers rather than expanding constant-indexed elements, GLSL 4.60 §4.1.7
                if contains_combined_sampler(&stage.types, sym.ty) {
                    failed_global_names.insert(sym.name.clone());
                    diags.stage_error(
                        stage,
                        DiagCode::UnsupportedFeature,
                        Some(sym.span),
                        format!(
                            "arrays of combined samplers (`{}`) are not supported",
                            sym.name
                        ),
                    );
                }
                continue;
            };
            if meta.is_buffer() {
                record_discovered_global(
                    stage,
                    stage_kind,
                    sym,
                    meta,
                    &mut discovered_buffers,
                    &discovered_samplers,
                    &mut failed_global_names,
                    diags,
                );
            } else {
                record_discovered_global(
                    stage,
                    stage_kind,
                    sym,
                    meta,
                    &mut discovered_samplers,
                    &discovered_buffers,
                    &mut failed_global_names,
                    diags,
                );
            }
        }
        stage_reachable.insert(stage_kind, reachable);
    }

    let mut occupied: BTreeSet<(u32, u32)> = used.bindings.keys().copied().collect();
    for nb in &env.samplers.fixed_samplers {
        occupied.insert((nb.set, nb.binding));
        if let Some(smp_b) = nb.binding.checked_add(1) {
            occupied.insert((nb.set, smp_b));
        }
    }
    for nb in &env.samplers.fixed_texel_buffers {
        occupied.insert((nb.set, nb.binding));
    }

    let mut next_dynamic_binding = env.samplers.dynamic_first_binding;
    let mut sampler_plans: BTreeMap<String, BoundSamplerPlan> = BTreeMap::new();
    let mut buffer_plans: BTreeMap<String, BoundTexelBufferPlan> = BTreeMap::new();

    for (name, info) in &discovered_samplers {
        let (set, tex_binding) = if let Some(fixed) = env
            .samplers
            .fixed_samplers
            .iter()
            .find(|nb| nb.name == *name)
        {
            (fixed.set, fixed.binding)
        } else {
            if env.samplers.reject_unknown_samplers
                && !allow_extra_resource.is_some_and(|f| f(name))
            {
                let sm = program.stages.get(&info.first_stage).map(|s| &s.source_map);
                diags.error(
                    DiagCode::UndeclaredResource,
                    Some(info.first_stage),
                    sm,
                    Some(info.first_span),
                    format!("sampler `{name}` is not declared in the pipeline environment"),
                );
            }
            let Some(b) = alloc_dynamic_pair(
                env.samplers.dynamic_set,
                &mut next_dynamic_binding,
                &mut occupied,
            ) else {
                failed_global_names.insert(name.clone());
                let sm = program.stages.get(&info.first_stage).map(|s| &s.source_map);
                diags.error(
                    DiagCode::LocationOverflow,
                    Some(info.first_stage),
                    sm,
                    Some(info.first_span),
                    format!("binding overflow allocating sampler `{name}`"),
                );
                continue;
            };
            (env.samplers.dynamic_set, b)
        };
        let Some(smp_binding) = tex_binding.checked_add(1) else {
            failed_global_names.insert(name.clone());
            let sm = program.stages.get(&info.first_stage).map(|s| &s.source_map);
            diags.error(
                DiagCode::LocationOverflow,
                Some(info.first_stage),
                sm,
                Some(info.first_span),
                format!("sampler binding overflow for `{name}`"),
            );
            continue;
        };
        let share_key = env.samplers.share_key_by_name.get(name).cloned();
        sampler_plans.insert(
            name.clone(),
            BoundSamplerPlan {
                meta: info.meta,
                set,
                texture_binding: tex_binding,
                sampler_binding: smp_binding,
                shared_sampler_binding: None,
                share_key,
                stages: info.stages,
            },
        );
    }

    for (name, info) in &discovered_buffers {
        let (set, binding) = if let Some(fixed) = env
            .samplers
            .fixed_texel_buffers
            .iter()
            .find(|nb| nb.name == *name)
        {
            (fixed.set, fixed.binding)
        } else {
            if env.samplers.reject_unknown_samplers
                && !allow_extra_resource.is_some_and(|f| f(name))
            {
                let sm = program.stages.get(&info.first_stage).map(|s| &s.source_map);
                diags.error(
                    DiagCode::UndeclaredResource,
                    Some(info.first_stage),
                    sm,
                    Some(info.first_span),
                    format!("texel buffer `{name}` is not declared in the pipeline environment"),
                );
            }
            let Some(b) = alloc_dynamic_pair(
                env.samplers.dynamic_set,
                &mut next_dynamic_binding,
                &mut occupied,
            ) else {
                failed_global_names.insert(name.clone());
                let sm = program.stages.get(&info.first_stage).map(|s| &s.source_map);
                diags.error(
                    DiagCode::LocationOverflow,
                    Some(info.first_stage),
                    sm,
                    Some(info.first_span),
                    format!("binding overflow allocating texel buffer `{name}`"),
                );
                continue;
            };
            (env.samplers.dynamic_set, b)
        };
        buffer_plans.insert(
            name.clone(),
            BoundTexelBufferPlan {
                kind: info.meta.kind,
                set,
                binding,
                stages: info.stages,
            },
        );
    }

    // Group samplers by (set, comparison, share_key) so shared sampler objects stay type-compatible.
    let mut group_members: BTreeMap<(u32, bool, String), Vec<String>> = BTreeMap::new();
    for (name, plan) in &sampler_plans {
        if let Some(key) = &plan.share_key {
            group_members
                .entry((plan.set, plan.meta.shadow, key.clone()))
                .or_default()
                .push(name.clone());
        }
    }
    for members in group_members.values() {
        if members.len() < 2 {
            continue;
        }
        let canonical_binding = members
            .first()
            .and_then(|first_name| sampler_plans.get(first_name))
            .map(|p| p.sampler_binding);
        if let Some(canonical_binding) = canonical_binding {
            for m in members {
                if let Some(plan) = sampler_plans.get_mut(m) {
                    plan.shared_sampler_binding = Some(canonical_binding);
                }
            }
        }
    }

    let mut stage_used_sampler_bindings: BTreeMap<(u32, u32), StageMask> = BTreeMap::new();

    for (&stage_kind, stage) in &mut program.stages {
        let reachable = stage_reachable
            .get(&stage_kind)
            .cloned()
            .unwrap_or_default();
        let used_smp_bindings = lower_stage(
            stage_kind,
            stage,
            &reachable,
            &sampler_plans,
            &buffer_plans,
            &failed_global_names,
            env,
            limits,
            diags,
        );
        for (set, binding) in used_smp_bindings {
            stage_used_sampler_bindings
                .entry((set, binding))
                .or_default()
                .insert(stage_kind);
        }
    }

    for (name, plan) in &sampler_plans {
        reflection.samplers.push(SamplerReflection {
            name: name.clone(),
            dim: plan.meta.dim,
            arrayed: plan.meta.arrayed,
            multisampled: plan.meta.multisampled,
            shadow: plan.meta.shadow,
            kind: plan.meta.kind,
            set: plan.set,
            texture_binding: plan.texture_binding,
            sampler_binding: plan.sampler_binding,
            shared_sampler_binding: plan.shared_sampler_binding,
            stages: plan.stages,
        });
        used.samplers.insert(name.clone());
        used.sets.insert(plan.set);
        let tex_mask = used
            .bindings
            .entry((plan.set, plan.texture_binding))
            .or_default();
        *tex_mask = tex_mask.union(plan.stages);
    }

    for ((set, binding), mask) in stage_used_sampler_bindings {
        used.sets.insert(set);
        let smp_mask = used.bindings.entry((set, binding)).or_default();
        *smp_mask = smp_mask.union(mask);
    }

    for (name, plan) in &buffer_plans {
        reflection.texel_buffers.push(TexelBufferReflection {
            name: name.clone(),
            kind: plan.kind,
            set: plan.set,
            binding: plan.binding,
            stages: plan.stages,
        });
        used.samplers.insert(name.clone());
        used.sets.insert(plan.set);
        let buf_mask = used.bindings.entry((plan.set, plan.binding)).or_default();
        *buf_mask = buf_mask.union(plan.stages);
    }
}

#[allow(clippy::too_many_arguments)]
fn record_discovered_global(
    stage: &TypedStage,
    stage_kind: StageKind,
    sym: &Symbol,
    meta: SamplerMeta,
    primary: &mut BTreeMap<String, DiscoveredGlobal>,
    other: &BTreeMap<String, DiscoveredGlobal>,
    failed_global_names: &mut BTreeSet<String>,
    diags: &mut DiagnosticBag,
) {
    let (this_kind, other_kind, label) = if meta.is_buffer() {
        ("texel buffer", "sampled texture", "texel buffer")
    } else {
        ("sampled texture", "texel buffer", "sampler")
    };
    if let Some(conflict) = other.get(&sym.name) {
        failed_global_names.insert(sym.name.clone());
        diags.stage_error(
            stage,
            DiagCode::CrossStageTypeMismatch,
            Some(sym.span),
            format!(
                "sampler `{}` is a {this_kind} in {:?} and a {other_kind} in {:?}",
                sym.name, stage_kind, conflict.first_stage
            ),
        );
        return;
    }
    match primary.get_mut(&sym.name) {
        Some(entry) => {
            if entry.meta != meta {
                failed_global_names.insert(sym.name.clone());
                diags.stage_error(
                    stage,
                    DiagCode::CrossStageTypeMismatch,
                    Some(sym.span),
                    format!("{label} `{}` has mismatched types across stages", sym.name),
                );
            }
            entry.stages.insert(stage_kind);
        }
        None => {
            primary.insert(
                sym.name.clone(),
                DiscoveredGlobal {
                    meta,
                    stages: StageMask::from_stage(stage_kind),
                    first_stage: stage_kind,
                    first_span: sym.span,
                },
            );
        }
    }
}

fn alloc_dynamic_pair(
    set: u32,
    next: &mut u32,
    occupied: &mut BTreeSet<(u32, u32)>,
) -> Option<u32> {
    loop {
        let cur = *next;
        let smp = cur.checked_add(1)?;
        let adv = cur.checked_add(2)?;
        if !occupied.contains(&(set, cur)) && !occupied.contains(&(set, smp)) {
            occupied.insert((set, cur));
            occupied.insert((set, smp));
            *next = adv;
            return Some(cur);
        }
        *next = adv;
    }
}

fn contains_combined_sampler(types: &TypeArena, ty: TypeId) -> bool {
    let mut cur = ty;
    for _ in 0..64 {
        match *types.get(cur) {
            Type::CombinedSampler { .. } => return true,
            Type::Array { elem, .. } => cur = elem,
            _ => return false,
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn lower_stage(
    stage_kind: StageKind,
    stage: &mut TypedStage,
    reachable_syms: &BTreeSet<SymbolId>,
    sampler_plans: &BTreeMap<String, BoundSamplerPlan>,
    buffer_plans: &BTreeMap<String, BoundTexelBufferPlan>,
    failed_global_names: &BTreeSet<String>,
    env: &Environment,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> BTreeSet<(u32, u32)> {
    let mut split_globals: BTreeMap<SymbolId, SplitGlobal> = BTreeMap::new();
    let mut failed_globals: BTreeSet<SymbolId> = BTreeSet::new();
    let mut shared_sampler_syms: BTreeMap<(u32, bool, String), (SymbolId, TypeId)> =
        BTreeMap::new();
    let mut new_globals: Vec<SymbolId> = Vec::with_capacity(stage.globals.len());

    let orig_globals = std::mem::take(&mut stage.globals);
    for sym_id in orig_globals {
        let sym = stage.symbols.symbols.get(sym_id).clone();
        if sym.kind != SymbolKind::CombinedSampler {
            new_globals.push(sym_id);
            continue;
        }
        if !reachable_syms.contains(&sym_id) {
            continue;
        }
        let Some(meta) = SamplerMeta::from_type(stage.types.get(sym.ty)) else {
            failed_globals.insert(sym_id);
            if !failed_global_names.contains(&sym.name) {
                diags.stage_error(
                    stage,
                    DiagCode::UnsupportedFeature,
                    Some(sym.span),
                    format!("sampler `{}` has an unsupported non-scalar type", sym.name),
                );
            }
            continue;
        };
        if meta.is_buffer() {
            let Some(plan) = buffer_plans.get(&sym.name) else {
                failed_globals.insert(sym_id);
                if !failed_global_names.contains(&sym.name) {
                    diags.stage_error(
                        stage,
                        DiagCode::InternalError,
                        Some(sym.span),
                        format!("texel buffer `{}` is missing a binding plan", sym.name),
                    );
                }
                continue;
            };
            let elem_ty = stage.types.scalar(meta.kind.scalar());
            let arr_ty = stage.types.intern(Type::Array {
                elem: elem_ty,
                size: ArraySize::Runtime,
                stride: Some(4),
            });
            let block_name = format!("__texel_buf_{}", sym.name);
            let mut data_field = StructFieldTy::plain("data", arr_ty);
            data_field.offset = Some(0);
            let struct_ty = stage.types.intern(Type::Struct(StructDef {
                name: Some(block_name.clone()),
                fields: vec![data_field],
                layout: Some(LayoutRule::Std430),
                size: 4,
                align: 4,
                is_interface_block: true,
            }));
            let sym_mut = stage.symbols.symbols.get_mut(sym_id);
            sym_mut.kind = SymbolKind::StorageBlock { block_name };
            sym_mut.ty = struct_ty;
            sym_mut.memory.readonly = true;
            sym_mut.binding.set = Some(plan.set);
            sym_mut.binding.binding = Some(plan.binding);
            new_globals.push(sym_id);
            split_globals.insert(
                sym_id,
                SplitGlobal::TexelBuffer {
                    buf_sym: sym_id,
                    kind: plan.kind,
                },
            );
        } else {
            let Some(plan) = sampler_plans.get(&sym.name) else {
                failed_globals.insert(sym_id);
                if !failed_global_names.contains(&sym.name) {
                    diags.stage_error(
                        stage,
                        DiagCode::InternalError,
                        Some(sym.span),
                        format!("sampler `{}` is missing a binding plan", sym.name),
                    );
                }
                continue;
            };
            let tex_ty = stage.types.intern(Type::Texture {
                dim: meta.texture_dim(),
                arrayed: meta.arrayed,
                multisampled: meta.multisampled,
                depth: meta.shadow,
                kind: meta.kind,
            });
            let sym_mut = stage.symbols.symbols.get_mut(sym_id);
            sym_mut.kind = SymbolKind::TextureHandle;
            sym_mut.ty = tex_ty;
            sym_mut.binding.set = Some(plan.set);
            sym_mut.binding.binding = Some(plan.texture_binding);
            new_globals.push(sym_id);

            let (smp_sym, smp_ty) = if meta.multisampled {
                (None, None)
            } else {
                let s_ty = stage.types.intern(Type::SamplerObject {
                    comparison: meta.shadow,
                });
                if let (Some(canon_b), Some(share_key)) =
                    (plan.shared_sampler_binding, &plan.share_key)
                {
                    let key = (plan.set, meta.shadow, share_key.clone());
                    let (existing_sym, existing_ty) =
                        *shared_sampler_syms.entry(key).or_insert_with(|| {
                            let suffix = if meta.shadow { "_cmp" } else { "" };
                            let mut s_sym_data = Symbol::new(
                                format!("__shared_sampler_{}_{}{}", plan.set, share_key, suffix),
                                s_ty,
                                SymbolKind::SamplerHandle,
                                sym.span,
                            );
                            s_sym_data.binding.set = Some(plan.set);
                            s_sym_data.binding.binding = Some(canon_b);
                            let s_sym = stage.symbols.symbols.alloc(s_sym_data);
                            new_globals.push(s_sym);
                            (s_sym, s_ty)
                        });
                    (Some(existing_sym), Some(existing_ty))
                } else {
                    let mut s_sym_data = Symbol::new(
                        format!("__sampler_{}", sym.name),
                        s_ty,
                        SymbolKind::SamplerHandle,
                        sym.span,
                    );
                    s_sym_data.binding.set = Some(plan.set);
                    s_sym_data.binding.binding = Some(plan.sampler_binding);
                    let s_sym = stage.symbols.symbols.alloc(s_sym_data);
                    new_globals.push(s_sym);
                    (Some(s_sym), Some(s_ty))
                }
            };

            let depth_rule = if meta.is_plain_2d_float() {
                env.samplers
                    .depth_filter_rules
                    .iter()
                    .find(|r| r.sampler_name == sym.name)
                    .cloned()
            } else {
                None
            };
            let paged_rule = if meta.is_plain_2d_float() {
                env.samplers
                    .paged_maps
                    .iter()
                    .find(|r| r.sampler_name == sym.name)
                    .cloned()
            } else {
                None
            };

            split_globals.insert(
                sym_id,
                SplitGlobal::Texture {
                    tex_sym: sym_id,
                    tex_ty,
                    smp_sym,
                    smp_ty,
                    meta,
                    depth_rule,
                    paged_rule,
                },
            );
        }
    }
    stage.globals = new_globals;

    let reachable_funcs = stage_reachable_funcs(stage, diags);
    let (param_needs_sampler, param_depth_flag) =
        analyze_function_sampler_params(stage, &reachable_funcs, &split_globals, limits, diags);

    let mut func_param_plans: BTreeMap<HirFuncId, Vec<ParamExpansion>> = BTreeMap::new();
    let mut split_params: BTreeMap<SymbolId, SplitParam> = BTreeMap::new();
    let mut diagnosed_buffer_funcs: BTreeSet<HirFuncId> = BTreeSet::new();
    let orig_func_ids: Vec<HirFuncId> = stage.functions.iter().map(|(id, _)| id).collect();

    for &func_id in &orig_func_ids {
        let orig_params = stage.functions.get(func_id).params.clone();
        let func_sig_id = stage.functions.get(func_id).sig;
        let func_reachable = reachable_funcs.contains(&func_id);
        let mut plan = Vec::with_capacity(orig_params.len());
        let mut new_params = Vec::with_capacity(orig_params.len());
        let mut new_sig_params = Vec::with_capacity(orig_params.len());

        for (idx, &p_sym) in orig_params.iter().enumerate() {
            let p_info = stage.symbols.symbols.get(p_sym).clone();
            let Some(meta) = SamplerMeta::from_type(stage.types.get(p_info.ty)) else {
                let dir = match p_info.kind {
                    SymbolKind::Param { dir } => dir,
                    _ => ParamDir::In,
                };
                plan.push(ParamExpansion::Normal { dir, ty: p_info.ty });
                new_params.push(p_sym);
                new_sig_params.push(ParamSig {
                    name: Some(p_info.name),
                    ty: p_info.ty,
                    dir,
                    memory: p_info.memory,
                    symbol: Some(p_sym),
                });
                continue;
            };
            // WARN(spec-reading): rejects samplerBuffer function parameters because texel buffers lower to storage blocks, GLSL 4.60 §4.1.7
            if meta.is_buffer() {
                if func_reachable {
                    diagnosed_buffer_funcs.insert(func_id);
                    diags.stage_error(
                        stage,
                        DiagCode::UnsupportedFeature,
                        Some(p_info.span),
                        format!(
                            "passing texel buffer `{}` as a function parameter is not supported",
                            p_info.name
                        ),
                    );
                }
                plan.push(ParamExpansion::UnsupportedBuffer);
                new_params.push(p_sym);
                new_sig_params.push(ParamSig {
                    name: Some(p_info.name),
                    ty: p_info.ty,
                    dir: ParamDir::In,
                    memory: p_info.memory,
                    symbol: Some(p_sym),
                });
                continue;
            }
            let needs_sampler = !meta.multisampled
                && (!meta.is_integer() || param_needs_sampler.contains(&(func_id, idx)));
            let carries_depth_flag =
                meta.is_plain_2d_float() && param_depth_flag.contains(&(func_id, idx));

            let tex_ty = stage.types.intern(Type::Texture {
                dim: meta.texture_dim(),
                arrayed: meta.arrayed,
                multisampled: meta.multisampled,
                depth: meta.shadow,
                kind: meta.kind,
            });
            stage.symbols.symbols.get_mut(p_sym).ty = tex_ty;
            new_params.push(p_sym);
            new_sig_params.push(ParamSig {
                name: Some(p_info.name.clone()),
                ty: tex_ty,
                dir: ParamDir::In,
                memory: p_info.memory,
                symbol: Some(p_sym),
            });

            let (smp_sym, smp_ty) = if needs_sampler {
                let s_ty = stage.types.intern(Type::SamplerObject {
                    comparison: meta.shadow,
                });
                let s_name = format!("__smp_{}", p_info.name);
                let s_sym = HirBuilder::new(stage).param(s_name.clone(), s_ty, p_info.span);
                new_params.push(s_sym);
                new_sig_params.push(ParamSig {
                    name: Some(s_name),
                    ty: s_ty,
                    dir: ParamDir::In,
                    memory: MemoryQual::default(),
                    symbol: Some(s_sym),
                });
                (Some(s_sym), Some(s_ty))
            } else {
                (None, None)
            };

            let depth_flag_sym = if carries_depth_flag {
                let f_ty = stage.types.scalar(ScalarTy::F32);
                let f_name = format!("__depth_flag_{}", p_info.name);
                let f_sym = HirBuilder::new(stage).param(f_name.clone(), f_ty, p_info.span);
                new_params.push(f_sym);
                new_sig_params.push(ParamSig {
                    name: Some(f_name),
                    ty: f_ty,
                    dir: ParamDir::In,
                    memory: MemoryQual::default(),
                    symbol: Some(f_sym),
                });
                Some(f_sym)
            } else {
                None
            };

            split_params.insert(
                p_sym,
                SplitParam {
                    tex_sym: p_sym,
                    tex_ty,
                    smp_sym,
                    smp_ty,
                    depth_flag_sym,
                    meta,
                },
            );
            plan.push(ParamExpansion::Sampler {
                needs_sampler,
                carries_depth_flag,
            });
        }

        stage.functions.get_mut(func_id).params = new_params;
        stage.symbols.func_sigs.get_mut(func_sig_id).params = new_sig_params;
        func_param_plans.insert(func_id, plan);
    }

    let mut lowerer = StageLowerer {
        stage_kind,
        stage,
        limits,
        diags,
        split_globals,
        failed_globals,
        split_params,
        func_param_plans,
        diagnosed_buffer_funcs,
        lowered_exprs: BTreeSet::new(),
        depth_read_fn: None,
        paged_read_fns: BTreeMap::new(),
        int_tex_fns: BTreeMap::new(),
        gather_offsets_fns: BTreeMap::new(),
        query_lod_fns: BTreeMap::new(),
        flag_uniform_cache: BTreeMap::new(),
        dispatch_counter: 0,
    };

    for func_id in orig_func_ids {
        if !reachable_funcs.contains(&func_id) {
            continue;
        }
        let body = lowerer.stage.functions.get(func_id).body.clone();
        for stmt_id in body {
            lowerer.lower_stmt(stmt_id);
        }
    }
    let global_init_exprs: Vec<HirExprId> =
        lowerer.stage.global_inits.iter().map(|&(_, e)| e).collect();
    for init_expr in global_init_exprs {
        lowerer.lower_expr(init_expr);
    }
    drop(lowerer);

    // Drop sampler globals never referenced after lowering (e.g. integer-only or texelFetch-only).
    let post_reachable = match hir_walk::collect_reachable_symbols(stage, REACHABLE_SYM_OPTS) {
        Ok(syms) => syms,
        Err(err) => {
            err.report_for_stage(stage, None, None, diags);
            BTreeSet::new()
        }
    };
    let mut kept_globals = Vec::with_capacity(stage.globals.len());
    let mut distinct_sampler_bindings: BTreeSet<(u32, u32)> = BTreeSet::new();
    let mut last_sampler_span: Option<Span> = None;

    for &sym_id in &stage.globals {
        let sym = stage.symbols.symbols.get(sym_id);
        if sym.kind == SymbolKind::SamplerHandle {
            if !post_reachable.contains(&sym_id) {
                continue;
            }
            if let (Some(set), Some(binding)) = (sym.binding.set, sym.binding.binding) {
                distinct_sampler_bindings.insert((set, binding));
            }
            last_sampler_span = Some(sym.span);
        }
        kept_globals.push(sym_id);
    }
    stage.globals = kept_globals;

    if distinct_sampler_bindings.len() > limits.max_samplers_per_stage as usize {
        diags.stage_error(
            stage,
            DiagCode::SamplerLimitExceeded,
            last_sampler_span,
            format!(
                "stage uses {} distinct samplers, exceeding limit of {}",
                distinct_sampler_bindings.len(),
                limits.max_samplers_per_stage
            ),
        );
    }

    distinct_sampler_bindings
}

struct ExprCollector {
    exprs: Vec<HirExprId>,
}

impl HirVisitor for ExprCollector {
    fn visit_expr(&mut self, _stage: &TypedStage, id: HirExprId) -> VisitControl {
        self.exprs.push(id);
        VisitControl::Continue
    }
}

fn collect_stmt_exprs(
    stage: &TypedStage,
    stmts: &[HirStmtId],
    opts: VisitOpts,
) -> Result<Vec<HirExprId>, HirWalkError> {
    let mut collector = ExprCollector { exprs: Vec::new() };
    hir_walk::visit_stmts_with_opts(stage, stmts, opts, &mut collector)?;
    Ok(collector.exprs)
}

fn collect_sub_exprs(
    stage: &TypedStage,
    root: HirExprId,
    opts: VisitOpts,
) -> Result<Vec<HirExprId>, HirWalkError> {
    let mut collector = ExprCollector { exprs: Vec::new() };
    hir_walk::visit_expr_with_opts(stage, root, opts, &mut collector)?;
    Ok(collector.exprs)
}

fn stage_reachable_funcs(stage: &TypedStage, diags: &mut DiagnosticBag) -> BTreeSet<HirFuncId> {
    // WARN(spec-reading): lowers only functions reachable from entry when present else flagged or all functions, no rule found
    hir_walk::resolve_reachable_func_ids(stage, ReachableRoots::LiveFromEntryOrFallback, true)
        .unwrap_or_else(|err| {
            err.report_for_stage(stage, None, None, diags);
            BTreeSet::new()
        })
}

fn analyze_function_sampler_params(
    stage: &TypedStage,
    reachable_funcs: &BTreeSet<HirFuncId>,
    split_globals: &BTreeMap<SymbolId, SplitGlobal>,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> (BTreeSet<(HirFuncId, usize)>, BTreeSet<(HirFuncId, usize)>) {
    let mut param_index_by_sym: BTreeMap<SymbolId, (HirFuncId, usize)> = BTreeMap::new();
    for (func_id, func) in stage.functions.iter() {
        for (idx, &p_sym) in func.params.iter().enumerate() {
            param_index_by_sym.insert(p_sym, (func_id, idx));
        }
    }

    let walk_opts = VisitOpts {
        dedup: true,
        visit_exprs: true,
        max_depth: Some(max_lower_depth(limits)),
    };
    let dispatch_limits = HandleDispatchLimits::from_limits(limits);
    let collect_leaves = |expr_id, diags: &mut DiagnosticBag| {
        collect_handle_leaf_symbols(stage, expr_id, dispatch_limits).unwrap_or_else(|err| {
            err.report_for_stage(
                stage,
                "sampler",
                "sampler parameter analysis",
                Some(stage.exprs.get(expr_id).span),
                diags,
            );
            Vec::new()
        })
    };
    let collect_call_edges =
        |callee_id, args: &[HirExprId], call_edges: &mut Vec<_>, diags: &mut DiagnosticBag| {
            for (arg_idx, &arg_expr) in args.iter().enumerate() {
                if !contains_combined_sampler(&stage.types, stage.exprs.get(arg_expr).ty) {
                    continue;
                }
                for sym_id in collect_leaves(arg_expr, diags) {
                    call_edges.push((sym_id, (callee_id, arg_idx)));
                }
            }
        };
    let mut needs_sampler: BTreeSet<(HirFuncId, usize)> = BTreeSet::new();
    let mut carries_depth: BTreeSet<(HirFuncId, usize)> = BTreeSet::new();
    let mut call_edges: Vec<(SymbolId, (HirFuncId, usize))> = Vec::new();

    for (func_id, func) in stage.functions.iter() {
        if !reachable_funcs.contains(&func_id) {
            continue;
        }
        let exprs = match collect_stmt_exprs(stage, &func.body, walk_opts) {
            Ok(exprs) => exprs,
            Err(err) => {
                err.report_for_stage(stage, None, None, diags);
                continue;
            }
        };
        for expr_id in exprs {
            let HirExprKind::Call { target, args } = &stage.exprs.get(expr_id).kind else {
                continue;
            };
            match target {
                CallTarget::Builtin(builtin) => {
                    if matches!(
                        builtin,
                        BuiltinFn::TextureGather
                            | BuiltinFn::TextureGatherOffset
                            | BuiltinFn::TextureGatherOffsets
                    ) && let Some(&arg0) = args.first()
                    {
                        for sym_id in collect_leaves(arg0, diags) {
                            if let Some(&(f_id, p_idx)) = param_index_by_sym.get(&sym_id)
                                && f_id == func_id
                            {
                                needs_sampler.insert((f_id, p_idx));
                            }
                        }
                    }
                }
                CallTarget::User(callee_id) => {
                    collect_call_edges(*callee_id, args, &mut call_edges, diags);
                }
                CallTarget::TypeCtor(_) => {}
            }
        }
    }

    for &(_, init_expr) in &stage.global_inits {
        let exprs = match collect_sub_exprs(stage, init_expr, walk_opts) {
            Ok(exprs) => exprs,
            Err(err) => {
                err.report_for_stage(stage, None, None, diags);
                continue;
            }
        };
        for expr_id in exprs {
            if let HirExprKind::Call {
                target: CallTarget::User(callee_id),
                args,
            } = &stage.exprs.get(expr_id).kind
            {
                collect_call_edges(*callee_id, args, &mut call_edges, diags);
            }
        }
    }

    for &(arg_sym, target_param) in &call_edges {
        if let Some(SplitGlobal::Texture {
            depth_rule: Some(_),
            ..
        }) = split_globals.get(&arg_sym)
        {
            carries_depth.insert(target_param);
        }
    }

    let mut changed = true;
    while changed {
        changed = false;
        for &(arg_sym, target_param) in &call_edges {
            if let Some(&caller_param) = param_index_by_sym.get(&arg_sym) {
                if needs_sampler.contains(&target_param) && needs_sampler.insert(caller_param) {
                    changed = true;
                }
                if carries_depth.contains(&caller_param) && carries_depth.insert(target_param) {
                    changed = true;
                }
            }
        }
    }

    (needs_sampler, carries_depth)
}

fn describe_sampler_expr(stage: &TypedStage, expr_id: HirExprId, depth: usize) -> String {
    if depth >= 8 {
        return "...".to_owned();
    }
    match &stage.exprs.get(expr_id).kind {
        HirExprKind::Symbol(sym_id) => stage.symbols.symbols.get(*sym_id).name.clone(),
        HirExprKind::Const(cv) => match cv {
            ConstValue::Bool(b) => b.to_string(),
            ConstValue::I32(v) => v.to_string(),
            ConstValue::U32(v) => format!("{v}u"),
            ConstValue::F32(v) => v.to_string(),
            ConstValue::F64(v) => v.to_string(),
            ConstValue::Composite { .. } => "<const>".to_owned(),
        },
        HirExprKind::Index { base, index } => format!(
            "{}[{}]",
            describe_sampler_expr(stage, *base, depth + 1),
            describe_sampler_expr(stage, *index, depth + 1)
        ),
        HirExprKind::Field { base, field_index } => {
            let base_ty = stage.exprs.get(*base).ty;
            let field_name = match stage.types.get(base_ty) {
                Type::Struct(sdef) => sdef
                    .fields
                    .get(*field_index as usize)
                    .map(|f| f.name.clone())
                    .unwrap_or_else(|| field_index.to_string()),
                _ => field_index.to_string(),
            };
            format!(
                "{}.{}",
                describe_sampler_expr(stage, *base, depth + 1),
                field_name
            )
        }
        HirExprKind::Ternary {
            cond,
            then_expr,
            else_expr,
        } => format!(
            "({} ? {} : {})",
            describe_sampler_expr(stage, *cond, depth + 1),
            describe_sampler_expr(stage, *then_expr, depth + 1),
            describe_sampler_expr(stage, *else_expr, depth + 1)
        ),
        HirExprKind::Sequence(items) => {
            let parts: Vec<String> = items
                .iter()
                .map(|&e| describe_sampler_expr(stage, e, depth + 1))
                .collect();
            format!("({})", parts.join(", "))
        }
        HirExprKind::Call { target, .. } => match target {
            CallTarget::User(fid) => format!("{}(...)", stage.functions.get(*fid).name),
            CallTarget::Builtin(b) => format!("{b:?}(...)"),
            CallTarget::TypeCtor(_) => "<ctor>(...)".to_owned(),
        },
        HirExprKind::Coerce { expr, .. } => describe_sampler_expr(stage, *expr, depth + 1),
        HirExprKind::ZeroValue
        | HirExprKind::Unary { .. }
        | HirExprKind::Binary { .. }
        | HirExprKind::Assign { .. }
        | HirExprKind::Swizzle { .. }
        | HirExprKind::RuntimeArrayLength { .. }
        | HirExprKind::Compose { .. }
        | HirExprKind::SampleImage { .. }
        | HirExprKind::LoadImage { .. }
        | HirExprKind::ImageAtomic { .. }
        | HirExprKind::ImageQuery { .. } => "<expression>".to_owned(),
    }
}

enum LowerWork {
    Stmt {
        id: HirStmtId,
        depth: usize,
    },
    ExprEnter {
        id: HirExprId,
        depth: usize,
    },
    SamplerArg {
        id: HirExprId,
        depth: usize,
        sampler_depth: usize,
    },
    PostUserCall {
        expr_id: HirExprId,
        callee_id: HirFuncId,
        args: Vec<HirExprId>,
        ty: TypeId,
        span: Span,
    },
    PostTextureBuiltin {
        expr_id: HirExprId,
        builtin: BuiltinFn,
        args: Vec<HirExprId>,
        ty: TypeId,
        span: Span,
    },
    PostUnconsumedSampler {
        expr_id: HirExprId,
        ty: TypeId,
        span: Span,
        is_ternary: bool,
    },
}

struct StageLowerer<'a> {
    stage_kind: StageKind,
    stage: &'a mut TypedStage,
    limits: &'a Limits,
    diags: &'a mut DiagnosticBag,
    split_globals: BTreeMap<SymbolId, SplitGlobal>,
    failed_globals: BTreeSet<SymbolId>,
    split_params: BTreeMap<SymbolId, SplitParam>,
    func_param_plans: BTreeMap<HirFuncId, Vec<ParamExpansion>>,
    diagnosed_buffer_funcs: BTreeSet<HirFuncId>,
    lowered_exprs: BTreeSet<HirExprId>,
    depth_read_fn: Option<HirFuncId>,
    paged_read_fns: BTreeMap<String, HirFuncId>,
    int_tex_fns: BTreeMap<IntTexKey, HirFuncId>,
    gather_offsets_fns: BTreeMap<GatherOffsetsKey, HirFuncId>,
    query_lod_fns: BTreeMap<QueryLodKey, HirFuncId>,
    flag_uniform_cache: BTreeMap<String, FlagUniformTarget>,
    dispatch_counter: usize,
}

struct DirectSamplerDispatch<'lowerer, 'stage, 'args> {
    lowerer: &'lowerer mut StageLowerer<'stage>,
    builtin: BuiltinFn,
    args: &'args [HirExprId],
    ret_ty: TypeId,
    span: Span,
}

struct DirectSamplerValue {
    expr: HirExprId,
    ty: TypeId,
    same_handles: Option<(SymbolId, Option<SymbolId>)>,
}

impl HandleBranchEmitter<ResolvedSampler, 1> for DirectSamplerDispatch<'_, '_, '_> {
    type Block = Option<DirectSamplerValue>;
    type Condition = HirExprId;

    fn emit_prefix(&mut self, expr: HirExprId, _block: &mut Self::Block) {
        self.lowerer.emit_error(
            DiagCode::InternalError,
            self.lowerer.stage.exprs.get(expr).span,
            "unexpected sequence prefix in direct sampler dispatch".to_owned(),
        );
    }

    fn emit_condition(&mut self, expr: HirExprId, _block: &mut Self::Block) -> Self::Condition {
        expr
    }

    fn same_pure_condition(&self, first: HirExprId, second: HirExprId) -> bool {
        first == second
    }

    fn emit_if(
        &mut self,
        condition: Self::Condition,
        accept: Self::Block,
        reject: Self::Block,
        span: Span,
        block: &mut Self::Block,
    ) {
        let (Some(accept), Some(reject)) = (accept, reject) else {
            return;
        };
        if accept.same_handles.is_some() && accept.same_handles == reject.same_handles {
            *block = Some(accept);
            return;
        }
        if accept.ty != reject.ty {
            self.lowerer.emit_error(
                DiagCode::InternalError,
                span,
                "direct sampler dispatch branches returned different types".to_owned(),
            );
            return;
        }
        let expr = HirBuilder::new(self.lowerer.stage).expr(
            HirExprKind::Ternary {
                cond: condition,
                then_expr: accept.expr,
                else_expr: reject.expr,
            },
            accept.ty,
            span,
        );
        *block = Some(DirectSamplerValue {
            expr,
            ty: accept.ty,
            same_handles: None,
        });
    }

    fn emit_leaf(&mut self, [leaf]: [&ResolvedSampler; 1], block: &mut Self::Block) {
        let same_handles = match *leaf {
            ResolvedSampler::Texture {
                tex_sym,
                smp_sym,
                meta,
                ..
            } => {
                let sampler = if builtin_needs_sampler(self.builtin, meta) {
                    smp_sym
                } else {
                    None
                };
                Some((tex_sym, sampler))
            }
            ResolvedSampler::TexelBuffer { .. } => None,
        };
        if let Some((kind, ty)) = self.lowerer.lower_single_leaf_texture_builtin(
            self.builtin,
            leaf,
            self.args,
            self.ret_ty,
            self.span,
        ) {
            let expr = HirBuilder::new(self.lowerer.stage).expr(kind, ty, self.span);
            *block = Some(DirectSamplerValue {
                expr,
                ty,
                same_handles,
            });
        }
    }
}

impl<'a> StageLowerer<'a> {
    fn unwrap_or_diag<T>(&mut self, res: Result<T, Diagnostic>) -> Option<T> {
        match res {
            Ok(v) => Some(v),
            Err(diag) => {
                self.diags.push(diag);
                None
            }
        }
    }

    fn scalar_or_vec_ty_checked(
        &mut self,
        s: ScalarTy,
        components: u32,
        span: Span,
    ) -> Option<TypeId> {
        let Some(ty) = HirBuilder::new(self.stage).scalar_or_vec_ty(s, components) else {
            self.emit_error(
                DiagCode::InternalError,
                span,
                format!("invalid {s:?} vector width {components}"),
            );
            return None;
        };
        Some(ty)
    }

    fn eval_const_i32(&self, expr_id: HirExprId) -> Option<i32> {
        try_eval_hir_const_i32_with_limits(self.stage, expr_id, self.limits)
    }

    fn eval_const_f32(&self, expr_id: HirExprId) -> Option<f32> {
        try_eval_hir_const_with_limits(self.stage, expr_id, self.limits).and_then(|cv| cv.as_f32())
    }

    fn eval_const_int_or_ivec(&self, expr_id: HirExprId) -> Option<ConstValue> {
        let cv = try_eval_hir_const_with_limits(self.stage, expr_id, self.limits)?;
        let is_int_or_ivec = match &cv {
            ConstValue::I32(_) => true,
            ConstValue::Composite { elements, .. } => {
                !elements.is_empty() && elements.iter().all(|e| matches!(e, ConstValue::I32(_)))
            }
            _ => false,
        };
        is_int_or_ivec.then_some(cv)
    }

    fn image_size_u(
        &mut self,
        tex_expr: HirExprId,
        meta: SamplerMeta,
        level: Option<HirExprId>,
        span: Span,
    ) -> Option<HirExprId> {
        let size_components = meta.texture_dim().size_components();
        let u_ty = self.scalar_or_vec_ty_checked(ScalarTy::U32, size_components, span)?;
        let level = if meta.multisampled || meta.dim == ImageDim::Rect {
            None
        } else {
            level
        };
        Some(HirBuilder::new(self.stage).expr(
            HirExprKind::ImageQuery {
                image: tex_expr,
                query: ImageQueryKind::Size { level },
            },
            u_ty,
            span,
        ))
    }

    fn resolve_sampler_symbol(&self, sym_id: SymbolId) -> Option<ResolvedSampler> {
        if let Some(g) = self.split_globals.get(&sym_id) {
            return Some(match g {
                SplitGlobal::Texture {
                    tex_sym,
                    tex_ty,
                    smp_sym,
                    smp_ty,
                    meta,
                    depth_rule,
                    paged_rule,
                } => ResolvedSampler::Texture {
                    tex_sym: *tex_sym,
                    tex_ty: *tex_ty,
                    smp_sym: *smp_sym,
                    smp_ty: *smp_ty,
                    meta: *meta,
                    depth_flag: match depth_rule {
                        Some(r) => DepthFlagSource::GlobalRule(r.clone()),
                        None => DepthFlagSource::None,
                    },
                    paged_rule: paged_rule.clone(),
                },
                SplitGlobal::TexelBuffer { buf_sym, kind } => ResolvedSampler::TexelBuffer {
                    buf_sym: *buf_sym,
                    kind: *kind,
                },
            });
        }
        if let Some(p) = self.split_params.get(&sym_id) {
            return Some(ResolvedSampler::Texture {
                tex_sym: p.tex_sym,
                tex_ty: p.tex_ty,
                smp_sym: p.smp_sym,
                smp_ty: p.smp_ty,
                meta: p.meta,
                depth_flag: match p.depth_flag_sym {
                    Some(flag_sym) => DepthFlagSource::Param(flag_sym),
                    None => DepthFlagSource::None,
                },
                paged_rule: None,
            });
        }
        None
    }

    fn resolve_sampler_tree(&self, expr_id: HirExprId) -> Result<SamplerTree, HandleResolveError> {
        let limits = HandleDispatchLimits::from_limits(self.limits);
        let reject = |expr| {
            let desc = describe_sampler_expr(self.stage, expr, 0);
            format!(
                "sampler expression `{desc}` cannot be lowered to static texture/sampler handles"
            )
        };
        resolve_handle_tree(self.stage, expr_id, limits, &mut |leaf| match leaf {
            HandleLeafRef::Symbol { sym, expr, .. } => {
                if sym.index() >= self.stage.symbols.symbols.len() {
                    return Err(format!("sampler symbol {} is out of bounds", sym.raw()));
                }
                self.resolve_sampler_symbol(sym)
                    .map(HandleLeafResolution::Leaf)
                    .ok_or_else(|| reject(expr))
            }
            HandleLeafRef::Indexed { expr, .. } | HandleLeafRef::Field { expr, .. } => {
                Err(reject(expr))
            }
        })
        .map_err(|err| {
            if let HandleResolveError::UnsupportedExpr { span, expr }
            | HandleResolveError::EmptySequence { span, expr } = err
            {
                HandleResolveError::LeafRejected {
                    span,
                    expr,
                    message: reject(expr),
                }
            } else {
                err
            }
        })
    }

    fn is_already_diagnosed_unresolved_global(&self, expr_id: HirExprId) -> bool {
        if !self.diags.has_errors() {
            return false;
        }
        if let HirExprKind::Symbol(sym_id) = self.stage.exprs.get(expr_id).kind {
            return self.failed_globals.contains(&sym_id);
        }
        false
    }

    fn emit_error(&mut self, code: DiagCode, span: Span, msg: String) {
        self.diags.error(
            code,
            Some(self.stage_kind),
            Some(&self.stage.source_map),
            Some(span),
            msg,
        );
    }

    fn emit_unsupported(&mut self, span: Span, msg: String) {
        self.emit_error(DiagCode::UnsupportedFeature, span, msg);
    }

    fn replace_with_zero_after_error(
        &mut self,
        expr_id: HirExprId,
        ty: TypeId,
        span: Span,
        context: &str,
    ) {
        // Guarantee that zero substitution only occurs once an error is recorded in `self.diags`.
        if !self.diags.has_errors() {
            self.emit_error(
                DiagCode::InternalError,
                span,
                format!("failed to lower {context}"),
            );
        }
        let safe_ty = if contains_combined_sampler(&self.stage.types, ty) {
            self.stage.types.intern(Type::Void)
        } else {
            ty
        };
        let slot = self.stage.exprs.get_mut(expr_id);
        slot.kind = HirExprKind::ZeroValue;
        slot.ty = safe_ty;
    }

    fn is_effect_free(&self, expr_id: HirExprId) -> bool {
        let max_depth = HandleDispatchLimits::from_limits(self.limits)
            .max_tree_depth
            .saturating_sub(1);
        !hir_walk::expr_has_side_effects(self.stage, expr_id, Some(max_depth)).unwrap_or(true)
    }

    fn lower_stmt(&mut self, stmt_id: HirStmtId) {
        self.run_lower_worklist(vec![LowerWork::Stmt {
            id: stmt_id,
            depth: 0,
        }]);
    }

    fn lower_expr(&mut self, expr_id: HirExprId) {
        self.run_lower_worklist(vec![LowerWork::ExprEnter {
            id: expr_id,
            depth: 0,
        }]);
    }

    fn run_lower_worklist(&mut self, mut work: Vec<LowerWork>) {
        let max_depth = max_lower_depth(self.limits);
        let max_sampler_depth = HandleDispatchLimits::from_limits(self.limits).max_tree_depth;
        let mut child_buf: Vec<LowerWork> = Vec::new();

        while let Some(item) = work.pop() {
            match item {
                LowerWork::Stmt { id, depth } => {
                    if id.index() >= self.stage.stmts.len() {
                        self.emit_error(
                            DiagCode::InternalError,
                            Span::SYNTHETIC,
                            format!("statement handle {} is out of bounds", id.raw()),
                        );
                        continue;
                    }
                    let span = self.stage.stmts.get(id).span;
                    if depth > max_depth {
                        HirWalkError::DepthExceeded { span }.report_for_stage(
                            self.stage,
                            Some("combined sampler lowering"),
                            None,
                            self.diags,
                        );
                        continue;
                    }
                    let next_depth = depth + 1;
                    child_buf.clear();
                    hir_walk::for_each_stmt_child_item(
                        &self.stage.stmts.get(id).kind,
                        &mut |child| match child {
                            HirStmtChild::Expr(e) => child_buf.push(LowerWork::ExprEnter {
                                id: e,
                                depth: next_depth,
                            }),
                            HirStmtChild::Stmt(s) => child_buf.push(LowerWork::Stmt {
                                id: s,
                                depth: next_depth,
                            }),
                        },
                    );
                    work.extend(child_buf.drain(..).rev());
                }
                LowerWork::ExprEnter { id, depth } => {
                    if id.index() >= self.stage.exprs.len() {
                        self.emit_error(
                            DiagCode::InternalError,
                            Span::SYNTHETIC,
                            format!("expression handle {} is out of bounds", id.raw()),
                        );
                        continue;
                    }
                    if !self.lowered_exprs.insert(id) {
                        continue;
                    }
                    let expr_span = self.stage.exprs.get(id).span;
                    let expr_ty = self.stage.exprs.get(id).ty;
                    if depth > max_depth {
                        HirWalkError::DepthExceeded { span: expr_span }.report_for_stage(
                            self.stage,
                            Some("combined sampler lowering"),
                            None,
                            self.diags,
                        );
                        continue;
                    }
                    let next_depth = depth + 1;
                    let is_sampler_ty = contains_combined_sampler(&self.stage.types, expr_ty);
                    match &self.stage.exprs.get(id).kind {
                        HirExprKind::Symbol(sym_id) => {
                            let sym_ty = self.stage.symbols.symbols.get(*sym_id).ty;
                            if expr_ty != sym_ty {
                                self.stage.exprs.get_mut(id).ty = sym_ty;
                            }
                        }
                        HirExprKind::Index { index, .. } if is_sampler_ty => {
                            let index = *index;
                            work.push(LowerWork::PostUnconsumedSampler {
                                expr_id: id,
                                ty: expr_ty,
                                span: expr_span,
                                is_ternary: false,
                            });
                            work.push(LowerWork::ExprEnter {
                                id: index,
                                depth: next_depth,
                            });
                        }
                        HirExprKind::Ternary { cond, .. } if is_sampler_ty => {
                            let cond = *cond;
                            work.push(LowerWork::PostUnconsumedSampler {
                                expr_id: id,
                                ty: expr_ty,
                                span: expr_span,
                                is_ternary: true,
                            });
                            work.push(LowerWork::ExprEnter {
                                id: cond,
                                depth: next_depth,
                            });
                        }
                        HirExprKind::Sequence(components) if is_sampler_ty => {
                            let prefix: Vec<HirExprId> = components
                                .split_last()
                                .map(|(_, p)| p.to_vec())
                                .unwrap_or_default();
                            work.push(LowerWork::PostUnconsumedSampler {
                                expr_id: id,
                                ty: expr_ty,
                                span: expr_span,
                                is_ternary: false,
                            });
                            for &p in prefix.iter().rev() {
                                work.push(LowerWork::ExprEnter {
                                    id: p,
                                    depth: next_depth,
                                });
                            }
                        }
                        HirExprKind::Call {
                            target: CallTarget::User(callee_id),
                            args,
                        } => {
                            let callee_id = *callee_id;
                            let args = args.clone();
                            let plan = self.func_param_plans.get(&callee_id);
                            work.push(LowerWork::PostUserCall {
                                expr_id: id,
                                callee_id,
                                args: args.clone(),
                                ty: expr_ty,
                                span: expr_span,
                            });
                            for (idx, &a) in args.iter().enumerate().rev() {
                                if plan.is_some_and(|p| {
                                    matches!(p.get(idx), Some(ParamExpansion::Sampler { .. }))
                                }) {
                                    work.push(LowerWork::SamplerArg {
                                        id: a,
                                        depth: next_depth,
                                        sampler_depth: 0,
                                    });
                                } else {
                                    work.push(LowerWork::ExprEnter {
                                        id: a,
                                        depth: next_depth,
                                    });
                                }
                            }
                        }
                        HirExprKind::Call {
                            target: CallTarget::Builtin(builtin),
                            args,
                        } if builtin.is_texture_builtin() => {
                            let builtin = *builtin;
                            let args = args.clone();
                            work.push(LowerWork::PostTextureBuiltin {
                                expr_id: id,
                                builtin,
                                args: args.clone(),
                                ty: expr_ty,
                                span: expr_span,
                            });
                            if let Some((&arg0, rest)) = args.split_first() {
                                for &a in rest.iter().rev() {
                                    work.push(LowerWork::ExprEnter {
                                        id: a,
                                        depth: next_depth,
                                    });
                                }
                                work.push(LowerWork::SamplerArg {
                                    id: arg0,
                                    depth: next_depth,
                                    sampler_depth: 0,
                                });
                            }
                        }
                        kind => {
                            child_buf.clear();
                            hir_walk::for_each_expr_child(kind, &mut |child| {
                                child_buf.push(LowerWork::ExprEnter {
                                    id: child,
                                    depth: next_depth,
                                });
                            });
                            work.extend(child_buf.drain(..).rev());
                        }
                    }
                }
                LowerWork::SamplerArg {
                    id,
                    depth,
                    sampler_depth,
                } => {
                    if id.index() >= self.stage.exprs.len() {
                        self.emit_error(
                            DiagCode::InternalError,
                            Span::SYNTHETIC,
                            format!("expression handle {} is out of bounds", id.raw()),
                        );
                        continue;
                    }
                    if sampler_depth >= max_sampler_depth || !self.lowered_exprs.insert(id) {
                        continue;
                    }
                    let expr_span = self.stage.exprs.get(id).span;
                    if depth > max_depth {
                        HirWalkError::DepthExceeded { span: expr_span }.report_for_stage(
                            self.stage,
                            Some("combined sampler lowering"),
                            None,
                            self.diags,
                        );
                        continue;
                    }
                    let next_depth = depth + 1;
                    let next_sdepth = sampler_depth + 1;
                    match &self.stage.exprs.get(id).kind {
                        HirExprKind::Symbol(_) => {}
                        HirExprKind::Ternary {
                            cond,
                            then_expr,
                            else_expr,
                        } => {
                            let (cond, then_expr, else_expr) = (*cond, *then_expr, *else_expr);
                            work.push(LowerWork::SamplerArg {
                                id: else_expr,
                                depth: next_depth,
                                sampler_depth: next_sdepth,
                            });
                            work.push(LowerWork::SamplerArg {
                                id: then_expr,
                                depth: next_depth,
                                sampler_depth: next_sdepth,
                            });
                            work.push(LowerWork::ExprEnter {
                                id: cond,
                                depth: next_depth,
                            });
                        }
                        HirExprKind::Sequence(items) => {
                            if let Some((&last, prefix)) = items.split_last() {
                                let prefix: Vec<HirExprId> = prefix.to_vec();
                                work.push(LowerWork::SamplerArg {
                                    id: last,
                                    depth: next_depth,
                                    sampler_depth: next_sdepth,
                                });
                                for &p in prefix.iter().rev() {
                                    work.push(LowerWork::ExprEnter {
                                        id: p,
                                        depth: next_depth,
                                    });
                                }
                            }
                        }
                        HirExprKind::Index { base, index } => {
                            let (base, index) = (*base, *index);
                            work.push(LowerWork::ExprEnter {
                                id: index,
                                depth: next_depth,
                            });
                            work.push(LowerWork::SamplerArg {
                                id: base,
                                depth: next_depth,
                                sampler_depth: next_sdepth,
                            });
                        }
                        HirExprKind::Field { base, .. } => {
                            let base = *base;
                            work.push(LowerWork::SamplerArg {
                                id: base,
                                depth: next_depth,
                                sampler_depth: next_sdepth,
                            });
                        }
                        _ => {
                            self.lowered_exprs.remove(&id);
                            work.push(LowerWork::ExprEnter { id, depth });
                        }
                    }
                }
                LowerWork::PostUserCall {
                    expr_id,
                    callee_id,
                    args,
                    ty,
                    span,
                } => {
                    self.lower_user_call(expr_id, callee_id, &args, ty, span);
                }
                LowerWork::PostTextureBuiltin {
                    expr_id,
                    builtin,
                    args,
                    ty,
                    span,
                } => {
                    self.lower_texture_builtin(expr_id, builtin, &args, ty, span);
                }
                LowerWork::PostUnconsumedSampler {
                    expr_id,
                    ty,
                    span,
                    is_ternary,
                } => {
                    let desc = describe_sampler_expr(self.stage, expr_id, 0);
                    let msg = if is_ternary {
                        format!(
                            "unconsumed conditional sampler expression `{desc}` cannot be lowered"
                        )
                    } else {
                        format!("unconsumed sampler expression `{desc}` cannot be lowered")
                    };
                    self.emit_unsupported(span, msg);
                    self.replace_with_zero_after_error(expr_id, ty, span, &desc);
                }
            }
        }
    }

    fn lower_user_call(
        &mut self,
        expr_id: HirExprId,
        callee_id: HirFuncId,
        args: &[HirExprId],
        ret_ty: TypeId,
        span: Span,
    ) {
        let Some(plan) = self.func_param_plans.get(&callee_id).cloned() else {
            return;
        };
        if plan
            .iter()
            .any(|p| matches!(p, ParamExpansion::UnsupportedBuffer))
        {
            let callee_name = self.stage.functions.get(callee_id).name.clone();
            if !self.diagnosed_buffer_funcs.contains(&callee_id) {
                self.emit_unsupported(
                    span,
                    format!(
                        "calling `{callee_name}` with a texel buffer parameter is not supported"
                    ),
                );
            }
            self.replace_with_zero_after_error(expr_id, ret_ty, span, &callee_name);
            return;
        }
        if !plan
            .iter()
            .any(|p| matches!(p, ParamExpansion::Sampler { .. }))
        {
            return;
        }

        let mut resolved_trees: Vec<Option<SamplerTree>> = Vec::with_capacity(args.len());
        let mut has_conditional = false;
        for (idx, &arg_expr) in args.iter().enumerate() {
            if matches!(plan.get(idx), Some(ParamExpansion::Sampler { .. })) {
                match self.resolve_sampler_tree(arg_expr) {
                    Ok(tree) => {
                        if tree.as_single_leaf().is_none() {
                            has_conditional = true;
                        }
                        resolved_trees.push(Some(tree));
                    }
                    Err(err) => {
                        let arg_span = self.stage.exprs.get(arg_expr).span;
                        let err_span = err.span().unwrap_or(arg_span);
                        if !self.is_already_diagnosed_unresolved_global(arg_expr) {
                            err.report_for_stage(
                                self.stage,
                                "sampler",
                                "user call sampler argument",
                                Some(arg_span),
                                self.diags,
                            );
                        }
                        self.replace_with_zero_after_error(
                            expr_id,
                            ret_ty,
                            err_span,
                            "user call sampler argument",
                        );
                        return;
                    }
                }
            } else {
                resolved_trees.push(None);
            }
        }

        // WARN(spec-reading): lowers ternary/sequence sampler arguments via dispatch helper capped at 64 combinations, GLSL 4.60 §4.1.7
        if has_conditional {
            self.lower_user_call_dispatch(
                expr_id,
                callee_id,
                &plan,
                args,
                &resolved_trees,
                ret_ty,
                span,
            );
            return;
        }

        let mut new_args = Vec::with_capacity(args.len() + 2);
        for (idx, &arg_expr) in args.iter().enumerate() {
            match plan.get(idx).copied() {
                Some(ParamExpansion::Normal { .. }) | None => {
                    new_args.push(arg_expr);
                }
                Some(ParamExpansion::UnsupportedBuffer) => {
                    self.emit_unsupported(
                        span,
                        "passing a texel buffer to a function parameter is not supported"
                            .to_owned(),
                    );
                    self.replace_with_zero_after_error(
                        expr_id,
                        ret_ty,
                        span,
                        "texel buffer argument",
                    );
                    return;
                }
                Some(ParamExpansion::Sampler {
                    needs_sampler,
                    carries_depth_flag,
                }) => {
                    let arg_span = self.stage.exprs.get(arg_expr).span;
                    let Some(resolved @ ResolvedSampler::Texture { .. }) = resolved_trees[idx]
                        .as_ref()
                        .and_then(SamplerTree::as_single_leaf)
                    else {
                        let desc = describe_sampler_expr(self.stage, arg_expr, 0);
                        self.emit_unsupported(
                            arg_span,
                            format!(
                                "texel buffer `{desc}` cannot be passed to a sampled texture parameter"
                            ),
                        );
                        self.replace_with_zero_after_error(expr_id, ret_ty, arg_span, &desc);
                        return;
                    };
                    if self
                        .push_expanded_user_sampler_args(
                            resolved,
                            needs_sampler,
                            carries_depth_flag,
                            arg_span,
                            &mut new_args,
                        )
                        .is_none()
                    {
                        self.replace_with_zero_after_error(
                            expr_id,
                            ret_ty,
                            arg_span,
                            "depth filter flag uniform",
                        );
                        return;
                    }
                }
            }
        }
        if let HirExprKind::Call {
            args: call_args, ..
        } = &mut self.stage.exprs.get_mut(expr_id).kind
        {
            *call_args = new_args;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_user_call_dispatch(
        &mut self,
        expr_id: HirExprId,
        callee_id: HirFuncId,
        plan: &[ParamExpansion],
        args: &[HirExprId],
        resolved_trees: &[Option<SamplerTree>],
        ret_ty: TypeId,
        span: Span,
    ) {
        let f32_ty = self.stage.types.scalar(ScalarTy::F32);
        let i32_ty = self.stage.types.scalar(ScalarTy::I32);

        let mut helper_params: Vec<(SymbolId, ParamDir)> = Vec::new();
        let mut call_args: Vec<HirExprId> = Vec::new();
        let mut slots: Vec<UserCallArgSlot> = Vec::with_capacity(args.len());
        let mut captured: BTreeMap<SymbolId, TypeId> = BTreeMap::new();
        let limits = HandleDispatchLimits::from_limits(self.limits);

        for (idx, &arg_expr) in args.iter().enumerate() {
            let arg_span = self.stage.exprs.get(arg_expr).span;
            match plan.get(idx).copied() {
                Some(ParamExpansion::Normal { dir, ty }) => {
                    let psym = HirBuilder::new(self.stage).param_with_dir(
                        format!("__arg_{idx}"),
                        ty,
                        dir,
                        span,
                    );
                    helper_params.push((psym, dir));
                    call_args.push(arg_expr);
                    slots.push(UserCallArgSlot::Normal { param_sym: psym });
                }
                None => {
                    let ty = self.stage.exprs.get(arg_expr).ty;
                    let psym = HirBuilder::new(self.stage).param_with_dir(
                        format!("__arg_{idx}"),
                        ty,
                        ParamDir::In,
                        span,
                    );
                    helper_params.push((psym, ParamDir::In));
                    call_args.push(arg_expr);
                    slots.push(UserCallArgSlot::Normal { param_sym: psym });
                }
                Some(ParamExpansion::UnsupportedBuffer) => {
                    self.emit_unsupported(
                        arg_span,
                        "passing a texel buffer to a function parameter is not supported"
                            .to_owned(),
                    );
                    self.replace_with_zero_after_error(
                        expr_id,
                        ret_ty,
                        arg_span,
                        "texel buffer argument",
                    );
                    return;
                }
                Some(ParamExpansion::Sampler {
                    needs_sampler,
                    carries_depth_flag,
                }) => {
                    let Some(tree) = resolved_trees[idx].as_ref() else {
                        self.emit_error(
                            DiagCode::InternalError,
                            arg_span,
                            "missing resolved sampler tree for function call argument".to_owned(),
                        );
                        self.replace_with_zero_after_error(
                            expr_id,
                            ret_ty,
                            arg_span,
                            "missing resolved sampler tree",
                        );
                        return;
                    };
                    let mut all_leaves = Vec::new();
                    tree.collect_leaves(&mut all_leaves);
                    for leaf in &all_leaves {
                        match leaf {
                            ResolvedSampler::Texture {
                                tex_sym,
                                tex_ty,
                                smp_sym,
                                smp_ty,
                                depth_flag,
                                ..
                            } => {
                                self.collect_captured_param(*tex_sym, *tex_ty, &mut captured);
                                if needs_sampler
                                    && let (Some(s_sym), Some(s_ty)) = (*smp_sym, *smp_ty)
                                {
                                    self.collect_captured_param(s_sym, s_ty, &mut captured);
                                }
                                if carries_depth_flag
                                    && let DepthFlagSource::Param(f_sym) = depth_flag
                                {
                                    self.collect_captured_param(*f_sym, f32_ty, &mut captured);
                                }
                            }
                            ResolvedSampler::TexelBuffer { .. } => {
                                let desc = describe_sampler_expr(self.stage, arg_expr, 0);
                                self.emit_unsupported(
                                    arg_span,
                                    format!(
                                        "texel buffer `{desc}` cannot be passed to a sampled texture parameter"
                                    ),
                                );
                                self.replace_with_zero_after_error(
                                    expr_id, ret_ty, arg_span, &desc,
                                );
                                return;
                            }
                        }
                    }

                    if let Some(single) = tree.as_single_leaf() {
                        slots.push(UserCallArgSlot::FixedSampler {
                            resolved: single.clone(),
                            needs_sampler,
                            carries_depth_flag,
                            arg_span,
                        });
                    } else {
                        let FlattenedHandle { selector, leaves } =
                            match flatten_handle_tree(self.stage, tree, limits, arg_span) {
                                Ok(flattened) => flattened,
                                Err(err) => {
                                    self.emit_error(
                                        err.diag_code(),
                                        err.span(),
                                        err.default_message("sampler call argument"),
                                    );
                                    self.replace_with_zero_after_error(
                                        expr_id,
                                        ret_ty,
                                        arg_span,
                                        "sampler call argument",
                                    );
                                    return;
                                }
                            };
                        let sel_param =
                            HirBuilder::new(self.stage).param(format!("__sel_{idx}"), i32_ty, span);
                        helper_params.push((sel_param, ParamDir::In));
                        call_args.push(selector);
                        slots.push(UserCallArgSlot::CondSampler {
                            sel_param,
                            leaves,
                            needs_sampler,
                            carries_depth_flag,
                            arg_span,
                        });
                    }
                }
            }
        }

        let remap = self.bind_captured_params(captured, &mut helper_params, &mut call_args, span);

        let callee_ret_ty = self.stage.functions.get(callee_id).ret_ty;
        let callee_writes_storage = self.stage.functions.get(callee_id).writes_storage;
        let is_void = matches!(self.stage.types.get(callee_ret_ty), Type::Void);

        let (axes, axis_args): (Vec<_>, Vec<_>) = slots
            .iter()
            .zip(args)
            .filter_map(|(slot, &arg_expr)| match slot {
                UserCallArgSlot::CondSampler {
                    sel_param,
                    leaves,
                    arg_span,
                    ..
                } => Some((
                    SelectorAxis {
                        sel_param: *sel_param,
                        leaves,
                    },
                    (arg_expr, *arg_span),
                )),
                UserCallArgSlot::FixedSampler { .. } | UserCallArgSlot::Normal { .. } => None,
            })
            .unzip();
        let body = match build_multi_selector_dispatch_body_in(
            self,
            |ctx| &mut *ctx.stage,
            &axes,
            limits.max_branches,
            true,
            span,
            &mut |ctx, chosen| {
                ctx.build_user_call_dispatch_leaf(
                    callee_id,
                    callee_ret_ty,
                    is_void,
                    &slots,
                    chosen,
                    &remap,
                    span,
                )
                .ok_or(())
            },
        ) {
            Ok(body) => body,
            Err(DispatchBuildError::Dispatch(
                HandleDispatchError::SelectorProductLimitExceeded {
                    max_branches,
                    axis_index,
                    ..
                },
            )) => {
                let (arg_expr, arg_span) = axis_args[axis_index];
                let desc = describe_sampler_expr(self.stage, arg_expr, 0);
                self.emit_unsupported(
                    arg_span,
                    format!(
                        "conditional sampler call `{desc}` exceeds maximum {max_branches} dispatch branches"
                    ),
                );
                self.replace_with_zero_after_error(expr_id, ret_ty, arg_span, &desc);
                return;
            }
            Err(err) => {
                if let DispatchBuildError::Dispatch(err) = err {
                    self.emit_error(
                        err.diag_code(),
                        err.span(),
                        err.default_message("sampler call"),
                    );
                }
                self.replace_with_zero_after_error(
                    expr_id,
                    callee_ret_ty,
                    span,
                    "conditional user sampler call",
                );
                return;
            }
        };

        let Some(helper_id) = self.register_sampler_dispatch(
            "__sampler_call_dispatch",
            helper_params,
            callee_ret_ty,
            body,
            callee_writes_storage,
            span,
        ) else {
            self.replace_with_zero_after_error(
                expr_id,
                callee_ret_ty,
                span,
                "conditional user sampler call",
            );
            return;
        };
        let slot = self.stage.exprs.get_mut(expr_id);
        slot.kind = HirExprKind::Call {
            target: CallTarget::User(helper_id),
            args: call_args,
        };
        slot.ty = callee_ret_ty;
    }

    #[allow(clippy::too_many_arguments)]
    fn build_user_call_dispatch_leaf(
        &mut self,
        callee_id: HirFuncId,
        callee_ret_ty: TypeId,
        is_void: bool,
        slots: &[UserCallArgSlot],
        chosen: &[usize],
        remap: &BTreeMap<SymbolId, SymbolId>,
        span: Span,
    ) -> Option<Vec<HirStmtId>> {
        let mut inner_args = Vec::new();
        let mut cond_cursor = 0usize;
        for slot in slots {
            match slot {
                UserCallArgSlot::Normal { param_sym } => {
                    inner_args.push(HirBuilder::new(self.stage).sym(*param_sym, span));
                }
                UserCallArgSlot::FixedSampler {
                    resolved,
                    needs_sampler,
                    carries_depth_flag,
                    arg_span,
                } => {
                    let mapped = resolved.remap_params(remap);
                    self.push_expanded_user_sampler_args(
                        &mapped,
                        *needs_sampler,
                        *carries_depth_flag,
                        *arg_span,
                        &mut inner_args,
                    )?;
                }
                UserCallArgSlot::CondSampler {
                    leaves,
                    needs_sampler,
                    carries_depth_flag,
                    arg_span,
                    ..
                } => {
                    let leaf_idx = chosen[cond_cursor];
                    cond_cursor += 1;
                    let mapped = leaves[leaf_idx].remap_params(remap);
                    self.push_expanded_user_sampler_args(
                        &mapped,
                        *needs_sampler,
                        *carries_depth_flag,
                        *arg_span,
                        &mut inner_args,
                    )?;
                }
            }
        }
        let mut b = HirBuilder::new(self.stage);
        let call_expr = b.call(CallTarget::User(callee_id), inner_args, callee_ret_ty, span);
        let stmt = if is_void {
            b.stmt(HirStmtKind::Expr(call_expr), span)
        } else {
            b.return_stmt(Some(call_expr), span)
        };
        Some(vec![stmt])
    }

    fn push_expanded_user_sampler_args(
        &mut self,
        resolved: &ResolvedSampler,
        needs_sampler: bool,
        carries_depth_flag: bool,
        arg_span: Span,
        out: &mut Vec<HirExprId>,
    ) -> Option<()> {
        let ResolvedSampler::Texture {
            tex_sym,
            smp_sym,
            depth_flag,
            ..
        } = resolved
        else {
            return None;
        };
        out.push(HirBuilder::new(self.stage).sym(*tex_sym, arg_span));
        if needs_sampler && let Some(s_sym) = *smp_sym {
            out.push(HirBuilder::new(self.stage).sym(s_sym, arg_span));
        }
        if carries_depth_flag {
            let flag_expr = match depth_flag {
                DepthFlagSource::GlobalRule(rule) => self.build_depth_flag_expr(rule, arg_span)?,
                DepthFlagSource::Param(flag_sym) => {
                    HirBuilder::new(self.stage).sym(*flag_sym, arg_span)
                }
                DepthFlagSource::None => HirBuilder::new(self.stage).const_f32(-1.0, arg_span),
            };
            out.push(flag_expr);
        }
        Some(())
    }

    fn collect_captured_param(
        &self,
        sym_id: SymbolId,
        ty: TypeId,
        out: &mut BTreeMap<SymbolId, TypeId>,
    ) {
        if matches!(
            self.stage.symbols.symbols.get(sym_id).kind,
            SymbolKind::Param { .. }
        ) {
            out.insert(sym_id, ty);
        }
    }

    fn bind_captured_params(
        &mut self,
        captured: BTreeMap<SymbolId, TypeId>,
        helper_params: &mut Vec<(SymbolId, ParamDir)>,
        call_args: &mut Vec<HirExprId>,
        span: Span,
    ) -> BTreeMap<SymbolId, SymbolId> {
        let mut remap: BTreeMap<SymbolId, SymbolId> = BTreeMap::new();
        for (cap_idx, (orig_sym, ty)) in captured.into_iter().enumerate() {
            let mut b = HirBuilder::new(self.stage);
            let csym = b.param(format!("__cap_{cap_idx}"), ty, span);
            helper_params.push((csym, ParamDir::In));
            call_args.push(b.sym(orig_sym, span));
            remap.insert(orig_sym, csym);
        }
        remap
    }

    fn lower_texture_builtin(
        &mut self,
        expr_id: HirExprId,
        builtin: BuiltinFn,
        args: &[HirExprId],
        ret_ty: TypeId,
        span: Span,
    ) {
        let Some(&arg0) = args.first() else {
            self.emit_unsupported(
                span,
                format!("texture built-in `{builtin:?}` missing sampler argument"),
            );
            self.replace_with_zero_after_error(
                expr_id,
                ret_ty,
                span,
                "texture built-in missing sampler argument",
            );
            return;
        };
        let tree = match self.resolve_sampler_tree(arg0) {
            Ok(t) => t,
            Err(err) => {
                let arg_span = self.stage.exprs.get(arg0).span;
                let err_span = err.span().unwrap_or(arg_span);
                if !self.is_already_diagnosed_unresolved_global(arg0) {
                    err.report_for_stage(
                        self.stage,
                        "sampler",
                        "texture built-in sampler argument",
                        Some(arg_span),
                        self.diags,
                    );
                }
                self.replace_with_zero_after_error(
                    expr_id,
                    ret_ty,
                    err_span,
                    "unresolved texture sampler argument",
                );
                return;
            }
        };

        let diag_count_before = self.diags.as_slice().len();
        // WARN(spec-reading): selects the sampled value directly when operands are pure and handle metadata agrees, else uses helper dispatch, GLSL 4.60 §4.1.7
        let replacement = if let Some(resolved) = tree.as_single_leaf() {
            self.lower_single_leaf_texture_builtin(builtin, resolved, args, ret_ty, span)
        } else if self.can_use_direct_ternary_handles(builtin, &tree, args) {
            self.lower_direct_ternary_texture_builtin(builtin, &tree, args, ret_ty, span)
        } else {
            self.lower_texture_builtin_dispatch(builtin, &tree, args, ret_ty, span)
        };

        if let Some((new_kind, new_ty)) = replacement {
            let slot = self.stage.exprs.get_mut(expr_id);
            slot.kind = new_kind;
            slot.ty = new_ty;
        } else {
            let emitted_error = self.diags.as_slice()[diag_count_before..]
                .iter()
                .any(|d| d.severity == Severity::Error);
            if !emitted_error {
                let desc = describe_sampler_expr(self.stage, arg0, 0);
                self.emit_unsupported(
                    span,
                    format!(
                        "texture built-in `{builtin:?}` on sampler expression `{desc}` could not be lowered"
                    ),
                );
            }
            self.replace_with_zero_after_error(expr_id, ret_ty, span, "texture built-in");
        }
    }

    fn lower_single_leaf_texture_builtin(
        &mut self,
        builtin: BuiltinFn,
        resolved: &ResolvedSampler,
        args: &[HirExprId],
        ret_ty: TypeId,
        span: Span,
    ) -> Option<(HirExprKind, TypeId)> {
        match resolved {
            ResolvedSampler::TexelBuffer { buf_sym, kind } => {
                self.lower_texel_buffer_builtin(builtin, *buf_sym, *kind, args, span)
            }
            ResolvedSampler::Texture {
                tex_sym,
                tex_ty,
                smp_sym,
                smp_ty,
                meta,
                depth_flag,
                paged_rule,
            } => {
                let mut b = HirBuilder::new(self.stage);
                let tex_expr = b.sym(*tex_sym, span);
                let smp_expr = match *smp_sym {
                    Some(s_sym) if builtin_needs_sampler(builtin, *meta) => {
                        Some(b.sym(s_sym, span))
                    }
                    _ => None,
                };
                self.lower_sampled_texture_builtin(
                    builtin,
                    tex_expr,
                    *tex_ty,
                    smp_expr,
                    *smp_ty,
                    *meta,
                    depth_flag.clone(),
                    paged_rule.clone(),
                    args,
                    ret_ty,
                    span,
                )
            }
        }
    }

    fn can_use_direct_ternary_handles(
        &self,
        builtin: BuiltinFn,
        tree: &SamplerTree,
        args: &[HirExprId],
    ) -> bool {
        let limits = HandleDispatchLimits::from_limits(self.limits);
        let depth = tree.cond_depth();
        if tree.has_seq_prefix() || depth == 0 || depth > limits.max_direct_ternary_depth {
            return false;
        }
        let mut conds = Vec::new();
        tree.collect_conds(&mut conds);
        if !conds.iter().all(|&c| self.is_effect_free(c)) {
            return false;
        }
        if !args[1..].iter().all(|&a| self.is_effect_free(a)) {
            return false;
        }

        let mut leaves = Vec::new();
        tree.collect_leaves(&mut leaves);
        let Some(first) = leaves.first() else {
            return false;
        };
        let ResolvedSampler::Texture {
            meta: first_meta, ..
        } = first
        else {
            return false;
        };
        if first_meta.dim == ImageDim::Rect {
            return false;
        }
        let needs_smp = builtin_needs_sampler(builtin, *first_meta);
        for leaf in &leaves {
            let ResolvedSampler::Texture {
                meta,
                smp_sym,
                depth_flag: DepthFlagSource::None,
                paged_rule: None,
                ..
            } = leaf
            else {
                return false;
            };
            if *meta != *first_meta {
                return false;
            }
            if needs_smp && smp_sym.is_none() {
                return false;
            }
        }

        match builtin {
            BuiltinFn::TextureSize
            | BuiltinFn::TextureSize1D
            | BuiltinFn::TextureSize2D
            | BuiltinFn::TextureSize3D
            | BuiltinFn::TextureSizeCube
            | BuiltinFn::TextureSize2DArray => !first_meta.arrayed,
            BuiltinFn::TextureQueryLevels
            | BuiltinFn::TextureSamples
            | BuiltinFn::TexelFetch
            | BuiltinFn::TexelFetchOffset => true,
            BuiltinFn::TextureQueryLod => false,
            _ => {
                let Some(spec) = classify_sample_builtin(builtin) else {
                    return false;
                };
                if spec.is_gather_offsets || (first_meta.is_integer() && !spec.is_gather) {
                    return false;
                }
                if let Some(off_idx) = sample_offset_arg_index(spec, first_meta.shadow)
                    && let Some(&off) = args.get(off_idx)
                    && self.eval_const_int_or_ivec(off).is_none()
                {
                    return false;
                }
                if let Some(comp_idx) = sample_gather_comp_arg_index(spec, first_meta.shadow)
                    && let Some(&comp) = args.get(comp_idx)
                    && !self
                        .eval_const_i32(comp)
                        .is_some_and(|v| (0..=3).contains(&v))
                {
                    return false;
                }
                true
            }
        }
    }

    fn lower_direct_ternary_texture_builtin(
        &mut self,
        builtin: BuiltinFn,
        tree: &SamplerTree,
        args: &[HirExprId],
        ret_ty: TypeId,
        span: Span,
    ) -> Option<(HirExprKind, TypeId)> {
        let limits = HandleDispatchLimits::from_limits(self.limits);
        let mut dispatch = DirectSamplerDispatch {
            lowerer: self,
            builtin,
            args,
            ret_ty,
            span,
        };
        let mut result = None;
        if let Err(err) = emit_handle_branches([tree], limits, span, &mut dispatch, &mut result) {
            self.emit_error(
                err.diag_code(),
                err.span(),
                err.default_message("sampler expression"),
            );
            return None;
        }
        let result = result?;
        Some((self.stage.exprs.get(result.expr).kind.clone(), result.ty))
    }

    fn lower_texture_builtin_dispatch(
        &mut self,
        builtin: BuiltinFn,
        tree: &SamplerTree,
        args: &[HirExprId],
        ret_ty: TypeId,
        span: Span,
    ) -> Option<(HirExprKind, TypeId)> {
        let limits = HandleDispatchLimits::from_limits(self.limits);
        let FlattenedHandle { selector, leaves } =
            match flatten_handle_tree(self.stage, tree, limits, span) {
                Ok(flattened) => flattened,
                Err(err) => {
                    self.emit_error(
                        err.diag_code(),
                        err.span(),
                        err.default_message("sampler expression"),
                    );
                    return None;
                }
            };

        let first_meta = leaves.iter().find_map(|l| match l {
            ResolvedSampler::Texture { meta, .. } => Some(*meta),
            ResolvedSampler::TexelBuffer { .. } => None,
        });

        let i32_ty = self.stage.types.scalar(ScalarTy::I32);
        let f32_ty = self.stage.types.scalar(ScalarTy::F32);

        let mut helper_params: Vec<(SymbolId, ParamDir)> = Vec::new();
        let mut call_args: Vec<HirExprId> = Vec::new();

        let p_sel = HirBuilder::new(self.stage).param("__sel", i32_ty, span);
        helper_params.push((p_sel, ParamDir::In));
        call_args.push(selector);

        enum BuiltinArgBinding {
            RuntimeParam(SymbolId),
            InlinedConstInt(ConstValue, TypeId),
            InlinedZeroFloat,
        }

        let is_lod_builtin = classify_sample_builtin(builtin).is_some_and(|s| s.has_lod);
        let mut arg_bindings: Vec<BuiltinArgBinding> =
            Vec::with_capacity(args.len().saturating_sub(1));
        for (offset_idx, &arg_expr) in args[1..].iter().enumerate() {
            let arg_idx = offset_idx + 1;
            // WARN(spec-reading): inlines pure constant offset, gather component, and 0.0 LOD literals into dispatch branches, GLSL 4.60 §8.9.2
            if is_const_int_arg_position(builtin, first_meta, arg_idx)
                && self.is_effect_free(arg_expr)
                && let Some(cv) = self.eval_const_int_or_ivec(arg_expr)
            {
                let cv_ty = match &cv {
                    ConstValue::Composite { ty, .. } => *ty,
                    _ => i32_ty,
                };
                arg_bindings.push(BuiltinArgBinding::InlinedConstInt(cv, cv_ty));
            } else if is_lod_builtin
                && arg_idx == 2
                && self.is_effect_free(arg_expr)
                && self.eval_const_f32(arg_expr) == Some(0.0)
            {
                arg_bindings.push(BuiltinArgBinding::InlinedZeroFloat);
            } else {
                let ty = self.stage.exprs.get(arg_expr).ty;
                let psym = HirBuilder::new(self.stage).param(format!("__arg_{arg_idx}"), ty, span);
                helper_params.push((psym, ParamDir::In));
                call_args.push(arg_expr);
                arg_bindings.push(BuiltinArgBinding::RuntimeParam(psym));
            }
        }

        let mut captured: BTreeMap<SymbolId, TypeId> = BTreeMap::new();
        for leaf in &leaves {
            if let ResolvedSampler::Texture {
                tex_sym,
                tex_ty,
                smp_sym,
                smp_ty,
                meta,
                depth_flag,
                ..
            } = leaf
            {
                self.collect_captured_param(*tex_sym, *tex_ty, &mut captured);
                if builtin_needs_sampler(builtin, *meta)
                    && let (Some(s_sym), Some(s_ty)) = (*smp_sym, *smp_ty)
                {
                    self.collect_captured_param(s_sym, s_ty, &mut captured);
                }
                if builtin_uses_depth_flag(builtin, *meta)
                    && let DepthFlagSource::Param(f_sym) = depth_flag
                {
                    self.collect_captured_param(*f_sym, f32_ty, &mut captured);
                }
            }
        }

        let remap = self.bind_captured_params(captured, &mut helper_params, &mut call_args, span);

        let mut branch_bodies: Vec<Vec<HirStmtId>> = Vec::with_capacity(leaves.len());
        let mut helper_ret_ty = ret_ty;
        for (leaf_idx, leaf) in leaves.iter().enumerate() {
            let mapped_leaf = leaf.remap_params(&remap);
            let mut branch_args = Vec::with_capacity(args.len());
            branch_args.push(args[0]);
            for binding in &arg_bindings {
                let mut b = HirBuilder::new(self.stage);
                match binding {
                    BuiltinArgBinding::RuntimeParam(psym) => {
                        branch_args.push(b.sym(*psym, span));
                    }
                    BuiltinArgBinding::InlinedConstInt(cv, ty) => {
                        branch_args.push(b.expr(HirExprKind::Const(cv.clone()), *ty, span));
                    }
                    BuiltinArgBinding::InlinedZeroFloat => {
                        branch_args.push(b.const_f32(0.0, span));
                    }
                }
            }
            let (branch_kind, branch_ty) = self.lower_single_leaf_texture_builtin(
                builtin,
                &mapped_leaf,
                &branch_args,
                ret_ty,
                span,
            )?;
            if leaf_idx == 0 {
                helper_ret_ty = branch_ty;
            }
            let mut b = HirBuilder::new(self.stage);
            let branch_expr = b.expr(branch_kind, branch_ty, span);
            branch_bodies.push(vec![b.return_stmt(Some(branch_expr), span)]);
        }

        let body = match build_selector_if_chain(self.stage, p_sel, branch_bodies, span) {
            Ok(body) => body,
            Err(err) => {
                self.emit_error(
                    err.diag_code(),
                    err.span(),
                    err.default_message("sampler expression"),
                );
                return None;
            }
        };

        let helper_id = self.register_sampler_dispatch(
            "__sampler_dispatch",
            helper_params,
            helper_ret_ty,
            body,
            false,
            span,
        )?;
        Some((
            HirExprKind::Call {
                target: CallTarget::User(helper_id),
                args: call_args,
            },
            helper_ret_ty,
        ))
    }

    fn register_sampler_dispatch(
        &mut self,
        prefix: &str,
        params: Vec<(SymbolId, ParamDir)>,
        ret_ty: TypeId,
        body: Vec<HirStmtId>,
        writes_storage: bool,
        span: Span,
    ) -> Option<HirFuncId> {
        let result = register_dispatch_helper(
            self.stage,
            prefix,
            &mut self.dispatch_counter,
            DispatchNamePolicy::RejectCollision,
            params,
            ret_ty,
            body,
            writes_storage,
            span,
        );
        self.unwrap_or_diag(result)
    }

    fn lower_texel_buffer_builtin(
        &mut self,
        builtin: BuiltinFn,
        buf_sym: SymbolId,
        kind: SampledKind,
        args: &[HirExprId],
        span: Span,
    ) -> Option<(HirExprKind, TypeId)> {
        let scalar = kind.scalar();
        let mut b = HirBuilder::new(self.stage);
        let elem_ty = b.stage.types.scalar(scalar);
        let arr_ty = b.stage.types.intern(Type::Array {
            elem: elem_ty,
            size: ArraySize::Runtime,
            stride: Some(4),
        });
        let buf_expr = b.sym(buf_sym, span);
        let arr_expr = b.field(buf_expr, 0, arr_ty, span);
        match builtin {
            // WARN(spec-reading): lowers samplerBuffer texelFetch to scalar storage-buffer load padded as (val, 0, 0, 1), GLSL 4.60 §8.9.2
            BuiltinFn::TexelFetch => {
                let &idx_expr = args.get(1)?;
                let val = b.index(arr_expr, idx_expr, elem_ty, span);
                let (zero, one) = match scalar {
                    ScalarTy::I32 => (b.const_i32(0, span), b.const_i32(1, span)),
                    ScalarTy::U32 => (b.const_u32(0, span), b.const_u32(1, span)),
                    _ => (b.const_f32(0.0, span), b.const_f32(1.0, span)),
                };
                let vec4_ty = b.stage.types.vec(scalar, VecSize::Four);
                Some((
                    HirExprKind::Compose {
                        ty: vec4_ty,
                        components: vec![val, zero, zero, one],
                    },
                    vec4_ty,
                ))
            }
            // WARN(spec-reading): lowers samplerBuffer textureSize to RuntimeArrayLength cast to i32, GLSL 4.60 §8.9.1
            BuiltinFn::TextureSize => {
                let u32_ty = b.stage.types.scalar(ScalarTy::U32);
                let i32_ty = b.stage.types.scalar(ScalarTy::I32);
                let len_u = b.expr(
                    HirExprKind::RuntimeArrayLength { array: arr_expr },
                    u32_ty,
                    span,
                );
                Some((
                    HirExprKind::Coerce {
                        expr: len_u,
                        kind: Coercion::UintToInt,
                    },
                    i32_ty,
                ))
            }
            _ => {
                self.emit_unsupported(
                    span,
                    "unsupported texture operation on texel buffer".to_owned(),
                );
                None
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_sampled_texture_builtin(
        &mut self,
        builtin: BuiltinFn,
        tex_expr: HirExprId,
        tex_ty: TypeId,
        smp_expr: Option<HirExprId>,
        smp_ty: Option<TypeId>,
        meta: SamplerMeta,
        depth_flag: DepthFlagSource,
        paged_rule: Option<PagedMapRule>,
        args: &[HirExprId],
        ret_ty: TypeId,
        span: Span,
    ) -> Option<(HirExprKind, TypeId)> {
        match builtin {
            // WARN(spec-reading): builds textureSize from ImageQuery::Size plus NumLayers for arrayed samplers and drops level for Rect/MS, GLSL 4.60 §8.9.1
            BuiltinFn::TextureSize
            | BuiltinFn::TextureSize1D
            | BuiltinFn::TextureSize2D
            | BuiltinFn::TextureSize3D
            | BuiltinFn::TextureSizeCube
            | BuiltinFn::TextureSize2DArray => {
                let level = args.get(1).copied();
                let size_u = self.image_size_u(tex_expr, meta, level, span)?;
                let size_components = meta.texture_dim().size_components();
                let size_i_ty =
                    self.scalar_or_vec_ty_checked(ScalarTy::I32, size_components, span)?;
                if !meta.arrayed {
                    return Some((
                        HirExprKind::Coerce {
                            expr: size_u,
                            kind: Coercion::UintToInt,
                        },
                        size_i_ty,
                    ));
                }
                let res = (|| -> Result<(HirExprKind, TypeId), Diagnostic> {
                    let mut b = HirBuilder::new(self.stage);
                    let size_i = b.coerce(size_u, Coercion::UintToInt, size_i_ty, span);
                    let u32_ty = b.stage.types.scalar(ScalarTy::U32);
                    let i32_ty = b.stage.types.scalar(ScalarTy::I32);
                    let layers_u = b.expr(
                        HirExprKind::ImageQuery {
                            image: tex_expr,
                            query: ImageQueryKind::NumLayers,
                        },
                        u32_ty,
                        span,
                    );
                    let layers_i = b.coerce(layers_u, Coercion::UintToInt, i32_ty, span);
                    if size_components == 1 {
                        let ivec2_ty = b.stage.types.vec(ScalarTy::I32, VecSize::Two);
                        return Ok((
                            HirExprKind::Compose {
                                ty: ivec2_ty,
                                components: vec![size_i, layers_i],
                            },
                            ivec2_ty,
                        ));
                    }
                    let sx = b.swizzle(size_i, &[0], span)?;
                    let sy = b.swizzle(size_i, &[1], span)?;
                    let ivec3_ty = b.stage.types.vec(ScalarTy::I32, VecSize::Three);
                    Ok((
                        HirExprKind::Compose {
                            ty: ivec3_ty,
                            components: vec![sx, sy, layers_i],
                        },
                        ivec3_ty,
                    ))
                })();
                return self.unwrap_or_diag(res);
            }
            // WARN(spec-reading): lowers textureQueryLevels and textureSamples to unsigned ImageQuery cast to i32, GLSL 4.60 §8.9.1
            BuiltinFn::TextureQueryLevels | BuiltinFn::TextureSamples => {
                let query = if builtin == BuiltinFn::TextureQueryLevels {
                    ImageQueryKind::NumLevels
                } else {
                    ImageQueryKind::NumSamples
                };
                let mut b = HirBuilder::new(self.stage);
                let u32_ty = b.stage.types.scalar(ScalarTy::U32);
                let i32_ty = b.stage.types.scalar(ScalarTy::I32);
                let q = b.expr(
                    HirExprKind::ImageQuery {
                        image: tex_expr,
                        query,
                    },
                    u32_ty,
                    span,
                );
                return Some((
                    HirExprKind::Coerce {
                        expr: q,
                        kind: Coercion::UintToInt,
                    },
                    i32_ty,
                ));
            }
            // WARN(spec-reading): restricts textureQueryLod to fragment shaders and emulates via dFdx/dFdy helper, GLSL 4.60 §8.9.1
            BuiltinFn::TextureQueryLod => {
                if self.stage_kind != StageKind::Fragment {
                    self.emit_unsupported(
                        span,
                        "textureQueryLod is only supported in fragment shaders".to_owned(),
                    );
                    return None;
                }
                let &coord = args.get(1)?;
                let helper = self.get_or_create_query_lod_fn(meta, tex_ty, span)?;
                let vec2_ty = self.stage.types.vec(ScalarTy::F32, VecSize::Two);
                return Some((
                    HirExprKind::Call {
                        target: CallTarget::User(helper),
                        args: vec![tex_expr, coord],
                    },
                    vec2_ty,
                ));
            }
            // WARN(spec-reading): lowers texelFetchOffset by adding offset to integer coord and defaults Rect/missing lod to 0, GLSL 4.60 §8.9.2
            BuiltinFn::TexelFetch | BuiltinFn::TexelFetchOffset => {
                let &p = args.get(1)?;
                let split_res = split_hir_image_coord(self.stage, tex_ty, p, span);
                let (mut coord, array_index) = self.unwrap_or_diag(split_res)?;
                let mut b = HirBuilder::new(self.stage);
                let (sample, level, offset) = if builtin == BuiltinFn::TexelFetchOffset {
                    if meta.dim == ImageDim::Rect {
                        (None, Some(b.const_i32(0, span)), args.get(2).copied())
                    } else {
                        (None, args.get(2).copied(), args.get(3).copied())
                    }
                } else if meta.multisampled {
                    (args.get(2).copied(), None, None)
                } else if meta.dim == ImageDim::Rect {
                    (None, Some(b.const_i32(0, span)), None)
                } else {
                    (
                        None,
                        args.get(2).copied().or_else(|| Some(b.const_i32(0, span))),
                        None,
                    )
                };
                if let Some(off) = offset {
                    let coord_ty = b.stage.exprs.get(coord).ty;
                    coord = b.bin(BinaryOp::Add, coord, off, coord_ty, span);
                }
                let load_ty = b.stage.types.vec(meta.kind.scalar(), VecSize::Four);
                return Some((
                    HirExprKind::LoadImage {
                        image: tex_expr,
                        coord,
                        array_index,
                        sample,
                        level,
                        coord_capture: None,
                    },
                    load_ty,
                ));
            }
            _ => {}
        }

        let spec = classify_sample_builtin(builtin)?;
        let &p_arg = args.get(1)?;

        // WARN(spec-reading): emulates textureGatherOffsets as 4 SampleImage gathers shifted by offsets/textureSize, GLSL 4.60 §8.9.3
        if spec.is_gather_offsets {
            let (Some(smp_expr), Some(s_ty)) = (smp_expr, smp_ty) else {
                return None;
            };
            let (coord, array_index, _) =
                self.split_sample_coord(p_arg, tex_expr, meta, false, true, None, span)?;
            let (ref_z, offsets_arg, comp_arg) = if meta.shadow {
                (args.get(2).copied(), *args.get(3)?, None)
            } else {
                (None, *args.get(2)?, args.get(3).copied())
            };
            let const_comp = match comp_arg {
                None => Some(0u8),
                Some(c) => match self.eval_const_i32(c) {
                    Some(v) if (0..=3).contains(&v) => Some(v as u8),
                    Some(v) => {
                        self.emit_error(
                            DiagCode::ComponentOverflow,
                            span,
                            format!(
                                "textureGatherOffsets component {v} is out of range (must be 0..=3)"
                            ),
                        );
                        return None;
                    }
                    None => None,
                },
            };
            let offsets_ty = self.stage.exprs.get(offsets_arg).ty;
            let helper = self.get_or_create_gather_offsets_fn(
                meta, tex_ty, s_ty, offsets_ty, const_comp, span,
            )?;
            let mut call_args = vec![tex_expr, smp_expr, coord];
            if let Some(layer) = array_index {
                call_args.push(layer);
            }
            if let Some(rz) = ref_z {
                call_args.push(rz);
            }
            call_args.push(offsets_arg);
            if const_comp.is_none()
                && let Some(c) = comp_arg
            {
                call_args.push(c);
            }
            let out_ty = if meta.shadow {
                self.stage.types.vec(ScalarTy::F32, VecSize::Four)
            } else {
                self.stage.types.vec(meta.kind.scalar(), VecSize::Four)
            };
            return Some((
                HirExprKind::Call {
                    target: CallTarget::User(helper),
                    args: call_args,
                },
                out_ty,
            ));
        }

        let is_cube_array_shadow = meta.dim == ImageDim::Cube && meta.arrayed && meta.shadow;
        let extra_compare = if (spec.is_gather && meta.shadow) || is_cube_array_shadow {
            args.get(2).copied()
        } else {
            None
        };

        let (mut coord, array_index, depth_ref) = self.split_sample_coord(
            p_arg,
            tex_expr,
            meta,
            spec.is_proj,
            spec.is_gather,
            extra_compare,
            span,
        )?;

        let (mut lod, raw_offset, gather_comp_arg) = if spec.is_gather {
            if meta.shadow {
                let off = if spec.has_offset {
                    args.get(3).copied()
                } else {
                    None
                };
                (SampleLod::Zero, off, None)
            } else if spec.has_offset {
                (SampleLod::Zero, args.get(2).copied(), args.get(3).copied())
            } else {
                (SampleLod::Zero, None, args.get(2).copied())
            }
        } else if spec.has_grad {
            let ddx = *args.get(2)?;
            let ddy = *args.get(3)?;
            let off = if spec.has_offset {
                args.get(4).copied()
            } else {
                None
            };
            if meta.shadow || depth_ref.is_some() {
                self.emit_unsupported(
                    span,
                    "explicit gradients are not supported on shadow samplers".to_owned(),
                );
                return None;
            }
            (SampleLod::Gradient { ddx, ddy }, off, None)
        } else if spec.has_lod {
            let lod_arg = *args.get(2)?;
            let off = if spec.has_offset {
                args.get(3).copied()
            } else {
                None
            };
            // WARN(spec-reading): maps constant 0.0 shadow textureLod to SampleLod::Zero and rejects non-zero/dynamic LOD, grad, and bias, GLSL 4.60 §8.9.2
            let lod = if meta.shadow || depth_ref.is_some() {
                if self.eval_const_f32(lod_arg) == Some(0.0) {
                    SampleLod::Zero
                } else {
                    self.emit_unsupported(
                        span,
                        "non-zero explicit LOD is not supported on shadow samplers".to_owned(),
                    );
                    return None;
                }
            } else {
                SampleLod::Exact(lod_arg)
            };
            (lod, off, None)
        } else if spec.has_offset {
            let off = args.get(2).copied();
            let bias = args.get(3).copied();
            let lod = match bias {
                Some(b) => SampleLod::Bias(b),
                None => SampleLod::Auto,
            };
            (lod, off, None)
        } else {
            let bias_idx = if is_cube_array_shadow { 3 } else { 2 };
            let lod = match args.get(bias_idx).copied() {
                Some(b) => SampleLod::Bias(b),
                None => SampleLod::Auto,
            };
            (lod, None, None)
        };

        // WARN(spec-reading): forces non-fragment SampleLod::Auto to SampleLod::Zero and rejects non-fragment bias, GLSL 4.60 §8.9.2
        if self.stage_kind != StageKind::Fragment {
            match lod {
                SampleLod::Auto => lod = SampleLod::Zero,
                SampleLod::Bias(_) => {
                    self.emit_unsupported(
                        span,
                        "LOD bias is not supported outside fragment shaders".to_owned(),
                    );
                    return None;
                }
                _ => {}
            }
        }
        // Naga forbids non-Auto/Zero levels on depth comparison samples.
        if depth_ref.is_some() && !matches!(lod, SampleLod::Auto | SampleLod::Zero) {
            self.emit_unsupported(
                span,
                "explicit LOD, gradient, or bias is not supported on shadow samplers".to_owned(),
            );
            return None;
        }

        // WARN(spec-reading): emulates non-gather integer texture* via LoadImage helper without sampler and rejects integer cubes, GLSL 4.60 §8.9.2
        if meta.is_integer() && !spec.is_gather {
            if meta.dim == ImageDim::Cube {
                self.emit_unsupported(
                    span,
                    "sampling integer cube textures without textureGather is not supported"
                        .to_owned(),
                );
                return None;
            }
            let mut call_args = vec![tex_expr, coord];
            if let Some(layer) = array_index {
                call_args.push(layer);
            }
            let lod_mode = if meta.dim == ImageDim::Rect {
                IntTexLodMode::Zero
            } else {
                match lod {
                    SampleLod::Zero => IntTexLodMode::Zero,
                    SampleLod::Auto => {
                        if self.stage_kind == StageKind::Fragment {
                            IntTexLodMode::Auto
                        } else {
                            IntTexLodMode::Zero
                        }
                    }
                    SampleLod::Exact(e) => {
                        call_args.push(e);
                        IntTexLodMode::Exact
                    }
                    SampleLod::Bias(b) => {
                        call_args.push(b);
                        IntTexLodMode::Bias
                    }
                    SampleLod::Gradient { ddx, ddy } => {
                        call_args.push(ddx);
                        call_args.push(ddy);
                        IntTexLodMode::Grad
                    }
                }
            };
            if let Some(off) = raw_offset {
                call_args.push(off);
            }
            let helper =
                self.get_or_create_int_tex_fn(meta, tex_ty, lod_mode, raw_offset.is_some(), span)?;
            let out_ty = self.stage.types.vec(meta.kind.scalar(), VecSize::Four);
            return Some((
                HirExprKind::Call {
                    target: CallTarget::User(helper),
                    args: call_args,
                },
                out_ty,
            ));
        }

        // WARN(spec-reading): redirects paged sampler reads to helper allowing only Auto or constant 0.0 LOD, no rule found
        if let Some(rule) = paged_rule
            && !spec.is_gather
        {
            if !self.lod_is_zero_or_auto(lod) {
                self.emit_unsupported(
                    span,
                    format!(
                        "explicit LOD, gradient, or bias is not supported on paged sampler `{}`",
                        rule.sampler_name
                    ),
                );
                return None;
            }
            if let Some(off) = raw_offset {
                coord = self.fold_offset_into_coord(tex_expr, meta, coord, off, span)?;
            }
            let vec4_ty = self.stage.types.vec(ScalarTy::F32, VecSize::Four);
            if let Some(user_helper) = self.find_user_paged_helper(&rule.helper_fn, span) {
                let (existing_fn, takes_sampler) = user_helper?;
                let mut call_args = vec![tex_expr];
                if takes_sampler && let Some(s_expr) = smp_expr {
                    call_args.push(s_expr);
                }
                call_args.push(coord);
                return Some((
                    HirExprKind::Call {
                        target: CallTarget::User(existing_fn),
                        args: call_args,
                    },
                    vec4_ty,
                ));
            }
            let helper_name = if rule.helper_fn.is_empty() {
                "__paged_read".to_owned()
            } else {
                rule.helper_fn
            };
            let helper = self.get_or_create_paged_read_fn(&helper_name, tex_ty, span)?;
            return Some((
                HirExprKind::Call {
                    target: CallTarget::User(helper),
                    args: vec![tex_expr, coord],
                },
                vec4_ty,
            ));
        }

        let (Some(smp_expr), Some(s_ty)) = (smp_expr, smp_ty) else {
            return None;
        };

        // WARN(spec-reading): redirects depth-filtered sampler2D reads to 4-tap gather helper allowing only Auto or constant 0.0 LOD, no rule found
        if !spec.is_gather && depth_ref.is_none() {
            match depth_flag {
                DepthFlagSource::GlobalRule(rule) => {
                    if !self.lod_is_zero_or_auto(lod) {
                        self.emit_unsupported(
                            span,
                            format!(
                                "explicit LOD, gradient, or bias is not supported on depth-filtered sampler `{}`",
                                rule.sampler_name
                            ),
                        );
                        return None;
                    }
                    let depth_coord = if let Some(off) = raw_offset {
                        self.fold_offset_into_coord(tex_expr, meta, coord, off, span)?
                    } else {
                        coord
                    };
                    let flag_expr = self.build_depth_flag_expr(&rule, span)?;
                    let helper = self.get_or_create_depth_read_fn(tex_ty, s_ty, span)?;
                    let vec4_ty = self.stage.types.vec(ScalarTy::F32, VecSize::Four);
                    return Some((
                        HirExprKind::Call {
                            target: CallTarget::User(helper),
                            args: vec![tex_expr, smp_expr, flag_expr, depth_coord],
                        },
                        vec4_ty,
                    ));
                }
                DepthFlagSource::Param(flag_sym) => {
                    if !self.lod_is_zero_or_auto(lod) {
                        self.emit_unsupported(
                            span,
                            "explicit LOD, gradient, or bias is not supported on depth-filtered sampler parameter"
                                .to_owned(),
                        );
                        return None;
                    }
                    let depth_coord = if let Some(off) = raw_offset {
                        self.fold_offset_into_coord(tex_expr, meta, coord, off, span)?
                    } else {
                        coord
                    };
                    let (norm_coord, norm_off) =
                        self.normalize_sample_offset(tex_expr, meta, coord, raw_offset, span)?;
                    let helper = self.get_or_create_depth_read_fn(tex_ty, s_ty, span)?;
                    let mut b = HirBuilder::new(self.stage);
                    let bool_ty = b.stage.types.scalar(ScalarTy::Bool);
                    let vec4_ty = b.stage.types.vec(ScalarTy::F32, VecSize::Four);
                    let flag_expr = b.sym(flag_sym, span);
                    let zero_f = b.const_f32(0.0, span);
                    let is_regular = b.bin(BinaryOp::Lt, flag_expr, zero_f, bool_ty, span);
                    let normal_sample = b.expr(
                        HirExprKind::SampleImage {
                            texture: tex_expr,
                            sampler: smp_expr,
                            coord: norm_coord,
                            array_index,
                            offset: norm_off,
                            lod,
                            depth_ref: None,
                            gather_component: None,
                            clamp_to_edge: false,
                        },
                        vec4_ty,
                        span,
                    );
                    let depth_call = b.call(
                        CallTarget::User(helper),
                        vec![tex_expr, smp_expr, flag_expr, depth_coord],
                        vec4_ty,
                        span,
                    );
                    return Some((
                        HirExprKind::Ternary {
                            cond: is_regular,
                            then_expr: normal_sample,
                            else_expr: depth_call,
                        },
                        vec4_ty,
                    ));
                }
                DepthFlagSource::None => {}
            }
        }

        // Fold non-constant texel offsets into coord; keep constant offsets on SampleImage.
        let (final_coord, final_offset) =
            self.normalize_sample_offset(tex_expr, meta, coord, raw_offset, span)?;

        if spec.is_gather {
            let gather_ret_ty = if meta.shadow {
                self.stage.types.vec(ScalarTy::F32, VecSize::Four)
            } else {
                self.stage.types.vec(meta.kind.scalar(), VecSize::Four)
            };
            // WARN(spec-reading): checks constant textureGather comp in 0..=3 and emulates dynamic comp via 4-way ternary defaulting to 0, GLSL 4.60 §8.9.3
            if let Some(comp_expr) = gather_comp_arg {
                if let Some(c) = self.eval_const_i32(comp_expr) {
                    if !(0..=3).contains(&c) {
                        self.emit_error(
                            DiagCode::ComponentOverflow,
                            span,
                            format!("textureGather component {c} is out of range (must be 0..=3)"),
                        );
                        return None;
                    }
                    return Some((
                        HirExprKind::SampleImage {
                            texture: tex_expr,
                            sampler: smp_expr,
                            coord: final_coord,
                            array_index,
                            offset: final_offset,
                            lod: SampleLod::Zero,
                            depth_ref,
                            gather_component: Some(c as u8),
                            clamp_to_edge: false,
                        },
                        gather_ret_ty,
                    ));
                }
                let mut b = HirBuilder::new(self.stage);
                let acc = build_dynamic_gather_ternary(
                    &mut b,
                    tex_expr,
                    smp_expr,
                    final_coord,
                    array_index,
                    final_offset,
                    depth_ref,
                    comp_expr,
                    gather_ret_ty,
                    span,
                );
                let kind = b.stage.exprs.get(acc).kind.clone();
                return Some((kind, gather_ret_ty));
            }
            return Some((
                HirExprKind::SampleImage {
                    texture: tex_expr,
                    sampler: smp_expr,
                    coord: final_coord,
                    array_index,
                    offset: final_offset,
                    lod: SampleLod::Zero,
                    depth_ref,
                    gather_component: Some(0),
                    clamp_to_edge: false,
                },
                gather_ret_ty,
            ));
        }

        if meta.shadow {
            let mut b = HirBuilder::new(self.stage);
            let f32_ty = b.stage.types.scalar(ScalarTy::F32);
            let sample_kind = HirExprKind::SampleImage {
                texture: tex_expr,
                sampler: smp_expr,
                coord: final_coord,
                array_index,
                offset: final_offset,
                lod,
                depth_ref,
                gather_component: None,
                clamp_to_edge: false,
            };
            // WARN(spec-reading): splats legacy shadow1D/shadow2D scalar comparison result to vec4(r, r, r, r), GLSL 4.60 §8.9.4
            if spec.is_legacy_shadow {
                let scalar_res = b.expr(sample_kind, f32_ty, span);
                let vec4_ty = b.stage.types.vec(ScalarTy::F32, VecSize::Four);
                return Some((
                    HirExprKind::Coerce {
                        expr: scalar_res,
                        kind: Coercion::ScalarSplat(VecSize::Four),
                    },
                    vec4_ty,
                ));
            }
            return Some((sample_kind, f32_ty));
        }

        let sample_ty = if matches!(self.stage.types.get(ret_ty), Type::Vector { .. }) {
            ret_ty
        } else {
            self.stage.types.vec(meta.kind.scalar(), VecSize::Four)
        };
        Some((
            HirExprKind::SampleImage {
                texture: tex_expr,
                sampler: smp_expr,
                coord: final_coord,
                array_index,
                offset: final_offset,
                lod,
                depth_ref: None,
                gather_component: None,
                clamp_to_edge: false,
            },
            sample_ty,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn split_sample_coord(
        &mut self,
        p: HirExprId,
        tex_expr: HirExprId,
        meta: SamplerMeta,
        is_proj: bool,
        is_gather: bool,
        extra_compare: Option<HirExprId>,
        span: Span,
    ) -> Option<(HirExprId, Option<HirExprId>, Option<HirExprId>)> {
        let spatial = meta.dim.coord_components();
        let proj_coord_ty = if is_proj {
            Some(self.scalar_or_vec_ty_checked(ScalarTy::F32, spatial, span)?)
        } else {
            None
        };
        let split_res =
            (|| -> Result<(HirExprId, Option<HirExprId>, Option<HirExprId>), Diagnostic> {
                let mut b = HirBuilder::new(self.stage);
                let round_to_i32 = |b: &mut HirBuilder<'_>, expr: HirExprId| {
                    let f32_ty = b.stage.types.scalar(ScalarTy::F32);
                    let i32_ty = b.stage.types.scalar(ScalarTy::I32);
                    let rounded = b.builtin_call(BuiltinFn::Round, vec![expr], f32_ty, span);
                    b.type_ctor(i32_ty, vec![rounded], span)
                };
                // WARN(spec-reading): divides projective coords and shadow Dref by last component q and rounds array layer with round(), GLSL 4.60 §8.9.2
                if is_proj {
                    let p_ty = b.stage.exprs.get(p).ty;
                    let p_len = match *b.stage.types.get(p_ty) {
                        Type::Vector { size, .. } => size.count() as u8,
                        _ => 4,
                    };
                    let q = b.swizzle(p, &[p_len.saturating_sub(1)], span)?;
                    let f32_ty = b.stage.types.scalar(ScalarTy::F32);
                    let coord_ty = proj_coord_ty.unwrap_or(f32_ty);
                    let raw_coord = match spatial {
                        1 => b.swizzle(p, &[0], span)?,
                        2 => b.swizzle(p, &[0, 1], span)?,
                        _ => b.swizzle(p, &[0, 1, 2], span)?,
                    };
                    let q_div = match VecSize::from_count(spatial) {
                        Some(vs) => b.coerce(q, Coercion::ScalarSplat(vs), coord_ty, span),
                        None => q,
                    };
                    let c = b.bin(BinaryOp::Div, raw_coord, q_div, coord_ty, span);
                    let dref = if meta.shadow {
                        let raw_ref = b.swizzle(p, &[2], span)?;
                        Some(b.bin(BinaryOp::Div, raw_ref, q, f32_ty, span))
                    } else {
                        None
                    };
                    Ok((c, None, dref))
                } else if is_gather {
                    let (c, layer_f) = if meta.arrayed {
                        match spatial {
                            1 => (b.swizzle(p, &[0], span)?, Some(b.swizzle(p, &[1], span)?)),
                            2 => (
                                b.swizzle(p, &[0, 1], span)?,
                                Some(b.swizzle(p, &[2], span)?),
                            ),
                            _ => (
                                b.swizzle(p, &[0, 1, 2], span)?,
                                Some(b.swizzle(p, &[3], span)?),
                            ),
                        }
                    } else {
                        (p, None)
                    };
                    let layer_i = layer_f.map(|lf| round_to_i32(&mut b, lf));
                    Ok((c, layer_i, extra_compare))
                } else {
                    Ok(match (spatial, meta.arrayed, meta.shadow) {
                        (_, false, false) => (p, None, None),
                        (1, true, false) => {
                            let c = b.swizzle(p, &[0], span)?;
                            let lf = b.swizzle(p, &[1], span)?;
                            (c, Some(round_to_i32(&mut b, lf)), None)
                        }
                        (2, true, false) => {
                            let c = b.swizzle(p, &[0, 1], span)?;
                            let lf = b.swizzle(p, &[2], span)?;
                            (c, Some(round_to_i32(&mut b, lf)), None)
                        }
                        (_, true, false) => {
                            let c = b.swizzle(p, &[0, 1, 2], span)?;
                            let lf = b.swizzle(p, &[3], span)?;
                            (c, Some(round_to_i32(&mut b, lf)), None)
                        }
                        (1, false, true) => {
                            // GLSL sampler1DShadow packs (s, unused, Dref) into vec3.
                            (
                                b.swizzle(p, &[0], span)?,
                                None,
                                Some(b.swizzle(p, &[2], span)?),
                            )
                        }
                        (2, false, true) => (
                            b.swizzle(p, &[0, 1], span)?,
                            None,
                            Some(b.swizzle(p, &[2], span)?),
                        ),
                        (_, false, true) => (
                            b.swizzle(p, &[0, 1, 2], span)?,
                            None,
                            Some(b.swizzle(p, &[3], span)?),
                        ),
                        (1, true, true) => {
                            let c = b.swizzle(p, &[0], span)?;
                            let lf = b.swizzle(p, &[1], span)?;
                            let r = b.swizzle(p, &[2], span)?;
                            (c, Some(round_to_i32(&mut b, lf)), Some(r))
                        }
                        (2, true, true) => {
                            let c = b.swizzle(p, &[0, 1], span)?;
                            let lf = b.swizzle(p, &[2], span)?;
                            let r = b.swizzle(p, &[3], span)?;
                            (c, Some(round_to_i32(&mut b, lf)), Some(r))
                        }
                        (_, true, true) => {
                            let c = b.swizzle(p, &[0, 1, 2], span)?;
                            let lf = b.swizzle(p, &[3], span)?;
                            (c, Some(round_to_i32(&mut b, lf)), extra_compare)
                        }
                    })
                }
            })();
        let (mut coord, array_index, depth_ref) = self.unwrap_or_diag(split_res)?;

        // WARN(spec-reading): lowers sampler2DRect by dividing unnormalized texel coords by textureSize(t), GLSL 4.60 §8.9.2
        if meta.dim == ImageDim::Rect {
            let size_u = self.image_size_u(tex_expr, meta, None, span)?;
            let mut b = HirBuilder::new(self.stage);
            let vec2_ty = b.stage.types.vec(ScalarTy::F32, VecSize::Two);
            let size_f = b.coerce(size_u, Coercion::UintToFloat, vec2_ty, span);
            coord = b.bin(BinaryOp::Div, coord, size_f, vec2_ty, span);
        }

        Some((coord, array_index, depth_ref))
    }

    fn normalize_sample_offset(
        &mut self,
        tex_expr: HirExprId,
        meta: SamplerMeta,
        coord: HirExprId,
        raw_offset: Option<HirExprId>,
        span: Span,
    ) -> Option<(HirExprId, Option<HirExprId>)> {
        let Some(off_expr) = raw_offset else {
            return Some((coord, None));
        };
        // WARN(spec-reading): folds compile-time constant offsets to SampleImage::offset and shifts coord by off/textureSize for dynamic offsets, GLSL 4.60 §8.9.2
        if let Some(cv) = self.eval_const_int_or_ivec(off_expr) {
            let ty = match &cv {
                ConstValue::Composite { ty, .. } => *ty,
                _ => self.stage.types.scalar(ScalarTy::I32),
            };
            let const_off = HirBuilder::new(self.stage).expr(HirExprKind::Const(cv), ty, span);
            return Some((coord, Some(const_off)));
        }
        let folded_coord = self.fold_offset_into_coord(tex_expr, meta, coord, off_expr, span)?;
        Some((folded_coord, None))
    }

    fn fold_offset_into_coord(
        &mut self,
        tex_expr: HirExprId,
        meta: SamplerMeta,
        coord: HirExprId,
        off_expr: HirExprId,
        span: Span,
    ) -> Option<HirExprId> {
        let level0 = if meta.dim == ImageDim::Rect {
            None
        } else {
            Some(HirBuilder::new(self.stage).const_i32(0, span))
        };
        let size_u = self.image_size_u(tex_expr, meta, level0, span)?;
        let mut b = HirBuilder::new(self.stage);
        let coord_ty = b.stage.exprs.get(coord).ty;
        let size_f = b.coerce(size_u, Coercion::UintToFloat, coord_ty, span);
        let off_f = b.coerce(off_expr, Coercion::IntToFloat, coord_ty, span);
        let delta = b.bin(BinaryOp::Div, off_f, size_f, coord_ty, span);
        Some(b.bin(BinaryOp::Add, coord, delta, coord_ty, span))
    }

    fn lod_is_zero_or_auto(&self, lod: SampleLod) -> bool {
        match lod {
            SampleLod::Auto | SampleLod::Zero => true,
            SampleLod::Exact(e) => self.eval_const_f32(e) == Some(0.0),
            SampleLod::Bias(_) | SampleLod::Gradient { .. } => false,
        }
    }

    fn build_depth_flag_expr(&mut self, rule: &DepthFilterRule, span: Span) -> Option<HirExprId> {
        let target = self.resolve_flag_uniform(rule, span)?;
        let (base_expr, base_ty) = {
            let mut b = HirBuilder::new(self.stage);
            match target {
                FlagUniformTarget::Direct { sym, ty } => (b.sym(sym, span), ty),
                FlagUniformTarget::BlockField {
                    block,
                    field_index,
                    field_ty,
                } => {
                    let block_expr = b.sym(block, span);
                    (b.field(block_expr, field_index, field_ty, span), field_ty)
                }
            }
        };
        match *self.stage.types.get(base_ty) {
            Type::Vector {
                scalar: ScalarTy::F32,
                size,
            } => {
                if u32::from(rule.flag_component) >= size.count() {
                    self.emit_error(
                        DiagCode::ComponentOverflow,
                        span,
                        format!(
                            "depth filter rule for `{}` references component {} of `{}` (width {})",
                            rule.sampler_name,
                            rule.flag_component,
                            rule.flag_uniform,
                            size.count()
                        ),
                    );
                    return None;
                }
                let res =
                    HirBuilder::new(self.stage).swizzle(base_expr, &[rule.flag_component], span);
                self.unwrap_or_diag(res)
            }
            Type::Scalar(ScalarTy::F32) => {
                if rule.flag_component != 0 {
                    self.emit_error(
                        DiagCode::ComponentOverflow,
                        span,
                        format!(
                            "depth filter rule for `{}` references component {} of scalar uniform `{}`",
                            rule.sampler_name, rule.flag_component, rule.flag_uniform
                        ),
                    );
                    return None;
                }
                Some(base_expr)
            }
            _ => {
                self.emit_error(
                    DiagCode::TypeMismatch,
                    span,
                    format!(
                        "depth filter flag uniform `{}` for `{}` must have float or float-vector type",
                        rule.flag_uniform, rule.sampler_name
                    ),
                );
                None
            }
        }
    }

    fn resolve_flag_uniform(
        &mut self,
        rule: &DepthFilterRule,
        span: Span,
    ) -> Option<FlagUniformTarget> {
        let uniform_name = rule.flag_uniform.as_str();
        if let Some(&cached) = self.flag_uniform_cache.get(uniform_name) {
            return Some(cached);
        }
        let mut found = None;
        for &sym_id in &self.stage.globals {
            let sym = self.stage.symbols.symbols.get(sym_id);
            if sym.name == uniform_name {
                match sym.kind {
                    SymbolKind::UniformBlockMember { block, field_index } => {
                        found = Some(FlagUniformTarget::BlockField {
                            block,
                            field_index,
                            field_ty: sym.ty,
                        });
                        break;
                    }
                    SymbolKind::UniformLoose | SymbolKind::GlobalPrivate | SymbolKind::Const(_) => {
                        found = Some(FlagUniformTarget::Direct {
                            sym: sym_id,
                            ty: sym.ty,
                        });
                        break;
                    }
                    _ => {}
                }
            }
            if matches!(sym.kind, SymbolKind::UniformBlock { .. })
                && let Type::Struct(sdef) = self.stage.types.get(sym.ty)
                && let Some((idx, field)) = sdef
                    .fields
                    .iter()
                    .enumerate()
                    .find(|(_, f)| f.name == uniform_name)
            {
                found = Some(FlagUniformTarget::BlockField {
                    block: sym_id,
                    field_index: idx as u32,
                    field_ty: field.ty,
                });
                break;
            }
        }
        if let Some(target) = found {
            self.flag_uniform_cache
                .insert(uniform_name.to_owned(), target);
            return Some(target);
        }
        self.emit_error(
            DiagCode::UndeclaredResource,
            span,
            format!(
                "depth filter rule for `{}` references undeclared flag uniform `{}`",
                rule.sampler_name, rule.flag_uniform
            ),
        );
        None
    }

    fn find_user_paged_helper(
        &mut self,
        helper_name: &str,
        span: Span,
    ) -> Option<Option<(HirFuncId, bool)>> {
        if helper_name.is_empty() {
            return None;
        }
        let mut found = None;
        for (fid, func) in self.stage.functions.iter() {
            if func.name == helper_name {
                found = Some((fid, func.params.len()));
                break;
            }
        }
        let (fid, param_count) = found?;
        if param_count != 2 && param_count != 3 {
            self.emit_error(
                DiagCode::TypeMismatch,
                span,
                format!(
                    "paged sampler helper `{helper_name}` must accept 2 or 3 parameters, found {param_count}"
                ),
            );
            return Some(None);
        }
        self.stage.functions.get_mut(fid).reachable = true;
        Some(Some((fid, param_count == 3)))
    }

    fn get_or_create_depth_read_fn(
        &mut self,
        tex_ty: TypeId,
        smp_ty: TypeId,
        span: Span,
    ) -> Option<HirFuncId> {
        if let Some(fid) = self.depth_read_fn {
            return Some(fid);
        }
        let res = (|| -> Result<HirFuncId, Diagnostic> {
            let sp = Span::SYNTHETIC;
            let mut b = HirBuilder::new(self.stage);
            let f32_ty = b.stage.types.scalar(ScalarTy::F32);
            let vec2_ty = b.stage.types.vec(ScalarTy::F32, VecSize::Two);
            let vec4_ty = b.stage.types.vec(ScalarTy::F32, VecSize::Four);
            let uvec2_ty = b.stage.types.vec(ScalarTy::U32, VecSize::Two);
            let bool_ty = b.stage.types.scalar(ScalarTy::Bool);

            let p_t = b.param("t", tex_ty, sp);
            let p_s = b.param("s", smp_ty, sp);
            let p_l = b.param("linear_flag", f32_ty, sp);
            let p_p = b.param("p", vec2_ty, sp);

            let e_t = b.sym(p_t, sp);
            let e_s = b.sym(p_s, sp);
            let e_l = b.sym(p_l, sp);
            let e_p = b.sym(p_p, sp);

            let mut body = Vec::new();

            let zero_f = b.const_f32(0.0, sp);
            let cond_nearest = b.bin(BinaryOp::Eq, e_l, zero_f, bool_ty, sp);
            let nearest_sample = b.expr(
                HirExprKind::SampleImage {
                    texture: e_t,
                    sampler: e_s,
                    coord: e_p,
                    array_index: None,
                    offset: None,
                    lod: SampleLod::Zero,
                    depth_ref: None,
                    gather_component: None,
                    clamp_to_edge: false,
                },
                vec4_ty,
                sp,
            );
            let ret_nearest = b.return_stmt(Some(nearest_sample), sp);
            body.push(b.stmt(
                HirStmtKind::If {
                    cond: cond_nearest,
                    then_body: vec![ret_nearest],
                    else_body: Vec::new(),
                },
                sp,
            ));

            let lvl0 = b.const_i32(0, sp);
            let size_u = b.expr(
                HirExprKind::ImageQuery {
                    image: e_t,
                    query: ImageQueryKind::Size { level: Some(lvl0) },
                },
                uvec2_ty,
                sp,
            );
            let size_init = b.coerce(size_u, Coercion::UintToFloat, vec2_ty, sp);
            let s_size = b.decl_local(&mut body, "size", vec2_ty, size_init, sp);
            let e_size = b.sym(s_size, sp);

            let p_mul_size = b.bin(BinaryOp::Mul, e_p, e_size, vec2_ty, sp);
            let half2 = b.const_vec_f32(&[0.5, 0.5], sp)?;
            let x_init = b.bin(BinaryOp::Sub, p_mul_size, half2, vec2_ty, sp);
            let s_x = b.decl_local(&mut body, "x", vec2_ty, x_init, sp);
            let e_x = b.sym(s_x, sp);

            let i_init = b.builtin_call(BuiltinFn::Floor, vec![e_x], vec2_ty, sp);
            let s_i = b.decl_local(&mut body, "i", vec2_ty, i_init, sp);
            let e_i = b.sym(s_i, sp);

            let frac_x = b.bin(BinaryOp::Sub, e_x, e_i, vec2_ty, sp);
            let c256_2 = b.const_vec_f32(&[256.0, 256.0], sp)?;
            let scaled = b.bin(BinaryOp::Mul, frac_x, c256_2, vec2_ty, sp);
            let half2_b = b.const_vec_f32(&[0.5, 0.5], sp)?;
            let biased = b.bin(BinaryOp::Add, scaled, half2_b, vec2_ty, sp);
            let f_init = b.builtin_call(BuiltinFn::Floor, vec![biased], vec2_ty, sp);
            let s_f = b.decl_local(&mut body, "f", vec2_ty, f_init, sp);
            let e_f = b.sym(s_f, sp);

            let fx = b.swizzle(e_f, &[0], sp)?;
            let fy = b.swizzle(e_f, &[1], sp)?;
            let fx_fy = b.bin(BinaryOp::Mul, fx, fy, f32_ty, sp);
            let c256 = b.const_f32(256.0, sp);
            let fx_fy_div = b.bin(BinaryOp::Div, fx_fy, c256, f32_ty, sp);
            let half = b.const_f32(0.5, sp);
            let f11_arg = b.bin(BinaryOp::Add, fx_fy_div, half, f32_ty, sp);
            let f11_init = b.builtin_call(BuiltinFn::Floor, vec![f11_arg], f32_ty, sp);
            let s_f11 = b.decl_local(&mut body, "f11", f32_ty, f11_init, sp);
            let e_f11 = b.sym(s_f11, sp);

            let one2 = b.const_vec_f32(&[1.0, 1.0], sp)?;
            let i_plus_1 = b.bin(BinaryOp::Add, e_i, one2, vec2_ty, sp);
            let gather_uv = b.bin(BinaryOp::Div, i_plus_1, e_size, vec2_ty, sp);
            let g_init = b.expr(
                HirExprKind::SampleImage {
                    texture: e_t,
                    sampler: e_s,
                    coord: gather_uv,
                    array_index: None,
                    offset: None,
                    lod: SampleLod::Zero,
                    depth_ref: None,
                    gather_component: Some(0),
                    clamp_to_edge: false,
                },
                vec4_ty,
                sp,
            );
            let s_g = b.decl_local(&mut body, "g", vec4_ty, g_init, sp);
            let e_g = b.sym(s_g, sp);

            let gx = b.swizzle(e_g, &[0], sp)?;
            let gy = b.swizzle(e_g, &[1], sp)?;
            let gz = b.swizzle(e_g, &[2], sp)?;
            let gw = b.swizzle(e_g, &[3], sp)?;

            let gz_gw = b.bin(BinaryOp::Sub, gz, gw, f32_ty, sp);
            let fx_sub_f11 = b.bin(BinaryOp::Sub, fx, e_f11, f32_ty, sp);
            let t0 = b.bin(BinaryOp::Mul, gz_gw, fx_sub_f11, f32_ty, sp);

            let gx_gw = b.bin(BinaryOp::Sub, gx, gw, f32_ty, sp);
            let fy_sub_f11 = b.bin(BinaryOp::Sub, fy, e_f11, f32_ty, sp);
            let t1 = b.bin(BinaryOp::Mul, gx_gw, fy_sub_f11, f32_ty, sp);

            let gy_gw = b.bin(BinaryOp::Sub, gy, gw, f32_ty, sp);
            let t2 = b.bin(BinaryOp::Mul, gy_gw, e_f11, f32_ty, sp);

            let t01 = b.bin(BinaryOp::Add, t0, t1, f32_ty, sp);
            let d_val = b.bin(BinaryOp::Add, t01, t2, f32_ty, sp);
            let c256_b = b.const_f32(256.0, sp);
            let d_div = b.bin(BinaryOp::Div, d_val, c256_b, f32_ty, sp);
            let depth_res = b.bin(BinaryOp::Add, gw, d_div, f32_ty, sp);

            let z0 = b.const_f32(0.0, sp);
            let z1 = b.const_f32(0.0, sp);
            let a1 = b.const_f32(1.0, sp);
            let out_vec = b.compose(vec4_ty, vec![depth_res, z0, z1, a1], sp);
            body.push(b.return_stmt(Some(out_vec), sp));

            b.register_fn(
                "__depth_read",
                vec![
                    (p_t, ParamDir::In),
                    (p_s, ParamDir::In),
                    (p_l, ParamDir::In),
                    (p_p, ParamDir::In),
                ],
                vec4_ty,
                body,
                false,
                span,
            )
        })();
        let fid = self.unwrap_or_diag(res)?;
        self.depth_read_fn = Some(fid);
        Some(fid)
    }

    fn get_or_create_paged_read_fn(
        &mut self,
        helper_name: &str,
        tex_ty: TypeId,
        span: Span,
    ) -> Option<HirFuncId> {
        let key = helper_name.to_owned();
        let lookup = HirBuilder::new(self.stage).lookup_helper(
            &self.paged_read_fns,
            &key,
            helper_name,
            span,
        );
        if let Some(fid) = self.unwrap_or_diag(lookup)? {
            return Some(fid);
        }
        let spec_res = (|| -> Result<HelperFnBody, Diagnostic> {
            let sp = Span::SYNTHETIC;
            let mut b = HirBuilder::new(self.stage);
            let i32_ty = b.stage.types.scalar(ScalarTy::I32);
            let bool_ty = b.stage.types.scalar(ScalarTy::Bool);
            let vec2_ty = b.stage.types.vec(ScalarTy::F32, VecSize::Two);
            let vec4_ty = b.stage.types.vec(ScalarTy::F32, VecSize::Four);
            let ivec2_ty = b.stage.types.vec(ScalarTy::I32, VecSize::Two);
            let ivec4_ty = b.stage.types.vec(ScalarTy::I32, VecSize::Four);
            let uvec2_ty = b.stage.types.vec(ScalarTy::U32, VecSize::Two);

            let p_t = b.param("t", tex_ty, sp);
            let p_p = b.param("p", vec2_ty, sp);
            let e_t = b.sym(p_t, sp);
            let e_p = b.sym(p_p, sp);
            let mut body = Vec::new();

            let lvl0 = b.const_i32(0, sp);
            let size_u = b.expr(
                HirExprKind::ImageQuery {
                    image: e_t,
                    query: ImageQueryKind::Size { level: Some(lvl0) },
                },
                uvec2_ty,
                sp,
            );
            let wx_u = b.swizzle(size_u, &[0], sp)?;
            let w_init = b.coerce(wx_u, Coercion::UintToInt, i32_ty, sp);
            let s_w = b.decl_local(&mut body, "w", i32_ty, w_init, sp);
            let e_w = b.sym(s_w, sp);

            let c16 = b.const_i32(16, sp);
            let w_lt_16 = b.bin(BinaryOp::Lt, e_w, c16, bool_ty, sp);
            let zero_i2 = b.const_vec_i32(&[0, 0], sp)?;
            let fallback_load = b.expr(
                HirExprKind::LoadImage {
                    image: e_t,
                    coord: zero_i2,
                    array_index: None,
                    sample: None,
                    level: Some(lvl0),
                    coord_capture: None,
                },
                vec4_ty,
                sp,
            );
            let ret_fb = b.return_stmt(Some(fallback_load), sp);
            body.push(b.stmt(
                HirStmtKind::If {
                    cond: w_lt_16,
                    then_body: vec![ret_fb],
                    else_body: Vec::new(),
                },
                sp,
            ));

            let zero_i2_b = b.const_vec_i32(&[0, 0], sp)?;
            let header_raw = b.expr(
                HirExprKind::LoadImage {
                    image: e_t,
                    coord: zero_i2_b,
                    array_index: None,
                    sample: None,
                    level: Some(lvl0),
                    coord_capture: None,
                },
                vec4_ty,
                sp,
            );
            let c255_4 = b.const_vec_f32(&[255.0, 255.0, 255.0, 255.0], sp)?;
            let header_scaled = b.bin(BinaryOp::Mul, header_raw, c255_4, vec4_ty, sp);
            let header_round = b.builtin_call(BuiltinFn::Round, vec![header_scaled], vec4_ty, sp);
            let h_init = b.type_ctor(ivec4_ty, vec![header_round], sp);
            let s_h = b.decl_local(&mut body, "h", ivec4_ty, h_init, sp);
            let e_h = b.sym(s_h, sp);

            let hx = b.swizzle(e_h, &[0], sp)?;
            let hy = b.swizzle(e_h, &[1], sp)?;
            let hz = b.swizzle(e_h, &[2], sp)?;
            let hw = b.swizzle(e_h, &[3], sp)?;
            let sh8 = b.const_u32(8, sp);
            let hy_sh = b.bin(BinaryOp::Shl, hy, sh8, i32_ty, sp);
            let size_x = b.bin(BinaryOp::BitOr, hx, hy_sh, i32_ty, sp);
            let hw_sh = b.bin(BinaryOp::Shl, hw, sh8, i32_ty, sp);
            let size_y = b.bin(BinaryOp::BitOr, hz, hw_sh, i32_ty, sp);
            let raw_size = b.compose(ivec2_ty, vec![size_x, size_y], sp);
            let one_i2 = b.const_vec_i32(&[1, 1], sp)?;
            let size_init = b.builtin_call(BuiltinFn::Max, vec![raw_size, one_i2], ivec2_ty, sp);
            let s_size = b.decl_local(&mut body, "size", ivec2_ty, size_init, sp);
            let e_size = b.sym(s_size, sp);

            let size_f = b.coerce(e_size, Coercion::IntToFloat, vec2_ty, sp);
            let p_scaled = b.bin(BinaryOp::Mul, e_p, size_f, vec2_ty, sp);
            let p_floor = b.builtin_call(BuiltinFn::Floor, vec![p_scaled], vec2_ty, sp);
            let p_int = b.type_ctor(ivec2_ty, vec![p_floor], sp);
            let size_m1 = b.bin(BinaryOp::Sub, e_size, one_i2, ivec2_ty, sp);
            let texel_init = b.builtin_call(
                BuiltinFn::Clamp,
                vec![p_int, zero_i2, size_m1],
                ivec2_ty,
                sp,
            );
            let s_texel = b.decl_local(&mut body, "texel", ivec2_ty, texel_init, sp);
            let e_texel = b.sym(s_texel, sp);

            let c15_2 = b.const_vec_i32(&[15, 15], sp)?;
            let size_p15 = b.bin(BinaryOp::Add, e_size, c15_2, ivec2_ty, sp);
            let sh4_2 = b.const_vec_u32(&[4, 4], sp)?;
            let pages_init = b.bin(BinaryOp::Shr, size_p15, sh4_2, ivec2_ty, sp);
            let s_pages = b.decl_local(&mut body, "pages", ivec2_ty, pages_init, sp);
            let e_pages = b.sym(s_pages, sp);

            let tx = b.swizzle(e_texel, &[0], sp)?;
            let ty_c = b.swizzle(e_texel, &[1], sp)?;
            let px_c = b.swizzle(e_pages, &[0], sp)?;
            let py_c = b.swizzle(e_pages, &[1], sp)?;
            let sh4 = b.const_u32(4, sp);
            let ty_page = b.bin(BinaryOp::Shr, ty_c, sh4, i32_ty, sp);
            let tx_page = b.bin(BinaryOp::Shr, tx, sh4, i32_ty, sp);
            let row_off = b.bin(BinaryOp::Mul, ty_page, px_c, i32_ty, sp);
            let c2 = b.const_i32(2, sp);
            let c2_plus_row = b.bin(BinaryOp::Add, c2, row_off, i32_ty, sp);
            let entry_init = b.bin(BinaryOp::Add, c2_plus_row, tx_page, i32_ty, sp);
            let s_entry = b.decl_local(&mut body, "entry", i32_ty, entry_init, sp);
            let e_entry = b.sym(s_entry, sp);

            let ent_x = b.bin(BinaryOp::Mod, e_entry, e_w, i32_ty, sp);
            let ent_y = b.bin(BinaryOp::Div, e_entry, e_w, i32_ty, sp);
            let ent_coord = b.compose(ivec2_ty, vec![ent_x, ent_y], sp);
            let ent_raw = b.expr(
                HirExprKind::LoadImage {
                    image: e_t,
                    coord: ent_coord,
                    array_index: None,
                    sample: None,
                    level: Some(lvl0),
                    coord_capture: None,
                },
                vec4_ty,
                sp,
            );
            let ent_scaled = b.bin(BinaryOp::Mul, ent_raw, c255_4, vec4_ty, sp);
            let ent_round = b.builtin_call(BuiltinFn::Round, vec![ent_scaled], vec4_ty, sp);
            let e_init = b.type_ctor(ivec4_ty, vec![ent_round], sp);
            let s_e = b.decl_local(&mut body, "e", ivec4_ty, e_init, sp);
            let e_e = b.sym(s_e, sp);

            let ex = b.swizzle(e_e, &[0], sp)?;
            let ey = b.swizzle(e_e, &[1], sp)?;
            let ez = b.swizzle(e_e, &[2], sp)?;
            let sh16 = b.const_u32(16, sp);
            let ey_sh = b.bin(BinaryOp::Shl, ey, sh8, i32_ty, sp);
            let ez_sh = b.bin(BinaryOp::Shl, ez, sh16, i32_ty, sp);
            let ex_ey = b.bin(BinaryOp::BitOr, ex, ey_sh, i32_ty, sp);
            let k_init = b.bin(BinaryOp::BitOr, ex_ey, ez_sh, i32_ty, sp);
            let s_k = b.decl_local(&mut body, "k", i32_ty, k_init, sp);
            let e_k = b.sym(s_k, sp);

            let zero_i = b.const_i32(0, sp);
            let k_eq_0 = b.bin(BinaryOp::Eq, e_k, zero_i, bool_ty, sp);
            let def_coord = b.const_vec_i32(&[1, 0], sp)?;
            let def_load = b.expr(
                HirExprKind::LoadImage {
                    image: e_t,
                    coord: def_coord,
                    array_index: None,
                    sample: None,
                    level: Some(lvl0),
                    coord_capture: None,
                },
                vec4_ty,
                sp,
            );
            let ret_def = b.return_stmt(Some(def_load), sp);
            body.push(b.stmt(
                HirStmtKind::If {
                    cond: k_eq_0,
                    then_body: vec![ret_def],
                    else_body: Vec::new(),
                },
                sp,
            ));

            let pages_total = b.bin(BinaryOp::Mul, px_c, py_c, i32_ty, sp);
            let tbl_cnt = b.bin(BinaryOp::Add, c2, pages_total, i32_ty, sp);
            let c1 = b.const_i32(1, sp);
            let w_m1 = b.bin(BinaryOp::Sub, e_w, c1, i32_ty, sp);
            let num = b.bin(BinaryOp::Add, tbl_cnt, w_m1, i32_ty, sp);
            let raw_rows = b.bin(BinaryOp::Div, num, e_w, i32_ty, sp);
            let c15 = b.const_i32(15, sp);
            let rows_p15 = b.bin(BinaryOp::Add, raw_rows, c15, i32_ty, sp);
            let mask_n16 = b.const_i32(!15, sp);
            let rows_init = b.bin(BinaryOp::BitAnd, rows_p15, mask_n16, i32_ty, sp);
            let s_rows = b.decl_local(&mut body, "rows", i32_ty, rows_init, sp);
            let e_rows = b.sym(s_rows, sp);

            let per_row_init = b.bin(BinaryOp::Shr, e_w, sh4, i32_ty, sp);
            let s_per_row = b.decl_local(&mut body, "perRow", i32_ty, per_row_init, sp);
            let e_per_row = b.sym(s_per_row, sp);

            let km1 = b.bin(BinaryOp::Sub, e_k, c1, i32_ty, sp);
            let pool_x = b.bin(BinaryOp::Mod, km1, e_per_row, i32_ty, sp);
            let pool_y = b.bin(BinaryOp::Div, km1, e_per_row, i32_ty, sp);
            let pool_coord = b.compose(ivec2_ty, vec![pool_x, pool_y], sp);
            let c16_2 = b.const_vec_i32(&[16, 16], sp)?;
            let pool_px = b.bin(BinaryOp::Mul, pool_coord, c16_2, ivec2_ty, sp);
            let row_vec = b.compose(ivec2_ty, vec![zero_i, e_rows], sp);
            let sub_texel = b.bin(BinaryOp::BitAnd, e_texel, c15_2, ivec2_ty, sp);
            let pool_plus_rows = b.bin(BinaryOp::Add, pool_px, row_vec, ivec2_ty, sp);
            let at_coord = b.bin(BinaryOp::Add, pool_plus_rows, sub_texel, ivec2_ty, sp);
            let final_load = b.expr(
                HirExprKind::LoadImage {
                    image: e_t,
                    coord: at_coord,
                    array_index: None,
                    sample: None,
                    level: Some(lvl0),
                    coord_capture: None,
                },
                vec4_ty,
                sp,
            );
            body.push(b.return_stmt(Some(final_load), sp));

            Ok(HelperFnBody {
                params: vec![(p_t, ParamDir::In), (p_p, ParamDir::In)],
                ret_ty: vec4_ty,
                body,
                writes_storage: false,
            })
        })();
        let spec = self.unwrap_or_diag(spec_res)?;
        let res = HirBuilder::new(self.stage).insert_helper_fn(
            &mut self.paged_read_fns,
            key,
            helper_name,
            spec,
            span,
        );
        self.unwrap_or_diag(res)
    }

    fn get_or_create_int_tex_fn(
        &mut self,
        meta: SamplerMeta,
        tex_ty: TypeId,
        lod_mode: IntTexLodMode,
        has_offset: bool,
        span: Span,
    ) -> Option<HirFuncId> {
        let key = IntTexKey {
            dim: meta.texture_dim(),
            arrayed: meta.arrayed,
            kind: meta.kind,
            lod_mode,
            has_offset,
        };
        let comps = meta.dim.coord_components();
        let prefix = match meta.kind {
            SampledKind::Sint => "i",
            SampledKind::Uint => "u",
            SampledKind::Float => "f",
        };
        let arr_tag = if meta.arrayed { "_arr" } else { "" };
        let lod_tag = match lod_mode {
            IntTexLodMode::Zero => "",
            IntTexLodMode::Auto => "_auto",
            IntTexLodMode::Exact => "_lod",
            IntTexLodMode::Bias => "_bias",
            IntTexLodMode::Grad => "_grad",
        };
        let off_tag = if has_offset { "_off" } else { "" };
        let fn_name = format!("__int_tex_{prefix}{comps}d{arr_tag}{lod_tag}{off_tag}");

        let lookup =
            HirBuilder::new(self.stage).lookup_helper(&self.int_tex_fns, &key, &fn_name, span);
        if let Some(fid) = self.unwrap_or_diag(lookup)? {
            return Some(fid);
        }

        let query_fn = if matches!(lod_mode, IntTexLodMode::Auto | IntTexLodMode::Bias) {
            Some(self.get_or_create_query_lod_fn(meta, tex_ty, span)?)
        } else {
            None
        };
        let fcoord_ty = self.scalar_or_vec_ty_checked(ScalarTy::F32, comps, span)?;
        let icoord_ty = self.scalar_or_vec_ty_checked(ScalarTy::I32, comps, span)?;
        let ucoord_ty = self.scalar_or_vec_ty_checked(ScalarTy::U32, comps, span)?;

        let spec_res = (|| -> Result<HelperFnBody, Diagnostic> {
            let sp = Span::SYNTHETIC;
            let mut b = HirBuilder::new(self.stage);
            let f32_ty = b.stage.types.scalar(ScalarTy::F32);
            let i32_ty = b.stage.types.scalar(ScalarTy::I32);
            let u32_ty = b.stage.types.scalar(ScalarTy::U32);
            let vec2_ty = b.stage.types.vec(ScalarTy::F32, VecSize::Two);
            let ret_ty = b.stage.types.vec(meta.kind.scalar(), VecSize::Four);

            let p_t = b.param("t", tex_ty, sp);
            let p_p = b.param("p", fcoord_ty, sp);
            let mut param_list = vec![(p_t, ParamDir::In), (p_p, ParamDir::In)];
            let p_layer = if meta.arrayed {
                let sym = b.param("layer", i32_ty, sp);
                param_list.push((sym, ParamDir::In));
                Some(sym)
            } else {
                None
            };
            let p_lod = if matches!(lod_mode, IntTexLodMode::Exact | IntTexLodMode::Bias) {
                let pname = if lod_mode == IntTexLodMode::Bias {
                    "bias"
                } else {
                    "lod"
                };
                let sym = b.param(pname, f32_ty, sp);
                param_list.push((sym, ParamDir::In));
                Some(sym)
            } else {
                None
            };
            let p_grad = if lod_mode == IntTexLodMode::Grad {
                let s_dx = b.param("ddx", fcoord_ty, sp);
                let s_dy = b.param("ddy", fcoord_ty, sp);
                param_list.push((s_dx, ParamDir::In));
                param_list.push((s_dy, ParamDir::In));
                Some((s_dx, s_dy))
            } else {
                None
            };
            let p_off = if has_offset {
                let sym = b.param("off", icoord_ty, sp);
                param_list.push((sym, ParamDir::In));
                Some(sym)
            } else {
                None
            };

            let e_t = b.sym(p_t, sp);
            let e_p = b.sym(p_p, sp);
            let mut body = Vec::new();

            let lod_f_opt = match (lod_mode, query_fn) {
                (IntTexLodMode::Zero, _) => None,
                (IntTexLodMode::Exact, _) => p_lod.map(|sym| b.sym(sym, sp)),
                (IntTexLodMode::Auto, Some(q_fn)) => {
                    let q_call = b.call(CallTarget::User(q_fn), vec![e_t, e_p], vec2_ty, sp);
                    Some(b.swizzle(q_call, &[1], sp)?)
                }
                (IntTexLodMode::Bias, Some(q_fn)) => {
                    let q_call = b.call(CallTarget::User(q_fn), vec![e_t, e_p], vec2_ty, sp);
                    let base_lod = b.swizzle(q_call, &[1], sp)?;
                    p_lod.map(|sym| {
                        let e_bias = b.sym(sym, sp);
                        b.bin(BinaryOp::Add, base_lod, e_bias, f32_ty, sp)
                    })
                }
                (IntTexLodMode::Auto | IntTexLodMode::Bias, None) => None,
                (IntTexLodMode::Grad, _) => p_grad.map(|(s_dx, s_dy)| {
                    let lvl0 = b.const_i32(0, sp);
                    let base_size_u = b.expr(
                        HirExprKind::ImageQuery {
                            image: e_t,
                            query: ImageQueryKind::Size { level: Some(lvl0) },
                        },
                        ucoord_ty,
                        sp,
                    );
                    let base_size_f = b.coerce(base_size_u, Coercion::UintToFloat, fcoord_ty, sp);
                    let e_ddx = b.sym(s_dx, sp);
                    let e_ddy = b.sym(s_dy, sp);
                    let gx = b.bin(BinaryOp::Mul, e_ddx, base_size_f, fcoord_ty, sp);
                    let gy = b.bin(BinaryOp::Mul, e_ddy, base_size_f, fcoord_ty, sp);
                    let s_gx = b.decl_local(&mut body, "gx", fcoord_ty, gx, sp);
                    let s_gy = b.decl_local(&mut body, "gy", fcoord_ty, gy, sp);
                    let e_gx = b.sym(s_gx, sp);
                    let e_gy = b.sym(s_gy, sp);
                    build_grad_lod_expr(&mut b, e_gx, e_gy, comps, sp)
                }),
            };

            let level_expr = if let Some(lod_f) = lod_f_opt {
                let levels_u = b.expr(
                    HirExprKind::ImageQuery {
                        image: e_t,
                        query: ImageQueryKind::NumLevels,
                    },
                    u32_ty,
                    sp,
                );
                let levels_i = b.coerce(levels_u, Coercion::UintToInt, i32_ty, sp);
                let c1_i = b.const_i32(1, sp);
                let c0_i = b.const_i32(0, sp);
                let levels_m1 = b.bin(BinaryOp::Sub, levels_i, c1_i, i32_ty, sp);
                let max_lod_i = b.builtin_call(BuiltinFn::Max, vec![levels_m1, c0_i], i32_ty, sp);
                let max_lod_f = b.coerce(max_lod_i, Coercion::IntToFloat, f32_ty, sp);
                let c0_f = b.const_f32(0.0, sp);
                let c05_f = b.const_f32(0.5, sp);
                let c1_f = b.const_f32(1.0, sp);
                // WARN(spec-reading): computes integer texture mip via OpenGL ceil(clamp(lod, 0, max_lod) + 0.5) - 1 and clamps texels to edge, GLSL 4.60 §8.9.2
                let clamped_f =
                    b.builtin_call(BuiltinFn::Clamp, vec![lod_f, c0_f, max_lod_f], f32_ty, sp);
                let shifted = b.bin(BinaryOp::Add, clamped_f, c05_f, f32_ty, sp);
                let ceiled = b.builtin_call(BuiltinFn::Ceil, vec![shifted], f32_ty, sp);
                let rounded_f = b.bin(BinaryOp::Sub, ceiled, c1_f, f32_ty, sp);
                let lod_i = b.type_ctor(i32_ty, vec![rounded_f], sp);
                let clamped =
                    b.builtin_call(BuiltinFn::Clamp, vec![lod_i, c0_i, max_lod_i], i32_ty, sp);
                let s_lvl = b.decl_local(&mut body, "lvl", i32_ty, clamped, sp);
                b.sym(s_lvl, sp)
            } else {
                b.const_i32(0, sp)
            };

            let size_u = b.expr(
                HirExprKind::ImageQuery {
                    image: e_t,
                    query: ImageQueryKind::Size {
                        level: Some(level_expr),
                    },
                },
                ucoord_ty,
                sp,
            );
            let size_i_init = b.coerce(size_u, Coercion::UintToInt, icoord_ty, sp);
            let s_size = b.decl_local(&mut body, "size", icoord_ty, size_i_init, sp);
            let e_size = b.sym(s_size, sp);

            let size_f = b.coerce(e_size, Coercion::IntToFloat, fcoord_ty, sp);
            let scaled = b.bin(BinaryOp::Mul, e_p, size_f, fcoord_ty, sp);
            let floored = b.builtin_call(BuiltinFn::Floor, vec![scaled], fcoord_ty, sp);
            let mut texel = b.type_ctor(icoord_ty, vec![floored], sp);
            if let Some(off_sym) = p_off {
                let e_off = b.sym(off_sym, sp);
                texel = b.bin(BinaryOp::Add, texel, e_off, icoord_ty, sp);
            }
            let zeros = vec![0i32; comps as usize];
            let ones = vec![1i32; comps as usize];
            let zero_v = b.const_vec_i32(&zeros, sp)?;
            let one_v = b.const_vec_i32(&ones, sp)?;
            let max_c = b.bin(BinaryOp::Sub, e_size, one_v, icoord_ty, sp);
            let clamped_coord =
                b.builtin_call(BuiltinFn::Clamp, vec![texel, zero_v, max_c], icoord_ty, sp);

            let array_index = p_layer.map(|sym| b.sym(sym, sp));
            let load = b.expr(
                HirExprKind::LoadImage {
                    image: e_t,
                    coord: clamped_coord,
                    array_index,
                    sample: None,
                    level: Some(level_expr),
                    coord_capture: None,
                },
                ret_ty,
                sp,
            );
            body.push(b.return_stmt(Some(load), sp));

            Ok(HelperFnBody {
                params: param_list,
                ret_ty,
                body,
                writes_storage: false,
            })
        })();
        let spec = self.unwrap_or_diag(spec_res)?;
        let res = HirBuilder::new(self.stage).insert_helper_fn(
            &mut self.int_tex_fns,
            key,
            fn_name,
            spec,
            span,
        );
        self.unwrap_or_diag(res)
    }

    fn get_or_create_gather_offsets_fn(
        &mut self,
        meta: SamplerMeta,
        tex_ty: TypeId,
        smp_ty: TypeId,
        offsets_ty: TypeId,
        const_comp: Option<u8>,
        span: Span,
    ) -> Option<HirFuncId> {
        let key = GatherOffsetsKey {
            dim: meta.texture_dim(),
            arrayed: meta.arrayed,
            shadow: meta.shadow,
            kind: meta.kind,
            offsets_ty,
            const_comp,
        };
        let kind_tag = match meta.kind {
            SampledKind::Float => "f",
            SampledKind::Sint => "i",
            SampledKind::Uint => "u",
        };
        let sh_tag = if meta.shadow { "_sh" } else { "" };
        let arr_tag = if meta.arrayed { "_arr" } else { "" };
        let c_tag = match const_comp {
            Some(c) => format!("_c{c}"),
            None => "_dyn".to_owned(),
        };
        let fn_name = format!("__gather_offsets_{kind_tag}{sh_tag}{arr_tag}{c_tag}");

        let lookup = HirBuilder::new(self.stage).lookup_helper(
            &self.gather_offsets_fns,
            &key,
            &fn_name,
            span,
        );
        if let Some(fid) = self.unwrap_or_diag(lookup)? {
            return Some(fid);
        }

        let spec_res = (|| -> Result<HelperFnBody, Diagnostic> {
            let sp = Span::SYNTHETIC;
            let mut b = HirBuilder::new(self.stage);
            let f32_ty = b.stage.types.scalar(ScalarTy::F32);
            let i32_ty = b.stage.types.scalar(ScalarTy::I32);
            let vec2_ty = b.stage.types.vec(ScalarTy::F32, VecSize::Two);
            let ivec2_ty = b.stage.types.vec(ScalarTy::I32, VecSize::Two);
            let uvec2_ty = b.stage.types.vec(ScalarTy::U32, VecSize::Two);
            let ret_scalar = if meta.shadow {
                ScalarTy::F32
            } else {
                meta.kind.scalar()
            };
            let ret_ty = b.stage.types.vec(ret_scalar, VecSize::Four);

            let p_t = b.param("t", tex_ty, sp);
            let p_s = b.param("s", smp_ty, sp);
            let p_p = b.param("p", vec2_ty, sp);
            let mut param_list = vec![
                (p_t, ParamDir::In),
                (p_s, ParamDir::In),
                (p_p, ParamDir::In),
            ];
            let p_layer = if meta.arrayed {
                let sym = b.param("layer", i32_ty, sp);
                param_list.push((sym, ParamDir::In));
                Some(sym)
            } else {
                None
            };
            let p_ref = if meta.shadow {
                let sym = b.param("ref_z", f32_ty, sp);
                param_list.push((sym, ParamDir::In));
                Some(sym)
            } else {
                None
            };
            let p_offs = b.param("offsets", offsets_ty, sp);
            param_list.push((p_offs, ParamDir::In));
            let p_comp = if const_comp.is_none() && !meta.shadow {
                let sym = b.param("comp", i32_ty, sp);
                param_list.push((sym, ParamDir::In));
                Some(sym)
            } else {
                None
            };

            let e_t = b.sym(p_t, sp);
            let e_s = b.sym(p_s, sp);
            let e_p = b.sym(p_p, sp);
            let e_offs = b.sym(p_offs, sp);
            let e_layer = p_layer.map(|sym| b.sym(sym, sp));
            let e_ref = p_ref.map(|sym| b.sym(sym, sp));
            let e_comp = p_comp.map(|sym| b.sym(sym, sp));
            let mut body = Vec::new();

            let lvl0 = b.const_i32(0, sp);
            let size_u = b.expr(
                HirExprKind::ImageQuery {
                    image: e_t,
                    query: ImageQueryKind::Size { level: Some(lvl0) },
                },
                uvec2_ty,
                sp,
            );
            let size_f = b.coerce(size_u, Coercion::UintToFloat, vec2_ty, sp);
            let one2 = b.const_vec_f32(&[1.0, 1.0], sp)?;
            let px_init = b.bin(BinaryOp::Div, one2, size_f, vec2_ty, sp);
            let s_px = b.decl_local(&mut body, "px", vec2_ty, px_init, sp);
            let e_px = b.sym(s_px, sp);

            let mut taps = Vec::with_capacity(4);
            for i in 0..4u8 {
                let idx = b.const_i32(i32::from(i), sp);
                let off_i = b.index(e_offs, idx, ivec2_ty, sp);
                let off_f = b.coerce(off_i, Coercion::IntToFloat, vec2_ty, sp);
                let delta = b.bin(BinaryOp::Mul, off_f, e_px, vec2_ty, sp);
                let uv_i = b.bin(BinaryOp::Add, e_p, delta, vec2_ty, sp);
                let gather_vec = if let Some(c) = const_comp {
                    b.expr(
                        HirExprKind::SampleImage {
                            texture: e_t,
                            sampler: e_s,
                            coord: uv_i,
                            array_index: e_layer,
                            offset: None,
                            lod: SampleLod::Zero,
                            depth_ref: e_ref,
                            gather_component: Some(c),
                            clamp_to_edge: false,
                        },
                        ret_ty,
                        sp,
                    )
                } else if let Some(comp_expr) = e_comp {
                    build_dynamic_gather_ternary(
                        &mut b, e_t, e_s, uv_i, e_layer, None, None, comp_expr, ret_ty, sp,
                    )
                } else {
                    b.expr(
                        HirExprKind::SampleImage {
                            texture: e_t,
                            sampler: e_s,
                            coord: uv_i,
                            array_index: e_layer,
                            offset: None,
                            lod: SampleLod::Zero,
                            depth_ref: e_ref,
                            gather_component: Some(0),
                            clamp_to_edge: false,
                        },
                        ret_ty,
                        sp,
                    )
                };
                taps.push(b.swizzle(gather_vec, &[i], sp)?);
            }
            let composed = b.compose(ret_ty, taps, sp);
            body.push(b.return_stmt(Some(composed), sp));

            Ok(HelperFnBody {
                params: param_list,
                ret_ty,
                body,
                writes_storage: false,
            })
        })();
        let spec = self.unwrap_or_diag(spec_res)?;
        let res = HirBuilder::new(self.stage).insert_helper_fn(
            &mut self.gather_offsets_fns,
            key,
            fn_name,
            spec,
            span,
        );
        self.unwrap_or_diag(res)
    }

    fn get_or_create_query_lod_fn(
        &mut self,
        meta: SamplerMeta,
        tex_ty: TypeId,
        span: Span,
    ) -> Option<HirFuncId> {
        let key = QueryLodKey {
            dim: meta.texture_dim(),
            arrayed: meta.arrayed,
            shadow: meta.shadow,
            kind: meta.kind,
        };
        let dim_tag = match meta.texture_dim() {
            ImageDim::D1 => "1d",
            ImageDim::D2 => "2d",
            ImageDim::D3 => "3d",
            ImageDim::Cube => "cube",
            ImageDim::Rect => "rect",
            ImageDim::Buffer => "buf",
        };
        let kind_tag = match meta.kind {
            SampledKind::Float => "f",
            SampledKind::Sint => "i",
            SampledKind::Uint => "u",
        };
        let arr_tag = if meta.arrayed { "_arr" } else { "" };
        let sh_tag = if meta.shadow { "_sh" } else { "" };
        let fn_name = format!("__query_lod_{kind_tag}_{dim_tag}{arr_tag}{sh_tag}");

        let lookup =
            HirBuilder::new(self.stage).lookup_helper(&self.query_lod_fns, &key, &fn_name, span);
        if let Some(fid) = self.unwrap_or_diag(lookup)? {
            return Some(fid);
        }

        let comps = meta.dim.coord_components();
        let fcoord_ty = self.scalar_or_vec_ty_checked(ScalarTy::F32, comps, span)?;
        let size_u_ty = self.scalar_or_vec_ty_checked(
            ScalarTy::U32,
            meta.texture_dim().size_components(),
            span,
        )?;

        let spec_res = (|| -> Result<HelperFnBody, Diagnostic> {
            let sp = Span::SYNTHETIC;
            let mut b = HirBuilder::new(self.stage);
            let f32_ty = b.stage.types.scalar(ScalarTy::F32);
            let u32_ty = b.stage.types.scalar(ScalarTy::U32);
            let vec2_ty = b.stage.types.vec(ScalarTy::F32, VecSize::Two);

            let p_t = b.param("t", tex_ty, sp);
            let p_p = b.param("p", fcoord_ty, sp);
            let e_t = b.sym(p_t, sp);
            let e_p = b.sym(p_p, sp);
            let mut body = Vec::new();

            // Invariant: sema/builtins.rs and the caller restrict TextureQueryLod to StageKind::Fragment.
            let size_level =
                (!meta.multisampled && meta.dim != ImageDim::Rect).then(|| b.const_i32(0, sp));
            let size_u = b.expr(
                HirExprKind::ImageQuery {
                    image: e_t,
                    query: ImageQueryKind::Size { level: size_level },
                },
                size_u_ty,
                sp,
            );
            // WARN(spec-reading): approximates textureQueryLod with screen-space dFdx/dFdy and major-axis cube projection ignoring sampler LOD state, GLSL 4.60 §8.9.1
            let q_init = if meta.dim == ImageDim::Cube {
                let abs_p = b.builtin_call(BuiltinFn::Abs, vec![e_p], fcoord_ty, sp);
                let ax = b.swizzle(abs_p, &[0], sp)?;
                let ay = b.swizzle(abs_p, &[1], sp)?;
                let az = b.swizzle(abs_p, &[2], sp)?;
                let mxy = b.builtin_call(BuiltinFn::Max, vec![ax, ay], f32_ty, sp);
                let mxyz = b.builtin_call(BuiltinFn::Max, vec![mxy, az], f32_ty, sp);
                let m_vec = b.coerce(mxyz, Coercion::ScalarSplat(VecSize::Three), fcoord_ty, sp);
                let proj = b.bin(BinaryOp::Div, e_p, m_vec, fcoord_ty, sp);
                let sx_u = b.swizzle(size_u, &[0], sp)?;
                let sx_f = b.coerce(sx_u, Coercion::UintToFloat, f32_ty, sp);
                let half = b.const_f32(0.5, sp);
                let scale_s = b.bin(BinaryOp::Mul, sx_f, half, f32_ty, sp);
                let scale_v = b.coerce(
                    scale_s,
                    Coercion::ScalarSplat(VecSize::Three),
                    fcoord_ty,
                    sp,
                );
                b.bin(BinaryOp::Mul, proj, scale_v, fcoord_ty, sp)
            } else {
                let size_f = b.coerce(size_u, Coercion::UintToFloat, fcoord_ty, sp);
                b.bin(BinaryOp::Mul, e_p, size_f, fcoord_ty, sp)
            };
            let s_q = b.decl_local(&mut body, "q", fcoord_ty, q_init, sp);
            let e_q = b.sym(s_q, sp);

            let dx_init = b.builtin_call(BuiltinFn::DFdx, vec![e_q], fcoord_ty, sp);
            let dy_init = b.builtin_call(BuiltinFn::DFdy, vec![e_q], fcoord_ty, sp);
            let s_dx = b.decl_local(&mut body, "dx", fcoord_ty, dx_init, sp);
            let s_dy = b.decl_local(&mut body, "dy", fcoord_ty, dy_init, sp);
            let e_dx = b.sym(s_dx, sp);
            let e_dy = b.sym(s_dy, sp);

            let lod_init = build_grad_lod_expr(&mut b, e_dx, e_dy, comps, sp);
            let s_lod = b.decl_local(&mut body, "lod", f32_ty, lod_init, sp);
            let e_lod = b.sym(s_lod, sp);

            let levels_u = b.expr(
                HirExprKind::ImageQuery {
                    image: e_t,
                    query: ImageQueryKind::NumLevels,
                },
                u32_ty,
                sp,
            );
            let levels_f = b.coerce(levels_u, Coercion::UintToFloat, f32_ty, sp);
            let c1 = b.const_f32(1.0, sp);
            let c0 = b.const_f32(0.0, sp);
            let lv_m1 = b.bin(BinaryOp::Sub, levels_f, c1, f32_ty, sp);
            let max_lv = b.builtin_call(BuiltinFn::Max, vec![lv_m1, c0], f32_ty, sp);
            let clamped = b.builtin_call(BuiltinFn::Clamp, vec![e_lod, c0, max_lv], f32_ty, sp);
            let res = b.compose(vec2_ty, vec![clamped, e_lod], sp);
            body.push(b.return_stmt(Some(res), sp));

            Ok(HelperFnBody {
                params: vec![(p_t, ParamDir::In), (p_p, ParamDir::In)],
                ret_ty: vec2_ty,
                body,
                writes_storage: false,
            })
        })();
        let spec = self.unwrap_or_diag(spec_res)?;
        let res = HirBuilder::new(self.stage).insert_helper_fn(
            &mut self.query_lod_fns,
            key,
            fn_name,
            spec,
            span,
        );
        self.unwrap_or_diag(res)
    }
}

fn builtin_needs_sampler(builtin: BuiltinFn, meta: SamplerMeta) -> bool {
    if matches!(
        builtin,
        BuiltinFn::TextureSize
            | BuiltinFn::TextureSize1D
            | BuiltinFn::TextureSize2D
            | BuiltinFn::TextureSize3D
            | BuiltinFn::TextureSizeCube
            | BuiltinFn::TextureSize2DArray
            | BuiltinFn::TextureQueryLevels
            | BuiltinFn::TextureSamples
            | BuiltinFn::TextureQueryLod
            | BuiltinFn::TexelFetch
            | BuiltinFn::TexelFetchOffset
    ) {
        return false;
    }
    if let Some(spec) = classify_sample_builtin(builtin) {
        !(meta.is_integer() && !spec.is_gather)
    } else {
        false
    }
}

fn builtin_uses_depth_flag(builtin: BuiltinFn, meta: SamplerMeta) -> bool {
    if meta.shadow || !meta.is_plain_2d_float() {
        return false;
    }
    classify_sample_builtin(builtin).is_some_and(|spec| !spec.is_gather)
}

#[allow(clippy::too_many_arguments)]
fn build_dynamic_gather_ternary(
    b: &mut HirBuilder<'_>,
    texture: HirExprId,
    sampler: HirExprId,
    coord: HirExprId,
    array_index: Option<HirExprId>,
    offset: Option<HirExprId>,
    depth_ref: Option<HirExprId>,
    comp_expr: HirExprId,
    ret_ty: TypeId,
    span: Span,
) -> HirExprId {
    let bool_ty = b.stage.types.scalar(ScalarTy::Bool);
    let mut acc = b.expr(
        HirExprKind::SampleImage {
            texture,
            sampler,
            coord,
            array_index,
            offset,
            lod: SampleLod::Zero,
            depth_ref,
            gather_component: Some(0),
            clamp_to_edge: false,
        },
        ret_ty,
        span,
    );
    for comp in [3u8, 2, 1] {
        let c_lit = b.const_i32(i32::from(comp), span);
        let cond = b.bin(BinaryOp::Eq, comp_expr, c_lit, bool_ty, span);
        let branch = b.expr(
            HirExprKind::SampleImage {
                texture,
                sampler,
                coord,
                array_index,
                offset,
                lod: SampleLod::Zero,
                depth_ref,
                gather_component: Some(comp),
                clamp_to_edge: false,
            },
            ret_ty,
            span,
        );
        acc = b.expr(
            HirExprKind::Ternary {
                cond,
                then_expr: branch,
                else_expr: acc,
            },
            ret_ty,
            span,
        );
    }
    acc
}

fn build_grad_lod_expr(
    b: &mut HirBuilder<'_>,
    dx: HirExprId,
    dy: HirExprId,
    comps: u32,
    sp: Span,
) -> HirExprId {
    let f32_ty = b.stage.types.scalar(ScalarTy::F32);
    let (dx2, dy2) = if comps == 1 {
        (
            b.bin(BinaryOp::Mul, dx, dx, f32_ty, sp),
            b.bin(BinaryOp::Mul, dy, dy, f32_ty, sp),
        )
    } else {
        (
            b.builtin_call(BuiltinFn::Dot, vec![dx, dx], f32_ty, sp),
            b.builtin_call(BuiltinFn::Dot, vec![dy, dy], f32_ty, sp),
        )
    };
    let max_d = b.builtin_call(BuiltinFn::Max, vec![dx2, dy2], f32_ty, sp);
    let min_pos = b.const_f32(f32::MIN_POSITIVE, sp);
    let safe_d = b.builtin_call(BuiltinFn::Max, vec![max_d, min_pos], f32_ty, sp);
    let lg = b.builtin_call(BuiltinFn::Log2, vec![safe_d], f32_ty, sp);
    let half = b.const_f32(0.5, sp);
    b.bin(BinaryOp::Mul, half, lg, f32_ty, sp)
}

fn sample_offset_arg_index(spec: SampleCallSpec, shadow: bool) -> Option<usize> {
    if !spec.has_offset {
        return None;
    }
    Some(if spec.is_gather {
        if shadow { 3 } else { 2 }
    } else if spec.has_grad {
        4
    } else if spec.has_lod {
        3
    } else {
        2
    })
}

fn sample_gather_comp_arg_index(spec: SampleCallSpec, shadow: bool) -> Option<usize> {
    if !spec.is_gather || shadow {
        return None;
    }
    Some(if spec.has_offset || spec.is_gather_offsets {
        3
    } else {
        2
    })
}

fn is_const_int_arg_position(
    builtin: BuiltinFn,
    meta: Option<SamplerMeta>,
    arg_idx: usize,
) -> bool {
    let Some(spec) = classify_sample_builtin(builtin) else {
        return false;
    };
    let shadow = meta.is_some_and(|m| m.shadow);
    sample_offset_arg_index(spec, shadow) == Some(arg_idx)
        || sample_gather_comp_arg_index(spec, shadow) == Some(arg_idx)
}

// WARN(spec-reading): maps legacy texture1D/2D/3D/Cube* and shadow1D/2D* compatibility builtins onto modern sampling paths, GLSL 4.60 §8.9.4
fn classify_sample_builtin(builtin: BuiltinFn) -> Option<SampleCallSpec> {
    let base = SampleCallSpec {
        is_proj: false,
        is_legacy_shadow: false,
        is_gather: false,
        is_gather_offsets: false,
        has_lod: false,
        has_grad: false,
        has_offset: false,
    };
    Some(match builtin {
        BuiltinFn::Texture
        | BuiltinFn::Texture1D
        | BuiltinFn::Texture2D
        | BuiltinFn::Texture3D
        | BuiltinFn::TextureCube => base,
        BuiltinFn::Shadow1D | BuiltinFn::Shadow2D => SampleCallSpec {
            is_legacy_shadow: true,
            ..base
        },
        BuiltinFn::TextureProj
        | BuiltinFn::Texture1DProj
        | BuiltinFn::Texture2DProj
        | BuiltinFn::Texture3DProj => SampleCallSpec {
            is_proj: true,
            ..base
        },
        BuiltinFn::Shadow1DProj | BuiltinFn::Shadow2DProj => SampleCallSpec {
            is_proj: true,
            is_legacy_shadow: true,
            ..base
        },
        BuiltinFn::TextureLod
        | BuiltinFn::Texture1DLod
        | BuiltinFn::Texture2DLod
        | BuiltinFn::Texture3DLod
        | BuiltinFn::TextureCubeLod => SampleCallSpec {
            has_lod: true,
            ..base
        },
        BuiltinFn::Shadow1DLod | BuiltinFn::Shadow2DLod => SampleCallSpec {
            has_lod: true,
            is_legacy_shadow: true,
            ..base
        },
        BuiltinFn::TextureProjLod
        | BuiltinFn::Texture1DProjLod
        | BuiltinFn::Texture2DProjLod
        | BuiltinFn::Texture3DProjLod => SampleCallSpec {
            is_proj: true,
            has_lod: true,
            ..base
        },
        BuiltinFn::Shadow1DProjLod | BuiltinFn::Shadow2DProjLod => SampleCallSpec {
            is_proj: true,
            has_lod: true,
            is_legacy_shadow: true,
            ..base
        },
        BuiltinFn::TextureOffset => SampleCallSpec {
            has_offset: true,
            ..base
        },
        BuiltinFn::TextureProjOffset => SampleCallSpec {
            is_proj: true,
            has_offset: true,
            ..base
        },
        BuiltinFn::TextureLodOffset => SampleCallSpec {
            has_lod: true,
            has_offset: true,
            ..base
        },
        BuiltinFn::TextureProjLodOffset => SampleCallSpec {
            is_proj: true,
            has_lod: true,
            has_offset: true,
            ..base
        },
        BuiltinFn::TextureGrad | BuiltinFn::Texture2DGrad => SampleCallSpec {
            has_grad: true,
            ..base
        },
        BuiltinFn::TextureGradOffset => SampleCallSpec {
            has_grad: true,
            has_offset: true,
            ..base
        },
        BuiltinFn::TextureProjGrad | BuiltinFn::Texture2DProjGrad => SampleCallSpec {
            is_proj: true,
            has_grad: true,
            ..base
        },
        BuiltinFn::TextureProjGradOffset => SampleCallSpec {
            is_proj: true,
            has_grad: true,
            has_offset: true,
            ..base
        },
        BuiltinFn::TextureGather => SampleCallSpec {
            is_gather: true,
            ..base
        },
        BuiltinFn::TextureGatherOffset => SampleCallSpec {
            is_gather: true,
            has_offset: true,
            ..base
        },
        BuiltinFn::TextureGatherOffsets => SampleCallSpec {
            is_gather: true,
            is_gather_offsets: true,
            ..base
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::UnaryOp;
    use crate::env::{LooseUniformPackConfig, NamedBinding, PrefixUniformField, ValueTy};
    use crate::test_util::{
        BackendCheckOpts, add_expr, add_expr_at, add_fn as test_add_fn, add_global, add_main,
        add_stmt, add_stmt_at, add_symbol, compile_stage, empty_stage, make_field, make_source_map,
        try_compile_stage, validate_compiled_program,
    };

    fn add_combined_sampler(
        stage: &mut TypedStage,
        name: &str,
        dim: ImageDim,
        arrayed: bool,
        multisampled: bool,
        shadow: bool,
        kind: SampledKind,
    ) -> SymbolId {
        let ty = stage.types.intern(Type::CombinedSampler {
            dim,
            arrayed,
            multisampled,
            shadow,
            kind,
        });
        add_global(stage, name, ty, SymbolKind::CombinedSampler)
    }

    fn add_in_fn(
        stage: &mut TypedStage,
        name: &str,
        params: Vec<(&str, TypeId)>,
        ret_ty: TypeId,
        body: Vec<HirStmtId>,
        reachable: bool,
    ) -> (HirFuncId, Vec<SymbolId>) {
        let mut p_syms = Vec::with_capacity(params.len());
        let mut p_spec = Vec::with_capacity(params.len());
        for (pname, pty) in params {
            let s = add_symbol(stage, pname, pty, SymbolKind::Param { dir: ParamDir::In });
            p_syms.push(s);
            p_spec.push((s, ParamDir::In));
        }
        let fid = test_add_fn(stage, name, p_spec, ret_ty, body, reachable);
        (fid, p_syms)
    }

    fn run_pass(
        stages: Vec<(StageKind, TypedStage)>,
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
            stages: stages.into_iter().collect(),
            diagnostics: Vec::new(),
        };
        let mut reflection = ProgramReflection::default();
        let mut used = UsedResources::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        lower_combined_samplers(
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

    #[test]
    fn splits_combined_sampler_and_expands_nested_function_params() {
        let mut st = empty_stage(StageKind::Fragment);
        let vec2_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let vec4_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let s_used = add_combined_sampler(
            &mut st,
            "colortex0",
            ImageDim::D2,
            false,
            false,
            false,
            SampledKind::Float,
        );
        let _s_unused = add_combined_sampler(
            &mut st,
            "colortex1",
            ImageDim::D2,
            false,
            false,
            false,
            SampledKind::Float,
        );
        let s_ty = st.symbols.symbols.get(s_used).ty;

        let (inner_id, inner_params) = add_in_fn(
            &mut st,
            "inner_sample",
            vec![("tex", s_ty), ("uv", vec2_ty)],
            vec4_ty,
            Vec::new(),
            true,
        );
        let e_tex = add_expr(&mut st, HirExprKind::Symbol(inner_params[0]), s_ty);
        let e_uv = add_expr(&mut st, HirExprKind::Symbol(inner_params[1]), vec2_ty);
        let call_tex = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Texture2D),
                args: vec![e_tex, e_uv],
            },
            vec4_ty,
        );
        let ret_inner = add_stmt(&mut st, HirStmtKind::Return(Some(call_tex)));
        st.functions.get_mut(inner_id).body.push(ret_inner);

        let (outer_id, outer_params) = add_in_fn(
            &mut st,
            "outer_sample",
            vec![("s", s_ty), ("uv", vec2_ty)],
            vec4_ty,
            Vec::new(),
            true,
        );
        let o_s = add_expr(&mut st, HirExprKind::Symbol(outer_params[0]), s_ty);
        let o_uv = add_expr(&mut st, HirExprKind::Symbol(outer_params[1]), vec2_ty);
        let call_inner = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::User(inner_id),
                args: vec![o_s, o_uv],
            },
            vec4_ty,
        );
        let ret_outer = add_stmt(&mut st, HirStmtKind::Return(Some(call_inner)));
        st.functions.get_mut(outer_id).body.push(ret_outer);

        let g_s = add_expr(&mut st, HirExprKind::Symbol(s_used), s_ty);
        let uv_lit = add_expr(
            &mut st,
            HirExprKind::Const(ConstValue::Composite {
                ty: vec2_ty,
                elements: vec![ConstValue::F32(0.5), ConstValue::F32(0.5)],
            }),
            vec2_ty,
        );
        let call_outer = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::User(outer_id),
                args: vec![g_s, uv_lit],
            },
            vec4_ty,
        );
        let main_stmt = add_stmt(&mut st, HirStmtKind::Expr(call_outer));
        add_main(&mut st, vec![main_stmt], true);

        let mut env = Environment::default();
        env.samplers.dynamic_set = 0;
        env.samplers.dynamic_first_binding = 1;
        let limits = Limits::default();
        let (prog, refl, used, diags) =
            run_pass(vec![(StageKind::Fragment, st)], &env, &limits, None);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        assert_eq!(refl.samplers.len(), 1);
        assert_eq!(refl.samplers[0].name, "colortex0");
        assert_eq!(refl.samplers[0].texture_binding, 1);
        assert_eq!(refl.samplers[0].sampler_binding, 2);
        assert_eq!(refl.samplers[0].shared_sampler_binding, None);
        assert!(used.samplers.contains("colortex0"));
        assert!(!used.samplers.contains("colortex1"));
        assert!(used.bindings.contains_key(&(0, 1)));
        assert!(used.bindings.contains_key(&(0, 2)));

        let frag = &prog.stages[&StageKind::Fragment];
        assert_eq!(frag.globals.len(), 2);
        for &g in &frag.globals {
            assert!(!matches!(
                frag.types.get(frag.symbols.symbols.get(g).ty),
                Type::CombinedSampler { .. }
            ));
        }
        assert_eq!(frag.functions.get(inner_id).params.len(), 3);
        assert_eq!(frag.functions.get(outer_id).params.len(), 3);
        assert!(matches!(
            frag.exprs.get(call_tex).kind,
            HirExprKind::SampleImage {
                lod: SampleLod::Auto,
                ..
            }
        ));
        if let HirExprKind::Call { args, .. } = &frag.exprs.get(call_outer).kind {
            assert_eq!(args.len(), 3);
        } else {
            panic!("expected user call");
        }
    }

    #[test]
    fn deduplicates_shared_samplers_under_limit_and_rejects_excess() {
        let build_many = || {
            let mut st = empty_stage(StageKind::Fragment);
            let vec2_ty = st.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Two,
            });
            let vec4_ty = st.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four,
            });
            let mut body = Vec::new();
            for i in 0..20 {
                let name = format!("tex_{i:02}");
                let sym = add_combined_sampler(
                    &mut st,
                    &name,
                    ImageDim::D2,
                    false,
                    false,
                    false,
                    SampledKind::Float,
                );
                let s_ty = st.symbols.symbols.get(sym).ty;
                let e_s = add_expr(&mut st, HirExprKind::Symbol(sym), s_ty);
                let uv = add_expr(&mut st, HirExprKind::ZeroValue, vec2_ty);
                let call = add_expr(
                    &mut st,
                    HirExprKind::Call {
                        target: CallTarget::Builtin(BuiltinFn::Texture),
                        args: vec![e_s, uv],
                    },
                    vec4_ty,
                );
                body.push(add_stmt(&mut st, HirStmtKind::Expr(call)));
            }
            add_main(&mut st, body, true);
            st
        };

        let limits = Limits::default();
        let mut env_unshared = Environment::default();
        env_unshared.samplers.dynamic_first_binding = 1;
        let (_, _, _, diags_unshared) = run_pass(
            vec![(StageKind::Fragment, build_many())],
            &env_unshared,
            &limits,
            None,
        );
        assert!(
            diags_unshared
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::SamplerLimitExceeded)
        );

        let mut env_shared = Environment::default();
        env_shared.samplers.dynamic_first_binding = 1;
        for i in 0..20 {
            let key = if i % 2 == 0 { "linear" } else { "nearest" };
            env_shared
                .samplers
                .share_key_by_name
                .insert(format!("tex_{i:02}"), key.to_owned());
        }
        let (prog_shared, refl_shared, _, diags_shared) = run_pass(
            vec![(StageKind::Fragment, build_many())],
            &env_shared,
            &limits,
            None,
        );
        assert!(!diags_shared.has_errors(), "{:?}", diags_shared.as_slice());
        assert_eq!(refl_shared.samplers.len(), 20);
        let frag = &prog_shared.stages[&StageKind::Fragment];
        let smp_globals = frag
            .globals
            .iter()
            .filter(|&&g| frag.symbols.symbols.get(g).kind == SymbolKind::SamplerHandle)
            .count();
        assert_eq!(smp_globals, 2);
        assert_eq!(refl_shared.samplers[0].shared_sampler_binding, Some(2));
        assert_eq!(refl_shared.samplers[2].shared_sampler_binding, Some(2));
        assert_eq!(refl_shared.samplers[1].shared_sampler_binding, Some(4));
        assert_eq!(refl_shared.samplers[3].shared_sampler_binding, Some(4));
    }

    #[test]
    fn lowers_depth_filter_rule_with_four_tap_gather_helper() {
        let mut st = empty_stage(StageKind::Fragment);
        let vec2_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let vec4_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let depth_sym = add_combined_sampler(
            &mut st,
            "shadowtex0",
            ImageDim::D2,
            false,
            false,
            false,
            SampledKind::Float,
        );
        add_uniform_block_field(&mut st, "HzUniforms", "hz_depth_linear", vec4_ty);
        let s_ty = st.symbols.symbols.get(depth_sym).ty;
        let e_s = add_expr(&mut st, HirExprKind::Symbol(depth_sym), s_ty);
        let uv = add_expr(&mut st, HirExprKind::ZeroValue, vec2_ty);
        let call = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Texture2D),
                args: vec![e_s, uv],
            },
            vec4_ty,
        );
        let stmt = add_stmt(&mut st, HirStmtKind::Expr(call));
        add_main(&mut st, vec![stmt], true);

        let mut env = Environment::default();
        env.samplers.depth_filter_rules.push(DepthFilterRule {
            sampler_name: "shadowtex0".to_owned(),
            flag_uniform: "hz_depth_linear".to_owned(),
            flag_component: 0,
        });
        env.uniforms.pack_loose_into = Some(LooseUniformPackConfig {
            block_name: "HzUniforms".to_owned(),
            set: 0,
            binding: 0,
            prefix_fields: vec![PrefixUniformField {
                name: "hz_depth_linear".to_owned(),
                ty: ValueTy::Vec(ScalarTy::F32, VecSize::Four),
            }],
            required_fields: Vec::new(),
            bool_as_i32: true,
        });

        let limits = Limits::default();
        let (prog, _, _, diags) = run_pass(vec![(StageKind::Fragment, st)], &env, &limits, None);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let frag = &prog.stages[&StageKind::Fragment];
        assert!(matches!(
            frag.exprs.get(call).kind,
            HirExprKind::Call {
                target: CallTarget::User(_),
                ref args
            } if args.len() == 4
        ));
        let has_gather = frag.exprs.iter().any(|(_, e)| {
            matches!(
                e.kind,
                HirExprKind::SampleImage {
                    gather_component: Some(0),
                    lod: SampleLod::Zero,
                    ..
                }
            )
        });
        assert!(has_gather);
    }

    #[test]
    fn lowers_integer_sampler_to_load_image_without_sampler_slot() {
        let mut st = empty_stage(StageKind::Fragment);
        let vec2_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let f32_ty = st.types.intern(Type::Scalar(ScalarTy::F32));
        let uvec4_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Four,
        });
        let u_sym = add_combined_sampler(
            &mut st,
            "colortex5",
            ImageDim::D2,
            false,
            false,
            false,
            SampledKind::Uint,
        );
        let s_ty = st.symbols.symbols.get(u_sym).ty;
        let e_s = add_expr(&mut st, HirExprKind::Symbol(u_sym), s_ty);
        let uv = add_expr(&mut st, HirExprKind::ZeroValue, vec2_ty);
        let lod = add_expr(&mut st, HirExprKind::Const(ConstValue::F32(1.0)), f32_ty);
        let call = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::TextureLod),
                args: vec![e_s, uv, lod],
            },
            uvec4_ty,
        );
        let stmt = add_stmt(&mut st, HirStmtKind::Expr(call));
        add_main(&mut st, vec![stmt], true);

        let env = Environment::default();
        let limits = Limits::default();
        let (prog, _, used, diags) = run_pass(vec![(StageKind::Fragment, st)], &env, &limits, None);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let frag = &prog.stages[&StageKind::Fragment];
        let smp_count = frag
            .globals
            .iter()
            .filter(|&&g| frag.symbols.symbols.get(g).kind == SymbolKind::SamplerHandle)
            .count();
        assert_eq!(smp_count, 0);
        assert_eq!(used.bindings.len(), 1);
        let has_load = frag
            .exprs
            .iter()
            .any(|(_, e)| matches!(e.kind, HirExprKind::LoadImage { .. }));
        assert!(has_load);
    }

    #[test]
    fn lowers_paged_maps_to_page_table_helper() {
        let mut st = empty_stage(StageKind::Fragment);
        let vec2_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let vec4_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let n_sym = add_combined_sampler(
            &mut st,
            "normals",
            ImageDim::D2,
            false,
            false,
            false,
            SampledKind::Float,
        );
        let s_ty = st.symbols.symbols.get(n_sym).ty;
        let e_s = add_expr(&mut st, HirExprKind::Symbol(n_sym), s_ty);
        let uv = add_expr(&mut st, HirExprKind::ZeroValue, vec2_ty);
        let call = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Texture2D),
                args: vec![e_s, uv],
            },
            vec4_ty,
        );
        let stmt = add_stmt(&mut st, HirStmtKind::Expr(call));
        add_main(&mut st, vec![stmt], true);

        let mut env = Environment::default();
        env.samplers.paged_maps.push(PagedMapRule {
            sampler_name: "normals".to_owned(),
            atlas_sampler: "texture".to_owned(),
            helper_fn: "hz_pagedTexture".to_owned(),
        });
        let limits = Limits::default();
        let (prog, _, _, diags) = run_pass(vec![(StageKind::Fragment, st)], &env, &limits, None);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let frag = &prog.stages[&StageKind::Fragment];
        assert!(matches!(
            frag.exprs.get(call).kind,
            HirExprKind::Call {
                target: CallTarget::User(fid),
                ..
            } if frag.functions.get(fid).name == "hz_pagedTexture"
        ));
    }

    #[test]
    fn lowers_texel_buffer_to_readonly_storage_buffer() {
        let mut st = empty_stage(StageKind::Vertex);
        let i32_ty = st.types.intern(Type::Scalar(ScalarTy::I32));
        let ivec4_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Four,
        });
        let buf_sym = add_combined_sampler(
            &mut st,
            "Faces",
            ImageDim::Buffer,
            false,
            false,
            false,
            SampledKind::Sint,
        );
        let s_ty = st.symbols.symbols.get(buf_sym).ty;
        let e_b0 = add_expr(&mut st, HirExprKind::Symbol(buf_sym), s_ty);
        let idx = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(3)), i32_ty);
        let fetch_call = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::TexelFetch),
                args: vec![e_b0, idx],
            },
            ivec4_ty,
        );
        let e_b1 = add_expr(&mut st, HirExprKind::Symbol(buf_sym), s_ty);
        let size_call = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::TextureSize),
                args: vec![e_b1],
            },
            i32_ty,
        );
        let s0 = add_stmt(&mut st, HirStmtKind::Expr(fetch_call));
        let s1 = add_stmt(&mut st, HirStmtKind::Expr(size_call));
        add_main(&mut st, vec![s0, s1], true);

        let mut env = Environment::default();
        env.samplers.fixed_texel_buffers.push(NamedBinding {
            name: "Faces".to_owned(),
            set: 1,
            binding: 3,
        });
        let limits = Limits::default();
        let (prog, refl, used, diags) =
            run_pass(vec![(StageKind::Vertex, st)], &env, &limits, None);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        assert_eq!(refl.texel_buffers.len(), 1);
        assert_eq!(refl.texel_buffers[0].name, "Faces");
        assert_eq!(refl.texel_buffers[0].set, 1);
        assert_eq!(refl.texel_buffers[0].binding, 3);
        assert!(used.bindings.contains_key(&(1, 3)));

        let vert = &prog.stages[&StageKind::Vertex];
        let g = vert.symbols.symbols.get(buf_sym);
        assert!(matches!(g.kind, SymbolKind::StorageBlock { .. }));
        assert!(g.memory.readonly);
        assert!(matches!(
            vert.exprs.get(fetch_call).kind,
            HirExprKind::Compose { ref components, .. } if components.len() == 4
        ));
        assert!(matches!(
            vert.exprs.get(size_call).kind,
            HirExprKind::Coerce {
                kind: Coercion::UintToInt,
                ..
            }
        ));
    }

    #[test]
    fn folds_non_const_texel_offset_and_forces_non_fragment_lod_zero() {
        let mut st = empty_stage(StageKind::Vertex);
        let vec2_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let ivec2_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });
        let vec4_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let tex_sym = add_combined_sampler(
            &mut st,
            "Sampler0",
            ImageDim::D2,
            false,
            false,
            false,
            SampledKind::Float,
        );
        let s_ty = st.symbols.symbols.get(tex_sym).ty;
        let dyn_off_sym = add_symbol(&mut st, "dyn_off", ivec2_ty, SymbolKind::Local);
        let e_s1 = add_expr(&mut st, HirExprKind::Symbol(tex_sym), s_ty);
        let uv1 = add_expr(&mut st, HirExprKind::ZeroValue, vec2_ty);
        let off_dyn = add_expr(&mut st, HirExprKind::Symbol(dyn_off_sym), ivec2_ty);
        let call_dyn = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::TextureOffset),
                args: vec![e_s1, uv1, off_dyn],
            },
            vec4_ty,
        );

        let e_s2 = add_expr(&mut st, HirExprKind::Symbol(tex_sym), s_ty);
        let uv2 = add_expr(&mut st, HirExprKind::ZeroValue, vec2_ty);
        let off_const = add_expr(
            &mut st,
            HirExprKind::Const(ConstValue::Composite {
                ty: ivec2_ty,
                elements: vec![ConstValue::I32(1), ConstValue::I32(-1)],
            }),
            ivec2_ty,
        );
        let call_const = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::TextureOffset),
                args: vec![e_s2, uv2, off_const],
            },
            vec4_ty,
        );

        let st0 = add_stmt(&mut st, HirStmtKind::Expr(call_dyn));
        let st1 = add_stmt(&mut st, HirStmtKind::Expr(call_const));
        add_main(&mut st, vec![st0, st1], true);

        let env = Environment::default();
        let limits = Limits::default();
        let (prog, _, _, diags) = run_pass(vec![(StageKind::Vertex, st)], &env, &limits, None);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let vert = &prog.stages[&StageKind::Vertex];
        assert!(matches!(
            vert.exprs.get(call_dyn).kind,
            HirExprKind::SampleImage {
                offset: None,
                lod: SampleLod::Zero,
                ..
            }
        ));
        assert!(matches!(
            vert.exprs.get(call_const).kind,
            HirExprKind::SampleImage {
                offset: Some(_),
                lod: SampleLod::Zero,
                ..
            }
        ));
    }

    #[test]
    fn rejects_unknown_samplers_unless_allowed_by_callback() {
        let build_stage = || {
            let mut st = empty_stage(StageKind::Fragment);
            let vec2_ty = st.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Two,
            });
            let vec4_ty = st.types.intern(Type::Vector {
                scalar: ScalarTy::F32,
                size: VecSize::Four,
            });
            let sym = add_combined_sampler(
                &mut st,
                "MysteryTex",
                ImageDim::D2,
                false,
                false,
                false,
                SampledKind::Float,
            );
            let s_ty = st.symbols.symbols.get(sym).ty;
            let e_s = add_expr(&mut st, HirExprKind::Symbol(sym), s_ty);
            let uv = add_expr(&mut st, HirExprKind::ZeroValue, vec2_ty);
            let call = add_expr(
                &mut st,
                HirExprKind::Call {
                    target: CallTarget::Builtin(BuiltinFn::Texture),
                    args: vec![e_s, uv],
                },
                vec4_ty,
            );
            let stmt = add_stmt(&mut st, HirStmtKind::Expr(call));
            add_main(&mut st, vec![stmt], true);
            st
        };

        let mut env = Environment::default();
        env.samplers.reject_unknown_samplers = true;
        let limits = Limits::default();

        let (_, _, _, diags_denied) = run_pass(
            vec![(StageKind::Fragment, build_stage())],
            &env,
            &limits,
            None,
        );
        assert!(
            diags_denied
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UndeclaredResource)
        );

        let allow = |name: &str| name == "MysteryTex";
        let (_, _, _, diags_allowed) = run_pass(
            vec![(StageKind::Fragment, build_stage())],
            &env,
            &limits,
            Some(&allow),
        );
        assert!(
            !diags_allowed.has_errors(),
            "{:?}",
            diags_allowed.as_slice()
        );
    }

    #[test]
    fn lowers_shadow_samplers_arrayed_size_and_cross_stage_mismatch() {
        let mut vert = empty_stage(StageKind::Vertex);
        let v_vec3 = vert.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Three,
        });
        let v_vec4 = vert.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let v_sh = add_combined_sampler(
            &mut vert,
            "shadowtex0",
            ImageDim::D2,
            false,
            false,
            true,
            SampledKind::Float,
        );
        let v_sh_ty = vert.symbols.symbols.get(v_sh).ty;
        let e_vs = add_expr(&mut vert, HirExprKind::Symbol(v_sh), v_sh_ty);
        let p3 = add_expr(&mut vert, HirExprKind::ZeroValue, v_vec3);
        let call_sh2d = add_expr(
            &mut vert,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Shadow2D),
                args: vec![e_vs, p3],
            },
            v_vec4,
        );
        let vst = add_stmt(&mut vert, HirStmtKind::Expr(call_sh2d));
        add_main(&mut vert, vec![vst], true);

        let mut frag = empty_stage(StageKind::Fragment);
        let f_i32 = frag.types.intern(Type::Scalar(ScalarTy::I32));
        let f_ivec3 = frag.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Three,
        });
        let f_arr = add_combined_sampler(
            &mut frag,
            "layersTex",
            ImageDim::D2,
            true,
            false,
            false,
            SampledKind::Float,
        );
        let f_arr_ty = frag.symbols.symbols.get(f_arr).ty;
        let e_fa = add_expr(&mut frag, HirExprKind::Symbol(f_arr), f_arr_ty);
        let lvl0 = add_expr(&mut frag, HirExprKind::Const(ConstValue::I32(0)), f_i32);
        let call_sz = add_expr(
            &mut frag,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::TextureSize),
                args: vec![e_fa, lvl0],
            },
            f_ivec3,
        );
        let fst = add_stmt(&mut frag, HirStmtKind::Expr(call_sz));
        add_main(&mut frag, vec![fst], true);

        let env = Environment::default();
        let limits = Limits::default();
        let (prog, refl, _, diags) = run_pass(
            vec![(StageKind::Vertex, vert), (StageKind::Fragment, frag)],
            &env,
            &limits,
            None,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_eq!(refl.samplers.len(), 2);

        let v_out = &prog.stages[&StageKind::Vertex];
        assert!(matches!(
            v_out.exprs.get(call_sh2d).kind,
            HirExprKind::Coerce {
                kind: Coercion::ScalarSplat(VecSize::Four),
                ..
            }
        ));
        let f_out = &prog.stages[&StageKind::Fragment];
        assert!(matches!(
            f_out.exprs.get(call_sz).kind,
            HirExprKind::Compose { ref components, .. } if components.len() == 3
        ));
        assert!(f_out.exprs.iter().any(|(_, e)| matches!(
            e.kind,
            HirExprKind::ImageQuery {
                query: ImageQueryKind::NumLayers,
                ..
            }
        )));
    }

    #[test]
    fn expands_polymorphic_depth_sampler_param_with_flag() {
        let mut st = empty_stage(StageKind::Fragment);
        let vec2_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let vec4_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let s_depth = add_combined_sampler(
            &mut st,
            "shadowtex0",
            ImageDim::D2,
            false,
            false,
            false,
            SampledKind::Float,
        );
        let s_color = add_combined_sampler(
            &mut st,
            "colortex0",
            ImageDim::D2,
            false,
            false,
            false,
            SampledKind::Float,
        );
        let s_ty = st.symbols.symbols.get(s_depth).ty;

        let (helper_id, helper_params) = add_in_fn(
            &mut st,
            "sample_any",
            vec![("s", s_ty), ("uv", vec2_ty)],
            vec4_ty,
            Vec::new(),
            true,
        );
        let hp_s = add_expr(&mut st, HirExprKind::Symbol(helper_params[0]), s_ty);
        let hp_uv = add_expr(&mut st, HirExprKind::Symbol(helper_params[1]), vec2_ty);
        let tex_call = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Texture),
                args: vec![hp_s, hp_uv],
            },
            vec4_ty,
        );
        let h_ret = add_stmt(&mut st, HirStmtKind::Return(Some(tex_call)));
        st.functions.get_mut(helper_id).body.push(h_ret);

        let e_d = add_expr(&mut st, HirExprKind::Symbol(s_depth), s_ty);
        let e_c = add_expr(&mut st, HirExprKind::Symbol(s_color), s_ty);
        let uv = add_expr(&mut st, HirExprKind::ZeroValue, vec2_ty);
        let c1 = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::User(helper_id),
                args: vec![e_d, uv],
            },
            vec4_ty,
        );
        let c2 = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::User(helper_id),
                args: vec![e_c, uv],
            },
            vec4_ty,
        );
        let st1 = add_stmt(&mut st, HirStmtKind::Expr(c1));
        let st2 = add_stmt(&mut st, HirStmtKind::Expr(c2));
        add_main(&mut st, vec![st1, st2], true);
        add_uniform_block_field(&mut st, "HzUniforms", "hz_depth_linear", vec4_ty);

        let mut env = Environment::default();
        env.samplers.depth_filter_rules.push(DepthFilterRule {
            sampler_name: "shadowtex0".to_owned(),
            flag_uniform: "hz_depth_linear".to_owned(),
            flag_component: 0,
        });
        let limits = Limits::default();
        let (prog, _, _, diags) = run_pass(vec![(StageKind::Fragment, st)], &env, &limits, None);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let frag = &prog.stages[&StageKind::Fragment];
        assert_eq!(frag.functions.get(helper_id).params.len(), 4);
        assert!(matches!(
            frag.exprs.get(tex_call).kind,
            HirExprKind::Ternary { .. }
        ));
    }

    fn walk_naga_stmts<F>(module: &naga::Module, mut f: F)
    where
        F: FnMut(&naga::Function, &naga::Statement, bool),
    {
        fn walk_block<F>(func: &naga::Function, block: &naga::Block, in_if: bool, f: &mut F)
        where
            F: FnMut(&naga::Function, &naga::Statement, bool),
        {
            for stmt in block {
                f(func, stmt, in_if);
                match stmt {
                    naga::Statement::Block(b) => walk_block(func, b, in_if, f),
                    naga::Statement::If { accept, reject, .. } => {
                        walk_block(func, accept, true, f);
                        walk_block(func, reject, true, f);
                    }
                    naga::Statement::Switch { cases, .. } => {
                        for c in cases {
                            walk_block(func, &c.body, in_if, f);
                        }
                    }
                    naga::Statement::Loop {
                        body, continuing, ..
                    } => {
                        walk_block(func, body, in_if, f);
                        walk_block(func, continuing, in_if, f);
                    }
                    _ => {}
                }
            }
        }
        for (_, func) in module.functions.iter() {
            walk_block(func, &func.body, false, &mut f);
        }
        for ep in &module.entry_points {
            walk_block(&ep.function, &ep.function.body, false, &mut f);
        }
    }

    fn count_naga_exprs_in_if<F>(module: &naga::Module, pred: F) -> usize
    where
        F: Fn(&naga::Expression) -> bool + Copy,
    {
        let mut total = 0;
        walk_naga_stmts(module, |func, stmt, in_if| {
            if in_if && let naga::Statement::Emit(range) = stmt {
                for h in range.clone() {
                    if pred(&func.expressions[h]) {
                        total += 1;
                    }
                }
            }
        });
        total
    }

    fn count_calls_to_fn(module: &naga::Module, callee_name: &str) -> usize {
        let mut total = 0;
        walk_naga_stmts(module, |_func, stmt, _in_if| {
            if let naga::Statement::Call { function, .. } = stmt
                && module.functions[*function].name.as_deref() == Some(callee_name)
            {
                total += 1;
            }
        });
        total
    }

    fn count_if_stmts(module: &naga::Module) -> usize {
        let mut total = 0;
        walk_naga_stmts(module, |_func, stmt, _in_if| {
            if matches!(stmt, naga::Statement::If { .. }) {
                total += 1;
            }
        });
        total
    }

    #[test]
    fn lowers_conditional_sampler_texture_lod_compute_shrimple_form() {
        let src = r#"
#version 450 core
layout(local_size_x = 8, local_size_y = 8, local_size_z = 1) in;

uniform sampler2D texDiffuseRT;
uniform sampler2D texDiffuseRT_alt;
uniform sampler2D texLocalPosLast;
uniform sampler2D texLocalPosLast_alt;
uniform int frameCounter;

layout(std430, binding = 0) buffer OutBuf {
    vec4 data[];
} outBuf;

void main() {
    bool altFrame = (frameCounter & 1) != 0;
    bool alt2 = (frameCounter & 2) != 0;
    ivec2 iTex = ivec2(gl_GlobalInvocationID.xy);
    vec2 uv = (vec2(iTex) + 0.5) / 64.0;
    vec4 a = textureLod(altFrame ? texDiffuseRT : texDiffuseRT_alt, uv, 0.0);
    vec4 b = textureLod((altFrame ? texLocalPosLast : texLocalPosLast_alt), uv, 0.0);
    vec4 c = textureLod(altFrame ? (alt2 ? texDiffuseRT : texDiffuseRT_alt) : texLocalPosLast, uv, 0.0);
    vec4 d = texelFetch(altFrame ? texDiffuseRT_alt : texDiffuseRT, iTex, 0);
    outBuf.data[gl_GlobalInvocationID.x] = a + b + c + d;
}
"#;
        let mut env = Environment::default();
        env.uniforms.pack_loose_into = Some(LooseUniformPackConfig {
            block_name: "Globals".to_owned(),
            set: 0,
            binding: 1,
            prefix_fields: Vec::new(),
            required_fields: Vec::new(),
            bool_as_i32: true,
        });
        env.samplers.dynamic_set = 1;
        env.samplers.dynamic_first_binding = 0;

        let compiled = compile_stage(
            StageKind::Compute,
            "test.glsl",
            src,
            &env,
            &Limits::default(),
        );
        validate_compiled_program(&compiled, BackendCheckOpts::default());

        let module = &compiled.stages[&StageKind::Compute].module;
        let samples_in_if = count_naga_exprs_in_if(module, |e| {
            matches!(e, naga::Expression::ImageSample { .. })
        });
        let loads_in_if =
            count_naga_exprs_in_if(module, |e| matches!(e, naga::Expression::ImageLoad { .. }));
        // 2 + 2 + 3 = 7 sampled leaves across the 3 textureLod calls; 2 loaded leaves in texelFetch.
        assert_eq!(samples_in_if, 7);
        assert_eq!(loads_in_if, 2);
        // 1 + 1 + 2 + 1 = 5 If statements (no duplicated conditions).
        assert_eq!(count_if_stmts(module), 5);
    }

    #[test]
    fn lowers_conditional_sampler_queries_and_fetches() {
        let src = r#"
#version 450 core
uniform sampler2D texA;
uniform sampler2D texB;
uniform sampler2DArray arrA;
uniform sampler2DArray arrB;
uniform sampler2DMS msA;
uniform sampler2DMS msB;
uniform int selector;

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 fragColor;

void main() {
    bool c = selector != 0;
    ivec2 px = ivec2(v_uv * 16.0);
    vec4 f0 = texelFetch(c ? texA : texB, px, 0);
    vec4 f1 = texelFetchOffset(c ? texA : texB, px, 0, ivec2(1, -1));
    ivec2 sz2 = textureSize(c ? texA : texB, 0);
    ivec3 sz3 = textureSize(c ? arrA : arrB, 0);
    int lvls = textureQueryLevels(c ? texA : texB);
    int smps = textureSamples(c ? msA : msB);
    vec2 q = textureQueryLod(c ? texA : texB, v_uv);
    fragColor = f0 + f1 + vec4(float(sz2.x + sz3.z), float(lvls + smps), q.x, q.y);
}
"#;
        let mut env = Environment::default();
        env.uniforms.pack_loose_into = Some(LooseUniformPackConfig {
            block_name: "Globals".to_owned(),
            set: 0,
            binding: 0,
            prefix_fields: Vec::new(),
            required_fields: Vec::new(),
            bool_as_i32: true,
        });
        env.samplers.dynamic_set = 1;
        env.samplers.dynamic_first_binding = 0;

        let compiled = compile_stage(
            StageKind::Fragment,
            "test.glsl",
            src,
            &env,
            &Limits::default(),
        );
        validate_compiled_program(&compiled, BackendCheckOpts::default());

        let module = &compiled.stages[&StageKind::Fragment].module;
        let loads_in_if =
            count_naga_exprs_in_if(module, |e| matches!(e, naga::Expression::ImageLoad { .. }));
        let queries_in_if =
            count_naga_exprs_in_if(module, |e| matches!(e, naga::Expression::ImageQuery { .. }));
        assert!(
            loads_in_if >= 4,
            "expected ImageLoad inside If, got {loads_in_if}"
        );
        assert!(
            queries_in_if >= 6,
            "expected ImageQuery inside If, got {queries_in_if}"
        );
    }

    #[test]
    fn lowers_conditional_sampler_gather_and_shadow() {
        let src = r#"
#version 450 core
uniform sampler2D texA;
uniform sampler2D texB;
uniform sampler2DShadow shA;
uniform sampler2DShadow shB;
uniform int selector;
uniform int dynComp;

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 fragColor;

void main() {
    bool c = selector != 0;
    vec4 g0 = textureGather(c ? texA : texB, v_uv, 1);
    vec4 g1 = textureGather(c ? texA : texB, v_uv, dynComp);
    vec4 g2 = textureGatherOffset(c ? texA : texB, v_uv, ivec2(1, 0), 2);
    ivec2 offs[4] = ivec2[4](ivec2(0, 0), ivec2(1, 0), ivec2(0, 1), ivec2(1, 1));
    vec4 g3 = textureGatherOffsets(c ? texA : texB, v_uv, offs, 0);
    float s0 = texture(c ? shA : shB, vec3(v_uv, 0.5));
    float s1 = textureLod(c ? shA : shB, vec3(v_uv, 0.5), 0.0);
    vec4 sg = textureGather(c ? shA : shB, v_uv, 0.5);
    fragColor = g0 + g1 + g2 + g3 + sg + vec4(s0, s1, 0.0, 1.0);
}
"#;
        let mut env = Environment::default();
        env.uniforms.pack_loose_into = Some(LooseUniformPackConfig {
            block_name: "Globals".to_owned(),
            set: 0,
            binding: 0,
            prefix_fields: Vec::new(),
            required_fields: Vec::new(),
            bool_as_i32: true,
        });
        env.samplers.dynamic_set = 1;
        env.samplers.dynamic_first_binding = 0;

        let compiled = compile_stage(
            StageKind::Fragment,
            "test.glsl",
            src,
            &env,
            &Limits::default(),
        );
        validate_compiled_program(&compiled, BackendCheckOpts::default());

        let module = &compiled.stages[&StageKind::Fragment].module;
        let samples_in_if = count_naga_exprs_in_if(module, |e| {
            matches!(e, naga::Expression::ImageSample { .. })
        });
        assert!(
            samples_in_if >= 10,
            "expected ImageSample inside If, got {samples_in_if}"
        );
    }

    #[test]
    fn lowers_conditional_sampler_user_calls_and_single_eval_order() {
        let src = r#"
#version 450 core
uniform sampler2D texA;
uniform sampler2D texB;
uniform sampler2D texC;
uniform int selector;

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 fragColor;

int g_counter = 0;

bool nextFlag() {
    g_counter += 1;
    return (g_counter & 1) != 0;
}

vec2 nextUv() {
    g_counter += 2;
    return v_uv + vec2(float(g_counter) * 0.01);
}

float nextLod() {
    g_counter += 4;
    return float(g_counter & 3);
}

vec4 sampleOne(sampler2D s, vec2 uv) {
    return textureLod(s, uv, 0.0);
}

vec4 blendTwo(sampler2D s0, sampler2D s1, vec2 uv) {
    return 0.5 * (textureLod(s0, uv, 0.0) + textureLod(s1, uv, 0.0));
}

void sampleOut(sampler2D s, vec2 uv, inout float acc, out vec4 res) {
    res = textureLod(s, uv, 0.0);
    acc += res.r;
}

vec4 forwardParams(sampler2D p0, sampler2D p1, bool c, vec2 uv) {
    return sampleOne(c ? p0 : p1, uv);
}

void main() {
    bool c1 = selector != 0;
    bool c2 = (selector & 2) != 0;
    vec4 u0 = sampleOne(c1 ? (c2 ? texA : texB) : texC, v_uv);
    vec4 u1 = blendTwo(c1 ? texA : texB, c2 ? texB : texC, v_uv);
    float acc = 1.0;
    vec4 u2;
    sampleOut(c1 ? texA : texB, v_uv, acc, u2);
    vec4 u3 = forwardParams(texA, texB, c1, v_uv);
    vec4 imp0 = textureLod((g_counter += 8, nextFlag() ? texA : texB), nextUv(), nextLod());
    vec4 imp1 = sampleOne(nextFlag() ? texA : texB, nextUv());
    fragColor = u0 + u1 + u2 + u3 + imp0 + imp1 + vec4(acc);
}
"#;
        let mut env = Environment::default();
        env.uniforms.pack_loose_into = Some(LooseUniformPackConfig {
            block_name: "Globals".to_owned(),
            set: 0,
            binding: 0,
            prefix_fields: Vec::new(),
            required_fields: Vec::new(),
            bool_as_i32: true,
        });
        env.samplers.dynamic_set = 1;
        env.samplers.dynamic_first_binding = 0;

        let compiled = compile_stage(
            StageKind::Fragment,
            "test.glsl",
            src,
            &env,
            &Limits::default(),
        );
        validate_compiled_program(&compiled, BackendCheckOpts::default());

        let module = &compiled.stages[&StageKind::Fragment].module;
        // Each impure helper must be invoked exactly once per call site (never duplicated per branch).
        assert_eq!(count_calls_to_fn(module, "nextFlag"), 2);
        assert_eq!(count_calls_to_fn(module, "nextUv"), 2);
        assert_eq!(count_calls_to_fn(module, "nextLod"), 1);
    }

    #[test]
    fn lowers_conditional_sampler_variants_short_circuit_and_shared_samplers() {
        let src = r#"
#version 450 core
uniform sampler2D texA;
uniform sampler2D texB;
uniform sampler2D texC;
uniform sampler2D maskTex;
uniform int selector;
uniform ivec2 dynOff;

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 fragColor;

int g_ticks = 0;

bool innerCond() {
    g_ticks += 1;
    return (g_ticks & 1) != 0;
}

void main() {
    bool c = selector != 0;
    vec4 sc = textureLod(c ? (innerCond() ? texA : texB) : texC, v_uv, 0.0);
    vec4 nested_tex_cond = textureLod((textureLod(maskTex, v_uv, 0.0).r > 0.5) ? texA : texB, v_uv, 0.0);
    vec4 proj = textureProj(c ? texA : texB, vec3(v_uv, 1.0));
    vec4 grad = textureGrad(c ? texA : texB, v_uv, vec2(0.01, 0.0), vec2(0.0, 0.01));
    vec4 off_const = textureOffset(c ? texA : texB, v_uv, ivec2(1, -1));
    vec4 off_dyn = textureOffset(c ? texA : texB, v_uv, dynOff);
    vec4 lod_off = textureLodOffset(c ? texA : texB, v_uv, 0.0, ivec2(1, 0));
    vec4 grad_off = textureGradOffset(c ? texA : texB, v_uv, vec2(0.01, 0.0), vec2(0.0, 0.01), ivec2(0, 1));
    fragColor = sc + nested_tex_cond + proj + grad + off_const + off_dyn + lod_off + grad_off;
}
"#;
        let mut env = Environment::default();
        env.uniforms.pack_loose_into = Some(LooseUniformPackConfig {
            block_name: "Globals".to_owned(),
            set: 0,
            binding: 0,
            prefix_fields: Vec::new(),
            required_fields: Vec::new(),
            bool_as_i32: true,
        });
        env.samplers.dynamic_set = 1;
        env.samplers.dynamic_first_binding = 0;
        env.samplers
            .share_key_by_name
            .insert("texA".to_owned(), "shared_linear".to_owned());
        env.samplers
            .share_key_by_name
            .insert("texB".to_owned(), "shared_linear".to_owned());

        let compiled = compile_stage(
            StageKind::Fragment,
            "test.glsl",
            src,
            &env,
            &Limits::default(),
        );
        validate_compiled_program(&compiled, BackendCheckOpts::default());

        let module = &compiled.stages[&StageKind::Fragment].module;
        assert_eq!(count_calls_to_fn(module, "innerCond"), 1);
    }

    #[test]
    fn diagnoses_dynamic_sampler_array_end_to_end_and_dispatch_overflow() {
        let src = r#"
#version 450 core
uniform sampler2D samplers[2];
uniform int idx;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 fragColor;

void main() {
    fragColor = texture(samplers[idx], v_uv);
}
"#;
        let env = Environment::default();
        let limits = Limits::default();
        let err = try_compile_stage(StageKind::Fragment, "arr.fsh", src, &env, &limits)
            .expect_err("dynamic sampler array must fail");
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedFeature),
            "expected UnsupportedFeature diagnostic, got {:#?}",
            err.diagnostics
        );

        let mut st = empty_stage(StageKind::Fragment);
        let bool_ty = st.types.intern(Type::Scalar(ScalarTy::Bool));
        let vec2_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let vec4_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let s_a = add_combined_sampler(
            &mut st,
            "texA",
            ImageDim::D2,
            false,
            false,
            false,
            SampledKind::Float,
        );
        let s_b = add_combined_sampler(
            &mut st,
            "texB",
            ImageDim::D2,
            false,
            false,
            false,
            SampledKind::Float,
        );
        let s_ty = st.symbols.symbols.get(s_a).ty;
        let (helper_id, helper_params) = add_in_fn(
            &mut st,
            "sample_two",
            vec![("s", s_ty), ("uv", vec2_ty), ("second", s_ty)],
            vec4_ty,
            Vec::new(),
            true,
        );
        let hp_s = add_expr(&mut st, HirExprKind::Symbol(helper_params[0]), s_ty);
        let hp_uv = add_expr(&mut st, HirExprKind::Symbol(helper_params[1]), vec2_ty);
        let h_tex = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Texture),
                args: vec![hp_s, hp_uv],
            },
            vec4_ty,
        );
        let h_ret = add_stmt(&mut st, HirStmtKind::Return(Some(h_tex)));
        st.functions.get_mut(helper_id).body.push(h_ret);

        fn make_deep_tree(
            st: &mut TypedStage,
            depth: usize,
            bool_ty: TypeId,
            s_ty: TypeId,
            s_a: SymbolId,
            s_b: SymbolId,
        ) -> HirExprId {
            if depth == 0 {
                return add_expr(st, HirExprKind::Symbol(s_a), s_ty);
            }
            let cond = add_expr(st, HirExprKind::Const(ConstValue::Bool(true)), bool_ty);
            let l = make_deep_tree(st, depth - 1, bool_ty, s_ty, s_a, s_b);
            let r = make_deep_tree(st, depth - 1, bool_ty, s_ty, s_b, s_a);
            add_expr(
                st,
                HirExprKind::Ternary {
                    cond,
                    then_expr: l,
                    else_expr: r,
                },
                s_ty,
            )
        }

        let wide_tree = make_deep_tree(&mut st, 7, bool_ty, s_ty, s_a, s_b);
        let uv0 = add_expr(&mut st, HirExprKind::ZeroValue, vec2_ty);
        let fixed_arg = add_expr(&mut st, HirExprKind::Symbol(s_b), s_ty);
        let wide_call = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::User(helper_id),
                args: vec![wide_tree, uv0, fixed_arg],
            },
            vec4_ty,
        );
        let builtin_call = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Texture),
                args: vec![wide_tree, uv0],
            },
            vec4_ty,
        );
        let st_call = add_stmt(&mut st, HirStmtKind::Expr(wide_call));
        let direct_stmt = add_stmt(&mut st, HirStmtKind::Expr(builtin_call));
        let main = add_main(&mut st, vec![st_call, direct_stmt], true);

        let tight_limits = Limits {
            max_parse_depth: 4,
            ..Limits::default()
        };
        let (_, _, _, tight_diags) = run_pass(
            vec![(StageKind::Fragment, st.clone())],
            &env,
            &tight_limits,
            None,
        );
        assert_eq!(
            tight_diags
                .as_slice()
                .iter()
                .filter(|d| d.code == DiagCode::ParseDepthExceeded)
                .count(),
            1,
            "{:?}",
            tight_diags.as_slice()
        );

        let first_axis = make_deep_tree(&mut st, 4, bool_ty, s_ty, s_a, s_b);
        let second_axis = make_deep_tree(&mut st, 4, bool_ty, s_ty, s_b, s_a);
        let first_span = Span::new(10, 40);
        let second_span = Span::new(45, 75);
        st.exprs.get_mut(first_axis).span = first_span;
        st.exprs.get_mut(second_axis).span = second_span;
        let product_call = add_expr_at(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::User(helper_id),
                args: vec![first_axis, uv0, second_axis],
            },
            vec4_ty,
            Span::new(1, 76),
        );
        let product_stmt = add_stmt(&mut st, HirStmtKind::Expr(product_call));
        st.functions.get_mut(main).body.push(product_stmt);

        let (prog, _, _, diags) = run_pass(vec![(StageKind::Fragment, st)], &env, &limits, None);
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedFeature
                    && d.message.contains("dispatch branches")),
            "expected UnsupportedFeature for dispatch branch overflow, got {:?}",
            diags.as_slice()
        );
        let product_diag = diags
            .as_slice()
            .iter()
            .find(|d| d.message.starts_with("conditional sampler call `"))
            .expect("expected the sampler argument diagnostic for the selector product");
        assert_eq!(product_diag.code, DiagCode::UnsupportedFeature);
        assert_eq!(product_diag.span, Some(second_span));
        assert!(
            product_diag
                .message
                .ends_with("exceeds maximum 64 dispatch branches")
        );

        let frag = &prog.stages[&StageKind::Fragment];
        assert!(
            !frag
                .functions
                .iter()
                .any(|(_, f)| f.name.starts_with("__sampler_call_dispatch_"))
        );
        for call in [wide_call, builtin_call, product_call] {
            assert!(matches!(frag.exprs.get(call).kind, HirExprKind::ZeroValue));
        }
    }

    #[test]
    fn sampler_purity_allows_pure_math_and_sequences_but_keeps_memory_reads_in_selectors() {
        let kind = StageKind::Compute;
        let mut st = empty_stage(kind);
        let bool_ty = st.types.scalar(ScalarTy::Bool);
        let i32_ty = st.types.scalar(ScalarTy::I32);
        let uv_ty = st.types.vec(ScalarTy::F32, VecSize::Two);
        let color_ty = st.types.vec(ScalarTy::F32, VecSize::Four);
        let tex_a = add_combined_sampler(
            &mut st,
            "texA",
            ImageDim::D2,
            false,
            false,
            false,
            SampledKind::Float,
        );
        let tex_b = add_combined_sampler(
            &mut st,
            "texB",
            ImageDim::D2,
            false,
            false,
            false,
            SampledKind::Float,
        );
        let sampler_ty = st.symbols.symbols.get(tex_a).ty;
        let tex_a = add_expr(&mut st, HirExprKind::Symbol(tex_a), sampler_ty);
        let tex_b = add_expr(&mut st, HirExprKind::Symbol(tex_b), sampler_ty);
        let uv = add_expr(&mut st, HirExprKind::ZeroValue, uv_ty);

        let one = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(1)), i32_ty);
        let abs = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Abs),
                args: vec![one],
            },
            i32_ty,
        );
        let math = add_expr(
            &mut st,
            HirExprKind::Binary {
                op: BinaryOp::Eq,
                lhs: abs,
                rhs: one,
            },
            bool_ty,
        );
        let pure_seq = add_expr(&mut st, HirExprKind::Sequence(vec![one, math]), bool_ty);

        let volatile_sym = add_global(&mut st, "flag", bool_ty, SymbolKind::GlobalPrivate);
        st.symbols.symbols.get_mut(volatile_sym).memory.volatile = true;
        let volatile_read = add_expr(&mut st, HirExprKind::Symbol(volatile_sym), bool_ty);
        let shared_sym = add_global(&mut st, "sharedFlag", bool_ty, SymbolKind::WorkgroupShared);
        let shared_read = add_expr(&mut st, HirExprKind::Symbol(shared_sym), bool_ty);

        let mut body = Vec::new();
        let mut calls = Vec::new();
        for (cond, else_expr) in [
            (math, tex_b),
            (pure_seq, tex_b),
            (volatile_read, tex_a),
            (shared_read, tex_b),
            (math, tex_a),
        ] {
            let sampler = add_expr(
                &mut st,
                HirExprKind::Ternary {
                    cond,
                    then_expr: tex_a,
                    else_expr,
                },
                sampler_ty,
            );
            let call = add_expr(
                &mut st,
                HirExprKind::Call {
                    target: CallTarget::Builtin(BuiltinFn::Texture),
                    args: vec![sampler, uv],
                },
                color_ty,
            );
            body.push(add_stmt(&mut st, HirStmtKind::Expr(call)));
            calls.push(call);
        }
        add_main(&mut st, body, true);
        let (program, _, _, diags) = run_pass(
            vec![(kind, st)],
            &Environment::default(),
            &Limits::default(),
            None,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        let stage = &program.stages[&kind];
        for (&call, expected_cond) in calls[..2].iter().zip([math, pure_seq]) {
            let HirExprKind::Ternary {
                cond,
                then_expr,
                else_expr,
            } = stage.exprs.get(call).kind
            else {
                panic!("effect-free test should select between samples directly");
            };
            assert_eq!(cond, expected_cond);
            for branch in [then_expr, else_expr] {
                let HirExprKind::SampleImage {
                    texture, sampler, ..
                } = stage.exprs.get(branch).kind
                else {
                    panic!("selected branch should contain a sample");
                };
                assert!(matches!(
                    stage.exprs.get(texture).kind,
                    HirExprKind::Symbol(_)
                ));
                assert!(matches!(
                    stage.exprs.get(sampler).kind,
                    HirExprKind::Symbol(_)
                ));
            }
        }
        for (&call, cond) in calls[2..4].iter().zip([volatile_read, shared_read]) {
            let HirExprKind::Call {
                target: CallTarget::User(helper),
                args,
            } = &stage.exprs.get(call).kind
            else {
                panic!("memory read must stay in a dispatch selector");
            };
            assert!(
                stage
                    .functions
                    .get(*helper)
                    .name
                    .starts_with("__sampler_dispatch_")
            );
            assert!(matches!(
                stage.exprs.get(args[0]).kind,
                HirExprKind::Ternary { cond: actual, .. } if actual == cond
            ));
        }
        assert!(matches!(
            stage.exprs.get(calls[4]).kind,
            HirExprKind::SampleImage { .. }
        ));
    }

    #[test]
    fn lowers_conditional_sampler_special_modes() {
        let src = r#"
#version 450 core
uniform sampler2D shadowtex0;
uniform sampler2D colortex0;
uniform sampler2D normals;
uniform isampler2D intTexA;
uniform isampler2D intTexB;
uniform isamplerBuffer bufA;
uniform isamplerBuffer bufB;
uniform int selector;

layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 fragColor;

vec4 sampleAny(sampler2D s, vec2 uv) {
    return texture(s, uv);
}

void main() {
    bool c = selector != 0;
    vec4 d0 = texture(c ? shadowtex0 : colortex0, v_uv);
    vec4 d1 = sampleAny(c ? shadowtex0 : colortex0, v_uv);
    vec4 p0 = texture(c ? normals : colortex0, v_uv);
    ivec4 i0 = textureLod(c ? intTexA : intTexB, v_uv, 0.0);
    ivec4 b0 = texelFetch(c ? bufA : bufB, 0);
    int bs = textureSize(c ? bufA : bufB);
    fragColor = d0 + d1 + p0 + vec4(i0) + vec4(b0) + vec4(float(bs));
}
"#;
        let mut env = Environment::default();
        env.uniforms.pack_loose_into = Some(LooseUniformPackConfig {
            block_name: "Globals".to_owned(),
            set: 0,
            binding: 0,
            prefix_fields: vec![PrefixUniformField {
                name: "depth_linear_flags".to_owned(),
                ty: ValueTy::Vec(ScalarTy::F32, VecSize::Four),
            }],
            required_fields: Vec::new(),
            bool_as_i32: true,
        });
        env.samplers.dynamic_set = 1;
        env.samplers.dynamic_first_binding = 0;
        env.samplers.depth_filter_rules.push(DepthFilterRule {
            sampler_name: "shadowtex0".to_owned(),
            flag_uniform: "depth_linear_flags".to_owned(),
            flag_component: 0,
        });
        env.samplers.paged_maps.push(PagedMapRule {
            sampler_name: "normals".to_owned(),
            atlas_sampler: "colortex0".to_owned(),
            helper_fn: "__paged_normals".to_owned(),
        });

        let compiled = compile_stage(
            StageKind::Fragment,
            "test.glsl",
            src,
            &env,
            &Limits::default(),
        );
        validate_compiled_program(&compiled, BackendCheckOpts::default());
    }

    #[test]
    fn diagnoses_unlowerable_sampler_expressions_and_leaves_no_combined_sampler() {
        let mut st = empty_stage(StageKind::Fragment);
        let bool_ty = st.types.intern(Type::Scalar(ScalarTy::Bool));
        let i32_ty = st.types.intern(Type::Scalar(ScalarTy::I32));
        let vec2_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let vec4_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let s_a = add_combined_sampler(
            &mut st,
            "texA",
            ImageDim::D2,
            false,
            false,
            false,
            SampledKind::Float,
        );
        let s_b = add_combined_sampler(
            &mut st,
            "texB",
            ImageDim::D2,
            false,
            false,
            false,
            SampledKind::Float,
        );
        let s_ty = st.symbols.symbols.get(s_a).ty;
        let arr_ty = st.types.intern(Type::Array {
            elem: s_ty,
            size: ArraySize::Constant(2),
            stride: None,
        });
        let arr_sym = add_global(&mut st, "samplers", arr_ty, SymbolKind::CombinedSampler);
        let idx_sym = add_symbol(&mut st, "idx", i32_ty, SymbolKind::Local);
        let e_arr = add_expr(&mut st, HirExprKind::Symbol(arr_sym), arr_ty);
        let e_idx = add_expr(&mut st, HirExprKind::Symbol(idx_sym), i32_ty);
        let e_indexed = add_expr(
            &mut st,
            HirExprKind::Index {
                base: e_arr,
                index: e_idx,
            },
            s_ty,
        );
        let e_uv = add_expr(&mut st, HirExprKind::ZeroValue, vec2_ty);
        let call_indexed = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Texture),
                args: vec![e_indexed, e_uv],
            },
            vec4_ty,
        );

        let e_cond = add_expr(&mut st, HirExprKind::Const(ConstValue::Bool(true)), bool_ty);
        let e_sa = add_expr(&mut st, HirExprKind::Symbol(s_a), s_ty);
        let e_sb = add_expr(&mut st, HirExprKind::Symbol(s_b), s_ty);
        let unconsumed_tern = add_expr(
            &mut st,
            HirExprKind::Ternary {
                cond: e_cond,
                then_expr: e_sa,
                else_expr: e_sb,
            },
            s_ty,
        );

        let st0 = add_stmt(&mut st, HirStmtKind::Expr(call_indexed));
        let st1 = add_stmt(&mut st, HirStmtKind::Expr(unconsumed_tern));
        let main_id = add_main(&mut st, vec![st0, st1], true);

        let env = Environment::default();
        let limits = Limits::default();
        let (prog, _, _, diags) = run_pass(vec![(StageKind::Fragment, st)], &env, &limits, None);

        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedFeature
                    && d.message.contains("samplers[idx]")),
            "expected UnsupportedFeature mentioning samplers[idx], got {:?}",
            diags.as_slice()
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedFeature && d.message.contains("unconsumed")),
            "expected UnsupportedFeature for unconsumed ternary, got {:?}",
            diags.as_slice()
        );

        let frag = &prog.stages[&StageKind::Fragment];
        assert!(matches!(
            frag.exprs.get(call_indexed).kind,
            HirExprKind::ZeroValue
        ));
        assert!(matches!(
            frag.exprs.get(unconsumed_tern).kind,
            HirExprKind::ZeroValue
        ));
        assert!(!contains_combined_sampler(
            &frag.types,
            frag.exprs.get(unconsumed_tern).ty
        ));

        // Verify no live expression in main still calls a texture builtin or has CombinedSampler type.
        let live_exprs = collect_stmt_exprs(
            frag,
            &frag.functions.get(main_id).body,
            VisitOpts::default(),
        )
        .expect("walk live exprs");
        for eid in live_exprs {
            let e = frag.exprs.get(eid);
            assert!(
                !contains_combined_sampler(&frag.types, e.ty),
                "CombinedSampler leaked in live expr {eid:?}: {:?}",
                e.kind
            );
            assert!(
                !matches!(
                    e.kind,
                    HirExprKind::Call {
                        target: CallTarget::Builtin(b),
                        ..
                    } if b.is_texture_builtin()
                ),
                "unlowered texture builtin leaked in live expr {eid:?}: {:?}",
                e.kind
            );
        }
    }

    fn add_uniform_block_field(
        stage: &mut TypedStage,
        block_name: &str,
        field_name: &str,
        field_ty: TypeId,
    ) -> SymbolId {
        let struct_ty = stage.types.intern(Type::Struct(StructDef {
            name: Some(block_name.to_owned()),
            fields: vec![make_field(field_name, field_ty, Some(0))],
            layout: Some(LayoutRule::Std140),
            size: 16,
            align: 16,
            is_interface_block: true,
        }));
        let block_sym = add_global(
            stage,
            block_name,
            struct_ty,
            SymbolKind::UniformBlock {
                block_name: block_name.to_owned(),
            },
        );
        let binding = &mut stage.symbols.symbols.get_mut(block_sym).binding;
        binding.set = Some(0);
        binding.binding = Some(0);
        block_sym
    }

    #[test]
    fn rejects_shadow_nonzero_lod_grad_and_non_fragment_bias() {
        let mut env = Environment::default();
        env.samplers.dynamic_set = 1;
        env.samplers.dynamic_first_binding = 0;

        let shadow_lod_nonzero = r#"
#version 450 core
uniform sampler2DShadow sh;
layout(location = 0) in vec3 uvc;
layout(location = 0) out float o;
void main() {
    o = textureLod(sh, uvc, 2.0);
}
"#;
        let err = try_compile_stage(
            StageKind::Fragment,
            "test.glsl",
            shadow_lod_nonzero,
            &env,
            &Limits::default(),
        )
        .expect_err("expected compile_program to fail with error");
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedFeature && d.line == 7),
            "expected UnsupportedFeature at line 7, got {:#?}",
            err.diagnostics
        );

        let shadow_grad = r#"
#version 450 core
uniform sampler2DShadow sh;
layout(location = 0) in vec3 uvc;
layout(location = 0) out float o;
void main() {
    o = textureGrad(sh, uvc, vec2(0.01), vec2(0.01));
}
"#;
        let err = try_compile_stage(
            StageKind::Fragment,
            "test.glsl",
            shadow_grad,
            &env,
            &Limits::default(),
        )
        .expect_err("expected compile_program to fail with error");
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedFeature && d.line == 7),
            "expected UnsupportedFeature at line 7, got {:#?}",
            err.diagnostics
        );

        let shadow_bias = r#"
#version 450 core
uniform sampler2DShadow sh;
layout(location = 0) in vec3 uvc;
layout(location = 0) out float o;
void main() {
    o = texture(sh, uvc, 1.0);
}
"#;
        let err = try_compile_stage(
            StageKind::Fragment,
            "test.glsl",
            shadow_bias,
            &env,
            &Limits::default(),
        )
        .expect_err("expected compile_program to fail with error");
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedFeature && d.line == 7),
            "expected UnsupportedFeature at line 7, got {:#?}",
            err.diagnostics
        );

        let vert_bias = r#"
#version 450 core
uniform sampler2D tex;
void main() {
    gl_Position = texture(tex, vec2(0.5), 1.0);
}
"#;
        let err = try_compile_stage(
            StageKind::Vertex,
            "test.glsl",
            vert_bias,
            &env,
            &Limits::default(),
        )
        .expect_err("expected compile_program to fail with error");
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.severity == Severity::Error && d.line == 5),
            "expected error for non-fragment bias at line 5, got {:#?}",
            err.diagnostics
        );

        // Exact 0.0 LOD on a shadow sampler maps without loss to SampleLod::Zero.
        let shadow_lod_zero = r#"
#version 450 core
uniform sampler2DShadow sh;
layout(location = 0) in vec3 uvc;
layout(location = 0) out float o;
void main() {
    o = textureLod(sh, uvc, 0.0);
}
"#;
        let compiled = compile_stage(
            StageKind::Fragment,
            "test.glsl",
            shadow_lod_zero,
            &env,
            &Limits::default(),
        );
        validate_compiled_program(&compiled, BackendCheckOpts::default());
    }

    #[test]
    fn rejects_explicit_lod_grad_bias_on_paged_depth_and_integer_samplers() {
        let mut env = Environment::default();
        env.uniforms.pack_loose_into = Some(LooseUniformPackConfig {
            block_name: "Globals".to_owned(),
            set: 0,
            binding: 0,
            prefix_fields: vec![PrefixUniformField {
                name: "depth_linear_flags".to_owned(),
                ty: ValueTy::Vec(ScalarTy::F32, VecSize::Four),
            }],
            required_fields: Vec::new(),
            bool_as_i32: true,
        });
        env.samplers.dynamic_set = 1;
        env.samplers.dynamic_first_binding = 0;
        env.samplers.depth_filter_rules.push(DepthFilterRule {
            sampler_name: "shadowtex0".to_owned(),
            flag_uniform: "depth_linear_flags".to_owned(),
            flag_component: 0,
        });
        env.samplers.paged_maps.push(PagedMapRule {
            sampler_name: "normals".to_owned(),
            atlas_sampler: "colortex0".to_owned(),
            helper_fn: "__paged_normals".to_owned(),
        });

        let paged_lod = r#"
#version 450 core
uniform sampler2D normals;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o;
void main() {
    o = textureLod(normals, v_uv, 3.0);
}
"#;
        let err = try_compile_stage(
            StageKind::Fragment,
            "test.glsl",
            paged_lod,
            &env,
            &Limits::default(),
        )
        .expect_err("expected compile_program to fail with error");
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedFeature
                    && d.message.contains("normals")
                    && d.line == 7),
            "expected UnsupportedFeature for paged lod, got {:#?}",
            err.diagnostics
        );

        let depth_lod = r#"
#version 450 core
uniform sampler2D shadowtex0;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o;
void main() {
    o = textureLod(shadowtex0, v_uv, 2.0);
}
"#;
        let err = try_compile_stage(
            StageKind::Fragment,
            "test.glsl",
            depth_lod,
            &env,
            &Limits::default(),
        )
        .expect_err("expected compile_program to fail with error");
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedFeature
                    && d.message.contains("shadowtex0")
                    && d.line == 7),
            "expected UnsupportedFeature for depth lod, got {:#?}",
            err.diagnostics
        );

        let poly_depth_lod = r#"
#version 450 core
uniform sampler2D shadowtex0;
uniform sampler2D colortex0;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o;
vec4 sampleLod(sampler2D s, vec2 uv) {
    return textureLod(s, uv, 2.0);
}
void main() {
    o = sampleLod(shadowtex0, v_uv) + sampleLod(colortex0, v_uv);
}
"#;
        let err = try_compile_stage(
            StageKind::Fragment,
            "test.glsl",
            poly_depth_lod,
            &env,
            &Limits::default(),
        )
        .expect_err("expected compile_program to fail with error");
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedFeature && d.line == 8),
            "expected UnsupportedFeature for polymorphic depth lod, got {:#?}",
            err.diagnostics
        );

        // Exact 0.0 LOD on paged and depth-filtered samplers succeeds and validates.
        let lod_zero_ok = r#"
#version 450 core
uniform sampler2D shadowtex0;
uniform sampler2D normals;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o;
void main() {
    o = textureLod(shadowtex0, v_uv, 0.0) + textureLod(normals, v_uv, 0.0);
}
"#;
        let compiled = compile_stage(
            StageKind::Fragment,
            "test.glsl",
            lod_zero_ok,
            &env,
            &Limits::default(),
        );
        validate_compiled_program(&compiled, BackendCheckOpts::default());
    }

    #[test]
    fn lowers_integer_sampler_lod_bias_grad_offset_proj_and_non_fragment() {
        let mut env = Environment::default();
        env.uniforms.pack_loose_into = Some(LooseUniformPackConfig {
            block_name: "Globals".to_owned(),
            set: 0,
            binding: 0,
            prefix_fields: Vec::new(),
            required_fields: Vec::new(),
            bool_as_i32: true,
        });
        env.samplers.dynamic_set = 1;
        env.samplers.dynamic_first_binding = 0;

        // Fragment shader exercising auto/bias/explicit LOD, gradients, offsets, projective, 2DArray, 3D, and conditional integer samplers.
        let frag_src = r#"
#version 450 core
uniform isampler2D itex;
uniform isampler2D itex2;
uniform usampler2D utex;
uniform isampler2DArray iarr;
uniform isampler3D i3d;
uniform int selector;

layout(location = 0) in vec2 v_uv;
layout(location = 0) out ivec4 fragColor;

void main() {
    bool c = selector != 0;
    ivec4 a = texture(itex, v_uv);
    ivec4 b = texture(itex, v_uv, 0.5);
    ivec4 b_off = textureOffset(itex, v_uv, ivec2(1, -1), 0.5);
    ivec4 b_proj = textureProj(itex, vec3(v_uv, 2.0), 0.25);
    ivec4 l = textureLod(itex, v_uv, 2.0);
    ivec4 l_off = textureLodOffset(itex, v_uv, 1.4, ivec2(1, 0));
    ivec4 l_proj = textureProjLod(itex, vec3(v_uv, 2.0), 1.6);
    ivec4 g = textureGrad(itex, v_uv, vec2(0.02, 0.0), vec2(0.0, 0.02));
    ivec4 g_off = textureGradOffset(itex, v_uv, vec2(0.02, 0.0), vec2(0.0, 0.02), ivec2(-1, 1));
    ivec4 g_proj = textureProjGrad(itex, vec3(v_uv, 2.0), vec2(0.02, 0.0), vec2(0.0, 0.02));
    ivec4 arr_g = textureGrad(iarr, vec3(v_uv, 1.0), vec2(0.01, 0.0), vec2(0.0, 0.01));
    ivec4 d3_l = textureLod(i3d, vec3(v_uv, 0.5), 1.0);
    ivec4 cond_b = texture(c ? itex : itex2, v_uv, 0.5);
    ivec4 cond_g = textureGrad(c ? itex : itex2, v_uv, vec2(0.01, 0.0), vec2(0.0, 0.01));
    uvec4 u = texture(utex, v_uv);
    fragColor = a + b + b_off + b_proj + l + l_off + l_proj + g + g_off + g_proj
        + arr_g + d3_l + cond_b + cond_g + ivec4(u);
}
"#;
        let compiled_frag = compile_stage(
            StageKind::Fragment,
            "test.glsl",
            frag_src,
            &env,
            &Limits::default(),
        );
        validate_compiled_program(&compiled_frag, BackendCheckOpts::default());

        // Non-zero explicit LOD must read the rounded/clamped LOD level, not hardcoded level 0.
        let lod_only_src = r#"
#version 450 core
uniform isampler2D itex;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out ivec4 fragColor;
void main() {
    fragColor = textureLod(itex, v_uv, 2.0);
}
"#;
        let compiled_lod = compile_stage(
            StageKind::Fragment,
            "test.glsl",
            lod_only_src,
            &env,
            &Limits::default(),
        );
        validate_compiled_program(&compiled_lod, BackendCheckOpts::default());
        let lod_mod = &compiled_lod.stages[&StageKind::Fragment].module;
        let int_lod_fn = lod_mod
            .functions
            .iter()
            .find_map(|(_, f)| {
                f.name
                    .as_deref()
                    .filter(|n| n.starts_with("__int_tex_i2d_lod"))
                    .map(|_| f)
            })
            .expect("expected __int_tex_i2d_lod helper");
        let has_ceil = int_lod_fn.expressions.iter().any(|(_, e)| {
            matches!(
                e,
                naga::Expression::Math {
                    fun: naga::MathFunction::Ceil,
                    ..
                }
            )
        });
        assert!(
            has_ceil,
            "expected OpenGL nearest-mip Ceil rounding in __int_tex_i2d_lod"
        );
        let load_level = int_lod_fn
            .expressions
            .iter()
            .find_map(|(_, e)| match *e {
                naga::Expression::ImageLoad { level, .. } => level,
                _ => None,
            })
            .expect("expected ImageLoad with level in __int_tex_i2d_lod");
        assert!(
            !matches!(
                int_lod_fn.expressions[load_level],
                naga::Expression::Literal(naga::Literal::I32(0))
            ),
            "non-zero explicit LOD must not hardcode level 0"
        );

        // Vertex shader: implicit Auto reads level 0 (no derivatives), while explicit LOD/gradients compute and clamp their mip level.
        let vert_src = r#"
#version 450 core
uniform isampler2D itex;
void main() {
    ivec4 base_read = texture(itex, vec2(0.5));
    ivec4 lod_read = textureLod(itex, vec2(0.5), 2.0);
    ivec4 grad_read = textureGrad(itex, vec2(0.5), vec2(0.02, 0.0), vec2(0.0, 0.02));
    gl_Position = vec4(base_read + lod_read + grad_read);
}
"#;
        let compiled_vert = compile_stage(
            StageKind::Vertex,
            "test.glsl",
            vert_src,
            &env,
            &Limits::default(),
        );
        validate_compiled_program(&compiled_vert, BackendCheckOpts::default());

        // Integer cube textures still cannot be lowered to ImageLoad and must emit UnsupportedFeature.
        let cube_src = r#"
#version 450 core
uniform isamplerCube icube;
layout(location = 0) in vec3 v_dir;
layout(location = 0) out ivec4 fragColor;
void main() {
    fragColor = texture(icube, v_dir);
}
"#;
        let err = try_compile_stage(
            StageKind::Fragment,
            "test.glsl",
            cube_src,
            &env,
            &Limits::default(),
        )
        .expect_err("expected compile_program to fail with error");
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedFeature && d.line == 7),
            "expected UnsupportedFeature for integer cube sampling, got {:#?}",
            err.diagnostics
        );
    }

    #[test]
    fn rejects_missing_depth_flag_uniform_and_invalid_component() {
        let src = r#"
#version 450 core
uniform sampler2D shadowtex0;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o;
void main() {
    o = texture(shadowtex0, v_uv);
}
"#;
        let mut env_missing = Environment::default();
        env_missing.samplers.dynamic_set = 1;
        env_missing.samplers.dynamic_first_binding = 0;
        env_missing
            .samplers
            .depth_filter_rules
            .push(DepthFilterRule {
                sampler_name: "shadowtex0".to_owned(),
                flag_uniform: "missing_flags".to_owned(),
                flag_component: 0,
            });
        let err = try_compile_stage(
            StageKind::Fragment,
            "test.glsl",
            src,
            &env_missing,
            &Limits::default(),
        )
        .expect_err("expected compile_program to fail with error");
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::UndeclaredResource
                    && d.message.contains("missing_flags")
                    && d.line == 7),
            "expected UndeclaredResource for missing_flags, got {:#?}",
            err.diagnostics
        );

        let mut env_oob = Environment::default();
        env_oob.uniforms.pack_loose_into = Some(LooseUniformPackConfig {
            block_name: "Globals".to_owned(),
            set: 0,
            binding: 0,
            prefix_fields: vec![PrefixUniformField {
                name: "depth_flags".to_owned(),
                ty: ValueTy::Vec(ScalarTy::F32, VecSize::Two),
            }],
            required_fields: Vec::new(),
            bool_as_i32: true,
        });
        env_oob.samplers.dynamic_set = 1;
        env_oob.samplers.dynamic_first_binding = 0;
        env_oob.samplers.depth_filter_rules.push(DepthFilterRule {
            sampler_name: "shadowtex0".to_owned(),
            flag_uniform: "depth_flags".to_owned(),
            flag_component: 3,
        });
        let err = try_compile_stage(
            StageKind::Fragment,
            "test.glsl",
            src,
            &env_oob,
            &Limits::default(),
        )
        .expect_err("expected compile_program to fail with error");
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::ComponentOverflow
                    && d.message.contains("depth_flags")
                    && d.line == 7),
            "expected ComponentOverflow for depth_flags component 3, got {:#?}",
            err.diagnostics
        );
    }

    #[test]
    fn rejects_non_fragment_query_lod_and_oob_const_gather_component() {
        // Direct HIR test: TextureQueryLod in vertex stage emits UnsupportedFeature (no vec2(0.0) fallback).
        let mut st = empty_stage(StageKind::Vertex);
        let vec2_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let s_tex = add_combined_sampler(
            &mut st,
            "tex0",
            ImageDim::D2,
            false,
            false,
            false,
            SampledKind::Float,
        );
        let s_ty = st.symbols.symbols.get(s_tex).ty;
        let e_s = add_expr(&mut st, HirExprKind::Symbol(s_tex), s_ty);
        let e_uv = add_expr(&mut st, HirExprKind::ZeroValue, vec2_ty);
        let call_qlod = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::TextureQueryLod),
                args: vec![e_s, e_uv],
            },
            vec2_ty,
        );
        let stmt = add_stmt(&mut st, HirStmtKind::Expr(call_qlod));
        add_main(&mut st, vec![stmt], true);

        let env = Environment::default();
        let limits = Limits::default();
        let (_, _, _, diags) = run_pass(vec![(StageKind::Vertex, st)], &env, &limits, None);
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UnsupportedFeature
                    && d.message.contains("textureQueryLod")),
            "expected UnsupportedFeature for non-fragment textureQueryLod, got {:?}",
            diags.as_slice()
        );

        // Out-of-range compile-time constant component on textureGather emits ComponentOverflow.
        let src_oob_gather = r#"
#version 450 core
uniform sampler2D tex;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 o;
void main() {
    o = textureGather(tex, v_uv, 4);
}
"#;
        let err = try_compile_stage(
            StageKind::Fragment,
            "test.glsl",
            src_oob_gather,
            &env,
            &Limits::default(),
        )
        .expect_err("expected compile_program to fail with error");
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::ComponentOverflow && d.line == 7),
            "expected ComponentOverflow for textureGather comp 4 at line 7, got {:#?}",
            err.diagnostics
        );
    }

    #[test]
    fn rejects_excessive_stmt_and_expr_nesting_depth_without_stack_overflow() {
        let limits = Limits {
            max_parse_depth: 16,
            ..Limits::default()
        };
        let depth = max_lower_depth(&limits) + 64;
        let env = Environment::default();

        // Deeply nested statement blocks exceeding `max_lower_depth`.
        let mut st_stmt = empty_stage(StageKind::Fragment);
        st_stmt.source_map = make_source_map("deep_stmt.glsl", &[(0, 64, 17, 3)]);
        let deep_span = Span::new(0, 4);
        let mut cur_stmt = add_stmt_at(&mut st_stmt, HirStmtKind::Empty, deep_span);
        for _ in 0..depth {
            cur_stmt = add_stmt_at(&mut st_stmt, HirStmtKind::Block(vec![cur_stmt]), deep_span);
        }
        add_main(&mut st_stmt, vec![cur_stmt], true);

        let (_, _, _, diags_stmt) =
            run_pass(vec![(StageKind::Fragment, st_stmt)], &env, &limits, None);
        assert!(
            diags_stmt
                .as_slice()
                .iter()
                .any(|d| d.severity == Severity::Error
                    && d.code == DiagCode::ParseDepthExceeded
                    && d.line == 17),
            "expected ParseDepthExceeded at line 17 for deep statements, got {:?}",
            diags_stmt.as_slice()
        );

        // Deeply nested unary expressions exceeding `max_lower_depth`.
        let mut st_expr = empty_stage(StageKind::Fragment);
        st_expr.source_map = make_source_map("deep_expr.glsl", &[(0, 64, 29, 5)]);
        let i32_ty = st_expr.types.intern(Type::Scalar(ScalarTy::I32));
        let mut cur_expr = add_expr_at(
            &mut st_expr,
            HirExprKind::Const(ConstValue::I32(1)),
            i32_ty,
            deep_span,
        );
        for _ in 0..depth {
            cur_expr = add_expr_at(
                &mut st_expr,
                HirExprKind::Unary {
                    op: UnaryOp::Plus,
                    operand: cur_expr,
                },
                i32_ty,
                deep_span,
            );
        }
        let root_stmt = add_stmt_at(&mut st_expr, HirStmtKind::Expr(cur_expr), deep_span);
        add_main(&mut st_expr, vec![root_stmt], true);

        let (_, _, _, diags_expr) =
            run_pass(vec![(StageKind::Fragment, st_expr)], &env, &limits, None);
        assert!(
            diags_expr
                .as_slice()
                .iter()
                .any(|d| d.severity == Severity::Error
                    && d.code == DiagCode::ParseDepthExceeded
                    && d.line == 29),
            "expected ParseDepthExceeded at line 29 for deep expressions, got {:?}",
            diags_expr.as_slice()
        );
    }

    #[test]
    fn folds_binary_const_expr_texture_offset_via_shared_const_eval() {
        // Direct HIR test: textureOffset(tex, uv, ivec2(1 + 1, 0)) must fold to SampleImage offset Some(ivec2(2, 0)).
        let mut st = empty_stage(StageKind::Fragment);
        let i32_ty = st.types.intern(Type::Scalar(ScalarTy::I32));
        let vec2_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let ivec2_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        });
        let vec4_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let tex_sym = add_combined_sampler(
            &mut st,
            "tex0",
            ImageDim::D2,
            false,
            false,
            false,
            SampledKind::Float,
        );
        let s_ty = st.symbols.symbols.get(tex_sym).ty;
        let e_tex = add_expr(&mut st, HirExprKind::Symbol(tex_sym), s_ty);
        let e_uv = add_expr(&mut st, HirExprKind::ZeroValue, vec2_ty);
        let c1_a = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(1)), i32_ty);
        let c1_b = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(1)), i32_ty);
        let one_plus_one = add_expr(
            &mut st,
            HirExprKind::Binary {
                op: BinaryOp::Add,
                lhs: c1_a,
                rhs: c1_b,
            },
            i32_ty,
        );
        let c0 = add_expr(&mut st, HirExprKind::Const(ConstValue::I32(0)), i32_ty);
        let off_expr = add_expr(
            &mut st,
            HirExprKind::Compose {
                ty: ivec2_ty,
                components: vec![one_plus_one, c0],
            },
            ivec2_ty,
        );
        let call_off = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::TextureOffset),
                args: vec![e_tex, e_uv, off_expr],
            },
            vec4_ty,
        );
        let stmt = add_stmt(&mut st, HirStmtKind::Expr(call_off));
        add_main(&mut st, vec![stmt], true);

        let env = Environment::default();
        let limits = Limits::default();
        let tight_limits = Limits {
            max_parse_depth: 1,
            ..Limits::default()
        };
        let (tight_prog, _, _, tight_diags) = run_pass(
            vec![(StageKind::Fragment, st.clone())],
            &env,
            &tight_limits,
            None,
        );
        assert!(!tight_diags.has_errors(), "{:?}", tight_diags.as_slice());
        assert!(matches!(
            tight_prog.stages[&StageKind::Fragment]
                .exprs
                .get(call_off)
                .kind,
            HirExprKind::SampleImage { offset: None, .. }
        ));

        let (prog, _, _, diags) = run_pass(vec![(StageKind::Fragment, st)], &env, &limits, None);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());

        let frag = &prog.stages[&StageKind::Fragment];
        let HirExprKind::SampleImage {
            offset: Some(folded_off),
            ..
        } = frag.exprs.get(call_off).kind
        else {
            panic!(
                "expected SampleImage with constant offset, got {:?}",
                frag.exprs.get(call_off).kind
            );
        };
        assert_eq!(
            frag.exprs.get(folded_off).kind,
            HirExprKind::Const(ConstValue::Composite {
                ty: ivec2_ty,
                elements: vec![ConstValue::I32(2), ConstValue::I32(0)],
            })
        );

        // End-to-end GLSL test for both plain and conditional sampler with binary constant offset.
        let src = r#"
#version 450 core
uniform sampler2D texA;
uniform sampler2D texB;
uniform int selector;
layout(location = 0) in vec2 v_uv;
layout(location = 0) out vec4 fragColor;

void main() {
    bool c = selector != 0;
    vec4 a = textureOffset(texA, v_uv, ivec2(1 + 1, 0));
    vec4 b = textureOffset(c ? texA : texB, v_uv, ivec2(1 + 1, 0));
    fragColor = a + b;
}
"#;
        let mut env_e2e = Environment::default();
        env_e2e.uniforms.pack_loose_into = Some(LooseUniformPackConfig {
            block_name: "Globals".to_owned(),
            set: 0,
            binding: 0,
            prefix_fields: Vec::new(),
            required_fields: Vec::new(),
            bool_as_i32: true,
        });
        env_e2e.samplers.dynamic_set = 1;
        env_e2e.samplers.dynamic_first_binding = 0;

        let compiled = compile_stage(
            StageKind::Fragment,
            "test.glsl",
            src,
            &env_e2e,
            &Limits::default(),
        );
        validate_compiled_program(&compiled, BackendCheckOpts::default());
    }

    #[test]
    fn reachability_follows_entry_call_graph_even_if_flag_unset() {
        let mut st = empty_stage(StageKind::Fragment);
        let vec2_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let vec4_ty = st.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let live_sym = add_combined_sampler(
            &mut st,
            "texLive",
            ImageDim::D2,
            false,
            false,
            false,
            SampledKind::Float,
        );
        let dead_sym = add_combined_sampler(
            &mut st,
            "texDead",
            ImageDim::D2,
            false,
            false,
            false,
            SampledKind::Float,
        );
        let s_ty = st.symbols.symbols.get(live_sym).ty;

        let e_live = add_expr(&mut st, HirExprKind::Symbol(live_sym), s_ty);
        let uv_live = add_expr(&mut st, HirExprKind::ZeroValue, vec2_ty);
        let call_live = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Texture),
                args: vec![e_live, uv_live],
            },
            vec4_ty,
        );
        let ret_live = add_stmt(&mut st, HirStmtKind::Return(Some(call_live)));
        // Mark helper reachable = false to verify LiveFromEntryOrFallback follows the call graph.
        let helper_id = test_add_fn(
            &mut st,
            "helper_unflagged",
            Vec::new(),
            vec4_ty,
            vec![ret_live],
            false,
        );

        let e_dead = add_expr(&mut st, HirExprKind::Symbol(dead_sym), s_ty);
        let uv_dead = add_expr(&mut st, HirExprKind::ZeroValue, vec2_ty);
        let call_dead = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Texture),
                args: vec![e_dead, uv_dead],
            },
            vec4_ty,
        );
        let ret_dead = add_stmt(&mut st, HirStmtKind::Return(Some(call_dead)));
        // Mark dead function reachable = true to verify unreachable functions are excluded.
        let _ = test_add_fn(
            &mut st,
            "dead_flagged",
            Vec::new(),
            vec4_ty,
            vec![ret_dead],
            true,
        );

        let call_helper = add_expr(
            &mut st,
            HirExprKind::Call {
                target: CallTarget::User(helper_id),
                args: Vec::new(),
            },
            vec4_ty,
        );
        let main_stmt = add_stmt(&mut st, HirStmtKind::Expr(call_helper));
        add_main(&mut st, vec![main_stmt], true);

        let env = Environment::default();
        let limits = Limits::default();
        let (prog, refl, _, diags) = run_pass(vec![(StageKind::Fragment, st)], &env, &limits, None);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_eq!(refl.samplers.len(), 1);
        assert_eq!(refl.samplers[0].name, "texLive");
        let frag = &prog.stages[&StageKind::Fragment];
        assert!(matches!(
            frag.exprs.get(call_live).kind,
            HirExprKind::SampleImage { .. }
        ));
    }
}
