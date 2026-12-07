use std::collections::{BTreeMap, BTreeSet};

use crate::diag::{DiagCode, Diagnostic, DiagnosticBag, DialectLeniency, Severity};
use crate::pp::condition::{self, Conditionals, eval_condition_with_policy, eval_line_numbers};
use crate::pp::macros::{
    self, Macros, Stop, is_ident, is_ident_start, is_valid_ident, is_whitespace, tokens_alike,
    trim_directive_padding,
};
use crate::pp::{
    BlockComment, IncludeError, IncludeKind, IncludeRequest, IncludeResolver, PreprocessInput,
    PreprocessedStage,
};
use crate::result::CompileError;
use crate::span::{FileId, Origin, OriginSegment, SourceMap, Span};
use crate::stage::{
    ExtensionBehavior, ExtensionDirective, PragmaDirective, Profile, VersionDirective,
};

const VERSION_MACRO: &str = "__VERSION__";
const LINE_MACRO: &str = "__LINE__";
const FILE_MACRO: &str = "__FILE__";

pub(crate) fn preprocess(
    input: &PreprocessInput<'_>,
    includes: &dyn IncludeResolver,
) -> Result<PreprocessedStage, CompileError> {
    let mut engine = Engine::new(input, includes);
    engine.run();
    engine.finish()
}

#[derive(Clone, Copy, Debug)]
struct SourcePiece {
    start: usize,
    end: usize,
    line: u32,
    column: u32,
}

#[derive(Clone, Debug)]
struct PendingComment {
    text: String,
    line: u32,
    column: u32,
    at_offset: usize,
}

#[derive(Clone, Debug)]
struct LogicalLine {
    text: String,
    pieces: Vec<SourcePiece>,
    first_line: u32,
    last_line: u32,
    comments: Vec<PendingComment>,
}

struct Engine<'a> {
    input: &'a PreprocessInput<'a>,
    includes: &'a dyn IncludeResolver,
    macros: Macros,
    conditionals: Conditionals,
    cond_origins: Vec<Origin>,
    source_map: SourceMap,
    out: String,
    version: VersionDirective,
    seen_version: bool,
    user_defined_version_macro: bool,
    line_macro_def: Option<String>,
    file_number: u32,
    extensions: Vec<ExtensionDirective>,
    pragmas: Vec<PragmaDirective>,
    comments: Vec<BlockComment>,
    diags: DiagnosticBag,
    seen_includes: BTreeSet<String>,
    files: BTreeMap<String, FileId>,
    once_directives: BTreeSet<&'a str>,
    terminal_error: Option<Diagnostic>,
    #[cfg(test)]
    comment_prefix_bytes: std::cell::Cell<usize>,
    include_sites: Vec<(FileId, u32)>,
    total_source_bytes: usize,
    aborted: bool,
}

impl<'a> Engine<'a> {
    fn new(input: &'a PreprocessInput<'a>, includes: &'a dyn IncludeResolver) -> Self {
        let macros = if input.dialect.lenient_conditionals {
            Macros::lenient(input.limits.max_macro_work)
        } else {
            Macros::checked(input.limits.max_macro_work)
        };
        let mut version = input.dialect.default_version;
        version.span = Span::SYNTHETIC;
        Self {
            input,
            includes,
            macros,
            conditionals: Conditionals::default(),
            cond_origins: Vec::new(),
            source_map: SourceMap::default(),
            out: String::new(),
            version,
            seen_version: false,
            user_defined_version_macro: false,
            line_macro_def: None,
            file_number: 0,
            extensions: Vec::new(),
            pragmas: Vec::new(),
            comments: Vec::new(),
            diags: DiagnosticBag::new(input.limits.max_diagnostics),
            seen_includes: BTreeSet::new(),
            files: BTreeMap::new(),
            once_directives: BTreeSet::new(),
            terminal_error: None,
            #[cfg(test)]
            comment_prefix_bytes: std::cell::Cell::new(0),
            include_sites: Vec::new(),
            total_source_bytes: 0,
            aborted: false,
        }
    }

    fn run(&mut self) {
        let root_file = self.intern_file(self.input.file);
        let start = Origin {
            file: root_file,
            line: 1,
            column: 1,
        };
        for directive in &self.input.dialect.once_directives {
            if self
                .reserve_work(directive.len().max(1), start.clone())
                .is_err()
            {
                return;
            }
            self.once_directives.insert(directive);
        }
        self.macros
            .define(VERSION_MACRO, self.version.number.to_string());
        for def in self.input.defines {
            let cost = def.name.len().saturating_add(def.value.len()).max(1);
            if self.reserve_work(cost, start.clone()).is_err() {
                return;
            }
            if !is_valid_ident(&def.name) || def.value.contains('\n') || def.value.contains('\r') {
                self.push_diag(
                    Severity::Error,
                    DiagCode::PreprocessorSyntax,
                    Origin {
                        file: root_file,
                        line: 0,
                        column: 0,
                    },
                    format!("invalid macro define `{}`", def.name),
                );
                continue;
            }
            if def.name == VERSION_MACRO {
                self.user_defined_version_macro = true;
            }
            if def.name != LINE_MACRO && def.name != FILE_MACRO {
                self.macros.define(&def.name, &def.value);
            }
        }
        self.total_source_bytes = self.input.source.len();
        if self.total_source_bytes > self.input.limits.max_source_bytes {
            self.push_diag(
                Severity::Error,
                DiagCode::SourceTooLarge,
                Origin {
                    file: root_file,
                    line: 1,
                    column: 1,
                },
                format!(
                    "source size {} exceeds limit {}",
                    self.total_source_bytes, self.input.limits.max_source_bytes
                ),
            );
            self.aborted = true;
            return;
        }
        self.process_file(
            self.input.source,
            root_file,
            self.input.file,
            self.input.dir,
            0,
        );
        if !self.aborted && self.conditionals.open() {
            let lenient = self.input.dialect.lenient_conditionals;
            let unclosed = std::mem::take(&mut self.cond_origins);
            let fallback = unclosed.is_empty().then_some(start);
            for origin in unclosed.into_iter().chain(fallback) {
                self.push_pp_recovery(
                    lenient,
                    DiagCode::PreprocessorSyntax,
                    origin,
                    "`#if` without `#endif`".to_owned(),
                );
            }
        }
    }

    fn finish(self) -> Result<PreprocessedStage, CompileError> {
        let failed = self.aborted || self.diags.has_errors();
        let mut diagnostics = self.diags.into_vec();
        if let Some(diag) = self.terminal_error {
            diagnostics.truncate(self.input.limits.max_diagnostics.max(1) - 1);
            diagnostics.push(diag);
        }
        if failed {
            return Err(CompileError { diagnostics });
        }
        Ok(PreprocessedStage {
            stage: self.input.stage,
            text: self.out,
            source_map: self.source_map,
            version: self.version,
            extensions: self.extensions,
            pragmas: self.pragmas,
            comments: self.comments,
            diagnostics,
        })
    }

    fn intern_file(&mut self, name: &str) -> FileId {
        if let Some(&file) = self.files.get(name) {
            return file;
        }
        let file = FileId(self.source_map.files.len() as u32);
        self.source_map.files.push(name.to_owned());
        self.files.insert(name.to_owned(), file);
        file
    }

    fn reserve_work(&mut self, cost: usize, origin: Origin) -> Result<(), ()> {
        if self.macros.charge(cost) {
            Ok(())
        } else {
            self.work_error(origin, "macro expansion work limit exceeded".to_owned());
            Err(())
        }
    }

    fn work_error(&mut self, origin: Origin, message: String) {
        self.push_diag(
            Severity::Error,
            DiagCode::MacroWorkExceeded,
            origin,
            message,
        );
        self.aborted = true;
    }

    fn push_pp_recovery(
        &mut self,
        lenient: bool,
        code: DiagCode,
        origin: Origin,
        mut message: String,
    ) {
        if lenient {
            message.insert_str(0, "recovering from GLSL preprocessor error: ");
            self.push_diag(
                Severity::Warning,
                DiagCode::DialectLeniency(DialectLeniency::LenientPreprocessor),
                origin,
                message,
            );
        } else {
            self.push_diag(Severity::Error, code, origin, message);
        }
    }

    fn report_numeric_leniencies(&mut self, origin: Origin, float_used: bool, octal_used: bool) {
        if float_used {
            self.push_diag(
                Severity::Warning,
                DiagCode::DialectLeniency(DialectLeniency::FloatInIf),
                origin.clone(),
                "using a floating-point preprocessor condition".to_owned(),
            );
        }
        if octal_used {
            self.push_diag(
                Severity::Warning,
                DiagCode::DialectLeniency(DialectLeniency::LegacyOctal),
                origin,
                "interpreting a leading-zero integer as decimal".to_owned(),
            );
        }
    }

    fn push_diag(&mut self, severity: Severity, code: DiagCode, origin: Origin, message: String) {
        let items = self.diags.as_slice();
        // Reject duplicate leniency warnings before copying potentially long include filenames.
        if severity != Severity::Error
            && (self.input.limits.max_diagnostics == 0
                || (matches!(code, DiagCode::DialectLeniency(_))
                    && items.iter().any(|diag| {
                        diag.severity == severity
                            && diag.code == code
                            && (diag.line > 0 || origin.line == 0)
                    })))
        {
            return;
        }
        let terminal = matches!(code, DiagCode::MacroWorkExceeded | DiagCode::SourceTooLarge);
        if !terminal
            && items.len() >= self.input.limits.max_diagnostics.max(1)
            && (severity != Severity::Error
                || (self.diags.has_errors() && items.iter().all(|d| d.severity == Severity::Error)))
        {
            return;
        }
        let file = self.source_map.file_name(origin.file).to_owned();
        let diag = Diagnostic {
            severity,
            code,
            stage: Some(self.input.stage),
            file,
            line: origin.line,
            column: origin.column,
            span: None,
            message,
            notes: Vec::new(),
        };
        if terminal {
            self.terminal_error = Some(diag);
        } else {
            self.diags.push(diag);
        }
    }

    fn push_text(
        &mut self,
        text: &str,
        file: FileId,
        line: u32,
        column: u32,
        from_macro: bool,
    ) -> Result<Span, ()> {
        if text.is_empty() {
            let pos = u32::try_from(self.out.len()).unwrap_or(u32::MAX);
            return Ok(Span::new(pos, pos));
        }
        let new_len = self.out.len().saturating_add(text.len());
        if new_len > self.input.limits.max_expanded_bytes || u32::try_from(new_len).is_err() {
            self.push_diag(
                Severity::Error,
                DiagCode::ExpandedTooLarge,
                Origin { file, line, column },
                format!(
                    "expanded output exceeds limit of {} bytes",
                    self.input.limits.max_expanded_bytes
                ),
            );
            self.aborted = true;
            return Err(());
        }
        let out_start = u32::try_from(self.out.len()).unwrap_or(u32::MAX);
        self.out.push_str(text);
        let out_end = u32::try_from(self.out.len()).unwrap_or(u32::MAX);
        self.push_segment(OriginSegment {
            out_start,
            out_end,
            file,
            line,
            column,
            from_macro,
        });
        Ok(Span::new(out_start, out_end))
    }

