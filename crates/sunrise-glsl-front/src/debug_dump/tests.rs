use std::collections::BTreeMap;

use crate::arena::Idx;
use crate::ast::{ParamDir, UnaryOp};
use crate::diag::{DiagCode, DiagNote, Diagnostic, DiagnosticBag, Severity};
use crate::env::{
    CompatMatrixMode, Environment, LooseUniformPackConfig, ProgramInput, StageSource, ValueTy,
    VertexInputSpec,
};
use crate::hir::{
    BarrierMask, CallTarget, Coercion, HirExpr, HirExprId, HirExprKind, HirStmt, HirStmtId,
    HirStmtKind, ImageAtomicOp, ImageAtomicOperands, ImageCoordCapture, ImageQueryKind, SampleLod,
    TypedStage,
};
use crate::limits::Limits;
use crate::pp::{
    DialectPolicy, IncludeError, IncludeRequest, IncludeResolver, MacroDefine, NoIncludes,
    PreprocessInput, ResolvedInclude,
};
use crate::result::{
    CommentDirectiveEntry, ConstDirectiveEntry, ProgramReflection, StageModule, UsedResources,
};
use crate::sema;
use crate::span::{Origin, Span};
use crate::stage::{Profile, StageKind};
use crate::sym::{ConstValue, Symbol, SymbolKind};
use crate::test_util::{
    add_expr, add_fn, add_global, add_main, add_stmt, add_symbol, empty_stage_with_version,
};
use crate::types::{
    ArraySize, ImageDim, ImageFormat, SampledKind, ScalarTy, StorageAccess, Type, VecSize,
};
use crate::{lex, parse};

use super::*;

struct MapIncludes(BTreeMap<String, String>);

impl IncludeResolver for MapIncludes {
    fn resolve(&self, req: IncludeRequest<'_>) -> Result<Option<ResolvedInclude>, IncludeError> {
        let Some(src) = self.0.get(req.path) else {
            return Ok(None);
        };
        req.check_source_size(src.len())?;
        req.check_metadata_size(req.path.len())?;
        Ok(Some(ResolvedInclude {
            file: req.path.to_owned(),
            dir: String::new(),
            source: src.clone(),
        }))
    }
}

fn check_single_stage(stage: StageKind, file: &str, source: &str) -> TypedStage {
    let env = Environment::default();
    let limits = Limits::default();
    let pp_in = PreprocessInput {
        stage,
        file,
        dir: "",
        source,
        defines: &env.defines,
        dialect: &env.dialect,
        limits: &limits,
    };
    let preprocessed =
        crate::preprocess_stage(&pp_in, &NoIncludes).expect("preprocess should succeed");
    let mut diags = DiagnosticBag::new(limits.max_diagnostics);
    let tokens = lex::lexer::lex_stage(&preprocessed, &env.dialect, &limits, &mut diags);
    assert!(
        !diags.has_errors(),
        "lex errors on {file}:\n{source}\n{:?}",
        diags.as_slice()
    );
    let unit = parse::parse_preprocessed(&preprocessed, &tokens, &env.dialect, &limits, &mut diags);
    assert!(
        !diags.has_errors(),
        "parse errors on {file}:\n{source}\n{:?}",
        diags.as_slice()
    );
    let linked =
        sema::program::check_and_link_program(&[(preprocessed, unit)], &env, &limits, &mut diags);
    assert!(
        !diags.has_errors(),
        "sema errors on {file}:\n{source}\n{:?}",
        diags.as_slice()
    );
    linked
        .program
        .stages
        .into_values()
        .next()
        .expect("missing typed stage")
}

fn assert_round_trip(stage: StageKind, file: &str, source: &str) -> String {
    let no_loc = PrintOptions {
        include_source_locations: false,
        ..PrintOptions::default()
    };

    let typed1 = check_single_stage(stage, file, source);
    let dump1_full = format_typed_stage(&typed1);
    let dump1_struct = format_typed_stage_with_options(&typed1, &no_loc);

    let typed2 = check_single_stage(stage, file, &dump1_full);
    let dump2_full = format_typed_stage(&typed2);
    let dump2_struct = format_typed_stage_with_options(&typed2, &no_loc);

    assert_eq!(
        dump1_struct, dump2_struct,
        "structural HIR dump changed after round-trip for {file}.\n--- dump1 ---\n{dump1_struct}\n--- dump2 ---\n{dump2_struct}"
    );

    let typed3 = check_single_stage(stage, file, &dump2_full);
    let dump3_full = format_typed_stage(&typed3);
    assert_eq!(
        dump2_full, dump3_full,
        "full HIR dump with locations did not reach a fixed point for {file}"
    );

    dump1_full
}

fn run_pipeline_with_dumps(input: &ProgramInput<'_>, sink: &mut dyn DumpSink) -> CompiledProgram {
    crate::compile_program_with_dump(input, sink).expect("compile_program_with_dump failed")
}

#[test]
fn preprocessed_dump_includes_source_and_line_table_with_includes_and_macros() {
    let mut includes = BTreeMap::new();
    includes.insert(
        "common.glsl".to_owned(),
        "#define SCALE(x) ((x) * 2.0)\nfloat helper(float v) {\n    return SCALE(v);\n}\n"
            .to_owned(),
    );
    let resolver = MapIncludes(includes);
    let dialect = DialectPolicy {
        preserve_block_comments: true,
        ..DialectPolicy::default()
    };
    let limits = Limits::default();
    let src = "\
#version 330 core
#extension GL_ARB_shading_language_420pack : enable
#pragma optimize(on)
/* DRAWBUFFERS:01 */
#include \"common.glsl\"
void main() {
    float a = helper(1.0);
}
";
    let defines = [MacroDefine::value("EXTRA", "1")];
    let pp_in = PreprocessInput {
        stage: StageKind::Fragment,
        file: "main.fsh",
        dir: "",
        source: src,
        defines: &defines,
        dialect: &dialect,
        limits: &limits,
    };
    let pp = crate::preprocess_stage(&pp_in, &resolver).expect("preprocess failed");
    let mut sink = MemoryDumpSink::new();
    dump_preprocessed_stage(&mut sink, &pp);

    let text = sink
        .get("00-preprocessed.frag.glsl")
        .expect("missing preprocessed source");
    assert_eq!(text, pp.text);

    let table = sink
        .get("00-preprocessed.frag.lines.txt")
        .expect("missing line table");
    assert!(table.contains("stage: frag"));
    assert!(table.contains("version: 330 core"));
    assert!(table.contains("GL_ARB_shading_language_420pack : enable"));
    assert!(table.contains("optimize(on)"));
    assert!(table.contains("DRAWBUFFERS:01"));
    assert!(table.contains("main.fsh"));
    assert!(table.contains("common.glsl"));
    assert!(table.contains("[macro]"), "expected macro tag in:\n{table}");
}

