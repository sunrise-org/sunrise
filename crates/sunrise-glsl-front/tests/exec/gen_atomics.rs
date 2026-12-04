use std::collections::BTreeMap;

use crate::gpu::{BindingKind, BindingSpec, ImageBindingFormat};
use crate::harness::{Category, ExecProgram, SlotDesc};

pub fn generate() -> Vec<ExecProgram> {
    vec![
        gen_buffer_atomics(),
        gen_shared_atomics_scalars(),
        gen_shared_atomics_arrays(),
        gen_image_atomics(),
        gen_atomics_signed_unsigned_edges(),
        gen_buffer_atomics_used_discarded_minmax(),
        gen_shared_atomics_used_discarded_minmax(),
        gen_image_atomics_used_discarded_minmax(),
        gen_image_atomics_compswap(),
    ]
}

fn gen_buffer_atomics() -> ExecProgram {
    let source = "\
#version 450 core
layout(local_size_x = 1) in;
layout(std430, set = 0, binding = 0) buffer AtomBuf {
    uint uval;
    int ival;
    uint uarr[4];
    int iarr[4];
    uint log_out[40];
};
void main() {
    uint k = 0u;
    log_out[k++] = atomicAdd(uval, 15u);
    log_out[k++] = atomicMin(uval, 10u);
    log_out[k++] = atomicMax(uval, 0x80000005u);
    log_out[k++] = atomicAnd(uval, 0x8000000fu);
    log_out[k++] = atomicOr(uval, 0x000000f0u);
    log_out[k++] = atomicXor(uval, 0x00000055u);
    log_out[k++] = atomicExchange(uval, 42u);
    log_out[k++] = atomicCompSwap(uval, 99u, 77u);
    log_out[k++] = atomicCompSwap(uval, 42u, 123u);
    log_out[k++] = uval;

    log_out[k++] = uint(atomicAdd(ival, -10));
    log_out[k++] = uint(atomicMin(ival, -20));
    log_out[k++] = uint(atomicMax(ival, -5));
    log_out[k++] = uint(atomicAnd(ival, 0x000000ff));
    log_out[k++] = uint(atomicOr(ival, 0x00000f00));
    log_out[k++] = uint(atomicXor(ival, 0x00000555));
    log_out[k++] = uint(atomicExchange(ival, -77));
    log_out[k++] = uint(atomicCompSwap(ival, 0, 5));
    log_out[k++] = uint(atomicCompSwap(ival, -77, 88));
    log_out[k++] = uint(ival);

    for (int i = 0; i < 4; i++) {
        log_out[k++] = atomicAdd(uarr[i], uint(i + 1) * 10u);
        log_out[k++] = uint(atomicAdd(iarr[i], -(i + 1) * 5));
    }
    log_out[k++] = uarr[2];
    log_out[k++] = uint(iarr[2]);
    log_out[39] = k;
}
";
    let mut initial = Vec::with_capacity(50 * 4);
    initial.extend_from_slice(&5u32.to_le_bytes());
    initial.extend_from_slice(&3i32.to_le_bytes());
    for i in 0..4u32 {
        initial.extend_from_slice(&(100 + i).to_le_bytes());
    }
    for i in 0..4i32 {
        initial.extend_from_slice(&(10 - i).to_le_bytes());
    }
    initial.resize(50 * 4, 0);

    let mut output_slots = BTreeMap::new();
    output_slots.insert(
        0,
        (0..50)
            .map(|i| SlotDesc::bits(format!("buf_atomics_word[{i}]")))
            .collect(),
    );
    ExecProgram {
        name: "atomics_buffer".to_owned(),
        category: Category::Atomics,
        source: source.to_owned(),
        bindings: vec![BindingSpec {
            binding: 0,
            kind: BindingKind::StorageReadWrite { initial },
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

fn gen_shared_atomics_scalars() -> ExecProgram {
    let source = "\
#version 450 core
layout(local_size_x = 1) in;
shared uint su;
shared int si;
layout(std430, set = 0, binding = 0) buffer Out {
    uint out_bits[24];
};
void main() {
    su = 7u;
    si = -3;
    uint k = 0u;
    out_bits[k++] = atomicAdd(su, 20u);
    out_bits[k++] = atomicMin(su, 12u);
    out_bits[k++] = atomicMax(su, 0x80000001u);
    out_bits[k++] = atomicAnd(su, 0x8000000fu);
    out_bits[k++] = atomicOr(su, 0x000000a0u);
    out_bits[k++] = atomicXor(su, 0x000000ffu);
    out_bits[k++] = atomicExchange(su, 55u);
    out_bits[k++] = atomicCompSwap(su, 10u, 20u);
    out_bits[k++] = atomicCompSwap(su, 55u, 66u);
    out_bits[k++] = su;

    out_bits[k++] = uint(atomicAdd(si, -7));
    out_bits[k++] = uint(atomicMin(si, -50));
    out_bits[k++] = uint(atomicMax(si, -2));
    out_bits[k++] = uint(atomicAnd(si, 0x000000ff));
    out_bits[k++] = uint(atomicOr(si, 0x00000300));
    out_bits[k++] = uint(atomicXor(si, 0x00000111));
    out_bits[k++] = uint(atomicExchange(si, -99));
    out_bits[k++] = uint(atomicCompSwap(si, 1, 2));
    out_bits[k++] = uint(atomicCompSwap(si, -99, 44));
    out_bits[k++] = uint(si);
    out_bits[23] = k;
}
";
    let mut output_slots = BTreeMap::new();
    output_slots.insert(
        0,
        (0..24)
            .map(|i| SlotDesc::bits(format!("shared_atomics_scalar[{i}]")))
            .collect(),
    );
    ExecProgram {
        name: "atomics_shared_scalars".to_owned(),
        category: Category::Atomics,
        source: source.to_owned(),
        bindings: vec![BindingSpec {
            binding: 0,
            kind: BindingKind::StorageReadWrite {
                initial: vec![0u8; 24 * 4],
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

fn gen_shared_atomics_arrays() -> ExecProgram {
    let source = "\
#version 450 core
layout(local_size_x = 1) in;
shared uint sarr[4];
shared int siarr[4];
layout(std430, set = 0, binding = 0) buffer Out {
    uint out_bits[8];
};
void main() {
    for (int i = 0; i < 4; i++) {
        sarr[i] = uint(i * 10);
        siarr[i] = -i * 10;
    }
    out_bits[0] = atomicAdd(sarr[2], 5u);
    out_bits[1] = sarr[2];
    out_bits[2] = uint(atomicMin(siarr[3], -100));
    out_bits[3] = uint(siarr[3]);
}
";
    let mut output_slots = BTreeMap::new();
    output_slots.insert(
        0,
        (0..8)
            .map(|i| SlotDesc::bits(format!("shared_atomics_arr[{i}]")))
            .collect(),
    );
    ExecProgram {
        name: "atomics_shared_arrays".to_owned(),
        category: Category::Atomics,
        source: source.to_owned(),
        bindings: vec![BindingSpec {
            binding: 0,
            kind: BindingKind::StorageReadWrite {
                initial: vec![0u8; 8 * 4],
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

fn gen_image_atomics() -> ExecProgram {
    let source = "\
#version 450 core
layout(local_size_x = 1) in;
layout(set = 0, binding = 0, r32ui) uniform uimage2D uimg;
layout(set = 0, binding = 1, r32i) uniform iimage2D iimg;
layout(std430, set = 0, binding = 2) buffer Out {
    uint out_bits[24];
};
void main() {
    ivec2 p0 = ivec2(0, 0);
    ivec2 p1 = ivec2(1, 0);
    uint k = 0u;
    out_bits[k++] = imageAtomicAdd(uimg, p0, 15u);
    out_bits[k++] = imageAtomicMin(uimg, p0, 12u);
    out_bits[k++] = imageAtomicMax(uimg, p0, 0x80000003u);
    out_bits[k++] = imageAtomicAnd(uimg, p0, 0x8000000fu);
    out_bits[k++] = imageAtomicOr(uimg, p0, 0x000000c0u);
    out_bits[k++] = imageAtomicXor(uimg, p0, 0x00000055u);
    out_bits[k++] = imageAtomicExchange(uimg, p0, 777u);
    out_bits[k++] = imageAtomicAdd(uimg, p0, 0u);
    out_bits[k++] = imageAtomicOr(uimg, p1, 0x10u);
    out_bits[k++] = imageAtomicAdd(uimg, p1, 0u);

    out_bits[k++] = uint(imageAtomicAdd(iimg, p0, -10));
    out_bits[k++] = uint(imageAtomicMin(iimg, p0, -30));
    out_bits[k++] = uint(imageAtomicMax(iimg, p0, -4));
    out_bits[k++] = uint(imageAtomicAnd(iimg, p0, 0x000000ff));
    out_bits[k++] = uint(imageAtomicOr(iimg, p0, 0x00000f00));
    out_bits[k++] = uint(imageAtomicXor(iimg, p0, 0x00000aaa));
    out_bits[k++] = uint(imageAtomicExchange(iimg, p0, -55));
    out_bits[k++] = uint(imageAtomicAdd(iimg, p0, 0));
    out_bits[k++] = uint(imageAtomicMax(iimg, p1, -1));
    out_bits[k++] = uint(imageAtomicAdd(iimg, p1, 0));
    out_bits[23] = k;
}
";
    let mut output_slots = BTreeMap::new();
    output_slots.insert(
        2,
        (0..24)
            .map(|i| SlotDesc::bits(format!("image_atomics_word[{i}]")))
            .collect(),
    );
    ExecProgram {
        name: "atomics_image_r32ui_r32i".to_owned(),
        category: Category::Atomics,
        source: source.to_owned(),
        bindings: vec![
            BindingSpec {
                binding: 0,
                kind: BindingKind::StorageTexture2D {
                    format: ImageBindingFormat::R32Uint,
                    width: 4,
                    height: 4,
                    initial_words: vec![5, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
                },
            },
            BindingSpec {
                binding: 1,
                kind: BindingKind::StorageTexture2D {
                    format: ImageBindingFormat::R32Sint,
                    width: 4,
                    height: 4,
                    initial_words: vec![
                        4i32 as u32,
                        (-20i32) as u32,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                    ],
                },
            },
            BindingSpec {
                binding: 2,
                kind: BindingKind::StorageReadWrite {
                    initial: vec![0u8; 24 * 4],
                },
            },
        ],
        workgroups: [1, 1, 1],
        local_size: [1, 1, 1],
        capabilities: naga::valid::Capabilities::TEXTURE_ATOMIC,
        output_slots,
        const_runtime_pairs: Vec::new(),
        requires_texture_atomic: true,
        lower_buffer_bools: false,
        requires_f64: false,
    }
}

fn gen_atomics_signed_unsigned_edges() -> ExecProgram {
    let source = "\
#version 450 core
layout(local_size_x = 1) in;
layout(set = 0, binding = 0, r32ui) uniform uimage2D uimg;
layout(set = 0, binding = 1, r32i) uniform iimage2D iimg;
layout(std430, set = 0, binding = 2) buffer EdgeBuf {
    uint u;
    int i;
    uint out_bits[24];
};
void main() {
    uint k = 0u;
    out_bits[k++] = atomicAdd(u, 2u);
    out_bits[k++] = atomicMin(u, 0x80000000u);
    out_bits[k++] = atomicMax(u, 0xffffffffu);
    out_bits[k++] = atomicCompSwap(u, 0xffffffffu, 0u);
    out_bits[k++] = u;

    out_bits[k++] = uint(atomicAdd(i, 1));
    out_bits[k++] = uint(atomicMin(i, -1));
    out_bits[k++] = uint(atomicMax(i, 0));
    out_bits[k++] = uint(atomicCompSwap(i, 0, -2147483647 - 1));
    out_bits[k++] = uint(i);

    ivec2 p = ivec2(0, 0);
    out_bits[k++] = imageAtomicAdd(uimg, p, 2u);
    out_bits[k++] = imageAtomicMin(uimg, p, 0x80000000u);
    out_bits[k++] = imageAtomicMax(uimg, p, 0xffffffffu);
    out_bits[k++] = imageAtomicExchange(uimg, p, 0u);
    out_bits[k++] = imageAtomicAdd(uimg, p, 0u);

    out_bits[k++] = uint(imageAtomicAdd(iimg, p, 1));
    out_bits[k++] = uint(imageAtomicMin(iimg, p, -1));
    out_bits[k++] = uint(imageAtomicMax(iimg, p, 0));
    out_bits[k++] = uint(imageAtomicExchange(iimg, p, 12345));
    out_bits[k++] = uint(imageAtomicAdd(iimg, p, 0));
    out_bits[23] = k;
}
";
    let mut initial = Vec::with_capacity(26 * 4);
    initial.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
    initial.extend_from_slice(&i32::MAX.to_le_bytes());
    initial.resize(26 * 4, 0);

    let mut output_slots = BTreeMap::new();
    output_slots.insert(
        2,
        (0..26)
            .map(|i| SlotDesc::bits(format!("atomics_edges_word[{i}]")))
            .collect(),
    );
    ExecProgram {
        name: "atomics_signed_unsigned_edges".to_owned(),
        category: Category::Atomics,
        source: source.to_owned(),
        bindings: vec![
            BindingSpec {
                binding: 0,
                kind: BindingKind::StorageTexture2D {
                    format: ImageBindingFormat::R32Uint,
                    width: 2,
                    height: 2,
                    initial_words: vec![u32::MAX, 0, 0, 0],
                },
            },
            BindingSpec {
                binding: 1,
                kind: BindingKind::StorageTexture2D {
                    format: ImageBindingFormat::R32Sint,
                    width: 2,
                    height: 2,
                    initial_words: vec![i32::MAX as u32, 0, 0, 0],
                },
            },
            BindingSpec {
                binding: 2,
                kind: BindingKind::StorageReadWrite { initial },
            },
        ],
        workgroups: [1, 1, 1],
        local_size: [1, 1, 1],
        capabilities: naga::valid::Capabilities::TEXTURE_ATOMIC,
        output_slots,
        const_runtime_pairs: Vec::new(),
        requires_texture_atomic: true,
        lower_buffer_bools: false,
        requires_f64: false,
    }
}

/// Every buffer atomic op (`Add`, `Min`, `Max`, `And`, `Or`, `Xor`, `Exchange`, `CompSwap`)
/// on both `uint` and `int` (scalar, array element, struct field), with return value BOTH
/// used and discarded, plus a full signed/unsigned `Min`/`Max` edge-case grid.
fn gen_buffer_atomics_used_discarded_minmax() -> ExecProgram {
    use std::fmt::Write as _;

    let mut body = String::new();
    let mut slots: Vec<SlotDesc> = Vec::new();
    let emit_u = |body: &mut String, slots: &mut Vec<SlotDesc>, expr: &str, label: String| {
        let idx = slots.len();
        let _ = writeln!(body, "    out_bits[{idx}] = {expr};");
        slots.push(SlotDesc::bits(label));
    };

    // 1. Every uint op: used vs discarded on scalar, array element, and struct member.
    let u_ops: &[(&str, &str)] = &[
        ("atomicAdd", "17u"),
        ("atomicMin", "0x80000005u"),
        ("atomicMax", "0x80000009u"),
        ("atomicAnd", "0x800000ffu"),
        ("atomicOr", "0x00000f00u"),
        ("atomicXor", "0x000005a5u"),
        ("atomicExchange", "0x12345678u"),
    ];
    for (ti, target) in ["u_sc", "u_arr[2]", "st.u"].iter().enumerate() {
        let init = 0x7fff_fff0u32.wrapping_add(ti as u32 * 5);
        let _ = writeln!(body, "    {target} = {init}u;");
        for &(op, arg) in u_ops {
            emit_u(
                &mut body,
                &mut slots,
                &format!("{op}({target}, {arg})"),
                format!("buf_u[{ti}] {op} used ret"),
            );
            emit_u(
                &mut body,
                &mut slots,
                target,
                format!("buf_u[{ti}] {op} used after"),
            );
            let _ = writeln!(body, "    {op}({target}, {arg});");
            emit_u(
                &mut body,
                &mut slots,
                target,
                format!("buf_u[{ti}] {op} discarded after"),
            );
        }
        // CompSwap miss + hit, both used and discarded.
        emit_u(
            &mut body,
            &mut slots,
            &format!("atomicCompSwap({target}, 0u, 99u)"),
            format!("buf_u[{ti}] CompSwap miss used"),
        );
        emit_u(
            &mut body,
            &mut slots,
            &format!("atomicCompSwap({target}, 0x12345678u, 0xabcdef01u)"),
            format!("buf_u[{ti}] CompSwap hit used"),
        );
        emit_u(
            &mut body,
            &mut slots,
            target,
            format!("buf_u[{ti}] CompSwap hit after"),
        );
        let _ = writeln!(body, "    atomicCompSwap({target}, 0u, 7u);");
        emit_u(
            &mut body,
            &mut slots,
            target,
            format!("buf_u[{ti}] CompSwap miss discarded"),
        );
        let _ = writeln!(
            body,
            "    atomicCompSwap({target}, 0xabcdef01u, 0x55aa55aau);"
        );
        emit_u(
            &mut body,
            &mut slots,
            target,
            format!("buf_u[{ti}] CompSwap hit discarded"),
        );
    }

    // 2. Every int op: used vs discarded on scalar, array element, and struct member.
    let i_ops: &[(&str, &str)] = &[
        ("atomicAdd", "-17"),
        ("atomicMin", "-100"),
        ("atomicMax", "50"),
        ("atomicAnd", "0x0000ffff"),
        ("atomicOr", "0x00ff0000"),
        ("atomicXor", "0x0055aa55"),
        ("atomicExchange", "-123456"),
    ];
    for (ti, target) in ["i_sc", "i_arr[3]", "st.i"].iter().enumerate() {
        let init = -10 + ti as i32 * 7;
        let _ = writeln!(body, "    {target} = {init};");
        for &(op, arg) in i_ops {
            emit_u(
                &mut body,
                &mut slots,
                &format!("uint({op}({target}, {arg}))"),
                format!("buf_i[{ti}] {op} used ret"),
            );
            emit_u(
                &mut body,
                &mut slots,
                &format!("uint({target})"),
                format!("buf_i[{ti}] {op} used after"),
            );
            let _ = writeln!(body, "    {op}({target}, {arg});");
            emit_u(
                &mut body,
                &mut slots,
                &format!("uint({target})"),
                format!("buf_i[{ti}] {op} discarded after"),
            );
        }
        emit_u(
            &mut body,
            &mut slots,
            &format!("uint(atomicCompSwap({target}, 0, 99))"),
            format!("buf_i[{ti}] CompSwap miss used"),
        );
        emit_u(
            &mut body,
            &mut slots,
            &format!("uint(atomicCompSwap({target}, -123456, -77))"),
            format!("buf_i[{ti}] CompSwap hit used"),
        );
        emit_u(
            &mut body,
            &mut slots,
            &format!("uint({target})"),
            format!("buf_i[{ti}] CompSwap hit after"),
        );
        let _ = writeln!(body, "    atomicCompSwap({target}, 0, 5);");
        emit_u(
            &mut body,
            &mut slots,
            &format!("uint({target})"),
            format!("buf_i[{ti}] CompSwap miss discarded"),
        );
        let _ = writeln!(body, "    atomicCompSwap({target}, -77, 42);");
        emit_u(
            &mut body,
            &mut slots,
            &format!("uint({target})"),
            format!("buf_i[{ti}] CompSwap hit discarded"),
        );
    }

    // 3. Exhaustive signed/unsigned Min & Max edge pairs (distinguishes SMin/SMax vs UMin/UMax).
    let u_pairs: &[(u32, u32)] = &[
        (0, 1),
        (0, 0x8000_0000),
        (0, u32::MAX),
        (0x7fff_ffff, 0x8000_0000),
        (0x8000_0000, 0x7fff_ffff),
        (0x8000_0000, u32::MAX),
        (u32::MAX, 0x7fff_ffff),
        (1, u32::MAX - 1),
    ];
    for &(a, b) in u_pairs {
        let _ = writeln!(body, "    u_sc = {a:#x}u;");
        emit_u(
            &mut body,
            &mut slots,
            &format!("atomicMin(u_sc, {b:#x}u)"),
            format!("buf uMin({a:#x},{b:#x}) ret"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "u_sc",
            format!("buf uMin({a:#x},{b:#x}) val"),
        );
        let _ = writeln!(body, "    u_sc = {a:#x}u;");
        emit_u(
            &mut body,
            &mut slots,
            &format!("atomicMax(u_sc, {b:#x}u)"),
            format!("buf uMax({a:#x},{b:#x}) ret"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "u_sc",
            format!("buf uMax({a:#x},{b:#x}) val"),
        );
    }

    let i_pairs: &[(i32, i32)] = &[
        (0, -1),
        (-1, 0),
        (-1, 1),
        (i32::MAX, i32::MIN),
        (i32::MIN, i32::MAX),
        (i32::MIN, -1),
        (i32::MIN, 0),
        (i32::MAX, -1),
    ];
    for &(a, b) in i_pairs {
        let a_expr = if a == i32::MIN {
            "(-2147483647 - 1)".to_owned()
        } else {
            format!("{a}")
        };
        let b_expr = if b == i32::MIN {
            "(-2147483647 - 1)".to_owned()
        } else {
            format!("{b}")
        };
        let _ = writeln!(body, "    i_sc = {a_expr};");
        emit_u(
            &mut body,
            &mut slots,
            &format!("uint(atomicMin(i_sc, {b_expr}))"),
            format!("buf iMin({a},{b}) ret"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "uint(i_sc)",
            format!("buf iMin({a},{b}) val"),
        );
        let _ = writeln!(body, "    i_sc = {a_expr};");
        emit_u(
            &mut body,
            &mut slots,
            &format!("uint(atomicMax(i_sc, {b_expr}))"),
            format!("buf iMax({a},{b}) ret"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "uint(i_sc)",
            format!("buf iMax({a},{b}) val"),
        );
    }

    let out_len = slots.len();
    let source = format!(
        "#version 450 core\n\
         layout(local_size_x = 1) in;\n\
         struct AtomStruct {{ uint u; int i; }};\n\
         layout(std430, set = 0, binding = 0) buffer AtomAll {{\n\
             uint u_sc;\n\
             int i_sc;\n\
             uint u_arr[4];\n\
             int i_arr[4];\n\
             AtomStruct st;\n\
             uint out_bits[{out_len}];\n\
         }};\n\
         void main() {{\n\
         {body}\
         }}\n"
    );

    // Header: u_sc(1) + i_sc(1) + u_arr(4) + i_arr(4) + st(2) = 12 words, then out_bits.
    let total_words = 12 + out_len;
    let mut all_slots: Vec<SlotDesc> = (0..12)
        .map(|i| SlotDesc::bits(format!("buf_atom_hdr[{i}]")))
        .collect();
    all_slots.extend(slots);
    let mut output_slots = BTreeMap::new();
    output_slots.insert(0, all_slots);

    ExecProgram {
        name: "atomics_buffer_used_discarded_minmax".to_owned(),
        category: Category::Atomics,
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

/// Every shared-variable atomic op (`Add`, `Min`, `Max`, `And`, `Or`, `Xor`, `Exchange`, `CompSwap`)
/// on `shared uint` and `shared int` scalars, used & discarded, signed/unsigned `Min`/`Max` grid,
/// plus a deterministic 8-lane commutative workgroup reduction with `barrier()`.
fn gen_shared_atomics_used_discarded_minmax() -> ExecProgram {
    use std::fmt::Write as _;

    let mut body = String::new();
    let mut slots: Vec<SlotDesc> = Vec::new();
    let emit_u = |body: &mut String, slots: &mut Vec<SlotDesc>, expr: &str, label: String| {
        let idx = slots.len();
        let _ = writeln!(body, "        out_bits[{idx}] = {expr};");
        slots.push(SlotDesc::bits(label));
    };

    // Lane 0 runs the complete used/discarded + min/max edge suite on shared scalars.
    let _ = writeln!(body, "    if (gl_LocalInvocationIndex == 0u) {{");
    let _ = writeln!(body, "        su = 0x7ffffff0u;");
    for &(op, arg) in &[
        ("atomicAdd", "17u"),
        ("atomicMin", "0x80000005u"),
        ("atomicMax", "0x80000009u"),
        ("atomicAnd", "0x800000ffu"),
        ("atomicOr", "0x00000f00u"),
        ("atomicXor", "0x000005a5u"),
        ("atomicExchange", "0x2468ace0u"),
    ] {
        emit_u(
            &mut body,
            &mut slots,
            &format!("{op}(su, {arg})"),
            format!("sh_u {op} used ret"),
        );
        emit_u(&mut body, &mut slots, "su", format!("sh_u {op} used after"));
        let _ = writeln!(body, "        {op}(su, {arg});");
        emit_u(
            &mut body,
            &mut slots,
            "su",
            format!("sh_u {op} discarded after"),
        );
    }
    emit_u(
        &mut body,
        &mut slots,
        "atomicCompSwap(su, 0u, 1u)",
        "sh_u CompSwap miss used".to_owned(),
    );
    emit_u(
        &mut body,
        &mut slots,
        "atomicCompSwap(su, 0x2468ace0u, 0x13579bdfu)",
        "sh_u CompSwap hit used".to_owned(),
    );
    let _ = writeln!(body, "        atomicCompSwap(su, 0u, 2u);");
    emit_u(
        &mut body,
        &mut slots,
        "su",
        "sh_u CompSwap miss discarded".to_owned(),
    );
    let _ = writeln!(
        body,
        "        atomicCompSwap(su, 0x13579bdfu, 0xdeadbeefu);"
    );
    emit_u(
        &mut body,
        &mut slots,
        "su",
        "sh_u CompSwap hit discarded".to_owned(),
    );

    let _ = writeln!(body, "        si = -10;");
    for &(op, arg) in &[
        ("atomicAdd", "-17"),
        ("atomicMin", "-100"),
        ("atomicMax", "50"),
        ("atomicAnd", "0x0000ffff"),
        ("atomicOr", "0x00ff0000"),
        ("atomicXor", "0x0055aa55"),
        ("atomicExchange", "-98765"),
    ] {
        emit_u(
            &mut body,
            &mut slots,
            &format!("uint({op}(si, {arg}))"),
            format!("sh_i {op} used ret"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "uint(si)",
            format!("sh_i {op} used after"),
        );
        let _ = writeln!(body, "        {op}(si, {arg});");
        emit_u(
            &mut body,
            &mut slots,
            "uint(si)",
            format!("sh_i {op} discarded after"),
        );
    }
    emit_u(
        &mut body,
        &mut slots,
        "uint(atomicCompSwap(si, 0, 1))",
        "sh_i CompSwap miss used".to_owned(),
    );
    emit_u(
        &mut body,
        &mut slots,
        "uint(atomicCompSwap(si, -98765, -33))",
        "sh_i CompSwap hit used".to_owned(),
    );
    let _ = writeln!(body, "        atomicCompSwap(si, 0, 2);");
    emit_u(
        &mut body,
        &mut slots,
        "uint(si)",
        "sh_i CompSwap miss discarded".to_owned(),
    );
    let _ = writeln!(body, "        atomicCompSwap(si, -33, 77);");
    emit_u(
        &mut body,
        &mut slots,
        "uint(si)",
        "sh_i CompSwap hit discarded".to_owned(),
    );

    for &(a, b) in &[
        (0u32, 0x8000_0000u32),
        (0x7fff_ffff, 0x8000_0000),
        (0x8000_0000, u32::MAX),
        (u32::MAX, 0),
    ] {
        let _ = writeln!(body, "        su = {a:#x}u; atomicMin(su, {b:#x}u);");
        emit_u(
            &mut body,
            &mut slots,
            "su",
            format!("sh uMin({a:#x},{b:#x}) discarded"),
        );
        let _ = writeln!(body, "        su = {a:#x}u; atomicMax(su, {b:#x}u);");
        emit_u(
            &mut body,
            &mut slots,
            "su",
            format!("sh uMax({a:#x},{b:#x}) discarded"),
        );
    }
    for &(a, b) in &[
        (0i32, -1i32),
        (i32::MAX, i32::MIN),
        (i32::MIN, -1),
        (i32::MAX, -1),
    ] {
        let ae = if a == i32::MIN {
            "(-2147483647 - 1)".to_owned()
        } else {
            format!("{a}")
        };
        let be = if b == i32::MIN {
            "(-2147483647 - 1)".to_owned()
        } else {
            format!("{b}")
        };
        let _ = writeln!(body, "        si = {ae}; atomicMin(si, {be});");
        emit_u(
            &mut body,
            &mut slots,
            "uint(si)",
            format!("sh iMin({a},{b}) discarded"),
        );
        let _ = writeln!(body, "        si = {ae}; atomicMax(si, {be});");
        emit_u(
            &mut body,
            &mut slots,
            "uint(si)",
            format!("sh iMax({a},{b}) discarded"),
        );
    }
    // Initialize workgroup reduction accumulators.
    let _ = writeln!(
        body,
        "        wg_u_add = 0u; wg_u_min = 0xffffffffu; wg_u_max = 0u; wg_u_or = 0u; wg_u_xor = 0u;\n\
                 wg_i_add = 0; wg_i_min = 2147483647; wg_i_max = -2147483647 - 1;\n\
             }}\n\
             barrier();\n\
             uint lid = gl_LocalInvocationIndex;\n\
             uint uv = (lid >= 4u) ? (0x80000000u + lid * 3u) : (lid * 5u + 1u);\n\
             int iv = int(lid) * 7 - 20;\n\
             atomicAdd(wg_u_add, uv);\n\
             atomicMin(wg_u_min, uv);\n\
             atomicMax(wg_u_max, uv);\n\
             atomicOr(wg_u_or, 1u << (lid * 3u));\n\
             atomicXor(wg_u_xor, uv);\n\
             atomicAdd(wg_i_add, iv);\n\
             atomicMin(wg_i_min, iv);\n\
             atomicMax(wg_i_max, iv);\n\
             barrier();\n\
             if (lid == 0u) {{"
    );
    emit_u(&mut body, &mut slots, "wg_u_add", "wg_u_add".to_owned());
    emit_u(&mut body, &mut slots, "wg_u_min", "wg_u_min".to_owned());
    emit_u(&mut body, &mut slots, "wg_u_max", "wg_u_max".to_owned());
    emit_u(&mut body, &mut slots, "wg_u_or", "wg_u_or".to_owned());
    emit_u(&mut body, &mut slots, "wg_u_xor", "wg_u_xor".to_owned());
    emit_u(
        &mut body,
        &mut slots,
        "uint(wg_i_add)",
        "wg_i_add".to_owned(),
    );
    emit_u(
        &mut body,
        &mut slots,
        "uint(wg_i_min)",
        "wg_i_min".to_owned(),
    );
    emit_u(
        &mut body,
        &mut slots,
        "uint(wg_i_max)",
        "wg_i_max".to_owned(),
    );
    let _ = writeln!(body, "    }}");

    let out_len = slots.len();
    let source = format!(
        "#version 450 core\n\
         layout(local_size_x = 8, local_size_y = 1, local_size_z = 1) in;\n\
         shared uint su;\n\
         shared int si;\n\
         shared uint wg_u_add;\n\
         shared uint wg_u_min;\n\
         shared uint wg_u_max;\n\
         shared uint wg_u_or;\n\
         shared uint wg_u_xor;\n\
         shared int wg_i_add;\n\
         shared int wg_i_min;\n\
         shared int wg_i_max;\n\
         layout(std430, set = 0, binding = 0) buffer Out {{\n\
             uint out_bits[{out_len}];\n\
         }};\n\
         void main() {{\n\
         {body}\
         }}\n"
    );

    let mut output_slots = BTreeMap::new();
    output_slots.insert(0, slots);

    ExecProgram {
        name: "atomics_shared_used_discarded_minmax".to_owned(),
        category: Category::Atomics,
        source,
        bindings: vec![BindingSpec {
            binding: 0,
            kind: BindingKind::StorageReadWrite {
                initial: vec![0u8; out_len * 4],
            },
        }],
        workgroups: [1, 1, 1],
        local_size: [8, 1, 1],
        capabilities: naga::valid::Capabilities::empty(),
        output_slots,
        const_runtime_pairs: Vec::new(),
        requires_texture_atomic: false,
        lower_buffer_bools: false,
        requires_f64: false,
    }
}

/// Every `imageAtomic*` op (`Add`, `Min`, `Max`, `And`, `Or`, `Xor`, `Exchange`) on `r32ui` and
/// `r32i` images, return values both used and discarded, plus signed/unsigned `Min`/`Max` grid.
fn gen_image_atomics_used_discarded_minmax() -> ExecProgram {
    use std::fmt::Write as _;

    let mut body = String::new();
    let mut slots: Vec<SlotDesc> = Vec::new();
    let emit_u = |body: &mut String, slots: &mut Vec<SlotDesc>, expr: &str, label: String| {
        let idx = slots.len();
        let _ = writeln!(body, "    out_bits[{idx}] = {expr};");
        slots.push(SlotDesc::bits(label));
    };

    let _ = writeln!(body, "    ivec2 p0 = ivec2(0, 0);");
    for &(op, arg) in &[
        ("imageAtomicAdd", "17u"),
        ("imageAtomicMin", "0x80000005u"),
        ("imageAtomicMax", "0x80000009u"),
        ("imageAtomicAnd", "0x800000ffu"),
        ("imageAtomicOr", "0x00000f00u"),
        ("imageAtomicXor", "0x000005a5u"),
        ("imageAtomicExchange", "0x13572468u"),
    ] {
        emit_u(
            &mut body,
            &mut slots,
            &format!("{op}(uimg, p0, {arg})"),
            format!("uimg {op} used ret"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "imageAtomicAdd(uimg, p0, 0u)",
            format!("uimg {op} used after"),
        );
        let _ = writeln!(body, "    {op}(uimg, p0, {arg});");
        emit_u(
            &mut body,
            &mut slots,
            "imageAtomicAdd(uimg, p0, 0u)",
            format!("uimg {op} discarded after"),
        );
    }

    for &(op, arg) in &[
        ("imageAtomicAdd", "-17"),
        ("imageAtomicMin", "-100"),
        ("imageAtomicMax", "50"),
        ("imageAtomicAnd", "0x0000ffff"),
        ("imageAtomicOr", "0x00ff0000"),
        ("imageAtomicXor", "0x0055aa55"),
        ("imageAtomicExchange", "-76543"),
    ] {
        emit_u(
            &mut body,
            &mut slots,
            &format!("uint({op}(iimg, p0, {arg}))"),
            format!("iimg {op} used ret"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "uint(imageAtomicAdd(iimg, p0, 0))",
            format!("iimg {op} used after"),
        );
        let _ = writeln!(body, "    {op}(iimg, p0, {arg});");
        emit_u(
            &mut body,
            &mut slots,
            "uint(imageAtomicAdd(iimg, p0, 0))",
            format!("iimg {op} discarded after"),
        );
    }

    // Signed/unsigned Min & Max edge pairs on images (both used and discarded).
    for &(a, b) in &[
        (0u32, 0x8000_0000u32),
        (0x7fff_ffff, 0x8000_0000),
        (0x8000_0000, 0x7fff_ffff),
        (0x8000_0000, u32::MAX),
        (u32::MAX, 0),
    ] {
        let _ = writeln!(body, "    imageAtomicExchange(uimg, p0, {a:#x}u);");
        emit_u(
            &mut body,
            &mut slots,
            &format!("imageAtomicMin(uimg, p0, {b:#x}u)"),
            format!("uimg uMin({a:#x},{b:#x}) ret"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "imageAtomicAdd(uimg, p0, 0u)",
            format!("uimg uMin({a:#x},{b:#x}) val"),
        );
        let _ = writeln!(
            body,
            "    imageAtomicExchange(uimg, p0, {a:#x}u); imageAtomicMin(uimg, p0, {b:#x}u);"
        );
        emit_u(
            &mut body,
            &mut slots,
            "imageAtomicAdd(uimg, p0, 0u)",
            format!("uimg uMin({a:#x},{b:#x}) discarded"),
        );

        let _ = writeln!(body, "    imageAtomicExchange(uimg, p0, {a:#x}u);");
        emit_u(
            &mut body,
            &mut slots,
            &format!("imageAtomicMax(uimg, p0, {b:#x}u)"),
            format!("uimg uMax({a:#x},{b:#x}) ret"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "imageAtomicAdd(uimg, p0, 0u)",
            format!("uimg uMax({a:#x},{b:#x}) val"),
        );
        let _ = writeln!(
            body,
            "    imageAtomicExchange(uimg, p0, {a:#x}u); imageAtomicMax(uimg, p0, {b:#x}u);"
        );
        emit_u(
            &mut body,
            &mut slots,
            "imageAtomicAdd(uimg, p0, 0u)",
            format!("uimg uMax({a:#x},{b:#x}) discarded"),
        );
    }
    for &(a, b) in &[
        (0i32, -1i32),
        (-1, 0),
        (i32::MAX, i32::MIN),
        (i32::MIN, i32::MAX),
        (i32::MIN, -1),
        (i32::MAX, -1),
    ] {
        let ae = if a == i32::MIN {
            "(-2147483647 - 1)".to_owned()
        } else {
            format!("{a}")
        };
        let be = if b == i32::MIN {
            "(-2147483647 - 1)".to_owned()
        } else {
            format!("{b}")
        };
        let _ = writeln!(body, "    imageAtomicExchange(iimg, p0, {ae});");
        emit_u(
            &mut body,
            &mut slots,
            &format!("uint(imageAtomicMin(iimg, p0, {be}))"),
            format!("iimg iMin({a},{b}) ret"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "uint(imageAtomicAdd(iimg, p0, 0))",
            format!("iimg iMin({a},{b}) val"),
        );
        let _ = writeln!(
            body,
            "    imageAtomicExchange(iimg, p0, {ae}); imageAtomicMin(iimg, p0, {be});"
        );
        emit_u(
            &mut body,
            &mut slots,
            "uint(imageAtomicAdd(iimg, p0, 0))",
            format!("iimg iMin({a},{b}) discarded"),
        );

        let _ = writeln!(body, "    imageAtomicExchange(iimg, p0, {ae});");
        emit_u(
            &mut body,
            &mut slots,
            &format!("uint(imageAtomicMax(iimg, p0, {be}))"),
            format!("iimg iMax({a},{b}) ret"),
        );
        emit_u(
            &mut body,
            &mut slots,
            "uint(imageAtomicAdd(iimg, p0, 0))",
            format!("iimg iMax({a},{b}) val"),
        );
        let _ = writeln!(
            body,
            "    imageAtomicExchange(iimg, p0, {ae}); imageAtomicMax(iimg, p0, {be});"
        );
        emit_u(
            &mut body,
            &mut slots,
            "uint(imageAtomicAdd(iimg, p0, 0))",
            format!("iimg iMax({a},{b}) discarded"),
        );
    }

    let out_len = slots.len();
    let source = format!(
        "#version 450 core\n\
         layout(local_size_x = 1) in;\n\
         layout(set = 0, binding = 0, r32ui) uniform uimage2D uimg;\n\
         layout(set = 0, binding = 1, r32i) uniform iimage2D iimg;\n\
         layout(std430, set = 0, binding = 2) buffer Out {{\n\
             uint out_bits[{out_len}];\n\
         }};\n\
         void main() {{\n\
         {body}\
         }}\n"
    );

    let mut output_slots = BTreeMap::new();
    output_slots.insert(2, slots);

    ExecProgram {
        name: "atomics_image_used_discarded_minmax".to_owned(),
        category: Category::Atomics,
        source,
        bindings: vec![
            BindingSpec {
                binding: 0,
                kind: BindingKind::StorageTexture2D {
                    format: ImageBindingFormat::R32Uint,
                    width: 2,
                    height: 2,
                    initial_words: vec![0x7fff_fff0, 0, 0, 0],
                },
            },
            BindingSpec {
                binding: 1,
                kind: BindingKind::StorageTexture2D {
                    format: ImageBindingFormat::R32Sint,
                    width: 2,
                    height: 2,
                    initial_words: vec![(-10i32) as u32, 0, 0, 0],
                },
            },
            BindingSpec {
                binding: 2,
                kind: BindingKind::StorageReadWrite {
                    initial: vec![0u8; out_len * 4],
                },
            },
        ],
        workgroups: [1, 1, 1],
        local_size: [1, 1, 1],
        capabilities: naga::valid::Capabilities::TEXTURE_ATOMIC,
        output_slots,
        const_runtime_pairs: Vec::new(),
        requires_texture_atomic: true,
        lower_buffer_bools: false,
        requires_f64: false,
    }
}

/// Isolated `imageAtomicCompSwap` test on `r32ui` and `r32i` (miss + hit, used + discarded).
fn gen_image_atomics_compswap() -> ExecProgram {
    let source = "\
#version 450 core
layout(local_size_x = 1) in;
layout(set = 0, binding = 0, r32ui) uniform uimage2D uimg;
layout(set = 0, binding = 1, r32i) uniform iimage2D iimg;
layout(std430, set = 0, binding = 2) buffer Out {
    uint out_bits[16];
};
void main() {
    ivec2 p = ivec2(0, 0);
    uint k = 0u;
    out_bits[k++] = imageAtomicCompSwap(uimg, p, 99u, 111u);
    out_bits[k++] = imageAtomicCompSwap(uimg, p, 42u, 777u);
    out_bits[k++] = imageAtomicAdd(uimg, p, 0u);
    imageAtomicCompSwap(uimg, p, 0u, 888u);
    out_bits[k++] = imageAtomicAdd(uimg, p, 0u);
    imageAtomicCompSwap(uimg, p, 777u, 999u);
    out_bits[k++] = imageAtomicAdd(uimg, p, 0u);

    out_bits[k++] = uint(imageAtomicCompSwap(iimg, p, 0, 111));
    out_bits[k++] = uint(imageAtomicCompSwap(iimg, p, -42, -777));
    out_bits[k++] = uint(imageAtomicAdd(iimg, p, 0));
    imageAtomicCompSwap(iimg, p, 0, -888);
    out_bits[k++] = uint(imageAtomicAdd(iimg, p, 0));
    imageAtomicCompSwap(iimg, p, -777, 1234);
    out_bits[k++] = uint(imageAtomicAdd(iimg, p, 0));
    out_bits[15] = k;
}
";
    let mut output_slots = BTreeMap::new();
    output_slots.insert(
        2,
        (0..16)
            .map(|i| SlotDesc::bits(format!("img_compswap[{i}]")))
            .collect(),
    );
    ExecProgram {
        name: "atomics_image_compswap".to_owned(),
        category: Category::Atomics,
        source: source.to_owned(),
        bindings: vec![
            BindingSpec {
                binding: 0,
                kind: BindingKind::StorageTexture2D {
                    format: ImageBindingFormat::R32Uint,
                    width: 2,
                    height: 2,
                    initial_words: vec![42, 0, 0, 0],
                },
            },
            BindingSpec {
                binding: 1,
                kind: BindingKind::StorageTexture2D {
                    format: ImageBindingFormat::R32Sint,
                    width: 2,
                    height: 2,
                    initial_words: vec![(-42i32) as u32, 0, 0, 0],
                },
            },
            BindingSpec {
                binding: 2,
                kind: BindingKind::StorageReadWrite {
                    initial: vec![0u8; 16 * 4],
                },
            },
        ],
        workgroups: [1, 1, 1],
        local_size: [1, 1, 1],
        capabilities: naga::valid::Capabilities::TEXTURE_ATOMIC,
        output_slots,
        const_runtime_pairs: Vec::new(),
        requires_texture_atomic: true,
        lower_buffer_bools: false,
        requires_f64: false,
    }
}
