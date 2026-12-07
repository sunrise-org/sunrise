use crate::ast::{
    DeclId, DeclKind, Initializer, InterfaceBlockDecl, ParamDecl, ParamDir, StorageQual,
    TypeQualifiers, TypeSpecId, VarDeclarator,
};
use crate::diag::DiagCode;
use crate::lex::{Keyword, TokenKind};
use crate::parse::Parser;
use crate::parse::expr::parse_assignment_expr;
use crate::parse::stmt::parse_block_stmts;
use crate::parse::types::{
    is_empty_qualifiers, is_qualifier_start, parse_array_dims, parse_brace_fields,
    parse_qualifiers, parse_type_spec, precision_qual, span_with_array_dims,
};
use crate::span::Span;

pub(crate) fn parse_top_level_decl(p: &mut Parser<'_>) -> Result<DeclId, ()> {
    // WARN(spec-reading): accepts empty top-level ';' as DeclKind::Empty across all versions, GLSL 4.60 §9
    if let Some(semi) = p.eat(TokenKind::Semi) {
        return p.alloc_decl(DeclKind::Empty, semi.span);
    }

    if p.peek_kind() == TokenKind::Keyword(Keyword::Precision) {
        return parse_precision_default(p);
    }

    let qualifiers = parse_qualifiers(p, false)?;

    if !is_empty_qualifiers(&qualifiers) {
        if let Some(semi) = p.eat(TokenKind::Semi) {
            let span = qualifiers.span.merge(semi.span);
            return p.alloc_decl(
                DeclKind::QualifierOnly {
                    qualifiers,
                    names: Vec::new(),
                },
                span,
            );
        }

        // WARN(spec-reading): accepts comma-separated identifier lists after any non-empty qualifier as QualifierOnly, GLSL 4.60 §9
        if p.peek_kind() == TokenKind::Ident
            && matches!(p.peek_kind_at(1), TokenKind::Semi | TokenKind::Comma)
        {
            return parse_qualifier_only_names(p, qualifiers);
        }

        if is_interface_block_storage(qualifiers.storage)
            && p.peek_kind() == TokenKind::Ident
            && p.peek_kind_at(1) == TokenKind::LBrace
        {
            return parse_interface_block(p, qualifiers);
        }
    }

    parse_typed_decl(p, qualifiers, true)
}

pub(crate) fn parse_local_decl(p: &mut Parser<'_>) -> Result<DeclId, ()> {
    if p.peek_kind() == TokenKind::Keyword(Keyword::Precision) {
        return parse_precision_default(p);
    }

    let qualifiers = parse_qualifiers(p, false)?;
    parse_typed_decl(p, qualifiers, false)
}

fn parse_typed_decl(
    p: &mut Parser<'_>,
    qualifiers: TypeQualifiers,
    allow_body: bool,
) -> Result<DeclId, ()> {
    let ty = parse_type_spec(p)?;
    let ty_span = p.unit().type_specs.get(ty).span;

    if let Some(semi) = p.eat(TokenKind::Semi) {
        let span = qualifiers.span.merge(ty_span).merge(semi.span);
        return p.alloc_decl(
            DeclKind::Var {
                qualifiers,
                ty,
                declarators: Vec::new(),
            },
            span,
        );
    }

    // WARN(spec-reading): allows local function prototypes while rejecting local function bodies, GLSL 4.60 §9
    if p.peek_kind() == TokenKind::Ident && p.peek_kind_at(1) == TokenKind::LParen {
        return parse_function_decl(p, qualifiers, ty, ty_span, allow_body);
    }

    parse_var_decl_tail(p, qualifiers, ty, ty_span)
}

