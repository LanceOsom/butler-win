//! End-to-end CLI tests against the real compiled Butler binary inside %TEMP%.
mod common;

use common::{age, tp, Sandbox};
use std::fs;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_butler")
}

#[test]
fn cli_version_and_help_succeed() {
    let ver = Command::new(bin()).arg("--version").output().unwrap();
    assert!(ver.status.success(), "{:?}", ver);
    let ver_out = String::from_utf8_lossy(&ver.stdout);
    assert!(ver_out.contains("butler 0.2.0"), "{ver_out}");

    let help = Command::new(bin()).arg("--help").output().unwrap();
    assert!(help.status.success());
    let help_out = String::from_utf8_lossy(&help.stdout);
    assert!(
        help_out.contains("--init")
            && help_out.contains("--preview")
            && help_out.contains("--undo")
    );
}

#[test]
fn cli_init_check_config_and_never_overwrites() {
    for preset in ["minimal", "standard", "organized"] {
        let s = Sandbox::new();
        let init = Command::new(bin())
            .env("BUTLER_WIN_HOME", &s.app.dir)
            .args(["--init", "--preset", preset])
            .output()
            .unwrap();
        assert!(
            init.status.success(),
            "{preset}: {}",
            String::from_utf8_lossy(&init.stderr)
        );
        assert!(s.app.rules.exists());

        // Second --init must refuse to overwrite.
        let second = Command::new(bin())
            .env("BUTLER_WIN_HOME", &s.app.dir)
            .args(["--init", "--preset", preset])
            .output()
            .unwrap();
        assert!(
            !second.status.success(),
            "second --init must refuse overwrite"
        );

        let check = Command::new(bin())
            .env("BUTLER_WIN_HOME", &s.app.dir)
            .arg("--check-config")
            .output()
            .unwrap();
        assert!(
            check.status.success(),
            "{}",
            String::from_utf8_lossy(&check.stderr)
        );
        let out = String::from_utf8_lossy(&check.stdout);
        assert!(
            out.contains("Config OK") && out.contains("preview (dry_run = true)"),
            "{out}"
        );
    }
}

#[test]
fn cli_check_config_rejects_invalid_toml_and_preview_moves_nothing() {
    let s = Sandbox::new();
    fs::create_dir_all(&s.app.dir).unwrap();
    fs::write(&s.app.rules, "[[folders]\nbad = true").unwrap();

    let bad = Command::new(bin())
        .env("BUTLER_WIN_HOME", &s.app.dir)
        .arg("--check-config")
        .output()
        .unwrap();
    assert!(!bad.status.success());

    // Valid Preview Mode config targeting sandbox folders.
    let cfg_path = s.root.join("preview.toml");
    fs::write(&cfg_path, s.default_config_text()).unwrap();
    let ready = s.touch(&s.downloads, "old.pdf", "pdf");
    age(&ready, 181);
    let waiting = s.touch(&s.downloads, "new.zip", "zip");

    let prev = Command::new(bin())
        .env("BUTLER_WIN_HOME", &s.app.dir)
        .args(["--preview", "--config", &tp(&cfg_path)])
        .output()
        .unwrap();
    assert!(
        prev.status.success(),
        "{}",
        String::from_utf8_lossy(&prev.stderr)
    );
    let out = String::from_utf8_lossy(&prev.stdout);
    assert!(
        out.contains("PREVIEW (DRY RUN") && out.contains("old.pdf") && out.contains("new.zip"),
        "{out}"
    );
    assert!(
        ready.exists() && waiting.exists(),
        "--preview must never move files"
    );
}

#[test]
fn cli_undo_restores_latest_batch_in_sandbox() {
    let s = Sandbox::new();
    let mut e = s.engine();
    let dl = e
        .cfg
        .folders
        .iter()
        .position(|f| f.name == "Downloads")
        .unwrap();
    let src = s.touch(&s.downloads, "restore_me.zip", "DATA");
    age(&src, 181);
    let _ = e.process(dl, &src, false);
    assert!(!src.exists());
    drop(e);

    let undo = Command::new(bin())
        .env("BUTLER_WIN_HOME", &s.app.dir)
        .arg("--undo")
        .output()
        .unwrap();
    assert!(
        undo.status.success(),
        "{}",
        String::from_utf8_lossy(&undo.stderr)
    );
    assert!(src.exists());
    assert_eq!(fs::read_to_string(&src).unwrap(), "DATA");
}

#[test]
fn cli_undo_refuses_to_race_with_running_instance_mutex() {
    use butler::instance::{mutex_name_for, SingleInstanceGuard};

    let s = Sandbox::new();
    let mut e = s.engine();
    let dl = e
        .cfg
        .folders
        .iter()
        .position(|f| f.name == "Downloads")
        .unwrap();
    let src = s.touch(&s.downloads, "guarded.zip", "SAFE");
    age(&src, 181);
    let _ = e.process(dl, &src, false);
    assert!(!src.exists());
    drop(e);

    // Hold the sandboxed mutex simulating a running Butler instance for this BUTLER_WIN_HOME.
    let mname = mutex_name_for(&s.app.dir, true);
    let guard = SingleInstanceGuard::acquire(&mname).expect("acquire sandbox mutex");

    let blocked = Command::new(bin())
        .env("BUTLER_WIN_HOME", &s.app.dir)
        .arg("--undo")
        .output()
        .unwrap();
    assert!(
        !blocked.status.success(),
        "--undo must fail while instance mutex is held"
    );
    let err = String::from_utf8_lossy(&blocked.stderr);
    assert!(err.contains("already running"), "unexpected stderr: {err}");
    assert!(!src.exists(), "file must remain untouched when blocked");

    // Once the running instance exits, --undo succeeds cleanly.
    drop(guard);
    let ok = Command::new(bin())
        .env("BUTLER_WIN_HOME", &s.app.dir)
        .arg("--undo")
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    assert!(src.exists());
    assert_eq!(fs::read_to_string(&src).unwrap(), "SAFE");
}
