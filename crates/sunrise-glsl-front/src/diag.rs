use std::fmt;

use crate::hir::TypedStage;
use crate::span::{Origin, SourceMap, Span};
use crate::stage::StageKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Severity {
    Error,
    Warning,
    Note,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DialectLeniency {
    UndeclaredExtensionBuiltin,
    ForcedCompatibilityBuiltin,
    ComputeCompatibilityState,
    SharedPackedAsStd140,
    FixedBuiltinArrayExtent,
    NonFragmentTextureBias,
    DynamicTextureOffset,
    DynamicGatherComponent,
    FloatInIf,
    LegacyOctal,
    LenientPreprocessor,
    LooseDeclarationSyntax,
    UnlinkedUnreachableVarying,
    WrongStageBuiltinInUnreachableFunction,
    NonFiniteConstFallback,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DiagCode {
    DialectLeniency(DialectLeniency),
    IncludeIoError,
    IncludeNotFound,
    IncludeCycle,
    IncludeDepthExceeded,
    SourceTooLarge,
    ExpandedTooLarge,
    PreprocessorSyntax,
    MacroWorkExceeded,
    MacroDepthExceeded,
    ConditionDepthExceeded,
    ErrorDirective,
    InvalidVersion,
    InvalidToken,
    IntLiteralOverflow,
    TokenLimitExceeded,
    UnexpectedToken,
    ParseDepthExceeded,
    NodeLimitExceeded,
    UndeclaredIdentifier,
    RedeclaredIdentifier,
    TypeMismatch,
    NoMatchingOverload,
    AmbiguousOverload,
    NotConstExpr,
    NonFiniteConstExpr,
    ConstEvalLimitExceeded,
    DivisionByZero,
    InvalidArraySize,
    TypeDepthExceeded,
    TypeTooLarge,
    LocationOverflow,
    ComponentOverflow,
    InterfaceLimitExceeded,
    InvalidSwizzle,
    NotAnLValue,
    RecursionForbidden,
    MissingEntryPoint,
    InvalidLayoutQualifier,
    UnsupportedExtension,
    UnsupportedStage,
    UnsupportedFeature,
    CrossStageTypeMismatch,
    VaryingTypeMismatch,
    UndeclaredResource,
    SamplerLimitExceeded,
    WorkgroupLimitExceeded,
    GeometryLimitExceeded,
    MonomorphizationLimitExceeded,
    BufferBoolUnsupported,
    ImageFormatMissing,
    ImageFormatMismatch,
    UniformDefaultMismatch,
    UniformDefaultNonConst,
    PushConstantSizeExceeded,
    NagaValidationError,
    InternalError,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagNote {
    pub file: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub message: String,
}

// WARN(spec-reading): unresolvable or absent spans fall back to the first file in the source map with no line/column, no rule found
pub(crate) fn resolve_span_location(
    source_map: Option<&SourceMap>,
    span: Option<Span>,
) -> (Option<String>, Option<u32>, Option<u32>) {
    match (source_map, span) {
        (Some(sm), Some(sp)) => match sm.resolve_span(sp) {
            Some(Origin { file, line, column }) => (
                Some(sm.file_name(file).to_owned()),
                Some(line),
                Some(column),
            ),
            None => (sm.files.first().cloned(), None, None),
        },
        (Some(sm), None) => (sm.files.first().cloned(), None, None),
        (None, _) => (None, None, None),
    }
}

impl DiagNote {
    pub fn from_span(
        source_map: Option<&SourceMap>,
        span: Option<Span>,
        message: impl Into<String>,
    ) -> Self {
        let (file, line, column) = resolve_span_location(source_map, span);
        Self {
            file,
            line,
            column,
            message: message.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: DiagCode,
    pub stage: Option<StageKind>,
    pub file: String,
    pub line: u32,
    pub column: u32,
    pub span: Option<Span>,
    pub message: String,
    pub notes: Vec<DiagNote>,
}

impl Diagnostic {
    pub fn new(
        severity: Severity,
        code: DiagCode,
        stage: Option<StageKind>,
        source_map: Option<&SourceMap>,
        span: Option<Span>,
        message: impl Into<String>,
    ) -> Self {
        let (file, line, column) = resolve_span_location(source_map, span);
        Self {
            severity,
            code,
            stage,
            file: file.unwrap_or_default(),
            line: line.unwrap_or(0),
            column: column.unwrap_or(0),
            span,
            message: message.into(),
            notes: Vec::new(),
        }
    }

    pub fn with_note(mut self, note: DiagNote) -> Self {
        self.notes.push(note);
        self
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.file.is_empty() && self.line > 0 {
            if self.column > 0 {
                write!(
                    f,
                    "{}:{}:{}: {}",
                    self.file, self.line, self.column, self.message
                )
            } else {
                write!(f, "{}:{}: {}", self.file, self.line, self.message)
            }
        } else if !self.file.is_empty() {
            write!(f, "{}: {}", self.file, self.message)
        } else {
            write!(f, "{}", self.message)
        }
    }
}

#[derive(Clone, Debug)]
pub struct DiagnosticBag {
    items: Vec<Diagnostic>,
    max_items: usize,
    has_errors: bool,
}

impl Default for DiagnosticBag {
    fn default() -> Self {
        Self::new(crate::limits::Limits::default().max_diagnostics)
    }
}

impl DiagnosticBag {
    pub fn new(max_items: usize) -> Self {
        Self {
            items: Vec::new(),
            max_items,
            has_errors: false,
        }
    }

    pub fn push(&mut self, diag: Diagnostic) {
        if diag.severity == Severity::Warning
            && matches!(diag.code, DiagCode::DialectLeniency(_))
            && let Some(existing) = self.items.iter_mut().find(|existing| {
                existing.severity == Severity::Warning
                    && existing.code == diag.code
                    && existing.stage == diag.stage
            })
        {
            if existing.line == 0 && diag.line > 0 {
                *existing = diag;
            }
            return;
        }

        let is_error = diag.severity == Severity::Error;
        if is_error {
            self.has_errors = true;
        }
        if self.items.len() < self.max_items {
            self.items.push(diag);
        } else if is_error {
            // Evict a trailing non-error so warnings never crowd out a failing error diagnostic.
            if let Some(idx) = self
                .items
                .iter()
                .rposition(|d| d.severity != Severity::Error)
            {
                self.items.remove(idx);
                self.items.push(diag);
            } else if self.items.is_empty() {
                // Keep the first error even when `max_items == 0` so failed builds are never silent.
                self.items.push(diag);
            }
        }
    }

    #[inline]
    pub fn has_errors(&self) -> bool {
        self.has_errors
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn as_slice(&self) -> &[Diagnostic] {
        &self.items
    }

    pub fn into_vec(self) -> Vec<Diagnostic> {
        self.items
    }

    pub fn extend(&mut self, iter: impl IntoIterator<Item = Diagnostic>) {
        for d in iter {
            self.push(d);
        }
    }

    pub(crate) fn error(
        &mut self,
        code: DiagCode,
        stage: Option<StageKind>,
        source_map: Option<&SourceMap>,
        span: Option<Span>,
        msg: impl Into<String>,
    ) {
        self.push(Diagnostic::new(
            Severity::Error,
            code,
            stage,
            source_map,
            span,
            msg,
        ));
    }

    pub(crate) fn error_with_notes(
        &mut self,
        code: DiagCode,
        stage: Option<StageKind>,
        source_map: Option<&SourceMap>,
        span: Option<Span>,
        msg: impl Into<String>,
        notes: Vec<DiagNote>,
    ) {
        let mut diag = Diagnostic::new(Severity::Error, code, stage, source_map, span, msg);
        diag.notes = notes;
        self.push(diag);
    }

    pub(crate) fn stage_error(
        &mut self,
        stage: &TypedStage,
        code: DiagCode,
        span: Option<Span>,
        msg: impl Into<String>,
    ) {
        self.push(Diagnostic::new(
            Severity::Error,
            code,
            Some(stage.stage),
            Some(&stage.source_map),
            span,
            msg,
        ));
    }

    pub(crate) fn warn_leniency(
        &mut self,
        rule: DialectLeniency,
        stage: StageKind,
        source_map: Option<&SourceMap>,
        span: Span,
        msg: impl Into<String>,
    ) {
        if span.is_synthetic() {
            return;
        }
        self.push(Diagnostic::new(
            Severity::Warning,
            DiagCode::DialectLeniency(rule),
            Some(stage),
            source_map,
            Some(span),
            msg,
        ));
    }

    pub(crate) fn stage_warning(
        &mut self,
        stage: &TypedStage,
        code: DiagCode,
        span: Option<Span>,
        msg: impl Into<String>,
    ) {
        self.push(Diagnostic::new(
            Severity::Warning,
            code,
            Some(stage.stage),
            Some(&stage.source_map),
            span,
            msg,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(severity: Severity, code: DiagCode, msg: &str) -> Diagnostic {
        Diagnostic::new(severity, code, None, None, None, msg)
    }

    #[test]
    fn warnings_cannot_crowd_out_error() {
        let mut bag = DiagnosticBag::new(3);
        bag.push(mk(Severity::Warning, DiagCode::PreprocessorSyntax, "w1"));
        bag.push(mk(Severity::Warning, DiagCode::PreprocessorSyntax, "w2"));
        bag.push(mk(Severity::Note, DiagCode::PreprocessorSyntax, "n3"));
        bag.push(mk(Severity::Error, DiagCode::TypeMismatch, "e1"));

        assert!(bag.has_errors());
        assert_eq!(bag.as_slice().len(), 3);
        assert_eq!(bag.as_slice()[0].message, "w1");
        assert_eq!(bag.as_slice()[1].message, "w2");
        assert_eq!(bag.as_slice()[2].severity, Severity::Error);
        assert_eq!(bag.as_slice()[2].message, "e1");
    }

    #[test]
    fn multiple_errors_evict_warnings_up_to_cap() {
        let mut bag = DiagnosticBag::new(2);
        bag.push(mk(Severity::Warning, DiagCode::PreprocessorSyntax, "w1"));
        bag.push(mk(Severity::Warning, DiagCode::PreprocessorSyntax, "w2"));
        bag.push(mk(Severity::Error, DiagCode::TypeMismatch, "e1"));
        bag.push(mk(Severity::Error, DiagCode::TypeMismatch, "e2"));
        bag.push(mk(Severity::Error, DiagCode::TypeMismatch, "e3"));

        assert!(bag.has_errors());
        assert_eq!(bag.as_slice().len(), 2);
        assert!(bag.as_slice().iter().all(|d| d.severity == Severity::Error));
        assert_eq!(bag.as_slice()[0].message, "e1");
        assert_eq!(bag.as_slice()[1].message, "e2");
    }

    #[test]
    fn default_and_zero_cap_bags_never_drop_first_error() {
        let mut def = DiagnosticBag::default();
        def.push(mk(Severity::Error, DiagCode::InternalError, "default-err"));
        assert!(def.has_errors());
        assert_eq!(def.as_slice().len(), 1);
        assert_eq!(def.as_slice()[0].message, "default-err");

        let mut zero = DiagnosticBag::new(0);
        zero.push(mk(Severity::Warning, DiagCode::PreprocessorSyntax, "w"));
        assert!(zero.is_empty());
        zero.push(mk(Severity::Error, DiagCode::TypeMismatch, "e1"));
        zero.push(mk(Severity::Error, DiagCode::TypeMismatch, "e2"));
        assert!(zero.has_errors());
        assert_eq!(zero.as_slice().len(), 1);
        assert_eq!(zero.as_slice()[0].message, "e1");
    }

    #[test]
    fn leniency_warnings_keep_the_first_location_per_rule_and_stage_on_merge() {
        use crate::test_util::make_source_map;

        let source_map = make_source_map("test.glsl", &[(0, 20, 7, 1)]);
        let rule = DialectLeniency::LegacyOctal;
        let mut bag = DiagnosticBag::new(3);
        bag.warn_leniency(
            rule,
            StageKind::Vertex,
            Some(&source_map),
            Span::new(5, 6),
            "first vertex use",
        );

        let mut phase = DiagnosticBag::new(3);
        phase.warn_leniency(
            rule,
            StageKind::Vertex,
            Some(&source_map),
            Span::new(2, 3),
            "second vertex use",
        );
        phase.warn_leniency(
            rule,
            StageKind::Fragment,
            Some(&source_map),
            Span::new(5, 6),
            "first fragment use",
        );
        phase.warn_leniency(
            DialectLeniency::LooseDeclarationSyntax,
            StageKind::Vertex,
            Some(&source_map),
            Span::new(8, 9),
            "another rule",
        );
        bag.extend(phase.into_vec());

        let [vertex, fragment, another_rule] = bag.as_slice() else {
            panic!("expected one warning per rule and stage");
        };
        assert_eq!(vertex.severity, Severity::Warning);
        assert_eq!(vertex.code, DiagCode::DialectLeniency(rule));
        assert_eq!(vertex.stage, Some(StageKind::Vertex));
        assert_eq!(vertex.file, "test.glsl");
        assert_eq!((vertex.line, vertex.column), (7, 6));
        assert_eq!(vertex.message, "first vertex use");
        assert_eq!(fragment.stage, Some(StageKind::Fragment));
        assert_eq!(fragment.message, "first fragment use");
        assert_eq!(
            another_rule.code,
            DiagCode::DialectLeniency(DialectLeniency::LooseDeclarationSyntax)
        );
        assert!(!bag.has_errors());
    }

    #[test]
    fn leniency_warnings_prefer_an_authored_location_and_skip_synthetic_spans() {
        use crate::test_util::make_source_map;

        let source_map = make_source_map("test.glsl", &[(0, 10, 7, 1)]);
        let rule = DialectLeniency::LegacyOctal;
        let mut bag = DiagnosticBag::new(1);
        bag.warn_leniency(
            rule,
            StageKind::Fragment,
            Some(&source_map),
            Span::SYNTHETIC,
            "synthetic use",
        );
        assert!(bag.is_empty());

        bag.warn_leniency(
            rule,
            StageKind::Fragment,
            None,
            Span::new(1, 2),
            "unmapped use",
        );
        bag.warn_leniency(
            rule,
            StageKind::Fragment,
            Some(&source_map),
            Span::new(3, 4),
            "mapped use",
        );
        let [warning] = bag.as_slice() else {
            panic!("expected one warning");
        };
        assert_eq!(warning.message, "mapped use");
        assert_eq!((warning.line, warning.column), (7, 4));
    }

    #[test]
    fn error_stage_error_and_stage_warning_populate_origin_and_severity() {
        use crate::test_util::{empty_stage, make_source_map};

        let sm = make_source_map("test.glsl", &[(0, 20, 7, 1)]);
        let mut stage = empty_stage(StageKind::Fragment);
        stage.source_map = sm.clone();

        let note = DiagNote {
            file: Some("prev.glsl".to_owned()),
            line: Some(3),
            column: Some(1),
            message: "previous declaration".to_owned(),
        };

        let mut bag = DiagnosticBag::new(8);
        bag.error(
            DiagCode::InvalidToken,
            Some(StageKind::Vertex),
            Some(&sm),
            Some(Span::new(2, 4)),
            "bad token",
        );
        bag.error_with_notes(
            DiagCode::CrossStageTypeMismatch,
            Some(StageKind::Fragment),
            Some(&sm),
            Some(Span::new(1, 3)),
            "type mismatch",
            vec![note.clone()],
        );
        bag.stage_error(
            &stage,
            DiagCode::TypeMismatch,
            Some(Span::new(4, 6)),
            "bad type",
        );
        bag.stage_warning(
            &stage,
            DiagCode::UniformDefaultMismatch,
            Some(Span::new(0, 1)),
            "warn msg",
        );

        assert!(bag.has_errors());
        let items = bag.as_slice();
        assert_eq!(items.len(), 4);
        assert_eq!(items[0].severity, Severity::Error);
        assert_eq!(items[0].stage, Some(StageKind::Vertex));
        assert_eq!(items[0].file, "test.glsl");
        assert_eq!(items[0].line, 7);
        assert_eq!(items[0].column, 3);
        assert_eq!(items[1].severity, Severity::Error);
        assert_eq!(items[1].code, DiagCode::CrossStageTypeMismatch);
        assert_eq!(items[1].stage, Some(StageKind::Fragment));
        assert_eq!(items[1].file, "test.glsl");
        assert_eq!(items[1].line, 7);
        assert_eq!(items[1].column, 2);
        assert_eq!(items[1].notes, vec![note]);
        assert_eq!(items[2].severity, Severity::Error);
        assert_eq!(items[2].stage, Some(StageKind::Fragment));
        assert_eq!(items[2].column, 5);
        assert_eq!(items[3].severity, Severity::Warning);
        assert_eq!(items[3].stage, Some(StageKind::Fragment));
        assert_eq!(items[3].column, 1);
    }

    #[test]
    fn diag_note_from_span_matches_diagnostic_resolution_and_fallbacks() {
        use crate::test_util::make_source_map;

        let sm = make_source_map("shader.frag", &[(0, 10, 4, 2)]);

        let resolved = DiagNote::from_span(Some(&sm), Some(Span::new(3, 5)), "resolved");
        assert_eq!(resolved.file.as_deref(), Some("shader.frag"));
        assert_eq!(resolved.line, Some(4));
        assert_eq!(resolved.column, Some(5));
        assert_eq!(resolved.message, "resolved");

        let unresolvable =
            DiagNote::from_span(Some(&sm), Some(Span::SYNTHETIC), "synthetic fallback");
        assert_eq!(unresolvable.file.as_deref(), Some("shader.frag"));
        assert_eq!(unresolvable.line, None);
        assert_eq!(unresolvable.column, None);

        let no_span = DiagNote::from_span(Some(&sm), None, "no span fallback");
        assert_eq!(no_span.file.as_deref(), Some("shader.frag"));
        assert_eq!(no_span.line, None);
        assert_eq!(no_span.column, None);

        let empty_sm = SourceMap::default();
        let empty_fallback = DiagNote::from_span(Some(&empty_sm), None, "empty sm");
        assert_eq!(empty_fallback.file, None);
        assert_eq!(empty_fallback.line, None);
        assert_eq!(empty_fallback.column, None);

        let no_sm = DiagNote::from_span(None, Some(Span::new(3, 5)), "no sm");
        assert_eq!(no_sm.file, None);
        assert_eq!(no_sm.line, None);
        assert_eq!(no_sm.column, None);

        let diag_unresolvable = Diagnostic::new(
            Severity::Error,
            DiagCode::InternalError,
            None,
            Some(&sm),
            Some(Span::SYNTHETIC),
            "err",
        );
        assert_eq!(diag_unresolvable.file, "shader.frag");
        assert_eq!(diag_unresolvable.line, 0);
        assert_eq!(diag_unresolvable.column, 0);
    }
}
