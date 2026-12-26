//! Crash-safe write-ahead journal of every file move.
//! Each move's intent is flushed to disk *before* moving the file, so a crash
//! or power cut can never leave a moved file missing from Undo.

use crate::config::{norm_path, AppPaths};
use crate::mover::{
    check_forward, discard, has_parent_traversal, is_reparse_point, is_unlocked, numbered_name,
    part_path, rename_no_replace, validate_single_name,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub type BatchId = u64;

const COMPACT_BYTES: u64 = 2_000_000;
const KEEP_DAYS: i64 = 30;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum BatchKind {
    Single,
    CatchUp,
    Sweep,
    Rescue,
    Imported,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum BatchState {
    Open,
    Done,
    Undone,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct MoveRec {
    pub src: PathBuf,
    pub dst: PathBuf,
}

#[derive(Clone, Debug)]
pub struct Batch {
    pub id: BatchId,
    pub time: String,
    pub kind: BatchKind,
    pub state: BatchState,
    /// Moves that can still be undone.
    pub moves: Vec<MoveRec>,
}

#[derive(Debug, Default)]
pub struct UndoReport {
    pub restored: Vec<PathBuf>,
    /// Files left at their sorted location and the reason each could not be restored.
    pub blocked: Vec<(PathBuf, String)>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "ev", rename_all = "snake_case")]
enum Ev {
    Begin {
        id: BatchId,
        time: String,
        kind: BatchKind,
    },
    Intent {
        id: BatchId,
        src: PathBuf,
        dst: PathBuf,
    },
    Moved {
        id: BatchId,
        src: PathBuf,
        dst: PathBuf,
    },
    Failed {
        id: BatchId,
    },
    Finish {
        id: BatchId,
    },
    Restored {
        id: BatchId,
        dst: PathBuf,
    },
    Undone {
        id: BatchId,
    },
    LeaveAlone {
        path: PathBuf,
        len: u64,
        mtime: u64,
    },
}

/// Legacy undo log format supported for one-time import.
#[derive(Deserialize)]
struct OldEntry {
    timestamp: String,
    src: PathBuf,
    dst: PathBuf,
}

pub struct Journal {
    path: PathBuf,
    batches: Vec<Batch>,
    /// Begun batches with no moves yet, so empty batches write nothing to disk.
    unwritten: HashSet<BatchId>,
    pending: HashMap<BatchId, MoveRec>,
    left_alone: HashMap<String, (PathBuf, u64, u64)>,
    /// Batches `undo_last` found blocked; skipped once to try older entries.
    tried: HashSet<BatchId>,
    next_id: BatchId,
}

fn stamp(p: &Path) -> Option<(u64, u64)> {
    let m = std::fs::metadata(p).ok()?;
    let t = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((m.len(), t.as_nanos() as u64))
}

fn valid(p: &Path) -> bool {
    p.is_absolute() && !has_parent_traversal(p) && p.file_name().is_some() && p.parent().is_some()
}

fn exists(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

fn lines<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> impl Iterator<Item = T> + '_ {
    bytes
        .split(|&b| b == b'\n')
        .filter_map(|l| serde_json::from_slice(l).ok())
}

fn encode(evs: &[Ev]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    for e in evs {
        serde_json::to_writer(&mut out, e).map_err(io::Error::other)?;
        out.push(b'\n');
    }
    Ok(out)
}

impl Journal {
    pub fn open(paths: &AppPaths) -> io::Result<Journal> {
        std::fs::create_dir_all(&paths.dir)?;
        let mut j = Journal {
            path: paths.journal.clone(),
            batches: Vec::new(),
            unwritten: HashSet::new(),
            pending: HashMap::new(),
            left_alone: HashMap::new(),
            tried: HashSet::new(),
            next_id: 1,
        };
        match std::fs::read(&j.path) {
            Ok(bytes) => {
                for ev in lines::<Ev>(&bytes) {
                    j.apply(ev);
                }
                if !bytes.is_empty() && !bytes.ends_with(b"\n") {
                    j.append_raw(b"\n")?; // a crash truncated the final line
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        j.recover()?;
        j.import(&paths.undo)?;
        if std::fs::metadata(&j.path)
            .map(|m| m.len() > COMPACT_BYTES)
            .unwrap_or(false)
        {
            j.compact()?;
        }
        Ok(j)
    }

    fn batch(&mut self, id: BatchId) -> Option<&mut Batch> {
        self.batches.iter_mut().rev().find(|b| b.id == id)
    }

    fn apply(&mut self, ev: Ev) {
        match ev {
            Ev::Begin { id, time, kind } => {
                self.next_id = self.next_id.max(id + 1);
                self.batches.push(Batch {
                    id,
                    time,
                    kind,
                    state: BatchState::Open,
                    moves: Vec::new(),
                });
            }
            Ev::Intent { id, src, dst } if valid(&src) && valid(&dst) => {
                self.pending.insert(id, MoveRec { src, dst });
            }
            Ev::Moved { id, src, dst } if valid(&src) && valid(&dst) => {
                self.pending.remove(&id);
                if let Some(b) = self.batch(id) {
                    b.moves.push(MoveRec { src, dst });
                }
            }
            Ev::Intent { .. } | Ev::Moved { .. } => {}
            Ev::Failed { id } => {
                self.pending.remove(&id);
            }
            Ev::Finish { id } => {
                if let Some(b) = self.batch(id) {
                    b.state = BatchState::Done;
                }
            }
            Ev::Restored { id, dst } => {
                if let Some(b) = self.batch(id) {
                    b.moves.retain(|m| m.dst != dst);
                }
            }
            Ev::Undone { id } => {
                if let Some(b) = self.batch(id) {
                    b.state = BatchState::Undone;
                }
            }
            Ev::LeaveAlone { path, len, mtime } => {
                self.left_alone.insert(norm_path(&path), (path, len, mtime));
            }
        }
    }

    fn append_raw(&self, bytes: &[u8]) -> io::Result<()> {
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        f.write_all(bytes)?;
        f.sync_data()
    }

    fn write(&mut self, evs: Vec<Ev>) -> io::Result<()> {
        self.append_raw(&encode(&evs)?)?;
        evs.into_iter().for_each(|e| self.apply(e));
        Ok(())
    }

    /// Resolve any move interrupted by a crash by inspecting the disk.
    fn recover(&mut self) -> io::Result<()> {
        let mut evs = Vec::new();
        for (&id, m) in &self.pending {
            if exists(&m.src) {
                discard(&part_path(&m.dst));
                evs.push(Ev::Failed { id });
            } else if exists(&m.dst) {
                evs.push(Ev::Moved {
                    id,
                    src: m.src.clone(),
                    dst: m.dst.clone(),
                });
            } else {
                continue; // drive not mounted: decide on a later start
            }
            evs.push(Ev::Finish { id });
        }
        for b in self
            .batches
            .iter()
            .filter(|b| b.state == BatchState::Open && !self.pending.contains_key(&b.id))
        {
            evs.push(Ev::Finish { id: b.id });
        }
        if evs.is_empty() {
            return Ok(());
        }
        self.write(evs)
    }

    fn import(&mut self, old: &Path) -> io::Result<()> {
        let bytes = match std::fs::read(old) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let mut evs = Vec::new();
        for (id, e) in (self.next_id..)
            .zip(lines::<OldEntry>(&bytes).filter(|e| valid(&e.src) && valid(&e.dst)))
        {
            evs.push(Ev::Begin {
                id,
                time: e.timestamp,
                kind: BatchKind::Imported,
            });
            evs.push(Ev::Moved {
                id,
                src: e.src,
                dst: e.dst,
            });
            evs.push(Ev::Finish { id });
        }
        if !evs.is_empty() {
            self.write(evs)?;
        }
        let mut done = old.as_os_str().to_os_string();
        done.push(".imported");
        std::fs::rename(old, PathBuf::from(done))
    }

    fn compact(&mut self) -> io::Result<()> {
        let cutoff = chrono::Local::now() - chrono::Duration::days(KEEP_DAYS);
        self.batches.retain(|b| {
            let recent = chrono::DateTime::parse_from_rfc3339(&b.time)
                .map(|t| t >= cutoff)
                .unwrap_or(false);
            b.state == BatchState::Open
                || (recent && b.state == BatchState::Done && !b.moves.is_empty())
        });
        // Forget files that changed or disappeared, while keeping entries for offline drives.
        self.left_alone.retain(|_, (p, len, mtime)| {
            !p.parent().is_some_and(Path::exists) || stamp(p) == Some((*len, *mtime))
        });
        let mut evs = Vec::new();
        for b in &self.batches {
            let id = b.id;
            evs.push(Ev::Begin {
                id,
                time: b.time.clone(),
                kind: b.kind,
            });
            evs.extend(b.moves.iter().map(|m| Ev::Moved {
                id,
                src: m.src.clone(),
                dst: m.dst.clone(),
            }));
            match self.pending.get(&id) {
                Some(m) => evs.push(Ev::Intent {
                    id,
                    src: m.src.clone(),
                    dst: m.dst.clone(),
                }),
                None => evs.push(Ev::Finish { id }),
            }
        }
        for (path, len, mtime) in self.left_alone.values() {
            evs.push(Ev::LeaveAlone {
                path: path.clone(),
                len: *len,
                mtime: *mtime,
            });
        }
        let mut tmp = self.path.as_os_str().to_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&encode(&evs)?)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &self.path)
    }

    /// Start a batch. Nothing is written until its first move.
    pub fn begin(&mut self, kind: BatchKind) -> BatchId {
        let id = self.next_id;
        self.apply(Ev::Begin {
            id,
            time: chrono::Local::now().to_rfc3339(),
            kind,
        });
        self.unwritten.insert(id);
        id
    }

    /// Move `src` into `dest_dir` without ever overwriting, journaling intent first.
    pub fn move_file(
        &mut self,
        id: BatchId,
        src: &Path,
        dest_dir: &Path,
        protected: &[PathBuf],
    ) -> io::Result<PathBuf> {
        check_forward(src, protected)?;
        let name = src
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unsupported file name"))?
            .to_string();
        validate_single_name(&name)?;
        std::fs::create_dir_all(dest_dir)?;
        for n in 0..10_000u32 {
            let dst = dest_dir.join(numbered_name(&name, n));
            if exists(&dst) {
                continue;
            }
            self.intend(id, src, &dst)?;
            match rename_no_replace(src, &dst) {
                Ok(true) => {
                    let ev = Ev::Moved {
                        id,
                        src: src.to_path_buf(),
                        dst: dst.clone(),
                    };
                    let _ = encode(std::slice::from_ref(&ev)).and_then(|b| self.append_raw(&b));
                    self.apply(ev);
                    return Ok(dst);
                }
                Ok(false) => continue, // another writer took this name first
                Err(e) => {
                    let _ = self.write(vec![Ev::Failed { id }]);
                    return Err(e);
                }
            }
        }
        let _ = self.write(vec![Ev::Failed { id }]);
        Err(io::Error::other("too many name collisions"))
    }

    fn intend(&mut self, id: BatchId, src: &Path, dst: &Path) -> io::Result<()> {
        let mut evs = Vec::new();
        if self.unwritten.contains(&id) {
            let b = self
                .batch(id)
                .ok_or_else(|| io::Error::other("unknown batch"))?;
            evs.push(Ev::Begin {
                id,
                time: b.time.clone(),
                kind: b.kind,
            });
        }
        evs.push(Ev::Intent {
            id,
            src: src.to_path_buf(),
            dst: dst.to_path_buf(),
        });
        self.append_raw(&encode(&evs)?)?;
        self.unwritten.remove(&id);
        self.pending.insert(
            id,
            MoveRec {
                src: src.to_path_buf(),
                dst: dst.to_path_buf(),
            },
        );
        Ok(())
    }

    pub fn finish(&mut self, id: BatchId) -> io::Result<()> {
        if self.unwritten.remove(&id) {
            self.batches.retain(|b| b.id != id);
            return Ok(());
        }
        self.apply(Ev::Finish { id });
        self.append_raw(&encode(&[Ev::Finish { id }])?)
    }

    /// Undoable batches, newest first.
    pub fn recent(&self, n: usize) -> Vec<Batch> {
        self.batches
            .iter()
            .rev()
            .filter(|b| b.state == BatchState::Done && !b.moves.is_empty())
            .take(n)
            .cloned()
            .collect()
    }

    /// Undo a single batch (LIFO within the batch).
    pub fn undo(&mut self, id: BatchId) -> Result<UndoReport, String> {
        let moves = match self.batch(id) {
            Some(b) if b.state == BatchState::Done && !b.moves.is_empty() => b.moves.clone(),
            _ => return Err("nothing to undo".into()),
        };
        let mut report = UndoReport::default();
        let mut problems = Vec::new();
        for m in moves.iter().rev() {
            match restore(m) {
                Ok(true) => {
                    let mut evs = vec![Ev::Restored {
                        id,
                        dst: m.dst.clone(),
                    }];
                    if let Some((len, mtime)) = stamp(&m.src) {
                        evs.push(Ev::LeaveAlone {
                            path: m.src.clone(),
                            len,
                            mtime,
                        });
                    }
                    self.write(evs).map_err(|e| {
                        format!("restored, but the journal could not be written: {e}")
                    })?;
                    report.restored.push(m.src.clone());
                }
                Ok(false) => {
                    problems.push(format!(
                        "'{}' no longer exists — entry dropped",
                        m.dst.display()
                    ));
                    self.write(vec![Ev::Restored {
                        id,
                        dst: m.dst.clone(),
                    }])
                    .map_err(|e| e.to_string())?;
                }
                Err(e) => {
                    problems.push(e.clone());
                    report.blocked.push((m.dst.clone(), e));
                }
            }
        }
        if report.blocked.is_empty() {
            self.write(vec![Ev::Undone { id }])
                .map_err(|e| e.to_string())?;
        }
        if report.restored.is_empty() {
            return Err(problems.join("; "));
        }
        Ok(report)
    }

    /// Newest batch to undo; a blocked batch is skipped once.
    pub fn next_undo(&mut self) -> Option<BatchId> {
        let next = self
            .batches
            .iter()
            .rev()
            .find(|b| {
                b.state == BatchState::Done && !b.moves.is_empty() && !self.tried.contains(&b.id)
            })
            .map(|b| b.id);
        if next.is_none() {
            self.tried.clear();
        }
        next
    }

    pub fn undo_tried(&mut self, id: BatchId, result: &Result<UndoReport, String>) {
        if !matches!(result, Ok(r) if r.blocked.is_empty()) {
            self.tried.insert(id);
        }
    }

    pub fn undo_last(&mut self) -> Result<UndoReport, String> {
        let id = self.next_undo().ok_or("nothing to undo")?;
        let result = self.undo(id);
        self.undo_tried(id, &result);
        result
    }

    /// True for a file Undo restored, until it is renamed or modified.
    pub fn is_left_alone(&self, p: &Path) -> bool {
        self.left_alone
            .get(&norm_path(p))
            .is_some_and(|(_, len, mtime)| stamp(p) == Some((*len, *mtime)))
    }
}

fn restore(m: &MoveRec) -> Result<bool, String> {
    let (src, dst) = (&m.src, &m.dst);
    let meta = match std::fs::symlink_metadata(dst) {
        Ok(meta) => meta,
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && dst.ancestors().last().is_some_and(Path::exists) =>
        {
            return Ok(false)
        }
        Err(e) => return Err(format!("cannot inspect '{}': {e}", dst.display())),
    };
    if !meta.is_file() || is_reparse_point(dst) {
        return Err(format!(
            "refusing undo on non-regular or symlink file '{}'",
            dst.display()
        ));
    }
    let dir = src.parent().ok_or("bad src path")?;
    if !dir.exists() {
        return Err(format!(
            "original folder '{}' no longer exists (file left at '{}')",
            dir.display(),
            dst.display()
        ));
    }
    if is_reparse_point(dir) {
        return Err(format!(
            "refusing undo into symlink/junction directory '{}'",
            dir.display()
        ));
    }
    if !is_unlocked(dst) {
        return Err(format!("file is currently in use: '{}'", dst.display()));
    }
    match rename_no_replace(dst, src) {
        Ok(true) => Ok(true),
        Ok(false) => Err(format!(
            "cannot restore: '{}' already exists (file left at '{}')",
            src.display(),
            dst.display()
        )),
        Err(e) => Err(e.to_string()),
    }
}
