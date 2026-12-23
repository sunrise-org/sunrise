use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::ast::{AssignOp, BinaryOp, MemoryQual, ParamDir, UnaryOp};
use crate::hir::{
    BarrierMask, CallTarget, Coercion, DepthLayout, EntryBinding, GeomInputPrim, GeomOutputPrim,
    HirExprId, HirExprKind, HirFuncId, HirFunction, HirStmtId, HirStmtKind, ImageAtomicOp,
    ImageCoordCapture, ImageQueryKind, SampleLod, StageEntryInterface, SwitchCaseValue, TessOrder,
    TessPrim, TessSpacing, TypedStage,
};
use crate::hir_walk::{HirStmtChild, for_each_expr_child, for_each_stmt_child_item};
use crate::span::Span;
use crate::stage::{ExtensionBehavior, Profile};
use crate::sym::{BuiltinFn, BuiltinVar, ConstValue, Symbol, SymbolId, SymbolKind};
use crate::types::{
    ArraySize, ImageDim, ImageFormat, Interpolation, LayoutRule, SampledKind, Sampling, ScalarTy,
    StorageAccess, StructDef, Type, TypeArena, TypeId,
};

const MAX_TYPE_DEPTH: usize = 128;
const MAX_PRINT_DEPTH: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintOptions {
    pub include_source_locations: bool,
    pub include_overload_signatures: bool,
    pub include_layout_comments: bool,
}

impl Default for PrintOptions {
    fn default() -> Self {
        Self {
            include_source_locations: true,
            include_overload_signatures: true,
            include_layout_comments: true,
        }
    }
}

pub fn format_typed_stage(stage: &TypedStage) -> String {
    format_typed_stage_with_options(stage, &PrintOptions::default())
}

pub fn format_typed_stage_with_options(stage: &TypedStage, opts: &PrintOptions) -> String {
    let printer = HirPrinter::new(stage, opts);
    printer.print_stage()
}

pub fn format_entry_interface(iface: &StageEntryInterface, types: &TypeArena) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "// === Entry Interface: {} ===", iface.entry_name);
    if iface.workgroup_size != [0, 0, 0] {
        let _ = writeln!(
            out,
            "// workgroup_size: [{}, {}, {}]",
            iface.workgroup_size[0], iface.workgroup_size[1], iface.workgroup_size[2]
        );
    }
    if iface.early_depth_test {
        let _ = writeln!(out, "// early_depth_test: true");
    }
    if let Some(depth) = iface.depth_layout {
        let _ = writeln!(out, "// depth_layout: {}", depth_layout_name(depth));
    }
    for slot in &iface.inputs {
        let ty = format_standalone_type(types, slot.ty);
        let binding = format_entry_binding(slot.binding);
        let _ = writeln!(out, "//   in  {ty} {} @ {binding}", slot.name);
    }
    for slot in &iface.outputs {
        let ty = format_standalone_type(types, slot.ty);
        let binding = format_entry_binding(slot.binding);
        let _ = writeln!(out, "//   out {ty} {} @ {binding}", slot.name);
    }
    out
}

pub(crate) fn format_standalone_type(types: &TypeArena, id: TypeId) -> String {
    format_type_expr(types, id, 0)
}

fn format_entry_binding(binding: EntryBinding) -> String {
    match binding {
        EntryBinding::BuiltIn(bv) => format!("builtin({})", builtin_var_name(bv)),
        EntryBinding::Location {
            location,
            interp,
            sampling,
            second_blend_source,
        } => {
            let mut parts = vec![format!("location={location}")];
            if let Some(i) = interp {
                parts.push(interp_name(i).to_owned());
            }
            if let Some(s) = sampling {
                parts.push(sampling_name(s).to_owned());
            }
            if second_blend_source {
                parts.push("index=1".to_owned());
            }
            parts.join(", ")
        }
    }
}

struct RenderedExpr {
    text: String,
    prec: u8,
}

const PREC_SEQ: u8 = 1;
const PREC_ASSIGN: u8 = 2;
const PREC_TERNARY: u8 = 3;
const PREC_LOG_OR: u8 = 4;
const PREC_LOG_XOR: u8 = 5;
const PREC_LOG_AND: u8 = 6;
const PREC_BIT_OR: u8 = 7;
const PREC_BIT_XOR: u8 = 8;
const PREC_BIT_AND: u8 = 9;
const PREC_EQ: u8 = 10;
const PREC_REL: u8 = 11;
const PREC_SHIFT: u8 = 12;
const PREC_ADD: u8 = 13;
const PREC_MUL: u8 = 14;
const PREC_UNARY: u8 = 15;
const PREC_POSTFIX: u8 = 16;
const PREC_ATOM: u8 = 17;

struct HirPrinter<'a> {
    stage: &'a TypedStage,
    opts: &'a PrintOptions,
    unnamed_blocks: BTreeSet<SymbolId>,
    global_init_map: BTreeMap<SymbolId, HirExprId>,
    emitted_structs: Vec<TypeId>,
    forward_decl_funcs: BTreeSet<HirFuncId>,
}

impl<'a> HirPrinter<'a> {
    fn new(stage: &'a TypedStage, opts: &'a PrintOptions) -> Self {
        let mut unnamed_blocks = BTreeSet::new();
        for (_, sym) in stage.symbols.symbols.iter() {
            match &sym.kind {
                SymbolKind::UniformBlockMember { block, .. }
                | SymbolKind::StorageBlockMember { block, .. }
                | SymbolKind::InterfaceBlockMember { block, .. } => {
                    unnamed_blocks.insert(*block);
                }
                SymbolKind::Local
                | SymbolKind::Param { .. }
                | SymbolKind::GlobalPrivate
                | SymbolKind::UniformLoose
                | SymbolKind::UniformBlock { .. }
                | SymbolKind::StorageBlock { .. }
                | SymbolKind::CombinedSampler
                | SymbolKind::TextureHandle
                | SymbolKind::SamplerHandle
                | SymbolKind::StorageImage
                | SymbolKind::WorkgroupShared
                | SymbolKind::StageInput
                | SymbolKind::StageOutput
                | SymbolKind::Const(_)
                | SymbolKind::Builtin(_) => {}
            }
        }

        let mut global_init_map = BTreeMap::new();
        for &(sym_id, expr_id) in &stage.global_inits {
            global_init_map.entry(sym_id).or_insert(expr_id);
        }

        let emitted_structs = collect_named_structs_in_order(stage);
        let forward_decl_funcs = collect_forward_called_functions(stage);

        Self {
            stage,
            opts,
            unnamed_blocks,
            global_init_map,
            emitted_structs,
            forward_decl_funcs,
        }
    }

    fn print_stage(&self) -> String {
        let mut out = String::new();

        self.write_header(&mut out);

        for &ty_id in &self.emitted_structs {
            if let Some(Type::Struct(def)) = self.get_type(ty_id) {
                self.write_struct_definition(&mut out, def);
                out.push('\n');
            }
        }

        let mut attached_inits: BTreeSet<SymbolId> = BTreeSet::new();
        let mut any_global = false;
        for &sym_id in &self.stage.globals {
            any_global = true;
            self.write_global_decl(&mut out, sym_id, &mut attached_inits);
        }
        if any_global {
            out.push('\n');
        }

        let mut extra_inits = Vec::new();
        for &(sym_id, expr_id) in &self.stage.global_inits {
            if !attached_inits.contains(&sym_id) {
                extra_inits.push((sym_id, expr_id));
            }
        }
        if !extra_inits.is_empty() {
            for (sym_id, expr_id) in extra_inits {
                let name = self.format_symbol_ref(sym_id);
                let val = self.format_expr(expr_id);
                let _ = writeln!(out, "// global_init: {name} = {};", val.text);
            }
            out.push('\n');
        }

        if !self.forward_decl_funcs.is_empty() {
            for &fid in &self.forward_decl_funcs {
                if let Some(func) = self.get_func(fid) {
                    self.write_function_signature(&mut out, fid, func);
                    out.push_str(";\n");
                }
            }
            out.push('\n');
        }

        for (idx, (fid, func)) in self.stage.functions.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            self.write_function(&mut out, fid, func);
        }

