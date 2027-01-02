use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::gpu::{BindingKind, BindingSpec};
use crate::harness::{Category, ExecProgram, SlotDesc};

fn u32s_to_bytes(words: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(words.len() * 4);
    for &w in words {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out
}

pub struct ShaderBuilder {
    name: String,
    category: Category,
    pub inputs: Vec<u32>,
    body: String,
    decls: String,
    pub slots: Vec<SlotDesc>,
    version: u32,
}

impl ShaderBuilder {
    pub fn new(name: impl Into<String>, category: Category) -> Self {
        Self {
            name: name.into(),
            category,
            inputs: Vec::new(),
            body: String::new(),
            decls: String::new(),
            slots: Vec::new(),
            version: 450,
        }
    }

    pub fn version(mut self, version: u32) -> Self {
        self.version = version;
        self
    }

    pub fn push_input_u32(&mut self, v: u32) -> usize {
        let idx = self.inputs.len();
        self.inputs.push(v);
        idx
    }

    pub fn push_input_i32(&mut self, v: i32) -> usize {
        self.push_input_u32(v as u32)
    }

    pub fn push_input_f32(&mut self, v: f32) -> usize {
        self.push_input_u32(v.to_bits())
    }

    pub fn add_decl(&mut self, decl: &str) {
        self.decls.push_str(decl);
        self.decls.push('\n');
    }

    pub fn line(&mut self, s: &str) {
        self.body.push_str("    ");
        self.body.push_str(s);
        self.body.push('\n');
    }

    pub fn emit_u32(&mut self, expr: &str, label: impl Into<String>) -> usize {
        let idx = self.slots.len();
        let _ = writeln!(self.body, "    out_bits[{idx}] = {expr};");
        self.slots.push(SlotDesc::bits(label));
        idx
    }

    pub fn emit_i32(&mut self, expr: &str, label: impl Into<String>) -> usize {
        self.emit_u32(&format!("uint({expr})"), label)
    }

    pub fn emit_bool(&mut self, expr: &str, label: impl Into<String>) -> usize {
        self.emit_u32(&format!("({expr}) ? 1u : 0u"), label)
    }

    pub fn emit_f32(&mut self, expr: &str, label: impl Into<String>) -> usize {
        let idx = self.slots.len();
        let _ = writeln!(self.body, "    out_bits[{idx}] = floatBitsToUint({expr});");
        self.slots.push(SlotDesc::float(label));
        idx
    }

    pub fn emit_vec_f32(&mut self, expr: &str, n: usize, label: &str) {
        let tmp = format!("_vf_{}", self.slots.len());
        let _ = writeln!(self.body, "    vec{n} {tmp} = {expr};");
        for c in 0..n {
            self.emit_f32(&format!("{tmp}[{c}]"), format!("{label}[{c}]"));
        }
    }

    pub fn emit_vec_i32(&mut self, expr: &str, n: usize, label: &str) {
        let tmp = format!("_vi_{}", self.slots.len());
        let _ = writeln!(self.body, "    ivec{n} {tmp} = {expr};");
        for c in 0..n {
            self.emit_i32(&format!("{tmp}[{c}]"), format!("{label}[{c}]"));
        }
    }

    pub fn emit_vec_u32(&mut self, expr: &str, n: usize, label: &str) {
        let tmp = format!("_vu_{}", self.slots.len());
        let _ = writeln!(self.body, "    uvec{n} {tmp} = {expr};");
        for c in 0..n {
            self.emit_u32(&format!("{tmp}[{c}]"), format!("{label}[{c}]"));
        }
    }

    pub fn emit_vec_bool(&mut self, expr: &str, n: usize, label: &str) {
        let tmp = format!("_vb_{}", self.slots.len());
        let _ = writeln!(self.body, "    bvec{n} {tmp} = {expr};");
        for c in 0..n {
            self.emit_bool(&format!("{tmp}[{c}]"), format!("{label}[{c}]"));
        }
    }

    pub fn emit_mat(&mut self, expr: &str, cols: usize, rows: usize, label: &str) {
        let tmp = format!("_m_{}", self.slots.len());
        let ty = if cols == rows {
            format!("mat{cols}")
        } else {
            format!("mat{cols}x{rows}")
        };
        let _ = writeln!(self.body, "    {ty} {tmp} = {expr};");
        for c in 0..cols {
            for r in 0..rows {
                self.emit_f32(&format!("{tmp}[{c}][{r}]"), format!("{label}[{c}][{r}]"));
            }
        }
    }

    pub fn finish(self) -> ExecProgram {
        let mut src = String::new();
        let _ = writeln!(src, "#version {} core", self.version);
        let _ = writeln!(
            src,
            "layout(local_size_x = 1, local_size_y = 1, local_size_z = 1) in;"
        );
        let mut bindings = Vec::new();
        let out_binding = if !self.inputs.is_empty() {
            let _ = writeln!(
                src,
                "layout(std430, set = 0, binding = 0) readonly buffer InBuf {{ uint in_bits[{}]; }};",
                self.inputs.len()
            );
            bindings.push(BindingSpec {
                binding: 0,
                kind: BindingKind::StorageRead(u32s_to_bytes(&self.inputs)),
            });
            1
        } else {
            0
        };
        let out_len = self.slots.len().max(1);
        let _ = writeln!(
            src,
            "layout(std430, set = 0, binding = {out_binding}) buffer OutBuf {{ uint out_bits[{out_len}]; }};"
        );
        bindings.push(BindingSpec {
            binding: out_binding,
            kind: BindingKind::StorageReadWrite {
                initial: vec![0u8; out_len * 4],
            },
        });
        if !self.decls.is_empty() {
            src.push_str(&self.decls);
        }
        src.push_str("void main() {\n");
        src.push_str(&self.body);
        src.push_str("}\n");

        let mut output_slots = BTreeMap::new();
        output_slots.insert(out_binding, self.slots);

        ExecProgram {
            name: self.name,
            category: self.category,
            source: src,
            bindings,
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
}

pub fn generate() -> Vec<ExecProgram> {
    vec![
        gen_int_scalar_grid(),
        gen_uint_scalar_grid(),
        gen_float_scalar_grid(),
        gen_bool_logical(),
        gen_vectors_arith_bit(),
        gen_mixed_implicit_conv(),
        gen_matrices(),
        gen_compound_inc_dec(),
        gen_local_array_inc_dec(),
        gen_version_460_precedence_ternary(),
    ]
}

fn gen_int_scalar_grid() -> ExecProgram {
    let mut b = ShaderBuilder::new("ops_int_scalar_grid", Category::Operators);
    let vals: [i32; 11] = [
        0,
        1,
        -1,
        2,
        -2,
        7,
        -7,
        0x1234_5678,
        -0x1234_5678,
        i32::MAX,
        i32::MIN,
    ];
    let shifts: [i32; 6] = [0, 1, 7, 15, 30, 31];
    for &v in &vals {
        b.push_input_i32(v);
    }
    let shift_base = vals.len();
    for &s in &shifts {
        b.push_input_i32(s);
    }
    for (i, &v) in vals.iter().enumerate() {
        let a = format!("int(in_bits[{i}])");
        b.emit_i32(&format!("+{a}"), format!("+({v})"));
        b.emit_i32(&format!("-{a}"), format!("-({v})"));
        b.emit_i32(&format!("~{a}"), format!("~({v})"));
        for (si, &sh) in shifts.iter().enumerate() {
            let s = format!("int(in_bits[{}])", shift_base + si);
            b.emit_i32(&format!("{a} << {s}"), format!("({v}) << {sh}"));
            b.emit_i32(&format!("{a} >> {s}"), format!("({v}) >> {sh}"));
        }
    }
    for (i, &va) in vals.iter().enumerate() {
        for (j, &vb) in vals.iter().enumerate() {
            let a = format!("int(in_bits[{i}])");
            let c = format!("int(in_bits[{j}])");
            b.emit_i32(&format!("{a} + {c}"), format!("{va} + {vb}"));
            b.emit_i32(&format!("{a} - {c}"), format!("{va} - {vb}"));
            b.emit_i32(&format!("{a} * {c}"), format!("{va} * {vb}"));
            if vb != 0 && !(va == i32::MIN && vb == -1) {
                b.emit_i32(&format!("{a} / {c}"), format!("{va} / {vb}"));
                // GLSL 4.60 §5.9: signed `%` is undefined if either operand is negative.
                if va >= 0 && vb > 0 {
                    b.emit_i32(&format!("{a} % {c}"), format!("{va} % {vb}"));
                }
            }
            b.emit_i32(&format!("{a} & {c}"), format!("{va} & {vb}"));
            b.emit_i32(&format!("{a} | {c}"), format!("{va} | {vb}"));
            b.emit_i32(&format!("{a} ^ {c}"), format!("{va} ^ {vb}"));
            b.emit_bool(&format!("{a} < {c}"), format!("{va} < {vb}"));
            b.emit_bool(&format!("{a} <= {c}"), format!("{va} <= {vb}"));
            b.emit_bool(&format!("{a} > {c}"), format!("{va} > {vb}"));
            b.emit_bool(&format!("{a} >= {c}"), format!("{va} >= {vb}"));
            b.emit_bool(&format!("{a} == {c}"), format!("{va} == {vb}"));
            b.emit_bool(&format!("{a} != {c}"), format!("{va} != {vb}"));
        }
    }
    b.finish()
}

fn gen_uint_scalar_grid() -> ExecProgram {
    let mut b = ShaderBuilder::new("ops_uint_scalar_grid", Category::Operators);
    let vals: [u32; 10] = [
        0,
        1,
        2,
        7,
        31,
        0x5555_5555,
        0x7fff_ffff,
        0x8000_0000,
        0xdead_beef,
        u32::MAX,
    ];
    let shifts: [u32; 6] = [0, 1, 7, 15, 30, 31];
    for &v in &vals {
        b.push_input_u32(v);
    }
    let shift_base = vals.len();
    for &s in &shifts {
        b.push_input_u32(s);
    }
    for (i, &v) in vals.iter().enumerate() {
        let a = format!("in_bits[{i}]");
        b.emit_u32(&format!("+{a}"), format!("+({v}u)"));
        b.emit_u32(&format!("-{a}"), format!("-({v}u)"));
        b.emit_u32(&format!("~{a}"), format!("~({v}u)"));
        for (si, &sh) in shifts.iter().enumerate() {
            let s = format!("in_bits[{}]", shift_base + si);
            b.emit_u32(&format!("{a} << {s}"), format!("{v}u << {sh}u"));
            b.emit_u32(&format!("{a} >> {s}"), format!("{v}u >> {sh}u"));
        }
    }
    for (i, &va) in vals.iter().enumerate() {
        for (j, &vb) in vals.iter().enumerate() {
            let a = format!("in_bits[{i}]");
            let c = format!("in_bits[{j}]");
            b.emit_u32(&format!("{a} + {c}"), format!("{va}u + {vb}u"));
            b.emit_u32(&format!("{a} - {c}"), format!("{va}u - {vb}u"));
            b.emit_u32(&format!("{a} * {c}"), format!("{va}u * {vb}u"));
            if vb != 0 {
                b.emit_u32(&format!("{a} / {c}"), format!("{va}u / {vb}u"));
                b.emit_u32(&format!("{a} % {c}"), format!("{va}u % {vb}u"));
            }
            b.emit_u32(&format!("{a} & {c}"), format!("{va}u & {vb}u"));
            b.emit_u32(&format!("{a} | {c}"), format!("{va}u | {vb}u"));
            b.emit_u32(&format!("{a} ^ {c}"), format!("{va}u ^ {vb}u"));
            b.emit_bool(&format!("{a} < {c}"), format!("{va}u < {vb}u"));
            b.emit_bool(&format!("{a} <= {c}"), format!("{va}u <= {vb}u"));
            b.emit_bool(&format!("{a} > {c}"), format!("{va}u > {vb}u"));
            b.emit_bool(&format!("{a} >= {c}"), format!("{va}u >= {vb}u"));
            b.emit_bool(&format!("{a} == {c}"), format!("{va}u == {vb}u"));
            b.emit_bool(&format!("{a} != {c}"), format!("{va}u != {vb}u"));
        }
    }
    b.finish()
}

fn gen_float_scalar_grid() -> ExecProgram {
    let mut b = ShaderBuilder::new("ops_float_scalar_grid", Category::Operators);
    let bits: [(u32, &str); 13] = [
        (0.0f32.to_bits(), "+0.0"),
        ((-0.0f32).to_bits(), "-0.0"),
        (1.0f32.to_bits(), "1.0"),
        ((-1.0f32).to_bits(), "-1.0"),
        (0.5f32.to_bits(), "0.5"),
        ((-3.25f32).to_bits(), "-3.25"),
        (0x0000_0001, "denorm_min"),
        (0x8000_0001, "-denorm_min"),
        (f32::MAX.to_bits(), "FLT_MAX"),
        ((-f32::MAX).to_bits(), "-FLT_MAX"),
        (f32::INFINITY.to_bits(), "+Inf"),
        (f32::NEG_INFINITY.to_bits(), "-Inf"),
        (0x7fc0_0000, "qNaN"),
    ];
    for &(w, _) in &bits {
        b.push_input_u32(w);
    }
    for (i, &(_, la)) in bits.iter().enumerate() {
        let a = format!("uintBitsToFloat(in_bits[{i}])");
        b.emit_f32(&format!("+{a}"), format!("+({la})"));
        b.emit_f32(&format!("-{a}"), format!("-({la})"));
    }
    for (i, &(_, la)) in bits.iter().enumerate() {
        for (j, &(_, lb)) in bits.iter().enumerate() {
            let a = format!("uintBitsToFloat(in_bits[{i}])");
            let c = format!("uintBitsToFloat(in_bits[{j}])");
            b.emit_f32(&format!("{a} + {c}"), format!("{la} + {lb}"));
            b.emit_f32(&format!("{a} - {c}"), format!("{la} - {lb}"));
            b.emit_f32(&format!("{a} * {c}"), format!("{la} * {lb}"));
            b.emit_f32(&format!("{a} / {c}"), format!("{la} / {lb}"));
            b.emit_bool(&format!("{a} < {c}"), format!("{la} < {lb}"));
            b.emit_bool(&format!("{a} <= {c}"), format!("{la} <= {lb}"));
            b.emit_bool(&format!("{a} > {c}"), format!("{la} > {lb}"));
            b.emit_bool(&format!("{a} >= {c}"), format!("{la} >= {lb}"));
            b.emit_bool(&format!("{a} == {c}"), format!("{la} == {lb}"));
            b.emit_bool(&format!("{a} != {c}"), format!("{la} != {lb}"));
        }
    }
    b.finish()
}

fn gen_bool_logical() -> ExecProgram {
    let mut b = ShaderBuilder::new("ops_bool_logical", Category::Operators);
    b.push_input_u32(0);
    b.push_input_u32(1);
    b.line("bool bf = in_bits[0] != 0u;");
    b.line("bool bt = in_bits[1] != 0u;");
    let bs = [("bf", "false"), ("bt", "true")];
    for &(x, lx) in &bs {
        b.emit_bool(&format!("!{x}"), format!("!{lx}"));
        for &(y, ly) in &bs {
            b.emit_bool(&format!("{x} && {y}"), format!("{lx} && {ly}"));
            b.emit_bool(&format!("{x} || {y}"), format!("{lx} || {ly}"));
            b.emit_bool(&format!("{x} ^^ {y}"), format!("{lx} ^^ {ly}"));
            b.emit_bool(&format!("{x} == {y}"), format!("{lx} == {ly}"));
            b.emit_bool(&format!("{x} != {y}"), format!("{lx} != {ly}"));
        }
    }
    for n in 2..=4 {
        let a_args: Vec<&str> = (0..n)
            .map(|k| if k % 2 == 0 { "bt" } else { "bf" })
            .collect();
        let b_args: Vec<&str> = (0..n).map(|k| if k == 0 { "bf" } else { "bt" }).collect();
        b.line(&format!("bvec{n} ba{n} = bvec{n}({});", a_args.join(", ")));
        b.line(&format!("bvec{n} bb{n} = bvec{n}({});", b_args.join(", ")));
        b.emit_bool(&format!("ba{n} == ba{n}"), format!("bvec{n} eq same"));
        b.emit_bool(&format!("ba{n} != ba{n}"), format!("bvec{n} ne same"));
        b.emit_bool(&format!("ba{n} == bb{n}"), format!("bvec{n} eq diff"));
        b.emit_bool(&format!("ba{n} != bb{n}"), format!("bvec{n} ne diff"));
    }
    b.finish()
}

fn gen_vectors_arith_bit() -> ExecProgram {
    let mut b = ShaderBuilder::new("ops_vectors_arith_bit", Category::Operators);
    let fvals = [1.5f32, -2.25, 0.5, 4.0, -0.5, 3.0, -1.0, 2.0, 2.5, -1.5];
    let ivals = [-17i32, 23, -1, i32::MAX, 5, -3, 2, 7, -4, 3];
    let uvals = [
        0x8000_0001u32,
        0x1234_5678,
        0xffff_ffff,
        7,
        3,
        5,
        11,
        2,
        13,
        4,
    ];
    let svals = [0i32, 1, 3, 15, 2];
    let fbase = 0;
    for &v in &fvals {
        b.push_input_f32(v);
    }
    let ibase = b.inputs.len();
    for &v in &ivals {
        b.push_input_i32(v);
    }
    let ubase = b.inputs.len();
    for &v in &uvals {
        b.push_input_u32(v);
    }
    let sbase = b.inputs.len();
    for &v in &svals {
        b.push_input_i32(v);
    }

    for n in 2..=4 {
        let fa: Vec<String> = (0..n)
            .map(|k| format!("uintBitsToFloat(in_bits[{}])", fbase + k))
            .collect();
        let fb: Vec<String> = (0..n)
            .map(|k| format!("uintBitsToFloat(in_bits[{}])", fbase + 4 + k))
            .collect();
        b.line(&format!("vec{n} fa{n} = vec{n}({});", fa.join(", ")));
        b.line(&format!("vec{n} fb{n} = vec{n}({});", fb.join(", ")));
        b.line(&format!(
            "float fs{n} = uintBitsToFloat(in_bits[{}]);",
            fbase + 8
        ));
        b.emit_vec_f32(&format!("+fa{n}"), n, &format!("+vec{n}"));
        b.emit_vec_f32(&format!("-fa{n}"), n, &format!("-vec{n}"));
        for op in ["+", "-", "*", "/"] {
            b.emit_vec_f32(
                &format!("fa{n} {op} fb{n}"),
                n,
                &format!("vec{n} {op} vec{n}"),
            );
            b.emit_vec_f32(
                &format!("fa{n} {op} fs{n}"),
                n,
                &format!("vec{n} {op} float"),
            );
            b.emit_vec_f32(
                &format!("fs{n} {op} fb{n}"),
                n,
                &format!("float {op} vec{n}"),
            );
        }
        b.emit_bool(&format!("fa{n} == fa{n}"), format!("vec{n} == same"));
        b.emit_bool(&format!("fa{n} == fb{n}"), format!("vec{n} == diff"));
        b.emit_bool(&format!("fa{n} != fb{n}"), format!("vec{n} != diff"));
    }
    b.line(
        "float nan_v = uintBitsToFloat(0x7fc00000u); float nz_v = uintBitsToFloat(0x80000000u);",
    );
    b.emit_bool("vec2(0.0, 1.0) == vec2(nz_v, 1.0)", "vec2 +0.0 == -0.0");
    b.emit_bool("vec2(nan_v, 1.0) == vec2(nan_v, 1.0)", "vec2 NaN == NaN");
    b.emit_bool("vec2(nan_v, 1.0) != vec2(nan_v, 1.0)", "vec2 NaN != NaN");
    for n in 2..=4 {
        let ia: Vec<String> = (0..n)
            .map(|k| format!("int(in_bits[{}])", ibase + k))
            .collect();
        let ib: Vec<String> = (0..n)
            .map(|k| format!("int(in_bits[{}])", ibase + 4 + k))
            .collect();
        let ish: Vec<String> = (0..n)
            .map(|k| format!("int(in_bits[{}])", sbase + k))
            .collect();
        b.line(&format!("ivec{n} ia{n} = ivec{n}({});", ia.join(", ")));
        b.line(&format!("ivec{n} ib{n} = ivec{n}({});", ib.join(", ")));
        b.line(&format!("ivec{n} isv{n} = ivec{n}({});", ish.join(", ")));
        b.line(&format!("int is{n} = int(in_bits[{}]);", ibase + 8));
        b.line(&format!("int ish{n} = int(in_bits[{}]);", sbase + 4));
        b.emit_vec_i32(&format!("+ia{n}"), n, &format!("+ivec{n}"));
        b.emit_vec_i32(&format!("-ia{n}"), n, &format!("-ivec{n}"));
        b.emit_vec_i32(&format!("~ia{n}"), n, &format!("~ivec{n}"));
        for op in ["+", "-", "*", "/", "&", "|", "^"] {
            b.emit_vec_i32(
                &format!("ia{n} {op} ib{n}"),
                n,
                &format!("ivec{n} {op} ivec{n}"),
            );
            b.emit_vec_i32(
                &format!("ia{n} {op} is{n}"),
                n,
                &format!("ivec{n} {op} int"),
            );
            b.emit_vec_i32(
                &format!("is{n} {op} ib{n}"),
                n,
                &format!("int {op} ivec{n}"),
            );
        }
        // GLSL 4.60 §5.9: signed `%` is defined only when both operands are non-negative.
        b.emit_vec_i32(
            &format!("abs(ia{n}) % abs(ib{n})"),
            n,
            &format!("ivec{n} % ivec{n} (non-neg)"),
        );
        b.emit_vec_i32(
            &format!("abs(ia{n}) % 5"),
            n,
            &format!("ivec{n} % int (non-neg)"),
        );
        b.emit_vec_i32(
            &format!("17 % abs(ib{n})"),
            n,
            &format!("int % ivec{n} (non-neg)"),
        );
        b.emit_vec_i32(
            &format!("ia{n} << isv{n}"),
            n,
            &format!("ivec{n} << ivec{n}"),
        );
        b.emit_vec_i32(
            &format!("ia{n} >> isv{n}"),
            n,
            &format!("ivec{n} >> ivec{n}"),
        );
        b.emit_vec_i32(&format!("ia{n} << ish{n}"), n, &format!("ivec{n} << int"));
        b.emit_vec_i32(&format!("ia{n} >> ish{n}"), n, &format!("ivec{n} >> int"));
        b.emit_bool(&format!("ia{n} == ia{n}"), format!("ivec{n} == same"));
        b.emit_bool(&format!("ia{n} != ib{n}"), format!("ivec{n} != diff"));

        let ua: Vec<String> = (0..n).map(|k| format!("in_bits[{}]", ubase + k)).collect();
        let ub: Vec<String> = (0..n)
            .map(|k| format!("in_bits[{}]", ubase + 4 + k))
            .collect();
        let ush: Vec<String> = (0..n).map(|k| format!("in_bits[{}]", sbase + k)).collect();
        b.line(&format!("uvec{n} ua{n} = uvec{n}({});", ua.join(", ")));
        b.line(&format!("uvec{n} ub{n} = uvec{n}({});", ub.join(", ")));
        b.line(&format!("uvec{n} usv{n} = uvec{n}({});", ush.join(", ")));
        b.line(&format!("uint us{n} = in_bits[{}];", ubase + 8));
        b.line(&format!("uint ush{n} = in_bits[{}];", sbase + 4));
        b.emit_vec_u32(&format!("+ua{n}"), n, &format!("+uvec{n}"));
        b.emit_vec_u32(&format!("-ua{n}"), n, &format!("-uvec{n}"));
        b.emit_vec_u32(&format!("~ua{n}"), n, &format!("~uvec{n}"));
        for op in ["+", "-", "*", "/", "%", "&", "|", "^"] {
            b.emit_vec_u32(
                &format!("ua{n} {op} ub{n}"),
                n,
                &format!("uvec{n} {op} uvec{n}"),
            );
            b.emit_vec_u32(
                &format!("ua{n} {op} us{n}"),
                n,
                &format!("uvec{n} {op} uint"),
            );
            b.emit_vec_u32(
                &format!("us{n} {op} ub{n}"),
                n,
                &format!("uint {op} uvec{n}"),
            );
        }
        b.emit_vec_u32(
            &format!("ua{n} << usv{n}"),
            n,
            &format!("uvec{n} << uvec{n}"),
        );
        b.emit_vec_u32(
            &format!("ua{n} >> usv{n}"),
            n,
            &format!("uvec{n} >> uvec{n}"),
        );
        b.emit_vec_u32(&format!("ua{n} << ush{n}"), n, &format!("uvec{n} << uint"));
        b.emit_vec_u32(&format!("ua{n} >> ush{n}"), n, &format!("uvec{n} >> uint"));
        b.emit_bool(&format!("ua{n} == ua{n}"), format!("uvec{n} == same"));
        b.emit_bool(&format!("ua{n} != ub{n}"), format!("uvec{n} != diff"));
    }
    b.finish()
}

fn gen_mixed_implicit_conv() -> ExecProgram {
    let mut b = ShaderBuilder::new("ops_mixed_implicit_conv", Category::Operators);
    let i_idx = b.push_input_i32(-7);
    let i2_idx = b.push_input_i32(5);
    let u_idx = b.push_input_u32(13);
    let u2_idx = b.push_input_u32(3);
    let f_idx = b.push_input_f32(2.5);
    let sh_i = b.push_input_i32(3);
    let sh_u = b.push_input_u32(4);

    b.line(&format!("int si = int(in_bits[{i_idx}]);"));
    b.line(&format!("int si2 = int(in_bits[{i2_idx}]);"));
    b.line(&format!("uint su = in_bits[{u_idx}];"));
    b.line(&format!("uint su2 = in_bits[{u2_idx}];"));
    b.line(&format!("float sf = uintBitsToFloat(in_bits[{f_idx}]);"));
    b.line(&format!("int shi = int(in_bits[{sh_i}]);"));
    b.line(&format!("uint shu = in_bits[{sh_u}];"));

    for op in ["+", "-", "*", "/", "%", "&", "|", "^"] {
        b.emit_u32(&format!("si {op} su"), format!("int {op} uint"));
        b.emit_u32(&format!("su {op} si2"), format!("uint {op} int"));
    }
    for op in ["<", "<=", ">", ">=", "==", "!="] {
        b.emit_bool(&format!("si {op} su"), format!("int {op} uint"));
        b.emit_bool(&format!("su {op} si"), format!("uint {op} int"));
        b.emit_bool(&format!("si {op} sf"), format!("int {op} float"));
        b.emit_bool(&format!("sf {op} si"), format!("float {op} int"));
        b.emit_bool(&format!("su {op} sf"), format!("uint {op} float"));
        b.emit_bool(&format!("sf {op} su"), format!("float {op} uint"));
    }
    for op in ["+", "-", "*", "/"] {
        b.emit_f32(&format!("si {op} sf"), format!("int {op} float"));
        b.emit_f32(&format!("sf {op} si"), format!("float {op} int"));
        b.emit_f32(&format!("su {op} sf"), format!("uint {op} float"));
        b.emit_f32(&format!("sf {op} su"), format!("float {op} uint"));
    }
    b.emit_i32("si << shu", "int << uint");
    b.emit_i32("si >> shu", "int >> uint");
    b.emit_u32("su << shi", "uint << int");
    b.emit_u32("su >> shi", "uint >> int");

    b.line("ivec3 iv = ivec3(si, si2, 11);");
    b.line("uvec3 uv = uvec3(su, su2, 9u);");
    b.line("vec3 fv = vec3(sf, -1.5, 4.0);");
    b.line("ivec3 shiv = ivec3(1, 2, 3);");
    b.line("uvec3 shuv = uvec3(1u, 2u, 3u);");

    for op in ["+", "-", "*", "/", "%", "&", "|", "^"] {
        b.emit_vec_u32(&format!("iv {op} uv"), 3, &format!("ivec3 {op} uvec3"));
        b.emit_vec_u32(&format!("uv {op} iv"), 3, &format!("uvec3 {op} ivec3"));
        b.emit_vec_u32(&format!("iv {op} su"), 3, &format!("ivec3 {op} uint"));
        b.emit_vec_u32(&format!("su {op} iv"), 3, &format!("uint {op} ivec3"));
        b.emit_vec_u32(&format!("uv {op} si2"), 3, &format!("uvec3 {op} int"));
        b.emit_vec_u32(&format!("si2 {op} uv"), 3, &format!("int {op} uvec3"));
    }
    for op in ["+", "-", "*", "/"] {
        b.emit_vec_f32(&format!("iv {op} fv"), 3, &format!("ivec3 {op} vec3"));
        b.emit_vec_f32(&format!("fv {op} iv"), 3, &format!("vec3 {op} ivec3"));
        b.emit_vec_f32(&format!("uv {op} fv"), 3, &format!("uvec3 {op} vec3"));
        b.emit_vec_f32(&format!("fv {op} uv"), 3, &format!("vec3 {op} uvec3"));
        b.emit_vec_f32(&format!("iv {op} sf"), 3, &format!("ivec3 {op} float"));
        b.emit_vec_f32(&format!("sf {op} iv"), 3, &format!("float {op} ivec3"));
        b.emit_vec_f32(&format!("uv {op} sf"), 3, &format!("uvec3 {op} float"));
        b.emit_vec_f32(&format!("sf {op} uv"), 3, &format!("float {op} uvec3"));
        b.emit_vec_f32(&format!("fv {op} si"), 3, &format!("vec3 {op} int"));
        b.emit_vec_f32(&format!("si {op} fv"), 3, &format!("int {op} vec3"));
        b.emit_vec_f32(&format!("fv {op} su"), 3, &format!("vec3 {op} uint"));
        b.emit_vec_f32(&format!("su {op} fv"), 3, &format!("uint {op} vec3"));
    }
    b.emit_vec_i32("iv << shuv", 3, "ivec3 << uvec3");
    b.emit_vec_i32("iv >> shuv", 3, "ivec3 >> uvec3");
    b.emit_vec_u32("uv << shiv", 3, "uvec3 << ivec3");
    b.emit_vec_u32("uv >> shiv", 3, "uvec3 >> ivec3");
    b.emit_vec_i32("iv << shu", 3, "ivec3 << uint");
    b.emit_vec_u32("uv >> shi", 3, "uvec3 >> int");
    b.emit_bool("iv == uv", "ivec3 == uvec3");
    b.emit_bool("iv != fv", "ivec3 != vec3");
    b.emit_bool("uv == fv", "uvec3 == vec3");
    b.finish()
}

fn gen_matrices() -> ExecProgram {
    let mut b = ShaderBuilder::new("ops_matrices", Category::Operators);
    for i in 0..32 {
        let v = ((i as f32) - 10.5) * 0.5;
        b.push_input_f32(if v == 0.0 { 0.75 } else { v });
    }
    let dims: [(usize, usize); 9] = [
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
    b.line("float ms = uintBitsToFloat(in_bits[30]);");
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
            .map(|k| format!("uintBitsToFloat(in_bits[{}])", 16 + (k % 15)))
            .collect();
        let vc_elems: Vec<String> = (0..c)
            .map(|k| format!("uintBitsToFloat(in_bits[{}])", 3 + k))
            .collect();
        let vr_elems: Vec<String> = (0..r)
            .map(|k| format!("uintBitsToFloat(in_bits[{}])", 7 + k))
            .collect();
        b.line(&format!("{ty} ma_{c}_{r} = {ty}({});", a_elems.join(", ")));
        b.line(&format!("{ty} mb_{c}_{r} = {ty}({});", b_elems.join(", ")));
        b.line(&format!(
            "vec{c} vc_{c}_{r} = vec{c}({});",
            vc_elems.join(", ")
        ));
        b.line(&format!(
            "vec{r} vr_{c}_{r} = vec{r}({});",
            vr_elems.join(", ")
        ));

        b.emit_mat(&format!("+ma_{c}_{r}"), c, r, &format!("+{ty}"));
        b.emit_mat(&format!("-ma_{c}_{r}"), c, r, &format!("-{ty}"));
        b.emit_mat(
            &format!("ma_{c}_{r} + mb_{c}_{r}"),
            c,
            r,
            &format!("{ty} + {ty}"),
        );
        b.emit_mat(
            &format!("ma_{c}_{r} - mb_{c}_{r}"),
            c,
            r,
            &format!("{ty} - {ty}"),
        );
        b.emit_mat(
            &format!("ma_{c}_{r} / mb_{c}_{r}"),
            c,
            r,
            &format!("{ty} / {ty}"),
        );
        b.emit_mat(&format!("ma_{c}_{r} + ms"), c, r, &format!("{ty} + float"));
        b.emit_mat(&format!("ms - ma_{c}_{r}"), c, r, &format!("float - {ty}"));
        b.emit_mat(&format!("ma_{c}_{r} * ms"), c, r, &format!("{ty} * float"));
        b.emit_mat(&format!("ms * ma_{c}_{r}"), c, r, &format!("float * {ty}"));
        b.emit_mat(&format!("ma_{c}_{r} / ms"), c, r, &format!("{ty} / float"));
        b.emit_mat(&format!("ms / ma_{c}_{r}"), c, r, &format!("float / {ty}"));
        b.emit_vec_f32(
            &format!("ma_{c}_{r} * vc_{c}_{r}"),
            r,
            &format!("{ty} * vec{c}"),
        );
        b.emit_vec_f32(
            &format!("vr_{c}_{r} * ma_{c}_{r}"),
            c,
            &format!("vec{r} * {ty}"),
        );
        b.emit_bool(
            &format!("ma_{c}_{r} == ma_{c}_{r}"),
            format!("{ty} == same"),
        );
        b.emit_bool(
            &format!("ma_{c}_{r} == mb_{c}_{r}"),
            format!("{ty} == diff"),
        );
        b.emit_bool(
            &format!("ma_{c}_{r} != mb_{c}_{r}"),
            format!("{ty} != diff"),
        );
    }
    let mul_pairs: [(usize, usize, usize); 7] = [
        (2, 2, 2),
        (3, 3, 3),
        (4, 4, 4),
        (2, 3, 4),
        (3, 2, 2),
        (4, 2, 3),
        (3, 4, 2),
    ];
    for &(c1, r1, c2) in &mul_pairs {
        b.emit_mat(
            &format!("ma_{c1}_{r1} * mb_{c2}_{c1}"),
            c2,
            r1,
            &format!("mat{c1}x{r1} * mat{c2}x{c1}"),
        );
    }
    b.finish()
}

fn gen_compound_inc_dec() -> ExecProgram {
    let mut b = ShaderBuilder::new("ops_compound_inc_dec", Category::Operators);
    b.push_input_i32(10);
    b.push_input_i32(-3);
    b.push_input_u32(25);
    b.push_input_u32(4);
    b.push_input_f32(3.5);
    b.push_input_f32(-1.25);
    b.push_input_i32(i32::MAX);
    b.push_input_i32(i32::MIN);
    b.push_input_u32(u32::MAX);
    b.push_input_u32(0);

    b.line("int ci = int(in_bits[0]); int di = int(in_bits[1]);");
    // GLSL 4.60 §5.9: signed `%=` is defined only for non-negative operands.
    for op in ["+=", "-=", "*=", "/=", "&=", "|=", "^="] {
        b.line(&format!("ci {op} di;"));
        b.emit_i32("ci", format!("int {op}"));
    }
    b.line("int cmod = 19; cmod %= 5;");
    b.emit_i32("cmod", "int %= (non-neg)");
    b.line("ci <<= 2; ci >>= 1;");
    b.emit_i32("ci", "int <<= >>=");

    b.line("uint cu = in_bits[2]; uint du = in_bits[3];");
    for op in ["+=", "-=", "*=", "/=", "%=", "&=", "|=", "^="] {
        b.line(&format!("cu {op} du;"));
        b.emit_u32("cu", format!("uint {op}"));
    }
    b.line("cu <<= 3u; cu >>= 1u;");
    b.emit_u32("cu", "uint <<= >>=");

    b.line("float cf = uintBitsToFloat(in_bits[4]); float df = uintBitsToFloat(in_bits[5]);");
    for op in ["+=", "-=", "*=", "/="] {
        b.line(&format!("cf {op} df;"));
        b.emit_f32("cf", format!("float {op}"));
    }
    b.line("cf += di; cu += 3;");
    b.emit_f32("cf", "float += int");
    b.emit_u32("cu", "uint += int");

    b.line("vec3 cv = vec3(cf, df, 2.0);");
    b.line("cv += 1.5; cv *= mat3(1.0, 2.0, 0.0, 0.0, 1.0, -1.0, 2.0, 0.0, 1.0);");
    b.emit_vec_f32("cv", 3, "vec3 += scalar *= mat3");
    b.line("ivec3 civ = ivec3(17, 9, 5); civ %= 4; civ <<= 1; civ >>= 1;");
    b.emit_vec_i32("civ", 3, "ivec3 %= <<= >>=");

    b.line("mat2 cm = mat2(1.0, 2.0, 3.0, 4.0);");
    b.line("cm += 1.0; cm *= 2.0; cm /= 4.0; cm *= mat2(0.0, 1.0, -1.0, 2.0);");
    b.emit_mat("cm", 2, 2, "mat2 compound");

    b.line("int imax = int(in_bits[6]); int imin = int(in_bits[7]);");
    b.emit_i32("imax++", "INT_MAX post++");
    b.emit_i32("imax", "INT_MAX after post++");
    b.emit_i32("--imin", "INT_MIN pre--");
    b.emit_i32("imin", "INT_MIN after pre--");

    b.line("uint umax = in_bits[8]; uint uzero = in_bits[9];");
    b.emit_u32("++umax", "UINT_MAX pre++");
    b.emit_u32("uzero--", "0u post--");
    b.emit_u32("uzero", "0u after post--");

    b.line("float fi = uintBitsToFloat(in_bits[4]);");
    b.emit_f32("fi++", "float post++");
    b.emit_f32("++fi", "float pre++");
    b.emit_f32("fi--", "float post--");
    b.emit_f32("--fi", "float pre--");

    b.line("vec2 vi = vec2(1.5, -2.5);");
    b.emit_vec_f32("vi++", 2, "vec2 post++");
    b.emit_vec_f32("--vi", 2, "vec2 pre--");
    b.line("ivec2 ivi = ivec2(-1, 5);");
    b.emit_vec_i32("++ivi", 2, "ivec2 pre++");
    b.emit_vec_i32("ivi--", 2, "ivec2 post--");
    b.line("mat2 mi = mat2(1.0, -1.0, 2.5, 0.0);");
    b.emit_mat("mi++", 2, 2, "mat2 post++");
    b.emit_mat("++mi", 2, 2, "mat2 pre++");
    b.emit_mat("mi--", 2, 2, "mat2 post--");
    b.emit_mat("--mi", 2, 2, "mat2 pre--");
    b.line("vec2 col0_prev = mi[0]++; float el_prev = mi[1][0]--;");
    b.emit_vec_f32("col0_prev", 2, "mat2[0]++ prev");
    b.emit_f32("el_prev", "mat2[1][0]-- prev");
    b.emit_mat("mi", 2, 2, "mat2 after col/elem inc/dec");
    b.finish()
}

fn gen_local_array_inc_dec() -> ExecProgram {
    let mut b = ShaderBuilder::new("ops_local_array_inc_dec", Category::Operators);
    b.push_input_i32(10);
    b.line("int ia[2] = int[2](int(in_bits[0]), 20); int p_ia = ia[1]++;");
    b.emit_i32("p_ia", "array elem post++ prev");
    b.emit_i32("ia[1]", "array elem post++ after");
    b.finish()
}

fn gen_version_460_precedence_ternary() -> ExecProgram {
    let mut b = ShaderBuilder::new("ops_v460_prec_ternary", Category::Operators).version(460);
    b.push_input_i32(-5);
    b.push_input_u32(12);
    b.push_input_f32(3.5);
    b.push_input_u32(1);
    b.line("int a = int(in_bits[0]); uint u = in_bits[1]; float f = uintBitsToFloat(in_bits[2]); bool c = in_bits[3] != 0u;");
    b.emit_i32("a + 2 * 3 - 4 / 2", "arith precedence");
    b.emit_i32("(a & 0xff) | (0x30 ^ 0x15)", "bit precedence grouped");
    b.emit_i32("a | 0x10 ^ 0x30 & 0x20", "bit precedence ungrouped");
    b.emit_i32("1 + 2 << 3", "+ tighter than <<");
    b.emit_bool("a < 0 && u > 5u || !c", "logical precedence");
    b.emit_u32("c ? a : u", "ternary int/uint -> uint");
    b.emit_u32("!c ? a : u", "ternary false int/uint -> uint");
    b.emit_f32("c ? a : f", "ternary int/float -> float");
    b.emit_f32("!c ? u : f", "ternary uint/float -> float");
    b.emit_vec_f32(
        "c ? ivec2(a, 2) : vec2(f, 1.0)",
        2,
        "ternary ivec2/vec2 -> vec2",
    );
    b.emit_vec_u32(
        "!c ? ivec2(a, 2) : uvec2(u, 3u)",
        2,
        "ternary ivec2/uvec2 -> uvec2",
    );
    b.emit_i32("-~-a", "unary chain -~-");
    b.emit_bool("!!!c", "unary chain !!!");
    b.finish()
}
