use crate::lex::Keyword;

macro_rules! define_keywords {
    (
        desktop: [ $( ($d_str:literal, $d_kw:ident) ),* $(,)? ],
        vulkan: [ $( ($v_str:literal, $v_kw:ident) ),* $(,)? ] $(,)?
    ) => {
        pub(crate) fn lookup_keyword(ident: &str, desktop_keyword_compat: bool) -> Option<Keyword> {
            // WARN(spec-reading): all GLSL 1.10-4.60 desktop keywords are always recognized regardless of version or profile, GLSL 4.60 §3.6
            let kw = match ident {
                $( $d_str => Keyword::$d_kw, )*
                _ => {
                    // WARN(spec-reading): Vulkan separated sampler/texture keywords are identifiers when desktop_keyword_compat is true, GLSL 4.60 §3.6
                    if desktop_keyword_compat {
                        return None;
                    }
                    match ident {
                        $( $v_str => Keyword::$v_kw, )*
                        // WARN(spec-reading): GLSL reserved-for-future-use words lex as ordinary identifiers rather than errors, GLSL 4.60 §3.6
                        _ => return None,
                    }
                }
            };
            Some(kw)
        }

        pub(crate) fn spelling(kw: Keyword) -> &'static str {
            match kw {
                $( Keyword::$d_kw => $d_str, )*
                $( Keyword::$v_kw => $v_str, )*
            }
        }

        #[cfg(test)]
        const DESKTOP_KEYWORDS: &[(&str, Keyword)] = &[
            $( ($d_str, Keyword::$d_kw), )*
        ];

        #[cfg(test)]
        const VULKAN_KEYWORDS: &[(&str, Keyword)] = &[
            $( ($v_str, Keyword::$v_kw), )*
        ];
    };
}