        out
    }

    fn write_header(&self, out: &mut String) {
        let v = self.stage.version;
        let profile_suffix = match v.profile {
            Profile::Core => {
                if v.number >= 150 {
                    " core"
                } else {
                    ""
                }
            }
            Profile::Compatibility => {
                if v.number >= 150 {
                    " compatibility"
                } else {
                    ""
                }
            }
            Profile::Es => " es",
        };
        let _ = writeln!(out, "#version {}{profile_suffix}", v.number);

        for ext in &self.stage.extensions {
            let beh = match ext.behavior {
                ExtensionBehavior::Require => "require",
                ExtensionBehavior::Enable => "enable",
                ExtensionBehavior::Warn => "warn",
                ExtensionBehavior::Disable => "disable",
            };
            let _ = writeln!(out, "#extension {} : {beh}", ext.name);
        }

        if let Some(geom) = self.stage.geometry_layout {
            let in_p = match geom.input_prim {
                GeomInputPrim::Points => "points",
                GeomInputPrim::Lines => "lines",
                GeomInputPrim::LinesAdjacency => "lines_adjacency",
                GeomInputPrim::Triangles => "triangles",
                GeomInputPrim::TrianglesAdjacency => "triangles_adjacency",
            };
            let out_p = match geom.output_prim {
                GeomOutputPrim::Points => "points",
                GeomOutputPrim::LineStrip => "line_strip",
                GeomOutputPrim::TriangleStrip => "triangle_strip",
            };
            if geom.invocations > 1 {
                let _ = writeln!(
                    out,
                    "layout({in_p}, invocations = {}) in;",
                    geom.invocations
                );
            } else {
                let _ = writeln!(out, "layout({in_p}) in;");
            }
            let _ = writeln!(
                out,
                "layout({out_p}, max_vertices = {}) out;",
                geom.max_vertices
            );
        }

        if let Some(tcs) = self.stage.tess_control_layout {
            let _ = writeln!(out, "layout(vertices = {}) out;", tcs.vertices);
        }

        if let Some(tes) = self.stage.tess_eval_layout {
            let prim = match tes.prim {
                TessPrim::Triangles => "triangles",
                TessPrim::Quads => "quads",
                TessPrim::Isolines => "isolines",
            };
            let spacing = match tes.spacing {
                TessSpacing::Equal => "equal_spacing",
                TessSpacing::FractionalEven => "fractional_even_spacing",
                TessSpacing::FractionalOdd => "fractional_odd_spacing",
            };
            let order = match tes.order {
                TessOrder::Cw => "cw",
                TessOrder::Ccw => "ccw",
            };
            if tes.point_mode {
                let _ = writeln!(out, "layout({prim}, {spacing}, {order}, point_mode) in;");
            } else {
                let _ = writeln!(out, "layout({prim}, {spacing}, {order}) in;");
            }
        }

        if let Some(comp) = self.stage.compute_layout {
            let _ = writeln!(
                out,
                "layout(local_size_x = {}, local_size_y = {}, local_size_z = {}) in;",
                comp.local_size[0], comp.local_size[1], comp.local_size[2]
            );
        }

        if self.stage.early_fragment_tests {
            let _ = writeln!(out, "layout(early_fragment_tests) in;");
        }

        if let Some(depth) = self.stage.depth_layout {
            let _ = writeln!(
                out,
                "layout({}) out float gl_FragDepth;",
                depth_layout_name(depth)
            );
        }

        out.push('\n');
    }

    fn write_struct_definition(&self, out: &mut String, def: &StructDef) {
        let (name, is_anon) = match struct_glsl_name(def) {
            Some((n, anon)) => (n, anon),
            None => (def.name.as_deref().unwrap_or("<anon>").to_owned(), false),
        };
        if is_anon {
            out.push_str("/* synthetic anonymous struct */ ");
        }
        if self.opts.include_layout_comments && (def.size > 0 || def.align > 0) {
            let _ = writeln!(
                out,
                "struct {name} {{ // size = {}, align = {}",
                def.size, def.align
            );
        } else {
            let _ = writeln!(out, "struct {name} {{");
        }
        for field in &def.fields {
            self.write_struct_field(out, field, false);
        }
        out.push_str("};\n");
    }

    fn write_struct_field(
        &self,
        out: &mut String,
        field: &crate::types::StructFieldTy,
        is_block: bool,
    ) {
        out.push_str("    ");
        let mut layout_parts = Vec::new();
        if field.row_major {
            layout_parts.push("row_major".to_owned());
        }
        if let Some(loc) = field.location {
            layout_parts.push(format!("location = {loc}"));
        }
        if let Some(comp) = field.component {
            layout_parts.push(format!("component = {comp}"));
        }
        if !layout_parts.is_empty() {
            let _ = write!(out, "layout({}) ", layout_parts.join(", "));
        }
        if let Some(interp) = field.interp {
            let _ = write!(out, "{} ", interp_name(interp));
        }
        if let Some(sampling) = field.sampling
            && let Some(kw) = sampling_keyword(sampling)
        {
            let _ = write!(out, "{kw} ");
        }
        if field.is_atomic {
            out.push_str("/* atomic */ ");
        }
        let decl = self.format_var_decl(field.ty, &field.name);
        out.push_str(&decl);
        out.push(';');

        if self.opts.include_layout_comments && is_block {
            let mut notes = Vec::new();
            if let Some(off) = field.offset {
                notes.push(format!("offset = {off}"));
            }
            if let Some(stride) = field.matrix_stride {
                notes.push(format!("matrix_stride = {stride}"));
            }
            if !notes.is_empty() {
                let _ = write!(out, " // {}", notes.join(", "));
            }
        }
        out.push('\n');
    }

    fn write_global_decl(
        &self,
        out: &mut String,
        sym_id: SymbolId,
        attached_inits: &mut BTreeSet<SymbolId>,
    ) {
        let Some(sym) = self.get_symbol(sym_id) else {
            let _ = writeln!(out, "// <invalid:symbol#{}>;", sym_id.raw());
            return;
        };

        let synth_tag = if is_synthetic_symbol(sym) {
            "/* synthetic */ "
        } else {
            ""
        };

        match &sym.kind {
            SymbolKind::Builtin(bv) => {
                let ty = self.format_type(sym.ty);
                let _ = writeln!(out, "// builtin: {ty} {};", builtin_var_name(*bv));
            }
            SymbolKind::UniformBlockMember { block, field_index } => {
                let bname = self.format_symbol_ref(*block);
                let _ = writeln!(
                    out,
                    "// {synth_tag}uniform block member {} -> {bname}[field {field_index}]",
                    sym.name
                );
            }
            SymbolKind::StorageBlockMember { block, field_index } => {
                let bname = self.format_symbol_ref(*block);
                let _ = writeln!(
                    out,
                    "// {synth_tag}storage block member {} -> {bname}[field {field_index}]",
                    sym.name
                );
            }
            SymbolKind::InterfaceBlockMember { block, field_index } => {
                let bname = self.format_symbol_ref(*block);
                let _ = writeln!(
                    out,
                    "// {synth_tag}interface block member {} -> {bname}[field {field_index}]",
                    sym.name
                );
            }
            SymbolKind::UniformBlock { block_name } => {
                self.write_interface_block_decl(out, sym_id, sym, "uniform", block_name, synth_tag);
            }
            SymbolKind::StorageBlock { block_name } => {
                self.write_interface_block_decl(out, sym_id, sym, "buffer", block_name, synth_tag);
            }
            SymbolKind::StageInput => {
                if let Some(block_name) = self.interface_block_name(sym.ty) {
                    let kw = if sym.patch { "patch in" } else { "in" };
                    self.write_interface_block_decl(out, sym_id, sym, kw, block_name, synth_tag);
                } else {
                    self.write_plain_global(
                        out,
                        sym_id,
                        sym,
                        if sym.patch { "patch in" } else { "in" },
                        synth_tag,
                        attached_inits,
                    );
                }
            }
            SymbolKind::StageOutput => {
                if let Some(block_name) = self.interface_block_name(sym.ty) {
                    let kw = if sym.patch { "patch out" } else { "out" };
                    self.write_interface_block_decl(out, sym_id, sym, kw, block_name, synth_tag);
                } else {
                    self.write_plain_global(
                        out,
                        sym_id,
                        sym,
                        if sym.patch { "patch out" } else { "out" },
                        synth_tag,
                        attached_inits,
                    );
                }
            }
            SymbolKind::UniformLoose
            | SymbolKind::CombinedSampler
            | SymbolKind::TextureHandle
            | SymbolKind::SamplerHandle
            | SymbolKind::StorageImage => {
                self.write_plain_global(out, sym_id, sym, "uniform", synth_tag, attached_inits);
            }
            SymbolKind::WorkgroupShared => {
                self.write_plain_global(out, sym_id, sym, "shared", synth_tag, attached_inits);
            }
            SymbolKind::GlobalPrivate => {
                self.write_plain_global(out, sym_id, sym, "", synth_tag, attached_inits);
            }
            SymbolKind::Const(val) => {
                let decl = self.format_var_decl(sym.ty, &sym.name);
                let val_str = self.format_const_value(val);
                let loc = self.format_span_comment(sym.span);
                let _ = writeln!(out, "{synth_tag}const {decl} = {val_str};{loc}");
                attached_inits.insert(sym_id);
            }
            SymbolKind::Local => {
                let decl = self.format_var_decl(sym.ty, &sym.name);
                let loc = self.format_span_comment(sym.span);
                let _ = writeln!(out, "// {synth_tag}local-in-globals: {decl};{loc}");
            }
            SymbolKind::Param { dir } => {
                let decl = self.format_var_decl(sym.ty, &sym.name);
                let loc = self.format_span_comment(sym.span);
                let _ = writeln!(
                    out,
                    "// {synth_tag}param-in-globals: {} {decl};{loc}",
                    param_dir_name(*dir)
                );
            }
        }
    }

    fn write_interface_block_decl(
        &self,
        out: &mut String,
        sym_id: SymbolId,
        sym: &Symbol,
        storage_kw: &str,
        block_name: &str,
        synth_tag: &str,
    ) {
        let (inner_ty, dims) = peel_array_dims(&self.stage.types, sym.ty);
        let struct_def = if let Some(Type::Struct(def)) = self.get_type(inner_ty) {
            Some(def)
        } else {
            None
        };

        out.push_str(synth_tag);
        let layout = self.format_symbol_layout(sym, struct_def.and_then(|d| d.layout));
        if !layout.is_empty() {
            out.push_str(&layout);
            out.push(' ');
        }
        self.write_symbol_qualifiers(out, sym);
        let _ = write!(out, "{storage_kw} {block_name} {{");
        if self.opts.include_layout_comments
            && let Some(def) = struct_def
            && (def.size > 0 || def.align > 0)
        {
            let _ = write!(out, " // size = {}, align = {}", def.size, def.align);
        }
        out.push('\n');

        if let Some(def) = struct_def {
            for field in &def.fields {
                self.write_struct_field(out, field, true);
            }
        } else {
            let _ = writeln!(out, "    // <invalid:block-type#{}>", inner_ty.raw());
        }

        out.push('}');
        let is_unnamed = self.unnamed_blocks.contains(&sym_id) || sym.name.is_empty();
        if !is_unnamed {
            let _ = write!(out, " {}", sym.name);
            for dim in &dims {
                write_array_dim(out, *dim);
            }
        }
        out.push(';');
        out.push_str(&self.format_span_comment(sym.span));
        out.push('\n');
    }

    fn write_plain_global(
        &self,
        out: &mut String,
        sym_id: SymbolId,
        sym: &Symbol,
        storage_kw: &str,
        synth_tag: &str,
        attached_inits: &mut BTreeSet<SymbolId>,
    ) {
        out.push_str(synth_tag);
        let layout = self.format_symbol_layout(sym, None);
        if !layout.is_empty() {
            out.push_str(&layout);
            out.push(' ');
        }
        self.write_symbol_qualifiers(out, sym);
        if !storage_kw.is_empty() {
            out.push_str(storage_kw);
            out.push(' ');
        }
        let decl = self.format_var_decl(sym.ty, &sym.name);
        out.push_str(&decl);

        if let Some(&init_expr) = self.global_init_map.get(&sym_id) {
            let rendered = self.format_expr(init_expr);
            let _ = write!(out, " = {}", rendered.text);
            attached_inits.insert(sym_id);
        } else if let Some(val) = &sym.const_init {
            let val_str = self.format_const_value(val);
            let _ = write!(out, " = {val_str}");
        }
        out.push(';');
        out.push_str(&self.format_span_comment(sym.span));
        out.push('\n');
    }

    fn format_symbol_layout(&self, sym: &Symbol, block_rule: Option<LayoutRule>) -> String {
        let mut items = Vec::new();
        if let Some(rule) = block_rule {
            items.push(layout_rule_name(rule).to_owned());
        }
        if sym.is_push_constant {
            items.push("push_constant".to_owned());
        }
        if let Some(set) = sym.binding.set {
            items.push(format!("set = {set}"));
        }
        if let Some(binding) = sym.binding.binding {
            items.push(format!("binding = {binding}"));
        }
        if let Some(location) = sym.binding.location {
            items.push(format!("location = {location}"));
        }
        if let Some(component) = sym.binding.component {
            items.push(format!("component = {component}"));
        }
        if let Some(index) = sym.binding.index {
            items.push(format!("index = {index}"));
        }
        if let Some(offset) = sym.binding.offset {
            items.push(format!("offset = {offset}"));
        }
        if let Some(fmt) = self.image_format_of_type(sym.ty)
            && fmt != ImageFormat::Unspecified
        {
            items.push(fmt.glsl_name().to_owned());
        }
        if items.is_empty() {
            String::new()
        } else {
            format!("layout({})", items.join(", "))
        }
    }

    fn write_symbol_qualifiers(&self, out: &mut String, sym: &Symbol) {
        if sym.invariant {
            out.push_str("invariant ");
        }
        if sym.precise {
            out.push_str("precise ");
        }
        if let Some(interp) = sym.interp {
            out.push_str(interp_name(interp));
            out.push(' ');
        }
        if let Some(sampling) = sym.sampling
            && let Some(kw) = sampling_keyword(sampling)
        {
            out.push_str(kw);
            out.push(' ');
        }
        write_memory_qual(out, sym.memory);
        if !sym.memory.readonly
            && !sym.memory.writeonly
            && let Some(access) = self.image_access_of_type(sym.ty)
        {
            if access.load && !access.store {
                out.push_str("readonly ");
            } else if !access.load && access.store {
                out.push_str("writeonly ");
            }
        }
    }

    fn write_function_signature(&self, out: &mut String, fid: HirFuncId, func: &HirFunction) {
        if is_synthetic_function(func) {
            out.push_str("/* synthetic helper */ ");
        }
        let mut tags = Vec::new();
        if !func.reachable && self.stage.entry != Some(fid) {
            tags.push("unreachable");
        }
        if func.writes_storage {
            tags.push("writes_storage");
        }
        if !tags.is_empty() {
            let _ = write!(out, "/* {} */ ", tags.join(", "));
        }
        let ret = self.format_type(func.ret_ty);
        let _ = write!(out, "{ret} {}(", func.name);
        for (idx, &param_id) in func.params.iter().enumerate() {
            if idx > 0 {
                out.push_str(", ");
            }
            if let Some(psym) = self.get_symbol(param_id) {
                if let Some(fmt) = self.image_format_of_type(psym.ty)
                    && fmt != ImageFormat::Unspecified
                {
                    let _ = write!(out, "layout({}) ", fmt.glsl_name());
                }
                write_memory_qual(out, psym.memory);
                let dir = if let SymbolKind::Param { dir } = psym.kind {
                    dir
                } else {
                    ParamDir::In
                };
                match dir {
                    ParamDir::In => {}
                    ParamDir::Out => out.push_str("out "),
                    ParamDir::InOut => out.push_str("inout "),
                }
                let decl = self.format_var_decl(psym.ty, &psym.name);
                out.push_str(&decl);
            } else {
                let _ = write!(out, "<invalid:param#{}>", param_id.raw());
            }
        }
        out.push(')');
    }

    fn write_function(&self, out: &mut String, fid: HirFuncId, func: &HirFunction) {
        self.write_function_signature(out, fid, func);
        let loc = self.format_span_comment(func.span);
        let _ = writeln!(out, " {{{loc}");
        self.write_stmt_list(out, &func.body, 1);
        out.push_str("}\n");
    }

    fn write_stmt_list(&self, out: &mut String, stmts: &[HirStmtId], indent: usize) {
        enum Work {
            Stmt(HirStmtId, usize),
            LeaveStmt(HirStmtId),
            Line(String),
            CaseHeader(SwitchCaseValue, usize, Span),
            CloseSwitchArm { fall_through: bool, indent: usize },
            CloseDoWhile(HirExprId, usize),
            CloseBlock(usize),
            ElseHeader(usize),
            ContinuingHeader(usize),
        }

        let mut stack: Vec<Work> = Vec::with_capacity(stmts.len());
        for &sid in stmts.iter().rev() {
            stack.push(Work::Stmt(sid, indent));
        }

        let mut active: BTreeSet<HirStmtId> = BTreeSet::new();

        while let Some(item) = stack.pop() {
            match item {
                Work::Line(line) => {
                    out.push_str(&line);
                    out.push('\n');
                }
                Work::LeaveStmt(sid) => {
                    active.remove(&sid);
                }
                Work::CloseBlock(ind) => {
                    push_indent(out, ind);
                    out.push_str("}\n");
                }
                Work::ElseHeader(ind) => {
                    push_indent(out, ind);
                    out.push_str("} else {\n");
                }
                Work::ContinuingHeader(ind) => {
                    push_indent(out, ind);
                    out.push_str("/* continuing */\n");
                }
                Work::CloseDoWhile(cond_id, ind) => {
                    push_indent(out, ind);
                    let cond = self.format_expr(cond_id);
                    let _ = writeln!(out, "}} while ({});", cond.text);
                }
                Work::CaseHeader(val, ind, span) => {
                    push_indent(out, ind);
                    let loc = self.format_span_comment(span);
                    match val {
                        SwitchCaseValue::I32(v) => {
                            let _ = writeln!(out, "case {v}:{loc}");
                        }
                        SwitchCaseValue::U32(v) => {
                            let _ = writeln!(out, "case {v}u:{loc}");
                        }
                        SwitchCaseValue::Default => {
                            let _ = writeln!(out, "default:{loc}");
                        }
                    }
                }
                Work::CloseSwitchArm {
                    fall_through,
                    indent: ind,
                } => {
                    if fall_through {
                        push_indent(out, ind);
                        out.push_str("/* fallthrough */\n");
                    }
                }
                Work::Stmt(sid, ind) => {
                    if ind > MAX_PRINT_DEPTH {
                        push_indent(out, ind.min(32));
                        let _ = writeln!(out, "/* <max-depth:stmt#{}> */;", sid.raw());
                        continue;
                    }
                    let Some(stmt) = self.get_stmt(sid) else {
                        push_indent(out, ind);
                        let _ = writeln!(out, "/* <invalid:stmt#{}> */;", sid.raw());
                        continue;
                    };
                    if !active.insert(sid) {
                        push_indent(out, ind);
                        let _ = writeln!(out, "/* <cyclic:stmt#{}> */;", sid.raw());
                        continue;
                    }
                    stack.push(Work::LeaveStmt(sid));

                    // Pre-render all direct child expressions via the shared hir_walk child iterator.
                    let mut child_exprs: BTreeMap<HirExprId, RenderedExpr> = BTreeMap::new();
                    for_each_stmt_child_item(&stmt.kind, &mut |child| {
                        if let HirStmtChild::Expr(eid) = child {
                            child_exprs
                                .entry(eid)
                                .or_insert_with(|| self.format_expr(eid));
                        }
                    });
                    let expr_text = |eid: HirExprId| -> &str {
                        child_exprs
                            .get(&eid)
                            .map_or("<invalid:missing-expr>", |r| r.text.as_str())
                    };

                    let loc = self.format_span_comment(stmt.span);

                    match &stmt.kind {
                        HirStmtKind::Empty => {
                            push_indent(out, ind);
                            let _ = writeln!(out, ";{loc}");
                        }
                        HirStmtKind::LocalDecl { symbol, init } => {
                            push_indent(out, ind);
                            let line = self.format_local_decl(*symbol, *init, &child_exprs);
                            let _ = writeln!(out, "{line};{loc}");
                        }
                        HirStmtKind::Expr(e) => {
                            push_indent(out, ind);
                            let _ = writeln!(out, "{};{loc}", expr_text(*e));
                        }
                        HirStmtKind::Block(inner) => {
                            push_indent(out, ind);
                            let _ = writeln!(out, "{{{loc}");
                            stack.push(Work::CloseBlock(ind));
                            for &child in inner.iter().rev() {
                                stack.push(Work::Stmt(child, ind + 1));
                            }
                        }
                        HirStmtKind::If {
                            cond,
                            then_body,
                            else_body,
                        } => {
                            push_indent(out, ind);
                            let _ = writeln!(out, "if ({}) {{{loc}", expr_text(*cond));
                            stack.push(Work::CloseBlock(ind));
                            if !else_body.is_empty() {
                                for &child in else_body.iter().rev() {
                                    stack.push(Work::Stmt(child, ind + 1));
                                }
                                stack.push(Work::ElseHeader(ind));
                            }
                            for &child in then_body.iter().rev() {
                                stack.push(Work::Stmt(child, ind + 1));
                            }
                        }
                        HirStmtKind::Switch { selector, arms } => {
                            push_indent(out, ind);
                            let _ = writeln!(out, "switch ({}) {{{loc}", expr_text(*selector));
                            stack.push(Work::CloseBlock(ind));
                            for arm in arms.iter().rev() {
                                stack.push(Work::CloseSwitchArm {
                                    fall_through: arm.fall_through,
                                    indent: ind + 2,
                                });
                                for &child in arm.body.iter().rev() {
                                    stack.push(Work::Stmt(child, ind + 2));
                                }
                                stack.push(Work::CaseHeader(arm.value, ind + 1, arm.span));
                            }
                        }
                        HirStmtKind::Loop {
                            init,
                            cond,
                            post_test,
                            body,
                            continuing,
                        } => {
                            if *post_test
                                && init.is_empty()
                                && continuing.is_empty()
                                && let Some(c) = cond
                            {
                                push_indent(out, ind);
                                let _ = writeln!(out, "do {{{loc}");
                                stack.push(Work::CloseDoWhile(*c, ind));
                                for &child in body.iter().rev() {
                                    stack.push(Work::Stmt(child, ind + 1));
                                }
                            } else if !*post_test
                                && init.is_empty()
                                && continuing.is_empty()
                                && let Some(c) = cond
                            {
                                push_indent(out, ind);
                                let _ = writeln!(out, "while ({}) {{{loc}", expr_text(*c));
                                stack.push(Work::CloseBlock(ind));
                                for &child in body.iter().rev() {
                                    stack.push(Work::Stmt(child, ind + 1));
                                }
                            } else if !*post_test
                                && let Some((init_str, step_str)) =
                                    self.try_format_for_header(init, continuing)
                            {
                                push_indent(out, ind);
                                let cond_str = cond.map_or("", |c| expr_text(c));
                                let _ = writeln!(
                                    out,
                                    "for ({init_str}; {cond_str}; {step_str}) {{{loc}"
                                );
                                stack.push(Work::CloseBlock(ind));
                                for &child in body.iter().rev() {
                                    stack.push(Work::Stmt(child, ind + 1));
                                }
                            } else {
                                // General lowered loop shape that cannot be expressed as a single GLSL header.
                                push_indent(out, ind);
                                let _ = writeln!(out, "{{ /* loop */{loc}");
                                stack.push(Work::CloseBlock(ind));
                                stack.push(Work::CloseBlock(ind + 1));
                                if !continuing.is_empty() {
                                    for &child in continuing.iter().rev() {
                                        stack.push(Work::Stmt(child, ind + 2));
                                    }
                                    stack.push(Work::ContinuingHeader(ind + 2));
                                }
                                for &child in body.iter().rev() {
                                    stack.push(Work::Stmt(child, ind + 2));
                                }
                                let cond_hdr = match (cond, *post_test) {
                                    (Some(c), false) => {
                                        format!(
                                            "{}while ({}) {{",
                                            "    ".repeat(ind + 1),
                                            expr_text(*c)
                                        )
                                    }
                                    (Some(c), true) => format!(
                                        "{}for (;;) {{ /* post_test: {} */",
                                        "    ".repeat(ind + 1),
                                        expr_text(*c)
                                    ),
                                    (None, _) => format!("{}for (;;) {{", "    ".repeat(ind + 1)),
                                };
                                stack.push(Work::Line(cond_hdr));
                                for &child in init.iter().rev() {
                                    stack.push(Work::Stmt(child, ind + 1));
                                }
                            }
                        }
                        HirStmtKind::Break => {
                            push_indent(out, ind);
                            let _ = writeln!(out, "break;{loc}");
                        }
                        HirStmtKind::Continue => {
                            push_indent(out, ind);
                            let _ = writeln!(out, "continue;{loc}");
                        }
                        HirStmtKind::Return(val) => {
                            push_indent(out, ind);
                            match val {
                                Some(e) => {
                                    let _ = writeln!(out, "return {};{loc}", expr_text(*e));
                                }
                                None => {
                                    let _ = writeln!(out, "return;{loc}");
                                }
                            }
                        }
                        HirStmtKind::Discard => {
                            push_indent(out, ind);
                            let _ = writeln!(out, "discard;{loc}");
                        }
                        HirStmtKind::Barrier(mask) => {
                            push_indent(out, ind);
                            let _ = writeln!(out, "{};{loc}", format_barrier(*mask));
                        }
                        HirStmtKind::ImageStore {
                            image,
                            coord,
                            array_index,
                            value,
                        } => {
                            push_indent(out, ind);
                            match array_index {
                                None => {
                                    let _ = writeln!(
                                        out,
                                        "imageStore({}, {}, {});{loc}",
                                        expr_text(*image),
                                        expr_text(*coord),
                                        expr_text(*value)
                                    );
                                }
                                Some(arr) => {
                                    let _ = writeln!(
                                        out,
                                        "__image_store({}, {}, array_index={}, {});{loc}",
                                        expr_text(*image),
                                        expr_text(*coord),
                                        expr_text(*arr),
                                        expr_text(*value)
                                    );
                                }
                            }
                        }
                        HirStmtKind::EmitVertex { stream } => {
                            push_indent(out, ind);
                            if *stream == 0 {
                                let _ = writeln!(out, "EmitVertex();{loc}");
                            } else {
                                let _ = writeln!(out, "EmitStreamVertex({stream});{loc}");
                            }
                        }
                        HirStmtKind::EndPrimitive { stream } => {
                            push_indent(out, ind);
                            if *stream == 0 {
                                let _ = writeln!(out, "EndPrimitive();{loc}");
                            } else {
                                let _ = writeln!(out, "EndStreamPrimitive({stream});{loc}");
                            }
                        }
                    }
                }
            }
        }
    }

    fn format_local_decl(
        &self,
        symbol: SymbolId,
        init: Option<HirExprId>,
        child_exprs: &BTreeMap<HirExprId, RenderedExpr>,
    ) -> String {
        let Some(sym) = self.get_symbol(symbol) else {
            return match init {
                Some(init_id) => {
                    let init_txt = child_exprs
                        .get(&init_id)
                        .map(|r| r.text.clone())
                        .unwrap_or_else(|| self.format_expr(init_id).text);
                    format!("/* <invalid:symbol#{}> */ = {init_txt}", symbol.raw())
                }
                None => format!("/* <invalid:symbol#{}> */", symbol.raw()),
            };
        };
        let mut s = String::new();
        if is_synthetic_symbol(sym) {
            s.push_str("/* synthetic */ ");
        }
        if matches!(sym.kind, SymbolKind::Const(_)) {
            s.push_str("const ");
        }
        s.push_str(&self.format_var_decl(sym.ty, &sym.name));
        if let Some(init_id) = init {
            let init_txt = child_exprs
                .get(&init_id)
                .map(|r| r.text.clone())
                .unwrap_or_else(|| self.format_expr(init_id).text);
            let _ = write!(s, " = {init_txt}");
        } else if let SymbolKind::Const(val) = &sym.kind {
            let _ = write!(s, " = {}", self.format_const_value(val));
        }
        s
    }

    fn try_format_for_header(
        &self,
        init: &[HirStmtId],
        continuing: &[HirStmtId],
    ) -> Option<(String, String)> {
        let init_str = match init {
            [] => String::new(),
            [sid] => {
                let st = self.get_stmt(*sid)?;
                if let HirStmtKind::LocalDecl { symbol, init } = &st.kind {
                    self.format_local_decl(*symbol, *init, &BTreeMap::new())
                } else if let HirStmtKind::Expr(e) = &st.kind {
                    self.format_expr(*e).text
                } else {
                    return None;
                }
            }
            _ => return None,
        };

        let mut step_parts = Vec::with_capacity(continuing.len());
        for &sid in continuing {
            let st = self.get_stmt(sid)?;
            if let HirStmtKind::Expr(e) = &st.kind {
                step_parts.push(self.format_expr(*e).text);
            } else {
                return None;
            }
        }
        Some((init_str, step_parts.join(", ")))
    }

    fn format_expr(&self, root: HirExprId) -> RenderedExpr {
        enum Work {
            Expand(HirExprId, usize),
            Render(HirExprId),
        }

        let mut stack = vec![Work::Expand(root, 0)];
        let mut active: BTreeSet<HirExprId> = BTreeSet::new();
        let mut rendered: BTreeMap<HirExprId, RenderedExpr> = BTreeMap::new();
        let mut child_buf: Vec<HirExprId> = Vec::new();

        while let Some(item) = stack.pop() {
            match item {
                Work::Expand(id, depth) => {
                    if rendered.contains_key(&id) {
                        continue;
                    }
                    if depth > MAX_PRINT_DEPTH {
                        rendered.insert(
                            id,
                            RenderedExpr {
                                text: format!("<max-depth:expr#{}>", id.raw()),
                                prec: PREC_ATOM,
                            },
                        );
                        continue;
                    }
                    let Some(expr) = self.get_expr(id) else {
                        rendered.insert(
                            id,
                            RenderedExpr {
                                text: format!("<invalid:expr#{}>", id.raw()),
                                prec: PREC_ATOM,
                            },
                        );
                        continue;
                    };
                    if !active.insert(id) {
                        rendered.insert(
                            id,
                            RenderedExpr {
                                text: format!("<cyclic:expr#{}>", id.raw()),
                                prec: PREC_ATOM,
                            },
                        );
                        continue;
                    }
                    stack.push(Work::Render(id));
                    child_buf.clear();
                    for_each_expr_child(&expr.kind, &mut |child| child_buf.push(child));
                    for &child in child_buf.iter().rev() {
                        stack.push(Work::Expand(child, depth + 1));
                    }
                }
                Work::Render(id) => {
                    active.remove(&id);
                    if rendered.contains_key(&id) {
                        continue;
                    }
                    let Some(expr) = self.get_expr(id) else {
                        rendered.insert(
                            id,
                            RenderedExpr {
                                text: format!("<invalid:expr#{}>", id.raw()),
                                prec: PREC_ATOM,
                            },
                        );
                        continue;
                    };
                    let res = self.render_expr_node(expr.ty, &expr.kind, &rendered);
                    rendered.insert(id, res);
                }
            }
        }

        rendered.remove(&root).unwrap_or(RenderedExpr {
            text: format!("<invalid:expr#{}>", root.raw()),
            prec: PREC_ATOM,
        })
    }

    fn render_expr_node(
        &self,
        expr_ty: TypeId,
        kind: &HirExprKind,
        rendered: &BTreeMap<HirExprId, RenderedExpr>,
    ) -> RenderedExpr {
        let child = |id: HirExprId| -> (&str, u8) {
            rendered
                .get(&id)
                .map_or(("<invalid:expr>", PREC_ATOM), |r| (r.text.as_str(), r.prec))
        };
        let wrap = |id: HirExprId, min_prec: u8| -> String {
            let (txt, prec) = child(id);
            if prec < min_prec {
                format!("({txt})")
            } else {
                txt.to_owned()
            }
        };
        let logical_coord =
            |position, array_index, capture: Option<ImageCoordCapture>| match capture {
                Some(capture) => (capture.value, None),
                None => (position, array_index),
            };
        let image_address = |image, position, array_index: Option<HirExprId>| {
            let mut parts = vec![child(image).0.to_owned(), child(position).0.to_owned()];
            if let Some(layer) = array_index {
                parts.push(format!("array_index={}", child(layer).0));
            }
            parts
        };

        match kind {
            HirExprKind::Const(val) => {
                let text = self.format_const_value(val);
                let prec = if text.starts_with('-') {
                    PREC_UNARY
                } else {
                    PREC_ATOM
                };
                RenderedExpr { text, prec }
            }
            HirExprKind::ZeroValue => RenderedExpr {
                text: self.format_zero_value(expr_ty),
                prec: PREC_ATOM,
            },
            HirExprKind::Symbol(sym_id) => RenderedExpr {
                text: self.format_symbol_ref(*sym_id),
                prec: PREC_ATOM,
            },
            HirExprKind::Coerce { expr, kind } => {
                let inner = child(*expr).0;
                let dst = self.format_type(expr_ty);
                let text = match kind {
                    Coercion::IntToUint
                    | Coercion::IntToFloat
                    | Coercion::UintToFloat
                    | Coercion::FloatToDouble
                    | Coercion::IntToDouble
                    | Coercion::UintToDouble
                    | Coercion::ScalarSplat(_)
                    | Coercion::BoolToU32
                    | Coercion::U32ToBool
                    | Coercion::BoolToI32
                    | Coercion::I32ToBool
                    | Coercion::UintToInt
                    | Coercion::IntToUintCast => format!("{dst}({inner})"),
                    Coercion::WidenToVec4 => format!("/* widen_to_vec4 */ {dst}({inner})"),
                };
                RenderedExpr {
                    text,
                    prec: PREC_POSTFIX,
                }
            }
            HirExprKind::Unary { op, operand } => match op {
                UnaryOp::Plus => {
                    let inner = wrap(*operand, PREC_UNARY);
                    let text = if inner.starts_with('+') {
                        format!("+({inner})")
                    } else {
                        format!("+{inner}")
                    };
                    RenderedExpr {
                        text,
                        prec: PREC_UNARY,
                    }
                }
                UnaryOp::Neg => {
                    let inner = wrap(*operand, PREC_UNARY);
                    let text = if inner.starts_with('-') {
                        format!("-({inner})")
                    } else {
                        format!("-{inner}")
                    };
                    RenderedExpr {
                        text,
                        prec: PREC_UNARY,
                    }
                }
                UnaryOp::Not => RenderedExpr {
                    text: format!("!{}", wrap(*operand, PREC_UNARY)),
                    prec: PREC_UNARY,
                },
                UnaryOp::BitNot => RenderedExpr {
                    text: format!("~{}", wrap(*operand, PREC_UNARY)),
                    prec: PREC_UNARY,
                },
                UnaryOp::PreInc => RenderedExpr {
                    text: format!("++{}", wrap(*operand, PREC_UNARY)),
                    prec: PREC_UNARY,
                },
                UnaryOp::PreDec => RenderedExpr {
                    text: format!("--{}", wrap(*operand, PREC_UNARY)),
                    prec: PREC_UNARY,
                },
                UnaryOp::PostInc => RenderedExpr {
                    text: format!("{}++", wrap(*operand, PREC_POSTFIX)),
                    prec: PREC_POSTFIX,
                },
                UnaryOp::PostDec => RenderedExpr {
                    text: format!("{}--", wrap(*operand, PREC_POSTFIX)),
                    prec: PREC_POSTFIX,
                },
            },
            HirExprKind::Binary { op, lhs, rhs } => {
                let (sym, prec) = binary_op_info(*op);
                let l = wrap(*lhs, prec);
                // Require strictly higher precedence on RHS for left-associative ops so a - (b - c) keeps parens.
                let r = wrap(*rhs, prec + 1);
                RenderedExpr {
                    text: format!("{l} {sym} {r}"),
                    prec,
                }
            }
            HirExprKind::Assign { op, lhs, rhs } => {
                let sym = assign_op_str(*op);
                let l = wrap(*lhs, PREC_UNARY);
                let r = wrap(*rhs, PREC_ASSIGN);
                RenderedExpr {
                    text: format!("{l} {sym} {r}"),
                    prec: PREC_ASSIGN,
                }
            }
            HirExprKind::Ternary {
                cond,
                then_expr,
                else_expr,
            } => {
                let c = wrap(*cond, PREC_TERNARY + 1);
                let t = wrap(*then_expr, PREC_SEQ + 1);
                let e = wrap(*else_expr, PREC_TERNARY);
                RenderedExpr {
                    text: format!("{c} ? {t} : {e}"),
                    prec: PREC_TERNARY,
                }
            }
            HirExprKind::Call { target, args } => {
                let rendered_args: Vec<&str> = args.iter().map(|&a| child(a).0).collect();
                let sig_comment = if self.opts.include_overload_signatures {
                    self.format_call_signature(target, args, expr_ty)
                } else {
                    String::new()
                };
                let callee = match target {
                    CallTarget::User(fid) => match self.get_func(*fid) {
                        Some(f) => f.name.clone(),
                        None => format!("<invalid:func#{}>", fid.raw()),
                    },
                    CallTarget::Builtin(bf) => builtin_fn_name(*bf).to_owned(),
                    CallTarget::TypeCtor(ty_id) => self.format_type(*ty_id),
                };
                RenderedExpr {
                    text: format!("{callee}{sig_comment}({})", rendered_args.join(", ")),
                    prec: PREC_POSTFIX,
                }
            }
            HirExprKind::Index { base, index } => {
                let b = wrap(*base, PREC_POSTFIX);
                let idx = child(*index).0;
                RenderedExpr {
                    text: format!("{b}[{idx}]"),
                    prec: PREC_POSTFIX,
                }
            }
            HirExprKind::Field { base, field_index } => {
                let b = wrap(*base, PREC_POSTFIX);
                let fname = self.resolve_field_name(*base, *field_index);
                RenderedExpr {
                    text: format!("{b}.{fname}"),
                    prec: PREC_POSTFIX,
                }
            }
            HirExprKind::Swizzle { base, indices, len } => {
                let b = wrap(*base, PREC_POSTFIX);
                let n = usize::from((*len).min(4));
                let mut swiz = String::with_capacity(n);
                for &idx in &indices[..n] {
                    swiz.push(match idx {
                        0 => 'x',
                        1 => 'y',
                        2 => 'z',
                        3 => 'w',
                        _ => '?',
                    });
                }
                if swiz.is_empty() || *len > 4 {
                    let _ = write!(swiz, "<invalid:swizzle-len={len}>");
                }
                RenderedExpr {
                    text: format!("{b}.{swiz}"),
                    prec: PREC_POSTFIX,
                }
            }
            HirExprKind::RuntimeArrayLength { array } => {
                let a = wrap(*array, PREC_POSTFIX);
                RenderedExpr {
                    text: format!("{a}.length()"),
                    prec: PREC_POSTFIX,
                }
            }
            HirExprKind::Compose { ty, components } => {
                let comps: Vec<&str> = components.iter().map(|&c| child(c).0).collect();
                let is_nameless_struct = matches!(
                    self.get_type(*ty),
                    Some(Type::Struct(def)) if def.name.as_deref().is_none_or(str::is_empty)
                );
                let text = if is_nameless_struct {
                    format!("{{ {} }}", comps.join(", "))
                } else {
                    let ty_str = self.format_type(*ty);
                    format!("{ty_str}({})", comps.join(", "))
                };
                RenderedExpr {
                    text,
                    prec: PREC_POSTFIX,
                }
            }
            HirExprKind::Sequence(items) => {
                let parts: Vec<&str> = items.iter().map(|&i| child(i).0).collect();
                RenderedExpr {
                    text: format!("({})", parts.join(", ")),
                    prec: PREC_ATOM,
                }
            }
            HirExprKind::SampleImage {
                texture,
                sampler,
                coord,
                array_index,
                offset,
                lod,
                depth_ref,
                gather_component,
                clamp_to_edge,
            } => {
                let mut parts = vec![
                    child(*texture).0.to_owned(),
                    child(*sampler).0.to_owned(),
                    child(*coord).0.to_owned(),
                ];
                if let Some(a) = array_index {
                    parts.push(format!("array_index={}", child(*a).0));
                }
                match lod {
                    SampleLod::Auto => {}
                    SampleLod::Zero => parts.push("lod=zero".to_owned()),
                    SampleLod::Exact(e) => parts.push(format!("lod=exact({})", child(*e).0)),
                    SampleLod::Bias(e) => parts.push(format!("lod=bias({})", child(*e).0)),
                    SampleLod::Gradient { ddx, ddy } => {
                        parts.push(format!("lod=grad({}, {})", child(*ddx).0, child(*ddy).0));
                    }
                }
                if let Some(o) = offset {
                    parts.push(format!("offset={}", child(*o).0));
                }
                if let Some(d) = depth_ref {
                    parts.push(format!("depth_ref={}", child(*d).0));
                }
                if let Some(c) = gather_component {
                    parts.push(format!("gather={c}"));
                }
                if *clamp_to_edge {
                    parts.push("clamp_to_edge".to_owned());
                }
                RenderedExpr {
                    text: format!("__sample_image({})", parts.join(", ")),
                    prec: PREC_POSTFIX,
                }
            }
            HirExprKind::LoadImage {
                image,
                coord,
                array_index,
                sample,
                level,
                coord_capture,
            } => {
                let (coord, array_index) = logical_coord(*coord, *array_index, *coord_capture);
                let mut parts = image_address(*image, coord, array_index);
                let name = if self.expr_is_storage_image(*image)
                    && array_index.is_none()
                    && sample.is_none()
                    && level.is_none()
                {
                    "imageLoad"
                } else {
                    "__load_image"
                };
                if let Some(s) = sample {
                    parts.push(format!("sample={}", child(*s).0));
                }
                if let Some(l) = level {
                    parts.push(format!("level={}", child(*l).0));
                }
                RenderedExpr {
                    text: format!("{name}({})", parts.join(", ")),
                    prec: PREC_POSTFIX,
                }
            }
            HirExprKind::ImageAtomic {
                op,
                operands,
                value,
            } => {
                let (builtin, compare) = match *op {
                    ImageAtomicOp::Add => (BuiltinFn::ImageAtomicAdd, None),
                    ImageAtomicOp::Min => (BuiltinFn::ImageAtomicMin, None),
                    ImageAtomicOp::Max => (BuiltinFn::ImageAtomicMax, None),
                    ImageAtomicOp::And => (BuiltinFn::ImageAtomicAnd, None),
                    ImageAtomicOp::Or => (BuiltinFn::ImageAtomicOr, None),
                    ImageAtomicOp::Xor => (BuiltinFn::ImageAtomicXor, None),
                    ImageAtomicOp::Exchange => (BuiltinFn::ImageAtomicExchange, None),
                    ImageAtomicOp::CompSwap { compare } => {
                        (BuiltinFn::ImageAtomicCompSwap, Some(compare))
                    }
                };
                let (position, array_index) = logical_coord(
                    operands.position,
                    operands.array_index,
                    operands.coord_capture,
                );
                let mut parts = image_address(operands.image, position, array_index);
                let tail = [operands.sample, compare, Some(*value)];
                parts.extend(
                    tail.into_iter()
                        .flatten()
                        .map(|arg| child(arg).0.to_owned()),
                );
                let name = builtin_fn_name(builtin);
                let sig_comment = if self.opts.include_overload_signatures {
                    let args: Vec<_> = [Some(operands.image), Some(position), array_index]
                        .into_iter()
                        .chain(tail)
                        .flatten()
                        .collect();
                    self.format_call_signature(&CallTarget::Builtin(builtin), &args, expr_ty)
                } else {
                    String::new()
                };
                RenderedExpr {
                    text: format!("{name}{sig_comment}({})", parts.join(", ")),
                    prec: PREC_POSTFIX,
                }
            }
            HirExprKind::ImageQuery { image, query } => {
                let img = child(*image).0;
                let is_storage = self.expr_is_storage_image(*image);
                let text = match query {
                    ImageQueryKind::Size { level: Some(l) } => {
                        format!("__image_size({img}, {})", child(*l).0)
                    }
                    ImageQueryKind::Size { level: None } => {
                        if is_storage {
                            format!("imageSize({img})")
                        } else {
                            format!("__image_size({img})")
                        }
                    }
                    ImageQueryKind::NumLevels => format!("__image_num_levels({img})"),
                    ImageQueryKind::NumLayers => format!("__image_num_layers({img})"),
                    ImageQueryKind::NumSamples => {
                        if is_storage {
                            format!("imageSamples({img})")
                        } else {
                            format!("__image_num_samples({img})")
                        }
                    }
                };
                RenderedExpr {
                    text,
                    prec: PREC_POSTFIX,
                }
            }
        }
    }

    fn format_call_signature(
        &self,
        target: &CallTarget,
        args: &[HirExprId],
        ret_ty: TypeId,
    ) -> String {
        match target {
            CallTarget::TypeCtor(_) => String::new(),
            CallTarget::User(fid) => {
                if let Some(func) = self.get_func(*fid) {
                    let params: Vec<String> = func
                        .params
                        .iter()
                        .map(|&pid| match self.get_symbol(pid) {
                            Some(psym) => {
                                let pty = self.format_type(psym.ty);
                                if let SymbolKind::Param { dir } = psym.kind {
                                    match dir {
                                        ParamDir::In => pty,
                                        ParamDir::Out => format!("out {pty}"),
                                        ParamDir::InOut => format!("inout {pty}"),
                                    }
                                } else {
                                    pty
                                }
                            }
                            None => format!("<invalid:param#{}>", pid.raw()),
                        })
                        .collect();
                    let ret = self.format_type(func.ret_ty);
                    format!("/* ({}) -> {ret} */", params.join(", "))
                } else {
                    format!(
                        "/* <invalid:func#{}> -> {} */",
                        fid.raw(),
                        self.format_type(ret_ty)
                    )
                }
            }
            CallTarget::Builtin(_) => {
                let arg_tys: Vec<String> = args
                    .iter()
                    .map(|&aid| match self.get_expr(aid) {
                        Some(e) => self.format_type(e.ty),
                        None => format!("<invalid:expr#{}>", aid.raw()),
                    })
                    .collect();
                let ret = self.format_type(ret_ty);
                format!("/* ({}) -> {ret} */", arg_tys.join(", "))
            }
        }
    }

    fn format_const_value(&self, val: &ConstValue) -> String {
        self.format_const_value_depth(val, 0)
    }

    fn format_const_value_depth(&self, val: &ConstValue, depth: usize) -> String {
        if depth > MAX_TYPE_DEPTH {
            return "<max-depth:const>".to_owned();
        }
        match val {
            ConstValue::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
            ConstValue::I32(v) => {
                if *v == i32::MIN {
                    "(-2147483647 - 1)".to_owned()
                } else {
                    format!("{v}")
                }
            }
            ConstValue::U32(v) => format!("{v}u"),
            ConstValue::F32(v) => format_f32(*v),
            ConstValue::F64(v) => format_f64(*v),
            ConstValue::Composite { ty, elements } => {
                let elems: Vec<String> = elements
                    .iter()
                    .map(|e| self.format_const_value_depth(e, depth + 1))
                    .collect();
                let is_nameless_struct = matches!(
                    self.get_type(*ty),
                    Some(Type::Struct(def)) if def.name.as_deref().is_none_or(str::is_empty)
                );
                if is_nameless_struct {
                    format!("{{ {} }}", elems.join(", "))
                } else {
                    let ty_str = self.format_type(*ty);
                    format!("{ty_str}({})", elems.join(", "))
                }
            }
        }
    }

    fn format_zero_value(&self, ty_id: TypeId) -> String {
        self.format_zero_value_depth(ty_id, 0)
    }

    fn format_zero_value_depth(&self, ty_id: TypeId, depth: usize) -> String {
        if depth > MAX_TYPE_DEPTH {
            return format!("<max-depth:zero#{}>", ty_id.raw());
        }
        let Some(ty) = self.get_type(ty_id) else {
            return format!("<invalid:type#{}>(0)", ty_id.raw());
        };
        match ty {
            Type::Scalar(s) => scalar_zero(*s).to_owned(),
            Type::Vector { scalar, .. } | Type::Matrix { scalar, .. } => {
                format!("{}({})", self.format_type(ty_id), scalar_zero(*scalar))
            }
            Type::Void
            | Type::Array { .. }
            | Type::Struct(_)
            | Type::CombinedSampler { .. }
            | Type::Texture { .. }
            | Type::SamplerObject { .. }
            | Type::Image { .. }
            | Type::Atomic(_) => format!("/* zero */ {}()", self.format_type(ty_id)),
        }
    }

    fn format_symbol_ref(&self, id: SymbolId) -> String {
        match self.get_symbol(id) {
            Some(sym) => {
                if let SymbolKind::Builtin(bv) = sym.kind {
                    builtin_var_name(bv).to_owned()
                } else {
                    sym.name.clone()
                }
            }
            None => format!("<invalid:symbol#{}>", id.raw()),
        }
    }

    fn resolve_field_name(&self, base_expr_id: HirExprId, field_index: u32) -> String {
        let Some(base_expr) = self.get_expr(base_expr_id) else {
            return format!("<invalid:field#{field_index}>");
        };
        if let Some(Type::Struct(def)) = self.get_type(base_expr.ty) {
            def.fields.get(field_index as usize).map_or_else(
                || format!("<invalid:field#{field_index}>"),
                |f| f.name.clone(),
            )
        } else {
            format!("<invalid:field#{field_index}>")
        }
    }

    fn format_var_decl(&self, ty_id: TypeId, name: &str) -> String {
        let (base_ty, dims) = peel_array_dims(&self.stage.types, ty_id);
        let mut s = format!("{} {name}", self.format_type(base_ty));
        for dim in dims {
            write_array_dim(&mut s, dim);
        }
        s
    }

    fn format_type(&self, ty_id: TypeId) -> String {
        format_type_expr(&self.stage.types, ty_id, 0)
    }

    fn interface_block_name(&self, ty_id: TypeId) -> Option<&str> {
        let (inner, _) = peel_array_dims(&self.stage.types, ty_id);
        if let Some(Type::Struct(def)) = self.get_type(inner)
            && def.is_interface_block
        {
            Some(def.name.as_deref().unwrap_or("<anon_block>"))
        } else {
            None
        }
    }

    fn image_format_of_type(&self, ty_id: TypeId) -> Option<ImageFormat> {
        let (inner, _) = peel_array_dims(&self.stage.types, ty_id);
        if let Some(Type::Image { format, .. }) = self.get_type(inner) {
            Some(*format)
        } else {
            None
        }
    }

    fn image_access_of_type(&self, ty_id: TypeId) -> Option<StorageAccess> {
        let (inner, _) = peel_array_dims(&self.stage.types, ty_id);
        if let Some(Type::Image { access, .. }) = self.get_type(inner) {
            Some(*access)
        } else {
            None
        }
    }

    fn expr_is_storage_image(&self, expr_id: HirExprId) -> bool {
        self.get_expr(expr_id)
            .and_then(|e| self.get_type(e.ty))
            .is_some_and(|t| matches!(t, Type::Image { .. }))
    }

    fn format_span_comment(&self, span: Span) -> String {
        if !self.opts.include_source_locations {
            return String::new();
        }
        if span.is_synthetic() {
            return " // <synthetic>".to_owned();
        }
        match self.stage.source_map.resolve_span(span) {
            Some(origin) => {
                let file = self.stage.source_map.file_name(origin.file);
                format!(" // {file}:{}", origin.line)
            }
            None => format!(" // <unknown:{}..{}>", span.start, span.end),
        }
    }

    fn get_type(&self, id: TypeId) -> Option<&Type> {
        (id.index() < self.stage.types.len()).then(|| self.stage.types.get(id))
    }

    fn get_symbol(&self, id: SymbolId) -> Option<&Symbol> {
        (id.index() < self.stage.symbols.symbols.len()).then(|| self.stage.symbols.symbols.get(id))
    }

    fn get_expr(&self, id: HirExprId) -> Option<&crate::hir::HirExpr> {
        (id.index() < self.stage.exprs.len()).then(|| self.stage.exprs.get(id))
    }

    fn get_stmt(&self, id: HirStmtId) -> Option<&crate::hir::HirStmt> {
        (id.index() < self.stage.stmts.len()).then(|| self.stage.stmts.get(id))
    }

    fn get_func(&self, id: HirFuncId) -> Option<&HirFunction> {
        (id.index() < self.stage.functions.len()).then(|| self.stage.functions.get(id))
    }
}