pub(crate) fn parse_condition_decl(p: &mut Parser<'_>) -> Result<DeclId, ()> {
    let qualifiers = parse_qualifiers(p, false)?;
    let ty = parse_type_spec(p)?;
    let ty_span = p.unit().type_specs.get(ty).span;

    let (name, name_span) = p.expect_ident()?;
    // WARN(spec-reading): parses optional array dims on condition declarator and defers rejection to sema, GLSL 4.60 §9
    let dims = parse_array_dims(p)?;
    p.expect(TokenKind::Eq)?;
    let init = parse_initializer(p)?;

    let decl_span = span_with_array_dims(name_span, &dims).merge(initializer_span(p, &init));

    let full_span = qualifiers.span.merge(ty_span).merge(decl_span);
    p.alloc_decl(
        DeclKind::Var {
            qualifiers,
            ty,
            declarators: vec![VarDeclarator {
                name,
                dims,
                init: Some(init),
                span: decl_span,
            }],
        },
        full_span,
    )
}

fn parse_initializer(p: &mut Parser<'_>) -> Result<Initializer, ()> {
    if let Some(lbrace) = p.eat(TokenKind::LBrace) {
        p.with_depth(lbrace.span, |p| parse_initializer_list_body(p, lbrace.span))
    } else {
        let expr = parse_assignment_expr(p)?;
        Ok(Initializer::Expr(expr))
    }
}

// WARN(spec-reading): declaration lookahead accepts a declarator after a type, or a semicolon after a built-in type in statement position, GLSL 4.60 §§4.13, 9
pub(crate) fn looks_like_local_decl(p: &Parser<'_>, allow_empty: bool) -> bool {
    let first = p.peek();
    match first.kind {
        TokenKind::Keyword(Keyword::Precision | Keyword::Struct) => return true,
        kind if is_qualifier_start(kind) => return true,
        TokenKind::Keyword(kw) if kw.is_builtin_type() => {}
        TokenKind::Ident if p.is_type_name(p.slice(first.span)) => {}
        _ => return false,
    }

    p.skip_balanced_brackets(1)
        .is_some_and(|after| match p.peek_kind_at(after) {
            TokenKind::Ident => true,
            TokenKind::Semi => {
                // A value declaration can hide a named type, leaving a valid expression statement.
                allow_empty && matches!(first.kind, TokenKind::Keyword(_))
            }
            _ => false,
        })
}

// WARN(spec-reading): parses precision default declarations at global and local scope with any type specifier, GLSL 4.60 §4.7.4
fn parse_precision_default(p: &mut Parser<'_>) -> Result<DeclId, ()> {
    let prec_kw = p.expect(TokenKind::Keyword(Keyword::Precision))?;
    let tok = p.peek();
    let Some(precision) = (match tok.kind {
        TokenKind::Keyword(kw) => precision_qual(kw),
        _ => None,
    }) else {
        p.error(
            DiagCode::UnexpectedToken,
            tok.span,
            "expected `highp`, `mediump`, or `lowp` after `precision`",
        );
        return Err(());
    };
    p.bump();
    let ty = parse_type_spec(p)?;
    let semi = p.expect(TokenKind::Semi)?;
    let span = prec_kw.span.merge(semi.span);
    p.alloc_decl(DeclKind::PrecisionDefault { precision, ty }, span)
}

fn parse_qualifier_only_names(
    p: &mut Parser<'_>,
    qualifiers: TypeQualifiers,
) -> Result<DeclId, ()> {
    let mut names = Vec::new();
    loop {
        let (name, _) = p.expect_ident()?;
        names.push(name);
        if p.eat(TokenKind::Comma).is_none() {
            break;
        }
    }
    let semi = p.expect(TokenKind::Semi)?;
    let span = qualifiers.span.merge(semi.span);
    p.alloc_decl(DeclKind::QualifierOnly { qualifiers, names }, span)
}

fn is_interface_block_storage(storage: Option<StorageQual>) -> bool {
    matches!(
        storage,
        Some(
            StorageQual::In
                | StorageQual::Out
                | StorageQual::Uniform
                | StorageQual::Buffer
                | StorageQual::PatchIn
                | StorageQual::PatchOut
        )
    )
}

