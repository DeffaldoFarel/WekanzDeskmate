//! Device identity: Ed25519 keypair, its at-rest storage, and the 9-digit ID
//! derived from the public key (F1-2, H-1, ADR-0002 §5).
//!
//! The identity file lives at `%APPDATA%\Wekanz\Deskmate\identity.key`
//! (`default_identity_path`). It holds **only the 32-byte seed** as hex text:
//!
//! ```text
//! deskmate-identity-v1
//! <64 hex chars>
//! ```
//!
//! Rules:
//!
//! * **Never regenerate silently.** If the file exists but is corrupt the
//!   loader returns an error: a fresh keypair would mean a new device ID and
//!   every peer's saved ID would stop matching.
//! * **User-only access.** On Windows the file's ACL is replaced with a single
//!   ACE for the current user (`icacls /inheritance:r`); on Unix it is 0600.
//! * The public key is not a secret; the seed is.

use std::fmt;
use std::path::{Path, PathBuf};

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use sha2::{Digest, Sha256};

use crate::device_id::device_id_from_pubkey;
use crate::error::ErrorCode;

/// First line of the identity file.
pub const FILE_HEADER: &str = "deskmate-identity-v1";
/// Size of the secret seed in bytes.
pub const SEED_LEN: usize = 32;
/// Size of the public key in bytes.
pub const PUBKEY_LEN: usize = 32;
/// Size of an Ed25519 signature in bytes.
pub const SIGNATURE_LEN: usize = 64;
/// Size of `host_fingerprint` (`docs/protocol.md` §4).
pub const FINGERPRINT_LEN: usize = 16;

/// What went wrong reading, writing or parsing an identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityError {
    /// File could not be read or written.
    Io(String),
    /// File exists but its content is not a valid identity file.
    Corrupt(String),
    /// The operating system did not hand out randomness.
    Rng(String),
    /// Could not restrict the file's permissions.
    Permissions(String),
}

impl IdentityError {
    /// Reason code to log / surface. A corrupt identity file is a local
    /// configuration problem; everything else is unexpected.
    pub fn code(&self) -> ErrorCode {
        match self {
            IdentityError::Corrupt(_) => ErrorCode::ConfigInvalid,
            _ => ErrorCode::Internal,
        }
    }
}

impl fmt::Display for IdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IdentityError::Io(m) => write!(f, "identity i/o: {m}"),
            IdentityError::Corrupt(m) => write!(f, "identity file corrupt: {m}"),
            IdentityError::Rng(m) => write!(f, "no randomness available: {m}"),
            IdentityError::Permissions(m) => write!(f, "could not restrict identity file: {m}"),
        }
    }
}

impl std::error::Error for IdentityError {}

/// A device's Ed25519 identity.
///
/// Clone is deliberately not derived: the seed should not be copied around by
/// accident. Callers that need a handle pass `&DeviceIdentity`.
pub struct DeviceIdentity {
    signing: SigningKey,
}

impl fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never print the seed.
        f.debug_struct("DeviceIdentity")
            .field("public", &hex(&self.public_key()))
            .field("device_id", &self.device_id())
            .finish()
    }
}

impl DeviceIdentity {
    /// Generate a new identity from the OS CSPRNG.
    pub fn generate() -> Result<DeviceIdentity, IdentityError> {
        let mut seed = [0u8; SEED_LEN];
        getrandom::fill(&mut seed).map_err(|e| IdentityError::Rng(e.to_string()))?;
        Ok(DeviceIdentity::from_seed(&seed))
    }

    /// Build an identity from a 32-byte seed (deterministic).
    pub fn from_seed(seed: &[u8; SEED_LEN]) -> DeviceIdentity {
        DeviceIdentity {
            signing: SigningKey::from_bytes(seed),
        }
    }

    /// The 32-byte seed. Only the storage layer should call this.
    fn seed(&self) -> [u8; SEED_LEN] {
        self.signing.to_bytes()
    }

    /// Ed25519 public key.
    pub fn public_key(&self) -> [u8; PUBKEY_LEN] {
        self.signing.verifying_key().to_bytes()
    }

