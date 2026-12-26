//! Synthetic isolation checks; never query or change the real startup key.
use butler::autostart::{self, RunKeyStore};
use butler::config::{AppPaths, Config};
use butler::identity::{STARTUP_VALUE_NAME, STATE_DIR_NAME, STATE_HOME_ENV};
use butler::instance::{mutex_name_for, PRODUCTION_MUTEX};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

#[test]
fn public_state_never_imports_legacy_configuration_or_journal() {
    let tmp = tempfile::tempdir().unwrap();
    let legacy = tmp.path().join("Butler");
    fs::create_dir(&legacy).unwrap();
    fs::write(legacy.join("rules.toml"), b"personal config sentinel").unwrap();
    fs::write(legacy.join("journal.jsonl"), b"personal journal sentinel").unwrap();
    let public = AppPaths::resolve_in_root(tmp.path(), None).unwrap();
    assert_eq!(public.dir, tmp.path().join(STATE_DIR_NAME));
    assert_eq!(STATE_HOME_ENV, "BUTLER_WIN_HOME");
    assert!(!public.is_sandboxed);
    assert!(!public.rules.exists());
    assert!(!public.journal.exists());
    assert!(AppPaths::resolve_in_root(tmp.path(), Some(&legacy)).is_err());
    assert!(AppPaths::resolve_in_root(tmp.path(), Some(&legacy.join("nested"))).is_err());
    assert!(AppPaths::resolve_in_root(tmp.path(), Some(tmp.path())).is_err());
    assert!(AppPaths::resolve_in_root(tmp.path(), Some(&public.dir)).is_err());

    let sandbox = tmp.path().join("test-state");
    let paths = AppPaths::resolve_in_root(tmp.path(), Some(&sandbox)).unwrap();
    assert!(paths.is_sandboxed);
    let (cfg, first) = Config::load_or_create_with_flag(&paths).unwrap();
    assert!(first && cfg.general.dry_run && !cfg.general.rescue_temp);
    let dl = cfg.folders.iter().find(|f| f.name == "Downloads").unwrap();
    assert_eq!(
        dl.path,
        tmp.path().join("test-state.fixtures").join("Downloads")
    );
    assert!(dl.enabled && dl.grace_hours == 3.0);
    assert!(cfg
        .folders
        .iter()
        .all(|f| f.path.starts_with(paths.sandbox_folder_root())));
    assert_eq!(
        fs::read(legacy.join("rules.toml")).unwrap(),
        b"personal config sentinel"
    );
    assert_eq!(
        fs::read(legacy.join("journal.jsonl")).unwrap(),
        b"personal journal sentinel"
    );
}

#[derive(Default)]
struct MockRegistry(HashMap<String, String>);
impl RunKeyStore for MockRegistry {
    fn read_value(&self) -> Result<Option<String>, String> {
        Ok(self.0.get(STARTUP_VALUE_NAME).cloned())
    }
    fn write_value(&mut self, value: &str) -> Result<(), String> {
        self.0.insert(STARTUP_VALUE_NAME.into(), value.into());
        Ok(())
    }
    fn delete_value(&mut self) -> Result<(), String> {
        self.0.remove(STARTUP_VALUE_NAME);
        Ok(())
    }
}

#[test]
fn startup_and_mutex_names_are_distinct_from_legacy() {
    let path = Path::new(r"C:\SyntheticApps\ButlerWin\butler.exe");
    let mut registry = MockRegistry::default();
    registry
        .0
        .insert("Butler".into(), "legacy command sentinel".into());
    assert_eq!(STARTUP_VALUE_NAME, "ButlerWin");
    autostart::set_enabled_with(&mut registry, path, true, false).unwrap();
    assert!(registry.0.contains_key(STARTUP_VALUE_NAME));
    assert_eq!(registry.0["Butler"], "legacy command sentinel");
    assert!(autostart::set_enabled_with(&mut registry, path, false, true).is_err());
    assert!(registry.0.contains_key(STARTUP_VALUE_NAME));
    autostart::set_enabled_with(&mut registry, path, false, false).unwrap();
    assert!(!registry.0.contains_key(STARTUP_VALUE_NAME));
    assert_eq!(registry.0["Butler"], "legacy command sentinel");

    assert_eq!(mutex_name_for(path, false), PRODUCTION_MUTEX);
    assert_ne!(PRODUCTION_MUTEX, r"Local\ButlerFileOrganizerSingleInstance");
    assert!(mutex_name_for(path, true).starts_with(r"Local\ButlerWinFileOrganizerSandbox_"));
}

#[test]
fn new_cli_override_does_not_touch_older_override_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let legacy = tmp.path().join("legacy-state");
    let public = tmp.path().join("public-state");
    fs::create_dir(&legacy).unwrap();
    fs::write(legacy.join("rules.toml"), b"do not overwrite").unwrap();
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_butler"))
        .env("BUTLER_HOME", &legacy)
        .env(STATE_HOME_ENV, &public)
        .arg("--init")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(public.join("rules.toml").exists());
    assert_eq!(
        fs::read(legacy.join("rules.toml")).unwrap(),
        b"do not overwrite"
    );
}
