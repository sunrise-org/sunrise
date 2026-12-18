#![cfg(all(spv_out, hlsl_out, msl_out, glsl_out, wgsl_out))]

use alloc::{format, string::String, vec, vec::Vec};

use crate::{
    back::{glsl, hlsl, msl, spv, wgsl},
    compact,
    proc::BoundsCheckPolicies,
    valid::{Capabilities, FunctionError, ValidationFlags, Validator},
    AddressSpace, AtomicFunction, BinaryOperator, Binding, Block, EntryPoint, Expression, Function,
    FunctionArgument, GlobalVariable, ImageClass, ImageDimension, Literal, Module, ResourceBinding,
    Scalar, ScalarKind, ShaderStage, Span, Statement, StorageAccess, StorageFormat, Type,
    TypeInner, VectorSize,
};

#[derive(Clone, Copy, Debug)]
struct ImageSpec {
    format: StorageFormat,
    dim: ImageDimension,
    arrayed: bool,
}

fn build_module(spec: ImageSpec, fun: AtomicFunction, with_result: bool) -> Module {
    let mut module = Module::default();
    let span = Span::UNDEFINED;
    let scalar: Scalar = spec.format.into();

    let scalar_ty = module.types.insert(
        Type {
            name: None,
            inner: TypeInner::Scalar(scalar),
        },
        span,
    );
    let i32_ty = module.types.insert(
        Type {
            name: None,
            inner: TypeInner::Scalar(Scalar::I32),
        },
        span,
    );
    let u32_ty = module.types.insert(
        Type {
            name: None,
            inner: TypeInner::Scalar(Scalar::U32),
        },
        span,
    );
    let vec3_u32_ty = module.types.insert(
        Type {
            name: None,
            inner: TypeInner::Vector {
                size: VectorSize::Tri,
                scalar: Scalar::U32,
            },
        },
        span,
    );
    let image_ty = module.types.insert(
        Type {
            name: None,
            inner: TypeInner::Image {
                dim: spec.dim,
                arrayed: spec.arrayed,
                class: ImageClass::Storage {
                    format: spec.format,
                    access: StorageAccess::ATOMIC | StorageAccess::LOAD | StorageAccess::STORE,
                },
            },
        },
        span,
    );
    let image_gv = module.global_variables.append(
        GlobalVariable {
            name: Some(String::from("img")),
            space: AddressSpace::Handle,
            binding: Some(ResourceBinding {
                group: 0,
                binding: 0,
            }),
            ty: image_ty,
            init: None,
            memory_decorations: crate::MemoryDecorations::empty(),
        },
        span,
    );

    let out_gv = if with_result {
        let out_gv = module.global_variables.append(
            GlobalVariable {
                name: Some(String::from("out_val")),
                space: AddressSpace::Storage {
                    access: StorageAccess::LOAD | StorageAccess::STORE,
                },
                binding: Some(ResourceBinding {
                    group: 0,
                    binding: 1,
                }),
                ty: scalar_ty,
                init: None,
                memory_decorations: crate::MemoryDecorations::empty(),
            },
            span,
        );
        Some(out_gv)
    } else {
        None
    };

    let mut function = Function {
        name: Some(String::from("main")),
        arguments: vec![FunctionArgument {
            name: Some(String::from("gid")),
            ty: vec3_u32_ty,
            binding: Some(Binding::BuiltIn(crate::BuiltIn::GlobalInvocationId)),
        }],
        ..Function::default()
    };

    let image_expr = function
        .expressions
        .append(Expression::GlobalVariable(image_gv), span);
    let gid_expr = function
        .expressions
        .append(Expression::FunctionArgument(0), span);
    let out_expr = out_gv.map(|gv| {
        function
            .expressions
            .append(Expression::GlobalVariable(gv), span)
    });
    let lit = match spec.format {
        StorageFormat::R32Uint => Literal::U32(1),
        StorageFormat::R32Sint => Literal::I32(1),
        StorageFormat::R64Uint => Literal::U64(1),
        _ => unreachable!(),
    };
    let value_expr = function.expressions.append(Expression::Literal(lit), span);

    let emit_start = function.expressions.len();
    let coord_expr = match spec.dim {
        ImageDimension::D2 => {
            let xy = function.expressions.append(
                Expression::Swizzle {
                    size: VectorSize::Bi,
                    vector: gid_expr,
                    pattern: [
                        crate::SwizzleComponent::X,
                        crate::SwizzleComponent::Y,
                        crate::SwizzleComponent::X,
                        crate::SwizzleComponent::X,
                    ],
                },
                span,
            );
            function.expressions.append(
                Expression::As {
                    expr: xy,
                    kind: ScalarKind::Sint,
                    convert: Some(4),
                },
                span,
            )
        }
        ImageDimension::D3 => function.expressions.append(
            Expression::As {
                expr: gid_expr,
                kind: ScalarKind::Sint,
                convert: Some(4),
            },
            span,
        ),
        _ => unreachable!(),
    };

    let array_index = if spec.arrayed {
        let z = function.expressions.append(
            Expression::AccessIndex {
                base: gid_expr,
                index: 2,
            },
            span,
        );
        Some(function.expressions.append(
            Expression::As {
                expr: z,
                kind: ScalarKind::Sint,
                convert: Some(4),
            },
            span,
        ))
    } else {
        None
    };

    let emit_range = function.expressions.range_from(emit_start);

    let mut body = Block::new();
    body.push(Statement::Emit(emit_range), span);

    let result_expr = if with_result {
        Some(function.expressions.append(
            Expression::AtomicResult {
                ty: scalar_ty,
                comparison: false,
            },
            span,
        ))
    } else {
        None
    };

    body.push(
        Statement::ImageAtomic {
            image: image_expr,
            coordinate: coord_expr,
            array_index,
            fun,
            value: value_expr,
            result: result_expr,
        },
        span,
    );

    if let (Some(res), Some(out_ptr)) = (result_expr, out_expr) {
        let post_start = function.expressions.len();
        let combined = function.expressions.append(
            Expression::Binary {
                op: BinaryOperator::And,
                left: res,
                right: value_expr,
            },
            span,
        );
        body.push(
            Statement::Emit(function.expressions.range_from(post_start)),
            span,
        );
        body.push(
            Statement::Store {
                pointer: out_ptr,
                value: combined,
            },
            span,
        );
    }

    let _ = (i32_ty, u32_ty);
    function.body = body;

    module.entry_points.push(EntryPoint {
        name: String::from("main"),
        stage: ShaderStage::Compute,
        early_depth_test: None,
        workgroup_size: [1, 1, 1],
        workgroup_size_overrides: None,
        function,
        mesh_info: None,
        task_payload: None,
        incoming_ray_payload: None,
    });

    module
}

