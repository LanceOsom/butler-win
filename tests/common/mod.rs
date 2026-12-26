//! Shared synthetic test helpers. Everything lives strictly under %TEMP%.
#![allow(dead_code)]

use butler::config::{default_toml_for, AppPaths, Config, KnownFolders};
use butler::engine::{Engine, Outcome};
use butler::watcher::{Cmd, Msg, Status, Worker};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tempfile::TempDir;

pub struct Sandbox {
    _tmp: TempDir,
    pub root: PathBuf,
    pub downloads: PathBuf,
    pub desktop: PathBuf,
    pub documents: PathBuf,
    pub vault: PathBuf,
    pub app: AppPaths,
}

pub fn tp(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

impl Sandbox {
    pub fn new() -> Sandbox {
        let tmp = tempfile::Builder::new()
            .prefix("butler-pub-test-")
            .tempdir()
            .unwrap();
        let root = tmp.path().to_path_buf();
        assert!(
            root.starts_with(std::env::temp_dir()),
            "sandbox must live in %TEMP%"
        );
        let s = Sandbox {
            downloads: root.join("Downloads"),
            desktop: root.join("Desktop"),
            documents: root.join("Documents"),
            vault: root.join("ProtectedVault"),
            app: AppPaths::in_dir(root.join("AppData").join("ButlerWin")),
            root,
            _tmp: tmp,
        };
        for d in [&s.downloads, &s.desktop, &s.documents, &s.vault] {
            fs::create_dir_all(d).unwrap();
        }
        s
    }

    pub fn known(&self) -> KnownFolders {
        KnownFolders::from_paths(&self.root, &self.downloads, &self.desktop, &self.documents)
    }

    /// Standard public template configured for live sorting inside the sandbox,
    /// with Desktop & Documents enabled and an extra protected folder for safety tests.
    pub fn live_config_text(&self) -> String {
        default_toml_for(&self.downloads, &self.desktop, &self.documents)
            .replace("dry_run = true", "dry_run = false")
            .replace("enabled = false", "enabled = true")
            .replace(
                "protected_roots = []",
                &format!("protected_roots = [\"{}\"]", tp(&self.vault)),
            )
    }

    /// Standard public template with no edits except explicit sandbox folder paths.
    pub fn default_config_text(&self) -> String {
        default_toml_for(&self.downloads, &self.desktop, &self.documents)
    }

    pub fn engine(&self) -> Engine {
        let cfg = Config::parse_with_folders(
            &self.live_config_text(),
            &self.known(),
            Some(&self.app.dir),
        )
        .expect("live sandbox config parses");
        Engine::new(cfg, self.app.clone()).unwrap()
    }

    pub fn engine_with(&self, text: &str) -> Engine {
        let cfg = Config::parse_with_folders(text, &self.known(), Some(&self.app.dir))
            .expect("custom sandbox config parses");
        Engine::new(cfg, self.app.clone()).unwrap()
    }

    pub fn touch(&self, dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, body).unwrap();
        p
    }
}

pub fn idx(e: &Engine, name: &str) -> usize {
    e.cfg.folders.iter().position(|f| f.name == name).unwrap()
}

pub fn moved_to(o: &Outcome) -> PathBuf {
    match o {
        Outcome::Moved { dst, .. } => dst.clone(),
        other => panic!("expected Moved, got {other:?}"),
    }
}

pub fn age(p: &Path, mins: u64) {
    use std::os::windows::fs::FileTimesExt;
    let t = SystemTime::now() - Duration::from_secs(mins * 60);
    let f = fs::OpenOptions::new().write(true).open(p).unwrap();
    f.set_times(fs::FileTimes::new().set_created(t).set_modified(t))
        .unwrap();
}

pub fn wait_for(p: &Path, secs: u64) -> bool {
    let end = Instant::now() + Duration::from_secs(secs.max(15));
    while Instant::now() < end {
        if p.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    false
}

pub fn eventually(what: &str, done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(15);
    while !done() {
        assert!(Instant::now() < end, "still waiting for: {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

pub type Running = (
    Sender<Msg>,
    std::thread::JoinHandle<()>,
    Arc<Mutex<Vec<Status>>>,
);

pub fn start_with(s: &Sandbox, debounce: u32, rules: impl Fn(String) -> String) -> Running {
    fs::create_dir_all(&s.app.dir).unwrap();
    let text = s
        .live_config_text()
        .replace("debounce_ms = 1000", &format!("debounce_ms = {debounce}"));
    fs::write(&s.app.rules, rules(text)).unwrap();
    let cfg = Config::load_existing(&s.app).unwrap();
    let seen: Arc<Mutex<Vec<Status>>> = Arc::default();
    let seen2 = seen.clone();
    let w = Worker::new(
        cfg,
        s.app.clone(),
        Box::new(move |st| seen2.lock().unwrap().push(st)),
    )
    .unwrap();
    let tx = w.sender();
    let h = std::thread::spawn(move || w.run());
    std::thread::sleep(Duration::from_millis(250));
    (tx, h, seen)
}

pub fn start(s: &Sandbox, debounce: u32) -> (Sender<Msg>, std::thread::JoinHandle<()>) {
    let (tx, h, _) = start_with(s, debounce, |t| t);
    (tx, h)
}

pub fn stop(tx: Sender<Msg>, h: std::thread::JoinHandle<()>) {
    tx.send(Msg::Cmd(Cmd::Quit)).unwrap();
    h.join().unwrap();
}
