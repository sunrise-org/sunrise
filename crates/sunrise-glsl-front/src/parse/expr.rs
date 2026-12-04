use crate::ast::{
    AssignOp, BinaryOp, ExprId, ExprKind, TypeSpec, TypeSpecId, TypeSpecKind, UnaryOp,
};
use crate::diag::DiagCode;
use crate::lex::{Keyword, TokenKind};
use crate::parse::{Parser, types};
use crate::span::Span;

pub(crate) fn parse_expr(p: &mut Parser<'_>) -> Result<ExprId, ()> {
    let first = parse_assignment_expr(p)?;
    if p.peek_kind() != TokenKind::Comma {
        return Ok(first);
    }
    let mut items = vec![first];
    while p.eat(TokenKind::Comma).is_some() {
        let next = parse_assignment_expr(p)?;
        items.push(next);
    }
    let start = expr_span(p, first);
    let end = items.last().map_or(start, |&id| expr_span(p, id));
    p.alloc_expr(ExprKind::Sequence(items), start.merge(end))
}

pub(crate) fn parse_assignment_expr(p: &mut Parser<'_>) -> Result<ExprId, ()> {
    let lhs = parse_conditional_expr(p)?;
    let Some(op) = assign_op(p.peek_kind()) else {
        return Ok(lhs);
    };
    let op_tok = p.bump();
    let rhs = p.with_depth(op_tok.span, parse_assignment_expr)?;
    let span = expr_span(p, lhs).merge(expr_span(p, rhs));
    p.alloc_expr(ExprKind::Assign { op, lhs, rhs }, span)
}

pub(crate) fn parse_const_expr(p: &mut Parser<'_>) -> Result<ExprId, ()> {
    parse_conditional_expr(p)
}

fn parse_conditional_expr(p: &mut Parser<'_>) -> Result<ExprId, ()> {
    let cond = parse_binary_expr(p, 1)?;
    let Some(q_tok) = p.eat(TokenKind::Question) else {
        return Ok(cond);
    };
    let then_expr = p.with_depth(q_tok.span, parse_expr)?;
    let colon_tok = p.expect(TokenKind::Colon)?;
    // WARN(spec-reading): allows assignment_expression in the false branch of '?:', GLSL 4.60 §9
    let else_expr = p.with_depth(colon_tok.span, parse_assignment_expr)?;
    let span = expr_span(p, cond).merge(expr_span(p, else_expr));
    p.alloc_expr(
        ExprKind::Ternary {
            cond,
            then_expr,
            else_expr,
        },
        span,
    )
}

fn parse_binary_expr(p: &mut Parser<'_>, min_bp: u8) -> Result<ExprId, ()> {
    let mut lhs = parse_unary_expr(p)?;
    while let Some((op, l_bp, r_bp)) = infix_op(p.peek_kind()) {
        if l_bp < min_bp {
            break;
        }
        let op_tok = p.bump();
        let rhs = p.with_depth(op_tok.span, |p| parse_binary_expr(p, r_bp))?;
        let span = expr_span(p, lhs).merge(expr_span(p, rhs));
        lhs = p.alloc_expr(ExprKind::Binary { op, lhs, rhs }, span)?;
    }
    Ok(lhs)
}

fn parse_unary_expr(p: &mut Parser<'_>) -> Result<ExprId, ()> {
    let Some(op) = prefix_unary_op(p.peek_kind()) else {
        return parse_postfix_expr(p);
    };
    let op_tok = p.bump();
    let operand = p.with_depth(op_tok.span, parse_unary_expr)?;
    let span = op_tok.span.merge(expr_span(p, operand));
    p.alloc_expr(ExprKind::Unary { op, operand }, span)
}

