use crate::gen_ops::ShaderBuilder;
use crate::harness::{Category, ExecProgram};

pub fn generate() -> Vec<ExecProgram> {
    vec![
        gen_loops_break_continue(),
        gen_switch_variants(),
        gen_switch_empty_fallthrough(),
        gen_early_return_and_nested(),
        gen_nested_switch_do_while_460(),
        gen_deep_nesting_switch_loops(),
        gen_loop_side_effects_cond_step(),
        gen_early_return_deep_nested(),
        gen_short_circuit_all_cond_positions(),
    ]
}

fn gen_loops_break_continue() -> ExecProgram {
    let mut b = ShaderBuilder::new("cf_loops_break_continue", Category::ControlFlow);
    b.push_input_i32(10);
    b.push_input_i32(3);
    b.line("int n = int(in_bits[0]); int skip = int(in_bits[1]);");

    b.line("int s_for = 0;");
    b.line("for (int i = 0; i < n; i++) { if (i == skip) continue; if (i == 8) break; s_for = s_for * 10 + i; }");
    b.emit_i32("s_for", "for continue+break");

    b.line("int s_while = 0; int wi = 0;");
    b.line("while (wi < n) { wi++; if (wi % 2 == 0) continue; if (wi > 7) break; s_while += wi * wi; }");
    b.emit_i32("s_while", "while continue+break");

    b.line("int s_do = 0; int di = 0;");
    b.line(
        "do { di++; if (di == 2) continue; s_do += di * 10; if (di == 5) break; } while (di < n);",
    );
    b.emit_i32("s_do", "do-while continue+break");

    b.line("int do_once = 0;");
    b.line("do { do_once += 7; } while (do_once < 0);");
    b.emit_i32("do_once", "do-while executes once");

    b.line("int s_nested = 0;");
    b.line("for (int i = 0; i < 5; i++) {");
    b.line("    for (int j = 0; j < 5; j++) {");
    b.line("        if (j == 2) continue;");
    b.line("        if (i + j >= 6) break;");
    b.line("        s_nested += (i + 1) * 10 + j;");
    b.line("    }");
    b.line("    if (i == 3) break;");
    b.line("}");
    b.emit_i32("s_nested", "nested for break/continue");

    b.line("int no_hdr = 0; int k = 0;");
    b.line("for (;;) { k++; if (k == 4) continue; no_hdr += k; if (k >= 6) break; }");
    b.emit_i32("no_hdr", "for(;;) break/continue");

    b.line("int shadow = 100;");
    b.line("for (int shadow = 0; shadow < 4; shadow++) { if (shadow == 2) continue; no_hdr += shadow; }");
    b.emit_i32("shadow", "for-init shadow outer preserved");
    b.emit_i32("no_hdr", "for-init shadow sum");

    b.line("int comma_sum = 0;");
    b.line("for (int ci = 0, cj = 10; ci < 5; ci++, cj -= 2) { comma_sum += ci * 100 + cj; }");
    b.emit_i32("comma_sum", "for comma init/step");
    b.finish()
}

