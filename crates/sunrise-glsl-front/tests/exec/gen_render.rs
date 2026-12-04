use std::collections::BTreeMap;

use sunrise_glsl_front::env::{Environment, NamedBinding, SamplerPolicy, TargetConventions};

use crate::gpu::{
    BindingKind, BindingSpec, ColorAttachmentFormat, ColorAttachmentSpec, DEPTH_ATTACHMENT_KEY,
    DepthAttachmentSpec, DrawCall, RenderSpec, SampledTexFormat,
};
use crate::harness::{Category, RenderExecProgram, SlotDesc};

pub fn generate() -> Vec<RenderExecProgram> {
    vec![
        gen_fragcoord_origin_and_discard(),
        gen_conventions_clip_and_fragcoord(),
        gen_derivatives_exact_gradient(),
        gen_interpolation_qualifiers(),
        gen_integer_varyings_vertex_instance_id(),
        gen_vertex_instance_index_signed_type(),
        gen_mrt_explicit_locations(),
        gen_frag_depth(),
        gen_tex_2d_nearest_ops(),
        gen_tex_array_3d_nearest(),
    ]
}

fn color_slots(prefix: &str, width: u32, height: u32, is_float: bool) -> Vec<SlotDesc> {
    let mut slots = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            for c in ['r', 'g', 'b', 'a'] {
                let label = format!("{prefix}({x},{y}).{c}");
                slots.push(if is_float {
                    SlotDesc::float(label)
                } else {
                    SlotDesc::bits(label)
                });
            }
        }
    }
    slots
}

fn depth_slots(prefix: &str, width: u32, height: u32) -> Vec<SlotDesc> {
    let mut slots = Vec::with_capacity((width * height) as usize);
    for y in 0..height {
        for x in 0..width {
            slots.push(SlotDesc::float(format!("{prefix}({x},{y}).d")));
        }
    }
    slots
}

fn fullscreen_tri_vs(z_expr: &str) -> String {
    format!(
        "#version 450 core\n\
         void main() {{\n\
             vec2 pos[3] = vec2[3](vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));\n\
             gl_Position = vec4(pos[gl_VertexIndex], {z_expr}, 1.0);\n\
         }}\n"
    )
}

// `gl_FragCoord` (neutral Vulkan upper-left origin `(0.5, 0.5)` at pixel `(0,0)`),
// `gl_FrontFacing`, and `discard` preserving sentinel clear values in both float and uint MRT.
fn gen_fragcoord_origin_and_discard() -> RenderExecProgram {
    let w = 8u32;
    let h = 8u32;
    let vert = fullscreen_tri_vs("0.25");
    let frag = "\
#version 450 core
layout(location = 0) out vec4 out_f;
layout(location = 1) out uvec4 out_u;
void main() {
    int ix = int(gl_FragCoord.x);
    int iy = int(gl_FragCoord.y);
    if (((ix + iy) % 3) == 0 || ix == 7) {
        discard;
    }
    out_f = gl_FragCoord;
    out_u = uvec4(uint(ix), uint(iy), gl_FrontFacing ? 1u : 0u, 0x55aa0001u);
}
";
    let mut output_slots = BTreeMap::new();
    output_slots.insert(0, color_slots("fc", w, h, true));
    output_slots.insert(1, color_slots("fc_u", w, h, false));

    RenderExecProgram {
        name: "render_fragcoord_origin_discard".to_owned(),
        category: Category::Render,
        vert_source: vert,
        frag_source: frag.to_owned(),
        env: Environment::default(),
        glslang_defines: Vec::new(),
        render: RenderSpec {
            width: w,
            height: h,
            bindings: Vec::new(),
            color_attachments: vec![
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Float,
                    clear: [7.0, 11.0, 13.0, 17.0],
                },
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Uint,
                    clear: [
                        0x1111_0001u32 as f64,
                        0x1111_0002u32 as f64,
                        0x1111_0003u32 as f64,
                        0x1111_0004u32 as f64,
                    ],
                },
            ],
            depth_attachment: None,
            draws: vec![DrawCall {
                vertices: 3,
                instances: 1,
                first_vertex: 0,
                first_instance: 0,
            }],
        },
        output_slots,
    }
}

