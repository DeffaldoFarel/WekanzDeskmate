//! Lock-screen helper transport (F1-14b, ADR-0003).
//!
//! Channel between the interactive host process and the LocalSystem helper
//! service. Transport: a localhost TCP listener using **only loopback IPv4**
//! (`127.0.0.1`) and an ephemeral port. The listener is never bound to a
//! non-loopback address, so nothing on the LAN can reach it. On top of the
//! connection the client presents a per-session token: 16 random bytes the
//! host generates and hands to the helper when it *starts* it, so the helper
//! only accepts commands from the host instance that launched it this boot.
//!
//! Wire format (all lines are UTF-8, LF-terminated, one JSON object per line
//! for commands; frames travel as one line of base64-free hex JPEG bytes):
//!
//! ```text
//! client -> AUTH <32 hex token>\n
//! server -> OK\n                    (or ERR <message>\n then close)
//! client -> {"type":"frame"}\n
//! server -> FRAME <seq> <hex jpeg>\n      | TIMEOUT\n        | ERR <message>\n
//! client -> {"type":"input","events":[ ... InjectedEvent JSON ... ]}\n
//! server -> OK | ERR <message>\n
//! client -> {"type":"quit"}\n
//! ```
//!
//! Commands are answered in order on the same connection; the host keeps one
//! connection per session.

#![cfg(windows)]

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
use windows::Win32::Security::{
    AdjustTokenPrivileges, DuplicateTokenEx, GetTokenInformation, LUID_AND_ATTRIBUTES,
    LookupAccountSidW, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, SID_NAME_USE,
    SecurityImpersonation, TOKEN_ACCESS_MASK, TOKEN_ADJUST_PRIVILEGES, TOKEN_ALL_ACCESS,
    TOKEN_DUPLICATE, TOKEN_ELEVATION, TOKEN_PRIVILEGES, TOKEN_QUERY, TOKEN_USER, TokenElevation,
    TokenPrimary, TokenSessionId, TokenUser,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessWithTokenW, GetCurrentProcess, LOGON_WITH_PROFILE, OpenProcess,
    OpenProcessToken, PROCESS_ACCESS_RIGHTS, PROCESS_INFORMATION, PROCESS_NAME_FORMAT,
    PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, STARTF_USESHOWWINDOW, TerminateProcess,
};

use crate::input::InjectedEvent;
use crate::lock_capture::LockCapture;
use crate::lock_input::send_events_on_desktop;

/// Default per-request budget on the helper side.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Result of one framed request from the helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperReply {
    /// A JPEG frame (hex-decoded) with the helper-side sequence number.
    Frame { seq: u32, jpeg: Vec<u8> },
    /// No desktop change within the helper's wait budget.
    Timeout,
}

/// Why the helper channel failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperError {
    /// TCP-level problem (connect/bind/read/write).
    Io(String),
    /// The helper answered ERR (message preserved).
    Refused(String),
    /// AUTH was rejected (token mismatch).
    BadToken,
    /// Malformed reply line.
    Protocol(String),
}

impl std::fmt::Display for HelperError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HelperError::Io(m) => write!(f, "helper i/o: {m}"),
            HelperError::Refused(m) => write!(f, "helper refused: {m}"),
            HelperError::BadToken => f.write_str("helper rejected the session token"),
            HelperError::Protocol(m) => write!(f, "helper protocol: {m}"),
        }
    }
}

impl std::error::Error for HelperError {}

/// One authenticated connection to the helper. `Send` so a session thread can
/// own it; the inner reader/writer share one socket.
#[derive(Debug)]
pub struct HelperClient {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
}

impl HelperClient {
    /// Host side of the channel: wait for the SYSTEM helper to connect to the
    /// loopback listener the host owns, check its `AUTH` line and answer `OK`.
    ///
    /// The host keeps the listening socket from before the spawn, so no other
    /// local process can grab the port in between and learn the token.
    /// Wait up to `budget` for the SYSTEM helper to connect to `listener` (a
    /// loopback socket the host bound before spawning it) and authenticate
    /// its `AUTH` line with `token`.
    pub fn accept_from(
        listener: &TcpListener,
        token: &[u8; 16],
        budget: Duration,
    ) -> Result<HelperClient, HelperError> {
        Self::accept_until(listener, token, Instant::now() + budget)
    }

