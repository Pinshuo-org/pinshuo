//! DLL-side proxy client: connects to the named pipe, starts pinshuo-proxy.exe if needed, and synchronizes requests and replies.
//! Overlapped I/O: a ReadFile on a synchronous handle blocks a WriteFile on the same handle, so on an overlapped handle reads and writes each use their own event.
use std::ffi::c_void;
use std::time::{Duration, Instant};

use pinshuo_tsf_ipc::{FromProxy, RenderState, ToProxy, FEATURE_VOICE, MAX_FRAME_PAYLOAD, PROTOCOL_VERSION};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::*;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::System::Pipes::*;
use windows::Win32::System::Threading::*;

/// While handling a request the proxy may wait for the Gateway backend to time out (700 ms, voice 1500 ms); leave a margin.
const REPLY_TIMEOUT_MS: u32 = 2500;
const LAUNCH_RETRY: Duration = Duration::from_millis(5000);
/// Cooldown after a failed connection (proxy cannot start, no Gateway address): during this time keypresses are handed straight back to the application without waiting.
const RETRY_AFTER_FAILURE: Duration = Duration::from_millis(5000);
const CONNECT_WAIT_MS: u32 = 300;
/// Pushed frames are already in the pipe (the proxy writes a whole frame at once), so reading them should not wait: use a short limit.
const PUSH_READ_TIMEOUT_MS: u32 = 500;

pub enum Effect {
    Render(RenderState),
    Commit(String),
    Voice { active: bool, preedit: String },
}

#[derive(Default)]
pub struct Reply {
    pub eaten: bool,
    pub effects: Vec<Effect>,
}

#[derive(PartialEq, Eq)]
enum IoStatus {
    Ok,
    Timeout,
    Closed,
}

struct PipeIo {
    h: HANDLE,
    read_ev: HANDLE,
    write_ev: HANDLE,
}

impl Drop for PipeIo {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.h);
            let _ = CloseHandle(self.read_ev);
            let _ = CloseHandle(self.write_ev);
        }
    }
}

impl PipeIo {
    fn new(h: HANDLE) -> Option<PipeIo> {
        unsafe {
            let read_ev = CreateEventW(None, true, false, PCWSTR::null()).ok()?;
            let write_ev = match CreateEventW(None, true, false, PCWSTR::null()) {
                Ok(e) => e,
                Err(_) => {
                    let _ = CloseHandle(read_ev);
                    return None;
                }
            };
            Some(PipeIo { h, read_ev, write_ev })
        }
    }

    fn write(&self, data: &[u8], timeout_ms: u32) -> bool {
        let mut sent = 0usize;
        while sent < data.len() {
            let mut ov = OVERLAPPED { hEvent: self.write_ev, ..Default::default() };
            let mut n = 0u32;
            unsafe {
                let _ = ResetEvent(self.write_ev);
                if WriteFile(self.h, Some(&data[sent..]), Some(&mut n), Some(&mut ov)).is_err() {
                    if GetLastError() != ERROR_IO_PENDING {
                        return false;
                    }
                    if WaitForSingleObject(self.write_ev, timeout_ms) != WAIT_OBJECT_0 {
                        let _ = CancelIoEx(self.h, Some(&ov));
                        let _ = GetOverlappedResult(self.h, &ov, &mut n, true);
                        return false;
                    }
                    if GetOverlappedResult(self.h, &ov, &mut n, false).is_err() {
                        return false;
                    }
                }
            }
            sent += n as usize;
        }
        true
    }

    fn read_exact(&self, dst: &mut [u8], timeout_ms: u32) -> IoStatus {
        let mut got = 0usize;
        while got < dst.len() {
            let mut ov = OVERLAPPED { hEvent: self.read_ev, ..Default::default() };
            let mut n = 0u32;
            unsafe {
                let _ = ResetEvent(self.read_ev);
                if ReadFile(self.h, Some(&mut dst[got..]), Some(&mut n), Some(&mut ov)).is_err() {
                    if GetLastError() != ERROR_IO_PENDING {
                        return IoStatus::Closed;
                    }
                    if WaitForSingleObject(self.read_ev, timeout_ms) != WAIT_OBJECT_0 {
                        let _ = CancelIoEx(self.h, Some(&ov));
                        let _ = GetOverlappedResult(self.h, &ov, &mut n, true);
                        return IoStatus::Timeout;
                    }
                    if GetOverlappedResult(self.h, &ov, &mut n, false).is_err() {
                        return IoStatus::Closed;
                    }
                }
            }
            if n == 0 {
                return IoStatus::Closed;
            }
            got += n as usize;
        }
        IoStatus::Ok
    }

