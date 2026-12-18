//! Windows named pipe transport (corresponds to the C++ pipe-io.h and the CreateNamedPipe/ConnectNamedPipe parts of ProxyServer).
//!
//! Why overlapped I/O: a ReadFile on a synchronous handle blocks a WriteFile on the same handle (the I/O manager serializes them),
//! so while the reader thread is blocked, writes cannot be sent. On an overlapped handle, reads and writes each use their own event and do not interfere.
//!
//! Pipe security: only the current user and app containers (UWP and Store-app TSF threads) may read and write; low-integrity-level processes may also write;
//! remote clients are refused; the first instance carries FILE_FLAG_FIRST_PIPE_INSTANCE, so if the name is already taken by someone else, startup fails.

use std::ffi::c_void;
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, OnceLock};

use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, GetCurrentProcess, OpenProcessToken, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::log;
use crate::server::Job;
use crate::transport::{Accepted, FrameWriter, Listener};

const WRITE_TIMEOUT_MS: u32 = 2000;

/// A HANDLE is just a number; handles used across threads (events, pipes) are wrapped, with an explicit statement that they may be Send and Sync.
#[derive(Clone, Copy)]
struct SendHandle(HANDLE);
unsafe impl Send for SendHandle {}
unsafe impl Sync for SendHandle {}

impl SendHandle {
    // Take the handle via a method inside the closure: Rust 2021 closures capture only the fields used (`stop.0`), which would bypass this wrapper and make the closure no longer Send.
    fn get(&self) -> HANDLE {
        self.0
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn win_err(what: &str, e: windows::core::Error) -> io::Error {
    io::Error::other(format!("{what}: {e}"))
}

/// The current user's SID string ("unknown" if it cannot be obtained).
pub fn current_user_sid() -> String {
    let mut sid = String::from("unknown");
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_ok() {
            let mut size = 0u32;
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut size);
            if size > 0 {
                // Buffer aligned to u64 to hold TOKEN_USER
                let mut buf = vec![0u64; (size as usize).div_ceil(8)];
                if GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr() as *mut c_void), size, &mut size).is_ok() {
                    let user = &*(buf.as_ptr() as *const TOKEN_USER);
                    let mut text = PWSTR::null();
                    if ConvertSidToStringSidW(user.User.Sid, &mut text).is_ok() {
                        if let Ok(s) = text.to_string() {
                            sid = s;
                        }
                        let _ = LocalFree(Some(HLOCAL(text.0 as *mut c_void)));
                    }
                }
            }
            let _ = CloseHandle(token);
        }
    }
    sid
}

/// The current user's pipe name: `\\.\pipe\pinshuo-tsf-<user SID>`. If the environment variable PINSHUO_TSF_PIPE is non-empty, it is used.
pub fn pipe_name_for_current_user() -> String {
    match std::env::var("PINSHUO_TSF_PIPE") {
        Ok(v) if !v.is_empty() => v,
        _ => format!(r"\\.\pipe\pinshuo-tsf-{}", current_user_sid()),
    }
}

/// Only one proxy per logon session: the `Local\pinshuo-tsf-proxy-<SID>` mutex. The guard holds it for as long as it lives.
pub struct SingleInstance(SendHandle);

impl SingleInstance {
    /// Returns `None` if a proxy is already running.
    pub fn acquire() -> Option<SingleInstance> {
        let name = wide(&format!(r"Local\pinshuo-tsf-proxy-{}", current_user_sid()));
        unsafe {
            let h = CreateMutexW(None, true, PCWSTR(name.as_ptr())).ok()?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(h);
                return None;
            }
            Some(SingleInstance(SendHandle(h)))
        }
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0 .0);
        }
    }
}

/// Creates one pipe instance. When `first` is true, FILE_FLAG_FIRST_PIPE_INSTANCE is set.
fn create_pipe(name: &[u16], first: bool) -> io::Result<HANDLE> {
    let sddl = wide(&format!("D:(A;;GA;;;{})(A;;GRGW;;;AC)S:(ML;;NW;;;LW)", current_user_sid()));
    unsafe {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // If the conversion fails, sd stays empty: use the default security descriptor (same as the C++ version)
        let converted = ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), SDDL_REVISION_1, &mut sd, None).is_ok();
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: if converted { sd.0 } else { std::ptr::null_mut() },
            bInheritHandle: BOOL(0),
        };
        let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if first {
            open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        let h = CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            64 * 1024,
            64 * 1024,
            0,
            if converted { Some(&sa as *const SECURITY_ATTRIBUTES) } else { None },
        );
        let err = GetLastError();
        if converted {
            let _ = LocalFree(Some(HLOCAL(sd.0)));
        }
        if h == INVALID_HANDLE_VALUE || h.is_invalid() {
            let hint = if err == ERROR_ACCESS_DENIED { " (name already in use)" } else { "" };
            return Err(io::Error::other(format!("CreateNamedPipe failed, error {}{hint}", err.0)));
        }
        Ok(h)
    }
}