    fn accept_until(
        listener: &TcpListener,
        token: &[u8; 16],
        deadline: Instant,
    ) -> Result<HelperClient, HelperError> {
        listener
            .set_nonblocking(true)
            .map_err(|e| HelperError::Io(format!("helper listener nonblocking: {e}")))?;
        loop {
            match listener.accept() {
                Ok((mut stream, _peer)) => {
                    let _ = stream.set_nonblocking(false);
                    let mut reader = BufReader::new(
                        stream
                            .try_clone()
                            .map_err(|e| HelperError::Io(format!("clone stream: {e}")))?,
                    );
                    let mut line = String::new();
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                    let n = reader
                        .read_line(&mut line)
                        .map_err(|e| HelperError::Io(format!("read auth: {e}")))?;
                    if n == 0 {
                        return Err(HelperError::Io(
                            "helper closed the connection before auth".to_owned(),
                        ));
                    }
                    let presented = line.trim().strip_prefix("AUTH ").unwrap_or("").trim();
                    if presented != hex16(token) {
                        let _ = stream.write_all(b"ERR bad token\n");
                        return Err(HelperError::BadToken);
                    }
                    stream
                        .write_all(b"OK\n")
                        .map_err(|e| HelperError::Io(format!("write ok: {e}")))?;
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
                    return Ok(HelperClient { stream, reader });
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return Err(HelperError::Io(
                            "helper did not connect to the host listener in time".to_owned(),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(HelperError::Io(format!("helper accept: {e}"))),
            }
        }
    }

    /// Ask for the next frame. `Timeout` is a normal outcome (static screen).
    pub fn frame(&mut self) -> Result<HelperReply, HelperError> {
        self.write_line("{\"type\":\"frame\"}")?;
        let line = self.read_line()?;
        if line == "TIMEOUT" {
            return Ok(HelperReply::Timeout);
        }
        if let Some(rest) = line.strip_prefix("FRAME ") {
            let mut parts = rest.splitn(2, ' ');
            let seq_s = parts.next().unwrap_or("");
            let hex = parts.next().unwrap_or("");
            let seq: u32 = seq_s
                .parse()
                .map_err(|_| HelperError::Protocol(format!("bad frame seq: {seq_s:?}")))?;
            let jpeg =
                unhex(hex).map_err(|m| HelperError::Protocol(format!("bad frame hex: {m}")))?;
            return Ok(HelperReply::Frame { seq, jpeg });
        }
        if let Some(m) = line.strip_prefix("ERR ") {
            return Err(HelperError::Refused(m.to_owned()));
        }
        Err(HelperError::Protocol(format!(
            "unexpected frame reply: {line:?}"
        )))
    }

    /// Tell the helper how to encode what it captures (`max_edge` 0 = native,
    /// `quality` 0 = unchanged). Without this the lock screen is streamed at the
    /// full native size and the relay link backs up.
    pub fn set_options(&mut self, max_edge: u16, quality: u8) -> Result<(), HelperError> {
        self.write_line(&format!(
            "{{\"type\":\"opts\",\"max_edge\":{max_edge},\"quality\":{quality}}}"
        ))?;
        let line = self.read_line()?;
        if line == "OK" {
            return Ok(());
        }
        Err(HelperError::Protocol(format!(
            "unexpected opts reply: {line:?}"
        )))
    }

    /// Forward a batch of input events to the secure desktop.
    pub fn input(&mut self, events: &[InjectedEvent]) -> Result<(), HelperError> {
        let mut out = String::from("{\"type\":\"input\",\"events\":[");
        for (i, e) in events.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&event_json(e));
        }
        out.push_str("]}");
        self.write_line(&out)?;
        let line = self.read_line()?;
        if line == "OK" {
            return Ok(());
        }
        if let Some(m) = line.strip_prefix("ERR ") {
            return Err(HelperError::Refused(m.to_owned()));
        }
        Err(HelperError::Protocol(format!(
            "unexpected input reply: {line:?}"
        )))
    }

    /// Ask the helper to exit (stop flag on its side).
    pub fn quit(&mut self) {
        let _ = self.write_line("{\"type\":\"quit\"}");
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }

    fn write_line(&mut self, line: &str) -> Result<(), HelperError> {
        self.stream
            .write_all(line.as_bytes())
            .and_then(|_| self.stream.write_all(b"\n"))
            .map_err(|e| HelperError::Io(format!("write: {e}")))
    }

    fn read_line(&mut self) -> Result<String, HelperError> {
        let mut line = String::new();
        let n = self
            .reader
            .read_line(&mut line)
            .map_err(|e| HelperError::Io(format!("read: {e}")))?;
        if n == 0 {
            return Err(HelperError::Io("helper closed the connection".to_owned()));
        }
        Ok(line.trim_end_matches(['\r', '\n']).to_owned())
    }
}

/// Handle to the spawned SYSTEM helper process and the host-owned loopback
/// listener the helper connects back to.
pub struct HelperHandle {
    listener: TcpListener,
    port: u16,
    process_pid: u32,
}

impl HelperHandle {
    /// Loopback port the host listens on for the helper connection.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Wait for the SYSTEM helper to connect, authenticate it with `token`
    /// and return the authenticated channel. The listener was bound before
    /// the helper was spawned and never leaves the host, so no other local
    /// process can take the port over in between and read the token.
    pub fn accept_client(
        &self,
        token: &[u8; 16],
        budget: Duration,
    ) -> Result<HelperClient, HelperError> {
        HelperClient::accept_from(&self.listener, token, budget)
    }

