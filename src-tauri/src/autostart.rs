//! Windows-native current-user startup registration (`HKCU\...\Run`).
//!
//! Replaces `tauri-plugin-autostart` / `auto-launch` on Windows to fix three issues:
//! 1. Only writes `HKEY_CURRENT_USER` (matching Glint's `currentUser` installer) instead of
//!    probing `HKEY_LOCAL_MACHINE` first, avoiding false-positive security blocks.
//! 2. Always double-quotes the executable path (`"<exe>" --background`) so usernames and
//!    portable directories containing spaces launch reliably at login.
//! 3. Uses canonical `"Glint"` naming, syncs Windows Task Manager's `StartupApproved\Run`
//!    override, and reconciles config against actual registry state on startup and settings load.

use std::path::Path;

#[cfg(windows)]
const VALUE_NAME: &str = "Glint";
#[cfg(windows)]
const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const APPROVED_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
/// Standard 12-byte enabled marker written by Windows Task Manager in `StartupApproved\Run`.
#[cfg(windows)]
const APPROVED_ENABLED: [u8; 12] = [0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

const STARTUP_ARG: &str = "--background";

/// Strips the `\\?\` verbatim drive prefix (e.g. `\\?\C:\...` → `C:\...`) while leaving UNC
/// paths untouched, because Explorer's `Run` parser does not accept verbatim drive paths.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn normalize_exe_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\'
        {
            return rest.to_string();
        }
    }
    raw.into_owned()
}

/// Formats the `REG_SZ` command line written to `HKCU\...\Run\Glint`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn format_command(exe_path: &Path) -> String {
    format!("\"{}\" {STARTUP_ARG}", normalize_exe_path(exe_path))
}

/// Extracts the executable path portion from a Windows `Run` command string, whether quoted
/// (`"C:\path with space\glint.exe" --background`) or unquoted (`C:\glint.exe --background`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn extract_exe_path(cmd: &str) -> &str {
    let trimmed = cmd.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return &rest[..end];
        }
    }
    trimmed.split_whitespace().next().unwrap_or("")
}

/// Interprets a Windows `Explorer\StartupApproved\Run` binary value.
///
/// Windows uses an even first byte (`0x02`, `0x00`, `0x06`) when enabled and an odd first byte
/// (`0x03`, `0x01`, `0x07`) plus an 8-byte disable timestamp when disabled in Task Manager.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn is_startup_approved(bytes: &[u8]) -> bool {
    match bytes.first() {
        None => true,
        Some(&first) => (first & 1) == 0,
    }
}