    /// How many bytes are readable in the pipe (non-blocking). Returns None on error (peer closed).
    fn available(&self) -> Option<u32> {
        let mut avail = 0u32;
        unsafe { PeekNamedPipe(self.h, None, 0, None, Some(&mut avail), None).ok()? };
        Some(avail)
    }

    /// Reads a frame's payload. After a timeout the connection may have been read halfway, so the caller must close the connection on timeout.
    fn read_frame(&self, timeout_ms: u32) -> Result<Vec<u8>, IoStatus> {
        let mut header = [0u8; 4];
        match self.read_exact(&mut header, timeout_ms) {
            IoStatus::Ok => {}
            other => return Err(other),
        }
        let len = u32::from_le_bytes(header);
        if len == 0 || len > MAX_FRAME_PAYLOAD {
            return Err(IoStatus::Closed); // Protocol errors are treated as disconnects
        }
        let mut payload = vec![0u8; len as usize];
        match self.read_exact(&mut payload, timeout_ms) {
            IoStatus::Ok => Ok(payload),
            other => Err(other),
        }
    }
}

fn current_user_sid() -> String {
    let mut sid = String::from("unknown");
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_ok() {
            let mut size = 0u32;
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut size);
            if size > 0 {
                let mut buf = vec![0u8; size as usize];
                if GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr() as *mut c_void), size, &mut size).is_ok() {
                    let user = &*(buf.as_ptr() as *const TOKEN_USER);
                    let mut text = PWSTR::null();
                    if ConvertSidToStringSidW(user.User.Sid, &mut text).is_ok() {
                        sid = text.to_string().unwrap_or(sid);
                        let _ = LocalFree(Some(HLOCAL(text.0 as *mut c_void)));
                    }
                }
            }
            let _ = CloseHandle(token);
        }
    }
    sid
}

/// Pipe name for the current user: `\\.\pipe\pinshuo-tsf-<user SID>`. If the environment variable PINSHUO_TSF_PIPE is non-empty, it is used (for tests).
fn pipe_name() -> Vec<u16> {
    let name = match std::env::var("PINSHUO_TSF_PIPE") {
        Ok(v) if !v.is_empty() => v,
        _ => format!("\\\\.\\pipe\\pinshuo-tsf-{}", current_user_sid()),
    };
    name.encode_utf16().chain(Some(0)).collect()
}

fn connect_to_proxy(wait_ms: u32) -> Option<PipeIo> {
    let name = pipe_name();
    unsafe {
        if WaitNamedPipeW(PCWSTR(name.as_ptr()), wait_ms).as_bool() == false && GetLastError() == ERROR_FILE_NOT_FOUND {
            return None;
        }
        let h = CreateFileW(
            PCWSTR(name.as_ptr()),
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_MODE(0),
            None,
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
            None,
        )
        .ok()?;
        let mode = PIPE_READMODE_BYTE;
        let _ = SetNamedPipeHandleState(h, Some(&mode), None, None);
        PipeIo::new(h).or_else(|| {
            let _ = CloseHandle(h);
            None
        })
    }
}

/// pinshuo-proxy.exe is in the same directory as this DLL.
fn proxy_path() -> Option<Vec<u16>> {
    let mut module = HMODULE::default();
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(proxy_path as *const () as *const u16),
            &mut module,
        )
        .ok()?;
        let mut buf = [0u16; 520];
        let n = GetModuleFileNameW(Some(module), &mut buf) as usize;
        if n == 0 || n >= buf.len() {
            return None;
        }
        let dir = String::from_utf16_lossy(&buf[..n]);
        let slash = dir.rfind(['\\', '/'])?;
        let path = format!("{}pinshuo-proxy.exe", &dir[..slash + 1]);
        Some(path.encode_utf16().chain(Some(0)).collect())
    }
}

