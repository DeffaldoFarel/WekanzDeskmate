//! H-7 — optional allowlist of remote (viewer) device IDs.
//!
//! The host reads `allowed_ids.txt` from its data directory: one 9-digit ID
//! per line, `#` starts a comment, blank lines are ignored.
//!
//! * file missing or without any ID → **open**: every viewer with the right
//!   password may connect (the default, as in the PRD);
//! * file with IDs → **only those IDs** may connect;
//! * file unreadable or with a malformed line → **deny everyone** (fail
//!   closed: a typo must never silently widen access).
//!
//! The ID that is checked is derived from the viewer's public key *after*
//! the Noise handshake proved the viewer owns it, never the `viewer_id` text
//! the viewer claims in `HELLO`.

use std::collections::BTreeSet;
use std::fmt;
use std::io::ErrorKind;
use std::path::Path;

use deskmate_core::device_id::is_valid_device_id;

/// File name inside the host's data directory.
pub const FILE_NAME: &str = "allowed_ids.txt";

/// Who may connect.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Allowlist {
    /// No restriction beyond the password.
    #[default]
    Open,
    /// Only these IDs (possibly none, which denies everyone).
    Only(BTreeSet<String>),
}

/// A line that is not a 9-digit ID.
#[derive(Debug, PartialEq, Eq)]
pub struct ParseError {
    /// 1-based line number.
    pub line: usize,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {} is not a 9-digit device ID", self.line)
    }
}

impl std::error::Error for ParseError {}

impl Allowlist {
    /// No restriction.
    pub fn open() -> Self {
        Allowlist::Open
    }

    /// Only `ids`.
    pub fn only<I, S>(ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Allowlist::Only(ids.into_iter().map(Into::into).collect())
    }

    /// Parse the file's text. No IDs at all → [`Allowlist::Open`].
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        let mut ids = BTreeSet::new();
        for (i, raw) in text.lines().enumerate() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if !is_valid_device_id(line) {
                return Err(ParseError { line: i + 1 });
            }
            ids.insert(line.to_owned());
        }
        Ok(if ids.is_empty() {
            Allowlist::Open
        } else {
            Allowlist::Only(ids)
        })
    }

    /// Load `path`. Missing file → open; any other problem → deny everyone
    /// (and an error in the log).
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).unwrap_or_else(|e| {
                log::error!("{}: {e}; denying every viewer", path.display());
                Allowlist::Only(BTreeSet::new())
            }),
            Err(e) if e.kind() == ErrorKind::NotFound => Allowlist::Open,
            Err(e) => {
                log::error!("{}: {e}; denying every viewer", path.display());
                Allowlist::Only(BTreeSet::new())
            }
        }
    }

    /// May the viewer with this (verified) device ID connect?
    pub fn permits(&self, id: &str) -> bool {
        match self {
            Allowlist::Open => true,
            Allowlist::Only(ids) => ids.contains(id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_ids_means_open() {
        assert_eq!(Allowlist::parse("").unwrap(), Allowlist::Open);
        assert_eq!(
            Allowlist::parse("# nobody yet\n\n  \n").unwrap(),
            Allowlist::Open
        );
        assert!(Allowlist::Open.permits("123456789"));
    }

    #[test]
    fn listed_ids_are_the_only_ones_permitted() {
        let list = Allowlist::parse("123456789\n# keluarga\n  987654321  # HP kakak\n").unwrap();
        assert!(list.permits("123456789"));
        assert!(list.permits("987654321"));
        assert!(!list.permits("111111111"));
        assert!(!list.permits(""));
    }

    #[test]
    fn crlf_and_duplicates_are_fine() {
        let list = Allowlist::parse("123456789\r\n123456789\r\n").unwrap();
        assert_eq!(list, Allowlist::only(["123456789"]));
    }

    #[test]
    fn a_malformed_line_is_an_error_with_its_number() {
        assert_eq!(
            Allowlist::parse("123456789\nabc\n"),
            Err(ParseError { line: 2 })
        );
        assert_eq!(Allowlist::parse("12345678\n"), Err(ParseError { line: 1 }));
        assert_eq!(
            Allowlist::parse("1234567890\n"),
            Err(ParseError { line: 1 })
        );
    }

    #[test]
    fn load_is_open_when_missing_and_fails_closed_when_broken() {
        let dir = std::env::temp_dir().join(format!("deskmate-allow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let path = dir.join(FILE_NAME);
        assert_eq!(Allowlist::load(&path), Allowlist::Open, "missing = open");

        std::fs::write(&path, "123456789\n").unwrap();
        assert_eq!(Allowlist::load(&path), Allowlist::only(["123456789"]));

        std::fs::write(&path, "123456789\noops\n").unwrap();
        let broken = Allowlist::load(&path);
        assert!(!broken.permits("123456789"), "broken file denies everyone");
        assert!(!broken.permits("987654321"));

        // A directory where the file should be is an I/O error, not "missing".
        let as_dir = dir.join("as-dir");
        std::fs::create_dir_all(&as_dir).unwrap();
        assert!(!Allowlist::load(&as_dir).permits("123456789"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
