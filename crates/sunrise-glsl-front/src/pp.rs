pub mod condition;
pub(crate) mod engine;
pub mod macros;

use crate::diag::Diagnostic;
use crate::limits::Limits;
use crate::span::{Origin, SourceMap, Span};
use crate::stage::{ExtensionDirective, PragmaDirective, StageKind, VersionDirective};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IncludeKind {
    Angle,
    Quote,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IncludeRequest<'a> {
    pub kind: IncludeKind,
    pub directive: &'a str,
    pub path: &'a str,
    pub from_file: &'a str,
    pub from_dir: &'a str,
    /// Maximum bytes to read or copy for the include source, excluding the byte used to detect overflow.
    pub remaining_source_bytes: usize,
    /// Maximum combined byte length of the returned filename and directory.
    pub remaining_metadata_bytes: usize,
}

impl IncludeRequest<'_> {
    pub fn check_source_size(&self, bytes: usize) -> Result<(), IncludeError> {
        if bytes > self.remaining_source_bytes {
            return Err(IncludeError::SourceTooLarge {
                bytes,
                limit: self.remaining_source_bytes,
            });
        }
        Ok(())
    }

    pub fn check_metadata_size(&self, bytes: usize) -> Result<(), IncludeError> {
        if bytes > self.remaining_metadata_bytes {
            return Err(IncludeError::MetadataTooLarge {
                bytes,
                limit: self.remaining_metadata_bytes,
            });
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IncludeError {
    Io(String),
    SourceTooLarge { bytes: usize, limit: usize },
    MetadataTooLarge { bytes: usize, limit: usize },
}

pub trait IncludeResolver {
    fn resolve(&self, req: IncludeRequest<'_>) -> Result<Option<ResolvedInclude>, IncludeError>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedInclude {
    pub file: String,
    pub dir: String,
    pub source: String,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NoIncludes;

impl IncludeResolver for NoIncludes {
    fn resolve(&self, _req: IncludeRequest<'_>) -> Result<Option<ResolvedInclude>, IncludeError> {
        Ok(None)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacroDefine {
    pub name: String,
    pub value: String,
}

impl MacroDefine {
    pub fn flag(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: String::new(),
        }
    }

    pub fn value(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialectPolicy {
    pub lenient_conditionals: bool,
    pub allow_float_in_if: bool,
    pub allow_legacy_octal: bool,
    pub preserve_block_comments: bool,
    pub once_directives: Vec<String>,
    pub default_version: VersionDirective,
    pub allow_non_finite_const_fallback: bool,
    pub desktop_keyword_compat: bool,
    /// Makes compatibility-profile built-ins visible regardless of declared version and profile without changing `version.profile`.
    pub force_compatibility_builtins: bool,
    pub allow_undeclared_extension_builtins: bool,
    pub allow_shared_packed_as_std140: bool,
    pub allow_fixed_builtin_array_extents: bool,
    pub allow_non_fragment_texture_bias: bool,
    pub allow_dynamic_texture_offsets: bool,
    pub allow_dynamic_gather_component: bool,
    pub allow_loose_declaration_syntax: bool,
    pub allow_unlinked_unreachable_varyings: bool,
    pub allow_wrong_stage_builtin_in_unreachable_functions: bool,
    pub allow_compute_compatibility_state: bool,
}

impl Default for DialectPolicy {
    fn default() -> Self {
        Self {
            lenient_conditionals: false,
            allow_float_in_if: true,
            allow_legacy_octal: false,
            preserve_block_comments: false,
            once_directives: Vec::new(),
            default_version: VersionDirective::default(),
            allow_non_finite_const_fallback: true,
            desktop_keyword_compat: true,
            force_compatibility_builtins: false,
            allow_undeclared_extension_builtins: true,
            allow_shared_packed_as_std140: true,
            allow_fixed_builtin_array_extents: true,
            allow_non_fragment_texture_bias: true,
            allow_dynamic_texture_offsets: true,
            allow_dynamic_gather_component: true,
            allow_loose_declaration_syntax: true,
            allow_unlinked_unreachable_varyings: true,
            allow_wrong_stage_builtin_in_unreachable_functions: true,
            allow_compute_compatibility_state: true,
        }
    }
}

impl DialectPolicy {
    pub fn strict() -> Self {
        Self {
            lenient_conditionals: false,
            allow_float_in_if: false,
            allow_legacy_octal: false,
            allow_non_finite_const_fallback: false,
            force_compatibility_builtins: false,
            allow_undeclared_extension_builtins: false,
            allow_shared_packed_as_std140: false,
            allow_fixed_builtin_array_extents: false,
            allow_non_fragment_texture_bias: false,
            allow_dynamic_texture_offsets: false,
            allow_dynamic_gather_component: false,
            allow_loose_declaration_syntax: false,
            allow_unlinked_unreachable_varyings: false,
            allow_wrong_stage_builtin_in_unreachable_functions: false,
            allow_compute_compatibility_state: false,
            ..Self::default()
        }
    }
}

pub struct PreprocessInput<'a> {
    pub stage: StageKind,
    pub file: &'a str,
    pub dir: &'a str,
    pub source: &'a str,
    pub defines: &'a [MacroDefine],
    pub dialect: &'a DialectPolicy,
    pub limits: &'a Limits,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockComment {
    /// Comment body with outer `/*` and `*/` stripped.
    pub text: String,
    pub origin: Origin,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreprocessedStage {
    pub stage: StageKind,
    pub text: String,
    pub source_map: SourceMap,
    pub version: VersionDirective,
    pub extensions: Vec<ExtensionDirective>,
    pub pragmas: Vec<PragmaDirective>,
    pub comments: Vec<BlockComment>,
    pub diagnostics: Vec<Diagnostic>,
}
