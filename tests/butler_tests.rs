//! Core synthetic Windows integration tests for Butler Public Edition.
//! Every test runs strictly inside an isolated %TEMP% directory.

mod common;

use butler::autostart;
use butler::config::{
    default_toml, default_toml_for_preset, set_dry_run_in_toml, system_protected_roots, Config,
    Preset,
};
use butler::engine::{Decision, Outcome, Pause};
use butler::instance::{mutex_name_for, SingleInstanceGuard, PRODUCTION_MUTEX};
use butler::mover::{self, numbered_name};
use butler::preview;
use butler::route::has_word;
use common::{age, idx, moved_to, start_with, stop, tp, wait_for, Sandbox};
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

// ------------------------------------------------------------ safe opt-in first run

#[test]
fn first_run_defaults_are_safe_preview_mode_with_opt_in_folders() {
    let s = Sandbox::new();
    let cfg =
        Config::parse_with_folders(&s.default_config_text(), &s.known(), Some(&s.app.dir)).unwrap();
    assert!(
        cfg.general.dry_run,
        "must default to Preview Mode (dry_run = true)"
    );
    assert!(!cfg.general.rescue_temp, "temp rescue must be opt-in");

    let dl = cfg.folders.iter().find(|f| f.name == "Downloads").unwrap();
    let dt = cfg.folders.iter().find(|f| f.name == "Desktop").unwrap();
    let doc = cfg.folders.iter().find(|f| f.name == "Documents").unwrap();

    assert!(dl.enabled && dl.grace_hours == 3.0 && !dl.recursive && dl.ignore_dirs);
    assert!(!dt.enabled && dt.grace_hours == 24.0 && !dt.recursive && dt.ignore_dirs);
    assert!(!doc.enabled && !doc.recursive && doc.ignore_dirs && !doc.allowlist.is_empty());

    // In Preview Mode, even an aged file in Downloads must NOT be moved.
    let mut e = s.engine_with(&s.default_config_text());
    let file = s.touch(&s.downloads, "report.pdf", "content");
    age(&file, 181);
    let dl_idx = idx(&e, "Downloads");
    match e.process(dl_idx, &file, false) {
        Outcome::DryRun { src, dst } => {
            assert_eq!(src, file);
            assert_eq!(dst, s.downloads.join("Documents/report.pdf"));
        }
        other => panic!("expected DryRun, got {other:?}"),
    }
    assert!(file.exists(), "DryRun must never move the file");
    assert!(
        !s.downloads.join("Documents").exists(),
        "DryRun must never create destination folders"
    );
    assert!(
        e.journal.recent(5).is_empty(),
        "DryRun must not write journal moves"
    );
}

#[test]
fn all_starter_presets_parse_cleanly_and_start_in_preview_mode() {
    let s = Sandbox::new();
    for preset in [Preset::Minimal, Preset::Standard, Preset::Organized] {
        let raw = default_toml(preset);
        assert!(
            raw.contains("{DOWNLOADS}"),
            "starter template must use portable tokens"
        );
        let parsed =
            Config::parse_with_folders(&raw, &s.known(), Some(&s.app.dir)).expect("preset parses");
        assert!(
            parsed.general.dry_run,
            "{preset:?} must start in Preview Mode"
        );
        let dl = parsed
            .folders
            .iter()
            .find(|f| f.name == "Downloads")
            .unwrap();
        assert_eq!(
            dl.grace_hours, 3.0,
            "{preset:?} must preserve 3h Downloads cooldown"
        );

        let sub = default_toml_for_preset(preset, &s.downloads, &s.desktop, &s.documents);
        let parsed_sub = Config::parse_with_folders(&sub, &s.known(), Some(&s.app.dir)).unwrap();
        assert_eq!(parsed_sub.folders[0].path, s.downloads);
    }
}