fn gen_switch_variants() -> ExecProgram {
    let mut b = ShaderBuilder::new("cf_switch_variants", Category::ControlFlow);
    b.add_decl(
        "int sw_default_top(int x) {\n\
             int r = 0;\n\
             switch (x) {\n\
                 default: r += 5;\n\
                 case 10: r += 20; break;\n\
                 case 20: r += 40; break;\n\
             }\n\
             return r;\n\
         }\n\
         int sw_default_middle(int x) {\n\
             int r = 0;\n\
             switch (x) {\n\
                 case 1: r += 1; break;\n\
                 default: r += 7;\n\
                 case 2: r += 20;\n\
                 case 3: r += 300; break;\n\
             }\n\
             return r;\n\
         }\n\
         uint sw_unsigned(uint x) {\n\
             uint r = 0u;\n\
             switch (x) {\n\
                 case 0u: r = 10u; break;\n\
                 case 0xffffffffu: r = 99u; break;\n\
                 case 2u: r = 20u;\n\
                 case 3u: r += 3u; break;\n\
             }\n\
             return r;\n\
         }",
    );
    let inputs = [-1i32, 0, 1, 2, 3, 4, 10, 20];
    for &v in &inputs {
        let idx = b.push_input_i32(v);
        let x = format!("int(in_bits[{idx}])");
        b.emit_i32(&format!("sw_default_top({x})"), format!("sw_top({v})"));
        b.emit_i32(
            &format!("sw_default_middle({x})"),
            format!("sw_middle({v})"),
        );
    }
    let uinputs = [0u32, 1, 2, 3, u32::MAX];
    for &u in &uinputs {
        let idx = b.push_input_u32(u);
        b.emit_u32(
            &format!("sw_unsigned(in_bits[{idx}])"),
            format!("sw_uint({u:#x})"),
        );
    }

    b.line("int loop_sw = 0;");
    b.line("for (int i = 0; i < 6; i++) {");
    b.line("    switch (i) {");
    b.line("        case 1: loop_sw += 100; continue;");
    b.line("        case 2: loop_sw += 2; break;");
    b.line("        case 4: loop_sw += 40;");
    b.line("        default: loop_sw += i; break;");
    b.line("    }");
    b.line("    loop_sw += 1;");
    b.line("}");
    b.emit_i32("loop_sw", "switch inside loop break vs continue");
    b.finish()
}

fn gen_switch_empty_fallthrough() -> ExecProgram {
    let mut b = ShaderBuilder::new("cf_switch_empty_fallthrough", Category::ControlFlow);
    b.add_decl(
        "int sw_default_bottom(int x) {\n\
             int r = 0;\n\
             switch (x) {\n\
                 case 0: r += 1;\n\
                 case 1: r += 10; break;\n\
                 case 2:\n\
                 case 3: r += 100; break;\n\
                 case -1: r -= 5;\n\
                 default: r += 1000; break;\n\
             }\n\
             return r;\n\
         }",
    );
    for &v in &[-1i32, 0, 1, 2, 3, 4] {
        let idx = b.push_input_i32(v);
        b.emit_i32(
            &format!("sw_default_bottom(int(in_bits[{idx}]))"),
            format!("sw_bottom({v})"),
        );
    }
    b.finish()
}

fn gen_early_return_and_nested() -> ExecProgram {
    let mut b = ShaderBuilder::new("cf_early_return_nested", Category::ControlFlow);
    b.add_decl(
        "int early_val(int x) {\n\
             if (x < 0) return -100;\n\
             for (int i = 0; i < 10; i++) {\n\
                 switch (i) {\n\
                     case 3: if (x == 3) return 333; break;\n\
                     case 5: if (x == 5) return 555; continue;\n\
                     default: break;\n\
                 }\n\
                 if (i == x) return i * 10 + 1;\n\
             }\n\
             return 999;\n\
         }\n\
         void early_void(int x, inout int acc) {\n\
             acc += 1;\n\
             if (x == 0) return;\n\
             int k = 0;\n\
             while (k < 5) {\n\
                 k++;\n\
                 acc += k;\n\
                 if (k == x) return;\n\
             }\n\
             acc += 100;\n\
         }",
    );
    for &v in &[-2i32, 0, 2, 3, 5, 7, 12] {
        let idx = b.push_input_i32(v);
        let x = format!("int(in_bits[{idx}])");
        b.emit_i32(&format!("early_val({x})"), format!("early_val({v})"));
        b.line(&format!("int av_{idx} = 0; early_void({x}, av_{idx});"));
        b.emit_i32(&format!("av_{idx}"), format!("early_void({v})"));
    }
    b.line("int post = 42;");
    b.emit_i32("post", "before main early return");
    b.line("if (int(in_bits[1]) == 0) { return; }");
    b.emit_i32("9999", "unreachable after main early return");
    b.finish()
}

