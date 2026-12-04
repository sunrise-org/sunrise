#![forbid(unsafe_code)]

pub mod arena;
pub mod ast;
#[cfg(feature = "debug-dump")]
pub mod debug_dump;
pub mod diag;
pub mod env;
pub mod hir;
pub mod lex;
pub mod limits;
pub mod pp;
pub mod result;
pub mod span;
pub mod stage;
pub mod sym;
pub mod types;

pub(crate) mod emit;
pub(crate) mod hir_walk;
pub(crate) mod lower;
pub(crate) mod parse;
pub(crate) mod sema;
#[cfg(test)]
pub(crate) mod test_util;

pub fn preprocess_stage(
    input: &pp::PreprocessInput<'_>,
    includes: &dyn pp::IncludeResolver,
) -> Result<pp::PreprocessedStage, result::CompileError> {
    pp::engine::preprocess(input, includes)
}

pub fn parse_stage(
    preprocessed: &pp::PreprocessedStage,
    limits: &limits::Limits,
) -> Result<ast::TranslationUnit, result::CompileError> {
    parse_stage_with_dialect(preprocessed, &pp::DialectPolicy::default(), limits)
}

/// Lex and parse a preprocessed stage using the caller's source dialect.
pub fn parse_stage_with_dialect(
    preprocessed: &pp::PreprocessedStage,
    dialect: &pp::DialectPolicy,
    limits: &limits::Limits,
) -> Result<ast::TranslationUnit, result::CompileError> {
    let mut diags = diag::DiagnosticBag::new(limits.max_diagnostics);
    diags.extend(preprocessed.diagnostics.iter().cloned());
    if diags.has_errors() {
        return Err(result::CompileError {
            diagnostics: diags.into_vec(),
        });
    }
    let tokens = lex::lexer::lex_stage(preprocessed, dialect, limits, &mut diags);
    if diags.has_errors() {
        return Err(result::CompileError {
            diagnostics: diags.into_vec(),
        });
    }
    let unit = parse::parse_preprocessed(preprocessed, &tokens, dialect, limits, &mut diags);
    if diags.has_errors() {
        return Err(result::CompileError {
            diagnostics: diags.into_vec(),
        });
    }
    Ok(unit)
}

pub fn compile_program(
    input: &env::ProgramInput<'_>,
) -> Result<result::CompiledProgram, result::CompileError> {
    compile_program_inner(
        input,
        #[cfg(feature = "debug-dump")]
        None,
    )
}

#[cfg(feature = "debug-dump")]
pub fn compile_program_with_dump(
    input: &env::ProgramInput<'_>,
    sink: &mut dyn debug_dump::DumpSink,
) -> Result<result::CompiledProgram, result::CompileError> {
    compile_program_inner(input, Some(sink))
}