// The glslang control applies the conventions explicitly so both shaders render the same workload.
fn gen_conventions_clip_and_fragcoord() -> RenderExecProgram {
    let w = 8u32;
    let h = 8u32;
    let vert = "\
#version 450 core
void main() {
    vec2 pos[6] = vec2[6](
        vec2(-1.0, 0.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
        vec2(-1.0, 0.0), vec2(1.0, 1.0), vec2(-1.0, 1.0)
    );
    gl_Position = vec4(pos[gl_VertexIndex], -0.5, 1.0);
#ifdef EXPLICIT_CONVENTIONS
    gl_Position.y = -gl_Position.y;
    gl_Position.z = (gl_Position.z + gl_Position.w) * 0.5;
#endif
}
";
    let frag = "\
#version 450 core
layout(std140, set = 0, binding = 0) uniform View {
    vec2 u_view_size;
};
layout(location = 0) out vec4 out_f;
void main() {
    vec4 coord = gl_FragCoord;
#ifdef EXPLICIT_CONVENTIONS
    coord.y = u_view_size.y - coord.y;
#endif
    out_f = vec4(coord.xyz, u_view_size.x);
}
";
    let env = Environment {
        conventions: TargetConventions {
            remap_clip_z_to_zero_one: true,
            flip_clip_y: true,
            flip_frag_coord_y: true,
            target_size_uniform: Some("u_view_size".to_owned()),
            ..TargetConventions::default()
        },
        ..Environment::default()
    };

    let mut ubo_bytes = Vec::with_capacity(16);
    ubo_bytes.extend_from_slice(&(w as f32).to_le_bytes());
    ubo_bytes.extend_from_slice(&(h as f32).to_le_bytes());
    ubo_bytes.extend_from_slice(&0.0f32.to_le_bytes());
    ubo_bytes.extend_from_slice(&0.0f32.to_le_bytes());

    let mut slots = Vec::with_capacity((w * h * 4) as usize);
    let rule =
        "Sunrise TargetConventions: flip_clip_y + remap_clip_z_to_zero_one + flip_frag_coord_y";
    for y in 0..h {
        for x in 0..w {
            // wgpu's negative viewport puts flipped clip y in [-1,0] on the bottom half, with z=(-0.5+1)/2 and FragCoord.y=h-(y+0.5).
            let expected: [f32; 4] = if y >= h / 2 {
                [x as f32 + 0.5, h as f32 - (y as f32 + 0.5), 0.25, w as f32]
            } else {
                [-1.0, -2.0, -3.0, -4.0]
            };
            for (ci, ch) in ['r', 'g', 'b', 'a'].iter().enumerate() {
                slots.push(SlotDesc::spec_expected(
                    format!("conv({x},{y}).{ch}"),
                    expected[ci].to_bits(),
                    rule,
                ));
            }
        }
    }
    let mut output_slots = BTreeMap::new();
    output_slots.insert(0, slots);

    RenderExecProgram {
        name: "render_conventions_clip_fragcoord".to_owned(),
        category: Category::Render,
        vert_source: vert.to_owned(),
        frag_source: frag.to_owned(),
        env,
        glslang_defines: vec!["EXPLICIT_CONVENTIONS=1".to_owned()],
        render: RenderSpec {
            width: w,
            height: h,
            bindings: vec![BindingSpec {
                binding: 0,
                kind: BindingKind::UniformRead(ubo_bytes),
            }],
            color_attachments: vec![ColorAttachmentSpec {
                format: ColorAttachmentFormat::Rgba32Float,
                clear: [-1.0, -2.0, -3.0, -4.0],
            }],
            depth_attachment: None,
            draws: vec![DrawCall {
                vertices: 6,
                instances: 1,
                first_vertex: 0,
                first_instance: 0,
            }],
        },
        output_slots,
    }
}

// Screen-space derivatives (`dFdx`, `dFdy`, `fwidth`, `*Coarse`, `*Fine`) on an exact
// dyadic linear gradient so every derivative bit is exact IEEE-754.
fn gen_derivatives_exact_gradient() -> RenderExecProgram {
    let w = 8u32;
    let h = 8u32;
    let vert = "\
#version 450 core
layout(location = 0) out vec2 v_grad;
void main() {
    vec2 pos[3] = vec2[3](vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    vec2 ndc = pos[gl_VertexIndex];
    // Pixel coordinates in [0, 8]: px = (ndc.x + 1) * 4, py = (ndc.y + 1) * 4.
    float px = (ndc.x + 1.0) * 4.0;
    float py = (ndc.y + 1.0) * 4.0;
    v_grad = vec2(px * 3.0 + py * 0.5, px * (-2.0) + py * 4.0);
    gl_Position = vec4(ndc, 0.5, 1.0);
}
";
    let frag = "\
#version 450 core
layout(location = 0) in vec2 v_grad;
layout(location = 0) out vec4 out_std;
layout(location = 1) out vec4 out_cf;
void main() {
    vec2 dx = dFdx(v_grad);
    vec2 dy = dFdy(v_grad);
    vec2 fw = fwidth(v_grad);
    out_std = vec4(dx.x, dy.x, fw.x, fw.y);
    float f_dx = dFdxFine(gl_FragCoord.x);
    float f_dy = dFdyFine(gl_FragCoord.y);
    float c_fw = fwidthCoarse(v_grad.y);
    float f_fw = fwidthFine(v_grad.y);
    out_cf = vec4(f_dx, f_dy, c_fw, f_fw);
}
";
    let mut output_slots = BTreeMap::new();
    output_slots.insert(0, color_slots("deriv_std", w, h, true));
    output_slots.insert(1, color_slots("deriv_cf", w, h, true));

    RenderExecProgram {
        name: "render_derivatives_exact_gradient".to_owned(),
        category: Category::Render,
        vert_source: vert.to_owned(),
        frag_source: frag.to_owned(),
        env: Environment::default(),
        glslang_defines: Vec::new(),
        render: RenderSpec {
            width: w,
            height: h,
            bindings: Vec::new(),
            color_attachments: vec![
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Float,
                    clear: [0.0; 4],
                },
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Float,
                    clear: [0.0; 4],
                },
            ],
            depth_attachment: None,
            draws: vec![DrawCall {
                vertices: 3,
                instances: 1,
                first_vertex: 0,
                first_instance: 0,
            }],
        },
        output_slots,
    }
}

