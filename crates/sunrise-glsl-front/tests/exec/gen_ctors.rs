use crate::gen_ops::ShaderBuilder;
use crate::harness::{Category, ExecProgram};

pub fn generate() -> Vec<ExecProgram> {
    vec![
        gen_scalar_conversions(),
        gen_vector_ctors(),
        gen_matrix_ctors(),
        gen_array_struct_ctors(),
        gen_swizzles(),
        gen_swizzle_lvalue_nested(),
    ]
}

fn gen_scalar_conversions() -> ExecProgram {
    let mut b = ShaderBuilder::new("ctors_scalar_conv", Category::ConstructorsSwizzles);
    let ivals = [0i32, 1, -1, 42, -42, i32::MAX, i32::MIN];
    let uvals = [0u32, 1, 42, 0x7fff_ffff, 0x8000_0000, u32::MAX];
    let fvals_i: [f32; 9] = [0.0, -0.0, 0.5, -0.5, 1.9, -1.9, 100.75, -100.75, 16777215.0];
    let fvals_u: [f32; 6] = [0.0, 0.5, 1.9, 100.75, 16777215.0, 2147483520.0];
    let fvals_b: [(u32, &str); 7] = [
        (0.0f32.to_bits(), "+0.0"),
        ((-0.0f32).to_bits(), "-0.0"),
        (1.0f32.to_bits(), "1.0"),
        ((-1.0f32).to_bits(), "-1.0"),
        (0x0000_0001, "denorm"),
        (f32::INFINITY.to_bits(), "+Inf"),
        (f32::NEG_INFINITY.to_bits(), "-Inf"),
    ];

    for &v in &ivals {
        let idx = b.push_input_i32(v);
        let x = format!("int(in_bits[{idx}])");
        b.emit_bool(&format!("bool({x})"), format!("bool(int({v}))"));
        b.emit_i32(&format!("int({x})"), format!("int(int({v}))"));
        b.emit_u32(&format!("uint({x})"), format!("uint(int({v}))"));
        b.emit_f32(&format!("float({x})"), format!("float(int({v}))"));
    }
    for &v in &uvals {
        let idx = b.push_input_u32(v);
        let x = format!("in_bits[{idx}]");
        b.emit_bool(&format!("bool({x})"), format!("bool(uint({v}))"));
        b.emit_i32(&format!("int({x})"), format!("int(uint({v}))"));
        b.emit_u32(&format!("uint({x})"), format!("uint(uint({v}))"));
        b.emit_f32(&format!("float({x})"), format!("float(uint({v}))"));
    }
    for &v in &fvals_i {
        let idx = b.push_input_f32(v);
        let x = format!("uintBitsToFloat(in_bits[{idx}])");
        b.emit_i32(&format!("int({x})"), format!("int(float({v}))"));
        b.emit_f32(&format!("float({x})"), format!("float(float({v}))"));
    }
    for &v in &fvals_u {
        let idx = b.push_input_f32(v);
        let x = format!("uintBitsToFloat(in_bits[{idx}])");
        b.emit_u32(&format!("uint({x})"), format!("uint(float({v}))"));
    }
    for &(bits, lbl) in &fvals_b {
        let idx = b.push_input_u32(bits);
        let x = format!("uintBitsToFloat(in_bits[{idx}])");
        b.emit_bool(&format!("bool({x})"), format!("bool(float({lbl}))"));
    }
    let bf = b.push_input_u32(0);
    let bt = b.push_input_u32(1);
    for (idx, lbl) in [(bf, "false"), (bt, "true")] {
        let x = format!("(in_bits[{idx}] != 0u)");
        b.emit_bool(&format!("bool({x})"), format!("bool({lbl})"));
        b.emit_i32(&format!("int({x})"), format!("int({lbl})"));
        b.emit_u32(&format!("uint({x})"), format!("uint({lbl})"));
        b.emit_f32(&format!("float({x})"), format!("float({lbl})"));
    }
    b.finish()
}

