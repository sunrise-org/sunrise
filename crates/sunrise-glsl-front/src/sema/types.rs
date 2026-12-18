use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{
    ArrayDim, AuxQual, ExprId, FieldDeclarator, InterpQual, StructField, StructSpec,
    TranslationUnit, TypeSpecId, TypeSpecKind,
};
use crate::diag::{DiagCode, DiagnosticBag};
use crate::lex::Keyword;
use crate::limits::Limits;
use crate::sema::layout::{compute_type_layout, layout_plain_struct};
use crate::span::{SourceMap, Span};
use crate::stage::StageKind;
use crate::sym::{ScopeId, SymbolArena};
use crate::types::{
    ArraySize, ImageDim, ImageFormat, Interpolation, LayoutRule, SampledKind, Sampling, ScalarTy,
    StorageAccess, StructDef, StructFieldTy, Type, TypeArena, TypeId, VecSize,
};

pub(crate) fn resolve_builtin_keyword(kw: Keyword, types: &mut TypeArena) -> Option<TypeId> {
    let ty = match kw {
        Keyword::Void => Type::Void,
        Keyword::Bool => Type::Scalar(ScalarTy::Bool),
        Keyword::Int => Type::Scalar(ScalarTy::I32),
        Keyword::Uint => Type::Scalar(ScalarTy::U32),
        Keyword::Float => Type::Scalar(ScalarTy::F32),
        Keyword::Double => Type::Scalar(ScalarTy::F64),
        Keyword::Vec2 => Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Two,
        },
        Keyword::Vec3 => Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Three,
        },
        Keyword::Vec4 => Type::Vector {
            scalar: ScalarTy::F32,
            size: VecSize::Four,
        },
        Keyword::DVec2 => Type::Vector {
            scalar: ScalarTy::F64,
            size: VecSize::Two,
        },
        Keyword::DVec3 => Type::Vector {
            scalar: ScalarTy::F64,
            size: VecSize::Three,
        },
        Keyword::DVec4 => Type::Vector {
            scalar: ScalarTy::F64,
            size: VecSize::Four,
        },
        Keyword::BVec2 => Type::Vector {
            scalar: ScalarTy::Bool,
            size: VecSize::Two,
        },
        Keyword::BVec3 => Type::Vector {
            scalar: ScalarTy::Bool,
            size: VecSize::Three,
        },
        Keyword::BVec4 => Type::Vector {
            scalar: ScalarTy::Bool,
            size: VecSize::Four,
        },
        Keyword::IVec2 => Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Two,
        },
        Keyword::IVec3 => Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Three,
        },
        Keyword::IVec4 => Type::Vector {
            scalar: ScalarTy::I32,
            size: VecSize::Four,
        },
        Keyword::UVec2 => Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Two,
        },
        Keyword::UVec3 => Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Three,
        },
        Keyword::UVec4 => Type::Vector {
            scalar: ScalarTy::U32,
            size: VecSize::Four,
        },
        Keyword::Mat2 | Keyword::Mat2x2 => Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Two,
            rows: VecSize::Two,
        },
        Keyword::Mat3 | Keyword::Mat3x3 => Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Three,
            rows: VecSize::Three,
        },
        Keyword::Mat4 | Keyword::Mat4x4 => Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Four,
            rows: VecSize::Four,
        },
        Keyword::Mat2x3 => Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Two,
            rows: VecSize::Three,
        },
        Keyword::Mat2x4 => Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Two,
            rows: VecSize::Four,
        },
        Keyword::Mat3x2 => Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Three,
            rows: VecSize::Two,
        },
        Keyword::Mat3x4 => Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Three,
            rows: VecSize::Four,
        },
        Keyword::Mat4x2 => Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Four,
            rows: VecSize::Two,
        },
        Keyword::Mat4x3 => Type::Matrix {
            scalar: ScalarTy::F32,
            cols: VecSize::Four,
            rows: VecSize::Three,
        },
        Keyword::DMat2 | Keyword::DMat2x2 => Type::Matrix {
            scalar: ScalarTy::F64,
            cols: VecSize::Two,
            rows: VecSize::Two,
        },
        Keyword::DMat3 | Keyword::DMat3x3 => Type::Matrix {
            scalar: ScalarTy::F64,
            cols: VecSize::Three,
            rows: VecSize::Three,
        },
        Keyword::DMat4 | Keyword::DMat4x4 => Type::Matrix {
            scalar: ScalarTy::F64,
            cols: VecSize::Four,
            rows: VecSize::Four,
        },
        Keyword::DMat2x3 => Type::Matrix {
            scalar: ScalarTy::F64,
            cols: VecSize::Two,
            rows: VecSize::Three,
        },
        Keyword::DMat2x4 => Type::Matrix {
            scalar: ScalarTy::F64,
            cols: VecSize::Two,
            rows: VecSize::Four,
        },
        Keyword::DMat3x2 => Type::Matrix {
            scalar: ScalarTy::F64,
            cols: VecSize::Three,
            rows: VecSize::Two,
        },
        Keyword::DMat3x4 => Type::Matrix {
            scalar: ScalarTy::F64,
            cols: VecSize::Three,
            rows: VecSize::Four,
        },
        Keyword::DMat4x2 => Type::Matrix {
            scalar: ScalarTy::F64,
            cols: VecSize::Four,
            rows: VecSize::Two,
        },
        Keyword::DMat4x3 => Type::Matrix {
            scalar: ScalarTy::F64,
            cols: VecSize::Four,
            rows: VecSize::Three,
        },
        Keyword::AtomicUint => Type::Atomic(ScalarTy::U32),
        Keyword::Sampler1D => {
            combined_sampler(ImageDim::D1, false, false, false, SampledKind::Float)
        }
        Keyword::Sampler2D => {
            combined_sampler(ImageDim::D2, false, false, false, SampledKind::Float)
        }
        Keyword::Sampler3D => {
            combined_sampler(ImageDim::D3, false, false, false, SampledKind::Float)
        }
        Keyword::SamplerCube => {
            combined_sampler(ImageDim::Cube, false, false, false, SampledKind::Float)
        }
        Keyword::Sampler2DRect => {
            combined_sampler(ImageDim::Rect, false, false, false, SampledKind::Float)
        }
        Keyword::Sampler1DShadow => {
            combined_sampler(ImageDim::D1, false, false, true, SampledKind::Float)
        }
        Keyword::Sampler2DShadow => {
            combined_sampler(ImageDim::D2, false, false, true, SampledKind::Float)
        }
        Keyword::Sampler2DRectShadow => {
            combined_sampler(ImageDim::Rect, false, false, true, SampledKind::Float)
        }
        Keyword::Sampler1DArray => {
            combined_sampler(ImageDim::D1, true, false, false, SampledKind::Float)
        }
        Keyword::Sampler2DArray => {
            combined_sampler(ImageDim::D2, true, false, false, SampledKind::Float)
        }
        Keyword::Sampler1DArrayShadow => {
            combined_sampler(ImageDim::D1, true, false, true, SampledKind::Float)
        }
        Keyword::Sampler2DArrayShadow => {
            combined_sampler(ImageDim::D2, true, false, true, SampledKind::Float)
        }
        Keyword::SamplerCubeShadow => {
            combined_sampler(ImageDim::Cube, false, false, true, SampledKind::Float)
        }
        Keyword::SamplerCubeArray => {
            combined_sampler(ImageDim::Cube, true, false, false, SampledKind::Float)
        }
        Keyword::SamplerCubeArrayShadow => {
            combined_sampler(ImageDim::Cube, true, false, true, SampledKind::Float)
        }
        Keyword::SamplerBuffer => {
            combined_sampler(ImageDim::Buffer, false, false, false, SampledKind::Float)
        }
        Keyword::Sampler2DMS => {
            combined_sampler(ImageDim::D2, false, true, false, SampledKind::Float)
        }
        Keyword::Sampler2DMSArray => {
            combined_sampler(ImageDim::D2, true, true, false, SampledKind::Float)
        }
        Keyword::ISampler1D => {
            combined_sampler(ImageDim::D1, false, false, false, SampledKind::Sint)
        }
        Keyword::ISampler2D => {
            combined_sampler(ImageDim::D2, false, false, false, SampledKind::Sint)
        }
        Keyword::ISampler3D => {
            combined_sampler(ImageDim::D3, false, false, false, SampledKind::Sint)
        }
        Keyword::ISamplerCube => {
            combined_sampler(ImageDim::Cube, false, false, false, SampledKind::Sint)
        }
        Keyword::ISampler2DRect => {
            combined_sampler(ImageDim::Rect, false, false, false, SampledKind::Sint)
        }
        Keyword::ISampler1DArray => {
            combined_sampler(ImageDim::D1, true, false, false, SampledKind::Sint)
        }
        Keyword::ISampler2DArray => {
            combined_sampler(ImageDim::D2, true, false, false, SampledKind::Sint)
        }
        Keyword::ISamplerCubeArray => {
            combined_sampler(ImageDim::Cube, true, false, false, SampledKind::Sint)
        }
        Keyword::ISamplerBuffer => {
            combined_sampler(ImageDim::Buffer, false, false, false, SampledKind::Sint)
        }
        Keyword::ISampler2DMS => {
            combined_sampler(ImageDim::D2, false, true, false, SampledKind::Sint)
        }
        Keyword::ISampler2DMSArray => {
            combined_sampler(ImageDim::D2, true, true, false, SampledKind::Sint)
        }
        Keyword::USampler1D => {
            combined_sampler(ImageDim::D1, false, false, false, SampledKind::Uint)
        }
        Keyword::USampler2D => {
            combined_sampler(ImageDim::D2, false, false, false, SampledKind::Uint)
        }
        Keyword::USampler3D => {
            combined_sampler(ImageDim::D3, false, false, false, SampledKind::Uint)
        }
        Keyword::USamplerCube => {
            combined_sampler(ImageDim::Cube, false, false, false, SampledKind::Uint)
        }
        Keyword::USampler2DRect => {
            combined_sampler(ImageDim::Rect, false, false, false, SampledKind::Uint)
        }
        Keyword::USampler1DArray => {
            combined_sampler(ImageDim::D1, true, false, false, SampledKind::Uint)
        }
        Keyword::USampler2DArray => {
            combined_sampler(ImageDim::D2, true, false, false, SampledKind::Uint)
        }
        Keyword::USamplerCubeArray => {
            combined_sampler(ImageDim::Cube, true, false, false, SampledKind::Uint)
        }
        Keyword::USamplerBuffer => {
            combined_sampler(ImageDim::Buffer, false, false, false, SampledKind::Uint)
        }
        Keyword::USampler2DMS => {
            combined_sampler(ImageDim::D2, false, true, false, SampledKind::Uint)
        }
        Keyword::USampler2DMSArray => {
            combined_sampler(ImageDim::D2, true, true, false, SampledKind::Uint)
        }
        Keyword::Image1D => storage_image(ImageDim::D1, false, false, SampledKind::Float),
        Keyword::Image2D => storage_image(ImageDim::D2, false, false, SampledKind::Float),
        Keyword::Image3D => storage_image(ImageDim::D3, false, false, SampledKind::Float),
        Keyword::ImageCube => storage_image(ImageDim::Cube, false, false, SampledKind::Float),
        Keyword::Image2DRect => storage_image(ImageDim::Rect, false, false, SampledKind::Float),
        Keyword::Image1DArray => storage_image(ImageDim::D1, true, false, SampledKind::Float),
        Keyword::Image2DArray => storage_image(ImageDim::D2, true, false, SampledKind::Float),
        Keyword::ImageCubeArray => storage_image(ImageDim::Cube, true, false, SampledKind::Float),
        Keyword::ImageBuffer => storage_image(ImageDim::Buffer, false, false, SampledKind::Float),
        Keyword::Image2DMS => storage_image(ImageDim::D2, false, true, SampledKind::Float),
        Keyword::Image2DMSArray => storage_image(ImageDim::D2, true, true, SampledKind::Float),
        Keyword::IImage1D => storage_image(ImageDim::D1, false, false, SampledKind::Sint),
        Keyword::IImage2D => storage_image(ImageDim::D2, false, false, SampledKind::Sint),
        Keyword::IImage3D => storage_image(ImageDim::D3, false, false, SampledKind::Sint),
        Keyword::IImageCube => storage_image(ImageDim::Cube, false, false, SampledKind::Sint),
        Keyword::IImage2DRect => storage_image(ImageDim::Rect, false, false, SampledKind::Sint),
        Keyword::IImage1DArray => storage_image(ImageDim::D1, true, false, SampledKind::Sint),
        Keyword::IImage2DArray => storage_image(ImageDim::D2, true, false, SampledKind::Sint),
        Keyword::IImageCubeArray => storage_image(ImageDim::Cube, true, false, SampledKind::Sint),
        Keyword::IImageBuffer => storage_image(ImageDim::Buffer, false, false, SampledKind::Sint),
        Keyword::IImage2DMS => storage_image(ImageDim::D2, false, true, SampledKind::Sint),
        Keyword::IImage2DMSArray => storage_image(ImageDim::D2, true, true, SampledKind::Sint),
        Keyword::UImage1D => storage_image(ImageDim::D1, false, false, SampledKind::Uint),
        Keyword::UImage2D => storage_image(ImageDim::D2, false, false, SampledKind::Uint),
        Keyword::UImage3D => storage_image(ImageDim::D3, false, false, SampledKind::Uint),
        Keyword::UImageCube => storage_image(ImageDim::Cube, false, false, SampledKind::Uint),
        Keyword::UImage2DRect => storage_image(ImageDim::Rect, false, false, SampledKind::Uint),
        Keyword::UImage1DArray => storage_image(ImageDim::D1, true, false, SampledKind::Uint),
        Keyword::UImage2DArray => storage_image(ImageDim::D2, true, false, SampledKind::Uint),
        Keyword::UImageCubeArray => storage_image(ImageDim::Cube, true, false, SampledKind::Uint),
        Keyword::UImageBuffer => storage_image(ImageDim::Buffer, false, false, SampledKind::Uint),
        Keyword::UImage2DMS => storage_image(ImageDim::D2, false, true, SampledKind::Uint),
        Keyword::UImage2DMSArray => storage_image(ImageDim::D2, true, true, SampledKind::Uint),
        Keyword::Sampler => Type::SamplerObject { comparison: false },
        Keyword::SamplerShadow => Type::SamplerObject { comparison: true },
        Keyword::Texture1D => separate_texture(ImageDim::D1, false, false, SampledKind::Float),
        Keyword::Texture2D => separate_texture(ImageDim::D2, false, false, SampledKind::Float),
        Keyword::Texture3D => separate_texture(ImageDim::D3, false, false, SampledKind::Float),
        Keyword::TextureCube => separate_texture(ImageDim::Cube, false, false, SampledKind::Float),
        Keyword::Texture2DRect => {
            separate_texture(ImageDim::Rect, false, false, SampledKind::Float)
        }
        Keyword::Texture1DArray => separate_texture(ImageDim::D1, true, false, SampledKind::Float),
        Keyword::Texture2DArray => separate_texture(ImageDim::D2, true, false, SampledKind::Float),
        Keyword::TextureCubeArray => {
            separate_texture(ImageDim::Cube, true, false, SampledKind::Float)
        }
        Keyword::TextureBuffer => {
            separate_texture(ImageDim::Buffer, false, false, SampledKind::Float)
        }
        Keyword::Texture2DMS => separate_texture(ImageDim::D2, false, true, SampledKind::Float),
        Keyword::Texture2DMSArray => separate_texture(ImageDim::D2, true, true, SampledKind::Float),
        Keyword::ITexture1D => separate_texture(ImageDim::D1, false, false, SampledKind::Sint),
        Keyword::ITexture2D => separate_texture(ImageDim::D2, false, false, SampledKind::Sint),
        Keyword::ITexture3D => separate_texture(ImageDim::D3, false, false, SampledKind::Sint),
        Keyword::ITextureCube => separate_texture(ImageDim::Cube, false, false, SampledKind::Sint),
        Keyword::ITexture2DRect => {
            separate_texture(ImageDim::Rect, false, false, SampledKind::Sint)
        }
        Keyword::ITexture1DArray => separate_texture(ImageDim::D1, true, false, SampledKind::Sint),
        Keyword::ITexture2DArray => separate_texture(ImageDim::D2, true, false, SampledKind::Sint),
        Keyword::ITextureCubeArray => {
            separate_texture(ImageDim::Cube, true, false, SampledKind::Sint)
        }
        Keyword::ITextureBuffer => {
            separate_texture(ImageDim::Buffer, false, false, SampledKind::Sint)
        }
        Keyword::ITexture2DMS => separate_texture(ImageDim::D2, false, true, SampledKind::Sint),
        Keyword::ITexture2DMSArray => separate_texture(ImageDim::D2, true, true, SampledKind::Sint),
        Keyword::UTexture1D => separate_texture(ImageDim::D1, false, false, SampledKind::Uint),
        Keyword::UTexture2D => separate_texture(ImageDim::D2, false, false, SampledKind::Uint),
        Keyword::UTexture3D => separate_texture(ImageDim::D3, false, false, SampledKind::Uint),
        Keyword::UTextureCube => separate_texture(ImageDim::Cube, false, false, SampledKind::Uint),
        Keyword::UTexture2DRect => {
            separate_texture(ImageDim::Rect, false, false, SampledKind::Uint)
        }
        Keyword::UTexture1DArray => separate_texture(ImageDim::D1, true, false, SampledKind::Uint),
        Keyword::UTexture2DArray => separate_texture(ImageDim::D2, true, false, SampledKind::Uint),
        Keyword::UTextureCubeArray => {
            separate_texture(ImageDim::Cube, true, false, SampledKind::Uint)
        }
        Keyword::UTextureBuffer => {
            separate_texture(ImageDim::Buffer, false, false, SampledKind::Uint)
        }
        Keyword::UTexture2DMS => separate_texture(ImageDim::D2, false, true, SampledKind::Uint),
        Keyword::UTexture2DMSArray => separate_texture(ImageDim::D2, true, true, SampledKind::Uint),
        _ => return None,
    };
    Some(types.intern(ty))
}

