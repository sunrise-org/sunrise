use crate::ast::ParamDir;
use crate::diag::{DiagCode, DiagnosticBag};
use crate::hir::{CallTarget, Coercion, HirFuncId};
use crate::sema::builtins::BuiltinOverload;
use crate::span::{SourceMap, Span};
use crate::stage::StageKind;
use crate::sym::FuncSigId;
use crate::types::{
    ArraySize, ImageDim, SampledKind, ScalarTy, Type, TypeArena, TypeEqOpts, TypeId,
};

const MAX_TYPE_MATCH_DEPTH: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OverloadCandidate {
    User {
        func_id: HirFuncId,
        sig_id: FuncSigId,
        params: Vec<(TypeId, ParamDir)>,
        ret_ty: TypeId,
    },
    Builtin(BuiltinOverload),
}

impl OverloadCandidate {
    fn param_count(&self) -> usize {
        match self {
            Self::User { params, .. } => params.len(),
            Self::Builtin(b) => b.params.len(),
        }
    }

    fn param_at(&self, index: usize) -> Option<(TypeId, ParamDir)> {
        match self {
            Self::User { params, .. } => params.get(index).copied(),
            Self::Builtin(b) => b.params.get(index).map(|p| (p.ty, p.dir)),
        }
    }

    fn ret_ty(&self) -> TypeId {
        match self {
            Self::User { ret_ty, .. } => *ret_ty,
            Self::Builtin(b) => b.ret_ty,
        }
    }

