use std::collections::BTreeMap;

use crate::gen_ops::ShaderBuilder;
use crate::gpu::{BindingKind, BindingSpec};
use crate::harness::{Category, ExecProgram, SlotDesc};

pub fn generate() -> Vec<ExecProgram> {
    vec![
        gen_aggregates_copies_cmp_length(),
        gen_std140_ubo_read(),
        gen_std140_ssbo_read_write(),
        gen_std430_ssbo_read_write(),
        gen_matrix_row_col_major_layout(),
        gen_std140_row_col_major_ubo(),
        gen_std140_mixed_major_pair(),
        gen_explicit_offset_layout(),
        gen_std430_runtime_struct_array(),
        gen_all_matrices_ubo(false, 10),
        gen_all_matrices_ubo(true, 11),
        gen_std140_ubo_nested_struct_mat2(),
        gen_all_matrices_ssbo_rw("std140", false, 12),
        gen_all_matrices_ssbo_rw("std140", true, 13),
        gen_all_matrices_ssbo_rw("std430", false, 14),
        gen_all_matrices_ssbo_rw("std430", true, 15),
    ]
}

fn gen_aggregates_copies_cmp_length() -> ExecProgram {
    let mut b = ShaderBuilder::new("agg_copies_cmp_length", Category::AggregatesLayout);
    b.add_decl(
        "struct Leaf { int k; vec2 p; };\n\
         struct Node { Leaf a; Leaf b[2]; mat2 m; };\n\
         Node tweak(Node n) { n.a.k += 5; n.b[1].p.y -= 1.0; return n; }",
    );
    b.push_input_i32(7);
    b.push_input_f32(2.5);
    b.line("int k = int(in_bits[0]); float f = uintBitsToFloat(in_bits[1]);");

    b.line("Leaf l1 = Leaf(k, vec2(f, -f));");
    b.line("Leaf l2 = Leaf(k + 1, vec2(1.0, 2.0));");
    b.line("Leaf l3 = l1;");
    b.emit_bool("l1 == l3", "Leaf == copy");
    b.emit_bool("l1 != l2", "Leaf != diff");
    b.line("l3.p.x += 1.0;");
    b.emit_bool("l1 == l3", "Leaf copy independence");

    b.line("Node n1 = Node(l1, Leaf[2](l1, l2), mat2(1.0, 2.0, 3.0, 4.0));");
    b.line("Node n2 = n1;");
    b.emit_bool("n1 == n2", "Node == copy");
    b.line("Node n3 = tweak(n1);");
    b.emit_bool("n1 == n2", "Node value-param did not mutate caller");
    b.emit_bool("n1 != n3", "Node != tweaked");
    b.emit_i32("n3.a.k", "n3.a.k");
    b.emit_f32("n3.b[1].p.y", "n3.b[1].p.y");

    b.line("int a1[3] = int[3](k, 2, 3);");
    b.line("int a2[3] = a1;");
    b.emit_bool("a1 == a2", "int[3] == copy");
    b.line("a2[2] = 99;");
    b.emit_bool("a1 == a2", "int[3] copy independence");
    b.emit_bool("a1 != a2", "int[3] != diff");

    b.line("int md1[2][3] = int[2][3](int[3](1, 2, k), int[3](4, 5, 6));");
    b.line("int md2[2][3] = md1;");
    b.emit_bool("md1 == md2", "int[2][3] == copy");
    b.line("md2[1][0] = 44;");
    b.emit_bool("md1 != md2", "int[2][3] != diff");

    b.line("Node narr[2] = Node[2](n1, n3);");
    b.line("Node narr2[2] = narr;");
    b.emit_bool("narr == narr2", "Node[2] == copy");
    b.line("narr2[0].b[0].k = -9;");
    b.emit_bool("narr != narr2", "Node[2] != diff");

    b.emit_i32("a1.length()", "a1.length()");
    b.emit_i32("md1.length()", "md1.length()");
    b.emit_i32("md1[0].length()", "md1[0].length()");
    b.emit_i32("narr.length()", "narr.length()");
    b.emit_i32("narr[0].b.length()", "narr[0].b.length()");
    b.emit_i32("n1.m.length()", "mat2.length()");
    b.emit_i32("n1.m[0].length()", "mat2[0].length()");
    b.emit_i32("l1.p.length()", "vec2.length()");
    b.emit_i32("in_bits.length()", "fixed-buffer-array.length()");
    b.finish()
}

fn patterned_bytes(words: usize, seed: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(words * 4);
    for i in 0..words {
        // Finite normal f32 values whose bit patterns are distinct per word.
        let exp = 120u32 + ((i as u32 + seed) % 16);
        let mant = ((i as u32 * 0x13579 + seed * 0x2468) & 0x007f_ffff) | 0x0001_0001;
        let sign = if (i + seed as usize).is_multiple_of(3) {
            1u32 << 31
        } else {
            0
        };
        let w = sign | (exp << 23) | mant;
        out.extend_from_slice(&w.to_le_bytes());
    }
    out
}

