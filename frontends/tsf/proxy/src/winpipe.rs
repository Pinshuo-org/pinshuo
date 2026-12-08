//! Windows 命名管道传输(对应 C++ 的 pipe-io.h 和 ProxyServer 里的 CreateNamedPipe/ConnectNamedPipe 部分)。
//!
//! 为什么用重叠 I/O:同步句柄上的 ReadFile 会挡住同一句柄上的 WriteFile(I/O 管理器串行化),
//! 读线程阻塞时写就发不出去。重叠句柄上读和写各用自己的事件,互不影响。
//!
//! 管道安全:只允许当前用户和应用容器(UWP、商店应用里的 TSF 线程)读写;低完整性级别的进程也能写;
//! 拒绝远程客户端;第一个实例带 FILE_FLAG_FIRST_PIPE_INSTANCE,名字被别人占了就启动失败。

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

/// HANDLE 本身只是一个数;跨线程用的句柄(事件、管道)包一层,明确说明可以 Send 和 Sync。
#[derive(Clone, Copy)]
struct SendHandle(HANDLE);
unsafe impl Send for SendHandle {}
unsafe impl Sync for SendHandle {}

impl SendHandle {
    // 闭包里用方法取句柄:Rust 2021 的闭包只捕获用到的字段(`stop.0`),会绕开这个包装,让闭包不再是 Send。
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

/// 当前用户的 SID 字符串(取不到时是 "unknown")。
pub fn current_user_sid() -> String {
    let mut sid = String::from("unknown");
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_ok() {
            let mut size = 0u32;
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut size);
            if size > 0 {
                // 用 u64 对齐的缓冲区放 TOKEN_USER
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

/// 当前用户的管道名:`\\.\pipe\pinshuo-tsf-<用户 SID>`。环境变量 PINSHUO_TSF_PIPE 非空时用它。
pub fn pipe_name_for_current_user() -> String {
    match std::env::var("PINSHUO_TSF_PIPE") {
        Ok(v) if !v.is_empty() => v,
        _ => format!(r"\\.\pipe\pinshuo-tsf-{}", current_user_sid()),
    }
}

/// 同一登录会话里只有一个代理:`Local\pinshuo-tsf-proxy-<SID>` 互斥量。拿到的守卫活着就占着它。
pub struct SingleInstance(SendHandle);

impl SingleInstance {
    /// 已经有代理在跑时返回 `None`。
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

/// 创建一个管道实例。`first` 为真时带 FILE_FLAG_FIRST_PIPE_INSTANCE。
fn create_pipe(name: &[u16], first: bool) -> io::Result<HANDLE> {
    let sddl = wide(&format!("D:(A;;GA;;;{})(A;;GRGW;;;AC)S:(ML;;NW;;;LW)", current_user_sid()));
    unsafe {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // 转换失败时 sd 保持空:用默认安全描述符(与 C++ 版一致)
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

/// 一个已连接的管道句柄:读写各有自己的事件。读线程和主循环线程共享它。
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

    /// 唤醒并让阻塞中的读返回错误(另一线程调用)。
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

    /// 读一次(最多 buf.len() 字节),一直等。对端关闭或 `shutdown` 后返回错误。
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
        Ok(n as usize) // 0 表示对端关闭:read_exact 会把它变成 UnexpectedEof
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

/// 命名管道服务端:总是预先留一个等待连接的实例。
pub struct PipeListener {
    name: Vec<u16>,
    next: Option<SendHandle>,
    stop_event: SendHandle,
    connected_event: SendHandle,
    stopping: Arc<AtomicBool>,
}

impl PipeListener {
    /// `name` 为空时用当前用户的默认管道。名字已被占用时失败。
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
            let io = PipeIo::new(pipe)?; // 所有权交给 PipeIo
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

/// Ctrl+C、关闭控制台等事件让主循环退出。
pub fn install_ctrl_handler(quit: Sender<Job>) {
    let _ = QUIT.set(quit);
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(on_console_event), true);
    }
}