fn collect_named_structs_in_order(stage: &TypedStage) -> Vec<TypeId> {
    let mut referenced_types: BTreeSet<TypeId> = BTreeSet::new();
    let mut visited_stmts: BTreeSet<HirStmtId> = BTreeSet::new();
    let mut visited_exprs: BTreeSet<HirExprId> = BTreeSet::new();
    let mut stmt_work: Vec<HirStmtId> = Vec::new();
    let mut expr_work: Vec<HirExprId> = Vec::new();

    for &gid in &stage.globals {
        if gid.index() < stage.symbols.symbols.len() {
            referenced_types.insert(stage.symbols.symbols.get(gid).ty);
        }
    }
    for &(_, eid) in &stage.global_inits {
        expr_work.push(eid);
    }
    for (_, func) in stage.functions.iter() {
        referenced_types.insert(func.ret_ty);
        for &pid in &func.params {
            if pid.index() < stage.symbols.symbols.len() {
                referenced_types.insert(stage.symbols.symbols.get(pid).ty);
            }
        }
        stmt_work.extend(func.body.iter().copied());
    }

    while let Some(sid) = stmt_work.pop() {
        if sid.index() >= stage.stmts.len() || !visited_stmts.insert(sid) {
            continue;
        }
        let stmt = stage.stmts.get(sid);
        if let HirStmtKind::LocalDecl { symbol, .. } = &stmt.kind
            && symbol.index() < stage.symbols.symbols.len()
        {
            referenced_types.insert(stage.symbols.symbols.get(*symbol).ty);
        }
        for_each_stmt_child_item(&stmt.kind, &mut |child| match child {
            HirStmtChild::Expr(e) => expr_work.push(e),
            HirStmtChild::Stmt(s) => stmt_work.push(s),
        });
    }

    while let Some(eid) = expr_work.pop() {
        if eid.index() >= stage.exprs.len() || !visited_exprs.insert(eid) {
            continue;
        }
        let expr = stage.exprs.get(eid);
        referenced_types.insert(expr.ty);
        if let HirExprKind::Compose { ty, .. } = &expr.kind {
            referenced_types.insert(*ty);
        } else if let HirExprKind::Call {
            target: CallTarget::TypeCtor(ty),
            ..
        } = &expr.kind
        {
            referenced_types.insert(*ty);
        }
        for_each_expr_child(&expr.kind, &mut |child| expr_work.push(child));
    }

    let mut ordered = Vec::new();
    let mut emitted = BTreeSet::new();
    let mut visiting = BTreeSet::new();
    for ty_id in referenced_types {
        collect_struct_deps(
            &stage.types,
            ty_id,
            &mut visiting,
            &mut emitted,
            &mut ordered,
            0,
        );
    }
    ordered
}

