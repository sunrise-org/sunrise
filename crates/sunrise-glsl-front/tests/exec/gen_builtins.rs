use crate::gen_ops::ShaderBuilder;
use crate::harness::{Category, ExecProgram};

pub fn generate() -> Vec<ExecProgram> {
    vec![
        gen_trig(),
        gen_modern_noise(),
        gen_exp(),
        gen_common(),
        gen_common_extra(),
        gen_pack_unpack_norm(),
        gen_pack_unpack_half_default_cap(),
        gen_pack_unpack_half_with_cap(),
        gen_geometric(),
        gen_matrix_builtins(),
        gen_relational(),
        gen_integer_bit(),
        gen_double_f64(),
    ]
}

fn gen_modern_noise() -> ExecProgram {
    let mut b = ShaderBuilder::new("builtins_modern_noise", Category::Builtins).version(460);
    b.push_input_i32(17);
    b.line("int counter = int(in_bits[0]);");
    b.add_decl("#ifdef VULKAN");
    // GLSL §8.15 specifies zero for desktop noise; glslang -V omits it, so the reference uses functions that still evaluate their argument.
    for (width, ty) in [(1, "float"), (2, "vec2"), (3, "vec3"), (4, "vec4")] {
        b.add_decl(&format!(
            "{ty} reference_noise{width}(float x) {{ return {ty}(0.0); }}\n#define noise{width} reference_noise{width}"
        ));
        let call = format!("noise{width}(float(++counter))");
        let label = format!("noise{width} result");
        if width == 1 {
            b.emit_f32(&call, label);
        } else {
            b.emit_vec_f32(&call, width, &label);
        }
        b.emit_i32("counter", format!("counter after noise{width}"));
    }
    b.add_decl("#endif");
    b.finish()
}

fn gen_trig() -> ExecProgram {
    let mut b = ShaderBuilder::new("builtins_trig", Category::Builtins);
    let angles = [
        0.0f32, -0.0, 0.25, -0.25, 0.5, -0.75, 1.0, -1.25, 2.5, -3.0, 45.0, -180.0,
    ];
    for &v in &angles {
        b.push_input_f32(v);
    }
    let unit_base = b.inputs.len();
    let unit = [-1.0f32, -0.75, -0.25, 0.0, 0.25, 0.75, 1.0];
    for &v in &unit {
        b.push_input_f32(v);
    }
    let ge1_base = b.inputs.len();
    let ge1 = [1.0f32, 1.25, 2.5, 5.0];
    for &v in &ge1 {
        b.push_input_f32(v);
    }

    for (i, &v) in angles.iter().enumerate() {
        let x = format!("uintBitsToFloat(in_bits[{i}])");
        for f in [
            "radians", "degrees", "sin", "cos", "tan", "atan", "sinh", "cosh", "tanh", "asinh",
        ] {
            b.emit_f32(&format!("{f}({x})"), format!("{f}({v})"));
        }
    }
    for (i, &v) in unit.iter().enumerate() {
        let x = format!("uintBitsToFloat(in_bits[{}])", unit_base + i);
        b.emit_f32(&format!("asin({x})"), format!("asin({v})"));
        b.emit_f32(&format!("acos({x})"), format!("acos({v})"));
        if v.abs() < 1.0 {
            b.emit_f32(&format!("atanh({x})"), format!("atanh({v})"));
        }
    }
    for (i, &v) in ge1.iter().enumerate() {
        let x = format!("uintBitsToFloat(in_bits[{}])", ge1_base + i);
        b.emit_f32(&format!("acosh({x})"), format!("acosh({v})"));
    }
    for i in [0usize, 2, 3, 6, 7] {
        for j in [0usize, 2, 3, 6, 7] {
            if i == 0 && j == 0 {
                continue;
            }
            let y = format!("uintBitsToFloat(in_bits[{i}])");
            let x = format!("uintBitsToFloat(in_bits[{j}])");
            b.emit_f32(
                &format!("atan({y}, {x})"),
                format!("atan({}, {})", angles[i], angles[j]),
            );
        }
    }
    for n in 2..=4 {
        let a: Vec<String> = (0..n)
            .map(|k| format!("uintBitsToFloat(in_bits[{}])", 2 + k))
            .collect();
        let u: Vec<String> = (0..n)
            .map(|k| format!("uintBitsToFloat(in_bits[{}])", unit_base + 1 + k))
            .collect();
        let g: Vec<String> = (0..n)
            .map(|k| format!("uintBitsToFloat(in_bits[{}])", ge1_base + k))
            .collect();
        b.line(&format!("vec{n} va{n} = vec{n}({});", a.join(", ")));
        b.line(&format!("vec{n} vu{n} = vec{n}({});", u.join(", ")));
        b.line(&format!("vec{n} vg{n} = vec{n}({});", g.join(", ")));
        for f in [
            "radians", "degrees", "sin", "cos", "tan", "atan", "sinh", "cosh", "tanh", "asinh",
        ] {
            b.emit_vec_f32(&format!("{f}(va{n})"), n, &format!("{f}(vec{n})"));
        }
        b.emit_vec_f32(&format!("asin(vu{n})"), n, &format!("asin(vec{n})"));
        b.emit_vec_f32(&format!("acos(vu{n})"), n, &format!("acos(vec{n})"));
        b.emit_vec_f32(&format!("atanh(vu{n})"), n, &format!("atanh(vec{n})"));
        b.emit_vec_f32(&format!("acosh(vg{n})"), n, &format!("acosh(vec{n})"));
        b.emit_vec_f32(
            &format!("atan(va{n}, vg{n})"),
            n,
            &format!("atan(vec{n},vec{n})"),
        );
    }
    b.finish()
}

