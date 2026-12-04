use crate::ast::{Condition, ForInit, StmtId, StmtKind};
use crate::diag::DiagCode;
use crate::lex::{Keyword, TokenKind};
use crate::parse::{Parser, decl, expr};

pub(crate) fn parse_stmt(p: &mut Parser<'_>) -> Result<StmtId, ()> {
    let span = p.peek().span;
    p.with_depth(span, parse_stmt_inner)
}

pub(crate) fn parse_block_stmts(p: &mut Parser<'_>) -> Result<Vec<StmtId>, ()> {
    let span = p.peek().span;
    p.with_depth(span, parse_block_stmts_no_depth)
}

pub(crate) fn parse_stmt_list(p: &mut Parser<'_>, stop_at_rbrace: bool) -> Vec<StmtId> {
    let mut stmts = Vec::new();
    while !p.is_eof() && (!stop_at_rbrace || p.peek_kind() != TokenKind::RBrace) {
        if p.node_limit_exceeded() {
            break;
        }
        let start_pos = p.pos();
        match parse_stmt(p) {
            Ok(id) => stmts.push(id),
            Err(()) => {
                if !stop_at_rbrace {
                    p.reset_recovery_state();
                }
                if p.node_limit_exceeded() {
                    break;
                }
                p.synchronize_stmt();
            }
        }
        // Guarantee forward progress if recovery stops on the offending token.
        if p.pos() == start_pos
            && !p.is_eof()
            && (!stop_at_rbrace || p.peek_kind() != TokenKind::RBrace)
        {
            p.bump();
        }
    }
    stmts
}

fn parse_block_stmts_no_depth(p: &mut Parser<'_>) -> Result<Vec<StmtId>, ()> {
    p.expect(TokenKind::LBrace)?;
    p.with_type_scope(|p| {
        let stmts = parse_stmt_list(p, true);
        if p.node_limit_exceeded() {
            return Err(());
        }
        p.expect(TokenKind::RBrace)?;
        Ok(stmts)
    })
}

fn parse_stmt_inner(p: &mut Parser<'_>) -> Result<StmtId, ()> {
    match p.peek_kind() {
        TokenKind::Semi => {
            let semi = p.bump();
            p.alloc_stmt(StmtKind::Empty, semi.span)
        }
        TokenKind::LBrace => {
            let start = p.peek().span;
            let stmts = parse_block_stmts_no_depth(p)?;
            let end = p.prev_span();
            p.alloc_stmt(StmtKind::Block(stmts), start.merge(end))
        }
        TokenKind::Keyword(Keyword::If) => parse_if_stmt(p),
        TokenKind::Keyword(Keyword::Switch) => parse_switch_stmt(p),
        TokenKind::Keyword(Keyword::Case) => parse_case_stmt(p),
        TokenKind::Keyword(Keyword::Default) => parse_default_stmt(p),
        TokenKind::Keyword(Keyword::While) => parse_while_stmt(p),
        TokenKind::Keyword(Keyword::Do) => parse_do_while_stmt(p),
        TokenKind::Keyword(Keyword::For) => parse_for_stmt(p),
        TokenKind::Keyword(Keyword::Break) => {
            let start = p.bump().span;
            let semi = p.expect(TokenKind::Semi)?;
            p.alloc_stmt(StmtKind::Break, start.merge(semi.span))
        }
        TokenKind::Keyword(Keyword::Continue) => {
            let start = p.bump().span;
            let semi = p.expect(TokenKind::Semi)?;
            p.alloc_stmt(StmtKind::Continue, start.merge(semi.span))
        }
        TokenKind::Keyword(Keyword::Discard) => {
            let start = p.bump().span;
            let semi = p.expect(TokenKind::Semi)?;
            p.alloc_stmt(StmtKind::Discard, start.merge(semi.span))
        }
        TokenKind::Keyword(Keyword::Return) => {
            let start = p.bump().span;
            let value = if p.peek_kind() == TokenKind::Semi {
                None
            } else {
                Some(expr::parse_expr(p)?)
            };
            let semi = p.expect(TokenKind::Semi)?;
            p.alloc_stmt(StmtKind::Return(value), start.merge(semi.span))
        }
        TokenKind::Keyword(Keyword::Else) => {
            let span = p.peek().span;
            p.error(
                DiagCode::UnexpectedToken,
                span,
                "unexpected `else` without matching `if`",
            );
            Err(())
        }
        TokenKind::RBrace => {
            let span = p.peek().span;
            p.error(
                DiagCode::UnexpectedToken,
                span,
                "unexpected `}` while parsing statement",
            );
            Err(())
        }
        TokenKind::Eof => {
            let span = p.peek().span;
            p.error(
                DiagCode::UnexpectedToken,
                span,
                "unexpected end of input while parsing statement",
            );
            Err(())
        }
        _ => {
            if decl::looks_like_local_decl(p, true) {
                let decl_id = decl::parse_local_decl(p)?;
                let span = p.unit().decl_arena.get(decl_id).span;
                p.alloc_stmt(StmtKind::Decl(decl_id), span)
            } else {
                let start = p.peek().span;
                let expr_id = expr::parse_expr(p)?;
                let semi = p.expect(TokenKind::Semi)?;
                p.alloc_stmt(StmtKind::Expr(expr_id), start.merge(semi.span))
            }
        }
    }
}

