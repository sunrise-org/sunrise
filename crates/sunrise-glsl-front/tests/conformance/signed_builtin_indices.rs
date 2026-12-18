use naga::{BinaryOperator, Expression, Scalar, TypeInner};
use sunrise_glsl_front::diag::{DiagCode, Severity};
use sunrise_glsl_front::env::{Environment, GeometryFoldConfig, StageSource};
use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::pp::NoIncludes;
use sunrise_glsl_front::stage::StageKind;

use crate::common::{
    MINIMAL_CORE_FRAG, compat_env, compile_stages, compile_vf, gbuffers_env, shadow_env,
    validate_all_stages,
};

fn path_env(path: &str) -> Environment {
    match path {
        "composite" => compat_env(),
        "gbuffers" => gbuffers_env(),
        "shadow" => shadow_env(),
        _ => unreachable!(),
    }
}

fn compile_vertex_path(code: &str, path: &str) -> sunrise_glsl_front::result::CompiledProgram {
    let vert = format!("#version 450 core\n{code}\n");
    let compiled = compile_vf(
        &vert,
        MINIMAL_CORE_FRAG,
        &path_env(path),
        &Limits::default(),
    )
    .unwrap_or_else(|e| panic!("{path}: compile failed:\n{vert}\n{e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    compiled
}

#[test]
fn signed_ids_accept_signed_expressions_in_each_draw_path() {
    for path in ["composite", "gbuffers", "shadow"] {
        for id in ["gl_VertexID", "gl_InstanceID"] {
            for expression in [
                id.to_owned(),
                format!("{id} - 9"),
                format!("({id} - 9) / 2"),
                format!("({id} - 9) % 3"),
                format!("{id} >> 1"),
                format!("({id} & 3) - 4"),
                format!("{id} == 0 ? -1 : {id}"),
                format!("choose_type({id})"),
            ] {
                compile_vertex_path(
                    &format!(
                        "int signed_only(int x) {{ return x; }}\n\
                         int choose_type(int x) {{ return x; }}\n\
                         uint choose_type(uint x) {{ return x; }}\n\
                         void main() {{ gl_Position = vec4(float(signed_only({expression}))); }}"
                    ),
                    path,
                );
            }
        }
    }
}

fn check_arithmetic(
    compiled: &sunrise_glsl_front::result::CompiledProgram,
    name: &str,
    expected: Scalar,
) {
    let sm = &compiled.stages[&StageKind::Vertex];
    let module = &sm.module;
    let info = &sm.info;
    let (handle, function) = module
        .functions
        .iter()
        .find(|(_, f)| f.name.as_deref() == Some(name))
        .unwrap_or_else(|| panic!("missing function `{name}`"));
    let mut operations = Vec::new();
    for (_, expression) in function.expressions.iter() {
        if let Expression::Binary { op, left, .. } = *expression
            && matches!(
                op,
                BinaryOperator::Subtract
                    | BinaryOperator::Divide
                    | BinaryOperator::Modulo
                    | BinaryOperator::ShiftRight
            )
        {
            assert_eq!(
                info[handle][left].ty.inner_with(&module.types),
                &TypeInner::Scalar(expected),
                "{name}: {op:?} must use the authored integer type before the operation"
            );
            operations.push(op);
        }
    }
    for op in [
        BinaryOperator::Subtract,
        BinaryOperator::Divide,
        BinaryOperator::Modulo,
        BinaryOperator::ShiftRight,
    ] {
        assert!(
            operations.contains(&op),
            "missing exercised operation {op:?}"
        );
    }
}

#[test]
fn id_arithmetic_is_signed_before_operations_and_explicit_uint_stays_unsigned() {
    let code = "ivec3 signed_math() { return ivec3((gl_VertexID - 7) / 2, (gl_InstanceID - 5) % 3, gl_VertexID >> 1); }\n\
                uvec3 unsigned_math() { return uvec3((uint(gl_VertexID) - 7u) / 2u, (uint(gl_InstanceID) - 5u) % 3u, uint(gl_VertexID) >> 1); }\n\
                void main() { gl_Position = vec4(vec3(signed_math()) + vec3(unsigned_math()), 1.0); }";
    for path in ["composite", "gbuffers", "shadow"] {
        let compiled = compile_vertex_path(code, path);
        check_arithmetic(&compiled, "signed_math", Scalar::I32);
        check_arithmetic(&compiled, "unsigned_math", Scalar::U32);
    }
}

const FOLDED_GEOMETRY_VERTEX: &str = "#version 450 core\n\
    out float value;\n\
    int signed_only(int x) { return x; }\n\
    void main() { value = float(signed_only(gl_VertexID - 7) + signed_only(gl_InstanceID - 5)); gl_Position = vec4(0, 0, 0, 1); }\n";
const FOLDED_GEOMETRY_SH: &str = "#version 450 core\n\
    layout(triangles) in;\nlayout(triangle_strip, max_vertices = 3) out;\n\
    in float value[]; out float result;\n\
    void main() { for (int i = 0; i < 3; i++) { result = value[i]; gl_Position = gl_in[i].gl_Position; EmitVertex(); } EndPrimitive(); }\n";
const FOLDED_GEOMETRY_FRAG: &str = "#version 450 core\nin float result; layout(location = 0) out vec4 o_color; void main() { o_color = vec4(result); }\n";

fn folded_geometry_stages() -> [StageSource<'static>; 3] {
    [
        StageSource {
            stage: StageKind::Vertex,
            file: "geo.vsh",
            dir: "",
            source: FOLDED_GEOMETRY_VERTEX,
        },
        StageSource {
            stage: StageKind::Geometry,
            file: "geo.gsh",
            dir: "",
            source: FOLDED_GEOMETRY_SH,
        },
        StageSource {
            stage: StageKind::Fragment,
            file: "geo.fsh",
            dir: "",
            source: FOLDED_GEOMETRY_FRAG,
        },
    ]
}

#[test]
fn folded_geometry_keeps_source_vertex_ids_signed() {
    let env = Environment {
        geometry: Some(GeometryFoldConfig {
            source_instance_index: Some(0),
            ..GeometryFoldConfig::default()
        }),
        ..Environment::default()
    };
    let stages = folded_geometry_stages();
    let compiled = compile_stages(&stages, &env, &Limits::default(), &NoIncludes)
        .unwrap_or_else(|e| panic!("folded geometry compile failed: {e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    let gf = compiled
        .reflection
        .geometry_fold
        .as_ref()
        .expect("geometry_fold reflection");
    assert_eq!(gf.max_triangles, 1);
    let sm = &compiled.stages[&StageKind::Vertex];
    let has_signed_sub = sm
        .module
        .functions
        .iter()
        .map(|(h, f)| (f, &sm.info[h]))
        .chain(
            sm.module
                .entry_points
                .iter()
                .enumerate()
                .map(|(i, ep)| (&ep.function, sm.info.get_entry_point(i))),
        )
        .any(|(f, f_info)| {
            f.expressions.iter().any(|(_, expr)| {
                matches!(
                    *expr,
                    Expression::Binary {
                        op: BinaryOperator::Subtract,
                        left,
                        ..
                    } if f_info[left].ty.inner_with(&sm.module.types)
                        == &TypeInner::Scalar(Scalar::I32)
                )
            })
        });
    assert!(
        has_signed_sub,
        "folded vertex stage must keep signed i32 subtraction on gl_VertexID/gl_InstanceID"
    );
}

#[test]
fn folded_geometry_rejects_gl_instance_id_when_source_instance_index_is_none() {
    let env = Environment {
        geometry: Some(GeometryFoldConfig::default()),
        ..Environment::default()
    };
    let stages = folded_geometry_stages();
    let err = compile_stages(&stages, &env, &Limits::default(), &NoIncludes)
        .expect_err("gl_InstanceID without source_instance_index must fail under geometry folding");
    assert!(
        err.diagnostics.iter().any(|d| d.severity == Severity::Error
            && d.code == DiagCode::UnsupportedFeature
            && d.file == "geo.vsh"
            && d.line == 4
            && d.message.contains("gl_InstanceID")),
        "{:?}",
        err.diagnostics
    );
}