#[allow(clippy::result_large_err)]
fn validate_with(
    module: &Module,
    caps: Capabilities,
) -> Result<crate::valid::ModuleInfo, crate::WithSpan<crate::valid::ValidationError>> {
    Validator::new(ValidationFlags::all(), caps).validate(module)
}

fn write_spv(module: &Module, info: &crate::valid::ModuleInfo) -> Vec<u32> {
    let options = spv::Options {
        lang_version: (1, 6),
        ..spv::Options::default()
    };
    let pipeline = spv::PipelineOptions {
        shader_stage: ShaderStage::Compute,
        entry_point: String::from("main"),
    };
    spv::write_vec(module, info, &options, Some(&pipeline)).expect("spv write failed")
}

fn write_hlsl(module: &Module, info: &crate::valid::ModuleInfo) -> String {
    let mut out = String::new();
    let options = hlsl::Options {
        shader_model: hlsl::ShaderModel::V6_6,
        ..hlsl::Options::default()
    };
    let pipeline = hlsl::PipelineOptions::default();
    let mut writer = hlsl::Writer::new(&mut out, &options, &pipeline);
    writer.write(module, info, None).expect("hlsl write failed");
    out
}

fn write_msl(module: &Module, info: &crate::valid::ModuleInfo) -> String {
    let options = msl::Options {
        lang_version: (3, 1),
        ..msl::Options::default()
    };
    let pipeline = msl::PipelineOptions::default();
    let (out, _) = msl::write_string(module, info, &options, &pipeline).expect("msl write failed");
    out
}

