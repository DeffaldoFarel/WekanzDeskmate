//! At-rest storage of the host's unattended password (F1-4, PRD H-2).
//!
//! SPAKE2 needs the real password on the host (see ADR-0002 §3), so it cannot
//! be stored as a one-way hash. It is sealed with **Windows DPAPI**
//! (`CryptProtectData`, current-user scope) in
//! `%APPDATA%\Wekanz\Deskmate\password.bin`.
//!
//! File layout:
//!
//! ```text
//! DSMT-PW-DPAPI-1\n<DPAPI blob>
//! ```
//!
//! On non-Windows **debug** builds (Linux dev box / CI) a clearly-labelled
//! plaintext fallback is used so the code can be tested without Windows:
//!
//! ```text
//! DSMT-PW-DEV-1\n<password utf-8>
//! ```
//!
//! On non-Windows **release** builds storing a password is refused: a
//! production host must be Windows. Windows never accepts the dev format.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::error::ErrorCode;

/// Header for a DPAPI-sealed password file.
pub const HEADER_DPAPI: &[u8] = b"DSMT-PW-DPAPI-1\n";
/// Header for the non-Windows dev fallback.
pub const HEADER_DEV: &[u8] = b"DSMT-PW-DEV-1\n";

/// What went wrong with the password store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PasswordError {
    /// File could not be read or written.
    Io(String),
    /// The file is there but does not look like ours, or cannot be unsealed.
    Corrupt(String),
    /// This platform cannot store passwords (non-Windows release build).
    Unsupported,
}

impl PasswordError {
    /// Reason code. A corrupt store is a configuration problem.
    pub fn code(&self) -> ErrorCode {
        match self {
            PasswordError::Corrupt(_) => ErrorCode::ConfigInvalid,
            PasswordError::Unsupported => ErrorCode::ConfigInvalid,
            PasswordError::Io(_) => ErrorCode::Internal,
        }
    }
}

impl fmt::Display for PasswordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PasswordError::Io(m) => write!(f, "password store i/o: {m}"),
            PasswordError::Corrupt(m) => write!(f, "password store corrupt: {m}"),
            PasswordError::Unsupported => {
                f.write_str("password storage needs Windows DPAPI (not available on this platform)")
            }
        }
    }
}

impl std::error::Error for PasswordError {}

/// The host's unattended password, sealed at rest.
#[derive(Debug, Clone)]
pub struct PasswordStore {
    path: PathBuf,
}

impl PasswordStore {
    /// Store backed by `path`.
    pub fn new(path: impl Into<PathBuf>) -> PasswordStore {
        PasswordStore { path: path.into() }
    }

    /// `%APPDATA%\Wekanz\Deskmate\password.bin` (or the dev path elsewhere).
    pub fn default_path() -> Option<PathBuf> {
        #[cfg(windows)]
        {
            let appdata = std::env::var_os("APPDATA")?;
            Some(
                PathBuf::from(appdata)
                    .join("Wekanz")
                    .join("Deskmate")
                    .join("password.bin"),
            )
        }
        #[cfg(not(windows))]
        {
            let base = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
            Some(base.join("wekanz-deskmate").join("password.bin"))
        }
    }

    /// Default store for this user.
    pub fn default_store() -> Option<PasswordStore> {
        PasswordStore::default_path().map(PasswordStore::new)
    }

    /// Path of the backing file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Is a password set?
    pub fn has(&self) -> bool {
        self.path.exists()
    }

