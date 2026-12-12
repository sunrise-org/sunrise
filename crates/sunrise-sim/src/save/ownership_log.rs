//! The durable ownership log (`sunrise/ownership.log`), its crash replay, and the publication and reconciliation protocol over `OwnershipAuthority`.
use super::handoff::{DecidedEffects, ForwardRefusal, ObligationRefusal, SubmitRefusal};
use super::ownership::{
    AssignmentToken, CommitId, Decision, FenceRefusal, Generation, HandoffGen, HandoffPhase,
    HeldOccurrence, LineageState, Location, LogEntry, Obligations, OccPath, OccurrenceRef,
    OwnershipAuthority, PhysicalSaveFile, PreservedPath, PublishIntent, Receipt, RecordGen,
    RegionFolder, Retirement, SaveFile, Selected, Uuid, WriteOutcome,
};
use crate::lan::playerdata;
use smallvec::SmallVec;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::{self, File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
};
use sunrise_core::position::ChunkPos;
use sunrise_world::region::{self, ChunkRecord, RawSlot, RegionFile, StagedChunk};

/// The ownership authority and its log, shared by every writer of one world.
pub type SharedOwnership = Arc<Mutex<WorldOwnership>>;

const MAGIC: &[u8; 8] = b"SUNOWN01";
const FRAME_HEAD: usize = 12;
const MAX_RECORD: usize = 1 << 24;
const FORCE_ATTEMPTS: u32 = 3;
const COMPACT_AT: u64 = 1 << 20;
const NO_DIGEST: [u8; 16] = [0; 16];
const MAX_RETAINED_OUTCOMES: usize = 256;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn refusal_error(what: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("{what:?}"))
}

#[derive(Default)]
struct Enc(Vec<u8>);

impl Enc {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.0.extend_from_slice(&v.to_be_bytes());
    }
    fn raw(&mut self, v: &[u8]) {
        self.0.extend_from_slice(v);
    }
    fn bytes(&mut self, v: &[u8]) {
        self.u32(v.len() as u32);
        self.raw(v);
    }
}

struct Dec<'a>(&'a [u8]);

impl<'a> Dec<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.0.len() < n {
            return Err(invalid("ownership log record is truncated"));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }
    fn array<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        self.take(N)?
            .try_into()
            .map_err(|_| invalid("ownership log record is truncated"))
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.array::<1>()?[0])
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_be_bytes(self.array()?))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_be_bytes(self.array()?))
    }
    fn i32(&mut self) -> io::Result<i32> {
        Ok(i32::from_be_bytes(self.array()?))
    }
    fn bytes(&mut self) -> io::Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    fn string(&mut self) -> io::Result<Box<str>> {
        std::str::from_utf8(self.bytes()?)
            .map(Box::from)
            .map_err(|_| invalid("ownership log text is not UTF-8"))
    }
}

fn folder_tag(folder: RegionFolder) -> u8 {
    match folder {
        RegionFolder::Terrain => 0,
        RegionFolder::Entities => 1,
        RegionFolder::Poi => 2,
    }
}

fn folder_of(tag: u8) -> io::Result<RegionFolder> {
    match tag {
        0 => Ok(RegionFolder::Terrain),
        1 => Ok(RegionFolder::Entities),
        2 => Ok(RegionFolder::Poi),
        _ => Err(invalid("unknown region folder")),
    }
}

fn put_uuid(e: &mut Enc, uuid: &Uuid) {
    for part in uuid {
        e.i32(*part);
    }
}

fn get_uuid(d: &mut Dec) -> io::Result<Uuid> {
    Ok([d.i32()?, d.i32()?, d.i32()?, d.i32()?])
}

fn put_file(e: &mut Enc, file: &SaveFile) {
    match file {
        SaveFile::Region {
            dimension,
            folder,
            chunk_x,
            chunk_z,
        } => {
            e.u8(0);
            e.bytes(dimension.as_bytes());
            e.u8(folder_tag(*folder));
            e.i32(*chunk_x);
            e.i32(*chunk_z);
        }
        SaveFile::Player(uuid) => {
            e.u8(1);
            put_uuid(e, uuid);
        }
        SaveFile::Data(name) => {
            e.u8(2);
            e.bytes(name.as_bytes());
        }
    }
}

fn get_file(d: &mut Dec) -> io::Result<SaveFile> {
    match d.u8()? {
        0 => Ok(SaveFile::Region {
            dimension: d.string()?,
            folder: folder_of(d.u8()?)?,
            chunk_x: d.i32()?,
            chunk_z: d.i32()?,
        }),
        1 => Ok(SaveFile::Player(get_uuid(d)?)),
        2 => Ok(SaveFile::Data(d.string()?)),
        _ => Err(invalid("unknown save file")),
    }
}

fn put_record_gen(e: &mut Enc, gen_: &RecordGen) {
    put_file(e, &gen_.file);
    e.u64(gen_.seq);
}

fn get_record_gen(d: &mut Dec) -> io::Result<RecordGen> {
    Ok(RecordGen {
        file: get_file(d)?,
        seq: d.u64()?,
    })
}