    /// The 9-digit device ID (H-1) — derived from the public key (F0-5).
    pub fn device_id(&self) -> String {
        device_id_from_pubkey(&self.public_key())
    }

    /// `SHA-256(public_key)[0..16]`, the value shown to a viewer in
    /// `AUTH_CHALLENGE.host_fingerprint` (`docs/protocol.md` §4).
    pub fn host_fingerprint(&self) -> [u8; FINGERPRINT_LEN] {
        fingerprint(&self.public_key())
    }

    /// Sign a message (used for `0x05xx` server messages and tests).
    pub fn sign(&self, message: &[u8]) -> [u8; SIGNATURE_LEN] {
        self.signing.sign(message).to_bytes()
    }

    /// X25519 secret scalar for the Noise handshake (F1-3).
    ///
    /// Derived from the Ed25519 seed (the standard Ed25519→X25519 conversion),
    /// so one identity serves both signing and the Noise static key.
    pub fn x25519_secret(&self) -> [u8; 32] {
        self.signing.to_scalar_bytes()
    }

    /// X25519 public key matching [`DeviceIdentity::x25519_secret`].
    pub fn x25519_public(&self) -> [u8; 32] {
        self.signing.verifying_key().to_montgomery().to_bytes()
    }

    /// Public key as the verifying key type.
    pub fn verifying_key(&self) -> VerifyingKey {
        self.signing.verifying_key()
    }

    /// Load the identity at `path`, creating and saving a fresh one if the file
    /// does not exist.
    ///
    /// A file that exists but cannot be parsed is an error — never replaced.
    pub fn load_or_create(path: &Path) -> Result<DeviceIdentity, IdentityError> {
        match std::fs::read_to_string(path) {
            Ok(text) => DeviceIdentity::from_file_text(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let identity = DeviceIdentity::generate()?;
                identity.save(path)?;
                Ok(identity)
            }
            Err(e) => Err(IdentityError::Io(format!("{}: {e}", path.display()))),
        }
    }

    /// Build an identity from a 64-character hex seed (the same text as the
    /// second line of the identity file). Used when the seed lives outside a
    /// file — on Android it is wrapped by an Android Keystore key and only
    /// decrypted into memory.
    pub fn from_seed_hex(text: &str) -> Result<DeviceIdentity, IdentityError> {
        let seed = parse_seed_hex(text.trim())?;
        Ok(DeviceIdentity::from_seed(&seed))
    }

    /// Read the identity file's text form.
    pub fn from_file_text(text: &str) -> Result<DeviceIdentity, IdentityError> {
        let mut lines = text.lines().filter(|l| !l.trim().is_empty());
        let header = lines
            .next()
            .ok_or_else(|| IdentityError::Corrupt("file is empty".to_owned()))?;
        if header.trim() != FILE_HEADER {
            return Err(IdentityError::Corrupt(format!(
                "expected header {FILE_HEADER:?}, found {header:?}"
            )));
        }
        let hex_seed = lines
            .next()
            .ok_or_else(|| IdentityError::Corrupt("missing key line".to_owned()))?;
        if lines.next().is_some() {
            return Err(IdentityError::Corrupt(
                "unexpected extra lines after the key".to_owned(),
            ));
        }
        let seed = parse_seed_hex(hex_seed.trim())?;
        Ok(DeviceIdentity::from_seed(&seed))
    }

    /// Serialize to the file text form.
    pub fn to_file_text(&self) -> String {
        format!("{FILE_HEADER}\n{}\n", hex(&self.seed()))
    }

    /// Write the identity to `path`, creating parent directories, and restrict
    /// the file to the current user.
    pub fn save(&self, path: &Path) -> Result<(), IdentityError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| IdentityError::Io(format!("{}: {e}", parent.display())))?;
        }
        std::fs::write(path, self.to_file_text())
            .map_err(|e| IdentityError::Io(format!("{}: {e}", path.display())))?;
        restrict_to_current_user_impl(path).map_err(IdentityError::Permissions)
    }
}