fn compile_program_inner(
    input: &env::ProgramInput<'_>,
    #[cfg(feature = "debug-dump")] mut dump_sink: Option<&mut dyn debug_dump::DumpSink>,
) -> Result<result::CompiledProgram, result::CompileError> {
    let mut diags = diag::DiagnosticBag::new(input.limits.max_diagnostics);

    let mut preprocessed_stages = Vec::with_capacity(input.stages.len());
    let mut pp_failed = false;
    for stage_src in input.stages {
        let pp_input = pp::PreprocessInput {
            stage: stage_src.stage,
            file: stage_src.file,
            dir: stage_src.dir,
            source: stage_src.source,
            defines: &input.env.defines,
            dialect: &input.env.dialect,
            limits: input.limits,
        };
        match pp::engine::preprocess(&pp_input, input.includes) {
            Ok(preprocessed) => {
                diags.extend(preprocessed.diagnostics.iter().cloned());
                preprocessed_stages.push(preprocessed);
            }
            Err(err) => {
                pp_failed = true;
                diags.extend(err.diagnostics);
            }
        }
    }
    #[cfg(feature = "debug-dump")]
    if let Some(sink) = dump_sink.as_deref_mut() {
        debug_dump::dump_preprocessed(sink, &preprocessed_stages);
        if pp_failed || diags.has_errors() {
            debug_dump::dump_diagnostics(
                sink,
                debug_dump::DumpPass::Preprocessed,
                diags.as_slice(),
            );
        }
    }
    if pp_failed || diags.has_errors() {
        return Err(result::CompileError {
            diagnostics: diags.into_vec(),
        });
    }

    let mut token_streams = Vec::with_capacity(preprocessed_stages.len());
    for preprocessed in &preprocessed_stages {
        let tokens =
            lex::lexer::lex_stage(preprocessed, &input.env.dialect, input.limits, &mut diags);
        token_streams.push(tokens);
    }
    if diags.has_errors() {
        #[cfg(feature = "debug-dump")]
        if let Some(sink) = dump_sink.as_deref_mut() {
            debug_dump::dump_diagnostics(
                sink,
                debug_dump::DumpPass::Preprocessed,
                diags.as_slice(),
            );
        }
        return Err(result::CompileError {
            diagnostics: diags.into_vec(),
        });
    }

    let mut parsed_stages = Vec::with_capacity(preprocessed_stages.len());
    for (preprocessed, tokens) in preprocessed_stages.into_iter().zip(token_streams.iter()) {
        let unit = parse::parse_preprocessed(
            &preprocessed,
            tokens,
            &input.env.dialect,
            input.limits,
            &mut diags,
        );
        parsed_stages.push((preprocessed, unit));
    }
    if diags.has_errors() {
        #[cfg(feature = "debug-dump")]
        if let Some(sink) = dump_sink.as_deref_mut() {
            debug_dump::dump_diagnostics(
                sink,
                debug_dump::DumpPass::Preprocessed,
                diags.as_slice(),
            );
        }
        return Err(result::CompileError {
            diagnostics: diags.into_vec(),
        });
    }

    let linked =
        sema::program::check_and_link_program(&parsed_stages, input.env, input.limits, &mut diags);
    for d in &linked.program.diagnostics {
        if !diags.as_slice().contains(d) {
            diags.push(d.clone());
        }
    }
    for st in linked.program.stages.values() {
        for d in &st.diagnostics {
            if !diags.as_slice().contains(d) {
                diags.push(d.clone());
            }
        }
    }
    #[cfg(feature = "debug-dump")]
    if let Some(sink) = dump_sink.as_deref_mut() {
        debug_dump::dump_typed_program(sink, debug_dump::DumpPass::AfterSema, &linked.program);
        if diags.has_errors() {
            debug_dump::dump_diagnostics(sink, debug_dump::DumpPass::AfterSema, diags.as_slice());
        }
    }
    if diags.has_errors() {
        return Err(result::CompileError {
            diagnostics: diags.into_vec(),
        });
    }

    #[cfg(feature = "debug-dump")]
    let lowered = match dump_sink.as_deref_mut() {
        Some(sink) => lower::lower_program_with_dump(
            linked,
            input.env,
            input.limits,
            input.allow_extra_resource,
            &mut diags,
            sink,
        ),
        None => lower::lower_program(
            linked,
            input.env,
            input.limits,
            input.allow_extra_resource,
            &mut diags,
        ),
    };
    #[cfg(not(feature = "debug-dump"))]
    let lowered = lower::lower_program(
        linked,
        input.env,
        input.limits,
        input.allow_extra_resource,
        &mut diags,
    );
    for d in &lowered.diagnostics {
        if !diags.as_slice().contains(d) {
            diags.push(d.clone());
        }
    }
    if diags.has_errors() {
        #[cfg(feature = "debug-dump")]
        if let Some(sink) = dump_sink.as_deref_mut() {
            debug_dump::dump_diagnostics(
                sink,
                debug_dump::DumpPass::AfterStageWrapper,
                diags.as_slice(),
            );
        }
        return Err(result::CompileError {
            diagnostics: diags.into_vec(),
        });
    }

    let emitted = emit::emit_program(lowered, input.limits, &mut diags);
    #[cfg(feature = "debug-dump")]
    if let Some(sink) = dump_sink {
        match &emitted {
            Ok(compiled) => debug_dump::dump_compiled_program(sink, compiled),
            Err(err) => {
                debug_dump::dump_diagnostics(sink, debug_dump::DumpPass::Emitted, &err.diagnostics);
            }
        }
    }
    emitted
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::Severity;
    use crate::env::{
        CompatMatrixMode, Environment, LooseUniformPackConfig, ValueTy, VertexInputSpec,
    };
    use crate::limits::Limits;
    use crate::pp::{DialectPolicy, NoIncludes, PreprocessInput};
    use crate::stage::StageKind;
    use crate::test_util::{
        BackendCheckOpts, compile_stage, compile_stages, stage_src, try_compile_stage,
        validate_compiled_program,
    };
    use crate::types::{ScalarTy, VecSize};

    #[test]
    fn preprocess_and_parse_single_stage() {
        let dialect = DialectPolicy::default();
        let limits = Limits::default();
        let src = "#version 330 core\nvoid main() {}\n";
        let pp_in = PreprocessInput {
            stage: StageKind::Vertex,
            file: "single.vsh",
            dir: "",
            source: src,
            defines: &[],
            dialect: &dialect,
            limits: &limits,
        };
        let preprocessed = preprocess_stage(&pp_in, &NoIncludes).expect("preprocess failed");
        let unit = parse_stage(&preprocessed, &limits).expect("parse failed");
        assert_eq!(unit.stage, StageKind::Vertex);
        assert_eq!(unit.version.number, 330);
        assert!(!unit.decls.is_empty());
    }

    #[test]
    fn parse_stage_uses_the_supplied_declaration_dialect() {
        let dialect = DialectPolicy::default();
        let limits = Limits::default();
        let preprocessed = preprocess_stage(
            &PreprocessInput {
                stage: StageKind::Fragment,
                file: "dialect.fsh",
                dir: "",
                source: "#version 460 core\nflat flat in vec4 color;\nvoid main() {}\n",
                defines: &[],
                dialect: &dialect,
                limits: &limits,
            },
            &NoIncludes,
        )
        .expect("preprocess failed");

        assert!(parse_stage(&preprocessed, &limits).is_ok());
        let error = parse_stage_with_dialect(&preprocessed, &DialectPolicy::strict(), &limits)
            .expect_err("strict parsing should reject the duplicate qualifier");
        assert!(error.diagnostics.iter().any(|diag| {
            diag.severity == Severity::Error
                && diag.code == diag::DiagCode::UnexpectedToken
                && diag.file == "dialect.fsh"
                && (diag.line, diag.column) == (2, 6)
        }));
    }

    #[test]
    fn program_a_core_330_vert_frag() {
        let vert = "\
#version 330 core
layout(location = 0) in vec3 a_pos;
out vec4 v_color;
void main() {
    v_color = vec4(a_pos, 1.0);
    gl_Position = vec4(a_pos, 1.0);
}
";
        let frag = "\
#version 330 core
in vec4 v_color;
layout(location = 0) out vec4 o_color;
void main() {
    o_color = v_color;
}
";
        let env = Environment::default();
        let limits = Limits::default();
        let stages = [
            stage_src(StageKind::Vertex, "core.vsh", vert),
            stage_src(StageKind::Fragment, "core.fsh", frag),
        ];
        let compiled = compile_stages(&stages, &env, &limits);
        assert!(compiled.stages.contains_key(&StageKind::Vertex));
        assert!(compiled.stages.contains_key(&StageKind::Fragment));
        assert!(
            compiled
                .reflection
                .vertex_inputs
                .iter()
                .any(|vi| vi.name == "a_pos" && vi.location == 0),
            "missing a_pos vertex input: {:?}",
            compiled.reflection.vertex_inputs
        );
        assert!(
            compiled
                .reflection
                .varyings
                .iter()
                .any(|v| v.name == "v_color"),
            "missing v_color varying: {:?}",
            compiled.reflection.varyings
        );
        assert!(
            compiled
                .reflection
                .outputs
                .iter()
                .any(|o| o.name == "o_color" && o.location == 0),
            "missing o_color output: {:?}",
            compiled.reflection.outputs
        );
        validate_compiled_program(&compiled, BackendCheckOpts::default());
    }

    #[test]
    fn program_b_compat_120_vert_frag() {
        let vert = "\
#version 120
varying vec2 v_uv;
void main() {
    v_uv = gl_Vertex.xy;
    gl_Position = ftransform();
}
";
        let frag = "\
#version 120
uniform sampler2D tex;
varying vec2 v_uv;
void main() {
    gl_FragData[0] = texture2D(tex, v_uv);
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
            stage_src(StageKind::Vertex, "compat.vsh", vert),
            stage_src(StageKind::Fragment, "compat.fsh", frag),
        ];
        let compiled = compile_stages(&stages, &env, &limits);
        assert!(compiled.stages.contains_key(&StageKind::Vertex));
        assert!(compiled.stages.contains_key(&StageKind::Fragment));
        assert!(
            compiled
                .reflection
                .vertex_inputs
                .iter()
                .any(|vi| vi.name == "in_pos" && vi.location == 0),
            "missing in_pos vertex input: {:?}",
            compiled.reflection.vertex_inputs
        );
        assert!(
            compiled
                .reflection
                .uniform_blocks
                .iter()
                .any(|ub| ub.name == "Globals"
                    && ub.fields.iter().any(|f| f.name == "gbufferModelView")
                    && ub.fields.iter().any(|f| f.name == "gbufferProjection")),
            "missing Globals uniform block with compat matrices: {:?}",
            compiled.reflection.uniform_blocks
        );
        assert!(
            compiled
                .reflection
                .samplers
                .iter()
                .any(|s| s.name == "tex" && s.set == 0 && s.texture_binding == 1),
            "missing tex sampler reflection: {:?}",
            compiled.reflection.samplers
        );
        assert!(
            compiled
                .reflection
                .varyings
                .iter()
                .any(|v| v.name == "v_uv"),
            "missing v_uv varying: {:?}",
            compiled.reflection.varyings
        );
        assert!(
            compiled.reflection.outputs.iter().any(|o| o.location == 0),
            "missing location 0 output for gl_FragData[0]: {:?}",
            compiled.reflection.outputs
        );
        let outputs = validate_compiled_program(&compiled, BackendCheckOpts::default());
        let vs_wgsl = outputs[&StageKind::Vertex]
            .wgsl
            .as_deref()
            .expect("missing vertex WGSL");
        let fs_wgsl = outputs[&StageKind::Fragment]
            .wgsl
            .as_deref()
            .expect("missing fragment WGSL");
        assert!(
            vs_wgsl.contains("gbufferProjection") && vs_wgsl.contains("gbufferModelView"),
            "vertex WGSL missing compat matrices:\n{vs_wgsl}"
        );
        assert!(
            fs_wgsl.contains("textureSample("),
            "fragment WGSL missing textureSample:\n{fs_wgsl}"
        );
    }

    #[test]
    fn program_c_compute_storage_image() {
        let comp = "\
#version 450 core
layout(local_size_x = 8, local_size_y = 8, local_size_z = 1) in;
layout(binding = 0, rgba8) writeonly uniform image2D out_img;
void main() {
    ivec2 coord = ivec2(gl_GlobalInvocationID.xy);
    imageStore(out_img, coord, vec4(1.0, 0.5, 0.0, 1.0));
}
";
        let env = Environment::default();
        let limits = Limits::default();
        let compiled = compile_stage(StageKind::Compute, "write_img.csh", comp, &env, &limits);
        let cs = compiled
            .stages
            .get(&StageKind::Compute)
            .expect("missing compute stage");
        assert_eq!(cs.module.entry_points.len(), 1);
        assert_eq!(cs.module.entry_points[0].workgroup_size, [8, 8, 1]);
        let comp_refl = compiled
            .reflection
            .compute
            .as_ref()
            .expect("missing compute reflection");
        assert_eq!(comp_refl.local_size, [8, 8, 1]);
        assert!(
            compiled
                .reflection
                .images
                .iter()
                .any(|img| img.name == "out_img"
                    && img.bound_format == crate::types::ImageFormat::Rgba8),
            "missing out_img storage image reflection: {:?}",
            compiled.reflection.images
        );
        let outputs = validate_compiled_program(&compiled, BackendCheckOpts::default());
        let cs_wgsl = outputs[&StageKind::Compute]
            .wgsl
            .as_deref()
            .expect("missing compute WGSL");
        assert!(
            cs_wgsl.contains("textureStore("),
            "compute WGSL missing textureStore:\n{cs_wgsl}"
        );
    }

    #[test]
    fn program_d_syntax_error_diagnostics() {
        let broken = "\
#version 330 core
void main() {
    float x = ;
}
";
        let env = Environment::default();
        let limits = Limits::default();
        let err = try_compile_stage(StageKind::Vertex, "broken.vsh", broken, &env, &limits)
            .expect_err("expected syntax error");
        assert!(!err.diagnostics.is_empty());
        let has_located_error = err.diagnostics.iter().any(|d| {
            d.severity == Severity::Error && d.file == "broken.vsh" && d.line == 3 && d.column > 0
        });
        assert!(
            has_located_error,
            "expected error at broken.vsh:3:col>0, got: {:?}",
            err.diagnostics
        );
    }
}