fn write_glsl(module: &Module, info: &crate::valid::ModuleInfo) -> String {
    let mut out = String::new();
    let options = glsl::Options {
        version: glsl::Version::Desktop(450),
        ..glsl::Options::default()
    };
    let pipeline = glsl::PipelineOptions {
        shader_stage: ShaderStage::Compute,
        entry_point: String::from("main"),
        multiview: None,
    };
    let mut writer = glsl::Writer::new(
        &mut out,
        module,
        info,
        &options,
        &pipeline,
        BoundsCheckPolicies::default(),
    )
    .expect("glsl writer init failed");
    writer.write().expect("glsl write failed");
    out
}

fn write_wgsl(module: &Module, info: &crate::valid::ModuleInfo) -> Result<String, wgsl::Error> {
    wgsl::write_string(module, info, wgsl::WriterFlags::empty())
}

fn check_spv_image_atomic(words: &[u32], expected_op: spirv::Op, expect_result_used: bool) {
    let mut loader = rspirv::dr::Loader::new();
    rspirv::binary::parse_words(words, &mut loader).expect("valid spirv binary");
    let spv_module = loader.module();

    let mut texel_ptr_id = None;
    let mut atomic_result_id = None;
    let mut result_consumed = false;

    for func in &spv_module.functions {
        for block in &func.blocks {
            for inst in &block.instructions {
                if inst.class.opcode == spirv::Op::ImageTexelPointer {
                    texel_ptr_id = inst.result_id;
                } else if inst.class.opcode == expected_op {
                    assert_eq!(
                        inst.operands.first(),
                        Some(&rspirv::dr::Operand::IdRef(
                            texel_ptr_id.expect("OpImageTexelPointer before atomic")
                        ))
                    );
                    atomic_result_id = inst.result_id;
                } else if let Some(res_id) = atomic_result_id {
                    if inst.operands.contains(&rspirv::dr::Operand::IdRef(res_id)) {
                        result_consumed = true;
                    }
                }
            }
        }
    }

    assert!(
        atomic_result_id.is_some(),
        "missing expected SPIR-V opcode {expected_op:?}"
    );
    assert_eq!(
        result_consumed, expect_result_used,
        "unexpected SPIR-V atomic result usage for {expected_op:?}"
    );
}

