use sunrise_glsl_front::diag::DiagCode;
use sunrise_glsl_front::env::Environment;
use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::result::CompiledProgram;
use sunrise_glsl_front::stage::StageKind;

use crate::common::{compile_single, validate_all_stages};

fn compile_and_validate(source: &str) -> CompiledProgram {
    let compiled = compile_single(
        StageKind::Compute,
        "image_atomics.csh",
        source,
        &Environment::default(),
        &Limits::default(),
    )
    .unwrap_or_else(|e| panic!("compile failed for:\n{source}\n{e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::TEXTURE_ATOMIC);
    compiled
}

#[test]
fn test_and_set_image_atomic_or_2d_3d_2darray() {
    compile_and_validate(
        "#version 450 core\n\
         layout(local_size_x = 1) in;\n\
         layout(binding = 0, r32ui) uniform uimage2D img2d;\n\
         layout(binding = 1, r32ui) uniform uimage3D img3d;\n\
         layout(binding = 2, r32ui) uniform uimage2DArray img2da;\n\
         layout(std430, binding = 3) buffer Out { uint hits[3]; };\n\
         void main() {\n\
             ivec2 p2 = ivec2(gl_GlobalInvocationID.xy);\n\
             ivec3 p3 = ivec3(gl_GlobalInvocationID.xyz);\n\
             uint bit = 1u << (gl_LocalInvocationIndex & 31u);\n\
             if ((imageAtomicOr(img2d, p2, bit) & bit) == 0u) {\n\
                 hits[0] = 1u;\n\
             }\n\
             if ((imageAtomicOr(img3d, p3, bit) & bit) == 0u) {\n\
                 hits[1] = 1u;\n\
             }\n\
             if ((imageAtomicOr(img2da, p3, bit) & bit) == 0u) {\n\
                 hits[2] = 1u;\n\
             }\n\
         }\n",
    );
}

#[test]
fn signed_and_unsigned_all_value_ops_and_discarded_exchange() {
    compile_and_validate(
        "#version 450 core\n\
         layout(local_size_x = 1) in;\n\
         layout(binding = 0, r32ui) uniform uimage2D uimg;\n\
         layout(binding = 1, r32i) uniform iimage2D iimg;\n\
         layout(std430, binding = 2) buffer Out { uint uacc; int iacc; };\n\
         void main() {\n\
             ivec2 p = ivec2(gl_GlobalInvocationID.xy);\n\
             uint u = imageAtomicAdd(uimg, p, 1u);\n\
             u += imageAtomicMin(uimg, p, 2u);\n\
             u += imageAtomicMax(uimg, p, 3u);\n\
             u += imageAtomicAnd(uimg, p, 7u);\n\
             u += imageAtomicOr(uimg, p, 8u);\n\
             u += imageAtomicXor(uimg, p, 4u);\n\
             u += imageAtomicExchange(uimg, p, 9u);\n\
             imageAtomicExchange(uimg, p, 10u);\n\
             imageAtomicAdd(uimg, p, 1u);\n\
             uacc = u;\n\
             int i = imageAtomicAdd(iimg, p, 1);\n\
             i += imageAtomicMin(iimg, p, -2);\n\
             i += imageAtomicMax(iimg, p, 3);\n\
             i += imageAtomicAnd(iimg, p, 7);\n\
             i += imageAtomicOr(iimg, p, 8);\n\
             i += imageAtomicXor(iimg, p, 4);\n\
             i += imageAtomicExchange(iimg, p, -5);\n\
             imageAtomicExchange(iimg, p, 0);\n\
             iacc = i;\n\
         }\n",
    );
}

#[test]
fn conditional_handle_and_image_param_value_dispatch() {
    compile_and_validate(
        "#version 450 core\n\
         layout(local_size_x = 1) in;\n\
         layout(binding = 0, r32ui) uniform uimage2D imgA;\n\
         layout(binding = 1, r32ui) uniform uimage2D imgB;\n\
         layout(std430, binding = 2) buffer Out { uint out_v[3]; };\n\
         uint set_bit(layout(r32ui) uimage2D target, ivec2 p, uint bit) {\n\
             return imageAtomicOr(target, p, bit);\n\
         }\n\
         void main() {\n\
             ivec2 p = ivec2(gl_GlobalInvocationID.xy);\n\
             bool pick = (gl_GlobalInvocationID.x & 1u) == 0u;\n\
             uint bit = 1u;\n\
             if ((imageAtomicOr(pick ? imgA : imgB, p, bit) & bit) == 0u) {\n\
                 out_v[0] = 1u;\n\
             }\n\
             out_v[1] = set_bit(imgA, p, bit);\n\
             out_v[2] = set_bit(pick ? imgA : imgB, p, bit);\n\
         }\n",
    );
}

#[test]
fn conditional_arrayed_atomic_evaluates_operands_once_in_order() {
    let compiled = compile_and_validate(
        "#version 450 core
layout(local_size_x = 1) in;
layout(binding = 0, r32ui) uniform uimage2DArray imgA;
layout(binding = 1, r32ui) uniform uimage2DArray imgB;
layout(std430, binding = 2) buffer Out { uint trace; uint hit; };

bool pick_image() {
    trace = trace * 10u + 1u;
    return (gl_GlobalInvocationID.x & 1u) == 0u;
}
ivec3 next_coord() {
    trace = trace * 10u + 2u;
    return ivec3(2, 3, 4);
}
uint next_value() {
    trace = trace * 10u + 3u;
    return 8u;
}
bool run_atomic() {
    return gl_GlobalInvocationID.x != 0u &&
           imageAtomicOr(pick_image() ? imgA : imgB, next_coord(), next_value()) == 0u;
}
void main() {
    hit = run_atomic() ? 1u : 0u;
}
",
    );
    let module = &compiled.stages[&StageKind::Compute].module;
    let run = module
        .functions
        .iter()
        .map(|(_, function)| function)
        .find(|function| function.name.as_deref() == Some("run_atomic"))
        .expect("run_atomic function");

    let mut body = Vec::new();
    collect_statements(&run.body, &mut body);
    let (accept, reject) = body
        .iter()
        .find_map(|stmt| match stmt {
            naga::Statement::If { accept, reject, .. } => Some((accept, reject)),
            _ => None,
        })
        .expect("short-circuit branch");
    let calls: Vec<_> = accept
        .iter()
        .filter_map(|stmt| match stmt {
            naga::Statement::Call {
                function,
                arguments,
                result: Some(result),
            } => Some((*function, arguments.as_slice(), *result)),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 4, "three operand calls followed by dispatch");
    assert_eq!(
        body.iter()
            .filter(|stmt| matches!(stmt, naga::Statement::Call { .. }))
            .count(),
        calls.len(),
        "all calls must be in the short-circuit accept block"
    );
    assert!(
        !body
            .iter()
            .any(|stmt| matches!(stmt, naga::Statement::ImageAtomic { .. }))
    );
    assert!(reject.is_empty(), "a false left operand skips evaluation");
    for ((function, _, _), name) in calls.iter().zip(["pick_image", "next_coord", "next_value"]) {
        assert_eq!(module.functions[*function].name.as_deref(), Some(name));
    }

    let (dispatch, args, _) = calls[3];
    let [selector, position, data] = args else {
        panic!("expected selector, unsplit coordinate and data arguments, got {args:?}");
    };
    assert!(matches!(
        run.expressions[*selector],
        naga::Expression::Select { condition, .. } if condition == calls[0].2
    ));
    assert_eq!(*position, calls[1].2);
    assert_eq!(*data, calls[2].2);

    let helper = &module.functions[dispatch];
    let (choose_a, choose_b) = helper
        .body
        .iter()
        .find_map(|stmt| match stmt {
            naga::Statement::If { accept, reject, .. } => Some((accept, reject)),
            _ => None,
        })
        .expect("image selection in dispatch helper");
    let mut helper_body = Vec::new();
    collect_statements(&helper.body, &mut helper_body);
    assert_eq!(
        helper_body
            .iter()
            .filter(|stmt| matches!(stmt, naga::Statement::ImageAtomic { .. }))
            .count(),
        2,
        "one atomic per image branch"
    );
    assert!(
        !helper_body
            .iter()
            .any(|stmt| matches!(stmt, naga::Statement::Call { .. }))
    );
    for (branch, name) in [(choose_a, "imgA"), (choose_b, "imgB")] {
        let Some(naga::Statement::ImageAtomic {
            image,
            coordinate,
            array_index: Some(layer),
            fun: naga::AtomicFunction::InclusiveOr,
            value,
            result: Some(_),
        }) = branch
            .iter()
            .find(|stmt| matches!(stmt, naga::Statement::ImageAtomic { .. }))
        else {
            panic!("expected a value-producing arrayed image atomic for {name}");
        };
        let naga::Expression::GlobalVariable(target) = helper.expressions[*image] else {
            panic!("expected a concrete image in the selected branch");
        };
        assert_eq!(module.global_variables[target].name.as_deref(), Some(name));
        let naga::Expression::Swizzle {
            size: naga::VectorSize::Bi,
            vector,
            pattern,
        } = helper.expressions[*coordinate]
        else {
            panic!("expected xy projection of the coordinate parameter");
        };
        assert_eq!(
            pattern[..2],
            [naga::SwizzleComponent::X, naga::SwizzleComponent::Y]
        );
        assert!(matches!(
            helper.expressions[*layer],
            naga::Expression::AccessIndex { base, index: 2 } if base == vector
        ));
        assert!(reads_argument(helper, vector, 1));
        assert!(reads_argument(helper, *value, 2));
    }
}

fn collect_statements<'a>(block: &'a naga::Block, out: &mut Vec<&'a naga::Statement>) {
    for stmt in block {
        out.push(stmt);
        match stmt {
            naga::Statement::Block(inner) => collect_statements(inner, out),
            naga::Statement::If { accept, reject, .. } => {
                collect_statements(accept, out);
                collect_statements(reject, out);
            }
            naga::Statement::Switch { cases, .. } => {
                for case in cases {
                    collect_statements(&case.body, out);
                }
            }
            naga::Statement::Loop {
                body, continuing, ..
            } => {
                collect_statements(body, out);
                collect_statements(continuing, out);
            }
            _ => {}
        }
    }
}

fn reads_argument(
    function: &naga::Function,
    expr: naga::Handle<naga::Expression>,
    index: u32,
) -> bool {
    match function.expressions[expr] {
        naga::Expression::FunctionArgument(actual) => actual == index,
        naga::Expression::Load { pointer } => {
            let naga::Expression::LocalVariable(local) = function.expressions[pointer] else {
                return false;
            };
            function.body.iter().any(|stmt| {
                let naga::Statement::Store { pointer, value } = stmt else {
                    return false;
                };
                matches!(
                    function.expressions[*pointer],
                    naga::Expression::LocalVariable(dst) if dst == local
                ) && matches!(
                    function.expressions[*value],
                    naga::Expression::FunctionArgument(actual) if actual == index
                )
            })
        }
        _ => false,
    }
}

#[test]
fn image_atomic_comp_swap_rejected_as_unsupported_feature() {
    let source = "\
#version 450 core
layout(local_size_x = 1) in;
layout(binding = 0, r32ui) uniform uimage2D img;
layout(std430, binding = 1) buffer Out { uint prev; };
void main() {
    ivec2 p = ivec2(gl_GlobalInvocationID.xy);
    prev = imageAtomicCompSwap(img, p, 0u, 1u);
}
";
    assert_unsupported_atomic_at(
        source,
        "cas.csh",
        7,
        &[
            "compare-and-swap",
            "imageAtomicCompSwap",
            "Naga Statement::ImageAtomic",
        ],
    );
}

#[test]
fn cube_image_atomic_reports_unsupported_at_call() {
    let source = "\
#version 450 core
layout(local_size_x = 1) in;
layout(binding = 0, r32ui) uniform uimageCube img;
void main() {
    imageAtomicAdd(img, ivec3(0, 0, 2), 1u);
}
";
    assert_unsupported_atomic_at(
        source,
        "cube.csh",
        5,
        &["cube", "Naga Statement::ImageAtomic"],
    );
}

#[test]
fn arrayed_multisample_image_atomic_reports_unsupported_at_call() {
    let source = "\
#version 450 core
layout(local_size_x = 1) in;
layout(binding = 0, r32ui) uniform uimage2DMSArray img;
void main() {
    imageAtomicCompSwap(img, ivec3(0, 0, 2), 3, 4u, 5u);
}
";
    assert_unsupported_atomic_at(source, "multisample.csh", 5, &["multisampled"]);
}

fn assert_unsupported_atomic_at(source: &str, file: &str, line: u32, message_parts: &[&str]) {
    let err = compile_single(
        StageKind::Compute,
        file,
        source,
        &Environment::default(),
        &Limits::default(),
    )
    .expect_err("image atomic must fail with UnsupportedFeature");
    assert!(
        err.diagnostics.iter().any(|d| {
            d.code == DiagCode::UnsupportedFeature
                && d.file == file
                && d.line == line
                && message_parts.iter().all(|part| d.message.contains(*part))
        }),
        "expected UnsupportedFeature with {message_parts:?} at {file}:{line}, got: {err}"
    );
}
