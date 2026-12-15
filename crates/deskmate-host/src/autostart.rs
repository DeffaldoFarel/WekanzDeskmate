//! `Start with Windows` (H-9): a value in `HKCU\Software\Microsoft\Windows\
//! CurrentVersion\Run`.
//!
//! Per-user, no admin rights: the Run value is `REG_SZ` holding the quoted path
//! of the executable. Everything is behind `#[cfg(windows)]`; off Windows the
//! functions report `false` / an error, so the crate still builds.

/// The registry sub-key under `HKEY_CURRENT_USER`.
pub const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
/// The value name we own.
pub const VALUE_NAME: &str = "WekanzDeskmate";

/// How the Run command line is built from the executable path.
///
/// Always quoted: a path with spaces ("C:\Program Files\...") must stay one
/// argument.
pub fn command_line(exe: &str) -> String {
    format!("\"{exe}\"")
}

#[cfg(windows)]
pub use win::{get_value, set_value};

#[cfg(windows)]
mod win {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, REG_VALUE_TYPE,
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };
    use windows::core::PCWSTR;

    use super::{RUN_KEY, VALUE_NAME, command_line};

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn open(access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Result<HKEY, String> {
        let subkey = wide(RUN_KEY);
        let mut key = HKEY::default();
        // SAFETY: `subkey` is a NUL-terminated wide string living for the call;
        // `key` is a live local out-pointer.
        let rc = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                None,
                access,
                &mut key,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(format!("RegOpenKeyExW failed: {}", rc.0));
        }
        Ok(key)
    }

    /// Write (or, with `None`, delete) a Run value. Returns the registry error
    /// as text on failure.
    pub fn set_value(name: &str, command: Option<&str>) -> Result<(), String> {
        let key = open(KEY_SET_VALUE)?;
        let name_w = wide(name);
        let rc = match command {
            Some(command) => {
                let data = wide(command);
                let bytes: &[u8] = unsafe {
                    std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2)
                };
                // SAFETY: the name and data are live NUL-terminated buffers; the
                // byte slice covers the UTF-16 string including its NUL.
                unsafe { RegSetValueExW(key, PCWSTR(name_w.as_ptr()), None, REG_SZ, Some(bytes)) }
            }
            None => {
                // SAFETY: live key handle and NUL-terminated value name.
                let rc = unsafe { RegDeleteValueW(key, PCWSTR(name_w.as_ptr())) };
                if rc == ERROR_FILE_NOT_FOUND {
                    ERROR_SUCCESS
                } else {
                    rc
                }
            }
        };
        // SAFETY: `key` came from RegOpenKeyExW and is closed exactly once.
        let _ = unsafe { RegCloseKey(key) };
        if rc == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("registry write failed: {}", rc.0))
        }
    }

    /// Read a Run value, `None` when it does not exist.
    pub fn get_value(name: &str) -> Option<String> {
        let key = open(KEY_QUERY_VALUE).ok()?;
        let name_w = wide(name);
        let mut kind = REG_VALUE_TYPE::default();
        let mut size: u32 = 0;
        // First call: how many bytes?
        // SAFETY: a size query passes null data; `size` and `kind` are live.
        let rc = unsafe {
            RegQueryValueExW(
                key,
                PCWSTR(name_w.as_ptr()),
                None,
                Some(&mut kind),
                None,
                Some(&mut size),
            )
        };
        if rc != ERROR_SUCCESS || kind != REG_SZ || size == 0 {
            // SAFETY: closed exactly once.
            let _ = unsafe { RegCloseKey(key) };
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        // SAFETY: `buf` is `size` bytes long and lives for the call.
        let rc = unsafe {
            RegQueryValueExW(
                key,
                PCWSTR(name_w.as_ptr()),
                None,
                Some(&mut kind),
                Some(buf.as_mut_ptr()),
                Some(&mut size),
            )
        };
        // SAFETY: closed exactly once.
        let _ = unsafe { RegCloseKey(key) };
        if rc != ERROR_SUCCESS {
            return None;
        }
        let units: Vec<u16> = (0..buf.len() / 2)
            .map(|i| u16::from_le_bytes([buf[i * 2], buf[i * 2 + 1]]))
            .collect();
        let end = units.iter().position(|u| *u == 0).unwrap_or(units.len());
        Some(String::from_utf16_lossy(&units[..end]))
    }

    /// Enable or disable autostart for the current executable.
    pub fn set_enabled(enabled: bool) -> Result<(), String> {
        if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("cannot resolve the executable path: {e}"))?;
            set_value(VALUE_NAME, Some(&command_line(&exe.to_string_lossy())))
        } else {
            set_value(VALUE_NAME, None)
        }
    }

    /// Is autostart on?
    pub fn is_enabled() -> bool {
        get_value(VALUE_NAME).is_some()
    }
}

#[cfg(not(windows))]
/// Enable or disable autostart (only meaningful on Windows).
pub fn set_enabled(_enabled: bool) -> Result<(), String> {
    Err("autostart is Windows-only".to_owned())
}

#[cfg(not(windows))]
/// Is autostart on? Always `false` off Windows.
pub fn is_enabled() -> bool {
    false
}

#[cfg(windows)]
pub use win::{is_enabled, set_enabled};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_line_quotes_the_path() {
        assert_eq!(
            command_line("C:\\App\\deskmate-host.exe"),
            "\"C:\\App\\deskmate-host.exe\""
        );
        assert!(command_line("C:\\Program Files\\x.exe").starts_with('"'));
    }

    #[cfg(windows)]
    #[test]
    fn a_run_value_can_be_written_read_and_deleted() {
        // Our own test value name, so the real WekanzDeskmate value is untouched.
        let name = "WekanzDeskmateHostSelfTest";
        let command = format!("\"{}\"", std::env::current_exe().unwrap().display());
        set_value(name, Some(&command)).expect("write");
        assert_eq!(get_value(name), Some(command.clone()));

        set_value(name, Some(&format!("{command} --tray"))).expect("overwrite");
        assert_eq!(get_value(name), Some(format!("{command} --tray")));

        set_value(name, None).expect("delete");
        assert_eq!(get_value(name), None);
        // Deleting a missing value is not an error.
        set_value(name, None).expect("delete again");
    }

    #[cfg(windows)]
    #[test]
    fn a_missing_value_reads_as_none() {
        assert_eq!(get_value("WekanzDeskmateHostDefinitelyMissing"), None);
    }
}