// Distinct clip w values of 1, 2, and 4 make perspective-correct and screen-linear interpolation diverge.
fn gen_interpolation_qualifiers() -> RenderExecProgram {
    let w = 8u32;
    let h = 8u32;
    let vert = "\
#version 450 core
layout(location = 0) flat out vec4 v_flat;
layout(location = 1) smooth out vec4 v_smooth;
layout(location = 2) noperspective out vec2 v_noper;
layout(location = 3) centroid out vec2 v_cent;
layout(location = 4) noperspective centroid out float v_noper_cent;
layout(location = 5) sample out vec4 v_sample;
void main() {
    // Non-uniform clip-space w so perspective-correct != noperspective.
    vec4 clip[3] = vec4[3](
        vec4(-1.0, -1.0, 0.25, 1.0),
        vec4( 6.0, -2.0, 1.00, 2.0),
        vec4(-4.0, 12.0, 3.00, 4.0)
    );
    vec4 attrs[3] = vec4[3](
        vec4(1.0, 10.0, 100.0, 0.25),
        vec4(2.0, 20.0, 200.0, 0.50),
        vec4(4.0, 40.0, 400.0, 0.75)
    );
    int i = int(gl_VertexIndex);
    gl_Position = clip[i];
    v_flat = attrs[i];
    v_smooth = attrs[i];
    v_noper = attrs[i].xy;
    v_cent = attrs[i].zw;
    v_noper_cent = attrs[i].x + attrs[i].w;
    v_sample = attrs[i].yxwz;
}
";
    let frag = "\
#version 450 core
layout(location = 0) flat in vec4 v_flat;
layout(location = 1) smooth in vec4 v_smooth;
layout(location = 2) noperspective in vec2 v_noper;
layout(location = 3) centroid in vec2 v_cent;
layout(location = 4) noperspective centroid in float v_noper_cent;
layout(location = 5) sample in vec4 v_sample;
layout(location = 0) out vec4 out_flat;
layout(location = 1) out vec4 out_smooth;
layout(location = 2) out vec4 out_noper_cent;
layout(location = 3) out vec4 out_sample;
void main() {
    out_flat = v_flat;
    out_smooth = v_smooth;
    out_noper_cent = vec4(v_noper.x, v_noper.y, v_cent.x, v_noper_cent);
    out_sample = v_sample;
}
";
    let mut output_slots = BTreeMap::new();
    output_slots.insert(0, color_slots("interp_flat", w, h, true));
    output_slots.insert(1, color_slots("interp_smooth", w, h, true));
    output_slots.insert(2, color_slots("interp_nc", w, h, true));
    output_slots.insert(3, color_slots("interp_sample", w, h, true));

    RenderExecProgram {
        name: "render_interpolation_qualifiers".to_owned(),
        category: Category::Render,
        vert_source: vert.to_owned(),
        frag_source: frag.to_owned(),
        env: Environment {
            capabilities: naga::valid::Capabilities::MULTISAMPLED_SHADING,
            ..Environment::default()
        },
        glslang_defines: Vec::new(),
        render: RenderSpec {
            width: w,
            height: h,
            bindings: Vec::new(),
            color_attachments: vec![
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Float,
                    clear: [-9.0; 4],
                },
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Float,
                    clear: [-9.0; 4],
                },
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Float,
                    clear: [-9.0; 4],
                },
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Float,
                    clear: [-9.0; 4],
                },
            ],
            depth_attachment: None,
            draws: vec![DrawCall {
                vertices: 3,
                instances: 1,
                first_vertex: 0,
                first_instance: 0,
            }],
        },
        output_slots,
    }
}

