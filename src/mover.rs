//! Filesystem safety primitives: exclusive write-lock probe, hard-boundary
//! forward move checks, atomic cross-volume moves, and zero-overwrite numbering.

use crate::config::{is_system_protected, is_under};
use crate::engine::{is_hard_ignored_path, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TEMPORARY};
use std::fs::{FileTimes, OpenOptions};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{FileTimesExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, ERROR_LOCK_VIOLATION,
    ERROR_NOT_SAME_DEVICE, ERROR_SHARING_VIOLATION,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetLogicalDrives, MoveFileExW, FILE_SHARE_READ, MOVEFILE_REPLACE_EXISTING,
    MOVEFILE_WRITE_THROUGH,
};

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Open `path` with NO sharing, which only succeeds when no other program
/// (browser, editor, sync client) currently holds the file open.
pub fn probe(path: &Path) -> std::io::Result<()> {
    OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .map(drop)
}

/// True for the Windows errors returned while another process holds the file open.
pub fn is_in_use(e: &std::io::Error) -> bool {
    matches!(
        e.raw_os_error().map(|c| c as u32),
        Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
    )
}

pub fn is_unlocked(path: &Path) -> bool {
    probe(path).is_ok()
}

/// True while the drive letter of `path` is mounted. Never spins up a disk.
pub fn drive_present(path: &Path) -> bool {
    match path.to_string_lossy().as_bytes() {
        [c, b':', ..] if c.is_ascii_alphabetic() => {
            // SAFETY: no arguments, no preconditions.
            let mask = unsafe { GetLogicalDrives() };
            mask == 0 || mask & (1 << (c.to_ascii_uppercase() - b'A')) != 0
        }
        _ => true,
    }
}

pub fn has_parent_traversal(p: &Path) -> bool {
    p.components().any(|c| matches!(c, Component::ParentDir))
}

pub fn is_reparse_point(p: &Path) -> bool {
    std::fs::symlink_metadata(p)
        .map(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
        .unwrap_or(false)
}

pub fn validate_single_name(name: &str) -> std::io::Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid target file name '{name}'"),
        ));
    }
    Ok(())
}

/// `name.ext` -> `name (n).ext` (n >= 1). `n == 0` returns the original name.
pub fn numbered_name(file_name: &str, n: u32) -> String {
    if n == 0 {
        return file_name.to_string();
    }
    let p = Path::new(file_name);
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    match p.extension() {
        Some(ext) if !stem.is_empty() => format!("{stem} ({n}).{}", ext.to_string_lossy()),
        _ => format!("{file_name} ({n})"),
    }
}

/// Find the first non-existing destination path (`name.ext`, `name (1).ext`, ...)
/// without touching the filesystem (used by Preview Mode).
pub fn preview_dest_path(dest_dir: &Path, file_name: &str) -> PathBuf {
    for n in 0..10_000u32 {
        let candidate = dest_dir.join(numbered_name(file_name, n));
        if std::fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    dest_dir.join(numbered_name(file_name, 10_000))
}

/// Execution-boundary guard for forward moves: re-checks hard ignore rules,
/// system and configured protected roots (including canonical symlink/junction targets),
/// file type / attributes, and exclusive lock state immediately before moving.
pub fn move_forward(
    src: &Path,
    dest_dir: &Path,
    protected_roots: &[PathBuf],
) -> std::io::Result<PathBuf> {
    check_forward(src, protected_roots)?;
    move_no_overwrite(src, dest_dir)
}

/// The safety checks behind [`move_forward`], without moving the file.
pub fn check_forward(src: &Path, protected_roots: &[PathBuf]) -> std::io::Result<()> {
    if let Some(reason) = is_hard_ignored_path(src) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "refusing to move ignored path ({reason}): {}",
                src.display()
            ),
        ));
    }
    if is_system_protected(src, None) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "refusing to move from Windows system directory: {}",
                src.display()
            ),
        ));
    }
    let canon = std::fs::canonicalize(src).ok();
    if protected_roots
        .iter()
        .any(|r| is_under(src, r) || canon.as_deref().is_some_and(|c| is_under(c, r)))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("refusing to move from protected root: {}", src.display()),
        ));
    }
    let meta = std::fs::symlink_metadata(src)?;
    let attrs = meta.file_attributes();
    if !meta.is_file()
        || attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || attrs & FILE_ATTRIBUTE_TEMPORARY != 0
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "refusing to move non-regular or temporary file: {}",
                src.display()
            ),
        ));
    }
    if !is_unlocked(src) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            format!("file is locked: {}", src.display()),
        ));
    }
    Ok(())
}

/// Move `src` to exactly `dst`. `Ok(false)` means `dst` already exists (never overwritten).
pub fn rename_no_replace(src: &Path, dst: &Path) -> std::io::Result<bool> {
    match rename_on_volume(src, dst) {
        Err(e) if e.raw_os_error() == Some(ERROR_NOT_SAME_DEVICE as i32) => copy_move(src, dst),
        r => r,
    }
}

