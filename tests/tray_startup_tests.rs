//! Synthetic tray, first-run, and startup/autostart tests.
//! Uses only isolated %TEMP% directories and in-memory mocks — zero real
//! Registry edits, zero live folder moves, and zero taskbar ghost icons.
mod common;

use butler::autostart::{self, AutostartState, RunKeyStore};
use butler::config::{set_dry_run_in_toml, AppPaths, Config};
use butler::journal::{Batch, BatchKind, BatchState, MoveRec};
use butler::tray_model::{
    batch_label, escape_menu_label, icon_rgb, make_icon_rgba, ConfirmLivePrompt, TrayIconKind,
    TrayModel,
};
use butler::watcher::{Cmd, Msg, Status, Worker};
use common::{age, eventually, stop, wait_for, Sandbox};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct MemoryRunKey {
    value: Option<String>,
    writes: usize,
    deletes: usize,
}

impl RunKeyStore for MemoryRunKey {
    fn read_value(&self) -> Result<Option<String>, String> {
        Ok(self.value.clone())
    }
    fn write_value(&mut self, value: &str) -> Result<(), String> {
        self.writes += 1;
        self.value = Some(value.to_string());
        Ok(())
    }
    fn delete_value(&mut self) -> Result<(), String> {
        self.deletes += 1;
        self.value = None;
        Ok(())
    }
}

struct FailingRunKey;
impl RunKeyStore for FailingRunKey {
    fn read_value(&self) -> Result<Option<String>, String> {
        Err("simulated read failure".into())
    }
    fn write_value(&mut self, _value: &str) -> Result<(), String> {
        Err("simulated write failure".into())
    }
    fn delete_value(&mut self) -> Result<(), String> {
        Err("simulated delete failure".into())
    }
}

struct PanicRunKey;
impl RunKeyStore for PanicRunKey {
    fn read_value(&self) -> Result<Option<String>, String> {
        panic!("sandboxed autostart must never read store");
    }
    fn write_value(&mut self, _value: &str) -> Result<(), String> {
        panic!("sandboxed autostart must never write store");
    }
    fn delete_value(&mut self) -> Result<(), String> {
        panic!("sandboxed autostart must never delete store");
    }
}

#[test]
fn first_run_load_or_create_with_flag_reports_creation_and_propagates_errors() {
    let s = Sandbox::new();
    let (cfg, created) = Config::load_or_create_with_flag(&s.app).unwrap();
    assert!(created, "first launch must report created = true");
    assert!(
        cfg.general.dry_run,
        "first launch must default to Preview Mode"
    );
    assert!(!cfg.general.rescue_temp, "temp rescue must default off");
    let dl = cfg.folders.iter().find(|f| f.name == "Downloads").unwrap();
    assert!(dl.enabled && dl.grace_hours == 3.0);
    assert!(
        !cfg.folders
            .iter()
            .find(|f| f.name == "Desktop")
            .unwrap()
            .enabled
    );
    assert!(
        !cfg.folders
            .iter()
            .find(|f| f.name == "Documents")
            .unwrap()
            .enabled
    );

    let (_cfg2, created2) = Config::load_or_create_with_flag(&s.app).unwrap();
    assert!(!created2, "subsequent launch must report created = false");

    // Unwritable state path (regular file blocking directory creation) must return Err, not panic/swallow.
    let blocker = s.touch(&s.root, "not_a_dir", "x");
    let bad_paths = AppPaths::in_dir(blocker.join("Butler"));
    assert!(Config::load_or_create_with_flag(&bad_paths).is_err());
}

#[test]
fn set_dry_run_in_toml_preserves_utf8_bom_and_indentation() {
    let s = Sandbox::new();
    let bom_toml = format!(
        "\u{FEFF}# Header comment\r\n[general]\r\n  dry_run = true   # keep note\r\ndebounce_ms = 1000\r\n\r\n[[folders]]\r\nname = \"Downloads\"\r\npath = \"{}\"\r\nenabled = true\r\nmode = \"grace\"\r\ngrace_hours = 3\r\nrecursive = false\r\nignore_dirs = true\r\n",
        common::tp(&s.downloads)
    );
    let toggled = set_dry_run_in_toml(&bom_toml, false);
    assert!(
        toggled.starts_with('\u{FEFF}'),
        "UTF-8 BOM must be preserved"
    );
    assert_eq!(
        toggled.matches("[general]").count(),
        1,
        "must not duplicate [general]"
    );
    assert!(toggled.contains("  dry_run = false  # keep note"));
    assert!(toggled.contains("\r\n"));
    let parsed = Config::parse_with_folders(&toggled, &s.known(), Some(&s.app.dir)).unwrap();
    assert!(!parsed.general.dry_run);

    let back = set_dry_run_in_toml(&toggled, true);
    assert!(back.contains("  dry_run = true  # keep note"));
    let parsed_back = Config::parse_with_folders(&back, &s.known(), Some(&s.app.dir)).unwrap();
    assert!(parsed_back.general.dry_run);
}

