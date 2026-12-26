//! Mover safety tests: cross-volume staging, read-only handling, traversal guards.
mod common;

use butler::mover::{copy_move, part_path, probe, validate_single_name};
use common::Sandbox;
use std::fs;
use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
use std::time::{Duration, SystemTime};

#[test]
fn copy_move_preserves_times_and_readonly_flag_and_never_overwrites() {
    let s = Sandbox::new();
    let old = SystemTime::now() - Duration::from_secs(7200);
    let src = s.touch(&s.downloads, "clip.mp4", "video-bytes");
    {
        let f = fs::OpenOptions::new().write(true).open(&src).unwrap();
        f.set_times(fs::FileTimes::new().set_created(old).set_modified(old))
            .unwrap();
    }
    let mut perm = fs::metadata(&src).unwrap().permissions();
    perm.set_readonly(true);
    fs::set_permissions(&src, perm).unwrap();

    let dst = s.root.join("out.mp4");
    assert!(copy_move(&src, &dst).unwrap());
    assert!(!src.exists());
    assert!(!part_path(&dst).exists());
    assert_eq!(fs::read_to_string(&dst).unwrap(), "video-bytes");
    let meta = fs::metadata(&dst).unwrap();
    assert!(meta.permissions().readonly());
    assert!(
        meta.modified()
            .unwrap()
            .duration_since(old)
            .unwrap_or_default()
            < Duration::from_secs(2)
    );

    // Existing destination is never overwritten.
    let src2 = s.touch(&s.downloads, "clip2.mp4", "second");
    assert!(!copy_move(&src2, &dst).unwrap());
    assert!(src2.exists());
    assert_eq!(fs::read_to_string(&dst).unwrap(), "video-bytes");
}

#[test]
fn copy_move_refuses_file_open_for_writing() {
    let s = Sandbox::new();
    let src = s.touch(&s.downloads, "open.mp4", "half");
    let _writer = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0x7)
        .open(&src)
        .unwrap();
    let dst = s.root.join("open.mp4");
    assert!(copy_move(&src, &dst).is_err());
    assert!(src.exists() && !dst.exists() && !part_path(&dst).exists());
}

#[test]
fn probe_detects_active_handle_and_validate_single_name_rejects_traversal() {
    let s = Sandbox::new();
    let f = s.touch(&s.downloads, "busy.zip", "data");
    let handle = fs::OpenOptions::new()
        .read(true)
        .share_mode(0x7)
        .open(&f)
        .unwrap();
    assert!(probe(&f).is_err());
    drop(handle);
    assert!(probe(&f).is_ok());

    for bad in ["", ".", "..", "a/b", r"a\b"] {
        assert!(validate_single_name(bad).is_err(), "{bad:?}");
    }
    assert!(validate_single_name("report.pdf").is_ok());
}
