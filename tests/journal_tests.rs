//! Crash-safe write-ahead journal tests.
mod common;

use butler::journal::{BatchKind, Journal};
use butler::mover::part_path;
use common::Sandbox;
use std::fs;
use std::io::Write;
use std::path::Path;

fn sort(j: &mut Journal, src: &Path, dst_dir: &Path) -> std::path::PathBuf {
    let b = j.begin(BatchKind::Single);
    let dst = j.move_file(b, src, dst_dir, &[]).unwrap();
    j.finish(b).unwrap();
    dst
}

#[test]
fn crash_recovery_resolves_intent_lines_and_discards_stale_parts() {
    let s = Sandbox::new();
    let out = s.root.join("sorted");
    fs::create_dir_all(&out).unwrap();

    // Case 1: intent written, file already moved to dst before crash -> recoverable undo.
    let moved_src = s.downloads.join("done.zip");
    let moved_dst = out.join("done.zip");
    fs::write(&moved_dst, "DATA").unwrap();

    // Case 2: intent written, src still in place + stale .butler.part -> treated as failed, part discarded.
    let stuck_src = s.touch(&s.downloads, "stuck.zip", "STILL-HERE");
    let stuck_dst = out.join("stuck.zip");
    fs::write(part_path(&stuck_dst), "PARTIAL").unwrap();

    fs::create_dir_all(&s.app.dir).unwrap();
    let mut f = fs::File::create(&s.app.journal).unwrap();
    let mut line = |v: serde_json::Value| writeln!(f, "{v}").unwrap();
    line(
        serde_json::json!({"ev":"begin","id":1,"time":"2026-12-01T12:00:00+00:00","kind":"Single"}),
    );
    line(serde_json::json!({"ev":"intent","id":1,"src":moved_src,"dst":moved_dst}));
    line(
        serde_json::json!({"ev":"begin","id":2,"time":"2026-12-01T12:01:00+00:00","kind":"Single"}),
    );
    line(serde_json::json!({"ev":"intent","id":2,"src":stuck_src,"dst":stuck_dst}));
    drop(f);

    let mut j = Journal::open(&s.app).unwrap();
    assert!(
        !part_path(&stuck_dst).exists(),
        "stale .butler.part must be cleaned up"
    );
    assert!(stuck_src.exists());
    let recent = j.recent(10);
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].moves[0].dst, moved_dst);
    assert_eq!(j.undo_last().unwrap().restored, vec![moved_src]);
}

#[test]
fn corrupt_tail_and_legacy_undo_import_work_cleanly() {
    let s = Sandbox::new();
    let one = s.touch(&s.downloads, "one.zip", "ONE");
    sort(
        &mut Journal::open(&s.app).unwrap(),
        &one,
        &s.root.join("sorted"),
    );

    // Corrupt trailing line without newline.
    let mut f = fs::OpenOptions::new()
        .append(true)
        .open(&s.app.journal)
        .unwrap();
    f.write_all(b"\xff\xfeINVALID\n{not json\n{\"ev\":\"begin\",\"trunc")
        .unwrap();
    drop(f);

    // Write legacy undo.jsonl for one-time import.
    let leg_src = s.downloads.join("legacy.pdf");
    let leg_dst = s.root.join("sorted/legacy.pdf");
    fs::write(&leg_dst, "LEGACY").unwrap();
    fs::write(
        &s.app.undo,
        format!(
            "{}\n",
            serde_json::json!({"timestamp":"2026-12-01T00:00:00+00:00","src":leg_src,"dst":leg_dst})
        ),
    )
    .unwrap();

    let mut j = Journal::open(&s.app).unwrap();
    assert!(
        !s.app.undo.exists(),
        "legacy undo.jsonl should be renamed after import"
    );
    assert!(s.app.dir.join("undo.jsonl.imported").exists());
    let two = s.touch(&s.downloads, "two.zip", "TWO");
    sort(&mut j, &two, &s.root.join("sorted"));
    assert_eq!(j.recent(10).len(), 3);
}

#[test]
fn undo_missing_parent_keeps_file_and_journal_entry() {
    let s = Sandbox::new();
    let mut j = Journal::open(&s.app).unwrap();
    let gone = s.root.join("vanished");
    fs::create_dir(&gone).unwrap();
    let src = s.touch(&gone, "keep.zip", "SAFE");
    let dst = sort(&mut j, &src, &s.root.join("sorted"));
    fs::remove_dir(&gone).unwrap();

    let err = j.undo_last().unwrap_err();
    assert!(err.contains("no longer exists"), "{err}");
    assert_eq!(fs::read_to_string(&dst).unwrap(), "SAFE");
    assert_eq!(j.recent(5).len(), 1);
}
