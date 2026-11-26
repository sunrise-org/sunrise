use alloc::{string::ToString, vec::Vec};

use crate::{
    back::spv::{write_vec, Options, WriterFlags},
    valid::{Capabilities, ValidationFlags, Validator},
    BinaryOperator, EntryPoint, Expression, Function, GlobalVariable, Literal, Module, Scalar,
    ShaderStage, Span, Statement, Type, TypeInner, VectorSize,
};

struct SpvInst {
    op: u16,
}

fn parse_spv(words: &[u32]) -> Vec<SpvInst> {
    assert!(words.len() >= 5, "SPIR-V binary too short");
    assert_eq!(words[0], spirv::MAGIC_NUMBER);
    let mut insts = Vec::new();
    let mut i = 5;
    while i < words.len() {
        let word_count = (words[i] >> 16) as usize;
        let op = (words[i] & 0xffff) as u16;
        assert!(word_count >= 1 && i + word_count <= words.len());
        insts.push(SpvInst { op });
        i += word_count;
    }
    insts
}

fn compile_spv(module: &Module, lang_version: (u8, u8)) -> Vec<u32> {
    let mut validator = Validator::new(ValidationFlags::all(), Capabilities::all());
    let info = validator.validate(module).expect("module should validate");
    let options = Options {
        lang_version,
        flags: WriterFlags::empty(),
        ..Options::default()
    };
    write_vec(module, &info, &options, None).expect("SPIR-V write should succeed")
}

#[test]
fn float_not_equal_uses_unordered_op() {
    let mut module = Module::default();
    let f32_ty = module.types.insert(
        Type {
            name: None,
            inner: TypeInner::Scalar(Scalar::F32),
        },
        Span::UNDEFINED,
    );
    let vec4f_ty = module.types.insert(
        Type {
            name: None,
            inner: TypeInner::Vector {
                size: VectorSize::Quad,
                scalar: Scalar::F32,
            },
        },
        Span::UNDEFINED,
    );
    let u32_ty = module.types.insert(
        Type {
            name: None,
            inner: TypeInner::Scalar(Scalar::U32),
        },
        Span::UNDEFINED,
    );
    let out_var = module.global_variables.append(
        GlobalVariable {
            name: Some("out_buf".to_string()),
            space: crate::AddressSpace::Storage {
                access: crate::StorageAccess::LOAD | crate::StorageAccess::STORE,
            },
            binding: Some(crate::ResourceBinding {
                group: 0,
                binding: 0,
            }),
            ty: u32_ty,
            init: None,
            memory_decorations: crate::MemoryDecorations::empty(),
        },
        Span::UNDEFINED,
    );

    let mut func = Function {
        name: Some("main".to_string()),
        ..Function::default()
    };
    let a = func
        .expressions
        .append(Expression::ZeroValue(f32_ty), Span::UNDEFINED);
    let b = func
        .expressions
        .append(Expression::Literal(Literal::F32(1.0)), Span::UNDEFINED);
    let va = func
        .expressions
        .append(Expression::ZeroValue(vec4f_ty), Span::UNDEFINED);
    let vb = func.expressions.append(
        Expression::Splat {
            size: VectorSize::Quad,
            value: b,
        },
        Span::UNDEFINED,
    );

    let one = func
        .expressions
        .append(Expression::Literal(Literal::U32(1)), Span::UNDEFINED);
    let zero = func
        .expressions
        .append(Expression::Literal(Literal::U32(0)), Span::UNDEFINED);
    let ptr = func
        .expressions
        .append(Expression::GlobalVariable(out_var), Span::UNDEFINED);

    let ops = [
        BinaryOperator::Equal,
        BinaryOperator::NotEqual,
        BinaryOperator::Less,
        BinaryOperator::LessEqual,
        BinaryOperator::Greater,
        BinaryOperator::GreaterEqual,
    ];
    let mut scalar_cmps = Vec::new();
    let mut vec_cmps = Vec::new();
    for op in ops {
        let sc = func.expressions.append(
            Expression::Binary {
                op,
                left: a,
                right: b,
            },
            Span::UNDEFINED,
        );
        scalar_cmps.push(sc);
        let vc = func.expressions.append(
            Expression::Binary {
                op,
                left: va,
                right: vb,
            },
            Span::UNDEFINED,
        );
        vec_cmps.push(vc);
    }

    let first_emit = scalar_cmps[0];
    let mut acc = scalar_cmps[0];
    for &c in &scalar_cmps[1..] {
        acc = func.expressions.append(
            Expression::Binary {
                op: BinaryOperator::LogicalOr,
                left: acc,
                right: c,
            },
            Span::UNDEFINED,
        );
    }
    for &vc in &vec_cmps {
        let any_vc = func.expressions.append(
            Expression::Relational {
                fun: crate::RelationalFunction::Any,
                argument: vc,
            },
            Span::UNDEFINED,
        );
        acc = func.expressions.append(
            Expression::Binary {
                op: BinaryOperator::LogicalOr,
                left: acc,
                right: any_vc,
            },
            Span::UNDEFINED,
        );
    }
    let sel = func.expressions.append(
        Expression::Select {
            condition: acc,
            accept: one,
            reject: zero,
        },
        Span::UNDEFINED,
    );
    func.body.push(
        Statement::Emit(crate::Range::new_from_bounds(first_emit, sel)),
        Span::UNDEFINED,
    );
    func.body.push(
        Statement::Store {
            pointer: ptr,
            value: sel,
        },
        Span::UNDEFINED,
    );

    module.entry_points.push(EntryPoint {
        name: "main".to_string(),
        stage: ShaderStage::Compute,
        function: func,
        early_depth_test: None,
        workgroup_size: [1, 1, 1],
        workgroup_size_overrides: None,
        mesh_info: None,
        task_payload: None,
        incoming_ray_payload: None,
    });

    let words = compile_spv(&module, (1, 6));
    let insts = parse_spv(&words);
    let count = |op: spirv::Op| insts.iter().filter(|i| i.op == op as u16).count();

    assert_eq!(count(spirv::Op::FOrdNotEqual), 0);
    assert_eq!(count(spirv::Op::FUnordNotEqual), 2);
    assert_eq!(count(spirv::Op::FOrdEqual), 2);
    assert_eq!(count(spirv::Op::FOrdLessThan), 2);
    assert_eq!(count(spirv::Op::FOrdLessThanEqual), 2);
    assert_eq!(count(spirv::Op::FOrdGreaterThan), 2);
    assert_eq!(count(spirv::Op::FOrdGreaterThanEqual), 2);
}