#[test]
fn image_atomic_with_result_all_backends() {
    let specs = [
        ImageSpec {
            format: StorageFormat::R32Uint,
            dim: ImageDimension::D2,
            arrayed: false,
        },
        ImageSpec {
            format: StorageFormat::R32Sint,
            dim: ImageDimension::D2,
            arrayed: false,
        },
        ImageSpec {
            format: StorageFormat::R32Uint,
            dim: ImageDimension::D3,
            arrayed: false,
        },
        ImageSpec {
            format: StorageFormat::R32Sint,
            dim: ImageDimension::D3,
            arrayed: false,
        },
        ImageSpec {
            format: StorageFormat::R32Uint,
            dim: ImageDimension::D2,
            arrayed: true,
        },
        ImageSpec {
            format: StorageFormat::R32Sint,
            dim: ImageDimension::D2,
            arrayed: true,
        },
    ];

    let ops = [
        (
            AtomicFunction::InclusiveOr,
            spirv::Op::AtomicOr,
            "InterlockedOr(",
            ".atomic_fetch_or(",
            "imageAtomicOr(",
        ),
        (
            AtomicFunction::Add,
            spirv::Op::AtomicIAdd,
            "InterlockedAdd(",
            ".atomic_fetch_add(",
            "imageAtomicAdd(",
        ),
        (
            AtomicFunction::Exchange { compare: None },
            spirv::Op::AtomicExchange,
            "InterlockedExchange(",
            ".atomic_exchange(",
            "imageAtomicExchange(",
        ),
    ];

    for spec in specs {
        let scalar_name = match spec.format {
            StorageFormat::R32Uint => "uint",
            StorageFormat::R32Sint => "int",
            _ => unreachable!(),
        };

        for (fun, spv_op, hlsl_op, msl_op, glsl_op) in ops {
            let module = build_module(spec, fun, true);
            let info = validate_with(&module, Capabilities::TEXTURE_ATOMIC)
                .unwrap_or_else(|e| panic!("validation failed for {spec:?} {fun:?}: {e:?}"));

            let spv_words = write_spv(&module, &info);
            check_spv_image_atomic(&spv_words, spv_op, true);

            let hlsl_src = write_hlsl(&module, &info);
            assert!(
                hlsl_src.contains(hlsl_op),
                "HLSL missing {hlsl_op} for {spec:?} {fun:?}:\n{hlsl_src}"
            );
            assert!(
                hlsl_src.contains(&format!("{scalar_name} _e")) && hlsl_src.contains(", _e"),
                "HLSL missing result out-param for {spec:?} {fun:?}:\n{hlsl_src}"
            );

            let msl_src = write_msl(&module, &info);
            assert!(
                msl_src.contains(&format!("{scalar_name} _e")) && msl_src.contains(msl_op),
                "MSL missing result binding or {msl_op} for {spec:?} {fun:?}:\n{msl_src}"
            );
            if spec.arrayed {
                let atomic_line = msl_src
                    .lines()
                    .find(|l| l.contains(msl_op))
                    .expect("MSL atomic line");
                let args = atomic_line
                    .split_once(msl_op)
                    .unwrap()
                    .1
                    .split_once(");")
                    .unwrap()
                    .0;
                assert_eq!(
                    args.matches(',').count(),
                    2,
                    "MSL 2D-array atomic must pass (coord, array_index, value): {atomic_line}"
                );
            }

            let glsl_src = write_glsl(&module, &info);
            assert!(
                glsl_src.contains(&format!("{scalar_name} _e"))
                    && glsl_src.contains(&format!("= {glsl_op}")),
                "GLSL missing result assignment for {spec:?} {fun:?}:\n{glsl_src}"
            );
            if spec.arrayed {
                assert!(
                    glsl_src.contains("ivec3("),
                    "GLSL 2D-array atomic must emit ivec3 coordinates:\n{glsl_src}"
                );
            }

            let wgsl_err = write_wgsl(&module, &info)
                .expect_err("WGSL writer must reject ImageAtomic with result");
            assert!(
                matches!(
                    wgsl_err,
                    wgsl::Error::Unsupported {
                        kind: "image atomic result",
                        ..
                    }
                ),
                "unexpected WGSL error: {wgsl_err:?}"
            );
        }
    }
}

#[test]
fn image_atomic_without_result_matches_baseline() {
    let specs = [
        ImageSpec {
            format: StorageFormat::R32Uint,
            dim: ImageDimension::D2,
            arrayed: false,
        },
        ImageSpec {
            format: StorageFormat::R32Sint,
            dim: ImageDimension::D2,
            arrayed: false,
        },
        ImageSpec {
            format: StorageFormat::R32Uint,
            dim: ImageDimension::D3,
            arrayed: false,
        },
        ImageSpec {
            format: StorageFormat::R32Sint,
            dim: ImageDimension::D3,
            arrayed: false,
        },
        ImageSpec {
            format: StorageFormat::R32Uint,
            dim: ImageDimension::D2,
            arrayed: true,
        },
        ImageSpec {
            format: StorageFormat::R32Sint,
            dim: ImageDimension::D2,
            arrayed: true,
        },
    ];

    let ops = [
        (
            AtomicFunction::InclusiveOr,
            spirv::Op::AtomicOr,
            "InterlockedOr(",
            ".atomic_fetch_or(",
            "imageAtomicOr(",
            "textureAtomicOr(",
        ),
        (
            AtomicFunction::Add,
            spirv::Op::AtomicIAdd,
            "InterlockedAdd(",
            ".atomic_fetch_add(",
            "imageAtomicAdd(",
            "textureAtomicAdd(",
        ),
    ];

    for spec in specs {
        for (fun, spv_op, hlsl_op, msl_op, glsl_op, wgsl_op) in ops {
            let module = build_module(spec, fun, false);
            let info = validate_with(&module, Capabilities::TEXTURE_ATOMIC)
                .unwrap_or_else(|e| panic!("validation failed: {e:?}"));

            let spv_words = write_spv(&module, &info);
            check_spv_image_atomic(&spv_words, spv_op, false);

            let hlsl_src = write_hlsl(&module, &info);
            let hlsl_line = hlsl_src
                .lines()
                .find(|l| l.contains(hlsl_op))
                .expect("HLSL atomic line");
            assert!(
                hlsl_line.trim_start().starts_with(hlsl_op),
                "HLSL no-result line must not declare a result var: {hlsl_line}"
            );
            assert!(
                hlsl_line.ends_with(",1u);") || hlsl_line.ends_with(",int(1));"),
                "HLSL no-result line must preserve exact comma/arg format: {hlsl_line}"
            );

            let msl_src = write_msl(&module, &info);
            let msl_line = msl_src
                .lines()
                .find(|l| l.contains(msl_op))
                .expect("MSL atomic line");
            assert!(
                msl_line.trim_start().starts_with("img."),
                "MSL no-result line must not bind a result var: {msl_line}"
            );

            let glsl_src = write_glsl(&module, &info);
            let glsl_line = glsl_src
                .lines()
                .find(|l| l.contains(glsl_op))
                .expect("GLSL atomic line");
            assert!(
                glsl_line.trim_start().starts_with(glsl_op),
                "GLSL no-result line must not declare a result var: {glsl_line}"
            );

            let wgsl_src = write_wgsl(&module, &info).expect("WGSL no-result write failed");
            assert!(
                wgsl_src.contains(wgsl_op),
                "WGSL missing {wgsl_op}:\n{wgsl_src}"
            );
        }
    }
}

