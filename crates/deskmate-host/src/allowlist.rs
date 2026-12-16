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

/// Why an edit to the list was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum EditError {
    /// Not a 9-digit device ID.
    Invalid,
    /// Already on the list.
    AlreadyListed,
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EditError::Invalid => f.write_str("a device ID has exactly 9 digits"),
            EditError::AlreadyListed => f.write_str("this device is already on the list"),
        }
    }
}

impl std::error::Error for EditError {}

/// What a user typed or pasted → the bare ID (`123 456 789` and `123-456-789`
/// both become `123456789`). Does not validate.
pub fn normalize_input(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect()
}

impl Allowlist {
    /// The listed IDs, sorted. Empty when open.
    pub fn ids(&self) -> Vec<String> {
        match self {
            Allowlist::Open => Vec::new(),
            Allowlist::Only(ids) => ids.iter().cloned().collect(),
        }
    }

    /// This list plus `id`. The first ID turns an open list into a
    /// restricted one.
    pub fn with_added(&self, id: &str) -> Result<Allowlist, EditError> {
        let id = normalize_input(id);
        if !is_valid_device_id(&id) {
            return Err(EditError::Invalid);
        }
        let mut ids: BTreeSet<String> = self.ids().into_iter().collect();
        if !ids.insert(id) {
            return Err(EditError::AlreadyListed);
        }
        Ok(Allowlist::Only(ids))
    }

    /// This list without `id`. Removing the last ID opens the list again
    /// (an empty file means "no restriction", never "nobody").
    pub fn with_removed(&self, id: &str) -> Allowlist {
        let mut ids: BTreeSet<String> = self.ids().into_iter().collect();
        ids.remove(id);
        if ids.is_empty() {
            Allowlist::Open
        } else {
            Allowlist::Only(ids)
        }
    }

    /// The file text for this list.
    pub fn render(&self) -> String {
        let mut text = String::from(
            "# Wekanz Deskmate — devices allowed to connect (one 9-digit ID per line).\n\
             # Managed from the host window; manual edits are fine too.\n",
        );
        for id in self.ids() {
            text.push_str(&id);
            text.push('\n');
        }
        text
    }

    /// Like [`Allowlist::load`], but a damaged or unreadable file is an
    /// error the editor can show, not a silent deny-all.
    pub fn load_for_edit(path: &Path) -> Result<Allowlist, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).map_err(|e| e.to_string()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Allowlist::Open),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Write the list to `path` (via a temporary file, so a crash never
    /// leaves half a list). An open list removes the file.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        match self {
            Allowlist::Open => match std::fs::remove_file(path) {
                Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            },
            Allowlist::Only(_) => {
                if let Some(parent) = path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)?;
                }
                let tmp = path.with_extension("txt.tmp");
                std::fs::write(&tmp, self.render())?;
                std::fs::rename(&tmp, path)
            }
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

    #[test]
    fn adding_the_first_id_restricts_and_removing_the_last_opens() {
        let list = Allowlist::open().with_added("123456789").unwrap();
        assert_eq!(list.ids(), ["123456789"]);
        assert!(!list.permits("987654321"));
        assert_eq!(list.with_removed("123456789"), Allowlist::Open);
    }

    #[test]
    fn typed_ids_are_normalised_and_checked() {
        let list = Allowlist::open();
        assert_eq!(
            list.with_added(" 123 456-789 ").unwrap().ids(),
            ["123456789"]
        );
        assert_eq!(list.with_added("12345"), Err(EditError::Invalid));
        assert_eq!(list.with_added("12345678a"), Err(EditError::Invalid));
        let one = list.with_added("123456789").unwrap();
        assert_eq!(one.with_added("123456789"), Err(EditError::AlreadyListed));
    }

    #[test]
    fn the_rendered_file_parses_back_to_the_same_list() {
        let list = Allowlist::only(["222222222", "111111111"]);
        let text = list.render();
        assert!(text.starts_with('#'));
        assert_eq!(Allowlist::parse(&text).unwrap(), list);
    }

    #[test]
    fn save_and_load_round_trip_and_an_open_list_removes_the_file() {
        let dir = std::env::temp_dir().join(format!("deskmate-al-{}", std::process::id()));
        let path = dir.join(FILE_NAME);
        let list = Allowlist::only(["111111111", "222222222"]);
        list.save(&path).unwrap();
        assert_eq!(Allowlist::load_for_edit(&path).unwrap(), list);
        assert_eq!(Allowlist::load(&path), list);
        Allowlist::Open.save(&path).unwrap();
        assert!(!path.exists());
        assert_eq!(Allowlist::load_for_edit(&path).unwrap(), Allowlist::Open);
        Allowlist::Open.save(&path).unwrap(); // already gone: still fine
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_file_is_an_error_for_the_editor() {
        let dir = std::env::temp_dir().join(format!("deskmate-al-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE_NAME);
        std::fs::write(&path, "123456789\nnot an id\n").unwrap();
        assert!(
            Allowlist::load_for_edit(&path)
                .unwrap_err()
                .contains("line 2")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
