use crate::gen_ops::ShaderBuilder;
use crate::harness::{Category, ExecProgram};

pub fn generate() -> Vec<ExecProgram> {
    vec![
        gen_overload_resolution(),
        gen_param_qualifiers_and_aliasing(),
        gen_param_out_implicit_conv(),
        gen_param_aggregates(),
        gen_eval_order_and_short_circuit(),
        gen_assign_eval_order(),
        gen_out_inout_eval_order(),
        gen_out_inout_eval_order_ext(),
    ]
}

fn gen_overload_resolution() -> ExecProgram {
    let mut b = ShaderBuilder::new("funcs_overload_resolution", Category::FunctionsOrder);
    b.add_decl(
        "int pick1(int x) { return 100 + x; }\n\
         int pick1(uint x) { return 200 + int(x); }\n\
         int pick1(float x) { return 300 + int(x); }\n\
         int pick_fd(float x) { return 10 + int(x); }\n\
         int pick_fd(double x) { return 20 + int(x); }\n\
         int pick2(int a, uint b) { return 1000 + a * 10 + int(b); }\n\
         int pick2(uint a, float b) { return 2000 + int(a) * 10 + int(b); }\n\
         int pick2(float a, float b) { return 3000 + int(a) * 10 + int(b); }\n\
         int pick_vec(ivec2 v) { return 10 + v.x + v.y; }\n\
         int pick_vec(uvec2 v) { return 20 + int(v.x + v.y); }\n\
         int pick_vec(vec2 v) { return 30 + int(v.x + v.y); }\n\
         int pick_vec_fd(vec2 v) { return 40 + int(v.x + v.y); }\n\
         int pick_vec_fd(dvec2 v) { return 50 + int(v.x + v.y); }\n\
         int pick_mat(mat2 m) { return int(m[0][0] + m[1][1]); }\n\
         int pick_mat(mat3 m) { return 100 + int(m[0][0] + m[2][2]); }\n\
         int pick_bool(bool x) { return x ? 1 : 2; }\n\
         int pick_bool(int x) { return 10 + x; }",
    );
    b.push_input_i32(3);
    b.push_input_u32(4);
    b.push_input_f32(5.0);
    b.line(
        "int vi = int(in_bits[0]); uint vu = in_bits[1]; float vf = uintBitsToFloat(in_bits[2]);",
    );
    b.emit_i32("pick1(vi)", "pick1(int) exact");
    b.emit_i32("pick1(vu)", "pick1(uint) exact");
    b.emit_i32("pick1(vf)", "pick1(float) exact");
    b.emit_i32("pick_fd(vi)", "pick_fd(int->float beats int->double)");
    b.emit_i32("pick_fd(vu)", "pick_fd(uint->float beats uint->double)");
    b.emit_i32("pick_fd(vf)", "pick_fd(float) exact");
    b.emit_i32("pick2(vi, vi)", "pick2(int,int)->(int,uint)");
    b.emit_i32("pick2(vi, vu)", "pick2(int,uint) exact");
    b.emit_i32("pick2(vu, vi)", "pick2(uint,int)->(uint,float)");
    b.emit_i32("pick2(vu, vf)", "pick2(uint,float) exact");
    b.emit_i32("pick2(vf, vi)", "pick2(float,int)->(float,float)");
    b.emit_i32("pick_vec(ivec2(vi, 2))", "pick_vec(ivec2)");
    b.emit_i32("pick_vec(uvec2(vu, 2u))", "pick_vec(uvec2)");
    b.emit_i32("pick_vec(vec2(vf, 2.0))", "pick_vec(vec2)");
    b.emit_i32(
        "pick_vec_fd(ivec2(vi, 2))",
        "pick_vec_fd(ivec2->vec2 beats dvec2)",
    );
    b.emit_i32(
        "pick_vec_fd(uvec2(vu, 2u))",
        "pick_vec_fd(uvec2->vec2 beats dvec2)",
    );
    b.emit_i32("pick_mat(mat2(vf))", "pick_mat(mat2)");
    b.emit_i32("pick_mat(mat3(vf))", "pick_mat(mat3)");
    b.emit_i32("pick_bool(true)", "pick_bool(bool)");
    b.emit_i32("pick_bool(vi)", "pick_bool(int)");
    let mut prog = b.finish();
    prog.capabilities = naga::valid::Capabilities::FLOAT64;
    prog.requires_f64 = true;
    prog
}

