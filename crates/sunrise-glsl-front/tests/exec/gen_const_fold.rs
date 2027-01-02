use crate::gen_ops::ShaderBuilder;
use crate::harness::{Category, ConstRuntimePair, ExecProgram, SlotKind};

pub fn generate() -> Vec<ExecProgram> {
    vec![
        gen_const_ops_ctors(),
        gen_const_array_length(),
        gen_const_builtins_common_int(),
        gen_const_builtins_math_geom_mat(),
    ]
}

struct ConstPairBuilder {
    b: ShaderBuilder,
    pairs: Vec<ConstRuntimePair>,
}

impl ConstPairBuilder {
    fn new(name: &str) -> Self {
        Self {
            b: ShaderBuilder::new(name, Category::ConstFold),
            pairs: Vec::new(),
        }
    }

    fn emit_i32_pair(&mut self, const_expr: &str, rt_expr: &str, label: &str) {
        let id = self.pairs.len();
        self.b.line(&format!("const int _ci_{id} = {const_expr};"));
        let cs = self
            .b
            .emit_i32(&format!("_ci_{id}"), format!("const {label}"));
        let rs = self.b.emit_i32(rt_expr, format!("rt {label}"));
        self.pairs.push(ConstRuntimePair {
            binding: 1,
            const_slot: cs,
            runtime_slot: rs,
            label: label.to_owned(),
            kind: SlotKind::Bits,
        });
    }

    fn emit_u32_pair(&mut self, const_expr: &str, rt_expr: &str, label: &str) {
        let id = self.pairs.len();
        self.b.line(&format!("const uint _cu_{id} = {const_expr};"));
        let cs = self
            .b
            .emit_u32(&format!("_cu_{id}"), format!("const {label}"));
        let rs = self.b.emit_u32(rt_expr, format!("rt {label}"));
        self.pairs.push(ConstRuntimePair {
            binding: 1,
            const_slot: cs,
            runtime_slot: rs,
            label: label.to_owned(),
            kind: SlotKind::Bits,
        });
    }

    fn emit_bool_pair(&mut self, const_expr: &str, rt_expr: &str, label: &str) {
        let id = self.pairs.len();
        self.b.line(&format!("const bool _cb_{id} = {const_expr};"));
        let cs = self
            .b
            .emit_bool(&format!("_cb_{id}"), format!("const {label}"));
        let rs = self.b.emit_bool(rt_expr, format!("rt {label}"));
        self.pairs.push(ConstRuntimePair {
            binding: 1,
            const_slot: cs,
            runtime_slot: rs,
            label: label.to_owned(),
            kind: SlotKind::Bits,
        });
    }

    fn emit_f32_pair(&mut self, const_expr: &str, rt_expr: &str, label: &str) {
        let id = self.pairs.len();
        self.b
            .line(&format!("const float _cf_{id} = {const_expr};"));
        let cs = self
            .b
            .emit_f32(&format!("_cf_{id}"), format!("const {label}"));
        let rs = self.b.emit_f32(rt_expr, format!("rt {label}"));
        self.pairs.push(ConstRuntimePair {
            binding: 1,
            const_slot: cs,
            runtime_slot: rs,
            label: label.to_owned(),
            kind: SlotKind::Float,
        });
    }

    fn emit_vec_f32_pair(&mut self, const_expr: &str, rt_expr: &str, n: usize, label: &str) {
        let id = self.pairs.len();
        self.b
            .line(&format!("const vec{n} _cvf_{id} = {const_expr};"));
        self.b.line(&format!("vec{n} _rvf_{id} = {rt_expr};"));
        for c in 0..n {
            let cs = self
                .b
                .emit_f32(&format!("_cvf_{id}[{c}]"), format!("const {label}[{c}]"));
            let rs = self
                .b
                .emit_f32(&format!("_rvf_{id}[{c}]"), format!("rt {label}[{c}]"));
            self.pairs.push(ConstRuntimePair {
                binding: 1,
                const_slot: cs,
                runtime_slot: rs,
                label: format!("{label}[{c}]"),
                kind: SlotKind::Float,
            });
        }
    }

