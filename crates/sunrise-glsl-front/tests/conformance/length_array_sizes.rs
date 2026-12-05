use sunrise_glsl_front::env::Environment;
use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::stage::StageKind;

use crate::common::{compile_single, find_local_var, validate_all_stages};

const SOURCE: &str = "#version 430\n\
    layout(local_size_x = 64) in;\n\
    layout(std430, binding = 1) restrict buffer probeList { uint count; uint[64] data; } pl;\n\
    layout(std430, binding = 2) buffer Anon { vec4 cells[12]; };\n\
    shared struct { uint n; uint[pl.data.length()] items; } sh;\n\
    shared uint flat_items[pl.data.length() / 2];\n\
    shared float per_cell[cells.length()];\n\
    void main() {\n\
        uint i = gl_LocalInvocationIndex;\n\
        float local_copy[cells.length()];\n\
        local_copy[i % 12u] = cells[i % 12u].x;\n\
        sh.items[i] = pl.data[i];\n\
        flat_items[i / 2u] = i;\n\
        per_cell[i % 12u] = local_copy[i % 12u];\n\
        barrier();\n\
        if (i == 0u) pl.count = uint(sh.items.length() + flat_items.length()) + uint(per_cell.length());\n\
    }\n";

fn elements(module: &naga::Module, ty: naga::Handle<naga::Type>, member: Option<&str>) -> u32 {
    let ty = match (&module.types[ty].inner, member) {
        (naga::TypeInner::Struct { members, .. }, Some(name)) => {
            members
                .iter()
                .find(|m| m.name.as_deref() == Some(name))
                .unwrap_or_else(|| panic!("missing struct member `{name}`"))
                .ty
        }
        _ => ty,
    };
    match module.types[ty].inner {
        naga::TypeInner::Array {
            size: naga::ArraySize::Constant(n),
            ..
        } => n.get(),
        ref other => panic!("not a sized array: {other:?}"),
    }
}

#[test]
fn length_of_a_sized_buffer_member_sizes_an_array() {
    let compiled = compile_single(
        StageKind::Compute,
        "length_sizes.csh",
        SOURCE,
        &Environment::default(),
        &Limits::default(),
    )
    .unwrap_or_else(|e| panic!("compile failed: {e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
    let module = &compiled.stages[&StageKind::Compute].module;
    let global = |name: &str| {
        module
            .global_variables
            .iter()
            .find(|(_, g)| g.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("no global `{name}`"))
            .1
            .ty
    };
    assert_eq!(elements(module, global("sh"), Some("items")), 64);
    assert_eq!(elements(module, global("flat_items"), None), 32);
    assert_eq!(elements(module, global("per_cell"), None), 12);
    let local = find_local_var(module, "local_copy").expect("local_copy");
    assert_eq!(elements(module, local.ty, None), 12);
}