fn parse_postfix_expr(p: &mut Parser<'_>) -> Result<ExprId, ()> {
    let mut base = parse_primary_expr(p)?;
    loop {
        match p.peek_kind() {
            TokenKind::LBracket => {
                let lbracket = p.bump();
                let index = p.with_depth(lbracket.span, parse_expr)?;
                let rbracket = p.expect(TokenKind::RBracket)?;
                let span = expr_span(p, base).merge(rbracket.span);
                base = p.alloc_expr(ExprKind::Index { base, index }, span)?;
            }
            TokenKind::Dot => {
                p.bump();
                let (field, field_span) = p.expect_ident()?;
                if p.peek_kind() == TokenKind::LParen {
                    let (args, rparen_span) = parse_arg_list(p)?;
                    let span = expr_span(p, base).merge(rparen_span);
                    base = p.alloc_expr(
                        ExprKind::MethodCall {
                            receiver: base,
                            method: field,
                            args,
                        },
                        span,
                    )?;
                } else {
                    let span = expr_span(p, base).merge(field_span);
                    base = p.alloc_expr(ExprKind::Field { base, field }, span)?;
                }
            }
            TokenKind::PlusPlus | TokenKind::MinusMinus => {
                let tok = p.bump();
                let op = if tok.kind == TokenKind::PlusPlus {
                    UnaryOp::PostInc
                } else {
                    UnaryOp::PostDec
                };
                let span = expr_span(p, base).merge(tok.span);
                base = p.alloc_expr(ExprKind::Unary { op, operand: base }, span)?;
            }
            _ => break,
        }
    }
    Ok(base)
}

fn parse_primary_expr(p: &mut Parser<'_>) -> Result<ExprId, ()> {
    match p.peek_kind() {
        TokenKind::BoolLit(val) => {
            let tok = p.bump();
            p.alloc_expr(ExprKind::BoolLit(val), tok.span)
        }
        TokenKind::IntLit {
            value, unsigned, ..
        } => {
            let tok = p.bump();
            let kind = if unsigned {
                ExprKind::UintLit(value)
            } else {
                // WARN(spec-reading): wraps unsuffixed 32-bit integer literals via 'value as i32' bit pattern, GLSL 4.60 §4.1.3
                ExprKind::IntLit(value as i32)
            };
            p.alloc_expr(kind, tok.span)
        }
        TokenKind::FloatLit { value, is_double } => {
            let tok = p.bump();
            let kind = if is_double {
                ExprKind::DoubleLit(value)
            } else {
                ExprKind::FloatLit(value as f32)
            };
            p.alloc_expr(kind, tok.span)
        }
        TokenKind::LParen => {
            let lparen = p.bump();
            let inner = p.with_depth(lparen.span, parse_expr)?;
            let rparen = p.expect(TokenKind::RParen)?;
            p.unit_mut().exprs[inner].span = lparen.span.merge(rparen.span);
            Ok(inner)
        }
        TokenKind::Ident => parse_ident_primary(p),
        // WARN(spec-reading): inline struct constructors use the authored GLSL 460 declaration policy, and void is never a constructor, §§5.4, 9
        TokenKind::Keyword(kw)
            if kw != Keyword::Void && (kw.is_builtin_type() || kw == Keyword::Struct) =>
        {
            let start_span = p.peek().span;
            let ty = p.with_depth(start_span, types::parse_type_spec)?;
            let expr = parse_constructor_args(p, ty, start_span)?;
            if kw == Keyword::Struct {
                p.loose_declaration_syntax(
                    start_span,
                    "define the structure before constructing it",
                )?;
            }
            Ok(expr)
        }
        _ => {
            let tok = p.peek();
            let found = p.describe_token(tok);
            p.error(
                DiagCode::UnexpectedToken,
                tok.span,
                format!("expected expression, found {found}"),
            );
            Err(())
        }
    }
}

fn parse_ident_primary(p: &mut Parser<'_>) -> Result<ExprId, ()> {
    match p.peek_kind_at(1) {
        TokenKind::LParen => {
            let name_tok = p.bump();
            let name = p.slice(name_tok.span).to_owned();
            if p.is_type_name(&name) {
                let ty = p.alloc_type_spec(TypeSpec {
                    kind: TypeSpecKind::Named(name),
                    dims: Vec::new(),
                    span: name_tok.span,
                })?;
                parse_constructor_args(p, ty, name_tok.span)
            } else {
                let (args, rparen_span) = parse_arg_list(p)?;
                p.alloc_expr(
                    ExprKind::Call { callee: name, args },
                    name_tok.span.merge(rparen_span),
                )
            }
        }
        // WARN(spec-reading): parses 'Ident[...](...)' as array TypeCtor even when Ident is not registered in type_scopes, GLSL 4.60 §9
        TokenKind::LBracket
            if p.skip_balanced_brackets(1)
                .is_some_and(|off| p.peek_kind_at(off) == TokenKind::LParen) =>
        {
            let name_tok = p.bump();
            let name = p.slice(name_tok.span).to_owned();
            let dims = p.with_depth(name_tok.span, types::parse_array_dims)?;
            let span = types::span_with_array_dims(name_tok.span, &dims);
            let ty = p.alloc_type_spec(TypeSpec {
                kind: TypeSpecKind::Named(name),
                dims,
                span,
            })?;
            parse_constructor_args(p, ty, name_tok.span)
        }
        _ => {
            let tok = p.bump();
            let name = p.slice(tok.span).to_owned();
            p.alloc_expr(ExprKind::Ident(name), tok.span)
        }
    }
}