fn parse_interface_block(p: &mut Parser<'_>, qualifiers: TypeQualifiers) -> Result<DeclId, ()> {
    let (block_name, name_span) = p.expect_ident()?;
    let lbrace = p.expect(TokenKind::LBrace)?;

    let (members, _) = p.with_depth(lbrace.span, |p| {
        parse_brace_fields(
            p,
            lbrace.span,
            "interface block must have at least one member",
        )
    })?;

    let (instance_name, instance_dims) = if p.peek_kind() == TokenKind::Ident {
        let (inst, _) = p.expect_ident()?;
        let dims = parse_array_dims(p)?;
        (Some(inst), dims)
    } else {
        (None, Vec::new())
    };

    let semi = p.expect(TokenKind::Semi)?;
    let span = qualifiers.span.merge(name_span).merge(semi.span);
    p.alloc_decl(
        DeclKind::InterfaceBlock(InterfaceBlockDecl {
            qualifiers,
            block_name,
            members,
            instance_name,
            instance_dims,
            span,
        }),
        span,
    )
}

fn parse_function_decl(
    p: &mut Parser<'_>,
    ret_qualifiers: TypeQualifiers,
    ret_ty: TypeSpecId,
    ty_span: Span,
    allow_body: bool,
) -> Result<DeclId, ()> {
    let (name, _) = p.expect_ident()?;
    p.with_type_scope(|p| {
        let params = parse_param_list(p)?;

        if let Some(semi) = p.eat(TokenKind::Semi) {
            let span = ret_qualifiers.span.merge(ty_span).merge(semi.span);
            return p.alloc_decl(
                DeclKind::FunctionProto {
                    ret_qualifiers,
                    ret_ty,
                    name,
                    params,
                },
                span,
            );
        }

        if allow_body && p.peek_kind() == TokenKind::LBrace {
            let body = parse_block_stmts(p)?;
            let end_span = p.prev_span();
            let span = ret_qualifiers.span.merge(ty_span).merge(end_span);
            return p.alloc_decl(
                DeclKind::FunctionDef {
                    ret_qualifiers,
                    ret_ty,
                    name,
                    params,
                    body,
                },
                span,
            );
        }

        let msg = if allow_body {
            "expected `;` or `{` after function parameter list"
        } else {
            "expected `;` after function prototype"
        };
        p.error(DiagCode::UnexpectedToken, p.peek().span, msg);
        Err(())
    })
}

fn parse_param_list(p: &mut Parser<'_>) -> Result<Vec<ParamDecl>, ()> {
    p.expect(TokenKind::LParen)?;
    let mut params = Vec::new();

    if p.eat_empty_paren_tail().is_some() {
        return Ok(params);
    }

    loop {
        let qualifiers = parse_qualifiers(p, true)?;
        let dir = match qualifiers.storage {
            None | Some(StorageQual::In | StorageQual::Const) => ParamDir::In,
            Some(StorageQual::Out) => ParamDir::Out,
            Some(StorageQual::InOut) => ParamDir::InOut,
            Some(_) => {
                p.error(
                    DiagCode::UnexpectedToken,
                    qualifiers.span,
                    "invalid storage qualifier on function parameter",
                );
                return Err(());
            }
        };

        let ty = parse_type_spec(p)?;
        let ty_span = p.unit().type_specs.get(ty).span;

        let (name, param_span) = if p.peek_kind() == TokenKind::Ident {
            let (ident, ident_span) = p.expect_ident()?;
            (
                Some(ident),
                qualifiers.span.merge(ty_span).merge(ident_span),
            )
        } else {
            (None, qualifiers.span.merge(ty_span))
        };

        let dims = parse_array_dims(p)?;
        let param_span = span_with_array_dims(param_span, &dims);

        params.push(ParamDecl {
            qualifiers,
            dir,
            ty,
            name,
            dims,
            span: param_span,
        });

        if p.eat(TokenKind::Comma).is_none() {
            break;
        }
    }

    p.expect(TokenKind::RParen)?;
    Ok(params)
}