    fn emit_vec_i32_pair(&mut self, const_expr: &str, rt_expr: &str, n: usize, label: &str) {
        let id = self.pairs.len();
        self.b
            .line(&format!("const ivec{n} _cvi_{id} = {const_expr};"));
        self.b.line(&format!("ivec{n} _rvi_{id} = {rt_expr};"));
        for c in 0..n {
            let cs = self
                .b
                .emit_i32(&format!("_cvi_{id}[{c}]"), format!("const {label}[{c}]"));
            let rs = self
                .b
                .emit_i32(&format!("_rvi_{id}[{c}]"), format!("rt {label}[{c}]"));
            self.pairs.push(ConstRuntimePair {
                binding: 1,
                const_slot: cs,
                runtime_slot: rs,
                label: format!("{label}[{c}]"),
                kind: SlotKind::Bits,
            });
        }
    }

    fn emit_vec_u32_pair(&mut self, const_expr: &str, rt_expr: &str, n: usize, label: &str) {
        let id = self.pairs.len();
        self.b
            .line(&format!("const uvec{n} _cvu_{id} = {const_expr};"));
        self.b.line(&format!("uvec{n} _rvu_{id} = {rt_expr};"));
        for c in 0..n {
            let cs = self
                .b
                .emit_u32(&format!("_cvu_{id}[{c}]"), format!("const {label}[{c}]"));
            let rs = self
                .b
                .emit_u32(&format!("_rvu_{id}[{c}]"), format!("rt {label}[{c}]"));
            self.pairs.push(ConstRuntimePair {
                binding: 1,
                const_slot: cs,
                runtime_slot: rs,
                label: format!("{label}[{c}]"),
                kind: SlotKind::Bits,
            });
        }
    }

    fn emit_mat_pair(
        &mut self,
        const_expr: &str,
        rt_expr: &str,
        cols: usize,
        rows: usize,
        label: &str,
    ) {
        let id = self.pairs.len();
        let ty = if cols == rows {
            format!("mat{cols}")
        } else {
            format!("mat{cols}x{rows}")
        };
        self.b.line(&format!("const {ty} _cm_{id} = {const_expr};"));
        self.b.line(&format!("{ty} _rm_{id} = {rt_expr};"));
        for c in 0..cols {
            for r in 0..rows {
                let cs = self.b.emit_f32(
                    &format!("_cm_{id}[{c}][{r}]"),
                    format!("const {label}[{c}][{r}]"),
                );
                let rs = self.b.emit_f32(
                    &format!("_rm_{id}[{c}][{r}]"),
                    format!("rt {label}[{c}][{r}]"),
                );
                self.pairs.push(ConstRuntimePair {
                    binding: 1,
                    const_slot: cs,
                    runtime_slot: rs,
                    label: format!("{label}[{c}][{r}]"),
                    kind: SlotKind::Float,
                });
            }
        }
    }

    fn finish(self) -> ExecProgram {
        let mut prog = self.b.finish();
        prog.const_runtime_pairs = self.pairs;
        prog
    }
}

