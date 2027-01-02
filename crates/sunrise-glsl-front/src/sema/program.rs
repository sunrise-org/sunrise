use std::collections::{BTreeMap, BTreeSet};

use crate::ast::TranslationUnit;
use crate::diag::{
    DiagCode, DiagNote, Diagnostic, DiagnosticBag, DialectLeniency, resolve_span_location,
};
use crate::env::Environment;
use crate::hir::{TypedProgram, TypedStage};
use crate::hir_walk::{SymbolUseScope, find_authored_symbol_use_span};
use crate::limits::Limits;
use crate::pp::PreprocessedStage;
use crate::result::{CommentDirectiveEntry, ConstDirectiveEntry};
use crate::sema::check::check_stage;
use crate::sema::reachability::{ReachabilityInfo, analyze_stage_reachability};
use crate::span::Span;
use crate::stage::StageKind;
use crate::sym::{BuiltinVar, SymbolId, SymbolKind};
use crate::types::{
    ImageFormat, Interpolation, Sampling, ScalarTy, Type, TypeArena, TypeEqOpts, TypeId,
};

#[derive(Clone, Debug)]
pub(crate) struct LinkedProgram {
    pub program: TypedProgram,
    pub const_directives: Vec<ConstDirectiveEntry>,
    pub comment_directives: Vec<CommentDirectiveEntry>,
}

const GRAPHICS_ORDER: [StageKind; 5] = [
    StageKind::Vertex,
    StageKind::TessControl,
    StageKind::TessEvaluation,
    StageKind::Geometry,
    StageKind::Fragment,
];

