use crate::gen_ops::ShaderBuilder;
use crate::gpu::{BindingKind, BindingSpec};
use crate::harness::{Category, ExecProgram, SlotDesc};

struct Value {
    ty: &'static str,
    initial: [&'static str; 2],
    encode: &'static str,
    update: [&'static str; 2],
    words: &'static [&'static str],
}

const BOOL: Value = Value {
    ty: "bool",
    initial: ["true", "false"],
    encode: "uint(x)",
    update: ["!x", "!y"],
    words: &[""],
};

const BVEC3: Value = Value {
    ty: "bvec3",
    initial: ["bvec3(true, false, true)", "bvec3(false, true, false)"],
    encode: "uint(x.x) + 2u * uint(x.y) + 4u * uint(x.z)",
    update: ["not(x)", "not(y)"],
    words: &[".x", ".y", ".z", " padding"],
};

const INT: Value = Value {
    ty: "int",
    initial: ["11", "23"],
    encode: "uint(x)",
    update: ["x + 32", "y + 64"],
    words: &[""],
};

const VEC3: Value = Value {
    ty: "vec3",
    initial: ["vec3(1.0, 2.0, 3.0)", "vec3(4.0, 5.0, 6.0)"],
    encode: "uint(x.x) + 16u * uint(x.y) + 256u * uint(x.z)",
    update: ["x + vec3(8.0)", "y + vec3(9.0)"],
    words: &[".x", ".y", ".z", " padding"],
};

struct IndexCase {
    name: &'static str,
    first: &'static str,
    second: &'static str,
    second_initial: &'static str,
    cursor: &'static str,
}

const INDICES: &[IndexCase] = &[
    IndexCase {
        name: "global",
        first: "a[i]",
        second: "c[++i]",
        second_initial: "c[1]",
        cursor: "i",
    },
    IndexCase {
        name: "volatile",
        first: "a[vi]",
        second: "c[++vi]",
        second_initial: "c[1]",
        cursor: "vi",
    },
    IndexCase {
        name: "coerced_local",
        first: "a[uint(local_i)]",
        second: "c[uint(++local_i)]",
        second_initial: "c[1]",
        cursor: "local_i",
    },
    IndexCase {
        name: "zero",
        first: "a[0]",
        second: "c[0]",
        second_initial: "c[0]",
        cursor: "i",
    },
    IndexCase {
        name: "postincrement",
        first: "a[i++]",
        second: "c[i++]",
        second_initial: "c[1]",
        cursor: "i",
    },
    IndexCase {
        name: "nested",
        first: "a[i].b[j]",
        second: "c[++i].b[++j]",
        second_initial: "c[1].b[1]",
        cursor: "i",
    },
];

pub fn generate() -> Vec<ExecProgram> {
    let mut programs = Vec::new();
    for index in INDICES {
        for (value, field) in [
            (&BOOL, false),
            (&BVEC3, false),
            (&BOOL, true),
            (&INT, false),
            (&VEC3, false),
            (&INT, true),
        ] {
            for qualifier in ["out", "inout"] {
                programs.push(generate_case(index, value, field, qualifier));
            }
        }
    }
    programs
}

fn generate_case(index: &IndexCase, value: &Value, field: bool, qualifier: &str) -> ExecProgram {
    let IndexCase {
        name,
        first,
        second,
        second_initial,
        cursor,
    } = *index;
    let Value {
        ty,
        initial,
        encode,
        update,
        words,
    } = *value;
    let nested = name == "nested";
    let volatile = name == "volatile";
    let local = name == "coerced_local";
    let inout = qualifier == "inout";
    let field_name = if field { "_field" } else { "" };
    let member = if field { ".value" } else { "" };
    let mut b = ShaderBuilder::new(
        format!("funcs_buffer_index_{name}_{ty}{field_name}_{qualifier}"),
        Category::FunctionsOrder,
    )
    .version(460);

    let element_type = if field {
        b.add_decl(&format!("struct Element {{ int guard; {ty} value; }};"));
        "Element"
    } else {
        ty
    };
    let (buffer_type, len) = if nested {
        b.add_decl(&format!("struct Row {{ {element_type} b[3]; }};"));
        b.add_decl("int j;");
        ("Row", 3)
    } else {
        (element_type, 5)
    };
    let storage_index = if volatile { "volatile int vi;" } else { "" };
    b.add_decl(&format!(
        "layout(std430, set = 0, binding = 1) buffer Data {{ {buffer_type} a[{len}]; {buffer_type} c[{len}]; {storage_index} }};"
    ));

    if cursor == "i" {
        b.add_decl("int i;");
    }
    b.add_decl(&format!("uint encode({ty} x) {{ return {encode}; }}"));
    b.add_decl("uvec2 backing_during_call;");
    let first_initial = if nested { "a[0].b[0]" } else { "a[0]" };
    let cursor_param = if local { ", inout int local_i" } else { "" };
    let inner_index = if nested { "uint(j)" } else { "0u" };
    let change_inner = if nested { "j = 2;" } else { "" };
    let changed_index = if nested { 2 } else { 3 };
    let observe_inputs = if inout {
        "observed.xy = uvec2(encode(x), encode(y));"
    } else {
        ""
    };
    let [new_x, new_y] = if inout {
        update
    } else {
        [initial[1], initial[0]]
    };
    b.add_decl(&format!(
        "uvec4 edit({qualifier} {ty} x, {qualifier} {ty} y{cursor_param}) {{\n\
            uvec4 observed = uvec4(0u, 0u, uint({cursor}), {inner_index});\n\
            {cursor} = {changed_index};\n\
            {change_inner}\n\
            {observe_inputs}\n\
            x = {new_x};\n\
            y = {new_y};\n\
            backing_during_call = uvec2(encode({first_initial}{member}), encode({second_initial}{member}));\n\
            return observed;\n\
         }}"
    ));

    let initial_index = "int(gl_LocalInvocationIndex)";
    if local {
        b.line(&format!("int local_i = {initial_index};"));
    } else {
        b.line(&format!("{cursor} = {initial_index};"));
    }
    if nested {
        b.line(&format!("j = {initial_index};"));
    }
    if nested {
        b.line(&format!(
            "for (int row = 0; row < {len}; row++) for (int col = 0; col < {len}; col++) c[row].b[col]{member} = {};",
            initial[0]
        ));
    } else {
        b.line(&format!(
            "for (int cell = 0; cell < {len}; cell++) c[cell]{member} = {};",
            initial[0]
        ));
    }
    if field {
        b.line(&format!("{first_initial}.guard = 41;"));
        b.line(&format!("{second_initial}.guard = 73;"));
    }
    b.line(&format!("{first_initial}{member} = {};", initial[0]));
    b.line(&format!("{second_initial}{member} = {};", initial[1]));
    let cursor_arg = if local { ", local_i" } else { "" };
    b.line(&format!(
        "uvec4 observed = edit({first}{member}, {second}{member}{cursor_arg});"
    ));
    if inout {
        b.emit_u32("observed.x", "first copy-in");
        b.emit_u32("observed.y", "second copy-in");
    }
    b.emit_u32("backing_during_call.x", "first backing value before return");
    b.emit_u32(
        "backing_during_call.y",
        "second backing value before return",
    );
    b.emit_u32("observed.z", format!("{cursor} at callee entry"));
    b.emit_i32(cursor, format!("{cursor} after return"));
    if nested {
        b.emit_u32("observed.w", "j at callee entry");
        b.emit_i32("j", "j after return");
    }

    // Both compilers encode storage bools as 32-bit 0/1 words, with a 16-byte std430 stride for bvec3 arrays.
    let mut slots = Vec::new();
    for array in ["a", "c"] {
        for i in 0..len {
            for j in 0..if nested { len } else { 1 } {
                let place = if nested {
                    format!("{array}[{i}].b[{j}]")
                } else {
                    format!("{array}[{i}]")
                };
                if field {
                    slots.push(SlotDesc::bits(format!("{place}.guard")));
                }
                for word in words {
                    slots.push(SlotDesc::bits(format!("{place}{member}{word}")));
                }
            }
        }
    }
    if volatile {
        slots.push(SlotDesc::bits("vi"));
        slots.resize_with(slots.len().next_multiple_of(words.len()), || {
            SlotDesc::bits("Data tail padding")
        });
    }
    let mut program = b.finish();
    program.lower_buffer_bools = matches!(ty, "bool" | "bvec3");
    program.bindings.push(BindingSpec {
        binding: 1,
        kind: BindingKind::StorageReadWrite {
            initial: vec![0; slots.len() * 4],
        },
    });
    program.output_slots.insert(1, slots);
    program
}