    /// Terminate the helper process (best effort). The host normally asks
    /// the helper to quit over the authenticated channel first; this is
    /// the fallback that guarantees no orphan SYSTEM process survives.
    pub fn stop(self) {
        terminate_helper_process(self.process_pid);
    }
}

fn terminate_helper_process(pid: u32) {
    if pid == 0 {
        return;
    }
    let access = PROCESS_ACCESS_RIGHTS(PROCESS_TERMINATE.0 | PROCESS_QUERY_INFORMATION.0);
    // SAFETY: pid is the process this module just created; the handle is
    // closed once after the terminate call. Failures are ignored because
    // termination is best effort.
    unsafe {
        if let Ok(handle) = OpenProcess(access, false, pid) {
            let _ = TerminateProcess(handle, 1);
            let _ = CloseHandle(handle);
        }
    }
}

/// Serve helper requests on a connection the helper opened to the host.
///
/// The helper is the client of this channel: it connects to the host's
/// loopback listener, presents the per-spawn token, and then serves commands
/// until the host drops the connection or asks to quit.
pub fn serve_connected(
    port: u16,
    token: [u8; 16],
    stop: Arc<AtomicBool>,
    connect_budget: Duration,
) -> Result<(), String> {
    let addr = format!("127.0.0.1:{port}");
    let deadline = Instant::now() + connect_budget;
    let mut stream = loop {
        match TcpStream::connect(&addr) {
            Ok(s) => break s,
            Err(e) => {
                if Instant::now() >= deadline {
                    return Err(format!("connect {addr}: {e}"));
                }
                std::thread::sleep(Duration::from_millis(40));
            }
        }
    };
    stream
        .set_read_timeout(Some(REQUEST_TIMEOUT))
        .map_err(|e| format!("set timeout: {e}"))?;
    let auth = format!("AUTH {}\n", hex16(&token));
    stream
        .write_all(auth.as_bytes())
        .map_err(|e| format!("write auth: {e}"))?;
    let mut reader = BufReader::new(stream.try_clone().map_err(|e| format!("clone: {e}"))?);
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .map_err(|e| format!("read auth reply: {e}"))?;
    if n == 0 {
        return Err("host closed the connection during auth".to_owned());
    }
    let reply = line.trim_end();
    if reply == "OK" {
        serve_authenticated(&mut stream, reader, &stop).map_err(|e| e.to_string())
    } else if reply.starts_with("ERR") {
        Err("host rejected the helper token".to_owned())
    } else {
        Err(format!("unexpected auth reply: {reply:?}"))
    }
}

/// One authenticated helper connection: the host owns the listener for the
/// whole helper lifetime, so the port cannot be taken over between spawn and
/// connect. Nothing is ever sent until the helper has proven it knows the
/// per-spawn token.
fn serve_authenticated(
    stream: &mut TcpStream,
    mut reader: BufReader<TcpStream>,
    stop: &Arc<AtomicBool>,
) -> Result<(), HelperError> {
    let mut frames = LockFrameSource::new();
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| HelperError::Io(format!("read cmd: {e}")))?;
        if n == 0 {
            return Ok(());
        }
        let line = line.trim_end();
        if line == "{\"type\":\"quit\"}" {
            let _ = stream.write_all(b"OK\n");
            stop.store(true, Ordering::Relaxed);
            return Ok(());
        }
        if let Some((max_edge, quality)) = parse_opts_line(line) {
            frames.set_options(max_edge, quality);
            let _ = stream.write_all(b"OK\n");
            continue;
        }
        if line == "{\"type\":\"frame\"}" {
            match frames.next_frame() {
                Ok(HelperReply::Frame { seq, jpeg }) => {
                    let mut out = format!("FRAME {seq} ");
                    out.push_str(&hex_bytes(&jpeg));
                    out.push('\n');
                    stream
                        .write_all(out.as_bytes())
                        .map_err(|e| HelperError::Io(format!("write frame: {e}")))?;
                }
                Ok(HelperReply::Timeout) => {
                    stream
                        .write_all(b"TIMEOUT\n")
                        .map_err(|e| HelperError::Io(format!("write timeout: {e}")))?;
                }
                Err(e) => {
                    let _ = stream.write_all(format!("ERR {e}\n").as_bytes());
                }
            }
            continue;
        }
        if let Some(events) = parse_input_line(line) {
            match send_events_on_desktop(&events) {
                Ok(()) => {
                    let _ = stream.write_all(b"OK\n");
                }
                Err(e) => {
                    let _ = stream.write_all(format!("ERR {e}\n").as_bytes());
                }
            }
            continue;
        }
        let _ = stream.write_all(b"ERR unknown command\n");
    }
}

/// Persistent secure-desktop capture for one helper connection.
///
/// A fresh DXGI duplication only reports *changes* after it is created, so
/// re-opening `LockCapture` for every frame request (the first version) got
/// two frames while the lock screen was animating and then timed out
/// forever on the static lock screen. The capture is kept open instead and
/// only rebuilt when it fails.
struct LockFrameSource {
    capture: Option<LockCapture>,
    max_edge: u16,
    quality: u8,
}

impl LockFrameSource {
    fn set_options(&mut self, max_edge: u16, quality: u8) {
        self.max_edge = max_edge;
        if (25..=85).contains(&quality) {
            self.quality = quality;
        }
        self.apply_options();
    }

    fn apply_options(&mut self) {
        if let Some(cap) = self.capture.as_mut() {
            cap.set_max_edge(self.max_edge);
            if self.quality != 0 {
                cap.set_quality(self.quality);
            }
        }
    }

    fn new() -> LockFrameSource {
        LockFrameSource {
            capture: None,
            max_edge: 0,
            quality: 0,
        }
    }

    fn next_frame(&mut self) -> Result<HelperReply, HelperError> {
        if self.capture.is_none() {
            match LockCapture::open() {
                Ok(cap) => {
                    self.capture = Some(cap);
                    self.apply_options();
                }
                Err(e) => return Err(HelperError::Refused(e.to_string())),
            }
        }
        let cap = self.capture.as_mut().expect("capture was just opened");
        match cap.next_frame() {
            Ok(f) => Ok(HelperReply::Frame {
                seq: f.frame_seq,
                jpeg: f.data,
            }),
            Err(crate::capture::CaptureError::Timeout) => Ok(HelperReply::Timeout),
            Err(e) => {
                self.capture = None;
                Err(HelperError::Refused(e.to_string()))
            }
        }
    }
}