pub(crate) fn check_and_link_program(
    stages: &[(PreprocessedStage, TranslationUnit)],
    env: &Environment,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> LinkedProgram {
    if stages.is_empty() {
        diags.error(
            DiagCode::MissingEntryPoint,
            None,
            None,
            None,
            "program contains no shader stages",
        );
        return LinkedProgram {
            program: TypedProgram {
                stages: BTreeMap::new(),
                diagnostics: Vec::new(),
            },
            const_directives: Vec::new(),
            comment_directives: Vec::new(),
        };
    }

    let mut typed_stages: BTreeMap<StageKind, TypedStage> = BTreeMap::new();
    for (preprocessed, unit) in stages {
        let stage_kind = preprocessed.stage;
        if typed_stages.contains_key(&stage_kind) {
            diags.error(
                DiagCode::UnsupportedStage,
                Some(stage_kind),
                Some(&preprocessed.source_map),
                None,
                format!("duplicate {stage_kind:?} stage in program"),
            );
            continue;
        }
        let mut typed = check_stage(unit, preprocessed, env, limits, diags);
        for d in &typed.diagnostics {
            if !diags.as_slice().contains(d) {
                diags.push(d.clone());
            }
        }
        if typed.source_map.files.is_empty() && !preprocessed.source_map.files.is_empty() {
            typed.source_map = preprocessed.source_map.clone();
        }
        if typed.comments.is_empty() && !preprocessed.comments.is_empty() {
            typed.comments = preprocessed.comments.clone();
        }
        if typed.entry.is_none() && !has_stage_diag(diags, &typed, DiagCode::MissingEntryPoint) {
            diags.stage_error(
                &typed,
                DiagCode::MissingEntryPoint,
                None,
                format!("missing entry point `main` in {:?} stage", typed.stage),
            );
        }
        typed_stages.insert(typed.stage, typed);
    }

    link_typed_stages(typed_stages, env, limits, diags)
}

fn link_typed_stages(
    mut typed_stages: BTreeMap<StageKind, TypedStage>,
    env: &Environment,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> LinkedProgram {
    if typed_stages.contains_key(&StageKind::Compute) && typed_stages.len() > 1 {
        let compute_sm = typed_stages.get(&StageKind::Compute).map(|s| &s.source_map);
        diags.error(
            DiagCode::UnsupportedStage,
            Some(StageKind::Compute),
            compute_sm,
            None,
            "compute stage cannot be combined with graphics stages",
        );
    }

    // Extract const and comment directives before reachability pruning.
    let extract_names = collect_extract_const_names(env);
    let mut const_directives = Vec::new();
    let mut comment_directives = Vec::new();
    for (&stage_kind, typed) in &typed_stages {
        if !extract_names.is_empty() {
            extract_stage_const_directives(typed, &extract_names, &mut const_directives);
        }
        for comment in &typed.comments {
            comment_directives.push(CommentDirectiveEntry {
                stage: stage_kind,
                text: comment.text.clone(),
                file: typed.source_map.file_name(comment.origin.file).to_owned(),
                origin: comment.origin.clone(),
            });
        }
    }

    let mut reach_by_stage = BTreeMap::new();
    for (&stage_kind, typed) in typed_stages.iter_mut() {
        let info = analyze_stage_reachability(typed, limits, diags);
        reach_by_stage.insert(stage_kind, info);
    }

    if env.tessellation.is_none() {
        for tess_stage in [StageKind::TessControl, StageKind::TessEvaluation] {
            if let Some(typed) = typed_stages.get(&tess_stage) {
                diags.stage_error(
                    typed,
                    DiagCode::UnsupportedStage,
                    None,
                    format!("{tess_stage:?} stage is not supported without tessellation enabled"),
                );
            }
        }
    }

    check_cross_stage_uniforms(&typed_stages, limits, diags);
    check_cross_stage_blocks(&typed_stages, limits, diags);
    check_clip_vertex_conflicts(&typed_stages, &reach_by_stage, diags);
    link_graphics_varyings(&mut typed_stages, &reach_by_stage, env, limits, diags);

    LinkedProgram {
        program: TypedProgram {
            stages: typed_stages,
            diagnostics: Vec::new(),
        },
        const_directives,
        comment_directives,
    }
}

fn has_stage_diag(diags: &DiagnosticBag, stage: &TypedStage, code: DiagCode) -> bool {
    let matches_stage = |d: &Diagnostic| d.code == code && d.stage == Some(stage.stage);
    diags.as_slice().iter().any(matches_stage) || stage.diagnostics.iter().any(matches_stage)
}

fn collect_extract_const_names(env: &Environment) -> BTreeSet<&str> {
    let mut names: BTreeSet<&str> = env
        .extract_const_directives
        .iter()
        .map(String::as_str)
        .collect();
    if let Some(ref wg) = env.compute.work_groups_const {
        names.insert(wg.as_str());
    }
    if let Some(ref wgr) = env.compute.work_groups_render_const {
        names.insert(wgr.as_str());
    }
    names
}

fn extract_stage_const_directives(
    stage: &TypedStage,
    extract_names: &BTreeSet<&str>,
    out: &mut Vec<ConstDirectiveEntry>,
) {
    let mut seen = BTreeSet::new();
    for &sym_id in &stage.globals {
        if seen.insert(sym_id) {
            push_const_directive(stage, sym_id, extract_names, out);
        }
    }
    for (_, scope) in stage.symbols.scopes.iter() {
        if scope.parent.is_some() {
            continue;
        }
        for &sym_id in scope.values.values() {
            if seen.insert(sym_id) {
                push_const_directive(stage, sym_id, extract_names, out);
            }
        }
    }
}

fn push_const_directive(
    stage: &TypedStage,
    sym_id: SymbolId,
    extract_names: &BTreeSet<&str>,
    out: &mut Vec<ConstDirectiveEntry>,
) {
    if sym_id.index() >= stage.symbols.symbols.len() {
        return;
    }
    let sym = stage.symbols.symbols.get(sym_id);
    if !extract_names.contains(sym.name.as_str()) {
        return;
    }
    if let SymbolKind::Const(ref value) = sym.kind {
        let (file, line, column) = resolve_span_location(Some(&stage.source_map), Some(sym.span));
        out.push(ConstDirectiveEntry {
            stage: stage.stage,
            name: sym.name.clone(),
            value: value.clone(),
            file: file.unwrap_or_default(),
            line: line.unwrap_or(0),
            column: column.unwrap_or(0),
        });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UniformTag {
    Loose,
    CombinedSampler,
    TextureHandle,
    SamplerHandle,
    StorageImage,
}

struct UniformRecord {
    stage: StageKind,
    ty: TypeId,
    span: Span,
    tag: UniformTag,
    set: Option<u32>,
    binding: Option<u32>,
}

fn check_cross_stage_uniforms(
    stages: &BTreeMap<StageKind, TypedStage>,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) {
    let mut seen: BTreeMap<String, UniformRecord> = BTreeMap::new();
    for (&stage_kind, stage) in stages {
        for &sym_id in &stage.globals {
            if sym_id.index() >= stage.symbols.symbols.len() {
                diags.stage_error(
                    stage,
                    DiagCode::InternalError,
                    None,
                    "invalid global symbol reference during cross-stage uniform check",
                );
                continue;
            }
            let sym = stage.symbols.symbols.get(sym_id);
            let tag = match &sym.kind {
                SymbolKind::UniformLoose => UniformTag::Loose,
                SymbolKind::CombinedSampler => UniformTag::CombinedSampler,
                SymbolKind::TextureHandle => UniformTag::TextureHandle,
                SymbolKind::SamplerHandle => UniformTag::SamplerHandle,
                SymbolKind::StorageImage => UniformTag::StorageImage,
                _ => continue,
            };

            if let Some(prev) = seen.get(&sym.name) {
                let Some(prev_stage) = stages.get(&prev.stage) else {
                    continue;
                };
                if prev.tag != tag {
                    diags.error_with_notes(
                        DiagCode::CrossStageTypeMismatch,
                        Some(stage_kind),
                        Some(&stage.source_map),
                        Some(sym.span),
                        format!(
                            "uniform `{}` declared with incompatible kind across stages",
                            sym.name
                        ),
                        vec![DiagNote::from_span(
                            Some(&prev_stage.source_map),
                            Some(prev.span),
                            format!("previous declaration in {:?} stage", prev.stage),
                        )],
                    );
                    continue;
                }

                if tag == UniformTag::StorageImage {
                    check_storage_image_compat(
                        &sym.name,
                        prev,
                        prev_stage,
                        stage,
                        sym.ty,
                        sym.span,
                        limits.max_type_depth,
                        diags,
                    );
                // WARN(spec-reading): anonymous $anon_ structs match structurally across stages and image format/access are ignored here, GLSL 4.60 §4.1.8
                } else if !TypeArena::types_equal_with(
                    &prev_stage.types,
                    prev.ty,
                    &stage.types,
                    sym.ty,
                    TypeEqOpts::CROSS_STAGE_LINK,
                    limits.max_type_depth,
                ) {
                    diags.error_with_notes(
                        DiagCode::CrossStageTypeMismatch,
                        Some(stage_kind),
                        Some(&stage.source_map),
                        Some(sym.span),
                        format!(
                            "uniform `{}` declared with mismatched type across stages",
                            sym.name
                        ),
                        vec![DiagNote::from_span(
                            Some(&prev_stage.source_map),
                            Some(prev.span),
                            format!("previous declaration in {:?} stage", prev.stage),
                        )],
                    );
                }

                check_binding_agreement(
                    "uniform",
                    &sym.name,
                    prev.stage,
                    prev_stage,
                    prev.span,
                    prev.set,
                    prev.binding,
                    stage,
                    sym.span,
                    sym.binding.set,
                    sym.binding.binding,
                    diags,
                );
            } else {
                seen.insert(
                    sym.name.clone(),
                    UniformRecord {
                        stage: stage_kind,
                        ty: sym.ty,
                        span: sym.span,
                        tag,
                        set: sym.binding.set,
                        binding: sym.binding.binding,
                    },
                );
            }
        }
    }
}

fn check_storage_image_compat(
    name: &str,
    prev: &UniformRecord,
    prev_stage: &TypedStage,
    cur_stage: &TypedStage,
    cur_ty: TypeId,
    cur_span: Span,
    max_depth: usize,
    diags: &mut DiagnosticBag,
) {
    let mut ty1 = prev.ty;
    let mut ty2 = cur_ty;
    let mut depth = 0usize;
    loop {
        if depth >= max_depth
            || ty1.index() >= prev_stage.types.len()
            || ty2.index() >= cur_stage.types.len()
        {
            diags.stage_error(
                cur_stage,
                DiagCode::InternalError,
                Some(cur_span),
                format!("invalid or overly deep storage image type for `{name}`"),
            );
            return;
        }
        match (prev_stage.types.get(ty1), cur_stage.types.get(ty2)) {
            (
                Type::Array {
                    elem: e1,
                    size: sz1,
                    ..
                },
                Type::Array {
                    elem: e2,
                    size: sz2,
                    ..
                },
            ) => {
                if sz1 != sz2 {
                    diags.error_with_notes(
                        DiagCode::CrossStageTypeMismatch,
                        Some(cur_stage.stage),
                        Some(&cur_stage.source_map),
                        Some(cur_span),
                        format!("image `{name}` declared with mismatched array size across stages"),
                        vec![DiagNote::from_span(
                            Some(&prev_stage.source_map),
                            Some(prev.span),
                            format!("previous declaration in {:?} stage", prev.stage),
                        )],
                    );
                    return;
                }
                ty1 = *e1;
                ty2 = *e2;
                depth += 1;
            }
            (
                Type::Image {
                    dim: d1,
                    arrayed: a1,
                    multisampled: m1,
                    kind: k1,
                    format: f1,
                    ..
                },
                Type::Image {
                    dim: d2,
                    arrayed: a2,
                    multisampled: m2,
                    kind: k2,
                    format: f2,
                    ..
                },
            ) => {
                if (d1, a1, m1, k1) != (d2, a2, m2, k2) {
                    diags.error_with_notes(
                        DiagCode::CrossStageTypeMismatch,
                        Some(cur_stage.stage),
                        Some(&cur_stage.source_map),
                        Some(cur_span),
                        format!("image `{name}` declared with mismatched image type across stages"),
                        vec![DiagNote::from_span(
                            Some(&prev_stage.source_map),
                            Some(prev.span),
                            format!("previous declaration in {:?} stage", prev.stage),
                        )],
                    );
                // WARN(spec-reading): storage image linking ignores access qualifiers and lets Unspecified format match an explicit format, GLSL 4.60 §4.4.6.2
                } else if *f1 != ImageFormat::Unspecified
                    && *f2 != ImageFormat::Unspecified
                    && f1 != f2
                {
                    diags.error_with_notes(
                        DiagCode::ImageFormatMismatch,
                        Some(cur_stage.stage),
                        Some(&cur_stage.source_map),
                        Some(cur_span),
                        format!(
                            "image `{name}` has conflicting formats `{}` and `{}` across stages",
                            f1.glsl_name(),
                            f2.glsl_name()
                        ),
                        vec![DiagNote::from_span(
                            Some(&prev_stage.source_map),
                            Some(prev.span),
                            format!("previous declaration in {:?} stage", prev.stage),
                        )],
                    );
                }
                return;
            }
            _ => {
                diags.error_with_notes(
                    DiagCode::CrossStageTypeMismatch,
                    Some(cur_stage.stage),
                    Some(&cur_stage.source_map),
                    Some(cur_span),
                    format!("image `{name}` declared with mismatched type across stages"),
                    vec![DiagNote::from_span(
                        Some(&prev_stage.source_map),
                        Some(prev.span),
                        format!("previous declaration in {:?} stage", prev.stage),
                    )],
                );
                return;
            }
        }
    }
}

struct BlockRecord {
    stage: StageKind,
    ty: TypeId,
    span: Span,
    is_storage: bool,
    is_push_constant: bool,
    set: Option<u32>,
    binding: Option<u32>,
}

fn check_cross_stage_blocks(
    stages: &BTreeMap<StageKind, TypedStage>,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) {
    let mut seen: BTreeMap<String, BlockRecord> = BTreeMap::new();
    for (&stage_kind, stage) in stages {
        for &sym_id in &stage.globals {
            if sym_id.index() >= stage.symbols.symbols.len() {
                diags.stage_error(
                    stage,
                    DiagCode::InternalError,
                    None,
                    "invalid global symbol reference during cross-stage block check",
                );
                continue;
            }
            let sym = stage.symbols.symbols.get(sym_id);
            let (block_name, is_storage) = match &sym.kind {
                SymbolKind::UniformBlock { block_name } => (block_name, false),
                SymbolKind::StorageBlock { block_name } => (block_name, true),
                _ => continue,
            };

            if let Some(prev) = seen.get(block_name) {
                let Some(prev_stage) = stages.get(&prev.stage) else {
                    continue;
                };
                // WARN(spec-reading): cross-stage interface blocks reject conflicting explicit offsets and row_major on matrices but allow omitted offsets, GLSL 4.60 §4.3.9
                if prev.is_storage != is_storage
                    || prev.is_push_constant != sym.is_push_constant
                    || !TypeArena::types_equal_with(
                        &prev_stage.types,
                        prev.ty,
                        &stage.types,
                        sym.ty,
                        TypeEqOpts::CROSS_STAGE_LINK,
                        limits.max_type_depth,
                    )
                {
                    diags.error_with_notes(
                        DiagCode::CrossStageTypeMismatch,
                        Some(stage_kind),
                        Some(&stage.source_map),
                        Some(sym.span),
                        format!(
                            "interface block `{block_name}` definition disagrees across stages"
                        ),
                        vec![DiagNote::from_span(
                            Some(&prev_stage.source_map),
                            Some(prev.span),
                            format!("previous declaration in {:?} stage", prev.stage),
                        )],
                    );
                }

                check_binding_agreement(
                    "interface block",
                    block_name,
                    prev.stage,
                    prev_stage,
                    prev.span,
                    prev.set,
                    prev.binding,
                    stage,
                    sym.span,
                    sym.binding.set,
                    sym.binding.binding,
                    diags,
                );
            } else {
                seen.insert(
                    block_name.clone(),
                    BlockRecord {
                        stage: stage_kind,
                        ty: sym.ty,
                        span: sym.span,
                        is_storage,
                        is_push_constant: sym.is_push_constant,
                        set: sym.binding.set,
                        binding: sym.binding.binding,
                    },
                );
            }
        }
    }
}

fn check_binding_agreement(
    kind_label: &str,
    name: &str,
    prev_stage_kind: StageKind,
    prev_stage: &TypedStage,
    prev_span: Span,
    prev_set: Option<u32>,
    prev_binding: Option<u32>,
    cur_stage: &TypedStage,
    cur_span: Span,
    cur_set: Option<u32>,
    cur_binding: Option<u32>,
    diags: &mut DiagnosticBag,
) {
    let set_conflict = matches!((prev_set, cur_set), (Some(a), Some(b)) if a != b);
    let binding_conflict = matches!((prev_binding, cur_binding), (Some(a), Some(b)) if a != b);
    if set_conflict || binding_conflict {
        diags.error_with_notes(
            DiagCode::CrossStageTypeMismatch,
            Some(cur_stage.stage),
            Some(&cur_stage.source_map),
            Some(cur_span),
            format!("{kind_label} `{name}` has conflicting layout set/binding across stages"),
            vec![DiagNote::from_span(
                Some(&prev_stage.source_map),
                Some(prev_span),
                format!("previous declaration in {prev_stage_kind:?} stage"),
            )],
        );
    }
}

#[derive(Clone, Copy)]
struct VaryingEntry {
    sym_id: SymbolId,
    unwrapped_ty: TypeId,
    span: Span,
    patch: bool,
    has_explicit_location: bool,
}

fn link_graphics_varyings(
    stages: &mut BTreeMap<StageKind, TypedStage>,
    reach_by_stage: &BTreeMap<StageKind, ReachabilityInfo>,
    env: &Environment,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) {
    normalize_stage_interpolations(stages, env, limits, diags);

    let present: Vec<StageKind> = GRAPHICS_ORDER
        .into_iter()
        .filter(|s| stages.contains_key(s))
        .collect();

    for pair in present.windows(2) {
        let producer_kind = pair[0];
        let consumer_kind = pair[1];
        link_adjacent_stages(
            stages,
            reach_by_stage,
            producer_kind,
            consumer_kind,
            env,
            limits,
            diags,
        );
    }
}

const PER_FRAGMENT_MEMBERS: [(&str, &[&str]); 4] = [
    ("gl_Color", &["gl_FrontColor", "gl_BackColor"]),
    (
        "gl_SecondaryColor",
        &["gl_FrontSecondaryColor", "gl_BackSecondaryColor"],
    ),
    ("gl_FogFragCoord", &["gl_FogFragCoord"]),
    ("gl_TexCoord", &["gl_TexCoord"]),
];

fn check_builtin_interface_link(
    producer: &TypedStage,
    consumer: &TypedStage,
    producer_reach: &ReachabilityInfo,
    consumer_reach: &ReachabilityInfo,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) {
    let out_decl = producer
        .builtin_block_redeclarations
        .iter()
        .find(|decl| !decl.is_input);
    let in_decl = consumer
        .builtin_block_redeclarations
        .iter()
        .find(|decl| decl.is_input);
    let is_fragment = consumer.stage == StageKind::Fragment;
    let (message, consumer_span, producer_span) = match (out_decl, in_decl) {
        (None, None) => return,
        (Some(out_decl), None) => {
            // WARN(spec-reading): a stage using a built-in block across the interface must redeclare it if its linked neighbor does, GLSL 4.60 §7.5
            let first = consumer_reach
                .static_uses
                .builtin_inputs
                .iter()
                .filter_map(|(name, &span)| {
                    (!is_fragment
                        || PER_FRAGMENT_MEMBERS
                            .iter()
                            .any(|&(input, _)| input == name.as_str()))
                    .then_some(span)
                })
                .min();
            let Some(span) = first else {
                return;
            };
            let block = if is_fragment {
                "gl_PerFragment"
            } else {
                "gl_PerVertex"
            };
            (
                format!(
                    "input {block} must be redeclared to match the output {}",
                    out_decl.name
                ),
                span,
                out_decl.span,
            )
        }
        (None, Some(in_decl)) => {
            let first = producer_reach
                .static_uses
                .builtin_outputs
                .iter()
                .filter_map(|(name, &span)| {
                    (!is_fragment
                        || PER_FRAGMENT_MEMBERS
                            .iter()
                            .any(|&(_, outputs)| outputs.contains(&name.as_str())))
                    .then_some(span)
                })
                .min();
            let Some(span) = first else {
                return;
            };
            (
                format!(
                    "input {} has no matching output gl_PerVertex redeclaration",
                    in_decl.name
                ),
                in_decl.span,
                span,
            )
        }
        (Some(out_decl), Some(in_decl)) => {
            let member_type_matches = |out_name, in_name| {
                let output = builtin_member(producer, false, out_name);
                let input = builtin_member(consumer, true, in_name);
                matches!((output, input), (Some((out_ty, out_interp, out_sampling)), Some((in_ty, in_interp, in_sampling)))
                    if (is_fragment || (out_interp, out_sampling) == (in_interp, in_sampling))
                        && TypeArena::types_equal_with(&producer.types, out_ty, &consumer.types, in_ty, TypeEqOpts::CROSS_STAGE_LINK, limits.max_type_depth))
            };
            // WARN(spec-reading): gl_PerVertex matches in declaration order; gl_PerFragment matches by name with paired face colors, GL 4.6 compatibility §7.4.1
            let matches = if is_fragment {
                PER_FRAGMENT_MEMBERS.iter().all(|&(input, outputs)| {
                    let in_present = in_decl.members.iter().any(|member| member == input);
                    let mut out_members = outputs
                        .iter()
                        .copied()
                        .filter(|output| {
                            out_decl
                                .members
                                .iter()
                                .any(|member| member.as_str() == *output)
                        })
                        .peekable();
                    in_present == out_members.peek().is_some()
                        && out_members.all(|output| member_type_matches(output, input))
                })
            } else {
                out_decl.members == in_decl.members
                    && in_decl
                        .members
                        .iter()
                        .all(|member| member_type_matches(member, member))
            };
            if matches {
                return;
            }
            (
                format!(
                    "input {} redeclaration does not match output {}",
                    in_decl.name, out_decl.name
                ),
                in_decl.span,
                out_decl.span,
            )
        }
    };
    diags.error_with_notes(
        DiagCode::CrossStageTypeMismatch,
        Some(consumer.stage),
        Some(&consumer.source_map),
        Some(consumer_span),
        message,
        vec![DiagNote::from_span(
            Some(&producer.source_map),
            Some(producer_span),
            format!("output interface in {:?} stage", producer.stage),
        )],
    );
}

fn builtin_member(
    stage: &TypedStage,
    is_input: bool,
    name: &str,
) -> Option<(TypeId, Option<Interpolation>, Option<Sampling>)> {
    let instance = match (stage.stage, is_input) {
        (StageKind::TessControl, false) => Some(BuiltinVar::GlOut),
        (StageKind::TessControl | StageKind::TessEvaluation | StageKind::Geometry, true) => {
            Some(BuiltinVar::GlIn)
        }
        _ => None,
    };
    let symbols = &stage.symbols.symbols;
    let symbol = stage
        .globals
        .iter()
        .filter(|id| id.index() < symbols.len())
        .map(|&id| symbols.get(id))
        .find(|sym| match sym.kind {
            SymbolKind::Builtin(builtin) => instance.map_or(sym.name == name, |id| builtin == id),
            _ => false,
        })?;
    if instance.is_none() {
        return Some((symbol.ty, symbol.interp, symbol.sampling));
    }
    let elem = stage.types.get(symbol.ty).elem_ty()?;
    let Type::Struct(block) = stage.types.get(elem) else {
        return None;
    };
    let field = block.fields.iter().find(|field| field.name == name)?;
    Some((field.ty, field.interp, field.sampling))
}

fn check_clip_vertex_conflicts(
    stages: &BTreeMap<StageKind, TypedStage>,
    reach: &BTreeMap<StageKind, ReachabilityInfo>,
    diags: &mut DiagnosticBag,
) {
    let mut clip_vertex = None;
    let mut distances = None;
    // WARN(spec-reading): even an uncalled function can conflict with a static clipping access in another stage, GLSL 4.60 §7.1.7
    for (kind, info) in reach {
        let stage = &stages[kind];
        let mut uses = [None; 3];
        for (slot, name) in
            uses.iter_mut()
                .zip(["gl_ClipVertex", "gl_ClipDistance", "gl_CullDistance"])
        {
            *slot = [
                info.static_uses.builtin_inputs.get(name),
                info.static_uses.builtin_outputs.get(name),
            ]
            .into_iter()
            .flatten()
            .min()
            .map(|&span| (stage, span, name));
        }
        if clip_vertex.is_none() {
            clip_vertex = uses[0];
        }
        if distances.is_none() {
            distances = uses[1..]
                .iter()
                .flatten()
                .min_by_key(|usage| usage.1)
                .copied();
        }
    }
    if let (Some(clip), Some(distance)) = (clip_vertex, distances)
        && clip.0.stage != distance.0.stage
    {
        report_static_conflict(clip, distance, diags);
    }
}

fn report_static_conflict<'a>(
    mut first: (&'a TypedStage, Span, &'a str),
    mut second: (&'a TypedStage, Span, &'a str),
    diags: &mut DiagnosticBag,
) {
    if (first.0.stage, first.1) > (second.0.stage, second.1) {
        std::mem::swap(&mut first, &mut second);
    }
    let (previous_stage, previous_span, previous_name) = first;
    let (stage, span, name) = second;
    diags.error_with_notes(
        DiagCode::InvalidLayoutQualifier,
        Some(stage.stage),
        Some(&stage.source_map),
        Some(span),
        format!("{name} cannot be used together with {previous_name}"),
        vec![DiagNote::from_span(
            Some(&previous_stage.source_map),
            Some(previous_span),
            format!("previous use of {previous_name}"),
        )],
    );
}

fn normalize_stage_interpolations(
    stages: &mut BTreeMap<StageKind, TypedStage>,
    env: &Environment,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) {
    for (&stage_kind, stage) in stages.iter_mut() {
        if stage_kind == StageKind::Compute {
            continue;
        }
        let mut updates: Vec<(SymbolId, Option<Interpolation>, Option<Sampling>)> = Vec::new();
        for &sym_id in &stage.globals {
            if sym_id.index() >= stage.symbols.symbols.len() {
                diags.stage_error(
                    stage,
                    DiagCode::InternalError,
                    None,
                    "invalid global symbol reference during varying interpolation normalization",
                );
                continue;
            }
            let sym = stage.symbols.symbols.get(sym_id);
            let is_interstage = match &sym.kind {
                SymbolKind::StageOutput => stage_kind != StageKind::Fragment,
                SymbolKind::StageInput => stage_kind != StageKind::Vertex,
                SymbolKind::InterfaceBlockMember { block, .. } => {
                    let block = *block;
                    if block.index() < stage.symbols.symbols.len() {
                        match &stage.symbols.symbols.get(block).kind {
                            SymbolKind::StageOutput => stage_kind != StageKind::Fragment,
                            SymbolKind::StageInput => stage_kind != StageKind::Vertex,
                            _ => false,
                        }
                    } else {
                        false
                    }
                }
                _ => false,
            };
            if !is_interstage {
                continue;
            }
            if (env.conventions.auto_flat_integer_varyings
                && is_integer_or_bool_type(sym.ty, &stage.types, 0, limits.max_type_depth))
                || (sym.interp == Some(Interpolation::Flat) && sym.sampling.is_some())
            {
                updates.push((sym_id, Some(Interpolation::Flat), None));
            }
        }
        for (sym_id, interp, sampling) in updates {
            let sym = stage.symbols.symbols.get_mut(sym_id);
            sym.interp = interp;
            sym.sampling = sampling;
        }
    }
}

fn link_adjacent_stages(
    stages: &mut BTreeMap<StageKind, TypedStage>,
    reach_by_stage: &BTreeMap<StageKind, ReachabilityInfo>,
    producer_kind: StageKind,
    consumer_kind: StageKind,
    env: &Environment,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) {
    let mut interp_updates: Vec<(SymbolId, Option<Interpolation>, Option<Sampling>)> = Vec::new();
    {
        let (Some(producer), Some(consumer)) =
            (stages.get(&producer_kind), stages.get(&consumer_kind))
        else {
            return;
        };
        let producer_reach = reach_by_stage.get(&producer_kind);
        let consumer_reach = reach_by_stage.get(&consumer_kind);
        if let (Some(producer_reach), Some(consumer_reach)) = (producer_reach, consumer_reach) {
            check_builtin_interface_link(
                producer,
                consumer,
                producer_reach,
                consumer_reach,
                limits,
                diags,
            );
        }
        let mut first_unreachable_input = None;

        let mut by_loc: BTreeMap<(u32, u32), VaryingEntry> = BTreeMap::new();
        let mut by_block: BTreeMap<String, VaryingEntry> = BTreeMap::new();
        let mut by_name: BTreeMap<String, VaryingEntry> = BTreeMap::new();
        let mut unnamed_member_out: BTreeMap<(String, u32), SymbolId> = BTreeMap::new();

        for &sym_id in &producer.globals {
            if sym_id.index() >= producer.symbols.symbols.len() {
                diags.stage_error(
                    producer,
                    DiagCode::InternalError,
                    None,
                    "invalid producer symbol reference during varying linking",
                );
                continue;
            }
            let sym = producer.symbols.symbols.get(sym_id);
            match &sym.kind {
                SymbolKind::StageOutput => {
                    let Ok(unwrapped) = unwrap_stage_io_array(
                        sym.ty,
                        &producer.types,
                        is_arrayed_output(producer_kind, sym.patch),
                    ) else {
                        let label = interface_block_name(sym.ty, &producer.types)
                            .unwrap_or(sym.name.as_str());
                        diags.stage_error(
                            producer,
                            DiagCode::VaryingTypeMismatch,
                            Some(sym.span),
                            format!(
                                "non-patch output `{label}` in {producer_kind:?} stage must be an array"
                            ),
                        );
                        continue;
                    };
                    let entry = VaryingEntry {
                        sym_id,
                        unwrapped_ty: unwrapped,
                        span: sym.span,
                        patch: sym.patch,
                        has_explicit_location: sym.binding.location.is_some(),
                    };
                    if let Some(block_name) = interface_block_name(unwrapped, &producer.types) {
                        by_block.entry(block_name.to_owned()).or_insert(entry);
                    } else if !sym.name.is_empty() {
                        by_name.entry(sym.name.clone()).or_insert(entry);
                    }
                    if let Some(loc) = sym.binding.location {
                        let comp = sym.binding.component.unwrap_or(0);
                        by_loc.entry((loc, comp)).or_insert(entry);
                    }
                }
                SymbolKind::InterfaceBlockMember { block, field_index } => {
                    let block = *block;
                    let field_index = *field_index;
                    if block.index() < producer.symbols.symbols.len() {
                        let blk = producer.symbols.symbols.get(block);
                        if matches!(blk.kind, SymbolKind::StageOutput)
                            && let Ok(unwrapped) = unwrap_stage_io_array(
                                blk.ty,
                                &producer.types,
                                is_arrayed_output(producer_kind, blk.patch),
                            )
                            && let Some(block_name) =
                                interface_block_name(unwrapped, &producer.types)
                        {
                            unnamed_member_out
                                .entry((block_name.to_owned(), field_index))
                                .or_insert(sym_id);
                        }
                    }
                }
                _ => {}
            }
        }

        let propagate_interp =
            consumer_kind == StageKind::Fragment && env.conventions.follow_fragment_interpolation;

        for &sym_id in &consumer.globals {
            if sym_id.index() >= consumer.symbols.symbols.len() {
                diags.stage_error(
                    consumer,
                    DiagCode::InternalError,
                    None,
                    "invalid consumer symbol reference during varying linking",
                );
                continue;
            }
            let sym = consumer.symbols.symbols.get(sym_id);
            match &sym.kind {
                SymbolKind::StageInput => {
                    let Ok(unwrapped) = unwrap_stage_io_array(
                        sym.ty,
                        &consumer.types,
                        is_arrayed_input(consumer_kind, sym.patch),
                    ) else {
                        let label = interface_block_name(sym.ty, &consumer.types)
                            .unwrap_or(sym.name.as_str());
                        diags.stage_error(
                            consumer,
                            DiagCode::VaryingTypeMismatch,
                            Some(sym.span),
                            format!(
                                "non-patch input `{label}` in {consumer_kind:?} stage must be an array"
                            ),
                        );
                        continue;
                    };
                    let matched = if let Some(block_name) =
                        interface_block_name(unwrapped, &consumer.types)
                    {
                        by_block.get(block_name).or_else(|| {
                            sym.binding.location.and_then(|loc| {
                                by_loc.get(&(loc, sym.binding.component.unwrap_or(0)))
                            })
                        })
                    } else if let Some(loc) = sym.binding.location {
                        let comp = sym.binding.component.unwrap_or(0);
                        by_loc
                            .get(&(loc, comp))
                            .or_else(|| by_name.get(&sym.name).filter(|e| !e.has_explicit_location))
                    } else {
                        by_name.get(&sym.name)
                    };

                    let Some(out_entry) = matched else {
                        let label = interface_block_name(unwrapped, &consumer.types)
                            .unwrap_or(sym.name.as_str());
                        // WARN(spec-reading): only unmatched, entirely unused inputs are legal in GLSL 4.60 §3.8.1 and §4.3.4; the default dialect also accepts dead-only reads
                        if consumer_reach.is_some_and(|r| r.reachable_globals.contains(&sym_id)) {
                            let msg = match sym.binding.location {
                                Some(loc) => format!(
                                    "input varying `{label}` (location {loc}) has no matching output in {producer_kind:?} stage"
                                ),
                                None => format!(
                                    "input varying `{label}` has no matching output in {producer_kind:?} stage"
                                ),
                            };
                            diags.stage_error(
                                consumer,
                                DiagCode::VaryingTypeMismatch,
                                Some(sym.span),
                                msg,
                            );
                        } else {
                            match find_authored_symbol_use_span(
                                consumer,
                                sym_id,
                                SymbolUseScope::Static,
                            ) {
                                Ok(Some(span))
                                    if !env.dialect.allow_unlinked_unreachable_varyings =>
                                {
                                    diags.stage_error(
                                        consumer,
                                        DiagCode::VaryingTypeMismatch,
                                        Some(span),
                                        format!("statically used input {label} has no matching output in {producer_kind:?} stage"),
                                    );
                                }
                                Ok(Some(span)) => {
                                    if first_unreachable_input.is_none_or(|(first, _)| span < first)
                                    {
                                        first_unreachable_input = Some((span, label));
                                    }
                                }
                                Ok(None) => {}
                                Err(err) => err.report_for_stage(
                                    consumer,
                                    Some("varying linking"),
                                    Some(sym.span),
                                    diags,
                                ),
                            }
                        }
                        continue;
                    };
                    if out_entry.patch != sym.patch
                        || !TypeArena::types_equal_with(
                            &producer.types,
                            out_entry.unwrapped_ty,
                            &consumer.types,
                            unwrapped,
                            TypeEqOpts::CROSS_STAGE_LINK,
                            limits.max_type_depth,
                        )
                    {
                        let label = interface_block_name(unwrapped, &consumer.types)
                            .unwrap_or(sym.name.as_str());
                        diags.error_with_notes(
                            DiagCode::VaryingTypeMismatch,
                            Some(consumer_kind),
                            Some(&consumer.source_map),
                            Some(sym.span),
                            format!(
                                "varying `{label}` type does not match output of {producer_kind:?} stage"
                            ),
                            vec![DiagNote::from_span(
                                Some(&producer.source_map),
                                Some(out_entry.span),
                                format!("output declared in {producer_kind:?} stage"),
                            )],
                        );
                    } else if propagate_interp && (sym.interp.is_some() || sym.sampling.is_some()) {
                        let sampling = effective_sampling(sym.interp, sym.sampling);
                        interp_updates.push((out_entry.sym_id, sym.interp, sampling));
                    }
                }
                SymbolKind::InterfaceBlockMember { block, field_index } if propagate_interp => {
                    let block = *block;
                    let field_index = *field_index;
                    if (sym.interp.is_some() || sym.sampling.is_some())
                        && block.index() < consumer.symbols.symbols.len()
                    {
                        let blk = consumer.symbols.symbols.get(block);
                        if matches!(blk.kind, SymbolKind::StageInput)
                            && let Ok(unwrapped) = unwrap_stage_io_array(
                                blk.ty,
                                &consumer.types,
                                is_arrayed_input(consumer_kind, blk.patch),
                            )
                            && let Some(block_name) =
                                interface_block_name(unwrapped, &consumer.types)
                            && let Some(&out_member_sym) =
                                unnamed_member_out.get(&(block_name.to_owned(), field_index))
                        {
                            let sampling = effective_sampling(sym.interp, sym.sampling);
                            interp_updates.push((out_member_sym, sym.interp, sampling));
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some((span, label)) = first_unreachable_input {
            diags.warn_leniency(
                DialectLeniency::UnlinkedUnreachableVarying,
                consumer.stage,
                Some(&consumer.source_map),
                span,
                format!("ignoring missing producer for unreachable use of {label}"),
            );
        }
    }

    if !interp_updates.is_empty()
        && let Some(producer) = stages.get_mut(&producer_kind)
    {
        for (sym_id, interp, sampling) in interp_updates {
            if sym_id.index() < producer.symbols.symbols.len() {
                let sym = producer.symbols.symbols.get_mut(sym_id);
                sym.interp = interp;
                sym.sampling = sampling;
            }
        }
    }
}

fn effective_sampling(
    interp: Option<Interpolation>,
    sampling: Option<Sampling>,
) -> Option<Sampling> {
    if interp == Some(Interpolation::Flat) {
        None
    } else {
        sampling
    }
}

fn is_arrayed_output(stage: StageKind, patch: bool) -> bool {
    stage == StageKind::TessControl && !patch
}

fn is_arrayed_input(stage: StageKind, patch: bool) -> bool {
    matches!(
        stage,
        StageKind::TessControl | StageKind::TessEvaluation | StageKind::Geometry
    ) && !patch
}

fn unwrap_stage_io_array(ty: TypeId, types: &TypeArena, expect_array: bool) -> Result<TypeId, ()> {
    if !expect_array {
        return Ok(ty);
    }
    if ty.index() >= types.len() {
        return Err(());
    }
    types.get(ty).elem_ty().ok_or(())
}

fn interface_block_name(ty: TypeId, types: &TypeArena) -> Option<&str> {
    if ty.index() >= types.len() {
        return None;
    }
    match types.get(ty) {
        Type::Struct(sd) if sd.is_interface_block => sd.name.as_deref(),
        _ => None,
    }
}

fn is_integer_or_bool_type(ty: TypeId, types: &TypeArena, depth: usize, max_depth: usize) -> bool {
    // Type depth is bounded by `limits.max_type_depth` during sema/types resolution.
    if depth >= max_depth || ty.index() >= types.len() {
        return false;
    }
    match types.get(ty) {
        Type::Scalar(s) | Type::Vector { scalar: s, .. } => {
            matches!(s, ScalarTy::I32 | ScalarTy::U32 | ScalarTy::Bool)
        }
        Type::Array { elem, .. } => is_integer_or_bool_type(*elem, types, depth + 1, max_depth),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{check_and_link_program, link_typed_stages};
    use crate::diag::{DiagCode, DiagnosticBag, DialectLeniency, Severity};
    use crate::env::Environment;
    use crate::limits::Limits;
    use crate::pp::BlockComment;
    use crate::span::{Origin, Span};
    use crate::stage::StageKind;
    use crate::sym::{ConstValue, SymbolKind};
    use crate::test_util::{
        self, add_global_at, add_main, empty_stage, make_source_map, parse_stage_src,
    };
    use crate::types::{
        ArraySize, ImageDim, ImageFormat, Interpolation, SampledKind, Sampling, ScalarTy,
        StorageAccess, StructDef, Type, VecSize,
    };

    #[test]
    fn extracts_const_and_comment_directives_before_pruning() {
        let mut frag = empty_stage(StageKind::Fragment);
        frag.source_map = make_source_map("composite.fsh", &[(0, 64, 1, 1)]);
        add_main(&mut frag, Vec::new(), false);
        let f32_ty = frag.types.intern(Type::Scalar(ScalarTy::F32));
        let bool_ty = frag.types.intern(Type::Scalar(ScalarTy::Bool));
        add_global_at(
            &mut frag,
            "shadowDistance",
            f32_ty,
            SymbolKind::Const(ConstValue::F32(128.0)),
            Span::new(4, 18),
        );
        add_global_at(
            &mut frag,
            "ignoredConst",
            bool_ty,
            SymbolKind::Const(ConstValue::Bool(true)),
            Span::new(20, 32),
        );
        let fid = frag.source_map.intern_file("composite.fsh");
        frag.comments.push(BlockComment {
            text: " DRAWBUFFERS:01 ".into(),
            origin: Origin {
                file: fid,
                line: 2,
                column: 1,
            },
            span: Span::new(0, 16),
        });

        let mut stages = BTreeMap::new();
        stages.insert(StageKind::Fragment, frag);

        let env = Environment {
            extract_const_directives: vec!["shadowDistance".into()],
            ..Default::default()
        };
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);

        let linked = link_typed_stages(stages, &env, &limits, &mut diags);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_eq!(linked.const_directives.len(), 1);
        assert_eq!(linked.const_directives[0].name, "shadowDistance");
        assert_eq!(linked.const_directives[0].value, ConstValue::F32(128.0));
        assert_eq!(linked.const_directives[0].file, "composite.fsh");
        assert_eq!(linked.const_directives[0].line, 1);
        assert_eq!(linked.const_directives[0].column, 5);
        assert_eq!(linked.comment_directives.len(), 1);
        assert_eq!(linked.comment_directives[0].text, " DRAWBUFFERS:01 ");
        assert_eq!(linked.comment_directives[0].file, "composite.fsh");
    }

    #[test]
    fn cross_stage_uniform_and_image_agreement() {
        let mut vs = empty_stage(StageKind::Vertex);
        vs.source_map = make_source_map("pass.vsh", &[(0, 64, 1, 1)]);
        add_main(&mut vs, Vec::new(), false);
        let mut fs = empty_stage(StageKind::Fragment);
        fs.source_map = make_source_map("pass.fsh", &[(0, 64, 1, 1)]);
        add_main(&mut fs, Vec::new(), false);

        let v_f32 = vs.types.intern(Type::Scalar(ScalarTy::F32));
        let f_vec4 = fs.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        add_global_at(
            &mut vs,
            "u_time",
            v_f32,
            SymbolKind::UniformLoose,
            Span::new(0, 6),
        );
        add_global_at(
            &mut fs,
            "u_time",
            f_vec4,
            SymbolKind::UniformLoose,
            Span::new(0, 6),
        );

        let v_img = vs.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Rgba16f,
            access: StorageAccess::READ_ONLY,
        });
        let f_img = fs.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Rgba8,
            access: StorageAccess::WRITE_ONLY,
        });
        add_global_at(
            &mut vs,
            "colorimg0",
            v_img,
            SymbolKind::StorageImage,
            Span::new(10, 19),
        );
        add_global_at(
            &mut fs,
            "colorimg0",
            f_img,
            SymbolKind::StorageImage,
            Span::new(10, 19),
        );

        let mut stages = BTreeMap::new();
        stages.insert(StageKind::Vertex, vs);
        stages.insert(StageKind::Fragment, fs);

        let env = Environment::default();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let _ = link_typed_stages(stages, &env, &limits, &mut diags);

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
    fn varying_matching_auto_flat_and_interpolation_propagation() {
        let mut vs = empty_stage(StageKind::Vertex);
        vs.source_map = make_source_map("pass.vsh", &[(0, 64, 1, 1)]);
        add_main(&mut vs, Vec::new(), false);
        let mut fs = empty_stage(StageKind::Fragment);
        fs.source_map = make_source_map("pass.fsh", &[(0, 64, 1, 1)]);
        add_main(&mut fs, Vec::new(), false);

        let v_vec2 = vs.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let f_vec2 = fs.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let v_i32 = vs.types.intern(Type::Scalar(ScalarTy::I32));
        let f_i32 = fs.types.intern(Type::Scalar(ScalarTy::I32));
        let f_vec3 = fs.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Three,
        });

        let v_uv = add_global_at(
            &mut vs,
            "v_uv",
            v_vec2,
            SymbolKind::StageOutput,
            Span::new(0, 4),
        );
        let f_uv = add_global_at(
            &mut fs,
            "v_uv",
            f_vec2,
            SymbolKind::StageInput,
            Span::new(0, 4),
        );
        fs.symbols.symbols.get_mut(f_uv).interp = Some(Interpolation::Linear);
        fs.symbols.symbols.get_mut(f_uv).sampling = Some(Sampling::Centroid);

        let v_id = add_global_at(
            &mut vs,
            "v_id",
            v_i32,
            SymbolKind::StageOutput,
            Span::new(5, 9),
        );
        let f_id = add_global_at(
            &mut fs,
            "v_id",
            f_i32,
            SymbolKind::StageInput,
            Span::new(5, 9),
        );

        add_global_at(
            &mut vs,
            "v_bad",
            v_vec2,
            SymbolKind::StageOutput,
            Span::new(10, 15),
        );
        add_global_at(
            &mut fs,
            "v_bad",
            f_vec3,
            SymbolKind::StageInput,
            Span::new(10, 15),
        );

        let mut stages = BTreeMap::new();
        stages.insert(StageKind::Vertex, vs);
        stages.insert(StageKind::Fragment, fs);

        let env = Environment::default();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let linked = link_typed_stages(stages, &env, &limits, &mut diags);

        let out_vs = linked.program.stages.get(&StageKind::Vertex).unwrap();
        let out_fs = linked.program.stages.get(&StageKind::Fragment).unwrap();
        assert_eq!(
            out_vs.symbols.symbols.get(v_uv).interp,
            Some(Interpolation::Linear)
        );
        assert_eq!(
            out_vs.symbols.symbols.get(v_uv).sampling,
            Some(Sampling::Centroid)
        );
        assert_eq!(
            out_vs.symbols.symbols.get(v_id).interp,
            Some(Interpolation::Flat)
        );
        assert_eq!(
            out_fs.symbols.symbols.get(f_id).interp,
            Some(Interpolation::Flat)
        );
        assert_eq!(out_vs.symbols.symbols.get(v_id).sampling, None);
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::VaryingTypeMismatch)
        );
    }

    #[test]
    fn geometry_array_inputs_and_interface_block_matching() {
        let mut vs = empty_stage(StageKind::Vertex);
        vs.source_map = make_source_map("pass.vsh", &[(0, 64, 1, 1)]);
        add_main(&mut vs, Vec::new(), false);
        let mut gs = empty_stage(StageKind::Geometry);
        gs.source_map = make_source_map("pass.gsh", &[(0, 64, 1, 1)]);
        add_main(&mut gs, Vec::new(), false);

        let v_vec3 = vs.types.vec(ScalarTy::F32, VecSize::Three);
        let v_block = vs.types.intern(Type::Struct(StructDef {
            name: Some("VertexData".into()),
            fields: vec![test_util::make_field("nrm", v_vec3, None)],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: true,
        }));
        add_global_at(
            &mut vs,
            "v_out",
            v_block,
            SymbolKind::StageOutput,
            Span::new(0, 5),
        );

        let g_vec3 = gs.types.vec(ScalarTy::F32, VecSize::Three);
        let g_block = gs.types.intern(Type::Struct(StructDef {
            name: Some("VertexData".into()),
            fields: vec![test_util::make_field("nrm", g_vec3, None)],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: true,
        }));
        let g_block_arr = gs.types.intern(Type::Array {
            elem: g_block,
            size: ArraySize::Runtime,
            stride: None,
        });
        add_global_at(
            &mut gs,
            "g_in",
            g_block_arr,
            SymbolKind::StageInput,
            Span::new(0, 4),
        );

        let mut stages = BTreeMap::new();
        stages.insert(StageKind::Vertex, vs);
        stages.insert(StageKind::Geometry, gs);

        let env = Environment::default();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let _ = link_typed_stages(stages, &env, &limits, &mut diags);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
    }

    #[test]
    fn tessellation_emits_clean_unsupported_stage() {
        let stages = [
            (StageKind::Vertex, "t.vsh"),
            (StageKind::TessControl, "t.tcs"),
            (StageKind::TessEvaluation, "t.tes"),
            (StageKind::Fragment, "t.fsh"),
        ]
        .into_iter()
        .map(|(kind, file)| {
            let mut stage = empty_stage(kind);
            stage.source_map = make_source_map(file, &[(0, 64, 1, 1)]);
            add_main(&mut stage, Vec::new(), false);
            (kind, stage)
        })
        .collect();

        let env = Environment::default();
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let _ = link_typed_stages(stages, &env, &limits, &mut diags);

        let unsupported: Vec<_> = diags
            .as_slice()
            .iter()
            .filter(|d| d.code == DiagCode::UnsupportedStage)
            .collect();
        assert_eq!(unsupported.len(), 2);
    }

    #[test]
    fn end_to_end_check_and_link_extracts_consts_and_prunes_dead_functions() {
        let limits = Limits::default();
        let mut env = Environment {
            extract_const_directives: vec!["shadowMapResolution".into()],
            ..Default::default()
        };
        env.dialect.preserve_block_comments = true;
        env.dialect.lenient_conditionals = true;

        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let vs = parse_stage_src(
            StageKind::Vertex,
            "test.vsh",
            "#version 330 core\n#version 450 core\nuniform float u_scale;\nout vec2 v_uv;\nvoid dead_fn() {}\nvoid main() { v_uv = vec2(u_scale); gl_Position = vec4(0.0); }\n",
            &env,
            &limits,
            &mut diags,
        );
        let fs = parse_stage_src(
            StageKind::Fragment,
            "test.fsh",
            "#version 330 core\n/* DRAWBUFFERS:0 */\nconst int shadowMapResolution = 1024;\nuniform float u_scale;\nin vec2 v_uv;\nout vec4 fragColor;\nvoid main() { fragColor = vec4(v_uv, u_scale, 1.0); }\n",
            &env,
            &limits,
            &mut diags,
        );

        let linked = check_and_link_program(&[vs, fs], &env, &limits, &mut diags);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert!(diags.as_slice().iter().any(|d| {
            d.severity == Severity::Warning
                && d.code == DiagCode::DialectLeniency(DialectLeniency::LenientPreprocessor)
                && d.file == "test.vsh"
                && d.line == 2
                && d.column == 1
                && d.message
                    == "recovering from GLSL preprocessor error: duplicate `#version` directive"
        }));
        assert_eq!(linked.const_directives.len(), 1);
        assert_eq!(linked.const_directives[0].name, "shadowMapResolution");
        assert_eq!(linked.const_directives[0].value, ConstValue::I32(1024));
        assert!(
            linked
                .comment_directives
                .iter()
                .any(|c| c.text.contains("DRAWBUFFERS:0"))
        );

        let vs_stage = linked.program.stages.get(&StageKind::Vertex).unwrap();
        let dead = vs_stage
            .functions
            .iter()
            .find(|(_, f)| f.name == "dead_fn")
            .unwrap()
            .1;
        let main = vs_stage
            .functions
            .iter()
            .find(|(_, f)| f.name == "main")
            .unwrap()
            .1;
        assert!(!dead.reachable);
        assert!(main.reachable);
    }

    fn link_sources(env: &Environment, sources: &[(StageKind, &str, &str)]) -> DiagnosticBag {
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let stages = sources
            .iter()
            .map(|&(kind, file, source)| {
                parse_stage_src(kind, file, source, env, &limits, &mut diags)
            })
            .collect::<Vec<_>>();
        check_and_link_program(&stages, env, &limits, &mut diags);
        diags
    }

    #[test]
    fn dead_unlinked_inputs_diagnose_first_authored_read() {
        let sources = [
            (
                StageKind::Vertex,
                "dead.vsh",
                "#version 460 core\nvoid main() { gl_Position = vec4(0.0); }\n",
            ),
            (
                StageKind::Fragment,
                "dead.fsh",
                concat!(
                    "#version 460 core\n",
                    "in vec4 another;\n",
                    "in Missing { vec4 color; };\n",
                    "in vec4 unused_input;\n",
                    "vec4 dead() { return color; }\n",
                    "vec4 other() { return another; }\n",
                    "void main() {}\n",
                ),
            ),
        ];
        let mut env = Environment::default();
        let allowed = link_sources(&env, &sources);
        let [diag] = allowed.as_slice() else {
            panic!("{:?}", allowed.as_slice());
        };
        assert_eq!(diag.severity, Severity::Warning);
        assert_eq!(
            diag.code,
            DiagCode::DialectLeniency(DialectLeniency::UnlinkedUnreachableVarying)
        );
        assert_eq!(
            (diag.file.as_str(), diag.line, diag.column),
            ("dead.fsh", 5, 22)
        );
        assert_eq!(
            diag.message,
            "ignoring missing producer for unreachable use of Missing"
        );

        env.dialect.allow_unlinked_unreachable_varyings = false;
        let denied = link_sources(&env, &sources);
        let [plain, block] = denied.as_slice() else {
            panic!("{:?}", denied.as_slice());
        };
        assert_eq!(plain.code, DiagCode::VaryingTypeMismatch);
        assert_eq!(plain.line, 6);
        assert_eq!(block.code, DiagCode::VaryingTypeMismatch);
        assert_eq!(block.severity, Severity::Error);
        assert_eq!(
            (block.file.as_str(), block.line, block.column),
            ("dead.fsh", 5, 22)
        );
        assert_eq!(
            block.message,
            "statically used input Missing has no matching output in Vertex stage"
        );
    }

    #[test]
    fn links_builtin_per_vertex_members_in_order_and_checks_inner_extents() {
        let vertex = "#version 460 core\nout gl_PerVertex { vec4 gl_Position; float gl_ClipDistance[3]; };\nvoid main() { gl_Position = vec4(0.0); }\n";
        let env = Environment::default();
        for (members, matches) in [
            ("vec4 gl_Position; float gl_ClipDistance[3];", true),
            ("float gl_ClipDistance[3]; vec4 gl_Position;", false),
            ("vec4 gl_Position; float gl_ClipDistance[2];", false),
        ] {
            let geometry = format!(
                "#version 460 core\nlayout(points) in;\nlayout(points, max_vertices = 1) out;\nin gl_PerVertex {{ {members} }} gl_in[];\nvoid main() {{ gl_Position = gl_in[0].gl_Position; EmitVertex(); }}\n"
            );
            let diags = link_sources(
                &env,
                &[
                    (StageKind::Vertex, "per_vertex.vsh", vertex),
                    (StageKind::Geometry, "per_vertex.gsh", &geometry),
                ],
            );
            if matches {
                assert!(!diags.has_errors(), "{:?}", diags.as_slice());
            } else {
                let [diag] = diags.as_slice() else {
                    panic!("{:?}", diags.as_slice());
                };
                assert_eq!(diag.code, DiagCode::CrossStageTypeMismatch);
                assert_eq!((diag.file.as_str(), diag.line), ("per_vertex.gsh", 4));
                assert_eq!(diag.notes[0].file.as_deref(), Some("per_vertex.vsh"));
            }
        }
        let implicit = "#version 460 core\nlayout(points) in;\nlayout(points, max_vertices = 1) out;\nvec4 dead() { return gl_in[0].gl_Position; }\nvoid main() {}\n";
        let diags = link_sources(
            &env,
            &[
                (StageKind::Vertex, "per_vertex.vsh", vertex),
                (StageKind::Geometry, "per_vertex.gsh", implicit),
            ],
        );
        let [diag] = diags.as_slice() else {
            panic!("{:?}", diags.as_slice());
        };
        assert_eq!(diag.code, DiagCode::CrossStageTypeMismatch);
        assert_eq!((diag.file.as_str(), diag.line), ("per_vertex.gsh", 4));
    }

    #[test]
    fn links_reordered_per_fragment_members_to_their_face_color_outputs() {
        let vertex = "#version 460 compatibility\nout gl_PerVertex { vec4 gl_Position; vec4 gl_BackColor; vec4 gl_FrontSecondaryColor; vec4 gl_TexCoord[2]; };\nvoid main() { gl_Position = vec4(0.0); gl_BackColor = vec4(1.0); }\n";
        let env = Environment::default();
        for (members, matches) in [
            (
                "vec4 gl_TexCoord[2]; vec4 gl_SecondaryColor; vec4 gl_Color;",
                true,
            ),
            ("vec4 gl_TexCoord[2]; vec4 gl_Color;", false),
            (
                "vec4 gl_TexCoord[3]; vec4 gl_SecondaryColor; vec4 gl_Color;",
                false,
            ),
        ] {
            let fragment = format!(
                "#version 460 compatibility\nin gl_PerFragment {{ {members} }};\nout vec4 color;\nvoid main() {{ color = gl_Color; }}\n"
            );
            let diags = link_sources(
                &env,
                &[
                    (StageKind::Vertex, "compat.vsh", vertex),
                    (StageKind::Fragment, "compat.fsh", &fragment),
                ],
            );
            if matches {
                assert!(!diags.has_errors(), "{:?}", diags.as_slice());
            } else {
                let [diag] = diags.as_slice() else {
                    panic!("{:?}", diags.as_slice());
                };
                assert_eq!(diag.code, DiagCode::CrossStageTypeMismatch);
                assert_eq!((diag.file.as_str(), diag.line), ("compat.fsh", 2));
            }
        }
    }

    #[test]
    fn clip_vertex_conflicts_with_a_cross_stage_distance_access_in_dead_code() {
        let vertex = "#version 460 compatibility\nvoid main() { gl_Position = vec4(0.0); gl_ClipDistance[0] = 1.0; }\n";
        let geometry = "#version 460 compatibility\nlayout(points) in;\nlayout(points, max_vertices = 1) out;\nvec4 dead() { return gl_in[0].gl_ClipVertex; }\nvoid main() { gl_Position = gl_in[0].gl_Position; EmitVertex(); }\n";
        let env = Environment::default();
        let diags = link_sources(
            &env,
            &[
                (StageKind::Vertex, "clip.vsh", vertex),
                (StageKind::Geometry, "clip.gsh", geometry),
            ],
        );
        let [diag] = diags.as_slice() else {
            panic!("{:?}", diags.as_slice());
        };
        assert_eq!(diag.code, DiagCode::InvalidLayoutQualifier);
        assert_eq!((diag.file.as_str(), diag.line), ("clip.gsh", 4));
        assert_eq!(
            diag.message,
            "gl_ClipVertex cannot be used together with gl_ClipDistance"
        );
        assert_eq!(
            (diag.notes[0].file.as_deref(), diag.notes[0].line),
            (Some("clip.vsh"), Some(2))
        );

        let declaration_only = "#version 460 compatibility\nout gl_PerVertex { vec4 gl_Position; vec4 gl_ClipVertex; float gl_ClipDistance[1]; };\nvoid main() { gl_Position = vec4(0.0); gl_ClipDistance[0] = 1.0; }\n";
        let diags = link_sources(&env, &[(StageKind::Vertex, "clip.vsh", declaration_only)]);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
    }

    #[test]
    fn unmatched_reachable_fragment_and_geometry_inputs_are_errors() {
        let limits = Limits::default();
        let env = Environment::default();

        // Exact A-58 trigger: VS has no output, FS reads `in vec4 missing`.
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let vs = parse_stage_src(
            StageKind::Vertex,
            "missing.vsh",
            "#version 450 core\nvoid main() { gl_Position = vec4(0.0); }\n",
            &env,
            &limits,
            &mut diags,
        );
        let fs = parse_stage_src(
            StageKind::Fragment,
            "missing.fsh",
            "#version 450 core\nin vec4 missing;\nlayout(location = 0) out vec4 o;\nvoid main() { o = missing; }\n",
            &env,
            &limits,
            &mut diags,
        );
        let _ = check_and_link_program(&[vs, fs], &env, &limits, &mut diags);
        assert!(
            diags.as_slice().iter().any(|d| {
                d.code == DiagCode::VaryingTypeMismatch
                    && d.stage == Some(StageKind::Fragment)
                    && d.file == "missing.fsh"
                    && d.line == 2
                    && d.message.contains("missing")
            }),
            "{:?}",
            diags.as_slice()
        );

        // Unmatched unread fragment input is allowed per GLSL 4.60 §4.3.4.
        let mut diags_unused = DiagnosticBag::new(limits.max_diagnostics);
        let vs_u = parse_stage_src(
            StageKind::Vertex,
            "unused.vsh",
            "#version 450 core\nvoid main() { gl_Position = vec4(0.0); }\n",
            &env,
            &limits,
            &mut diags_unused,
        );
        let fs_u = parse_stage_src(
            StageKind::Fragment,
            "unused.fsh",
            "#version 450 core\nin vec4 unused_in;\nlayout(location = 0) out vec4 o;\nvoid main() { o = vec4(1.0); }\n",
            &env,
            &limits,
            &mut diags_unused,
        );
        let _ = check_and_link_program(&[vs_u, fs_u], &env, &limits, &mut diags_unused);
        assert!(
            diags_unused.as_slice().is_empty(),
            "{:?}",
            diags_unused.as_slice()
        );

        // Unmatched reachable geometry input is an error.
        let mut diags_gs = DiagnosticBag::new(limits.max_diagnostics);
        let vs_g = parse_stage_src(
            StageKind::Vertex,
            "geo.vsh",
            "#version 450 core\nvoid main() { gl_Position = vec4(0.0); }\n",
            &env,
            &limits,
            &mut diags_gs,
        );
        let gs_g = parse_stage_src(
            StageKind::Geometry,
            "geo.gsh",
            "#version 450 core\nlayout(triangles) in;\nlayout(triangle_strip, max_vertices = 3) out;\nin vec4 missing_g[];\nvoid main() { gl_Position = missing_g[0]; EmitVertex(); EndPrimitive(); }\n",
            &env,
            &limits,
            &mut diags_gs,
        );
        let _ = check_and_link_program(&[vs_g, gs_g], &env, &limits, &mut diags_gs);
        assert!(
            diags_gs.as_slice().iter().any(|d| {
                d.code == DiagCode::VaryingTypeMismatch
                    && d.stage == Some(StageKind::Geometry)
                    && d.file == "geo.gsh"
                    && d.line == 4
                    && d.message.contains("missing_g")
            }),
            "{:?}",
            diags_gs.as_slice()
        );

        // Unmatched reachable unnamed interface block input is an error.
        let mut diags_blk = DiagnosticBag::new(limits.max_diagnostics);
        let vs_b = parse_stage_src(
            StageKind::Vertex,
            "blk.vsh",
            "#version 450 core\nvoid main() { gl_Position = vec4(0.0); }\n",
            &env,
            &limits,
            &mut diags_blk,
        );
        let fs_b = parse_stage_src(
            StageKind::Fragment,
            "blk.fsh",
            "#version 450 core\nin MissingBlock { vec4 col; };\nlayout(location = 0) out vec4 o;\nvoid main() { o = col; }\n",
            &env,
            &limits,
            &mut diags_blk,
        );
        let _ = check_and_link_program(&[vs_b, fs_b], &env, &limits, &mut diags_blk);
        assert!(
            diags_blk.as_slice().iter().any(|d| {
                d.code == DiagCode::VaryingTypeMismatch
                    && d.stage == Some(StageKind::Fragment)
                    && d.message.contains("MissingBlock")
            }),
            "{:?}",
            diags_blk.as_slice()
        );
    }

    #[test]
    fn rejects_non_array_geometry_input_and_cross_stage_row_major_or_image_array_conflicts() {
        let limits = Limits::default();
        let env = Environment::default();

        // Non-arrayed geometry input must error instead of silently matching VS output.
        let mut vs = empty_stage(StageKind::Vertex);
        vs.source_map = make_source_map("a.vsh", &[(0, 64, 1, 1)]);
        add_main(&mut vs, Vec::new(), false);
        let mut gs = empty_stage(StageKind::Geometry);
        gs.source_map = make_source_map("a.gsh", &[(0, 64, 1, 1)]);
        add_main(&mut gs, Vec::new(), false);
        let v_f32 = vs.types.intern(Type::Scalar(ScalarTy::F32));
        let g_f32 = gs.types.intern(Type::Scalar(ScalarTy::F32));
        add_global_at(
            &mut vs,
            "x",
            v_f32,
            SymbolKind::StageOutput,
            Span::new(0, 1),
        );
        add_global_at(&mut gs, "x", g_f32, SymbolKind::StageInput, Span::new(0, 1));
        let mut stages = BTreeMap::new();
        stages.insert(StageKind::Vertex, vs);
        stages.insert(StageKind::Geometry, gs);
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let _ = link_typed_stages(stages, &env, &limits, &mut diags);
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::VaryingTypeMismatch
                    && d.message.contains("must be an array")),
            "{:?}",
            diags.as_slice()
        );

        // Cross-stage row_major vs column_major matrix in UBO must error.
        let mut vs = empty_stage(StageKind::Vertex);
        vs.source_map = make_source_map("m.vsh", &[(0, 64, 1, 1)]);
        add_main(&mut vs, Vec::new(), false);
        let mut fs = empty_stage(StageKind::Fragment);
        fs.source_map = make_source_map("m.fsh", &[(0, 64, 1, 1)]);
        add_main(&mut fs, Vec::new(), false);
        let v_mat4 = vs.types.mat(ScalarTy::F32, VecSize::Four, VecSize::Four);
        let f_mat4 = fs.types.mat(ScalarTy::F32, VecSize::Four, VecSize::Four);
        let mut v_field = test_util::make_field("m", v_mat4, Some(0));
        v_field.matrix_stride = Some(16);
        v_field.row_major = true;
        let v_ubo = vs.types.intern(Type::Struct(StructDef {
            name: Some("Mats".into()),
            fields: vec![v_field],
            layout: None,
            size: 64,
            align: 16,
            is_interface_block: true,
        }));
        let mut f_field = test_util::make_field("m", f_mat4, Some(0));
        f_field.matrix_stride = Some(16);
        let f_ubo = fs.types.intern(Type::Struct(StructDef {
            name: Some("Mats".into()),
            fields: vec![f_field],
            layout: None,
            size: 64,
            align: 16,
            is_interface_block: true,
        }));
        add_global_at(
            &mut vs,
            "Mats",
            v_ubo,
            SymbolKind::UniformBlock {
                block_name: "Mats".into(),
            },
            Span::new(0, 4),
        );
        add_global_at(
            &mut fs,
            "Mats",
            f_ubo,
            SymbolKind::UniformBlock {
                block_name: "Mats".into(),
            },
            Span::new(0, 4),
        );

        // Arrayed storage image with conflicting explicit formats must report ImageFormatMismatch.
        let v_img = vs.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Rgba16f,
            access: StorageAccess::READ_ONLY,
        });
        let v_img_arr = vs.types.intern(Type::Array {
            elem: v_img,
            size: ArraySize::Constant(2),
            stride: None,
        });
        let f_img = fs.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Rgba8,
            access: StorageAccess::WRITE_ONLY,
        });
        let f_img_arr = fs.types.intern(Type::Array {
            elem: f_img,
            size: ArraySize::Constant(2),
            stride: None,
        });
        add_global_at(
            &mut vs,
            "imgs",
            v_img_arr,
            SymbolKind::StorageImage,
            Span::new(5, 9),
        );
        add_global_at(
            &mut fs,
            "imgs",
            f_img_arr,
            SymbolKind::StorageImage,
            Span::new(5, 9),
        );

        // Matching arrayed storage image with one side unspecified format must succeed.
        let v_img_ok = vs.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Rgba16f,
            access: StorageAccess::READ_ONLY,
        });
        let v_img_ok_arr = vs.types.intern(Type::Array {
            elem: v_img_ok,
            size: ArraySize::Constant(2),
            stride: None,
        });
        let f_img_ok = fs.types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Unspecified,
            access: StorageAccess::WRITE_ONLY,
        });
        let f_img_ok_arr = fs.types.intern(Type::Array {
            elem: f_img_ok,
            size: ArraySize::Constant(2),
            stride: None,
        });
        add_global_at(
            &mut vs,
            "imgs_ok",
            v_img_ok_arr,
            SymbolKind::StorageImage,
            Span::new(10, 17),
        );
        add_global_at(
            &mut fs,
            "imgs_ok",
            f_img_ok_arr,
            SymbolKind::StorageImage,
            Span::new(10, 17),
        );

        let mut stages = BTreeMap::new();
        stages.insert(StageKind::Vertex, vs);
        stages.insert(StageKind::Fragment, fs);
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let _ = link_typed_stages(stages, &env, &limits, &mut diags);
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::CrossStageTypeMismatch && d.message.contains("Mats")),
            "{:?}",
            diags.as_slice()
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::ImageFormatMismatch && d.message.contains("imgs")),
            "{:?}",
            diags.as_slice()
        );
        assert!(
            !diags
                .as_slice()
                .iter()
                .any(|d| d.message.contains("imgs_ok")),
            "{:?}",
            diags.as_slice()
        );
    }
}
