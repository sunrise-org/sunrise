//! The open world's directory: every read and write is admitted while it is open, and no raw path leaves it.
use super::level_dat::{DatIssue, try_read_dat};
use super::lifecycle::{Lifecycle, WriteTicket};
pub use super::lifecycle::{RetireFailed, Retirement, SaveClosed};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use sunrise_core::nbt::Tag;

/// A world directory and the admission every access passes.
pub struct WorldRoot {
    path: PathBuf,
    lifecycle: Lifecycle,
}

/// A shared handle on one world directory; after `retire` every access is refused.
#[derive(Clone)]
pub struct RootHandle(Arc<WorldRoot>);

/// A relative path checked at construction: no `..`, no absolute prefix, no root component.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RelPath(Box<str>);

/// Why a relative path was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelPathRefused(pub Box<str>);

/// One entry name of a listed directory.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DirEntryName(Box<str>);

#[derive(Debug)]
pub enum RootWriteError {
    Closed(SaveClosed),
    Io { rel: RelPath, error: String },
}

#[derive(Debug)]
pub enum RootReadError {
    Closed(SaveClosed),
    Io { rel: RelPath, error: String },
    Unreadable { rel: RelPath, error: String },
}

/// The writes of one admitted scope: the directory stays open until it ends.
pub struct RootWrite<'a> {
    root: &'a WorldRoot,
    _ticket: WriteTicket<'a>,
}

impl RelPath {
    pub fn new(rel: &str) -> Result<Self, RelPathRefused> {
        let path = Path::new(rel);
        let plain = !rel.is_empty()
            && path
                .components()
                .all(|component| matches!(component, Component::Normal(_)));
        if plain {
            Ok(Self(rel.into()))
        } else {
            Err(RelPathRefused(rel.into()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `self/name`, checked as a whole.
    pub fn join(&self, name: &str) -> Result<Self, RelPathRefused> {
        Self::new(&format!("{}/{name}", self.0))
    }
}

impl std::fmt::Display for RelPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::fmt::Display for RelPathRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "not a plain relative path: {}", self.0)
    }
}

impl std::error::Error for RelPathRefused {}

impl DirEntryName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for RootWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed(closed) => closed.fmt(f),
            Self::Io { rel, error } => write!(f, "{rel}: {error}"),
        }
    }
}

impl std::error::Error for RootWriteError {}

impl std::fmt::Display for RootReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed(closed) => closed.fmt(f),
            Self::Io { rel, error } | Self::Unreadable { rel, error } => {
                write!(f, "{rel}: {error}")
            }
        }
    }
}

impl std::error::Error for RootReadError {}

impl WorldRoot {
    fn at(&self, rel: &RelPath) -> PathBuf {
        self.path.join(rel.as_str())
    }

    fn admit(&self) -> Result<WriteTicket<'_>, SaveClosed> {
        self.lifecycle.admit(&self.path)
    }
}

fn io_error(rel: &RelPath, error: impl std::fmt::Display) -> RootWriteError {
    RootWriteError::Io {
        rel: rel.clone(),
        error: error.to_string(),
    }
}

impl RootWrite<'_> {
    pub fn write_dat(&self, rel: &RelPath, tag: Tag) -> Result<(), RootWriteError> {
        super::write_dat(&self.root.at(rel), tag).map_err(|error| io_error(rel, error))
    }

    pub fn write_dat_durable(&self, rel: &RelPath, tag: Tag) -> Result<(), RootWriteError> {
        super::write_dat_durable(&self.root.at(rel), tag).map_err(|error| io_error(rel, error))
    }

    /// `bytes` through `<name>_new` and a rename: never a half-written file in place.
    pub fn write_bytes_atomic(&self, rel: &RelPath, bytes: &[u8]) -> Result<(), RootWriteError> {
        let path = self.root.at(rel);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|error| io_error(rel, error))?;
        }
        let file = path.file_name().and_then(|n| n.to_str()).unwrap_or("data");
        let temporary = path.with_file_name(format!("{file}_new"));
        fs::write(&temporary, bytes).map_err(|error| io_error(rel, error))?;
        fs::rename(&temporary, &path).map_err(|error| io_error(rel, error))
    }

    pub fn create_dir_all(&self, rel: &RelPath) -> Result<(), RootWriteError> {
        fs::create_dir_all(self.root.at(rel)).map_err(|error| io_error(rel, error))
    }

    /// Removes a file or a whole directory; an absent entry is not an error.
    pub fn remove(&self, rel: &RelPath) -> Result<(), RootWriteError> {
        let path = self.root.at(rel);
        let removed = match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => fs::remove_dir_all(&path),
            Ok(_) => fs::remove_file(&path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        };
        removed.map_err(|error| io_error(rel, error))
    }
}