/// Like [`rename_no_replace`], but fails if `dst` is on another volume.
pub fn rename_on_volume(src: &Path, dst: &Path) -> std::io::Result<bool> {
    if std::fs::symlink_metadata(dst).is_ok() {
        return Ok(false);
    }
    let (wsrc, wdst) = (wide(src), wide(dst));
    // SAFETY: both buffers are valid NUL-terminated UTF-16 strings that outlive the call.
    // MOVEFILE_REPLACE_EXISTING and MOVEFILE_COPY_ALLOWED are intentionally omitted.
    let ok = unsafe { MoveFileExW(wsrc.as_ptr(), wdst.as_ptr(), MOVEFILE_WRITE_THROUGH) };
    if ok != 0 {
        return Ok(true);
    }
    let err = unsafe { GetLastError() };
    if err == ERROR_ALREADY_EXISTS || err == ERROR_FILE_EXISTS {
        return Ok(false);
    }
    Err(std::io::Error::from_raw_os_error(err as i32))
}

/// Atomically replace `dst` with `src` (used only for Butler's own config/state files).
pub fn replace_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    let (wsrc, wdst) = (wide(src), wide(dst));
    // SAFETY: both buffers are valid NUL-terminated UTF-16 strings that outlive the call.
    let ok = unsafe {
        MoveFileExW(
            wsrc.as_ptr(),
            wdst.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Staging path for cross-volume copies. Butler never sorts `.part` files.
pub fn part_path(dst: &Path) -> PathBuf {
    let mut p = dst.as_os_str().to_os_string();
    p.push(".butler.part");
    PathBuf::from(p)
}

fn set_readonly(path: &Path, on: bool) -> std::io::Result<()> {
    let mut perm = std::fs::metadata(path)?.permissions();
    if perm.readonly() != on {
        perm.set_readonly(on);
        std::fs::set_permissions(path, perm)?;
    }
    Ok(())
}

/// Delete a temporary file created by Butler, even if marked read-only.
pub fn discard(path: &Path) {
    let _ = set_readonly(path, false);
    let _ = std::fs::remove_file(path);
}

/// [`rename_no_replace`] across drives: copy to `.butler.part`, preserve timestamps
/// and read-only flag, sync to disk, atomically rename to `dst`, then delete `src`.
pub fn copy_move(src: &Path, dst: &Path) -> std::io::Result<bool> {
    if std::fs::symlink_metadata(dst).is_ok() {
        return Ok(false);
    }
    let part = part_path(dst);
    discard(&part);
    let readonly = std::fs::metadata(src)?.permissions().readonly();
    let placed = copy_to_part(src, &part).and_then(|()| {
        set_readonly(&part, readonly)?;
        rename_on_volume(&part, dst)
    });
    if !matches!(placed, Ok(true)) {
        discard(&part);
        return placed;
    }
    if let Err(e) = set_readonly(src, false).and_then(|()| std::fs::remove_file(src)) {
        let _ = set_readonly(src, readonly);
        if std::fs::symlink_metadata(src).is_ok() {
            discard(dst);
        }
        return Err(e);
    }
    Ok(true)
}

fn copy_to_part(src: &Path, part: &Path) -> std::io::Result<()> {
    let original = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(src)?;
    let meta = original.metadata()?;
    if std::fs::copy(src, part)? != meta.len() {
        return Err(std::io::Error::other("incomplete copy"));
    }
    set_readonly(part, false)?;
    let copy = OpenOptions::new().write(true).open(part)?;
    copy.set_times(
        FileTimes::new()
            .set_created(meta.created()?)
            .set_modified(meta.modified()?),
    )?;
    copy.sync_all()
}

/// Move `src` into `dest_dir`, never overwriting. Uses `MoveFileExW` without
/// `MOVEFILE_REPLACE_EXISTING`, trying ` (1)`, ` (2)`, ... on collision.
pub fn move_no_overwrite(src: &Path, dest_dir: &Path) -> std::io::Result<PathBuf> {
    let name = src
        .file_name()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "no file name"))?
        .to_string_lossy()
        .into_owned();
    move_no_overwrite_named(src, dest_dir, &name)
}

/// Like [`move_no_overwrite`] with an explicit target base name.
pub fn move_no_overwrite_named(
    src: &Path,
    dest_dir: &Path,
    name: &str,
) -> std::io::Result<PathBuf> {
    validate_single_name(name)?;
    std::fs::create_dir_all(dest_dir)?;
    for n in 0..10_000u32 {
        let dst = dest_dir.join(numbered_name(name, n));
        if rename_no_replace(src, &dst)? {
            return Ok(dst);
        }
    }
    Err(std::io::Error::other("too many name collisions"))
}
