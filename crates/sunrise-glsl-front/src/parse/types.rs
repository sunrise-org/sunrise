use crate::ast::{
    ArrayDim, AuxQual, FieldDeclarator, InterpQual, LayoutItem, MemoryQual, PrecisionQual,
    StorageQual, StructField, StructSpec, TypeQualifiers, TypeSpec, TypeSpecId, TypeSpecKind,
};
use crate::diag::DiagCode;
use crate::lex::{Keyword, TokenKind};
use crate::parse::Parser;
use crate::parse::expr::parse_const_expr;
use crate::span::Span;

pub(crate) fn parse_qualifiers(
    p: &mut Parser<'_>,
    function_parameter: bool,
) -> Result<TypeQualifiers, ()> {
    let mut quals = TypeQualifiers {
        span: Span::SYNTHETIC,
        ..TypeQualifiers::default()
    };
    let mut saw_const = false;
    let mut saw_in = false;
    let mut saw_patch = false;
    let mut patch_span = Span::SYNTHETIC;

    // WARN(spec-reading): allows arbitrary qualifier order across versions and preserves GLSL 4.60 layout repetition and distinct memory qualifiers, §4.12
    while is_qualifier_start(p.peek_kind()) {
        let tok = p.bump();
        let TokenKind::Keyword(kw) = tok.kind else {
            unreachable!();
        };
        let mut item_span = tok.span;
        let mut duplicate = false;
        match kw {
            Keyword::Const => {
                if saw_const {
                    p.error(
                        DiagCode::UnexpectedToken,
                        tok.span,
                        "duplicate `const` qualifier",
                    );
                    return Err(());
                }
                // WARN(spec-reading): collapses 'const in'/'in const' into StorageQual::Const only for parameters, GLSL 4.60 §6.1.1
                if quals.storage.is_some()
                    && !(function_parameter && quals.storage == Some(StorageQual::In))
                {
                    p.error(
                        DiagCode::UnexpectedToken,
                        tok.span,
                        "conflicting storage qualifiers",
                    );
                    return Err(());
                }
                saw_const = true;
                quals.storage = Some(StorageQual::Const);
            }
            Keyword::In => {
                if saw_in {
                    p.error(
                        DiagCode::UnexpectedToken,
                        tok.span,
                        "duplicate `in` qualifier",
                    );
                    return Err(());
                }
                match quals.storage {
                    None => {
                        quals.storage = Some(if saw_patch {
                            StorageQual::PatchIn
                        } else {
                            StorageQual::In
                        });
                    }
                    Some(StorageQual::Const) if function_parameter => {
                        if saw_patch {
                            quals.storage = Some(StorageQual::PatchIn);
                        }
                    }
                    Some(_) => {
                        p.error(
                            DiagCode::UnexpectedToken,
                            tok.span,
                            "conflicting storage qualifiers",
                        );
                        return Err(());
                    }
                }
                saw_patch = false;
                saw_in = true;
            }
            Keyword::Out => {
                if saw_patch {
                    saw_patch = false;
                    quals.storage = Some(StorageQual::PatchOut);
                } else if quals.storage.is_none() {
                    quals.storage = Some(StorageQual::Out);
                } else {
                    p.error(
                        DiagCode::UnexpectedToken,
                        tok.span,
                        "conflicting storage qualifiers",
                    );
                    return Err(());
                }
            }
            Keyword::Patch => {
                if saw_patch
                    || matches!(
                        quals.storage,
                        Some(StorageQual::PatchIn | StorageQual::PatchOut)
                    )
                {
                    p.error(
                        DiagCode::UnexpectedToken,
                        tok.span,
                        "duplicate `patch` qualifier",
                    );
                    return Err(());
                }
                match quals.storage {
                    None => {
                        saw_patch = true;
                        patch_span = tok.span;
                    }
                    Some(StorageQual::In) if !saw_const => {
                        quals.storage = Some(StorageQual::PatchIn);
                    }
                    Some(StorageQual::Out) => {
                        quals.storage = Some(StorageQual::PatchOut);
                    }
                    Some(_) => {
                        p.error(
                            DiagCode::UnexpectedToken,
                            tok.span,
                            "`patch` qualifier can only be combined with `in` or `out`",
                        );
                        return Err(());
                    }
                }
            }
            Keyword::InOut
            | Keyword::Uniform
            | Keyword::Buffer
            | Keyword::Shared
            | Keyword::Attribute
            | Keyword::Varying => {
                if saw_patch || quals.storage.is_some() {
                    p.error(
                        DiagCode::UnexpectedToken,
                        tok.span,
                        "conflicting storage qualifiers",
                    );
                    return Err(());
                }
                quals.storage = Some(match kw {
                    Keyword::InOut => StorageQual::InOut,
                    Keyword::Uniform => StorageQual::Uniform,
                    Keyword::Buffer => StorageQual::Buffer,
                    Keyword::Shared => StorageQual::Shared,
                    Keyword::Attribute => StorageQual::Attribute,
                    Keyword::Varying => StorageQual::Varying,
                    _ => unreachable!(),
                });
            }
            Keyword::Smooth | Keyword::Flat | Keyword::NoPerspective => {
                let interp = match kw {
                    Keyword::Smooth => InterpQual::Smooth,
                    Keyword::Flat => InterpQual::Flat,
                    Keyword::NoPerspective => InterpQual::NoPerspective,
                    _ => unreachable!(),
                };
                if quals.interp.is_some_and(|prev| prev != interp) {
                    p.error(
                        DiagCode::UnexpectedToken,
                        tok.span,
                        "conflicting interpolation qualifiers",
                    );
                    return Err(());
                }
                duplicate = quals.interp.replace(interp).is_some();
            }
            Keyword::Centroid | Keyword::Sample => {
                let aux = match kw {
                    Keyword::Centroid => AuxQual::Centroid,
                    Keyword::Sample => AuxQual::Sample,
                    _ => unreachable!(),
                };
                if quals.aux.is_some_and(|prev| prev != aux) {
                    p.error(
                        DiagCode::UnexpectedToken,
                        tok.span,
                        "conflicting auxiliary storage qualifiers",
                    );
                    return Err(());
                }
                duplicate = quals.aux.replace(aux).is_some();
            }
            Keyword::Highp | Keyword::Mediump | Keyword::Lowp => {
                let Some(prec) = precision_qual(kw) else {
                    unreachable!();
                };
                if quals.precision.is_some_and(|prev| prev != prec) {
                    p.error(
                        DiagCode::UnexpectedToken,
                        tok.span,
                        "conflicting precision qualifiers",
                    );
                    return Err(());
                }
                duplicate = quals.precision.replace(prec).is_some();
            }
            Keyword::Coherent
            | Keyword::Volatile
            | Keyword::Restrict
            | Keyword::ReadOnly
            | Keyword::WriteOnly
            | Keyword::Invariant
            | Keyword::Precise => {
                let flag = match kw {
                    Keyword::Coherent => &mut quals.memory.coherent,
                    Keyword::Volatile => &mut quals.memory.volatile,
                    Keyword::Restrict => &mut quals.memory.restrict,
                    Keyword::ReadOnly => &mut quals.memory.readonly,
                    Keyword::WriteOnly => &mut quals.memory.writeonly,
                    Keyword::Invariant => &mut quals.invariant,
                    Keyword::Precise => &mut quals.precise,
                    _ => unreachable!(),
                };
                duplicate = std::mem::replace(flag, true);
            }
            Keyword::Layout => {
                let end_span = parse_layout_qualifier_body(p, tok.span, &mut quals.layout)?;
                item_span = tok.span.merge(end_span);
            }
            _ => unreachable!(),
        }
        // WARN(spec-reading): gates identical repeats of non-repeatable qualifiers in authored desktop GLSL 460, §4.12
        if duplicate {
            let name = p.slice(tok.span);
            p.loose_declaration_syntax(tok.span, format!("duplicate GLSL qualifier {name}"))?;
        }
        quals.span = quals.span.merge(item_span);
    }

    if saw_patch {
        p.error(
            DiagCode::UnexpectedToken,
            patch_span,
            "`patch` qualifier requires `in` or `out`",
        );
        return Err(());
    }

    Ok(quals)
}