fn gen_exp() -> ExecProgram {
    let mut b = ShaderBuilder::new("builtins_exp", Category::Builtins);
    let pos = [0.0625f32, 0.25, 0.5, 1.0, 2.0, 3.5, 10.0, 100.0];
    let any = [-4.0f32, -1.0, -0.5, 0.0, 0.5, 1.0, 2.0, 5.0];
    for &v in &pos {
        b.push_input_f32(v);
    }
    let any_base = b.inputs.len();
    for &v in &any {
        b.push_input_f32(v);
    }
    for (i, &v) in pos.iter().enumerate() {
        let x = format!("uintBitsToFloat(in_bits[{i}])");
        b.emit_f32(&format!("log({x})"), format!("log({v})"));
        b.emit_f32(&format!("log2({x})"), format!("log2({v})"));
        b.emit_f32(&format!("sqrt({x})"), format!("sqrt({v})"));
        b.emit_f32(&format!("inversesqrt({x})"), format!("inversesqrt({v})"));
        for (j, &e) in any.iter().enumerate() {
            let y = format!("uintBitsToFloat(in_bits[{}])", any_base + j);
            b.emit_f32(&format!("pow({x}, {y})"), format!("pow({v}, {e})"));
        }
    }
    for (i, &v) in any.iter().enumerate() {
        let x = format!("uintBitsToFloat(in_bits[{}])", any_base + i);
        b.emit_f32(&format!("exp({x})"), format!("exp({v})"));
        b.emit_f32(&format!("exp2({x})"), format!("exp2({v})"));
    }
    b.emit_f32("sqrt(uintBitsToFloat(in_bits[11]))", "sqrt(0.0)");

    for n in 2..=4 {
        let p: Vec<String> = (0..n)
            .map(|k| format!("uintBitsToFloat(in_bits[{k}])"))
            .collect();
        let y: Vec<String> = (0..n)
            .map(|k| format!("uintBitsToFloat(in_bits[{}])", any_base + k))
            .collect();
        b.line(&format!("vec{n} vp{n} = vec{n}({});", p.join(", ")));
        b.line(&format!("vec{n} vy{n} = vec{n}({});", y.join(", ")));
        for f in ["log", "log2", "sqrt", "inversesqrt"] {
            b.emit_vec_f32(&format!("{f}(vp{n})"), n, &format!("{f}(vec{n})"));
        }
        for f in ["exp", "exp2"] {
            b.emit_vec_f32(&format!("{f}(vy{n})"), n, &format!("{f}(vec{n})"));
        }
        b.emit_vec_f32(
            &format!("pow(vp{n}, vy{n})"),
            n,
            &format!("pow(vec{n}, vec{n})"),
        );
    }
    b.finish()
}