#[test]
fn round_trip_coercions_overloads_exprs_and_control_flow() {
    let src = "\
#version 450 core
struct Material {
    vec3 albedo;
    float rough;
};
layout(std140, set = 0, binding = 0) uniform Frame {
    mat4 viewProj;
    vec4 tint;
} u_frame;
layout(std140, set = 0, binding = 1) uniform Globals {
    float time;
};
layout(location = 0) in vec2 v_uv;
layout(location = 1) flat in int v_id;
layout(location = 0) out vec4 o_color;
const float PI = 3.1415925;
float g_scale = 2.0;

float blend(float a, float b);
vec3 blend(vec3 a, vec3 b) {
    return mix(a, b, 0.5);
}
float blend(float a, float b) {
    return a + b;
}
void bump(inout int x, out float y) {
    x += 1;
    y = x;
}

void main() {
    int i = v_id;
    uint u = 3u;
    float f = i + 1;
    float g = u;
    vec3 c = vec3(v_uv, 1.0) + 0.25;
    bvec3 cmp = greaterThanEqual(ivec3(i), uvec3(u));
    Material m = Material(c, g);
    float s = blend(f, i);
    vec3 v = blend(m.albedo, u_frame.tint.xyz);
    int k = 0;
    float out_v = 0.0;
    bump(k, out_v);
    int pre = ++k;
    int post = k--;
    int bits = (~pre & 7) | (post ^ 1);
    bool cond = (bits > 0 && !cmp.x) || cmp.y;
    float picked = cond ? s : out_v;
    float seq = (picked += 1.0, picked * g_scale);
    float arr[2][2];
    arr[0][1] = seq + time + PI;

    if (i < 0) {
        discard;
    } else if (i == 1) {
        arr[0][0] = -arr[0][1];
    } else {
        {
            float inner = arr[0][1];
            arr[0][0] = inner;
        }
    }

    switch (i) {
        case 0:
            s += 1.0;
        case 1:
            s += 2.0;
            break;
        default:
            s += 3.0;
            break;
    }

    int w = 0;
    while (w < 2) {
        w++;
    }
    do {
        w--;
    } while (w > 0);
    for (int j = 0; j < 3; j++) {
        if (j == 1) {
            continue;
        }
        s += j;
    }

    o_color = vec4(v * (s + arr[0][0]), 1.0);
}
";
    let dump = assert_round_trip(StageKind::Fragment, "full.fsh", src);
    assert!(
        dump.contains("float(i + 1)"),
        "missing explicit int->float coercion:\n{dump}"
    );
    assert!(
        dump.contains("float(u)"),
        "missing explicit uint->float coercion:\n{dump}"
    );
    assert!(
        dump.contains("vec3(0.25)"),
        "missing explicit scalar splat:\n{dump}"
    );
    assert!(
        dump.contains("greaterThanEqual/* (uvec3, uvec3) -> bvec3 */(uvec3("),
        "missing resolved overload & ivec->uvec coercion:\n{dump}"
    );
    assert!(
        dump.contains("blend/* (float, float) -> float */("),
        "missing resolved user overload signature:\n{dump}"
    );
    assert!(
        dump.contains("bump/* (inout int, out float) -> void */("),
        "missing inout/out signature:\n{dump}"
    );
    assert!(
        dump.contains("// full.fsh:"),
        "missing file:line annotation:\n{dump}"
    );
    assert!(
        dump.contains("/* fallthrough */"),
        "missing switch fallthrough marker:\n{dump}"
    );
    assert!(
        dump.contains("offset = "),
        "missing block field offset comment:\n{dump}"
    );
}

#[test]
fn round_trip_compute_storage_image_ssbo_shared_and_barriers() {
    let src = "\
#version 450 core
layout(local_size_x = 4, local_size_y = 2, local_size_z = 1) in;
layout(std430, set = 0, binding = 0) buffer DataBuf {
    uint count;
    vec4 items[];
} buf;
layout(std430, set = 0, binding = 1) readonly buffer ExtraBuf {
    float factor;
};
layout(binding = 2, rgba8) uniform image2D img;
shared float tile[4];

void main() {
    uint idx = gl_LocalInvocationIndex;
    tile[idx] = factor;
    barrier();
    memoryBarrierShared();
    memoryBarrierBuffer();
    memoryBarrierImage();
    memoryBarrier();
    int len = buf.items.length();
    ivec2 sz = imageSize(img);
    if (int(idx) < len && sz.x > 0) {
        vec4 cur = imageLoad(img, ivec2(gl_GlobalInvocationID.xy));
        buf.items[idx] = cur * tile[idx];
        imageStore(img, ivec2(gl_GlobalInvocationID.xy), buf.items[idx]);
    }
}
";
    let dump = assert_round_trip(StageKind::Compute, "comp.csh", src);
    assert!(dump.contains("layout(local_size_x = 4, local_size_y = 2, local_size_z = 1) in;"));
    assert!(dump.contains("shared float tile[4];"));
    assert!(dump.contains("buf.items.length()"));
    assert!(dump.contains("imageSize(img)"));
    assert!(dump.contains("imageLoad(img,"));
    assert!(dump.contains("barrier();"));
    assert!(dump.contains("memoryBarrierShared();"));
    assert!(dump.contains("memoryBarrierBuffer();"));
    assert!(dump.contains("memoryBarrierImage();"));
    assert!(dump.contains("memoryBarrier();"));
    assert!(dump.contains("imageStore("));
    assert!(dump.contains("// builtin: uvec3 gl_GlobalInvocationID;"));
}

#[test]
fn round_trip_geometry_and_interface_blocks() {
    let src = "\
#version 450 core
layout(triangles) in;
layout(triangle_strip, max_vertices = 3) out;
in VsOut {
    vec2 uv;
} vs_in[];
out GsOut {
    vec2 uv;
};
void main() {
    for (int i = 0; i < 3; i++) {
        gl_Position = gl_in[i].gl_Position;
        uv = vs_in[i].uv;
        EmitVertex();
    }
    EndPrimitive();
}
";
    let dump = assert_round_trip(StageKind::Geometry, "geom.gsh", src);
    assert!(dump.contains("layout(triangles) in;"));
    assert!(dump.contains("layout(triangle_strip, max_vertices = 3) out;"));
    assert!(dump.contains("EmitVertex();"));
    assert!(dump.contains("EndPrimitive();"));
}

