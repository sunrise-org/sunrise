use std::fmt::Write as _;

use crate::debug_dump::{DumpArtifactKind, format_type_for_arena, stage_slug};
use crate::diag::{Diagnostic, Severity};
use crate::result::{
    CommentDirectiveEntry, ConstDirectiveEntry, ProgramReflection, StageModule, UsedResources,
};
use crate::stage::{StageKind, StageMask};

pub fn format_naga_module(stage_mod: &StageModule) -> (DumpArtifactKind, String) {
    match naga::back::wgsl::write_string(
        &stage_mod.module,
        &stage_mod.info,
        naga::back::wgsl::WriterFlags::empty(),
    ) {
        Ok(wgsl) => (DumpArtifactKind::NagaWgsl, wgsl),
        Err(err) => {
            let reason = format!(
                "stage={}, entry_point={}: {err}",
                stage_slug(stage_mod.stage),
                stage_mod.entry_point
            );
            (
                DumpArtifactKind::NagaIr,
                format_naga_structural(&stage_mod.module, Some(&reason)),
            )
        }
    }
}

pub fn format_naga_structural(module: &naga::Module, fallback_reason: Option<&str>) -> String {
    let mut out = String::new();
    if let Some(reason) = fallback_reason {
        let _ = writeln!(out, "// WGSL writer rejected module ({reason})");
    }
    let _ = writeln!(out, "// Structural Naga IR dump");

    if !module.types.is_empty() {
        let _ = writeln!(out, "\n[types]");
        for (handle, ty) in module.types.iter() {
            let name = ty.name.as_deref().unwrap_or("<anon>");
            let _ = writeln!(out, "  t{} ({name}): {:?}", handle.index(), ty.inner);
        }
    }

    if !module.constants.is_empty() {
        let _ = writeln!(out, "\n[constants]");
        for (handle, c) in module.constants.iter() {
            let name = c.name.as_deref().unwrap_or("<anon>");
            let _ = writeln!(
                out,
                "  c{} ({name}): ty=t{}, init=ge{}",
                handle.index(),
                c.ty.index(),
                c.init.index()
            );
        }
    }

    if !module.overrides.is_empty() {
        let _ = writeln!(out, "\n[overrides]");
        for (handle, ov) in module.overrides.iter() {
            let name = ov.name.as_deref().unwrap_or("<anon>");
            let _ = writeln!(
                out,
                "  o{} ({name}): id={:?}, ty=t{}, init={:?}",
                handle.index(),
                ov.id,
                ov.ty.index(),
                ov.init.map(|h| h.index())
            );
        }
    }

    if !module.global_expressions.is_empty() {
        let _ = writeln!(out, "\n[global_expressions]");
        for (handle, expr) in module.global_expressions.iter() {
            let _ = writeln!(out, "  ge{}: {expr:?}", handle.index());
        }
    }

    if !module.global_variables.is_empty() {
        let _ = writeln!(out, "\n[global_variables]");
        for (handle, gv) in module.global_variables.iter() {
            let name = gv.name.as_deref().unwrap_or("<anon>");
            let _ = write!(
                out,
                "  g{} ({name}): space={:?}, ty=t{}",
                handle.index(),
                gv.space,
                gv.ty.index()
            );
            if let Some(binding) = &gv.binding {
                let _ = write!(
                    out,
                    ", @group({}) @binding({})",
                    binding.group, binding.binding
                );
            }
            if let Some(init) = gv.init {
                let _ = write!(out, ", init=ge{}", init.index());
            }
            out.push('\n');
        }
    }

    if !module.functions.is_empty() {
        let _ = writeln!(out, "\n[functions]");
        for (handle, func) in module.functions.iter() {
            let name = func.name.as_deref().unwrap_or("<anon>");
            let _ = writeln!(out, "  fn f{} {name}:", handle.index());
            write_naga_function(&mut out, func, 2);
        }
    }

    if !module.entry_points.is_empty() {
        let _ = writeln!(out, "\n[entry_points]");
        for ep in &module.entry_points {
            let _ = write!(
                out,
                "  entry {:?} {} (workgroup_size={:?}",
                ep.stage, ep.name, ep.workgroup_size
            );
            if let Some(edt) = &ep.early_depth_test {
                let _ = write!(out, ", early_depth_test={edt:?}");
            }
            let _ = writeln!(out, "):");
            write_naga_function(&mut out, &ep.function, 2);
        }
    }

    out
}