fn collect_struct_deps(
    types: &TypeArena,
    ty_id: TypeId,
    visiting: &mut BTreeSet<TypeId>,
    emitted: &mut BTreeSet<TypeId>,
    ordered: &mut Vec<TypeId>,
    depth: usize,
) {
    if depth > MAX_TYPE_DEPTH || ty_id.index() >= types.len() || emitted.contains(&ty_id) {
        return;
    }
    if !visiting.insert(ty_id) {
        return;
    }
    match types.get(ty_id) {
        Type::Array { elem, .. } => {
            collect_struct_deps(types, *elem, visiting, emitted, ordered, depth + 1);
        }
        Type::Struct(def) => {
            for field in &def.fields {
                collect_struct_deps(types, field.ty, visiting, emitted, ordered, depth + 1);
            }
            if is_emittable_named_struct(def) && emitted.insert(ty_id) {
                ordered.push(ty_id);
            }
        }
        Type::Void
        | Type::Scalar(_)
        | Type::Vector { .. }
        | Type::Matrix { .. }
        | Type::CombinedSampler { .. }
        | Type::Texture { .. }
        | Type::SamplerObject { .. }
        | Type::Image { .. }
        | Type::Atomic(_) => {}
    }
    visiting.remove(&ty_id);
}

fn struct_glsl_name(def: &StructDef) -> Option<(String, bool)> {
    let name = def.name.as_deref()?;
    if name.is_empty() || name.starts_with("gl_") {
        return None;
    }
    if let Some(suffix) = name.strip_prefix("$anon_") {
        return Some((format!("_anon_{suffix}"), true));
    }
    if name.starts_with("_anon_") {
        return Some((name.to_owned(), true));
    }
    Some((name.to_owned(), false))
}

