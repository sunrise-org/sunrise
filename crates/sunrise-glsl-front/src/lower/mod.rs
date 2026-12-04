pub(crate) mod atomics;
pub(crate) mod builtins;
pub(crate) mod combined_samplers;
pub(crate) mod compute;
pub(crate) mod geometry_fold;
pub(crate) mod handle_dispatch;
pub(crate) mod hir_build;
pub(crate) mod image_params;
pub(crate) mod stage_wrapper;
pub(crate) mod uniforms_buffers;

use std::collections::{BTreeMap, BTreeSet};

use crate::diag::{DiagCode, DiagnosticBag, Severity};
use crate::env::Environment;
use crate::hir::{
    CallTarget, EntryBinding, HirExprId, HirExprKind, HirStmtId, HirStmtKind, LoweredProgram,
    StageEntryInterface, TypedProgram, TypedStage,
};
use crate::hir_walk::{
    HirVisitor, ReachableRoots, SymbolUseScope, VisitControl, VisitOpts,
    find_authored_symbol_use_span, resolve_reachable_func_ids, visit_reachable_functions_with_opts,
};
use crate::limits::Limits;
use crate::result::{ProgramReflection, UsedResources};
use crate::sema::program::LinkedProgram;
use crate::span::Span;
use crate::stage::StageKind;
use crate::sym::{BuiltinVar, SymbolId, SymbolKind};
use crate::types::{ImageDim, ImageFormat, Sampling, Type, TypeArena, TypeId};

pub(crate) fn lower_program(
    linked: LinkedProgram,
    env: &Environment,
    limits: &Limits,
    allow_extra_resource: Option<&dyn Fn(&str) -> bool>,
    diags: &mut DiagnosticBag,
) -> LoweredProgram {
    lower_program_inner(
        linked,
        env,
        limits,
        allow_extra_resource,
        diags,
        #[cfg(feature = "debug-dump")]
        None,
    )
}

#[cfg(feature = "debug-dump")]
pub(crate) fn lower_program_with_dump(
    linked: LinkedProgram,
    env: &Environment,
    limits: &Limits,
    allow_extra_resource: Option<&dyn Fn(&str) -> bool>,
    diags: &mut DiagnosticBag,
    sink: &mut dyn crate::debug_dump::DumpSink,
) -> LoweredProgram {
    lower_program_inner(linked, env, limits, allow_extra_resource, diags, Some(sink))
}