#[test]
fn set_dry_run_in_toml_preserves_comments_and_other_sections() {
    let input = "# Top comment\r\n[general]\r\ndry_run = true   # keep this note\r\ndebounce_ms = 1000\r\n\r\n[[folders]]\r\nname = \"Downloads\"\r\n";
    let live = set_dry_run_in_toml(input, false);
    assert!(live.contains("dry_run = false  # keep this note"));
    assert!(live.contains("# Top comment"));
    assert!(live.contains("debounce_ms = 1000"));
    assert!(live.contains("\r\n"), "preserves CRLF");

    let back = set_dry_run_in_toml(&live, true);
    assert!(back.contains("dry_run = true  # keep this note"));

    let missing_key = "[general]\ndebounce_ms = 500\n";
    assert_eq!(
        set_dry_run_in_toml(missing_key, false),
        "[general]\ndry_run = false\ndebounce_ms = 500\n"
    );

    let missing_section = "[[folders]]\nname = \"X\"\n";
    assert!(set_dry_run_in_toml(missing_section, true).starts_with("[general]\ndry_run = true\n"));
}

// ------------------------------------------------------------ partial / in-flight & lock shields

#[test]
fn partial_downloads_and_hard_shields_survive_emptied_config_and_competing_rules() {
    use std::os::windows::fs::OpenOptionsExt;
    let s = Sandbox::new();
    let trap = s.downloads.join("Trap");
    let mut text = s.live_config_text().replace(
        "ignore_extensions = [\"crdownload\", \"part\", \"tmp\", \"temp\", \"opdownload\", \"download\", \"partial\", \"filepart\", \"aria2\", \"bc!\", \"ut!\", \"!qb\"]",
        "ignore_extensions = []",
    );
    text = text.replace(
        "[folders.routes]\nImages",
        "[folders.routes]\nTrap       = [\"tmp\", \"temp\", \"crdownload\", \"part\", \"download\", \"partial\", \"filepart\", \"aria2\", \"lnk\", \"url\"]\nImages",
    );
    text.push_str(&format!(
        "\n[[rules]]\nname = \"CatchTemp\"\nkeywords = [\"temp\", \"unconfirmed\"]\ndest = \"{}\"\n",
        tp(&trap)
    ));
    let mut e = s.engine_with(&text);
    let dl = idx(&e, "Downloads");

    for name in [
        "temp_download.tmp",
        "file.temp",
        "movie.mp4.crdownload",
        "archive.zip.part",
        "bundle.download",
        "chunk.partial",
        "upload.filepart",
        "iso.aria2",
        "torrent.bc!",
        "clip.ut!",
        "data.!qb",
        "Unconfirmed 12345.crdownload",
        "Unconfirmed 12345.mp4",
        "unconfirmed_temp.MP4",
        "shortcut.lnk",
        "bookmark.url",
        "video.tmp. ",
    ] {
        let p = s.touch(&s.downloads, name, "in-flight");
        age(&p, 181);
        let o = e.process(dl, &p, false);
        assert!(matches!(o, Outcome::Ignored(_)), "{name}: {o:?}");
        assert!(p.exists(), "{name} must never move");
    }
    assert!(!trap.exists(), "Trap destination must never be created");

    // Shared-write handle simulating an active browser/sync download.
    let active = s.touch(&s.downloads, "final_clip.mp4", "partial");
    age(&active, 181);
    let handle = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0x1 | 0x2 | 0x4)
        .open(&active)
        .unwrap();
    assert_eq!(e.process(dl, &active, false), Outcome::Locked);
    assert!(active.exists());

    drop(handle);
    assert_eq!(
        moved_to(&e.process(dl, &active, false)),
        s.downloads.join("Media/final_clip.mp4")
    );
}

#[test]
fn locked_file_is_skipped_then_moved_once_released() {
    use std::os::windows::fs::OpenOptionsExt;
    let s = Sandbox::new();
    let mut e = s.engine();
    let dl = idx(&e, "Downloads");
    let p = s.touch(&s.downloads, "archive.zip", "zipdata");
    age(&p, 181);
    let handle = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&p)
        .unwrap();
    assert_eq!(e.process(dl, &p, false), Outcome::Locked);
    drop(handle);
    assert_eq!(
        moved_to(&e.process(dl, &p, false)),
        s.downloads.join("Archives/archive.zip")
    );
}