fn write_naga_function(out: &mut String, func: &naga::Function, indent: usize) {
    let pad = "  ".repeat(indent);
    if !func.arguments.is_empty() {
        let _ = writeln!(out, "{pad}arguments:");
        for (idx, arg) in func.arguments.iter().enumerate() {
            let name = arg.name.as_deref().unwrap_or("<anon>");
            let _ = write!(out, "{pad}  arg{idx} ({name}): ty=t{}", arg.ty.index());
            if let Some(b) = &arg.binding {
                let _ = write!(out, ", binding={b:?}");
            }
            out.push('\n');
        }
    }
    if let Some(res) = &func.result {
        let _ = write!(out, "{pad}result: ty=t{}", res.ty.index());
        if let Some(b) = &res.binding {
            let _ = write!(out, ", binding={b:?}");
        }
        out.push('\n');
    }
    if !func.local_variables.is_empty() {
        let _ = writeln!(out, "{pad}locals:");
        for (handle, lv) in func.local_variables.iter() {
            let name = lv.name.as_deref().unwrap_or("<anon>");
            let _ = write!(
                out,
                "{pad}  l{} ({name}): ty=t{}",
                handle.index(),
                lv.ty.index()
            );
            if let Some(init) = lv.init {
                let _ = write!(out, ", init=e{}", init.index());
            }
            out.push('\n');
        }
    }
    if !func.expressions.is_empty() {
        let _ = writeln!(out, "{pad}expressions:");
        for (handle, expr) in func.expressions.iter() {
            let _ = writeln!(out, "{pad}  e{}: {expr:?}", handle.index());
        }
    }
    let _ = writeln!(out, "{pad}body:");
    write_naga_block(out, &func.body, indent + 1);
}