fn is_emittable_named_struct(def: &StructDef) -> bool {
    !def.is_interface_block && struct_glsl_name(def).is_some()
}

fn collect_forward_called_functions(stage: &TypedStage) -> BTreeSet<HirFuncId> {
    let mut needed = BTreeSet::new();
    let mut visited_stmts: BTreeSet<HirStmtId> = BTreeSet::new();
    let mut visited_exprs: BTreeSet<HirExprId> = BTreeSet::new();
    let mut stmt_work: Vec<HirStmtId> = Vec::new();
    let mut expr_work: Vec<HirExprId> = Vec::new();

    for (caller_id, func) in stage.functions.iter() {
        visited_stmts.clear();
        visited_exprs.clear();
        stmt_work.clear();
        expr_work.clear();
        stmt_work.extend(func.body.iter().copied());

        while let Some(sid) = stmt_work.pop() {
            if sid.index() >= stage.stmts.len() || !visited_stmts.insert(sid) {
                continue;
            }
            for_each_stmt_child_item(&stage.stmts.get(sid).kind, &mut |child| match child {
                HirStmtChild::Expr(e) => expr_work.push(e),
                HirStmtChild::Stmt(s) => stmt_work.push(s),
            });
        }
        while let Some(eid) = expr_work.pop() {
            if eid.index() >= stage.exprs.len() || !visited_exprs.insert(eid) {
                continue;
            }
            let expr = stage.exprs.get(eid);
            if let HirExprKind::Call {
                target: CallTarget::User(callee_id),
                ..
            } = &expr.kind
                && callee_id.raw() > caller_id.raw()
                && callee_id.index() < stage.functions.len()
            {
                needed.insert(*callee_id);
            }
            for_each_expr_child(&expr.kind, &mut |c| expr_work.push(c));
        }
    }
    needed
}