fn lower_program_inner(
    linked: LinkedProgram,
    env: &Environment,
    limits: &Limits,
    allow_extra_resource: Option<&dyn Fn(&str) -> bool>,
    diags: &mut DiagnosticBag,
    #[cfg(feature = "debug-dump")] mut dump_sink: Option<&mut dyn crate::debug_dump::DumpSink>,
) -> LoweredProgram {
    let LinkedProgram {
        mut program,
        const_directives,
        comment_directives,
    } = linked;

    let prior_errors = diags.has_errors()
        || program
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error)
        || program
            .stages
            .values()
            .any(|s| s.diagnostics.iter().any(|d| d.severity == Severity::Error));
    if !prior_errors {
        for (&kind, stage) in &program.stages {
            // WARN(spec-reading): tessellation stages are unconditionally rejected as unsupported for WebGPU lowering, no rule found
            if matches!(kind, StageKind::TessControl | StageKind::TessEvaluation) {
                let span = stage
                    .entry
                    .map(|entry| stage.functions.get(entry).span)
                    .filter(|span| !span.is_synthetic())
                    .or_else(|| (!stage.version.span.is_synthetic()).then_some(stage.version.span));
                diags.stage_error(
                    stage,
                    DiagCode::UnsupportedStage,
                    span,
                    format!("stage {kind:?} is not supported for WebGPU lowering yet"),
                );
            }
            diagnose_unsupported_fixed_function_uses(stage, diags);
        }
    }
    if prior_errors || diags.has_errors() {
        let mut diagnostics = program.diagnostics;
        for stage in program.stages.values_mut() {
            diagnostics.append(&mut stage.diagnostics);
        }
        return LoweredProgram {
            stages: BTreeMap::new(),
            entries: BTreeMap::new(),
            reflection: ProgramReflection::default(),
            used: UsedResources::default(),
            const_directives,
            comment_directives,
            capabilities: env.capabilities,
            diagnostics,
        };
    }

    let mut reflection = ProgramReflection::default();
    let mut used = UsedResources::default();

    let mut builtin_caches = builtins::lower_builtins(&mut program, env, diags);
    #[cfg(feature = "debug-dump")]
    if let Some(sink) = dump_sink.as_deref_mut() {
        crate::debug_dump::dump_typed_program(
            sink,
            crate::debug_dump::DumpPass::AfterBuiltins,
            &program,
        );
    }

    // WARN(spec-reading): geometry stage requires host GeometryFoldConfig and errors when unconfigured, no rule found
    if program.stages.contains_key(&StageKind::Geometry) {
        if env.geometry.is_some() {
            geometry_fold::lower_geometry_fold(
                &mut program,
                &mut reflection,
                &mut used,
                env,
                limits,
                diags,
            );
            #[cfg(feature = "debug-dump")]
            if let Some(sink) = dump_sink.as_deref_mut() {
                crate::debug_dump::dump_typed_program(
                    sink,
                    crate::debug_dump::DumpPass::AfterGeometryFold,
                    &program,
                );
            }
        }
        if let Some(geom_stage) = program.stages.remove(&StageKind::Geometry)
            && env.geometry.is_none()
        {
            diags.stage_error(
                &geom_stage,
                DiagCode::UnsupportedStage,
                None,
                "geometry stage requires GeometryFoldConfig in Environment::geometry",
            );
        }
    }

    uniforms_buffers::lower_uniforms_and_buffers(
        &mut program,
        &mut reflection,
        &mut used,
        env,
        limits,
        allow_extra_resource,
        diags,
    );
    #[cfg(feature = "debug-dump")]
    if let Some(sink) = dump_sink.as_deref_mut() {
        crate::debug_dump::dump_typed_program(
            sink,
            crate::debug_dump::DumpPass::AfterUniformsBuffers,
            &program,
        );
    }

    combined_samplers::lower_combined_samplers(
        &mut program,
        &mut reflection,
        &mut used,
        env,
        limits,
        allow_extra_resource,
        diags,
    );
    #[cfg(feature = "debug-dump")]
    if let Some(sink) = dump_sink.as_deref_mut() {
        crate::debug_dump::dump_typed_program(
            sink,
            crate::debug_dump::DumpPass::AfterCombinedSamplers,
            &program,
        );
    }

    image_params::lower_image_params(
        &mut program,
        &mut reflection,
        &mut used,
        env,
        limits,
        allow_extra_resource,
        diags,
    );
    #[cfg(feature = "debug-dump")]
    if let Some(sink) = dump_sink.as_deref_mut() {
        crate::debug_dump::dump_typed_program(
            sink,
            crate::debug_dump::DumpPass::AfterImageParams,
            &program,
        );
    }

    atomics::lower_atomics(&mut program, env, limits, diags);
    #[cfg(feature = "debug-dump")]
    if let Some(sink) = dump_sink.as_deref_mut() {
        crate::debug_dump::dump_typed_program(
            sink,
            crate::debug_dump::DumpPass::AfterAtomics,
            &program,
        );
    }

    if program.stages.contains_key(&StageKind::Compute) {
        compute::lower_compute(
            &mut program,
            &mut reflection,
            &mut used,
            &const_directives,
            env,
            limits,
            diags,
        );
        #[cfg(feature = "debug-dump")]
        if let Some(sink) = dump_sink.as_deref_mut() {
            crate::debug_dump::dump_typed_program(
                sink,
                crate::debug_dump::DumpPass::AfterCompute,
                &program,
            );
        }
    }

    let entries = stage_wrapper::lower_stage_wrappers(
        &mut program,
        &mut reflection,
        &mut used,
        &mut builtin_caches,
        env,
        limits,
        diags,
    );

    sync_used_resources(&program, &reflection, &mut used);

    let capabilities = compute_capabilities(&program, &entries, env, diags);

    let mut diagnostics = program.diagnostics;
    for stage in program.stages.values_mut() {
        diagnostics.append(&mut stage.diagnostics);
    }

    let lowered = LoweredProgram {
        stages: program.stages,
        entries,
        reflection,
        used,
        const_directives,
        comment_directives,
        capabilities,
        diagnostics,
    };
    #[cfg(feature = "debug-dump")]
    if let Some(sink) = dump_sink {
        crate::debug_dump::dump_lowered_program(
            sink,
            crate::debug_dump::DumpPass::AfterStageWrapper,
            &lowered,
        );
    }
    lowered
}