fn write_naga_block(out: &mut String, block: &naga::Block, indent: usize) {
    enum Work<'a> {
        Stmt(&'a naga::Statement, usize),
        Header(&'static str, usize),
        SwitchHeader(naga::SwitchValue, bool, usize),
    }

    let mut stack: Vec<Work<'_>> = Vec::with_capacity(block.len());
    for stmt in block.iter().rev() {
        stack.push(Work::Stmt(stmt, indent));
    }

    while let Some(item) = stack.pop() {
        match item {
            Work::Header(label, ind) => {
                let _ = writeln!(out, "{}{label}", "  ".repeat(ind));
            }
            Work::SwitchHeader(val, ft, ind) => {
                let _ = writeln!(
                    out,
                    "{}case {val:?}{}:",
                    "  ".repeat(ind),
                    if ft { " (fallthrough)" } else { "" }
                );
            }
            Work::Stmt(stmt, ind) => {
                let pad = "  ".repeat(ind);
                match stmt {
                    naga::Statement::Block(inner) => {
                        let _ = writeln!(out, "{pad}block:");
                        for s in inner.iter().rev() {
                            stack.push(Work::Stmt(s, ind + 1));
                        }
                    }
                    naga::Statement::If {
                        condition,
                        accept,
                        reject,
                    } => {
                        let _ = writeln!(out, "{pad}if e{}:", condition.index());
                        if !reject.is_empty() {
                            for s in reject.iter().rev() {
                                stack.push(Work::Stmt(s, ind + 1));
                            }
                            stack.push(Work::Header("else:", ind));
                        }
                        for s in accept.iter().rev() {
                            stack.push(Work::Stmt(s, ind + 1));
                        }
                    }
                    naga::Statement::Switch { selector, cases } => {
                        let _ = writeln!(out, "{pad}switch e{}:", selector.index());
                        for c in cases.iter().rev() {
                            for s in c.body.iter().rev() {
                                stack.push(Work::Stmt(s, ind + 2));
                            }
                            stack.push(Work::SwitchHeader(c.value, c.fall_through, ind + 1));
                        }
                    }
                    naga::Statement::Loop {
                        body,
                        continuing,
                        break_if,
                    } => {
                        let _ = write!(out, "{pad}loop");
                        if let Some(bi) = break_if {
                            let _ = write!(out, " (break_if=e{})", bi.index());
                        }
                        let _ = writeln!(out, ":");
                        if !continuing.is_empty() {
                            for s in continuing.iter().rev() {
                                stack.push(Work::Stmt(s, ind + 1));
                            }
                            stack.push(Work::Header("continuing:", ind));
                        }
                        for s in body.iter().rev() {
                            stack.push(Work::Stmt(s, ind + 1));
                        }
                    }
                    other => {
                        let _ = writeln!(out, "{pad}{other:?}");
                    }
                }
            }
        }
    }
}

pub fn format_diagnostics(diagnostics: &[Diagnostic]) -> String {
    if diagnostics.is_empty() {
        return "(no diagnostics)\n".to_owned();
    }
    let mut out = String::new();
    for diag in diagnostics {
        let sev = match diag.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "note",
        };
        let stage = diag.stage.map(stage_slug).unwrap_or("program");
        let _ = writeln!(out, "[{sev}] [{:?}] [{stage}] {diag}", diag.code);
        for note in &diag.notes {
            match (&note.file, note.line, note.column) {
                (Some(file), Some(line), Some(col)) if line > 0 && col > 0 => {
                    let _ = writeln!(out, "  note: {file}:{line}:{col}: {}", note.message);
                }
                (Some(file), Some(line), _) if line > 0 => {
                    let _ = writeln!(out, "  note: {file}:{line}: {}", note.message);
                }
                (Some(file), _, _) if !file.is_empty() => {
                    let _ = writeln!(out, "  note: {file}: {}", note.message);
                }
                _ => {
                    let _ = writeln!(out, "  note: {}", note.message);
                }
            }
        }
    }
    out
}

