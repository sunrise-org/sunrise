use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::stage::StageKind;

use crate::common::{
    array_dimensions, compile_vf, find_local_var, gbuffers_env, validate_all_stages,
};

const VERT: &str = "#version 120\nvarying vec2 texcoord;\nvoid main() {\n\
    gl_Position = ftransform();\ntexcoord = gl_MultiTexCoord0.xy;\n}\n";

fn compile_terrain(
    fragment: &str,
) -> Result<sunrise_glsl_front::result::CompiledProgram, sunrise_glsl_front::result::CompileError> {
    compile_vf(VERT, fragment, &gbuffers_env(), &Limits::default())
}

#[track_caller]
fn assert_terrain_compiles(fragment: &str) -> naga::Module {
    let compiled = compile_terrain(fragment)
        .unwrap_or_else(|e| panic!("compile failed for:\n{fragment}\n{e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    compiled.stages[&StageKind::Fragment].module.clone()
}

#[test]
fn global_constant_zero_division_compiles() {
    assert_terrain_compiles(
        "#version 120\n/* DRAWBUFFERS:0 */\nconst float audit = -1.0 / 0.0;\n\
         void main() { gl_FragData[0] = vec4(audit); }\n",
    );
}

#[test]
fn nonconstant_zero_division_control_compiles() {
    assert_terrain_compiles(
        "#version 120\n/* DRAWBUFFERS:0 */\nfloat audit = -1.0 / 0.0;\n\
         void main() { gl_FragData[0] = vec4(audit); }\n",
    );
}

#[test]
fn finite_constant_division_control_compiles() {
    assert_terrain_compiles(
        "#version 120\n/* DRAWBUFFERS:0 */\nconst float audit = -1.0 / 2.0;\n\
         void main() { gl_FragData[0] = vec4(audit); }\n",
    );
}

#[test]
fn macro_expanded_zero_division_compiles() {
    assert_terrain_compiles(
        "#version 120\n#define AUDIT_ZERO 0.0\n\
         const float audit = -1.0 / AUDIT_ZERO;\n\
         void main() { gl_FragData[0] = vec4(audit); }\n",
    );
}

#[test]
fn dependent_constants_and_vector_constructor_compile() {
    assert_terrain_compiles(
        "#version 120\nconst float audit = -1.0 / 0.0, copy = audit;\n\
         const vec2 pair = vec2(copy, audit);\n\
         void main() { gl_FragData[0] = vec4(pair, copy, audit); }\n",
    );
}

#[test]
fn affected_array_constant_compiles() {
    assert_terrain_compiles(
        "#version 330 compatibility\nconst float audit[2] = float[2](-1.0 / 0.0, 0.25);\n\
         const float copy = audit[0];\n\
         void main() { gl_FragData[0] = vec4(copy, audit[1], 0.0, 1.0); }\n",
    );
}

#[test]
fn finite_comma_declarators_remain_array_size_constants() {
    for declaration in [
        "const float count = 2.0, audit = -1.0 / 0.0;",
        "const float audit = -1.0 / 0.0, count = 2.0;",
        "const float first = 1.0, audit = -1.0 / 0.0, count = first + 1.0;",
    ] {
        assert_terrain_compiles(&format!(
            "#version 330 compatibility\n{declaration}\nfloat values[int(count)];\n\
             void main() {{ values[1] = 0.25; gl_FragData[0] = vec4(values[1], audit, 0.0, 1.0); }}\n",
        ));
    }
}

#[test]
fn finite_local_and_global_constant_only_contexts_remain_valid() {
    assert_terrain_compiles(
        "#version 330 compatibility\nconst int choice = 2;\nfloat values[choice];\nconst float audit = -1.0 / 0.0;\n\
         void main() { const int audit = choice; const int count = audit;\n\
         values[1] = float(count); switch (choice) { case choice: gl_FragData[0] = vec4(values[1]); break;\n\
         default: gl_FragData[0] = vec4(1.0); } }\n",
    );
}

#[test]
fn lowered_multidimensional_array_preserves_its_type() {
    for declaration in [
        "float audit[2][1]",
        "float[2][1] audit",
        "float[1] audit[2]",
    ] {
        for denominator in ["2.0", "0.0"] {
            let module = assert_terrain_compiles(&format!(
                "#version 430 compatibility\nconst {declaration} = float[2][1](float[1](-1.0 / {denominator}), float[1](0.25));\n\
                 void main() {{ float probe_outer[audit.length()]; float probe_inner[audit[0].length()];\n\
                 probe_outer[0] = audit[1][0]; probe_inner[0] = 0.0;\n\
                 gl_FragData[0] = vec4(probe_outer[0] + probe_inner[0]); }}\n",
            ));
            let outer = find_local_var(&module, "probe_outer").expect("probe_outer");
            let inner = find_local_var(&module, "probe_inner").expect("probe_inner");
            assert_eq!(array_dimensions(&module, outer.ty), [2]);
            assert_eq!(array_dimensions(&module, inner.ty), [1]);
        }
    }
}

#[test]
fn local_scalar_shadow_does_not_gain_array_length() {
    assert!(
        compile_terrain(
            "#version 330 compatibility\nconst float audit[2] = float[2](-1.0 / 0.0, 0.25);\n\
             void main() { float audit = 1.0; gl_FragData[0] = vec4(audit.length()); }\n",
        )
        .is_err(),
        "a scalar has no array length"
    );
}

#[test]
fn member_name_does_not_create_a_global_dependency() {
    assert_terrain_compiles(
        "#version 330 compatibility\nstruct S { float audit; };\nconst float audit = -1.0 / 0.0;\n\
         const S fixed_s = S(2.0);\nconst float count = fixed_s.audit;\nfloat values[int(count)];\n\
         void main() { values[1] = 0.25; gl_FragData[0] = vec4(values[1], audit, 0.0, 1.0); }\n",
    );
}

#[test]
fn array_length_of_lowered_constant_stays_constant() {
    assert_terrain_compiles(
        "#version 330 compatibility\nconst float audit[2] = float[2](-1.0 / 0.0, 0.25);\n\
         const int count = audit.length();\nfloat values[count];\n\
         void main() { values[1] = 0.5; gl_FragData[0] = vec4(values[1], audit[1], 0.0, 1.0); }\n",
    );
}

#[test]
fn named_array_dimension_and_direct_length_preserve_the_type() {
    let module = assert_terrain_compiles(
        "#version 330 compatibility\nconst int count = 2;\n\
         const float audit[count] = float[count](-1.0 / 0.0, 0.25);\n\
         float scratch[audit.length()][1];\n\
         void main() { scratch[1][0] = audit[1]; gl_FragData[0] = vec4(scratch[1][0]); }\n",
    );
    let (_, variable) = module
        .global_variables
        .iter()
        .find(|(_, variable)| variable.name.as_deref() == Some("scratch"))
        .expect("scratch global");
    assert_eq!(array_dimensions(&module, variable.ty), [2, 1]);
}

#[test]
fn local_constant_read_of_lowered_global_compiles() {
    assert_terrain_compiles(
        "#version 120\nconst float audit = -1.0 / 0.0;\n\
         void main() { const float copy = audit; gl_FragData[0] = vec4(copy); }\n",
    );
}

#[test]
fn unrelated_nonconstant_user_call_still_reports_an_error() {
    assert!(
        compile_terrain(
            "#version 120\nfloat invalid(float x) { return x; }\n\
             const float audit = invalid(1.0);\nvoid main() { gl_FragData[0] = vec4(audit); }\n",
        )
        .is_err(),
        "a user call is not a constant expression"
    );
}

#[test]
fn dependent_global_initializers_store_in_file_order() {
    let module = assert_terrain_compiles(
        "#version 120\nconst float first = -1.0 / 0.0;\n\
         const float second = first, third = second;\n\
         void main() { gl_FragData[0] = vec4(third); }\n",
    );
    fn stores(
        module: &naga::Module,
        f: &naga::Function,
        body: &naga::Block,
        out: &mut Vec<String>,
    ) {
        for statement in body {
            match statement {
                naga::Statement::Store { pointer, .. } => {
                    if let naga::Expression::GlobalVariable(global) = f.expressions[*pointer]
                        && let Some(name) = &module.global_variables[global].name
                        && matches!(name.as_str(), "first" | "second" | "third")
                    {
                        out.push(name.clone());
                    }
                }
                naga::Statement::Call { function, .. } => {
                    let callee = &module.functions[*function];
                    stores(module, callee, &callee.body, out);
                }
                naga::Statement::Block(block) => stores(module, f, block, out),
                naga::Statement::If { accept, reject, .. } => {
                    stores(module, f, accept, out);
                    stores(module, f, reject, out);
                }
                _ => {}
            }
        }
    }
    let entry = &module.entry_points[0].function;
    let mut names = Vec::new();
    stores(&module, entry, &entry.body, &mut names);
    assert_eq!(names, ["first", "second", "third"]);
}

#[test]
fn array_length_uses_declaration_scope() {
    for denominator in ["2.0", "0.0"] {
        let module = assert_terrain_compiles(&format!(
            "#version 330 compatibility\nconst int count = 2;\nconst float audit[count] = float[count](-1.0 / {denominator}, 0.25);\n\
             int query_length() {{ int count = 3; const int n = audit.length(); float probe[n]; probe[0] = float(count); return int(probe[0]) + n; }}\n\
             void main() {{ gl_FragData[0] = vec4(float(query_length()), audit[1], 0.0, 1.0); }}\n",
        ));
        let probe = find_local_var(&module, "probe").expect("probe local");
        assert_eq!(array_dimensions(&module, probe.ty), [2]);
    }
}

#[test]
fn sized_parameter_length_stays_constant_for_a_lowered_global_argument() {
    for parameter in ["values", "audit"] {
        let module = assert_terrain_compiles(&format!(
            "#version 330 compatibility\nconst float audit[3] = float[3](-1.0 / 0.0, 0.25, 0.5);\n\
             int query(const float {parameter}[3]) {{ float probe[{parameter}.length()]; probe[0] = 0.0; return {parameter}.length() + int(probe[0]); }}\n\
             void main() {{ gl_FragData[0] = vec4(float(query(audit)), audit[1], 0.0, 1.0); }}\n",
        ));
        let probe = find_local_var(&module, "probe").expect("probe local");
        assert_eq!(array_dimensions(&module, probe.ty), [3]);
    }
}