fn peel_array_dims(types: &TypeArena, mut ty_id: TypeId) -> (TypeId, Vec<ArraySize>) {
    let mut dims = Vec::new();
    let mut visited = BTreeSet::new();
    for _ in 0..MAX_TYPE_DEPTH {
        if ty_id.index() >= types.len() || !visited.insert(ty_id) {
            break;
        }
        if let Type::Array { elem, size, .. } = types.get(ty_id) {
            dims.push(*size);
            ty_id = *elem;
        } else {
            break;
        }
    }
    (ty_id, dims)
}

fn write_array_dim(out: &mut String, dim: ArraySize) {
    match dim {
        ArraySize::Constant(n) => {
            let _ = write!(out, "[{n}]");
        }
        ArraySize::Runtime => out.push_str("[]"),
    }
}

fn format_type_expr(types: &TypeArena, id: TypeId, depth: usize) -> String {
    if depth > MAX_TYPE_DEPTH {
        return format!("<max-depth:type#{}>", id.raw());
    }
    if id.index() >= types.len() {
        return format!("<invalid:type#{}>", id.raw());
    }
    match types.get(id) {
        Type::Void => "void".to_owned(),
        Type::Scalar(s) => scalar_name(*s).to_owned(),
        Type::Vector { scalar, size } => {
            let prefix = match scalar {
                ScalarTy::Bool => "b",
                ScalarTy::I32 => "i",
                ScalarTy::U32 => "u",
                ScalarTy::F32 => "",
                ScalarTy::F64 => "d",
            };
            format!("{prefix}vec{}", size.count())
        }
        Type::Matrix { scalar, cols, rows } => {
            let prefix = match scalar {
                ScalarTy::F32 => "",
                ScalarTy::F64 => "d",
                ScalarTy::Bool => "/*bool*/",
                ScalarTy::I32 => "/*int*/",
                ScalarTy::U32 => "/*uint*/",
            };
            if cols == rows {
                format!("{prefix}mat{}", cols.count())
            } else {
                format!("{prefix}mat{}x{}", cols.count(), rows.count())
            }
        }
        Type::Array { .. } => {
            let (base, dims) = peel_array_dims(types, id);
            let mut s = format_type_expr(types, base, depth + 1);
            for dim in dims {
                write_array_dim(&mut s, dim);
            }
            s
        }
        Type::Struct(def) => {
            if let Some((glsl_name, _)) = struct_glsl_name(def) {
                glsl_name
            } else if let Some(name) = def.name.as_deref()
                && !name.is_empty()
            {
                name.to_owned()
            } else {
                let mut s = String::from("struct { ");
                for field in &def.fields {
                    let (base, dims) = peel_array_dims(types, field.ty);
                    let base_str = format_type_expr(types, base, depth + 1);
                    let _ = write!(s, "{base_str} {}", field.name);
                    for dim in dims {
                        write_array_dim(&mut s, dim);
                    }
                    s.push_str("; ");
                }
                s.push('}');
                s
            }
        }
        Type::CombinedSampler {
            dim,
            arrayed,
            multisampled,
            shadow,
            kind,
        } => format_opaque_type("sampler", *dim, *arrayed, *multisampled, *shadow, *kind),
        Type::Texture {
            dim,
            arrayed,
            multisampled,
            depth,
            kind,
        } => {
            let base = format_opaque_type("texture", *dim, *arrayed, *multisampled, false, *kind);
            if *depth {
                format!("{base} /* depth */")
            } else {
                base
            }
        }
        Type::SamplerObject { comparison } => {
            if *comparison {
                "samplerShadow".to_owned()
            } else {
                "sampler".to_owned()
            }
        }
        Type::Image {
            dim,
            arrayed,
            multisampled,
            kind,
            format: _,
            access: _,
        } => format_opaque_type("image", *dim, *arrayed, *multisampled, false, *kind),
        Type::Atomic(s) => format!("atomic<{}>", scalar_name(*s)),
    }
}

fn format_opaque_type(
    stem: &str,
    dim: ImageDim,
    arrayed: bool,
    multisampled: bool,
    shadow: bool,
    kind: SampledKind,
) -> String {
    let prefix = match kind {
        SampledKind::Float => "",
        SampledKind::Sint => "i",
        SampledKind::Uint => "u",
    };
    let dim_str = match dim {
        ImageDim::D1 => "1D",
        ImageDim::D2 => "2D",
        ImageDim::D3 => "3D",
        ImageDim::Cube => "Cube",
        ImageDim::Rect => "2DRect",
        ImageDim::Buffer => "Buffer",
    };
    let ms = if multisampled { "MS" } else { "" };
    let arr = if arrayed { "Array" } else { "" };
    let sh = if shadow { "Shadow" } else { "" };
    format!("{prefix}{stem}{dim_str}{ms}{arr}{sh}")
}

fn is_synthetic_symbol(sym: &Symbol) -> bool {
    !matches!(sym.kind, SymbolKind::Builtin(_))
        && (sym.span.is_synthetic()
            || sym.name.starts_with("hz_")
            || sym.name.starts_with("__")
            || sym.name.starts_with('$'))
}

fn is_synthetic_function(func: &HirFunction) -> bool {
    func.span.is_synthetic() || func.name.starts_with("hz_") || func.name.starts_with("__")
}

fn write_memory_qual(out: &mut String, m: MemoryQual) {
    if m.coherent {
        out.push_str("coherent ");
    }
    if m.volatile {
        out.push_str("volatile ");
    }
    if m.restrict {
        out.push_str("restrict ");
    }
    if m.readonly {
        out.push_str("readonly ");
    }
    if m.writeonly {
        out.push_str("writeonly ");
    }
}

fn push_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push_str("    ");
    }
}

const fn scalar_name(s: ScalarTy) -> &'static str {
    match s {
        ScalarTy::Bool => "bool",
        ScalarTy::I32 => "int",
        ScalarTy::U32 => "uint",
        ScalarTy::F32 => "float",
        ScalarTy::F64 => "double",
    }
}

const fn scalar_zero(s: ScalarTy) -> &'static str {
    match s {
        ScalarTy::Bool => "false",
        ScalarTy::I32 => "0",
        ScalarTy::U32 => "0u",
        ScalarTy::F32 => "0.0",
        ScalarTy::F64 => "0.0lf",
    }
}

fn format_f32(v: f32) -> String {
    if v.is_nan() {
        "/* NaN */ (0.0 / 0.0)".to_owned()
    } else if v.is_infinite() {
        if v.is_sign_positive() {
            "/* +inf */ (1.0 / 0.0)".to_owned()
        } else {
            "/* -inf */ (-1.0 / 0.0)".to_owned()
        }
    } else {
        let s = format!("{v:?}");
        if s.contains('.') || s.contains('e') || s.contains('E') {
            s
        } else {
            format!("{s}.0")
        }
    }
}

fn format_f64(v: f64) -> String {
    if v.is_nan() {
        "/* NaN */ (0.0lf / 0.0lf)".to_owned()
    } else if v.is_infinite() {
        if v.is_sign_positive() {
            "/* +inf */ (1.0lf / 0.0lf)".to_owned()
        } else {
            "/* -inf */ (-1.0lf / 0.0lf)".to_owned()
        }
    } else {
        let s = format!("{v:?}");
        if s.contains('.') || s.contains('e') || s.contains('E') {
            format!("{s}lf")
        } else {
            format!("{s}.0lf")
        }
    }
}

const fn layout_rule_name(rule: LayoutRule) -> &'static str {
    match rule {
        LayoutRule::Std140 => "std140",
        LayoutRule::Std430 => "std430",
        LayoutRule::Shared => "shared",
        LayoutRule::Packed => "packed",
    }
}

const fn interp_name(interp: Interpolation) -> &'static str {
    match interp {
        Interpolation::Perspective => "smooth",
        Interpolation::Linear => "noperspective",
        Interpolation::Flat => "flat",
    }
}

const fn sampling_name(s: Sampling) -> &'static str {
    match s {
        Sampling::Center => "center",
        Sampling::Centroid => "centroid",
        Sampling::Sample => "sample",
    }
}

const fn sampling_keyword(s: Sampling) -> Option<&'static str> {
    match s {
        Sampling::Center => None,
        Sampling::Centroid => Some("centroid"),
        Sampling::Sample => Some("sample"),
    }
}

const fn param_dir_name(dir: ParamDir) -> &'static str {
    match dir {
        ParamDir::In => "in",
        ParamDir::Out => "out",
        ParamDir::InOut => "inout",
    }
}

const fn depth_layout_name(d: DepthLayout) -> &'static str {
    match d {
        DepthLayout::Any => "depth_any",
        DepthLayout::Greater => "depth_greater",
        DepthLayout::Less => "depth_less",
        DepthLayout::Unchanged => "depth_unchanged",
    }
}