fn gen_vector_ctors() -> ExecProgram {
    let mut b = ShaderBuilder::new("ctors_vectors", Category::ConstructorsSwizzles);
    let i0 = b.push_input_i32(-5);
    let i1 = b.push_input_i32(12);
    let u0 = b.push_input_u32(7);
    let f0 = b.push_input_f32(3.25);
    let f1 = b.push_input_f32(-1.75);
    let b0 = b.push_input_u32(0);
    let b1 = b.push_input_u32(1);

    b.line(&format!(
        "int si0 = int(in_bits[{i0}]); int si1 = int(in_bits[{i1}]);"
    ));
    b.line(&format!("uint su0 = in_bits[{u0}];"));
    b.line(&format!(
        "float sf0 = uintBitsToFloat(in_bits[{f0}]); float sf1 = uintBitsToFloat(in_bits[{f1}]);"
    ));
    b.line(&format!(
        "bool sb0 = in_bits[{b0}] != 0u; bool sb1 = in_bits[{b1}] != 0u;"
    ));

    for n in 2..=4 {
        b.emit_vec_f32(&format!("vec{n}(sf0)"), n, &format!("vec{n}(float)"));
        b.emit_vec_f32(&format!("vec{n}(si0)"), n, &format!("vec{n}(int)"));
        b.emit_vec_f32(&format!("vec{n}(su0)"), n, &format!("vec{n}(uint)"));
        b.emit_vec_f32(&format!("vec{n}(sb1)"), n, &format!("vec{n}(bool)"));
        b.emit_vec_i32(&format!("ivec{n}(si0)"), n, &format!("ivec{n}(int)"));
        b.emit_vec_i32(&format!("ivec{n}(sf0)"), n, &format!("ivec{n}(float)"));
        b.emit_vec_i32(&format!("ivec{n}(sb1)"), n, &format!("ivec{n}(bool)"));
        b.emit_vec_u32(&format!("uvec{n}(su0)"), n, &format!("uvec{n}(uint)"));
        b.emit_vec_u32(&format!("uvec{n}(si1)"), n, &format!("uvec{n}(int)"));
        b.emit_vec_u32(&format!("uvec{n}(sb1)"), n, &format!("uvec{n}(bool)"));
        b.emit_vec_bool(&format!("bvec{n}(sb1)"), n, &format!("bvec{n}(bool)"));
        b.emit_vec_bool(&format!("bvec{n}(si0)"), n, &format!("bvec{n}(int)"));
        b.emit_vec_bool(&format!("bvec{n}(sf0)"), n, &format!("bvec{n}(float)"));
    }

    b.line("vec4 v4 = vec4(sf0, sf1, si0, su0);");
    b.line("ivec4 iv4 = ivec4(si0, si1, 0, 9);");
    b.line("uvec4 uv4 = uvec4(su0, 0u, 3u, 8u);");
    b.line("bvec4 bv4 = bvec4(sb0, sb1, sb1, sb0);");

    b.emit_vec_f32("v4", 4, "vec4(f,f,i,u)");
    b.emit_vec_f32("vec4(vec2(sf0, sf1), si0, sb1)", 4, "vec4(vec2,i,b)");
    b.emit_vec_f32("vec4(sf0, vec3(sf1, si1, su0))", 4, "vec4(f,vec3)");
    b.emit_vec_f32("vec4(vec2(sf0, sf1), vec2(su0, si0))", 4, "vec4(vec2,vec2)");
    b.emit_vec_f32("vec3(v4)", 3, "vec3(vec4) trunc");
    b.emit_vec_f32("vec2(v4)", 2, "vec2(vec4) trunc");
    b.emit_vec_i32("ivec2(iv4)", 2, "ivec2(ivec4) trunc");
    b.emit_vec_u32("uvec3(uv4)", 3, "uvec3(uvec4) trunc");
    b.emit_vec_f32("vec4(iv4)", 4, "vec4(ivec4)");
    b.emit_vec_f32("vec4(uv4)", 4, "vec4(uvec4)");
    b.emit_vec_f32("vec4(bv4)", 4, "vec4(bvec4)");
    b.emit_vec_i32("ivec4(uv4)", 4, "ivec4(uvec4)");
    b.emit_vec_i32("ivec4(bv4)", 4, "ivec4(bvec4)");
    b.emit_vec_u32("uvec4(iv4)", 4, "uvec4(ivec4)");
    b.emit_vec_u32("uvec4(bv4)", 4, "uvec4(bvec4)");
    b.emit_vec_bool("bvec4(v4)", 4, "bvec4(vec4)");
    b.emit_vec_bool("bvec4(iv4)", 4, "bvec4(ivec4)");
    b.emit_vec_bool("bvec4(uv4)", 4, "bvec4(uvec4)");
    b.emit_vec_f32("vec3(iv4)", 3, "vec3(ivec4) cross-trunc");
    b.emit_vec_i32("ivec2(bv4)", 2, "ivec2(bvec4) cross-trunc");
    b.finish()
}