    fn push_segment(&mut self, seg: OriginSegment) {
        if seg.out_start >= seg.out_end {
            return;
        }
        if let Some(prev) = self.source_map.segments.last_mut() {
            let contiguous = prev.out_end == seg.out_start
                && prev.file == seg.file
                && prev.line == seg.line
                && prev.from_macro == seg.from_macro;
            let cols_match = if seg.from_macro {
                prev.column == seg.column
            } else {
                prev.column.saturating_add(prev.out_end - prev.out_start) == seg.column
            };
            if contiguous && cols_match {
                prev.out_end = seg.out_end;
                return;
            }
        }
        self.source_map.segments.push(seg);
    }

    fn emit_anchor(&mut self, origin: Origin) -> Result<Span, ()> {
        self.push_text("\n", origin.file, origin.line, origin.column, false)
    }

    fn emit_pieces_slice(
        &mut self,
        text: &str,
        pieces: &[SourcePiece],
        range_start: usize,
        range_end: usize,
        file: FileId,
        line_offset: i64,
    ) -> Result<(), ()> {
        if range_start >= range_end {
            return Ok(());
        }
        let idx = pieces.partition_point(|p| p.end <= range_start);
        for piece in pieces.get(idx..).unwrap_or(&[]) {
            if piece.start >= range_end {
                break;
            }
            let lo = piece.start.max(range_start);
            let hi = piece.end.min(range_end);
            if lo < hi
                && let Some(slice) = text.get(lo..hi)
            {
                let col = piece
                    .column
                    .saturating_add(u32::try_from(lo - piece.start).unwrap_or(u32::MAX));
                let eff_line = apply_line_offset(piece.line, line_offset);
                self.push_text(slice, file, eff_line, col, false)?;
            }
        }
        Ok(())
    }

    fn record_comments(
        &mut self,
        comments: &[PendingComment],
        file: FileId,
        line_offset: i64,
        filter: impl Fn(usize) -> bool,
    ) -> Result<(), ()> {
        if !self.input.dialect.preserve_block_comments {
            return Ok(());
        }
        for c in comments {
            if !filter(c.at_offset) {
                continue;
            }
            let origin = Origin {
                file,
                line: apply_line_offset(c.line, line_offset),
                column: c.column,
            };
            let span = self.emit_anchor(origin.clone())?;
            self.comments.push(BlockComment {
                text: c.text.clone(),
                origin,
                span,
            });
        }
        Ok(())
    }