    fn target(&self) -> CallTarget {
        match self {
            Self::User { func_id, .. } => CallTarget::User(*func_id),
            Self::Builtin(b) => CallTarget::Builtin(b.builtin),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedOverload {
    pub target: CallTarget,
    pub ret_ty: TypeId,
    pub param_dirs: Vec<ParamDir>,
    pub arg_coercions: Vec<Option<Coercion>>,
    pub param_tys: Vec<TypeId>,
    pub candidate_index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArgMatch {
    Exact,
    Convert(Coercion),
}

struct ViableCandidate<'a> {
    candidate: &'a OverloadCandidate,
    candidate_index: usize,
    arg_matches: Vec<ArgMatch>,
}

// WARN(spec-reading): applies full widening table (scalars, same-len vecs, f32->f64 mats) regardless of #version, GLSL 4.60 §4.1.10
pub(crate) fn implicit_conversion(from: TypeId, to: TypeId, types: &TypeArena) -> Option<Coercion> {
    if from == to || from.index() >= types.len() || to.index() >= types.len() {
        return None;
    }
    let from_ty = types.get(from);
    let to_ty = types.get(to);
    if from_ty.is_scalar() && to_ty.is_scalar() {
        return scalar_implicit_conversion(from_ty.scalar()?, to_ty.scalar()?);
    }
    if let (Some(nf), Some(nt)) = (from_ty.vec_size(), to_ty.vec_size())
        && nf == nt
    {
        return scalar_implicit_conversion(from_ty.scalar()?, to_ty.scalar()?);
    }
    if let (Some((ScalarTy::F32, cf, rf)), Some((ScalarTy::F64, ct, rt))) =
        (from_ty.matrix_dims(), to_ty.matrix_dims())
        && cf == ct
        && rf == rt
    {
        return Some(Coercion::FloatToDouble);
    }
    None
}

pub(crate) fn resolve_overload(
    name: &str,
    arg_types: &[TypeId],
    candidates: &[OverloadCandidate],
    types: &TypeArena,
    span: Span,
    source_map: Option<&SourceMap>,
    stage: StageKind,
    diags: &mut DiagnosticBag,
) -> Option<ResolvedOverload> {
    let mut viable: Vec<ViableCandidate<'_>> = Vec::new();

    for (candidate_index, candidate) in candidates.iter().enumerate() {
        if !matches!(candidate, OverloadCandidate::User { .. }) {
            continue;
        }
        if viable
            .iter()
            .any(|v| is_duplicate_candidate(v.candidate, candidate, types))
        {
            continue;
        }
        if let Some(arg_matches) = match_candidate(candidate, arg_types, types) {
            viable.push(ViableCandidate {
                candidate,
                candidate_index,
                arg_matches,
            });
        }
    }

    let user_count = viable.len();

    for (candidate_index, candidate) in candidates.iter().enumerate() {
        if !matches!(candidate, OverloadCandidate::Builtin(_)) {
            continue;
        }
        // WARN(spec-reading): viable user overload with identical param types shadows built-in instead of redefining error, GLSL 4.60 §8
        if viable
            .iter()
            .take(user_count)
            .any(|v| same_param_types(v.candidate, candidate, types))
        {
            continue;
        }
        if viable
            .iter()
            .skip(user_count)
            .any(|v| is_duplicate_candidate(v.candidate, candidate, types))
        {
            continue;
        }
        if let Some(arg_matches) = match_candidate(candidate, arg_types, types) {
            viable.push(ViableCandidate {
                candidate,
                candidate_index,
                arg_matches,
            });
        }
    }

    if viable.is_empty() {
        let sig = format_type_list(arg_types, types);
        diags.error(
            DiagCode::NoMatchingOverload,
            Some(stage),
            source_map,
            Some(span),
            format!("no matching overload for '{name}' with argument types ({sig})"),
        );
        return None;
    }

    let Some(best_idx) = select_best_candidate(&viable) else {
        let sig = format_type_list(arg_types, types);
        diags.error(
            DiagCode::AmbiguousOverload,
            Some(stage),
            source_map,
            Some(span),
            format!("ambiguous overload for '{name}' with argument types ({sig})"),
        );
        return None;
    };

    let winner = viable.get(best_idx)?;
    let mut param_dirs = Vec::with_capacity(arg_types.len());
    let mut param_tys = Vec::with_capacity(arg_types.len());
    for i in 0..arg_types.len() {
        let (ty, dir) = winner.candidate.param_at(i)?;
        param_dirs.push(dir);
        param_tys.push(ty);
    }
    let arg_coercions = winner
        .arg_matches
        .iter()
        .map(|m| match *m {
            ArgMatch::Exact => None,
            ArgMatch::Convert(c) => Some(c),
        })
        .collect();

    Some(ResolvedOverload {
        target: winner.candidate.target(),
        ret_ty: winner.candidate.ret_ty(),
        param_dirs,
        arg_coercions,
        param_tys,
        candidate_index: winner.candidate_index,
    })
}

fn scalar_implicit_conversion(from: ScalarTy, to: ScalarTy) -> Option<Coercion> {
    match (from, to) {
        (ScalarTy::I32, ScalarTy::U32) => Some(Coercion::IntToUint),
        (ScalarTy::I32, ScalarTy::F32) => Some(Coercion::IntToFloat),
        (ScalarTy::U32, ScalarTy::F32) => Some(Coercion::UintToFloat),
        (ScalarTy::F32, ScalarTy::F64) => Some(Coercion::FloatToDouble),
        (ScalarTy::I32, ScalarTy::F64) => Some(Coercion::IntToDouble),
        (ScalarTy::U32, ScalarTy::F64) => Some(Coercion::UintToDouble),
        _ => None,
    }
}

fn match_candidate(
    candidate: &OverloadCandidate,
    arg_types: &[TypeId],
    types: &TypeArena,
) -> Option<Vec<ArgMatch>> {
    if candidate.param_count() != arg_types.len() {
        return None;
    }
    let mut arg_matches = Vec::with_capacity(arg_types.len());
    for (i, &arg_ty) in arg_types.iter().enumerate() {
        if matches!(types.get(arg_ty), Type::Void) {
            return None;
        }
        let (param_ty, dir) = candidate.param_at(i)?;
        if matches!(types.get(param_ty), Type::Void) {
            return None;
        }
        let m = match_argument(arg_ty, param_ty, dir, types)?;
        arg_matches.push(m);
    }
    Some(arg_matches)
}

fn match_argument(
    arg_ty: TypeId,
    param_ty: TypeId,
    dir: ParamDir,
    types: &TypeArena,
) -> Option<ArgMatch> {
    // WARN(spec-reading): exact match ignores array stride, struct layout, and image format/access while requiring nominal struct names, GLSL 4.60 §4.1.8, §4.1.9, §4.4.6.2, §4.10
    if TypeArena::types_equal_with(
        types,
        arg_ty,
        types,
        param_ty,
        TypeEqOpts::EXACT_SAME_STAGE,
        MAX_TYPE_MATCH_DEPTH,
    ) {
        return Some(ArgMatch::Exact);
    }
    // WARN(spec-reading): in converts arg->param, out converts param->arg, inout requires exact match, GLSL 4.60 §6.1, §6.1.1
    match dir {
        ParamDir::In => implicit_conversion(arg_ty, param_ty, types).map(ArgMatch::Convert),
        ParamDir::Out => implicit_conversion(param_ty, arg_ty, types).map(ArgMatch::Convert),
        ParamDir::InOut => None,
    }
}

// WARN(spec-reading): exact > float->double > int/uint->float > int/uint->double; int->uint is incomparable with float/double, GLSL 4.60 §6.1
fn is_better_arg(a: ArgMatch, b: ArgMatch) -> bool {
    match (a, b) {
        (ArgMatch::Exact, ArgMatch::Convert(_)) => true,
        (ArgMatch::Convert(Coercion::FloatToDouble), ArgMatch::Convert(other))
            if other != Coercion::FloatToDouble =>
        {
            true
        }
        (
            ArgMatch::Convert(Coercion::IntToFloat | Coercion::UintToFloat),
            ArgMatch::Convert(Coercion::IntToDouble | Coercion::UintToDouble),
        ) => true,
        _ => false,
    }
}

fn is_better_candidate(a: &ViableCandidate<'_>, b: &ViableCandidate<'_>) -> bool {
    let mut any_better = false;
    for (&ma, &mb) in a.arg_matches.iter().zip(b.arg_matches.iter()) {
        if is_better_arg(mb, ma) {
            return false;
        }
        if is_better_arg(ma, mb) {
            any_better = true;
        }
    }
    any_better
}

// WARN(spec-reading): winner must beat every other viable candidate (no transitivity assumed); ties/cycles emit AmbiguousOverload, GLSL 4.60 §6.1
fn select_best_candidate(viable: &[ViableCandidate<'_>]) -> Option<usize> {
    let first = viable.first()?;
    if viable.len() == 1 {
        return Some(0);
    }
    let mut best_idx = 0;
    let mut best = first;
    for (i, cand) in viable.iter().enumerate().skip(1) {
        if !is_better_candidate(best, cand) {
            best_idx = i;
            best = cand;
        }
    }
    for (i, other) in viable.iter().enumerate() {
        if i != best_idx && !is_better_candidate(best, other) {
            return None;
        }
    }
    Some(best_idx)
}

fn same_param_types(a: &OverloadCandidate, b: &OverloadCandidate, types: &TypeArena) -> bool {
    let n = a.param_count();
    if n != b.param_count() {
        return false;
    }
    for i in 0..n {
        let (Some((ta, _)), Some((tb, _))) = (a.param_at(i), b.param_at(i)) else {
            return false;
        };
        if !TypeArena::types_equal_with(
            types,
            ta,
            types,
            tb,
            TypeEqOpts::EXACT_SAME_STAGE,
            MAX_TYPE_MATCH_DEPTH,
        ) {
            return false;
        }
    }
    true
}

fn is_duplicate_candidate(a: &OverloadCandidate, b: &OverloadCandidate, types: &TypeArena) -> bool {
    match (a, b) {
        (
            OverloadCandidate::User { func_id: fa, .. },
            OverloadCandidate::User { func_id: fb, .. },
        ) => fa == fb,
        (OverloadCandidate::Builtin(ba), OverloadCandidate::Builtin(bb)) => {
            if ba.builtin != bb.builtin
                || !TypeArena::types_equal_with(
                    types,
                    ba.ret_ty,
                    types,
                    bb.ret_ty,
                    TypeEqOpts::EXACT_SAME_STAGE,
                    MAX_TYPE_MATCH_DEPTH,
                )
                || ba.params.len() != bb.params.len()
            {
                return false;
            }
            ba.params.iter().zip(bb.params.iter()).all(|(pa, pb)| {
                pa.dir == pb.dir
                    && TypeArena::types_equal_with(
                        types,
                        pa.ty,
                        types,
                        pb.ty,
                        TypeEqOpts::EXACT_SAME_STAGE,
                        MAX_TYPE_MATCH_DEPTH,
                    )
            })
        }
        _ => false,
    }
}

fn format_type_list(arg_types: &[TypeId], types: &TypeArena) -> String {
    let mut out = String::new();
    for (i, &ty) in arg_types.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        format_type_into(ty, types, 0, &mut out);
    }
    out
}

fn format_type_into(ty: TypeId, types: &TypeArena, depth: usize, out: &mut String) {
    if depth >= MAX_TYPE_MATCH_DEPTH {
        out.push_str("...");
        return;
    }
    match types.get(ty) {
        Type::Void => out.push_str("void"),
        Type::Scalar(s) => out.push_str(scalar_name(*s)),
        Type::Vector { scalar, size } => {
            out.push_str(vec_prefix(*scalar));
            out.push_str("vec");
            out.push_str(&size.count().to_string());
        }
        Type::Matrix { scalar, cols, rows } => {
            if *scalar == ScalarTy::F64 {
                out.push('d');
            }
            out.push_str("mat");
            out.push_str(&cols.count().to_string());
            if cols != rows {
                out.push('x');
                out.push_str(&rows.count().to_string());
            }
        }
        Type::Array { elem, size, .. } => {
            format_type_into(*elem, types, depth + 1, out);
            out.push('[');
            if let ArraySize::Constant(n) = size {
                out.push_str(&n.to_string());
            }
            out.push(']');
        }
        Type::Struct(def) => {
            out.push_str(def.name.as_deref().unwrap_or("<anonymous struct>"));
        }
        Type::CombinedSampler {
            dim,
            arrayed,
            multisampled,
            shadow,
            kind,
        } => {
            out.push_str(sampled_kind_prefix(*kind));
            out.push_str("sampler");
            push_image_suffix(*dim, *arrayed, *multisampled, *shadow, out);
        }
        Type::Texture {
            dim,
            arrayed,
            multisampled,
            depth,
            kind,
        } => {
            out.push_str(sampled_kind_prefix(*kind));
            out.push_str("texture");
            push_image_suffix(*dim, *arrayed, *multisampled, *depth, out);
        }
        Type::SamplerObject { comparison } => {
            out.push_str(if *comparison {
                "samplerShadow"
            } else {
                "sampler"
            });
        }
        Type::Image {
            dim,
            arrayed,
            multisampled,
            kind,
            ..
        } => {
            out.push_str(sampled_kind_prefix(*kind));
            out.push_str("image");
            push_image_suffix(*dim, *arrayed, *multisampled, false, out);
        }
        Type::Atomic(s) => {
            out.push_str("atomic_");
            out.push_str(scalar_name(*s));
        }
    }
}

fn scalar_name(scalar: ScalarTy) -> &'static str {
    match scalar {
        ScalarTy::Bool => "bool",
        ScalarTy::I32 => "int",
        ScalarTy::U32 => "uint",
        ScalarTy::F32 => "float",
        ScalarTy::F64 => "double",
    }
}

fn vec_prefix(scalar: ScalarTy) -> &'static str {
    match scalar {
        ScalarTy::Bool => "b",
        ScalarTy::I32 => "i",
        ScalarTy::U32 => "u",
        ScalarTy::F32 => "",
        ScalarTy::F64 => "d",
    }
}

fn sampled_kind_prefix(kind: SampledKind) -> &'static str {
    match kind {
        SampledKind::Float => "",
        SampledKind::Sint => "i",
        SampledKind::Uint => "u",
    }
}

