pub(crate) mod decl;
pub(crate) mod expr;
pub(crate) mod stmt;
pub(crate) mod types;

use std::borrow::Cow;
use std::collections::BTreeSet;

use crate::arena::Arena;
use crate::ast::{
    ArrayDim, Decl, DeclId, DeclKind, Expr, ExprId, ExprKind, Initializer, Stmt, StmtId, StmtKind,
    StructField, StructSpec, TranslationUnit, TypeQualifiers, TypeSpec, TypeSpecId, TypeSpecKind,
};
use crate::diag::{DiagCode, DiagnosticBag, DialectLeniency, Severity};
use crate::lex::lexer::punct_spelling;
use crate::lex::{Keyword, Token, TokenKind, TokenStream};
use crate::limits::Limits;
use crate::pp::{DialectPolicy, PreprocessedStage};
use crate::span::{SourceMap, Span};
use crate::stage::{ExtensionDirective, Profile, StageKind, VersionDirective};

pub(crate) struct Parser<'a> {
    source: &'a str,
    tokens: &'a [Token],
    pos: usize,
    stage: StageKind,
    source_map: Option<&'a SourceMap>,
    dialect: &'a DialectPolicy,
    limits: &'a Limits,
    diags: &'a mut DiagnosticBag,
    unit: TranslationUnit,
    depth: usize,
    node_count: usize,
    type_scopes: Vec<BTreeSet<String>>,
}

impl<'a> Parser<'a> {
    fn new(
        source: &'a str,
        tokens: &'a [Token],
        source_map: Option<&'a SourceMap>,
        dialect: &'a DialectPolicy,
        limits: &'a Limits,
        diags: &'a mut DiagnosticBag,
        unit: TranslationUnit,
    ) -> Self {
        let stage = unit.stage;
        Self {
            source,
            tokens,
            pos: 0,
            stage,
            source_map,
            dialect,
            limits,
            diags,
            unit,
            depth: 0,
            node_count: 0,
            type_scopes: vec![BTreeSet::new()],
        }
    }

    fn eof_token(&self) -> Token {
        if let Some(last) = self.tokens.last() {
            let span = if last.kind == TokenKind::Eof {
                last.span
            } else if last.span.is_synthetic() {
                Span::SYNTHETIC
            } else {
                Span::new(last.span.end, last.span.end)
            };
            Token {
                kind: TokenKind::Eof,
                span,
            }
        } else {
            let end = u32::try_from(self.source.len()).unwrap_or(0);
            Token {
                kind: TokenKind::Eof,
                span: Span::new(end, end),
            }
        }
    }

    fn node_limit(&self) -> usize {
        self.limits.max_ast_nodes.min(u32::MAX as usize)
    }

    pub(crate) fn node_limit_exceeded(&self) -> bool {
        self.node_count > self.node_limit()
    }

    pub(crate) fn reset_recovery_state(&mut self) {
        self.depth = 0;
        self.type_scopes.truncate(1);
    }

    fn bump_node_count(&mut self, span: Span) -> Result<(), ()> {
        let limit = self.node_limit();
        if self.node_count >= limit {
            if self.node_count == limit {
                self.node_count = self.node_count.saturating_add(1);
                let max = self.limits.max_ast_nodes;
                self.error(
                    DiagCode::NodeLimitExceeded,
                    span,
                    format!("AST node limit ({max}) exceeded"),
                );
            }
            return Err(());
        }
        self.node_count += 1;
        Ok(())
    }