fn gen_common() -> ExecProgram {
    let mut b = ShaderBuilder::new("builtins_common", Category::Builtins);
    let fvals: [(u32, &str); 14] = [
        (0.0f32.to_bits(), "+0.0"),
        ((-0.0f32).to_bits(), "-0.0"),
        (0.5f32.to_bits(), "0.5"),
        ((-0.5f32).to_bits(), "-0.5"),
        (1.5f32.to_bits(), "1.5"),
        ((-1.5f32).to_bits(), "-1.5"),
        (2.5f32.to_bits(), "2.5"),
        ((-2.5f32).to_bits(), "-2.5"),
        (3.75f32.to_bits(), "3.75"),
        ((-3.75f32).to_bits(), "-3.75"),
        (0x0000_0001, "denorm"),
        (f32::INFINITY.to_bits(), "+Inf"),
        (f32::NEG_INFINITY.to_bits(), "-Inf"),
        (0x7fc0_0000, "qNaN"),
    ];
    for &(w, _) in &fvals {
        b.push_input_u32(w);
    }
    let ibase = b.inputs.len();
    let ivals = [-100i32, -1, 0, 1, 100, i32::MAX];
    for &v in &ivals {
        b.push_input_i32(v);
    }
    let ubase = b.inputs.len();
    let uvals = [0u32, 1, 50, 0x8000_0000, u32::MAX];
    for &v in &uvals {
        b.push_input_u32(v);
    }

    for (i, &(_, lbl)) in fvals.iter().enumerate() {
        let x = format!("uintBitsToFloat(in_bits[{i}])");
        for f in [
            "abs",
            "sign",
            "floor",
            "trunc",
            "round",
            "roundEven",
            "ceil",
        ] {
            b.emit_f32(&format!("{f}({x})"), format!("{f}({lbl})"));
        }
        if i < 11 {
            b.emit_f32(&format!("fract({x})"), format!("fract({lbl})"));
            b.emit_f32(&format!("mod({x}, 2.0)"), format!("mod({lbl}, 2.0)"));
            b.emit_f32(&format!("mod({x}, -1.5)"), format!("mod({lbl}, -1.5)"));
        }
        b.emit_bool(&format!("isnan({x})"), format!("isnan({lbl})"));
        b.emit_bool(&format!("isinf({x})"), format!("isinf({lbl})"));
        b.emit_i32(
            &format!("floatBitsToInt({x})"),
            format!("floatBitsToInt({lbl})"),
        );
        b.emit_u32(
            &format!("floatBitsToUint({x})"),
            format!("floatBitsToUint({lbl})"),
        );
    }

    for (i, &v) in ivals.iter().enumerate() {
        let x = format!("int(in_bits[{}])", ibase + i);
        b.emit_i32(&format!("abs({x})"), format!("abs({v})"));
        b.emit_i32(&format!("sign({x})"), format!("sign({v})"));
        b.emit_f32(
            &format!("intBitsToFloat({x})"),
            format!("intBitsToFloat({v})"),
        );
    }
    for (i, &v) in uvals.iter().enumerate() {
        let x = format!("in_bits[{}]", ubase + i);
        b.emit_f32(
            &format!("uintBitsToFloat({x})"),
            format!("uintBitsToFloat({v}u)"),
        );
    }

    b.line("float sf0 = uintBitsToFloat(in_bits[2]); float sf1 = uintBitsToFloat(in_bits[3]); float sf2 = uintBitsToFloat(in_bits[8]);");
    b.line("int si0 = int(in_bits[14]); int si1 = int(in_bits[19]);");
    b.line("uint su0 = in_bits[20]; uint su1 = in_bits[24];");
    b.emit_f32("min(sf0, sf1)", "min(float,float)");
    b.emit_f32("max(sf0, sf1)", "max(float,float)");
    b.emit_f32("clamp(sf2, -1.0, 2.0)", "clamp(float,f,f)");
    b.emit_f32("mix(sf0, sf2, 0.25)", "mix(float,f,f)");
    b.emit_f32("step(sf0, sf2)", "step(float,float)");
    b.emit_f32("smoothstep(-1.0, 2.0, sf0)", "smoothstep(f,f,float)");
    b.emit_i32("min(si0, si1)", "min(int,int)");
    b.emit_i32("max(si0, si1)", "max(int,int)");
    b.emit_i32("clamp(si0, -10, 10)", "clamp(int,i,i)");
    b.emit_u32("min(su0, su1)", "min(uint,uint)");
    b.emit_u32("max(su0, su1)", "max(uint,uint)");
    b.emit_u32("clamp(su1, 1u, 100u)", "clamp(uint,u,u)");

    for n in 2..=4 {
        let fa: Vec<String> = (0..n)
            .map(|k| format!("uintBitsToFloat(in_bits[{}])", 2 + k))
            .collect();
        let fb: Vec<String> = (0..n)
            .map(|k| format!("uintBitsToFloat(in_bits[{}])", 6 + k))
            .collect();
        b.line(&format!("vec{n} fa{n} = vec{n}({});", fa.join(", ")));
        b.line(&format!("vec{n} fb{n} = vec{n}({});", fb.join(", ")));
        for f in [
            "abs",
            "sign",
            "floor",
            "trunc",
            "round",
            "roundEven",
            "ceil",
            "fract",
        ] {
            b.emit_vec_f32(&format!("{f}(fa{n})"), n, &format!("{f}(vec{n})"));
        }
        b.emit_vec_f32(
            &format!("mod(fa{n}, fb{n})"),
            n,
            &format!("mod(vec{n}, vec{n})"),
        );
        b.emit_vec_f32(
            &format!("mod(fa{n}, 1.5)"),
            n,
            &format!("mod(vec{n}, float)"),
        );
        b.emit_vec_f32(
            &format!("min(fa{n}, fb{n})"),
            n,
            &format!("min(vec{n}, vec{n})"),
        );
        b.emit_vec_f32(
            &format!("min(fa{n}, 0.0)"),
            n,
            &format!("min(vec{n}, float)"),
        );
        b.emit_vec_f32(
            &format!("max(fa{n}, fb{n})"),
            n,
            &format!("max(vec{n}, vec{n})"),
        );
        b.emit_vec_f32(
            &format!("max(fa{n}, 0.0)"),
            n,
            &format!("max(vec{n}, float)"),
        );
        b.emit_vec_f32(
            &format!("clamp(fa{n}, -1.0, 1.0)"),
            n,
            &format!("clamp(vec{n}, f, f)"),
        );
        b.emit_vec_f32(
            &format!("clamp(fa{n}, vec{n}(-2.0), vec{n}(2.0))"),
            n,
            &format!("clamp(vec{n}, v, v)"),
        );
        b.emit_vec_f32(
            &format!("mix(fa{n}, fb{n}, 0.25)"),
            n,
            &format!("mix(vec{n}, v, f)"),
        );
        b.emit_vec_f32(
            &format!("mix(fa{n}, fb{n}, vec{n}(0.25))"),
            n,
            &format!("mix(vec{n}, v, v)"),
        );
        b.emit_vec_f32(&format!("step(0.0, fa{n})"), n, &format!("step(f, vec{n})"));
        b.emit_vec_f32(
            &format!("step(fb{n}, fa{n})"),
            n,
            &format!("step(vec{n}, vec{n})"),
        );
        b.emit_vec_f32(
            &format!("smoothstep(-2.0, 2.0, fa{n})"),
            n,
            &format!("smoothstep(f,f,vec{n})"),
        );
        b.emit_vec_f32(
            &format!("smoothstep(vec{n}(-2.0), vec{n}(2.0), fa{n})"),
            n,
            &format!("smoothstep(v,v,vec{n})"),
        );
        b.emit_vec_bool(&format!("isnan(fa{n})"), n, &format!("isnan(vec{n})"));
        b.emit_vec_bool(&format!("isinf(fa{n})"), n, &format!("isinf(vec{n})"));
        b.emit_vec_i32(
            &format!("floatBitsToInt(fa{n})"),
            n,
            &format!("floatBitsToInt(vec{n})"),
        );
        b.emit_vec_u32(
            &format!("floatBitsToUint(fa{n})"),
            n,
            &format!("floatBitsToUint(vec{n})"),
        );

        let ia: Vec<String> = (0..n)
            .map(|k| format!("int(in_bits[{}])", ibase + k))
            .collect();
        let ib: Vec<String> = (0..n)
            .map(|k| format!("int(in_bits[{}])", ibase + 1 + k))
            .collect();
        b.line(&format!("ivec{n} ia{n} = ivec{n}({});", ia.join(", ")));
        b.line(&format!("ivec{n} ib{n} = ivec{n}({});", ib.join(", ")));
        b.emit_vec_i32(&format!("abs(ia{n})"), n, &format!("abs(ivec{n})"));
        b.emit_vec_i32(&format!("sign(ia{n})"), n, &format!("sign(ivec{n})"));
        b.emit_vec_i32(
            &format!("min(ia{n}, ib{n})"),
            n,
            &format!("min(ivec{n}, ivec{n})"),
        );
        b.emit_vec_i32(&format!("min(ia{n}, 0)"), n, &format!("min(ivec{n}, int)"));
        b.emit_vec_i32(
            &format!("max(ia{n}, ib{n})"),
            n,
            &format!("max(ivec{n}, ivec{n})"),
        );
        b.emit_vec_i32(&format!("max(ia{n}, 0)"), n, &format!("max(ivec{n}, int)"));
        b.emit_vec_i32(
            &format!("clamp(ia{n}, -5, 5)"),
            n,
            &format!("clamp(ivec{n}, i, i)"),
        );
        b.emit_vec_i32(
            &format!("clamp(ia{n}, ivec{n}(-5), ivec{n}(5))"),
            n,
            &format!("clamp(ivec{n}, iv, iv)"),
        );
        b.emit_vec_f32(
            &format!("intBitsToFloat(ia{n})"),
            n,
            &format!("intBitsToFloat(ivec{n})"),
        );

        let ua: Vec<String> = (0..n).map(|k| format!("in_bits[{}]", ubase + k)).collect();
        let ub: Vec<String> = (0..n)
            .map(|k| format!("in_bits[{}]", ubase + 1 + k))
            .collect();
        b.line(&format!("uvec{n} ua{n} = uvec{n}({});", ua.join(", ")));
        b.line(&format!("uvec{n} ub{n} = uvec{n}({});", ub.join(", ")));
        b.emit_vec_u32(
            &format!("min(ua{n}, ub{n})"),
            n,
            &format!("min(uvec{n}, uvec{n})"),
        );
        b.emit_vec_u32(
            &format!("min(ua{n}, 10u)"),
            n,
            &format!("min(uvec{n}, uint)"),
        );
        b.emit_vec_u32(
            &format!("max(ua{n}, ub{n})"),
            n,
            &format!("max(uvec{n}, uvec{n})"),
        );
        b.emit_vec_u32(
            &format!("max(ua{n}, 10u)"),
            n,
            &format!("max(uvec{n}, uint)"),
        );
        b.emit_vec_u32(
            &format!("clamp(ua{n}, 1u, 100u)"),
            n,
            &format!("clamp(uvec{n}, u, u)"),
        );
        b.emit_vec_u32(
            &format!("clamp(ua{n}, uvec{n}(1u), uvec{n}(100u))"),
            n,
            &format!("clamp(uvec{n}, uv, uv)"),
        );
        b.emit_vec_f32(
            &format!("uintBitsToFloat(ua{n})"),
            n,
            &format!("uintBitsToFloat(uvec{n})"),
        );
    }
    b.finish()
}