// Integer varyings (`flat uvec4`, `flat ivec4`), `gl_VertexIndex`, and `gl_InstanceIndex`
// tiling 4 instanced quads across an 8x8 framebuffer into `Rgba32Uint` + `Rgba32Sint` MRT.
fn gen_integer_varyings_vertex_instance_id() -> RenderExecProgram {
    let w = 8u32;
    let h = 8u32;
    let vert = "\
#version 450 core
layout(location = 0) flat out uvec4 v_uv;
layout(location = 1) flat out ivec4 v_iv;
void main() {
    int vid = int(gl_VertexIndex);
    int iid = int(gl_InstanceIndex);
    vec2 quad[6] = vec2[6](
        vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(1.0, 1.0),
        vec2(0.0, 0.0), vec2(1.0, 1.0), vec2(0.0, 1.0)
    );
    float qx = float(iid & 1);
    float qy = float((iid >> 1) & 1);
    vec2 ndc = (vec2(qx, qy) + quad[vid]) - vec2(1.0, 1.0);
    gl_Position = vec4(ndc, 0.5, 1.0);
    v_uv = uvec4(uint(vid), uint(iid), 0x80000000u + uint(iid * 17 + vid), uint(iid * 100 + vid));
    v_iv = ivec4(-vid - 1, -iid * 10 - 3, (-2147483647 - 1) + iid, (iid - 2) * 7 + vid);
}
";
    let frag = "\
#version 450 core
layout(location = 0) flat in uvec4 v_uv;
layout(location = 1) flat in ivec4 v_iv;
layout(location = 0) out uvec4 out_u;
layout(location = 1) out ivec4 out_i;
void main() {
    out_u = v_uv ^ uvec4(uint(gl_FragCoord.x), uint(gl_FragCoord.y), 0u, 1u);
    out_i = v_iv + ivec4(int(gl_FragCoord.x), -int(gl_FragCoord.y), 0, 1);
}
";
    let mut output_slots = BTreeMap::new();
    output_slots.insert(0, color_slots("intvar_u", w, h, false));
    output_slots.insert(1, color_slots("intvar_i", w, h, false));

    RenderExecProgram {
        name: "render_int_varyings_vertex_instance".to_owned(),
        category: Category::Render,
        vert_source: vert.to_owned(),
        frag_source: frag.to_owned(),
        env: Environment::default(),
        glslang_defines: Vec::new(),
        render: RenderSpec {
            width: w,
            height: h,
            bindings: Vec::new(),
            color_attachments: vec![
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Uint,
                    clear: [0.0; 4],
                },
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Sint,
                    clear: [0.0; 4],
                },
            ],
            depth_attachment: None,
            draws: vec![DrawCall {
                vertices: 6,
                instances: 4,
                first_vertex: 0,
                first_instance: 0,
            }],
        },
        output_slots,
    }
}

// Isolates GLSL 4.60 §7.1 / GL_KHR_vulkan_glsl signed `int` type of `gl_VertexIndex` and
// `gl_InstanceIndex` (X4-14: sunrise-glsl-front currently types them as `uint`).
fn gen_vertex_instance_index_signed_type() -> RenderExecProgram {
    let w = 4u32;
    let h = 4u32;
    let vert = "\
#version 450 core
layout(location = 0) flat out ivec2 v_ids;
void main() {
    vec2 pos[3] = vec2[3](vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    int vid = gl_VertexIndex;
    int iid = gl_InstanceIndex;
    gl_Position = vec4(pos[vid], 0.5, 1.0);
    v_ids = ivec2(vid, iid);
}
";
    let frag = "\
#version 450 core
layout(location = 0) flat in ivec2 v_ids;
layout(location = 0) out ivec4 out_i;
void main() {
    out_i = ivec4(v_ids.x, v_ids.y, -v_ids.x, 1);
}
";
    let mut output_slots = BTreeMap::new();
    output_slots.insert(0, color_slots("vid_iid", w, h, false));

    RenderExecProgram {
        name: "render_vertex_instance_index_signed".to_owned(),
        category: Category::Render,
        vert_source: vert.to_owned(),
        frag_source: frag.to_owned(),
        env: Environment::default(),
        glslang_defines: Vec::new(),
        render: RenderSpec {
            width: w,
            height: h,
            bindings: Vec::new(),
            color_attachments: vec![ColorAttachmentSpec {
                format: ColorAttachmentFormat::Rgba32Sint,
                clear: [0.0; 4],
            }],
            depth_attachment: None,
            draws: vec![DrawCall {
                vertices: 3,
                instances: 1,
                first_vertex: 0,
                first_instance: 2,
            }],
        },
        output_slots,
    }
}

// Multiple colour outputs with explicit out-of-order locations (`3, 1, 0, 2`) and mixed
// float/uint/sint attachment formats.
fn gen_mrt_explicit_locations() -> RenderExecProgram {
    let w = 4u32;
    let h = 4u32;
    let vert = fullscreen_tri_vs("0.5");
    let frag = "\
#version 450 core
layout(location = 3) out vec4 out_loc3;
layout(location = 1) out uvec4 out_loc1;
layout(location = 0) out vec4 out_loc0;
layout(location = 2) out ivec4 out_loc2;
void main() {
    int ix = int(gl_FragCoord.x);
    int iy = int(gl_FragCoord.y);
    out_loc0 = vec4(float(ix), float(iy), float(ix + iy) * 0.25, -1.5);
    out_loc1 = uvec4(uint(ix) + 10u, uint(iy) + 20u, 0xf00d0000u | uint(ix * 4 + iy), 0xffffffffu);
    out_loc2 = ivec4(-ix - 1, -iy - 10, (ix - iy) * 100, -2147483647 - 1);
    out_loc3 = vec4(float(ix * 4 + iy), -float(iy), 0.125, 42.0);
}
";
    let mut output_slots = BTreeMap::new();
    output_slots.insert(0, color_slots("mrt0", w, h, true));
    output_slots.insert(1, color_slots("mrt1", w, h, false));
    output_slots.insert(2, color_slots("mrt2", w, h, false));
    output_slots.insert(3, color_slots("mrt3", w, h, true));

    RenderExecProgram {
        name: "render_mrt_explicit_locations".to_owned(),
        category: Category::Render,
        vert_source: vert,
        frag_source: frag.to_owned(),
        env: Environment::default(),
        glslang_defines: Vec::new(),
        render: RenderSpec {
            width: w,
            height: h,
            bindings: Vec::new(),
            color_attachments: vec![
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Float,
                    clear: [0.0; 4],
                },
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Uint,
                    clear: [0.0; 4],
                },
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Sint,
                    clear: [0.0; 4],
                },
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Float,
                    clear: [0.0; 4],
                },
            ],
            depth_attachment: None,
            draws: vec![DrawCall {
                vertices: 3,
                instances: 1,
                first_vertex: 0,
                first_instance: 0,
            }],
        },
        output_slots,
    }
}