fn gen_const_ops_ctors() -> ExecProgram {
    let mut p = ConstPairBuilder::new("const_fold_ops_ctors");
    let i_a = p.b.push_input_i32(-17);
    let i_b = p.b.push_input_i32(5);
    let i_c = p.b.push_input_i32(-3);
    let i_max = p.b.push_input_i32(i32::MAX);
    let u_a = p.b.push_input_u32(0xdead_beef);
    let u_b = p.b.push_input_u32(13);
    let f_a = p.b.push_input_f32(-3.25);
    let f_b = p.b.push_input_f32(1.5);

    p.b.line(
        "const int CIA = -17; const int CIB = 5; const int CIC = -3; const int CIMAX = 2147483647;",
    );
    p.b.line("const uint CUA = 0xdeadbeefu; const uint CUB = 13u;");
    p.b.line("const float CFA = -3.25; const float CFB = 1.5;");
    p.b.line(&format!(
        "int ria = int(in_bits[{i_a}]); int rib = int(in_bits[{i_b}]); int ric = int(in_bits[{i_c}]); int rimax = int(in_bits[{i_max}]);"
    ));
    p.b.line(&format!(
        "uint rua = in_bits[{u_a}]; uint rub = in_bits[{u_b}];"
    ));
    p.b.line(&format!(
        "float rfa = uintBitsToFloat(in_bits[{f_a}]); float rfb = uintBitsToFloat(in_bits[{f_b}]);"
    ));

    p.emit_i32_pair("CIA + CIB", "ria + rib", "i + i");
    p.emit_i32_pair("CIMAX + 1", "rimax + 1", "INT_MAX + 1 wrap");
    p.emit_i32_pair("CIA / CIB", "ria / rib", "-17 / 5");
    p.emit_i32_pair("CIA / CIC", "ria / ric", "-17 / -3");
    p.emit_i32_pair("CIB / CIC", "rib / ric", "5 / -3");
    // GLSL 4.60 §5.9: signed `%` is defined only when both operands are non-negative.
    p.emit_i32_pair("(-CIA) % CIB", "(-ria) % rib", "17 % 5");
    p.emit_i32_pair("CIA << 3", "ria << 3", "-17 << 3");
    p.emit_i32_pair("CIA >> 2", "ria >> 2", "-17 >> 2 arith");
    p.emit_i32_pair("~CIA", "~ria", "~(-17)");
    p.emit_i32_pair(
        "(CIA & CIB) | (CIA ^ CIC)",
        "(ria & rib) | (ria ^ ric)",
        "bit ops",
    );

    p.emit_u32_pair("CUA + 0x50000000u", "rua + 0x50000000u", "uint wrap add");
    p.emit_u32_pair("CUB - CUA", "rub - rua", "uint wrap sub");
    p.emit_u32_pair("CUA * CUB", "rua * rub", "uint wrap mul");
    p.emit_u32_pair("CUA / CUB", "rua / rub", "uint div");
    p.emit_u32_pair("CUA % CUB", "rua % rub", "uint mod");
    p.emit_u32_pair("CUA >> 5u", "rua >> 5u", "uint >> 5u");
    p.emit_u32_pair("CUA << 7u", "rua << 7u", "uint << 7u");
    p.emit_u32_pair("~CUA", "~rua", "~uint");

    p.emit_f32_pair("CFA + CFB", "rfa + rfb", "f + f");
    p.emit_f32_pair("CFA - CFB", "rfa - rfb", "f - f");
    p.emit_f32_pair("CFA * CFB", "rfa * rfb", "f * f");
    p.emit_f32_pair("CFA / CFB", "rfa / rfb", "f / f");
    p.emit_f32_pair("-CFA", "-rfa", "-f");
    p.emit_i32_pair("int(CFA)", "int(rfa)", "int(-3.25)");
    p.emit_u32_pair("uint(CFB)", "uint(rfb)", "uint(1.5)");
    p.emit_f32_pair("float(CIA)", "float(ria)", "float(-17)");
    p.emit_f32_pair("float(CUA)", "float(rua)", "float(0xdeadbeefu)");
    p.emit_bool_pair(
        "bool(CIA) && (CFA < CFB)",
        "bool(ria) && (rfa < rfb)",
        "bool&&cmp",
    );
    p.emit_i32_pair(
        "(CFA < CFB) ? CIA : CIB",
        "(rfa < rfb) ? ria : rib",
        "ternary",
    );

    p.emit_vec_f32_pair(
        "vec4(CFA, CFB, 1.0, 2.0).wzyx",
        "vec4(rfa, rfb, 1.0, 2.0).wzyx",
        4,
        "vec4 swizzle",
    );
    p.emit_vec_f32_pair(
        "mat2(1.0, 2.0, 3.0, 4.0) * vec2(CFA, CFB)",
        "mat2(1.0, 2.0, 3.0, 4.0) * vec2(rfa, rfb)",
        2,
        "mat2*vec2",
    );
    p.emit_mat_pair(
        "mat3(mat2(CFA, CFB, 2.0, -1.0))",
        "mat3(mat2(rfa, rfb, 2.0, -1.0))",
        3,
        3,
        "mat3(mat2)",
    );
    p.emit_mat_pair(
        "mat2(1.0, 2.0, 3.0, 4.0) * mat2(CFA, CFB, -1.0, 2.0)",
        "mat2(1.0, 2.0, 3.0, 4.0) * mat2(rfa, rfb, -1.0, 2.0)",
        2,
        2,
        "mat2*mat2",
    );
    p.finish()
}