#[test]
fn lowered_and_synthetic_hir_nodes_print_cleanly() {
    let mut stage = empty_stage_with_version(StageKind::Fragment, 450, Profile::Core);
    let f32_ty = stage.types.scalar(ScalarTy::F32);
    let i32_ty = stage.types.scalar(ScalarTy::I32);
    let u32_ty = stage.types.scalar(ScalarTy::U32);
    let vec2_ty = stage.types.vec(ScalarTy::F32, VecSize::Two);
    let vec3_ty = stage.types.vec(ScalarTy::F32, VecSize::Three);
    let vec4_ty = stage.types.vec(ScalarTy::F32, VecSize::Four);
    let ivec2_ty = stage.types.vec(ScalarTy::I32, VecSize::Two);
    let tex_ty = stage.types.intern(Type::Texture {
        dim: ImageDim::D2,
        arrayed: true,
        multisampled: false,
        depth: true,
        kind: SampledKind::Float,
    });
    let smp_ty = stage.types.intern(Type::SamplerObject { comparison: true });
    let atomic_ty = stage.types.intern(Type::Atomic(ScalarTy::U32));
    let atomic_arr = stage.types.intern(Type::Array {
        elem: atomic_ty,
        size: ArraySize::Constant(4),
        stride: Some(4),
    });

    let tex_sym = add_global(&mut stage, "hz_tex", tex_ty, SymbolKind::TextureHandle);
    let smp_sym = add_global(&mut stage, "hz_s_tex", smp_ty, SymbolKind::SamplerHandle);
    let sh_sym = add_global(
        &mut stage,
        "hz_atomics",
        atomic_arr,
        SymbolKind::WorkgroupShared,
    );
    let loc_sym = add_symbol(&mut stage, "hz_tmp", vec4_ty, SymbolKind::Local);

    let tex_ref = stage.exprs.alloc(HirExpr {
        kind: HirExprKind::Symbol(tex_sym),
        ty: tex_ty,
        span: Span::SYNTHETIC,
    });
    let smp_ref = stage.exprs.alloc(HirExpr {
        kind: HirExprKind::Symbol(smp_sym),
        ty: smp_ty,
        span: Span::SYNTHETIC,
    });
    let coord = stage.exprs.alloc(HirExpr {
        kind: HirExprKind::ZeroValue,
        ty: vec2_ty,
        span: Span::SYNTHETIC,
    });
    let icoord = stage.exprs.alloc(HirExpr {
        kind: HirExprKind::ZeroValue,
        ty: ivec2_ty,
        span: Span::SYNTHETIC,
    });
    let zero_i = stage.exprs.alloc(HirExpr {
        kind: HirExprKind::Const(ConstValue::I32(0)),
        ty: i32_ty,
        span: Span::SYNTHETIC,
    });
    let zero_f = stage.exprs.alloc(HirExpr {
        kind: HirExprKind::Const(ConstValue::F32(0.0)),
        ty: f32_ty,
        span: Span::SYNTHETIC,
    });
    let sample_e = stage.exprs.alloc(HirExpr {
        kind: HirExprKind::SampleImage {
            texture: tex_ref,
            sampler: smp_ref,
            coord,
            array_index: Some(zero_i),
            offset: Some(icoord),
            lod: SampleLod::Gradient {
                ddx: coord,
                ddy: coord,
            },
            depth_ref: Some(zero_f),
            gather_component: Some(1),
            clamp_to_edge: true,
        },
        ty: vec4_ty,
        span: Span::SYNTHETIC,
    });
    let load_e = stage.exprs.alloc(HirExpr {
        kind: HirExprKind::LoadImage {
            image: tex_ref,
            coord: icoord,
            array_index: Some(zero_i),
            sample: None,
            level: Some(zero_i),
            coord_capture: None,
        },
        ty: vec4_ty,
        span: Span::SYNTHETIC,
    });
    let query_e = stage.exprs.alloc(HirExpr {
        kind: HirExprKind::ImageQuery {
            image: tex_ref,
            query: ImageQueryKind::NumLevels,
        },
        ty: i32_ty,
        span: Span::SYNTHETIC,
    });
    let widen_src = stage.exprs.alloc(HirExpr {
        kind: HirExprKind::ZeroValue,
        ty: vec3_ty,
        span: Span::SYNTHETIC,
    });
    let widen_e = stage.exprs.alloc(HirExpr {
        kind: HirExprKind::Coerce {
            expr: widen_src,
            kind: Coercion::WidenToVec4,
        },
        ty: vec4_ty,
        span: Span::SYNTHETIC,
    });
    let params: Vec<_> = ["a", "b", "c"]
        .into_iter()
        .map(|name| {
            let dir = ParamDir::In;
            (
                add_symbol(&mut stage, name, vec4_ty, SymbolKind::Param { dir }),
                dir,
            )
        })
        .collect();
    let first_param = add_expr(&mut stage, HirExprKind::Symbol(params[0].0), vec4_ty);
    let return_stmt = add_stmt(&mut stage, HirStmtKind::Return(Some(first_param)));
    let helper_fn = add_fn(
        &mut stage,
        "hz_synth_helper",
        params,
        vec4_ty,
        vec![return_stmt],
        true,
    );
    let helper_call = add_expr(
        &mut stage,
        HirExprKind::Call {
            target: CallTarget::User(helper_fn),
            args: vec![sample_e, load_e, widen_e],
        },
        vec4_ty,
    );
    let ctor_call = stage.exprs.alloc(HirExpr {
        kind: HirExprKind::Call {
            target: CallTarget::TypeCtor(u32_ty),
            args: vec![query_e],
        },
        ty: u32_ty,
        span: Span::SYNTHETIC,
    });

    let s1 = stage.stmts.alloc(HirStmt {
        kind: HirStmtKind::LocalDecl {
            symbol: loc_sym,
            init: Some(helper_call),
        },
        span: Span::SYNTHETIC,
    });
    let s2 = stage.stmts.alloc(HirStmt {
        kind: HirStmtKind::Expr(ctor_call),
        span: Span::SYNTHETIC,
    });
    let s3 = stage.stmts.alloc(HirStmt {
        kind: HirStmtKind::Barrier(BarrierMask {
            execution_workgroup: true,
            memory_workgroup: false,
            memory_storage: true,
            memory_texture: false,
            execution_subgroup: true,
        }),
        span: Span::SYNTHETIC,
    });
    let s4 = stage.stmts.alloc(HirStmt {
        kind: HirStmtKind::ImageStore {
            image: tex_ref,
            coord: icoord,
            array_index: Some(zero_i),
            value: widen_e,
        },
        span: Span::SYNTHETIC,
    });
    let _sh_keep = sh_sym;
    add_main(&mut stage, vec![s1, s2, s3, s4], true);

    let out = format_typed_stage(&stage);
    assert!(out.contains("/* synthetic */ uniform texture2DArray /* depth */ hz_tex;"));
    assert!(out.contains("/* synthetic */ uniform samplerShadow hz_s_tex;"));
    assert!(out.contains("/* synthetic */ shared atomic<uint> hz_atomics[4];"));
    assert!(out.contains("/* synthetic helper */ vec4 hz_synth_helper(vec4 a, vec4 b, vec4 c)"));
    assert!(out.contains("__sample_image("));
    assert!(out.contains("clamp_to_edge"));
    assert!(out.contains("__load_image(hz_tex, ivec2(0), array_index=0, level=0)"));
    assert!(out.contains("__image_num_levels("));
    assert!(out.contains("/* widen_to_vec4 */ vec4("));
    assert!(out.contains("hz_synth_helper/* (vec4, vec4, vec4) -> vec4 */(__sample_image("));
    assert!(out.contains("__barrier(exec_wg, mem_storage, exec_subgroup);"));
    assert!(out.contains("__image_store("));
    assert!(out.contains("// <synthetic>"));
}

