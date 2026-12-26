//! Strictly opt-in Windows Startup toggle (`HKCU\...\Run\ButlerWin`).
//! Refuses to touch the Windows Registry whenever `sandboxed` (`BUTLER_WIN_HOME`) is true.
//! Includes a small [`RunKeyStore`] abstraction so state transitions and path-rebinding
//! are verified with in-memory mocks instead of editing the real Registry.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ,
};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
use crate::identity::STARTUP_VALUE_NAME;

/// Abstract storage for Butler's per-user startup command line.
pub trait RunKeyStore {
    fn read_value(&self) -> Result<Option<String>, String>;
    fn write_value(&mut self, value: &str) -> Result<(), String>;
    fn delete_value(&mut self) -> Result<(), String>;
}

/// Current state of Butler's per-user Windows Startup entry relative to `exe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutostartState {
    Disabled,
    EnabledCurrent,
    EnabledOtherPath(String),
}

fn wide_str(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Formats the quoted executable command line stored in the `Run` value.
pub fn format_run_value(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

fn strip_quotes(s: &str) -> &str {
    let t = s.trim();
    t.strip_prefix('"')
        .and_then(|r| r.strip_suffix('"'))
        .unwrap_or(t)
}

fn norm_exe_value(s: &str) -> String {
    crate::config::norm_path(Path::new(strip_quotes(s)))
}

/// Query startup state through `store`. Always returns [`AutostartState::Disabled`]
/// without touching `store` when `sandboxed` is true.
pub fn query_with(store: &dyn RunKeyStore, exe: &Path, sandboxed: bool) -> AutostartState {
    if sandboxed {
        return AutostartState::Disabled;
    }
    match store.read_value() {
        Ok(Some(raw)) if !raw.trim().is_empty() => {
            if norm_exe_value(&raw) == crate::config::norm_path(exe) {
                AutostartState::EnabledCurrent
            } else {
                AutostartState::EnabledOtherPath(raw)
            }
        }
        _ => AutostartState::Disabled,
    }
}

/// Enable or disable startup through `store`. Never touches `store` when `sandboxed` is true.
pub fn set_enabled_with(
    store: &mut dyn RunKeyStore,
    exe: &Path,
    enable: bool,
    sandboxed: bool,
) -> Result<(), String> {
    if sandboxed {
        return Err(
            "Start with Windows is disabled in sandboxed mode (BUTLER_WIN_HOME is set)".into(),
        );
    }
    if enable {
        store.write_value(&format_run_value(exe))
    } else {
        store.delete_value()
    }
}

/// Real Windows Registry implementation (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run\ButlerWin`).
struct WindowsRunKey;

impl RunKeyStore for WindowsRunKey {
    fn read_value(&self) -> Result<Option<String>, String> {
        let key_name = wide_str(RUN_KEY);
        let val_name = wide_str(STARTUP_VALUE_NAME);
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: valid NUL-terminated UTF-16 string and output HKEY slot.
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                key_name.as_ptr(),
                0,
                KEY_QUERY_VALUE,
                &mut key,
            )
        };
        if status != ERROR_SUCCESS {
            return Ok(None);
        }
        let mut data_len: u32 = 0;
        let mut value_type: u32 = 0;
        // SAFETY: key is a valid open HKEY; querying required byte length with null buffer.
        let q = unsafe {
            RegQueryValueExW(
                key,
                val_name.as_ptr(),
                std::ptr::null_mut(),
                &mut value_type,
                std::ptr::null_mut(),
                &mut data_len,
            )
        };
        if q != ERROR_SUCCESS || data_len == 0 {
            // SAFETY: key is closed exactly once.
            unsafe { RegCloseKey(key) };
            return if q == ERROR_FILE_NOT_FOUND || data_len == 0 {
                Ok(None)
            } else {
                Err(format!(
                    "could not read Run registry value: {}",
                    std::io::Error::from_raw_os_error(q as i32)
                ))
            };
        }
        let mut buf = vec![0u16; (data_len as usize).div_ceil(2)];
        let mut actual_len = (buf.len() * std::mem::size_of::<u16>()) as u32;
        // SAFETY: buf holds at least actual_len bytes for the UTF-16 string query.
        let q2 = unsafe {
            RegQueryValueExW(
                key,
                val_name.as_ptr(),
                std::ptr::null_mut(),
                &mut value_type,
                buf.as_mut_ptr().cast(),
                &mut actual_len,
            )
        };
        // SAFETY: key is closed exactly once.
        unsafe { RegCloseKey(key) };
        if q2 != ERROR_SUCCESS {
            return Err(format!(
                "could not read Run registry value: {}",
                std::io::Error::from_raw_os_error(q2 as i32)
            ));
        }
        let u16_len = (actual_len as usize / 2).min(buf.len());
        let trimmed = buf[..u16_len]
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(u16_len);
        Ok(Some(String::from_utf16_lossy(&buf[..trimmed])))
    }

    fn write_value(&mut self, value: &str) -> Result<(), String> {
        let key_name = wide_str(RUN_KEY);
        let val_name = wide_str(STARTUP_VALUE_NAME);
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: valid NUL-terminated UTF-16 string and output HKEY slot.
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                key_name.as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut key,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(format!(
                "could not open Run registry key: {}",
                std::io::Error::from_raw_os_error(status as i32)
            ));
        }
        let cmd = wide_str(value);
        let bytes = (cmd.len() * std::mem::size_of::<u16>()) as u32;
        // SAFETY: cmd is NUL-terminated UTF-16 and bytes matches its exact buffer size.
        let s = unsafe {
            RegSetValueExW(
                key,
                val_name.as_ptr(),
                0,
                REG_SZ,
                cmd.as_ptr().cast(),
                bytes,
            )
        };
        // SAFETY: key is closed exactly once.
        unsafe { RegCloseKey(key) };
        if s == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!(
                "could not write Run registry value: {}",
                std::io::Error::from_raw_os_error(s as i32)
            ))
        }
    }

    fn delete_value(&mut self) -> Result<(), String> {
        let key_name = wide_str(RUN_KEY);
        let val_name = wide_str(STARTUP_VALUE_NAME);
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: valid NUL-terminated UTF-16 string and output HKEY slot.
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                key_name.as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut key,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(format!(
                "could not open Run registry key: {}",
                std::io::Error::from_raw_os_error(status as i32)
            ));
        }
        // SAFETY: valid open key and NUL-terminated UTF-16 value name.
        let s = unsafe { RegDeleteValueW(key, val_name.as_ptr()) };
        // SAFETY: key is closed exactly once.
        unsafe { RegCloseKey(key) };
        if s == ERROR_SUCCESS || s == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!(
                "could not remove Run registry value: {}",
                std::io::Error::from_raw_os_error(s as i32)
            ))
        }
    }
}

/// True if any Butler per-user Windows Startup entry currently exists.
/// Always returns `false` when `sandboxed` is true so tests never touch the Registry.
pub fn is_enabled(sandboxed: bool) -> bool {
    if sandboxed {
        return false;
    }
    matches!(WindowsRunKey.read_value(), Ok(Some(v)) if !v.trim().is_empty())
}

/// True if the per-user Windows Startup entry specifically targets `exe`.
/// Always returns `false` when `sandboxed` is true so tests never touch the Registry.
pub fn is_enabled_for(exe: &Path, sandboxed: bool) -> bool {
    query_with(&WindowsRunKey, exe, sandboxed) == AutostartState::EnabledCurrent
}

/// Enable or disable per-user Windows Startup for `exe`.
/// Refuses to modify the Registry when `sandboxed` (`BUTLER_WIN_HOME`) is true.
pub fn set_enabled(exe: &Path, enable: bool, sandboxed: bool) -> Result<(), String> {
    if sandboxed {
        return Err(
            "Start with Windows is disabled in sandboxed mode (BUTLER_WIN_HOME is set)".into(),
        );
    }
    let mut store = WindowsRunKey;
    set_enabled_with(&mut store, exe, enable, false)
}