fn gen_common_extra() -> ExecProgram {
    let mut b = ShaderBuilder::new("builtins_common_extra", Category::Builtins);
    let fvals = [
        0.0f32,
        -0.0,
        0.75,
        -1.25,
        3.5,
        -12.875,
        1024.0,
        0.00012207031,
    ];
    for &v in &fvals {
        b.push_input_f32(v);
    }
    let ebase = b.inputs.len();
    let exps = [-5i32, -1, 0, 1, 5, 10];
    for &e in &exps {
        b.push_input_i32(e);
    }
    let bbase = b.inputs.len();
    b.push_input_u32(0);
    b.push_input_u32(1);

    for (i, &v) in fvals.iter().enumerate() {
        let x = format!("uintBitsToFloat(in_bits[{i}])");
        b.line(&format!("float mi_{i}; float mf_{i} = modf({x}, mi_{i});"));
        b.emit_f32(&format!("mf_{i}"), format!("modf({v}) frac"));
        b.emit_f32(&format!("mi_{i}"), format!("modf({v}) int"));

        b.line(&format!("int fe_{i}; float fm_{i} = frexp({x}, fe_{i});"));
        b.emit_f32(&format!("fm_{i}"), format!("frexp({v}) mant"));
        b.emit_i32(&format!("fe_{i}"), format!("frexp({v}) exp"));

        let e = format!("int(in_bits[{}])", ebase + (i % exps.len()));
        b.emit_f32(
            &format!("ldexp({x}, {e})"),
            format!("ldexp({v}, {})", exps[i % exps.len()]),
        );
        b.emit_f32(
            &format!("fma({x}, 1.5, -0.25)"),
            format!("fma({v}, 1.5, -0.25)"),
        );
    }

    b.line(&format!(
        "bool bf = in_bits[{bbase}] != 0u; bool bt = in_bits[{}] != 0u;",
        bbase + 1
    ));
    b.emit_f32("mix(1.5, -2.5, bf)", "mix(f,f,false)");
    b.emit_f32("mix(1.5, -2.5, bt)", "mix(f,f,true)");
    b.emit_i32("mix(-7, 9, bf)", "mix(i,i,false)");
    b.emit_i32("mix(-7, 9, bt)", "mix(i,i,true)");
    b.emit_u32("mix(3u, 8u, bf)", "mix(u,u,false)");
    b.emit_u32("mix(3u, 8u, bt)", "mix(u,u,true)");
    b.emit_bool("mix(false, true, bf)", "mix(b,b,false)");
    b.emit_bool("mix(false, true, bt)", "mix(b,b,true)");

    for n in 2..=4 {
        let xs: Vec<String> = (0..n)
            .map(|k| format!("uintBitsToFloat(in_bits[{}])", 2 + k))
            .collect();
        let es: Vec<String> = (0..n)
            .map(|k| format!("int(in_bits[{}])", ebase + k))
            .collect();
        let bs: Vec<&str> = (0..n)
            .map(|k| if k % 2 == 0 { "bt" } else { "bf" })
            .collect();
        b.line(&format!("vec{n} xv{n} = vec{n}({});", xs.join(", ")));
        b.line(&format!("ivec{n} ev{n} = ivec{n}({});", es.join(", ")));
        b.line(&format!("bvec{n} bv{n} = bvec{n}({});", bs.join(", ")));
        b.line(&format!(
            "vec{n} miv{n}; vec{n} mfv{n} = modf(xv{n}, miv{n});"
        ));
        b.emit_vec_f32(&format!("mfv{n}"), n, &format!("modf(vec{n}) frac"));
        b.emit_vec_f32(&format!("miv{n}"), n, &format!("modf(vec{n}) int"));
        b.line(&format!(
            "ivec{n} fev{n}; vec{n} fmv{n} = frexp(xv{n}, fev{n});"
        ));
        b.emit_vec_f32(&format!("fmv{n}"), n, &format!("frexp(vec{n}) mant"));
        b.emit_vec_i32(&format!("fev{n}"), n, &format!("frexp(vec{n}) exp"));
        b.emit_vec_f32(
            &format!("ldexp(xv{n}, ev{n})"),
            n,
            &format!("ldexp(vec{n}, ivec{n})"),
        );
        b.emit_vec_f32(
            &format!("fma(xv{n}, vec{n}(1.5), vec{n}(-0.5))"),
            n,
            &format!("fma(vec{n})"),
        );
        b.emit_vec_f32(
            &format!("mix(xv{n}, -xv{n}, bv{n})"),
            n,
            &format!("mix(vec{n}, vec{n}, bvec{n})"),
        );
        b.emit_vec_i32(
            &format!("mix(ev{n}, -ev{n}, bv{n})"),
            n,
            &format!("mix(ivec{n}, ivec{n}, bvec{n})"),
        );
        b.emit_vec_u32(
            &format!("mix(uvec{n}(1u), uvec{n}(9u), bv{n})"),
            n,
            &format!("mix(uvec{n}, uvec{n}, bvec{n})"),
        );
        b.emit_vec_bool(
            &format!("mix(bvec{n}(false), bvec{n}(true), bv{n})"),
            n,
            &format!("mix(bvec{n}, bvec{n}, bvec{n})"),
        );
    }
    b.finish()
}

fn gen_pack_unpack_norm() -> ExecProgram {
    let mut b = ShaderBuilder::new("builtins_pack_unpack_norm", Category::Builtins);
    let v2s: [(f32, f32); 6] = [
        (0.0, 1.0),
        (-1.0, 1.0),
        (0.5, -0.5),
        (-2.0, 2.0),
        (0.25, 0.75),
        (-0.0, 0.0),
    ];
    for &(x, y) in &v2s {
        let i0 = b.push_input_f32(x);
        let i1 = b.push_input_f32(y);
        let v = format!("vec2(uintBitsToFloat(in_bits[{i0}]), uintBitsToFloat(in_bits[{i1}]))");
        b.emit_u32(
            &format!("packUnorm2x16({v})"),
            format!("packUnorm2x16({x},{y})"),
        );
        b.emit_u32(
            &format!("packSnorm2x16({v})"),
            format!("packSnorm2x16({x},{y})"),
        );
    }
    let v4s: [[f32; 4]; 5] = [
        [0.0, 0.25, 0.5, 1.0],
        [-1.0, -0.5, 0.5, 1.0],
        [-2.0, 0.0, 0.75, 2.0],
        [0.1, 0.2, 0.8, 0.9],
        [-0.9, -0.1, 0.1, 0.9],
    ];
    for &arr in &v4s {
        let idxs: Vec<usize> = arr.iter().map(|&f| b.push_input_f32(f)).collect();
        let v = format!(
            "vec4(uintBitsToFloat(in_bits[{}]), uintBitsToFloat(in_bits[{}]), uintBitsToFloat(in_bits[{}]), uintBitsToFloat(in_bits[{}]))",
            idxs[0], idxs[1], idxs[2], idxs[3]
        );
        b.emit_u32(
            &format!("packUnorm4x8({v})"),
            format!("packUnorm4x8({arr:?})"),
        );
        b.emit_u32(
            &format!("packSnorm4x8({v})"),
            format!("packSnorm4x8({arr:?})"),
        );
    }
    let packed: [u32; 6] = [
        0x0000_0000,
        0xffff_ffff,
        0x8000_7fff,
        0x8080_7f7f,
        0x0001_8001,
        0x1234_5678,
    ];
    for &w in &packed {
        let idx = b.push_input_u32(w);
        let u = format!("in_bits[{idx}]");
        b.emit_vec_f32(
            &format!("unpackUnorm2x16({u})"),
            2,
            &format!("unpackUnorm2x16({w:#x})"),
        );
        b.emit_vec_f32(
            &format!("unpackSnorm2x16({u})"),
            2,
            &format!("unpackSnorm2x16({w:#x})"),
        );
        b.emit_vec_f32(
            &format!("unpackUnorm4x8({u})"),
            4,
            &format!("unpackUnorm4x8({w:#x})"),
        );
        b.emit_vec_f32(
            &format!("unpackSnorm4x8({u})"),
            4,
            &format!("unpackSnorm4x8({w:#x})"),
        );
    }
    b.finish()
}