    /// Set the password. An empty password clears the store (mode: consent only).
    pub fn set(&self, password: &str) -> Result<(), PasswordError> {
        if password.is_empty() {
            return self.clear();
        }
        let bytes = self.seal(password.as_bytes())?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| PasswordError::Io(format!("{}: {e}", parent.display())))?;
        }
        std::fs::write(&self.path, &bytes)
            .map_err(|e| PasswordError::Io(format!("{}: {e}", self.path.display())))?;
        crate::identity::restrict_to_current_user_impl(&self.path).map_err(PasswordError::Io)
    }

    /// Read the password, `None` when no password is set.
    pub fn get(&self) -> Result<Option<String>, PasswordError> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(PasswordError::Io(format!("{}: {e}", self.path.display()))),
        };
        let plain = self.unseal(&bytes)?;
        String::from_utf8(plain)
            .map(Some)
            .map_err(|_| PasswordError::Corrupt("password is not valid UTF-8".to_owned()))
    }

    /// Remove the stored password (no-op when there is none).
    pub fn clear(&self) -> Result<(), PasswordError> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(PasswordError::Io(format!("{}: {e}", self.path.display()))),
        }
    }

    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, PasswordError> {
        #[cfg(windows)]
        {
            let blob = dpapi::protect(plain)?;
            let mut out = Vec::with_capacity(HEADER_DPAPI.len() + blob.len());
            out.extend_from_slice(HEADER_DPAPI);
            out.extend_from_slice(&blob);
            Ok(out)
        }
        #[cfg(all(not(windows), debug_assertions))]
        {
            let mut out = Vec::with_capacity(HEADER_DEV.len() + plain.len());
            out.extend_from_slice(HEADER_DEV);
            out.extend_from_slice(plain);
            Ok(out)
        }
        #[cfg(all(not(windows), not(debug_assertions)))]
        {
            let _ = plain;
            Err(PasswordError::Unsupported)
        }
    }

    fn unseal(&self, bytes: &[u8]) -> Result<Vec<u8>, PasswordError> {
        if let Some(blob) = bytes.strip_prefix(HEADER_DPAPI) {
            #[cfg(windows)]
            {
                return dpapi::unprotect(blob);
            }
            #[cfg(not(windows))]
            {
                let _ = blob;
                return Err(PasswordError::Unsupported);
            }
        }
        if let Some(text) = bytes.strip_prefix(HEADER_DEV) {
            #[cfg(all(not(windows), debug_assertions))]
            {
                return Ok(text.to_vec());
            }
            #[cfg(windows)]
            {
                let _ = text;
                return Err(PasswordError::Corrupt(
                    "dev-format password file refused on Windows".to_owned(),
                ));
            }
            #[cfg(all(not(windows), not(debug_assertions)))]
            {
                let _ = text;
                return Err(PasswordError::Unsupported);
            }
        }
        Err(PasswordError::Corrupt(
            "unknown password file header".to_owned(),
        ))
    }
}

/// Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`), current-user scope.
#[cfg(windows)]
mod dpapi {
    use super::PasswordError;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    fn last_error(what: &str) -> PasswordError {
        let code = std::io::Error::last_os_error();
        PasswordError::Io(format!("{what}: {code}"))
    }

    fn blob_from(data: &mut [u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_mut_ptr(),
        }
    }

    fn copy_and_free(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        // SAFETY: `out.pbData`/`out.cbData` were filled in by DPAPI and must be
        // released with `LocalFree`; we copy them out before freeing.
        unsafe {
            let slice = std::slice::from_raw_parts(out.pbData, out.cbData as usize);
            let copy = slice.to_vec();
            if !out.pbData.is_null() {
                LocalFree(out.pbData as *mut core::ffi::c_void);
            }
            copy
        }
    }