pub struct ProxyClient {
    io: Option<PipeIo>,
    last_launch: Option<Instant>,
    retry_after: Option<Instant>,
    instance: u64,
    /// The connected proxy speaks the voice messages.
    voice: bool,
    voice_key_name: String,
}

impl ProxyClient {
    pub fn new(instance: u64) -> Self {
        ProxyClient { io: None, last_launch: None, retry_after: None, instance, voice: false, voice_key_name: String::new() }
    }

    /// Already connected. Notifications such as focus loss and reset are only sent while connected: if not connected, this application has not used Pinshuo yet, so the proxy must not be started for it.
    pub fn connected(&self) -> bool {
        self.io.is_some()
    }

    fn launch_proxy(&mut self) -> bool {
        let now = Instant::now();
        if let Some(t) = self.last_launch {
            if now.duration_since(t) < LAUNCH_RETRY {
                return false; // Just tried; do not start it on every keypress
            }
        }
        self.last_launch = Some(now);
        let Some(path) = proxy_path() else { return false };
        let cmd_text = format!("\"{}\"", String::from_utf16_lossy(&path[..path.len() - 1]));
        let mut cmd: Vec<u16> = cmd_text.encode_utf16().chain(Some(0)).collect();
        let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
        let mut pi = PROCESS_INFORMATION::default();
        // Detach from the host application's job object so the application exiting does not take the proxy with it; if detaching is not allowed, fall back to a weaker option.
        let mut flags = CREATE_NO_WINDOW | DETACHED_PROCESS | CREATE_BREAKAWAY_FROM_JOB;
        let mut ok = unsafe { CreateProcessW(PCWSTR(path.as_ptr()), Some(PWSTR(cmd.as_mut_ptr())), None, None, false, flags, None, PCWSTR::null(), &si, &mut pi).is_ok() };
        if !ok {
            flags &= !CREATE_BREAKAWAY_FROM_JOB;
            ok = unsafe { CreateProcessW(PCWSTR(path.as_ptr()), Some(PWSTR(cmd.as_mut_ptr())), None, None, false, flags, None, PCWSTR::null(), &si, &mut pi).is_ok() };
        }
        if !ok {
            return false;
        }
        unsafe {
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
        }
        true
    }

    fn fail(&mut self) -> bool {
        self.retry_after = Some(Instant::now() + RETRY_AFTER_FAILURE);
        false
    }

    fn ensure_connected(&mut self) -> bool {
        if self.io.is_some() {
            return true;
        }
        if let Some(t) = self.retry_after {
            if Instant::now() < t {
                return false;
            }
        }
        let mut io = connect_to_proxy(CONNECT_WAIT_MS);
        if io.is_none() {
            if !self.launch_proxy() {
                return self.fail();
            }
            for _ in 0..20 {
                // Wait up to 2 seconds for the proxy to start listening
                std::thread::sleep(Duration::from_millis(100));
                io = connect_to_proxy(CONNECT_WAIT_MS);
                if io.is_some() {
                    break;
                }
            }
        }
        let Some(io) = io else { return self.fail() };
        let hello = ToProxy::Hello { version: PROTOCOL_VERSION, instance: self.instance, pid: unsafe { GetCurrentProcessId() }, features: FEATURE_VOICE }.encode();
        if !io.write(&hello, 2000) {
            return self.fail();
        }
        match io.read_frame(REPLY_TIMEOUT_MS).ok().and_then(|p| FromProxy::decode(&p)) {
            Some(FromProxy::HelloAck { version, features, .. }) if version == PROTOCOL_VERSION => self.voice = features & FEATURE_VOICE != 0,
            _ => return self.fail(),
        }
        self.io = Some(io);
        self.retry_after = None;
        true
    }

    /// Request; on failure (cannot connect, timeout, protocol error) returns None, the connection is closed, and the next request reconnects.
    fn request(&mut self, msg: &ToProxy) -> Option<Reply> {
        if !self.ensure_connected() {
            return None;
        }
        if !self.io.as_ref()?.write(&msg.encode(), 2000) {
            self.close();
            return None;
        }
        let mut reply = Reply::default();
        loop {
            let payload = match self.io.as_ref()?.read_frame(REPLY_TIMEOUT_MS) {
                Ok(p) => p,
                Err(_) => {
                    self.close();
                    return None;
                }
            };
            match FromProxy::decode(&payload) {
                Some(FromProxy::Render(s)) => reply.effects.push(Effect::Render(s)),
                Some(FromProxy::Commit(t)) => reply.effects.push(Effect::Commit(t)),
                Some(FromProxy::Voice { active, preedit, .. }) => reply.effects.push(Effect::Voice { active, preedit }),
                Some(FromProxy::VoiceKeyName(name)) => self.voice_key_name = name,
                Some(FromProxy::KeyReply { eaten }) => {
                    reply.eaten = eaten;
                    return Some(reply);
                }
                _ => {
                    self.close();
                    return None;
                }
            }
        }
    }

