//! Routing decisions and the move pipeline. Free of UI and watcher code so
//! it can be exercised directly against temporary test directories.

use crate::config::{norm_ext, AppPaths, Config, Folder, Mode};
use crate::journal::{BatchId, BatchKind, Journal, UndoReport};
use crate::mover;
use crate::route::{date_bucket, has_word};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Extensions ignored even if removed from `rules.toml` or matched by a
/// competing route, custom rule, or Focus Profile.
pub const HARD_IGNORE_EXTS: &[&str] = &[
    "crdownload",
    "part",
    "tmp",
    "temp",
    "opdownload",
    "download",
    "partial",
    "filepart",
    "aria2",
    "bc!",
    "ut!",
    "!qb", // in-flight / partial downloads
    "lnk",
    "url", // Windows shortcuts
];

/// Browser, downloader, and Office temporary filename prefixes that are always ignored.
pub const HARD_IGNORE_PREFIXES: &[&str] = &[
    "unconfirmed ",
    "unconfirmed_",
    "~$",
    "~wrl",
    ".~",
    ".com.google.chrome.",
    ".org.chromium.",
];

pub const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
pub const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
pub const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x100;
pub const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// Returns a static reason if `path` matches a hard partial-download, browser-staging,
/// shortcut, temporary-attribute, or reparse-point shield. Checked before all user rules.
pub fn is_hard_ignored_path(path: &Path) -> Option<&'static str> {
    let raw_name = path.file_name()?.to_string_lossy();
    let trimmed = raw_name.trim_end_matches(['.', ' ']);
    let lname = trimmed.to_lowercase();
    if HARD_IGNORE_PREFIXES.iter().any(|p| lname.starts_with(p)) {
        return Some("hard-ignored prefix");
    }
    let ext = Path::new(trimmed)
        .extension()
        .map(|e| norm_ext(&e.to_string_lossy()))
        .unwrap_or_default();
    if HARD_IGNORE_EXTS.contains(&ext.as_str()) {
        return Some("hard-ignored extension");
    }
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        let attrs = meta.file_attributes();
        if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Some("reparse point");
        }
        if attrs & FILE_ATTRIBUTE_TEMPORARY != 0 {
            return Some("temporary attribute");
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Ignore(String),
    /// Move into this directory.
    MoveTo(PathBuf),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Moved {
        src: PathBuf,
        dst: PathBuf,
    },
    /// Preview Mode (`dry_run = true`): what would happen without touching disk.
    DryRun {
        src: PathBuf,
        dst: PathBuf,
    },
    Ignored(String),
    Locked,
    Paused,
    /// Grace-mode file not yet past its cooldown; eligible at this time.
    NotDue(SystemTime),
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pause {
    Off,
    Until(Instant),
    Forever,
}

pub struct Engine {
    pub cfg: Config,
    pub paths: AppPaths,
    active_profile: Option<String>,
    pause: Pause,
    pub journal: Journal,
}

pub fn ext_of(p: &Path) -> String {
    p.extension()
        .map(|e| norm_ext(&e.to_string_lossy()))
        .unwrap_or_default()
}

fn key(p: &Path) -> String {
    crate::config::norm_path(p)
}

fn with_date_bucket(base: PathBuf, path: &Path, folder: &Folder) -> PathBuf {
    match date_bucket(path, folder.date_subfolders) {
        Some(bucket) => base.join(bucket),
        None => base,
    }
}

impl Engine {
    pub fn new(cfg: Config, paths: AppPaths) -> std::io::Result<Engine> {
        let journal = Journal::open(&paths)?;
        Ok(Engine {
            cfg,
            paths,
            active_profile: None,
            pause: Pause::Off,
            journal,
        })
    }

    pub fn set_config(&mut self, cfg: Config) {
        if let Some(a) = &self.active_profile {
            if cfg.profile(a).is_none() {
                self.active_profile = None;
            }
        }
        self.cfg = cfg;
    }

    pub fn active_profile(&self) -> Option<&str> {
        self.active_profile.as_deref()
    }

    /// `None` clears the active Focus Profile. Unknown names are rejected.
    pub fn set_active_profile(&mut self, name: Option<&str>) -> Result<(), String> {
        match name {
            None => self.active_profile = None,
            Some(n) => {
                let p = self
                    .cfg
                    .profile(n)
                    .ok_or_else(|| format!("unknown profile '{n}'"))?;
                self.active_profile = Some(p.name.clone());
            }
        }
        Ok(())
    }

    pub fn set_pause(&mut self, p: Pause) {
        self.pause = p;
    }

    pub fn is_paused(&self) -> bool {
        match self.pause {
            Pause::Off => false,
            Pause::Forever => true,
            Pause::Until(t) => Instant::now() < t,
        }
    }

    pub fn pause_state(&self) -> Pause {
        self.pause
    }

    /// Which enabled configured folder (index) directly contains `path`. Non-recursive by design.
    pub fn folder_for(&self, path: &Path) -> Option<usize> {
        if self
            .cfg
            .is_protected_with_app_dir(path, Some(&self.paths.dir))
        {
            return None;
        }
        let parent = key(path.parent()?);
        self.cfg
            .folders
            .iter()
            .position(|f| f.enabled && key(&f.path) == parent)
    }

    /// Pure routing decision (no lock/grace/pause/dry-run checks, no side effects).
    pub fn classify(&self, folder_idx: usize, path: &Path) -> Decision {
        let ig = |s: &str| Decision::Ignore(s.to_string());
        let Some(folder) = self.cfg.folders.get(folder_idx) else {
            return ig("unknown folder");
        };
        if !folder.enabled {
            return ig("folder disabled");
        }
        let g = &self.cfg.general;

        // 1. Protected / Windows system / Butler state roots are never sources.
        if self
            .cfg
            .is_protected_with_app_dir(path, Some(&self.paths.dir))
        {
            return ig("protected root");
        }
        // 2. Only direct children of the watched folder.
        if path.parent().map(key) != Some(key(&folder.path)) {
            return ig("not a direct child");
        }
        // 3. Hard partial-download / browser-staging / shortcut shield BEFORE any user rule.
        if let Some(reason) = is_hard_ignored_path(path) {
            return ig(reason);
        }
        // 4. Directories / missing / special files.
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(_) => return ig("missing"),
        };
        let attrs = meta.file_attributes();
        if meta.is_dir() || !meta.is_file() {
            return ig("directory");
        }
        if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return ig("reparse point");
        }
        if attrs & FILE_ATTRIBUTE_TEMPORARY != 0 {
            return ig("temporary attribute");
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let lname = name.to_lowercase();
        if g.ignore_names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            return ig("ignored name");
        }
        if g.ignore_prefixes
            .iter()
            .any(|p| !p.is_empty() && lname.starts_with(&p.to_lowercase()))
        {
            return ig("ignored prefix");
        }
        if g.ignore_hidden && attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0 {
            return ig("hidden/system");
        }
        // 5. Configured extension shields & per-folder allowlist.
        let ext = ext_of(path);
        if g.ignore_extensions.contains(&ext) || folder.ignore_extensions.contains(&ext) {
            return ig("ignored extension");
        }
        if !folder.allowlist.is_empty() && !folder.allowlist.contains(&ext) {
            return ig("not in allowlist");
        }
        // 6. Custom rules (whole-word keywords + optional extension filter). First match wins.
        if folder.custom_rules {
            for r in &self.cfg.rules {
                let folder_ok = r.folders.is_empty()
                    || r.folders
                        .iter()
                        .any(|f| f.eq_ignore_ascii_case(&folder.name));
                if !folder_ok {
                    continue;
                }
                let ext_ok = r.extensions.is_empty() || r.extensions.contains(&ext);
                let kw_ok = r.keywords.is_empty() || r.keywords.iter().any(|k| has_word(&name, k));
                if ext_ok && kw_ok {
                    return Decision::MoveTo(r.dest.clone());
                }
            }
        }
        // 7. Active Focus Profile routing.
        if folder.focus_profile {
            if let Some(p) = self
                .active_profile
                .as_deref()
                .and_then(|n| self.cfg.profile(n))
            {
                for (sub, exts) in &p.routes {
                    if exts.contains(&ext) {
                        return Decision::MoveTo(with_date_bucket(p.root.join(sub), path, folder));
                    }
                }
            }
        }
        // 8. Transparent extension routes defined in `rules.toml`.
        for (dest, exts) in &folder.routes {
            if exts.contains(&ext) {
                return Decision::MoveTo(with_date_bucket(
                    folder.dest_root().join(dest),
                    path,
                    folder,
                ));
            }
        }
        ig("no route")
    }

    /// When a grace-mode file becomes eligible (`max(created, modified) + grace_hours`).
    pub fn due_at(folder: &Folder, path: &Path) -> Option<SystemTime> {
        let m = std::fs::metadata(path).ok()?;
        let t = m.modified().ok()?;
        let created = m.created().unwrap_or(t);
        Some(t.max(created) + Duration::from_secs_f64(folder.grace_hours * 3600.0))
    }

    /// Full pipeline for one file, undoable on its own. `force` skips the grace cooldown.
    pub fn process(&mut self, folder_idx: usize, path: &Path, force: bool) -> Outcome {
        self.in_batch(BatchKind::Single, |e, b| {
            e.process_in(b, folder_idx, path, force)
        })
    }

    /// Run `f` inside a batch so all moves it performs are undone together.
    pub fn in_batch<T>(&mut self, kind: BatchKind, f: impl FnOnce(&mut Engine, BatchId) -> T) -> T {
        if self.cfg.general.dry_run {
            return f(self, 0);
        }
        let b = self.journal.begin(kind);
        let out = f(self, b);
        let _ = self.journal.finish(b);
        out
    }

    /// Like [`Engine::process`], grouped under batch `b`.
    pub fn process_in(
        &mut self,
        b: BatchId,
        folder_idx: usize,
        path: &Path,
        force: bool,
    ) -> Outcome {
        if self.is_paused() {
            return Outcome::Paused;
        }
        if self.journal.is_left_alone(path) {
            return Outcome::Ignored("restored by undo".into());
        }
        let dest = match self.classify(folder_idx, path) {
            Decision::Ignore(r) => return Outcome::Ignored(r),
            Decision::MoveTo(d) => d,
        };
        let folder = &self.cfg.folders[folder_idx];
        if folder.mode == Mode::Grace && !force {
            if let Some(due) = Self::due_at(folder, path) {
                if SystemTime::now() < due {
                    return Outcome::NotDue(due);
                }
            }
        }
        // Never move a file into any watched folder (prevents loops) or into itself.
        if self
            .cfg
            .folders
            .iter()
            .any(|f| f.enabled && key(&f.path) == key(&dest))
            || key(&dest) == key(path.parent().unwrap_or(path))
        {
            return Outcome::Ignored("destination is a watched folder".into());
        }
        match mover::probe(path) {
            Err(e) if mover::is_in_use(&e) => return Outcome::Locked,
            Err(e) => return Outcome::Error(e.to_string()),
            Ok(()) => {}
        }
        // Re-check hard shields immediately before touching disk.
        if let Some(reason) = is_hard_ignored_path(path) {
            return Outcome::Ignored(reason.into());
        }
        if self
            .cfg
            .is_protected_with_app_dir(path, Some(&self.paths.dir))
        {
            return Outcome::Ignored("protected root".into());
        }
        if self.cfg.general.dry_run {
            let file_name = path.file_name().unwrap_or_default().to_string_lossy();
            let preview_dst = mover::preview_dest_path(&dest, &file_name);
            return Outcome::DryRun {
                src: path.to_path_buf(),
                dst: preview_dst,
            };
        }
        match self
            .journal
            .move_file(b, path, &dest, &self.cfg.general.protected_roots)
        {
            Ok(dst) => Outcome::Moved {
                src: path.to_path_buf(),
                dst,
            },
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Outcome::Locked,
            Err(e) => Outcome::Error(e.to_string()),
        }
    }

    /// Process every loose file in all enabled grace-mode folders, ignoring cooldown.
    pub fn sweep_grace_folders(&mut self) -> Vec<Outcome> {
        self.sweep_matching(|f| f.enabled && f.mode == Mode::Grace)
    }

    /// Process every loose file in the named enabled grace-mode folder, ignoring cooldown.
    pub fn sweep_grace_folder(&mut self, name: &str) -> Vec<Outcome> {
        self.sweep_matching(|f| {
            f.enabled && f.mode == Mode::Grace && f.name.eq_ignore_ascii_case(name)
        })
    }

    fn sweep_matching(&mut self, pred: impl Fn(&Folder) -> bool) -> Vec<Outcome> {
        self.in_batch(BatchKind::Sweep, |e, b| {
            let mut out = Vec::new();
            for i in 0..e.cfg.folders.len() {
                if !pred(&e.cfg.folders[i]) {
                    continue;
                }
                for p in list_files(&e.cfg.folders[i].path) {
                    out.push(e.process_in(b, i, &p, true));
                }
            }
            out
        })
    }

    /// Configured Downloads folder (enabled folder named `Downloads`, else first enabled `custom_rules` folder).
    pub fn downloads(&self) -> Option<&Path> {
        self.cfg
            .folders
            .iter()
            .find(|f| f.enabled && f.name.eq_ignore_ascii_case("Downloads"))
            .or_else(|| {
                self.cfg
                    .folders
                    .iter()
                    .find(|f| f.enabled && f.custom_rules)
            })
            .map(|f| f.path.as_path())
    }

    /// Move stranded web downloads (`ZoneId=3`, >1h old, non-executable) from temp into Downloads.
    /// In Preview Mode (`dry_run = true`), returns `Ok(0)` without moving any file.
    pub fn rescue_temp(&mut self) -> Result<usize, String> {
        if self.cfg.general.dry_run {
            return Ok(0);
        }
        let Some(dest) = self.downloads().map(Path::to_path_buf) else {
            return Ok(0);
        };
        let mut files = crate::rescue::find(&self.paths.temp, SystemTime::now());
        files.retain(|p| !self.journal.is_left_alone(p));
        if files.is_empty() {
            return Ok(0);
        }
        let protected = self.cfg.general.protected_roots.clone();
        Ok(self.in_batch(BatchKind::Rescue, |e, b| {
            files
                .iter()
                .filter(|p| e.journal.move_file(b, p, &dest, &protected).is_ok())
                .count()
        }))
    }

    pub fn undo_batch(&mut self, id: BatchId) -> Result<UndoReport, String> {
        self.journal.undo(id)
    }

    pub fn undo_last(&mut self) -> Result<UndoReport, String> {
        self.journal.undo_last()
    }
}

/// Direct child files of `dir` (non-recursive, directories skipped).
pub fn list_files(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default()
}
