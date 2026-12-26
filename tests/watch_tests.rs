//! Watcher tests: 3-hour Downloads cooldown, Desktop sweep isolation, missing/lost folders,
//! pause/resume, dry-run mode, and batch catch-up.
mod common;

use butler::journal::{BatchKind, Journal};
use butler::watcher::{retry_delay, Cmd, Msg, Status};
use common::{age, eventually, start, start_with, stop, wait_for, Running, Sandbox};
use std::fs;
use std::time::Duration;

fn missing_lists(r: &Running) -> Vec<Vec<String>> {
    let seen = r.2.lock().unwrap();
    seen.iter()
        .filter_map(|s| {
            if let Status::Watching { missing } = s {
                Some(missing.clone())
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn retry_delays_cap_at_five_minutes() {
    assert_eq!(
        [0, 1, 2, 9, 4_000_000_000].map(|n| retry_delay(n).as_secs()),
        [5, 10, 20, 300, 300]
    );
}

#[test]
fn downloads_cooldown_holds_recent_files_and_sweep_desktop_leaves_downloads_alone() {
    let s = Sandbox::new();
    let fresh = s.touch(&s.downloads, "just_finished.zip", "new");
    let almost = s.touch(&s.downloads, "almost.zip", "2h59m");
    age(&almost, 179);
    let ready = s.touch(&s.downloads, "ready.zip", "3h+");
    age(&ready, 181);
    s.touch(&s.desktop, "note.txt", "d");

    let (tx, h) = start(&s, 50);
    assert!(
        wait_for(&s.downloads.join("Archives/ready.zip"), 5),
        "3h+ download sorts normally"
    );
    assert!(fresh.exists(), "fresh download must wait 3h");
    assert!(almost.exists(), "2h59m download must wait until 3h");

    // Sweep Desktop Now only sweeps Desktop and never bypasses Downloads cooldown.
    tx.send(Msg::Cmd(Cmd::SweepDesktop)).unwrap();
    assert!(wait_for(
        &s.documents.join("Desktop Sweep/Docs/note.txt"),
        5
    ));
    std::thread::sleep(Duration::from_millis(300));
    assert!(fresh.exists());
    assert!(almost.exists());

    // Modifying a file resets its grace timer.
    fs::write(&almost, "updated").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(almost.exists());
    stop(tx, h);
}

#[test]
fn folder_missing_at_start_and_vanishing_folder_recover_automatically() {
    let s = Sandbox::new();
    fs::remove_dir(&s.downloads).unwrap();
    let r = start_with(&s, 50, |t| t.replace("grace_hours = 3", "grace_hours = 0"));
    eventually("Downloads is missing", || {
        missing_lists(&r)
            .last()
            .is_some_and(|m| *m == ["Downloads"])
    });

    fs::create_dir(&s.downloads).unwrap();
    s.touch(&s.downloads, "old.zip", "1");
    assert!(wait_for(&s.downloads.join("Archives/old.zip"), 12));
    eventually("nothing missing", || {
        missing_lists(&r).last().unwrap().is_empty()
    });

    fs::remove_dir_all(&s.downloads).unwrap();
    eventually("Downloads lost", || {
        missing_lists(&r)
            .last()
            .is_some_and(|m| *m == ["Downloads"])
    });
    fs::create_dir(&s.downloads).unwrap();
    s.touch(&s.downloads, "after.zip", "2");
    assert!(wait_for(&s.downloads.join("Archives/after.zip"), 12));
    stop(r.0, r.1);
}

#[test]
fn backlog_is_grouped_into_one_catchup_batch_and_paused_files_sort_on_resume() {
    let s = Sandbox::new();
    for n in ["a.zip", "b.png", "c.pdf", "d.mp4"] {
        let p = s.touch(&s.downloads, n, n);
        age(&p, 181);
    }
    let (tx, h) = start(&s, 50);
    for sorted in [
        "Archives/a.zip",
        "Images/b.png",
        "Documents/c.pdf",
        "Media/d.mp4",
    ] {
        assert!(wait_for(&s.downloads.join(sorted), 5));
    }
    stop(tx, h);
    let recent = Journal::open(&s.app).unwrap().recent(9);
    assert_eq!(recent.len(), 1);
    assert_eq!(
        (recent[0].kind, recent[0].moves.len()),
        (BatchKind::CatchUp, 4)
    );

    // Pause / resume test.
    let s2 = Sandbox::new();
    let (tx2, h2, _) = start_with(&s2, 50, |t| t.replace("grace_hours = 3", "grace_hours = 0"));
    tx2.send(Msg::Cmd(Cmd::Pause(None))).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let p = s2.touch(&s2.downloads, "paused.zip", "P");
    std::thread::sleep(Duration::from_millis(400));
    assert!(p.exists());
    tx2.send(Msg::Cmd(Cmd::Resume)).unwrap();
    assert!(wait_for(&s2.downloads.join("Archives/paused.zip"), 5));
    stop(tx2, h2);
}

#[test]
fn dry_run_mode_never_moves_files_even_after_cooldown_and_mode_toggle_works() {
    let s = Sandbox::new();
    let f = s.touch(&s.downloads, "waiting.zip", "DATA");
    age(&f, 181);
    let (tx, h, _) = start_with(&s, 50, |t| t.replace("dry_run = false", "dry_run = true"));
    std::thread::sleep(Duration::from_millis(400));
    assert!(f.exists(), "dry_run must keep file in place");
    assert!(!s.downloads.join("Archives/waiting.zip").exists());

    // Opt in to live sorting via Cmd::SetDryRun(false).
    tx.send(Msg::Cmd(Cmd::SetDryRun(false))).unwrap();
    assert!(wait_for(&s.downloads.join("Archives/waiting.zip"), 8));
    stop(tx, h);
}