fn push_image_suffix(
    dim: ImageDim,
    arrayed: bool,
    multisampled: bool,
    shadow: bool,
    out: &mut String,
) {
    out.push_str(match dim {
        ImageDim::D1 => "1D",
        ImageDim::D2 => "2D",
        ImageDim::D3 => "3D",
        ImageDim::Cube => "Cube",
        ImageDim::Rect => "2DRect",
        ImageDim::Buffer => "Buffer",
    });
    if multisampled {
        out.push_str("MS");
    }
    if arrayed {
        out.push_str("Array");
    }
    if shadow {
        out.push_str("Shadow");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sema::builtins::BuiltinParam;
    use crate::sym::BuiltinFn;
    use crate::test_util::{make_field, make_source_map};
    use crate::types::{ImageFormat, LayoutRule, StorageAccess, StructDef, VecSize};

    struct TestTypes {
        arena: TypeArena,
        void_ty: TypeId,
        bool_ty: TypeId,
        i32_ty: TypeId,
        u32_ty: TypeId,
        f32_ty: TypeId,
        f64_ty: TypeId,
        bvec3_ty: TypeId,
        ivec2_ty: TypeId,
        ivec3_ty: TypeId,
        uvec3_ty: TypeId,
        vec2_ty: TypeId,
        vec3_ty: TypeId,
        dvec3_ty: TypeId,
        mat2x3_ty: TypeId,
        mat3x2_ty: TypeId,
        dmat2x3_ty: TypeId,
    }

    impl TestTypes {
        fn new() -> Self {
            let mut arena = TypeArena::new();
            let void_ty = arena.intern(Type::Void);
            let bool_ty = arena.scalar(ScalarTy::Bool);
            let i32_ty = arena.scalar(ScalarTy::I32);
            let u32_ty = arena.scalar(ScalarTy::U32);
            let f32_ty = arena.scalar(ScalarTy::F32);
            let f64_ty = arena.scalar(ScalarTy::F64);
            let bvec3_ty = arena.vec(ScalarTy::Bool, VecSize::Three);
            let ivec2_ty = arena.vec(ScalarTy::I32, VecSize::Two);
            let ivec3_ty = arena.vec(ScalarTy::I32, VecSize::Three);
            let uvec3_ty = arena.vec(ScalarTy::U32, VecSize::Three);
            let vec2_ty = arena.vec(ScalarTy::F32, VecSize::Two);
            let vec3_ty = arena.vec(ScalarTy::F32, VecSize::Three);
            let dvec3_ty = arena.vec(ScalarTy::F64, VecSize::Three);
            let mat2x3_ty = arena.mat(ScalarTy::F32, VecSize::Two, VecSize::Three);
            let mat3x2_ty = arena.mat(ScalarTy::F32, VecSize::Three, VecSize::Two);
            let dmat2x3_ty = arena.mat(ScalarTy::F64, VecSize::Two, VecSize::Three);
            Self {
                arena,
                void_ty,
                bool_ty,
                i32_ty,
                u32_ty,
                f32_ty,
                f64_ty,
                bvec3_ty,
                ivec2_ty,
                ivec3_ty,
                uvec3_ty,
                vec2_ty,
                vec3_ty,
                dvec3_ty,
                mat2x3_ty,
                mat3x2_ty,
                dmat2x3_ty,
            }
        }
    }

    fn user_cand(id: u32, params: Vec<(TypeId, ParamDir)>, ret_ty: TypeId) -> OverloadCandidate {
        OverloadCandidate::User {
            func_id: HirFuncId::from_raw(id),
            sig_id: FuncSigId::from_raw(id),
            params,
            ret_ty,
        }
    }

    fn builtin_cand(
        builtin: BuiltinFn,
        params: Vec<(TypeId, ParamDir)>,
        ret_ty: TypeId,
    ) -> OverloadCandidate {
        OverloadCandidate::Builtin(BuiltinOverload {
            builtin,
            params: params
                .into_iter()
                .map(|(ty, dir)| BuiltinParam { ty, dir })
                .collect(),
            ret_ty,
            availability: Vec::new(),
        })
    }

    #[test]
    fn implicit_conversions_cover_glsl_460_table() {
        let t = TestTypes::new();
        assert_eq!(
            implicit_conversion(t.i32_ty, t.u32_ty, &t.arena),
            Some(Coercion::IntToUint)
        );
        assert_eq!(
            implicit_conversion(t.i32_ty, t.f32_ty, &t.arena),
            Some(Coercion::IntToFloat)
        );
        assert_eq!(
            implicit_conversion(t.u32_ty, t.f32_ty, &t.arena),
            Some(Coercion::UintToFloat)
        );
        assert_eq!(
            implicit_conversion(t.f32_ty, t.f64_ty, &t.arena),
            Some(Coercion::FloatToDouble)
        );
        assert_eq!(
            implicit_conversion(t.i32_ty, t.f64_ty, &t.arena),
            Some(Coercion::IntToDouble)
        );
        assert_eq!(
            implicit_conversion(t.u32_ty, t.f64_ty, &t.arena),
            Some(Coercion::UintToDouble)
        );
        assert_eq!(
            implicit_conversion(t.ivec3_ty, t.uvec3_ty, &t.arena),
            Some(Coercion::IntToUint)
        );
        assert_eq!(
            implicit_conversion(t.ivec3_ty, t.vec3_ty, &t.arena),
            Some(Coercion::IntToFloat)
        );
        assert_eq!(
            implicit_conversion(t.uvec3_ty, t.vec3_ty, &t.arena),
            Some(Coercion::UintToFloat)
        );
        assert_eq!(
            implicit_conversion(t.vec3_ty, t.dvec3_ty, &t.arena),
            Some(Coercion::FloatToDouble)
        );
        assert_eq!(
            implicit_conversion(t.ivec3_ty, t.dvec3_ty, &t.arena),
            Some(Coercion::IntToDouble)
        );
        assert_eq!(
            implicit_conversion(t.uvec3_ty, t.dvec3_ty, &t.arena),
            Some(Coercion::UintToDouble)
        );
        assert_eq!(
            implicit_conversion(t.mat2x3_ty, t.dmat2x3_ty, &t.arena),
            Some(Coercion::FloatToDouble)
        );

        assert_eq!(implicit_conversion(t.i32_ty, t.i32_ty, &t.arena), None);
        assert_eq!(implicit_conversion(t.u32_ty, t.i32_ty, &t.arena), None);
        assert_eq!(implicit_conversion(t.f32_ty, t.i32_ty, &t.arena), None);
        assert_eq!(implicit_conversion(t.f64_ty, t.f32_ty, &t.arena), None);
        assert_eq!(implicit_conversion(t.bool_ty, t.i32_ty, &t.arena), None);
        assert_eq!(implicit_conversion(t.i32_ty, t.bool_ty, &t.arena), None);
        assert_eq!(implicit_conversion(t.f32_ty, t.vec3_ty, &t.arena), None);
        assert_eq!(implicit_conversion(t.ivec2_ty, t.vec3_ty, &t.arena), None);
        assert_eq!(
            implicit_conversion(t.mat3x2_ty, t.dmat2x3_ty, &t.arena),
            None
        );
        assert_eq!(
            implicit_conversion(t.dmat2x3_ty, t.mat2x3_ty, &t.arena),
            None
        );
    }

    #[test]
    fn greater_than_equal_ivec3_uvec3_picks_uvec3() {
        let t = TestTypes::new();
        let candidates = vec![
            builtin_cand(
                BuiltinFn::GreaterThanEqual,
                vec![(t.ivec3_ty, ParamDir::In), (t.ivec3_ty, ParamDir::In)],
                t.bvec3_ty,
            ),
            builtin_cand(
                BuiltinFn::GreaterThanEqual,
                vec![(t.vec3_ty, ParamDir::In), (t.vec3_ty, ParamDir::In)],
                t.bvec3_ty,
            ),
            builtin_cand(
                BuiltinFn::GreaterThanEqual,
                vec![(t.dvec3_ty, ParamDir::In), (t.dvec3_ty, ParamDir::In)],
                t.bvec3_ty,
            ),
            builtin_cand(
                BuiltinFn::GreaterThanEqual,
                vec![(t.uvec3_ty, ParamDir::In), (t.uvec3_ty, ParamDir::In)],
                t.bvec3_ty,
            ),
        ];
        let mut diags = DiagnosticBag::new(16);
        let resolved = resolve_overload(
            "greaterThanEqual",
            &[t.ivec3_ty, t.uvec3_ty],
            &candidates,
            &t.arena,
            Span::new(0, 16),
            None,
            StageKind::Fragment,
            &mut diags,
        )
        .expect("uvec3 overload should win");
        assert_eq!(resolved.candidate_index, 3);
        assert!(!diags.has_errors());
        assert_eq!(
            resolved.target,
            CallTarget::Builtin(BuiltinFn::GreaterThanEqual)
        );
        assert_eq!(resolved.ret_ty, t.bvec3_ty);
        assert_eq!(resolved.param_dirs, vec![ParamDir::In, ParamDir::In]);
        assert_eq!(
            resolved.arg_coercions,
            vec![Some(Coercion::IntToUint), None]
        );
    }

    #[test]
    fn equally_ranked_int_to_uint_and_int_to_float_is_ambiguous() {
        let t = TestTypes::new();
        let candidates = vec![
            user_cand(0, vec![(t.f32_ty, ParamDir::In)], t.f32_ty),
            user_cand(1, vec![(t.u32_ty, ParamDir::In)], t.f32_ty),
        ];
        let mut diags = DiagnosticBag::new(16);
        let resolved = resolve_overload(
            "f",
            &[t.i32_ty],
            &candidates,
            &t.arena,
            Span::new(0, 4),
            None,
            StageKind::Fragment,
            &mut diags,
        );
        assert!(resolved.is_none());
        assert_eq!(diags.as_slice().len(), 1);
        assert_eq!(diags.as_slice()[0].code, DiagCode::AmbiguousOverload);
    }

    #[test]
    fn int_to_uint_vs_int_to_double_is_ambiguous() {
        let t = TestTypes::new();
        let candidates = vec![
            user_cand(0, vec![(t.u32_ty, ParamDir::In)], t.u32_ty),
            user_cand(1, vec![(t.f64_ty, ParamDir::In)], t.f64_ty),
        ];
        let mut diags = DiagnosticBag::new(16);
        let resolved = resolve_overload(
            "f",
            &[t.i32_ty],
            &candidates,
            &t.arena,
            Span::new(0, 4),
            None,
            StageKind::Fragment,
            &mut diags,
        );
        assert!(resolved.is_none());
        assert_eq!(diags.as_slice()[0].code, DiagCode::AmbiguousOverload);
    }

    #[test]
    fn int_to_float_beats_int_to_double() {
        let t = TestTypes::new();
        let candidates = vec![
            user_cand(0, vec![(t.f64_ty, ParamDir::In)], t.f64_ty),
            user_cand(1, vec![(t.f32_ty, ParamDir::In)], t.f32_ty),
        ];
        let mut diags = DiagnosticBag::new(16);
        let resolved = resolve_overload(
            "f",
            &[t.i32_ty],
            &candidates,
            &t.arena,
            Span::new(0, 4),
            None,
            StageKind::Fragment,
            &mut diags,
        )
        .expect("float overload should beat double");
        assert!(!diags.has_errors());
        assert_eq!(resolved.target, CallTarget::User(HirFuncId::from_raw(1)));
        assert_eq!(resolved.arg_coercions, vec![Some(Coercion::IntToFloat)]);
    }

    #[test]
    fn float_to_double_beats_other_conversions() {
        let t = TestTypes::new();
        let candidates = vec![
            user_cand(0, vec![(t.f32_ty, ParamDir::Out)], t.void_ty),
            user_cand(1, vec![(t.i32_ty, ParamDir::Out)], t.void_ty),
        ];
        let mut diags = DiagnosticBag::new(16);
        let resolved = resolve_overload(
            "g",
            &[t.f64_ty],
            &candidates,
            &t.arena,
            Span::new(0, 4),
            None,
            StageKind::Fragment,
            &mut diags,
        )
        .expect("out float->double should beat out int->double");
        assert!(!diags.has_errors());
        assert_eq!(resolved.target, CallTarget::User(HirFuncId::from_raw(0)));
        assert_eq!(resolved.param_dirs, vec![ParamDir::Out]);
        assert_eq!(resolved.arg_coercions, vec![Some(Coercion::FloatToDouble)]);
    }

    #[test]
    fn exact_beats_conversion_and_user_builtin_coexist() {
        let t = TestTypes::new();
        let candidates = vec![
            user_cand(
                0,
                vec![(t.vec2_ty, ParamDir::In), (t.i32_ty, ParamDir::In)],
                t.f32_ty,
            ),
            builtin_cand(
                BuiltinFn::Dot,
                vec![(t.vec2_ty, ParamDir::In), (t.vec2_ty, ParamDir::In)],
                t.f32_ty,
            ),
        ];
        let mut diags = DiagnosticBag::new(16);
        let r1 = resolve_overload(
            "dot",
            &[t.vec2_ty, t.i32_ty],
            &candidates,
            &t.arena,
            Span::new(0, 8),
            None,
            StageKind::Fragment,
            &mut diags,
        )
        .expect("user overload should match");
        assert_eq!(r1.target, CallTarget::User(HirFuncId::from_raw(0)));
        assert_eq!(r1.arg_coercions, vec![None, None]);

        let r2 = resolve_overload(
            "dot",
            &[t.ivec2_ty, t.vec2_ty],
            &candidates,
            &t.arena,
            Span::new(0, 8),
            None,
            StageKind::Fragment,
            &mut diags,
        )
        .expect("builtin overload should match with conversion");
        assert_eq!(r2.target, CallTarget::Builtin(BuiltinFn::Dot));
        assert_eq!(r2.arg_coercions, vec![Some(Coercion::IntToFloat), None]);
        assert!(!diags.has_errors());
    }

    #[test]
    fn user_overload_shadows_identical_builtin() {
        let t = TestTypes::new();
        let candidates = vec![
            user_cand(0, vec![(t.f32_ty, ParamDir::In)], t.f32_ty),
            builtin_cand(BuiltinFn::Round, vec![(t.f32_ty, ParamDir::In)], t.f32_ty),
            builtin_cand(BuiltinFn::Round, vec![(t.vec2_ty, ParamDir::In)], t.vec2_ty),
        ];
        let mut diags = DiagnosticBag::new(16);
        let r1 = resolve_overload(
            "round",
            &[t.i32_ty],
            &candidates,
            &t.arena,
            Span::new(0, 8),
            None,
            StageKind::Fragment,
            &mut diags,
        )
        .expect("user round(float) should shadow builtin");
        assert_eq!(r1.candidate_index, 0);
        assert_eq!(r1.target, CallTarget::User(HirFuncId::from_raw(0)));
        assert_eq!(r1.arg_coercions, vec![Some(Coercion::IntToFloat)]);

        let r2 = resolve_overload(
            "round",
            &[t.vec2_ty],
            &candidates,
            &t.arena,
            Span::new(0, 8),
            None,
            StageKind::Fragment,
            &mut diags,
        )
        .expect("builtin round(vec2) should remain available");
        assert_eq!(r2.target, CallTarget::Builtin(BuiltinFn::Round));
        assert!(!diags.has_errors());
    }

    #[test]
    fn duplicate_builtin_candidates_are_deduplicated() {
        let t = TestTypes::new();
        let candidates = vec![
            builtin_cand(
                BuiltinFn::Min,
                vec![(t.f32_ty, ParamDir::In), (t.f32_ty, ParamDir::In)],
                t.f32_ty,
            ),
            builtin_cand(
                BuiltinFn::Min,
                vec![(t.f32_ty, ParamDir::In), (t.f32_ty, ParamDir::In)],
                t.f32_ty,
            ),
        ];
        let mut diags = DiagnosticBag::new(16);
        let resolved = resolve_overload(
            "min",
            &[t.f32_ty, t.f32_ty],
            &candidates,
            &t.arena,
            Span::new(0, 8),
            None,
            StageKind::Fragment,
            &mut diags,
        )
        .expect("duplicate builtin should not be ambiguous");
        assert_eq!(resolved.target, CallTarget::Builtin(BuiltinFn::Min));
        assert!(!diags.has_errors());
    }

    #[test]
    fn unique_winner_after_incomparable_pair_is_not_ambiguous() {
        let t = TestTypes::new();
        let candidates = vec![
            user_cand(
                0,
                vec![(t.u32_ty, ParamDir::In), (t.f64_ty, ParamDir::In)],
                t.f32_ty,
            ),
            user_cand(
                1,
                vec![(t.f32_ty, ParamDir::In), (t.f64_ty, ParamDir::In)],
                t.f32_ty,
            ),
            user_cand(
                2,
                vec![(t.f32_ty, ParamDir::In), (t.f32_ty, ParamDir::In)],
                t.f32_ty,
            ),
        ];
        let mut diags = DiagnosticBag::new(16);
        let resolved = resolve_overload(
            "mix2",
            &[t.i32_ty, t.i32_ty],
            &candidates,
            &t.arena,
            Span::new(0, 8),
            None,
            StageKind::Fragment,
            &mut diags,
        )
        .expect("(float, float) beats both (uint, double) and (float, double)");
        assert_eq!(resolved.target, CallTarget::User(HirFuncId::from_raw(2)));
        assert!(!diags.has_errors());
    }

    #[test]
    fn non_transitive_triple_remains_ambiguous_in_any_order() {
        let t = TestTypes::new();
        let a = user_cand(
            0,
            vec![(t.f64_ty, ParamDir::In), (t.i32_ty, ParamDir::In)],
            t.void_ty,
        );
        let b = user_cand(
            1,
            vec![(t.u32_ty, ParamDir::In), (t.f32_ty, ParamDir::In)],
            t.void_ty,
        );
        let c = user_cand(
            2,
            vec![(t.f32_ty, ParamDir::In), (t.f64_ty, ParamDir::In)],
            t.void_ty,
        );
        for order in [
            vec![a.clone(), b.clone(), c.clone()],
            vec![c.clone(), b.clone(), a.clone()],
            vec![b, a, c],
        ] {
            let mut diags = DiagnosticBag::new(16);
            let resolved = resolve_overload(
                "tri",
                &[t.i32_ty, t.i32_ty],
                &order,
                &t.arena,
                Span::new(0, 6),
                None,
                StageKind::Fragment,
                &mut diags,
            );
            assert!(resolved.is_none());
            assert_eq!(diags.as_slice()[0].code, DiagCode::AmbiguousOverload);
        }
    }

    #[test]
    fn out_and_inout_parameter_conversion_rules() {
        let t = TestTypes::new();
        let out_int = vec![user_cand(0, vec![(t.i32_ty, ParamDir::Out)], t.void_ty)];
        let mut diags = DiagnosticBag::new(16);
        let ok = resolve_overload(
            "out_fn",
            &[t.f32_ty],
            &out_int,
            &t.arena,
            Span::new(0, 6),
            None,
            StageKind::Fragment,
            &mut diags,
        )
        .expect("out int should convert to float arg on copy-out");
        assert_eq!(ok.param_dirs, vec![ParamDir::Out]);
        assert_eq!(ok.arg_coercions, vec![Some(Coercion::IntToFloat)]);
        assert_eq!(ok.param_tys, vec![t.i32_ty]);

        let out_float = vec![user_cand(0, vec![(t.f32_ty, ParamDir::Out)], t.void_ty)];
        let bad = resolve_overload(
            "out_fn",
            &[t.i32_ty],
            &out_float,
            &t.arena,
            Span::new(0, 6),
            None,
            StageKind::Fragment,
            &mut diags,
        );
        assert!(bad.is_none());
        assert_eq!(diags.as_slice()[0].code, DiagCode::NoMatchingOverload);

        let inout_float = vec![user_cand(0, vec![(t.f32_ty, ParamDir::InOut)], t.void_ty)];
        let mut diags2 = DiagnosticBag::new(16);
        assert!(
            resolve_overload(
                "io_fn",
                &[t.i32_ty],
                &inout_float,
                &t.arena,
                Span::new(0, 6),
                None,
                StageKind::Fragment,
                &mut diags2,
            )
            .is_none()
        );
        assert_eq!(diags2.as_slice()[0].code, DiagCode::NoMatchingOverload);

        let mut diags3 = DiagnosticBag::new(16);
        let exact_io = resolve_overload(
            "io_fn",
            &[t.f32_ty],
            &inout_float,
            &t.arena,
            Span::new(0, 6),
            None,
            StageKind::Fragment,
            &mut diags3,
        )
        .expect("inout exact match should succeed");
        assert_eq!(exact_io.arg_coercions, vec![None]);
        assert!(!diags3.has_errors());
    }

    #[test]
    fn image_array_stride_and_struct_layout_exact_matching() {
        let mut t = TestTypes::new();
        let img_concrete = t.arena.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Rgba16f,
            access: StorageAccess::READ_WRITE,
        });
        let img_param = t.arena.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Unspecified,
            access: StorageAccess::READ_ONLY,
        });
        let iimg_param = t.arena.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Sint,
            format: ImageFormat::Unspecified,
            access: StorageAccess::READ_ONLY,
        });
        let img_cands = vec![
            builtin_cand(
                BuiltinFn::ImageLoad,
                vec![(img_param, ParamDir::In), (t.ivec2_ty, ParamDir::In)],
                t.vec3_ty,
            ),
            builtin_cand(
                BuiltinFn::ImageLoad,
                vec![(iimg_param, ParamDir::In), (t.ivec2_ty, ParamDir::In)],
                t.ivec3_ty,
            ),
        ];
        let mut diags = DiagnosticBag::new(16);
        let resolved = resolve_overload(
            "imageLoad",
            &[img_concrete, t.ivec2_ty],
            &img_cands,
            &t.arena,
            Span::new(0, 10),
            None,
            StageKind::Compute,
            &mut diags,
        )
        .expect("formatted rw image2D should match formatless readonly image2D");
        assert_eq!(resolved.ret_ty, t.vec3_ty);
        assert_eq!(resolved.arg_coercions, vec![None, None]);
        assert_eq!(resolved.param_tys, vec![img_param, t.ivec2_ty]);

        let arr_ubo = t.arena.intern(Type::Array {
            elem: t.f32_ty,
            size: ArraySize::Constant(4),
            stride: Some(16),
        });
        let arr_param = t.arena.intern(Type::Array {
            elem: t.f32_ty,
            size: ArraySize::Constant(4),
            stride: None,
        });
        let arr_cands = vec![user_cand(0, vec![(arr_param, ParamDir::In)], t.f32_ty)];
        let resolved_arr = resolve_overload(
            "sum",
            &[arr_ubo],
            &arr_cands,
            &t.arena,
            Span::new(0, 6),
            None,
            StageKind::Fragment,
            &mut diags,
        )
        .expect("std140 array should match unstrided array parameter");
        assert_eq!(resolved_arr.arg_coercions, vec![None]);

        let field_unlaid = make_field("x", t.f32_ty, None);
        let field_laid = make_field("x", t.f32_ty, Some(0));
        let s_local = t.arena.intern(Type::Struct(StructDef {
            name: Some("Light".to_owned()),
            fields: vec![field_unlaid],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));
        let s_ubo = t.arena.intern(Type::Struct(StructDef {
            name: Some("Light".to_owned()),
            fields: vec![field_laid],
            layout: Some(LayoutRule::Std140),
            size: 16,
            align: 16,
            is_interface_block: false,
        }));
        let s_cands = vec![user_cand(0, vec![(s_local, ParamDir::In)], t.f32_ty)];
        let resolved_s = resolve_overload(
            "evalLight",
            &[s_ubo],
            &s_cands,
            &t.arena,
            Span::new(0, 10),
            None,
            StageKind::Fragment,
            &mut diags,
        )
        .expect("laid-out struct should match local struct with same name");
        assert_eq!(resolved_s.arg_coercions, vec![None]);
        assert!(!diags.has_errors());
    }

    #[test]
    fn zero_arg_void_arg_and_source_map_diagnostic() {
        let t = TestTypes::new();
        let sm = make_source_map("shader.frag", &[(0, 32, 12, 5)]);

        let zero_cands = vec![user_cand(7, vec![], t.f32_ty)];
        let mut diags = DiagnosticBag::new(16);
        let ok = resolve_overload(
            "zero",
            &[],
            &zero_cands,
            &t.arena,
            Span::new(4, 10),
            Some(&sm),
            StageKind::Fragment,
            &mut diags,
        )
        .expect("0-arg overload should match");
        assert_eq!(ok.target, CallTarget::User(HirFuncId::from_raw(7)));
        assert!(ok.param_dirs.is_empty());
        assert!(ok.arg_coercions.is_empty());

        let void_cands = vec![user_cand(8, vec![(t.void_ty, ParamDir::In)], t.void_ty)];
        let bad = resolve_overload(
            "bad",
            &[t.void_ty],
            &void_cands,
            &t.arena,
            Span::new(4, 10),
            Some(&sm),
            StageKind::Fragment,
            &mut diags,
        );
        assert!(bad.is_none());
        assert_eq!(diags.as_slice().len(), 1);
        let d = &diags.as_slice()[0];
        assert_eq!(d.code, DiagCode::NoMatchingOverload);
        assert_eq!(d.file, "shader.frag");
        assert_eq!(d.line, 12);
        assert_eq!(d.column, 9);
        assert_eq!(d.stage, Some(StageKind::Fragment));
    }
}
