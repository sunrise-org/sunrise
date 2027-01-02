pub(crate) mod keywords;
pub(crate) mod lexer;

use crate::span::Span;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntRadix {
    Dec,
    Oct,
    Hex,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Keyword {
    If,
    Else,
    Switch,
    Case,
    Default,
    For,
    While,
    Do,
    Break,
    Continue,
    Return,
    Discard,
    Const,
    In,
    Out,
    InOut,
    Uniform,
    Buffer,
    Shared,
    Attribute,
    Varying,
    Patch,
    Sample,
    Centroid,
    Flat,
    Smooth,
    NoPerspective,
    Invariant,
    Precise,
    Layout,
    Coherent,
    Volatile,
    Restrict,
    ReadOnly,
    WriteOnly,
    Highp,
    Mediump,
    Lowp,
    Precision,
    Struct,
    Subroutine,
    Void,
    Bool,
    Int,
    Uint,
    Float,
    Double,
    Vec2,
    Vec3,
    Vec4,
    DVec2,
    DVec3,
    DVec4,
    BVec2,
    BVec3,
    BVec4,
    IVec2,
    IVec3,
    IVec4,
    UVec2,
    UVec3,
    UVec4,
    Mat2,
    Mat3,
    Mat4,
    Mat2x2,
    Mat2x3,
    Mat2x4,
    Mat3x2,
    Mat3x3,
    Mat3x4,
    Mat4x2,
    Mat4x3,
    Mat4x4,
    DMat2,
    DMat3,
    DMat4,
    DMat2x2,
    DMat2x3,
    DMat2x4,
    DMat3x2,
    DMat3x3,
    DMat3x4,
    DMat4x2,
    DMat4x3,
    DMat4x4,
    AtomicUint,
    Sampler1D,
    Sampler2D,
    Sampler3D,
    SamplerCube,
    Sampler2DRect,
    Sampler1DShadow,
    Sampler2DShadow,
    Sampler2DRectShadow,
    Sampler1DArray,
    Sampler2DArray,
    Sampler1DArrayShadow,
    Sampler2DArrayShadow,
    SamplerCubeShadow,
    SamplerCubeArray,
    SamplerCubeArrayShadow,
    SamplerBuffer,
    Sampler2DMS,
    Sampler2DMSArray,
    ISampler1D,
    ISampler2D,
    ISampler3D,
    ISamplerCube,
    ISampler2DRect,
    ISampler1DArray,
    ISampler2DArray,
    ISamplerCubeArray,
    ISamplerBuffer,
    ISampler2DMS,
    ISampler2DMSArray,
    USampler1D,
    USampler2D,
    USampler3D,
    USamplerCube,
    USampler2DRect,
    USampler1DArray,
    USampler2DArray,
    USamplerCubeArray,
    USamplerBuffer,
    USampler2DMS,
    USampler2DMSArray,
    Image1D,
    Image2D,
    Image3D,
    ImageCube,
    Image2DRect,
    Image1DArray,
    Image2DArray,
    ImageCubeArray,
    ImageBuffer,
    Image2DMS,
    Image2DMSArray,
    IImage1D,
    IImage2D,
    IImage3D,
    IImageCube,
    IImage2DRect,
    IImage1DArray,
    IImage2DArray,
    IImageCubeArray,
    IImageBuffer,
    IImage2DMS,
    IImage2DMSArray,
    UImage1D,
    UImage2D,
    UImage3D,
    UImageCube,
    UImage2DRect,
    UImage1DArray,
    UImage2DArray,
    UImageCubeArray,
    UImageBuffer,
    UImage2DMS,
    UImage2DMSArray,
    Sampler,
    SamplerShadow,
    Texture1D,
    Texture2D,
    Texture3D,
    TextureCube,
    Texture2DRect,
    Texture1DArray,
    Texture2DArray,
    TextureCubeArray,
    TextureBuffer,
    Texture2DMS,
    Texture2DMSArray,
    ITexture1D,
    ITexture2D,
    ITexture3D,
    ITextureCube,
    ITexture2DRect,
    ITexture1DArray,
    ITexture2DArray,
    ITextureCubeArray,
    ITextureBuffer,
    ITexture2DMS,
    ITexture2DMSArray,
    UTexture1D,
    UTexture2D,
    UTexture3D,
    UTextureCube,
    UTexture2DRect,
    UTexture1DArray,
    UTexture2DArray,
    UTextureCubeArray,
    UTextureBuffer,
    UTexture2DMS,
    UTexture2DMSArray,
}

impl Keyword {
    // WARN(spec-reading): is_builtin_type treats core scalars/vectors/matrices/samplers/images, atomic_uint, and Vulkan separated sampler/texture* keywords as builtin types, GLSL 4.60 §3.6 & §4.1
    pub const fn is_builtin_type(self) -> bool {
        match self {
            Self::If
            | Self::Else
            | Self::Switch
            | Self::Case
            | Self::Default
            | Self::For
            | Self::While
            | Self::Do
            | Self::Break
            | Self::Continue
            | Self::Return
            | Self::Discard
            | Self::Const
            | Self::In
            | Self::Out
            | Self::InOut
            | Self::Uniform
            | Self::Buffer
            | Self::Shared
            | Self::Attribute
            | Self::Varying
            | Self::Patch
            | Self::Sample
            | Self::Centroid
            | Self::Flat
            | Self::Smooth
            | Self::NoPerspective
            | Self::Invariant
            | Self::Precise
            | Self::Layout
            | Self::Coherent
            | Self::Volatile
            | Self::Restrict
            | Self::ReadOnly
            | Self::WriteOnly
            | Self::Highp
            | Self::Mediump
            | Self::Lowp
            | Self::Precision
            | Self::Struct
            | Self::Subroutine => false,
            Self::Void
            | Self::Bool
            | Self::Int
            | Self::Uint
            | Self::Float
            | Self::Double
            | Self::Vec2
            | Self::Vec3
            | Self::Vec4
            | Self::DVec2
            | Self::DVec3
            | Self::DVec4
            | Self::BVec2
            | Self::BVec3
            | Self::BVec4
            | Self::IVec2
            | Self::IVec3
            | Self::IVec4
            | Self::UVec2
            | Self::UVec3
            | Self::UVec4
            | Self::Mat2
            | Self::Mat3
            | Self::Mat4
            | Self::Mat2x2
            | Self::Mat2x3
            | Self::Mat2x4
            | Self::Mat3x2
            | Self::Mat3x3
            | Self::Mat3x4
            | Self::Mat4x2
            | Self::Mat4x3
            | Self::Mat4x4
            | Self::DMat2
            | Self::DMat3
            | Self::DMat4
            | Self::DMat2x2
            | Self::DMat2x3
            | Self::DMat2x4
            | Self::DMat3x2
            | Self::DMat3x3
            | Self::DMat3x4
            | Self::DMat4x2
            | Self::DMat4x3
            | Self::DMat4x4
            | Self::AtomicUint
            | Self::Sampler1D
            | Self::Sampler2D
            | Self::Sampler3D
            | Self::SamplerCube
            | Self::Sampler2DRect
            | Self::Sampler1DShadow
            | Self::Sampler2DShadow
            | Self::Sampler2DRectShadow
            | Self::Sampler1DArray
            | Self::Sampler2DArray
            | Self::Sampler1DArrayShadow
            | Self::Sampler2DArrayShadow
            | Self::SamplerCubeShadow
            | Self::SamplerCubeArray
            | Self::SamplerCubeArrayShadow
            | Self::SamplerBuffer
            | Self::Sampler2DMS
            | Self::Sampler2DMSArray
            | Self::ISampler1D
            | Self::ISampler2D
            | Self::ISampler3D
            | Self::ISamplerCube
            | Self::ISampler2DRect
            | Self::ISampler1DArray
            | Self::ISampler2DArray
            | Self::ISamplerCubeArray
            | Self::ISamplerBuffer
            | Self::ISampler2DMS
            | Self::ISampler2DMSArray
            | Self::USampler1D
            | Self::USampler2D
            | Self::USampler3D
            | Self::USamplerCube
            | Self::USampler2DRect
            | Self::USampler1DArray
            | Self::USampler2DArray
            | Self::USamplerCubeArray
            | Self::USamplerBuffer
            | Self::USampler2DMS
            | Self::USampler2DMSArray
            | Self::Image1D
            | Self::Image2D
            | Self::Image3D
            | Self::ImageCube
            | Self::Image2DRect
            | Self::Image1DArray
            | Self::Image2DArray
            | Self::ImageCubeArray
            | Self::ImageBuffer
            | Self::Image2DMS
            | Self::Image2DMSArray
            | Self::IImage1D
            | Self::IImage2D
            | Self::IImage3D
            | Self::IImageCube
            | Self::IImage2DRect
            | Self::IImage1DArray
            | Self::IImage2DArray
            | Self::IImageCubeArray
            | Self::IImageBuffer
            | Self::IImage2DMS
            | Self::IImage2DMSArray
            | Self::UImage1D
            | Self::UImage2D
            | Self::UImage3D
            | Self::UImageCube
            | Self::UImage2DRect
            | Self::UImage1DArray
            | Self::UImage2DArray
            | Self::UImageCubeArray
            | Self::UImageBuffer
            | Self::UImage2DMS
            | Self::UImage2DMSArray
            | Self::Sampler
            | Self::SamplerShadow
            | Self::Texture1D
            | Self::Texture2D
            | Self::Texture3D
            | Self::TextureCube
            | Self::Texture2DRect
            | Self::Texture1DArray
            | Self::Texture2DArray
            | Self::TextureCubeArray
            | Self::TextureBuffer
            | Self::Texture2DMS
            | Self::Texture2DMSArray
            | Self::ITexture1D
            | Self::ITexture2D
            | Self::ITexture3D
            | Self::ITextureCube
            | Self::ITexture2DRect
            | Self::ITexture1DArray
            | Self::ITexture2DArray
            | Self::ITextureCubeArray
            | Self::ITextureBuffer
            | Self::ITexture2DMS
            | Self::ITexture2DMSArray
            | Self::UTexture1D
            | Self::UTexture2D
            | Self::UTexture3D
            | Self::UTextureCube
            | Self::UTexture2DRect
            | Self::UTexture1DArray
            | Self::UTexture2DArray
            | Self::UTextureCubeArray
            | Self::UTextureBuffer
            | Self::UTexture2DMS
            | Self::UTexture2DMSArray => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TokenKind {
    Eof,
    Ident,
    Keyword(Keyword),
    BoolLit(bool),
    IntLit {
        value: u32,
        unsigned: bool,
        radix: IntRadix,
        overflow: bool,
    },
    FloatLit {
        value: f64,
        is_double: bool,
    },
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Dot,
    Comma,
    Colon,
    Semi,
    Question,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    PlusPlus,
    MinusMinus,
    Bang,
    Tilde,
    Amp,
    Pipe,
    Caret,
    AmpAmp,
    PipePipe,
    CaretCaret,
    Shl,
    Shr,
    Lt,
    Gt,
    Le,
    Ge,
    EqEq,
    BangEq,
    Eq,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    ShlEq,
    ShrEq,
    AmpEq,
    CaretEq,
    PipeEq,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TokenStream {
    pub tokens: Vec<Token>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyword_is_builtin_type_distinguishes_types_and_non_types() {
        for kw in [
            Keyword::If,
            Keyword::Else,
            Keyword::Const,
            Keyword::Uniform,
            Keyword::Buffer,
            Keyword::Layout,
            Keyword::Precision,
            Keyword::Struct,
            Keyword::Subroutine,
        ] {
            assert!(!kw.is_builtin_type(), "{kw:?} should not be a builtin type");
        }
        for kw in [
            Keyword::Void,
            Keyword::Bool,
            Keyword::Int,
            Keyword::Uint,
            Keyword::Float,
            Keyword::Double,
            Keyword::Vec4,
            Keyword::DMat4x3,
            Keyword::AtomicUint,
            Keyword::Sampler2D,
            Keyword::USamplerBuffer,
            Keyword::Image2DMSArray,
            Keyword::Sampler,
            Keyword::TextureCubeArray,
            Keyword::UTexture2DMSArray,
        ] {
            assert!(kw.is_builtin_type(), "{kw:?} should be a builtin type");
        }
    }
}