    pub(super) fn protect(plain: &[u8]) -> Result<Vec<u8>, PasswordError> {
        let mut input = plain.to_vec();
        let in_blob = blob_from(&mut input);
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        // SAFETY: `in_blob` points at `input` for the duration of the call;
        // `out` is a valid out-parameter; DPAPI allocates `out.pbData`.
        let ok = unsafe {
            CryptProtectData(
                &in_blob,
                std::ptr::null(), // szDataDescr
                std::ptr::null(), // pOptionalEntropy
                std::ptr::null(), // pvReserved
                std::ptr::null(), // pPromptStruct
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return Err(last_error("CryptProtectData"));
        }
        Ok(copy_and_free(out))
    }

    pub(super) fn unprotect(blob: &[u8]) -> Result<Vec<u8>, PasswordError> {
        let mut input = blob.to_vec();
        let in_blob = blob_from(&mut input);
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        // SAFETY: same shape as `protect`; DPAPI allocates `out.pbData`.
        let ok = unsafe {
            CryptUnprotectData(
                &in_blob,
                std::ptr::null_mut(), // ppszDataDescr
                std::ptr::null(),     // pOptionalEntropy
                std::ptr::null(),     // pvReserved
                std::ptr::null(),     // pPromptStruct
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return Err(PasswordError::Corrupt(format!(
                "CryptUnprotectData failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(copy_and_free(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT_TMP: AtomicU32 = AtomicU32::new(0);

    fn temp_store(tag: &str) -> (PasswordStore, PathBuf) {
        let n = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "deskmate-pw-test-{}-{}-{}",
            std::process::id(),
            tag,
            n
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("password.bin");
        (PasswordStore::new(&path), dir)
    }

    const PASSWORD: &str = "s3cret-kopi-2019!";

    #[test]
    fn set_then_get_round_trips() {
        let (store, dir) = temp_store("roundtrip");
        assert!(!store.has());
        assert_eq!(store.get().unwrap(), None);

        store.set(PASSWORD).unwrap();
        assert!(store.has());
        assert_eq!(store.get().unwrap().as_deref(), Some(PASSWORD));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_file_never_contains_the_plaintext() {
        let (store, dir) = temp_store("noplain");
        store.set(PASSWORD).unwrap();
        let raw = std::fs::read(store.path()).unwrap();
        assert!(
            !raw.windows(PASSWORD.len())
                .any(|w| w == PASSWORD.as_bytes()),
            "password plaintext found in the store file"
        );
        // Not even a piece of it longer than 4 chars.
        assert!(!raw.windows(5).any(|w| w == &PASSWORD.as_bytes()[..5]));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn get_shows_no_plaintext_in_debug_output() {
        let (store, dir) = temp_store("debug");
        store.set(PASSWORD).unwrap();
        let debug = format!("{store:?}");
        assert!(!debug.contains(PASSWORD));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn clear_removes_the_password() {
        let (store, dir) = temp_store("clear");
        store.set(PASSWORD).unwrap();
        store.clear().unwrap();
        assert!(!store.has());
        assert_eq!(store.get().unwrap(), None);
        // Clearing twice is fine.
        store.clear().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn empty_password_clears_the_store() {
        let (store, dir) = temp_store("empty");
        store.set(PASSWORD).unwrap();
        store.set("").unwrap();
        assert!(!store.has());
        assert_eq!(store.get().unwrap(), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn replacing_the_password_works() {
        let (store, dir) = temp_store("replace");
        store.set("first").unwrap();
        store.set("second-longer-password").unwrap();
        assert_eq!(
            store.get().unwrap().as_deref(),
            Some("second-longer-password")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unicode_password_round_trips() {
        let (store, dir) = temp_store("unicode");
        let pw = "rahasia-日本語-üñí";
        store.set(pw).unwrap();
        assert_eq!(store.get().unwrap().as_deref(), Some(pw));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unknown_header_is_reported_as_corrupt() {
        let (store, dir) = temp_store("corrupt");
        std::fs::write(store.path(), b"not our format").unwrap();
        let err = store.get().unwrap_err();
        assert!(matches!(err, PasswordError::Corrupt(_)), "{err:?}");
        assert_eq!(err.code(), ErrorCode::ConfigInvalid);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_truncated_blob_is_corrupt_not_a_panic() {
        let (store, dir) = temp_store("truncated");
        store.set(PASSWORD).unwrap();
        let mut raw = std::fs::read(store.path()).unwrap();
        raw.truncate(HEADER_DPAPI.len() + 3);
        std::fs::write(store.path(), &raw).unwrap();
        let err = store.get();
        #[cfg(windows)]
        assert!(matches!(err, Err(PasswordError::Corrupt(_))), "{err:?}");
        #[cfg(not(windows))]
        {
            // dev plaintext format would just be short text; here it is the
            // DPAPI header which cannot be opened off-Windows.
            assert!(matches!(err, Err(PasswordError::Unsupported)), "{err:?}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_blob_has_the_dpapi_header() {
        let (store, dir) = temp_store("header");
        store.set(PASSWORD).unwrap();
        let raw = std::fs::read(store.path()).unwrap();
        assert!(raw.starts_with(HEADER_DPAPI));
        assert!(raw.len() > HEADER_DPAPI.len() + 32, "dpapi blob is real");
        eprintln!(
            "dpapi file {} bytes, header {:?}, blob starts {:02x?}",
            raw.len(),
            String::from_utf8_lossy(&raw[..HEADER_DPAPI.len()]),
            &raw[HEADER_DPAPI.len()..HEADER_DPAPI.len() + 8]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn dev_plaintext_file_is_refused_on_windows() {
        let (store, dir) = temp_store("devrefuse");
        let mut raw = HEADER_DEV.to_vec();
        raw.extend_from_slice(b"plain");
        std::fs::write(store.path(), raw).unwrap();
        let err = store.get().unwrap_err();
        assert!(matches!(err, PasswordError::Corrupt(_)), "{err:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn stored_file_acl_is_current_user_only() {
        let (store, dir) = temp_store("acl");
        store.set(PASSWORD).unwrap();
        let output = std::process::Command::new("icacls")
            .arg(store.path())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).to_string();
        assert!(!text.contains("Everyone"), "ACL too wide:\n{text}");
        assert!(!text.contains("BUILTIN\\Users"), "ACL too wide:\n{text}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_blob_sealed_by_another_scope_does_not_open() {
        // A random blob with our header is not a valid DPAPI blob.
        let (store, dir) = temp_store("garbage");
        let mut raw = HEADER_DPAPI.to_vec();
        raw.extend_from_slice(&[0xde; 48]);
        std::fs::write(store.path(), raw).unwrap();
        let err = store.get().unwrap_err();
        assert!(matches!(err, PasswordError::Corrupt(_)), "{err:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn default_path_ends_with_password_bin() {
        if let Some(path) = PasswordStore::default_path() {
            assert_eq!(path.file_name().unwrap(), "password.bin");
        }
    }
}