/// `SHA-256(pubkey)[0..16]`.
pub fn fingerprint(public_key: &[u8; PUBKEY_LEN]) -> [u8; FINGERPRINT_LEN] {
    let digest = Sha256::digest(public_key);
    let mut out = [0u8; FINGERPRINT_LEN];
    out.copy_from_slice(&digest[..FINGERPRINT_LEN]);
    out
}

/// Convert an Ed25519 public key to the matching X25519 public key.
///
/// Used to check that the Noise static key a peer handshook with is the same
/// key it advertises as `viewer_pubkey` / `host_pubkey` (`docs/protocol.md`
/// §4). `None` when the bytes are not a valid Ed25519 point.
pub fn x25519_public_from_ed25519(public_key: &[u8; PUBKEY_LEN]) -> Option<[u8; 32]> {
    let verifying = VerifyingKey::from_bytes(public_key).ok()?;
    Some(verifying.to_montgomery().to_bytes())
}

/// Verify an Ed25519 signature made by `public_key` (used by the server on
/// `REGISTER` in F1-6).
pub fn verify_signature(
    public_key: &[u8; PUBKEY_LEN],
    message: &[u8],
    signature: &[u8; SIGNATURE_LEN],
) -> bool {
    let Ok(verifying) = VerifyingKey::from_bytes(public_key) else {
        return false;
    };
    let sig = Signature::from_bytes(signature);
    verifying.verify(message, &sig).is_ok()
}

/// Where the identity file lives.
///
/// Windows: `%APPDATA%\Wekanz\Deskmate\identity.key`.
/// Elsewhere (dev/tests): `$XDG_CONFIG_HOME/wekanz-deskmate/identity.key` or
/// `$HOME/.config/wekanz-deskmate/identity.key`.
pub fn default_identity_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let appdata = std::env::var_os("APPDATA")?;
        Some(
            PathBuf::from(appdata)
                .join("Wekanz")
                .join("Deskmate")
                .join("identity.key"),
        )
    }
    #[cfg(not(windows))]
    {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("wekanz-deskmate").join("identity.key"))
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from_digit((byte >> 4) as u32, 16).unwrap_or('0'));
        out.push(char::from_digit((byte & 0x0f) as u32, 16).unwrap_or('0'));
    }
    out
}