#[test]
fn image_atomic_validation_rules() {
    let spec_u32 = ImageSpec {
        format: StorageFormat::R32Uint,
        dim: ImageDimension::D2,
        arrayed: false,
    };

    // Missing TEXTURE_ATOMIC capability
    let module = build_module(spec_u32, AtomicFunction::InclusiveOr, true);
    let err = validate_with(&module, Capabilities::empty()).unwrap_err();
    assert!(matches!(
        err.as_inner(),
        crate::valid::ValidationError::EntryPoint {
            source: crate::valid::EntryPointError::Function(FunctionError::MissingCapability(
                Capabilities::TEXTURE_ATOMIC
            )),
            ..
        }
    ));

    // Exchange without result is rejected
    let module = build_module(spec_u32, AtomicFunction::Exchange { compare: None }, false);
    let err = validate_with(&module, Capabilities::TEXTURE_ATOMIC).unwrap_err();
    assert!(
        matches!(
            err.as_inner(),
            crate::valid::ValidationError::EntryPoint {
                source: crate::valid::EntryPointError::Function(FunctionError::InvalidAtomic(_)),
                ..
            }
        ) && format!("{err:?}").contains("MissingReturnValue"),
        "unexpected error: {err:?}"
    );

    // Compare-exchange is rejected (Metal 3.1 texture atomics)
    let mut module = build_module(spec_u32, AtomicFunction::Add, true);
    {
        let fun = &mut module.entry_points[0].function;
        let cmp = fun
            .expressions
            .iter()
            .find_map(|(h, e)| matches!(e, Expression::Literal(Literal::U32(1))).then_some(h))
            .unwrap();
        for stmt in fun.body.iter_mut() {
            if let Statement::ImageAtomic { ref mut fun, .. } = *stmt {
                *fun = AtomicFunction::Exchange { compare: Some(cmp) };
            }
        }
    }
    let err = validate_with(&module, Capabilities::TEXTURE_ATOMIC).unwrap_err();
    assert!(matches!(
        err.as_inner(),
        crate::valid::ValidationError::EntryPoint {
            source: crate::valid::EntryPointError::Function(
                FunctionError::InvalidImageAtomicFunction(AtomicFunction::Exchange {
                    compare: Some(_)
                })
            ),
            ..
        }
    ));

    // Mismatched result scalar type (i32 result on r32uint image)
    let mut module = build_module(spec_u32, AtomicFunction::Add, false);
    let i32_ty = module.types.insert(
        Type {
            name: None,
            inner: TypeInner::Scalar(Scalar::I32),
        },
        Span::UNDEFINED,
    );
    {
        let fun = &mut module.entry_points[0].function;
        let bad_res = fun.expressions.append(
            Expression::AtomicResult {
                ty: i32_ty,
                comparison: false,
            },
            Span::UNDEFINED,
        );
        for stmt in fun.body.iter_mut() {
            if let Statement::ImageAtomic { ref mut result, .. } = *stmt {
                *result = Some(bad_res);
            }
        }
    }
    let err = validate_with(&module, Capabilities::TEXTURE_ATOMIC).unwrap_err();
    assert!(
        matches!(
            err.as_inner(),
            crate::valid::ValidationError::EntryPoint {
                source: crate::valid::EntryPointError::Function(FunctionError::InvalidAtomic(_)),
                ..
            }
        ) && format!("{err:?}").contains("ResultTypeMismatch"),
        "unexpected error: {err:?}"
    );

    // Unpopulated AtomicResult (not attached to any statement) is rejected
    let mut module = build_module(spec_u32, AtomicFunction::Add, false);
    let u32_ty = module.types.insert(
        Type {
            name: None,
            inner: TypeInner::Scalar(Scalar::U32),
        },
        Span::UNDEFINED,
    );
    module.entry_points[0].function.expressions.append(
        Expression::AtomicResult {
            ty: u32_ty,
            comparison: false,
        },
        Span::UNDEFINED,
    );
    let err = validate_with(&module, Capabilities::TEXTURE_ATOMIC).unwrap_err();
    assert!(
        matches!(
            err.as_inner(),
            crate::valid::ValidationError::EntryPoint {
                source: crate::valid::EntryPointError::Function(
                    FunctionError::UnvisitedExpression(_)
                ),
                ..
            }
        ),
        "unexpected error: {err:?}"
    );

    // comparison: true on AtomicResult rejected
    let mut module = build_module(spec_u32, AtomicFunction::Add, true);
    for (_, expr) in module.entry_points[0].function.expressions.iter_mut() {
        if let Expression::AtomicResult {
            ref mut comparison, ..
        } = *expr
        {
            *comparison = true;
        }
    }
    let err = validate_with(&module, Capabilities::TEXTURE_ATOMIC).unwrap_err();
    assert!(
        matches!(
            err.as_inner(),
            crate::valid::ValidationError::EntryPoint {
                source: crate::valid::EntryPointError::Function(FunctionError::InvalidAtomic(_)),
                ..
            }
        ) && format!("{err:?}").contains("ResultExpressionExchange"),
        "unexpected error: {err:?}"
    );

    // Non-AtomicResult expression used as result rejected
    let mut module = build_module(spec_u32, AtomicFunction::Add, false);
    {
        let fun = &mut module.entry_points[0].function;
        let lit_handle = fun
            .expressions
            .iter()
            .find_map(|(h, e)| matches!(e, Expression::Literal(Literal::U32(1))).then_some(h))
            .unwrap();
        for stmt in fun.body.iter_mut() {
            if let Statement::ImageAtomic { ref mut result, .. } = *stmt {
                *result = Some(lit_handle);
            }
        }
    }
    let err = validate_with(&module, Capabilities::TEXTURE_ATOMIC).unwrap_err();
    assert!(
        matches!(
            err.as_inner(),
            crate::valid::ValidationError::EntryPoint {
                source: crate::valid::EntryPointError::Function(FunctionError::InvalidAtomic(_)),
                ..
            }
        ) && format!("{err:?}").contains("InvalidResultExpression"),
        "unexpected error: {err:?}"
    );

    // AtomicResult covered by Emit is rejected
    let mut module = build_module(spec_u32, AtomicFunction::Add, true);
    {
        let fun = &mut module.entry_points[0].function;
        let res_handle = fun
            .expressions
            .iter()
            .find_map(|(h, e)| matches!(e, Expression::AtomicResult { .. }).then_some(h))
            .unwrap();
        fun.body.push(
            Statement::Emit(crate::Range::new_from_bounds(res_handle, res_handle)),
            Span::UNDEFINED,
        );
    }
    let err = validate_with(&module, Capabilities::TEXTURE_ATOMIC).unwrap_err();
    assert!(matches!(
        err.as_inner(),
        crate::valid::ValidationError::EntryPoint {
            source: crate::valid::EntryPointError::Function(FunctionError::EmitResult(_)),
            ..
        }
    ));

    // Duplicate population of the same AtomicResult is rejected
    let mut module = build_module(spec_u32, AtomicFunction::Add, true);
    {
        let fun = &mut module.entry_points[0].function;
        let dup = fun
            .body
            .iter()
            .find(|s| matches!(s, Statement::ImageAtomic { .. }))
            .unwrap()
            .clone();
        fun.body.push(dup, Span::UNDEFINED);
    }
    let err = validate_with(&module, Capabilities::TEXTURE_ATOMIC).unwrap_err();
    assert!(
        matches!(
            err.as_inner(),
            crate::valid::ValidationError::EntryPoint {
                source: crate::valid::EntryPointError::Function(FunctionError::InvalidAtomic(_)),
                ..
            }
        ) && format!("{err:?}").contains("ResultAlreadyPopulated"),
        "unexpected error: {err:?}"
    );

    // R64Uint with result is rejected (64-bit Metal texture atomics return void); without result succeeds
    let spec_u64 = ImageSpec {
        format: StorageFormat::R64Uint,
        dim: ImageDimension::D2,
        arrayed: false,
    };
    let caps_u64 = Capabilities::TEXTURE_INT64_ATOMIC | Capabilities::SHADER_INT64;
    let module_u64_none = build_module(spec_u64, AtomicFunction::Min, false);
    validate_with(&module_u64_none, caps_u64).expect("R64Uint Min without result should validate");
    let module_u64_some = build_module(spec_u64, AtomicFunction::Min, true);
    let err = validate_with(&module_u64_some, caps_u64).unwrap_err();
    assert!(matches!(
        err.as_inner(),
        crate::valid::ValidationError::EntryPoint {
            source: crate::valid::EntryPointError::Function(
                FunctionError::InvalidImageAtomicFunction(AtomicFunction::Min)
            ),
            ..
        }
    ));
}

