//! DLL 一侧的代理客户端:连命名管道、必要时拉起 pinshuo-proxy.exe、同步请求与应答。
//! 重叠 I/O:同步句柄上的 ReadFile 会挡住同一句柄上的 WriteFile,重叠句柄上读写各用自己的事件。
use std::ffi::c_void;
use std::time::{Duration, Instant};

use pinshuo_tsf_ipc::{FromProxy, RenderState, ToProxy, MAX_FRAME_PAYLOAD, PROTOCOL_VERSION};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::*;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::System::Pipes::*;
use windows::Win32::System::Threading::*;

/// 代理处理一个请求时可能等 Gateway 的后端超时(700 毫秒,语音 1500 毫秒),留出余量。
const REPLY_TIMEOUT_MS: u32 = 2500;
const LAUNCH_RETRY: Duration = Duration::from_millis(5000);
/// 连不上(代理起不来、没有 Gateway 地址)之后的冷却:这段时间里按键直接交还应用,不再等。
const RETRY_AFTER_FAILURE: Duration = Duration::from_millis(5000);
const CONNECT_WAIT_MS: u32 = 300;
/// 主动推来的帧已经在管道里了(代理一次写出整帧),读它不该等:给一个短上限。
const PUSH_READ_TIMEOUT_MS: u32 = 500;

pub enum Effect {
    Render(RenderState),
    Commit(String),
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

    /// 管道里已经有多少字节可读(不阻塞)。出错(对端已关闭)返回 None。
    fn available(&self) -> Option<u32> {
        let mut avail = 0u32;
        unsafe { PeekNamedPipe(self.h, None, 0, None, Some(&mut avail), None).ok()? };
        Some(avail)
    }

    /// 读一帧的载荷。超时后连接可能读到一半,所以调用方超时就要关连接。
    fn read_frame(&self, timeout_ms: u32) -> Result<Vec<u8>, IoStatus> {
        let mut header = [0u8; 4];
        match self.read_exact(&mut header, timeout_ms) {
            IoStatus::Ok => {}
            other => return Err(other),
        }
        let len = u32::from_le_bytes(header);
        if len == 0 || len > MAX_FRAME_PAYLOAD {
            return Err(IoStatus::Closed); // 协议错误按断开处理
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

/// 当前用户的管道名:`\\.\pipe\pinshuo-tsf-<用户 SID>`。环境变量 PINSHUO_TSF_PIPE 非空时用它(测试用)。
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

/// pinshuo-proxy.exe 与本 DLL 同目录。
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
}

impl ProxyClient {
    pub fn new(instance: u64) -> Self {
        ProxyClient { io: None, last_launch: None, retry_after: None, instance }
    }

    /// 已经连着。失焦、重置这类"通知"只在连着时才发:没连着说明这个应用还没用过拼说,不要为它拉起代理。
    pub fn connected(&self) -> bool {
        self.io.is_some()
    }

    fn launch_proxy(&mut self) -> bool {
        let now = Instant::now();
        if let Some(t) = self.last_launch {
            if now.duration_since(t) < LAUNCH_RETRY {
                return false; // 刚试过,不要每个按键都拉起一次
            }
        }
        self.last_launch = Some(now);
        let Some(path) = proxy_path() else { return false };
        let cmd_text = format!("\"{}\"", String::from_utf16_lossy(&path[..path.len() - 1]));
        let mut cmd: Vec<u16> = cmd_text.encode_utf16().chain(Some(0)).collect();
        let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
        let mut pi = PROCESS_INFORMATION::default();
        // 脱离宿主应用的作业对象,免得应用退出时把代理一起带走;不允许脱离时退而求其次。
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
                // 最多等 2 秒让代理开始监听
                std::thread::sleep(Duration::from_millis(100));
                io = connect_to_proxy(CONNECT_WAIT_MS);
                if io.is_some() {
                    break;
                }
            }
        }
        let Some(io) = io else { return self.fail() };
        let hello = ToProxy::Hello { version: PROTOCOL_VERSION, instance: self.instance, pid: unsafe { GetCurrentProcessId() } }.encode();
        if !io.write(&hello, 2000) {
            return self.fail();
        }
        match io.read_frame(REPLY_TIMEOUT_MS).ok().and_then(|p| FromProxy::decode(&p)) {
            Some(FromProxy::HelloAck { version, .. }) if version == PROTOCOL_VERSION => {}
            _ => return self.fail(),
        }
        self.io = Some(io);
        self.retry_after = None;
        true
    }

    /// 请求;失败(连不上、超时、协议错误)返回 None,连接随之关闭,下次请求重连。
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

    /// 取代理主动推来的帧(没有请求在等):拼音事件流把后台整合的候选更新、组合丢弃经 Render 帧推过来。
    /// 不阻塞:管道里没有数据就立刻返回 None。出错或收到不该主动出现的帧时关闭连接(下次请求重连)。
    /// 只在没有请求进行时调用(定时器在 UI 线程上,请求也在同一线程上同步完成,所以不会交错)。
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
            return None; // 没连过就没有会话要放手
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

    /// 光标矩形(屏幕物理像素),给代理摆候选卡片用。通知:不等回复,没连着就不发(不为它拉起代理)。
    pub fn caret(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let Some(io) = self.io.as_ref() else { return };
        if !io.write(&ToProxy::Caret { x, y, w, h }.encode(), 200) {
            self.close();
        }
    }

    pub fn close(&mut self) {
        if let Some(io) = self.io.take() {
            let _ = io.write(&ToProxy::Bye.encode(), 200);
        }
    }
}