fn parse_layout_qualifier_body(
    p: &mut Parser<'_>,
    layout_span: Span,
    out: &mut Vec<LayoutItem>,
) -> Result<Span, ()> {
    p.expect(TokenKind::LParen)?;
    if let Some(rparen) = p.eat(TokenKind::RParen) {
        p.error(
            DiagCode::InvalidLayoutQualifier,
            layout_span.merge(rparen.span),
            "empty layout qualifier",
        );
        return Err(());
    }

    loop {
        let name_tok = p.peek();
        let name = match name_tok.kind {
            // WARN(spec-reading): accepts only identifiers and keyword 'shared' as layout qualifier ids, GLSL 4.60 §9
            TokenKind::Ident | TokenKind::Keyword(Keyword::Shared) => {
                p.bump();
                p.slice(name_tok.span).to_owned()
            }
            _ => {
                p.error(
                    DiagCode::InvalidLayoutQualifier,
                    name_tok.span,
                    "expected layout qualifier identifier",
                );
                return Err(());
            }
        };

        let (value, item_span) = if p.eat(TokenKind::Eq).is_some() {
            let expr = parse_const_expr(p)?;
            let expr_span = p.unit().exprs.get(expr).span;
            (Some(expr), name_tok.span.merge(expr_span))
        } else {
            (None, name_tok.span)
        };

        out.push(LayoutItem {
            name,
            value,
            span: item_span,
        });

        if p.eat(TokenKind::Comma).is_none() {
            break;
        }
    }

    let rparen = p.expect(TokenKind::RParen)?;
    Ok(rparen.span)
}

