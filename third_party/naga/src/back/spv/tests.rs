use alloc::{string::ToString, vec, vec::Vec};

use crate::{
    back::spv::{write_vec, Options, WriterFlags},
    valid::{Capabilities, ValidationFlags, Validator},
    BinaryOperator, Block as IrBlock, EntryPoint, Expression, FastHashMap, Function,
    GlobalVariable, Literal, LocalVariable, Module, Scalar, ShaderStage, Span, Statement,
    SwitchCase, SwitchValue, Type, TypeInner, VectorSize,
};

struct SpvInst<'a> {
    op: u16,
    operands: &'a [u32],
}

fn parse_spv(words: &[u32]) -> Vec<SpvInst<'_>> {
    assert!(words.len() >= 5, "SPIR-V binary too short");
    assert_eq!(words[0], spirv::MAGIC_NUMBER);
    let mut insts = Vec::new();
    let mut i = 5;
    while i < words.len() {
        let word_count = (words[i] >> 16) as usize;
        let op = (words[i] & 0xffff) as u16;
        assert!(word_count >= 1 && i + word_count <= words.len());
        insts.push(SpvInst {
            op,
            operands: &words[i + 1..i + word_count],
        });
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

#[test]
fn switch_empty_fallthrough_before_nonempty_fallthrough_has_no_back_edge() {
    let mut module = Module::default();
    let i32_ty = module.types.insert(
        Type {
            name: None,
            inner: TypeInner::Scalar(Scalar::I32),
        },
        Span::UNDEFINED,
    );
    let buf_var = module.global_variables.append(
        GlobalVariable {
            name: Some("buf".to_string()),
            space: crate::AddressSpace::Storage {
                access: crate::StorageAccess::LOAD | crate::StorageAccess::STORE,
            },
            binding: Some(crate::ResourceBinding {
                group: 0,
                binding: 0,
            }),
            ty: i32_ty,
            init: None,
            memory_decorations: crate::MemoryDecorations::empty(),
        },
        Span::UNDEFINED,
    );

    let mut func = Function {
        name: Some("main".to_string()),
        ..Function::default()
    };
    let acc_var = func.local_variables.append(
        LocalVariable {
            name: Some("acc".to_string()),
            ty: i32_ty,
            init: None,
        },
        Span::UNDEFINED,
    );
    let buf_ptr = func
        .expressions
        .append(Expression::GlobalVariable(buf_var), Span::UNDEFINED);
    let acc_ptr = func
        .expressions
        .append(Expression::LocalVariable(acc_var), Span::UNDEFINED);
    let selector = func
        .expressions
        .append(Expression::Load { pointer: buf_ptr }, Span::UNDEFINED);
    let c10 = func
        .expressions
        .append(Expression::Literal(Literal::I32(10)), Span::UNDEFINED);
    let c20 = func
        .expressions
        .append(Expression::Literal(Literal::I32(20)), Span::UNDEFINED);
    let c30 = func
        .expressions
        .append(Expression::Literal(Literal::I32(30)), Span::UNDEFINED);
    let final_acc = func
        .expressions
        .append(Expression::Load { pointer: acc_ptr }, Span::UNDEFINED);

    func.body.push(
        Statement::Emit(crate::Range::new_from_bounds(selector, selector)),
        Span::UNDEFINED,
    );

    // Two empty fall-through cases (0, 1), then a non-empty fall-through case (2),
    // then another non-empty fall-through case (3), then default.
    let mut body2 = IrBlock::new();
    body2.push(
        Statement::Store {
            pointer: acc_ptr,
            value: c10,
        },
        Span::UNDEFINED,
    );
    let mut body3 = IrBlock::new();
    body3.push(
        Statement::Store {
            pointer: acc_ptr,
            value: c20,
        },
        Span::UNDEFINED,
    );
    let mut body_default = IrBlock::new();
    body_default.push(
        Statement::Store {
            pointer: acc_ptr,
            value: c30,
        },
        Span::UNDEFINED,
    );

    func.body.push(
        Statement::Switch {
            selector,
            cases: vec![
                SwitchCase {
                    value: SwitchValue::I32(0),
                    body: IrBlock::new(),
                    fall_through: true,
                },
                SwitchCase {
                    value: SwitchValue::I32(1),
                    body: IrBlock::new(),
                    fall_through: true,
                },
                SwitchCase {
                    value: SwitchValue::I32(2),
                    body: body2,
                    fall_through: true,
                },
                SwitchCase {
                    value: SwitchValue::I32(3),
                    body: body3,
                    fall_through: true,
                },
                SwitchCase {
                    value: SwitchValue::Default,
                    body: body_default,
                    fall_through: false,
                },
            ],
        },
        Span::UNDEFINED,
    );
    func.body.push(
        Statement::Emit(crate::Range::new_from_bounds(final_acc, final_acc)),
        Span::UNDEFINED,
    );
    func.body.push(
        Statement::Store {
            pointer: buf_ptr,
            value: final_acc,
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

    // Record block order inside the function and assert every OpBranch targets a later block.
    let mut label_order: FastHashMap<u32, usize> = FastHashMap::default();
    let mut block_branches: Vec<(u32, u32)> = Vec::new();
    let mut current_label: Option<u32> = None;
    let mut switch_seen = false;
    for inst in &insts {
        if inst.op == spirv::Op::Label as u16 {
            let lbl = inst.operands[0];
            let idx = label_order.len();
            label_order.insert(lbl, idx);
            current_label = Some(lbl);
        } else if inst.op == spirv::Op::Switch as u16 {
            switch_seen = true;
        } else if inst.op == spirv::Op::Branch as u16 {
            let from = current_label.expect("branch inside block");
            let to = inst.operands[0];
            block_branches.push((from, to));
        }
    }
    assert!(switch_seen);
    for (from, to) in block_branches {
        assert!(
            label_order[&to] > label_order[&from],
            "switch emitted self-loop or backward branch from %{from} to %{to}"
        );
    }
}
