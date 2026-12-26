//! Single-instance named mutex with RAII handle cleanup and sandbox isolation.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows_sys::Win32::System::Threading::CreateMutexW;

pub const PRODUCTION_MUTEX: &str = "Local\\ButlerFileOrganizerSingleInstance";

/// Deterministic 64-bit FNV-1a hash used to derive a unique mutex per sandbox dir.
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Returns the production mutex name during normal use, or a deterministic
/// directory-scoped mutex name when `sandboxed` (`BUTLER_HOME` is set) so
/// sandboxed runs and tests never collide with a running desktop instance.
pub fn mutex_name_for(app_dir: &Path, sandboxed: bool) -> String {
    if !sandboxed {
        return PRODUCTION_MUTEX.to_string();
    }
    let norm = crate::config::norm_path(app_dir);
    format!("Local\\ButlerFileOrganizerSandbox_{:016x}", fnv1a_64(norm.as_bytes()))
}

/// Owns the named mutex handle for the lifetime of this process.
///
/// If another instance already owns the mutex, [`SingleInstanceGuard::acquire`]
/// closes only this process's duplicate handle (never calling `ReleaseMutex` or
/// mutating the existing instance's state) and returns `None`.
pub struct SingleInstanceGuard {
    handle: HANDLE,
}

impl SingleInstanceGuard {
    pub fn acquire(name: &str) -> Option<Self> {
        let wname: Vec<u16> = std::ffi::OsStr::new(name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: wname is a valid NUL-terminated UTF-16 string that outlives the call.
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, wname.as_ptr()) };
        if handle.is_null() {
            return None;
        }
        // SAFETY: GetLastError immediately reads the thread-local error set by CreateMutexW.
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            // SAFETY: handle is a valid non-null duplicate handle opened by this process.
            unsafe { CloseHandle(handle) };
            return None;
        }
        Some(SingleInstanceGuard { handle })
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: handle is uniquely owned by this guard and closed exactly once.
            unsafe { CloseHandle(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}
