use sunrise_glsl_front::env::Environment;
use sunrise_glsl_front::limits::Limits;
use sunrise_glsl_front::stage::StageKind;

use crate::common::{compile_single, validate_all_stages};

fn compiles_and_validates(body: &str) {
    let source = format!(
        "#version 450\nlayout(local_size_x = 1) in;\n\
         struct Cell {{ uint count; int sum; }};\n\
         layout(std430, binding = 0) buffer Buf {{ uint head; Cell cells[4]; uint v[]; }} buf;\n\
         layout(std430, binding = 1) buffer Out {{ float f[]; }};\n\
         shared uint shared_counts[4];\n\
         void main() {{\n{body}\n}}\n"
    );
    let compiled = compile_single(
        StageKind::Compute,
        "atomics.csh",
        &source,
        &Environment::default(),
        &Limits::default(),
    )
    .unwrap_or_else(|e| panic!("compile failed for:\n{source}\n{e}"));
    validate_all_stages(&compiled, naga::valid::Capabilities::empty());
}

#[test]
fn whole_struct_copied_out_and_in() {
    compiles_and_validates(
        "uint i = gl_GlobalInvocationID.x; atomicAdd(buf.cells[i].count, 1u);\n\
         Cell c = buf.cells[i]; f[0] = float(c.count);\n\
         c.sum = 2; buf.cells[0] = c;",
    );
}

#[test]
fn shared_array_copied_out() {
    compiles_and_validates(
        "shared_counts[gl_LocalInvocationIndex] = 0u; barrier();\n\
         atomicAdd(shared_counts[1], 2u); barrier();\n\
         uint copy[4] = shared_counts; f[0] = float(copy[1]);",
    );
}
