//! Finished web downloads that some apps leave at the top of the temp folder.
//! Opt-in only (`rescue_temp = false` by default).

use crate::engine::{ext_of, is_hard_ignored_path, list_files};
use crate::mover::is_unlocked;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const MIN_AGE: Duration = Duration::from_secs(3600);

/// Media, images, archives and documents. Never executables or installers:
/// an installer may still be reading its own copy in the temp folder.
const RESCUE_EXTS: &[&str] = &[
    "mp4", "mov", "mkv", "avi", "webm", "m4v", "wav", "mp3", "m4a", "aac", "flac", "ogg",
    "aiff", // media
    "jpg", "jpeg", "png", "gif", "webp", "heic", "bmp", "svg", "tif", "tiff", "avif",
    "psd", // images
    "zip", "rar", "7z", "tar", "gz", // archives
    "pdf", "docx", "doc", "xlsx", "xls", "csv", "pptx", "txt", "md", "rtf",
    "srt", // documents
];

/// Windows marks files downloaded from the internet with `ZoneId=3`.
fn from_the_web(p: &Path) -> bool {
    let mut stream = p.as_os_str().to_os_string();
    stream.push(":Zone.Identifier");
    std::fs::read(PathBuf::from(stream)).is_ok_and(|b| {
        String::from_utf8_lossy(&b)
            .lines()
            .any(|l| l.trim().eq_ignore_ascii_case("ZoneId=3"))
    })
}

/// Direct children of `temp` that are safe to rescue at time `now`.
pub fn find(temp: &Path, now: SystemTime) -> Vec<PathBuf> {
    let old = |t: std::io::Result<SystemTime>| {
        t.is_ok_and(|t| now.duration_since(t).is_ok_and(|a| a > MIN_AGE))
    };
    list_files(temp)
        .into_iter()
        .filter(|p| RESCUE_EXTS.contains(&ext_of(p).as_str()))
        .filter(|p| std::fs::metadata(p).is_ok_and(|m| old(m.created()) && old(m.modified())))
        .filter(|p| from_the_web(p) && is_hard_ignored_path(p).is_none() && is_unlocked(p))
        .collect()
}