fn gen_std140_ubo_read() -> ExecProgram {
    let source = "\
#version 450 core
layout(local_size_x = 1) in;
struct Sub {
    float s;
    vec2 v2;
    vec3 v3;
};
layout(std140, set = 0, binding = 0) uniform Ubo {
    float f0;
    vec2 v2_0;
    vec3 v3_0;
    float f1;
    ivec3 iv3;
    int i0;
    float arr[3];
    vec2 v2arr[2];
    Sub sub;
    Sub sub_arr[2];
    mat2 m2;
    mat3 m3;
    mat2x3 m23;
    mat3x2 m32;
} u;
layout(std430, set = 0, binding = 1) buffer Out {
    uint out_bits[64];
};
void main() {
    uint k = 0u;
    out_bits[k++] = floatBitsToUint(u.f0);
    out_bits[k++] = floatBitsToUint(u.v2_0.x);
    out_bits[k++] = floatBitsToUint(u.v2_0.y);
    out_bits[k++] = floatBitsToUint(u.v3_0.x);
    out_bits[k++] = floatBitsToUint(u.v3_0.y);
    out_bits[k++] = floatBitsToUint(u.v3_0.z);
    out_bits[k++] = floatBitsToUint(u.f1);
    out_bits[k++] = uint(u.iv3.x);
    out_bits[k++] = uint(u.iv3.y);
    out_bits[k++] = uint(u.iv3.z);
    out_bits[k++] = uint(u.i0);
    for (int i = 0; i < 3; i++) out_bits[k++] = floatBitsToUint(u.arr[i]);
    for (int i = 0; i < 2; i++) {
        out_bits[k++] = floatBitsToUint(u.v2arr[i].x);
        out_bits[k++] = floatBitsToUint(u.v2arr[i].y);
    }
    out_bits[k++] = floatBitsToUint(u.sub.s);
    out_bits[k++] = floatBitsToUint(u.sub.v2.x);
    out_bits[k++] = floatBitsToUint(u.sub.v2.y);
    out_bits[k++] = floatBitsToUint(u.sub.v3.x);
    out_bits[k++] = floatBitsToUint(u.sub.v3.y);
    out_bits[k++] = floatBitsToUint(u.sub.v3.z);
    for (int i = 0; i < 2; i++) {
        out_bits[k++] = floatBitsToUint(u.sub_arr[i].s);
        out_bits[k++] = floatBitsToUint(u.sub_arr[i].v3.z);
    }
    for (int c = 0; c < 2; c++) for (int r = 0; r < 2; r++) out_bits[k++] = floatBitsToUint(u.m2[c][r]);
    for (int c = 0; c < 3; c++) for (int r = 0; r < 3; r++) out_bits[k++] = floatBitsToUint(u.m3[c][r]);
    for (int c = 0; c < 2; c++) for (int r = 0; r < 3; r++) out_bits[k++] = floatBitsToUint(u.m23[c][r]);
    for (int c = 0; c < 3; c++) for (int r = 0; r < 2; r++) out_bits[k++] = floatBitsToUint(u.m32[c][r]);
    out_bits[63] = k;
}
";
    let mut output_slots = BTreeMap::new();
    output_slots.insert(
        1,
        (0..64)
            .map(|i| SlotDesc::bits(format!("std140_ubo_read[{i}]")))
            .collect(),
    );
    ExecProgram {
        name: "layout_std140_ubo_read".to_owned(),
        category: Category::AggregatesLayout,
        source: source.to_owned(),
        bindings: vec![
            BindingSpec {
                binding: 0,
                kind: BindingKind::UniformRead(patterned_bytes(256, 1)),
            },
            BindingSpec {
                binding: 1,
                kind: BindingKind::StorageReadWrite {
                    initial: vec![0u8; 64 * 4],
                },
            },
        ],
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

fn gen_std140_ssbo_read_write() -> ExecProgram {
    let source = "\
#version 450 core
layout(local_size_x = 1) in;
struct Sub {
    int a;
    vec2 b;
    vec3 c;
};
layout(std140, set = 0, binding = 0) buffer S140 {
    float f0;
    vec2 v2;
    vec3 v3;
    float f1;
    int arr[3];
    Sub sub;
    mat2 m2;
    mat3x2 m32;
    vec2 tail[];
} s;
void main() {
    s.f0 = s.f0 + 1.0;
    s.v2 = s.v2.yx + vec2(2.0, 3.0);
    s.v3 = s.v3.zxy * 2.0;
    s.f1 = -s.f1;
    s.arr[0] = s.arr[0] ^ 0x1111;
    s.arr[1] = s.arr[1] + 7;
    s.arr[2] = s.arr[2] - 3;
    s.sub.a = s.sub.a + 13;
    s.sub.b = s.sub.b * 0.5;
    s.sub.c = s.sub.c + vec3(1.0, 2.0, 3.0);
    s.m2 = mat2(1.0, 2.0, 3.0, 4.0);
    s.m32 = mat3x2(5.0, 6.0, 7.0, 8.0, 9.0, 10.0);
    int n = s.tail.length();
    s.tail[0] = vec2(float(n), s.tail[1].x);
    s.tail[1] = vec2(s.tail[0].y + 1.0, -5.0);
}
";
    let words = 96usize;
    let mut output_slots = BTreeMap::new();
    output_slots.insert(
        0,
        (0..words)
            .map(|i| SlotDesc::bits(format!("std140_ssbo_word[{i}]")))
            .collect(),
    );
    ExecProgram {
        name: "layout_std140_ssbo_rw".to_owned(),
        category: Category::AggregatesLayout,
        source: source.to_owned(),
        bindings: vec![BindingSpec {
            binding: 0,
            kind: BindingKind::StorageReadWrite {
                initial: patterned_bytes(words, 2),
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

fn gen_std430_ssbo_read_write() -> ExecProgram {
    let source = "\
#version 450 core
layout(local_size_x = 1) in;
struct Sub {
    float a;
    vec2 b;
    vec3 c;
    int d;
};
layout(std430, set = 0, binding = 0) buffer S430 {
    float f0;
    vec2 v2;
    vec3 v3;
    float f1;
    int arr[4];
    vec2 v2arr[3];
    Sub sub;
    Sub sub_arr[2];
    mat2 m2;
    mat2x3 m23;
    mat3x2 m32;
    float dyn[];
} s;
void main() {
    s.f0 = 11.25;
    s.v2 = vec2(12.5, 13.75);
    s.v3 = vec3(14.0, 15.0, 16.0);
    s.f1 = 17.5;
    for (int i = 0; i < 4; i++) s.arr[i] = 100 + i;
    for (int i = 0; i < 3; i++) s.v2arr[i] = vec2(float(i) + 1.0, float(i) + 10.0);
    s.sub.a = 21.0;
    s.sub.b = vec2(22.0, 23.0);
    s.sub.c = vec3(24.0, 25.0, 26.0);
    s.sub.d = 27;
    for (int i = 0; i < 2; i++) {
        s.sub_arr[i].a = float(30 + i * 10);
        s.sub_arr[i].b = vec2(float(31 + i * 10), float(32 + i * 10));
        s.sub_arr[i].c = vec3(float(33 + i * 10), float(34 + i * 10), float(35 + i * 10));
        s.sub_arr[i].d = 36 + i * 10;
    }
    s.m2 = mat2(1.0, 2.0, 3.0, 4.0);
    s.m23 = mat2x3(5.0, 6.0, 7.0, 8.0, 9.0, 10.0);
    s.m32 = mat3x2(11.0, 12.0, 13.0, 14.0, 15.0, 16.0);
    int n = s.dyn.length();
    s.dyn[0] = float(n);
    s.dyn[1] = s.dyn[2] + 1.0;
}
";
    let words = 96usize;
    let mut output_slots = BTreeMap::new();
    output_slots.insert(
        0,
        (0..words)
            .map(|i| SlotDesc::bits(format!("std430_ssbo_word[{i}]")))
            .collect(),
    );
    ExecProgram {
        name: "layout_std430_ssbo_rw".to_owned(),
        category: Category::AggregatesLayout,
        source: source.to_owned(),
        bindings: vec![BindingSpec {
            binding: 0,
            kind: BindingKind::StorageReadWrite {
                initial: patterned_bytes(words, 3),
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

fn gen_matrix_row_col_major_layout() -> ExecProgram {
    let source = "\
#version 450 core
layout(local_size_x = 1) in;
layout(std430, row_major, set = 0, binding = 0) readonly buffer InRowMajor {
    mat2 rm2;
    mat3 rm3;
    mat2x3 rm23;
    mat3x2 rm32;
    layout(column_major) mat2x3 cm23_override;
    mat2 rm2_arr[2];
} inp;
layout(std430, set = 0, binding = 1) buffer OutMixed {
    layout(row_major) mat2 out_rm2;
    layout(column_major) mat2 out_cm2;
    layout(row_major) mat2x3 out_rm23;
    layout(row_major) mat3x2 out_rm32;
    layout(column_major) mat2x3 out_cm23;
    layout(row_major) mat3 out_rm3;
    float check_vals[8];
} outb;
void main() {
    outb.out_rm2 = inp.rm2;
    outb.out_cm2 = inp.rm2;
    outb.out_rm23 = inp.rm23;
    outb.out_rm32 = inp.rm32;
    outb.out_cm23 = inp.cm23_override;
    outb.out_rm3 = inp.rm3;
    outb.check_vals[0] = inp.rm2[1][0];
    outb.check_vals[1] = inp.rm23[1][2];
    outb.check_vals[2] = inp.rm32[2][1];
    outb.check_vals[3] = inp.cm23_override[1][2];
    outb.check_vals[4] = inp.rm3[2][0];
    outb.check_vals[5] = inp.rm2_arr[1][0][1];
    outb.check_vals[6] = (inp.rm23 * vec2(1.0, 2.0)).z;
    outb.check_vals[7] = (vec3(1.0, 2.0, 3.0) * inp.rm23).y;
}
";
    let words = 96usize;
    let mut output_slots = BTreeMap::new();
    output_slots.insert(
        1,
        (0..words)
            .map(|i| SlotDesc::bits(format!("row_col_major_word[{i}]")))
            .collect(),
    );
    ExecProgram {
        name: "layout_row_col_major_matrices".to_owned(),
        category: Category::AggregatesLayout,
        source: source.to_owned(),
        bindings: vec![
            BindingSpec {
                binding: 0,
                kind: BindingKind::StorageRead(patterned_bytes(128, 4)),
            },
            BindingSpec {
                binding: 1,
                kind: BindingKind::StorageReadWrite {
                    initial: vec![0u8; words * 4],
                },
            },
        ],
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

fn gen_std140_row_col_major_ubo() -> ExecProgram {
    let source = "\
#version 460 core
layout(local_size_x = 1) in;
layout(std140, row_major, set = 0, binding = 0) uniform UboRM {
    mat2 rm2;
    mat2x3 rm23;
    mat3x2 rm32;
    layout(column_major) mat2 cm2;
    mat2 rm2_arr[2];
} u;
layout(std430, set = 0, binding = 1) buffer Out {
    uint out_bits[32];
};
void main() {
    uint k = 0u;
    for (int c = 0; c < 2; c++) for (int r = 0; r < 2; r++) out_bits[k++] = floatBitsToUint(u.rm2[c][r]);
    for (int c = 0; c < 2; c++) for (int r = 0; r < 3; r++) out_bits[k++] = floatBitsToUint(u.rm23[c][r]);
    for (int c = 0; c < 3; c++) for (int r = 0; r < 2; r++) out_bits[k++] = floatBitsToUint(u.rm32[c][r]);
    for (int c = 0; c < 2; c++) for (int r = 0; r < 2; r++) out_bits[k++] = floatBitsToUint(u.cm2[c][r]);
    for (int i = 0; i < 2; i++) for (int c = 0; c < 2; c++) for (int r = 0; r < 2; r++) out_bits[k++] = floatBitsToUint(u.rm2_arr[i][c][r]);
    out_bits[31] = k;
}
";
    let mut output_slots = BTreeMap::new();
    output_slots.insert(
        1,
        (0..32)
            .map(|i| SlotDesc::bits(format!("std140_rm_ubo[{i}]")))
            .collect(),
    );
    ExecProgram {
        name: "layout_std140_row_col_major_ubo".to_owned(),
        category: Category::AggregatesLayout,
        source: source.to_owned(),
        bindings: vec![
            BindingSpec {
                binding: 0,
                kind: BindingKind::UniformRead(patterned_bytes(128, 5)),
            },
            BindingSpec {
                binding: 1,
                kind: BindingKind::StorageReadWrite {
                    initial: vec![0u8; 32 * 4],
                },
            },
        ],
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

fn gen_std140_mixed_major_pair() -> ExecProgram {
    let source = "\
#version 460 core
layout(local_size_x = 1) in;
layout(std140, row_major, set = 0, binding = 0) uniform B {
    layout(column_major) mat2x3 c;
    mat2x3 r;
};
layout(std430, set = 0, binding = 1) buffer Out {
    uint out_bits[18];
};
void main() {
    uint k = 0u;
    for (int col = 0; col < 2; col++) for (int row = 0; row < 3; row++) out_bits[k++] = floatBitsToUint(c[col][row]);
    for (int col = 0; col < 2; col++) for (int row = 0; row < 3; row++) out_bits[k++] = floatBitsToUint(r[col][row]);
    vec3 cp = c * vec2(2.0, 3.0);
    vec3 rp = r * vec2(2.0, 3.0);
    for (int row = 0; row < 3; row++) out_bits[k++] = floatBitsToUint(cp[row]);
    for (int row = 0; row < 3; row++) out_bits[k++] = floatBitsToUint(rp[row]);
}
";
    // GLSL §4.4.5 and OpenGL §7.6.2.2 place two columns at byte 0 and three rows at byte 32, with 16-byte stride.
    let initial: [f32; 20] = [
        1.0, 2.0, 3.0, -1.0, 4.0, 5.0, 6.0, -2.0, 11.0, 14.0, -3.0, -4.0, 12.0, 15.0, -5.0, -6.0,
        13.0, 16.0, -7.0, -8.0,
    ];
    let mut slots = Vec::new();
    for field in ["c", "r"] {
        for col in 0..2 {
            for row in 0..3 {
                slots.push(SlotDesc::bits(format!("{field}[{col}][{row}]")));
            }
        }
    }
    for field in ["c", "r"] {
        for row in 0..3 {
            slots.push(SlotDesc::bits(format!("({field} * vec2(2, 3))[{row}]")));
        }
    }
    let bytes = slots.len() * 4;
    ExecProgram {
        name: "layout_std140_mixed_major_pair".to_owned(),
        category: Category::AggregatesLayout,
        source: source.to_owned(),
        bindings: vec![
            BindingSpec {
                binding: 0,
                kind: BindingKind::UniformRead(
                    initial.into_iter().flat_map(f32::to_le_bytes).collect(),
                ),
            },
            BindingSpec {
                binding: 1,
                kind: BindingKind::StorageReadWrite {
                    initial: vec![0; bytes],
                },
            },
        ],
        workgroups: [1, 1, 1],
        local_size: [1, 1, 1],
        capabilities: naga::valid::Capabilities::empty(),
        output_slots: BTreeMap::from([(1, slots)]),
        const_runtime_pairs: Vec::new(),
        requires_texture_atomic: false,
        lower_buffer_bools: false,
        requires_f64: false,
    }
}

fn gen_explicit_offset_layout() -> ExecProgram {
    let source = "\
#version 450 core
layout(local_size_x = 1) in;
layout(std430, set = 0, binding = 0) buffer OffBuf {
    layout(offset = 0) uint a;
    layout(offset = 16) vec3 b;
    layout(offset = 32) int c;
    layout(offset = 64) mat2 m;
    layout(offset = 96) uint arr[4];
} buf;
void main() {
    buf.a = 0x11223344u;
    buf.b = vec3(1.5, -2.5, 3.5);
    buf.c = -42;
    buf.m = mat2(10.0, 20.0, 30.0, 40.0);
    buf.arr[0] = buf.a + 1u;
    buf.arr[1] = uint(buf.c);
    buf.arr[2] = floatBitsToUint(buf.b.y);
    buf.arr[3] = floatBitsToUint(buf.m[1][0]);
}
";
    let words = 32usize;
    let mut output_slots = BTreeMap::new();
    output_slots.insert(
        0,
        (0..words)
            .map(|i| SlotDesc::bits(format!("explicit_offset_word[{i}]")))
            .collect(),
    );
    ExecProgram {
        name: "layout_explicit_offset".to_owned(),
        category: Category::AggregatesLayout,
        source: source.to_owned(),
        bindings: vec![BindingSpec {
            binding: 0,
            kind: BindingKind::StorageReadWrite {
                initial: vec![0xaau8; words * 4],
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

fn gen_std430_runtime_struct_array() -> ExecProgram {
    let source = "\
#version 450 core
layout(local_size_x = 1) in;
struct Item {
    vec3 pos;
    float weight;
    ivec2 tag;
};
layout(std430, set = 0, binding = 0) buffer Items {
    uint count_out;
    Item items[];
};
void main() {
    int n = items.length();
    count_out = uint(n);
    for (int i = 0; i < n; i++) {
        items[i].pos += vec3(float(i), -float(i), 0.5);
        items[i].weight *= 2.0;
        items[i].tag = ivec2(items[i].tag.y + i, items[i].tag.x - i);
    }
}
";
    // Header 16 bytes (count_out + 12B pad for Item align=16) + 4 Items * 32 bytes = 144 bytes = 36 words.
    let words = 36usize;
    let mut output_slots = BTreeMap::new();
    output_slots.insert(
        0,
        (0..words)
            .map(|i| SlotDesc::bits(format!("rt_struct_arr_word[{i}]")))
            .collect(),
    );
    ExecProgram {
        name: "layout_std430_runtime_struct_array".to_owned(),
        category: Category::AggregatesLayout,
        source: source.to_owned(),
        bindings: vec![BindingSpec {
            binding: 0,
            kind: BindingKind::StorageReadWrite {
                initial: patterned_bytes(words, 7),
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

const ALL_MAT_SHAPES: [(usize, usize, &str); 9] = [
    (2, 2, "mat2"),
    (2, 3, "mat2x3"),
    (2, 4, "mat2x4"),
    (3, 2, "mat3x2"),
    (3, 3, "mat3"),
    (3, 4, "mat3x4"),
    (4, 2, "mat4x2"),
    (4, 3, "mat4x3"),
    (4, 4, "mat4"),
];

fn mat_literal(cols: usize, rows: usize, ty: &str, base: i32) -> String {
    use std::fmt::Write as _;
    let mut s = format!("{ty}(");
    let mut n = 0;
    for c in 0..cols {
        for r in 0..rows {
            if n > 0 {
                s.push_str(", ");
            }
            let val = (base + (c * 7 + r * 3) as i32) as f32 * 0.25;
            let _ = write!(s, "{val:.2}");
            n += 1;
        }
    }
    s.push(')');
    s
}

/// Generates a `std140` UBO covering every matrix shape (`mat2`..`mat4`, all non-square forms),
/// alone, as `[2]` arrays, inside nested structs (alone and `[2]` array), and inside a 2-level
/// nested struct, with scalar sentinels before/after every member so any wrong offset or stride
/// produces different patterned bytes.
fn gen_all_matrices_ubo(row_major: bool, seed: u32) -> ExecProgram {
    use std::fmt::Write as _;

    let order = if row_major {
        "row_major"
    } else {
        "column_major"
    };
    let opp = if row_major {
        "column_major"
    } else {
        "row_major"
    };
    let prog_name = format!(
        "layout_std140_ubo_all_mats_{}",
        if row_major { "row" } else { "col" }
    );

    let mut structs = String::new();
    let mut fields = String::new();
    let mut body = String::new();
    let mut slots: Vec<SlotDesc> = Vec::new();
    let push_emit = |body: &mut String, slots: &mut Vec<SlotDesc>, expr: &str, label: String| {
        let idx = slots.len();
        let _ = writeln!(body, "    out_bits[{idx}] = floatBitsToUint({expr});");
        slots.push(SlotDesc::bits(label));
    };

    for &(cols, rows, ty) in &ALL_MAT_SHAPES {
        let _ = writeln!(
            structs,
            "struct Wrap_{ty} {{ float pre; {ty} m; float post; }};"
        );
        // Alone (with scalar sentinel before it).
        let _ = writeln!(fields, "    float s_{ty};");
        let _ = writeln!(fields, "    {ty} a_{ty};");
        // Array of 2.
        let _ = writeln!(fields, "    float sa_{ty};");
        let _ = writeln!(fields, "    {ty} arr_{ty}[2];");
        // Nested struct (alone & array of 2).
        let _ = writeln!(fields, "    float sw_{ty};");
        let _ = writeln!(fields, "    Wrap_{ty} w_{ty};");
        let _ = writeln!(fields, "    Wrap_{ty} warr_{ty}[2];");

        push_emit(
            &mut body,
            &mut slots,
            &format!("u.s_{ty}"),
            format!("s_{ty}"),
        );
        for c in 0..cols {
            for r in 0..rows {
                push_emit(
                    &mut body,
                    &mut slots,
                    &format!("u.a_{ty}[{c}][{r}]"),
                    format!("a_{ty}[{c}][{r}]"),
                );
            }
        }
        push_emit(
            &mut body,
            &mut slots,
            &format!("u.sa_{ty}"),
            format!("sa_{ty}"),
        );
        for ai in 0..2 {
            for c in 0..cols {
                for r in 0..rows {
                    push_emit(
                        &mut body,
                        &mut slots,
                        &format!("u.arr_{ty}[{ai}][{c}][{r}]"),
                        format!("arr_{ty}[{ai}][{c}][{r}]"),
                    );
                }
            }
        }
        push_emit(
            &mut body,
            &mut slots,
            &format!("u.sw_{ty}"),
            format!("sw_{ty}"),
        );
        push_emit(
            &mut body,
            &mut slots,
            &format!("u.w_{ty}.pre"),
            format!("w_{ty}.pre"),
        );
        for c in 0..cols {
            for r in 0..rows {
                push_emit(
                    &mut body,
                    &mut slots,
                    &format!("u.w_{ty}.m[{c}][{r}]"),
                    format!("w_{ty}.m[{c}][{r}]"),
                );
            }
        }
        push_emit(
            &mut body,
            &mut slots,
            &format!("u.w_{ty}.post"),
            format!("w_{ty}.post"),
        );
        for ai in 0..2 {
            push_emit(
                &mut body,
                &mut slots,
                &format!("u.warr_{ty}[{ai}].pre"),
                format!("warr_{ty}[{ai}].pre"),
            );
            for c in 0..cols {
                for r in 0..rows {
                    push_emit(
                        &mut body,
                        &mut slots,
                        &format!("u.warr_{ty}[{ai}].m[{c}][{r}]"),
                        format!("warr_{ty}[{ai}].m[{c}][{r}]"),
                    );
                }
            }
            push_emit(
                &mut body,
                &mut slots,
                &format!("u.warr_{ty}[{ai}].post"),
                format!("warr_{ty}[{ai}].post"),
            );
        }
    }

    // Per-member layout override to mix col_major and row_major in one block.
    // (2-level nested struct without a sibling array lives in `layout_std140_ubo_nested_struct_mat2`
    // so X4-11 in Naga's std140_compat struct traversal does not block executing all 9 shapes here.)
    if row_major {
        structs.push_str(
            "struct DeepInner { float p; mat2 m2; mat3x2 m32; mat2x3 m23; float q; };\n\
             struct DeepOuter { float head; DeepInner d0; mat4x2 m42; DeepInner darr[2]; float tail; };\n",
        );
        let _ = writeln!(fields, "    DeepOuter deep;");
    }
    let _ = writeln!(fields, "    layout({opp}) mat2 ov_m2;");
    let _ = writeln!(fields, "    layout({opp}) mat3x2 ov_m32;");
    let _ = writeln!(fields, "    layout({opp}) mat2x3 ov_m23;");
    let _ = writeln!(fields, "    layout({opp}) mat4x2 ov_m42;");
    let _ = writeln!(fields, "    float end_tag;");

    if row_major {
        push_emit(&mut body, &mut slots, "u.deep.head", "deep.head".to_owned());
        for (prefix, expr) in [
            ("deep.d0", "u.deep.d0"),
            ("deep.darr[0]", "u.deep.darr[0]"),
            ("deep.darr[1]", "u.deep.darr[1]"),
        ] {
            push_emit(
                &mut body,
                &mut slots,
                &format!("{expr}.p"),
                format!("{prefix}.p"),
            );
            for (cols, rows, f) in [(2, 2, "m2"), (3, 2, "m32"), (2, 3, "m23")] {
                for c in 0..cols {
                    for r in 0..rows {
                        push_emit(
                            &mut body,
                            &mut slots,
                            &format!("{expr}.{f}[{c}][{r}]"),
                            format!("{prefix}.{f}[{c}][{r}]"),
                        );
                    }
                }
            }
            push_emit(
                &mut body,
                &mut slots,
                &format!("{expr}.q"),
                format!("{prefix}.q"),
            );
        }
        for c in 0..4 {
            for r in 0..2 {
                push_emit(
                    &mut body,
                    &mut slots,
                    &format!("u.deep.m42[{c}][{r}]"),
                    format!("deep.m42[{c}][{r}]"),
                );
            }
        }
        push_emit(&mut body, &mut slots, "u.deep.tail", "deep.tail".to_owned());
    }
    for (cols, rows, f) in [
        (2, 2, "ov_m2"),
        (3, 2, "ov_m32"),
        (2, 3, "ov_m23"),
        (4, 2, "ov_m42"),
    ] {
        for c in 0..cols {
            for r in 0..rows {
                push_emit(
                    &mut body,
                    &mut slots,
                    &format!("u.{f}[{c}][{r}]"),
                    format!("{f}[{c}][{r}]"),
                );
            }
        }
    }
    push_emit(&mut body, &mut slots, "u.end_tag", "end_tag".to_owned());

    let out_len = slots.len();
    let source = format!(
        "#version 450 core\n\
         layout(local_size_x = 1) in;\n\
         {structs}\n\
         layout(std140, {order}, set = 0, binding = 0) uniform UboAll {{\n\
         {fields}\
         }} u;\n\
         layout(std430, set = 0, binding = 1) buffer Out {{\n\
             uint out_bits[{out_len}];\n\
         }};\n\
         void main() {{\n\
         {body}\
         }}\n"
    );

    let mut output_slots = BTreeMap::new();
    output_slots.insert(1, slots);

    // 1600 words = 6400 bytes (< 16 KiB Vulkan min maxUniformBufferRange; block is ~4.5 KiB).
    ExecProgram {
        name: prog_name,
        category: Category::AggregatesLayout,
        source,
        bindings: vec![
            BindingSpec {
                binding: 0,
                kind: BindingKind::UniformRead(patterned_bytes(1600, seed)),
            },
            BindingSpec {
                binding: 1,
                kind: BindingKind::StorageReadWrite {
                    initial: vec![0u8; out_len * 4],
                },
            },
        ],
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

/// Minimal `std140` UBO with a nested struct holding a 2-row matrix (and no sibling array of
/// that struct) to isolate Naga's `std140_compat` recursive-struct bug (X4-11).
fn gen_std140_ubo_nested_struct_mat2() -> ExecProgram {
    let source = "\
#version 450 core
layout(local_size_x = 1) in;
struct Inner {
    float p;
    mat2 m2;
    mat3x2 m32;
    float q;
};
struct Outer {
    float head;
    Inner inner;
    mat4x2 m42;
    float tail;
};
layout(std140, column_major, set = 0, binding = 0) uniform UboNested {
    mat2 top_m2;
    Outer outer;
    float end_tag;
} u;
layout(std430, set = 0, binding = 1) buffer Out {
    uint out_bits[27];
};
void main() {
    uint k = 0u;
    for (int c = 0; c < 2; c++) for (int r = 0; r < 2; r++) out_bits[k++] = floatBitsToUint(u.top_m2[c][r]);
    out_bits[k++] = floatBitsToUint(u.outer.head);
    out_bits[k++] = floatBitsToUint(u.outer.inner.p);
    for (int c = 0; c < 2; c++) for (int r = 0; r < 2; r++) out_bits[k++] = floatBitsToUint(u.outer.inner.m2[c][r]);
    for (int c = 0; c < 3; c++) for (int r = 0; r < 2; r++) out_bits[k++] = floatBitsToUint(u.outer.inner.m32[c][r]);
    out_bits[k++] = floatBitsToUint(u.outer.inner.q);
    for (int c = 0; c < 4; c++) for (int r = 0; r < 2; r++) out_bits[k++] = floatBitsToUint(u.outer.m42[c][r]);
    out_bits[k++] = floatBitsToUint(u.outer.tail);
    out_bits[k++] = floatBitsToUint(u.end_tag);
}
";
    let mut output_slots = BTreeMap::new();
    output_slots.insert(
        1,
        (0..27)
            .map(|i| SlotDesc::bits(format!("ubo_nested_mat2[{i}]")))
            .collect(),
    );
    ExecProgram {
        name: "layout_std140_ubo_nested_struct_mat2".to_owned(),
        category: Category::AggregatesLayout,
        source: source.to_owned(),
        bindings: vec![
            BindingSpec {
                binding: 0,
                kind: BindingKind::UniformRead(patterned_bytes(128, 16)),
            },
            BindingSpec {
                binding: 1,
                kind: BindingKind::StorageReadWrite {
                    initial: vec![0u8; 27 * 4],
                },
            },
        ],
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

/// Generates an SSBO (`std140` or `std430`, `column_major` or `row_major` + per-member overrides)
/// covering every matrix shape (`mat2`..`mat4`, all non-square forms), alone, in `[2]` arrays,
/// and inside nested structs, BOTH reading pre-patterned values into a check buffer AND writing
/// distinct values (whole-matrix and per-element) back into the SSBO, then comparing every word
/// of both the full SSBO (including padding words!) and the read-check buffer.
fn gen_all_matrices_ssbo_rw(layout_std: &str, row_major: bool, seed: u32) -> ExecProgram {
    use std::fmt::Write as _;

    let order = if row_major {
        "row_major"
    } else {
        "column_major"
    };
    let opp = if row_major {
        "column_major"
    } else {
        "row_major"
    };
    let prog_name = format!(
        "layout_{layout_std}_ssbo_all_mats_{}_rw",
        if row_major { "row" } else { "col" }
    );

    let mut structs = String::new();
    let mut fields = String::new();
    let mut body = String::new();
    let mut read_slots: Vec<SlotDesc> = Vec::new();
    let push_read = |body: &mut String, slots: &mut Vec<SlotDesc>, expr: &str, label: String| {
        let idx = slots.len();
        let _ = writeln!(body, "    chk[{idx}] = floatBitsToUint({expr});");
        slots.push(SlotDesc::bits(label));
    };

    for (si, &(cols, rows, ty)) in ALL_MAT_SHAPES.iter().enumerate() {
        let base = (si as i32 + 1) * 10;
        let _ = writeln!(
            structs,
            "struct Wrap_{ty} {{ float pre; {ty} m; float post; }};"
        );
        let _ = writeln!(fields, "    float s_{ty};");
        let _ = writeln!(fields, "    {ty} a_{ty};");
        let _ = writeln!(fields, "    float sa_{ty};");
        let _ = writeln!(fields, "    {ty} arr_{ty}[2];");
        let _ = writeln!(fields, "    Wrap_{ty} w_{ty};");
        let _ = writeln!(fields, "    Wrap_{ty} warr_{ty}[2];");

        // Read existing patterned bytes first (samples every matrix, array, and struct).
        push_read(
            &mut body,
            &mut read_slots,
            &format!("s.s_{ty}"),
            format!("rd s_{ty}"),
        );
        for c in 0..cols {
            for r in 0..rows {
                push_read(
                    &mut body,
                    &mut read_slots,
                    &format!("s.a_{ty}[{c}][{r}]"),
                    format!("rd a_{ty}[{c}][{r}]"),
                );
            }
        }
        push_read(
            &mut body,
            &mut read_slots,
            &format!("s.sa_{ty}"),
            format!("rd sa_{ty}"),
        );
        for c in 0..cols {
            for r in 0..rows {
                push_read(
                    &mut body,
                    &mut read_slots,
                    &format!("s.arr_{ty}[1][{c}][{r}]"),
                    format!("rd arr_{ty}[1][{c}][{r}]"),
                );
                push_read(
                    &mut body,
                    &mut read_slots,
                    &format!("s.w_{ty}.m[{c}][{r}]"),
                    format!("rd w_{ty}.m[{c}][{r}]"),
                );
                push_read(
                    &mut body,
                    &mut read_slots,
                    &format!("s.warr_{ty}[1].m[{c}][{r}]"),
                    format!("rd warr_{ty}[1].m[{c}][{r}]"),
                );
            }
        }
        push_read(
            &mut body,
            &mut read_slots,
            &format!("s.w_{ty}.post"),
            format!("rd w_{ty}.post"),
        );

        // Write back: whole-matrix assignments + element writes to verify exact write strides
        // and that padding words in the SSBO match glslang byte-for-byte.
        let lit0 = mat_literal(cols, rows, ty, base);
        let lit1 = mat_literal(cols, rows, ty, base + 3);
        let lit2 = mat_literal(cols, rows, ty, base + 5);
        let _ = writeln!(body, "    s.s_{ty} = {:.2};", base as f32 + 0.5);
        let _ = writeln!(body, "    s.a_{ty} = {lit0};");
        let _ = writeln!(
            body,
            "    s.a_{ty}[{lc}][{lr}] = {:.2};",
            (base + 99) as f32 * 0.125,
            lc = cols - 1,
            lr = rows - 1
        );
        let _ = writeln!(body, "    s.sa_{ty} = {:.2};", base as f32 + 1.5);
        let _ = writeln!(body, "    s.arr_{ty}[0] = {lit1};");
        let _ = writeln!(body, "    s.arr_{ty}[1] = {lit2};");
        let _ = writeln!(body, "    s.w_{ty}.pre = {:.2};", base as f32 + 2.5);
        let _ = writeln!(body, "    s.w_{ty}.m = {lit0};");
        let _ = writeln!(body, "    s.w_{ty}.post = {:.2};", base as f32 + 3.5);
        let _ = writeln!(body, "    s.warr_{ty}[0].pre = {:.2};", base as f32 + 4.5);
        let _ = writeln!(body, "    s.warr_{ty}[0].m = {lit1};");
        let _ = writeln!(body, "    s.warr_{ty}[0].post = {:.2};", base as f32 + 5.5);
        let _ = writeln!(body, "    s.warr_{ty}[1].m = {lit2};");
    }

    // 2-level nested struct + opposite-order per-member overrides.
    structs.push_str(
        "struct DeepInner { float p; mat2 m2; mat3x2 m32; mat2x3 m23; float q; };\n\
         struct DeepOuter { float head; DeepInner d0; mat4x2 m42; DeepInner darr[2]; float tail; };\n",
    );
    let _ = writeln!(fields, "    DeepOuter deep;");
    let _ = writeln!(fields, "    layout({opp}) mat2 ov_m2;");
    let _ = writeln!(fields, "    layout({opp}) mat3x2 ov_m32;");
    let _ = writeln!(fields, "    layout({opp}) mat2x3 ov_m23;");
    let _ = writeln!(fields, "    layout({opp}) mat4x2 ov_m42;");
    let _ = writeln!(fields, "    float end_tag;");

    push_read(
        &mut body,
        &mut read_slots,
        "s.deep.darr[1].m32[2][1]",
        "rd deep.darr[1].m32[2][1]".to_owned(),
    );
    push_read(
        &mut body,
        &mut read_slots,
        "s.deep.m42[3][1]",
        "rd deep.m42[3][1]".to_owned(),
    );
    push_read(
        &mut body,
        &mut read_slots,
        "s.ov_m2[1][1]",
        "rd ov_m2[1][1]".to_owned(),
    );
    push_read(
        &mut body,
        &mut read_slots,
        "s.ov_m32[2][1]",
        "rd ov_m32[2][1]".to_owned(),
    );
    push_read(
        &mut body,
        &mut read_slots,
        "s.ov_m23[1][2]",
        "rd ov_m23[1][2]".to_owned(),
    );
    push_read(
        &mut body,
        &mut read_slots,
        "s.ov_m42[3][1]",
        "rd ov_m42[3][1]".to_owned(),
    );
    push_read(
        &mut body,
        &mut read_slots,
        "s.end_tag",
        "rd end_tag".to_owned(),
    );

    let _ = writeln!(body, "    s.deep.head = 901.0;");
    let _ = writeln!(
        body,
        "    s.deep.d0.m2 = {};",
        mat_literal(2, 2, "mat2", 111)
    );
    let _ = writeln!(
        body,
        "    s.deep.d0.m32 = {};",
        mat_literal(3, 2, "mat3x2", 121)
    );
    let _ = writeln!(
        body,
        "    s.deep.d0.m23 = {};",
        mat_literal(2, 3, "mat2x3", 131)
    );
    let _ = writeln!(
        body,
        "    s.deep.m42 = {};",
        mat_literal(4, 2, "mat4x2", 141)
    );
    let _ = writeln!(
        body,
        "    s.deep.darr[1].m32 = {};",
        mat_literal(3, 2, "mat3x2", 151)
    );
    let _ = writeln!(body, "    s.deep.tail = 902.0;");
    let _ = writeln!(body, "    s.ov_m2 = {};", mat_literal(2, 2, "mat2", 161));
    let _ = writeln!(body, "    s.ov_m32 = {};", mat_literal(3, 2, "mat3x2", 171));
    let _ = writeln!(body, "    s.ov_m23 = {};", mat_literal(2, 3, "mat2x3", 181));
    let _ = writeln!(body, "    s.ov_m42 = {};", mat_literal(4, 2, "mat4x2", 191));
    let _ = writeln!(body, "    s.end_tag = 999.5;");

    let chk_len = read_slots.len();
    let ssbo_words = 1400usize;
    let source = format!(
        "#version 450 core\n\
         layout(local_size_x = 1) in;\n\
         {structs}\n\
         layout({layout_std}, {order}, set = 0, binding = 0) buffer SsboAll {{\n\
         {fields}\
         }} s;\n\
         layout(std430, set = 0, binding = 1) buffer Chk {{\n\
             uint chk[{chk_len}];\n\
         }};\n\
         void main() {{\n\
         {body}\
         }}\n"
    );

    let mut output_slots = BTreeMap::new();
    output_slots.insert(
        0,
        (0..ssbo_words)
            .map(|i| SlotDesc::bits(format!("{layout_std}_{order}_ssbo_word[{i}]")))
            .collect(),
    );
    output_slots.insert(1, read_slots);

    ExecProgram {
        name: prog_name,
        category: Category::AggregatesLayout,
        source,
        bindings: vec![
            BindingSpec {
                binding: 0,
                kind: BindingKind::StorageReadWrite {
                    initial: patterned_bytes(ssbo_words, seed),
                },
            },
            BindingSpec {
                binding: 1,
                kind: BindingKind::StorageReadWrite {
                    initial: vec![0u8; chk_len * 4],
                },
            },
        ],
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