fn put_occurrence(e: &mut Enc, occ: &OccurrenceRef) {
    put_record_gen(e, &occ.r#gen);
    e.u32(occ.path.len() as u32);
    for step in &occ.path {
        e.0.extend_from_slice(&step.to_be_bytes());
    }
    put_uuid(e, &occ.root_uuid);
}

fn get_occurrence(d: &mut Dec) -> io::Result<OccurrenceRef> {
    let r#gen = get_record_gen(d)?;
    let steps = d.u32()?;
    let mut path = SmallVec::new();
    for _ in 0..steps {
        path.push(u16::from_be_bytes(d.array()?));
    }
    Ok(OccurrenceRef {
        r#gen,
        path,
        root_uuid: get_uuid(d)?,
    })
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn path_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().into_owned().into_bytes()
}

#[cfg(unix)]
fn path_from(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
}

#[cfg(not(unix))]
fn path_from(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

fn put_location(e: &mut Enc, at: &Location) {
    match at {
        Location::Region {
            raw_entry,
            timestamp,
            external,
        } => {
            e.u8(0);
            e.u32(*raw_entry);
            e.u32(*timestamp);
            match external {
                Some(path) => {
                    e.u8(1);
                    e.bytes(&path_bytes(&path.0));
                }
                None => e.u8(0),
            }
        }
        Location::File { path } => {
            e.u8(1);
            e.bytes(&path_bytes(&path.0));
        }
        Location::Absent => e.u8(2),
    }
}

fn get_location(d: &mut Dec) -> io::Result<Location> {
    match d.u8()? {
        0 => {
            let raw_entry = d.u32()?;
            let timestamp = d.u32()?;
            let external = match d.u8()? {
                0 => None,
                1 => Some(PreservedPath(path_from(d.bytes()?))),
                _ => return Err(invalid("unknown external path flag")),
            };
            Ok(Location::Region {
                raw_entry,
                timestamp,
                external,
            })
        }
        1 => Ok(Location::File {
            path: PreservedPath(path_from(d.bytes()?)),
        }),
        2 => Ok(Location::Absent),
        _ => Err(invalid("unknown generation location")),
    }
}

fn put_generation(e: &mut Enc, g: &Generation) {
    put_location(e, &g.at);
    e.raw(&g.digest);
    e.u32(g.len);
}

fn get_generation(d: &mut Dec) -> io::Result<Generation> {
    Ok(Generation {
        at: get_location(d)?,
        digest: d.array()?,
        len: d.u32()?,
    })
}

fn put_receipt(e: &mut Enc, r: &Receipt) {
    e.u64(r.handoff.get());
    e.u64(r.assign.get());
    put_occurrence(e, &r.dest_occurrence);
    e.raw(&r.subtree);
}

fn get_receipt(d: &mut Dec) -> io::Result<Receipt> {
    Ok(Receipt {
        handoff: HandoffGen::mint(d.u64()?),
        assign: AssignmentToken::mint(d.u64()?),
        dest_occurrence: get_occurrence(d)?,
        subtree: d.array()?,
    })
}

fn put_retirement(e: &mut Enc, r: &Retirement) {
    e.u64(r.0.get());
    e.u64(r.1.get());
    put_occurrence(e, &r.2);
}

fn get_retirement(d: &mut Dec) -> io::Result<Retirement> {
    Ok((
        HandoffGen::mint(d.u64()?),
        AssignmentToken::mint(d.u64()?),
        get_occurrence(d)?,
    ))
}

fn put_held(e: &mut Enc, h: &HeldOccurrence) {
    e.u64(h.handoff.get());
    e.u64(h.assign.get());
    put_occurrence(e, &h.previous);
    put_occurrence(e, &h.occurrence);
}

fn get_held(d: &mut Dec) -> io::Result<HeldOccurrence> {
    Ok(HeldOccurrence {
        handoff: HandoffGen::mint(d.u64()?),
        assign: AssignmentToken::mint(d.u64()?),
        previous: get_occurrence(d)?,
        occurrence: get_occurrence(d)?,
    })
}

fn put_decision(e: &mut Enc, decision: &Decision) {
    match decision {
        Decision::Durable(gen_) => {
            e.u8(0);
            put_record_gen(e, gen_);
        }
        Decision::RolledBack(gen_) => {
            e.u8(1);
            put_record_gen(e, gen_);
        }
    }
}

fn get_decision(d: &mut Dec) -> io::Result<Decision> {
    match d.u8()? {
        0 => Ok(Decision::Durable(get_record_gen(d)?)),
        1 => Ok(Decision::RolledBack(get_record_gen(d)?)),
        _ => Err(invalid("unknown decision")),
    }
}

fn put_intent(e: &mut Enc, intent: &PublishIntent) {
    e.u64(intent.id.0);
    put_record_gen(e, &intent.target);
    put_generation(e, &intent.old);
    put_generation(e, &intent.prepared);
    e.u32(intent.receives.len() as u32);
    for receipt in &intent.receives {
        put_receipt(e, receipt);
    }
    e.u32(intent.retires.len() as u32);
    for retire in &intent.retires {
        put_retirement(e, retire);
    }
    e.u32(intent.holds.len() as u32);
    for held in &intent.holds {
        put_held(e, held);
    }
}

fn get_intent(d: &mut Dec) -> io::Result<PublishIntent> {
    let id = CommitId(d.u64()?);
    let target = get_record_gen(d)?;
    let old = get_generation(d)?;
    let prepared = get_generation(d)?;
    let mut receives = SmallVec::new();
    for _ in 0..d.u32()? {
        receives.push(get_receipt(d)?);
    }
    let mut retires = SmallVec::new();
    for _ in 0..d.u32()? {
        retires.push(get_retirement(d)?);
    }
    let mut holds = SmallVec::new();
    for _ in 0..d.u32()? {
        holds.push(get_held(d)?);
    }
    Ok(PublishIntent {
        id,
        target,
        old,
        prepared,
        receives,
        retires,
        holds,
    })
}

fn encode_entry(entry: &LogEntry) -> Vec<u8> {
    let mut e = Enc::default();
    match entry {
        LogEntry::Intent(intent) => {
            e.u8(1);
            put_intent(&mut e, intent);
        }
        LogEntry::Decided { id, outcome } => {
            e.u8(2);
            e.u64(id.0);
            put_decision(&mut e, outcome);
        }
        LogEntry::Retired { id } => {
            e.u8(3);
            e.u64(id.0);
        }
        LogEntry::HandoffOpen {
            r#gen,
            assign,
            source,
            dest,
            nodes,
        } => {
            e.u8(4);
            e.u64(r#gen.get());
            e.u64(assign.get());
            put_occurrence(&mut e, source);
            put_file(&mut e, dest);
            e.u32(nodes.len() as u32);
            for node in nodes {
                put_uuid(&mut e, node);
            }
        }
        LogEntry::Retarget {
            r#gen,
            assign,
            dest,
        } => {
            e.u8(5);
            e.u64(r#gen.get());
            e.u64(assign.get());
            put_file(&mut e, dest);
        }
        LogEntry::Cancelled { r#gen, assign } => {
            e.u8(6);
            e.u64(r#gen.get());
            e.u64(assign.get());
        }
    }
    e.0
}

fn decode_entry(payload: &[u8]) -> io::Result<LogEntry> {
    let mut d = Dec(payload);
    let entry = match d.u8()? {
        1 => LogEntry::Intent(get_intent(&mut d)?),
        2 => LogEntry::Decided {
            id: CommitId(d.u64()?),
            outcome: get_decision(&mut d)?,
        },
        3 => LogEntry::Retired {
            id: CommitId(d.u64()?),
        },
        4 => {
            let r#gen = HandoffGen::mint(d.u64()?);
            let assign = AssignmentToken::mint(d.u64()?);
            let source = get_occurrence(&mut d)?;
            let dest = get_file(&mut d)?;
            let mut nodes = SmallVec::new();
            for _ in 0..d.u32()? {
                nodes.push(get_uuid(&mut d)?);
            }
            LogEntry::HandoffOpen {
                r#gen,
                assign,
                source,
                dest,
                nodes,
            }
        }
        5 => LogEntry::Retarget {
            r#gen: HandoffGen::mint(d.u64()?),
            assign: AssignmentToken::mint(d.u64()?),
            dest: get_file(&mut d)?,
        },
        6 => LogEntry::Cancelled {
            r#gen: HandoffGen::mint(d.u64()?),
            assign: AssignmentToken::mint(d.u64()?),
        },
        _ => return Err(invalid("unknown ownership log entry")),
    };
    if !d.0.is_empty() {
        return Err(invalid("ownership log record has trailing bytes"));
    }
    Ok(entry)
}

fn frame(entry: &LogEntry, out: &mut Vec<u8>) {
    let payload = encode_entry(entry);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(&xxhash_rust::xxh3::xxh3_64(&payload).to_be_bytes());
    out.extend_from_slice(&payload);
}

/// The entries of the valid prefix and its length; a torn or damaged record ends the log and is dropped with all after it.
fn scan(bytes: &[u8]) -> io::Result<(Vec<LogEntry>, usize)> {
    if bytes.len() < MAGIC.len() {
        return if MAGIC.starts_with(bytes) {
            Ok((Vec::new(), 0))
        } else {
            Err(invalid("not an ownership log"))
        };
    }
    if &bytes[..MAGIC.len()] != MAGIC {
        return Err(invalid("not an ownership log"));
    }
    let mut at = MAGIC.len();
    let mut entries = Vec::new();
    while bytes.len() - at >= FRAME_HEAD {
        let len = u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        let sum = u64::from_be_bytes(bytes[at + 4..at + 12].try_into().unwrap_or_default());
        let len = len as usize;
        if len > MAX_RECORD || bytes.len() - at - FRAME_HEAD < len {
            break;
        }
        let payload = &bytes[at + FRAME_HEAD..at + FRAME_HEAD + len];
        if xxhash_rust::xxh3::xxh3_64(payload) != sum {
            break;
        }
        let Ok(entry) = decode_entry(payload) else {
            break;
        };
        entries.push(entry);
        at += FRAME_HEAD + len;
    }
    Ok((entries, at))
}

/// Append-only, fsynced log file; after any failed write or fsync its cached bytes are not evidence and it is reopened.
#[derive(Debug)]
pub struct OwnershipLog {
    path: PathBuf,
    file: Option<File>,
    len: u64,
    intents: BTreeSet<u64>,           // LOOKUP
    decided: BTreeMap<u64, Decision>, // LOOKUP
    retired: BTreeSet<u64>,           // LOOKUP
}

impl OwnershipLog {
    /// Opens or creates the log, dropping a torn tail, and returns every entry that survived.
    pub fn open(path: &Path) -> io::Result<(Self, Vec<LogEntry>)> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        let (mut entries, valid) = scan(&bytes)?;
        let mut log = Self {
            path: path.to_owned(),
            file: None,
            len: 0,
            intents: BTreeSet::new(),
            decided: BTreeMap::new(),
            retired: BTreeSet::new(),
        };
        for entry in &entries {
            log.index(entry);
        }
        let mut seen = BTreeSet::new(); // LOOKUP
        entries.retain(|entry| !matches!(entry, LogEntry::Retired { id } if !seen.insert(id.0)));
        log.reopen_at(valid, bytes.len())?;
        Ok((log, entries))
    }

    fn index(&mut self, entry: &LogEntry) {
        match entry {
            LogEntry::Intent(intent) => {
                self.intents.insert(intent.id.0);
            }
            LogEntry::Decided { id, outcome } => {
                self.decided.entry(id.0).or_insert_with(|| outcome.clone());
            }
            LogEntry::Retired { id } => {
                self.retired.insert(id.0);
            }
            _ => {}
        }
    }

    fn reopen_at(&mut self, valid: usize, on_disk: usize) -> io::Result<()> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.path)?;
        let mut valid = valid;
        if valid == 0 {
            file.set_len(0)?;
            file.write_all(MAGIC)?;
            valid = MAGIC.len();
        } else if on_disk > valid {
            file.set_len(valid as u64)?;
        }
        file.sync_all()?;
        region::sync_parent(&self.path)?;
        self.len = valid as u64;
        self.file = Some(file);
        Ok(())
    }

    /// Rereads the file from disk, drops a torn tail and rebuilds the index; only the file's own bytes count.
    fn repair(&mut self) -> io::Result<()> {
        self.file = None;
        let bytes = fs::read(&self.path)?;
        let (entries, valid) = scan(&bytes)?;
        self.intents.clear();
        self.decided.clear();
        self.retired.clear();
        for entry in &entries {
            self.index(entry);
        }
        self.reopen_at(valid, bytes.len())
    }

    /// Whether the last write or fsync failed and the next use must reread the file.
    pub fn needs_repair(&self) -> bool {
        self.file.is_none()
    }

    pub fn ensure_open(&mut self) -> io::Result<()> {
        if self.file.is_none() {
            self.repair()?;
        }
        Ok(())
    }

    pub fn has_intent(&self, id: CommitId) -> bool {
        self.intents.contains(&id.0)
    }

    pub fn has_retired(&self, id: CommitId) -> bool {
        self.retired.contains(&id.0)
    }

    pub fn decision_on_disk(&self, id: CommitId) -> Option<Decision> {
        self.decided.get(&id.0).cloned()
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len <= MAGIC.len() as u64
    }

    /// Writes the entries and fsyncs; any failure leaves the log unusable until it is repaired from disk.
    pub fn append(&mut self, entries: &[LogEntry]) -> io::Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        self.ensure_open()?;
        let mut buf = Vec::new();
        for entry in entries {
            frame(entry, &mut buf);
        }
        let Some(file) = self.file.as_mut() else {
            return Err(io::Error::other("ownership log is closed"));
        };
        let written = file
            .seek(SeekFrom::Start(self.len))
            .and_then(|_| file.write_all(&buf))
            .and_then(|_| file.sync_all());
        match written {
            Ok(()) => {
                self.len += buf.len() as u64;
                for entry in entries {
                    self.index(entry);
                }
                Ok(())
            }
            Err(e) => {
                self.file = None;
                Err(e)
            }
        }
    }

    /// Atomically drops the `Intent`, `Decided` and `Retired` entries of rolled-back commits that an older durable record of their file supersedes.
    pub fn compact(&mut self) -> io::Result<bool> {
        self.ensure_open()?;
        let bytes = fs::read(&self.path)?;
        let (entries, _) = scan(&bytes)?;
        let mut targets = BTreeMap::new(); // LOOKUP
        let mut rolled_back = BTreeSet::new(); // LOOKUP
        let mut retired = BTreeSet::new(); // LOOKUP
        let mut durable = BTreeMap::<SaveFile, u64>::new(); // LOOKUP
        for entry in &entries {
            match entry {
                LogEntry::Intent(intent) => {
                    targets.insert(intent.id.0, intent.target.clone());
                }
                LogEntry::Decided {
                    outcome: Decision::Durable(gen_),
                    ..
                } => {
                    let top = durable.entry(gen_.file.clone()).or_insert(gen_.seq);
                    *top = (*top).max(gen_.seq);
                }
                LogEntry::Decided {
                    id,
                    outcome: Decision::RolledBack(_),
                } => {
                    rolled_back.insert(id.0);
                }
                LogEntry::Retired { id } => {
                    retired.insert(id.0);
                }
                _ => {}
            }
        }
        let droppable = |id: u64| {
            rolled_back.contains(&id)
                && retired.contains(&id)
                && targets
                    .get(&id)
                    .is_some_and(|t| durable.get(&t.file).is_some_and(|top| t.seq < *top))
        };
        let keep: Vec<&LogEntry> = entries
            .iter()
            .filter(|entry| match entry {
                LogEntry::Intent(intent) => !droppable(intent.id.0),
                LogEntry::Decided { id, .. } | LogEntry::Retired { id } => !droppable(id.0),
                _ => true,
            })
            .collect();
        if keep.len() == entries.len() {
            return Ok(false);
        }
        let mut out = MAGIC.to_vec();
        for entry in keep {
            frame(entry, &mut out);
        }
        let temporary = self.path.with_extension("log.compact");
        region::remove_file_if_exists(&temporary)?;
        if let Err(e) = region::write_new_synced(&temporary, &out) {
            let _ = fs::remove_file(&temporary);
            return Err(e);
        }
        self.file = None;
        if let Err(e) = fs::rename(&temporary, &self.path) {
            let _ = fs::remove_file(&temporary);
            return Err(e);
        }
        region::sync_parent(&self.path)?;
        self.repair()?;
        Ok(true)
    }
}

/// Where a logical record lives on disk, resolved from its `SaveFile`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Canonical {
    Region {
        path: PathBuf,
        chunk: ChunkPos,
        slot: usize,
    },
    File {
        path: PathBuf,
    },
}

/// The one mapping from a world's `SaveFile` keys to its files.
#[derive(Clone, Debug)]
pub struct WorldLayout {
    root: PathBuf,
}

impl WorldLayout {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn log_path(&self) -> PathBuf {
        self.root.join("sunrise").join("ownership.log")
    }