pub(crate) fn parse_type_spec(p: &mut Parser<'_>) -> Result<TypeSpecId, ()> {
    let tok = p.peek();
    let (kind, base_span) = match tok.kind {
        TokenKind::Keyword(Keyword::Struct) => {
            let spec = parse_struct_spec(p)?;
            let span = spec.span;
            (TypeSpecKind::Struct(spec), span)
        }
        // WARN(spec-reading): accepts every lexer-classified builtin type keyword regardless of GLSL #version, GLSL 4.60 §3.6
        TokenKind::Keyword(kw) if kw.is_builtin_type() => {
            p.bump();
            (TypeSpecKind::Builtin(kw), tok.span)
        }
        TokenKind::Ident if p.is_type_name(p.slice(tok.span)) => {
            let owned = p.slice(tok.span).to_owned();
            p.bump();
            (TypeSpecKind::Named(owned), tok.span)
        }
        _ => {
            let found = p.describe_token(tok);
            p.error(
                DiagCode::UnexpectedToken,
                tok.span,
                format!("expected type specifier, found {found}"),
            );
            return Err(());
        }
    };

    let dims = parse_array_dims(p)?;
    let span = span_with_array_dims(base_span, &dims);
    p.alloc_type_spec(TypeSpec { kind, dims, span })
}

fn parse_struct_spec(p: &mut Parser<'_>) -> Result<StructSpec, ()> {
    let struct_tok = p.expect(TokenKind::Keyword(Keyword::Struct))?;
    let name = if p.peek_kind() == TokenKind::Ident {
        let (ident, _) = p.expect_ident()?;
        Some(ident)
    } else {
        None
    };

    let lbrace = p.expect(TokenKind::LBrace)?;
    // WARN(spec-reading): registers struct name before parsing fields so self-referential fields reach sema, GLSL 4.60 §4.1.8
    if let Some(ref struct_name) = name {
        p.register_type_name(struct_name);
    }

    let (fields, rbrace_span) = p.with_depth(lbrace.span, |p| {
        parse_brace_fields(p, lbrace.span, "struct must have at least one field")
    })?;

    Ok(StructSpec {
        name,
        fields,
        span: struct_tok.span.merge(rbrace_span),
    })
}