fn gen_nested_switch_do_while_460() -> ExecProgram {
    let mut b =
        ShaderBuilder::new("cf_nested_switch_dowhile_460", Category::ControlFlow).version(460);
    b.add_decl(
        "int nested_sw(int a, int b) {\n\
             const int K1 = 1;\n\
             const int K2 = K1 + 1;\n\
             int r = 0;\n\
             switch (a) {\n\
                 case K1:\n\
                     switch (b) {\n\
                         case 0: r += 10;\n\
                         case 1: r += 20; break;\n\
                         default: r += 30;\n\
                     }\n\
                     break;\n\
                 case K2:\n\
                     r += 100;\n\
                 default:\n\
                     r += 5;\n\
             }\n\
             return r;\n\
         }\n\
         int dowhile_cond_test(int limit) {\n\
             int i = 0; int acc = 0;\n\
             do {\n\
                 i++;\n\
                 if (i == 2) continue;\n\
                 acc = acc * 10 + i;\n\
             } while (i < limit);\n\
             return acc;\n\
         }",
    );
    for &(a, c) in &[(1, 0), (1, 1), (1, 9), (2, 0), (3, 0)] {
        let ia = b.push_input_i32(a);
        let ib = b.push_input_i32(c);
        b.emit_i32(
            &format!("nested_sw(int(in_bits[{ia}]), int(in_bits[{ib}]))"),
            format!("nested_sw({a},{c})"),
        );
    }
    for &lim in &[0i32, 1, 2, 4] {
        let il = b.push_input_i32(lim);
        b.emit_i32(
            &format!("dowhile_cond_test(int(in_bits[{il}]))"),
            format!("dowhile_cond({lim})"),
        );
    }
    b.finish()
}

/// Deep nesting (for -> while -> do-while -> switch -> if), switch inside loops
/// with `continue` vs `break`, nested switches inside loops, and loops inside switch cases.
fn gen_deep_nesting_switch_loops() -> ExecProgram {
    let mut b = ShaderBuilder::new("cf_deep_nesting_switch_loops", Category::ControlFlow);
    b.add_decl(
        "int sw_in_for(int n, int mode) {\n\
             int acc = 0;\n\
             for (int i = 0; i < n; i++) {\n\
                 int tag = (i + mode) % 6;\n\
                 switch (tag) {\n\
                     case 0: acc += 1; break;\n\
                     case 1: acc += 10; continue;\n\
                     case 2: acc += 100;\n\
                     case 3: acc += 1000; continue;\n\
                     case 4:\n\
                         switch (i % 3) {\n\
                             case 0: acc += 7; break;\n\
                             case 1: acc += 70; continue;\n\
                             default: acc += 700; break;\n\
                         }\n\
                         acc += 3;\n\
                         break;\n\
                     default: acc += 5; break;\n\
                 }\n\
                 acc += 2;\n\
             }\n\
             return acc;\n\
         }\n\
         int sw_in_while_and_dowhile(int n, int seed) {\n\
             int acc = 0;\n\
             int i = 0;\n\
             while (i < n) {\n\
                 i++;\n\
                 switch ((i + seed) % 4) {\n\
                     case 0: acc += 11; continue;\n\
                     case 1: acc += 22; break;\n\
                     case 2:\n\
                         {\n\
                             int j = 0;\n\
                             do {\n\
                                 j++;\n\
                                 switch (j) {\n\
                                     case 1: acc += 3; continue;\n\
                                     case 2: acc += 5; break;\n\
                                     default: acc += 9; break;\n\
                                 }\n\
                                 acc += 1;\n\
                             } while (j < 3);\n\
                         }\n\
                         break;\n\
                     default: acc += 44; continue;\n\
                 }\n\
                 acc += 100;\n\
             }\n\
             return acc;\n\
         }\n\
         int deep_4_levels(int a, int b) {\n\
             int acc = 0;\n\
             for (int i = 0; i < 4; i++) {\n\
                 int j = 0;\n\
                 while (j < 4) {\n\
                     j++;\n\
                     int k = 0;\n\
                     do {\n\
                         k++;\n\
                         int sel = (i + j + k + a) % 5;\n\
                         switch (sel) {\n\
                             case 0:\n\
                                 if (k == b) { acc += 13; continue; }\n\
                                 acc += 1;\n\
                                 break;\n\
                             case 1:\n\
                                 acc += 2;\n\
                                 if (j == 2) break;\n\
                                 acc += 20;\n\
                                 continue;\n\
                             case 2:\n\
                                 acc += 30;\n\
                                 break;\n\
                             default:\n\
                                 acc += sel * 4;\n\
                                 break;\n\
                         }\n\
                         if (k == 2 && i == b) break;\n\
                         acc += 100;\n\
                     } while (k < 3);\n\
                     if (j == a) break;\n\
                 }\n\
                 if (i == 2 && b == 1) continue;\n\
                 acc += 1000;\n\
             }\n\
             return acc;\n\
         }",
    );
    for &n in &[0i32, 3, 7, 11] {
        for &m in &[0i32, 1, 2, 4] {
            let in_n = b.push_input_i32(n);
            let in_m = b.push_input_i32(m);
            b.emit_i32(
                &format!("sw_in_for(int(in_bits[{in_n}]), int(in_bits[{in_m}]))"),
                format!("sw_in_for({n},{m})"),
            );
            b.emit_i32(
                &format!("sw_in_while_and_dowhile(int(in_bits[{in_n}]), int(in_bits[{in_m}]))"),
                format!("sw_in_while_dowhile({n},{m})"),
            );
        }
    }
    for &a in &[0i32, 1, 2, 3] {
        for &c in &[0i32, 1, 2, 3] {
            let ia = b.push_input_i32(a);
            let ic = b.push_input_i32(c);
            b.emit_i32(
                &format!("deep_4_levels(int(in_bits[{ia}]), int(in_bits[{ic}]))"),
                format!("deep_4_levels({a},{c})"),
            );
        }
    }
    b.finish()
}