pub(crate) fn collect_type_dim_exprs(
    unit: &TranslationUnit,
    spec_id: TypeSpecId,
    extra_dims: &[ArrayDim],
    max_type_depth: usize,
) -> Result<Vec<(ExprId, Span)>, Span> {
    enum Visit<'a> {
        Spec(TypeSpecId, usize),
        Fields(&'a [StructField], usize),
        Declarators(&'a [FieldDeclarator]),
    }

    let mut collected = Vec::new();
    let mut append_dims = |dims: &[ArrayDim]| {
        collected.extend(
            dims.iter()
                .filter_map(|dim| dim.size.map(|id| (id, dim.span))),
        );
    };
    let mut pending = vec![Visit::Spec(spec_id, 0)];
    while let Some(visit) = pending.pop() {
        match visit {
            Visit::Spec(id, depth) => {
                let spec = unit.type_specs.get(id);
                append_dims(&spec.dims);
                if depth == 0 {
                    append_dims(extra_dims);
                }
                if let TypeSpecKind::Struct(struct_spec) = &spec.kind {
                    pending.push(Visit::Fields(&struct_spec.fields, depth));
                }
            }
            Visit::Fields(fields, depth) => {
                if let Some((field, remaining)) = fields.split_first() {
                    if depth == max_type_depth {
                        return Err(unit.type_specs.get(field.ty).span);
                    }
                    pending.push(Visit::Fields(remaining, depth));
                    pending.push(Visit::Declarators(&field.declarators));
                    pending.push(Visit::Spec(field.ty, depth + 1));
                }
            }
            Visit::Declarators(declarators) => {
                for declarator in declarators {
                    append_dims(&declarator.dims);
                }
            }
        }
    }
    Ok(collected)
}

pub(crate) fn resolve_type_spec(
    spec_id: TypeSpecId,
    extra_dims: &[ArrayDim],
    unit: &TranslationUnit,
    types: &mut TypeArena,
    symbols: &SymbolArena,
    scope: ScopeId,
    eval_dim: &mut dyn FnMut(ExprId) -> Option<u32>,
    anon_counter: &mut u32,
    limits: &Limits,
    source_map: Option<&SourceMap>,
    stage: StageKind,
    diags: &mut DiagnosticBag,
) -> Option<TypeId> {
    let mut ctx = ResolveCtx {
        unit,
        types,
        symbols,
        scope,
        eval_dim,
        anon_counter,
        limits,
        source_map,
        stage,
        diags,
    };
    ctx.resolve_spec(spec_id, extra_dims, 0)
}

pub(crate) fn apply_array_dims(
    base_ty: TypeId,
    dims: &[ArrayDim],
    allow_unsized_outer: bool,
    layout_span: Span,
    types: &mut TypeArena,
    eval_dim: &mut dyn FnMut(ExprId) -> Option<u32>,
    limits: &Limits,
    source_map: Option<&SourceMap>,
    stage: StageKind,
    diags: &mut DiagnosticBag,
) -> Option<TypeId> {
    if dims.is_empty() {
        return Some(base_ty);
    }
    let mut evaluated = Vec::with_capacity(dims.len());
    for (idx, dim) in dims.iter().enumerate() {
        let size = match dim.size {
            None => {
                if idx == 0 && allow_unsized_outer {
                    ArraySize::Runtime
                } else {
                    let msg = if idx == 0 {
                        "array dimension size must be specified"
                    } else {
                        "only the outermost array dimension may be unsized"
                    };
                    diags.error(
                        DiagCode::InvalidArraySize,
                        Some(stage),
                        source_map,
                        Some(dim.span),
                        msg,
                    );
                    return None;
                }
            }
            Some(expr_id) => {
                let diag_count = diags.as_slice().len();
                match eval_dim(expr_id) {
                    Some(0) => {
                        diags.error(
                            DiagCode::InvalidArraySize,
                            Some(stage),
                            source_map,
                            Some(dim.span),
                            "array size must be greater than zero",
                        );
                        return None;
                    }
                    Some(n) => ArraySize::Constant(n),
                    None => {
                        if diags.as_slice().len() == diag_count {
                            diags.error(
                                DiagCode::InvalidArraySize,
                                Some(stage),
                                source_map,
                                Some(dim.span),
                                "array size must be a positive constant integer expression",
                            );
                        }
                        return None;
                    }
                }
            }
        };
        evaluated.push((size, dim.span));
    }

    let mut ty = base_ty;
    for (size, span) in evaluated.into_iter().rev() {
        if matches!(types.get(ty), Type::Void) {
            diags.error(
                DiagCode::TypeMismatch,
                Some(stage),
                source_map,
                Some(span),
                "array element type cannot be void",
            );
            return None;
        }
        if matches!(
            types.get(ty),
            Type::Array {
                size: ArraySize::Runtime,
                ..
            }
        ) {
            diags.error(
                DiagCode::InvalidArraySize,
                Some(stage),
                source_map,
                Some(span),
                "only the outermost array dimension may be unsized",
            );
            return None;
        }
        ty = types.intern(Type::Array {
            elem: ty,
            size,
            stride: None,
        });
        if type_depth(ty, types) > limits.max_type_depth {
            diags.error(
                DiagCode::TypeDepthExceeded,
                Some(stage),
                source_map,
                Some(span),
                format!(
                    "type nesting depth exceeds limit of {}",
                    limits.max_type_depth
                ),
            );
            return None;
        }
        // WARN(spec-reading): skips layout size check for runtime-sized outer arrays so blocks like gl_PerVertex gl_in[] pass, GLSL 4.60 §4.1.9
        if matches!(size, ArraySize::Runtime) || types.is_opaque(ty, types.len()) {
            continue;
        }
        // WARN(spec-reading): reports array TypeTooLarge at declaration layout_span while dimension errors use dim.span, GLSL 4.60 no rule found
        if compute_type_layout(
            ty,
            LayoutRule::Std430,
            false,
            types,
            limits,
            layout_span,
            source_map,
            Some(stage),
            diags,
        )
        .is_err()
        {
            return None;
        }
    }
    Some(ty)
}

pub(crate) fn type_depth(ty: TypeId, types: &TypeArena) -> usize {
    if ty.index() >= types.len() {
        return 0;
    }
    let mut memo: BTreeMap<TypeId, usize> = BTreeMap::new();
    let mut visiting: BTreeSet<TypeId> = BTreeSet::new();
    let mut stack: Vec<(TypeId, bool)> = vec![(ty, false)];
    while let Some((cur, expanded)) = stack.pop() {
        if memo.contains_key(&cur) {
            continue;
        }
        if cur.index() >= types.len() {
            memo.insert(cur, 0);
            continue;
        }
        if expanded {
            visiting.remove(&cur);
            let depth = match types.get(cur) {
                Type::Array { elem, .. } => memo.get(elem).copied().unwrap_or(0).saturating_add(1),
                Type::Struct(def) => {
                    let child_max = def
                        .fields
                        .iter()
                        .map(|f| memo.get(&f.ty).copied().unwrap_or(0))
                        .max()
                        .unwrap_or(0);
                    child_max.saturating_add(1)
                }
                _ => 0,
            };
            memo.insert(cur, depth);
            continue;
        }
        match types.get(cur) {
            Type::Array { elem, .. } => {
                if !visiting.insert(cur) {
                    memo.insert(cur, 0);
                    continue;
                }
                stack.push((cur, true));
                if !memo.contains_key(elem) && !visiting.contains(elem) {
                    stack.push((*elem, false));
                }
            }
            Type::Struct(def) => {
                if !visiting.insert(cur) {
                    memo.insert(cur, 0);
                    continue;
                }
                stack.push((cur, true));
                for field in &def.fields {
                    if !memo.contains_key(&field.ty) && !visiting.contains(&field.ty) {
                        stack.push((field.ty, false));
                    }
                }
            }
            _ => {
                memo.insert(cur, 0);
            }
        }
    }
    memo.get(&ty).copied().unwrap_or(0)
}

fn combined_sampler(
    dim: ImageDim,
    arrayed: bool,
    multisampled: bool,
    shadow: bool,
    kind: SampledKind,
) -> Type {
    Type::CombinedSampler {
        dim,
        arrayed,
        multisampled,
        shadow,
        kind,
    }
}

fn storage_image(dim: ImageDim, arrayed: bool, multisampled: bool, kind: SampledKind) -> Type {
    Type::Image {
        dim,
        arrayed,
        multisampled,
        kind,
        format: ImageFormat::Unspecified,
        access: StorageAccess::READ_WRITE,
    }
}

fn separate_texture(dim: ImageDim, arrayed: bool, multisampled: bool, kind: SampledKind) -> Type {
    Type::Texture {
        dim,
        arrayed,
        multisampled,
        depth: false,
        kind,
    }
}

struct ResolveCtx<'a> {
    unit: &'a TranslationUnit,
    types: &'a mut TypeArena,
    symbols: &'a SymbolArena,
    scope: ScopeId,
    eval_dim: &'a mut dyn FnMut(ExprId) -> Option<u32>,
    anon_counter: &'a mut u32,
    limits: &'a Limits,
    source_map: Option<&'a SourceMap>,
    stage: StageKind,
    diags: &'a mut DiagnosticBag,
}