fn gen_const_array_length() -> ExecProgram {
    let mut p = ConstPairBuilder::new("const_fold_array_length");
    let i_a = p.b.push_input_i32(-17);
    let i_b = p.b.push_input_i32(5);
    let i_c = p.b.push_input_i32(-3);
    p.b.line("const int CIA = -17; const int CIB = 5; const int CIC = -3;");
    p.b.line(&format!(
        "int ria = int(in_bits[{i_a}]); int rib = int(in_bits[{i_b}]); int ric = int(in_bits[{i_c}]);"
    ));
    p.b.line("const int CARR[3] = int[3](CIA, CIB, CIC);");
    p.b.line("int rarr[3] = int[3](ria, rib, ric);");
    p.emit_i32_pair(
        "CARR.length() + CARR[1]",
        "rarr.length() + rarr[1]",
        "array.length + idx",
    );
    p.finish()
}

fn gen_const_builtins_common_int() -> ExecProgram {
    let mut p = ConstPairBuilder::new("const_fold_builtins_common_int");
    let f0 = p.b.push_input_f32(-2.5);
    let f1 = p.b.push_input_f32(1.5);
    let f2 = p.b.push_input_f32(0.75);
    let i0 = p.b.push_input_i32(-0x1234_5678);
    let u0 = p.b.push_input_u32(0xdead_beef);

    p.b.line("const float CF0 = -2.5; const float CF1 = 1.5; const float CF2 = 0.75;");
    p.b.line("const int CI0 = -0x12345678; const uint CU0 = 0xdeadbeefu;");
    p.b.line(&format!(
        "float rf0 = uintBitsToFloat(in_bits[{f0}]); float rf1 = uintBitsToFloat(in_bits[{f1}]); float rf2 = uintBitsToFloat(in_bits[{f2}]);"
    ));
    p.b.line(&format!(
        "int ri0 = int(in_bits[{i0}]); uint ru0 = in_bits[{u0}];"
    ));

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
        p.emit_f32_pair(
            &format!("{f}(CF0)"),
            &format!("{f}(rf0)"),
            &format!("{f}(-2.5)"),
        );
        p.emit_f32_pair(
            &format!("{f}(CF1)"),
            &format!("{f}(rf1)"),
            &format!("{f}(1.5)"),
        );
    }
    p.emit_f32_pair("mod(CF0, CF1)", "mod(rf0, rf1)", "mod(-2.5, 1.5)");
    p.emit_f32_pair("min(CF0, CF1)", "min(rf0, rf1)", "min");
    p.emit_f32_pair("max(CF0, CF1)", "max(rf0, rf1)", "max");
    p.emit_f32_pair("clamp(CF0, -1.0, 1.0)", "clamp(rf0, -1.0, 1.0)", "clamp");
    p.emit_f32_pair("mix(CF0, CF1, CF2)", "mix(rf0, rf1, rf2)", "mix float");
    p.emit_f32_pair("step(CF2, CF1)", "step(rf2, rf1)", "step");
    p.emit_f32_pair(
        "smoothstep(-3.0, 2.0, CF2)",
        "smoothstep(-3.0, 2.0, rf2)",
        "smoothstep",
    );
    p.emit_f32_pair("fma(CF0, CF1, CF2)", "fma(rf0, rf1, rf2)", "fma");
    p.emit_f32_pair("ldexp(CF2, 4)", "ldexp(rf2, 4)", "ldexp");
    p.emit_i32_pair(
        "floatBitsToInt(CF0)",
        "floatBitsToInt(rf0)",
        "floatBitsToInt",
    );
    p.emit_u32_pair(
        "floatBitsToUint(CF0)",
        "floatBitsToUint(rf0)",
        "floatBitsToUint",
    );
    p.emit_f32_pair(
        "intBitsToFloat(CI0)",
        "intBitsToFloat(ri0)",
        "intBitsToFloat",
    );
    p.emit_f32_pair(
        "uintBitsToFloat(CU0)",
        "uintBitsToFloat(ru0)",
        "uintBitsToFloat",
    );

    p.emit_u32_pair(
        "packUnorm2x16(vec2(0.25, 0.75))",
        "packUnorm2x16(vec2(rf2 - 0.5, rf2))",
        "packUnorm2x16",
    );
    p.emit_u32_pair(
        "packSnorm2x16(vec2(-0.5, 0.75))",
        "packSnorm2x16(vec2(rf0 + 2.0, rf2))",
        "packSnorm2x16",
    );
    p.emit_u32_pair(
        "packHalf2x16(vec2(CF1, CF2))",
        "packHalf2x16(vec2(rf1, rf2))",
        "packHalf2x16",
    );
    p.emit_u32_pair(
        "packUnorm4x8(vec4(0.0, 0.25, 0.5, 1.0))",
        "packUnorm4x8(vec4(0.0, rf2 - 0.5, rf2 - 0.25, 1.0))",
        "packUnorm4x8",
    );
    p.emit_u32_pair(
        "packSnorm4x8(vec4(-1.0, -0.5, 0.5, 1.0))",
        "packSnorm4x8(vec4(-1.0, rf0 + 2.0, rf2 - 0.25, 1.0))",
        "packSnorm4x8",
    );
    p.emit_vec_f32_pair(
        "unpackUnorm2x16(0x80004000u)",
        "unpackUnorm2x16(ru0 ^ 0x5eadfeefu)",
        2,
        "unpackUnorm2x16",
    );
    p.emit_vec_f32_pair(
        "unpackSnorm2x16(0x80007fffu)",
        "unpackSnorm2x16(ru0 ^ 0x5eadc110u)",
        2,
        "unpackSnorm2x16",
    );
    p.emit_vec_f32_pair(
        "unpackUnorm4x8(0xff804000u)",
        "unpackUnorm4x8(ru0 ^ 0x212dfeefu)",
        4,
        "unpackUnorm4x8",
    );
    p.emit_vec_f32_pair(
        "unpackSnorm4x8(0x7f40c080u)",
        "unpackSnorm4x8(ru0 ^ 0xa1ed7e6fu)",
        4,
        "unpackSnorm4x8",
    );
    p.emit_vec_f32_pair(
        "mix(vec2(CF0, CF1), vec2(CF1, CF2), bvec2(true, false))",
        "mix(vec2(rf0, rf1), vec2(rf1, rf2), bvec2(true, false))",
        2,
        "mix(vec2,vec2,bvec2)",
    );
    p.emit_vec_f32_pair(
        "unpackHalf2x16(0x3c00bc00u)",
        "unpackHalf2x16(in_bits[4] ^ 0xe2ad02efu)",
        2,
        "unpackHalf2x16",
    );

    p.emit_i32_pair(
        "bitfieldExtract(CI0, 4, 12)",
        "bitfieldExtract(ri0, 4, 12)",
        "bitfieldExtract int",
    );
    p.emit_u32_pair(
        "bitfieldExtract(CU0, 4, 12)",
        "bitfieldExtract(ru0, 4, 12)",
        "bitfieldExtract uint",
    );
    p.emit_i32_pair(
        "bitfieldInsert(CI0, 0x555, 8, 8)",
        "bitfieldInsert(ri0, 0x555, 8, 8)",
        "bitfieldInsert int",
    );
    p.emit_u32_pair(
        "bitfieldInsert(CU0, 0x555u, 8, 8)",
        "bitfieldInsert(ru0, 0x555u, 8, 8)",
        "bitfieldInsert uint",
    );
    p.emit_i32_pair(
        "bitfieldReverse(CI0)",
        "bitfieldReverse(ri0)",
        "bitfieldReverse int",
    );
    p.emit_u32_pair(
        "bitfieldReverse(CU0)",
        "bitfieldReverse(ru0)",
        "bitfieldReverse uint",
    );
    p.emit_i32_pair("bitCount(CI0)", "bitCount(ri0)", "bitCount int");
    p.emit_i32_pair("bitCount(CU0)", "bitCount(ru0)", "bitCount uint");
    p.emit_i32_pair("findLSB(CI0)", "findLSB(ri0)", "findLSB int");
    p.emit_i32_pair("findLSB(CU0)", "findLSB(ru0)", "findLSB uint");
    p.emit_i32_pair("findMSB(CI0)", "findMSB(ri0)", "findMSB int");
    p.emit_i32_pair("findMSB(CU0)", "findMSB(ru0)", "findMSB uint");
    let iz = p.b.push_input_i32(0);
    let im1 = p.b.push_input_i32(-1);
    let im2 = p.b.push_input_i32(-2);
    let imin = p.b.push_input_i32(i32::MIN);
    p.b.line(&format!(
        "int riz = int(in_bits[{iz}]); int rim1 = int(in_bits[{im1}]); int rim2 = int(in_bits[{im2}]); int rimin = int(in_bits[{imin}]);"
    ));
    p.emit_i32_pair("findLSB(0)", "findLSB(riz)", "findLSB(0)");
    p.emit_i32_pair("findMSB(0)", "findMSB(riz)", "findMSB(0)");
    p.emit_i32_pair("findMSB(-1)", "findMSB(rim1)", "findMSB(-1)");
    p.emit_i32_pair("findMSB(-2)", "findMSB(rim2)", "findMSB(-2)");
    p.emit_i32_pair(
        "findMSB(-2147483647 - 1)",
        "findMSB(rimin)",
        "findMSB(INT_MIN)",
    );
    p.emit_i32_pair(
        "bitfieldExtract(-1, 0, 0)",
        "bitfieldExtract(rim1, 0, 0)",
        "bitfieldExtract bits=0",
    );
    p.emit_i32_pair(
        "bitfieldExtract(CI0, 0, 32)",
        "bitfieldExtract(ri0, 0, 32)",
        "bitfieldExtract bits=32",
    );
    p.emit_i32_pair(
        "bitfieldExtract(0x80, 0, 8)",
        "bitfieldExtract(int(in_bits[3]) & 0 | 0x80, 0, 8)",
        "bitfieldExtract sign-ext",
    );

    p.emit_bool_pair(
        "any(lessThan(vec3(CF0, CF1, CF2), vec3(0.0)))",
        "any(lessThan(vec3(rf0, rf1, rf2), vec3(0.0)))",
        "any(lessThan)",
    );
    p.emit_bool_pair(
        "all(greaterThanEqual(ivec2(1, 2), ivec2(1, 1)))",
        "all(greaterThanEqual(ivec2(1, 2), ivec2(1, int(rf1))))",
        "all(greaterThanEqual)",
    );
    p.emit_vec_i32_pair(
        "abs(ivec3(CI0, -1, 5))",
        "abs(ivec3(ri0, -1, 5))",
        3,
        "abs(ivec3)",
    );
    p.emit_vec_u32_pair(
        "min(uvec2(CU0, 5u), uvec2(100u, 3u))",
        "min(uvec2(ru0, 5u), uvec2(100u, 3u))",
        2,
        "min(uvec2)",
    );
    let mut prog = p.finish();
    prog.capabilities = naga::valid::Capabilities::SHADER_FLOAT16_IN_FLOAT32;
    prog
}