const fn binary_op_info(op: BinaryOp) -> (&'static str, u8) {
    match op {
        BinaryOp::Mul => ("*", PREC_MUL),
        BinaryOp::Div => ("/", PREC_MUL),
        BinaryOp::Mod => ("%", PREC_MUL),
        BinaryOp::Add => ("+", PREC_ADD),
        BinaryOp::Sub => ("-", PREC_ADD),
        BinaryOp::Shl => ("<<", PREC_SHIFT),
        BinaryOp::Shr => (">>", PREC_SHIFT),
        BinaryOp::Lt => ("<", PREC_REL),
        BinaryOp::Gt => (">", PREC_REL),
        BinaryOp::Le => ("<=", PREC_REL),
        BinaryOp::Ge => (">=", PREC_REL),
        BinaryOp::Eq => ("==", PREC_EQ),
        BinaryOp::Ne => ("!=", PREC_EQ),
        BinaryOp::BitAnd => ("&", PREC_BIT_AND),
        BinaryOp::BitXor => ("^", PREC_BIT_XOR),
        BinaryOp::BitOr => ("|", PREC_BIT_OR),
        BinaryOp::LogAnd => ("&&", PREC_LOG_AND),
        BinaryOp::LogXor => ("^^", PREC_LOG_XOR),
        BinaryOp::LogOr => ("||", PREC_LOG_OR),
    }
}

const fn assign_op_str(op: AssignOp) -> &'static str {
    match op {
        AssignOp::Assign => "=",
        AssignOp::AddAssign => "+=",
        AssignOp::SubAssign => "-=",
        AssignOp::MulAssign => "*=",
        AssignOp::DivAssign => "/=",
        AssignOp::ModAssign => "%=",
        AssignOp::ShlAssign => "<<=",
        AssignOp::ShrAssign => ">>=",
        AssignOp::BitAndAssign => "&=",
        AssignOp::BitXorAssign => "^=",
        AssignOp::BitOrAssign => "|=",
    }
}

fn format_barrier(mask: BarrierMask) -> String {
    match (
        mask.execution_workgroup,
        mask.memory_workgroup,
        mask.memory_storage,
        mask.memory_texture,
        mask.execution_subgroup,
    ) {
        (true, true, false, false, false) => "barrier()".to_owned(),
        (false, false, false, false, true) => "subgroupBarrier()".to_owned(),
        (false, true, true, true, false) => "memoryBarrier()".to_owned(),
        (false, false, true, false, false) => "memoryBarrierBuffer()".to_owned(),
        (false, true, false, false, false) => "memoryBarrierShared()".to_owned(),
        (false, false, false, true, false) => "memoryBarrierImage()".to_owned(),
        _ => {
            let mut flags = Vec::new();
            if mask.execution_workgroup {
                flags.push("exec_wg");
            }
            if mask.memory_workgroup {
                flags.push("mem_wg");
            }
            if mask.memory_storage {
                flags.push("mem_storage");
            }
            if mask.memory_texture {
                flags.push("mem_texture");
            }
            if mask.execution_subgroup {
                flags.push("exec_subgroup");
            }
            format!("__barrier({})", flags.join(", "))
        }
    }
}

const fn builtin_var_name(var: BuiltinVar) -> &'static str {
    match var {
        BuiltinVar::VertexId => "gl_VertexID",
        BuiltinVar::VertexIndex => "gl_VertexIndex",
        BuiltinVar::InstanceId => "gl_InstanceID",
        BuiltinVar::InstanceIndex => "gl_InstanceIndex",
        BuiltinVar::DrawId => "gl_DrawID",
        BuiltinVar::BaseVertex => "gl_BaseVertex",
        BuiltinVar::BaseInstance => "gl_BaseInstance",
        BuiltinVar::Position => "gl_Position",
        BuiltinVar::PointSize => "gl_PointSize",
        BuiltinVar::ClipVertex => "gl_ClipVertex",
        BuiltinVar::ClipDistance => "gl_ClipDistance",
        BuiltinVar::CullDistance => "gl_CullDistance",
        BuiltinVar::Vertex => "gl_Vertex",
        BuiltinVar::Normal => "gl_Normal",
        BuiltinVar::Color => "gl_Color",
        BuiltinVar::SecondaryColor => "gl_SecondaryColor",
        BuiltinVar::MultiTexCoord0 => "gl_MultiTexCoord0",
        BuiltinVar::MultiTexCoord1 => "gl_MultiTexCoord1",
        BuiltinVar::MultiTexCoord2 => "gl_MultiTexCoord2",
        BuiltinVar::MultiTexCoord3 => "gl_MultiTexCoord3",
        BuiltinVar::MultiTexCoord4 => "gl_MultiTexCoord4",
        BuiltinVar::MultiTexCoord5 => "gl_MultiTexCoord5",
        BuiltinVar::MultiTexCoord6 => "gl_MultiTexCoord6",
        BuiltinVar::MultiTexCoord7 => "gl_MultiTexCoord7",
        BuiltinVar::FogCoord => "gl_FogCoord",
        BuiltinVar::FrontColor => "gl_FrontColor",
        BuiltinVar::BackColor => "gl_BackColor",
        BuiltinVar::FrontSecondaryColor => "gl_FrontSecondaryColor",
        BuiltinVar::BackSecondaryColor => "gl_BackSecondaryColor",
        BuiltinVar::TexCoord => "gl_TexCoord",
        BuiltinVar::FogFragCoord => "gl_FogFragCoord",
        BuiltinVar::ModelViewMatrix => "gl_ModelViewMatrix",
        BuiltinVar::ProjectionMatrix => "gl_ProjectionMatrix",
        BuiltinVar::ModelViewProjectionMatrix => "gl_ModelViewProjectionMatrix",
        BuiltinVar::TextureMatrix => "gl_TextureMatrix",
        BuiltinVar::NormalMatrix => "gl_NormalMatrix",
        BuiltinVar::ModelViewMatrixInverse => "gl_ModelViewMatrixInverse",
        BuiltinVar::ProjectionMatrixInverse => "gl_ProjectionMatrixInverse",
        BuiltinVar::ModelViewProjectionMatrixInverse => "gl_ModelViewProjectionMatrixInverse",
        BuiltinVar::TextureMatrixInverse => "gl_TextureMatrixInverse",
        BuiltinVar::ModelViewMatrixTranspose => "gl_ModelViewMatrixTranspose",
        BuiltinVar::ProjectionMatrixTranspose => "gl_ProjectionMatrixTranspose",
        BuiltinVar::ModelViewProjectionMatrixTranspose => "gl_ModelViewProjectionMatrixTranspose",
        BuiltinVar::TextureMatrixTranspose => "gl_TextureMatrixTranspose",
        BuiltinVar::ModelViewMatrixInverseTranspose => "gl_ModelViewMatrixInverseTranspose",
        BuiltinVar::ProjectionMatrixInverseTranspose => "gl_ProjectionMatrixInverseTranspose",
        BuiltinVar::ModelViewProjectionMatrixInverseTranspose => {
            "gl_ModelViewProjectionMatrixInverseTranspose"
        }
        BuiltinVar::TextureMatrixInverseTranspose => "gl_TextureMatrixInverseTranspose",
        BuiltinVar::Fog => "gl_Fog",
        BuiltinVar::GlIn => "gl_in",
        BuiltinVar::GlOut => "gl_out",
        BuiltinVar::PrimitiveIdIn => "gl_PrimitiveIDIn",
        BuiltinVar::PrimitiveId => "gl_PrimitiveID",
        BuiltinVar::InvocationId => "gl_InvocationID",
        BuiltinVar::Layer => "gl_Layer",
        BuiltinVar::ViewportIndex => "gl_ViewportIndex",
        BuiltinVar::PatchVerticesIn => "gl_PatchVerticesIn",
        BuiltinVar::TessLevelOuter => "gl_TessLevelOuter",
        BuiltinVar::TessLevelInner => "gl_TessLevelInner",
        BuiltinVar::TessCoord => "gl_TessCoord",
        BuiltinVar::FragCoord => "gl_FragCoord",
        BuiltinVar::FrontFacing => "gl_FrontFacing",
        BuiltinVar::PointCoord => "gl_PointCoord",
        BuiltinVar::SampleId => "gl_SampleID",
        BuiltinVar::SamplePosition => "gl_SamplePosition",
        BuiltinVar::SampleMaskIn => "gl_SampleMaskIn",
        BuiltinVar::SampleMask => "gl_SampleMask",
        BuiltinVar::FragDepth => "gl_FragDepth",
        BuiltinVar::FragColor => "gl_FragColor",
        BuiltinVar::FragData => "gl_FragData",
        BuiltinVar::HelperInvocation => "gl_HelperInvocation",
        BuiltinVar::NumWorkGroups => "gl_NumWorkGroups",
        BuiltinVar::WorkGroupSize => "gl_WorkGroupSize",
        BuiltinVar::WorkGroupId => "gl_WorkGroupID",
        BuiltinVar::LocalInvocationId => "gl_LocalInvocationID",
        BuiltinVar::GlobalInvocationId => "gl_GlobalInvocationID",
        BuiltinVar::LocalInvocationIndex => "gl_LocalInvocationIndex",
        BuiltinVar::NumSubgroups => "gl_NumSubgroups",
        BuiltinVar::SubgroupId => "gl_SubgroupID",
        BuiltinVar::SubgroupSize => "gl_SubgroupSize",
        BuiltinVar::SubgroupInvocationId => "gl_SubgroupInvocationID",
        BuiltinVar::SubgroupEqMask => "gl_SubgroupEqMask",
        BuiltinVar::SubgroupGeMask => "gl_SubgroupGeMask",
        BuiltinVar::SubgroupGtMask => "gl_SubgroupGtMask",
        BuiltinVar::SubgroupLeMask => "gl_SubgroupLeMask",
        BuiltinVar::SubgroupLtMask => "gl_SubgroupLtMask",
        BuiltinVar::Limit(limit) => limit.name(),
        BuiltinVar::State(state) => state.name(),
    }
}

