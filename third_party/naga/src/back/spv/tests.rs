use alloc::{string::ToString, vec, vec::Vec};

use crate::{
    back::spv::{write_vec, Options, WriterFlags},
    valid::{Capabilities, ValidationFlags, Validator},
    BinaryOperator, Block as IrBlock, EntryPoint, Expression, FastHashMap, FastHashSet, Function,
    GlobalVariable, Literal, LocalVariable, Module, Scalar, ShaderStage, Span, Statement,
    StructMember, SwitchCase, SwitchValue, Type, TypeInner, VectorSize,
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

/// Checks that no `Function`, `Private`, or `Workgroup` variable points to a
/// type (recursively) carrying `ArrayStride`, `Offset`, `ColMajor`, or `MatrixStride`.
fn assert_no_explicit_layout_on_non_buffer_vars(words: &[u32]) {
    let insts = parse_spv(words);
    let mut ptr_to_pointee: FastHashMap<u32, (u32, u32)> = FastHashMap::default();
    let mut composite_children: FastHashMap<u32, Vec<u32>> = FastHashMap::default();
    let mut explicit_decorated: FastHashSet<u32> = FastHashSet::default();

    for inst in &insts {
        match inst.op {
            op if op == spirv::Op::TypePointer as u16 => {
                // ResultId, StorageClass, Type
                ptr_to_pointee.insert(inst.operands[0], (inst.operands[1], inst.operands[2]));
            }
            op if op == spirv::Op::TypeArray as u16 || op == spirv::Op::TypeRuntimeArray as u16 => {
                composite_children.insert(inst.operands[0], vec![inst.operands[1]]);
            }
            op if op == spirv::Op::TypeStruct as u16 => {
                composite_children.insert(inst.operands[0], inst.operands[1..].to_vec());
            }
            op if op == spirv::Op::Decorate as u16 => {
                let target = inst.operands[0];
                let deco = inst.operands[1];
                if deco == spirv::Decoration::ArrayStride as u32
                    || deco == spirv::Decoration::Block as u32
                {
                    explicit_decorated.insert(target);
                }
            }
            op if op == spirv::Op::MemberDecorate as u16 => {
                let target = inst.operands[0];
                let deco = inst.operands[2];
                if deco == spirv::Decoration::Offset as u32
                    || deco == spirv::Decoration::ColMajor as u32
                    || deco == spirv::Decoration::RowMajor as u32
                    || deco == spirv::Decoration::MatrixStride as u32
                {
                    explicit_decorated.insert(target);
                }
            }
            _ => {}
        }
    }

    let forbidden_classes = [
        spirv::StorageClass::Function as u32,
        spirv::StorageClass::Private as u32,
        spirv::StorageClass::Workgroup as u32,
    ];

    for inst in &insts {
        if inst.op == spirv::Op::Variable as u16 {
            let ptr_ty = inst.operands[0];
            let storage_class = inst.operands[2];
            if forbidden_classes.contains(&storage_class) {
                let (_, root_ty) = ptr_to_pointee[&ptr_ty];
                let mut stack = vec![root_ty];
                let mut seen = FastHashSet::default();
                while let Some(ty) = stack.pop() {
                    if !seen.insert(ty) {
                        continue;
                    }
                    assert!(
                        !explicit_decorated.contains(&ty),
                        "type %{ty} used by storage class {storage_class} variable has forbidden explicit layout decoration"
                    );
                    if let Some(children) = composite_children.get(&ty) {
                        stack.extend(children.iter().copied());
                    }
                }
            }
        }
    }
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

#[test]
fn local_private_workgroup_aggregates_omit_explicit_layout_decorations() {
    let mut module = Module::default();
    let f32_ty = module.types.insert(
        Type {
            name: None,
            inner: TypeInner::Scalar(Scalar::F32),
        },
        Span::UNDEFINED,
    );
    let mat2x2_ty = module.types.insert(
        Type {
            name: None,
            inner: TypeInner::Matrix {
                columns: VectorSize::Bi,
                rows: VectorSize::Bi,
                scalar: Scalar::F32,
            },
        },
        Span::UNDEFINED,
    );
    let arr_ty = module.types.insert(
        Type {
            name: None,
            inner: TypeInner::Array {
                base: f32_ty,
                size: crate::ArraySize::Constant(core::num::NonZeroU32::new(4).unwrap()),
                stride: 4,
            },
        },
        Span::UNDEFINED,
    );
    let struct_ty = module.types.insert(
        Type {
            name: Some("LocalOnly".to_string()),
            inner: TypeInner::Struct {
                members: vec![
                    StructMember {
                        name: Some("m".to_string()),
                        ty: mat2x2_ty,
                        binding: None,
                        offset: 0,
                    },
                    StructMember {
                        name: Some("a".to_string()),
                        ty: arr_ty,
                        binding: None,
                        offset: 16,
                    },
                ],
                span: 32,
            },
        },
        Span::UNDEFINED,
    );

    let priv_var = module.global_variables.append(
        GlobalVariable {
            name: Some("p".to_string()),
            space: crate::AddressSpace::Private,
            binding: None,
            ty: struct_ty,
            init: None,
            memory_decorations: crate::MemoryDecorations::empty(),
        },
        Span::UNDEFINED,
    );
    let wg_var = module.global_variables.append(
        GlobalVariable {
            name: Some("wg".to_string()),
            space: crate::AddressSpace::WorkGroup,
            binding: None,
            ty: arr_ty,
            init: None,
            memory_decorations: crate::MemoryDecorations::empty(),
        },
        Span::UNDEFINED,
    );

    let mut func = Function {
        name: Some("main".to_string()),
        ..Function::default()
    };
    let loc_var = func.local_variables.append(
        LocalVariable {
            name: Some("loc".to_string()),
            ty: struct_ty,
            init: None,
        },
        Span::UNDEFINED,
    );
    let p_ptr = func
        .expressions
        .append(Expression::GlobalVariable(priv_var), Span::UNDEFINED);
    let w_ptr = func
        .expressions
        .append(Expression::GlobalVariable(wg_var), Span::UNDEFINED);
    let l_ptr = func
        .expressions
        .append(Expression::LocalVariable(loc_var), Span::UNDEFINED);
    let p_val = func
        .expressions
        .append(Expression::Load { pointer: p_ptr }, Span::UNDEFINED);
    let w0_ptr = func.expressions.append(
        Expression::AccessIndex {
            base: w_ptr,
            index: 0,
        },
        Span::UNDEFINED,
    );
    let one = func
        .expressions
        .append(Expression::Literal(Literal::F32(1.0)), Span::UNDEFINED);
    func.body.push(
        Statement::Emit(crate::Range::new_from_bounds(p_val, w0_ptr)),
        Span::UNDEFINED,
    );
    func.body.push(
        Statement::Store {
            pointer: l_ptr,
            value: p_val,
        },
        Span::UNDEFINED,
    );
    func.body.push(
        Statement::Store {
            pointer: w0_ptr,
            value: one,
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
    assert_no_explicit_layout_on_non_buffer_vars(&words);
    let insts = parse_spv(&words);
    assert_eq!(
        insts
            .iter()
            .filter(|i| i.op == spirv::Op::CopyLogical as u16)
            .count(),
        0
    );
}

#[cfg(feature = "wgsl-in")]
#[test]
fn dual_use_aggregates_split_types_and_convert_across_versions() {
    let wgsl = r#"
        struct Inner {
            m: mat2x2<f32>,
            vals: array<vec4<f32>, 2>,
        }

        struct Outer {
            inner: Inner,
            tag: u32,
        }

        @group(0) @binding(0) var<storage, read_write> sbuf: array<Outer, 2>;
        @group(0) @binding(1) var<uniform> ubuf: Inner;
        var<workgroup> wg_outer: Outer;
        var<private> priv_arr: array<vec4<f32>, 2>;

        @compute @workgroup_size(1)
        fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
            var local_outer: Outer = sbuf[gid.x];
            let u_copy: Inner = ubuf;
            local_outer.inner = u_copy;
            priv_arr = u_copy.vals;
            wg_outer = local_outer;
            sbuf[1] = wg_outer;
        }
    "#;

    let module = crate::front::wgsl::parse_str(wgsl).expect("WGSL should parse");

    // SPIR-V 1.6 should use OpCopyLogical.
    let words_16 = compile_spv(&module, (1, 6));
    assert_no_explicit_layout_on_non_buffer_vars(&words_16);
    let insts_16 = parse_spv(&words_16);
    assert!(
        insts_16
            .iter()
            .any(|i| i.op == spirv::Op::CopyLogical as u16),
        "SPIR-V 1.6 should emit OpCopyLogical for dual-use buffer loads/stores"
    );

    // SPIR-V 1.3 must not emit OpCopyLogical (uses member-wise conversion helper).
    let words_13 = compile_spv(&module, (1, 3));
    assert_no_explicit_layout_on_non_buffer_vars(&words_13);
    let insts_13 = parse_spv(&words_13);
    assert!(
        !insts_13
            .iter()
            .any(|i| i.op == spirv::Op::CopyLogical as u16),
        "SPIR-V 1.3 must not emit OpCopyLogical"
    );

    // Also test ReadZeroSkipWrite bounds checking on dual-use dynamic index loads/stores.
    let mut validator = Validator::new(ValidationFlags::all(), Capabilities::all());
    let info = validator.validate(&module).expect("module should validate");
    let rzsw_opts = Options {
        lang_version: (1, 6),
        flags: WriterFlags::empty(),
        bounds_check_policies: crate::proc::BoundsCheckPolicies {
            index: crate::proc::BoundsCheckPolicy::ReadZeroSkipWrite,
            buffer: crate::proc::BoundsCheckPolicy::ReadZeroSkipWrite,
            ..crate::proc::BoundsCheckPolicies::default()
        },
        ..Options::default()
    };
    let words_rzsw =
        write_vec(&module, &info, &rzsw_opts, None).expect("RZSW write should succeed");
    assert_no_explicit_layout_on_non_buffer_vars(&words_rzsw);
}

#[cfg(feature = "wgsl-in")]
#[test]
fn buffer_only_struct_emits_no_duplicate_type() {
    let wgsl = r#"
        struct BufOnly {
            a: f32,
            b: array<vec4<f32>, 4>,
        }
        @group(0) @binding(0) var<storage, read_write> buf: BufOnly;

        @compute @workgroup_size(1)
        fn main() {
            buf.a = buf.b[0].x;
        }
    "#;

    let module = crate::front::wgsl::parse_str(wgsl).expect("WGSL should parse");
    let words = compile_spv(&module, (1, 6));
    assert_no_explicit_layout_on_non_buffer_vars(&words);
    let insts = parse_spv(&words);
    // Exactly 2 OpTypeStruct: BufOnly + the Block wrapper struct, and 1 OpTypeArray.
    let struct_count = insts
        .iter()
        .filter(|i| i.op == spirv::Op::TypeStruct as u16)
        .count();
    let array_count = insts
        .iter()
        .filter(|i| i.op == spirv::Op::TypeArray as u16)
        .count();
    assert_eq!(struct_count, 2);
    assert_eq!(array_count, 1);
    assert_eq!(
        insts
            .iter()
            .filter(|i| i.op == spirv::Op::CopyLogical as u16)
            .count(),
        0
    );
}

#[cfg(feature = "wgsl-in")]
#[test]
fn std140_compat_nested_struct_matcx2() {
    let wgsl = r#"
        struct Inner {
            p: f32,
            m2: mat2x2<f32>,
            m32: mat3x2<f32>,
            q: f32,
        }
        struct Outer {
            head: f32,
            @align(16) inner: Inner,
            @align(16) m42: mat4x2<f32>,
            tail: f32,
        }
        struct UboNested {
            top_m2: mat2x2<f32>,
            @align(16) outer: Outer,
            @align(16) end_tag: f32,
        }

        @group(0) @binding(0) var<uniform> u: UboNested;
        @group(0) @binding(1) var<storage, read_write> out: vec4<f32>;

        @compute @workgroup_size(1)
        fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
            let c = gid.x;
            let r = gid.y;
            let dyn_sum = u.outer.inner.m2[c][r]
                + u.outer.inner.m32[c][r]
                + u.outer.m42[c][r];
            let static_sum = u.outer.inner.m2[1][0]
                + u.outer.inner.m32[2][1]
                + u.outer.m42[3][1];
            let whole_inner: Inner = u.outer.inner;
            let whole_outer: Outer = u.outer;
            let whole_ubo: UboNested = u;
            out = vec4<f32>(
                dyn_sum,
                static_sum,
                whole_inner.m2[1].y + whole_outer.m42[3].x,
                whole_ubo.outer.inner.m32[2].x + whole_ubo.end_tag,
            );
        }
    "#;

    let module = crate::front::wgsl::parse_str(wgsl).expect("WGSL should parse");
    let words = compile_spv(&module, (1, 6));
    assert_no_explicit_layout_on_non_buffer_vars(&words);

    // Every struct reachable from the Uniform OpVariable must have decomposed
    // all 2-row matrices (no OpTypeMatrix with 2-component column vector).
    let insts = parse_spv(&words);
    let mut ptr_to_pointee: FastHashMap<u32, u32> = FastHashMap::default();
    let mut composite_children: FastHashMap<u32, Vec<u32>> = FastHashMap::default();
    let mut vec_lengths: FastHashMap<u32, u32> = FastHashMap::default();
    let mut mat_col_ty: FastHashMap<u32, u32> = FastHashMap::default();

    for inst in &insts {
        match inst.op {
            op if op == spirv::Op::TypePointer as u16 => {
                ptr_to_pointee.insert(inst.operands[0], inst.operands[2]);
            }
            op if op == spirv::Op::TypeStruct as u16 => {
                composite_children.insert(inst.operands[0], inst.operands[1..].to_vec());
            }
            op if op == spirv::Op::TypeArray as u16 => {
                composite_children.insert(inst.operands[0], vec![inst.operands[1]]);
            }
            op if op == spirv::Op::TypeVector as u16 => {
                vec_lengths.insert(inst.operands[0], inst.operands[2]);
            }
            op if op == spirv::Op::TypeMatrix as u16 => {
                mat_col_ty.insert(inst.operands[0], inst.operands[1]);
            }
            _ => {}
        }
    }

    let mut uniform_vars = 0usize;
    for inst in &insts {
        if inst.op == spirv::Op::Variable as u16
            && inst.operands[2] == spirv::StorageClass::Uniform as u32
        {
            uniform_vars += 1;
            let mut stack = vec![ptr_to_pointee[&inst.operands[0]]];
            let mut seen = FastHashSet::default();
            while let Some(ty) = stack.pop() {
                if !seen.insert(ty) {
                    continue;
                }
                if let Some(&col_ty) = mat_col_ty.get(&ty) {
                    assert_ne!(
                        vec_lengths.get(&col_ty).copied(),
                        Some(2),
                        "Uniform buffer type tree still contains raw 2-row OpTypeMatrix %{ty}"
                    );
                }
                if let Some(children) = composite_children.get(&ty) {
                    stack.extend(children.iter().copied());
                }
            }
        }
    }
    assert_eq!(uniform_vars, 1);
}