impl RootHandle {
    pub fn new(path: PathBuf) -> Self {
        Self(Arc::new(WorldRoot {
            path,
            lifecycle: Lifecycle::default(),
        }))
    }

    pub fn with_write<T>(&self, f: impl FnOnce(&RootWrite<'_>) -> T) -> Result<T, SaveClosed> {
        let write = RootWrite {
            root: &self.0,
            _ticket: self.0.admit()?,
        };
        Ok(f(&write))
    }

    fn write<T>(
        &self,
        f: impl FnOnce(&RootWrite<'_>) -> Result<T, RootWriteError>,
    ) -> Result<T, RootWriteError> {
        self.with_write(f).map_err(RootWriteError::Closed)?
    }

    pub fn write_dat(&self, rel: &RelPath, tag: Tag) -> Result<(), RootWriteError> {
        self.write(|w| w.write_dat(rel, tag))
    }

    pub fn write_dat_durable(&self, rel: &RelPath, tag: Tag) -> Result<(), RootWriteError> {
        self.write(|w| w.write_dat_durable(rel, tag))
    }

    pub fn write_bytes_atomic(&self, rel: &RelPath, bytes: &[u8]) -> Result<(), RootWriteError> {
        self.write(|w| w.write_bytes_atomic(rel, bytes))
    }

    pub fn create_dir_all(&self, rel: &RelPath) -> Result<(), RootWriteError> {
        self.write(|w| w.create_dir_all(rel))
    }

    pub fn remove(&self, rel: &RelPath) -> Result<(), RootWriteError> {
        self.write(|w| w.remove(rel))
    }

    /// The gzip or plain NBT file at `rel`; `None` when it does not exist.
    pub fn read_dat(&self, rel: &RelPath) -> Result<Option<Tag>, RootReadError> {
        let _ticket = self.0.admit().map_err(RootReadError::Closed)?;
        match try_read_dat(&self.0.at(rel)) {
            Ok(tag) => Ok(Some(tag)),
            Err(DatIssue::Missing) => Ok(None),
            Err(DatIssue::Unreadable(error)) => Err(RootReadError::Unreadable {
                rel: rel.clone(),
                error,
            }),
        }
    }

    pub fn read_bytes(&self, rel: &RelPath) -> Result<Option<Vec<u8>>, RootReadError> {
        let _ticket = self.0.admit().map_err(RootReadError::Closed)?;
        match fs::read(self.0.at(rel)) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(RootReadError::Io {
                rel: rel.clone(),
                error: error.to_string(),
            }),
        }
    }

    /// The entry names under `rel`, sorted; an absent directory lists nothing.
    pub fn list_dir(&self, rel: &RelPath) -> Result<Vec<DirEntryName>, RootReadError> {
        let _ticket = self.0.admit().map_err(RootReadError::Closed)?;
        let read_error = |error: std::io::Error| RootReadError::Io {
            rel: rel.clone(),
            error: error.to_string(),
        };
        let entries = match fs::read_dir(self.0.at(rel)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(read_error(error)),
        };
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(read_error)?;
            if let Some(name) = entry.file_name().to_str() {
                names.push(DirEntryName(name.into()));
            }
        }
        names.sort();
        Ok(names)
    }

    /// Whether `rel` exists in an open world; a closed world has nothing.
    pub fn exists(&self, rel: &RelPath) -> bool {
        self.0.admit().is_ok_and(|_ticket| self.0.at(rel).exists())
    }

    /// The world directory handed to mods and to the owner window, read-only by contract: nothing may write through it while the world is open.
    pub fn mod_world_dir(&self) -> Result<PathBuf, SaveClosed> {
        let _ticket = self.0.admit()?;
        Ok(self.0.path.clone())
    }

    /// Runs `f` on the world directory under one admission, for a sim helper that still takes a directory; `retire` waits for it.
    pub fn with_dir<T>(&self, f: impl FnOnce(&Path) -> T) -> Result<T, SaveClosed> {
        let _ticket = self.0.admit()?;
        Ok(f(&self.0.path))
    }

    /// Stops admitting and waits for admitted accesses; every later access is refused.
    pub fn retire(&self) -> Result<(), RetireFailed> {
        self.0.lifecycle.retire(Vec::new)
    }
}