fn gen_matrix_ctors() -> ExecProgram {
    let mut b = ShaderBuilder::new("ctors_matrices", Category::ConstructorsSwizzles);
    for i in 0..16 {
        b.push_input_f32((i as f32) * 0.5 - 3.25);
    }
    b.line("float s = uintBitsToFloat(in_bits[0]);");
    b.line("vec2 v2 = vec2(uintBitsToFloat(in_bits[1]), uintBitsToFloat(in_bits[2]));");
    b.line("vec3 v3 = vec3(uintBitsToFloat(in_bits[3]), uintBitsToFloat(in_bits[4]), uintBitsToFloat(in_bits[5]));");
    b.line("vec4 v4a = vec4(uintBitsToFloat(in_bits[6]), uintBitsToFloat(in_bits[7]), uintBitsToFloat(in_bits[8]), uintBitsToFloat(in_bits[9]));");
    b.line("vec4 v4b = vec4(uintBitsToFloat(in_bits[10]), uintBitsToFloat(in_bits[11]), uintBitsToFloat(in_bits[12]), uintBitsToFloat(in_bits[13]));");

    let dims = [
        (2, 2),
        (3, 3),
        (4, 4),
        (2, 3),
        (2, 4),
        (3, 2),
        (3, 4),
        (4, 2),
        (4, 3),
    ];
    for &(c, r) in &dims {
        let ty = if c == r {
            format!("mat{c}")
        } else {
            format!("mat{c}x{r}")
        };
        b.emit_mat(&format!("{ty}(s)"), c, r, &format!("{ty}(scalar) diag"));
    }

    b.emit_mat("mat2(v4a)", 2, 2, "mat2(vec4)");
    b.emit_mat("mat2(v2, v2 * 2.0)", 2, 2, "mat2(vec2, vec2)");
    b.emit_mat("mat2(v3, s)", 2, 2, "mat2(vec3, float)");
    b.emit_mat("mat2x3(v4a, v2)", 2, 3, "mat2x3(vec4, vec2)");
    b.emit_mat("mat3x2(v4a, v2)", 3, 2, "mat3x2(vec4, vec2)");
    b.emit_mat("mat3(v4a, v4b, s)", 3, 3, "mat3(vec4, vec4, float)");
    b.emit_mat("mat2x4(v4a, v4b)", 2, 4, "mat2x4(vec4, vec4)");

    b.line("mat2 m2 = mat2(v4a);");
    b.line("mat3 m3 = mat3(v4a, v4b, s);");
    b.line("mat4 m4 = mat4(v4a, v4b, v4a + 1.0, v4b - 1.0);");
    b.line("mat2x3 m23 = mat2x3(v4a, v2);");
    b.line("mat3x2 m32 = mat3x2(v4a, v2);");

    b.emit_mat("mat3(m2)", 3, 3, "mat3(mat2) widen");
    b.emit_mat("mat4(m2)", 4, 4, "mat4(mat2) widen");
    b.emit_mat("mat4(m3)", 4, 4, "mat4(mat3) widen");
    b.emit_mat("mat4(m23)", 4, 4, "mat4(mat2x3) widen");
    b.emit_mat("mat4(m32)", 4, 4, "mat4(mat3x2) widen");
    b.emit_mat("mat3x4(m2)", 3, 4, "mat3x4(mat2) widen");
    b.emit_mat("mat2(m4)", 2, 2, "mat2(mat4) shrink");
    b.emit_mat("mat3(m4)", 3, 3, "mat3(mat4) shrink");
    b.emit_mat("mat2x3(m4)", 2, 3, "mat2x3(mat4) shrink");
    b.emit_mat("mat3x2(m4)", 3, 2, "mat3x2(mat4) shrink");
    b.emit_mat("mat2x3(m32)", 2, 3, "mat2x3(mat3x2) reshape");

    let ii = b.push_input_i32(-3);
    let uu = b.push_input_u32(7);
    b.line(&format!(
        "int mi = int(in_bits[{ii}]); uint mu = in_bits[{uu}];"
    ));
    b.emit_mat("mat2(mi)", 2, 2, "mat2(int) diag implicit");
    b.emit_mat("mat2(mi, mu, 2, 3u)", 2, 2, "mat2(int,uint,int,uint)");
    b.emit_mat(
        "mat2(ivec2(mi, 4), uvec2(mu, 5u))",
        2,
        2,
        "mat2(ivec2, uvec2)",
    );
    b.emit_mat("mat2(ivec4(mi, 1, 2, 3))", 2, 2, "mat2(ivec4)");
    b.emit_mat("mat2x3(mu)", 2, 3, "mat2x3(uint) diag implicit");
    b.finish()
}