/// Spawn the helper as a new SYSTEM process and return a handle to it. The
/// helper is this same binary re-invoked with the helper serve flag
/// `main.rs` dispatch): SYSTEM is required for the Winlogon desktop, and
/// `CreateProcessAsUser` with the SYSTEM token is the documented way to
/// land a process on the secure desktop's session.
///
/// # Safety contract (call site)
///
/// `token` is the per-boot secret the helper expects in AUTH; it is passed
/// on the helper's command line (visible to local admins only) and is also
/// the value the host uses to authenticate. Callers must generate it fresh
/// (16 random bytes) per launch and never log it.
///
/// `exe`/`args` are built by the host itself (its own current exe path), never
/// from viewer/network input.
pub fn spawn_helper(exe: &std::path::Path, token: &[u8; 16]) -> Result<HelperHandle, HelperError> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| HelperError::Io(format!("bind helper listener: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| HelperError::Io(format!("helper addr: {e}")))?
        .port();

    let token_hex = hex16(token);
    let mut cmdline = String::from('"');
    cmdline.push_str(&exe.display().to_string());
    cmdline.push_str("\" --helper-serve ");
    cmdline.push_str(&port.to_string());
    cmdline.push(' ');
    cmdline.push_str(&token_hex);
    let mut cmd_wide: Vec<u16> = cmdline.encode_utf16().collect();
    cmd_wide.push(0);
    let mut exe_wide: Vec<u16> = exe.as_os_str().to_string_lossy().encode_utf16().collect();
    exe_wide.push(0);

    let cur_dir = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let mut cur_wide: Vec<u16> = cur_dir
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .collect();
    cur_wide.push(0);

    let system_token = system_token_for_current_session()
        .map_err(|e| HelperError::Io(format!("SYSTEM token unavailable: {e}")))?;

    let si: windows::Win32::System::Threading::STARTUPINFOW =
        windows::Win32::System::Threading::STARTUPINFOW {
            cb: std::mem::size_of::<windows::Win32::System::Threading::STARTUPINFOW>() as u32,
            // Hide the helper's console window; CreateProcessWithTokenW
            // rejects DETACHED_PROCESS with ERROR_INVALID_PARAMETER, so the
            // window is suppressed through STARTF_USESHOWWINDOW instead.
            // wShowWindow = 0 is SW_HIDE.
            dwFlags: STARTF_USESHOWWINDOW,
            wShowWindow: 0,
            ..Default::default()
        };
    let mut pi: PROCESS_INFORMATION = Default::default();

    // SAFETY: cmd_wide, exe_wide and cur_wide are NUL-terminated UTF-16
    // buffers owned by this frame for the whole call; si.cb is set; pi is
    // zero-initialised; system_token is an owned primary SYSTEM token
    // (duplicated from winlogon.exe in the active console session)
    // and is closed right after the call.
    let create_result = unsafe {
        CreateProcessWithTokenW(
            system_token,
            LOGON_WITH_PROFILE,
            windows::core::PCWSTR(exe_wide.as_ptr()),
            Some(windows::core::PWSTR(cmd_wide.as_mut_ptr())),
            CREATE_NO_WINDOW,
            None,
            windows::core::PCWSTR(cur_wide.as_ptr()),
            &si,
            &mut pi,
        )
    };
    // SAFETY: system_token came from system_token_for_current_session and
    // is closed exactly once here.
    unsafe {
        let _ = CloseHandle(system_token);
    }
    if let Err(e) = create_result {
        return Err(HelperError::Io(format!(
            "CreateProcessWithTokenW helper failed (error {})",
            e.code().0
        )));
    }
    let pid = pi.dwProcessId;
    // SAFETY: pi.hThread is a valid handle to the new thread; close it
    // now. pi.hProcess is owned by the guard below and closed once.
    unsafe {
        let _ = CloseHandle(pi.hThread);
    }
    {
        // Verify the helper really runs as LocalSystem before returning;
        // a wrong-owner helper would fail silently on the secure
        // desktop. Limited query rights are enough for both checks.
        // SAFETY: pi.hProcess is the just-created helper process
        // handle; the guard closes it exactly once when this block
        // ends (including on the error paths below).
        let proc_guard = OwnedHandle(pi.hProcess);
        let mut helper_token = HANDLE::default();
        // SAFETY: proc_guard owns a valid process handle; helper_token
        // is live stack storage for the token out-param.
        unsafe {
            OpenProcessToken(proc_guard.raw(), TOKEN_QUERY, &mut helper_token)
                .map_err(|e| HelperError::Io(format!("OpenProcessToken(helper pid {pid}): {e}")))?;
        }
        let helper_token = OwnedHandle(helper_token);
        assert_token_owner_is_system(helper_token.raw()).map_err(|e| {
            HelperError::Io(format!(
                "helper pid {pid} did not start as LocalSystem: {e}"
            ))
        })?;
        let mut image: Vec<u16> = vec![0u16; 1024];
        let mut image_len = image.len() as u32;
        // SAFETY: image is live zero-initialised UTF-16 storage and
        // image_len is its capacity in u16 units; the call writes at
        // most that many units.
        unsafe {
            QueryFullProcessImageNameW(
                proc_guard.raw(),
                PROCESS_NAME_FORMAT(0),
                windows::core::PWSTR(image.as_mut_ptr()),
                &mut image_len,
            )
            .map_err(|e| {
                HelperError::Io(format!("QueryFullProcessImageNameW(helper pid {pid}): {e}"))
            })?;
        }
        let image_path = String::from_utf16_lossy(&image[..image_len as usize]);
        let expected = exe.display().to_string();
        if !image_path.eq_ignore_ascii_case(&expected) {
            return Err(HelperError::Io(format!(
                "helper pid {pid} image path {image_path} does not match {expected}"
            )));
        }
    }
    Ok(HelperHandle {
        listener,
        port,
        process_pid: pid,
    })
}

/// Owned Win32 handle: closed exactly once on drop.
struct OwnedHandle(HANDLE);

impl OwnedHandle {
    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: this handle is owned by the guard and closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn enable_privilege(token: HANDLE, name: &str) -> Result<(), String> {
    let name_wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: the LUID is zero-initialised stack storage that
    // LookupPrivilegeValueW writes through the pointer.
    let mut luid: windows::Win32::Foundation::LUID = unsafe { std::mem::zeroed() };
    // SAFETY: name_wide is NUL-terminated and alive for the call; luid
    // points at live stack storage.
    unsafe {
        LookupPrivilegeValueW(
            windows::core::PCWSTR::null(),
            windows::core::PCWSTR(name_wide.as_ptr()),
            &mut luid,
        )
        .map_err(|e| format!("LookupPrivilegeValueW({name}): {e}"))?;
    }
    let privs = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };
    // SAFETY: token is a valid handle owned by the caller; privs lives for
    // the whole call and bufferlength matches its size.
    unsafe {
        AdjustTokenPrivileges(
            token,
            false,
            Some(&privs as *const TOKEN_PRIVILEGES),
            std::mem::size_of::<TOKEN_PRIVILEGES>() as u32,
            None,
            None,
        )
        .map_err(|e| format!("AdjustTokenPrivileges({name}): {e}"))?;
    }
    // AdjustTokenPrivileges returns TRUE even when a privilege is missing;
    // ERROR_NOT_ALL_ASSIGNED (1300) is reported via the last error.
    // SAFETY: reading the last-error value only.
    let err = unsafe { GetLastError() };
    if err.0 == 1300 {
        return Err(format!("privilege {name} is not held by this token"));
    }
    Ok(())
}

fn find_winlogon_pid(session_id: u32) -> Result<u32, String> {
    // SAFETY: the snapshot handle is owned by the guard and closed once;
    // entry is zero-initialised with dwSize set before Process32FirstW
    // writes through the pointer. PROCESSENTRY32W in the windows crate
    // has no th32SessionID field, so candidates are filtered by the
    // session id of their token instead. Every handle opened below is
    // owned by an OwnedHandle guard closed exactly once.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
            .map_err(|e| format!("CreateToolhelp32Snapshot: {e}"))?;
        let snapshot = OwnedHandle(snapshot);
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        Process32FirstW(snapshot.raw(), &mut entry).map_err(|e| format!("Process32FirstW: {e}"))?;
        let mut candidates: Vec<u32> = Vec::new();
        loop {
            let end = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
            if name.eq_ignore_ascii_case("winlogon.exe") {
                candidates.push(entry.th32ProcessID);
            }
            if Process32NextW(snapshot.raw(), &mut entry).is_err() {
                break;
            }
        }
        for pid in candidates {
            let Ok(process) = OpenProcess(
                PROCESS_ACCESS_RIGHTS(PROCESS_QUERY_LIMITED_INFORMATION.0),
                false,
                pid,
            ) else {
                continue;
            };
            let process = OwnedHandle(process);
            let mut token = HANDLE::default();
            if OpenProcessToken(process.raw(), TOKEN_QUERY, &mut token).is_err() {
                continue;
            }
            let token = OwnedHandle(token);
            match token_session_id(token.raw()) {
                Ok(sid) if sid == session_id => return Ok(pid),
                _ => continue,
            }
        }
        Err(format!(
            "winlogon.exe not found in interactive session {session_id}"
        ))
    }
}