#[test]
fn first_run_worker_starts_in_preview_logs_and_honors_3h_cooldown_after_opt_in() {
    let s = Sandbox::new();
    fs::create_dir_all(&s.app.dir).unwrap();
    // Write BOM-prefixed default Preview Mode config with fast debounce for test speed.
    let initial = format!(
        "\u{FEFF}{}",
        s.default_config_text()
            .replace("debounce_ms = 1000", "debounce_ms = 50")
    );
    fs::write(&s.app.rules, initial).unwrap();
    let cfg = Config::load_existing(&s.app).unwrap();
    let events: Arc<Mutex<Vec<Status>>> = Arc::default();
    let ev2 = events.clone();

    let old_file = s.touch(&s.downloads, "old_report.pdf", "OLD");
    age(&old_file, 240);
    let fresh_file = s.touch(&s.downloads, "recent.zip", "FRESH");

    let w = Worker::new(
        cfg,
        s.app.clone(),
        Box::new(move |st| ev2.lock().unwrap().push(st)),
    )
    .unwrap();
    let tx = w.sender();
    let h = std::thread::spawn(move || w.run());

    eventually("startup preview status", || {
        let g = events.lock().unwrap();
        let has_info = g
            .iter()
            .any(|st| matches!(st, Status::Info(m) if m.contains("Preview Mode")));
        let has_cfg = g.iter().any(|st| {
            matches!(
                st,
                Status::Config { dry_run: true, enabled_folders, .. }
                    if enabled_folders == &vec!["Downloads".to_string()]
            )
        });
        let has_watch = g
            .iter()
            .any(|st| matches!(st, Status::Watching { missing } if missing.is_empty()));
        has_info && has_cfg && has_watch
    });

    std::thread::sleep(Duration::from_millis(300));
    assert!(
        old_file.exists() && fresh_file.exists(),
        "Preview Mode must never move files"
    );
    assert!(
        s.app.log.exists(),
        "startup status must be written to butler.log"
    );

    // Opt in to Live Sorting; BOM and comments survive, 4h file moves, <3h file stays put!
    tx.send(Msg::Cmd(Cmd::SetDryRun(false))).unwrap();
    assert!(wait_for(&s.downloads.join("Documents/old_report.pdf"), 8));
    std::thread::sleep(Duration::from_millis(250));
    assert!(
        fresh_file.exists(),
        "Downloads 3h cooldown must still hold after enabling Live Sorting"
    );

    let persisted = fs::read_to_string(&s.app.rules).unwrap();
    assert!(
        persisted.starts_with('\u{FEFF}'),
        "BOM preserved on live opt-in write"
    );
    assert!(persisted.contains("dry_run = false"));

    stop(tx, h);
}