fn gen_const_builtins_math_geom_mat() -> ExecProgram {
    let mut p = ConstPairBuilder::new("const_fold_builtins_math_geom_mat");
    let x0 = p.b.push_input_f32(0.5);
    let x1 = p.b.push_input_f32(2.0);
    let x2 = p.b.push_input_f32(4.0);
    let x3 = p.b.push_input_f32(3.0);

    p.b.line("const float CX0 = 0.5; const float CX1 = 2.0; const float CX2 = 4.0; const float CX3 = 3.0;");
    p.b.line(&format!(
        "float rx0 = uintBitsToFloat(in_bits[{x0}]); float rx1 = uintBitsToFloat(in_bits[{x1}]); float rx2 = uintBitsToFloat(in_bits[{x2}]); float rx3 = uintBitsToFloat(in_bits[{x3}]);"
    ));

    p.emit_f32_pair("radians(180.0)", "radians(rx2 * 45.0)", "radians");
    p.emit_f32_pair("degrees(CX0)", "degrees(rx0)", "degrees");
    p.emit_f32_pair("sin(CX0)", "sin(rx0)", "sin(0.5)");
    p.emit_f32_pair("cos(CX0)", "cos(rx0)", "cos(0.5)");
    p.emit_f32_pair("tan(CX0)", "tan(rx0)", "tan(0.5)");
    p.emit_f32_pair("asin(CX0)", "asin(rx0)", "asin(0.5)");
    p.emit_f32_pair("acos(CX0)", "acos(rx0)", "acos(0.5)");
    p.emit_f32_pair("atan(CX0)", "atan(rx0)", "atan(0.5)");
    p.emit_f32_pair("atan(CX3, CX2)", "atan(rx3, rx2)", "atan(3,4)");
    p.emit_f32_pair("sinh(CX0)", "sinh(rx0)", "sinh(0.5)");
    p.emit_f32_pair("cosh(CX0)", "cosh(rx0)", "cosh(0.5)");
    p.emit_f32_pair("tanh(CX0)", "tanh(rx0)", "tanh(0.5)");
    p.emit_f32_pair("asinh(CX0)", "asinh(rx0)", "asinh(0.5)");
    p.emit_f32_pair("acosh(CX1)", "acosh(rx1)", "acosh(2.0)");
    p.emit_f32_pair("atanh(CX0)", "atanh(rx0)", "atanh(0.5)");

    p.emit_f32_pair("pow(CX1, CX3)", "pow(rx1, rx3)", "pow(2,3)");
    p.emit_f32_pair("exp(CX0)", "exp(rx0)", "exp(0.5)");
    p.emit_f32_pair("log(CX1)", "log(rx1)", "log(2.0)");
    p.emit_f32_pair("exp2(CX3)", "exp2(rx3)", "exp2(3.0)");
    p.emit_f32_pair("log2(CX2)", "log2(rx2)", "log2(4.0)");
    p.emit_f32_pair("sqrt(CX2)", "sqrt(rx2)", "sqrt(4.0)");
    p.emit_f32_pair("inversesqrt(CX2)", "inversesqrt(rx2)", "inversesqrt(4.0)");

    p.emit_f32_pair(
        "length(vec2(CX3, CX2))",
        "length(vec2(rx3, rx2))",
        "length(3,4)",
    );
    p.emit_f32_pair(
        "distance(vec2(0.0, 0.0), vec2(CX3, CX2))",
        "distance(vec2(0.0, 0.0), vec2(rx3, rx2))",
        "distance",
    );
    p.emit_f32_pair(
        "dot(vec3(CX0, CX1, CX3), vec3(CX2, CX0, -CX1))",
        "dot(vec3(rx0, rx1, rx3), vec3(rx2, rx0, -rx1))",
        "dot",
    );
    p.emit_vec_f32_pair(
        "cross(vec3(1.0, 2.0, 3.0), vec3(CX2, CX0, -CX1))",
        "cross(vec3(1.0, 2.0, 3.0), vec3(rx2, rx0, -rx1))",
        3,
        "cross",
    );
    p.emit_vec_f32_pair(
        "normalize(vec2(CX3, CX2))",
        "normalize(vec2(rx3, rx2))",
        2,
        "normalize(3,4)",
    );
    p.emit_vec_f32_pair(
        "reflect(vec2(0.6, -0.8), vec2(0.0, 1.0))",
        "reflect(vec2(0.6, -0.8) * (rx1 / 2.0), vec2(0.0, 1.0))",
        2,
        "reflect",
    );

    p.emit_mat_pair(
        "matrixCompMult(mat2(1.0, 2.0, 3.0, 4.0), mat2(CX0, CX1, CX2, CX3))",
        "matrixCompMult(mat2(1.0, 2.0, 3.0, 4.0), mat2(rx0, rx1, rx2, rx3))",
        2,
        2,
        "matrixCompMult",
    );
    p.emit_mat_pair(
        "outerProduct(vec2(CX1, CX3), vec3(CX0, CX1, CX2))",
        "outerProduct(vec2(rx1, rx3), vec3(rx0, rx1, rx2))",
        3,
        2,
        "outerProduct",
    );
    p.emit_mat_pair(
        "transpose(mat2x3(1.0, 2.0, 3.0, CX0, CX1, CX2))",
        "transpose(mat2x3(1.0, 2.0, 3.0, rx0, rx1, rx2))",
        3,
        2,
        "transpose",
    );
    p.emit_f32_pair(
        "determinant(mat2(CX2, 1.0, CX1, CX3))",
        "determinant(mat2(rx2, 1.0, rx1, rx3))",
        "determinant(mat2)",
    );
    p.emit_mat_pair(
        "inverse(mat2(CX2, 1.0, CX1, CX3))",
        "inverse(mat2(rx2, 1.0, rx1, rx3))",
        2,
        2,
        "inverse(mat2)",
    );
    p.emit_f32_pair(
        "determinant(mat3(2.0, 1.0, 0.0, -1.0, 3.0, 2.0, 0.5, -0.5, 4.0))",
        "determinant(mat3(rx1, 1.0, 0.0, -1.0, rx3, rx1, rx0, -rx0, rx2))",
        "determinant(mat3)",
    );
    p.emit_mat_pair(
        "inverse(mat3(2.0, 1.0, 0.0, -1.0, 3.0, 2.0, 0.5, -0.5, 4.0))",
        "inverse(mat3(rx1, 1.0, 0.0, -1.0, rx3, rx1, rx0, -rx0, rx2))",
        3,
        3,
        "inverse(mat3)",
    );
    p.emit_f32_pair(
        "determinant(mat4(3.0, 0.5, 0.0, 0.0, 0.5, 2.0, 0.0, 0.0, 0.0, 0.0, 4.0, 0.5, 0.0, 0.0, 0.5, 2.0))",
        "determinant(mat4(rx3, rx0, 0.0, 0.0, rx0, rx1, 0.0, 0.0, 0.0, 0.0, rx2, rx0, 0.0, 0.0, rx0, rx1))",
        "determinant(mat4)",
    );
    p.emit_mat_pair(
        "inverse(mat4(3.0, 0.5, 0.0, 0.0, 0.5, 2.0, 0.0, 0.0, 0.0, 0.0, 4.0, 0.5, 0.0, 0.0, 0.5, 2.0))",
        "inverse(mat4(rx3, rx0, 0.0, 0.0, rx0, rx1, 0.0, 0.0, 0.0, 0.0, rx2, rx0, 0.0, 0.0, rx0, rx1))",
        4,
        4,
        "inverse(mat4)",
    );
    p.emit_vec_f32_pair(
        "faceforward(vec2(CX3, CX2), vec2(1.0, 0.0), vec2(-1.0, 0.0))",
        "faceforward(vec2(rx3, rx2), vec2(1.0, 0.0), vec2(-1.0, 0.0))",
        2,
        "faceforward",
    );
    p.emit_vec_f32_pair(
        "refract(vec2(0.6, -0.8), vec2(0.0, 1.0), 0.75)",
        "refract(vec2(0.6, -0.8) * (rx1 / 2.0), vec2(0.0, 1.0), 0.75)",
        2,
        "refract",
    );
    let mut prog = p.finish();
    // GLSL 4.60 §4.7.1: transcendental approximations on GPU (Mesa NIR) vs IEEE-754 const-eval.
    for pair in &mut prog.const_runtime_pairs {
        let bound = match pair.label.as_str() {
            "asin(0.5)" | "acos(0.5)" => {
                Some((1024, "GLSL 4.60 §4.7.1 asin/acos GPU polynomial vs const"))
            }
            "atan(0.5)" | "atan(3,4)" => {
                Some((64, "GLSL 4.60 §4.7.1 atan GPU polynomial vs const"))
            }
            "tanh(0.5)" => Some((4, "GLSL 4.60 §4.7.1 tanh GPU vs const")),
            "asinh(0.5)" => Some((8, "GLSL 4.60 §4.7.1 asinh GPU vs const")),
            _ => None,
        };
        if let Some((max_ulp, rule)) = bound {
            pair.kind = SlotKind::FloatAllowedUlp { max_ulp, rule };
        }
    }
    // GLSL 4.60 §4.3.3/§4.7.1: glslang folds float refract literals in double (1 ULP on x=0.45).
    if let Some(slots) = prog.output_slots.get_mut(&1) {
        for slot in slots.iter_mut() {
            if slot.label == "const refract[0]" {
                slot.kind = SlotKind::FloatAllowedUlp {
                    max_ulp: 1,
                    rule: "GLSL 4.60 §4.3.3/§4.7.1 glslang double-precision const refract vs f32",
                };
            }
        }
    }
    prog
}