    /// The record a file inside this world is; a path that leaves the world is refused.
    pub fn data_file(&self, path: &Path) -> io::Result<SaveFile> {
        let names = path
            .strip_prefix(&self.root)
            .map_err(|_| invalid("a data file is outside the world"))?
            .components()
            .map(|part| part.as_os_str().to_str())
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| invalid("a data file name is not UTF-8"))?;
        let rel = super::root::RelPath::new(&names.join("/"))
            .map_err(|_| invalid("a data file key leaves the world"))?;
        Ok(super::root::data_key(&rel))
    }

    pub fn canonical(&self, file: &SaveFile) -> io::Result<Canonical> {
        Ok(match file {
            SaveFile::Region {
                dimension,
                folder,
                chunk_x,
                chunk_z,
            } => {
                let folder = match folder {
                    RegionFolder::Terrain => "region",
                    RegionFolder::Entities => "entities",
                    RegionFolder::Poi => "poi",
                };
                let path = super::dimension_dir(&self.root, dimension)
                    .join(folder)
                    .join(format!("r.{}.{}.mca", chunk_x >> 5, chunk_z >> 5));
                Canonical::Region {
                    path,
                    chunk: ChunkPos::new(*chunk_x, *chunk_z),
                    slot: ((chunk_x & 31) + (chunk_z & 31) * 32) as usize,
                }
            }
            SaveFile::Player(uuid) => Canonical::File {
                path: playerdata::path(&self.root, playerdata::ints_uuid(*uuid)),
            },
            SaveFile::Data(name) => {
                let rel = super::root::RelPath::new(name)
                    .map_err(|_| invalid("a data file key leaves the world"))?;
                Canonical::File {
                    path: self.root.join(rel.as_str()),
                }
            }
        })
    }
}

/// One tree root's place inside a snapshot: its provenance path and the digest of its subtree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexedOccurrence {
    pub path: OccPath,
    pub subtree: [u8; 16],
}

/// The exact occurrence index of one snapshot: every tree root it holds, by root UUID.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OccurrenceIndex(BTreeMap<Uuid, IndexedOccurrence>);

/// Why a snapshot, its index and its obligations do not form one publication candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CandidateRefusal {
    DuplicateRoot(Uuid),
    WrongTarget(OccurrenceRef),
    NotInSnapshot(OccurrenceRef),
    SubtreeMismatch(Box<Receipt>),
    Forward(ForwardRefusal),
}

impl OccurrenceIndex {
    /// A snapshot holding one root twice has no exact occurrence for it and is refused.
    pub fn new(
        roots: impl IntoIterator<Item = (Uuid, IndexedOccurrence)>,
    ) -> Result<Self, CandidateRefusal> {
        let mut index = BTreeMap::new(); // LOOKUP
        for (root, at) in roots {
            if index.insert(root, at).is_some() {
                return Err(CandidateRefusal::DuplicateRoot(root));
            }
        }
        Ok(Self(index))
    }

    fn occurrence(&self, target: &RecordGen, root: &Uuid) -> Option<(OccurrenceRef, [u8; 16])> {
        self.0.get(root).map(|at| {
            (
                OccurrenceRef {
                    r#gen: target.clone(),
                    path: at.path.clone(),
                    root_uuid: *root,
                },
                at.subtree,
            )
        })
    }
}

/// One snapshot's publication candidate: its reserved target, its exact occurrence index and the obligations validated against both.
#[derive(Clone, Debug)]
pub struct PublicationCandidate {
    target: RecordGen,
    occurrences: OccurrenceIndex,
    obligations: Obligations,
}

impl PublicationCandidate {
    /// Every received and held occurrence must be the exact one this snapshot's index names at `target`.
    pub fn new(
        target: RecordGen,
        occurrences: OccurrenceIndex,
        obligations: Obligations,
    ) -> Result<Self, CandidateRefusal> {
        Self::validate(&target, &occurrences, &obligations)?;
        Ok(Self {
            target,
            occurrences,
            obligations,
        })
    }

    /// A snapshot that carries no tree obligations.
    pub fn plain(target: RecordGen) -> Self {
        Self {
            target,
            occurrences: OccurrenceIndex::default(),
            obligations: Obligations::default(),
        }
    }

    pub fn target(&self) -> &RecordGen {
        &self.target
    }

    pub fn obligations(&self) -> &Obligations {
        &self.obligations
    }

    fn validate(
        target: &RecordGen,
        occurrences: &OccurrenceIndex,
        obligations: &Obligations,
    ) -> Result<(), CandidateRefusal> {
        let exact = |occ: &OccurrenceRef| {
            if occ.r#gen != *target {
                return Err(CandidateRefusal::WrongTarget(occ.clone()));
            }
            match occurrences.occurrence(target, &occ.root_uuid) {
                Some((indexed, subtree)) if indexed == *occ => Ok(subtree),
                _ => Err(CandidateRefusal::NotInSnapshot(occ.clone())),
            }
        };
        for receipt in &obligations.receives {
            if exact(&receipt.dest_occurrence)? != receipt.subtree {
                return Err(CandidateRefusal::SubtreeMismatch(Box::new(receipt.clone())));
            }
        }
        for held in &obligations.holds {
            exact(&held.occurrence)?;
        }
        Ok(())
    }

    /// Coalescing: a superseded candidate's obligations follow only through this snapshot's own index; a refusal hands it back to be published itself.
    #[allow(clippy::result_large_err)]
    pub fn absorb(
        &mut self,
        superseded: Self,
        authority: &OwnershipAuthority,
    ) -> Result<(), (CandidateRefusal, Self)> {
        let mut forwarded = superseded.obligations.clone();
        let mut remap = BTreeMap::new(); // LOOKUP
        for receipt in &mut forwarded.receives {
            let root = receipt.dest_occurrence.root_uuid;
            let Some((occ, subtree)) = self.occurrences.occurrence(&self.target, &root) else {
                let why = CandidateRefusal::NotInSnapshot(receipt.dest_occurrence.clone());
                return Err((why, superseded));
            };
            remap.insert(receipt.dest_occurrence.clone(), occ);
            receipt.subtree = subtree;
        }
        for held in &forwarded.holds {
            let root = held.occurrence.root_uuid;
            let Some((occ, _)) = self.occurrences.occurrence(&self.target, &root) else {
                let why = CandidateRefusal::NotInSnapshot(held.occurrence.clone());
                return Err((why, superseded));
            };
            remap.insert(held.occurrence.clone(), occ);
        }
        let mut into = self.obligations.clone();
        if let Err(why) = authority.forward_supersession(forwarded, &mut into, &remap) {
            return Err((CandidateRefusal::Forward(why), superseded));
        }
        if let Err(why) = Self::validate(&self.target, &self.occurrences, &into) {
            return Err((why, superseded));
        }
        self.obligations = into;
        Ok(())
    }
}

fn names_any(intent: &PublishIntent, handoffs: &[HandoffGen]) -> bool {
    intent
        .receives
        .iter()
        .any(|r| handoffs.contains(&r.handoff))
        || intent.retires.iter().any(|r| handoffs.contains(&r.0))
        || intent.holds.iter().any(|h| handoffs.contains(&h.handoff))
}

fn payload_matches(payload: Option<&[u8]>, g: &Generation) -> bool {
    match payload {
        Some(bytes) => g.len as usize == bytes.len() && sunrise_core::md5::md5(bytes) == g.digest,
        None => g.len == 0 && g.digest == NO_DIGEST,
    }
}

fn digest_of(bytes: &[u8]) -> io::Result<([u8; 16], u32)> {
    let len = u32::try_from(bytes.len()).map_err(|_| invalid("payload is too large"))?;
    Ok((sunrise_core::md5::md5(bytes), len))
}

fn pinned_of(g: &Generation) -> Option<&Path> {
    match &g.at {
        Location::Region {
            external: Some(path),
            ..
        }
        | Location::File { path } => Some(&path.0),
        _ => None,
    }
}

/// The folder whose sync makes a create, link or rename of `path` durable, as `region::sync_parent` picks it.
fn parent_folder(path: &Path) -> PathBuf {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .to_owned()
}

/// One error reported for every record a shared force covered.
fn copied(error: &io::Error) -> io::Error {
    io::Error::new(error.kind(), error.to_string())
}