define_keywords!(
    desktop: [
        ("if", If),
        ("else", Else),
        ("switch", Switch),
        ("case", Case),
        ("default", Default),
        ("for", For),
        ("while", While),
        ("do", Do),
        ("break", Break),
        ("continue", Continue),
        ("return", Return),
        ("discard", Discard),
        ("const", Const),
        ("in", In),
        ("out", Out),
        ("inout", InOut),
        ("uniform", Uniform),
        ("buffer", Buffer),
        ("shared", Shared),
        ("attribute", Attribute),
        ("varying", Varying),
        ("patch", Patch),
        ("sample", Sample),
        ("centroid", Centroid),
        ("flat", Flat),
        ("smooth", Smooth),
        ("noperspective", NoPerspective),
        ("invariant", Invariant),
        ("precise", Precise),
        ("layout", Layout),
        ("coherent", Coherent),
        ("volatile", Volatile),
        ("restrict", Restrict),
        ("readonly", ReadOnly),
        ("writeonly", WriteOnly),
        ("highp", Highp),
        ("mediump", Mediump),
        ("lowp", Lowp),
        ("precision", Precision),
        ("struct", Struct),
        ("subroutine", Subroutine),
        ("void", Void),
        ("bool", Bool),
        ("int", Int),
        ("uint", Uint),
        ("float", Float),
        ("double", Double),
        ("vec2", Vec2),
        ("vec3", Vec3),
        ("vec4", Vec4),
        ("dvec2", DVec2),
        ("dvec3", DVec3),
        ("dvec4", DVec4),
        ("bvec2", BVec2),
        ("bvec3", BVec3),
        ("bvec4", BVec4),
        ("ivec2", IVec2),
        ("ivec3", IVec3),
        ("ivec4", IVec4),
        ("uvec2", UVec2),
        ("uvec3", UVec3),
        ("uvec4", UVec4),
        ("mat2", Mat2),
        ("mat3", Mat3),
        ("mat4", Mat4),
        ("mat2x2", Mat2x2),
        ("mat2x3", Mat2x3),
        ("mat2x4", Mat2x4),
        ("mat3x2", Mat3x2),
        ("mat3x3", Mat3x3),
        ("mat3x4", Mat3x4),
        ("mat4x2", Mat4x2),
        ("mat4x3", Mat4x3),
        ("mat4x4", Mat4x4),
        ("dmat2", DMat2),
        ("dmat3", DMat3),
        ("dmat4", DMat4),
        ("dmat2x2", DMat2x2),
        ("dmat2x3", DMat2x3),
        ("dmat2x4", DMat2x4),
        ("dmat3x2", DMat3x2),
        ("dmat3x3", DMat3x3),
        ("dmat3x4", DMat3x4),
        ("dmat4x2", DMat4x2),
        ("dmat4x3", DMat4x3),
        ("dmat4x4", DMat4x4),
        ("atomic_uint", AtomicUint),
        ("sampler1D", Sampler1D),
        ("sampler2D", Sampler2D),
        ("sampler3D", Sampler3D),
        ("samplerCube", SamplerCube),
        ("sampler2DRect", Sampler2DRect),
        ("sampler1DShadow", Sampler1DShadow),
        ("sampler2DShadow", Sampler2DShadow),
        ("sampler2DRectShadow", Sampler2DRectShadow),
        ("sampler1DArray", Sampler1DArray),
        ("sampler2DArray", Sampler2DArray),
        ("sampler1DArrayShadow", Sampler1DArrayShadow),
        ("sampler2DArrayShadow", Sampler2DArrayShadow),
        ("samplerCubeShadow", SamplerCubeShadow),
        ("samplerCubeArray", SamplerCubeArray),
        ("samplerCubeArrayShadow", SamplerCubeArrayShadow),
        ("samplerBuffer", SamplerBuffer),
        ("sampler2DMS", Sampler2DMS),
        ("sampler2DMSArray", Sampler2DMSArray),
        ("isampler1D", ISampler1D),
        ("isampler2D", ISampler2D),
        ("isampler3D", ISampler3D),
        ("isamplerCube", ISamplerCube),
        ("isampler2DRect", ISampler2DRect),
        ("isampler1DArray", ISampler1DArray),
        ("isampler2DArray", ISampler2DArray),
        ("isamplerCubeArray", ISamplerCubeArray),
        ("isamplerBuffer", ISamplerBuffer),
        ("isampler2DMS", ISampler2DMS),
        ("isampler2DMSArray", ISampler2DMSArray),
        ("usampler1D", USampler1D),
        ("usampler2D", USampler2D),
        ("usampler3D", USampler3D),
        ("usamplerCube", USamplerCube),
        ("usampler2DRect", USampler2DRect),
        ("usampler1DArray", USampler1DArray),
        ("usampler2DArray", USampler2DArray),
        ("usamplerCubeArray", USamplerCubeArray),
        ("usamplerBuffer", USamplerBuffer),
        ("usampler2DMS", USampler2DMS),
        ("usampler2DMSArray", USampler2DMSArray),
        ("image1D", Image1D),
        ("image2D", Image2D),
        ("image3D", Image3D),
        ("imageCube", ImageCube),
        ("image2DRect", Image2DRect),
        ("image1DArray", Image1DArray),
        ("image2DArray", Image2DArray),
        ("imageCubeArray", ImageCubeArray),
        ("imageBuffer", ImageBuffer),
        ("image2DMS", Image2DMS),
        ("image2DMSArray", Image2DMSArray),
        ("iimage1D", IImage1D),
        ("iimage2D", IImage2D),
        ("iimage3D", IImage3D),
        ("iimageCube", IImageCube),
        ("iimage2DRect", IImage2DRect),
        ("iimage1DArray", IImage1DArray),
        ("iimage2DArray", IImage2DArray),
        ("iimageCubeArray", IImageCubeArray),
        ("iimageBuffer", IImageBuffer),
        ("iimage2DMS", IImage2DMS),
        ("iimage2DMSArray", IImage2DMSArray),
        ("uimage1D", UImage1D),
        ("uimage2D", UImage2D),
        ("uimage3D", UImage3D),
        ("uimageCube", UImageCube),
        ("uimage2DRect", UImage2DRect),
        ("uimage1DArray", UImage1DArray),
        ("uimage2DArray", UImage2DArray),
        ("uimageCubeArray", UImageCubeArray),
        ("uimageBuffer", UImageBuffer),
        ("uimage2DMS", UImage2DMS),
        ("uimage2DMSArray", UImage2DMSArray),
    ],
    vulkan: [
        ("sampler", Sampler),
        ("samplerShadow", SamplerShadow),
        ("texture1D", Texture1D),
        ("texture2D", Texture2D),
        ("texture3D", Texture3D),
        ("textureCube", TextureCube),
        ("texture2DRect", Texture2DRect),
        ("texture1DArray", Texture1DArray),
        ("texture2DArray", Texture2DArray),
        ("textureCubeArray", TextureCubeArray),
        ("textureBuffer", TextureBuffer),
        ("texture2DMS", Texture2DMS),
        ("texture2DMSArray", Texture2DMSArray),
        ("itexture1D", ITexture1D),
        ("itexture2D", ITexture2D),
        ("itexture3D", ITexture3D),
        ("itextureCube", ITextureCube),
        ("itexture2DRect", ITexture2DRect),
        ("itexture1DArray", ITexture1DArray),
        ("itexture2DArray", ITexture2DArray),
        ("itextureCubeArray", ITextureCubeArray),
        ("itextureBuffer", ITextureBuffer),
        ("itexture2DMS", ITexture2DMS),
        ("itexture2DMSArray", ITexture2DMSArray),
        ("utexture1D", UTexture1D),
        ("utexture2D", UTexture2D),
        ("utexture3D", UTexture3D),
        ("utextureCube", UTextureCube),
        ("utexture2DRect", UTexture2DRect),
        ("utexture1DArray", UTexture1DArray),
        ("utexture2DArray", UTexture2DArray),
        ("utextureCubeArray", UTextureCubeArray),
        ("utextureBuffer", UTextureBuffer),
        ("utexture2DMS", UTexture2DMS),
        ("utexture2DMSArray", UTexture2DMSArray),
    ],
);