    fn process_file(
        &mut self,
        source: &str,
        file: FileId,
        file_name: &str,
        dir: &str,
        depth: usize,
    ) {
        let (lines, unterminated) = parse_logical_lines(
            source,
            #[cfg(test)]
            &self.comment_prefix_bytes,
        );
        if let Some((u_line, u_col)) = unterminated {
            self.push_diag(
                Severity::Error,
                DiagCode::PreprocessorSyntax,
                Origin {
                    file,
                    line: u_line,
                    column: u_col,
                },
                "unterminated block comment".to_owned(),
            );
        }

        let open_at_entry = self.cond_origins.len();
        let mut line_offset: i64 = 0;
        let mut k = 0;
        while k < lines.len() && !self.aborted {
            let cur = &lines[k];
            let trimmed = trim_directive_padding(&cur.text);
            let hash_offset = cur.text.len() - trimmed.len();
            if let Some(after_hash) = trimmed.strip_prefix('#') {
                let (d_phys_line, d_col) =
                    origin_in_pieces(&cur.pieces, hash_offset).unwrap_or((cur.first_line, 1));
                let origin = Origin {
                    file,
                    line: apply_line_offset(d_phys_line, line_offset),
                    column: d_col,
                };
                if self.conditionals.active()
                    && self
                        .record_comments(&cur.comments, file, line_offset, |off| off < hash_offset)
                        .is_err()
                {
                    return;
                }
                if self
                    .process_directive(
                        after_hash,
                        origin,
                        cur.first_line,
                        cur.last_line,
                        file,
                        file_name,
                        dir,
                        depth,
                        &mut line_offset,
                    )
                    .is_err()
                {
                    return;
                }
                if self.conditionals.active()
                    && self
                        .record_comments(&cur.comments, file, line_offset, |off| off >= hash_offset)
                        .is_err()
                {
                    return;
                }
                k += 1;
                continue;
            }

            if !self.conditionals.active() {
                k += 1;
                continue;
            }

            let taken = match self.process_code_lines(&lines, k, file, line_offset) {
                Ok(t) => t,
                Err(()) => return,
            };
            k += 1 + taken;
        }

        if !self.aborted && !self.input.dialect.lenient_conditionals {
            while self.cond_origins.len() > open_at_entry {
                if let Some(origin) = self.cond_origins.pop() {
                    self.push_diag(
                        Severity::Error,
                        DiagCode::PreprocessorSyntax,
                        origin,
                        "`#if` without `#endif`".to_owned(),
                    );
                }
                let _ = self.conditionals.apply_with("endif", |_| Ok(false));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn process_directive(
        &mut self,
        after_hash: &str,
        origin: Origin,
        phys_first_line: u32,
        phys_last_line: u32,
        file: FileId,
        file_name: &str,
        dir: &str,
        depth: usize,
        line_offset: &mut i64,
    ) -> Result<(), ()> {
        let after = trim_directive_padding(after_hash);
        if after.is_empty() {
            return Ok(());
        }
        let word_end = after.find(|c: char| !is_ident(c)).unwrap_or(after.len());
        let word = &after[..word_end];
        let rest_raw = &after[word_end..];
        let rest = rest_raw.trim_matches(is_whitespace);

        let is_conditional = matches!(word, "if" | "ifdef" | "ifndef" | "elif" | "else" | "endif");
        if is_conditional {
            return self.process_conditional(word, rest, origin);
        }
        if !self.conditionals.active() {
            return Ok(());
        }
        if word.is_empty() {
            self.push_diag(
                Severity::Error,
                DiagCode::PreprocessorSyntax,
                origin,
                format!("invalid preprocessor directive `#{after}`"),
            );
            return Ok(());
        }

        let is_once_directive = self.once_directives.contains(word);
        if word == "include" || is_once_directive {
            return self.process_include(
                word,
                is_once_directive,
                rest,
                origin,
                phys_first_line,
                file,
                file_name,
                dir,
                depth,
            );
        }

        match word {
            "define" => self.process_define(rest, origin),
            "undef" => self.process_undef(rest, origin),
            "version" => self.process_version(rest, origin)?,
            "extension" => self.process_extension(rest, origin)?,
            "pragma" => {
                let span = self.emit_anchor(origin)?;
                self.pragmas.push(PragmaDirective {
                    text: rest.to_owned(),
                    span,
                });
            }
            "line" => self.process_line(rest, origin, phys_last_line, line_offset)?,
            "error" => {
                let msg = if rest.is_empty() {
                    "#error".to_owned()
                } else {
                    format!("#error {rest}")
                };
                self.push_diag(Severity::Error, DiagCode::ErrorDirective, origin, msg);
            }
            _ => {
                self.push_diag(
                    Severity::Error,
                    DiagCode::PreprocessorSyntax,
                    origin,
                    format!("unknown preprocessor directive `#{word}`"),
                );
            }
        }
        Ok(())
    }

    fn process_conditional(&mut self, word: &str, rest: &str, origin: Origin) -> Result<(), ()> {
        if matches!(word, "if" | "ifdef" | "ifndef")
            && self.cond_origins.len() >= self.input.limits.max_condition_depth
        {
            self.push_diag(
                Severity::Error,
                DiagCode::ConditionDepthExceeded,
                origin,
                format!(
                    "conditional nesting exceeds limit of {}",
                    self.input.limits.max_condition_depth
                ),
            );
            self.aborted = true;
            return Err(());
        }

        self.macros.define(LINE_MACRO, origin.line.to_string());
        self.macros.define(FILE_MACRO, self.file_number.to_string());

        let lenient = self.input.dialect.lenient_conditionals;
        let allow_float = self.input.dialect.allow_float_in_if;
        let allow_legacy_octal = self.input.dialect.allow_legacy_octal;
        let mut eval_diag: Option<(bool, DiagCode, String)> = None;
        let mut float_used = false;
        let mut octal_used = false;
        let mut fatal = false;

        let apply_res = self.conditionals.apply_with(word, |kind| match kind {
            "ifdef" | "ifndef" => {
                let name = if lenient {
                    directive_words(rest).next().unwrap_or("")
                } else {
                    rest
                };
                if !is_valid_ident(name) {
                    eval_diag = Some((
                        lenient,
                        DiagCode::PreprocessorSyntax,
                        format!("invalid `#{kind} {rest}`"),
                    ));
                    return Ok(false);
                }
                if rest != name {
                    eval_diag = Some((
                        true,
                        DiagCode::PreprocessorSyntax,
                        format!("trailing tokens in `#{kind} {rest}` ignored"),
                    ));
                }
                Ok(self.macros.is_defined(name) == (kind == "ifdef"))
            }
            _ => match eval_condition_with_policy(
                rest,
                &self.macros,
                allow_float,
                allow_legacy_octal,
                &mut |rule| {
                    float_used |= rule == DialectLeniency::FloatInIf;
                    octal_used |= rule == DialectLeniency::LegacyOctal;
                },
            ) {
                Ok(v) => Ok(v != 0),
                Err(why) => {
                    let (code, is_fatal) = if let Some(stop) = self.macros.stopped() {
                        let (c, _, f) = classify_stop(stop, lenient);
                        (c, f)
                    } else if why == condition::too_deep() {
                        (DiagCode::ConditionDepthExceeded, false)
                    } else if why == macros::calls_too_deep() {
                        (DiagCode::MacroDepthExceeded, false)
                    } else {
                        (DiagCode::PreprocessorSyntax, false)
                    };
                    fatal = is_fatal;
                    let float_disabled = why == condition::FLOAT_OPERAND_DISABLED;
                    let recover = lenient && !is_fatal && !float_disabled;
                    let message = if float_disabled || why == condition::LEGACY_OCTAL_DISABLED {
                        why
                    } else {
                        format!("`#{word} {rest}`: {why}")
                    };
                    eval_diag = Some((recover, code, message));
                    Ok(false)
                }
            },
        });

        match apply_res {
            Ok(_) => {
                match word {
                    "if" | "ifdef" | "ifndef" => self.cond_origins.push(origin.clone()),
                    "endif" => {
                        self.cond_origins.pop();
                    }
                    _ => {}
                }
                if let Some((recover, code, msg)) = eval_diag {
                    self.push_pp_recovery(recover, code, origin, msg);
                } else {
                    self.report_numeric_leniencies(origin, float_used, octal_used);
                }
                if fatal {
                    self.aborted = true;
                    return Err(());
                }
                Ok(())
            }
            Err(why) => {
                self.push_pp_recovery(
                    lenient && word == "endif",
                    DiagCode::PreprocessorSyntax,
                    origin,
                    why,
                );
                Ok(())
            }
        }
    }

    fn process_define(&mut self, rest: &str, origin: Origin) {
        let name_end = rest.find(|c: char| !is_ident(c)).unwrap_or(rest.len());
        let name = &rest[..name_end];
        if !is_valid_ident(name) {
            self.push_diag(
                Severity::Error,
                DiagCode::PreprocessorSyntax,
                origin,
                format!("`{name}` is not a valid macro name"),
            );
            return;
        }
        let tail = &rest[name_end..];
        let lenient = self.input.dialect.lenient_conditionals;
        if !tail.is_empty() && !tail.starts_with('(') && !tail.starts_with(is_whitespace) {
            self.push_pp_recovery(
                lenient,
                DiagCode::PreprocessorSyntax,
                origin.clone(),
                format!("whitespace required after macro name `{name}`"),
            );
            if !lenient {
                return;
            }
        }
        if let Some(after_open) = tail.strip_prefix('(') {
            let Some((params_str, _)) = after_open.split_once(')') else {
                self.push_diag(
                    Severity::Error,
                    DiagCode::PreprocessorSyntax,
                    origin,
                    format!("`#define {name}(` without `)`"),
                );
                return;
            };
            if let Err(msg) = validate_macro_params(params_str) {
                self.push_pp_recovery(lenient, DiagCode::PreprocessorSyntax, origin.clone(), msg);
                if !lenient {
                    return;
                }
            }
        }

        if name == LINE_MACRO || name == FILE_MACRO {
            if let Some(prev) = &self.line_macro_def
                && name == LINE_MACRO
            {
                self.macros.begin();
                if self.reserve_work(prev.len(), origin.clone()).is_err() {
                    return;
                }
            }
            if let Some(prev) = &self.line_macro_def
                && name == LINE_MACRO
                && !tokens_alike(prev, rest)
            {
                self.push_pp_recovery(
                    lenient,
                    DiagCode::PreprocessorSyntax,
                    origin,
                    format!("`#define {rest}` redefines a macro"),
                );
                return;
            }
            if lenient {
                self.push_diag(
                    Severity::Warning,
                    DiagCode::PreprocessorSyntax,
                    origin,
                    format!("redefining predefined macro `{name}` ignored"),
                );
            }
            if name == LINE_MACRO {
                self.line_macro_def = Some(rest.to_owned());
            }
            return;
        }

        if name == VERSION_MACRO && !self.user_defined_version_macro {
            self.macros.undef(VERSION_MACRO);
            self.user_defined_version_macro = true;
        }

        self.macros.begin();
        if let Err(why) = self
            .macros
            .define_line_with_redefinition_check(rest, !lenient)
        {
            if self.macros.stopped() == Some(Stop::Work) {
                self.work_error(origin, why);
            } else {
                self.push_diag(Severity::Error, DiagCode::PreprocessorSyntax, origin, why);
            }
        }
    }

    fn process_undef(&mut self, rest: &str, origin: Origin) {
        let lenient = self.input.dialect.lenient_conditionals;
        let name = if lenient {
            directive_words(rest).next().unwrap_or("")
        } else {
            rest
        };
        if !is_valid_ident(name) {
            self.push_pp_recovery(
                lenient,
                DiagCode::PreprocessorSyntax,
                origin,
                format!("invalid `#undef {rest}`"),
            );
            return;
        }
        if rest != name {
            self.push_pp_recovery(
                true,
                DiagCode::PreprocessorSyntax,
                origin,
                format!("trailing tokens in `#undef {rest}` ignored"),
            );
        }
        if name == LINE_MACRO {
            self.line_macro_def = None;
            return;
        }
        if name == FILE_MACRO {
            return;
        }
        if name == VERSION_MACRO {
            self.user_defined_version_macro = false;
        }
        self.macros.undef(name);
    }

    fn process_version(&mut self, rest: &str, origin: Origin) -> Result<(), ()> {
        let lenient = self.input.dialect.lenient_conditionals;
        if self.seen_version {
            self.push_pp_recovery(
                lenient,
                DiagCode::InvalidVersion,
                origin,
                "duplicate `#version` directive".to_owned(),
            );
            return Ok(());
        }
        let words: Vec<&str> = directive_words(rest).collect();
        let Some(&num_str) = words.first() else {
            self.push_diag(
                Severity::Error,
                DiagCode::InvalidVersion,
                origin,
                "missing version number in `#version`".to_owned(),
            );
            return Ok(());
        };
        if words.len() > 2 || !num_str.bytes().all(|b| b.is_ascii_digit()) {
            self.push_diag(
                Severity::Error,
                DiagCode::InvalidVersion,
                origin,
                format!("invalid `#version {rest}`"),
            );
            return Ok(());
        }
        let Ok(number) = num_str.parse::<u32>() else {
            self.push_diag(
                Severity::Error,
                DiagCode::InvalidVersion,
                origin,
                format!("invalid `#version {rest}`"),
            );
            return Ok(());
        };
        if !is_valid_glsl_version(number) {
            self.push_diag(
                Severity::Error,
                DiagCode::InvalidVersion,
                origin,
                format!("unsupported GLSL version `{number}`"),
            );
            return Ok(());
        }
        let profile = match words.get(1).copied() {
            Some("core") => {
                if number < 150 || matches!(number, 300 | 310 | 320) {
                    self.push_pp_recovery(
                        lenient,
                        DiagCode::InvalidVersion,
                        origin.clone(),
                        format!("profile `core` is invalid for GLSL version `{number}`"),
                    );
                    if !lenient {
                        return Ok(());
                    }
                }
                Profile::Core
            }
            Some("compatibility") => {
                if number < 150 || matches!(number, 300 | 310 | 320) {
                    self.push_pp_recovery(
                        lenient,
                        DiagCode::InvalidVersion,
                        origin.clone(),
                        format!("profile `compatibility` is invalid for GLSL version `{number}`"),
                    );
                    if !lenient {
                        return Ok(());
                    }
                }
                Profile::Compatibility
            }
            Some("es") => {
                if !matches!(number, 100 | 300 | 310 | 320) {
                    self.push_diag(
                        Severity::Error,
                        DiagCode::InvalidVersion,
                        origin,
                        format!("profile `es` is invalid for GLSL version `{number}`"),
                    );
                    return Ok(());
                }
                Profile::Es
            }
            Some(other) => {
                self.push_diag(
                    Severity::Error,
                    DiagCode::InvalidVersion,
                    origin,
                    format!("unknown GLSL profile `{other}`"),
                );
                return Ok(());
            }
            None => match number {
                100 => Profile::Es,
                110 | 120 | 130 | 140 => Profile::Compatibility,
                300 | 310 | 320 => {
                    self.push_pp_recovery(
                        lenient,
                        DiagCode::InvalidVersion,
                        origin.clone(),
                        format!("GLSL ES version `{number}` requires `es` profile"),
                    );
                    if !lenient {
                        return Ok(());
                    }
                    Profile::Es
                }
                _ => Profile::Core,
            },
        };

        let span = self.emit_anchor(origin)?;
        self.version = VersionDirective {
            number,
            profile,
            span,
        };
        self.seen_version = true;
        if !self.user_defined_version_macro {
            self.macros.define(VERSION_MACRO, number.to_string());
        }
        Ok(())
    }

    fn process_extension(&mut self, rest: &str, origin: Origin) -> Result<(), ()> {
        let Some((name_raw, behavior_raw)) = rest.split_once(':') else {
            self.push_diag(
                Severity::Error,
                DiagCode::PreprocessorSyntax,
                origin,
                format!("invalid `#extension {rest}`: expected `name : behavior`"),
            );
            return Ok(());
        };
        let name = name_raw.trim_matches(is_whitespace);
        let behavior_str = behavior_raw.trim_matches(is_whitespace);
        if !is_valid_ident(name) {
            self.push_diag(
                Severity::Error,
                DiagCode::PreprocessorSyntax,
                origin,
                format!("invalid extension name `{name}`"),
            );
            return Ok(());
        }
        let behavior = match behavior_str {
            "require" => ExtensionBehavior::Require,
            "enable" => ExtensionBehavior::Enable,
            "warn" => ExtensionBehavior::Warn,
            "disable" => ExtensionBehavior::Disable,
            _ => {
                self.push_diag(
                    Severity::Error,
                    DiagCode::PreprocessorSyntax,
                    origin,
                    format!("invalid extension behavior `{behavior_str}`"),
                );
                return Ok(());
            }
        };
        // WARN(spec-reading): GLSL 4.60 §3.3 permits only warn and disable for the all extension name.
        if name == "all"
            && matches!(
                behavior,
                ExtensionBehavior::Enable | ExtensionBehavior::Require
            )
        {
            let lenient = self.input.dialect.allow_undeclared_extension_builtins;
            self.push_pp_recovery(
                lenient,
                DiagCode::PreprocessorSyntax,
                origin.clone(),
                "only warn and disable are allowed for #extension all".to_owned(),
            );
            if !lenient {
                return Ok(());
            }
        }
        let span = self.emit_anchor(origin)?;
        self.extensions.push(ExtensionDirective {
            name: name.to_owned(),
            behavior,
            span,
        });
        Ok(())
    }

    fn process_line(
        &mut self,
        rest: &str,
        origin: Origin,
        phys_last_line: u32,
        line_offset: &mut i64,
    ) -> Result<(), ()> {
        self.macros.define(LINE_MACRO, origin.line.to_string());
        self.macros.define(FILE_MACRO, self.file_number.to_string());
        let mut octal_used = false;
        let (value, file_number) = match eval_line_numbers(
            rest,
            &self.macros,
            self.input.dialect.allow_legacy_octal,
            &mut |rule| octal_used |= rule == DialectLeniency::LegacyOctal,
        ) {
            Ok(v) => v,
            Err(why) => {
                if let Some(stop) = self.macros.stopped() {
                    let (code, msg, fatal) =
                        classify_stop(stop, self.input.dialect.lenient_conditionals);
                    self.push_diag(Severity::Error, code, origin, msg);
                    if fatal {
                        self.aborted = true;
                        return Err(());
                    }
                } else {
                    self.push_diag(Severity::Error, DiagCode::PreprocessorSyntax, origin, why);
                }
                return Ok(());
            }
        };
        if !(0..=i64::from(u32::MAX)).contains(&value) {
            self.push_diag(
                Severity::Error,
                DiagCode::PreprocessorSyntax,
                origin,
                "line number outside GLSL range".to_owned(),
            );
            return Ok(());
        }
        let next_phys = i64::from(phys_last_line) + 1;
        *line_offset = value - next_phys;

        if let Some(num) = file_number {
            match u32::try_from(num) {
                Ok(file_num) => self.file_number = file_num,
                Err(_) => {
                    self.push_diag(
                        Severity::Error,
                        DiagCode::PreprocessorSyntax,
                        origin,
                        format!("source string number `{num}` in `#line` outside GLSL range"),
                    );
                    return Ok(());
                }
            }
        }
        self.report_numeric_leniencies(origin, false, octal_used);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn process_include(
        &mut self,
        word: &str,
        is_once: bool,
        rest: &str,
        origin: Origin,
        phys_first_line: u32,
        cur_file: FileId,
        cur_file_name: &str,
        cur_dir: &str,
        depth: usize,
    ) -> Result<(), ()> {
        self.macros.begin();
        let expanded;
        let parsed = if let Some(p) = parse_include_target(rest) {
            Some(p)
        } else if !rest.is_empty() {
            expanded = self.macros.expand(rest);
            if let Some(stop) = self.macros.stopped() {
                let (code, msg, fatal) =
                    classify_stop(stop, self.input.dialect.lenient_conditionals);
                self.push_diag(Severity::Error, code, origin, msg);
                if fatal {
                    self.aborted = true;
                    return Err(());
                }
                return Ok(());
            }
            parse_include_target(expanded.trim_matches(is_whitespace))
        } else {
            None
        };
        let Some((kind, path)) = parsed else {
            self.push_diag(
                Severity::Error,
                DiagCode::PreprocessorSyntax,
                origin,
                format!("invalid `#{word}` target `{rest}`"),
            );
            return Ok(());
        };

        let req = IncludeRequest {
            kind,
            directive: word,
            path,
            from_file: cur_file_name,
            from_dir: cur_dir,
            remaining_source_bytes: self.input.limits.max_source_bytes - self.total_source_bytes,
            remaining_metadata_bytes: self.macros.remaining_work(),
        };
        let resolved = self.includes.resolve(req).and_then(|resolved| {
            if let Some(include) = &resolved {
                req.check_source_size(include.source.len())?;
                req.check_metadata_size(include.file.len().saturating_add(include.dir.len()))?;
            }
            Ok(resolved)
        });
        let resolved = match resolved {
            Ok(Some(r)) => r,
            Ok(None) => {
                self.push_diag(
                    Severity::Error,
                    DiagCode::IncludeNotFound,
                    origin,
                    format!("include file not found: `{path}`"),
                );
                return Ok(());
            }
            Err(IncludeError::SourceTooLarge { bytes, limit }) => {
                return self.include_size_error(
                    origin,
                    format!("include source size {bytes} exceeds remaining allowance {limit}"),
                );
            }
            Err(IncludeError::MetadataTooLarge { bytes, limit }) => {
                return self.include_size_error(
                    origin,
                    format!("include metadata size {bytes} exceeds remaining allowance {limit}"),
                );
            }
            Err(IncludeError::Io(io_err)) => {
                self.reserve_work(io_err.len(), origin.clone())?;
                self.push_diag(
                    Severity::Error,
                    DiagCode::IncludeIoError,
                    origin,
                    format!("failed to read include `{path}`: {io_err}"),
                );
                return Ok(());
            }
        };

        let metadata = resolved.file.len().saturating_add(resolved.dir.len());
        self.reserve_work(metadata.max(1), origin.clone())?;
        let already_seen = !self.seen_includes.insert(resolved.file.clone());
        if is_once && already_seen {
            return Ok(());
        }

        // Track active include call sites so guarded mutual includes succeed while real cycles stop.
        let site = (cur_file, phys_first_line);
        if self.include_sites.contains(&site) {
            self.push_diag(
                Severity::Error,
                DiagCode::IncludeCycle,
                origin,
                format!("include cycle involving `{}`", resolved.file),
            );
            return Ok(());
        }
        if depth + 1 > self.input.limits.max_include_depth {
            self.push_diag(
                Severity::Error,
                DiagCode::IncludeDepthExceeded,
                origin,
                format!(
                    "include nesting exceeds limit of {} (`{}`)",
                    self.input.limits.max_include_depth, resolved.file
                ),
            );
            return Ok(());
        }

        self.total_source_bytes += resolved.source.len();

        let child_file = self.intern_file(&resolved.file);
        self.include_sites.push(site);
        self.process_file(
            &resolved.source,
            child_file,
            &resolved.file,
            &resolved.dir,
            depth + 1,
        );
        self.include_sites.pop();
        if self.aborted { Err(()) } else { Ok(()) }
    }

    fn include_size_error(&mut self, origin: Origin, message: String) -> Result<(), ()> {
        self.push_diag(Severity::Error, DiagCode::SourceTooLarge, origin, message);
        self.aborted = true;
        Err(())
    }

    fn process_code_lines(
        &mut self,
        lines: &[LogicalLine],
        k: usize,
        file: FileId,
        line_offset: i64,
    ) -> Result<usize, ()> {
        let cur = &lines[k];
        if cur.text.trim_matches(is_whitespace).is_empty() {
            self.record_comments(&cur.comments, file, line_offset, |_| true)?;
            return Ok(0);
        }
        let cur_eff_line = apply_line_offset(cur.first_line, line_offset);
        self.macros.define(LINE_MACRO, cur_eff_line.to_string());
        self.macros.define(FILE_MACRO, self.file_number.to_string());

        let spliced = cur.last_line.saturating_sub(cur.first_line) as usize;
        let effective_cap = self
            .input
            .limits
            .max_macro_call_lines
            .min(macros::MAX_CALL_LINES);
        let max_extra = effective_cap.saturating_sub(1usize.saturating_add(spliced));
        let upcoming = |n: usize| lines.get(k + 1 + n).map(|line| line.text.as_str());
        let (taken, hit_cap) = self.macros.probe_call(&cur.text, &upcoming, max_extra);
        let origin = Origin {
            file,
            line: cur_eff_line,
            column: 1,
        };
        if hit_cap {
            self.work_error(
                origin,
                format!("macro call spans more than {effective_cap} lines"),
            );
            return Err(());
        }
        if let Some(stop) = self.macros.stopped() {
            let (code, msg, fatal) = classify_stop(stop, self.input.dialect.lenient_conditionals);
            self.push_diag(Severity::Error, code, origin, msg);
            if fatal {
                self.aborted = true;
                return Err(());
            }
            return Ok(taken);
        }

        let last_eff_line = apply_line_offset(lines[k + taken].first_line, line_offset);
        self.macros.define(LINE_MACRO, last_eff_line.to_string());

        for line_item in &lines[k..=k + taken] {
            self.record_comments(&line_item.comments, file, line_offset, |_| true)?;
        }

        let owned_joined;
        let owned_pieces;
        let (text, pieces): (&str, &[SourcePiece]) = if taken == 0 {
            (&cur.text, &cur.pieces)
        } else {
            let mut buf = String::new();
            let mut pcs = Vec::new();
            for (idx, line_item) in lines[k..=k + taken].iter().enumerate() {
                if idx > 0 {
                    let sp_start = buf.len();
                    buf.push(' ');
                    pcs.push(SourcePiece {
                        start: sp_start,
                        end: buf.len(),
                        line: line_item.first_line,
                        column: 1,
                    });
                }
                let base = buf.len();
                buf.push_str(&line_item.text);
                for p in &line_item.pieces {
                    pcs.push(SourcePiece {
                        start: base + p.start,
                        end: base + p.end,
                        line: p.line,
                        column: p.column,
                    });
                }
            }
            owned_joined = buf;
            owned_pieces = pcs;
            (&owned_joined, &owned_pieces)
        };

        if text.trim_matches(is_whitespace).is_empty() {
            return Ok(taken);
        }

        let has_macro = macros::tokens(text).any(|(kind, text)| {
            matches!(kind, macros::PpToken::Ident) && self.macros.is_defined(text)
        });

        let line_out_start = self.out.len();
        if !has_macro {
            self.emit_pieces_slice(text, pieces, 0, text.len(), file, line_offset)?;
        } else {
            let tokens = macros::lex(text);
            self.emit_expanded_tokens(text, pieces, &tokens, taken > 0, file, line_offset)?;
        }

        if self.out.len() > line_out_start {
            let end_col = pieces.last().map_or(1, |p| {
                p.column
                    .saturating_add(u32::try_from(p.end - p.start).unwrap_or(u32::MAX))
            });
            let end_line = pieces
                .last()
                .map_or(last_eff_line, |p| apply_line_offset(p.line, line_offset));
            self.push_text("\n", file, end_line, end_col, false)?;
        }

        Ok(taken)
    }

    fn emit_expanded_tokens(
        &mut self,
        text: &str,
        pieces: &[SourcePiece],
        tokens: &[&str],
        multi_line_call: bool,
        file: FileId,
        line_offset: i64,
    ) -> Result<(), ()> {
        let closing = closing_parentheses(tokens);
        let mut idx = 0;
        let mut tok_start = 0;
        while idx < tokens.len() {
            let tok = tokens[idx];
            let is_macro = tok.starts_with(is_ident_start) && self.macros.is_defined(tok);
            if !is_macro {
                let tok_end = tok_start + tok.len();
                self.emit_pieces_slice(text, pieces, tok_start, tok_end, file, line_offset)?;
                tok_start = tok_end;
                idx += 1;
                continue;
            }

            let (phys_line, col) = origin_in_pieces(pieces, tok_start).unwrap_or((1, 1));
            let eff_line = apply_line_offset(phys_line, line_offset);

            if tok == LINE_MACRO || tok == FILE_MACRO {
                let value = if tok == LINE_MACRO {
                    eff_line
                } else {
                    self.file_number
                };
                self.macros.begin();
                self.reserve_work(
                    decimal_width(value),
                    Origin {
                        file,
                        line: eff_line,
                        column: col,
                    },
                )?;
                self.push_text(&value.to_string(), file, eff_line, col, true)?;
                tok_start += tok.len();
                idx += 1;
                continue;
            }

            // A macro expansion can only consume consecutive balanced `(...)` groups after it.
            let mut end_idx = idx + 1;
            let mut end_byte = tok_start + tok.len();
            loop {
                let mut scan = end_idx;
                let mut scan_byte = end_byte;
                while scan < tokens.len() && tokens[scan].trim_matches(is_whitespace).is_empty() {
                    scan_byte += tokens[scan].len();
                    scan += 1;
                }
                if let Some(close) = closing.get(scan).copied().flatten() {
                    end_idx = close + 1;
                    end_byte =
                        scan_byte + tokens[scan..end_idx].iter().map(|t| t.len()).sum::<usize>();
                    continue;
                }
                break;
            }

            let owned_call;
            let call_slice = if multi_line_call && tokens[idx..end_idx].contains(&LINE_MACRO) {
                let mut buf = String::with_capacity(end_byte.saturating_sub(tok_start));
                let mut pos = tok_start;
                for &t in &tokens[idx..end_idx] {
                    if t == LINE_MACRO {
                        let (p_line, _) = origin_in_pieces(pieces, pos).unwrap_or((phys_line, 1));
                        let value = apply_line_offset(p_line, line_offset);
                        self.macros.begin();
                        self.reserve_work(
                            decimal_width(value),
                            Origin {
                                file,
                                line: eff_line,
                                column: col,
                            },
                        )?;
                        buf.push_str(&value.to_string());
                    } else {
                        buf.push_str(t);
                    }
                    pos += t.len();
                }
                owned_call = buf;
                owned_call.as_str()
            } else {
                text.get(tok_start..end_byte).unwrap_or("")
            };

            let expanded = self.macros.expand(call_slice);
            if let Some(stop) = self.macros.stopped() {
                let (code, msg, fatal) =
                    classify_stop(stop, self.input.dialect.lenient_conditionals);
                self.push_diag(
                    Severity::Error,
                    code,
                    Origin {
                        file,
                        line: eff_line,
                        column: col,
                    },
                    msg,
                );
                if fatal {
                    self.aborted = true;
                    return Err(());
                }
                tok_start = end_byte;
                idx = end_idx;
                continue;
            }

            if !expanded.is_empty() {
                self.push_text(&expanded, file, eff_line, col, true)?;
            }
            tok_start = end_byte;
            idx = end_idx;
        }
        Ok(())
    }
}

fn closing_parentheses(tokens: &[&str]) -> Vec<Option<usize>> {
    let mut closing = vec![None; tokens.len()];
    let mut open = Vec::new();
    for (index, &token) in tokens.iter().enumerate() {
        if token == "(" {
            open.push(index);
        } else if token == ")"
            && let Some(start) = open.pop()
        {
            closing[start] = Some(index);
        }
    }
    closing
}

fn decimal_width(value: u32) -> usize {
    value.checked_ilog10().map_or(1, |log| log as usize + 1)
}

fn classify_stop(stop: Stop, lenient: bool) -> (DiagCode, String, bool) {
    match stop {
        Stop::Work => (
            DiagCode::MacroWorkExceeded,
            "macro expansion work limit exceeded".to_owned(),
            true,
        ),
        Stop::Depth => (
            DiagCode::MacroDepthExceeded,
            macros::calls_too_deep(),
            !lenient,
        ),
        Stop::Arguments(name) => (
            DiagCode::PreprocessorSyntax,
            format!("`{name}` called with a number of arguments it doesn't take"),
            !lenient,
        ),
    }
}

fn directive_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(is_whitespace).filter(|word| !word.is_empty())
}

fn validate_macro_params(params_str: &str) -> Result<(), String> {
    if params_str.trim_matches(is_whitespace).is_empty() {
        return Ok(());
    }
    let mut seen = BTreeSet::new();
    for raw in params_str.split(',') {
        let p = raw.trim_matches(is_whitespace);
        if !is_valid_ident(p) {
            return Err(format!("invalid macro parameter `{p}`"));
        }
        if !seen.insert(p) {
            return Err(format!("parameter `{p}` named twice"));
        }
    }
    Ok(())
}

fn is_valid_glsl_version(number: u32) -> bool {
    matches!(
        number,
        100 | 110
            | 120
            | 130
            | 140
            | 150
            | 300
            | 310
            | 320
            | 330
            | 400
            | 410
            | 420
            | 430
            | 440
            | 450
            | 460
    )
}

fn parse_include_target(rest: &str) -> Option<(IncludeKind, &str)> {
    let (kind, open, close) = if rest.starts_with('"') {
        (IncludeKind::Quote, '"', '"')
    } else if rest.starts_with('<') {
        (IncludeKind::Angle, '<', '>')
    } else {
        return None;
    };
    let after = rest.strip_prefix(open)?;
    let (inner, trailing) = after.split_once(close)?;
    if inner.is_empty() || !trailing.trim_matches(is_whitespace).is_empty() {
        return None;
    }
    Some((kind, inner))
}

fn apply_line_offset(phys_line: u32, offset: i64) -> u32 {
    let adjusted = i64::from(phys_line).saturating_add(offset);
    if adjusted <= 0 {
        1
    } else {
        u32::try_from(adjusted).unwrap_or(u32::MAX)
    }
}

fn origin_in_pieces(pieces: &[SourcePiece], offset: usize) -> Option<(u32, u32)> {
    let idx = pieces.partition_point(|p| p.end <= offset);
    let piece = pieces.get(idx)?;
    if offset < piece.start || offset >= piece.end {
        return None;
    }
    let col = piece
        .column
        .saturating_add(u32::try_from(offset - piece.start).unwrap_or(u32::MAX));
    Some((piece.line, col))
}

fn splice_lines(mut source: &str) -> (String, Vec<SourcePiece>) {
    let mut spliced = String::with_capacity(source.len());
    let mut pieces = Vec::new();
    let mut phys_line: u32 = 1;
    while !source.is_empty() {
        let (raw_body, tail) = match source.find(['\r', '\n']) {
            Some(end) => {
                let (body, ending) = source.split_at(end);
                // WARN(spec-reading): treat CRLF and LFCR as single physical line endings, GLSL 4.60 §3.1.
                let width = if ending.starts_with("\r\n") || ending.starts_with("\n\r") {
                    2
                } else {
                    1
                };
                (body, Some(&ending[width..]))
            }
            None => (source, None),
        };
        let (body, has_nl) = match (raw_body.strip_suffix('\\'), tail) {
            (Some(continued), Some(_)) => (continued, false),
            (_, tail) => (raw_body, tail.is_some()),
        };
        if !body.is_empty() {
            let start = spliced.len();
            spliced.push_str(body);
            pieces.push(SourcePiece {
                start,
                end: spliced.len(),
                line: phys_line,
                column: 1,
            });
        }
        if has_nl {
            let start = spliced.len();
            spliced.push('\n');
            pieces.push(SourcePiece {
                start,
                end: spliced.len(),
                line: phys_line,
                column: u32::try_from(body.len())
                    .unwrap_or(u32::MAX)
                    .saturating_add(1),
            });
        }
        phys_line = phys_line.saturating_add(1);
        source = tail.unwrap_or("");
    }
    (spliced, pieces)
}

fn push_spliced_range(
    spliced: &str,
    spliced_pieces: &[SourcePiece],
    range_start: usize,
    range_end: usize,
    cur: &mut LogicalLine,
) {
    if range_start >= range_end {
        return;
    }
    let idx = spliced_pieces.partition_point(|p| p.end <= range_start);
    for p in spliced_pieces.get(idx..).unwrap_or(&[]) {
        if p.start >= range_end {
            break;
        }
        let lo = p.start.max(range_start);
        let hi = p.end.min(range_end);
        if lo < hi
            && let Some(slice) = spliced.get(lo..hi)
        {
            let col = p
                .column
                .saturating_add(u32::try_from(lo - p.start).unwrap_or(u32::MAX));
            let dst_start = cur.text.len();
            cur.text.push_str(slice);
            cur.pieces.push(SourcePiece {
                start: dst_start,
                end: cur.text.len(),
                line: p.line,
                column: col,
            });
            cur.last_line = cur.last_line.max(p.line);
        }
    }
}

fn parse_logical_lines(
    source: &str,
    #[cfg(test)] comment_prefix_bytes: &std::cell::Cell<usize>,
) -> (Vec<LogicalLine>, Option<(u32, u32)>) {
    let (spliced, spliced_pieces) = splice_lines(source);
    let bytes = spliced.as_bytes();
    let mut lines = Vec::new();
    let mut unterminated: Option<(u32, u32)> = None;

    if bytes.is_empty() {
        return (lines, None);
    }

    let first_phys = origin_in_pieces(&spliced_pieces, 0).map_or(1, |(l, _)| l);
    let mut cur = LogicalLine {
        text: String::new(),
        pieces: Vec::new(),
        first_line: first_phys,
        last_line: first_phys,
        comments: Vec::new(),
    };
    let mut has_content = false;
    let mut seen_nonblank = false;
    let mut run_start = 0;
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'\n' {
            push_spliced_range(&spliced, &spliced_pieces, run_start, i, &mut cur);
            if let Some((nl_line, _)) = origin_in_pieces(&spliced_pieces, i) {
                cur.last_line = cur.last_line.max(nl_line);
            }
            lines.push(cur);
            i += 1;
            run_start = i;
            let next_line = origin_in_pieces(&spliced_pieces, i).map_or_else(
                || lines.last().map_or(1, |l| l.last_line.saturating_add(1)),
                |(l, _)| l,
            );
            cur = LogicalLine {
                text: String::new(),
                pieces: Vec::new(),
                first_line: next_line,
                last_line: next_line,
                comments: Vec::new(),
            };
            has_content = false;
            seen_nonblank = false;
            continue;
        }

        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            push_spliced_range(&spliced, &spliced_pieces, run_start, i, &mut cur);
            has_content = true;
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            if i > 0
                && let Some((end_line, _)) = origin_in_pieces(&spliced_pieces, i - 1)
            {
                cur.last_line = cur.last_line.max(end_line);
            }
            run_start = i;
            continue;
        }

        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            push_spliced_range(&spliced, &spliced_pieces, run_start, i, &mut cur);
            let (c_line, c_col) =
                origin_in_pieces(&spliced_pieces, i).unwrap_or((cur.last_line, 1));
            let body_start = i + 2;
            let mut j = body_start;
            let mut found_end = false;
            while j + 1 < bytes.len() {
                if bytes[j] == b'*' && bytes[j + 1] == b'/' {
                    found_end = true;
                    break;
                }
                j += 1;
            }
            let (body_end, after_comment) = if found_end {
                (j, j + 2)
            } else {
                if unterminated.is_none() {
                    unterminated = Some((c_line, c_col));
                }
                (bytes.len(), bytes.len())
            };
            let comment_body = spliced.get(body_start..body_end).unwrap_or("").to_owned();
            let comment_has_nl = comment_body.contains('\n');
            if comment_has_nl && !seen_nonblank {
                #[cfg(test)]
                comment_prefix_bytes.set(comment_prefix_bytes.get() + cur.text.len());
                seen_nonblank = !cur.text.trim_matches(is_whitespace).is_empty();
            }
            cur.comments.push(PendingComment {
                text: comment_body,
                line: c_line,
                column: c_col,
                at_offset: cur.text.len(),
            });
            has_content = true;

            if comment_has_nl && !seen_nonblank {
                // Keep code following a leading multi-line block comment on its closing line.
                let end_phys = if body_end > 0 {
                    origin_in_pieces(&spliced_pieces, body_end - 1).map_or(c_line, |(l, _)| l)
                } else {
                    c_line
                };
                cur.last_line = cur.last_line.max(end_phys);
                lines.push(cur);
                let next_line = origin_in_pieces(&spliced_pieces, after_comment)
                    .map_or_else(|| end_phys.saturating_add(1), |(l, _)| l);
                cur = LogicalLine {
                    text: String::new(),
                    pieces: Vec::new(),
                    first_line: next_line,
                    last_line: next_line,
                    comments: Vec::new(),
                };
                has_content = false;
            } else {
                let sp_start = cur.text.len();
                cur.text.push(' ');
                cur.pieces.push(SourcePiece {
                    start: sp_start,
                    end: cur.text.len(),
                    line: c_line,
                    column: c_col,
                });
                if body_end > 0
                    && let Some((end_line, _)) = origin_in_pieces(&spliced_pieces, body_end - 1)
                {
                    cur.last_line = cur.last_line.max(end_line);
                }
            }
            i = after_comment;
            run_start = i;
            continue;
        }

        has_content = true;
        i += 1;
    }

