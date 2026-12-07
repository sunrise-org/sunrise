#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileId(pub u32);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    /// Sentinel span for compiler-synthesized nodes with no authored source location.
    pub const SYNTHETIC: Self = Self {
        start: u32::MAX,
        end: u32::MAX,
    };

    #[inline]
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }

    #[inline]
    pub const fn is_synthetic(self) -> bool {
        self.start == u32::MAX && self.end == u32::MAX
    }

    #[inline]
    pub const fn merge(self, other: Self) -> Self {
        if self.is_synthetic() {
            return other;
        }
        if other.is_synthetic() {
            return self;
        }
        let start = if self.start < other.start {
            self.start
        } else {
            other.start
        };
        let end = if self.end > other.end {
            self.end
        } else {
            other.end
        };
        Self { start, end }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Origin {
    pub file: FileId,
    pub line: u32,
    pub column: u32,
}

/// Maps expanded slice `[out_start, out_end)` to authored source; `from_macro` pins column to the call site.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginSegment {
    pub out_start: u32,
    pub out_end: u32,
    pub file: FileId,
    pub line: u32,
    pub column: u32,
    pub from_macro: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceMap {
    pub files: Vec<String>,
    /// Sorted, non-overlapping segments covering every non-synthetic byte of expanded text.
    pub segments: Vec<OriginSegment>,
}

impl SourceMap {
    pub fn intern_file(&mut self, path: impl Into<String>) -> FileId {
        let path = path.into();
        if let Some(idx) = self.files.iter().position(|f| f == &path) {
            return FileId(idx as u32);
        }
        let id = FileId(self.files.len() as u32);
        self.files.push(path);
        id
    }

    pub fn file_name(&self, id: FileId) -> &str {
        self.files
            .get(id.0 as usize)
            .map(String::as_str)
            .unwrap_or("<unknown>")
    }

    pub fn resolve(&self, byte_offset: u32) -> Option<Origin> {
        let idx = self
            .segments
            .partition_point(|seg| seg.out_end <= byte_offset);
        let seg = self.segments.get(idx)?;
        if byte_offset < seg.out_start || byte_offset >= seg.out_end {
            return None;
        }
        let column = if seg.from_macro {
            seg.column
        } else {
            seg.column.saturating_add(byte_offset - seg.out_start)
        };
        Some(Origin {
            file: seg.file,
            line: seg.line,
            column,
        })
    }

    pub fn resolve_span(&self, span: Span) -> Option<Origin> {
        if span.is_synthetic() {
            None
        } else {
            self.resolve(span.start)
        }
    }
}