// `gl_FragDepth`: two draws in one pass (`CompareFunction::Less`) where draw 0 writes custom
// per-pixel `gl_FragDepth` and draw 1 writes fixed `gl_FragDepth = 0.375`, reading back BOTH
// the color attachment and the `Depth32Float` depth attachment bit-for-bit.
fn gen_frag_depth() -> RenderExecProgram {
    let w = 8u32;
    let h = 8u32;
    let vert = "\
#version 450 core
layout(location = 0) flat out int v_pass;
void main() {
    vec2 pos[3] = vec2[3](vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    gl_Position = vec4(pos[gl_VertexIndex], 0.5, 1.0);
    v_pass = int(gl_InstanceIndex);
}
";
    let frag = "\
#version 450 core
layout(location = 0) flat in int v_pass;
layout(location = 0) out vec4 out_col;
void main() {
    float px = floor(gl_FragCoord.x);
    float py = floor(gl_FragCoord.y);
    if (v_pass == 0) {
        // Exact binary fractions in (0, 1): denominator 16.
        float d = (px + 0.5) / 16.0 + ((py >= 4.0) ? 0.5 : 0.0);
        gl_FragDepth = d;
        out_col = vec4(1.0, d, px, py);
    } else {
        gl_FragDepth = 0.375;
        out_col = vec4(2.0, 0.375, px, py);
    }
}
";
    let mut output_slots = BTreeMap::new();
    output_slots.insert(0, color_slots("fdepth_col", w, h, true));
    output_slots.insert(DEPTH_ATTACHMENT_KEY, depth_slots("fdepth_z", w, h));

    RenderExecProgram {
        name: "render_frag_depth".to_owned(),
        category: Category::Render,
        vert_source: vert.to_owned(),
        frag_source: frag.to_owned(),
        env: Environment::default(),
        glslang_defines: Vec::new(),
        render: RenderSpec {
            width: w,
            height: h,
            bindings: Vec::new(),
            color_attachments: vec![ColorAttachmentSpec {
                format: ColorAttachmentFormat::Rgba32Float,
                clear: [0.0; 4],
            }],
            depth_attachment: Some(DepthAttachmentSpec {
                clear: 1.0,
                compare: wgpu::CompareFunction::Less,
                write_enabled: true,
            }),
            draws: vec![
                DrawCall {
                    vertices: 3,
                    instances: 1,
                    first_vertex: 0,
                    first_instance: 0,
                },
                DrawCall {
                    vertices: 3,
                    instances: 1,
                    first_vertex: 0,
                    first_instance: 1,
                },
            ],
        },
        output_slots,
    }
}

fn make_f32_tex_bytes(w: u32, h: u32, slices: u32, mip: u32, base: f32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * slices * 16) as usize);
    for z in 0..slices {
        for y in 0..h {
            for x in 0..w {
                let vals = [
                    base + x as f32 * 0.25 + mip as f32 * 10.0,
                    base + y as f32 * 0.5 + z as f32 * 20.0,
                    -(x as f32 + y as f32 * 4.0 + z as f32 * 16.0) * 0.125,
                    (mip + 1) as f32 + (x + y + z) as f32 * 0.0625,
                ];
                for v in vals {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
        }
    }
    out
}

fn make_u32_tex_bytes(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 16) as usize);
    for y in 0..h {
        for x in 0..w {
            let vals = [
                0x8000_0000u32 + x * 17 + y * 3,
                x * 100 + y,
                0xffff_fff0u32 - (x + y * 4),
                (x << 8) | y,
            ];
            for v in vals {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    out
}

fn make_i32_tex_bytes(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 16) as usize);
    for y in 0..h {
        for x in 0..w {
            let vals = [
                -(x as i32) * 13 - (y as i32) * 5 - 1,
                i32::MIN + (x + y * 4) as i32,
                (x as i32 - 2) * 100 + y as i32,
                i32::MAX - (x + y) as i32,
            ];
            for v in vals {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    out
}

// Nearest-filtered 2D texture ops (`texture`, `textureLod`, `textureOffset`, `texelFetch`,
// `textureSize`) on float (`sampler2D`, 2 mips), uint (`usampler2D`), and sint (`isampler2D`)
// textures sampled at exact texel centers (`(i + 0.5) / 4.0`).
fn gen_tex_2d_nearest_ops() -> RenderExecProgram {
    let w = 8u32;
    let h = 8u32;
    let vert = fullscreen_tri_vs("0.5");
    // Same shader body compiled by ours (combined samplers lowered to binding N / N+1) and
    // glslang (-DUSE_SEPARATE_SAMPLERS=1, separate texture/sampler at identical bindings N / N+1).
    let frag = "\
#version 450 core
#ifdef USE_SEPARATE_SAMPLERS
layout(set = 0, binding = 0) uniform texture2D u_t2d_t;
layout(set = 0, binding = 1) uniform sampler u_t2d_s;
layout(set = 0, binding = 2) uniform utexture2D u_ut2d_t;
layout(set = 0, binding = 3) uniform sampler u_ut2d_s;
layout(set = 0, binding = 4) uniform itexture2D u_it2d_t;
layout(set = 0, binding = 5) uniform sampler u_it2d_s;
#define S_T2D sampler2D(u_t2d_t, u_t2d_s)
#define S_UT2D usampler2D(u_ut2d_t, u_ut2d_s)
#define S_IT2D isampler2D(u_it2d_t, u_it2d_s)
#else
layout(set = 0, binding = 0) uniform sampler2D u_t2d;
layout(set = 0, binding = 2) uniform usampler2D u_ut2d;
layout(set = 0, binding = 4) uniform isampler2D u_it2d;
#define S_T2D u_t2d
#define S_UT2D u_ut2d
#define S_IT2D u_it2d
#endif
layout(location = 0) out vec4 out_samp;
layout(location = 1) out vec4 out_lod;
layout(location = 2) out uvec4 out_u;
layout(location = 3) out ivec4 out_i;
void main() {
    int ix = int(gl_FragCoord.x);
    int iy = int(gl_FragCoord.y);
    int tx = ix & 3;
    int ty = iy & 3;
    // Exact binary texel centers: 0.125, 0.375, 0.625, 0.875.
    vec2 uv = (vec2(float(tx), float(ty)) + vec2(0.5)) * 0.25;
    if (iy < 4) {
        out_samp = texture(S_T2D, uv);
        out_u = texelFetch(S_UT2D, ivec2(tx, ty), 0);
        out_i = texelFetch(S_IT2D, ivec2(tx, ty), 0);
    } else {
        out_samp = textureOffset(S_T2D, uv, ivec2(1, -1));
        ivec2 s0 = textureSize(S_T2D, 0);
        ivec2 s1 = textureSize(S_T2D, 1);
        out_u = uvec4(uint(s0.x), uint(s0.y), uint(s1.x), uint(s1.y));
        ivec2 su = textureSize(S_UT2D, 0);
        ivec2 si = textureSize(S_IT2D, 0);
        out_i = ivec4(su.x, su.y, si.x, si.y);
    }
    if (ix < 4) {
        out_lod = textureLod(S_T2D, uv, 0.0);
    } else {
        // Mip 1 is 2x2: sample exact mip-1 texel centers 0.25, 0.75.
        vec2 uv1 = (vec2(float(tx & 1), float(ty & 1)) + vec2(0.5)) * 0.5;
        out_lod = textureLod(S_T2D, uv1, 1.0);
    }
}
";
    let env = Environment {
        samplers: SamplerPolicy {
            fixed_samplers: vec![
                NamedBinding {
                    name: "u_t2d".to_owned(),
                    set: 0,
                    binding: 0,
                },
                NamedBinding {
                    name: "u_ut2d".to_owned(),
                    set: 0,
                    binding: 2,
                },
                NamedBinding {
                    name: "u_it2d".to_owned(),
                    set: 0,
                    binding: 4,
                },
            ],
            ..SamplerPolicy::default()
        },
        ..Environment::default()
    };

    let mut output_slots = BTreeMap::new();
    output_slots.insert(0, color_slots("tex2d_samp", w, h, true));
    output_slots.insert(1, color_slots("tex2d_lod", w, h, true));
    output_slots.insert(2, color_slots("tex2d_u", w, h, false));
    output_slots.insert(3, color_slots("tex2d_i", w, h, false));

    RenderExecProgram {
        name: "render_tex_2d_nearest_ops".to_owned(),
        category: Category::Render,
        vert_source: vert,
        frag_source: frag.to_owned(),
        env,
        glslang_defines: vec!["USE_SEPARATE_SAMPLERS=1".to_owned()],
        render: RenderSpec {
            width: w,
            height: h,
            bindings: vec![
                BindingSpec {
                    binding: 0,
                    kind: BindingKind::SampledTexture2D {
                        format: SampledTexFormat::Rgba32Float,
                        width: 4,
                        height: 4,
                        mip_levels: vec![
                            make_f32_tex_bytes(4, 4, 1, 0, 1.0),
                            make_f32_tex_bytes(2, 2, 1, 1, 50.0),
                        ],
                    },
                },
                BindingSpec {
                    binding: 1,
                    kind: BindingKind::SamplerNearest {
                        address_mode: wgpu::AddressMode::ClampToEdge,
                    },
                },
                BindingSpec {
                    binding: 2,
                    kind: BindingKind::SampledTexture2D {
                        format: SampledTexFormat::Rgba32Uint,
                        width: 4,
                        height: 4,
                        mip_levels: vec![make_u32_tex_bytes(4, 4)],
                    },
                },
                BindingSpec {
                    binding: 3,
                    kind: BindingKind::SamplerNearest {
                        address_mode: wgpu::AddressMode::ClampToEdge,
                    },
                },
                BindingSpec {
                    binding: 4,
                    kind: BindingKind::SampledTexture2D {
                        format: SampledTexFormat::Rgba32Sint,
                        width: 4,
                        height: 4,
                        mip_levels: vec![make_i32_tex_bytes(4, 4)],
                    },
                },
                BindingSpec {
                    binding: 5,
                    kind: BindingKind::SamplerNearest {
                        address_mode: wgpu::AddressMode::ClampToEdge,
                    },
                },
            ],
            color_attachments: vec![
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Float,
                    clear: [0.0; 4],
                },
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Float,
                    clear: [0.0; 4],
                },
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Uint,
                    clear: [0.0; 4],
                },
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Sint,
                    clear: [0.0; 4],
                },
            ],
            depth_attachment: None,
            draws: vec![DrawCall {
                vertices: 3,
                instances: 1,
                first_vertex: 0,
                first_instance: 0,
            }],
        },
        output_slots,
    }
}