fn paths_agree(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Whether the file at `path` holds exactly generation `g`'s payload.
fn file_matches(path: &Path, g: &Generation) -> io::Result<bool> {
    match fs::read(path) {
        Ok(bytes) => Ok(payload_matches(Some(&bytes), g)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Step 8's vanilla backup, idempotent across replays: a backup already holding the decided generation's previous payload counts, else it is rewritten from the still-pinned input.
fn establish_backup(file: &Path, previous: &Path, old: &Generation) -> io::Result<()> {
    let backup = playerdata::dat_old_path(file);
    if file_matches(&backup, old)? {
        return playerdata::force_file(&backup);
    }
    if file_matches(previous, old)? {
        return playerdata::rewrite_dat_old(file, previous);
    }
    // The pinned input is reclaimed only after a backup was established once, and a backup is never a recovery source.
    log::warn!(
        "Sunrise: the backup {} no longer holds the replaced generation",
        backup.display()
    );
    Ok(())
}

impl Canonical {
    fn path(&self) -> &Path {
        match self {
            Self::Region { path, .. } | Self::File { path } => path,
        }
    }

    /// A fresh read of the raw header slot and the payload (or the file) against a generation's exact entry and digest.
    fn matches(&self, g: &Generation) -> io::Result<bool> {
        match self {
            Self::Region { path, slot, .. } => {
                let want = match &g.at {
                    Location::Region {
                        raw_entry,
                        timestamp,
                        ..
                    } => RawSlot {
                        entry: *raw_entry,
                        timestamp: *timestamp,
                    },
                    Location::Absent => RawSlot::default(),
                    Location::File { .. } => return Ok(false),
                };
                if region::read_raw_header_entry(path, *slot)? != want {
                    return Ok(false);
                }
                if want.entry == 0 {
                    return Ok(g.len == 0);
                }
                let payload = region::read_published_payload(path, *slot)?;
                Ok(payload_matches(
                    payload.as_ref().map(|p| p.bytes.as_slice()),
                    g,
                ))
            }
            Self::File { path } => match &g.at {
                Location::Absent => Ok(!path.try_exists()?),
                Location::File { .. } => match fs::read(path) {
                    Ok(bytes) => Ok(payload_matches(Some(&bytes), g)),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
                    Err(e) => Err(e),
                },
                Location::Region { .. } => Ok(false),
            },
        }
    }

    /// Step 4 and reconciliation step 3: materialize a fresh `install` link from the pinned input and rename it into place.
    fn install(
        &self,
        g: &Generation,
        id: CommitId,
        attempt: u32,
        cached: Option<&mut RegionFile>,
    ) -> io::Result<()> {
        match self {
            Self::Region { path, chunk, slot } => {
                let (raw, external) = match &g.at {
                    Location::Region {
                        raw_entry,
                        timestamp,
                        external,
                    } => (
                        RawSlot {
                            entry: *raw_entry,
                            timestamp: *timestamp,
                        },
                        external.as_ref(),
                    ),
                    Location::Absent => (RawSlot::default(), None),
                    Location::File { .. } => return Err(invalid("a file generation of a region")),
                };
                let directory = path.parent().unwrap_or(Path::new("."));
                if let Some(pinned) = external {
                    region::install_from_pinned(
                        &pinned.0,
                        &region::install_external_path(directory, *chunk, id.0, attempt),
                        &region::external_payload_path(directory, *chunk),
                    )?;
                }
                match cached {
                    Some(region) => region.install_raw_slot(*chunk, raw),
                    None => region::write_raw_header_entry(path, *slot, raw),
                }
            }
            Self::File { path } => {
                use sunrise_world::crash_fixture::{CrashFixture, await_save_kill, selected};
                match &g.at {
                    Location::File { path: pinned } => {
                        match selected() {
                            Some(CrashFixture::SaveLevel)
                                if path.file_name().and_then(|n| n.to_str())
                                    == Some("level.dat") =>
                            {
                                // Kill with the prepared file pinned and the old one still in place.
                                await_save_kill("level");
                            }
                            Some(CrashFixture::SavePlayer)
                                if path
                                    .parent()
                                    .is_some_and(|parent| parent.ends_with("players/data")) =>
                            {
                                // Kill with the prepared file pinned and the old one still in place.
                                await_save_kill("player");
                            }
                            _ => {}
                        }
                        region::install_from_pinned(
                            &pinned.0,
                            &playerdata::dat_install_path(path, id.0, attempt),
                            path,
                        )
                    }
                    Location::Absent => {
                        region::remove_file_if_exists(path)?;
                        region::sync_parent(path)
                    }
                    Location::Region { .. } => Err(invalid("a region generation of a file")),
                }
            }
        }
    }

    /// Step 5: fsync the file and its folder, through the held handle or a fresh one.
    fn force(&self, cached: Option<&RegionFile>) -> io::Result<()> {
        match (self, cached) {
            (Self::Region { .. }, Some(region)) => region.force_with_directory(),
            (Self::Region { path, .. }, None) => region::force_path(path),
            (Self::File { path }, _) => region::sync_parent(path),
        }
    }
}

/// How a region record changes.
pub enum RegionChange<'a> {
    Put(&'a ChunkRecord),
    Clear { timestamp: u32 },
}

/// Handoff obligations touching one logical `SaveFile` at its current durable generation.
#[derive(Clone, Debug, Default)]
pub struct FileObligations {
    pub source_holds: Vec<(HandoffGen, AssignmentToken, OccurrenceRef, bool)>,
    pub source_retires: Vec<(HandoffGen, AssignmentToken, OccurrenceRef)>,
    pub dest_receives: Vec<(HandoffGen, AssignmentToken, Uuid)>,
    pub dest_holds: Vec<(HandoffGen, AssignmentToken, OccurrenceRef)>,
}

/// One publication's result: the outcome, the lineage effects of its durable decision, and obligations the authority refused.
#[derive(Debug)]
pub struct Published {
    pub outcome: WriteOutcome,
    pub effects: DecidedEffects,
    pub refused: Vec<ObligationRefusal>,
}

impl Published {
    fn plain(outcome: WriteOutcome) -> Self {
        Self {
            outcome,
            effects: DecidedEffects::default(),
            refused: Vec::new(),
        }
    }
}

/// A decision made durable by reconciliation.
#[derive(Debug)]
pub struct Reconciled {
    pub decision: Decision,
    pub effects: DecidedEffects,
}

struct Request<'a> {
    id: CommitId,
    target: RecordGen,
    old: Generation,
    prepared: Generation,
    occurrences: OccurrenceIndex,
    obligations: Obligations,
    canonical: Canonical,
    cached: Option<&'a mut RegionFile>,
    staged: Option<StagedChunk>,
}

/// One record entering a group commit; `region` indexes the locked region files the group's caller passes to every step.
pub struct GroupInput<'a> {
    pub file: SaveFile,
    pub region: usize,
    pub change: RegionChange<'a>,
    pub candidate: Option<PublicationCandidate>,
}

/// One record of a group commit, carried from staging to its decision.
pub struct GroupPublication {
    file: SaveFile,
    region: usize,
    state: GroupState,
}

enum GroupState {
    Done(Box<Published>),
    Open(Box<OpenPublication>),
}

impl GroupState {
    fn done(published: Published) -> Self {
        Self::Done(Box::new(published))
    }
}

/// A fenced, staged record whose decision is still to come.
struct OpenPublication {
    id: CommitId,
    target: RecordGen,
    old: Generation,
    prepared: Generation,
    occurrences: OccurrenceIndex,
    obligations: Obligations,
    canonical: Canonical,
    staged: Option<StagedChunk>,
    submitted: bool,
    failure: Option<io::Error>,
    effects: Option<DecidedEffects>,
}

impl GroupPublication {
    /// The record's posted result; one still open after `decide_group` is undecided.
    pub fn published(self) -> Published {
        match self.state {
            GroupState::Done(published) => *published,
            GroupState::Open(open) => Published::plain(WriteOutcome::Uncertain {
                file: self.file,
                commit: open.id,
            }),
        }
    }

    fn open_mut(&mut self) -> Option<&mut OpenPublication> {
        match &mut self.state {
            GroupState::Open(open) => Some(open),
            GroupState::Done(_) => None,
        }
    }

    /// Group step 1's force, without the world lock: each staged region file, pinned payload and folder once, before any intent names them.
    pub fn force_staged(group: &mut [Self], regions: &[&mut RegionFile]) {
        let mut files = BTreeMap::<usize, Option<io::Error>>::new(); // LOOKUP
        let mut folders = BTreeMap::<PathBuf, Option<io::Error>>::new(); // LOOKUP
        for entry in group.iter() {
            let GroupState::Open(open) = &entry.state else {
                continue;
            };
            if open.staged.is_some() {
                files.entry(entry.region).or_default();
            }
            if open.staged.is_some() || pinned_of(&open.old).is_some() {
                folders
                    .entry(parent_folder(regions[entry.region].path()))
                    .or_default();
            }
        }
        // ORDER-FREE: sorted keys
        for (&at, failed) in &mut files {
            *failed = regions[at].sync_all().err();
        }
        for entry in group.iter_mut() {
            let at = entry.region;
            let Some(open) = entry.open_mut() else {
                continue;
            };
            if let Some(Some(error)) = files.get(&at) {
                open.failure.get_or_insert_with(|| copied(error));
            } else if let Some(pinned) = open.staged.as_ref().and_then(|s| s.pinned_next.as_ref())
                && let Err(error) = region::sync_file(pinned)
            {
                open.failure.get_or_insert(error);
            }
        }
        // ORDER-FREE: sorted keys
        for (folder, failed) in &mut folders {
            *failed = region::sync_dir(folder).err();
        }
        for entry in group.iter_mut() {
            let folder = parent_folder(regions[entry.region].path());
            if let Some(open) = entry.open_mut()
                && let Some(Some(error)) = folders.get(&folder)
            {
                open.failure.get_or_insert_with(|| copied(error));
            }
        }
    }

    /// Group steps 4 and 5, without the world lock: every submitted header installed, each region file and folder forced once, then each record verified.
    pub fn install_and_force(group: &mut [Self], regions: &mut [&mut RegionFile]) {
        let mut files = BTreeMap::<usize, Option<io::Error>>::new(); // LOOKUP
        for entry in group.iter_mut() {
            let at = entry.region;
            let Some(open) = entry.open_mut() else {
                continue;
            };
            if !open.submitted || open.failure.is_some() {
                continue;
            }
            match open
                .canonical
                .install(&open.prepared, open.id, 0, Some(&mut *regions[at]))
            {
                Ok(()) => {
                    files.entry(at).or_default();
                }
                Err(error) => open.failure = Some(error),
            }
        }
        let mut folders = BTreeMap::<PathBuf, Option<io::Error>>::new(); // LOOKUP
        // ORDER-FREE: sorted keys
        for (&at, failed) in &mut files {
            *failed = regions[at].sync_all().err();
            folders
                .entry(parent_folder(regions[at].path()))
                .or_default();
        }
        // ORDER-FREE: sorted keys
        for (folder, failed) in &mut folders {
            *failed = region::sync_dir(folder).err();
        }
        for entry in group.iter_mut() {
            let at = entry.region;
            let folder = parent_folder(regions[at].path());
            let Some(open) = entry.open_mut() else {
                continue;
            };
            if !open.submitted || open.failure.is_some() {
                continue;
            }
            let forced = files
                .get(&at)
                .and_then(Option::as_ref)
                .or_else(|| folders.get(&folder).and_then(Option::as_ref));
            open.failure = match forced {
                Some(error) => Some(copied(error)),
                None => match open.canonical.matches(&open.prepared) {
                    Ok(true) => None,
                    Ok(false) => Some(io::Error::other("the prepared generation did not verify")),
                    Err(error) => Some(error),
                },
            };
        }
    }
}

/// The only component that publishes: the authority, its log, and the outcomes the game drains.
#[derive(Debug)]
pub struct WorldOwnership {
    layout: WorldLayout,
    log: OwnershipLog,
    authority: OwnershipAuthority,
    unretired: BTreeSet<CommitId>, // LOOKUP
    outcomes: VecDeque<WriteOutcome>,
    // Bumped whenever a region header is installed through a handle other than its cached one.
    region_epochs: BTreeMap<PhysicalSaveFile, u64>, // LOOKUP
    // Records a group commit fenced and decides with this lock released; nobody else reconciles them meanwhile.
    in_flight: BTreeSet<SaveFile>, // LOOKUP
    published: Arc<Condvar>,
}

impl WorldOwnership {
    /// Loads the log and replays it; undecided intents stay fenced until `reconcile_open`.
    pub fn open(world_root: &Path) -> io::Result<Self> {
        let layout = WorldLayout::new(world_root);
        let (log, entries) = OwnershipLog::open(&layout.log_path())?;
        let mut authority = OwnershipAuthority::new();
        let mut unretired = BTreeSet::new(); // LOOKUP
        for entry in &entries {
            authority.replay(entry).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("ownership log entry refused on replay: {e:?}"),
                )
            })?;
            match entry {
                LogEntry::Intent(intent) => {
                    unretired.insert(intent.id);
                }
                LogEntry::Retired { id } => {
                    unretired.remove(id);
                }
                _ => {}
            }
        }
        Ok(Self {
            layout,
            log,
            authority,
            unretired,
            outcomes: VecDeque::new(),
            region_epochs: BTreeMap::new(),
            in_flight: BTreeSet::new(),
            published: Arc::new(Condvar::new()),
        })
    }

    pub fn shared(self) -> SharedOwnership {
        Arc::new(Mutex::new(self))
    }

    pub fn layout(&self) -> &WorldLayout {
        &self.layout
    }

    pub fn authority(&self) -> &OwnershipAuthority {
        &self.authority
    }

    pub fn log(&self) -> &OwnershipLog {
        &self.log
    }

    pub fn reserve_target(&mut self, file: &SaveFile) -> RecordGen {
        self.authority.reserve_target(file)
    }

    /// Ordinary readers of this record wait while this is true.
    pub fn blocks_readers(&self, file: &SaveFile) -> bool {
        self.authority.blocks_readers(file)
    }

    /// Whether a group commit holds `file` between its staging and its decision; a reader waits on `published_signal` until it ends.
    pub fn publishing(&self, file: &SaveFile) -> bool {
        self.in_flight.contains(file)
    }

    /// `publishing` for any record of one physical region.
    pub fn publishing_physical(&self, physical: &PhysicalSaveFile) -> bool {
        self.in_flight
            .iter()
            .any(|file| file.physical_file() == *physical)
    }

    /// Notified, under this world's own lock, whenever a group commit ends.
    pub fn published_signal(&self) -> Arc<Condvar> {
        Arc::clone(&self.published)
    }

    /// Ends the group commit of `files` and wakes their readers; ending one twice is harmless.
    pub fn end_publishing<'a>(&mut self, files: impl IntoIterator<Item = &'a SaveFile>) {
        // ORDER-FREE: removals commute
        for file in files {
            self.in_flight.remove(file);
        }
        self.published.notify_all();
    }

    /// The reader fence: every undecided publication of `file` is reconciled first; one that stays undecided refuses the read.
    pub fn settle_readers(&mut self, file: &SaveFile) -> io::Result<()> {
        for id in self.authority.reconcile_order() {
            let named = self
                .authority
                .publications()
                .intent(id)
                .is_some_and(|intent| intent.target.file == *file);
            if named {
                self.reconcile(id)?;
            }
        }
        if self.blocks_readers(file) {
            return Err(io::Error::other(
                "a publication of this record is undecided",
            ));
        }
        Ok(())
    }

    /// The reconnect barrier of a destination record: `settle_readers`, then every undecided publication that names a handoff still open toward it.
    pub fn settle_handoffs_to(&mut self, file: &SaveFile) -> io::Result<()> {
        self.settle_readers(file)?;
        let open = self.authority.open_handoffs_to(file);
        if open.is_empty() {
            return Ok(());
        }
        for id in self.authority.reconcile_order() {
            let names_open = self
                .authority
                .publications()
                .intent(id)
                .is_some_and(|intent| names_any(intent, &open));
            if names_open {
                self.reconcile(id)?;
            }
        }
        Ok(())
    }

    /// Active holds, retirements and incoming receipts touching `file`.
    pub fn file_obligations(&self, file: &SaveFile) -> FileObligations {
        let mut out = FileObligations::default();
        let trees = &self.authority.trees;
        for (&handoff, record) in &trees.handoffs {
            if record.source.r#gen.file == *file {
                match &record.phase {
                    HandoffPhase::Open | HandoffPhase::Cancelled => {
                        if trees.lineage.get(&record.source)
                            == Some(&LineageState::Durable { handoff })
                        {
                            out.source_holds.push((
                                handoff,
                                record.active,
                                record.source.clone(),
                                record.phase == HandoffPhase::Open,
                            ));
                        }
                    }
                    HandoffPhase::Received(receipt) => {
                        out.source_retires
                            .push((handoff, receipt.assign, record.source.clone()));
                    }
                    HandoffPhase::Retired => {}
                }
            }
            if record.dest == *file && record.source.r#gen.file != *file {
                match &record.phase {
                    HandoffPhase::Open => {
                        out.dest_receives
                            .push((handoff, record.active, record.origin.root_uuid));
                    }
                    HandoffPhase::Received(_) | HandoffPhase::Retired => {
                        if let Some(dest_occ) = &record.dest_occ
                            && dest_occ.r#gen.file == *file
                            && trees.lineage.get(dest_occ)
                                == Some(&LineageState::Durable { handoff })
                        {
                            out.dest_holds
                                .push((handoff, record.active, dest_occ.clone()));
                        }
                    }
                    HandoffPhase::Cancelled => {}
                }
            }
        }
        out
    }

    /// Save-all compaction of the log; true when entries were dropped.
    pub fn compact_log(&mut self) -> io::Result<bool> {
        self.log.compact()
    }

    /// `settle_readers` for every record of one physical region, before its header is listed.
    pub fn settle_physical(&mut self, physical: &PhysicalSaveFile) -> io::Result<()> {
        let files: BTreeSet<SaveFile> = self // LOOKUP
            .authority
            .reconcile_order()
            .into_iter()
            .filter_map(|id| self.authority.publications().intent(id))
            .map(|intent| intent.target.file.clone())
            .filter(|file| file.physical_file() == *physical)
            .collect();
        // ORDER-FREE: sorted keys
        for file in &files {
            self.settle_readers(file)?;
        }
        Ok(())
    }

    /// Every sector entry an unretired publication of `physical` still names: undecided ones keep both, decided ones until cleanup.
    fn region_pins(&self, physical: &PhysicalSaveFile) -> Vec<u32> {
        let mut pins = Vec::new();
        // ORDER-FREE: sorted keys
        for id in &self.unretired {
            let Some(intent) = self.authority.publications().intent(*id) else {
                continue;
            };
            if intent.target.file.physical_file() != *physical {
                continue;
            }
            for g in [&intent.old, &intent.prepared] {
                if let Location::Region { raw_entry, .. } = &g.at
                    && *raw_entry != 0
                {
                    pins.push(*raw_entry);
                }
            }
        }
        pins.sort_unstable();
        pins.dedup();
        pins
    }

    /// The physical region's one publication boundary: a cached header is resynchronized and every pin carried before it serves a read or an allocation.
    pub fn admit_region(
        &self,
        physical: &PhysicalSaveFile,
        region: &mut RegionFile,
    ) -> io::Result<()> {
        let epoch = self.region_epochs.get(physical).copied().unwrap_or(0);
        region.admit(epoch, &self.region_pins(physical))
    }

    fn invalidate_region(&mut self, file: &SaveFile) {
        if matches!(file, SaveFile::Region { .. }) {
            *self.region_epochs.entry(file.physical_file()).or_default() += 1;
        }
    }

    /// The outcomes posted since the last drain, bounded to the most recent entries.
    pub fn drain_outcomes(&mut self) -> Vec<WriteOutcome> {
        Vec::from(std::mem::take(&mut self.outcomes))
    }

    /// Runs a tree operation on the authority and makes the log entries it queued durable.
    pub fn update<R>(&mut self, f: impl FnOnce(&mut OwnershipAuthority) -> R) -> io::Result<R> {
        let out = f(&mut self.authority);
        self.flush_pending()?;
        Ok(out)
    }

    fn flush_pending(&mut self) -> io::Result<()> {
        if self.authority.pending_log.is_empty() {
            return Ok(());
        }
        self.log.ensure_open()?;
        let fresh: Vec<LogEntry> = self
            .authority
            .pending_log
            .iter()
            .filter(|entry| !matches!(entry, LogEntry::Intent(i) if self.log.has_intent(i.id)))
            .cloned()
            .collect();
        self.log.append(&fresh)?;
        self.authority.pending_log.clear();
        Ok(())
    }

    fn push_outcome(&mut self, outcome: WriteOutcome) {
        if self.outcomes.len() >= MAX_RETAINED_OUTCOMES {
            self.outcomes.pop_front();
        }
        self.outcomes.push_back(outcome);
    }

    fn post(&mut self, published: Published) -> Published {
        self.push_outcome(published.outcome.clone());
        published
    }

    fn rolled_back(&mut self, file: &SaveFile, kind: io::ErrorKind) -> Published {
        let published = self.rollback_of(file, kind);
        self.post(published)
    }

    /// A refused publication's outcome, not yet posted.
    fn rollback_of(&self, file: &SaveFile, kind: io::ErrorKind) -> Published {
        let kept = RecordGen {
            file: file.clone(),
            seq: self
                .authority
                .publications()
                .last_decided_seq(file)
                .unwrap_or(0),
        };
        Published::plain(WriteOutcome::RolledBack {
            file: file.clone(),
            kept,
            error: kind,
        })
    }

    /// Cleans up and retires every earlier decided publication of `file` before a successor stages anything.
    fn settle_predecessors(&mut self, file: &SaveFile) -> Result<(), CommitId> {
        let earlier: Vec<CommitId> = self
            .unretired
            .iter()
            .copied()
            .filter(|id| {
                self.authority
                    .publications()
                    .intent(*id)
                    .is_some_and(|i| i.target.file == *file)
            })
            .collect();
        for id in earlier {
            if self.authority.publications().decision(id).is_none() && self.reconcile(id).is_err() {
                return Err(id);
            }
            if self.cleanup(id).is_err() {
                return Err(id);
            }
        }
        Ok(())
    }

    /// The candidate's target, refused when it names another record or one already superseded.
    fn candidate_target(
        &mut self,
        file: &SaveFile,
        candidate: Option<&PublicationCandidate>,
    ) -> Option<RecordGen> {
        let target = match candidate {
            Some(candidate) if candidate.target.file != *file => return None,
            Some(candidate) => candidate.target.clone(),
            None => self.authority.reserve_target(file),
        };
        let superseded = self
            .authority
            .publications()
            .last_decided_seq(file)
            .is_some_and(|seq| target.seq <= seq);
        (!superseded).then_some(target)
    }

    /// Publishes one region record: steps 1 and 2 stage and pin, then the shared protocol of steps 3 to 8.
    pub fn publish_region(
        &mut self,
        file: &SaveFile,
        region: &mut RegionFile,
        change: RegionChange<'_>,
        candidate: Option<PublicationCandidate>,
    ) -> Published {
        let SaveFile::Region {
            chunk_x, chunk_z, ..
        } = file
        else {
            return self.rolled_back(file, io::ErrorKind::InvalidInput);
        };
        let chunk = ChunkPos::new(*chunk_x, *chunk_z);
        let mapped = match self.layout.canonical(file) {
            Ok(Canonical::Region { path, slot, .. }) => (path, slot),
            _ => return self.rolled_back(file, io::ErrorKind::InvalidInput),
        };
        if !paths_agree(&mapped.0, region.path()) {
            return self.rolled_back(file, io::ErrorKind::InvalidInput);
        }
        let canonical = Canonical::Region {
            path: region.path().to_owned(),
            chunk,
            slot: mapped.1,
        };
        if let Err(commit) = self.settle_predecessors(file) {
            return self.post(Published::plain(WriteOutcome::Uncertain {
                file: file.clone(),
                commit,
            }));
        }
        if let Err(e) = self.admit_region(&file.physical_file(), region) {
            return self.rolled_back(file, e.kind());
        }
        let id = self.authority.fresh_commit();
        let Some(target) = self.candidate_target(file, candidate.as_ref()) else {
            return self.rolled_back(file, io::ErrorKind::InvalidInput);
        };
        let (occurrences, obligations) = candidate
            .map(|c| (c.occurrences, c.obligations))
            .unwrap_or_default();
        let old_raw = match region.raw_slot(chunk) {
            Ok(raw) => raw,
            Err(e) => return self.rolled_back(file, e.kind()),
        };
        let slot = mapped.1;
        let old_payload = match region::read_published_payload(region.path(), slot) {
            Ok(payload) => payload,
            Err(e) => return self.rolled_back(file, e.kind()),
        };
        if matches!(change, RegionChange::Clear { .. })
            && old_raw.entry == 0
            && obligations.is_empty()
        {
            let kept = RecordGen {
                file: file.clone(),
                seq: self
                    .authority
                    .publications()
                    .last_decided_seq(file)
                    .unwrap_or(0),
            };
            return self.post(Published::plain(WriteOutcome::Durable {
                file: file.clone(),
                r#gen: kept,
            }));
        }
        let staged = match &change {
            RegionChange::Put(record) => match region.stage(chunk, record, id.0) {
                Ok(staged) => Some(staged),
                Err(e) => return self.rolled_back(file, e.kind()),
            },
            RegionChange::Clear { .. } => None,
        };
        let directory = region.path().parent().unwrap_or(Path::new(".")).to_owned();
        let mut old_external = None;
        if old_payload.as_ref().is_some_and(|p| p.external) {
            match region::pin_prev_external(&directory, chunk, id.0) {
                Ok(Some(path)) => old_external = Some(PreservedPath(path)),
                Ok(None) => {}
                Err(e) => {
                    if let Some(staged) = &staged {
                        region.abandon(staged);
                    }
                    return self.rolled_back(file, e.kind());
                }
            }
        }
        let old = match &old_payload {
            Some(payload) => {
                let (digest, len) = match digest_of(&payload.bytes) {
                    Ok(pair) => pair,
                    Err(e) => return self.rolled_back(file, e.kind()),
                };
                Generation {
                    at: Location::Region {
                        raw_entry: old_raw.entry,
                        timestamp: old_raw.timestamp,
                        external: old_external,
                    },
                    digest,
                    len,
                }
            }
            None => Generation {
                at: Location::Region {
                    raw_entry: old_raw.entry,
                    timestamp: old_raw.timestamp,
                    external: None,
                },
                digest: NO_DIGEST,
                len: 0,
            },
        };
        let prepared = match (&change, &staged) {
            (RegionChange::Put(record), Some(staged)) => {
                let (digest, len) = match digest_of(&record.payload()) {
                    Ok(pair) => pair,
                    Err(e) => {
                        region.abandon(staged);
                        if let Some(pinned) = pinned_of(&old) {
                            let _ = region::remove_file_if_exists(pinned);
                        }
                        return self.rolled_back(file, e.kind());
                    }
                };
                Generation {
                    at: Location::Region {
                        raw_entry: staged.entry,
                        timestamp: staged.timestamp,
                        external: staged.pinned_next.clone().map(PreservedPath),
                    },
                    digest,
                    len,
                }
            }
            _ => Generation {
                at: Location::Region {
                    raw_entry: 0,
                    timestamp: match &change {
                        RegionChange::Clear { timestamp } => *timestamp,
                        RegionChange::Put(record) => record.timestamp,
                    },
                    external: None,
                },
                digest: NO_DIGEST,
                len: 0,
            },
        };
        self.commit(Request {
            id,
            target,
            old,
            prepared,
            occurrences,
            obligations,
            canonical,
            cached: Some(region),
            staged,
        })
    }

    /// Whether a region record may join a group commit: no tree obligations and no durable tree copy in its current generation, so no handoff it names can move between its intent and its decision.
    pub fn groups(&self, file: &SaveFile, candidate: Option<&PublicationCandidate>) -> bool {
        if candidate.is_some_and(|c| !c.obligations.is_empty()) {
            return false;
        }
        let Some(seq) = self.authority.publications().last_decided_seq(file) else {
            return true;
        };
        let current = RecordGen {
            file: file.clone(),
            seq,
        };
        let from = OccurrenceRef {
            r#gen: current.clone(),
            path: OccPath::new(),
            root_uuid: [i32::MIN; 4],
        };
        !self
            .authority
            .trees
            .lineage
            .range(from..)
            .take_while(|(occ, _)| occ.r#gen == current)
            .any(|(_, state)| matches!(state, LineageState::Durable { .. }))
    }

    /// Group steps 1 and 2 under this lock: predecessors settled, each region admitted once, then every record fenced, staged unforced and pinned; one input per record, in order.
    pub fn stage_group(
        &mut self,
        inputs: Vec<GroupInput<'_>>,
        regions: &mut [&mut RegionFile],
    ) -> Vec<GroupPublication> {
        let settled: Vec<_> = inputs
            .into_iter()
            .map(|input| {
                let mapped = self.settle_group_input(&input, &*regions[input.region]);
                (input, mapped)
            })
            .collect();
        let mut admitted = BTreeMap::<usize, Option<io::ErrorKind>>::new(); // LOOKUP
        for (input, mapped) in &settled {
            if mapped.is_ok() && !admitted.contains_key(&input.region) {
                let refused = self
                    .admit_region(&input.file.physical_file(), &mut *regions[input.region])
                    .err()
                    .map(|e| e.kind());
                admitted.insert(input.region, refused);
            }
        }
        settled
            .into_iter()
            .map(|(input, mapped)| {
                let file = input.file.clone();
                let at = input.region;
                let state = match (mapped, admitted.get(&at)) {
                    (Err(done), _) => GroupState::Done(done),
                    (Ok(_), Some(Some(kind))) => GroupState::done(self.rollback_of(&file, *kind)),
                    (Ok((chunk, slot)), _) => self.stage_one(input, chunk, slot, &mut *regions[at]),
                };
                GroupPublication {
                    file,
                    region: at,
                    state,
                }
            })
            .collect()
    }

    /// The record's slot in `region`, with every earlier publication of it settled.
    fn settle_group_input(
        &mut self,
        input: &GroupInput<'_>,
        region: &RegionFile,
    ) -> Result<(ChunkPos, usize), Box<Published>> {
        let file = &input.file;
        let SaveFile::Region {
            chunk_x, chunk_z, ..
        } = file
        else {
            return Err(Box::new(
                self.rollback_of(file, io::ErrorKind::InvalidInput),
            ));
        };
        let chunk = ChunkPos::new(*chunk_x, *chunk_z);
        let (path, slot) = match self.layout.canonical(file) {
            Ok(Canonical::Region { path, slot, .. }) => (path, slot),
            _ => {
                return Err(Box::new(
                    self.rollback_of(file, io::ErrorKind::InvalidInput),
                ));
            }
        };
        if !paths_agree(&path, region.path()) {
            return Err(Box::new(
                self.rollback_of(file, io::ErrorKind::InvalidInput),
            ));
        }
        if let Err(commit) = self.settle_predecessors(file) {
            return Err(Box::new(Published::plain(WriteOutcome::Uncertain {
                file: file.clone(),
                commit,
            })));
        }
        Ok((chunk, slot))
    }

    /// One record of `stage_group`: fenced before it stages, so no handoff begins from it and no reader reconciles it until `decide_group`.
    fn stage_one(
        &mut self,
        input: GroupInput<'_>,
        chunk: ChunkPos,
        slot: usize,
        region: &mut RegionFile,
    ) -> GroupState {
        let GroupInput {
            file,
            change,
            candidate,
            ..
        } = input;
        let id = self.authority.fresh_commit();
        let Some(target) = self.candidate_target(&file, candidate.as_ref()) else {
            return GroupState::done(self.rollback_of(&file, io::ErrorKind::InvalidInput));
        };
        let (occurrences, obligations) = candidate
            .map(|c| (c.occurrences, c.obligations))
            .unwrap_or_default();
        let old_raw = match region.raw_slot(chunk) {
            Ok(raw) => raw,
            Err(e) => return GroupState::done(self.rollback_of(&file, e.kind())),
        };
        let old_payload = match region::read_published_payload(region.path(), slot) {
            Ok(payload) => payload,
            Err(e) => return GroupState::done(self.rollback_of(&file, e.kind())),
        };
        if matches!(change, RegionChange::Clear { .. })
            && old_raw.entry == 0
            && obligations.is_empty()
        {
            let kept = RecordGen {
                file: file.clone(),
                seq: self
                    .authority
                    .publications()
                    .last_decided_seq(&file)
                    .unwrap_or(0),
            };
            return GroupState::done(Published::plain(WriteOutcome::Durable {
                file,
                r#gen: kept,
            }));
        }
        if let Err(refusal) = self.authority.acquire_fence(&file, id) {
            let (FenceRefusal::Held { by } | FenceRefusal::Uncertain { by }) = refusal;
            return GroupState::done(Published::plain(WriteOutcome::Uncertain {
                file,
                commit: by,
            }));
        }
        self.in_flight.insert(file.clone());
        let staged = match &change {
            RegionChange::Put(record) => match region.stage_unsynced(chunk, record, id.0) {
                Ok(staged) => Some(staged),
                Err(e) => {
                    self.authority.release_fence(&file, id);
                    self.in_flight.remove(&file);
                    return GroupState::done(self.rollback_of(&file, e.kind()));
                }
            },
            RegionChange::Clear { .. } => None,
        };
        let directory = parent_folder(region.path());
        let generations = (|| -> io::Result<(Generation, Generation)> {
            let mut old_external = None;
            if old_payload.as_ref().is_some_and(|p| p.external) {
                old_external =
                    region::pin_prev_external_unsynced(&directory, chunk, id.0)?.map(PreservedPath);
            }
            let (digest, len) = match &old_payload {
                Some(payload) => digest_of(&payload.bytes)?,
                None => (NO_DIGEST, 0),
            };
            let old = Generation {
                at: Location::Region {
                    raw_entry: old_raw.entry,
                    timestamp: old_raw.timestamp,
                    external: old_external,
                },
                digest,
                len,
            };
            let prepared = match (&change, &staged) {
                (RegionChange::Put(record), Some(staged)) => {
                    let (digest, len) = digest_of(&record.payload())?;
                    Generation {
                        at: Location::Region {
                            raw_entry: staged.entry,
                            timestamp: staged.timestamp,
                            external: staged.pinned_next.clone().map(PreservedPath),
                        },
                        digest,
                        len,
                    }
                }
                _ => Generation {
                    at: Location::Region {
                        raw_entry: 0,
                        timestamp: match &change {
                            RegionChange::Clear { timestamp } => *timestamp,
                            RegionChange::Put(record) => record.timestamp,
                        },
                        external: None,
                    },
                    digest: NO_DIGEST,
                    len: 0,
                },
            };
            Ok((old, prepared))
        })();
        match generations {
            Ok((old, prepared)) => GroupState::Open(Box::new(OpenPublication {
                id,
                target,
                old,
                prepared,
                occurrences,
                obligations,
                canonical: Canonical::Region {
                    path: region.path().to_owned(),
                    chunk,
                    slot,
                },
                staged,
                submitted: false,
                failure: None,
                effects: None,
            })),
            Err(e) => {
                if let Some(staged) = &staged {
                    region.abandon(staged);
                }
                let pinned = region::pinned_external_path(
                    &directory,
                    chunk,
                    region::PinnedExternal::Prev,
                    id.0,
                );
                let _ = region::remove_file_if_exists(&pinned);
                self.authority.release_fence(&file, id);
                self.in_flight.remove(&file);
                GroupState::done(self.rollback_of(&file, e.kind()))
            }
        }
    }

    /// Releases a fenced record nothing published: its staged sectors and pinned inputs go, its fence opens.
    fn abandon_open(&mut self, file: &SaveFile, open: &OpenPublication, region: &mut RegionFile) {
        if let Some(staged) = &open.staged {
            region.abandon(staged);
        }
        for g in [&open.old, &open.prepared] {
            if let Some(pinned) = pinned_of(g) {
                let _ = region::remove_file_if_exists(pinned);
            }
        }
        self.authority.release_fence(file, open.id);
        self.in_flight.remove(file);
    }

    /// Group step 3 under this lock: every forced record's intent submitted, then one log append and force for all of them.
    pub fn submit_group(
        &mut self,
        group: &mut [GroupPublication],
        regions: &mut [&mut RegionFile],
    ) {
        let mut submitted = false;
        for entry in group.iter_mut() {
            let GroupState::Open(open) = &mut entry.state else {
                continue;
            };
            let done = if let Some(error) = open.failure.take() {
                self.abandon_open(&entry.file, open, &mut *regions[entry.region]);
                Some(self.rollback_of(&entry.file, error.kind()))
            } else {
                let mut intent = PublishIntent {
                    id: open.id,
                    target: open.target.clone(),
                    old: open.old.clone(),
                    prepared: open.prepared.clone(),
                    receives: SmallVec::new(),
                    retires: SmallVec::new(),
                    holds: SmallVec::new(),
                };
                open.obligations.clone().install(&mut intent);
                self.hold_unheld_roots(&open.occurrences, &mut intent);
                match self.authority.submit(intent) {
                    Ok(()) => {
                        // Live and replayed intents share one lifecycle: pinned and drained from submission until `Retired` is appended.
                        self.unretired.insert(open.id);
                        open.submitted = true;
                        submitted = true;
                        None
                    }
                    Err(SubmitRefusal::Obligation(why)) => {
                        self.abandon_open(&entry.file, open, &mut *regions[entry.region]);
                        let mut refused =
                            self.rollback_of(&entry.file, io::ErrorKind::InvalidInput);
                        refused.refused.push(why);
                        Some(refused)
                    }
                    Err(_) => {
                        self.abandon_open(&entry.file, open, &mut *regions[entry.region]);
                        Some(Published::plain(WriteOutcome::Uncertain {
                            file: entry.file.clone(),
                            commit: open.id,
                        }))
                    }
                }
            };
            if let Some(done) = done {
                entry.state = GroupState::done(done);
            }
        }
        if submitted && let Err(error) = self.flush_pending() {
            for entry in group.iter_mut() {
                if let Some(open) = entry.open_mut()
                    && open.submitted
                {
                    open.failure = Some(copied(&error));
                }
            }
        }
    }

    /// Group steps 6 and 7 under this lock: every verified record's `Decided` in one log append and force, a failed one reconciled alone; then the group's readers wake and its outcomes post in order.
    pub fn decide_group(
        &mut self,
        group: &mut [GroupPublication],
        regions: &mut [&mut RegionFile],
    ) {
        let mut decisions = Vec::new();
        let mut entries = Vec::new();
        for (at, entry) in group.iter_mut().enumerate() {
            let Some(open) = entry.open_mut() else {
                continue;
            };
            if !open.submitted || open.failure.is_some() {
                continue;
            }
            match self
                .authority
                .prepare_decision(open.id, Decision::Durable(open.target.clone()))
            {
                Ok(prepared) => {
                    if self.log.decision_on_disk(open.id).is_none() {
                        entries.push(prepared.entry());
                    }
                    decisions.push((at, prepared));
                }
                Err(why) => open.failure = Some(refusal_error(why)),
            }
        }
        let forced = self.log.append(&entries);
        for (at, prepared) in decisions {
            let Some(open) = group[at].open_mut() else {
                continue;
            };
            let applied = match &forced {
                Ok(()) => self
                    .authority
                    .apply_forced_decision(prepared.forced())
                    .map_err(refusal_error),
                Err(error) => Err(copied(error)),
            };
            match applied {
                Ok(effects) => open.effects = Some(effects),
                Err(error) => open.failure = Some(error),
            }
        }
        let mut touched = BTreeMap::<usize, PhysicalSaveFile>::new(); // LOOKUP
        for entry in group.iter_mut() {
            let file = entry.file.clone();
            let published = match &mut entry.state {
                GroupState::Done(_) => continue,
                GroupState::Open(open) => match open.effects.take() {
                    Some(effects) => Published {
                        outcome: WriteOutcome::Durable {
                            file: file.clone(),
                            r#gen: open.target.clone(),
                        },
                        effects,
                        refused: Vec::new(),
                    },
                    None => {
                        let kind = open
                            .failure
                            .as_ref()
                            .map_or(io::ErrorKind::Other, io::Error::kind);
                        self.in_flight.remove(&file);
                        self.authority.mark_uncertain(open.id);
                        self.invalidate_region(&file);
                        match self.reconcile(open.id) {
                            Ok(Reconciled {
                                decision: Decision::Durable(gen_),
                                effects,
                            }) => Published {
                                outcome: WriteOutcome::Durable {
                                    file: file.clone(),
                                    r#gen: gen_,
                                },
                                effects,
                                refused: Vec::new(),
                            },
                            Ok(Reconciled {
                                decision: Decision::RolledBack(kept),
                                effects,
                            }) => Published {
                                outcome: WriteOutcome::RolledBack {
                                    file: file.clone(),
                                    kept,
                                    error: kind,
                                },
                                effects,
                                refused: Vec::new(),
                            },
                            Err(_) => Published::plain(WriteOutcome::Uncertain {
                                file: file.clone(),
                                commit: open.id,
                            }),
                        }
                    }
                },
            };
            touched.insert(entry.region, file.physical_file());
            entry.state = GroupState::done(published);
        }
        let files: Vec<SaveFile> = group.iter().map(|entry| entry.file.clone()).collect();
        self.end_publishing(&files);
        // ORDER-FREE: sorted keys
        for (at, physical) in touched {
            if let Err(e) = self.admit_region(&physical, &mut *regions[at]) {
                log::warn!("Sunrise: a cached region header is not resynchronized: {e}");
            }
        }
        for entry in group.iter() {
            if let GroupState::Done(published) = &entry.state {
                self.push_outcome(published.outcome.clone());
            }
        }
    }

    /// Publishes a whole file (player `.dat`, data file); `None` deletes it.
    pub fn publish_file(
        &mut self,
        file: &SaveFile,
        bytes: Option<&[u8]>,
        candidate: Option<PublicationCandidate>,
    ) -> Published {
        let canonical = match self.layout.canonical(file) {
            Ok(canonical @ Canonical::File { .. }) => canonical,
            _ => return self.rolled_back(file, io::ErrorKind::InvalidInput),
        };
        let path = canonical.path().to_owned();
        if let Err(commit) = self.settle_predecessors(file) {
            return self.post(Published::plain(WriteOutcome::Uncertain {
                file: file.clone(),
                commit,
            }));
        }
        let id = self.authority.fresh_commit();
        let Some(target) = self.candidate_target(file, candidate.as_ref()) else {
            return self.rolled_back(file, io::ErrorKind::InvalidInput);
        };
        let (occurrences, obligations) = candidate
            .map(|c| (c.occurrences, c.obligations))
            .unwrap_or_default();
        let staged = (|| -> io::Result<(Generation, Generation)> {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            let old_bytes = match fs::read(&path) {
                Ok(bytes) => Some(bytes),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            };
            let tmp = playerdata::dat_tmp_path(&path, id.0);
            let prev = playerdata::dat_prev_path(&path, id.0);
            let prepared = match bytes {
                Some(bytes) => {
                    region::remove_file_if_exists(&tmp)?;
                    region::write_new_synced(&tmp, bytes)?;
                    let (digest, len) = digest_of(bytes)?;
                    Generation {
                        at: Location::File {
                            path: PreservedPath(tmp),
                        },
                        digest,
                        len,
                    }
                }
                None => Generation {
                    at: Location::Absent,
                    digest: NO_DIGEST,
                    len: 0,
                },
            };
            region::sync_parent(&path)?;
            let old = match &old_bytes {
                Some(old_bytes) => {
                    region::remove_file_if_exists(&prev)?;
                    region::link_or_copy(&path, &prev)?;
                    let (digest, len) = digest_of(old_bytes)?;
                    Generation {
                        at: Location::File {
                            path: PreservedPath(prev),
                        },
                        digest,
                        len,
                    }
                }
                None => Generation {
                    at: Location::Absent,
                    digest: NO_DIGEST,
                    len: 0,
                },
            };
            region::sync_parent(&path)?;
            Ok((old, prepared))
        })();
        let (old, prepared) = match staged {
            Ok(pair) => pair,
            Err(e) => {
                let _ = region::remove_file_if_exists(&playerdata::dat_tmp_path(&path, id.0));
                let _ = region::remove_file_if_exists(&playerdata::dat_prev_path(&path, id.0));
                return self.rolled_back(file, e.kind());
            }
        };
        self.commit(Request {
            id,
            target,
            old,
            prepared,
            occurrences,
            obligations,
            canonical,
            cached: None,
            staged: None,
        })
    }

    /// Carries every durable tree copy of the overwritten generation that no hold names and the snapshot still holds, at its exact index path.
    fn hold_unheld_roots(&self, occurrences: &OccurrenceIndex, intent: &mut PublishIntent) {
        let file = &intent.target.file;
        let Some(seq) = self.authority.publications().last_decided_seq(file) else {
            return;
        };
        let overwritten = RecordGen {
            file: file.clone(),
            seq,
        };
        let from = OccurrenceRef {
            r#gen: overwritten.clone(),
            path: OccPath::new(),
            root_uuid: [i32::MIN; 4],
        };
        let trees = &self.authority.trees;
        for (occ, state) in trees.lineage.range(from..) {
            if occ.r#gen != overwritten {
                break;
            }
            let LineageState::Durable { handoff } = state else {
                continue;
            };
            if intent.holds.iter().any(|held| held.previous == *occ) {
                continue;
            }
            let (Some(record), Some((occurrence, _))) = (
                trees.handoffs.get(handoff),
                occurrences.occurrence(&intent.target, &occ.root_uuid),
            ) else {
                continue;
            };
            intent.holds.push(HeldOccurrence {
                handoff: *handoff,
                assign: record.active,
                previous: occ.clone(),
                occurrence,
            });
        }
    }

    fn abandon(&mut self, request: &mut Request<'_>) {
        if let (Some(region), Some(staged)) = (request.cached.as_deref_mut(), &request.staged) {
            region.abandon(staged);
        }
        for g in [&request.old, &request.prepared] {
            if let Some(pinned) = pinned_of(g) {
                let _ = region::remove_file_if_exists(pinned);
            }
        }
    }

    /// Steps 3 to 8 for a prepared publication.
    fn commit(&mut self, mut request: Request<'_>) -> Published {
        let id = request.id;
        let file = request.target.file.clone();
        let mut intent = PublishIntent {
            id,
            target: request.target.clone(),
            old: request.old.clone(),
            prepared: request.prepared.clone(),
            receives: SmallVec::new(),
            retires: SmallVec::new(),
            holds: SmallVec::new(),
        };
        request.obligations.clone().install(&mut intent);
        self.hold_unheld_roots(&request.occurrences, &mut intent);
        // `submit` checks obligations before the file fence, so this unfenced probe registers nothing.
        if let Err(SubmitRefusal::Obligation(why)) = self.authority.submit(intent.clone()) {
            self.abandon(&mut request);
            let mut refused = self.rolled_back(&file, io::ErrorKind::InvalidInput);
            refused.refused.push(why);
            return refused;
        }
        if let Err(refusal) = self.authority.acquire_fence(&file, id) {
            let (FenceRefusal::Held { by } | FenceRefusal::Uncertain { by }) = refusal;
            self.abandon(&mut request);
            return self.post(Published::plain(WriteOutcome::Uncertain {
                file,
                commit: by,
            }));
        }
        if self.authority.submit(intent).is_err() {
            self.authority.release_fence(&file, id);
            self.abandon(&mut request);
            return self.post(Published::plain(WriteOutcome::Uncertain {
                file,
                commit: id,
            }));
        }
        // Live and replayed intents share one lifecycle: pinned and drained from submission until `Retired` is appended.
        self.unretired.insert(id);
        let attempt = (|| -> io::Result<Reconciled> {
            self.flush_pending()?;
            request
                .canonical
                .install(&request.prepared, id, 0, request.cached.as_deref_mut())?;
            request.canonical.force(request.cached.as_deref())?;
            if !request.canonical.matches(&request.prepared)? {
                return Err(io::Error::other("the prepared generation did not verify"));
            }
            self.decide(id, Decision::Durable(request.target.clone()))
        })();
        let (outcome, effects) = match attempt {
            Ok(done) => (
                WriteOutcome::Durable {
                    file: file.clone(),
                    r#gen: request.target.clone(),
                },
                done.effects,
            ),
            Err(e) => {
                self.authority.mark_uncertain(id);
                self.invalidate_region(&file);
                match self.reconcile(id) {
                    Ok(Reconciled {
                        decision: Decision::Durable(gen_),
                        effects,
                    }) => (
                        WriteOutcome::Durable {
                            file: file.clone(),
                            r#gen: gen_,
                        },
                        effects,
                    ),
                    Ok(Reconciled {
                        decision: Decision::RolledBack(kept),
                        effects,
                    }) => (
                        WriteOutcome::RolledBack {
                            file: file.clone(),
                            kept,
                            error: e.kind(),
                        },
                        effects,
                    ),
                    Err(_) => (
                        WriteOutcome::Uncertain {
                            file: file.clone(),
                            commit: id,
                        },
                        DecidedEffects::default(),
                    ),
                }
            }
        };
        if self.authority.may_cleanup(id)
            && let Err(e) = self.cleanup(id)
        {
            log::warn!(
                "Sunrise: ownership cleanup of commit {} is retried: {e}",
                id.0
            );
        }
        if let Some(region) = request.cached.as_deref_mut()
            && let Err(e) = self.admit_region(&file.physical_file(), region)
        {
            log::warn!("Sunrise: a cached region header is not resynchronized: {e}");
        }
        self.post(Published {
            outcome,
            effects,
            refused: Vec::new(),
        })
    }

    /// Makes one decision durable (`Decided` appended and fsynced) and only then applies it to the authority.
    fn decide(&mut self, id: CommitId, outcome: Decision) -> io::Result<Reconciled> {
        let prepared = self
            .authority
            .prepare_decision(id, outcome.clone())
            .map_err(refusal_error)?;
        if self.log.decision_on_disk(id).is_none() {
            let entry = prepared.entry();
            self.log.append(&[entry])?;
        }
        let effects = self
            .authority
            .apply_forced_decision(prepared.forced())
            .map_err(refusal_error)?;
        Ok(Reconciled {
            decision: outcome,
            effects,
        })
    }

    /// Reconciliation steps 1 to 5 for one undecided intent; idempotent across crashes and retries.
    pub fn reconcile(&mut self, id: CommitId) -> io::Result<Reconciled> {
        let Some(intent) = self.authority.publications().intent(id).cloned() else {
            return Err(io::Error::other("unknown commit"));
        };
        if let Some(decision) = self.authority.publications().decision(id).cloned() {
            return Ok(Reconciled {
                decision,
                effects: DecidedEffects::default(),
            });
        }
        if self.in_flight.contains(&intent.target.file) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "a group commit of this record is in flight",
            ));
        }
        self.flush_pending()?;
        self.log.ensure_open()?;
        if !self.log.has_intent(id) {
            self.log.append(&[LogEntry::Intent(intent.clone())])?;
        }
        let file = intent.target.file.clone();
        let outcome = match self.log.decision_on_disk(id) {
            Some(decision) => decision,
            None => {
                if let Some(superseding) = self.authority.supersession_fence(&intent.target) {
                    Decision::RolledBack(superseding)
                } else {
                    let canonical = self.layout.canonical(&file)?;
                    let pick = if canonical.matches(&intent.prepared)? {
                        Selected::New
                    } else {
                        Selected::Old
                    };
                    let wanted = self
                        .authority
                        .select_install(id, pick)
                        .map_err(refusal_error)?
                        .clone();
                    self.invalidate_region(&file);
                    self.install_verified(&canonical, id, &wanted)?;
                    match pick {
                        Selected::New => Decision::Durable(intent.target.clone()),
                        Selected::Old => Decision::RolledBack(RecordGen {
                            file: file.clone(),
                            seq: self
                                .authority
                                .publications()
                                .last_decided_seq(&file)
                                .unwrap_or(0),
                        }),
                    }
                }
            }
        };
        self.decide(id, outcome)
    }

    /// Reconciliation steps 3 to 5: install from the pinned input unless already in place, force, verify; after an fsync error reinstall through fresh handles.
    fn install_verified(
        &mut self,
        canonical: &Canonical,
        id: CommitId,
        wanted: &Generation,
    ) -> io::Result<()> {
        let mut last = io::Error::other("the selected generation did not verify");
        let mut force_install = false;
        for attempt in 0..FORCE_ATTEMPTS {
            if (force_install || !canonical.matches(wanted)?)
                && let Err(e) = canonical.install(wanted, id, attempt, None)
            {
                last = e;
                force_install = true;
                continue;
            }
            if let Err(e) = canonical.force(None) {
                last = e;
                force_install = true;
                continue;
            }
            if canonical.matches(wanted)? {
                return Ok(());
            }
            force_install = true;
        }
        Err(last)
    }

    /// Reconciles every intent the log left undecided, in ascending `target.seq` per file; a failed file keeps its later intents fenced.
    pub fn reconcile_open(&mut self) -> Vec<(CommitId, io::Result<Reconciled>)> {
        let mut failed = BTreeSet::new(); // LOOKUP
        let mut results = Vec::new();
        for id in self.authority.reconcile_order() {
            let Some(file) = self
                .authority
                .publications()
                .intent(id)
                .map(|i| i.target.file.clone())
            else {
                continue;
            };
            if failed.contains(&file) {
                continue;
            }
            let result = self.reconcile(id);
            if result.is_err() {
                failed.insert(file);
            }
            results.push((id, result));
        }
        results
    }

    /// Step 8, strictly after `Decided` and replayable: establish `.dat_old`, remove pinned inputs and installs, append `Retired`; the dropped sectors stay pinned until then.
    fn cleanup(&mut self, id: CommitId) -> io::Result<()> {
        if self.cleanup_files(id)? {
            self.retire(id)?;
        }
        Ok(())
    }

    /// Step 8 before its `Retired` append; false when the commit is already gone.
    fn cleanup_files(&mut self, id: CommitId) -> io::Result<bool> {
        let Some(intent) = self.authority.publications().intent(id).cloned() else {
            self.unretired.remove(&id);
            return Ok(false);
        };
        if !self.authority.may_cleanup(id) {
            return Err(io::Error::other("cleanup before Decided"));
        }
        let owner = self.owns_canonical(&intent);
        let durable = matches!(
            self.authority.publications().decision(id),
            Some(Decision::Durable(_))
        );
        let kept = if durable {
            &intent.prepared
        } else {
            &intent.old
        };
        match self.layout.canonical(&intent.target.file)? {
            Canonical::Region { path, chunk, .. } => {
                let directory = path.parent().unwrap_or(Path::new("."));
                for g in [&intent.old, &intent.prepared] {
                    if let Some(pinned) = pinned_of(g) {
                        region::remove_file_if_exists(pinned)?;
                    }
                }
                region::remove_prefixed(directory, &region::external_install_prefix(chunk, id.0))?;
                if owner
                    && !matches!(
                        &kept.at,
                        Location::Region {
                            external: Some(_),
                            ..
                        }
                    )
                {
                    region::remove_file_if_exists(&region::external_payload_path(
                        directory, chunk,
                    ))?;
                }
            }
            Canonical::File { path } => {
                if durable
                    && owner
                    && playerdata::keeps_backup(&path)
                    && matches!(intent.prepared.at, Location::File { .. })
                    && let Location::File { path: previous } = &intent.old.at
                {
                    establish_backup(&path, &previous.0, &intent.old)?;
                }
                for g in [&intent.old, &intent.prepared] {
                    if let Some(pinned) = pinned_of(g) {
                        region::remove_file_if_exists(pinned)?;
                    }
                }
                if let Some(directory) = path.parent() {
                    region::remove_prefixed(
                        directory,
                        &playerdata::dat_install_prefix(&path, id.0),
                    )?;
                }
            }
        }
        Ok(true)
    }

    /// The one retirement: `Retired` is forced first, the authority drops the intent only after, and a `Retired` frame that survived a failed force is not appended twice.
    fn retire(&mut self, id: CommitId) -> io::Result<()> {
        let entry = self
            .authority
            .prepare_retirement(id)
            .map_err(refusal_error)?;
        self.flush_pending()?;
        self.log.ensure_open()?;
        if !self.log.has_retired(id) {
            self.log.append(&[entry])?;
        }
        self.authority.retire_forced(id).map_err(refusal_error)?;
        self.unretired.remove(&id);
        Ok(())
    }

    /// `retire` for many commits at once: one `Retired` append and force, then the authority drops each intent.
    fn retire_all(&mut self, ids: Vec<CommitId>) -> io::Result<()> {
        let mut retiring = Vec::with_capacity(ids.len());
        let mut entries = Vec::with_capacity(ids.len());
        for id in ids {
            match self.authority.prepare_retirement(id) {
                Ok(entry) => {
                    retiring.push(id);
                    entries.push(entry);
                }
                Err(why) => {
                    log::warn!("Sunrise: ownership commit {} is not retired: {why:?}", id.0)
                }
            }
        }
        if retiring.is_empty() {
            return Ok(());
        }
        self.flush_pending()?;
        self.log.ensure_open()?;
        entries.retain(
            |entry| !matches!(entry, LogEntry::Retired { id } if self.log.has_retired(*id)),
        );
        self.log.append(&entries)?;
        let mut failed = None;
        for id in retiring {
            match self.authority.retire_forced(id) {
                Ok(()) => {
                    self.unretired.remove(&id);
                }
                Err(why) => {
                    failed.get_or_insert_with(|| refusal_error(why));
                }
            }
        }
        failed.map_or(Ok(()), Err)
    }

    /// Whether this publication's generation is the record's authoritative one: not superseded by a newer durable generation and no later install of the record unresolved.
    fn owns_canonical(&self, intent: &PublishIntent) -> bool {
        let file = &intent.target.file;
        let superseded = self
            .authority
            .publications()
            .last_decided_seq(file)
            .is_some_and(|durable| durable > intent.target.seq);
        let later_open = self
            .unretired
            .iter()
            .filter(|other| **other != intent.id)
            .filter_map(|other| self.authority.publications().intent(*other))
            .any(|other| other.target.file == *file && other.target.seq > intent.target.seq);
        !superseded && !later_open
    }

    /// Retries the cleanup of every decided publication, retiring them in one log force, and compacts a large log; returns the commits still open.
    pub fn drain(&mut self) -> Vec<CommitId> {
        let decided: Vec<CommitId> = self
            .unretired
            .iter()
            .copied()
            .filter(|id| self.authority.may_cleanup(*id))
            .collect();
        let mut cleaned = Vec::with_capacity(decided.len());
        // ORDER-FREE: sorted keys
        for id in decided {
            match self.cleanup_files(id) {
                Ok(true) => cleaned.push(id),
                Ok(false) => {}
                Err(e) => log::warn!(
                    "Sunrise: ownership cleanup of commit {} is retried: {e}",
                    id.0
                ),
            }
        }
        let count = cleaned.len();
        if let Err(e) = self.retire_all(cleaned) {
            log::warn!("Sunrise: retiring {count} ownership commits is retried: {e}");
        }
        if self.log.len() > COMPACT_AT
            && let Err(e) = self.log.compact()
        {
            log::warn!("Sunrise: the ownership log is not compacted: {e}");
        }
        self.unretired.iter().copied().collect() // ORDER-FREE: sorted keys
    }

    /// Close: every open publication is driven to a decision; the commits that could not be are returned.
    pub fn close(&mut self) -> Vec<CommitId> {
        for (id, result) in self.reconcile_open() {
            if let Err(e) = result {
                log::warn!("Sunrise: ownership commit {} stays undecided: {e}", id.0);
            }
        }
        self.drain();
        self.authority.reconcile_order()
    }
}