impl<'a> ResolveCtx<'a> {
    fn resolve_spec(
        &mut self,
        spec_id: TypeSpecId,
        extra_dims: &[ArrayDim],
        nest_depth: usize,
    ) -> Option<TypeId> {
        let unit = self.unit;
        if spec_id.index() >= unit.type_specs.len() {
            self.push_error(
                DiagCode::InternalError,
                Span::SYNTHETIC,
                "invalid type specifier index",
            );
            return None;
        }
        let spec = unit.type_specs.get(spec_id);
        let base = match &spec.kind {
            TypeSpecKind::Builtin(kw) => match resolve_builtin_keyword(*kw, self.types) {
                Some(id) => id,
                None => {
                    self.push_error(
                        DiagCode::TypeMismatch,
                        spec.span,
                        "expected a type specifier",
                    );
                    return None;
                }
            },
            TypeSpecKind::Named(name) => match self.lookup_type(name) {
                Some(id) => id,
                None => {
                    self.push_error(
                        DiagCode::UndeclaredIdentifier,
                        spec.span,
                        format!("undeclared type `{name}`"),
                    );
                    return None;
                }
            },
            TypeSpecKind::Struct(struct_spec) => {
                self.resolve_struct(struct_spec, nest_depth + 1)?
            }
        };
        // GLSL 4.60 §4.1.9: declarator dims wrap outside type-specifier dims.
        let with_spec_dims = self.apply_array_dims(base, &spec.dims, spec.span)?;
        let final_ty = self.apply_array_dims(with_spec_dims, extra_dims, spec.span)?;
        if type_depth(final_ty, self.types) > self.limits.max_type_depth {
            self.push_error(
                DiagCode::TypeDepthExceeded,
                spec.span,
                format!(
                    "type nesting depth exceeds limit of {}",
                    self.limits.max_type_depth
                ),
            );
            return None;
        }
        Some(final_ty)
    }