/// A connected pipe handle: reads and writes each have their own event. Shared by the reader thread and the main loop thread.
struct PipeIo {
    h: SendHandle,
    read_event: SendHandle,
    write_event: SendHandle,
    closing: AtomicBool,
}

impl PipeIo {
    fn new(h: HANDLE) -> io::Result<Arc<PipeIo>> {
        unsafe {
            let read_event = CreateEventW(None, true, false, None).map_err(|e| win_err("CreateEvent", e))?;
            let write_event = CreateEventW(None, true, false, None).map_err(|e| win_err("CreateEvent", e))?;
            Ok(Arc::new(PipeIo { h: SendHandle(h), read_event: SendHandle(read_event), write_event: SendHandle(write_event), closing: AtomicBool::new(false) }))
        }
    }

    /// Wakes a blocked read and makes it return an error (called from another thread).
    fn shutdown(&self) {
        self.closing.store(true, Ordering::SeqCst);
        unsafe {
            let _ = CancelIoEx(self.h.0, None);
        }
    }

    fn write_all(&self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let mut ov = OVERLAPPED { hEvent: self.write_event.0, ..Default::default() };
            let mut n = 0u32;
            unsafe {
                let _ = ResetEvent(self.write_event.0);
                if WriteFile(self.h.0, Some(data), Some(&mut n), Some(&mut ov)).is_err() {
                    if GetLastError() != ERROR_IO_PENDING {
                        return Err(io::Error::last_os_error());
                    }
                    if WaitForSingleObject(self.write_event.0, WRITE_TIMEOUT_MS) != WAIT_OBJECT_0 {
                        let _ = CancelIoEx(self.h.0, Some(&ov));
                        let _ = GetOverlappedResult(self.h.0, &ov, &mut n, true);
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "pipe write timed out"));
                    }
                    GetOverlappedResult(self.h.0, &ov, &mut n, false).map_err(|e| win_err("GetOverlappedResult", e))?;
                }
            }
            data = &data[n as usize..];
        }
        Ok(())
    }

    /// Reads once (up to buf.len() bytes), waiting indefinitely. Returns an error after the peer closes or after `shutdown`.
    fn read_some(&self, buf: &mut [u8]) -> io::Result<usize> {
        if self.closing.load(Ordering::SeqCst) {
            return Err(io::Error::from(io::ErrorKind::ConnectionAborted));
        }
        let mut ov = OVERLAPPED { hEvent: self.read_event.0, ..Default::default() };
        let mut n = 0u32;
        unsafe {
            let _ = ResetEvent(self.read_event.0);
            if ReadFile(self.h.0, Some(buf), Some(&mut n), Some(&mut ov)).is_err() {
                if GetLastError() != ERROR_IO_PENDING {
                    return Err(io::Error::last_os_error());
                }
                if WaitForSingleObject(self.read_event.0, INFINITE) != WAIT_OBJECT_0 {
                    let _ = CancelIoEx(self.h.0, Some(&ov));
                    let _ = GetOverlappedResult(self.h.0, &ov, &mut n, true);
                    return Err(io::Error::from(io::ErrorKind::ConnectionAborted));
                }
                GetOverlappedResult(self.h.0, &ov, &mut n, false).map_err(|e| win_err("GetOverlappedResult", e))?;
            }
        }
        Ok(n as usize) // 0 means the peer closed: read_exact turns this into UnexpectedEof
    }
}

impl Drop for PipeIo {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.h.0);
            let _ = CloseHandle(self.read_event.0);
            let _ = CloseHandle(self.write_event.0);
        }
    }
}

struct PipeReader(Arc<PipeIo>);

impl Read for PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read_some(buf)
    }
}

struct PipeWriter(Arc<PipeIo>);

impl FrameWriter for PipeWriter {
    fn write_frame(&mut self, frame: &[u8]) -> io::Result<()> {
        self.0.write_all(frame)
    }
    fn shutdown(&self) {
        self.0.shutdown();
    }
}

