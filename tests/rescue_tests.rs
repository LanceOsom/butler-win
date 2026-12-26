//! Opt-in temp-folder download rescue tests (`ZoneId=3`, >1h old, non-executable).
mod common;

use butler::rescue;
use common::{age, Sandbox};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

fn mark_web(p: &Path, zone: &str) {
    let mut stream = p.as_os_str().to_os_string();
    stream.push(":Zone.Identifier");
    fs::write(
        PathBuf::from(stream),
        format!("[ZoneTransfer]\r\nZoneId={zone}\r\n"),
    )
    .unwrap();
}

#[test]
fn finds_only_old_unlocked_non_executable_web_downloads() {
    let s = Sandbox::new();
    let temp = &s.app.temp;
    fs::create_dir_all(temp).unwrap();

    let ok = s.touch(temp, "video.mp4", "v");
    mark_web(&ok, "3");
    age(&ok, 61);

    let fresh = s.touch(temp, "fresh.mp4", "v");
    mark_web(&fresh, "3");

    let exe = s.touch(temp, "setup.exe", "e");
    mark_web(&exe, "3");
    age(&exe, 61);

    let local = s.touch(temp, "local.pdf", "p");
    age(&local, 61);

    let part = s.touch(temp, "half.mp4.crdownload", "x");
    mark_web(&part, "3");
    age(&part, 61);

    assert_eq!(rescue::find(temp, SystemTime::now()), vec![ok.clone()]);

    // In Preview Mode, rescue_temp() must do nothing.
    let mut dry_e = s.engine_with(&s.default_config_text());
    assert_eq!(dry_e.rescue_temp().unwrap(), 0);
    assert!(ok.exists());

    // In Live Mode, rescue_temp() moves it to Downloads and supports Undo.
    let mut live_e = s.engine();
    assert_eq!(live_e.rescue_temp().unwrap(), 1);
    assert!(s.downloads.join("video.mp4").exists());
    assert_eq!(live_e.undo_last().unwrap().restored, vec![ok]);
}