    fn lookup_type(&self, name: &str) -> Option<TypeId> {
        let mut cur = Some(self.scope);
        let mut steps = 0usize;
        let max_steps = self.symbols.scopes.len();
        while let Some(id) = cur {
            if steps > max_steps || id.index() >= self.symbols.scopes.len() {
                break;
            }
            let scope = self.symbols.scopes.get(id);
            if let Some(&ty) = scope.types.get(name) {
                return Some(ty);
            }
            cur = scope.parent;
            steps += 1;
        }
        None
    }

    fn resolve_struct(&mut self, struct_spec: &'a StructSpec, nest_depth: usize) -> Option<TypeId> {
        if nest_depth > self.limits.max_type_depth {
            self.push_error(
                DiagCode::TypeDepthExceeded,
                struct_spec.span,
                format!(
                    "type nesting depth exceeds limit of {}",
                    self.limits.max_type_depth
                ),
            );
            return None;
        }
        let name = match &struct_spec.name {
            Some(n) => Some(n.clone()),
            None => {
                let tag = format!("$anon_{}", *self.anon_counter);
                *self.anon_counter = self.anon_counter.saturating_add(1);
                Some(tag)
            }
        };

        let mut resolved_fields = Vec::new();
        let mut field_spans = Vec::new();
        let mut seen_names: BTreeSet<String> = BTreeSet::new();
        let mut had_error = false;

        for field in &struct_spec.fields {
            let Some(field_base_ty) = self.resolve_spec(field.ty, &[], nest_depth) else {
                had_error = true;
                continue;
            };
            let interp = field.qualifiers.interp.map(|q| match q {
                InterpQual::Smooth => Interpolation::Perspective,
                InterpQual::Flat => Interpolation::Flat,
                InterpQual::NoPerspective => Interpolation::Linear,
            });
            let sampling = field.qualifiers.aux.map(|q| match q {
                AuxQual::Centroid => Sampling::Centroid,
                AuxQual::Sample => Sampling::Sample,
            });
            if field.qualifiers.storage.is_some() {
                self.push_error(
                    DiagCode::InvalidLayoutQualifier,
                    field.qualifiers.span,
                    "storage qualifier is not allowed on struct member",
                );
                had_error = true;
            }
            let mem = field.qualifiers.memory;
            if mem.coherent || mem.volatile || mem.restrict || mem.readonly || mem.writeonly {
                self.push_error(
                    DiagCode::InvalidLayoutQualifier,
                    field.qualifiers.span,
                    "memory qualifier is not allowed on struct member",
                );
                had_error = true;
            }
            let mut row_major = false;
            for item in &field.qualifiers.layout {
                if item.name == "row_major" && item.value.is_none() {
                    row_major = true;
                } else if item.name == "column_major" && item.value.is_none() {
                    row_major = false;
                } else {
                    self.push_error(
                        DiagCode::InvalidLayoutQualifier,
                        item.span,
                        format!(
                            "layout qualifier `{}` is not allowed on struct member",
                            item.name
                        ),
                    );
                    had_error = true;
                }
            }

            for decl in &field.declarators {
                if !seen_names.insert(decl.name.clone()) {
                    self.push_error(
                        DiagCode::RedeclaredIdentifier,
                        decl.span,
                        format!("duplicate struct member `{}`", decl.name),
                    );
                    had_error = true;
                    continue;
                }
                let Some(member_ty) = self.apply_array_dims(field_base_ty, &decl.dims, decl.span)
                else {
                    had_error = true;
                    continue;
                };
                if matches!(self.types.get(member_ty), Type::Void) {
                    self.push_error(
                        DiagCode::TypeMismatch,
                        decl.span,
                        format!("struct member `{}` cannot have void type", decl.name),
                    );
                    had_error = true;
                    continue;
                }
                if self.types.is_opaque(member_ty, self.types.len()) {
                    self.push_error(
                        DiagCode::TypeMismatch,
                        decl.span,
                        format!("struct member `{}` cannot have opaque type", decl.name),
                    );
                    had_error = true;
                    continue;
                }
                if matches!(
                    self.types.get(member_ty),
                    Type::Array {
                        size: ArraySize::Runtime,
                        ..
                    }
                ) {
                    self.push_error(
                        DiagCode::InvalidArraySize,
                        decl.span,
                        format!("struct member `{}` cannot be an unsized array", decl.name),
                    );
                    had_error = true;
                    continue;
                }
                resolved_fields.push(StructFieldTy {
                    row_major,
                    interp,
                    sampling,
                    ..StructFieldTy::plain(decl.name.clone(), member_ty)
                });
                field_spans.push(decl.span);
            }
        }

        if had_error {
            return None;
        }
        if resolved_fields.is_empty() {
            self.push_error(
                DiagCode::TypeMismatch,
                struct_spec.span,
                "struct must have at least one member",
            );
            return None;
        }

        let mut def = StructDef {
            name,
            fields: resolved_fields,
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        };
        if layout_plain_struct(
            &mut def,
            &field_spans,
            self.types,
            self.limits,
            struct_spec.span,
            self.source_map,
            self.stage,
            self.diags,
        )
        .is_err()
        {
            return None;
        }

        let struct_ty = self.types.intern(Type::Struct(def));
        if type_depth(struct_ty, self.types) > self.limits.max_type_depth {
            self.push_error(
                DiagCode::TypeDepthExceeded,
                struct_spec.span,
                format!(
                    "type nesting depth exceeds limit of {}",
                    self.limits.max_type_depth
                ),
            );
            return None;
        }
        Some(struct_ty)
    }

