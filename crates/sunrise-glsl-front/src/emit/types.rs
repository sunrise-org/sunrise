use std::collections::BTreeMap;
use std::num::NonZeroU32;

use crate::diag::{DiagCode, Diagnostic, Severity};
use crate::hir::{HirFuncId, StageEntryInterface, TypedStage};
use crate::sema::const_eval::flatten_const_scalars;
use crate::sema::layout::align_up_u32;
use crate::span::{SourceMap, Span};
use crate::stage::StageKind;
use crate::sym::{ConstValue, SymbolId, SymbolKind};
use crate::types::{
    ArraySize, ImageDim, ImageFormat, LayoutRule, SampledKind, ScalarTy, StorageAccess, StructDef,
    Type, TypeArena, TypeId, VecSize,
};

const MAX_EMIT_DEPTH: usize = 256;

pub(crate) struct ModuleContext {
    pub module: naga::Module,
    pub type_map: BTreeMap<TypeId, naga::Handle<naga::Type>>,
    pub global_map: BTreeMap<SymbolId, naga::Handle<naga::GlobalVariable>>,
    pub const_map: BTreeMap<SymbolId, naga::Handle<naga::Constant>>,
    pub func_map: BTreeMap<HirFuncId, naga::Handle<naga::Function>>,
    pub diagnostics: Vec<Diagnostic>,
    stage_kind: Option<StageKind>,
    source_map: Option<SourceMap>,
}

impl ModuleContext {
    pub(crate) fn new() -> Self {
        Self {
            module: naga::Module::default(),
            type_map: BTreeMap::new(),
            global_map: BTreeMap::new(),
            const_map: BTreeMap::new(),
            func_map: BTreeMap::new(),
            diagnostics: Vec::new(),
            stage_kind: None,
            source_map: None,
        }
    }

