use naga::{Expression, ImageQuery, ScalarKind, TypeInner, VectorSize};
use sunrise_glsl_front::diag::DiagCode;
use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::stage::StageKind;
use sunrise_glsl_front::types::{ImageDim, SampledKind};

use crate::common::{MINIMAL_120_VERT, compat_env, compile_vf, validate_all_stages};

fn compile_frag(
    fragment: &str,
) -> Result<sunrise_glsl_front::result::CompiledProgram, sunrise_glsl_front::result::CompileError> {
    compile_vf(
        MINIMAL_120_VERT,
        fragment,
        &compat_env(),
        &Limits::default(),
    )
}

fn query_shapes(module: &naga::Module) -> Vec<u8> {
    let info = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    )
    .validate(module)
    .unwrap();
    let mut dimensions = Vec::new();
    for (function, body) in module.functions.iter() {
        for (expression, value) in body.expressions.iter() {
            if let Expression::ImageQuery {
                query: ImageQuery::Size { level: Some(_) },
                ..
            } = value
            {
                let ty = info[function][expression].ty.inner_with(&module.types);
                dimensions.push(match *ty {
                    TypeInner::Scalar(scalar)
                        if matches!(scalar.kind, ScalarKind::Sint | ScalarKind::Uint) =>
                    {
                        1
                    }
                    TypeInner::Vector { size, scalar }
                        if matches!(scalar.kind, ScalarKind::Sint | ScalarKind::Uint) =>
                    {
                        match size {
                            VectorSize::Bi => 2,
                            VectorSize::Tri => 3,
                            VectorSize::Quad => 4,
                        }
                    }
                    _ => panic!("texture size must return integer dimensions: {ty:?}"),
                });
            }
        }
    }
    dimensions
}

fn query_source(dimension: u8, sampler_prefix: &str, function: &str) -> String {
    let (ty, color) = match dimension {
        1 => ("int", "vec4(float(size), 0.0, 0.0, 1.0)"),
        2 => ("ivec2", "vec4(vec2(size), 0.0, 1.0)"),
        3 => ("ivec3", "vec4(vec3(size), 1.0)"),
        _ => unreachable!(),
    };
    format!(
        "#version 120\n#extension GL_EXT_gpu_shader4 : enable\n\
         uniform {sampler_prefix}sampler{dimension}D inputTexture;\nuniform int requestedLod;\n\
         void main() {{ {ty} size = {function}(inputTexture, requestedLod); gl_FragColor = {color}; }}\n"
    )
}

fn legacy_dimension(dimension: u8) {
    let expected_dim = match dimension {
        1 => ImageDim::D1,
        2 => ImageDim::D2,
        3 => ImageDim::D3,
        _ => unreachable!(),
    };
    for (prefix, expected_kind) in [
        ("", SampledKind::Float),
        ("i", SampledKind::Sint),
        ("u", SampledKind::Uint),
    ] {
        let source = query_source(dimension, prefix, &format!("textureSize{dimension}D"));
        let compiled = compile_frag(&source)
            .unwrap_or_else(|e| panic!("{prefix}sampler{dimension}D failed: {e}"));
        validate_all_stages(&compiled, naga::valid::Capabilities::empty());
        assert_eq!(
            query_shapes(&compiled.stages[&StageKind::Fragment].module),
            [dimension]
        );
        assert_eq!(compiled.reflection.samplers.len(), 1);
        assert_eq!(compiled.reflection.samplers[0].dim, expected_dim);
        assert_eq!(compiled.reflection.samplers[0].kind, expected_kind);
    }
}

#[test]
fn legacy_size_1d_has_integer_result() {
    legacy_dimension(1);
}

#[test]
fn legacy_size_2d_has_ivec2_result() {
    legacy_dimension(2);
}

#[test]
fn legacy_size_3d_has_ivec3_result() {
    legacy_dimension(3);
}

#[test]
fn modern_size_controls_keep_the_same_results() {
    for dimension in [1u8, 2, 3] {
        for prefix in ["", "i", "u"] {
            let compiled = compile_frag(&query_source(dimension, prefix, "textureSize"))
                .unwrap_or_else(|e| panic!("{prefix}sampler{dimension}D failed: {e}"));
            validate_all_stages(&compiled, naga::valid::Capabilities::empty());
            assert_eq!(
                query_shapes(&compiled.stages[&StageKind::Fragment].module),
                [dimension]
            );
        }
    }
}

