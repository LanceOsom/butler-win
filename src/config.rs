//! `rules.toml` schema, starter presets, path-token expansion, validation,
//! and safe opt-in configuration helpers.

use crate::identity::{LEGACY_STATE_DIR_NAME, STATE_DIR_NAME, STATE_HOME_ENV};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

/// Known user directories used for expanding portable path tokens in `rules.toml`.
#[derive(Debug, Clone)]
pub struct KnownFolders {
    pub home: PathBuf,
    pub downloads: PathBuf,
    pub desktop: PathBuf,
    pub documents: PathBuf,
}

impl KnownFolders {
    pub fn current() -> KnownFolders {
        let home = dirs::home_dir()
            .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
            .unwrap_or_else(std::env::temp_dir);
        let downloads = dirs::download_dir().unwrap_or_else(|| home.join("Downloads"));
        let desktop = dirs::desktop_dir().unwrap_or_else(|| home.join("Desktop"));
        let documents = dirs::document_dir().unwrap_or_else(|| home.join("Documents"));
        KnownFolders {
            home,
            downloads,
            desktop,
            documents,
        }
    }

    pub fn from_paths(
        home: &Path,
        downloads: &Path,
        desktop: &Path,
        documents: &Path,
    ) -> KnownFolders {
        KnownFolders {
            home: home.to_path_buf(),
            downloads: downloads.to_path_buf(),
            desktop: desktop.to_path_buf(),
            documents: documents.to_path_buf(),
        }
    }
}

/// Locations of Butler's own state files.
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub dir: PathBuf,
    pub rules: PathBuf,
    /// Optional legacy log imported into `journal` once.
    pub undo: PathBuf,
    pub journal: PathBuf,
    pub preview: PathBuf,
    /// Temp directory scanned only when `rescue_temp = true` or triggered manually.
    pub temp: PathBuf,
    pub log: PathBuf,
    /// True when running under `BUTLER_WIN_HOME` or an explicit test directory.
    pub is_sandboxed: bool,
}

impl AppPaths {
    /// New public state location; never inherits the older installation's state override.
    pub fn resolve() -> Result<AppPaths, String> {
        let config_root =
            dirs::config_dir().ok_or("Windows configuration directory unavailable")?;
        let sandbox_dir = std::env::var_os(STATE_HOME_ENV)
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .map(PathBuf::from);
        Self::resolve_in_root(&config_root, sandbox_dir.as_deref())
    }

    /// Path-selection entry point used with synthetic roots in tests.
    pub fn resolve_in_root(
        config_root: &Path,
        sandbox_dir: Option<&Path>,
    ) -> Result<AppPaths, String> {
        let legacy_dir = config_root.join(LEGACY_STATE_DIR_NAME);
        let public_dir = config_root.join(STATE_DIR_NAME);
        if let Some(dir) = sandbox_dir {
            let dir = std::path::absolute(dir).map_err(|e| format!("invalid sandbox path: {e}"))?;
            if dir.file_name().is_none()
                || path_overlaps_root(&dir, &legacy_dir)
                || path_overlaps_root(&dir, &public_dir)
            {
                return Err(
                    "sandbox must be separate from both installation state directories".into(),
                );
            }
            let paths = AppPaths::in_dir(dir);
            if path_overlaps_root(&paths.sandbox_folder_root(), &legacy_dir)
                || path_overlaps_root(&paths.sandbox_folder_root(), &public_dir)
            {
                return Err(
                    "sandbox fixture folders must be separate from installation state".into(),
                );
            }
            return Ok(paths);
        }
        if path_overlaps_root(&public_dir, &legacy_dir) {
            return Err(
                "public state directory overlaps legacy installation; refusing to start".into(),
            );
        }
        Ok(AppPaths {
            temp: std::env::temp_dir(),
            is_sandboxed: false,
            ..AppPaths::in_dir(public_dir)
        })
    }

    /// In a sandbox, portable tokens target a sibling fixture directory, never
    /// the real Windows known folders. It is not created automatically.
    pub fn sandbox_folder_root(&self) -> PathBuf {
        let mut name = self.dir.file_name().unwrap_or_default().to_os_string();
        name.push(".fixtures");
        self.dir.with_file_name(name)
    }