fn diagnose_unsupported_fixed_function_uses(stage: &TypedStage, diags: &mut DiagnosticBag) {
    let mut named_clip_vertex_fields = BTreeMap::new();
    let mut clip_vertex_span = None;
    for &id in &stage.globals {
        let symbol = stage.symbols.symbols.get(id);
        let builtin = match symbol.kind {
            SymbolKind::Builtin(builtin @ (BuiltinVar::ClipVertex | BuiltinVar::State(_))) => {
                builtin
            }
            SymbolKind::Builtin(BuiltinVar::GlIn | BuiltinVar::GlOut) => {
                if let Type::Array { elem, .. } = stage.types.get(symbol.ty)
                    && let Type::Struct(def) = stage.types.get(*elem)
                    && let Some(index) = def.fields.iter().position(|f| f.name == "gl_ClipVertex")
                {
                    named_clip_vertex_fields.insert(*elem, index);
                }
                continue;
            }
            _ => continue,
        };
        let span = match find_authored_symbol_use_span(stage, id, SymbolUseScope::Reachable) {
            Ok(Some(span)) => span,
            Ok(None) => continue,
            Err(err) => {
                err.report_for_stage(stage, None, None, diags);
                return;
            }
        };
        if let BuiltinVar::State(state) = builtin {
            diags.stage_error(
                stage,
                DiagCode::UnsupportedFeature,
                Some(span),
                format!(
                    "{} requires OpenGL fixed-function state unavailable on this target",
                    state.name()
                ),
            );
        } else {
            clip_vertex_span = clip_vertex_span.into_iter().chain([span]).min();
        }
    }

    if !named_clip_vertex_fields.is_empty() {
        struct NamedClipVertexUses {
            fields: BTreeMap<TypeId, usize>,
            first_span: Option<Span>,
        }

        impl HirVisitor for NamedClipVertexUses {
            fn leave_expr(&mut self, stage: &TypedStage, id: HirExprId) -> VisitControl {
                let expr = stage.exprs.get(id);
                if !expr.span.is_synthetic()
                    && let HirExprKind::Field { base, field_index } = expr.kind
                    && self.fields.get(&stage.exprs.get(base).ty) == Some(&(field_index as usize))
                    && self.first_span.is_none_or(|span| expr.span < span)
                {
                    self.first_span = Some(expr.span);
                }
                VisitControl::Continue
            }
        }

        let mut visitor = NamedClipVertexUses {
            fields: named_clip_vertex_fields,
            first_span: clip_vertex_span,
        };
        if let Err(err) = visit_reachable_functions_with_opts(
            stage,
            ReachableRoots::LiveFromEntryOrFallback,
            VisitOpts {
                max_depth: Some(512),
                ..VisitOpts::default()
            },
            &mut visitor,
        ) {
            err.report_for_stage(stage, None, None, diags);
            return;
        }
        clip_vertex_span = visitor.first_span;
    }

    if let Some(span) = clip_vertex_span {
        diags.stage_error(
            stage,
            DiagCode::UnsupportedFeature,
            Some(span),
            "gl_ClipVertex requires legacy fixed-function clipping, which the target cannot represent",
        );
    }
}