    fn apply_array_dims(
        &mut self,
        ty: TypeId,
        dims: &[ArrayDim],
        layout_span: Span,
    ) -> Option<TypeId> {
        apply_array_dims(
            ty,
            dims,
            true,
            layout_span,
            self.types,
            self.eval_dim,
            self.limits,
            self.source_map,
            self.stage,
            self.diags,
        )
    }

    fn push_error(&mut self, code: DiagCode, span: Span, msg: impl Into<String>) {
        self.diags
            .error(code, Some(self.stage), self.source_map, Some(span), msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arena::Arena;
    use crate::ast::{Expr, ExprKind, TypeQualifiers, TypeSpec};
    use crate::env::ValueTy;
    use crate::stage::VersionDirective;
    use crate::sym::Scope;

    fn empty_unit() -> TranslationUnit {
        TranslationUnit {
            stage: StageKind::Fragment,
            version: VersionDirective::default(),
            extensions: Vec::new(),
            decls: Vec::new(),
            exprs: Arena::new(),
            stmts: Arena::new(),
            decl_arena: Arena::new(),
            type_specs: Arena::new(),
        }
    }

    fn int_expr(unit: &mut TranslationUnit, value: u32) -> ExprId {
        unit.exprs.alloc(Expr {
            kind: ExprKind::UintLit(value),
            span: Span::new(0, 1),
        })
    }

    fn dim_const(unit: &mut TranslationUnit, value: u32, start: u32) -> ArrayDim {
        let expr = int_expr(unit, value);
        ArrayDim {
            size: Some(expr),
            span: Span::new(start, start + 1),
        }
    }

    fn eval_lit(unit: &TranslationUnit) -> impl FnMut(ExprId) -> Option<u32> + '_ {
        move |id| match unit.exprs.get(id).kind {
            ExprKind::UintLit(v) => Some(v),
            ExprKind::IntLit(v) => u32::try_from(v).ok(),
            _ => None,
        }
    }

    #[test]
    fn collect_type_dim_exprs_preserves_occurrence_order_and_first_depth_error() {
        let mut unit = empty_unit();
        let root_dim = dim_const(&mut unit, 2, 100);
        let extra_dim = dim_const(&mut unit, 3, 104);
        let inner_dim = dim_const(&mut unit, 4, 28);
        let leaf_dim = dim_const(&mut unit, 5, 18);
        let leaf_decl_dim = dim_const(&mut unit, 6, 22);
        let first_decl_dim = dim_const(&mut unit, 7, 35);
        let first_decl_next_dim = dim_const(&mut unit, 8, 38);
        let repeated_dim = ArrayDim {
            size: leaf_dim.size,
            span: Span::new(44, 47),
        };
        let unsized_dim = ArrayDim {
            size: None,
            span: Span::new(42, 44),
        };
        let sibling_dim = dim_const(&mut unit, 9, 55);
        let sibling_decl_dim = dim_const(&mut unit, 10, 60);

        let declarator = |name: &str, dims| FieldDeclarator {
            name: name.into(),
            dims,
            span: Span::SYNTHETIC,
        };
        let field = |ty, declarators| StructField {
            qualifiers: TypeQualifiers::default(),
            ty,
            declarators,
            span: Span::SYNTHETIC,
        };
        let leaf_span = Span::new(15, 19);
        let leaf = unit.type_specs.alloc(TypeSpec {
            kind: TypeSpecKind::Builtin(Keyword::Int),
            dims: vec![leaf_dim],
            span: leaf_span,
        });
        let inner_span = Span::new(7, 29);
        let inner = unit.type_specs.alloc(TypeSpec {
            kind: TypeSpecKind::Struct(StructSpec {
                name: None,
                fields: vec![field(leaf, vec![declarator("leaf", vec![leaf_decl_dim])])],
                span: Span::new(7, 28),
            }),
            dims: vec![inner_dim],
            span: inner_span,
        });
        let sibling = unit.type_specs.alloc(TypeSpec {
            kind: TypeSpecKind::Builtin(Keyword::Int),
            dims: vec![sibling_dim],
            span: Span::new(52, 56),
        });
        let root = unit.type_specs.alloc(TypeSpec {
            kind: TypeSpecKind::Struct(StructSpec {
                name: None,
                fields: vec![
                    field(
                        inner,
                        vec![
                            declarator("first", vec![first_decl_dim, first_decl_next_dim]),
                            declarator("second", vec![unsized_dim, repeated_dim]),
                        ],
                    ),
                    field(sibling, vec![declarator("sibling", vec![sibling_decl_dim])]),
                ],
                span: Span::new(0, 100),
            }),
            dims: vec![root_dim],
            span: Span::new(0, 101),
        });

        let expected = [
            root_dim,
            extra_dim,
            inner_dim,
            leaf_dim,
            leaf_decl_dim,
            first_decl_dim,
            first_decl_next_dim,
            repeated_dim,
            sibling_dim,
            sibling_decl_dim,
        ]
        .map(|dim| (dim.size.unwrap(), dim.span));
        assert_eq!(
            collect_type_dim_exprs(&unit, root, &[extra_dim], 2).unwrap(),
            expected
        );
        assert_eq!(
            collect_type_dim_exprs(&unit, root, &[extra_dim], 1),
            Err(leaf_span)
        );
        assert_eq!(
            collect_type_dim_exprs(&unit, root, &[extra_dim], 0),
            Err(inner_span)
        );
    }

    #[test]
    fn resolve_builtin_keywords_covers_all_categories() {
        let mut types = TypeArena::new();
        let mut check = |kw: Keyword, expected: Type| {
            let id = resolve_builtin_keyword(kw, &mut types).unwrap();
            assert_eq!(types.get(id), &expected);
        };
        check(Keyword::Void, Type::Void);
        check(Keyword::Float, Type::Scalar(ScalarTy::F32));
        check(Keyword::Double, Type::Scalar(ScalarTy::F64));
        check(
            Keyword::IVec3,
            Type::Vector {
                scalar: ScalarTy::I32,
                size: VecSize::Three,
            },
        );
        check(
            Keyword::Mat3x2,
            Type::Matrix {
                scalar: ScalarTy::F32,
                cols: VecSize::Three,
                rows: VecSize::Two,
            },
        );
        check(
            Keyword::DMat4x2,
            Type::Matrix {
                scalar: ScalarTy::F64,
                cols: VecSize::Four,
                rows: VecSize::Two,
            },
        );
        check(
            Keyword::Sampler2DArrayShadow,
            Type::CombinedSampler {
                dim: ImageDim::D2,
                arrayed: true,
                multisampled: false,
                shadow: true,
                kind: SampledKind::Float,
            },
        );
        check(
            Keyword::USamplerBuffer,
            Type::CombinedSampler {
                dim: ImageDim::Buffer,
                arrayed: false,
                multisampled: false,
                shadow: false,
                kind: SampledKind::Uint,
            },
        );
        check(
            Keyword::IImage2DMSArray,
            Type::Image {
                dim: ImageDim::D2,
                arrayed: true,
                multisampled: true,
                kind: SampledKind::Sint,
                format: ImageFormat::Unspecified,
                access: StorageAccess::READ_WRITE,
            },
        );
        check(
            Keyword::SamplerShadow,
            Type::SamplerObject { comparison: true },
        );
        check(
            Keyword::UTextureCubeArray,
            Type::Texture {
                dim: ImageDim::Cube,
                arrayed: true,
                multisampled: false,
                depth: false,
                kind: SampledKind::Uint,
            },
        );
        check(Keyword::AtomicUint, Type::Atomic(ScalarTy::U32));
        assert!(resolve_builtin_keyword(Keyword::If, &mut types).is_none());
        assert!(resolve_builtin_keyword(Keyword::Struct, &mut types).is_none());
    }

    #[test]
    fn resolve_value_ty_scalar_and_is_opaque() {
        let mut types = TypeArena::new();
        let f = types.intern_value_ty(ValueTy::Scalar(ScalarTy::F32));
        let v = types.intern_value_ty(ValueTy::Vec(ScalarTy::U32, VecSize::Three));
        let m = types.intern_value_ty(ValueTy::Mat(ScalarTy::F64, VecSize::Four, VecSize::Two));
        assert_eq!(types.get(f).scalar(), Some(ScalarTy::F32));
        assert_eq!(types.get(v).scalar(), Some(ScalarTy::U32));
        assert_eq!(types.get(m).scalar(), Some(ScalarTy::F64));
        assert!(!types.is_opaque(f, types.len()));
        assert!(!types.is_opaque(m, types.len()));

        let smp = resolve_builtin_keyword(Keyword::Sampler2D, &mut types).unwrap();
        let smp_arr = types.intern(Type::Array {
            elem: smp,
            size: ArraySize::Constant(4),
            stride: None,
        });
        assert!(types.is_opaque(smp, types.len()));
        assert!(types.is_opaque(smp_arr, types.len()));
        assert_eq!(types.get(smp).scalar(), None);
    }

    #[test]
    fn multidimensional_array_dimension_order_matches_glsl() {
        let mut unit = empty_unit();
        let d3 = dim_const(&mut unit, 3, 1);
        let d2 = dim_const(&mut unit, 2, 2);
        let spec_both = unit.type_specs.alloc(TypeSpec {
            kind: TypeSpecKind::Builtin(Keyword::Vec4),
            dims: vec![d3, d2],
            span: Span::new(0, 10),
        });
        let spec_inner = unit.type_specs.alloc(TypeSpec {
            kind: TypeSpecKind::Builtin(Keyword::Vec4),
            dims: vec![d2],
            span: Span::new(0, 10),
        });
        let spec_plain = unit.type_specs.alloc(TypeSpec {
            kind: TypeSpecKind::Builtin(Keyword::Vec4),
            dims: Vec::new(),
            span: Span::new(0, 10),
        });

        let mut types = TypeArena::new();
        let mut symbols = SymbolArena::default();
        let scope = symbols.scopes.alloc(Scope::default());
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);
        let mut anon = 0u32;

        let t1 = resolve_type_spec(
            spec_both,
            &[],
            &unit,
            &mut types,
            &symbols,
            scope,
            &mut eval_lit(&unit),
            &mut anon,
            &limits,
            None,
            StageKind::Fragment,
            &mut diags,
        )
        .unwrap();
        let t2 = resolve_type_spec(
            spec_inner,
            &[d3],
            &unit,
            &mut types,
            &symbols,
            scope,
            &mut eval_lit(&unit),
            &mut anon,
            &limits,
            None,
            StageKind::Fragment,
            &mut diags,
        )
        .unwrap();
        let t3 = resolve_type_spec(
            spec_plain,
            &[d3, d2],
            &unit,
            &mut types,
            &symbols,
            scope,
            &mut eval_lit(&unit),
            &mut anon,
            &limits,
            None,
            StageKind::Fragment,
            &mut diags,
        )
        .unwrap();
        assert_eq!(t1, t2);
        assert_eq!(t2, t3);
        assert!(!diags.has_errors());
        match types.get(t1) {
            Type::Array {
                elem,
                size: ArraySize::Constant(3),
                stride: None,
            } => match types.get(*elem) {
                Type::Array {
                    size: ArraySize::Constant(2),
                    stride: None,
                    ..
                } => {}
                other => panic!("unexpected inner type: {other:?}"),
            },
            other => panic!("unexpected outer type: {other:?}"),
        }

        let unsized_dim = ArrayDim {
            size: None,
            span: Span::new(5, 7),
        };
        let valid_outer_unsized = resolve_type_spec(
            spec_plain,
            &[unsized_dim, d2],
            &unit,
            &mut types,
            &symbols,
            scope,
            &mut eval_lit(&unit),
            &mut anon,
            &limits,
            None,
            StageKind::Geometry,
            &mut diags,
        );
        assert!(valid_outer_unsized.is_some());

        let invalid_inner_unsized = resolve_type_spec(
            spec_plain,
            &[d2, unsized_dim],
            &unit,
            &mut types,
            &symbols,
            scope,
            &mut eval_lit(&unit),
            &mut anon,
            &limits,
            None,
            StageKind::Fragment,
            &mut diags,
        );
        assert!(invalid_inner_unsized.is_none());
        assert_eq!(diags.as_slice()[0].code, DiagCode::InvalidArraySize);
    }