    if run_start < bytes.len() {
        push_spliced_range(&spliced, &spliced_pieces, run_start, bytes.len(), &mut cur);
        has_content = true;
    }
    if has_content || !cur.text.is_empty() || !cur.comments.is_empty() {
        lines.push(cur);
    }

    (lines, unterminated)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::limits::Limits;
    use crate::pp::{DialectPolicy, MacroDefine, NoIncludes, ResolvedInclude};
    use crate::stage::StageKind;

    struct MapIncludes {
        files: BTreeMap<String, (String, String)>,
        errors: BTreeMap<String, String>,
    }

    impl MapIncludes {
        fn new(entries: &[(&str, &str)]) -> Self {
            let mut files = BTreeMap::new();
            for &(path, src) in entries {
                let dir = path
                    .rsplit_once('/')
                    .map_or_else(String::new, |(d, _)| d.to_owned());
                files.insert(path.to_owned(), (dir, src.to_owned()));
            }
            Self {
                files,
                errors: BTreeMap::new(),
            }
        }

        fn with_error(mut self, path: &str, msg: &str) -> Self {
            self.errors.insert(path.to_owned(), msg.to_owned());
            self
        }
    }

    impl IncludeResolver for MapIncludes {
        fn resolve(
            &self,
            req: IncludeRequest<'_>,
        ) -> Result<Option<ResolvedInclude>, IncludeError> {
            let key = if req.path.starts_with('/') {
                req.path.trim_start_matches('/').to_owned()
            } else if req.kind == IncludeKind::Quote && !req.from_dir.is_empty() {
                format!("{}/{}", req.from_dir, req.path)
            } else {
                req.path.to_owned()
            };
            if let Some(err) = self.errors.get(&key) {
                return Err(IncludeError::Io(err.clone()));
            }
            let Some((dir, src)) = self.files.get(&key) else {
                return Ok(None);
            };
            req.check_source_size(src.len())?;
            req.check_metadata_size(key.len().saturating_add(dir.len()))?;
            Ok(Some(ResolvedInclude {
                file: key,
                dir: dir.clone(),
                source: src.clone(),
            }))
        }
    }