/// Named pipe server: always keeps one instance pre-created, waiting for a connection.
pub struct PipeListener {
    name: Vec<u16>,
    next: Option<SendHandle>,
    stop_event: SendHandle,
    connected_event: SendHandle,
    stopping: Arc<AtomicBool>,
}

impl PipeListener {
    /// If `name` is empty, uses the current user's default pipe. Fails if the name is already taken.
    pub fn create(name: &str) -> Result<PipeListener, String> {
        let name = if name.is_empty() { pipe_name_for_current_user() } else { name.to_string() };
        let wname = wide(&name);
        let first = create_pipe(&wname, true).map_err(|e| e.to_string())?;
        unsafe {
            let stop_event = CreateEventW(None, true, false, None).map_err(|e| format!("CreateEvent: {e}"))?;
            let connected_event = CreateEventW(None, true, false, None).map_err(|e| format!("CreateEvent: {e}"))?;
            Ok(PipeListener {
                name: wname,
                next: Some(SendHandle(first)),
                stop_event: SendHandle(stop_event),
                connected_event: SendHandle(connected_event),
                stopping: Arc::new(AtomicBool::new(false)),
            })
        }
    }
}

impl Listener for PipeListener {
    fn accept(&mut self) -> io::Result<Option<Accepted>> {
        loop {
            if self.stopping.load(Ordering::SeqCst) {
                return Ok(None);
            }
            let pipe = match self.next.take() {
                Some(p) => p.0,
                None => match create_pipe(&self.name, false) {
                    Ok(h) => h,
                    Err(e) => {
                        log::warn(&e.to_string());
                        let r = unsafe { WaitForSingleObject(self.stop_event.0, 500) };
                        if r == WAIT_OBJECT_0 {
                            return Ok(None);
                        }
                        continue;
                    }
                },
            };
            let mut ov = OVERLAPPED { hEvent: self.connected_event.0, ..Default::default() };
            let mut ok = false;
            unsafe {
                let _ = ResetEvent(self.connected_event.0);
                match ConnectNamedPipe(pipe, Some(&mut ov)) {
                    Ok(()) => ok = true,
                    Err(_) => {
                        let err = GetLastError();
                        if err == ERROR_PIPE_CONNECTED {
                            ok = true;
                        } else if err == ERROR_IO_PENDING {
                            let waits = [self.connected_event.0, self.stop_event.0];
                            if WaitForMultipleObjects(&waits, false, INFINITE) == WAIT_OBJECT_0 {
                                let mut ignored = 0u32;
                                ok = GetOverlappedResult(pipe, &ov, &mut ignored, false).is_ok();
                            } else {
                                let _ = CancelIoEx(pipe, Some(&ov));
                                let mut ignored = 0u32;
                                let _ = GetOverlappedResult(pipe, &ov, &mut ignored, true);
                                let _ = CloseHandle(pipe);
                                return Ok(None);
                            }
                        }
                    }
                }
            }
            if !ok {
                unsafe {
                    let _ = CloseHandle(pipe);
                }
                continue;
            }
            let io = PipeIo::new(pipe)?; // Ownership passes to PipeIo
            return Ok(Some(Accepted { reader: Box::new(PipeReader(io.clone())), writer: Box::new(PipeWriter(io)) }));
        }
    }

    fn stopper(&self) -> Box<dyn Fn() + Send + Sync> {
        let stop = self.stop_event;
        let stopping = self.stopping.clone();
        Box::new(move || {
            stopping.store(true, Ordering::SeqCst);
            unsafe {
                let _ = SetEvent(stop.get());
            }
        })
    }
}

impl Drop for PipeListener {
    fn drop(&mut self) {
        unsafe {
            if let Some(p) = self.next.take() {
                let _ = CloseHandle(p.0);
            }
            let _ = CloseHandle(self.stop_event.0);
            let _ = CloseHandle(self.connected_event.0);
        }
    }
}

static QUIT: OnceLock<Sender<Job>> = OnceLock::new();

unsafe extern "system" fn on_console_event(_ctrl: u32) -> BOOL {
    if let Some(tx) = QUIT.get() {
        let _ = tx.send(Job::Quit);
    }
    BOOL(1)
}

/// Ctrl+C, console close and similar events make the main loop exit.
pub fn install_ctrl_handler(quit: Sender<Job>) {
    let _ = QUIT.set(quit);
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(on_console_event), true);
    }
}