#[test]
fn paused_engine_moves_nothing_until_expired() {
    let s = Sandbox::new();
    let mut e = s.engine();
    let dl = idx(&e, "Downloads");
    let p = s.touch(&s.downloads, "a.zip", "x");
    age(&p, 181);
    e.set_pause(Pause::Forever);
    assert_eq!(e.process(dl, &p, false), Outcome::Paused);
    e.set_pause(Pause::Until(Instant::now() - Duration::from_secs(1)));
    assert!(matches!(e.process(dl, &p, false), Outcome::Moved { .. }));
}

// ------------------------------------------------------------ collisions & undo

#[test]
fn numbered_name_formats() {
    assert_eq!(numbered_name("file.ext", 0), "file.ext");
    assert_eq!(numbered_name("file.ext", 1), "file (1).ext");
    assert_eq!(numbered_name("archive.tar.gz", 2), "archive.tar (2).gz");
    assert_eq!(numbered_name("README", 1), "README (1)");
}

#[test]
fn collisions_and_concurrent_bursts_never_overwrite() {
    use std::sync::{Arc, Barrier};
    let s = Sandbox::new();
    let mut e = s.engine();
    let dl = idx(&e, "Downloads");
    let images = s.downloads.join("Images");
    fs::create_dir_all(&images).unwrap();
    fs::write(images.join("photo.jpg"), "ORIGINAL").unwrap();

    let p = s.touch(&s.downloads, "photo.jpg", "SECOND");
    age(&p, 181);
    assert_eq!(
        moved_to(&e.process(dl, &p, false)),
        images.join("photo (1).jpg")
    );
    let p = s.touch(&s.downloads, "photo.jpg", "THIRD");
    age(&p, 181);
    assert_eq!(
        moved_to(&e.process(dl, &p, false)),
        images.join("photo (2).jpg")
    );
    assert_eq!(
        fs::read_to_string(images.join("photo.jpg")).unwrap(),
        "ORIGINAL"
    );

    // 8-thread concurrent burst.
    let dest = s.root.join("burst_dest");
    fs::create_dir_all(&dest).unwrap();
    let n = 8usize;
    let barrier = Arc::new(Barrier::new(n));
    let mut handles = Vec::new();
    for i in 0..n {
        let dir = s.root.join(format!("src_{i}"));
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("burst.txt");
        fs::write(&src, format!("payload-{i}")).unwrap();
        let b = barrier.clone();
        let d = dest.clone();
        handles.push(std::thread::spawn(move || {
            b.wait();
            mover::move_no_overwrite(&src, &d).unwrap()
        }));
    }
    let mut payloads: Vec<String> = handles
        .into_iter()
        .map(|h| fs::read_to_string(h.join().unwrap()).unwrap())
        .collect();
    payloads.sort();
    let expected: Vec<String> = (0..n).map(|i| format!("payload-{i}")).collect();
    assert_eq!(payloads, expected);
}

#[test]
fn undo_lifo_no_overwrite_and_leave_alone() {
    let s = Sandbox::new();
    let mut e = s.engine();
    let dl = idx(&e, "Downloads");
    let a = s.touch(&s.downloads, "a.zip", "A");
    let b = s.touch(&s.downloads, "b.pdf", "B");
    age(&a, 181);
    age(&b, 181);
    let _ = moved_to(&e.process(dl, &a, false));
    let b_dst = moved_to(&e.process(dl, &b, false));

    // Reuse source name — undo must refuse to overwrite.
    fs::write(&b, "NEW-B").unwrap();
    let err = e.undo_last().unwrap_err();
    assert!(err.contains("already exists"), "{err}");
    assert_eq!(fs::read_to_string(&b).unwrap(), "NEW-B");
    assert_eq!(fs::read_to_string(&b_dst).unwrap(), "B");

    // Next undo skips blocked b and restores a cleanly.
    assert_eq!(
        e.undo_last().unwrap().restored.as_slice(),
        std::slice::from_ref(&a)
    );
    assert_eq!(fs::read_to_string(&a).unwrap(), "A");
    // Restored file is left alone and not re-sorted.
    assert!(matches!(e.process(dl, &a, false), Outcome::Ignored(_)));
}