#[test]
fn image_operations_print_the_logical_coordinate_capture() {
    let mut stage = empty_stage_with_version(StageKind::Compute, 450, Profile::Core);
    let i32_ty = stage.types.scalar(ScalarTy::I32);
    let ivec2_ty = stage.types.vec(ScalarTy::I32, VecSize::Two);
    let ivec3_ty = stage.types.vec(ScalarTy::I32, VecSize::Three);
    let ivec4_ty = stage.types.vec(ScalarTy::I32, VecSize::Four);
    let image_ty = stage.types.intern(Type::Image {
        dim: ImageDim::D2,
        arrayed: true,
        multisampled: true,
        kind: SampledKind::Sint,
        format: ImageFormat::R32i,
        access: StorageAccess::ATOMIC,
    });
    let image = add_global(&mut stage, "pixels", image_ty, SymbolKind::StorageImage);
    let image = add_expr(&mut stage, HirExprKind::Symbol(image), image_ty);
    let zero = add_expr(&mut stage, HirExprKind::ZeroValue, ivec3_ty);
    let ret = add_stmt(&mut stage, HirStmtKind::Return(Some(zero)));
    let coord_fn = add_fn(&mut stage, "coord", vec![], ivec3_ty, vec![ret], true);
    let coord = add_expr(
        &mut stage,
        HirExprKind::Call {
            target: CallTarget::User(coord_fn),
            args: Vec::new(),
        },
        ivec3_ty,
    );
    let symbol = add_symbol(&mut stage, "internal_capture", ivec3_ty, SymbolKind::Local);
    let capture = Some(ImageCoordCapture {
        symbol,
        value: coord,
    });
    let base = add_expr(&mut stage, HirExprKind::Symbol(symbol), ivec3_ty);
    let position = add_expr(
        &mut stage,
        HirExprKind::Swizzle {
            base,
            indices: [0, 1, 0, 0],
            len: 2,
        },
        ivec2_ty,
    );
    let layer = add_expr(
        &mut stage,
        HirExprKind::Swizzle {
            base,
            indices: [2, 0, 0, 0],
            len: 1,
        },
        i32_ty,
    );
    let [sample, compare, value] =
        [1, 2, 3].map(|v| add_expr(&mut stage, HirExprKind::Const(ConstValue::I32(v)), i32_ty));
    let atomic = add_expr(
        &mut stage,
        HirExprKind::ImageAtomic {
            op: ImageAtomicOp::CompSwap { compare },
            operands: ImageAtomicOperands {
                image,
                position,
                array_index: Some(layer),
                sample: Some(sample),
                coord_capture: capture,
            },
            value,
        },
        i32_ty,
    );
    let load = add_expr(
        &mut stage,
        HirExprKind::LoadImage {
            image,
            coord: position,
            array_index: Some(layer),
            sample: Some(sample),
            level: None,
            coord_capture: capture,
        },
        ivec4_ty,
    );
    let atomic_stmt = add_stmt(&mut stage, HirStmtKind::Expr(atomic));
    let load_stmt = add_stmt(&mut stage, HirStmtKind::Expr(load));
    add_main(&mut stage, vec![atomic_stmt, load_stmt], true);

    let options = PrintOptions {
        include_overload_signatures: false,
        ..PrintOptions::default()
    };
    let out = format_typed_stage_with_options(&stage, &options);
    assert!(out.contains("imageAtomicCompSwap(pixels, coord(), 1, 2, 3);"));
    assert!(out.contains("__load_image(pixels, coord(), sample=1);"));
    assert!(!out.contains("internal_capture"));
    assert!(
        format_typed_stage(&stage)
            .contains("imageAtomicCompSwap/* (iimage2DMSArray, ivec3, int, int, int) -> int */(")
    );
}

#[test]
fn round_trip_three_operand_min_max_and_median() {
    let source = "\
#version 450 core
layout(location = 0) in vec3 inputs;
layout(location = 0) out vec3 result;
void main() {
    result = vec3(min3(inputs.x, inputs.y, inputs.z),
                  max3(inputs.x, inputs.y, inputs.z),
                  mid3(inputs.x, inputs.y, inputs.z));
}
";
    let dump = assert_round_trip(StageKind::Fragment, "minmax.fsh", source);
    for name in ["min3", "max3", "mid3"] {
        assert!(dump.contains(&format!("{name}/* (float, float, float) -> float */(")));
    }
}