fn build_pack_unpack_half(name: &str, caps: naga::valid::Capabilities) -> ExecProgram {
    let mut b = ShaderBuilder::new(name, Category::Builtins);
    let v2s: [(f32, f32); 6] = [
        (0.0, 1.0),
        (-1.0, 1.0),
        (0.5, -0.5),
        (-0.0, 0.0),
        (65504.0, -65504.0),
        (0.000061035156, -0.000061035156),
    ];
    for &(x, y) in &v2s {
        let i0 = b.push_input_f32(x);
        let i1 = b.push_input_f32(y);
        let v = format!("vec2(uintBitsToFloat(in_bits[{i0}]), uintBitsToFloat(in_bits[{i1}]))");
        b.emit_u32(
            &format!("packHalf2x16({v})"),
            format!("packHalf2x16({x},{y})"),
        );
    }
    let packed: [u32; 6] = [
        0x0000_0000,
        0x3c00_bc00,
        0x0001_8001,
        0x7bff_fbff,
        0x7c00_fc00,
        0x1234_5678,
    ];
    for &w in &packed {
        let idx = b.push_input_u32(w);
        b.emit_vec_f32(
            &format!("unpackHalf2x16(in_bits[{idx}])"),
            2,
            &format!("unpackHalf2x16({w:#x})"),
        );
    }
    let mut prog = b.finish();
    prog.capabilities = caps;
    prog
}

fn gen_pack_unpack_half_default_cap() -> ExecProgram {
    build_pack_unpack_half(
        "builtins_pack_unpack_half_default_cap",
        naga::valid::Capabilities::empty(),
    )
}

fn gen_pack_unpack_half_with_cap() -> ExecProgram {
    build_pack_unpack_half(
        "builtins_pack_unpack_half_with_cap",
        naga::valid::Capabilities::SHADER_FLOAT16_IN_FLOAT32,
    )
}

fn gen_geometric() -> ExecProgram {
    let mut b = ShaderBuilder::new("builtins_geometric", Category::Builtins);
    let vals = [
        1.0f32, -2.0, 3.0, -4.0, 0.5, 1.5, -2.5, 0.25, 0.6, 0.8, 0.0, -0.6,
    ];
    for &v in &vals {
        b.push_input_f32(v);
    }
    b.line("float a1 = uintBitsToFloat(in_bits[0]); float b1 = uintBitsToFloat(in_bits[1]); float c1 = uintBitsToFloat(in_bits[4]);");
    b.emit_f32("length(a1)", "length(float)");
    b.emit_f32("length(b1)", "length(-float)");
    b.emit_f32("distance(a1, b1)", "distance(float)");
    b.emit_f32("dot(a1, b1)", "dot(float)");
    b.emit_f32("normalize(b1)", "normalize(float)");
    b.emit_f32("faceforward(a1, b1, c1)", "faceforward(float)");
    b.emit_f32("reflect(a1, 1.0)", "reflect(float)");
    b.emit_f32("refract(1.0, -1.0, 0.75)", "refract(float)");

    for n in 2..=4 {
        let pa: Vec<String> = (0..n)
            .map(|k| format!("uintBitsToFloat(in_bits[{k}])"))
            .collect();
        let pb: Vec<String> = (0..n)
            .map(|k| format!("uintBitsToFloat(in_bits[{}])", 4 + k))
            .collect();
        b.line(&format!("vec{n} pa{n} = vec{n}({});", pa.join(", ")));
        b.line(&format!("vec{n} pb{n} = vec{n}({});", pb.join(", ")));
        b.line(&format!("vec{n} na{n} = normalize(pa{n});"));
        b.line(&format!("vec{n} nb{n} = normalize(pb{n});"));
        b.emit_f32(&format!("length(pa{n})"), format!("length(vec{n})"));
        b.emit_f32(
            &format!("distance(pa{n}, pb{n})"),
            format!("distance(vec{n})"),
        );
        b.emit_f32(&format!("dot(pa{n}, pb{n})"), format!("dot(vec{n})"));
        b.emit_vec_f32(&format!("na{n}"), n, &format!("normalize(vec{n})"));
        b.emit_vec_f32(
            &format!("faceforward(pa{n}, pb{n}, na{n})"),
            n,
            &format!("faceforward(vec{n})"),
        );
        b.emit_vec_f32(
            &format!("reflect(na{n}, nb{n})"),
            n,
            &format!("reflect(vec{n})"),
        );
        b.emit_vec_f32(
            &format!("refract(na{n}, nb{n}, 0.75)"),
            n,
            &format!("refract(vec{n},0.75)"),
        );
        b.emit_vec_f32(
            &format!("refract(na{n}, nb{n}, 2.5)"),
            n,
            &format!("refract(vec{n},2.5 tir)"),
        );
    }
    b.emit_vec_f32("cross(pa3, pb3)", 3, "cross(vec3, vec3)");
    b.finish()
}