    fn push_error(&mut self, code: DiagCode, span: Option<Span>, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic::new(
            Severity::Error,
            code,
            self.stage_kind,
            self.source_map.as_ref(),
            span,
            message,
        ));
    }

    fn align_up_or_error(&mut self, value: u32, align: u32, span: Option<Span>) -> u32 {
        // WARN(spec-reading): report TypeTooLarge on u32 alignment overflow instead of saturating, GLSL 4.60 no rule found
        match align_up_u32(value, align) {
            Some(aligned) => aligned,
            None => {
                self.push_error(
                    DiagCode::TypeTooLarge,
                    span,
                    format!("type layout alignment overflow ({value} aligned to {align})"),
                );
                u32::MAX
            }
        }
    }

    pub(crate) fn insert_scalar_type(&mut self, s: ScalarTy) -> naga::Handle<naga::Type> {
        self.module.types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Scalar(emit_scalar(s)),
            },
            naga::Span::UNDEFINED,
        )
    }

    pub(crate) fn insert_vec_type(
        &mut self,
        s: ScalarTy,
        size: VecSize,
    ) -> naga::Handle<naga::Type> {
        self.module.types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Vector {
                    size: emit_vec_size(size),
                    scalar: emit_scalar(s),
                },
            },
            naga::Span::UNDEFINED,
        )
    }

    pub(crate) fn insert_scalar_or_vec_type(
        &mut self,
        s: ScalarTy,
        size: Option<VecSize>,
    ) -> naga::Handle<naga::Type> {
        match size {
            Some(sz) => self.insert_vec_type(s, sz),
            None => self.insert_scalar_type(s),
        }
    }

    pub(crate) fn emit_type(&mut self, ty: TypeId, types: &TypeArena) -> naga::Handle<naga::Type> {
        self.emit_type_inner(ty, types, 0, None, false)
    }

    fn emit_type_at(
        &mut self,
        ty: TypeId,
        types: &TypeArena,
        span: Option<Span>,
    ) -> naga::Handle<naga::Type> {
        self.emit_type_inner(ty, types, 0, span, false)
    }

    fn emit_buffer_type_at(
        &mut self,
        ty: TypeId,
        types: &TypeArena,
        span: Option<Span>,
    ) -> naga::Handle<naga::Type> {
        self.validate_buffer_matrix_layouts(ty, types, false, None, false, "<block>", 0, span);
        self.emit_type_inner(ty, types, 0, span, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn validate_buffer_matrix_layouts(
        &mut self,
        ty: TypeId,
        types: &TypeArena,
        inherited_rm: bool,
        matrix_stride: Option<u32>,
        in_std140: bool,
        field_name: &str,
        depth: usize,
        span: Option<Span>,
    ) {
        if depth >= MAX_EMIT_DEPTH {
            return;
        }
        match types.get(ty) {
            // WARN(spec-reading): refuse buffer-bound structs with unlowered row_major or non-native matrix strides as InternalError rather than emitting silent wrong strides, GLSL 4.60 §7.6.2.2
            Type::Matrix { scalar, cols, rows } => {
                if inherited_rm {
                    self.push_error(
                        DiagCode::InternalError,
                        span,
                        format!(
                            "unlowered row_major matrix ({}x{}) in buffer field `{field_name}` reached Naga emit",
                            cols.count(),
                            rows.count()
                        ),
                    );
                    return;
                }
                let nat_stride = naga_matrix_natural_stride(*rows, *scalar);
                if let Some(req_stride) = matrix_stride {
                    if req_stride != nat_stride {
                        self.push_error(
                            DiagCode::InternalError,
                            span,
                            format!(
                                "unlowered matrix ({}x{}) in buffer field `{field_name}` requires stride {req_stride}, but Naga natural column stride is {nat_stride}",
                                cols.count(),
                                rows.count()
                            ),
                        );
                    }
                } else if in_std140 && nat_stride < 16 {
                    self.push_error(
                        DiagCode::InternalError,
                        span,
                        format!(
                            "unlowered std140 matrix ({}x{}) in buffer field `{field_name}` requires 16-byte stride, but Naga natural column stride is {nat_stride}",
                            cols.count(),
                            rows.count()
                        ),
                    );
                }
            }
            Type::Array { elem, .. } => {
                self.validate_buffer_matrix_layouts(
                    *elem,
                    types,
                    inherited_rm,
                    matrix_stride,
                    in_std140,
                    field_name,
                    depth + 1,
                    span,
                );
            }
            Type::Struct(def) => {
                let struct_std140 = matches!(
                    def.layout,
                    Some(LayoutRule::Std140 | LayoutRule::Shared | LayoutRule::Packed)
                ) || (def.layout.is_none() && in_std140);
                let materialized = def.layout.is_some();
                for field in &def.fields {
                    let child_rm = if materialized {
                        field.row_major
                    } else {
                        field.row_major || inherited_rm
                    };
                    self.validate_buffer_matrix_layouts(
                        field.ty,
                        types,
                        child_rm,
                        field.matrix_stride,
                        struct_std140,
                        &field.name,
                        depth + 1,
                        span,
                    );
                }
            }
            _ => {}
        }
    }

    fn emit_type_inner(
        &mut self,
        ty: TypeId,
        types: &TypeArena,
        depth: usize,
        span: Option<Span>,
        in_buffer: bool,
    ) -> naga::Handle<naga::Type> {
        if let Some(&handle) = self.type_map.get(&ty) {
            return handle;
        }
        if depth >= MAX_EMIT_DEPTH {
            self.push_error(
                DiagCode::TypeDepthExceeded,
                span,
                "type nesting depth exceeded during Naga emit",
            );
            return self.insert_scalar_type(ScalarTy::U32);
        }

        let naga_ty = match types.get(ty) {
            Type::Void => {
                self.push_error(
                    DiagCode::InternalError,
                    span,
                    "cannot emit void as a Naga value type",
                );
                naga::Type {
                    name: None,
                    inner: naga::TypeInner::Scalar(naga::Scalar::U32),
                }
            }
            Type::Scalar(scalar) => naga::Type {
                name: None,
                inner: naga::TypeInner::Scalar(emit_scalar(*scalar)),
            },
            Type::Vector { scalar, size } => naga::Type {
                name: None,
                inner: naga::TypeInner::Vector {
                    size: emit_vec_size(*size),
                    scalar: emit_scalar(*scalar),
                },
            },
            // WARN(spec-reading): emit GLSL matrices as column-major naga::TypeInner::Matrix with natural Naga column stride; row_major and std140 2-row f32 matrices must be lowered before emit, GLSL 4.60 §7.6.2.2
            Type::Matrix { scalar, cols, rows } => {
                let naga_scalar = if scalar.is_float() {
                    emit_scalar(*scalar)
                } else {
                    self.push_error(
                        DiagCode::InternalError,
                        span,
                        format!("non-float matrix scalar `{scalar:?}` reached Naga emit"),
                    );
                    naga::Scalar::F32
                };
                naga::Type {
                    name: None,
                    inner: naga::TypeInner::Matrix {
                        columns: emit_vec_size(*cols),
                        rows: emit_vec_size(*rows),
                        scalar: naga_scalar,
                    },
                }
            }
            Type::Atomic(scalar) => {
                let naga_scalar = match emit_atomic_scalar(*scalar) {
                    Some(s) => s,
                    None => {
                        self.push_error(
                            DiagCode::UnsupportedFeature,
                            span,
                            format!("atomic `{scalar:?}` is not supported"),
                        );
                        naga::Scalar::U32
                    }
                };
                naga::Type {
                    name: None,
                    inner: naga::TypeInner::Atomic(naga_scalar),
                }
            }
            // WARN(spec-reading): reject zero-length arrays and misaligned explicit strides while mapping runtime arrays to ArraySize::Dynamic, GLSL 4.60 §4.1.9
            Type::Array { elem, size, stride } => {
                let base = self.emit_type_inner(*elem, types, depth + 1, span, in_buffer);
                let (base_size, base_align) = naga_type_layout(&self.module, base);
                let min_stride = self.align_up_or_error(base_size.max(1), base_align, span);
                let align_divisor = base_align.max(1);
                let resolved_stride = match *stride {
                    Some(s) if s >= min_stride && s.is_multiple_of(align_divisor) => s,
                    Some(s) => {
                        self.push_error(
                            DiagCode::InternalError,
                            span,
                            format!(
                                "array stride {s} violates minimum stride {min_stride} or alignment {align_divisor}"
                            ),
                        );
                        self.align_up_or_error(s.max(base_size.max(1)), base_align, span)
                    }
                    None => min_stride,
                };
                let naga_size = match *size {
                    ArraySize::Constant(n) => match NonZeroU32::new(n) {
                        Some(nz) => naga::ArraySize::Constant(nz),
                        None => {
                            self.push_error(
                                DiagCode::InvalidArraySize,
                                span,
                                "zero-length array reached Naga emit",
                            );
                            naga::ArraySize::Constant(NonZeroU32::MIN)
                        }
                    },
                    ArraySize::Runtime => naga::ArraySize::Dynamic,
                };
                naga::Type {
                    name: None,
                    inner: naga::TypeInner::Array {
                        base,
                        size: naga_size,
                        stride: resolved_stride,
                    },
                }
            }
            Type::Struct(def) => self.build_struct_type(def, types, depth, span, in_buffer),
            Type::Texture {
                dim,
                arrayed,
                multisampled,
                depth: is_depth,
                kind,
            } => {
                let class = if *is_depth {
                    naga::ImageClass::Depth {
                        multi: *multisampled,
                    }
                } else {
                    naga::ImageClass::Sampled {
                        kind: emit_scalar(kind.scalar()).kind,
                        multi: *multisampled,
                    }
                };
                naga::Type {
                    name: None,
                    inner: naga::TypeInner::Image {
                        dim: emit_image_dim(*dim),
                        arrayed: *arrayed,
                        class,
                    },
                }
            }
            Type::CombinedSampler {
                dim,
                arrayed,
                multisampled,
                shadow,
                kind,
            } => {
                self.push_error(
                    DiagCode::InternalError,
                    span,
                    "unlowered combined sampler type reached Naga emit",
                );
                let class = if *shadow {
                    naga::ImageClass::Depth {
                        multi: *multisampled,
                    }
                } else {
                    naga::ImageClass::Sampled {
                        kind: emit_scalar(kind.scalar()).kind,
                        multi: *multisampled,
                    }
                };
                naga::Type {
                    name: None,
                    inner: naga::TypeInner::Image {
                        dim: emit_image_dim(*dim),
                        arrayed: *arrayed,
                        class,
                    },
                }
            }
            Type::SamplerObject { comparison } => naga::Type {
                name: None,
                inner: naga::TypeInner::Sampler {
                    comparison: *comparison,
                },
            },
            // WARN(spec-reading): reject multisampled storage images and missing image format qualifiers rather than substituting defaults, GLSL 4.60 §4.4.6.2
            Type::Image {
                dim,
                arrayed,
                multisampled,
                kind,
                format,
                access,
            } => {
                if *multisampled {
                    self.push_error(
                        DiagCode::UnsupportedFeature,
                        span,
                        "multisampled storage images are not supported",
                    );
                }
                let naga_format = match Self::emit_storage_format(*format) {
                    Some(fmt) => fmt,
                    None => {
                        self.push_error(
                            DiagCode::ImageFormatMissing,
                            span,
                            "storage image is missing an explicit format qualifier",
                        );
                        dummy_storage_format(*kind)
                    }
                };
                let naga_access = match emit_storage_access(*access) {
                    Some(bits) => bits,
                    None => {
                        self.push_error(
                            DiagCode::InternalError,
                            span,
                            "storage image has empty storage access flags",
                        );
                        naga::StorageAccess::LOAD | naga::StorageAccess::STORE
                    }
                };
                naga::Type {
                    name: None,
                    inner: naga::TypeInner::Image {
                        dim: emit_image_dim(*dim),
                        arrayed: *arrayed,
                        class: naga::ImageClass::Storage {
                            format: naga_format,
                            access: naga_access,
                        },
                    },
                }
            }
        };

        let handle = self.module.types.insert(naga_ty, naga::Span::UNDEFINED);
        self.type_map.insert(ty, handle);
        handle
    }

    fn build_struct_type(
        &mut self,
        def: &StructDef,
        types: &TypeArena,
        depth: usize,
        span: Option<Span>,
        in_buffer: bool,
    ) -> naga::Type {
        let name = def.name.as_deref().and_then(non_empty_name);
        // WARN(spec-reading): reject empty structs with InternalError and synthesize dummy _pad only for non-panicking recovery, GLSL 4.60 §4.1.8
        if def.fields.is_empty() {
            let label = def.name.as_deref().unwrap_or("<anonymous>");
            self.push_error(
                DiagCode::InternalError,
                span,
                format!("empty struct `{label}` reached Naga emit"),
            );
            // Synthesize a dummy field only to keep Naga type construction non-panicking after error.
            let pad_ty = self.insert_scalar_type(ScalarTy::U32);
            return naga::Type {
                name,
                inner: naga::TypeInner::Struct {
                    members: vec![naga::StructMember {
                        name: Some(String::from("_pad")),
                        ty: pad_ty,
                        binding: None,
                        offset: 0,
                    }],
                    span: 4,
                },
            };
        }

        // Non-buffer value structs carrying row_major metadata (standalone or lowered load-helper orig_ty) use Naga's natural column-major layout.
        let use_natural_layout =
            !in_buffer && !def.is_interface_block && struct_has_row_major(def, types, depth);
        let is_std140 = !use_natural_layout
            && matches!(
                def.layout,
                Some(LayoutRule::Std140 | LayoutRule::Shared | LayoutRule::Packed)
            );
        let mut members = Vec::with_capacity(def.fields.len());
        let mut cursor = 0u32;
        let mut max_align = 1u32;
        let mut prev_struct: Option<(u32, u32)> = None;

        for field in &def.fields {
            let member_ty = if field.is_atomic {
                match types.get(field.ty) {
                    Type::Scalar(s @ (ScalarTy::I32 | ScalarTy::U32)) => self.module.types.insert(
                        naga::Type {
                            name: None,
                            inner: naga::TypeInner::Atomic(emit_scalar(*s)),
                        },
                        naga::Span::UNDEFINED,
                    ),
                    _ => self.emit_type_inner(field.ty, types, depth + 1, span, in_buffer),
                }
            } else {
                self.emit_type_inner(field.ty, types, depth + 1, span, in_buffer)
            };

            let (member_size, member_align) = naga_type_layout(&self.module, member_ty);
            let mut min_start = cursor;
            if is_std140 && let Some((prev_span, prev_off)) = prev_struct {
                let padded_prev = self.align_up_or_error(prev_span, 16, span);
                min_start = min_start.max(prev_off.saturating_add(padded_prev));
            }

            let req_align = if is_std140
                && matches!(
                    self.module.types[member_ty].inner,
                    naga::TypeInner::Struct { .. }
                        | naga::TypeInner::Array { .. }
                        | naga::TypeInner::Matrix { .. }
                ) {
                member_align.max(16)
            } else {
                member_align
            };

            let req_div = req_align.max(1);
            let mem_div = member_align.max(1);
            // WARN(spec-reading): enforce std140 16-byte struct/array/matrix rounding on buffer layouts and natural Naga layout on non-buffer row_major value structs, GLSL 4.60 §7.6.2.2
            let offset = if use_natural_layout {
                self.align_up_or_error(cursor, member_align, span)
            } else {
                match field.offset {
                    Some(explicit) if explicit >= min_start && explicit.is_multiple_of(req_div) => {
                        explicit
                    }
                    Some(explicit) if explicit >= cursor && explicit.is_multiple_of(mem_div) => {
                        explicit
                    }
                    Some(explicit) => {
                        self.push_error(
                            DiagCode::InternalError,
                            span,
                            format!(
                                "struct field `{}` has invalid explicit offset {explicit} (cursor {cursor}, alignment {mem_div})",
                                field.name
                            ),
                        );
                        self.align_up_or_error(min_start, req_align, span)
                    }
                    None => self.align_up_or_error(min_start, req_align, span),
                }
            };

            cursor = offset.saturating_add(member_size);
            max_align = max_align.max(req_align);
            prev_struct = match self.module.types[member_ty].inner {
                naga::TypeInner::Struct { span, .. } => Some((span, offset)),
                _ => None,
            };

            members.push(naga::StructMember {
                name: non_empty_name(&field.name),
                ty: member_ty,
                binding: None,
                offset,
            });
        }

        let struct_align = if is_std140 {
            max_align.max(16)
        } else {
            max_align
        };
        let min_span = if use_natural_layout {
            cursor
        } else {
            def.size.max(cursor)
        };
        let span = self.align_up_or_error(min_span, struct_align, span);

        naga::Type {
            name,
            inner: naga::TypeInner::Struct { members, span },
        }
    }

    fn emit_storage_format(fmt: ImageFormat) -> Option<naga::StorageFormat> {
        use naga::StorageFormat as Sf;
        Some(match fmt {
            ImageFormat::Unspecified => return None,
            ImageFormat::Rgba32f => Sf::Rgba32Float,
            ImageFormat::Rgba16f => Sf::Rgba16Float,
            ImageFormat::Rg32f => Sf::Rg32Float,
            ImageFormat::Rg16f => Sf::Rg16Float,
            ImageFormat::R11fG11fB10f => Sf::Rg11b10Ufloat,
            ImageFormat::R32f => Sf::R32Float,
            ImageFormat::R16f => Sf::R16Float,
            ImageFormat::Rgba16 => Sf::Rgba16Unorm,
            ImageFormat::Rgb10A2 => Sf::Rgb10a2Unorm,
            ImageFormat::Rgba8 => Sf::Rgba8Unorm,
            ImageFormat::Rg16 => Sf::Rg16Unorm,
            ImageFormat::Rg8 => Sf::Rg8Unorm,
            ImageFormat::R16 => Sf::R16Unorm,
            ImageFormat::R8 => Sf::R8Unorm,
            ImageFormat::Rgba16Snorm => Sf::Rgba16Snorm,
            ImageFormat::Rgba8Snorm => Sf::Rgba8Snorm,
            ImageFormat::Rg16Snorm => Sf::Rg16Snorm,
            ImageFormat::Rg8Snorm => Sf::Rg8Snorm,
            ImageFormat::R16Snorm => Sf::R16Snorm,
            ImageFormat::R8Snorm => Sf::R8Snorm,
            ImageFormat::Rgba32i => Sf::Rgba32Sint,
            ImageFormat::Rgba16i => Sf::Rgba16Sint,
            ImageFormat::Rgba8i => Sf::Rgba8Sint,
            ImageFormat::Rg32i => Sf::Rg32Sint,
            ImageFormat::Rg16i => Sf::Rg16Sint,
            ImageFormat::Rg8i => Sf::Rg8Sint,
            ImageFormat::R32i => Sf::R32Sint,
            ImageFormat::R16i => Sf::R16Sint,
            ImageFormat::R8i => Sf::R8Sint,
            ImageFormat::Rgba32ui => Sf::Rgba32Uint,
            ImageFormat::Rgba16ui => Sf::Rgba16Uint,
            ImageFormat::Rgb10A2ui => Sf::Rgb10a2Uint,
            ImageFormat::Rgba8ui => Sf::Rgba8Uint,
            ImageFormat::Rg32ui => Sf::Rg32Uint,
            ImageFormat::Rg16ui => Sf::Rg16Uint,
            ImageFormat::Rg8ui => Sf::Rg8Uint,
            ImageFormat::R32ui => Sf::R32Uint,
            ImageFormat::R16ui => Sf::R16Uint,
            ImageFormat::R8ui => Sf::R8Uint,
        })
    }

    fn emit_const_value(
        &mut self,
        val: &ConstValue,
        ty: TypeId,
        types: &TypeArena,
        span: Option<Span>,
    ) -> naga::Handle<naga::Expression> {
        self.emit_const_value_inner(val, ty, types, 0, span)
    }

    fn emit_const_value_inner(
        &mut self,
        val: &ConstValue,
        ty: TypeId,
        types: &TypeArena,
        depth: usize,
        span: Option<Span>,
    ) -> naga::Handle<naga::Expression> {
        if depth >= MAX_EMIT_DEPTH {
            self.push_error(
                DiagCode::TypeDepthExceeded,
                span,
                "constant nesting depth exceeded during Naga emit",
            );
            return self.emit_zero_const(ty, types, span);
        }

        match types.get(ty) {
            Type::Scalar(scalar) => self.emit_scalar_const_expr(val, *scalar, span),
            Type::Vector { scalar, size } => {
                let ty_handle = self.emit_type_at(ty, types, span);
                let naga_size = emit_vec_size(*size);
                let count = size.count() as usize;
                let scalar = *scalar;

                match val {
                    ConstValue::Composite { elements, .. } => {
                        if elements.is_empty() {
                            self.push_error(
                                DiagCode::InternalError,
                                span,
                                "empty composite constant for vector type reached Naga emit",
                            );
                            return self.append_global_expr(naga::Expression::ZeroValue(ty_handle));
                        }
                        if elements.len() == 1
                            && !matches!(elements[0], ConstValue::Composite { .. })
                        {
                            let value = self.emit_scalar_const_expr(&elements[0], scalar, span);
                            return self.append_global_expr(naga::Expression::Splat {
                                size: naga_size,
                                value,
                            });
                        }
                        // WARN(spec-reading): flatten composite vector constants iteratively and require exact component count, GLSL 4.60 §5.4.2
                        let mut flat = Vec::with_capacity(count);
                        flatten_const_scalars(val, &mut flat);
                        if flat.len() != count {
                            self.push_error(
                                DiagCode::InternalError,
                                span,
                                format!(
                                    "vector constant component count mismatch: expected {count}, got {}",
                                    flat.len()
                                ),
                            );
                        }
                        let mut components = Vec::with_capacity(count);
                        for i in 0..count {
                            let h = match flat.get(i) {
                                Some(elem) => self.emit_scalar_const_expr(elem, scalar, span),
                                None => self.emit_zero_scalar_expr(scalar),
                            };
                            components.push(h);
                        }
                        self.append_global_expr(naga::Expression::Compose {
                            ty: ty_handle,
                            components,
                        })
                    }
                    _ => {
                        let value = self.emit_scalar_const_expr(val, scalar, span);
                        self.append_global_expr(naga::Expression::Splat {
                            size: naga_size,
                            value,
                        })
                    }
                }
            }
            Type::Matrix { scalar, cols, rows } => {
                let mat_scalar = if scalar.is_float() {
                    *scalar
                } else {
                    ScalarTy::F32
                };
                let ty_handle = self.emit_type_at(ty, types, span);
                let col_ty = self.insert_vec_type(mat_scalar, *rows);
                let num_cols = cols.count() as usize;
                let num_rows = rows.count() as usize;

                // WARN(spec-reading): encode scalar matrix constants on diagonal and composite constants column-major, GLSL 4.60 §5.4.2
                let diag_scalar = match val {
                    ConstValue::Composite { elements, .. }
                        if elements.len() == 1
                            && !matches!(elements[0], ConstValue::Composite { .. }) =>
                    {
                        Some(&elements[0])
                    }
                    ConstValue::Composite { .. } => None,
                    other => Some(other),
                };
                if let Some(diag) = diag_scalar {
                    let mut col_handles = Vec::with_capacity(num_cols);
                    for c in 0..num_cols {
                        let mut row_handles = Vec::with_capacity(num_rows);
                        for r in 0..num_rows {
                            let h = if c == r {
                                self.emit_scalar_const_expr(diag, mat_scalar, span)
                            } else {
                                self.emit_zero_scalar_expr(mat_scalar)
                            };
                            row_handles.push(h);
                        }
                        col_handles.push(self.append_global_expr(naga::Expression::Compose {
                            ty: col_ty,
                            components: row_handles,
                        }));
                    }
                    return self.append_global_expr(naga::Expression::Compose {
                        ty: ty_handle,
                        components: col_handles,
                    });
                }

                let ConstValue::Composite { elements, .. } = val else {
                    self.push_error(
                        DiagCode::InternalError,
                        span,
                        "non-composite constant for matrix type reached Naga emit",
                    );
                    return self.append_global_expr(naga::Expression::ZeroValue(ty_handle));
                };
                if elements.is_empty() {
                    self.push_error(
                        DiagCode::InternalError,
                        span,
                        "empty composite constant for matrix type reached Naga emit",
                    );
                    return self.append_global_expr(naga::Expression::ZeroValue(ty_handle));
                }

                let mut col_handles = Vec::with_capacity(num_cols);
                if elements.len() == num_cols
                    && matches!(elements.first(), Some(ConstValue::Composite { .. }))
                {
                    for col_val in elements {
                        let mut col_scalars = Vec::with_capacity(num_rows);
                        flatten_const_scalars(col_val, &mut col_scalars);
                        if col_scalars.len() != num_rows {
                            self.push_error(
                                DiagCode::InternalError,
                                span,
                                format!(
                                    "matrix column constant length mismatch: expected {num_rows}, got {}",
                                    col_scalars.len()
                                ),
                            );
                        }
                        let mut row_handles = Vec::with_capacity(num_rows);
                        for r in 0..num_rows {
                            let h = match col_scalars.get(r) {
                                Some(elem) => self.emit_scalar_const_expr(elem, mat_scalar, span),
                                None => self.emit_zero_scalar_expr(mat_scalar),
                            };
                            row_handles.push(h);
                        }
                        col_handles.push(self.append_global_expr(naga::Expression::Compose {
                            ty: col_ty,
                            components: row_handles,
                        }));
                    }
                } else {
                    let total = num_cols.saturating_mul(num_rows);
                    let mut flat = Vec::with_capacity(total);
                    flatten_const_scalars(val, &mut flat);
                    if flat.len() != total {
                        self.push_error(
                            DiagCode::InternalError,
                            span,
                            format!(
                                "matrix constant scalar count mismatch: expected {total}, got {}",
                                flat.len()
                            ),
                        );
                    }
                    for c in 0..num_cols {
                        let mut row_handles = Vec::with_capacity(num_rows);
                        for r in 0..num_rows {
                            let idx = c.saturating_mul(num_rows).saturating_add(r);
                            let h = match flat.get(idx) {
                                Some(elem) => self.emit_scalar_const_expr(elem, mat_scalar, span),
                                None => self.emit_zero_scalar_expr(mat_scalar),
                            };
                            row_handles.push(h);
                        }
                        col_handles.push(self.append_global_expr(naga::Expression::Compose {
                            ty: col_ty,
                            components: row_handles,
                        }));
                    }
                }

                self.append_global_expr(naga::Expression::Compose {
                    ty: ty_handle,
                    components: col_handles,
                })
            }
            Type::Array { elem, size, .. } => {
                let ty_handle = self.emit_type_at(ty, types, span);
                let ArraySize::Constant(count) = *size else {
                    self.push_error(
                        DiagCode::InternalError,
                        span,
                        "runtime-sized array cannot have a constant value",
                    );
                    return self.append_global_expr(naga::Expression::ZeroValue(ty_handle));
                };
                let elem = *elem;
                let expected = count as usize;
                let count = count.max(1) as usize;
                match val {
                    ConstValue::Composite { elements, .. } if !elements.is_empty() => {
                        if elements.len() != expected {
                            self.push_error(
                                DiagCode::InternalError,
                                span,
                                format!(
                                    "array constant element count mismatch: expected {expected}, got {}",
                                    elements.len()
                                ),
                            );
                        }
                        let mut components = Vec::with_capacity(count);
                        for i in 0..count {
                            let h = match elements.get(i) {
                                Some(elem_val) => self.emit_const_value_inner(
                                    elem_val,
                                    elem,
                                    types,
                                    depth + 1,
                                    span,
                                ),
                                None => self.emit_zero_const(elem, types, span),
                            };
                            components.push(h);
                        }
                        self.append_global_expr(naga::Expression::Compose {
                            ty: ty_handle,
                            components,
                        })
                    }
                    _ => {
                        self.push_error(
                            DiagCode::InternalError,
                            span,
                            format!("invalid constant initializer for array of length {expected}"),
                        );
                        self.append_global_expr(naga::Expression::ZeroValue(ty_handle))
                    }
                }
            }
            Type::Struct(def) => {
                let ty_handle = self.emit_type_at(ty, types, span);
                if def.fields.is_empty() {
                    return self.append_global_expr(naga::Expression::ZeroValue(ty_handle));
                }
                match val {
                    ConstValue::Composite { elements, .. } if !elements.is_empty() => {
                        if elements.len() != def.fields.len() {
                            self.push_error(
                                DiagCode::InternalError,
                                span,
                                format!(
                                    "struct constant field count mismatch: expected {}, got {}",
                                    def.fields.len(),
                                    elements.len()
                                ),
                            );
                        }
                        let mut components = Vec::with_capacity(def.fields.len());
                        for (i, field) in def.fields.iter().enumerate() {
                            let h = match elements.get(i) {
                                Some(field_val) => self.emit_const_value_inner(
                                    field_val,
                                    field.ty,
                                    types,
                                    depth + 1,
                                    span,
                                ),
                                None => self.emit_zero_const(field.ty, types, span),
                            };
                            components.push(h);
                        }
                        self.append_global_expr(naga::Expression::Compose {
                            ty: ty_handle,
                            components,
                        })
                    }
                    _ => {
                        self.push_error(
                            DiagCode::InternalError,
                            span,
                            format!(
                                "invalid constant initializer for struct `{}`",
                                def.name.as_deref().unwrap_or("<anonymous>")
                            ),
                        );
                        self.append_global_expr(naga::Expression::ZeroValue(ty_handle))
                    }
                }
            }
            Type::Void
            | Type::CombinedSampler { .. }
            | Type::Texture { .. }
            | Type::SamplerObject { .. }
            | Type::Image { .. }
            | Type::Atomic(_) => {
                self.push_error(
                    DiagCode::InternalError,
                    span,
                    "cannot emit constant value for non-constructible type",
                );
                self.emit_zero_scalar_expr(ScalarTy::U32)
            }
        }
    }

    fn emit_zero_const(
        &mut self,
        ty: TypeId,
        types: &TypeArena,
        span: Option<Span>,
    ) -> naga::Handle<naga::Expression> {
        let ty_handle = self.emit_type_at(ty, types, span);
        self.append_global_expr(naga::Expression::ZeroValue(ty_handle))
    }

    fn emit_zero_scalar_expr(&mut self, scalar: ScalarTy) -> naga::Handle<naga::Expression> {
        let lit = match scalar {
            ScalarTy::Bool => naga::Literal::Bool(false),
            ScalarTy::I32 => naga::Literal::I32(0),
            ScalarTy::U32 => naga::Literal::U32(0),
            ScalarTy::F32 => naga::Literal::F32(0.0),
            ScalarTy::F64 => naga::Literal::F64(0.0),
        };
        self.append_global_expr(naga::Expression::Literal(lit))
    }

    // WARN(spec-reading): reject non-finite f32/f64 constants including f64-to-f32 overflow instead of substituting 0.0, GLSL 4.60 §4.7.1
    fn checked_f32(&mut self, v: f32, span: Option<Span>) -> f32 {
        if v.is_finite() {
            v
        } else {
            self.push_error(
                DiagCode::NonFiniteConstExpr,
                span,
                "non-finite f32 constant reached Naga emit",
            );
            0.0
        }
    }

    fn checked_f64(&mut self, v: f64, span: Option<Span>) -> f64 {
        if v.is_finite() {
            v
        } else {
            self.push_error(
                DiagCode::NonFiniteConstExpr,
                span,
                "non-finite f64 constant reached Naga emit",
            );
            0.0
        }
    }

    fn emit_scalar_const_expr(
        &mut self,
        val: &ConstValue,
        scalar: ScalarTy,
        span: Option<Span>,
    ) -> naga::Handle<naga::Expression> {
        let lit = match (scalar, val) {
            (ScalarTy::Bool, ConstValue::Bool(b)) => naga::Literal::Bool(*b),
            (ScalarTy::Bool, ConstValue::I32(v)) => naga::Literal::Bool(*v != 0),
            (ScalarTy::Bool, ConstValue::U32(v)) => naga::Literal::Bool(*v != 0),
            (ScalarTy::Bool, ConstValue::F32(v)) => {
                let v = self.checked_f32(*v, span);
                naga::Literal::Bool(v != 0.0)
            }
            (ScalarTy::Bool, ConstValue::F64(v)) => {
                let v = self.checked_f64(*v, span);
                naga::Literal::Bool(v != 0.0)
            }
            (ScalarTy::I32, ConstValue::I32(v)) => naga::Literal::I32(*v),
            (ScalarTy::I32, ConstValue::U32(v)) => naga::Literal::I32(*v as i32),
            (ScalarTy::I32, ConstValue::Bool(b)) => naga::Literal::I32(i32::from(*b)),
            (ScalarTy::I32, ConstValue::F32(v)) => {
                let v = self.checked_f32(*v, span);
                naga::Literal::I32(v as i32)
            }
            (ScalarTy::I32, ConstValue::F64(v)) => {
                let v = self.checked_f64(*v, span);
                naga::Literal::I32(v as i32)
            }
            (ScalarTy::U32, ConstValue::U32(v)) => naga::Literal::U32(*v),
            (ScalarTy::U32, ConstValue::I32(v)) => naga::Literal::U32(*v as u32),
            (ScalarTy::U32, ConstValue::Bool(b)) => naga::Literal::U32(u32::from(*b)),
            (ScalarTy::U32, ConstValue::F32(v)) => {
                let v = self.checked_f32(*v, span);
                naga::Literal::U32(v as u32)
            }
            (ScalarTy::U32, ConstValue::F64(v)) => {
                let v = self.checked_f64(*v, span);
                naga::Literal::U32(v as u32)
            }
            (ScalarTy::F32, ConstValue::F32(v)) => naga::Literal::F32(self.checked_f32(*v, span)),
            (ScalarTy::F32, ConstValue::F64(v)) => {
                naga::Literal::F32(self.checked_f32(*v as f32, span))
            }
            (ScalarTy::F32, ConstValue::I32(v)) => naga::Literal::F32(*v as f32),
            (ScalarTy::F32, ConstValue::U32(v)) => naga::Literal::F32(*v as f32),
            (ScalarTy::F32, ConstValue::Bool(b)) => naga::Literal::F32(if *b { 1.0 } else { 0.0 }),
            (ScalarTy::F64, ConstValue::F64(v)) => naga::Literal::F64(self.checked_f64(*v, span)),
            (ScalarTy::F64, ConstValue::F32(v)) => {
                naga::Literal::F64(self.checked_f64(f64::from(*v), span))
            }
            (ScalarTy::F64, ConstValue::I32(v)) => naga::Literal::F64(f64::from(*v)),
            (ScalarTy::F64, ConstValue::U32(v)) => naga::Literal::F64(f64::from(*v)),
            (ScalarTy::F64, ConstValue::Bool(b)) => naga::Literal::F64(if *b { 1.0 } else { 0.0 }),
            (_, ConstValue::Composite { .. }) => {
                self.push_error(
                    DiagCode::InternalError,
                    span,
                    "composite constant value passed for scalar type during Naga emit",
                );
                return self.emit_zero_scalar_expr(scalar);
            }
        };
        self.append_global_expr(naga::Expression::Literal(lit))
    }

    fn append_global_expr(&mut self, expr: naga::Expression) -> naga::Handle<naga::Expression> {
        self.module
            .global_expressions
            .append(expr, naga::Span::UNDEFINED)
    }

    pub(crate) fn emit_const_global(
        &mut self,
        name: Option<String>,
        val: &ConstValue,
        ty: TypeId,
        types: &TypeArena,
    ) -> naga::Handle<naga::Constant> {
        self.emit_const_global_with_span(name, val, ty, types, None)
    }

    fn emit_const_global_with_span(
        &mut self,
        name: Option<String>,
        val: &ConstValue,
        ty: TypeId,
        types: &TypeArena,
        src_span: Option<Span>,
    ) -> naga::Handle<naga::Constant> {
        let ty_handle = self.emit_type_at(ty, types, src_span);
        let init = self.emit_const_value(val, ty, types, src_span);
        let span = src_span
            .map(Self::naga_span)
            .unwrap_or(naga::Span::UNDEFINED);
        self.module.constants.append(
            naga::Constant {
                name,
                ty: ty_handle,
                init,
            },
            span,
        )
    }

    pub(crate) fn emit_globals(&mut self, stage: &TypedStage, entry: &StageEntryInterface) {
        self.stage_kind = Some(stage.stage);
        self.source_map = Some(stage.source_map.clone());

        for &sym_id in &stage.globals {
            let sym = stage.symbols.symbols.get(sym_id);
            let span = Self::naga_span(sym.span);
            let src_span = Some(sym.span);
            match &sym.kind {
                SymbolKind::Const(val) => {
                    if self.const_map.contains_key(&sym_id) {
                        continue;
                    }
                    if !is_constructible_type(sym.ty, &stage.types, 0) {
                        self.push_error(
                            DiagCode::InternalError,
                            src_span,
                            format!("constant global `{}` has non-constructible type", sym.name),
                        );
                        continue;
                    }
                    let handle = self.emit_const_global_with_span(
                        non_empty_name(&sym.name),
                        val,
                        sym.ty,
                        &stage.types,
                        src_span,
                    );
                    self.const_map.insert(sym_id, handle);
                }
                SymbolKind::GlobalPrivate
                | SymbolKind::StageInput
                | SymbolKind::StageOutput
                | SymbolKind::Builtin(_) => {
                    if self.global_map.contains_key(&sym_id) {
                        continue;
                    }
                    if !is_constructible_type(sym.ty, &stage.types, 0) {
                        self.push_error(
                            DiagCode::InternalError,
                            src_span,
                            format!("global `{}` has non-constructible type", sym.name),
                        );
                        continue;
                    }
                    let ty = self.emit_type_at(sym.ty, &stage.types, src_span);
                    let init = sym
                        .const_init
                        .as_ref()
                        .map(|val| self.emit_const_value(val, sym.ty, &stage.types, src_span));
                    let handle = self.module.global_variables.append(
                        naga::GlobalVariable {
                            name: non_empty_name(&sym.name),
                            space: naga::AddressSpace::Private,
                            binding: None,
                            ty,
                            init,
                            memory_decorations: naga::MemoryDecorations::empty(),
                        },
                        span,
                    );
                    self.global_map.insert(sym_id, handle);
                }
                SymbolKind::WorkgroupShared => {
                    if self.global_map.contains_key(&sym_id) {
                        continue;
                    }
                    if !is_sized_data_type(sym.ty, &stage.types, 0) {
                        self.push_error(
                            DiagCode::InternalError,
                            src_span,
                            format!(
                                "workgroup shared variable `{}` has unsized or non-data type",
                                sym.name
                            ),
                        );
                        continue;
                    }
                    let ty = self.emit_type_at(sym.ty, &stage.types, src_span);
                    let handle = self.module.global_variables.append(
                        naga::GlobalVariable {
                            name: non_empty_name(&sym.name),
                            space: naga::AddressSpace::WorkGroup,
                            binding: None,
                            ty,
                            init: None,
                            memory_decorations: naga::MemoryDecorations::empty(),
                        },
                        span,
                    );
                    self.global_map.insert(sym_id, handle);
                }
                SymbolKind::UniformBlock { block_name } => {
                    if self.global_map.contains_key(&sym_id) {
                        continue;
                    }
                    let name = block_var_name(&sym.name, block_name);
                    if sym.is_push_constant && sym.binding.binding.is_none() {
                        let ty = self.emit_buffer_type_at(sym.ty, &stage.types, src_span);
                        let handle = self.module.global_variables.append(
                            naga::GlobalVariable {
                                name,
                                space: naga::AddressSpace::Immediate,
                                binding: None,
                                ty,
                                init: None,
                                memory_decorations: naga::MemoryDecorations::empty(),
                            },
                            span,
                        );
                        self.global_map.insert(sym_id, handle);
                    } else if let Some(binding) = sym.binding.binding {
                        let ty = self.emit_buffer_type_at(sym.ty, &stage.types, src_span);
                        let handle = self.module.global_variables.append(
                            naga::GlobalVariable {
                                name,
                                space: naga::AddressSpace::Uniform,
                                binding: Some(naga::ResourceBinding {
                                    group: sym.binding.set.unwrap_or(0),
                                    binding,
                                }),
                                ty,
                                init: None,
                                memory_decorations: naga::MemoryDecorations::empty(),
                            },
                            span,
                        );
                        self.global_map.insert(sym_id, handle);
                    } else {
                        let label = name.as_deref().unwrap_or("<anonymous>");
                        self.push_error(
                            DiagCode::InvalidLayoutQualifier,
                            src_span,
                            format!("uniform block `{label}` is missing a binding"),
                        );
                    }
                }
                SymbolKind::StorageBlock { block_name } => {
                    if self.global_map.contains_key(&sym_id) {
                        continue;
                    }
                    let name = block_var_name(&sym.name, block_name);
                    let Some(binding) = sym.binding.binding else {
                        let label = name.as_deref().unwrap_or("<anonymous>");
                        self.push_error(
                            DiagCode::InvalidLayoutQualifier,
                            src_span,
                            format!("storage block `{label}` is missing a binding"),
                        );
                        continue;
                    };
                    // WARN(spec-reading): lower writeonly storage buffers to Naga LOAD | STORE because Naga rejects write-only Storage address space, GLSL 4.60 §4.10
                    let access = if sym.memory.readonly && !sym.memory.writeonly {
                        naga::StorageAccess::LOAD
                    } else {
                        naga::StorageAccess::LOAD | naga::StorageAccess::STORE
                    };
                    let ty = self.emit_buffer_type_at(sym.ty, &stage.types, src_span);
                    let handle = self.module.global_variables.append(
                        naga::GlobalVariable {
                            name,
                            space: naga::AddressSpace::Storage { access },
                            binding: Some(naga::ResourceBinding {
                                group: sym.binding.set.unwrap_or(0),
                                binding,
                            }),
                            ty,
                            init: None,
                            memory_decorations: naga::MemoryDecorations::empty(),
                        },
                        span,
                    );
                    self.global_map.insert(sym_id, handle);
                }
                SymbolKind::TextureHandle
                | SymbolKind::SamplerHandle
                | SymbolKind::StorageImage => {
                    if self.global_map.contains_key(&sym_id) {
                        continue;
                    }
                    let Some(binding) = sym.binding.binding else {
                        self.push_error(
                            DiagCode::InvalidLayoutQualifier,
                            src_span,
                            format!("resource `{}` is missing a binding", sym.name),
                        );
                        continue;
                    };
                    let ty = self.emit_type_at(sym.ty, &stage.types, src_span);
                    let handle = self.module.global_variables.append(
                        naga::GlobalVariable {
                            name: non_empty_name(&sym.name),
                            space: naga::AddressSpace::Handle,
                            binding: Some(naga::ResourceBinding {
                                group: sym.binding.set.unwrap_or(0),
                                binding,
                            }),
                            ty,
                            init: None,
                            memory_decorations: naga::MemoryDecorations::empty(),
                        },
                        span,
                    );
                    self.global_map.insert(sym_id, handle);
                }
                SymbolKind::UniformBlockMember { block, .. }
                | SymbolKind::StorageBlockMember { block, .. }
                | SymbolKind::InterfaceBlockMember { block, .. } => {
                    // Block members never get separate globals; expr emit indexes through their owning `block`.
                    if *block == sym_id {
                        self.push_error(
                            DiagCode::InternalError,
                            src_span,
                            format!(
                                "block member `{}` references itself as owning block",
                                sym.name
                            ),
                        );
                    }
                }
                SymbolKind::UniformLoose => {
                    self.push_error(
                        DiagCode::InternalError,
                        src_span,
                        format!("unlowered loose uniform `{}` reached Naga emit", sym.name),
                    );
                }
                SymbolKind::CombinedSampler => {
                    self.push_error(
                        DiagCode::InternalError,
                        src_span,
                        format!(
                            "unlowered combined sampler `{}` reached Naga emit",
                            sym.name
                        ),
                    );
                }
                SymbolKind::Local | SymbolKind::Param { .. } => {
                    self.push_error(
                        DiagCode::InternalError,
                        src_span,
                        format!(
                            "function-scoped symbol `{}` appeared in stage globals",
                            sym.name
                        ),
                    );
                }
            }
        }

        // Entry I/O slots may reference symbols omitted from stage.globals; give each a Private backing var.
        for slot in entry.inputs.iter().chain(entry.outputs.iter()) {
            if self.global_map.contains_key(&slot.symbol) {
                continue;
            }
            let slot_span = stage.symbols.symbols.get(slot.symbol).span;
            if !is_constructible_type(slot.ty, &stage.types, 0) {
                self.push_error(
                    DiagCode::InternalError,
                    Some(slot_span),
                    format!("entry I/O slot `{}` has non-constructible type", slot.name),
                );
                continue;
            }
            let ty = self.emit_type_at(slot.ty, &stage.types, Some(slot_span));
            let handle = self.module.global_variables.append(
                naga::GlobalVariable {
                    name: non_empty_name(&slot.name),
                    space: naga::AddressSpace::Private,
                    binding: None,
                    ty,
                    init: None,
                    memory_decorations: naga::MemoryDecorations::empty(),
                },
                Self::naga_span(slot_span),
            );
            self.global_map.insert(slot.symbol, handle);
        }
    }

    pub(crate) fn naga_span(span: Span) -> naga::Span {
        if span.is_synthetic() || span.end < span.start {
            naga::Span::UNDEFINED
        } else {
            naga::Span::new(span.start, span.end)
        }
    }
}

pub(crate) const fn emit_scalar(s: ScalarTy) -> naga::Scalar {
    match s {
        // WARN(spec-reading): map Bool to 1-byte naga::Scalar::BOOL assuming buffer bools were already lowered to u32/i32, GLSL 4.60 §7.6.2.2
        ScalarTy::Bool => naga::Scalar::BOOL,
        ScalarTy::I32 => naga::Scalar::I32,
        ScalarTy::U32 => naga::Scalar::U32,
        ScalarTy::F32 => naga::Scalar::F32,
        ScalarTy::F64 => naga::Scalar::F64,
    }
}

// WARN(spec-reading): allow atomic i32/u32/f32 and reject atomic bool/f64, GLSL 4.60 §8.11
fn emit_atomic_scalar(scalar: ScalarTy) -> Option<naga::Scalar> {
    match scalar {
        ScalarTy::I32 => Some(naga::Scalar::I32),
        ScalarTy::U32 => Some(naga::Scalar::U32),
        ScalarTy::F32 => Some(naga::Scalar::F32),
        ScalarTy::Bool | ScalarTy::F64 => None,
    }
}

pub(crate) const fn emit_vec_size(size: VecSize) -> naga::VectorSize {
    match size {
        VecSize::Two => naga::VectorSize::Bi,
        VecSize::Three => naga::VectorSize::Tri,
        VecSize::Four => naga::VectorSize::Quad,
    }
}

// WARN(spec-reading): map ImageDim::Buffer to 1D and ImageDim::Rect to 2D Naga images, GLSL 4.60 §4.1.7
fn emit_image_dim(dim: ImageDim) -> naga::ImageDimension {
    match dim {
        ImageDim::D1 | ImageDim::Buffer => naga::ImageDimension::D1,
        ImageDim::D2 | ImageDim::Rect => naga::ImageDimension::D2,
        ImageDim::D3 => naga::ImageDimension::D3,
        ImageDim::Cube => naga::ImageDimension::Cube,
    }
}

fn emit_storage_access(access: StorageAccess) -> Option<naga::StorageAccess> {
    let mut bits = naga::StorageAccess::empty();
    if access.load {
        bits |= naga::StorageAccess::LOAD;
    }
    if access.store {
        bits |= naga::StorageAccess::STORE;
    }
    if access.atomic {
        bits |= naga::StorageAccess::ATOMIC;
    }
    (!bits.is_empty()).then_some(bits)
}

fn dummy_storage_format(kind: SampledKind) -> naga::StorageFormat {
    match kind {
        SampledKind::Float => naga::StorageFormat::Rgba16Float,
        SampledKind::Sint => naga::StorageFormat::Rgba32Sint,
        SampledKind::Uint => naga::StorageFormat::Rgba32Uint,
    }
}

fn non_empty_name(s: &str) -> Option<String> {
    if s.is_empty() {
        None
    } else {
        Some(s.to_owned())
    }
}

fn block_var_name(sym_name: &str, block_name: &str) -> Option<String> {
    if !sym_name.is_empty() {
        Some(sym_name.to_owned())
    } else if !block_name.is_empty() {
        Some(block_name.to_owned())
    } else {
        None
    }
}

fn naga_matrix_natural_stride(rows: VecSize, scalar: ScalarTy) -> u32 {
    let width = match scalar {
        ScalarTy::F64 => 8u32,
        ScalarTy::F32 | ScalarTy::I32 | ScalarTy::U32 | ScalarTy::Bool => 4u32,
    };
    let align_elems = match rows {
        VecSize::Two => 2u32,
        VecSize::Three | VecSize::Four => 4u32,
    };
    align_elems * width
}

fn type_has_row_major(ty: TypeId, types: &TypeArena, depth: usize) -> bool {
    if depth >= MAX_EMIT_DEPTH {
        return false;
    }
    match types.get(ty) {
        Type::Array { elem, .. } => type_has_row_major(*elem, types, depth + 1),
        Type::Struct(def) => struct_has_row_major(def, types, depth + 1),
        _ => false,
    }
}

fn struct_has_row_major(def: &StructDef, types: &TypeArena, depth: usize) -> bool {
    if depth >= MAX_EMIT_DEPTH {
        return false;
    }
    def.fields
        .iter()
        .any(|f| f.row_major || type_has_row_major(f.ty, types, depth + 1))
}

// WARN(spec-reading): match Naga Layouter size and alignment for every TypeInner including handles (0,1), pointers (4,1), empty structs (span,1), GLSL 4.60 no rule found
pub(crate) fn naga_type_layout(
    module: &naga::Module,
    handle: naga::Handle<naga::Type>,
) -> (u32, u32) {
    naga_type_layout_inner(&module.types, handle, 0)
}

fn naga_type_layout_inner(
    types: &naga::UniqueArena<naga::Type>,
    handle: naga::Handle<naga::Type>,
    depth: usize,
) -> (u32, u32) {
    if depth >= MAX_EMIT_DEPTH {
        return (0, 1);
    }
    match &types[handle].inner {
        naga::TypeInner::Scalar(s) | naga::TypeInner::Atomic(s) => {
            let w = u32::from(s.width);
            (w, w.max(1))
        }
        naga::TypeInner::Vector { size, scalar } => {
            let w = u32::from(scalar.width);
            let align_count = match size {
                naga::VectorSize::Bi => 2u32,
                naga::VectorSize::Tri | naga::VectorSize::Quad => 4u32,
            };
            (
                (*size as u32).saturating_mul(w),
                align_count.saturating_mul(w).max(1),
            )
        }
        naga::TypeInner::Matrix {
            columns,
            rows,
            scalar,
        } => {
            let w = u32::from(scalar.width);
            let col_align = match rows {
                naga::VectorSize::Bi => 2u32,
                naga::VectorSize::Tri | naga::VectorSize::Quad => 4u32,
            }
            .saturating_mul(w)
            .max(1);
            (col_align.saturating_mul(*columns as u32), col_align)
        }
        naga::TypeInner::CooperativeMatrix {
            columns,
            rows,
            scalar,
            role: _,
        } => {
            let w = u32::from(scalar.width);
            let size = (*columns as u32)
                .saturating_mul(*rows as u32)
                .saturating_mul(w);
            let align = (*rows as u32).saturating_mul(w).max(1);
            (size, align)
        }
        naga::TypeInner::Array { base, size, stride } => {
            let (_, base_align) = naga_type_layout_inner(types, *base, depth + 1);
            let count = match size {
                naga::ArraySize::Constant(n) => n.get(),
                naga::ArraySize::Dynamic => 1,
                naga::ArraySize::Pending(_) => 0,
            };
            (count.saturating_mul(*stride), base_align)
        }
        naga::TypeInner::Struct { span, members } => {
            let mut align = 1u32;
            for member in members {
                align = align.max(naga_type_layout_inner(types, member.ty, depth + 1).1);
            }
            (*span, align)
        }
        naga::TypeInner::Pointer { .. } | naga::TypeInner::ValuePointer { .. } => (4, 1),
        naga::TypeInner::Image { .. }
        | naga::TypeInner::Sampler { .. }
        | naga::TypeInner::AccelerationStructure { .. }
        | naga::TypeInner::RayQuery { .. }
        | naga::TypeInner::BindingArray { .. } => (0, 1),
    }
}

// WARN(spec-reading): reject zero-length arrays, empty structs, and atomic fields as non-constructible up to depth 256, GLSL 4.60 §4.1.8
pub(crate) fn is_constructible_type(ty: TypeId, types: &TypeArena, depth: usize) -> bool {
    if depth == 0 && types.is_opaque(ty, MAX_EMIT_DEPTH) {
        return false;
    }
    if depth >= MAX_EMIT_DEPTH {
        return false;
    }
    match types.get(ty) {
        Type::Scalar(_) | Type::Vector { .. } | Type::Matrix { .. } => true,
        Type::Array {
            elem,
            size: ArraySize::Constant(n),
            ..
        } => *n > 0 && is_constructible_type(*elem, types, depth + 1),
        Type::Struct(def) => {
            !def.fields.is_empty()
                && def
                    .fields
                    .iter()
                    .all(|f| !f.is_atomic && is_constructible_type(f.ty, types, depth + 1))
        }
        Type::Void
        | Type::Array {
            size: ArraySize::Runtime,
            ..
        }
        | Type::CombinedSampler { .. }
        | Type::Texture { .. }
        | Type::SamplerObject { .. }
        | Type::Image { .. }
        | Type::Atomic(_) => false,
    }
}

// WARN(spec-reading): accept Type::Atomic in WorkgroupShared variables while rejecting opaque handles and runtime arrays, GLSL 4.60 §4.3.8
fn is_sized_data_type(ty: TypeId, types: &TypeArena, depth: usize) -> bool {
    if depth >= MAX_EMIT_DEPTH {
        return false;
    }
    match types.get(ty) {
        Type::Scalar(_) | Type::Vector { .. } | Type::Matrix { .. } | Type::Atomic(_) => true,
        Type::Array {
            elem,
            size: ArraySize::Constant(n),
            ..
        } => *n > 0 && is_sized_data_type(*elem, types, depth + 1),
        Type::Struct(def) => {
            !def.fields.is_empty()
                && def
                    .fields
                    .iter()
                    .all(|f| is_sized_data_type(f.ty, types, depth + 1))
        }
        Type::Void
        | Type::Array {
            size: ArraySize::Runtime,
            ..
        }
        | Type::CombinedSampler { .. }
        | Type::Texture { .. }
        | Type::SamplerObject { .. }
        | Type::Image { .. } => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hir::{EntryBinding, EntryIoSlot};
    use crate::stage::StageKind;
    use crate::sym::{BuiltinVar, Symbol};
    use crate::test_util::{
        BackendCheckOpts, empty_entry_interface, empty_stage, make_field, make_source_map,
        push_compute_entry, push_empty_compute_entry, validate_all_backends,
    };

    #[test]
    fn topological_type_insertion_and_deduplication() {
        let mut types = TypeArena::new();
        let f32_ty = types.intern(Type::Scalar(ScalarTy::F32));
        let vec3_ty = types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Three,
        });
        let arr_ty = types.intern(Type::Array {
            elem: vec3_ty,
            size: ArraySize::Constant(4),
            stride: None,
        });
        let inner_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("Inner")),
            fields: vec![
                make_field("a", f32_ty, None),
                make_field("b", vec3_ty, None),
            ],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));
        let outer_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("Outer")),
            fields: vec![
                make_field("inner", inner_ty, None),
                make_field("items", arr_ty, None),
            ],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));

        let mut ctx = ModuleContext::new();
        let outer_h = ctx.emit_type(outer_ty, &types);
        let type_count = ctx.module.types.len();
        assert_eq!(ctx.emit_type(outer_ty, &types), outer_h);
        assert_eq!(ctx.module.types.len(), type_count);

        let inner_h = ctx.type_map[&inner_ty];
        let arr_h = ctx.type_map[&arr_ty];
        let vec3_h = ctx.type_map[&vec3_ty];
        let f32_h = ctx.type_map[&f32_ty];
        assert!(f32_h < inner_h);
        assert!(vec3_h < inner_h);
        assert!(vec3_h < arr_h);
        assert!(inner_h < outer_h);
        assert!(arr_h < outer_h);

        let naga::TypeInner::Array { stride, .. } = ctx.module.types[arr_h].inner else {
            panic!("expected naga array");
        };
        assert_eq!(stride, 16);

        push_empty_compute_entry(&mut ctx.module);
        validate_all_backends(&ctx.module, BackendCheckOpts::default());
    }

    #[test]
    fn all_storage_formats_mapping() {
        use naga::StorageFormat as Sf;
        assert_eq!(
            ModuleContext::emit_storage_format(ImageFormat::Unspecified),
            None
        );
        let cases = [
            (ImageFormat::Rgba32f, Sf::Rgba32Float),
            (ImageFormat::Rgba16f, Sf::Rgba16Float),
            (ImageFormat::Rg32f, Sf::Rg32Float),
            (ImageFormat::Rg16f, Sf::Rg16Float),
            (ImageFormat::R11fG11fB10f, Sf::Rg11b10Ufloat),
            (ImageFormat::R32f, Sf::R32Float),
            (ImageFormat::R16f, Sf::R16Float),
            (ImageFormat::Rgba16, Sf::Rgba16Unorm),
            (ImageFormat::Rgb10A2, Sf::Rgb10a2Unorm),
            (ImageFormat::Rgba8, Sf::Rgba8Unorm),
            (ImageFormat::Rg16, Sf::Rg16Unorm),
            (ImageFormat::Rg8, Sf::Rg8Unorm),
            (ImageFormat::R16, Sf::R16Unorm),
            (ImageFormat::R8, Sf::R8Unorm),
            (ImageFormat::Rgba16Snorm, Sf::Rgba16Snorm),
            (ImageFormat::Rgba8Snorm, Sf::Rgba8Snorm),
            (ImageFormat::Rg16Snorm, Sf::Rg16Snorm),
            (ImageFormat::Rg8Snorm, Sf::Rg8Snorm),
            (ImageFormat::R16Snorm, Sf::R16Snorm),
            (ImageFormat::R8Snorm, Sf::R8Snorm),
            (ImageFormat::Rgba32i, Sf::Rgba32Sint),
            (ImageFormat::Rgba16i, Sf::Rgba16Sint),
            (ImageFormat::Rgba8i, Sf::Rgba8Sint),
            (ImageFormat::Rg32i, Sf::Rg32Sint),
            (ImageFormat::Rg16i, Sf::Rg16Sint),
            (ImageFormat::Rg8i, Sf::Rg8Sint),
            (ImageFormat::R32i, Sf::R32Sint),
            (ImageFormat::R16i, Sf::R16Sint),
            (ImageFormat::R8i, Sf::R8Sint),
            (ImageFormat::Rgba32ui, Sf::Rgba32Uint),
            (ImageFormat::Rgba16ui, Sf::Rgba16Uint),
            (ImageFormat::Rgb10A2ui, Sf::Rgb10a2Uint),
            (ImageFormat::Rgba8ui, Sf::Rgba8Uint),
            (ImageFormat::Rg32ui, Sf::Rg32Uint),
            (ImageFormat::Rg16ui, Sf::Rg16Uint),
            (ImageFormat::Rg8ui, Sf::Rg8Uint),
            (ImageFormat::R32ui, Sf::R32Uint),
            (ImageFormat::R16ui, Sf::R16Uint),
            (ImageFormat::R8ui, Sf::R8Uint),
        ];
        assert_eq!(cases.len(), 39);
        for (src, expected) in cases {
            assert_eq!(ModuleContext::emit_storage_format(src), Some(expected));
        }
    }

    #[test]
    fn struct_member_offsets_std140_std430_and_atomic_vectors() {
        let mut types = TypeArena::new();
        let f32_ty = types.intern(Type::Scalar(ScalarTy::F32));
        let u32_ty = types.intern(Type::Scalar(ScalarTy::U32));
        let vec3_ty = types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Three,
        });
        let mat4_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Four,
            rows: VecSize::Four,
        });
        let std140_arr_ty = types.intern(Type::Array {
            elem: f32_ty,
            size: ArraySize::Constant(3),
            stride: Some(16),
        });
        let ubo_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("UniformBlock")),
            fields: vec![
                make_field("dir", vec3_ty, Some(0)),
                make_field("time", f32_ty, Some(12)),
                make_field("mvp", mat4_ty, Some(16)),
                make_field("weights", std140_arr_ty, Some(80)),
            ],
            layout: Some(LayoutRule::Std140),
            size: 128,
            align: 16,
            is_interface_block: true,
        }));

        let atomic_u32_ty = types.intern(Type::Atomic(ScalarTy::U32));
        let atomic_vec3_arr_ty = types.intern(Type::Array {
            elem: atomic_u32_ty,
            size: ArraySize::Constant(3),
            stride: Some(4),
        });
        let runtime_arr_ty = types.intern(Type::Array {
            elem: f32_ty,
            size: ArraySize::Runtime,
            stride: Some(4),
        });
        let ssbo_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("StorageBlock")),
            fields: vec![
                make_field("count", u32_ty, Some(0)),
                make_field("counts", atomic_vec3_arr_ty, Some(16)),
                make_field("values", runtime_arr_ty, Some(28)),
            ],
            layout: Some(LayoutRule::Std430),
            size: 28,
            align: 16,
            is_interface_block: true,
        }));

        let mut ctx = ModuleContext::new();
        let ubo_h = ctx.emit_type(ubo_ty, &types);
        let ssbo_h = ctx.emit_type(ssbo_ty, &types);

        if let naga::TypeInner::Struct { members, span } = &ctx.module.types[ubo_h].inner {
            assert_eq!(members[0].offset, 0);
            assert_eq!(members[1].offset, 12);
            assert_eq!(members[2].offset, 16);
            assert_eq!(members[3].offset, 80);
            assert_eq!(*span, 128);
        } else {
            panic!("expected struct");
        }

        if let naga::TypeInner::Struct { members, span } = &ctx.module.types[ssbo_h].inner {
            assert_eq!(members[0].offset, 0);
            assert_eq!(members[1].offset, 16);
            assert_eq!(members[2].offset, 28);
            assert!(*span >= 32);
        } else {
            panic!("expected struct");
        }

        ctx.module.global_variables.append(
            naga::GlobalVariable {
                name: Some(String::from("ubo")),
                space: naga::AddressSpace::Uniform,
                binding: Some(naga::ResourceBinding {
                    group: 0,
                    binding: 0,
                }),
                ty: ubo_h,
                init: None,
                memory_decorations: naga::MemoryDecorations::empty(),
            },
            naga::Span::UNDEFINED,
        );
        ctx.module.global_variables.append(
            naga::GlobalVariable {
                name: Some(String::from("ssbo")),
                space: naga::AddressSpace::Storage {
                    access: naga::StorageAccess::LOAD | naga::StorageAccess::STORE,
                },
                binding: Some(naga::ResourceBinding {
                    group: 0,
                    binding: 1,
                }),
                ty: ssbo_h,
                init: None,
                memory_decorations: naga::MemoryDecorations::empty(),
            },
            naga::Span::UNDEFINED,
        );

        push_empty_compute_entry(&mut ctx.module);
        validate_all_backends(&ctx.module, BackendCheckOpts::default());
    }

    #[test]
    fn constant_emission_scalars_vectors_matrices_arrays_structs() {
        let mut types = TypeArena::new();
        let bool_ty = types.intern(Type::Scalar(ScalarTy::Bool));
        let i32_ty = types.intern(Type::Scalar(ScalarTy::I32));
        let u32_ty = types.intern(Type::Scalar(ScalarTy::U32));
        let f32_ty = types.intern(Type::Scalar(ScalarTy::F32));
        let vec3_ty = types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Three,
        });
        let ivec4_ty = types.intern(Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Four,
        });
        let mat2x3_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Two,
            rows: VecSize::Three,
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
        let arr3_ty = types.intern(Type::Array {
            elem: f32_ty,
            size: ArraySize::Constant(3),
            stride: Some(4),
        });
        let pair_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("Pair")),
            fields: vec![
                make_field("tag", i32_ty, None),
                make_field("pos", vec3_ty, None),
            ],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));

        let mut ctx = ModuleContext::new();
        ctx.emit_const_global(
            Some(String::from("c_bool")),
            &ConstValue::Bool(true),
            bool_ty,
            &types,
        );
        ctx.emit_const_global(
            Some(String::from("c_i32")),
            &ConstValue::I32(-42),
            i32_ty,
            &types,
        );
        ctx.emit_const_global(
            Some(String::from("c_u32")),
            &ConstValue::U32(7),
            u32_ty,
            &types,
        );
        ctx.emit_const_global(
            Some(String::from("c_f32")),
            &ConstValue::F32(1.5),
            f32_ty,
            &types,
        );
        ctx.emit_const_global(
            Some(String::from("c_vec3")),
            &ConstValue::Composite {
                ty: vec3_ty,
                elements: vec![
                    ConstValue::F32(1.0),
                    ConstValue::F32(2.0),
                    ConstValue::F32(3.0),
                ],
            },
            vec3_ty,
            &types,
        );
        ctx.emit_const_global(
            Some(String::from("c_splat")),
            &ConstValue::I32(9),
            ivec4_ty,
            &types,
        );
        ctx.emit_const_global(
            Some(String::from("c_mat2x3_cols")),
            &ConstValue::Composite {
                ty: mat2x3_ty,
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
                ],
            },
            mat2x3_ty,
            &types,
        );
        ctx.emit_const_global(
            Some(String::from("c_mat2_flat")),
            &ConstValue::Composite {
                ty: mat2_ty,
                elements: vec![
                    ConstValue::F32(1.0),
                    ConstValue::F32(0.0),
                    ConstValue::F32(0.0),
                    ConstValue::F32(1.0),
                ],
            },
            mat2_ty,
            &types,
        );
        ctx.emit_const_global(
            Some(String::from("c_mat3_diag")),
            &ConstValue::F32(2.0),
            mat3_ty,
            &types,
        );
        ctx.emit_const_global(
            Some(String::from("c_arr3")),
            &ConstValue::Composite {
                ty: arr3_ty,
                elements: vec![
                    ConstValue::F32(0.25),
                    ConstValue::F32(0.5),
                    ConstValue::F32(0.75),
                ],
            },
            arr3_ty,
            &types,
        );
        ctx.emit_const_global(
            Some(String::from("c_pair")),
            &ConstValue::Composite {
                ty: pair_ty,
                elements: vec![
                    ConstValue::I32(3),
                    ConstValue::Composite {
                        ty: vec3_ty,
                        elements: vec![
                            ConstValue::F32(1.0),
                            ConstValue::F32(2.0),
                            ConstValue::F32(3.0),
                        ],
                    },
                ],
            },
            pair_ty,
            &types,
        );
        assert_eq!(ctx.module.constants.len(), 11);

        push_empty_compute_entry(&mut ctx.module);
        validate_all_backends(&ctx.module, BackendCheckOpts::default());
    }

    #[test]
    fn globals_bindings_spaces_and_entry_io_slots() {
        let mut stage = empty_stage(StageKind::Compute);
        let types = &mut stage.types;
        let f32_ty = types.intern(Type::Scalar(ScalarTy::F32));
        let uvec3_ty = types.intern(Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Three,
        });
        let atomic_u32_ty = types.intern(Type::Atomic(ScalarTy::U32));
        let shared_arr_ty = types.intern(Type::Array {
            elem: atomic_u32_ty,
            size: ArraySize::Constant(8),
            stride: Some(4),
        });
        let ubo_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("FrameUniforms")),
            fields: vec![make_field("exposure", f32_ty, Some(0))],
            layout: Some(LayoutRule::Std140),
            size: 16,
            align: 16,
            is_interface_block: true,
        }));
        let ssbo_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("OutBuffer")),
            fields: vec![make_field("value", f32_ty, Some(0))],
            layout: Some(LayoutRule::Std430),
            size: 4,
            align: 4,
            is_interface_block: true,
        }));
        let tex2d_ty = types.intern(Type::Texture {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            depth: false,
            kind: SampledKind::Float,
        });
        let smp_ty = types.intern(Type::SamplerObject { comparison: false });
        let storage_img_ty = types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Rgba16f,
            access: StorageAccess::READ_WRITE,
        });

        let const_sym = stage.symbols.symbols.alloc(Symbol::new(
            "PI",
            f32_ty,
            SymbolKind::Const(ConstValue::F32(std::f32::consts::PI)),
            Span::SYNTHETIC,
        ));
        stage.globals.push(const_sym);

        let mut priv_decl =
            Symbol::new("acc", f32_ty, SymbolKind::GlobalPrivate, Span::new(10, 25));
        priv_decl.const_init = Some(ConstValue::F32(1.0));
        let priv_sym = stage.symbols.symbols.alloc(priv_decl);
        stage.globals.push(priv_sym);

        let shared_sym = stage.symbols.symbols.alloc(Symbol::new(
            "hist",
            shared_arr_ty,
            SymbolKind::WorkgroupShared,
            Span::SYNTHETIC,
        ));
        stage.globals.push(shared_sym);

        let mut ubo_decl = Symbol::new(
            "u_frame",
            ubo_ty,
            SymbolKind::UniformBlock {
                block_name: String::from("FrameUniforms"),
            },
            Span::SYNTHETIC,
        );
        ubo_decl.binding.set = Some(0);
        ubo_decl.binding.binding = Some(0);
        let ubo_sym = stage.symbols.symbols.alloc(ubo_decl);
        stage.globals.push(ubo_sym);

        let ubo_member_sym = stage.symbols.symbols.alloc(Symbol::new(
            "exposure",
            f32_ty,
            SymbolKind::UniformBlockMember {
                block: ubo_sym,
                field_index: 0,
            },
            Span::SYNTHETIC,
        ));
        stage.globals.push(ubo_member_sym);

        let mut ro_ssbo = Symbol::new(
            "ro_buf",
            ssbo_ty,
            SymbolKind::StorageBlock {
                block_name: String::from("RoBuffer"),
            },
            Span::SYNTHETIC,
        );
        ro_ssbo.binding.set = Some(1);
        ro_ssbo.binding.binding = Some(0);
        ro_ssbo.memory.readonly = true;
        let ro_ssbo_sym = stage.symbols.symbols.alloc(ro_ssbo);
        stage.globals.push(ro_ssbo_sym);

        let mut wo_ssbo = Symbol::new(
            "wo_buf",
            ssbo_ty,
            SymbolKind::StorageBlock {
                block_name: String::from("OutBuffer"),
            },
            Span::SYNTHETIC,
        );
        wo_ssbo.binding.set = Some(1);
        wo_ssbo.binding.binding = Some(1);
        wo_ssbo.memory.writeonly = true;
        let wo_ssbo_sym = stage.symbols.symbols.alloc(wo_ssbo);
        stage.globals.push(wo_ssbo_sym);

        let mut tex_decl =
            Symbol::new("tex0", tex2d_ty, SymbolKind::TextureHandle, Span::SYNTHETIC);
        tex_decl.binding.set = Some(2);
        tex_decl.binding.binding = Some(0);
        let tex_sym = stage.symbols.symbols.alloc(tex_decl);
        stage.globals.push(tex_sym);

        let mut smp_decl = Symbol::new("smp0", smp_ty, SymbolKind::SamplerHandle, Span::SYNTHETIC);
        smp_decl.binding.set = Some(2);
        smp_decl.binding.binding = Some(1);
        let smp_sym = stage.symbols.symbols.alloc(smp_decl);
        stage.globals.push(smp_sym);

        let mut img_decl = Symbol::new(
            "img0",
            storage_img_ty,
            SymbolKind::StorageImage,
            Span::SYNTHETIC,
        );
        img_decl.binding.set = Some(2);
        img_decl.binding.binding = Some(2);
        let img_sym = stage.symbols.symbols.alloc(img_decl);
        stage.globals.push(img_sym);

        let ssbo_member_sym = stage.symbols.symbols.alloc(Symbol::new(
            "value",
            f32_ty,
            SymbolKind::StorageBlockMember {
                block: ro_ssbo_sym,
                field_index: 0,
            },
            Span::SYNTHETIC,
        ));
        stage.globals.push(ssbo_member_sym);

        let gid_sym = stage.symbols.symbols.alloc(Symbol::new(
            "gl_GlobalInvocationID",
            uvec3_ty,
            SymbolKind::Builtin(BuiltinVar::GlobalInvocationId),
            Span::SYNTHETIC,
        ));

        let mut entry = empty_entry_interface(stage.stage);
        entry.inputs.push(EntryIoSlot {
            symbol: gid_sym,
            name: String::from("gl_GlobalInvocationID"),
            ty: uvec3_ty,
            binding: EntryBinding::BuiltIn(BuiltinVar::GlobalInvocationId),
        });

        let mut ctx = ModuleContext::new();
        ctx.emit_globals(&stage, &entry);
        assert!(
            ctx.diagnostics.is_empty(),
            "unexpected diagnostics: {:?}",
            ctx.diagnostics
        );

        assert!(ctx.const_map.contains_key(&const_sym));
        assert!(!ctx.global_map.contains_key(&ubo_member_sym));
        assert!(!ctx.global_map.contains_key(&ssbo_member_sym));
        assert!(ctx.global_map.contains_key(&gid_sym));

        let priv_h = ctx.global_map[&priv_sym];
        assert_eq!(
            ctx.module.global_variables[priv_h].space,
            naga::AddressSpace::Private
        );
        assert!(ctx.module.global_variables[priv_h].init.is_some());
        assert_eq!(
            ctx.module.global_variables.get_span(priv_h),
            naga::Span::new(10, 25)
        );

        let shared_h = ctx.global_map[&shared_sym];
        assert_eq!(
            ctx.module.global_variables[shared_h].space,
            naga::AddressSpace::WorkGroup
        );

        let ubo_h = ctx.global_map[&ubo_sym];
        assert_eq!(
            ctx.module.global_variables[ubo_h].space,
            naga::AddressSpace::Uniform
        );
        assert_eq!(
            ctx.module.global_variables[ubo_h].binding,
            Some(naga::ResourceBinding {
                group: 0,
                binding: 0,
            })
        );

        let ro_h = ctx.global_map[&ro_ssbo_sym];
        assert_eq!(
            ctx.module.global_variables[ro_h].space,
            naga::AddressSpace::Storage {
                access: naga::StorageAccess::LOAD,
            }
        );

        let wo_h = ctx.global_map[&wo_ssbo_sym];
        assert_eq!(
            ctx.module.global_variables[wo_h].space,
            naga::AddressSpace::Storage {
                access: naga::StorageAccess::LOAD | naga::StorageAccess::STORE,
            }
        );

        assert_eq!(
            ctx.module.global_variables[ctx.global_map[&tex_sym]].space,
            naga::AddressSpace::Handle
        );
        assert_eq!(
            ctx.module.global_variables[ctx.global_map[&smp_sym]].space,
            naga::AddressSpace::Handle
        );
        assert_eq!(
            ctx.module.global_variables[ctx.global_map[&img_sym]].space,
            naga::AddressSpace::Handle
        );

        assert_eq!(
            ModuleContext::naga_span(Span::SYNTHETIC),
            naga::Span::UNDEFINED
        );
        assert_eq!(
            ModuleContext::naga_span(Span::new(8, 4)),
            naga::Span::UNDEFINED
        );
        assert_eq!(
            ModuleContext::naga_span(Span::new(4, 9)),
            naga::Span::new(4, 9)
        );

        // Wire a minimal compute body that reads the UBO and writes the storage buffer.
        let mut func = naga::Function {
            name: Some(String::from("main")),
            ..naga::Function::default()
        };
        let ubo_ptr = func.expressions.append(
            naga::Expression::GlobalVariable(ubo_h),
            naga::Span::UNDEFINED,
        );
        let wo_ptr = func.expressions.append(
            naga::Expression::GlobalVariable(wo_h),
            naga::Span::UNDEFINED,
        );
        let src_ptr = func.expressions.append(
            naga::Expression::AccessIndex {
                base: ubo_ptr,
                index: 0,
            },
            naga::Span::UNDEFINED,
        );
        let val = func.expressions.append(
            naga::Expression::Load { pointer: src_ptr },
            naga::Span::UNDEFINED,
        );
        let dst_ptr = func.expressions.append(
            naga::Expression::AccessIndex {
                base: wo_ptr,
                index: 0,
            },
            naga::Span::UNDEFINED,
        );
        func.body.push(
            naga::Statement::Emit(naga::Range::new_from_bounds(src_ptr, dst_ptr)),
            naga::Span::UNDEFINED,
        );
        func.body.push(
            naga::Statement::Store {
                pointer: dst_ptr,
                value: val,
            },
            naga::Span::UNDEFINED,
        );

        push_compute_entry(&mut ctx.module, func);

        validate_all_backends(&ctx.module, BackendCheckOpts::default());
    }

    #[test]
    fn a16_storage_image_multisampled_and_missing_format_error() {
        let mut stage = empty_stage(StageKind::Compute);
        let types = &mut stage.types;
        let ms_img_ty = types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: true,
            kind: SampledKind::Float,
            format: ImageFormat::Rgba16f,
            access: StorageAccess::READ_WRITE,
        });
        let unspec_img_ty = types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Unspecified,
            access: StorageAccess::WRITE_ONLY,
        });

        let mut ms_sym = Symbol::new(
            "ms_img",
            ms_img_ty,
            SymbolKind::StorageImage,
            Span::new(0, 10),
        );
        ms_sym.binding.set = Some(0);
        ms_sym.binding.binding = Some(0);
        let ms_id = stage.symbols.symbols.alloc(ms_sym);

        let mut unspec_sym = Symbol::new(
            "unspec_img",
            unspec_img_ty,
            SymbolKind::StorageImage,
            Span::new(20, 35),
        );
        unspec_sym.binding.set = Some(0);
        unspec_sym.binding.binding = Some(1);
        let unspec_id = stage.symbols.symbols.alloc(unspec_sym);

        stage.source_map = make_source_map("shader.comp", &[(0, 15, 3, 5), (20, 40, 7, 2)]);
        stage.globals = vec![ms_id, unspec_id];
        let mut ctx = ModuleContext::new();
        ctx.emit_globals(&stage, &empty_entry_interface(stage.stage));

        assert_eq!(ctx.diagnostics.len(), 2);
        assert_eq!(ctx.diagnostics[0].severity, Severity::Error);
        assert_eq!(ctx.diagnostics[0].code, DiagCode::UnsupportedFeature);
        assert_eq!(ctx.diagnostics[0].stage, Some(StageKind::Compute));
        assert_eq!(ctx.diagnostics[0].file, "shader.comp");
        assert_eq!(ctx.diagnostics[0].line, 3);
        assert_eq!(ctx.diagnostics[0].column, 5);
        assert!(ctx.diagnostics[0].message.contains("multisampled"));

        assert_eq!(ctx.diagnostics[1].severity, Severity::Error);
        assert_eq!(ctx.diagnostics[1].code, DiagCode::ImageFormatMissing);
        assert_eq!(ctx.diagnostics[1].file, "shader.comp");
        assert_eq!(ctx.diagnostics[1].line, 7);
        assert_eq!(ctx.diagnostics[1].column, 2);
        assert!(ctx.diagnostics[1].message.contains("format"));
    }

    #[test]
    fn a17_unbound_resources_and_illegal_globals_error() {
        let mut stage = empty_stage(StageKind::Fragment);
        let types = &mut stage.types;
        let f32_ty = types.intern(Type::Scalar(ScalarTy::F32));
        let u32_ty = types.intern(Type::Scalar(ScalarTy::U32));
        let runtime_arr_ty = types.intern(Type::Array {
            elem: f32_ty,
            size: ArraySize::Runtime,
            stride: Some(4),
        });
        let block_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("Block")),
            fields: vec![make_field("x", f32_ty, Some(0))],
            layout: Some(LayoutRule::Std140),
            size: 16,
            align: 16,
            is_interface_block: true,
        }));
        let tex_ty = types.intern(Type::Texture {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            depth: false,
            kind: SampledKind::Float,
        });
        let smp_ty = types.intern(Type::SamplerObject { comparison: false });
        let img_ty = types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Rgba8,
            access: StorageAccess::WRITE_ONLY,
        });
        let combined_ty = types.intern(Type::CombinedSampler {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            shadow: false,
            kind: SampledKind::Float,
        });

        let mut segs = Vec::new();
        let mut add = |name: &str, ty: TypeId, kind: SymbolKind, line: u32| {
            let start = line * 10;
            let s = Symbol::new(name, ty, kind, Span::new(start, start + 5));
            segs.push((start, start + 8, line, 1));
            stage.globals.push(stage.symbols.symbols.alloc(s));
        };

        add(
            "u_unbound",
            block_ty,
            SymbolKind::UniformBlock {
                block_name: String::from("UnboundUbo"),
            },
            1,
        );
        add(
            "s_unbound",
            block_ty,
            SymbolKind::StorageBlock {
                block_name: String::from("UnboundSsbo"),
            },
            2,
        );
        add("t_unbound", tex_ty, SymbolKind::TextureHandle, 3);
        add("p_unbound", smp_ty, SymbolKind::SamplerHandle, 4);
        add("i_unbound", img_ty, SymbolKind::StorageImage, 5);
        add("loose_u", u32_ty, SymbolKind::UniformLoose, 6);
        add("comb_s", combined_ty, SymbolKind::CombinedSampler, 7);
        add("bad_local", f32_ty, SymbolKind::Local, 8);
        add(
            "bad_param",
            f32_ty,
            SymbolKind::Param {
                dir: crate::ast::ParamDir::In,
            },
            9,
        );
        add(
            "bad_const",
            runtime_arr_ty,
            SymbolKind::Const(ConstValue::F32(0.0)),
            10,
        );
        add("bad_priv", runtime_arr_ty, SymbolKind::GlobalPrivate, 11);
        add(
            "bad_shared",
            runtime_arr_ty,
            SymbolKind::WorkgroupShared,
            12,
        );

        let bad_slot_sym = Symbol::new(
            "bad_slot",
            runtime_arr_ty,
            SymbolKind::StageInput,
            Span::new(130, 135),
        );
        segs.push((130, 138, 13, 1));
        let bad_slot_id = stage.symbols.symbols.alloc(bad_slot_sym);

        stage.source_map = make_source_map("globals.glsl", &segs);
        let mut entry = empty_entry_interface(stage.stage);
        entry.inputs.push(EntryIoSlot {
            symbol: bad_slot_id,
            name: String::from("bad_slot"),
            ty: runtime_arr_ty,
            binding: EntryBinding::Location {
                location: 0,
                interp: None,
                sampling: None,
                second_blend_source: false,
            },
        });

        let mut ctx = ModuleContext::new();
        ctx.emit_globals(&stage, &entry);

        assert_eq!(ctx.diagnostics.len(), 13);
        for (idx, diag) in ctx.diagnostics.iter().enumerate() {
            assert_eq!(diag.severity, Severity::Error);
            assert_eq!(diag.file, "globals.glsl");
            assert_eq!(diag.line, (idx as u32) + 1);
            assert_eq!(diag.column, 1);
            let expected_code = if idx < 5 {
                DiagCode::InvalidLayoutQualifier
            } else {
                DiagCode::InternalError
            };
            assert_eq!(diag.code, expected_code, "diag[{idx}]: {:?}", diag);
        }
    }

    #[test]
    fn c08_non_finite_float_constants_error() {
        let mut stage = empty_stage(StageKind::Vertex);
        let types = &mut stage.types;
        let f32_ty = types.intern(Type::Scalar(ScalarTy::F32));
        let f64_ty = types.intern(Type::Scalar(ScalarTy::F64));
        let i32_ty = types.intern(Type::Scalar(ScalarTy::I32));

        let cases = [
            ("c_nan", f32_ty, ConstValue::F32(f32::NAN), 1u32),
            ("c_inf", f32_ty, ConstValue::F32(f32::INFINITY), 2u32),
            ("c_f64_nan", f64_ty, ConstValue::F64(f64::NAN), 3u32),
            ("c_f64_ovf", f32_ty, ConstValue::F64(f64::MAX), 4u32),
            (
                "c_i32_nan",
                i32_ty,
                ConstValue::F32(f32::NEG_INFINITY),
                5u32,
            ),
        ];
        let mut segs = Vec::new();
        for (name, ty, val, line) in cases {
            let start = line * 10;
            let s = Symbol::new(
                name,
                ty,
                SymbolKind::Const(val),
                Span::new(start, start + 4),
            );
            segs.push((start, start + 6, line, 4));
            stage.globals.push(stage.symbols.symbols.alloc(s));
        }

        stage.source_map = make_source_map("consts.glsl", &segs);
        let mut ctx = ModuleContext::new();
        ctx.emit_globals(&stage, &empty_entry_interface(stage.stage));

        assert_eq!(ctx.diagnostics.len(), 5);
        for (idx, diag) in ctx.diagnostics.iter().enumerate() {
            assert_eq!(diag.severity, Severity::Error);
            assert_eq!(diag.code, DiagCode::NonFiniteConstExpr);
            assert_eq!(diag.file, "consts.glsl");
            assert_eq!(diag.line, (idx as u32) + 1);
            assert_eq!(diag.column, 4);
        }
    }

    #[test]
    fn c09_defensive_type_and_const_fallbacks_error() {
        let mut types = TypeArena::new();
        let void_ty = types.intern(Type::Void);
        let i32_ty = types.intern(Type::Scalar(ScalarTy::I32));
        let f32_ty = types.intern(Type::Scalar(ScalarTy::F32));
        let vec3_ty = types.intern(Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Three,
        });
        let mat2_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Two,
            rows: VecSize::Two,
        });
        let int_mat_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::I32,
            cols: VecSize::Two,
            rows: VecSize::Two,
        });
        let atomic_bool_ty = types.intern(Type::Atomic(ScalarTy::Bool));
        let zero_arr_ty = types.intern(Type::Array {
            elem: f32_ty,
            size: ArraySize::Constant(0),
            stride: None,
        });
        let bad_stride_arr_ty = types.intern(Type::Array {
            elem: vec3_ty,
            size: ArraySize::Constant(2),
            stride: Some(8),
        });
        let runtime_arr_ty = types.intern(Type::Array {
            elem: f32_ty,
            size: ArraySize::Runtime,
            stride: Some(4),
        });
        let empty_struct_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("Empty")),
            fields: Vec::new(),
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));
        let bad_off_struct_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("BadOff")),
            fields: vec![
                make_field("a", vec3_ty, Some(0)),
                make_field("b", vec3_ty, Some(4)),
            ],
            layout: Some(LayoutRule::Std430),
            size: 32,
            align: 16,
            is_interface_block: false,
        }));
        let combined_ty = types.intern(Type::CombinedSampler {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            shadow: false,
            kind: SampledKind::Float,
        });
        let empty_access_img_ty = types.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Rgba8,
            access: StorageAccess {
                load: false,
                store: false,
                atomic: false,
            },
        });
        let arr3_ty = types.intern(Type::Array {
            elem: f32_ty,
            size: ArraySize::Constant(3),
            stride: Some(4),
        });
        let pair_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("Pair")),
            fields: vec![make_field("a", i32_ty, None), make_field("b", f32_ty, None)],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));

        let check_type_err = |ty: TypeId, expected: DiagCode| {
            let mut ctx = ModuleContext::new();
            let _ = ctx.emit_type(ty, &types);
            assert!(
                ctx.diagnostics.iter().any(|d| d.code == expected),
                "expected {expected:?}, got {:?}",
                ctx.diagnostics
            );
        };
        check_type_err(void_ty, DiagCode::InternalError);
        check_type_err(int_mat_ty, DiagCode::InternalError);
        check_type_err(atomic_bool_ty, DiagCode::UnsupportedFeature);
        check_type_err(zero_arr_ty, DiagCode::InvalidArraySize);
        check_type_err(bad_stride_arr_ty, DiagCode::InternalError);
        check_type_err(empty_struct_ty, DiagCode::InternalError);
        check_type_err(bad_off_struct_ty, DiagCode::InternalError);
        check_type_err(combined_ty, DiagCode::InternalError);
        check_type_err(empty_access_img_ty, DiagCode::InternalError);

        // Deeply nested array type exceeds MAX_EMIT_DEPTH.
        let mut deep_ty = f32_ty;
        for _ in 0..=MAX_EMIT_DEPTH {
            deep_ty = types.intern(Type::Array {
                elem: deep_ty,
                size: ArraySize::Constant(1),
                stride: None,
            });
        }
        let mut deep_ctx = ModuleContext::new();
        let _ = deep_ctx.emit_type(deep_ty, &types);
        assert!(
            deep_ctx
                .diagnostics
                .iter()
                .any(|d| d.code == DiagCode::TypeDepthExceeded)
        );

        let check_const_err = |val: ConstValue, ty: TypeId, expected: DiagCode| {
            let mut ctx = ModuleContext::new();
            let _ = ctx.emit_const_value(&val, ty, &types, None);
            assert!(
                ctx.diagnostics.iter().any(|d| d.code == expected),
                "expected {expected:?}, got {:?}",
                ctx.diagnostics
            );
        };
        // Empty composite for vector & matrix.
        check_const_err(
            ConstValue::Composite {
                ty: vec3_ty,
                elements: Vec::new(),
            },
            vec3_ty,
            DiagCode::InternalError,
        );
        check_const_err(
            ConstValue::Composite {
                ty: mat2_ty,
                elements: Vec::new(),
            },
            mat2_ty,
            DiagCode::InternalError,
        );
        // Mismatched vector, matrix, array, struct counts.
        check_const_err(
            ConstValue::Composite {
                ty: vec3_ty,
                elements: vec![ConstValue::F32(1.0), ConstValue::F32(2.0)],
            },
            vec3_ty,
            DiagCode::InternalError,
        );
        check_const_err(
            ConstValue::Composite {
                ty: mat2_ty,
                elements: vec![
                    ConstValue::F32(1.0),
                    ConstValue::F32(2.0),
                    ConstValue::F32(3.0),
                ],
            },
            mat2_ty,
            DiagCode::InternalError,
        );
        check_const_err(
            ConstValue::Composite {
                ty: arr3_ty,
                elements: vec![ConstValue::F32(1.0)],
            },
            arr3_ty,
            DiagCode::InternalError,
        );
        check_const_err(
            ConstValue::Composite {
                ty: pair_ty,
                elements: vec![ConstValue::I32(1)],
            },
            pair_ty,
            DiagCode::InternalError,
        );
        // Runtime array & non-constructible const & composite passed for scalar.
        check_const_err(
            ConstValue::Composite {
                ty: runtime_arr_ty,
                elements: vec![ConstValue::F32(1.0)],
            },
            runtime_arr_ty,
            DiagCode::InternalError,
        );
        check_const_err(ConstValue::U32(0), void_ty, DiagCode::InternalError);
        check_const_err(
            ConstValue::Composite {
                ty: vec3_ty,
                elements: vec![ConstValue::F32(1.0)],
            },
            f32_ty,
            DiagCode::InternalError,
        );
    }

    #[test]
    fn group11_scalar_vec_helpers_and_type_insertion() {
        assert_eq!(emit_scalar(ScalarTy::Bool), naga::Scalar::BOOL);
        assert_eq!(emit_scalar(ScalarTy::I32), naga::Scalar::I32);
        assert_eq!(emit_scalar(ScalarTy::U32), naga::Scalar::U32);
        assert_eq!(emit_scalar(ScalarTy::F32), naga::Scalar::F32);
        assert_eq!(emit_scalar(ScalarTy::F64), naga::Scalar::F64);

        assert_eq!(emit_vec_size(VecSize::Two), naga::VectorSize::Bi);
        assert_eq!(emit_vec_size(VecSize::Three), naga::VectorSize::Tri);
        assert_eq!(emit_vec_size(VecSize::Four), naga::VectorSize::Quad);

        let mut ctx = ModuleContext::new();
        let s_u32 = ctx.insert_scalar_type(ScalarTy::U32);
        assert_eq!(
            ctx.module.types[s_u32].inner,
            naga::TypeInner::Scalar(naga::Scalar::U32)
        );
        let v_f32_3 = ctx.insert_vec_type(ScalarTy::F32, VecSize::Three);
        assert_eq!(
            ctx.module.types[v_f32_3].inner,
            naga::TypeInner::Vector {
                size: naga::VectorSize::Tri,
                scalar: naga::Scalar::F32,
            }
        );
        assert_eq!(ctx.insert_scalar_or_vec_type(ScalarTy::U32, None), s_u32);
        assert_eq!(
            ctx.insert_scalar_or_vec_type(ScalarTy::F32, Some(VecSize::Three)),
            v_f32_3
        );
    }

    #[test]
    fn group8_naga_type_layout_matches_naga_layouter() {
        let mut module = naga::Module::default();
        let f32_h = module.types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Scalar(naga::Scalar::F32),
            },
            naga::Span::UNDEFINED,
        );
        let f64_h = module.types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Scalar(naga::Scalar::F64),
            },
            naga::Span::UNDEFINED,
        );
        let atomic_u32_h = module.types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Atomic(naga::Scalar::U32),
            },
            naga::Span::UNDEFINED,
        );
        let vec3_h = module.types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Vector {
                    size: naga::VectorSize::Tri,
                    scalar: naga::Scalar::F32,
                },
            },
            naga::Span::UNDEFINED,
        );
        let mat2x3_h = module.types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Matrix {
                    columns: naga::VectorSize::Bi,
                    rows: naga::VectorSize::Tri,
                    scalar: naga::Scalar::F32,
                },
            },
            naga::Span::UNDEFINED,
        );
        let arr_const_h = module.types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Array {
                    base: vec3_h,
                    size: naga::ArraySize::Constant(NonZeroU32::new(3).expect("non-zero")),
                    stride: 16,
                },
            },
            naga::Span::UNDEFINED,
        );
        let arr_dyn_h = module.types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Array {
                    base: f32_h,
                    size: naga::ArraySize::Dynamic,
                    stride: 4,
                },
            },
            naga::Span::UNDEFINED,
        );
        let struct_h = module.types.insert(
            naga::Type {
                name: Some(String::from("S")),
                inner: naga::TypeInner::Struct {
                    members: vec![
                        naga::StructMember {
                            name: Some(String::from("a")),
                            ty: f32_h,
                            binding: None,
                            offset: 0,
                        },
                        naga::StructMember {
                            name: Some(String::from("b")),
                            ty: vec3_h,
                            binding: None,
                            offset: 16,
                        },
                    ],
                    span: 32,
                },
            },
            naga::Span::UNDEFINED,
        );
        let empty_struct_h = module.types.insert(
            naga::Type {
                name: Some(String::from("Empty")),
                inner: naga::TypeInner::Struct {
                    members: Vec::new(),
                    span: 0,
                },
            },
            naga::Span::UNDEFINED,
        );
        let ptr_h = module.types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Pointer {
                    base: f32_h,
                    space: naga::AddressSpace::Private,
                },
            },
            naga::Span::UNDEFINED,
        );
        let sampler_h = module.types.insert(
            naga::Type {
                name: None,
                inner: naga::TypeInner::Sampler { comparison: false },
            },
            naga::Span::UNDEFINED,
        );

        let mut layouter = naga::proc::Layouter::default();
        layouter
            .update(module.to_ctx())
            .expect("naga layouter failed");
        for h in [
            f32_h,
            f64_h,
            atomic_u32_h,
            vec3_h,
            mat2x3_h,
            arr_const_h,
            arr_dyn_h,
            struct_h,
            empty_struct_h,
            ptr_h,
            sampler_h,
        ] {
            let expected = (layouter[h].size, layouter[h].alignment * 1);
            assert_eq!(naga_type_layout(&module, h), expected);
        }
    }

    #[test]
    fn align_up_overflow_reports_type_too_large() {
        let mut stage = empty_stage(StageKind::Vertex);
        let types = &mut stage.types;
        let f32_ty = types.scalar(ScalarTy::F32);
        let huge_struct_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("Huge")),
            fields: vec![make_field("x", f32_ty, Some(0))],
            layout: Some(LayoutRule::Std140),
            size: u32::MAX,
            align: 16,
            is_interface_block: true,
        }));
        let mut ubo = Symbol::new(
            "u_huge",
            huge_struct_ty,
            SymbolKind::UniformBlock {
                block_name: String::from("Huge"),
            },
            Span::new(0, 6),
        );
        ubo.binding.set = Some(0);
        ubo.binding.binding = Some(0);
        let ubo_id = stage.symbols.symbols.alloc(ubo);
        stage.source_map = make_source_map("huge.vert", &[(0, 10, 4, 2)]);
        stage.globals = vec![ubo_id];
        let mut ctx = ModuleContext::new();
        ctx.emit_globals(&stage, &empty_entry_interface(stage.stage));

        assert_eq!(ctx.diagnostics.len(), 1);
        assert_eq!(ctx.diagnostics[0].severity, Severity::Error);
        assert_eq!(ctx.diagnostics[0].code, DiagCode::TypeTooLarge);
        assert_eq!(ctx.diagnostics[0].file, "huge.vert");
        assert_eq!(ctx.diagnostics[0].line, 4);
        assert_eq!(ctx.diagnostics[0].column, 2);
    }

    #[test]
    fn is_constructible_type_matches_wgsl_and_naga_rules() {
        let mut types = TypeArena::new();
        let u32_ty = types.scalar(ScalarTy::U32);
        let f32_ty = types.scalar(ScalarTy::F32);
        let atomic_u32_ty = types.intern(Type::Atomic(ScalarTy::U32));
        let atomic_arr_ty = types.intern(Type::Array {
            elem: atomic_u32_ty,
            size: ArraySize::Constant(4),
            stride: Some(4),
        });
        let zero_arr_ty = types.intern(Type::Array {
            elem: f32_ty,
            size: ArraySize::Constant(0),
            stride: None,
        });
        let empty_struct_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("Empty")),
            fields: Vec::new(),
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));
        let mut atomic_flag_field = make_field("cnt", u32_ty, Some(0));
        atomic_flag_field.is_atomic = true;
        let atomic_flag_struct_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("AtomicFlagged")),
            fields: vec![atomic_flag_field],
            layout: Some(LayoutRule::Std430),
            size: 4,
            align: 4,
            is_interface_block: false,
        }));

        assert!(!is_constructible_type(zero_arr_ty, &types, 0));
        assert!(!is_sized_data_type(zero_arr_ty, &types, 0));
        assert!(!is_constructible_type(empty_struct_ty, &types, 0));
        assert!(!is_sized_data_type(empty_struct_ty, &types, 0));
        assert!(!is_constructible_type(atomic_flag_struct_ty, &types, 0));
        assert!(is_sized_data_type(atomic_flag_struct_ty, &types, 0));
        assert!(!is_constructible_type(atomic_u32_ty, &types, 0));
        assert!(is_sized_data_type(atomic_u32_ty, &types, 0));
        assert!(!is_constructible_type(atomic_arr_ty, &types, 0));
        assert!(is_sized_data_type(atomic_arr_ty, &types, 0));

        // Depth 64 is constructible under MAX_EMIT_DEPTH (256), while MAX_EMIT_DEPTH itself is rejected.
        let mut depth_64 = f32_ty;
        for _ in 0..64 {
            depth_64 = types.intern(Type::Array {
                elem: depth_64,
                size: ArraySize::Constant(1),
                stride: None,
            });
        }
        assert!(is_constructible_type(depth_64, &types, 0));

        let mut depth_256 = depth_64;
        for _ in 64..MAX_EMIT_DEPTH {
            depth_256 = types.intern(Type::Array {
                elem: depth_256,
                size: ArraySize::Constant(1),
                stride: None,
            });
        }
        assert!(!is_constructible_type(depth_256, &types, 0));
    }

    #[test]
    fn matrix_all_shapes_std140_and_std430_col_and_row_major_layout_and_backends() {
        use crate::diag::DiagnosticBag;
        use crate::limits::Limits;
        use crate::sema::layout::materialize_type_layout;
        use crate::types::StructFieldTy;

        const ALL_SHAPES: [(&str, VecSize, VecSize); 9] = [
            ("m2", VecSize::Two, VecSize::Two),
            ("m23", VecSize::Two, VecSize::Three),
            ("m24", VecSize::Two, VecSize::Four),
            ("m32", VecSize::Three, VecSize::Two),
            ("m3", VecSize::Three, VecSize::Three),
            ("m34", VecSize::Three, VecSize::Four),
            ("m42", VecSize::Four, VecSize::Two),
            ("m43", VecSize::Four, VecSize::Three),
            ("m4", VecSize::Four, VecSize::Four),
        ];

        fn lowered_naga_mat_dims(
            cols: VecSize,
            rows: VecSize,
            rule: LayoutRule,
            row_major: bool,
        ) -> (VecSize, VecSize, u32) {
            let is_std140 = matches!(rule, LayoutRule::Std140);
            if row_major {
                let stored_rows = if is_std140 && cols == VecSize::Two {
                    VecSize::Four
                } else {
                    cols
                };
                let stride = if stored_rows == VecSize::Two { 8 } else { 16 };
                (rows, stored_rows, stride)
            } else {
                let stored_rows = if is_std140 && rows == VecSize::Two {
                    VecSize::Four
                } else {
                    rows
                };
                let stride = if stored_rows == VecSize::Two { 8 } else { 16 };
                (cols, stored_rows, stride)
            }
        }

        let cases = [
            ("Std140ColUbo", LayoutRule::Std140, false, true),
            ("Std140ColSsbo", LayoutRule::Std140, false, false),
            ("Std140RowUbo", LayoutRule::Std140, true, true),
            ("Std140RowSsbo", LayoutRule::Std140, true, false),
            ("Std430ColSsbo", LayoutRule::Std430, false, false),
            ("Std430RowSsbo", LayoutRule::Std430, true, false),
        ];

        let mut types = TypeArena::new();
        let f32_ty = types.scalar(ScalarTy::F32);
        let mut ctx = ModuleContext::new();
        let limits = Limits::default();
        let source_map = SourceMap::default();
        let mut diags = DiagnosticBag::new(limits.max_diagnostics);

        for (binding_idx, &(block_name, rule, row_major, is_uniform)) in cases.iter().enumerate() {
            let mut raw_fields = Vec::with_capacity(1 + ALL_SHAPES.len() * 2);
            raw_fields.push(StructFieldTy::plain("lead", f32_ty));
            for &(name, cols, rows) in &ALL_SHAPES {
                let mat_ty = types.intern(Type::Matrix {
                    scalar: ScalarTy::F32,
                    cols,
                    rows,
                });
                let arr_ty = types.intern(Type::Array {
                    elem: mat_ty,
                    size: ArraySize::Constant(2),
                    stride: None,
                });
                let mut f_single = StructFieldTy::plain(name, mat_ty);
                f_single.row_major = row_major;
                let mut f_arr = StructFieldTy::plain(format!("{name}_arr"), arr_ty);
                f_arr.row_major = row_major;
                raw_fields.push(f_single);
                raw_fields.push(f_arr);
            }
            let raw_block_ty = types.intern(Type::Struct(StructDef {
                name: Some(block_name.to_owned()),
                fields: raw_fields,
                layout: None,
                size: 0,
                align: 0,
                is_interface_block: true,
            }));
            let (mat_block_ty, mat_layout) = materialize_type_layout(
                raw_block_ty,
                rule,
                row_major,
                &mut types,
                &limits,
                &mut diags,
                Span::SYNTHETIC,
                StageKind::Compute,
                &source_map,
            )
            .expect("materialize_type_layout should succeed");
            assert!(
                !diags.has_errors(),
                "layout errors for {block_name}: {:?}",
                diags.as_slice()
            );

            // Apply the lowered Naga-native matrix storage shapes while preserving GLSL offsets/strides.
            let Type::Struct(mut lowered_def) = types.get(mat_block_ty).clone() else {
                panic!("expected struct");
            };
            let mut expected_strides = Vec::with_capacity(ALL_SHAPES.len());
            for (shape_idx, &(_, cols, rows)) in ALL_SHAPES.iter().enumerate() {
                let (stored_cols, stored_rows, expected_stride) =
                    lowered_naga_mat_dims(cols, rows, rule, row_major);
                expected_strides.push((stored_cols, stored_rows, expected_stride));
                let stored_mat = types.intern(Type::Matrix {
                    scalar: ScalarTy::F32,
                    cols: stored_cols,
                    rows: stored_rows,
                });
                let single_idx = 1 + shape_idx * 2;
                let arr_idx = single_idx + 1;
                assert_eq!(
                    lowered_def.fields[single_idx].matrix_stride,
                    Some(expected_stride),
                    "{block_name} field {} matrix_stride",
                    lowered_def.fields[single_idx].name
                );
                assert_eq!(
                    lowered_def.fields[arr_idx].matrix_stride,
                    Some(expected_stride),
                    "{block_name} field {} matrix_stride",
                    lowered_def.fields[arr_idx].name
                );
                lowered_def.fields[single_idx].ty = stored_mat;
                lowered_def.fields[single_idx].row_major = false;
                let Type::Array { size, stride, .. } = *types.get(lowered_def.fields[arr_idx].ty)
                else {
                    panic!("expected array");
                };
                let expected_arr_stride = stored_cols.count() * expected_stride;
                assert_eq!(
                    stride,
                    Some(expected_arr_stride),
                    "{block_name} field {} array stride",
                    lowered_def.fields[arr_idx].name
                );
                lowered_def.fields[arr_idx].ty = types.intern(Type::Array {
                    elem: stored_mat,
                    size,
                    stride,
                });
                lowered_def.fields[arr_idx].row_major = false;
            }

            let expected_offsets: Vec<u32> = lowered_def
                .fields
                .iter()
                .map(|f| f.offset.expect("materialized offset"))
                .collect();
            let expected_span = mat_layout.size;
            let lowered_block_ty = types.intern(Type::Struct(lowered_def));

            let naga_block_h = ctx.emit_type(lowered_block_ty, &types);
            assert!(
                ctx.diagnostics.is_empty(),
                "emit_type diagnostics for {block_name}: {:?}",
                ctx.diagnostics
            );

            let naga::TypeInner::Struct { members, span } = &ctx.module.types[naga_block_h].inner
            else {
                panic!("expected naga struct for {block_name}");
            };
            assert_eq!(*span, expected_span, "{block_name} struct span");
            assert_eq!(members.len(), expected_offsets.len());
            for (idx, member) in members.iter().enumerate() {
                assert_eq!(
                    member.offset, expected_offsets[idx],
                    "{block_name} member[{idx}] offset"
                );
            }
            for (shape_idx, &(stored_cols, stored_rows, expected_stride)) in
                expected_strides.iter().enumerate()
            {
                let single_ty = members[1 + shape_idx * 2].ty;
                let (mat_size, mat_align) = naga_type_layout(&ctx.module, single_ty);
                assert_eq!(
                    mat_align, expected_stride,
                    "{block_name} shape[{shape_idx}] naga column stride"
                );
                assert_eq!(
                    mat_size,
                    stored_cols.count() * expected_stride,
                    "{block_name} shape[{shape_idx}] naga matrix size"
                );
                assert_eq!(
                    ctx.module.types[single_ty].inner,
                    naga::TypeInner::Matrix {
                        columns: emit_vec_size(stored_cols),
                        rows: emit_vec_size(stored_rows),
                        scalar: naga::Scalar::F32,
                    }
                );
                let arr_ty = members[2 + shape_idx * 2].ty;
                let naga::TypeInner::Array { base, stride, .. } = ctx.module.types[arr_ty].inner
                else {
                    panic!("expected naga array for {block_name} shape[{shape_idx}]");
                };
                assert_eq!(base, single_ty);
                assert_eq!(
                    stride,
                    stored_cols.count() * expected_stride,
                    "{block_name} shape[{shape_idx}] naga array stride"
                );
            }

            let space = if is_uniform {
                naga::AddressSpace::Uniform
            } else {
                naga::AddressSpace::Storage {
                    access: naga::StorageAccess::LOAD | naga::StorageAccess::STORE,
                }
            };
            ctx.module.global_variables.append(
                naga::GlobalVariable {
                    name: Some(format!("b_{block_name}")),
                    space,
                    binding: Some(naga::ResourceBinding {
                        group: 0,
                        binding: binding_idx as u32,
                    }),
                    ty: naga_block_h,
                    init: None,
                    memory_decorations: naga::MemoryDecorations::empty(),
                },
                naga::Span::UNDEFINED,
            );
        }

        push_empty_compute_entry(&mut ctx.module);
        validate_all_backends(&ctx.module, BackendCheckOpts::default());
    }

    #[test]
    fn matrix_std140_unmaterialized_offsets_and_f64_strides() {
        use crate::test_util::{BackendKind, validate_module, write_one_backend};

        let mut types = TypeArena::new();
        let f32_ty = types.scalar(ScalarTy::F32);
        // Lowered std140 2-row matrices are widened to matCx4 before Naga emit.
        let mat2x4_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Two,
            rows: VecSize::Four,
        });
        let mat3x4_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Three,
            rows: VecSize::Four,
        });
        let mat4x4_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Four,
            rows: VecSize::Four,
        });

        for rule in [LayoutRule::Std140, LayoutRule::Shared, LayoutRule::Packed] {
            let block_ty = types.intern(Type::Struct(StructDef {
                name: Some(format!("Unmat_{rule:?}")),
                fields: vec![
                    make_field("lead", f32_ty, None),
                    make_field("m2", mat2x4_ty, None),
                    make_field("m32", mat3x4_ty, None),
                    make_field("m42", mat4x4_ty, None),
                    make_field("tail", f32_ty, None),
                ],
                layout: Some(rule),
                size: 0,
                align: 0,
                is_interface_block: true,
            }));
            let mut ctx = ModuleContext::new();
            let h = ctx.emit_type(block_ty, &types);
            assert!(ctx.diagnostics.is_empty(), "{:?}", ctx.diagnostics);
            let naga::TypeInner::Struct { members, span } = &ctx.module.types[h].inner else {
                panic!("expected struct");
            };
            assert_eq!(members[0].offset, 0);
            assert_eq!(members[1].offset, 16);
            assert_eq!(members[2].offset, 48);
            assert_eq!(members[3].offset, 96);
            assert_eq!(members[4].offset, 160);
            assert_eq!(*span, 176);
        }

        // f64 2-row matrices (dmat2/dmat3x2/dmat4x2) already have natural 16-byte Naga column stride.
        let dmat2_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F64,
            cols: VecSize::Two,
            rows: VecSize::Two,
        });
        let dmat3x2_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F64,
            cols: VecSize::Three,
            rows: VecSize::Two,
        });
        let dmat4x2_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F64,
            cols: VecSize::Four,
            rows: VecSize::Two,
        });
        let dmat_ubo_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("DmatUbo")),
            fields: vec![
                make_field("d2", dmat2_ty, Some(0)),
                make_field("d32", dmat3x2_ty, Some(32)),
                make_field("d42", dmat4x2_ty, Some(80)),
            ],
            layout: Some(LayoutRule::Std140),
            size: 144,
            align: 16,
            is_interface_block: true,
        }));
        let mut ctx = ModuleContext::new();
        let dmat_h = ctx.emit_type(dmat_ubo_ty, &types);
        assert!(ctx.diagnostics.is_empty(), "{:?}", ctx.diagnostics);
        let naga::TypeInner::Struct { members, span } = &ctx.module.types[dmat_h].inner else {
            panic!("expected struct");
        };
        assert_eq!(*span, 144);
        assert_eq!(naga_type_layout(&ctx.module, members[0].ty), (32, 16));
        assert_eq!(naga_type_layout(&ctx.module, members[1].ty), (48, 16));
        assert_eq!(naga_type_layout(&ctx.module, members[2].ty), (64, 16));
        ctx.module.global_variables.append(
            naga::GlobalVariable {
                name: Some(String::from("u_dmat")),
                space: naga::AddressSpace::Uniform,
                binding: Some(naga::ResourceBinding {
                    group: 0,
                    binding: 0,
                }),
                ty: dmat_h,
                init: None,
                memory_decorations: naga::MemoryDecorations::empty(),
            },
            naga::Span::UNDEFINED,
        );
        push_empty_compute_entry(&mut ctx.module);
        let opts = BackendCheckOpts::with_capabilities(naga::valid::Capabilities::FLOAT64);
        let info = validate_module(&ctx.module, opts).expect("dmat module should validate");
        write_one_backend(BackendKind::Spv, &ctx.module, &info, opts)
            .expect("SPIR-V backend should accept dmat2/dmat3x2/dmat4x2 UBO");
        write_one_backend(BackendKind::Glsl, &ctx.module, &info, opts)
            .expect("GLSL backend should accept dmat2/dmat3x2/dmat4x2 UBO");
    }

    #[test]
    fn buffer_bound_unlowered_matrix_is_refused_with_location() {
        let mut stage = empty_stage(StageKind::Compute);
        let types = &mut stage.types;
        let mat2_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Two,
            rows: VecSize::Two,
        });
        let mat3x2_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Three,
            rows: VecSize::Two,
        });
        let mat4x2_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Four,
            rows: VecSize::Two,
        });
        let mat2x3_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Two,
            rows: VecSize::Three,
        });
        let mat3x2_arr_ty = types.intern(Type::Array {
            elem: mat3x2_ty,
            size: ArraySize::Constant(2),
            stride: Some(48),
        });

        let mut f_ubo_m2 = make_field("m2", mat2_ty, Some(0));
        f_ubo_m2.matrix_stride = Some(16);
        let ubo_m2_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("BadUboM2")),
            fields: vec![f_ubo_m2],
            layout: Some(LayoutRule::Std140),
            size: 32,
            align: 16,
            is_interface_block: true,
        }));

        let ssbo_arr_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("BadSsboArr")),
            fields: vec![make_field("m32_arr", mat3x2_arr_ty, Some(0))],
            layout: Some(LayoutRule::Std140),
            size: 96,
            align: 16,
            is_interface_block: true,
        }));

        let nested_m42_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("NestedBadM42")),
            fields: vec![make_field("m42", mat4x2_ty, Some(0))],
            layout: Some(LayoutRule::Std140),
            size: 64,
            align: 16,
            is_interface_block: false,
        }));
        let ubo_nested_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("BadUboNested")),
            fields: vec![make_field("inner", nested_m42_ty, Some(0))],
            layout: Some(LayoutRule::Std140),
            size: 64,
            align: 16,
            is_interface_block: true,
        }));

        let mut f_rm_m23 = make_field("rm23", mat2x3_ty, Some(0));
        f_rm_m23.row_major = true;
        f_rm_m23.matrix_stride = Some(8);
        let ssbo_rm_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("BadSsboRowMajor")),
            fields: vec![f_rm_m23],
            layout: Some(LayoutRule::Std430),
            size: 24,
            align: 8,
            is_interface_block: true,
        }));

        let pc_m2_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("BadPushConst")),
            fields: vec![make_field("pc_m2", mat2_ty, Some(0))],
            layout: Some(LayoutRule::Std140),
            size: 32,
            align: 16,
            is_interface_block: true,
        }));

        let mut segs = Vec::new();

        let mut push_blk = |name: &str,
                            ty: TypeId,
                            kind: SymbolKind,
                            binding: Option<u32>,
                            push_const: bool,
                            line: u32| {
            let start = line * 10;
            let mut s = Symbol::new(name, ty, kind, Span::new(start, start + 5));
            s.binding.set = Some(0);
            s.binding.binding = binding;
            s.is_push_constant = push_const;
            segs.push((start, start + 8, line, 3));
            stage.globals.push(stage.symbols.symbols.alloc(s));
        };

        push_blk(
            "u_m2",
            ubo_m2_ty,
            SymbolKind::UniformBlock {
                block_name: String::from("BadUboM2"),
            },
            Some(0),
            false,
            1,
        );
        push_blk(
            "s_arr",
            ssbo_arr_ty,
            SymbolKind::StorageBlock {
                block_name: String::from("BadSsboArr"),
            },
            Some(1),
            false,
            2,
        );
        push_blk(
            "u_nested",
            ubo_nested_ty,
            SymbolKind::UniformBlock {
                block_name: String::from("BadUboNested"),
            },
            Some(2),
            false,
            3,
        );
        push_blk(
            "s_rm",
            ssbo_rm_ty,
            SymbolKind::StorageBlock {
                block_name: String::from("BadSsboRowMajor"),
            },
            Some(3),
            false,
            4,
        );
        push_blk(
            "pc",
            pc_m2_ty,
            SymbolKind::UniformBlock {
                block_name: String::from("BadPushConst"),
            },
            None,
            true,
            5,
        );

        stage.source_map = make_source_map("bad_mats.comp", &segs);
        let mut ctx = ModuleContext::new();
        ctx.emit_globals(&stage, &empty_entry_interface(stage.stage));

        assert_eq!(
            ctx.diagnostics.len(),
            5,
            "expected 5 buffer matrix diagnostics, got {:?}",
            ctx.diagnostics
        );
        let expected_fields = ["m2", "m32_arr", "m42", "rm23", "pc_m2"];
        for (idx, (diag, field)) in ctx.diagnostics.iter().zip(expected_fields).enumerate() {
            assert_eq!(diag.severity, Severity::Error);
            assert_eq!(diag.code, DiagCode::InternalError);
            assert_eq!(diag.stage, Some(StageKind::Compute));
            assert_eq!(diag.file, "bad_mats.comp");
            assert_eq!(diag.line, (idx as u32) + 1);
            assert_eq!(diag.column, 3);
            assert!(
                diag.message.contains(field),
                "diag[{idx}] should name `{field}`: {}",
                diag.message
            );
        }
    }

    #[test]
    fn non_buffer_struct_with_row_major_mat2x3_uses_naga_natural_layout() {
        let mut stage = empty_stage(StageKind::Compute);
        let types = &mut stage.types;
        let f32_ty = types.scalar(ScalarTy::F32);
        let mat2x3_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Two,
            rows: VecSize::Three,
        });
        let mat2_ty = types.intern(Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Two,
            rows: VecSize::Two,
        });

        // (a) Standalone plain struct matching W3-2 layout_plain_struct (offset: None, row_major preserved).
        let mut plain_rm_m = make_field("m", mat2x3_ty, None);
        plain_rm_m.row_major = true;
        let plain_rm_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("PlainLocalRM")),
            fields: vec![
                make_field("head", f32_ty, None),
                plain_rm_m,
                make_field("tail", f32_ty, None),
            ],
            layout: None,
            size: 64,
            align: 16,
            is_interface_block: false,
        }));

        // (b) Standalone struct with row_major mat2x3 + trailing float carrying stale host offset 24.
        let mut standalone_m = make_field("m", mat2x3_ty, Some(0));
        standalone_m.row_major = true;
        let standalone_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("StandaloneRM")),
            fields: vec![standalone_m, make_field("x", f32_ty, Some(24))],
            layout: None,
            size: 32,
            align: 8,
            is_interface_block: false,
        }));

        // (c) Materialized nested struct orig_ty from a std430 row_major buffer (used as load-helper return/temp type).
        let mut helper_m = make_field("m", mat2x3_ty, Some(0));
        helper_m.row_major = true;
        helper_m.matrix_stride = Some(8);
        let helper_rm_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("HelperRMOrig")),
            fields: vec![helper_m, make_field("x", f32_ty, Some(24))],
            layout: Some(LayoutRule::Std430),
            size: 32,
            align: 8,
            is_interface_block: false,
        }));

        // (d) Materialized nested struct orig_ty from a std140 UBO containing column-major mat2 (load-helper return type).
        let mut helper_m2 = make_field("m2", mat2_ty, Some(0));
        helper_m2.matrix_stride = Some(16);
        let helper_std140_ty = types.intern(Type::Struct(StructDef {
            name: Some(String::from("HelperStd140Orig")),
            fields: vec![helper_m2, make_field("x", f32_ty, Some(32))],
            layout: Some(LayoutRule::Std140),
            size: 48,
            align: 16,
            is_interface_block: false,
        }));

        let g0 = stage.symbols.symbols.alloc(Symbol::new(
            "g_plain_rm",
            plain_rm_ty,
            SymbolKind::GlobalPrivate,
            Span::SYNTHETIC,
        ));
        let g1 = stage.symbols.symbols.alloc(Symbol::new(
            "g_standalone",
            standalone_ty,
            SymbolKind::GlobalPrivate,
            Span::SYNTHETIC,
        ));
        let g2 = stage.symbols.symbols.alloc(Symbol::new(
            "g_helper_rm",
            helper_rm_ty,
            SymbolKind::GlobalPrivate,
            Span::SYNTHETIC,
        ));
        let g3 = stage.symbols.symbols.alloc(Symbol::new(
            "g_helper_std140",
            helper_std140_ty,
            SymbolKind::GlobalPrivate,
            Span::SYNTHETIC,
        ));

        stage.globals = vec![g0, g1, g2, g3];
        let mut ctx = ModuleContext::new();
        ctx.emit_globals(&stage, &empty_entry_interface(stage.stage));
        assert!(
            ctx.diagnostics.is_empty(),
            "non-buffer structs must not trigger buffer matrix errors: {:?}",
            ctx.diagnostics
        );

        let plain_h = ctx.type_map[&plain_rm_ty];
        let naga::TypeInner::Struct { members, span } = &ctx.module.types[plain_h].inner else {
            panic!("expected struct for plain_rm");
        };
        assert_eq!(members[0].offset, 0);
        assert_eq!(members[1].offset, 16);
        assert_eq!(members[2].offset, 48);
        assert_eq!(*span, 64);

        for (label, ty_id) in [("standalone", standalone_ty), ("helper_rm", helper_rm_ty)] {
            let h = ctx.type_map[&ty_id];
            let naga::TypeInner::Struct { members, span } = &ctx.module.types[h].inner else {
                panic!("expected struct for {label}");
            };
            assert_eq!(members[0].offset, 0, "{label} m offset");
            assert_eq!(members[1].offset, 32, "{label} x offset");
            assert_eq!(*span, 48, "{label} struct span");
        }

        push_empty_compute_entry(&mut ctx.module);
        validate_all_backends(&ctx.module, BackendCheckOpts::default());
    }
}