#[test]
fn full_pipeline_dump_is_deterministic_and_diff_stable() {
    let vert = "\
#version 120
varying vec2 v_uv;
vec4 untouched_helper(vec4 p) {
    return p * 0.5;
}
void main() {
    v_uv = gl_Vertex.xy;
    gl_Position = untouched_helper(ftransform());
}
";
    let frag = "\
#version 120
uniform sampler2D tex;
uniform float brightness = 1.25;
varying vec2 v_uv;
void main() {
    mat2 m = mat2(1.0, 0.0, 0.0, 2.0);
    mat2 inv_m = inverse(m);
    vec2 uv = inv_m * v_uv;
    gl_FragData[0] = texture2D(tex, uv) * brightness;
}
";
    let mut env = Environment::default();
    env.vertex.compat_matrices = CompatMatrixMode::Gbuffers;
    env.vertex.inputs.push(VertexInputSpec {
        name: "in_pos".to_owned(),
        location: 0,
        ty: ValueTy::Vec(ScalarTy::F32, VecSize::Four),
    });
    env.vertex.setup_statements = "gl_Vertex = in_pos;".to_owned();
    env.uniforms.pack_loose_into = Some(LooseUniformPackConfig {
        block_name: "Globals".to_owned(),
        set: 0,
        binding: 0,
        prefix_fields: Vec::new(),
        required_fields: vec![
            (
                "gbufferModelView".to_owned(),
                ValueTy::Mat(ScalarTy::F32, VecSize::Four, VecSize::Four),
            ),
            (
                "gbufferProjection".to_owned(),
                ValueTy::Mat(ScalarTy::F32, VecSize::Four, VecSize::Four),
            ),
        ],
        bool_as_i32: true,
    });
    env.samplers.dynamic_set = 0;
    env.samplers.dynamic_first_binding = 1;
    env.fragment.max_frag_data = 8;

    let limits = Limits::default();
    let stages = [
        StageSource {
            stage: StageKind::Vertex,
            file: "scene.vsh",
            dir: "",
            source: vert,
        },
        StageSource {
            stage: StageKind::Fragment,
            file: "scene.fsh",
            dir: "",
            source: frag,
        },
    ];
    let input = ProgramInput {
        stages: &stages,
        env: &env,
        includes: &NoIncludes,
        limits: &limits,
        allow_extra_resource: None,
    };

    let mut sink_a = MemoryDumpSink::new();
    let mut sink_b = MemoryDumpSink::new();
    run_pipeline_with_dumps(&input, &mut sink_a);
    run_pipeline_with_dumps(&input, &mut sink_b);

    assert_eq!(
        sink_a, sink_b,
        "debug dumps must be byte-for-byte deterministic"
    );

    assert!(sink_a.get("00-preprocessed.vert.glsl").is_some());
    assert!(sink_a.get("00-preprocessed.frag.lines.txt").is_some());
    assert!(sink_a.get("01-after-sema.frag.hir.glsl").is_some());
    assert!(sink_a.get("02-after-builtins.frag.hir.glsl").is_some());
    assert!(
        sink_a
            .get("04-after-uniforms-buffers.frag.hir.glsl")
            .is_some()
    );
    assert!(
        sink_a
            .get("05-after-combined-samplers.frag.hir.glsl")
            .is_some()
    );
    assert!(sink_a.get("09-after-stage-wrapper.frag.hir.glsl").is_some());
    assert!(sink_a.get("10-emitted.vert.wgsl").is_some());
    assert!(sink_a.get("10-emitted.frag.wgsl").is_some());
    assert!(sink_a.get("10-emitted.reflection.txt").is_some());
    assert!(sink_a.get("10-emitted.diagnostics.txt").is_some());

    // Pass-to-pass stability: untouched_helper in vertex does not change between sema and combined_samplers.
    let vs_sema = sink_a.get("01-after-sema.vert.hir.glsl").unwrap();
    let vs_samplers = sink_a
        .get("05-after-combined-samplers.vert.hir.glsl")
        .unwrap();
    let extract_helper = |s: &str| -> String {
        let start = s.find("vec4 untouched_helper").expect("helper missing");
        let end = s[start..].find("\n}\n").expect("helper end missing") + start + 3;
        s[start..end].to_owned()
    };
    assert_eq!(extract_helper(vs_sema), extract_helper(vs_samplers));

    // Builtins lowering introduces a synthetic inverse helper in fragment.
    let fs_builtins = sink_a.get("02-after-builtins.frag.hir.glsl").unwrap();
    assert!(
        fs_builtins.contains("/* synthetic helper */"),
        "expected synthetic inverse helper after builtins pass:\n{fs_builtins}"
    );

    // Combined samplers lowering splits tex into texture + sampler + __sample_image.
    let fs_samplers = sink_a
        .get("05-after-combined-samplers.frag.hir.glsl")
        .unwrap();
    assert!(
        fs_samplers.contains("__sample_image("),
        "expected __sample_image after combined_samplers:\n{fs_samplers}"
    );

    // Stage wrapper dump includes the Entry Interface summary.
    let fs_wrap = sink_a.get("09-after-stage-wrapper.frag.hir.glsl").unwrap();
    assert!(fs_wrap.contains("// === Entry Interface:"));

    // Reflection dump includes Globals UBO with non-zero initial_values for brightness = 1.25.
    let refl = sink_a.get("10-emitted.reflection.txt").unwrap();
    assert!(refl.contains("Globals"));
    assert!(refl.contains("brightness"));
    assert!(refl.contains("initial_values: 0x"));
    assert!(refl.contains("[samplers]"));
}

#[test]
fn naga_dump_falls_back_to_structural_ir_when_wgsl_rejects_module() {
    let mut module = naga::Module::default();
    let f32_ty = module.types.insert(
        naga::Type {
            name: None,
            inner: naga::TypeInner::Scalar(naga::Scalar::F32),
        },
        naga::Span::UNDEFINED,
    );
    let bool_ty = module.types.insert(
        naga::Type {
            name: None,
            inner: naga::TypeInner::Scalar(naga::Scalar::BOOL),
        },
        naga::Span::UNDEFINED,
    );
    let mut func = naga::Function {
        name: Some("main".to_owned()),
        ..naga::Function::default()
    };
    let local = func.local_variables.append(
        naga::LocalVariable {
            name: Some("flag".to_owned()),
            ty: bool_ty,
            init: None,
        },
        naga::Span::UNDEFINED,
    );
    let ptr = func.expressions.append(
        naga::Expression::LocalVariable(local),
        naga::Span::UNDEFINED,
    );
    let z = func
        .expressions
        .append(naga::Expression::ZeroValue(f32_ty), naga::Span::UNDEFINED);
    let is_nan = func.expressions.append(
        naga::Expression::Relational {
            fun: naga::RelationalFunction::IsNan,
            argument: z,
        },
        naga::Span::UNDEFINED,
    );
    func.body.push(
        naga::Statement::Emit(naga::Range::new_from_bounds(is_nan, is_nan)),
        naga::Span::UNDEFINED,
    );
    func.body.push(
        naga::Statement::Store {
            pointer: ptr,
            value: is_nan,
        },
        naga::Span::UNDEFINED,
    );
    module.entry_points.push(naga::EntryPoint {
        name: "main".to_owned(),
        stage: naga::ShaderStage::Compute,
        early_depth_test: None,
        workgroup_size: [1, 1, 1],
        workgroup_size_overrides: None,
        function: func,
        mesh_info: None,
        task_payload: None,
        incoming_ray_payload: None,
    });

    let mut validator = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    );
    let info = validator.validate(&module).expect("module must validate");
    let stage_mod = StageModule {
        stage: StageKind::Compute,
        module,
        info,
        entry_point: "main".to_owned(),
    };

    let (kind, text) = format_naga_module(&stage_mod);
    assert_eq!(kind, DumpArtifactKind::NagaIr);
    assert!(text.contains("// WGSL writer rejected module"));
    assert!(text.contains("[entry_points]"));
    assert!(text.contains("IsNan"));

    let compiled = CompiledProgram {
        stages: BTreeMap::from([(StageKind::Compute, stage_mod)]),
        reflection: ProgramReflection::default(),
        used: UsedResources::default(),
        const_directives: vec![ConstDirectiveEntry {
            stage: StageKind::Compute,
            name: "shadowMapResolution".to_owned(),
            value: ConstValue::I32(2048),
            file: "test.csh".to_owned(),
            line: 2,
            column: 1,
        }],
        comment_directives: vec![CommentDirectiveEntry {
            stage: StageKind::Compute,
            text: " RENDERTARGETS:0 ".to_owned(),
            file: "test.csh".to_owned(),
            origin: Origin {
                file: crate::span::FileId(0),
                line: 3,
                column: 1,
            },
        }],
        diagnostics: vec![
            Diagnostic::new(
                Severity::Warning,
                DiagCode::UniformDefaultNonConst,
                Some(StageKind::Compute),
                None,
                None,
                "non-const default ignored",
            )
            .with_note(DiagNote {
                file: Some("test.csh".to_owned()),
                line: Some(5),
                column: Some(4),
                message: "declared here".to_owned(),
            }),
        ],
    };

    let mut sink = MemoryDumpSink::new();
    dump_compiled_program(&mut sink, &compiled);
    assert!(sink.get("10-emitted.comp.naga.txt").is_some());
    let diags_txt = sink.get("10-emitted.diagnostics.txt").unwrap();
    assert!(diags_txt.contains("[warning] [UniformDefaultNonConst] [comp]"));
    assert!(diags_txt.contains("note: test.csh:5:4: declared here"));
    let refl_txt = sink.get("10-emitted.reflection.txt").unwrap();
    assert!(refl_txt.contains("shadowMapResolution"));
    assert!(refl_txt.contains("RENDERTARGETS:0"));
}