fn gen_matrix_builtins() -> ExecProgram {
    let mut b = ShaderBuilder::new("builtins_matrix", Category::Builtins);
    for i in 0..32 {
        b.push_input_f32(((i as f32) - 11.0) * 0.5 + 0.25);
    }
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
        let a_elems: Vec<String> = (0..c * r)
            .map(|k| format!("uintBitsToFloat(in_bits[{}])", k % 16))
            .collect();
        let b_elems: Vec<String> = (0..c * r)
            .map(|k| format!("uintBitsToFloat(in_bits[{}])", 16 + (k % 16)))
            .collect();
        b.line(&format!("{ty} ma_{c}_{r} = {ty}({});", a_elems.join(", ")));
        b.line(&format!("{ty} mb_{c}_{r} = {ty}({});", b_elems.join(", ")));
        b.emit_mat(
            &format!("matrixCompMult(ma_{c}_{r}, mb_{c}_{r})"),
            c,
            r,
            &format!("matrixCompMult({ty})"),
        );
        b.emit_mat(
            &format!("transpose(ma_{c}_{r})"),
            r,
            c,
            &format!("transpose({ty})"),
        );
    }
    for r in 2..=4 {
        for c in 2..=4 {
            let vr: Vec<String> = (0..r)
                .map(|k| format!("uintBitsToFloat(in_bits[{k}])"))
                .collect();
            let vc: Vec<String> = (0..c)
                .map(|k| format!("uintBitsToFloat(in_bits[{}])", 8 + k))
                .collect();
            b.emit_mat(
                &format!(
                    "outerProduct(vec{r}({}), vec{c}({}))",
                    vr.join(", "),
                    vc.join(", ")
                ),
                c,
                r,
                &format!("outerProduct(vec{r},vec{c})"),
            );
        }
    }

    b.line("mat2 inv2 = mat2(4.0, 1.0, 2.0, 3.0);");
    b.line("mat3 inv3 = mat3(2.0, 1.0, 0.0, -1.0, 3.0, 2.0, 0.5, -0.5, 4.0);");
    b.line("mat4 inv4 = mat4(3.0, 0.5, -0.25, 0.0, 0.25, 2.0, 0.5, -0.5, -0.5, 0.25, 4.0, 0.25, 0.5, -0.25, 0.5, 2.5);");
    b.line("float eps = uintBitsToFloat(in_bits[0]) * 0.0;");
    b.line("inv2[0][0] += eps; inv3[0][0] += eps; inv4[0][0] += eps;");

    b.emit_f32("determinant(inv2)", "determinant(mat2)");
    b.emit_f32("determinant(inv3)", "determinant(mat3)");
    b.emit_f32("determinant(inv4)", "determinant(mat4)");
    b.emit_mat("inverse(inv2)", 2, 2, "inverse(mat2)");
    b.emit_mat("inverse(inv3)", 3, 3, "inverse(mat3)");
    b.emit_mat("inverse(inv4)", 4, 4, "inverse(mat4)");
    let mut prog = b.finish();
    // GLSL 4.60 §4.7.1: MatrixInverse (glslang) vs analytic adjugate helper (sunrise-glsl-front), <=1 ULP.
    if let Some(slots) = prog.output_slots.get_mut(&1) {
        for slot in slots.iter_mut() {
            if slot.label.starts_with("inverse(mat4)") {
                slot.kind = crate::harness::SlotKind::FloatAllowedUlp {
                    max_ulp: 1,
                    rule: "GLSL 4.60 §4.7.1 MatrixInverse vs analytic adjugate expansion",
                };
            }
        }
    }
    prog
}

fn gen_relational() -> ExecProgram {
    let mut b = ShaderBuilder::new("builtins_relational", Category::Builtins);
    let fbits: [u32; 8] = [
        0.0f32.to_bits(),
        (-0.0f32).to_bits(),
        1.0f32.to_bits(),
        0x7fc0_0000,
        (-1.0f32).to_bits(),
        0.0f32.to_bits(),
        1.0f32.to_bits(),
        1.0f32.to_bits(),
    ];
    for &w in &fbits {
        b.push_input_u32(w);
    }
    let ibase = b.inputs.len();
    for &v in &[-5i32, 0, 5, i32::MIN, -5, 1, 4, i32::MAX] {
        b.push_input_i32(v);
    }
    let ubase = b.inputs.len();
    for &v in &[0u32, 5, 0x8000_0000, u32::MAX, 0, 4, 0x7fff_ffff, u32::MAX] {
        b.push_input_u32(v);
    }
    let bbase = b.inputs.len();
    for &v in &[0u32, 1, 0, 1, 0, 0, 1, 1] {
        b.push_input_u32(v);
    }

    for n in 2..=4 {
        let fa: Vec<String> = (0..n)
            .map(|k| format!("uintBitsToFloat(in_bits[{k}])"))
            .collect();
        let fb: Vec<String> = (0..n)
            .map(|k| format!("uintBitsToFloat(in_bits[{}])", 4 + k))
            .collect();
        let ia: Vec<String> = (0..n)
            .map(|k| format!("int(in_bits[{}])", ibase + k))
            .collect();
        let ib: Vec<String> = (0..n)
            .map(|k| format!("int(in_bits[{}])", ibase + 4 + k))
            .collect();
        let ua: Vec<String> = (0..n).map(|k| format!("in_bits[{}]", ubase + k)).collect();
        let ub: Vec<String> = (0..n)
            .map(|k| format!("in_bits[{}]", ubase + 4 + k))
            .collect();
        let ba: Vec<String> = (0..n)
            .map(|k| format!("(in_bits[{}] != 0u)", bbase + k))
            .collect();
        let bb: Vec<String> = (0..n)
            .map(|k| format!("(in_bits[{}] != 0u)", bbase + 4 + k))
            .collect();

        b.line(&format!(
            "vec{n} fa{n} = vec{n}({}); vec{n} fb{n} = vec{n}({});",
            fa.join(", "),
            fb.join(", ")
        ));
        b.line(&format!(
            "ivec{n} ia{n} = ivec{n}({}); ivec{n} ib{n} = ivec{n}({});",
            ia.join(", "),
            ib.join(", ")
        ));
        b.line(&format!(
            "uvec{n} ua{n} = uvec{n}({}); uvec{n} ub{n} = uvec{n}({});",
            ua.join(", "),
            ub.join(", ")
        ));
        b.line(&format!(
            "bvec{n} ba{n} = bvec{n}({}); bvec{n} bb{n} = bvec{n}({});",
            ba.join(", "),
            bb.join(", ")
        ));

        for f in [
            "lessThan",
            "lessThanEqual",
            "greaterThan",
            "greaterThanEqual",
            "equal",
            "notEqual",
        ] {
            b.emit_vec_bool(&format!("{f}(fa{n}, fb{n})"), n, &format!("{f}(vec{n})"));
            b.emit_vec_bool(&format!("{f}(ia{n}, ib{n})"), n, &format!("{f}(ivec{n})"));
            b.emit_vec_bool(&format!("{f}(ua{n}, ub{n})"), n, &format!("{f}(uvec{n})"));
        }
        b.emit_vec_bool(
            &format!("equal(ba{n}, bb{n})"),
            n,
            &format!("equal(bvec{n})"),
        );
        b.emit_vec_bool(
            &format!("notEqual(ba{n}, bb{n})"),
            n,
            &format!("notEqual(bvec{n})"),
        );
        b.emit_bool(&format!("any(ba{n})"), format!("any(bvec{n})"));
        b.emit_bool(&format!("all(ba{n})"), format!("all(bvec{n})"));
        b.emit_bool(
            &format!("any(bvec{n}(false))"),
            format!("any(all-false bvec{n})"),
        );
        b.emit_bool(
            &format!("all(bvec{n}(true))"),
            format!("all(all-true bvec{n})"),
        );
        b.emit_vec_bool(&format!("not(ba{n})"), n, &format!("not(bvec{n})"));
    }
    b.finish()
}