fn parse_condition(p: &mut Parser<'_>) -> Result<Condition, ()> {
    if decl::looks_like_local_decl(p, false) {
        let decl_id = decl::parse_condition_decl(p)?;
        Ok(Condition::Decl(decl_id))
    } else {
        let expr_id = expr::parse_expr(p)?;
        Ok(Condition::Expr(expr_id))
    }
}

fn parse_if_stmt(p: &mut Parser<'_>) -> Result<StmtId, ()> {
    let start = p.bump().span;
    p.expect(TokenKind::LParen)?;
    // WARN(spec-reading): 'if' condition only accepts an expression (no condition declaration, unlike 'while'/'for'), GLSL 4.60 §9
    let cond = expr::parse_expr(p)?;
    p.expect(TokenKind::RParen)?;
    let then_branch = p.with_type_scope(parse_stmt)?;
    let else_branch = if p.eat(TokenKind::Keyword(Keyword::Else)).is_some() {
        Some(p.with_type_scope(parse_stmt)?)
    } else {
        None
    };
    let end = p.prev_span();
    p.alloc_stmt(
        StmtKind::If {
            cond,
            then_branch,
            else_branch,
        },
        start.merge(end),
    )
}

fn parse_switch_stmt(p: &mut Parser<'_>) -> Result<StmtId, ()> {
    let start = p.bump().span;
    p.expect(TokenKind::LParen)?;
    let selector = expr::parse_expr(p)?;
    p.expect(TokenKind::RParen)?;
    let body = parse_block_stmts_no_depth(p)?;
    let end = p.prev_span();
    p.alloc_stmt(StmtKind::Switch { selector, body }, start.merge(end))
}

fn parse_case_stmt(p: &mut Parser<'_>) -> Result<StmtId, ()> {
    let start = p.bump().span;
    // WARN(spec-reading): parses 'case' label with full parse_expr and defers constant-integer check to sema, GLSL 4.60 §9
    let value = expr::parse_expr(p)?;
    let colon = p.expect(TokenKind::Colon)?;
    p.alloc_stmt(StmtKind::Case(value), start.merge(colon.span))
}

fn parse_default_stmt(p: &mut Parser<'_>) -> Result<StmtId, ()> {
    let start = p.bump().span;
    let colon = p.expect(TokenKind::Colon)?;
    p.alloc_stmt(StmtKind::Default, start.merge(colon.span))
}

fn parse_while_stmt(p: &mut Parser<'_>) -> Result<StmtId, ()> {
    let start = p.bump().span;
    p.with_type_scope(|p| {
        p.expect(TokenKind::LParen)?;
        let cond = parse_condition(p)?;
        p.expect(TokenKind::RParen)?;
        let body = parse_stmt(p)?;
        let end = p.prev_span();
        p.alloc_stmt(StmtKind::While { cond, body }, start.merge(end))
    })
}

fn parse_do_while_stmt(p: &mut Parser<'_>) -> Result<StmtId, ()> {
    let start = p.bump().span;
    // WARN(spec-reading): the type scope of a 'do' body ends before the condition even without braces, GLSL 4.60 §§4.2.2, 6.3
    let body = p.with_type_scope(parse_stmt)?;
    p.expect(TokenKind::Keyword(Keyword::While))?;
    p.expect(TokenKind::LParen)?;
    // Keep names introduced by lenient inline constructors confined to the condition.
    let cond = p.with_type_scope(expr::parse_expr)?;
    p.expect(TokenKind::RParen)?;
    let semi = p.expect(TokenKind::Semi)?;
    p.alloc_stmt(StmtKind::DoWhile { body, cond }, start.merge(semi.span))
}