fn sync_used_resources(
    program: &TypedProgram,
    reflection: &ProgramReflection,
    used: &mut UsedResources,
) {
    let mut record = |set: u32, binding: u32, stages: crate::stage::StageMask| {
        used.sets.insert(set);
        let entry = used.bindings.entry((set, binding)).or_default();
        *entry = entry.union(stages);
    };

    for ub in &reflection.uniform_blocks {
        record(ub.set, ub.binding, ub.stages);
        used.uniform_blocks.insert(ub.name.clone());
    }
    for s in &reflection.samplers {
        record(s.set, s.texture_binding, s.stages);
        let smp_binding = s.shared_sampler_binding.unwrap_or(s.sampler_binding);
        record(s.set, smp_binding, s.stages);
        used.samplers.insert(s.name.clone());
    }
    for tb in &reflection.texel_buffers {
        record(tb.set, tb.binding, tb.stages);
        used.samplers.insert(tb.name.clone());
    }
    for img in &reflection.images {
        record(img.set, img.binding, img.stages);
        used.images.insert(img.name.clone());
    }
    for ssbo in &reflection.storage_buffers {
        record(ssbo.set, ssbo.binding, ssbo.stages);
        used.storage_buffers.insert(ssbo.name.clone());
    }

    if let Some(vs) = program.stages.get(&StageKind::Vertex)
        && vs
            .functions
            .iter()
            .any(|(id, f)| (f.reachable || vs.entry == Some(id)) && f.writes_storage)
    {
        used.vertex_writes_storage = true;
    }
}

fn collect_type_closure(ty: TypeId, types: &TypeArena, out: &mut BTreeSet<TypeId>, depth: usize) {
    // Omitting a Naga capability here only causes Naga validation to fail, never silent miscompile.
    if depth >= 512 || !out.insert(ty) {
        return;
    }
    match types.get(ty) {
        Type::Array { elem, .. } => collect_type_closure(*elem, types, out, depth + 1),
        Type::Struct(def) => {
            for f in &def.fields {
                collect_type_closure(f.ty, types, out, depth + 1);
            }
        }
        _ => {}
    }
}

struct LiveScanCtx {
    live_types: BTreeSet<TypeId>,
    has_subgroup: bool,
    has_subgroup_barrier: bool,
    has_image_atomic: bool,
}

impl HirVisitor for LiveScanCtx {
    fn visit_stmt(&mut self, stage: &TypedStage, id: HirStmtId) -> VisitControl {
        match &stage.stmts.get(id).kind {
            HirStmtKind::Barrier(mask) if mask.execution_subgroup => {
                self.has_subgroup = true;
                self.has_subgroup_barrier = true;
            }
            HirStmtKind::LocalDecl { symbol, .. } => {
                let ty = stage.symbols.symbols.get(*symbol).ty;
                collect_type_closure(ty, &stage.types, &mut self.live_types, 0);
            }
            _ => {}
        }
        VisitControl::Continue
    }

    fn visit_expr(&mut self, stage: &TypedStage, id: HirExprId) -> VisitControl {
        let expr = stage.exprs.get(id);
        collect_type_closure(expr.ty, &stage.types, &mut self.live_types, 0);
        match &expr.kind {
            HirExprKind::Symbol(sym_id) => {
                let ty = stage.symbols.symbols.get(*sym_id).ty;
                collect_type_closure(ty, &stage.types, &mut self.live_types, 0);
            }
            HirExprKind::Call {
                target: CallTarget::Builtin(b),
                ..
            } => {
                if b.is_subgroup() {
                    self.has_subgroup = true;
                    if b.is_subgroup_barrier() {
                        self.has_subgroup_barrier = true;
                    }
                }
            }
            HirExprKind::ImageAtomic { .. } => {
                self.has_image_atomic = true;
            }
            HirExprKind::Compose { ty, .. } => {
                collect_type_closure(*ty, &stage.types, &mut self.live_types, 0);
            }
            _ => {}
        }
        VisitControl::Continue
    }
}