    fn run_pp(
        source: &str,
        includes: &dyn IncludeResolver,
        defines: &[MacroDefine],
        dialect: &DialectPolicy,
        limits: &Limits,
    ) -> Result<PreprocessedStage, CompileError> {
        let input = PreprocessInput {
            stage: StageKind::Fragment,
            file: "main.fsh",
            dir: "",
            source,
            defines,
            dialect,
            limits,
        };
        preprocess(&input, includes)
    }

    fn assert_source_map_valid(pp: &PreprocessedStage) {
        let mut prev_end = 0u32;
        for seg in &pp.source_map.segments {
            assert!(seg.out_start < seg.out_end, "empty segment: {seg:?}");
            assert!(
                seg.out_start >= prev_end,
                "overlapping/unsorted segment: prev_end={prev_end}, seg={seg:?}"
            );
            assert!(
                (seg.out_end as usize) <= pp.text.len(),
                "segment past text end: seg={seg:?}, len={}",
                pp.text.len()
            );
            prev_end = seg.out_end;
        }
    }

    fn resolve_needle(pp: &PreprocessedStage, needle: &str) -> (String, u32, u32) {
        let off = pp
            .text
            .find(needle)
            .unwrap_or_else(|| panic!("needle `{needle}` not found in:\n{}", pp.text));
        let origin = pp
            .source_map
            .resolve(off as u32)
            .unwrap_or_else(|| panic!("no origin at offset {off} for `{needle}`"));
        (
            pp.source_map.file_name(origin.file).to_owned(),
            origin.line,
            origin.column,
        )
    }