pub fn format_reflection(
    reflection: &ProgramReflection,
    used: &UsedResources,
    const_directives: &[ConstDirectiveEntry],
    comment_directives: &[CommentDirectiveEntry],
) -> String {
    let mut out = String::new();
    let types = &reflection.types;

    let _ = writeln!(out, "[uniform_blocks]");
    if reflection.uniform_blocks.is_empty() {
        let _ = writeln!(out, "  (none)");
    } else {
        for ub in &reflection.uniform_blocks {
            let _ = writeln!(
                out,
                "  {} kind={:?} set={} binding={} size={} stages=[{}]",
                ub.name,
                ub.kind,
                ub.set,
                ub.binding,
                ub.byte_size,
                format_stage_mask(ub.stages)
            );
            for field in &ub.fields {
                let decl_ty = format_type_for_arena(types, field.declared_ty);
                let stored_ty = format_type_for_arena(types, field.stored_ty);
                let promoted = if field.is_bool_promoted {
                    " bool_promoted"
                } else {
                    ""
                };
                let _ = writeln!(
                    out,
                    "    {} offset={} size={} declared={decl_ty} stored={stored_ty}{promoted}",
                    field.name, field.offset, field.size
                );
            }
            if !ub.initial_values.is_empty() {
                if ub.initial_values.iter().all(|&b| b == 0) {
                    let _ = writeln!(
                        out,
                        "    initial_values: all zeros ({} bytes)",
                        ub.initial_values.len()
                    );
                } else {
                    let mut hex = String::with_capacity(ub.initial_values.len() * 2);
                    for b in &ub.initial_values {
                        let _ = write!(hex, "{b:02x}");
                    }
                    let _ = writeln!(out, "    initial_values: 0x{hex}");
                }
            }
        }
    }

    let _ = writeln!(out, "\n[samplers]");
    if reflection.samplers.is_empty() {
        let _ = writeln!(out, "  (none)");
    } else {
        for s in &reflection.samplers {
            let shared = match s.shared_sampler_binding {
                Some(b) => format!(" shared_sampler_binding={b}"),
                None => String::new(),
            };
            let _ = writeln!(
                out,
                "  {} dim={:?} kind={:?} arrayed={} ms={} shadow={} set={} tex_binding={} smp_binding={}{shared} stages=[{}]",
                s.name,
                s.dim,
                s.kind,
                s.arrayed,
                s.multisampled,
                s.shadow,
                s.set,
                s.texture_binding,
                s.sampler_binding,
                format_stage_mask(s.stages)
            );
        }
    }

    let _ = writeln!(out, "\n[texel_buffers]");
    if reflection.texel_buffers.is_empty() {
        let _ = writeln!(out, "  (none)");
    } else {
        for tb in &reflection.texel_buffers {
            let _ = writeln!(
                out,
                "  {} kind={:?} set={} binding={} stages=[{}]",
                tb.name,
                tb.kind,
                tb.set,
                tb.binding,
                format_stage_mask(tb.stages)
            );
        }
    }

    let _ = writeln!(out, "\n[images]");
    if reflection.images.is_empty() {
        let _ = writeln!(out, "  (none)");
    } else {
        for img in &reflection.images {
            let snap = match &img.snapshot_of {
                Some(src) => format!(" snapshot_of={src}"),
                None => String::new(),
            };
            let _ = writeln!(
                out,
                "  {} dim={:?} kind={:?} arrayed={} ms={} declared_fmt={:?} bound_fmt={:?} access=(load={},store={},atomic={}) set={} binding={}{snap} stages=[{}]",
                img.name,
                img.dim,
                img.kind,
                img.arrayed,
                img.multisampled,
                img.declared_format,
                img.bound_format,
                img.access.load,
                img.access.store,
                img.access.atomic,
                img.set,
                img.binding,
                format_stage_mask(img.stages)
            );
        }
    }

    let _ = writeln!(out, "\n[storage_buffers]");
    if reflection.storage_buffers.is_empty() {
        let _ = writeln!(out, "  (none)");
    } else {
        for sb in &reflection.storage_buffers {
            let _ = writeln!(
                out,
                "  {} set={} binding={} readonly={} stages=[{}]",
                sb.name,
                sb.set,
                sb.binding,
                sb.readonly,
                format_stage_mask(sb.stages)
            );
        }
    }

    let _ = writeln!(out, "\n[vertex_inputs]");
    if reflection.vertex_inputs.is_empty() {
        let _ = writeln!(out, "  (none)");
    } else {
        for vi in &reflection.vertex_inputs {
            let ty = format_type_for_arena(types, vi.ty);
            let _ = writeln!(out, "  location={} {ty} {}", vi.location, vi.name);
        }
    }

    let _ = writeln!(out, "\n[varyings]");
    if reflection.varyings.is_empty() {
        let _ = writeln!(out, "  (none)");
    } else {
        for v in &reflection.varyings {
            let ty = format_type_for_arena(types, v.ty);
            let _ = writeln!(
                out,
                "  location={} {ty} {} (part={}) interp={:?} sampling={:?}",
                v.location, v.name, v.part_name, v.interp, v.sampling
            );
        }
    }

    let _ = writeln!(out, "\n[outputs]");
    if reflection.outputs.is_empty() {
        let _ = writeln!(out, "  (none)");
    } else {
        for o in &reflection.outputs {
            let decl_ty = format_type_for_arena(types, o.declared_ty);
            let emit_ty = format_type_for_arena(types, o.emitted_ty);
            let _ = writeln!(
                out,
                "  location={} {} declared={decl_ty} emitted={emit_ty} written={}",
                o.location, o.name, o.written
            );
        }
    }

    if let Some(comp) = &reflection.compute {
        let _ = writeln!(out, "\n[compute]");
        let _ = writeln!(out, "  local_size: {:?}", comp.local_size);
        let _ = writeln!(
            out,
            "  requested_work_groups: {:?}",
            comp.requested_work_groups
        );
        let _ = writeln!(
            out,
            "  dispatch_work_groups: {:?}",
            comp.dispatch_work_groups
        );
        let _ = writeln!(out, "  folded: {}", comp.folded);
        let _ = writeln!(out, "  work_groups_render: {:?}", comp.work_groups_render);
        if !comp.snapshot_images.is_empty() {
            let _ = writeln!(out, "  snapshot_images: {:?}", comp.snapshot_images);
        }
    }

    if let Some(gf) = &reflection.geometry_fold {
        let _ = writeln!(out, "\n[geometry_fold]");
        let _ = writeln!(
            out,
            "  input_prim={:?} output_prim={:?} max_vertices={} max_triangles={} vertex_pull=({}, {})",
            gf.input_prim,
            gf.output_prim,
            gf.max_vertices,
            gf.max_triangles,
            gf.vertex_pull_set,
            gf.vertex_pull_binding
        );
    }

    let _ = writeln!(out, "\n[used_resources]");
    let sets: Vec<String> = used.sets.iter().map(u32::to_string).collect();
    let _ = writeln!(out, "  sets: [{}]", sets.join(", "));
    for (&(set, binding), &stages) in &used.bindings {
        let _ = writeln!(
            out,
            "  binding ({set}, {binding}) -> [{}]",
            format_stage_mask(stages)
        );
    }
    let _ = writeln!(
        out,
        "  uniform_blocks: {:?}",
        used.uniform_blocks.iter().collect::<Vec<_>>()
    );
    let _ = writeln!(
        out,
        "  samplers: {:?}",
        used.samplers.iter().collect::<Vec<_>>()
    );
    let _ = writeln!(
        out,
        "  images: {:?}",
        used.images.iter().collect::<Vec<_>>()
    );
    let _ = writeln!(
        out,
        "  storage_buffers: {:?}",
        used.storage_buffers.iter().collect::<Vec<_>>()
    );
    let _ = writeln!(
        out,
        "  vertex_writes_storage: {}",
        used.vertex_writes_storage
    );

    if !const_directives.is_empty() {
        let _ = writeln!(out, "\n[const_directives]");
        for cd in const_directives {
            let _ = writeln!(
                out,
                "  [{}] {} = {:?} ({}:{}:{})",
                stage_slug(cd.stage),
                cd.name,
                cd.value,
                cd.file,
                cd.line,
                cd.column
            );
        }
    }

    if !comment_directives.is_empty() {
        let _ = writeln!(out, "\n[comment_directives]");
        for cd in comment_directives {
            let escaped = cd.text.replace('\n', "\\n");
            let _ = writeln!(
                out,
                "  [{}] {}:{}:{}: /*{}*/",
                stage_slug(cd.stage),
                cd.file,
                cd.origin.line,
                cd.origin.column,
                escaped
            );
        }
    }

    out
}

fn format_stage_mask(mask: StageMask) -> String {
    let stages = [
        StageKind::Vertex,
        StageKind::TessControl,
        StageKind::TessEvaluation,
        StageKind::Geometry,
        StageKind::Fragment,
        StageKind::Compute,
    ];
    let names: Vec<&'static str> = stages
        .into_iter()
        .filter(|&s| mask.contains(s))
        .map(stage_slug)
        .collect();
    names.join(", ")
}
