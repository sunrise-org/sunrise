use sunrise_glsl_front::diag::DiagCode;
use sunrise_glsl_front::env::Environment;
use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::stage::StageKind;

use crate::common::{compile_single, validate_all_stages};

fn compile_frag(
    source: &str,
) -> Result<sunrise_glsl_front::result::CompiledProgram, sunrise_glsl_front::result::CompileError> {
    compile_single(
        StageKind::Fragment,
        "overloads.fsh",
        source,
        &Environment::default(),
        &Limits::default(),
    )
}

fn find_ge_scalar_kind(module: &naga::Module, info: &naga::valid::ModuleInfo) -> naga::ScalarKind {
    let check_fn = |f: &naga::Function, f_info: &naga::valid::FunctionInfo| {
        f.expressions.iter().find_map(|(_, e)| {
            if let naga::Expression::Binary {
                op: naga::BinaryOperator::GreaterEqual,
                left,
                right,
            } = *e
            {
                let lt = f_info[left].ty.inner_with(&module.types);
                let rt = f_info[right].ty.inner_with(&module.types);
                assert_eq!(lt, rt, "comparison operands must match type");
                let kind = match *lt {
                    naga::TypeInner::Vector { scalar, .. } | naga::TypeInner::Scalar(scalar) => {
                        scalar.kind
                    }
                    ref other => panic!("unexpected >= operand type: {other:?}"),
                };
                Some(kind)
            } else {
                None
            }
        })
    };
    for (handle, f) in module.functions.iter() {
        if let Some(kind) = check_fn(f, &info[handle]) {
            return kind;
        }
    }
    for (idx, ep) in module.entry_points.iter().enumerate() {
        if let Some(kind) = check_fn(&ep.function, info.get_entry_point(idx)) {
            return kind;
        }
    }
    panic!("no GreaterEqual comparison found in module");
}

#[test]
fn ivec_against_uvec_compares_as_uint() {
    let source = "#version 450\nlayout(location = 0) out vec4 color;\nvoid main() {\n\
        ivec3 a = ivec3(gl_FragCoord.xyz); uvec3 b = uvec3(gl_FragCoord.yzx);\n\
        color = vec4(vec3(greaterThanEqual(a, b)), 1.0);\n}\n";
    let compiled = compile_frag(source).unwrap_or_else(|e| panic!("compile failed: {e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    let sm = &compiled.stages[&StageKind::Fragment];
    assert_eq!(
        find_ge_scalar_kind(&sm.module, &sm.info),
        naga::ScalarKind::Uint
    );
}

#[test]
fn equally_ranked_conversions_stay_ambiguous() {
    let source = "#version 450\nlayout(location = 0) out vec4 color;\n\
        float f(float a) { return a; }\nfloat f(uint a) { return 1.0; }\n\
        void main() { color = vec4(f(1)); }\n";
    let err = compile_frag(source).expect_err("f(1) must be ambiguous between float and uint");
    assert!(
        err.diagnostics
            .iter()
            .any(|d| d.code == DiagCode::AmbiguousOverload),
        "{:?}",
        err.diagnostics
    );
}