const fn builtin_fn_name(builtin: BuiltinFn) -> &'static str {
    match builtin {
        BuiltinFn::Radians => "radians",
        BuiltinFn::Degrees => "degrees",
        BuiltinFn::Sin => "sin",
        BuiltinFn::Cos => "cos",
        BuiltinFn::Tan => "tan",
        BuiltinFn::Asin => "asin",
        BuiltinFn::Acos => "acos",
        BuiltinFn::Atan => "atan",
        BuiltinFn::Sinh => "sinh",
        BuiltinFn::Cosh => "cosh",
        BuiltinFn::Tanh => "tanh",
        BuiltinFn::Asinh => "asinh",
        BuiltinFn::Acosh => "acosh",
        BuiltinFn::Atanh => "atanh",
        BuiltinFn::Pow => "pow",
        BuiltinFn::Exp => "exp",
        BuiltinFn::Log => "log",
        BuiltinFn::Exp2 => "exp2",
        BuiltinFn::Log2 => "log2",
        BuiltinFn::Sqrt => "sqrt",
        BuiltinFn::InverseSqrt => "inversesqrt",
        BuiltinFn::Abs => "abs",
        BuiltinFn::Sign => "sign",
        BuiltinFn::Floor => "floor",
        BuiltinFn::Trunc => "trunc",
        BuiltinFn::Round => "round",
        BuiltinFn::RoundEven => "roundEven",
        BuiltinFn::Ceil => "ceil",
        BuiltinFn::Fract => "fract",
        BuiltinFn::Mod => "mod",
        BuiltinFn::Modf => "modf",
        BuiltinFn::Min => "min",
        BuiltinFn::Max => "max",
        BuiltinFn::Min3 => "min3",
        BuiltinFn::Max3 => "max3",
        BuiltinFn::Mid3 => "mid3",
        BuiltinFn::Clamp => "clamp",
        BuiltinFn::Mix => "mix",
        BuiltinFn::Step => "step",
        BuiltinFn::SmoothStep => "smoothstep",
        BuiltinFn::IsNan => "isnan",
        BuiltinFn::IsInf => "isinf",
        BuiltinFn::FloatBitsToInt => "floatBitsToInt",
        BuiltinFn::FloatBitsToUint => "floatBitsToUint",
        BuiltinFn::IntBitsToFloat => "intBitsToFloat",
        BuiltinFn::UintBitsToFloat => "uintBitsToFloat",
        BuiltinFn::Fma => "fma",
        BuiltinFn::Frexp => "frexp",
        BuiltinFn::Ldexp => "ldexp",
        BuiltinFn::PackUnorm2x16 => "packUnorm2x16",
        BuiltinFn::PackSnorm2x16 => "packSnorm2x16",
        BuiltinFn::PackUnorm4x8 => "packUnorm4x8",
        BuiltinFn::PackSnorm4x8 => "packSnorm4x8",
        BuiltinFn::UnpackUnorm2x16 => "unpackUnorm2x16",
        BuiltinFn::UnpackSnorm2x16 => "unpackSnorm2x16",
        BuiltinFn::UnpackUnorm4x8 => "unpackUnorm4x8",
        BuiltinFn::UnpackSnorm4x8 => "unpackSnorm4x8",
        BuiltinFn::PackHalf2x16 => "packHalf2x16",
        BuiltinFn::UnpackHalf2x16 => "unpackHalf2x16",
        BuiltinFn::PackDouble2x32 => "packDouble2x32",
        BuiltinFn::UnpackDouble2x32 => "unpackDouble2x32",
        BuiltinFn::Length => "length",
        BuiltinFn::Distance => "distance",
        BuiltinFn::Dot => "dot",
        BuiltinFn::Cross => "cross",
        BuiltinFn::Normalize => "normalize",
        BuiltinFn::Ftransform => "ftransform",
        BuiltinFn::FaceForward => "faceforward",
        BuiltinFn::Reflect => "reflect",
        BuiltinFn::Refract => "refract",
        BuiltinFn::MatrixCompMult => "matrixCompMult",
        BuiltinFn::OuterProduct => "outerProduct",
        BuiltinFn::Transpose => "transpose",
        BuiltinFn::Determinant => "determinant",
        BuiltinFn::Inverse => "inverse",
        BuiltinFn::LessThan => "lessThan",
        BuiltinFn::LessThanEqual => "lessThanEqual",
        BuiltinFn::GreaterThan => "greaterThan",
        BuiltinFn::GreaterThanEqual => "greaterThanEqual",
        BuiltinFn::Equal => "equal",
        BuiltinFn::NotEqual => "notEqual",
        BuiltinFn::Any => "any",
        BuiltinFn::All => "all",
        BuiltinFn::Not => "not",
        BuiltinFn::UaddCarry => "uaddCarry",
        BuiltinFn::UsubBorrow => "usubBorrow",
        BuiltinFn::UmulExtended => "umulExtended",
        BuiltinFn::ImulExtended => "imulExtended",
        BuiltinFn::BitfieldExtract => "bitfieldExtract",
        BuiltinFn::BitfieldInsert => "bitfieldInsert",
        BuiltinFn::BitfieldReverse => "bitfieldReverse",
        BuiltinFn::BitCount => "bitCount",
        BuiltinFn::FindLSB => "findLSB",
        BuiltinFn::FindMSB => "findMSB",
        BuiltinFn::TextureSize => "textureSize",
        BuiltinFn::TextureQueryLod => "textureQueryLod",
        BuiltinFn::TextureQueryLevels => "textureQueryLevels",
        BuiltinFn::TextureSamples => "textureSamples",
        BuiltinFn::Texture => "texture",
        BuiltinFn::TextureProj => "textureProj",
        BuiltinFn::TextureLod => "textureLod",
        BuiltinFn::TextureOffset => "textureOffset",
        BuiltinFn::TexelFetch => "texelFetch",
        BuiltinFn::TexelFetchOffset => "texelFetchOffset",
        BuiltinFn::TextureProjOffset => "textureProjOffset",
        BuiltinFn::TextureLodOffset => "textureLodOffset",
        BuiltinFn::TextureProjLod => "textureProjLod",
        BuiltinFn::TextureProjLodOffset => "textureProjLodOffset",
        BuiltinFn::TextureGrad => "textureGrad",
        BuiltinFn::TextureGradOffset => "textureGradOffset",
        BuiltinFn::TextureProjGrad => "textureProjGrad",
        BuiltinFn::TextureProjGradOffset => "textureProjGradOffset",
        BuiltinFn::TextureGather => "textureGather",
        BuiltinFn::TextureGatherOffset => "textureGatherOffset",
        BuiltinFn::TextureGatherOffsets => "textureGatherOffsets",
        BuiltinFn::Texture1D => "texture1D",
        BuiltinFn::Texture1DProj => "texture1DProj",
        BuiltinFn::Texture1DLod => "texture1DLod",
        BuiltinFn::Texture1DProjLod => "texture1DProjLod",
        BuiltinFn::Texture2D => "texture2D",
        BuiltinFn::Texture2DProj => "texture2DProj",
        BuiltinFn::Texture2DLod => "texture2DLod",
        BuiltinFn::Texture2DProjLod => "texture2DProjLod",
        BuiltinFn::Texture2DGrad => "texture2DGrad",
        BuiltinFn::Texture2DProjGrad => "texture2DProjGrad",
        BuiltinFn::Texture3D => "texture3D",
        BuiltinFn::Texture3DProj => "texture3DProj",
        BuiltinFn::Texture3DLod => "texture3DLod",
        BuiltinFn::Texture3DProjLod => "texture3DProjLod",
        BuiltinFn::TextureCube => "textureCube",
        BuiltinFn::TextureCubeLod => "textureCubeLod",
        BuiltinFn::Shadow1D => "shadow1D",
        BuiltinFn::Shadow2D => "shadow2D",
        BuiltinFn::Shadow1DProj => "shadow1DProj",
        BuiltinFn::Shadow2DProj => "shadow2DProj",
        BuiltinFn::Shadow1DLod => "shadow1DLod",
        BuiltinFn::Shadow2DLod => "shadow2DLod",
        BuiltinFn::Shadow1DProjLod => "shadow1DProjLod",
        BuiltinFn::Shadow2DProjLod => "shadow2DProjLod",
        BuiltinFn::TextureSize1D => "textureSize1D",
        BuiltinFn::TextureSize2D => "textureSize2D",
        BuiltinFn::TextureSize3D => "textureSize3D",
        BuiltinFn::TextureSizeCube => "textureSizeCube",
        BuiltinFn::TextureSize2DArray => "textureSize2DArray",
        BuiltinFn::AtomicAdd => "atomicAdd",
        BuiltinFn::AtomicMin => "atomicMin",
        BuiltinFn::AtomicMax => "atomicMax",
        BuiltinFn::AtomicAnd => "atomicAnd",
        BuiltinFn::AtomicOr => "atomicOr",
        BuiltinFn::AtomicXor => "atomicXor",
        BuiltinFn::AtomicExchange => "atomicExchange",
        BuiltinFn::AtomicCompSwap => "atomicCompSwap",
        BuiltinFn::ImageSize => "imageSize",
        BuiltinFn::ImageSamples => "imageSamples",
        BuiltinFn::ImageLoad => "imageLoad",
        BuiltinFn::ImageStore => "imageStore",
        BuiltinFn::ImageAtomicAdd => "imageAtomicAdd",
        BuiltinFn::ImageAtomicMin => "imageAtomicMin",
        BuiltinFn::ImageAtomicMax => "imageAtomicMax",
        BuiltinFn::ImageAtomicAnd => "imageAtomicAnd",
        BuiltinFn::ImageAtomicOr => "imageAtomicOr",
        BuiltinFn::ImageAtomicXor => "imageAtomicXor",
        BuiltinFn::ImageAtomicExchange => "imageAtomicExchange",
        BuiltinFn::ImageAtomicCompSwap => "imageAtomicCompSwap",
        BuiltinFn::DFdx => "dFdx",
        BuiltinFn::DFdy => "dFdy",
        BuiltinFn::DFdxFine => "dFdxFine",
        BuiltinFn::DFdyFine => "dFdyFine",
        BuiltinFn::DFdxCoarse => "dFdxCoarse",
        BuiltinFn::DFdyCoarse => "dFdyCoarse",
        BuiltinFn::Fwidth => "fwidth",
        BuiltinFn::FwidthFine => "fwidthFine",
        BuiltinFn::FwidthCoarse => "fwidthCoarse",
        BuiltinFn::InterpolateAtCentroid => "interpolateAtCentroid",
        BuiltinFn::InterpolateAtSample => "interpolateAtSample",
        BuiltinFn::InterpolateAtOffset => "interpolateAtOffset",
        BuiltinFn::Noise1 => "noise1",
        BuiltinFn::Noise2 => "noise2",
        BuiltinFn::Noise3 => "noise3",
        BuiltinFn::Noise4 => "noise4",
        BuiltinFn::EmitVertex => "EmitVertex",
        BuiltinFn::EndPrimitive => "EndPrimitive",
        BuiltinFn::EmitStreamVertex => "EmitStreamVertex",
        BuiltinFn::EndStreamPrimitive => "EndStreamPrimitive",
        BuiltinFn::Barrier => "barrier",
        BuiltinFn::MemoryBarrier => "memoryBarrier",
        BuiltinFn::MemoryBarrierAtomicCounter => "memoryBarrierAtomicCounter",
        BuiltinFn::MemoryBarrierBuffer => "memoryBarrierBuffer",
        BuiltinFn::MemoryBarrierShared => "memoryBarrierShared",
        BuiltinFn::MemoryBarrierImage => "memoryBarrierImage",
        BuiltinFn::GroupMemoryBarrier => "groupMemoryBarrier",
        BuiltinFn::SubgroupBarrier => "subgroupBarrier",
        BuiltinFn::SubgroupMemoryBarrier => "subgroupMemoryBarrier",
        BuiltinFn::SubgroupMemoryBarrierBuffer => "subgroupMemoryBarrierBuffer",
        BuiltinFn::SubgroupMemoryBarrierShared => "subgroupMemoryBarrierShared",
        BuiltinFn::SubgroupMemoryBarrierImage => "subgroupMemoryBarrierImage",
        BuiltinFn::SubgroupElect => "subgroupElect",
        BuiltinFn::SubgroupAll => "subgroupAll",
        BuiltinFn::SubgroupAny => "subgroupAny",
        BuiltinFn::SubgroupAllEqual => "subgroupAllEqual",
        BuiltinFn::SubgroupBroadcast => "subgroupBroadcast",
        BuiltinFn::SubgroupBroadcastFirst => "subgroupBroadcastFirst",
        BuiltinFn::SubgroupBallot => "subgroupBallot",
        BuiltinFn::SubgroupInverseBallot => "subgroupInverseBallot",
        BuiltinFn::SubgroupBallotBitExtract => "subgroupBallotBitExtract",
        BuiltinFn::SubgroupBallotBitCount => "subgroupBallotBitCount",
        BuiltinFn::SubgroupBallotInclusiveBitCount => "subgroupBallotInclusiveBitCount",
        BuiltinFn::SubgroupBallotExclusiveBitCount => "subgroupBallotExclusiveBitCount",
        BuiltinFn::SubgroupBallotFindLSB => "subgroupBallotFindLSB",
        BuiltinFn::SubgroupBallotFindMSB => "subgroupBallotFindMSB",
        BuiltinFn::SubgroupShuffle => "subgroupShuffle",
        BuiltinFn::SubgroupShuffleXor => "subgroupShuffleXor",
        BuiltinFn::SubgroupShuffleUp => "subgroupShuffleUp",
        BuiltinFn::SubgroupShuffleDown => "subgroupShuffleDown",
        BuiltinFn::SubgroupAdd => "subgroupAdd",
        BuiltinFn::SubgroupMul => "subgroupMul",
        BuiltinFn::SubgroupMin => "subgroupMin",
        BuiltinFn::SubgroupMax => "subgroupMax",
        BuiltinFn::SubgroupAnd => "subgroupAnd",
        BuiltinFn::SubgroupOr => "subgroupOr",
        BuiltinFn::SubgroupXor => "subgroupXor",
        BuiltinFn::SubgroupInclusiveAdd => "subgroupInclusiveAdd",
        BuiltinFn::SubgroupInclusiveMul => "subgroupInclusiveMul",
        BuiltinFn::SubgroupInclusiveMin => "subgroupInclusiveMin",
        BuiltinFn::SubgroupInclusiveMax => "subgroupInclusiveMax",
        BuiltinFn::SubgroupInclusiveAnd => "subgroupInclusiveAnd",
        BuiltinFn::SubgroupInclusiveOr => "subgroupInclusiveOr",
        BuiltinFn::SubgroupInclusiveXor => "subgroupInclusiveXor",
        BuiltinFn::SubgroupExclusiveAdd => "subgroupExclusiveAdd",
        BuiltinFn::SubgroupExclusiveMul => "subgroupExclusiveMul",
        BuiltinFn::SubgroupExclusiveMin => "subgroupExclusiveMin",
        BuiltinFn::SubgroupExclusiveMax => "subgroupExclusiveMax",
        BuiltinFn::SubgroupExclusiveAnd => "subgroupExclusiveAnd",
        BuiltinFn::SubgroupExclusiveOr => "subgroupExclusiveOr",
        BuiltinFn::SubgroupExclusiveXor => "subgroupExclusiveXor",
        BuiltinFn::SubgroupQuadBroadcast => "subgroupQuadBroadcast",
        BuiltinFn::SubgroupQuadSwapHorizontal => "subgroupQuadSwapHorizontal",
        BuiltinFn::SubgroupQuadSwapVertical => "subgroupQuadSwapVertical",
        BuiltinFn::SubgroupQuadSwapDiagonal => "subgroupQuadSwapDiagonal",
    }
}