// Nearest-filtered 2D array (`sampler2DArray`) and 3D (`sampler3D`) texture ops:
// `texture`, `textureLod`, `textureOffset`, `texelFetch`, and `textureSize` across layers,
// depth slices, and 2 mip levels.
fn gen_tex_array_3d_nearest() -> RenderExecProgram {
    let w = 8u32;
    let h = 8u32;
    let vert = fullscreen_tri_vs("0.5");
    let frag = "\
#version 450 core
#ifdef USE_SEPARATE_SAMPLERS
layout(set = 0, binding = 0) uniform texture2DArray u_tarr_t;
layout(set = 0, binding = 1) uniform sampler u_tarr_s;
layout(set = 0, binding = 2) uniform texture3D u_t3d_t;
layout(set = 0, binding = 3) uniform sampler u_t3d_s;
#define S_TARR sampler2DArray(u_tarr_t, u_tarr_s)
#define S_T3D sampler3D(u_t3d_t, u_t3d_s)
#else
layout(set = 0, binding = 0) uniform sampler2DArray u_tarr;
layout(set = 0, binding = 2) uniform sampler3D u_t3d;
#define S_TARR u_tarr
#define S_T3D u_t3d
#endif
layout(location = 0) out vec4 out_arr_samp;
layout(location = 1) out vec4 out_arr_off_fetch;
layout(location = 2) out vec4 out_3d;
layout(location = 3) out uvec4 out_sizes;
void main() {
    int ix = int(gl_FragCoord.x);
    int iy = int(gl_FragCoord.y);
    int tx = ix & 3;
    int ty = iy & 3;
    int layer = (ix + iy) % 3;
    int slice = (ix * 2 + iy) & 3;
    vec2 uv = (vec2(float(tx), float(ty)) + vec2(0.5)) * 0.25;
    vec2 uv1 = (vec2(float(tx & 1), float(ty & 1)) + vec2(0.5)) * 0.5;
    float wz = (float(slice) + 0.5) * 0.25;
    float wz1 = (float(slice & 1) + 0.5) * 0.5;

    if (iy < 4) {
        out_arr_samp = texture(S_TARR, vec3(uv, float(layer)));
        out_arr_off_fetch = textureOffset(S_TARR, vec3(uv, float(layer)), ivec2(-1, 1));
        out_3d = texture(S_T3D, vec3(uv, wz));
        ivec3 sa0 = textureSize(S_TARR, 0);
        ivec3 s30 = textureSize(S_T3D, 0);
        out_sizes = uvec4(uint(sa0.x), uint(sa0.y), uint(sa0.z), uint(s30.z));
    } else {
        out_arr_samp = textureLod(S_TARR, vec3(uv1, float(layer)), 1.0);
        out_arr_off_fetch = texelFetch(S_TARR, ivec3(tx, ty, layer), 0);
        if (ix < 4) {
            out_3d = textureLod(S_T3D, vec3(uv1, wz1), 1.0);
        } else if (iy < 6) {
            out_3d = textureOffset(S_T3D, vec3(uv, wz), ivec3(1, 0, -1));
        } else {
            out_3d = texelFetch(S_T3D, ivec3(tx, ty, slice), 0);
        }
        ivec3 sa1 = textureSize(S_TARR, 1);
        ivec3 s31 = textureSize(S_T3D, 1);
        out_sizes = uvec4(uint(sa1.x), uint(sa1.z), uint(s31.x), uint(s31.z));
    }
}
";
    let env = Environment {
        samplers: SamplerPolicy {
            fixed_samplers: vec![
                NamedBinding {
                    name: "u_tarr".to_owned(),
                    set: 0,
                    binding: 0,
                },
                NamedBinding {
                    name: "u_t3d".to_owned(),
                    set: 0,
                    binding: 2,
                },
            ],
            ..SamplerPolicy::default()
        },
        ..Environment::default()
    };

    let mut output_slots = BTreeMap::new();
    output_slots.insert(0, color_slots("tarr_samp", w, h, true));
    output_slots.insert(1, color_slots("tarr_of", w, h, true));
    output_slots.insert(2, color_slots("t3d", w, h, true));
    output_slots.insert(3, color_slots("tsizes", w, h, false));

    RenderExecProgram {
        name: "render_tex_array_3d_nearest".to_owned(),
        category: Category::Render,
        vert_source: vert,
        frag_source: frag.to_owned(),
        env,
        glslang_defines: vec!["USE_SEPARATE_SAMPLERS=1".to_owned()],
        render: RenderSpec {
            width: w,
            height: h,
            bindings: vec![
                BindingSpec {
                    binding: 0,
                    kind: BindingKind::SampledTexture2DArray {
                        format: SampledTexFormat::Rgba32Float,
                        width: 4,
                        height: 4,
                        layers: 3,
                        mip_levels: vec![
                            make_f32_tex_bytes(4, 4, 3, 0, 2.0),
                            make_f32_tex_bytes(2, 2, 3, 1, 70.0),
                        ],
                    },
                },
                BindingSpec {
                    binding: 1,
                    kind: BindingKind::SamplerNearest {
                        address_mode: wgpu::AddressMode::ClampToEdge,
                    },
                },
                BindingSpec {
                    binding: 2,
                    kind: BindingKind::SampledTexture3D {
                        format: SampledTexFormat::Rgba32Float,
                        width: 4,
                        height: 4,
                        depth: 4,
                        mip_levels: vec![
                            make_f32_tex_bytes(4, 4, 4, 0, 3.0),
                            make_f32_tex_bytes(2, 2, 2, 1, 90.0),
                        ],
                    },
                },
                BindingSpec {
                    binding: 3,
                    kind: BindingKind::SamplerNearest {
                        address_mode: wgpu::AddressMode::ClampToEdge,
                    },
                },
            ],
            color_attachments: vec![
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Float,
                    clear: [0.0; 4],
                },
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Float,
                    clear: [0.0; 4],
                },
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Float,
                    clear: [0.0; 4],
                },
                ColorAttachmentSpec {
                    format: ColorAttachmentFormat::Rgba32Uint,
                    clear: [0.0; 4],
                },
            ],
            depth_attachment: None,
            draws: vec![DrawCall {
                vertices: 3,
                instances: 1,
                first_vertex: 0,
                first_instance: 0,
            }],
        },
        output_slots,
    }
}