fn parse_var_decl_tail(
    p: &mut Parser<'_>,
    qualifiers: TypeQualifiers,
    ty: TypeSpecId,
    ty_span: Span,
) -> Result<DeclId, ()> {
    let mut declarators = Vec::new();
    loop {
        let (name, name_span) = p.expect_ident()?;
        let dims = parse_array_dims(p)?;
        let init = if p.eat(TokenKind::Eq).is_some() {
            Some(parse_initializer(p)?)
        } else {
            None
        };

        let mut decl_span = span_with_array_dims(name_span, &dims);
        if let Some(ref init_val) = init {
            decl_span = decl_span.merge(initializer_span(p, init_val));
        }

        declarators.push(VarDeclarator {
            name,
            dims,
            init,
            span: decl_span,
        });

        if p.eat(TokenKind::Comma).is_none() {
            break;
        }
    }

    let semi = p.expect(TokenKind::Semi)?;
    let span = qualifiers.span.merge(ty_span).merge(semi.span);
    p.alloc_decl(
        DeclKind::Var {
            qualifiers,
            ty,
            declarators,
        },
        span,
    )
}

// WARN(spec-reading): rejects empty '{}' initializer lists and allows a trailing comma, GLSL 4.60 §9
fn parse_initializer_list_body(p: &mut Parser<'_>, lbrace_span: Span) -> Result<Initializer, ()> {
    if let Some(rbrace) = p.eat(TokenKind::RBrace) {
        p.error(
            DiagCode::UnexpectedToken,
            lbrace_span.merge(rbrace.span),
            "empty initializer list is not allowed",
        );
        return Err(());
    }

    let mut items = Vec::new();
    loop {
        items.push(parse_initializer(p)?);
        if p.eat(TokenKind::Comma).is_none() || p.peek_kind() == TokenKind::RBrace {
            break;
        }
    }

    let rbrace = p.expect(TokenKind::RBrace)?;
    Ok(Initializer::List(items, lbrace_span.merge(rbrace.span)))
}