    #[test]
    fn self_referential_struct_and_depth_limit_and_diamond_dag() {
        let mut unit = empty_unit();
        let self_ref_field = unit.type_specs.alloc(TypeSpec {
            kind: TypeSpecKind::Named("Node".into()),
            dims: Vec::new(),
            span: Span::new(10, 14),
        });
        let self_ref_struct = unit.type_specs.alloc(TypeSpec {
            kind: TypeSpecKind::Struct(StructSpec {
                name: Some("Node".into()),
                fields: vec![StructField {
                    qualifiers: TypeQualifiers::default(),
                    ty: self_ref_field,
                    declarators: vec![FieldDeclarator {
                        name: "next".into(),
                        dims: Vec::new(),
                        span: Span::new(15, 19),
                    }],
                    span: Span::new(10, 20),
                }],
                span: Span::new(0, 22),
            }),
            dims: Vec::new(),
            span: Span::new(0, 22),
        });

        let mut types = TypeArena::new();
        let mut symbols = SymbolArena::default();
        let scope = symbols.scopes.alloc(Scope::default());
        let limits = Limits::default();
        let mut diags = DiagnosticBag::new(64);
        let mut anon = 0u32;

        let res = resolve_type_spec(
            self_ref_struct,
            &[],
            &unit,
            &mut types,
            &symbols,
            scope,
            &mut eval_lit(&unit),
            &mut anon,
            &limits,
            None,
            StageKind::Fragment,
            &mut diags,
        );
        assert!(res.is_none());
        assert_eq!(diags.as_slice()[0].code, DiagCode::UndeclaredIdentifier);

        // Diamond DAG of depth 30 must compute linearly without exponential blowup.
        let mut cur = types.intern(Type::Scalar(ScalarTy::F32));
        for i in 0..30 {
            let f0 = StructFieldTy::plain("a", cur);
            let f1 = StructFieldTy::plain("b", cur);
            cur = types.intern(Type::Struct(StructDef {
                name: Some(format!("D{i}")),
                fields: vec![f0, f1],
                layout: None,
                size: 0,
                align: 4,
                is_interface_block: false,
            }));
        }
        assert_eq!(type_depth(cur, &types), 30);

        let tight_limits = Limits {
            max_type_depth: 3,
            ..Limits::default()
        };
        let d2 = dim_const(&mut unit, 2, 1);
        let float_spec = unit.type_specs.alloc(TypeSpec {
            kind: TypeSpecKind::Builtin(Keyword::Float),
            dims: Vec::new(),
            span: Span::new(0, 5),
        });
        let mut depth_diags = DiagnosticBag::new(64);
        let too_deep = resolve_type_spec(
            float_spec,
            &[d2, d2, d2, d2],
            &unit,
            &mut types,
            &symbols,
            scope,
            &mut eval_lit(&unit),
            &mut anon,
            &tight_limits,
            None,
            StageKind::Fragment,
            &mut depth_diags,
        );
        assert!(too_deep.is_none());
        assert_eq!(depth_diags.as_slice()[0].code, DiagCode::TypeDepthExceeded);
    }