fn parse_constructor_args(p: &mut Parser<'_>, ty: TypeSpecId, start: Span) -> Result<ExprId, ()> {
    let (args, rparen_span) = parse_arg_list(p)?;
    p.alloc_expr(ExprKind::TypeCtor { ty, args }, start.merge(rparen_span))
}

fn parse_arg_list(p: &mut Parser<'_>) -> Result<(Vec<ExprId>, Span), ()> {
    let lparen = p.expect(TokenKind::LParen)?;
    if let Some(rparen_span) = p.eat_empty_paren_tail() {
        return Ok((Vec::new(), rparen_span));
    }
    let args = p.with_depth(lparen.span, |p| {
        let mut args = Vec::new();
        loop {
            args.push(parse_assignment_expr(p)?);
            if p.eat(TokenKind::Comma).is_none() {
                break;
            }
        }
        Ok(args)
    })?;
    let rparen = p.expect(TokenKind::RParen)?;
    Ok((args, rparen.span))
}

fn expr_span(p: &Parser<'_>, id: ExprId) -> Span {
    p.unit().exprs[id].span
}

fn prefix_unary_op(kind: TokenKind) -> Option<UnaryOp> {
    match kind {
        TokenKind::Plus => Some(UnaryOp::Plus),
        TokenKind::Minus => Some(UnaryOp::Neg),
        TokenKind::Bang => Some(UnaryOp::Not),
        TokenKind::Tilde => Some(UnaryOp::BitNot),
        TokenKind::PlusPlus => Some(UnaryOp::PreInc),
        TokenKind::MinusMinus => Some(UnaryOp::PreDec),
        _ => None,
    }
}

fn infix_op(kind: TokenKind) -> Option<(BinaryOp, u8, u8)> {
    match kind {
        TokenKind::PipePipe => Some((BinaryOp::LogOr, 1, 2)),
        TokenKind::CaretCaret => Some((BinaryOp::LogXor, 3, 4)),
        TokenKind::AmpAmp => Some((BinaryOp::LogAnd, 5, 6)),
        TokenKind::Pipe => Some((BinaryOp::BitOr, 7, 8)),
        TokenKind::Caret => Some((BinaryOp::BitXor, 9, 10)),
        TokenKind::Amp => Some((BinaryOp::BitAnd, 11, 12)),
        TokenKind::EqEq => Some((BinaryOp::Eq, 13, 14)),
        TokenKind::BangEq => Some((BinaryOp::Ne, 13, 14)),
        TokenKind::Lt => Some((BinaryOp::Lt, 15, 16)),
        TokenKind::Gt => Some((BinaryOp::Gt, 15, 16)),
        TokenKind::Le => Some((BinaryOp::Le, 15, 16)),
        TokenKind::Ge => Some((BinaryOp::Ge, 15, 16)),
        TokenKind::Shl => Some((BinaryOp::Shl, 17, 18)),
        TokenKind::Shr => Some((BinaryOp::Shr, 17, 18)),
        TokenKind::Plus => Some((BinaryOp::Add, 19, 20)),
        TokenKind::Minus => Some((BinaryOp::Sub, 19, 20)),
        TokenKind::Star => Some((BinaryOp::Mul, 21, 22)),
        TokenKind::Slash => Some((BinaryOp::Div, 21, 22)),
        TokenKind::Percent => Some((BinaryOp::Mod, 21, 22)),
        _ => None,
    }
}