fn parse_for_stmt(p: &mut Parser<'_>) -> Result<StmtId, ()> {
    let start = p.bump().span;
    p.with_type_scope(|p| {
        p.expect(TokenKind::LParen)?;
        let init = if p.eat(TokenKind::Semi).is_some() {
            ForInit::Empty
        } else if decl::looks_like_local_decl(p, true) {
            ForInit::Decl(decl::parse_local_decl(p)?)
        } else {
            let expr_id = expr::parse_expr(p)?;
            p.expect(TokenKind::Semi)?;
            ForInit::Expr(expr_id)
        };
        let cond = if p.peek_kind() == TokenKind::Semi {
            None
        } else {
            Some(parse_condition(p)?)
        };
        p.expect(TokenKind::Semi)?;
        let step = if p.peek_kind() == TokenKind::RParen {
            None
        } else {
            Some(expr::parse_expr(p)?)
        };
        p.expect(TokenKind::RParen)?;
        let body = parse_stmt(p)?;
        let end = p.prev_span();
        p.alloc_stmt(
            StmtKind::For {
                init,
                cond,
                step,
                body,
            },
            start.merge(end),
        )
    })
}

#[cfg(test)]
mod tests {
    use crate::ast::{Condition, DeclKind, ExprKind, ForInit, StmtId, StmtKind, TranslationUnit};
    use crate::diag::{DiagCode, DiagnosticBag};
    use crate::limits::Limits;
    use crate::parse::{parse_decls_snippet, parse_stmts_snippet};
    use crate::pp::DialectPolicy;
    use crate::stage::StageKind;

    fn parse_stmts(src: &str) -> (Vec<StmtId>, TranslationUnit, DiagnosticBag) {
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let (stmts, unit) = parse_stmts_snippet(
            src,
            StageKind::Fragment,
            &[],
            &DialectPolicy::default(),
            &limits,
            &mut diags,
        );
        (stmts, unit, diags)
    }