fn parse_seed_hex(text: &str) -> Result<[u8; SEED_LEN], IdentityError> {
    if text.len() != SEED_LEN * 2 {
        return Err(IdentityError::Corrupt(format!(
            "key line must be {} hex characters, got {}",
            SEED_LEN * 2,
            text.len()
        )));
    }
    let mut out = [0u8; SEED_LEN];
    let bytes = text.as_bytes();
    for i in 0..SEED_LEN {
        let hi = hex_val(bytes[i * 2])
            .ok_or_else(|| IdentityError::Corrupt("non-hex character in key".to_owned()))?;
        let lo = hex_val(bytes[i * 2 + 1])
            .ok_or_else(|| IdentityError::Corrupt("non-hex character in key".to_owned()))?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Make the file readable only by the current user (used by `identity` and the
/// password store). Windows: `icacls <file> /inheritance:r /grant:r <USER>:F`
/// leaves a single full-control ACE for the current user; Unix: mode 0600.
pub(crate) fn restrict_to_current_user_impl(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        let user = std::env::var("USERNAME").map_err(|_| "USERNAME is not set".to_owned())?;
        let output = std::process::Command::new("icacls")
            .arg(path)
            .args(["/inheritance:r", "/grant:r", &format!("{user}:F")])
            .output()
            .map_err(|e| format!("icacls failed to start: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "icacls exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    // 32 bytes of 0xaa, the same seed family used by device_id's pinned vectors.
    const SEED_A: [u8; 32] = [0xaa; 32];
    const SEED_B: [u8; 32] = [0xbb; 32];

    static NEXT_TMP: AtomicU32 = AtomicU32::new(0);

    fn temp_path(tag: &str) -> PathBuf {
        let n = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "deskmate-identity-test-{}-{}-{}",
            std::process::id(),
            tag,
            n
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("identity.key")
    }

    #[test]
    fn generate_yields_valid_9_digit_id() {
        let identity = DeviceIdentity::generate().unwrap();
        let id = identity.device_id();
        assert_eq!(id.len(), 9);
        assert!(crate::is_valid_device_id(&id));
        assert_eq!(identity.public_key().len(), 32);
    }

    #[test]
    fn generate_is_random() {
        let a = DeviceIdentity::generate().unwrap();
        let b = DeviceIdentity::generate().unwrap();
        assert_ne!(a.public_key(), b.public_key());
        assert_ne!(a.device_id(), b.device_id());
    }

    #[test]
    fn same_seed_gives_same_id_and_pubkey() {
        let a = DeviceIdentity::from_seed(&SEED_A);
        let b = DeviceIdentity::from_seed(&SEED_A);
        assert_eq!(a.public_key(), b.public_key());
        assert_eq!(a.device_id(), b.device_id());
        // Pinned vector: the ID is derived from the *public key* (not the seed),
        // and Ed25519 key derivation is deterministic, so this value is stable.
        assert_eq!(a.device_id(), "928709851");
        // And it really is device_id_from_pubkey(pubkey), nothing else.
        assert_eq!(a.device_id(), device_id_from_pubkey(&a.public_key()));
    }

    #[test]
    fn different_seeds_give_different_ids() {
        let a = DeviceIdentity::from_seed(&SEED_A);
        let b = DeviceIdentity::from_seed(&SEED_B);
        assert_ne!(a.device_id(), b.device_id());
        assert_ne!(a.public_key(), b.public_key());
        assert_eq!(b.device_id(), "536011031");
    }

    #[test]
    fn fingerprint_is_16_bytes_of_sha256_of_pubkey() {
        let identity = DeviceIdentity::from_seed(&SEED_A);
        let fp = identity.host_fingerprint();
        assert_eq!(fp.len(), 16);
        let digest = Sha256::digest(identity.public_key());
        assert_eq!(&fp[..], &digest[..16]);
    }

    #[test]
    fn sign_and_verify_round_trip() {
        let identity = DeviceIdentity::from_seed(&SEED_A);
        let message = b"REGISTER deskmate";
        let sig = identity.sign(message);
        assert_eq!(sig.len(), 64);
        assert!(verify_signature(&identity.public_key(), message, &sig));
        // Tampered message / signature / wrong key all fail.
        assert!(!verify_signature(
            &identity.public_key(),
            b"REGISTER deskmate!",
            &sig
        ));
        let mut bad = sig;
        bad[0] ^= 0xff;
        assert!(!verify_signature(&identity.public_key(), message, &bad));
        let other = DeviceIdentity::from_seed(&SEED_B);
        assert!(!verify_signature(&other.public_key(), message, &sig));
    }

    #[test]
    fn file_text_round_trips() {
        let identity = DeviceIdentity::from_seed(&SEED_A);
        let text = identity.to_file_text();
        assert!(text.starts_with(FILE_HEADER));
        let back = DeviceIdentity::from_file_text(&text).unwrap();
        assert_eq!(back.public_key(), identity.public_key());
        assert_eq!(back.device_id(), identity.device_id());
    }

    #[test]
    fn a_seed_hex_parses_to_the_same_identity() {
        let identity = DeviceIdentity::from_seed(&SEED_A);
        let lower = hex(&SEED_A);
        let parsed = DeviceIdentity::from_seed_hex(&lower).unwrap();
        assert_eq!(parsed.public_key(), identity.public_key());
        assert_eq!(parsed.device_id(), identity.device_id());
        // Uppercase hex is the same seed; a wrong length or non-hex is corrupt.
        let upper = DeviceIdentity::from_seed_hex(&lower.to_uppercase()).unwrap();
        assert_eq!(upper.device_id(), identity.device_id());
        assert!(matches!(
            DeviceIdentity::from_seed_hex(&lower[..60]),
            Err(IdentityError::Corrupt(_))
        ));
    }

    #[test]
    fn file_text_tolerates_blank_lines_and_crlf() {
        let identity = DeviceIdentity::from_seed(&SEED_A);
        let seed_hex = hex(&identity.seed());
        let text = format!("\r\n{FILE_HEADER}\r\n\r\n{seed_hex}\r\n\r\n");
        let back = DeviceIdentity::from_file_text(&text).unwrap();
        assert_eq!(back.device_id(), identity.device_id());
    }

    #[test]
    fn corrupt_files_are_rejected() {
        let seed_hex = hex(&SEED_A);
        let cases = [
            String::new(),
            "wrong-header\n00\n".to_owned(),
            format!("{FILE_HEADER}\n"),
            format!("{FILE_HEADER}\n{}\n", &seed_hex[..60]), // too short
            format!("{FILE_HEADER}\n{}\n", "z".repeat(64)),  // non-hex
            format!("{FILE_HEADER}\n{seed_hex}\nextra\n"),   // extra line
        ];
        for text in cases {
            let err = DeviceIdentity::from_file_text(&text).unwrap_err();
            assert!(
                matches!(err, IdentityError::Corrupt(_)),
                "expected corrupt for {:?}, got {err:?}",
                &text[..text.len().min(40)]
            );
            assert_eq!(err.code(), ErrorCode::ConfigInvalid);
        }
    }

    #[test]
    fn load_or_create_creates_then_loads_the_same_identity() {
        let path = temp_path("create");
        let first = DeviceIdentity::load_or_create(&path).unwrap();
        assert!(path.exists());
        let second = DeviceIdentity::load_or_create(&path).unwrap();
        assert_eq!(first.public_key(), second.public_key());
        assert_eq!(first.device_id(), second.device_id());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn load_or_create_never_overwrites_a_corrupt_file() {
        let path = temp_path("corrupt");
        std::fs::write(&path, "garbage\n").unwrap();
        let err = DeviceIdentity::load_or_create(&path).unwrap_err();
        assert!(matches!(err, IdentityError::Corrupt(_)));
        // The file is untouched, so a human can inspect it.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "garbage\n");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn save_creates_parent_directories() {
        let path = temp_path("mkdir")
            .join("nested")
            .join("deeper")
            .join("identity.key");
        let identity = DeviceIdentity::from_seed(&SEED_A);
        identity.save(&path).unwrap();
        assert!(path.exists());
        let loaded = DeviceIdentity::load_or_create(&path).unwrap();
        assert_eq!(loaded.device_id(), identity.device_id());
        let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn debug_output_does_not_leak_the_seed() {
        let identity = DeviceIdentity::from_seed(&SEED_A);
        let text = format!("{identity:?}");
        assert!(text.contains("DeviceIdentity"));
        assert!(
            !text.contains("aaaaaaaa"),
            "seed leaked in debug output: {text}"
        );
        assert!(!text.contains(&hex(&SEED_A)));
    }

    #[cfg(unix)]
    #[test]
    fn saved_file_is_0600_on_unix() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_path("mode");
        DeviceIdentity::from_seed(&SEED_A).save(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn saved_file_acl_is_current_user_only() {
        let path = temp_path("acl");
        DeviceIdentity::from_seed(&SEED_A).save(&path).unwrap();
        let output = std::process::Command::new("icacls")
            .arg(&path)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).to_string();
        assert!(
            !text.contains("Everyone") && !text.contains("BUILTIN\\Users"),
            "ACL still grants other principals:\n{text}"
        );
        let user = std::env::var("USERNAME").unwrap();
        assert!(text.contains(&user), "ACL is missing {user}:\n{text}");
        eprintln!("icacls output for {}\n{text}", path.display());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn load_or_create_prints_the_real_id() {
        let path = temp_path("show");
        let identity = DeviceIdentity::load_or_create(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        eprintln!(
            "identity file {} ->\n{}device_id={} pubkey_prefix={}",
            path.display(),
            text,
            identity.device_id(),
            &hex(&identity.public_key())[..16],
        );
        // The ID is never written into the file: it is derived from the public key.
        assert!(!text.contains(&identity.device_id()));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn default_identity_path_ends_with_identity_key() {
        if let Some(path) = default_identity_path() {
            assert_eq!(path.file_name().unwrap(), "identity.key");
        }
    }
}