    /// Takes frames the proxy pushes unprompted (no request is waiting): the pinyin event stream pushes candidate updates from background merging and composition drops as Render frames.
    /// Non-blocking: returns None immediately if there is no data in the pipe. On error, or on receiving a frame that should not appear unprompted, closes the connection (the next request reconnects).
    /// Only call while no request is in progress (the timer runs on the UI thread, and requests also complete synchronously on the same thread, so they cannot interleave).
    pub fn poll(&mut self) -> Option<Vec<Effect>> {
        let mut effects = Vec::new();
        loop {
            let io = self.io.as_ref()?;
            match io.available() {
                None => {
                    self.close();
                    break;
                }
                Some(0) => break,
                Some(_) => {}
            }
            let Ok(payload) = io.read_frame(PUSH_READ_TIMEOUT_MS) else {
                self.close();
                break;
            };
            match FromProxy::decode(&payload) {
                Some(FromProxy::Render(s)) => effects.push(Effect::Render(s)),
                Some(FromProxy::Commit(t)) => effects.push(Effect::Commit(t)),
                Some(FromProxy::Voice { active, preedit, .. }) => effects.push(Effect::Voice { active, preedit }),
                Some(FromProxy::VoiceKeyName(name)) => self.voice_key_name = name,
                _ => {
                    self.close();
                    break;
                }
            }
        }
        (!effects.is_empty()).then_some(effects)
    }

    pub fn key(&mut self, keysym: u32, mods: u32, release: bool, probe: bool) -> Option<Reply> {
        self.request(&ToProxy::Key { keysym, mods, release, probe })
    }
    pub fn focus(&mut self, focus_in: bool) -> Option<Reply> {
        if !focus_in && !self.connected() {
            return None; // Never connected, so there is no session to release
        }
        self.request(&ToProxy::Focus { focus_in })
    }
    pub fn reset(&mut self) -> Option<Reply> {
        if !self.connected() {
            return None;
        }
        self.request(&ToProxy::Reset)
    }
    pub fn pick_row(&mut self, row: u32) -> Option<Reply> {
        self.request(&ToProxy::PickRow(row))
    }

    /// Caret rectangle (screen physical pixels), for the proxy to place the candidate card. Notification: no reply is awaited; not sent if not connected (does not start the proxy for it).
    pub fn caret(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let Some(io) = self.io.as_ref() else { return };
        if !io.write(&ToProxy::Caret { x, y, w, h }.encode(), 200) {
            self.close();
        }
    }

    /// The configured voice key (`voice-key`), as the proxy last reported it; empty means right Alt.
    pub fn voice_key_name(&self) -> &str {
        &self.voice_key_name
    }

    /// The voice key went down or up, or the hold was cancelled. Notifications: no reply is awaited, so a slow Gateway never stalls the application.
    /// Returns whether it was sent (a press connects to the proxy, starting it if needed).
    fn notify_voice(&mut self, msg: &ToProxy, connect: bool) -> bool {
        if (connect && !self.ensure_connected()) || !self.voice {
            return false;
        }
        let Some(io) = self.io.as_ref() else { return false };
        if !io.write(&msg.encode(), 200) {
            self.close();
            return false;
        }
        true
    }

    pub fn voice_key(&mut self, down: bool, sensitive: bool) -> bool {
        self.notify_voice(&ToProxy::VoiceKey { down, sensitive }, down)
    }

    pub fn voice_cancel(&mut self) {
        self.notify_voice(&ToProxy::VoiceCancel, false);
    }

    pub fn close(&mut self) {
        if let Some(io) = self.io.take() {
            let _ = io.write(&ToProxy::Bye.encode(), 200);
        }
    }
}
