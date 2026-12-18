use sunrise_glsl_front::diag::DiagCode;
use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::stage::StageKind;

use crate::common::{
    MINIMAL_COMPAT_VERT, compat_env, compile_vf, local_array_sizes, validate_all_stages,
};

fn compile_frag(
    body: &str,
) -> Result<sunrise_glsl_front::result::CompiledProgram, sunrise_glsl_front::result::CompileError> {
    let frag = format!("#version 330 compatibility\n{body}\n");
    compile_vf(
        MINIMAL_COMPAT_VERT,
        &frag,
        &compat_env(),
        &Limits::default(),
    )
}

fn compile_frag_ok(body: &str) -> naga::Module {
    let compiled =
        compile_frag(body).unwrap_or_else(|e| panic!("compile failed for:\n{body}\n{e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    compiled.stages[&StageKind::Fragment].module.clone()
}

fn collect_case_labels(block: &naga::Block, out: &mut Vec<naga::SwitchValue>) {
    for stmt in block {
        match stmt {
            naga::Statement::Switch { cases, .. } => {
                for case in cases {
                    out.push(case.value);
                    collect_case_labels(&case.body, out);
                }
            }
            naga::Statement::Block(b) => collect_case_labels(b, out),
            naga::Statement::If { accept, reject, .. } => {
                collect_case_labels(accept, out);
                collect_case_labels(reject, out);
            }
            naga::Statement::Loop {
                body, continuing, ..
            } => {
                collect_case_labels(body, out);
                collect_case_labels(continuing, out);
            }
            _ => {}
        }
    }
}

fn case_labels(module: &naga::Module) -> Vec<naga::SwitchValue> {
    let mut out = Vec::new();
    for (_, f) in module.functions.iter() {
        collect_case_labels(&f.body, &mut out);
    }
    for ep in &module.entry_points {
        collect_case_labels(&ep.function.body, &mut out);
    }
    out
}

#[test]
fn a_const_local_sizes_arrays_where_it_is_the_innermost_name() {
    let module = compile_frag_ok(
        "const int n = 2;\n\
         void main() {\n\
         const int n = 5;\n\
         float a[n];\n\
         a[0] = 1.0;\n\
         const int m = 3;\n\
         float s = a[0];\n\
         {\n\
         const int m = 7;\n\
         float b[m];\n\
         b[0] = 2.0;\n\
         s += b[0];\n\
         }\n\
         const int k = m + 1;\n\
         float c[k] = float[k](1.0, 2.0, 3.0, 4.0);\n\
         gl_FragColor = vec4(s + c[3]);\n\
         }\n",
    );
    assert_eq!(local_array_sizes(&module), [5, 7, 4]);
}

#[test]
fn a_const_local_labels_a_case() {
    let module = compile_frag_ok(
        "uniform int pick;\n\
         void main() {\n\
         const int three = 3;\n\
         float v = 0.0;\n\
         switch (pick) {\n\
         case three: v = 1.0; break;\n\
         default: v = 0.5; break;\n\
         }\n\
         gl_FragColor = vec4(v);\n\
         }\n",
    );
    assert_eq!(
        case_labels(&module),
        [naga::SwitchValue::I32(3), naga::SwitchValue::Default]
    );
}

fn nested(body: &str) -> [naga::Module; 2] {
    let local = format!(
        "uniform int pick;\nvoid main() {{\nconst int n = 3;\n{body}gl_FragColor = vec4(1.0);\n}}\n"
    );
    let shadowing = format!("const int n = 2;\n{local}");
    [local, shadowing].map(|src| compile_frag_ok(&src))
}

#[test]
fn a_constructor_in_an_array_size_is_sized_by_the_const_local() {
    for module in nested("float a[int[n](4, 5, 6)[2]];\na[0] = 1.0;\n") {
        assert_eq!(local_array_sizes(&module), [6]);
    }
}

#[test]
fn a_constructor_in_a_case_label_is_sized_by_the_const_local() {
    for module in nested("switch (pick) {\ncase int[n](7, 8, 9)[1]: break;\ndefault: break;\n}\n") {
        assert_eq!(
            case_labels(&module),
            [naga::SwitchValue::I32(8), naga::SwitchValue::Default]
        );
    }
}

fn assert_global_after(inner: &str, labels_before: &[naga::SwitchValue]) {
    let module = compile_frag_ok(&format!(
        "uniform int pick;\nconst int n = 3;\nvoid main() {{\nfloat s = 0.0;\n{inner}\nfloat a[n];\n\
         a[0] = s;\nswitch (pick) {{ case n: a[0] = 1.0; break; default: break; }}\n\
         gl_FragColor = vec4(a[0]);\n}}\n"
    ));
    assert_eq!(local_array_sizes(&module), [3], "{inner}");
    let mut labels = labels_before.to_vec();
    labels.extend([naga::SwitchValue::I32(3), naga::SwitchValue::Default]);
    assert_eq!(case_labels(&module), labels, "{inner}");
}

#[test]
fn a_const_local_in_a_switch_body_ends_with_the_switch() {
    assert_global_after(
        "switch (pick) { default: const int n = 2; s = float(n); break; }",
        &[naga::SwitchValue::Default],
    );
}

#[test]
fn a_const_local_in_an_unbraced_if_ends_with_it() {
    assert_global_after("if (pick == 1) const int n = 2;", &[]);
}

#[test]
fn a_const_local_in_an_unbraced_else_ends_with_it() {
    assert_global_after("if (pick == 1) s = 1.0; else const int n = 2;", &[]);
}

#[test]
fn a_const_local_in_an_unbraced_while_ends_with_it() {
    assert_global_after("while (pick > 9) const int n = 2;", &[]);
}

#[test]
fn a_const_local_in_an_unbraced_do_ends_with_it() {
    assert_global_after("do const int n = 2; while (pick > 9);", &[]);
}

#[test]
fn a_do_bodys_name_is_not_in_scope_in_its_condition() {
    // GLSL 4.60 §4.2.2 scopes the do-while body apart from the condition; the old test pinned naga's legacy leak.
    let err = compile_frag(
        "void main() {\nfloat s = 0.0;\ndo int x = 1; while (x < 3);\ngl_FragColor = vec4(s);\n}\n",
    )
    .expect_err("unbraced do body name must not leak into while condition");
    assert!(
        err.diagnostics
            .iter()
            .any(|d| d.code == DiagCode::UndeclaredIdentifier && d.line == 4),
        "{:?}",
        err.diagnostics
    );
    compile_frag_ok(
        "void main() {\nint x = 0;\ndo int x = 1; while (x < 0);\ngl_FragColor = vec4(float(x));\n}\n",
    );
}

#[test]
fn an_if_statements_name_is_not_in_its_else() {
    let module = compile_frag_ok(
        "uniform int pick;\nconst int n = 3;\nvoid main() {\nfloat s = 0.0;\n\
         if (pick == 1) const int n = 2; else { float b[n]; b[0] = 1.0; s = b[0]; }\n\
         gl_FragColor = vec4(s);\n}\n",
    );
    assert_eq!(local_array_sizes(&module), [3]);
}

#[test]
fn a_for_conditions_name_is_in_its_body() {
    compile_frag_ok(
        "void main() {\nfloat s = 0.0;\n\
         for (int i = 0; bool go = i < 1; i++) s += go ? 1.0 : 0.0;\n\
         gl_FragColor = vec4(s);\n}\n",
    );
}

#[test]
fn a_const_local_in_a_for_or_a_block_ends_with_it() {
    assert_global_after("for (int i = 0; i < 1; i++) const int n = 2;", &[]);
    assert_global_after("for (const int n = 2; pick > 9;) s = 1.0;", &[]);
    assert_global_after("{ const int n = 2; s = float(n); }", &[]);
}

#[test]
fn a_const_local_in_one_case_is_in_scope_in_the_next() {
    let module = compile_frag_ok(
        "uniform int pick;\nvoid main() {\nfloat s = 0.0;\nswitch (pick) {\n\
         case 0: const int k = 4; s = float(k); break;\n\
         default: float b[k]; b[0] = 1.0; s = b[0]; break;\n}\n\
         gl_FragColor = vec4(s);\n}\n",
    );
    assert_eq!(local_array_sizes(&module), [4]);
}

#[test]
fn names_that_are_not_constant_expressions_still_size_nothing() {
    let from_uniform = "uniform float k;\nvoid main() { const int n = int(k); float a[n]; a[0] = 1.0; gl_FragColor = vec4(a[0]); }\n";
    let other_function = "float f() { const int n = 4; return float(n); }\nvoid main() { float a[n]; a[0] = f(); gl_FragColor = vec4(a[0]); }\n";
    assert!(compile_frag(from_uniform).is_err());
    assert!(compile_frag(other_function).is_err());
}

#[test]
fn a_120_fragment_sized_by_a_const_local_compiles() {
    let frag = "#version 120\nvoid main() {\n    const int samples = 4;\n    float w[samples];\n    \
        for (int i = 0; i < samples; i++) w[i] = 0.25;\n    \
        gl_FragData[0] = vec4(w[0] + w[3]);\n}\n";
    let compiled = compile_vf(
        "#version 120\nvoid main() { gl_Position = ftransform(); }\n",
        frag,
        &compat_env(),
        &Limits::default(),
    )
    .unwrap_or_else(|e| panic!("compile failed: {e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    assert_eq!(
        local_array_sizes(&compiled.stages[&StageKind::Fragment].module),
        [4]
    );
}

fn sized_by(decls: &str, locals: &str, size: &str) -> Vec<u32> {
    let source = format!(
        "{decls}\nvoid main() {{\n{locals}\nfloat a[{size}];\na[0] = 1.0;\n\
         gl_FragColor = vec4(a[0]);\n}}\n"
    );
    local_array_sizes(&compile_frag_ok(&source))
}

const SIZED_GLOBALS: &str = "uniform float u9[9];\nuniform vec2 v11[11];\n\
                             const int g2[2] = int[2](20, 21);\n";

#[test]
fn length_of_a_global_const_array_sizes_an_array() {
    let decls = "const float g[4] = float[4](1.0, 2.0, 3.0, 4.0);";
    assert_eq!(sized_by(decls, "", "g.length()"), [4]);
    let decls = format!("{SIZED_GLOBALS}{decls}");
    assert_eq!(sized_by(&decls, "", "g.length()"), [4]);
}

#[test]
fn length_of_a_local_const_array_sizes_an_array() {
    let locals = "const float l[3] = float[3](1.0, 2.0, 3.0);";
    assert_eq!(sized_by("", locals, "l.length()"), [3]);
    assert_eq!(sized_by(SIZED_GLOBALS, locals, "l.length()"), [3]);
}

#[test]
fn length_of_an_element_of_a_const_array_of_arrays_sizes_an_array() {
    let global = "const float gm[2][5] = float[2][5](float[5](1.0, 2.0, 3.0, 4.0, 5.0), \
                  float[5](6.0, 7.0, 8.0, 9.0, 10.0));";
    assert_eq!(
        sized_by(&format!("{SIZED_GLOBALS}{global}"), "", "gm[1].length()"),
        [5]
    );
    let local = "const float lm[2][6] = float[2][6](float[6](1.0, 2.0, 3.0, 4.0, 5.0, 6.0), \
                 float[6](7.0, 8.0, 9.0, 10.0, 11.0, 12.0));";
    assert_eq!(sized_by(SIZED_GLOBALS, local, "lm[0].length()"), [6]);
}

#[test]
fn length_of_a_member_of_a_const_struct_sizes_an_array() {
    let decls = format!(
        "{SIZED_GLOBALS}struct S {{ float f; int arr[7]; }};\n\
         const S gs = S(1.0, int[7](1, 2, 3, 4, 5, 6, 7));"
    );
    assert_eq!(sized_by(&decls, "", "gs.arr.length()"), [7]);
    let local = "const S ls = S(2.0, int[7](1, 2, 3, 4, 5, 6, 7));";
    let decls = format!("{SIZED_GLOBALS}struct S {{ float f; int arr[7]; }};");
    assert_eq!(sized_by(&decls, local, "ls.arr.length()"), [7]);
}

#[test]
fn length_of_a_const_array_as_an_argument_sizes_an_array() {
    let decls = format!("{SIZED_GLOBALS}const float g[4] = float[4](1.0, 2.0, 3.0, 4.0);");
    let locals = "const float l[3] = float[3](1.0, 2.0, 3.0);";
    assert_eq!(
        sized_by(&decls, locals, "max(g.length(), l.length()) + 4"),
        [8]
    );
    assert_eq!(
        sized_by(&decls, locals, "g2[1] - g.length() - l.length()"),
        [14]
    );
}

#[test]
fn length_of_a_const_array_labels_a_case() {
    let module = compile_frag_ok(
        "uniform int pick;\nuniform float u9[9];\n\
         const float g[4] = float[4](1.0, 2.0, 3.0, 4.0);\nvoid main() {\n\
         const float l[3] = float[3](1.0, 2.0, 3.0);\nfloat v = 0.0;\nswitch (pick) {\n\
         case g.length(): v = 1.0; break;\ncase l.length(): v = 2.0; break;\n\
         default: break;\n}\ngl_FragColor = vec4(v + u9[0]);\n}\n",
    );
    assert_eq!(
        case_labels(&module),
        [
            naga::SwitchValue::I32(4),
            naga::SwitchValue::I32(3),
            naga::SwitchValue::Default
        ]
    );
}