    #[test]
    fn resolve_type_spec_checks_max_type_size_on_arrays_and_structs() {
        let mut unit = empty_unit();
        let float_spec = unit.type_specs.alloc(TypeSpec {
            kind: TypeSpecKind::Builtin(Keyword::Float),
            dims: Vec::new(),
            span: Span::new(0, 5),
        });
        let vec4_spec = unit.type_specs.alloc(TypeSpec {
            kind: TypeSpecKind::Builtin(Keyword::Vec4),
            dims: Vec::new(),
            span: Span::new(0, 4),
        });
        let d_fit = dim_const(&mut unit, 0x1fff_ffff, 1);
        let d_over = dim_const(&mut unit, 0x7fff_ffff, 2);
        let d_align_over = dim_const(&mut unit, 0x1fff_fffa, 3);

        let struct_align_over = unit.type_specs.alloc(TypeSpec {
            kind: TypeSpecKind::Struct(StructSpec {
                name: Some("S".into()),
                fields: vec![
                    StructField {
                        qualifiers: TypeQualifiers::default(),
                        ty: vec4_spec,
                        declarators: vec![FieldDeclarator {
                            name: "v".into(),
                            dims: Vec::new(),
                            span: Span::new(10, 11),
                        }],
                        span: Span::new(5, 12),
                    },
                    StructField {
                        qualifiers: TypeQualifiers::default(),
                        ty: float_spec,
                        declarators: vec![FieldDeclarator {
                            name: "a".into(),
                            dims: vec![d_align_over],
                            span: Span::new(20, 30),
                        }],
                        span: Span::new(15, 31),
                    },
                ],
                span: Span::new(0, 35),
            }),
            dims: Vec::new(),
            span: Span::new(0, 35),
        });

        let mut types = TypeArena::new();
        let mut symbols = SymbolArena::default();
        let scope = symbols.scopes.alloc(Scope::default());
        let limits = Limits::default();
        let mut anon = 0u32;

        let mut diags = DiagnosticBag::new(64);
        assert!(
            resolve_type_spec(
                float_spec,
                &[d_fit],
                &unit,
                &mut types,
                &symbols,
                scope,
                &mut eval_lit(&unit),
                &mut anon,
                &limits,
                None,
                StageKind::Fragment,
                &mut diags,
            )
            .is_some()
        );
        assert!(!diags.has_errors());

        let mut diags = DiagnosticBag::new(64);
        assert!(
            resolve_type_spec(
                float_spec,
                &[d_over],
                &unit,
                &mut types,
                &symbols,
                scope,
                &mut eval_lit(&unit),
                &mut anon,
                &limits,
                None,
                StageKind::Fragment,
                &mut diags,
            )
            .is_none()
        );
        assert_eq!(diags.as_slice()[0].code, DiagCode::TypeTooLarge);

        // vec4 (16) + float[0x1ffffffa] (0x7fffffe8) = 0x7ffffff8; rounded to 16 = 0x80000000 > i32::MAX.
        let mut diags = DiagnosticBag::new(64);
        assert!(
            resolve_type_spec(
                struct_align_over,
                &[],
                &unit,
                &mut types,
                &symbols,
                scope,
                &mut eval_lit(&unit),
                &mut anon,
                &limits,
                None,
                StageKind::Fragment,
                &mut diags,
            )
            .is_none()
        );
        assert_eq!(diags.as_slice()[0].code, DiagCode::TypeTooLarge);
        assert_eq!(diags.as_slice()[0].span, Some(Span::new(20, 30)));
    }