#[test]
fn image_atomic_result_survives_compaction() {
    let spec = ImageSpec {
        format: StorageFormat::R32Uint,
        dim: ImageDimension::D2,
        arrayed: true,
    };
    let mut module = build_module(spec, AtomicFunction::InclusiveOr, true);
    // Insert a dead expression so compaction renumbers handles.
    let _dead = module.entry_points[0]
        .function
        .expressions
        .append(Expression::Literal(Literal::U32(999)), Span::UNDEFINED);

    compact::compact(&mut module, compact::KeepUnused::No);
    let info = validate_with(&module, Capabilities::TEXTURE_ATOMIC)
        .expect("compacted module must validate");
    let spv_words = write_spv(&module, &info);
    check_spv_image_atomic(&spv_words, spirv::Op::AtomicOr, true);
    assert!(write_hlsl(&module, &info).contains("InterlockedOr("));
    assert!(write_msl(&module, &info).contains(".atomic_fetch_or("));
    assert!(write_glsl(&module, &info).contains("imageAtomicOr("));
}

#[cfg(feature = "glsl-in")]
#[test]
fn glsl_frontend_image_atomic_keeps_result_none() {
    let src = r#"
        #version 450
        layout(local_size_x = 1) in;
        layout(r32ui, binding = 0) uniform uimage2D img;
        layout(std430, binding = 1) buffer Out { uint val; } out_buf;
        void main() {
            ivec2 p = ivec2(gl_GlobalInvocationID.xy);
            out_buf.val = imageAtomicOr(img, p, 4u);
        }
    "#;
    let module = crate::front::glsl::Frontend::default()
        .parse(
            &crate::front::glsl::Options::from(ShaderStage::Compute),
            src,
        )
        .expect("GLSL parse failed");
    let info = validate_with(&module, Capabilities::TEXTURE_ATOMIC).expect("validation failed");

    let mut none_count = 0;
    for (_, f) in module.functions.iter() {
        for stmt in f.body.iter() {
            if let Statement::ImageAtomic { result: None, .. } = *stmt {
                none_count += 1;
            }
        }
    }
    assert_eq!(none_count, 1);
    assert!(write_wgsl(&module, &info)
        .expect("WGSL output must still succeed for naga GLSL frontend")
        .contains("textureAtomicOr("));
}