fn gen_integer_bit() -> ExecProgram {
    let mut b = ShaderBuilder::new("builtins_integer_bit", Category::Builtins);
    let ivals: [i32; 10] = [
        0,
        1,
        -1,
        2,
        -2,
        0x1234_5678,
        -0x1234_5678,
        0x5555_5555,
        i32::MAX,
        i32::MIN,
    ];
    let uvals: [u32; 10] = [
        0,
        1,
        2,
        0x1234_5678,
        0x5555_5555,
        0x7fff_ffff,
        0x8000_0000,
        0xdead_beef,
        0xffff_fffe,
        u32::MAX,
    ];
    for &v in &ivals {
        b.push_input_i32(v);
    }
    let ubase = b.inputs.len();
    for &v in &uvals {
        b.push_input_u32(v);
    }

    for (i, &v) in ivals.iter().enumerate() {
        let x = format!("int(in_bits[{i}])");
        b.emit_i32(
            &format!("bitfieldReverse({x})"),
            format!("bitfieldReverse(int {v})"),
        );
        b.emit_i32(&format!("bitCount({x})"), format!("bitCount(int {v})"));
        b.emit_i32(&format!("findLSB({x})"), format!("findLSB(int {v})"));
        b.emit_i32(&format!("findMSB({x})"), format!("findMSB(int {v})"));
        for &(off, bits) in &[(0, 0), (0, 1), (0, 32), (4, 8), (16, 16), (24, 8)] {
            b.emit_i32(
                &format!("bitfieldExtract({x}, {off}, {bits})"),
                format!("bitfieldExtract(int {v}, {off}, {bits})"),
            );
            b.emit_i32(
                &format!("bitfieldInsert({x}, int(in_bits[5]), {off}, {bits})"),
                format!("bitfieldInsert(int {v}, {off}, {bits})"),
            );
        }
    }
    for (i, &v) in uvals.iter().enumerate() {
        let x = format!("in_bits[{}]", ubase + i);
        b.emit_u32(
            &format!("bitfieldReverse({x})"),
            format!("bitfieldReverse(uint {v:#x})"),
        );
        b.emit_i32(&format!("bitCount({x})"), format!("bitCount(uint {v:#x})"));
        b.emit_i32(&format!("findLSB({x})"), format!("findLSB(uint {v:#x})"));
        b.emit_i32(&format!("findMSB({x})"), format!("findMSB(uint {v:#x})"));
        for &(off, bits) in &[(0, 0), (0, 1), (0, 32), (4, 8), (16, 16), (24, 8)] {
            b.emit_u32(
                &format!("bitfieldExtract({x}, {off}, {bits})"),
                format!("bitfieldExtract(uint {v:#x}, {off}, {bits})"),
            );
            b.emit_u32(
                &format!("bitfieldInsert({x}, in_bits[{}], {off}, {bits})", ubase + 3),
                format!("bitfieldInsert(uint {v:#x}, {off}, {bits})"),
            );
        }
    }

    let pairs_u = [(0usize, 0usize), (1, 9), (6, 6), (7, 8), (9, 9), (0, 1)];
    for (pi, &(ia, ib)) in pairs_u.iter().enumerate() {
        let a = format!("in_bits[{}]", ubase + ia);
        let c = format!("in_bits[{}]", ubase + ib);
        b.line(&format!(
            "uint carry_{pi}; uint sum_{pi} = uaddCarry({a}, {c}, carry_{pi});"
        ));
        b.emit_u32(&format!("sum_{pi}"), format!("uaddCarry sum #{pi}"));
        b.emit_u32(&format!("carry_{pi}"), format!("uaddCarry carry #{pi}"));

        b.line(&format!(
            "uint borrow_{pi}; uint diff_{pi} = usubBorrow({a}, {c}, borrow_{pi});"
        ));
        b.emit_u32(&format!("diff_{pi}"), format!("usubBorrow diff #{pi}"));
        b.emit_u32(&format!("borrow_{pi}"), format!("usubBorrow borrow #{pi}"));

        b.line(&format!(
            "uint msb_{pi}; uint lsb_{pi}; umulExtended({a}, {c}, msb_{pi}, lsb_{pi});"
        ));
        b.emit_u32(&format!("msb_{pi}"), format!("umulExtended msb #{pi}"));
        b.emit_u32(&format!("lsb_{pi}"), format!("umulExtended lsb #{pi}"));
    }

    let pairs_i = [
        (0usize, 0usize),
        (2, 2),
        (5, 6),
        (8, 8),
        (9, 9),
        (8, 9),
        (2, 9),
    ];
    for (pi, &(ia, ib)) in pairs_i.iter().enumerate() {
        let a = format!("int(in_bits[{ia}])");
        let c = format!("int(in_bits[{ib}])");
        b.line(&format!(
            "int imsb_{pi}; int ilsb_{pi}; imulExtended({a}, {c}, imsb_{pi}, ilsb_{pi});"
        ));
        b.emit_i32(&format!("imsb_{pi}"), format!("imulExtended msb #{pi}"));
        b.emit_i32(&format!("ilsb_{pi}"), format!("imulExtended lsb #{pi}"));
    }

    for n in 2..=4 {
        let ia: Vec<String> = (0..n).map(|k| format!("int(in_bits[{}])", 5 + k)).collect();
        let ib: Vec<String> = (0..n).map(|k| format!("int(in_bits[{}])", 6 + k)).collect();
        let ua: Vec<String> = (0..n)
            .map(|k| format!("in_bits[{}]", ubase + 5 + k))
            .collect();
        let ub: Vec<String> = (0..n)
            .map(|k| format!("in_bits[{}]", ubase + 6 + k))
            .collect();
        b.line(&format!(
            "ivec{n} iv{n} = ivec{n}({}); ivec{n} ivb{n} = ivec{n}({});",
            ia.join(", "),
            ib.join(", ")
        ));
        b.line(&format!(
            "uvec{n} uv{n} = uvec{n}({}); uvec{n} uvb{n} = uvec{n}({});",
            ua.join(", "),
            ub.join(", ")
        ));
        b.emit_vec_i32(
            &format!("bitfieldExtract(iv{n}, 4, 12)"),
            n,
            &format!("bitfieldExtract(ivec{n})"),
        );
        b.emit_vec_i32(
            &format!("bitfieldInsert(iv{n}, ivb{n}, 4, 12)"),
            n,
            &format!("bitfieldInsert(ivec{n})"),
        );
        b.emit_vec_i32(
            &format!("bitfieldReverse(iv{n})"),
            n,
            &format!("bitfieldReverse(ivec{n})"),
        );
        b.emit_vec_i32(
            &format!("bitCount(iv{n})"),
            n,
            &format!("bitCount(ivec{n})"),
        );
        b.emit_vec_i32(&format!("findLSB(iv{n})"), n, &format!("findLSB(ivec{n})"));
        b.emit_vec_i32(&format!("findMSB(iv{n})"), n, &format!("findMSB(ivec{n})"));

        b.emit_vec_u32(
            &format!("bitfieldExtract(uv{n}, 4, 12)"),
            n,
            &format!("bitfieldExtract(uvec{n})"),
        );
        b.emit_vec_u32(
            &format!("bitfieldInsert(uv{n}, uvb{n}, 4, 12)"),
            n,
            &format!("bitfieldInsert(uvec{n})"),
        );
        b.emit_vec_u32(
            &format!("bitfieldReverse(uv{n})"),
            n,
            &format!("bitfieldReverse(uvec{n})"),
        );
        b.emit_vec_i32(
            &format!("bitCount(uv{n})"),
            n,
            &format!("bitCount(uvec{n})"),
        );
        b.emit_vec_i32(&format!("findLSB(uv{n})"), n, &format!("findLSB(uvec{n})"));
        b.emit_vec_i32(&format!("findMSB(uv{n})"), n, &format!("findMSB(uvec{n})"));

        b.line(&format!(
            "uvec{n} vc{n}; uvec{n} vs{n} = uaddCarry(uv{n}, uvb{n}, vc{n});"
        ));
        b.emit_vec_u32(&format!("vs{n}"), n, &format!("uaddCarry(uvec{n}) sum"));
        b.emit_vec_u32(&format!("vc{n}"), n, &format!("uaddCarry(uvec{n}) carry"));
        b.line(&format!(
            "uvec{n} vb{n}; uvec{n} vd{n} = usubBorrow(uv{n}, uvb{n}, vb{n});"
        ));
        b.emit_vec_u32(&format!("vd{n}"), n, &format!("usubBorrow(uvec{n}) diff"));
        b.emit_vec_u32(&format!("vb{n}"), n, &format!("usubBorrow(uvec{n}) borrow"));
        b.line(&format!(
            "uvec{n} um{n}; uvec{n} ul{n}; umulExtended(uv{n}, uvb{n}, um{n}, ul{n});"
        ));
        b.emit_vec_u32(&format!("um{n}"), n, &format!("umulExtended(uvec{n}) msb"));
        b.emit_vec_u32(&format!("ul{n}"), n, &format!("umulExtended(uvec{n}) lsb"));
        b.line(&format!(
            "ivec{n} im{n}; ivec{n} il{n}; imulExtended(iv{n}, ivb{n}, im{n}, il{n});"
        ));
        b.emit_vec_i32(&format!("im{n}"), n, &format!("imulExtended(ivec{n}) msb"));
        b.emit_vec_i32(&format!("il{n}"), n, &format!("imulExtended(ivec{n}) lsb"));
    }

    let doff = b.push_input_i32(5);
    let dbits = b.push_input_i32(11);
    b.line(&format!(
        "int doff = int(in_bits[{doff}]); int dbits = int(in_bits[{dbits}]);"
    ));
    b.emit_i32(
        "bitfieldExtract(int(in_bits[5]), doff, dbits)",
        "bitfieldExtract dyn int",
    );
    b.emit_u32(
        "bitfieldExtract(in_bits[17], doff, dbits)",
        "bitfieldExtract dyn uint",
    );
    b.emit_i32(
        "bitfieldInsert(int(in_bits[5]), int(in_bits[6]), doff, dbits)",
        "bitfieldInsert dyn int",
    );
    b.emit_u32(
        "bitfieldInsert(in_bits[17], in_bits[18], doff, dbits)",
        "bitfieldInsert dyn uint",
    );
    b.emit_vec_bool(
        "greaterThanEqual(iv3, uv3)",
        3,
        "greaterThanEqual(ivec3, uvec3) overload",
    );
    b.emit_vec_u32("max(iv2, uv2)", 2, "max(ivec2, uvec2) overload");
    b.emit_vec_u32("clamp(iv3, 0u, 5u)", 3, "clamp(ivec3, uint, uint) overload");
    b.finish()
}