/// Side effects in loop conditions and steps (`for`, `while`, `do-while`) across
/// normal exit, `continue`, and `break` paths.
fn gen_loop_side_effects_cond_step() -> ExecProgram {
    let mut b = ShaderBuilder::new("cf_loop_side_effects_cond_step", Category::ControlFlow);
    b.add_decl(
        "bool cond_trace(inout int k, int lim, inout int trace) {\n\
             trace = trace * 13 + k + 1;\n\
             return k < lim;\n\
         }\n\
         int step_trace(inout int k, inout int trace) {\n\
             k += 1;\n\
             trace = trace * 7 + k + 2;\n\
             return k;\n\
         }\n\
         int for_side_effects(int lim, int cont_at, int brk_at, out int trace_out) {\n\
             int trace = 1;\n\
             int sum = 0;\n\
             for (int i = 0; cond_trace(i, lim, trace); step_trace(i, trace)) {\n\
                 if (i == cont_at) { sum += 1000; continue; }\n\
                 if (i == brk_at) { sum += 5000; break; }\n\
                 sum += i * 10 + 1;\n\
             }\n\
             trace_out = trace;\n\
             return sum;\n\
         }\n\
         int while_side_effects(int lim, int cont_at, int brk_at, out int trace_out) {\n\
             int trace = 1;\n\
             int sum = 0;\n\
             int i = 0;\n\
             while (cond_trace(i, lim, trace) && ((i++) >= 0)) {\n\
                 if (i == cont_at) { sum += 100; continue; }\n\
                 if (i == brk_at) { sum += 500; break; }\n\
                 sum += i;\n\
             }\n\
             trace_out = trace;\n\
             return sum;\n\
         }\n\
         int dowhile_continue_cond_se(int lim, int cont_at, int brk_at, out int trace_out) {\n\
             int trace = 1;\n\
             int sum = 0;\n\
             int i = 0;\n\
             do {\n\
                 i += 1;\n\
                 if (i == cont_at) { sum += 100; continue; }\n\
                 if (i == brk_at) { sum += 500; break; }\n\
                 sum += i * 3;\n\
             } while (cond_trace(i, lim, trace));\n\
             trace_out = trace;\n\
             return sum;\n\
         }\n\
         int dowhile_nested_continue(int outer_n, int inner_n, out int trace_out) {\n\
             int trace = 1;\n\
             int sum = 0;\n\
             int i = 0;\n\
             do {\n\
                 i++;\n\
                 int j = 0;\n\
                 do {\n\
                     j++;\n\
                     if (j == 2) { sum += 7; continue; }\n\
                     sum += i * 10 + j;\n\
                 } while (cond_trace(j, inner_n, trace));\n\
                 if (i == 2) { sum += 90; continue; }\n\
                 sum += 1000;\n\
             } while (cond_trace(i, outer_n, trace));\n\
             trace_out = trace;\n\
             return sum;\n\
         }",
    );

    let cases = [
        (0, -1, -1),
        (5, -1, -1),
        (5, 2, -1),
        (5, 4, -1),
        (5, 1, 3),
        (5, 3, 1),
        (3, 3, -1),
        (1, 1, -1),
    ];
    for (idx, &(lim, cont_at, brk_at)) in cases.iter().enumerate() {
        let il = b.push_input_i32(lim);
        let ic = b.push_input_i32(cont_at);
        let ib = b.push_input_i32(brk_at);
        b.line(&format!(
            "int tr_f_{idx} = 0; int r_f_{idx} = for_side_effects(int(in_bits[{il}]), int(in_bits[{ic}]), int(in_bits[{ib}]), tr_f_{idx});"
        ));
        b.emit_i32(
            &format!("r_f_{idx}"),
            format!("for_se({lim},{cont_at},{brk_at}) sum"),
        );
        b.emit_i32(
            &format!("tr_f_{idx}"),
            format!("for_se({lim},{cont_at},{brk_at}) trace"),
        );

        b.line(&format!(
            "int tr_w_{idx} = 0; int r_w_{idx} = while_side_effects(int(in_bits[{il}]), int(in_bits[{ic}]), int(in_bits[{ib}]), tr_w_{idx});"
        ));
        b.emit_i32(
            &format!("r_w_{idx}"),
            format!("while_se({lim},{cont_at},{brk_at}) sum"),
        );
        b.emit_i32(
            &format!("tr_w_{idx}"),
            format!("while_se({lim},{cont_at},{brk_at}) trace"),
        );

        b.line(&format!(
            "int tr_d_{idx} = 0; int r_d_{idx} = dowhile_continue_cond_se(int(in_bits[{il}]), int(in_bits[{ic}]), int(in_bits[{ib}]), tr_d_{idx});"
        ));
        b.emit_i32(
            &format!("r_d_{idx}"),
            format!("dowhile_se({lim},{cont_at},{brk_at}) sum"),
        );
        b.emit_i32(
            &format!("tr_d_{idx}"),
            format!("dowhile_se({lim},{cont_at},{brk_at}) trace"),
        );
    }

    for (idx, &(on, inn)) in [(1, 1), (2, 2), (3, 3), (4, 2)].iter().enumerate() {
        let io = b.push_input_i32(on);
        let ii = b.push_input_i32(inn);
        b.line(&format!(
            "int tr_n_{idx} = 0; int r_n_{idx} = dowhile_nested_continue(int(in_bits[{io}]), int(in_bits[{ii}]), tr_n_{idx});"
        ));
        b.emit_i32(
            &format!("r_n_{idx}"),
            format!("dowhile_nested({on},{inn}) sum"),
        );
        b.emit_i32(
            &format!("tr_n_{idx}"),
            format!("dowhile_nested({on},{inn}) trace"),
        );
    }
    b.finish()
}