fn token_session_id(token: HANDLE) -> Result<u32, String> {
    // SAFETY: buf is live stack storage sized for the call.
    unsafe {
        let mut buf: u32 = 0;
        let mut returned: u32 = 0;
        GetTokenInformation(
            token,
            TokenSessionId,
            Some(&mut buf as *mut u32 as *mut std::ffi::c_void),
            std::mem::size_of::<u32>() as u32,
            &mut returned,
        )
        .map_err(|e| format!("GetTokenInformation(TokenSessionId): {e}"))?;
        Ok(buf)
    }
}

/// Build a primary LocalSystem token in the active console session.
///
/// winlogon.exe runs as LocalSystem in every interactive session and
/// owns the Winlogon secure desktop, so its token is duplicated to a
/// primary token (session id re-asserted) and the helper lands on the
/// secure desktop. The lsass shortcut is not used: on modern Windows
/// lsass is a protected process and OpenProcess on it is denied even
/// to administrators (observed 0x80070005 in the F1-14b Win+L test).
/// Requires an elevated caller with SeDebugPrivilege; the resulting
/// token is verified to be owned by NT AUTHORITY/SYSTEM before it is
/// handed out. Every failure is a descriptive error the host logs and
/// then continues without the helper (unlocked sessions unaffected).
fn system_token_for_current_session() -> Result<HANDLE, String> {
    // SAFETY: every handle below is owned by an OwnedHandle guard closed
    // exactly once; raw pointers handed to Win32 point at live stack
    // values for the duration of each call. GetCurrentProcess returns a
    // pseudo handle that must not be closed, so it is never guarded.
    unsafe {
        let process = GetCurrentProcess();
        let mut current = HANDLE::default();
        OpenProcessToken(
            process,
            TOKEN_ACCESS_MASK(TOKEN_QUERY.0 | TOKEN_ADJUST_PRIVILEGES.0),
            &mut current,
        )
        .map_err(|e| format!("OpenProcessToken(current process): {e}"))?;
        let current = OwnedHandle(current);

        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut returned: u32 = 0;
        GetTokenInformation(
            current.raw(),
            TokenElevation,
            Some(&mut elevation as *mut TOKEN_ELEVATION as *mut std::ffi::c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
        .map_err(|e| format!("GetTokenInformation(TokenElevation): {e}"))?;
        if elevation.TokenIsElevated == 0 {
            return Err(
                "host process is not elevated; run deskmate-host as Administrator to enable the lock-screen helper"
                    .to_owned(),
            );
        }
        enable_privilege(current.raw(), "SeDebugPrivilege")?;
        // CreateProcessWithTokenW needs SeImpersonatePrivilege (held by
        // Administrators, disabled by default). SeAssignPrimaryTokenPrivilege
        // is NOT held by an elevated administrator (default policy grants it
        // only to service accounts), which is why CreateProcessAsUserW was
        // dropped: it failed with SeAssignPrimaryTokenPrivilege is not held.
        enable_privilege(current.raw(), "SeImpersonatePrivilege")?;

        let session_id = WTSGetActiveConsoleSessionId();
        if session_id == u32::MAX {
            return Err(
                "WTSGetActiveConsoleSessionId returned INVALID_SESSION (no active console session)"
                    .to_owned(),
            );
        }
        let winlogon_pid = find_winlogon_pid(session_id)?;
        let winlogon = OpenProcess(
            PROCESS_ACCESS_RIGHTS(PROCESS_QUERY_LIMITED_INFORMATION.0),
            false,
            winlogon_pid,
        )
        .map_err(|e| format!("OpenProcess(winlogon pid {winlogon_pid}): {e}"))?;
        let winlogon = OwnedHandle(winlogon);

        let mut system_imp = HANDLE::default();
        // Minimal access on the source token: TOKEN_ADJUST_SESSIONID and
        // TOKEN_ADJUST_PRIVILEGES are requested on the *duplicate* below
        // (DuplicateTokenEx grants them via TOKEN_ALL_ACCESS). Asking for
        // write access to winlogon's own token is denied even when this
        // process is elevated with SeDebugPrivilege (observed
        // 0x80070005 on OpenProcessToken(winlogon)).
        let mask = TOKEN_ACCESS_MASK(TOKEN_DUPLICATE.0 | TOKEN_QUERY.0);
        OpenProcessToken(winlogon.raw(), mask, &mut system_imp)
            .map_err(|e| format!("OpenProcessToken(winlogon): {e}"))?;
        let system_imp = OwnedHandle(system_imp);

        let mut system_primary = HANDLE::default();
        DuplicateTokenEx(
            system_imp.raw(),
            TOKEN_ALL_ACCESS,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut system_primary,
        )
        .map_err(|e| format!("DuplicateTokenEx(winlogon token): {e}"))?;
        let system_primary = OwnedHandle(system_primary);

        // winlogon.exe in the active console session already carries that
        // session id; changing it would need SeTcbPrivilege, which even an
        // elevated administrator does not hold (SetTokenInformation failed
        // with ERROR_PRIVILEGE_NOT_HELD 0x80070522 in the Win+L test).
        // Verify the duplicate is already in the wanted session instead of
        // editing it.
        let actual_session = token_session_id(system_primary.raw())
            .map_err(|e| format!("GetTokenInformation(TokenSessionId, duplicate): {e}"))?;
        if actual_session != session_id {
            return Err(format!(
                "winlogon token is in session {actual_session}, expected {session_id}"
            ));
        }
        assert_token_owner_is_system(system_primary.raw())?;

        let raw = system_primary.raw();
        std::mem::forget(system_primary);
        Ok(raw)
    }
}

/// Fail closed unless the token belongs to NT AUTHORITY/SYSTEM.
///
/// Guards against handing a non-SYSTEM token (for example a stale
/// session token) to CreateProcessWithTokenW: a helper that starts with
/// the wrong owner would fail silently on the secure desktop.
fn assert_token_owner_is_system(token: HANDLE) -> Result<(), String> {
    // SAFETY: buf is zero-initialised heap storage sized by the first
    // GetTokenInformation call; every pointer handed to Win32 points
    // at live storage for the duration of the call. The TOKEN_USER
    // layout starts with the SID pointer, which stays valid while
    // buf is alive.
    unsafe {
        let mut size: u32 = 0;
        match GetTokenInformation(token, TokenUser, None, 0, &mut size) {
            Ok(()) => {}
            // windows-rs returns an HRESULT (0x8007007A); compare the low
            // 16 bits to catch ERROR_INSUFFICIENT_BUFFER (122) which is
            // how the size probe signals success.
            Err(e) if (e.code().0 & 0xFFFF) == 122 => {}
            Err(e) => return Err(format!("GetTokenInformation(TokenUser,size): {e}")),
        }
        if size == 0 {
            return Err("empty TokenUser buffer".to_owned());
        }
        let mut buf: Vec<u8> = vec![0; size as usize];
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut std::ffi::c_void),
            size,
            &mut size,
        )
        .map_err(|e| format!("GetTokenInformation(TokenUser): {e}"))?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let sid = user.User.Sid;
        let mut name_buf: Vec<u16> = vec![0u16; 256];
        let mut name_len = name_buf.len() as u32;
        let mut domain_buf: Vec<u16> = vec![0u16; 256];
        let mut domain_len = domain_buf.len() as u32;
        let mut sid_use = SID_NAME_USE::default();
        LookupAccountSidW(
            windows::core::PCWSTR::null(),
            sid,
            Some(windows::core::PWSTR(name_buf.as_mut_ptr())),
            &mut name_len,
            Some(windows::core::PWSTR(domain_buf.as_mut_ptr())),
            &mut domain_len,
            &mut sid_use,
        )
        .map_err(|e| format!("LookupAccountSidW(token user): {e}"))?;
        let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
        let domain = String::from_utf16_lossy(&domain_buf[..domain_len as usize]);
        if name.eq_ignore_ascii_case("SYSTEM") && domain.eq_ignore_ascii_case("NT AUTHORITY") {
            Ok(())
        } else {
            Err(format!(
                "token owner is {domain}/{name}, expected NT AUTHORITY/SYSTEM"
            ))
        }
    }
}