fn gen_double_f64() -> ExecProgram {
    use crate::gpu::{BindingKind, BindingSpec};
    use crate::harness::SlotDesc;
    use std::collections::BTreeMap;

    let inputs_f64: [f64; 6] = [0.5, -2.25, 3.75, 4.0, 1.5, -0.75];
    let mut in_bytes = Vec::with_capacity(inputs_f64.len() * 8);
    for &v in &inputs_f64 {
        in_bytes.extend_from_slice(&v.to_le_bytes());
    }
    let source = "\
#version 450 core
layout(local_size_x = 1) in;
layout(std430, set = 0, binding = 0) readonly buffer In64 {
    double inp[6];
};
layout(std430, set = 0, binding = 1) buffer Out64 {
    double out_d[36];
};
void main() {
    double a = inp[0];
    double b = inp[1];
    double c = inp[2];
    double d = inp[3];
    uint k = 0u;
    out_d[k++] = a + b;
    out_d[k++] = a - c;
    out_d[k++] = b * c;
    out_d[k++] = c / d;
    out_d[k++] = abs(b);
    out_d[k++] = sign(b);
    out_d[k++] = floor(b);
    out_d[k++] = trunc(b);
    out_d[k++] = round(b);
    out_d[k++] = roundEven(2.5lf);
    out_d[k++] = ceil(b);
    out_d[k++] = fract(b);
    out_d[k++] = mod(c, 1.5lf);
    out_d[k++] = min(a, b);
    out_d[k++] = max(a, b);
    out_d[k++] = clamp(c, -1.0lf, 2.0lf);
    out_d[k++] = mix(a, c, 0.25lf);
    out_d[k++] = step(a, c);
    out_d[k++] = smoothstep(-1.0lf, 4.0lf, c);
    out_d[k++] = fma(a, b, c);
    out_d[k++] = sqrt(d);
    out_d[k++] = inversesqrt(d);
    dvec3 v1 = dvec3(a, b, c);
    dvec3 v2 = dvec3(d, inp[4], inp[5]);
    out_d[k++] = length(v1);
    out_d[k++] = distance(v1, v2);
    out_d[k++] = dot(v1, v2);
    dvec3 cr = cross(v1, v2);
    out_d[k++] = cr.x;
    out_d[k++] = cr.y;
    out_d[k++] = cr.z;
    dmat2 m = dmat2(4.0lf, 1.0lf, 2.0lf, 3.0lf);
    m[0][0] += a * 0.0lf;
    out_d[k++] = determinant(m);
    dmat2 im = inverse(m);
    out_d[k++] = im[0][0];
    out_d[k++] = im[0][1];
    out_d[k++] = im[1][0];
    out_d[k++] = im[1][1];
    out_d[k++] = double(3) + double(4u) + double(1.5f);
    out_d[k++] = double(k);
    out_d[k++] = double(v1 == v1 ? 1 : 0);
}
";
    let mut output_slots = BTreeMap::new();
    output_slots.insert(
        1,
        (0..72)
            .map(|i| SlotDesc::bits(format!("f64_word[{i}]")))
            .collect(),
    );
    ExecProgram {
        name: "builtins_double_f64".to_owned(),
        category: Category::Builtins,
        source: source.to_owned(),
        bindings: vec![
            BindingSpec {
                binding: 0,
                kind: BindingKind::StorageRead(in_bytes),
            },
            BindingSpec {
                binding: 1,
                kind: BindingKind::StorageReadWrite {
                    initial: vec![0u8; 36 * 8],
                },
            },
        ],
        workgroups: [1, 1, 1],
        local_size: [1, 1, 1],
        capabilities: naga::valid::Capabilities::FLOAT64,
        output_slots,
        const_runtime_pairs: Vec::new(),
        requires_texture_atomic: false,
        lower_buffer_bools: false,
        requires_f64: true,
    }
}
