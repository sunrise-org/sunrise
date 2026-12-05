use sunrise_glsl_front::env::{ValueTy, VertexInputSpec};
use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::stage::StageKind;
use sunrise_glsl_front::types::{ScalarTy, VecSize};

use crate::common::{compile_vf, gbuffers_env, validate_all_stages};

const VERT: &str = "#version 120\nvarying vec2 texcoord;\nvoid main() {\n\
    gl_Position = ftransform();\ntexcoord = gl_MultiTexCoord0.xy;\n}\n";

#[track_caller]
fn assert_terrain_compiles(fragment: &str) -> naga::Module {
    let compiled = compile_vf(VERT, fragment, &gbuffers_env(), &Limits::default())
        .unwrap_or_else(|e| panic!("compile failed for:\n{fragment}\n{e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    compiled.stages[&StageKind::Fragment].module.clone()
}

#[test]
fn global_constant_reads_a_member_of_an_array_element() {
    assert_terrain_compiles(
        "#version 330 compatibility\nconst vec2[2] scale = vec2[2](vec2(0.5, 1.0), vec2(2.0, 3.0));\n\
         const vec4 stretch = vec4(scale[0].x, scale[1].y, scale[1].x * -1.7, 1.0);\n\
         void main() { gl_FragData[0] = stretch; }\n",
    );
}

#[test]
fn an_empty_declaration_after_a_function_is_skipped() {
    assert_terrain_compiles(
        "#version 150 compatibility\n#define DECLARE(name) float name(float x) { return x * 2.0; }\n\
         DECLARE(twice);\nDECLARE(doubled);;\n\
         void main() { gl_FragData[0] = vec4(twice(0.25), doubled(0.5), 0.0, 1.0); }\n",
    );
}

#[test]
fn a_parameter_may_have_a_precision_qualifier() {
    assert_terrain_compiles(
        "#version 120\nfloat rand(highp vec2 coord) { return fract(sin(dot(coord, vec2(12.9898, 78.233)))); }\n\
         float scale(in mediump float x, lowp out float y) { y = x; return x; }\n\
         void main() { float y; gl_FragData[0] = vec4(rand(vec2(0.5)), scale(0.5, y), y, 1.0); }\n",
    );
}

#[test]
fn a_local_constant_that_divides_by_a_zero_constant_runs_at_run_time() {
    assert_terrain_compiles(
        "#version 330 compatibility\nfloat curve(float x) {\n\
         const float toeX = 0.0 * 0.0 / 2.0;\nconst float toeY = 0.0;\n\
         const float tm = toeY * pow(1.0 / toeX, 1.0);\n\
         return x > toeX ? x : tm;\n}\n\
         void main() { gl_FragData[0] = vec4(curve(0.5)); }\n",
    );
}

#[test]
fn an_integer_vertex_output_without_flat_travels_flat() {
    let mut env = gbuffers_env();
    env.vertex.inputs.push(VertexInputSpec {
        name: "mc_Entity".to_owned(),
        location: 3,
        ty: ValueTy::Vec(ScalarTy::F32, VecSize::Two),
    });
    let compiled = compile_vf(
        "#version 330 compatibility\nin vec2 mc_Entity;\nout uint id;\nout ivec2 cell;\n\
         void main() { gl_Position = ftransform(); id = uint(mc_Entity.x); cell = ivec2(1); }\n",
        "#version 330 core\nflat in uint id;\nflat in ivec2 cell;\n\
         layout(location = 0) out vec4 color;\n\
         void main() { color = vec4(float(id), vec2(cell), 1.0); }\n",
        &env,
        &Limits::default(),
    )
    .unwrap_or_else(|e| panic!("compile failed: {e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
}

#[test]
fn a_matrix_built_from_one_vector_takes_its_components_column_by_column() {
    assert_terrain_compiles(
        "#version 330 core\nfloat n2d(vec2 p) {\n vec2 i = floor(p);\n p -= i;\n\
         return dot(mat2(fract(sin(mod(vec4(0, 1, 113, 114) + dot(i, vec2(1, 113)), 6.2831853)) * 43758.5453)) \
         * vec2(1. - p.y, p.y), vec2(1. - p.x, p.x));\n}\n\
         layout(location = 0) out vec4 color;\nvoid main() { color = vec4(n2d(vec2(0.5))); }\n",
    );
}

#[test]
fn a_texel_offset_a_function_gets_as_a_parameter_moves_the_coordinate() {
    let module = assert_terrain_compiles(
        "#version 330 core\nuniform sampler2D colortex4;\n\
         float lumaAt(const in vec2 uv, const in ivec2 offset) {\n\
         return textureLodOffset(colortex4, uv, 0.0, offset).r + textureOffset(colortex4, uv, offset).g;\n}\n\
         layout(location = 0) out vec4 color;\n\
         void main() { color = vec4(lumaAt(vec2(0.5), ivec2(0, -1)), textureOffset(colortex4, vec2(0.5), ivec2(1, 0)).r, 0.0, 1.0); }\n",
    );
    let offsets = module
        .functions
        .iter()
        .map(|(_, f)| &f.expressions)
        .chain(module.entry_points.iter().map(|e| &e.function.expressions))
        .flat_map(|e| e.iter())
        .filter(|(_, e)| {
            matches!(
                e,
                naga::Expression::ImageSample {
                    offset: Some(_),
                    ..
                }
            )
        })
        .count();
    assert_eq!(offsets, 1);
}

fn is_const_zero_level(
    module: &naga::Module,
    f: &naga::Function,
    h: naga::Handle<naga::Expression>,
) -> bool {
    match f.expressions[h] {
        naga::Expression::Literal(naga::Literal::I32(0) | naga::Literal::U32(0))
        | naga::Expression::ZeroValue(_) => true,
        naga::Expression::Constant(c) => matches!(
            module.global_expressions[module.constants[c].init],
            naga::Expression::Literal(naga::Literal::I32(0) | naga::Literal::U32(0))
                | naga::Expression::ZeroValue(_)
        ),
        _ => false,
    }
}

fn expr_contains_literal(
    module: &naga::Module,
    f: &naga::Function,
    root: naga::Handle<naga::Expression>,
    pred: impl Fn(naga::Literal) -> bool,
) -> bool {
    let mut stack = vec![root];
    let mut visited = std::collections::BTreeSet::new();
    while let Some(h) = stack.pop() {
        if !visited.insert(h) {
            continue;
        }
        match f.expressions[h] {
            naga::Expression::Literal(lit) if pred(lit) => return true,
            naga::Expression::Constant(c) => {
                if let naga::Expression::Literal(lit) =
                    module.global_expressions[module.constants[c].init]
                    && pred(lit)
                {
                    return true;
                }
            }
            naga::Expression::Unary { expr, .. }
            | naga::Expression::As { expr, .. }
            | naga::Expression::Splat { value: expr, .. }
            | naga::Expression::Swizzle { vector: expr, .. }
            | naga::Expression::AccessIndex { base: expr, .. }
            | naga::Expression::Load { pointer: expr }
            | naga::Expression::Derivative { expr, .. } => stack.push(expr),
            naga::Expression::Binary { left, right, .. }
            | naga::Expression::Access {
                base: left,
                index: right,
            } => {
                stack.push(left);
                stack.push(right);
            }
            naga::Expression::Select {
                condition,
                accept,
                reject,
            } => {
                stack.push(condition);
                stack.push(accept);
                stack.push(reject);
            }
            naga::Expression::Math {
                arg,
                arg1,
                arg2,
                arg3,
                ..
            } => {
                stack.push(arg);
                stack.extend(arg1);
                stack.extend(arg2);
                stack.extend(arg3);
            }
            naga::Expression::Compose { ref components, .. } => stack.extend(components),
            naga::Expression::LocalVariable(lv) => {
                if let Some(init) = f.local_variables[lv].init {
                    stack.push(init);
                }
                for stmt in &f.body {
                    if let naga::Statement::Store { pointer, value } = stmt
                        && matches!(f.expressions[*pointer], naga::Expression::LocalVariable(l) if l == lv)
                    {
                        stack.push(*value);
                    }
                }
            }
            _ => {}
        }
    }
    false
}

fn function_loads_with_nonzero_level(module: &naga::Module, f: &naga::Function) -> bool {
    let mut saw_load = false;
    for (_, expr) in f.expressions.iter() {
        if let naga::Expression::ImageLoad { level, .. } = *expr {
            saw_load = true;
            if level.is_none_or(|lvl| is_const_zero_level(module, f, lvl)) {
                return false;
            }
        }
    }
    saw_load
}

fn collect_colortex4_calls(
    f: &naga::Function,
    block: &naga::Block,
    tex_global: naga::Handle<naga::GlobalVariable>,
    out: &mut Vec<(
        naga::Handle<naga::Function>,
        Vec<naga::Handle<naga::Expression>>,
    )>,
) {
    for stmt in block {
        match stmt {
            naga::Statement::Call {
                function,
                arguments,
                ..
            } => {
                if arguments.iter().any(|&a| {
                    matches!(f.expressions[a], naga::Expression::GlobalVariable(g) if g == tex_global)
                }) {
                    out.push((*function, arguments.clone()));
                }
            }
            naga::Statement::Block(b) => {
                collect_colortex4_calls(f, b, tex_global, out);
            }
            naga::Statement::If { accept, reject, .. } => {
                collect_colortex4_calls(f, accept, tex_global, out);
                collect_colortex4_calls(f, reject, tex_global, out);
            }
            naga::Statement::Loop {
                body, continuing, ..
            } => {
                collect_colortex4_calls(f, body, tex_global, out);
                collect_colortex4_calls(f, continuing, tex_global, out);
            }
            _ => {}
        }
    }
}

#[test]
fn integer_samplers_read_through_the_float_sampling_functions() {
    let module = assert_terrain_compiles(
        "#version 330 core\nuniform usampler2D colortex3;\nuniform isampler2D colortex4;\n\
         uint read(usampler2D s, vec2 p) { return texture(s, p).r; }\n\
         in vec2 texcoord;\nlayout(location = 0) out vec4 color;\n\
         void main() {\n\
         uint mask = texture(colortex3, texcoord).r + read(colortex3, texcoord);\n\
         int lod = textureLod(colortex4, texcoord, 1.0).g + texture(colortex4, texcoord, 0.5).b;\n\
         color = vec4(float(mask), float(lod), 0.0, 1.0);\n}\n",
    );
    let colortex4 = module
        .global_variables
        .iter()
        .find_map(|(h, g)| (g.name.as_deref() == Some("colortex4")).then_some(h))
        .expect("colortex4 global texture");
    let is_lod_one = |lit| {
        matches!(
            lit,
            naga::Literal::F32(v) if v == 1.0
        ) || matches!(lit, naga::Literal::I32(1) | naga::Literal::U32(1))
    };
    let is_bias_half = |lit| matches!(lit, naga::Literal::F32(v) if v == 0.5);
    let mut direct_loads = 0usize;
    let mut saw_lod_1 = false;
    let mut saw_bias_half = false;
    let mut calls = Vec::new();
    for f in module
        .functions
        .iter()
        .map(|(_, f)| f)
        .chain(module.entry_points.iter().map(|ep| &ep.function))
    {
        for (_, expr) in f.expressions.iter() {
            if let naga::Expression::ImageLoad { image, level, .. } = *expr
                && matches!(f.expressions[image], naga::Expression::GlobalVariable(g) if g == colortex4)
            {
                let lvl = level.expect("integer ImageLoad must specify mip level");
                assert!(
                    !is_const_zero_level(&module, f, lvl),
                    "colortex4 textureLod/biased texture must not hardcode mip level 0"
                );
                saw_lod_1 |= expr_contains_literal(&module, f, lvl, is_lod_one);
                saw_bias_half |= expr_contains_literal(&module, f, lvl, is_bias_half);
                direct_loads += 1;
            }
        }
        let mut fn_calls = Vec::new();
        collect_colortex4_calls(f, &f.body, colortex4, &mut fn_calls);
        for (callee, args) in fn_calls {
            assert!(
                function_loads_with_nonzero_level(&module, &module.functions[callee]),
                "helper called for colortex4 must load a computed mip level, not constant 0"
            );
            for &arg in &args {
                saw_lod_1 |= expr_contains_literal(&module, f, arg, is_lod_one);
                saw_bias_half |= expr_contains_literal(&module, f, arg, is_bias_half);
            }
            calls.push(callee);
        }
    }
    assert!(
        direct_loads + calls.len() >= 2,
        "expected both textureLod and biased texture reads on colortex4 (loads={direct_loads}, calls={})",
        calls.len()
    );
    assert!(
        saw_lod_1,
        "colortex4 textureLod(..., 1.0) must pass requested LOD 1.0 into mip level computation"
    );
    assert!(
        saw_bias_half,
        "colortex4 texture(..., 0.5) must pass requested bias 0.5 into mip level computation"
    );
}
