use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::arena::{Arena, Idx};
use crate::env::ValueTy;

pub type TypeId = Idx<Type>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ScalarTy {
    Bool,
    I32,
    U32,
    F32,
    F64,
}

impl ScalarTy {
    #[inline]
    pub const fn is_integer(self) -> bool {
        matches!(self, Self::I32 | Self::U32)
    }

    #[inline]
    pub const fn is_float(self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }

    #[inline]
    pub const fn byte_size(self) -> u32 {
        match self {
            Self::Bool | Self::I32 | Self::U32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum VecSize {
    Two = 2,
    Three = 3,
    Four = 4,
}

impl VecSize {
    #[inline]
    pub const fn count(self) -> u32 {
        self as u32
    }

    #[inline]
    pub const fn from_count(n: u32) -> Option<Self> {
        match n {
            2 => Some(Self::Two),
            3 => Some(Self::Three),
            4 => Some(Self::Four),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ImageDim {
    D1,
    D2,
    D3,
    Cube,
    Rect,
    Buffer,
}

impl ImageDim {
    // WARN(spec-reading): Cube sampling coordinates have 3 components (3D direction vector), GLSL 4.60 §8.9.2
    #[inline]
    pub const fn coord_components(self) -> u32 {
        match self {
            Self::D1 | Self::Buffer => 1,
            Self::D2 | Self::Rect => 2,
            Self::D3 | Self::Cube => 3,
        }
    }

    // WARN(spec-reading): Cube textureSize/imageSize returns 2 face components (ivec2), GLSL 4.60 §8.9.1 & §8.12
    #[inline]
    pub const fn size_components(self) -> u32 {
        match self {
            Self::D1 | Self::Buffer => 1,
            Self::D2 | Self::Cube | Self::Rect => 2,
            Self::D3 => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SampledKind {
    Float,
    Sint,
    Uint,
}

impl SampledKind {
    #[inline]
    pub const fn scalar(self) -> ScalarTy {
        match self {
            Self::Float => ScalarTy::F32,
            Self::Sint => ScalarTy::I32,
            Self::Uint => ScalarTy::U32,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ImageFormat {
    #[default]
    Unspecified,
    Rgba32f,
    Rgba16f,
    Rg32f,
    Rg16f,
    R11fG11fB10f,
    R32f,
    R16f,
    Rgba16,
    Rgb10A2,
    Rgba8,
    Rg16,
    Rg8,
    R16,
    R8,
    Rgba16Snorm,
    Rgba8Snorm,
    Rg16Snorm,
    Rg8Snorm,
    R16Snorm,
    R8Snorm,
    Rgba32i,
    Rgba16i,
    Rgba8i,
    Rg32i,
    Rg16i,
    Rg8i,
    R32i,
    R16i,
    R8i,
    Rgba32ui,
    Rgba16ui,
    Rgb10A2ui,
    Rgba8ui,
    Rg32ui,
    Rg16ui,
    Rg8ui,
    R32ui,
    R16ui,
    R8ui,
}

impl ImageFormat {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "rgba32f" => Self::Rgba32f,
            "rgba16f" => Self::Rgba16f,
            "rg32f" => Self::Rg32f,
            "rg16f" => Self::Rg16f,
            "r11f_g11f_b10f" => Self::R11fG11fB10f,
            "r32f" => Self::R32f,
            "r16f" => Self::R16f,
            "rgba16" => Self::Rgba16,
            "rgb10_a2" => Self::Rgb10A2,
            "rgba8" => Self::Rgba8,
            "rg16" => Self::Rg16,
            "rg8" => Self::Rg8,
            "r16" => Self::R16,
            "r8" => Self::R8,
            "rgba16_snorm" => Self::Rgba16Snorm,
            "rgba8_snorm" => Self::Rgba8Snorm,
            "rg16_snorm" => Self::Rg16Snorm,
            "rg8_snorm" => Self::Rg8Snorm,
            "r16_snorm" => Self::R16Snorm,
            "r8_snorm" => Self::R8Snorm,
            "rgba32i" => Self::Rgba32i,
            "rgba16i" => Self::Rgba16i,
            "rgba8i" => Self::Rgba8i,
            "rg32i" => Self::Rg32i,
            "rg16i" => Self::Rg16i,
            "rg8i" => Self::Rg8i,
            "r32i" => Self::R32i,
            "r16i" => Self::R16i,
            "r8i" => Self::R8i,
            "rgba32ui" => Self::Rgba32ui,
            "rgba16ui" => Self::Rgba16ui,
            "rgb10_a2ui" => Self::Rgb10A2ui,
            "rgba8ui" => Self::Rgba8ui,
            "rg32ui" => Self::Rg32ui,
            "rg16ui" => Self::Rg16ui,
            "rg8ui" => Self::Rg8ui,
            "r32ui" => Self::R32ui,
            "r16ui" => Self::R16ui,
            "r8ui" => Self::R8ui,
            _ => return None,
        })
    }

    pub const fn glsl_name(self) -> &'static str {
        match self {
            Self::Unspecified => "",
            Self::Rgba32f => "rgba32f",
            Self::Rgba16f => "rgba16f",
            Self::Rg32f => "rg32f",
            Self::Rg16f => "rg16f",
            Self::R11fG11fB10f => "r11f_g11f_b10f",
            Self::R32f => "r32f",
            Self::R16f => "r16f",
            Self::Rgba16 => "rgba16",
            Self::Rgb10A2 => "rgb10_a2",
            Self::Rgba8 => "rgba8",
            Self::Rg16 => "rg16",
            Self::Rg8 => "rg8",
            Self::R16 => "r16",
            Self::R8 => "r8",
            Self::Rgba16Snorm => "rgba16_snorm",
            Self::Rgba8Snorm => "rgba8_snorm",
            Self::Rg16Snorm => "rg16_snorm",
            Self::Rg8Snorm => "rg8_snorm",
            Self::R16Snorm => "r16_snorm",
            Self::R8Snorm => "r8_snorm",
            Self::Rgba32i => "rgba32i",
            Self::Rgba16i => "rgba16i",
            Self::Rgba8i => "rgba8i",
            Self::Rg32i => "rg32i",
            Self::Rg16i => "rg16i",
            Self::Rg8i => "rg8i",
            Self::R32i => "r32i",
            Self::R16i => "r16i",
            Self::R8i => "r8i",
            Self::Rgba32ui => "rgba32ui",
            Self::Rgba16ui => "rgba16ui",
            Self::Rgb10A2ui => "rgb10_a2ui",
            Self::Rgba8ui => "rgba8ui",
            Self::Rg32ui => "rg32ui",
            Self::Rg16ui => "rg16ui",
            Self::Rg8ui => "rg8ui",
            Self::R32ui => "r32ui",
            Self::R16ui => "r16ui",
            Self::R8ui => "r8ui",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct StorageAccess {
    pub load: bool,
    pub store: bool,
    pub atomic: bool,
}

impl StorageAccess {
    pub const READ_ONLY: Self = Self {
        load: true,
        store: false,
        atomic: false,
    };
    pub const WRITE_ONLY: Self = Self {
        load: false,
        store: true,
        atomic: false,
    };
    pub const READ_WRITE: Self = Self {
        load: true,
        store: true,
        atomic: false,
    };
    pub const ATOMIC: Self = Self {
        load: true,
        store: true,
        atomic: true,
    };
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LayoutRule {
    #[default]
    Std140,
    Std430,
    Shared,
    Packed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Interpolation {
    Perspective,
    Linear,
    Flat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sampling {
    Center,
    Centroid,
    Sample,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArraySize {
    Constant(u32),
    Runtime,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StructFieldTy {
    pub name: String,
    pub ty: TypeId,
    pub offset: Option<u32>,
    pub matrix_stride: Option<u32>,
    pub row_major: bool,
    pub interp: Option<Interpolation>,
    pub sampling: Option<Sampling>,
    pub location: Option<u32>,
    pub component: Option<u32>,
    pub is_atomic: bool,
}

impl StructFieldTy {
    pub(crate) fn plain(name: impl Into<String>, ty: TypeId) -> Self {
        Self {
            name: name.into(),
            ty,
            offset: None,
            matrix_stride: None,
            row_major: false,
            interp: None,
            sampling: None,
            location: None,
            component: None,
            is_atomic: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StructDef {
    pub name: Option<String>,
    pub fields: Vec<StructFieldTy>,
    pub layout: Option<LayoutRule>,
    pub size: u32,
    pub align: u32,
    pub is_interface_block: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Type {
    Void,
    Scalar(ScalarTy),
    Vector {
        scalar: ScalarTy,
        size: VecSize,
    },
    Matrix {
        scalar: ScalarTy,
        cols: VecSize,
        rows: VecSize,
    },
    Array {
        elem: TypeId,
        size: ArraySize,
        stride: Option<u32>,
    },
    Struct(StructDef),
    CombinedSampler {
        dim: ImageDim,
        arrayed: bool,
        multisampled: bool,
        shadow: bool,
        kind: SampledKind,
    },
    Texture {
        dim: ImageDim,
        arrayed: bool,
        multisampled: bool,
        depth: bool,
        kind: SampledKind,
    },
    SamplerObject {
        comparison: bool,
    },
    Image {
        dim: ImageDim,
        arrayed: bool,
        multisampled: bool,
        kind: SampledKind,
        format: ImageFormat,
        access: StorageAccess,
    },
    Atomic(ScalarTy),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TypeArena {
    arena: Arena<Type>,
}

impl TypeArena {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn intern(&mut self, ty: Type) -> TypeId {
        if let Some((id, _)) = self.arena.iter().find(|(_, existing)| **existing == ty) {
            return id;
        }
        self.arena.alloc(ty)
    }

    #[inline]
    pub fn get(&self, id: TypeId) -> &Type {
        self.arena.get(id)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.arena.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.arena.is_empty()
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = (TypeId, &Type)> {
        self.arena.iter()
    }

    pub(crate) fn void(&mut self) -> TypeId {
        self.intern(Type::Void)
    }

    pub(crate) fn scalar(&mut self, s: ScalarTy) -> TypeId {
        self.intern(Type::Scalar(s))
    }

    pub(crate) fn vec(&mut self, s: ScalarTy, size: VecSize) -> TypeId {
        self.intern(Type::Vector { scalar: s, size })
    }

    pub(crate) fn mat(&mut self, s: ScalarTy, cols: VecSize, rows: VecSize) -> TypeId {
        self.intern(Type::Matrix {
            scalar: s,
            cols,
            rows,
        })
    }

    pub(crate) fn array(&mut self, elem: TypeId, size: ArraySize) -> TypeId {
        self.intern(Type::Array {
            elem,
            size,
            stride: None,
        })
    }

    pub(crate) fn intern_value_ty(&mut self, v: ValueTy) -> TypeId {
        match v {
            ValueTy::Scalar(s) => self.scalar(s),
            ValueTy::Vec(s, size) => self.vec(s, size),
            ValueTy::Mat(s, cols, rows) => self.mat(s, cols, rows),
        }
    }

    pub(crate) fn contains_scalar(&self, ty: TypeId, target: ScalarTy, max_depth: usize) -> bool {
        let mut pending = VecDeque::from([(ty, max_depth)]);
        let mut visited = BTreeSet::new();
        while let Some((ty, remaining)) = pending.pop_front() {
            if !visited.insert(ty) {
                continue;
            }
            match self.get(ty) {
                Type::Scalar(scalar) | Type::Vector { scalar, .. } if *scalar == target => {
                    return true;
                }
                Type::Matrix { scalar, .. } if *scalar == target && target != ScalarTy::Bool => {
                    return true;
                }
                Type::Array { elem, .. } if remaining > 0 => {
                    pending.push_back((*elem, remaining - 1));
                }
                Type::Struct(def) if remaining > 0 => {
                    pending.extend(def.fields.iter().map(|field| (field.ty, remaining - 1)));
                }
                Type::Void
                | Type::Scalar(_)
                | Type::Vector { .. }
                | Type::Matrix { .. }
                | Type::Array { .. }
                | Type::Struct(_)
                | Type::CombinedSampler { .. }
                | Type::Texture { .. }
                | Type::SamplerObject { .. }
                | Type::Image { .. }
                | Type::Atomic(_) => {}
            }
        }
        false
    }

    // WARN(spec-reading): Void is non-opaque, atomics are opaque, and structs/arrays recurse into elements, GLSL 4.60 §4.1.7
    pub(crate) fn is_opaque(&self, ty: TypeId, max_depth: usize) -> bool {
        let mut visited: BTreeSet<TypeId> = BTreeSet::new();
        let mut stack = vec![(ty, 0usize)];
        while let Some((cur, depth)) = stack.pop() {
            if depth > max_depth || cur.index() >= self.len() || !visited.insert(cur) {
                continue;
            }
            match self.get(cur) {
                Type::CombinedSampler { .. }
                | Type::Texture { .. }
                | Type::SamplerObject { .. }
                | Type::Image { .. }
                | Type::Atomic(_) => return true,
                Type::Array { elem, .. } => stack.push((*elem, depth + 1)),
                Type::Struct(def) => {
                    for field in &def.fields {
                        stack.push((field.ty, depth + 1));
                    }
                }
                Type::Void | Type::Scalar(_) | Type::Vector { .. } | Type::Matrix { .. } => {}
            }
        }
        false
    }

    // WARN(spec-reading): import_from returns Err(()) on depth or bounds overflow instead of substituting Type::Void, no rule found
    pub(crate) fn import_from(
        &mut self,
        src: &TypeArena,
        ty: TypeId,
        cache: &mut BTreeMap<TypeId, TypeId>,
        max_depth: usize,
    ) -> Result<TypeId, ()> {
        self.import_from_inner(src, ty, cache, 0, max_depth)
    }

    fn import_from_inner(
        &mut self,
        src: &TypeArena,
        ty: TypeId,
        cache: &mut BTreeMap<TypeId, TypeId>,
        depth: usize,
        max_depth: usize,
    ) -> Result<TypeId, ()> {
        if let Some(&mapped) = cache.get(&ty) {
            return Ok(mapped);
        }
        if depth > max_depth || ty.index() >= src.len() {
            return Err(());
        }
        let copied = match src.get(ty).clone() {
            Type::Array { elem, size, stride } => {
                let new_elem = self.import_from_inner(src, elem, cache, depth + 1, max_depth)?;
                Type::Array {
                    elem: new_elem,
                    size,
                    stride,
                }
            }
            Type::Struct(mut def) => {
                for field in &mut def.fields {
                    field.ty =
                        self.import_from_inner(src, field.ty, cache, depth + 1, max_depth)?;
                }
                Type::Struct(def)
            }
            other => other,
        };
        let mapped = self.intern(copied);
        cache.insert(ty, mapped);
        Ok(mapped)
    }

    pub(crate) fn types_equal_with(
        a_arena: &TypeArena,
        a: TypeId,
        b_arena: &TypeArena,
        b: TypeId,
        opts: TypeEqOpts,
        max_depth: usize,
    ) -> bool {
        types_equal_inner(a_arena, a, b_arena, b, opts, 0, max_depth)
    }
}

impl Type {
    #[inline]
    pub const fn scalar(&self) -> Option<ScalarTy> {
        match *self {
            Self::Scalar(s) | Self::Atomic(s) => Some(s),
            Self::Vector { scalar, .. } | Self::Matrix { scalar, .. } => Some(scalar),
            _ => None,
        }
    }

    #[inline]
    pub const fn is_scalar(&self) -> bool {
        matches!(self, Self::Scalar(_))
    }

    #[inline]
    pub const fn vec_size(&self) -> Option<VecSize> {
        match *self {
            Self::Vector { size, .. } => Some(size),
            _ => None,
        }
    }

    #[inline]
    pub const fn component_count(&self) -> Option<u32> {
        match *self {
            Self::Scalar(_) => Some(1),
            Self::Vector { size, .. } => Some(size.count()),
            Self::Matrix { cols, rows, .. } => Some(cols.count() * rows.count()),
            _ => None,
        }
    }

    #[inline]
    pub const fn matrix_dims(&self) -> Option<(ScalarTy, VecSize, VecSize)> {
        match *self {
            Self::Matrix { scalar, cols, rows } => Some((scalar, cols, rows)),
            _ => None,
        }
    }

    #[inline]
    pub const fn elem_ty(&self) -> Option<TypeId> {
        match *self {
            Self::Array { elem, .. } => Some(elem),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StructNameMatch {
    Ignore,
    NominalCrossStage,
    NominalStrict,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TypeEqOpts {
    pub struct_names: StructNameMatch,
    pub compare_field_names: bool,
    pub compare_image_format_access: bool,
    pub allow_interface_blocks: bool,
    pub check_interface_block_layout: bool,
    pub allow_non_varying_types: bool,
}

impl TypeEqOpts {
    // WARN(spec-reading): EXACT_SAME_STAGE requires nominal struct names, rejects interface blocks, and ignores image format/access, GLSL 4.60 §4.1.8 & §6.1
    pub(crate) const EXACT_SAME_STAGE: Self = Self {
        struct_names: StructNameMatch::NominalStrict,
        compare_field_names: true,
        compare_image_format_access: false,
        allow_interface_blocks: false,
        check_interface_block_layout: false,
        allow_non_varying_types: true,
    };

    // WARN(spec-reading): CROSS_STAGE_LINK matches $anon_* structs structurally, checks named structs nominally, and checks interface block offset/row_major, GLSL 4.60 §4.3.9 & §4.4.5
    pub(crate) const CROSS_STAGE_LINK: Self = Self {
        struct_names: StructNameMatch::NominalCrossStage,
        compare_field_names: true,
        compare_image_format_access: false,
        allow_interface_blocks: true,
        check_interface_block_layout: true,
        allow_non_varying_types: true,
    };

    // WARN(spec-reading): STRUCTURAL ignores struct names and layout qualifiers while comparing field names and image format/access, no rule found
    pub(crate) const STRUCTURAL: Self = Self {
        struct_names: StructNameMatch::Ignore,
        compare_field_names: true,
        compare_image_format_access: true,
        allow_interface_blocks: true,
        check_interface_block_layout: false,
        allow_non_varying_types: true,
    };

    // WARN(spec-reading): VARYING_COMPATIBLE ignores struct and field names and rejects void, opaque, and atomic types, GLSL 4.60 §4.3.4 & §4.3.6
    pub(crate) const VARYING_COMPATIBLE: Self = Self {
        struct_names: StructNameMatch::Ignore,
        compare_field_names: false,
        compare_image_format_access: false,
        allow_interface_blocks: true,
        check_interface_block_layout: false,
        allow_non_varying_types: false,
    };
}

fn type_contains_matrix(arena: &TypeArena, ty: TypeId, depth: usize, max_depth: usize) -> bool {
    if depth >= max_depth || ty.index() >= arena.len() {
        return false;
    }
    match arena.get(ty) {
        Type::Matrix { .. } => true,
        Type::Array { elem, .. } => type_contains_matrix(arena, *elem, depth + 1, max_depth),
        Type::Struct(def) => def
            .fields
            .iter()
            .any(|f| type_contains_matrix(arena, f.ty, depth + 1, max_depth)),
        _ => false,
    }
}

fn types_equal_inner(
    a_arena: &TypeArena,
    a: TypeId,
    b_arena: &TypeArena,
    b: TypeId,
    opts: TypeEqOpts,
    depth: usize,
    max_depth: usize,
) -> bool {
    if depth >= max_depth || a.index() >= a_arena.len() || b.index() >= b_arena.len() {
        return false;
    }
    if std::ptr::eq(a_arena, b_arena) && a == b && opts.allow_non_varying_types {
        return true;
    }
    match (a_arena.get(a), b_arena.get(b)) {
        (Type::Scalar(sa), Type::Scalar(sb)) => sa == sb,
        (
            Type::Vector {
                scalar: sa,
                size: na,
            },
            Type::Vector {
                scalar: sb,
                size: nb,
            },
        ) => sa == sb && na == nb,
        (
            Type::Matrix {
                scalar: sa,
                cols: ca,
                rows: ra,
            },
            Type::Matrix {
                scalar: sb,
                cols: cb,
                rows: rb,
            },
        ) => sa == sb && ca == cb && ra == rb,
        (
            Type::Array {
                elem: ea, size: sa, ..
            },
            Type::Array {
                elem: eb, size: sb, ..
            },
        ) => sa == sb && types_equal_inner(a_arena, *ea, b_arena, *eb, opts, depth + 1, max_depth),
        (Type::Struct(sa), Type::Struct(sb)) => {
            if !opts.allow_interface_blocks && (sa.is_interface_block || sb.is_interface_block) {
                return false;
            }
            if opts.check_interface_block_layout && sa.is_interface_block != sb.is_interface_block {
                return false;
            }
            match opts.struct_names {
                StructNameMatch::Ignore => {}
                StructNameMatch::NominalCrossStage => {
                    if let (Some(n1), Some(n2)) = (sa.name.as_deref(), sb.name.as_deref())
                        && !n1.starts_with("$anon_")
                        && !n2.starts_with("$anon_")
                        && n1 != n2
                    {
                        return false;
                    }
                }
                StructNameMatch::NominalStrict => {
                    if sa.name.is_none() || sa.name != sb.name {
                        return false;
                    }
                }
            }
            if sa.fields.len() != sb.fields.len() {
                return false;
            }
            sa.fields.iter().zip(&sb.fields).all(|(fa, fb)| {
                if opts.compare_field_names && fa.name != fb.name {
                    return false;
                }
                if !types_equal_inner(a_arena, fa.ty, b_arena, fb.ty, opts, depth + 1, max_depth) {
                    return false;
                }
                if opts.check_interface_block_layout && sa.is_interface_block {
                    if matches!((fa.offset, fb.offset), (Some(o1), Some(o2)) if o1 != o2) {
                        return false;
                    }
                    if fa.row_major != fb.row_major
                        && type_contains_matrix(a_arena, fa.ty, depth + 1, max_depth)
                    {
                        return false;
                    }
                }
                true
            })
        }
        (Type::Void, Type::Void) => opts.allow_non_varying_types,
        (Type::Atomic(sa), Type::Atomic(sb)) => opts.allow_non_varying_types && sa == sb,
        (
            Type::CombinedSampler {
                dim: da,
                arrayed: aa,
                multisampled: ma,
                shadow: sha,
                kind: ka,
            },
            Type::CombinedSampler {
                dim: db,
                arrayed: ab,
                multisampled: mb,
                shadow: shb,
                kind: kb,
            },
        ) => opts.allow_non_varying_types && (da, aa, ma, sha, ka) == (db, ab, mb, shb, kb),
        (
            Type::Texture {
                dim: da,
                arrayed: aa,
                multisampled: ma,
                depth: dpa,
                kind: ka,
            },
            Type::Texture {
                dim: db,
                arrayed: ab,
                multisampled: mb,
                depth: dpb,
                kind: kb,
            },
        ) => opts.allow_non_varying_types && (da, aa, ma, dpa, ka) == (db, ab, mb, dpb, kb),
        (Type::SamplerObject { comparison: ca }, Type::SamplerObject { comparison: cb }) => {
            opts.allow_non_varying_types && ca == cb
        }
        (
            Type::Image {
                dim: da,
                arrayed: aa,
                multisampled: ma,
                kind: ka,
                format: fa,
                access: aca,
            },
            Type::Image {
                dim: db,
                arrayed: ab,
                multisampled: mb,
                kind: kb,
                format: fb,
                access: acb,
            },
        ) => {
            opts.allow_non_varying_types
                && (da, aa, ma, ka) == (db, ab, mb, kb)
                && (!opts.compare_image_format_access || (fa, aca) == (fb, acb))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampled_kind_and_image_dim_components() {
        assert_eq!(SampledKind::Float.scalar(), ScalarTy::F32);
        assert_eq!(SampledKind::Sint.scalar(), ScalarTy::I32);
        assert_eq!(SampledKind::Uint.scalar(), ScalarTy::U32);

        assert_eq!(ImageDim::D1.coord_components(), 1);
        assert_eq!(ImageDim::Buffer.coord_components(), 1);
        assert_eq!(ImageDim::D2.coord_components(), 2);
        assert_eq!(ImageDim::Rect.coord_components(), 2);
        assert_eq!(ImageDim::D3.coord_components(), 3);
        assert_eq!(ImageDim::Cube.coord_components(), 3);

        assert_eq!(ImageDim::D1.size_components(), 1);
        assert_eq!(ImageDim::Buffer.size_components(), 1);
        assert_eq!(ImageDim::D2.size_components(), 2);
        assert_eq!(ImageDim::Rect.size_components(), 2);
        assert_eq!(ImageDim::Cube.size_components(), 2);
        assert_eq!(ImageDim::D3.size_components(), 3);
    }

    #[test]
    fn type_queries_and_intern_helpers() {
        let mut arena = TypeArena::new();
        let f32_id = arena.intern_value_ty(ValueTy::Scalar(ScalarTy::F32));
        let vec3_id = arena.intern_value_ty(ValueTy::Vec(ScalarTy::I32, VecSize::Three));
        let mat2x4_id =
            arena.intern_value_ty(ValueTy::Mat(ScalarTy::F64, VecSize::Two, VecSize::Four));
        let arr_id = arena.array(vec3_id, ArraySize::Constant(4));
        let rt_arr_id = arena.array(vec3_id, ArraySize::Runtime);
        let atomic_id = arena.intern(Type::Atomic(ScalarTy::U32));
        let void_id = arena.void();

        assert_eq!(f32_id, arena.scalar(ScalarTy::F32));
        assert_eq!(vec3_id, arena.vec(ScalarTy::I32, VecSize::Three));
        assert_eq!(
            mat2x4_id,
            arena.mat(ScalarTy::F64, VecSize::Two, VecSize::Four)
        );
        assert_eq!(void_id, arena.intern(Type::Void));
        assert_eq!(
            arr_id,
            arena.intern(Type::Array {
                elem: vec3_id,
                size: ArraySize::Constant(4),
                stride: None,
            })
        );
        assert_eq!(
            rt_arr_id,
            arena.intern(Type::Array {
                elem: vec3_id,
                size: ArraySize::Runtime,
                stride: None,
            })
        );

        assert_eq!(arena.get(f32_id).scalar(), Some(ScalarTy::F32));
        assert!(arena.get(f32_id).is_scalar());
        assert_eq!(arena.get(f32_id).vec_size(), None);
        assert_eq!(arena.get(f32_id).component_count(), Some(1));
        assert_eq!(arena.get(f32_id).matrix_dims(), None);
        assert_eq!(arena.get(f32_id).elem_ty(), None);

        assert_eq!(arena.get(vec3_id).scalar(), Some(ScalarTy::I32));
        assert!(!arena.get(vec3_id).is_scalar());
        assert_eq!(arena.get(vec3_id).vec_size(), Some(VecSize::Three));
        assert_eq!(arena.get(vec3_id).component_count(), Some(3));

        assert_eq!(arena.get(mat2x4_id).scalar(), Some(ScalarTy::F64));
        assert_eq!(arena.get(mat2x4_id).component_count(), Some(8));
        assert_eq!(
            arena.get(mat2x4_id).matrix_dims(),
            Some((ScalarTy::F64, VecSize::Two, VecSize::Four))
        );

        assert_eq!(arena.get(arr_id).elem_ty(), Some(vec3_id));
        assert_eq!(arena.get(arr_id).scalar(), None);
        assert_eq!(arena.get(atomic_id).scalar(), Some(ScalarTy::U32));
        assert_eq!(arena.get(void_id).scalar(), None);
    }

    #[test]
    fn contains_scalar_includes_the_depth_limit_and_checks_shallower_paths() {
        let mut arena = TypeArena::new();
        let boolean = arena.scalar(ScalarTy::Bool);
        let bvec = arena.vec(ScalarTy::Bool, VecSize::Two);
        let dmat = arena.mat(ScalarTy::F64, VecSize::Two, VecSize::Four);
        let doubles = arena.array(dmat, ArraySize::Runtime);
        let deeper = arena.array(doubles, ArraySize::Constant(2));
        let aggregate = arena.intern(Type::Struct(StructDef {
            name: None,
            fields: vec![
                StructFieldTy::plain("deeper", deeper),
                StructFieldTy::plain("shallower", doubles),
                StructFieldTy::plain("flags", bvec),
            ],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));

        assert!(arena.contains_scalar(boolean, ScalarTy::Bool, 0));
        assert!(arena.contains_scalar(dmat, ScalarTy::F64, 0));
        assert!(!arena.contains_scalar(aggregate, ScalarTy::Bool, 0));
        assert!(arena.contains_scalar(aggregate, ScalarTy::Bool, 1));
        assert!(!arena.contains_scalar(aggregate, ScalarTy::F64, 1));
        assert!(arena.contains_scalar(aggregate, ScalarTy::F64, 2));
        assert!(!arena.contains_scalar(aggregate, ScalarTy::F32, usize::MAX));
    }

    #[test]
    fn contains_scalar_excludes_opaque_types_and_boolean_matrices() {
        let mut arena = TypeArena::new();
        let atomic = arena.intern(Type::Atomic(ScalarTy::U32));
        let image = arena.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Rgba8,
            access: StorageAccess::READ_ONLY,
        });
        let boolean_matrix = arena.mat(ScalarTy::Bool, VecSize::Two, VecSize::Two);

        assert!(!arena.contains_scalar(atomic, ScalarTy::U32, 0));
        assert!(!arena.contains_scalar(image, ScalarTy::F32, 0));
        assert!(!arena.contains_scalar(boolean_matrix, ScalarTy::Bool, 0));
    }

    #[test]
    fn is_opaque_recurses_and_excludes_void() {
        let mut arena = TypeArena::new();
        let void_id = arena.void();
        let f32_id = arena.scalar(ScalarTy::F32);
        let atomic_id = arena.intern(Type::Atomic(ScalarTy::U32));
        let img_id = arena.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Rgba8,
            access: StorageAccess::READ_ONLY,
        });
        let img_arr = arena.array(img_id, ArraySize::Constant(2));
        let wrapper_struct = arena.intern(Type::Struct(StructDef {
            name: Some("Wrap".to_owned()),
            fields: vec![
                StructFieldTy::plain("x", f32_id),
                StructFieldTy::plain("imgs", img_arr),
            ],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));

        assert!(!arena.is_opaque(void_id, 32));
        assert!(!arena.is_opaque(f32_id, 32));
        assert!(arena.is_opaque(atomic_id, 32));
        assert!(arena.is_opaque(img_id, 32));
        assert!(arena.is_opaque(img_arr, 32));
        assert!(arena.is_opaque(wrapper_struct, 32));
    }

    #[test]
    fn import_from_memoizes_and_errors_on_depth_overflow() {
        let mut src = TypeArena::new();
        let f32_id = src.scalar(ScalarTy::F32);
        let inner = src.intern(Type::Array {
            elem: f32_id,
            size: ArraySize::Constant(2),
            stride: Some(4),
        });
        let outer = src.intern(Type::Struct(StructDef {
            name: Some("S".to_owned()),
            fields: vec![
                StructFieldTy::plain("a", inner),
                StructFieldTy::plain("b", inner),
            ],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));

        let mut dst = TypeArena::new();
        let mut cache = BTreeMap::new();
        let imported = dst.import_from(&src, outer, &mut cache, 8).unwrap();
        assert!(TypeArena::types_equal_with(
            &src,
            outer,
            &dst,
            imported,
            TypeEqOpts::EXACT_SAME_STAGE,
            16,
        ));
        assert!(cache.contains_key(&inner));

        let mut dst_small = TypeArena::new();
        let mut small_cache = BTreeMap::new();
        assert!(
            dst_small
                .import_from(&src, outer, &mut small_cache, 1)
                .is_err()
        );
    }

    #[test]
    fn types_equal_with_covers_all_caller_modes() {
        let mut a = TypeArena::new();
        let mut b = TypeArena::new();
        let a_f32 = a.scalar(ScalarTy::F32);
        let b_f32 = b.scalar(ScalarTy::F32);
        let a_mat4 = a.mat(ScalarTy::F32, VecSize::Four, VecSize::Four);
        let b_mat4 = b.mat(ScalarTy::F32, VecSize::Four, VecSize::Four);

        let a_img = a.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Rgba8,
            access: StorageAccess::READ_ONLY,
        });
        let b_img = b.intern(Type::Image {
            dim: ImageDim::D2,
            arrayed: false,
            multisampled: false,
            kind: SampledKind::Float,
            format: ImageFormat::Unspecified,
            access: StorageAccess::READ_WRITE,
        });
        assert!(TypeArena::types_equal_with(
            &a,
            a_img,
            &b,
            b_img,
            TypeEqOpts::EXACT_SAME_STAGE,
            32
        ));
        assert!(!TypeArena::types_equal_with(
            &a,
            a_img,
            &b,
            b_img,
            TypeEqOpts::STRUCTURAL,
            32
        ));
        assert!(!TypeArena::types_equal_with(
            &a,
            a_img,
            &b,
            b_img,
            TypeEqOpts::VARYING_COMPATIBLE,
            32
        ));

        let anon1 = a.intern(Type::Struct(StructDef {
            name: Some("$anon_0".to_owned()),
            fields: vec![StructFieldTy::plain("x", a_f32)],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));
        let anon2 = b.intern(Type::Struct(StructDef {
            name: Some("$anon_1".to_owned()),
            fields: vec![StructFieldTy::plain("x", b_f32)],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));
        assert!(!TypeArena::types_equal_with(
            &a,
            anon1,
            &b,
            anon2,
            TypeEqOpts::EXACT_SAME_STAGE,
            32
        ));
        assert!(TypeArena::types_equal_with(
            &a,
            anon1,
            &b,
            anon2,
            TypeEqOpts::CROSS_STAGE_LINK,
            32
        ));

        let diff_field = b.intern(Type::Struct(StructDef {
            name: Some("Other".to_owned()),
            fields: vec![StructFieldTy::plain("y", b_f32)],
            layout: None,
            size: 0,
            align: 0,
            is_interface_block: false,
        }));
        assert!(!TypeArena::types_equal_with(
            &a,
            anon1,
            &b,
            diff_field,
            TypeEqOpts::STRUCTURAL,
            32
        ));
        assert!(TypeArena::types_equal_with(
            &a,
            anon1,
            &b,
            diff_field,
            TypeEqOpts::VARYING_COMPATIBLE,
            32
        ));

        let mut fa = StructFieldTy::plain("m", a_mat4);
        fa.row_major = true;
        let mut fb = StructFieldTy::plain("m", b_mat4);
        fb.row_major = false;
        let blk_a = a.intern(Type::Struct(StructDef {
            name: Some("B".to_owned()),
            fields: vec![fa],
            layout: Some(LayoutRule::Std140),
            size: 64,
            align: 16,
            is_interface_block: true,
        }));
        let blk_b = b.intern(Type::Struct(StructDef {
            name: Some("B".to_owned()),
            fields: vec![fb],
            layout: Some(LayoutRule::Std140),
            size: 64,
            align: 16,
            is_interface_block: true,
        }));
        assert!(!TypeArena::types_equal_with(
            &a,
            blk_a,
            &b,
            blk_b,
            TypeEqOpts::CROSS_STAGE_LINK,
            32
        ));
        assert!(!TypeArena::types_equal_with(
            &a,
            blk_a,
            &b,
            blk_b,
            TypeEqOpts::EXACT_SAME_STAGE,
            32
        ));
        assert!(TypeArena::types_equal_with(
            &a,
            blk_a,
            &b,
            blk_b,
            TypeEqOpts::STRUCTURAL,
            32
        ));
    }
}