pub(crate) fn parse_brace_fields(
    p: &mut Parser<'_>,
    lbrace_span: Span,
    empty_msg: &str,
) -> Result<(Vec<StructField>, Span), ()> {
    let mut fields = Vec::new();
    while p.peek_kind() != TokenKind::RBrace && !p.is_eof() {
        fields.push(parse_struct_field(p)?);
    }
    let rbrace = p.expect(TokenKind::RBrace)?;
    // WARN(spec-reading): rejects empty struct and interface block bodies at parse time, GLSL 4.60 §9
    if fields.is_empty() {
        p.error(
            DiagCode::UnexpectedToken,
            lbrace_span.merge(rbrace.span),
            empty_msg,
        );
        return Err(());
    }
    Ok((fields, rbrace.span))
}

fn parse_struct_field(p: &mut Parser<'_>) -> Result<StructField, ()> {
    let qualifiers = parse_qualifiers(p, false)?;
    let ty = parse_type_spec(p)?;
    let ty_span = p.unit().type_specs.get(ty).span;

    let mut declarators = Vec::new();
    loop {
        let (name, name_span) = p.expect_ident()?;
        let dims = parse_array_dims(p)?;
        let decl_span = span_with_array_dims(name_span, &dims);
        declarators.push(FieldDeclarator {
            name,
            dims,
            span: decl_span,
        });
        if p.eat(TokenKind::Comma).is_none() {
            break;
        }
    }

    let semi = p.expect(TokenKind::Semi)?;
    let span = qualifiers.span.merge(ty_span).merge(semi.span);
    Ok(StructField {
        qualifiers,
        ty,
        declarators,
        span,
    })
}

pub(super) fn span_with_array_dims(base: Span, dims: &[ArrayDim]) -> Span {
    dims.last().map_or(base, |last| base.merge(last.span))
}

pub(crate) fn parse_array_dims(p: &mut Parser<'_>) -> Result<Vec<ArrayDim>, ()> {
    let mut dims = Vec::new();
    while let Some(lbracket) = p.eat(TokenKind::LBracket) {
        let size = if p.peek_kind() == TokenKind::RBracket {
            None
        } else {
            Some(parse_const_expr(p)?)
        };
        let rbracket = p.expect(TokenKind::RBracket)?;
        dims.push(ArrayDim {
            size,
            span: lbracket.span.merge(rbracket.span),
        });
    }
    Ok(dims)
}

// WARN(spec-reading): omits 'subroutine' from accepted type qualifiers, rejecting subroutines at parse time, GLSL 4.60 §9
pub(crate) fn is_qualifier_start(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Keyword(
            Keyword::Const
                | Keyword::In
                | Keyword::Out
                | Keyword::InOut
                | Keyword::Uniform
                | Keyword::Buffer
                | Keyword::Shared
                | Keyword::Attribute
                | Keyword::Varying
                | Keyword::Patch
                | Keyword::Sample
                | Keyword::Centroid
                | Keyword::Flat
                | Keyword::Smooth
                | Keyword::NoPerspective
                | Keyword::Invariant
                | Keyword::Precise
                | Keyword::Layout
                | Keyword::Coherent
                | Keyword::Volatile
                | Keyword::Restrict
                | Keyword::ReadOnly
                | Keyword::WriteOnly
                | Keyword::Highp
                | Keyword::Mediump
                | Keyword::Lowp
        )
    )
}

pub(crate) fn precision_qual(kw: Keyword) -> Option<PrecisionQual> {
    match kw {
        Keyword::Highp => Some(PrecisionQual::Highp),
        Keyword::Mediump => Some(PrecisionQual::Mediump),
        Keyword::Lowp => Some(PrecisionQual::Lowp),
        _ => None,
    }
}