#[test]
fn malformed_and_cyclic_hir_never_panics() {
    let mut stage = empty_stage_with_version(StageKind::Vertex, 450, Profile::Core);
    let bad_ty = Idx::<Type>::from_raw(999);
    let bad_sym = Idx::<Symbol>::from_raw(888);
    let bad_expr: HirExprId = Idx::from_raw(777);
    let bad_stmt: HirStmtId = Idx::from_raw(666);
    let bad_func = Idx::from_raw(555);

    stage.globals.push(bad_sym);

    // Self-referential expression cycle + out-of-range children.
    let cyc_expr = stage.exprs.alloc(HirExpr {
        kind: HirExprKind::Unary {
            op: UnaryOp::Neg,
            operand: Idx::from_raw(0),
        },
        ty: bad_ty,
        span: Span::new(100, 105),
    });
    let bad_field = stage.exprs.alloc(HirExpr {
        kind: HirExprKind::Field {
            base: bad_expr,
            field_index: 42,
        },
        ty: bad_ty,
        span: Span::SYNTHETIC,
    });
    let bad_swiz = stage.exprs.alloc(HirExpr {
        kind: HirExprKind::Swizzle {
            base: cyc_expr,
            indices: [9, 8, 7, 6],
            len: 9,
        },
        ty: bad_ty,
        span: Span::SYNTHETIC,
    });
    let bad_call = stage.exprs.alloc(HirExpr {
        kind: HirExprKind::Call {
            target: CallTarget::User(bad_func),
            args: vec![bad_field, bad_swiz, bad_expr],
        },
        ty: bad_ty,
        span: Span::SYNTHETIC,
    });

    // Self-referential statement cycle + out-of-range statement + out-of-range local symbol.
    let cyc_stmt: HirStmtId = stage.stmts.alloc(HirStmt {
        kind: HirStmtKind::Block(vec![Idx::from_raw(0), bad_stmt]),
        span: Span::SYNTHETIC,
    });
    let bad_local = stage.stmts.alloc(HirStmt {
        kind: HirStmtKind::LocalDecl {
            symbol: bad_sym,
            init: Some(bad_call),
        },
        span: Span::SYNTHETIC,
    });

    let _ = add_fn(
        &mut stage,
        "broken",
        vec![],
        bad_ty,
        vec![cyc_stmt, bad_local],
        true,
    );
    // Inject an out-of-range param handle directly.
    stage
        .functions
        .get_mut(Idx::from_raw(0))
        .params
        .push(bad_sym);

    let out = format_typed_stage(&stage);
    assert!(
        out.contains("<invalid:symbol#888>"),
        "missing invalid global:\n{out}"
    );
    assert!(
        out.contains("<invalid:param#888>"),
        "missing invalid param:\n{out}"
    );
    assert!(
        out.contains("<invalid:type#999>"),
        "missing invalid type:\n{out}"
    );
    assert!(
        out.contains("<invalid:func#555>"),
        "missing invalid func:\n{out}"
    );
    assert!(
        out.contains("<invalid:expr#777>"),
        "missing invalid expr:\n{out}"
    );
    assert!(
        out.contains("<invalid:stmt#666>"),
        "missing invalid stmt:\n{out}"
    );
    assert!(
        out.contains("<invalid:field#42>"),
        "missing invalid field:\n{out}"
    );
    assert!(
        out.contains("<cyclic:expr#0>"),
        "missing cyclic expr:\n{out}"
    );
    assert!(
        out.contains("<cyclic:stmt#0>"),
        "missing cyclic stmt:\n{out}"
    );
    assert!(
        out.contains("<invalid:swizzle-len=9>"),
        "missing invalid swizzle:\n{out}"
    );
}

#[test]
fn round_trip_anon_struct_unary_neg_and_non_const_global_init() {
    let src = "\
#version 450 core
uniform float u_angle;
float g_sin = sin(u_angle);
struct { float a; int b; } g_anon = { 1.5, 2 }, g_anon2;
layout(location = 0) out vec4 o_out;

void main() {
    g_anon2 = g_anon;
    float x = -(-g_sin);
    float y = +(+x);
    o_out = vec4(y + g_anon2.a, float(g_anon2.b), 0.0, 1.0);
}
";
    let dump = assert_round_trip(StageKind::Fragment, "edge.fsh", src);
    assert!(
        dump.contains("-(-g_sin)"),
        "double negation must stay parenthesized:\n{dump}"
    );
    assert!(
        dump.contains("/* synthetic anonymous struct */ struct _anon_0 {"),
        "declared synthetic name for anonymous struct missing:\n{dump}"
    );
    assert!(
        dump.contains("_anon_0 g_anon = _anon_0(1.5, 2);"),
        "anonymous struct constructor missing:\n{dump}"
    );
}

fn assert_compiled_programs_identical(a: &CompiledProgram, b: &CompiledProgram) {
    assert_eq!(a.reflection, b.reflection, "reflection differed");
    assert_eq!(a.used, b.used, "used resources differed");
    assert_eq!(
        a.const_directives, b.const_directives,
        "const_directives differed"
    );
    assert_eq!(
        a.comment_directives, b.comment_directives,
        "comment_directives differed"
    );
    assert_eq!(a.diagnostics, b.diagnostics, "diagnostics differed");
    assert_eq!(
        a.stages.keys().collect::<Vec<_>>(),
        b.stages.keys().collect::<Vec<_>>(),
        "stage keys differed"
    );
    for (stage, mod_a) in &a.stages {
        let mod_b = &b.stages[stage];
        assert_eq!(mod_a.entry_point, mod_b.entry_point);
        assert_eq!(
            format_naga_structural(&mod_a.module, None),
            format_naga_structural(&mod_b.module, None),
            "naga module IR differed for {stage:?}"
        );
        assert_eq!(
            format_naga_module(mod_a),
            format_naga_module(mod_b),
            "WGSL output differed for {stage:?}"
        );
    }
}