    pub(crate) fn slice(&self, span: Span) -> &'a str {
        if span.is_synthetic() {
            return "";
        }
        self.source
            .get(span.start as usize..span.end as usize)
            .unwrap_or("")
    }

    pub(crate) fn peek(&self) -> Token {
        self.tokens
            .get(self.pos)
            .copied()
            .unwrap_or_else(|| self.eof_token())
    }

    pub(crate) fn peek_kind(&self) -> TokenKind {
        self.peek().kind
    }

    pub(crate) fn peek_kind_at(&self, offset: usize) -> TokenKind {
        self.pos
            .checked_add(offset)
            .and_then(|idx| self.tokens.get(idx))
            .map_or(TokenKind::Eof, |tok| tok.kind)
    }

    pub(crate) fn pos(&self) -> usize {
        self.pos
    }

    pub(crate) fn is_eof(&self) -> bool {
        self.peek_kind() == TokenKind::Eof
    }

    pub(crate) fn bump(&mut self) -> Token {
        let tok = self.peek();
        if tok.kind != TokenKind::Eof && self.pos < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    pub(crate) fn eat(&mut self, kind: TokenKind) -> Option<Token> {
        if self.peek_kind() == kind {
            Some(self.bump())
        } else {
            None
        }
    }

    pub(crate) fn describe_token(&self, tok: Token) -> Cow<'static, str> {
        describe_token(tok.kind, Some(self.slice(tok.span)))
    }

    pub(crate) fn expect(&mut self, kind: TokenKind) -> Result<Token, ()> {
        if let Some(tok) = self.eat(kind) {
            Ok(tok)
        } else {
            let got = self.peek();
            let expected = describe_token(kind, None);
            let found = self.describe_token(got);
            self.error(
                DiagCode::UnexpectedToken,
                got.span,
                format!("expected {expected}, found {found}"),
            );
            Err(())
        }
    }

    pub(crate) fn expect_ident(&mut self) -> Result<(String, Span), ()> {
        let tok = self.peek();
        if tok.kind == TokenKind::Ident {
            self.bump();
            let name = self.slice(tok.span).to_owned();
            Ok((name, tok.span))
        } else {
            let found = self.describe_token(tok);
            self.error(
                DiagCode::UnexpectedToken,
                tok.span,
                format!("expected identifier, found {found}"),
            );
            Err(())
        }
    }

    pub(crate) fn prev_span(&self) -> Span {
        self.pos
            .checked_sub(1)
            .and_then(|idx| self.tokens.get(idx))
            .map(|tok| tok.span)
            .unwrap_or_else(|| self.peek().span)
    }

    pub(crate) fn register_type_name(&mut self, name: &str) {
        if name.is_empty() {
            return;
        }
        if self.type_scopes.is_empty() {
            self.type_scopes.push(BTreeSet::new());
        }
        if let Some(scope) = self.type_scopes.last_mut() {
            scope.insert(name.to_owned());
        }
    }

    // WARN(spec-reading): bracket lookahead aborts at ;/{/} and caps nesting at max_parse_depth, no rule found
    pub(crate) fn skip_balanced_brackets(&self, mut off: usize) -> Option<usize> {
        let max_depth = self.limits.max_parse_depth;
        while self.peek_kind_at(off) == TokenKind::LBracket {
            off = off.saturating_add(1);
            let mut bracket_depth: usize = 1;
            if bracket_depth > max_depth {
                return None;
            }
            while bracket_depth > 0 {
                match self.peek_kind_at(off) {
                    TokenKind::LBracket => {
                        bracket_depth = bracket_depth.saturating_add(1);
                        if bracket_depth > max_depth {
                            return None;
                        }
                    }
                    TokenKind::RBracket => bracket_depth -= 1,
                    TokenKind::Eof | TokenKind::Semi | TokenKind::LBrace | TokenKind::RBrace => {
                        return None;
                    }
                    _ => {}
                }
                off = off.saturating_add(1);
            }
        }
        Some(off)
    }

    // WARN(spec-reading): accepts (void) as an empty list in both parameter lists and call arguments, GLSL 4.60 §9
    pub(crate) fn eat_empty_paren_tail(&mut self) -> Option<Span> {
        if let Some(rparen) = self.eat(TokenKind::RParen) {
            return Some(rparen.span);
        }
        if self.peek_kind() == TokenKind::Keyword(Keyword::Void)
            && self.peek_kind_at(1) == TokenKind::RParen
        {
            self.bump();
            return Some(self.bump().span);
        }
        None
    }

    pub(crate) fn is_type_name(&self, name: &str) -> bool {
        self.type_scopes
            .iter()
            .rev()
            .any(|scope| scope.contains(name))
    }

    pub(crate) fn with_type_scope<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        self.type_scopes.push(BTreeSet::new());
        let res = f(self);
        if self.type_scopes.len() > 1 {
            self.type_scopes.pop();
        }
        res
    }

    pub(crate) fn alloc_expr(&mut self, kind: ExprKind, span: Span) -> Result<ExprId, ()> {
        self.bump_node_count(span)?;
        Ok(self.unit.exprs.alloc(Expr { kind, span }))
    }

    pub(crate) fn alloc_stmt(&mut self, kind: StmtKind, span: Span) -> Result<StmtId, ()> {
        self.bump_node_count(span)?;
        Ok(self.unit.stmts.alloc(Stmt { kind, span }))
    }

    pub(crate) fn alloc_decl(&mut self, kind: DeclKind, span: Span) -> Result<DeclId, ()> {
        self.bump_node_count(span)?;
        Ok(self.unit.decl_arena.alloc(Decl { kind, span }))
    }

    pub(crate) fn alloc_type_spec(&mut self, spec: TypeSpec) -> Result<TypeSpecId, ()> {
        self.bump_node_count(spec.span)?;
        Ok(self.unit.type_specs.alloc(spec))
    }

    pub(crate) fn unit(&self) -> &TranslationUnit {
        &self.unit
    }

    pub(crate) fn unit_mut(&mut self) -> &mut TranslationUnit {
        &mut self.unit
    }

    pub(crate) fn with_depth<T>(
        &mut self,
        span: Span,
        f: impl FnOnce(&mut Self) -> Result<T, ()>,
    ) -> Result<T, ()> {
        if self.depth >= self.limits.max_parse_depth {
            let max = self.limits.max_parse_depth;
            self.error(
                DiagCode::ParseDepthExceeded,
                span,
                format!("parse nesting depth limit ({max}) exceeded"),
            );
            return Err(());
        }
        self.depth += 1;
        let res = f(self);
        self.depth = self.depth.saturating_sub(1);
        res
    }

    pub(crate) fn error(&mut self, code: DiagCode, span: Span, message: impl Into<String>) {
        // Snippets have no source map, so force synthetic spans to avoid attributing errors to line 1.
        let diag_span = if self.source_map.is_none() {
            Span::SYNTHETIC
        } else {
            span
        };
        self.diags.error(
            code,
            Some(self.stage),
            self.source_map,
            Some(diag_span),
            message,
        );
    }

    fn loose_declaration_syntax(&mut self, span: Span, case: impl AsRef<str>) -> Result<(), ()> {
        let Some(source_map) = self.source_map else {
            return Ok(());
        };
        let version = self.unit.version;
        if version.number != 460 || version.profile == Profile::Es {
            return Ok(());
        }

        let case = case.as_ref();
        if self.dialect.allow_loose_declaration_syntax {
            self.diags.warn_leniency(
                DialectLeniency::LooseDeclarationSyntax,
                self.stage,
                Some(source_map),
                span,
                format!("accepting non-standard declaration syntax ({case})"),
            );
            Ok(())
        } else {
            self.error(DiagCode::UnexpectedToken, span, case);
            Err(())
        }
    }

    pub(crate) fn synchronize_stmt(&mut self) {
        // Leave closing brace intact so an enclosing block can terminate cleanly.
        self.synchronize(false, is_stmt_sync_start);
    }

    // WARN(spec-reading): error recovery syncs on ;, }, balanced {}, or fixed decl/stmt starter keywords, no rule found
    fn synchronize(&mut self, consume_rbrace: bool, is_sync_start: fn(TokenKind) -> bool) {
        let mut brace_depth = 0usize;
        let mut advanced = false;

        while !self.is_eof() {
            let kind = self.peek_kind();
            if brace_depth == 0 {
                if kind == TokenKind::Semi {
                    self.bump();
                    return;
                }
                if kind == TokenKind::RBrace {
                    if consume_rbrace {
                        self.bump();
                    }
                    return;
                }
                if advanced && is_sync_start(kind) {
                    return;
                }
            }

            match kind {
                TokenKind::LBrace => {
                    brace_depth = brace_depth.saturating_add(1);
                    self.bump();
                    advanced = true;
                }
                TokenKind::RBrace => {
                    brace_depth = brace_depth.saturating_sub(1);
                    self.bump();
                    advanced = true;
                    if brace_depth == 0 {
                        return;
                    }
                }
                _ => {
                    self.bump();
                    advanced = true;
                }
            }
        }
    }

    fn parse_top_level_decls(&mut self) {
        while !self.is_eof() {
            if self.node_limit_exceeded() {
                break;
            }
            let start_pos = self.pos();
            match decl::parse_top_level_decl(self) {
                Ok(decl_id) => self.unit.decls.push(decl_id),
                Err(()) => {
                    self.reset_recovery_state();
                    if self.node_limit_exceeded() {
                        break;
                    }
                    self.synchronize(true, is_decl_sync_start);
                }
            }
            if self.pos() == start_pos && !self.is_eof() {
                self.bump();
            }
        }
    }
}