/// Returns whether Glint is currently enabled to launch at Windows sign-in.
pub fn is_enabled() -> bool {
    #[cfg(windows)]
    {
        let st = win_reg::status();
        st.registered && st.exe_matches && !st.task_manager_disabled
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Enables or disables launch-at-login for the current user.
pub fn set_enabled(enabled: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        if enabled {
            win_reg::enable()
        } else {
            win_reg::disable()
        }
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Ok(())
    }
}

/// Reconciles `desired` (from `config.json`) against the Windows Registry on app startup.
///
/// - When `desired` is `true` and the `Run` entry is missing, unquoted, or points to a moved
///   executable (e.g. after upgrading or relocating the portable build), it is repaired
///   automatically.
/// - When the user explicitly disabled Glint in Windows Task Manager (`StartupApproved\Run`),
///   that OS-level override is respected and `false` is returned.
///
/// Returns the effective autostart state after reconciliation.
pub fn sync_on_startup(desired: bool) -> bool {
    #[cfg(windows)]
    {
        let st = win_reg::status();
        if desired {
            if st.registered && st.task_manager_disabled {
                log::info!("autostart is disabled in Windows Task Manager; respecting OS setting");
                return false;
            }
            if !st.registered || !st.exact_command {
                log::info!(
                    "repairing Windows autostart registry entry (registered={}, exact={})",
                    st.registered,
                    st.exact_command
                );
                if let Err(e) = win_reg::enable() {
                    log::warn!("failed to repair autostart registry entry: {e}");
                    return false;
                }
            }
            return true;
        }
        st.registered && st.exe_matches && !st.task_manager_disabled
    }
    #[cfg(not(windows))]
    {
        desired
    }
}

#[cfg(windows)]
mod win_reg {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR,
    };
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE,
        KEY_SET_VALUE, REG_BINARY, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS, REG_SZ,
        REG_VALUE_TYPE,
    };

    use super::{
        extract_exe_path, format_command, is_startup_approved, normalize_exe_path,
        APPROVED_ENABLED, APPROVED_SUBKEY, RUN_SUBKEY, VALUE_NAME,
    };

    pub(super) struct Status {
        pub registered: bool,
        pub exe_matches: bool,
        pub exact_command: bool,
        pub task_manager_disabled: bool,
    }

    struct RegKey(HKEY);

    impl Drop for RegKey {
        fn drop(&mut self) {
            // SAFETY: `self.0` is an owned registry handle opened by RegOpenKeyExW/RegCreateKeyExW.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn open_key(root: HKEY, subkey: &str, access: REG_SAM_FLAGS) -> Result<RegKey, WIN32_ERROR> {
        let wide = to_wide(subkey);
        let mut handle = HKEY::default();
        // SAFETY: `wide` is NUL-terminated UTF-16; `handle` receives the opened key on success.
        let err = unsafe {
            RegOpenKeyExW(
                root,
                PCWSTR::from_raw(wide.as_ptr()),
                None,
                access,
                &mut handle,
            )
        };
        if err == ERROR_SUCCESS {
            Ok(RegKey(handle))
        } else {
            Err(err)
        }
    }

    fn create_key(root: HKEY, subkey: &str, access: REG_SAM_FLAGS) -> Result<RegKey, WIN32_ERROR> {
        let wide = to_wide(subkey);
        let mut handle = HKEY::default();
        // SAFETY: `wide` is NUL-terminated UTF-16; `handle` receives the opened/created key.
        let err = unsafe {
            RegCreateKeyExW(
                root,
                PCWSTR::from_raw(wide.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                access,
                None,
                &mut handle,
                None,
            )
        };
        if err == ERROR_SUCCESS {
            Ok(RegKey(handle))
        } else {
            Err(err)
        }
    }

    fn query_value(key: &RegKey, name: &str) -> Result<(REG_VALUE_TYPE, Vec<u8>), WIN32_ERROR> {
        let wide_name = to_wide(name);
        let mut ty = REG_VALUE_TYPE::default();
        let mut len: u32 = 0;
        // SAFETY: first call queries required byte length with `lpdata = None`.
        let err = unsafe {
            RegQueryValueExW(
                key.0,
                PCWSTR::from_raw(wide_name.as_ptr()),
                None,
                Some(&mut ty),
                None,
                Some(&mut len),
            )
        };
        if err != ERROR_SUCCESS {
            return Err(err);
        }
        if len == 0 {
            return Ok((ty, Vec::new()));
        }
        let mut buf = vec![0u8; len as usize];
        // SAFETY: `buf` has length `len`; `RegQueryValueExW` writes at most `len` bytes.
        let err = unsafe {
            RegQueryValueExW(
                key.0,
                PCWSTR::from_raw(wide_name.as_ptr()),
                None,
                Some(&mut ty),
                Some(buf.as_mut_ptr()),
                Some(&mut len),
            )
        };
        if err != ERROR_SUCCESS {
            return Err(err);
        }
        buf.truncate(len as usize);
        Ok((ty, buf))
    }

    fn query_string(key: &RegKey, name: &str) -> Option<String> {
        let (ty, bytes) = query_value(key, name).ok()?;
        if ty != REG_SZ && ty != REG_EXPAND_SZ {
            return None;
        }
        let (pairs, _) = bytes.as_chunks::<2>();
        let mut units: Vec<u16> = pairs
            .iter()
            .map(|&[lo, hi]| u16::from_le_bytes([lo, hi]))
            .collect();
        while units.last() == Some(&0) {
            units.pop();
        }
        String::from_utf16(&units).ok()
    }

    fn set_string(key: &RegKey, name: &str, value: &str) -> Result<(), WIN32_ERROR> {
        let wide_name = to_wide(name);
        let wide_val = to_wide(value);
        let bytes: Vec<u8> = wide_val.iter().flat_map(|u| u.to_le_bytes()).collect();
        // SAFETY: `wide_name` is NUL-terminated UTF-16; `bytes` is a NUL-terminated UTF-16LE REG_SZ.
        let err = unsafe {
            RegSetValueExW(
                key.0,
                PCWSTR::from_raw(wide_name.as_ptr()),
                None,
                REG_SZ,
                Some(&bytes),
            )
        };
        if err == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(err)
        }
    }

    fn set_binary(key: &RegKey, name: &str, data: &[u8]) -> Result<(), WIN32_ERROR> {
        let wide_name = to_wide(name);
        // SAFETY: `wide_name` is NUL-terminated UTF-16; `data` is valid for the duration of the call.
        let err = unsafe {
            RegSetValueExW(
                key.0,
                PCWSTR::from_raw(wide_name.as_ptr()),
                None,
                REG_BINARY,
                Some(data),
            )
        };
        if err == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(err)
        }
    }

    fn delete_value(key: &RegKey, name: &str) -> Result<(), WIN32_ERROR> {
        let wide_name = to_wide(name);
        // SAFETY: `wide_name` is NUL-terminated UTF-16.
        let err = unsafe { RegDeleteValueW(key.0, PCWSTR::from_raw(wide_name.as_ptr())) };
        if err == ERROR_SUCCESS || err == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(err)
        }
    }

    fn fmt_err(op: &str, err: WIN32_ERROR) -> String {
        format!("{op}: Win32 error {}", err.0)
    }

    pub(super) fn enable() -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        let cmd = format_command(&exe);

        let run_key = create_key(HKEY_CURRENT_USER, RUN_SUBKEY, KEY_SET_VALUE)
            .map_err(|e| fmt_err("open HKCU Run", e))?;
        // Remove any prior value (e.g. legacy lowercase "glint") so the canonical "Glint"
        // value name casing is written cleanly.
        let _ = delete_value(&run_key, VALUE_NAME);
        set_string(&run_key, VALUE_NAME, &cmd).map_err(|e| fmt_err("write HKCU Run", e))?;

        // Re-enable in Windows Task Manager's StartupApproved override if that key exists.
        if let Ok(approved) = open_key(HKEY_CURRENT_USER, APPROVED_SUBKEY, KEY_SET_VALUE) {
            let _ = delete_value(&approved, VALUE_NAME);
            if let Err(e) = set_binary(&approved, VALUE_NAME, &APPROVED_ENABLED) {
                log::warn!("could not update StartupApproved\\Run: Win32 error {}", e.0);
            }
        }

        // Read-back verification catches silent interception by security suites that return
        // ERROR_SUCCESS while discarding or immediately removing the Run entry.
        let verified = status();
        if !verified.registered || !verified.exe_matches || verified.task_manager_disabled {
            return Err(
                "autostart registry entry was not retained (may be blocked by security software)"
                    .into(),
            );
        }
        Ok(())
    }

    pub(super) fn disable() -> Result<(), String> {
        match open_key(HKEY_CURRENT_USER, RUN_SUBKEY, KEY_SET_VALUE) {
            Ok(run_key) => {
                delete_value(&run_key, VALUE_NAME).map_err(|e| fmt_err("delete HKCU Run", e))?;
            }
            Err(e) if e == ERROR_FILE_NOT_FOUND => {}
            Err(e) => return Err(fmt_err("open HKCU Run", e)),
        }
        if let Ok(approved) = open_key(HKEY_CURRENT_USER, APPROVED_SUBKEY, KEY_SET_VALUE) {
            let _ = delete_value(&approved, VALUE_NAME);
        }
        // Best-effort cleanup of any legacy HKLM entry left by older `auto-launch` builds:
        // read-only check first so we never attempt an HKLM write unless an entry exists.
        let has_hklm = open_key(HKEY_LOCAL_MACHINE, RUN_SUBKEY, KEY_QUERY_VALUE)
            .ok()
            .and_then(|k| query_string(&k, VALUE_NAME))
            .is_some();
        if has_hklm {
            match open_key(HKEY_LOCAL_MACHINE, RUN_SUBKEY, KEY_SET_VALUE) {
                Ok(hklm) => {
                    let _ = delete_value(&hklm, VALUE_NAME);
                }
                Err(e) if e == ERROR_ACCESS_DENIED => {
                    log::debug!("legacy HKLM Run entry exists without admin rights to remove");
                }
                Err(_) => {}
            }
        }
        Ok(())
    }

    pub(super) fn status() -> Status {
        let Ok(exe) = std::env::current_exe() else {
            return Status {
                registered: false,
                exe_matches: false,
                exact_command: false,
                task_manager_disabled: false,
            };
        };
        let expected_exe = normalize_exe_path(&exe);
        let expected_cmd = format_command(&exe);

        let stored = open_key(HKEY_CURRENT_USER, RUN_SUBKEY, KEY_QUERY_VALUE)
            .ok()
            .and_then(|k| query_string(&k, VALUE_NAME));

        let Some(stored_cmd) = stored else {
            return Status {
                registered: false,
                exe_matches: false,
                exact_command: false,
                task_manager_disabled: false,
            };
        };

        let stored_exe = extract_exe_path(&stored_cmd);
        let exe_matches = stored_exe.eq_ignore_ascii_case(&expected_exe);
        let exact_command = stored_cmd.eq_ignore_ascii_case(&expected_cmd);

        let task_manager_disabled = open_key(HKEY_CURRENT_USER, APPROVED_SUBKEY, KEY_QUERY_VALUE)
            .ok()
            .and_then(|k| query_value(&k, VALUE_NAME).ok())
            .is_some_and(|(_, bytes)| !is_startup_approved(&bytes));

        Status {
            registered: true,
            exe_matches,
            exact_command,
            task_manager_disabled,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn normalizes_verbatim_drive_prefix_only() {
        assert_eq!(
            normalize_exe_path(Path::new(r"\\?\C:\Users\Ram Zhang\Glint\glint.exe")),
            r"C:\Users\Ram Zhang\Glint\glint.exe"
        );
        assert_eq!(
            normalize_exe_path(Path::new(r"C:\Users\Ram\Glint\glint.exe")),
            r"C:\Users\Ram\Glint\glint.exe"
        );
        assert_eq!(
            normalize_exe_path(Path::new(r"\\?\UNC\server\share\glint.exe")),
            r"\\?\UNC\server\share\glint.exe"
        );
    }

    #[test]
    fn formats_quoted_command_and_extracts_exe_path() {
        let p = Path::new(r"C:\Users\Ram Zhang\AppData\Local\Glint\glint.exe");
        let cmd = format_command(p);
        assert_eq!(
            cmd,
            r#""C:\Users\Ram Zhang\AppData\Local\Glint\glint.exe" --background"#
        );
        assert_eq!(
            extract_exe_path(&cmd),
            r"C:\Users\Ram Zhang\AppData\Local\Glint\glint.exe"
        );
        // Legacy unquoted command without spaces still parses cleanly.
        assert_eq!(
            extract_exe_path(r"C:\Users\Ram\AppData\Local\Glint\glint.exe --background"),
            r"C:\Users\Ram\AppData\Local\Glint\glint.exe"
        );
    }

    #[test]
    fn parses_windows_startup_approved_flags() {
        assert!(is_startup_approved(&[]));
        assert!(is_startup_approved(&[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(is_startup_approved(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(is_startup_approved(&[6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(!is_startup_approved(&[3, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]));
        assert!(!is_startup_approved(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
    }
}