    #[test]
    fn resolve_struct_rejects_invalid_member_qualifiers() {
        use crate::ast::{LayoutItem, MemoryQual, StorageQual};

        let mut unit = empty_unit();
        let float_spec = unit.type_specs.alloc(TypeSpec {
            kind: TypeSpecKind::Builtin(Keyword::Float),
            dims: Vec::new(),
            span: Span::new(0, 5),
        });
        let val_expr = int_expr(&mut unit, 16);

        let make_struct = |unit: &mut TranslationUnit, qualifiers: TypeQualifiers| {
            unit.type_specs.alloc(TypeSpec {
                kind: TypeSpecKind::Struct(StructSpec {
                    name: Some("Bad".into()),
                    fields: vec![StructField {
                        qualifiers,
                        ty: float_spec,
                        declarators: vec![FieldDeclarator {
                            name: "x".into(),
                            dims: Vec::new(),
                            span: Span::new(20, 21),
                        }],
                        span: Span::new(10, 22),
                    }],
                    span: Span::new(0, 24),
                }),
                dims: Vec::new(),
                span: Span::new(0, 24),
            })
        };

        let cases = [
            (
                TypeQualifiers {
                    storage: Some(StorageQual::Uniform),
                    span: Span::new(10, 17),
                    ..TypeQualifiers::default()
                },
                Span::new(10, 17),
            ),
            (
                TypeQualifiers {
                    memory: MemoryQual {
                        coherent: true,
                        ..MemoryQual::default()
                    },
                    span: Span::new(11, 19),
                    ..TypeQualifiers::default()
                },
                Span::new(11, 19),
            ),
            (
                TypeQualifiers {
                    layout: vec![LayoutItem {
                        name: "offset".into(),
                        value: Some(val_expr),
                        span: Span::new(12, 23),
                    }],
                    span: Span::new(10, 24),
                    ..TypeQualifiers::default()
                },
                Span::new(12, 23),
            ),
            (
                TypeQualifiers {
                    layout: vec![LayoutItem {
                        name: "row_major".into(),
                        value: Some(val_expr),
                        span: Span::new(13, 27),
                    }],
                    span: Span::new(10, 28),
                    ..TypeQualifiers::default()
                },
                Span::new(13, 27),
            ),
        ];

        let mut types = TypeArena::new();
        let mut symbols = SymbolArena::default();
        let scope = symbols.scopes.alloc(Scope::default());
        let limits = Limits::default();
        let mut anon = 0u32;

        for (qual, expected_span) in cases {
            let spec = make_struct(&mut unit, qual);
            let mut diags = DiagnosticBag::new(64);
            let res = resolve_type_spec(
                spec,
                &[],
                &unit,
                &mut types,
                &symbols,
                scope,
                &mut eval_lit(&unit),
                &mut anon,
                &limits,
                None,
                StageKind::Fragment,
                &mut diags,
            );
            assert!(res.is_none());
            assert_eq!(diags.as_slice().len(), 1);
            assert_eq!(diags.as_slice()[0].code, DiagCode::InvalidLayoutQualifier);
            assert_eq!(diags.as_slice()[0].span, Some(expected_span));
        }
    }

    #[test]
    fn public_apply_array_dims_enforces_unsized_void_and_existing_types() {
        let mut unit = empty_unit();
        let d4 = dim_const(&mut unit, 4, 1);
        let d_huge = dim_const(&mut unit, 0x7fff_ffff, 40);
        let unsized_dim = ArrayDim {
            size: None,
            span: Span::new(5, 7),
        };
        let decl_span = Span::new(10, 20);
        let mut types = TypeArena::new();
        let f32_ty = types.scalar(ScalarTy::F32);
        let void_ty = types.intern(Type::Void);
        let blk_ty = types.intern(Type::Struct(StructDef {
            name: Some("Block".into()),
            fields: vec![StructFieldTy::plain("x", f32_ty)],
            layout: Some(LayoutRule::Std430),
            size: 4,
            align: 4,
            is_interface_block: true,
        }));
        let limits = Limits::default();

        // Attaching instance dimensions to an already-interned interface block.
        let mut diags = DiagnosticBag::new(64);
        let blk_arr = apply_array_dims(
            blk_ty,
            &[d4],
            false,
            decl_span,
            &mut types,
            &mut eval_lit(&unit),
            &limits,
            None,
            StageKind::Geometry,
            &mut diags,
        )
        .unwrap();
        assert!(!diags.has_errors());
        assert_eq!(
            types.get(blk_arr),
            &Type::Array {
                elem: blk_ty,
                size: ArraySize::Constant(4),
                stride: None,
            }
        );

        // Disallowing unsized outer dimension emits InvalidArraySize at dim.span.
        let mut diags = DiagnosticBag::new(64);
        let rejected = apply_array_dims(
            f32_ty,
            &[unsized_dim],
            false,
            decl_span,
            &mut types,
            &mut eval_lit(&unit),
            &limits,
            None,
            StageKind::Fragment,
            &mut diags,
        );
        assert!(rejected.is_none());
        assert_eq!(diags.as_slice()[0].code, DiagCode::InvalidArraySize);
        assert_eq!(diags.as_slice()[0].span, Some(unsized_dim.span));

        // Allowing unsized outer dimension succeeds.
        let mut diags = DiagnosticBag::new(64);
        let allowed = apply_array_dims(
            f32_ty,
            &[unsized_dim],
            true,
            decl_span,
            &mut types,
            &mut eval_lit(&unit),
            &limits,
            None,
            StageKind::Compute,
            &mut diags,
        )
        .unwrap();
        assert!(!diags.has_errors());
        assert_eq!(
            types.get(allowed),
            &Type::Array {
                elem: f32_ty,
                size: ArraySize::Runtime,
                stride: None,
            }
        );

        // Void element type is rejected with TypeMismatch.
        let mut diags = DiagnosticBag::new(64);
        let void_arr = apply_array_dims(
            void_ty,
            &[d4],
            false,
            decl_span,
            &mut types,
            &mut eval_lit(&unit),
            &limits,
            None,
            StageKind::Fragment,
            &mut diags,
        );
        assert!(void_arr.is_none());
        assert_eq!(diags.as_slice()[0].code, DiagCode::TypeMismatch);

        // Oversized array attributes TypeTooLarge to layout_span, not dim.span.
        let mut diags = DiagnosticBag::new(64);
        let huge_arr = apply_array_dims(
            blk_ty,
            &[d_huge],
            false,
            decl_span,
            &mut types,
            &mut eval_lit(&unit),
            &limits,
            None,
            StageKind::Fragment,
            &mut diags,
        );
        assert!(huge_arr.is_none());
        assert_eq!(diags.as_slice()[0].code, DiagCode::TypeTooLarge);
        assert_eq!(diags.as_slice()[0].span, Some(decl_span));
    }
}