#[test]
fn undo_of_a_sweep_restores_every_file() {
    let s = Sandbox::new();
    let mut e = s.engine();
    let taken = s.documents.join("Desktop Sweep/Images");
    fs::create_dir_all(&taken).unwrap();
    fs::write(taken.join("a.png"), "EXISTING").unwrap();
    let files = ["a.png", "b.png", "c.pdf"].map(|n| s.touch(&s.desktop, n, n));
    e.sweep_grace_folder("Desktop");
    assert!(files.iter().all(|f| !f.exists()));
    assert_eq!(e.undo_last().unwrap().restored.len(), 3);
    assert_eq!(fs::read_to_string(taken.join("a.png")).unwrap(), "EXISTING");
}

// ------------------------------------------------------------ general-purpose routing

#[test]
fn custom_rules_match_whole_words_and_win_over_profiles_and_defaults() {
    let s = Sandbox::new();
    let text = format!(
        "{}\n\
         [[rules]]\nname = \"Invoices\"\nfolders = [\"Downloads\"]\nkeywords = [\"invoice\", \"receipt\"]\nextensions = [\"pdf\"]\ndest = \"{{DOCUMENTS}}/Finance/Invoices\"\n\n\
         [[profiles]]\nname = \"Research\"\nroot = \"{{DOCUMENTS}}/Research\"\n[profiles.routes]\nPapers = [\"pdf\"]\nData = [\"csv\"]\n",
        s.live_config_text()
    );
    let mut e = s.engine_with(&text);
    let dl = idx(&e, "Downloads");
    e.set_active_profile(Some("research")).unwrap();
    assert_eq!(e.active_profile(), Some("Research"));

    // Whole-word match triggers custom rule even while Research profile is active.
    assert!(has_word("march_invoice_2026.pdf", "invoice"));
    assert!(!has_word("reinvoiced.pdf", "invoice"));

    let inv = s.touch(&s.downloads, "march_invoice_2026.pdf", "inv");
    age(&inv, 181);
    assert_eq!(
        moved_to(&e.process(dl, &inv, false)),
        s.documents.join("Finance/Invoices/march_invoice_2026.pdf")
    );

    // Non-matching PDF goes to active Focus Profile.
    let paper = s.touch(&s.downloads, "reinvoiced_paper.pdf", "p");
    age(&paper, 181);
    assert_eq!(
        moved_to(&e.process(dl, &paper, false)),
        s.documents.join("Research/Papers/reinvoiced_paper.pdf")
    );

    // Clearing profile returns to standard Downloads routes.
    e.set_active_profile(None).unwrap();
    let other = s.touch(&s.downloads, "notes.pdf", "n");
    age(&other, 181);
    assert_eq!(
        moved_to(&e.process(dl, &other, false)),
        s.downloads.join("Documents/notes.pdf")
    );
    assert!(e.set_active_profile(Some("Unknown")).is_err());
}

#[test]
fn date_subfolders_bucket_files_by_year_and_year_month() {
    let s = Sandbox::new();
    let ym_text = s.live_config_text().replace(
        "date_subfolders = \"none\"",
        "date_subfolders = \"year-month\"",
    );
    let mut e = s.engine_with(&ym_text);
    let dl = idx(&e, "Downloads");
    let p = s.touch(&s.downloads, "photo.png", "img");
    age(&p, 181);
    let expected_bucket =
        chrono::DateTime::<chrono::Local>::from(fs::metadata(&p).unwrap().modified().unwrap())
            .format("%Y-%m")
            .to_string();
    assert_eq!(
        moved_to(&e.process(dl, &p, false)),
        s.downloads
            .join("Images")
            .join(expected_bucket)
            .join("photo.png")
    );

    let y_text = s
        .live_config_text()
        .replace("date_subfolders = \"none\"", "date_subfolders = \"year\"");
    let mut e2 = s.engine_with(&y_text);
    let p2 = s.touch(&s.downloads, "photo2.png", "img");
    age(&p2, 181);
    let expected_year =
        chrono::DateTime::<chrono::Local>::from(fs::metadata(&p2).unwrap().modified().unwrap())
            .format("%Y")
            .to_string();
    assert_eq!(
        moved_to(&e2.process(dl, &p2, false)),
        s.downloads
            .join("Images")
            .join(expected_year)
            .join("photo2.png")
    );
}

