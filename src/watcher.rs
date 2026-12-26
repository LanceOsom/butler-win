//! Background worker: owns the [`Engine`], native filesystem watchers
//! (`ReadDirectoryChangesW` via `notify`), debounce + stability + grace timers,
//! and handles tray commands. Blocks on a channel; the only idle wake-up is a
//! once-a-minute drive-letter check that never touches a disk.

use crate::config::{norm_path, AppPaths, Config};
use crate::engine::{is_hard_ignored_path, list_files, Engine, Outcome, Pause};
use crate::journal::{Batch, BatchId, UndoReport};
use crate::mover::drive_present;
use crate::preview;
use notify::event::{EventKind, ModifyKind};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime};

#[derive(Debug, Clone)]
pub enum Cmd {
    SweepDesktop,
    SweepFolder(String),
    Undo,
    UndoBatch(BatchId),
    RescueTemp,
    Preview,
    SetProfile(Option<String>),
    SetDryRun(bool),
    Pause(Option<Duration>), // None = until restart
    Resume,
    Reload,
    Quit,
}

pub enum Msg {
    /// The watched folder and the filesystem event reported for it.
    Fs(PathBuf, notify::Result<notify::Event>),
    Cmd(Cmd),
}

#[derive(Debug, Clone)]
pub enum Status {
    /// Short human-readable status line (tooltip / log).
    Info(String),
    /// Config (re)loaded: profile names, active profile, dry-run flag, and enabled folders.
    Config {
        profiles: Vec<String>,
        active: Option<String>,
        dry_run: bool,
        enabled_folders: Vec<String>,
    },
    Paused(bool),
    /// Names of enabled folders that cannot be watched right now.
    Watching {
        missing: Vec<String>,
    },
    /// Most recent undoable batches, newest first.
    Recent(Vec<Batch>),
    /// Open a generated report file in the default viewer.
    OpenFile(PathBuf),
    /// Files left in place (or previewed in dry-run mode), and why. Oldest first.
    NotSorted(Vec<(PathBuf, String)>),
}

pub type StatusFn = Box<dyn Fn(Status) + Send>;

const MAX_SLEEP: Duration = Duration::from_secs(3600);
const RELOAD_DEBOUNCE: Duration = Duration::from_millis(400);
const MAX_LOCK_BACKOFF: Duration = Duration::from_secs(300);
const RECENT_MOVES: usize = 10;
const MAX_NOT_SORTED: usize = 20;
const DRIVE_CHECK: Duration = Duration::from_secs(60);

/// Wait before retrying a locked or failing file: doubles up to 5 min, then hourly
/// so a permanently stuck file never keeps a drive awake.
pub fn file_backoff(base: Duration, retries: u32) -> Duration {
    if retries > 20 {
        return MAX_SLEEP;
    }
    base.saturating_mul(1 << retries).min(MAX_LOCK_BACKOFF)
}