fn gen_array_struct_ctors() -> ExecProgram {
    let mut b = ShaderBuilder::new("ctors_arrays_structs", Category::ConstructorsSwizzles);
    b.add_decl(
        "struct Inner { float f; ivec2 iv; bool flag; };\n\
         struct Outer { Inner inn; float arr[2]; mat2 m; };",
    );
    b.push_input_i32(-3);
    b.push_input_u32(9);
    b.push_input_f32(2.5);
    b.line("int a = int(in_bits[0]); uint u = in_bits[1]; float f = uintBitsToFloat(in_bits[2]);");
    b.line("float fa[3] = float[3](a, u, f);");
    for i in 0..3 {
        b.emit_f32(&format!("fa[{i}]"), format!("float[3][{i}]"));
    }
    b.line("float fb[] = float[](f, a, 7.0);");
    for i in 0..3 {
        b.emit_f32(&format!("fb[{i}]"), format!("float[][{i}]"));
    }
    b.line("float fc[3] = { a, u, f + 1.0 };");
    for i in 0..3 {
        b.emit_f32(&format!("fc[{i}]"), format!("init-list float[3][{i}]"));
    }
    b.line("int md[2][3] = int[2][3](int[3](a, 2, 3), int[3](4, 5, a + 6));");
    for i in 0..2 {
        for j in 0..3 {
            b.emit_i32(&format!("md[{i}][{j}]"), format!("md[{i}][{j}]"));
        }
    }
    b.line("int md2[2][2] = { { a, 10 }, { 20, a * 2 } };");
    for i in 0..2 {
        for j in 0..2 {
            b.emit_i32(&format!("md2[{i}][{j}]"), format!("md2[{i}][{j}]"));
        }
    }
    b.line("Inner s1 = Inner(a, ivec2(a, int(u)), true);");
    b.line("Outer o1 = Outer(s1, float[2](u, f), mat2(f));");
    b.emit_f32("o1.inn.f", "Outer.inn.f");
    b.emit_vec_i32("o1.inn.iv", 2, "Outer.inn.iv");
    b.emit_bool("o1.inn.flag", "Outer.inn.flag");
    b.emit_f32("o1.arr[0]", "Outer.arr[0]");
    b.emit_f32("o1.arr[1]", "Outer.arr[1]");
    b.emit_mat("o1.m", 2, 2, "Outer.m");
    b.line("Outer o2 = { { f, ivec2(1, 2), false }, { 3, 4u }, mat2(2.0) };");
    b.emit_f32("o2.inn.f", "initlist Outer.inn.f");
    b.emit_f32("o2.arr[0]", "initlist Outer.arr[0]");
    b.emit_f32("o2.arr[1]", "initlist Outer.arr[1]");
    b.emit_mat("o2.m", 2, 2, "initlist Outer.m");
    b.line("struct { int x; float y; } anon_s;");
    b.line("anon_s.x = a + 10; anon_s.y = f * 2.0;");
    b.emit_i32("anon_s.x", "anon struct x");
    b.emit_f32("anon_s.y", "anon struct y");
    b.line("float c_arr[2], c_scalar;");
    b.line("c_arr[0] = f; c_arr[1] = f + 1.0; c_scalar = f + 2.0;");
    b.emit_f32(
        "c_arr[0] + c_arr[1] + c_scalar",
        "comma declarator array then scalar",
    );
    b.finish()
}

