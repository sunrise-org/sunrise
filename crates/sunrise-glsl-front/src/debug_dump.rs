mod hir_print;
mod naga_dump;
mod preproc;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use crate::diag::Diagnostic;
use crate::hir::{LoweredProgram, TypedProgram, TypedStage};
use crate::pp::PreprocessedStage;
use crate::result::{
    CommentDirectiveEntry, CompiledProgram, ConstDirectiveEntry, ProgramReflection, UsedResources,
};
use crate::stage::StageKind;
use crate::types::TypeArena;

pub use hir_print::{
    PrintOptions, format_entry_interface, format_typed_stage, format_typed_stage_with_options,
};
pub use naga_dump::{
    format_diagnostics, format_naga_module, format_naga_structural, format_reflection,
};
pub use preproc::format_preprocessed_line_table;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DumpPass {
    Preprocessed,
    AfterSema,
    AfterBuiltins,
    AfterGeometryFold,
    AfterUniformsBuffers,
    AfterCombinedSamplers,
    AfterImageParams,
    AfterAtomics,
    AfterCompute,
    AfterStageWrapper,
    Emitted,
}

impl DumpPass {
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Preprocessed => "00-preprocessed",
            Self::AfterSema => "01-after-sema",
            Self::AfterBuiltins => "02-after-builtins",
            Self::AfterGeometryFold => "03-after-geometry-fold",
            Self::AfterUniformsBuffers => "04-after-uniforms-buffers",
            Self::AfterCombinedSamplers => "05-after-combined-samplers",
            Self::AfterImageParams => "06-after-image-params",
            Self::AfterAtomics => "07-after-atomics",
            Self::AfterCompute => "08-after-compute",
            Self::AfterStageWrapper => "09-after-stage-wrapper",
            Self::Emitted => "10-emitted",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DumpArtifactKind {
    PreprocessedSource,
    LineTable,
    Hir,
    NagaWgsl,
    NagaIr,
    Diagnostics,
    Reflection,
}

impl DumpArtifactKind {
    pub const fn suffix(self) -> &'static str {
        match self {
            Self::PreprocessedSource => "glsl",
            Self::LineTable => "lines.txt",
            Self::Hir => "hir.glsl",
            Self::NagaWgsl => "wgsl",
            Self::NagaIr => "naga.txt",
            Self::Diagnostics => "diagnostics.txt",
            Self::Reflection => "reflection.txt",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DumpArtifactMeta {
    pub pass: DumpPass,
    pub stage: Option<StageKind>,
    pub kind: DumpArtifactKind,
    pub file_name: String,
}

impl DumpArtifactMeta {
    pub fn new(pass: DumpPass, stage: Option<StageKind>, kind: DumpArtifactKind) -> Self {
        let file_name = match stage {
            Some(s) => format!("{}.{}.{}", pass.slug(), stage_slug(s), kind.suffix()),
            None => format!("{}.{}", pass.slug(), kind.suffix()),
        };
        Self {
            pass,
            stage,
            kind,
            file_name,
        }
    }
}

pub trait DumpSink {
    fn write_artifact(&mut self, meta: &DumpArtifactMeta, content: &str);
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryDumpSink {
    by_name: BTreeMap<String, String>,
    ordered: Vec<(DumpArtifactMeta, String)>,
}

impl MemoryDumpSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, file_name: &str) -> Option<&str> {
        self.by_name.get(file_name).map(String::as_str)
    }

    pub fn entries(&self) -> &BTreeMap<String, String> {
        &self.by_name
    }

    pub fn ordered(&self) -> &[(DumpArtifactMeta, String)] {
        &self.ordered
    }
}

impl DumpSink for MemoryDumpSink {
    fn write_artifact(&mut self, meta: &DumpArtifactMeta, content: &str) {
        self.by_name
            .insert(meta.file_name.clone(), content.to_owned());
        self.ordered.push((meta.clone(), content.to_owned()));
    }
}

pub(crate) const fn stage_slug(stage: StageKind) -> &'static str {
    match stage {
        StageKind::Vertex => "vert",
        StageKind::TessControl => "tesc",
        StageKind::TessEvaluation => "tese",
        StageKind::Geometry => "geom",
        StageKind::Fragment => "frag",
        StageKind::Compute => "comp",
    }
}

pub fn dump_preprocessed_stage(sink: &mut dyn DumpSink, stage: &PreprocessedStage) {
    let src_meta = DumpArtifactMeta::new(
        DumpPass::Preprocessed,
        Some(stage.stage),
        DumpArtifactKind::PreprocessedSource,
    );
    sink.write_artifact(&src_meta, &stage.text);

    let line_meta = DumpArtifactMeta::new(
        DumpPass::Preprocessed,
        Some(stage.stage),
        DumpArtifactKind::LineTable,
    );
    let table = format_preprocessed_line_table(stage);
    sink.write_artifact(&line_meta, &table);
}

pub fn dump_preprocessed(sink: &mut dyn DumpSink, stages: &[PreprocessedStage]) {
    // Emit in canonical StageKind order so multi-stage dumps stay deterministic regardless of input slice order.
    let mut by_stage: BTreeMap<StageKind, &PreprocessedStage> = BTreeMap::new();
    for stage in stages {
        by_stage.insert(stage.stage, stage);
    }
    for stage in by_stage.into_values() {
        dump_preprocessed_stage(sink, stage);
    }
}

pub fn dump_typed_stage(sink: &mut dyn DumpSink, pass: DumpPass, stage: &TypedStage) {
    dump_typed_stage_with_options(sink, pass, stage, &PrintOptions::default());
}

pub fn dump_typed_stage_with_options(
    sink: &mut dyn DumpSink,
    pass: DumpPass,
    stage: &TypedStage,
    opts: &PrintOptions,
) {
    let meta = DumpArtifactMeta::new(pass, Some(stage.stage), DumpArtifactKind::Hir);
    let text = format_typed_stage_with_options(stage, opts);
    sink.write_artifact(&meta, &text);
}

pub fn dump_typed_program(sink: &mut dyn DumpSink, pass: DumpPass, program: &TypedProgram) {
    for stage in program.stages.values() {
        dump_typed_stage(sink, pass, stage);
    }
}

pub fn dump_lowered_program(sink: &mut dyn DumpSink, pass: DumpPass, lowered: &LoweredProgram) {
    let opts = PrintOptions::default();
    for (&stage_kind, stage) in &lowered.stages {
        let mut text = format_typed_stage_with_options(stage, &opts);
        if let Some(iface) = lowered.entries.get(&stage_kind) {
            text.push('\n');
            text.push_str(&format_entry_interface(iface, &stage.types));
        }
        let meta = DumpArtifactMeta::new(pass, Some(stage_kind), DumpArtifactKind::Hir);
        sink.write_artifact(&meta, &text);
    }
}

pub fn dump_diagnostics(sink: &mut dyn DumpSink, pass: DumpPass, diagnostics: &[Diagnostic]) {
    let meta = DumpArtifactMeta::new(pass, None, DumpArtifactKind::Diagnostics);
    let text = format_diagnostics(diagnostics);
    sink.write_artifact(&meta, &text);
}

pub fn dump_reflection(
    sink: &mut dyn DumpSink,
    pass: DumpPass,
    reflection: &ProgramReflection,
    used: &UsedResources,
    const_directives: &[ConstDirectiveEntry],
    comment_directives: &[CommentDirectiveEntry],
) {
    let meta = DumpArtifactMeta::new(pass, None, DumpArtifactKind::Reflection);
    let text = format_reflection(reflection, used, const_directives, comment_directives);
    sink.write_artifact(&meta, &text);
}

pub fn dump_compiled_program(sink: &mut dyn DumpSink, compiled: &CompiledProgram) {
    for (&stage_kind, stage_mod) in &compiled.stages {
        let (kind, text) = format_naga_module(stage_mod);
        let meta = DumpArtifactMeta::new(DumpPass::Emitted, Some(stage_kind), kind);
        sink.write_artifact(&meta, &text);
    }
    dump_reflection(
        sink,
        DumpPass::Emitted,
        &compiled.reflection,
        &compiled.used,
        &compiled.const_directives,
        &compiled.comment_directives,
    );
    dump_diagnostics(sink, DumpPass::Emitted, &compiled.diagnostics);
}

pub(crate) fn format_type_for_arena(types: &TypeArena, id: crate::types::TypeId) -> String {
    hir_print::format_standalone_type(types, id)
}