pub(crate) fn is_empty_qualifiers(q: &TypeQualifiers) -> bool {
    q.storage.is_none()
        && q.interp.is_none()
        && q.aux.is_none()
        && q.precision.is_none()
        && q.memory == MemoryQual::default()
        && !q.invariant
        && !q.precise
        && q.layout.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{DeclKind, ExprKind};
    use crate::diag::DiagnosticBag;
    use crate::limits::Limits;
    use crate::parse::{parse_decls_ok, parse_decls_snippet};
    use crate::stage::StageKind;

    #[test]
    fn builtin_type_keywords_and_qualifiers_partition_cleanly() {
        assert!(Keyword::Void.is_builtin_type());
        assert!(Keyword::Float.is_builtin_type());
        assert!(Keyword::DMat4x3.is_builtin_type());
        assert!(Keyword::Sampler2DArrayShadow.is_builtin_type());
        assert!(Keyword::UImage2DMSArray.is_builtin_type());
        assert!(Keyword::Texture2D.is_builtin_type());
        assert!(!Keyword::Struct.is_builtin_type());
        assert!(!Keyword::Const.is_builtin_type());
        assert!(!Keyword::Precision.is_builtin_type());
        assert!(!Keyword::If.is_builtin_type());

        let unit = parse_decls_ok(
            "void f();\n\
             float a;\n\
             dmat4x3 m;\n\
             uniform sampler2DArrayShadow s;\n\
             uniform uimage2DMSArray img;",
            StageKind::Fragment,
        );
        assert_eq!(unit.decls.len(), 5);
        for bad in ["if x;", "subroutine x;"] {
            let mut diags = DiagnosticBag::new(16);
            let _ = parse_decls_snippet(bad, StageKind::Fragment, &Limits::default(), &mut diags);
            assert!(diags.has_errors(), "expected error for `{bad}`");
        }

        assert!(is_qualifier_start(TokenKind::Keyword(Keyword::Layout)));
        assert!(is_qualifier_start(TokenKind::Keyword(Keyword::Patch)));
        assert!(is_qualifier_start(TokenKind::Keyword(Keyword::Highp)));
        assert!(is_qualifier_start(TokenKind::Keyword(Keyword::ReadOnly)));
        assert!(!is_qualifier_start(TokenKind::Keyword(Keyword::Precision)));
        assert!(!is_qualifier_start(TokenKind::Keyword(Keyword::Struct)));
    }

    #[test]
    fn parses_layout_qualifiers_with_exprs_and_shared_keyword() {
        let unit = parse_decls_ok(
            "layout(location = 1 + 2, component = 0) out vec4 color;\n\
             layout(shared, row_major) uniform Block { mat4 m; };\n\
             layout(location) out float bare;\n\
             layout(rgba16f) layout(binding = 3) uniform readonly coherent image2D img;",
            StageKind::Fragment,
        );
        assert_eq!(unit.decls.len(), 4);

        let DeclKind::Var { qualifiers, .. } = &unit.decl_arena[unit.decls[0]].kind else {
            panic!("expected var decl");
        };
        assert_eq!(qualifiers.storage, Some(StorageQual::Out));
        assert_eq!(qualifiers.layout.len(), 2);
        assert_eq!(qualifiers.layout[0].name, "location");
        let loc_expr = qualifiers.layout[0].value.expect("location expr");
        assert!(matches!(unit.exprs[loc_expr].kind, ExprKind::Binary { .. }));
        assert_eq!(qualifiers.layout[1].name, "component");
        assert!(qualifiers.layout[1].value.is_some());

        let DeclKind::InterfaceBlock(block) = &unit.decl_arena[unit.decls[1]].kind else {
            panic!("expected interface block");
        };
        assert_eq!(block.qualifiers.layout[0].name, "shared");
        assert_eq!(block.qualifiers.layout[1].name, "row_major");

        let DeclKind::Var { qualifiers, .. } = &unit.decl_arena[unit.decls[2]].kind else {
            panic!("expected var decl");
        };
        assert_eq!(qualifiers.layout[0].name, "location");
        assert!(qualifiers.layout[0].value.is_none());

        let DeclKind::Var { qualifiers, .. } = &unit.decl_arena[unit.decls[3]].kind else {
            panic!("expected var decl");
        };
        assert_eq!(qualifiers.layout.len(), 2);
        assert_eq!(qualifiers.layout[0].name, "rgba16f");
        assert_eq!(qualifiers.layout[1].name, "binding");
        assert!(qualifiers.memory.readonly);
        assert!(qualifiers.memory.coherent);
    }

    #[test]
    fn parses_anonymous_nested_and_self_referential_structs() {
        let unit = parse_decls_ok(
            "shared struct { uint sum; uint tile[64]; } lds;\n\
             struct Outer { struct Inner { float x; } a; Inner b[2]; };\n\
             struct SelfRef { SelfRef next; };",
            StageKind::Compute,
        );
        assert_eq!(unit.decls.len(), 3);

        let DeclKind::Var {
            qualifiers,
            ty,
            declarators,
        } = &unit.decl_arena[unit.decls[0]].kind
        else {
            panic!("expected var decl");
        };
        assert_eq!(qualifiers.storage, Some(StorageQual::Shared));
        assert_eq!(declarators.len(), 1);
        assert_eq!(declarators[0].name, "lds");
        let TypeSpecKind::Struct(spec) = &unit.type_specs[*ty].kind else {
            panic!("expected anonymous struct");
        };
        assert_eq!(spec.name, None);
        assert_eq!(spec.fields.len(), 2);
        assert_eq!(spec.fields[1].declarators[0].dims.len(), 1);

        let DeclKind::Var {
            ty, declarators, ..
        } = &unit.decl_arena[unit.decls[1]].kind
        else {
            panic!("expected struct decl");
        };
        assert!(declarators.is_empty());
        let TypeSpecKind::Struct(outer) = &unit.type_specs[*ty].kind else {
            panic!("expected outer struct");
        };
        assert_eq!(outer.name.as_deref(), Some("Outer"));
        assert_eq!(outer.fields.len(), 2);
        assert!(matches!(
            &unit.type_specs[outer.fields[1].ty].kind,
            TypeSpecKind::Named(name) if name == "Inner"
        ));

        let DeclKind::Var { ty, .. } = &unit.decl_arena[unit.decls[2]].kind else {
            panic!("expected self-ref struct");
        };
        let TypeSpecKind::Struct(self_ref) = &unit.type_specs[*ty].kind else {
            panic!("expected struct");
        };
        assert!(matches!(
            &unit.type_specs[self_ref.fields[0].ty].kind,
            TypeSpecKind::Named(name) if name == "SelfRef"
        ));
    }

    #[test]
    fn parses_patch_and_tessellation_qualifiers() {
        let unit = parse_decls_ok(
            "patch in vec4 tessIn;\n\
             out patch float tessOut;\n\
             layout(vertices = 3) out;",
            StageKind::TessControl,
        );
        assert_eq!(unit.decls.len(), 3);
        let DeclKind::Var { qualifiers, .. } = &unit.decl_arena[unit.decls[0]].kind else {
            panic!("expected var");
        };
        assert_eq!(qualifiers.storage, Some(StorageQual::PatchIn));
        let DeclKind::Var { qualifiers, .. } = &unit.decl_arena[unit.decls[1]].kind else {
            panic!("expected var");
        };
        assert_eq!(qualifiers.storage, Some(StorageQual::PatchOut));
        let DeclKind::QualifierOnly { qualifiers, names } = &unit.decl_arena[unit.decls[2]].kind
        else {
            panic!("expected qualifier-only decl");
        };
        assert!(names.is_empty());
        assert_eq!(qualifiers.storage, Some(StorageQual::Out));
        assert_eq!(qualifiers.layout[0].name, "vertices");
    }

    #[test]
    fn rejects_conflicting_or_empty_qualifiers() {
        for bad in [
            "layout() uniform float x;",
            "flat smooth in vec4 v;",
            "patch vec4 v;",
            "const out float x;",
            "struct Empty {};",
        ] {
            let mut diags = DiagnosticBag::new(16);
            let _ = parse_decls_snippet(bad, StageKind::Fragment, &Limits::default(), &mut diags);
            assert!(diags.has_errors(), "expected error for `{bad}`");
        }
    }
}
