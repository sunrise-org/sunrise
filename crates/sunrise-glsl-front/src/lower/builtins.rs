use std::collections::BTreeMap;

use crate::ast::{BinaryOp, ParamDir, UnaryOp};
use crate::diag::{DiagCode, Diagnostic, DiagnosticBag};
use crate::env::Environment;
use crate::hir::{
    CallTarget, Coercion, HirExprId, HirExprKind, HirFuncId, HirStmtId, HirStmtKind, TypedProgram,
    TypedStage,
};
use crate::hir_walk::{
    HirWalkError, ReachableRoots, clone_expr_in_stage, expr_has_side_effects,
    resolve_reachable_func_ids, walk_exprs_postorder_mut_with_depth,
};
use crate::limits::Limits;
use crate::lower::hir_build::{HelperFnBody, HirBuilder, SubgroupLaneMask, prepare_image_atomic};
use crate::result::ProgramReflection;
use crate::sema::expr::TypeCheckError;
use crate::span::Span;
use crate::stage::StageKind;
use crate::sym::{BuiltinClass, BuiltinFn, BuiltinVar, SymbolId, SymbolKind};
use crate::types::{ImageFormat, ScalarTy, StorageAccess, Type, TypeId, VecSize};

const MAX_WALK_DEPTH: usize = 512;
const MAX_EFFECT_CHECK_DEPTH: usize = 32;
const PASS_NAME: &str = "built-in lowering";

pub(crate) fn lower_builtins(
    program: &mut TypedProgram,
    _env: &Environment,
    diags: &mut DiagnosticBag,
) -> BTreeMap<StageKind, BuiltinLowerCache> {
    program
        .stages
        .iter_mut()
        .map(|(&kind, stage)| (kind, lower_stage_builtins(stage, diags)))
        .collect()
}

#[derive(Default)]
pub(crate) struct BuiltinLowerCache {
    inv_helpers: BTreeMap<(ScalarTy, VecSize), HirFuncId>,
    outer_helpers: BTreeMap<(ScalarTy, VecSize, VecSize), HirFuncId>,
    mod_helpers: BTreeMap<(ScalarTy, Option<VecSize>), HirFuncId>,
    mat_comp_helpers: BTreeMap<(ScalarTy, VecSize, VecSize), HirFuncId>,
    mid3_helpers: BTreeMap<TypeId, HirFuncId>,
    ballot_prefix_helpers: BTreeMap<bool, HirFuncId>,
    f32_to_f16_helpers: BTreeMap<(), HirFuncId>,
    pack_half_helpers: BTreeMap<(), HirFuncId>,
    f16_to_f32_helpers: BTreeMap<(), HirFuncId>,
    unpack_half_helpers: BTreeMap<(), HirFuncId>,
}

#[derive(Clone, Copy)]
pub(crate) enum BuiltinCallSite {
    Shader,
    Host {
        ftransform_inputs: Option<(SymbolId, SymbolId)>,
    },
}

struct BuiltinLowerState<'a> {
    diags: &'a mut DiagnosticBag,
    cache: &'a mut BuiltinLowerCache,
}

fn lower_stage_builtins(stage: &mut TypedStage, diags: &mut DiagnosticBag) -> BuiltinLowerCache {
    let mut cache = BuiltinLowerCache::default();
    let func_ids = match resolve_reachable_func_ids(stage, ReachableRoots::FlaggedOrEntry, true) {
        Ok(ids) => ids,
        Err(err) => {
            err.report_for_stage(stage, Some(PASS_NAME), None, diags);
            return cache;
        }
    };
    let mut stmts: Vec<HirStmtId> = Vec::new();
    for id in func_ids {
        stmts.extend(stage.functions.get(id).body.iter().copied());
    }
    let global_init_exprs: Vec<HirExprId> = stage.global_inits.iter().map(|&(_, e)| e).collect();

    if let Err(err) = walk_exprs_postorder_mut_with_depth(
        stage,
        &stmts,
        &global_init_exprs,
        true,
        Some(MAX_WALK_DEPTH),
        &mut |stage, id| {
            cache.rewrite_call(stage, id, BuiltinCallSite::Shader, diags);
            Ok(())
        },
    ) {
        err.report_for_stage(stage, Some(PASS_NAME), None, diags);
    }
    cache
}

impl BuiltinLowerCache {
    pub(crate) fn rewrite_call(
        &mut self,
        stage: &mut TypedStage,
        expr: HirExprId,
        site: BuiltinCallSite,
        diags: &mut DiagnosticBag,
    ) {
        let node = stage.exprs.get(expr);
        if let HirExprKind::Call {
            target: CallTarget::Builtin(builtin),
            args,
        } = &node.kind
        {
            let builtin = *builtin;
            let args = args.clone();
            let ret_ty = node.ty;
            let span = node.span;
            let mut state = BuiltinLowerState { diags, cache: self };
            state.rewrite_builtin_call(stage, expr, builtin, args, ret_ty, span, site);
        }
    }

    pub(crate) fn rewrite_host_snippet(
        &mut self,
        stage: &mut TypedStage,
        statements: &[HirStmtId],
        value: Option<HirExprId>,
        ftransform_inputs: Option<(SymbolId, SymbolId)>,
        limits: &Limits,
        diags: &mut DiagnosticBag,
    ) {
        let site = BuiltinCallSite::Host { ftransform_inputs };
        if let Err(err) = walk_exprs_postorder_mut_with_depth(
            stage,
            statements,
            value.as_slice(),
            true,
            Some(limits.max_parse_depth.saturating_mul(4)),
            &mut |stage, id| {
                self.rewrite_call(stage, id, site, diags);
                Ok(())
            },
        ) {
            err.report_for_stage(stage, Some(PASS_NAME), None, diags);
        }
    }
}

pub(crate) fn check_late_builtin_call(
    stage: &TypedStage,
    reflection: &ProgramReflection,
    builtin: BuiltinFn,
    name: &str,
    args: Option<&[HirExprId]>,
) -> Result<(), TypeCheckError> {
    let unsupported = |reason, arg_index| TypeCheckError {
        code: DiagCode::UnsupportedFeature,
        message: format!("built-in `{name}` {reason}"),
        arg_index,
    };
    if builtin.is_texture_builtin() {
        return Err(unsupported(
            "requires combined-sampler lowering before host snippets",
            None,
        ));
    }
    if builtin.is_memory_atomic() {
        return Err(unsupported(
            "requires atomic target lowering before host snippets",
            None,
        ));
    }
    if builtin.class() == BuiltinClass::GeometryEmit {
        return Err(unsupported(
            "requires geometry folding before host snippets",
            None,
        ));
    }
    let Some(args) = args else {
        return Ok(());
    };

    let image_atomic = builtin.is_image_atomic();
    if !image_atomic
        && !matches!(
            builtin,
            BuiltinFn::ImageLoad
                | BuiltinFn::ImageSize
                | BuiltinFn::ImageStore
                | BuiltinFn::ImageSamples
        )
    {
        return Ok(());
    }

    let image = args.first().map(|&arg| stage.exprs.get(arg));
    if builtin == BuiltinFn::ImageSamples
        || image.is_some_and(|expr| {
            matches!(
                stage.types.get(expr.ty),
                Type::Image {
                    multisampled: true,
                    ..
                }
            )
        })
    {
        return Err(unsupported(
            "cannot be used because multisampled storage images are not supported",
            None,
        ));
    }

    let unprepared = || {
        unsupported(
            "requires a prepared storage-image binding with compatible access before host snippets",
            Some(0),
        )
    };
    let Some(expr) = image else {
        return Err(unprepared());
    };
    let HirExprKind::Symbol(symbol) = expr.kind else {
        return Err(unprepared());
    };
    let sym = stage.symbols.symbols.get(symbol);
    let Type::Image { format, access, .. } = *stage.types.get(expr.ty) else {
        return Err(unprepared());
    };
    let permits = |access: StorageAccess| {
        if image_atomic {
            access.atomic && !sym.memory.readonly && !sym.memory.writeonly
        } else {
            match builtin {
                BuiltinFn::ImageLoad => access.load && !sym.memory.writeonly,
                BuiltinFn::ImageStore => access.store && !sym.memory.readonly,
                _ => true,
            }
        }
    };
    if sym.kind != SymbolKind::StorageImage
        || !stage.globals.contains(&symbol)
        || sym.ty != expr.ty
        || format == ImageFormat::Unspecified
        || !permits(access)
    {
        return Err(unprepared());
    }
    if !reflection.images.iter().any(|image| {
        Some(image.set) == sym.binding.set
            && Some(image.binding) == sym.binding.binding
            && image.bound_format == format
            && !image.multisampled
            && image.stages.contains(stage.stage)
            && permits(image.access)
    }) {
        return Err(unprepared());
    }
    Ok(())
}