#[test]
fn legacy_size_in_sampler_parameters_and_parentheses() {
    let compiled = compile_frag(
        "#version 120\n#extension GL_EXT_gpu_shader4 : enable\n\
         uniform sampler2D inputTexture;\n\
         ivec2 query(sampler2D source, int lod) { return textureSize2D((source), lod); }\n\
         void main() { gl_FragColor = vec4(vec2(query(inputTexture, 1)), 0.0, 1.0); }\n",
    )
    .unwrap_or_else(|e| panic!("compile failed: {e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    assert_eq!(
        query_shapes(&compiled.stages[&StageKind::Fragment].module),
        [2]
    );
}

#[test]
fn user_scalar_functions_keep_their_own_names() {
    let compiled = compile_frag(
        "#version 120\n#extension GL_EXT_gpu_shader4 : enable\n\
         float textureSize1D(float value, int lod) { return value + float(lod); }\n\
         float textureSize2D(float value, int lod) { return value + float(lod); }\n\
         float textureSize3D(float value, int lod) { return value + float(lod); }\n\
         void main() {\n\
           gl_FragColor = vec4(textureSize1D(0.25, 1), textureSize2D(0.5, 2),\n\
                               textureSize3D(0.75, 3), 1.0);\n}\n",
    )
    .unwrap_or_else(|e| panic!("compile failed: {e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    let frag = &compiled.stages[&StageKind::Fragment].module;
    assert!(query_shapes(frag).is_empty());
    for name in ["textureSize1D", "textureSize2D", "textureSize3D"] {
        assert!(
            frag.functions
                .iter()
                .any(|(_, f)| f.name.as_deref() == Some(name)),
            "missing user function `{name}`"
        );
    }
}

#[test]
fn declared_user_function_keeps_the_builtin_name_hidden() {
    let err = compile_frag(
        "#version 120\n#extension GL_EXT_gpu_shader4 : enable\n\
         uniform sampler2D inputTexture;\n\
         float textureSize2D(float value, int lod) { return value + float(lod); }\n\
         void main() { gl_FragColor = vec4(vec2(textureSize2D(inputTexture, 0)), 0.0, 1.0); }\n",
    )
    .expect_err("a user function hides all builtins with that name");
    assert!(
        err.diagnostics
            .iter()
            .any(|d| d.code == DiagCode::NoMatchingOverload),
        "{:?}",
        err.diagnostics
    );
}

#[test]
fn user_sampler_function_and_prototype_keep_their_own_name() {
    let compiled = compile_frag(
        "#version 120\n\
         uniform sampler2D inputTexture;\n\
         ivec2 textureSize2D(sampler2D source, int lod);\n\
         ivec2 textureSize2D(sampler2D source, int lod) { return ivec2(17, 29); }\n\
         void main() { gl_FragColor = vec4(vec2(textureSize2D(inputTexture, 0)), 0.0, 1.0); }\n",
    )
    .unwrap_or_else(|e| panic!("compile failed: {e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    let frag = &compiled.stages[&StageKind::Fragment].module;
    assert!(query_shapes(frag).is_empty());
    assert!(
        frag.functions
            .iter()
            .any(|(_, f)| f.name.as_deref() == Some("textureSize2D"))
    );
}

#[test]
fn function_macros_keep_their_expansions() {
    let compiled = compile_frag(
        "#version 120\n\
         #define textureSize1D(s, lod) 17\n\
         #define textureSize2D(s, lod) ivec2(23, 29)\n\
         #define textureSize3D(s, lod) ivec3(31, 37, 41)\n\
         void main() {\n\
           int a = textureSize1D(unused, 0);\n\
           ivec2 b = textureSize2D(unused, 0);\n\
           ivec3 c = textureSize3D(unused, 0);\n\
           gl_FragColor = vec4(float(a + b.x + c.z));\n}\n",
    )
    .unwrap_or_else(|e| panic!("compile failed: {e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    assert!(query_shapes(&compiled.stages[&StageKind::Fragment].module).is_empty());
    assert!(compiled.reflection.samplers.is_empty());
}

#[test]
fn legacy_names_do_not_accept_a_different_sampler_dimension() {
    for actual in [1u8, 2, 3] {
        for alias in [1u8, 2, 3].into_iter().filter(|alias| *alias != actual) {
            let source = query_source(actual, "", &format!("textureSize{alias}D"));
            assert!(
                compile_frag(&source).is_err(),
                "sampler{actual}D is not textureSize{alias}D"
            );
        }
    }
}