pub fn event_json(e: &InjectedEvent) -> String {
    match e {
        InjectedEvent::MouseMoveAbs { x, y } => format!("{{\"k\":\"mma\",\"x\":{x},\"y\":{y}}}"),
        InjectedEvent::MouseMoveRel { dx, dy } => {
            format!("{{\"k\":\"mmr\",\"dx\":{dx},\"dy\":{dy}}}")
        }
        InjectedEvent::MouseButton { button, down } => {
            format!(
                "{{\"k\":\"mb\",\"b\":{button},\"d\":{}}}",
                if *down { 1 } else { 0 }
            )
        }
        InjectedEvent::MouseWheel {
            vertical,
            horizontal,
        } => {
            format!("{{\"k\":\"mw\",\"v\":{vertical},\"h\":{horizontal}}}")
        }
        InjectedEvent::Key {
            scancode,
            extended,
            down,
        } => format!(
            "{{\"k\":\"key\",\"s\":{scancode},\"e\":{},\"d\":{}}}",
            if *extended { 1 } else { 0 },
            if *down { 1 } else { 0 }
        ),
        InjectedEvent::Text(text) => {
            format!("{{\"k\":\"text\",\"t\":{}}}", json_escape(text))
        }
    }
}

/// Parse an `{"type":"input","events":[...]}` line back into events.
/// Returns `None` when the line is not a well-formed input command.
/// `{"type":"opts","max_edge":N,"quality":Q}` -> (N, Q).
pub fn parse_opts_line(line: &str) -> Option<(u16, u8)> {
    let rest = line.strip_prefix("{\"type\":\"opts\",")?;
    let num = |key: &str| -> Option<u32> {
        let at = rest.find(&format!("\"{key}\":"))? + key.len() + 3;
        let digits: String = rest[at..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        digits.parse().ok()
    };
    Some((
        u16::try_from(num("max_edge")?).ok()?,
        u8::try_from(num("quality")?).ok()?,
    ))
}

pub fn parse_input_line(line: &str) -> Option<Vec<InjectedEvent>> {
    let inner = line.strip_prefix("{\"type\":\"input\",\"events\":[")?;
    let inner = inner.strip_suffix("]}")?;
    if inner.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::new();
    for obj in split_top_level(inner) {
        out.push(parse_event(&obj)?);
    }
    Some(out)
}

fn split_top_level(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    let mut cur = String::new();
    for ch in s.chars() {
        match ch {
            '\\' if in_str => {
                cur.push(ch);
                esc = !esc;
                continue;
            }
            '"' if in_str && !esc => {
                in_str = false;
                cur.push(ch);
                continue;
            }
            '"' if !in_str => {
                in_str = true;
                cur.push(ch);
                continue;
            }
            '{' if !in_str => depth += 1,
            '}' if !in_str => depth -= 1,
            ',' if !in_str && depth == 0 => {
                parts.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        if ch != '\\' {
            esc = false;
        }
        cur.push(ch);
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

fn parse_event(obj: &str) -> Option<InjectedEvent> {
    let obj = obj.trim();
    let get = |key: &str| -> Option<String> {
        let pat = format!("\"{key}\":");
        let i = obj.find(&pat)?;
        let rest = &obj[i + pat.len()..];
        if let Some(s) = rest.strip_prefix('"') {
            // string value: read to the closing quote (handles escapes)
            let mut out = String::new();
            let mut chars = s.chars();
            let mut esc = false;
            while let Some(ch) = chars.next() {
                if esc {
                    match ch {
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        'u' => {
                            // \uXXXX — enough for the helper's own escaping
                            let hex: String = chars.by_ref().take(4).collect();
                            let v = u32::from_str_radix(&hex, 16).ok()?;
                            out.push(char::from_u32(v)?);
                        }
                        other => out.push(other),
                    }
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == '"' {
                    break;
                } else {
                    out.push(ch);
                }
            }
            Some(out)
        } else {
            let end = rest
                .find(|c: char| !c.is_ascii_digit() && c != '-')
                .unwrap_or(rest.len());
            Some(rest[..end].to_owned())
        }
    };
    let kind = get("k")?;
    let num = |key: &str| -> Option<i64> { get(key)?.trim().parse().ok() };
    let flag = |key: &str| -> Option<bool> { num(key).map(|v| v != 0) };
    match kind.as_str() {
        "mma" => Some(InjectedEvent::MouseMoveAbs {
            x: num("x")? as u16,
            y: num("y")? as u16,
        }),
        "mmr" => Some(InjectedEvent::MouseMoveRel {
            dx: num("dx")? as i32,
            dy: num("dy")? as i32,
        }),
        "mb" => Some(InjectedEvent::MouseButton {
            button: num("b")? as u8,
            down: flag("d")?,
        }),
        "mw" => Some(InjectedEvent::MouseWheel {
            vertical: num("v")? as i32,
            horizontal: num("h")? as i32,
        }),
        "key" => Some(InjectedEvent::Key {
            scancode: num("s")? as u8,
            extended: flag("e")?,
            down: flag("d")?,
        }),
        "text" => Some(InjectedEvent::Text(get("t")?)),
        _ => None,
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::from("\"");
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn hex16(b: &[u8; 16]) -> String {
    let mut s = String::with_capacity(32);
    for x in b {
        s.push_str(&format!("{x:02x}"));
    }
    s
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// Table based on purpose: every lock-screen frame passes through here.
fn hex_bytes(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push(char::from(HEX[usize::from(x >> 4)]));
        s.push(char::from(HEX[usize::from(x & 15)]));
    }
    s
}

fn hex_nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

fn unhex(s: &str) -> Result<Vec<u8>, String> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) {
        return Err("odd hex length".to_owned());
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for &[hi, lo] in s.as_bytes().as_chunks::<2>().0 {
        match (hex_nibble(hi), hex_nibble(lo)) {
            (Some(hi), Some(lo)) => out.push((hi << 4) | lo),
            _ => return Err("invalid hex pair".to_owned()),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_json_round_trip_covers_every_variant() {
        let events = vec![
            InjectedEvent::MouseMoveAbs { x: 100, y: 200 },
            InjectedEvent::MouseMoveRel { dx: -5, dy: 7 },
            InjectedEvent::MouseButton {
                button: 1,
                down: true,
            },
            InjectedEvent::MouseWheel {
                vertical: 120,
                horizontal: -120,
            },
            InjectedEvent::Key {
                scancode: 0x1E,
                extended: false,
                down: true,
            },
            InjectedEvent::Key {
                scancode: 0x39,
                extended: true,
                down: false,
            },
            InjectedEvent::Text("hi \"there\" \\ ok".to_owned()),
        ];
        let line = {
            let mut out = String::from("{\"type\":\"input\",\"events\":[");
            for (i, e) in events.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&event_json(e));
            }
            out.push_str("]}");
            out
        };
        assert_eq!(parse_input_line(&line), Some(events));
    }

    /// A fake helper: connects to the host listener and presents `token`;
    /// then answers each command like the real helper would.
    fn fake_helper(addr: std::net::SocketAddr, token: [u8; 16]) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .write_all(format!("AUTH {}\n", hex16(&token)).as_bytes())
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut reply = String::new();
            reader.read_line(&mut reply).unwrap();
            for line in reader.lines() {
                let Ok(line) = line else { break };
                let out: &[u8] = if line.contains("\"opts\"") {
                    b"OK\n"
                } else if line.contains("\"quit\"") {
                    let _ = stream.write_all(b"OK\n");
                    break;
                } else {
                    b"ERR not now\n"
                };
                if stream.write_all(out).is_err() {
                    break;
                }
            }
            reply
        })
    }

    #[test]
    fn a_bad_token_is_rejected_by_auth() {
        // The host owns the listener; a helper connecting with the wrong
        // token gets ERR and the host sees BadToken.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let token: [u8; 16] = [0xAB; 16];
        let join = fake_helper(addr, [0xCD; 16]);
        let err = HelperClient::accept_from(&listener, &token, Duration::from_secs(2)).unwrap_err();
        assert_eq!(err, HelperError::BadToken);
        let reply = join.join().unwrap();
        assert!(reply.starts_with("ERR"), "helper got {reply:?}");
    }

    #[test]
    fn an_opts_line_parses_and_rejects_garbage() {
        assert_eq!(
            parse_opts_line("{\"type\":\"opts\",\"max_edge\":1280,\"quality\":60}"),
            Some((1280, 60))
        );
        assert_eq!(parse_opts_line("{\"type\":\"frame\"}"), None);
        assert_eq!(
            parse_opts_line("{\"type\":\"opts\",\"max_edge\":99999,\"quality\":60}"),
            None,
            "an edge that does not fit u16 is refused"
        );
    }

    #[test]
    fn the_helper_acknowledges_encoding_options_over_the_wire() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let token: [u8; 16] = [0xAB; 16];
        let join = fake_helper(addr, token);
        let mut client =
            HelperClient::accept_from(&listener, &token, Duration::from_secs(2)).unwrap();
        client.set_options(1280, 60).unwrap();
        client.quit();
        assert_eq!(join.join().unwrap().trim(), "OK");
    }

    #[test]
    fn hex_round_trip() {
        assert_eq!(
            unhex(&hex_bytes(&[0xDE, 0xAD, 0xBE, 0xEF])).unwrap(),
            vec![0xDE, 0xAD, 0xBE, 0xEF]
        );
        assert!(unhex("abc").is_err());
        assert!(unhex("0g").is_err());
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(unhex(&hex_bytes(&all)).unwrap(), all);
    }
}