fn assign_op(kind: TokenKind) -> Option<AssignOp> {
    match kind {
        TokenKind::Eq => Some(AssignOp::Assign),
        TokenKind::PlusEq => Some(AssignOp::AddAssign),
        TokenKind::MinusEq => Some(AssignOp::SubAssign),
        TokenKind::StarEq => Some(AssignOp::MulAssign),
        TokenKind::SlashEq => Some(AssignOp::DivAssign),
        TokenKind::PercentEq => Some(AssignOp::ModAssign),
        TokenKind::ShlEq => Some(AssignOp::ShlAssign),
        TokenKind::ShrEq => Some(AssignOp::ShrAssign),
        TokenKind::AmpEq => Some(AssignOp::BitAndAssign),
        TokenKind::CaretEq => Some(AssignOp::BitXorAssign),
        TokenKind::PipeEq => Some(AssignOp::BitOrAssign),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use crate::ast::{
        AssignOp, BinaryOp, DeclKind, ExprId, ExprKind, Initializer, TranslationUnit, TypeSpecKind,
        UnaryOp,
    };
    use crate::diag::{DiagCode, DiagnosticBag};
    use crate::lex::Keyword;
    use crate::limits::Limits;
    use crate::parse::{parse_decls_snippet, parse_expr_snippet};
    use crate::pp::DialectPolicy;
    use crate::stage::StageKind;

    fn parse_ok(src: &str) -> (ExprId, TranslationUnit) {
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let (expr, unit) = parse_expr_snippet(
            src,
            StageKind::Fragment,
            &[],
            &DialectPolicy::default(),
            &limits,
            &mut diags,
        );
        assert!(
            !diags.has_errors(),
            "unexpected diagnostics for `{src}`: {:?}",
            diags.as_slice()
        );
        let id = expr.unwrap_or_else(|| panic!("expected expression for `{src}`"));
        (id, unit)
    }

    fn parse_err(src: &str, limits: &Limits) -> DiagnosticBag {
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let _ = parse_expr_snippet(
            src,
            StageKind::Fragment,
            &[],
            &DialectPolicy::default(),
            limits,
            &mut diags,
        );
        assert!(diags.has_errors(), "expected error for `{src}`");
        diags
    }

    fn dump(unit: &TranslationUnit, id: ExprId) -> String {
        match &unit.exprs[id].kind {
            ExprKind::BoolLit(b) => b.to_string(),
            ExprKind::IntLit(v) => format!("{v}i"),
            ExprKind::UintLit(v) => format!("{v}u"),
            ExprKind::FloatLit(v) => format!("{v}f"),
            ExprKind::DoubleLit(v) => format!("{v}d"),
            ExprKind::Ident(s) => s.clone(),
            ExprKind::Unary { op, operand } => {
                let s = dump(unit, *operand);
                match op {
                    UnaryOp::Plus => format!("(+{s})"),
                    UnaryOp::Neg => format!("(-{s})"),
                    UnaryOp::Not => format!("(!{s})"),
                    UnaryOp::BitNot => format!("(~{s})"),
                    UnaryOp::PreInc => format!("(++{s})"),
                    UnaryOp::PreDec => format!("(--{s})"),
                    UnaryOp::PostInc => format!("({s}++)"),
                    UnaryOp::PostDec => format!("({s}--)"),
                }
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let sym = match op {
                    BinaryOp::Add => "+",
                    BinaryOp::Sub => "-",
                    BinaryOp::Mul => "*",
                    BinaryOp::Div => "/",
                    BinaryOp::Mod => "%",
                    BinaryOp::Shl => "<<",
                    BinaryOp::Shr => ">>",
                    BinaryOp::Lt => "<",
                    BinaryOp::Gt => ">",
                    BinaryOp::Le => "<=",
                    BinaryOp::Ge => ">=",
                    BinaryOp::Eq => "==",
                    BinaryOp::Ne => "!=",
                    BinaryOp::BitAnd => "&",
                    BinaryOp::BitXor => "^",
                    BinaryOp::BitOr => "|",
                    BinaryOp::LogAnd => "&&",
                    BinaryOp::LogXor => "^^",
                    BinaryOp::LogOr => "||",
                };
                format!("({} {sym} {})", dump(unit, *lhs), dump(unit, *rhs))
            }
            ExprKind::Assign { op, lhs, rhs } => {
                let sym = match op {
                    AssignOp::Assign => "=",
                    AssignOp::AddAssign => "+=",
                    AssignOp::SubAssign => "-=",
                    AssignOp::MulAssign => "*=",
                    AssignOp::DivAssign => "/=",
                    AssignOp::ModAssign => "%=",
                    AssignOp::ShlAssign => "<<=",
                    AssignOp::ShrAssign => ">>=",
                    AssignOp::BitAndAssign => "&=",
                    AssignOp::BitXorAssign => "^=",
                    AssignOp::BitOrAssign => "|=",
                };
                format!("({} {sym} {})", dump(unit, *lhs), dump(unit, *rhs))
            }
            ExprKind::Ternary {
                cond,
                then_expr,
                else_expr,
            } => format!(
                "({} ? {} : {})",
                dump(unit, *cond),
                dump(unit, *then_expr),
                dump(unit, *else_expr)
            ),
            ExprKind::Call { callee, args } => {
                let joined = args
                    .iter()
                    .map(|&a| dump(unit, a))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("call:{callee}({joined})")
            }
            ExprKind::TypeCtor { ty, args } => {
                let spec = &unit.type_specs[*ty];
                let base = match &spec.kind {
                    TypeSpecKind::Builtin(kw) => format!("{kw:?}"),
                    TypeSpecKind::Named(name) => name.clone(),
                    TypeSpecKind::Struct(_) => "struct".to_owned(),
                };
                let dims = spec
                    .dims
                    .iter()
                    .map(|d| match d.size {
                        Some(sz) => format!("[{}]", dump(unit, sz)),
                        None => "[]".to_owned(),
                    })
                    .collect::<String>();
                let joined = args
                    .iter()
                    .map(|&a| dump(unit, a))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("ctor:{base}{dims}({joined})")
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => {
                let joined = args
                    .iter()
                    .map(|&a| dump(unit, a))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{}.{method}({joined})", dump(unit, *receiver))
            }
            ExprKind::Index { base, index } => {
                format!("{}[{}]", dump(unit, *base), dump(unit, *index))
            }
            ExprKind::Field { base, field } => format!("{}.{field}", dump(unit, *base)),
            ExprKind::Sequence(items) => {
                let joined = items
                    .iter()
                    .map(|&e| dump(unit, e))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("seq({joined})")
            }
        }
    }

    #[test]
    fn literals_and_identifiers() {
        let (id, unit) = parse_ok("true");
        assert_eq!(unit.exprs[id].kind, ExprKind::BoolLit(true));

        let (id, unit) = parse_ok("false");
        assert_eq!(unit.exprs[id].kind, ExprKind::BoolLit(false));

        let (id, unit) = parse_ok("42");
        assert_eq!(unit.exprs[id].kind, ExprKind::IntLit(42));

        let (id, unit) = parse_ok("42u");
        assert_eq!(unit.exprs[id].kind, ExprKind::UintLit(42));

        let (id, unit) = parse_ok("4294967295");
        assert_eq!(unit.exprs[id].kind, ExprKind::IntLit(-1));

        let (id, unit) = parse_ok("1.5");
        assert_eq!(unit.exprs[id].kind, ExprKind::FloatLit(1.5));

        let (id, unit) = parse_ok("2.5lf");
        assert_eq!(unit.exprs[id].kind, ExprKind::DoubleLit(2.5));

        let (id, unit) = parse_ok("foo_1");
        assert_eq!(unit.exprs[id].kind, ExprKind::Ident("foo_1".to_owned()));
    }

    #[test]
    fn full_operator_precedence_and_associativity() {
        let (id, unit) = parse_ok("a + b * c - d / e % f");
        assert_eq!(dump(&unit, id), "((a + (b * c)) - ((d / e) % f))");

        let (id, unit) = parse_ok("a || b ^^ c && d | e ^ f & g == h < i << j + k * l");
        assert_eq!(
            dump(&unit, id),
            "(a || (b ^^ (c && (d | (e ^ (f & (g == (h < (i << (j + (k * l)))))))))))"
        );

        let (id, unit) = parse_ok("a - b - c");
        assert_eq!(dump(&unit, id), "((a - b) - c)");

        let (id, unit) = parse_ok("a << b >> c");
        assert_eq!(dump(&unit, id), "((a << b) >> c)");

        let (id, unit) = parse_ok("a <= b != c >= d");
        assert_eq!(dump(&unit, id), "((a <= b) != (c >= d))");
    }

    #[test]
    fn unary_and_postfix_precedence() {
        let (id, unit) = parse_ok("-v.x");
        assert_eq!(dump(&unit, id), "(-v.x)");

        let (id, unit) = parse_ok("!a[0]");
        assert_eq!(dump(&unit, id), "(!a[0i])");

        let (id, unit) = parse_ok("-x++");
        assert_eq!(dump(&unit, id), "(-(x++))");

        let (id, unit) = parse_ok("++a.x");
        assert_eq!(dump(&unit, id), "(++a.x)");

        let (id, unit) = parse_ok("~-!+x");
        assert_eq!(dump(&unit, id), "(~(-(!(+x))))");

        let (id, unit) = parse_ok("(-1.0).xy");
        assert_eq!(dump(&unit, id), "(-1f).xy");

        let (id, unit) = parse_ok("a-- + --b");
        assert_eq!(dump(&unit, id), "((a--) + (--b))");
    }

    #[test]
    fn ternary_precedence_and_associativity() {
        let (id, unit) = parse_ok("a ? b : c ? d : e");
        assert_eq!(dump(&unit, id), "(a ? b : (c ? d : e))");

        let (id, unit) = parse_ok("a ? b ? c : d : e");
        assert_eq!(dump(&unit, id), "(a ? (b ? c : d) : e)");

        let (id, unit) = parse_ok("a ? b, c : d");
        assert_eq!(dump(&unit, id), "(a ? seq(b, c) : d)");

        let (id, unit) = parse_ok("a ? b : c, d");
        assert_eq!(dump(&unit, id), "seq((a ? b : c), d)");

        let (id, unit) = parse_ok("a || b ? c : d = e");
        assert_eq!(dump(&unit, id), "((a || b) ? c : (d = e))");

        let (id, unit) = parse_ok("a = b ? c : d");
        assert_eq!(dump(&unit, id), "(a = (b ? c : d))");
    }

    #[test]
    fn comma_sequences_and_assignment_chains() {
        let (id, unit) = parse_ok("a, b, c");
        assert_eq!(dump(&unit, id), "seq(a, b, c)");

        let (id, unit) = parse_ok("a = b = c");
        assert_eq!(dump(&unit, id), "(a = (b = c))");

        let (id, unit) = parse_ok("a += b -= c *= d /= e %= f");
        assert_eq!(dump(&unit, id), "(a += (b -= (c *= (d /= (e %= f)))))");

        let (id, unit) = parse_ok("a <<= b >>= c &= d ^= e |= f");
        assert_eq!(dump(&unit, id), "(a <<= (b >>= (c &= (d ^= (e |= f)))))");

        let (id, unit) = parse_ok("a = 1, b = 2");
        assert_eq!(dump(&unit, id), "seq((a = 1i), (b = 2i))");
    }

    #[test]
    fn type_and_array_constructors() {
        let (id, unit) = parse_ok("vec3(1.0, 2.0, 3.0)");
        assert_eq!(dump(&unit, id), "ctor:Vec3(1f, 2f, 3f)");

        let (id, unit) = parse_ok("float[3](1.0, 2.0, 3.0)");
        assert_eq!(dump(&unit, id), "ctor:Float[3i](1f, 2f, 3f)");

        let (id, unit) = parse_ok("vec2[](a, vec2(1, 2))");
        assert_eq!(dump(&unit, id), "ctor:Vec2[](a, ctor:Vec2(1i, 2i))");

        let (id, unit) = parse_ok("float[2][3](float[3](1, 2, 3), float[3](4, 5, 6))");
        assert_eq!(
            dump(&unit, id),
            "ctor:Float[2i][3i](ctor:Float[3i](1i, 2i, 3i), ctor:Float[3i](4i, 5i, 6i))"
        );

        let (id, unit) = parse_ok("float[](x, 1.0)[0]");
        assert_eq!(dump(&unit, id), "ctor:Float[](x, 1f)[0i]");

        let (id, unit) = parse_ok("MyStruct[2](a, b)");
        assert_eq!(dump(&unit, id), "ctor:MyStruct[2i](a, b)");

        let (id, unit) = parse_ok("MyStruct[](a)");
        assert_eq!(dump(&unit, id), "ctor:MyStruct[](a)");
    }

    #[test]
    fn registered_struct_constructor_becomes_type_ctor() {
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let unit = parse_decls_snippet(
            "struct Pair { int a; float b; }; Pair p = Pair(1, 2.0);",
            StageKind::Fragment,
            &limits,
            &mut diags,
        );
        assert!(
            !diags.has_errors(),
            "unexpected diags: {:?}",
            diags.as_slice()
        );
        let var_decl = unit
            .decls
            .iter()
            .find_map(|&d| match &unit.decl_arena[d].kind {
                DeclKind::Var { declarators, .. } if !declarators.is_empty() => Some(declarators),
                _ => None,
            })
            .expect("expected variable declaration");
        let Some(Initializer::Expr(init_id)) = var_decl[0].init.as_ref() else {
            panic!("expected expression initializer");
        };
        assert_eq!(dump(&unit, *init_id), "ctor:Pair(1i, 2f)");
    }

    #[test]
    fn function_calls_method_calls_and_swizzles() {
        let (id, unit) = parse_ok("foo()");
        assert_eq!(dump(&unit, id), "call:foo()");

        let (id, unit) = parse_ok("foo(void)");
        assert_eq!(dump(&unit, id), "call:foo()");

        let (id, unit) = parse_ok("bar((1, 2), a = 3)");
        assert_eq!(dump(&unit, id), "call:bar(seq(1i, 2i), (a = 3i))");

        let (id, unit) = parse_ok("arr.length()");
        assert_eq!(dump(&unit, id), "arr.length()");

        let (id, unit) = parse_ok("pl.data.length() / 2");
        assert_eq!(dump(&unit, id), "(pl.data.length() / 2i)");

        let (id, unit) = parse_ok("float[3](1, 2, 3).length()");
        assert_eq!(dump(&unit, id), "ctor:Float[3i](1i, 2i, 3i).length()");

        let (id, unit) = parse_ok("x.xxx");
        assert_eq!(dump(&unit, id), "x.xxx");

        let (id, unit) = parse_ok("1.0.xy");
        assert_eq!(dump(&unit, id), "1f.xy");

        let (id, unit) = parse_ok("m[i].xy");
        assert_eq!(dump(&unit, id), "m[i].xy");

        let (id, unit) = parse_ok("v.zy = a");
        assert_eq!(dump(&unit, id), "(v.zy = a)");
    }

    #[test]
    fn index_expressions_and_const_expr_stop_before_comma() {
        let (id, unit) = parse_ok("a[i, j]");
        assert_eq!(dump(&unit, id), "a[seq(i, j)]");

        let (id, unit) = parse_ok("a[b[0]][1]");
        assert_eq!(dump(&unit, id), "a[b[0i]][1i]");

        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let unit = parse_decls_snippet(
            "float a[1 + 2], b;",
            StageKind::Fragment,
            &limits,
            &mut diags,
        );
        assert!(
            !diags.has_errors(),
            "unexpected diags: {:?}",
            diags.as_slice()
        );
        let DeclKind::Var {
            ty, declarators, ..
        } = &unit.decl_arena[unit.decls[0]].kind
        else {
            panic!("expected var decl");
        };
        assert_eq!(
            unit.type_specs[*ty].kind,
            TypeSpecKind::Builtin(Keyword::Float)
        );
        assert_eq!(declarators.len(), 2);
        let dim_expr = declarators[0].dims[0].size.expect("expected array size");
        assert_eq!(dump(&unit, dim_expr), "(1i + 2i)");
    }

    #[test]
    fn depth_limit_rejects_deep_nesting() {
        let limits = Limits {
            max_parse_depth: 16,
            ..Limits::default()
        };

        let assert_depth_err = |src: &str| {
            let diags = parse_err(src, &limits);
            assert!(
                diags
                    .as_slice()
                    .iter()
                    .any(|d| d.code == DiagCode::ParseDepthExceeded),
                "expected ParseDepthExceeded for `{src}`, got {:?}",
                diags.as_slice()
            );
        };

        // Parentheses
        assert_depth_err(&format!("{}1{}", "(".repeat(24), ")".repeat(24)));

        // Prefix unary chains (separate `-`, `--`, and `!` tokens)
        assert_depth_err(&format!("{}x", "- ".repeat(24)));
        assert_depth_err(&format!("{}x", "--".repeat(24)));
        assert_depth_err(&format!("{}x", "!".repeat(24)));

        // Ternary chains (both else-branch and then-branch nesting)
        assert_depth_err(&format!("{}c", "a ? b : ".repeat(24)));
        assert_depth_err(&format!("{}b{}", "a ? ".repeat(24), " : c".repeat(24)));

        // Right-associative assignment chains
        assert_depth_err(&format!("{}0", "a = ".repeat(24)));

        // Nested function calls and method calls
        assert_depth_err(&format!("{}x{}", "f(".repeat(24), ")".repeat(24)));
        assert_depth_err(&format!("{}x{}", "a.m(".repeat(24), ")".repeat(24)));

        // Nested type constructors and array-constructor dimensions
        assert_depth_err(&format!("{}0{}", "vec2(".repeat(24), ")".repeat(24)));
        assert_depth_err(&format!("{}1{}", "float[".repeat(24), "](0)".repeat(24)));
        assert_depth_err(&format!("{}1{}", "S[".repeat(24), "](0)".repeat(24)));

        // Nested postfix indexing
        assert_depth_err(&format!("{}0{}", "a[".repeat(24), "]".repeat(24)));
    }

    #[test]
    fn array_ctor_lookahead_cap_never_silently_succeeds() {
        let deep = format!("S[{}0{}](x)", "a[".repeat(130), "]".repeat(130));

        let default_limits = Limits::default();
        let diags = parse_err(&deep, &default_limits);
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::ParseDepthExceeded),
            "expected ParseDepthExceeded at default depth, got {:?}",
            diags.as_slice()
        );

        let raised_limits = Limits {
            max_parse_depth: 256,
            ..Limits::default()
        };
        let mut ok_diags = DiagnosticBag::new(raised_limits.max_diagnostics);
        let (expr, unit) = parse_expr_snippet(
            &deep,
            StageKind::Fragment,
            &[],
            &DialectPolicy::default(),
            &raised_limits,
            &mut ok_diags,
        );
        assert!(
            !ok_diags.has_errors(),
            "depth 130 should parse when max_parse_depth is 256: {:?}",
            ok_diags.as_slice()
        );
        let expr_id = expr.expect("parsed array constructor");
        assert!(matches!(
            unit.exprs[expr_id].kind,
            ExprKind::TypeCtor { .. }
        ));

        let deeper = format!("S[{}0{}](x)", "a[".repeat(260), "]".repeat(260));
        let diags = parse_err(&deeper, &raised_limits);
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::ParseDepthExceeded),
            "expected ParseDepthExceeded above raised limit, got {:?}",
            diags.as_slice()
        );

        let diags = parse_err("S[1; x](1)", &default_limits);
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::UnexpectedToken),
            "expected UnexpectedToken on unbalanced `[` before `;`, got {:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn iterative_chains_do_not_trip_depth_limit() {
        let limits = Limits {
            max_parse_depth: 16,
            ..Limits::default()
        };

        for src in [
            format!("a{}", ".x".repeat(40)),
            format!("a{}", "[0]".repeat(40)),
            format!("1{}", " + 1".repeat(40)),
            format!("a{}", ", a".repeat(40)),
        ] {
            let mut diags = DiagnosticBag::new(limits.max_diagnostics);
            let (expr, _) = parse_expr_snippet(
                &src,
                StageKind::Fragment,
                &[],
                &DialectPolicy::default(),
                &limits,
                &mut diags,
            );
            assert!(
                expr.is_some() && !diags.has_errors(),
                "iterative chain should not trip depth limit: {:?}",
                diags.as_slice()
            );
        }
    }

    #[test]
    fn invalid_expressions_report_errors() {
        let limits = Limits::default();
        for bad in ["", "void", "f(a,)", "a ? b", "(a + b", "a[0", "a.", "1 +"] {
            let diags = parse_err(bad, &limits);
            assert!(
                diags
                    .as_slice()
                    .iter()
                    .any(|d| d.code == DiagCode::UnexpectedToken),
                "expected UnexpectedToken for `{bad}`, got {:?}",
                diags.as_slice()
            );
        }
        let void_diags = parse_err("void", &limits);
        assert_eq!(
            void_diags.as_slice()[0].message,
            "expected expression, found `void`"
        );
        let semi_diags = parse_err(";", &limits);
        assert_eq!(
            semi_diags.as_slice()[0].message,
            "expected expression, found `;`"
        );
        let eof_diags = parse_err("", &limits);
        assert_eq!(
            eof_diags.as_slice()[0].message,
            "expected expression, found end of file"
        );
    }
}
