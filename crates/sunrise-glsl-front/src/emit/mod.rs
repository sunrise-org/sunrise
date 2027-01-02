pub(crate) mod entry;
pub(crate) mod expr;
pub(crate) mod stmt;
pub(crate) mod types;

use std::collections::BTreeMap;

use crate::diag::{DiagCode, DiagnosticBag};
use crate::hir::LoweredProgram;
use crate::limits::Limits;
use crate::result::{CompileError, CompiledProgram, StageModule};
use crate::stage::StageKind;

pub(crate) fn emit_program(
    lowered: LoweredProgram,
    limits: &Limits,
    diags: &mut DiagnosticBag,
) -> Result<CompiledProgram, CompileError> {
    for diag in lowered.diagnostics {
        if !diags.as_slice().contains(&diag) {
            diags.push(diag);
        }
    }
    for typed_stage in lowered.stages.values() {
        for diag in &typed_stage.diagnostics {
            if !diags.as_slice().contains(diag) {
                diags.push(diag.clone());
            }
        }
    }

    if diags.has_errors() {
        return Err(CompileError {
            diagnostics: diags.as_slice().to_vec(),
        });
    }

    let mut stages: BTreeMap<StageKind, StageModule> = BTreeMap::new();
    for (&stage_kind, typed_stage) in &lowered.stages {
        let Some(entry_iface) = lowered.entries.get(&stage_kind) else {
            diags.stage_error(
                typed_stage,
                DiagCode::MissingEntryPoint,
                None,
                format!("missing entry interface for stage {stage_kind:?}"),
            );
            continue;
        };

        if let Some(stage_mod) = entry::emit_stage_module(
            typed_stage,
            entry_iface,
            lowered.capabilities,
            limits,
            diags,
        ) {
            stages.insert(stage_kind, stage_mod);
        } else if !diags.has_errors() {
            diags.stage_error(
                typed_stage,
                DiagCode::InternalError,
                None,
                format!("stage {stage_kind:?} failed to emit without recording a diagnostic"),
            );
        }
    }

    if diags.has_errors() {
        return Err(CompileError {
            diagnostics: diags.as_slice().to_vec(),
        });
    }

    Ok(CompiledProgram {
        stages,
        reflection: lowered.reflection,
        used: lowered.used,
        const_directives: lowered.const_directives,
        comment_directives: lowered.comment_directives,
        diagnostics: diags.as_slice().to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::ast::AssignOp;
    use crate::diag::{DiagCode, DiagnosticBag};
    use crate::emit::emit_program;
    use crate::hir::{
        EntryBinding, EntryIoSlot, HirExprKind, HirStmtKind, LoweredProgram, StageEntryInterface,
        TypedStage,
    };
    use crate::limits::Limits;
    use crate::result::{ProgramReflection, UsedResources};
    use crate::span::Span;
    use crate::stage::StageKind;
    use crate::sym::{BuiltinVar, ConstValue, SymbolKind};
    use crate::test_util::{
        BackendCheckOpts, add_expr_at, add_global_at, add_main_at, add_stmt_at, empty_stage,
        make_source_map, validate_compiled_program,
    };
    use crate::types::{Interpolation, Sampling, ScalarTy, VecSize};

    fn make_simple_vertex_stage() -> (TypedStage, StageEntryInterface) {
        let mut stage = empty_stage(StageKind::Vertex);
        stage.source_map = make_source_map("prog.vsh", &[(0, 64, 1, 1)]);
        let f32_ty = stage.types.scalar(ScalarTy::F32);
        let vec4_ty = stage.types.vec(ScalarTy::F32, VecSize::Four);

        let pos_sym = add_global_at(
            &mut stage,
            "gl_Position",
            vec4_ty,
            SymbolKind::Builtin(BuiltinVar::Position),
            Span::new(0, 11),
        );

        let color_out_sym = add_global_at(
            &mut stage,
            "v_color",
            vec4_ty,
            SymbolKind::StageOutput,
            Span::new(12, 19),
        );
        {
            let sym = stage.symbols.symbols.get_mut(color_out_sym);
            sym.interp = Some(Interpolation::Perspective);
            sym.sampling = Some(Sampling::Center);
        }

        let zero = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::F32(0.0)),
            f32_ty,
            Span::new(20, 23),
        );
        let one = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::F32(1.0)),
            f32_ty,
            Span::new(24, 27),
        );
        let pos_val = add_expr_at(
            &mut stage,
            HirExprKind::Compose {
                ty: vec4_ty,
                components: vec![zero, zero, zero, one],
            },
            vec4_ty,
            Span::new(20, 28),
        );
        let pos_ref = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(pos_sym),
            vec4_ty,
            Span::new(20, 28),
        );
        let set_pos = add_expr_at(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: pos_ref,
                rhs: pos_val,
            },
            vec4_ty,
            Span::new(20, 28),
        );
        let s1 = add_stmt_at(&mut stage, HirStmtKind::Expr(set_pos), Span::new(20, 28));

        let col_val = add_expr_at(
            &mut stage,
            HirExprKind::Compose {
                ty: vec4_ty,
                components: vec![one, zero, zero, one],
            },
            vec4_ty,
            Span::new(30, 38),
        );
        let col_ref = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(color_out_sym),
            vec4_ty,
            Span::new(30, 38),
        );
        let set_col = add_expr_at(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: col_ref,
                rhs: col_val,
            },
            vec4_ty,
            Span::new(30, 38),
        );
        let s2 = add_stmt_at(&mut stage, HirStmtKind::Expr(set_col), Span::new(30, 38));

        add_main_at(&mut stage, vec![s1, s2], true, Span::new(20, 40));

        let iface = StageEntryInterface {
            entry_name: "main".to_owned(),
            inputs: Vec::new(),
            outputs: vec![
                EntryIoSlot {
                    symbol: pos_sym,
                    name: "gl_Position".to_owned(),
                    ty: vec4_ty,
                    binding: EntryBinding::BuiltIn(BuiltinVar::Position),
                },
                EntryIoSlot {
                    symbol: color_out_sym,
                    name: "v_color".to_owned(),
                    ty: vec4_ty,
                    binding: EntryBinding::Location {
                        location: 0,
                        interp: Some(Interpolation::Perspective),
                        sampling: Some(Sampling::Center),
                        second_blend_source: false,
                    },
                },
            ],
            workgroup_size: [0, 0, 0],
            early_depth_test: false,
            depth_layout: None,
        };

        (stage, iface)
    }

    fn make_simple_fragment_stage() -> (TypedStage, StageEntryInterface) {
        let mut stage = empty_stage(StageKind::Fragment);
        stage.source_map = make_source_map("prog.fsh", &[(0, 64, 1, 1)]);
        let vec4_ty = stage.types.vec(ScalarTy::F32, VecSize::Four);

        let in_sym = add_global_at(
            &mut stage,
            "v_color",
            vec4_ty,
            SymbolKind::StageInput,
            Span::new(0, 7),
        );
        {
            let sym = stage.symbols.symbols.get_mut(in_sym);
            sym.interp = Some(Interpolation::Perspective);
            sym.sampling = Some(Sampling::Center);
        }
        let out_sym = add_global_at(
            &mut stage,
            "fragColor",
            vec4_ty,
            SymbolKind::StageOutput,
            Span::new(8, 17),
        );

        let in_ref = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(in_sym),
            vec4_ty,
            Span::new(20, 27),
        );
        let out_ref = add_expr_at(
            &mut stage,
            HirExprKind::Symbol(out_sym),
            vec4_ty,
            Span::new(20, 27),
        );
        let assign = add_expr_at(
            &mut stage,
            HirExprKind::Assign {
                op: AssignOp::Assign,
                lhs: out_ref,
                rhs: in_ref,
            },
            vec4_ty,
            Span::new(20, 27),
        );
        let s1 = add_stmt_at(&mut stage, HirStmtKind::Expr(assign), Span::new(20, 27));

        add_main_at(&mut stage, vec![s1], true, Span::new(20, 30));

        let iface = StageEntryInterface {
            entry_name: "main".to_owned(),
            inputs: vec![EntryIoSlot {
                symbol: in_sym,
                name: "v_color".to_owned(),
                ty: vec4_ty,
                binding: EntryBinding::Location {
                    location: 0,
                    interp: Some(Interpolation::Perspective),
                    sampling: Some(Sampling::Center),
                    second_blend_source: false,
                },
            }],
            outputs: vec![EntryIoSlot {
                symbol: out_sym,
                name: "fragColor".to_owned(),
                ty: vec4_ty,
                binding: EntryBinding::Location {
                    location: 0,
                    interp: None,
                    sampling: None,
                    second_blend_source: false,
                },
            }],
            workgroup_size: [0, 0, 0],
            early_depth_test: false,
            depth_layout: None,
        };

        (stage, iface)
    }

    fn make_lowered(items: Vec<(StageKind, TypedStage, StageEntryInterface)>) -> LoweredProgram {
        let mut stages = BTreeMap::new();
        let mut entries = BTreeMap::new();
        for (kind, stage, iface) in items {
            stages.insert(kind, stage);
            entries.insert(kind, iface);
        }
        LoweredProgram {
            stages,
            entries,
            reflection: ProgramReflection::default(),
            used: UsedResources::default(),
            const_directives: Vec::new(),
            comment_directives: Vec::new(),
            capabilities: naga::valid::Capabilities::default(),
            diagnostics: Vec::new(),
        }
    }

    #[test]
    fn emit_program_vertex_and_fragment_all_backends() {
        let (vs, vs_iface) = make_simple_vertex_stage();
        let (fs, fs_iface) = make_simple_fragment_stage();
        let lowered = make_lowered(vec![
            (StageKind::Vertex, vs, vs_iface),
            (StageKind::Fragment, fs, fs_iface),
        ]);

        let mut diags = DiagnosticBag::new(64);
        let compiled = emit_program(lowered, &Limits::default(), &mut diags)
            .expect("emit_program should succeed");
        assert!(!diags.has_errors());
        assert_eq!(compiled.stages.len(), 2);
        validate_compiled_program(&compiled, BackendCheckOpts::default());
    }

    #[test]
    fn emit_program_propagates_validation_error() {
        let (vs, mut vs_iface) = make_simple_vertex_stage();
        vs_iface.outputs.clear();
        let lowered = make_lowered(vec![(StageKind::Vertex, vs, vs_iface)]);

        let mut diags = DiagnosticBag::new(64);
        let err = emit_program(lowered, &Limits::default(), &mut diags)
            .expect_err("missing position must fail");
        assert!(diags.has_errors());
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == DiagCode::NagaValidationError)
        );
    }

    #[test]
    fn emit_program_rejects_stage_with_preexisting_error() {
        let (mut vs, vs_iface) = make_simple_vertex_stage();
        vs.diagnostics.push(crate::diag::Diagnostic::new(
            crate::diag::Severity::Error,
            DiagCode::InternalError,
            Some(StageKind::Vertex),
            Some(&vs.source_map),
            Some(Span::new(4, 8)),
            "preexisting stage error",
        ));
        let lowered = make_lowered(vec![(StageKind::Vertex, vs, vs_iface)]);

        let mut diags = DiagnosticBag::new(64);
        let err = emit_program(lowered, &Limits::default(), &mut diags)
            .expect_err("stage error must fail program");
        assert!(diags.has_errors());
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.message.contains("preexisting stage error") && d.file == "prog.vsh")
        );
    }

    #[test]
    fn emit_program_fails_on_emit_error_in_main() {
        let (mut vs, vs_iface) = make_simple_vertex_stage();
        let vec4_ty = vs.types.vec(ScalarTy::F32, VecSize::Four);
        let bad_call = add_expr_at(
            &mut vs,
            HirExprKind::Call {
                target: crate::hir::CallTarget::Builtin(crate::sym::BuiltinFn::TextureLod),
                args: Vec::new(),
            },
            vec4_ty,
            Span::new(15, 25),
        );
        let bad_stmt = add_stmt_at(&mut vs, HirStmtKind::Expr(bad_call), Span::new(15, 25));
        let entry_id = vs.entry.expect("vertex entry");
        vs.functions.get_mut(entry_id).body.insert(0, bad_stmt);

        let lowered = make_lowered(vec![(StageKind::Vertex, vs, vs_iface)]);

        let mut diags = DiagnosticBag::new(64);
        let err = emit_program(lowered, &Limits::default(), &mut diags)
            .expect_err("emit error in main must fail");
        assert!(diags.has_errors());
        let d = err
            .diagnostics
            .iter()
            .find(|d| d.message.contains("TextureLod"))
            .expect("expected TextureLod emit error");
        assert_eq!(d.code, DiagCode::InternalError);
        assert_eq!(d.file, "prog.vsh");
        assert_eq!(d.line, 1);
        assert_eq!(d.column, 16);
    }
}