// ------------------------------------------------------------ Desktop / Documents / protections

#[test]
fn desktop_shortcuts_and_directories_are_ignored_and_documents_uses_allowlist() {
    let s = Sandbox::new();
    let mut e = s.engine();
    let lnk = s.touch(&s.desktop, "App.lnk", "l");
    let url = s.touch(&s.desktop, "Site.url", "u");
    let ini = s.touch(&s.desktop, "desktop.ini", "i");
    let dir = s.desktop.join("Folder.pdf");
    fs::create_dir_all(&dir).unwrap();
    let nested = s.touch(&dir, "inside.pdf", "x");
    let loose = s.touch(&s.desktop, "shot.png", "p");

    e.sweep_grace_folder("Desktop");
    assert!(!loose.exists());
    assert!(s.documents.join("Desktop Sweep/Images/shot.png").exists());
    for kept in [&lnk, &url, &ini, &nested] {
        assert!(kept.exists(), "{} must stay", kept.display());
    }

    let doc = idx(&e, "Documents");
    for ignored in [
        "settings.ini",
        "save.dat",
        "config.json",
        "clip.mp4",
        "~$draft.docx",
    ] {
        let p = s.touch(&s.documents, ignored, "x");
        assert!(
            matches!(e.process(doc, &p, false), Outcome::Ignored(_)),
            "{ignored}"
        );
    }
    let pdf = s.touch(&s.documents, "brief.pdf", "x");
    assert_eq!(
        moved_to(&e.process(doc, &pdf, false)),
        s.documents.join("PDFs/brief.pdf")
    );
}

#[test]
fn system_roots_bare_drives_app_dir_and_protected_roots_are_rejected() {
    let s = Sandbox::new();
    let base = s.live_config_text();
    let dl_line = format!("path = \"{}\"", tp(&s.downloads));

    // Bare drive root rejected.
    let drive = base.replace(&dl_line, "path = \"C:/\"");
    assert!(Config::parse_with_folders(&drive, &s.known(), Some(&s.app.dir)).is_err());

    // Windows system directory rejected.
    if let Some(sys) = system_protected_roots().first() {
        let sys_cfg = base.replace(&dl_line, &format!("path = \"{}\"", tp(sys)));
        assert!(Config::parse_with_folders(&sys_cfg, &s.known(), Some(&s.app.dir)).is_err());
    }

    // Butler's own state directory rejected.
    let self_cfg = base.replace(&dl_line, &format!("path = \"{}\"", tp(&s.app.dir)));
    assert!(Config::parse_with_folders(&self_cfg, &s.known(), Some(&s.app.dir)).is_err());

    // Configured protected root (and parent/child overlap) rejected.
    let inside = base.replace(&dl_line, &format!("path = \"{}/Sub\"", tp(&s.vault)));
    assert!(Config::parse_with_folders(&inside, &s.known(), Some(&s.app.dir)).is_err());
    let parent = base.replace(&dl_line, &format!("path = \"{}\"", tp(&s.root)));
    assert!(Config::parse_with_folders(&parent, &s.known(), Some(&s.app.dir)).is_err());

    // Recursive or directory-moving configs rejected.
    assert!(Config::parse_with_folders(
        &base.replacen("recursive = false", "recursive = true", 1),
        &s.known(),
        Some(&s.app.dir)
    )
    .is_err());
    assert!(Config::parse_with_folders(
        &base.replacen("ignore_dirs = true", "ignore_dirs = false", 1),
        &s.known(),
        Some(&s.app.dir)
    )
    .is_err());

    // Engine and mover refuse protected files directly.
    let e = s.engine();
    let vf = s.touch(&s.vault, "keep.mp4", "x");
    assert_eq!(e.folder_for(&vf), None);
    assert!(matches!(e.classify(0, &vf), Decision::Ignore(_)));
    let err =
        mover::move_forward(&vf, &s.root.join("out"), std::slice::from_ref(&s.vault)).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
}

// ------------------------------------------------------------ preview, autostart, mutex, hot reload

