//! Pure, UI-free tray presentation model so icon states, status text,
//! first-run messaging, menu labels, and confirmation prompts can be tested
//! without creating taskbar icons or desktop windows.

use crate::journal::{Batch, BatchKind};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayIconKind {
    Paused,
    Warning,
    Preview,
    Live,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmLivePrompt {
    Ready(String),
    NoEnabledFolders(String),
}

pub fn icon_rgb(kind: TrayIconKind) -> (u8, u8, u8) {
    match kind {
        TrayIconKind::Paused => (130, 130, 130),
        TrayIconKind::Warning => (217, 119, 6),
        TrayIconKind::Preview => (37, 99, 235),
        TrayIconKind::Live => (0, 150, 136),
    }
}

/// Renders the 32x32 rounded-square "B" tray glyph as RGBA bytes.
pub fn make_icon_rgba(kind: TrayIconKind) -> Vec<u8> {
    let (w, h) = (32u32, 32u32);
    let (r, g, b) = icon_rgb(kind);
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let (cx, cy) = (x.min(w - 1 - x), y.min(h - 1 - y));
            let corner = cx < 6 && cy < 6 && ((6 - cx).pow(2) + (6 - cy).pow(2)) > 36;
            let bar = (9..=11).contains(&x) && (7..=24).contains(&y)
                || (12..=21).contains(&x) && [7, 8, 15, 16, 23, 24].contains(&y)
                || (20..=22).contains(&x) && (8..=23).contains(&y) && y != 15 && y != 16;
            let (pr, pg, pb, pa) = if corner {
                (0, 0, 0, 0)
            } else if bar {
                (255, 255, 255, 255)
            } else {
                (r, g, b, 255)
            };
            px.extend_from_slice(&[pr, pg, pb, pa]);
        }
    }
    px
}

/// Truncates by Unicode scalar count and escapes `&` so Win32 menus never treat it as an accelerator.
pub fn escape_menu_label(s: &str, max_chars: usize) -> String {
    s.chars()
        .take(max_chars)
        .collect::<String>()
        .replace('&', "&&")
}

pub fn batch_label(b: &Batch) -> String {
    let folder = |p: &Path| {
        p.parent()
            .and_then(Path::file_name)
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    };
    match b.moves.as_slice() {
        [m] => format!(
            "{}: {}",
            folder(&m.dst),
            m.dst.file_name().unwrap_or_default().to_string_lossy()
        ),
        many => {
            let what = match b.kind {
                BatchKind::Rescue => "Rescued from temp",
                BatchKind::Sweep => "Sweep",
                _ => "Catch-up",
            };
            format!("{what}: {} files", many.len())
        }
    }
}

#[derive(Debug, Clone)]
pub struct TrayModel {
    pub profiles: Vec<String>,
    pub active_profile: Option<String>,
    pub enabled_folders: Vec<String>,
    pub dry_run: bool,
    pub paused: bool,
    pub missing: Vec<String>,
    pub sandboxed: bool,
    pub autostart_enabled: bool,
    pub recent: Vec<Batch>,
    pub not_sorted: Vec<(PathBuf, String)>,
}

impl TrayModel {
    pub fn new(
        profiles: Vec<String>,
        dry_run: bool,
        enabled_folders: Vec<String>,
        sandboxed: bool,
        autostart_enabled: bool,
    ) -> TrayModel {
        TrayModel {
            profiles,
            active_profile: None,
            enabled_folders,
            dry_run,
            paused: false,
            missing: Vec::new(),
            sandboxed,
            autostart_enabled,
            recent: Vec::new(),
            not_sorted: Vec::new(),
        }
    }

    /// Priority order: Paused > Warning (missing folder) > Preview > Live.
    pub fn icon_kind(&self) -> TrayIconKind {
        match (self.paused, !self.missing.is_empty(), self.dry_run) {
            (true, _, _) => TrayIconKind::Paused,
            (_, true, _) => TrayIconKind::Warning,
            (_, _, true) => TrayIconKind::Preview,
            _ => TrayIconKind::Live,
        }
    }

    pub fn status_text(&self) -> String {
        let mode = if self.dry_run { "Preview Mode" } else { "Live" };
        let prefix = if self.paused {
            "ButlerWin (PAUSED)"
        } else {
            "ButlerWin"
        };
        if !self.missing.is_empty() {
            format!("{prefix} — Not watching: {}", self.missing.join(", "))
        } else if let Some(profile) = &self.active_profile {
            format!("{prefix} ({mode}) — Profile: {profile}")
        } else {
            format!("{prefix} — {mode}")
        }
    }

    pub fn tooltip_text(&self, info: Option<&str>) -> String {
        let raw = match info {
            Some(msg) if !msg.is_empty() => format!("ButlerWin — {msg}"),
            _ => self.status_text(),
        };
        raw.chars().take(120).collect()
    }

    pub fn mode_toggle_label(&self) -> &'static str {
        if self.dry_run {
            "Enable Live Sorting..."
        } else {
            "Switch to Preview Mode (Dry Run)"
        }
    }

    pub fn sweep_desktop_enabled(&self) -> bool {
        self.enabled_folders
            .iter()
            .any(|f| f.eq_ignore_ascii_case("Desktop"))
    }

    pub fn profile_menu_enabled(&self) -> bool {
        !self.profiles.is_empty()
    }

    pub fn autostart_menu_enabled(&self) -> bool {
        !self.sandboxed
    }

    pub fn confirm_enable_live_prompt(&self) -> ConfirmLivePrompt {
        if self.enabled_folders.is_empty() {
            return ConfirmLivePrompt::NoEnabledFolders(
                "No folders are currently enabled in rules.toml.\n\n\
                 Set enabled = true on at least one folder before enabling Live Sorting."
                    .to_string(),
            );
        }
        let list = self.enabled_folders.join(", ");
        ConfirmLivePrompt::Ready(format!(
            "Enable live file sorting?\n\n\
             Enabled folders: {list}\n\
             - Downloads wait for the configured cooldown (3 hours by default).\n\
             - Partial/locked files are skipped automatically.\n\
             - Files are never overwritten and every move can be undone.\n\
             - Do not enable live sorting on folders already managed by another organizer."
        ))
    }

    pub fn first_run_balloon_text(&self) -> Option<&'static str> {
        self.dry_run.then_some(
            "ButlerWin is running in Preview Mode. No files will move until you click Enable Live Sorting in the tray menu.",
        )
    }

    pub fn recent_menu_items(&self) -> Vec<(String, String)> {
        self.recent
            .iter()
            .map(|b| {
                (
                    format!("undo:{}", b.id),
                    escape_menu_label(&batch_label(b), 80),
                )
            })
            .collect()
    }

    pub fn not_sorted_menu_items(&self) -> Vec<(String, String)> {
        self.not_sorted
            .iter()
            .rev()
            .map(|(p, why)| {
                let raw = format!(
                    "{}: {why}",
                    p.file_name().unwrap_or_default().to_string_lossy()
                );
                (format!("show:{}", p.display()), escape_menu_label(&raw, 80))
            })
            .collect()
    }
}