#[test]
fn tray_model_state_matrix_labels_prompts_and_icon_pixels() {
    let mut m = TrayModel::new(vec![], true, vec!["Downloads".into()], true, false);
    assert_eq!(m.icon_kind(), TrayIconKind::Preview);
    assert_eq!(m.status_text(), "ButlerWin — Preview Mode");
    assert_eq!(m.mode_toggle_label(), "Enable Live Sorting...");
    assert!(!m.sweep_desktop_enabled());
    assert!(!m.profile_menu_enabled());
    assert!(!m.autostart_menu_enabled());
    assert!(m.first_run_balloon_text().unwrap().contains("Preview Mode"));
    match m.confirm_enable_live_prompt() {
        ConfirmLivePrompt::Ready(txt) => {
            assert!(txt.contains("Downloads") && txt.contains("3 hours"));
        }
        other => panic!("expected Ready prompt, got {other:?}"),
    }

    // Center pixel of a 32x32 icon (avoiding white "B" bar) matches the state RGB.
    for kind in [
        TrayIconKind::Preview,
        TrayIconKind::Live,
        TrayIconKind::Warning,
        TrayIconKind::Paused,
    ] {
        let rgba = make_icon_rgba(kind);
        assert_eq!(rgba.len(), 32 * 32 * 4);
        let idx = ((3 * 32 + 16) * 4) as usize;
        let (r, g, b) = icon_rgb(kind);
        assert_eq!(&rgba[idx..idx + 4], &[r, g, b, 255], "{kind:?}");
    }

    // Priority: Live < Preview < Warning < Paused.
    m.dry_run = false;
    assert_eq!(m.icon_kind(), TrayIconKind::Live);
    assert_eq!(m.first_run_balloon_text(), None);
    assert_eq!(m.mode_toggle_label(), "Switch to Preview Mode (Dry Run)");
    m.missing = vec!["Downloads".into()];
    assert_eq!(m.icon_kind(), TrayIconKind::Warning);
    assert!(m.status_text().contains("Not watching: Downloads"));
    m.paused = true;
    assert_eq!(m.icon_kind(), TrayIconKind::Paused);
    assert!(m.status_text().contains("PAUSED"));

    // Enabling Desktop & profiles & non-sandbox mode.
    m.paused = false;
    m.missing.clear();
    m.enabled_folders = vec!["Downloads".into(), "Desktop".into()];
    m.profiles = vec!["Research".into()];
    m.active_profile = Some("Research".into());
    m.sandboxed = false;
    assert!(m.sweep_desktop_enabled());
    assert!(m.profile_menu_enabled());
    assert!(m.autostart_menu_enabled());
    assert!(m.status_text().contains("Profile: Research"));

    // Zero enabled folders blocks misleading blank live-sort confirmation.
    m.enabled_folders.clear();
    assert!(matches!(
        m.confirm_enable_live_prompt(),
        ConfirmLivePrompt::NoEnabledFolders(_)
    ));

    // Escaping, truncation, and batch labels.
    assert_eq!(escape_menu_label("R&D Report", 80), "R&&D Report");
    assert_eq!(escape_menu_label("abcdef", 3), "abc");
    let b = Batch {
        id: 7,
        time: "2026-12-26T00:00:00+00:00".into(),
        kind: BatchKind::Rescue,
        state: BatchState::Done,
        moves: vec![
            MoveRec {
                src: PathBuf::from(r"C:\Temp\a.zip"),
                dst: PathBuf::from(r"C:\Dl\a.zip"),
            },
            MoveRec {
                src: PathBuf::from(r"C:\Temp\b.zip"),
                dst: PathBuf::from(r"C:\Dl\b.zip"),
            },
        ],
    };
    assert_eq!(batch_label(&b), "Rescued from temp: 2 files");
    m.recent = vec![b];
    assert_eq!(m.recent_menu_items()[0].0, "undo:7");
    m.not_sorted = vec![(PathBuf::from(r"C:\Dl\a&b.xyz"), "no rule".into())];
    assert_eq!(m.not_sorted_menu_items()[0].1, "a&&b.xyz: no rule");
    assert!(m.tooltip_text(Some(&"x".repeat(200))).chars().count() <= 120);
}

#[test]
fn autostart_mock_lifecycle_rebind_and_sandbox_isolation() {
    let exe_v1 = Path::new(r"C:\Apps\Butler\butler.exe");
    let exe_v2 = Path::new(r"C:\Portable\Butler\butler.exe");

    // Sandboxed mode must never invoke store read/write/delete.
    let mut panic_store = PanicRunKey;
    assert_eq!(
        autostart::query_with(&panic_store, exe_v1, true),
        AutostartState::Disabled
    );
    assert!(autostart::set_enabled_with(&mut panic_store, exe_v1, true, true).is_err());
    assert!(autostart::set_enabled_with(&mut panic_store, exe_v1, false, true).is_err());

    let mut store = MemoryRunKey::default();
    assert_eq!(
        autostart::query_with(&store, exe_v1, false),
        AutostartState::Disabled
    );

    // Enable writes exact quoted command line.
    autostart::set_enabled_with(&mut store, exe_v1, true, false).unwrap();
    assert_eq!(
        store.value.as_deref(),
        Some("\"C:\\Apps\\Butler\\butler.exe\"")
    );
    assert_eq!(store.writes, 1);
    assert_eq!(
        autostart::query_with(&store, exe_v1, false),
        AutostartState::EnabledCurrent
    );

    // Unquoted case-insensitive match still counts as EnabledCurrent.
    store.value = Some(r"c:/apps/butler/butler.exe".into());
    assert_eq!(
        autostart::query_with(&store, exe_v1, false),
        AutostartState::EnabledCurrent
    );

    // Moved executable is detected as EnabledOtherPath and rebound on re-enable.
    assert!(matches!(
        autostart::query_with(&store, exe_v2, false),
        AutostartState::EnabledOtherPath(_)
    ));
    autostart::set_enabled_with(&mut store, exe_v2, true, false).unwrap();
    assert_eq!(
        autostart::query_with(&store, exe_v2, false),
        AutostartState::EnabledCurrent
    );

    // Disable removes value and is idempotent.
    autostart::set_enabled_with(&mut store, exe_v2, false, false).unwrap();
    assert_eq!(
        autostart::query_with(&store, exe_v2, false),
        AutostartState::Disabled
    );
    autostart::set_enabled_with(&mut store, exe_v2, false, false).unwrap();
    assert_eq!(store.deletes, 2);

    // Failing store surfaces errors cleanly and reports Disabled on read error.
    let mut failing = FailingRunKey;
    assert_eq!(
        autostart::query_with(&failing, exe_v1, false),
        AutostartState::Disabled
    );
    assert!(autostart::set_enabled_with(&mut failing, exe_v1, true, false).is_err());
    assert!(autostart::set_enabled_with(&mut failing, exe_v1, false, false).is_err());
}
