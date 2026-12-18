use std::fmt::Write as _;

use crate::debug_dump::stage_slug;
use crate::pp::PreprocessedStage;
use crate::span::OriginSegment;
use crate::stage::{ExtensionBehavior, Profile};

pub fn format_preprocessed_line_table(stage: &PreprocessedStage) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "stage: {}", stage_slug(stage.stage));
    let profile = match stage.version.profile {
        Profile::Core => "core",
        Profile::Compatibility => "compatibility",
        Profile::Es => "es",
    };
    let _ = writeln!(out, "version: {} {profile}", stage.version.number);

    if !stage.extensions.is_empty() {
        let _ = writeln!(out, "extensions:");
        for ext in &stage.extensions {
            let beh = match ext.behavior {
                ExtensionBehavior::Require => "require",
                ExtensionBehavior::Enable => "enable",
                ExtensionBehavior::Warn => "warn",
                ExtensionBehavior::Disable => "disable",
            };
            let _ = writeln!(out, "  {} : {beh}", ext.name);
        }
    }

    if !stage.pragmas.is_empty() {
        let _ = writeln!(out, "pragmas:");
        for pragma in &stage.pragmas {
            let _ = writeln!(out, "  {}", pragma.text);
        }
    }

    if !stage.comments.is_empty() {
        let _ = writeln!(out, "block_comments:");
        for comment in &stage.comments {
            let file = stage.source_map.file_name(comment.origin.file);
            let escaped = comment.text.replace('\n', "\\n");
            let _ = writeln!(
                out,
                "  {file}:{}:{}: /*{}*/",
                comment.origin.line, comment.origin.column, escaped
            );
        }
    }

    let _ = writeln!(out, "files:");
    for (idx, file) in stage.source_map.files.iter().enumerate() {
        let _ = writeln!(out, "  [{idx}] {file}");
    }

    let _ = writeln!(out, "lines:");
    let bytes = stage.text.as_bytes();
    if bytes.is_empty() {
        let _ = writeln!(out, "  (empty)");
        return out;
    }

    let mut line_no: u32 = 1;
    let mut line_start: usize = 0;
    let mut seg_cursor: usize = 0;
    let segments = &stage.source_map.segments;

    loop {
        let line_end = bytes[line_start..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |rel| line_start + rel);
        let next_start = if line_end < bytes.len() {
            line_end + 1
        } else {
            bytes.len()
        };

        let start_u32 = u32::try_from(line_start).unwrap_or(u32::MAX);
        let end_u32 = u32::try_from(next_start).unwrap_or(u32::MAX);

        while seg_cursor < segments.len() && segments[seg_cursor].out_end <= start_u32 {
            seg_cursor += 1;
        }

        let mut overlapping: Vec<&OriginSegment> = Vec::new();
        let mut idx = seg_cursor;
        while idx < segments.len() && segments[idx].out_start < end_u32 {
            if segments[idx].out_end > start_u32 {
                overlapping.push(&segments[idx]);
            }
            idx += 1;
        }

        let _ = write!(out, "  L{line_no} [{line_start}..{line_end}] -> ");
        if overlapping.is_empty() {
            let _ = writeln!(out, "<synthetic>");
        } else {
            let mut printed_any = false;
            let mut last_key: Option<(u32, u32, bool)> = None;
            for seg in overlapping {
                let key = (seg.file.0, seg.line, seg.from_macro);
                if last_key == Some(key) {
                    continue;
                }
                last_key = Some(key);
                if printed_any {
                    let _ = write!(out, ", ");
                }
                printed_any = true;
                let file = stage.source_map.file_name(seg.file);
                let col = if seg.from_macro || start_u32 <= seg.out_start {
                    seg.column
                } else {
                    seg.column.saturating_add(start_u32 - seg.out_start)
                };
                if seg.from_macro {
                    let _ = write!(out, "{file}:{}:{col} [macro]", seg.line);
                } else {
                    let _ = write!(out, "{file}:{}:{col}", seg.line);
                }
            }
            let _ = writeln!(out);
        }

        if line_end == bytes.len() {
            break;
        }
        line_start = next_start;
        line_no = line_no.saturating_add(1);
        if line_start == bytes.len() {
            break;
        }
    }

    out
}