fn gen_param_qualifiers_and_aliasing() -> ExecProgram {
    let mut b = ShaderBuilder::new("funcs_param_qualifiers", Category::FunctionsOrder);
    b.add_decl(
        "int by_in(in int x) { x += 100; return x; }\n\
         int by_out(int src, out int dst) { dst = src * 3 + 1; return dst + 10; }\n\
         int by_inout(inout int x, int d) { x = x * 2 + d; return x; }\n\
         void alias_out(out int a, out int b) { a = 11; b = 22; }\n\
         void alias_inout(inout int a, inout int b) { a += 5; b = a * 2 + b; }\n\
         void write_vec2(inout vec2 p, out float s) { s = p.x + p.y; p = vec2(p.y * 2.0, p.x - 1.0); }\n\
         void out_float_from_int(out float f) { f = 7.5; }\n\
         int fwd_proto(int x);\n\
         int fwd_proto(int x);\n\
         int fwd_proto(int x) { return x * 7 + 1; }\n\
         void fwd_inout_inner(inout int x) { x = x * 3 + 2; }\n\
         void fwd_inout_outer(inout int x) { x += 1; fwd_inout_inner(x); }\n\
         float g_init_val = sin(0.5);",
    );
    b.push_input_i32(4);

    b.line("int x = int(in_bits[0]);");
    b.emit_i32("by_in(x)", "in param return");
    b.emit_i32("x", "in param caller unchanged");

    b.line("int y = 999;");
    b.emit_i32("by_out(x, y)", "out param return");
    b.emit_i32("y", "out param written");

    b.emit_i32("by_inout(x, 3)", "inout param return");
    b.emit_i32("x", "inout param mutated");

    b.line("int al = 1;");
    b.line("alias_out(al, al);");
    // Excluded per GLSL 4.60 §6.1.1: copy-out order for aliased out parameters is undefined.

    b.line("int al2 = 10;");
    b.line("alias_inout(al2, al2);");
    // Excluded per GLSL 4.60 §6.1.1: copy-out order for aliased inout parameters is undefined.

    b.line("vec4 v = vec4(1.0, 2.0, 3.0, 4.0); float s = 0.0;");
    b.line("write_vec2(v.wz, s);");
    b.emit_vec_f32("v", 4, "inout swizzle v.wz");
    b.emit_f32("s", "out scalar s");

    b.line("float fi = 0.0; out_float_from_int(fi);");
    b.emit_f32("fi", "out float");
    b.emit_i32("fwd_proto(x)", "repeated forward prototype");
    b.line("int chained = 4; fwd_inout_outer(chained);");
    b.emit_i32("chained", "forwarded inout param");
    b.emit_f32("g_init_val", "non-const global init sin(0.5)");
    b.finish()
}

fn gen_param_out_implicit_conv() -> ExecProgram {
    let mut b = ShaderBuilder::new("funcs_param_out_implicit_conv", Category::FunctionsOrder);
    b.add_decl("void out_int_to_float(out int o) { o = -42; }");
    b.line("float conv_out = 0.0; out_int_to_float(conv_out);");
    b.emit_f32("conv_out", "out int -> float implicit copy-out");
    b.finish()
}

fn gen_param_aggregates() -> ExecProgram {
    let mut b = ShaderBuilder::new("funcs_param_aggregates", Category::FunctionsOrder);
    b.add_decl(
        "struct Pair { int a; vec2 v; };\n\
         int by_inout(inout int x, int d) { x = x * 2 + d; return x; }\n\
         int by_out(int src, out int dst) { dst = src * 3 + 1; return dst + 10; }\n\
         void bump_struct(inout Pair p, out int old_a) { old_a = p.a; p.a += 7; p.v.yx += vec2(1.0, 2.0); }\n\
         void bump_arr(inout int arr[3], int idx, out int val) { val = arr[idx]; arr[idx] += 50; }",
    );
    b.push_input_i32(1);
    b.line("int idx = int(in_bits[0]);");
    b.line("Pair pr = Pair(5, vec2(2.0, 3.0)); int oa = 0;");
    b.line("bump_struct(pr, oa);");
    b.emit_i32("oa", "bump_struct old_a");
    b.emit_i32("pr.a", "bump_struct pr.a");
    b.emit_vec_f32("pr.v", 2, "bump_struct pr.v");
    b.line("by_inout(pr.a, 2);");
    b.emit_i32("pr.a", "struct field as inout");
    b.line("int arr[3] = int[3](10, 20, 30); int av = 0;");
    b.line("bump_arr(arr, idx, av);");
    b.emit_i32("av", "bump_arr val");
    b.emit_i32("arr[1]", "arr[1]");
    b.line("by_inout(arr[idx], 5); by_out(6, arr[2]);");
    b.emit_i32("arr[1]", "dyn array elem as inout");
    b.emit_i32("arr[2]", "const array elem as out");
    b.finish()
}