fn initializer_span(p: &Parser<'_>, init: &Initializer) -> Span {
    match init {
        Initializer::Expr(expr) => p.unit().exprs.get(*expr).span,
        Initializer::List(_, span) => *span,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{
        AuxQual, Condition, ExprKind, ForInit, InterpQual, PrecisionQual, StmtKind, TypeSpecKind,
    };
    use crate::diag::DiagnosticBag;
    use crate::limits::Limits;
    use crate::parse::{empty_unit, parse_decls_ok, parse_decls_snippet, parse_stmts_snippet};
    use crate::pp::DialectPolicy;
    use crate::span::SourceMap;
    use crate::stage::{StageKind, VersionDirective};

    #[test]
    fn local_empty_declaration_is_distinct_from_constructor_expression() {
        let unit = parse_decls_ok(
            "struct S { int x; }; void main() { float; float(1.0); float x; bool S = true; S; \
             for (float; S;) break; }",
            StageKind::Fragment,
        );
        let DeclKind::FunctionDef { body, .. } = &unit.decl_arena[unit.decls[1]].kind else {
            panic!("expected function definition");
        };
        let [empty, constructor, variable, _, shadowing_value, for_loop] = body.as_slice() else {
            panic!("expected six statements");
        };
        let StmtKind::Decl(empty) = unit.stmts[*empty].kind else {
            panic!("expected empty declaration");
        };
        assert!(matches!(
            &unit.decl_arena[empty].kind,
            DeclKind::Var { declarators, .. } if declarators.is_empty()
        ));
        let StmtKind::Expr(constructor) = unit.stmts[*constructor].kind else {
            panic!("expected constructor expression");
        };
        assert!(matches!(
            unit.exprs[constructor].kind,
            ExprKind::TypeCtor { .. }
        ));
        let StmtKind::Decl(variable) = unit.stmts[*variable].kind else {
            panic!("expected variable declaration");
        };
        assert!(matches!(
            &unit.decl_arena[variable].kind,
            DeclKind::Var { declarators, .. } if declarators.len() == 1 && declarators[0].name == "x"
        ));
        let StmtKind::Expr(value) = unit.stmts[*shadowing_value].kind else {
            panic!("expected expression referring to the shadowing value");
        };
        assert!(matches!(&unit.exprs[value].kind, ExprKind::Ident(name) if name == "S"));
        let StmtKind::For {
            init: ForInit::Decl(init),
            cond: Some(Condition::Expr(cond)),
            ..
        } = unit.stmts[*for_loop].kind
        else {
            panic!("expected an empty declaration initializer and expression condition");
        };
        assert!(matches!(
            &unit.decl_arena[init].kind,
            DeclKind::Var { declarators, .. } if declarators.is_empty()
        ));
        assert!(matches!(&unit.exprs[cond].kind, ExprKind::Ident(name) if name == "S"));
    }

    #[test]
    fn comma_declarators_reset_declarator_array_dims_and_keep_type_dims() {
        let unit = parse_decls_ok(
            "float a[2], b;\n\
             float[2] c[3], d;",
            StageKind::Fragment,
        );
        assert_eq!(unit.decls.len(), 2);

        let DeclKind::Var {
            ty, declarators, ..
        } = &unit.decl_arena[unit.decls[0]].kind
        else {
            panic!("expected var decl");
        };
        assert!(unit.type_specs[*ty].dims.is_empty());
        assert_eq!(declarators.len(), 2);
        assert_eq!(declarators[0].name, "a");
        assert_eq!(declarators[0].dims.len(), 1);
        assert_eq!(declarators[1].name, "b");
        assert!(declarators[1].dims.is_empty());

        let DeclKind::Var {
            ty, declarators, ..
        } = &unit.decl_arena[unit.decls[1]].kind
        else {
            panic!("expected var decl");
        };
        assert_eq!(unit.type_specs[*ty].dims.len(), 1);
        assert_eq!(declarators[0].name, "c");
        assert_eq!(declarators[0].dims.len(), 1);
        assert_eq!(declarators[1].name, "d");
        assert!(declarators[1].dims.is_empty());
    }

    #[test]
    fn parses_nested_c_style_initializer_lists_and_trailing_commas() {
        let unit = parse_decls_ok(
            "const int a[][2] = { { 1, 2 }, { 3, 4 }, };\n\
             const int b[] = { 10, 20, };",
            StageKind::Fragment,
        );
        assert_eq!(unit.decls.len(), 2);

        let DeclKind::Var { declarators, .. } = &unit.decl_arena[unit.decls[0]].kind else {
            panic!("expected var decl");
        };
        assert_eq!(declarators[0].dims.len(), 2);
        assert!(declarators[0].dims[0].size.is_none());
        assert!(declarators[0].dims[1].size.is_some());
        let Some(Initializer::List(outer, _)) = &declarators[0].init else {
            panic!("expected outer initializer list");
        };
        assert_eq!(outer.len(), 2);
        assert!(matches!(&outer[0], Initializer::List(inner, _) if inner.len() == 2));
        assert!(matches!(&outer[1], Initializer::List(inner, _) if inner.len() == 2));

        let DeclKind::Var { declarators, .. } = &unit.decl_arena[unit.decls[1]].kind else {
            panic!("expected var decl");
        };
        let Some(Initializer::List(items, _)) = &declarators[0].init else {
            panic!("expected initializer list");
        };
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn rejects_empty_initializer_list_and_respects_parse_depth() {
        let mut diags = DiagnosticBag::new(16);
        let _ = parse_decls_snippet(
            "const int a[] = {};",
            StageKind::Fragment,
            &Limits::default(),
            &mut diags,
        );
        assert!(diags.has_errors());

        let depth = 16;
        let open = "{".repeat(depth);
        let close = "}".repeat(depth);
        let src = format!("const int a = {open}1{close};");
        let limits = Limits {
            max_parse_depth: 8,
            ..Limits::default()
        };
        let mut diags = DiagnosticBag::new(16);
        let _ = parse_decls_snippet(&src, StageKind::Fragment, &limits, &mut diags);
        assert!(diags.has_errors());
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::ParseDepthExceeded)
        );
    }

    #[test]
    fn parses_interface_blocks_with_per_member_qualifiers_and_instances() {
        let unit = parse_decls_ok(
            "in VertexData {\n\
                 flat int id;\n\
                 noperspective centroid vec2 uv, st[2];\n\
                 sample vec3 normal;\n\
             } vIn[];\n\
             out gl_PerVertex { vec4 gl_Position; };\n\
             layout(std430, binding = 0) buffer Data { uint values[]; };",
            StageKind::Geometry,
        );
        assert_eq!(unit.decls.len(), 3);

        let DeclKind::InterfaceBlock(vb) = &unit.decl_arena[unit.decls[0]].kind else {
            panic!("expected interface block");
        };
        assert_eq!(vb.qualifiers.storage, Some(StorageQual::In));
        assert_eq!(vb.block_name, "VertexData");
        assert_eq!(vb.instance_name.as_deref(), Some("vIn"));
        assert_eq!(vb.instance_dims.len(), 1);
        assert!(vb.instance_dims[0].size.is_none());
        assert_eq!(vb.members.len(), 3);
        assert_eq!(vb.members[0].qualifiers.interp, Some(InterpQual::Flat));
        assert_eq!(
            vb.members[1].qualifiers.interp,
            Some(InterpQual::NoPerspective)
        );
        assert_eq!(vb.members[1].qualifiers.aux, Some(AuxQual::Centroid));
        assert_eq!(vb.members[1].declarators.len(), 2);
        assert_eq!(vb.members[2].qualifiers.aux, Some(AuxQual::Sample));

        let DeclKind::InterfaceBlock(per_vert) = &unit.decl_arena[unit.decls[1]].kind else {
            panic!("expected gl_PerVertex block");
        };
        assert_eq!(per_vert.block_name, "gl_PerVertex");
        assert_eq!(per_vert.instance_name, None);

        let DeclKind::InterfaceBlock(ssbo) = &unit.decl_arena[unit.decls[2]].kind else {
            panic!("expected buffer block");
        };
        assert_eq!(ssbo.qualifiers.storage, Some(StorageQual::Buffer));
        assert_eq!(ssbo.members[0].declarators[0].dims.len(), 1);
    }

    #[test]
    fn parses_repeated_prototypes_param_precision_and_const_in() {
        let unit = parse_decls_ok(
            "float f(highp vec2 coord);\n\
             float f(highp vec2);\n\
             float scale(in mediump float x, lowp out float y, const in ivec2 ofs, in const int bias, readonly image2D img) { return x; }\n\
             void empty_args(void) {};;",
            StageKind::Fragment,
        );
        assert_eq!(unit.decls.len(), 6);

        assert!(matches!(
            &unit.decl_arena[unit.decls[0]].kind,
            DeclKind::FunctionProto { name, params, .. } if name == "f" && params.len() == 1
        ));
        let DeclKind::FunctionProto { params, .. } = &unit.decl_arena[unit.decls[1]].kind else {
            panic!("expected second proto");
        };
        assert_eq!(params[0].name, None);
        assert_eq!(params[0].qualifiers.precision, Some(PrecisionQual::Highp));

        let DeclKind::FunctionDef { name, params, .. } = &unit.decl_arena[unit.decls[2]].kind
        else {
            panic!("expected function def");
        };
        assert_eq!(name, "scale");
        assert_eq!(params.len(), 5);
        assert_eq!(params[0].dir, ParamDir::In);
        assert_eq!(params[0].qualifiers.precision, Some(PrecisionQual::Mediump));
        assert_eq!(params[1].dir, ParamDir::Out);
        assert_eq!(params[1].qualifiers.precision, Some(PrecisionQual::Lowp));
        for param in &params[2..4] {
            assert_eq!(param.dir, ParamDir::In);
            assert_eq!(param.qualifiers.storage, Some(StorageQual::Const));
        }
        assert!(params[4].qualifiers.memory.readonly);

        let DeclKind::FunctionDef { name, params, .. } = &unit.decl_arena[unit.decls[3]].kind
        else {
            panic!("expected empty_args def");
        };
        assert_eq!(name, "empty_args");
        assert!(params.is_empty());
        assert!(matches!(
            unit.decl_arena[unit.decls[4]].kind,
            DeclKind::Empty
        ));
        assert!(matches!(
            unit.decl_arena[unit.decls[5]].kind,
            DeclKind::Empty
        ));
    }

    #[test]
    fn rejects_const_in_on_local_declarations_in_both_orders() {
        let stage = StageKind::Fragment;
        let limits = Limits::default();
        let dialect = DialectPolicy::default();
        let source_map = SourceMap::default();
        for (source, second_qualifier) in [
            ("const in int x = 1;", Span::new(6, 8)),
            ("in const int x = 1;", Span::new(3, 8)),
        ] {
            let mut diags = DiagnosticBag::new(64);
            let tokens = crate::lex::lexer::lex_source(
                source,
                Some(stage),
                Some(&source_map),
                &dialect,
                &limits,
                &mut diags,
            );
            let unit = empty_unit(stage, VersionDirective::default(), Vec::new());
            let mut parser = Parser::new(
                source,
                &tokens.tokens,
                Some(&source_map),
                &dialect,
                &limits,
                &mut diags,
                unit,
            );
            assert!(parse_local_decl(&mut parser).is_err());
            let diag = &diags.as_slice()[0];
            assert_eq!(diag.code, DiagCode::UnexpectedToken);
            assert_eq!(diag.span, Some(second_qualifier));
            assert_eq!(diag.message, "conflicting storage qualifiers");
        }
    }

    #[test]
    fn parses_precision_defaults_and_qualifier_only_decls() {
        let unit = parse_decls_ok(
            "precision highp float;\n\
             invariant gl_Position;\n\
             invariant v1, v2;\n\
             layout(early_fragment_tests) in;\n\
             layout(local_size_x = 8, local_size_y = 8) in;",
            StageKind::Fragment,
        );
        assert_eq!(unit.decls.len(), 5);
        assert!(matches!(
            unit.decl_arena[unit.decls[0]].kind,
            DeclKind::PrecisionDefault {
                precision: PrecisionQual::Highp,
                ..
            }
        ));
        let DeclKind::QualifierOnly { qualifiers, names } = &unit.decl_arena[unit.decls[1]].kind
        else {
            panic!("expected invariant gl_Position");
        };
        assert!(qualifiers.invariant);
        assert_eq!(names, &["gl_Position"]);

        let DeclKind::QualifierOnly { names, .. } = &unit.decl_arena[unit.decls[2]].kind else {
            panic!("expected invariant list");
        };
        assert_eq!(names, &["v1", "v2"]);
    }

    #[test]
    fn disambiguates_local_decls_from_type_constructors_and_parses_condition_decls() {
        let mut diags = DiagnosticBag::new(64);
        let (stmts, unit) = parse_stmts_snippet(
            "struct S { float x; };\n\
             S s;\n\
             S(1.0);\n\
             float[2] arr;\n\
             float[2](1.0, 2.0);\n\
             while (bool ok = true) {}\n\
             for (int i = 0; i < 2; i++) {}\n\
             float local_proto(float x);",
            StageKind::Fragment,
            &[],
            &DialectPolicy::default(),
            &Limits::default(),
            &mut diags,
        );
        assert!(
            !diags.has_errors(),
            "unexpected parse errors: {:?}",
            diags.as_slice()
        );
        assert_eq!(stmts.len(), 8);
        assert!(matches!(unit.stmts[stmts[0]].kind, StmtKind::Decl(_)));
        assert!(matches!(unit.stmts[stmts[1]].kind, StmtKind::Decl(_)));
        assert!(matches!(
            unit.stmts[stmts[2]].kind,
            StmtKind::Expr(e) if matches!(unit.exprs[e].kind, ExprKind::TypeCtor { .. })
        ));
        assert!(matches!(unit.stmts[stmts[3]].kind, StmtKind::Decl(_)));
        assert!(matches!(
            unit.stmts[stmts[4]].kind,
            StmtKind::Expr(e) if matches!(unit.exprs[e].kind, ExprKind::TypeCtor { .. })
        ));
        assert!(matches!(
            unit.stmts[stmts[5]].kind,
            StmtKind::While {
                cond: Condition::Decl(_),
                ..
            }
        ));
        assert!(matches!(
            unit.stmts[stmts[6]].kind,
            StmtKind::For {
                init: ForInit::Decl(_),
                ..
            }
        ));
        assert!(matches!(
            unit.stmts[stmts[7]].kind,
            StmtKind::Decl(d) if matches!(unit.decl_arena[d].kind, DeclKind::FunctionProto { .. })
        ));

        let StmtKind::Decl(s_decl) = unit.stmts[stmts[1]].kind else {
            panic!("expected S s;");
        };
        let DeclKind::Var {
            ty, declarators, ..
        } = &unit.decl_arena[s_decl].kind
        else {
            panic!("expected var decl");
        };
        assert!(matches!(
            &unit.type_specs[*ty].kind,
            TypeSpecKind::Named(name) if name == "S"
        ));
        assert_eq!(declarators[0].name, "s");
    }

    #[test]
    fn local_decl_lookahead_stops_at_semicolon_and_respects_depth_limit() {
        for bad in [
            "float[1; x] y; int ok = 1;",
            "struct S { int a; }; S[1; x] y; int ok = 1;",
        ] {
            let mut diags = DiagnosticBag::new(64);
            let (stmts, unit) = parse_stmts_snippet(
                bad,
                StageKind::Fragment,
                &[],
                &DialectPolicy::default(),
                &Limits::default(),
                &mut diags,
            );
            assert!(diags.has_errors(), "expected error for `{bad}`");
            assert!(
                stmts.iter().any(|&id| matches!(
                    unit.stmts[id].kind,
                    StmtKind::Decl(d) if matches!(
                        &unit.decl_arena[d].kind,
                        DeclKind::Var { declarators, .. }
                            if declarators.iter().any(|v| v.name == "ok")
                    )
                )),
                "expected recovery of `int ok = 1;` after `{bad}`"
            );
        }

        let deep = format!("float[{}0{}] x;", "a[".repeat(12), "]".repeat(12));
        let tight = Limits {
            max_parse_depth: 8,
            ..Limits::default()
        };
        let mut diags = DiagnosticBag::new(16);
        let _ = parse_stmts_snippet(
            &deep,
            StageKind::Fragment,
            &[],
            &DialectPolicy::default(),
            &tight,
            &mut diags,
        );
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::ParseDepthExceeded),
            "expected ParseDepthExceeded for deep local decl, got {:?}",
            diags.as_slice()
        );

        let roomy = Limits {
            max_parse_depth: 32,
            ..Limits::default()
        };
        let mut ok_diags = DiagnosticBag::new(16);
        let (stmts, unit) = parse_stmts_snippet(
            &deep,
            StageKind::Fragment,
            &[],
            &DialectPolicy::default(),
            &roomy,
            &mut ok_diags,
        );
        assert!(!ok_diags.has_errors(), "{:?}", ok_diags.as_slice());
        assert_eq!(stmts.len(), 1);
        assert!(matches!(unit.stmts[stmts[0]].kind, StmtKind::Decl(_)));
    }
}