#[cfg(test)]
mod tests {
    use super::{DESKTOP_KEYWORDS, VULKAN_KEYWORDS, lookup_keyword, spelling};

    #[test]
    fn desktop_and_vulkan_keyword_tables_match_mode() {
        for &(word, expected) in DESKTOP_KEYWORDS {
            assert_eq!(spelling(expected), word, "{expected:?}");
            assert_eq!(lookup_keyword(word, true), Some(expected), "{word}");
            assert_eq!(lookup_keyword(word, false), Some(expected), "{word}");
            assert_eq!(
                lookup_keyword(spelling(expected), true),
                Some(expected),
                "roundtrip desktop {expected:?}"
            );
            assert_eq!(
                lookup_keyword(spelling(expected), false),
                Some(expected),
                "roundtrip vulkan {expected:?}"
            );
        }
        for &(word, expected) in VULKAN_KEYWORDS {
            assert_eq!(spelling(expected), word, "{expected:?}");
            assert_eq!(lookup_keyword(word, true), None, "desktop {word}");
            assert_eq!(lookup_keyword(word, false), Some(expected), "vulkan {word}");
            assert_eq!(
                lookup_keyword(spelling(expected), false),
                Some(expected),
                "roundtrip vulkan {expected:?}"
            );
        }
        for word in [
            "true",
            "false",
            "main",
            "gl_Position",
            "filter",
            "input",
            "output",
            "half",
            "common",
            "active",
        ] {
            assert_eq!(lookup_keyword(word, true), None, "{word}");
            assert_eq!(lookup_keyword(word, false), None, "{word}");
        }
    }
}