fn gen_swizzles() -> ExecProgram {
    let mut b = ShaderBuilder::new("ctors_swizzles", Category::ConstructorsSwizzles);
    b.add_decl("void swap_xy(inout vec2 p) { p = p.yx + vec2(1.0, -1.0); }");
    b.push_input_f32(1.25);
    b.push_input_f32(-2.5);
    b.push_input_f32(3.75);
    b.push_input_f32(-4.0);
    b.push_input_i32(1);

    b.line("vec4 v = vec4(uintBitsToFloat(in_bits[0]), uintBitsToFloat(in_bits[1]), uintBitsToFloat(in_bits[2]), uintBitsToFloat(in_bits[3]));");
    b.line("int idx = int(in_bits[4]);");

    b.emit_f32("v.x", "v.x");
    b.emit_f32("v.g", "v.g");
    b.emit_f32("v.p", "v.p");
    b.emit_f32("v.q", "v.q");
    b.emit_vec_f32("v.wx", 2, "v.wx");
    b.emit_vec_f32("v.ar", 2, "v.ar");
    b.emit_vec_f32("v.ps", 2, "v.ps");
    b.emit_vec_f32("v.zxy", 3, "v.zxy");
    b.emit_vec_f32("v.bgr", 3, "v.bgr");
    b.emit_vec_f32("v.qts", 3, "v.qts");
    b.emit_vec_f32("v.wzyx", 4, "v.wzyx");
    b.emit_vec_f32("v.xxxx", 4, "v.xxxx");
    b.emit_vec_f32("v.abgr", 4, "v.abgr");
    b.emit_vec_f32("v.qpts", 4, "v.qpts");
    b.emit_vec_f32("v.wzyx.yxz", 3, "v.wzyx.yxz");
    b.emit_vec_f32("v.rgba.bbgg.yx", 2, "v.rgba.bbgg.yx");

    b.line("vec4 w = v;");
    b.line("w.zx = vec2(10.0, 20.0);");
    b.emit_vec_f32("w", 4, "assign w.zx");
    b.line("w.wzyx = vec4(1.0, 2.0, 3.0, 4.0);");
    b.emit_vec_f32("w", 4, "assign w.wzyx");
    b.line("w.gba += vec3(0.5, -0.5, 1.5);");
    b.emit_vec_f32("w", 4, "compound w.gba +=");
    b.line("w.qp *= 2.0;");
    b.emit_vec_f32("w", 4, "compound w.qp *=");
    b.line("w.zx = w.xz;");
    b.emit_vec_f32("w", 4, "self-swap w.zx = w.xz");
    b.line("w.y++; --w.w;");
    b.emit_vec_f32("w", 4, "swizzle inc/dec");
    b.line("swap_xy(w.wz);");
    b.emit_vec_f32("w", 4, "inout swizzle w.wz");

    b.line("mat3 m = mat3(1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0);");
    b.emit_vec_f32("m[1].zy", 2, "m[1].zy");
    b.emit_vec_f32("m[idx].zx", 2, "m[dyn].zx");
    b.line("m[1].zy = vec2(-5.0, -6.0);");
    b.line("m[idx].yx += vec2(10.0, 20.0);");
    b.emit_mat("m", 3, 3, "matrix column swizzle assign");
    b.finish()
}

fn gen_swizzle_lvalue_nested() -> ExecProgram {
    let mut b = ShaderBuilder::new(
        "ctors_swizzle_lvalue_nested",
        Category::ConstructorsSwizzles,
    );
    b.add_decl(
        "struct Boxed { vec4 v; mat2 m; };\n\
         vec4 make_v(float x) { return vec4(x, x + 1.0, x + 2.0, x + 3.0); }",
    );
    b.push_input_f32(2.0);
    b.push_input_i32(1);
    b.line("float x = uintBitsToFloat(in_bits[0]); int i = int(in_bits[1]);");
    b.line("Boxed arr[2] = Boxed[2](Boxed(make_v(x), mat2(1.0, 2.0, 3.0, 4.0)), Boxed(make_v(-x), mat2(5.0, 6.0, 7.0, 8.0)));");
    b.line("arr[i].v.zx = make_v(x * 2.0).wy;");
    b.line("arr[i].v.yw *= mat2(1.0, -1.0, 2.0, 3.0);");
    b.line("arr[0].m[i].yx += vec2(10.0, 20.0);");
    b.emit_vec_f32("arr[0].v", 4, "arr[0].v");
    b.emit_vec_f32("arr[1].v", 4, "arr[1].v nested swizzle *= mat2");
    b.emit_mat("arr[0].m", 2, 2, "arr[0].m nested col swizzle");
    b.emit_vec_f32("make_v(x).wzyx", 4, "fn-return swizzle");
    b.finish()
}