fn gen_assign_eval_order() -> ExecProgram {
    let mut b = ShaderBuilder::new("funcs_assign_eval_order", Category::FunctionsOrder);
    b.push_input_u32(0);
    b.line("uint k = in_bits[0];");
    b.line("out_bits[k++] = k;");
    b.line("out_bits[k++] = k * 10u;");
    b.line("out_bits[k++] += k + 100u;");
    b.slots.push(crate::harness::SlotDesc::bits(
        "out_bits[k++] = k (expect 1)",
    ));
    b.slots.push(crate::harness::SlotDesc::bits(
        "out_bits[k++] = k*10 (expect 20)",
    ));
    b.slots.push(crate::harness::SlotDesc::bits(
        "out_bits[k++] += k+100 (expect 103)",
    ));
    b.emit_u32("k", "final k");
    b.finish()
}

fn gen_eval_order_and_short_circuit() -> ExecProgram {
    let mut b = ShaderBuilder::new("funcs_eval_order_short_circuit", Category::FunctionsOrder);
    b.add_decl(
        "int g_log = 0;\n\
         int rec(int tag, int val) { g_log = g_log * 10 + tag; return val; }\n\
         bool rec_b(int tag, bool val) { g_log = g_log * 10 + tag; return val; }\n\
         int combine3(int a, int b, int c) { return a * 100 + b * 10 + c; }\n\
         int mut_arg(inout int s, int tag) { g_log = g_log * 10 + tag; s += tag; return s; }",
    );
    b.push_input_i32(0);
    b.push_input_i32(1);
    b.line("bool bf = in_bits[0] != 0u; bool bt = in_bits[1] != 0u;");

    b.line("g_log = 0; int r1 = combine3(rec(1, 2), rec(2, 5), rec(3, 8));");
    b.emit_i32("r1", "arg eval order result");
    b.emit_i32("g_log", "arg eval order log (123)");

    b.line(
        "g_log = 0; int st = 0; int r2 = combine3(mut_arg(st, 1), mut_arg(st, 2), mut_arg(st, 4));",
    );
    b.emit_i32("r2", "arg side-effect result");
    b.emit_i32("st", "arg side-effect final st");
    b.emit_i32("g_log", "arg side-effect log");

    b.line("g_log = 0; int r3 = (rec(1, 10), rec(2, 20), rec(3, 30));");
    b.emit_i32("r3", "comma result");
    b.emit_i32("g_log", "comma log (123)");

    b.line("g_log = 0; int r4 = bt ? rec(1, 11) : rec(2, 22);");
    b.emit_i32("r4", "ternary true result");
    b.emit_i32("g_log", "ternary true log (1)");

    b.line("g_log = 0; int r5 = bf ? rec(1, 11) : rec(2, 22);");
    b.emit_i32("r5", "ternary false result");
    b.emit_i32("g_log", "ternary false log (2)");

    b.line("g_log = 0; bool b1 = rec_b(1, false) && rec_b(2, true);");
    b.emit_bool("b1", "false && rhs res");
    b.emit_i32("g_log", "false && rhs log (1)");

    b.line("g_log = 0; bool b2 = rec_b(1, true) && rec_b(2, false);");
    b.emit_bool("b2", "true && rhs res");
    b.emit_i32("g_log", "true && rhs log (12)");

    b.line("g_log = 0; bool b3 = rec_b(1, true) || rec_b(2, false);");
    b.emit_bool("b3", "true || rhs res");
    b.emit_i32("g_log", "true || rhs log (1)");

    b.line("g_log = 0; bool b4 = rec_b(1, false) || rec_b(2, true);");
    b.emit_bool("b4", "false || rhs res");
    b.emit_i32("g_log", "false || rhs log (12)");

    b.line("g_log = 0; bool b5 = (rec_b(1, false) && rec_b(2, true)) || (rec_b(3, true) && rec_b(4, false)) || rec_b(5, true);");
    b.emit_bool("b5", "nested && || res");
    b.emit_i32("g_log", "nested && || log (1345)");

    b.line("g_log = 0; int r6 = 0; if (rec_b(1, false) && rec_b(2, true)) { r6 = 1; } else if (rec_b(3, true) || rec_b(4, false)) { r6 = 2; }");
    b.emit_i32("r6", "if-cond short-circuit res");
    b.emit_i32("g_log", "if-cond short-circuit log (13)");

    b.line("g_log = 0; int acc = 0; int i = 0;");
    b.line("while (i < 4 && rec_b(i + 1, i < 2)) { acc += i + 10; i++; }");
    b.emit_i32("acc", "while-cond short-circuit acc");
    b.emit_i32("g_log", "while-cond short-circuit log (123)");

    b.line("g_log = 0; int d = (rec(1, 2) + rec(2, 3)) * rec(3, 4);");
    b.emit_i32("d", "binary op eval order res");
    b.emit_i32("g_log", "binary op eval order log (123)");
    b.finish()
}