/// Early returns (value and void) from 3-deep nested loops, switch-in-loop,
/// and do-while/for loops verifying step & condition side effects are skipped on return.
fn gen_early_return_deep_nested() -> ExecProgram {
    let mut b = ShaderBuilder::new("cf_early_return_deep_nested", Category::ControlFlow);
    b.add_decl(
        "bool log_cond(int tag, bool ok, inout int logv) { logv = logv * 11 + tag; return ok; }\n\
         int log_step(inout int i, inout int logv) { i++; logv = logv * 13 + i; return i; }\n\
         int ret_from_3deep(int target_i, int target_j, int target_k, inout int logv) {\n\
             for (int i = 0; log_cond(1, i < 4, logv); log_step(i, logv)) {\n\
                 int j = 0;\n\
                 while (log_cond(2, j < 4, logv)) {\n\
                     int k = 0;\n\
                     do {\n\
                         switch ((i + j + k) % 3) {\n\
                             case 0:\n\
                                 if (i == target_i && j == target_j && k == target_k) {\n\
                                     return i * 100 + j * 10 + k + 1000;\n\
                                 }\n\
                                 break;\n\
                             case 1:\n\
                                 if (i == target_i && j == target_j && k == target_k) {\n\
                                     return i * 100 + j * 10 + k + 2000;\n\
                                 }\n\
                                 k++;\n\
                                 continue;\n\
                             default:\n\
                                 if (i == target_i && j == target_j && k == target_k) {\n\
                                     return i * 100 + j * 10 + k + 3000;\n\
                                 }\n\
                                 break;\n\
                         }\n\
                         k++;\n\
                     } while (log_cond(3, k < 3, logv));\n\
                     j++;\n\
                 }\n\
             }\n\
             return -999;\n\
         }\n\
         void void_ret_3deep(int lim, inout int acc, inout int logv) {\n\
             for (int i = 0; log_cond(5, i < 4, logv); log_step(i, logv)) {\n\
                 for (int j = 0; j < 4; j++) {\n\
                     acc += i * 10 + j;\n\
                     if (acc >= lim) return;\n\
                 }\n\
             }\n\
             acc += 10000;\n\
         }",
    );
    let targets = [
        (0, 0, 0),
        (0, 0, 1),
        (0, 0, 2),
        (0, 1, 2),
        (1, 2, 1),
        (2, 3, 2),
        (3, 3, 2),
        (9, 9, 9),
    ];
    for (idx, &(ti, tj, tk)) in targets.iter().enumerate() {
        let ii = b.push_input_i32(ti);
        let ij = b.push_input_i32(tj);
        let ik = b.push_input_i32(tk);
        b.line(&format!(
            "int lg_{idx} = 1; int rv_{idx} = ret_from_3deep(int(in_bits[{ii}]), int(in_bits[{ij}]), int(in_bits[{ik}]), lg_{idx});"
        ));
        b.emit_i32(
            &format!("rv_{idx}"),
            format!("ret_3deep({ti},{tj},{tk}) val"),
        );
        b.emit_i32(
            &format!("lg_{idx}"),
            format!("ret_3deep({ti},{tj},{tk}) log"),
        );
    }
    for (idx, &lim) in [0i32, 5, 25, 100, 500, 9999].iter().enumerate() {
        let il = b.push_input_i32(lim);
        b.line(&format!(
            "int va_{idx} = 0; int vl_{idx} = 1; void_ret_3deep(int(in_bits[{il}]), va_{idx}, vl_{idx});"
        ));
        b.emit_i32(&format!("va_{idx}"), format!("void_ret_3deep({lim}) acc"));
        b.emit_i32(&format!("vl_{idx}"), format!("void_ret_3deep({lim}) log"));
    }
    b.finish()
}