#[test]
fn dumping_does_not_change_compiled_result() {
    let vert = "\
#version 330 core
layout(location = 0) in vec3 a_pos;
out vec2 v_uv;
void main() {
    v_uv = a_pos.xy;
    gl_Position = vec4(a_pos, 1.0);
}
";
    let frag = "\
#version 330 core
uniform sampler2D u_tex;
uniform float u_gain = 0.5;
in vec2 v_uv;
layout(location = 0) out vec4 o_color;
void main() {
    o_color = texture(u_tex, v_uv) * u_gain;
}
";
    let mut env = Environment::default();
    env.uniforms.pack_loose_into = Some(LooseUniformPackConfig {
        block_name: "Params".to_owned(),
        set: 0,
        binding: 0,
        prefix_fields: Vec::new(),
        required_fields: Vec::new(),
        bool_as_i32: true,
    });
    env.samplers.dynamic_set = 0;
    env.samplers.dynamic_first_binding = 1;
    let limits = Limits::default();
    let stages = [
        StageSource {
            stage: StageKind::Vertex,
            file: "same.vsh",
            dir: "",
            source: vert,
        },
        StageSource {
            stage: StageKind::Fragment,
            file: "same.fsh",
            dir: "",
            source: frag,
        },
    ];
    let input = ProgramInput {
        stages: &stages,
        env: &env,
        includes: &NoIncludes,
        limits: &limits,
        allow_extra_resource: None,
    };

    let plain = crate::compile_program(&input).expect("compile_program failed");
    let mut sink = MemoryDumpSink::new();
    let dumped = crate::compile_program_with_dump(&input, &mut sink)
        .expect("compile_program_with_dump failed");
    assert!(!sink.entries().is_empty());
    assert_compiled_programs_identical(&plain, &dumped);
}

#[test]
fn partial_dump_written_on_parse_sema_and_lower_failures() {
    let env = Environment::default();
    let limits = Limits::default();

    // 1. Parse failure: preprocessed artifacts + diagnostics must still be written.
    let broken_parse = "#version 330 core\nvoid main() { float x = ; }\n";
    let stages_parse = [StageSource {
        stage: StageKind::Vertex,
        file: "bad_parse.vsh",
        dir: "",
        source: broken_parse,
    }];
    let input_parse = ProgramInput {
        stages: &stages_parse,
        env: &env,
        includes: &NoIncludes,
        limits: &limits,
        allow_extra_resource: None,
    };
    let mut sink_parse = MemoryDumpSink::new();
    let err_parse = crate::compile_program_with_dump(&input_parse, &mut sink_parse)
        .expect_err("expected parse error");
    assert!(!err_parse.diagnostics.is_empty());
    assert!(sink_parse.get("00-preprocessed.vert.glsl").is_some());
    assert!(sink_parse.get("00-preprocessed.vert.lines.txt").is_some());
    let parse_diag = sink_parse
        .get("00-preprocessed.diagnostics.txt")
        .expect("missing parse diagnostics artifact");
    assert!(parse_diag.contains("bad_parse.vsh"), "got:\n{parse_diag}");
    assert!(sink_parse.get("01-after-sema.vert.hir.glsl").is_none());

    // 2. Sema failure: preprocessed + after-sema HIR + after-sema diagnostics must be written.
    let broken_sema = "\
#version 330 core
void main() {
    vec4 v = 1;
    gl_Position = v;
}
";
    let stages_sema = [StageSource {
        stage: StageKind::Vertex,
        file: "bad_sema.vsh",
        dir: "",
        source: broken_sema,
    }];
    let input_sema = ProgramInput {
        stages: &stages_sema,
        env: &env,
        includes: &NoIncludes,
        limits: &limits,
        allow_extra_resource: None,
    };
    let mut sink_sema = MemoryDumpSink::new();
    let err_sema = crate::compile_program_with_dump(&input_sema, &mut sink_sema)
        .expect_err("expected sema error");
    assert!(!err_sema.diagnostics.is_empty());
    assert!(sink_sema.get("00-preprocessed.vert.glsl").is_some());
    assert!(sink_sema.get("01-after-sema.vert.hir.glsl").is_some());
    let sema_diag = sink_sema
        .get("01-after-sema.diagnostics.txt")
        .expect("missing sema diagnostics artifact");
    assert!(sema_diag.contains("TypeMismatch"), "got:\n{sema_diag}");
    assert!(sink_sema.get("02-after-builtins.vert.hir.glsl").is_none());

    // 3. Lowering failure (geometry stage without GeometryFoldConfig): passes up to lowering + diagnostics.
    let vert_ok = "#version 450 core\nvoid main() { gl_Position = vec4(0.0); }\n";
    let geom_ok = "\
#version 450 core
layout(triangles) in;
layout(triangle_strip, max_vertices = 3) out;
void main() {
    gl_Position = gl_in[0].gl_Position;
    EmitVertex();
    EndPrimitive();
}
";
    let frag_ok =
        "#version 450 core\nlayout(location = 0) out vec4 o; void main() { o = vec4(1.0); }\n";
    let stages_lower = [
        StageSource {
            stage: StageKind::Vertex,
            file: "g.vsh",
            dir: "",
            source: vert_ok,
        },
        StageSource {
            stage: StageKind::Geometry,
            file: "g.gsh",
            dir: "",
            source: geom_ok,
        },
        StageSource {
            stage: StageKind::Fragment,
            file: "g.fsh",
            dir: "",
            source: frag_ok,
        },
    ];
    let input_lower = ProgramInput {
        stages: &stages_lower,
        env: &env,
        includes: &NoIncludes,
        limits: &limits,
        allow_extra_resource: None,
    };
    let mut sink_lower = MemoryDumpSink::new();
    let err_lower = crate::compile_program_with_dump(&input_lower, &mut sink_lower)
        .expect_err("expected lowering error for unconfigured geometry stage");
    assert!(!err_lower.diagnostics.is_empty());
    assert!(sink_lower.get("01-after-sema.geom.hir.glsl").is_some());
    assert!(sink_lower.get("02-after-builtins.geom.hir.glsl").is_some());
    let lower_diag = sink_lower
        .get("09-after-stage-wrapper.diagnostics.txt")
        .expect("missing lowering diagnostics artifact");
    assert!(
        lower_diag.contains("UnsupportedStage"),
        "got:\n{lower_diag}"
    );
    assert!(sink_lower.get("10-emitted.vert.wgsl").is_none());
}

