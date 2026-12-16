//! Session logbook (F1-12, H-5).
//!
//! One line per session: when, who, what happened. **Never a secret**: the
//! logbook API does not even take a password (H-5 acceptance: "log tidak memuat
//! password/plaintext payload"), and `detail` is clipped to 200 bytes like
//! `BYE.reason_text`.
//!
//! Line format (key=value, space separated):
//!
//! ```text
//! ts=1797390000 viewer=123456789 client=0.1.0 result=accepted detail=password_only
//! ```

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Longest `detail` we keep (matches `BYE.reason_text`'s 200-byte cap).
pub const MAX_DETAIL_LEN: usize = 200;

/// One session line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEntry {
    /// Unix seconds, UTC.
    pub at_unix: u64,
    /// Remote (viewer) device ID; `"unknown"` when the handshake never got
    /// far enough to learn it.
    pub viewer_id: String,
    /// `HELLO.client_version`, or `"-"`.
    pub client: String,
    /// `accepted`, `auth_failed`, `busy`, `rejected`, `timeout`, `version_mismatch`, `closed`.
    pub result: String,
    /// Short free-form detail — never a secret, clipped to [`MAX_DETAIL_LEN`].
    pub detail: String,
}

impl SessionEntry {
    /// Build an entry for "now".
    pub fn now(viewer_id: &str, result: &str, detail: &str) -> SessionEntry {
        let at_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        SessionEntry {
            at_unix,
            viewer_id: clip(sanitize(viewer_id), 64),
            client: "-".to_owned(),
            result: clip(sanitize(result), 32),
            detail: clip(sanitize(detail), MAX_DETAIL_LEN),
        }
    }

    /// Attach the client version reported in `HELLO`.
    pub fn with_client(mut self, client: &str) -> SessionEntry {
        self.client = clip(sanitize(client), 64);
        self
    }

    /// The line written to disk (without the newline).
    pub fn line(&self) -> String {
        format!(
            "ts={} viewer={} client={} result={} detail={}",
            self.at_unix, self.viewer_id, self.client, self.result, self.detail
        )
    }
}

/// Keep one line one line: newlines and tabs become spaces.
fn sanitize(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c == '\n' || c == '\r' || c == '\t' {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// Clip to at most `max` bytes on a char boundary.
fn clip(text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Append-only logbook. Thread-safe.
#[derive(Debug)]
pub struct SessionLog {
    path: PathBuf,
    lock: Mutex<()>,
}

impl SessionLog {
    /// A logbook at `path` (the file is created on first append).
    pub fn new(path: impl Into<PathBuf>) -> SessionLog {
        SessionLog {
            path: path.into(),
            lock: Mutex::new(()),
        }
    }

    /// Where the logbook lives.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append one entry. Errors are returned, never panicked on.
    pub fn append(&self, entry: &SessionEntry) -> std::io::Result<()> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        writeln!(file, "{}", entry.line())?;
        file.flush()
    }

    /// Read the whole logbook back (empty when it does not exist yet).
    pub fn read_all(&self) -> std::io::Result<String> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => Ok(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(e),
        }
    }
}

/// The viewer IDs seen in a logbook's text, newest first, without repeats
/// (at most `limit`). Lets the host owner pick a device that just tried to
/// connect instead of typing its ID. Lines it cannot read are skipped.
pub fn recent_viewers(text: &str, limit: usize) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for line in text.lines().rev() {
        let Some(id) = line
            .split_whitespace()
            .find_map(|part| part.strip_prefix("viewer="))
        else {
            continue;
        };
        if deskmate_core::device_id::is_valid_device_id(id) && !seen.iter().any(|s| s == id) {
            seen.push(id.to_owned());
            if seen.len() == limit {
                break;
            }
        }
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("deskmate-host-log-{}-{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("sessions.log")
    }

    #[test]
    fn an_entry_round_trips_as_one_key_value_line() {
        let mut e = SessionEntry::now("123456789", "accepted", "password_only");
        e.at_unix = 1_700_000_000;
        e = e.with_client("0.1.0");
        assert_eq!(
            e.line(),
            "ts=1700000000 viewer=123456789 client=0.1.0 result=accepted detail=password_only"
        );
    }

    #[test]
    fn appends_accumulate_and_survive_a_new_logbook_handle() {
        let path = temp_path("append");
        let log = SessionLog::new(&path);
        log.append(&SessionEntry::now("111111111", "accepted", "run"))
            .unwrap();
        log.append(&SessionEntry::now("222222222", "busy", "another session"))
            .unwrap();

        // A fresh handle on the same file (the "host restarted" case).
        let reopened = SessionLog::new(&path);
        let text = reopened.read_all().unwrap();
        assert_eq!(text.lines().count(), 2, "{text}");
        assert!(text.contains("viewer=111111111"));
        assert!(text.contains("result=busy"));
    }

    #[test]
    fn a_missing_file_reads_as_empty() {
        let log = SessionLog::new(temp_path("missing"));
        assert_eq!(log.read_all().unwrap(), "");
    }

    #[test]
    fn newlines_and_long_details_cannot_break_the_line_format() {
        let detail = format!("line1\nline2\t{}", "x".repeat(500));
        let e = SessionEntry::now("123\n456", "accepted", &detail);
        let line = e.line();
        assert!(!line.contains('\n'), "detail must not inject a newline");
        assert!(!line.contains('\t'));
        assert_eq!(line.lines().count(), 1);
        assert!(e.detail.len() <= MAX_DETAIL_LEN);
        assert!(e.viewer_id == "123 456");
    }

    #[test]
    fn no_api_takes_a_password_so_a_password_cannot_end_up_in_the_log() {
        // Compile-time-ish guarantee plus a behavioural check: the only free
        // text we write is `detail`, and the caller controls it.
        let e = SessionEntry::now("123456789", "auth_failed", "password mismatch");
        assert!(!e.line().contains("password="));
        // The secret itself never enters by construction: nothing in this
        // module accepts a password. Prove it by writing a marker and checking
        // the log only has the marker we passed as detail.
        let path = temp_path("no-secret");
        let log = SessionLog::new(&path);
        log.append(&e).unwrap();
        let text = log.read_all().unwrap();
        assert_eq!(text.lines().count(), 1);
        assert!(text.contains("detail=password mismatch"));
    }

    #[test]
    fn recent_viewers_are_newest_first_unique_and_valid() {
        let text = "ts=1 viewer=111111111 client=0.1.0 result=accepted detail=x\n\
                    ts=2 viewer=unknown client= result=closed detail=x\n\
                    ts=3 viewer=222222222 client=0.1.0 result=rejected detail=x\n\
                    garbage line\n\
                    ts=4 viewer=111111111 client=0.1.0 result=accepted detail=x\n\
                    ts=5 viewer=333333333 client=0.1.0 result=accepted detail=x\n";
        assert_eq!(
            recent_viewers(text, 10),
            ["333333333", "111111111", "222222222"]
        );
        assert_eq!(recent_viewers(text, 2), ["333333333", "111111111"]);
        assert!(recent_viewers("", 5).is_empty());
    }
}