/// Generalised GLSL 4.60 §6.1.1 `out`/`inout` argument evaluation order suite
/// (derived from W5-3 Request 2): left-to-right l-value vs later-arg order,
/// single evaluation of `inout` l-values, index pinning, swizzle & buffer targets,
/// copy-in isolation on aliased args (with undefined aliased copy-out excluded),
/// and copy-in capture before later argument mutation.
fn gen_out_inout_eval_order() -> ExecProgram {
    use std::collections::BTreeMap;
    use std::fmt::Write as _;

    use crate::gpu::{BindingKind, BindingSpec};
    use crate::harness::SlotDesc;

    let mut body = String::new();
    let mut slots: Vec<SlotDesc> = Vec::new();
    let emit_u = |body: &mut String, slots: &mut Vec<SlotDesc>, expr: &str, label: String| {
        let idx = slots.len();
        let _ = writeln!(body, "    out_data[{idx}] = {expr};");
        slots.push(SlotDesc::bits(label));
    };

    // 1. out arg evaluated before later in arg: f(arr[k++], k) across starting indices.
    for start in [0i32, 1, 2] {
        let _ = writeln!(
            body,
            "    {{ int a[4] = int[4](0, 0, 0, 0); int k = {start}; \
             write_out_plus_in(a[k++], k); \
             int next_i = ({start} + 1) & 3;"
        );
        emit_u(
            &mut body,
            &mut slots,
            &format!("uint(a[{start}])"),
            format!("out_before_in(k={start}) a[{start}]"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "uint(a[next_i])",
            format!("out_before_in(k={start}) neighbor untouched"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "uint(k)",
            format!("out_before_in(k={start}) final k"),
        );
        let _ = writeln!(body, "    }}");
    }

    // 2. inout arg with side-effecting index evaluated exactly once: f(arr[k++]) & helper index.
    for start in [0i32, 1, 2] {
        let _ = writeln!(
            body,
            "    {{ int a[4] = int[4](10, 20, 30, 40); int k = {start}; \
             bump_inout(a[k++]); int next_i = ({start} + 1) & 3;"
        );
        emit_u(
            &mut body,
            &mut slots,
            &format!("uint(a[{start}])"),
            format!("inout_once(k={start}) a[{start}]"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "uint(a[next_i])",
            format!("inout_once(k={start}) neighbor untouched"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "uint(k)",
            format!("inout_once(k={start}) final k"),
        );
        let _ = writeln!(body, "    }}");
    }
    let _ = writeln!(
        body,
        "    {{ int a[4] = int[4](5, 6, 7, 8); int k = 1; g_idx_calls = 0; \
         bump_inout(a[side_idx(k)]);"
    );
    emit_u(
        &mut body,
        &mut slots,
        "uint(a[1])",
        "inout side_idx a[1]".to_owned(),
    );
    emit_u(
        &mut body,
        &mut slots,
        "uint(a[2])",
        "inout side_idx a[2]".to_owned(),
    );
    emit_u(
        &mut body,
        &mut slots,
        "uint(k)",
        "inout side_idx final k".to_owned(),
    );
    emit_u(
        &mut body,
        &mut slots,
        "uint(g_idx_calls)",
        "inout side_idx evaluated once".to_owned(),
    );
    let _ = writeln!(body, "    }}");

    // 3. out & inout lvalue pinned before later arg mutates index variable.
    for start in [0i32, 1, 2] {
        let _ = writeln!(
            body,
            "    {{ int a[4] = int[4](100, 200, 300, 400); int k = {start}; \
             write_out_plus_in(a[k], k++); int next_i = ({start} + 1) & 3;"
        );
        emit_u(
            &mut body,
            &mut slots,
            &format!("uint(a[{start}])"),
            format!("out_pinned(k={start}) a[{start}]"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "uint(a[next_i])",
            format!("out_pinned(k={start}) neighbor untouched"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "uint(k)",
            format!("out_pinned(k={start}) final k"),
        );
        let _ = writeln!(body, "    }}");

        let _ = writeln!(
            body,
            "    {{ int a[4] = int[4](10, 20, 30, 40); int k = {start}; \
             inout_plus_in(a[k], (k += 1)); int next_i = ({start} + 1) & 3;"
        );
        emit_u(
            &mut body,
            &mut slots,
            &format!("uint(a[{start}])"),
            format!("inout_pinned(k={start}) a[{start}]"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "uint(a[next_i])",
            format!("inout_pinned(k={start}) neighbor untouched"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "uint(k)",
            format!("inout_pinned(k={start}) final k"),
        );
        let _ = writeln!(body, "    }}");
    }

    // 4a. Multi-component swizzle on array element with side-effecting or pinned index.
    for swiz in ["wz", "zx", "yx", "wy"] {
        let _ = writeln!(
            body,
            "    {{ vec4 va[2] = vec4[2](vec4(1.0, 2.0, 3.0, 4.0), vec4(5.0, 6.0, 7.0, 8.0)); \
             int ks = 0; swap_add_vec2(va[ks++].{swiz}, ks);"
        );
        for (c, ch) in ['x', 'y', 'z', 'w'].iter().enumerate() {
            emit_u(
                &mut body,
                &mut slots,
                &format!("floatBitsToUint(va[0].{ch})"),
                format!("swiz_arr_inc({swiz}) va[0][{c}]"),
            );
        }
        emit_u(
            &mut body,
            &mut slots,
            "floatBitsToUint(va[1].w)",
            format!("swiz_arr_inc({swiz}) va[1].w untouched"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "uint(ks)",
            format!("swiz_arr_inc({swiz}) ks"),
        );
        let _ = writeln!(body, "    }}");

        let _ = writeln!(
            body,
            "    {{ vec4 va[2] = vec4[2](vec4(1.0, 2.0, 3.0, 4.0), vec4(5.0, 6.0, 7.0, 8.0)); \
             int ks = 0; swap_add_vec2(va[ks].{swiz}, ks++);"
        );
        for (c, ch) in ['x', 'y', 'z', 'w'].iter().enumerate() {
            emit_u(
                &mut body,
                &mut slots,
                &format!("floatBitsToUint(va[0].{ch})"),
                format!("swiz_arr_pin({swiz}) va[0][{c}]"),
            );
        }
        emit_u(
            &mut body,
            &mut slots,
            "floatBitsToUint(va[1].x)",
            format!("swiz_arr_pin({swiz}) va[1].x untouched"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "uint(ks)",
            format!("swiz_arr_pin({swiz}) ks"),
        );
        let _ = writeln!(body, "    }}");
    }

    // 4b. Dynamically indexed swizzle target: out and inout.
    for start in [0i32, 1, 2] {
        let _ = writeln!(
            body,
            "    {{ vec4 vs = vec4(1.0, 2.0, 3.0, 4.0); int ki = {start}; \
             set_out_float(vs.wzy[ki++], ki);"
        );
        for ch in ['x', 'y', 'z', 'w'] {
            emit_u(
                &mut body,
                &mut slots,
                &format!("floatBitsToUint(vs.{ch})"),
                format!("dyn_swiz_out(ki={start}) vs.{ch}"),
            );
        }
        emit_u(
            &mut body,
            &mut slots,
            "uint(ki)",
            format!("dyn_swiz_out(ki={start}) ki"),
        );
        let _ = writeln!(body, "    }}");

        let _ = writeln!(
            body,
            "    {{ vec4 vs = vec4(1.0, 2.0, 3.0, 4.0); int ki = {start}; \
             bump_inout_f(vs.wzyx[ki++], ki);"
        );
        for ch in ['x', 'y', 'z', 'w'] {
            emit_u(
                &mut body,
                &mut slots,
                &format!("floatBitsToUint(vs.{ch})"),
                format!("dyn_swiz_inout(ki={start}) vs.{ch}"),
            );
        }
        emit_u(
            &mut body,
            &mut slots,
            "uint(ki)",
            format!("dyn_swiz_inout(ki={start}) ki"),
        );
        let _ = writeln!(body, "    }}");
    }

    // 5. Buffer member targets (indexed SSBO array element + swizzled buffer vector).
    let _ = writeln!(
        body,
        "    buf_u[0] = 5u; buf_u[1] = 6u; buf_u[2] = 7u; buf_u[3] = 8u;\n\
         int kb = 0; bump_inout_u(buf_u[kb++]);"
    );
    emit_u(
        &mut body,
        &mut slots,
        "buf_u[0]",
        "buf_u inout_once [0]".to_owned(),
    );
    emit_u(
        &mut body,
        &mut slots,
        "buf_u[1]",
        "buf_u inout_once [1]".to_owned(),
    );
    emit_u(
        &mut body,
        &mut slots,
        "uint(kb)",
        "buf_u inout_once kb".to_owned(),
    );

    let _ = writeln!(body, "    write_out_u_plus_in(buf_u[kb], kb++);");
    emit_u(
        &mut body,
        &mut slots,
        "buf_u[1]",
        "buf_u out_pinned [1]".to_owned(),
    );
    emit_u(
        &mut body,
        &mut slots,
        "buf_u[2]",
        "buf_u out_pinned [2]".to_owned(),
    );
    emit_u(
        &mut body,
        &mut slots,
        "uint(kb)",
        "buf_u out_pinned kb".to_owned(),
    );

    let _ = writeln!(
        body,
        "    buf_v = vec4(10.0, 20.0, 30.0, 40.0); int kbw = 2; \
         swap_add_vec2(buf_v.wz, kbw);"
    );
    for ch in ['x', 'y', 'z', 'w'] {
        emit_u(
            &mut body,
            &mut slots,
            &format!("floatBitsToUint(buf_v.{ch})"),
            format!("buf_v.wz inout {ch}"),
        );
    }

    // 6. Aliased arguments: verify copy-in isolation, return value, non-aliased neighbors,
    //    and single evaluation of side-effecting index.
    //    Excluded per GLSL 4.60 §6.1.1: final copy-out value of the aliased lvalue itself
    //    (copy-out order between two aliased out/inout parameters is undefined by §6.1.1).
    let _ = writeln!(
        body,
        "    {{ int al = 7; int r_al = alias_inout_out(al, al);"
    );
    emit_u(
        &mut body,
        &mut slots,
        "uint(r_al)",
        "alias_inout_out(al, al) defined return (812)".to_owned(),
    );
    // `al` itself is intentionally excluded (GLSL 4.60 §6.1.1 undefined aliased copy-out order).
    let _ = writeln!(body, "    }}");

    let _ = writeln!(
        body,
        "    {{ int al2[2] = int[2](3, 9); int ia = 0; \
         int r_al2 = alias_two_inout(al2[ia], al2[ia++]);"
    );
    emit_u(
        &mut body,
        &mut slots,
        "uint(r_al2)",
        "alias_two_inout(al2[ia], al2[ia++]) defined return (1323)".to_owned(),
    );
    emit_u(
        &mut body,
        &mut slots,
        "uint(al2[1])",
        "alias_two_inout neighbor al2[1] untouched".to_owned(),
    );
    emit_u(
        &mut body,
        &mut slots,
        "uint(ia)",
        "alias_two_inout single-eval ia == 1".to_owned(),
    );
    // `al2[0]` itself is intentionally excluded (GLSL 4.60 §6.1.1 undefined aliased copy-out order).
    let _ = writeln!(body, "    }}");

    // When both aliased params write the same value, even the aliased lvalue is uniquely defined.
    let _ = writeln!(
        body,
        "    {{ int al3[2] = int[2](3, 9); int ia = 0; \
         int r_al3 = alias_same_write(al3[ia], al3[ia++]);"
    );
    emit_u(
        &mut body,
        &mut slots,
        "uint(r_al3)",
        "alias_same_write copy-in return".to_owned(),
    );
    emit_u(
        &mut body,
        &mut slots,
        "uint(al3[0])",
        "alias_same_write al3[0] == 77".to_owned(),
    );
    emit_u(
        &mut body,
        &mut slots,
        "uint(al3[1])",
        "alias_same_write al3[1] untouched".to_owned(),
    );
    emit_u(
        &mut body,
        &mut slots,
        "uint(ia)",
        "alias_same_write ia == 1".to_owned(),
    );
    let _ = writeln!(body, "    }}");

    // 7. inout copy-in captured before later argument mutates the same variable,
    //    and in-arg mutation before later inout argument copies in.
    //    GLSL 4.60 §6.1.1: arguments evaluate left-to-right at call time; evaluating an `inout`
    //    argument yields BOTH its copy-in value and its l-value before later arguments execute.
    //    glslang 16.6.0 deviates by running arg 2's assignment before loading `m` for arg 1 (9999).
    for (init_m, expected_before) in [(4i32, 499u32), (-7i32, (-601i32) as u32), (0i32, 99u32)] {
        let _ = writeln!(body, "    {{ int m = {init_m}; read_both(m, (m = 99));");
        // GLSL 4.60 §6.1.1: arg 1 copies in init_m, arg 2 sets m=99, callee computes init_m*100+99.
        let idx = slots.len();
        let _ = writeln!(body, "    out_data[{idx}] = uint(m);");
        slots.push(SlotDesc::spec_expected(
            format!("copy_in_before_mut(m={init_m})"),
            expected_before,
            "GLSL 4.60 §6.1.1: inout arg 1 copies in before arg 2 mutates m (glslang 16.6.0 deviates)",
        ));
        let _ = writeln!(body, "    }}");

        let _ = writeln!(
            body,
            "    {{ int m = {init_m}; read_in_then_inout((m = 99), m);"
        );
        emit_u(
            &mut body,
            &mut slots,
            "uint(m)",
            format!("mut_before_copy_in(m={init_m})"),
        );
        let _ = writeln!(body, "    }}");
    }
    let _ = writeln!(
        body,
        "    buf_u[3] = 4u; read_both_u(buf_u[3], (buf_u[3] = 99u));"
    );
    // GLSL 4.60 §6.1.1: arg 1 copies in 4u, arg 2 sets buf_u[3]=99u, callee writes 4*100+99 = 499u.
    let idx = slots.len();
    let _ = writeln!(body, "    out_data[{idx}] = buf_u[3];");
    slots.push(SlotDesc::spec_expected(
        "buf_u copy_in_before_mut",
        499u32,
        "GLSL 4.60 §6.1.1: inout arg 1 copies in 4u before arg 2 assigns 99u (glslang 16.6.0 deviates)",
    ));

    let out_len = slots.len().max(1);
    let source = format!(
        "#version 450 core\n\
         layout(local_size_x = 1, local_size_y = 1, local_size_z = 1) in;\n\
         layout(std430, set = 0, binding = 0) buffer Out {{\n\
             vec4 buf_v;\n\
             uint buf_u[4];\n\
             uint out_data[{out_len}];\n\
         }};\n\
         int g_idx_calls = 0;\n\
         int side_idx(inout int k) {{ g_idx_calls += 1; int old = k; k += 1; return old; }}\n\
         void write_out_plus_in(out int dst, int v) {{ dst = v * 10 + 1; }}\n\
         void write_out_u_plus_in(out uint dst, int v) {{ dst = uint(v) * 10u + 1u; }}\n\
         void bump_inout(inout int x) {{ x = x * 2 + 3; }}\n\
         void bump_inout_u(inout uint x) {{ x = x * 2u + 3u; }}\n\
         void inout_plus_in(inout int x, int v) {{ x = x * 10 + v; }}\n\
         void swap_add_vec2(inout vec2 p, int tag) {{ p = vec2(p.y + float(tag), p.x + 10.0); }}\n\
         void set_out_float(out float dst, int tag) {{ dst = float(tag * 100); }}\n\
         void bump_inout_f(inout float x, int tag) {{ x = x * 10.0 + float(tag); }}\n\
         int alias_inout_out(inout int a, out int b) {{ b = a + 5; a = a + 1; return a * 100 + b; }}\n\
         int alias_two_inout(inout int a, inout int b) {{ a = a + 10; b = b + 20; return a * 100 + b; }}\n\
         int alias_same_write(inout int a, inout int b) {{ int s = a * 10 + b; a = 77; b = 77; return s; }}\n\
         void read_both(inout int a, int b) {{ a = a * 100 + b; }}\n\
         void read_in_then_inout(int b, inout int a) {{ a = a * 100 + b; }}\n\
         void read_both_u(inout uint a, uint b) {{ a = a * 100u + b; }}\n\
         void main() {{\n\
         {body}\
         }}\n"
    );

    // Binding 0 layout: buf_v (4 words), buf_u[4] (4 words), out_data[out_len].
    let total_words = 8 + out_len;
    let mut all_slots = Vec::with_capacity(total_words);
    for i in 0..4 {
        all_slots.push(SlotDesc::bits(format!("final_buf_v[{i}]")));
    }
    for i in 0..3 {
        all_slots.push(SlotDesc::bits(format!("final_buf_u[{i}]")));
    }
    // GLSL 4.60 §6.1.1: final buf_u[3] holds 4*100+99 = 499u from read_both_u above.
    all_slots.push(SlotDesc::spec_expected(
        "final_buf_u[3]",
        499u32,
        "GLSL 4.60 §6.1.1: inout arg 1 copies in 4u before arg 2 assigns 99u (glslang 16.6.0 deviates)",
    ));
    all_slots.extend(slots);

    let mut output_slots = BTreeMap::new();
    output_slots.insert(0, all_slots);

    ExecProgram {
        name: "funcs_out_inout_eval_order".to_owned(),
        category: Category::FunctionsOrder,
        source,
        bindings: vec![BindingSpec {
            binding: 0,
            kind: BindingKind::StorageReadWrite {
                initial: vec![0u8; total_words * 4],
            },
        }],
        workgroups: [1, 1, 1],
        local_size: [1, 1, 1],
        capabilities: naga::valid::Capabilities::empty(),
        output_slots,
        const_runtime_pairs: Vec::new(),
        requires_texture_atomic: false,
        lower_buffer_bools: false,
        requires_f64: false,
    }
}

/// Additional `out`/`inout` order checks without local arrays: multiple `out` params,
/// `in` before `out`, nested calls with `inout`, buffer struct targets, and implicit
/// copy-out conversions with side-effecting indices.
fn gen_out_inout_eval_order_ext() -> ExecProgram {
    let mut b = ShaderBuilder::new("funcs_out_inout_eval_order_ext", Category::FunctionsOrder);
    b.add_decl(
        "void two_out_and_in(out uint a, out uint b, uint tag) { a = tag * 10u + 1u; b = tag * 10u + 2u; }\n\
         void in_then_out(uint v, out uint dst) { dst = v * 100u + 7u; }\n\
         void out_int_conv(out int dst, int v) { dst = v * 3 - 5; }\n\
         void out_ivec2_conv(out ivec2 dst, int v) { dst = ivec2(v, -v * 2); }\n\
         int nested_inout(inout int x, int d) { x = x * 2 + d; return x; }\n\
         void swiz_conv_out(out int dst, int v) { dst = v + 50; }",
    );
    b.push_input_i32(0);
    b.push_input_i32(1);
    b.push_input_i32(2);

    // Reserve slots 0..6 for direct SSBO `out_bits` targets.
    b.line("uint idx = in_bits[0];");
    b.line("two_out_and_in(out_bits[idx++], out_bits[idx++], idx);");
    b.slots
        .push(crate::harness::SlotDesc::bits("two_out_and_in dst0 (21)"));
    b.slots
        .push(crate::harness::SlotDesc::bits("two_out_and_in dst1 (22)"));

    b.line("in_then_out(idx++, out_bits[idx]);");
    // idx was 2 -> v = 2, idx becomes 3 -> writes out_bits[3] = 207; slot 2 stays 0.
    b.slots.push(crate::harness::SlotDesc::bits(
        "in_then_out skipped slot2 (0)",
    ));
    b.slots
        .push(crate::harness::SlotDesc::bits("in_then_out dst3 (207)"));
    b.emit_u32("idx", "idx after in_then_out (3)");

    // Nested calls where outer arg 1 is inout and arg 2 is a call mutating the same var.
    // GLSL 4.60 §6.1.1: outer arg 1 captures n=5 before inner call sets n=5*2+3=13 -> outer computes 5*2+13=23.
    b.line("int n = 5;");
    b.line("int rn = nested_inout(n, nested_inout(n, 3));");
    let s_rn = b.emit_i32("rn", "nested_inout(n, nested_inout(n, 3)) return");
    b.slots[s_rn] = crate::harness::SlotDesc::spec_expected(
        "nested_inout(n, nested_inout(n, 3)) return",
        23u32,
        "GLSL 4.60 §6.1.1: outer inout captures n=5 before inner call mutates n to 13 (glslang 16.6.0 deviates)",
    );
    let s_n = b.emit_i32("n", "nested_inout(n, nested_inout(n, 3)) final n");
    b.slots[s_n] = crate::harness::SlotDesc::spec_expected(
        "nested_inout(n, nested_inout(n, 3)) final n",
        23u32,
        "GLSL 4.60 §6.1.1: outer copy-out writes 5*2+13=23 (glslang 16.6.0 deviates)",
    );

    // Implicit copy-out conversion on scalars, swizzles, and vectors with side-effecting later args.
    // GLSL 4.60 §6.1.1: arg 1 vf[ki++] pins vf[1] and sets ki=2 before arg 2 reads ki=2 -> dst=2*3-5=1.0f.
    b.line("vec4 vf = vec4(1.0, 2.0, 3.0, 4.0); int ki = int(in_bits[1]);");
    b.line("out_int_conv(vf[ki++], ki);");
    let vf_base = b.slots.len();
    b.emit_vec_f32("vf", 4, "out_int_conv(vf[ki++], ki)");
    b.slots[vf_base + 1] = crate::harness::SlotDesc::spec_expected(
        "out_int_conv(vf[ki++], ki)[1]",
        1.0f32.to_bits(),
        "GLSL 4.60 §6.1.1: out lvalue vf[ki++] increments ki before arg 2 reads ki (glslang 16.6.0 tempArg bug)",
    );
    b.emit_i32("ki", "out_int_conv final ki");

    b.line("vec4 vf2 = vec4(1.0, 2.0, 3.0, 4.0); int k2 = int(in_bits[2]);");
    b.line("out_ivec2_conv(vf2.wy, k2++);");
    b.emit_vec_f32("vf2", 4, "out_ivec2_conv(vf2.wy, k2++)");
    b.emit_i32("k2", "out_ivec2_conv final k2");

    // GLSL 4.60 §6.1.1: arg 1 vf3.wzy[k3] pins vf3.wzy[0] == vf3.w ([3]) before k3++ -> vf3.z stays 3.0, vf3.w=50.0.
    b.line("vec4 vf3 = vec4(1.0, 2.0, 3.0, 4.0); int k3 = 0;");
    b.line("swiz_conv_out(vf3.wzy[k3], k3++);");
    let vf3_base = b.slots.len();
    b.emit_vec_f32("vf3", 4, "swiz_conv_out(vf3.wzy[k3], k3++) pinned");
    b.slots[vf3_base + 2] = crate::harness::SlotDesc::spec_expected(
        "swiz_conv_out(vf3.wzy[k3], k3++) pinned[2]",
        3.0f32.to_bits(),
        "GLSL 4.60 §6.1.1: vf3.wzy[0] pinned to vf3.w before k3++ so vf3.z stays 3.0 (glslang 16.6.0 tempArg bug)",
    );
    b.slots[vf3_base + 3] = crate::harness::SlotDesc::spec_expected(
        "swiz_conv_out(vf3.wzy[k3], k3++) pinned[3]",
        50.0f32.to_bits(),
        "GLSL 4.60 §6.1.1: vf3.wzy[0] pinned to vf3.w before k3++ so vf3.w gets 50.0 (glslang 16.6.0 tempArg bug)",
    );
    b.emit_i32("k3", "swiz_conv_out final k3");

    b.finish()
}