#[test]
fn preview_report_shows_ready_cooldown_locked_and_disabled_folders() {
    use std::os::windows::fs::OpenOptionsExt;
    let s = Sandbox::new();
    let ready = s.touch(&s.downloads, "ready.zip", "1");
    age(&ready, 181);
    let _waiting = s.touch(&s.downloads, "fresh.pdf", "2");
    let locked = s.touch(&s.downloads, "busy.png", "3");
    age(&locked, 181);
    let _guard = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&locked)
        .unwrap();

    let e = s.engine_with(&s.default_config_text());
    let report = preview::build_report(&e, SystemTime::now());
    assert!(report.dry_run);
    assert_eq!(report.total_would_move(), 1);
    assert_eq!(report.total_cooldown(), 1);
    assert_eq!(report.total_locked(), 1);
    let txt = preview::format_report(&report);
    assert!(txt.contains("PREVIEW (DRY RUN"));
    assert!(txt.contains("DISABLED (opt-in)"));
    assert!(txt.contains("ready.zip"));
    assert!(txt.contains("fresh.pdf"));
    assert!(txt.contains("busy.png"));
}

#[test]
fn autostart_formats_quoted_path_and_refuses_registry_in_sandbox_mode() {
    assert_eq!(
        autostart::format_run_value(Path::new(r"C:\Program Files\Butler\butler.exe")),
        "\"C:\\Program Files\\Butler\\butler.exe\""
    );
    assert!(!autostart::is_enabled(true));
    assert!(autostart::set_enabled(Path::new(r"C:\Fake\butler.exe"), true, true).is_err());
    assert!(autostart::set_enabled(Path::new(r"C:\Fake\butler.exe"), false, true).is_err());
}

#[test]
fn mutex_isolates_sandboxes_and_cleans_up_on_drop() {
    assert_eq!(mutex_name_for(Path::new(r"C:\A"), false), PRODUCTION_MUTEX);
    let m1 = mutex_name_for(Path::new(r"C:\Temp\SandboxA"), true);
    let m2 = mutex_name_for(Path::new(r"C:\Temp\SandboxB"), true);
    assert_ne!(m1, PRODUCTION_MUTEX);
    assert_ne!(m1, m2);

    let name = format!(
        "Local\\ButlerPubTest_{}_{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let g1 = SingleInstanceGuard::acquire(&name).expect("first acquire");
    assert!(SingleInstanceGuard::acquire(&name).is_none());
    drop(g1);
    assert!(SingleInstanceGuard::acquire(&name).is_some());
}

#[test]
fn watcher_waits_for_stability_and_handles_bom_invalid_and_deleted_rules() {
    use butler::watcher::{Cmd, Msg, Status};
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;

    let s = Sandbox::new();
    let (tx, h, seen) = start_with(&s, 150, |t| {
        format!(
            "\u{FEFF}{}",
            t.replace("grace_hours = 3", "grace_hours = 0")
        )
    });

    // Growing file with shared-write handle stays put until unlocked.
    let clip = s.downloads.join("growing.mp4");
    let mut f = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .share_mode(0x1 | 0x2)
        .open(&clip)
        .unwrap();
    f.write_all(b"part1").unwrap();
    f.flush().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(clip.exists());
    f.write_all(b"-part2").unwrap();
    f.flush().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(clip.exists());
    drop(f);
    assert!(wait_for(&s.downloads.join("Media/growing.mp4"), 10));
    assert_eq!(
        fs::read_to_string(s.downloads.join("Media/growing.mp4")).unwrap(),
        "part1-part2"
    );

    // Invalid TOML keeps previous config.
    fs::write(&s.app.rules, "[[folders]\nbroken").unwrap();
    tx.send(Msg::Cmd(Cmd::Reload)).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(seen
        .lock()
        .unwrap()
        .iter()
        .any(|st| matches!(st, Status::Info(m) if m.contains("keeping previous config"))));

    // Deleting rules.toml during reload does NOT recreate defaults.
    fs::remove_file(&s.app.rules).unwrap();
    tx.send(Msg::Cmd(Cmd::Reload)).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(!s.app.rules.exists());

    stop(tx, h);
}