    #[test]
    fn line_splicing_and_comment_stripping() {
        let src = "#version 330\n\
#define \\\n\
  VAL 42\n\
float a = /* mid */ VAL + 1.0; // trail \\\n\
#define SKIPPED 99\n\
/* multi\n\
line */ float b = 2.0;\n";
        let pp = run_pp(
            src,
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap();
        assert_source_map_valid(&pp);
        assert_eq!(pp.version.number, 330);
        assert_eq!(pp.version.profile, Profile::Core);
        assert!(pp.text.contains("float a =   42 + 1.0;"));
        assert!(pp.text.contains("float b = 2.0;"));
        assert_eq!(resolve_needle(&pp, "float a"), ("main.fsh".into(), 4, 1));
        assert_eq!(resolve_needle(&pp, "42"), ("main.fsh".into(), 4, 21));
        assert_eq!(resolve_needle(&pp, "1.0"), ("main.fsh".into(), 4, 27));
        assert_eq!(resolve_needle(&pp, "float b"), ("main.fsh".into(), 7, 9));
    }

    #[test]
    fn bare_cr_terminates_line_comments() {
        let pp = run_pp(
            "// ignored\rint kept;\r",
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(pp.text, "int kept;\n");
        assert_eq!(resolve_needle(&pp, "int kept"), ("main.fsh".into(), 2, 1));
    }

    #[test]
    fn bare_cr_splices_a_continued_token() {
        let pp = run_pp(
            "#define NA\\\rME 7\rint n = NAME;\r",
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(pp.text, "int n = 7;\n");
        assert_eq!(resolve_needle(&pp, "7"), ("main.fsh".into(), 3, 9));
    }

    #[test]
    fn opposite_line_endings_form_one_newline_in_either_order() {
        let pp = run_pp(
            "int a;\r\nint b;\n\rint c;\r",
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(pp.text, "int a;\nint b;\nint c;\n");
        assert_eq!(resolve_needle(&pp, "int b"), ("main.fsh".into(), 2, 1));
        assert_eq!(resolve_needle(&pp, "int c"), ("main.fsh".into(), 3, 1));
    }

    #[test]
    fn decrement_token_in_condition_reports_its_directive_location() {
        let error = run_pp(
            "#version 450\n#if --1\n#endif\n",
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap_err();
        assert!(error.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagCode::PreprocessorSyntax
                && diagnostic.file == "main.fsh"
                && diagnostic.line == 2
                && diagnostic.column == 1
                && diagnostic.message.contains("unexpected `--`")
        }));
    }

    #[test]
    fn non_ascii_whitespace_in_condition_is_a_located_error() {
        let error = run_pp(
            "#if 1\u{a0}&& 1\nint kept;\n#endif\n",
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap_err();
        assert!(error.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagCode::PreprocessorSyntax
                && diagnostic.line == 1
                && diagnostic.message.contains("\u{a0}")
        }));
    }

    #[test]
    fn directive_padding_requires_space_or_horizontal_tab() {
        let error = run_pp(
            "#\x0bdefine N 4\nint n = N;\n",
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap_err();
        assert!(error.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagCode::PreprocessorSyntax && diagnostic.line == 1
        }));
    }

    #[test]
    fn directives_share_legacy_octal_policy() {
        let strict = DialectPolicy::strict();
        let legacy = DialectPolicy {
            allow_legacy_octal: true,
            ..strict.clone()
        };
        for (source, line, column) in [
            (
                "#if 08 == 8 && 09 == 9\n#line 08 09\nint n = __LINE__ + __FILE__;\n#endif\n",
                1,
                1,
            ),
            (
                "#define N 08\n  #line N 09\nint n = __LINE__ + __FILE__;\n",
                2,
                3,
            ),
        ] {
            let err = run_pp(source, &NoIncludes, &[], &strict, &Limits::default()).unwrap_err();
            assert!(err.diagnostics.iter().any(|d| {
                d.code == DiagCode::PreprocessorSyntax
                    && d.severity == Severity::Error
                    && d.message == condition::LEGACY_OCTAL_DISABLED
                    && (d.line, d.column) == (line, column)
            }));

            let pp = run_pp(source, &NoIncludes, &[], &legacy, &Limits::default()).unwrap();
            assert_eq!(pp.text, "int n = 8 + 9;\n");
            let [warning] = pp.diagnostics.as_slice() else {
                panic!("expected one warning, got {:?}", pp.diagnostics);
            };
            assert_eq!(
                warning.code,
                DiagCode::DialectLeniency(DialectLeniency::LegacyOctal)
            );
            assert_eq!(warning.severity, Severity::Warning);
            assert_eq!(warning.file, "main.fsh");
            assert_eq!((warning.line, warning.column), (line, column));
        }
    }

    #[test]
    fn numeric_leniencies_require_accepted_directive_tokens() {
        let dialect = DialectPolicy {
            allow_legacy_octal: true,
            lenient_conditionals: true,
            ..DialectPolicy::default()
        };
        let source = "#define UNUSED 08 + 1.5\n#if 0\n#if 0.5\n#line 09\n#endif\n#elif 010 == 8 && 0x1E == 30\nint valid;\n#elif 0.5\n#endif\n";
        let pp = run_pp(source, &NoIncludes, &[], &dialect, &Limits::default()).unwrap();
        assert_eq!(pp.text, "int valid;\n");
        assert!(pp.diagnostics.is_empty());

        let malformed = "#define ZERO 0\n#if ZERO 8\n#endif\n#if 1.5 +\n#endif\n";
        let pp = run_pp(malformed, &NoIncludes, &[], &dialect, &Limits::default()).unwrap();
        let [warning] = pp.diagnostics.as_slice() else {
            panic!("expected one warning, got {:?}", pp.diagnostics);
        };
        assert_eq!(
            warning.code,
            DiagCode::DialectLeniency(DialectLeniency::LenientPreprocessor)
        );
        assert_eq!((warning.line, warning.column), (2, 1));
    }

    #[test]
    fn float_warning_uses_the_first_evaluated_condition_in_an_include() {
        let includes = MapIncludes::new(&[(
            "lib/real.glsl",
            "#define REAL 0.5\n  #if REAL\nint included;\n#endif\n",
        )]);
        let source = "#include \"lib/real.glsl\"\n#if 2.0\nint root;\n#endif\n";
        let pp = run_pp(
            source,
            &includes,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(pp.text, "int included;\nint root;\n");
        let [warning] = pp.diagnostics.as_slice() else {
            panic!("expected one warning, got {:?}", pp.diagnostics);
        };
        assert_eq!(
            warning.code,
            DiagCode::DialectLeniency(DialectLeniency::FloatInIf)
        );
        assert_eq!(warning.severity, Severity::Warning);
        assert_eq!(warning.file, "lib/real.glsl");
        assert_eq!((warning.line, warning.column), (2, 3));
    }

    #[test]
    fn extension_all_accepts_only_warn_and_disable_in_strict_mode() {
        let strict = DialectPolicy::strict();
        let legal = "#extension all : warn\n#extension all : disable\n";
        let pp = run_pp(legal, &NoIncludes, &[], &strict, &Limits::default()).unwrap();
        assert!(pp.diagnostics.is_empty());
        assert_eq!(pp.extensions[0].behavior, ExtensionBehavior::Warn);
        assert_eq!(pp.extensions[1].behavior, ExtensionBehavior::Disable);

        let relaxed = "  #extension all : enable\n#extension all : require\n";
        let pp = run_pp(
            relaxed,
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(pp.extensions[0].behavior, ExtensionBehavior::Enable);
        assert_eq!(pp.extensions[1].behavior, ExtensionBehavior::Require);
        let [warning] = pp.diagnostics.as_slice() else {
            panic!("expected one warning, got {:?}", pp.diagnostics);
        };
        assert_eq!(
            warning.code,
            DiagCode::DialectLeniency(DialectLeniency::LenientPreprocessor)
        );
        assert_eq!(warning.file, "main.fsh");
        assert_eq!((warning.line, warning.column), (1, 3));

        let err = run_pp(relaxed, &NoIncludes, &[], &strict, &Limits::default()).unwrap_err();
        assert_eq!(err.diagnostics.len(), 2);
        for (diag, (line, column)) in err.diagnostics.iter().zip([(1, 3), (2, 1)]) {
            assert_eq!(diag.code, DiagCode::PreprocessorSyntax);
            assert_eq!(diag.severity, Severity::Error);
            assert_eq!(
                diag.message,
                "only warn and disable are allowed for #extension all"
            );
            assert_eq!((diag.line, diag.column), (line, column));
        }
    }

    #[test]
    fn predefined_macro_redefinition_compares_complete_punctuators() {
        let error = run_pp(
            "#define __LINE__ a < = b\n#define __LINE__ a <= b\n",
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap_err();
        assert!(error.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == DiagCode::PreprocessorSyntax
                && diagnostic.line == 2
                && diagnostic.message.contains("redefines a macro")
        }));
    }

    #[test]
    fn nested_includes_and_moj_import_once() {
        let includes = MapIncludes::new(&[
            (
                "lib/a.glsl",
                "#ifndef A\n#define A\n#include \"b.glsl\"\nfloat a;\n#endif\n",
            ),
            ("lib/b.glsl", "// b\nfloat b;\n#include \"a.glsl\"\n"),
            ("inc/once.glsl", "float once_only;\n"),
        ]);
        let dialect = DialectPolicy {
            once_directives: vec!["moj_import".to_owned()],
            ..DialectPolicy::default()
        };
        let src = "#version 450 core\n\
#if 0\n\
#include \"missing_dead.glsl\"\n\
#endif\n\
#include \"/lib/a.glsl\"\n\
#moj_import <inc/once.glsl>\n\
#moj_import <inc/once.glsl>\n\
void main() {}\n";
        let pp = run_pp(src, &includes, &[], &dialect, &Limits::default()).unwrap();
        assert_source_map_valid(&pp);
        assert_eq!(pp.text.matches("once_only").count(), 1);
        assert_eq!(resolve_needle(&pp, "float b;"), ("lib/b.glsl".into(), 2, 1));
        assert_eq!(resolve_needle(&pp, "float a;"), ("lib/a.glsl".into(), 4, 1));
        assert_eq!(
            resolve_needle(&pp, "float once_only;"),
            ("inc/once.glsl".into(), 1, 1)
        );
        assert_eq!(
            resolve_needle(&pp, "void main()"),
            ("main.fsh".into(), 8, 1)
        );
    }

    #[test]
    fn include_cycle_depth_not_found_and_io_error() {
        let self_inc = MapIncludes::new(&[("self.glsl", "#include \"self.glsl\"\n")]);
        let err = run_pp(
            "#include \"self.glsl\"\n",
            &self_inc,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap_err();
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::IncludeCycle)
        );

        let mutual = MapIncludes::new(&[
            ("a.glsl", "#include \"b.glsl\"\n"),
            ("b.glsl", "#include \"a.glsl\"\n"),
        ]);
        let err = run_pp(
            "#include \"a.glsl\"\n",
            &mutual,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap_err();
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::IncludeCycle)
        );

        let chain = MapIncludes::new(&[
            ("f1.glsl", "#include \"f2.glsl\"\n"),
            ("f2.glsl", "#include \"f3.glsl\"\n"),
            ("f3.glsl", "float ok;\n"),
        ]);
        let limits = Limits {
            max_include_depth: 2,
            ..Limits::default()
        };
        let err = run_pp(
            "#include \"f1.glsl\"\n",
            &chain,
            &[],
            &DialectPolicy::default(),
            &limits,
        )
        .unwrap_err();
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::IncludeDepthExceeded)
        );

        let err = run_pp(
            "#include \"absent.glsl\"\n",
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap_err();
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::IncludeNotFound)
        );

        let io_inc = MapIncludes::new(&[]).with_error("bad.glsl", "permission denied");
        let err = run_pp(
            "#include \"bad.glsl\"\n",
            &io_inc,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap_err();
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::IncludeIoError)
        );
    }

    #[test]
    fn lenient_vs_strict_conditionals() {
        let src =
            "#if (bad_expr\nfloat dead;\n#else\nfloat alive;\n#endif\n#endif\n#if 1\nfloat tail;\n";
        let strict_err = run_pp(
            src,
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap_err();
        assert!(
            strict_err
                .diagnostics
                .iter()
                .any(|d| d.code == DiagCode::PreprocessorSyntax && d.severity == Severity::Error)
        );

        let lenient = DialectPolicy {
            lenient_conditionals: true,
            ..DialectPolicy::default()
        };
        let pp = run_pp(src, &NoIncludes, &[], &lenient, &Limits::default()).unwrap();
        assert_source_map_valid(&pp);
        assert!(!pp.text.contains("dead"));
        assert!(pp.text.contains("float alive;"));
        assert!(pp.text.contains("float tail;"));
        let [warning] = pp.diagnostics.as_slice() else {
            panic!("expected one warning, got {:?}", pp.diagnostics);
        };
        assert_eq!(
            warning.code,
            DiagCode::DialectLeniency(DialectLeniency::LenientPreprocessor)
        );
        assert_eq!(warning.severity, Severity::Warning);
        assert_eq!((warning.line, warning.column), (1, 1));

        let float_if = "#if 1.5 > 1.0\nfloat ok;\n#endif\n";
        let pp = run_pp(
            float_if,
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap();
        assert!(pp.text.contains("float ok;"));

        let no_float = DialectPolicy {
            lenient_conditionals: true,
            ..DialectPolicy::strict()
        };
        let err = run_pp(float_if, &NoIncludes, &[], &no_float, &Limits::default()).unwrap_err();
        assert!(err.diagnostics.iter().any(|d| {
            d.code == DiagCode::PreprocessorSyntax
                && d.severity == Severity::Error
                && d.message == condition::FLOAT_OPERAND_DISABLED
                && (d.line, d.column) == (1, 1)
        }));

        let mut deep_if = String::new();
        for _ in 0..5 {
            deep_if.push_str("#if 1\n");
        }
        let limits = Limits {
            max_condition_depth: 4,
            ..Limits::default()
        };
        let err = run_pp(
            &deep_if,
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &limits,
        )
        .unwrap_err();
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::ConditionDepthExceeded)
        );
    }

    #[test]
    fn line_directive_and_predefined_macros() {
        let src = "#version 330 compatibility\n\
int v = __VERSION__;\n\
int l1 = __LINE__;\n\
#line 100\n\
int l2 = __LINE__;\n\
#line 200 3\n\
int l3 = __LINE__;\n\
int f3 = __FILE__;\n";
        let pp = run_pp(
            src,
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap();
        assert_source_map_valid(&pp);
        assert_eq!(pp.version.number, 330);
        assert_eq!(pp.version.profile, Profile::Compatibility);
        assert!(pp.text.contains("int v = 330;"));
        assert!(pp.text.contains("int l1 = 3;"));
        assert!(pp.text.contains("int l2 = 100;"));
        assert!(pp.text.contains("int l3 = 200;"));
        assert!(pp.text.contains("int f3 = 3;"));
        assert_eq!(resolve_needle(&pp, "int l2"), ("main.fsh".into(), 100, 1));
        assert_eq!(resolve_needle(&pp, "int f3"), ("main.fsh".into(), 201, 1));
    }

    #[test]
    fn live_block_comment_capture_and_directives() {
        let src = "#version 120\n\
#extension GL_ARB_shader_texture_lod : enable\n\
#pragma optimize(on)\n\
/* DRAWBUFFERS:04 */\n\
#if 0\n\
/* RENDERTARGETS: 1 */\n\
#error dead\n\
#endif\n\
/* multi\n\
line */ float x;\n";
        let dialect = DialectPolicy {
            preserve_block_comments: true,
            ..DialectPolicy::default()
        };
        let pp = run_pp(src, &NoIncludes, &[], &dialect, &Limits::default()).unwrap();
        assert_source_map_valid(&pp);
        assert_eq!(pp.extensions.len(), 1);
        assert_eq!(pp.extensions[0].name, "GL_ARB_shader_texture_lod");
        assert_eq!(pp.extensions[0].behavior, ExtensionBehavior::Enable);
        assert_eq!(
            pp.source_map
                .resolve_span(pp.extensions[0].span)
                .map(|o| o.line),
            Some(2)
        );
        assert_eq!(pp.pragmas.len(), 1);
        assert_eq!(pp.pragmas[0].text, "optimize(on)");
        assert_eq!(
            pp.source_map
                .resolve_span(pp.pragmas[0].span)
                .map(|o| o.line),
            Some(3)
        );
        let texts: Vec<&str> = pp.comments.iter().map(|c| c.text.trim()).collect();
        assert_eq!(texts, ["DRAWBUFFERS:04", "multi\nline"]);
        assert_eq!(pp.comments[0].origin.line, 4);
        assert_eq!(pp.comments[1].origin.line, 9);

        let no_comments = run_pp(
            src,
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap();
        assert!(no_comments.comments.is_empty());

        let err = run_pp(
            "#error boom\n",
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap_err();
        assert_eq!(err.diagnostics[0].code, DiagCode::ErrorDirective);
        assert_eq!(err.diagnostics[0].line, 1);
        assert_eq!(err.diagnostics[0].column, 1);
    }

    #[test]
    fn exact_column_mapping_across_macros() {
        let src = "#define SQ(x) ((x) * (x))\n\
float res = SQ(a) + tail;\n";
        let pp = run_pp(
            src,
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap();
        assert_source_map_valid(&pp);
        assert_eq!(pp.text, "float res = ((a) * (a)) + tail;\n");
        assert_eq!(resolve_needle(&pp, "res"), ("main.fsh".into(), 2, 7));
        assert_eq!(
            resolve_needle(&pp, "((a) * (a))"),
            ("main.fsh".into(), 2, 13)
        );
        // Every byte inside macro expansion resolves to the call-site column (13).
        let macro_off = pp.text.find("((a) * (a))").unwrap();
        let inner = pp.source_map.resolve((macro_off + 6) as u32).unwrap();
        assert_eq!((inner.line, inner.column), (2, 13));
        assert_eq!(resolve_needle(&pp, "tail"), ("main.fsh".into(), 2, 21));
    }

    #[test]
    fn limits_enforced_without_panic() {
        let small_src = Limits {
            max_source_bytes: 8,
            ..Limits::default()
        };
        let err = run_pp(
            "float too_long_for_limit;\n",
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &small_src,
        )
        .unwrap_err();
        assert_eq!(err.diagnostics[0].code, DiagCode::SourceTooLarge);

        let small_out = Limits {
            max_expanded_bytes: 16,
            ..Limits::default()
        };
        let err = run_pp(
            "#define BIG 12345678901234567890\nint x = BIG;\n",
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &small_out,
        )
        .unwrap_err();
        assert_eq!(err.diagnostics[0].code, DiagCode::ExpandedTooLarge);

        let small_work = Limits {
            max_macro_work: 500,
            ..Limits::default()
        };
        let mut blowup = String::from("#define M0 x\n");
        for i in 1..20 {
            blowup.push_str(&format!("#define M{i} M{} M{}\n", i - 1, i - 1));
        }
        blowup.push_str("M19\n");
        let err = run_pp(
            &blowup,
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &small_work,
        )
        .unwrap_err();
        assert_eq!(err.diagnostics[0].code, DiagCode::MacroWorkExceeded);
    }

    #[test]
    fn duplicate_version_and_invalid_profile_diagnosed() {
        let dup = "#version 330\n#version 450\nvoid main() {}\n";
        let err = run_pp(
            dup,
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap_err();
        assert_eq!(err.diagnostics[0].code, DiagCode::InvalidVersion);
        assert_eq!(err.diagnostics[0].line, 2);

        let lenient = DialectPolicy {
            lenient_conditionals: true,
            ..DialectPolicy::default()
        };
        let pp = run_pp(dup, &NoIncludes, &[], &lenient, &Limits::default()).unwrap();
        assert_eq!(pp.version.number, 330);
        assert!(pp.diagnostics.iter().any(|d| {
            d.severity == Severity::Warning
                && d.code == DiagCode::DialectLeniency(DialectLeniency::LenientPreprocessor)
                && d.line == 2
                && d.column == 1
        }));

        for bad_ver in ["#version 120 core\n", "#version 300\n"] {
            let pp = run_pp(bad_ver, &NoIncludes, &[], &lenient, &Limits::default()).unwrap();
            assert!(pp.diagnostics.iter().any(|d| {
                d.severity == Severity::Warning
                    && d.code == DiagCode::DialectLeniency(DialectLeniency::LenientPreprocessor)
                    && d.line == 1
            }));
        }
    }

    #[test]
    fn line_file_number_expr_and_overflow_rejected() {
        let valid = "#line (10 + 5) (1 + 2)\nint l = __LINE__;\nint f = __FILE__;\n";
        let pp = run_pp(
            valid,
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
        )
        .unwrap();
        assert!(pp.text.contains("int l = 15;"));
        assert!(pp.text.contains("int f = 3;"));

        for bad in [
            "#line 10 999999999999\nint f = __FILE__;\n",
            "#line 10 (-1)\nint f = __FILE__;\n",
        ] {
            let err = run_pp(
                bad,
                &NoIncludes,
                &[],
                &DialectPolicy::default(),
                &Limits::default(),
            )
            .unwrap_err();
            assert!(err.diagnostics.iter().any(|d| {
                d.severity == Severity::Error
                    && d.code == DiagCode::PreprocessorSyntax
                    && d.line == 1
                    && d.column == 1
            }));
        }
    }

    #[test]
    fn line_directive_charges_macro_work_once() {
        let limits = Limits {
            max_macro_work: 7,
            ..Limits::default()
        };
        let pp = run_pp(
            "#define L 10\n#line L 2\nint n = __LINE__ + __FILE__;\n",
            &NoIncludes,
            &[],
            &DialectPolicy::default(),
            &limits,
        )
        .unwrap();
        assert_eq!(pp.text, "int n = 10 + 2;\n");
    }

    #[test]
    fn multiline_macro_call_exceeding_line_limit_errors() {
        let limits = Limits {
            max_macro_call_lines: 4,
            ..Limits::default()
        };
        let within = "#define F(x) ((x) + 1)\nfloat v = F(\n  1\n  + 2\n);\n";
        let pp = run_pp(within, &NoIncludes, &[], &DialectPolicy::default(), &limits).unwrap();
        let compact: String = pp.text.split_whitespace().collect();
        assert_eq!(compact, "floatv=((1+2)+1);");

        let past = "#define F(x) ((x) + 1)\nfloat v = F(\n  1\n  + 2\n  + 3\n);\n";
        let err = run_pp(past, &NoIncludes, &[], &DialectPolicy::default(), &limits).unwrap_err();
        assert!(err.diagnostics.iter().any(|d| {
            d.severity == Severity::Error && d.code == DiagCode::MacroWorkExceeded && d.line == 2
        }));
    }

    #[test]
    fn unterminated_block_comment_always_errors() {
        let src = "#version 450\nvoid main() { /* unterminated\n  float x = 1.0;\n}\n";
        for lenient_conditionals in [false, true] {
            let dialect = DialectPolicy {
                lenient_conditionals,
                ..DialectPolicy::default()
            };
            let err = run_pp(src, &NoIncludes, &[], &dialect, &Limits::default()).unwrap_err();
            assert!(err.diagnostics.iter().any(|d| {
                d.severity == Severity::Error
                    && d.code == DiagCode::PreprocessorSyntax
                    && d.line == 2
                    && d.column == 15
            }));
        }
    }

    #[test]
    fn lenient_swallowed_constructs_emit_located_warnings() {
        let lenient = DialectPolicy {
            lenient_conditionals: true,
            ..DialectPolicy::default()
        };
        for (source, kept) in [
            ("#define FOO=1\nint ok;\n", true),
            ("#define DUP(a, a) a\nint ok;\n", true),
            ("#ifdef FOO trailing\n#endif\nint ok;\n", true),
            ("#undef FOO trailing\nint ok;\n", true),
            ("#if 1\n#if 1\nint ok;\n", true),
            ("#if 0\nint ok;\n", false),
        ] {
            let pp = run_pp(source, &NoIncludes, &[], &lenient, &Limits::default()).unwrap();
            assert_eq!(pp.text.contains("int ok;"), kept);
            let [warning] = pp.diagnostics.as_slice() else {
                panic!("expected one warning, got {:?}", pp.diagnostics);
            };
            assert_eq!(
                warning.code,
                DiagCode::DialectLeniency(DialectLeniency::LenientPreprocessor)
            );
            assert_eq!(warning.severity, Severity::Warning);
            assert_eq!(warning.file, "main.fsh");
            assert_eq!((warning.line, warning.column), (1, 1));
            assert!(
                warning
                    .message
                    .starts_with("recovering from GLSL preprocessor error: ")
            );
        }
    }

    #[test]
    fn lenient_mode_enforces_macro_work_limit_end_to_end() {
        let lenient = DialectPolicy {
            lenient_conditionals: true,
            ..DialectPolicy::default()
        };
        let small_work = Limits {
            max_macro_work: 500,
            ..Limits::default()
        };

        let mut code_bomb = String::from("#define M0 x\n");
        for i in 1..30 {
            code_bomb.push_str(&format!("#define M{i} M{} M{}\n", i - 1, i - 1));
        }
        code_bomb.push_str("M29\nfloat after;\n");
        let err = crate::preprocess_stage(
            &PreprocessInput {
                stage: StageKind::Fragment,
                file: "bomb.fsh",
                dir: "",
                source: &code_bomb,
                defines: &[],
                dialect: &lenient,
                limits: &small_work,
            },
            &NoIncludes,
        )
        .unwrap_err();
        assert!(err.diagnostics.iter().any(|d| {
            d.severity == Severity::Error && d.code == DiagCode::MacroWorkExceeded && d.line == 31
        }));

        let mut cond_bomb = String::from("#define M0 1\n");
        for i in 1..30 {
            cond_bomb.push_str(&format!("#define M{i} M{} + M{}\n", i - 1, i - 1));
        }
        cond_bomb.push_str("#if M29\nfloat inside;\n#endif\n");
        let err = crate::preprocess_stage(
            &PreprocessInput {
                stage: StageKind::Fragment,
                file: "cond_bomb.fsh",
                dir: "",
                source: &cond_bomb,
                defines: &[],
                dialect: &lenient,
                limits: &small_work,
            },
            &NoIncludes,
        )
        .unwrap_err();
        assert!(err.diagnostics.iter().any(|d| {
            d.severity == Severity::Error && d.code == DiagCode::MacroWorkExceeded && d.line == 31
        }));

        let normal = "#version 330\n\
#define ADD(a, b) ((a) + (b))\n\
#if (bad_cond\n\
float skipped;\n\
#else\n\
float kept = ADD(1.0, 2.0);\n\
#endif\n";
        let pp = crate::preprocess_stage(
            &PreprocessInput {
                stage: StageKind::Fragment,
                file: "normal.fsh",
                dir: "",
                source: normal,
                defines: &[],
                dialect: &lenient,
                limits: &Limits::default(),
            },
            &NoIncludes,
        )
        .unwrap();
        assert_source_map_valid(&pp);
        assert!(!pp.text.contains("skipped"));
        assert!(pp.text.contains("float kept = ((1.0) + (2.0));"));
        assert!(
            pp.diagnostics
                .iter()
                .all(|d| d.severity == Severity::Warning)
        );
    }
}

#[cfg(test)]
#[path = "budget_tests.rs"]
mod budget_tests;