    pub fn known_folders(&self) -> KnownFolders {
        if !self.is_sandboxed {
            return KnownFolders::current();
        }
        let home = self.sandbox_folder_root();
        KnownFolders::from_paths(
            &home,
            &home.join("Downloads"),
            &home.join("Desktop"),
            &home.join("Documents"),
        )
    }

    pub fn in_dir(dir: impl Into<PathBuf>) -> AppPaths {
        let dir = dir.into();
        AppPaths {
            rules: dir.join("rules.toml"),
            undo: dir.join("undo.jsonl"),
            journal: dir.join("journal.jsonl"),
            preview: dir.join("sorting-preview.txt"),
            temp: dir.join("Temp"),
            log: dir.join("butler.log"),
            dir,
            is_sandboxed: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Sort right after the debounce and stability window.
    Instant,
    /// Sort only once a file is older than `grace_hours` (or on manual sweep).
    Grace,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DateSubfolders {
    #[default]
    None,
    Year,
    YearMonth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Minimal,
    Standard,
    Organized,
}

impl Preset {
    pub fn parse(s: &str) -> Option<Preset> {
        match s.trim().to_ascii_lowercase().as_str() {
            "minimal" => Some(Preset::Minimal),
            "standard" | "default" => Some(Preset::Standard),
            "organized" => Some(Preset::Organized),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct General {
    #[serde(default = "d_debounce")]
    pub debounce_ms: u64,
    /// Safe first-run default: `true` previews moves without moving any file.
    #[serde(default = "d_true")]
    pub dry_run: bool,
    /// Extensions (no dot, case-insensitive) that are never touched in any folder.
    #[serde(default = "d_ignore_ext")]
    pub ignore_extensions: Vec<String>,
    /// Exact file names (case-insensitive) that are never touched.
    #[serde(default = "d_ignore_names")]
    pub ignore_names: Vec<String>,
    /// File-name prefixes that are never touched (Office lock files, dotfiles).
    #[serde(default = "d_ignore_prefixes")]
    pub ignore_prefixes: Vec<String>,
    /// Skip files with the Hidden or System attribute.
    #[serde(default = "d_true")]
    pub ignore_hidden: bool,
    /// Opt-in: move finished web downloads (ZoneId=3, >1h old) out of temp into Downloads.
    #[serde(default)]
    pub rescue_temp: bool,
    /// Extra roots that are never watched or sourced (destination-only).
    #[serde(default)]
    pub protected_roots: Vec<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Folder {
    pub name: String,
    pub path: PathBuf,
    /// Opt-in toggle per watched folder.
    #[serde(default = "d_true")]
    pub enabled: bool,
    pub mode: Mode,
    #[serde(default)]
    pub grace_hours: f64,
    /// Butler never watches subfolders; kept explicit in the file for clarity.
    #[serde(default)]
    pub recursive: bool,
    #[serde(default = "d_true")]
    pub ignore_dirs: bool,
    /// Where route subfolders are created. Defaults to `path`.
    #[serde(default)]
    pub dest_root: Option<PathBuf>,
    /// If non-empty, ONLY these extensions may ever be moved out of this folder.
    #[serde(default)]
    pub allowlist: Vec<String>,
    /// Extra per-folder ignored extensions.
    #[serde(default)]
    pub ignore_extensions: Vec<String>,
    /// Apply `[[rules]]` matching to this folder.
    #[serde(default)]
    pub custom_rules: bool,
    /// Apply the active Focus Profile (`[[profiles]]`) to this folder.
    #[serde(default)]
    pub focus_profile: bool,
    /// Optionally append `YYYY` or `YYYY-MM` subfolder under the category folder.
    #[serde(default)]
    pub date_subfolders: DateSubfolders,
    /// Destination subfolder name -> extensions.
    #[serde(default)]
    pub routes: BTreeMap<String, Vec<String>>,
}

impl Folder {
    pub fn dest_root(&self) -> &Path {
        self.dest_root.as_deref().unwrap_or(&self.path)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomRule {
    pub name: String,
    /// Optional folder names this rule applies to (empty = all folders with `custom_rules = true`).
    #[serde(default)]
    pub folders: Vec<String>,
    /// Whole-word, case-insensitive filename keywords. Any match satisfies the keyword condition.
    #[serde(default)]
    pub keywords: Vec<String>,
    /// Optional extension filter (empty = any extension).
    #[serde(default)]
    pub extensions: Vec<String>,
    pub dest: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    pub root: PathBuf,
    /// Subfolder name -> extensions routed into `root/<subfolder>` when this profile is active.
    #[serde(default)]
    pub routes: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub general: General,
    #[serde(default)]
    pub folders: Vec<Folder>,
    #[serde(default)]
    pub rules: Vec<CustomRule>,
    #[serde(default)]
    pub profiles: Vec<Profile>,
}

fn d_debounce() -> u64 {
    1000
}
fn d_true() -> bool {
    true
}
fn sv(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}
fn d_ignore_ext() -> Vec<String> {
    sv(&[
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
        "!qb",
    ])
}
fn d_ignore_names() -> Vec<String> {
    sv(&["desktop.ini", "thumbs.db"])
}
fn d_ignore_prefixes() -> Vec<String> {
    sv(&["~$", "."])
}

/// Lower-case, strip a leading dot.
pub fn norm_ext(e: &str) -> String {
    e.trim().trim_start_matches('.').to_ascii_lowercase()
}

/// Normalised, comparable form of a path (backslashes unified, lower-case, no trailing sep).
pub fn norm_path(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\").to_lowercase();
    let s = s.strip_prefix("\\\\?\\").unwrap_or(&s).to_string();
    s.trim_end_matches('\\').to_string()
}

/// True if `p` is `root` or inside it (case-insensitive, separator-agnostic).
pub fn is_under(p: &Path, root: &Path) -> bool {
    let (p, r) = (norm_path(p), norm_path(root));
    !r.is_empty() && (p == r || p.starts_with(&format!("{r}\\")))
}

/// True if `p` is a bare drive root such as `C:\`, `C:/`, or `C:`.
pub fn is_drive_root(p: &Path) -> bool {
    let n = norm_path(p);
    let b = n.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// Dynamic OS system directories that Butler must never watch or move files out of.
pub fn system_protected_roots() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for var in [
        "WINDIR",
        "SystemRoot",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
    ] {
        if let Some(val) = std::env::var_os(var).filter(|v| !v.is_empty()) {
            let p = PathBuf::from(val);
            if seen.insert(norm_path(&p)) {
                out.push(p);
            }
        }
    }
    out
}

/// True if `path` (or its canonical target, if existing) lies under any Windows system root
/// or Butler's own configuration directory.
pub fn is_system_protected(path: &Path, app_dir: Option<&Path>) -> bool {
    let canon = std::fs::canonicalize(path).ok();
    let check =
        |root: &Path| is_under(path, root) || canon.as_deref().is_some_and(|c| is_under(c, root));
    if system_protected_roots().iter().any(|r| check(r)) {
        return true;
    }
    if let Some(dir) = app_dir {
        if check(dir) {
            return true;
        }
    }
    false
}

fn path_overlaps_root(path: &Path, root: &Path) -> bool {
    let p_canon = std::fs::canonicalize(path).ok();
    let r_canon = std::fs::canonicalize(root).ok();
    let p_ref = p_canon.as_deref();
    let r_ref = r_canon.as_deref();
    is_under(path, root)
        || is_under(root, path)
        || p_ref.is_some_and(|pc| is_under(pc, root) || is_under(root, pc))
        || r_ref.is_some_and(|rc| is_under(path, rc) || is_under(rc, path))
        || p_ref
            .zip(r_ref)
            .is_some_and(|(pc, rc)| is_under(pc, rc) || is_under(rc, pc))
}

fn tp(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// Expands portable folder tokens (`{HOME}`, `{DOWNLOADS}`, `{DESKTOP}`, `{DOCUMENTS}`).
pub fn resolve_tokens(raw: &Path, known: &KnownFolders) -> PathBuf {
    let s = raw.to_string_lossy();
    let expanded = s
        .replace("{HOME}", &tp(&known.home))
        .replace("{DOWNLOADS}", &tp(&known.downloads))
        .replace("{DESKTOP}", &tp(&known.desktop))
        .replace("{DOCUMENTS}", &tp(&known.documents));
    PathBuf::from(expanded)
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        Self::parse_with_folders(text, &KnownFolders::current(), None)
    }

    pub fn parse_with_folders(
        text: &str,
        known: &KnownFolders,
        app_dir: Option<&Path>,
    ) -> Result<Config, String> {
        let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        let mut cfg: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        cfg.expand_tokens(known);
        cfg.normalise();
        cfg.validate_with_app_dir(app_dir)?;
        Ok(cfg)
    }

    fn expand_tokens(&mut self, known: &KnownFolders) {
        for r in &mut self.general.protected_roots {
            *r = resolve_tokens(r, known);
        }
        for f in &mut self.folders {
            f.path = resolve_tokens(&f.path, known);
            if let Some(d) = f.dest_root.as_mut() {
                *d = resolve_tokens(d, known);
            }
        }
        for r in &mut self.rules {
            r.dest = resolve_tokens(&r.dest, known);
        }
        for p in &mut self.profiles {
            p.root = resolve_tokens(&p.root, known);
        }
    }

    /// True if `path` (or its canonical target) is under any system root or configured protected root.
    pub fn is_protected(&self, path: &Path) -> bool {
        self.is_protected_with_app_dir(path, None)
    }

    pub fn is_protected_with_app_dir(&self, path: &Path, app_dir: Option<&Path>) -> bool {
        if is_system_protected(path, app_dir) {
            return true;
        }
        let canon = std::fs::canonicalize(path).ok();
        self.general
            .protected_roots
            .iter()
            .any(|root| is_under(path, root) || canon.as_deref().is_some_and(|c| is_under(c, root)))
    }

    fn normalise(&mut self) {
        let n = |v: &mut Vec<String>| v.iter_mut().for_each(|e| *e = norm_ext(e));
        n(&mut self.general.ignore_extensions);
        for f in &mut self.folders {
            n(&mut f.allowlist);
            n(&mut f.ignore_extensions);
            f.routes.values_mut().for_each(&n);
        }
        for r in &mut self.rules {
            r.keywords
                .iter_mut()
                .for_each(|k| *k = k.trim().to_lowercase());
            r.keywords.retain(|k| !k.is_empty());
            n(&mut r.extensions);
            r.extensions.retain(|e| !e.is_empty());
            r.folders.iter_mut().for_each(|f| *f = f.trim().to_string());
            r.folders.retain(|f| !f.is_empty());
        }
        for p in &mut self.profiles {
            p.routes.values_mut().for_each(&n);
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        self.validate_with_app_dir(None)
    }

    /// Hard safety checks. A config that fails these is rejected entirely.
    pub fn validate_with_app_dir(&self, app_dir: Option<&Path>) -> Result<(), String> {
        let sys_roots = system_protected_roots();
        let mut folder_names = HashSet::new();
        for f in &self.folders {
            if !folder_names.insert(f.name.to_lowercase()) {
                return Err(format!("duplicate folder name '{}'", f.name));
            }
            if f.recursive {
                return Err(format!(
                    "folder '{}': recursive = true is not supported",
                    f.name
                ));
            }
            if !f.ignore_dirs {
                return Err(format!(
                    "folder '{}': ignore_dirs must be true (Butler never moves folders)",
                    f.name
                ));
            }
            if f.mode == Mode::Grace && !(f.grace_hours >= 0.0 && f.grace_hours.is_finite()) {
                return Err(format!("folder '{}': grace_hours must be >= 0", f.name));
            }
            if is_drive_root(&f.path) {
                return Err(format!(
                    "folder '{}': refusing to watch a bare drive root ({})",
                    f.name,
                    f.path.display()
                ));
            }
            for root in &sys_roots {
                if path_overlaps_root(&f.path, root) {
                    return Err(format!(
                        "folder '{}' ({}) overlaps Windows system directory {}",
                        f.name,
                        f.path.display(),
                        root.display()
                    ));
                }
            }
            if let Some(dir) = app_dir {
                if path_overlaps_root(&f.path, dir) {
                    return Err(format!(
                        "folder '{}' ({}) overlaps Butler state directory {}",
                        f.name,
                        f.path.display(),
                        dir.display()
                    ));
                }
            }
            for root in &self.general.protected_roots {
                if path_overlaps_root(&f.path, root) {
                    return Err(format!(
                        "folder '{}' ({}) overlaps protected root {} — protected roots are destination-only",
                        f.name,
                        f.path.display(),
                        root.display()
                    ));
                }
            }
        }
        let mut profile_names = HashSet::new();
        for p in &self.profiles {
            if p.name.trim().is_empty() {
                return Err("profile name cannot be empty".into());
            }
            if !profile_names.insert(p.name.to_lowercase()) {
                return Err(format!("duplicate profile name '{}'", p.name));
            }
            if is_drive_root(&p.root) {
                return Err(format!(
                    "profile '{}': root cannot be a bare drive root",
                    p.name
                ));
            }
        }
        for r in &self.rules {
            if r.keywords.is_empty() && r.extensions.is_empty() {
                return Err(format!(
                    "rule '{}': specify at least one keyword or extension",
                    r.name
                ));
            }
            if is_drive_root(&r.dest) {
                return Err(format!(
                    "rule '{}': destination cannot be a bare drive root",
                    r.name
                ));
            }
            if is_system_protected(&r.dest, app_dir) {
                return Err(format!(
                    "rule '{}': destination {} is a protected system directory",
                    r.name,
                    r.dest.display()
                ));
            }
        }
        Ok(())
    }

    pub fn profile(&self, name: &str) -> Option<&Profile> {
        self.profiles
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
    }

    /// Read and parse an existing `rules.toml` without ever recreating or overwriting it.
    pub fn load_existing(paths: &AppPaths) -> Result<Config, String> {
        let text = std::fs::read_to_string(&paths.rules).map_err(|e| e.to_string())?;
        Config::parse_with_folders(&text, &paths.known_folders(), Some(&paths.dir))
    }

    /// Load `rules.toml`, atomically writing the safe first-run Preview Mode config if absent.
    pub fn load_or_create(paths: &AppPaths) -> Result<Config, String> {
        Self::load_or_create_with_flag(paths).map(|(cfg, _)| cfg)
    }

    /// Like [`Config::load_or_create`], also returning `true` when `rules.toml` was newly created.
    pub fn load_or_create_with_flag(paths: &AppPaths) -> Result<(Config, bool), String> {
        let mut created = false;
        if !paths.rules.exists() {
            created = write_new_file_atomic(&paths.rules, &default_toml(Preset::Standard), false)?;
        }
        let cfg = Config::load_existing(paths)?;
        Ok((cfg, created))
    }

    /// Create a fresh starter `rules.toml` using `preset`. Never overwrites an existing file.
    pub fn init_file(paths: &AppPaths, preset: Preset) -> Result<(), String> {
        let _ = write_new_file_atomic(&paths.rules, &default_toml(preset), true)?;
        Ok(())
    }

    /// Atomically update `dry_run` in `paths.rules`, preserving comments, BOM, and formatting.
    pub fn write_dry_run(paths: &AppPaths, dry_run: bool) -> Result<(), String> {
        use std::io::Write;
        let text = std::fs::read_to_string(&paths.rules).map_err(|e| e.to_string())?;
        let updated = set_dry_run_in_toml(&text, dry_run);
        // Validate before replacing the file on disk.
        let _ = Config::parse_with_folders(&updated, &paths.known_folders(), Some(&paths.dir))?;
        let tmp = paths
            .rules
            .with_extension(format!("toml.tmp.{}", std::process::id()));
        {
            let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
            if let Err(e) = f.write_all(updated.as_bytes()).and_then(|()| f.sync_all()) {
                drop(f);
                let _ = std::fs::remove_file(&tmp);
                return Err(e.to_string());
            }
        }
        if let Err(e) = crate::mover::replace_file(&tmp, &paths.rules) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.to_string());
        }
        Ok(())
    }
}

/// Returns `Ok(true)` if the new file was placed, `Ok(false)` if it already existed and
/// `fail_if_exists` is `false`.
fn write_new_file_atomic(
    target: &Path,
    content: &str,
    fail_if_exists: bool,
) -> Result<bool, String> {
    use std::io::Write;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS};
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};

    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut tmp_name = target.as_os_str().to_os_string();
    tmp_name.push(format!(".tmp.{}", std::process::id()));
    let tmp = PathBuf::from(tmp_name);
    {
        let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        if let Err(e) = f.write_all(content.as_bytes()).and_then(|()| f.sync_all()) {
            drop(f);
            let _ = std::fs::remove_file(&tmp);
            return Err(e.to_string());
        }
    }
    let wsrc: Vec<u16> = tmp
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let wdst: Vec<u16> = target
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: both buffers are valid NUL-terminated UTF-16 strings that outlive the call.
    // Without MOVEFILE_REPLACE_EXISTING, an existing file is never overwritten.
    let ok = unsafe { MoveFileExW(wsrc.as_ptr(), wdst.as_ptr(), MOVEFILE_WRITE_THROUGH) };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        let _ = std::fs::remove_file(&tmp);
        if (err == ERROR_ALREADY_EXISTS || err == ERROR_FILE_EXISTS) && !fail_if_exists {
            return Ok(false);
        }
        return Err(std::io::Error::from_raw_os_error(err as i32).to_string());
    }
    Ok(true)
}

/// Pure, BOM- and comment-preserving updater for `[general] dry_run`.
pub fn set_dry_run_in_toml(text: &str, dry_run: bool) -> String {
    let (bom, body) = match text.strip_prefix('\u{FEFF}') {
        Some(rest) => ("\u{FEFF}", rest),
        None => ("", text),
    };
    let eol = if body.contains("\r\n") { "\r\n" } else { "\n" };
    let val = if dry_run { "true" } else { "false" };
    let mut lines: Vec<String> = body
        .split('\n')
        .map(|l| l.trim_end_matches('\r').to_string())
        .collect();

    let mut section = String::new();
    let mut general_header: Option<usize> = None;

    for (idx, line) in lines.iter_mut().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if let Some(end) = trimmed.find(']') {
                section = trimmed[1..end].trim().to_ascii_lowercase();
                if section == "general" && general_header.is_none() {
                    general_header = Some(idx);
                }
            }
            continue;
        }
        if section == "general" {
            if let Some(eq) = line.find('=') {
                let lhs = line[..eq].trim();
                if lhs == "dry_run" {
                    let indent_len = line.len() - line.trim_start().len();
                    let indent = &line[..indent_len];
                    let after_eq = &line[eq + 1..];
                    let comment = after_eq.find('#').map(|i| {
                        let c = &after_eq[i..];
                        let pad = if after_eq[..i].ends_with(' ') {
                            "  "
                        } else {
                            " "
                        };
                        format!("{pad}{c}")
                    });
                    *line = format!("{indent}dry_run = {val}{}", comment.unwrap_or_default());
                    return format!("{bom}{}", lines.join(eol));
                }
            }
        }
    }

    if let Some(header_idx) = general_header {
        lines.insert(header_idx + 1, format!("dry_run = {val}"));
        return format!("{bom}{}", lines.join(eol));
    }

    let mut out = vec![
        "[general]".to_string(),
        format!("dry_run = {val}"),
        String::new(),
    ];
    out.extend(lines);
    format!("{bom}{}", out.join(eol))
}

/// Starter `rules.toml` using portable tokens (`{DOWNLOADS}`, `{DESKTOP}`, `{DOCUMENTS}`).
pub fn default_toml(preset: Preset) -> String {
    match preset {
        Preset::Minimal => MINIMAL_TEMPLATE.to_string(),
        Preset::Standard => STANDARD_TEMPLATE.to_string(),
        Preset::Organized => ORGANIZED_TEMPLATE.to_string(),
    }
}

/// Starter `rules.toml` with explicit directory paths substituted (useful for tests/previews).
pub fn default_toml_for(downloads: &Path, desktop: &Path, documents: &Path) -> String {
    default_toml_for_preset(Preset::Standard, downloads, desktop, documents)
}

pub fn default_toml_for_preset(
    preset: Preset,
    downloads: &Path,
    desktop: &Path,
    documents: &Path,
) -> String {
    default_toml(preset)
        .replace("{DOWNLOADS}", &tp(downloads))
        .replace("{DESKTOP}", &tp(desktop))
        .replace("{DOCUMENTS}", &tp(documents))
}

const MINIMAL_TEMPLATE: &str = r#"# Butler rules (Minimal preset) — edit and save; Butler hot-reloads this file.
# Starts safely in Preview Mode (dry_run = true): NO files are moved until you opt in.
# Toggle via the tray menu ("Enable Live Sorting") or change dry_run = false below.

[general]
debounce_ms = 1000
dry_run = true                     # SAFE DEFAULT: preview only until you enable live sorting
ignore_extensions = ["crdownload", "part", "tmp", "temp", "opdownload", "download", "partial", "filepart", "aria2", "bc!", "ut!", "!qb"]
ignore_names = ["desktop.ini", "thumbs.db"]
ignore_prefixes = ["~$", "."]      # Office lock files, dotfiles
ignore_hidden = true               # skip Hidden/System files
rescue_temp = false                # opt-in: move finished web downloads out of %TEMP%
protected_roots = []               # destination-only folders Butler will never source from

# ---------------------------------------------------------------- Downloads
[[folders]]
name = "Downloads"
path = "{DOWNLOADS}"
enabled = true
mode = "grace"
grace_hours = 3                    # wait 3 hours after last change before sorting
recursive = false
ignore_dirs = true

[folders.routes]
Images     = ["jpg", "jpeg", "png", "gif", "webp", "heic", "bmp", "svg", "tif", "tiff", "avif"]
Installers = ["exe", "msi", "msix", "appx", "iso"]
Archives   = ["zip", "rar", "7z", "tar", "gz"]
Documents  = ["pdf", "docx", "doc", "xlsx", "xls", "csv", "pptx", "txt", "md", "rtf", "srt", "vtt"]
Media      = ["mp4", "mov", "mkv", "avi", "webm", "m4v", "wav", "mp3", "m4a", "aac", "flac", "ogg", "aiff"]
"#;

const STANDARD_TEMPLATE: &str = r#"# Butler rules (Standard preset) — edit and save; Butler hot-reloads this file.
# Starts safely in Preview Mode (dry_run = true): NO files are moved until you opt in.
# Portable tokens ({HOME}, {DOWNLOADS}, {DESKTOP}, {DOCUMENTS}) resolve automatically.

[general]
debounce_ms = 1000
dry_run = true                     # SAFE DEFAULT: preview only until you enable live sorting
# Never touched anywhere: in-flight/partial browser and download-manager files.
ignore_extensions = ["crdownload", "part", "tmp", "temp", "opdownload", "download", "partial", "filepart", "aria2", "bc!", "ut!", "!qb"]
ignore_names = ["desktop.ini", "thumbs.db"]
ignore_prefixes = ["~$", "."]      # Office lock files, dotfiles
ignore_hidden = true               # skip Hidden/System files
rescue_temp = false                # opt-in: move finished web downloads (ZoneId=3, >1h) from %TEMP%
# Destination-only folders: Butler will never watch or move files out of these.
protected_roots = []

# ---------------------------------------------------------------- Downloads
[[folders]]
name = "Downloads"
path = "{DOWNLOADS}"
enabled = true
mode = "grace"
grace_hours = 3                    # 3-hour cooldown after creation or last modification
recursive = false
ignore_dirs = true
custom_rules = true                # apply [[rules]] below to Downloads
focus_profile = true               # apply active [[profiles]] entry to Downloads
date_subfolders = "none"           # "none", "year" (2026), or "year-month" (2026-12)

[folders.routes]
Images     = ["jpg", "jpeg", "png", "gif", "webp", "heic", "bmp", "svg", "tif", "tiff", "avif"]
Installers = ["exe", "msi", "msix", "appx", "iso"]
Archives   = ["zip", "rar", "7z", "tar", "gz"]
Documents  = ["pdf", "docx", "doc", "xlsx", "xls", "csv", "pptx", "txt", "md", "rtf", "srt", "vtt"]
Media      = ["mp4", "mov", "mkv", "avi", "webm", "m4v", "wav", "mp3", "m4a", "aac", "flac", "ogg", "aiff"]
Design     = ["psd", "ai", "eps", "indd", "fig"]
Fonts      = ["ttf", "otf", "woff", "woff2"]
Apps       = ["apk", "apkm", "xapk"]

# ------------------------------------------------------------------ Desktop (opt-in)
[[folders]]
name = "Desktop"
path = "{DESKTOP}"
enabled = false                    # set true to opt in to Desktop sorting
mode = "grace"
grace_hours = 24
recursive = false
ignore_dirs = true
ignore_extensions = ["lnk", "url"]
dest_root = "{DOCUMENTS}/Desktop Sweep"

[folders.routes]
Images   = ["jpg", "jpeg", "png", "gif", "webp", "heic", "bmp"]
Docs     = ["pdf", "docx", "doc", "xlsx", "xls", "csv", "pptx", "txt", "md", "rtf"]
Media    = ["mp4", "mov", "mkv", "wav", "mp3", "m4a"]
Archives = ["zip", "rar", "7z"]

# ---------------------------------------------------------------- Documents (opt-in)
[[folders]]
name = "Documents"
path = "{DOCUMENTS}"
enabled = false                    # set true to opt in to Documents sorting
mode = "instant"
recursive = false
ignore_dirs = true
# Strict allowlist: nothing else in Documents is ever moved.
allowlist = ["pdf", "docx", "xlsx", "csv", "pptx", "txt", "md"]

[folders.routes]
PDFs   = ["pdf"]
Office = ["docx", "xlsx", "pptx"]
Data   = ["csv"]
Notes  = ["txt", "md"]

# --------------------------------------------------------------- Custom Rules (optional)
# Whole-word, case-insensitive filename rules. First match wins (after safety shields).
# [[rules]]
# name = "Invoices"
# folders = ["Downloads"]          # optional; omit to apply to all custom_rules folders
# keywords = ["invoice", "receipt"]
# extensions = ["pdf"]             # optional; omit to match any extension
# dest = "{DOCUMENTS}/Finance/Invoices"

# ------------------------------------------------------------- Focus Profiles (optional)
# Temporary destination profiles selectable from the tray ("Focus Profile").
# [[profiles]]
# name = "Research"
# root = "{DOCUMENTS}/Research"
# [profiles.routes]
# Papers = ["pdf"]
# Data   = ["csv", "xlsx"]
# Notes  = ["md", "txt"]
"#;

const ORGANIZED_TEMPLATE: &str = r#"# Butler rules (Organized preset) — edit and save; Butler hot-reloads this file.
# Starts safely in Preview Mode (dry_run = true): NO files are moved until you opt in.
# Uses year-month subfolders inside Downloads and includes sample opt-in Desktop/Documents rules.

[general]
debounce_ms = 1000
dry_run = true                     # SAFE DEFAULT: preview only until you enable live sorting
ignore_extensions = ["crdownload", "part", "tmp", "temp", "opdownload", "download", "partial", "filepart", "aria2", "bc!", "ut!", "!qb"]
ignore_names = ["desktop.ini", "thumbs.db"]
ignore_prefixes = ["~$", "."]
ignore_hidden = true
rescue_temp = false
protected_roots = []

[[folders]]
name = "Downloads"
path = "{DOWNLOADS}"
enabled = true
mode = "grace"
grace_hours = 3
recursive = false
ignore_dirs = true
custom_rules = true
focus_profile = true
date_subfolders = "year-month"     # e.g. Downloads/Documents/2026-12/file.pdf

[folders.routes]
Images     = ["jpg", "jpeg", "png", "gif", "webp", "heic", "bmp", "svg", "tif", "tiff", "avif"]
Installers = ["exe", "msi", "msix", "appx", "iso"]
Archives   = ["zip", "rar", "7z", "tar", "gz"]
Documents  = ["pdf", "docx", "doc", "xlsx", "xls", "csv", "pptx", "txt", "md", "rtf", "srt", "vtt"]
Media      = ["mp4", "mov", "mkv", "avi", "webm", "m4v", "wav", "mp3", "m4a", "aac", "flac", "ogg", "aiff"]
Design     = ["psd", "ai", "eps", "indd", "fig"]
Fonts      = ["ttf", "otf", "woff", "woff2"]
Apps       = ["apk", "apkm", "xapk"]

[[folders]]
name = "Desktop"
path = "{DESKTOP}"
enabled = false
mode = "grace"
grace_hours = 24
recursive = false
ignore_dirs = true
ignore_extensions = ["lnk", "url"]
dest_root = "{DOCUMENTS}/Desktop Sweep"
date_subfolders = "year"

[folders.routes]
Images   = ["jpg", "jpeg", "png", "gif", "webp", "heic", "bmp"]
Docs     = ["pdf", "docx", "doc", "xlsx", "xls", "csv", "pptx", "txt", "md", "rtf"]
Media    = ["mp4", "mov", "mkv", "wav", "mp3", "m4a"]
Archives = ["zip", "rar", "7z"]

[[folders]]
name = "Documents"
path = "{DOCUMENTS}"
enabled = false
mode = "instant"
recursive = false
ignore_dirs = true
allowlist = ["pdf", "docx", "xlsx", "csv", "pptx", "txt", "md"]

[folders.routes]
PDFs   = ["pdf"]
Office = ["docx", "xlsx", "pptx"]
Data   = ["csv"]
Notes  = ["txt", "md"]

[[rules]]
name = "Invoices & Receipts"
folders = ["Downloads"]
keywords = ["invoice", "receipt"]
extensions = ["pdf"]
dest = "{DOCUMENTS}/Finance/Invoices"
"#;