    fn parse_decls(src: &str) -> (TranslationUnit, DiagnosticBag) {
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);
        let unit = parse_decls_snippet(src, StageKind::Fragment, &limits, &mut diags);
        (unit, diags)
    }

    #[test]
    fn unbraced_if_else_and_dangling_else() {
        let (stmts, unit, diags) = parse_stmts("if (a) if (b) x = 1; else x = 2;");
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_eq!(stmts.len(), 1);
        let StmtKind::If {
            then_branch,
            else_branch,
            ..
        } = &unit.stmts[stmts[0]].kind
        else {
            panic!("expected outer if");
        };
        assert!(else_branch.is_none());
        let StmtKind::If {
            then_branch: inner_then,
            else_branch: inner_else,
            ..
        } = &unit.stmts[*then_branch].kind
        else {
            panic!("expected inner if");
        };
        assert!(matches!(unit.stmts[*inner_then].kind, StmtKind::Expr(_)));
        let Some(inner_else) = inner_else else {
            panic!("expected inner else");
        };
        assert!(matches!(unit.stmts[*inner_else].kind, StmtKind::Expr(_)));
    }

    #[test]
    fn unbraced_else_if_chain_and_empty_branch() {
        let (stmts, unit, diags) = parse_stmts("if (a) ; else if (b) x = 1; else x = 2;");
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_eq!(stmts.len(), 1);
        let StmtKind::If {
            then_branch,
            else_branch,
            ..
        } = &unit.stmts[stmts[0]].kind
        else {
            panic!("expected if");
        };
        assert!(matches!(unit.stmts[*then_branch].kind, StmtKind::Empty));
        let Some(else_id) = else_branch else {
            panic!("expected else if");
        };
        let StmtKind::If {
            then_branch: mid_then,
            else_branch: mid_else,
            ..
        } = &unit.stmts[*else_id].kind
        else {
            panic!("expected nested if");
        };
        assert!(matches!(unit.stmts[*mid_then].kind, StmtKind::Expr(_)));
        let Some(tail_else) = mid_else else {
            panic!("expected trailing else");
        };
        assert!(matches!(unit.stmts[*tail_else].kind, StmtKind::Expr(_)));
    }

    #[test]
    fn unbraced_while_do_for_loops() {
        let src = "\
            while (a) x = 1;\
            do int y = 1; while (y < 3);\
            for (int i = 0; i < 10; i++) sum += i;\
            for (; ; ) break;\
            for (i = 0; i < 4; ) continue;\
        ";
        let (stmts, unit, diags) = parse_stmts(src);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_eq!(stmts.len(), 5);

        let StmtKind::While { cond, body } = &unit.stmts[stmts[0]].kind else {
            panic!("expected while");
        };
        assert!(matches!(cond, Condition::Expr(_)));
        assert!(matches!(unit.stmts[*body].kind, StmtKind::Expr(_)));

        let StmtKind::DoWhile { body, cond } = &unit.stmts[stmts[1]].kind else {
            panic!("expected do-while");
        };
        assert!(matches!(unit.stmts[*body].kind, StmtKind::Decl(_)));
        assert!(matches!(unit.exprs[*cond].kind, ExprKind::Binary { .. }));

        let StmtKind::For {
            init,
            cond,
            step,
            body,
        } = &unit.stmts[stmts[2]].kind
        else {
            panic!("expected for");
        };
        assert!(matches!(init, ForInit::Decl(_)));
        assert!(matches!(cond, Some(Condition::Expr(_))));
        assert!(step.is_some());
        assert!(matches!(unit.stmts[*body].kind, StmtKind::Expr(_)));

        let StmtKind::For {
            init,
            cond,
            step,
            body,
        } = &unit.stmts[stmts[3]].kind
        else {
            panic!("expected empty for");
        };
        assert!(matches!(init, ForInit::Empty));
        assert!(cond.is_none());
        assert!(step.is_none());
        assert!(matches!(unit.stmts[*body].kind, StmtKind::Break));

        let StmtKind::For {
            init,
            cond,
            step,
            body,
        } = &unit.stmts[stmts[4]].kind
        else {
            panic!("expected expr-init for");
        };
        assert!(matches!(init, ForInit::Expr(_)));
        assert!(matches!(cond, Some(Condition::Expr(_))));
        assert!(step.is_none());
        assert!(matches!(unit.stmts[*body].kind, StmtKind::Continue));
    }

    #[test]
    fn condition_declarations_in_while_and_for() {
        let src = "\
            while (bool b = f()) { x = 1; }\
            for (int i = 0; bool ok = i < 4; i++) ;\
            while (bool(x)) ;\
        ";
        let (stmts, unit, diags) = parse_stmts(src);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_eq!(stmts.len(), 3);

        let StmtKind::While {
            cond: Condition::Decl(decl_id),
            body,
        } = &unit.stmts[stmts[0]].kind
        else {
            panic!("expected while with condition decl");
        };
        let DeclKind::Var { declarators, .. } = &unit.decl_arena[*decl_id].kind else {
            panic!("expected var decl in while condition");
        };
        assert_eq!(declarators.len(), 1);
        assert_eq!(declarators[0].name, "b");
        assert!(matches!(unit.stmts[*body].kind, StmtKind::Block(_)));

        let StmtKind::For {
            init: ForInit::Decl(_),
            cond: Some(Condition::Decl(for_cond_decl)),
            step: Some(_),
            body,
        } = &unit.stmts[stmts[1]].kind
        else {
            panic!("expected for with condition decl");
        };
        let DeclKind::Var { declarators, .. } = &unit.decl_arena[*for_cond_decl].kind else {
            panic!("expected var decl in for condition");
        };
        assert_eq!(declarators.len(), 1);
        assert_eq!(declarators[0].name, "ok");
        assert!(matches!(unit.stmts[*body].kind, StmtKind::Empty));

        let StmtKind::While { cond, .. } = &unit.stmts[stmts[2]].kind else {
            panic!("expected while with type ctor expr");
        };
        assert!(matches!(cond, Condition::Expr(_)));
    }

    #[test]
    fn switch_case_default_and_ternary_label() {
        let src = "\
            switch (x) {\
                case -1:\
                case 0: { break; }\
                case a ? 1 : 2: return 4;\
                default: discard;\
            }\
            switch (y) {}\
        ";
        let (stmts, unit, diags) = parse_stmts(src);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_eq!(stmts.len(), 2);

        let StmtKind::Switch { body, .. } = &unit.stmts[stmts[0]].kind else {
            panic!("expected switch");
        };
        assert_eq!(body.len(), 7);
        assert!(matches!(unit.stmts[body[0]].kind, StmtKind::Case(_)));
        assert!(matches!(unit.stmts[body[1]].kind, StmtKind::Case(_)));
        assert!(matches!(unit.stmts[body[2]].kind, StmtKind::Block(_)));
        let StmtKind::Case(ternary_expr) = &unit.stmts[body[3]].kind else {
            panic!("expected ternary case");
        };
        assert!(matches!(
            unit.exprs[*ternary_expr].kind,
            ExprKind::Ternary { .. }
        ));
        assert!(matches!(
            unit.stmts[body[4]].kind,
            StmtKind::Return(Some(_))
        ));
        assert!(matches!(unit.stmts[body[5]].kind, StmtKind::Default));
        assert!(matches!(unit.stmts[body[6]].kind, StmtKind::Discard));

        let StmtKind::Switch { body, .. } = &unit.stmts[stmts[1]].kind else {
            panic!("expected empty switch");
        };
        assert!(body.is_empty());
    }

    #[test]
    fn nested_discard_and_return() {
        let src = "\
            if (a) {\
                for (int i = 0; i < 4; i++) {\
                    if (i == 1) discard;\
                    if (i == 2) return;\
                }\
            } else {\
                return vec4(1.0);\
            }\
        ";
        let (stmts, unit, diags) = parse_stmts(src);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_eq!(stmts.len(), 1);
        let StmtKind::If {
            then_branch,
            else_branch,
            ..
        } = &unit.stmts[stmts[0]].kind
        else {
            panic!("expected if");
        };
        let StmtKind::Block(then_stmts) = &unit.stmts[*then_branch].kind else {
            panic!("expected then block");
        };
        let StmtKind::For { body, .. } = &unit.stmts[then_stmts[0]].kind else {
            panic!("expected for");
        };
        let StmtKind::Block(loop_stmts) = &unit.stmts[*body].kind else {
            panic!("expected loop block");
        };
        let StmtKind::If {
            then_branch: discard_id,
            ..
        } = &unit.stmts[loop_stmts[0]].kind
        else {
            panic!("expected inner if");
        };
        assert!(matches!(unit.stmts[*discard_id].kind, StmtKind::Discard));
        let StmtKind::If {
            then_branch: ret_void_id,
            ..
        } = &unit.stmts[loop_stmts[1]].kind
        else {
            panic!("expected second inner if");
        };
        assert!(matches!(
            unit.stmts[*ret_void_id].kind,
            StmtKind::Return(None)
        ));
        let Some(else_id) = else_branch else {
            panic!("expected else block");
        };
        let StmtKind::Block(else_stmts) = &unit.stmts[*else_id].kind else {
            panic!("expected else block");
        };
        assert!(matches!(
            unit.stmts[else_stmts[0]].kind,
            StmtKind::Return(Some(_))
        ));
    }

    #[test]
    fn decl_vs_expr_disambiguation() {
        let src = "\
            struct T { int a; };\
            void main() {\
                T x;\
                T(x);\
                float y;\
                float(y);\
                float[2] arr;\
                float[2](1.0, 2.0);\
            }\
        ";
        let (unit, diags) = parse_decls(src);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        let body = unit
            .decls
            .iter()
            .find_map(|&id| match &unit.decl_arena[id].kind {
                DeclKind::FunctionDef { name, body, .. } if name == "main" => Some(body),
                _ => None,
            })
            .expect("main function");
        assert_eq!(body.len(), 6);
        assert!(matches!(unit.stmts[body[0]].kind, StmtKind::Decl(_)));
        let StmtKind::Expr(t_ctor) = &unit.stmts[body[1]].kind else {
            panic!("expected T(x) to parse as expr");
        };
        assert!(matches!(
            unit.exprs[*t_ctor].kind,
            ExprKind::TypeCtor { .. } | ExprKind::Call { .. }
        ));
        assert!(matches!(unit.stmts[body[2]].kind, StmtKind::Decl(_)));
        assert!(matches!(unit.stmts[body[3]].kind, StmtKind::Expr(_)));
        assert!(matches!(unit.stmts[body[4]].kind, StmtKind::Decl(_)));
        assert!(matches!(unit.stmts[body[5]].kind, StmtKind::Expr(_)));
    }

    #[test]
    fn do_while_condition_uses_outer_callable_or_type() {
        let (unit, diags) = parse_decls(
            "bool T(int x) { return x != 0; }\n\
             struct Outer { bool stop; };\n\
             void main() {\n\
                 do struct T { int a; } v; while (T(0));\n\
                 do struct Outer { int a; } v; while (Outer(false).stop);\n\
             }",
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        let DeclKind::FunctionDef { body, .. } = &unit.decl_arena[unit.decls[2]].kind else {
            panic!("expected main function");
        };
        let StmtKind::DoWhile { cond, .. } = unit.stmts[body[0]].kind else {
            panic!("expected do/while");
        };
        assert!(matches!(&unit.exprs[cond].kind, ExprKind::Call { callee, .. } if callee == "T"));

        let StmtKind::DoWhile { cond, .. } = unit.stmts[body[1]].kind else {
            panic!("expected do/while");
        };
        let ExprKind::Field { base, .. } = &unit.exprs[cond].kind else {
            panic!("expected field access on outer constructor");
        };
        let ExprKind::TypeCtor { ty, .. } = &unit.exprs[*base].kind else {
            panic!("expected outer type constructor");
        };
        assert!(matches!(
            &unit.type_specs[*ty].kind,
            crate::ast::TypeSpecKind::Named(name) if name == "Outer"
        ));
    }

    #[test]
    fn type_scope_isolation_in_blocks_and_do_while() {
        let src = "\
            { struct Local { int a; }; Local x; }\
            Local(1);\
            do struct D { int a; } d; while (D(1).a > 0);\
            do ; while (struct Guard { bool again; }(false).again);\
            Guard(false);\
        ";
        let (stmts, unit, diags) = parse_stmts(src);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_eq!(stmts.len(), 5);
        let StmtKind::Block(inner) = &unit.stmts[stmts[0]].kind else {
            panic!("expected block");
        };
        assert_eq!(inner.len(), 2);
        assert!(matches!(unit.stmts[inner[0]].kind, StmtKind::Decl(_)));
        assert!(matches!(unit.stmts[inner[1]].kind, StmtKind::Decl(_)));
        assert!(matches!(unit.stmts[stmts[1]].kind, StmtKind::Expr(_)));
        assert!(matches!(
            unit.stmts[stmts[2]].kind,
            StmtKind::DoWhile { .. }
        ));
        let StmtKind::Expr(call) = unit.stmts[stmts[4]].kind else {
            panic!("expected expression after the loop");
        };
        assert!(
            matches!(&unit.exprs[call].kind, ExprKind::Call { callee, .. } if callee == "Guard")
        );
    }

    #[test]
    fn deep_nested_blocks_hit_parse_depth_on_small_stack() {
        let handle = std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(|| {
                let src = format!("{}{}", "{".repeat(200), "}".repeat(200));
                let limits = Limits::default();
                let mut diags = DiagnosticBag::new(limits.max_diagnostics);
                let _ = parse_stmts_snippet(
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
                        .any(|d| d.code == DiagCode::ParseDepthExceeded),
                    "{:?}",
                    diags.as_slice()
                );
            })
            .expect("spawn small-stack thread");
        handle.join().expect("thread finished cleanly");
    }

    #[test]
    fn error_recovery_in_block_never_hangs() {
        let (stmts, unit, diags) = parse_stmts("{ if ( ) ; int ok = 1; }");
        assert!(diags.has_errors());
        assert_eq!(stmts.len(), 1);
        let StmtKind::Block(inner) = &unit.stmts[stmts[0]].kind else {
            panic!("expected block");
        };
        assert!(
            inner
                .iter()
                .any(|&id| matches!(unit.stmts[id].kind, StmtKind::Decl(_)))
        );

        let (_, _, stray_diags) = parse_stmts("{ else ; }");
        assert!(stray_diags.has_errors());

        let (_, _, eof_diags) = parse_stmts("{ return");
        assert!(eof_diags.has_errors());
    }

    #[test]
    fn malformed_statements_report_unexpected_token() {
        for src in [
            "if (bool b = f()) ;",
            "do x = 1; while (a)",
            "switch (x) x = 1;",
            "switch (x) { case 1; }",
            "switch (x) { default; }",
        ] {
            let (_, _, diags) = parse_stmts(src);
            assert!(
                diags
                    .as_slice()
                    .iter()
                    .any(|d| d.code == DiagCode::UnexpectedToken),
                "expected UnexpectedToken for `{src}`, got {:?}",
                diags.as_slice()
            );
        }
    }
}