impl BuiltinLowerState<'_> {
    fn finish_helper(&mut self, res: Result<HirFuncId, Diagnostic>) -> Option<HirFuncId> {
        match res {
            Ok(fid) => Some(fid),
            Err(diag) => {
                self.diags.push(diag);
                None
            }
        }
    }

    fn emit_error(
        &mut self,
        stage: &TypedStage,
        code: DiagCode,
        span: Span,
        msg: impl Into<String>,
    ) {
        self.diags.stage_error(stage, code, Some(span), msg);
    }

    fn rewrite_builtin_call(
        &mut self,
        stage: &mut TypedStage,
        expr_id: HirExprId,
        builtin: BuiltinFn,
        args: Vec<HirExprId>,
        ret_ty: TypeId,
        span: Span,
        site: BuiltinCallSite,
    ) {
        use BuiltinFn as B;
        let is_effect_free = |stage: &TypedStage, id| {
            !expr_has_side_effects(stage, id, Some(MAX_EFFECT_CHECK_DEPTH)).unwrap_or(true)
        };
        match builtin {
            // WARN(spec-reading): inverse lowers to unguarded cofactor/determinant division matching const_eval cofactor order and sign of zero, GLSL 4.60 §8.6
            B::Inverse => {
                if args.len() == 1
                    && let arg_ty = stage.exprs.get(args[0]).ty
                    && let Type::Matrix { scalar, cols, rows } = *stage.types.get(arg_ty)
                    && cols == rows
                    && scalar.is_float()
                {
                    if let Some(helper) =
                        self.get_or_build_inverse(stage, scalar, cols, arg_ty, span)
                    {
                        stage.exprs.get_mut(expr_id).kind = HirExprKind::Call {
                            target: CallTarget::User(helper),
                            args,
                        };
                    }
                } else {
                    self.emit_error(
                        stage,
                        DiagCode::InternalError,
                        span,
                        "built-in `inverse` requires a single square floating-point matrix argument",
                    );
                }
            }
            // WARN(spec-reading): outerProduct builds columns as c * r[j] inline for pure args or via helper for impure args, GLSL 4.60 §8.6
            B::OuterProduct => {
                if args.len() == 2
                    && let (
                        Type::Vector {
                            scalar: sc,
                            size: rows,
                        },
                        Type::Vector {
                            scalar: sr,
                            size: cols,
                        },
                    ) = (
                        stage.types.get(stage.exprs.get(args[0]).ty).clone(),
                        stage.types.get(stage.exprs.get(args[1]).ty).clone(),
                    )
                    && sc == sr
                    && sc.is_float()
                {
                    if is_effect_free(stage, args[0]) && is_effect_free(stage, args[1]) {
                        match build_outer_product_inline(
                            &mut HirBuilder::new(stage),
                            args[0],
                            args[1],
                            sc,
                            cols,
                            rows,
                            ret_ty,
                            span,
                        ) {
                            Ok(kind) => stage.exprs.get_mut(expr_id).kind = kind,
                            Err(err) => {
                                err.report_for_stage(stage, Some(PASS_NAME), None, self.diags)
                            }
                        }
                    } else if let Some(helper) =
                        self.get_or_build_outer_product(stage, sc, cols, rows, ret_ty, span)
                    {
                        stage.exprs.get_mut(expr_id).kind = HirExprKind::Call {
                            target: CallTarget::User(helper),
                            args,
                        };
                    }
                } else {
                    self.emit_error(
                        stage,
                        DiagCode::InternalError,
                        span,
                        "built-in `outerProduct` requires two matching floating-point vectors",
                    );
                }
            }
            // WARN(spec-reading): mod lowers to x - y * floor(x / y) with scalar-to-vector splat on y, GLSL 4.60 §8.3
            B::Mod => {
                let shape = if args.len() == 2 {
                    let x_ty = stage.exprs.get(args[0]).ty;
                    match *stage.types.get(x_ty) {
                        Type::Scalar(s) if s.is_float() => Some((s, None, x_ty)),
                        Type::Vector { scalar, size } if scalar.is_float() => {
                            Some((scalar, Some(size), x_ty))
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some((scalar, vec_size, x_ty)) = shape {
                    let y_ty = stage.exprs.get(args[1]).ty;
                    let y_expr = if let Some(sz) = vec_size
                        && matches!(stage.types.get(y_ty), Type::Scalar(_))
                    {
                        HirBuilder::new(stage).coerce(
                            args[1],
                            Coercion::ScalarSplat(sz),
                            x_ty,
                            span,
                        )
                    } else {
                        args[1]
                    };
                    if is_effect_free(stage, args[0]) && is_effect_free(stage, y_expr) {
                        match build_mod_inline(
                            &mut HirBuilder::new(stage),
                            args[0],
                            y_expr,
                            x_ty,
                            span,
                        ) {
                            Ok(kind) => stage.exprs.get_mut(expr_id).kind = kind,
                            Err(err) => {
                                err.report_for_stage(stage, Some(PASS_NAME), None, self.diags)
                            }
                        }
                    } else if let Some(helper) =
                        self.get_or_build_mod(stage, scalar, vec_size, x_ty, span)
                    {
                        stage.exprs.get_mut(expr_id).kind = HirExprKind::Call {
                            target: CallTarget::User(helper),
                            args: vec![args[0], y_expr],
                        };
                    }
                } else {
                    self.emit_error(
                        stage,
                        DiagCode::InternalError,
                        span,
                        "built-in `mod` requires two floating-point scalar or vector arguments",
                    );
                }
            }
            // WARN(spec-reading): matrixCompMult multiplies column vectors component-wise inline for pure args or via helper, GLSL 4.60 §8.6
            B::MatrixCompMult => {
                if args.len() == 2
                    && let a_ty = stage.exprs.get(args[0]).ty
                    && let Type::Matrix { scalar, cols, rows } = *stage.types.get(a_ty)
                    && scalar.is_float()
                {
                    if is_effect_free(stage, args[0]) && is_effect_free(stage, args[1]) {
                        match build_mat_comp_mult_inline(
                            &mut HirBuilder::new(stage),
                            args[0],
                            args[1],
                            scalar,
                            cols,
                            rows,
                            a_ty,
                            span,
                        ) {
                            Ok(kind) => stage.exprs.get_mut(expr_id).kind = kind,
                            Err(err) => {
                                err.report_for_stage(stage, Some(PASS_NAME), None, self.diags)
                            }
                        }
                    } else if let Some(helper) =
                        self.get_or_build_mat_comp_mult(stage, scalar, cols, rows, a_ty, span)
                    {
                        stage.exprs.get_mut(expr_id).kind = HirExprKind::Call {
                            target: CallTarget::User(helper),
                            args,
                        };
                    }
                } else {
                    self.emit_error(
                        stage,
                        DiagCode::InternalError,
                        span,
                        "built-in `matrixCompMult` requires two floating-point matrix arguments",
                    );
                }
            }
            // WARN(spec-reading): ftransform lowers to gl_ModelViewProjectionMatrix * gl_Vertex without invariance guarantee, GLSL 4.60 §8.15
            B::Ftransform => {
                let mut b = HirBuilder::new(stage);
                let (mvp_sym, vtx_sym) = match site {
                    BuiltinCallSite::Shader => {
                        let mat4_ty =
                            b.stage
                                .types
                                .mat(ScalarTy::F32, VecSize::Four, VecSize::Four);
                        let vec4_ty = b.stage.types.vec(ScalarTy::F32, VecSize::Four);
                        let mvp_sym = b.find_or_alloc_builtin(
                            BuiltinVar::ModelViewProjectionMatrix,
                            "gl_ModelViewProjectionMatrix",
                            mat4_ty,
                            Span::SYNTHETIC,
                        );
                        let vtx_sym = b.find_or_alloc_builtin(
                            BuiltinVar::Vertex,
                            "gl_Vertex",
                            vec4_ty,
                            Span::SYNTHETIC,
                        );
                        (mvp_sym, vtx_sym)
                    }
                    BuiltinCallSite::Host {
                        ftransform_inputs: Some(inputs),
                    } => inputs,
                    BuiltinCallSite::Host {
                        ftransform_inputs: None,
                    } => {
                        self.emit_error(
                            b.stage,
                            DiagCode::UndeclaredResource,
                            span,
                            "built-in `ftransform` requires an initialized compatibility matrix and vertex input",
                        );
                        return;
                    }
                };
                let lhs = b.sym(mvp_sym, span);
                let rhs = b.sym(vtx_sym, span);
                b.stage.exprs.get_mut(expr_id).kind = HirExprKind::Binary {
                    op: BinaryOp::Mul,
                    lhs,
                    rhs,
                };
            }
            // WARN(spec-reading): noise1..noise4 error below GLSL 440 and return 0.0 for GLSL 440+ while preserving impure argument side effects, GLSL 4.60 §8.13
            B::Noise1 | B::Noise2 | B::Noise3 | B::Noise4 => {
                if stage.version.number < 440 {
                    self.emit_error(
                        stage,
                        DiagCode::UnsupportedFeature,
                        span,
                        format!(
                            "built-in `{builtin:?}` is not supported below GLSL 440 (GLSL 4.40+ defines it as 0.0)"
                        ),
                    );
                    return;
                }
                let all_pure = args.iter().all(|&a| is_effect_free(stage, a));
                if all_pure {
                    stage.exprs.get_mut(expr_id).kind = HirExprKind::ZeroValue;
                } else {
                    let zero = HirBuilder::new(stage).zero_value(ret_ty, span);
                    let mut seq = args;
                    seq.push(zero);
                    stage.exprs.get_mut(expr_id).kind = HirExprKind::Sequence(seq);
                }
            }
            B::Min3 | B::Max3 | B::Mid3 => {
                let &[a, b, c] = args.as_slice() else {
                    self.emit_error(
                        stage,
                        DiagCode::InternalError,
                        span,
                        format!("built-in `{builtin:?}` requires three arguments"),
                    );
                    return;
                };
                let ty = stage.types.get(ret_ty);
                if !matches!(ty, Type::Scalar(_) | Type::Vector { .. })
                    || !matches!(
                        ty.scalar(),
                        Some(ScalarTy::F32 | ScalarTy::I32 | ScalarTy::U32)
                    )
                    || !args.iter().all(|&arg| stage.exprs.get(arg).ty == ret_ty)
                {
                    self.emit_error(
                        stage,
                        DiagCode::InternalError,
                        span,
                        format!("built-in `{builtin:?}` requires matching float, int, or uint scalars or vectors"),
                    );
                    return;
                }
                let (target, args) = if builtin == B::Mid3 {
                    let Some(helper) = self.get_or_build_mid3(stage, ret_ty, span) else {
                        return;
                    };
                    (CallTarget::User(helper), args)
                } else {
                    let op = if builtin == B::Min3 { B::Min } else { B::Max };
                    let inner = HirBuilder::new(stage).builtin_call(op, vec![b, c], ret_ty, span);
                    (CallTarget::Builtin(op), vec![a, inner])
                };
                stage.exprs.get_mut(expr_id).kind = HirExprKind::Call { target, args };
            }
            // WARN(spec-reading): scalar float dot(x, y) lowers to x * y because Naga Dot requires vectors, GLSL 4.60 §8.5
            B::Dot => {
                if args.len() == 2 {
                    let a_ty = stage.exprs.get(args[0]).ty;
                    if matches!(stage.types.get(a_ty), Type::Scalar(s) if s.is_float()) {
                        stage.exprs.get_mut(expr_id).kind = HirExprKind::Binary {
                            op: BinaryOp::Mul,
                            lhs: args[0],
                            rhs: args[1],
                        };
                    }
                }
            }
            // WARN(spec-reading): scalar float normalize(x) lowers to sign(x) returning 0.0 for zero instead of NaN, GLSL 4.60 §8.5
            B::Normalize => {
                if args.len() == 1 {
                    let a_ty = stage.exprs.get(args[0]).ty;
                    if matches!(stage.types.get(a_ty), Type::Scalar(s) if s.is_float()) {
                        stage.exprs.get_mut(expr_id).kind = HirExprKind::Call {
                            target: CallTarget::Builtin(B::Sign),
                            args,
                        };
                    }
                }
            }
            // WARN(spec-reading): packHalf2x16 lowers to IEEE-754 integer bit manipulation (RTNE, subnormals, Inf, quiet NaN) needing no SHADER_FLOAT16_IN_FLOAT32 capability, GLSL 4.60 §8.4
            B::PackHalf2x16 => {
                if args.len() == 1 {
                    if let Some(helper) = self.get_or_build_pack_half_2x16(stage, span) {
                        stage.exprs.get_mut(expr_id).kind = HirExprKind::Call {
                            target: CallTarget::User(helper),
                            args,
                        };
                    }
                } else {
                    self.emit_error(
                        stage,
                        DiagCode::InternalError,
                        span,
                        "built-in `packHalf2x16` requires 1 vec2 argument",
                    );
                }
            }
            // WARN(spec-reading): unpackHalf2x16 lowers to IEEE-754 integer bit manipulation (subnormals, Inf, quiet NaN) needing no SHADER_FLOAT16_IN_FLOAT32 capability, GLSL 4.60 §8.4
            B::UnpackHalf2x16 => {
                if args.len() == 1 {
                    if let Some(helper) = self.get_or_build_unpack_half_2x16(stage, span) {
                        stage.exprs.get_mut(expr_id).kind = HirExprKind::Call {
                            target: CallTarget::User(helper),
                            args,
                        };
                    }
                } else {
                    self.emit_error(
                        stage,
                        DiagCode::InternalError,
                        span,
                        "built-in `unpackHalf2x16` requires 1 uint argument",
                    );
                }
            }
            // WARN(spec-reading): subgroupBallot{Inclusive,Exclusive}BitCount mask the 128-bit ballot by gl_SubgroupInvocationID before SubgroupBallotBitCount, no rule found
            B::SubgroupBallotInclusiveBitCount | B::SubgroupBallotExclusiveBitCount => {
                if args.len() == 1 {
                    let inclusive = builtin == B::SubgroupBallotInclusiveBitCount;
                    if let Some(helper) =
                        self.get_or_build_ballot_prefix_bit_count(stage, inclusive, span)
                    {
                        stage.exprs.get_mut(expr_id).kind = HirExprKind::Call {
                            target: CallTarget::User(helper),
                            args,
                        };
                    }
                } else {
                    self.emit_error(
                        stage,
                        DiagCode::InternalError,
                        span,
                        format!("built-in `{builtin:?}` requires 1 argument"),
                    );
                }
            }

            // WARN(spec-reading): packDouble2x32, unpackDouble2x32, and interpolateAt* fail explicitly as unsupported by Naga, GLSL 4.60 §8.4
            B::PackDouble2x32
            | B::UnpackDouble2x32
            | B::InterpolateAtCentroid
            | B::InterpolateAtSample
            | B::InterpolateAtOffset => {
                let name = match builtin {
                    B::PackDouble2x32 => "packDouble2x32",
                    B::UnpackDouble2x32 => "unpackDouble2x32",
                    B::InterpolateAtCentroid => "interpolateAtCentroid",
                    B::InterpolateAtSample => "interpolateAtSample",
                    _ => "interpolateAtOffset",
                };
                self.emit_error(
                    stage,
                    DiagCode::UnsupportedFeature,
                    span,
                    format!("built-in `{name}` is not supported by the target backend"),
                );
            }

            // Lowered in `lower/combined_samplers.rs`.
            B::TextureSize
            | B::TextureQueryLod
            | B::TextureQueryLevels
            | B::TextureSamples
            | B::Texture
            | B::TextureProj
            | B::TextureLod
            | B::TextureOffset
            | B::TexelFetch
            | B::TexelFetchOffset
            | B::TextureProjOffset
            | B::TextureLodOffset
            | B::TextureProjLod
            | B::TextureProjLodOffset
            | B::TextureGrad
            | B::TextureGradOffset
            | B::TextureProjGrad
            | B::TextureProjGradOffset
            | B::TextureGather
            | B::TextureGatherOffset
            | B::TextureGatherOffsets
            | B::Texture1D
            | B::Texture1DProj
            | B::Texture1DLod
            | B::Texture1DProjLod
            | B::Texture2D
            | B::Texture2DProj
            | B::Texture2DLod
            | B::Texture2DProjLod
            | B::Texture2DGrad
            | B::Texture2DProjGrad
            | B::Texture3D
            | B::Texture3DProj
            | B::Texture3DLod
            | B::Texture3DProjLod
            | B::TextureCube
            | B::TextureCubeLod
            | B::Shadow1D
            | B::Shadow2D
            | B::Shadow1DProj
            | B::Shadow2DProj
            | B::Shadow1DLod
            | B::Shadow2DLod
            | B::Shadow1DProjLod
            | B::Shadow2DProjLod
            | B::TextureSize1D
            | B::TextureSize2D
            | B::TextureSize3D
            | B::TextureSizeCube
            | B::TextureSize2DArray => {}

            // Lowered in `lower/image_params.rs` and emitted in `emit/stmt.rs`.
            B::ImageSize | B::ImageSamples | B::ImageLoad | B::ImageStore => {}

            B::ImageAtomicAdd
            | B::ImageAtomicMin
            | B::ImageAtomicMax
            | B::ImageAtomicAnd
            | B::ImageAtomicOr
            | B::ImageAtomicXor
            | B::ImageAtomicExchange
            | B::ImageAtomicCompSwap => match prepare_image_atomic(stage, builtin, &args, span) {
                Ok(kind) => stage.exprs.get_mut(expr_id).kind = kind,
                Err(diag) => self.diags.push(diag),
            },

            // Lowered in `lower/atomics.rs` and emitted in `emit/stmt.rs`.
            B::AtomicAdd
            | B::AtomicMin
            | B::AtomicMax
            | B::AtomicAnd
            | B::AtomicOr
            | B::AtomicXor
            | B::AtomicExchange
            | B::AtomicCompSwap => {}

            // Lowered in `sema/stmt.rs` and `lower/geometry_fold.rs`.
            B::EmitVertex | B::EndPrimitive | B::EmitStreamVertex | B::EndStreamPrimitive => {}

            // Lowered in `sema/stmt.rs` and emitted in `emit/stmt.rs`.
            B::Barrier
            | B::MemoryBarrier
            | B::MemoryBarrierAtomicCounter
            | B::MemoryBarrierBuffer
            | B::MemoryBarrierShared
            | B::MemoryBarrierImage
            | B::GroupMemoryBarrier
            | B::SubgroupBarrier
            | B::SubgroupMemoryBarrier
            | B::SubgroupMemoryBarrierBuffer
            | B::SubgroupMemoryBarrierShared
            | B::SubgroupMemoryBarrierImage => {}

            // WARN(spec-reading): modf passes through to Naga MathFunction::Modf (ModfResult) so both parts preserve the sign of -0.0 on all backends, GLSL 4.60 §8.3
            B::Modf => {}

            // Out-param and subgroup built-ins emitted directly in `emit/stmt.rs`.
            B::Frexp
            | B::UaddCarry
            | B::UsubBorrow
            | B::UmulExtended
            | B::ImulExtended
            | B::SubgroupElect
            | B::SubgroupAll
            | B::SubgroupAny
            | B::SubgroupAllEqual
            | B::SubgroupBroadcast
            | B::SubgroupBroadcastFirst
            | B::SubgroupBallot
            | B::SubgroupInverseBallot
            | B::SubgroupBallotBitExtract
            | B::SubgroupBallotBitCount
            | B::SubgroupBallotFindLSB
            | B::SubgroupBallotFindMSB
            | B::SubgroupShuffle
            | B::SubgroupShuffleXor
            | B::SubgroupShuffleUp
            | B::SubgroupShuffleDown
            | B::SubgroupAdd
            | B::SubgroupMul
            | B::SubgroupMin
            | B::SubgroupMax
            | B::SubgroupAnd
            | B::SubgroupOr
            | B::SubgroupXor
            | B::SubgroupInclusiveAdd
            | B::SubgroupInclusiveMul
            | B::SubgroupInclusiveMin
            | B::SubgroupInclusiveMax
            | B::SubgroupInclusiveAnd
            | B::SubgroupInclusiveOr
            | B::SubgroupInclusiveXor
            | B::SubgroupExclusiveAdd
            | B::SubgroupExclusiveMul
            | B::SubgroupExclusiveMin
            | B::SubgroupExclusiveMax
            | B::SubgroupExclusiveAnd
            | B::SubgroupExclusiveOr
            | B::SubgroupExclusiveXor
            | B::SubgroupQuadBroadcast
            | B::SubgroupQuadSwapHorizontal
            | B::SubgroupQuadSwapVertical
            | B::SubgroupQuadSwapDiagonal => {}

            // Pure math, pack/unpack, bit, relational, and derivative built-ins emitted in `emit/expr.rs` & `emit/stmt.rs`.
            B::Radians
            | B::Degrees
            | B::Sin
            | B::Cos
            | B::Tan
            | B::Asin
            | B::Acos
            | B::Atan
            | B::Sinh
            | B::Cosh
            | B::Tanh
            | B::Asinh
            | B::Acosh
            | B::Atanh
            | B::Pow
            | B::Exp
            | B::Log
            | B::Exp2
            | B::Log2
            | B::Sqrt
            | B::InverseSqrt
            | B::Abs
            | B::Sign
            | B::Floor
            | B::Trunc
            | B::Round
            | B::RoundEven
            | B::Ceil
            | B::Fract
            | B::Min
            | B::Max
            | B::Clamp
            | B::Mix
            | B::Step
            | B::SmoothStep
            | B::IsNan
            | B::IsInf
            | B::FloatBitsToInt
            | B::FloatBitsToUint
            | B::IntBitsToFloat
            | B::UintBitsToFloat
            | B::Fma
            | B::Ldexp
            | B::PackUnorm2x16
            | B::PackSnorm2x16
            | B::PackUnorm4x8
            | B::PackSnorm4x8
            | B::UnpackUnorm2x16
            | B::UnpackSnorm2x16
            | B::UnpackUnorm4x8
            | B::UnpackSnorm4x8
            | B::Length
            | B::Distance
            | B::Cross
            | B::FaceForward
            | B::Reflect
            | B::Refract
            | B::Transpose
            | B::Determinant
            | B::LessThan
            | B::LessThanEqual
            | B::GreaterThan
            | B::GreaterThanEqual
            | B::Equal
            | B::NotEqual
            | B::Any
            | B::All
            | B::Not
            | B::BitfieldExtract
            | B::BitfieldInsert
            | B::BitfieldReverse
            | B::BitCount
            | B::FindLSB
            | B::FindMSB
            | B::DFdx
            | B::DFdy
            | B::DFdxFine
            | B::DFdyFine
            | B::DFdxCoarse
            | B::DFdyCoarse
            | B::Fwidth
            | B::FwidthFine
            | B::FwidthCoarse => {}
        }
    }

    fn get_or_build_outer_product(
        &mut self,
        stage: &mut TypedStage,
        scalar: ScalarTy,
        cols: VecSize,
        rows: VecSize,
        mat_ty: TypeId,
        call_span: Span,
    ) -> Option<HirFuncId> {
        let key = (scalar, cols, rows);
        let prefix = if scalar == ScalarTy::F64 { "d" } else { "" };
        let name = format!("__outer_{prefix}mat{}x{}", cols.count(), rows.count());
        let span = Span::SYNTHETIC;
        let mut walk_err = None;
        let res = HirBuilder::new(stage).register_helper_fn(
            &mut self.cache.outer_helpers,
            key,
            name,
            call_span,
            |b| {
                let c_ty = b.stage.types.vec(scalar, rows);
                let r_ty = b.stage.types.vec(scalar, cols);
                let c_sym = b.param_with_dir("c", c_ty, ParamDir::In, span);
                let r_sym = b.param_with_dir("r", r_ty, ParamDir::In, span);
                let c_ref = b.sym(c_sym, span);
                let r_ref = b.sym(r_sym, span);
                let compose_kind =
                    build_outer_product_inline(b, c_ref, r_ref, scalar, cols, rows, mat_ty, span)
                        .unwrap_or_else(|err| {
                            walk_err = Some(err);
                            HirExprKind::ZeroValue
                        });
                let compose_expr = b.expr(compose_kind, mat_ty, span);
                let ret_stmt = b.return_stmt(Some(compose_expr), span);
                HelperFnBody {
                    params: vec![(c_sym, ParamDir::In), (r_sym, ParamDir::In)],
                    ret_ty: mat_ty,
                    body: vec![ret_stmt],
                    writes_storage: false,
                }
            },
        );
        if let Some(err) = walk_err {
            err.report_for_stage(stage, Some(PASS_NAME), None, self.diags);
        }
        self.finish_helper(res)
    }

    fn get_or_build_mod(
        &mut self,
        stage: &mut TypedStage,
        scalar: ScalarTy,
        vec_size: Option<VecSize>,
        ty: TypeId,
        call_span: Span,
    ) -> Option<HirFuncId> {
        let key = (scalar, vec_size);
        let name = format!(
            "__mod_{}{}",
            if scalar == ScalarTy::F64 {
                "f64"
            } else {
                "f32"
            },
            vec_size.map_or(1, VecSize::count)
        );
        let span = Span::SYNTHETIC;
        let mut walk_err = None;
        let res = HirBuilder::new(stage).register_helper_fn(
            &mut self.cache.mod_helpers,
            key,
            name,
            call_span,
            |b| {
                let x_sym = b.param_with_dir("x", ty, ParamDir::In, span);
                let y_sym = b.param_with_dir("y", ty, ParamDir::In, span);
                let x_ref = b.sym(x_sym, span);
                let y_ref = b.sym(y_sym, span);
                let body_kind = build_mod_inline(b, x_ref, y_ref, ty, span).unwrap_or_else(|err| {
                    walk_err = Some(err);
                    HirExprKind::ZeroValue
                });
                let body_expr = b.expr(body_kind, ty, span);
                let ret_stmt = b.return_stmt(Some(body_expr), span);
                HelperFnBody {
                    params: vec![(x_sym, ParamDir::In), (y_sym, ParamDir::In)],
                    ret_ty: ty,
                    body: vec![ret_stmt],
                    writes_storage: false,
                }
            },
        );
        if let Some(err) = walk_err {
            err.report_for_stage(stage, Some(PASS_NAME), None, self.diags);
        }
        self.finish_helper(res)
    }

    fn get_or_build_mat_comp_mult(
        &mut self,
        stage: &mut TypedStage,
        scalar: ScalarTy,
        cols: VecSize,
        rows: VecSize,
        mat_ty: TypeId,
        call_span: Span,
    ) -> Option<HirFuncId> {
        let key = (scalar, cols, rows);
        let prefix = if scalar == ScalarTy::F64 { "d" } else { "" };
        let name = format!("__mcm_{prefix}mat{}x{}", cols.count(), rows.count());
        let span = Span::SYNTHETIC;
        let mut walk_err = None;
        let res = HirBuilder::new(stage).register_helper_fn(
            &mut self.cache.mat_comp_helpers,
            key,
            name,
            call_span,
            |b| {
                let a_sym = b.param_with_dir("a", mat_ty, ParamDir::In, span);
                let b_sym = b.param_with_dir("b", mat_ty, ParamDir::In, span);
                let a_ref = b.sym(a_sym, span);
                let b_ref = b.sym(b_sym, span);
                let kind =
                    build_mat_comp_mult_inline(b, a_ref, b_ref, scalar, cols, rows, mat_ty, span)
                        .unwrap_or_else(|err| {
                            walk_err = Some(err);
                            HirExprKind::ZeroValue
                        });
                let res = b.expr(kind, mat_ty, span);
                let ret_stmt = b.return_stmt(Some(res), span);
                HelperFnBody {
                    params: vec![(a_sym, ParamDir::In), (b_sym, ParamDir::In)],
                    ret_ty: mat_ty,
                    body: vec![ret_stmt],
                    writes_storage: false,
                }
            },
        );
        if let Some(err) = walk_err {
            err.report_for_stage(stage, Some(PASS_NAME), None, self.diags);
        }
        self.finish_helper(res)
    }

    fn get_or_build_mid3(
        &mut self,
        stage: &mut TypedStage,
        ty: TypeId,
        call_span: Span,
    ) -> Option<HirFuncId> {
        let name = format!("__mid3_{}", ty.index());
        let span = Span::SYNTHETIC;
        let res = HirBuilder::new(stage).register_helper_fn(
            &mut self.cache.mid3_helpers,
            ty,
            name,
            call_span,
            |builder| {
                let a = builder.param("a", ty, span);
                let b = builder.param("b", ty, span);
                let c = builder.param("c", ty, span);
                let a_ref = builder.sym(a, span);
                let b_ref = builder.sym(b, span);
                let c_ref = builder.sym(c, span);
                let low = builder.builtin_call(BuiltinFn::Min, vec![a_ref, b_ref], ty, span);
                let high = builder.builtin_call(BuiltinFn::Max, vec![a_ref, b_ref], ty, span);
                let bound = builder.builtin_call(BuiltinFn::Min, vec![high, c_ref], ty, span);
                let median = builder.builtin_call(BuiltinFn::Max, vec![low, bound], ty, span);
                let ret = builder.return_stmt(Some(median), span);
                HelperFnBody {
                    params: vec![(a, ParamDir::In), (b, ParamDir::In), (c, ParamDir::In)],
                    ret_ty: ty,
                    body: vec![ret],
                    writes_storage: false,
                }
            },
        );
        self.finish_helper(res)
    }

    fn get_or_build_f32_to_f16(
        &mut self,
        stage: &mut TypedStage,
        call_span: Span,
    ) -> Option<HirFuncId> {
        let res = HirBuilder::new(stage).register_helper_fn(
            &mut self.cache.f32_to_f16_helpers,
            (),
            "__f32_to_f16",
            call_span,
            build_f32_to_f16_body,
        );
        self.finish_helper(res)
    }

    fn get_or_build_pack_half_2x16(
        &mut self,
        stage: &mut TypedStage,
        call_span: Span,
    ) -> Option<HirFuncId> {
        let f32_to_f16 = self.get_or_build_f32_to_f16(stage, call_span)?;
        let span = Span::SYNTHETIC;
        let res = HirBuilder::new(stage).register_helper_fn(
            &mut self.cache.pack_half_helpers,
            (),
            "__pack_half_2x16",
            call_span,
            |b| {
                let f32_ty = b.stage.types.scalar(ScalarTy::F32);
                let vec2_ty = b.stage.types.vec(ScalarTy::F32, VecSize::Two);
                let u32_ty = b.stage.types.scalar(ScalarTy::U32);
                let v_sym = b.param_with_dir("v", vec2_ty, ParamDir::In, span);
                let vx_ref = b.sym(v_sym, span);
                let vx = b.swizzle_scalar(vx_ref, 0, f32_ty, span);
                let lo = b.call(CallTarget::User(f32_to_f16), vec![vx], u32_ty, span);
                let vy_ref = b.sym(v_sym, span);
                let vy = b.swizzle_scalar(vy_ref, 1, f32_ty, span);
                let hi_raw = b.call(CallTarget::User(f32_to_f16), vec![vy], u32_ty, span);
                let s16 = b.const_u32(16, span);
                let hi = b.bin(BinaryOp::Shl, hi_raw, s16, u32_ty, span);
                let packed = b.bin(BinaryOp::BitOr, lo, hi, u32_ty, span);
                let ret = b.return_stmt(Some(packed), span);
                HelperFnBody {
                    params: vec![(v_sym, ParamDir::In)],
                    ret_ty: u32_ty,
                    body: vec![ret],
                    writes_storage: false,
                }
            },
        );
        self.finish_helper(res)
    }

    fn get_or_build_f16_to_f32(
        &mut self,
        stage: &mut TypedStage,
        call_span: Span,
    ) -> Option<HirFuncId> {
        let res = HirBuilder::new(stage).register_helper_fn(
            &mut self.cache.f16_to_f32_helpers,
            (),
            "__f16_to_f32",
            call_span,
            build_f16_to_f32_body,
        );
        self.finish_helper(res)
    }

    fn get_or_build_unpack_half_2x16(
        &mut self,
        stage: &mut TypedStage,
        call_span: Span,
    ) -> Option<HirFuncId> {
        let f16_to_f32 = self.get_or_build_f16_to_f32(stage, call_span)?;
        let span = Span::SYNTHETIC;
        let res = HirBuilder::new(stage).register_helper_fn(
            &mut self.cache.unpack_half_helpers,
            (),
            "__unpack_half_2x16",
            call_span,
            |b| {
                let f32_ty = b.stage.types.scalar(ScalarTy::F32);
                let vec2_ty = b.stage.types.vec(ScalarTy::F32, VecSize::Two);
                let u32_ty = b.stage.types.scalar(ScalarTy::U32);
                let p_sym = b.param_with_dir("p", u32_ty, ParamDir::In, span);
                let p_lo_ref = b.sym(p_sym, span);
                let mask16 = b.const_u32(0xFFFF, span);
                let lo_bits = b.bin(BinaryOp::BitAnd, p_lo_ref, mask16, u32_ty, span);
                let lo = b.call(CallTarget::User(f16_to_f32), vec![lo_bits], f32_ty, span);
                let p_hi_ref = b.sym(p_sym, span);
                let s16 = b.const_u32(16, span);
                let hi_bits = b.bin(BinaryOp::Shr, p_hi_ref, s16, u32_ty, span);
                let hi = b.call(CallTarget::User(f16_to_f32), vec![hi_bits], f32_ty, span);
                let vec = b.compose(vec2_ty, vec![lo, hi], span);
                let ret = b.return_stmt(Some(vec), span);
                HelperFnBody {
                    params: vec![(p_sym, ParamDir::In)],
                    ret_ty: vec2_ty,
                    body: vec![ret],
                    writes_storage: false,
                }
            },
        );
        self.finish_helper(res)
    }

    fn get_or_build_ballot_prefix_bit_count(
        &mut self,
        stage: &mut TypedStage,
        inclusive: bool,
        call_span: Span,
    ) -> Option<HirFuncId> {
        let name = if inclusive {
            "__sg_ballot_inc_bit_count"
        } else {
            "__sg_ballot_exc_bit_count"
        };
        let span = Span::SYNTHETIC;
        let res = HirBuilder::new(stage).register_helper_fn(
            &mut self.cache.ballot_prefix_helpers,
            inclusive,
            name,
            call_span,
            |b| {
                let u32_ty = b.stage.types.scalar(ScalarTy::U32);
                let uvec4_ty = b.stage.types.vec(ScalarTy::U32, VecSize::Four);
                let ballot = b.param_with_dir("b", uvec4_ty, ParamDir::In, span);
                let lane_sym = b.find_or_alloc_builtin(
                    BuiltinVar::SubgroupInvocationId,
                    "gl_SubgroupInvocationID",
                    u32_ty,
                    span,
                );
                let lane_ref = b.sym(lane_sym, span);
                let relation = if inclusive {
                    SubgroupLaneMask::Le
                } else {
                    SubgroupLaneMask::Lt
                };
                let mask = b.subgroup_lane_mask(lane_ref, relation, span);
                let ballot_ref = b.sym(ballot, span);
                let masked_vec = b.bin(BinaryOp::BitAnd, ballot_ref, mask, uvec4_ty, span);
                let count_call = b.builtin_call(
                    BuiltinFn::SubgroupBallotBitCount,
                    vec![masked_vec],
                    u32_ty,
                    span,
                );
                let ret_stmt = b.return_stmt(Some(count_call), span);
                HelperFnBody {
                    params: vec![(ballot, ParamDir::In)],
                    ret_ty: u32_ty,
                    body: vec![ret_stmt],
                    writes_storage: false,
                }
            },
        );
        self.finish_helper(res)
    }

    fn get_or_build_inverse(
        &mut self,
        stage: &mut TypedStage,
        scalar: ScalarTy,
        dim: VecSize,
        mat_ty: TypeId,
        call_span: Span,
    ) -> Option<HirFuncId> {
        let key = (scalar, dim);
        let prefix = if scalar == ScalarTy::F64 { "d" } else { "" };
        let name = format!("__inv_{prefix}mat{}", dim.count());
        let res = HirBuilder::new(stage).register_helper_fn(
            &mut self.cache.inv_helpers,
            key,
            name,
            call_span,
            |b| match dim {
                VecSize::Two => build_inv_mat2_body(b, scalar, mat_ty),
                VecSize::Three => build_inv_mat3_body(b, scalar, mat_ty),
                VecSize::Four => build_inv_mat4_body(b, scalar, mat_ty),
            },
        );
        self.finish_helper(res)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_outer_product_inline(
    b: &mut HirBuilder<'_>,
    c_expr: HirExprId,
    r_expr: HirExprId,
    scalar: ScalarTy,
    cols: VecSize,
    rows: VecSize,
    mat_ty: TypeId,
    span: Span,
) -> Result<HirExprKind, HirWalkError> {
    let scalar_ty = b.stage.types.scalar(scalar);
    let col_vec_ty = b.stage.types.vec(scalar, rows);
    let empty = BTreeMap::new();
    let mut components = Vec::with_capacity(cols.count() as usize);
    for col_idx in 0..cols.count() as u8 {
        let c_use = clone_expr_in_stage(b.stage, c_expr, &empty, MAX_WALK_DEPTH)?;
        let r_use = clone_expr_in_stage(b.stage, r_expr, &empty, MAX_WALK_DEPTH)?;
        let r_comp = b.swizzle_scalar(r_use, col_idx, scalar_ty, span);
        let r_splat = b.coerce(r_comp, Coercion::ScalarSplat(rows), col_vec_ty, span);
        let prod = b.bin(BinaryOp::Mul, c_use, r_splat, col_vec_ty, span);
        components.push(prod);
    }
    Ok(HirExprKind::Compose {
        ty: mat_ty,
        components,
    })
}

fn build_mod_inline(
    b: &mut HirBuilder<'_>,
    x_expr: HirExprId,
    y_expr: HirExprId,
    ty: TypeId,
    span: Span,
) -> Result<HirExprKind, HirWalkError> {
    let empty = BTreeMap::new();
    let x1 = clone_expr_in_stage(b.stage, x_expr, &empty, MAX_WALK_DEPTH)?;
    let x2 = clone_expr_in_stage(b.stage, x_expr, &empty, MAX_WALK_DEPTH)?;
    let y1 = clone_expr_in_stage(b.stage, y_expr, &empty, MAX_WALK_DEPTH)?;
    let y2 = clone_expr_in_stage(b.stage, y_expr, &empty, MAX_WALK_DEPTH)?;
    let div = b.bin(BinaryOp::Div, x2, y2, ty, span);
    let fl = b.builtin_call(BuiltinFn::Floor, vec![div], ty, span);
    let prod = b.bin(BinaryOp::Mul, y1, fl, ty, span);
    Ok(HirExprKind::Binary {
        op: BinaryOp::Sub,
        lhs: x1,
        rhs: prod,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_mat_comp_mult_inline(
    b: &mut HirBuilder<'_>,
    a_expr: HirExprId,
    b_expr: HirExprId,
    scalar: ScalarTy,
    cols: VecSize,
    rows: VecSize,
    mat_ty: TypeId,
    span: Span,
) -> Result<HirExprKind, HirWalkError> {
    let col_ty = b.stage.types.vec(scalar, rows);
    let empty = BTreeMap::new();
    let mut components = Vec::with_capacity(cols.count() as usize);
    for c in 0..cols.count() {
        let a_use = clone_expr_in_stage(b.stage, a_expr, &empty, MAX_WALK_DEPTH)?;
        let b_use = clone_expr_in_stage(b.stage, b_expr, &empty, MAX_WALK_DEPTH)?;
        let idx_a = b.const_u32(c, span);
        let idx_b = b.const_u32(c, span);
        let a_col = b.index(a_use, idx_a, col_ty, span);
        let b_col = b.index(b_use, idx_b, col_ty, span);
        let prod = b.bin(BinaryOp::Mul, a_col, b_col, col_ty, span);
        components.push(prod);
    }
    Ok(HirExprKind::Compose {
        ty: mat_ty,
        components,
    })
}

fn mat_elem(
    b: &mut HirBuilder<'_>,
    m_sym: SymbolId,
    vec_ty: TypeId,
    scalar_ty: TypeId,
    col: u32,
    row: u8,
) -> HirExprId {
    let span = Span::SYNTHETIC;
    let m_ref = b.sym(m_sym, span);
    let col_idx = b.const_u32(col, span);
    let col_vec = b.index(m_ref, col_idx, vec_ty, span);
    b.swizzle_scalar(col_vec, row, scalar_ty, span)
}

fn build_inv_mat2_body(b: &mut HirBuilder<'_>, scalar: ScalarTy, mat_ty: TypeId) -> HelperFnBody {
    let span = Span::SYNTHETIC;
    let s_ty = b.stage.types.scalar(scalar);
    let v_ty = b.stage.types.vec(scalar, VecSize::Two);
    let m_sym = b.param_with_dir("m", mat_ty, ParamDir::In, span);
    let mut body = Vec::new();

    let e00 = mat_elem(b, m_sym, v_ty, s_ty, 0, 0);
    let e01 = mat_elem(b, m_sym, v_ty, s_ty, 0, 1);
    let e10 = mat_elem(b, m_sym, v_ty, s_ty, 1, 0);
    let e11 = mat_elem(b, m_sym, v_ty, s_ty, 1, 1);
    let a00 = b.decl_local(&mut body, "a00", s_ty, e00, span);
    let a01 = b.decl_local(&mut body, "a01", s_ty, e01, span);
    let a10 = b.decl_local(&mut body, "a10", s_ty, e10, span);
    let a11 = b.decl_local(&mut body, "a11", s_ty, e11, span);

    let p1 = {
        let l = b.sym(a00, span);
        let r = b.sym(a11, span);
        b.bin(BinaryOp::Mul, l, r, s_ty, span)
    };
    let p2 = {
        let l = b.sym(a10, span);
        let r = b.sym(a01, span);
        b.bin(BinaryOp::Mul, l, r, s_ty, span)
    };
    let det_expr = b.bin(BinaryOp::Sub, p1, p2, s_ty, span);
    let det = b.decl_local(&mut body, "det", s_ty, det_expr, span);

    let det_ref0 = b.sym(det, span);
    let det_v0 = b.coerce(det_ref0, Coercion::ScalarSplat(VecSize::Two), v_ty, span);
    let c0_0 = b.sym(a11, span);
    let c0_1_raw = b.sym(a01, span);
    let c0_1 = b.unary(UnaryOp::Neg, c0_1_raw, s_ty, span);
    let col0_num = b.compose(v_ty, vec![c0_0, c0_1], span);
    let col0 = b.bin(BinaryOp::Div, col0_num, det_v0, v_ty, span);

    let det_ref1 = b.sym(det, span);
    let det_v1 = b.coerce(det_ref1, Coercion::ScalarSplat(VecSize::Two), v_ty, span);
    let c1_0_raw = b.sym(a10, span);
    let c1_0 = b.unary(UnaryOp::Neg, c1_0_raw, s_ty, span);
    let c1_1 = b.sym(a00, span);
    let col1_num = b.compose(v_ty, vec![c1_0, c1_1], span);
    let col1 = b.bin(BinaryOp::Div, col1_num, det_v1, v_ty, span);

    let res = b.compose(mat_ty, vec![col0, col1], span);
    let ret = b.return_stmt(Some(res), span);
    body.push(ret);

    HelperFnBody {
        params: vec![(m_sym, ParamDir::In)],
        ret_ty: mat_ty,
        body,
        writes_storage: false,
    }
}

fn build_f32_to_f16_body(b: &mut HirBuilder<'_>) -> HelperFnBody {
    let span = Span::SYNTHETIC;
    let f32_ty = b.stage.types.scalar(ScalarTy::F32);
    let u32_ty = b.stage.types.scalar(ScalarTy::U32);
    let bool_ty = b.stage.types.scalar(ScalarTy::Bool);
    let x_sym = b.param_with_dir("x", f32_ty, ParamDir::In, span);
    let mut body = Vec::new();

    let x_ref = b.sym(x_sym, span);
    let bits_e = b.builtin_call(BuiltinFn::FloatBitsToUint, vec![x_ref], u32_ty, span);
    let bits = b.decl_local(&mut body, "bits", u32_ty, bits_e, span);

    let sign_e = {
        let br = b.sym(bits, span);
        let s16 = b.const_u32(16, span);
        let sh = b.bin(BinaryOp::Shr, br, s16, u32_ty, span);
        let m = b.const_u32(0x8000, span);
        b.bin(BinaryOp::BitAnd, sh, m, u32_ty, span)
    };
    let sign = b.decl_local(&mut body, "sign", u32_ty, sign_e, span);

    let abs_e = {
        let br = b.sym(bits, span);
        let m = b.const_u32(0x7FFF_FFFF, span);
        b.bin(BinaryOp::BitAnd, br, m, u32_ty, span)
    };
    let abs_bits = b.decl_local(&mut body, "abs_bits", u32_ty, abs_e, span);

    // Inf / NaN: abs_bits >= 0x7F80_0000
    let is_inf_or_nan = {
        let a = b.sym(abs_bits, span);
        let c = b.const_u32(0x7F80_0000, span);
        b.bin(BinaryOp::Ge, a, c, bool_ty, span)
    };
    let is_nan = {
        let a = b.sym(abs_bits, span);
        let c = b.const_u32(0x7F80_0000, span);
        b.bin(BinaryOp::Gt, a, c, bool_ty, span)
    };
    let nan_ret = {
        let sr = b.sym(sign, span);
        let qnan = b.const_u32(0x7E00, span);
        let sq = b.bin(BinaryOp::BitOr, sr, qnan, u32_ty, span);
        let a = b.sym(abs_bits, span);
        let s13 = b.const_u32(13, span);
        let sh = b.bin(BinaryOp::Shr, a, s13, u32_ty, span);
        let m = b.const_u32(0x03FF, span);
        let payload = b.bin(BinaryOp::BitAnd, sh, m, u32_ty, span);
        let val = b.bin(BinaryOp::BitOr, sq, payload, u32_ty, span);
        b.return_stmt(Some(val), span)
    };
    let nan_if = b.stmt(
        HirStmtKind::If {
            cond: is_nan,
            then_body: vec![nan_ret],
            else_body: Vec::new(),
        },
        span,
    );
    let inf_ret1 = {
        let sr = b.sym(sign, span);
        let inf = b.const_u32(0x7C00, span);
        let val = b.bin(BinaryOp::BitOr, sr, inf, u32_ty, span);
        b.return_stmt(Some(val), span)
    };
    body.push(b.stmt(
        HirStmtKind::If {
            cond: is_inf_or_nan,
            then_body: vec![nan_if, inf_ret1],
            else_body: Vec::new(),
        },
        span,
    ));

    // Overflow: abs_bits >= 0x4780_0000 -> ±Inf
    let is_overflow = {
        let a = b.sym(abs_bits, span);
        let c = b.const_u32(0x4780_0000, span);
        b.bin(BinaryOp::Ge, a, c, bool_ty, span)
    };
    let inf_ret2 = {
        let sr = b.sym(sign, span);
        let inf = b.const_u32(0x7C00, span);
        let val = b.bin(BinaryOp::BitOr, sr, inf, u32_ty, span);
        b.return_stmt(Some(val), span)
    };
    body.push(b.stmt(
        HirStmtKind::If {
            cond: is_overflow,
            then_body: vec![inf_ret2],
            else_body: Vec::new(),
        },
        span,
    ));

    // Normal range: abs_bits >= 0x3880_0000 (unbiased >= -14) with RTNE.
    let is_normal = {
        let a = b.sym(abs_bits, span);
        let c = b.const_u32(0x3880_0000, span);
        b.bin(BinaryOp::Ge, a, c, bool_ty, span)
    };
    let mut norm_body = Vec::new();
    let biased_e = {
        let a = b.sym(abs_bits, span);
        let bias = b.const_u32(0x3800_0000, span);
        b.bin(BinaryOp::Sub, a, bias, u32_ty, span)
    };
    let biased = b.decl_local(&mut norm_body, "biased", u32_ty, biased_e, span);
    let rounded_e = {
        let b1 = b.sym(biased, span);
        let c_round = b.const_u32(0x0FFF, span);
        let p1 = b.bin(BinaryOp::Add, b1, c_round, u32_ty, span);
        let b2 = b.sym(biased, span);
        let s13 = b.const_u32(13, span);
        let sh = b.bin(BinaryOp::Shr, b2, s13, u32_ty, span);
        let one = b.const_u32(1, span);
        let lsb = b.bin(BinaryOp::BitAnd, sh, one, u32_ty, span);
        b.bin(BinaryOp::Add, p1, lsb, u32_ty, span)
    };
    let norm_ret = {
        let s13 = b.const_u32(13, span);
        let h = b.bin(BinaryOp::Shr, rounded_e, s13, u32_ty, span);
        let sr = b.sym(sign, span);
        let val = b.bin(BinaryOp::BitOr, sr, h, u32_ty, span);
        b.return_stmt(Some(val), span)
    };
    norm_body.push(norm_ret);
    body.push(b.stmt(
        HirStmtKind::If {
            cond: is_normal,
            then_body: norm_body,
            else_body: Vec::new(),
        },
        span,
    ));

    // Underflow to ±0.0: abs_bits < 0x3300_0000 (|x| < 2^-25)
    let is_underflow = {
        let a = b.sym(abs_bits, span);
        let c = b.const_u32(0x3300_0000, span);
        b.bin(BinaryOp::Lt, a, c, bool_ty, span)
    };
    let zero_ret = {
        let sr = b.sym(sign, span);
        b.return_stmt(Some(sr), span)
    };
    body.push(b.stmt(
        HirStmtKind::If {
            cond: is_underflow,
            then_body: vec![zero_ret],
            else_body: Vec::new(),
        },
        span,
    ));

    // Subnormal range: exp in 102..=112, shift in 14..=24, RTNE.
    let exp_e = {
        let a = b.sym(abs_bits, span);
        let s23 = b.const_u32(23, span);
        b.bin(BinaryOp::Shr, a, s23, u32_ty, span)
    };
    let exp = b.decl_local(&mut body, "exp", u32_ty, exp_e, span);
    let shift_e = {
        let c126 = b.const_u32(126, span);
        let er = b.sym(exp, span);
        b.bin(BinaryOp::Sub, c126, er, u32_ty, span)
    };
    let shift = b.decl_local(&mut body, "shift", u32_ty, shift_e, span);
    let full_mant_e = {
        let a = b.sym(abs_bits, span);
        let m = b.const_u32(0x007F_FFFF, span);
        let low = b.bin(BinaryOp::BitAnd, a, m, u32_ty, span);
        let imp = b.const_u32(0x0080_0000, span);
        b.bin(BinaryOp::BitOr, low, imp, u32_ty, span)
    };
    let full_mant = b.decl_local(&mut body, "full_mant", u32_ty, full_mant_e, span);
    let h_mant_e = {
        let fm = b.sym(full_mant, span);
        let sh = b.sym(shift, span);
        b.bin(BinaryOp::Shr, fm, sh, u32_ty, span)
    };
    let h_mant = b.decl_local(&mut body, "h_mant", u32_ty, h_mant_e, span);
    let round_bit_e = {
        let one = b.const_u32(1, span);
        let sh = b.sym(shift, span);
        let one2 = b.const_u32(1, span);
        let sh_m1 = b.bin(BinaryOp::Sub, sh, one2, u32_ty, span);
        b.bin(BinaryOp::Shl, one, sh_m1, u32_ty, span)
    };
    let round_bit = b.decl_local(&mut body, "round_bit", u32_ty, round_bit_e, span);
    let rem_e = {
        let fm = b.sym(full_mant, span);
        let one = b.const_u32(1, span);
        let sh = b.sym(shift, span);
        let pow = b.bin(BinaryOp::Shl, one, sh, u32_ty, span);
        let one2 = b.const_u32(1, span);
        let mask = b.bin(BinaryOp::Sub, pow, one2, u32_ty, span);
        b.bin(BinaryOp::BitAnd, fm, mask, u32_ty, span)
    };
    let rem = b.decl_local(&mut body, "rem", u32_ty, rem_e, span);
    let round_up_cond = {
        let r1 = b.sym(rem, span);
        let rb1 = b.sym(round_bit, span);
        let gt = b.bin(BinaryOp::Gt, r1, rb1, bool_ty, span);
        let r2 = b.sym(rem, span);
        let rb2 = b.sym(round_bit, span);
        let eq = b.bin(BinaryOp::Eq, r2, rb2, bool_ty, span);
        let hm = b.sym(h_mant, span);
        let one = b.const_u32(1, span);
        let odd_bit = b.bin(BinaryOp::BitAnd, hm, one, u32_ty, span);
        let zero = b.const_u32(0, span);
        let is_odd = b.bin(BinaryOp::Ne, odd_bit, zero, bool_ty, span);
        let tie_odd = b.bin(BinaryOp::LogAnd, eq, is_odd, bool_ty, span);
        b.bin(BinaryOp::LogOr, gt, tie_odd, bool_ty, span)
    };
    let inc_stmt = {
        let lhs = b.sym(h_mant, span);
        let hm = b.sym(h_mant, span);
        let one = b.const_u32(1, span);
        let inc = b.bin(BinaryOp::Add, hm, one, u32_ty, span);
        b.assign_stmt(lhs, inc, span)
    };
    body.push(b.stmt(
        HirStmtKind::If {
            cond: round_up_cond,
            then_body: vec![inc_stmt],
            else_body: Vec::new(),
        },
        span,
    ));
    let sub_ret = {
        let sr = b.sym(sign, span);
        let hm = b.sym(h_mant, span);
        let val = b.bin(BinaryOp::BitOr, sr, hm, u32_ty, span);
        b.return_stmt(Some(val), span)
    };
    body.push(sub_ret);

    HelperFnBody {
        params: vec![(x_sym, ParamDir::In)],
        ret_ty: u32_ty,
        body,
        writes_storage: false,
    }
}

fn build_f16_to_f32_body(b: &mut HirBuilder<'_>) -> HelperFnBody {
    let span = Span::SYNTHETIC;
    let f32_ty = b.stage.types.scalar(ScalarTy::F32);
    let u32_ty = b.stage.types.scalar(ScalarTy::U32);
    let bool_ty = b.stage.types.scalar(ScalarTy::Bool);
    let h_sym = b.param_with_dir("h", u32_ty, ParamDir::In, span);
    let mut body = Vec::new();

    let sign_e = {
        let hr = b.sym(h_sym, span);
        let m = b.const_u32(0x8000, span);
        let sb = b.bin(BinaryOp::BitAnd, hr, m, u32_ty, span);
        let s16 = b.const_u32(16, span);
        b.bin(BinaryOp::Shl, sb, s16, u32_ty, span)
    };
    let sign = b.decl_local(&mut body, "sign", u32_ty, sign_e, span);

    let exp_e = {
        let hr = b.sym(h_sym, span);
        let s10 = b.const_u32(10, span);
        let sh = b.bin(BinaryOp::Shr, hr, s10, u32_ty, span);
        let m = b.const_u32(0x1F, span);
        b.bin(BinaryOp::BitAnd, sh, m, u32_ty, span)
    };
    let exp = b.decl_local(&mut body, "exp", u32_ty, exp_e, span);

    let mant_e = {
        let hr = b.sym(h_sym, span);
        let m = b.const_u32(0x03FF, span);
        b.bin(BinaryOp::BitAnd, hr, m, u32_ty, span)
    };
    let mant = b.decl_local(&mut body, "mant", u32_ty, mant_e, span);

    // Zero or subnormal: exp == 0
    let is_zero_exp = {
        let er = b.sym(exp, span);
        let z = b.const_u32(0, span);
        b.bin(BinaryOp::Eq, er, z, bool_ty, span)
    };
    let is_zero_mant = {
        let mr = b.sym(mant, span);
        let z = b.const_u32(0, span);
        b.bin(BinaryOp::Eq, mr, z, bool_ty, span)
    };
    let zero_ret = {
        let sr = b.sym(sign, span);
        let f = b.builtin_call(BuiltinFn::UintBitsToFloat, vec![sr], f32_ty, span);
        b.return_stmt(Some(f), span)
    };
    let zero_mant_if = b.stmt(
        HirStmtKind::If {
            cond: is_zero_mant,
            then_body: vec![zero_ret],
            else_body: Vec::new(),
        },
        span,
    );
    let sub_ret = {
        let mr = b.sym(mant, span);
        let mf = b.coerce(mr, Coercion::UintToFloat, f32_ty, span);
        let scale = b.const_f32(1.0_f32 / 16_777_216.0_f32, span);
        let val = b.bin(BinaryOp::Mul, mf, scale, f32_ty, span);
        let vbits = b.builtin_call(BuiltinFn::FloatBitsToUint, vec![val], u32_ty, span);
        let sr = b.sym(sign, span);
        let signed_bits = b.bin(BinaryOp::BitOr, vbits, sr, u32_ty, span);
        let f = b.builtin_call(BuiltinFn::UintBitsToFloat, vec![signed_bits], f32_ty, span);
        b.return_stmt(Some(f), span)
    };
    body.push(b.stmt(
        HirStmtKind::If {
            cond: is_zero_exp,
            then_body: vec![zero_mant_if, sub_ret],
            else_body: Vec::new(),
        },
        span,
    ));

    // Inf or NaN: exp == 31
    let is_max_exp = {
        let er = b.sym(exp, span);
        let c31 = b.const_u32(31, span);
        b.bin(BinaryOp::Eq, er, c31, bool_ty, span)
    };
    let is_inf_mant = {
        let mr = b.sym(mant, span);
        let z = b.const_u32(0, span);
        b.bin(BinaryOp::Eq, mr, z, bool_ty, span)
    };
    let inf_ret = {
        let sr = b.sym(sign, span);
        let inf = b.const_u32(0x7F80_0000, span);
        let bits = b.bin(BinaryOp::BitOr, sr, inf, u32_ty, span);
        let f = b.builtin_call(BuiltinFn::UintBitsToFloat, vec![bits], f32_ty, span);
        b.return_stmt(Some(f), span)
    };
    let inf_if = b.stmt(
        HirStmtKind::If {
            cond: is_inf_mant,
            then_body: vec![inf_ret],
            else_body: Vec::new(),
        },
        span,
    );
    let nan_ret = {
        let sr = b.sym(sign, span);
        let qnan = b.const_u32(0x7FC0_0000, span);
        let sq = b.bin(BinaryOp::BitOr, sr, qnan, u32_ty, span);
        let mr = b.sym(mant, span);
        let s13 = b.const_u32(13, span);
        let payload = b.bin(BinaryOp::Shl, mr, s13, u32_ty, span);
        let bits = b.bin(BinaryOp::BitOr, sq, payload, u32_ty, span);
        let f = b.builtin_call(BuiltinFn::UintBitsToFloat, vec![bits], f32_ty, span);
        b.return_stmt(Some(f), span)
    };
    body.push(b.stmt(
        HirStmtKind::If {
            cond: is_max_exp,
            then_body: vec![inf_if, nan_ret],
            else_body: Vec::new(),
        },
        span,
    ));

    // Normal: sign | ((exp + 112) << 23) | (mant << 13)
    let norm_ret = {
        let sr = b.sym(sign, span);
        let er = b.sym(exp, span);
        let c112 = b.const_u32(112, span);
        let f_exp = b.bin(BinaryOp::Add, er, c112, u32_ty, span);
        let s23 = b.const_u32(23, span);
        let exp_shifted = b.bin(BinaryOp::Shl, f_exp, s23, u32_ty, span);
        let se = b.bin(BinaryOp::BitOr, sr, exp_shifted, u32_ty, span);
        let mr = b.sym(mant, span);
        let s13 = b.const_u32(13, span);
        let mant_shifted = b.bin(BinaryOp::Shl, mr, s13, u32_ty, span);
        let bits = b.bin(BinaryOp::BitOr, se, mant_shifted, u32_ty, span);
        let f = b.builtin_call(BuiltinFn::UintBitsToFloat, vec![bits], f32_ty, span);
        b.return_stmt(Some(f), span)
    };
    body.push(norm_ret);

    HelperFnBody {
        params: vec![(h_sym, ParamDir::In)],
        ret_ty: f32_ty,
        body,
        writes_storage: false,
    }
}

fn build_inv_mat3_body(b: &mut HirBuilder<'_>, scalar: ScalarTy, mat_ty: TypeId) -> HelperFnBody {
    let span = Span::SYNTHETIC;
    let s_ty = b.stage.types.scalar(scalar);
    let v_ty = b.stage.types.vec(scalar, VecSize::Three);
    let m_sym = b.param_with_dir("m", mat_ty, ParamDir::In, span);
    let mut body = Vec::new();

    let mut a = [[SymbolId::from_raw(0); 3]; 3];
    for (col, col_arr) in a.iter_mut().enumerate() {
        for (row, slot) in col_arr.iter_mut().enumerate() {
            let elem = mat_elem(b, m_sym, v_ty, s_ty, col as u32, row as u8);
            *slot = b.decl_local(&mut body, format!("a{col}{row}"), s_ty, elem, span);
        }
    }

    // Match `sema/const_eval.rs::mat_cofactor` order and explicit negation on odd parity.
    let mut cof = [[SymbolId::from_raw(0); 3]; 3];
    for (skip_col, cof_col) in cof.iter_mut().enumerate() {
        let rem_c: [usize; 2] = match skip_col {
            0 => [1, 2],
            1 => [0, 2],
            _ => [0, 1],
        };
        for (skip_row, slot) in cof_col.iter_mut().enumerate() {
            let rem_r: [usize; 2] = match skip_row {
                0 => [1, 2],
                1 => [0, 2],
                _ => [0, 1],
            };
            let l1 = b.sym(a[rem_c[0]][rem_r[0]], span);
            let r1 = b.sym(a[rem_c[1]][rem_r[1]], span);
            let p1 = b.bin(BinaryOp::Mul, l1, r1, s_ty, span);
            let l2 = b.sym(a[rem_c[1]][rem_r[0]], span);
            let r2 = b.sym(a[rem_c[0]][rem_r[1]], span);
            let p2 = b.bin(BinaryOp::Mul, l2, r2, s_ty, span);
            let minor = b.bin(BinaryOp::Sub, p1, p2, s_ty, span);
            let val = if (skip_col + skip_row).is_multiple_of(2) {
                minor
            } else {
                b.unary(UnaryOp::Neg, minor, s_ty, span)
            };
            *slot = b.decl_local(&mut body, format!("c{skip_col}{skip_row}"), s_ty, val, span);
        }
    }

    let d0 = {
        let l = b.sym(a[0][0], span);
        let rv = b.sym(cof[0][0], span);
        b.bin(BinaryOp::Mul, l, rv, s_ty, span)
    };
    let d1 = {
        let l = b.sym(a[0][1], span);
        let rv = b.sym(cof[0][1], span);
        b.bin(BinaryOp::Mul, l, rv, s_ty, span)
    };
    let d2 = {
        let l = b.sym(a[0][2], span);
        let rv = b.sym(cof[0][2], span);
        b.bin(BinaryOp::Mul, l, rv, s_ty, span)
    };
    let d01 = b.bin(BinaryOp::Add, d0, d1, s_ty, span);
    let det_expr = b.bin(BinaryOp::Add, d01, d2, s_ty, span);
    let det = b.decl_local(&mut body, "det", s_ty, det_expr, span);

    let mut cols = Vec::with_capacity(3);
    for col_idx in 0..3usize {
        let e0 = b.sym(cof[0][col_idx], span);
        let e1 = b.sym(cof[1][col_idx], span);
        let e2 = b.sym(cof[2][col_idx], span);
        let col_num = b.compose(v_ty, vec![e0, e1, e2], span);
        let det_ref = b.sym(det, span);
        let det_v = b.coerce(det_ref, Coercion::ScalarSplat(VecSize::Three), v_ty, span);
        cols.push(b.bin(BinaryOp::Div, col_num, det_v, v_ty, span));
    }

    let res = b.compose(mat_ty, cols, span);
    let ret = b.return_stmt(Some(res), span);
    body.push(ret);

    HelperFnBody {
        params: vec![(m_sym, ParamDir::In)],
        ret_ty: mat_ty,
        body,
        writes_storage: false,
    }
}

fn build_inv_mat4_body(b: &mut HirBuilder<'_>, scalar: ScalarTy, mat_ty: TypeId) -> HelperFnBody {
    let span = Span::SYNTHETIC;
    let s_ty = b.stage.types.scalar(scalar);
    let bool_ty = b.stage.types.scalar(ScalarTy::Bool);
    let v_ty = b.stage.types.vec(scalar, VecSize::Four);
    let m_sym = b.param_with_dir("m", mat_ty, ParamDir::In, span);
    let mut body = Vec::new();

    let mut a = [[SymbolId::from_raw(0); 4]; 4];
    for (col, col_arr) in a.iter_mut().enumerate() {
        for (row, slot) in col_arr.iter_mut().enumerate() {
            let elem = mat_elem(b, m_sym, v_ty, s_ty, col as u32, row as u8);
            *slot = b.decl_local(&mut body, format!("a{col}{row}"), s_ty, elem, span);
        }
    }

    // Match `sema/const_eval.rs::mat_cofactor` & `mat_det` expansion order exactly so
    // constant-folded and runtime `inverse(mat4)` agree bit-for-bit including signed zero.
    let mut sub2_map: BTreeMap<(usize, usize, usize, usize), SymbolId> = BTreeMap::new();
    for (c1, c2) in [(1usize, 2usize), (1, 3), (2, 3)] {
        for ra in 0..4usize {
            for rb in (ra + 1)..4usize {
                let l1 = b.sym(a[c1][ra], span);
                let r1 = b.sym(a[c2][rb], span);
                let p1 = b.bin(BinaryOp::Mul, l1, r1, s_ty, span);
                let l2 = b.sym(a[c2][ra], span);
                let r2 = b.sym(a[c1][rb], span);
                let p2 = b.bin(BinaryOp::Mul, l2, r2, s_ty, span);
                let diff = b.bin(BinaryOp::Sub, p1, p2, s_ty, span);
                let sym = b.decl_local(&mut body, format!("d_{c1}{c2}_{ra}{rb}"), s_ty, diff, span);
                sub2_map.insert((c1, c2, ra, rb), sym);
            }
        }
    }

    let mut cof = [[SymbolId::from_raw(0); 4]; 4];
    for (skip_col, cof_col) in cof.iter_mut().enumerate() {
        let [c0, c1, c2]: [usize; 3] = match skip_col {
            0 => [1, 2, 3],
            1 => [0, 2, 3],
            2 => [0, 1, 3],
            _ => [0, 1, 2],
        };
        for (skip_row, slot) in cof_col.iter_mut().enumerate() {
            let [r0, r1, r2]: [usize; 3] = match skip_row {
                0 => [1, 2, 3],
                1 => [0, 2, 3],
                2 => [0, 1, 3],
                _ => [0, 1, 2],
            };
            let d0 = b.sym(sub2_map[&(c1, c2, r1, r2)], span);
            let d1_raw = b.sym(sub2_map[&(c1, c2, r0, r2)], span);
            let d1 = b.unary(UnaryOp::Neg, d1_raw, s_ty, span);
            let d2 = b.sym(sub2_map[&(c1, c2, r0, r1)], span);

            let a0 = b.sym(a[c0][r0], span);
            let t0 = b.bin(BinaryOp::Mul, a0, d0, s_ty, span);
            let a1 = b.sym(a[c0][r1], span);
            let t1 = b.bin(BinaryOp::Mul, a1, d1, s_ty, span);
            let a2 = b.sym(a[c0][r2], span);
            let t2 = b.bin(BinaryOp::Mul, a2, d2, s_ty, span);

            let s01 = b.bin(BinaryOp::Add, t0, t1, s_ty, span);
            let minor_raw = b.bin(BinaryOp::Add, s01, t2, s_ty, span);
            let minor = if scalar == ScalarTy::F32 {
                // `const_eval::mat_det` accumulates from +0.0, so a zero 3x3 minor is always +0.0
                // before cofactor sign negation. Use integer bit comparison so backend float
                // algebraic passes cannot fold away `(x == 0.0) ? +0.0 : x` on `(a - b) * 0 -> -0.0`.
                let u32_ty = b.stage.types.scalar(ScalarTy::U32);
                let bits_expr =
                    b.builtin_call(BuiltinFn::FloatBitsToUint, vec![minor_raw], u32_ty, span);
                let bits_sym = b.decl_local(
                    &mut body,
                    format!("mb{skip_col}{skip_row}"),
                    u32_ty,
                    bits_expr,
                    span,
                );
                let bits_r1 = b.sym(bits_sym, span);
                let neg_zero_bits = b.const_u32(0x8000_0000, span);
                let is_neg_zero = b.bin(BinaryOp::Eq, bits_r1, neg_zero_bits, bool_ty, span);
                let pos_zero_bits = b.const_u32(0, span);
                let bits_r2 = b.sym(bits_sym, span);
                let clean_bits = b.expr(
                    HirExprKind::Ternary {
                        cond: is_neg_zero,
                        then_expr: pos_zero_bits,
                        else_expr: bits_r2,
                    },
                    u32_ty,
                    span,
                );
                b.builtin_call(BuiltinFn::UintBitsToFloat, vec![clean_bits], s_ty, span)
            } else {
                minor_raw
            };
            let val = if (skip_col + skip_row).is_multiple_of(2) {
                minor
            } else {
                b.unary(UnaryOp::Neg, minor, s_ty, span)
            };
            *slot = b.decl_local(&mut body, format!("c{skip_col}{skip_row}"), s_ty, val, span);
        }
    }

    let mul_det = |b: &mut HirBuilder<'_>, row: usize| -> HirExprId {
        let l = b.sym(a[0][row], span);
        let r = b.sym(cof[0][row], span);
        b.bin(BinaryOp::Mul, l, r, s_ty, span)
    };
    let dt0 = mul_det(b, 0);
    let dt1 = mul_det(b, 1);
    let dt2 = mul_det(b, 2);
    let dt3 = mul_det(b, 3);
    let ds01 = b.bin(BinaryOp::Add, dt0, dt1, s_ty, span);
    let ds02 = b.bin(BinaryOp::Add, ds01, dt2, s_ty, span);
    let det_expr = b.bin(BinaryOp::Add, ds02, dt3, s_ty, span);
    let det = b.decl_local(&mut body, "det", s_ty, det_expr, span);

    let mut cols = Vec::with_capacity(4);
    for col_idx in 0..4usize {
        let e0 = b.sym(cof[0][col_idx], span);
        let e1 = b.sym(cof[1][col_idx], span);
        let e2 = b.sym(cof[2][col_idx], span);
        let e3 = b.sym(cof[3][col_idx], span);
        let col_num = b.compose(v_ty, vec![e0, e1, e2, e3], span);
        let det_ref = b.sym(det, span);
        let det_v = b.coerce(det_ref, Coercion::ScalarSplat(VecSize::Four), v_ty, span);
        cols.push(b.bin(BinaryOp::Div, col_num, det_v, v_ty, span));
    }

    let res = b.compose(mat_ty, cols, span);
    let ret = b.return_stmt(Some(res), span);
    body.push(ret);

    HelperFnBody {
        params: vec![(m_sym, ParamDir::In)],
        ret_ty: mat_ty,
        body,
        writes_storage: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::Severity;
    use crate::stage::Profile;
    use crate::sym::ConstValue;
    use crate::test_util::{
        BackendCheckOpts, add_expr, add_expr_at, add_global, add_main, add_stmt, add_stmt_at,
        compile_stage, empty_stage, empty_stage_with_version, validate_compiled_program,
    };

    #[test]
    fn inverse_mat2_mat3_mat4_synthesizes_helpers() {
        let mut stage = empty_stage(StageKind::Vertex);
        let mut stmts = Vec::new();
        for dim in [VecSize::Two, VecSize::Three, VecSize::Four] {
            let m_ty = stage.types.intern(Type::Matrix {
                scalar: ScalarTy::F32,
                cols: dim,
                rows: dim,
            });
            let z = add_expr(&mut stage, HirExprKind::ZeroValue, m_ty);
            let call = add_expr(
                &mut stage,
                HirExprKind::Call {
                    target: CallTarget::Builtin(BuiltinFn::Inverse),
                    args: vec![z],
                },
                m_ty,
            );
            stmts.push(add_stmt(&mut stage, HirStmtKind::Expr(call)));
        }
        add_main(&mut stage, stmts, true);

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Vertex, stage)]),
            diagnostics: Vec::new(),
        };
        let mut diags = DiagnosticBag::new(64);
        lower_builtins(&mut program, &Environment::default(), &mut diags);

        let vs = &program.stages[&StageKind::Vertex];
        assert_eq!(vs.functions.len(), 4);
        for (_, e) in vs.exprs.iter() {
            assert!(
                !matches!(
                    e.kind,
                    HirExprKind::Call {
                        target: CallTarget::Builtin(BuiltinFn::Inverse),
                        ..
                    }
                ),
                "no BuiltinFn::Inverse should remain"
            );
        }
    }

    #[test]
    fn host_snippets_reuse_shader_helpers_and_preserve_native_calls() {
        let mut stage = empty_stage(StageKind::Vertex);
        let span = Span::new(4, 20);
        let mut b = HirBuilder::new(&mut stage);
        let mat2 = b.stage.types.mat(ScalarTy::F32, VecSize::Two, VecSize::Two);
        let mat3 = b
            .stage
            .types
            .mat(ScalarTy::F32, VecSize::Three, VecSize::Three);
        let early_arg = b.zero_value(mat2, span);
        let early_call = b.builtin_call(BuiltinFn::Inverse, vec![early_arg], mat2, span);
        let early_stmt = b.stmt(HirStmtKind::Expr(early_call), span);
        add_main(&mut stage, vec![early_stmt], true);
        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Vertex, stage)]),
            diagnostics: Vec::new(),
        };
        let mut diags = DiagnosticBag::new(32);
        let mut caches = lower_builtins(&mut program, &Environment::default(), &mut diags);
        let cache = caches.get_mut(&StageKind::Vertex).unwrap();
        let stage = program.stages.get_mut(&StageKind::Vertex).unwrap();

        let mut b = HirBuilder::new(stage);
        let late_arg = b.zero_value(mat3, span);
        let late_only = b.builtin_call(BuiltinFn::Inverse, vec![late_arg], mat3, span);
        let f32_ty = b.stage.types.scalar(ScalarTy::F32);
        let one = b.const_f32(1.0, span);
        let native = b.builtin_call(BuiltinFn::Sin, vec![one], f32_ty, span);
        let native_kind = b.stage.exprs.get(native).kind.clone();
        let first_hook = b.builtin_call(BuiltinFn::Inverse, vec![early_arg], mat2, span);
        let first_stmt = b.stmt(HirStmtKind::Expr(first_hook), span);
        let second_hook = b.builtin_call(BuiltinFn::Inverse, vec![early_arg], mat2, span);
        let late_stmt = b.stmt(HirStmtKind::Expr(late_only), span);
        let native_stmt = b.stmt(HirStmtKind::Expr(native), span);
        let limits = Limits::default();
        cache.rewrite_host_snippet(stage, &[first_stmt], None, None, &limits, &mut diags);
        cache.rewrite_host_snippet(
            stage,
            &[late_stmt, native_stmt],
            Some(second_hook),
            None,
            &limits,
            &mut diags,
        );

        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert_eq!(stage.functions.len(), 3);
        let helper = |expr| match stage.exprs.get(expr).kind {
            HirExprKind::Call {
                target: CallTarget::User(helper),
                ..
            } => helper,
            ref kind => panic!("expected inverse helper call, got {kind:?}"),
        };
        assert_eq!(helper(first_hook), helper(early_call));
        assert_eq!(helper(second_hook), helper(early_call));
        assert_ne!(helper(late_only), helper(early_call));
        assert_eq!(stage.exprs.get(native).kind, native_kind);
        assert_eq!(stage.exprs.get(second_hook).span, span);
        assert_eq!(stage.exprs.get(second_hook).ty, mat2);
    }

    #[test]
    fn host_ftransform_uses_the_bound_pair_and_reports_missing_inputs() {
        let mut stage = empty_stage(StageKind::Vertex);
        let span = Span::new(4, 20);
        let mat4 = stage.types.mat(ScalarTy::F32, VecSize::Four, VecSize::Four);
        let vec4 = stage.types.vec(ScalarTy::F32, VecSize::Four);
        let mvp = add_global(
            &mut stage,
            "prepared_matrix",
            mat4,
            SymbolKind::GlobalPrivate,
        );
        let vertex = add_global(
            &mut stage,
            "prepared_vertex",
            vec4,
            SymbolKind::GlobalPrivate,
        );
        let mut b = HirBuilder::new(&mut stage);
        let prepared = b.builtin_call(BuiltinFn::Ftransform, vec![], vec4, span);
        let missing = b.builtin_call(BuiltinFn::Ftransform, vec![], vec4, span);
        let mut cache = BuiltinLowerCache::default();
        let mut diags = DiagnosticBag::new(32);
        let limits = Limits::default();
        cache.rewrite_host_snippet(
            &mut stage,
            &[],
            Some(prepared),
            Some((mvp, vertex)),
            &limits,
            &mut diags,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        let HirExprKind::Binary {
            op: BinaryOp::Mul,
            lhs,
            rhs,
        } = stage.exprs.get(prepared).kind
        else {
            panic!("expected compatibility matrix times vertex");
        };
        assert_eq!(stage.exprs.get(lhs).kind, HirExprKind::Symbol(mvp));
        assert_eq!(stage.exprs.get(rhs).kind, HirExprKind::Symbol(vertex));
        cache.rewrite_host_snippet(&mut stage, &[], Some(missing), None, &limits, &mut diags);
        let [diag] = diags.as_slice() else {
            panic!("expected one diagnostic, got {:?}", diags.as_slice());
        };
        assert_eq!(diag.code, DiagCode::UndeclaredResource);
        assert_eq!(diag.span, Some(span));
        assert!(diag.message.contains("ftransform"));
        assert_eq!(stage.globals, [mvp, vertex]);
    }

    #[test]
    fn outer_product_mod_ftransform_lowered() {
        let mut stage = empty_stage(StageKind::Vertex);
        let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
        let vec2_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let vec3_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Three,
        });
        let vec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let mat2x3_ty = stage.types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Two,
            rows: VecSize::Three,
        });

        let c = add_expr(&mut stage, HirExprKind::ZeroValue, vec3_ty);
        let r = add_expr(&mut stage, HirExprKind::ZeroValue, vec2_ty);
        let outer = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::OuterProduct),
                args: vec![c, r],
            },
            mat2x3_ty,
        );
        let mx = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(5.5)), f32_ty);
        let my = add_expr(&mut stage, HirExprKind::Const(ConstValue::F32(2.0)), f32_ty);
        let mod_call = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Mod),
                args: vec![mx, my],
            },
            f32_ty,
        );
        let ftr = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Ftransform),
                args: Vec::new(),
            },
            vec4_ty,
        );

        let s1 = add_stmt(&mut stage, HirStmtKind::Expr(outer));
        let s2 = add_stmt(&mut stage, HirStmtKind::Expr(mod_call));
        let s3 = add_stmt(&mut stage, HirStmtKind::Expr(ftr));
        add_main(&mut stage, vec![s1, s2, s3], true);

        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Vertex, stage)]),
            diagnostics: Vec::new(),
        };
        let mut diags = DiagnosticBag::new(64);
        lower_builtins(&mut program, &Environment::default(), &mut diags);

        let vs = &program.stages[&StageKind::Vertex];
        assert!(matches!(
            vs.exprs.get(outer).kind,
            HirExprKind::Compose { ref components, .. } if components.len() == 2
        ));
        assert!(matches!(
            vs.exprs.get(mod_call).kind,
            HirExprKind::Binary {
                op: BinaryOp::Sub,
                ..
            }
        ));
        assert!(matches!(
            vs.exprs.get(ftr).kind,
            HirExprKind::Binary {
                op: BinaryOp::Mul,
                ..
            }
        ));
    }

    #[test]
    fn mod_and_noise_distinguish_shared_reads_from_effect_free_math() {
        let mut stage = empty_stage_with_version(StageKind::Compute, 460, Profile::Core);
        let ty = stage.types.scalar(ScalarTy::F32);
        let shared = add_global(&mut stage, "shared_value", ty, SymbolKind::WorkgroupShared);
        let mut b = HirBuilder::new(&mut stage);
        let span = Span::SYNTHETIC;
        let read = b.sym(shared, span);
        let one = b.const_f32(1.0, span);
        let sin = b.builtin_call(BuiltinFn::Sin, vec![one], ty, span);
        let shared_mod = b.builtin_call(BuiltinFn::Mod, vec![read, one], ty, span);
        let pure_mod = b.builtin_call(BuiltinFn::Mod, vec![sin, one], ty, span);
        let shared_noise = b.builtin_call(BuiltinFn::Noise1, vec![read], ty, span);
        let pure_noise = b.builtin_call(BuiltinFn::Noise1, vec![sin], ty, span);
        let increment = b.unary(UnaryOp::PreInc, read, ty, span);
        let increment_noise = b.builtin_call(BuiltinFn::Noise1, vec![increment], ty, span);
        let body = [
            shared_mod,
            pure_mod,
            shared_noise,
            pure_noise,
            increment_noise,
        ]
        .map(|expr| add_stmt(&mut stage, HirStmtKind::Expr(expr)));
        add_main(&mut stage, body.to_vec(), true);

        let mut diags = DiagnosticBag::new(64);
        lower_stage_builtins(&mut stage, &mut diags);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        assert!(matches!(
            stage.exprs.get(shared_mod).kind,
            HirExprKind::Call {
                target: CallTarget::User(_),
                ref args,
            } if args.as_slice() == [read, one]
        ));
        assert!(matches!(
            stage.exprs.get(pure_mod).kind,
            HirExprKind::Binary {
                op: BinaryOp::Sub,
                ..
            }
        ));
        assert!(matches!(
            stage.exprs.get(shared_noise).kind,
            HirExprKind::Sequence(ref items)
                if items.len() == 2
                    && items[0] == read
                    && stage.exprs.get(items[1]).kind == HirExprKind::ZeroValue
        ));
        assert_eq!(stage.exprs.get(pure_noise).kind, HirExprKind::ZeroValue);
        assert!(matches!(
            stage.exprs.get(increment_noise).kind,
            HirExprKind::Sequence(ref items)
                if items.len() == 2
                    && items[0] == increment
                    && stage.exprs.get(items[1]).kind == HirExprKind::ZeroValue
                    && stage.exprs.get(items[1]).ty == ty
        ));
    }

    #[test]
    fn unsupported_pack_double_and_interpolate_builtins_emit_errors() {
        for (builtin, needle) in [
            (BuiltinFn::PackDouble2x32, "packDouble2x32"),
            (BuiltinFn::UnpackDouble2x32, "unpackDouble2x32"),
            (BuiltinFn::InterpolateAtCentroid, "interpolateAtCentroid"),
            (BuiltinFn::InterpolateAtSample, "interpolateAtSample"),
            (BuiltinFn::InterpolateAtOffset, "interpolateAtOffset"),
        ] {
            let mut stage = empty_stage(StageKind::Fragment);
            let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
            let arg = add_expr_at(
                &mut stage,
                HirExprKind::ZeroValue,
                f32_ty,
                Span::new(10, 14),
            );
            let call = add_expr_at(
                &mut stage,
                HirExprKind::Call {
                    target: CallTarget::Builtin(builtin),
                    args: vec![arg],
                },
                f32_ty,
                Span::new(4, 20),
            );
            let stmt = add_stmt_at(&mut stage, HirStmtKind::Expr(call), Span::new(4, 21));
            add_main(&mut stage, vec![stmt], true);
            let mut late_diags = DiagnosticBag::new(64);
            BuiltinLowerCache::default().rewrite_host_snippet(
                &mut stage,
                &[stmt],
                Some(call),
                None,
                &Limits::default(),
                &mut late_diags,
            );
            let mut program = TypedProgram {
                stages: BTreeMap::from([(StageKind::Fragment, stage)]),
                diagnostics: Vec::new(),
            };
            let mut diags = DiagnosticBag::new(64);
            lower_builtins(&mut program, &Environment::default(), &mut diags);
            for bag in [&diags, &late_diags] {
                let [diag] = bag.as_slice() else {
                    panic!(
                        "expected one diagnostic for {needle}, got {:?}",
                        bag.as_slice()
                    );
                };
                assert_eq!(diag.severity, Severity::Error);
                assert_eq!(diag.code, DiagCode::UnsupportedFeature);
                assert!(diag.message.contains(needle), "{:?}", diag.message);
                assert_eq!(diag.span, Some(Span::new(4, 20)));
            }
        }
    }

    #[test]
    fn noise_version_gating_and_depth_cap_emit_errors() {
        for (version_num, expect_err) in [(330u32, true), (450u32, false)] {
            let mut stage = empty_stage(StageKind::Fragment);
            stage.version.number = version_num;
            let f32_ty = stage.types.intern(Type::Scalar(ScalarTy::F32));
            let arg = add_expr_at(
                &mut stage,
                HirExprKind::Const(ConstValue::F32(1.0)),
                f32_ty,
                Span::new(1, 4),
            );
            let call = add_expr_at(
                &mut stage,
                HirExprKind::Call {
                    target: CallTarget::Builtin(BuiltinFn::Noise1),
                    args: vec![arg],
                },
                f32_ty,
                Span::new(0, 10),
            );
            let stmt = add_stmt_at(&mut stage, HirStmtKind::Expr(call), Span::new(0, 11));
            add_main(&mut stage, vec![stmt], true);
            let mut program = TypedProgram {
                stages: BTreeMap::from([(StageKind::Fragment, stage)]),
                diagnostics: Vec::new(),
            };
            let mut diags = DiagnosticBag::new(64);
            lower_builtins(&mut program, &Environment::default(), &mut diags);
            if expect_err {
                assert!(
                    diags
                        .as_slice()
                        .iter()
                        .any(|d| d.code == DiagCode::UnsupportedFeature),
                    "{:?}",
                    diags.as_slice()
                );
            } else {
                assert!(!diags.has_errors(), "{:?}", diags.as_slice());
                assert_eq!(
                    program.stages[&StageKind::Fragment].exprs.get(call).kind,
                    HirExprKind::ZeroValue
                );
            }
        }

        // Deeply nested statement blocks exceed MAX_WALK_DEPTH and emit ParseDepthExceeded.
        {
            let mut stage = empty_stage(StageKind::Fragment);
            let mut cur = add_stmt_at(&mut stage, HirStmtKind::Block(Vec::new()), Span::new(5, 6));
            for _ in 0..(MAX_WALK_DEPTH + 4) {
                cur = add_stmt_at(&mut stage, HirStmtKind::Block(vec![cur]), Span::new(1, 2));
            }
            add_main(&mut stage, vec![cur], true);
            let mut program = TypedProgram {
                stages: BTreeMap::from([(StageKind::Fragment, stage)]),
                diagnostics: Vec::new(),
            };
            let mut diags = DiagnosticBag::new(64);
            lower_builtins(&mut program, &Environment::default(), &mut diags);
            assert!(
                diags
                    .as_slice()
                    .iter()
                    .any(|d| d.code == DiagCode::ParseDepthExceeded
                        && d.span == Some(Span::new(1, 2))),
                "{:?}",
                diags.as_slice()
            );
        }

        // Cloning an overly deep expression tree also reports ParseDepthExceeded.
        let mut stage = empty_stage(StageKind::Fragment);
        let f32_ty = stage.types.scalar(ScalarTy::F32);
        let mut deep = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::F32(1.0)),
            f32_ty,
            Span::new(5, 6),
        );
        for _ in 0..(MAX_WALK_DEPTH + 4) {
            deep = add_expr_at(
                &mut stage,
                HirExprKind::Unary {
                    op: UnaryOp::Neg,
                    operand: deep,
                },
                f32_ty,
                Span::new(1, 2),
            );
        }
        let y = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::F32(2.0)),
            f32_ty,
            Span::new(7, 8),
        );
        let err = build_mod_inline(
            &mut HirBuilder::new(&mut stage),
            deep,
            y,
            f32_ty,
            Span::new(0, 9),
        )
        .expect_err("deep clone should fail with DepthExceeded");
        let mut diags = DiagnosticBag::new(64);
        err.report_for_stage(&stage, Some(PASS_NAME), None, &mut diags);
        err.report_for_stage(&stage, Some(PASS_NAME), None, &mut diags);
        assert_eq!(diags.as_slice().len(), 1);
        assert!(
            diags
                .as_slice()
                .iter()
                .any(|d| d.code == DiagCode::ParseDepthExceeded && d.span == Some(Span::new(1, 2))),
            "{:?}",
            diags.as_slice()
        );
    }

    #[test]
    fn clone_expr_deep_clones_call_children_independently() {
        let mut stage = empty_stage(StageKind::Fragment);
        let f32_ty = stage.types.scalar(ScalarTy::F32);
        let orig_arg = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::F32(1.0)),
            f32_ty,
            Span::new(4, 7),
        );
        let orig_call = add_expr_at(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::Sin),
                args: vec![orig_arg],
            },
            f32_ty,
            Span::new(0, 8),
        );
        let y = add_expr_at(
            &mut stage,
            HirExprKind::Const(ConstValue::F32(2.0)),
            f32_ty,
            Span::new(10, 13),
        );
        let lowered = build_mod_inline(
            &mut HirBuilder::new(&mut stage),
            orig_call,
            y,
            f32_ty,
            Span::SYNTHETIC,
        )
        .expect("cloning Call expression must succeed");
        let HirExprKind::Binary {
            op: BinaryOp::Sub,
            lhs: cloned_call,
            ..
        } = lowered
        else {
            panic!("expected Sub binary from build_mod_inline");
        };
        assert_ne!(cloned_call, orig_call);
        let cloned_arg = match &stage.exprs.get(cloned_call).kind {
            HirExprKind::Call { args, .. } => args[0],
            other => panic!("expected cloned Call, got {other:?}"),
        };
        assert_ne!(cloned_arg, orig_arg);
        stage.exprs.get_mut(cloned_arg).kind = HirExprKind::Const(ConstValue::F32(99.0));
        assert_eq!(
            stage.exprs.get(orig_arg).kind,
            HirExprKind::Const(ConstValue::F32(1.0))
        );
    }

    #[test]
    fn subgroup_ballot_prefix_bit_counts_lower_via_invocation_id() {
        let mut stage = empty_stage(StageKind::Compute);
        let u32_ty = stage.types.intern(Type::Scalar(ScalarTy::U32));
        let uvec4_ty = stage.types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Four,
        });
        let b = add_expr(&mut stage, HirExprKind::ZeroValue, uvec4_ty);
        let inc = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::SubgroupBallotInclusiveBitCount),
                args: vec![b],
            },
            u32_ty,
        );
        let exc = add_expr(
            &mut stage,
            HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::SubgroupBallotExclusiveBitCount),
                args: vec![b],
            },
            u32_ty,
        );
        let s1 = add_stmt(&mut stage, HirStmtKind::Expr(inc));
        let s2 = add_stmt(&mut stage, HirStmtKind::Expr(exc));
        add_main(&mut stage, vec![s1, s2], true);
        let mut program = TypedProgram {
            stages: BTreeMap::from([(StageKind::Compute, stage)]),
            diagnostics: Vec::new(),
        };
        let mut diags = DiagnosticBag::new(64);
        lower_builtins(&mut program, &Environment::default(), &mut diags);
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        let cs = &program.stages[&StageKind::Compute];
        for expr in [inc, exc] {
            let HirExprKind::Call {
                target: CallTarget::User(helper),
                ..
            } = cs.exprs.get(expr).kind
            else {
                panic!("expected a prefix count helper");
            };
            let helper = cs.functions.get(helper);
            let HirStmtKind::Return(Some(count)) = cs.stmts.get(helper.body[0]).kind else {
                panic!("expected the helper to return its count");
            };
            let HirExprKind::Call {
                target: CallTarget::Builtin(BuiltinFn::SubgroupBallotBitCount),
                args,
            } = &cs.exprs.get(count).kind
            else {
                panic!("expected popcount of the masked ballot");
            };
            let [masked] = args.as_slice() else {
                panic!("expected one masked ballot operand");
            };
            let HirExprKind::Binary {
                op: BinaryOp::BitAnd,
                lhs,
                rhs,
            } = cs.exprs.get(*masked).kind
            else {
                panic!("expected a vector bitwise mask");
            };
            assert_eq!(
                cs.exprs.get(lhs).kind,
                HirExprKind::Symbol(helper.params[0])
            );
            assert_eq!(cs.exprs.get(*masked).ty, uvec4_ty);
            assert_eq!(cs.exprs.get(rhs).ty, uvec4_ty);
        }
        assert!(
            cs.symbols
                .symbols
                .iter()
                .any(|(_, s)| { s.kind == SymbolKind::Builtin(BuiltinVar::SubgroupInvocationId) })
        );
    }

    #[test]
    fn trinary_minmax_emit_each_operand_once_in_order() {
        let src = r#"#version 450
layout(local_size_x = 1) in;
layout(std430, set = 0, binding = 0) buffer Out { uint out_bits[4]; };
float next_a() { out_bits[3]++; return float(out_bits[3]); }
float next_b() { out_bits[3]++; return float(out_bits[3]); }
float next_c() { out_bits[3]++; return float(out_bits[3]); }
void write_trinary_results() {
    float a = min3(next_a(), next_b(), next_c());
    ivec2 b = max3(ivec2(next_a()), ivec2(next_b()), ivec2(next_c()));
    uvec3 c = mid3(uvec3(next_a()), uvec3(next_b()), uvec3(next_c()));
    out_bits[0] = floatBitsToUint(a);
    out_bits[1] = uint(b.y);
    out_bits[2] = c.z;
}
void main() { write_trinary_results(); }
"#;
        let compiled = compile_stage(
            StageKind::Compute,
            "trinary.comp",
            src,
            &Environment::default(),
            &Limits::default(),
        );
        let module = &compiled.stages[&StageKind::Compute].module;
        let (_, writer) = module
            .functions
            .iter()
            .find(|(_, f)| f.name.as_deref() == Some("write_trinary_results"))
            .expect("expected function that evaluates the trinary built-ins");
        let operand_calls: Vec<_> = writer
            .body
            .iter()
            .filter_map(|stmt| {
                let naga::Statement::Call { function, .. } = stmt else {
                    return None;
                };
                module.functions[*function]
                    .name
                    .as_deref()
                    .filter(|name| name.starts_with("next_"))
            })
            .collect();
        assert_eq!(operand_calls, ["next_a", "next_b", "next_c"].repeat(3));
        let _ = validate_compiled_program(&compiled, BackendCheckOpts::default());
    }

    #[test]
    fn modf_passes_through_and_validates_all_backends() {
        let src = r#"#version 450
layout(local_size_x = 1) in;
layout(std430, set = 0, binding = 0) readonly buffer In { uint in_bits[4]; };
layout(std430, set = 0, binding = 1) buffer Out { uint out_bits[6]; };
void main() {
    float ip;
    float fp = modf(uintBitsToFloat(in_bits[0]), ip);
    vec2 v = vec2(uintBitsToFloat(in_bits[1]), uintBitsToFloat(in_bits[2]));
    vec2 iv;
    vec2 fv = modf(v, iv);
    out_bits[0] = floatBitsToUint(fp);
    out_bits[1] = floatBitsToUint(ip);
    out_bits[2] = floatBitsToUint(fv.x);
    out_bits[3] = floatBitsToUint(fv.y);
    out_bits[4] = floatBitsToUint(iv.x);
    out_bits[5] = floatBitsToUint(iv.y);
}
"#;
        let compiled = compile_stage(
            StageKind::Compute,
            "modf.comp",
            src,
            &Environment::default(),
            &Limits::default(),
        );
        let outputs = validate_compiled_program(&compiled, BackendCheckOpts::default());
        let wgsl = outputs[&StageKind::Compute].wgsl.as_deref().unwrap();
        assert!(
            wgsl.contains("modf("),
            "expected native Naga modf in WGSL:\n{wgsl}"
        );
    }

    #[test]
    fn pack_and_unpack_half_lower_without_float16_capability() {
        let src = r#"#version 450
layout(local_size_x = 1) in;
layout(std430, set = 0, binding = 0) readonly buffer In { uint in_bits[3]; };
layout(std430, set = 0, binding = 1) buffer Out { uint out_bits[3]; };
void main() {
    vec2 v = vec2(uintBitsToFloat(in_bits[0]), uintBitsToFloat(in_bits[1]));
    uint p = packHalf2x16(v);
    vec2 u = unpackHalf2x16(in_bits[2]);
    out_bits[0] = p;
    out_bits[1] = floatBitsToUint(u.x);
    out_bits[2] = floatBitsToUint(u.y);
}
"#;
        let compiled = compile_stage(
            StageKind::Compute,
            "half.comp",
            src,
            &Environment::default(),
            &Limits::default(),
        );
        let outputs = validate_compiled_program(&compiled, BackendCheckOpts::default());
        let wgsl = outputs[&StageKind::Compute].wgsl.as_deref().unwrap();
        assert!(
            wgsl.contains("_pack_half_2x16_") && wgsl.contains("_unpack_half_2x16_"),
            "expected integer half helpers in WGSL:\n{wgsl}"
        );
    }

    #[test]
    fn inverse_mat3_and_mat4_validate_all_backends() {
        let src = r#"#version 450
layout(local_size_x = 1) in;
layout(std430, set = 0, binding = 0) readonly buffer In { uint in_bits[4]; };
layout(std430, set = 0, binding = 1) buffer Out { uint out_bits[25]; };
void main() {
    float a = uintBitsToFloat(in_bits[0]);
    float b = uintBitsToFloat(in_bits[1]);
    float c = uintBitsToFloat(in_bits[2]);
    float d = uintBitsToFloat(in_bits[3]);
    mat3 m3 = inverse(mat3(b, 1.0, 0.0, -1.0, d, b, a, -a, c));
    mat4 m4 = inverse(mat4(d, a, 0.0, 0.0, a, b, 0.0, 0.0, 0.0, 0.0, c, a, 0.0, 0.0, a, b));
    uint k = 0u;
    for (int col = 0; col < 3; col++)
        for (int row = 0; row < 3; row++)
            out_bits[k++] = floatBitsToUint(m3[col][row]);
    for (int col = 0; col < 4; col++)
        for (int row = 0; row < 4; row++)
            out_bits[k++] = floatBitsToUint(m4[col][row]);
}
"#;
        let compiled = compile_stage(
            StageKind::Compute,
            "inv.comp",
            src,
            &Environment::default(),
            &Limits::default(),
        );
        let _ = validate_compiled_program(&compiled, BackendCheckOpts::default());
    }
}