pub(crate) fn parse_preprocessed(
    preprocessed: &PreprocessedStage,
    tokens: &TokenStream,
    dialect: &DialectPolicy,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> TranslationUnit {
    let unit = empty_unit(
        preprocessed.stage,
        preprocessed.version,
        preprocessed.extensions.clone(),
    );
    let mut parser = Parser::new(
        &preprocessed.text,
        &tokens.tokens,
        Some(&preprocessed.source_map),
        dialect,
        limits,
        diags,
        unit,
    );
    parser.parse_top_level_decls();
    parser.unit
}

fn parse_snippet<T>(
    source: &str,
    stage: StageKind,
    type_names: &[&str],
    dialect: &DialectPolicy,
    limits: &Limits,
    diags: &mut DiagnosticBag,
    f: impl FnOnce(&mut Parser<'_>, bool) -> T,
) -> (T, TranslationUnit) {
    let had_errors_before = diags.has_errors();
    let diag_count_before = diags.as_slice().len();
    let tokens = crate::lex::lexer::lex_source(source, Some(stage), None, dialect, limits, diags);
    let lex_emitted_error = (!had_errors_before && diags.has_errors())
        || diags
            .as_slice()
            .get(diag_count_before..)
            .is_some_and(|added| added.iter().any(|d| d.severity == Severity::Error));
    let unit = empty_unit(stage, VersionDirective::default(), Vec::new());
    let mut parser = Parser::new(source, &tokens.tokens, None, dialect, limits, diags, unit);
    for name in type_names {
        parser.register_type_name(name);
    }
    let out = f(&mut parser, lex_emitted_error);
    let mut unit = parser.unit;
    scrub_unit_spans(&mut unit);
    (out, unit)
}

#[cfg(test)]
pub(crate) fn parse_decls_snippet(
    source: &str,
    stage: StageKind,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> TranslationUnit {
    parse_snippet(
        source,
        stage,
        &[],
        &DialectPolicy::default(),
        limits,
        diags,
        |parser, _| parser.parse_top_level_decls(),
    )
    .1
}

#[cfg(test)]
pub(crate) fn parse_decls_ok(src: &str, stage: StageKind) -> TranslationUnit {
    let mut diags = DiagnosticBag::new(64);
    let unit = parse_decls_snippet(src, stage, &Limits::default(), &mut diags);
    assert!(
        !diags.has_errors(),
        "unexpected parse errors for `{src}`: {:?}",
        diags.as_slice()
    );
    unit
}

pub(crate) fn parse_stmts_snippet(
    source: &str,
    stage: StageKind,
    type_names: &[&str],
    dialect: &DialectPolicy,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> (Vec<StmtId>, TranslationUnit) {
    parse_snippet(
        source,
        stage,
        type_names,
        dialect,
        limits,
        diags,
        |parser, _| stmt::parse_stmt_list(parser, false),
    )
}

pub(crate) fn parse_expr_snippet(
    source: &str,
    stage: StageKind,
    type_names: &[&str],
    dialect: &DialectPolicy,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> (Option<ExprId>, TranslationUnit) {
    parse_snippet(
        source,
        stage,
        type_names,
        dialect,
        limits,
        diags,
        |parser, lex_emitted_error| {
            if parser.is_eof() {
                if !lex_emitted_error {
                    let span = parser.peek().span;
                    parser.error(
                        DiagCode::UnexpectedToken,
                        span,
                        "expected expression, found end of file",
                    );
                }
                None
            } else {
                match expr::parse_expr(parser) {
                    Ok(id) => {
                        if !parser.is_eof() {
                            let got = parser.peek();
                            let found = parser.describe_token(got);
                            parser.error(
                                DiagCode::UnexpectedToken,
                                got.span,
                                format!("unexpected trailing token {found} after expression"),
                            );
                            None
                        } else {
                            Some(id)
                        }
                    }
                    Err(()) => None,
                }
            }
        },
    )
}

fn empty_unit(
    stage: StageKind,
    version: VersionDirective,
    extensions: Vec<ExtensionDirective>,
) -> TranslationUnit {
    TranslationUnit {
        stage,
        version,
        extensions,
        decls: Vec::new(),
        exprs: Arena::new(),
        stmts: Arena::new(),
        decl_arena: Arena::new(),
        type_specs: Arena::new(),
    }
}

fn is_decl_sync_start(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Keyword(
            Keyword::Layout
                | Keyword::Uniform
                | Keyword::Buffer
                | Keyword::Shared
                | Keyword::Attribute
                | Keyword::Varying
                | Keyword::Precision
                | Keyword::Struct
                | Keyword::Invariant
                | Keyword::Precise
                | Keyword::Subroutine
                | Keyword::Patch
                | Keyword::In
                | Keyword::Out
                | Keyword::Const
                | Keyword::Void
        )
    )
}

fn is_stmt_sync_start(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Keyword(
            Keyword::If
                | Keyword::Switch
                | Keyword::Case
                | Keyword::Default
                | Keyword::For
                | Keyword::While
                | Keyword::Do
                | Keyword::Break
                | Keyword::Continue
                | Keyword::Return
                | Keyword::Discard
        )
    )
}

fn describe_token(kind: TokenKind, source_text: Option<&str>) -> Cow<'static, str> {
    let text = source_text.filter(|s| !s.is_empty());
    match kind {
        TokenKind::Eof => Cow::Borrowed("end of file"),
        TokenKind::Ident => match text {
            Some(s) => Cow::Owned(format!("`{s}`")),
            None => Cow::Borrowed("identifier"),
        },
        TokenKind::Keyword(kw) => Cow::Owned(format!("`{}`", crate::lex::keywords::spelling(kw))),
        TokenKind::BoolLit(true) => Cow::Borrowed("`true`"),
        TokenKind::BoolLit(false) => Cow::Borrowed("`false`"),
        TokenKind::IntLit { .. } => match text {
            Some(s) => Cow::Owned(format!("`{s}`")),
            None => Cow::Borrowed("integer literal"),
        },
        TokenKind::FloatLit { .. } => match text {
            Some(s) => Cow::Owned(format!("`{s}`")),
            None => Cow::Borrowed("float literal"),
        },
        punctuator => Cow::Owned(format!(
            "`{}`",
            punct_spelling(punctuator).expect("remaining token kinds are punctuators")
        )),
    }
}

fn scrub_unit_spans(unit: &mut TranslationUnit) {
    unit.version.span = Span::SYNTHETIC;
    for ext in &mut unit.extensions {
        ext.span = Span::SYNTHETIC;
    }
    for (_, expr) in unit.exprs.iter_mut() {
        expr.span = Span::SYNTHETIC;
    }
    for (_, stmt) in unit.stmts.iter_mut() {
        stmt.span = Span::SYNTHETIC;
    }
    for (_, spec) in unit.type_specs.iter_mut() {
        spec.span = Span::SYNTHETIC;
        scrub_array_dims(&mut spec.dims);
        if let TypeSpecKind::Struct(spec_struct) = &mut spec.kind {
            scrub_struct_spec(spec_struct);
        }
    }
    for (_, decl) in unit.decl_arena.iter_mut() {
        decl.span = Span::SYNTHETIC;
        match &mut decl.kind {
            DeclKind::Empty | DeclKind::PrecisionDefault { .. } => {}
            DeclKind::QualifierOnly { qualifiers, .. } => scrub_qualifiers(qualifiers),
            DeclKind::Var {
                qualifiers,
                declarators,
                ..
            } => {
                scrub_qualifiers(qualifiers);
                for d in declarators {
                    d.span = Span::SYNTHETIC;
                    scrub_array_dims(&mut d.dims);
                    if let Some(init) = &mut d.init {
                        scrub_initializer(init);
                    }
                }
            }
            DeclKind::InterfaceBlock(block) => {
                scrub_qualifiers(&mut block.qualifiers);
                for member in &mut block.members {
                    scrub_struct_field(member);
                }
                scrub_array_dims(&mut block.instance_dims);
                block.span = Span::SYNTHETIC;
            }
            DeclKind::FunctionProto {
                ret_qualifiers,
                params,
                ..
            }
            | DeclKind::FunctionDef {
                ret_qualifiers,
                params,
                ..
            } => {
                scrub_qualifiers(ret_qualifiers);
                for param in params {
                    scrub_qualifiers(&mut param.qualifiers);
                    scrub_array_dims(&mut param.dims);
                    param.span = Span::SYNTHETIC;
                }
            }
        }
    }
}

fn scrub_qualifiers(qualifiers: &mut TypeQualifiers) {
    qualifiers.span = Span::SYNTHETIC;
    for item in &mut qualifiers.layout {
        item.span = Span::SYNTHETIC;
    }
}

fn scrub_struct_spec(spec: &mut StructSpec) {
    spec.span = Span::SYNTHETIC;
    for field in &mut spec.fields {
        scrub_struct_field(field);
    }
}

fn scrub_struct_field(field: &mut StructField) {
    scrub_qualifiers(&mut field.qualifiers);
    field.span = Span::SYNTHETIC;
    for d in &mut field.declarators {
        d.span = Span::SYNTHETIC;
        scrub_array_dims(&mut d.dims);
    }
}

fn scrub_array_dims(dims: &mut [ArrayDim]) {
    for dim in dims {
        dim.span = Span::SYNTHETIC;
    }
}

fn scrub_initializer(root: &mut Initializer) {
    let mut stack = vec![root];
    while let Some(init) = stack.pop() {
        if let Initializer::List(items, span) = init {
            *span = Span::SYNTHETIC;
            for item in items {
                stack.push(item);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::Diagnostic;

    fn make_preprocessed(stage: StageKind, text: &str) -> PreprocessedStage {
        PreprocessedStage {
            stage,
            text: text.to_owned(),
            source_map: SourceMap::default(),
            version: VersionDirective::default(),
            extensions: Vec::new(),
            pragmas: Vec::new(),
            comments: Vec::new(),
            diagnostics: Vec::new(),
        }
    }

    #[test]
    fn cursor_lookahead_and_slice() {
        let src = "foo + bar;";
        let tokens = vec![
            Token {
                kind: TokenKind::Ident,
                span: Span::new(0, 3),
            },
            Token {
                kind: TokenKind::Plus,
                span: Span::new(4, 5),
            },
            Token {
                kind: TokenKind::Ident,
                span: Span::new(6, 9),
            },
            Token {
                kind: TokenKind::Semi,
                span: Span::new(9, 10),
            },
            Token {
                kind: TokenKind::Eof,
                span: Span::new(10, 10),
            },
        ];
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let unit = empty_unit(StageKind::Vertex, VersionDirective::default(), Vec::new());
        let dialect = DialectPolicy::default();
        let mut p = Parser::new(src, &tokens, None, &dialect, &limits, &mut diags, unit);

        assert_eq!(p.peek_kind(), TokenKind::Ident);
        assert_eq!(p.peek_kind_at(1), TokenKind::Plus);
        assert_eq!(p.peek_kind_at(usize::MAX), TokenKind::Eof);
        assert_eq!(p.slice(Span::SYNTHETIC), "");
        assert_eq!(p.slice(Span::new(99, 120)), "");
        assert_eq!(p.pos(), 0);

        let (first, first_span) = p.expect_ident().expect("first ident");
        assert_eq!(first, "foo");
        assert_eq!(first_span, Span::new(0, 3));
        assert_eq!(p.prev_span(), Span::new(0, 3));
        assert!(p.eat(TokenKind::Plus).is_some());
        assert_eq!(p.pos(), 2);

        let bumped = p.bump();
        assert_eq!(p.slice(bumped.span), "bar");
        assert!(p.expect(TokenKind::Semi).is_ok());
        assert!(p.is_eof());
        assert_eq!(p.bump().kind, TokenKind::Eof);
        assert_eq!(p.prev_span(), Span::new(9, 10));
        drop(p);
        assert!(!diags.has_errors());
    }

    #[test]
    fn type_scopes_shadow_and_pop() {
        let tokens = [Token {
            kind: TokenKind::Eof,
            span: Span::new(0, 0),
        }];
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let unit = empty_unit(StageKind::Fragment, VersionDirective::default(), Vec::new());
        let dialect = DialectPolicy::default();
        let mut p = Parser::new("", &tokens, None, &dialect, &limits, &mut diags, unit);

        p.register_type_name("GlobalStruct");
        assert!(p.is_type_name("GlobalStruct"));
        assert!(!p.is_type_name("LocalStruct"));

        p.with_type_scope(|p| {
            p.register_type_name("LocalStruct");
            assert!(p.is_type_name("GlobalStruct"));
            assert!(p.is_type_name("LocalStruct"));
        });

        assert!(p.is_type_name("GlobalStruct"));
        assert!(!p.is_type_name("LocalStruct"));
    }

    #[test]
    fn depth_guard_method_bounds_and_unwinds() {
        let tokens = [Token {
            kind: TokenKind::Eof,
            span: Span::new(0, 0),
        }];
        let limits = Limits {
            max_parse_depth: 2,
            ..Limits::default()
        };
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let unit = empty_unit(StageKind::Fragment, VersionDirective::default(), Vec::new());
        let dialect = DialectPolicy::default();
        let mut p = Parser::new("", &tokens, None, &dialect, &limits, &mut diags, unit);

        let nested = p.with_depth(Span::new(0, 0), |p| {
            p.with_depth(Span::new(0, 0), |p| {
                p.with_depth(Span::new(0, 0), |_| Ok(()))
            })
        });
        assert!(nested.is_err());
        assert_eq!(p.depth, 0);
        assert!(
            p.diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::ParseDepthExceeded)
        );
        assert!(
            p.with_depth(Span::new(0, 0), |p| p
                .with_depth(Span::new(0, 0), |_| Ok(())))
                .is_ok()
        );
        assert_eq!(p.depth, 0);
    }

    #[test]
    fn skip_balanced_brackets_stops_at_stmt_boundary_and_depth_limit() {
        let dialect = DialectPolicy::default();
        let limits = Limits {
            max_parse_depth: 4,
            ..Limits::default()
        };

        let check = |src: &str, lim: &Limits| -> Option<TokenKind> {
            let mut diags = DiagnosticBag::new(lim.max_diagnostics);
            let tokens = crate::lex::lexer::lex_source(
                src,
                Some(StageKind::Fragment),
                None,
                &dialect,
                lim,
                &mut diags,
            );
            let unit = empty_unit(StageKind::Fragment, VersionDirective::default(), Vec::new());
            let p = Parser::new(src, &tokens.tokens, None, &dialect, lim, &mut diags, unit);
            p.skip_balanced_brackets(1).map(|off| p.peek_kind_at(off))
        };

        assert_eq!(check("float[2][a[0]] x;", &limits), Some(TokenKind::Ident));
        assert_eq!(check("S[2](a)", &limits), Some(TokenKind::LParen));
        assert_eq!(check("float[1; x] y;", &limits), None);
        assert_eq!(check("float[1 { x] y;", &limits), None);
        assert_eq!(check("float[1 } x] y;", &limits), None);
        assert_eq!(check("float[a[a[a[a[0]]]]] x;", &limits), None);
        let higher = Limits {
            max_parse_depth: 8,
            ..Limits::default()
        };
        assert_eq!(
            check("float[a[a[a[a[0]]]]] x;", &higher),
            Some(TokenKind::Ident)
        );

        // Hostile repeated malformed lines stay linear because lookahead stops at `;`.
        let mut hostile = "float[; ".repeat(4_000);
        hostile.push_str("int ok = 1;");
        let mut diags = DiagnosticBag::new(Limits::default().max_diagnostics);
        let (stmts, unit) = parse_stmts_snippet(
            &hostile,
            StageKind::Fragment,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
            &mut diags,
        );
        assert!(diags.has_errors());
        assert!(
            stmts
                .iter()
                .any(|&id| matches!(unit.stmts[id].kind, StmtKind::Decl(_)))
        );
    }

    fn parse_authored(source: &str, dialect: &DialectPolicy) -> DiagnosticBag {
        let limits = Limits::default();
        let input = crate::pp::PreprocessInput {
            stage: StageKind::Fragment,
            file: "declarations.fsh",
            dir: "",
            source,
            defines: &[],
            dialect,
            limits: &limits,
        };
        let pp = crate::preprocess_stage(&input, &crate::pp::NoIncludes).expect("preprocess");
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        diags.extend(pp.diagnostics.iter().cloned());
        let tokens = crate::lex::lexer::lex_stage(&pp, dialect, &limits, &mut diags);
        parse_preprocessed(&pp, &tokens, dialect, &limits, &mut diags);
        diags
    }

    #[test]
    fn duplicate_qualifiers_are_located_policy_uses() {
        for qualifier in [
            "flat",
            "centroid",
            "highp",
            "invariant",
            "precise",
            "coherent",
        ] {
            let source = format!("#version 460 core\n{qualifier} {qualifier} float first;");
            let expected_message = format!("duplicate GLSL qualifier {qualifier}");
            let expected_column = qualifier.len() as u32 + 2;
            for (policy, severity, code, message) in [
                (
                    DialectPolicy::default(),
                    Severity::Warning,
                    DiagCode::DialectLeniency(DialectLeniency::LooseDeclarationSyntax),
                    format!("accepting non-standard declaration syntax ({expected_message})"),
                ),
                (
                    DialectPolicy::strict(),
                    Severity::Error,
                    DiagCode::UnexpectedToken,
                    expected_message,
                ),
            ] {
                let diags = parse_authored(&source, &policy);
                assert_eq!(diags.has_errors(), severity == Severity::Error);
                let diag = &diags.as_slice()[0];
                assert_eq!(diag.severity, severity);
                assert_eq!(diag.code, code);
                assert_eq!(diag.file, "declarations.fsh");
                assert_eq!((diag.line, diag.column), (2, expected_column));
                assert_eq!(diag.message, message);
            }
        }
    }

    #[test]
    fn inline_struct_constructor_is_a_located_policy_use() {
        let source = "#version 460 core\nvoid main() { (struct { float x; }(1.0)); }";
        for (policy, severity, code, message) in [
            (
                DialectPolicy::default(),
                Severity::Warning,
                DiagCode::DialectLeniency(DialectLeniency::LooseDeclarationSyntax),
                "accepting non-standard declaration syntax (define the structure before constructing it)",
            ),
            (
                DialectPolicy::strict(),
                Severity::Error,
                DiagCode::UnexpectedToken,
                "define the structure before constructing it",
            ),
        ] {
            let diags = parse_authored(source, &policy);
            assert_eq!(diags.has_errors(), severity == Severity::Error);
            let diag = &diags.as_slice()[0];
            assert_eq!(diag.severity, severity);
            assert_eq!(diag.code, code);
            assert_eq!(diag.file, "declarations.fsh");
            assert_eq!((diag.line, diag.column), (2, 16));
            assert_eq!(diag.message, message);
        }
    }

    #[test]
    fn loose_declaration_warning_is_deduplicated_across_parser_uses() {
        let diags = parse_authored(
            "#version 460 core\nflat flat in float first;\nprecise precise float second;\n\
             void main() { (struct { float x; }(1.0)); }",
            &DialectPolicy::default(),
        );
        let [diag] = diags.as_slice() else {
            panic!("expected one warning: {:?}", diags.as_slice());
        };
        assert_eq!(diag.severity, Severity::Warning);
        assert_eq!(
            diag.code,
            DiagCode::DialectLeniency(DialectLeniency::LooseDeclarationSyntax)
        );
        assert_eq!((diag.line, diag.column), (2, 6));
    }

    #[test]
    fn declaration_policy_preserves_supported_forms() {
        let strict = DialectPolicy::strict();
        let diags = parse_authored(
            "#version 460 core\nlayout(std430) layout(binding = 0) coherent readonly buffer B { int x; };\n\
             struct S { int x; };\nprecise float x;\nprecise x;\n\
             float f(in const float x, const in float y);\n\
             void main() { float; void g(void); g(void); S(1); }",
            &strict,
        );
        assert!(diags.is_empty(), "{:?}", diags.as_slice());

        for version in ["450 core", "320 es"] {
            let source = format!("#version {version}\nflat flat in float x;");
            let diags = parse_authored(&source, &strict);
            assert!(diags.is_empty(), "{:?}", diags.as_slice());
        }

        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let (stmts, _) = parse_stmts_snippet(
            "highp highp float x; (struct { float x; }(1.0));",
            StageKind::Fragment,
            &[],
            &strict,
            &limits,
            &mut diags,
        );
        assert!(diags.is_empty(), "{:?}", diags.as_slice());
        assert_eq!(stmts.len(), 2);
    }

    #[test]
    fn empty_top_level_decls() {
        let pp = make_preprocessed(StageKind::Fragment, ";;;");
        let limits = Limits::default();
        let dialect = DialectPolicy::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let tokens = crate::lex::lexer::lex_stage(&pp, &dialect, &limits, &mut diags);

        let unit = parse_preprocessed(&pp, &tokens, &dialect, &limits, &mut diags);
        assert!(!diags.has_errors());
        assert_eq!(unit.decls.len(), 3);
        for &id in &unit.decls {
            assert_eq!(unit.decl_arena[id].kind, DeclKind::Empty);
        }
    }

    #[test]
    fn node_limit_exceeded_stops_parsing() {
        let limits = Limits {
            max_ast_nodes: 4,
            ..Limits::default()
        };
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);

        let unit = parse_decls_snippet(";;;;;;;", StageKind::Vertex, &limits, &mut diags);
        assert!(diags.has_errors());
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::NodeLimitExceeded)
        );
        assert_eq!(unit.decls.len(), 4);
    }

    #[test]
    fn depth_guard_deeply_nested_parens_on_2mib_thread() {
        let handle = std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(|| {
                let depth = Limits::default().max_parse_depth + 32;
                let mut src = String::with_capacity(depth * 2 + 1);
                for _ in 0..depth {
                    src.push('(');
                }
                src.push('1');
                for _ in 0..depth {
                    src.push(')');
                }
                let limits = Limits::default();
                let mut diags = DiagnosticBag::new(limits.max_diagnostics);
                let (expr, _unit) = parse_expr_snippet(
                    &src,
                    StageKind::Fragment,
                    &[],
                    &DialectPolicy::default(),
                    &limits,
                    &mut diags,
                );
                assert!(expr.is_none());
                assert!(diags.has_errors());
                assert!(
                    diags
                        .as_slice()
                        .iter()
                        .any(|d| d.code == DiagCode::ParseDepthExceeded)
                );
            })
            .expect("spawn 2 MiB thread");
        handle
            .join()
            .expect("thread finished without stack overflow");
    }

    #[test]
    fn depth_guard_deeply_nested_blocks_on_2mib_thread() {
        let handle = std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(|| {
                let depth = Limits::default().max_parse_depth + 32;
                let mut src = String::with_capacity(depth * 2);
                for _ in 0..depth {
                    src.push('{');
                }
                for _ in 0..depth {
                    src.push('}');
                }
                let limits = Limits::default();
                let mut diags = DiagnosticBag::new(limits.max_diagnostics);
                let (_stmts, _unit) = parse_stmts_snippet(
                    &src,
                    StageKind::Fragment,
                    &[],
                    &DialectPolicy::default(),
                    &limits,
                    &mut diags,
                );
                assert!(diags.has_errors());
                assert!(
                    diags
                        .as_slice()
                        .iter()
                        .any(|d| d.code == DiagCode::ParseDepthExceeded)
                );
            })
            .expect("spawn 2 MiB thread");
        handle
            .join()
            .expect("thread finished without stack overflow");
    }

    #[test]
    fn hook_snippet_decls_stmts_and_expr_use_synthetic_spans() {
        let limits = Limits::default();

        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let decl_unit = parse_decls_snippet(
            "uniform float u_time; float helper(float x) { return x; }",
            StageKind::Vertex,
            &limits,
            &mut diags,
        );
        assert!(!diags.has_errors());
        assert_eq!(decl_unit.decls.len(), 2);
        for (_, d) in decl_unit.decl_arena.iter() {
            assert!(d.span.is_synthetic());
        }
        for (_, s) in decl_unit.stmts.iter() {
            assert!(s.span.is_synthetic());
        }
        for (_, e) in decl_unit.exprs.iter() {
            assert!(e.span.is_synthetic());
        }
        for (_, t) in decl_unit.type_specs.iter() {
            assert!(t.span.is_synthetic());
        }

        let mut stmt_diags = DiagnosticBag::new(limits.max_diagnostics);
        let (stmts, stmt_unit) = parse_stmts_snippet(
            "float a = 1.0; gl_Position = vec4(a);",
            StageKind::Vertex,
            &[],
            &DialectPolicy::default(),
            &limits,
            &mut stmt_diags,
        );
        assert!(!stmt_diags.has_errors());
        assert_eq!(stmts.len(), 2);
        for (_, s) in stmt_unit.stmts.iter() {
            assert!(s.span.is_synthetic());
        }

        let mut expr_diags = DiagnosticBag::new(limits.max_diagnostics);
        let (expr, expr_unit) = parse_expr_snippet(
            "a + b * 2.0",
            StageKind::Fragment,
            &[],
            &DialectPolicy::default(),
            &limits,
            &mut expr_diags,
        );
        assert!(!expr_diags.has_errors());
        let id = expr.expect("parsed expr");
        assert!(expr_unit.exprs[id].span.is_synthetic());

        let mut trailing_diags = DiagnosticBag::new(limits.max_diagnostics);
        let (trailing, _) = parse_expr_snippet(
            "1 + 2 ;",
            StageKind::Fragment,
            &[],
            &DialectPolicy::default(),
            &limits,
            &mut trailing_diags,
        );
        assert!(trailing.is_none());
        assert!(
            trailing_diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UnexpectedToken)
        );

        let mut empty_diags = DiagnosticBag::new(limits.max_diagnostics);
        let (empty, _) = parse_expr_snippet(
            "",
            StageKind::Fragment,
            &[],
            &DialectPolicy::default(),
            &limits,
            &mut empty_diags,
        );
        assert!(empty.is_none());
        assert!(
            empty_diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UnexpectedToken)
        );
    }

    #[test]
    fn statement_snippets_resolve_seeded_types() {
        let source = "Pair p = Pair(1); Pair[1](p);";
        let limits = Limits::default();
        let dialect = DialectPolicy::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let (stmts, unit) = parse_stmts_snippet(
            source,
            StageKind::Fragment,
            &["Pair"],
            &dialect,
            &limits,
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_eq!(stmts.len(), 2);
        let StmtKind::Decl(decl) = unit.stmts[stmts[0]].kind else {
            panic!("expected a declaration");
        };
        let DeclKind::Var {
            ty, declarators, ..
        } = &unit.decl_arena[decl].kind
        else {
            panic!("expected a variable declaration");
        };
        assert!(matches!(&unit.type_specs[*ty].kind, TypeSpecKind::Named(name) if name == "Pair"));
        let Some(Initializer::Expr(init)) = &declarators[0].init else {
            panic!("expected an initializer expression");
        };
        assert!(matches!(
            unit.exprs[*init].kind,
            ExprKind::TypeCtor { ty, .. }
                if matches!(&unit.type_specs[ty].kind, TypeSpecKind::Named(name) if name == "Pair")
                    && unit.type_specs[ty].dims.is_empty()
        ));
        let StmtKind::Expr(expr) = unit.stmts[stmts[1]].kind else {
            panic!("expected an array constructor statement");
        };
        assert!(matches!(
            unit.exprs[expr].kind,
            ExprKind::TypeCtor { ty, .. }
                if matches!(&unit.type_specs[ty].kind, TypeSpecKind::Named(name) if name == "Pair")
                    && unit.type_specs[ty].dims.len() == 1
        ));

        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let _ = parse_stmts_snippet(
            source,
            StageKind::Fragment,
            &[],
            &dialect,
            &limits,
            &mut diags,
        );
        assert_eq!(diags.as_slice()[0].code, DiagCode::UnexpectedToken);
    }

    #[test]
    fn statement_snippets_keep_seeded_types_after_local_scope_ends() {
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let (stmts, unit) = parse_stmts_snippet(
            "{ struct Local { int x; }; Local(1); } Pair(2); Local(3);",
            StageKind::Fragment,
            &["Pair"],
            &DialectPolicy::default(),
            &limits,
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        let [block, pair, local] = stmts.as_slice() else {
            panic!("expected a block and two expressions");
        };
        let StmtKind::Block(body) = &unit.stmts[*block].kind else {
            panic!("expected a block");
        };
        let StmtKind::Expr(inner) = unit.stmts[body[1]].kind else {
            panic!("expected an expression in the block");
        };
        let (StmtKind::Expr(pair), StmtKind::Expr(outer)) =
            (&unit.stmts[*pair].kind, &unit.stmts[*local].kind)
        else {
            panic!("expected two expressions after the block");
        };
        assert!(matches!(unit.exprs[inner].kind, ExprKind::TypeCtor { .. }));
        assert!(matches!(unit.exprs[*pair].kind, ExprKind::TypeCtor { .. }));
        assert!(
            matches!(&unit.exprs[*outer].kind, ExprKind::Call { callee, .. } if callee == "Local")
        );
    }

    #[test]
    fn expression_snippets_use_seeded_types_and_the_caller_dialect() {
        let limits = Limits::default();
        let dialect = DialectPolicy {
            allow_legacy_octal: true,
            ..DialectPolicy::default()
        };
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let (expr, unit) = parse_expr_snippet(
            "Pair(08)",
            StageKind::Fragment,
            &["Pair"],
            &dialect,
            &limits,
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        let ExprKind::TypeCtor { ty, args } = &unit.exprs[expr.expect("parsed constructor")].kind
        else {
            panic!("expected a constructor");
        };
        assert!(matches!(&unit.type_specs[*ty].kind, TypeSpecKind::Named(name) if name == "Pair"));
        assert!(matches!(unit.exprs[args[0]].kind, ExprKind::IntLit(8)));
    }

    #[test]
    fn error_recovery_continues_after_malformed_decl() {
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let unit = parse_decls_snippet(
            "float = ; int ok = 1;",
            StageKind::Fragment,
            &limits,
            &mut diags,
        );
        assert!(diags.has_errors());
        assert!(
            unit.decls
                .iter()
                .any(|&id| matches!(unit.decl_arena[id].kind, DeclKind::Var { .. }))
        );
    }

    #[test]
    fn expr_snippet_eof_always_sets_error_diagnostic() {
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        diags.push(Diagnostic::new(
            Severity::Warning,
            DiagCode::UnsupportedExtension,
            Some(StageKind::Fragment),
            None,
            Some(Span::SYNTHETIC),
            "prior warning",
        ));
        let (expr, _) = parse_expr_snippet(
            "",
            StageKind::Fragment,
            &[],
            &DialectPolicy::default(),
            &limits,
            &mut diags,
        );
        assert!(expr.is_none());
        assert!(diags.has_errors());
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.severity == Severity::Error && d.code == DiagCode::UnexpectedToken)
        );
    }

    #[test]
    fn describe_token_uses_source_spelling_and_fallback_labels() {
        use crate::lex::IntRadix;
        use crate::lex::keywords::{lookup_keyword, spelling};

        assert_eq!(describe_token(TokenKind::Eof, None), "end of file");
        assert_eq!(describe_token(TokenKind::Semi, None), "`;`");
        assert_eq!(describe_token(TokenKind::ShlEq, None), "`<<=`");
        assert_eq!(describe_token(TokenKind::BoolLit(true), None), "`true`");
        assert_eq!(describe_token(TokenKind::BoolLit(false), None), "`false`");
        assert_eq!(describe_token(TokenKind::Ident, Some("myVar")), "`myVar`");
        assert_eq!(describe_token(TokenKind::Ident, None), "identifier");
        assert_eq!(describe_token(TokenKind::Ident, Some("")), "identifier");
        assert_eq!(
            describe_token(
                TokenKind::IntLit {
                    value: 255,
                    unsigned: true,
                    radix: IntRadix::Hex,
                    overflow: false,
                },
                Some("0xffu"),
            ),
            "`0xffu`"
        );
        assert_eq!(
            describe_token(
                TokenKind::IntLit {
                    value: 0,
                    unsigned: false,
                    radix: IntRadix::Dec,
                    overflow: false,
                },
                None,
            ),
            "integer literal"
        );
        assert_eq!(
            describe_token(
                TokenKind::FloatLit {
                    value: 1.5,
                    is_double: true,
                },
                Some("1.5lf"),
            ),
            "`1.5lf`"
        );
        assert_eq!(
            describe_token(
                TokenKind::FloatLit {
                    value: 0.0,
                    is_double: false,
                },
                None,
            ),
            "float literal"
        );

        for kw in [
            Keyword::Void,
            Keyword::While,
            Keyword::NoPerspective,
            Keyword::AtomicUint,
            Keyword::Sampler2DArrayShadow,
            Keyword::UImage2DMSArray,
            Keyword::SamplerShadow,
            Keyword::UTexture2DMSArray,
        ] {
            let spell = spelling(kw);
            assert_eq!(
                describe_token(TokenKind::Keyword(kw), None),
                format!("`{spell}`")
            );
            assert_eq!(lookup_keyword(spell, false), Some(kw), "{spell}");
        }

        let limits = Limits::default();
        let mut trail_ident = DiagnosticBag::new(8);
        let _ = parse_expr_snippet(
            "1 + 2 foo",
            StageKind::Fragment,
            &[],
            &DialectPolicy::default(),
            &limits,
            &mut trail_ident,
        );
        assert_eq!(
            trail_ident.as_slice()[0].message,
            "unexpected trailing token `foo` after expression"
        );

        let mut trail_lit = DiagnosticBag::new(8);
        let _ = parse_expr_snippet(
            "1 + 2 0xffu",
            StageKind::Fragment,
            &[],
            &DialectPolicy::default(),
            &limits,
            &mut trail_lit,
        );
        assert_eq!(
            trail_lit.as_slice()[0].message,
            "unexpected trailing token `0xffu` after expression"
        );

        let mut bad_ident = DiagnosticBag::new(8);
        let _ = parse_decls_snippet("float 123;", StageKind::Fragment, &limits, &mut bad_ident);
        assert_eq!(
            bad_ident.as_slice()[0].message,
            "expected identifier, found `123`"
        );

        let mut bad_kw = DiagnosticBag::new(8);
        let _ = parse_stmts_snippet(
            "do x = 1; for",
            StageKind::Fragment,
            &[],
            &DialectPolicy::default(),
            &limits,
            &mut bad_kw,
        );
        assert_eq!(
            bad_kw.as_slice()[0].message,
            "expected `while`, found `for`"
        );

        let mut bad_ty = DiagnosticBag::new(8);
        let _ = parse_decls_snippet("if x;", StageKind::Fragment, &limits, &mut bad_ty);
        assert_eq!(
            bad_ty.as_slice()[0].message,
            "expected type specifier, found `if`"
        );
    }
}