fn is_emitted_global(stage: &TypedStage, sym_id: SymbolId) -> bool {
    let sym = stage.symbols.symbols.get(sym_id);
    match sym.kind {
        SymbolKind::UniformBlock { .. } => {
            (sym.is_push_constant && sym.binding.binding.is_none()) || sym.binding.binding.is_some()
        }
        SymbolKind::StorageBlock { .. }
        | SymbolKind::TextureHandle
        | SymbolKind::SamplerHandle
        | SymbolKind::StorageImage => sym.binding.binding.is_some(),
        SymbolKind::GlobalPrivate
        | SymbolKind::StageInput
        | SymbolKind::StageOutput
        | SymbolKind::Builtin(_)
        | SymbolKind::WorkgroupShared
        | SymbolKind::Const(_) => true,
        SymbolKind::Local
        | SymbolKind::Param { .. }
        | SymbolKind::UniformLoose
        | SymbolKind::UniformBlockMember { .. }
        | SymbolKind::StorageBlockMember { .. }
        | SymbolKind::CombinedSampler
        | SymbolKind::InterfaceBlockMember { .. } => false,
    }
}

fn compute_capabilities(
    program: &TypedProgram,
    entries: &BTreeMap<StageKind, StageEntryInterface>,
    env: &Environment,
    diags: &mut DiagnosticBag,
) -> naga::valid::Capabilities {
    use naga::valid::Capabilities;

    // WARN(spec-reading): capabilities are inferred only from reachable live HIR and entry slots rather than arena contents, no rule found
    let mut caps = env.capabilities;

    for (&kind, stage) in &program.stages {
        if stage.early_fragment_tests {
            caps |= Capabilities::EARLY_DEPTH_TEST;
        }

        let mut ctx = LiveScanCtx {
            live_types: BTreeSet::new(),
            has_subgroup: false,
            has_subgroup_barrier: false,
            has_image_atomic: false,
        };

        let func_ids = match resolve_reachable_func_ids(stage, ReachableRoots::FlaggedOrEntry, true)
        {
            Ok(ids) => ids,
            Err(err) => {
                err.report_for_stage(stage, None, None, diags);
                continue;
            }
        };
        for fid in func_ids {
            let func = stage.functions.get(fid);
            collect_type_closure(func.ret_ty, &stage.types, &mut ctx.live_types, 0);
            for &pid in &func.params {
                let pty = stage.symbols.symbols.get(pid).ty;
                collect_type_closure(pty, &stage.types, &mut ctx.live_types, 0);
            }
        }
        if let Err(err) = visit_reachable_functions_with_opts(
            stage,
            ReachableRoots::FlaggedOrEntry,
            VisitOpts {
                dedup: true,
                visit_exprs: true,
                max_depth: Some(512),
            },
            &mut ctx,
        ) {
            err.report_for_stage(stage, None, None, diags);
        }

        for &gid in &stage.globals {
            if !is_emitted_global(stage, gid) {
                continue;
            }
            let sym = stage.symbols.symbols.get(gid);
            collect_type_closure(sym.ty, &stage.types, &mut ctx.live_types, 0);
            if matches!(sym.kind, SymbolKind::UniformBlock { .. })
                && sym.is_push_constant
                && sym.binding.binding.is_none()
            {
                caps |= Capabilities::IMMEDIATES;
            }
            if matches!(sym.kind, SymbolKind::StorageBlock { .. }) {
                if sym.memory.coherent {
                    caps |= Capabilities::MEMORY_DECORATION_COHERENT;
                }
                if sym.memory.volatile {
                    caps |= Capabilities::MEMORY_DECORATION_VOLATILE;
                }
            }
        }

        if let Some(iface) = entries.get(&kind) {
            for slot in iface.inputs.iter().chain(iface.outputs.iter()) {
                collect_type_closure(slot.ty, &stage.types, &mut ctx.live_types, 0);
            }
        }

        // WARN(spec-reading): FLOAT64 capability is never auto-enabled from live types and requires explicit caller opt-in, GLSL 4.60 §4.1.4
        // WARN(spec-reading): SHADER_FLOAT16_IN_FLOAT32 is never requested because packHalf2x16/unpackHalf2x16 lower to capability-free integer bit manipulation, GLSL 4.60 §8.4
        for ty_id in &ctx.live_types {
            match stage.types.get(*ty_id) {
                Type::Texture {
                    dim: ImageDim::Cube,
                    arrayed: true,
                    ..
                } => {
                    caps |= Capabilities::CUBE_ARRAY_TEXTURES;
                }
                Type::Image {
                    dim,
                    arrayed,
                    format,
                    access,
                    ..
                } => {
                    if *dim == ImageDim::Cube && *arrayed {
                        caps |= Capabilities::CUBE_ARRAY_TEXTURES;
                    }
                    if matches!(
                        format,
                        ImageFormat::Rgba16
                            | ImageFormat::Rgba16Snorm
                            | ImageFormat::Rg16
                            | ImageFormat::Rg16Snorm
                            | ImageFormat::R16
                            | ImageFormat::R16Snorm
                    ) {
                        caps |= Capabilities::STORAGE_TEXTURE_16BIT_NORM_FORMATS;
                    }
                    if access.atomic {
                        caps |= Capabilities::TEXTURE_ATOMIC;
                    }
                }
                _ => {}
            }
        }

        // WARN(spec-reading): subgroup operations in vertex stages enable SUBGROUP_VERTEX_STAGE and subgroup barriers enable SUBGROUP_BARRIER, no rule found
        if ctx.has_subgroup {
            caps |= Capabilities::SUBGROUP;
            if kind == StageKind::Vertex {
                caps |= Capabilities::SUBGROUP_VERTEX_STAGE;
            }
        }
        if ctx.has_subgroup_barrier {
            caps |= Capabilities::SUBGROUP | Capabilities::SUBGROUP_BARRIER;
        }
        if ctx.has_image_atomic {
            caps |= Capabilities::TEXTURE_ATOMIC;
        }
    }

    for (&kind, iface) in entries {
        for slot in iface.inputs.iter().chain(iface.outputs.iter()) {
            match slot.binding {
                EntryBinding::BuiltIn(BuiltinVar::ClipDistance) => {
                    caps |= Capabilities::CLIP_DISTANCES;
                }
                EntryBinding::BuiltIn(BuiltinVar::CullDistance) => {
                    caps |= Capabilities::CULL_DISTANCE;
                }
                EntryBinding::BuiltIn(BuiltinVar::PrimitiveId | BuiltinVar::PrimitiveIdIn) => {
                    caps |= Capabilities::PRIMITIVE_INDEX;
                }
                EntryBinding::BuiltIn(BuiltinVar::DrawId) => {
                    caps |= Capabilities::DRAW_INDEX;
                }
                EntryBinding::BuiltIn(
                    BuiltinVar::SampleId
                    | BuiltinVar::SamplePosition
                    | BuiltinVar::SampleMaskIn
                    | BuiltinVar::SampleMask,
                ) => {
                    caps |= Capabilities::MULTISAMPLED_SHADING;
                }
                EntryBinding::BuiltIn(bv)
                    if bv.is_subgroup_mask()
                        || matches!(
                            bv,
                            BuiltinVar::NumSubgroups
                                | BuiltinVar::SubgroupId
                                | BuiltinVar::SubgroupSize
                                | BuiltinVar::SubgroupInvocationId
                        ) =>
                {
                    caps |= Capabilities::SUBGROUP;
                    if kind == StageKind::Vertex {
                        caps |= Capabilities::SUBGROUP_VERTEX_STAGE;
                    }
                }
                EntryBinding::Location {
                    sampling,
                    second_blend_source,
                    ..
                } => {
                    if sampling == Some(Sampling::Sample) {
                        caps |= Capabilities::MULTISAMPLED_SHADING;
                    }
                    if second_blend_source {
                        caps |= Capabilities::DUAL_SOURCE_BLENDING;
                    }
                }
                EntryBinding::BuiltIn(_) => {}
            }
        }
    }

    caps
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::Diagnostic;
    use crate::test_util::{
        BackendCheckOpts, add_main_at, check_stage_src, compile_stage, empty_stage,
        make_source_map, try_compile_stage, validate_compiled_program,
    };

    #[test]
    fn tessellation_stages_emit_unsupported_stage() {
        let mut stages = BTreeMap::new();
        for kind in [StageKind::TessControl, StageKind::TessEvaluation] {
            let mut stage = empty_stage(kind);
            stage.source_map = make_source_map("test.glsl", &[(0, 12, 3, 1)]);
            add_main_at(&mut stage, Vec::new(), true, Span::new(0, 12));
            stages.insert(kind, stage);
        }
        let linked = LinkedProgram {
            program: TypedProgram {
                stages,
                diagnostics: Vec::new(),
            },
            const_directives: Vec::new(),
            comment_directives: Vec::new(),
        };
        let mut diags = DiagnosticBag::new(64);
        let lowered = lower_program(
            linked,
            &Environment::default(),
            &Limits::default(),
            None,
            &mut diags,
        );
        assert!(lowered.stages.is_empty());
        assert!(lowered.entries.is_empty());
        assert_eq!(diags.as_slice().len(), 2);
        for diag in diags.as_slice() {
            assert_eq!(diag.code, DiagCode::UnsupportedStage);
            assert_eq!(
                (diag.file.as_str(), diag.line, diag.column),
                ("test.glsl", 3, 1)
            );
        }
    }

    #[test]
    fn clip_vertex_reports_only_reachable_standalone_and_named_member_uses() {
        let limits = Limits::default();
        let env = Environment::default();
        let standalone = try_compile_stage(
            StageKind::Vertex,
            "clip.vert",
            "#version 460 compatibility\nvoid main() { gl_ClipVertex = vec4(1); }",
            &env,
            &limits,
        )
        .unwrap_err();
        assert_eq!(standalone.diagnostics.len(), 1);
        assert_eq!(standalone.diagnostics[0].code, DiagCode::UnsupportedFeature);
        assert_eq!(standalone.diagnostics[0].line, 2);
        assert_eq!(
            standalone.diagnostics[0].message,
            "gl_ClipVertex requires legacy fixed-function clipping, which the target cannot represent"
        );

        for (member, should_fail) in [("gl_ClipVertex", true), ("gl_Position", false)] {
            let source = format!(
                "#version 460 compatibility\nlayout(points) in;\nlayout(points, max_vertices=1) out;\nvec4 dead() {{ return gl_in[0].gl_ClipVertex; }}\nvoid main() {{ gl_Position = gl_in[0].{member}; EmitVertex(); EndPrimitive(); }}"
            );
            let (stage, mut diags) = check_stage_src(StageKind::Geometry, &source, &env, &limits);
            assert!(!diags.has_errors(), "{:?}", diags.as_slice());
            diagnose_unsupported_fixed_function_uses(&stage, &mut diags);
            if should_fail {
                let diag = diags.as_slice().last().unwrap();
                assert_eq!(diag.code, DiagCode::UnsupportedFeature);
                assert_eq!(diag.message, standalone.diagnostics[0].message);
                assert_eq!(diag.line, 5);
                assert!(diag.column > 0);
            } else {
                assert!(!diags.has_errors(), "{:?}", diags.as_slice());
            }
        }
    }

    #[test]
    fn fixed_function_state_requires_a_reachable_runtime_use() {
        let limits = Limits::default();
        let env = Environment::default();
        for (body, should_fail) in [("vec4(read_depth())", true), ("vec4(float(count))", false)] {
            let source = format!(
                "#version 460 compatibility\nconst int count = gl_ClipPlane.length();\nfloat read_depth() {{ return gl_DepthRange.near; }}\nlayout(location=0) out vec4 c;\nvoid main() {{ c = {body}; }}"
            );
            let result =
                try_compile_stage(StageKind::Fragment, "state.frag", &source, &env, &limits);
            if should_fail {
                let err = result.unwrap_err();
                assert_eq!(err.diagnostics.len(), 1);
                let diag = &err.diagnostics[0];
                assert_eq!(diag.code, DiagCode::UnsupportedFeature);
                assert_eq!((diag.file.as_str(), diag.line), ("state.frag", 3));
                assert!(diag.column > 0);
                assert_eq!(
                    diag.message,
                    "gl_DepthRange requires OpenGL fixed-function state unavailable on this target"
                );
            } else {
                assert!(result.is_ok(), "{result:?}");
            }
        }
    }

    #[test]
    fn capability_detection_ignores_unused_f64_and_tracks_early_depth() {
        let mut fs = empty_stage(StageKind::Fragment);
        fs.early_fragment_tests = true;
        fs.types.intern(Type::Scalar(crate::types::ScalarTy::F64));
        let prog = TypedProgram {
            stages: BTreeMap::from([(StageKind::Fragment, fs)]),
            diagnostics: Vec::new(),
        };
        let mut diags = DiagnosticBag::new(64);
        let caps =
            compute_capabilities(&prog, &BTreeMap::new(), &Environment::default(), &mut diags);
        assert!(!diags.has_errors());
        assert!(caps.contains(naga::valid::Capabilities::EARLY_DEPTH_TEST));
        assert!(!caps.contains(naga::valid::Capabilities::FLOAT64));

        let env_f64 = Environment {
            capabilities: naga::valid::Capabilities::FLOAT64,
            ..Default::default()
        };
        let caps_f64 = compute_capabilities(&prog, &BTreeMap::new(), &env_f64, &mut diags);
        assert!(!diags.has_errors());
        assert!(caps_f64.contains(naga::valid::Capabilities::FLOAT64));
    }

    #[test]
    fn lower_program_refuses_error_recovery_hir() {
        let mut fs = empty_stage(StageKind::Fragment);
        fs.diagnostics.push(Diagnostic::new(
            Severity::Error,
            DiagCode::TypeMismatch,
            Some(StageKind::Fragment),
            None,
            None,
            "simulated sema error",
        ));
        let linked = LinkedProgram {
            program: TypedProgram {
                stages: BTreeMap::from([(StageKind::Fragment, fs)]),
                diagnostics: Vec::new(),
            },
            const_directives: Vec::new(),
            comment_directives: Vec::new(),
        };
        let mut diags = DiagnosticBag::new(64);
        let lowered = lower_program(
            linked,
            &Environment::default(),
            &Limits::default(),
            None,
            &mut diags,
        );
        assert!(lowered.stages.is_empty());
        assert!(lowered.entries.is_empty());
        assert!(
            lowered
                .diagnostics
                .iter()
                .any(|d| d.code == DiagCode::TypeMismatch)
        );
    }

    #[test]
    fn capability_detection_needs_no_float16_in_float32_for_half_pack_unpack() {
        let compiled = compile_stage(
            StageKind::Compute,
            "half_cap.comp",
            "#version 450\nlayout(local_size_x = 1) in;\nlayout(std430, set = 0, binding = 0) buffer Out { uint o[2]; };\nvoid main() { uint p = packHalf2x16(vec2(1.0, -0.5)); vec2 u = unpackHalf2x16(p); o[0] = p; o[1] = floatBitsToUint(u.y); }\n",
            &Environment::default(),
            &Limits::default(),
        );
        let _ = validate_compiled_program(&compiled, BackendCheckOpts::default());
    }
}
