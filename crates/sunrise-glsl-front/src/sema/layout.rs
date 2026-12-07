use std::collections::{BTreeMap, BTreeSet};

use crate::diag::{DiagCode, DiagnosticBag};
use crate::limits::Limits;
use crate::span::{SourceMap, Span};
use crate::stage::StageKind;
use crate::sym::ConstValue;
use crate::types::{
    ArraySize, LayoutRule, ScalarTy, StructDef, StructFieldTy, Type, TypeArena, TypeId, VecSize,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TypeLayout {
    pub size: u32,
    pub align: u32,
    pub stride: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NaturalLayout {
    pub size: Option<u32>,
    pub align: u32,
    pub stride: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LayoutQueryError {
    DepthExceeded,
    NotLayoutable,
}

// WARN(spec-reading): rejects alignment rounding overflow as None instead of wrapping or saturating, GLSL 4.60 no rule found
#[inline]
pub(crate) const fn align_up_u32(offset: u32, align: u32) -> Option<u32> {
    if align <= 1 {
        return Some(offset);
    }
    let rem = offset % align;
    if rem == 0 {
        Some(offset)
    } else {
        offset.checked_add(align - rem)
    }
}

#[inline]
pub(crate) const fn align_up_u64(offset: u64, align: u64) -> Option<u64> {
    if align <= 1 {
        return Some(offset);
    }
    let rem = offset % align;
    if rem == 0 {
        Some(offset)
    } else {
        offset.checked_add(align - rem)
    }
}

pub(crate) fn query_type_layout(
    ty: TypeId,
    rule: LayoutRule,
    row_major: bool,
    types: &TypeArena,
    max_depth: usize,
) -> Option<TypeLayout> {
    let mut memo = BTreeMap::new();
    let layout = query_type_layout_checked(
        ty,
        rule,
        Some(row_major),
        types,
        max_depth,
        u64::from(u32::MAX),
        &mut memo,
    )
    .ok()?;
    layout.size.map(|size| TypeLayout {
        size,
        align: layout.align,
        stride: layout.stride,
    })
}

// WARN(spec-reading): honors stored array stride, matrix_stride, and struct size/align with Naga natural alignment, GLSL 4.60 no rule found
pub(crate) fn query_materialized_layout(
    ty: TypeId,
    matrix_stride: Option<u32>,
    row_major: bool,
    types: &TypeArena,
    max_depth: usize,
) -> Result<NaturalLayout, LayoutQueryError> {
    let mut memo: BTreeMap<(TypeId, Option<u32>, bool), (NaturalLayout, usize)> = BTreeMap::new();
    let mut visiting: BTreeSet<(TypeId, Option<u32>, bool)> = BTreeSet::new();
    let mut stack: Vec<(TypeId, Option<u32>, bool, usize, bool)> =
        vec![(ty, matrix_stride, row_major, 0, false)];

    while let Some((cur, mstride, rm, depth, expanded)) = stack.pop() {
        let key = (cur, mstride, rm);
        if depth > max_depth {
            return Err(LayoutQueryError::DepthExceeded);
        }
        if !expanded && let Some(&(_, sub_depth)) = memo.get(&key) {
            if depth.saturating_add(sub_depth) > max_depth {
                return Err(LayoutQueryError::DepthExceeded);
            }
            continue;
        }
        if cur.index() >= types.len() {
            return Err(LayoutQueryError::NotLayoutable);
        }
        if expanded {
            visiting.remove(&key);
            let &Type::Array { elem, size, stride } = types.get(cur) else {
                return Err(LayoutQueryError::NotLayoutable);
            };
            let &(elem_layout, elem_depth) = memo
                .get(&(elem, mstride, rm))
                .ok_or(LayoutQueryError::NotLayoutable)?;
            let align = elem_layout.align.max(1);
            let elem_stride = stride
                .filter(|&s| s > 0)
                .or_else(|| elem_layout.size.and_then(|es| align_up_u32(es, align)));
            let total_size = match size {
                ArraySize::Runtime => None,
                ArraySize::Constant(n) => elem_stride.and_then(|st| st.checked_mul(n)),
            };
            let layout = NaturalLayout {
                size: total_size,
                align,
                stride: elem_stride,
            };
            memo.insert(key, (layout, elem_depth.saturating_add(1)));
            continue;
        }
        let cur_ty = types.get(cur);
        match cur_ty {
            Type::Scalar(_) | Type::Atomic(_) | Type::Vector { .. } => {
                let l = leaf_layout(cur_ty, LayoutRule::Std430, false, u64::from(u32::MAX))
                    .map_err(|_| LayoutQueryError::NotLayoutable)?;
                memo.insert(
                    key,
                    (
                        NaturalLayout {
                            size: l.size,
                            align: l.align,
                            stride: None,
                        },
                        0,
                    ),
                );
            }
            Type::Matrix { scalar, cols, rows } => {
                let (vec_len, count) = if rm {
                    (*cols, rows.count())
                } else {
                    (*rows, cols.count())
                };
                let vec_align = vec_alignment(*scalar, vec_len) as u32;
                let stride = mstride.filter(|&s| s > 0).unwrap_or(vec_align);
                memo.insert(
                    key,
                    (
                        NaturalLayout {
                            size: stride.checked_mul(count),
                            align: vec_align,
                            stride: Some(stride),
                        },
                        0,
                    ),
                );
            }
            Type::Array { elem, .. } => {
                if !visiting.insert(key) {
                    return Err(LayoutQueryError::DepthExceeded);
                }
                stack.push((cur, mstride, rm, depth, true));
                stack.push((*elem, mstride, rm, depth + 1, false));
            }
            Type::Struct(def) => {
                let align = def.align.max(1);
                let size = if is_runtime_sized(cur, types) || def.size == 0 {
                    None
                } else {
                    Some(def.size)
                };
                memo.insert(
                    key,
                    (
                        NaturalLayout {
                            size,
                            align,
                            stride: None,
                        },
                        0,
                    ),
                );
            }
            Type::Void
            | Type::CombinedSampler { .. }
            | Type::Texture { .. }
            | Type::SamplerObject { .. }
            | Type::Image { .. } => return Err(LayoutQueryError::NotLayoutable),
        }
    }

    memo.get(&(ty, matrix_stride, row_major))
        .map(|&(layout, _)| layout)
        .ok_or(LayoutQueryError::NotLayoutable)
}

pub(crate) fn materialize_type_layout(
    ty: TypeId,
    rule: LayoutRule,
    row_major: bool,
    types: &mut TypeArena,
    limits: &Limits,
    diags: &mut DiagnosticBag,
    span: Span,
    stage: StageKind,
    source_map: &SourceMap,
) -> Option<(TypeId, TypeLayout)> {
    let mut ctx = LayoutCtx {
        types,
        limits,
        span,
        source_map: Some(source_map),
        stage: Some(stage),
        diags,
        memo: BTreeMap::new(),
    };
    ctx.layout_type(ty, rule, row_major, 0)
        .ok()
        .map(|(out_ty, layout)| (out_ty, layout.into_type_layout()))
}

pub(crate) fn compute_type_layout(
    ty: TypeId,
    rule: LayoutRule,
    row_major: bool,
    types: &TypeArena,
    limits: &Limits,
    span: Span,
    source_map: Option<&SourceMap>,
    stage: Option<StageKind>,
    diags: &mut DiagnosticBag,
) -> Result<TypeLayout, ()> {
    let cap = limits.max_type_size.min(u64::from(u32::MAX));
    let mut memo = BTreeMap::new();
    match query_type_layout_checked(
        ty,
        rule,
        Some(row_major),
        types,
        limits.max_type_depth,
        cap,
        &mut memo,
    ) {
        Ok(layout) => Ok(layout.into_type_layout()),
        Err(err) => {
            emit_layout_err(err, limits, stage, source_map, span, diags);
            Err(())
        }
    }
}

pub(crate) fn make_host_type(
    ty: TypeId,
    bool_scalar: ScalarTy,
    types: &mut TypeArena,
    depth: usize,
    max_depth: usize,
) -> (TypeId, bool) {
    // Invariant: sema/types.rs bounds all HIR types to limits.max_type_depth (+1 after f64 padding).
    if depth > max_depth {
        return (ty, false);
    }
    // WARN(spec-reading): host buffers store scalar bool as bool_scalar (i32 when bool_as_i32, else u32) and bvecN as uvecN, GLSL 4.60 §7.6.2.2
    match types.get(ty).clone() {
        Type::Scalar(ScalarTy::Bool) => (types.intern(Type::Scalar(bool_scalar)), true),
        Type::Vector {
            scalar: ScalarTy::Bool,
            size,
        } => (
            types.intern(Type::Vector {
                scalar: ScalarTy::U32,
                size,
            }),
            true,
        ),
        Type::Array { elem, size, stride } => {
            let (new_elem, changed) =
                make_host_type(elem, bool_scalar, types, depth + 1, max_depth);
            if !changed {
                return (ty, false);
            }
            (
                types.intern(Type::Array {
                    elem: new_elem,
                    size,
                    stride,
                }),
                true,
            )
        }
        Type::Struct(mut def) => {
            let mut any_changed = false;
            for field in &mut def.fields {
                let (new_ty, changed) =
                    make_host_type(field.ty, bool_scalar, types, depth + 1, max_depth);
                if changed {
                    field.ty = new_ty;
                    any_changed = true;
                }
            }
            if !any_changed {
                return (ty, false);
            }
            if !def.is_interface_block {
                def.name = def.name.map(|n| format!("{n}__host"));
            }
            (types.intern(Type::Struct(def)), true)
        }
        Type::Scalar(ScalarTy::I32 | ScalarTy::U32 | ScalarTy::F32 | ScalarTy::F64)
        | Type::Vector {
            scalar: ScalarTy::I32 | ScalarTy::U32 | ScalarTy::F32 | ScalarTy::F64,
            ..
        }
        | Type::Matrix { .. }
        | Type::Void
        | Type::CombinedSampler { .. }
        | Type::Texture { .. }
        | Type::SamplerObject { .. }
        | Type::Image { .. }
        | Type::Atomic(_) => (ty, false),
    }
}

pub(crate) fn replace_f64_with_u32_padding(
    ty: TypeId,
    types: &mut TypeArena,
    depth: usize,
    max_depth: usize,
) -> (TypeId, bool) {
    // Invariant: sema/types.rs bounds all HIR types to limits.max_type_depth.
    if depth > max_depth {
        return (ty, false);
    }
    // WARN(spec-reading): unused double buffer fields without FLOAT64 become u32/uvec4 padding of matching std140 size, GLSL 4.60 §7.6.2.2
    match types.get(ty).clone() {
        Type::Scalar(ScalarTy::F64) => (
            types.intern(Type::Vector {
                scalar: ScalarTy::U32,
                size: VecSize::Two,
            }),
            true,
        ),
        Type::Vector {
            scalar: ScalarTy::F64,
            size: VecSize::Two,
        } => (
            types.intern(Type::Vector {
                scalar: ScalarTy::U32,
                size: VecSize::Four,
            }),
            true,
        ),
        Type::Vector {
            scalar: ScalarTy::F64,
            size: VecSize::Three | VecSize::Four,
        } => {
            let uvec4 = types.intern(Type::Vector {
                scalar: ScalarTy::U32,
                size: VecSize::Four,
            });
            (
                types.intern(Type::Array {
                    elem: uvec4,
                    size: ArraySize::Constant(2),
                    stride: Some(16),
                }),
                true,
            )
        }
        Type::Matrix {
            scalar: ScalarTy::F64,
            cols,
            rows,
        } => {
            let uvec4 = types.intern(Type::Vector {
                scalar: ScalarTy::U32,
                size: VecSize::Four,
            });
            let words_per_col = match rows {
                VecSize::Two => 1,
                VecSize::Three | VecSize::Four => 2,
            };
            (
                types.intern(Type::Array {
                    elem: uvec4,
                    size: ArraySize::Constant(cols.count().saturating_mul(words_per_col)),
                    stride: Some(16),
                }),
                true,
            )
        }
        Type::Array { elem, size, .. } => {
            let (new_elem, changed) =
                replace_f64_with_u32_padding(elem, types, depth + 1, max_depth);
            if !changed {
                return (ty, false);
            }
            (
                types.intern(Type::Array {
                    elem: new_elem,
                    size,
                    stride: None,
                }),
                true,
            )
        }
        Type::Struct(mut def) => {
            let mut any_changed = false;
            for field in &mut def.fields {
                let (new_ty, changed) =
                    replace_f64_with_u32_padding(field.ty, types, depth + 1, max_depth);
                if changed {
                    field.ty = new_ty;
                    field.offset = None;
                    any_changed = true;
                }
            }
            if !any_changed {
                return (ty, false);
            }
            if !def.is_interface_block {
                def.name = def.name.map(|n| format!("{n}__nof64"));
            }
            (types.intern(Type::Struct(def)), true)
        }
        Type::Scalar(ScalarTy::Bool | ScalarTy::I32 | ScalarTy::U32 | ScalarTy::F32)
        | Type::Vector {
            scalar: ScalarTy::Bool | ScalarTy::I32 | ScalarTy::U32 | ScalarTy::F32,
            ..
        }
        | Type::Matrix {
            scalar: ScalarTy::Bool | ScalarTy::I32 | ScalarTy::U32 | ScalarTy::F32,
            ..
        }
        | Type::Void
        | Type::CombinedSampler { .. }
        | Type::Texture { .. }
        | Type::SamplerObject { .. }
        | Type::Image { .. }
        | Type::Atomic(_) => (ty, false),
    }
}

pub(crate) fn layout_struct(
    def: &mut StructDef,
    rule: LayoutRule,
    default_row_major: bool,
    types: &mut TypeArena,
    limits: &Limits,
    span: Span,
    source_map: Option<&SourceMap>,
    stage: Option<StageKind>,
    diags: &mut DiagnosticBag,
) -> Result<TypeLayout, ()> {
    let mut ctx = LayoutCtx {
        types,
        limits,
        span,
        source_map,
        stage,
        diags,
        memo: BTreeMap::new(),
    };
    ctx.layout_struct_inner(def, rule, default_row_major, 0)
        .map(InternalLayout::into_type_layout)
}

// WARN(spec-reading): lays out plain non-block structs using Naga natural column-major sizes, leaving field.offset as None and ignoring row_major, GLSL 4.60 §4.4.5
pub(super) fn layout_plain_struct(
    def: &mut StructDef,
    field_spans: &[Span],
    types: &TypeArena,
    limits: &Limits,
    struct_span: Span,
    source_map: Option<&SourceMap>,
    stage: StageKind,
    diags: &mut DiagnosticBag,
) -> Result<TypeLayout, ()> {
    let cap = limits.max_type_size.min(u64::from(u32::MAX));
    let mut memo = BTreeMap::new();
    let mut cursor: u64 = 0;
    let mut max_align: u64 = 1;
    let mut has_runtime = false;
    let mut last_span = struct_span;

    for (idx, field) in def.fields.iter_mut().enumerate() {
        let span = field_spans.get(idx).copied().unwrap_or(struct_span);
        last_span = span;
        let field_layout = match query_type_layout_checked(
            field.ty,
            LayoutRule::Std430,
            None,
            types,
            limits.max_type_depth,
            cap,
            &mut memo,
        ) {
            Ok(layout) => layout,
            Err(err) => {
                emit_layout_err(err, limits, Some(stage), source_map, span, diags);
                return Err(());
            }
        };
        let (_, end, next_max_align) = match place_struct_field(
            cursor,
            max_align,
            &field.name,
            None,
            false,
            field_layout,
            cap,
        ) {
            Ok(res) => res,
            Err(err) => {
                emit_layout_err(err, limits, Some(stage), source_map, span, diags);
                return Err(());
            }
        };
        field.offset = None;
        cursor = end;
        max_align = next_max_align;
        has_runtime |= field_layout.size.is_none();
    }

    let layout = match finish_struct_layout(cursor, max_align, has_runtime, cap) {
        Ok(layout) => layout,
        Err(err) => {
            emit_layout_err(err, limits, Some(stage), source_map, last_span, diags);
            return Err(());
        }
    };
    def.size = layout.min_span;
    def.align = layout.align;
    Ok(layout.into_type_layout())
}

pub(crate) fn try_encode_const_std140(
    val: &ConstValue,
    stored_ty: TypeId,
    types: &TypeArena,
    dst: &mut [u8],
) -> Result<(), String> {
    let mut layout_memo: BTreeMap<(TypeId, u8, Option<bool>), (InternalLayout, usize)> =
        BTreeMap::new();
    let mut stack: Vec<(&ConstValue, TypeId, bool, usize)> = vec![(val, stored_ty, false, 0)];
    while let Some((cur_val, cur_ty, row_major, base_offset)) = stack.pop() {
        if cur_ty.index() >= types.len() {
            return Err("invalid type id in std140 constant encoding".into());
        }
        let Some(slice) = dst.get_mut(base_offset..) else {
            return Err(format!(
                "std140 constant buffer too short at offset {base_offset} (len {})",
                dst.len()
            ));
        };
        match types.get(cur_ty) {
            Type::Scalar(scalar) | Type::Atomic(scalar) => {
                encode_scalar(cur_val, *scalar, slice)?;
            }
            Type::Vector { scalar, size } => {
                let width = scalar.byte_size() as usize;
                let count = size.count() as usize;
                match cur_val {
                    ConstValue::Composite { elements, .. } => {
                        if elements.len() == 1 {
                            for i in 0..count {
                                let off = i * width;
                                let Some(slot) = slice.get_mut(off..) else {
                                    return Err("std140 vector buffer too short".into());
                                };
                                encode_scalar(&elements[0], *scalar, slot)?;
                            }
                        } else if elements.len() == count {
                            for (i, elem) in elements.iter().enumerate() {
                                let off = i * width;
                                let Some(slot) = slice.get_mut(off..) else {
                                    return Err("std140 vector buffer too short".into());
                                };
                                encode_scalar(elem, *scalar, slot)?;
                            }
                        } else {
                            return Err(format!(
                                "vector constant has {} elements, expected {count}",
                                elements.len()
                            ));
                        }
                    }
                    scalar_val => {
                        for i in 0..count {
                            let off = i * width;
                            let Some(slot) = slice.get_mut(off..) else {
                                return Err("std140 vector buffer too short".into());
                            };
                            encode_scalar(scalar_val, *scalar, slot)?;
                        }
                    }
                }
            }
            Type::Matrix { scalar, cols, rows } => {
                encode_matrix_std140(cur_val, *scalar, *cols, *rows, row_major, slice)?;
            }
            Type::Array { elem, size, stride } => {
                let elem_stride = match *stride {
                    Some(s) if s > 0 => s as usize,
                    _ => {
                        let elem_layout = query_type_layout_checked(
                            *elem,
                            LayoutRule::Std140,
                            Some(row_major),
                            types,
                            types.len(),
                            u64::from(u32::MAX),
                            &mut layout_memo,
                        )
                        .map_err(LayoutErr::into_message)?;
                        let arr_layout = array_layout_from_elem(
                            elem_layout,
                            ArraySize::Runtime,
                            LayoutRule::Std140,
                            u64::from(u32::MAX),
                        )
                        .map_err(LayoutErr::into_message)?;
                        arr_layout.stride.unwrap_or(0) as usize
                    }
                };
                if elem_stride == 0 {
                    return Err("std140 array element stride is zero".into());
                }
                let ConstValue::Composite { elements, .. } = cur_val else {
                    return Err("expected composite constant for array type".into());
                };
                if let ArraySize::Constant(n) = *size
                    && elements.len() != n as usize
                {
                    return Err(format!(
                        "array constant has {} elements, expected {n}",
                        elements.len()
                    ));
                }
                for (i, elem_val) in elements.iter().enumerate().rev() {
                    let rel = i
                        .checked_mul(elem_stride)
                        .ok_or_else(|| "std140 array element offset overflow".to_owned())?;
                    let abs = base_offset
                        .checked_add(rel)
                        .ok_or_else(|| "std140 array element offset overflow".to_owned())?;
                    stack.push((elem_val, *elem, row_major, abs));
                }
            }
            Type::Struct(def) => {
                let ConstValue::Composite { elements, .. } = cur_val else {
                    return Err("expected composite constant for struct type".into());
                };
                if elements.len() != def.fields.len() {
                    return Err(format!(
                        "struct constant has {} elements, expected {}",
                        elements.len(),
                        def.fields.len()
                    ));
                }
                let use_stored_offsets = def.layout == Some(LayoutRule::Std140)
                    && def.fields.iter().all(|f| f.offset.is_some());
                let mut cursor: u64 = 0;
                let mut pending = Vec::with_capacity(def.fields.len());
                for (field, elem_val) in def.fields.iter().zip(elements.iter()) {
                    let field_row_major = effective_row_major(field, def.layout, row_major);
                    let rel = if use_stored_offsets && let Some(off) = field.offset {
                        off as usize
                    } else {
                        let field_layout = query_type_layout_checked(
                            field.ty,
                            LayoutRule::Std140,
                            Some(field_row_major),
                            types,
                            types.len(),
                            u64::from(u32::MAX),
                            &mut layout_memo,
                        )
                        .map_err(LayoutErr::into_message)?;
                        let aligned = align_up_u64(cursor, u64::from(field_layout.align.max(1)))
                            .ok_or_else(|| "std140 struct field offset overflow".to_owned())?;
                        cursor = aligned
                            .checked_add(u64::from(field_layout.min_span))
                            .ok_or_else(|| "std140 struct size overflow".to_owned())?;
                        usize::try_from(aligned)
                            .map_err(|_| "std140 struct field offset exceeds usize".to_owned())?
                    };
                    let abs = base_offset
                        .checked_add(rel)
                        .ok_or_else(|| "std140 struct field offset overflow".to_owned())?;
                    pending.push((elem_val, field.ty, field_row_major, abs));
                }
                for item in pending.into_iter().rev() {
                    stack.push(item);
                }
            }
            _ => {
                return Err("non-host-shareable type cannot be encoded in std140".into());
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InternalLayout {
    size: Option<u32>,
    min_span: u32,
    align: u32,
    stride: Option<u32>,
}

impl InternalLayout {
    #[inline]
    const fn fixed(size: u32, align: u32, stride: Option<u32>) -> Self {
        Self {
            size: Some(size),
            min_span: size,
            align,
            stride,
        }
    }

    #[inline]
    const fn into_type_layout(self) -> TypeLayout {
        TypeLayout {
            size: self.min_span,
            align: self.align,
            stride: self.stride,
        }
    }
}

enum LayoutErr {
    DepthExceeded,
    TooLarge,
    InvalidTypeId,
    NotHostShareable,
    UnsizedArrayElement,
    UnsizedNonLastMember(String),
    InvalidExplicitOffset {
        name: String,
        explicit: u32,
        min_offset: u64,
        align: u64,
    },
    Cycle,
}

impl LayoutErr {
    fn into_diag(self, limits: &Limits) -> (DiagCode, String) {
        match self {
            Self::DepthExceeded | Self::Cycle => (
                DiagCode::TypeDepthExceeded,
                format!(
                    "type nesting depth exceeds limit of {}",
                    limits.max_type_depth
                ),
            ),
            Self::TooLarge => (
                DiagCode::TypeTooLarge,
                format!("type size exceeds limit of {} bytes", limits.max_type_size),
            ),
            Self::InvalidTypeId => (DiagCode::InternalError, "invalid type id in layout".into()),
            Self::NotHostShareable => (
                DiagCode::TypeMismatch,
                "type has no buffer memory layout".into(),
            ),
            Self::UnsizedArrayElement => (
                DiagCode::InvalidArraySize,
                "array element type cannot be unsized".into(),
            ),
            Self::UnsizedNonLastMember(name) => (
                DiagCode::InvalidArraySize,
                format!("unsized array member `{name}` must be the last member of a block"),
            ),
            Self::InvalidExplicitOffset {
                name,
                explicit,
                min_offset,
                align,
            } => (
                DiagCode::InvalidLayoutQualifier,
                format!(
                    "invalid explicit offset {explicit} for member `{name}` (minimum {min_offset}, alignment {align})"
                ),
            ),
        }
    }

    fn into_message(self) -> String {
        match self {
            Self::DepthExceeded => "std140 type nesting depth exceeded".into(),
            Self::Cycle => "cyclic type in std140 size calculation".into(),
            Self::TooLarge => "std140 type size overflow".into(),
            Self::InvalidTypeId => "invalid type id in std140 size calculation".into(),
            Self::NotHostShareable => "non-host-shareable type in std140 size calculation".into(),
            Self::UnsizedArrayElement => "unsized array element in std140 size calculation".into(),
            Self::UnsizedNonLastMember(name) => {
                format!("unsized array member `{name}` is not last in std140 size calculation")
            }
            Self::InvalidExplicitOffset { name, .. } => {
                format!("invalid explicit offset for member `{name}` in std140 size calculation")
            }
        }
    }
}

// WARN(spec-reading): treats shared and packed block layouts as std140 (vec4-rounded alignment and strides), GLSL 4.60 §4.4.5
#[inline]
const fn round_to_vec4(rule: LayoutRule) -> bool {
    !matches!(rule, LayoutRule::Std430)
}

#[inline]
const fn vec_alignment(scalar: ScalarTy, size: VecSize) -> u64 {
    let n = scalar.byte_size() as u64;
    match size {
        VecSize::Two => 2 * n,
        VecSize::Three | VecSize::Four => 4 * n,
    }
}

#[inline]
const fn matrix_vec_stride(
    scalar: ScalarTy,
    cols: VecSize,
    rows: VecSize,
    rule: LayoutRule,
    row_major: bool,
) -> u64 {
    let vec_len = if row_major { cols } else { rows };
    let base_align = vec_alignment(scalar, vec_len);
    if round_to_vec4(rule) && base_align < 16 {
        16
    } else {
        base_align
    }
}

#[inline]
fn check_cap(size: u64, cap: u64) -> Result<u32, LayoutErr> {
    if size > cap {
        return Err(LayoutErr::TooLarge);
    }
    Ok(size as u32)
}

fn leaf_layout(
    ty: &Type,
    rule: LayoutRule,
    row_major: bool,
    cap: u64,
) -> Result<InternalLayout, LayoutErr> {
    match *ty {
        Type::Scalar(s) | Type::Atomic(s) => {
            let n = s.byte_size();
            let size = check_cap(u64::from(n), cap)?;
            Ok(InternalLayout::fixed(size, n, None))
        }
        Type::Vector { scalar, size } => {
            let align = vec_alignment(scalar, size);
            let byte_size = u64::from(scalar.byte_size()) * u64::from(size.count());
            let size = check_cap(byte_size, cap)?;
            Ok(InternalLayout::fixed(size, align as u32, None))
        }
        Type::Matrix { scalar, cols, rows } => {
            let num_vecs = if row_major { rows } else { cols };
            let stride_u64 = matrix_vec_stride(scalar, cols, rows, rule, row_major);
            let total_u64 = stride_u64
                .checked_mul(u64::from(num_vecs.count()))
                .ok_or(LayoutErr::TooLarge)?;
            let size = check_cap(total_u64, cap)?;
            let stride = check_cap(stride_u64, cap)?;
            Ok(InternalLayout::fixed(size, stride, Some(stride)))
        }
        _ => Err(LayoutErr::NotHostShareable),
    }
}

fn array_layout_from_elem(
    elem_layout: InternalLayout,
    array_size: ArraySize,
    rule: LayoutRule,
    cap: u64,
) -> Result<InternalLayout, LayoutErr> {
    if elem_layout.size.is_none() {
        return Err(LayoutErr::UnsizedArrayElement);
    }
    let align_u64 = if round_to_vec4(rule) {
        u64::from(elem_layout.align.max(1)).max(16)
    } else {
        u64::from(elem_layout.align.max(1))
    };
    let stride_u64 =
        align_up_u64(u64::from(elem_layout.min_span), align_u64).ok_or(LayoutErr::TooLarge)?;
    let stride = check_cap(stride_u64, cap)?;
    let (size, total_u64) = match array_size {
        ArraySize::Constant(n) => {
            let total = u64::from(n)
                .checked_mul(stride_u64)
                .ok_or(LayoutErr::TooLarge)?;
            (Some(check_cap(total, cap)?), total)
        }
        // Naga requires struct span >= offset + one element stride for Dynamic arrays.
        ArraySize::Runtime => (None, stride_u64),
    };
    let min_span = check_cap(total_u64, cap)?;
    Ok(InternalLayout {
        size,
        min_span,
        align: align_u64 as u32,
        stride: Some(stride),
    })
}

fn place_struct_field(
    cursor: u64,
    max_align: u64,
    field_name: &str,
    explicit_offset: Option<u32>,
    honor_explicit_offsets: bool,
    field_layout: InternalLayout,
    cap: u64,
) -> Result<(u32, u64, u64), LayoutErr> {
    let field_align = u64::from(field_layout.align.max(1));
    let aligned = align_up_u64(cursor, field_align).ok_or(LayoutErr::TooLarge)?;
    let offset = if honor_explicit_offsets && let Some(explicit) = explicit_offset {
        let explicit_u64 = u64::from(explicit);
        if explicit_u64 < aligned || (explicit_u64 & (field_align - 1)) != 0 {
            return Err(LayoutErr::InvalidExplicitOffset {
                name: field_name.to_owned(),
                explicit,
                min_offset: aligned,
                align: field_align,
            });
        }
        explicit_u64
    } else {
        aligned
    };
    let end = offset
        .checked_add(u64::from(field_layout.min_span))
        .ok_or(LayoutErr::TooLarge)?;
    let next_max_align = max_align.max(field_align);
    // WARN(spec-reading): reports struct TypeTooLarge on the first member whose aligned placement crosses max_type_size, GLSL 4.60 no rule found
    let rounded_end = align_up_u64(end, next_max_align).ok_or(LayoutErr::TooLarge)?;
    check_cap(rounded_end, cap)?;
    let offset_u32 = check_cap(offset, cap)?;
    Ok((offset_u32, end, next_max_align))
}

fn finish_struct_layout(
    cursor: u64,
    max_align: u64,
    has_runtime: bool,
    cap: u64,
) -> Result<InternalLayout, LayoutErr> {
    let total_u64 = align_up_u64(cursor, max_align).ok_or(LayoutErr::TooLarge)?;
    let min_span = check_cap(total_u64, cap)?;
    Ok(InternalLayout {
        size: if has_runtime { None } else { Some(min_span) },
        min_span,
        align: max_align as u32,
        stride: None,
    })
}

fn query_type_layout_checked(
    ty: TypeId,
    rule: LayoutRule,
    row_major: Option<bool>,
    types: &TypeArena,
    max_depth: usize,
    cap: u64,
    memo: &mut BTreeMap<(TypeId, u8, Option<bool>), (InternalLayout, usize)>,
) -> Result<InternalLayout, LayoutErr> {
    let rule_key = layout_rule_key(rule);
    let mut visiting: BTreeSet<(TypeId, u8, Option<bool>)> = BTreeSet::new();
    let mut stack: Vec<(TypeId, Option<bool>, usize, bool)> = vec![(ty, row_major, 0, false)];

    while let Some((cur, rm, depth, expanded)) = stack.pop() {
        let key = (cur, rule_key, rm);
        if depth > max_depth {
            return Err(LayoutErr::DepthExceeded);
        }
        if !expanded && let Some(&(_, sub_depth)) = memo.get(&key) {
            if depth.saturating_add(sub_depth) > max_depth {
                return Err(LayoutErr::DepthExceeded);
            }
            continue;
        }
        if cur.index() >= types.len() {
            return Err(LayoutErr::InvalidTypeId);
        }
        if expanded {
            visiting.remove(&key);
            let (layout, sub_depth) = match types.get(cur) {
                Type::Array { elem, size, .. } => {
                    let &(elem_layout, elem_depth) = memo
                        .get(&(*elem, rule_key, rm))
                        .ok_or(LayoutErr::InvalidTypeId)?;
                    let layout = array_layout_from_elem(elem_layout, *size, rule, cap)?;
                    (layout, elem_depth.saturating_add(1))
                }
                Type::Struct(def) => {
                    let mut cursor: u64 = 0;
                    let mut max_align: u64 = if round_to_vec4(rule) { 16 } else { 1 };
                    let honor_explicit_offsets = rm.is_some()
                        && def.is_interface_block
                        && (def.layout.is_none() || def.layout == Some(rule));
                    let mut has_runtime = false;
                    let mut child_max_depth: usize = 0;
                    for field in &def.fields {
                        let frm =
                            rm.map(|inherited| effective_row_major(field, def.layout, inherited));
                        let &(field_layout, field_depth) = memo
                            .get(&(field.ty, rule_key, frm))
                            .ok_or(LayoutErr::InvalidTypeId)?;
                        let (_, end, next_max_align) = place_struct_field(
                            cursor,
                            max_align,
                            &field.name,
                            field.offset,
                            honor_explicit_offsets,
                            field_layout,
                            cap,
                        )?;
                        cursor = end;
                        max_align = next_max_align;
                        has_runtime |= field_layout.size.is_none();
                        child_max_depth = child_max_depth.max(field_depth);
                    }
                    let layout = finish_struct_layout(cursor, max_align, has_runtime, cap)?;
                    (layout, child_max_depth.saturating_add(1))
                }
                _ => return Err(LayoutErr::NotHostShareable),
            };
            memo.insert(key, (layout, sub_depth));
            continue;
        }
        match types.get(cur) {
            Type::Scalar(_) | Type::Atomic(_) | Type::Vector { .. } | Type::Matrix { .. } => {
                let layout = leaf_layout(types.get(cur), rule, rm.unwrap_or(false), cap)?;
                memo.insert(key, (layout, 0));
            }
            Type::Array { elem, .. } => {
                if is_runtime_sized(*elem, types) {
                    return Err(LayoutErr::UnsizedArrayElement);
                }
                if !visiting.insert(key) {
                    return Err(LayoutErr::Cycle);
                }
                stack.push((cur, rm, depth, true));
                stack.push((*elem, rm, depth + 1, false));
            }
            Type::Struct(def) => {
                if depth + 1 > max_depth {
                    return Err(LayoutErr::DepthExceeded);
                }
                let field_count = def.fields.len();
                for (idx, field) in def.fields.iter().enumerate() {
                    if idx + 1 < field_count && is_runtime_sized(field.ty, types) {
                        return Err(LayoutErr::UnsizedNonLastMember(field.name.clone()));
                    }
                }
                if !visiting.insert(key) {
                    return Err(LayoutErr::Cycle);
                }
                stack.push((cur, rm, depth, true));
                for field in def.fields.iter().rev() {
                    let frm = rm.map(|inherited| effective_row_major(field, def.layout, inherited));
                    stack.push((field.ty, frm, depth + 1, false));
                }
            }
            Type::Void
            | Type::CombinedSampler { .. }
            | Type::Texture { .. }
            | Type::SamplerObject { .. }
            | Type::Image { .. } => return Err(LayoutErr::NotHostShareable),
        }
    }

    memo.get(&(ty, rule_key, row_major))
        .map(|&(layout, _)| layout)
        .ok_or(LayoutErr::InvalidTypeId)
}

fn is_runtime_sized(ty: TypeId, types: &TypeArena) -> bool {
    let mut cur = ty;
    for _ in 0..=types.len() {
        if cur.index() >= types.len() {
            return false;
        }
        match types.get(cur) {
            Type::Array {
                size: ArraySize::Runtime,
                ..
            } => return true,
            Type::Array { elem, .. } => cur = *elem,
            Type::Struct(def) => {
                if let Some(last) = def.fields.last() {
                    cur = last.ty;
                } else {
                    return false;
                }
            }
            _ => return false,
        }
    }
    false
}

fn matrix_stride_for(
    ty: TypeId,
    rule: LayoutRule,
    row_major: bool,
    types: &TypeArena,
) -> Option<u32> {
    let mut cur = ty;
    for _ in 0..=types.len() {
        if cur.index() >= types.len() {
            return None;
        }
        let cur_ty = types.get(cur);
        if let Some((scalar, cols, rows)) = cur_ty.matrix_dims() {
            return Some(matrix_vec_stride(scalar, cols, rows, rule, row_major) as u32);
        }
        cur = cur_ty.elem_ty()?;
    }
    None
}

// WARN(spec-reading): preserve effective member major order when recalculating a buffer struct's layout, GLSL 4.60 §4.4.5
fn effective_row_major(field: &StructFieldTy, layout: Option<LayoutRule>, inherited: bool) -> bool {
    field.row_major || (layout.is_none() && inherited)
}

fn type_has_row_major_field(ty: TypeId, types: &TypeArena) -> bool {
    let mut visited: BTreeSet<TypeId> = BTreeSet::new();
    let mut stack = vec![ty];
    while let Some(cur) = stack.pop() {
        if cur.index() >= types.len() || !visited.insert(cur) {
            continue;
        }
        match types.get(cur) {
            Type::Array { elem, .. } => stack.push(*elem),
            Type::Struct(def) => {
                for field in &def.fields {
                    if field.row_major {
                        return true;
                    }
                    stack.push(field.ty);
                }
            }
            _ => {}
        }
    }
    false
}

#[inline]
const fn layout_rule_key(rule: LayoutRule) -> u8 {
    match rule {
        LayoutRule::Std140 => 0,
        LayoutRule::Std430 => 1,
        LayoutRule::Shared => 2,
        LayoutRule::Packed => 3,
    }
}

fn emit_layout_err(
    err: LayoutErr,
    limits: &Limits,
    stage: Option<StageKind>,
    source_map: Option<&SourceMap>,
    span: Span,
    diags: &mut DiagnosticBag,
) {
    let (code, msg) = err.into_diag(limits);
    diags.error(code, stage, source_map, Some(span), msg);
}

enum TyShape {
    Leaf,
    Array(TypeId, ArraySize),
    Struct,
    Invalid,
}

struct LayoutCtx<'a> {
    types: &'a mut TypeArena,
    limits: &'a Limits,
    span: Span,
    source_map: Option<&'a SourceMap>,
    stage: Option<StageKind>,
    diags: &'a mut DiagnosticBag,
    memo: BTreeMap<(TypeId, u8, bool), (TypeId, InternalLayout)>,
}

impl LayoutCtx<'_> {
    #[inline]
    fn size_cap(&self) -> u64 {
        self.limits.max_type_size.min(u64::from(u32::MAX))
    }

    fn emit_err(&mut self, err: LayoutErr) {
        emit_layout_err(
            err,
            self.limits,
            self.stage,
            self.source_map,
            self.span,
            self.diags,
        );
    }

    fn layout_type(
        &mut self,
        ty: TypeId,
        rule: LayoutRule,
        row_major: bool,
        depth: usize,
    ) -> Result<(TypeId, InternalLayout), ()> {
        if depth > self.limits.max_type_depth {
            self.emit_err(LayoutErr::DepthExceeded);
            return Err(());
        }
        let key = (ty, layout_rule_key(rule), row_major);
        if let Some(&cached) = self.memo.get(&key) {
            return Ok(cached);
        }
        if ty.index() >= self.types.len() {
            self.emit_err(LayoutErr::InvalidTypeId);
            return Err(());
        }

        let shape = match self.types.get(ty) {
            Type::Scalar(_) | Type::Atomic(_) | Type::Vector { .. } | Type::Matrix { .. } => {
                TyShape::Leaf
            }
            Type::Array { elem, size, .. } => TyShape::Array(*elem, *size),
            Type::Struct(_) => TyShape::Struct,
            Type::Void
            | Type::CombinedSampler { .. }
            | Type::Texture { .. }
            | Type::SamplerObject { .. }
            | Type::Image { .. } => TyShape::Invalid,
        };

        let cap = self.size_cap();
        let result = match shape {
            TyShape::Leaf => match leaf_layout(self.types.get(ty), rule, row_major, cap) {
                Ok(layout) => (ty, layout),
                Err(err) => {
                    self.emit_err(err);
                    return Err(());
                }
            },
            TyShape::Array(elem, array_size) => {
                if is_runtime_sized(elem, self.types) {
                    self.emit_err(LayoutErr::UnsizedArrayElement);
                    return Err(());
                }
                let (new_elem, elem_layout) = self.layout_type(elem, rule, row_major, depth + 1)?;
                let layout = match array_layout_from_elem(elem_layout, array_size, rule, cap) {
                    Ok(layout) => layout,
                    Err(err) => {
                        self.emit_err(err);
                        return Err(());
                    }
                };
                let out_ty = self.types.intern(Type::Array {
                    elem: new_elem,
                    size: array_size,
                    stride: layout.stride,
                });
                (out_ty, layout)
            }
            TyShape::Struct => {
                let mut cloned = match self.types.get(ty) {
                    Type::Struct(def) => def.clone(),
                    _ => {
                        self.emit_err(LayoutErr::InvalidTypeId);
                        return Err(());
                    }
                };
                let layout = self.layout_struct_inner(&mut cloned, rule, row_major, depth + 1)?;
                let out_ty = self.types.intern(Type::Struct(cloned));
                (out_ty, layout)
            }
            TyShape::Invalid => {
                self.emit_err(LayoutErr::NotHostShareable);
                return Err(());
            }
        };

        self.memo.insert(key, result);
        Ok(result)
    }

    fn layout_struct_inner(
        &mut self,
        def: &mut StructDef,
        rule: LayoutRule,
        default_row_major: bool,
        depth: usize,
    ) -> Result<InternalLayout, ()> {
        if depth > self.limits.max_type_depth {
            self.emit_err(LayoutErr::DepthExceeded);
            return Err(());
        }

        let cap = self.size_cap();
        let mut cursor: u64 = 0;
        let mut max_align: u64 = if round_to_vec4(rule) { 16 } else { 1 };
        let honor_explicit_offsets =
            def.is_interface_block && (def.layout.is_none() || def.layout == Some(rule));
        let field_count = def.fields.len();
        let mut has_runtime = false;

        for (idx, field) in def.fields.iter_mut().enumerate() {
            if idx + 1 < field_count && is_runtime_sized(field.ty, self.types) {
                self.emit_err(LayoutErr::UnsizedNonLastMember(field.name.clone()));
                return Err(());
            }

            let field_row_major = effective_row_major(field, def.layout, default_row_major);
            let (new_field_ty, field_layout) =
                self.layout_type(field.ty, rule, field_row_major, depth)?;
            let (offset_u32, end, next_max_align) = match place_struct_field(
                cursor,
                max_align,
                &field.name,
                field.offset,
                honor_explicit_offsets,
                field_layout,
                cap,
            ) {
                Ok(res) => res,
                Err(err) => {
                    self.emit_err(err);
                    return Err(());
                }
            };

            field.ty = new_field_ty;
            field.offset = Some(offset_u32);
            // WARN(spec-reading): propagates row_major and matrix_stride through arrays and nested structs when matrices are present, GLSL 4.60 §4.4.5
            field.matrix_stride = matrix_stride_for(field.ty, rule, field_row_major, self.types);
            field.row_major = (field_row_major && field.matrix_stride.is_some())
                || type_has_row_major_field(field.ty, self.types);

            cursor = end;
            max_align = next_max_align;
            has_runtime |= field_layout.size.is_none();
        }

        let layout = match finish_struct_layout(cursor, max_align, has_runtime, cap) {
            Ok(layout) => layout,
            Err(err) => {
                self.emit_err(err);
                return Err(());
            }
        };

        def.layout = Some(rule);
        def.size = layout.min_span;
        def.align = layout.align;

        Ok(layout)
    }
}

fn encode_scalar(val: &ConstValue, scalar: ScalarTy, dst: &mut [u8]) -> Result<(), String> {
    let val = match val {
        ConstValue::Composite { elements, .. } if elements.len() == 1 => &elements[0],
        other => other,
    };
    match scalar {
        ScalarTy::Bool => {
            let bits: u32 = match *val {
                ConstValue::Bool(b) => u32::from(b),
                ConstValue::I32(v) => u32::from(v != 0),
                ConstValue::U32(v) => u32::from(v != 0),
                ConstValue::F32(v) => u32::from(v != 0.0),
                ConstValue::F64(v) => u32::from(v != 0.0),
                ConstValue::Composite { .. } => {
                    return Err("composite constant cannot be encoded as bool scalar".into());
                }
            };
            let Some(slot) = dst.get_mut(0..4) else {
                return Err("std140 scalar buffer too short for bool".into());
            };
            slot.copy_from_slice(&bits.to_le_bytes());
        }
        ScalarTy::I32 => {
            let v: i32 = match *val {
                ConstValue::I32(v) => v,
                ConstValue::U32(v) => v as i32,
                ConstValue::Bool(b) => i32::from(b),
                ConstValue::F32(v) => v as i32,
                ConstValue::F64(v) => v as i32,
                ConstValue::Composite { .. } => {
                    return Err("composite constant cannot be encoded as i32 scalar".into());
                }
            };
            let Some(slot) = dst.get_mut(0..4) else {
                return Err("std140 scalar buffer too short for i32".into());
            };
            slot.copy_from_slice(&v.to_le_bytes());
        }
        ScalarTy::U32 => {
            let v: u32 = match *val {
                ConstValue::U32(v) => v,
                ConstValue::I32(v) => v as u32,
                ConstValue::Bool(b) => u32::from(b),
                ConstValue::F32(v) => v as u32,
                ConstValue::F64(v) => v as u32,
                ConstValue::Composite { .. } => {
                    return Err("composite constant cannot be encoded as u32 scalar".into());
                }
            };
            let Some(slot) = dst.get_mut(0..4) else {
                return Err("std140 scalar buffer too short for u32".into());
            };
            slot.copy_from_slice(&v.to_le_bytes());
        }
        ScalarTy::F32 => {
            let v: f32 = match *val {
                ConstValue::F32(v) => v,
                ConstValue::F64(v) => v as f32,
                ConstValue::I32(v) => v as f32,
                ConstValue::U32(v) => v as f32,
                ConstValue::Bool(b) => {
                    if b {
                        1.0
                    } else {
                        0.0
                    }
                }
                ConstValue::Composite { .. } => {
                    return Err("composite constant cannot be encoded as f32 scalar".into());
                }
            };
            let Some(slot) = dst.get_mut(0..4) else {
                return Err("std140 scalar buffer too short for f32".into());
            };
            slot.copy_from_slice(&v.to_le_bytes());
        }
        ScalarTy::F64 => {
            let v: f64 = match *val {
                ConstValue::F64(v) => v,
                ConstValue::F32(v) => f64::from(v),
                ConstValue::I32(v) => f64::from(v),
                ConstValue::U32(v) => f64::from(v),
                ConstValue::Bool(b) => {
                    if b {
                        1.0
                    } else {
                        0.0
                    }
                }
                ConstValue::Composite { .. } => {
                    return Err("composite constant cannot be encoded as f64 scalar".into());
                }
            };
            let Some(slot) = dst.get_mut(0..8) else {
                return Err("std140 scalar buffer too short for f64".into());
            };
            slot.copy_from_slice(&v.to_le_bytes());
        }
    }
    Ok(())
}

fn encode_matrix_std140(
    val: &ConstValue,
    scalar: ScalarTy,
    cols: VecSize,
    rows: VecSize,
    row_major: bool,
    dst: &mut [u8],
) -> Result<(), String> {
    let width = scalar.byte_size() as usize;
    let c_count = cols.count() as usize;
    let r_count = rows.count() as usize;
    let num_vecs = if row_major { r_count } else { c_count };
    let stride = matrix_vec_stride(scalar, cols, rows, LayoutRule::Std140, row_major) as usize;
    let required = num_vecs * stride;
    if dst.len() < required {
        return Err(format!(
            "std140 matrix buffer too short: len {}, need at least {required}",
            dst.len()
        ));
    }

    let write_cell =
        |dst: &mut [u8], c: usize, r: usize, cell: &ConstValue| -> Result<(), String> {
            let offset = if row_major {
                r * stride + c * width
            } else {
                c * stride + r * width
            };
            let Some(slot) = dst.get_mut(offset..) else {
                return Err("std140 matrix cell offset out of bounds".into());
            };
            encode_scalar(cell, scalar, slot)
        };

    match val {
        ConstValue::Composite { elements, .. } => {
            if elements.len() == c_count
                && matches!(elements.first(), Some(ConstValue::Composite { .. }))
            {
                for (c, col_val) in elements.iter().enumerate() {
                    let ConstValue::Composite {
                        elements: col_elems,
                        ..
                    } = col_val
                    else {
                        return Err(
                            "mixed composite and scalar column elements in matrix constant".into(),
                        );
                    };
                    if col_elems.len() != r_count {
                        return Err(format!(
                            "matrix column has {} elements, expected {r_count}",
                            col_elems.len()
                        ));
                    }
                    for (r, cell) in col_elems.iter().enumerate() {
                        write_cell(dst, c, r, cell)?;
                    }
                }
            } else if elements.len() == c_count * r_count {
                for c in 0..c_count {
                    for r in 0..r_count {
                        write_cell(dst, c, r, &elements[c * r_count + r])?;
                    }
                }
            } else if elements.len() == 1 {
                for d in 0..c_count.min(r_count) {
                    write_cell(dst, d, d, &elements[0])?;
                }
            } else {
                return Err(format!(
                    "matrix constant has {} elements, expected {c_count}, {}, or 1",
                    elements.len(),
                    c_count * r_count
                ));
            }
        }
        scalar_val => {
            for d in 0..c_count.min(r_count) {
                write_cell(dst, d, d, scalar_val)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::make_field;

    fn layout_of(ty: TypeId, rule: LayoutRule, row_major: bool, types: &TypeArena) -> TypeLayout {
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);
        let res = compute_type_layout(
            ty,
            rule,
            row_major,
            types,
            &limits,
            Span::new(0, 1),
            None,
            Some(StageKind::Fragment),
            &mut diags,
        )
        .unwrap();
        assert!(!diags.has_errors());
        res
    }

    #[test]
    fn host_bool_promotion_preserves_field_offsets_and_array_stride() {
        let mut types = TypeArena::new();
        let bool_ty = types.scalar(ScalarTy::Bool);
        let bvec_ty = types.vec(ScalarTy::Bool, VecSize::Two);
        let i32_ty = types.scalar(ScalarTy::I32);
        let uvec_ty = types.vec(ScalarTy::U32, VecSize::Two);
        let array_ty = types.intern(Type::Array {
            elem: bvec_ty,
            size: ArraySize::Constant(2),
            stride: Some(16),
        });
        let source = types.intern(Type::Struct(StructDef {
            name: Some("Flags".into()),
            fields: vec![
                make_field("flag", bool_ty, Some(0)),
                make_field("flags", array_ty, Some(16)),
            ],
            layout: Some(LayoutRule::Std140),
            size: 48,
            align: 16,
            is_interface_block: false,
        }));
        let max_depth = Limits::default().max_type_depth;

        let (host, changed) = make_host_type(source, ScalarTy::I32, &mut types, 0, max_depth);
        assert!(changed);
        let Type::Struct(def) = types.get(host) else {
            panic!("expected host struct");
        };
        assert_eq!(def.name.as_deref(), Some("Flags__host"));
        assert_eq!(def.fields[0], make_field("flag", i32_ty, Some(0)));
        assert_eq!(def.fields[1].offset, Some(16));
        assert_eq!(
            types.get(def.fields[1].ty),
            &Type::Array {
                elem: uvec_ty,
                size: ArraySize::Constant(2),
                stride: Some(16),
            }
        );
    }

    #[test]
    fn double_matrix_padding_keeps_std140_size_and_resets_outer_stride() {
        let mut types = TypeArena::new();
        let matrix_ty = types.mat(ScalarTy::F64, VecSize::Three, VecSize::Three);
        let uvec_ty = types.vec(ScalarTy::U32, VecSize::Four);
        let array_ty = types.intern(Type::Array {
            elem: matrix_ty,
            size: ArraySize::Constant(2),
            stride: Some(96),
        });
        let max_depth = Limits::default().max_type_depth;

        let (padded, changed) = replace_f64_with_u32_padding(array_ty, &mut types, 0, max_depth);
        assert!(changed);
        let &Type::Array {
            elem: padded_matrix,
            size: ArraySize::Constant(2),
            stride: None,
        } = types.get(padded)
        else {
            panic!("expected array with stride to be recomputed");
        };
        assert_eq!(
            types.get(padded_matrix),
            &Type::Array {
                elem: uvec_ty,
                size: ArraySize::Constant(6),
                stride: Some(16),
            }
        );
        assert_eq!(
            layout_of(padded, LayoutRule::Std140, false, &types).size,
            layout_of(array_ty, LayoutRule::Std140, false, &types).size
        );
    }

    #[test]
    fn std140_and_std430_scalars_vectors_and_matrices() {
        let mut types = TypeArena::new();
        let f32_ty = types.intern(Type::Scalar(ScalarTy::F32));
        let f64_ty = types.intern(Type::Scalar(ScalarTy::F64));
        let vec2_ty = types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        });
        let vec3_ty = types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Three,
        });
        let dvec3_ty = types.intern(Type::Vector {
            scalar: ScalarTy::F64,
            size: VecSize::Three,
        });
        let mat2_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Two,
            rows: VecSize::Two,
        });
        let mat3_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Three,
            rows: VecSize::Three,
        });
        let mat3x2_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Three,
            rows: VecSize::Two,
        });
        let dmat3_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F64,
            cols: VecSize::Three,
            rows: VecSize::Three,
        });

        assert_eq!(
            layout_of(f32_ty, LayoutRule::Std140, false, &types),
            TypeLayout {
                size: 4,
                align: 4,
                stride: None
            }
        );
        assert_eq!(
            layout_of(f64_ty, LayoutRule::Std140, false, &types),
            TypeLayout {
                size: 8,
                align: 8,
                stride: None
            }
        );
        assert_eq!(
            layout_of(vec2_ty, LayoutRule::Std140, false, &types),
            TypeLayout {
                size: 8,
                align: 8,
                stride: None
            }
        );
        assert_eq!(
            layout_of(vec3_ty, LayoutRule::Std140, false, &types),
            TypeLayout {
                size: 12,
                align: 16,
                stride: None
            }
        );
        assert_eq!(
            layout_of(dvec3_ty, LayoutRule::Std430, false, &types),
            TypeLayout {
                size: 24,
                align: 32,
                stride: None
            }
        );
        assert_eq!(
            layout_of(mat2_ty, LayoutRule::Std140, false, &types),
            TypeLayout {
                size: 32,
                align: 16,
                stride: Some(16)
            }
        );
        assert_eq!(
            layout_of(mat2_ty, LayoutRule::Std430, false, &types),
            TypeLayout {
                size: 16,
                align: 8,
                stride: Some(8)
            }
        );
        assert_eq!(
            layout_of(mat3_ty, LayoutRule::Std140, false, &types),
            TypeLayout {
                size: 48,
                align: 16,
                stride: Some(16)
            }
        );
        assert_eq!(
            layout_of(mat3x2_ty, LayoutRule::Std430, false, &types),
            TypeLayout {
                size: 24,
                align: 8,
                stride: Some(8)
            }
        );
        assert_eq!(
            layout_of(mat3x2_ty, LayoutRule::Std430, true, &types),
            TypeLayout {
                size: 32,
                align: 16,
                stride: Some(16)
            }
        );
        assert_eq!(
            layout_of(mat3x2_ty, LayoutRule::Std140, true, &types),
            TypeLayout {
                size: 32,
                align: 16,
                stride: Some(16)
            }
        );
        assert_eq!(
            layout_of(dmat3_ty, LayoutRule::Std140, false, &types),
            TypeLayout {
                size: 96,
                align: 32,
                stride: Some(32)
            }
        );
        assert_eq!(
            layout_of(mat2_ty, LayoutRule::Shared, false, &types),
            layout_of(mat2_ty, LayoutRule::Std140, false, &types)
        );
        assert_eq!(
            layout_of(mat2_ty, LayoutRule::Packed, false, &types),
            layout_of(mat2_ty, LayoutRule::Std140, false, &types)
        );
    }

    #[test]
    fn std140_vs_std430_arrays_nested_structs_and_vec3_packing() {
        let mut types = TypeArena::new();
        let f32_ty = types.intern(Type::Scalar(ScalarTy::F32));
        let vec3_ty = types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Three,
        });
        let arr3 = types.intern(Type::Array {
            elem: f32_ty,
            size: ArraySize::Constant(3),
            stride: None,
        });
        assert_eq!(
            layout_of(arr3, LayoutRule::Std140, false, &types),
            TypeLayout {
                size: 48,
                align: 16,
                stride: Some(16)
            }
        );
        assert_eq!(
            layout_of(arr3, LayoutRule::Std430, false, &types),
            TypeLayout {
                size: 12,
                align: 4,
                stride: Some(4)
            }
        );

        let inner_ty = types.intern(Type::Struct(StructDef {
            name: Some("Inner".into()),
            fields: vec![make_field("a", f32_ty, None)],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        let mut outer_140 = StructDef {
            name: Some("Outer".into()),
            fields: vec![
                make_field("s", inner_ty, None),
                make_field("b", f32_ty, None),
                make_field("arr", arr3, None),
            ],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: true,
        };
        let l140 = layout_struct(
            &mut outer_140,
            LayoutRule::Std140,
            false,
            &mut types,
            &limits,
            Span::new(0, 1),
            None,
            Some(StageKind::Fragment),
            &mut diags,
        )
        .unwrap();
        assert_eq!(outer_140.fields[0].offset, Some(0));
        assert_eq!(outer_140.fields[1].offset, Some(16));
        assert_eq!(outer_140.fields[2].offset, Some(32));
        assert_eq!(
            l140,
            TypeLayout {
                size: 80,
                align: 16,
                stride: None
            }
        );
        assert!(matches!(
            types.get(outer_140.fields[2].ty),
            Type::Array {
                stride: Some(16),
                ..
            }
        ));

        let mut outer_430 = StructDef {
            name: Some("Outer".into()),
            fields: vec![
                make_field("s", inner_ty, None),
                make_field("b", f32_ty, None),
                make_field("v", vec3_ty, None),
                make_field("tail", f32_ty, None),
            ],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: true,
        };
        let l430 = layout_struct(
            &mut outer_430,
            LayoutRule::Std430,
            false,
            &mut types,
            &limits,
            Span::new(0, 1),
            None,
            Some(StageKind::Compute),
            &mut diags,
        )
        .unwrap();
        assert_eq!(outer_430.fields[0].offset, Some(0));
        assert_eq!(outer_430.fields[1].offset, Some(4));
        assert_eq!(outer_430.fields[2].offset, Some(16));
        assert_eq!(outer_430.fields[3].offset, Some(28));
        assert_eq!(
            l430,
            TypeLayout {
                size: 32,
                align: 16,
                stride: None
            }
        );
    }

    #[test]
    fn runtime_array_ssbo_explicit_offsets_and_max_type_size() {
        let mut types = TypeArena::new();
        let u32_ty = types.intern(Type::Scalar(ScalarTy::U32));
        let f32_ty = types.intern(Type::Scalar(ScalarTy::F32));
        let vec3_ty = types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Three,
        });
        let dyn_vec3 = types.intern(Type::Array {
            elem: vec3_ty,
            size: ArraySize::Runtime,
            stride: None,
        });
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);

        let mut ssbo = StructDef {
            name: Some("Buf".into()),
            fields: vec![
                make_field("count", u32_ty, None),
                make_field("items", dyn_vec3, None),
            ],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: true,
        };
        let ssbo_layout = layout_struct(
            &mut ssbo,
            LayoutRule::Std430,
            false,
            &mut types,
            &limits,
            Span::new(0, 1),
            None,
            Some(StageKind::Compute),
            &mut diags,
        )
        .unwrap();
        assert_eq!(ssbo.fields[0].offset, Some(0));
        assert_eq!(ssbo.fields[1].offset, Some(16));
        assert_eq!(ssbo_layout.size, 32);
        assert_eq!(ssbo_layout.align, 16);

        let mut explicit_block = StructDef {
            name: Some("Explicit".into()),
            fields: vec![
                make_field("a", f32_ty, Some(16)),
                make_field("b", f32_ty, None),
            ],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: true,
        };
        let exp_layout = layout_struct(
            &mut explicit_block,
            LayoutRule::Std140,
            false,
            &mut types,
            &limits,
            Span::new(0, 1),
            None,
            Some(StageKind::Fragment),
            &mut diags,
        )
        .unwrap();
        assert_eq!(explicit_block.fields[0].offset, Some(16));
        assert_eq!(explicit_block.fields[1].offset, Some(20));
        assert_eq!(exp_layout.size, 32);

        let big_arr = types.intern(Type::Array {
            elem: f32_ty,
            size: ArraySize::Constant(0x1000_0000),
            stride: None,
        });
        assert!(
            compute_type_layout(
                big_arr,
                LayoutRule::Std430,
                false,
                &types,
                &limits,
                Span::new(0, 1),
                None,
                None,
                &mut diags,
            )
            .is_ok()
        );
        let mut err_diags = DiagnosticBag::new(64);
        assert!(
            compute_type_layout(
                big_arr,
                LayoutRule::Std140,
                false,
                &types,
                &limits,
                Span::new(0, 1),
                None,
                None,
                &mut err_diags,
            )
            .is_err()
        );
        assert_eq!(err_diags.as_slice()[0].code, DiagCode::TypeTooLarge);
    }

    #[test]
    fn encode_const_std140_writes_exact_bytes_and_padding() {
        let mut types = TypeArena::new();
        let f32_ty = types.intern(Type::Scalar(ScalarTy::F32));
        let i32_ty = types.intern(Type::Scalar(ScalarTy::I32));
        let vec3_ty = types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Three,
        });
        let mat3_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Three,
            rows: VecSize::Three,
        });
        let mat4_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Four,
            rows: VecSize::Four,
        });
        let arr3_ty = types.intern(Type::Array {
            elem: f32_ty,
            size: ArraySize::Constant(3),
            stride: Some(16),
        });

        // Bool promoted to i32 in uniform block.
        let mut buf = [0u8; 4];
        try_encode_const_std140(&ConstValue::Bool(true), i32_ty, &types, &mut buf).unwrap();
        assert_eq!(u32::from_le_bytes(buf), 1);

        // mat3 with nested column vectors (48 bytes with 4-byte column pad).
        let mat3_val = ConstValue::Composite {
            ty: mat3_ty,
            elements: vec![
                ConstValue::Composite {
                    ty: vec3_ty,
                    elements: vec![
                        ConstValue::F32(1.0),
                        ConstValue::F32(2.0),
                        ConstValue::F32(3.0),
                    ],
                },
                ConstValue::Composite {
                    ty: vec3_ty,
                    elements: vec![
                        ConstValue::F32(4.0),
                        ConstValue::F32(5.0),
                        ConstValue::F32(6.0),
                    ],
                },
                ConstValue::Composite {
                    ty: vec3_ty,
                    elements: vec![
                        ConstValue::F32(7.0),
                        ConstValue::F32(8.0),
                        ConstValue::F32(9.0),
                    ],
                },
            ],
        };
        let mut mat3_bytes = [0u8; 48];
        try_encode_const_std140(&mat3_val, mat3_ty, &types, &mut mat3_bytes).unwrap();
        let words: Vec<u32> = mat3_bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&c| u32::from_le_bytes(c))
            .collect();
        let f = |x: f32| x.to_bits();
        assert_eq!(
            words,
            vec![
                f(1.0),
                f(2.0),
                f(3.0),
                0,
                f(4.0),
                f(5.0),
                f(6.0),
                0,
                f(7.0),
                f(8.0),
                f(9.0),
                0,
            ]
        );

        // Diagonal scalar mat4(1.0).
        let mut mat4_bytes = [0u8; 64];
        try_encode_const_std140(&ConstValue::F32(1.0), mat4_ty, &types, &mut mat4_bytes).unwrap();
        let words4: Vec<u32> = mat4_bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&c| u32::from_le_bytes(c))
            .collect();
        assert_eq!(
            words4,
            vec![
                f(1.0),
                0,
                0,
                0,
                0,
                f(1.0),
                0,
                0,
                0,
                0,
                f(1.0),
                0,
                0,
                0,
                0,
                f(1.0)
            ]
        );

        // float[3] array with 16-byte std140 stride.
        let arr_val = ConstValue::Composite {
            ty: arr3_ty,
            elements: vec![
                ConstValue::F32(0.125),
                ConstValue::F32(0.375),
                ConstValue::F32(0.875),
            ],
        };
        let mut arr_bytes = [0u8; 48];
        try_encode_const_std140(&arr_val, arr3_ty, &types, &mut arr_bytes).unwrap();
        let arr_words: Vec<u32> = arr_bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&c| u32::from_le_bytes(c))
            .collect();
        assert_eq!(
            arr_words,
            vec![f(0.125), 0, 0, 0, f(0.375), 0, 0, 0, f(0.875), 0, 0, 0]
        );
    }

    #[test]
    fn row_major_records_metadata_for_nested_structs_and_matrix_arrays() {
        let mut types = TypeArena::new();
        let f32_ty = types.intern(Type::Scalar(ScalarTy::F32));
        let vec4_ty = types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        });
        let mat3x2_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Three,
            rows: VecSize::Two,
        });
        let mat2x3_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Two,
            rows: VecSize::Three,
        });
        let mat2x3_arr = types.intern(Type::Array {
            elem: mat2x3_ty,
            size: ArraySize::Constant(2),
            stride: None,
        });
        let inner_ty = types.intern(Type::Struct(StructDef {
            name: Some("Inner".into()),
            fields: vec![
                make_field("pad", f32_ty, None),
                make_field("m", mat3x2_ty, None),
                make_field("arr", mat2x3_arr, None),
            ],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));
        let inner_arr = types.intern(Type::Array {
            elem: inner_ty,
            size: ArraySize::Constant(2),
            stride: None,
        });
        let no_mat_ty = types.intern(Type::Struct(StructDef {
            name: Some("NoMat".into()),
            fields: vec![
                make_field("a", f32_ty, None),
                make_field("b", vec4_ty, None),
            ],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));

        let mut blk = StructDef {
            name: Some("RowMajorBuf".into()),
            fields: vec![
                make_field("scalar", f32_ty, None),
                make_field("mat_arr", mat2x3_arr, None),
                make_field("nested", inner_ty, None),
                make_field("nested_arr", inner_arr, None),
                make_field("plain", no_mat_ty, None),
            ],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: true,
        };
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);
        let layout = layout_struct(
            &mut blk,
            LayoutRule::Std430,
            true,
            &mut types,
            &limits,
            Span::new(0, 1),
            None,
            Some(StageKind::Compute),
            &mut diags,
        )
        .unwrap();
        assert!(!diags.has_errors());

        assert!(!blk.fields[0].row_major);
        assert_eq!(blk.fields[0].offset, Some(0));

        // mat2x3 row-major in std430 = 3 rows of vec2 (align 8, stride 8, size 24); array of 2 = 48.
        assert!(blk.fields[1].row_major);
        assert_eq!(blk.fields[1].offset, Some(8));
        assert_eq!(blk.fields[1].matrix_stride, Some(8));
        assert!(matches!(
            types.get(blk.fields[1].ty),
            Type::Array {
                stride: Some(24),
                ..
            }
        ));

        // nested Inner: pad@0, mat3x2(row-major: 2 rows of vec3, align 16, size 32)@16, mat2x3[2]@48..96 -> size 96, align 16.
        assert!(blk.fields[2].row_major);
        assert_eq!(blk.fields[2].offset, Some(64));
        let Type::Struct(nested_def) = types.get(blk.fields[2].ty) else {
            panic!("expected materialized nested struct");
        };
        assert_eq!(nested_def.layout, Some(LayoutRule::Std430));
        assert_eq!(nested_def.size, 96);
        assert_eq!(nested_def.align, 16);
        assert!(!nested_def.fields[0].row_major);
        assert!(nested_def.fields[1].row_major);
        assert_eq!(nested_def.fields[1].offset, Some(16));
        assert_eq!(nested_def.fields[1].matrix_stride, Some(16));
        assert!(nested_def.fields[2].row_major);
        assert_eq!(nested_def.fields[2].offset, Some(48));
        assert_eq!(nested_def.fields[2].matrix_stride, Some(8));

        // nested_arr: 2 * 96 = 192 starting at 160 -> ends at 352.
        assert!(blk.fields[3].row_major);
        assert_eq!(blk.fields[3].offset, Some(160));
        assert!(matches!(
            types.get(blk.fields[3].ty),
            Type::Array {
                stride: Some(96),
                ..
            }
        ));

        // Matrix-free struct must not be flagged row_major.
        assert!(!blk.fields[4].row_major);
        assert_eq!(blk.fields[4].offset, Some(352));
        assert_eq!(layout.size, 384);
    }

    #[test]
    fn try_encode_const_std140_rejects_mismatches_and_short_buffers() {
        let mut types = TypeArena::new();
        let f32_ty = types.intern(Type::Scalar(ScalarTy::F32));
        let vec3_ty = types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Three,
        });
        let arr2_ty = types.intern(Type::Array {
            elem: f32_ty,
            size: ArraySize::Constant(2),
            stride: Some(16),
        });
        let void_ty = types.intern(Type::Void);

        let mut short = [0u8; 2];
        assert!(
            try_encode_const_std140(&ConstValue::F32(1.0), f32_ty, &types, &mut short).is_err()
        );

        let mut ok_buf = [0u8; 32];
        let bad_vec = ConstValue::Composite {
            ty: vec3_ty,
            elements: vec![ConstValue::F32(1.0), ConstValue::F32(2.0)],
        };
        assert!(try_encode_const_std140(&bad_vec, vec3_ty, &types, &mut ok_buf).is_err());
        assert!(
            try_encode_const_std140(&ConstValue::F32(1.0), arr2_ty, &types, &mut ok_buf).is_err()
        );
        assert!(
            try_encode_const_std140(&ConstValue::F32(1.0), void_ty, &types, &mut ok_buf).is_err()
        );
        assert!(
            try_encode_const_std140(
                &ConstValue::F32(1.0),
                TypeId::from_raw(999),
                &types,
                &mut ok_buf
            )
            .is_err()
        );
    }

    #[test]
    fn deep_types_past_64_work_without_silent_cutoff() {
        let mut types = TypeArena::new();
        let mat2_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Two,
            rows: VecSize::Two,
        });
        let mut ty = mat2_ty;
        for _ in 0..70 {
            ty = types.intern(Type::Array {
                elem: ty,
                size: ArraySize::Constant(1),
                stride: None,
            });
        }
        assert_eq!(
            matrix_stride_for(ty, LayoutRule::Std430, false, &types),
            Some(8)
        );

        let mut val = ConstValue::F32(1.0);
        let mut cur_ty = mat2_ty;
        for _ in 0..70 {
            cur_ty = types.intern(Type::Array {
                elem: cur_ty,
                size: ArraySize::Constant(1),
                stride: Some(32),
            });
            val = ConstValue::Composite {
                ty: cur_ty,
                elements: vec![val],
            };
        }
        let mut bytes = [0u8; 32];
        try_encode_const_std140(&val, cur_ty, &types, &mut bytes).unwrap();
        let words: Vec<u32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&c| u32::from_le_bytes(c))
            .collect();
        let one = 1.0f32.to_bits();
        assert_eq!(words, vec![one, 0, 0, 0, 0, one, 0, 0]);
    }

    #[test]
    fn align_up_helpers_handle_boundaries_and_overflow() {
        assert_eq!(align_up_u32(0, 16), Some(0));
        assert_eq!(align_up_u32(1, 0), Some(1));
        assert_eq!(align_up_u32(5, 1), Some(5));
        assert_eq!(align_up_u32(12, 16), Some(16));
        assert_eq!(align_up_u32(16, 16), Some(16));
        assert_eq!(align_up_u32(7, 12), Some(12));
        assert_eq!(align_up_u32(u32::MAX, 1), Some(u32::MAX));
        assert_eq!(align_up_u32(0xffff_fff0, 16), Some(0xffff_fff0));
        assert_eq!(align_up_u32(0xffff_fff1, 16), None);

        assert_eq!(align_up_u64(0, 16), Some(0));
        assert_eq!(align_up_u64(5, 0), Some(5));
        assert_eq!(align_up_u64(5, 1), Some(5));
        assert_eq!(align_up_u64(13, 16), Some(16));
        assert_eq!(align_up_u64(16, 16), Some(16));
        assert_eq!(align_up_u64(u64::MAX, 1), Some(u64::MAX));
        assert_eq!(align_up_u64(u64::MAX - 15, 16), Some(u64::MAX - 15));
        assert_eq!(align_up_u64(u64::MAX - 14, 16), None);
    }

    #[test]
    fn mixed_major_block_preserves_member_layout_when_materialized_again() {
        use crate::env::Environment;
        use crate::sym::SymbolKind;
        use crate::test_util::check_stage_src;

        let source = r#"#version 460 core
layout(std140, row_major, binding=0) uniform B {
    layout(column_major) mat2x3 c;
    mat2x3 r;
};
layout(location=0) out vec4 o;
void main(){ o=vec4(c[0]+r[0],1); }
"#;
        let limits = Limits::default();
        let (mut stage, mut diags) = check_stage_src(
            StageKind::Fragment,
            source,
            &Environment::default(),
            &limits,
        );
        assert!(!diags.has_errors(), "{:?}", diags.as_slice());
        let block = stage
            .globals
            .iter()
            .map(|&id| stage.symbols.symbols.get(id))
            .find(|sym| matches!(&sym.kind, SymbolKind::UniformBlock { block_name } if block_name == "B"))
            .expect("uniform block B");
        let (block_ty, span) = (block.ty, block.span);
        let assert_layout = |ty, types: &TypeArena| {
            let Type::Struct(def) = types.get(ty) else {
                panic!("expected block struct");
            };
            assert_eq!(def.layout, Some(LayoutRule::Std140));
            assert_eq!(def.size, 80);
            assert_eq!(def.align, 16);
            assert_eq!(def.fields.len(), 2);
            for (field, (name, offset, row_major)) in
                def.fields.iter().zip([("c", 0, false), ("r", 32, true)])
            {
                assert_eq!(field.name, name);
                assert_eq!(field.offset, Some(offset));
                assert_eq!(field.matrix_stride, Some(16));
                assert_eq!(field.row_major, row_major, "{name}");
                assert_eq!(
                    types.get(field.ty),
                    &Type::Matrix {
                        scalar: ScalarTy::F32,
                        cols: VecSize::Two,
                        rows: VecSize::Three,
                    }
                );
            }
        };
        assert_layout(block_ty, &stage.types);

        let expected = TypeLayout {
            size: 80,
            align: 16,
            stride: None,
        };
        for inherited_row_major in [false, true] {
            assert_eq!(
                query_type_layout(
                    block_ty,
                    LayoutRule::Std140,
                    inherited_row_major,
                    &stage.types,
                    limits.max_type_depth,
                ),
                Some(expected)
            );
            let (ty, layout) = materialize_type_layout(
                block_ty,
                LayoutRule::Std140,
                inherited_row_major,
                &mut stage.types,
                &limits,
                &mut diags,
                span,
                StageKind::Fragment,
                &stage.source_map,
            )
            .unwrap_or_else(|| panic!("materialization failed: {:?}", diags.as_slice()));
            assert_eq!(layout, expected);
            assert_layout(ty, &stage.types);
        }

        let mut nested = StructFieldTy::plain("nested", block_ty);
        nested.row_major = true;
        let parent_ty = stage.types.intern(Type::Struct(StructDef {
            name: None,
            fields: vec![nested],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));
        let Type::Struct(def) = stage.types.get(block_ty) else {
            panic!("expected block struct");
        };
        let matrix = ConstValue::Composite {
            ty: def.fields[0].ty,
            elements: [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]
                .into_iter()
                .map(ConstValue::F32)
                .collect(),
        };
        let parent = ConstValue::Composite {
            ty: parent_ty,
            elements: vec![ConstValue::Composite {
                ty: block_ty,
                elements: vec![matrix.clone(), matrix],
            }],
        };
        let mut bytes = [0u8; 80];
        try_encode_const_std140(&parent, parent_ty, &stage.types, &mut bytes).unwrap();
        let (words, _) = bytes.as_chunks::<4>();
        assert_eq!(
            words
                .iter()
                .copied()
                .map(f32::from_le_bytes)
                .collect::<Vec<_>>(),
            [
                1.0, 2.0, 3.0, 0.0, 4.0, 5.0, 6.0, 0.0, 1.0, 4.0, 0.0, 0.0, 2.0, 5.0, 0.0, 0.0,
                3.0, 6.0, 0.0, 0.0,
            ]
        );
    }

    #[test]
    fn query_and_materialize_type_layout_cover_runtime_row_major_and_depth() {
        let mut types = TypeArena::new();
        let u32_ty = types.scalar(ScalarTy::U32);
        let f32_ty = types.scalar(ScalarTy::F32);
        let vec3_ty = types.vec(ScalarTy::F32, VecSize::Three);
        let mat3x2_ty = types.mat(ScalarTy::F32, VecSize::Three, VecSize::Two);
        let arr3_ty = types.intern(Type::Array {
            elem: f32_ty,
            size: ArraySize::Constant(3),
            stride: None,
        });
        let dyn_vec3_ty = types.intern(Type::Array {
            elem: vec3_ty,
            size: ArraySize::Runtime,
            stride: None,
        });
        let ssbo_ty = types.intern(Type::Struct(StructDef {
            name: Some("RuntimeBuf".into()),
            fields: vec![
                make_field("count", u32_ty, None),
                make_field("items", dyn_vec3_ty, None),
            ],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: true,
        }));
        let nested_ty = types.intern(Type::Struct(StructDef {
            name: Some("Nested".into()),
            fields: vec![
                make_field("a", f32_ty, None),
                make_field("arr", arr3_ty, None),
            ],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));
        let void_ty = types.intern(Type::Void);

        assert_eq!(
            query_type_layout(mat3x2_ty, LayoutRule::Std430, false, &types, 16),
            Some(TypeLayout {
                size: 24,
                align: 8,
                stride: Some(8),
            })
        );
        assert_eq!(
            query_type_layout(mat3x2_ty, LayoutRule::Std430, true, &types, 16),
            Some(TypeLayout {
                size: 32,
                align: 16,
                stride: Some(16),
            })
        );
        assert_eq!(
            query_type_layout(dyn_vec3_ty, LayoutRule::Std430, false, &types, 16),
            None
        );
        assert_eq!(
            query_type_layout(ssbo_ty, LayoutRule::Std430, false, &types, 16),
            None
        );
        assert_eq!(
            query_type_layout(nested_ty, LayoutRule::Std430, false, &types, 1),
            None
        );
        assert_eq!(
            query_type_layout(void_ty, LayoutRule::Std430, false, &types, 16),
            None
        );

        let limits = Limits::default();
        let source_map = SourceMap::default();
        let mut diags = DiagnosticBag::new(64);
        let (mat_ty, mat_layout) = materialize_type_layout(
            nested_ty,
            LayoutRule::Std140,
            false,
            &mut types,
            &limits,
            &mut diags,
            Span::new(0, 1),
            StageKind::Fragment,
            &source_map,
        )
        .unwrap();
        assert!(!diags.has_errors());
        assert_eq!(
            mat_layout,
            TypeLayout {
                size: 64,
                align: 16,
                stride: None,
            }
        );
        let Type::Struct(mat_def) = types.get(mat_ty) else {
            panic!("expected materialized struct");
        };
        assert_eq!(mat_def.layout, Some(LayoutRule::Std140));
        assert_eq!(mat_def.fields[0].offset, Some(0));
        assert_eq!(mat_def.fields[1].offset, Some(16));
        assert!(matches!(
            types.get(mat_def.fields[1].ty),
            Type::Array {
                stride: Some(16),
                ..
            }
        ));
    }

    #[test]
    fn query_materialized_layout_honors_stored_strides_matrix_stride_and_runtime_align() {
        let mut types = TypeArena::new();
        let f32_ty = types.scalar(ScalarTy::F32);
        let atomic_u32_ty = types.intern(Type::Atomic(ScalarTy::U32));
        let mat2_ty = types.mat(ScalarTy::F32, VecSize::Two, VecSize::Two);
        let mat2x3_ty = types.mat(ScalarTy::F32, VecSize::Two, VecSize::Three);
        let std140_arr4 = types.intern(Type::Array {
            elem: f32_ty,
            size: ArraySize::Constant(4),
            stride: Some(16),
        });
        let split_uvec4 = types.intern(Type::Array {
            elem: atomic_u32_ty,
            size: ArraySize::Constant(4),
            stride: Some(4),
        });
        let dyn_split_uvec4 = types.intern(Type::Array {
            elem: split_uvec4,
            size: ArraySize::Runtime,
            stride: Some(16),
        });
        let mat2x3_arr2 = types.intern(Type::Array {
            elem: mat2x3_ty,
            size: ArraySize::Constant(2),
            stride: None,
        });
        let laid_out_struct = types.intern(Type::Struct(StructDef {
            name: Some("Upgraded".into()),
            fields: vec![make_field("v", split_uvec4, None)],
            layout: Some(LayoutRule::Std140),
            size: 32,
            align: 16,
            is_interface_block: false,
        }));
        let runtime_struct = types.intern(Type::Struct(StructDef {
            name: Some("RuntimeUpgraded".into()),
            fields: vec![make_field("tail", dyn_split_uvec4, None)],
            layout: Some(LayoutRule::Std430),
            size: 16,
            align: 16,
            is_interface_block: true,
        }));
        let void_ty = types.intern(Type::Void);

        // Explicit std140 matrix_stride yields 32-byte size with Naga natural align 8.
        assert_eq!(
            query_materialized_layout(mat2_ty, Some(16), false, &types, 16),
            Ok(NaturalLayout {
                size: Some(32),
                align: 8,
                stride: Some(16),
            })
        );
        // Propagates row_major and matrix_stride through arrays of matrices.
        assert_eq!(
            query_materialized_layout(mat2x3_arr2, Some(16), true, &types, 16),
            Ok(NaturalLayout {
                size: Some(96),
                align: 8,
                stride: Some(48),
            })
        );
        // Stored strides on mixed std140 array and split atomic vector are both honored.
        assert_eq!(
            query_materialized_layout(std140_arr4, None, false, &types, 16),
            Ok(NaturalLayout {
                size: Some(64),
                align: 4,
                stride: Some(16),
            })
        );
        assert_eq!(
            query_materialized_layout(split_uvec4, None, false, &types, 16),
            Ok(NaturalLayout {
                size: Some(16),
                align: 4,
                stride: Some(4),
            })
        );
        // Runtime array reports size None while preserving element alignment and stride.
        assert_eq!(
            query_materialized_layout(dyn_split_uvec4, None, false, &types, 16),
            Ok(NaturalLayout {
                size: None,
                align: 4,
                stride: Some(16),
            })
        );
        // Structs honor stored size/align and return size None when ending in a runtime array.
        assert_eq!(
            query_materialized_layout(laid_out_struct, None, false, &types, 16),
            Ok(NaturalLayout {
                size: Some(32),
                align: 16,
                stride: None,
            })
        );
        assert_eq!(
            query_materialized_layout(runtime_struct, None, false, &types, 16),
            Ok(NaturalLayout {
                size: None,
                align: 16,
                stride: None,
            })
        );
        // Distinguishes depth overflow from non-layoutable types.
        assert_eq!(
            query_materialized_layout(dyn_split_uvec4, None, false, &types, 1),
            Err(LayoutQueryError::DepthExceeded)
        );
        assert_eq!(
            query_materialized_layout(void_ty, None, false, &types, 16),
            Err(LayoutQueryError::NotLayoutable)
        );
    }

    #[test]
    fn plain_struct_ignores_row_major_for_natural_layout_while_block_honors_it() {
        let mut types = TypeArena::new();
        let f32_ty = types.scalar(ScalarTy::F32);
        let mat2x3_ty = types.mat(ScalarTy::F32, VecSize::Two, VecSize::Three);

        let mut rm_field = make_field("m", mat2x3_ty, None);
        rm_field.row_major = true;
        let mut inner = StructDef {
            name: Some("LocalMat".into()),
            fields: vec![rm_field, make_field("tail", f32_ty, None)],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        };
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);
        let plain_layout = layout_plain_struct(
            &mut inner,
            &[Span::new(10, 20), Span::new(25, 35)],
            &types,
            &limits,
            Span::new(0, 40),
            None,
            StageKind::Compute,
            &mut diags,
        )
        .unwrap();
        assert!(!diags.has_errors());
        // Column-major mat2x3 (2 cols of vec3: align 16, size 32) + float (4) -> aligned 48, align 16.
        assert_eq!(
            plain_layout,
            TypeLayout {
                size: 48,
                align: 16,
                stride: None,
            }
        );
        assert_eq!(inner.layout, None);
        assert_eq!(inner.size, 48);
        assert_eq!(inner.align, 16);
        assert_eq!(inner.fields[0].offset, None);
        assert_eq!(inner.fields[1].offset, None);
        assert!(inner.fields[0].row_major);

        // Nested plain struct also ignores inner row_major for natural layout.
        let inner_ty = types.intern(Type::Struct(inner));
        let mut outer_plain = StructDef {
            name: Some("OuterLocal".into()),
            fields: vec![
                make_field("a", f32_ty, None),
                make_field("inner", inner_ty, None),
            ],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        };
        let outer_layout = layout_plain_struct(
            &mut outer_plain,
            &[Span::new(10, 15), Span::new(20, 30)],
            &types,
            &limits,
            Span::new(0, 35),
            None,
            StageKind::Compute,
            &mut diags,
        )
        .unwrap();
        assert!(!diags.has_errors());
        assert_eq!(
            outer_layout,
            TypeLayout {
                size: 64,
                align: 16,
                stride: None,
            }
        );
        assert_eq!(outer_plain.fields[0].offset, None);
        assert_eq!(outer_plain.fields[1].offset, None);

        // Materializing the same struct inside a std430 block still honors m's row_major qualifier.
        let mut blk = StructDef {
            name: Some("Buf".into()),
            fields: vec![make_field("s", inner_ty, None)],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: true,
        };
        let blk_layout = layout_struct(
            &mut blk,
            LayoutRule::Std430,
            false,
            &mut types,
            &limits,
            Span::new(0, 40),
            None,
            Some(StageKind::Compute),
            &mut diags,
        )
        .unwrap();
        assert!(!diags.has_errors());
        // Row-major mat2x3 in std430 (3 rows of vec2: align 8, size 24) + float @ 24 -> size 32, align 8.
        assert_eq!(
            blk_layout,
            TypeLayout {
                size: 32,
                align: 8,
                stride: None,
            }
        );
        let Type::Struct(mat_inner) = types.get(blk.fields[0].ty) else {
            panic!("expected materialized nested struct");
        };
        assert_eq!(mat_inner.layout, Some(LayoutRule::Std430));
        assert_eq!(mat_inner.size, 32);
        assert_eq!(mat_inner.align, 8);
        assert_eq!(mat_inner.fields[0].offset, Some(0));
        assert_eq!(mat_inner.fields[0].matrix_stride, Some(8));
        assert_eq!(mat_inner.fields[1].offset, Some(24));
    }

    #[test]
    fn local_struct_with_row_major_matrix_compiles_and_validates_all_backends() {
        use crate::compile_program;
        use crate::env::{Environment, ProgramInput, StageSource};
        use crate::pp::NoIncludes;
        use crate::test_util::{BackendCheckOpts, validate_compiled_program};

        let src = r#"#version 450 core
layout(local_size_x = 1) in;
struct LocalMat {
    float head;
    layout(row_major) mat2x3 m;
    float tail;
};
layout(std430, set = 0, binding = 0) buffer Out {
    LocalMat buf_s;
    float out_val;
};
void main() {
    LocalMat s;
    s.head = 1.0;
    s.m = mat2x3(1.0, 2.0, 3.0, 4.0, 5.0, 6.0);
    s.tail = 7.0;
    out_val = s.head + s.m[1][2] + s.tail + buf_s.m[0][1];
}
"#;
        let env = Environment::default();
        let limits = Limits::default();
        let includes = NoIncludes;
        let stages = [StageSource {
            stage: StageKind::Compute,
            file: "local_row_major.comp",
            dir: "",
            source: src,
        }];
        let input = ProgramInput {
            stages: &stages,
            env: &env,
            limits: &limits,
            includes: &includes,
            allow_extra_resource: None,
        };
        let compiled = compile_program(&input)
            .unwrap_or_else(|e| panic!("compile failed: {:?}", e.diagnostics));
        validate_compiled_program(&compiled, BackendCheckOpts::default());
    }
}
