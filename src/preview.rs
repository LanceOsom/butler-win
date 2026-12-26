//! Read-only sorting preview report. Never moves files or modifies the journal.

use crate::config::Mode;
use crate::engine::{list_files, Decision, Engine};
use crate::mover;
use std::fmt::Write;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

#[derive(Debug, Clone)]
pub enum FolderState {
    Enabled,
    Disabled,
    Missing,
}

#[derive(Debug, Clone)]
pub enum PreviewItem {
    WouldMove {
        src: PathBuf,
        dst: PathBuf,
    },
    Cooldown {
        src: PathBuf,
        dst: PathBuf,
        remaining: Duration,
    },
    Locked {
        src: PathBuf,
    },
    NoRoute {
        src: PathBuf,
    },
    Ignored {
        src: PathBuf,
        reason: String,
    },
}

#[derive(Debug, Clone)]
pub struct FolderPreview {
    pub name: String,
    pub path: PathBuf,
    pub state: FolderState,
    pub mode: Mode,
    pub grace_hours: f64,
    pub items: Vec<PreviewItem>,
}

#[derive(Debug, Clone)]
pub struct PreviewReport {
    pub dry_run: bool,
    pub active_profile: Option<String>,
    pub folders: Vec<FolderPreview>,
}

impl PreviewReport {
    pub fn total_would_move(&self) -> usize {
        self.folders
            .iter()
            .flat_map(|f| &f.items)
            .filter(|i| matches!(i, PreviewItem::WouldMove { .. }))
            .count()
    }

    pub fn total_cooldown(&self) -> usize {
        self.folders
            .iter()
            .flat_map(|f| &f.items)
            .filter(|i| matches!(i, PreviewItem::Cooldown { .. }))
            .count()
    }

    pub fn total_locked(&self) -> usize {
        self.folders
            .iter()
            .flat_map(|f| &f.items)
            .filter(|i| matches!(i, PreviewItem::Locked { .. }))
            .count()
    }
}

/// Build a pure read-only preview of what Butler would do at time `now`.
pub fn build_report(engine: &Engine, now: SystemTime) -> PreviewReport {
    let mut folders = Vec::with_capacity(engine.cfg.folders.len());
    for (idx, folder) in engine.cfg.folders.iter().enumerate() {
        let state = if !folder.enabled {
            FolderState::Disabled
        } else if !folder.path.is_dir() {
            FolderState::Missing
        } else {
            FolderState::Enabled
        };
        let mut items = Vec::new();
        if matches!(state, FolderState::Enabled) {
            let mut files = list_files(&folder.path);
            files.sort();
            for path in files {
                if engine.journal.is_left_alone(&path) {
                    items.push(PreviewItem::Ignored {
                        src: path,
                        reason: "restored by undo".into(),
                    });
                    continue;
                }
                match engine.classify(idx, &path) {
                    Decision::Ignore(reason) if reason == "no route" => {
                        items.push(PreviewItem::NoRoute { src: path });
                    }
                    Decision::Ignore(reason) => {
                        items.push(PreviewItem::Ignored { src: path, reason });
                    }
                    Decision::MoveTo(dest_dir) => {
                        let name = path.file_name().unwrap_or_default().to_string_lossy();
                        let dst = mover::preview_dest_path(&dest_dir, &name);
                        if !mover::is_unlocked(&path) {
                            items.push(PreviewItem::Locked { src: path });
                            continue;
                        }
                        if folder.mode == Mode::Grace {
                            if let Some(due) = Engine::due_at(folder, &path) {
                                if let Ok(remaining) = due.duration_since(now) {
                                    if remaining > Duration::ZERO {
                                        items.push(PreviewItem::Cooldown {
                                            src: path,
                                            dst,
                                            remaining,
                                        });
                                        continue;
                                    }
                                }
                            }
                        }
                        items.push(PreviewItem::WouldMove { src: path, dst });
                    }
                }
            }
        }
        folders.push(FolderPreview {
            name: folder.name.clone(),
            path: folder.path.clone(),
            state,
            mode: folder.mode,
            grace_hours: folder.grace_hours,
            items,
        });
    }
    PreviewReport {
        dry_run: engine.cfg.general.dry_run,
        active_profile: engine.active_profile().map(str::to_string),
        folders,
    }
}

fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m")
    } else {
        format!("{secs}s")
    }
}

/// Format a [`PreviewReport`] as clean, human-readable text.
pub fn format_report(report: &PreviewReport) -> String {
    let mut out = String::new();
    let mode_label = if report.dry_run {
        "PREVIEW (DRY RUN — no files will be moved)"
    } else {
        "LIVE SORTING"
    };
    let _ = writeln!(out, "Butler Sorting Preview");
    let _ = writeln!(out, "Mode: {mode_label}");
    if let Some(p) = &report.active_profile {
        let _ = writeln!(out, "Active Focus Profile: {p}");
    }
    let _ = writeln!(
        out,
        "Summary: {} ready to move | {} waiting in cooldown | {} locked",
        report.total_would_move(),
        report.total_cooldown(),
        report.total_locked()
    );

    for f in &report.folders {
        let tag = match f.state {
            FolderState::Enabled => "ENABLED",
            FolderState::Disabled => "DISABLED (opt-in)",
            FolderState::Missing => "MISSING",
        };
        let timing = match f.mode {
            Mode::Instant => "instant".to_string(),
            Mode::Grace => format!("grace {}h", f.grace_hours),
        };
        let _ = writeln!(
            out,
            "\n[{}] {} ({}) — {tag}",
            f.name,
            f.path.display(),
            timing
        );
        if !matches!(f.state, FolderState::Enabled) {
            continue;
        }
        if f.items.is_empty() {
            let _ = writeln!(out, "  (no loose files)");
            continue;
        }
        let mut ignored = 0usize;
        let mut no_route = 0usize;
        for item in &f.items {
            match item {
                PreviewItem::WouldMove { src, dst } => {
                    let _ = writeln!(
                        out,
                        "  MOVE     {} -> {}",
                        src.file_name().unwrap_or_default().to_string_lossy(),
                        dst.display()
                    );
                }
                PreviewItem::Cooldown {
                    src,
                    dst,
                    remaining,
                } => {
                    let _ = writeln!(
                        out,
                        "  WAIT     {} (cooldown {} left) -> {}",
                        src.file_name().unwrap_or_default().to_string_lossy(),
                        format_duration(*remaining),
                        dst.display()
                    );
                }
                PreviewItem::Locked { src } => {
                    let _ = writeln!(
                        out,
                        "  LOCKED   {} (in use by another app)",
                        src.file_name().unwrap_or_default().to_string_lossy()
                    );
                }
                PreviewItem::NoRoute { .. } => no_route += 1,
                PreviewItem::Ignored { .. } => ignored += 1,
            }
        }
        if no_route > 0 {
            let _ = writeln!(out, "  UNROUTED {no_route} file(s) (no matching rule)");
        }
        if ignored > 0 {
            let _ = writeln!(
                out,
                "  IGNORED  {ignored} file(s) (protected/partial/hidden)"
            );
        }
    }
    out
}