/// Wait before retrying a missing watched folder: 5 s, doubling up to 5 min.
pub fn retry_delay(attempt: u32) -> Duration {
    Duration::from_secs((5u64 << attempt.min(6)).min(300))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileSnapshot {
    len: u64,
    modified: Option<SystemTime>,
}

impl FileSnapshot {
    fn capture(path: &Path) -> Option<Self> {
        let m = std::fs::symlink_metadata(path).ok()?;
        Some(FileSnapshot {
            len: m.len(),
            modified: m.modified().ok(),
        })
    }
}

struct PendingEntry {
    path: PathBuf,
    due: Instant,
    snapshot: Option<FileSnapshot>,
    lock_retries: u32,
    catch_up: bool,
}

struct Watched {
    name: String,
    path: PathBuf,
    watcher: Option<RecommendedWatcher>,
    retry_at: Instant,
    attempt: u32,
}

pub struct Worker {
    engine: Engine,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    status: StatusFn,
    folders: Vec<Watched>,
    rules_watcher: Option<RecommendedWatcher>,
    drive_check_at: Instant,
    pending: HashMap<String, PendingEntry>,
    grace: HashMap<String, (PathBuf, SystemTime)>,
    /// Files that arrived while paused; re-queued on resume.
    held: HashMap<String, PathBuf>,
    rescue_at: Option<Instant>,
    not_sorted: Vec<(PathBuf, String)>,
    lists_changed: bool,
    reload_at: Option<Instant>,
}

pub fn log_line(paths: &AppPaths, msg: &str) {
    use std::io::Write;
    let _ = std::fs::create_dir_all(&paths.dir);
    if std::fs::metadata(&paths.log)
        .map(|m| m.len() > 1_000_000)
        .unwrap_or(false)
    {
        if let Ok(s) = std::fs::read_to_string(&paths.log) {
            let cut = s.len() / 2;
            let cut = s[cut..].find('\n').map(|i| cut + i + 1).unwrap_or(cut);
            let _ = std::fs::write(&paths.log, &s[cut..]);
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&paths.log)
    {
        let _ = writeln!(
            f,
            "{} {}",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
            msg
        );
    }
}

impl Worker {
    pub fn new(cfg: Config, paths: AppPaths, status: StatusFn) -> std::io::Result<Worker> {
        let (tx, rx) = channel();
        let engine = Engine::new(cfg, paths)?;
        Ok(Worker {
            engine,
            tx,
            rx,
            status,
            folders: Vec::new(),
            rules_watcher: None,
            drive_check_at: Instant::now() + DRIVE_CHECK,
            pending: HashMap::new(),
            grace: HashMap::new(),
            held: HashMap::new(),
            rescue_at: None,
            not_sorted: Vec::new(),
            lists_changed: true,
            reload_at: None,
        })
    }

    pub fn sender(&self) -> Sender<Msg> {
        self.tx.clone()
    }

    fn log(&self, msg: &str) {
        log_line(&self.engine.paths, msg);
    }

    fn info(&self, msg: String) {
        self.log(&msg);
        (self.status)(Status::Info(msg));
    }

    fn announce_config(&self) {
        (self.status)(Status::Config {
            profiles: self
                .engine
                .cfg
                .profiles
                .iter()
                .map(|p| p.name.clone())
                .collect(),
            active: self.engine.active_profile().map(str::to_string),
            dry_run: self.engine.cfg.general.dry_run,
            enabled_folders: self
                .engine
                .cfg
                .folders
                .iter()
                .filter(|f| f.enabled)
                .map(|f| f.name.clone())
                .collect(),
        });
    }

    fn watch(&self, path: &Path) -> notify::Result<RecommendedWatcher> {
        let tx = self.tx.clone();
        let folder = path.to_path_buf();
        let mut w = notify::recommended_watcher(move |ev| {
            let _ = tx.send(Msg::Fs(folder.clone(), ev));
        })?;
        w.watch(path, RecursiveMode::NonRecursive)?;
        Ok(w)
    }

    fn start_watchers(&mut self) {
        let now = Instant::now();
        self.grace.clear();
        self.folders = self
            .engine
            .cfg
            .folders
            .iter()
            .filter(|f| {
                f.enabled
                    && !self
                        .engine
                        .cfg
                        .is_protected_with_app_dir(&f.path, Some(&self.engine.paths.dir))
            })
            .map(|f| Watched {
                name: f.name.clone(),
                path: f.path.clone(),
                watcher: None,
                retry_at: now,
                attempt: 0,
            })
            .collect();
        self.rules_watcher = match self.watch(&self.engine.paths.dir) {
            Ok(w) => Some(w),
            Err(e) => {
                self.log(&format!("cannot watch rules.toml for changes: {e}"));
                None
            }
        };
        self.connect_folders(now);
        self.announce_watching();
    }

    fn connect_folders(&mut self, now: Instant) {
        let mut changed = false;
        for i in 0..self.folders.len() {
            let f = &self.folders[i];
            if f.watcher.is_some() || f.retry_at > now {
                continue;
            }
            let (path, attempt) = (f.path.clone(), f.attempt);
            match self.watch(&path) {
                Ok(w) => {
                    self.folders[i].watcher = Some(w);
                    self.folders[i].attempt = 0;
                    if attempt > 0 {
                        self.log(&format!("watching {} again", path.display()));
                        changed = true;
                    }
                    self.catch_up(&path);
                }
                Err(e) => {
                    if attempt == 0 {
                        self.log(&format!(
                            "cannot watch {} yet, will keep trying: {e}",
                            path.display()
                        ));
                    }
                    self.folders[i].attempt = attempt.saturating_add(1);
                    self.folders[i].retry_at = now + retry_delay(attempt);
                }
            }
        }
        if changed {
            self.announce_watching();
            self.rescue_at = self.rescue_at.map(|_| Instant::now());
        }
    }

    fn announce_watching(&self) {
        let missing = self
            .folders
            .iter()
            .filter(|f| f.watcher.is_none())
            .map(|f| f.name.clone())
            .collect();
        (self.status)(Status::Watching { missing });
    }

    fn lose(&mut self, path: &Path, why: &str) {
        let k = norm_path(path);
        let Some(f) = self
            .folders
            .iter_mut()
            .find(|f| norm_path(&f.path) == k && f.watcher.is_some())
        else {
            return;
        };
        f.watcher = None;
        f.attempt = 1;
        f.retry_at = Instant::now() + retry_delay(0);
        self.log(&format!("lost {}, will keep trying: {why}", path.display()));
        self.announce_watching();
    }

    fn requeue(&mut self, files: HashMap<String, PathBuf>, catch_up: bool) {
        let due = Instant::now();
        for (k, path) in files {
            self.pending.entry(k).or_insert_with(|| PendingEntry {
                snapshot: FileSnapshot::capture(&path),
                path,
                due,
                lock_retries: 0,
                catch_up,
            });
        }
    }

    fn check_drives(&mut self, now: Instant) {
        if self.drive_check_at > now {
            return;
        }
        self.drive_check_at = now + DRIVE_CHECK;
        let gone: Vec<PathBuf> = self
            .folders
            .iter()
            .filter(|f| f.watcher.is_some() && !drive_present(&f.path))
            .map(|f| f.path.clone())
            .collect();
        for p in gone {
            self.lose(&p, "drive is gone");
        }
    }

    fn catch_up(&mut self, folder: &Path) {
        let due = Instant::now() + Duration::from_millis(self.engine.cfg.general.debounce_ms);
        for p in list_files(folder) {
            if is_hard_ignored_path(&p).is_some() {
                continue;
            }
            self.pending
                .entry(norm_path(&p))
                .or_insert_with(|| PendingEntry {
                    snapshot: FileSnapshot::capture(&p),
                    path: p,
                    due,
                    lock_retries: 0,
                    catch_up: true,
                });
        }
    }

    fn reload(&mut self) {
        match Config::load_existing(&self.engine.paths) {
            Ok(cfg) => {
                self.engine.set_config(cfg);
                self.pending
                    .retain(|_, e| self.engine.folder_for(&e.path).is_some());
                self.not_sorted.clear();
                self.lists_changed = true;
                self.start_watchers();
                self.announce_config();
                let mode = if self.engine.cfg.general.dry_run {
                    "Preview Mode"
                } else {
                    "Live Sorting"
                };
                self.info(format!("Config reloaded ({mode})"));
            }
            Err(e) => self.info(format!("rules.toml error — keeping previous config: {e}")),
        }
    }

    fn on_fs(&mut self, folder: &Path, ev: notify::Event) {
        if ev.need_rescan() {
            self.catch_up(folder);
            return;
        }
        if matches!(ev.kind, EventKind::Remove(_))
            && ev.paths.iter().any(|p| norm_path(p) == norm_path(folder))
        {
            self.lose(folder, "folder is gone");
            return;
        }
        let schedule = matches!(
            ev.kind,
            EventKind::Create(_)
                | EventKind::Modify(ModifyKind::Name(_))
                | EventKind::Modify(ModifyKind::Data(_))
                | EventKind::Modify(ModifyKind::Any)
                | EventKind::Any
        );
        let rules_key = norm_path(&self.engine.paths.rules);
        let debounce = Duration::from_millis(self.engine.cfg.general.debounce_ms);
        let now = Instant::now();
        for p in ev.paths {
            let k = norm_path(&p);
            if k == rules_key {
                self.reload_at = Some(now + RELOAD_DEBOUNCE);
                continue;
            }
            if self
                .engine
                .cfg
                .is_protected_with_app_dir(&p, Some(&self.engine.paths.dir))
                || self.engine.folder_for(&p).is_none()
            {
                continue;
            }
            if matches!(ev.kind, EventKind::Remove(_)) || !p.exists() {
                self.pending.remove(&k);
                self.grace.remove(&k);
                let before = self.not_sorted.len();
                self.not_sorted.retain(|(q, _)| norm_path(q) != k);
                self.lists_changed |= self.not_sorted.len() != before;
                continue;
            }
            if is_hard_ignored_path(&p).is_some() {
                self.pending.remove(&k);
                self.grace.remove(&k);
                continue;
            }
            if schedule {
                let snapshot = FileSnapshot::capture(&p);
                self.grace.remove(&k);
                self.pending.insert(
                    k,
                    PendingEntry {
                        path: p,
                        due: now + debounce,
                        snapshot,
                        lock_retries: 0,
                        catch_up: false,
                    },
                );
            }
        }
    }

    fn note(&mut self, path: &Path, outcome: &Outcome) {
        let reason = match outcome {
            Outcome::DryRun { dst, .. } => {
                let folder = dst
                    .parent()
                    .and_then(Path::file_name)
                    .unwrap_or_default()
                    .to_string_lossy();
                Some(format!("preview: would move to {folder}"))
            }
            Outcome::Ignored(why) if why == "no route" => Some("no rule for this type".to_string()),
            Outcome::Error(why) => Some(why.clone()),
            Outcome::Locked => Some("in use by another app".to_string()),
            _ => None,
        };
        let had = self.not_sorted.iter().position(|(p, _)| p == path);
        if had.map(|i| &self.not_sorted[i].1) == reason.as_ref() {
            return;
        }
        if let Some(i) = had {
            self.not_sorted.remove(i);
        }
        if let Some(why) = reason {
            if self.not_sorted.len() == MAX_NOT_SORTED {
                self.not_sorted.remove(0);
            }
            self.not_sorted.push((path.to_path_buf(), why));
        }
        self.lists_changed = true;
    }

    fn announce_lists(&mut self) {
        if std::mem::take(&mut self.lists_changed) {
            (self.status)(Status::Recent(self.engine.journal.recent(RECENT_MOVES)));
            (self.status)(Status::NotSorted(self.not_sorted.clone()));
        }
    }

    fn on_undo(&mut self, result: Result<UndoReport, String>) {
        self.lists_changed = true;
        let report = match result {
            Ok(r) => r,
            Err(e) => return self.info(format!("Undo: {e}")),
        };
        for p in &report.restored {
            let k = norm_path(p);
            self.pending.remove(&k);
            self.grace.remove(&k);
            self.log(&format!("undo: restored {}", p.display()));
        }
        for (p, why) in &report.blocked {
            self.log(&format!("undo: could not restore {}: {why}", p.display()));
        }
        let left = match report.blocked.len() {
            0 => String::new(),
            n => format!(", {n} could not be restored"),
        };
        self.info(match report.restored.as_slice() {
            [one] => format!("Undo: restored {}{left}", one.display()),
            many => format!("Undo: restored {} files{left}", many.len()),
        });
    }

    fn handle(&mut self, k: &str, path: &Path, lock_retries: u32, outcome: Outcome) {
        self.note(path, &outcome);
        match outcome {
            Outcome::Moved { src, dst } => {
                self.grace.remove(k);
                self.lists_changed = true;
                self.info(format!(
                    "Moved {} -> {}",
                    src.file_name().unwrap_or_default().to_string_lossy(),
                    dst.parent()
                        .map(|d| d.display().to_string())
                        .unwrap_or_default()
                ));
            }
            Outcome::DryRun { src, dst } => {
                self.grace.remove(k);
                self.info(format!(
                    "Preview: would move {} -> {}",
                    src.file_name().unwrap_or_default().to_string_lossy(),
                    dst.parent()
                        .map(|d| d.display().to_string())
                        .unwrap_or_default()
                ));
            }
            Outcome::NotDue(t) => {
                self.grace.insert(k.to_string(), (path.to_path_buf(), t));
            }
            Outcome::Locked => {
                if lock_retries == 0 {
                    self.log(&format!("waiting (locked): {}", path.display()));
                }
                self.retry(k, path, lock_retries);
            }
            Outcome::Error(e) => {
                if lock_retries == 0 {
                    self.info(format!(
                        "Error moving {}, will keep trying: {e}",
                        path.display()
                    ));
                }
                self.retry(k, path, lock_retries);
            }
            Outcome::Paused => {
                self.grace.remove(k);
                self.held.insert(k.to_string(), path.to_path_buf());
            }
            Outcome::Ignored(_) => {
                self.grace.remove(k);
            }
        }
    }

    fn retry(&mut self, k: &str, path: &Path, retries: u32) {
        self.grace.remove(k);
        let base = Duration::from_millis(self.engine.cfg.general.debounce_ms.max(100));
        self.pending.insert(
            k.to_string(),
            PendingEntry {
                snapshot: FileSnapshot::capture(path),
                path: path.to_path_buf(),
                due: Instant::now() + file_backoff(base, retries),
                lock_retries: retries.saturating_add(1),
                catch_up: false,
            },
        );
    }

    fn downloads_ready(&self) -> bool {
        let Some(k) = self.engine.downloads().map(norm_path) else {
            return false;
        };
        !self.engine.is_paused()
            && self
                .folders
                .iter()
                .any(|f| f.watcher.is_some() && norm_path(&f.path) == k)
    }

    fn rescue(&mut self, now: Instant) {
        if self.rescue_at.is_none_or(|t| t > now) || !self.downloads_ready() {
            return;
        }
        self.rescue_at = None;
        if self.engine.cfg.general.dry_run {
            let count = crate::rescue::find(&self.engine.paths.temp, SystemTime::now())
                .into_iter()
                .filter(|p| !self.engine.journal.is_left_alone(p))
                .count();
            self.info(format!(
                "Preview Mode: {count} download(s) in temp would be rescued (none moved)"
            ));
            return;
        }
        match self.engine.rescue_temp() {
            Ok(0) => {}
            Ok(n) => {
                self.lists_changed = true;
                self.info(format!("Rescued {n} download(s) from temp"));
            }
            Err(why) => {
                self.rescue_at = Some(now + MAX_SLEEP);
                self.info(format!("Downloads in temp are waiting: {why}"));
            }
        }
    }

    fn write_preview(&mut self) {
        let report = preview::build_report(&self.engine, SystemTime::now());
        let text = preview::format_report(&report);
        let path = self.engine.paths.preview.clone();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match std::fs::write(&path, text.replace('\n', "\r\n")) {
            Ok(()) => (self.status)(Status::OpenFile(path)),
            Err(e) => self.info(format!("Preview could not be written: {e}")),
        }
    }

    fn run_due(&mut self) {
        let now = Instant::now();
        let debounce = Duration::from_millis(self.engine.cfg.general.debounce_ms);
        let due_keys: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, e)| e.due <= now)
            .map(|(k, _)| k.clone())
            .collect();
        let mut backlog = Vec::new();
        for k in due_keys {
            let Some(entry) = self.pending.remove(&k) else {
                continue;
            };
            if !entry.path.exists()
                || is_hard_ignored_path(&entry.path).is_some()
                || self
                    .engine
                    .cfg
                    .is_protected_with_app_dir(&entry.path, Some(&self.engine.paths.dir))
            {
                self.grace.remove(&k);
                continue;
            }
            let fresh = FileSnapshot::capture(&entry.path);
            if entry.snapshot != fresh {
                self.pending.insert(
                    k,
                    PendingEntry {
                        path: entry.path,
                        due: now + debounce,
                        snapshot: fresh,
                        lock_retries: entry.lock_retries,
                        catch_up: entry.catch_up,
                    },
                );
                continue;
            }
            if let Some(i) = self.engine.folder_for(&entry.path) {
                if entry.catch_up {
                    backlog.push((k, i, entry));
                    continue;
                }
                let o = self
                    .engine
                    .in_batch(crate::journal::BatchKind::Single, |e, b| {
                        e.process_in(b, i, &entry.path, false)
                    });
                self.handle(&k, &entry.path, entry.lock_retries, o);
            }
        }
        if !backlog.is_empty() {
            let done: Vec<_> = self
                .engine
                .in_batch(crate::journal::BatchKind::CatchUp, |e, b| {
                    backlog
                        .into_iter()
                        .map(|(k, i, entry)| (k, e.process_in(b, i, &entry.path, false), entry))
                        .collect()
                });
            for (k, o, entry) in done {
                self.handle(&k, &entry.path, entry.lock_retries, o);
            }
        }

        let snow = SystemTime::now();
        let due_grace: Vec<(String, PathBuf)> = self
            .grace
            .iter()
            .filter(|(_, (_, t))| *t <= snow)
            .map(|(k, (p, _))| (k.clone(), p.clone()))
            .collect();
        for (k, p) in due_grace {
            if !p.exists()
                || is_hard_ignored_path(&p).is_some()
                || self
                    .engine
                    .cfg
                    .is_protected_with_app_dir(&p, Some(&self.engine.paths.dir))
            {
                self.grace.remove(&k);
                continue;
            }
            match self.engine.folder_for(&p) {
                Some(i) => {
                    let o = self
                        .engine
                        .in_batch(crate::journal::BatchKind::Single, |e, b| {
                            e.process_in(b, i, &p, false)
                        });
                    self.handle(&k, &p, 0, o);
                }
                None => {
                    self.grace.remove(&k);
                }
            }
        }
        self.check_drives(now);
        self.connect_folders(now);
        self.rescue(now);
        if self.reload_at.is_some_and(|t| t <= now) {
            self.reload_at = None;
            self.reload();
        }
        if let Pause::Until(t) = self.engine.pause_state() {
            if t <= now {
                self.resume();
            }
        }
    }

    fn resume(&mut self) {
        self.engine.set_pause(Pause::Off);
        let files = std::mem::take(&mut self.held);
        self.requeue(files, false);
        (self.status)(Status::Paused(false));
        self.info("Sorting resumed".into());
    }

    fn next_timeout(&self) -> Option<Duration> {
        let now = Instant::now();
        let mut best: Option<Duration> = None;
        let mut take = |d: Duration| best = Some(best.map_or(d, |b: Duration| b.min(d)));
        for e in self.pending.values() {
            take(e.due.saturating_duration_since(now));
        }
        for f in &self.folders {
            match &f.watcher {
                None => take(f.retry_at.saturating_duration_since(now)),
                Some(_) => take(self.drive_check_at.saturating_duration_since(now)),
            }
        }
        if let Some(t) = self.rescue_at.filter(|_| self.downloads_ready()) {
            take(t.saturating_duration_since(now));
        }
        if let Some(t) = self.reload_at {
            take(t.saturating_duration_since(now));
        }
        if let Pause::Until(t) = self.engine.pause_state() {
            take(t.saturating_duration_since(now));
        }
        let snow = SystemTime::now();
        for (_, t) in self.grace.values() {
            take(
                t.duration_since(snow)
                    .unwrap_or(Duration::ZERO)
                    .min(MAX_SLEEP),
            );
        }
        best
    }

    fn sweep_named(&mut self, name: &str) {
        let outs = self.engine.sweep_grace_folder(name);
        let moved = outs
            .iter()
            .filter(|o| matches!(o, Outcome::Moved { .. }))
            .count();
        let previewed = outs
            .iter()
            .filter(|o| matches!(o, Outcome::DryRun { .. }))
            .count();
        let locked = outs.iter().filter(|o| matches!(o, Outcome::Locked)).count();
        for o in &outs {
            match o {
                Outcome::Moved { src, dst } => {
                    self.lists_changed = true;
                    let k = norm_path(src);
                    self.pending.remove(&k);
                    self.grace.remove(&k);
                    self.log(&format!("sweep: {} -> {}", src.display(), dst.display()));
                }
                Outcome::DryRun { src, dst } => {
                    self.note(src, o);
                    self.log(&format!(
                        "sweep preview: {} -> {}",
                        src.display(),
                        dst.display()
                    ));
                }
                _ => {}
            }
        }
        if outs.iter().any(|o| matches!(o, Outcome::Paused)) {
            self.info("Sorting is paused — sweep skipped".into());
        } else if self.engine.cfg.general.dry_run {
            self.info(format!(
                "{name} preview sweep: {previewed} would move, {locked} locked"
            ));
        } else {
            self.info(format!("{name} sweep: {moved} moved, {locked} locked"));
        }
    }

    fn on_cmd(&mut self, cmd: Cmd) -> bool {
        match cmd {
            Cmd::SweepDesktop => self.sweep_named("Desktop"),
            Cmd::SweepFolder(name) => self.sweep_named(&name),
            Cmd::Undo => {
                let r = self.engine.undo_last();
                self.on_undo(r);
            }
            Cmd::UndoBatch(id) => {
                let r = self.engine.undo_batch(id);
                self.on_undo(r);
            }
            Cmd::Preview => self.write_preview(),
            Cmd::RescueTemp => self.rescue_at = Some(Instant::now()),
            Cmd::SetProfile(name) => match self.engine.set_active_profile(name.as_deref()) {
                Ok(()) => {
                    self.announce_config();
                    self.info(format!(
                        "Focus Profile: {}",
                        name.as_deref().unwrap_or("None")
                    ));
                }
                Err(e) => {
                    self.announce_config();
                    self.info(e);
                }
            },
            Cmd::SetDryRun(dry_run) => match Config::write_dry_run(&self.engine.paths, dry_run) {
                Ok(()) => {
                    self.reload_at = None;
                    self.reload();
                }
                Err(e) => self.info(format!("Could not update dry_run: {e}")),
            },
            Cmd::Pause(d) => {
                self.engine
                    .set_pause(d.map_or(Pause::Forever, |d| Pause::Until(Instant::now() + d)));
                (self.status)(Status::Paused(true));
                self.info(match d {
                    Some(d) => format!("Paused for {} min", d.as_secs() / 60),
                    None => "Paused until restart".into(),
                });
            }
            Cmd::Resume => self.resume(),
            Cmd::Reload => self.reload(),
            Cmd::Quit => return false,
        }
        true
    }

    /// Blocking event loop. Exits on `Cmd::Quit` or when all senders drop.
    pub fn run(mut self) {
        self.start_watchers();
        self.announce_config();
        let start_msg = if self.engine.cfg.general.dry_run {
            "Preview Mode — no files will move until enabled".to_string()
        } else {
            let enabled: Vec<&str> = self
                .engine
                .cfg
                .folders
                .iter()
                .filter(|f| f.enabled)
                .map(|f| f.name.as_str())
                .collect();
            let list = if enabled.is_empty() {
                "none".to_string()
            } else {
                enabled.join(", ")
            };
            format!("Live Sorting — watching {list}")
        };
        self.info(start_msg);
        self.rescue_at = self.engine.cfg.general.rescue_temp.then(Instant::now);
        self.announce_lists();
        loop {
            let msg = match self.next_timeout() {
                Some(d) => match self.rx.recv_timeout(d) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
                None => match self.rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => break,
                },
            };
            match msg {
                Some(Msg::Fs(folder, Ok(ev))) => self.on_fs(&folder, ev),
                Some(Msg::Fs(folder, Err(e))) => self.lose(&folder, &e.to_string()),
                Some(Msg::Cmd(c)) => {
                    if !self.on_cmd(c) {
                        break;
                    }
                }
                None => {}
            }
            self.run_due();
            self.announce_lists();
        }
        self.folders.clear();
        self.rules_watcher = None;
        self.log("Butler stopped");
    }
}