/// Short-circuit `&&`, `||`, and `?:` with side effects in every GLSL condition position:
/// `if`, `else if`, `while`, `for` cond, `do-while` cond (incl. via `continue`),
/// ternary cond & branches, initializer, assignment, call argument, and `return`.
fn gen_short_circuit_all_cond_positions() -> ExecProgram {
    let mut b = ShaderBuilder::new("cf_short_circuit_all_positions", Category::ControlFlow);
    b.add_decl(
        "int g_sc = 0;\n\
         bool sc(int tag, bool v) { g_sc = g_sc * 10 + tag; return v; }\n\
         int sc_i(int tag, int v) { g_sc = g_sc * 10 + tag; return v; }\n\
         int take_bool(bool b) { return b ? 17 : 29; }\n\
         bool ret_sc(bool a, bool b, bool c) {\n\
             return (sc(1, a) && sc(2, b)) || sc(3, c);\n\
         }\n\
         int test_loops_sc(int limit, bool gate) {\n\
             int acc = 0;\n\
             int i = 0;\n\
             while (sc(1, i < limit) && sc(2, gate || (i < 2))) {\n\
                 acc += i + 1;\n\
                 i++;\n\
             }\n\
             for (int j = 0; sc(3, j < limit) && sc(4, gate || (j != 1)); j++) {\n\
                 if (j == 0) { acc += 10; continue; }\n\
                 acc += j * 10;\n\
             }\n\
             int k = 0;\n\
             do {\n\
                 k++;\n\
                 if (k == 1) { acc += 100; continue; }\n\
                 acc += k * 100;\n\
             } while (sc(5, k < limit) && sc(6, gate || (k < 2)));\n\
             return acc;\n\
         }",
    );
    // All 8 truth-table combinations of (a, b, c).
    for bits in 0..8u32 {
        let a = (bits & 1) != 0;
        let c_b = (bits & 2) != 0;
        let c = (bits & 4) != 0;
        let ia = b.push_input_u32(u32::from(a));
        let ib = b.push_input_u32(u32::from(c_b));
        let ic = b.push_input_u32(u32::from(c));
        let tag = format!("{}{}{}", u32::from(a), u32::from(c_b), u32::from(c));
        b.line(&format!(
            "bool ba_{bits} = in_bits[{ia}] != 0u; bool bb_{bits} = in_bits[{ib}] != 0u; bool bc_{bits} = in_bits[{ic}] != 0u;"
        ));

        // 1. if / else if
        b.line(&format!(
            "g_sc = 0; int r_if_{bits} = 0; \
             if (sc(1, ba_{bits}) && sc(2, bb_{bits})) {{ r_if_{bits} = 1; }} \
             else if (sc(3, bb_{bits}) || sc(4, bc_{bits})) {{ r_if_{bits} = 2; }} \
             else {{ r_if_{bits} = 3; }}"
        ));
        b.emit_i32(&format!("r_if_{bits}"), format!("sc if/elseif({tag}) res"));
        b.emit_i32("g_sc", format!("sc if/elseif({tag}) log"));

        // 2. ternary condition & nested branches
        b.line(&format!(
            "g_sc = 0; int r_t_{bits} = (sc(1, ba_{bits}) || sc(2, bb_{bits})) \
             ? (sc(3, bc_{bits}) ? sc_i(4, 40) : sc_i(5, 50)) \
             : sc_i(6, 60);"
        ));
        b.emit_i32(&format!("r_t_{bits}"), format!("sc ternary({tag}) res"));
        b.emit_i32("g_sc", format!("sc ternary({tag}) log"));

        // 3. variable initializer + assignment + call argument + return
        b.line(&format!(
            "g_sc = 0; bool init_b_{bits} = (sc(1, ba_{bits}) && sc(2, bb_{bits})) || (sc(3, !ba_{bits}) && sc(4, bc_{bits}));"
        ));
        b.emit_bool(&format!("init_b_{bits}"), format!("sc init({tag}) res"));
        b.emit_i32("g_sc", format!("sc init({tag}) log"));

        b.line(&format!(
            "g_sc = 0; bool asg_b_{bits} = false; asg_b_{bits} = sc(1, ba_{bits}) || (sc(2, bb_{bits}) && sc(3, bc_{bits}));"
        ));
        b.emit_bool(&format!("asg_b_{bits}"), format!("sc assign({tag}) res"));
        b.emit_i32("g_sc", format!("sc assign({tag}) log"));

        b.line(&format!(
            "g_sc = 0; int arg_r_{bits} = take_bool(sc(1, ba_{bits}) && (sc(2, bb_{bits}) || sc(3, bc_{bits})));"
        ));
        b.emit_i32(&format!("arg_r_{bits}"), format!("sc call_arg({tag}) res"));
        b.emit_i32("g_sc", format!("sc call_arg({tag}) log"));

        b.line(&format!(
            "g_sc = 0; bool ret_b_{bits} = ret_sc(ba_{bits}, bb_{bits}, bc_{bits});"
        ));
        b.emit_bool(&format!("ret_b_{bits}"), format!("sc return({tag}) res"));
        b.emit_i32("g_sc", format!("sc return({tag}) log"));
    }

    // 4. while, for, and do-while (with continue) conditions across (limit, gate).
    for (idx, &(lim, gate)) in [(0, false), (1, false), (3, false), (3, true)]
        .iter()
        .enumerate()
    {
        let il = b.push_input_i32(lim);
        let ig = b.push_input_u32(u32::from(gate));
        b.line(&format!(
            "g_sc = 0; int lr_{idx} = test_loops_sc(int(in_bits[{il}]), in_bits[{ig}] != 0u);"
        ));
        b.emit_i32(&format!("lr_{idx}"), format!("sc loops({lim},{gate}) acc"));
        b.emit_i32("g_sc", format!("sc loops({lim},{gate}) log"));
    }
    b.finish()
}