#[test]
fn end_to_end_vertex_fragment_ordered_artifacts_and_pass_diffs() {
    let vert = "\
#version 330 core
layout(location = 0) in vec3 a_pos;
out vec2 v_uv;
vec4 keep_vert(vec3 p) {
    return vec4(p, 1.0);
}
void main() {
    v_uv = a_pos.xy;
    gl_Position = keep_vert(a_pos);
}
";
    let frag = "\
#version 330 core
uniform sampler2D u_albedo;
in vec2 v_uv;
layout(location = 0) out vec4 o_color;
vec4 keep_frag(vec4 c) {
    return c * 0.5;
}
void main() {
    o_color = keep_frag(texture(u_albedo, v_uv));
}
";
    let mut env = Environment::default();
    env.samplers.dynamic_set = 0;
    env.samplers.dynamic_first_binding = 0;
    let limits = Limits::default();
    let stages = [
        StageSource {
            stage: StageKind::Vertex,
            file: "vf.vsh",
            dir: "",
            source: vert,
        },
        StageSource {
            stage: StageKind::Fragment,
            file: "vf.fsh",
            dir: "",
            source: frag,
        },
    ];
    let input = ProgramInput {
        stages: &stages,
        env: &env,
        includes: &NoIncludes,
        limits: &limits,
        allow_extra_resource: None,
    };

    let mut sink = MemoryDumpSink::new();
    crate::compile_program_with_dump(&input, &mut sink).expect("vf compile failed");

    let names: Vec<&str> = sink
        .ordered()
        .iter()
        .map(|(m, _)| m.file_name.as_str())
        .collect();
    assert_eq!(
        names,
        vec![
            "00-preprocessed.vert.glsl",
            "00-preprocessed.vert.lines.txt",
            "00-preprocessed.frag.glsl",
            "00-preprocessed.frag.lines.txt",
            "01-after-sema.vert.hir.glsl",
            "01-after-sema.frag.hir.glsl",
            "02-after-builtins.vert.hir.glsl",
            "02-after-builtins.frag.hir.glsl",
            "04-after-uniforms-buffers.vert.hir.glsl",
            "04-after-uniforms-buffers.frag.hir.glsl",
            "05-after-combined-samplers.vert.hir.glsl",
            "05-after-combined-samplers.frag.hir.glsl",
            "06-after-image-params.vert.hir.glsl",
            "06-after-image-params.frag.hir.glsl",
            "07-after-atomics.vert.hir.glsl",
            "07-after-atomics.frag.hir.glsl",
            "09-after-stage-wrapper.vert.hir.glsl",
            "09-after-stage-wrapper.frag.hir.glsl",
            "10-emitted.vert.wgsl",
            "10-emitted.frag.wgsl",
            "10-emitted.reflection.txt",
            "10-emitted.diagnostics.txt",
        ]
    );

    // Combined samplers pass splits u_albedo in fragment without changing vertex or keep_frag.
    assert_eq!(
        sink.get("04-after-uniforms-buffers.vert.hir.glsl"),
        sink.get("05-after-combined-samplers.vert.hir.glsl"),
        "vertex HIR should not change in combined_samplers pass"
    );
    let frag_before = sink.get("04-after-uniforms-buffers.frag.hir.glsl").unwrap();
    let frag_after = sink
        .get("05-after-combined-samplers.frag.hir.glsl")
        .unwrap();
    assert!(frag_before.contains("uniform sampler2D u_albedo;"));
    assert!(frag_before.contains("texture/* (sampler2D, vec2) -> vec4 */(u_albedo, v_uv)"));
    assert!(!frag_after.contains("uniform sampler2D u_albedo;"));
    assert!(frag_after.contains("texture2D u_albedo;"));
    assert!(frag_after.contains(
        "/* synthetic */ layout(set = 0, binding = 1) uniform sampler __sampler_u_albedo;"
    ));
    assert!(frag_after.contains("__sample_image(u_albedo, __sampler_u_albedo, v_uv)"));

    let extract_fn = |s: &str, sig: &str| -> String {
        let start = s
            .find(sig)
            .unwrap_or_else(|| panic!("missing `{sig}` in:\n{s}"));
        let end = s[start..].find("\n}\n").expect("fn end missing") + start + 3;
        s[start..end].to_owned()
    };
    assert_eq!(
        extract_fn(frag_before, "vec4 keep_frag(vec4 c)"),
        extract_fn(frag_after, "vec4 keep_frag(vec4 c)"),
        "untouched helper function should not change across combined_samplers pass"
    );
}

#[test]
fn end_to_end_compute_ordered_artifacts_and_compute_pass_diff() {
    let comp = "\
#version 450 core
layout(local_size_x = 8, local_size_y = 4, local_size_z = 1) in;
layout(binding = 0, rgba8) writeonly uniform image2D out_img;
vec4 keep_color(vec2 uv) {
    return vec4(uv, 0.0, 1.0);
}
void main() {
    uvec3 wg = gl_WorkGroupSize;
    ivec2 coord = ivec2(gl_GlobalInvocationID.xy);
    vec2 uv = vec2(coord) / vec2(wg.xy);
    imageStore(out_img, coord, keep_color(uv));
}
";
    let env = Environment::default();
    let limits = Limits::default();
    let stages = [StageSource {
        stage: StageKind::Compute,
        file: "grid.csh",
        dir: "",
        source: comp,
    }];
    let input = ProgramInput {
        stages: &stages,
        env: &env,
        includes: &NoIncludes,
        limits: &limits,
        allow_extra_resource: None,
    };

    let mut sink = MemoryDumpSink::new();
    crate::compile_program_with_dump(&input, &mut sink).expect("compute compile failed");

    let names: Vec<&str> = sink
        .ordered()
        .iter()
        .map(|(m, _)| m.file_name.as_str())
        .collect();
    assert_eq!(
        names,
        vec![
            "00-preprocessed.comp.glsl",
            "00-preprocessed.comp.lines.txt",
            "01-after-sema.comp.hir.glsl",
            "02-after-builtins.comp.hir.glsl",
            "04-after-uniforms-buffers.comp.hir.glsl",
            "05-after-combined-samplers.comp.hir.glsl",
            "06-after-image-params.comp.hir.glsl",
            "07-after-atomics.comp.hir.glsl",
            "08-after-compute.comp.hir.glsl",
            "09-after-stage-wrapper.comp.hir.glsl",
            "10-emitted.comp.wgsl",
            "10-emitted.reflection.txt",
            "10-emitted.diagnostics.txt",
        ]
    );

    // Compute pass folds gl_WorkGroupSize into constant uvec3(8u, 4u, 1u) without touching keep_color.
    let before_compute = sink.get("07-after-atomics.comp.hir.glsl").unwrap();
    let after_compute = sink.get("08-after-compute.comp.hir.glsl").unwrap();
    assert!(before_compute.contains("uvec3 wg = gl_WorkGroupSize;"));
    assert!(
        after_compute.contains("uvec3 wg = uvec3(8u, 4u, 1u);"),
        "expected folded gl_WorkGroupSize in:\n{after_compute}"
    );
    let extract_fn = |s: &str, sig: &str| -> String {
        let start = s
            .find(sig)
            .unwrap_or_else(|| panic!("missing `{sig}` in:\n{s}"));
        let end = s[start..].find("\n}\n").expect("fn end missing") + start + 3;
        s[start..end].to_owned()
    };
    assert_eq!(
        extract_fn(before_compute, "vec4 keep_color(vec2 uv)"),
        extract_fn(after_compute, "vec4 keep_color(vec2 uv)"),
        "untouched helper should not change across compute pass"
    );
}
